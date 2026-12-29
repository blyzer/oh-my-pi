//! Redirections that open a named pipe.
//!
//! Such an open waits until the other end is open too. Done in open(2), that
//! holds a thread which nothing can end: not when the job is aborted, and not
//! even when its session is gone, whose redirection a late peer would then
//! still complete. So the pipe is opened without waiting here, and the wait for
//! its other end is one that a cancelled run and an aborted job leave.

use std::{
	fs::{self, OpenOptions},
	future, io,
	os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _},
	path::Path,
	pin::Pin,
	sync::Arc,
	time::Duration,
};

use nix::fcntl::{self, FcntlArg, OFlag};
use tokio::{
	sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit},
	time,
};
use tokio_util::sync::CancellationToken;

use crate::{
	ExecutionParameters, OpenRequest, PathAccess, Shell, extensions::ShellExtensions,
	openfiles::OpenFile,
};

/// How often a wait looks for the other end: often at first, when that is
/// probably about to open it.
const FIRST_PAUSE: Duration = Duration::from_millis(1);
const LAST_PAUSE: Duration = Duration::from_millis(20);

/// Room for the waits of all sessions, each of which may look for the other end
/// fifty times a second.
static WAITS: Semaphore = Semaphore::const_new(1024);

/// Opens the file of a redirection. A cancelled run, or the end of the session
/// that `shell` belongs to, ends the wait for the other end of a named pipe
/// with [`io::ErrorKind::Interrupted`].
pub(crate) async fn open_redirection<SE: ShellExtensions>(
	shell: &Shell<SE>,
	options: &OpenOptions,
	path: &Path,
	params: &ExecutionParameters,
	access: PathAccess,
) -> io::Result<OpenFile> {
	let target = shell.absolute_path(path);
	// To open both ends at once never waits, and `/dev/fd/N` is no open at all.
	if matches!(access, PathAccess::ReadWrite | PathAccess::CreateNew)
		|| target.parent() == Some(Path::new("/dev/fd"))
		|| !is_named_pipe(&target)
	{
		return shell.open_file(options, path, params, access);
	}

	let mut wait = Wait::new(shell, params);
	if access == PathAccess::Read && cfg!(not(target_os = "linux")) {
		let policy = params.path_policy().cloned();
		let pipe = target.clone();
		let open = move || match policy {
			Some(policy) => Ok(policy.open(&pipe, REQUEST_TO_READ)?),
			None => fs::File::open(&pipe),
		};
		return Ok(on_a_thread::open(open, &target, &mut wait, &on_a_thread::THREADS)
			.await?
			.into());
	}

	let request = OpenRequest { access, create_mode: 0o666 };
	let file = loop {
		let opened = match params.path_policy() {
			Some(policy) => policy
				.open_without_waiting(&target, request)
				.map_err(io::Error::from),
			None => options
				.clone()
				// It is there. Were it gone by now, this must not make a file of it.
				.create(false)
				.truncate(false)
				.custom_flags(libc::O_NONBLOCK)
				.open(&target),
		};
		match opened {
			// Nobody reads from it yet.
			Err(error) if error.raw_os_error() == Some(libc::ENXIO) && is_named_pipe(&target) => {},
			opened => break opened?,
		}
		wait.pause().await?;
	};
	#[cfg(target_os = "linux")]
	if access == PathAccess::Read {
		let scratch = io::pipe()?;
		while !has_had_writer(&file, &scratch.1)? {
			wait.pause().await?;
		}
	}
	// Whoever uses it from here on expects reads and writes that wait.
	let flags = OFlag::from_bits_retain(fcntl::fcntl(&file, FcntlArg::F_GETFL)?);
	fcntl::fcntl(&file, FcntlArg::F_SETFL(flags - OFlag::O_NONBLOCK))?;
	Ok(file.into())
}

/// What a policy is asked for when the pipe is opened for reading.
const REQUEST_TO_READ: OpenRequest = OpenRequest { access: PathAccess::Read, create_mode: 0 };

fn is_named_pipe(path: &Path) -> bool {
	path
		.metadata()
		.is_ok_and(|metadata| metadata.file_type().is_fifo())
}

/// Whether anybody has opened `pipe` for writing since it was opened here.
/// Takes nothing out of it: a read could tell too, but could also get a byte
/// that arrives at that moment.
#[cfg(target_os = "linux")]
fn has_had_writer(pipe: &fs::File, scratch: &io::PipeWriter) -> io::Result<bool> {
	use std::os::fd::AsRawFd as _;

	let mut poll = libc::pollfd { fd: pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 };
	// SAFETY: `poll` is one valid entry, and its descriptor is open.
	if unsafe { libc::poll(&raw mut poll, 1, 0) } < 0 {
		return Err(io::Error::last_os_error());
	}
	// There is input, or the last writer is gone again.
	if poll.revents != 0 {
		return Ok(true);
	}
	// SAFETY: both descriptors are open, and the call has no pointers.
	let copied =
		unsafe { libc::tee(pipe.as_raw_fd(), scratch.as_raw_fd(), 1, libc::SPLICE_F_NONBLOCK) };
	if copied < 0 {
		let error = io::Error::last_os_error();
		// An empty pipe has nothing now if there is a writer, and an end if not.
		return if error.kind() == io::ErrorKind::WouldBlock {
			Ok(true)
		} else {
			Err(error)
		};
	}
	Ok(copied > 0)
}

/// The wait for the other end.
struct Wait {
	cancelled:    Option<CancellationToken>,
	/// Ends with the session, or with the job whose shell this is. The first
	/// matters to a disowned job that has not started its program yet.
	session_over: Pin<Box<dyn Future<Output = ()> + Send>>,
	/// Learns that there is something to wait for.
	begun:        Option<CancellationToken>,
	session_room: Option<Arc<Semaphore>>,
	/// The places that this wait takes, in the process and in its session.
	room:         Option<(SemaphorePermit<'static>, Option<OwnedSemaphorePermit>)>,
	pause:        Duration,
}

impl Wait {
	fn new<SE: ShellExtensions>(shell: &Shell<SE>, params: &ExecutionParameters) -> Self {
		Self {
			cancelled:    params.cancel_token(),
			session_over: Box::pin(shell.lifetime.clone().ends()),
			begun:        params.pipe_wait_begun().cloned(),
			session_room: shell
				.job_limits
				.jobs()
				.map(|jobs| Arc::clone(jobs.pipe_waits())),
			room:         None,
			pause:        FIRST_PAUSE,
		}
	}

	async fn pause(&mut self) -> io::Result<()> {
		if self.room.is_none() {
			let in_session = match &self.session_room {
				Some(room) => Some(
					Arc::clone(room)
						.try_acquire_owned()
						.map_err(|_| too_many())?,
				),
				None => None,
			};
			self.room = Some((WAITS.try_acquire().map_err(|_| too_many())?, in_session));
		}
		if let Some(begun) = &self.begun {
			begun.cancel();
		}
		let pause = time::sleep(self.pause);
		self.pause = (self.pause * 2).min(LAST_PAUSE);
		let cancelled = async {
			match &self.cancelled {
				Some(cancelled) => cancelled.cancelled().await,
				None => future::pending().await,
			}
		};
		tokio::select! {
			biased;
			() = cancelled => Err(io::ErrorKind::Interrupted.into()),
			() = self.session_over.as_mut() => Err(io::ErrorKind::Interrupted.into()),
			() = pause => Ok(()),
		}
	}
}

fn too_many() -> io::Error {
	io::Error::other("too many redirections wait for the other end of a named pipe")
}

/// The same wait where the system does not tell whether a pipe that was opened
/// for reading has a writer. macOS does not: neither poll nor kqueue show one
/// that wrote nothing, and one that came and went leaves no trace.
///
/// So there an open that blocks has a thread of its own. When nobody waits for
/// it any more, the other end is opened for a moment, which ends it.
#[cfg_attr(target_os = "linux", allow(dead_code, reason = "used on other systems, and in tests"))]
mod on_a_thread {
	use std::{
		mem,
		os::unix::fs::MetadataExt as _,
		path::PathBuf,
		sync::{
			LazyLock,
			atomic::{AtomicBool, Ordering},
		},
		thread,
	};

	use tokio::sync::oneshot;

	use super::*;

	/// How long an open may take whose other end is there, on a busy system. The
	/// caller waits that long before it does something else.
	const FIRST_LOOK: Duration = Duration::from_millis(100);

	/// Room for the threads of opens. One stays in open(2) for ever if its pipe
	/// is removed meanwhile, or has another name.
	pub(super) static THREADS: LazyLock<Arc<Semaphore>> =
		LazyLock::new(|| Arc::new(Semaphore::new(128)));

	pub(super) async fn open(
		open: impl FnOnce() -> io::Result<fs::File> + Send + 'static,
		pipe: &Path,
		wait: &mut Wait,
		threads: &Arc<Semaphore>,
	) -> io::Result<fs::File> {
		let room = Arc::clone(threads)
			.try_acquire_owned()
			.map_err(|_| too_many())?;
		let pipe = Pipe::at(pipe)?;
		let over = Arc::new(AtomicBool::new(false));
		let (sender, mut opened) = oneshot::channel();
		let ended = Arc::clone(&over);
		thread::Builder::new()
			.name("shell-pipe".into())
			.spawn(move || {
				let result = open();
				ended.store(true, Ordering::Release);
				drop(room);
				let _ = sender.send(result);
			})?;
		let _release = Release { pipe, over };
		if let Ok(result) = time::timeout(FIRST_LOOK, &mut opened).await {
			return result.unwrap_or_else(|_| Err(lost()));
		}
		loop {
			match opened.try_recv() {
				Ok(result) => return result,
				Err(oneshot::error::TryRecvError::Empty) => wait.pause().await?,
				Err(oneshot::error::TryRecvError::Closed) => return Err(lost()),
			}
		}
	}

	fn lost() -> io::Error {
		io::Error::other("the open of a named pipe was lost")
	}

	/// A named pipe, and the one name of it that follows no link.
	struct Pipe {
		path:   PathBuf,
		device: u64,
		inode:  u64,
	}

	impl Pipe {
		fn at(path: &Path) -> io::Result<Self> {
			let path = path.canonicalize()?;
			let metadata = path.symlink_metadata()?;
			Ok(Self { path, device: metadata.dev(), inode: metadata.ino() })
		}

		/// Opens it for writing for a moment, if the name still is that of the
		/// same pipe: whoever reads from another one would see an end of file.
		fn touch(&self) {
			let is_same = self.path.symlink_metadata().is_ok_and(|metadata| {
				metadata.file_type().is_fifo()
					&& (metadata.dev(), metadata.ino()) == (self.device, self.inode)
			});
			if is_same {
				let _ = fs::File::options()
					.write(true)
					.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
					.open(&self.path);
			}
		}
	}

	/// Ends the open of `pipe` for reading, unless it is over.
	struct Release {
		pipe: Pipe,
		over: Arc<AtomicBool>,
	}

	impl Drop for Release {
		fn drop(&mut self) {
			if self.over.load(Ordering::Acquire) {
				return;
			}
			let pipe = Pipe { path: mem::take(&mut self.pipe.path), ..self.pipe };
			let over = Arc::clone(&self.over);
			let _ = thread::Builder::new()
				.name("shell-pipe-end".into())
				.spawn(move || {
					// The open may not have begun yet. If the name is gone, nothing can end
					// it, so this does not go on for ever.
					for _ in 0..250 {
						if over.load(Ordering::Acquire) {
							return;
						}
						pipe.touch();
						thread::sleep(LAST_PAUSE);
					}
				});
		}
	}

	#[cfg(test)]
	mod tests {
		use std::os::fd::AsRawFd as _;

		use super::*;

		fn wait() -> Wait {
			Wait {
				cancelled:    None,
				session_over: Box::pin(future::pending()),
				begun:        None,
				session_room: None,
				room:         None,
				pause:        FIRST_PAUSE,
			}
		}

		#[tokio::test]
		async fn an_open_ends_with_its_writer_or_with_the_wait() -> crate::TestResult<()> {
			let dir = tempfile::tempdir()?;
			let pipe = dir.path().join("p");
			nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU)?;
			let reader = |pipe: PathBuf| move || fs::File::open(pipe);
			let threads = Arc::new(Semaphore::new(1));

			let path = pipe.clone();
			let writer = thread::spawn(move || fs::File::options().write(true).open(path));
			let mut waiting = wait();
			let opened = open(reader(pipe.clone()), &pipe, &mut waiting, &threads);
			time::timeout(Duration::from_secs(20), opened).await??;
			writer.join().map_err(|_| "the writer")??;

			let (alive, ended) = oneshot::channel::<()>();
			let path = pipe.clone();
			let blocking = move || {
				let _alive = alive;
				fs::File::open(path)
			};
			let mut waiting = wait();
			let limit = Duration::from_millis(150);
			let opened = time::timeout(limit, open(blocking, &pipe, &mut waiting, &threads)).await;
			assert!(opened.is_err(), "nobody writes");
			assert!(
				time::timeout(Duration::from_secs(20), ended)
					.await?
					.is_err()
			);
			Ok(())
		}

		/// A thread that nothing can release keeps its place, so there are never
		/// more of them than places. The release leaves other pipes alone.
		#[tokio::test]
		async fn a_thread_that_stays_behind_keeps_its_place() -> crate::TestResult<()> {
			let dir = tempfile::tempdir()?;
			let mode = nix::sys::stat::Mode::S_IRWXU;
			let (pipe, moved) = (dir.path().join("p"), dir.path().join("moved"));
			let other = dir.path().join("other");
			nix::unistd::mkfifo(&pipe, mode)?;
			nix::unistd::mkfifo(&other, mode)?;
			let threads = Arc::new(Semaphore::new(1));
			let limit = Duration::from_millis(150);
			let path = pipe.clone();
			let blocking = move || fs::File::open(path);
			let mut waiting = wait();
			{
				let mut opened = Box::pin(open(blocking, &pipe, &mut waiting, &threads));
				assert!(time::timeout(limit, &mut opened).await.is_err());
				fs::rename(&pipe, &moved)?;
				std::os::unix::fs::symlink(&other, &pipe)?;
			}

			let reader = fs::File::options()
				.read(true)
				.custom_flags(libc::O_NONBLOCK)
				.open(&other)?;
			let mut waiting = wait();
			let refused = open(|| fs::File::open("/dev/null"), &other, &mut waiting, &threads).await;
			assert!(refused.is_err_and(|error| error.to_string().contains("too many")));
			time::sleep(LAST_PAUSE * 3).await;
			let mut poll =
				libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
			// SAFETY: `poll` is one valid entry, and its descriptor is open.
			assert_eq!(unsafe { libc::poll(&raw mut poll, 1, 0) }, 0, "nobody opened it");

			drop(fs::File::options().write(true).open(&moved)?);
			time::timeout(Duration::from_secs(20), threads.acquire()).await??;
			Ok(())
		}
	}
}
