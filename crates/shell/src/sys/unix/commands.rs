//! Command execution utilities.

pub use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::{
	fs::{self, File},
	io,
	mem::MaybeUninit,
	os::{
		fd::{AsRawFd as _, RawFd},
		unix::fs::{FileTypeExt as _, MetadataExt as _},
	},
	path::Path,
	process,
};

use command_fds::{CommandFdExt, FdMapping};
use nix::errno::Errno;

use crate::{ShellFd, error, openfiles, openfiles::OpenFile};

/// Extension trait for injecting file descriptors into commands.
pub trait CommandFdInjectionExt {
	/// Injects the given open files as file descriptors into the command.
	///
	/// # Arguments
	///
	/// * `open_files` - A mapping of child file descriptors to open files.
	fn inject_fds(
		&mut self,
		open_files: impl Iterator<Item = (ShellFd, OpenFile)>,
	) -> Result<(), error::Error>;
}

impl CommandFdInjectionExt for process::Command {
	fn inject_fds(
		&mut self,
		open_files: impl Iterator<Item = (ShellFd, OpenFile)>,
	) -> Result<(), error::Error> {
		let fd_mappings: Vec<FdMapping> = open_files
			.map(|(child_fd, open_file)| -> Result<FdMapping, error::Error> {
				let parent_fd = open_file.try_clone_to_owned()?;
				Ok(FdMapping { child_fd, parent_fd })
			})
			.collect::<Result<Vec<_>, _>>()?;

		self
			.fd_mappings(fd_mappings)
			.map_err(|_e| error::ErrorKind::ChildCreationFailure)?;

		Ok(())
	}
}

/// Extension trait for arranging for commands to take the foreground.
pub trait CommandFgControlExt {
	/// Arranges for the command to take the foreground when it is executed.
	fn take_foreground(&mut self);
	/// Arranges for the command to become a session leader when it is executed.
	fn lead_session(&mut self);
}

impl CommandFgControlExt for process::Command {
	fn take_foreground(&mut self) {
		// SAFETY:
		// This arranges for a provided function to run in the context of
		// the forked process before it exec's the target command. In general,
		// rust can't guarantee safety of code running in such a context.
		unsafe {
			self.pre_exec(pre_exec_take_foreground);
		}
	}

	fn lead_session(&mut self) {
		// SAFETY:
		// This arranges for a provided function to run in the context of
		// the forked process before it exec's the target command. In general,
		// rust can't guarantee safety of code running in such a context.
		unsafe {
			self.pre_exec(pre_exec_lead_session);
		}
	}
}

/// Extension trait for detaching commands from the parent's controlling
/// terminal.
pub trait CommandSessionExt {
	/// Arranges for the command to run in a new POSIX session with no
	/// controlling terminal.
	fn detach_session(&mut self);
	/// Like [`CommandSessionExt::detach_session`], but additionally double-forks
	/// so the spawned process reparents to init (PID 1) and leaves the caller's
	/// descendant tree.
	fn detach_session_reparent(&mut self);
}

impl CommandSessionExt for process::Command {
	fn detach_session(&mut self) {
		// SAFETY:
		// This arranges for a provided function to run in the forked child
		// before exec. `setsid(2)` is async-signal-safe.
		unsafe {
			self.pre_exec(pre_exec_detach_session);
		}
	}

	fn detach_session_reparent(&mut self) {
		// SAFETY:
		// This arranges for a provided function to run in the forked child before
		// exec. Only async-signal-safe calls (`setsid`, `fork`, `_exit`) are used.
		unsafe {
			self.pre_exec(pre_exec_detach_session_reparent);
		}
	}
}

const DIRECTORY: &str = "a directory";
const DEVICE: &str = "a terminal or another device of the host";

/// The numbers of the devices any sandboxed process may use: null, zero, full,
/// random and urandom.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn harmless_devices() -> [Option<u64>; 5] {
	[3, 5, 7, 8, 9].map(|minor| Some(libc::makedev(1, minor)))
}

/// See the Linux version. Elsewhere the numbers are assigned at boot, so the
/// system's own nodes, which only root can replace, supply them.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn harmless_devices() -> [Option<u64>; 5] {
	static NUMBERS: std::sync::OnceLock<[Option<u64>; 5]> = std::sync::OnceLock::new();
	*NUMBERS.get_or_init(|| {
		["/dev/null", "/dev/zero", "/dev/full", "/dev/random", "/dev/urandom"].map(|path| {
			fs::symlink_metadata(path)
				.ok()
				.filter(|status| status.file_type().is_char_device())
				.map(|status| status.rdev())
		})
	})
}

/// Whether `status` describes a character device a sandboxed command must not
/// reach through this process: any but null, zero, full, random and urandom,
/// told by device number and not by name. A terminal is the reason, see
/// [`AdmittedDevices`].
pub fn is_refused_device(status: &fs::Metadata) -> bool {
	status.file_type().is_char_device() && !harmless_devices().contains(&Some(status.rdev()))
}

/// A terminal by the file system its node is on and its device number.
type Terminal = (u64, u64);

/// The terminal `file` is, if it is one.
fn terminal_of(file: &OpenFile) -> Option<Terminal> {
	if !file.is_terminal() {
		return None;
	}
	let status = examine(file.try_borrow_as_fd().ok()?.as_raw_fd()).ok()?;
	Some((status.st_dev as u64, status.st_rdev as u64))
}

/// One standard stream of a run, as the caller of the run left it.
#[derive(Clone, Copy, Debug, Default)]
enum RunStream {
	/// Not set: the run has this process's own.
	#[default]
	Inherited,
	/// Set, to a terminal or to something else.
	Set(Option<Terminal>),
}

/// The terminals the caller of a run gave it as its standard streams.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RunTerminals {
	streams: [RunStream; 3],
}

impl RunTerminals {
	/// Notes that the caller set `descriptor` to `file`.
	pub(crate) fn record(&mut self, descriptor: ShellFd, file: &OpenFile) {
		if let Some(stream) = usize::try_from(descriptor)
			.ok()
			.and_then(|index| self.streams.get_mut(index))
		{
			*stream = RunStream::Set(terminal_of(file));
		}
	}
}

/// The character devices a sandboxed process may get as descriptors.
///
/// A terminal is the reason there is a list. Whoever holds a descriptor of one
/// can have the kernel signal processes outside the sandbox (`O_ASYNC` with
/// `F_SETOWN` and `F_SETSIG`), and can read and write what its user sees. A
/// script that ran without the sandbox can leave one in the session with
/// `exec`, so only the terminal that the caller made for this run passes, and
/// only as a standard stream.
#[derive(Clone, Copy, Debug)]
pub struct AdmittedDevices {
	harmless:  [Option<u64>; 5],
	terminals: [Option<Terminal>; 3],
}

impl AdmittedDevices {
	/// The null, zero, full, random and urandom devices, and no terminal: what
	/// may pass as a descriptor above 2.
	pub fn harmless() -> Self {
		Self { harmless: harmless_devices(), terminals: [None; 3] }
	}

	/// [`Self::harmless`] and the run's own terminals: what may pass as a
	/// standard stream.
	pub(crate) fn for_streams(run: &RunTerminals) -> Self {
		let inherited: [fn() -> OpenFile; 3] =
			[|| io::stdin().into(), || io::stdout().into(), || io::stderr().into()];
		let mut devices = Self::harmless();
		for ((own, stream), inherited) in devices.terminals.iter_mut().zip(run.streams).zip(inherited)
		{
			*own = match stream {
				RunStream::Inherited => terminal_of(&inherited()),
				RunStream::Set(terminal) => terminal,
			};
		}
		devices
	}

	/// Async-signal-safe: it only compares numbers.
	fn admit(&self, status: &libc::stat) -> bool {
		let device = status.st_rdev as u64;
		self.harmless.contains(&Some(device))
			|| self
				.terminals
				.contains(&Some((status.st_dev as u64, device)))
	}
}

/// `fstat`, async-signal-safe and without an allocation.
fn examine(descriptor: RawFd) -> io::Result<libc::stat> {
	let mut status = MaybeUninit::<libc::stat>::uninit();
	// SAFETY: `status` is writable memory of the size `fstat` fills.
	if unsafe { libc::fstat(descriptor, status.as_mut_ptr()) } == -1 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: `fstat` succeeded, so it filled `status`.
	Ok(unsafe { status.assume_init() })
}

/// Says what `descriptor` is when a sandboxed process must not get it, and
/// `None` when it may.
///
/// A sandbox confines the paths a process opens, not the descriptors it is
/// handed. From a directory of the host, `openat` walks the host's own mounts
/// (`..` included), and an `O_PATH` descriptor can be reopened. Only what
/// carries bytes may pass: regular files, pipes, sockets and the character
/// devices that `devices` admits. Anything else is refused, which covers
/// directories of every filesystem, procfs and sysfs too, without a list of
/// them.
///
/// It is async-signal-safe and does not allocate.
///
/// # Errors
///
/// Returns the system's error when `descriptor` cannot be examined. The caller
/// must not start the process then.
pub fn host_access_fault(
	descriptor: RawFd,
	devices: &AdmittedDevices,
) -> io::Result<Option<&'static str>> {
	let status = examine(descriptor)?;
	match status.st_mode & libc::S_IFMT {
		libc::S_IFREG | libc::S_IFIFO | libc::S_IFSOCK => {},
		libc::S_IFCHR if devices.admit(&status) => {},
		libc::S_IFCHR => return Ok(Some(DEVICE)),
		libc::S_IFDIR => return Ok(Some(DIRECTORY)),
		_ => return Ok(Some("not a file, pipe, socket or character device")),
	}

	#[cfg(any(target_os = "linux", target_os = "android"))]
	{
		// SAFETY: `F_GETFL` takes no pointer and changes nothing.
		let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
		if flags == -1 {
			return Err(io::Error::last_os_error());
		}
		if flags & libc::O_PATH != 0 {
			return Ok(Some("a path-only (O_PATH) descriptor"));
		}
	}

	Ok(None)
}

/// Returns what a sandboxed command gets in place of `file`, so that a file it
/// may only read cannot be changed through the descriptor.
///
/// On Linux a descriptor keeps the mount it was opened on, which is the host's
/// writable one. Through `/proc/self/fd` the child could open a read-only
/// descriptor again for writing, and `fchmod` needs no reopening at all. A
/// regular file opened read-only therefore passes as itself only when
/// `admits_write` accepts its real path. Otherwise, and when that path cannot
/// be told, the child gets a copy at the same offset: sealed and in memory, or,
/// for a file above 64 MiB, an unlinked temporary file. Both can be sought like
/// the file itself, which a command such as `head` relies on to leave the rest
/// of its input to the next one. A file above 1 GiB is not copied, whatever
/// part of it is a hole: the copy would fill the disk.
///
/// The copy has its own offset and does not follow later changes to the file.
/// So the substitution belongs where a file is opened, before anything
/// duplicates the descriptor: everyone who shares it then shares the copy. A
/// copy made here is returned unchanged, so the check may be repeated at each
/// launch.
///
/// Other files, and every file on other systems, are returned unchanged. macOS
/// is not affected: opening `/dev/fd/N` there duplicates the descriptor and
/// refuses access it does not have, and Seatbelt judges `fchmod` and the like
/// by the file's path.
///
/// # Errors
///
/// Fails when the file cannot be examined or copied, or is too large to copy.
/// The caller must not start the command then.
pub fn confine_input(file: File, admits_write: impl FnOnce(&Path) -> bool) -> io::Result<File> {
	#[cfg(target_os = "linux")]
	{
		input::confine(file, input::COPY_LIMIT, admits_write)
	}
	#[cfg(not(target_os = "linux"))]
	{
		let _ = admits_write;
		Ok(file)
	}
}

/// The copies behind [`confine_input`].
#[cfg(target_os = "linux")]
mod input {
	use std::{
		fs::{self, File, Metadata},
		io::{self, Seek as _, SeekFrom, Write as _},
		os::{
			fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
			unix::fs::{FileExt as _, MetadataExt as _, PermissionsExt as _},
		},
		path::{Path, PathBuf},
	};

	/// The largest file that is copied into memory.
	pub(super) const COPY_LIMIT: u64 = 64 << 20;
	/// The largest file that is copied at all.
	pub(super) const DISK_COPY_LIMIT: u64 = 1 << 30;
	const BUFFER_SIZE: usize = 256 << 10;
	/// The mode that marks a copy on disk. With no link left, only a process
	/// that has such a file open can reach it, and the sticky bit, which means
	/// nothing on a regular file, tells it from a deleted file of the host.
	const DISK_COPY_MODE: u32 = 0o1400;

	/// A file a sandboxed command may only read is too large to copy for it.
	#[derive(Debug, thiserror::Error)]
	#[error(
		"a sandboxed command gets a copy of an input file it may not write, and this file is above \
		 the {} MiB limit for a copy; pass its path to the command instead",
		.limit >> 20
	)]
	pub(super) struct InputTooLarge {
		/// The largest size that is copied, in bytes.
		pub(super) limit: u64,
	}

	impl From<InputTooLarge> for io::Error {
		fn from(error: InputTooLarge) -> Self {
			Self::new(io::ErrorKind::FileTooLarge, error)
		}
	}

	pub(super) fn confine(
		file: File,
		limit: u64,
		admits_write: impl FnOnce(&Path) -> bool,
	) -> io::Result<File> {
		confine_within(file, limit, DISK_COPY_LIMIT, admits_write)
	}

	/// [`confine`] with a limit of its own for a copy on disk.
	pub(super) fn confine_within(
		file: File,
		limit: u64,
		disk_limit: u64,
		admits_write: impl FnOnce(&Path) -> bool,
	) -> io::Result<File> {
		let status = file.metadata()?;
		if !status.is_file() || !is_read_only(&file)? || is_copy(&file, &status) {
			return Ok(file);
		}
		if real_path(&file, &status).is_some_and(|path| admits_write(&path)) {
			return Ok(file);
		}

		let offset = (&file).stream_position()?;
		if status.len() <= limit
			&& let Some(copy) = copy_to_memory(&file, limit, offset)?
		{
			return Ok(copy);
		}
		// The stated size counts holes, which the copy would fill, so a sparse
		// file is refused before anything is written.
		if status.len() > disk_limit {
			return Err(InputTooLarge { limit: disk_limit }.into());
		}
		// A longer file is copied up to the size it has now, so that a writer
		// cannot keep the copy going. A procfs file states no size to stop at.
		let end = if status.len() > limit {
			status.len()
		} else {
			u64::MAX
		};
		copy_to_disk(&file, end, disk_limit, offset)
	}

	/// Whether `file` is a copy that [`confine`] made.
	fn is_copy(file: &File, status: &Metadata) -> bool {
		// SAFETY: `F_GET_SEALS` takes no pointer and changes nothing. It fails on
		// files that cannot be sealed.
		let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
		let sealed = seals != -1 && seals & libc::F_SEAL_WRITE != 0;
		sealed || (status.nlink() == 0 && status.mode() & 0o7777 == DISK_COPY_MODE)
	}

	fn is_read_only(file: &File) -> io::Result<bool> {
		// SAFETY: `F_GETFL` takes no pointer and changes nothing.
		let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
		if flags == -1 {
			return Err(io::Error::last_os_error());
		}
		Ok(flags & libc::O_ACCMODE == libc::O_RDONLY)
	}

	/// The path `file` was opened by, links resolved, as long as it still names
	/// that file. `None` for a deleted or replaced one.
	fn real_path(file: &File, status: &Metadata) -> Option<PathBuf> {
		let path = fs::read_link(descriptor_path(file)).ok()?;
		let named = fs::symlink_metadata(&path).ok()?;
		(path.is_absolute() && named.dev() == status.dev() && named.ino() == status.ino())
			.then_some(path)
	}

	fn descriptor_path(file: &File) -> String {
		format!("/proc/self/fd/{}", file.as_raw_fd())
	}

	/// Copies `file` to sealed memory and returns it open read-only at `offset`,
	/// or `None` when it holds more than `limit` bytes. The size is found by
	/// reading, because procfs files report none.
	fn copy_to_memory(file: &File, limit: u64, offset: u64) -> io::Result<Option<File>> {
		// SAFETY: the name is a NUL-terminated literal, and the call returns a new
		// descriptor or -1.
		let descriptor = unsafe {
			libc::memfd_create(c"omp-input".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
		};
		if descriptor == -1 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `memfd_create` just returned `descriptor`; nothing else owns it.
		let memory = File::from(unsafe { OwnedFd::from_raw_fd(descriptor) });

		if copy_contents(file, &memory, limit + 1)? > limit {
			return Ok(None);
		}

		let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
		// SAFETY: `F_ADD_SEALS` takes an integer and acts on a descriptor owned
		// here.
		if unsafe { libc::fcntl(memory.as_raw_fd(), libc::F_ADD_SEALS, seals) } == -1 {
			return Err(io::Error::last_os_error());
		}
		reopen_read_only(&memory, offset).map(Some)
	}

	/// Copies `file` up to `end` to an unlinked temporary file and returns it
	/// open read-only at `offset`; one that turns out to hold more than `limit`
	/// bytes is refused. The copy cannot be sealed, so a child may change it,
	/// which reaches only those who read this same input.
	fn copy_to_disk(file: &File, end: u64, limit: u64, offset: u64) -> io::Result<File> {
		// `/tmp` is often held in memory, which a file of this size should not be.
		let disk = tempfile::tempfile_in("/var/tmp").or_else(|_| tempfile::tempfile())?;
		if copy_contents(file, &disk, end.min(limit + 1))? > limit {
			return Err(InputTooLarge { limit }.into());
		}
		disk.set_permissions(fs::Permissions::from_mode(DISK_COPY_MODE))?;
		reopen_read_only(&disk, offset)
	}

	fn reopen_read_only(copy: &File, offset: u64) -> io::Result<File> {
		let mut reopened = File::open(descriptor_path(copy))?;
		reopened.seek(SeekFrom::Start(offset))?;
		Ok(reopened)
	}

	/// Copies `file` from its start up to `end` or its own end, and returns the
	/// number of bytes copied.
	fn copy_contents(file: &File, mut copy: &File, end: u64) -> io::Result<u64> {
		let mut buffer = vec![0; BUFFER_SIZE];
		let mut copied = 0;
		while copied < end {
			let wanted =
				usize::try_from(end - copied).map_or(BUFFER_SIZE, |left| left.min(BUFFER_SIZE));
			let read = read_chunk(file, &mut buffer[..wanted], copied)?;
			if read.is_empty() {
				break;
			}
			copy.write_all(read)?;
			copied += read.len() as u64;
		}
		Ok(copied)
	}

	/// Reads at `position` without moving the offset `file` shares with the
	/// shell. An empty slice is the end of the file.
	fn read_chunk<'b>(file: &File, buffer: &'b mut [u8], position: u64) -> io::Result<&'b [u8]> {
		loop {
			match file.read_at(buffer, position) {
				Ok(read) => return Ok(&buffer[..read]),
				Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
				Err(error) => return Err(error),
			}
		}
	}

	#[cfg(test)]
	mod tests {
		use std::io::Read as _;

		use super::*;

		/// A file of ten digits, open read-only after the third.
		fn digits() -> (tempfile::TempDir, PathBuf, File) {
			let dir = tempfile::tempdir().expect("temporary directory");
			let path = dir.path().canonicalize().expect("real path").join("digits");
			fs::write(&path, "0123456789").expect("write the file");
			let mut file = File::open(&path).expect("open the file");
			file.seek(SeekFrom::Start(3)).expect("seek");
			(dir, path, file)
		}

		fn rest(mut file: &File) -> String {
			let mut text = String::new();
			file.read_to_string(&mut text).expect("read the input");
			text
		}

		#[test]
		fn protected_file_becomes_a_sealed_copy_at_the_same_offset() {
			let (_dir, path, file) = digits();
			let mut copy = confine(file, COPY_LIMIT, |_| false).expect("copy");
			assert_eq!(copy.metadata().expect("status").len(), 10);
			assert_eq!(rest(&copy), "3456789");
			copy.seek(SeekFrom::Start(8)).expect("seek");
			assert_eq!(rest(&copy), "89");

			assert!(is_read_only(&copy).expect("flags"));
			if let Ok(mut reopened) = File::options().write(true).open(descriptor_path(&copy)) {
				assert!(reopened.write_all(b"changed").is_err());
				assert!(reopened.set_len(0).is_err());
			}
			assert_eq!(fs::read_to_string(path).expect("read"), "0123456789");
		}

		#[test]
		fn admitted_and_writable_files_pass_as_themselves() {
			let (_dir, path, file) = digits();
			let inode = file.metadata().expect("status").ino();
			let passed = confine(file, COPY_LIMIT, |real| real == path).expect("pass");
			assert_eq!(passed.metadata().expect("status").ino(), inode);

			let output = File::options()
				.append(true)
				.open(&path)
				.expect("open for writing");
			let passed = confine(output, COPY_LIMIT, |_| false).expect("pass");
			assert_eq!(passed.metadata().expect("status").ino(), inode);
		}

		#[test]
		fn file_without_a_known_path_is_copied() {
			let (_dir, path, file) = digits();
			fs::remove_file(path).expect("remove the file");
			let inode = file.metadata().expect("status").ino();
			let device = file.metadata().expect("status").dev();
			let copy = confine(file, COPY_LIMIT, |_| true).expect("copy");
			let status = copy.metadata().expect("status");
			assert_ne!((status.dev(), status.ino()), (device, inode));
			assert_eq!(rest(&copy), "3456789");
		}

		#[test]
		fn file_above_the_limit_becomes_an_unlinked_copy_that_can_be_sought() {
			let (_dir, path, file) = digits();
			let mut copy = confine(file, 9, |_| false).expect("copy");
			assert!(is_read_only(&copy).expect("flags"));
			assert_eq!(copy.metadata().expect("status").nlink(), 0);
			assert_eq!(rest(&copy), "3456789");
			copy.seek(SeekFrom::Start(8)).expect("seek");
			assert_eq!(rest(&copy), "89");

			// Even an owner who changes the mode reaches only the copy.
			copy
				.set_permissions(fs::Permissions::from_mode(0o600))
				.expect("change the copy's mode");
			File::options()
				.write(true)
				.open(descriptor_path(&copy))
				.and_then(|mut reopened| reopened.write_all(b"changed"))
				.expect("write the copy");
			assert_eq!(fs::read_to_string(path).expect("read"), "0123456789");
		}

		/// Copying a copy again would give each later command an offset of its
		/// own.
		#[test]
		fn copies_pass_as_themselves() {
			for limit in [COPY_LIMIT, 9] {
				let (_dir, _path, file) = digits();
				let copy = confine(file, limit, |_| false).expect("copy");
				let inode = copy.metadata().expect("status").ino();
				let duplicate = copy.try_clone().expect("duplicate");
				let again = confine(duplicate, limit, |_| false).expect("pass");
				assert_eq!(again.metadata().expect("status").ino(), inode);
				assert_eq!(rest(&again), "3456789");
				assert_eq!(rest(&copy), "", "one offset, limit {limit}");
			}
		}

		/// A copy never takes more of the disk than the limit: a file whose size
		/// says so, a sparse one included, is refused before anything is written,
		/// and one that states no size when the limit is reached. A file the
		/// command may write needs no copy and passes at any size.
		#[test]
		fn file_above_the_disk_limit_is_refused_with_the_limit_named() {
			let (_dir, path, file) = digits();
			assert_eq!(
				rest(&confine_within(file, 4, 10, |_| false).expect("at the limit")),
				"3456789"
			);
			File::options()
				.write(true)
				.open(&path)
				.and_then(|sparse| sparse.set_len(DISK_COPY_LIMIT + 1))
				.expect("make a sparse file");
			let open = || File::open(&path).expect("open the file");
			let error = confine(open(), COPY_LIMIT, |_| false).expect_err("too large");
			assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
			assert!(error.to_string().contains("1024 MiB limit"), "{error}");
			confine(open(), COPY_LIMIT, |_| true).expect("a writable file passes");

			let unsized_file = File::open("/proc/version").expect("procfs file");
			let error = confine_within(unsized_file, 4, 8, |_| false).expect_err("too large");
			assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
		}

		/// Its size reads as zero, so only reading finds the contents.
		#[test]
		fn procfs_file_is_copied_whole() {
			let file = File::open("/proc/version").expect("procfs file");
			let copy = confine(file, COPY_LIMIT, |_| false).expect("copy");
			assert_eq!(rest(&copy), fs::read_to_string("/proc/version").expect("read"));
		}
	}
}

/// Makes the spawn of `command` fail when a standard stream it was given, or
/// inherits, is one that [`host_access_fault`] names. The check runs in the
/// child, so it sees the streams however the caller sets them later. A
/// directory is reported as `EISDIR`, anything else as `EACCES`. `devices` is
/// what [`crate::ExecutionParameters::stream_devices`] says for the run.
pub fn refuse_host_access_stdio(command: &mut process::Command, devices: AdmittedDevices) {
	// SAFETY: the closure only makes async-signal-safe calls, takes no lock and
	// does not allocate: both kinds of error it returns hold a plain `errno`.
	unsafe {
		command.pre_exec(move || {
			for descriptor in libc::STDIN_FILENO..=libc::STDERR_FILENO {
				if let Some(kind) = host_access_fault(descriptor, &devices)? {
					let errno = if kind == DIRECTORY {
						libc::EISDIR
					} else {
						libc::EACCES
					};
					return Err(io::Error::from_raw_os_error(errno));
				}
			}
			Ok(())
		});
	}
}

fn pre_exec_take_foreground() -> Result<(), io::Error> {
	use crate::sys;

	sys::terminal::move_self_to_foreground()?;
	Ok(())
}

/// Renders the setsid failure once into the `io::Error` that `pre_exec`
/// reports (ADR 0035 / PR #411 pattern).
fn session_leader_fault(cause: impl std::fmt::Display) -> io::Error {
	io::Error::other(format!("failed to become session leader: {cause}"))
}

fn pre_exec_lead_session() -> Result<(), io::Error> {
	if let Err(e) = nix::unistd::setsid() {
		return Err(session_leader_fault(e));
	}

	#[cfg(not(target_os = "macos"))]
	let control = libc::TIOCSCTTY;
	#[cfg(target_os = "macos")]
	let control: u64 = libc::TIOCSCTTY.into();

	// SAFETY:
	// This is calling a libc function to set the controlling terminal.
	let result = unsafe { libc::ioctl(0, control, 0) };
	if result != 0 {
		return Err(io::Error::other("failed to set controlling terminal"));
	}

	Ok(())
}

fn pre_exec_detach_session() -> Result<(), io::Error> {
	match nix::unistd::setsid() {
		Ok(_) | Err(Errno::EPERM) => Ok(()),
		Err(errno) => Err(io::Error::from_raw_os_error(errno as i32)),
	}
}

fn pre_exec_detach_session_reparent() -> Result<(), io::Error> {
	// New session first: drop any controlling terminal. Ignore EPERM, which means
	// the child is already a session leader from an outer policy.
	match nix::unistd::setsid() {
		Ok(_) | Err(Errno::EPERM) => {},
		Err(errno) => return Err(io::Error::from_raw_os_error(errno as i32)),
	}

	// Double-fork: the intermediate child — the pid the parent's spawn machinery
	// tracks — exits immediately, so the grandchild that goes on to `exec` the
	// operand reparents to init (PID 1) and is no longer a descendant of the
	// shell. This is what lets `nohup cmd &` survive the host's descendant-walk
	// teardown without relying on an external `setsid(1)` binary.
	//
	// SAFETY: the post-`fork` child here is single-threaded, and only
	// async-signal-safe primitives (`fork`, `_exit`) run before `exec`.
	let pid = unsafe { libc::fork() };
	if pid < 0 {
		return Err(io::Error::last_os_error());
	}
	if pid > 0 {
		// Intermediate parent: exit now to orphan the grandchild. `_exit` avoids
		// running atexit handlers or flushing inherited buffers in the fork.
		// SAFETY: this post-fork intermediate child must terminate without
		// running destructors or touching inherited buffered state.
		unsafe { libc::_exit(0) };
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::{
		fs::File,
		os::{fd::AsRawFd, unix::net::UnixStream},
	};

	use super::{AdmittedDevices, DEVICE, DIRECTORY, RunTerminals, host_access_fault};
	use crate::openfiles::OpenFile;

	fn fault(descriptor: &impl AsRawFd) -> Option<&'static str> {
		host_access_fault(descriptor.as_raw_fd(), &AdmittedDevices::harmless())
			.expect("examine an open descriptor")
	}

	/// Devices are told by number: the harmless ones pass, a terminal does not,
	/// except as a standard stream of the run it was made for.
	#[test]
	fn a_terminal_passes_only_as_a_stream_of_its_own_run() {
		for name in ["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"] {
			assert_eq!(fault(&File::open(name).expect("device")), None, "{name}");
		}
		let own = nix::pty::openpty(None, None).expect("pseudo-terminal");
		let kept = nix::pty::openpty(None, None).expect("pseudo-terminal");
		assert_eq!(fault(&own.slave), Some(DEVICE));

		let mut run = RunTerminals::default();
		let stream = OpenFile::from(File::from(own.slave.try_clone().expect("duplicate")));
		for descriptor in 0..=2 {
			run.record(descriptor, &stream);
		}
		let devices = AdmittedDevices::for_streams(&run);
		let judge = |terminal: &std::os::fd::OwnedFd| {
			host_access_fault(terminal.as_raw_fd(), &devices).expect("examine")
		};
		assert_eq!(judge(&own.slave), None, "the run's own terminal");
		assert_eq!(judge(&kept.slave), Some(DEVICE), "another terminal");
	}

	#[test]
	fn only_descriptors_that_carry_bytes_may_pass() {
		let (reader, writer) = std::io::pipe().expect("pipe");
		let (socket, _peer) = UnixStream::pair().expect("socket pair");
		assert_eq!(fault(&tempfile::tempfile().expect("regular file")), None);
		assert_eq!(fault(&reader), None);
		assert_eq!(fault(&writer), None);
		assert_eq!(fault(&socket), None);
		assert_eq!(fault(&File::open("/dev/null").expect("null device")), None);
		assert_eq!(fault(&File::open("/").expect("root directory")), Some(DIRECTORY));
		assert!(
			host_access_fault(-1, &AdmittedDevices::harmless()).is_err(),
			"a closed number is not admitted"
		);
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn process_directories_and_path_only_descriptors_may_not_pass() {
		use std::os::unix::fs::OpenOptionsExt as _;

		assert_eq!(fault(&File::open("/proc/self").expect("process directory")), Some(DIRECTORY));
		let path_only = File::options()
			.read(true)
			.custom_flags(libc::O_PATH)
			.open("/dev/null")
			.expect("path-only descriptor");
		assert!(fault(&path_only).is_some());
	}
}
