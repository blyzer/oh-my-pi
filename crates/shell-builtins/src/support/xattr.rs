//! Minimal extended-attribute probes used by `ls` and `mkdir`.

#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::{ffi, io, ptr};

/// Returns whether a path has at least one extended ACL or attribute.
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
pub(crate) fn has_acl(path: impl AsRef<Path>) -> bool {
	#[cfg(target_os = "linux")]
	return list_xattrs(path.as_ref()).is_ok_and(|names| !names.is_empty());
	#[cfg(not(target_os = "linux"))]
	{
		let _ = path;
		false
	}
}

/// Returns whether Linux's `security.capability` extended attribute is present.
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
pub(crate) fn has_security_cap_acl(path: impl AsRef<Path>) -> bool {
	#[cfg(target_os = "linux")]
	return list_xattrs(path.as_ref()).is_ok_and(|names| {
		names
			.split(|byte| *byte == 0)
			.any(|name| name == b"security.capability")
	});
	#[cfg(not(target_os = "linux"))]
	{
		let _ = path;
		false
	}
}

/// Extracts inherited owner, group, and other permission bits from a Linux
/// default ACL.
#[cfg(target_os = "linux")]
pub(crate) fn get_acl_perm_bits_from_xattr(path: impl AsRef<Path>) -> u32 {
	get_xattr(path.as_ref(), b"system.posix_acl_default\0")
		.ok()
		.and_then(|value| parse_default_acl_permissions(&value))
		.unwrap_or(0)
}

#[cfg(target_os = "linux")]
fn path_cstring(path: &Path) -> io::Result<ffi::CString> {
	use std::os::unix::ffi::OsStrExt;
	ffi::CString::new(path.as_os_str().as_bytes())
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
}

#[cfg(target_os = "linux")]
fn list_xattrs(path: &Path) -> io::Result<Vec<u8>> {
	let path = path_cstring(path)?;
	// SAFETY: the C path is valid and a null buffer with length zero performs a
	// size query.
	let size = unsafe { libc::listxattr(path.as_ptr(), ptr::null_mut(), 0) };
	if size < 0 {
		return Err(io::Error::last_os_error());
	}
	if size == 0 {
		return Ok(Vec::new());
	}
	let mut names = vec![0_u8; size as usize];
	// SAFETY: `names` is writable for its full reported capacity.
	let read = unsafe { libc::listxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
	if read < 0 {
		return Err(io::Error::last_os_error());
	}
	names.truncate(read as usize);
	Ok(names)
}

#[cfg(target_os = "linux")]
fn get_xattr(path: &Path, name: &[u8]) -> io::Result<Vec<u8>> {
	let path = path_cstring(path)?;
	let name = ffi::CStr::from_bytes_with_nul(name)
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid attribute name"))?;
	// SAFETY: both C strings are valid; a null value pointer performs a size query.
	let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), ptr::null_mut(), 0) };
	if size < 0 {
		return Err(io::Error::last_os_error());
	}
	let mut value = vec![0_u8; size as usize];
	// SAFETY: `value` is writable for the queried size and all pointers remain
	// live.
	let read = unsafe {
		libc::getxattr(path.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len())
	};
	if read < 0 {
		return Err(io::Error::last_os_error());
	}
	value.truncate(read as usize);
	Ok(value)
}

#[cfg(target_os = "linux")]
fn parse_default_acl_permissions(value: &[u8]) -> Option<u32> {
	const ACL_USER_OBJ: u16 = 0x01;
	const ACL_GROUP_OBJ: u16 = 0x04;
	const ACL_MASK: u16 = 0x10;
	const ACL_OTHER: u16 = 0x20;
	if value.len() < 4 || u32::from_le_bytes(value[..4].try_into().ok()?) != 2 {
		return None;
	}
	let mut owner = None;
	let mut group = None;
	let mut mask = None;
	let mut other = None;
	for entry in value[4..].chunks_exact(8) {
		let tag = u16::from_le_bytes([entry[0], entry[1]]);
		let permissions = u32::from(u16::from_le_bytes([entry[2], entry[3]]) & 0o7);
		match tag {
			ACL_USER_OBJ => owner = Some(permissions),
			ACL_GROUP_OBJ => group = Some(permissions),
			ACL_MASK => mask = Some(permissions),
			ACL_OTHER => other = Some(permissions),
			_ => {},
		}
	}
	Some((owner? << 6) | (mask.or(group)? << 3) | other?)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use super::*;

	#[test]
	fn parses_default_acl_mode_bits() {
		let mut value = 2_u32.to_le_bytes().to_vec();
		for (tag, permissions) in [(1_u16, 7_u16), (4, 5), (16, 4), (32, 1)] {
			value.extend_from_slice(&tag.to_le_bytes());
			value.extend_from_slice(&permissions.to_le_bytes());
			value.extend_from_slice(&u32::MAX.to_le_bytes());
		}
		assert_eq!(parse_default_acl_permissions(&value), Some(0o741));
	}
}

/// Reads every extended attribute on `path` into an owned map.
///
/// `mv` captures a directory's attributes before a cross-filesystem copy and
/// replays them onto the destination, so the map owns its bytes: the source
/// is gone by the time [`apply_xattrs`] runs.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "redox"))))]
pub(crate) fn retrieve_xattrs(
	path: impl AsRef<std::path::Path>,
) -> std::io::Result<omp_core::FastHashMap<std::ffi::OsString, Vec<u8>>> {
	#[cfg(target_os = "linux")]
	{
		use std::os::unix::ffi::OsStrExt;
		let path = path.as_ref();
		let mut attributes = omp_core::FastHashMap::default();
		// `listxattr` returns the names concatenated, each NUL-terminated, so
		// the split yields one trailing empty slice that is not a name.
		for name in list_xattrs(path)?.split(|byte| *byte == 0) {
			if name.is_empty() {
				continue;
			}
			let mut terminated = Vec::with_capacity(name.len().saturating_add(1));
			terminated.extend_from_slice(name);
			terminated.push(0);
			let value = get_xattr(path, &terminated)?;
			attributes.insert(std::ffi::OsStr::from_bytes(name).to_owned(), value);
		}
		Ok(attributes)
	}
	#[cfg(not(target_os = "linux"))]
	{
		let _ = path;
		Ok(omp_core::FastHashMap::default())
	}
}

/// Writes `xattrs` onto `path`, replacing any attribute of the same name.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "redox"))))]
pub(crate) fn apply_xattrs(
	path: impl AsRef<std::path::Path>,
	xattrs: omp_core::FastHashMap<std::ffi::OsString, Vec<u8>>,
) -> std::io::Result<()> {
	#[cfg(target_os = "linux")]
	{
		use std::os::unix::ffi::OsStrExt;
		let path = path.as_ref();
		for (name, value) in xattrs {
			set_xattr(path, name.as_bytes(), &value)?;
		}
		Ok(())
	}
	#[cfg(not(target_os = "linux"))]
	{
		let _ = (path, xattrs);
		Ok(())
	}
}

/// Copies every extended attribute from `from` onto `to`.
///
/// Raw OS errors propagate unchanged; callers that move across filesystems
/// match on `EOPNOTSUPP` to tolerate a destination without xattr support.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "redox"))))]
pub(crate) fn copy_xattrs(
	from: impl AsRef<std::path::Path>,
	to: impl AsRef<std::path::Path>,
) -> std::io::Result<()> {
	apply_xattrs(to, retrieve_xattrs(from)?)
}

#[cfg(target_os = "linux")]
fn set_xattr(path: &Path, name: &[u8], value: &[u8]) -> io::Result<()> {
	let path = path_cstring(path)?;
	let name = ffi::CString::new(name)
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid attribute name"))?;
	// SAFETY: both C strings are valid and `value` is readable for its length.
	let status = unsafe {
		libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
	};
	if status < 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// Copies every extended attribute of the open file `from` onto the open file
/// `to` (`cp --preserve=xattr`). Both ends are descriptors, so neither can be
/// redirected by a link swapped in after it was opened.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn copy_xattrs_fd(from: &std::fs::File, to: &std::fs::File) -> std::io::Result<()> {
	let names = fd::list(from)?;
	for name in names
		.split(|byte| *byte == 0)
		.filter(|name| !name.is_empty())
	{
		let name = std::ffi::CString::new(name).map_err(std::io::Error::other)?;
		let value = fd::get(from, &name)?;
		fd::set(to, &name, &value)?;
	}
	Ok(())
}

/// Extended attributes are copied only on Linux and macOS.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(crate) fn copy_xattrs_fd(_from: &std::fs::File, _to: &std::fs::File) -> std::io::Result<()> {
	Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Reads the extended attribute `name` of an open file.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) fn get_xattr_fd(
	file: &std::fs::File,
	name: &std::ffi::CStr,
) -> std::io::Result<Vec<u8>> {
	fd::get(file, name)
}

/// Sets the extended attribute `name` of an open file.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) fn set_xattr_fd(
	file: &std::fs::File,
	name: &std::ffi::CStr,
	value: &[u8],
) -> std::io::Result<()> {
	fd::set(file, name, value)
}

/// Descriptor-based `flistxattr`, `fgetxattr` and `fsetxattr`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fd {
	use std::{
		ffi::CStr,
		fs::File,
		io,
		os::fd::{AsRawFd, RawFd},
	};

	/// Fills a buffer through `fill`, which returns the bytes written (or the
	/// size needed for an empty buffer), growing it when it raced a change.
	fn sized(mut fill: impl FnMut(&mut [u8]) -> libc::ssize_t) -> io::Result<Vec<u8>> {
		loop {
			let Ok(len) = usize::try_from(fill(&mut [])) else {
				return Err(io::Error::last_os_error());
			};
			let mut buf = vec![0_u8; len];
			if let Ok(got) = usize::try_from(fill(&mut buf)) {
				buf.truncate(got);
				return Ok(buf);
			}
			let error = io::Error::last_os_error();
			if error.raw_os_error() != Some(libc::ERANGE) {
				return Err(error);
			}
		}
	}

	pub(super) fn list(file: &File) -> io::Result<Vec<u8>> {
		let fd = file.as_raw_fd();
		sized(|buf| list_raw(fd, buf))
	}

	pub(super) fn get(file: &File, name: &CStr) -> io::Result<Vec<u8>> {
		let fd = file.as_raw_fd();
		sized(|buf| get_raw(fd, name, buf))
	}

	pub(super) fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
		if set_raw(file.as_raw_fd(), name, value) == 0 {
			Ok(())
		} else {
			Err(io::Error::last_os_error())
		}
	}

	#[cfg(target_os = "linux")]
	fn list_raw(fd: RawFd, buf: &mut [u8]) -> libc::ssize_t {
		// SAFETY: `fd` is open for the call and `buf` is writable for its length.
		unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast(), buf.len()) }
	}

	#[cfg(target_os = "macos")]
	fn list_raw(fd: RawFd, buf: &mut [u8]) -> libc::ssize_t {
		// SAFETY: `fd` is open for the call and `buf` is writable for its length.
		unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast(), buf.len(), 0) }
	}

	#[cfg(target_os = "linux")]
	fn get_raw(fd: RawFd, name: &CStr, buf: &mut [u8]) -> libc::ssize_t {
		// SAFETY: `fd` is open, `name` is NUL-terminated and `buf` is writable for
		// its length.
		unsafe { libc::fgetxattr(fd, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) }
	}

	#[cfg(target_os = "macos")]
	fn get_raw(fd: RawFd, name: &CStr, buf: &mut [u8]) -> libc::ssize_t {
		// SAFETY: `fd` is open, `name` is NUL-terminated and `buf` is writable for
		// its length.
		unsafe { libc::fgetxattr(fd, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) }
	}

	#[cfg(target_os = "linux")]
	fn set_raw(fd: RawFd, name: &CStr, value: &[u8]) -> libc::c_int {
		// SAFETY: `fd` is open, `name` is NUL-terminated and `value` is readable
		// for its length.
		unsafe { libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0) }
	}

	#[cfg(target_os = "macos")]
	fn set_raw(fd: RawFd, name: &CStr, value: &[u8]) -> libc::c_int {
		// SAFETY: `fd` is open, `name` is NUL-terminated and `value` is readable
		// for its length.
		unsafe { libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) }
	}
}
