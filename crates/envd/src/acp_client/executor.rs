//! [`AcpExecutor`]: spawns an ACP agent process and opens sessions over stdio.
//!
//! Hard rules:
//! - The child is spawned with explicit program and arguments supplied by the
//!   caller; this module never reads configuration or credentials.
//! - The child's environment is a [`ChildEnv`]: the ambient allowlist unless
//!   the caller supplies another. It never inherits OMP's whole environment.
//! - Transport is stdio only: OMP owns the process.
//! - Process isolation and teardown come from [`ChildTree`].
//! - ACP has no sandbox parameter; the only mappable policy is
//!   [`DelegatedPolicy::STRICTEST`].

use std::{
	ffi::{OsStr, OsString},
	time::Duration,
};

use omp_contract::delegated::{
	AuthStatus, Capabilities, DelegatedExecutor, ExecutorError, ExecutorId, Feature, FeatureSet,
	ProbeReport, SessionInfo, SessionRequest,
};
use tokio::process::Command;

use super::{
	delegated_session::{AcpDelegatedSession, AcpProfile, AcpSessionConfig},
	launch::{ApprovedProgram, LaunchFault},
	policy::supported_policies,
};
use crate::{child_env::ChildEnv, child_tree::ChildTree};

/// Largest inbound line accepted. Same cap as the Codex adapter.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Default timeout for the opening handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Grace period between `session/cancel` and `SIGKILL` on `terminate`.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);

/// Identity string for this executor.
const EXECUTOR_NAME: &str = "acp-executor";

/// A [`DelegatedExecutor`] that spawns an ACP v1 agent over stdio.
///
/// The caller supplies the program and arguments; this executor never reads
/// from a project configuration file or from any credential store.
pub struct AcpExecutor {
	caps:    Capabilities,
	program: OsString,
	args:    Vec<OsString>,
	cfg:     AcpSessionConfig,
	env:     ChildEnv,
	launch:  Option<Result<ApprovedProgram, LaunchFault>>,
}

impl AcpExecutor {
	/// Creates an executor that runs `program` with `args`.
	///
	/// The executor id defaults to `acp-executor` (see
	/// [`AcpExecutor::with_id`]); the version range is open because ACP
	/// versioning is negotiated per-session rather than via a `--version` flag.
	#[must_use]
	pub fn new(
		program: impl Into<OsString>,
		args: impl IntoIterator<Item = impl Into<OsString>>,
	) -> Self {
		Self {
			caps:    capabilities(),
			program: program.into(),
			args:    args.into_iter().map(Into::into).collect(),
			cfg:     AcpSessionConfig {
				handshake_timeout: HANDSHAKE_TIMEOUT,
				terminate_grace:   TERMINATE_GRACE,
				max_frame_bytes:   MAX_FRAME_BYTES,
				profile:           AcpProfile::default(),
			},
			env:     ChildEnv::ambient(),
			launch:  None,
		}
	}

	/// Overrides the handshake timeout.
	#[must_use]
	pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
		self.cfg.handshake_timeout = timeout;
		self
	}

	/// Sets what the CLI behind this executor needs: the session mode and config
	/// options that make it enforce a policy, and its typed missing-login
	/// notice.
	#[must_use]
	pub fn with_profile(mut self, profile: AcpProfile) -> Self {
		self.cfg.profile = profile;
		self
	}

	/// Replaces the child's environment. The default is [`ChildEnv::ambient`];
	/// a profile that needs the user's own login names those variables with
	/// [`ChildEnv::with_inherited`].
	#[must_use]
	pub fn with_env(mut self, env: ChildEnv) -> Self {
		self.env = env;
		self
	}

	/// Gates the launch on an operator approval (see [`ApprovedProgram`]). A
	/// program that was refused or missing at approval fails `probe` and `open`
	/// with the matching error and is never spawned.
	#[must_use]
	pub fn with_launch(mut self, launch: Result<ApprovedProgram, LaunchFault>) -> Self {
		self.launch = Some(launch);
		self
	}

	/// The program that a launch would spawn, or why there is none. `None`
	/// without a launch gate.
	#[must_use]
	pub fn launch(&self) -> Option<Result<&ApprovedProgram, LaunchFault>> {
		self
			.launch
			.as_ref()
			.map(|launch| launch.as_ref().map_err(|fault| *fault))
	}

	/// Names this executor, so a host that runs several ACP CLIs (dsh, Devin,
	/// Grok) can tell their sessions and journal entries apart.
	#[must_use]
	pub fn with_id(mut self, id: ExecutorId) -> Self {
		self.caps = capabilities_for(id);
		self
	}

	/// Identity of this executor.
	#[must_use]
	pub const fn executor_id() -> ExecutorId {
		ExecutorId::new_static(EXECUTOR_NAME)
	}
}

impl AcpExecutor {
	/// The program to spawn, after the launch gate. With an approval, the file
	/// is hashed again first; a changed or removed file is refused before
	/// spawning. With no approval (direct embedders and tests) the program is
	/// used as named.
	async fn launch_program(&self) -> Result<&OsStr, ExecutorError> {
		match &self.launch {
			None => Ok(self.program.as_os_str()),
			Some(Ok(approved)) => match approved.verify().await {
				Ok(()) => Ok(approved.path().as_os_str()),
				Err(fault) => Err(self.launch_error(fault)),
			},
			Some(Err(fault)) => Err(self.launch_error(*fault)),
		}
	}

	/// The typed error a launch fault becomes.
	#[must_use]
	pub fn launch_error(&self, fault: LaunchFault) -> ExecutorError {
		match fault {
			LaunchFault::Missing => {
				ExecutorError::ExecutableMissing { executor: self.caps.executor.clone() }
			},
			LaunchFault::Refused(reason) => {
				ExecutorError::LaunchRefused { executor: self.caps.executor.clone(), reason }
			},
		}
	}
}

/// The features every ACP session exposes.
pub(super) fn capabilities() -> Capabilities {
	capabilities_for(AcpExecutor::executor_id())
}

/// The features every ACP session exposes, under the executor id `id`.
fn capabilities_for(id: ExecutorId) -> Capabilities {
	let features = FeatureSet::EMPTY
		.with(Feature::Interrupt)
		.with(Feature::Permissions)
		.with(Feature::StreamingText)
		.with(Feature::ToolEvents)
		.with(Feature::WorkingDirectoryInheritance);
	// ACP v1 does not expose a separate session/resume in the wire (it uses
	// session/load, gated by `loadSession` capability). We advertise Resume
	// so the host can request it; the executor checks `loadSession` at open
	// time and returns ResumeFailed if it is absent.
	let features = features.with(Feature::Resume);
	Capabilities::new(id, open_version_range(), features, supported_policies())
}

/// An open version range: ACP versioning is protocol-level, not CLI-level.
const fn open_version_range() -> omp_contract::delegated::VersionRange {
	omp_contract::delegated::VersionRange {
		min_inclusive: omp_contract::delegated::CliVersion::new(0, 0, 0),
		max_exclusive: None,
	}
}

impl DelegatedExecutor for AcpExecutor {
	type Session = AcpDelegatedSession;

	fn capabilities(&self) -> &Capabilities {
		&self.caps
	}

	/// ACP has no version flag; the version is negotiated inside `initialize`.
	/// We report `AuthStatus::Unknown` because there is no credential-free
	/// auth probe.
	async fn probe(&self) -> Result<ProbeReport, ExecutorError> {
		// Check that the program exists by attempting a zero-argument spawn
		// and immediately killing it.
		let program = self.launch_program().await?;
		let mut cmd = Command::new(program);
		cmd.args(&self.args).kill_on_drop(true);
		self.env.apply_tokio(&mut cmd);
		match cmd.spawn() {
			Ok(mut child) => {
				let _ = child.kill().await;
				Ok(ProbeReport {
					version: omp_contract::delegated::CliVersion::new(0, 0, 0),
					auth:    AuthStatus::Unknown,
				})
			},
			Err(_) => Err(ExecutorError::ExecutableMissing { executor: self.caps.executor.clone() }),
		}
	}

	async fn open<'a>(
		&'a self,
		request: &'a SessionRequest,
	) -> Result<(Self::Session, SessionInfo), ExecutorError> {
		let program = self.launch_program().await?;
		let mut cmd = Command::new(program);
		cmd.args(&self.args);
		self.env.apply_tokio(&mut cmd);
		if !request.workdir.as_os_str().is_empty() {
			cmd.current_dir(&request.workdir);
		}

		let spawned = ChildTree::spawn(cmd)
			.map_err(|_| ExecutorError::ExecutableMissing { executor: self.caps.executor.clone() })?;

		let (session, info) = AcpDelegatedSession::handshake(
			self.caps.executor.clone(),
			spawned.stdout,
			spawned.stdin,
			Some(spawned.tree),
			request,
			self.cfg.clone(),
		)
		.await?;

		Ok((session, info))
	}
}
