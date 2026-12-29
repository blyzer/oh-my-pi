//! Redirections that open a named pipe.
//!
//! Such an open waits until the other end is open too. Done in open(2), that
//! holds a thread which nothing can end: not when the job is aborted, and not
//! even when its session is gone, whose redirection a late peer would then
//! still complete. So the pipe is opened without waiting here, and the wait for
//! its other end is one that a cancelled run and an aborted job leave.

use std::{
	fs::{self, OpenOptions},
	io,
	os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _},
	path::Path,
	time::Duration,
};

use nix::fcntl::{self, FcntlArg, OFlag};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::{
	ExecutionParameters, OpenRequest, PathAccess, Shell, extensions::ShellExtensions,
	openfiles::OpenFile,
};

/// How often a wait looks for the other end: often at first, when that is
/// probably about to open it.
const FIRST_PAUSE: Duration = Duration::from_millis(1);
const LAST_PAUSE: Duration = Duration::from_millis(20);

/// Opens the file of a redirection. A cancelled run ends the wait for the other
/// end of a named pipe with [`io::ErrorKind::Interrupted`].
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

	let mut wait = Wait::new(params);
	if access == PathAccess::Read && cfg!(not(target_os = "linux")) {
		let policy = params.path_policy().cloned();
		let pipe = target.clone();
		let open = move || match policy {
			Some(policy) => Ok(policy.open(&pipe, REQUEST_TO_READ)?),
			None => fs::File::open(&pipe),
		};
		return Ok(on_a_thread::open(open, &target, &mut wait).await?.into());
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
	cancelled: Option<CancellationToken>,
	/// Learns that there is something to wait for.
	begun:     Option<CancellationToken>,
	pause:     Duration,
}

impl Wait {
	fn new(params: &ExecutionParameters) -> Self {
		Self {
			cancelled: params.cancel_token(),
			begun:     params.pipe_wait_begun().cloned(),
			pause:     FIRST_PAUSE,
		}
	}

	async fn pause(&mut self) -> io::Result<()> {
		if let Some(begun) = &self.begun {
			begun.cancel();
		}
		let pause = time::sleep(self.pause);
		self.pause = (self.pause * 2).min(LAST_PAUSE);
		match &self.cancelled {
			Some(cancelled) => cancelled
				.run_until_cancelled(pause)
				.await
				.ok_or_else(|| io::ErrorKind::Interrupted.into()),
			None => {
				pause.await;
				Ok(())
			},
		}
	}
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
		path::PathBuf,
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		thread,
	};

	use tokio::sync::oneshot;

	use super::*;

	pub(super) async fn open(
		open: impl FnOnce() -> io::Result<fs::File> + Send + 'static,
		pipe: &Path,
		wait: &mut Wait,
	) -> io::Result<fs::File> {
		let over = Arc::new(AtomicBool::new(false));
		let (sender, mut opened) = oneshot::channel();
		let ended = Arc::clone(&over);
		thread::Builder::new()
			.name("shell-pipe".into())
			.spawn(move || {
				let result = open();
				ended.store(true, Ordering::Release);
				let _ = sender.send(result);
			})?;
		let _release = Release { pipe: pipe.to_owned(), over };
		loop {
			match opened.try_recv() {
				Ok(result) => return result,
				Err(oneshot::error::TryRecvError::Empty) => wait.pause().await?,
				Err(oneshot::error::TryRecvError::Closed) => {
					return Err(io::Error::other("the open of a named pipe was lost"));
				},
			}
		}
	}

	/// Ends the open of `pipe` for reading, unless it is over.
	struct Release {
		pipe: PathBuf,
		over: Arc<AtomicBool>,
	}

	impl Drop for Release {
		fn drop(&mut self) {
			if self.over.load(Ordering::Acquire) {
				return;
			}
			let (pipe, over) = (self.pipe.clone(), Arc::clone(&self.over));
			let _ = thread::Builder::new()
				.name("shell-pipe-end".into())
				.spawn(move || {
					// The open may not have begun yet. If the pipe is gone, nothing can end
					// it, so this does not go on for ever.
					for _ in 0..250 {
						if over.load(Ordering::Acquire) {
							return;
						}
						if is_named_pipe(&pipe) {
							let _ = fs::File::options()
								.write(true)
								.custom_flags(libc::O_NONBLOCK)
								.open(&pipe);
						}
						thread::sleep(LAST_PAUSE);
					}
				});
		}
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		fn wait() -> Wait {
			Wait { cancelled: None, begun: None, pause: FIRST_PAUSE }
		}

		#[tokio::test]
		async fn an_open_ends_with_its_writer_or_with_the_wait() -> crate::TestResult<()> {
			let dir = tempfile::tempdir()?;
			let pipe = dir.path().join("p");
			nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU)?;
			let reader = |pipe: PathBuf| move || fs::File::open(pipe);

			let path = pipe.clone();
			let writer = thread::spawn(move || fs::File::options().write(true).open(path));
			let mut waiting = wait();
			let opened = open(reader(pipe.clone()), &pipe, &mut waiting);
			time::timeout(Duration::from_secs(20), opened).await??;
			writer.join().map_err(|_| "the writer")??;

			let (alive, ended) = oneshot::channel::<()>();
			let path = pipe.clone();
			let blocking = move || {
				let _alive = alive;
				fs::File::open(path)
			};
			let mut waiting = wait();
			let limit = Duration::from_millis(50);
			let opened = time::timeout(limit, open(blocking, &pipe, &mut waiting)).await;
			assert!(opened.is_err(), "nobody writes");
			assert!(
				time::timeout(Duration::from_secs(20), ended)
					.await?
					.is_err()
			);
			Ok(())
		}
	}
}
