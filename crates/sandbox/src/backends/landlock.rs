#[cfg(target_os = "linux")]
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::{
	error, fmt,
	fs::File,
	io::{self, Read as _, Write as _},
	os::{
		fd::{AsRawFd as _, FromRawFd as _},
		unix::ffi::{OsStrExt as _, OsStringExt as _},
	},
	time::Duration,
};
use std::{
	ffi::OsString,
	path::{Path, PathBuf},
};

#[cfg(target_os = "linux")]
use omp_core::Hash32;
use strum::{EnumString, IntoStaticStr};
#[cfg(target_os = "linux")]
use thiserror::Error;

#[cfg(target_os = "linux")]
use super::{pipe_guard, relay};
use crate::{
	Backend, BackendStatus, Capability, CapabilitySet, Caveat, DegradationPolicy, NetworkMode, Plan,
	ProbeFailure, SandboxError, SandboxOperation, SandboxSpec, runner::PreparedSandbox,
};
#[cfg(target_os = "linux")]
use crate::{
	WriteMode,
	paths::{insert_path, temp_roots},
	runner::COMMAND_WRAPPER_PLACEHOLDER,
};

/// Hidden same-binary child role which installs Linux confinement before exec.
///
/// Embedding binaries using [`crate::CommandWrapper`] must dispatch this
/// argument to [`run_child_entry`] before launching untrusted work. Its
/// stable argv contract is `HIDDEN_CHILD_ARG FILTER_MODE [--landlock POLICY]
/// [--write-view ABI POLICY] [--proxy-relay BROKER_UDS PORT] -- PROGRAM
/// ARGS...`, or for the step before
/// Bubblewrap `HIDDEN_CHILD_ARG --pin-links LINK... -- LAUNCHER ARGS...`.
///
/// `POLICY` is the encoded Landlock policy itself, never a path: a policy file
/// could be rewritten by a sandboxed process to widen a later launch.
///
/// `FILTER_MODE` is one of a closed set of names. The helper compiles the
/// seccomp filter it stands for in its own memory, so no other process can
/// alter the filter, and refuses to launch on an unknown or missing name.
pub const HIDDEN_CHILD_ARG: &str = "--omp-sandbox-child";

/// Second argument that asks the helper to raise loopback in its namespace and
/// exit: the scoped relay's own step, run alone so the parent can probe it.
pub const LOOPBACK_PROBE_ARG: &str = "--loopback-probe";

pub const POLICY_PLACEHOLDER: &str = "@omp-sandbox-landlock-policy@";
#[cfg(target_os = "linux")]
const POLICY_MAGIC: &[u8] = b"omp-landlock-v2:";
/// Longest policy argument. Linux refuses to start a program with an argument
/// above 32 pages (128 KiB with the smallest page), counting its final NUL.
#[cfg(target_os = "linux")]
const MAX_POLICY_LEN: usize = 128 * 1024 - 1;
/// Length of a SHA-256 digest in hexadecimal.
#[cfg(target_os = "linux")]
const POLICY_DIGEST_LEN: usize = 64;
#[cfg(target_os = "linux")]
const MIN_ABI: u32 = 5;
#[cfg(target_os = "linux")]
const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Length of the relay child's failure report: a zero marker byte, the failed
/// [`RelayStage`] code, and the little-endian OS error number (zero when the
/// step failed without one).
#[cfg(target_os = "linux")]
const RELAY_FAILURE_FRAME_LEN: usize = 6;

const LANDLOCK_CAPABILITIES: CapabilitySet = CapabilitySet::one(Capability::EnvScrub)
	.union(CapabilitySet::one(Capability::FsReadHost))
	.union(CapabilitySet::one(Capability::FsReadScope))
	.union(CapabilitySet::one(Capability::FsWriteDeny))
	.union(CapabilitySet::one(Capability::FsWriteScope))
	.union(CapabilitySet::one(Capability::NetDisable))
	.union(CapabilitySet::one(Capability::NetEnable))
	.union(CapabilitySet::one(Capability::NetOutbound));

pub const fn capabilities() -> CapabilitySet {
	LANDLOCK_CAPABILITIES
}

pub fn compile(
	spec: &SandboxSpec,
	program: &Path,
	requested: CapabilitySet,
	mut enforced: CapabilitySet,
) -> Result<Plan, SandboxError> {
	if !spec.unix_sockets.is_empty() {
		return Err(SandboxError::EnforcementUnavailable {
			backend:   Backend::Landlock,
			authority: "Unix-domain socket path grants",
		});
	}
	// Without a private network a command could go around the proxy.
	if spec.network == NetworkMode::Outbound
		&& (spec.proxy_port.is_some() || spec.proxy_socket.is_some())
	{
		return Err(SandboxError::EnforcementUnavailable {
			backend:   Backend::Landlock,
			authority: "scoped proxy endpoint",
		});
	}
	let mut unavailable = requested.difference(LANDLOCK_CAPABILITIES);
	if spec.network == NetworkMode::Disabled && !spec.unix_sockets.is_empty() {
		enforced = enforced.difference(CapabilitySet::one(Capability::NetDisable));
		unavailable = unavailable.union(CapabilitySet::one(Capability::NetDisable));
	}
	if !spec.write_deny.is_empty() {
		enforced = enforced.difference(CapabilitySet::one(Capability::FsWriteDeny));
		unavailable = unavailable.union(CapabilitySet::one(Capability::FsWriteDeny));
	}
	if spec.degradation == DegradationPolicy::Reject {
		let fatal = unavailable.difference(spec.tolerated);
		if !fatal.is_empty() {
			return Err(SandboxError::BackendCapabilities {
				backend: Backend::Landlock,
				missing: fatal,
			});
		}
	}

	let helper = existing_helper(Backend::Landlock, current_image(Backend::Landlock)?)?;
	let argv = std::iter::once(helper.into_os_string())
		.chain([
			OsString::from(HIDDEN_CHILD_ARG),
			FilterMode::for_spec(spec).argument(),
			OsString::from("--landlock"),
			OsString::from(POLICY_PLACEHOLDER),
			OsString::from("--"),
			program.as_os_str().to_owned(),
		])
		.chain(spec.args.iter().cloned())
		.collect();
	let mut plan = Plan::new(Backend::Landlock, requested, enforced, argv, true);
	plan.add_caveat(Caveat::general(
		"Landlock does not create PID or mount namespaces; host /proc remains visible subject to \
		 filesystem rules",
	));
	plan.add_caveat(Caveat::general(
		"Landlock seccomp always denies ptrace, process_vm access, pidfd_getfd, and io_uring, and \
		 kill-family signals",
	));
	if spec.network == NetworkMode::Disabled && !spec.unix_sockets.is_empty() {
		plan.add_caveat(Caveat::capability(
			Capability::NetDisable,
			"Landlock must permit connect for allowed pathname Unix sockets and cannot distinguish \
			 an inherited Internet socket",
		));
	}
	if !spec.write_deny.is_empty() {
		plan.add_caveat(Caveat::capability(
			Capability::FsWriteDeny,
			"Landlock allow rules are additive and cannot subtract a write-deny path nested beneath \
			 a writable root",
		));
	}
	if spec.degradation == DegradationPolicy::AllowCaveats {
		for capability in unavailable.iter() {
			if !plan
				.caveats()
				.iter()
				.any(|caveat| caveat.capability == Some(capability))
			{
				plan.add_caveat(Caveat::capability(
					capability,
					"Landlock cannot enforce this requested capability without namespaces",
				));
			}
		}
	}
	Ok(plan)
}

/// Returns the path of the running omp image, which launchers start as the
/// helper.
pub fn current_image(backend: Backend) -> Result<PathBuf, SandboxError> {
	std::env::current_exe().map_err(|source| SandboxError::BackendIo {
		backend,
		operation: SandboxOperation::Compile,
		source,
	})
}

/// Refuses a helper image that is gone, as after an upgrade that replaced the
/// binary of a running process.
pub fn existing_helper(backend: Backend, image: PathBuf) -> Result<PathBuf, SandboxError> {
	if image.is_file() {
		Ok(image)
	} else {
		Err(SandboxError::HelperMissing { backend, path: image })
	}
}

/// Puts the Landlock policy that the helper applies before the filter into the
/// helper's arguments.
pub fn prepare(spec: &SandboxSpec, prepared: &mut PreparedSandbox) -> Result<(), SandboxError> {
	#[cfg(not(target_os = "linux"))]
	{
		let _ = (spec, prepared);
		Err(SandboxError::UnsupportedHost { os: std::env::consts::OS })
	}
	#[cfg(target_os = "linux")]
	{
		insert_policy(prepared.backend, spec, &mut prepared.args)
	}
}

#[cfg(target_os = "linux")]
fn insert_policy(
	backend: Backend,
	spec: &SandboxSpec,
	args: &mut [OsString],
) -> Result<(), SandboxError> {
	let program = args
		.windows(2)
		.find(|pair| pair[0] == OsStr::new("--"))
		.map(|pair| PathBuf::from(&pair[1]))
		.ok_or(SandboxError::MissingPlanPlaceholder {
			backend,
			placeholder: COMMAND_WRAPPER_PLACEHOLDER,
		})?;
	let policy = Policy::for_spec(spec, &program)
		.encode()
		.map_err(|source| SandboxError::BackendIo {
			backend,
			operation: SandboxOperation::Prepare,
			source,
		})?;
	// The first match is the helper's own argument; the command's follow it.
	let argument = args
		.iter_mut()
		.find(|arg| *arg == OsStr::new(POLICY_PLACEHOLDER))
		.ok_or(SandboxError::MissingPlanPlaceholder { backend, placeholder: POLICY_PLACEHOLDER })?;
	*argument = policy;
	Ok(())
}

/// Returns the running kernel's Landlock ABI, or `None` when unavailable.
#[must_use]
pub fn abi() -> Option<u32> {
	#[cfg(not(target_os = "linux"))]
	{
		None
	}
	#[cfg(target_os = "linux")]
	{
		// Safety: a null attribute and VERSION flag are the documented ABI query.
		let value = unsafe {
			libc::syscall(
				libc::SYS_landlock_create_ruleset,
				std::ptr::null::<libc::c_void>(),
				0,
				1_u32,
			)
		};
		(value > 0).then_some(value as u32)
	}
}

pub fn probe() -> BackendStatus {
	#[cfg(not(target_os = "linux"))]
	{
		BackendStatus::unavailable(Backend::Landlock, ProbeFailure::WrongHost {
			backend: Backend::Landlock,
			os:      std::env::consts::OS,
		})
	}
	#[cfg(target_os = "linux")]
	{
		match abi() {
			Some(available) if available >= MIN_ABI => BackendStatus::available(Backend::Landlock),
			Some(available) => {
				BackendStatus::unavailable(Backend::Landlock, ProbeFailure::LandlockAbi {
					required: MIN_ABI,
					available,
				})
			},
			None => BackendStatus::unavailable(Backend::Landlock, ProbeFailure::Start {
				backend:   Backend::Landlock,
				operation: SandboxOperation::Probe,
				source:    io::Error::last_os_error(),
			}),
		}
	}
}

/// Applies the hidden-child policy and replaces the helper process image.
///
/// The caller must dispatch this before launching untrusted work. The helper
/// compiles the seccomp filter its mode argument names, optionally applies an
/// owned Landlock manifest, installs the filter, and then `execve(2)`s the
/// command following the required `--` separator.
pub fn run_child_entry() -> Result<(), SandboxError> {
	#[cfg(not(target_os = "linux"))]
	{
		Err(SandboxError::UnsupportedHost { os: std::env::consts::OS })
	}
	#[cfg(target_os = "linux")]
	{
		run_child_entry_linux()
	}
}

/// Seccomp filters the helper can install, by the name it takes in its argv.
///
/// Every mode denies `ptrace`, `process_vm_*`, `pidfd_getfd`, `io_uring`, and
/// `pidfd_send_signal`. Every mode except [`Self::EnabledPidNamespace`] denies
/// the `kill` family too.
///
/// "Unix socketpairs only" means connected pairs, stream or seqpacket. Datagram
/// and raw Unix sockets are denied, alone or in a pair, because they can send
/// to any host socket whose name they know.
#[derive(Clone, Copy, Debug, Eq, EnumString, IntoStaticStr, PartialEq)]
pub enum FilterMode {
	/// No network; Unix socketpairs only. A Unix stream or seqpacket socket can
	/// be created outside a pair, but not connected.
	#[strum(serialize = "disabled-strict")]
	DisabledStrict,
	/// No network; Unix sockets may connect.
	#[strum(serialize = "disabled-unix")]
	DisabledUnix,
	/// Open network, with host processes visible to the command.
	#[strum(serialize = "enabled")]
	Enabled,
	/// Open network inside a private process namespace, which already keeps
	/// signals away from host processes.
	#[strum(serialize = "enabled-pid-namespace")]
	EnabledPidNamespace,
	/// Outbound network; Unix sockets may connect.
	#[strum(serialize = "outbound")]
	Outbound,
	/// Outbound network; Unix socketpairs only.
	#[strum(serialize = "outbound-unix-restricted")]
	OutboundUnixRestricted,
}

impl FilterMode {
	/// Selects the filter for a backend without a process namespace.
	pub fn for_spec(spec: &SandboxSpec) -> Self {
		match (spec.network, spec.unix_sockets.is_empty()) {
			(NetworkMode::Disabled, true) => Self::DisabledStrict,
			(NetworkMode::Disabled, false) => Self::DisabledUnix,
			(NetworkMode::Enabled, _) => Self::Enabled,
			(NetworkMode::Outbound, true) => Self::OutboundUnixRestricted,
			(NetworkMode::Outbound, false) => Self::Outbound,
		}
	}

	/// Selects the filter for a backend with a private process namespace. An
	/// open network keeps `timeout`, `kill`, and job control working there.
	pub fn for_namespaced_spec(spec: &SandboxSpec) -> Self {
		match Self::for_spec(spec) {
			Self::Enabled => Self::EnabledPidNamespace,
			mode => mode,
		}
	}

	/// Returns the helper argument that names this mode.
	pub fn argument(self) -> OsString {
		OsString::from(<&'static str>::from(self))
	}

	/// Reads the helper argument, refusing an unknown or missing name.
	#[cfg(target_os = "linux")]
	fn from_argument(argument: Option<OsString>) -> Result<Self, SandboxError> {
		argument
			.as_deref()
			.and_then(OsStr::to_str)
			.and_then(|name| name.parse().ok())
			.ok_or(SandboxError::InvalidSandboxChildArguments)
	}
}

/// Refuses `sendto` only when it names a destination: a non-null `dest_addr`
/// (argument 4) or a non-zero `addrlen` (argument 5). The `send(2)` form glibc
/// issues passes both as zero, and asyncio wakes its loop over a socketpair
/// that way. Socket creation is limited to AF_UNIX in the disabled modes, so a
/// null-address send can only reach a Unix peer the process already connected.
#[cfg(target_os = "linux")]
fn deny_addressed_sendto(
	rules: &mut std::collections::BTreeMap<i64, Vec<seccompiler::SeccompRule>>,
) -> Result<(), SandboxError> {
	use seccompiler::{SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};

	let destination = SeccompRule::new(vec![
		SeccompCondition::new(4, SeccompCmpArgLen::Qword, SeccompCmpOp::Ne, 0)
			.map_err(seccompiler::Error::from)?,
	])
	.map_err(seccompiler::Error::from)?;
	let length = SeccompRule::new(vec![
		SeccompCondition::new(5, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, 0)
			.map_err(seccompiler::Error::from)?,
	])
	.map_err(seccompiler::Error::from)?;
	rules.insert(libc::SYS_sendto, vec![destination, length]);
	Ok(())
}

/// Refuses `socket` or `socketpair` for every domain except `AF_UNIX`, and for
/// the `AF_UNIX` types that send to a named peer without `connect`: datagram,
/// and raw, which the kernel turns into datagram. `sendmsg` passes the name
/// behind a pointer that a filter cannot follow, so the socket itself must not
/// exist. On a connected stream socket the kernel refuses a name, and on a
/// connected seqpacket socket it ignores one.
#[cfg(target_os = "linux")]
fn unix_connections_only() -> Result<Vec<seccompiler::SeccompRule>, SandboxError> {
	use seccompiler::{
		SeccompCmpArgLen,
		SeccompCmpOp::{MaskedEq, Ne},
		SeccompCondition, SeccompRule,
	};

	/// The kernel's `SOCK_TYPE_MASK`: `SOCK_CLOEXEC` and `SOCK_NONBLOCK` share
	/// the argument with the type.
	const TYPE_MASK: u64 = 0xf;

	let refused = [
		(0, Ne, libc::AF_UNIX),
		(1, MaskedEq(TYPE_MASK), libc::SOCK_DGRAM),
		(1, MaskedEq(TYPE_MASK), libc::SOCK_RAW),
	];
	let rules = refused
		.into_iter()
		.map(|(argument, operator, value)| {
			let condition =
				SeccompCondition::new(argument, SeccompCmpArgLen::Dword, operator, value as u64)
					.map_err(seccompiler::Error::from)?;
			SeccompRule::new(vec![condition]).map_err(seccompiler::Error::from)
		})
		.collect::<Result<_, seccompiler::Error>>()?;
	Ok(rules)
}

#[cfg(target_os = "linux")]
fn compile_filter(mode: FilterMode) -> Result<seccompiler::BpfProgram, SandboxError> {
	use std::collections::BTreeMap;

	use seccompiler::{SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};

	fn deny(rules: &mut BTreeMap<i64, Vec<SeccompRule>>, syscall: i64) {
		rules.insert(syscall, Vec::new());
	}

	let mut rules = BTreeMap::new();
	for syscall in [
		libc::SYS_ptrace,
		libc::SYS_process_vm_readv,
		libc::SYS_process_vm_writev,
		libc::SYS_pidfd_getfd,
		libc::SYS_io_uring_setup,
		libc::SYS_io_uring_enter,
		libc::SYS_io_uring_register,
		// Names its target by descriptor, so no process namespace confines it.
		libc::SYS_pidfd_send_signal,
	] {
		deny(&mut rules, syscall);
	}
	if mode != FilterMode::EnabledPidNamespace {
		for syscall in [
			libc::SYS_kill,
			libc::SYS_tkill,
			libc::SYS_tgkill,
			libc::SYS_rt_sigqueueinfo,
			libc::SYS_rt_tgsigqueueinfo,
		] {
			deny(&mut rules, syscall);
		}
	}
	match mode {
		FilterMode::DisabledStrict => {
			rules.insert(libc::SYS_socket, unix_connections_only()?);
			rules.insert(libc::SYS_socketpair, unix_connections_only()?);
			for syscall in [
				libc::SYS_connect,
				libc::SYS_accept,
				libc::SYS_accept4,
				libc::SYS_bind,
				libc::SYS_listen,
				libc::SYS_getpeername,
				libc::SYS_getsockname,
				libc::SYS_shutdown,
				libc::SYS_sendmmsg,
				libc::SYS_recvmmsg,
				libc::SYS_getsockopt,
				libc::SYS_setsockopt,
			] {
				deny(&mut rules, syscall);
			}
			deny_addressed_sendto(&mut rules)?;
		},
		FilterMode::DisabledUnix => {
			let unix_only = SeccompRule::new(vec![
				SeccompCondition::new(
					0,
					SeccompCmpArgLen::Dword,
					SeccompCmpOp::Ne,
					libc::AF_UNIX as u64,
				)
				.map_err(seccompiler::Error::from)?,
			])
			.map_err(seccompiler::Error::from)?;
			rules.insert(libc::SYS_socket, vec![unix_only.clone()]);
			rules.insert(libc::SYS_socketpair, vec![unix_only]);
			for syscall in [libc::SYS_accept, libc::SYS_accept4, libc::SYS_bind, libc::SYS_listen] {
				deny(&mut rules, syscall);
			}
			deny_addressed_sendto(&mut rules)?;
		},
		FilterMode::Outbound => {
			for syscall in [libc::SYS_accept, libc::SYS_accept4, libc::SYS_bind, libc::SYS_listen] {
				deny(&mut rules, syscall);
			}
		},
		FilterMode::OutboundUnixRestricted => {
			let unix_socket = SeccompRule::new(vec![
				SeccompCondition::new(
					0,
					SeccompCmpArgLen::Dword,
					SeccompCmpOp::Eq,
					libc::AF_UNIX as u64,
				)
				.map_err(seccompiler::Error::from)?,
			])
			.map_err(seccompiler::Error::from)?;
			rules.insert(libc::SYS_socket, vec![unix_socket]);
			rules.insert(libc::SYS_socketpair, unix_connections_only()?);
			for syscall in [libc::SYS_accept, libc::SYS_accept4, libc::SYS_bind, libc::SYS_listen] {
				deny(&mut rules, syscall);
			}
		},
		FilterMode::Enabled | FilterMode::EnabledPidNamespace => {},
	}
	build_filter(rules)
}

/// Compiles `rules` into a program that answers `EPERM` for a matching system
/// call and allows every other one, x32 calls excepted.
#[cfg(target_os = "linux")]
fn build_filter(
	rules: std::collections::BTreeMap<i64, Vec<seccompiler::SeccompRule>>,
) -> Result<seccompiler::BpfProgram, SandboxError> {
	use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, TargetArch};

	let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(seccompiler::Error::from)?;
	let filter = SeccompFilter::new(
		rules,
		SeccompAction::Allow,
		SeccompAction::Errno(libc::EPERM as u32),
		arch,
	)
	.map_err(seccompiler::Error::from)?;
	let mut program = BpfProgram::try_from(filter).map_err(seccompiler::Error::from)?;
	if cfg!(target_arch = "x86_64") {
		refuse_x32_calls(&mut program)?;
	}
	Ok(program)
}

/// Makes `program` answer `EPERM` for every system call number from
/// `0x4000_0000` up.
///
/// An x32 call on `x86_64` passes the architecture check with that bit set in
/// its number, so it matches no rule and would be allowed. `seccompiler` has no
/// option for it. The refusal goes in right after the architecture check, whose
/// passing jump lands on it. Every other jump is relative and starts behind the
/// insertion, so none of them changes.
#[cfg(target_os = "linux")]
fn refuse_x32_calls(program: &mut seccompiler::BpfProgram) -> Result<(), SandboxError> {
	use seccompiler::sock_filter;

	const X32_SYSCALL_BIT: u32 = 0x4000_0000;
	// `BPF_LD | BPF_W | BPF_ABS`, `BPF_JMP | BPF_JEQ | BPF_K`,
	// `BPF_JMP | BPF_JGE | BPF_K` and `BPF_RET | BPF_K`.
	const LOAD: u16 = 0x20;
	const JUMP_IF_EQUAL: u16 = 0x15;
	const JUMP_IF_AT_LEAST: u16 = 0x35;
	const RETURN: u16 = 0x06;
	// Offsets in `struct seccomp_data`.
	const NUMBER: u32 = 0;
	const ARCHITECTURE: u32 = 4;

	let checks_architecture = matches!(program.as_slice(), [
		sock_filter { code: LOAD, k: ARCHITECTURE, .. },
		sock_filter { code: JUMP_IF_EQUAL, jt: 1, jf: 0, .. },
		sock_filter { code: RETURN, .. },
		..
	]);
	if !checks_architecture {
		return Err(SandboxError::SeccompLayout);
	}
	program.splice(3..3, [
		sock_filter { code: LOAD, jt: 0, jf: 0, k: NUMBER },
		sock_filter { code: JUMP_IF_AT_LEAST, jt: 0, jf: 1, k: X32_SYSCALL_BIT },
		sock_filter {
			code: RETURN,
			jt:   0,
			jf:   0,
			k:    libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
		},
	]);
	Ok(())
}

/// Newer forms of `fchmodat`, `setxattr` and `removexattr`, and the call that
/// sets inode flags, which `libc` does not name on every architecture. Their
/// numbers are the same on all of them.
#[cfg(target_os = "linux")]
const SYS_FCHMODAT2: i64 = 452;
#[cfg(target_os = "linux")]
const SYS_SETXATTRAT: i64 = 463;
#[cfg(target_os = "linux")]
const SYS_REMOVEXATTRAT: i64 = 466;
#[cfg(target_os = "linux")]
const SYS_FILE_SETATTR: i64 = 469;

#[cfg(target_os = "linux")]
fn compile_relay_filter() -> Result<seccompiler::BpfProgram, SandboxError> {
	use std::collections::BTreeMap;

	use seccompiler::{SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};

	fn deny(rules: &mut BTreeMap<i64, Vec<SeccompRule>>, syscall: i64) {
		rules.insert(syscall, Vec::new());
	}

	let mut rules = BTreeMap::new();
	for syscall in [
		libc::SYS_ptrace,
		libc::SYS_process_vm_readv,
		libc::SYS_process_vm_writev,
		libc::SYS_pidfd_getfd,
		libc::SYS_io_uring_setup,
		libc::SYS_io_uring_enter,
		libc::SYS_io_uring_register,
		libc::SYS_kill,
		libc::SYS_tkill,
		libc::SYS_tgkill,
		libc::SYS_rt_sigqueueinfo,
		libc::SYS_rt_tgsigqueueinfo,
		libc::SYS_pidfd_send_signal,
		libc::SYS_execve,
		libc::SYS_execveat,
		libc::SYS_openat,
		libc::SYS_openat2,
		libc::SYS_open_by_handle_at,
		libc::SYS_unlinkat,
		libc::SYS_renameat,
		libc::SYS_renameat2,
		libc::SYS_mkdirat,
		libc::SYS_linkat,
		libc::SYS_symlinkat,
		libc::SYS_mknodat,
		libc::SYS_truncate,
		libc::SYS_ftruncate,
		libc::SYS_fchmod,
		libc::SYS_fchmodat,
		SYS_FCHMODAT2,
		libc::SYS_fchown,
		libc::SYS_fchownat,
		libc::SYS_utimensat,
		libc::SYS_setxattr,
		libc::SYS_lsetxattr,
		libc::SYS_fsetxattr,
		SYS_SETXATTRAT,
		libc::SYS_removexattr,
		libc::SYS_lremovexattr,
		libc::SYS_fremovexattr,
		SYS_REMOVEXATTRAT,
		SYS_FILE_SETATTR,
		libc::SYS_bind,
		libc::SYS_listen,
		libc::SYS_socketpair,
	] {
		deny(&mut rules, syscall);
	}
	// These legacy path syscalls exist only on the x86 Linux ABI. The list above
	// covers architectures such as aarch64 that intentionally expose no
	// `SYS_open`/`SYS_unlink` constants.
	#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
	for syscall in [
		libc::SYS_open,
		libc::SYS_creat,
		libc::SYS_unlink,
		libc::SYS_rename,
		libc::SYS_mkdir,
		libc::SYS_rmdir,
		libc::SYS_link,
		libc::SYS_symlink,
		libc::SYS_mknod,
		libc::SYS_chmod,
		libc::SYS_chown,
		libc::SYS_lchown,
		libc::SYS_utime,
		libc::SYS_utimes,
		libc::SYS_futimesat,
	] {
		deny(&mut rules, syscall);
	}
	let unix_only = SeccompRule::new(vec![
		SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, libc::AF_UNIX as u64)
			.map_err(seccompiler::Error::from)?,
	])
	.map_err(seccompiler::Error::from)?;
	rules.insert(libc::SYS_socket, vec![unix_only]);
	build_filter(rules)
}

/// Raises loopback in this namespace and exits: the scoped relay's own step.
#[cfg(target_os = "linux")]
fn loopback_probe_child() -> ! {
	match bring_loopback_up() {
		Ok(()) => std::process::exit(0),
		Err(source) => {
			let chain = crate::ErrorChain(&source).to_string();
			let line = format!("{}: {chain}\n", RelayStage::LoopbackUp);
			let _ = io::Write::write_all(&mut io::stderr(), line.as_bytes());
			std::process::exit(1)
		},
	}
}

/// First word of the helper's step before Bubblewrap, see
/// [`pin_links_and_launch`].
pub const PIN_LINKS_ARG: &str = "--pin-links";

/// Makes each link named up to `--` a mount point, gives up every capability,
/// and becomes the program after it.
///
/// The kernel refuses to rename or remove a mount point. Bubblewrap follows a
/// link and would mount on what it leads to, so this step runs in a namespace
/// around the one of the command, which gets the mounts and cannot undo them.
#[cfg(target_os = "linux")]
fn pin_links_and_launch(mut args: impl Iterator<Item = OsString>) -> Result<(), SandboxError> {
	use std::os::unix::process::CommandExt as _;

	loop {
		let link = args
			.next()
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		if link == OsStr::new("--") {
			break;
		}
		let path = PathBuf::from(link);
		pin_link(&path).map_err(|source| SandboxError::BackendPath {
			backend: Backend::Bubblewrap,
			operation: SandboxOperation::Launch,
			path,
			source,
		})?;
	}
	let failed = |source| SandboxError::BackendIo {
		backend: Backend::Bubblewrap,
		operation: SandboxOperation::Launch,
		source,
	};
	drop_capabilities().map_err(failed)?;
	let launcher = args
		.next()
		.ok_or(SandboxError::InvalidSandboxChildArguments)?;
	Err(failed(std::process::Command::new(launcher).args(args).exec()))
}

#[cfg(target_os = "linux")]
fn system_call(result: libc::c_long) -> io::Result<libc::c_int> {
	if result < 0 {
		return Err(io::Error::last_os_error());
	}
	libc::c_int::try_from(result).map_err(io::Error::other)
}

/// Mounts the link at `path` onto itself. One that is gone, or is no link any
/// more, is left alone, as a directory above a denied path is.
#[cfg(target_os = "linux")]
fn pin_link(path: &Path) -> io::Result<()> {
	use std::{ffi::CString, os::fd::OwnedFd};

	/// `struct mount_attr` of `mount_setattr(2)`.
	#[repr(C)]
	struct MountAttributes {
		set:         u64,
		clear:       u64,
		propagation: u64,
		namespace:   u64,
	}
	/// `MOUNT_ATTR_RDONLY`, `MOUNT_ATTR_NOSUID` and `MOUNT_ATTR_NODEV`.
	/// Bubblewrap sets missing ones by path, which would follow the link.
	const ATTRIBUTES: u64 = 1 | 2 | 4;
	/// `OPEN_TREE_CLONE`.
	const CLONE: libc::c_int = 1;
	/// `MOVE_MOUNT_F_EMPTY_PATH` and `MOVE_MOUNT_T_EMPTY_PATH`.
	const BY_DESCRIPTOR: libc::c_int = 0x4 | 0x40;

	let name = CString::new(path.as_os_str().as_bytes())?;
	let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
	// SAFETY: `name` is a live, NUL-terminated string.
	let link = match system_call(unsafe { libc::open(name.as_ptr(), flags) }.into()) {
		// SAFETY: the kernel just returned this descriptor and nobody else owns it.
		Ok(descriptor) => File::from(unsafe { OwnedFd::from_raw_fd(descriptor) }),
		Err(error)
			if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
		{
			return Ok(());
		},
		Err(error) => return Err(error),
	};
	if !link.metadata()?.file_type().is_symlink() {
		return Ok(());
	}
	// The descriptor stands for the link from here on, whatever its name does.
	// SAFETY: a live descriptor and an empty, NUL-terminated name.
	let tree = system_call(unsafe {
		libc::syscall(
			libc::SYS_open_tree,
			link.as_raw_fd(),
			c"".as_ptr(),
			CLONE | libc::AT_EMPTY_PATH | libc::O_CLOEXEC,
		)
	})?;
	// SAFETY: the kernel just returned this descriptor and nobody else owns it.
	let tree = unsafe { OwnedFd::from_raw_fd(tree) };
	let attributes =
		MountAttributes { set: ATTRIBUTES, clear: 0, propagation: 0, namespace: 0 };
	// SAFETY: `attributes` lives through the call and its size is passed with it.
	system_call(unsafe {
		libc::syscall(
			libc::SYS_mount_setattr,
			tree.as_raw_fd(),
			c"".as_ptr(),
			libc::AT_EMPTY_PATH,
			&raw const attributes,
			size_of::<MountAttributes>(),
		)
	})?;
	// SAFETY: two live descriptors and empty, NUL-terminated names.
	system_call(unsafe {
		libc::syscall(
			libc::SYS_move_mount,
			tree.as_raw_fd(),
			c"".as_ptr(),
			link.as_raw_fd(),
			c"".as_ptr(),
			BY_DESCRIPTOR,
		)
	})?;
	Ok(())
}

/// Gives up every capability, also for the programs that follow.
#[cfg(target_os = "linux")]
fn drop_capabilities() -> io::Result<()> {
	#[repr(C)]
	struct Header {
		version: u32,
		pid:     libc::c_int,
	}
	/// `_LINUX_CAPABILITY_VERSION_3`, which takes two words for each set.
	const VERSION: u32 = 0x2008_0522;

	// SAFETY: `prctl` takes no pointer here.
	let cleared =
		unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) };
	system_call(cleared.into())?;
	let header = Header { version: VERSION, pid: 0 };
	let none = [0_u32; 6];
	// SAFETY: both point to live memory of the size this version reads.
	system_call(unsafe { libc::syscall(libc::SYS_capset, &raw const header, none.as_ptr()) })?;
	Ok(())
}

#[cfg(target_os = "linux")]
fn run_child_entry_linux() -> Result<(), SandboxError> {
	use std::os::unix::process::CommandExt as _;

	if std::env::args_os()
		.nth(2)
		.is_some_and(|arg| arg == OsStr::new(LOOPBACK_PROBE_ARG))
	{
		loopback_probe_child();
	}

	let mut args = std::env::args_os().skip(2).peekable();
	if args
		.next_if(|arg| arg == OsStr::new(PIN_LINKS_ARG))
		.is_some()
	{
		return pin_links_and_launch(args);
	}
	let program = compile_filter(FilterMode::from_argument(args.next())?)?;
	let guard = if args
		.next_if(|arg| arg == OsStr::new(pipe_guard::PIPE_GUARD_ARG))
		.is_some()
	{
		Some(
			args
				.next()
				.zip(args.next())
				.ok_or(SandboxError::InvalidSandboxChildArguments)?,
		)
	} else {
		None
	};
	let next = args
		.next()
		.ok_or(SandboxError::InvalidSandboxChildArguments)?;
	let (backend, command) = if next == OsStr::new("--landlock") {
		let policy = args
			.next()
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		let separator = args
			.next()
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		if separator != OsStr::new("--") {
			return Err(SandboxError::InvalidSandboxChildArguments);
		}
		apply_landlock(&policy)?;
		(Backend::Landlock, args.next())
	} else if next == OsStr::new("--proxy-relay") {
		let socket = args
			.next()
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		let port = args
			.next()
			.and_then(|value| value.to_string_lossy().parse::<u16>().ok())
			.filter(|port| *port != 0)
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		let separator = args
			.next()
			.ok_or(SandboxError::InvalidSandboxChildArguments)?;
		if separator != OsStr::new("--") {
			return Err(SandboxError::InvalidSandboxChildArguments);
		}
		spawn_proxy_relay(PathBuf::from(socket), port)?;
		(Backend::Bubblewrap, args.next())
	} else {
		if next != OsStr::new("--") {
			return Err(SandboxError::InvalidSandboxChildArguments);
		}
		(Backend::Bubblewrap, args.next())
	};
	let command = command.ok_or(SandboxError::InvalidSandboxChildArguments)?;
	// After the relay has its own process, which stays outside the domain.
	if let Some((abi, policy)) = &guard {
		pipe_guard::apply(abi, policy)?;
	}
	seccompiler::apply_filter(&program)?;
	let source = std::process::Command::new(command).args(args).exec();
	Err(SandboxError::BackendIo { backend, operation: SandboxOperation::Launch, source })
}

#[cfg(target_os = "linux")]
fn spawn_proxy_relay(socket: PathBuf, port: u16) -> Result<(), SandboxError> {
	let (ready, mut child_ready) = relay_ready_pipe().map_err(relay_launch_error)?;
	// SAFETY: the helper has not started any threads. The parent waits for the
	// isolated relay to finish its setup before installing the target filter.
	match unsafe { libc::fork() } {
		-1 => Err(relay_launch_error(io::Error::last_os_error())),
		0 => {
			drop(ready);
			let status = relay_child(&socket, port, &mut child_ready);
			if let Err(failure) = &status {
				failure.report(&mut child_ready);
			}
			std::process::exit(i32::from(status.is_err()));
		},
		pid => {
			drop(child_ready);
			if let Err(source) = wait_for_relay_ready(ready) {
				wait_for_relay_exit(pid);
				return Err(relay_launch_error(source));
			}
			Ok(())
		},
	}
}

#[cfg(target_os = "linux")]
fn relay_launch_error(source: io::Error) -> SandboxError {
	SandboxError::BackendIo {
		backend: Backend::Bubblewrap,
		operation: SandboxOperation::Launch,
		source,
	}
}

/// Relay child setup step that failed, reported to the helper over the
/// readiness pipe.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RelayStage {
	ConfigureProcess = 1,
	LoopbackUp,
	BindListener,
	InstallFilter,
	SignalReady,
	Serve,
}

#[cfg(target_os = "linux")]
impl RelayStage {
	const ALL: [Self; 6] = [
		Self::ConfigureProcess,
		Self::LoopbackUp,
		Self::BindListener,
		Self::InstallFilter,
		Self::SignalReady,
		Self::Serve,
	];

	fn from_code(code: u8) -> Option<Self> {
		Self::ALL.into_iter().find(|stage| *stage as u8 == code)
	}
}

#[cfg(target_os = "linux")]
impl fmt::Display for RelayStage {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::ConfigureProcess => "configuring the relay process",
			Self::LoopbackUp => "bringing loopback up",
			Self::BindListener => "binding the relay listener",
			Self::InstallFilter => "installing the relay seccomp filter",
			Self::SignalReady => "signalling relay readiness",
			Self::Serve => "serving relay connections",
		})
	}
}

/// Why the relay child exited instead of reporting readiness.
#[cfg(target_os = "linux")]
#[derive(Debug, Error)]
#[error("scoped relay child failed while {stage}")]
struct RelayChildFailure {
	stage: RelayStage,
	/// The OS error behind the failure; absent when the step failed without one.
	#[source]
	cause: Option<io::Error>,
}

#[cfg(target_os = "linux")]
impl RelayChildFailure {
	fn new(stage: RelayStage, errno: Option<i32>) -> Self {
		Self { stage, cause: errno.map(io::Error::from_raw_os_error) }
	}

	/// Tells the helper why this relay child is about to exit.
	fn report(&self, ready: &mut File) {
		let errno = self
			.cause
			.as_ref()
			.and_then(io::Error::raw_os_error)
			.unwrap_or(0);
		let mut frame = [0_u8; RELAY_FAILURE_FRAME_LEN];
		frame[1] = self.stage as u8;
		frame[2..].copy_from_slice(&errno.to_le_bytes());
		let _ = ready.write_all(&frame);
	}
}

/// Builds the failure for one relay child step, keeping the OS error number
/// carried anywhere in the failing error's source chain.
#[cfg(target_os = "linux")]
fn at<E: error::Error + 'static>(stage: RelayStage) -> impl FnOnce(E) -> RelayChildFailure {
	move |failure| RelayChildFailure::new(stage, os_error_code(&failure))
}

#[cfg(target_os = "linux")]
fn os_error_code(failure: &(dyn error::Error + 'static)) -> Option<i32> {
	let mut current = Some(failure);
	while let Some(failure) = current {
		if let Some(io_error) = failure.downcast_ref::<io::Error>() {
			return io_error.raw_os_error();
		}
		current = failure.source();
	}
	None
}

#[cfg(target_os = "linux")]
fn relay_ready_pipe() -> io::Result<(File, File)> {
	let mut fds = [-1; 2];
	// SAFETY: `fds` has space for both returned descriptors. CLOEXEC ensures a
	// target exec cannot mistake an unready relay for a successful startup.
	if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: `pipe2` returned owned descriptors exactly once.
	Ok(unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) })
}

#[cfg(target_os = "linux")]
fn wait_for_relay_ready(mut ready: File) -> io::Result<()> {
	let mut descriptor = libc::pollfd {
		fd:      ready.as_raw_fd(),
		events:  libc::POLLIN | libc::POLLHUP,
		revents: 0,
	};
	// SAFETY: `descriptor` is initialized and points to the owned readiness pipe.
	let polled = unsafe {
		libc::poll(
			&mut descriptor,
			1,
			i32::try_from(RELAY_READY_TIMEOUT.as_millis()).expect("relay timeout fits i32"),
		)
	};
	if polled == 0 {
		return Err(io::Error::new(io::ErrorKind::TimedOut, "scoped relay readiness timed out"));
	}
	if polled < 0 {
		return Err(io::Error::last_os_error());
	}
	let mut byte = [0_u8; 1];
	ready.read_exact(&mut byte)?;
	if byte == [1] {
		Ok(())
	} else {
		Err(read_relay_failure(&mut ready))
	}
}

/// Decodes the report that follows the relay child's failure marker. The child
/// sends the whole report in one pipe write, so a short read means it sent
/// none.
#[cfg(target_os = "linux")]
fn read_relay_failure(ready: &mut File) -> io::Error {
	let mut report = [0_u8; RELAY_FAILURE_FRAME_LEN - 1];
	if ready.read_exact(&mut report).is_ok()
		&& let Some(stage) = RelayStage::from_code(report[0])
	{
		let errno = i32::from_le_bytes([report[1], report[2], report[3], report[4]]);
		return io::Error::other(RelayChildFailure::new(stage, (errno != 0).then_some(errno)));
	}
	io::Error::other("scoped relay initialization failed")
}

#[cfg(target_os = "linux")]
fn wait_for_relay_exit(pid: libc::pid_t) {
	let mut status = 0;
	// SAFETY: `pid` is this helper's direct child and waiting only occurs after
	// the readiness pipe reported its setup failure or closure.
	loop {
		if unsafe { libc::waitpid(pid, &mut status, 0) } >= 0
			|| io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
		{
			return;
		}
	}
}

#[cfg(target_os = "linux")]
fn relay_child(socket: &Path, port: u16, ready: &mut File) -> Result<(), RelayChildFailure> {
	configure_relay_process().map_err(at(RelayStage::ConfigureProcess))?;

	bring_loopback_up().map_err(at(RelayStage::LoopbackUp))?;
	let listener = relay::bind(port).map_err(at(RelayStage::BindListener))?;
	install_relay_filter().map_err(at(RelayStage::InstallFilter))?;
	ready.write_all(&[1]).map_err(at(RelayStage::SignalReady))?;
	relay::serve(socket, &listener).map_err(at(RelayStage::Serve))
}

#[cfg(target_os = "linux")]
fn configure_relay_process() -> io::Result<()> {
	// The relay is owned by the target helper. A parent-death signal closes the
	// network bridge even if the target exits without orderly cleanup.
	// SAFETY: PR_SET_* settings are process-local Linux kernel controls.
	if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } != 0 {
		return Err(io::Error::last_os_error());
	}
	if unsafe { libc::getppid() } == 1 {
		return Err(io::Error::new(io::ErrorKind::Other, "relay parent exited during startup"));
	}
	// A target in the same PID namespace cannot inspect this trusted child
	// through /proc/<pid>/mem once dumpability is disabled.
	if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0
		|| unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0
	{
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

#[cfg(target_os = "linux")]
fn install_relay_filter() -> Result<(), SandboxError> {
	let filter = compile_relay_filter()?;
	seccompiler::apply_filter(&filter)?;
	Ok(())
}

#[cfg(target_os = "linux")]
fn bring_loopback_up() -> io::Result<()> {
	// Linux leaves the loopback device of a new namespace down until the owner of
	// the namespace enables it. Bubblewrap does so itself and then drops the
	// capability, so asking again for a device that is up would be refused.
	// SAFETY: the fd and `ifreq` are initialized for the documented SIOC* ioctls.
	let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
	if fd < 0 {
		return Err(io::Error::last_os_error());
	}
	let result = (|| {
		// SAFETY: zero initialization is valid for the C `ifreq` input buffer.
		let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
		request.ifr_name[0] = b'l' as libc::c_char;
		request.ifr_name[1] = b'o' as libc::c_char;
		// SAFETY: SIOCGIFFLAGS fills the flags union member of `request`.
		if unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut request) } != 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: the preceding ioctl initialized this union member.
		if unsafe { request.ifr_ifru.ifru_flags } & libc::IFF_UP as libc::c_short != 0 {
			return Ok(());
		}
		// SAFETY: as above.
		unsafe { request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short };
		// SAFETY: SIOCSIFFLAGS consumes the initialized flags union member.
		if unsafe { libc::ioctl(fd, libc::SIOCSIFFLAGS, &request) } != 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(())
	})();
	// SAFETY: `fd` is owned by this function and is no longer used.
	unsafe { libc::close(fd) };
	result
}

#[cfg(target_os = "linux")]
fn apply_landlock(policy: &OsStr) -> Result<(), SandboxError> {
	use landlock::{
		ABI, Access as _, AccessFs, CompatLevel, Compatible as _, Ruleset, RulesetAttr,
		RulesetCreatedAttr, RulesetStatus,
	};

	let policy = Policy::decode(policy).map_err(|source| SandboxError::BackendIo {
		backend: Backend::Landlock,
		operation: SandboxOperation::Launch,
		source,
	})?;
	let abi = ABI::V5;
	let access_all = AccessFs::from_all(abi);
	let access_read = AccessFs::from_read(abi);
	let ruleset = Ruleset::default()
		.set_compatibility(CompatLevel::HardRequirement)
		.handle_access(access_all)?
		.create()?;
	let ruleset = if policy.read_all {
		ruleset.add_rules(landlock::path_beneath_rules(["/"], access_read))?
	} else {
		ruleset.add_rules(landlock::path_beneath_rules(&policy.readable, access_read))?
	};
	let ruleset = ruleset.add_rules(landlock::path_beneath_rules(&policy.writable, access_all))?;
	let status = ruleset.restrict_self()?;
	if status.ruleset != RulesetStatus::FullyEnforced {
		return Err(SandboxError::LandlockNotEnforced);
	}
	Ok(())
}

/// Paths a Landlock launch may use, carried to the helper in one argument:
/// `POLICY_MAGIC`, the SHA-256 of the body in hexadecimal, then the body. The
/// body is `a` (read everything) or `s` (read only what is listed), followed by
/// one `r<length>:<path>` or `w<length>:<path>` record for each path.
#[cfg(target_os = "linux")]
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Policy {
	pub(super) read_all: bool,
	pub(super) readable: Vec<PathBuf>,
	pub(super) writable: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
impl Policy {
	fn for_spec(spec: &SandboxSpec, program: &Path) -> Self {
		let read_all = spec.readable.is_empty();
		let mut readable = if read_all {
			Vec::new()
		} else {
			super::bubblewrap::runtime_closure(program)
		};
		readable.extend(spec.readable.iter().cloned());
		readable.extend(spec.unix_sockets.iter().cloned());
		if let Some(dir) = &spec.dir {
			insert_path(&mut readable, dir.clone());
		}
		let mut writable = if matches!(spec.write, WriteMode::Scoped | WriteMode::Overlay) {
			spec.writable.clone()
		} else {
			Vec::new()
		};
		if spec.allow_temp {
			for root in temp_roots() {
				insert_path(&mut writable, root);
			}
		}
		Self { read_all, readable, writable }
	}

	pub(super) fn encode(&self) -> io::Result<OsString> {
		let mut body = vec![if self.read_all { b'a' } else { b's' }];
		for (kind, paths) in [('r', &self.readable), ('w', &self.writable)] {
			for path in paths {
				let path = path.as_os_str().as_bytes();
				write!(body, "{kind}{}:", path.len())?;
				body.extend_from_slice(path);
			}
		}
		let mut policy = POLICY_MAGIC.to_vec();
		write!(policy, "{}", Hash32::sum(&body))?;
		policy.append(&mut body);
		if policy.len() > MAX_POLICY_LEN {
			return Err(io::Error::new(
				io::ErrorKind::ArgumentListTooLong,
				"the Landlock policy names too many paths for one argument",
			));
		}
		Ok(OsString::from_vec(policy))
	}

	/// Reads the helper argument, refusing one that differs in any byte from
	/// what [`Self::encode`] wrote.
	pub(super) fn decode(policy: &OsStr) -> io::Result<Self> {
		let invalid =
			|| io::Error::new(io::ErrorKind::InvalidData, "invalid or altered Landlock policy");
		let (digest, body) = policy
			.as_bytes()
			.strip_prefix(POLICY_MAGIC)
			.and_then(|rest| rest.split_at_checked(POLICY_DIGEST_LEN))
			.ok_or_else(invalid)?;
		if Hash32::sum(body).to_string().as_bytes() != digest {
			return Err(invalid());
		}
		let (scope, mut rest) = body.split_first().ok_or_else(invalid)?;
		let read_all = match scope {
			b'a' => true,
			b's' => false,
			_ => return Err(invalid()),
		};
		let mut decoded = Self { read_all, readable: Vec::new(), writable: Vec::new() };
		while let Some((kind, record)) = rest.split_first() {
			let separator = record
				.iter()
				.position(|byte| *byte == b':')
				.ok_or_else(invalid)?;
			let length = std::str::from_utf8(&record[..separator])
				.ok()
				.and_then(|length| length.parse().ok())
				.ok_or_else(invalid)?;
			let (path, tail) = record[separator + 1..]
				.split_at_checked(length)
				.ok_or_else(invalid)?;
			let paths = match kind {
				b'r' => &mut decoded.readable,
				b'w' => &mut decoded.writable,
				_ => return Err(invalid()),
			};
			paths.push(PathBuf::from(OsStr::from_bytes(path)));
			rest = tail;
		}
		Ok(decoded)
	}
}

#[cfg(all(test, target_os = "linux"))]
mod filter_properties;

#[cfg(all(test, target_os = "linux"))]
mod kernel_verdict_tests;

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use std::{
		ffi::{OsStr, OsString},
		io::{self, Write as _},
		os::unix::ffi::{OsStrExt as _, OsStringExt as _},
		path::{Path, PathBuf},
	};

	use super::{
		FilterMode, MAX_POLICY_LEN, POLICY_PLACEHOLDER, Policy, RelayChildFailure, RelayStage, at,
		capabilities, compile, compile_filter, compile_relay_filter, configure_relay_process,
		filter_properties::{self, Call, MODES},
		insert_policy, refuse_x32_calls, relay_launch_error, relay_ready_pipe, wait_for_relay_ready,
	};
	use crate::{
		Backend, DegradationPolicy, ErrorChain, NetworkMode, SandboxError, SandboxOperation,
		SandboxSpec, WriteMode,
	};

	/// Whether `program` compares the system call number with `syscall`. The
	/// opcode is `BPF_JMP | BPF_JEQ | BPF_K`, so a jump offset of the same value
	/// does not count.
	fn guards(program: &seccompiler::BpfProgram, syscall: i64) -> bool {
		program
			.iter()
			.any(|instruction| instruction.code == 0x15 && instruction.k == syscall as u32)
	}

	/// Runs `program` on a system call that has only a first argument.
	fn verdict(program: &seccompiler::BpfProgram, arch: u32, number: u32, first: u64) -> u32 {
		let args = [first, 0, 0, 0, 0, 0];
		filter_properties::verdict(program, &Call { arch, number, instruction_pointer: 0, args })
	}

	#[test]
	fn every_filter_refuses_x32_numbers_and_keeps_its_other_verdicts() {
		const X32: u32 = 0x4000_0000;
		const ARCH_I386: u32 = 0x4000_0003;
		const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
		const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
		const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;

		let mut filters: Vec<_> = MODES
			.into_iter()
			.map(|mode| (format!("{mode:?}"), compile_filter(mode).expect("filter")))
			.collect();
		filters.push(("relay".to_owned(), compile_relay_filter().expect("relay filter")));
		for (name, program) in &mut filters {
			// Only an `x86_64` kernel has x32 calls. The insertion itself does not
			// depend on the architecture, so prove it everywhere.
			if !cfg!(target_arch = "x86_64") {
				refuse_x32_calls(program).expect("architecture check comes first");
			}
			let native = program[1].k;
			let getpid = libc::SYS_getpid as u32;
			let ptrace = libc::SYS_ptrace as u32;

			assert_eq!(verdict(program, native, getpid, 0), ALLOW, "{name}");
			assert_eq!(verdict(program, native, ptrace, 0), REFUSE, "{name}");
			assert_eq!(verdict(program, native, X32 - 1, 0), ALLOW, "{name}");
			// 521 is the x32 number of `ptrace`, which no native rule names.
			for number in [X32, X32 | getpid, X32 | ptrace, X32 | 521, u32::MAX] {
				assert_eq!(verdict(program, native, number, 0), REFUSE, "{name}, {number:#x}");
			}
			for number in [getpid, ptrace, X32 | getpid] {
				assert_eq!(verdict(program, ARCH_I386, number, 0), KILL, "{name}, {number:#x}");
			}
		}

		// The rules behind the insertion still jump where they did.
		let strict = &filters[0].1;
		let native = strict[1].k;
		let socket = libc::SYS_socket as u32;
		assert_eq!(verdict(strict, native, socket, libc::AF_UNIX as u64), ALLOW);
		assert_eq!(verdict(strict, native, socket, libc::AF_INET as u64), REFUSE);
	}

	#[test]
	fn a_program_without_a_leading_architecture_check_is_not_patched() {
		let mut program = compile_filter(FilterMode::Enabled).expect("filter");
		program.remove(0);
		let before = program.clone();
		assert!(matches!(refuse_x32_calls(&mut program), Err(SandboxError::SeccompLayout)));
		assert_eq!(program, before);
	}

	fn policy() -> Policy {
		Policy {
			read_all: false,
			readable: vec!["/usr/lib".into(), "/srv/w3:/odd\nname".into()],
			writable: vec![PathBuf::from(OsString::from_vec(b"/srv/\xff\xfe".to_vec())), "/".into()],
		}
	}

	#[test]
	fn a_policy_survives_its_trip_through_the_argument() {
		let nothing = Policy { read_all: true, readable: Vec::new(), writable: Vec::new() };
		for policy in [policy(), nothing] {
			let argument = policy.encode().expect("encoded policy");
			assert!(!argument.as_bytes().contains(&0), "an argument cannot hold a NUL");
			assert_eq!(Policy::decode(&argument).expect("decoded policy"), policy);
		}
	}

	#[test]
	fn the_policy_itself_replaces_only_the_helper_s_placeholder() {
		let writable = tempfile::tempdir().expect("writable directory");
		let mut spec = SandboxSpec::new("/bin/true");
		spec.arg(POLICY_PLACEHOLDER);
		spec.set_write(WriteMode::Scoped).set_allow_temp(true);
		spec.allow_write(writable.path()).expect("write scope");
		let requested = spec.requested_capabilities();
		spec.set_degradation(DegradationPolicy::AllowCaveats);
		let enforced = requested.intersection(capabilities());
		let plan = compile(&spec, Path::new("/bin/true"), requested, enforced).expect("plan");
		let mut args = plan.argv()[1..].to_vec();
		insert_policy(Backend::Landlock, &spec, &mut args).expect("policy argument");

		let carried = Policy::decode(&args[3]).expect("the argument after --landlock");
		assert_eq!(carried, Policy::for_spec(&spec, Path::new("/bin/true")));
		assert!(carried.writable.contains(&spec.writable[0]));
		assert_eq!(args.last().expect("command argument"), POLICY_PLACEHOLDER);
	}

	#[test]
	fn an_altered_policy_is_refused() {
		let argument = policy().encode().expect("encoded policy").into_vec();
		for index in 0..argument.len() {
			let mut altered = argument.clone();
			altered[index] ^= 1;
			assert!(Policy::decode(OsStr::from_bytes(&altered)).is_err(), "byte {index}");
			assert!(Policy::decode(OsStr::from_bytes(&argument[..index])).is_err(), "cut at {index}");
		}
		let mut longer = argument;
		longer.extend_from_slice(b"w1:/");
		assert!(Policy::decode(OsStr::from_bytes(&longer)).is_err(), "added record");
		assert!(Policy::decode(OsStr::new("/tmp/omp-sandbox-landlock-x")).is_err(), "a path");
	}

	#[test]
	fn a_policy_too_long_for_one_argument_is_refused() {
		let mut policy = policy();
		policy.writable = vec![PathBuf::from("/".repeat(1024)); MAX_POLICY_LEN / 1024 + 1];
		let error = policy
			.encode()
			.expect_err("policy above the argument limit");
		assert_eq!(error.kind(), io::ErrorKind::ArgumentListTooLong);
	}

	#[test]
	fn strict_filter_is_a_larger_deny_program() {
		let strict = compile_filter(FilterMode::DisabledStrict).expect("strict filter");
		let enabled = compile_filter(FilterMode::Enabled).expect("baseline filter");
		assert!(strict.len() > enabled.len());
	}

	#[test]
	fn filter_mode_arguments_are_a_closed_set() {
		for mode in MODES {
			let parsed = FilterMode::from_argument(Some(mode.argument())).expect("known mode");
			assert_eq!(parsed, mode);
		}
		for refused in [
			None,
			Some(""),
			Some("--"),
			Some("Enabled"),
			Some("enabled "),
			Some("/tmp/omp-sandbox-bpf-x"),
		] {
			assert!(
				matches!(
					FilterMode::from_argument(refused.map(Into::into)),
					Err(SandboxError::InvalidSandboxChildArguments)
				),
				"{refused:?} must be refused"
			);
		}
	}

	#[test]
	fn every_filter_denies_tracing_memory_access_io_uring_and_pidfd_signals() {
		for mode in MODES {
			let filter = compile_filter(mode).expect("filter");
			for syscall in [
				libc::SYS_ptrace,
				libc::SYS_process_vm_readv,
				libc::SYS_process_vm_writev,
				libc::SYS_io_uring_setup,
				libc::SYS_io_uring_enter,
				libc::SYS_io_uring_register,
				libc::SYS_pidfd_send_signal,
			] {
				assert!(guards(&filter, syscall), "{mode:?} must guard syscall {syscall}");
			}
		}
	}

	#[test]
	fn only_an_open_network_in_a_process_namespace_permits_the_kill_family() {
		for mode in MODES {
			let filter = compile_filter(mode).expect("filter");
			for syscall in [
				libc::SYS_kill,
				libc::SYS_tkill,
				libc::SYS_tgkill,
				libc::SYS_rt_sigqueueinfo,
				libc::SYS_rt_tgsigqueueinfo,
			] {
				assert_eq!(
					guards(&filter, syscall),
					mode != FilterMode::EnabledPidNamespace,
					"{mode:?}, syscall {syscall}"
				);
			}
		}

		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_network(NetworkMode::Enabled);
		assert_eq!(FilterMode::for_spec(&spec), FilterMode::Enabled);
		assert_eq!(FilterMode::for_namespaced_spec(&spec), FilterMode::EnabledPidNamespace);
		for network in [NetworkMode::Disabled, NetworkMode::Outbound] {
			spec.set_network(network);
			assert_eq!(FilterMode::for_namespaced_spec(&spec), FilterMode::for_spec(&spec));
		}
	}

	#[test]
	fn filters_deny_host_process_signals() {
		let enabled = compile_filter(FilterMode::Enabled).expect("baseline filter");
		for syscall in [
			libc::SYS_kill,
			libc::SYS_tkill,
			libc::SYS_tgkill,
			libc::SYS_rt_sigqueueinfo,
			libc::SYS_rt_tgsigqueueinfo,
			libc::SYS_pidfd_send_signal,
		] {
			assert!(
				enabled
					.iter()
					.any(|instruction| instruction.k == syscall as u32),
				"filter must guard syscall {syscall}",
			);
		}
	}

	#[test]
	fn relay_filter_denies_process_access_exec_and_filesystem_opens() {
		let filter = compile_relay_filter().expect("relay filter");
		for syscall in [
			libc::SYS_ptrace,
			libc::SYS_process_vm_readv,
			libc::SYS_process_vm_writev,
			libc::SYS_execve,
			libc::SYS_execveat,
			libc::SYS_openat,
			libc::SYS_openat2,
			libc::SYS_unlinkat,
			libc::SYS_renameat,
			libc::SYS_kill,
			libc::SYS_rt_sigqueueinfo,
			libc::SYS_rt_tgsigqueueinfo,
		] {
			assert!(
				filter
					.iter()
					.any(|instruction| instruction.k == syscall as u32),
				"relay filter must guard syscall {syscall}",
			);
		}
		assert!(
			filter
				.iter()
				.any(|instruction| instruction.k == libc::SYS_socket as u32),
			"relay filter must only create Unix sockets",
		);
	}

	/// Both calls stood in the list for x86 only, although aarch64 has them, so
	/// the relay filter allowed them there.
	#[test]
	fn relay_filter_refuses_fchmodat_and_truncate_on_every_architecture() {
		let filter = compile_relay_filter().expect("relay filter");
		let native = filter[1].k;
		for syscall in [libc::SYS_fchmodat, libc::SYS_truncate] {
			assert_eq!(
				verdict(&filter, native, syscall as u32, 0),
				libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
				"relay filter must refuse syscall {syscall}"
			);
		}
	}

	#[test]
	fn relay_readiness_requires_an_explicit_success_byte() {
		let (ready, mut child_ready) = relay_ready_pipe().expect("readiness pipe");
		child_ready.write_all(&[1]).expect("ready byte");
		wait_for_relay_ready(ready).expect("relay ready");

		let (ready, child_ready) = relay_ready_pipe().expect("failure pipe");
		drop(child_ready);
		assert!(wait_for_relay_ready(ready).is_err());
	}

	#[test]
	fn relay_failure_report_reaches_the_helper_with_stage_and_os_error() {
		for stage in RelayStage::ALL {
			for errno in [Some(libc::EADDRINUSE), None] {
				let (ready, mut child_ready) = relay_ready_pipe().expect("readiness pipe");
				RelayChildFailure::new(stage, errno).report(&mut child_ready);

				let error = wait_for_relay_ready(ready).expect_err("a failure marker is not readiness");
				let failure = error
					.get_ref()
					.and_then(|inner| inner.downcast_ref::<RelayChildFailure>())
					.expect("the relay child's reason, not the generic message");
				assert_eq!(failure.stage, stage);
				assert_eq!(failure.cause.as_ref().and_then(io::Error::raw_os_error), errno);
			}
		}
	}

	#[test]
	fn relay_failure_marker_without_a_report_keeps_the_generic_message() {
		let (ready, mut child_ready) = relay_ready_pipe().expect("readiness pipe");
		child_ready.write_all(&[0]).expect("failure marker");
		drop(child_ready);

		let error = wait_for_relay_ready(ready).expect_err("a failure marker is not readiness");
		assert!(
			error
				.get_ref()
				.and_then(|inner| inner.downcast_ref::<RelayChildFailure>())
				.is_none()
		);
		assert_eq!(error.to_string(), "scoped relay initialization failed");
	}

	#[test]
	fn relay_failure_stage_and_os_error_appear_in_the_printed_error() {
		let (ready, mut child_ready) = relay_ready_pipe().expect("readiness pipe");
		RelayChildFailure::new(RelayStage::BindListener, Some(libc::EADDRINUSE))
			.report(&mut child_ready);
		let error = wait_for_relay_ready(ready).expect_err("a failure marker is not readiness");

		// What every child-entry dispatch site prints for the error it receives.
		let printed = ErrorChain(&relay_launch_error(error)).to_string();
		assert!(printed.contains("binding the relay listener"), "stage missing from {printed:?}");
		assert!(printed.contains("os error 98"), "errno missing from {printed:?}");
	}

	#[test]
	fn relay_step_failures_keep_the_os_error_behind_them() {
		let direct = at(RelayStage::LoopbackUp)(io::Error::from_raw_os_error(libc::EPERM));
		assert_eq!(direct.stage, RelayStage::LoopbackUp);
		assert_eq!(direct.cause.as_ref().and_then(io::Error::raw_os_error), Some(libc::EPERM));

		let wrapped = at(RelayStage::InstallFilter)(SandboxError::BackendIo {
			backend:   Backend::Bubblewrap,
			operation: SandboxOperation::Launch,
			source:    io::Error::from_raw_os_error(libc::EACCES),
		});
		assert_eq!(wrapped.cause.as_ref().and_then(io::Error::raw_os_error), Some(libc::EACCES));

		let without = at(RelayStage::ConfigureProcess)(io::Error::other("relay parent exited"));
		assert!(without.cause.is_none());
	}

	#[test]
	fn relay_process_is_non_dumpable_and_cannot_gain_privileges() {
		// SAFETY: the child performs only process-local prctls and exits through
		// `_exit`, preserving the concurrent test process.
		match unsafe { libc::fork() } {
			-1 => panic!("fork relay defense child"),
			0 => {
				let configured = configure_relay_process().is_ok();
				// SAFETY: these documented prctl getters take no pointer arguments.
				let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) };
				let no_new_privs = unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) };
				// SAFETY: exit without invoking post-fork Rust cleanup.
				unsafe { libc::_exit(i32::from(!(configured && dumpable == 0 && no_new_privs == 1))) };
			},
			pid => {
				let mut status = 0;
				// SAFETY: `pid` is this test's direct child.
				assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
				assert_eq!(status, 0, "relay defense child failed");
			},
		}
	}

	#[test]
	fn socket_filters_preserve_private_unix_socketpairs() {
		let strict = compile_filter(FilterMode::DisabledStrict).expect("strict filter");
		let outbound = compile_filter(FilterMode::Outbound).expect("outbound filter");
		let outbound_no_unix =
			compile_filter(FilterMode::OutboundUnixRestricted).expect("outbound Unix filter");
		assert!(
			strict
				.iter()
				.any(|instruction| instruction.k == libc::SYS_socket as u32),
			"strict filter must conditionally guard socket",
		);
		assert!(
			strict
				.iter()
				.any(|instruction| instruction.k == libc::SYS_socketpair as u32),
			"strict filter must conditionally guard socketpair",
		);
		assert!(
			outbound_no_unix
				.iter()
				.any(|instruction| instruction.k == libc::SYS_socket as u32),
			"outbound no-Unix filter must guard socket",
		);
		assert!(
			outbound_no_unix
				.iter()
				.any(|instruction| instruction.k == libc::SYS_socketpair as u32),
			"outbound no-Unix filter must guard socketpair",
		);
		assert!(
			outbound_no_unix.len() > outbound.len(),
			"outbound no-Unix filter must include AF_UNIX socket rules",
		);

		let mut no_unix = SandboxSpec::new("/bin/true");
		no_unix.set_network(NetworkMode::Outbound);
		assert!(matches!(FilterMode::for_spec(&no_unix), FilterMode::OutboundUnixRestricted));
		no_unix.unix_sockets.push("/tmp/allowed.sock".into());
		assert!(matches!(FilterMode::for_spec(&no_unix), FilterMode::Outbound));
	}
}
