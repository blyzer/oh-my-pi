//! Production checker execution and journal-first repair composition.

use std::{
	future::Future,
	path::{Path, PathBuf},
	pin::Pin,
	sync::Arc,
	time::Duration,
};

use omp_adw::{NetworkScope, Posture, Requirement, WriteScope};
use omp_contract::posture::{ApprovalMode, effective_approval_mode};
use omp_core::{Str, sf};
use omp_dom::{NodeSpec, Op, Tag, Txn};
use omp_envd::{
	admission::probe_sandbox,
	exec_settings::{ExecSandboxMode, NetworkConfinement, SV_SANDBOX_MODE, network_confinement},
};
use omp_exec::{
	BackendId, Eligibility, EnvEntry, ExecutionBackend, ExecutionError, ExecutionEvent, ExecutionId,
	ExecutionPolicy, ExecutionRequest, ExecutionRun, FallbackPolicy, Intent, NeedSet, OutputSpec,
	Platform, PlatformRequirement, ResourceRequirements, ToolchainId, place,
};
use omp_exec_local::{Config as LocalConfig, LocalBackend};
use omp_ext::workspace_trust::TrustDecision;
use omp_journal::blob::BlobStore;
use omp_session::{ComponentRegistry, Session};
use omp_tool_settings::ToolSettings;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use super::{
	Assignment, BinaryResolver, CheckLogs, Checker, CheckerEffect, CheckerRunner, CleanseHost,
	FilesystemResolver, ProcessOutput, RepairOutcome, Report, TargetChoice, assignment_prompt,
	discovery_schema, scan_project_files,
};
use crate::{
	adw::remote::{AdwExecPolicy, SV_EXEC_POLICY},
	headless::{KernelOptions, kernel::LaunchExtensionPolicy},
	workspace_trust::{WorkspaceTrustSource, attach_options},
};

/// Boxed presentation failure retained as a typed UI boundary.
pub type PresentationError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Presentation-owned target and free-form request collection.
pub trait CleansePresentation: Send + Sync + 'static {
	/// Selects one checker, all checkers, or a custom request.
	fn pick_target<'a>(
		&'a self,
		checkers: &'a [Checker],
		cancel: &'a CancellationToken,
	) -> Pin<Box<dyn Future<Output = Result<TargetChoice, PresentationError>> + 'a>>;
	/// Collects a custom request.
	fn prompt_request<'a>(
		&'a self,
		cancel: &'a CancellationToken,
	) -> Pin<Box<dyn Future<Output = Result<Option<Str>, PresentationError>> + 'a>>;
	/// Shows how the environment runs the checkers' commands, when the user must
	/// know it.
	fn notice(&self, text: Str);
}

/// Production cleanse failure.
#[derive(Debug, thiserror::Error)]
pub enum ProductionError {
	/// Project path or process I/O failed.
	#[error("cleanse I/O failed")]
	Io(#[from] std::io::Error),
	/// Presentation failed.
	#[error("cleanse presentation failed")]
	Presentation(#[source] PresentationError),
	/// Kernel composition failed.
	#[error("cleanse child composition failed")]
	Headless(#[from] crate::headless::HeadlessError),
	/// Kernel turn failed.
	#[error("cleanse child turn failed")]
	Kernel(#[from] omp_agent::KernelError),
	/// Durable remainder projection failed.
	#[error("cleanse journal failed")]
	Session(#[from] omp_session::SessionError),
	/// JSON projection failed.
	#[error("cleanse JSON failed")]
	Json(#[from] serde_json::Error),
	/// The project Environment that backs the local checker execution could not
	/// start.
	#[error("cleanse project environment could not start")]
	Environment(#[from] omp_envd::EnvdError),
	/// The execution backend failed.
	#[error("cleanse execution backend failed")]
	Execution(#[source] ExecutionError),
	/// The sandbox or the host refused a checker's command.
	#[error("checker `{checker}` was refused")]
	Refused {
		/// The checker whose command was refused.
		checker: Str,
		/// What it lacked and what enforced it.
		#[source]
		refusal: omp_exec::Refusal,
	},
	/// The project blob store could not retain a checker's output.
	#[error("cleanse could not retain checker output")]
	Logs(#[from] omp_journal::blob::Error),
}

/// Production owner for one standalone cleanse run.
pub struct ProductionCleanseHost {
	root:            PathBuf,
	files:           Vec<PathBuf>,
	data_dir:        PathBuf,
	ctx:             Arc<omp_con::Ctx>,
	resolver:        FilesystemResolver,
	journal:         parking_lot::Mutex<Session>,
	/// The project blob store `artifact://sha256/<hex>` resolves from: every
	/// checker's complete output is retained here.
	logs:            BlobStore,
	presentation:    Arc<dyn CleansePresentation>,
	/// The workspace trust decision that checkers and repairs both run under.
	workspace_trust: TrustDecision,
	/// The project Environment, started by the first routed checker.
	environment:     OnceCell<omp_envd::ProjectEnvironment>,
}

/// Kernel options for a cleanse model phase.
///
/// Workspace-owned native extensions (`.omp/extensions`) are excluded: a
/// project must not also choose the code its own cleanse phases' kernels
/// load. The ADW host makes the same choice for its model phases.
fn child_kernel_options(workspace_trust: &TrustDecision) -> KernelOptions {
	KernelOptions {
		ephemeral: true,
		extensions: LaunchExtensionPolicy {
			include_workspace: false,
			..LaunchExtensionPolicy::default()
		},
		workspace_trust: WorkspaceTrustSource::Fixed(workspace_trust.clone()),
		..KernelOptions::default()
	}
}

impl ProductionCleanseHost {
	/// Opens checker discovery and a journal-first parent session, running under
	/// `workspace_trust`, the workspace's trust decision.
	pub fn open(
		root: PathBuf,
		data_dir: PathBuf,
		ctx: Arc<omp_con::Ctx>,
		workspace_trust: TrustDecision,
		presentation: Arc<dyn CleansePresentation>,
	) -> Result<Self, ProductionError> {
		let root = std::fs::canonicalize(root)?;
		let files = scan_project_files(&root).map_err(|source| std::io::Error::other(source))?;
		let state = omp_env::project_state::directory(&data_dir, &root)?;
		let logs = BlobStore::open(omp_env::project_state::blob_store(&state))?;
		let sessions = state.join("sessions");
		std::fs::create_dir_all(&sessions)?;
		let path = sessions.join(format!("cleanse-{}.oms", omp_core::Ulid::generate()));
		let journal = Session::create(path, ComponentRegistry::standard())?;
		Ok(Self {
			root,
			files,
			data_dir,
			ctx,
			resolver: FilesystemResolver,
			journal: parking_lot::Mutex::new(journal),
			logs,
			presentation,
			workspace_trust,
			environment: OnceCell::new(),
		})
	}

	async fn run_child(
		&self,
		model: &str,
		prompt: Str,
		cancel: &CancellationToken,
	) -> Result<Str, ProductionError> {
		let ctx = Arc::clone(&self.ctx);
		let (mut kernel, mut session, _) = crate::headless::compose_kernel(
			&self.data_dir,
			&self.root,
			model,
			ctx,
			child_kernel_options(&self.workspace_trust),
		)
		.await?;
		let outcome = kernel
			.run_turn(
				&mut session,
				omp_agent::TurnInput { text: prompt, attachments: Vec::new() },
				omp_agent::RunControl::new(cancel.clone(), None),
			)
			.await?;
		Ok(outcome.assistant_text)
	}

	async fn environment_owner(&self) -> Result<&omp_envd::ProjectEnvironment, ProductionError> {
		self
			.environment
			.get_or_try_init(|| async {
				let state_dir = omp_env::project_state::directory(&self.data_dir, &self.root)?;
				std::fs::create_dir_all(&state_dir)?;
				let environment = omp_envd::ProjectEnvironment::attach(
					&self.root,
					&state_dir,
					attach_options(&self.root, &self.ctx, self.workspace_trust.trust()),
				)
				.await?;
				if let Some(notice) = environment.fallback_notice.clone() {
					self.presentation.notice(notice);
				}
				Ok(environment)
			})
			.await
	}

	fn posture(&self) -> Posture {
		let sandbox = probe_sandbox(&self.ctx, &self.root);
		let mode = SV_SANDBOX_MODE.get(&self.ctx);
		let unconfined = mode != ExecSandboxMode::Off && !sandbox.confines();
		Posture {
			write:    match mode {
				_ if unconfined => WriteScope::Unconfined,
				ExecSandboxMode::ReadOnly => WriteScope::ReadOnly,
				ExecSandboxMode::WorkspaceWrite => WriteScope::WorkspaceWrite,
				ExecSandboxMode::Off => WriteScope::Unconfined,
			},
			network:  match network_confinement(&self.ctx, sandbox) {
				NetworkConfinement::Unconfined => NetworkScope::Unrestricted,
				NetworkConfinement::Disabled => NetworkScope::Disabled,
				NetworkConfinement::Scoped => NetworkScope::Scoped,
			},
			approval: match effective_approval_mode(
				ToolSettings::from_con(&self.ctx)
					.with_workspace_trust(self.workspace_trust.trust())
					.configured_approval(),
				sandbox,
			) {
				ApprovalMode::AlwaysAsk => omp_adw::ApprovalScope::AlwaysAsk,
				ApprovalMode::Write => omp_adw::ApprovalScope::Write,
				ApprovalMode::Yolo => omp_adw::ApprovalScope::Yolo,
			},
		}
	}

	fn exec_policy(&self) -> ExecutionPolicy {
		let fallback = match SV_EXEC_POLICY.get(&self.ctx) {
			AdwExecPolicy::LocalOnly => FallbackPolicy::LocalOnly,
			AdwExecPolicy::LocalPreferred => FallbackPolicy::LocalPreferred,
			AdwExecPolicy::RemotePreferred => FallbackPolicy::RemotePreferred,
			AdwExecPolicy::RemoteOnly => FallbackPolicy::RemoteOnly,
		};
		ExecutionPolicy { fallback, cache: omp_exec::CachePolicy::Off }
	}

	/// Retains a checker's complete streams where `artifact://` addresses
	/// resolve, so a diagnostic cites them instead of carrying a cut excerpt.
	fn retain(&self, stdout: &[u8], stderr: &[u8]) -> Result<CheckLogs, ProductionError> {
		Ok(CheckLogs { stdout: self.logs.put(stdout)?, stderr: self.logs.put(stderr)? })
	}

	/// Records the refusal of a checker in the run's journal and returns it as
	/// the run's failure: no repair can make a refused checker pass.
	fn refused(
		&self,
		checker: &Checker,
		refusal: &omp_exec::Refusal,
		stdout: &[u8],
		stderr: &[u8],
	) -> ProductionError {
		let record = serde_json::json!({
			"checker": checker.id.as_str(),
			"refusal": crate::refusal::record(refusal),
		});
		if let Err(error) = self.journal_node("cleanse.refusal", "cleanse-refusal", &record) {
			return error;
		}
		self.presentation.notice(crate::refusal::explain(
			checker.id.as_str(),
			refusal,
			stdout,
			stderr,
		));
		ProductionError::Refused { checker: checker.id.clone(), refusal: refusal.clone() }
	}

	fn journal_node(
		&self,
		label: &'static str,
		tag: &'static str,
		data: &impl serde::Serialize,
	) -> Result<(), ProductionError> {
		let mut session = self.journal.lock();
		let cause = session
			.head()
			.ok_or(omp_session::SessionError::NoActiveTurn)?;
		let data = serde_json::value::to_raw_value(data)?;
		let parent = session.dom().meta();
		let after = session.dom().children(parent).last().copied();
		session.patch(Txn {
			cause,
			label: Some(Str::new_static(label)),
			ops: vec![Op::Ins {
				parent,
				after,
				node: NodeSpec::new(Tag::Custom(Str::new_static(tag))).with_prop(
					omp_dom::PropKey::Custom(Str::new_static("data")),
					omp_dom::Value::Json(data),
				),
			}],
		})?;
		Ok(())
	}
}

impl BinaryResolver for ProductionCleanseHost {
	fn resolve(&self, names: &[&str]) -> Option<PathBuf> {
		self.resolver.resolve(names)
	}
}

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

fn checker_eligibility(checker: &Checker) -> Eligibility {
	match checker.effect {
		// A mutating checker (e.g. `cargo fix`, formatters) writes the workspace
		// and cannot run remotely: a remote action cannot apply those writes back.
		CheckerEffect::Mutating => Eligibility::LocalRequired,
		// A read-only checker is a candidate for remote offload.
		CheckerEffect::ReadOnly => Eligibility::RemotePreferred,
	}
}

fn checker_intent(checker: &Checker) -> Intent {
	if checker.test {
		Intent::Test
	} else {
		Intent::Check
	}
}

impl CheckerRunner for ProductionCleanseHost {
	type Error = ProductionError;

	fn run_checker(
		&self,
		checker: &Checker,
		cancel: &CancellationToken,
		partials: Option<flume::Sender<ProcessOutput>>,
	) -> impl Future<Output = Result<ProcessOutput, Self::Error>> + Send {
		let checker = checker.clone();
		let cancel = cancel.clone();
		let policy = self.exec_policy();
		async move {
			let environment = self.environment_owner().await?;
			let platform = local_platform();
			let backend = LocalBackend::new(LocalConfig {
				id: BackendId::new_static("local"),
				root: self.root.clone(),
				host: environment.exec_host(),
				platform,
				enforced: self.posture(),
			});

			// Build argv: the resolved binary as argv[0] plus all args.
			let mut argv: Vec<Str> = Vec::with_capacity(checker.args.len() + 1);
			argv.push(Str::new(checker.binary.to_string_lossy()));
			argv.extend(checker.args.iter().cloned());

			// cwd: make relative to root for the request, then LocalBackend
			// resolves it back to absolute.
			let cwd = checker
				.cwd
				.strip_prefix(&self.root)
				.map(|rel| Str::new(rel.to_string_lossy()))
				.unwrap_or_else(|_| Str::empty());

			let eligibility = checker_eligibility(&checker);
			let request = ExecutionRequest {
				id: ExecutionId::new(Str::from(omp_core::Ulid::generate().to_string())),
				intent: checker_intent(&checker),
				argv: Arc::from(argv),
				cwd,
				env: Arc::<[EnvEntry]>::from([]),
				inputs: None,
				outputs: OutputSpec::Logs,
				toolchain: ToolchainId::new_static("local"),
				caches: Arc::from([]),
				platform: PlatformRequirement {
					os:            platform.os,
					arch:          platform.arch,
					needs_network: false,
					needs:         NeedSet::new(),
				},
				requirement: Requirement::default(),
				resources: ResourceRequirements::default(),
				eligibility,
				timeout: Duration::from_secs(30 * 60),
			};

			// place() decides local vs remote; with no remote backend offered
			// here, remote-eligible requests go local under local-only/local-preferred,
			// and are unplaceable under remote-only with no backend configured.
			// For Slice 2, the local backend handles every admitted request.
			let _placement = place(&request, &[], &policy)
				.map_err(|e| ProductionError::Execution(ExecutionError::Unplaceable { need: e }))?;

			let mut run = match backend.start(request).await {
				Ok(run) => run,
				Err(ExecutionError::Refused { refusal }) => {
					return Err(self.refused(&checker, &refusal, b"", b""));
				},
				Err(error) if matches!(&error, ExecutionError::Infrastructure { .. }) => {
					// The command never started, so this is not a sandbox denial: name the
					// failure and every cause it carries. The run's only output is this
					// text, so retain it like any stream.
					let mut text = String::from("command did not start");
					let mut cause: Option<&dyn std::error::Error> = Some(&error);
					while let Some(next) = cause {
						text.push_str(": ");
						text.push_str(&next.to_string());
						cause = next.source();
					}
					let refused = omp_core::Str::from(text);
					return Ok(ProcessOutput {
						exit_code: Some(1),
						stdout:    Str::empty(),
						logs:      Some(self.retain(b"", refused.as_bytes())?),
						stderr:    refused,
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
						return Ok(ProcessOutput {
							exit_code: None,
							stdout:    sf!(""),
							stderr:    sf!("cancelled"),
							logs:      None,
						});
					},
				};
				match event {
					Some(ExecutionEvent::Output(frame)) => match frame.stream {
						omp_exec::Stream::Stdout | omp_exec::Stream::Combined => {
							stdout.extend_from_slice(&frame.bytes);
						},
						omp_exec::Stream::Stderr => {
							stderr.extend_from_slice(&frame.bytes);
						},
					},
					Some(ExecutionEvent::Settled(Ok(result))) => {
						let output = ProcessOutput {
							exit_code: match result.outcome {
								omp_exec::Outcome::Exited { code } => Some(code),
								omp_exec::Outcome::Signalled { .. } => None,
							},
							stdout:    Str::new(String::from_utf8_lossy(&stdout)),
							stderr:    Str::new(String::from_utf8_lossy(&stderr)),
							logs:      Some(self.retain(&stdout, &stderr)?),
						};
						if let Some(tx) = partials {
							let _ = tx.send(output.clone());
						}
						return Ok(output);
					},
					Some(ExecutionEvent::Settled(Err(ExecutionError::Refused { refusal }))) => {
						return Err(self.refused(&checker, &refusal, &stdout, &stderr));
					},
					Some(ExecutionEvent::Settled(Err(error))) => {
						return Err(ProductionError::Execution(error));
					},
					Some(_) => {},
					None => {
						return Err(ProductionError::Execution(ExecutionError::Infrastructure {
							source: Arc::new(std::io::Error::other(
								"local execution ended without a result",
							)),
						}));
					},
				}
			}
		}
	}
}

impl CleanseHost for ProductionCleanseHost {
	fn project_root(&self) -> &Path {
		&self.root
	}

	fn project_files(&self) -> &[PathBuf] {
		&self.files
	}

	fn pick_target(
		&self,
		checkers: &[Checker],
		cancel: &CancellationToken,
	) -> impl Future<Output = Result<TargetChoice, Self::Error>> {
		let presentation = Arc::clone(&self.presentation);
		let checkers = checkers.to_vec();
		let cancel = cancel.clone();
		async move {
			presentation
				.pick_target(&checkers, &cancel)
				.await
				.map_err(ProductionError::Presentation)
		}
	}

	fn prompt_request(
		&self,
		cancel: &CancellationToken,
	) -> impl Future<Output = Result<Option<Str>, Self::Error>> {
		let presentation = Arc::clone(&self.presentation);
		let cancel = cancel.clone();
		async move {
			presentation
				.prompt_request(&cancel)
				.await
				.map_err(ProductionError::Presentation)
		}
	}

	fn discover_custom(
		&self,
		request: &str,
		model: &str,
		cancel: &CancellationToken,
	) -> impl Future<Output = Result<Str, Self::Error>> + Send {
		let request = Str::new(request);
		let model = Str::new(model);
		async move {
			let prompt = Str::new(format!(
				"Discover exact checker argv for this project request: {request}. Return only JSON \
				 matching this schema: {}",
				discovery_schema()
			));
			self.run_child(model.as_str(), prompt, cancel).await
		}
	}

	fn repair_worker(
		&self,
		assignment: Assignment,
		worker: usize,
		peers: Vec<Assignment>,
		model: &str,
		followups: flume::Receiver<Vec<super::Diagnostic>>,
		cancel: &CancellationToken,
	) -> impl Future<Output = Result<RepairOutcome, Self::Error>> + Send {
		let model = Str::new(model);
		async move {
			let mut prompt = assignment_prompt(&assignment, worker, &peers).to_string();
			for batch in followups.try_iter() {
				prompt.push_str("\n");
				prompt.push_str(&format!("Additional diagnostics: {batch:?}"));
			}
			let output = self
				.run_child(model.as_str(), Str::new(prompt), cancel)
				.await?;
			Ok(RepairOutcome {
				name: Str::new(format!("CleanseA{worker}")),
				success: !output.is_empty(),
				output,
			})
		}
	}

	fn journal_remainder(&self, report: &Report) -> Result<(), Self::Error> {
		self.journal_node("cleanse.remainder", "cleanse-remainder", &format!("{report:?}"))
	}
}

#[cfg(test)]
mod tests {
	use std::{future::Future, pin::Pin, sync::Arc};

	use omp_core::Str;
	use omp_ext::workspace_trust::TrustDecision;
	use omp_journal::blob::BlobStore;
	use tokio_util::sync::CancellationToken;

	use super::{
		CleansePresentation, PresentationError, ProductionCleanseHost, child_kernel_options,
	};
	use crate::{
		cleanse::{Checker, TargetChoice},
		workspace_trust::WorkspaceTrustSource,
	};

	struct Cancelling;

	impl CleansePresentation for Cancelling {
		fn pick_target<'a>(
			&'a self,
			_: &'a [Checker],
			_: &'a CancellationToken,
		) -> Pin<Box<dyn Future<Output = Result<TargetChoice, PresentationError>> + 'a>> {
			Box::pin(std::future::ready(Ok(TargetChoice::Cancel)))
		}

		fn prompt_request<'a>(
			&'a self,
			_: &'a CancellationToken,
		) -> Pin<Box<dyn Future<Output = Result<Option<Str>, PresentationError>> + 'a>> {
			Box::pin(std::future::ready(Ok(None)))
		}

		fn notice(&self, _: Str) {}
	}

	#[test]
	fn model_phase_kernels_exclude_workspace_extensions() {
		let options = child_kernel_options(&TrustDecision::Denied);
		assert_eq!(options.workspace_trust, WorkspaceTrustSource::Fixed(TrustDecision::Denied));
		assert!(!options.extensions.include_workspace);
		assert!(options.ephemeral);
	}

	/// A recorded 23 KB `cargo test` run, far past the 12,000 characters a
	/// diagnostic once carried, lands whole in the project blob store that
	/// `artifact://sha256/<hex>` addresses resolve from.
	#[test]
	fn checker_output_is_retained_whole_where_artifact_addresses_resolve() {
		let project = tempfile::tempdir().expect("project");
		let data = tempfile::tempdir().expect("data directory");
		let host = ProductionCleanseHost::open(
			project.path().to_path_buf(),
			data.path().to_path_buf(),
			Arc::new(omp_con::Ctx::new()),
			TrustDecision::Untrusted,
			Arc::new(Cancelling),
		)
		.expect("cleanse host");
		let stdout = include_bytes!("../../../../fixtures/cargo/test-error.stdout");
		let stderr = include_bytes!("../../../../fixtures/cargo/test-error.stderr");
		let logs = host.retain(stdout, stderr).expect("retained output");
		let state =
			omp_env::project_state::directory(data.path(), project.path()).expect("project state");
		let store =
			BlobStore::open(omp_env::project_state::blob_store(&state)).expect("project blob store");
		assert_eq!(store.get(&logs.stdout).expect("stdout").as_ref(), stdout);
		assert_eq!(store.get(&logs.stderr).expect("stderr").as_ref(), stderr);
	}
}
