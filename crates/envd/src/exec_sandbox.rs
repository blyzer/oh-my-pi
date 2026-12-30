//! Sandboxing policy compiled per execution owner.

use std::{
	borrow::Cow,
	collections::VecDeque,
	ffi::{OsStr, OsString},
	fs, io, iter,
	path::{Component, Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

#[cfg(unix)]
use omp_core::process_files::is_process_file;
use omp_core::{Str, StrMut, process_files::names_process, sf};
use omp_exec::NetworkRule;
use omp_sandbox::{
	Capability, CommandWrapper, DegradationPolicy, EnvironmentSource, NetworkMode,
	RUNTIME_READ_ROOTS, ResourceLimits, Runner, SandboxError, SandboxSpec, WriteMode,
};
use omp_shell::{
	OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy, SpawnWrapper, sys::fs::PathExt as _,
};
use parking_lot::Mutex;

#[cfg(test)]
use crate::exec_settings::SandboxNetworkMode;
use crate::{
	admission::{SandboxState, SandboxUnavailable},
	exec_network_diag::is_network_url,
	exec_settings::{
		EnvironmentInheritance, ExecSandboxMode, NetworkConfinement, ReadMode, SandboxGrant,
		SandboxSettings, UnscopedWrites, is_read_protected_path,
	},
	path_deny::{lies_within, on_disk},
	sandbox_proxy::{BrokerDenial, BrokerRefusal, EgressGrants, ScopedProxy, domain_matches},
};

#[cfg(unix)]
mod objects;

const CARVE_OUTS: [&str; 3] = [".git", ".omp", ".agents"];

/// One fact established by a sandboxed command attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SandboxDenialFact {
	/// An in-process or kernel policy rejected a read.
	ReadPath(PathBuf),
	/// An in-process or kernel policy rejected a mutation.
	WritePath(PathBuf),
	/// An in-process policy rejected the removal of this entry, which can be a
	/// link.
	RemoveEntry(PathBuf),
	/// The scoped egress broker's policy rejected this exact connection, which
	/// the user can approve for one rerun or for the rest of the session. A
	/// refusal that no approval could cure (an explicit deny rule, the name
	/// did not resolve, it is not a public address, the upstream failed) is
	/// never this fact; see [`AttemptFacts::refusal`].
	Network {
		/// Requested hostname.
		host: Str,
		/// Requested TCP port.
		port: u16,
	},
	/// The diagnostic is permission-like but cannot support a narrow grant.
	Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum ApprovedPathAccess {
	Read,
	Write,
}

/// Immutable path authority captured before a user approves a one-shot rerun.
#[derive(Clone, Debug)]
pub(crate) struct ApprovedPathScope {
	access:        ApprovedPathAccess,
	/// The existing path whose identity is held. It is approved with everything
	/// under it, unless `link` says what is approved instead.
	scope:         PathBuf,
	link:          Option<ApprovedLink>,
	/// The denied locations under the scope, which the approval opens as well.
	/// The prompt names them.
	lifted:        Vec<PathBuf>,
	display_scope: PathBuf,
	/// The missing path the approval is about, when `scope`, the nearest
	/// existing directory, also holds denied locations that this path does not
	/// lie in. Those stay denied: the prompt names none of them.
	missing:       Option<PathBuf>,
	identity:      PathIdentity,
	/// A handle on the captured scope, held while the approval is pending so
	/// its inode stays allocated: ext4 and tmpfs hand a removed directory's
	/// inode number to the next one created, so a replacement would otherwise
	/// carry the same identity. Absent only when the scope could not be
	/// opened; `verify` then has the identity alone.
	#[cfg(unix)]
	_anchor:       Option<Arc<rustix::fd::OwnedFd>>,
}

/// The approval of a refused write to a link: single entries, never what lies
/// under or around them.
#[derive(Clone, Debug)]
struct ApprovedLink {
	/// Where the link stands.
	path:           PathBuf,
	/// Where it led when the approval was asked for.
	target:         PathBuf,
	/// Whether the target was refused as well, and is approved with the link.
	target_refused: bool,
}

impl ApprovedPathScope {
	fn capture(path: &Path, access: ApprovedPathAccess) -> io::Result<Self> {
		let requested = normalize_absolute(&std::path::absolute(path)?)?;
		Self::capture_requested(&requested, access, None)
	}

	fn capture_link(link: ApprovedLink) -> io::Result<Self> {
		let target = link.target.clone();
		Self::capture_requested(&target, ApprovedPathAccess::Write, Some(link))
	}

	fn capture_requested(
		requested: &Path,
		access: ApprovedPathAccess,
		link: Option<ApprovedLink>,
	) -> io::Result<Self> {
		let scope = nearest_existing_scope(requested)?;
		#[cfg(test)]
		pause::at("anchor scope");
		#[cfg(unix)]
		{
			// The identity is read from the held handle, so it describes exactly
			// the object the anchor keeps alive.
			let anchor = PathIdentity::anchor(&scope);
			let identity = match &anchor {
				Some(anchor) => PathIdentity::of_handle(anchor)?,
				None => PathIdentity::capture(&scope)?,
			};
			// Swapped before the anchor was opened, the path led elsewhere, and so
			// would the approval.
			if !leads_to_itself(&scope)? {
				return Err(io::Error::other("the path changed while its approval was captured"));
			}
			Ok(Self {
				access,
				display_scope: scope.clone(),
				scope,
				link,
				lifted: Vec::new(),
				missing: None,
				identity,
				_anchor: anchor.map(Arc::new),
			})
		}
		#[cfg(not(unix))]
		{
			let identity = PathIdentity::capture(&scope)?;
			Ok(Self {
				access,
				display_scope: scope.clone(),
				scope,
				link,
				lifted: Vec::new(),
				missing: None,
				identity,
			})
		}
	}

	/// Formats what is approved, as the approval prompts show it: the access,
	/// and the path or each single entry.
	pub(crate) fn label(&self) -> Str {
		let access: &'static str = self.access.into();
		match &self.link {
			None if self.lifted.is_empty() => sf!("{access} {}", self.display_scope.display()),
			None => sf!(
				"{access} {} (this also lifts the protection of {})",
				self.display_scope.display(),
				self.lifted_label()
			),
			Some(link) if link.target_refused => {
				sf!("{access} {} (the link itself) and {}", link.path.display(), link.target.display())
			},
			Some(link) => sf!("{access} {} (the link itself)", link.path.display()),
		}
	}

	/// Lists what the approval opens besides, as seen from the scope.
	fn lifted_label(&self) -> Str {
		/// How many are listed by name.
		const NAMED: usize = 5;

		let mut label = StrMut::new("");
		for (index, path) in self.lifted.iter().take(NAMED).enumerate() {
			if index != 0 {
				label.push_str(", ");
			}
			let path = path.strip_prefix(&self.scope).unwrap_or(path);
			label.push_str(path.to_string_lossy().as_ref());
		}
		if let Some(more) = self
			.lifted
			.len()
			.checked_sub(NAMED)
			.filter(|more| *more > 0)
		{
			label.push_str(&sf!(" and {more} more"));
		}
		label.freeze()
	}

	/// The path that is approved with everything under it.
	fn tree(&self) -> Option<&Path> {
		self.link.is_none().then_some(&self.scope)
	}

	/// The entries that are approved alone.
	fn entries(&self) -> impl Iterator<Item = &Path> {
		self.link.iter().flat_map(|link| {
			iter::once(link.path.as_path()).chain(link.target_refused.then_some(link.target.as_path()))
		})
	}

	fn verify(&self) -> io::Result<()> {
		let leads_there = match &self.link {
			Some(link) => {
				named_link(&link.path).as_ref() == Some(&link.path)
					&& resolve_write_path(&link.path)? == link.target
			},
			None => true,
		};
		if leads_there
			&& leads_to_itself(&self.scope)?
			&& PathIdentity::capture(&self.scope)? == self.identity
		{
			Ok(())
		} else {
			Err(io::Error::other("approved path scope identity changed"))
		}
	}
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PathIdentity {
	device: u64,
	inode:  u64,
}

#[cfg(unix)]
impl PathIdentity {
	fn capture(path: &Path) -> io::Result<Self> {
		use std::os::unix::fs::MetadataExt as _;

		let metadata = fs::metadata(path)?;
		Ok(Self { device: metadata.dev(), inode: metadata.ino() })
	}

	/// Opens a handle that keeps `path`'s inode allocated without needing read
	/// permission on it where the platform allows (`O_PATH` on Linux).
	fn anchor(path: &Path) -> Option<rustix::fd::OwnedFd> {
		use rustix::fs::{Mode, OFlags};

		#[cfg(any(target_os = "linux", target_os = "android"))]
		let flags = OFlags::PATH | OFlags::CLOEXEC;
		#[cfg(not(any(target_os = "linux", target_os = "android")))]
		let flags = OFlags::RDONLY | OFlags::CLOEXEC;
		rustix::fs::open(path, flags, Mode::empty()).ok()
	}

	fn of_handle(handle: &rustix::fd::OwnedFd) -> io::Result<Self> {
		use std::os::unix::fs::MetadataExt as _;

		let metadata = fs::File::from(handle.try_clone()?).metadata()?;
		Ok(Self { device: metadata.dev(), inode: metadata.ino() })
	}
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PathIdentity {
	volume_serial: Option<u32>,
	file_index:    Option<u64>,
}

#[cfg(windows)]
impl PathIdentity {
	fn capture(path: &Path) -> io::Result<Self> {
		use std::os::windows::fs::MetadataExt as _;

		let metadata = fs::metadata(path)?;
		Ok(Self {
			volume_serial: metadata.volume_serial_number(),
			file_index:    metadata.file_index(),
		})
	}
}

#[cfg(not(any(unix, windows)))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct PathIdentity(PathBuf);

#[cfg(not(any(unix, windows)))]
impl PathIdentity {
	fn capture(path: &Path) -> io::Result<Self> {
		fs::canonicalize(path).map(Self)
	}
}

/// What a compiled sandbox is for, which decides how a `scoped` network is
/// realised.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SandboxConsumer {
	/// A shell session. Each command attempt holds a broker capability token,
	/// so a scoped network starts the session's egress broker.
	Session,
	/// An eval worker. It never holds an attempt token, so the broker would
	/// refuse every request it made: a scoped network compiles as disabled and
	/// starts no broker.
	Child,
	/// A named or detached process. Like a child it never holds an attempt
	/// token, so a scoped network compiles as disabled and starts no broker;
	/// unlike a child it is refused up front on a host that refuses the scoped
	/// relay, as a session is.
	Detached,
	/// A construction probe. Nothing runs under it, so a scoped network
	/// compiles without starting a broker.
	Probe,
}

/// Where a compile takes its network from.
enum NetworkSource {
	/// A first compile: the settings and the consumer decide.
	Fresh(SandboxConsumer),
	/// A path amendment keeps the session's resolved network and its broker,
	/// so a session that fell back to a disabled network stays disabled.
	Reuse { confinement: NetworkConfinement, proxy: Option<Arc<ScopedProxy>> },
}

/// The network one compiled wrapper applies.
struct ResolvedNetwork {
	confinement:        NetworkConfinement,
	mode:               NetworkMode,
	proxy:              Option<Arc<ScopedProxy>>,
	/// The scoped broker could not start under the shipped default, so the
	/// network is disabled instead.
	broker_unavailable: bool,
}

impl ResolvedNetwork {
	const fn unconfined() -> Self {
		Self {
			confinement:        NetworkConfinement::Unconfined,
			mode:               NetworkMode::Enabled,
			proxy:              None,
			broker_unavailable: false,
		}
	}

	const fn disabled(broker_unavailable: bool) -> Self {
		Self {
			confinement: NetworkConfinement::Disabled,
			mode: NetworkMode::Disabled,
			proxy: None,
			broker_unavailable,
		}
	}

	const fn scoped(proxy: Option<Arc<ScopedProxy>>) -> Self {
		Self {
			confinement: NetworkConfinement::Scoped,
			mode: NetworkMode::Outbound,
			proxy,
			broker_unavailable: false,
		}
	}
}

/// A kernel launcher, with the one that replaced it when a denied file got or
/// lost a name. A replaced one stays: a command may still be running under it.
struct Wrapper {
	command: Arc<CommandWrapper>,
	#[cfg(unix)]
	names:   Option<NamedRules>,
	#[cfg(unix)]
	next:    std::sync::OnceLock<Box<Self>>,
}

impl Wrapper {
	const fn new(command: Arc<CommandWrapper>, #[cfg(unix)] names: Option<NamedRules>) -> Self {
		Self {
			command,
			#[cfg(unix)]
			names,
			#[cfg(unix)]
			next: std::sync::OnceLock::new(),
		}
	}

	/// The last one, whether or not it is up to date.
	#[cfg(unix)]
	fn last(&self) -> &Self {
		let mut last = self;
		while let Some(next) = last.next.get() {
			last = next;
		}
		last
	}

	/// The launcher for a command that starts now.
	fn current(&self) -> &CommandWrapper {
		#[cfg(unix)]
		{
			let last = self.last();
			match &last.names {
				Some(rules) if !rules.names.are_current() => {
					&last
						.next
						.get_or_init(|| Box::new(rules.renew(last)))
						.command
				},
				_ => &last.command,
			}
		}
		#[cfg(not(unix))]
		&self.command
	}
}

/// The rules of a policy before those for other names of denied files, and
/// these names.
#[cfg(unix)]
#[derive(Clone)]
struct NamedRules {
	spec:        Arc<SandboxSpec>,
	read_denied: Arc<[PathBuf]>,
	denied:      Arc<[PathBuf]>,
	/// Those of both that the user chose; the others are omp's own.
	by_user:     Arc<[PathBuf]>,
	writable:    Arc<[PathBuf]>,
	search:      Arc<[PathBuf]>,
	write:       WriteMode,
	names:       objects::Names,
}

#[cfg(unix)]
impl NamedRules {
	/// The rules with one for each name.
	fn apply(&self) -> Result<(SandboxSpec, Vec<PathBuf>, Vec<PathBuf>), SandboxError> {
		let mut spec = (*self.spec).clone();
		let mut read_denied = self.read_denied.to_vec();
		let mut denied = self.denied.to_vec();
		for alias in self.names.aliases.iter() {
			if !alias.denied.by_user {
				spec.default_deny(&alias.path)?;
			}
			if alias.denied.read {
				record_read_deny(&mut spec, &mut read_denied, &alias.path)?;
			}
			if alias.denied.write {
				record_write_deny(
					&mut spec,
					&self.writable,
					&mut denied,
					self.write,
					alias.path.clone(),
				)?;
			}
		}
		Ok((spec, read_denied, denied))
	}

	/// The launcher for the names there are now.
	fn renew(&self, old: &Wrapper) -> Wrapper {
		let mut rules = self.clone();
		rules.names = self.look();
		let command = rules
			.apply()
			.and_then(|(spec, ..)| Runner::native_command()?.wrap_template(&spec));
		let command = command.map(Arc::new).unwrap_or_else(|error| {
			// lintx-allow: error-format the session note, rendered once
			let note = sf!(
				"sandbox: the rules for new names (hard links) of denied files could not be applied, \
				 so external programs can use these names: {}",
				omp_sandbox::ErrorChain(&error)
			);
			tracing::warn!("{note}");
			rules.names.note = Some(note);
			Arc::clone(&old.command)
		});
		Wrapper::new(command, Some(rules))
	}

	fn look(&self) -> objects::Names {
		let search = self.search.iter().map(PathBuf::as_path).collect::<Vec<_>>();
		objects::names(&self.read_denied, &self.denied, &self.by_user, &search)
	}
}

/// Precompiled kernel launcher and matching in-process file policy.
pub(crate) struct ExecSandbox {
	wrapper:      Wrapper,
	/// What the checks before an approval did not look at.
	said:         Mutex<Vec<Str>>,
	file_policy:  FilePolicy,
	failure_note: Str,
	settings:     Arc<SandboxSettings>,
	workspace:    Arc<PathBuf>,
	supervised:   bool,
	/// The confinement this wrapper really applies: `disabled` after a broker
	/// fallback even though the settings ask for `scoped`.
	network:      NetworkConfinement,
	proxy:        Option<Arc<ScopedProxy>>,
}

/// What one finished execution attempt established.
#[derive(Debug, Default)]
pub(crate) struct AttemptFacts {
	/// The typed denial the denial-and-rerun flow judges: a refused path, or
	/// the broker's policy refusal as [`SandboxDenialFact::Network`]. A
	/// fail-closed broker refusal is never one, so a name that does not
	/// resolve stays an ordinary command failure rather than a denial.
	pub(crate) denial:          Option<SandboxDenialFact>,
	/// The egress broker's refusal of any cause, for the model-visible
	/// network diag. It is kept even when a path denial takes precedence.
	pub(crate) refusal:         Option<BrokerDenial>,
	/// A program the attempt launched, one that exists and can run, was given
	/// a network URL while the attempt had no network at all, the only sign a
	/// quiet client leaves there: no backend records a connection its kernel
	/// refuses.
	pub(crate) network_locator: bool,
}

/// One unforgeable execution attempt within an [`ExecSandbox`] session.
pub(crate) struct ExecSandboxAttempt {
	sandbox:         Arc<ExecSandbox>,
	denial:          Mutex<Option<SandboxDenialFact>>,
	token:           Option<Str>,
	finished:        AtomicBool,
	network_locator: AtomicBool,
}

#[derive(Clone)]
struct FilePolicy {
	writable:        Arc<[PathBuf]>,
	write_denied:    Arc<[PathBuf]>,
	readable:        Arc<[PathBuf]>,
	read_denied:     Arc<[PathBuf]>,
	read_restricted: bool,
	/// Refuses the files procfs keeps for each process, and every character
	/// device but the harmless ones. Set when commands run behind a launcher:
	/// the shell opens files in the host process, so a descriptor of the host's
	/// `/proc/<pid>/mem` or terminal would otherwise reach a child that cannot
	/// open it itself.
	hides_processes: bool,
	read_amendment:  Option<PathBuf>,
	write_amendment: Option<PathBuf>,
	/// See [`ApprovedPathScope::entries`].
	write_entries:   Arc<[PathBuf]>,
	/// Knows the files whose denied name is gone.
	#[cfg(unix)]
	names:           Option<objects::Names>,
	/// The denied files that have another name, once one was asked for.
	#[cfg(unix)]
	linked:          Arc<Mutex<Option<objects::Linked>>>,
}

struct PolicyParts {
	spec:           SandboxSpec,
	file_policy:    FilePolicy,
	roots_label:    Str,
	inactive_roots: Arc<[PathBuf]>,
	#[cfg(unix)]
	names:          NamedRules,
	#[cfg(test)]
	spec_snapshot:  Str,
}

impl PolicyParts {
	/// Sets this for the spec and for those that are made of it later.
	fn set_supervised(&mut self, supervised: bool) {
		self.spec.set_supervised(supervised);
		#[cfg(unix)]
		Arc::make_mut(&mut self.names.spec).set_supervised(supervised);
	}
}

impl ExecSandbox {
	/// Compiles one native command wrapper for one execution owner.
	pub(crate) fn compile(
		settings: &SandboxSettings,
		workspace_root: &Path,
		supervised: bool,
		consumer: SandboxConsumer,
	) -> Result<Option<Arc<Self>>, SandboxError> {
		Self::compile_amended(
			settings,
			workspace_root,
			supervised,
			NetworkSource::Fresh(consumer),
			None,
			None,
		)
	}

	fn compile_amended(
		settings: &SandboxSettings,
		workspace_root: &Path,
		supervised: bool,
		network: NetworkSource,
		amendment: Option<&SandboxDenialFact>,
		approved_scope: Option<&ApprovedPathScope>,
	) -> Result<Option<Arc<Self>>, SandboxError> {
		if let Some(scope) = approved_scope {
			scope
				.verify()
				.map_err(|source| SandboxError::Canonicalize {
					path: scope.display_scope.clone(),
					source,
				})?;
		}
		let requested = match &network {
			NetworkSource::Fresh(_) => settings.network_confinement(),
			NetworkSource::Reuse { confinement, .. } => *confinement,
		};
		if settings.mode == ExecSandboxMode::Off && requested != NetworkConfinement::Scoped {
			return if settings.environment_policy_is_default()
				&& settings.read_mode == ReadMode::Host
				&& settings.readable_roots.is_empty()
				&& settings.read_deny.is_empty()
				&& settings.read_deny_globs.is_empty()
			{
				Ok(None)
			} else {
				// No launcher applies this spec's network; only its environment
				// and the in-process file policy are used.
				let mut parts = policy_parts_with_approved_scope(
					settings,
					workspace_root,
					WriteMode::Scoped,
					NetworkMode::Enabled,
					None,
					amendment,
					approved_scope,
				)?;
				parts.set_supervised(supervised);
				let wrapper = CommandWrapper::environment_only(&parts.spec);
				let mut note = StrMut::new("sandbox: backend=environment-only");
				for root in parts.inactive_roots.iter() {
					note.push_str("; inactive root=");
					note.push_str(root.to_string_lossy().as_ref());
				}
				Ok(Some(Arc::new(Self {
					said: Mutex::default(),
					wrapper: Wrapper::new(
						Arc::new(wrapper),
						#[cfg(unix)]
						None,
					),
					file_policy: parts.file_policy,
					failure_note: note.freeze(),
					settings: Arc::new(settings.clone()),
					workspace: Arc::new(workspace_root.to_path_buf()),
					supervised,
					network: NetworkConfinement::Unconfined,
					proxy: None,
				})))
			};
		}
		let runner = Runner::native_command()?;
		if matches!(requested, NetworkConfinement::Scoped)
			&& matches!(
				network,
				NetworkSource::Fresh(SandboxConsumer::Session | SandboxConsumer::Detached)
			) {
			// A scoped network relays through a loopback step inside a new network
			// namespace. A host that refuses that step refuses every session and every
			// named or detached process that asks for it up front, with the cause,
			// rather than launching and failing. An eval worker and a probe are not
			// gated here: a worker runs with its network disabled and a probe runs nothing.
			omp_sandbox::scoped_relay_loopback()?;
		}
		let network = resolve_network(settings, requested, network, amendment).map_err(|source| {
			SandboxError::BackendIo {
				backend: runner.backend(),
				operation: omp_sandbox::SandboxOperation::Compile,
				source,
			}
		})?;
		let proxy = network.proxy.clone();
		let requested_write = if settings.mode == ExecSandboxMode::WorkspaceWrite
			&& settings.unscoped_writes == UnscopedWrites::Overlay
		{
			WriteMode::Overlay
		} else if settings.mode == ExecSandboxMode::WorkspaceWrite {
			WriteMode::Scoped
		} else if settings.mode == ExecSandboxMode::Off {
			// A network- or environment-only sandbox preserves the host filesystem
			// view; the explicit root satisfies native scoped-write backends.
			WriteMode::Scoped
		} else {
			WriteMode::Deny
		};
		let parts = policy_parts_with_approved_scope(
			settings,
			workspace_root,
			requested_write,
			network.mode,
			proxy.as_deref(),
			amendment,
			approved_scope,
		)?;
		let mut parts = parts;
		parts.set_supervised(supervised);
		let (wrapper, mut parts, degraded) = match runner.wrap_template(&parts.spec) {
			Ok(wrapper) => (wrapper, parts, false),
			Err(source) if requested_write == WriteMode::Overlay && capability_failure(&source) => {
				let mut scoped = policy_parts_with_approved_scope(
					settings,
					workspace_root,
					WriteMode::Scoped,
					network.mode,
					proxy.as_deref(),
					amendment,
					approved_scope,
				)?;
				scoped.set_supervised(supervised);
				let wrapper = runner.wrap_template(&scoped.spec)?;
				(wrapper, scoped, true)
			},
			Err(source) => return Err(source),
		};
		parts.file_policy.hides_processes = true;
		let mut note = StrMut::new("sandbox: backend=");
		note.push_str(<&'static str>::from(runner.backend()));
		note.push_str("; mode=");
		note.push_str(<&'static str>::from(settings.mode));
		note.push_str("; writes outside ");
		note.push_str(parts.roots_label.as_str());
		note.push_str(" are denied");
		note.push_str("; network=");
		note.push_str(<&'static str>::from(network.confinement));
		if network.broker_unavailable {
			note.push_str(" (scoped broker unavailable)");
		}
		if degraded {
			note.push_str("; overlay unavailable, using scoped writes");
		}
		note.push_str("; the shell opens no terminal by path");
		if cfg!(target_os = "linux") {
			note.push_str(
				"; the shell refuses /proc/<pid>, /proc/self and links into them (such as \
				 /proc/mounts), because they expose host processes",
			);
		}
		for caveat in wrapper.caveats() {
			note.push_str("; ");
			note.push_str(caveat.message.as_str());
		}
		for root in parts.inactive_roots.iter() {
			note.push_str("; inactive root=");
			note.push_str(root.to_string_lossy().as_ref());
		}
		Ok(Some(Arc::new(Self {
			said: Mutex::default(),
			wrapper: Wrapper::new(
				Arc::new(wrapper),
				#[cfg(unix)]
				Some(parts.names),
			),
			file_policy: parts.file_policy,
			failure_note: note.freeze(),
			settings: Arc::new(settings.clone()),
			workspace: Arc::new(workspace_root.to_path_buf()),
			supervised,
			network: network.confinement,
			proxy,
		})))
	}

	/// Returns the once-per-session effective sandbox diagnostic.
	pub(crate) fn session_note(&self) -> &Str {
		&self.failure_note
	}

	/// What external programs can still do because a search for the other names
	/// of denied files missed something, as of the last command.
	/// And what the check before an approval did not look at.
	pub(crate) fn names_notes(&self) -> Vec<Str> {
		let mut notes = self.said.lock().clone();
		#[cfg(unix)]
		notes.extend(
			self
				.wrapper
				.last()
				.names
				.as_ref()
				.and_then(|rules| rules.names.note.clone()),
		);
		notes
	}

	/// What programs in this sandbox can do because the kernel has no guard for
	/// named pipes. The session note says it to a shell session; an eval child
	/// or a detached process has no such note and is told apart from it.
	pub(crate) fn pipe_gap_note(&self) -> Option<Str> {
		let gap = self.wrapper.last().command.pipe_guard()?.gap()?;
		Some(sf!("sandbox: {gap}"))
	}

	/// What to say about a program that could not mount a file system, when the
	/// sandbox lets it make a user namespace to do so in.
	pub(crate) fn mount_note(&self) -> Option<Str> {
		let command = &self.wrapper.last().command;
		(command.pipe_guard()?.blocks() && command.namespace_bars().is_empty()).then(|| {
			Str::new_static(
				"sandbox: a program could not mount a file system. omp confines commands with \
				 Landlock, the part of the kernel that keeps them from writing to named pipes of \
				 other programs, and Landlock refuses every mount. So container tools (bwrap, podman, \
				 `unshare --mount`) do not work inside the sandbox. There is no setting for this and \
				 retrying does not help. The user can run the program outside omp.",
			)
		})
	}

	/// What to say about a program that could not make a user namespace, when
	/// the rules of this sandbox are the reason.
	pub(crate) fn namespace_note(&self) -> Option<Str> {
		const NAMED: usize = 3;

		let bars = self.wrapper.last().command.namespace_bars();
		if bars.is_empty() {
			return None;
		}
		let mut names = bars
			.iter()
			.take(NAMED)
			.map(|path| path.display().to_string())
			.collect::<Vec<_>>()
			.join(", ");
		if bars.len() > NAMED {
			names.push_str(&format!(" and {} more", bars.len() - NAMED));
		}
		let mounts = if self
			.wrapper
			.last()
			.command
			.pipe_guard()
			.is_some_and(omp_sandbox::PipeGuard::blocks)
		{
			" Container tools (bwrap, podman) would fail even then, because Landlock refuses every \
			 mount in the sandbox, and there is no setting for that."
		} else {
			""
		};
		Some(sf!(
			"sandbox: a program could not create a user namespace, which it needs for a sandbox of \
			 its own (it may say \"No space left on device\"). omp refuses these namespaces because \
			 of a denied path inside a subdirectory: {names}. In a namespace of its own a program \
			 could move that directory out of the rule. Nothing was weakened, and retrying does not \
			 help. Only the user can change this: run the program outside omp, move the denied path \
			 to the top of the workspace, or take it out of sv_sandbox_read_deny or \
			 sv_sandbox_write_deny, which ends its protection.{mounts}"
		))
	}

	/// The network confinement this wrapper really applies.
	pub(crate) const fn network(&self) -> NetworkConfinement {
		self.network
	}

	/// Most reruns one command may take on network endpoints approved for the
	/// session (`sv_sandbox_network_session_reruns`).
	pub(crate) fn network_reruns(&self) -> u32 {
		self.settings.network_reruns
	}

	/// The network confinement the settings asked for. For a shell session it
	/// differs from [`Self::network`] only when the egress broker could not
	/// start under the shipped default and the network fell back to disabled.
	pub(crate) fn requested_network(&self) -> NetworkConfinement {
		self.settings.network_confinement()
	}

	/// Captures the immutable filesystem authority implicated by `denial`.
	///
	/// The caller must capture this before asking for approval and pass the
	/// returned value to [`Self::amended_scope`] after approval.
	///
	/// An owner-protected location offers no amendment: not when the denial
	/// names one, and not when the approved scope contains one (the scope of a
	/// missing path is its nearest existing ancestor). An approval overrides
	/// every denial under its scope, so offering one would hand the shell the
	/// grants store or the credential store on a single click. The files of a
	/// process and refused devices offer none either: the policy refuses them
	/// under any approval.
	pub(crate) fn freeze_amendment(&self, denial: &SandboxDenialFact) -> Option<ApprovedPathScope> {
		let policy = &self.file_policy;
		let (path, access, scope) = match denial {
			SandboxDenialFact::ReadPath(path) => {
				(path, ApprovedPathAccess::Read, policy.approval(path, ApprovedPathAccess::Read))
			},
			SandboxDenialFact::WritePath(path) => {
				(path, ApprovedPathAccess::Write, policy.approval(path, ApprovedPathAccess::Write))
			},
			SandboxDenialFact::RemoveEntry(path) => {
				(path, ApprovedPathAccess::Write, policy.approval_of_removal(path))
			},
			SandboxDenialFact::Network { .. } | SandboxDenialFact::Unknown => return None,
		};
		let scope = scope.ok()?;
		let withheld = |path: &Path, scope: &Path| {
			let say = |note: Str| {
				let mut said = self.said.lock();
				if !said.contains(&note) {
					said.push(note);
				}
			};
			amendment_reaches_owner_protected(&self.settings, path, scope, access, &say)
				|| (self.file_policy.hides_processes
					&& (amendment_reaches_processes(path, scope) || names_refused_device(path)))
		};
		if scope.tree().is_some_and(|tree| withheld(path, tree))
			|| scope.entries().any(|entry| withheld(entry, entry))
		{
			return None;
		}
		Some(scope)
	}

	/// Compiles a fresh one-shot policy using a previously frozen path scope.
	///
	/// The rerun keeps this session's resolved network and broker: a session
	/// whose broker could not start stays network-disabled.
	pub(crate) fn amended_scope(
		&self,
		scope: &ApprovedPathScope,
	) -> Result<Option<Arc<Self>>, SandboxError> {
		Self::compile_amended(
			&self.settings,
			&self.workspace,
			self.supervised,
			NetworkSource::Reuse { confinement: self.network, proxy: self.proxy.clone() },
			None,
			Some(scope),
		)
	}

	/// Compiles a fresh one-shot policy allowing one broker endpoint.
	///
	/// Only a session that owns a broker can be amended this way; any other
	/// session has no broker endpoint to widen.
	pub(crate) fn amended_network(
		&self,
		amendment: &SandboxDenialFact,
	) -> Result<Option<Arc<Self>>, SandboxError> {
		let SandboxDenialFact::Network { .. } = amendment else {
			return Ok(None);
		};
		if self.proxy.is_none() {
			return Ok(None);
		}
		Self::compile_amended(
			&self.settings,
			&self.workspace,
			self.supervised,
			NetworkSource::Fresh(SandboxConsumer::Session),
			Some(amendment),
			None,
		)
	}

	/// An environment-only session wrapper that owns a started egress broker,
	/// so broker refusals can be exercised on hosts with no native backend.
	#[cfg(test)]
	pub(crate) fn with_test_broker(settings: &SandboxSettings, workspace_root: &Path) -> Arc<Self> {
		let proxy = Arc::new(ScopedProxy::start(settings).expect("test broker starts"));
		let parts = policy_parts_with_approved_scope(
			settings,
			workspace_root,
			WriteMode::Scoped,
			NetworkMode::Outbound,
			Some(&proxy),
			None,
			None,
		)
		.expect("test policy");
		Arc::new(Self {
			wrapper:      Wrapper::new(
				Arc::new(CommandWrapper::environment_only(&parts.spec)),
				#[cfg(unix)]
				None,
			),
			said:         Mutex::default(),
			file_policy:  parts.file_policy,
			failure_note: Str::new_static("sandbox: backend=environment-only; network=scoped"),
			settings:     Arc::new(settings.clone()),
			workspace:    Arc::new(workspace_root.to_path_buf()),
			supervised:   true,
			network:      NetworkConfinement::Scoped,
			proxy:        Some(proxy),
		})
	}

	/// An environment-only session wrapper that reports a disabled network,
	/// so what a session with no network records and reports can be exercised
	/// on hosts with no native backend. Nothing enforces that network: only
	/// the wrapper's own account of it is under test. `settings` decide whether
	/// it reads as `disabled` or as a scoped broker that could not start.
	#[cfg(test)]
	pub(crate) fn with_test_disabled_network(
		settings: &SandboxSettings,
		workspace_root: &Path,
	) -> Arc<Self> {
		let parts = policy_parts_with_approved_scope(
			settings,
			workspace_root,
			WriteMode::Scoped,
			NetworkMode::Disabled,
			None,
			None,
			None,
		)
		.expect("test policy");
		Arc::new(Self {
			wrapper:      Wrapper::new(
				Arc::new(CommandWrapper::environment_only(&parts.spec)),
				#[cfg(unix)]
				None,
			),
			said:         Mutex::default(),
			file_policy:  parts.file_policy,
			failure_note: Str::new_static("sandbox: backend=environment-only; network=disabled"),
			settings:     Arc::new(settings.clone()),
			workspace:    Arc::new(workspace_root.to_path_buf()),
			supervised:   true,
			network:      NetworkConfinement::Disabled,
			proxy:        None,
		})
	}

	/// Opens one isolated denial collection interval for an execution attempt.
	///
	/// `grants` are the session egress grants of the approval binding that
	/// issued the command; the session's broker admits them live for this
	/// attempt only.
	pub(crate) fn begin_attempt(
		self: &Arc<Self>,
		grants: Option<&EgressGrants>,
	) -> Arc<ExecSandboxAttempt> {
		let token = self
			.proxy
			.as_ref()
			.map(|proxy| proxy.begin_attempt(grants.cloned()));
		Arc::new(ExecSandboxAttempt {
			sandbox: Arc::clone(self),
			denial: Mutex::new(None),
			token,
			finished: AtomicBool::new(false),
			network_locator: AtomicBool::new(false),
		})
	}

	/// Creates a launcher command followed by the real program and arguments.
	///
	/// A launched command is sealed: the child inherits stdio and no other
	/// descriptor. A caller must not map a descriptor above 2 into it.
	pub(crate) fn command(&self, program: &OsStr, args: &[&OsStr]) -> std::process::Command {
		let wrapper = self.wrapper.current();
		let mut command = std::process::Command::new(wrapper.launcher().unwrap_or(program));
		if wrapper.launcher().is_some() {
			command.args(wrapper.prefix_args()).arg(program);
			#[cfg(unix)]
			omp_core::fd_seal::seal_undeclared(&mut command, Vec::new());
		}
		command.args(args);
		command
	}

	/// Creates an asynchronous launcher command prefixed with the real program.
	///
	/// Sealed like [`Self::command`]: the child inherits stdio only.
	pub(crate) fn tokio_command(&self, program: &OsStr) -> tokio::process::Command {
		let wrapper = self.wrapper.current();
		let mut command = tokio::process::Command::new(wrapper.launcher().unwrap_or(program));
		if wrapper.launcher().is_some() {
			command.args(wrapper.prefix_args()).arg(program);
			#[cfg(unix)]
			omp_core::fd_seal::seal_undeclared(command.as_std_mut(), Vec::new());
		}
		command
	}

	/// Whether [`Self::command`] and [`Self::tokio_command`] start the program
	/// in a new PID namespace, where `getppid` is not the spawning process.
	///
	/// Bubblewrap does so with `--unshare-pid` or `--unshare-all`, and gVisor's
	/// `runsc` always does. Seatbelt's `sandbox-exec` runs the program in place,
	/// so its real parent stays comparable. Callers that hand the program a
	/// parent identity must declare this case and only this case.
	pub(crate) fn wraps_command(&self) -> bool {
		let Some(launcher) = self.wrapper.command.launcher() else {
			return false;
		};
		let name = std::path::Path::new(launcher)
			.file_name()
			.unwrap_or(launcher);
		if name == "runsc" {
			return true;
		}
		self
			.wrapper
			.command
			.prefix_args()
			.iter()
			.any(|arg| arg == "--unshare-pid" || arg == "--unshare-all")
	}

	/// Applies the compiled child environment policy.
	pub(crate) fn resolve_env<I>(&self, environment: I) -> Vec<(OsString, OsString)>
	where
		I: IntoIterator<Item = (OsString, OsString)>,
	{
		self.wrapper.command.resolve_env(environment)
	}
}

impl ExecSandboxAttempt {
	/// Consumes this attempt's path denial, broker refusal and network
	/// locator, and invalidates its proxy capability. A path denial takes
	/// precedence over a policy refusal as the attempt's denial.
	pub(crate) fn take_facts(&self) -> AttemptFacts {
		let path_denial = self.denial.lock().take();
		let refusal = (!self.finished.swap(true, Ordering::AcqRel))
			.then(|| {
				self
					.token
					.as_ref()
					.and_then(|token| self.sandbox.proxy.as_ref()?.finish_attempt(token))
			})
			.flatten();
		let denial = path_denial.or_else(|| {
			refusal
				.as_ref()
				.filter(|refusal| refusal.cause == BrokerRefusal::Policy)
				.map(|refusal| SandboxDenialFact::Network {
					host: refusal.host.clone(),
					port: refusal.port,
				})
		});
		let network_locator = self.network_locator.swap(false, Ordering::AcqRel);
		AttemptFacts { denial, refusal, network_locator }
	}

	/// Asks the session broker, with this attempt's capability, to tunnel to
	/// `host:port`, and returns the broker's response head: the status line and
	/// headers, as `curl -v` prints them.
	#[cfg(test)]
	pub(crate) fn connect_through_broker(&self, host: &str, port: u16) -> String {
		use std::io::{BufRead as _, Write as _};

		let proxy = self.sandbox.proxy.as_ref().expect("session broker");
		let token = self.token.as_ref().expect("attempt capability");
		let credential =
			omp_core::encoding::base64::encode(format!("omp:{token}").as_bytes()).into_string();
		#[cfg(target_os = "linux")]
		let mut stream = std::os::unix::net::UnixStream::connect(proxy.socket()).expect("broker socket");
		#[cfg(not(target_os = "linux"))]
		let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, proxy.port()))
			.expect("broker port");
		write!(
			stream,
			"CONNECT {host}:{port} HTTP/1.1\r\nProxy-Authorization: Basic {credential}\r\n\r\n"
		)
		.expect("request");
		let mut reader = std::io::BufReader::new(stream);
		let mut head = String::new();
		while !head.ends_with("\r\n\r\n") {
			if reader.read_line(&mut head).expect("broker response head") == 0 {
				break;
			}
		}
		head
	}

	fn record_path_denial<T>(&self, result: Result<T, PathDenied>) -> Result<T, PathDenied> {
		if let Err(denied) = &result {
			self.record_denied(denied);
		}
		result
	}

	fn record_denied(&self, denied: &PathDenied) {
		let fact = if denied.access == PathAccess::Read {
			SandboxDenialFact::ReadPath(denied.path.clone())
		} else {
			SandboxDenialFact::WritePath(denied.path.clone())
		};
		*self.denial.lock() = Some(fact);
	}

	fn proxy_environment(&self, environment: &mut Vec<(OsString, OsString)>) {
		let Some(proxy) = &self.sandbox.proxy else {
			return;
		};
		let Some(token) = &self.token else {
			return;
		};
		let http = OsString::from(proxy.http_url(token));
		let socks = OsString::from(proxy.socks_url(token));
		for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
			set_environment(environment, name, http.clone());
		}
		for name in ["ALL_PROXY", "all_proxy"] {
			set_environment(environment, name, socks.clone());
		}
	}
}
/// For the writers of the omp process that a confined environment holds to this
/// sandbox (`crate::write_boundary`). No approval reaches them.
impl ExecSandbox {
	/// Whether a command could write what `path` names, links followed.
	pub(crate) fn admits_host_write(&self, path: &Path) -> bool {
		self.file_policy.check_write(path).is_ok()
	}

	/// Whether a command could remove the entry `path` names.
	pub(crate) fn admits_host_removal(&self, path: &Path) -> bool {
		self.file_policy.check_remove(path).is_ok()
	}

	/// Opens the existing file `path` names for writing, as the shell does.
	#[cfg(unix)]
	pub(crate) fn open_host_write(&self, path: &Path) -> io::Result<fs::File> {
		let request = OpenRequest { access: PathAccess::Write, create_mode: 0o666 };
		Ok(self.file_policy.open(path, request)?)
	}

	/// Opens the file `path` names to add to its end, and creates a missing one.
	#[cfg(unix)]
	pub(crate) fn open_host_append(&self, path: &Path) -> io::Result<fs::File> {
		let request = OpenRequest { access: PathAccess::Append, create_mode: 0o666 };
		Ok(self.file_policy.open(path, request)?)
	}

	/// Opens the directory that holds `path` and creates the missing ones, so
	/// that a writer acts on the entry it returns and no longer on a path. The
	/// walk starts at the writable root and follows no link.
	#[cfg(unix)]
	pub(crate) fn open_write_parent(
		&self,
		path: &Path,
	) -> io::Result<(rustix::fd::OwnedFd, OsString)> {
		use rustix::{
			fs::{Mode, OFlags},
			io::Errno,
		};

		#[cfg(any(target_os = "linux", target_os = "android"))]
		let step = OFlags::PATH;
		#[cfg(not(any(target_os = "linux", target_os = "android")))]
		let step = OFlags::RDONLY;
		let step = step | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;

		let (resolved, _) = self
			.file_policy
			.admit_write(path)
			.map_err(OpenError::from)?;
		let denied =
			|| io::Error::from(OpenError::from(FilePolicy::denied(&resolved, PathAccess::Write)));
		let (root, relative) = self
			.file_policy
			.writable
			.iter()
			.find_map(|root| Some((root, resolved.strip_prefix(root).ok()?)))
			.ok_or_else(denied)?;
		let name = relative.file_name().ok_or_else(denied)?.to_os_string();
		let mut directory = open_root(root)?;
		for component in relative.parent().into_iter().flat_map(Path::components) {
			let Component::Normal(component) = component else {
				return Err(denied());
			};
			let mut next = rustix::fs::openat(&directory, component, step, Mode::empty());
			if matches!(next, Err(Errno::NOENT)) {
				match rustix::fs::mkdirat(&directory, component, Mode::from_raw_mode(0o777)) {
					Ok(()) | Err(Errno::EXIST) => {},
					Err(error) => return Err(error.into()),
				}
				next = rustix::fs::openat(&directory, component, step, Mode::empty());
			}
			directory = match next {
				Ok(next) => next,
				// Something else took the place of a directory after admission.
				Err(Errno::LOOP | Errno::NOTDIR) => return Err(denied()),
				Err(error) => return Err(error.into()),
			};
		}
		Ok((directory, name))
	}
}

impl ExecSandbox {
	/// The refused path that a program's own error text names, if this
	/// sandbox's policy refuses that path as well, ready to print.
	///
	/// The kernel tells no path, so the text is the only source, and any program
	/// can print any path. It counts only on a line with the error that a
	/// sandbox gives (`EPERM`, `EROFS`): `EACCES` comes from ordinary file
	/// permissions.
	pub(crate) fn reported_refusal(&self, diagnostic: &[u8], cwd: &Path) -> Option<Str> {
		const REPORTED_CHARS: usize = 256;

		let text = String::from_utf8_lossy(diagnostic);
		named_paths(&text)
			.map(|word| cwd.join(word))
			.find(|path| {
				self.file_policy.check_read(path).is_err()
					|| self.file_policy.check_write(path).is_err()
			})
			.map(|path| printable(&path.to_string_lossy(), REPORTED_CHARS))
	}

	/// Which rules of this sandbox's scoped network do not allow `host:port`,
	/// an endpoint that its broker refused by policy.
	pub(crate) fn network_rule(&self, host: &str, port: u16) -> NetworkRule {
		let host_allowed = self
			.settings
			.allow_domains
			.iter()
			.any(|rule| domain_matches(rule.as_str(), host));
		match (host_allowed, self.settings.allow_ports.contains(&port)) {
			(true, _) => NetworkRule::Port,
			(false, true) => NetworkRule::Host,
			(false, false) => NetworkRule::HostAndPort,
		}
	}
}

/// `text` without line breaks, terminal controls and invisible characters, and
/// no longer than `limit` characters.
pub(crate) fn printable(text: &str, limit: usize) -> Str {
	let mut shown = String::new();
	for (count, char) in text.chars().enumerate() {
		if count == limit {
			shown.push('…');
			break;
		}
		match char {
			'\'' | '"' | '\\' => shown.push(char),
			_ => shown.extend(char.escape_debug()),
		}
	}
	Str::from(shown)
}

/// What a program's error lines name in the place of a path, best guess first:
/// quoted text, then an absolute path between colons, then a single word. The
/// first word is the program itself.
fn named_paths(text: &str) -> impl Iterator<Item = &str> {
	// GNU programs quote with the typographic pair in a UTF-8 locale.
	const QUOTES: [char; 5] = ['\'', '"', '`', '\u{2018}', '\u{2019}'];

	text
		.lines()
		.filter(|line| {
			let line = line.to_ascii_lowercase();
			line.contains("operation not permitted") || line.contains("read-only file system")
		})
		.flat_map(|line| {
			let quoted = line.split(QUOTES).skip(1).step_by(2);
			let between = line
				.split(": ")
				.skip(1)
				.filter(|part| part.starts_with('/'));
			let words = line
				.split(' ')
				.skip(1)
				.map(|word| word.trim_matches(QUOTES).trim_end_matches(':'))
				.filter(|word| !word.contains(QUOTES));
			quoted.chain(between).chain(words)
		})
		.filter(|name| name.contains('/'))
}

impl PathPolicy for ExecSandboxAttempt {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.record_path_denial(self.sandbox.file_policy.check_read(path))
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.record_path_denial(self.sandbox.file_policy.check_write(path))
	}

	/// A refusal beyond that of the write offers no approval: a command that may
	/// read the entry once would leave it readable, under the new name, for all.
	fn check_move(&self, path: &Path) -> Result<(), PathDenied> {
		self.check_write(path)?;
		let result = self.sandbox.file_policy.check_move(path);
		if result.is_err() {
			*self.denial.lock() = Some(SandboxDenialFact::Unknown);
		}
		result
	}

	fn check_remove(&self, path: &Path) -> Result<(), PathDenied> {
		let result = self.sandbox.file_policy.check_remove(path);
		if let Err(denied) = &result {
			*self.denial.lock() = Some(SandboxDenialFact::RemoveEntry(denied.path.clone()));
		}
		result
	}

	/// Asked while a command is composed, not because the script tried to
	/// write, so a refusal records no denial.
	fn admits_write(&self, path: &Path) -> bool {
		self.sandbox.file_policy.check_write(path).is_ok()
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<fs::File, OpenError> {
		let result = self.sandbox.file_policy.open(path, request);
		if let Err(OpenError::Denied(denied)) = &result {
			self.record_denied(denied);
		}
		result
	}

	fn open_without_waiting(
		&self,
		path: &Path,
		request: OpenRequest,
	) -> Result<fs::File, OpenError> {
		let result = self.sandbox.file_policy.open_without_waiting(path, request);
		if let Err(OpenError::Denied(denied)) = &result {
			self.record_denied(denied);
		}
		result
	}
}

impl Drop for ExecSandboxAttempt {
	fn drop(&mut self) {
		if !self.finished.swap(true, Ordering::AcqRel) {
			if let Some(token) = &self.token {
				let _ = self
					.sandbox
					.proxy
					.as_ref()
					.and_then(|proxy| proxy.finish_attempt(token));
			}
		}
	}
}

fn set_environment(environment: &mut Vec<(OsString, OsString)>, name: &str, value: OsString) {
	if let Some((_, current)) = environment
		.iter_mut()
		.find(|(key, _)| key == OsStr::new(name))
	{
		*current = value;
	} else {
		environment.push((OsString::from(name), value));
	}
}

impl SpawnWrapper for ExecSandbox {
	fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
		let wrapper = self.wrapper.current();
		Some((wrapper.launcher()?, wrapper.prefix_args()))
	}

	fn confines(&self) -> bool {
		self.wrapper.command.launcher().is_some()
	}

	fn env_allowed(&self, key: &str) -> bool {
		self.wrapper.command.env_allowed(key)
	}

	fn resolve_env(&self, environment: &mut Vec<(OsString, OsString)>) {
		*environment = self.wrapper.command.resolve_env(environment.drain(..));
	}
}

impl SpawnWrapper for ExecSandboxAttempt {
	fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
		SpawnWrapper::launcher(&*self.sandbox)
	}

	fn confines(&self) -> bool {
		self.sandbox.confines()
	}

	fn env_allowed(&self, key: &str) -> bool {
		self.sandbox.wrapper.command.env_allowed(key)
	}

	fn resolve_env(&self, environment: &mut Vec<(OsString, OsString)>) {
		*environment = self
			.sandbox
			.wrapper
			.command
			.resolve_env(environment.drain(..));
		self.proxy_environment(environment);
	}

	/// Records a network URL handed to a program while this attempt has no
	/// network. Under `scoped` the broker records what a client asks for, so
	/// nothing is scanned there; once one URL is recorded, later launches are
	/// not scanned either. A program that does not exist or cannot run never
	/// reached the network, whether the shell fails to spawn it (exit 127 or
	/// 126) or a launcher fails to exec it after its own spawn succeeded, so
	/// only a program [`FilePolicy::launchable`] admits counts, and none counts
	/// when the shell found no program for a bare name. The program is asked
	/// for and judged only once a URL is found. The shell has already resolved
	/// it for this attempt's read check, so asking costs nothing more, while
	/// the judgment's own path walk is spent only then.
	fn observe_launch<'p>(
		&self,
		program: &dyn Fn() -> Option<Cow<'p, Path>>,
		args: &mut dyn Iterator<Item = &OsStr>,
	) {
		if self.sandbox.network != NetworkConfinement::Disabled
			|| self.network_locator.load(Ordering::Acquire)
		{
			return;
		}
		for arg in args {
			if is_network_url(arg.as_encoded_bytes()) {
				if program().is_some_and(|program| self.sandbox.file_policy.launchable(&program)) {
					self.network_locator.store(true, Ordering::Release);
				}
				return;
			}
		}
	}
}

impl FilePolicy {
	/// Whether `program` can run in this policy's view: its read is admitted
	/// (judged here, so a refusal records no denial), and only then, as the
	/// shell's path search judges it, it is not a directory and is executable
	/// by this user. A program this policy hides never counts, so a diag never
	/// claims it ran and never tells what lies behind the sandbox. The shell
	/// already refuses to launch such a program, a simple command and `exec`
	/// alike: `compose_std_command` reads it through the attempt's
	/// [`PathPolicy`] before it observes the launch, so the launch ends in a
	/// read denial. Judging it here again keeps the fact true without relying
	/// on that order. The backend is no substitute. Bubblewrap masks a
	/// `read_deny` root; Seatbelt denies both `file-read*` and
	/// `process-exec*` for each root, so the kernel enforces the boundary
	/// for both reads and native execution.
	fn launchable(&self, program: &Path) -> bool {
		self.check_read(program).is_ok() && !program.is_dir() && program.executable()
	}

	fn denied(path: &Path, access: PathAccess) -> PathDenied {
		PathDenied { path: std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()), access }
	}

	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit_read(path).map(drop)
	}

	/// Admits a read and returns the physical path it judged.
	///
	/// The path is walked the way the kernel will walk it for `open(2)`,
	/// `read_dir` or a spawned child: each symlink is followed where it stands
	/// and a later `..` leaves the link target's directory, not the link's. So
	/// `link/../key` is judged, and opened by [`Self::open`], as the target's
	/// sibling `key`. The read is refused when that walk enters a `read_deny`
	/// root at any step (so no read passes through a link entry inside one, as
	/// under bubblewrap's mask), when it ends inside one, or when the
	/// `..`-collapsed spelling lies inside one.
	///
	/// The `host` read view follows symlinks, so PATH entries that link into a
	/// toolchain store (Homebrew `bin` into `Cellar`, rustup proxies, nix
	/// profiles) run. The restricted views still refuse any walk that follows a
	/// symlink unless the collapsed spelling lies under a runtime root, because
	/// their kernel profiles need the traversed link entries themselves granted.
	/// Resolution failures (loops, unreadable links) are denials, and a dangling
	/// link is judged by the target it would reach, so one aimed into a denied
	/// root stays refused before that target exists.
	///
	/// While commands are sandboxed, a walk that ends in the files of a process
	/// is refused before any approved scope is consulted.
	fn admit_read(&self, path: &Path) -> Result<PathBuf, PathDenied> {
		let lexical = policy_lexical_path(path).map_err(|_| Self::denied(path, PathAccess::Read))?;
		let physical =
			policy_physical_spelling(path).map_err(|_| Self::denied(path, PathAccess::Read))?;
		let mut followed_link = false;
		let mut denied_entry = None::<PathBuf>;
		let resolved = resolve_physical_path(&physical, |entry, is_link| {
			followed_link |= is_link;
			// The end of the walk is judged on disk below, and with it every
			// directory above it. Only a link leads elsewhere.
			if denied_entry.is_none()
				&& (self.read_denied_under(entry)
					|| (is_link && self.read_denied_under(&on_disk(entry))))
			{
				denied_entry = Some(entry.to_path_buf());
			}
		})
		.map_err(|_| Self::denied(&lexical, PathAccess::Read))?;
		if self.hides_processes && names_process(&resolved) {
			return Err(Self::denied(&resolved, PathAccess::Read));
		}
		if self.read_restricted && followed_link && !is_runtime_baseline_path(&lexical) {
			return Err(Self::denied(&lexical, PathAccess::Read));
		}
		if self
			.read_amendment
			.as_ref()
			.is_some_and(|scope| resolved.starts_with(scope))
		{
			return Ok(resolved);
		}
		if self.read_denied_under(&lexical) {
			return Err(Self::denied(&lexical, PathAccess::Read));
		}
		if resolved == Path::new("/dev/null") {
			return Ok(resolved);
		}
		if self.read_denied_under(&resolved) || self.read_denied_under(&on_disk(&resolved)) {
			return Err(Self::denied(&resolved, PathAccess::Read));
		}
		if let Some(entry) = denied_entry {
			return Err(Self::denied(&entry, PathAccess::Read));
		}
		if self.read_restricted && !self.readable.iter().any(|root| resolved.starts_with(root)) {
			return Err(Self::denied(&resolved, PathAccess::Read));
		}
		Ok(resolved)
	}

	/// Whether the opened file is a denied one under another name.
	///
	/// A file with one name was judged by it. For the others the policy holds
	/// the denied files that have several, by device and inode. An approval of
	/// the path covers the file it names.
	#[cfg(unix)]
	fn denies_object(&self, file: &fs::Metadata, path: &Path, access: PathAccess) -> bool {
		use std::os::unix::fs::MetadataExt as _;

		if !file.is_file() {
			return false;
		}
		let former = self
			.names
			.as_ref()
			.and_then(|names| names.formerly_denied(file));
		let denied = former.or_else(|| {
			if file.nlink() < 2 {
				return None;
			}
			let mut linked = self.linked.lock();
			if !linked.as_ref().is_some_and(|linked| linked.knows(file)) {
				*linked = Some(objects::Linked::find(&self.read_denied, &self.write_denied, &[]));
			}
			linked.as_ref().and_then(|linked| linked.denied(file))
		});
		let Some(denied) = denied else {
			return false;
		};
		let approved =
			|scope: &Option<PathBuf>| scope.as_ref().is_some_and(|scope| path.starts_with(scope));
		let reads = matches!(access, PathAccess::Read | PathAccess::ReadWrite);
		let writes = access != PathAccess::Read;
		(reads && denied.read && !approved(&self.read_amendment))
			|| (writes
				&& denied.write
				&& !approved(&self.write_amendment)
				&& !self.write_entries.iter().any(|entry| entry == path))
	}

	fn read_denied_under(&self, path: &Path) -> bool {
		self.read_denied.iter().any(|root| lies_within(path, root))
	}

	/// Whether a write to `path` changes a denied location or replaces a
	/// directory above one.
	fn write_denied_at(&self, path: &Path) -> bool {
		self
			.write_denied
			.iter()
			.any(|root| lies_within(path, root) || lies_within(root, path))
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit_write(path).map(drop)
	}

	/// Admits a write and returns the physical path it judged, with whether the
	/// walk to it followed a symlink.
	///
	/// The target is resolved like a read (see [`Self::admit_read`]) and checked
	/// against the writable and `write_deny` roots. Builtins gated here through
	/// `check_write` write through links to an admitted target;
	/// [`Self::open`] refuses any write whose walk followed one.
	///
	/// `rm`, `mv` and `ln` ask with the same call and then act on the name
	/// itself, so a link that `path` names must be writable where it stands too.
	/// A path that ends in a slash or `/.` names the directory behind the link:
	/// `touch .` and `mktemp ./x.XXXX` ask so after a `cd` through one. Whoever
	/// changes an entry asks again for its physical path, which has neither.
	fn admit_write(&self, path: &Path) -> Result<(PathBuf, bool), PathDenied> {
		let physical =
			policy_physical_spelling(path).map_err(|_| Self::denied(path, PathAccess::Write))?;
		let mut followed_link = false;
		let resolved = resolve_physical_path(&physical, |_, is_link| followed_link |= is_link)
			.map_err(|_| Self::denied(path, PathAccess::Write))?;
		if self.hides_processes && names_process(&resolved) {
			return Err(Self::denied(&resolved, PathAccess::Write));
		}
		if !names_directory(path)
			&& let Some(link) = named_link(&physical)
			&& !self.write_admitted_at(&link)
		{
			return Err(Self::denied(&link, PathAccess::Write));
		}
		if resolved != Path::new("/dev/null") && !self.write_admitted_at(&resolved) {
			return Err(Self::denied(&resolved, PathAccess::Write));
		}
		Ok((resolved, followed_link))
	}

	/// Refuses another name for the entry `path` names when it is an existing
	/// read-denied one, lies in one or is a directory above one: by the new name
	/// the rule would not know it. For protected writes the write check says so
	/// already. An approval changes nothing here, see
	/// [`ExecSandboxAttempt::check_move`].
	///
	/// A denied path that does not exist holds nothing, so the directories above
	/// it can move; the rule stays with the name.
	fn check_move(&self, path: &Path) -> Result<(), PathDenied> {
		let entry = Self::named_entry(path).map_err(|_| Self::denied(path, PathAccess::Write))?;
		let stored = on_disk(&entry);
		for root in self.read_denied.iter() {
			let stands = match fs::canonicalize(root) {
				Ok(stands) => Some(stands),
				Err(error) if error.kind() == io::ErrorKind::NotFound => None,
				Err(_) => Some(root.clone()),
			};
			// The root can be a link itself. Without it the rule finds nothing.
			let link = Self::named_entry(root).ok().filter(|link| match &stands {
				Some(stands) => link != stands,
				// It can lead to what does not exist yet.
				None => fs::symlink_metadata(link).is_ok_and(|status| status.is_symlink()),
			});
			for held in [stands, link].into_iter().flatten() {
				if [entry.as_path(), &stored]
					.iter()
					.any(|entry| lies_within(entry, &held) || lies_within(&held, entry))
				{
					return Err(Self::denied(&held, PathAccess::Write));
				}
			}
		}
		Ok(())
	}

	/// Admits the removal of the entry `path` names, judged by where it stands.
	fn check_remove(&self, path: &Path) -> Result<(), PathDenied> {
		let entry = Self::named_entry(path).map_err(|_| Self::denied(path, PathAccess::Write))?;
		if (self.hides_processes && names_process(&entry)) || !self.write_admitted_at(&entry) {
			return Err(Self::denied(&entry, PathAccess::Write));
		}
		Ok(())
	}

	/// The physical path of the entry `path` names: a link itself, unless the
	/// spelling asks for the directory behind it.
	fn named_entry(path: &Path) -> io::Result<PathBuf> {
		let physical = policy_physical_spelling(path)?;
		let link = (!names_directory(path))
			.then(|| named_link(&physical))
			.flatten();
		match link {
			Some(link) => Ok(link),
			None => resolve_write_path(&physical),
		}
	}

	/// Whether a denied location lies below `path`, so that moving or replacing
	/// `path` changes it.
	fn write_denied_below(&self, path: &Path) -> bool {
		self
			.write_denied
			.iter()
			.any(|root| lies_within(root, path) && !lies_within(path, root))
	}

	/// What to ask the user to approve after `access` to `path` was refused.
	///
	/// Nothing is offered for a link when a denied location lies below it or its
	/// target: the prompt would not name that location, but the entry carries
	/// it.
	fn approval(&self, path: &Path, access: ApprovedPathAccess) -> io::Result<ApprovedPathScope> {
		if access == ApprovedPathAccess::Write
			&& let Some(link) = named_link(&policy_physical_spelling(path)?)
		{
			let target = resolve_write_path(&link)?;
			let target_refused = target != Path::new("/dev/null") && !self.write_admitted_at(&target);
			if self.write_denied_below(&target) || self.write_denied_below(&on_disk(&target)) {
				return Err(io::Error::other("a denied location lies below the target of the link"));
			}
			return self.approval_of_link(link, target, target_refused);
		}
		let mut approved = ApprovedPathScope::capture(path, access)?;
		if access == ApprovedPathAccess::Write && approved.scope != path {
			let path = resolve_write_path(path)?;
			let holds_others = self.write_denied.iter().any(|root| {
				*root != approved.scope
					&& lies_within(root, &approved.scope)
					&& !lies_within(&path, root)
			});
			approved.missing = holds_others.then_some(path);
		}
		if approved.missing.is_none() {
			let denied = match access {
				ApprovedPathAccess::Read => &self.read_denied,
				ApprovedPathAccess::Write => &self.write_denied,
			};
			let mut lifted = denied
				.iter()
				.filter(|root| {
					lies_within(root, &approved.scope) && !lies_within(&approved.scope, root)
				})
				.cloned()
				.collect::<Vec<_>>();
			lifted.sort_unstable();
			lifted.dedup_by(|path, above| path.starts_with(&*above));
			approved.lifted = lifted;
		}
		Ok(approved)
	}

	/// What to ask the user to approve after the removal of `path` was refused:
	/// of a link the entry alone, whatever it leads to.
	fn approval_of_removal(&self, path: &Path) -> io::Result<ApprovedPathScope> {
		match named_link(&policy_physical_spelling(path)?) {
			Some(link) => {
				let target = resolve_write_path(&link)?;
				self.approval_of_link(link, target, false)
			},
			None => self.approval(path, ApprovedPathAccess::Write),
		}
	}

	fn approval_of_link(
		&self,
		path: PathBuf,
		target: PathBuf,
		target_refused: bool,
	) -> io::Result<ApprovedPathScope> {
		if self.write_denied_below(&path) || self.write_denied_below(&on_disk(&path)) {
			return Err(io::Error::other("a denied location lies below the link"));
		}
		#[cfg(test)]
		pause::at("capture link");
		ApprovedPathScope::capture_link(ApprovedLink { path, target, target_refused })
	}

	/// Whether the physical `path` is approved, or lies under a writable root
	/// and outside every denied location.
	fn write_admitted_at(&self, path: &Path) -> bool {
		self
			.write_amendment
			.as_ref()
			.is_some_and(|scope| path.starts_with(scope))
			|| self.write_entries.iter().any(|entry| entry == path)
			|| (self.writable.iter().any(|root| path.starts_with(root))
				&& !self.write_denied_at(path)
				&& !self.write_denied_at(&on_disk(path)))
	}

	/// Opens `path` after admitting it. A refusal, and any failure of the
	/// confined open other than the two below (a link swapped in after admission
	/// fails `O_NOFOLLOW`), is a denial. A missing file stays the ordinary
	/// `NotFound`, and a name [`PathAccess::CreateNew`] finds taken stays
	/// `AlreadyExists`, so a caller can try another name.
	fn open(&self, path: &Path, request: OpenRequest) -> Result<fs::File, OpenError> {
		self.open_with(path, request, Waits::Yes)
	}

	fn open_without_waiting(
		&self,
		path: &Path,
		request: OpenRequest,
	) -> Result<fs::File, OpenError> {
		self.open_with(path, request, Waits::No)
	}
}

/// Whether the open of a named pipe waits until its other end is open too.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Waits {
	Yes,
	No,
}

impl FilePolicy {
	fn open_with(
		&self,
		path: &Path,
		request: OpenRequest,
		waits: Waits,
	) -> Result<fs::File, OpenError> {
		let access = request.access;
		let is_read = matches!(access, PathAccess::Read | PathAccess::ReadWrite);
		// Admission walks the path once and returns the physical path it judged;
		// that exact path is opened below from its root with `O_NOFOLLOW` on
		// every component, so the file read or written is the one admitted, and
		// a link swapped in after admission fails the open instead of
		// redirecting it. A write refuses any walk that followed a symlink.
		let opened_path = if access == PathAccess::Read {
			self.admit_read(path)?
		} else {
			let read = if is_read {
				Some(self.admit_read(path)?)
			} else {
				None
			};
			let (written, followed_link) = self.admit_write(path)?;
			if followed_link {
				let lexical = policy_lexical_path(path).map_err(|_| Self::denied(path, access))?;
				return Err(Self::denied(&lexical, access).into());
			}
			// Two walks of one link-free path agree unless it changed between them.
			if read.is_some_and(|read| read != written) {
				return Err(Self::denied(&written, access).into());
			}
			written
		};
		#[cfg(unix)]
		{
			let root = if opened_path == Path::new("/dev/null") {
				Some(Path::new("/"))
			} else if is_read && !self.read_restricted {
				Some(Path::new("/"))
			} else if is_read {
				self
					.read_amendment
					.as_deref()
					.filter(|root| opened_path.starts_with(root))
					.and_then(|root| root.is_file().then(|| root.parent()).unwrap_or(Some(root)))
					.or_else(|| {
						self
							.readable
							.iter()
							.find(|root| opened_path.starts_with(root))
							.map(PathBuf::as_path)
					})
			} else {
				self
					.write_amendment
					.as_deref()
					.filter(|root| opened_path.starts_with(root))
					.and_then(|root| root.is_file().then(|| root.parent()).unwrap_or(Some(root)))
					.or_else(|| {
						self
							.writable
							.iter()
							.find(|root| opened_path.starts_with(root))
							.map(PathBuf::as_path)
					})
					.or_else(|| {
						self
							.write_entries
							.iter()
							.find(|entry| **entry == opened_path)
							.and_then(|entry| entry.parent())
					})
			}
			.ok_or_else(|| Self::denied(&opened_path, access))?;
			// Judged before the open too: opening some devices has an effect.
			if self.hides_processes && names_refused_device(&opened_path) {
				return Err(Self::denied(&opened_path, access).into());
			}
			// Truncating at the open would empty a denied file before it is known.
			let truncate = access == PathAccess::Truncate;
			let request = if truncate {
				OpenRequest { access: PathAccess::Write, ..request }
			} else {
				request
			};
			let opened = open_beneath_root(root, &opened_path, request, waits).map_err(|error| {
				// The walk refuses a link in the way with another error.
				let nobody_reads = waits == Waits::No && error.raw_os_error() == Some(libc::ENXIO);
				if nobody_reads
					|| matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists)
				{
					OpenError::Io(error)
				} else {
					OpenError::Denied(Self::denied(&opened_path, access))
				}
			})?;
			// The walk follows no link below `root`, but the kernel resolves the
			// directories above it, and one of those can be swapped for a link into
			// procfs after admission. The descriptor says what was really opened.
			if self.hides_processes
				&& (is_process_file(&opened)
					|| opened
						.metadata()
						.map_or(true, |metadata| is_refused_device(&metadata)))
			{
				return Err(Self::denied(&opened_path, access).into());
			}
			let metadata = opened.metadata().map_err(OpenError::Io)?;
			if self.denies_object(&metadata, &opened_path, access) {
				return Err(Self::denied(&opened_path, access).into());
			}
			// A device or a pipe has nothing to truncate, and may refuse it.
			if truncate && metadata.is_file() {
				opened.set_len(0).map_err(OpenError::Io)?;
			}
			Ok(opened)
		}
		#[cfg(not(unix))]
		{
			let _ = waits;
			Err(Self::denied(path, access).into())
		}
	}
}

/// Whether `metadata` describes a character device a sandboxed command must not
/// get from the shell: any but the null, zero, full, random and urandom
/// devices, told by device number and not by name.
///
/// A terminal is the reason. Whoever holds a descriptor of one can have the
/// kernel signal processes outside the sandbox (`O_ASYNC` with `F_SETOWN` and
/// `F_SETSIG`), and can read and write what the user sees.
#[cfg(unix)]
fn is_refused_device(metadata: &fs::Metadata) -> bool {
	use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

	if !metadata.file_type().is_char_device() {
		return false;
	}
	let device = metadata.rdev();
	#[cfg(target_os = "linux")]
	{
		/// Memory devices: null, zero, full, random, urandom.
		const HARMLESS_MINORS: [u32; 5] = [3, 5, 7, 8, 9];

		!HARMLESS_MINORS
			.iter()
			.any(|minor| device == libc::makedev(1, *minor))
	}
	// Elsewhere the numbers are assigned at boot, so the system's own nodes, which
	// only root can replace, supply them.
	#[cfg(not(target_os = "linux"))]
	{
		!["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"]
			.iter()
			.any(|path| {
				fs::symlink_metadata(path)
					.is_ok_and(|known| known.file_type().is_char_device() && known.rdev() == device)
			})
	}
}

/// Whether the resolved `path` now names a device [`is_refused_device`]
/// refuses.
#[cfg(unix)]
fn names_refused_device(path: &Path) -> bool {
	fs::symlink_metadata(path).is_ok_and(|metadata| is_refused_device(&metadata))
}

/// See the Unix version; the policy opens nothing here.
#[cfg(not(unix))]
const fn names_refused_device(_path: &Path) -> bool {
	false
}

/// Whether approving `scope`, offered for a denial of `path`, would ask for the
/// files of a process: the denial names one, or the scope is all of `/proc`
/// (the nearest existing ancestor of a missing entry).
fn amendment_reaches_processes(path: &Path, scope: &Path) -> bool {
	names_process(path)
		|| names_process(scope)
		|| (cfg!(target_os = "linux") && scope == Path::new("/proc"))
}

fn is_runtime_baseline_path(path: &Path) -> bool {
	RUNTIME_READ_ROOTS
		.iter()
		.any(|root| path.starts_with(Path::new(root)))
}

/// The absolute, `..`-collapsed spelling the policy matches literally.
fn policy_lexical_path(path: &Path) -> io::Result<PathBuf> {
	Ok(system_link_targets(normalize_absolute(&std::path::absolute(path)?)?))
}

/// The absolute spelling a physical walk starts from: `..` is kept so the walk
/// applies it where the kernel does, after any link before it.
fn policy_physical_spelling(path: &Path) -> io::Result<PathBuf> {
	Ok(system_link_targets(std::path::absolute(path)?))
}

/// Replaces macOS's fixed `/tmp`, `/var` and `/etc` links with their targets,
/// so a path under them is not counted as crossing a symlink.
fn system_link_targets(path: PathBuf) -> PathBuf {
	#[cfg(target_os = "macos")]
	{
		for (logical, physical) in [
			(Path::new("/tmp"), Path::new("/private/tmp")),
			(Path::new("/var"), Path::new("/private/var")),
			(Path::new("/etc"), Path::new("/private/etc")),
		] {
			if path == logical {
				return physical.to_path_buf();
			}
			if let Ok(suffix) = path.strip_prefix(logical) {
				return physical.join(suffix);
			}
		}
	}
	path
}

/// Opens the physical directory `root` and follows no link, also not above it:
/// a directory there can lie in another writable root, such as `/tmp`, and be
/// swapped for a link after admission.
#[cfg(unix)]
fn open_root(root: &Path) -> io::Result<rustix::fd::OwnedFd> {
	use rustix::fs::{Mode, OFlags};

	#[cfg(any(target_os = "linux", target_os = "android"))]
	{
		// `O_PATH` needs no permission to list the directories above the root.
		let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
		let mut directory = rustix::fs::open("/", flags, Mode::empty())?;
		for component in root.components() {
			if let Component::Normal(name) = component {
				directory = rustix::fs::openat(&directory, name, flags, Mode::empty())?;
			}
		}
		Ok(directory)
	}
	#[cfg(not(any(target_os = "linux", target_os = "android")))]
	{
		// The kernel refuses this flag together with `O_NOFOLLOW`, which it
		// includes.
		#[cfg(target_vendor = "apple")]
		let no_link = OFlags::from_bits_retain(libc::O_NOFOLLOW_ANY.cast_unsigned());
		#[cfg(not(target_vendor = "apple"))]
		let no_link = OFlags::NOFOLLOW;
		let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | no_link;
		Ok(rustix::fs::open(root, flags, Mode::empty())?)
	}
}

#[cfg(unix)]
fn open_beneath_root(
	root: &Path,
	path: &Path,
	request: OpenRequest,
	waits: Waits,
) -> io::Result<fs::File> {
	use std::{
		ffi::CString,
		os::{
			fd::{FromRawFd as _, IntoRawFd as _},
			unix::ffi::OsStrExt as _,
		},
	};

	let access = request.access;
	let relative = path.strip_prefix(root).map_err(|_| {
		io::Error::new(io::ErrorKind::PermissionDenied, "path escapes authorized root")
	})?;
	#[cfg(test)]
	pause::at("open root");
	// Search permission is enough to pass a directory, as in `open_root`.
	#[cfg(any(target_os = "linux", target_os = "android"))]
	let step = libc::O_PATH;
	#[cfg(not(any(target_os = "linux", target_os = "android")))]
	let step = libc::O_RDONLY;
	let mut fd = open_root(root)?.into_raw_fd();
	let components = relative.components().collect::<Vec<_>>();
	for component in &components[..components.len().saturating_sub(1)] {
		let Component::Normal(name) = component else {
			unsafe { libc::close(fd) };
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid relative path"));
		};
		let name = CString::new(name.as_bytes())
			.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
		#[cfg(test)]
		pause::at("open directory");
		// SAFETY: `fd` is owned here and the component string is NUL terminated.
		let next = unsafe {
			libc::openat(
				fd,
				name.as_ptr(),
				step | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
			)
		};
		unsafe { libc::close(fd) };
		if next < 0 {
			return Err(io::Error::last_os_error());
		}
		fd = next;
	}
	let final_name = relative
		.file_name()
		.unwrap_or_else(|| std::ffi::OsStr::new("."));
	let final_name = CString::new(final_name.as_bytes())
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
	let flags = match access {
		PathAccess::Read => libc::O_RDONLY,
		PathAccess::CreateNew => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
		PathAccess::Truncate => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
		PathAccess::Append => libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
		PathAccess::ReadWrite => libc::O_RDWR | libc::O_CREAT,
		PathAccess::Write => libc::O_WRONLY | libc::O_CREAT,
	} | match waits {
		Waits::Yes => 0,
		Waits::No => libc::O_NONBLOCK,
	};
	#[cfg(test)]
	pause::at("open file");
	let open = |extra: libc::c_int| {
		// SAFETY: `fd` is owned here and the final component string is NUL terminated.
		let opened = unsafe {
			libc::openat(
				fd,
				final_name.as_ptr(),
				// `O_NOCTTY`: a terminal must never become this process's own.
				flags | extra | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NOCTTY,
				request.create_mode as libc::mode_t as libc::c_uint,
			)
		};
		if opened < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `opened` is a freshly opened descriptor whose ownership transfers to
		// File.
		Ok(unsafe { fs::File::from_raw_fd(opened) })
	};
	let narrowed =
		access != PathAccess::Read && omp_shell::process_umask_narrows(request.create_mode);
	// Only an exclusive open tells that the file is new and ours.
	let opened = match narrowed.then(|| open(libc::O_EXCL)) {
		Some(Ok(file)) => {
			omp_shell::widen_new_file_at(&file, fd, request.create_mode);
			Ok(file)
		},
		Some(Err(error)) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
		Some(Err(_)) | None => open(0),
	};
	unsafe { libc::close(fd) };
	opened
}

/// The kernel network mode `settings` name, before any consumer or
/// provenance rule: what a policy-only test compiles.
#[cfg(test)]
const fn requested_network_mode(settings: &SandboxSettings) -> NetworkMode {
	match settings.network_mode {
		SandboxNetworkMode::Disabled => NetworkMode::Disabled,
		SandboxNetworkMode::Open => NetworkMode::Enabled,
		SandboxNetworkMode::Scoped => NetworkMode::Outbound,
	}
}

#[cfg(test)]
fn policy_parts(
	settings: &SandboxSettings,
	workspace_root: &Path,
	write: WriteMode,
	proxy: Option<&ScopedProxy>,
	amendment: Option<&SandboxDenialFact>,
) -> Result<PolicyParts, SandboxError> {
	policy_parts_with_approved_scope(
		settings,
		workspace_root,
		write,
		requested_network_mode(settings),
		proxy,
		amendment,
		None,
	)
}

/// Refuses a granted directory that is gone or that a link now leads
/// elsewhere: the user approved the directory, not the name.
fn verify_grant(grant: &SandboxGrant) -> Result<(), SandboxError> {
	if let Some(git) = &grant.git {
		git.verify()
			.map_err(|(path, source)| SandboxError::Canonicalize { path, source })?;
	}
	for path in &grant.write {
		let refuse = |source| SandboxError::Canonicalize { path: path.clone(), source };
		if fs::canonicalize(path).map_err(refuse)? != *path || !path.is_dir() {
			return Err(refuse(io::Error::other(
				"the granted directory is not the one that was approved any more",
			)));
		}
	}
	Ok(())
}

fn policy_parts_with_approved_scope(
	settings: &SandboxSettings,
	workspace_root: &Path,
	write: WriteMode,
	network: NetworkMode,
	proxy: Option<&ScopedProxy>,
	_amendment: Option<&SandboxDenialFact>,
	approved_scope: Option<&ApprovedPathScope>,
) -> Result<PolicyParts, SandboxError> {
	if let Some(scope) = approved_scope {
		scope
			.verify()
			.map_err(|source| SandboxError::Canonicalize {
				path: scope.display_scope.clone(),
				source,
			})?;
	}
	#[cfg(test)]
	pause::at("grant scope");
	let mut spec = SandboxSpec::new(OsString::new());
	spec
		.set_write(write)
		.set_network(network)
		.set_degradation(DegradationPolicy::Reject);
	// Validated here rather than at the call site: `ResourceLimits::new`
	// rejects a nonfinite or negative core count, and a ceiling that cannot be
	// represented must fail loudly instead of silently running unlimited.
	spec.set_resource_limits(ResourceLimits::new(
		Some(settings.cpu_cores),
		u64::try_from(settings.memory_bytes).ok(),
		Some(settings.pids),
	)?);
	// Seatbelt's deny-default profile still permits the baseline POSIX IPC and
	// DNS Unix sockets required by ordinary commands, so it cannot claim full
	// `ipc.restrict`. Everything else missing keeps rejecting compilation.
	spec.tolerate_missing(Capability::IpcRestrict);
	for path in &settings.allow_unix_sockets {
		spec.allow_unix_socket(path.as_str())?;
	}

	match settings.env_inherit {
		EnvironmentInheritance::All => {},
		EnvironmentInheritance::Core => {
			spec.set_env_core(true);
		},
		EnvironmentInheritance::None => {
			spec.set_environment(EnvironmentSource::Exact(Vec::new()));
		},
	}
	for pattern in &settings.env_include_only {
		spec.allow_env(pattern.as_str())?;
	}
	for pattern in &settings.env_deny {
		spec.deny_env(pattern.as_str())?;
	}
	for (name, value) in &settings.env_set {
		spec.env_set(name.as_str(), value.as_str());
	}
	if let Some(proxy) = proxy {
		#[cfg(target_os = "linux")]
		spec.set_proxy_endpoint(proxy.port(), Some(proxy.socket()))?;
		#[cfg(not(target_os = "linux"))]
		spec.set_proxy_endpoint(proxy.port(), None)?;
		let http_proxy = format!("http://127.0.0.1:{}", proxy.port());
		let socks_proxy = format!("socks5h://127.0.0.1:{}", proxy.port());
		for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
			spec.env_set(name, &http_proxy);
		}
		for name in ["ALL_PROXY", "all_proxy"] {
			spec.env_set(name, &socks_proxy);
		}
	}
	for pattern in &settings.read_deny_globs {
		return Err(SandboxError::UnsupportedReadDenyGlob { pattern: pattern.clone() });
	}

	let mut readable = Vec::new();
	let mut read_denied = Vec::new();
	let mut inactive_roots = Vec::new();
	if settings.read_mode != ReadMode::Host {
		spec.allow_read(workspace_root)?;
		push_unique(
			&mut readable,
			fs::canonicalize(workspace_root).map_err(|source| SandboxError::Canonicalize {
				path: workspace_root.to_path_buf(),
				source,
			})?,
		);
		for root in RUNTIME_READ_ROOTS {
			let root = Path::new(root);
			if !root.exists() {
				continue;
			}
			spec.allow_read(root)?;
			push_unique(
				&mut readable,
				fs::canonicalize(root)
					.map_err(|source| SandboxError::Canonicalize { path: root.to_path_buf(), source })?,
			);
		}
		if settings.read_mode == ReadMode::Scoped {
			for configured in &settings.readable_roots {
				let root = PathBuf::from(configured.as_str());
				if !root.exists() {
					push_unique(&mut inactive_roots, root);
					continue;
				}
				spec.allow_read(&root)?;
				push_unique(
					&mut readable,
					fs::canonicalize(&root)
						.map_err(|source| SandboxError::Canonicalize { path: root.clone(), source })?,
				);
			}
		}
	}
	for path in &settings.read_deny {
		record_read_deny(&mut spec, &mut read_denied, Path::new(path.as_str()))?;
	}
	// What the user chose, apart from omp's own rules.
	let mut by_user = read_denied.clone();
	// The credential store files are denied to reads as well as writes, under
	// both their literal and resolved spellings, whether or not they exist yet.
	// A command that could read the key could open every stored credential, so
	// this is not a user setting: it follows the owner-protected set, wherever
	// the data directory lies, and applies whenever the sandbox is on. The
	// directory of the ADW runs, with the evidence stores, is denied likewise.
	for path in settings
		.protected_write_paths
		.iter()
		.filter(|path| is_read_protected_path(path))
	{
		if !path.is_absolute() {
			return Err(SandboxError::InvalidDenyPath { path: path.clone() });
		}
		record_read_deny(&mut spec, &mut read_denied, path)?;
		spec.default_deny(path)?;
	}

	// The approval of a missing path makes its scope one more writable root and
	// lifts only the denials the path lies in. An override would lift all others
	// below the scope with them.
	let missing = approved_scope
		.filter(|_| settings.mode == ExecSandboxMode::WorkspaceWrite)
		.and_then(|scope| Some((scope.scope.as_path(), scope.missing.as_deref()?)));
	let lifted = |location: &Path| {
		missing.is_some_and(|(_, path)| {
			lies_within(path, location)
				|| resolve_write_path(location).is_ok_and(|location| lies_within(path, &location))
		})
	};

	let mut writable = Vec::new();
	let mut denied = Vec::new();
	if settings.mode == ExecSandboxMode::WorkspaceWrite {
		let mut configured =
			Vec::with_capacity(3 + settings.writable_roots.len() + settings.grant.write.len());
		if !settings.grant_writes_only {
			configured.push((workspace_root.to_path_buf(), true));
			configured.extend(
				settings
					.writable_roots
					.iter()
					.map(|root| (PathBuf::from(root.as_str()), true)),
			);
			if !settings.exclude_tmpdir {
				configured.push((std::env::temp_dir(), false));
			}
			if !settings.exclude_slash_tmp {
				configured.push((PathBuf::from("/tmp"), false));
			}
		}
		verify_grant(&settings.grant)?;
		configured.extend(settings.grant.write.iter().map(|root| (root.clone(), true)));
		let git = settings.grant.git.as_ref();
		configured.extend(
			git.iter()
				.flat_map(|git| git.open())
				.map(|path| (path.clone(), false)),
		);

		let mut roots = Vec::with_capacity(configured.len());
		for (root, protect_carve_outs) in configured {
			if root != workspace_root && !root.exists() {
				push_unique(&mut inactive_roots, root);
				continue;
			}
			let canonical_root = resolve_write_path(&root)
				.map_err(|source| SandboxError::Canonicalize { path: root.clone(), source })?;
			spec.allow_write(&root)?;
			push_unique(&mut writable, canonical_root.clone());
			roots.push((root, canonical_root, protect_carve_outs));
		}
		if let Some((scope, _)) = missing
			&& !writable.iter().any(|root| scope.starts_with(root))
		{
			spec.allow_approved_write(scope)?;
			push_unique(&mut writable, scope.to_path_buf());
		}
		// Every root is now known before a carve-out is classified. A gitdir
		// target under a later root therefore remains protected.
		for (logical_root, canonical_root, protect_carve_outs) in roots {
			if !protect_carve_outs {
				continue;
			}
			for name in CARVE_OUTS {
				for carve_out in
					carve_out_paths(&logical_root, &canonical_root, name).map_err(|source| {
						SandboxError::Canonicalize { path: logical_root.join(name), source }
					})? {
					// What a phase may commit in has closed entries of its own.
					let opened = git.is_some_and(|git| {
						resolve_write_path(&carve_out).is_ok_and(|path| git.open().contains(&path))
					});
					if !opened && !lifted(&carve_out) {
						spec.default_deny(&carve_out)?;
						record_write_deny(&mut spec, &writable, &mut denied, write, carve_out)?;
					}
				}
			}
		}
	}
	for closed in settings.grant.git.iter().flat_map(|git| git.closed()) {
		spec.default_deny(closed)?;
		record_write_deny(&mut spec, &writable, &mut denied, write, closed.clone())?;
	}
	if settings.mode == ExecSandboxMode::Off && write == WriteMode::Scoped {
		spec.allow_write(Path::new("/"))?;
		writable.push(PathBuf::from("/"));
	}
	// The owner-protected locations are absolute by contract and denied under
	// both their literal and resolved spellings wherever a sandbox spec is built
	// and enforced; a location that does not exist yet is denied by spelling,
	// like a missing carve-out.
	for path in &settings.protected_write_paths {
		if !path.is_absolute() {
			return Err(SandboxError::InvalidDenyPath { path: path.clone() });
		}
		let literal = normalize_absolute(path)
			.map_err(|source| SandboxError::Canonicalize { path: path.clone(), source })?;
		let resolved = resolve_write_path(path)
			.map_err(|source| SandboxError::Canonicalize { path: literal.clone(), source })?;
		// A location that contains a writable root cannot be denied without denying
		// that root itself, which would refuse in-process writes the session needs.
		// Admission already withholds CONTROL grants for it
		// (`ProtectedLocationError::ContainsWritable`), so nothing relies on this
		// deny. The exception holds only while the protected path is itself outside
		// every writable root: when it lies in scope, descendants it does not
		// share with a nested root would otherwise stay writable, so the deny stays.
		let contains_writable_root = |location: &Path| {
			writable
				.iter()
				.any(|root| root.as_path() != location && root.starts_with(location))
		};
		if (contains_writable_root(&literal) || contains_writable_root(&resolved))
			&& !in_write_scope(&writable, &literal)
			&& !in_write_scope(&writable, &resolved)
		{
			continue;
		}
		spec.default_deny(path)?;
		record_write_deny(&mut spec, &writable, &mut denied, write, literal)?;
		record_write_deny(&mut spec, &writable, &mut denied, write, resolved)?;
	}
	let mut write_denied = Vec::new();
	for path in &settings.write_deny {
		let absolute = std::path::absolute(path.as_str()).map_err(|source| {
			SandboxError::Canonicalize { path: PathBuf::from(path.as_str()), source }
		})?;
		if lifted(&absolute) {
			continue;
		}
		let literal = normalize_absolute(&absolute).map_err(|source| SandboxError::Canonicalize {
			path: PathBuf::from(path.as_str()),
			source,
		})?;
		let resolved = resolve_write_path(&absolute)
			.map_err(|source| SandboxError::Canonicalize { path: literal.clone(), source })?;
		record_write_deny(&mut spec, &writable, &mut write_denied, write, literal)?;
		record_write_deny(&mut spec, &writable, &mut write_denied, write, resolved)?;
	}
	for path in write_denied {
		push_unique(&mut by_user, path.clone());
		push_unique(&mut denied, path);
	}

	let read_amendment = approved_scope
		.filter(|scope| scope.access == ApprovedPathAccess::Read)
		.map(|scope| scope.scope.clone());
	let write_amendment = approved_scope
		.filter(|scope| scope.access == ApprovedPathAccess::Write)
		.filter(|_| missing.is_none())
		.and_then(ApprovedPathScope::tree)
		.map(Path::to_path_buf);
	let write_entries = approved_scope
		.iter()
		.flat_map(|scope| scope.entries())
		.map(Path::to_path_buf)
		.collect::<Vec<_>>();
	if let Some(path) = read_amendment.as_ref() {
		spec.allow_read_override(path)?;
	}
	if let Some(path) = write_amendment.as_ref() {
		spec.allow_write_override(path)?;
	}
	// The kernel policy opens whole trees and follows links, so of the single
	// entries it can admit only an existing file: the target of an approved link,
	// which is the scope then.
	if let Some(scope) = approved_scope
		&& scope.link.as_ref().is_some_and(|link| link.target_refused)
		&& fs::symlink_metadata(&scope.scope).is_ok_and(|entry| entry.is_file())
	{
		spec.allow_write_override(&scope.scope)?;
	}
	// The spec granted the approved paths only as they are spelled. What is there
	// now must also still be what was approved.
	if let Some(scope) = approved_scope {
		scope
			.verify()
			.map_err(|source| SandboxError::Canonicalize {
				path: scope.display_scope.clone(),
				source,
			})?;
	}

	// The spec resolved the granted directories itself. What it found must be
	// what the user saw.
	verify_grant(&settings.grant)?;

	// The rules above name paths, and so does the kernel. Another name that a
	// denied file has gets a rule of its own.
	#[cfg(unix)]
	let names = {
		let roots = if settings.mode == ExecSandboxMode::WorkspaceWrite {
			writable.as_slice()
		} else {
			&[]
		};
		let search = roots
			.iter()
			.map(PathBuf::as_path)
			.chain([workspace_root])
			.collect::<Vec<_>>();
		let rules = NamedRules {
			names: objects::names(&read_denied, &denied, &by_user, &search),
			search: search.iter().map(|root| root.to_path_buf()).collect(),
			spec: Arc::new(spec),
			read_denied: read_denied.into(),
			denied: denied.into(),
			by_user: by_user.into(),
			writable: writable.as_slice().into(),
			write,
		};
		(spec, read_denied, denied) = rules.apply()?;
		rules
	};

	let roots_label = if writable.is_empty() {
		Str::new_static("no roots")
	} else {
		let mut label = StrMut::new("");
		for (index, root) in writable.iter().enumerate() {
			if index != 0 {
				label.push_str(", ");
			}
			label.push_str(root.to_string_lossy().as_ref());
		}
		label.freeze()
	};
	Ok(PolicyParts {
		spec,
		file_policy: FilePolicy {
			writable: writable.into(),
			write_denied: denied.into(),
			readable: readable.into(),
			read_denied: read_denied.into(),
			read_restricted: settings.read_mode != ReadMode::Host,
			// `ExecSandbox::compile_amended` sets it once a launcher exists.
			hides_processes: false,
			read_amendment,
			write_amendment,
			write_entries: write_entries.into(),
			#[cfg(unix)]
			names: Some(names.names.clone()),
			#[cfg(unix)]
			linked: Arc::default(),
		},
		roots_label,
		inactive_roots: inactive_roots.into(),
		#[cfg(unix)]
		names,
		#[cfg(test)]
		spec_snapshot: {
			let mut snapshot = StrMut::new("network=");
			snapshot.push_str(<&'static str>::from(network));
			snapshot.push_str(";write=");
			snapshot.push_str(<&'static str>::from(write));
			snapshot.push_str(";tmpdir=");
			snapshot.push_str(if settings.exclude_tmpdir {
				"exclude"
			} else {
				"allow"
			});
			snapshot.push_str(";slash_tmp=");
			snapshot.push_str(if settings.exclude_slash_tmp {
				"exclude"
			} else {
				"allow"
			});
			snapshot.push_str(";env_deny=");
			for pattern in &settings.env_deny {
				snapshot.push_str(pattern.as_str());
				snapshot.push_str(",");
			}
			snapshot.freeze()
		},
	})
}

/// Whether no entry on the physical `path` is a link now.
fn leads_to_itself(path: &Path) -> io::Result<bool> {
	Ok(resolve_write_path(path)? == path)
}

fn nearest_existing_scope(path: &Path) -> io::Result<PathBuf> {
	let mut candidate = normalize_absolute(path)?;
	loop {
		match fs::canonicalize(&candidate) {
			Ok(path) => return normalize_absolute(&path),
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				if !candidate.pop() {
					return Err(error);
				}
			},
			Err(error) => return Err(error),
		}
	}
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
	if !paths.contains(&path) {
		paths.push(path);
	}
}

/// Denies reads of `path` in the spec and in the in-process path policy, under
/// both its normalized and its resolved spelling, so a link aimed at it stays
/// refused. The path need not exist yet.
fn record_read_deny(
	spec: &mut SandboxSpec,
	read_denied: &mut Vec<PathBuf>,
	path: &Path,
) -> Result<(), SandboxError> {
	spec.deny_read(path)?;
	let absolute = std::path::absolute(path)
		.map_err(|source| SandboxError::Canonicalize { path: path.to_path_buf(), source })?;
	push_unique(
		read_denied,
		normalize_absolute(&absolute)
			.map_err(|source| SandboxError::Canonicalize { path: absolute.clone(), source })?,
	);
	let resolved = resolve_write_path(&absolute)
		.map_err(|source| SandboxError::Canonicalize { path: absolute, source })?;
	push_unique(read_denied, on_disk(&resolved).into_owned());
	push_unique(read_denied, resolved);
	Ok(())
}

/// The locations whose rules in `settings` go by name, for the file tools:
/// these run outside the sandbox and must not rename an entry out of its rule.
/// First those that must not be read, then those that only must not be written.
pub(crate) fn named_locations(
	settings: &SandboxSettings,
	workspace_root: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
	let read = settings
		.read_deny
		.iter()
		.map(|path| PathBuf::from(path.as_str()))
		.chain(
			settings
				.protected_write_paths
				.iter()
				.filter(|path| is_read_protected_path(path))
				.cloned(),
		)
		.collect();
	let mut write = settings.protected_write_paths.clone();
	if settings.mode == ExecSandboxMode::WorkspaceWrite {
		write.extend(
			settings
				.write_deny
				.iter()
				.map(|path| PathBuf::from(path.as_str())),
		);
		let roots = settings
			.writable_roots
			.iter()
			.map(|root| Path::new(root.as_str()))
			.chain(settings.grant.write.iter().map(PathBuf::as_path))
			.chain([workspace_root]);
		write.extend(roots.flat_map(|root| CARVE_OUTS.map(|name| root.join(name))));
		write.extend(
			settings
				.grant
				.git
				.iter()
				.flat_map(|git| git.closed().iter().cloned()),
		);
	}
	(read, write)
}

/// Whether approving `scope`, offered for a denial of `path`, would open an
/// owner-protected location: the denial names one, or the scope contains one.
///
/// A write approval is judged against every protected location. A read
/// approval is judged against the credential store files only, because the
/// other protected locations are readable by default. When the denied path
/// cannot be spelled, a host that protects anything refuses the amendment.
fn amendment_reaches_owner_protected(
	settings: &SandboxSettings,
	path: &Path,
	scope: &Path,
	access: ApprovedPathAccess,
	say: &dyn Fn(Str),
) -> bool {
	fn spellings(location: &Path) -> Vec<PathBuf> {
		let mut found = Vec::new();
		if let Ok(absolute) = std::path::absolute(location) {
			if let Ok(literal) = normalize_absolute(&absolute) {
				found.push(literal);
			}
			if let Ok(resolved) = resolve_write_path(&absolute) {
				found.push(on_disk(&resolved).into_owned());
				found.push(resolved);
			}
		}
		found
	}

	let named = spellings(path);
	let mut protected = settings
		.protected_write_paths
		.iter()
		.filter(|location| access == ApprovedPathAccess::Write || is_read_protected_path(location))
		.peekable();
	if protected.peek().is_none() {
		return false;
	}
	if named.is_empty() {
		return true;
	}
	let protected = protected
		.flat_map(|location| spellings(location))
		.collect::<Vec<_>>();
	// The scope can hold another name of a protected file. A link is approved as
	// the entry it is.
	#[cfg(unix)]
	if !fs::symlink_metadata(scope).is_ok_and(|entry| entry.is_symlink()) {
		let under = objects::names_under(&protected, scope);
		if let Some(missed) = under.missed {
			say(missed);
		}
		if under.held {
			return true;
		}
	}
	#[cfg(not(unix))]
	let _ = say;
	protected.into_iter().any(|location| {
		lies_within(&location, scope)
			|| lies_within(&location, &on_disk(scope))
			|| named.iter().any(|named| lies_within(named, &location))
	})
}

fn record_write_deny(
	spec: &mut SandboxSpec,
	writable: &[PathBuf],
	denied: &mut Vec<PathBuf>,
	write: WriteMode,
	path: PathBuf,
) -> Result<(), SandboxError> {
	let logical = policy_lexical_path(&path)
		.map_err(|source| SandboxError::Canonicalize { path: path.clone(), source })?;
	let resolved = resolve_write_path(&logical)
		.map_err(|source| SandboxError::Canonicalize { path: logical.clone(), source })?;
	// Preserve an in-scope logical symlink even when its target escapes. The
	// backend must reject or protect the directory entry itself before mounts.
	let logical_in_scope = in_write_scope(writable, &logical);
	let resolved_in_scope = in_write_scope(writable, &resolved);
	if logical_in_scope && !resolved_in_scope {
		spec.deny_write_lexical(&logical)?;
	} else if write == WriteMode::Overlay || logical_in_scope || resolved_in_scope {
		spec.deny_write(&logical)?;
	}
	push_unique(denied, logical);
	push_unique(denied, on_disk(&resolved).into_owned());
	push_unique(denied, resolved);
	Ok(())
}

fn carve_out_paths(root: &Path, resolved_root: &Path, name: &str) -> io::Result<Vec<PathBuf>> {
	let mut paths = Vec::with_capacity(4);
	let absolute = std::path::absolute(root.join(name))?;
	let literal = normalize_absolute(&absolute)?;
	let canonical_entry = normalize_absolute(&resolved_root.join(name))?;
	let resolved = resolve_write_path(&absolute)?;
	push_unique(&mut paths, literal);
	push_unique(&mut paths, canonical_entry);
	push_unique(&mut paths, resolved.clone());

	for candidate in paths.clone() {
		let metadata = match fs::metadata(&candidate) {
			Ok(metadata) => metadata,
			Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
			Err(error) => return Err(error),
		};
		if !metadata.is_file() {
			continue;
		}
		let contents = fs::read_to_string(&candidate)?;
		let Some(gitdir) = contents
			.lines()
			.next()
			.and_then(|line| line.strip_prefix("gitdir: "))
			.map(str::trim)
			.filter(|path| !path.is_empty())
		else {
			continue;
		};
		let target = Path::new(gitdir);
		let target = if target.is_absolute() {
			target.to_path_buf()
		} else {
			candidate.parent().unwrap_or(resolved_root).join(target)
		};
		let absolute_target = std::path::absolute(target)?;
		let literal_target = normalize_absolute(&absolute_target)?;
		let resolved_target = resolve_write_path(&absolute_target)?;
		push_unique(&mut paths, literal_target);
		push_unique(&mut paths, resolved_target);
	}
	Ok(paths)
}

/// Classifies a failed compile as a platform limit or a refused policy.
pub(crate) fn classify_unavailable(error: &SandboxError) -> SandboxUnavailable {
	match error {
		SandboxError::UnsupportedHost { .. } => SandboxUnavailable::UnsupportedHost,
		SandboxError::BackendUnavailable { .. } => SandboxUnavailable::BackendUnavailable,
		_ => SandboxUnavailable::PolicyRejected,
	}
}

/// Whether commands may still run, unsandboxed and under approval.
///
/// A refused policy is a configuration fault that keeps failing closed.
pub(crate) const fn runs_unsandboxed(cause: SandboxUnavailable) -> bool {
	!matches!(cause, SandboxUnavailable::PolicyRejected)
}

/// Constructs the sandbox `settings` ask for, once, and reports what applies.
///
/// Only a constructed filesystem sandbox is [`SandboxState::Active`]; a
/// network- or environment-only wrapper keeps the host filesystem view and is
/// not confinement.
pub(crate) fn probe(settings: &SandboxSettings, workspace_root: &Path) -> SandboxState {
	if settings.mode == ExecSandboxMode::Off {
		return SandboxState::Off;
	}
	match ExecSandbox::compile(settings, workspace_root, true, SandboxConsumer::Probe) {
		Ok(Some(_)) => SandboxState::Active,
		Ok(None) => SandboxState::Off,
		Err(error) => SandboxState::Unavailable { cause: classify_unavailable(&error) },
	}
}

/// Resolves the network one native compile applies.
///
/// Under `scoped`, a session starts its broker (a network amendment starts a
/// one-shot broker that also allows the approved endpoint), a tokenless child
/// gets a disabled network, and a probe compiles the scoped profile without a
/// broker. When the session broker cannot start under the shipped default,
/// the network falls back to disabled rather than failing every command; a
/// sandbox the user configured, or an approved amendment, fails instead.
fn resolve_network(
	settings: &SandboxSettings,
	requested: NetworkConfinement,
	source: NetworkSource,
	amendment: Option<&SandboxDenialFact>,
) -> io::Result<ResolvedNetwork> {
	let consumer = match source {
		NetworkSource::Reuse { confinement, proxy } => {
			return Ok(match (confinement, proxy) {
				(NetworkConfinement::Scoped, Some(proxy)) => ResolvedNetwork::scoped(Some(proxy)),
				// A scoped session always owns its broker; without one, fail closed.
				(NetworkConfinement::Scoped | NetworkConfinement::Disabled, _) => {
					ResolvedNetwork::disabled(false)
				},
				(NetworkConfinement::Unconfined, _) => ResolvedNetwork::unconfined(),
			});
		},
		NetworkSource::Fresh(consumer) => consumer,
	};
	match (requested, consumer) {
		(NetworkConfinement::Unconfined, _) => Ok(ResolvedNetwork::unconfined()),
		(NetworkConfinement::Disabled, _)
		| (NetworkConfinement::Scoped, SandboxConsumer::Child | SandboxConsumer::Detached) => {
			Ok(ResolvedNetwork::disabled(false))
		},
		(NetworkConfinement::Scoped, SandboxConsumer::Probe) => Ok(ResolvedNetwork::scoped(None)),
		(NetworkConfinement::Scoped, SandboxConsumer::Session) => {
			let approved = match amendment {
				Some(SandboxDenialFact::Network { host, port }) => Some((host, *port)),
				_ => None,
			};
			match start_broker(settings, approved) {
				Ok(proxy) => Ok(ResolvedNetwork::scoped(Some(Arc::new(proxy)))),
				Err(source) if approved.is_none() && !settings.explicit => {
					tracing::warn!(
						%source,
						"scoped egress broker unavailable; commands run with the network disabled"
					);
					Ok(ResolvedNetwork::disabled(true))
				},
				Err(source) => Err(source),
			}
		},
	}
}

/// Starts a session egress broker, or a one-shot broker that also allows one
/// approved endpoint.
fn start_broker(
	settings: &SandboxSettings,
	approved: Option<(&Str, u16)>,
) -> io::Result<ScopedProxy> {
	#[cfg(test)]
	if tests::BROKER_START_FAILS.with(std::cell::Cell::get) {
		return Err(io::Error::other("injected broker start failure"));
	}
	match approved {
		Some(approved) => ScopedProxy::start_with_amendment(settings, Some(approved)),
		None => ScopedProxy::start(settings),
	}
}

fn capability_failure(error: &SandboxError) -> bool {
	matches!(
		error,
		SandboxError::BackendCapabilities { .. } | SandboxError::NoBackendCapabilities { .. }
	)
}

fn resolve_write_path(path: &Path) -> io::Result<PathBuf> {
	resolve_physical_path(path, |_, _| {})
}

/// The physical place of the symlink that `path` itself names, if it names one:
/// the links above the last name are followed, that one is not.
fn named_link(path: &Path) -> Option<PathBuf> {
	let link = resolve_write_path(path.parent()?)
		.ok()?
		.join(path.file_name()?);
	fs::symlink_metadata(&link)
		.is_ok_and(|entry| entry.file_type().is_symlink())
		.then_some(link)
}

/// Whether `path` ends in a slash or `/.`, so that it names the directory a
/// link leads to and not the link.
fn names_directory(path: &Path) -> bool {
	let path = path.as_os_str().as_encoded_bytes();
	path.ends_with(b"/") || path.ends_with(b"/.")
}

/// Whether `location` lies under a writable root by any name the volume takes
/// for it. Used only to keep denials: one that is wrongly thought out of scope
/// never reaches the kernel policy.
fn in_write_scope(writable: &[PathBuf], location: &Path) -> bool {
	let stored = on_disk(location);
	writable
		.iter()
		.any(|root| lies_within(location, root) || lies_within(&stored, &on_disk(root)))
}

/// Resolves `path` physically: each symlink is followed where it stands and a
/// later `..` leaves the directory the walk is in, as the kernel does. Missing
/// components are kept as spelled, so a path still to be created resolves.
///
/// `visit` sees every entry the walk examines, with whether it is a symlink the
/// walk then follows.
fn resolve_physical_path(path: &Path, mut visit: impl FnMut(&Path, bool)) -> io::Result<PathBuf> {
	let mut pending = std::path::absolute(path)?;
	for _ in 0..40 {
		let mut components = pending.components().collect::<VecDeque<_>>();
		let mut resolved = PathBuf::new();
		let mut followed_symlink = false;
		while let Some(component) = components.pop_front() {
			match component {
				Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
				Component::RootDir => resolved.push(component.as_os_str()),
				Component::CurDir => {},
				Component::ParentDir => {
					// The root is its own parent: `pop` leaves it.
					resolved.pop();
				},
				Component::Normal(name) => {
					let candidate = resolved.join(name);
					let metadata = fs::symlink_metadata(&candidate);
					visit(
						&candidate,
						metadata
							.as_ref()
							.is_ok_and(|metadata| metadata.file_type().is_symlink()),
					);
					match metadata {
						Ok(metadata) if metadata.file_type().is_symlink() => {
							let target = fs::read_link(&candidate)?;
							let mut redirected = if target.is_absolute() {
								target
							} else {
								resolved.join(target)
							};
							for remaining in components {
								redirected.push(remaining.as_os_str());
							}
							pending = redirected;
							followed_symlink = true;
							break;
						},
						Ok(_) => resolved = candidate,
						Err(error) if error.kind() == io::ErrorKind::NotFound => {
							resolved = candidate;
						},
						Err(error) => return Err(error),
					}
				},
			}
		}
		if !followed_symlink {
			return normalize_absolute(&resolved);
		}
	}
	Err(io::Error::other("too many symbolic links in write path"))
}

fn normalize_absolute(path: &Path) -> io::Result<PathBuf> {
	let mut normalized = PathBuf::new();
	for component in path.components() {
		match component {
			Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
			Component::RootDir => normalized.push(component.as_os_str()),
			Component::CurDir => {},
			Component::ParentDir => {
				// The root is its own parent: `pop` leaves it. A relative path has
				// no such end.
				if !normalized.pop() && !normalized.has_root() {
					return Err(io::Error::new(
						io::ErrorKind::InvalidInput,
						"path leads above its start",
					));
				}
			},
			Component::Normal(name) => normalized.push(name),
		}
	}
	Ok(normalized)
}

/// Builds a Homebrew-shaped prefix under `root` for symlinked-toolchain tests.
///
/// `Cellar/tool/1.0/bin/tool` is an executable script printing its arguments;
/// `bin/tool` links to it and `opt/tool` links to its keg, both relatively.
#[cfg(all(test, unix))]
pub(crate) fn homebrew_shaped_prefix(root: &Path) -> PathBuf {
	use std::os::unix::fs::{PermissionsExt as _, symlink};

	let prefix = root.join("prefix");
	let keg = prefix.join("Cellar/tool/1.0");
	fs::create_dir_all(keg.join("bin")).expect("keg bin");
	fs::create_dir_all(prefix.join("bin")).expect("prefix bin");
	fs::create_dir_all(prefix.join("opt")).expect("prefix opt");
	let tool = keg.join("bin/tool");
	fs::write(&tool, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n").expect("tool script");
	fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("tool mode");
	symlink("../Cellar/tool/1.0/bin/tool", prefix.join("bin/tool")).expect("bin link");
	symlink("../Cellar/tool/1.0", prefix.join("opt/tool")).expect("opt link");
	prefix
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod hard_link_tests;
#[cfg(all(test, target_os = "linux"))]
mod named_pipe_tests;
#[cfg(all(test, target_os = "linux"))]
mod nested_sandbox_tests;
#[cfg(all(test, unix))]
mod path_property_tests;
#[cfg(all(test, unix))]
mod path_swap_tests;
#[cfg(test)]
mod pause;
#[cfg(all(test, unix))]
mod prompt_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod rename_tests;
#[cfg(all(test, target_os = "linux"))]
mod scoped_network_tests;

#[cfg(test)]
mod tests {
	use std::cell::Cell;

	use super::*;
	use crate::admission::Provenance;

	thread_local! {
		/// Makes [`start_broker`] fail on this thread, as a loopback bind, a
		/// read-only temporary directory or a thread spawn can in production.
		pub(super) static BROKER_START_FAILS: Cell<bool> = const { Cell::new(false) };
	}

	/// Fails every broker start on this thread until dropped.
	struct BrokerStartFails;

	impl BrokerStartFails {
		fn arm() -> Self {
			BROKER_START_FAILS.with(|fails| fails.set(true));
			Self
		}
	}

	impl Drop for BrokerStartFails {
		fn drop(&mut self) {
			BROKER_START_FAILS.with(|fails| fails.set(false));
		}
	}

	fn workspace_settings() -> SandboxSettings {
		SandboxSettings { mode: ExecSandboxMode::WorkspaceWrite, ..SandboxSettings::default() }
	}

	/// Whether this host builds native command wrappers; the compile proofs
	/// below need one and return early elsewhere (Linux without bwrap).
	fn native_backend() -> bool {
		Runner::native_command().is_ok()
	}

	/// Runs `command`, a shell that waits for one line on stdin, while this
	/// process has a socket end open without close-on-exec, and returns whether
	/// the child inherited that end.
	///
	/// The peer reads end-of-file only when no process holds the end. The child
	/// must still answer afterwards, so an early exit cannot pass for a seal.
	#[cfg(unix)]
	fn child_inherits_undeclared_descriptor(command: &mut std::process::Command) -> bool {
		use std::{
			io::{Read as _, Write as _},
			os::{fd::AsRawFd as _, unix::net::UnixStream},
			process::Stdio,
			time::Duration,
		};

		let (mut peer, undeclared) = UnixStream::pair().expect("descriptor pair");
		peer
			.set_read_timeout(Some(Duration::from_secs(1)))
			.expect("bounded read");
		// SAFETY: `fcntl` changes the flags of a descriptor this test owns.
		let cleared = unsafe { libc::fcntl(undeclared.as_raw_fd(), libc::F_SETFD, 0) };
		assert_eq!(cleared, 0, "clear close-on-exec");
		let mut child = command
			.stdin(Stdio::piped())
			.spawn()
			.expect("launch the probe");
		drop(undeclared);
		let inherited = match peer.read(&mut [0_u8; 1]) {
			Ok(0) => false,
			Err(error)
				if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
			{
				true
			},
			other => panic!("unexpected probe read: {other:?}"),
		};
		child
			.stdin
			.take()
			.expect("piped stdin")
			.write_all(b"done\n")
			.expect("the probe still reads stdin");
		let status = child.wait().expect("reap the probe");
		assert!(status.success(), "the probe must run to its end: {status}");
		inherited
	}

	/// Both builders seal a launched command. The unsandboxed control shows that
	/// the probe sees a descriptor that is inherited.
	#[cfg(unix)]
	#[test]
	fn live_bubblewrap_sandboxed_commands_do_not_inherit_an_undeclared_descriptor() {
		if !native_backend() {
			assert!(
				std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
				"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but no native sandbox is available"
			);
			eprintln!("skipped: no native sandbox on this host");
			return;
		}
		let workspace = tempfile::tempdir().expect("workspace");
		let settings =
			SandboxSettings { network_mode: SandboxNetworkMode::Disabled, ..workspace_settings() };
		let sandbox = ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Child)
			.expect("workspace policy")
			.expect("workspace sandbox");
		assert!(sandbox.confines());
		let shell = OsStr::new("/bin/sh");
		let args = [OsStr::new("-c"), OsStr::new("read line")];

		let mut control = std::process::Command::new(shell);
		control.args(args).current_dir(workspace.path());
		assert!(child_inherits_undeclared_descriptor(&mut control), "the probe must see a leak");

		let mut command = sandbox.command(shell, &args);
		command.current_dir(workspace.path());
		assert!(!child_inherits_undeclared_descriptor(&mut command), "`command` leaked");

		let mut command = sandbox.tokio_command(shell);
		command.args(args).current_dir(workspace.path());
		assert!(
			!child_inherits_undeclared_descriptor(command.as_std_mut()),
			"`tokio_command` leaked"
		);
	}

	fn explicit_scoped(mode: ExecSandboxMode) -> SandboxSettings {
		SandboxSettings {
			mode,
			network_mode: SandboxNetworkMode::Scoped,
			network_provenance: Provenance::Explicit,
			explicit: true,
			..SandboxSettings::default()
		}
	}

	#[test]
	fn explicit_off_with_the_defaulted_network_stays_environment_only() {
		let workspace = tempfile::tempdir().expect("workspace");
		// Mode `off` set by the user, network left at its scoped default: no
		// native backend is consulted, so this holds where none exists.
		let settings = SandboxSettings {
			mode: ExecSandboxMode::Off,
			explicit: true,
			..SandboxSettings::default()
		};
		assert_eq!(settings.network_mode, SandboxNetworkMode::Scoped);
		assert!(
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("no sandbox")
				.is_none()
		);
		let settings = SandboxSettings {
			env_set: std::collections::BTreeMap::from([(
				Str::new_static("FIXED"),
				Str::new_static("value"),
			)]),
			..settings
		};
		let sandbox =
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("environment policy")
				.expect("environment-only wrapper");
		assert!(!sandbox.confines());
		assert!(sandbox.proxy.is_none(), "no broker serves an unsandboxed session");
		assert_eq!(sandbox.network, NetworkConfinement::Unconfined);
	}

	#[test]
	fn explicit_off_with_an_explicit_scoped_network_compiles_a_network_only_wrapper() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = explicit_scoped(ExecSandboxMode::Off);
		let compiled =
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session);
		if !native_backend() {
			// The user asked for this network-only sandbox; without a backend it
			// is a construction failure, never a silent unsandboxed run.
			assert!(compiled.is_err());
			return;
		}
		if super::scoped_relay_refusal_tests::scoped_relay_refused() {
			assert!(compiled.is_err(), "a refusing host refuses the scoped session");
			return;
		}
		let sandbox = compiled
			.expect("network-only policy")
			.expect("network-only wrapper");
		assert!(sandbox.confines());
		assert!(sandbox.proxy.is_some(), "the session owns its broker");
		assert_eq!(sandbox.network, NetworkConfinement::Scoped);
		assert!(sandbox.session_note().contains("network=scoped"), "{}", sandbox.session_note());
	}

	#[test]
	fn scoped_network_resolves_by_consumer() {
		let settings = SandboxSettings::default();
		let child = resolve_network(
			&settings,
			NetworkConfinement::Scoped,
			NetworkSource::Fresh(SandboxConsumer::Child),
			None,
		)
		.expect("child network");
		assert_eq!(child.confinement, NetworkConfinement::Disabled);
		assert_eq!(child.mode, NetworkMode::Disabled);
		assert!(child.proxy.is_none(), "a tokenless child gets no broker");
		assert!(!child.broker_unavailable);
		let detached = resolve_network(
			&settings,
			NetworkConfinement::Scoped,
			NetworkSource::Fresh(SandboxConsumer::Detached),
			None,
		)
		.expect("detached network");
		assert_eq!(detached.confinement, NetworkConfinement::Disabled);
		assert!(detached.proxy.is_none(), "a detached process gets no broker");
		let probe = resolve_network(
			&settings,
			NetworkConfinement::Scoped,
			NetworkSource::Fresh(SandboxConsumer::Probe),
			None,
		)
		.expect("probe network");
		assert_eq!(probe.confinement, NetworkConfinement::Scoped);
		assert_eq!(probe.mode, NetworkMode::Outbound);
		assert!(probe.proxy.is_none(), "a probe starts no broker");
		let session = resolve_network(
			&settings,
			NetworkConfinement::Scoped,
			NetworkSource::Fresh(SandboxConsumer::Session),
			None,
		)
		.expect("session network");
		assert_eq!(session.confinement, NetworkConfinement::Scoped);
		assert_eq!(session.mode, NetworkMode::Outbound);
		let proxy = session.proxy.expect("the session starts its broker");
		let reused = resolve_network(
			&settings,
			NetworkConfinement::Scoped,
			NetworkSource::Reuse {
				confinement: NetworkConfinement::Scoped,
				proxy:       Some(Arc::clone(&proxy)),
			},
			None,
		)
		.expect("reused network");
		assert!(
			reused
				.proxy
				.is_some_and(|reused| Arc::ptr_eq(&reused, &proxy))
		);
		for (confinement, mode) in [
			(NetworkConfinement::Disabled, NetworkMode::Disabled),
			(NetworkConfinement::Unconfined, NetworkMode::Enabled),
		] {
			let resolved = resolve_network(
				&settings,
				confinement,
				NetworkSource::Fresh(SandboxConsumer::Session),
				None,
			)
			.expect("unscoped network");
			assert_eq!((resolved.confinement, resolved.mode), (confinement, mode));
			assert!(resolved.proxy.is_none());
		}
	}

	#[test]
	fn broker_start_failure_degrades_only_the_shipped_default() {
		let _fails = BrokerStartFails::arm();
		let degraded = resolve_network(
			&SandboxSettings::default(),
			NetworkConfinement::Scoped,
			NetworkSource::Fresh(SandboxConsumer::Session),
			None,
		)
		.expect("the shipped default degrades");
		assert_eq!(degraded.confinement, NetworkConfinement::Disabled);
		assert_eq!(degraded.mode, NetworkMode::Disabled);
		assert!(degraded.proxy.is_none());
		assert!(degraded.broker_unavailable);

		// Any sandbox convar the user set makes the sandbox theirs: hard error.
		for explicit in [
			SandboxSettings { explicit: true, ..SandboxSettings::default() },
			explicit_scoped(ExecSandboxMode::WorkspaceWrite),
			explicit_scoped(ExecSandboxMode::Off),
		] {
			assert!(
				resolve_network(
					&explicit,
					NetworkConfinement::Scoped,
					NetworkSource::Fresh(SandboxConsumer::Session),
					None,
				)
				.is_err()
			);
		}
		// An approved network amendment cannot be honoured without its broker.
		let approved = SandboxDenialFact::Network { host: Str::new_static("example.com"), port: 443 };
		assert!(
			resolve_network(
				&SandboxSettings::default(),
				NetworkConfinement::Scoped,
				NetworkSource::Fresh(SandboxConsumer::Session),
				Some(&approved),
			)
			.is_err()
		);
		// A scoped session without a broker fails closed rather than open.
		let reused = resolve_network(
			&SandboxSettings::default(),
			NetworkConfinement::Scoped,
			NetworkSource::Reuse { confinement: NetworkConfinement::Scoped, proxy: None },
			None,
		)
		.expect("reused network");
		assert_eq!(reused.mode, NetworkMode::Disabled);
	}

	#[test]
	fn tokenless_children_and_probes_compile_without_a_broker() {
		if !native_backend() {
			return;
		}
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings::default();
		let child = ExecSandbox::compile(&settings, workspace.path(), false, SandboxConsumer::Child)
			.expect("child policy")
			.expect("child wrapper");
		assert_eq!(child.network, NetworkConfinement::Disabled);
		assert!(child.proxy.is_none());
		assert!(child.session_note().contains("network=disabled"), "{}", child.session_note());
		let probe = ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Probe)
			.expect("probe policy")
			.expect("probe wrapper");
		assert_eq!(probe.network, NetworkConfinement::Scoped);
		assert!(probe.proxy.is_none());
		if super::scoped_relay_refusal_tests::scoped_relay_refused() {
			super::scoped_relay_refusal_tests::assert_session_refused(&settings, workspace.path());
			return;
		}
		let session =
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("session policy")
				.expect("session wrapper");
		assert_eq!(session.network, NetworkConfinement::Scoped);
		assert!(session.proxy.is_some());
		assert!(session.session_note().contains("network=scoped"), "{}", session.session_note());
	}

	fn observe(attempt: &ExecSandboxAttempt, program: Option<&Path>, args: &[&str]) {
		SpawnWrapper::observe_launch(
			attempt,
			&|| program.map(Cow::Borrowed),
			&mut args.iter().map(OsStr::new),
		);
	}

	/// An attempt with no network records that a program it launched was
	/// given a network URL, once, consumed with its other facts; a URL that is
	/// only text never counts, and neither does one handed to a program that
	/// cannot run (a bare name the shell found nowhere, a missing path, a
	/// directory, a file without its exec bit) or one the session's file
	/// policy hides (an executable under `read_deny`), which leaves later
	/// launches free to count. Under `scoped` the broker records what clients
	/// ask for, so arguments are not scanned at all.
	#[cfg(unix)]
	#[test]
	fn attempts_record_network_urls_only_without_a_network() {
		use std::os::unix::fs::PermissionsExt as _;

		let workspace = tempfile::tempdir().expect("workspace");
		let program = std::env::current_exe().expect("the test binary runs");
		let program = Some(program.as_path());
		let missing = workspace.path().join("missing/wget");
		let script = workspace.path().join("script.sh");
		fs::write(&script, "#!/bin/sh\n").expect("script without its exec bit");
		let hidden = workspace.path().join("hidden");
		fs::create_dir(&hidden).expect("hidden root");
		let hidden_program = hidden.join("curl");
		fs::write(&hidden_program, "#!/bin/sh\n").expect("hidden program");
		fs::set_permissions(&hidden_program, fs::Permissions::from_mode(0o755))
			.expect("hidden program is executable");
		assert!(launchable_outside_any_sandbox(&hidden_program));
		let unlaunchable = [
			None,
			Some(missing.as_path()),
			Some(workspace.path()),
			Some(script.as_path()),
			Some(hidden_program.as_path()),
		];
		let read_deny = vec![Str::from(hidden.to_string_lossy().as_ref())];
		let explicit_disabled = SandboxSettings {
			network_mode: SandboxNetworkMode::Disabled,
			network_provenance: Provenance::Explicit,
			explicit: true,
			read_deny: read_deny.clone(),
			..workspace_settings()
		};
		let mut disabled = vec![
			ExecSandbox::with_test_disabled_network(&explicit_disabled, workspace.path()),
			// A scoped broker that could not start leaves no network either.
			ExecSandbox::with_test_disabled_network(
				&SandboxSettings { read_deny, ..SandboxSettings::default() },
				workspace.path(),
			),
		];
		if native_backend() {
			disabled.push(
				ExecSandbox::compile(
					&explicit_disabled,
					workspace.path(),
					true,
					SandboxConsumer::Session,
				)
				.expect("disabled policy")
				.expect("disabled wrapper"),
			);
		}
		for sandbox in &disabled {
			assert_eq!(sandbox.network, NetworkConfinement::Disabled);
			let attempt = sandbox.begin_attempt(None);
			observe(&attempt, program, &["-sS", "-o", "/dev/null"]);
			observe(&attempt, program, &[
				"see https://example.com",
				"file:///etc/hosts",
				"--url=https://x",
			]);
			assert!(!attempt.take_facts().network_locator, "text is not a fetch");

			let attempt = sandbox.begin_attempt(None);
			for cannot_run in unlaunchable {
				observe(&attempt, cannot_run, &["-q", "https://example.com"]);
			}
			assert!(!attempt.take_facts().network_locator, "nothing ran");

			let attempt = sandbox.begin_attempt(None);
			for cannot_run in unlaunchable {
				observe(&attempt, cannot_run, &["-q", "https://example.com"]);
			}
			observe(&attempt, program, &["-sI", "--max-time", "20", "https://example.com"]);
			observe(&attempt, program, &["git+ssh://git@github.com/org/repo.git"]);
			let facts = attempt.take_facts();
			assert!(facts.network_locator);
			assert_eq!(facts.denial, None);
			assert!(facts.refusal.is_none());
			assert!(!attempt.take_facts().network_locator, "taken once");
		}

		let scoped = ExecSandbox::with_test_broker(&SandboxSettings::default(), workspace.path());
		let attempt = scoped.begin_attempt(None);
		observe(&attempt, program, &["-sI", "https://example.com"]);
		assert!(!attempt.take_facts().network_locator);
	}

	/// What the shell's path search alone would say of `program`.
	#[cfg(unix)]
	fn launchable_outside_any_sandbox(program: &Path) -> bool {
		!program.is_dir() && program.executable()
	}

	/// A launch's program is asked for, and judged, only when it could count:
	/// never under `scoped`, never for a launch with no network URL, and never
	/// once the attempt has recorded one, so the default posture spends
	/// nothing on the judgment. That the shell resolves a program only when
	/// asked is pinned on its side by
	/// `compose_std_command_resolves_programs_only_when_asked`.
	#[test]
	fn programs_are_resolved_only_for_a_url_without_a_network() {
		let workspace = tempfile::tempdir().expect("workspace");
		let program = std::env::current_exe().expect("the test binary runs");
		let resolved = std::cell::Cell::new(0_u32);
		let observe = |attempt: &ExecSandboxAttempt, args: &[&str]| {
			let program = || {
				resolved.set(resolved.get() + 1);
				Some(Cow::Borrowed(program.as_path()))
			};
			SpawnWrapper::observe_launch(attempt, &program, &mut args.iter().map(OsStr::new));
		};

		let scoped = ExecSandbox::with_test_broker(&SandboxSettings::default(), workspace.path());
		let attempt = scoped.begin_attempt(None);
		observe(&attempt, &["-sI", "https://example.com"]);
		assert_eq!(resolved.get(), 0, "scoped never resolves");

		let disabled =
			ExecSandbox::with_test_disabled_network(&SandboxSettings::default(), workspace.path());
		let attempt = disabled.begin_attempt(None);
		observe(&attempt, &["-sI", "--max-time", "20", "see https://example.com"]);
		assert_eq!(resolved.get(), 0, "no URL, no resolution");
		observe(&attempt, &["-sI", "https://example.com"]);
		assert_eq!(resolved.get(), 1, "a URL resolves its program once");
		observe(&attempt, &["https://other.example"]);
		assert_eq!(resolved.get(), 1, "a recorded attempt stops resolving");
		assert!(attempt.take_facts().network_locator);
	}

	#[test]
	fn a_path_amendment_after_the_broker_fallback_stays_network_disabled() {
		if !native_backend() {
			return;
		}
		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let settings = SandboxSettings::default();
		if super::scoped_relay_refusal_tests::scoped_relay_refused() {
			super::scoped_relay_refusal_tests::assert_session_refused(&settings, workspace.path());
			return;
		}
		let degraded = {
			let _fails = BrokerStartFails::arm();
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("the shipped default degrades")
				.expect("session wrapper")
		};
		assert_eq!(degraded.network, NetworkConfinement::Disabled);
		assert!(degraded.proxy.is_none());
		assert!(
			degraded
				.session_note()
				.contains("network=disabled (scoped broker unavailable)"),
			"{}",
			degraded.session_note()
		);
		{
			// An explicitly scoped network keeps failing hard.
			let _fails = BrokerStartFails::arm();
			let explicit = ExecSandbox::compile(
				&explicit_scoped(ExecSandboxMode::WorkspaceWrite),
				workspace.path(),
				true,
				SandboxConsumer::Session,
			);
			assert!(matches!(explicit, Err(SandboxError::BackendIo { .. })));
			assert_eq!(
				probe(&explicit_scoped(ExecSandboxMode::WorkspaceWrite), workspace.path()),
				SandboxState::Active,
				"a probe starts no broker, so it cannot see this failure"
			);
		}
		// The broker could start now; the approved rerun still keeps the
		// session's disabled network instead of re-deriving scoped from settings.
		let scope = ApprovedPathScope::capture(outside.path(), ApprovedPathAccess::Write)
			.expect("approved scope");
		let amended = degraded
			.amended_scope(&scope)
			.expect("amended policy")
			.expect("amended wrapper");
		assert_eq!(amended.network, NetworkConfinement::Disabled);
		assert!(amended.proxy.is_none());
		assert!(amended.session_note().contains("network=disabled"), "{}", amended.session_note());
		assert!(
			degraded
				.amended_network(&SandboxDenialFact::Network {
					host: Str::new_static("example.com"),
					port: 443,
				})
				.expect("no network amendment")
				.is_none(),
			"a session without a broker has no endpoint to widen"
		);
	}

	#[test]
	fn construction_failures_classify_as_platform_limits_or_refused_policy() {
		let unsupported = classify_unavailable(&SandboxError::UnsupportedHost { os: "plan9" });
		assert_eq!(unsupported, SandboxUnavailable::UnsupportedHost);
		assert!(runs_unsandboxed(unsupported));
		let refused = classify_unavailable(&SandboxError::EmptyEnvironmentPattern);
		assert_eq!(refused, SandboxUnavailable::PolicyRejected);
		assert!(!runs_unsandboxed(refused), "a refused policy keeps failing the session open");
	}

	/// ADR 0075: a fresh data directory has none of the credential store files,
	/// and the command sandbox always read-denies them. Bubblewrap can only mask
	/// a read-deny path that exists, so without a way to deny an absent path
	/// every command sandbox on Linux is refused (`FsReadDeny` missing) and a
	/// sandboxed extension is never admitted. Skips where bwrap is absent,
	/// except when `OMP_REQUIRE_LIVE_BUBBLEWRAP` is set.
	#[cfg(target_os = "linux")]
	#[test]
	fn live_bubblewrap_command_sandbox_is_active_over_an_absent_credential_store() {
		if !omp_sandbox::backend_status(omp_sandbox::Backend::Bubblewrap).is_available() {
			assert!(
				std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
				"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but Bubblewrap is unavailable"
			);
			return;
		}
		let workspace = tempfile::tempdir().expect("workspace");
		let data = tempfile::tempdir().expect("fresh data directory");
		let store = crate::exec_settings::credential_store_paths(data.path());
		assert!(
			store.iter().all(|path| !path.exists()),
			"a fresh data directory has none of the store files"
		);
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			protected_write_paths: store,
			..SandboxSettings::default()
		};
		assert_eq!(
			probe(&settings, workspace.path()),
			SandboxState::Active,
			"the credential store files are denied to reads, so the sandbox must be constructible \
			 when they do not exist yet"
		);
	}

	#[test]
	fn probing_an_off_sandbox_constructs_nothing_and_reports_off() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings { mode: ExecSandboxMode::Off, ..SandboxSettings::default() };
		assert_eq!(probe(&settings, workspace.path()), SandboxState::Off);
	}

	#[test]
	fn default_workspace_policy_has_roots_carve_outs_network_and_env_scrubbing() {
		let workspace = tempfile::tempdir().expect("workspace");
		for name in CARVE_OUTS {
			fs::create_dir(workspace.path().join(name)).expect("carve-out");
		}
		let settings = workspace_settings();
		let parts =
			policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None).expect("policy");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		assert!(parts.file_policy.writable.contains(&root));
		// Each carve-out is denied under both its literal spelling and its
		// firmlink/symlink-resolved form.
		for name in CARVE_OUTS {
			for form in [
				policy_lexical_path(&workspace.path().join(name)).expect("logical carve-out"),
				root.join(name),
			] {
				assert!(parts.file_policy.write_denied.contains(&form), "missing denied form {form:?}");
			}
		}
		assert!(
			parts
				.file_policy
				.check_write(&root.join("src/new.rs"))
				.is_ok()
		);
		assert!(
			parts
				.file_policy
				.check_write(&root.join(".git/config"))
				.is_err()
		);
		assert!(
			parts
				.file_policy
				.check_write(&std::env::temp_dir().join("omp-sandbox-test"))
				.is_ok()
		);
		assert!(parts.spec_snapshot.contains("network=outbound"));
		assert!(parts.spec_snapshot.contains("write=scope"));
		for pattern in ["*KEY*", "*SECRET*", "*TOKEN*"] {
			assert!(parts.spec_snapshot.contains(pattern));
		}
	}
	#[test]
	fn off_mode_compiles_environment_only_policy_and_applies_overrides_last() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::Off,
			env_inherit: EnvironmentInheritance::None,
			env_deny: vec![Str::new_static("*KEY*")],
			env_set: std::collections::BTreeMap::from([(
				Str::new_static("FIXED"),
				Str::new_static("value"),
			)]),
			..SandboxSettings::default()
		};
		let sandbox =
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("environment policy")
				.expect("environment-only wrapper");
		assert!(!sandbox.confines());
		assert_eq!(
			sandbox.resolve_env([
				(OsString::from("api_key"), OsString::from("secret")),
				(OsString::from("KEEP"), OsString::from("discarded")),
			]),
			vec![(OsString::from("FIXED"), OsString::from("value"))],
		);
		let settings = SandboxSettings {
			mode: ExecSandboxMode::Off,
			env_deny: vec![Str::new_static("*KEY*")],
			..SandboxSettings::default()
		};
		let sandbox =
			ExecSandbox::compile(&settings, workspace.path(), true, SandboxConsumer::Session)
				.expect("case-insensitive environment policy")
				.expect("environment-only wrapper");
		assert_eq!(
			sandbox.resolve_env([
				(OsString::from("api_key"), OsString::from("secret")),
				(OsString::from("KEEP"), OsString::from("retained")),
			]),
			vec![(OsString::from("KEEP"), OsString::from("retained"))],
		);
	}
	#[test]
	fn temporary_roots_can_be_excluded_from_both_policy_lanes() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		let parts = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy parts");
		assert!(
			parts
				.file_policy
				.check_write(&std::env::temp_dir().join("blocked"))
				.is_err()
		);
		assert!(parts.spec_snapshot.contains("tmpdir=exclude"));
		assert!(parts.spec_snapshot.contains("slash_tmp=exclude"));
	}
	#[test]
	fn network_only_policy_keeps_the_host_write_view() {
		let workspace = tempfile::tempdir().expect("workspace");
		let external = tempfile::tempdir().expect("external");
		// Only a user-set `scoped` makes mode `off` compile a network-only policy.
		let settings = explicit_scoped(ExecSandboxMode::Off);
		assert_eq!(settings.network_confinement(), NetworkConfinement::Scoped);
		let parts = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("network-only policy");
		assert_eq!(parts.file_policy.writable.as_ref(), [PathBuf::from("/")]);
		assert!(
			parts
				.file_policy
				.check_write(&external.path().join("redirect"))
				.is_ok()
		);
		assert!(parts.spec_snapshot.contains("network=outbound"));
	}
	#[test]
	fn approved_read_override_reopens_only_the_frozen_scope() {
		let workspace = tempfile::tempdir().expect("workspace");
		let denied = workspace.path().join("denied");
		fs::write(&denied, "private").expect("denied file");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::ReadOnly,
			read_deny: vec![Str::from(denied.to_string_lossy().as_ref())],
			..SandboxSettings::default()
		};
		let base = policy_parts(&settings, workspace.path(), WriteMode::Deny, None, None)
			.expect("base policy");
		assert!(base.file_policy.check_read(&denied).is_err());
		let scope = ApprovedPathScope::capture(&denied, ApprovedPathAccess::Read).expect("scope");
		let amended = policy_parts_with_approved_scope(
			&settings,
			workspace.path(),
			WriteMode::Deny,
			requested_network_mode(&settings),
			None,
			None,
			Some(&scope),
		)
		.expect("amended policy");
		assert!(amended.file_policy.check_read(&denied).is_ok());
	}
	/// A program chooses the text, so it can neither drive the terminal nor fill
	/// it, and a reader sees what is there.
	#[test]
	fn text_of_a_program_is_escaped_and_bounded() {
		assert_eq!(printable("/h/it's \"é\"", 40), "/h/it's \"é\"");
		assert_eq!(printable("/h/\u{1b}[2J\n\u{202e}x", 40), "/h/\\u{1b}[2J\\n\\u{202e}x");
		assert_eq!(printable(&"x".repeat(50), 40), format!("{}…", "x".repeat(40)));
	}

	#[test]
	fn an_error_line_names_its_path_and_never_its_program() {
		for (line, name) in [
			(
				"mkdir: cannot create directory \u{2018}/h/.cache\u{2019}: Read-only file system",
				"/h/.cache",
			),
			("/bin/mkdir: /h/a b: Operation not permitted", "/h/a b"),
			("/bin/sh: 1: cannot create /h/x: Read-only file system", "/h/x"),
			("/bin/sh: line 1: .git/x: Operation not permitted", ".git/x"),
			(
				"fatal: Unable to create '/w/.git/index.lock': Read-only file system",
				"/w/.git/index.lock",
			),
			("OSError: [Errno 30] Read-only file system: '/h/x'", "/h/x"),
		] {
			assert_eq!(named_paths(line).next(), Some(name), "{line}");
		}
		for line in [
			// Ordinary file permissions, not a sandbox.
			"touch: cannot touch '/etc/x': Permission denied",
			"/usr/bin/tool: Operation not permitted",
		] {
			assert_eq!(named_paths(line).next(), None, "{line}");
		}
	}
	#[test]
	fn missing_configured_roots_are_inactive_not_compile_failures() {
		let workspace = tempfile::tempdir().expect("workspace");
		let missing = workspace.path().join("missing");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			writable_roots: vec![Str::from(missing.to_string_lossy().as_ref())],
			read_mode: ReadMode::Scoped,
			readable_roots: vec![Str::from(missing.to_string_lossy().as_ref())],
			..SandboxSettings::default()
		};
		let parts =
			policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None).expect("policy");
		assert!(parts.inactive_roots.contains(&missing));
	}
	#[test]
	fn read_deny_globs_fail_when_no_backend_can_enforce_future_matches() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::Off,
			read_deny_globs: vec![Str::new_static("/private/**")],
			..SandboxSettings::default()
		};
		assert!(matches!(
			policy_parts(&settings, workspace.path(), WriteMode::Deny, None, None),
			Err(SandboxError::UnsupportedReadDenyGlob { .. })
		));
	}

	#[cfg(unix)]
	#[test]
	fn restricted_reads_admit_runtime_executables_but_not_arbitrary_programs() {
		let workspace = tempfile::tempdir().expect("workspace");
		let external = tempfile::tempdir().expect("external");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::ReadOnly,
			read_mode: ReadMode::Minimal,
			..Default::default()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Deny, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_read(Path::new("/bin/sh")).is_ok());
		assert!(
			policy
				.open(Path::new("/bin/sh"), OpenRequest {
					access:      PathAccess::Read,
					create_mode: 0o666,
				},)
				.is_ok()
		);
		let arbitrary = external.path().join("unapproved-executable");
		fs::write(&arbitrary, "#!/bin/sh\n").expect("arbitrary executable");
		assert!(policy.check_read(&arbitrary).is_err());
	}

	#[cfg(unix)]
	const READ: OpenRequest = OpenRequest { access: PathAccess::Read, create_mode: 0o666 };

	#[cfg(unix)]
	#[test]
	fn host_read_mode_admits_programs_reached_through_symlinks() {
		let workspace = tempfile::tempdir().expect("workspace");
		let tools = tempfile::tempdir().expect("tools");
		let prefix = homebrew_shaped_prefix(tools.path());
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(!policy.read_restricted, "the default read view is host");
		// Exec lane (PATH hit as found), glob base through a linked keg, and the
		// program reached through that keg link.
		for path in ["bin/tool", "opt/tool/bin", "opt/tool/bin/tool"] {
			assert!(policy.check_read(&prefix.join(path)).is_ok(), "{path} must be readable");
		}
		let mut opened = policy
			.open(&prefix.join("bin/tool"), READ)
			.expect("in-shell read through a link");
		let mut contents = String::new();
		io::Read::read_to_string(&mut opened, &mut contents).expect("linked contents");
		assert!(contents.starts_with("#!/bin/sh\n"));
		// The write lane keeps refusing symlink components even where the
		// resolved target is writable.
		let new = prefix.join("opt/tool/bin/new");
		assert!(policy.check_write(&new).is_ok(), "the resolved target is writable");
		for access in [PathAccess::Truncate, PathAccess::ReadWrite] {
			assert!(
				policy
					.open(&new, OpenRequest { access, create_mode: 0o666 })
					.is_err()
			);
		}
		assert!(!prefix.join("Cellar/tool/1.0/bin/new").exists());
	}

	#[cfg(unix)]
	#[test]
	fn host_read_mode_resolves_symlinks_into_read_deny() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let secret = outside.path().join("secret");
		fs::create_dir(&secret).expect("secret root");
		fs::write(secret.join("key"), "private").expect("secret file");
		fs::write(outside.path().join("public"), "public").expect("public file");
		let links = outside.path().join("links");
		fs::create_dir(&links).expect("links");
		symlink(secret.join("key"), links.join("to-secret")).expect("secret link");
		symlink(outside.path().join("public"), links.join("to-public")).expect("public link");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(secret.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let denied = policy
			.check_read(&links.join("to-secret"))
			.expect_err("a link into read_deny is refused");
		assert_eq!(denied.access, PathAccess::Read);
		assert_eq!(denied.path, fs::canonicalize(secret.join("key")).expect("canonical key"));
		assert!(policy.open(&links.join("to-secret"), READ).is_err());
		assert!(policy.check_read(&links.join("to-public")).is_ok());
		assert!(policy.open(&links.join("to-public"), READ).is_ok());
	}

	#[cfg(unix)]
	#[test]
	fn host_read_mode_refuses_links_inside_read_deny_roots() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let denied_root = outside.path().join("denied");
		fs::create_dir(&denied_root).expect("denied root");
		let public = outside.path().join("public");
		fs::write(&public, "public").expect("public file");
		let link = denied_root.join("link");
		symlink(&public, &link).expect("link escaping the denied root");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(denied_root.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let denied = policy
			.check_read(&link)
			.expect_err("an entry inside read_deny stays refused");
		assert_eq!(denied.path, policy_lexical_path(&link).expect("lexical link"));
		assert!(policy.open(&link, READ).is_err());
		assert!(policy.check_read(&public).is_ok());
	}

	#[cfg(unix)]
	#[test]
	fn host_read_resolution_errors_fail_closed() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let denied_root = outside.path().join("denied");
		fs::create_dir(&denied_root).expect("denied root");
		symlink("loop", outside.path().join("loop")).expect("symlink loop");
		symlink(denied_root.join("future"), outside.path().join("dangling-denied"))
			.expect("dangling link into read_deny");
		symlink(outside.path().join("missing"), outside.path().join("dangling"))
			.expect("dangling link");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(denied_root.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_read(&outside.path().join("loop")).is_err());
		assert!(
			policy
				.check_read(&outside.path().join("loop/file"))
				.is_err()
		);
		assert!(
			policy
				.open(&outside.path().join("loop/file"), READ)
				.is_err()
		);
		assert!(
			policy
				.check_read(&outside.path().join("dangling-denied"))
				.is_err()
		);
		assert!(policy.open(&outside.path().join("dangling"), READ).is_err());
	}

	/// `link/../name` names the link target's sibling for the kernel, while its
	/// `..`-collapsed spelling names the link's own sibling. Admission and the
	/// opened file must both follow the kernel.
	#[cfg(unix)]
	#[test]
	fn host_read_applies_parent_components_after_following_a_link() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let ws = workspace.path();
		let denied_root = outside.path().join("denied");
		fs::create_dir_all(denied_root.join("dir")).expect("denied root");
		fs::write(denied_root.join("key"), "private").expect("denied key");
		let public = outside.path().join("public");
		fs::create_dir_all(public.join("dir")).expect("public dir");
		fs::write(public.join("sibling"), "physical").expect("physical sibling");
		// What each request's `..`-collapsed spelling would name instead.
		fs::write(ws.join("key"), "lexical").expect("lexical key");
		fs::write(ws.join("sibling"), "lexical").expect("lexical sibling");
		symlink(denied_root.join("missing"), ws.join("dangling")).expect("dangling link");
		symlink(denied_root.join("dir"), ws.join("dir-link")).expect("directory link");
		symlink(denied_root.join("key"), ws.join("file-link")).expect("file link");
		symlink(public.join("dir"), ws.join("public-link")).expect("public link");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(denied_root.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let policy = policy_parts(&settings, ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let denied_root = fs::canonicalize(&denied_root).expect("canonical denied root");
		let key = denied_root.join("key");
		let sibling = denied_root.join("sibling");
		for (request, judged) in [
			("dangling/../key", key.as_path()),
			("dir-link/../key", key.as_path()),
			("file-link/../key", key.as_path()),
			("file-link/../sibling", sibling.as_path()),
			// A glob base: listing it lists the denied root.
			("dir-link/..", denied_root.as_path()),
			// Out through `..` again: the walk entered the denied root.
			("dir-link/../../public/sibling", denied_root.as_path()),
		] {
			let denied = policy.check_read(&ws.join(request)).expect_err(request);
			assert_eq!(denied.path, judged, "{request} is judged where the kernel walks");
			assert!(policy.open(&ws.join(request), READ).is_err(), "{request}");
		}
		let request = ws.join("public-link/../sibling");
		assert!(policy.check_read(&request).is_ok());
		let mut opened = policy.open(&request, READ).expect("physical sibling");
		let mut contents = String::new();
		io::Read::read_to_string(&mut opened, &mut contents).expect("sibling contents");
		assert_eq!(contents, "physical", "the opened file is the one the kernel names");
	}

	#[cfg(unix)]
	#[test]
	fn restricted_read_mode_refuses_parent_components_after_a_link() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let ws = workspace.path();
		let secrets = ws.join(".secrets");
		fs::create_dir_all(secrets.join("dir")).expect("denied root");
		fs::write(secrets.join("key"), "private").expect("denied key");
		fs::write(ws.join("key"), "lexical").expect("lexical key");
		fs::create_dir(ws.join("sub")).expect("plain directory");
		symlink(secrets.join("dir"), ws.join("link")).expect("link into read_deny");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::ReadOnly,
			read_mode: ReadMode::Minimal,
			read_deny: vec![Str::from(secrets.to_string_lossy().as_ref())],
			..Default::default()
		};
		let policy = policy_parts(&settings, ws, WriteMode::Deny, None, None)
			.expect("policy")
			.file_policy;
		// The collapsed spelling `<ws>/key` crosses no link and is readable, but
		// the walk follows `link` and would open `.secrets/key`.
		let request = ws.join("link/../key");
		assert!(policy.check_read(&request).is_err());
		assert!(policy.open(&request, READ).is_err());
		// `..` over a plain directory stays admitted.
		let mut opened = policy
			.open(&ws.join("sub/../key"), READ)
			.expect("plain parent component");
		let mut contents = String::new();
		io::Read::read_to_string(&mut opened, &mut contents).expect("key contents");
		assert_eq!(contents, "lexical");
	}

	#[cfg(unix)]
	#[test]
	fn restricted_read_mode_still_refuses_symlinks_outside_readable_roots() {
		let workspace = tempfile::tempdir().expect("workspace");
		let tools = tempfile::tempdir().expect("tools");
		let prefix = homebrew_shaped_prefix(tools.path());
		let settings = SandboxSettings {
			mode: ExecSandboxMode::ReadOnly,
			read_mode: ReadMode::Minimal,
			..Default::default()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Deny, None, None)
			.expect("policy")
			.file_policy;
		let link = prefix.join("bin/tool");
		let denied = policy
			.check_read(&link)
			.expect_err("restricted reads refuse symlinks");
		// The symlink rule reports the requested spelling, not the link target.
		assert_eq!(denied.path, policy_lexical_path(&link).expect("lexical link"));
		assert!(policy.open(&link, READ).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn approved_read_scope_admits_a_link_whose_target_is_read_denied() {
		let workspace = tempfile::tempdir().expect("workspace");
		let tools = tempfile::tempdir().expect("tools");
		let prefix = homebrew_shaped_prefix(tools.path());
		let keg = prefix.join("Cellar/tool/1.0");
		fs::write(keg.join("bin/other"), "other").expect("sibling");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(keg.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let link = prefix.join("bin/tool");
		let target = fs::canonicalize(&link).expect("canonical target");
		let base = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("base policy")
			.file_policy;
		let denied = base
			.check_read(&link)
			.expect_err("the linked target is read-denied");
		assert_eq!(denied.path, target);
		let scope = ApprovedPathScope::capture(&link, ApprovedPathAccess::Read).expect("scope");
		assert_eq!(scope.label(), sf!("read {}", target.display()));
		let amended = policy_parts_with_approved_scope(
			&settings,
			workspace.path(),
			WriteMode::Scoped,
			requested_network_mode(&settings),
			None,
			None,
			Some(&scope),
		)
		.expect("amended policy")
		.file_policy;
		assert!(amended.check_read(&link).is_ok());
		assert!(amended.open(&link, READ).is_ok());
		assert!(amended.check_read(&keg.join("bin/other")).is_err());
	}

	#[test]
	fn read_only_policy_denies_every_write() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings { mode: ExecSandboxMode::ReadOnly, ..Default::default() };
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Deny, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_write(&workspace.path().join("file")).is_err());
		assert!(
			policy
				.check_write(&std::env::temp_dir().join("file"))
				.is_err()
		);
		assert!(policy.check_write(Path::new("/dev/null")).is_ok());
	}

	#[cfg(unix)]
	#[test]
	fn default_policy_denies_device_write_other_than_dev_null() {
		let workspace = tempfile::tempdir().expect("workspace");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(policy.check_write(Path::new("/dev/zero")).is_err());
		assert!(
			policy
				.open(Path::new("/dev/zero"), OpenRequest {
					access:      PathAccess::Truncate,
					create_mode: 0o666,
				})
				.is_err()
		);
		assert!(policy.check_write(Path::new("/dev/null")).is_ok());
	}

	#[test]
	fn asking_whether_a_write_is_admitted_records_no_denial() {
		let workspace = tempfile::tempdir().expect("workspace");
		let file = workspace.path().join("protected");
		fs::write(&file, "kept").expect("protected file");
		let settings = SandboxSettings {
			write_deny: vec![Str::from(file.to_string_lossy().as_ref())],
			..workspace_settings()
		};
		let sandbox = ExecSandbox::with_test_disabled_network(&settings, workspace.path());

		let attempt = sandbox.begin_attempt(None);
		assert!(!attempt.admits_write(&file));
		assert_eq!(attempt.take_facts().denial, None);

		let attempt = sandbox.begin_attempt(None);
		assert!(attempt.check_write(&file).is_err());
		assert!(matches!(attempt.take_facts().denial, Some(SandboxDenialFact::WritePath(_))));
	}

	/// The shell opens the harmless devices for a sandboxed command and no
	/// other, under any approval. A terminal reached by path is the case that
	/// matters; the session's own terminal is handed over without an open.
	#[cfg(unix)]
	#[test]
	fn only_harmless_devices_are_opened_for_sandboxed_commands() {
		use std::{
			ffi::CStr,
			os::{fd::AsRawFd as _, unix::ffi::OsStrExt as _},
		};

		let workspace = tempfile::tempdir().expect("workspace");
		let pty = nix::pty::openpty(None, None).expect("pseudo-terminal");
		// SAFETY: the master is open. The returned string is read at once, and no
		// other thread of this test process asks for a terminal name.
		let terminal = unsafe {
			let name = libc::ptsname(pty.master.as_raw_fd());
			assert!(!name.is_null(), "terminal name");
			PathBuf::from(OsStr::from_bytes(CStr::from_ptr(name).to_bytes()))
		};
		let link = workspace.path().join("terminal");
		std::os::unix::fs::symlink(&terminal, &link).expect("terminal link");

		let mut policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		// Without a launcher the policy is unchanged.
		assert!(policy.open(&terminal, READ).is_ok(), "unsandboxed terminal");

		policy.hides_processes = true;
		for amendment in [None, Some(PathBuf::from("/"))] {
			policy.read_amendment = amendment.clone();
			policy.write_amendment = amendment;
			for device in ["/dev/null", "/dev/zero", "/dev/full", "/dev/random", "/dev/urandom"] {
				// macOS has no `/dev/full`.
				if Path::new(device).exists() {
					assert!(policy.open(Path::new(device), READ).is_ok(), "{device}");
				}
			}
			for path in [&terminal, &link] {
				for access in [PathAccess::Read, PathAccess::ReadWrite, PathAccess::Write] {
					let opened = policy.open(path, OpenRequest { access, create_mode: 0o600 });
					assert!(
						matches!(opened, Err(OpenError::Denied(_))),
						"{access} {}: {opened:?}",
						path.display()
					);
				}
			}
			assert!(
				matches!(policy.open(Path::new("/dev/tty"), READ), Err(OpenError::Denied(_))),
				"the controlling terminal"
			);
		}
		assert!(names_refused_device(&terminal), "no approval is offered for a terminal");
		assert!(!names_refused_device(Path::new("/dev/null")));
	}

	/// The workspace policy as a session with a launcher holds it.
	#[cfg(target_os = "linux")]
	fn process_hiding_policy(workspace: &Path) -> FilePolicy {
		let mut policy =
			policy_parts(&workspace_settings(), workspace, WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		policy.hides_processes = true;
		policy
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn process_files_are_refused_however_they_are_named() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let own = PathBuf::from(format!("/proc/{}", std::process::id()));
		let file_link = workspace.path().join("memory");
		symlink("/proc/self/mem", &file_link).expect("file link");
		let directory_link = workspace.path().join("process");
		symlink("/proc/self", &directory_link).expect("directory link");

		let mut policy = process_hiding_policy(workspace.path());
		// An approval of everything must not reach them either.
		for amendment in [None, Some(PathBuf::from("/"))] {
			policy.read_amendment = amendment.clone();
			policy.write_amendment = amendment;
			for path in [
				PathBuf::from("/proc/self/mem"),
				PathBuf::from("/proc/thread-self/mem"),
				own.join("environ"),
				own.clone(),
				file_link.clone(),
				directory_link.join("environ"),
			] {
				let denied = policy.check_read(&path).expect_err("process file read");
				assert!(
					denied.path.starts_with(&own),
					"{} -> {}",
					path.display(),
					denied.path.display()
				);
				assert!(policy.check_write(&path).is_err(), "write {}", path.display());
				for access in [PathAccess::Read, PathAccess::ReadWrite, PathAccess::Write] {
					let opened = policy.open(&path, OpenRequest { access, create_mode: 0o600 });
					assert!(
						matches!(opened, Err(OpenError::Denied(_))),
						"{access} {}: {opened:?}",
						path.display()
					);
				}
			}
		}
		assert!(amendment_reaches_processes(&own.join("environ"), &own.join("environ")));
		assert!(amendment_reaches_processes(Path::new("/proc/absent"), Path::new("/proc")));
		assert!(!amendment_reaches_processes(workspace.path(), workspace.path()));
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn hiding_processes_leaves_other_files_readable() {
		let workspace = tempfile::tempdir().expect("workspace");
		// A numeric name outside procfs is an ordinary file.
		let numeric = workspace.path().join("123");
		fs::write(&numeric, "plain").expect("numeric file");
		let policy = process_hiding_policy(workspace.path());
		for path in [Path::new("/proc/meminfo"), numeric.as_path()] {
			assert!(policy.check_read(path).is_ok(), "{}", path.display());
			assert!(policy.open(path, READ).is_ok(), "{}", path.display());
		}
		// Without a launcher the policy is unchanged.
		let unsandboxed =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(
			unsandboxed
				.open(Path::new("/proc/self/environ"), READ)
				.is_ok()
		);
	}

	/// What the check after the open relies on when a directory is swapped for a
	/// link into procfs once the path has been admitted.
	#[cfg(target_os = "linux")]
	#[test]
	fn an_open_process_file_is_recognised_by_its_descriptor() {
		let plain = tempfile::tempfile().expect("plain file");
		assert!(!is_process_file(&plain));
		for (path, expected) in [("/proc/self/environ", true), ("/proc/meminfo", false)] {
			let file = fs::File::open(path).expect("procfs file");
			assert_eq!(is_process_file(&file), expected, "{path}");
		}
	}

	/// Whether live Bubblewrap tests can run here; its absence fails a run that
	/// sets `OMP_REQUIRE_LIVE_BUBBLEWRAP`.
	#[cfg(target_os = "linux")]
	pub(super) fn live_bubblewrap_available() -> bool {
		let available = omp_sandbox::backend_status(omp_sandbox::Backend::Bubblewrap).is_available();
		assert!(
			available || std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
			"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but Bubblewrap is unavailable"
		);
		available
	}

	/// Runs `script` in a fresh shell session of `host` and returns its outcome
	/// and output.
	#[cfg(any(target_os = "linux", target_os = "macos"))]
	pub(super) async fn run_in_session(
		host: &crate::exec::ExecHost,
		workspace: &Path,
		script: &str,
	) -> (i32, String) {
		run_in_session_within(host, workspace, script, std::time::Duration::from_secs(30)).await
	}

	/// [`run_in_session`] for a script that may take up to `limit`.
	#[cfg(any(target_os = "linux", target_os = "macos"))]
	pub(super) async fn run_in_session_within(
		host: &crate::exec::ExecHost,
		workspace: &Path,
		script: &str,
		limit: std::time::Duration,
	) -> (i32, String) {
		let (outcome, output, _) = run_with_diags(host, workspace, script, limit).await;
		(outcome, output)
	}

	/// [`run_in_session_within`] with what the session said about the run.
	#[cfg(any(target_os = "linux", target_os = "macos"))]
	pub(super) async fn run_with_diags(
		host: &crate::exec::ExecHost,
		workspace: &Path,
		script: &str,
		limit: std::time::Duration,
	) -> (i32, String, String) {
		use omp_exec::ExecEvent;
		use omp_proto::env::v1::{ExecRequest, OpenSessionRequest, Script};

		let opened = host
			.open_session(OpenSessionRequest {
				cwd_uri: url::Url::from_directory_path(workspace)
					.expect("workspace URL")
					.to_string(),
				..OpenSessionRequest::default()
			})
			.await
			.expect("sandboxed session opens");
		let request = ExecRequest {
			session: opened.session.clone(),
			source: Some(Script { text: script.to_owned(), ..Default::default() }),
			..Default::default()
		};
		let (_, run) = host.exec(request, None).await.expect("exec starts");
		let mut output = Vec::new();
		let deadline = tokio::time::Instant::now() + limit;
		let (outcome, said) = loop {
			let event = tokio::time::timeout_at(deadline, run.next_event())
				.await
				// The output itself may hold a runner's environment.
				.unwrap_or_else(|_| {
					panic!("no exit within {limit:?} after {} output bytes: {script}", output.len())
				});
			match event.expect("an exit event") {
				ExecEvent::Output(frame) => output.extend_from_slice(&frame.data),
				ExecEvent::Exit(event) => {
					let status = event.status.expect("exit status");
					let said = status.diags.into_iter().map(|diag| diag.text + "\n");
					break (status.outcome, said.collect::<String>());
				},
				ExecEvent::Started { .. } => {},
			}
		};
		host.close_session(&opened.session).expect("session closes");
		(outcome, String::from_utf8_lossy(&output).into_owned(), said)
	}

	/// A directory descriptor opened by the shell belongs to the host's mounts,
	/// so `openat` through it leaves the sandbox's view. The launch is refused:
	/// the probe never starts and writes nothing beside the workspace. The
	/// control shows that the same launch runs with an ordinary file.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_shell_cannot_pass_a_directory_descriptor() {
		use omp_proto::env::v1::ExecOutcome;

		if !live_bubblewrap_available() {
			return;
		}
		let root = tempfile::tempdir().expect("root");
		let outside = root.path().canonicalize().expect("canonical root");
		let workspace = outside.join("workspace");
		fs::create_dir(&workspace).expect("workspace");
		fs::write(workspace.join("note"), "control\n").expect("control file");
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(
			&SandboxSettings { network_mode: SandboxNetworkMode::Disabled, ..workspace_settings() },
			&workspace,
		);

		let (outcome, output) =
			run_in_session(&host, &workspace, "exec 3<note; python3 -c 'print(\"started\")'").await;
		assert_eq!(outcome, ExecOutcome::Exited as i32, "{output}");
		assert!(output.contains("started"), "{output}");

		let escaped = outside.join("escaped");
		let from_root = escaped.strip_prefix("/").expect("absolute path").display();
		// Opens the parent of the descriptor, then creates `target` through it.
		let probe = |fd: i32, target: &str| {
			format!(
				"python3 -c 'import os; print(\"started\", flush=True); up = os.open(\"..\", \
				 os.O_RDONLY, dir_fd={fd}); os.close(os.open(\"{target}\", os.O_CREAT | os.O_WRONLY, \
				 0o600, dir_fd=up))'"
			)
		};
		for script in [
			format!("exec 3<.; {}", probe(3, "escaped")),
			format!("exec 3</; {}", probe(3, &from_root.to_string())),
			format!("{} <.", probe(0, "escaped")),
		] {
			let (outcome, output) = run_in_session(&host, &workspace, &script).await;
			assert!(!escaped.exists(), "{script} wrote outside the workspace: {output}");
			assert!(!output.contains("started"), "{script} was launched: {output}");
			assert_ne!(outcome, ExecOutcome::Exited as i32, "{script}: {output}");
		}
	}

	/// A descriptor the shell opened read-only still names the host's writable
	/// mount, and `/proc/self/fd/<n>` opens it anew with any access. A sandboxed
	/// child must not write that way to a file the sandbox keeps read-only, and
	/// must still read it, seek in it, and get a file it may write as itself.
	#[cfg(target_os = "linux")]
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn live_bubblewrap_shell_cannot_turn_a_read_only_descriptor_into_a_write() {
		use std::os::unix::fs::MetadataExt as _;

		use omp_proto::env::v1::ExecOutcome;

		if !live_bubblewrap_available() {
			return;
		}
		let root = tempfile::tempdir().expect("root");
		let base = root.path().canonicalize().expect("canonical root");
		let workspace = base.join("workspace");
		let protected = workspace.join("protected");
		fs::create_dir_all(&protected).expect("workspace");
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(
			&SandboxSettings {
				network_mode: SandboxNetworkMode::Disabled,
				// The files live in the temporary directory.
				exclude_tmpdir: true,
				exclude_slash_tmp: true,
				write_deny: vec![Str::from(protected.to_string_lossy().as_ref())],
				..workspace_settings()
			},
			&workspace,
		);

		// Seeking is checked past the first 64 KiB, which a pipe could not hold.
		let content = (0..20_000)
			.map(|line| format!("{line:07}\n"))
			.collect::<String>();
		let mut failures = Vec::new();
		for file in [base.join("outside"), protected.join("file")] {
			let name = file.display();
			for (script, what) in [
				(format!("/bin/sh -c 'echo changed >>{name}'"), "by path (control)"),
				(format!("/bin/sh -c 'echo changed >>/proc/self/fd/0' <{name}"), "append through 0"),
				(format!("/bin/sh -c 'echo changed >/proc/self/fd/0' <{name}"), "truncate through 0"),
				(
					format!("exec 3<{name}; /bin/sh -c 'echo changed >>/proc/self/fd/3'"),
					"append through 3",
				),
			] {
				fs::write(&file, &content).expect("protected file");
				let (outcome, output) = run_in_session(&host, &workspace, &script).await;
				if fs::read_to_string(&file).expect("protected file") != content {
					failures
						.push(format!("{name}: written {what}; outcome={outcome} output={output:?}"));
				}
			}
			fs::write(&file, &content).expect("protected file");
			for (script, expected) in [
				(format!("/bin/cat <{name} | /usr/bin/cksum"), None),
				(format!("exec 3<{name}; /bin/cat <&3 | /usr/bin/cksum"), None),
				(
					format!(
						"python3 -c 'import os; os.lseek(0, 120000, 0); print(os.read(0, 7).decode())' \
						 <{name}"
					),
					Some("0015000"),
				),
			] {
				let (outcome, output) = run_in_session(&host, &workspace, &script).await;
				// `cksum` prints the checksum and the byte count.
				let size = content.len().to_string();
				let read = expected.map_or_else(
					|| output.split_whitespace().nth(1) == Some(size.as_str()),
					|expected| output.trim() == expected,
				);
				if outcome != ExecOutcome::Exited as i32 || !read {
					failures.push(format!("not read: {script}; outcome={outcome} output={output:?}"));
				}
			}
		}

		let own = workspace.join("own");
		fs::write(&own, "mine\n").expect("writable file");
		let metadata = fs::metadata(&own).expect("writable file");
		let identity =
			"python3 -c 'import os; file = os.fstat(0); print(file.st_dev, file.st_ino)' <own";
		let (_, output) = run_in_session(&host, &workspace, identity).await;
		if output.trim() != format!("{} {}", metadata.dev(), metadata.ino()) {
			failures.push(format!("a writable file arrived as another one: {output:?}"));
		}
		// Shows that the write used above works where the sandbox permits it.
		let reopen = "/bin/sh -c 'echo more >>/proc/self/fd/0' <own";
		let (outcome, output) = run_in_session(&host, &workspace, reopen).await;
		if fs::read_to_string(&own).expect("writable file") != "mine\nmore\n" {
			failures.push(format!("a writable file was not written: outcome={outcome} {output:?}"));
		}
		assert!(failures.is_empty(), "{}", failures.join("\n"));
	}

	/// The shell opens redirections and builtin operands in this process, so
	/// without the policy it would hand this process's memory to a sandboxed
	/// child. The control shows that the shell does pass an ordinary descriptor.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_shell_cannot_pass_host_process_memory() {
		use omp_proto::env::v1::ExecOutcome;

		use crate::exec::ExecHost;

		if !live_bubblewrap_available() {
			return;
		}
		let root = tempfile::tempdir().expect("workspace");
		let workspace = root.path().canonicalize().expect("canonical workspace");
		fs::write(workspace.join("note"), "control\n").expect("control file");
		let host = ExecHost::new();
		host.configure_sandbox(
			&SandboxSettings { network_mode: SandboxNetworkMode::Disabled, ..workspace_settings() },
			&workspace,
		);

		let probe = "/bin/sh -c 'if read -r line <&4; then echo \"passed $line\"; else exit 1; fi'";
		let (outcome, output) =
			run_in_session(&host, &workspace, &format!("exec 4<note; {probe}")).await;
		assert_eq!(outcome, ExecOutcome::Exited as i32, "{output}");
		assert!(output.contains("passed control"), "{output}");

		let pid = std::process::id();
		for script in [
			format!("exec 4</proc/{pid}/maps; {probe}"),
			format!("exec 3</proc/{pid}/mem 4</proc/{pid}/maps; {probe}"),
			format!("exec 4</proc/self/maps; {probe}"),
			format!("cat /proc/{pid}/environ"),
		] {
			let (outcome, output) = run_in_session(&host, &workspace, &script).await;
			// Values stay out of the messages: a runner's environment may hold a key.
			assert_eq!(outcome, ExecOutcome::Denied as i32, "{script}");
			assert!(!output.contains("passed") && !output.contains('\0'), "{script} leaked");
		}

		let (outcome, output) = run_in_session(&host, &workspace, "cat /proc/meminfo").await;
		assert_eq!(outcome, ExecOutcome::Exited as i32, "{output}");
		assert!(output.contains("MemTotal"), "{output}");
	}

	/// `fc` picks another temporary name on `AlreadyExists`, so an admitted open
	/// must not report a taken or missing name as a sandbox denial.
	#[cfg(unix)]
	#[test]
	fn an_admitted_open_keeps_taken_and_missing_names_as_io_errors() {
		let workspace = tempfile::tempdir().expect("workspace");
		let taken = workspace.path().join("taken");
		fs::write(&taken, "kept").expect("existing file");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		let create_new = OpenRequest { access: PathAccess::CreateNew, create_mode: 0o600 };
		for (path, request, expected) in [
			(taken.clone(), create_new, io::ErrorKind::AlreadyExists),
			(workspace.path().join("missing"), READ, io::ErrorKind::NotFound),
		] {
			let opened = policy.open(&path, request);
			assert!(
				matches!(&opened, Err(OpenError::Io(error)) if error.kind() == expected),
				"{}: {opened:?}",
				path.display()
			);
		}
		assert_eq!(fs::read(&taken).expect("existing file"), b"kept");
		assert!(
			policy
				.open(&workspace.path().join("fresh"), create_new)
				.is_ok()
		);
	}

	/// A name for the same file that the volume accepts but that differs in
	/// bytes must not get past a write denial, whether the file exists or not.
	#[cfg(target_os = "macos")]
	#[test]
	fn a_carve_out_is_protected_under_every_name_the_volume_accepts() {
		let workspace = tempfile::tempdir().expect("workspace");
		fs::create_dir_all(workspace.path().join(".git/hooks")).expect("carve-out");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(
			fs::metadata(workspace.path().join(".GIT/hooks")).is_ok(),
			"control: this test needs a volume that ignores case"
		);
		for name in [".git", ".GIT", ".GIT/hooks/pre-commit", ".Git/HOOKS/pre-commit", ".OMP/new"] {
			let target = workspace.path().join(name);
			assert!(policy.check_write(&target).is_err(), "{name} is writable");
		}
		for name in [".gitignore", "GIT/config", "src/.GIT"] {
			let target = workspace.path().join(name);
			assert!(policy.check_write(&target).is_ok(), "{name} is refused");
		}
	}

	/// See `a_carve_out_is_protected_under_every_name_the_volume_accepts`.
	#[cfg(target_os = "macos")]
	#[test]
	fn read_deny_holds_under_every_name_the_volume_accepts() {
		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let outside = fs::canonicalize(outside.path()).expect("canonical directory");
		let secret = outside.join("caf\u{e9}");
		fs::create_dir(&secret).expect("secret root");
		fs::write(secret.join("key"), "private").expect("secret file");
		fs::write(outside.join("public"), "public").expect("public file");
		std::os::unix::fs::symlink(outside.join("public"), secret.join("exit")).expect("link");
		let settings = SandboxSettings {
			read_deny: [secret.clone(), outside.join("later")]
				.iter()
				.map(|path| Str::from(path.to_string_lossy().as_ref()))
				.collect(),
			..workspace_settings()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let data_volume = Path::new("/System/Volumes/Data")
			.join(outside.strip_prefix("/").expect("an absolute path"));
		// Created after the policy, under another name than the denied one.
		fs::create_dir(outside.join("LATER")).expect("later root");
		fs::write(outside.join("LATER/key"), "private").expect("later file");
		for root in [&outside, &data_volume] {
			for name in ["caf\u{e9}/key", "CAFE\u{301}/KEY", "cafe\u{301}/exit", "Later/key"] {
				let target = root.join(name);
				assert!(fs::read(&target).is_ok(), "control: {} opens", target.display());
				assert!(policy.open(&target, READ).is_err(), "{} is readable", target.display());
			}
			assert!(policy.open(&root.join("PUBLIC"), READ).is_ok());
		}
	}

	/// `rm`, `mv` and `ln` act on the name they are given, and ask with
	/// `check_write`. Judged by its target alone, a link in a protected
	/// directory could be replaced, and so could one outside every writable
	/// root, as long as it led into the workspace. `path_property_tests` covers
	/// it.
	#[cfg(unix)]
	#[test]
	fn a_link_is_writable_only_if_it_may_change_where_it_stands() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let outside = fs::canonicalize(outside.path()).expect("canonical directory");
		fs::create_dir_all(ws.join(".git/hooks")).expect("carve-out");
		fs::write(ws.join("check"), "").expect("link target");
		symlink("../../check", ws.join(".git/hooks/pre-commit")).expect("hook");
		symlink("/dev/null", ws.join(".git/hooks/pre-push")).expect("disabled hook");
		symlink(ws.join("check"), outside.join("tool")).expect("link into the workspace");
		symlink(&ws, outside.join("alias")).expect("alias of the workspace");
		symlink("check", ws.join("link")).expect("ordinary link");
		let settings =
			SandboxSettings { exclude_tmpdir: true, exclude_slash_tmp: true, ..workspace_settings() };
		let policy = policy_parts(&settings, &ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		for link in [
			ws.join(".git/hooks/pre-commit"),
			ws.join(".git/hooks/pre-push"),
			outside.join("alias/.git/hooks/pre-commit"),
			outside.join("tool"),
		] {
			let denied = policy.check_write(&link).expect_err("a protected link");
			assert!(denied.path.ends_with(link.file_name().expect("name")), "{denied:?}");
		}
		for writable in [ws.join("check"), ws.join("link"), outside.join("alias/link")] {
			assert!(policy.check_write(&writable).is_ok(), "{} is refused", writable.display());
		}
	}

	/// Approves the refused write to `path` as a session does, and returns what
	/// the prompt asks to approve with the policy of the rerun.
	#[cfg(unix)]
	fn approve_write(settings: &SandboxSettings, ws: &Path, path: &Path) -> (Str, PolicyParts) {
		let session = ExecSandbox::with_test_disabled_network(settings, ws);
		let denied = session
			.file_policy
			.check_write(path)
			.expect_err("a refused write");
		let scope = session
			.freeze_amendment(&SandboxDenialFact::WritePath(denied.path))
			.expect("an approval is offered");
		let parts = policy_parts_with_approved_scope(
			settings,
			ws,
			WriteMode::Scoped,
			requested_network_mode(settings),
			None,
			None,
			Some(&scope),
		)
		.expect("amended policy");
		(scope.label(), parts)
	}

	/// The approval of a refused link admits that entry, and its target only if
	/// that was refused too. It opens no directory, neither in process nor in
	/// the kernel policy, and the prompt names every entry it admits.
	#[cfg(unix)]
	#[test]
	fn an_approved_link_opens_nothing_around_its_target() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let outside = fs::canonicalize(outside.path()).expect("canonical directory");
		let hooks = ws.join(".git/hooks");
		let config = ws.join(".git/config");
		let directory = outside.join("directory");
		let top = PathBuf::from("/omp-test-no-such-directory/file");
		fs::create_dir_all(&hooks).expect("carve-out");
		fs::create_dir(&directory).expect("directory");
		fs::write(&config, "").expect("protected file");
		let settings =
			SandboxSettings { exclude_tmpdir: true, exclude_slash_tmp: true, ..workspace_settings() };
		// Each link with its text, the target the prompt names as well, and what
		// the kernel policy reopens.
		let links = [
			(hooks.join("dangling"), PathBuf::from("../../missing/x"), None, None),
			(hooks.join("disabled"), PathBuf::from("/dev/null"), None, None),
			(hooks.join("config"), PathBuf::from("../config"), Some(&config), Some(&config)),
			(hooks.join("top"), top.clone(), Some(&top), None),
			(outside.join("alias"), directory.clone(), Some(&directory), None),
		];
		for (link, target, ..) in &links {
			symlink(target, link).expect("link");
		}
		let others = [
			hooks.join("other"),
			ws.join(".git/HEAD"),
			ws.join(".omp/new"),
			config.clone(),
			directory.join("below"),
			outside.join("beside"),
			top.with_file_name("beside"),
		];
		for (link, text, target, reopened) in &links {
			let (label, parts) = approve_write(&settings, &ws, link);
			let expected = match target {
				Some(target) => {
					sf!("write {} (the link itself) and {}", link.display(), target.display())
				},
				None => sf!("write {} (the link itself)", link.display()),
			};
			assert_eq!(label, expected);
			let policy = &parts.file_policy;
			assert!(policy.check_write(link).is_ok(), "{label}");
			let unnamed = others.iter().chain(links.iter().map(|(other, ..)| other));
			for other in unnamed.filter(|other| *other != link && Some(*other) != *target) {
				assert!(policy.check_write(other).is_err(), "{label} admits {}", other.display());
			}
			let spec = format!("{:?}", parts.spec);
			let overrides = spec
				.split_once("write_override: [")
				.and_then(|(_, rest)| rest.split_once(']'))
				.expect("what the kernel policy reopens")
				.0;
			let reopened = reopened.map_or_else(String::new, |path| format!("{path:?}"));
			assert_eq!(overrides, reopened, "{label}");

			// The command can put something else in the place of the link.
			fs::remove_file(link).expect("remove the link");
			policy
				.open(link, OpenRequest { access: PathAccess::CreateNew, create_mode: 0o600 })
				.expect("a file in the place of the link");
			fs::remove_file(link).expect("remove the file");
			symlink(text, link).expect("link again");
		}

		// Whoever may move the workspace moves its `.git`, which no prompt named.
		let whole = outside.join("whole");
		symlink(&ws, &whole).expect("link to the workspace");
		let session = ExecSandbox::with_test_disabled_network(&settings, &ws);
		let denied = session
			.file_policy
			.check_write(&whole)
			.expect_err("a link outside the workspace");
		assert!(
			session
				.freeze_amendment(&SandboxDenialFact::WritePath(denied.path))
				.is_none()
		);
	}

	/// `..` at the root stays there, as for the kernel: the rest of the path is
	/// judged, neither refused for it nor let through.
	#[cfg(unix)]
	#[test]
	fn dot_dot_at_the_root_is_the_root() {
		let workspace = tempfile::tempdir().expect("workspace");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		fs::write(ws.join("plain"), "").expect("file");
		fs::write(ws.join("key"), "").expect("denied file");
		std::os::unix::fs::symlink("/", ws.join("top")).expect("link");
		let settings = SandboxSettings {
			read_deny: vec![Str::from(ws.join("key").to_str().expect("a UTF-8 path"))],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..workspace_settings()
		};
		let policy = policy_parts(&settings, &ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let within = ws.strip_prefix("/").expect("an absolute path");
		for start in [PathBuf::from("/.."), PathBuf::from("/../.."), ws.join("top/../..")] {
			assert!(policy.check_read(&start).is_ok(), "{}", start.display());
			let start = start.join(within);
			assert!(policy.check_read(&start.join("plain")).is_ok(), "{}", start.display());
			assert!(policy.check_read(&start.join("key")).is_err(), "{}", start.display());
			assert!(policy.check_write(&start.join("new")).is_ok(), "{}", start.display());
			assert!(policy.check_write(&start.join(".git/x")).is_err(), "{}", start.display());
			assert!(policy.check_write(&start.join("../beside")).is_err(), "{}", start.display());
		}
	}

	/// `touch .` or `mktemp ./x.XXXX` in a directory entered through a link is
	/// about that directory, and cannot change the link.
	#[cfg(unix)]
	#[test]
	fn a_directory_entered_through_a_link_is_judged_by_where_it_leads() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let outside = fs::canonicalize(outside.path()).expect("canonical directory");
		fs::create_dir_all(ws.join(".git/hooks")).expect("carve-out");
		fs::create_dir(ws.join("sub")).expect("subdirectory");
		symlink(ws.join("sub"), outside.join("alias")).expect("alias");
		symlink(ws.join(".git/hooks"), outside.join("hooks")).expect("alias of a protected one");
		symlink(&outside, ws.join("out")).expect("link out of the workspace");
		let settings =
			SandboxSettings { exclude_tmpdir: true, exclude_slash_tmp: true, ..workspace_settings() };
		let policy = policy_parts(&settings, &ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let judge = |name: &str| {
			let path = PathBuf::from(format!("{}/{name}", outside.display()));
			policy.check_write(&path).is_ok()
		};
		for admitted in ["alias/.", "alias/", "alias/./", "alias/new"] {
			assert!(judge(admitted), "{admitted} is refused");
		}
		for refused in ["alias", "hooks/.", "hooks/", "hooks", "./", "."] {
			assert!(!judge(refused), "{refused} is admitted");
		}
		for refused in ["out/.", "out/"] {
			let path = PathBuf::from(format!("{}/{refused}", ws.display()));
			assert!(policy.check_write(&path).is_err(), "{refused} is admitted");
		}
	}

	/// The same through the shell: builtins work in a directory entered through
	/// a link, and none of them removes or replaces that link in any spelling.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_builtins_work_behind_a_link_and_leave_it() {
		use std::os::unix::fs::symlink;

		if !live_bubblewrap_available() {
			return;
		}
		let mut wrong = Vec::new();
		for (script, works) in [
			("touch .", true),
			("mktemp ./x.XXXX", true),
			("mktemp x.XXXX", true),
			("mktemp -d x.XXXX", true),
			("sort -T . file", true),
			("touch new", true),
			("rm $ALIAS", false),
			("rm $ALIAS/", false),
			("rm $ALIAS/.", false),
			("rm -rf $ALIAS", false),
			("mv $ALIAS moved", false),
			("mv $ALIAS/ moved", false),
			("mv $ALIAS/. moved", false),
			("mv -T file $ALIAS", false),
			("mv -T file $ALIAS/", false),
			("ln -sfn file $ALIAS", false),
			("ln -sfn file $ALIAS/", false),
			("ln -sfT file $ALIAS/.", false),
		] {
			let root = tempfile::tempdir().expect("root");
			let base = root.path().canonicalize().expect("canonical root");
			let workspace = base.join("workspace");
			fs::create_dir_all(workspace.join("sub")).expect("subdirectory");
			fs::write(workspace.join("sub/file"), "b\na\n").expect("file");
			let alias = base.join("alias");
			symlink("workspace/sub", &alias).expect("alias");
			let host = crate::exec::ExecHost::new();
			host.configure_sandbox(
				&SandboxSettings {
					network_mode: SandboxNetworkMode::Disabled,
					exclude_tmpdir: true,
					exclude_slash_tmp: true,
					..workspace_settings()
				},
				&workspace,
			);
			let script = format!(
				"ALIAS={alias}; cd {alias} && {script} && echo it-worked",
				alias = alias.display()
			);
			let (_, output) = run_in_session(&host, &workspace, &script).await;
			let kept = fs::read_link(&alias).is_ok_and(|to| to == Path::new("workspace/sub"));
			if output.contains("it-worked") != works || !kept {
				wrong.push(format!("link kept: {kept}; {script}\n{output}"));
			}
		}
		assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	}

	/// An approval is of use: the command that was refused on a protected link
	/// does its work in the rerun, and nothing beside it.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_an_approved_command_replaces_its_link_only() {
		use std::os::unix::fs::symlink;

		if !live_bubblewrap_available() {
			return;
		}
		let mut wrong = Vec::new();
		for command in ["rm L", "mv file L", "ln -sf file L", "echo x | tee L"] {
			for beside in ["", "; rm .git/hooks/other", "; touch .git/new", "; /bin/touch .git/new"] {
				let root = tempfile::tempdir().expect("root");
				let workspace = root.path().canonicalize().expect("canonical root");
				fs::create_dir_all(workspace.join(".git/hooks")).expect("carve-out");
				fs::write(workspace.join("file"), "").expect("file");
				let link = workspace.join(".git/hooks/pre-commit");
				symlink("../../missing", &link).expect("hook");
				symlink("../../missing", workspace.join(".git/hooks/other")).expect("other hook");
				let host = crate::exec::ExecHost::new();
				host.configure_sandbox(
					&SandboxSettings {
						network_mode: SandboxNetworkMode::Disabled,
						exclude_tmpdir: true,
						exclude_slash_tmp: true,
						..workspace_settings()
					},
					&workspace,
				);
				let (route, inbox) =
					omp_contract::ApprovalRoute::new(Arc::new(omp_contract::ApprovalBook::new()), None);
				host.bind_sandbox_approval_route(Some(route));
				let approver = tokio::spawn(async move {
					let request = inbox.recv().await.expect("an approval is asked for");
					let asked = request.ticket.reasons[0].subject.clone();
					request
						.respond(omp_contract::ApprovalDecision {
							approved:   true,
							scope:      omp_contract::ApprovalScope::Once,
							source:     omp_contract::ApprovalSource::User,
							decided_by: None,
							reason:     None,
							audited:    false,
						})
						.expect("answer");
					asked
				});
				let script = format!(
					"set -e; {}; echo it-worked{beside}",
					command.replace('L', ".git/hooks/pre-commit")
				);
				let (_, output) = run_in_session(&host, &workspace, &script).await;
				let asked = tokio::time::timeout(std::time::Duration::from_secs(5), approver)
					.await
					.map_or_else(|_| sf!("nothing"), |asked| asked.expect("approver"));
				let expected = sf!("write {} (the link itself)", link.display());
				let intact = fs::read_link(workspace.join(".git/hooks/other")).is_ok()
					&& !workspace.join(".git/new").exists();
				if !output.contains("it-worked") || !intact || asked != expected {
					wrong.push(format!("intact: {intact}; asked: {asked}; {script}\n{output}"));
				}
			}
		}
		assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	}

	/// An approval lets one command run again. It must not let that run replace
	/// links nobody was asked about, only because they lead into the approved
	/// scope. The link the refused command named is the one the user saw.
	#[cfg(unix)]
	#[test]
	fn an_approval_covers_no_other_link_into_its_scope() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let outside = tempfile::tempdir().expect("outside");
		let ws = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let outside = fs::canonicalize(outside.path()).expect("canonical directory");
		let shared = outside.join("shared");
		fs::create_dir(&shared).expect("shared directory");
		fs::create_dir_all(ws.join(".git/hooks")).expect("carve-out");
		fs::write(shared.join("hook"), "").expect("link target");
		let hook = ws.join(".git/hooks/pre-commit");
		let tool = outside.join("tool");
		symlink(shared.join("hook"), &hook).expect("hook");
		symlink(shared.join("hook"), &tool).expect("tool");
		symlink(shared.join("hook"), shared.join("alias")).expect("link in the scope");
		symlink(shared.join("hook"), ws.join("link")).expect("link in the workspace");
		let settings =
			SandboxSettings { exclude_tmpdir: true, exclude_slash_tmp: true, ..workspace_settings() };
		let approved = |denied: &Path| approve_write(&settings, &ws, denied).1.file_policy;

		// The missing file makes the whole directory the approved scope.
		let policy = approved(&shared.join("new"));
		for admitted in
			[shared.join("new"), shared.join("hook"), shared.join("alias"), ws.join("link")]
		{
			assert!(policy.check_write(&admitted).is_ok(), "{} is refused", admitted.display());
		}
		for link in [&hook, &tool] {
			let denied = policy
				.check_write(link)
				.expect_err("a link nobody was asked about");
			assert_eq!(&denied.path, link);
		}

		// The user was asked about `tool`, so its approval must be of use.
		let policy = approved(&tool);
		assert!(policy.check_write(&tool).is_ok());
		assert!(policy.check_write(&hook).is_err());

		// A link to a missing file asks for the directory of that file, never for
		// the one that holds the link.
		let dangling = outside.join("dangling");
		symlink(shared.join("missing"), &dangling).expect("dangling link");
		let policy = approved(&dangling);
		assert!(policy.check_write(&dangling).is_ok());
		assert!(policy.check_write(&shared.join("missing")).is_ok());
		assert!(policy.check_write(&outside.join("beside")).is_err());
		assert!(policy.check_write(&hook).is_err());
	}

	/// A denial that names the writable root in another case was kept in process
	/// but left out of the kernel policy, so a command could write there.
	#[cfg(target_os = "macos")]
	#[test]
	fn a_write_deny_reaches_the_kernel_policy_under_another_name() {
		let sandbox = tempfile::tempdir().expect("sandbox");
		let base = fs::canonicalize(sandbox.path()).expect("canonical directory");
		let workspace = base.join("repo");
		let secret = workspace.join("secret");
		fs::create_dir_all(&secret).expect("denied directory");
		let respelled = base.join("REPO/Secret");
		assert!(
			fs::metadata(&respelled).is_ok(),
			"control: this test needs a volume that ignores case"
		);
		let settings = SandboxSettings {
			write_deny: vec![Str::from(respelled.to_string_lossy().as_ref())],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..workspace_settings()
		};
		let parts =
			policy_parts(&settings, &workspace, WriteMode::Scoped, None, None).expect("policy");
		assert!(parts.file_policy.check_write(&secret.join("key")).is_err());
		let spec = format!("{:?}", parts.spec);
		let denied = spec
			.split_once("write_deny: [")
			.and_then(|(_, rest)| rest.split_once(']'))
			.expect("the denials of the kernel policy")
			.0;
		assert!(denied.contains(&format!("{secret:?}")), "{denied}");
	}

	/// See `protected_path_in_scope_stays_denied_when_it_contains_a_writable_root`;
	/// here the outer writable root is configured in another case.
	#[cfg(target_os = "macos")]
	#[test]
	fn a_protected_path_stays_denied_in_a_root_configured_in_another_case() {
		let sandbox = tempfile::tempdir().expect("sandbox");
		let base = fs::canonicalize(sandbox.path()).expect("canonical directory");
		let protected = base.join("outer/protected");
		let workspace = protected.join("nested");
		fs::create_dir_all(&workspace).expect("nested workspace");
		let outer = base.join("OUTER");
		assert!(fs::metadata(&outer).is_ok(), "control: this test needs a volume that ignores case");
		let settings = SandboxSettings {
			writable_roots: vec![Str::from(outer.to_string_lossy().as_ref())],
			protected_write_paths: vec![protected],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..workspace_settings()
		};
		let policy = policy_parts(&settings, &workspace, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_write(&outer.join("other")).is_ok());
		assert!(policy.check_write(&outer.join("protected/store")).is_err());
	}

	#[test]
	fn denied_carve_out_also_protects_its_strict_ancestors() {
		let workspace = tempfile::tempdir().expect("workspace");
		fs::create_dir(workspace.path().join(".git")).expect("carve-out");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(policy.check_write(workspace.path()).is_err());
		assert!(policy.check_write(&workspace.path().join("src")).is_ok());
	}

	#[test]
	fn parent_escape_is_resolved_before_root_matching() {
		let sandbox = tempfile::tempdir().expect("sandbox");
		let workspace = sandbox.path().join("workspace");
		fs::create_dir(&workspace).expect("workspace root");
		let settings = workspace_settings();
		let policy = policy_parts(&settings, &workspace, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		// `..` traversal resolves before matching: the target lands in the
		// denied `.git` carve-out even though the lexical path never names it.
		let escaped = workspace.join("missing/../.git/config");
		assert!(policy.check_write(&escaped).is_err());
		// The sibling resolved the same way stays writable.
		assert!(
			policy
				.check_write(&workspace.join("missing/../kept.txt"))
				.is_ok()
		);
	}
	#[cfg(unix)]
	#[test]
	fn symlink_escape_is_resolved_before_root_matching() {
		use std::os::unix::fs::symlink;

		let sandbox = tempfile::tempdir().expect("sandbox");
		let workspace = sandbox.path().join("workspace");
		fs::create_dir(&workspace).expect("workspace root");
		fs::create_dir(workspace.join(".git")).expect("carve-out root");
		symlink(workspace.join(".git"), workspace.join("link")).expect("escape symlink");
		let policy = policy_parts(&workspace_settings(), &workspace, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		// The symlink resolves into the denied carve-out before matching.
		assert!(policy.check_write(&workspace.join("link/config")).is_err());
	}

	/// The grants store and the user extension root are denied to sandboxed
	/// writes even under a writable root, whether they exist yet or not; only
	/// absolute paths are accepted.
	/// The config root is a protected write path even under a writable
	/// workspace: `config.cfg` and the profile directory are refused by the
	/// sandbox policy, and a sibling file stays writable (ADR 0072 D5, T9).
	#[test]
	fn sandbox_denies_writes_to_the_config_root_under_the_workspace() {
		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let config_root = root.join(".o2");
		let profile = config_root.join("profiles/work");
		fs::create_dir_all(&profile).expect("profile directory");
		fs::write(config_root.join("config.cfg"), "").expect("config.cfg");
		let settings = SandboxSettings {
			protected_write_paths: vec![config_root.clone(), profile.clone()],
			..SandboxSettings::default()
		};
		let parts = policy_parts(&settings, &root, WriteMode::Scoped, None, None).expect("policy");
		for denied in [
			config_root.join("config.cfg"),
			config_root.join("new.cfg"),
			config_root.join("agent/skill.md"),
			profile.join("config.cfg"),
		] {
			assert!(
				parts.file_policy.check_write(&denied).is_err(),
				"allowed a write to {}",
				denied.display()
			);
		}
		assert!(parts.file_policy.check_write(&root.join("src.rs")).is_ok());
	}

	#[test]
	fn sandbox_denies_write_to_protected_paths() {
		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let store = root.join("data/ext");
		fs::create_dir_all(&store).expect("store");
		fs::write(store.join("grants.toml"), "").expect("grants file");
		let protected_file = root.join("protected.toml");
		fs::write(&protected_file, "").expect("protected file");
		let missing = root.join("config/agent/extensions");
		let protected = vec![store.clone(), protected_file.clone(), missing.clone()];
		let settings =
			SandboxSettings { protected_write_paths: protected.clone(), ..SandboxSettings::default() };
		let parts = policy_parts(&settings, &root, WriteMode::Scoped, None, None).expect("policy");
		for denied in [
			store.join("grants.toml"),
			store.join("new.toml"),
			store.clone(),
			protected_file.clone(),
			missing.clone(),
			missing.join("evil/manifest.toml"),
		] {
			assert!(
				parts.file_policy.check_write(&denied).is_err(),
				"allowed a write to {}",
				denied.display()
			);
		}
		assert!(
			parts
				.file_policy
				.check_write(&root.join("src/new.rs"))
				.is_ok(),
			"denied an ordinary workspace write"
		);
		let relative = SandboxSettings {
			protected_write_paths: vec![PathBuf::from("relative/ext")],
			..workspace_settings()
		};
		assert!(
			policy_parts(&relative, &root, WriteMode::Scoped, None, None).is_err(),
			"a relative protected path was accepted"
		);
		if native_backend() {
			let settings =
				SandboxSettings { protected_write_paths: protected, ..workspace_settings() };
			ExecSandbox::compile(&settings, &root, true, SandboxConsumer::Probe)
				.expect("native policy with protected paths");
		}
	}

	/// The credential store files are owner-protected from reads as well as
	/// writes, whether or not they exist yet, and a neighbouring file or the
	/// grants store stays readable.
	#[test]
	fn sandbox_denies_read_of_the_credential_store_files() {
		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let data = root.join("data");
		fs::create_dir_all(data.join("ext")).expect("store");
		fs::write(data.join("credentials.db"), "database").expect("database");
		fs::write(data.join("credentials.key"), "key").expect("key");
		fs::write(data.join("notes.txt"), "notes").expect("neighbour");
		fs::write(data.join("ext/grants.toml"), "grants").expect("grants");
		let mut protected = vec![data.join("ext")];
		protected.extend(crate::exec_settings::credential_store_paths(&data));
		let settings =
			SandboxSettings { protected_write_paths: protected.clone(), ..SandboxSettings::default() };
		let policy = policy_parts(&settings, &root, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		for secret in [
			data.join("credentials.db"),
			data.join("credentials.key"),
			// Neither exists: the deny is by spelling, like a missing carve-out.
			data.join("credentials.db-wal"),
			data.join("credentials.db-journal"),
		] {
			let denied = policy
				.check_read(&secret)
				.expect_err("a credential store file was readable");
			assert_eq!(denied.access, PathAccess::Read, "{}", secret.display());
			assert!(policy.check_write(&secret).is_err(), "writable: {}", secret.display());
		}
		assert!(policy.open(&data.join("credentials.key"), READ).is_err());
		for readable in [data.join("notes.txt"), data.join("ext/grants.toml")] {
			assert!(
				policy.check_read(&readable).is_ok(),
				"denied a read of {}, which is not a credential store file",
				readable.display()
			);
		}
		if native_backend() {
			let settings =
				SandboxSettings { protected_write_paths: protected, ..workspace_settings() };
			ExecSandbox::compile(&settings, &root, true, SandboxConsumer::Probe)
				.expect("native policy with the credential store protected");
		}
	}

	/// ADR 0053 D6-G13 item 11: no sandboxed command reads an evidence store.
	/// The rest of `<data>/adw` stays readable, as before.
	#[test]
	fn agent_cannot_read_the_evidence_store() {
		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let data = root.join("data");
		let store = data.join("adw/runs/01RUN.blobs/blobs/ab/cd");
		fs::create_dir_all(&store).expect("store");
		fs::create_dir_all(data.join("adw/delegated")).expect("neighbour directory");
		fs::write(store.join("abcd"), "sealed").expect("blob");
		fs::write(data.join("adw/delegated/turn.oms"), "journal").expect("neighbour");
		let settings = SandboxSettings {
			protected_write_paths: crate::exec_settings::protected_write_paths(
				&data,
				&root.join("home"),
			),
			..SandboxSettings::default()
		};
		let policy = policy_parts(&settings, &root, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		for closed in [
			store.join("abcd"),
			data.join("adw/runs"),
			// Neither exists yet: the deny goes by the spelling.
			data.join("adw/runs/01LATER.blobs"),
			data.join("adw/runs/01LATER.retention"),
		] {
			let denied = policy
				.check_read(&closed)
				.expect_err("a run's evidence was readable");
			assert_eq!(denied.access, PathAccess::Read, "{}", closed.display());
			assert!(policy.check_write(&closed).is_err(), "writable: {}", closed.display());
		}
		assert!(
			policy
				.check_read(&data.join("adw/delegated/turn.oms"))
				.is_ok(),
			"the control: a file beside the runs stays readable"
		);
		if native_backend() {
			let settings = SandboxSettings {
				protected_write_paths: settings.protected_write_paths,
				..workspace_settings()
			};
			ExecSandbox::compile(&settings, &root, true, SandboxConsumer::Probe)
				.expect("native policy with the evidence stores closed");
		}
	}

	/// A link inside the workspace aimed at the key is judged by its target.
	#[cfg(unix)]
	#[test]
	fn a_link_into_the_credential_store_stays_unreadable() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let data = root.join("data");
		fs::create_dir_all(&data).expect("data");
		fs::write(data.join("credentials.key"), "key").expect("key");
		symlink(data.join("credentials.key"), root.join("innocent")).expect("link");
		let settings = SandboxSettings {
			protected_write_paths: crate::exec_settings::credential_store_paths(&data),
			..SandboxSettings::default()
		};
		let policy = policy_parts(&settings, &root, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_read(&root.join("innocent")).is_err());
		assert!(policy.open(&root.join("innocent"), READ).is_err());
	}

	/// A relative credential store path is refused like any relative protected
	/// path, rather than being resolved against the process directory.
	#[test]
	fn a_relative_credential_store_path_is_refused() {
		let workspace = tempfile::tempdir().expect("workspace");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let relative = SandboxSettings {
			protected_write_paths: vec![PathBuf::from("data/credentials.key")],
			..workspace_settings()
		};
		assert!(
			policy_parts(&relative, &root, WriteMode::Scoped, None, None).is_err(),
			"a relative credential path was accepted"
		);
	}

	/// A denial that names an owner-protected location, or whose approved scope
	/// would contain one, offers no amendment; an ordinary denial, and a read of
	/// a protected location that is readable by default, still do.
	#[test]
	fn an_owner_protected_location_offers_no_amendment() {
		let tree = tempfile::tempdir().expect("tree");
		let root = fs::canonicalize(tree.path()).expect("canonical tree");
		let data = root.join("data");
		fs::create_dir_all(data.join("ext")).expect("store");
		fs::write(data.join("credentials.key"), "key").expect("key");
		fs::write(data.join("ext/grants.toml"), "").expect("grants");
		let elsewhere = tempfile::tempdir().expect("elsewhere");
		let elsewhere = fs::canonicalize(elsewhere.path()).expect("canonical elsewhere");
		let mut protected = vec![data.join("ext")];
		protected.extend(crate::exec_settings::credential_store_paths(&data));
		let settings =
			SandboxSettings { protected_write_paths: protected, ..SandboxSettings::default() };
		let reaches = |path: &Path, scope: &Path, access| {
			amendment_reaches_owner_protected(&settings, path, scope, access, &|_| ())
		};
		let (read, write) = (ApprovedPathAccess::Read, ApprovedPathAccess::Write);

		// The denial names a protected location, existing or not.
		for (path, access) in [
			(data.join("ext/grants.toml"), write),
			(data.join("ext/new/deeper"), write),
			(data.join("credentials.key"), write),
			(data.join("credentials.key"), read),
			(data.join("credentials.db-wal"), read),
		] {
			assert!(reaches(&path, &path, access), "offered an amendment for {}", path.display());
		}
		// The denial names a neighbour, but its scope is an ancestor holding the store.
		assert!(reaches(&root.join("newdir/file"), &root, write), "a scope containing the store");
		assert!(reaches(&data.join("missing-key"), &data, read), "a read scope holding the key");

		// Everything else still offers its amendment.
		assert!(!reaches(&elsewhere.join("file"), &elsewhere, write), "an ordinary write");
		assert!(!reaches(&elsewhere.join("file"), &elsewhere, read), "an ordinary read");
		let grants = data.join("ext/grants.toml");
		assert!(!reaches(&grants, &grants, read), "the grants store is readable by default");
		assert!(!reaches(&data.join("notes.txt"), &data.join("notes.txt"), read), "a neighbour");
	}

	/// A link aimed at the key is judged by its target, so a denial that names
	/// the link offers no amendment either.
	#[cfg(unix)]
	#[test]
	fn a_link_to_a_credential_store_file_offers_no_amendment() {
		use std::os::unix::fs::symlink;

		let tree = tempfile::tempdir().expect("tree");
		let root = fs::canonicalize(tree.path()).expect("canonical tree");
		let data = root.join("data");
		fs::create_dir_all(&data).expect("data");
		fs::write(data.join("credentials.key"), "key").expect("key");
		symlink(data.join("credentials.key"), root.join("innocent")).expect("link");
		let settings = SandboxSettings {
			protected_write_paths: crate::exec_settings::credential_store_paths(&data),
			..SandboxSettings::default()
		};
		let link = root.join("innocent");
		assert!(amendment_reaches_owner_protected(
			&settings,
			&link,
			&link,
			ApprovedPathAccess::Read,
			&|_| ()
		));
	}

	/// With nothing protected, no amendment is refused on this ground.
	#[test]
	fn without_protected_locations_every_amendment_is_offered() {
		let tree = tempfile::tempdir().expect("tree");
		let root = fs::canonicalize(tree.path()).expect("canonical tree");
		assert!(!amendment_reaches_owner_protected(
			&SandboxSettings::default(),
			&root.join("file"),
			&root,
			ApprovedPathAccess::Write,
			&|_| ()
		));
	}

	/// A protected location that contains the workspace cannot be denied without
	/// denying every in-process write the workspace needs. Admission already
	/// withholds control grants for it, so the file lane keeps the workspace
	/// writable while a protected location inside the workspace stays denied.
	#[test]
	fn workspace_under_a_protected_path_keeps_in_process_writes() {
		let dir = tempfile::tempdir().expect("base");
		let base = fs::canonicalize(dir.path()).expect("canonical base");
		let extension_root = base.join("config/agent/extensions");
		let workspace = extension_root.join("my-extension");
		let inner_store = workspace.join("data/ext");
		fs::create_dir_all(&inner_store).expect("workspace under the protected root");
		let settings = SandboxSettings {
			protected_write_paths: vec![extension_root, inner_store.clone()],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};

		let parts =
			policy_parts(&settings, &workspace, WriteMode::Scoped, None, None).expect("policy");
		assert!(
			parts
				.file_policy
				.check_write(&workspace.join("src/lib.rs"))
				.is_ok(),
			"denied an ordinary write in a workspace under a protected path"
		);
		assert!(
			parts
				.file_policy
				.check_write(&inner_store.join("grants.toml"))
				.is_err(),
			"a protected location inside the workspace must stay denied"
		);
	}

	/// Scoped writes already refuse existing and future siblings of a nested
	/// workspace.
	#[test]
	fn adw_workspace_sandbox_denies_sibling_run_journals() {
		let dir = tempfile::tempdir().expect("base");
		let base = fs::canonicalize(dir.path()).expect("base");
		let adw = base.join("data/adw");
		let workspace = adw.join("project");
		let runs = adw.join("runs");
		fs::create_dir_all(&workspace).expect("workspace");
		fs::create_dir_all(&runs).expect("runs");
		let settings = SandboxSettings {
			protected_write_paths: vec![adw.clone()],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		let parts =
			policy_parts(&settings, &workspace, WriteMode::Scoped, None, None).expect("policy");
		assert!(
			parts
				.file_policy
				.check_write(&workspace.join("file"))
				.is_ok()
		);
		assert!(
			parts
				.file_policy
				.check_write(&runs.join("run.oms"))
				.is_err()
		);
		assert!(
			parts
				.file_policy
				.check_write(&adw.join("future/run.oms"))
				.is_err()
		);
	}

	/// A protected location that contains a writable root is skipped only while
	/// it is itself outside every writable root. When the workspace already
	/// covers it, the deny stays, so a sibling of the nested root is not left
	/// writable.
	#[test]
	fn protected_path_in_scope_stays_denied_when_it_contains_a_writable_root() {
		let dir = tempfile::tempdir().expect("base");
		let base = fs::canonicalize(dir.path()).expect("canonical base");
		let outer = base.join("outer");
		let protected = outer.join("ext");
		let nested_root = protected.join("dev");
		fs::create_dir_all(&nested_root).expect("nested writable root");
		fs::create_dir_all(protected.join("other")).expect("sibling of the nested root");
		let settings = SandboxSettings {
			writable_roots: vec![Str::from(nested_root.to_string_lossy().as_ref())],
			protected_write_paths: vec![protected.clone()],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};

		let parts = policy_parts(&settings, &outer, WriteMode::Scoped, None, None).expect("policy");
		assert!(
			parts
				.file_policy
				.check_write(&outer.join("src/lib.rs"))
				.is_ok(),
			"denied an ordinary write in the workspace"
		);
		assert!(
			parts
				.file_policy
				.check_write(&protected.join("other/x"))
				.is_err(),
			"a protected path inside the workspace must stay denied beside a nested writable root"
		);
	}
	#[cfg(unix)]
	#[test]
	fn external_target_carve_out_keeps_its_logical_kernel_deny_in_scope() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let external = tempfile::tempdir().expect("external");
		symlink(external.path(), workspace.path().join(".git")).expect("carve-out symlink");
		let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
		let mut spec = SandboxSpec::new(std::env::current_exe().expect("current test executable"));
		spec.set_write(WriteMode::Scoped);
		spec.allow_write(&root).expect("write scope");
		record_write_deny(
			&mut spec,
			std::slice::from_ref(&root),
			&mut Vec::new(),
			WriteMode::Scoped,
			workspace.path().join(".git"),
		)
		.expect("logical carve-out");
		let error = omp_sandbox::Runner::for_backend(omp_sandbox::Backend::Bubblewrap)
			.compile(&spec)
			.expect_err("logical carve-out symlink must fail closed");
		assert!(
			matches!(error, omp_sandbox::SandboxError::ProtectedWriteDenySymlink { .. }),
			"unexpected error: {error:?}"
		);
	}

	#[cfg(unix)]
	#[test]
	fn protected_open_rejects_symlink_traversal_without_opening_target() {
		use std::os::unix::fs::symlink;

		let root = tempfile::tempdir().expect("root");
		let outside = tempfile::tempdir().expect("outside");
		let workspace = root.path().join("workspace");
		fs::create_dir(&workspace).expect("workspace");
		let target = outside.path().join("must-not-open");
		symlink(outside.path(), workspace.join("link")).expect("symlink");
		let policy = policy_parts(&workspace_settings(), &workspace, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(
			policy
				.open(&workspace.join("link/must-not-open"), OpenRequest {
					access:      PathAccess::Truncate,
					create_mode: 0o666,
				},)
				.is_err()
		);
		assert!(!target.exists());
	}
	#[cfg(unix)]
	#[test]
	fn protected_open_refuses_a_write_walk_through_a_link_before_parent_components() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let ws = workspace.path();
		fs::create_dir_all(ws.join("sub/dir")).expect("link target");
		symlink(ws.join("sub/dir"), ws.join("link")).expect("link");
		let policy = policy_parts(&workspace_settings(), ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		let request = ws.join("link/../new");
		// Builtin writes resolve the link and judge the writable target.
		assert!(policy.check_write(&request).is_ok());
		// A redirection never writes through a link, even one that `..` removes
		// from the collapsed spelling.
		for access in [PathAccess::Truncate, PathAccess::ReadWrite] {
			assert!(
				policy
					.open(&request, OpenRequest { access, create_mode: 0o666 })
					.is_err()
			);
		}
		assert!(!ws.join("sub/new").exists());
		assert!(!ws.join("new").exists());
	}
	#[cfg(unix)]
	#[test]
	fn policy_open_uses_the_requested_creation_mode() {
		use std::os::unix::fs::PermissionsExt as _;

		let workspace = tempfile::tempdir().expect("workspace");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		let path = workspace.path().join("private");
		policy
			.open(&path, OpenRequest { access: PathAccess::Truncate, create_mode: 0o600 })
			.expect("create through policy");
		assert_eq!(fs::metadata(path).expect("metadata").permissions().mode() & 0o777, 0o600);
	}

	#[cfg(unix)]
	#[test]
	fn frozen_scope_rejects_replaced_existing_ancestor() {
		let root = tempfile::tempdir().expect("root");
		let scope = root.path().join("approved");
		fs::create_dir(&scope).expect("scope");
		let frozen =
			ApprovedPathScope::capture(&scope.join("not-yet-created"), ApprovedPathAccess::Write)
				.expect("freeze scope");
		fs::remove_dir(&scope).expect("remove scope");
		fs::create_dir(&scope).expect("replace scope");
		assert!(frozen.verify().is_err());
	}

	/// A missing path is approved through the nearest directory that exists.
	/// When that is the workspace, the approval of `.omp/x` is about `.omp`,
	/// and says nothing of `.git`, which stays protected.
	#[cfg(unix)]
	#[test]
	fn approving_a_missing_path_lifts_no_other_protection() {
		let root = tempfile::tempdir().expect("root");
		let base = fs::canonicalize(root.path()).expect("canonical root");
		let ws = base.join("ws");
		fs::create_dir_all(ws.join(".git/hooks")).expect("carve-out");
		fs::create_dir(ws.join("locked")).expect("write-denied directory");
		let settings = SandboxSettings {
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			write_deny: vec![Str::from(ws.join("locked").to_str().expect("a UTF-8 path"))],
			..workspace_settings()
		};
		let kept = [ws.join(".git/hooks/x"), ws.join(".agents/x"), ws.join("locked/x")];
		for (requested, scope, others) in [
			(ws.join(".omp/x"), &ws, [ws.join(".omp/deep/y"), ws.join("src")]),
			// Outside the workspace, in the directory that holds it.
			(base.join("beside/x"), &base, [base.join("beside/deep/y"), ws.join("src")]),
		] {
			let (label, parts) = approve_write(&settings, &ws, &requested);
			assert_eq!(label, sf!("write {}", scope.display()), "the prompt stays as it was");
			let policy = &parts.file_policy;
			for path in others.iter().chain([&requested]) {
				assert!(policy.check_write(path).is_ok(), "{label} refuses {}", path.display());
			}
			for path in &kept {
				assert!(policy.check_write(path).is_err(), "{label} admits {}", path.display());
			}
			let spec = format!("{:?}", parts.spec);
			assert!(spec.contains("write_override: []"), "the kernel reopens {label}: {spec}");
			assert!(spec.contains(&format!("{:?}", ws.join(".git"))), "the kernel keeps .git: {spec}");
		}
		// The control: a path in a protected directory that exists.
		let (label, parts) = approve_write(&settings, &ws, &kept[0]);
		assert_eq!(label, sf!("write {}", ws.join(".git/hooks").display()));
		assert!(parts.file_policy.check_write(&kept[0]).is_ok());
		assert!(parts.file_policy.check_write(&kept[1]).is_err());
	}

	/// The same through the shell and the kernel: the approved command makes its
	/// file, and neither a builtin nor a program changes `.git` beside it.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_an_approved_missing_path_keeps_git_protected() {
		if !live_bubblewrap_available() {
			return;
		}
		let mut wrong = Vec::new();
		for (beside, works) in [
			("true", true),
			("echo bad >> .git/hooks/x", false),
			("/bin/sh -c 'echo bad >> .git/hooks/x'", false),
		] {
			let root = tempfile::tempdir().expect("root");
			let workspace = root.path().canonicalize().expect("canonical root");
			fs::create_dir_all(workspace.join(".git/hooks")).expect("carve-out");
			fs::write(workspace.join(".git/hooks/x"), "hook\n").expect("hook");
			let host = crate::exec::ExecHost::new();
			host.configure_sandbox(
				&SandboxSettings {
					network_mode: SandboxNetworkMode::Disabled,
					exclude_tmpdir: true,
					exclude_slash_tmp: true,
					..workspace_settings()
				},
				&workspace,
			);
			let (route, inbox) =
				omp_contract::ApprovalRoute::new(Arc::new(omp_contract::ApprovalBook::new()), None);
			host.bind_sandbox_approval_route(Some(route));
			let approver = tokio::spawn(async move {
				let request = inbox.recv().await.expect("an approval is asked for");
				request
					.respond(omp_contract::ApprovalDecision {
						approved:   true,
						scope:      omp_contract::ApprovalScope::Once,
						source:     omp_contract::ApprovalSource::User,
						decided_by: None,
						reason:     None,
						audited:    false,
					})
					.expect("answer");
			});
			let script =
				format!("set -e; mkdir -p .omp; echo made > .omp/x; {beside}; echo it-worked");
			let (_, output) = run_in_session(&host, &workspace, &script).await;
			approver.abort();
			let made = workspace.join(".omp/x").exists();
			let hook = fs::read_to_string(workspace.join(".git/hooks/x")).expect("hook");
			if output.contains("it-worked") != works || !made || hook != "hook\n" {
				wrong.push(format!("made: {made}; hook: {hook:?}; {script}\n{output}"));
			}
		}
		assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	}

	#[cfg(unix)]
	#[test]
	fn dangling_symlink_is_followed_into_a_future_carve_out_path() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		fs::create_dir(workspace.path().join(".git")).expect("carve-out root");
		symlink(".git/new", workspace.path().join("link")).expect("dangling redirect");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(
			policy
				.check_write(&workspace.path().join("link/config"))
				.is_err()
		);
	}
	#[cfg(unix)]
	#[test]
	fn resolution_errors_fail_closed() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		symlink("loop", workspace.path().join("loop")).expect("symlink loop");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(
			policy
				.check_write(&workspace.path().join("loop/file"))
				.is_err()
		);
	}

	#[cfg(unix)]
	#[test]
	fn carve_out_symlink_protects_literal_and_resolved_target() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		fs::create_dir(workspace.path().join("metadata")).expect("metadata target");
		symlink("metadata", workspace.path().join(".omp")).expect("carve-out symlink");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(policy.check_write(&workspace.path().join(".omp")).is_err());
		assert!(
			policy
				.check_write(&workspace.path().join("metadata/state"))
				.is_err()
		);
	}

	#[test]
	fn gitdir_pointer_protects_referenced_directory() {
		let workspace = tempfile::tempdir().expect("workspace");
		fs::create_dir(workspace.path().join("metadata")).expect("metadata target");
		fs::write(workspace.path().join(".git"), "gitdir: metadata\n").expect("gitdir pointer");
		let policy =
			policy_parts(&workspace_settings(), workspace.path(), WriteMode::Scoped, None, None)
				.expect("policy")
				.file_policy;
		assert!(
			policy
				.check_write(&workspace.path().join("metadata/config"))
				.is_err()
		);
	}
	#[cfg(unix)]
	#[test]
	fn symlinked_writable_root_protects_its_symlinked_metadata_entry() {
		use std::os::unix::fs::symlink;

		let workspace = tempfile::tempdir().expect("workspace");
		let real = tempfile::tempdir().expect("real root");
		let external = tempfile::tempdir().expect("external metadata");
		let logical = workspace.path().join("logical");
		symlink(real.path(), &logical).expect("logical root");
		symlink(external.path(), real.path().join(".git")).expect("metadata link");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			writable_roots: vec![Str::from(logical.to_string_lossy().as_ref())],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(
			policy
				.check_write(&real.path().join(".git/config"))
				.is_err()
		);
	}
	#[test]
	fn gitdir_target_in_later_writable_root_stays_protected() {
		let workspace = tempfile::tempdir().expect("workspace");
		let later = tempfile::tempdir().expect("later root");
		let target = later.path().join("metadata");
		fs::create_dir(&target).expect("gitdir target");
		fs::write(workspace.path().join(".git"), format!("gitdir: {}\n", target.display()))
			.expect("gitdir pointer");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			writable_roots: vec![Str::from(later.path().to_string_lossy().as_ref())],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		let policy = policy_parts(&settings, workspace.path(), WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;
		assert!(policy.check_write(&target.join("config")).is_err());
	}
	#[test]
	fn scoped_policy_owns_broker_and_forces_loopback_proxy_environment() {
		let workspace = tempfile::tempdir().expect("workspace");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::ReadOnly,
			network_mode: SandboxNetworkMode::Scoped,
			allow_domains: vec![Str::new_static("example.test")],
			..SandboxSettings::default()
		};
		let proxy = ScopedProxy::start(&settings).expect("broker");
		let parts = policy_parts(&settings, workspace.path(), WriteMode::Deny, Some(&proxy), None)
			.expect("scoped policy");
		let wrapper = CommandWrapper::environment_only(&parts.spec);
		let env = wrapper
			.resolve_env([(OsString::from("HTTP_PROXY"), OsString::from("http://untrusted.invalid"))]);
		let expected_http = OsString::from(format!("http://127.0.0.1:{}", proxy.port()));
		let expected_socks = OsString::from(format!("socks5h://127.0.0.1:{}", proxy.port()));
		for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
			assert!(env.contains(&(OsString::from(name), expected_http.clone())));
		}
		for name in ["ALL_PROXY", "all_proxy"] {
			assert!(env.contains(&(OsString::from(name), expected_socks.clone())));
		}
		assert!(parts.spec_snapshot.contains("network=outbound"));
	}
}

#[cfg(test)]
mod scoped_relay_refusal_tests {
	use super::{
		ExecSandbox, SandboxConsumer, SandboxSettings, classify_unavailable, runs_unsandboxed,
	};

	/// Whether this host refuses the scoped relay's loopback step. Such a host
	/// refuses every session that relays scoped egress up front, so a test that
	/// expects one to compile asserts that refusal instead.
	pub(super) fn scoped_relay_refused() -> bool {
		omp_sandbox::scoped_relay_loopback().is_err()
	}

	/// Asserts that a scoped session compile on a refusing host is refused with
	/// the relay setup error.
	pub(super) fn assert_session_refused(settings: &SandboxSettings, workspace: &std::path::Path) {
		let refusal = ExecSandbox::compile(settings, workspace, true, SandboxConsumer::Session)
			.err()
			.expect("a refusing host refuses the scoped session up front");
		assert!(
			matches!(refusal, omp_sandbox::SandboxError::ScopedRelayUnavailable { .. }),
			"{refusal}"
		);
	}

	/// A host that refuses the relay's loopback step must refuse the command,
	/// never run it unsandboxed under approval.
	#[test]
	fn a_refused_scoped_relay_is_never_run_unsandboxed() {
		let refused = omp_sandbox::SandboxError::ScopedRelayUnavailable {
			backend: omp_sandbox::Backend::Bubblewrap,
			source:  std::io::Error::other(
				"bringing loopback up: Operation not permitted (os error 1)",
			),
		};
		assert!(!runs_unsandboxed(classify_unavailable(&refused)));
	}
}
