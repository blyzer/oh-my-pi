//! The file mode creation mask of the process.

use std::sync::LazyLock;
#[cfg(unix)]
use std::{
	fs::{File, OpenOptions, Permissions},
	io,
	os::{
		fd::RawFd,
		unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
	},
	path::Path,
};

/// The umask this process started with.
///
/// It belongs to all threads, and the system call that tells it also changes
/// it, so it is asked for once and nothing in the shell sets it. Linux tells it
/// in `/proc` without a change. macOS has no such place: there the call sets
/// the strictest mask for an instant, so that a file another thread creates
/// meanwhile is closed to others and never open to more.
#[must_use]
pub fn process_umask() -> u32 {
	static UMASK: LazyLock<u32> = LazyLock::new(read);
	*UMASK
}

/// Whether the umask of this process takes permissions from a new file made
/// with `mode`. The umask of a session can be looser, and its files get the
/// rest afterwards.
#[cfg(unix)]
#[must_use]
pub fn process_umask_narrows(mode: u32) -> bool {
	mode & 0o777 & process_umask() != 0
}

/// Whether new entries of `directory` get their permissions from a default ACL.
/// The kernel leaves the umask out then.
///
/// # Errors
///
/// When the system does not say. The caller must take the stricter mode then.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn has_default_acl(directory: &Path) -> io::Result<bool> {
	use std::{ffi::CString, os::unix::ffi::OsStrExt as _, ptr};

	let path = CString::new(directory.as_os_str().as_bytes())?;
	// SAFETY: two live, NUL-terminated strings, and no buffer for a size of zero.
	let size = unsafe {
		libc::getxattr(path.as_ptr(), c"system.posix_acl_default".as_ptr(), ptr::null_mut(), 0)
	};
	if size >= 0 {
		return Ok(true);
	}
	let error = io::Error::last_os_error();
	match error.raw_os_error() {
		Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(false),
		_ => Err(error),
	}
}

/// Whether new entries of `directory` get their permissions from a default ACL.
/// Only Linux has these; the ACLs of macOS leave the mode and the umask alone.
///
/// # Errors
///
/// Never here.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
pub const fn has_default_acl(_directory: &Path) -> io::Result<bool> {
	Ok(false)
}

/// Gives `file`, which the caller just made in `directory` with an exclusive
/// open, the whole `mode`. It goes through the descriptor, so a name that
/// changed meanwhile does not matter, and where it is refused the stricter mode
/// stays.
#[cfg(unix)]
fn widen_new_file(file: &File, directory: &Path, mode: u32) {
	if matches!(has_default_acl(directory), Ok(false)) {
		let _ = file.set_permissions(Permissions::from_mode(mode & 0o777));
	}
}

/// [`open_creating`]'s last step for a file made relative to the open
/// `directory`: gives it the whole `mode`, unless a default ACL decides.
#[cfg(unix)]
pub fn widen_new_file_at(file: &File, directory: RawFd, mode: u32) {
	// A descriptor opened with `O_PATH` has no attributes of its own. This path
	// is read on Linux only, where it stands for the directory itself.
	widen_new_file(file, Path::new(&format!("/proc/self/fd/{directory}")), mode);
}

/// Opens `path` with `options`, which can create it. A file made here gets
/// `mode`, whatever the umask of the process; one that is there keeps its own.
///
/// A file made through a link that led nowhere stays with the stricter mode:
/// nothing tells then that it is new.
#[cfg(unix)]
pub fn open_creating(options: &OpenOptions, path: &Path, mode: u32) -> io::Result<File> {
	let mut options = options.clone();
	options.mode(mode);
	if process_umask_narrows(mode) {
		match options.clone().create_new(true).open(path) {
			Ok(file) => {
				let directory = path
					.parent()
					.filter(|parent| !parent.as_os_str().is_empty())
					.unwrap_or(Path::new("."));
				widen_new_file(&file, directory, mode);
				return Ok(file);
			},
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
			Err(error) => return Err(error),
		}
	}
	options.open(path)
}

#[cfg(unix)]
fn read() -> u32 {
	#[cfg(any(target_os = "linux", target_os = "android"))]
	if let Some(mask) = std::fs::read_to_string("/proc/self/status")
		.ok()
		.as_deref()
		.and_then(|status| status.lines().find_map(|line| line.strip_prefix("Umask:")))
		.and_then(|mask| u32::from_str_radix(mask.trim(), 8).ok())
	{
		return mask;
	}
	use nix::sys::stat::{Mode, umask};

	let mask = umask(Mode::from_bits_truncate(0o077));
	umask(mask);
	u32::from(mask.bits())
}

#[cfg(not(unix))]
const fn read() -> u32 {
	0o022
}
