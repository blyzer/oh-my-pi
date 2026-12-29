//! Landlock inside Bubblewrap, against writes to named pipes of the host.
//!
//! A read-only mount does not stop a write to a named pipe in it: the kernel
//! checks the mount for files and directories only. So the helper that starts
//! the command in the finished mount namespace puts it in a Landlock domain
//! first, which may write where the mounts are writable and nowhere else.
//!
//! The domain handles rights to write only. What can be read is what is
//! mounted, and a rule for that would repeat the mounts. It leaves out
//! `IOCTL_DEV`, because Bubblewrap mounts all but its own `/dev` without device
//! nodes, and the scopes of ABI 6: the PID namespace and the seccomp filter
//! already hold signals, and abstract sockets are in reach with the network
//! enabled only, where a scope would change what programs can use today.

use std::{collections::BTreeMap, ffi::OsString, path::Path};
#[cfg(target_os = "linux")]
use std::{
	ffi::OsStr,
	io,
	os::fd::{BorrowedFd, RawFd},
};
#[cfg(target_os = "linux")]
use std::{fs, path::PathBuf};

use super::landlock;
#[cfg(target_os = "linux")]
use super::landlock::Policy;
#[cfg(target_os = "linux")]
use crate::{Backend, SandboxError, SandboxOperation};
use crate::{Capability, Caveat, Plan};

#[cfg(test)]
mod mount_replay_tests;

/// Helper argument before the ABI and the policy of the domain.
#[cfg(target_os = "linux")]
pub const PIPE_GUARD_ARG: &str = "--write-view";

/// The first ABI with a right for renames and links between directories. An
/// older one refuses them all, inside a writable root too, which git, cargo
/// and package managers do not survive.
const MIN_ABI: u32 = 2;
/// The first ABI with a right to truncate. Before it a domain does not judge
/// that, and a named pipe has nothing to truncate: the mounts decide it.
#[cfg(target_os = "linux")]
const TRUNCATE_ABI: u32 = 3;

/// Shared memory of the sandbox's own `/dev`: POSIX semaphores and segments,
/// such as those of Python's `multiprocessing`, are files made here.
const SHARED_MEMORY: &str = "/dev/shm";

/// What a command writes besides the writable mounts, as files that exist: none
/// of these places can hold a named pipe of the host.
#[cfg(target_os = "linux")]
const WRITTEN_IN_PLACE: [&str; 8] = [
	// Output thrown away, by nearly every script.
	"/dev/null",
	// Accepts and drops writes; programs open it for both directions to map it.
	"/dev/zero",
	// Exists to make a write fail with `ENOSPC`.
	"/dev/full",
	// Programs may add entropy.
	"/dev/random",
	"/dev/urandom",
	// Prompts, pagers and job control talk to the terminal by this name.
	"/dev/tty",
	// Terminals that the command makes, `ptmx` included: `/dev/ptmx` is a link
	// into it. A file system of the sandbox's own.
	"/dev/pts",
	// The private process table: `uid_map` and `setgroups` of a new user
	// namespace, `oom_score_adj`, `comm`. A link below `/proc/<pid>/fd` or
	// `/proc/<pid>/root` is judged by what it leads to, not by this rule.
	"/proc",
];

/// Whether this kernel lets a Bubblewrap launch refuse writes to named pipes
/// outside the writable places.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PipeGuard {
	/// Landlock refuses them.
	Blocks {
		/// The Landlock ABI of the kernel.
		abi: u32,
	},
	/// The kernel was built without Landlock, or it is off since boot.
	Absent,
	/// The kernel's Landlock would also refuse ordinary renames.
	TooOld {
		/// The Landlock ABI of the kernel.
		abi: u32,
	},
}

impl PipeGuard {
	/// Asks the running kernel.
	#[must_use]
	pub fn detect() -> Self {
		Self::for_abi(landlock::abi())
	}

	/// What a kernel with this Landlock ABI can do.
	#[must_use]
	pub const fn for_abi(abi: Option<u32>) -> Self {
		match abi {
			None => Self::Absent,
			Some(abi) if abi < MIN_ABI => Self::TooOld { abi },
			Some(abi) => Self::Blocks { abi },
		}
	}

	/// Whether writes to named pipes outside the writable places are refused.
	#[must_use]
	pub const fn blocks(self) -> bool {
		matches!(self, Self::Blocks { .. })
	}

	/// What a command can do because the kernel lacks the guard, for the log
	/// and for the user.
	#[must_use]
	pub const fn gap(self) -> Option<&'static str> {
		match self {
			Self::Blocks { .. } => None,
			Self::Absent => Some(
				"this kernel has no Landlock, or it is off since boot, so named pipes in visible \
				 folders are not blocked: a command can write to a host named pipe that it can see, \
				 also in a read-only folder",
			),
			Self::TooOld { .. } => Some(
				"the Landlock of this kernel is too old (Linux 5.19 or later is needed), so named \
				 pipes in visible folders are not blocked: a command can write to a host named pipe \
				 that it can see, also in a read-only folder",
			),
		}
	}
}

/// Records in `plan` what `guard` means for a Bubblewrap launch. A plan whose
/// named pipes stay open does not claim [`Capability::IpcRestrict`], and is
/// not refused for that either: the command runs as it would without Landlock.
pub fn plan(plan: &mut Plan, guard: PipeGuard) {
	plan.set_pipe_guard(guard);
	let gap = if let Some(gap) = guard.gap() {
		gap
	} else {
		plan.add_caveat(Caveat::general(
			"programs in the sandbox cannot mount file systems, also not in a user namespace of \
			 their own, so bwrap, podman and `unshare --mount` fail in it",
		));
		let (_, gap) = write_rules(mounts(plan.argv()));
		if !gap {
			return;
		}
		"a host named pipe in a write-protected place below a writable directory can still be \
		 written to"
	};
	plan.concede(Caveat::capability(Capability::IpcRestrict, gap));
}

/// The arguments of the Bubblewrap that confines the command, up to its `--`.
fn mounts(args: &[OsString]) -> &[OsString] {
	let own = &args[own_arguments(args)..];
	let mut end = 0;
	while own.get(end).is_some_and(|arg| arg != "--") {
		// The text of a link is the workspace's, and may be `--` too.
		end += if own[end] == "--symlink" { 3 } else { 1 };
	}
	&own[..end.min(own.len())]
}

/// Where the arguments of the Bubblewrap that confines the command start: after
/// the step that pins links, when there is one.
pub fn own_arguments(args: &[OsString]) -> usize {
	args
		.iter()
		.position(|arg| arg == landlock::PIN_LINKS_ARG)
		.and_then(|step| Some(step + args[step..].iter().position(|arg| arg == "--")? + 1))
		.unwrap_or(0)
}

/// What a mount puts in its place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
	/// Files that the command may write.
	Writable,
	/// Files of the host that it may only read, named pipes among them.
	ReadOnly,
	/// An empty file system.
	Empty,
	/// Processes or devices of the sandbox's own.
	Private,
}

/// Adds a mount to those in view, which hides what is at its place and below.
fn cover<'a>(visible: &mut BTreeMap<&'a Path, Layer>, place: &'a Path, mut layer: Layer) {
	// A folder that is mounted entry by entry starts as an empty file system.
	// It stays one writable place: a rule for each entry might not fit.
	if layer == Layer::Empty && visible.get(place) == Some(&Layer::Writable) {
		layer = Layer::Writable;
	}
	let hidden = visible
		.range::<&Path, _>(place..)
		.map(|(below, _)| *below)
		.take_while(|below| below.starts_with(place))
		.collect::<Vec<_>>();
	for below in hidden {
		visible.remove(below);
	}
	visible.insert(place, layer);
}

/// Makes `mounts` in their order and returns those that are still in view at
/// the end, by place.
fn visible(mounts: &[OsString]) -> BTreeMap<&Path, Layer> {
	let mut visible = BTreeMap::new();
	let mut rest = mounts;
	while let [option, operands @ ..] = rest {
		// Operands are skipped with their option, because the text of a link may
		// look like one. `--remount-ro` seals file systems of the sandbox only.
		let (layer, count) = match option.to_str() {
			Some("--bind" | "--bind-try") => (Some(Layer::Writable), 2),
			Some("--ro-bind" | "--ro-bind-try" | "--dev-bind") => (Some(Layer::ReadOnly), 2),
			Some("--tmpfs") => (Some(Layer::Empty), 1),
			Some("--proc" | "--dev") => (Some(Layer::Private), 1),
			Some("--symlink") => (None, 2),
			_ => (None, 0),
		};
		let (operands, next) = operands.split_at(count.min(operands.len()));
		if let (Some(layer), Some(place)) = (layer, operands.last()) {
			cover(&mut visible, Path::new(place), layer);
		}
		if option == "--dev" {
			cover(&mut visible, Path::new(SHARED_MEMORY), Layer::Writable);
		}
		rest = next;
	}
	visible
}

/// The places that need a rule for writing after `mounts`, and whether one of
/// these rules also covers files that the command may only read: rules add up,
/// so none can take a read-only mount out of a writable place.
///
/// A place below another gets no rule of its own, so that the policy fits in
/// one argument.
fn write_rules(mounts: &[OsString]) -> (Vec<&Path>, bool) {
	let mut rules = Vec::<&Path>::new();
	let mut gap = false;
	// In this order everything below a place follows it directly.
	for (place, layer) in visible(mounts) {
		let covered = rules.last().is_some_and(|rule| place.starts_with(rule));
		match layer {
			Layer::Writable if !covered => rules.push(place),
			Layer::ReadOnly if covered => gap = true,
			_ => {},
		}
	}
	(rules, gap)
}

/// The places of [`write_rules`] that name what they seem to.
#[cfg(target_os = "linux")]
fn writable_places(mounts: &[OsString]) -> Vec<PathBuf> {
	let (places, _) = write_rules(mounts);
	places
		.into_iter()
		.filter(|place| {
			// In the private `/dev` this is a folder, whatever the host has there.
			*place == Path::new(SHARED_MEMORY)
				// Through a link it may lie elsewhere.
				|| fs::canonicalize(place).is_ok_and(|real| real == *place)
		})
		.map(Path::to_path_buf)
		.collect()
}

/// Hands the helper in `args` the policy that follows from the mounts there.
#[cfg(target_os = "linux")]
pub fn insert(guard: PipeGuard, args: &mut Vec<OsString>) -> Result<(), SandboxError> {
	let PipeGuard::Blocks { abi } = guard else {
		return Ok(());
	};
	let mounts = mounts(args);
	// `-- HELPER HIDDEN_CHILD_ARG FILTER_MODE`, and then the arguments of steps.
	let steps = own_arguments(args) + mounts.len() + 4;
	if args
		.get(steps - 2)
		.is_none_or(|arg| arg != landlock::HIDDEN_CHILD_ARG)
		|| args.len() < steps
	{
		return Err(SandboxError::InvalidSandboxChildArguments);
	}
	let policy = Policy { read_all: true, readable: Vec::new(), writable: writable_places(mounts) }
		.encode()
		.map_err(|source| SandboxError::BackendIo {
			backend: Backend::Bubblewrap,
			operation: SandboxOperation::Prepare,
			source,
		})?;
	args.splice(steps..steps, [
		OsString::from(PIPE_GUARD_ARG),
		OsString::from(abi.to_string()),
		policy,
	]);
	Ok(())
}

/// Puts this process, which becomes the command, in the domain. Every failure
/// is an error: the plan has claimed what the domain does.
#[cfg(target_os = "linux")]
pub fn apply(abi: &OsStr, policy: &OsStr) -> Result<(), SandboxError> {
	use ::landlock::{
		ABI, AccessFs, AddRuleError, AddRulesError, BitFlags, CompatLevel, Compatible as _,
		PathBeneath, Ruleset, RulesetAttr as _, RulesetCreatedAttr as _, RulesetError, RulesetStatus,
		path_beneath_rules,
	};

	let failed = |source| SandboxError::BackendIo {
		backend: Backend::Bubblewrap,
		operation: SandboxOperation::Launch,
		source,
	};
	let policy = Policy::decode(policy).map_err(failed)?;
	let abi = abi
		.to_str()
		.and_then(|abi| abi.parse::<u32>().ok())
		.filter(|abi| *abi >= MIN_ABI)
		.ok_or(SandboxError::InvalidSandboxChildArguments)?;
	let (write, in_place) = if abi >= TRUNCATE_ABI {
		(AccessFs::from_write(ABI::V3), AccessFs::WriteFile | AccessFs::Truncate)
	} else {
		(AccessFs::from_write(ABI::V2), BitFlags::from(AccessFs::WriteFile))
	};
	let inherited = inherited_for_writing().map_err(failed)?;

	// A place that is gone, or behind a mask, gets no rule and so no writes.
	let mut ruleset = Ruleset::default()
		.set_compatibility(CompatLevel::HardRequirement)
		.handle_access(write)?
		.create()?
		.add_rules(path_beneath_rules(&policy.writable, write))?
		.add_rules(path_beneath_rules(WRITTEN_IN_PLACE, in_place))?;
	for descriptor in inherited {
		// SAFETY: this process has one thread, and nothing closes descriptors
		// between the listing and this use.
		let file = unsafe { BorrowedFd::borrow_raw(descriptor) };
		match (&mut ruleset).add_rule(PathBeneath::new(file, in_place)) {
			Ok(_) => {},
			// A pipe, a socket or the like, which has no path and is never judged.
			Err(RulesetError::AddRules(AddRulesError::Fs(AddRuleError::AddRuleCall {
				source,
				..
			})))
				if source.raw_os_error() == Some(libc::EBADFD) => {},
			Err(error) => return Err(error.into()),
		}
	}
	if ruleset.restrict_self()?.ruleset != RulesetStatus::FullyEnforced {
		return Err(SandboxError::LandlockNotEnforced);
	}
	Ok(())
}

/// The descriptors that this process got open for writing, directories aside.
///
/// The shell opens redirections and terminals outside the sandbox, on mounts
/// that no rule for a path in here covers. Landlock does not judge an open
/// descriptor, but it does judge `/dev/stdout`, which opens the file again. A
/// rule for exactly that file gives nothing that the command does not hold.
#[cfg(target_os = "linux")]
fn inherited_for_writing() -> io::Result<Vec<RawFd>> {
	let listed = fs::read_dir("/proc/self/fd")?
		.map(|entry| {
			Ok(entry?
				.file_name()
				.to_str()
				.and_then(|name| name.parse().ok()))
		})
		.collect::<io::Result<Vec<Option<RawFd>>>>()?;
	Ok(listed
		.into_iter()
		.flatten()
		.filter(|descriptor| {
			// SAFETY: `F_GETFL` takes no pointer; a closed descriptor, such as the
			// one of the listing itself, is an error value.
			let flags = unsafe { libc::fcntl(*descriptor, libc::F_GETFL) };
			// A directory cannot be open for writing.
			flags >= 0
				&& flags & libc::O_PATH == 0
				&& matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR)
		})
		.collect())
}
