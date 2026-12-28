//! Stops a child process from inheriting descriptors its launch did not
//! declare.
//!
//! Rust opens its own descriptors close-on-exec, but a descriptor that a C
//! library, a parent process or a deliberate `dup2` left inheritable reaches
//! every child. For a sandboxed child that is an escape: an inherited
//! descriptor keeps its access whatever the sandbox policy says.
//!
//! The seal belongs in the launch, not in a helper that runs after `exec`. The
//! shell passes process-substitution descriptors on purpose, and a helper
//! cannot tell those from a leak. Only the launch knows which numbers it
//! declared.

use std::{
	io,
	os::{fd::RawFd, unix::process::CommandExt},
	process::Command,
};

/// Marks every descriptor above 2 that is not in `declared` close-on-exec in
/// the child that `command` spawns.
///
/// `declared` holds descriptor numbers as the child sees them, in any order.
/// Duplicates, numbers that are not open and numbers below 3 are accepted and
/// have no effect. Descriptors 0 to 2 are never touched.
///
/// A declared descriptor is left exactly as it is. If it is already
/// close-on-exec, the seal does not clear the flag and the child does not get
/// it: whoever maps a descriptor is responsible for making it inheritable.
///
/// # Ordering
///
/// Call this after every other [`CommandExt::pre_exec`] closure that creates or
/// maps descriptors. Closures run in registration order, so a descriptor that a
/// later closure creates is not sealed.
///
/// The seal sets close-on-exec and does not close. `std` reports a failed
/// `exec` through a descriptor of its own that must stay open until then, and
/// that one is close-on-exec already.
///
/// # Failure
///
/// If the open descriptors cannot be enumerated or marked, the spawn fails with
/// the operating system's error. The child never runs unsealed.
pub fn seal_undeclared(command: &mut Command, declared: Vec<RawFd>) {
	let declared = normalize(declared);
	let mut scratch = platform::scratch();
	// SAFETY: the closure runs in the forked child, where another thread of the
	// parent may have held any lock, the allocator's included. It only makes
	// system calls through thin wrappers and does arithmetic on memory that was
	// allocated above, in the parent. It takes no lock, and its errors carry an
	// `errno` value, which `io::Error` stores without allocating.
	unsafe {
		command.pre_exec(move || platform::seal(&declared, &mut scratch));
	}
}

/// Sorts and dedupes `declared` and drops the numbers the seal never touches,
/// so that the child only has to walk or binary-search the list.
fn normalize(mut declared: Vec<RawFd>) -> Vec<RawFd> {
	declared.retain(|&descriptor| descriptor > libc::STDERR_FILENO);
	declared.sort_unstable();
	declared.dedup();
	declared
}

/// Marks one descriptor close-on-exec unless it is standard or in the sorted
/// `declared`. A number that is not open is not an error. Async-signal-safe.
fn seal_one(descriptor: RawFd, declared: &[RawFd]) -> io::Result<()> {
	if descriptor <= libc::STDERR_FILENO || declared.binary_search(&descriptor).is_ok() {
		return Ok(());
	}
	// SAFETY: `fcntl` with `F_GETFD` and `F_SETFD` takes no pointers and changes
	// only the flags of a descriptor in this process's own table.
	let result = unsafe {
		let flags = libc::fcntl(descriptor, libc::F_GETFD);
		if flags == -1 || flags & libc::FD_CLOEXEC != 0 {
			flags
		} else {
			libc::fcntl(descriptor, libc::F_SETFD, flags | libc::FD_CLOEXEC)
		}
	};
	if result != -1 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	if error.raw_os_error() == Some(libc::EBADF) {
		return Ok(());
	}
	Err(error)
}

#[cfg(target_os = "linux")]
mod platform {
	use std::{ffi::CStr, io, os::fd::RawFd};

	/// Offset of `d_reclen` in the kernel's `struct linux_dirent64`, after the
	/// 64-bit `d_ino` and `d_off`.
	const RECORD_LENGTH_OFFSET: usize = 16;
	/// Offset of `d_name`, after the 16-bit `d_reclen` and the 8-bit `d_type`.
	const NAME_OFFSET: usize = 19;

	/// Allocates the directory buffer for [`seal_listed`]. The listing is read
	/// in as many rounds as it needs, so the size does not limit the number of
	/// descriptors.
	pub(super) fn scratch() -> Vec<u8> {
		vec![0; 4096]
	}

	/// Seals with `close_range`, or from `/proc/self/fd` on a kernel without it.
	pub(super) fn seal(declared: &[RawFd], scratch: &mut [u8]) -> io::Result<()> {
		match seal_ranges(declared) {
			// `EPERM`: a container seccomp profile that predates the call. `ENOSYS`: before Linux 5.9.
			// `EINVAL`: before 5.11, where the call exists without `CLOSE_RANGE_CLOEXEC`.
			Err(error)
				if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)) =>
			{
				seal_listed(declared, scratch)
			},
			result => result,
		}
	}

	/// Marks the gaps between the sorted `declared` descriptors.
	fn seal_ranges(declared: &[RawFd]) -> io::Result<()> {
		let mut first = libc::STDERR_FILENO as libc::c_uint + 1;
		for &descriptor in declared {
			let descriptor = descriptor as libc::c_uint;
			if descriptor > first {
				seal_range(first, descriptor - 1)?;
			}
			first = descriptor + 1;
		}
		seal_range(first, libc::c_uint::MAX)
	}

	/// Marks every open descriptor from `first` to `last`, both included.
	fn seal_range(first: libc::c_uint, last: libc::c_uint) -> io::Result<()> {
		// SAFETY: `close_range` takes three integers. With `CLOSE_RANGE_CLOEXEC`
		// it closes nothing and only sets flags in this process's own table. The
		// raw call is used because not every supported libc has the wrapper.
		let result = unsafe {
			libc::syscall(
				libc::SYS_close_range,
				first as libc::c_ulong,
				last as libc::c_ulong,
				libc::CLOSE_RANGE_CLOEXEC as libc::c_ulong,
			)
		};
		if result == -1 {
			return Err(io::Error::last_os_error());
		}
		Ok(())
	}

	/// Marks what `/proc/self/fd` lists. The work is bounded by the number of
	/// open descriptors, not by `RLIMIT_NOFILE`, which can be a billion. It also
	/// finds descriptors above a limit that was lowered after they were opened.
	/// Without a mounted `/proc` it fails, and the spawn with it.
	pub(super) fn seal_listed(declared: &[RawFd], scratch: &mut [u8]) -> io::Result<()> {
		// SAFETY: the path is a NUL-terminated literal, and `open` is
		// async-signal-safe.
		let directory = unsafe {
			libc::open(c"/proc/self/fd".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
		};
		if directory == -1 {
			return Err(io::Error::last_os_error());
		}
		let result = seal_entries(directory, declared, scratch);
		// SAFETY: `directory` was opened above and nothing else owns it.
		unsafe { libc::close(directory) };
		result
	}

	/// Reads `directory` to its end and marks each descriptor it names. Uses
	/// `getdents64` directly because `opendir` allocates.
	fn seal_entries(directory: RawFd, declared: &[RawFd], scratch: &mut [u8]) -> io::Result<()> {
		loop {
			// SAFETY: the pointer and length describe `scratch`, which is
			// exclusively borrowed, and the kernel writes at most that length.
			let filled = unsafe {
				libc::syscall(libc::SYS_getdents64, directory, scratch.as_mut_ptr(), scratch.len())
			};
			if filled == -1 {
				return Err(io::Error::last_os_error());
			}
			if filled == 0 {
				return Ok(());
			}
			let mut entries = scratch.get(..filled as usize).ok_or_else(malformed)?;
			while !entries.is_empty() {
				let (name, rest) = split_entry(entries).ok_or_else(malformed)?;
				// `.` and `..` do not parse and are skipped.
				if let Some(descriptor) = name.to_str().ok().and_then(|name| name.parse().ok()) {
					super::seal_one(descriptor, declared)?;
				}
				entries = rest;
			}
		}
	}

	/// Splits the first directory record off `entries` and returns its name and
	/// the records after it. Checked throughout: a panic must not happen between
	/// `fork` and `exec`.
	fn split_entry(entries: &[u8]) -> Option<(&CStr, &[u8])> {
		let length = entries.get(RECORD_LENGTH_OFFSET..)?.first_chunk()?;
		let length = usize::from(u16::from_ne_bytes(*length));
		let name = entries.get(NAME_OFFSET..length)?;
		Some((CStr::from_bytes_until_nul(name).ok()?, entries.get(length..)?))
	}

	/// The error for a directory record that does not have the kernel's layout.
	fn malformed() -> io::Error {
		io::Error::from_raw_os_error(libc::EIO)
	}
}

#[cfg(target_os = "macos")]
mod platform {
	use std::{io, os::fd::RawFd, ptr};

	/// Entries allocated beyond the parent's present table, for descriptors that
	/// the parent opens between this call and the spawn.
	const SPARE_ENTRIES: usize = 4096;

	/// Allocates the descriptor list for [`seal`]. The child cannot grow it.
	pub(super) fn scratch() -> Vec<libc::proc_fdinfo> {
		// SAFETY: with a null buffer of size zero the call writes nothing and
		// returns the byte count that the present table needs.
		let needed = unsafe {
			libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, ptr::null_mut(), 0)
		};
		// A failed query leaves the spare entries. If those are too few, the
		// spawn fails.
		let present = usize::try_from(needed).unwrap_or(0) / size_of::<libc::proc_fdinfo>();
		vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; present + SPARE_ENTRIES]
	}

	/// Marks what `proc_pidinfo` lists. macOS has no `close_range`, and reading
	/// `/dev/fd` needs `opendir`, which allocates. `proc_pidinfo` is not on the
	/// POSIX list of async-signal-safe functions, but it is a wrapper around one
	/// system call: it takes no lock and allocates nothing in this process.
	pub(super) fn seal(declared: &[RawFd], scratch: &mut [libc::proc_fdinfo]) -> io::Result<()> {
		let capacity = libc::c_int::try_from(size_of_val(scratch))
			.map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
		// SAFETY: the pointer and byte count describe `scratch`, which is
		// exclusively borrowed, and every bit pattern is a valid `proc_fdinfo`.
		let filled = unsafe {
			libc::proc_pidinfo(
				libc::getpid(),
				libc::PROC_PIDLISTFDS,
				0,
				scratch.as_mut_ptr().cast(),
				capacity,
			)
		};
		// Zero is a failure too: `std`'s own status descriptor is always open.
		if filled <= 0 {
			return Err(io::Error::last_os_error());
		}
		// The kernel truncates without an error, so a full buffer does not prove
		// that the list was complete.
		if filled >= capacity {
			return Err(io::Error::from_raw_os_error(libc::ENOBUFS));
		}
		let count = filled as usize / size_of::<libc::proc_fdinfo>();
		for entry in scratch.iter().take(count) {
			super::seal_one(entry.proc_fd, declared)?;
		}
		Ok(())
	}
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
	use std::{io, os::fd::RawFd};

	/// The largest descriptor table that the seal walks one number at a time.
	const MAX_SCAN: RawFd = 1 << 20;

	/// Reads the size of the descriptor table in the parent. `None` means that
	/// it is unknown, unlimited or above [`MAX_SCAN`].
	pub(super) fn scratch() -> Option<RawFd> {
		// SAFETY: `sysconf` takes and returns integers.
		let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
		RawFd::try_from(limit)
			.ok()
			.filter(|limit| (0..=MAX_SCAN).contains(limit))
	}

	/// Marks every number below the table size. There is no portable way to list
	/// open descriptors without allocating, so a table too large to walk fails
	/// the spawn. A descriptor above a limit that this process lowered after
	/// opening it is not found.
	pub(super) fn seal(declared: &[RawFd], scratch: &mut Option<RawFd>) -> io::Result<()> {
		let limit = scratch.ok_or_else(|| io::Error::from_raw_os_error(libc::EMFILE))?;
		for descriptor in libc::STDERR_FILENO + 1..limit {
			super::seal_one(descriptor, declared)?;
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use std::{
		fs::File,
		io::Write,
		os::fd::{AsRawFd, FromRawFd, OwnedFd},
		process::Stdio,
	};

	use super::*;

	// Child numbers that the tests map. They are below macOS's default limit of
	// 256 and far above what a test process has open, so that mapping one does
	// not replace the descriptor through which `std` reports a failed spawn.
	const FIRST: RawFd = 200;
	const SECOND: RawFd = 201;
	const THIRD: RawFd = 202;
	const NOT_OPEN: RawFd = 210;

	/// A command that prints which of `candidates` are open after `exec`.
	fn probe(candidates: &[RawFd]) -> Command {
		let mut command = Command::new("/bin/sh");
		command
			.arg("-c")
			.arg(r#"for n in "$@"; do if [ -e "/dev/fd/$n" ]; then echo "$n"; fi; done"#)
			.arg("probe")
			.args(candidates.iter().map(ToString::to_string))
			.stdin(Stdio::null());
		command
	}

	/// Runs a [`probe`] and returns the open descriptors it printed.
	fn open_in_child(mut command: Command) -> Vec<RawFd> {
		let output = command.output().expect("spawn the descriptor probe");
		assert!(output.status.success(), "the probe failed: {output:?}");
		String::from_utf8(output.stdout)
			.expect("the probe prints text")
			.lines()
			.map(|line| line.parse().expect("the probe prints numbers"))
			.collect()
	}

	/// Maps `source` to each of `targets` in the child, without close-on-exec.
	fn map_in_child(command: &mut Command, source: &File, targets: &'static [RawFd]) {
		let source = source.as_raw_fd();
		// SAFETY: the closure only calls `dup2`, which is async-signal-safe, and
		// callers keep `source` open until the child has run.
		unsafe {
			command.pre_exec(move || {
				for &target in targets {
					if libc::dup2(source, target) == -1 {
						return Err(io::Error::last_os_error());
					}
				}
				Ok(())
			});
		}
	}

	fn null() -> File {
		File::open("/dev/null").expect("open /dev/null")
	}

	#[test]
	fn undeclared_inheritable_parent_descriptor_is_absent_in_child() {
		let source = null();
		// SAFETY: `dup` returns a new descriptor that only `leaked` owns.
		let leaked = unsafe {
			let descriptor = libc::dup(source.as_raw_fd());
			assert!(descriptor > libc::STDERR_FILENO, "{}", io::Error::last_os_error());
			OwnedFd::from_raw_fd(descriptor)
		};
		let number = leaked.as_raw_fd();

		// Without the seal the child has it, so its absence below is the seal's
		// work and not a probe that sees nothing.
		assert_eq!(open_in_child(probe(&[number])), [number]);

		let mut sealed = probe(&[number]);
		seal_undeclared(&mut sealed, Vec::new());
		assert_eq!(open_in_child(sealed), Vec::<RawFd>::new());
	}

	#[test]
	fn only_declared_descriptors_reach_the_child() {
		let source = null();
		let mut command = probe(&[0, 1, 2, FIRST, SECOND, THIRD]);
		map_in_child(&mut command, &source, &[FIRST, SECOND, THIRD]);
		// Unsorted and with a duplicate: the undeclared one lies between them.
		seal_undeclared(&mut command, vec![THIRD, FIRST, THIRD]);
		assert_eq!(open_in_child(command), [0, 1, 2, FIRST, THIRD]);
	}

	#[test]
	fn standard_streams_work_with_an_empty_list() {
		let mut command = Command::new("/bin/sh");
		command
			.arg("-c")
			.arg("cat; echo error >&2")
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::piped());
		seal_undeclared(&mut command, Vec::new());
		let mut child = command.spawn().expect("spawn with an empty list");
		child
			.stdin
			.take()
			.expect("stdin is piped")
			.write_all(b"input")
			.expect("write to the child");
		let output = child.wait_with_output().expect("wait for the child");
		assert!(output.status.success());
		assert_eq!(output.stdout, b"input");
		assert_eq!(output.stderr, b"error\n");
	}

	#[test]
	fn declared_numbers_that_are_not_open_cause_no_error() {
		let source = null();
		let mut command = probe(&[0, 1, 2, FIRST, SECOND, NOT_OPEN]);
		map_in_child(&mut command, &source, &[FIRST, SECOND]);
		seal_undeclared(&mut command, vec![RawFd::MAX, NOT_OPEN, FIRST, 1, -1, RawFd::MIN]);
		assert_eq!(open_in_child(command), [0, 1, 2, FIRST]);
	}

	#[test]
	fn declared_close_on_exec_descriptor_keeps_its_flag() {
		// `File` opens close-on-exec.
		let source = null();
		let number = source.as_raw_fd();
		let mut command = probe(&[number]);
		seal_undeclared(&mut command, vec![number]);
		assert_eq!(open_in_child(command), Vec::<RawFd>::new());
	}

	/// A current kernel never takes the fallback, so this calls it directly.
	#[cfg(target_os = "linux")]
	#[test]
	fn proc_listing_fallback_seals_like_close_range() {
		let source = null();
		let mut command = probe(&[0, 1, 2, FIRST, SECOND, THIRD]);
		map_in_child(&mut command, &source, &[FIRST, SECOND, THIRD]);
		let declared = normalize(vec![SECOND]);
		// Room for two records, so that the listing takes several rounds.
		let mut scratch = vec![0; 64];
		// SAFETY: `seal_listed` is written to run between `fork` and `exec`, and
		// both buffers are allocated here.
		unsafe {
			command.pre_exec(move || platform::seal_listed(&declared, &mut scratch));
		}
		assert_eq!(open_in_child(command), [0, 1, 2, SECOND]);
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn descriptor_list_that_does_not_fit_fails_the_spawn() {
		let mut command = probe(&[]);
		let mut scratch = vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; 2];
		// SAFETY: `seal` is written to run between `fork` and `exec`, and the
		// buffer is allocated here.
		unsafe {
			command.pre_exec(move || platform::seal(&[], &mut scratch));
		}
		let error = command
			.output()
			.expect_err("a truncated list must fail the spawn");
		assert_eq!(error.raw_os_error(), Some(libc::ENOBUFS));
	}
}
