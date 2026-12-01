//! Descriptor helpers for `dd` (ADR 0054 slice 5): `lseek`, `fstat`,
//! `fsync`, `ftruncate` and readiness polling, on the command's own standard
//! streams or on a file the command opened.

use std::{
	io::{self, SeekFrom},
	os::fd::{AsRawFd as _, BorrowedFd},
};

use omp_shell::openfiles::OpenFile;

/// What `fstat` reports that `dd` needs: whether the descriptor is a regular
/// file, and its size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StreamStat {
	pub(crate) regular: bool,
	pub(crate) size:    u64,
}

/// `lseek` on a standard stream. A stream with no descriptor (an in-process
/// pipe) is not seekable.
pub(crate) fn seek_stream(file: &OpenFile, pos: SeekFrom) -> io::Result<u64> {
	let fd = file
		.try_borrow_as_fd()
		.map_err(|_| io::Error::from_raw_os_error(libc::ESPIPE))?;
	let pos = match pos {
		SeekFrom::Start(offset) => rustix::fs::SeekFrom::Start(offset),
		SeekFrom::End(offset) => rustix::fs::SeekFrom::End(offset),
		SeekFrom::Current(offset) => rustix::fs::SeekFrom::Current(offset),
	};
	Ok(rustix::fs::seek(fd, pos)?)
}

/// `fstat` on a descriptor.
pub(crate) fn stat_fd(fd: BorrowedFd<'_>) -> io::Result<StreamStat> {
	let stat = rustix::fs::fstat(fd)?;
	let kind = rustix::fs::FileType::from_raw_mode(stat.st_mode as _);
	Ok(StreamStat {
		regular: kind == rustix::fs::FileType::RegularFile,
		size:    u64::try_from(stat.st_size).unwrap_or(0),
	})
}

/// `fstat` on a standard stream. A stream with no descriptor is not a regular
/// file.
pub(crate) fn stat_stream(file: &OpenFile) -> io::Result<StreamStat> {
	match file.try_borrow_as_fd() {
		Ok(fd) => stat_fd(fd),
		Err(_) => Ok(StreamStat { regular: false, size: 0 }),
	}
}

/// `fsync` or `fdatasync` on a standard stream. A stream with no descriptor
/// has nothing to flush.
pub(crate) fn sync_stream(file: &OpenFile, data_only: bool) -> io::Result<()> {
	let Ok(fd) = file.try_borrow_as_fd() else {
		return Ok(());
	};
	#[cfg(not(target_vendor = "apple"))]
	{
		if data_only {
			return Ok(rustix::fs::fdatasync(fd)?);
		}
	}
	#[cfg(target_vendor = "apple")]
	let _ = data_only;
	Ok(rustix::fs::fsync(fd)?)
}

/// `ftruncate` on a standard stream.
pub(crate) fn truncate_stream(file: &OpenFile, len: u64) -> io::Result<()> {
	let fd = file
		.try_borrow_as_fd()
		.map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
	Ok(rustix::fs::ftruncate(fd, len)?)
}

/// Waits up to `timeout_ms` for `fd` to have input or to fail, so a read that
/// would block can check for cancellation between waits.
pub(crate) fn poll_readable(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<()> {
	let mut pollfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
	// SAFETY: `pollfd` is one valid entry for the call, and `fd` is open for as
	// long as it is borrowed.
	let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
	if ready < 0 {
		let error = io::Error::last_os_error();
		if error.kind() == io::ErrorKind::Interrupted {
			return Ok(());
		}
		return Err(error);
	}
	Ok(())
}
