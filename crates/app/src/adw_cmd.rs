//! Terminal presentation adapter for the driver-owned workflow host.

use std::{
	io::{self, IsTerminal as _, Write as _},
	path::{Path, PathBuf},
	sync::Arc,
};

use miette::IntoDiagnostic as _;
use omp_core::{Str, sf};
use omp_driver::{
	adw::{
		RunExit, RunStatus,
		capabilities::{self, Preflight},
		definition,
		production::{ProductionAdwHost, ProductionError},
		remote::AdwExecPolicy,
		resume::{
			OpenedHost, ResumeError, ResumeOutcome, ResumeRequest, RunRef, resume as shared_resume,
		},
	},
	workspace_trust::evaluate_workspace,
};
use omp_ext::{
	workflow_capability::PhaseCapabilities,
	workspace_trust::{WorkspaceTrust, inventory::WORKFLOWS_DIR},
};
use tokio_util::sync::CancellationToken;

use crate::{cli::AdwCommand, process_ctx_with};

/// Runs one workflow verb.
pub async fn run(command: AdwCommand) -> miette::Result<()> {
	match command {
		AdwCommand::List { project } => list(&project),
		AdwCommand::Run { workflow, project, model, max_attempts, exec_policy } => {
			let data_dir = omp_core::dirs::data_dir(None).into_diagnostic()?;
			let (_, code) =
				execute(&workflow, &project, data_dir, model, max_attempts, exec_policy).await?;
			if code == 0 {
				Ok(())
			} else {
				Err(miette::miette!("workflow exited with status {code}"))
			}
		},
		AdwCommand::Resume { journal, project, exec_policy } => {
			let data_dir = omp_core::dirs::data_dir(None).into_diagnostic()?;
			resume(&journal, &project, data_dir, exec_policy).await
		},
	}
}

fn list(project: &Path) -> miette::Result<()> {
	let names = definition::available(project);
	if names.is_empty() {
		println!("No workflows declared. Add `{WORKFLOWS_DIR}/<name>.toml` under the project root.");
		return Ok(());
	}
	for name in names {
		match definition::load(project, name.as_str()) {
			Ok(loaded) => {
				let phases = loaded.workflow().phases();
				println!("{name} ({} phases)", phases.len());
				for phase in phases {
					println!("  - {} [{}]", phase.name.as_str(), phase.kind);
				}
			},
			// A broken definition is reported in place rather than aborting the
			// listing: the operator asked what exists, and one invalid file does
			// not make the others unknowable.
			Err(error) => println!("{name} (invalid: {error})"),
		}
	}
	Ok(())
}

async fn execute(
	workflow: &str,
	project: &Path,
	data_dir: PathBuf,
	model: Option<Str>,
	max_attempts: u32,
	exec_policy: Option<AdwExecPolicy>,
) -> miette::Result<(PathBuf, u8)> {
	let definition = definition::load(project, workflow).into_diagnostic()?;
	// A run whose definition declares an effect with no reconciler is refused
	// before anything is journaled (ADR 0051 R1). Production registers none yet,
	// so such a definition does not start.
	let reconcilers = omp_driver::adw::reconcile::ReconcilerRegistry::default();
	omp_driver::adw::reconcile::check_declared(&definition.declared_effects(), &reconcilers)
		.into_diagnostic()?;
	let explicit = model.is_some();
	let model = model.unwrap_or_else(|| Str::new_static("default"));
	let host = open_host(project, data_dir.clone(), model.clone(), explicit)?;
	let host = match exec_policy {
		Some(policy) => host.with_exec_policy(policy),
		None => host,
	};
	let capabilities = authorize(&definition, &host)?;
	let host = host.with_capabilities(capabilities.clone());

	let (mut log, journal_path) = create_run_log(
		&definition,
		project,
		&data_dir,
		max_attempts,
		&model,
		explicit,
		&host,
		&capabilities,
	)?;
	println!("Recording run to `{}`.", journal_path.display());
	let cancel = CancellationToken::new();
	let exit = {
		let run =
			omp_driver::adw::run_with_log(&definition, max_attempts, &host, &cancel, Some(&mut log));
		until_stopped(&cancel, Box::pin(run)).await?
	}
	.into_diagnostic()?;
	print_exit(workflow, &exit);
	Ok((journal_path, exit.code))
}

/// Awaits `run`. When the user, the terminal or the system stops omp, it
/// cancels the run and still waits for it: that ends the active phase (a code
/// phase's process tree, a child turn), dispatches nothing further, and the
/// journal says that the run was cancelled.
async fn until_stopped<T>(
	cancel: &CancellationToken,
	run: impl Future<Output = T>,
) -> miette::Result<T> {
	tokio::pin!(run);
	tokio::select! {
		done = &mut run => Ok(done),
		signal = stop_signal() => {
			signal.into_diagnostic()?;
			cancel.cancel();
			Ok(run.await)
		},
	}
}

#[cfg(unix)]
async fn stop_signal() -> io::Result<()> {
	use tokio::signal::unix::{SignalKind, signal};

	let mut interrupt = signal(SignalKind::interrupt())?;
	let mut terminate = signal(SignalKind::terminate())?;
	let mut hangup = signal(SignalKind::hangup())?;
	tokio::select! {
		_ = interrupt.recv() => {},
		_ = terminate.recv() => {},
		_ = hangup.recv() => {},
	}
	Ok(())
}

#[cfg(not(unix))]
async fn stop_signal() -> io::Result<()> {
	tokio::signal::ctrl_c().await
}

/// Prints every attempt with what confined it, and how the run ended.
fn print_exit(workflow: &str, exit: &RunExit<ProductionError>) {
	for record in &exit.records {
		// Absent for an attempt that never started, and for one from a journal
		// that does not record it: that one is not known to have been confined.
		let confinement = match (record.confinement, record.status) {
			(Some(state), _) if record.unconfined_programs.is_empty() => sf!(" [{state}]"),
			(Some(state), _) => {
				sf!(" [{state}; not confined: {}]", record.unconfined_programs.join(", "))
			},
			(None, omp_driver::adw::PhaseStatus::Failed) => Str::default(),
			(None, _) => Str::new_static(" [unverified]"),
		};
		println!(
			"{} attempt {}: {} — {}{confinement}",
			record.phase,
			record.attempt,
			if record.status == omp_driver::adw::PhaseStatus::Accepted {
				"accepted"
			} else {
				"rejected"
			},
			record.decision
		);
		if record.status != omp_driver::adw::PhaseStatus::Accepted && !record.feedback.is_empty() {
			println!("{}", record.feedback);
		}
		if let Some(hint) = &record.hint {
			println!("{hint}");
		}
	}
	match &exit.status {
		RunStatus::Accepted => println!("Workflow `{workflow}` accepted every phase."),
		RunStatus::Halted | RunStatus::Blocked => println!(
			"Workflow `{workflow}` {}{}.",
			format!("{:?}", exit.status),
			exit
				.reason
				.as_deref()
				.map_or_else(String::new, |reason| format!(": {reason}"))
		),
		RunStatus::Failed(failure) => println!("Workflow `{workflow}` failed: {failure:?}."),
		RunStatus::Cancelled => println!("Workflow `{workflow}` cancelled."),
	}
}

/// Gets the user's one answer for everything that the workflow's phases need
/// beyond the sandbox settings, before the run has a journal or a phase. Only a
/// person at a terminal is asked.
fn authorize(
	definition: &omp_driver::adw::definition::WorkflowDefinition,
	host: &ProductionAdwHost,
) -> miette::Result<Vec<PhaseCapabilities>> {
	let needs_grant = definition
		.workflow()
		.phases()
		.iter()
		.any(|phase| !definition.needs(&phase.name).is_empty());
	if !needs_grant {
		return Ok(Vec::new());
	}
	if !host.workspace_trusted() {
		return Err(miette::miette!(
			"this project is not trusted, so its workflow cannot be granted anything: review the \
			 project, then run `omp trust` in it"
		));
	}
	let places = host.places();
	let ask = (io::stdin().is_terminal() && io::stdout().is_terminal()).then_some(ask);
	Preflight { definition, places: &places }
		.authorize(ask)
		.into_diagnostic()
}

/// Shows the preflight's question at the terminal and reads the answer.
fn ask(question: &str) -> io::Result<bool> {
	let mut out = io::stdout().lock();
	write!(out, "{question}Type yes to grant all of it and start: ")?;
	out.flush()?;
	let mut answer = String::new();
	io::stdin().read_line(&mut answer)?;
	Ok(answer.trim() == "yes")
}

/// Creates the run's journal at `<data dir>/adw/runs/<run-id>.oms` (ADR 0051
/// S2) and commits its start record.
fn create_run_log(
	definition: &omp_driver::adw::definition::WorkflowDefinition,
	project: &Path,
	data_dir: &Path,
	max_attempts: u32,
	model: &Str,
	model_explicit: bool,
	host: &ProductionAdwHost,
	capabilities: &[PhaseCapabilities],
) -> miette::Result<(omp_journal::runlog::RunLog, PathBuf)> {
	let run = omp_core::ulid::Ulid::generate().to_string();
	let path = omp_journal::create_adw_directory(data_dir, "runs")
		.into_diagnostic()?
		.join(format!("{run}.oms"));
	let root = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
	let head = omp_vcs::detect(&root)
		.ok()
		.flatten()
		.and_then(|repo| repo.head_id().ok().flatten());
	let start = omp_journal::runlog::RunStart {
		run: Str::from(run),
		workflow: Str::from(definition.workflow().name().as_str()),
		workflow_digest: Str::from(definition.digest()),
		// `omp adw run` takes no run inputs yet, so there is nothing to digest.
		input_digest: Str::default(),
		max_attempts,
		model: model.clone(),
		model_explicit,
		// What the host actually runs under, not what the command line said.
		exec_policy: Str::new_static(<&'static str>::from(host.exec_policy())),
		exec_fallback_local: host.exec_fallback_local(),
		workspace_trusted: host.workspace_trusted(),
		workspace_root: Str::from(root.display().to_string()),
		workspace_head: head.map(Str::from),
		created: Str::from(jiff::Timestamp::now().to_string()),
		capabilities: capabilities::recorded(capabilities),
	};
	let log = omp_journal::runlog::RunLog::create_private(&path, start)
		.map_err(|error| miette::miette!("could not create run log: {error}"))?;
	Ok((log, path))
}

/// The execution policy a run journal recorded, when it names one.
fn recorded_exec_policy(start: &omp_journal::runlog::RunStart) -> Option<AdwExecPolicy> {
	start.exec_policy.as_str().parse().ok()
}

async fn resume(
	journal_path: &Path,
	project: &Path,
	data_dir: PathBuf,
	exec_policy: Option<AdwExecPolicy>,
) -> miette::Result<()> {
	let ctx = Arc::new(process_ctx_with(project, omp_con::Ctx::builder())?);
	let request = ResumeRequest {
		run: RunRef::Journal(journal_path),
		project,
		require_trusted: false,
		approval_ceiling: None,
	};
	let cancel = CancellationToken::new();
	let run = Box::pin(resume_recorded(request, &data_dir, ctx, exec_policy, &cancel));
	let outcome = until_stopped(&cancel, run).await?.into_diagnostic()?;
	match outcome {
		ResumeOutcome::Resumed { workflow, journal, exit, .. } => {
			println!("Resumed workflow `{workflow}` from `{}`.", journal.display());
			print_exit(&workflow, &exit);
			exit_status(exit.code)
		},
		ResumeOutcome::Finished { workflow, journal, accepted } => {
			println!(
				"Workflow `{workflow}` already finished in `{}`; nothing to resume.",
				journal.display()
			);
			exit_status(u8::from(!accepted))
		},
	}
}

fn exit_status(code: u8) -> miette::Result<()> {
	if code == 0 {
		Ok(())
	} else {
		Err(miette::miette!("resumed workflow exited with status {code}"))
	}
}

pub(crate) async fn resume_recorded(
	request: ResumeRequest<'_>,
	data_dir: &Path,
	ctx: Arc<omp_con::Ctx>,
	exec_policy: Option<AdwExecPolicy>,
	cancel: &CancellationToken,
) -> Result<ResumeOutcome<ProductionError>, ResumeError<ProductionError>> {
	let project = request.project;
	shared_resume(
		request,
		|start: &omp_journal::runlog::RunStart| {
			let host = ProductionAdwHost::open(
				project.to_path_buf(),
				data_dir.to_path_buf(),
				start.model.clone(),
				start.model_explicit,
				Arc::clone(&ctx),
				evaluate_workspace(data_dir, project),
			)?;
			let host = match exec_policy.or_else(|| recorded_exec_policy(start)) {
				Some(policy) => host.with_exec_policy(policy),
				None => host,
			};
			// What the journal says was granted. The host starts no phase with it
			// unless the user's grant file and the workflow say the same.
			let host = host.with_capabilities(capabilities::from_record(&start.capabilities));
			let trust = if host.workspace_trusted() {
				WorkspaceTrust::Trusted
			} else {
				WorkspaceTrust::Untrusted
			};
			Ok(OpenedHost { host, trust })
		},
		cancel,
	)
	.await
}

fn cancelled_line(
	workflow: &Str,
	journal: &Path,
	at: &omp_driver::adw::resume::CancelledAt,
) -> Str {
	use omp_driver::adw::resume::CancelledAt;
	let run = journal
		.file_stem()
		.and_then(|stem| stem.to_str())
		.unwrap_or_default();
	match at {
		CancelledAt::BeforeAnyPhase => sf!(
			"Resume of workflow `{workflow}` cancelled before any phase ran; the run stays resumable."
		),
		CancelledAt::BetweenPhases => {
			sf!("Resume of workflow `{workflow}` cancelled between phases; the run stays resumable.")
		},
		CancelledAt::Interrupted { phase, attempt, may_have_effects: true } => sf!(
			"Resume of workflow `{workflow}` cancelled: phase `{phase}` attempt {attempt} was \
			 interrupted, its effects are unknown, and resuming will report it as uncertain \
			 (adw://{run})."
		),
		CancelledAt::Interrupted { phase, attempt, may_have_effects: false } => sf!(
			"Resume of workflow `{workflow}` cancelled: phase `{phase}` attempt {attempt} was \
			 interrupted with no possible effects, so resuming re-runs it (adw://{run})."
		),
	}
}

pub(crate) fn outcome_line(outcome: &ResumeOutcome<ProductionError>) -> Str {
	match outcome {
		ResumeOutcome::Resumed { workflow, journal, cancelled: Some(at), .. } => {
			cancelled_line(workflow, journal, at)
		},
		ResumeOutcome::Resumed { workflow, journal, exit, .. } => {
			sf!("Resumed workflow `{workflow}` from `{}`: {}.", journal.display(), exit_summary(exit))
		},
		ResumeOutcome::Finished { workflow, accepted, .. } => sf!(
			"Workflow `{workflow}` already finished ({}); nothing to resume.",
			if *accepted { "accepted" } else { "rejected" }
		),
	}
}

fn exit_summary(exit: &RunExit<ProductionError>) -> String {
	let state = match exit.status {
		RunStatus::Accepted => "accepted every phase",
		RunStatus::Halted => "halted",
		RunStatus::Blocked => "blocked",
		RunStatus::Failed(_) => "failed",
		RunStatus::Cancelled => "cancelled",
	};
	match exit.reason.as_deref() {
		Some(reason) => format!("{state} ({reason})"),
		None => state.to_owned(),
	}
}

pub(crate) fn recorded_run_ids() -> std::io::Result<Vec<String>> {
	let data_dir = omp_core::dirs::data_dir(None).map_err(std::io::Error::other)?;
	omp_envd::tool_url::recorded_run_ids(&omp_envd::tool_url::runs_dir(&data_dir))
}

/// Opens the workflow host under the operator's configuration: user
/// `config.cfg` and the project overlay decide the sandbox, network and
/// approval posture its phases run under and report, and the workspace's
/// trust decision, evaluated here once for the run (failing closed), decides
/// whether its code phases run at all.
pub fn open_host(
	project: &Path,
	data_dir: PathBuf,
	model: Str,
	model_override: bool,
) -> miette::Result<ProductionAdwHost> {
	let ctx = Arc::new(process_ctx_with(project, omp_con::Ctx::builder())?);
	let workspace_trust = evaluate_workspace(&data_dir, project);
	ProductionAdwHost::open(
		project.to_path_buf(),
		data_dir,
		model,
		model_override,
		ctx,
		workspace_trust,
	)
	.into_diagnostic()
}
