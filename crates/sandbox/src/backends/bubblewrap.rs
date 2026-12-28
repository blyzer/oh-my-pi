#[cfg(target_os = "linux")]
use std::process::Command;
use std::{
	collections::{BTreeMap, BTreeSet},
	env,
	ffi::OsString,
	fs,
	path::{Path, PathBuf},
	slice,
};

#[cfg(target_os = "linux")]
use omp_core::CowBytes;

use crate::{
	Backend, BackendStatus, Capability, CapabilitySet, Caveat, DegradationPolicy,
	FilesystemVirtualizationKind, NetworkMode, Plan, ProbeFailure, RUNTIME_READ_ROOTS, SandboxError,
	SandboxOperation, SandboxSpec, WriteMode,
	backends::landlock::{self, FilterMode},
	paths::{insert_path, path_under_any, temp_roots},
	runner::COMMAND_WRAPPER_PLACEHOLDER,
};

pub const FILE_MASK_PLACEHOLDER: &str = "@omp-bwrap-file-mask@";
pub const DIRECTORY_MASK_PLACEHOLDER: &str = "@omp-bwrap-directory-mask@";

const LAUNCHERS: [&str; 2] = ["/usr/bin/bwrap", "/bin/bwrap"];

/// Entries a snapshot of one masked directory may re-bind. A larger directory
/// fails closed to the old "cannot mask a future path" answer instead of
/// growing the argument vector without bound.
const MAX_SNAPSHOT_ENTRIES: usize = 2048;

/// Where the sandbox sees the helper image: in its private `/dev`, which no
/// ordinary mask covers.
const HELPER_PATH: &str = "/dev/omp-sandbox-helper";

/// Mounts the sandbox gets of its own, over whatever the host has there.
const PRIVATE_VIEWS: [&str; 2] = ["/proc", "/dev"];

/// Guarantees that hold only while `/proc` and `/dev` are the sandbox's own.
const HOST_VIEW_CAPABILITIES: CapabilitySet =
	CapabilitySet::one(Capability::ProcIsolate).union(CapabilitySet::one(Capability::TtyDetach));

pub fn compile(
	spec: &SandboxSpec,
	program: &Path,
	requested: CapabilitySet,
	enforced: CapabilitySet,
) -> Result<Plan, SandboxError> {
	let helper = landlock::current_image(Backend::Bubblewrap)?;
	compile_with_helper(spec, program, helper, requested, enforced)
}

fn compile_with_helper(
	spec: &SandboxSpec,
	program: &Path,
	helper: PathBuf,
	requested: CapabilitySet,
	mut enforced: CapabilitySet,
) -> Result<Plan, SandboxError> {
	if !spec.unix_sockets.is_empty() {
		return Err(SandboxError::EnforcementUnavailable {
			backend:   Backend::Bubblewrap,
			authority: "Unix-domain socket path grants",
		});
	}
	if spec.network == NetworkMode::Outbound
		&& (spec.proxy_port.is_some() != spec.proxy_socket.is_some())
	{
		return Err(SandboxError::EnforcementUnavailable {
			backend:   Backend::Bubblewrap,
			authority: "complete scoped proxy endpoint",
		});
	}
	let scoped_proxy = spec.proxy_socket.is_some();
	let mut unavailable = requested.difference(Backend::Bubblewrap.capabilities());
	let mut temporary_writable = spec.allow_temp.then(temp_roots).unwrap_or_default();
	if spec.allow_temp {
		insert_path(&mut temporary_writable, PathBuf::from("/tmp"));
	}
	// The helper installs a seccomp filter in every network mode: the trace and
	// memory denials do not depend on the network policy.
	let helper = landlock::existing_helper(Backend::Bubblewrap, helper)?;
	let helper_on_host = helper.clone();
	// A scoped read view starts on an empty root and binds only these paths.
	let scoped_readable = (!spec.readable.is_empty()).then(|| {
		let mut readable = runtime_closure(program);
		readable.extend(
			RUNTIME_READ_ROOTS
				.iter()
				.map(PathBuf::from)
				.filter(|path| path.exists()),
		);
		// Detached shell jobs run the omp image as their program, by this path.
		readable.extend(runtime_closure(&helper));
		readable.extend(spec.readable.iter().cloned());
		readable.sort();
		readable.dedup();
		readable
	});
	// Bubblewrap can mask only a path that exists, so a read-deny path that does
	// not exist yet is hidden by replacing its existing parent directory with a
	// snapshot of the entries present now. Only a path no snapshot can cover
	// keeps the read-deny guarantee unavailable.
	let writable_roots = effective_writable_roots(spec, &temporary_writable);
	let absent_denies = plan_absent_read_denies(spec, scoped_readable.as_deref(), &writable_roots);
	let has_future_deny = absent_denies.unsupported;
	if has_future_deny {
		unavailable = unavailable.union(CapabilitySet::one(Capability::FsReadDeny));
		enforced = enforced.difference(CapabilitySet::one(Capability::FsReadDeny));
	}
	if spec.degradation == DegradationPolicy::Reject {
		let fatal = unavailable.difference(spec.tolerated);
		if !fatal.is_empty() {
			return Err(SandboxError::BackendCapabilities {
				backend: Backend::Bubblewrap,
				missing: fatal,
			});
		}
	}

	if !spec.unix_sockets.is_empty() {
		enforced = enforced.difference(CapabilitySet::one(Capability::IpcRestrict));
	}
	if spec.network == NetworkMode::Enabled {
		enforced = enforced.difference(CapabilitySet::one(Capability::IpcRestrict));
	}
	if spec.degradation == DegradationPolicy::AllowCaveats && spec.write == WriteMode::Ephemeral {
		enforced = enforced.union(CapabilitySet::one(Capability::FsWriteDeny));
	}

	reject_protected_symlinks(spec, &temporary_writable)?;

	let launcher = launcher();
	let mut argv = vec![launcher];
	if spec.supervised {
		argv.push(OsString::from("--die-with-parent"));
	}
	argv.extend([OsString::from("--new-session"), OsString::from("--unshare-all")]);
	// Bubblewrap passes inherited descriptors through to the final exec; it has
	// no `--preserve-fds` flag. Leaving them open preserves shell-injected high
	// descriptors such as process-substitution fd 63, so whoever spawns the
	// launcher seals the undeclared ones (`omp_core::fd_seal`).
	if spec.network == NetworkMode::Enabled || spec.network == NetworkMode::Outbound && !scoped_proxy
	{
		argv.push(OsString::from("--share-net"));
	}

	if let Some(readable) = &scoped_readable {
		argv.extend([OsString::from("--tmpfs"), OsString::from("/")]);
		for path in readable {
			if !path_under_any(path, &spec.writable) {
				push_bind(&mut argv, "--ro-bind", path);
			}
		}
	} else {
		push_bind(&mut argv, "--ro-bind", Path::new("/"));
	}

	argv.extend([OsString::from("--proc"), OsString::from("/proc")]);
	argv.extend([OsString::from("--dev"), OsString::from("/dev")]);
	if spec.tty_detach {
		// `--dev` binds the terminal behind a terminal stdout at /dev/console.
		// Bubblewrap creates the mount point when it made no such node.
		argv.extend(["--dev-bind", "/dev/null", "/dev/console"].map(OsString::from));
	}
	let pinned_links = spec
		.denied_links
		.iter()
		.filter(|link| {
			path_under_any(link, &writable_roots)
				&& !PRIVATE_VIEWS.iter().any(|view| link.starts_with(view))
		})
		.cloned()
		.collect::<Vec<_>>();
	let Pins { visible, hidden, bars } = plan_pins(spec, &writable_roots)?;
	if !hidden.is_empty() {
		push_hidden_pins(&mut argv, &hidden);
	}
	let private_views_end = argv.len();
	if spec.allow_temp {
		for root in &temporary_writable {
			push_bind(&mut argv, "--bind", root);
		}
	}
	if matches!(spec.write, WriteMode::Scoped | WriteMode::Overlay) {
		for path in &spec.writable {
			push_bind(&mut argv, "--bind", path);
		}
	}
	push_pins(&mut argv, &visible, None);
	for socket in &spec.unix_sockets {
		push_bind(&mut argv, "--bind", socket);
	}
	for (directory, hidden) in &absent_denies.masks {
		push_directory_snapshot(&mut argv, spec, directory, hidden, &writable_roots)?;
		push_pins(&mut argv, &visible, Some(directory));
	}
	if let Some(socket) = &spec.proxy_socket {
		let parent = socket.parent().ok_or(SandboxError::InvalidMountPath {
			backend: Backend::Bubblewrap,
			path:    socket.clone(),
		})?;
		push_bind(&mut argv, "--ro-bind", parent);
	}
	for path in spec.write_deny.iter().filter(|path| {
		path_under_any(path, &spec.writable) || path_under_any(path, &temporary_writable)
	}) {
		// An applied ancestor carve-out already denies every descendant,
		// including future paths. A redundant nested mount would require bwrap
		// to create its destination inside that read-only ancestor and fail
		// before the sandboxed command can start.
		if spec.write_deny.iter().any(|ancestor| {
			ancestor != path
				&& path.starts_with(ancestor)
				&& (path_under_any(ancestor, &spec.writable)
					|| path_under_any(ancestor, &temporary_writable))
		}) {
			continue;
		}
		if path.exists() {
			push_bind(&mut argv, "--ro-bind", path);
		} else {
			// Bubblewrap constructs its root on a private tmpfs and creates
			// missing bind destinations there. Binding an owned empty directory
			// read-only therefore blocks creation without touching the host.
			argv.extend([
				OsString::from("--ro-bind"),
				OsString::from(DIRECTORY_MASK_PLACEHOLDER),
				path.as_os_str().to_owned(),
			]);
		}
	}
	// Bind overrides after read-only masks so a one-shot nested exception
	// supersedes only its own parent carve-out.
	// It approves writes and no more, so what must not be read keeps its place.
	for path in &spec.write_override {
		push_bind(&mut argv, "--bind", path);
		let below = read_pins(slice::from_ref(path), spec);
		push_pins(&mut argv, &below.intersection(&visible).cloned().collect(), Some(path));
	}
	for path in spec.read_deny.iter().filter(|path| path.exists()) {
		let placeholder = if fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
			DIRECTORY_MASK_PLACEHOLDER
		} else {
			FILE_MASK_PLACEHOLDER
		};
		argv.extend([
			OsString::from("--ro-bind"),
			OsString::from(placeholder),
			path.as_os_str().to_owned(),
		]);
	}
	// Bind one-shot read approvals after every deny mask while preserving the
	// unrestricted base bind when reads are otherwise host-visible.
	for path in &spec.read_override {
		push_bind(&mut argv, "--ro-bind", path);
	}
	// Seal each snapshot after the masks above have created their mount points
	// in it. Entries re-bound into it keep their own permissions.
	for directory in absent_denies.masks.keys() {
		argv.extend([OsString::from("--remount-ro"), directory.as_os_str().to_owned()]);
	}
	let exposes_host = exposes_host_proc_or_dev(&argv[private_views_end..]);
	if exposes_host {
		enforced = enforced.difference(HOST_VIEW_CAPABILITIES);
	}
	let helper_path = if covers_private_dev(&argv[private_views_end..]) {
		// Nothing can be mounted at the fixed path, so the helper starts from its
		// own, which a read denial may hide.
		if path_under_any(&helper, &spec.read_deny) && !path_under_any(&helper, &spec.read_override) {
			return Err(SandboxError::EnforcementUnavailable {
				backend:   Backend::Bubblewrap,
				authority: "read denial of the omp executable without a private /dev",
			});
		}
		helper
	} else {
		// After every mask, so none hides the helper. Only the image itself comes
		// into view, not the directory that holds it.
		argv.extend([
			OsString::from("--ro-bind"),
			helper.into_os_string(),
			OsString::from(HELPER_PATH),
		]);
		PathBuf::from(HELPER_PATH)
	};
	// A scoped read view starts on a private tmpfs. Bind destinations require
	// writable scaffolding during setup, but that scaffold is not a granted
	// write scope. Seal only the root mount after setup: explicitly writable
	// child bind mounts retain their own permissions.
	if !spec.readable.is_empty() && matches!(spec.write, WriteMode::Deny | WriteMode::Scoped) {
		argv.extend([OsString::from("--remount-ro"), OsString::from("/")]);
	}

	argv.extend([
		OsString::from("--"),
		helper_path.into_os_string(),
		OsString::from(landlock::HIDDEN_CHILD_ARG),
		FilterMode::for_namespaced_spec(spec).argument(),
	]);
	// An enabled network shares the host namespace: a relay there would listen
	// on the host's own loopback.
	if spec.network != NetworkMode::Enabled
		&& let (Some(socket), Some(port)) = (&spec.proxy_socket, spec.proxy_port)
	{
		argv.extend([
			OsString::from("--proxy-relay"),
			socket.as_os_str().to_owned(),
			OsString::from(port.to_string()),
		]);
	}
	argv.push(OsString::from("--"));
	argv.push(program.as_os_str().to_owned());
	argv.extend(spec.args.iter().cloned());

	if !pinned_links.is_empty() {
		argv = pin_links_first(argv, spec, helper_on_host, &pinned_links);
	}

	let mut plan = Plan::new(Backend::Bubblewrap, requested, enforced, argv, true);
	if !hidden.is_empty() {
		plan.add_caveat(Caveat::general(hidden_pin_caveat(&hidden)));
	}
	if !visible.is_empty() {
		plan.add_caveat(Caveat::general(visible_pin_caveat(&visible)));
	}
	plan.set_namespace_bars(bars);
	plan.add_caveat(Caveat::general(
		"Bubblewrap seccomp denies ptrace, process_vm access, pidfd_getfd, io_uring, and pidfd \
		 signals in every network mode, also between processes inside the sandbox",
	));
	plan.add_caveat(Caveat::general(
		"Bubblewrap read-only mounts do not stop writes to a host named pipe in the readable view",
	));
	if spec.network != NetworkMode::Enabled {
		plan.add_caveat(Caveat::general(
			"Bubblewrap seccomp denies kill-family signals unless the network is enabled, also \
			 between processes inside the sandbox",
		));
	}
	if spec.network == NetworkMode::Disabled && spec.unix_sockets.is_empty() {
		plan.add_caveat(Caveat::general(
			"Bubblewrap seccomp denies host-reaching socket operations, datagram Unix sockets \
			 included, while allowing private stream and seqpacket Unix socketpairs",
		));
	}
	if exposes_host {
		for capability in requested.intersection(HOST_VIEW_CAPABILITIES).iter() {
			plan.add_caveat(Caveat::capability(
				capability,
				"Bubblewrap binds a host path over its private /proc or /dev, so host processes or \
				 terminals may be reachable by path",
			));
		}
	}
	if !absent_denies.masks.is_empty() {
		plan.add_caveat(Caveat::general(
			"Bubblewrap hides a read-deny path that does not exist yet by replacing its parent \
			 directory with a read-only snapshot of the entries present when the policy is compiled; \
			 entries created there later are not visible and none can be created",
		));
	}
	if spec.network == NetworkMode::Outbound && scoped_proxy {
		plan.add_caveat(Caveat::general(
			"Bubblewrap keeps scoped egress in a private network namespace; only the loopback relay \
			 can reach the policy-enforcing Unix-domain broker",
		));
	}
	if spec.network == NetworkMode::Enabled && spec.unix_sockets.is_empty() {
		plan.add_caveat(Caveat::capability(
			Capability::IpcRestrict,
			"Bubblewrap shares the host network namespace, so abstract Unix sockets are not \
			 restricted",
		));
	}
	if !spec.unix_sockets.is_empty() {
		plan.add_caveat(Caveat::capability(
			Capability::IpcRestrict,
			"Bubblewrap relaxes Unix-domain socket filtering for explicit socket grants, so host \
			 local IPC is not fully restricted",
		));
	}
	if spec.degradation == DegradationPolicy::AllowCaveats {
		add_degradation_caveats(&mut plan, spec, unavailable, has_future_deny);
	}
	if spec.write == WriteMode::Overlay {
		plan.set_filesystem(FilesystemVirtualizationKind::ScopedDeny);
	}
	Ok(plan)
}

fn launcher() -> OsString {
	env::var_os("OMP_SANDBOX_BWRAP")
		.or_else(|| {
			LAUNCHERS
				.into_iter()
				.map(Path::new)
				.find(|path| path.is_file())
				.map(Path::as_os_str)
				.map(OsString::from)
		})
		.unwrap_or_else(|| OsString::from(LAUNCHERS[0]))
}

pub fn runtime_closure(program: &Path) -> Vec<PathBuf> {
	let mut paths = if program == Path::new(COMMAND_WRAPPER_PLACEHOLDER) {
		Vec::new()
	} else {
		vec![program.to_path_buf()]
	};
	for candidate in [
		"/etc/ld.so.cache",
		"/etc/ld.so.conf",
		"/etc/ld.so.conf.d",
		"/etc/ld.so.preload",
		"/lib",
		"/lib32",
		"/lib64",
		"/libx32",
		"/usr/lib",
		"/usr/lib32",
		"/usr/lib64",
		"/usr/libx32",
	] {
		let candidate = PathBuf::from(candidate);
		if candidate.exists() {
			paths.push(candidate);
		}
	}
	paths.sort();
	paths.dedup();
	paths
}

fn add_degradation_caveats(
	plan: &mut Plan,
	spec: &SandboxSpec,
	unavailable: CapabilitySet,
	has_future_deny: bool,
) {
	for capability in unavailable.iter() {
		let message = match capability {
			Capability::NetOutbound => {
				"Bubblewrap permits outbound networking, but inbound listeners are not blocked"
			},
			Capability::FsWriteEphemeral if spec.write == WriteMode::Ephemeral => {
				"Bubblewrap narrows ephemeral writes to write denial"
			},
			Capability::FsWriteEphemeral => {
				"Bubblewrap persists configured scopes and denies writes elsewhere"
			},
			Capability::ProcNoExec => "Bubblewrap cannot prevent subsequent program execution",
			Capability::ResCpu => "Bubblewrap does not enforce CPU limits",
			Capability::ResMemory => "Bubblewrap does not enforce memory limits",
			Capability::ResPids => "Bubblewrap does not enforce process-count limits",
			Capability::FsReadDeny if has_future_deny => {
				"Bubblewrap masks existing read-deny paths but cannot mask a future path"
			},
			_ => "Bubblewrap cannot enforce this requested capability",
		};
		plan.add_caveat(Caveat::capability(capability, message));
	}
}

pub fn probe() -> BackendStatus {
	#[cfg(not(target_os = "linux"))]
	{
		BackendStatus::unavailable(Backend::Bubblewrap, ProbeFailure::WrongHost {
			backend: Backend::Bubblewrap,
			os:      std::env::consts::OS,
		})
	}
	#[cfg(target_os = "linux")]
	{
		let launcher = launcher();
		let output = match Command::new(&launcher)
			.args([
				"--die-with-parent",
				"--new-session",
				"--unshare-all",
				"--ro-bind",
				"/",
				"/",
				"--",
				"/bin/true",
			])
			.output()
		{
			Ok(output) => output,
			Err(source) => {
				return BackendStatus::unavailable(Backend::Bubblewrap, ProbeFailure::Start {
					backend: Backend::Bubblewrap,
					operation: SandboxOperation::Probe,
					source,
				});
			},
		};
		if output.status.success() {
			BackendStatus::available(Backend::Bubblewrap)
		} else {
			let mut diagnostic = output.stderr;
			diagnostic.truncate(4096);
			BackendStatus::unavailable(Backend::Bubblewrap, ProbeFailure::Rejected {
				backend:    Backend::Bubblewrap,
				operation:  SandboxOperation::Probe,
				status:     output.status.code(),
				diagnostic: CowBytes::from(diagnostic),
			})
		}
	}
}

/// Checks once per process that the scoped egress relay can raise loopback
/// inside a new network namespace. Scoped egress depends on that step, so a
/// host that refuses it has its scoped commands refused up front, never run
/// without the relay and never with the network on.
pub(crate) fn loopback_relay_check() -> Result<(), SandboxError> {
	#[cfg(not(target_os = "linux"))]
	{
		Ok(())
	}
	#[cfg(target_os = "linux")]
	{
		static CHECK: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
		match CHECK.get_or_init(|| {
			run_loopback_probe().map_err(|failure| crate::ErrorChain(&failure).to_string())
		}) {
			Ok(()) => Ok(()),
			Err(cause) => Err(SandboxError::ScopedRelayUnavailable {
				backend: Backend::Bubblewrap,
				source:  std::io::Error::other(cause.clone()),
			}),
		}
	}
}

/// Launches the namespace the scoped relay runs in and asks the helper to raise
/// loopback there, the step the relay child takes.
#[cfg(target_os = "linux")]
fn run_loopback_probe() -> Result<(), LoopbackProbeFailure> {
	let helper = env::current_exe().map_err(LoopbackProbeFailure::Helper)?;
	let output = Command::new(launcher())
		.args([
			"--die-with-parent",
			"--new-session",
			"--unshare-all",
			"--ro-bind",
			"/",
			"/",
			"--dev",
			"/dev",
			"--",
		])
		.arg(helper)
		.arg(super::landlock::HIDDEN_CHILD_ARG)
		.arg(super::landlock::LOOPBACK_PROBE_ARG)
		.output()
		.map_err(LoopbackProbeFailure::Launch)?;
	loopback_probe_outcome(output.status.success(), output.status.code(), &output.stderr)
		.map_err(|cause| LoopbackProbeFailure::Refused(std::io::Error::other(cause)))
}

/// Why the loopback probe could not show that the relay can raise loopback.
/// Each cause stays typed until the cache boundary renders the whole chain
/// once.
#[cfg(target_os = "linux")]
#[derive(Debug, thiserror::Error)]
enum LoopbackProbeFailure {
	/// The sandbox helper binary could not be located.
	#[error("the sandbox helper cannot be located")]
	Helper(#[source] std::io::Error),
	/// The bubblewrap launcher could not start the probe.
	#[error("bubblewrap could not start the loopback probe")]
	Launch(#[source] std::io::Error),
	/// The probe ran and reported that loopback could not be raised.
	#[error("the loopback probe was refused")]
	Refused(#[source] std::io::Error),
}

/// Reads the loopback probe's outcome; its stderr names the step that failed.
#[cfg(any(target_os = "linux", test))]
fn loopback_probe_outcome(success: bool, status: Option<i32>, stderr: &[u8]) -> Result<(), String> {
	if success {
		return Ok(());
	}
	let cause = String::from_utf8_lossy(stderr)
		.trim()
		.chars()
		.take(512)
		.collect::<String>();
	if cause.is_empty() {
		return Err(match status {
			Some(code) => format!("the loopback probe exited with status {code}"),
			None => "the loopback probe was terminated by a signal".to_owned(),
		});
	}
	Err(cause)
}

/// Existing directories to snapshot so that read-deny paths which do not exist
/// yet cannot appear in the sandbox, and whether some path cannot be covered.
struct AbsentReadDenies {
	/// Canonical existing directory, and the names under it that stay hidden.
	masks:       BTreeMap<PathBuf, BTreeSet<OsString>>,
	/// A path no snapshot can hide: the old unavailable answer applies.
	unsupported: bool,
}

/// Every root the sandbox may write under, as granted and as the kernel
/// resolves it. A snapshot directory is canonical, so a root reached through a
/// symlink has to match it by its resolved path.
fn effective_writable_roots(spec: &SandboxSpec, temporary_writable: &[PathBuf]) -> Vec<PathBuf> {
	let mut roots = temporary_writable.to_vec();
	if matches!(spec.write, WriteMode::Scoped | WriteMode::Overlay) {
		roots.extend(spec.writable.iter().cloned());
	}
	let resolved: Vec<PathBuf> = roots
		.iter()
		.filter_map(|root| fs::canonicalize(root).ok())
		.collect();
	for root in resolved {
		if !roots.contains(&root) {
			roots.push(root);
		}
	}
	roots
}

/// The directories between a writable root and what a rule protects below it.
///
/// The kernel refuses to rename or exchange a mount point, so nothing that is
/// mounted over a protected path can be moved. A directory above it can, and
/// what it holds is then out of the rule for the next command. So these
/// directories are made mount points too, see [`push_hidden_pins`] and
/// [`push_pins`].
fn pinned_directories<'a>(
	writable_roots: &[PathBuf],
	protected: impl IntoIterator<Item = &'a PathBuf>,
) -> BTreeSet<PathBuf> {
	protected
		.into_iter()
		.flat_map(|path| path.ancestors().skip(1))
		.filter(|directory| {
			!writable_roots.iter().any(|root| root == directory)
				&& path_under_any(directory, writable_roots)
				&& !PRIVATE_VIEWS.iter().any(|view| directory.starts_with(view))
				// The spec holds the resolved path of each rule as well, so a link
				// on the way needs no mount.
				&& fs::canonicalize(directory).is_ok_and(|real| real == *directory)
		})
		.map(Path::to_path_buf)
		.collect()
}

/// What keeps the directories above protected paths in place.
struct Pins {
	/// Mounts of their own in the view of the command, see [`push_pins`].
	visible: BTreeSet<PathBuf>,
	/// See [`push_hidden_pins`].
	hidden:  BTreeSet<PathBuf>,
	/// The denied paths that need `hidden`, and so no user namespaces.
	bars:    Vec<PathBuf>,
}

/// The directories above what must not be read, with the links that lead there.
fn read_pins(writable_roots: &[PathBuf], spec: &SandboxSpec) -> BTreeSet<PathBuf> {
	pinned_directories(writable_roots, spec.read_deny.iter().chain(&spec.denied_links))
}

/// Chooses the kind of each pin. Both hold equally well.
///
/// Hidden ones let files move freely, and cost the command its user namespaces.
/// That is worth it only beside a path the user denied. A directory above a
/// writable root holds a mount already, and omp's own rules must not take
/// namespaces from every session.
fn plan_pins(spec: &SandboxSpec, writable_roots: &[PathBuf]) -> Result<Pins, SandboxError> {
	let protected = || {
		spec
			.read_deny
			.iter()
			.chain(&spec.denied_links)
			.chain(&spec.write_deny)
	};
	let mut visible = pinned_directories(writable_roots, protected());
	for path in &spec.write_override {
		visible.extend(read_pins(slice::from_ref(path), spec));
	}
	let none = Pins { visible: BTreeSet::new(), hidden: BTreeSet::new(), bars: Vec::new() };
	if visible.is_empty() {
		return Ok(none);
	}
	let above_a_root = |directory: &Path| {
		writable_roots
			.iter()
			.any(|root| root.starts_with(directory))
	};
	let wanted = |path: &PathBuf| {
		if spec.default_denies.binary_search(path).is_ok() {
			return BTreeSet::new();
		}
		let mut pins = pinned_directories(writable_roots, [path]);
		if !spec.write_deny.contains(path) {
			pins.extend(pinned_directories(&spec.write_override, [path]));
		}
		pins.retain(|directory| !above_a_root(directory));
		pins
	};
	let mut hidden = BTreeSet::new();
	let mut bars = Vec::new();
	for path in protected() {
		let pins = wanted(path);
		if !pins.is_empty() {
			hidden.extend(pins);
			insert_path(&mut bars, path.clone());
		}
	}
	match pin_support() {
		PinSupport::Hidden => {
			visible.retain(|directory| !hidden.contains(directory));
			Ok(Pins { visible, hidden, bars })
		},
		// As strong, and the note says what they cost.
		PinSupport::Visible => Ok(Pins { visible, ..none }),
		// Without either, the next command could find a denied file elsewhere.
		PinSupport::None => Err(SandboxError::EnforcementUnavailable {
			backend:   Backend::Bubblewrap,
			authority: "place of the directories above a denied or protected path",
		}),
	}
}

/// Puts the step that pins `links` before the launch in `argv`: a Bubblewrap
/// that changes nothing and lets the helper mount, see
/// [`landlock::PIN_LINKS_ARG`].
fn pin_links_first(
	argv: Vec<OsString>,
	spec: &SandboxSpec,
	helper: PathBuf,
	links: &[PathBuf],
) -> Vec<OsString> {
	let mut first = vec![launcher()];
	if spec.supervised {
		first.push(OsString::from("--die-with-parent"));
	}
	first.extend(
		["--unshare-user", "--cap-add", "CAP_SYS_ADMIN", "--dev-bind", "/", "/", "--"]
			.map(OsString::from),
	);
	first.push(helper.into_os_string());
	first.extend([landlock::HIDDEN_CHILD_ARG, landlock::PIN_LINKS_ARG].map(OsString::from));
	first.extend(links.iter().map(|link| link.clone().into_os_string()));
	first.push(OsString::from("--"));
	first.extend(argv);
	first
}

/// Where the hidden mounts of [`push_hidden_pins`] are attached, in the private
/// `/dev`.
const HIDDEN_PINS: &str = "/dev/.omp-pins";

/// Makes `pins` mount points without a mount in the view of the command.
///
/// The kernel refuses to move a directory that is a mount point of any mount in
/// the namespace, whichever path leads there. So the directory above each pin
/// is bound to a place of its own, the pin is bound onto itself there, and an
/// empty file system covers that place. The workspace stays one mount, and
/// files move freely in and out of the pinned directories.
///
/// Only the owner of the namespace could take these mounts away, and a command
/// owns one that it makes: it could leave the hidden mounts behind and move the
/// directory there. So it must not make any, see [`pin_support`].
fn push_hidden_pins(argv: &mut Vec<OsString>, pins: &BTreeSet<PathBuf>) {
	let mut parents = BTreeMap::<&Path, Vec<&Path>>::new();
	for pin in pins {
		if let Some(parent) = pin.parent() {
			parents.entry(parent).or_default().push(pin);
		}
	}
	argv.extend(["--unshare-user", "--disable-userns", "--dir", HIDDEN_PINS].map(OsString::from));
	for (index, (parent, pins)) in parents.into_iter().enumerate() {
		let place = Path::new(HIDDEN_PINS).join(index.to_string());
		argv.extend([
			OsString::from("--ro-bind-try"),
			parent.as_os_str().to_owned(),
			place.clone().into_os_string(),
		]);
		for pin in pins {
			argv.extend([
				OsString::from("--ro-bind-try"),
				pin.as_os_str().to_owned(),
				place
					.join(pin.file_name().unwrap_or_default())
					.into_os_string(),
			]);
		}
	}
	argv.extend(["--tmpfs", HIDDEN_PINS, "--remount-ro", HIDDEN_PINS].map(OsString::from));
}

/// What the installed Bubblewrap can hold a directory in place with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "only Linux has Bubblewrap"))]
enum PinSupport {
	/// Mounts out of view, and no user namespaces that could shake them off.
	/// `--disable-userns` came with version 0.8.
	Hidden,
	/// Mounts in the view of the command.
	Visible,
	/// Bubblewrap runs, but neither works.
	None,
}

/// Tries the kinds of pins with the launcher, once per process.
fn pin_support() -> PinSupport {
	#[cfg(not(target_os = "linux"))]
	{
		PinSupport::Visible
	}
	#[cfg(target_os = "linux")]
	{
		static SUPPORT: std::sync::OnceLock<PinSupport> = std::sync::OnceLock::new();
		*SUPPORT.get_or_init(|| {
			let starts = |options: &[&str]| {
				Command::new(launcher())
					.args(["--unshare-all", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev"])
					.args(options)
					.args(["--", "/bin/true"])
					.output()
					.is_ok_and(|output| output.status.success())
			};
			let hidden = [
				"--unshare-user",
				"--disable-userns",
				"--dir",
				HIDDEN_PINS,
				"--tmpfs",
				HIDDEN_PINS,
				"--remount-ro",
				HIDDEN_PINS,
			];
			if starts(&hidden) {
				PinSupport::Hidden
			} else if starts(&["--bind-try", "/tmp", "/tmp"]) || !starts(&[]) {
				// A Bubblewrap that starts nothing at all reports that itself.
				PinSupport::Visible
			} else {
				PinSupport::None
			}
		})
	}
}

/// Names the first few of `pins`.
fn pin_names(pins: &BTreeSet<PathBuf>) -> String {
	const NAMED: usize = 3;

	let mut names = pins
		.iter()
		.take(NAMED)
		.map(|path| path.display().to_string())
		.collect::<Vec<_>>()
		.join(", ");
	if pins.len() > NAMED {
		names.push_str(&format!(" and {} more", pins.len() - NAMED));
	}
	names
}

fn hidden_pin_caveat(pins: &BTreeSet<PathBuf>) -> String {
	format!(
		"directories above a denied path cannot be moved ({}), and programs cannot create user \
		 namespaces because of that (a browser's own sandbox, bwrap, podman)",
		pin_names(pins)
	)
}

fn visible_pin_caveat(pins: &BTreeSet<PathBuf>) -> String {
	let newer = if pin_support() == PinSupport::Hidden {
		""
	} else {
		"; Bubblewrap 0.8 or later avoids this beside paths you denied"
	};
	format!(
		"directories above a denied or protected path are mounts of their own ({}): moving or \
		 hard-linking a file into or out of one fails with \"Invalid cross-device link\", so copy \
		 and delete instead{newer}",
		pin_names(pins)
	)
}

/// Binds `pins` onto themselves, for hosts without [`push_hidden_pins`]. The
/// price is that a rename or a hard link between one of them and its
/// surroundings fails with `EXDEV`, as between two file systems; `mv` copies
/// then.
///
/// Works from the top down, or only on those below a
/// directory that was just mounted and covers them. One that is gone when a
/// command starts is left out.
fn push_pins(argv: &mut Vec<OsString>, pins: &BTreeSet<PathBuf>, below: Option<&Path>) {
	for path in pins {
		if below.is_none_or(|directory| path != directory && path.starts_with(directory)) {
			push_bind(argv, "--bind-try", path);
		}
	}
}

fn plan_absent_read_denies(
	spec: &SandboxSpec,
	scoped_readable: Option<&[PathBuf]>,
	writable_roots: &[PathBuf],
) -> AbsentReadDenies {
	let mut masks: BTreeMap<PathBuf, BTreeSet<OsString>> = BTreeMap::new();
	let mut unsupported = false;
	// A scoped view mounts its readable roots, the writable roots and the
	// one-shot overrides, and nothing else. The private `/proc` and `/dev` cover
	// the base view, so a host path below them is out of reach already; a
	// snapshot there would bind the host's entries over the private mount.
	let mounted = |candidate: &Path| {
		let in_base_view = scoped_readable.is_none_or(|readable| path_under_any(candidate, readable))
			&& !PRIVATE_VIEWS.iter().any(|view| candidate.starts_with(view));
		in_base_view
			|| path_under_any(candidate, writable_roots)
			|| path_under_any(candidate, &spec.read_override)
			|| path_under_any(candidate, &spec.write_override)
	};
	for path in spec.read_deny.iter().filter(|path| !path.exists()) {
		// A path the view never mounts is unreadable already.
		if !mounted(path) {
			continue;
		}
		let Some(ancestor) = path.ancestors().skip(1).find(|ancestor| ancestor.is_dir()) else {
			unsupported = true;
			continue;
		};
		let Ok(directory) = fs::canonicalize(ancestor) else {
			unsupported = true;
			continue;
		};
		// A snapshot that would hold too many entries is refused here, so the
		// guarantee is reported unavailable instead of failing the launch later.
		// Counts what the snapshot would bind: an existing read-deny entry is
		// masked, not bound, so it does not count toward the cap.
		let oversized = fs::read_dir(&directory).map_or(true, |entries| {
			entries
				.filter(|entry| {
					entry
						.as_ref()
						.map_or(true, |entry| !existing_read_deny(spec, &directory, &entry.file_name()))
				})
				.take(MAX_SNAPSHOT_ENTRIES + 1)
				.count() > MAX_SNAPSHOT_ENTRIES
		});
		if oversized {
			unsupported = true;
			continue;
		}
		// The ancestor can be reached through a symlink that leaves the mounted
		// roots. A snapshot of its target would bind that directory's entries into
		// a view that never mounted them.
		if !mounted(&directory) {
			unsupported = true;
			continue;
		}
		// Replacing `/` hides everything, and replacing a writable root would make
		// its whole tree unwritable for new entries.
		if directory.parent().is_none() || writable_roots.contains(&directory) {
			unsupported = true;
			continue;
		}
		let Some(name) = path
			.strip_prefix(ancestor)
			.ok()
			.and_then(|rest| rest.components().next())
			.map(|component| component.as_os_str().to_owned())
		else {
			unsupported = true;
			continue;
		};
		masks.entry(directory).or_default().insert(name);
	}
	AbsentReadDenies { masks, unsupported }
}
/// Whether `name` in `directory` is a read-deny path that exists, which a
/// snapshot masks instead of binding.
fn existing_read_deny(spec: &SandboxSpec, directory: &Path, name: &OsString) -> bool {
	spec.read_deny.iter().any(|path| {
		path.file_name() == Some(name.as_os_str())
			&& path
				.parent()
				.and_then(|parent| fs::canonicalize(parent).ok())
				.is_some_and(|parent| parent == directory)
	})
}

/// Replaces `directory` with a tmpfs and re-binds the entries it holds now,
/// except `hidden` and every name an existing read-deny path masks later. Reads
/// stay as they were; entries outside the writable roots stay read-only.
fn push_directory_snapshot(
	argv: &mut Vec<OsString>,
	spec: &SandboxSpec,
	directory: &Path,
	hidden: &BTreeSet<OsString>,
	writable_roots: &[PathBuf],
) -> Result<(), SandboxError> {
	let backend_path = |path: &Path, source| SandboxError::BackendPath {
		backend: Backend::Bubblewrap,
		operation: SandboxOperation::Compile,
		path: path.to_path_buf(),
		source,
	};
	let existing_denied = |name: &OsString| existing_read_deny(spec, directory, name);
	let mut entries = Vec::new();
	for entry in fs::read_dir(directory).map_err(|source| backend_path(directory, source))? {
		let entry = entry.map_err(|source| backend_path(directory, source))?;
		let name = entry.file_name();
		if hidden.contains(&name) || existing_denied(&name) {
			continue;
		}
		entries.push(entry.path());
		if entries.len() > MAX_SNAPSHOT_ENTRIES {
			return Err(SandboxError::EnforcementUnavailable {
				backend:   Backend::Bubblewrap,
				authority: "read-deny mask beside a directory with too many entries",
			});
		}
	}
	entries.sort();
	argv.extend([OsString::from("--tmpfs"), directory.as_os_str().to_owned()]);
	for path in &entries {
		let metadata = fs::symlink_metadata(path).map_err(|source| backend_path(path, source))?;
		if metadata.file_type().is_symlink() {
			let target = fs::read_link(path).map_err(|source| backend_path(path, source))?;
			argv.extend([
				OsString::from("--symlink"),
				target.into_os_string(),
				path.as_os_str().to_owned(),
			]);
		} else if path_under_any(path, writable_roots) {
			push_bind(argv, "--bind", path);
		} else {
			push_bind(argv, "--ro-bind", path);
		}
	}
	// A writable root deeper in the directory was bound before the snapshot and
	// is hidden by it unless it is bound again.
	for root in writable_roots {
		if root.starts_with(directory) && root != directory && !entries.contains(root) {
			push_bind(argv, "--bind", root);
		}
	}
	Ok(())
}

/// Reports whether a bind made after the private `/proc` and `/dev` puts the
/// host's own back: a bind of either, of an ancestor, or of a path below one.
///
/// Reads the compiled mounts, not the specification, so that every route
/// counts: a writable scope, a one-shot override, and a protected path inside a
/// scope. A mask has a source other than its target and exposes nothing.
fn exposes_host_proc_or_dev(mounts: &[OsString]) -> bool {
	mounts.windows(3).any(|mount| {
		let target = Path::new(&mount[2]);
		(mount[0] == "--bind" || mount[0] == "--ro-bind")
			&& mount[1] == mount[2]
			&& PRIVATE_VIEWS
				.iter()
				.any(|view| target.starts_with(view) || Path::new(view).starts_with(target))
	})
}

/// Reports whether a mount made after the private `/dev` covers all of it: the
/// host's own, a bind of `/`, or a mask.
fn covers_private_dev(mounts: &[OsString]) -> bool {
	mounts.windows(3).any(|mount| {
		(mount[0] == "--bind" || mount[0] == "--ro-bind") && Path::new("/dev").starts_with(&mount[2])
	})
}

fn push_bind(argv: &mut Vec<OsString>, option: &str, path: &Path) {
	argv.push(OsString::from(option));
	argv.push(path.as_os_str().to_owned());
	argv.push(path.as_os_str().to_owned());
}

fn reject_protected_symlinks(
	spec: &SandboxSpec,
	temporary_writable: &[PathBuf],
) -> Result<(), SandboxError> {
	for path in spec.write_deny.iter().filter(|path| {
		path_under_any(path, &spec.writable) || path_under_any(path, temporary_writable)
	}) {
		for writable_root in spec
			.writable
			.iter()
			.chain(temporary_writable.iter())
			.filter(|root| path.starts_with(root))
		{
			reject_protected_symlink(writable_root, path)?;
		}
	}
	Ok(())
}

fn reject_protected_symlink(
	writable_root: &Path,
	protected_path: &Path,
) -> Result<(), SandboxError> {
	let relative = protected_path
		.strip_prefix(writable_root)
		.expect("write-deny path was filtered beneath writable root");
	let mut component_path = writable_root.to_path_buf();
	for component in relative.components() {
		component_path.push(component);
		match fs::symlink_metadata(&component_path) {
			Ok(metadata) if metadata.file_type().is_symlink() => {
				return Err(SandboxError::ProtectedWriteDenySymlink {
					writable_root: writable_root.to_path_buf(),
					path:          protected_path.to_path_buf(),
					symlink:       component_path,
				});
			},
			Ok(_) => {},
			Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
			Err(source) => {
				return Err(SandboxError::BackendPath {
					backend: Backend::Bubblewrap,
					operation: SandboxOperation::Compile,
					path: component_path,
					source,
				});
			},
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn outbound_proxy_uses_private_netns_and_hidden_relay() {
		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_network(NetworkMode::Outbound);
		spec
			.set_proxy_endpoint(18443, Some(Path::new("/tmp/omp-broker.sock")))
			.expect("proxy endpoint");
		let requested = spec.requested_capabilities();
		let plan = compile(&spec, Path::new("/bin/true"), requested, requested).expect("relay plan");
		let argv = plan
			.argv()
			.iter()
			.map(|value| value.to_string_lossy())
			.collect::<Vec<_>>();
		assert!(!argv.iter().any(|value| value == "--share-net"));
		assert!(argv.windows(4).any(|window| {
			window[0] == "--proxy-relay"
				&& window[1] == "/tmp/omp-broker.sock"
				&& window[2] == "18443"
				&& window[3] == "--"
		}));
	}

	#[test]
	fn a_helper_image_that_is_gone_is_a_typed_compile_error() {
		let directory = tempfile::tempdir().expect("directory");
		let gone = directory.path().join("omp (deleted)");
		let spec = SandboxSpec::new("/bin/true");
		let requested = spec.requested_capabilities();
		let error =
			compile_with_helper(&spec, Path::new("/bin/true"), gone.clone(), requested, requested)
				.expect_err("a replaced helper image");
		assert!(error.to_string().contains("restart omp"), "{error}");
		assert!(matches!(
			error,
			SandboxError::HelperMissing { backend: Backend::Bubblewrap, path } if path == gone
		));
	}

	/// A writable `/dev` leaves no private place for the helper, so it starts
	/// from its own path, and a denial of that path is refused.
	#[cfg(unix)]
	#[test]
	fn a_covered_private_dev_starts_the_helper_from_its_own_path() {
		let directory = tempfile::tempdir().expect("helper directory");
		let directory = fs::canonicalize(directory.path()).expect("canonical directory");
		let helper = directory.join("omp");
		fs::write(&helper, "image").expect("helper image");
		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_write(WriteMode::Scoped);
		spec.allow_write("/dev").expect("write scope");
		let requested = spec.requested_capabilities();
		let program = Path::new("/bin/true");
		let plan = compile_with_helper(&spec, program, helper.clone(), requested, requested)
			.expect("plan without a private /dev");
		let child = plan
			.argv()
			.iter()
			.position(|argument| argument == landlock::HIDDEN_CHILD_ARG)
			.expect("hidden sandbox child");
		assert_eq!(Path::new(&plan.argv()[child - 1]), helper);
		assert!(!plan.argv().iter().any(|argument| argument == HELPER_PATH));

		spec.deny_read(&directory).expect("read denial");
		let requested = spec.requested_capabilities();
		assert!(matches!(
			compile_with_helper(&spec, program, helper, requested, requested),
			Err(SandboxError::EnforcementUnavailable { backend: Backend::Bubblewrap, .. })
		));
	}

	#[test]
	fn host_proc_and_dev_exposure_is_read_from_the_mounts() {
		for option in ["--bind", "--ro-bind"] {
			for path in ["/", "/proc", "/proc/1", "/dev", "/dev/pts"] {
				let mut mounts = Vec::new();
				push_bind(&mut mounts, option, Path::new(path));
				assert!(exposes_host_proc_or_dev(&mounts), "{option} {path}");
			}
			for path in ["/home", "/process", "/developer", "/srv/proc"] {
				let mut mounts = Vec::new();
				push_bind(&mut mounts, option, Path::new(path));
				assert!(!exposes_host_proc_or_dev(&mounts), "{option} {path}");
			}
		}
		let mask = ["--ro-bind", DIRECTORY_MASK_PLACEHOLDER, "/proc"].map(OsString::from);
		assert!(!exposes_host_proc_or_dev(&mask));
	}

	#[test]
	fn enabled_network_never_starts_the_relay() {
		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_network(NetworkMode::Enabled);
		spec.tolerate_missing(Capability::IpcRestrict);
		spec
			.set_proxy_endpoint(18443, Some(Path::new("/tmp/omp-broker.sock")))
			.expect("proxy endpoint");
		let requested = spec.requested_capabilities();
		let plan = compile(&spec, Path::new("/bin/true"), requested, requested).expect("plan");
		assert!(plan.argv().iter().any(|value| value == "--share-net"));
		assert!(!plan.argv().iter().any(|value| value == "--proxy-relay"));
	}

	#[test]
	fn partial_proxy_endpoint_is_rejected() {
		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_network(NetworkMode::Outbound);
		spec.set_proxy_endpoint(18443, None).expect("proxy port");
		let requested = spec.requested_capabilities();
		assert!(matches!(
			compile(&spec, Path::new("/bin/true"), requested, requested),
			Err(SandboxError::EnforcementUnavailable {
				authority: "complete scoped proxy endpoint",
				..
			})
		));
	}

	#[cfg(target_os = "linux")]
	/// Every directory above a denied path and below the writable root is a
	/// mount point, bound before what is mounted in it. Nothing else is.
	#[cfg(unix)]
	#[test]
	fn directories_above_a_denied_path_are_pinned() {
		let workspace = tempfile::tempdir().expect("workspace");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		fs::create_dir_all(ws.join("a/b")).expect("directories");
		fs::create_dir_all(ws.join("c/d")).expect("directories");
		fs::create_dir_all(ws.join(".git")).expect("carve-out");
		fs::write(ws.join("a/b/key"), "").expect("file");
		let pins = |read: &[&str], write: &[&str]| {
			let mut spec = SandboxSpec::new("/bin/true");
			spec.set_write(WriteMode::Scoped);
			spec.allow_write(&ws).expect("writable workspace");
			for path in read {
				spec.deny_read(ws.join(path)).expect("read deny");
			}
			for path in write {
				spec.deny_write(ws.join(path)).expect("write deny");
			}
			let requested = spec.requested_capabilities();
			let plan = compile_with_helper(
				&spec,
				Path::new("/bin/true"),
				std::env::current_exe().expect("an image"),
				requested,
				requested,
			)
			.expect("plan");
			let argv = plan.argv().to_vec();
			let relative = |path: &OsString| {
				Path::new(path)
					.strip_prefix(&ws)
					.expect("in the workspace")
					.to_path_buf()
			};
			// With hidden pins the view holds no mount for them. Each is bound onto
			// itself below its own parent, and all of that is covered in the end.
			let mut hidden = Vec::new();
			for (at, _) in argv
				.iter()
				.enumerate()
				.filter(|(_, word)| *word == "--ro-bind-try")
			{
				let place = Path::new(&argv[at + 2]);
				assert!(place.starts_with(HIDDEN_PINS), "{place:?}");
				let holder = place.parent().expect("a parent");
				if holder == Path::new(HIDDEN_PINS) {
					continue;
				}
				let above = argv
					.windows(3)
					.find(|words| words[0] == "--ro-bind-try" && Path::new(&words[2]) == holder)
					.expect("the parent is bound");
				assert_eq!(Path::new(&argv[at + 1]).parent(), Some(Path::new(&above[1])));
				assert!(
					argv[at..]
						.windows(2)
						.any(|words| words[0] == "--tmpfs" && words[1] == HIDDEN_PINS),
					"the place is covered"
				);
				hidden.push(relative(&argv[at + 1]));
			}
			if !hidden.is_empty() {
				assert!(argv.iter().any(|word| word == "--disable-userns"));
				assert!(!argv.iter().any(|word| word == "--bind-try"));
				hidden.sort();
				return hidden;
			}
			argv
				.iter()
				.enumerate()
				.filter(|(_, word)| *word == "--bind-try")
				.map(|(at, _)| {
					assert_eq!(argv[at + 1], argv[at + 2], "a directory is bound onto itself");
					let path = PathBuf::from(&argv[at + 1]);
					let covered = argv[..at].iter().any(|word| {
						let word = Path::new(word);
						word != path && word.starts_with(&path)
					});
					assert!(!covered, "{path:?} covers what was mounted before");
					path
						.strip_prefix(&ws)
						.expect("in the workspace")
						.to_path_buf()
				})
				.collect::<Vec<_>>()
		};
		assert_eq!(pins(&["a/b/key"], &["c/d"]), ["a", "a/b", "c"].map(PathBuf::from));
		assert!(pins(&[], &[".git", ".omp"]).is_empty(), "the ordinary rules need no pin");
	}

	#[test]
	fn external_target_carve_out_symlink_rejects_kernel_plan() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let external = tempfile::tempdir().expect("external");
		symlink(external.path(), workspace.path().join(".git")).expect("carve-out symlink");

		let mut spec = SandboxSpec::new("/bin/true");
		spec.set_write(WriteMode::Scoped);
		spec
			.allow_write(workspace.path())
			.expect("writable workspace");
		spec
			.deny_write_lexical(workspace.path().join(".git"))
			.expect("protected carve-out");
		let requested = spec.requested_capabilities();
		assert!(matches!(
			compile(&spec, Path::new("/bin/true"), requested, requested),
			Err(SandboxError::ProtectedWriteDenySymlink { .. })
		));
	}
}

#[cfg(test)]
mod loopback_relay_probe_tests {
	use super::loopback_probe_outcome;

	#[test]
	fn a_successful_loopback_step_leaves_the_relay_available() {
		assert_eq!(loopback_probe_outcome(true, Some(0), b""), Ok(()));
	}

	#[test]
	fn a_refused_loopback_step_is_named_by_the_probe() {
		assert_eq!(
			loopback_probe_outcome(
				false,
				Some(1),
				b"bringing loopback up: Operation not permitted (os error 1)\n",
			),
			Err("bringing loopback up: Operation not permitted (os error 1)".to_owned())
		);
	}

	#[test]
	fn a_silent_failure_reports_its_exit_status() {
		assert_eq!(
			loopback_probe_outcome(false, Some(1), b"  \n"),
			Err("the loopback probe exited with status 1".to_owned())
		);
	}

	#[test]
	fn a_signal_is_reported_without_a_status() {
		assert_eq!(
			loopback_probe_outcome(false, None, b""),
			Err("the loopback probe was terminated by a signal".to_owned())
		);
	}
}
