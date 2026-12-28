//! The running kernel's own verdicts on the compiled system call filters.
//!
//! `filter_properties` runs the filters in an interpreter. These tests load
//! each of them into a child process, make the calls there and compare what the
//! kernel answers with the same table, [`VERDICTS`].
//!
//! Every probe is harmless even where it is allowed: it names a descriptor, an
//! address or a process that does not exist, or it creates a socket that the
//! child takes with it. An unfiltered child makes the same call first. An
//! allowed call must end as it did there, and a call that ends in `EPERM`
//! without any filter proves nothing, so it is counted apart.

use std::{env, io, mem};

use seccompiler::BpfProgram;

use super::filter_properties::{Call, FILTERS, NATIVE, REFUSE, VERDICTS, expected, filters};

type Arguments = [u64; 6];

/// A descriptor and an address that are never valid.
const INVALID: u64 = u64::MAX;
/// Above the largest process number that Linux assigns.
const NO_PROCESS: u64 = 0x7fff_ffff;
/// The child's report when its filter did not load. No call returns it.
const NOT_LOADED: i32 = -1;

/// Calls beside those of [`VERDICTS`], which every filter allows. 468 is
/// `file_getattr`, the reading twin of a refused call.
const NEIGHBOURS: [i64; 16] = [
	libc::SYS_getpid,
	libc::SYS_read,
	libc::SYS_write,
	libc::SYS_close,
	libc::SYS_dup,
	libc::SYS_fcntl,
	libc::SYS_fstat,
	libc::SYS_lseek,
	libc::SYS_ioctl,
	libc::SYS_pipe2,
	libc::SYS_sendmsg,
	libc::SYS_recvmsg,
	libc::SYS_recvfrom,
	libc::SYS_readlinkat,
	libc::SYS_pidfd_open,
	468,
];

/// Every argument list worth trying for `number`.
fn arguments(number: i64) -> Vec<Arguments> {
	match number {
		libc::SYS_kill | libc::SYS_tkill => vec![[NO_PROCESS, 0, 0, 0, 0, 0]],
		libc::SYS_tgkill => vec![[NO_PROCESS, NO_PROCESS, 0, 0, 0, 0]],
		libc::SYS_socket | libc::SYS_socketpair => {
			let unix = [
				libc::SOCK_STREAM,
				libc::SOCK_SEQPACKET,
				libc::SOCK_DGRAM,
				libc::SOCK_RAW,
				libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
				libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
			]
			.map(|kind| (libc::AF_UNIX, kind));
			let others = [
				(libc::AF_INET, libc::SOCK_STREAM),
				(libc::AF_INET, libc::SOCK_DGRAM),
				(libc::AF_INET6, libc::SOCK_STREAM),
				(libc::AF_NETLINK, libc::SOCK_DGRAM),
			];
			unix
				.into_iter()
				.chain(others)
				// The kernel reads both as a C `int`: an upper half changes nothing.
				.flat_map(|(domain, kind)| [0, 1 << 32].map(|upper| (domain, kind, upper)))
				.map(|(domain, kind, upper)| [domain as u64 | upper, kind as u64 | upper, 0, 0, 0, 0])
				.collect()
		},
		libc::SYS_sendto => [(0, 0), (0, 16), (INVALID, 0), (INVALID, 16), (0, 1 << 32)]
			.map(|(address, length)| [INVALID, 0, 0, 0, address, length])
			.into(),
		_ => vec![[INVALID, 0, 0, 0, 0, 0]],
	}
}

/// Makes one call in a child, behind `filter`, and returns its error number, 0
/// for success or [`NOT_LOADED`].
fn errno_in_child(filter: Option<&BpfProgram>, number: i64, [a, b, c, d, e, f]: Arguments) -> i32 {
	let mut pipe = [-1; 2];
	// SAFETY: `pipe` has room for both descriptors.
	assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0, "pipe");
	let mut errno = NOT_LOADED;
	let size = mem::size_of_val(&errno);
	// SAFETY: the child allocates nothing: it loads the filter, makes the call,
	// writes one integer and exits. The probed calls take invalid addresses, so
	// the kernel changes no memory of the child.
	unsafe {
		let child = libc::fork();
		assert!(child >= 0, "fork: {}", io::Error::last_os_error());
		if child == 0 {
			if filter.is_none_or(|filter| seccompiler::apply_filter(filter).is_ok()) {
				let result = libc::syscall(number, a, b, c, d, e, f);
				errno = if result == -1 {
					*libc::__errno_location()
				} else {
					0
				};
			}
			libc::write(pipe[1], (&raw const errno).cast(), size);
			libc::_exit(0);
		}
		libc::close(pipe[1]);
		let read = libc::read(pipe[0], (&raw mut errno).cast(), size);
		libc::close(pipe[0]);
		let mut status = 0;
		assert_eq!(libc::waitpid(child, &mut status, 0), child, "wait for the child");
		assert_eq!(read, size as isize, "call {number} ended its child with status {status:#x}");
	}
	errno
}

#[test]
fn the_kernel_loads_every_filter() {
	for (name, filter) in filters() {
		assert_eq!(errno_in_child(Some(&filter), libc::SYS_getpid, [0; 6]), 0, "{name}");
	}
}

#[test]
fn the_kernel_gives_every_native_call_its_documented_verdict() {
	let filters = filters();
	assert_eq!(filters.len(), FILTERS);
	let mut wrong = Vec::new();
	let mut undecided = Vec::new();
	let (mut refused, mut allowed) = (0, 0);
	for number in VERDICTS.iter().map(|(number, _)| *number).chain(NEIGHBOURS) {
		for args in arguments(number) {
			let unfiltered = errno_in_child(None, number, args);
			if unfiltered == libc::EPERM {
				undecided.push(number);
				continue;
			}
			for (column, (name, filter)) in filters.iter().enumerate() {
				let call = Call { arch: NATIVE, number: number as u32, instruction_pointer: 0, args };
				let documented = if expected(column, &call) == REFUSE {
					refused += 1;
					libc::EPERM
				} else {
					allowed += 1;
					unfiltered
				};
				let answer = errno_in_child(Some(filter), number, args);
				if answer != documented {
					wrong.push(format!(
						"{name}: call {number} with {args:x?} gave {answer}, not {documented}"
					));
				}
			}
		}
	}
	eprintln!("{refused} refused and {allowed} allowed as documented; no control for {undecided:?}");
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	assert!(
		undecided.is_empty() || env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(),
		"this kernel refuses calls {undecided:?} without any filter"
	);
}
