//! Production posture resolution and phase dispatch.
//!
//! Agent and review phases run as restricted child kernels; code phases run
//! through the project Environment's exec authority, so the sandbox the
//! reported posture describes is the one that confines them. Both report a
//! [`PhaseResult`] the domain turns into a transition.
//!
//! A code phase runs a command the workspace's workflow declares, so it runs
//! only in a [`WorkspaceTrust::Trusted`] workspace: an untrusted one refuses
//! it ([`ProductionError::UntrustedWorkspace`]). Model phases' child kernels
//! run under the run's own decision.

use std::{
	collections::BTreeMap,
	fs, io,
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use omp_adw::{
	ApprovalScope, NetworkScope, Phase, PhaseKind, Posture, Requirement, SelectedInput, WriteScope,
};
use omp_agent::delegated::{DenyAll, ExecutorId, TurnEnd};
use omp_contract::posture::{ApprovalMode, effective_approval_mode};
use omp_core::{Hash32, Str, StrMut, dirs::DataDirError, sf};
use omp_env::EnvClient;
use omp_envd::{
	admission::{SandboxState, probe_sandbox},
	exec_settings::{
		ExecSandboxMode, NetworkConfinement, SV_SANDBOX_MODE, SandboxGrant, network_confinement,
	},
};
use omp_exec::{
	BackendId, Eligibility, EnvEntry, ExecHost as _, ExecutionBackend, ExecutionError,
	ExecutionEvent, ExecutionId, ExecutionRequest, ExecutionRun, Intent, NeedSet, OutputSpec,
	Platform, PlatformRequirement, ResourceRequirements, ToolchainId,
};
use omp_exec_local::{Config as LocalConfig, LocalBackend};
use omp_ext::{
	claude_plugin::{ClaudeCodeHome, ClaudePlugins},
	evidence_export::{ExportBinding, ExportDependencies},
	external_agent::WorkflowText,
	trust::GrantsFileError,
	workflow_capability::PhaseCapabilities,
	workspace_trust::{TrustDecision, WorkspaceTrust},
};
use omp_journal::{
	failure::{FailureFacts, GateFact, GateFactResult, Guidance, HostCause, NotEvaluable},
	runlog::{
		CapabilityRefusal, Confinement, IndependenceCause, IndependenceReason, IndependenceRecord,
		IndependenceValue,
	},
};
use omp_session::{ComponentRegistry, Session, SessionError};
use omp_tool_settings::ToolSettings;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use super::{
	AdwHost, PhaseResult, PhaseSpec, RefusedCommand, WorkflowDefinition, bounds_network,
	capabilities::{self, Places, Preflight},
	git_hold::GitHold,
	independence,
	key_provider::KeyProvider,
	needs_isolation,
	remote::{AdwExecPolicy, AdwRemoteError, SV_EXEC_FALLBACK_LOCAL, SV_EXEC_POLICY, eligible},
	texts::{EvidenceConfig, FreshGate, TextCollector, evidence_period},
	verdict,
};
use crate::{
	cfg::CfgFiles,
	cleanse::checkers::{BinaryResolver as _, FilesystemResolver},
	delegated_host::{
		DelegatedHostError, ExecutorRegistry, ExternalAuthorization, run_delegated_prompt,
	},
	exec_composer::{REMOTE_POSTURE, RemoteError},
	headless::{HeadlessError, KernelOptions, compose_kernel, kernel::LaunchExtensionPolicy},
	verification::{
		CheckDisposition, CheckObservation, GateAssessment, GateVerdict, NativeVerificationError,
		NativeVerificationSpec, PolicyError, VerificationPolicy, native_verification_posture,
		run_native_verification,
	},
	workspace_trust::{WorkspaceTrustSource, attach_options},
};

/// A phase that could not be executed.
#[derive(Debug, thiserror::Error)]
pub enum ProductionError {
	/// The project root could not be canonicalized, or a process failed.
	#[error("workflow host filesystem or process operation failed")]
	Io(#[from] io::Error),
	/// The project Environment that runs code phases could not start.
	#[error("workflow project environment could not start")]
	Environment(#[from] omp_envd::EnvdError),
	/// The unified local or remote execution backend failed.
	#[error("workflow execution backend failed")]
	Execution(#[source] ExecutionError),
	/// The Environment refused or lost a code phase's command.
	#[error("workflow project environment rejected a command")]
	Exec(#[from] omp_env::ClientError),
	/// A child kernel could not be composed.
	#[error("workflow child session composition failed")]
	Session(#[from] HeadlessError),
	/// A child turn failed.
	#[error("workflow child turn failed")]
	Turn(#[from] omp_agent::KernelError),
	/// A code phase named an executable `$PATH` does not hold.
	#[error("workflow phase executable `{binary}` was not found on PATH")]
	UnresolvedBinary {
		/// The unresolved executable name.
		binary: Str,
	},
	/// A code phase's working directory resolves outside the project, through
	/// a symbolic link the lexical definition check cannot see.
	#[error("workflow phase working directory `{cwd}` resolves outside the project")]
	CwdEscapes {
		/// The declared working directory.
		cwd: Str,
	},
	/// A path could not be expressed as an Environment location.
	#[error("workflow phase path is not a valid environment location")]
	Location(#[source] omp_core::LocationError),
	/// A code phase was dispatched in a workspace that is not trusted.
	#[error("workspace is not trusted; adw code phases are withheld")]
	UntrustedWorkspace,
	/// The remote-only backend or input capture failed.
	#[error("remote workflow code phase failed")]
	Remote(#[from] AdwRemoteError),
	/// A remote phase was interrupted and its best-effort cancel was requested.
	#[error("remote workflow code phase was cancelled")]
	Cancelled,
	/// A delegated executor could not run the phase's turn.
	#[error("delegated executor failed the workflow phase")]
	Delegated(#[from] DelegatedHostError),
	/// The user's grant file, which holds the authorizations of external
	/// agents, could not be read.
	#[error("authorizations of external agents could not be read")]
	Grants(#[from] GrantsFileError),
	/// The journal of a delegated phase's turn could not be created.
	#[error("delegated phase journal could not be created")]
	DelegatedJournal(#[source] SessionError),
	/// A delegated turn ended without completing, so its answer is not a result.
	#[error("delegated executor did not complete the phase's turn")]
	DelegatedIncomplete,
	/// A phase that declares a posture requirement was routed to a delegated
	/// executor.
	#[error("a phase with a posture requirement cannot run on a delegated executor")]
	DelegatedRequirement,
	/// Native verification posture admission failed.
	#[error("native verification admission failed")]
	Verification(#[from] NativeVerificationError),
	/// A verification session journal could not be created.
	#[error("native verification journal could not be created")]
	VerificationJournal(#[source] SessionError),
	/// The exact phase requirements could not be encoded.
	#[error("native verification requirements could not be encoded")]
	VerificationRequirements(#[source] serde_json::Error),
}

impl From<RemoteError> for ProductionError {
	fn from(error: RemoteError) -> Self {
		Self::Remote(error.into())
	}
}

/// Production owner for one workflow run.
pub struct ProductionAdwHost {
	pub(super) root: PathBuf,
	data_dir: PathBuf,
	model: Str,
	model_override: bool,
	pub(super) ctx: Arc<omp_con::Ctx>,
	resolver: FilesystemResolver,
	/// The workspace trust decision the run executes under: code phases run
	/// only when it trusts, and model phases' child kernels inherit it.
	workspace_trust: TrustDecision,
	/// The project Environment, started by the first code phase: a workflow
	/// of model phases alone never needs one of its own.
	environment: OnceCell<omp_envd::ProjectEnvironment>,
	exec_policy_override: Option<AdwExecPolicy>,
	/// Verification observations collected from a prior verification phase,
	/// carried forward to subsequent phases for evidence-based judging.
	verification_observations: parking_lot::Mutex<Vec<CheckObservation>>,
	/// Verification policy from a prior verification phase, retained so
	/// downstream judges can evaluate observations against gates.
	verification_policy: parking_lot::Mutex<Option<VerificationPolicy>>,
	/// The model each native phase dispatched, by phase name, so a later
	/// `Review` can compare itself to the producers it consumes (ADR 0053 Slice
	/// B amendment, item 3). A delegated phase records nothing.
	dispatched_models: parking_lot::Mutex<BTreeMap<Str, Str>>,
	/// The text of the workflow that the preflight showed to the user's
	/// authorizations. Without it no external agent starts.
	workflow: parking_lot::Mutex<Option<WorkflowText>>,
	/// What the user granted the run's phases beyond the sandbox settings, for
	/// that text of the workflow. The grant file is read again before each of
	/// them starts.
	capabilities: Vec<PhaseCapabilities>,
	/// An inference gateway every model phase's child kernel dials instead of
	/// composing a production stack. `None` in production; set by tests that
	/// script the provider.
	gateway: Option<omp_rpc::GatewayConnection>,
	/// The source of the key for the evidence store. `None` stores nothing.
	evidence_keys: Option<Arc<dyn KeyProvider>>,
	/// Where the texts go that the person wants at the end.
	judged: Option<TextCollector>,
	/// The home directory of the user, when it is not the one of the process.
	home: Option<PathBuf>,
	/// The verification that the next dispatch has to run again.
	fresh_gates: parking_lot::Mutex<Vec<FreshGate>>,
}

impl ProductionAdwHost {
	/// Opens a host rooted at a canonical project directory, running under
	/// `workspace_trust`, the workspace's trust decision.
	///
	/// # Errors
	///
	/// Returns [`ProductionError`] when the project root cannot be resolved.
	pub fn open(
		root: PathBuf,
		data_dir: PathBuf,
		model: Str,
		model_override: bool,
		ctx: Arc<omp_con::Ctx>,
		workspace_trust: TrustDecision,
	) -> Result<Self, ProductionError> {
		Ok(Self {
			root: fs::canonicalize(root)?,
			data_dir,
			model,
			model_override,
			ctx,
			resolver: FilesystemResolver,
			workspace_trust,
			environment: OnceCell::new(),
			exec_policy_override: None,
			verification_observations: parking_lot::Mutex::new(Vec::new()),
			verification_policy: parking_lot::Mutex::new(None),
			dispatched_models: parking_lot::Mutex::new(BTreeMap::new()),
			workflow: parking_lot::Mutex::new(None),
			capabilities: Vec::new(),
			gateway: None,
			evidence_keys: None,
			judged: None,
			home: None,
			fresh_gates: parking_lot::Mutex::new(Vec::new()),
		})
	}

	/// Runs every model phase's child kernel against `gateway` instead of a
	/// production stack, so a test can script the provider.
	///
	/// The children are composed with no tools: the gateway's tool registry is
	/// the test's, and a roster it did not declare fails the request before it
	/// reaches the provider. A kernel behind a gateway also reports no
	/// dispatched model, so a Review run this way records its independence as
	/// `unknown`.
	#[must_use]
	pub fn with_gateway(mut self, gateway: omp_rpc::GatewayConnection) -> Self {
		self.gateway = Some(gateway);
		self
	}

	/// Runs the phases under what the user granted them ([`Preflight`]). It
	/// opens nothing that the grant file does not hold too.
	#[must_use]
	pub fn with_capabilities(mut self, capabilities: Vec<PhaseCapabilities>) -> Self {
		self.capabilities = capabilities;
		self
	}

	/// Runs a verification phase and keeps what it observed for the phases after
	/// it.
	async fn verify(
		&self,
		phase: &Phase,
		spec: &NativeVerificationSpec,
		attempt: u32,
		inputs: &[SelectedInput],
		cancel: &CancellationToken,
	) -> Result<PhaseResult, ProductionError> {
		if self.workspace_trust.trust() != WorkspaceTrust::Trusted {
			return Err(ProductionError::UntrustedWorkspace);
		}
		let requirements = verification_requirements(phase, spec, inputs)?;
		let state =
			omp_env::project_state::directory(&self.data_dir, &self.root)?.join("verification");
		let journals = verification_sessions(&state)?;
		let stem: String = phase
			.name
			.as_str()
			.chars()
			.map(|c| {
				if c.is_ascii_alphanumeric() || c == '-' {
					c
				} else {
					'_'
				}
			})
			.collect();
		let path = journals.join(format!("{stem}-{attempt}-{}.oms", omp_core::Ulid::generate()));
		let mut session = Session::create_private(&path, ComponentRegistry::standard())
			.map_err(ProductionError::VerificationJournal)?;
		match run_native_verification(
			self.environment().await?,
			&mut session,
			&self.root,
			&state.join("runtime"),
			spec,
			requirements,
			cancel,
		)
		.await
		{
			Ok(report) => {
				// Store verification evidence for subsequent phases.
				*self.verification_observations.lock() = report.observations;
				*self.verification_policy.lock() = report.policy;
				let accepted = report.verdict == GateVerdict::Pass;
				let facts = (!accepted).then(|| {
					tracing::info!(journal = %path.display(), "verification did not pass");
					Box::new(report.assessment.as_ref().map_or_else(
						|| FailureFacts {
							host: Some(HostCause::VerificationIncomplete),
							..FailureFacts::default()
						},
						gate_facts,
					))
				});
				let correction = facts.as_deref().and_then(FailureFacts::correction);
				Ok(PhaseResult {
					accepted,
					feedback: correction.unwrap_or_else(|| {
						sf!("{}\nVerification journal: {}", report.feedback, path.display())
					}),
					verdict: Some(Str::new_static(if accepted { "accept" } else { "reject" })),
					independent: None,
					independence: None,
					reason: None,
					criteria: None,
					confidence: None,
					probability: None,
					refusal: None,
					facts,
					hint:         None,
				})
			},
			Err(_) => {
				tracing::info!(journal = %path.display(), "verification did not complete");
				Ok(PhaseResult {
					accepted:     false,
					feedback:     Str::new_static(HostCause::VerificationIncomplete.sentence()),
					verdict:      Some(Str::new_static("reject")),
					independent:  None,
					independence: None,
					reason:       None,
					criteria:     None,
					confidence:   None,
					probability:  None,
					refusal:      None,
					facts:        Some(Box::new(FailureFacts {
						host: Some(HostCause::VerificationIncomplete),
						..FailureFacts::default()
					})),
					hint:         None,
				})
			},
		}
	}

	/// Runs `gates` after the work of an attempt whose correction was lost. The
	/// rejection of the first that does not pass.
	async fn verify_again(
		&self,
		gates: Vec<FreshGate>,
		attempt: u32,
		cancel: &CancellationToken,
	) -> Result<Option<PhaseResult>, ProductionError> {
		if gates.is_empty() {
			return Ok(None);
		}
		self.verification_observations.lock().clear();
		*self.verification_policy.lock() = None;
		for gate in gates {
			if let PhaseSpec::Verification(spec) = &gate.spec {
				let result = self
					.verify(&gate.phase, spec, attempt, &gate.inputs, cancel)
					.await?;
				if !result.accepted {
					return Ok(Some(result));
				}
			}
		}
		Ok(None)
	}

	/// Whether the child session of a model phase is composed without the
	/// helpers that run outside the sandbox.
	fn composed_confined(&self, phase: &Phase) -> bool {
		needs_isolation(phase.requires) || self.granted(phase).is_some()
	}

	/// What a phase that is composed confined still has beside the sandbox: the
	/// extension hosts of the user, and the requests that omp itself sends for a
	/// tool unless the network of the phase is bounded.
	async fn beside_confined(&self, phase: &Phase) -> Result<Vec<Str>, ProductionError> {
		let mut beside = self.extension_hosts().await?;
		if !bounds_network(phase.requires) {
			beside.push(Str::new_static("web search and reads of addresses"));
		}
		Ok(beside)
	}

	/// The extension hosts that every model phase starts: those of the user, as
	/// `child_kernel_options` leaves out the ones of the workspace.
	async fn extension_hosts(&self) -> Result<Vec<Str>, ProductionError> {
		let (root, home) = (self.root.clone(), self.home.clone());
		let disabled = crate::discovery::CL_DISABLED_EXTENSIONS.get(&self.ctx);
		tokio::task::spawn_blocking(move || {
			let home = home
				.or_else(omp_core::dirs::home_dir)
				.ok_or(DataDirError::HomeUnset)?;
			Ok::<_, DataDirError>(
				crate::discovery::native::user_extension_ids(&root, &home, &disabled)
					.into_iter()
					.map(|id| sf!("extension host {id}"))
					.collect(),
			)
		})
		.await
		.map_err(io::Error::other)?
		.map_err(omp_envd::EnvdError::from)
		.map_err(ProductionError::from)
	}

	/// Looks for the extensions of the user under `home`.
	#[cfg(test)]
	fn with_home(mut self, home: PathBuf) -> Self {
		self.home = Some(home);
		self
	}

	/// Stores the texts of the run under a key of `keys`. Without this call no
	/// text is stored.
	#[must_use]
	pub fn with_evidence_keys(mut self, keys: Option<Arc<dyn KeyProvider>>) -> Self {
		self.evidence_keys = keys;
		self
	}

	/// Copies each text that the run judges into `judged`.
	#[must_use]
	pub fn with_text_collector(mut self, judged: Option<TextCollector>) -> Self {
		self.judged = judged;
		self
	}

	/// What an authorization of a raw export binds `definition` to under this
	/// host.
	///
	/// # Errors
	///
	/// [`DelegatedHostError`] when the program of an external agent is unknown.
	pub fn export_binding(
		&self,
		definition: &WorkflowDefinition,
	) -> Result<ExportBinding, DelegatedHostError> {
		let root = fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
		let registry = ExecutorRegistry::from_ctx(&self.ctx);
		let mut dependencies = ExportDependencies::default();
		for phase in definition.workflow().phases() {
			let Some(spec) = definition.spec(&phase.name) else {
				continue;
			};
			if matches!(spec, PhaseSpec::Verification(_)) {
				dependencies.verification_policy = Some(crate::verification::native_policy());
			}
			if let Some(executor) = spec.external_agent() {
				let program = registry.external_program(&ExecutorId::new(executor.as_str()))?;
				if !dependencies.programs.contains(&program) {
					dependencies.programs.push(program);
				}
			}
		}
		Ok(ExportBinding {
			text:           definition.text_in(&root),
			model:          self.model.clone(),
			model_explicit: self.model_override,
			exec_policy:    Str::new_static(<&'static str>::from(self.exec_policy())),
			dependencies:   Some(dependencies),
		})
	}

	/// What this project may never grant.
	#[must_use]
	pub fn places(&self) -> Places {
		Places::new(&self.root, &self.data_dir, &self.ctx)
	}

	/// What `phase` was granted, when there is a sandbox to widen for it.
	fn granted(&self, phase: &Phase) -> Option<&PhaseCapabilities> {
		if SV_SANDBOX_MODE.get(&self.ctx) == ExecSandboxMode::Off
			&& SandboxState::Off == probe_sandbox(&self.ctx, &self.root)
		{
			return None;
		}
		self
			.capabilities
			.iter()
			.find(|held| held.phase.as_str() == phase.name.as_str())
	}

	/// Why `phase` may not start under what it was granted. Asked for every
	/// start: the user can take the grant back during a run, and an earlier
	/// phase can put a link in the way.
	fn withdrawn(
		&self,
		held: &PhaseCapabilities,
	) -> Result<Option<RefusedCommand>, ProductionError> {
		let text = self
			.workflow
			.lock()
			.clone()
			.unwrap_or_else(|| WorkflowText {
				workspace:       self.root.clone(),
				workflow:        Str::default(),
				workflow_digest: Str::default(),
			});
		Ok(self.places().admits(&text, &self.capabilities, held)?)
	}

	/// An environment for one phase alone, under the sandbox settings and
	/// `held`. The project's daemon has one policy for all its sessions, so a
	/// phase with a grant cannot share it.
	async fn granted_environment(
		&self,
		held: &PhaseCapabilities,
		private: Option<&Path>,
	) -> Result<omp_envd::ProjectEnvironment, ProductionError> {
		let state_dir = omp_env::project_state::directory(&self.data_dir, &self.root)?;
		fs::create_dir_all(&state_dir)?;
		let mut options = attach_options(&self.root, &self.ctx, self.workspace_trust.trust());
		options.bridges.selected_roster = Some(omp_tools::roster::SelectedRoster::confined());
		options.bridges.sandbox_grant = self.sandbox_grant(held, private)?;
		Ok(omp_envd::ProjectEnvironment::attach(&self.root, &state_dir, options).await?)
	}

	/// The grant of one phase, with the tool caches that it names created. They
	/// lie in omp's state, so that no project shares them with another or with
	/// the user.
	fn sandbox_grant(
		&self,
		held: &PhaseCapabilities,
		private: Option<&Path>,
	) -> Result<SandboxGrant, ProductionError> {
		let state_dir = omp_env::project_state::directory(&self.data_dir, &self.root)?;
		fs::create_dir_all(&state_dir)?;
		let caches = fs::canonicalize(&state_dir)?.join("caches");
		for (_, directory) in capabilities::cache_directories(held, &caches) {
			fs::create_dir_all(directory)?;
		}
		Ok(capabilities::sandbox_grant(held, private, &caches))
	}

	/// Prepares the repository for a phase that may commit, before its sandbox
	/// is built. `None` for a phase that may not.
	fn hold_git(
		&self,
		held: Option<&PhaseCapabilities>,
	) -> Result<Result<Option<GitHold>, RefusedCommand>, ProductionError> {
		let Some(granted) = held.and_then(|held| held.git.as_deref()) else {
			return Ok(Ok(None));
		};
		let state_dir = omp_env::project_state::directory(&self.data_dir, &self.root)?;
		fs::create_dir_all(&state_dir)?;
		Ok(GitHold::take(&self.root, granted, &state_dir)
			.map(Some)
			.map_err(|error| RefusedCommand {
				refusal:  git_refusal(granted),
				// lintx-allow: error-format the refusal is shown as text
				text:     sf!("it needs git, but {error}"),
				guidance: None,
				text:    sf!("it needs git, but {error}"),
			}))
	}

	/// The rejection of a phase whose command was refused, with the key of the
	/// workflow file that would declare what it lacked.
	fn refused(
		&self,
		binary: &str,
		refusal: &omp_exec::Refusal,
		stdout: &[u8],
		stderr: &[u8],
	) -> PhaseResult {
		let mut result = refused(binary, refusal, stdout, stderr);
		if let Some(key) = self.places().key(refusal) {
			result.feedback = sf!("{}\n{}", crate::refusal::declare(&key), result.feedback);
			if let Some(facts) = result.facts.as_mut() {
				facts.guidance = Some(Guidance::DeclareNeed);
			}
			if let Some(refusal) = result.refusal.as_mut() {
				refusal.key = Some(key);
			}
		}
		result
	}

	/// Overrides the operator's execution policy for this process only.
	pub fn with_exec_policy(mut self, policy: AdwExecPolicy) -> Self {
		self.exec_policy_override = Some(policy);
		self
	}

	/// The execution policy phases run under: the override, else
	/// `sv_exec_policy`.
	pub fn exec_policy(&self) -> AdwExecPolicy {
		self
			.exec_policy_override
			.unwrap_or_else(|| SV_EXEC_POLICY.get(&self.ctx))
	}

	/// Whether a remote-preferred phase falls back to local
	/// (`sv_exec_fallback_local`).
	pub fn exec_fallback_local(&self) -> bool {
		SV_EXEC_FALLBACK_LOCAL.get(&self.ctx)
	}

	/// Whether the workspace trust decision this host gates code phases on
	/// trusts the workspace.
	pub fn workspace_trusted(&self) -> bool {
		self.workspace_trust.trust() == WorkspaceTrust::Trusted
	}

	/// Opens the project Environment composition once and returns its owner.
	pub(super) async fn environment_owner(
		&self,
	) -> Result<&omp_envd::ProjectEnvironment, ProductionError> {
		self
			.environment
			.get_or_try_init(|| async {
				let state_dir = omp_env::project_state::directory(&self.data_dir, &self.root)?;
				fs::create_dir_all(&state_dir)?;
				let environment = omp_envd::ProjectEnvironment::attach(
					&self.root,
					&state_dir,
					attach_options(&self.root, &self.ctx, self.workspace_trust.trust()),
				)
				.await?;
				if let Some(notice) = &environment.fallback_notice {
					eprintln!("{notice}");
				}
				Ok(environment)
			})
			.await
	}

	/// The Environment client used by remote capture and other protocol calls.
	pub(super) async fn environment(&self) -> Result<&EnvClient, ProductionError> {
		Ok(self.environment_owner().await?.client())
	}

	async fn run_child(
		&self,
		prompt: Str,
		correction: Option<&Str>,
		phase: &Phase,
		held: Option<&PhaseCapabilities>,
		private: Option<&Path>,
		cancel: &CancellationToken,
	) -> Result<(Str, Option<Str>), ProductionError> {
		let (model, model_override) = self.model_phase_selector_for(phase.kind);
		let _restore =
			(model_override && !self.model_override).then(|| RestoreModel::capture(&self.ctx));
		let (mut kernel, mut session, _) =
			compose_kernel(&self.data_dir, &self.root, model, Arc::clone(&self.ctx), KernelOptions {
				gateway: self.gateway.clone(),
				no_tools: self.gateway.is_some(),
				confined: needs_isolation(phase.requires) || held.is_some(),
				offline: bounds_network(phase.requires),
				withheld: holds_judge_text(phase.kind, correction),
				sandbox_grant: held
					.map(|held| self.sandbox_grant(held, private))
					.transpose()?
					.unwrap_or_default(),
				..child_kernel_options(&self.workspace_trust, model_override)
			})
			.await?;
		// Read while `_restore` still holds this phase's selector in `AI_MODEL`:
		// this is the model dispatch targets, not a separate resolution
		// (ADR 0053 Slice B amendment, item 4).
		let dispatched = kernel.inference().dispatched_model();
		let outcome = kernel
			.run_turn(
				&mut session,
				omp_agent::TurnInput { text: prompt, attachments: Vec::new() },
				omp_agent::RunControl::new(cancel.clone(), None),
			)
			.await;
		Ok((outcome?.assistant_text, dispatched))
	}

	/// Whether `command` of a phase goes to the remote runner. omp verifies
	/// nothing there, so a phase that requires isolation stays on this machine
	/// wherever the policy leaves a choice. A phase with a grant always stays:
	/// the grant widens the sandbox here and nothing elsewhere.
	fn goes_remote(&self, phase: &Phase, binary: &str, args: &[Str]) -> bool {
		if self
			.capabilities
			.iter()
			.any(|held| held.phase.as_str() == phase.name.as_str())
		{
			return false;
		}
		match self.exec_policy() {
			AdwExecPolicy::RemoteOnly => eligible(binary, args),
			AdwExecPolicy::RemotePreferred => {
				!needs_isolation(phase.requires) && eligible(binary, args)
			},
			_ => false,
		}
	}

	/// The user's authorization to start `executor`, or the refusal without one.
	/// Read again for every start: the user can take it back during a run, and
	/// the program can change.
	fn authorize(
		&self,
		registry: &ExecutorRegistry,
		executor: &ExecutorId,
	) -> Result<Result<ExternalAuthorization, RefusedCommand>, ProductionError> {
		let agent = registry.external_program(executor)?;
		let text = self.workflow.lock().clone();
		let found = match &text {
			Some(text) => ExternalAuthorization::find(&self.data_dir, text, agent.clone())?,
			None => None,
		};
		Ok(found.ok_or_else(|| {
			let text = text.unwrap_or_else(|| WorkflowText {
				workspace:       self.root.clone(),
				workflow:        Str::default(),
				workflow_digest: Str::default(),
			});
			crate::refusal::external_agent(&text, &agent)
		}))
	}

	/// Runs one model phase's turn on a delegated executor (ADR 0052 D6) and
	/// returns the agent's final text, or the refusal to start an agent that the
	/// user did not authorize.
	///
	/// The turn is journaled under `<data dir>/adw/delegated` and kept.
	/// Permission prompts are denied: an ADW run has no approver (`DenyAll`),
	/// and the policy is the strictest one (see `run_delegated_prompt`). A turn
	/// that did not complete is an error, never a result.
	async fn run_delegated(
		&self,
		executor: &str,
		prompt: &Str,
		correction: Option<&Str>,
		phase: &Phase,
		attempt: u32,
		cancel: &CancellationToken,
	) -> Result<Result<Str, RefusedCommand>, ProductionError> {
		let registry = ExecutorRegistry::from_ctx(&self.ctx);
		let authorization = match self.authorize(&registry, &ExecutorId::new(executor))? {
			Ok(authorization) => authorization,
			Err(refused) => return Ok(Err(refused)),
		};
		let journals = omp_journal::create_adw_directory(&self.data_dir, "delegated")?;
		let stem: String = phase
			.name
			.as_str()
			.chars()
			.map(|c| {
				if c.is_ascii_alphanumeric() || c == '-' {
					c
				} else {
					'_'
				}
			})
			.collect();
		let stamp = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map_or(0, |elapsed| elapsed.as_millis());
		let path = journals.join(format!("{stem}-{attempt}-{stamp}.oms"));
		let mut session = delegated_session(&path, phase.kind, correction)
			.map_err(ProductionError::DelegatedJournal)?;
		let answer = run_delegated_prompt(
			&registry,
			&ExecutorId::new(executor),
			Some(&authorization),
			&self.root,
			prompt,
			DenyAll,
			cancel,
			&mut session,
		)
		.await?;
		if answer.report.end != TurnEnd::Completed {
			return Err(ProductionError::DelegatedIncomplete);
		}
		Ok(Ok(answer.text))
	}

	/// Chooses the selector and its explicitness for every model phase.
	///
	/// Resolution order: explicit `omp adw run --model`, inherited `ai_model`,
	/// then the `@smol` fallback selector.
	fn model_phase_selector(&self) -> (&str, bool) {
		(self.model.as_str(), self.model_override)
	}

	/// The independence of the judge that just ran from the producers it
	/// consumed (ADR 0053 C-1 and C-2, Slice B).
	///
	/// `None` when the review consumed nothing, so there is no producer to
	/// compare. Several producers are combined by their worst finding: one
	/// shared model makes the verdict not independent, and a producer with no
	/// recorded model (a delegated phase, or one that never ran natively) makes
	/// it unknown. A judge with no reported model is unknown.
	fn review_independence(
		&self,
		inputs: &[SelectedInput],
		judge_model: Option<&str>,
	) -> Option<IndependenceRecord> {
		if inputs.is_empty() {
			return None;
		}
		let cause = self
			.model_override
			.then_some(IndependenceCause::ExplicitModel);
		let recorded = self.dispatched_models.lock();
		let mut worst: Option<IndependenceRecord> = None;
		for input in inputs {
			// A recorded key that does not split into provider and model is as
			// unresolved as a missing one.
			let producer = recorded
				.get(input.phase.as_str())
				.and_then(|key| independence::split_catalog_key(key.as_str()))
				.map_or(independence::Producer::Unreported, independence::Producer::Route);
			let record = match judge_model.and_then(independence::split_catalog_key) {
				Some(judge) => independence::assess(producer, judge, cause),
				None => IndependenceRecord {
					value: IndependenceValue::Unknown,
					reason: IndependenceReason::UnresolvedIdentity,
					cause,
				},
			};
			worst = Some(match worst {
				Some(held) if held.value == IndependenceValue::NotIndependent => held,
				_ => match record.value {
					IndependenceValue::NotIndependent => record,
					IndependenceValue::Unknown => worst.unwrap_or(record),
				},
			});
		}
		worst
	}

	/// Chooses the selector for one phase of `kind`.
	///
	/// A `Review` phase judges another phase's output, so it runs on the
	/// `@judge` role rather than the producer's selector (ADR 0053 D2, D3). An
	/// explicit `--model` stays authoritative for every phase. The second value
	/// is whether the child kernel must apply the selector instead of the
	/// inherited `ai_model`.
	pub fn model_phase_selector_for(&self, kind: PhaseKind) -> (&str, bool) {
		if kind == PhaseKind::Review && !self.model_override {
			return ("@judge", true);
		}
		self.model_phase_selector()
	}

	/// The run's posture, with what `held` adds to it.
	fn granted_posture(&self, held: Option<&PhaseCapabilities>) -> Result<Posture, ProductionError> {
		let mut posture = self.posture()?;
		let Some(held) = held else {
			return Ok(posture);
		};
		if !held.cache.is_empty() || held.write.iter().any(|path| !path.starts_with(&self.root)) {
			// No scope means "the workspace and one more directory". The looser
			// one is the claim that holds.
			posture.write = WriteScope::Unconfined;
		} else if !held.write.is_empty() {
			posture.write = posture.write.max(WriteScope::WorkspaceWrite);
		}
		if let Some(git) = &held.git {
			posture.write = posture.write.max(if git.starts_with(&self.root) {
				WriteScope::WorkspaceWrite
			} else {
				WriteScope::Unconfined
			});
		}
		if !held.network.is_empty() {
			posture.network = posture.network.max(NetworkScope::Scoped);
		}
		Ok(posture)
	}

	async fn run_command(
		&self,
		phase: &Phase,
		binary: &str,
		args: &[Str],
		cwd: Option<&str>,
		cancel: &CancellationToken,
	) -> Result<PhaseResult, ProductionError> {
		let held = self.granted(phase);
		if let Some(held) = held
			&& let Some(refused) = self.withdrawn(held)?
		{
			return Ok(unstarted(refused));
		}
		let hold = match self.hold_git(held)? {
			Ok(hold) => hold,
			Err(refused) => return Ok(unstarted(refused)),
		};
		let directory = hold.as_ref().map(GitHold::directory);
		let private = match held {
			Some(held) => Some(self.granted_environment(held, directory.as_deref()).await?),
			None => None,
		};
		let result =
			Box::pin(self.run_command_in(private.as_ref(), held, phase, binary, args, cwd, cancel))
				.await;
		let Some(hold) = hold else {
			return result;
		};
		// Ends the sandbox and what still runs in it.
		drop(private);
		imported(hold, cancel)
			.await
			.map_or(result, |refused| Ok(unstarted(refused)))
	}

	#[allow(clippy::too_many_arguments, reason = "one command with what its phase was granted")]
	async fn run_command_in(
		&self,
		private: Option<&omp_envd::ProjectEnvironment>,
		held: Option<&PhaseCapabilities>,
		phase: &Phase,
		binary: &str,
		args: &[Str],
		cwd: Option<&str>,
		cancel: &CancellationToken,
	) -> Result<PhaseResult, ProductionError> {
		let policy = self.exec_policy();
		// Remote-only: eligible phases must go remote; LocalRequired phases cannot.
		// Remote-preferred: eligible phases go remote first; on a fallback-eligible
		// pre-acceptance failure, retry local if sv_exec_fallback_local is on.
		// Local-preferred: local only (RemoteRequired dispatch is handled by the
		// adapter; at the driver level the binary is already resolved locally).
		// Local-only: always local.
		if self.goes_remote(phase, binary, args) {
			let result = self.run_remote(phase, args, cwd, cancel).await;
			match result {
				Ok(result) => return Ok(result),
				Err(ProductionError::Remote(AdwRemoteError::Remote(
					RemoteError::PreAcceptanceFailed(_),
				))) if policy == AdwExecPolicy::RemotePreferred
					&& SV_EXEC_FALLBACK_LOCAL.get(&self.ctx) =>
				{
					// Fall through to local execution.
				},
				Err(error) => return Err(error),
			}
		}
		let _directory = match cwd {
			Some(cwd) => {
				let directory = fs::canonicalize(self.root.join(cwd))?;
				if !directory.starts_with(&self.root) {
					return Err(ProductionError::CwdEscapes { cwd: Str::new(cwd) });
				}
				directory
			},
			None => self.root.clone(),
		};
		let resolved = self
			.resolver
			.resolve(&[binary])
			.ok_or_else(|| ProductionError::UnresolvedBinary { binary: Str::new(binary) })?;
		let environment = match private {
			Some(private) => private,
			None => self.environment_owner().await?,
		};
		let platform = local_platform();
		let backend = LocalBackend::new(LocalConfig {
			id: BackendId::new_static("local"),
			root: self.root.clone(),
			host: environment.exec_host(),
			platform,
			enforced: self.granted_posture(held)?,
		});
		let mut argv = Vec::with_capacity(args.len() + 1);
		argv.push(Str::new(resolved.to_string_lossy()));
		argv.extend(args.iter().cloned());
		let request = ExecutionRequest {
			id:          ExecutionId::new(Str::from(omp_core::Ulid::generate().to_string())),
			intent:      Intent::Test,
			argv:        Arc::from(argv),
			cwd:         Str::new(cwd.unwrap_or("")),
			env:         Arc::<[EnvEntry]>::from([]),
			inputs:      None,
			outputs:     OutputSpec::Logs,
			toolchain:   ToolchainId::new_static("local"),
			caches:      Arc::from([]),
			platform:    PlatformRequirement {
				os:            platform.os,
				arch:          platform.arch,
				needs_network: false,
				needs:         NeedSet::new(),
			},
			requirement: phase.requires,
			resources:   ResourceRequirements::default(),
			eligibility: Eligibility::LocalPreferred,
			timeout:     Duration::from_secs(30 * 60),
		};
		let mut run = match backend.start(request).await {
			Ok(run) => run,
			Err(ExecutionError::Refused { refusal }) => {
				return Ok(self.refused(binary, &refusal, b"", b""));
			},
			Err(error) if matches!(&error, ExecutionError::Infrastructure { .. }) => {
				// The command never started, so this is not a sandbox denial: name the
				// failure and every cause it carries (a refused relay, a launch error).
				let mut text = String::from("command did not start");
				let mut cause: Option<&dyn std::error::Error> = Some(&error);
				while let Some(next) = cause {
					text.push_str(": ");
					text.push_str(&next.to_string());
					cause = next.source();
				}
				return Ok(PhaseResult {
					accepted:     false,
					feedback:     Str::from(text),
					verdict:      None,
					independent:  None,
					independence: None,
					reason:       None,
					criteria:     None,
					confidence:   None,
					probability:  None,
					refusal:      None,
					facts:        None,
					hint:         None,
				});
			},
			Err(error) => return Err(ProductionError::Execution(error)),
		};
		let mut stdout = Vec::new();
		let mut stderr = Vec::new();
		loop {
			let event = tokio::select! {
					 event = run.next_event() => event,
					 () = cancel.cancelled() => {
						 let _ = run.cancel().await;
						 // Teardown is asynchronous; wait for the terminal event so no process
						 // of the cancelled tree outlives the phase.
						 let _ = tokio::time::timeout(CANCEL_TEARDOWN, async {
							 while let Some(event) = run.next_event().await {
								 if matches!(event, ExecutionEvent::Settled(_)) {
									 break;
								 }
							 }
						 })
						 .await;
			return Ok(PhaseResult {
								accepted: false,
								feedback: sf!("cancelled"),
								verdict: None,
								independent: None,
								independence: None,
								reason: None,
								criteria: None,
								confidence: None,
								probability: None, refusal: None, facts: Some(Box::new(FailureFacts { host: Some(HostCause::Cancelled), ..FailureFacts::default() })), hint: None, });
					 },
				 };
			match event {
				Some(ExecutionEvent::Output(frame)) => match frame.stream {
					omp_exec::Stream::Stdout | omp_exec::Stream::Combined => {
						stdout.extend_from_slice(&frame.bytes)
					},
					omp_exec::Stream::Stderr => stderr.extend_from_slice(&frame.bytes),
				},
				Some(ExecutionEvent::Settled(Ok(result))) if result.outcome.is_success() => {
					return Ok(PhaseResult {
						accepted:     true,
						feedback:     Str::empty(),
						verdict:      None,
						independent:  None,
						independence: None,
						reason:       None,
						criteria:     None,
						confidence:   None,
						probability:  None,
						refusal:      None,
						facts:        None,
						hint:         None,
					});
				},
				Some(ExecutionEvent::Settled(Ok(result))) => {
					let mut feedback =
						StrMut::new(format!("`{binary}` ended with {:?}\n", result.outcome));
					feedback.push_str(&String::from_utf8_lossy(&stdout));
					feedback.push_str(&String::from_utf8_lossy(&stderr));
					let hint = [&stderr, &stdout]
						.into_iter()
						.find_map(|output| omp_exec_local::reported_refusal(output))
						.and_then(|path| self.places().write_key(Path::new(path)))
						.map(|key| {
							sf!("If the report of `{binary}` is right: {}", crate::refusal::declare(&key))
						});
					return Ok(PhaseResult {
						accepted: false,
						feedback: feedback.freeze(),
						verdict: None,
						independent: None,
						independence: None,
						reason:       None,
						criteria:     None,
						confidence:   None,
						probability:  None,
						refusal:      None,
						facts:        Some(Box::new(super::failed_command(binary, result.outcome))),
						hint:         hint,
					});
				},
				Some(ExecutionEvent::Settled(Err(ExecutionError::Refused { refusal }))) => {
					return Ok(self.refused(binary, &refusal, &stdout, &stderr));
				},
				Some(ExecutionEvent::Settled(Err(error))) => {
					return Err(ProductionError::Execution(error));
				},
				Some(_) => {},
				None => {
					return Err(ProductionError::Execution(ExecutionError::Infrastructure {
						source: Arc::new(io::Error::other("local execution ended without a result")),
					}));
				},
			}
		}
	}
}

fn git_refusal(target: &Path) -> CapabilityRefusal {
	CapabilityRefusal {
		capability:  Str::new_static("git"),
		target:      Some(Str::from(target.to_string_lossy())),
		enforced_by: Str::new_static("host"),
		key:         None,
	}
}

/// Imports what a phase committed, unless the user stopped it. Returns the
/// refusal of a phase that left more than that.
async fn imported(hold: GitHold, cancel: &CancellationToken) -> Option<RefusedCommand> {
	if cancel.is_cancelled() {
		return None;
	}
	let granted = hold.granted().to_path_buf();
	let problem = match tokio::task::spawn_blocking(move || hold.import()).await {
		Ok(Ok(())) => return None,
		// lintx-allow: error-format the refusal is shown as text
		Ok(Err(error)) => sf!("{error}"),
		// lintx-allow: error-format the refusal is shown as text
		Err(error) => sf!("{error}"),
	};
	Some(RefusedCommand {
		refusal: git_refusal(&granted),
		text:    sf!(
				"omp does not take over what the phase committed: {problem}.\nThe commits, branches \
				 and 			 staged files of the project are as before the phase. The files are as the \
				 phase left them."
			),
	})
}

/// The rejection of a phase that its host did not start.
fn unstarted(refused: RefusedCommand) -> PhaseResult {
	let guidance = refused
		.guidance
		.or_else(|| Some(Guidance::of(&refused.refusal)));
	PhaseResult {
		accepted:     false,
		feedback:     refused.text,
		verdict:      None,
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      Some(refused.refusal),
		facts:        Some(Box::new(FailureFacts { guidance, ..FailureFacts::default() })),
		hint:         None,
	}
}

/// The rejection of a phase whose command was refused.
fn refused(binary: &str, refusal: &omp_exec::Refusal, stdout: &[u8], stderr: &[u8]) -> PhaseResult {
	PhaseResult {
		accepted:     false,
		feedback:     crate::refusal::explain(binary, refusal, stdout, stderr),
		verdict:      None,
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      Some(crate::refusal::record(refusal)),
		facts:        Some(Box::new(FailureFacts {
			program: Some(Str::new(binary)),
			guidance: Some(crate::refusal::guidance(refusal)),
			..FailureFacts::default()
		})),
		hint:         None,
	}
}

/// Puts the `ai_model` a child run replaced back when the run ends, whatever
/// the outcome, so a review phase's `@judge` never becomes the next producer's
/// model. The driver runs one phase at a time, so the shared value is not
/// contended.
struct RestoreModel<'a> {
	ctx:      &'a omp_con::Ctx,
	previous: Str,
}

impl<'a> RestoreModel<'a> {
	fn capture(ctx: &'a omp_con::Ctx) -> Self {
		Self { ctx, previous: omp_agent::AI_MODEL.get(ctx) }
	}
}

impl Drop for RestoreModel<'_> {
	fn drop(&mut self) {
		let _ = omp_agent::AI_MODEL.set(self.ctx, self.previous.clone());
	}
}

/// Options for one model phase's child kernel, which inherits the run's
/// workspace trust decision.
///
/// Workspace-owned native extensions (`.omp/extensions`) are excluded: the
/// workflow is project input already, and a project must not also choose
/// the code its phases' kernels load.
fn child_kernel_options(workspace_trust: &TrustDecision, model_override: bool) -> KernelOptions {
	KernelOptions {
		ephemeral: true,
		model_override,
		extensions: LaunchExtensionPolicy {
			include_workspace: false,
			..LaunchExtensionPolicy::default()
		},
		workspace_trust: WorkspaceTrustSource::Fixed(workspace_trust.clone()),
		..KernelOptions::default()
	}
}

/// Longest a cancelled command phase may take to report its process tree gone.
const CANCEL_TEARDOWN: Duration = Duration::from_secs(10);

fn local_platform() -> Platform {
	#[cfg(target_arch = "aarch64")]
	let arch = omp_exec::Arch::Aarch64;
	#[cfg(not(target_arch = "aarch64"))]
	let arch = omp_exec::Arch::X86_64;
	#[cfg(target_os = "macos")]
	let os = omp_exec::Os::Macos;
	#[cfg(not(target_os = "macos"))]
	let os = omp_exec::Os::Linux;
	Platform { os, arch }
}
impl AdwHost for ProductionAdwHost {
	type Error = ProductionError;

	fn project_root(&self) -> &Path {
		&self.root
	}

	fn holds_requirement(&self, phase: &Phase, state: Confinement) -> bool {
		// `requires` bounds what the sandbox allows, and `composed_confined` keeps
		// the helpers without one away. What is left beside the sandbox makes the
		// record partly confined and takes no capability from the phase.
		state.isolates() || (state == Confinement::PartlyConfined && self.composed_confined(phase))
	}

	fn evidence(&self) -> EvidenceConfig {
		let period = evidence_period(&self.ctx);
		EvidenceConfig {
			keys: self.evidence_keys.clone(),
			period,
			judged: self.judged.clone(),
			..EvidenceConfig::default()
		}
	}

	fn run_gates_again(&self, gates: Vec<FreshGate>) -> bool {
		*self.fresh_gates.lock() = gates;
		true
	}

	fn phase_posture(&self, phase: &Phase, spec: &PhaseSpec) -> Result<Posture, Self::Error> {
		if matches!(spec, PhaseSpec::Verification(_)) {
			return Ok(native_verification_posture(&self.root)?);
		}
		if let PhaseSpec::Command { binary, args, .. } = spec
			&& self.exec_policy() == AdwExecPolicy::RemoteOnly
			&& self.goes_remote(phase, binary, args)
		{
			return Ok(REMOTE_POSTURE);
		}
		if spec.external_agent().is_some() {
			// What the agent's own sandbox claims is not verified.
			return Ok(Posture {
				write:    WriteScope::Unconfined,
				network:  NetworkScope::Unrestricted,
				approval: ApprovalScope::Yolo,
			});
		}
		self.granted_posture(self.granted(phase))
	}

	async fn confinement(
		&self,
		phase: &Phase,
		spec: &PhaseSpec,
	) -> Result<Confinement, Self::Error> {
		let confined = match spec {
			PhaseSpec::Command { binary, args, .. } => {
				if self.goes_remote(phase, binary, args) {
					return Ok(Confinement::UnverifiedExternal);
				}
				// Asked of the host that runs the command, not of the settings. An
				// untrusted workspace starts neither.
				self.workspace_trusted()
					&& self
						.environment_owner()
						.await?
						.exec_host()
						.confinement()
						.write != WriteScope::Unconfined
			},
			PhaseSpec::Verification(_) => {
				native_verification_posture(&self.root)?.write != WriteScope::Unconfined
			},
			PhaseSpec::Prompt { .. } => {
				if spec.external_agent().is_some() {
					return Ok(Confinement::UnverifiedExternal);
				}
				let confined = self.posture()?.write != WriteScope::Unconfined;
				// Without a requirement such a phase keeps its MCP servers and the
				// like, which run outside the sandbox (`run_child`). With one it
				// can still have a way past the sandbox (`beside_confined`).
				if confined
					&& (!self.composed_confined(phase) || !self.beside_confined(phase).await?.is_empty())
				{
					return Ok(Confinement::PartlyConfined);
				}
				confined
			},
		};
		Ok(if confined {
			Confinement::OmpConfined
		} else {
			Confinement::Unconfined
		})
	}

	async fn unconfined_programs(&self, phase: &Phase) -> Result<Vec<Str>, Self::Error> {
		if self.composed_confined(phase) {
			return self.beside_confined(phase).await;
		}
		let hosts = self.extension_hosts().await?;
		let (data_dir, root) = (self.data_dir.clone(), self.root.clone());
		let (ctx, trust) = (Arc::clone(&self.ctx), self.workspace_trust.trust());
		let programs = tokio::task::spawn_blocking(move || {
			let plugins =
				ClaudePlugins::resolve(&data_dir, &root, ClaudeCodeHome::detect().as_ref(), trust);
			let content = omp_envd::ActiveContentInputs {
				agent_plugin_roots: crate::plugin_commands::agent_plugin_roots(&[], &plugins),
				command_approvals: plugins.command_approvals.clone(),
				claude_plugins: plugins
					.plugins
					.iter()
					.filter(|plugin| plugin.claude_components().is_some())
					.cloned()
					.collect(),
				workspace_trust: trust,
				..omp_envd::ActiveContentInputs::default()
			};
			omp_envd::unconfined::programs(&root, &ctx, &content)
		})
		.await
		.map_err(io::Error::other)?
		.map_err(omp_envd::EnvdError::from)?;
		Ok(programs.into_iter().chain(hosts).collect())
	}

	fn posture(&self) -> Result<Posture, Self::Error> {
		let sandbox = probe_sandbox(&self.ctx, &self.root);
		let mode = omp_envd::exec_settings::SV_SANDBOX_MODE.get(&self.ctx);
		// A requested sandbox that was not constructed confines nothing, so the
		// posture is the host's, not the convar's.
		let unconfined = mode != ExecSandboxMode::Off && !sandbox.confines();
		Ok(Posture {
			write:    match mode {
				_ if unconfined => WriteScope::Unconfined,
				ExecSandboxMode::ReadOnly => WriteScope::ReadOnly,
				ExecSandboxMode::WorkspaceWrite => WriteScope::WorkspaceWrite,
				ExecSandboxMode::Off => WriteScope::Unconfined,
			},
			// The confinement shell sessions are configured for: a defaulted
			// network mode does not sandbox an explicit `off`, and an unconstructed
			// sandbox confines nothing. A session whose broker could not start, and
			// eval cells and detached processes, run `disabled`.
			network:  match network_confinement(&self.ctx, sandbox) {
				NetworkConfinement::Unconfined => NetworkScope::Unrestricted,
				NetworkConfinement::Disabled => NetworkScope::Disabled,
				NetworkConfinement::Scoped => NetworkScope::Scoped,
			},
			// The session's posture, reported as the loosest scope: a defaulted
			// `yolo` kept by an active sandbox covers only the tools that sandbox
			// confines (`bash`, `hub`); every other tool follows `write` per call
			// (`omp_contract::posture::resolve_approval`).
			approval: match effective_approval_mode(
				ToolSettings::from_con(&self.ctx)
					.with_workspace_trust(self.workspace_trust.trust())
					.configured_approval(),
				sandbox,
			) {
				ApprovalMode::AlwaysAsk => ApprovalScope::AlwaysAsk,
				ApprovalMode::Write => ApprovalScope::Write,
				ApprovalMode::Yolo => ApprovalScope::Yolo,
			},
		})
	}

	fn admit(&self, phase: &Phase, spec: &PhaseSpec) -> Result<(), Self::Error> {
		let trusted = self.workspace_trust.trust() == WorkspaceTrust::Trusted;
		match spec {
			PhaseSpec::Command { .. } | PhaseSpec::Verification(_) if !trusted => {
				Err(ProductionError::UntrustedWorkspace)
			},
			PhaseSpec::Prompt { executor: Some(_), .. }
				if phase.requires != Requirement::default() =>
			{
				Err(ProductionError::DelegatedRequirement)
			},
			PhaseSpec::Prompt { executor: Some(_), .. } if !trusted => {
				Err(ProductionError::UntrustedWorkspace)
			},
			PhaseSpec::Command { .. } | PhaseSpec::Verification(_) | PhaseSpec::Prompt { .. } => {
				Ok(())
			},
		}
	}

	async fn preflight(
		&self,
		definition: &WorkflowDefinition,
		phase: &Phase,
		spec: &PhaseSpec,
	) -> Result<Option<RefusedCommand>, Self::Error> {
		*self.workflow.lock() = Some(definition.text_in(&self.root));
		if let Some(executor) = spec.external_agent() {
			self.admit(phase, spec)?;
			if needs_isolation(phase.requires) {
				// No authorization would let this phase run.
				return Ok(Some(crate::refusal::isolation(
					Confinement::UnverifiedExternal,
					Some(executor),
				)));
			}
			let registry = ExecutorRegistry::from_ctx(&self.ctx);
			return Ok(self
				.authorize(&registry, &ExecutorId::new(executor.as_str()))?
				.err());
		}
		if !definition.needs(&phase.name).is_empty() {
			if !self.workspace_trusted() {
				// Trust in the project is necessary for a grant, not a part of it.
				return Err(ProductionError::UntrustedWorkspace);
			}
			let places = self.places();
			let preflight = Preflight { definition, places: &places };
			if let Some(refused) = preflight.check(phase, &self.capabilities)? {
				return Ok(Some(refused));
			}
		}
		if let Some(held) = self.granted(phase) {
			let hold = match self.hold_git(Some(held))? {
				Ok(hold) => hold,
				Err(refused) => return Ok(Some(refused)),
			};
			// Without a sandbox the environment below would not open at all.
			let shared = self.environment_owner().await?.exec_host();
			let refusal = match shared.command_refusal() {
				Some(refusal) => Some(refusal),
				None => self
					.granted_environment(held, hold.as_ref().map(GitHold::directory).as_deref())
					.await?
					.exec_host()
					.command_refusal(),
			};
			return Ok(refusal.map(|refusal| RefusedCommand {
				refusal:  crate::refusal::record(&refusal),
				text:     crate::refusal::explain(phase.name.as_str(), &refusal, b"", b""),
				guidance: Some(crate::refusal::guidance(&refusal)),
			}));
		}
		let PhaseSpec::Command { binary, args, .. } = spec else {
			return Ok(None);
		};
		// `admit` refuses an untrusted workspace, which must start no environment.
		if self.goes_remote(phase, binary, args) || !self.workspace_trusted() {
			return Ok(None);
		}
		let host = self.environment_owner().await?.exec_host();
		Ok(host.command_refusal().map(|refusal| RefusedCommand {
			refusal:  crate::refusal::record(&refusal),
			text:     crate::refusal::explain(binary, &refusal, b"", b""),
			guidance: Some(crate::refusal::guidance(&refusal)),
		}))
	}

	async fn dispatch(
		&self,
		phase: &Phase,
		spec: &PhaseSpec,
		attempt: u32,
		correction: Option<&Str>,
		inputs: &[SelectedInput],
		cancel: &CancellationToken,
	) -> Result<PhaseResult, Self::Error> {
		let gates = std::mem::take(&mut *self.fresh_gates.lock());
		match spec {
			PhaseSpec::Verification(spec) => self.verify(phase, spec, attempt, inputs, cancel).await,
			PhaseSpec::Command { binary, args, cwd } => {
				let result = self
					.run_command(phase, binary.as_str(), args, cwd.as_deref(), cancel)
					.await?;
				if result.accepted
					&& let Some(rejected) = Box::pin(self.verify_again(gates, attempt, cancel)).await?
				{
					return Ok(rejected);
				}
				Ok(result)
			},
			PhaseSpec::Prompt { text, accept_on_claim, .. } => {
				let prompt = phase_prompt(phase, text, attempt, correction, inputs);
				let (answer, dispatched) = match spec.external_agent() {
					Some(id) => {
						// A delegated executor's route is not a model, so none is recorded.
						match self
							.run_delegated(id.as_str(), &prompt, correction, phase, attempt, cancel)
							.await?
						{
							Ok(answer) => (answer, None),
							Err(refused) => return Ok(unstarted(refused)),
							Err(refused) => return Ok(unstarted(refused)),
					},
					// `native` names the same path (ADR 0052 D5).
					None => {
						let held = self.granted(phase);
						if let Some(held) = held
							&& let Some(refused) = self.withdrawn(held)?
						{
							return Ok(unstarted(refused));
						}
						let hold = match self.hold_git(held)? {
							Ok(hold) => hold,
							Err(refused) => return Ok(unstarted(refused)),
						};
						let private = hold.as_ref().map(GitHold::directory);
						let answer =
							Box::pin(self.run_child(prompt, phase, held, private.as_deref(), cancel))
								.await;
						if let Some(hold) = hold
							&& let Some(refused) = imported(hold, cancel).await
						{
							return Ok(unstarted(refused));
						}
						answer?
					},
				};
				let judge_model = dispatched.clone();
				match dispatched {
					Some(model) => {
						self
							.dispatched_models
							.lock()
							.insert(Str::new(phase.name.as_str()), model);
					},
					// A retry that no longer reports a model must not leave the
					// previous attempt's model behind.
					None => {
						self.dispatched_models.lock().remove(phase.name.as_str());
					},
				}
				if let Some(rejected) = Box::pin(self.verify_again(gates, attempt, cancel)).await? {
					return Ok(rejected);
				}
				let observations = self.verification_observations.lock().clone();
				let policy = self.verification_policy.lock().clone();
				let independence = (phase.kind == PhaseKind::Review
					&& review_reaches_own_verdict(&observations, policy.as_ref()))
				.then(|| self.review_independence(inputs, judge_model.as_deref()))
				.flatten();
				let mut result = judge_with_verification(
					phase.kind,
					answer.as_str(),
					*accept_on_claim,
					&observations,
					policy.as_ref(),
				);
				result.independence = independence;
				Ok(result)
			},
		}
	}
}

fn verification_requirements(
	phase: &Phase,
	spec: &NativeVerificationSpec,
	inputs: &[SelectedInput],
) -> Result<Hash32, ProductionError> {
	let bytes =
		serde_json::to_vec(&("omp.native-verification.requirements.v1", phase, spec, inputs))
			.map_err(ProductionError::VerificationRequirements)?;
	Ok(Hash32::sum(&bytes))
}

/// The line before the correction in a prompt.
const CORRECTION_HEAD: &str = "Correct this rejection:\n";

/// The directory of the sessions of verification phases under `state`. They
/// hold the raw output of the gates, so nobody else can enter it.
fn verification_sessions(state: &Path) -> io::Result<PathBuf> {
	if let Some(parent) = state.parent() {
		fs::create_dir_all(parent)?;
	}
	let sessions = state.join("sessions");
	omp_journal::secure_directory(state)?;
	omp_journal::secure_directory(&sessions)?;
	Ok(sessions)
}

/// Whether judge text can be anywhere in the session of an attempt: in the
/// answer of a judge, or in whatever an agent writes after it got a correction.
/// An agent can repeat the correction in its own words, so no part of such a
/// session can be told apart as safe, and none of it is written.
fn holds_judge_text(kind: PhaseKind, correction: Option<&Str>) -> bool {
	kind == PhaseKind::Review || correction.is_some()
}

/// The session of one attempt of an external agent.
fn delegated_session(
	path: &Path,
	kind: PhaseKind,
	correction: Option<&Str>,
) -> Result<Session, omp_session::SessionError> {
	let mut session = Session::create_private(path, ComponentRegistry::standard())?;
	if holds_judge_text(kind, correction) {
		session.withhold_everything();
	}
	Ok(session)
}

/// Composes the brief one model phase receives.
///
/// The attempt ordinal, the rejection that caused the retry, and the producer
/// versions consumed are all facts the child cannot otherwise observe: the
/// engine does not require a retry to reuse the rejected attempt's session.
fn phase_prompt(
	phase: &Phase,
	instruction: &Str,
	attempt: u32,
	correction: Option<&Str>,
	inputs: &[SelectedInput],
) -> Str {
	let mut text = StrMut::new(format!("Workflow phase `{}`.\n", phase.name.as_str()));
	if attempt > 1 {
		text.push_str(&format!("This is attempt {attempt}; a prior attempt was rejected.\n"));
	}
	if !inputs.is_empty() {
		text.push_str("Consuming: ");
		for (index, input) in inputs.iter().enumerate() {
			if index > 0 {
				text.push_str(", ");
			}
			text.push_str(&format!("`{}` v{}", input.phase.as_str(), input.version));
		}
		text.push('\n');
	}
	text.push('\n');
	text.push_str(instruction.as_str());
	if let Some(correction) = correction {
		text.push_str("\n\n");
		text.push_str(CORRECTION_HEAD);
		text.push_str(correction.as_str());
	}
	if phase.kind == PhaseKind::Review {
		text.push_str("\n\n");
		verdict::push_instruction(&mut text);
	}
	text.freeze()
}

/// Reads a model phase's verdict.
///
/// A review phase judges, so its answer is the verdict: the one JSON object of
/// ADR 0053 D4-G3, settled by [`verdict::settle`]. An answer that does not
/// parse is a rejection, and there is no first-word fallback (D4-G11). A
/// producing phase reports completion, so any answer stands.
///
/// No phase can declare criteria yet (D5 is gated), so a Review is settled
/// against an empty declared set: an `accept` with an empty `criteria` list
/// counts, and an `accept` that names any criterion is not counted (D4-G6).
fn judge(kind: PhaseKind, answer: &str) -> PhaseResult {
	if kind != PhaseKind::Review {
		return PhaseResult {
			accepted:     true,
			feedback:     Str::empty(),
			verdict:      None,
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			refusal:      None,
			facts:        None,
			hint:         None,
		};
	}
	verdict::settle(answer, &[])
}

#[cfg(test)]
fn judge_delegated(kind: PhaseKind, answer: &str) -> PhaseResult {
	if kind != PhaseKind::Review && answer.trim().is_empty() {
		return PhaseResult {
			accepted:     false,
			feedback:     Str::new_static(
				"The delegated executor returned no text, so the phase has no result.",
			),
			verdict:      None,
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			refusal:      None,
			facts:        Some(Box::new(FailureFacts {
				host: Some(HostCause::NoResult),
				..FailureFacts::default()
			})),
			hint:         None,
		};
	}
	judge(kind, answer)
}

/// Whether a `Review` reaches its own verdict: no policy gates it,
/// or the policy evaluates to a pass. A failed, inconclusive or unevaluable
/// gate rejects before the reviewer is read, so that rejection says nothing
/// about the reviewer's independence (ADR 0053 Slice B amendment, item 2).
///
/// [`judge_with_verification`] uses this for its Review path, so the rule
/// cannot drift between the verdict and the record.
fn review_reaches_own_verdict(
	observations: &[CheckObservation],
	policy: Option<&VerificationPolicy>,
) -> bool {
	match policy {
		None => true,
		Some(policy) => matches!(
			policy.evaluate(observations),
			Ok(assessment) if assessment.verdict == GateVerdict::Pass
		),
	}
}
/// Judge a phase using verification evidence and the unverified-by-default
/// rule (ADR 0053 D1, O1).
///
/// A verification policy gates every phase kind first. A failed, inconclusive
/// or unevaluable required gate rejects the phase, even when a reviewer
/// accepts or the phase declares `accept_on_claim`. A
/// `VerificationPolicy::evaluate` error is such a rejection and never falls
/// through to claim acceptance. When the gate passes, a producing phase is
/// accepted and a Review phase still needs its own `accept` verdict.
///
/// With no policy there is no gate: a Review keeps its own verdict, and a
/// producing phase is accepted only when it declares `accept_on_claim`;
/// otherwise it is rejected as unverified.
fn judge_with_verification(
	kind: PhaseKind,
	answer: &str,
	accept_on_claim: bool,
	observations: &[CheckObservation],
	policy: Option<&VerificationPolicy>,
) -> PhaseResult {
	// A verification policy gates every phase kind before any verdict is read. An
	// evaluation error is a failed gate, never a fall-through to claim acceptance
	// (ADR 0053 D1, O1 option B).
	if let Some(policy) = policy {
		return match policy.evaluate(observations) {
			Ok(assessment) => match assessment.verdict {
				// A passing gate does not accept a Review on the reviewer's behalf.
				GateVerdict::Pass if kind == PhaseKind::Review => judge(kind, answer),
				GateVerdict::Pass => PhaseResult {
					accepted:     true,
					feedback:     Str::empty(),
					verdict:      Some(Str::new_static("accept")),
					independent:  None,
					independence: None,
					reason:       None,
					criteria:     None,
					confidence:   None,
					probability:  None,
					refusal:      None,
					facts:        None,
					hint:         None,
				},
				GateVerdict::Fail | GateVerdict::Inconclusive => {
					rejected_by_gates(gate_facts(&assessment))
				},
			Err(error) => rejected_by_gates(not_evaluable(&error)),
		};
	}

	// Without a policy there is no gate to consult: a Review keeps its own verdict.
	if kind == PhaseKind::Review {
		return judge(kind, answer);
	}

	// For producing Agent phases, apply unverified-by-default rule.
	// If the phase declares accept_on_claim, accept on completion claim.
	// Otherwise, reject because there's no verification evidence.
	if accept_on_claim {
		// Accept on completion claim — the phase explicitly opted out of verification.
		return PhaseResult {
			accepted:     true,
			feedback:     Str::empty(),
			verdict:      Some(Str::new_static("accept")),
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			refusal:      None,
			facts:        None,
			hint:         None,
		};
	}

	// Unverified-by-default: reject phases without verification evidence.
	PhaseResult {
		accepted:     false,
		feedback:     Str::new_static(
			"Phase has no verification evidence and does not declare accept_on_claim. Unverified \
			 phases are rejected by default (ADR 0053 O1).",
		),
		verdict:      Some(Str::new_static("reject")),
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      None,
		facts:        Some(Box::new(FailureFacts {
			host: Some(HostCause::NoEvidence),
			..FailureFacts::default()
		})),
		hint:         None,
	}
}

/// The rejection of a phase by its gates alone. No judge was asked and no
/// program is quoted, so the correction is made from the typed facts.
fn rejected_by_gates(facts: FailureFacts) -> PhaseResult {
	PhaseResult {
		accepted:     false,
		feedback:     facts.correction().unwrap_or_default(),
		verdict:      Some(Str::new_static("reject")),
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      None,
		facts:        Some(Box::new(facts)),
		hint:         None,
	}
}

/// Every required check that did not pass, the failed ones first.
fn gate_facts(assessment: &GateAssessment) -> FailureFacts {
	let of = |wanted: GateFactResult| {
		assessment.checks.iter().filter_map(move |check| {
			let result = match check.disposition {
				CheckDisposition::Passed { .. } => return None,
				CheckDisposition::Failed { .. } => GateFactResult::Failed,
				CheckDisposition::Inconclusive(_) => GateFactResult::Inconclusive,
			};
			(check.required && result == wanted).then(|| GateFact { id: check.id.clone(), result })
		})
	};
	FailureFacts {
		gates: of(GateFactResult::Failed)
			.chain(of(GateFactResult::Inconclusive))
			.collect(),
		..FailureFacts::default()
	}
}

/// Why a policy could not be evaluated. A new `PolicyError` does not compile
/// without a cause.
fn not_evaluable(error: &PolicyError) -> FailureFacts {
	let (id, cause) = match error {
		PolicyError::NoRequiredChecks => (Str::default(), NotEvaluable::NoRequiredChecks),
		PolicyError::EmptyCheckId { .. } => (Str::default(), NotEvaluable::EmptyCheckId),
		PolicyError::DuplicateRequirement { id } => (id.clone(), NotEvaluable::DuplicateRequirement),
		PolicyError::UnknownObservation { id } => (id.clone(), NotEvaluable::UnknownObservation),
		PolicyError::DuplicateObservation { id } => (id.clone(), NotEvaluable::DuplicateObservation),
	};
	FailureFacts {
		gates: vec![GateFact { id, result: GateFactResult::NotEvaluable(cause) }],
		..FailureFacts::default()
	}
}

#[cfg(test)]
mod tests {
	use std::{env, iter, os::unix::fs::PermissionsExt as _};

	use omp_adw::{PhaseName, PostureError};
	use omp_core::sf;
	use omp_envd::exec_settings::{SV_SANDBOX_MODE, SV_SANDBOX_NETWORK_MODE, SandboxNetworkMode};
	use omp_ext::trust::GrantDuration;

	use super::{super::definition, *};

	const TRUSTED: TrustDecision = TrustDecision::Trusted { duration: GrantDuration::Persistent };

	fn verification_spec() -> NativeVerificationSpec {
		serde_json::from_str(r#"{"packages":["omp-core"]}"#).expect("native specification")
	}

	#[test]
	fn native_verification_requires_trust_without_changing_prompt_admission() {
		let project = tempfile::tempdir().expect("project");
		let phase = Phase::new(PhaseName::new_static("verify"), PhaseKind::Code);
		let spec = PhaseSpec::Verification(verification_spec());
		for decision in [TrustDecision::Untrusted, TrustDecision::Denied] {
			let host = host_under(project.path(), omp_con::Ctx::new(), decision);
			assert!(matches!(host.admit(&phase, &spec), Err(ProductionError::UntrustedWorkspace)));
			assert!(
				host
					.admit(&phase, &PhaseSpec::Prompt {
						text:            sf!("legacy"),
						executor:        None,
						accept_on_claim: false,
					})
					.is_ok()
			);
		}
		assert!(
			host(project.path(), omp_con::Ctx::new())
				.admit(&phase, &spec)
				.is_ok()
		);
	}

	#[test]
	fn native_requirements_bind_phase_inventory_and_consumed_versions() {
		let phase = Phase::new(PhaseName::new_static("verify"), PhaseKind::Code);
		let spec = verification_spec();
		let inputs = [SelectedInput { phase: PhaseName::new_static("implement"), version: 1 }];
		let key = verification_requirements(&phase, &spec, &inputs).unwrap();
		assert_eq!(key, verification_requirements(&phase, &spec, &inputs).unwrap());
		let newer = [SelectedInput { phase: PhaseName::new_static("implement"), version: 2 }];
		assert_ne!(key, verification_requirements(&phase, &spec, &newer).unwrap());
		let mut changed_spec = spec.clone();
		changed_spec.minimum_tests += 1;
		assert_ne!(key, verification_requirements(&phase, &changed_spec, &inputs).unwrap());
		let renamed = Phase::new(PhaseName::new_static("other"), PhaseKind::Code);
		assert_ne!(key, verification_requirements(&renamed, &spec, &inputs).unwrap());
	}

	fn host(project: &Path, ctx: omp_con::Ctx) -> ProductionAdwHost {
		host_under(project, ctx, TRUSTED)
	}

	fn host_under(project: &Path, ctx: omp_con::Ctx, trust: TrustDecision) -> ProductionAdwHost {
		ProductionAdwHost::open(
			project.to_path_buf(),
			project.join("data"),
			sf!("unused-model"),
			false,
			Arc::new(ctx),
			trust,
		)
		.expect("workflow host")
	}

	/// A user workflow phase that declares `requires.network = "disabled"`.
	fn offline_phase(project: &Path) -> Arc<Phase> {
		let directory = project.join(".omp/workflows");
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("offline.toml"),
			r#"
[[phase]]
name = "offline"
kind = "code"
command = ["true"]
requires = { network = "disabled" }
"#,
		)
		.expect("workflow file");
		let definition = definition::load(project, "offline").expect("definition");
		let phase = Arc::clone(&definition.workflow().phases()[0]);
		assert_eq!(phase.requires.network, Some(NetworkScope::Disabled));
		phase
	}

	#[test]
	fn posture_reports_the_network_commands_actually_get_when_the_sandbox_is_off() {
		let project = tempfile::tempdir().expect("project");
		// The probe never compiles mode `off`, so these hold on every host.
		let off = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&off, ExecSandboxMode::Off)
			.expect("sandbox off");
		let posture = host(project.path(), off).posture().expect("posture");
		assert_eq!(posture.write, WriteScope::Unconfined);
		assert_eq!(
			posture.network,
			NetworkScope::Unrestricted,
			"the shipped scoped network does not sandbox an explicit off"
		);

		let off_disabled = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&off_disabled, ExecSandboxMode::Off)
			.expect("sandbox off");
		SV_SANDBOX_NETWORK_MODE
			.set(&off_disabled, SandboxNetworkMode::Disabled)
			.expect("network disabled");
		assert_eq!(
			host(project.path(), off_disabled)
				.posture()
				.expect("posture")
				.network,
			NetworkScope::Unrestricted,
			"nothing enforces a disabled network while the sandbox is off"
		);

		let off_scoped = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&off_scoped, ExecSandboxMode::Off)
			.expect("sandbox off");
		SV_SANDBOX_NETWORK_MODE
			.set(&off_scoped, SandboxNetworkMode::Scoped)
			.expect("network scoped");
		assert_eq!(
			host(project.path(), off_scoped)
				.posture()
				.expect("posture")
				.network,
			NetworkScope::Scoped,
			"an explicit scoped network keeps its network-only sandbox"
		);
	}

	#[test]
	fn a_phase_requiring_no_network_is_refused_under_the_default_posture() {
		let project = tempfile::tempdir().expect("project");
		let phase = offline_phase(project.path());

		// Scoped where the default sandbox is constructed, unrestricted where it
		// is not: looser than `disabled` on every host.
		let posture = host(project.path(), omp_con::Ctx::new())
			.posture()
			.expect("posture");
		assert_ne!(posture.network, NetworkScope::Disabled);
		assert!(matches!(
			phase.requires.check(&phase.name, &posture),
			Err(PostureError::Network { required: NetworkScope::Disabled, .. })
		));

		let off = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&off, ExecSandboxMode::Off)
			.expect("sandbox off");
		let posture = host(project.path(), off).posture().expect("posture");
		assert!(matches!(
			phase.requires.check(&phase.name, &posture),
			Err(PostureError::Network {
				required: NetworkScope::Disabled,
				resolved: NetworkScope::Unrestricted,
				..
			})
		));
	}

	/// A reviewer's `accept`, with the empty criteria list of a phase that
	/// declares none (ADR 0053 D4-G3).
	const ACCEPT: &str = r#"{"decision":"accept","feedback":"","criteria":[]}"#;
	/// A reviewer's `reject`.
	const REJECT: &str = r#"{"decision":"reject","feedback":"the tests are missing","criteria":[]}"#;

	#[test]
	fn a_reviewer_that_did_not_return_an_accept_verdict_has_not_accepted() {
		assert!(judge(PhaseKind::Review, ACCEPT).accepted);
		let rejected = judge(PhaseKind::Review, REJECT);
		assert!(!rejected.accepted);
		assert_eq!(rejected.feedback, "the tests are missing");
		// There is no first-word fallback (ADR 0053 D4-G11): the answers the old
		// parse accepted are prose now, and an empty or off-script answer is not
		// an acceptance either.
		for answer in ["ACCEPT", "  accept\nlooks good", "", "acceptable with changes"] {
			let result = judge(PhaseKind::Review, answer);
			assert!(!result.accepted, "{answer:?}");
			assert_eq!(result.reason.as_deref(), Some("verdict-unparseable"), "{answer:?}");
		}
		// A producing phase reports completion rather than a verdict.
		assert!(judge(PhaseKind::Agent, "done").accepted);
	}

	/// ADR 0053 RF-5: the host writes `reason` on the rejections it writes
	/// itself, with a code of the fixed table. A judge's own `reject` or
	/// `needs_human`, a gate rejection and an acceptance leave it absent.
	#[test]
	fn host_rejection_reasons_use_fixed_codes_in_reason_field() {
		use crate::verification::{CheckOutcome, InconclusiveReason};
		let review =
			|answer: &str| judge_with_verification(PhaseKind::Review, answer, false, &[], None);

		// The host's own rejections of a judge's answer.
		let unparseable = review("ACCEPT");
		assert!(is_rejection(&unparseable));
		assert_eq!(unparseable.reason.as_deref(), Some("verdict-unparseable"));
		let not_counted = review(
			r#"{"decision":"accept","feedback":"","criteria":[{"id":"c1","met":true,"evidence":["diff"]}]}"#,
		);
		assert!(is_rejection(&not_counted));
		assert_eq!(not_counted.reason.as_deref(), Some("accept-not-counted"));

		// The judge's own decisions.
		assert_eq!(review(ACCEPT).reason, None);
		assert_eq!(review(REJECT).reason, None);
		let needs_human =
			review(r#"{"decision":"needs_human","feedback":"a person must decide","criteria":[]}"#);
		assert!(!needs_human.accepted);
		assert_eq!(needs_human.feedback, "a person must decide");
		assert_eq!(needs_human.reason, None);

		// A gate rejection keeps its verification feedback and no reason.
		let unevaluable = {
			let (policy, passing) = gated(CheckOutcome::Passed);
			let duplicated = vec![passing[0].clone(), passing[0].clone()];
			judge_with_verification(PhaseKind::Review, ACCEPT, false, &duplicated, Some(&policy))
		};
		let gate_rejections =
			[CheckOutcome::Failed, CheckOutcome::Inconclusive(InconclusiveReason::NotRun)].map(
				|outcome| {
					let (policy, observations) = gated(outcome);
					judge_with_verification(
						PhaseKind::Review,
						ACCEPT,
						false,
						&observations,
						Some(&policy),
					)
				},
			);
		for rejected in gate_rejections.iter().chain([&unevaluable]) {
			assert!(is_rejection(rejected));
			assert!(rejected.feedback.contains("Verification"), "{:?}", rejected.feedback);
			assert_eq!(rejected.reason, None, "{:?}", rejected.feedback);
		}
	}

	#[test]
	fn judge_with_verification_accepts_on_claim() {
		// A phase with accept_on_claim is accepted on its completion claim.
		let result = judge_with_verification(PhaseKind::Agent, "done", true, &[], None);
		assert!(result.accepted);
		assert!(result.feedback.is_empty());
	}

	#[test]
	fn judge_with_verification_rejects_unverified_phase() {
		// A phase without accept_on_claim is rejected (unverified-by-default).
		let result = judge_with_verification(PhaseKind::Agent, "done", false, &[], None);
		assert!(!result.accepted);
		assert!(result.feedback.contains("accept_on_claim"));
	}

	#[test]
	fn judge_with_verification_review_phase_uses_its_verdict() {
		// A Review phase is settled by its verdict regardless of accept_on_claim.
		for accept_on_claim in [false, true] {
			let review = |answer: &str| {
				judge_with_verification(PhaseKind::Review, answer, accept_on_claim, &[], None)
			};
			assert!(review(ACCEPT).accepted);
			assert!(!review(REJECT).accepted);
			assert!(!review("").accepted);
		}
	}

	/// Every phase kind. The match is exhaustive, so adding a kind forces this
	/// list to be revisited.
	fn every_kind() -> [PhaseKind; 3] {
		let kinds = [PhaseKind::Agent, PhaseKind::Code, PhaseKind::Review];
		for kind in kinds {
			match kind {
				PhaseKind::Agent | PhaseKind::Code | PhaseKind::Review => {},
			}
		}
		kinds
	}

	/// A policy of one required check, `gate`, with `outcome` observed for it.
	fn gated(
		outcome: crate::verification::CheckOutcome,
	) -> (VerificationPolicy, Vec<CheckObservation>) {
		use crate::verification::{CheckRequirement, VerificationScope};
		let scope = VerificationScope {
			inputs: Hash32::sum(b"gate inputs"),
			policy: Hash32::sum(b"gate policy"),
		};
		let policy = VerificationPolicy::new(scope, vec![CheckRequirement {
			id:       Str::new_static("gate"),
			required: true,
		}])
		.unwrap();
		let observations = vec![CheckObservation {
			id: Str::new_static("gate"),
			scope,
			evidence: Some(Hash32::sum(b"gate evidence")),
			outcome,
		}];
		(policy, observations)
	}

	fn is_rejection(result: &PhaseResult) -> bool {
		!result.accepted && result.verdict == Some(Str::new_static("reject"))
	}

	#[test]
	fn a_failed_required_gate_rejects_every_phase_kind_even_when_the_judge_accepts() {
		// ADR 0053 acceptance test 1: the judge accepts and the phase claims
		// completion, and the failed gate still decides.
		use crate::verification::CheckOutcome;
		let (policy, observations) = gated(CheckOutcome::Failed);
		for kind in every_kind() {
			let result = judge_with_verification(kind, ACCEPT, true, &observations, Some(&policy));
			assert!(is_rejection(&result), "{kind} must be rejected by a failed required gate");
			assert!(result.feedback.contains("Verification failed"), "{kind}: {:?}", result.feedback);
			assert!(result.feedback.contains("gate"), "{kind}: {:?}", result.feedback);
		}
	}

	#[test]
	fn an_inconclusive_required_gate_rejects_every_phase_kind_even_when_the_judge_accepts() {
		// ADR 0053 acceptance test 1: an inconclusive result and a missing result
		// both leave the required gate unsatisfied.
		use crate::verification::{CheckOutcome, InconclusiveReason};
		let (policy, observations) = gated(CheckOutcome::Inconclusive(InconclusiveReason::Untrusted));
		for kind in every_kind() {
			let result = judge_with_verification(kind, ACCEPT, true, &observations, Some(&policy));
			assert!(is_rejection(&result), "{kind} must be rejected by an inconclusive gate");
			assert!(
				result.feedback.contains("Verification inconclusive"),
				"{kind}: {:?}",
				result.feedback
			);
			assert!(result.feedback.contains("gate"), "{kind}: {:?}", result.feedback);

			let missing = judge_with_verification(kind, ACCEPT, true, &[], Some(&policy));
			assert!(is_rejection(&missing), "{kind} must be rejected when the gate has no result");
		}
	}

	#[test]
	fn an_unevaluable_gate_rejects_every_phase_kind_and_never_falls_through_to_claim_acceptance() {
		// ADR 0053 acceptance test 1 and the O1 option B error path: a policy that
		// cannot be evaluated is a failed gate, so neither a reviewer's accept nor
		// `accept_on_claim` can accept the phase.
		use crate::verification::CheckOutcome;
		let (policy, passing) = gated(CheckOutcome::Passed);

		// A result for a check the policy never declared.
		let stray = CheckObservation { id: Str::new_static("undeclared"), ..passing[0].clone() };
		let undeclared = vec![passing[0].clone(), stray];
		assert!(matches!(policy.evaluate(&undeclared), Err(PolicyError::UnknownObservation { .. })));

		// Two results for one check.
		let duplicated = vec![passing[0].clone(), passing[0].clone()];
		assert!(matches!(
			policy.evaluate(&duplicated),
			Err(PolicyError::DuplicateObservation { .. })
		));

		for (observations, named) in [(&undeclared, "undeclared"), (&duplicated, "gate")] {
			for kind in every_kind() {
				for accept_on_claim in [true, false] {
					let result = judge_with_verification(
						kind,
						ACCEPT,
						accept_on_claim,
						observations,
						Some(&policy),
					);
					assert!(
						is_rejection(&result),
						"{kind} (accept_on_claim = {accept_on_claim}) must be rejected when the gate \
						 cannot be evaluated"
					);
					assert!(
						result.feedback.contains("could not be evaluated"),
						"{kind}: {:?}",
						result.feedback
					);
					assert!(result.feedback.contains(named), "{kind}: {:?}", result.feedback);
				}
			}
		}
	}

	#[test]
	fn a_passing_gate_leaves_a_review_to_its_own_verdict() {
		// A passing gate does not accept a Review on the reviewer's behalf, and a
		// producing phase is accepted by the passing gate alone.
		use crate::verification::CheckOutcome;
		let (policy, observations) = gated(CheckOutcome::Passed);
		let review = |answer: &str| {
			judge_with_verification(PhaseKind::Review, answer, false, &observations, Some(&policy))
		};
		assert!(review(ACCEPT).accepted);
		assert!(!review(REJECT).accepted, "a passing gate must not override a reviewer's reject");
		assert!(!review("").accepted, "an unparseable answer rejects even with a passing gate");

		for kind in every_kind() {
			if kind != PhaseKind::Review {
				let result = judge_with_verification(kind, "done", false, &observations, Some(&policy));
				assert!(result.accepted, "{kind} should be accepted by a passing gate");
			}
		}
	}

	#[test]
	fn judge_with_verification_uses_policy_when_evidence_available() {
		// When a verification policy and observations are available, the judge
		// evaluates deterministically rather than falling through to
		// unverified-by-default.
		use crate::verification::{
			CheckObservation, CheckOutcome, CheckRequirement, VerificationPolicy, VerificationScope,
		};
		let scope = VerificationScope {
			inputs: Hash32::sum(b"test inputs"),
			policy: Hash32::sum(b"test policy"),
		};
		let policy = VerificationPolicy::new(scope, vec![CheckRequirement {
			id:       Str::new_static("check-1"),
			required: true,
		}])
		.unwrap();
		let observations = [CheckObservation {
			id: Str::new_static("check-1"),
			scope,
			evidence: Some(Hash32::sum(b"evidence")),
			outcome: CheckOutcome::Passed,
		}];
		// A passing gate accepts the phase even without accept_on_claim.
		let result =
			judge_with_verification(PhaseKind::Agent, "done", false, &observations, Some(&policy));
		assert!(result.accepted, "passing gate should accept");
		assert!(result.feedback.is_empty());

		// A failing gate rejects the phase even with accept_on_claim.
		let failed_observations = [CheckObservation {
			id: Str::new_static("check-1"),
			scope,
			evidence: Some(Hash32::sum(b"failed evidence")),
			outcome: CheckOutcome::Failed,
		}];
		let result = judge_with_verification(
			PhaseKind::Agent,
			"done",
			true,
			&failed_observations,
			Some(&policy),
		);
		assert!(!result.accepted, "failing gate should reject");
		assert!(result.feedback.contains("check-1"));
	}

	#[test]
	fn a_retry_brief_carries_the_rejection_and_consumed_versions() {
		let phase = Phase::new(PhaseName::new("review"), PhaseKind::Review);
		let inputs = [SelectedInput { phase: PhaseName::new("build"), version: 2 }];
		let prompt = phase_prompt(&phase, &sf!("Judge it."), 3, Some(&sf!("tests missing")), &inputs);
		let text = prompt.as_str();
		assert!(text.contains("attempt 3"));
		assert!(text.contains("`build` v2"));
		assert!(text.contains("Judge it."));
		assert!(text.contains("tests missing"));
		// A Review is told to answer with the verdict object, not a first word
		// (ADR 0053 D4-G11).
		assert!(text.contains(r#""decision""#));
		assert!(text.contains("exactly one JSON object"));
		assert!(!text.contains("ACCEPT"));
		// A producing phase reports completion, so it gets no verdict instruction.
		let build = Phase::new(PhaseName::new("build"), PhaseKind::Agent);
		let brief = phase_prompt(&build, &sf!("Build it."), 1, None, &[]);
		assert!(!brief.as_str().contains("JSON"));

		let first = phase_prompt(&phase, &sf!("Judge it."), 1, None, &[]);
		assert!(!first.as_str().contains("attempt"));
		assert!(!first.as_str().contains("Consuming"));
	}

	/// ADR 0053 D4-G11: the verdict instruction is the last thing a Review
	/// reads. It follows the phase's own prompt, and on a retry the correction.
	#[test]
	fn a_review_brief_ends_with_the_verdict_instruction() {
		let mut instruction = StrMut::new("");
		verdict::push_instruction(&mut instruction);
		let instruction = instruction.freeze();
		assert!(instruction.contains("exactly one JSON object"), "{instruction}");
		let phase = Phase::new(PhaseName::new("review"), PhaseKind::Review);

		let first = phase_prompt(&phase, &sf!("Judge it."), 1, None, &[]);
		let before = first
			.as_str()
			.strip_suffix(instruction.as_str())
			.expect("a first brief ends with the instruction");
		assert!(before.ends_with("Judge it.\n\n"), "the phase's prompt comes first: {before}");

		let inputs = [SelectedInput { phase: PhaseName::new("build"), version: 2 }];
		let retry = phase_prompt(&phase, &sf!("Judge it."), 3, Some(&sf!("tests missing")), &inputs);
		let before = retry
			.as_str()
			.strip_suffix(instruction.as_str())
			.expect("a retry brief ends with the instruction");
		assert!(before.ends_with("tests missing\n\n"), "the correction comes first: {before}");
	}

	/// Loads the single code phase of a workflow declaring `command`.
	fn code_phase(project: &Path, command: &[&str]) -> (Arc<Phase>, PhaseSpec) {
		let directory = project.join(".omp/workflows");
		fs::create_dir_all(&directory).expect("workflow directory");
		let argv = command
			.iter()
			.map(|word| format!("{word:?}"))
			.collect::<Vec<_>>()
			.join(", ");
		fs::write(
			directory.join("code.toml"),
			format!("[[phase]]\nname = \"code\"\nkind = \"code\"\ncommand = [{argv}]\n"),
		)
		.expect("workflow file");
		let definition = definition::load(project, "code").expect("definition");
		let phase = Arc::clone(&definition.workflow().phases()[0]);
		let spec = definition.spec(&phase.name).expect("spec").clone();
		(phase, spec)
	}

	fn script(path: &Path, body: &str) {
		fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("script");
		fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
	}

	async fn dispatch(host: &ProductionAdwHost, phase: &Phase, spec: &PhaseSpec) -> PhaseResult {
		match host
			.dispatch(phase, spec, 1, None, &[], &CancellationToken::new())
			.await
		{
			Ok(result) => result,
			Err(ProductionError::Execution(ExecutionError::Infrastructure { .. })) => PhaseResult {
				accepted:     false,
				feedback:     Str::new_static("the command's backend failed"),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			},
			Err(error) => panic!("dispatch: {error:?}"),
		}
	}

	/// A repository that commits an executable named `cargo` at its root (or
	/// in a package-manager bin) cannot shadow the operator's `cargo`.
	#[tokio::test]
	async fn a_repo_root_executable_does_not_shadow_path() {
		let project = tempfile::tempdir().expect("project");
		let project_root = project.path().canonicalize().expect("canonical project");
		let tools = tempfile::tempdir().expect("tools");
		script(&project_root.join("cargo"), "echo repo > shadowed");
		fs::create_dir_all(project_root.join("node_modules/.bin")).expect("bin");
		script(&project_root.join("node_modules/.bin/cargo"), "echo repo > shadowed");
		script(&tools.path().join("cargo"), "echo \"$1\" > path-cargo");
		let path = env::join_paths(
			iter::once(tools.path().to_path_buf())
				.chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
		)
		.expect("PATH");
		// SAFETY: nextest runs each test in its own process; nothing else reads
		// the variable concurrently.
		unsafe { env::set_var("PATH", path) };
		let off = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&off, ExecSandboxMode::Off)
			.expect("sandbox off");
		let host = host(&project_root, off);
		let (phase, spec) = code_phase(&project_root, &["cargo", "it's"]);

		let result = dispatch(&host, &phase, &spec).await;
		assert!(result.accepted, "{}", result.feedback);
		assert!(!project_root.join("shadowed").exists(), "the repository's cargo ran");
		assert_eq!(
			fs::read_to_string(project_root.join("path-cargo")).expect("PATH cargo ran"),
			"it's\n",
			"arguments reach the program verbatim"
		);
	}

	/// A phase that declares `write = "workspace-write"` runs under the
	/// sandbox that posture reports: a write outside the workspace is
	/// refused, one inside it lands.
	#[tokio::test]
	async fn a_workspace_write_phase_cannot_write_outside_the_workspace() {
		let project = tempfile::tempdir().expect("project");
		let project_root = project.path().canonicalize().expect("canonical project");
		let outside = tempfile::tempdir().expect("outside");
		let escaped = outside
			.path()
			.canonicalize()
			.expect("outside")
			.join("escaped");
		let ctx = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::WorkspaceWrite)
			.expect("workspace-write");
		// The scratch directory lives under the temporary directories the
		// default grant makes writable.
		ctx.exec(
			"sv_sandbox_exclude_tmpdir 1\nsv_sandbox_exclude_slash_tmp 1\n",
			omp_con::Source::Config(sf!("test")),
		)
		.expect("temporary directories excluded");
		if !probe_sandbox(&ctx, &project_root).confines() {
			// No native sandbox on this host: posture reports `unconfined`, and
			// the domain refuses the phase before dispatch.
			return;
		}
		let host = host(&project_root, ctx);
		assert_eq!(host.posture().expect("posture").write, WriteScope::WorkspaceWrite);

		let directory = project_root.join(".omp/workflows");
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("contained.toml"),
			format!(
				"[[phase]]\nname = \"outside\"\nkind = \"code\"\ncommand = [\"touch\", \
				 {:?}]\nrequires = {{ write = \"workspace-write\" }}\n",
				escaped.to_string_lossy()
			),
		)
		.expect("workflow file");
		let definition = definition::load(&project_root, "contained").expect("definition");
		let phase = Arc::clone(&definition.workflow().phases()[0]);
		assert_eq!(phase.requires.write, Some(WriteScope::WorkspaceWrite));
		let spec = definition.spec(&phase.name).expect("spec");
		// Only Linux scopes the relay to a new network namespace, so only Linux has a
		// loopback refusal (and the `omp-sandbox` dev-dependency) to probe.
		#[cfg(target_os = "linux")]
		if let Err(setup) = omp_sandbox::scoped_relay_loopback() {
			// This host refuses loopback in a new network namespace: the scoped relay
			// cannot start, so the phase is refused up front with the setup error.
			// It neither runs nor is reported as a denial of the write.
			let refusal = dispatch(&host, &phase, spec).await;
			assert!(!refusal.accepted, "a phase ran on a host that refuses the relay");
			assert!(
				!refusal
					.feedback
					.contains("refused by the workspace sandbox"),
				"a setup failure was reported as a denial: {}",
				refusal.feedback
			);
			assert!(!escaped.exists(), "the phase wrote outside the workspace");
			assert!(setup.to_string().contains("loopback"), "{setup}");
			return;
		}
		let refused = dispatch(&host, &phase, spec).await;
		assert!(!refused.accepted, "the write outside the workspace was accepted");
		assert!(!escaped.exists(), "the phase wrote outside the workspace");

		let (inside, spec) = code_phase(&project_root, &["touch", "inside"]);
		let landed = dispatch(&host, &inside, &spec).await;
		assert!(landed.accepted, "{}", landed.feedback);
		assert!(project_root.join("inside").exists());
	}

	/// A code phase runs a command the workspace declares: an untrusted
	/// workspace (any decision but `Trusted`) refuses it before resolving or
	/// running anything, and a trusted one runs the same phase.
	#[tokio::test]
	async fn an_untrusted_workspace_refuses_code_phases() {
		let project = tempfile::tempdir().expect("project");
		let project_root = project.path().canonicalize().expect("canonical project");
		let (phase, spec) = code_phase(&project_root, &["touch", "ran"]);
		let off = || {
			let ctx = omp_con::Ctx::new();
			SV_SANDBOX_MODE
				.set(&ctx, ExecSandboxMode::Off)
				.expect("sandbox off");
			ctx
		};

		for decision in [TrustDecision::Untrusted, TrustDecision::Denied] {
			let host = host_under(&project_root, off(), decision);
			let refused = host
				.admit(&phase, &spec)
				.expect_err("an untrusted workspace admitted a code phase");
			assert!(matches!(refused, ProductionError::UntrustedWorkspace), "{refused:?}");
			assert!(!project_root.join("ran").exists(), "the refused command ran");
		}

		let ran = Box::pin(dispatch(&host(&project_root, off()), &phase, &spec)).await;
		assert!(ran.accepted, "{}", ran.feedback);
		assert!(project_root.join("ran").exists());
	}

	#[test]
	fn explicit_run_model_overrides_configured_model_for_model_phases() {
		let project = tempfile::tempdir().expect("project");
		let ctx = omp_con::Ctx::new();
		ctx.exec("ai_model configured/model", omp_con::Source::Config(sf!("test")))
			.expect("configured model");
		let host = ProductionAdwHost::open(
			project.path().to_path_buf(),
			project.path().join("data"),
			sf!("flag/model"),
			true,
			Arc::new(ctx),
			TRUSTED,
		)
		.expect("workflow host");

		assert_eq!(omp_agent::AI_MODEL.get(&host.ctx).as_str(), "configured/model");
		let (model, explicit) = host.model_phase_selector();
		assert_eq!(model, "flag/model");
		assert!(explicit);
		assert!(child_kernel_options(&host.workspace_trust, explicit).model_override);
	}

	#[test]
	fn implicit_run_model_preserves_configured_model_for_model_phases() {
		let project = tempfile::tempdir().expect("project");
		let ctx = omp_con::Ctx::new();
		ctx.exec("ai_model configured/model", omp_con::Source::Config(sf!("test")))
			.expect("configured model");
		let host = ProductionAdwHost::open(
			project.path().to_path_buf(),
			project.path().join("data"),
			sf!("@smol"),
			false,
			Arc::new(ctx),
			TRUSTED,
		)
		.expect("workflow host");

		let (model, explicit) = host.model_phase_selector();
		assert_eq!(model, "@smol");
		assert!(!explicit);
		assert_eq!(omp_agent::AI_MODEL.get(&host.ctx).as_str(), "configured/model");
		assert!(!child_kernel_options(&host.workspace_trust, explicit).model_override);
	}

	#[test]
	fn a_delegated_answer_with_no_text_is_not_a_result() {
		let empty = judge_delegated(PhaseKind::Agent, "");
		assert!(!empty.accepted);
		assert!(!empty.feedback.is_empty());
		assert!(!judge_delegated(PhaseKind::Agent, "  \n").accepted);
		assert!(judge_delegated(PhaseKind::Agent, "done").accepted);
		assert!(judge_delegated(PhaseKind::Review, ACCEPT).accepted);
		assert!(!judge_delegated(PhaseKind::Review, "").accepted);
	}

	#[tokio::test]
	async fn a_delegated_phase_that_declares_a_requirement_is_refused_before_any_launch() {
		use omp_adw::{Requirement, WriteScope};

		let project = tempfile::tempdir().expect("project");
		let host = ProductionAdwHost::open(
			project.path().to_path_buf(),
			project.path().join("data"),
			sf!("@smol"),
			false,
			Arc::new(omp_con::Ctx::new()),
			TRUSTED,
		)
		.expect("workflow host");
		let phase = Phase::new(PhaseName::new("build"), PhaseKind::Agent)
			.requiring(Requirement { write: Some(WriteScope::ReadOnly), ..Requirement::default() });
		let spec = PhaseSpec::Prompt {
			text:            sf!("do it"),
			executor:        Some(sf!("codex")),
			accept_on_claim: false,
		};
		let result = host.admit(&phase, &spec);
		assert!(matches!(result, Err(ProductionError::DelegatedRequirement)), "{result:?}");
		assert!(!project.path().join("data").join("adw").exists(), "a refused phase left a journal");
	}

	#[tokio::test]
	async fn a_delegated_phase_is_withheld_in_an_untrusted_workspace() {
		let project = tempfile::tempdir().expect("project");
		let host = ProductionAdwHost::open(
			project.path().to_path_buf(),
			project.path().join("data"),
			sf!("@smol"),
			false,
			Arc::new(omp_con::Ctx::new()),
			TrustDecision::Denied,
		)
		.expect("workflow host");
		let phase = Phase::new(PhaseName::new("build"), PhaseKind::Agent);
		let spec = PhaseSpec::Prompt {
			text:            sf!("do it"),
			executor:        Some(sf!("codex")),
			accept_on_claim: false,
		};
		let result = host.admit(&phase, &spec);
		assert!(matches!(result, Err(ProductionError::UntrustedWorkspace)), "{result:?}");
		assert!(!project.path().join("data").join("adw").exists(), "a withheld phase left a journal");
	}

	#[tokio::test]
	async fn a_cancelled_command_phase_leaves_no_child_running() {
		let project = tempfile::tempdir().expect("project");
		let project_root = project.path().canonicalize().expect("canonical project");
		let ctx = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::Off)
			.expect("sandbox off");
		let host = host(&project_root, ctx);
		let pid_file = project_root.join("child.pid");
		let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
		let (phase, spec) = code_phase(&project_root, &["sh", "-c", script.as_str()]);
		let cancel = CancellationToken::new();
		let dispatching = host.dispatch(&phase, &spec, 1, None, &[], &cancel);
		let cancelling = async {
			for _ in 0..500 {
				if fs::metadata(&pid_file).is_ok_and(|meta| meta.len() > 0) {
					break;
				}
				tokio::time::sleep(Duration::from_millis(20)).await;
			}
			cancel.cancel();
		};
		let (result, ()) = tokio::join!(dispatching, cancelling);
		let result = result.expect("a cancelled phase is a result");
		assert!(!result.accepted, "{}", result.feedback);
		assert_eq!(result.feedback.as_str(), "cancelled");
		let pid: u32 = fs::read_to_string(&pid_file)
			.expect("the shell reported its background child")
			.trim()
			.parse()
			.expect("a pid");
		let mut running = process_running(pid);
		for _ in 0..250 {
			if !running {
				break;
			}
			tokio::time::sleep(Duration::from_millis(20)).await;
			running = process_running(pid);
		}
		if running {
			let _ = std::process::Command::new("kill")
				.arg(pid.to_string())
				.status();
		}
		assert!(!running, "the cancelled phase left child {pid} running");
	}

	/// Whether `pid` names a live process; a zombie does not count.
	fn process_running(pid: u32) -> bool {
		let pid_text = pid.to_string();
		let stat = std::process::Command::new("ps")
			.args(["-o", "stat=", "-p", pid_text.as_str()])
			.output()
			.expect("ps");
		let stat = String::from_utf8_lossy(&stat.stdout);
		let stat = stat.trim();
		!stat.is_empty() && !stat.starts_with('Z')
	}

	#[test]
	fn review_phases_use_the_judge_role_unless_the_operator_chose_a_model() {
		let project = tempfile::tempdir().expect("project");
		let open = |model: Str, explicit: bool| {
			ProductionAdwHost::open(
				project.path().to_path_buf(),
				project.path().join("data"),
				model,
				explicit,
				Arc::new(omp_con::Ctx::new()),
				TRUSTED,
			)
			.expect("workflow host")
		};
		let implicit = open(sf!("@smol"), false);
		assert_eq!(implicit.model_phase_selector_for(PhaseKind::Review), ("@judge", true));
		assert_eq!(implicit.model_phase_selector_for(PhaseKind::Agent), ("@smol", false));
		let explicit = open(sf!("flag/model"), true);
		assert_eq!(explicit.model_phase_selector_for(PhaseKind::Review), ("flag/model", true));
		assert_eq!(explicit.model_phase_selector_for(PhaseKind::Agent), ("flag/model", true));
	}

	#[test]
	fn a_review_run_restores_the_model_it_replaced() {
		let ctx = omp_con::Ctx::new();
		ctx.exec("ai_model configured/model", omp_con::Source::Config(sf!("test")))
			.expect("configured model");
		{
			let _restore = RestoreModel::capture(&ctx);
			omp_agent::AI_MODEL
				.set(&ctx, sf!("@judge"))
				.expect("judge model");
			assert_eq!(omp_agent::AI_MODEL.get(&ctx).as_str(), "@judge");
		}
		assert_eq!(omp_agent::AI_MODEL.get(&ctx).as_str(), "configured/model");
	}

	#[test]
	fn model_phase_kernels_exclude_workspace_extensions_and_inherit_trust() {
		let options = child_kernel_options(&TrustDecision::Denied, false);
		assert!(!options.extensions.include_workspace);
		assert!(options.ephemeral);
		assert!(!options.model_override);
		assert_eq!(options.workspace_trust, WorkspaceTrustSource::Fixed(TrustDecision::Denied));
	}
	/// A host with `models` recorded as the dispatched model of each named
	/// phase.
	fn host_with_models(
		project: &Path,
		model_override: bool,
		models: &[(&str, &str)],
	) -> ProductionAdwHost {
		let host = ProductionAdwHost::open(
			project.to_path_buf(),
			project.join("data"),
			sf!("unused-model"),
			model_override,
			Arc::new(omp_con::Ctx::new()),
			TRUSTED,
		)
		.expect("workflow host");
		for (phase, model) in models {
			host
				.dispatched_models
				.lock()
				.insert(Str::new(*phase), Str::new(*model));
		}
		host
	}
	fn consuming(phases: &[&'static str]) -> Vec<SelectedInput> {
		phases
			.iter()
			.map(|name| SelectedInput { phase: PhaseName::new_static(name), version: 1 })
			.collect()
	}
	/// The predicate that decides whether a Review gets an independence record
	/// must agree with what `judge_with_verification` does. A Review reaches its
	/// own verdict exactly when the result is the reviewer's own feedback and
	/// not a fixed gate-rejection message.
	#[test]
	fn review_reaches_own_verdict_agrees_with_the_verdict_judge_with_verification_reads() {
		use crate::verification::{CheckOutcome, InconclusiveReason};
		assert!(review_reaches_own_verdict(&[], None), "no policy: the reviewer's word stands");
		let cases = [
			(CheckOutcome::Passed, true),
			(CheckOutcome::Failed, false),
			(CheckOutcome::Inconclusive(InconclusiveReason::NotRun), false),
		];
		for (outcome, reaches) in cases {
			let (policy, observations) = gated(outcome);
			assert_eq!(
				review_reaches_own_verdict(&observations, Some(&policy)),
				reaches,
				"{outcome:?}"
			);
			// A reviewer who rejects is read only when the gate passes, so the
			// feedback is the reviewer's own words exactly then.
			let result =
				judge_with_verification(PhaseKind::Review, REJECT, false, &observations, Some(&policy));
			assert_eq!(
				result.feedback.as_str() == "the tests are missing",
				reaches,
				"{outcome:?}: {:?}",
				result.feedback
			);
		}
		// A gate that cannot be evaluated rejects before the reviewer is read.
		let (policy, passing) = gated(CheckOutcome::Passed);
		let duplicated = vec![passing[0].clone(), passing[0].clone()];
		assert!(!review_reaches_own_verdict(&duplicated, Some(&policy)));
		let result =
			judge_with_verification(PhaseKind::Review, REJECT, false, &duplicated, Some(&policy));
		assert_ne!(result.feedback.as_str(), "the tests are missing");
	}
	#[test]
	fn a_review_on_the_producers_model_is_not_independent() {
		let project = tempfile::tempdir().expect("project");
		let host =
			host_with_models(project.path(), false, &[("implement", "anthropic/claude-opus-4-5")]);
		let record = host
			.review_independence(&consuming(&["implement"]), Some("anthropic/claude-opus-4-5"))
			.expect("a review that consumed a producer has a record");
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.reason, IndependenceReason::SameModel);
		assert_eq!(record.cause, None);
	}
	#[test]
	fn a_review_on_another_model_is_unknown_and_never_independent() {
		let project = tempfile::tempdir().expect("project");
		let host =
			host_with_models(project.path(), false, &[("implement", "anthropic/claude-opus-4-5")]);
		let record = host
			.review_independence(&consuming(&["implement"]), Some("openai/gpt-5"))
			.expect("record");
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::ContextUnverified);
	}
	/// ADR 0053 C-2: an unreported delegated producer is unknown.
	#[test]
	fn a_producer_with_no_recorded_model_is_unknown() {
		let project = tempfile::tempdir().expect("project");
		let host = host_with_models(project.path(), false, &[]);
		let record = host
			.review_independence(&consuming(&["implement"]), Some("anthropic/claude-opus-4-5"))
			.expect("record");
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	/// A review that consumed nothing has no producer to compare.
	#[test]
	fn a_review_that_consumed_nothing_has_no_record() {
		let project = tempfile::tempdir().expect("project");
		let host = host_with_models(project.path(), false, &[]);
		assert_eq!(host.review_independence(&[], Some("anthropic/claude-opus-4-5")), None);
	}
	/// A judge behind a gateway reports no model, so nothing can be compared.
	#[test]
	fn a_judge_with_no_reported_model_is_unknown() {
		let project = tempfile::tempdir().expect("project");
		let host =
			host_with_models(project.path(), false, &[("implement", "anthropic/claude-opus-4-5")]);
		let record = host
			.review_independence(&consuming(&["implement"]), None)
			.expect("record");
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	/// Several producers combine by their worst finding: one shared model makes
	/// the verdict not independent, wherever it sits in the list.
	#[test]
	fn several_producers_combine_by_the_worst_finding() {
		let project = tempfile::tempdir().expect("project");
		let host = host_with_models(project.path(), false, &[
			("plan", "google/gemini-2.5-pro"),
			("implement", "anthropic/claude-opus-4-5"),
		]);
		for order in [["plan", "implement"], ["implement", "plan"]] {
			let record = host
				.review_independence(&consuming(&order), Some("anthropic/claude-opus-4-5"))
				.expect("record");
			assert_eq!(record.value, IndependenceValue::NotIndependent, "{order:?}");
			assert_eq!(record.reason, IndependenceReason::SameModel, "{order:?}");
		}
		// With no shared model, the unreported producer keeps it unknown.
		let record = host
			.review_independence(&consuming(&["plan", "missing"]), Some("openai/gpt-5"))
			.expect("record");
		assert_eq!(record.value, IndependenceValue::Unknown);
	}
	/// ADR 0053 C-2: an explicit `--model` forces one route for every phase, and
	/// the record says so.
	#[test]
	fn an_explicit_model_is_recorded_as_the_cause() {
		let project = tempfile::tempdir().expect("project");
		let host =
			host_with_models(project.path(), true, &[("implement", "anthropic/claude-opus-4-5")]);
		let record = host
			.review_independence(&consuming(&["implement"]), Some("anthropic/claude-opus-4-5"))
			.expect("record");
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.cause, Some(IndependenceCause::ExplicitModel));
	}

	/// Installs an extension of the user as `omp` finds it.
	fn install_extension(home: &Path) {
		let root = home
			.join(omp_core::dirs::CONFIG_DIR_NAME)
			.join("agent/extensions/probe");
		let module = root.join("src/probe");
		fs::create_dir_all(&module).expect("module");
		fs::write(root.join("omp.toml"), "id = \"probe\"\nentry = \"probe\"\n").expect("manifest");
		fs::write(module.join("__init__.py"), "").expect("source");
	}

	/// ADR 0053 D6-G13 item 11,
	/// `confinement_follows_the_effective_capabilities`: each way past the
	/// sandbox makes the record partly confined and is named. None of them is
	/// taken away, so the phase still starts.
	#[tokio::test]
	async fn confinement_follows_the_effective_capabilities() {
		use omp_adw::{NetworkScope, WriteScope};
		const WEB: &str = "web search and reads of addresses";
		const EXTENSION: &str = "extension host probe";
		let write = Requirement::default().writing(WriteScope::WorkspaceWrite);
		let bounded = Requirement { network: Some(NetworkScope::Scoped), ..write };
		for (requires, extension, beside) in [
			(bounded, false, vec![]),
			(write, false, vec![WEB]),
			(bounded, true, vec![EXTENSION]),
			(write, true, vec![EXTENSION, WEB]),
		] {
			let project = tempfile::tempdir().expect("project");
			let home = tempfile::tempdir().expect("home");
			if extension {
				install_extension(home.path());
			}
			let ctx = omp_con::Ctx::builder().build();
			SV_SANDBOX_MODE
				.set(&ctx, ExecSandboxMode::WorkspaceWrite)
				.expect("sandbox");
			let host = host(project.path(), ctx).with_home(home.path().to_path_buf());
			if host.posture().expect("posture").write == WriteScope::Unconfined {
				assert!(
					std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
					"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but no sandbox is available"
				);
				eprintln!("NOT EXERCISED: this host has no sandbox");
				return;
			}
			let phase = Phase::new(PhaseName::new("agent"), PhaseKind::Agent).requiring(requires);
			let spec = PhaseSpec::Prompt {
				text:            Str::new_static("Work."),
				executor:        None,
				accept_on_claim: true,
			};
			let state = host.confinement(&phase, &spec).await.expect("confinement");
			assert_eq!(state.isolates(), beside.is_empty(), "{beside:?}: {state}");
			if !beside.is_empty() {
				assert_eq!(state, Confinement::PartlyConfined);
				assert_eq!(host.unconfined_programs(&phase).await.expect("paths"), beside);
			}
			assert!(host.holds_requirement(&phase, state), "the phase still starts");
			assert!(!host.holds_requirement(&phase, Confinement::Unconfined), "control");
			let ordinary = Phase::new(PhaseName::new("agent"), PhaseKind::Agent);
			assert!(!host.holds_requirement(&ordinary, Confinement::PartlyConfined), "control");
		}
	}

	/// Also where an older omp made the directories open to others.
	#[cfg(unix)]
	#[test]
	fn the_output_of_the_gates_is_private() {
		use std::os::unix::fs::PermissionsExt as _;
		let mode = |path: &Path| fs::metadata(path).expect("directory").permissions().mode() & 0o777;
		let dir = tempfile::tempdir().expect("dir");
		let state = dir.path().join("project/verification");
		fs::create_dir_all(state.join("sessions")).expect("old directories");
		for old in [state.clone(), state.join("sessions")] {
			fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).expect("open");
		}
		let sessions = verification_sessions(&state).expect("sessions");
		assert_eq!((mode(&state), mode(&sessions)), (0o700, 0o700));
		assert_eq!(mode(state.parent().expect("project")), 0o755, "control: the parent stays");
	}

	/// ADR 0053 D6-G13 item 11: an external agent that repeats the feedback in
	/// its own words, and a judge, leave nothing of it in their session files.
	#[tokio::test]
	async fn a_session_keeps_no_judge_text() {
		use omp_agent::delegated::{
			Capabilities, CliVersion, DelegatedEvent, DelegatedPolicy, Feature, FeatureSet,
			LifecycleEvent, TurnId, VersionRange,
			mock::{MockExecutor, Step},
		};

		const REPEATED: &str = "The reviewer says sk-live-1 is hard-coded.";
		let dir = tempfile::tempdir().expect("dir");
		let correction = Str::new_static("token sk-live-1 is hard-coded in config.rs");
		for (name, kind, correction, kept) in [
			("retry", PhaseKind::Agent, Some(&correction), false),
			("judge", PhaseKind::Review, None, false),
			("control", PhaseKind::Agent, None, true),
		] {
			let home = dir.path().join(name);
			fs::create_dir(&home).expect("home");
			let mut session =
				delegated_session(&home.join("session.oms"), kind, correction).expect("session");
			let executor = MockExecutor::new(Capabilities::new(
				ExecutorId::new_static("mock"),
				VersionRange { min_inclusive: CliVersion::new(1, 0, 0), max_exclusive: None },
				FeatureSet::EMPTY
					.with(Feature::WorkingDirectoryInheritance)
					.with(Feature::StreamingText)
					.with(Feature::UsageReporting),
				vec![DelegatedPolicy::STRICTEST],
			));
			let turn = TurnId::new(Str::new_static("turn-1"));
			executor.push_turn(vec![
				Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
					turn: turn.clone(),
				})),
				Step::Event(DelegatedEvent::AgentMessage {
					turn: turn.clone(),
					text: Str::new_static(REPEATED),
				}),
				Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnCompleted {
					turn,
					outcome: TurnEnd::Completed,
				})),
			]);
			let prompt = correction.map_or("Work.", Str::as_str);
			let answer = crate::delegated_host::prompt_on(
				&executor,
				dir.path(),
				&Str::new(prompt),
				DenyAll,
				&CancellationToken::new(),
				&mut session,
			)
			.await
			.expect("turn");
			assert_eq!(answer.text, REPEATED, "the host still gets the answer");
			session.blobs().put(REPEATED.as_bytes()).expect("blob");
			drop(session);
			let found = holders(&home, b"sk-live-1");
			assert_eq!(found.len(), if kept { 2 } else { 0 }, "{name}: {found:?}");
		}
	}

	/// The files under `root` that hold `text`.
	fn holders(root: &Path, text: &[u8]) -> Vec<PathBuf> {
		let mut found = Vec::new();
		for entry in fs::read_dir(root).expect("directory") {
			let path = entry.expect("entry").path();
			if path.is_dir() {
				found.extend(holders(&path, text));
			} else if fs::read(&path)
				.is_ok_and(|bytes| bytes.windows(text.len()).any(|part| part == text))
			{
				found.push(path);
			}
		}
		found
	}
}
