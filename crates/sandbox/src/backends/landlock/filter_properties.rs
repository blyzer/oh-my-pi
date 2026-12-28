//! Property tests for the compiled system call filters.
//!
//! Every test compiles the filters that the helper and the relay install and
//! runs them in an interpreter over generated system calls. The verdicts are
//! compared with [`VERDICTS`], a table written by hand from the documentation
//! of [`FilterMode`], [`crate::NetworkMode`] and the relay, never from the
//! rules.
//!
//! `PROPTEST_CASES` changes the number of cases. A failure prints the seed and
//! the command that replays it, and adds the case to
//! `proptest-regressions/backends/landlock/filter_properties.txt`: commit it.

use std::{
	env, fmt,
	hash::{BuildHasher as _, RandomState},
	iter,
};

use Rule::{
	Allow as A, NoUnix as N, Refuse as R, Unaddressed as S, UnixConnection as C, UnixOnly as U,
};
use proptest::{
	array::uniform6,
	prelude::*,
	sample::select,
	test_runner::{RngSeed, TestCaseResult, TestRunner},
};
use seccompiler::{BpfProgram, sock_filter};

use super::{FilterMode, compile_filter, compile_relay_filter};

/// Lists every filter mode once. A new variant does not compile until it is
/// listed here, and after that until every row of [`VERDICTS`] judges it.
macro_rules! filter_modes {
	($($mode:ident),+ $(,)?) => {
		pub(super) const MODES: [FilterMode; [$(FilterMode::$mode),+].len()] =
			[$(FilterMode::$mode),+];

		const _: fn(FilterMode) = |mode| match mode {
			$(FilterMode::$mode => {},)+
		};
	};
}

filter_modes![
	DisabledStrict,
	DisabledUnix,
	Enabled,
	EnabledPidNamespace,
	Outbound,
	OutboundUnixRestricted,
];

/// The modes in the order of [`MODES`], then the relay filter.
pub(super) const FILTERS: usize = MODES.len() + 1;

/// What a filter does with one system call of the native architecture.
#[derive(Clone, Copy, Debug)]
pub(super) enum Rule {
	Allow,
	Refuse,
	/// Allowed for the `AF_UNIX` domain only.
	UnixOnly,
	/// Allowed for the `AF_UNIX` domain, except for a datagram or raw socket.
	UnixConnection,
	/// Allowed for every domain except `AF_UNIX`.
	NoUnix,
	/// Allowed without a destination address only.
	Unaddressed,
}

// Columns: disabled-strict, disabled-unix, enabled, enabled-pid-namespace,
// outbound, outbound-unix-restricted, relay.

/// Tracing, foreign memory and descriptors, `io_uring` and signals by
/// descriptor: refused by every mode.
const NEVER: [Rule; FILTERS] = [R, R, R, R, R, R, R];
/// The `kill` family: only a private process namespace makes it safe.
const SIGNAL: [Rule; FILTERS] = [R, R, R, A, R, R, R];
/// Accepting connections: an open network only, and the relay's own job.
const ACCEPT: [Rule; FILTERS] = [R, R, A, A, R, R, A];
/// Becoming a server: an open network only. The relay's listener exists before
/// its filter does.
const SERVE: [Rule; FILTERS] = [R, R, A, A, R, R, R];
/// What only a connected or bound socket needs: `disabled-strict` leaves
/// nothing but socketpairs.
const CONNECTED: [Rule; FILTERS] = [R, A, A, A, A, A, A];
/// Programs and file changes: the relay moves bytes between open descriptors.
const RELAY: [Rule; FILTERS] = [A, A, A, A, A, A, R];

/// Every system call that some filter does not simply allow.
pub(super) const VERDICTS: &[(i64, [Rule; FILTERS])] = &[
	(libc::SYS_ptrace, NEVER),
	(libc::SYS_process_vm_readv, NEVER),
	(libc::SYS_process_vm_writev, NEVER),
	// Refused since the owner's decision of 2026-12-28.
	(libc::SYS_pidfd_getfd, NEVER),
	(libc::SYS_io_uring_setup, NEVER),
	(libc::SYS_io_uring_enter, NEVER),
	(libc::SYS_io_uring_register, NEVER),
	(libc::SYS_pidfd_send_signal, NEVER),
	(libc::SYS_kill, SIGNAL),
	(libc::SYS_tkill, SIGNAL),
	(libc::SYS_tgkill, SIGNAL),
	(libc::SYS_rt_sigqueueinfo, SIGNAL),
	(libc::SYS_rt_tgsigqueueinfo, SIGNAL),
	// Until the owner's decision of 2026-12-28 the three `C` verdicts were `U`,
	// and a datagram socket reached named host sockets through `sendmsg`.
	(libc::SYS_socket, [C, U, A, A, A, N, U]),
	(libc::SYS_socketpair, [C, U, A, A, A, C, R]),
	(libc::SYS_sendto, [S, S, A, A, A, A, A]),
	(libc::SYS_accept, ACCEPT),
	(libc::SYS_accept4, ACCEPT),
	(libc::SYS_bind, SERVE),
	(libc::SYS_listen, SERVE),
	(libc::SYS_connect, CONNECTED),
	(libc::SYS_getpeername, CONNECTED),
	(libc::SYS_getsockname, CONNECTED),
	(libc::SYS_shutdown, CONNECTED),
	(libc::SYS_sendmmsg, CONNECTED),
	(libc::SYS_recvmmsg, CONNECTED),
	(libc::SYS_getsockopt, CONNECTED),
	(libc::SYS_setsockopt, CONNECTED),
	(libc::SYS_execve, RELAY),
	(libc::SYS_execveat, RELAY),
	(libc::SYS_openat, RELAY),
	(libc::SYS_openat2, RELAY),
	(libc::SYS_open_by_handle_at, RELAY),
	(libc::SYS_unlinkat, RELAY),
	(libc::SYS_renameat, RELAY),
	(libc::SYS_renameat2, RELAY),
	(libc::SYS_mkdirat, RELAY),
	(libc::SYS_linkat, RELAY),
	(libc::SYS_symlinkat, RELAY),
	(libc::SYS_mknodat, RELAY),
	(libc::SYS_truncate, RELAY),
	(libc::SYS_ftruncate, RELAY),
	(libc::SYS_fchmod, RELAY),
	(libc::SYS_fchmodat, RELAY),
	(libc::SYS_fchown, RELAY),
	(libc::SYS_fchownat, RELAY),
	(libc::SYS_utimensat, RELAY),
	(libc::SYS_setxattr, RELAY),
	(libc::SYS_lsetxattr, RELAY),
	(libc::SYS_fsetxattr, RELAY),
	(libc::SYS_removexattr, RELAY),
	(libc::SYS_lremovexattr, RELAY),
	(libc::SYS_fremovexattr, RELAY),
	// `fchmodat2`, `setxattrat`, `removexattrat` and `file_setattr`, by their
	// numbers in the kernel's tables: `libc` does not name them on every
	// architecture.
	(452, RELAY),
	(463, RELAY),
	(466, RELAY),
	(469, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_open, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_creat, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_unlink, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_rename, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_mkdir, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_rmdir, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_link, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_symlink, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_mknod, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_chmod, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_chown, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_lchown, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_utime, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_utimes, RELAY),
	#[cfg(target_arch = "x86_64")]
	(libc::SYS_futimesat, RELAY),
];

/// Each mode beside the next looser one, as the documentation of [`FilterMode`]
/// orders them: more Unix access, then more network, then signals.
///
/// `disabled-strict` and `outbound-unix-restricted` are not ordered: the first
/// permits an `AF_UNIX` stream socket, which cannot connect there, and the
/// second refuses it, because `connect` works there.
const STRICTER_THEN_LOOSER: [(FilterMode, FilterMode); 5] = [
	(FilterMode::DisabledStrict, FilterMode::DisabledUnix),
	(FilterMode::DisabledUnix, FilterMode::Outbound),
	(FilterMode::OutboundUnixRestricted, FilterMode::Outbound),
	(FilterMode::Outbound, FilterMode::Enabled),
	(FilterMode::Enabled, FilterMode::EnabledPidNamespace),
];

/// `AUDIT_ARCH_*` values from `linux/audit.h`.
const ARCH_X86_64: u32 = 0xc000_003e;
const ARCH_AARCH64: u32 = 0xc000_00b7;
const ARCH_I386: u32 = 0x4000_0003;
pub(super) const NATIVE: u32 = if cfg!(target_arch = "x86_64") {
	ARCH_X86_64
} else {
	ARCH_AARCH64
};
const OTHER: u32 = if cfg!(target_arch = "x86_64") {
	ARCH_AARCH64
} else {
	ARCH_X86_64
};

const X32: u32 = 0x4000_0000;
/// Above every number that Linux has given out on a supported architecture.
const NUMBERS: u32 = 1024;

const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
pub(super) const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;

// The instructions `seccompiler` emits and `refuse_x32_calls` adds.
const LOAD: u16 = 0x20;
const AND: u16 = 0x54;
const JUMP: u16 = 0x05;
const JUMP_IF_EQUAL: u16 = 0x15;
const JUMP_IF_ABOVE: u16 = 0x25;
const JUMP_IF_AT_LEAST: u16 = 0x35;
const RETURN: u16 = 0x06;

/// Size of `struct seccomp_data` in bytes.
const DATA_LEN: u32 = 64;

/// One system call, as `struct seccomp_data` describes it to a filter.
#[derive(Clone, Copy)]
pub(super) struct Call {
	pub(super) arch:                u32,
	pub(super) number:              u32,
	pub(super) instruction_pointer: u64,
	pub(super) args:                [u64; 6],
}

impl fmt::Debug for Call {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"arch {:#x}, number {} ({:#x}), instruction pointer {:#x}, args {:x?}",
			self.arch, self.number, self.number, self.instruction_pointer, self.args
		)
	}
}

/// Runs `program` on one system call, as the kernel does, and returns its
/// verdict. Panics on whatever the kernel would not load: an instruction
/// `seccompiler` does not emit, a load that is unaligned or outside the data,
/// and a jump past the end.
pub(super) fn verdict(program: &[sock_filter], call: &Call) -> u32 {
	let mut data = [0_u32; (DATA_LEN / 4) as usize];
	data[0] = call.number;
	data[1] = call.arch;
	let values = iter::once(call.instruction_pointer).chain(call.args);
	for (words, value) in data[2..].as_chunks_mut().0.iter_mut().zip(values) {
		*words = [value as u32, (value >> 32) as u32];
	}
	let mut accumulator = 0_u32;
	let mut next = 0;
	loop {
		let Some(&sock_filter { code, jt, jf, k }) = program.get(next) else {
			panic!("the program ran past its end, to {next}");
		};
		next += 1;
		let taken = match code {
			LOAD => {
				assert!(k % 4 == 0 && k < DATA_LEN, "load from offset {k}");
				accumulator = data[(k / 4) as usize];
				continue;
			},
			AND => {
				accumulator &= k;
				continue;
			},
			JUMP => {
				next += k as usize;
				continue;
			},
			RETURN => return k,
			JUMP_IF_EQUAL => accumulator == k,
			JUMP_IF_ABOVE => accumulator > k,
			JUMP_IF_AT_LEAST => accumulator >= k,
			code => panic!("unexpected instruction {code:#x}"),
		};
		next += usize::from(if taken { jt } else { jf });
	}
}

/// Every filter with its name, in the column order of [`VERDICTS`].
pub(super) fn filters() -> Vec<(String, BpfProgram)> {
	MODES
		.into_iter()
		.map(|mode| (format!("{mode:?}"), compile_filter(mode).expect("filter")))
		.chain([("relay".to_owned(), compile_relay_filter().expect("relay filter"))])
		.collect()
}

/// The documented verdict of the filter in column `filter`.
pub(super) fn expected(filter: usize, call: &Call) -> u32 {
	if call.arch != NATIVE {
		return KILL;
	}
	if cfg!(target_arch = "x86_64") && call.number >= X32 {
		return REFUSE;
	}
	let rule = VERDICTS
		.iter()
		.find(|(number, _)| *number == i64::from(call.number))
		.map_or(Rule::Allow, |(_, rules)| rules[filter]);
	// The kernel reads the domain, the type and the address length as a C `int`,
	// so their upper halves mean nothing. The address is a whole pointer. The
	// type is in the low four bits, below its flags.
	let is_unix = call.args[0] as u32 == libc::AF_UNIX as u32;
	let is_datagram =
		[libc::SOCK_DGRAM, libc::SOCK_RAW].contains(&(call.args[1] as libc::c_int & 0xf));
	let allowed = match rule {
		Rule::Allow => true,
		Rule::Refuse => false,
		Rule::UnixOnly => is_unix,
		Rule::UnixConnection => is_unix && !is_datagram,
		Rule::NoUnix => !is_unix,
		Rule::Unaddressed => call.args[4] == 0 && call.args[5] as u32 == 0,
	};
	if allowed { ALLOW } else { REFUSE }
}

/// The argument bits that may decide the verdict on a call of `number`.
fn relevant_bits(number: u32) -> [u64; 6] {
	const INT: u64 = 0xffff_ffff;
	match i64::from(number) {
		libc::SYS_socket | libc::SYS_socketpair => [INT, 0xf, 0, 0, 0, 0],
		libc::SYS_sendto => [0, 0, 0, 0, u64::MAX, INT],
		_ => [0; 6],
	}
}

/// Arguments that mean something to a call, often with a changed upper half.
fn argument() -> impl Strategy<Value = u64> {
	let meaningful = select(vec![
		0,
		libc::AF_UNIX as u32,
		libc::AF_INET as u32,
		libc::AF_INET6 as u32,
		libc::AF_NETLINK as u32,
		libc::AF_PACKET as u32,
		libc::AF_VSOCK as u32,
		libc::SOCK_DGRAM as u32,
		libc::SOCK_RAW as u32,
		libc::SOCK_SEQPACKET as u32,
		(libc::SOCK_STREAM | libc::SOCK_CLOEXEC) as u32,
		(libc::SOCK_DGRAM | libc::SOCK_NONBLOCK) as u32,
		libc::CLONE_NEWUSER as u32,
		(libc::CLONE_VM | libc::CLONE_THREAD) as u32,
		libc::TIOCSTI as u32,
		libc::TIOCLINUX as u32,
		libc::PR_SET_DUMPABLE as u32,
		libc::PR_SET_SECCOMP as u32,
		libc::PR_SET_NO_NEW_PRIVS as u32,
	]);
	let low = prop_oneof![6 => meaningful, 1 => any::<u32>()];
	let high = prop_oneof![3 => Just(0), 1 => Just(1), 1 => Just(u32::MAX), 1 => any::<u32>()];
	(low, high).prop_map(|(low, high)| (u64::from(high) << 32) | u64::from(low))
}

/// Known numbers, their neighbours, x32 numbers and arbitrary ones.
fn number() -> impl Strategy<Value = u32> {
	let judged = || select(VERDICTS).prop_map(|(number, _)| number as u32);
	let by_argument =
		select(vec![libc::SYS_socket as u32, libc::SYS_socketpair as u32, libc::SYS_sendto as u32]);
	prop_oneof![
		4 => by_argument,
		4 => judged(),
		1 => judged().prop_map(|number| number + 1),
		1 => judged().prop_map(|number| number.saturating_sub(1)),
		2 => 0..NUMBERS,
		1 => judged().prop_map(|number| X32 | number),
		1 => select(vec![X32 - 1, X32, X32 + 1, u32::MAX]),
		1 => any::<u32>(),
	]
}

fn call(
	arch: impl Strategy<Value = u32>,
	number: impl Strategy<Value = u32>,
) -> impl Strategy<Value = Call> {
	(arch, number, any::<u64>(), uniform6(argument())).prop_map(
		|(arch, number, instruction_pointer, args)| Call { arch, number, instruction_pointer, args },
	)
}

/// Checks `property` on generated values. `test` is the name of the calling
/// test, for the command that a failure prints.
fn check<T: Strategy>(test: &str, strategy: T, property: impl Fn(T::Value) -> TestCaseResult) {
	const CASES: u32 = 4096;

	let mut config = ProptestConfig { source_file: Some(file!()), ..ProptestConfig::default() };
	if env::var_os("PROPTEST_CASES").is_none() {
		config.cases = CASES;
	}
	let seed = match config.rng_seed {
		RngSeed::Fixed(seed) => seed,
		RngSeed::Random => RandomState::new().hash_one(test),
	};
	config.rng_seed = RngSeed::Fixed(seed);
	let cases = config.cases;
	if let Err(failure) = TestRunner::new(config).run(&strategy, property) {
		panic!(
			"{failure}\nseed: {seed}\nreplay on Linux with: PROPTEST_RNG_SEED={seed} \
			 PROPTEST_CASES={cases} cargo nextest run -p omp-sandbox --locked -E \
			 'test(=backends::landlock::filter_properties::{test})'"
		);
	}
}

#[test]
fn a_foreign_architecture_is_never_allowed() {
	let filters = filters();
	let foreign = prop_oneof![
		Just(OTHER),
		Just(ARCH_I386),
		(0..u32::BITS).prop_map(|bit| NATIVE ^ (1 << bit)),
		any::<u32>().prop_filter("native architecture", |arch| *arch != NATIVE),
	];
	check("a_foreign_architecture_is_never_allowed", call(foreign, number()), |call| {
		for (name, program) in &filters {
			prop_assert_eq!(verdict(program, &call), KILL, "{}", name);
		}
		Ok(())
	});
}

#[cfg(target_arch = "x86_64")]
#[test]
fn an_x32_number_is_always_refused() {
	let filters = filters();
	let x32 = prop_oneof![number().prop_map(|number| X32 | number), X32..=u32::MAX];
	check("an_x32_number_is_always_refused", call(Just(NATIVE), x32), |call| {
		for (name, program) in &filters {
			prop_assert_eq!(verdict(program, &call), REFUSE, "{}", name);
		}
		Ok(())
	});
}

#[test]
fn a_native_call_gets_its_documented_verdict() {
	let filters = filters();
	check("a_native_call_gets_its_documented_verdict", call(Just(NATIVE), number()), |call| {
		for (filter, (name, program)) in filters.iter().enumerate() {
			prop_assert_eq!(verdict(program, &call), expected(filter, &call), "{}", name);
		}
		Ok(())
	});
}

/// The same comparison without chance: every number Linux knows, with the
/// arguments on both sides of each condition.
#[test]
fn every_known_number_gets_its_documented_verdict() {
	const UPPER: u64 = 1 << 32;
	const UNIX: u64 = libc::AF_UNIX as u64;
	const INET: u64 = libc::AF_INET as u64;

	let types = [
		libc::SOCK_STREAM as u64,
		libc::SOCK_SEQPACKET as u64,
		libc::SOCK_DGRAM as u64,
		libc::SOCK_RAW as u64,
		(libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u64,
		(libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u64,
		(libc::SOCK_RAW | libc::SOCK_CLOEXEC) as u64,
		UPPER | libc::SOCK_STREAM as u64,
		UPPER | libc::SOCK_DGRAM as u64,
		// Bits that no flag defines, up to the sign bit.
		0x10 | libc::SOCK_DGRAM as u64,
		0x8000_0000 | libc::SOCK_RAW as u64,
		0xffff_fff0 | libc::SOCK_SEQPACKET as u64,
	];
	let arguments: Vec<[u64; 6]> = [
		[0; 6],
		[UNIX, 0, 0, 0, 0, 0],
		[UPPER | UNIX, 0, 0, 0, 0, 0],
		[INET, 0, 0, 0, 0, 0],
		[UNIX, 0, 0, 0, 1, 0],
		[UNIX, 0, 0, 0, UPPER, 0],
		[UNIX, 0, 0, 0, 0, 1],
		[UNIX, 0, 0, 0, 0, UPPER],
	]
	.into_iter()
	.chain(types.map(|socket_type| [UNIX, socket_type, 0, 0, 0, 0]))
	.collect();
	let mut wrong = Vec::new();
	for (filter, (name, program)) in filters().iter().enumerate() {
		for number in (0..NUMBERS).chain([X32 - 1, X32, u32::MAX]) {
			for &args in &arguments {
				let call = Call { arch: NATIVE, number, instruction_pointer: 0, args };
				let (got, want) = (verdict(program, &call), expected(filter, &call));
				if got != want {
					wrong.push(format!("{name}: {got:#x} instead of {want:#x} for {call:?}"));
				}
			}
		}
	}
	assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_looser_mode_allows_what_a_stricter_one_allows() {
	for mode in MODES {
		assert!(
			STRICTER_THEN_LOOSER
				.iter()
				.any(|(stricter, looser)| [*stricter, *looser].contains(&mode)),
			"{mode:?} has no place in the order"
		);
	}
	let pairs = STRICTER_THEN_LOOSER.map(|(stricter, looser)| {
		let compiled = |mode| (mode, compile_filter(mode).expect("filter"));
		(compiled(stricter), compiled(looser))
	});
	let calls = call(Just(NATIVE), number());
	check("a_looser_mode_allows_what_a_stricter_one_allows", calls, |call| {
		for ((stricter, strict_program), (looser, loose_program)) in &pairs {
			if verdict(strict_program, &call) == ALLOW {
				let loose = verdict(loose_program, &call);
				prop_assert_eq!(loose, ALLOW, "{:?} allows it, {:?} does not", stricter, looser);
			}
		}
		Ok(())
	});
}

#[test]
fn an_irrelevant_argument_never_changes_a_verdict() {
	let filters = filters();
	let calls = (call(Just(NATIVE), number()), any::<u64>(), uniform6(argument()));
	check(
		"an_irrelevant_argument_never_changes_a_verdict",
		calls,
		|(call, instruction_pointer, noise)| {
			let mut changed = Call { instruction_pointer, ..call };
			let relevant = relevant_bits(call.number);
			for ((arg, noise), relevant) in changed.args.iter_mut().zip(noise).zip(relevant) {
				*arg = (*arg & relevant) | (noise & !relevant);
			}
			for (name, program) in &filters {
				let verdicts = (verdict(program, &call), verdict(program, &changed));
				prop_assert_eq!(verdicts.0, verdicts.1, "{}: {:?}", name, changed);
			}
			Ok(())
		},
	);
}

/// What the kernel demands before it loads a filter. Jumps only go forward, so
/// a program that passes ends in a return on every path.
#[test]
fn every_program_is_one_the_kernel_loads() {
	const KERNEL_LIMIT: usize = 4096;

	for (name, program) in filters() {
		assert!(program.len() <= KERNEL_LIMIT, "{name}: {} instructions", program.len());
		assert_eq!(program.last().map(|last| last.code), Some(RETURN), "{name}");
		for (index, instruction) in program.iter().enumerate() {
			let behind = program.len() - index - 1;
			let valid = match instruction.code {
				LOAD => instruction.k % 4 == 0 && instruction.k < DATA_LEN,
				AND | RETURN => true,
				JUMP => (instruction.k as usize) < behind,
				JUMP_IF_EQUAL | JUMP_IF_ABOVE | JUMP_IF_AT_LEAST => {
					usize::from(instruction.jt.max(instruction.jf)) < behind
				},
				_ => false,
			};
			assert!(valid, "{name}: instruction {index} of {}: {instruction:?}", program.len());
		}
	}
}
