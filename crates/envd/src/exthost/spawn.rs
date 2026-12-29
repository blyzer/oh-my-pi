//! Extension-host child spawning over a dedicated CONTROL descriptor.

#[cfg(target_os = "macos")]
use std::ffi::CStr;
use std::{
	env,
	ffi::OsString,
	fs, io, mem,
	os::fd,
	path::{Path, PathBuf},
	process::Stdio,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use flume::Receiver;
#[cfg(unix)]
use nix::{sys::signal, unistd::Pid};
use omp_core::Str;
use omp_sandbox::{
	Backend, DegradationPolicy, EnvironmentSource, NetworkMode, PipeGuard, PreparedSandbox, Runner,
	SandboxError, SandboxSpec, WriteMode,
};
use pyo3::{
	prelude::*,
	types::{PyList, PyModule},
};
use thiserror::Error;
use tokio::{
	io::{AsyncRead, AsyncReadExt},
	net::UnixStream,
	process::{Child, Command},
	task, time,
};

use super::{
	cancel::{CancellationError, CancellationLadder, CancellationOutcome},
	control::{
		ControlAuthority, ControlAuthoritySnapshot, ControlConnectionIdentity, ControlHandle,
		ControlProtocolError, ControlRuntime, ControlRuntimeError,
	},
	dial::DialBroker,
};
use crate::{child_env::ChildEnv, worker::HostKey};

/// Hidden argv selector for one extension-host child.
pub const EXT_HOST_ARG: &str = "__omp-ext-host";
/// Environment variable carrying the inherited CONTROL descriptor number.
pub const CONTROL_FD_ENV: &str = "OMP_EXT_CONTROL_FD";
/// Environment variable naming the inherited descriptor on which a host asks
/// the parent for a DATA connection when its sandbox grants no socket path.
pub const DIAL_FD_ENV: &str = "OMP_EXT_ENV_DIAL_FD";
/// Fixed descriptor number of the dial socketpair end in the host.
pub const DIAL_FD: nix::libc::c_int = 4;
/// Fixed descriptor number of the CONTROL socketpair end in the host.
const CONTROL_FD: nix::libc::c_int = 3;
/// Environment variable carrying the extension-scoped DATA socket path.
pub const ENV_SOCKET_ENV: &str = "OMP_EXT_ENV_SOCKET";
/// Environment variable carrying the extension-private Python site tree.
pub const PY_SITE_ENV: &str = "OMP_PY_SITE";
/// Environment variable carrying the verified package snapshot JSON.
pub const PACKAGE_SNAPSHOT_ENV: &str = "OMP_EXT_PACKAGE_SNAPSHOT";
/// Environment variable carrying the admitted declaration manifest JSON.
pub const MANIFEST_SNAPSHOT_ENV: &str = "OMP_EXT_MANIFEST_SNAPSHOT";
/// Environment variable carrying manifest-ordered declaration modules as JSON.
pub const DECLARATION_MODULES_ENV: &str = "OMP_EXT_DECLARATION_MODULES";
/// Environment variable carrying the operator-admitted exact entry file.
pub const ENTRY_PATH_ENV: &str = "OMP_EXT_ENTRY_PATH";

/// One captured child output fragment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostLog {
	/// Stream which emitted the fragment.
	pub stream: HostLogStream,
	/// Raw output bytes; framing is intentionally not interpreted as CONTROL.
	pub bytes:  Vec<u8>,
}

/// Captured output source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostLogStream {
	/// Child standard output.
	Stdout,
	/// Child standard error.
	Stderr,
}

/// Spawn inputs authenticated before a child is reached.
#[derive(Clone, Debug)]
pub struct SpawnSpec {
	/// Isolated host identity `(layer, tier, unit)`; the existing `HostKey`
	/// calls the unit `extension`.
	pub key:                 HostKey,
	/// Same-binary executable to re-enter.
	pub executable:          PathBuf,
	/// Per-extension Python site tree.
	pub python_site:         PathBuf,
	/// Exact operator-admitted entry file loaded before symbolic imports.
	pub entry_path:          Option<PathBuf>,
	/// Scoped Environment DATA socket.
	pub env_socket:          PathBuf,
	/// Authoritative extension process working directory.
	pub current_dir:         Option<PathBuf>,
	/// Optional workspace root granted to declared local callback sinks.
	pub workspace_root:      Option<PathBuf>,
	/// Generation assigned to this newly spawned child.
	pub host_generation:     u64,
	/// Session generation shared with the CONTROL parent.
	pub session_generation:  u64,
	/// Verified package ownership snapshot encoded for the Python bootstrap.
	///
	/// `None` identifies an anonymous or development extension and installs an
	/// explicitly empty package snapshot in the child.
	pub package_snapshot:    Option<Str>,
	/// Admitted declaration manifest, never inferred from runtime registration.
	pub manifest_snapshot:   Str,
	/// Entry and declaration modules in deterministic manifest order.
	pub declaration_modules: Box<[Str]>,
}

/// Owned parent ends for an extension-host child.
pub struct SpawnedHost {
	/// Authenticated host identity.
	pub key:      HostKey,
	/// Supervised child process group leader.
	pub child:    Child,
	/// Dedicated bidirectional CONTROL transport, never stdio.
	pub control:  UnixStream,
	/// Captured stdout/stderr records.
	pub logs:     Receiver<HostLog>,
	restart_spec: SpawnSpec,
	sandbox:      Option<PreparedSandbox>,
	/// Answers this host's DATA dial requests when its sandbox grants no socket
	/// path; stopped when the host is dropped.
	_dial_broker: Option<DialBroker>,
}
/// Live supervised child with its sole CONTROL pump and cancellation state.
pub struct RunningHost {
	/// Authenticated isolated child identity.
	pub key:      HostKey,
	child:        Child,
	control:      ControlHandle,
	logs:         Receiver<HostLog>,
	pump:         task::JoinHandle<Result<(), ControlRuntimeError>>,
	cancellation: CancellationLadder,
	restart_spec: SpawnSpec,
	identity:     ControlConnectionIdentity,
	snapshot:     ControlAuthoritySnapshot,
	sandbox:      Option<PreparedSandbox>,
	_dial_broker: Option<DialBroker>,
}

const fn cancellation_stops_child(outcome: &CancellationOutcome) -> bool {
	matches!(outcome, CancellationOutcome::Killed(_) | CancellationOutcome::Disabled(_))
}

/// Failure while driving a live child or its cancellation ladder.
#[derive(Debug, Error)]
pub enum RunningHostError {
	/// CONTROL transport or protocol failure.
	#[error(transparent)]
	Control(#[from] ControlRuntimeError),
	/// Forced process-group cancellation failed.
	#[error(transparent)]
	Cancellation(#[from] CancellationError),
	/// Replacement child spawn failed.
	#[error(transparent)]
	Spawn(#[from] SpawnError),
	/// Child generation counter cannot be advanced safely.
	#[error("extension host generation is exhausted")]
	GenerationExhausted,
}

impl SpawnedHost {
	/// Starts the sole parent reader and installs synchronous Core authority.
	#[tracing::instrument(
		level = "debug",
		name = "extension_host_handshake",
		skip_all,
		fields(
			extension_id = %self.key.extension(),
			host_generation = identity.host_generation,
			session_generation = identity.session_generation,
		)
	)]
	pub async fn start_control(
		self,
		identity: ControlConnectionIdentity,
		authority: Arc<dyn ControlAuthority>,
		snapshot: &ControlAuthoritySnapshot,
	) -> Result<RunningHost, RunningHostError> {
		let Self { key, mut child, control, logs, restart_spec, sandbox, _dial_broker } = self;
		let (runtime, handle) =
			ControlRuntime::new(control, key.clone(), identity.clone(), authority);
		let pump = tokio::spawn(runtime.serve());
		if let Err(error) = handle.install_authority_snapshot(snapshot).await {
			pump.abort();
			let _ = child.start_kill();
			let failure_kind = match &error {
				ControlRuntimeError::Io(_) => "io",
				ControlRuntimeError::Json(_) => "json",
				ControlRuntimeError::Protocol(_) => "protocol",
				ControlRuntimeError::Dispatch(_) => "dispatch",
				ControlRuntimeError::Remote(_) => "remote",
			};
			tracing::warn!(
				extension_id = %key.extension(),
				host_generation = identity.host_generation,
				failure_kind,
				"extension host control handshake failed",
			);
			return Err(error.into());
		}
		tracing::info!(
			extension_id = %key.extension(),
			host_generation = identity.host_generation,
			session_generation = identity.session_generation,
			"extension host control handshake completed",
		);
		Ok(RunningHost {
			key,
			child,
			control: handle,
			logs,
			pump,
			cancellation: CancellationLadder::default(),
			restart_spec,
			identity,
			snapshot: snapshot.clone(),
			sandbox,
			_dial_broker,
		})
	}
}

impl RunningHost {
	/// Returns the cloneable host-to-child dispatch handle.
	pub fn control(&self) -> ControlHandle {
		self.control.clone()
	}

	/// Returns captured stdout/stderr records without mixing them into CONTROL.
	pub const fn logs(&self) -> &Receiver<HostLog> {
		&self.logs
	}

	/// Returns the generation authenticated by this live CONTROL child.
	pub const fn generation(&self) -> u64 {
		self.restart_spec.host_generation
	}

	/// Reports a child or CONTROL-pump exit without consuming its owner.
	pub fn has_exited(&mut self) -> Result<bool, RunningHostError> {
		let child_exited = self.child.try_wait().map_err(SpawnError::Spawn)?.is_some();
		if child_exited {
			self.sandbox.take();
		}
		Ok(self.pump.is_finished() || child_exited)
	}

	/// Returns whether repeated forced cancellation disabled this host.
	pub fn is_disabled(&self) -> bool {
		self.cancellation.disabled(&self.key)
	}

	/// Reaps the current process group and starts its next generation with a
	/// freshly identity-bound CONTROL authority.
	pub async fn restart_with_authority(
		&mut self,
		authority: Arc<dyn ControlAuthority>,
	) -> Result<(), RunningHostError> {
		self.terminate().await;
		let mut spec = self.restart_spec.clone();
		spec.host_generation = spec
			.host_generation
			.checked_add(1)
			.ok_or(RunningHostError::GenerationExhausted)?;
		let mut identity = self.identity.clone();
		identity.host_generation = spec.host_generation;
		let cancellation = mem::take(&mut self.cancellation);
		let spawned = spawn(spec).await?;
		let mut replacement = spawned
			.start_control(identity, authority, &self.snapshot)
			.await?;
		replacement.cancellation = cancellation;
		*self = replacement;
		Ok(())
	}

	/// Terminates and reaps this owned child process group.
	pub async fn shutdown(mut self) {
		self.terminate().await;
	}

	/// Runs all three cancellation stages, killing only this process group when
	/// Python remains live after both courtesy graces.
	///
	/// A forced kill leaves the host stopped. The supervisor must acquire a
	/// freshly generation-bound authority before calling
	/// [`Self::restart_with_authority`].
	pub async fn cancel_dispatch(
		&mut self,
		invocation: &str,
	) -> Result<CancellationOutcome, RunningHostError> {
		let last_frame = self.control.last_frame(invocation).unwrap_or(0);
		if self.control.cancel_queued(invocation) {
			return Ok(self.cancellation.withdraw());
		}
		self.control.cancel(invocation).await?;
		CancellationLadder::grace_timer().await;
		if !self.control.is_live(invocation) {
			return Ok(self.cancellation.begin());
		}
		// A grace has passed since the cancel, and the child announces entry
		// before it runs a handler over an ordered stream, so a dispatch with
		// no announcement by now never entered its body. Fail it in place:
		// escalating to the process group would kill a worker over an
		// invocation with no effects, taking its live siblings with it.
		if self.control.cancel_unstarted(invocation).await {
			return Ok(self.cancellation.withdraw());
		}
		CancellationLadder::grace_timer().await;
		if !self.control.is_live(invocation) {
			return Ok(self.cancellation.interrupt_after_grace());
		}
		let outcome =
			self
				.cancellation
				.kill_after_grace(self.key.clone(), &mut self.child, last_frame)?;
		if cancellation_stops_child(&outcome) {
			self.terminate().await;
		}
		Ok(outcome)
	}

	async fn terminate(&mut self) {
		self.pump.abort();
		self.control.disconnect();
		if let Some(pid) = self.child.id() {
			#[cfg(unix)]
			{
				let group = Pid::from_raw(pid.cast_signed());
				let _ = signal::killpg(group, signal::Signal::SIGTERM);
				time::sleep(Duration::from_millis(150)).await;
				let _ = signal::killpg(group, signal::Signal::SIGKILL);
			}
			#[cfg(windows)]
			{
				let _ = self.child.start_kill();
			}
		}
		let _ = self.child.wait().await;
		self.sandbox.take();
	}

	/// Waits for the sole CONTROL pump to finish.
	#[tracing::instrument(
		level = "debug",
		name = "extension_host_control_drain",
		skip_all,
		fields(
			extension_id = %self.key.extension(),
			host_generation = self.identity.host_generation,
			session_generation = self.identity.session_generation,
		)
	)]
	pub async fn wait_control(mut self) -> Result<(), RunningHostError> {
		let result = match (&mut self.pump).await {
			Ok(result) => result.map_err(Into::into),
			Err(error) => Err(
				ControlRuntimeError::Protocol(ControlProtocolError::caused(
					"control_task_failed",
					error,
				))
				.into(),
			),
		};
		match &result {
			Ok(()) => tracing::debug!(
				extension_id = %self.key.extension(),
				host_generation = self.identity.host_generation,
				"extension host control reader drained",
			),
			Err(error) => tracing::warn!(
				extension_id = %self.key.extension(),
				host_generation = self.identity.host_generation,
				failure_kind = match error {
					RunningHostError::Control(_) => "control",
					RunningHostError::Cancellation(_) => "cancellation",
					RunningHostError::Spawn(_) => "spawn",
					RunningHostError::GenerationExhausted => "generation_exhausted",
				},
				"extension host control reader failed",
			),
		}
		self.terminate().await;
		result
	}
}

/// Host-child bound and spawn failures.
#[derive(Debug, Error)]
pub enum SpawnError {
	/// The session already reached its admitted child bound.
	#[error("omp.MAX_HOST_CHILDREN ({limit}) is exhausted")]
	ChildLimit {
		/// Configured session bound.
		limit: usize,
	},
	/// Creating or configuring the CONTROL socket failed.
	#[error("CONTROL descriptor setup failed: {0}")]
	Control(#[from] io::Error),
	/// The embedded Python extension-host runtime failed to boot.
	#[error("extension host Python runtime failed: {0}")]
	Python(#[source] PythonRuntimeError),
	/// Native sandbox installation failed for a sandboxed host.
	#[error(transparent)]
	Sandbox(#[from] SandboxError),
	/// The host trust tier does not have an explicit launch policy.
	#[error("unsupported extension host trust tier: {tier}")]
	UnsupportedTier {
		/// The policy-less trust tier.
		tier: Str,
	},
	/// The child process could not be spawned.
	#[error("extension host spawn failed: {0}")]
	Spawn(io::Error),
}

/// Typed cause of an embedded Python runtime failure.
#[derive(Debug, Error)]
pub enum PythonRuntimeError {
	/// The declaration module list did not encode as JSON.
	#[error(transparent)]
	Declarations(#[from] serde_json::Error),
	/// The embedded interpreter failed to initialize.
	#[error(transparent)]
	Init(#[from] omp_py::InitError),
	/// The host bootstrap or package snapshot raised a Python error.
	#[error(transparent)]
	Python(#[from] PyErr),
}

impl SpawnError {
	/// Wraps a typed embedded-runtime failure.
	fn python(cause: impl Into<PythonRuntimeError>) -> Self {
		Self::Python(cause.into())
	}
}

/// Session-local lazy child admission bound.
#[derive(Clone, Debug)]
pub struct HostChildLimit {
	limit: usize,
	live:  Arc<AtomicUsize>,
}

impl HostChildLimit {
	/// Creates a lazy-spawn admission bound.
	pub fn new(limit: usize) -> Self {
		Self { limit, live: Arc::new(AtomicUsize::new(0)) }
	}

	/// Starts a child only after its declared surface is reached.
	///
	/// The returned permit is released when [`Self::release`] is called after
	/// the process is reaped.
	pub async fn spawn_on_reach(&self, spec: SpawnSpec) -> Result<SpawnedHost, SpawnError> {
		let previous = self.live.fetch_add(1, Ordering::AcqRel);
		if previous >= self.limit {
			self.live.fetch_sub(1, Ordering::AcqRel);
			tracing::warn!(
				extension_id = %spec.key.extension(),
				host_generation = spec.host_generation,
				limit = self.limit,
				"extension host admission denied by child limit",
			);
			return Err(SpawnError::ChildLimit { limit: self.limit });
		}
		match spawn(spec).await {
			Ok(host) => Ok(host),
			Err(error) => {
				self.live.fetch_sub(1, Ordering::AcqRel);
				Err(error)
			},
		}
	}

	/// Releases one reaped child slot.
	pub fn release(&self) {
		self.live.fetch_sub(1, Ordering::AcqRel);
	}
}

/// Adds the exact non-system image directories already loaded by this same
/// binary.
#[cfg(target_os = "macos")]
fn allow_loaded_runtime_images(
	sandbox: &mut SandboxSpec,
	executable: &Path,
) -> Result<(), SandboxError> {
	unsafe extern "C" {
		fn _dyld_image_count() -> u32;
		fn _dyld_get_image_name(image_index: u32) -> *const std::ffi::c_char;
	}

	let executable = fs::canonicalize(executable)
		.map_err(|source| SandboxError::Canonicalize { path: executable.to_path_buf(), source })?;
	let image_count = unsafe { _dyld_image_count() };
	for index in 0..image_count {
		let name = unsafe { _dyld_get_image_name(index) };
		if name.is_null() {
			continue;
		}
		let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
			continue;
		};
		let image = Path::new(name);
		if !image.is_absolute() || image.starts_with("/System") || image.starts_with("/usr/lib") {
			continue;
		}
		let Ok(canonical) = fs::canonicalize(image) else {
			continue;
		};
		if canonical == executable {
			continue;
		}
		if let Some(parent) = image.parent() {
			sandbox.allow_read(parent)?;
		}
		if let Some(parent) = canonical.parent() {
			sandbox.allow_read(parent)?;
		}
		// Package managers load through symlink farms (`/opt/homebrew/opt/<pkg>`
		// → `../Cellar/<pkg>/<version>`); the child resolves install names via
		// the LINK path, which never appears in this process's canonical image
		// list. Grant the whole world-readable prefix instead of chasing links.
		for prefix in ["/opt/homebrew", "/usr/local/Cellar", "/usr/local/opt", "/opt/local"] {
			if (image.starts_with(prefix) || canonical.starts_with(prefix))
				&& fs::symlink_metadata(prefix).is_ok()
			{
				sandbox.allow_read(Path::new(prefix))?;
			}
		}
	}
	Ok(())
}

#[cfg(not(target_os = "macos"))]
fn allow_loaded_runtime_images(
	_sandbox: &mut SandboxSpec,
	_executable: &std::path::Path,
) -> Result<(), SandboxError> {
	Ok(())
}

/// The ambient allowlist as `NAME=VALUE` entries, for a sandbox that scrubs its
/// environment. The same list a trusted host gets through
/// `ChildEnv::apply_tokio`.
fn ambient_entries() -> Vec<OsString> {
	ChildEnv::ambient()
		.iter()
		.map(|(name, value)| {
			let mut entry = name.to_os_string();
			entry.push("=");
			entry.push(value);
			entry
		})
		.collect()
}

/// Builds the sandbox policy for one sandboxed extension host.
///
/// A backend that enforces exact Unix-socket paths (Seatbelt) gets the
/// Environment DATA socket as a write and connect grant. A backend that rejects
/// path grants (Bubblewrap, Landlock) gets no grant for it: the host reaches
/// DATA only through an inherited descriptor, never by naming a path. Every
/// other rule is the same on every backend.
fn sandboxed_host_spec(
	spec: &SpawnSpec,
	env_socket: &Path,
	backend: Backend,
) -> Result<SandboxSpec, SandboxError> {
	let grants_socket_path = !backend.rejects_unix_socket_path_grants();
	let mut sandbox = SandboxSpec::new(spec.executable.as_os_str());
	// ADR 0047 Slice C: the host starts from the ambient allowlist, never the
	// driver's full environment. `spawn` adds its own `OMP_EXT_*` names after
	// this.
	sandbox.set_environment(EnvironmentSource::Exact(ambient_entries()));
	sandbox.arg(EXT_HOST_ARG);
	sandbox.allow_read(&spec.executable)?;
	allow_loaded_runtime_images(&mut sandbox, &spec.executable)?;
	sandbox.allow_read(&spec.python_site)?;
	if let Some(entry_path) = &spec.entry_path {
		sandbox.allow_read(entry_path)?;
	}
	// Scoped writes need at least one writable path. With no workspace root and no
	// socket grant nothing is writable, which is exactly `WriteMode::Deny`.
	let writes_anywhere = grants_socket_path || spec.workspace_root.is_some();
	sandbox.set_write(if writes_anywhere {
		WriteMode::Scoped
	} else {
		WriteMode::Deny
	});
	if grants_socket_path {
		sandbox.allow_write(env_socket)?;
	}
	if let Some(root) = &spec.workspace_root {
		sandbox.allow_read(root)?;
		sandbox.allow_write(root)?;
	}
	if grants_socket_path {
		sandbox.allow_unix_socket(env_socket)?;
	}
	sandbox.set_network(NetworkMode::Disabled);
	sandbox.set_degradation(DegradationPolicy::Reject);
	Ok(sandbox)
}

/// Places the CONTROL end on descriptor 3 and, when present, the dial end on
/// descriptor 4, in the child between `fork` and `exec`.
///
/// Sources are first copied above every target, so a source that already holds
/// a target's number is not overwritten before it is placed. The placed
/// descriptors are not close-on-exec and are blocking: each end was registered
/// with tokio in the parent, and its file description carries `O_NONBLOCK`,
/// but the host reads them synchronously.
///
/// Only async-signal-safe calls are made, as required after `fork`.
#[cfg(unix)]
fn place_inherited(control: nix::libc::c_int, dial: Option<nix::libc::c_int>) -> io::Result<()> {
	fn stage(source: nix::libc::c_int) -> io::Result<nix::libc::c_int> {
		// SAFETY: `fcntl` with `F_DUPFD_CLOEXEC` only reads `source` and returns a
		// new descriptor number or -1.
		let staged = unsafe { nix::libc::fcntl(source, nix::libc::F_DUPFD_CLOEXEC, 10) };
		if staged == -1 {
			Err(io::Error::last_os_error())
		} else {
			Ok(staged)
		}
	}
	fn place(staged: nix::libc::c_int, target: nix::libc::c_int) -> io::Result<()> {
		// SAFETY: `dup2` and `fcntl` operate on descriptors this process owns;
		// `dup2` leaves `target` without close-on-exec.
		unsafe {
			if nix::libc::dup2(staged, target) == -1 {
				return Err(io::Error::last_os_error());
			}
			let status = nix::libc::fcntl(target, nix::libc::F_GETFL);
			if status == -1
				|| nix::libc::fcntl(target, nix::libc::F_SETFL, status & !nix::libc::O_NONBLOCK) == -1
			{
				return Err(io::Error::last_os_error());
			}
		}
		Ok(())
	}
	let control = stage(control)?;
	let dial = dial.map(stage).transpose()?;
	place(control, CONTROL_FD)?;
	if let Some(dial) = dial {
		place(dial, DIAL_FD)?;
	}
	Ok(())
}

/// Spawns one isolated extension host with CONTROL on descriptor three.
#[tracing::instrument(
	level = "debug",
	name = "extension_host_spawn",
	skip_all,
	fields(
		extension_id = %spec.key.extension(),
		host_generation = spec.host_generation,
		session_generation = spec.session_generation,
		trust_tier = %spec.key.tier(),
	)
)]
pub async fn spawn(spec: SpawnSpec) -> Result<SpawnedHost, SpawnError> {
	let restart_spec = spec.clone();
	let (parent, child_control) = UnixStream::pair()?;
	let fd = fd::AsRawFd::as_raw_fd(&child_control);
	let env_socket = if spec.key.tier().as_str() == "sandboxed" {
		fs::canonicalize(&spec.env_socket)
			.map_err(|source| SandboxError::Canonicalize { path: spec.env_socket.clone(), source })?
	} else {
		spec.env_socket.clone()
	};
	let mut dial_transport = false;
	let sandbox_launch = match spec.key.tier().as_str() {
		"sandboxed" => {
			let runner = Runner::native_command()?;
			dial_transport = runner.backend().rejects_unix_socket_path_grants();
			let sandbox = sandboxed_host_spec(&spec, &env_socket, runner.backend())?;
			let plan = runner.compile(&sandbox)?;
			// A restart has a higher generation, so this is said once.
			if let Some(gap) = plan.pipe_guard().and_then(PipeGuard::gap)
				&& spec.host_generation == 1
			{
				tracing::warn!(extension_id = %spec.key.extension(), "extension sandbox: {gap}");
			}
			Some(runner.prepare(plan, &sandbox)?)
		},
		"trusted" => None,
		tier => return Err(SpawnError::UnsupportedTier { tier: Str::from(tier) }),
	};
	let mut command = if let Some(launch) = &sandbox_launch {
		Command::from(launch.command()?)
	} else {
		let mut command = Command::new(&spec.executable);
		// ADR 0047 Slice C: a trusted host is a plain child, so it starts from the same
		// ambient allowlist; the driver's other variables never reach it.
		ChildEnv::ambient().apply_tokio(&mut command);
		command.arg(EXT_HOST_ARG);
		command
	};
	command
		.env(CONTROL_FD_ENV, "3")
		.env(PY_SITE_ENV, &spec.python_site)
		.env(ENV_SOCKET_ENV, &env_socket)
		.env("OMP_EXT_LAYER", spec.key.layer().as_str())
		.env("OMP_EXT_TIER", spec.key.tier().as_str())
		.env("OMP_EXT_HOST_GENERATION", spec.host_generation.to_string())
		.env("OMP_EXT_SESSION_GENERATION", spec.session_generation.to_string())
		.env(MANIFEST_SNAPSHOT_ENV, spec.manifest_snapshot.as_str())
		.env(
			DECLARATION_MODULES_ENV,
			serde_json::to_string(
				&spec
					.declaration_modules
					.iter()
					.map(Str::as_str)
					.collect::<Vec<_>>(),
			)
			.map_err(SpawnError::python)?,
		)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true);
	// A host that may not name the DATA socket gets a descriptor to dial through
	// and no path; every other host keeps the path and no descriptor.
	if dial_transport {
		command
			.env_remove(ENV_SOCKET_ENV)
			.env(DIAL_FD_ENV, DIAL_FD.to_string());
	} else {
		command.env_remove(DIAL_FD_ENV);
	}
	let dial_ends = if dial_transport {
		Some(UnixStream::pair()?)
	} else {
		None
	};
	let dial_fd = dial_ends
		.as_ref()
		.map(|(_, host_end)| fd::AsRawFd::as_raw_fd(host_end));
	if let Some(entry_path) = &spec.entry_path {
		command.env(ENTRY_PATH_ENV, entry_path);
	} else {
		command.env_remove(ENTRY_PATH_ENV);
	}
	if let Some(root) = &spec.current_dir {
		command.current_dir(root);
	}
	if let Some(snapshot) = &spec.package_snapshot {
		command.env(PACKAGE_SNAPSHOT_ENV, snapshot.as_str());
	} else {
		command.env_remove(PACKAGE_SNAPSHOT_ENV);
	}
	#[cfg(unix)]
	{
		// The child owns a fresh process group. Its CONTROL peer is duplicated
		// onto a stable descriptor; stdio remains ordinary captured logging.
		unsafe {
			command.pre_exec(move || {
				if nix::libc::setpgid(0, 0) == -1 {
					return Err(io::Error::last_os_error());
				}
				place_inherited(fd, dial_fd)
			});
		}
		// Last, after the descriptors are placed: a sandboxed host inherits
		// CONTROL, the dial end when it has one, and nothing else above stdio.
		if sandbox_launch.is_some() {
			let mut declared = vec![CONTROL_FD];
			declared.extend(dial_fd.map(|_| DIAL_FD));
			omp_core::fd_seal::seal_undeclared(command.as_std_mut(), declared);
		}
	}
	let mut child = command.spawn().map_err(SpawnError::Spawn)?;
	drop(child_control);
	// The host owns its end now; the parent keeps only the request side.
	let dial_broker = dial_ends.map(|(requests, host_end)| {
		drop(host_end);
		DialBroker::spawn(requests, env_socket.clone())
	});
	let (logs_tx, logs) = flume::unbounded();
	let extension_id = spec.key.extension().clone();
	let host_generation = spec.host_generation;
	if let Some(stdout) = child.stdout.take() {
		capture(
			stdout,
			HostLogStream::Stdout,
			logs_tx.clone(),
			extension_id.clone(),
			host_generation,
		);
	}
	if let Some(stderr) = child.stderr.take() {
		capture(stderr, HostLogStream::Stderr, logs_tx, extension_id, host_generation);
	}
	tracing::info!(
		extension_id = %spec.key.extension(),
		host_generation = spec.host_generation,
		session_generation = spec.session_generation,
		process_id = ?child.id(),
		"extension host spawned",
	);
	Ok(SpawnedHost {
		key: spec.key,
		child,
		control: parent,
		logs,
		restart_spec,
		sandbox: sandbox_launch,
		_dial_broker: dial_broker,
	})
}

fn capture<R>(
	stream: R,
	source: HostLogStream,
	logs: flume::Sender<HostLog>,
	extension_id: Str,
	host_generation: u64,
) where
	R: AsyncRead + Unpin + Send + 'static,
{
	tokio::spawn(async move {
		let mut stream = stream;
		let mut bytes = [0_u8; 4096];
		loop {
			let read = match stream.read(&mut bytes).await {
				Ok(read) => read,
				Err(error) => {
					tracing::warn!(
						%extension_id,
						host_generation,
						stream = ?source,
						%error,
						"extension host output reader failed",
					);
					return;
				},
			};
			if read == 0 {
				tracing::debug!(
					%extension_id,
					host_generation,
					stream = ?source,
					"extension host output reader drained",
				);
				return;
			}
			if logs
				.send_async(HostLog { stream: source, bytes: bytes[..read].to_vec() })
				.await
				.is_err()
			{
				tracing::debug!(
					%extension_id,
					host_generation,
					stream = ?source,
					"extension host output drain receiver closed",
				);
				return;
			}
		}
	});
}

/// Runs the hidden extension-host child entry.
///
/// The Python runtime owns the protocol loop after this function establishes
/// that CONTROL is an inherited descriptor rather than standard input.
pub fn run_ext_host_entry() -> Result<(), SpawnError> {
	let fd = env::var(CONTROL_FD_ENV)
		.ok()
		.and_then(|value| value.parse::<i32>().ok())
		.filter(|fd| *fd >= 0)
		.ok_or_else(|| {
			SpawnError::Control(io::Error::new(
				io::ErrorKind::InvalidInput,
				"missing OMP_EXT_CONTROL_FD",
			))
		})?;
	#[cfg(unix)]
	unsafe {
		if nix::libc::fcntl(fd, nix::libc::F_GETFD) == -1 {
			return Err(SpawnError::Control(io::Error::last_os_error()));
		}
	}
	let engine = omp_py::Engine::builder()
		.init()
		.map_err(SpawnError::python)?;
	install_package_snapshot(&engine)?;
	engine
		.attach(|py| -> PyResult<()> {
			let module = PyModule::import(py, "omp._host")?;
			let host = module.getattr("bootstrap")?.call0()?;
			host.call_method0("run_forever")?;
			Ok(())
		})
		.map_err(SpawnError::python)
}

/// Installs the private site tree and parent-verified snapshot before any
/// extension module imports.
fn install_package_snapshot(engine: &omp_py::Engine) -> Result<(), SpawnError> {
	let snapshot = env::var(PACKAGE_SNAPSHOT_ENV).unwrap_or_else(|_| {
		String::from(r#"{"distributions":[],"modules":{},"own":null,"tree":null}"#)
	});
	engine
		.attach(|py| -> PyResult<()> {
			if let Ok(site) = env::var(PY_SITE_ENV) {
				let sys = PyModule::import(py, "sys")?;
				let value = sys.getattr("path")?;
				let path = value.cast::<PyList>()?;
				path.insert(0, site)?;
			}
			let packages = PyModule::import(py, "omp.packages")?;
			packages.call_method1("_install_snapshot_json", (snapshot,))?;
			Ok(())
		})
		.map_err(SpawnError::python)
}
#[cfg(test)]
mod tests {
	#[cfg(unix)]
	use omp_sandbox::Capability;

	use super::*;
	use crate::exthost::cancel::{CancelStage, CancellationJournal};

	// Linux confinement re-executes the current image as the sandbox child before
	// entering the program. Dispatch that existing entry before libtest parses
	// argv, exactly as the application does; no alternate sandbox host is
	// introduced. The plain `.init_array` section runs after std has recorded
	// argv.
	#[cfg(target_os = "linux")]
	#[used]
	#[unsafe(link_section = ".init_array")]
	static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
		extern "C" fn entry() {
			if std::env::args_os()
				.nth(1)
				.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
			{
				match omp_sandbox::run_child_entry() {
					Ok(()) => std::process::exit(0),
					Err(error) => {
						eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
						std::process::exit(1);
					},
				}
			}
		}
		entry
	};

	#[test]
	fn forced_cancellation_stops_before_authorized_restart() {
		assert!(!cancellation_stops_child(&CancellationOutcome::DispatchCancel));
		assert!(!cancellation_stops_child(&CancellationOutcome::InterruptThread));
		let journal = CancellationJournal {
			extension:  HostKey::new("project", "trusted", "fixture"),
			last_frame: 7,
			stage:      CancelStage::ProcessGroupKill,
		};
		assert!(cancellation_stops_child(&CancellationOutcome::Killed(journal.clone())));
		assert!(cancellation_stops_child(&CancellationOutcome::Disabled(journal)));
	}

	#[tokio::test]
	async fn unknown_trust_tier_never_falls_back_to_raw_spawn() {
		let result = spawn(SpawnSpec {
			key:                 HostKey::new("workspace", "unknown", "fixture"),
			executable:          PathBuf::from("/definitely/not/an/executable"),
			python_site:         PathBuf::from("/definitely/not/a/site"),
			entry_path:          None,
			env_socket:          PathBuf::from("/definitely/not/a/socket"),
			current_dir:         None,
			workspace_root:      None,
			host_generation:     1,
			session_generation:  1,
			package_snapshot:    None,
			manifest_snapshot:   Str::new_static("{}"),
			declaration_modules: Box::new([]),
		})
		.await;
		assert!(matches!(result, Err(SpawnError::UnsupportedTier { tier }) if tier == "unknown"));
	}

	#[cfg(unix)]
	struct HostFixture {
		_root:      tempfile::TempDir,
		_listener:  std::os::unix::net::UnixListener,
		spawn_spec: SpawnSpec,
		env_socket: PathBuf,
		workspace:  Option<PathBuf>,
	}

	#[cfg(unix)]
	fn host_fixture(with_workspace_root: bool) -> HostFixture {
		let root = tempfile::tempdir().expect("temporary root");
		let env_socket = root.path().join("env.sock");
		let listener =
			std::os::unix::net::UnixListener::bind(&env_socket).expect("Environment DATA listener");
		let python_site = root.path().join("site");
		fs::create_dir(&python_site).expect("python site directory");
		let workspace = with_workspace_root.then(|| {
			let workspace = root.path().join("workspace");
			fs::create_dir(&workspace).expect("workspace directory");
			workspace
		});
		let spawn_spec = SpawnSpec {
			key: HostKey::new("workspace", "sandboxed", "fixture"),
			executable: std::env::current_exe().expect("test executable"),
			python_site,
			entry_path: None,
			env_socket: env_socket.clone(),
			current_dir: None,
			workspace_root: workspace.clone(),
			host_generation: 1,
			session_generation: 1,
			package_snapshot: None,
			manifest_snapshot: Str::new_static("{}"),
			declaration_modules: Box::new([]),
		};
		HostFixture { _root: root, _listener: listener, spawn_spec, env_socket, workspace }
	}

	#[cfg(unix)]
	fn argv_mentions(plan: &omp_sandbox::Plan, path: &Path) -> bool {
		let path = path.to_string_lossy();
		plan
			.argv()
			.iter()
			.any(|argument| argument.to_string_lossy().contains(path.as_ref()))
	}

	#[cfg(unix)]
	#[test]
	fn sandboxed_host_spec_compiles_on_bubblewrap() {
		let host = host_fixture(false);
		let sandbox = sandboxed_host_spec(&host.spawn_spec, &host.env_socket, Backend::Bubblewrap)
			.expect("sandboxed host spec");
		let plan = Runner::for_backend(Backend::Bubblewrap)
			.compile(&sandbox)
			.expect("the sandboxed extension host must compile on Bubblewrap");
		assert!(
			!argv_mentions(&plan, &host.env_socket),
			"Bubblewrap must receive no path to the Environment DATA socket"
		);
		assert!(plan.enforced().contains(Capability::FsWriteDeny));
		assert!(!plan.enforced().contains(Capability::FsWriteScope));
	}

	#[cfg(unix)]
	#[test]
	fn bubblewrap_spec_keeps_the_workspace_write_scope() {
		let host = host_fixture(true);
		let workspace = host.workspace.as_deref().expect("workspace root");
		let sandbox = sandboxed_host_spec(&host.spawn_spec, &host.env_socket, Backend::Bubblewrap)
			.expect("sandboxed host spec");
		let plan = Runner::for_backend(Backend::Bubblewrap)
			.compile(&sandbox)
			.expect("the workspace-scoped host must compile on Bubblewrap");
		assert!(plan.enforced().contains(Capability::FsWriteScope));
		assert!(argv_mentions(&plan, workspace), "the workspace root must stay a write grant");
		assert!(!argv_mentions(&plan, &host.env_socket));
	}

	#[cfg(unix)]
	#[test]
	fn seatbelt_spec_keeps_the_exact_socket_grant() {
		let host = host_fixture(false);
		let sandbox = sandboxed_host_spec(&host.spawn_spec, &host.env_socket, Backend::Seatbelt)
			.expect("sandboxed host spec");
		let plan = Runner::for_backend(Backend::Seatbelt)
			.compile(&sandbox)
			.expect("the macOS shape keeps its exact Unix-socket grant");
		let socket = host.env_socket.to_string_lossy();
		assert!(
			plan.argv().iter().any(|argument| {
				let argument = argument.to_string_lossy();
				argument.contains("(remote unix-socket (path-literal")
					&& argument.contains(socket.as_ref())
			}),
			"Seatbelt must keep the exact socket grant for the Environment DATA socket"
		);
		assert!(plan.enforced().contains(Capability::FsWriteScope));
	}

	#[cfg(unix)]
	fn read_all(stream: std::os::unix::net::UnixStream) -> String {
		use std::io::Read;

		let mut bytes = String::new();
		let mut stream = stream;
		stream
			.read_to_string(&mut bytes)
			.expect("read the child's output");
		bytes
	}

	/// Runs a shell that writes `c` to descriptor 3 and `d` to descriptor 4,
	/// with the descriptors placed by `place_inherited`. `swap` first moves the
	/// two sources onto each other's target numbers, the collision the helper
	/// exists to survive.
	#[cfg(unix)]
	fn run_placement(swap: bool) -> (String, String) {
		use std::{
			os::{
				fd::AsRawFd,
				unix::{net::UnixStream as StdStream, process::CommandExt},
			},
			process::Command,
		};

		let (control_parent, control_child) = StdStream::pair().expect("control pair");
		let (dial_parent, dial_child) = StdStream::pair().expect("dial pair");
		let (control_fd, dial_fd) = (control_child.as_raw_fd(), dial_child.as_raw_fd());
		let mut command = Command::new("/bin/sh");
		command.arg("-c").arg("printf c >&3; printf d >&4");
		// SAFETY: the closure makes only async-signal-safe calls.
		unsafe {
			command.pre_exec(move || {
				if swap {
					if nix::libc::dup2(control_fd, 4) == -1 || nix::libc::dup2(dial_fd, 3) == -1 {
						return Err(io::Error::last_os_error());
					}
					return place_inherited(4, Some(3));
				}
				place_inherited(control_fd, Some(dial_fd))
			});
		}
		let status = command.status().expect("spawn the placement probe");
		assert!(status.success(), "the child must find descriptors 3 and 4 open");
		drop((control_child, dial_child));
		(read_all(control_parent), read_all(dial_parent))
	}

	#[cfg(unix)]
	#[test]
	fn inherited_descriptors_reach_their_fixed_numbers() {
		assert_eq!(run_placement(false), (String::from("c"), String::from("d")));
	}

	#[cfg(unix)]
	#[test]
	fn a_source_already_on_a_target_number_is_not_clobbered() {
		assert_eq!(run_placement(true), (String::from("c"), String::from("d")));
	}

	/// Live Bubblewrap tests skip where it is absent, except in a run that sets
	/// `OMP_REQUIRE_LIVE_BUBBLEWRAP`, where its absence fails the test.
	#[cfg(target_os = "linux")]
	fn live_bubblewrap_available() -> bool {
		if omp_sandbox::backend_status(Backend::Bubblewrap).is_available() {
			return true;
		}
		assert!(
			std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
			"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but Bubblewrap is unavailable"
		);
		false
	}

	/// A sandboxed child with no socket path grant reaches its DATA endpoint
	/// only by asking the parent's broker on descriptor 4 (ADR 0075).
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_host_dials_through_descriptor_four() {
		use std::os::{
			fd::AsRawFd,
			unix::{net::UnixStream as StdStream, process::CommandExt},
		};

		use tokio::io::AsyncReadExt as _;

		if !live_bubblewrap_available() {
			return;
		}
		let root = tempfile::tempdir().expect("temporary root");
		let endpoint = root.path().join("data.sock");
		let listener = tokio::net::UnixListener::bind(&endpoint).expect("DATA listener");
		let (requests, host_end) = UnixStream::pair().expect("dial pair");
		let _broker = DialBroker::spawn(requests, endpoint.clone());
		let host_end = host_end.into_std().expect("std dial end");
		host_end.set_nonblocking(false).expect("blocking dial end");
		let (_control_parent, control_child) = StdStream::pair().expect("control pair");

		// The strict filter denies getsockopt, getsockname, connect and an addressed
		// sendto, so the probe names its socket parameters (no autodetection) and
		// sends with
		// sendmsg, which glibc's send() does not use.
		let script = r#"
import errno, os, socket, sys
AF, ST = socket.AF_UNIX, socket.SOCK_STREAM
dial = socket.socket(AF, ST, 0, fileno=4)
dial.sendmsg([b"D"])
status, descriptors, _, _ = socket.recv_fds(dial, 1, 1)
assert status == b"\x00" and len(descriptors) == 1, (status, descriptors)
data = socket.socket(AF, ST, 0, fileno=descriptors[0])
data.sendmsg([b"hello"])
path = sys.argv[1]
visible = os.path.exists(path)
try:
    socket.socket(AF, ST, 0).connect(path)
except OSError as error:
    outcome = errno.errorcode.get(error.errno, str(error.errno))
else:
    raise AssertionError("connected to the DATA socket by path")
print("ok visible=%s path_connect=%s" % (visible, outcome))
"#;
		let mut sandbox = SandboxSpec::new("python3");
		sandbox.arg("-c").arg(script).arg(&endpoint);
		sandbox.set_network(NetworkMode::Disabled);
		sandbox.set_degradation(DegradationPolicy::Reject);
		let runner = Runner::for_backend(Backend::Bubblewrap);
		let plan = runner
			.compile(&sandbox)
			.expect("Bubblewrap plan without a socket grant");
		let prepared = runner.prepare(plan, &sandbox).expect("prepared Bubblewrap");
		let mut command = prepared.command().expect("prepared command");
		command.stdout(Stdio::piped()).stderr(Stdio::piped());
		let (control_fd, dial_fd) = (control_child.as_raw_fd(), host_end.as_raw_fd());
		// SAFETY: `place_inherited` makes only async-signal-safe calls.
		unsafe {
			command.pre_exec(move || place_inherited(control_fd, Some(dial_fd)));
		}
		let output = task::spawn_blocking(move || command.output())
			.await
			.expect("probe task")
			.expect("launch the Bubblewrap probe");
		let stdout = String::from_utf8_lossy(&output.stdout);
		assert!(
			output.status.success() && stdout.starts_with("ok "),
			"sandboxed dial probe failed: stdout={stdout} stderr={}",
			String::from_utf8_lossy(&output.stderr)
		);
		eprintln!("dial probe: {}", stdout.trim());
		let (mut server, _) = listener.accept().await.expect("brokered connection");
		let mut bytes = [0_u8; 5];
		server
			.read_exact(&mut bytes)
			.await
			.expect("payload through the dialed descriptor");
		assert_eq!(&bytes, b"hello");
	}

	/// Names a driver may export that an extension host must never see: provider
	/// and service credentials, and one plain name that is on no allowlist.
	#[cfg(unix)]
	const DRIVER_ONLY_NAMES: [&str; 5] = [
		"ANTHROPIC_API_KEY",
		"BUILDBUDDY_API_KEY",
		"GITHUB_TOKEN",
		"AWS_SECRET_ACCESS_KEY",
		"OMP_TEST_EXTHOST_UNLISTED",
	];

	/// The end marker the host stand-in prints after its environment.
	#[cfg(unix)]
	const ENVIRONMENT_END: &str = "OMP_TEST_ENVIRONMENT_END";

	/// ADR 0047 Slice C: the sandboxed host's environment policy is an
	/// allowlist, so what the driver exports never reaches an extension worker.
	#[cfg(unix)]
	#[test]
	fn sandboxed_host_policy_withholds_the_drivers_environment() {
		let host = host_fixture(false);
		let sandbox = sandboxed_host_spec(&host.spawn_spec, &host.env_socket, Backend::Bubblewrap)
			.expect("sandboxed host spec");
		let wrapper = omp_sandbox::CommandWrapper::environment_only(&sandbox);
		for name in DRIVER_ONLY_NAMES {
			assert!(!wrapper.env_allowed(name), "the sandboxed host policy lets {name} through");
		}
		let driver = DRIVER_ONLY_NAMES
			.iter()
			.map(|name| (*name, "driver-value"))
			.chain([("PATH", "/usr/bin")]);
		for (name, _) in wrapper.resolve_env(driver) {
			assert!(
				crate::child_env::is_ambient_name(&name),
				"the sandboxed host would see {name:?}, which is not an ambient name"
			);
		}
	}

	/// A host stand-in: a script that prints its environment to stdout, where
	/// `spawn` captures it as host output, then an end marker.
	#[cfg(unix)]
	fn environment_printing_host(root: &Path) -> PathBuf {
		use std::os::unix::fs::PermissionsExt as _;

		let script = root.join("host.sh");
		fs::write(&script, format!("#!/bin/sh\n/usr/bin/env\necho {ENVIRONMENT_END}\n"))
			.expect("host stand-in script");
		fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("host stand-in mode");
		script
	}

	/// Reads a host's captured stdout up to the end marker. Never prints values:
	/// a runner's own environment may hold a key.
	#[cfg(unix)]
	async fn captured_environment(host: &SpawnedHost) -> String {
		let mut seen = String::new();
		let read = time::timeout(Duration::from_secs(30), async {
			while !seen.contains(ENVIRONMENT_END) {
				let Ok(log) = host.logs.recv_async().await else {
					break;
				};
				if log.stream == HostLogStream::Stdout {
					seen.push_str(&String::from_utf8_lossy(&log.bytes));
				}
			}
		})
		.await;
		assert!(
			read.is_ok() && seen.contains(ENVIRONMENT_END),
			"the host stand-in printed no environment ({} bytes)",
			seen.len()
		);
		seen
	}

	/// Sets the driver-side secrets the stand-in must not see.
	#[cfg(unix)]
	fn export_driver_secrets() {
		// SAFETY: set before the child spawns; the names are unique to these tests and
		// nextest runs each test in its own process.
		unsafe {
			env::set_var("OMP_TEST_EXTHOST_SECRET_TOKEN", "must-not-leak-1");
			env::set_var("OMP_TEST_EXTHOST_UNLISTED", "must-not-leak-2");
		}
	}

	/// Asserts on names only; the values of a runner's environment stay out of
	/// logs.
	#[cfg(unix)]
	fn assert_host_environment_scrubbed(seen: &str, tier: &str) {
		let names: Vec<&str> = seen
			.lines()
			.filter_map(|line| line.split_once('=').map(|(name, _)| name))
			.collect();
		for leaked in ["OMP_TEST_EXTHOST_SECRET_TOKEN", "OMP_TEST_EXTHOST_UNLISTED"] {
			assert!(!names.contains(&leaked), "the {tier} host inherited {leaked}; it saw {names:?}");
		}
		assert!(!seen.contains("must-not-leak"), "the {tier} host saw a driver secret value");
		assert!(names.contains(&"PATH"), "the {tier} host lost PATH; it saw {names:?}");
		assert!(
			seen.lines().any(|line| line == "OMP_EXT_CONTROL_FD=3"),
			"the {tier} host lost its CONTROL descriptor number; it saw {names:?}"
		);
		assert!(
			seen
				.lines()
				.any(|line| line == format!("OMP_EXT_TIER={tier}")),
			"the {tier} host lost its tier marker; it saw {names:?}"
		);
	}

	/// ADR 0047 Slice C: a trusted host is a plain child, so it inherited every
	/// variable the driver exported until the allowlist was applied to it.
	#[cfg(unix)]
	#[tokio::test]
	async fn trusted_host_does_not_inherit_the_drivers_environment() {
		let mut host = host_fixture(false);
		host.spawn_spec.key = HostKey::new("workspace", "trusted", "fixture");
		host.spawn_spec.executable =
			environment_printing_host(host.env_socket.parent().expect("temp root"));
		export_driver_secrets();
		let spawned = spawn(host.spawn_spec.clone())
			.await
			.expect("spawn the trusted host stand-in");
		let seen = captured_environment(&spawned).await;
		assert_host_environment_scrubbed(&seen, "trusted");
	}

	/// The same property through the real sandbox runner: the policy is applied
	/// to a live Bubblewrap child, not only declared on the spec.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_host_does_not_inherit_the_drivers_environment() {
		if !live_bubblewrap_available() {
			return;
		}
		let mut host = host_fixture(false);
		host.spawn_spec.executable =
			environment_printing_host(host.env_socket.parent().expect("temp root"));
		export_driver_secrets();
		let spawned = spawn(host.spawn_spec.clone())
			.await
			.expect("spawn the sandboxed host stand-in");
		let seen = captured_environment(&spawned).await;
		assert_host_environment_scrubbed(&seen, "sandboxed");
	}

	/// A sandboxed host inherits CONTROL and the dial end, and no other
	/// descriptor, even one the driver left open without close-on-exec.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn live_bubblewrap_host_inherits_only_declared_descriptors() {
		use std::{
			io::Read as _,
			os::{
				fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
				unix::net::UnixStream as StdStream,
			},
		};

		if !live_bubblewrap_available() {
			return;
		}
		let mut host = host_fixture(false);
		let script = environment_printing_host(host.env_socket.parent().expect("temp root"));
		// The marker is printed only when both declared descriptors are open. The
		// host then stays alive on CONTROL, so its exit cannot pass for a seal.
		fs::write(
			&script,
			format!(
				"#!/bin/sh\n: <&{CONTROL_FD} || exit 1\n: <&{DIAL_FD} || exit 1\necho \
				 {ENVIRONMENT_END}\nread line <&{CONTROL_FD}\n"
			),
		)
		.expect("waiting host stand-in");
		host.spawn_spec.executable = script;

		let (mut peer, end) = StdStream::pair().expect("descriptor pair");
		peer
			.set_read_timeout(Some(Duration::from_secs(1)))
			.expect("bounded read");
		// Numbered above the targets of `place_inherited`, which would replace it.
		// SAFETY: `F_DUPFD` only reads `end` and returns a new descriptor or -1.
		let undeclared = unsafe { nix::libc::fcntl(end.as_raw_fd(), nix::libc::F_DUPFD, 20) };
		assert!(undeclared >= 20, "duplicate without close-on-exec");
		// SAFETY: the duplicate was just created and has no other owner.
		let undeclared = unsafe { OwnedFd::from_raw_fd(undeclared) };

		let mut spawned = spawn(host.spawn_spec.clone())
			.await
			.expect("spawn the sandboxed host stand-in");
		drop((end, undeclared));
		captured_environment(&spawned).await;
		let read = peer.read(&mut [0_u8; 1]);
		assert!(
			matches!(read, Ok(0)),
			"the sandboxed host still holds an undeclared descriptor: {read:?}"
		);
		assert!(
			spawned.child.try_wait().expect("host status").is_none(),
			"the host must outlive the check"
		);
	}
}
