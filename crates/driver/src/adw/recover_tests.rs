//! Crash-point and reconciliation tests for resume (ADR 0051 D5, R1, R6).
//!
//! Each test kills a run at a named failpoint, drops the journal handle and
//! resumes what the journal recorded. The fake forge counts every pull request
//! a host creates, so a repeated effect shows as a second creation.
use std::{
	convert::Infallible,
	fs,
	future::{Future, ready},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
};

use omp_adw::{
	ApprovalScope, NetworkScope, Phase, Posture, Run, SelectedInput, WriteScope, replay,
};
use omp_core::Str;
use omp_ext::workspace_trust::inventory::WORKFLOWS_DIR;
use omp_journal::{
	failure::{FEEDBACK_NOT_KEPT, StopCause},
	idempotency::IdempotencyKey,
	runlog::{
		CapabilityRefusal, Confinement, ConfinementBasis, CriterionRecord, EffectKey, EvidenceRef,
		PhaseDispatch, PhaseSettle, RunDone, RunHalt, RunLog, RunRecord, RunStart, SettleStatus,
	},
};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::{
	AdwHost, Error, Failpoint, Failpoints, PhaseResult, PhaseSpec, Recovery, RunExit, RunStatus,
	WorkflowDefinition, definition, encode_posture,
	reconcile::{EffectContext, Reconciler, ReconcilerRegistry, Reconciliation, Reconciling},
	records_to_replay_events, resume_with, run_with,
};

const RUN: &str = "01JADWTEST0000000000000000";
/// One attempt per phase: a recovery that wrongly spent budget would halt.
const MAX_ATTEMPTS: u32 = 1;
const CONFINED: Posture = Posture {
	write:    WriteScope::ReadOnly,
	network:  NetworkScope::Disabled,
	approval: ApprovalScope::AlwaysAsk,
};
const UNCONFINED: Posture = Posture {
	write:    WriteScope::Unconfined,
	network:  NetworkScope::Unrestricted,
	approval: ApprovalScope::Write,
};
const EVERY_FAILPOINT: [Failpoint; 4] = [
	Failpoint::BeforeDispatchAppend,
	Failpoint::AfterDispatchAppend,
	Failpoint::BeforeSettleAppend,
	Failpoint::AfterSettleAppend,
];

/// The refusal of a command that lacked a host.
fn refused() -> PhaseResult {
	PhaseResult {
		accepted:     false,
		feedback:     Str::new_static("`curl` was refused"),
		verdict:      None,
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      Some(CapabilityRefusal {
			capability:  Str::new_static("network"),
			target:      Some(Str::new_static("example.com:443")),
			enforced_by: Str::new_static("egress-broker"),
			key:         None,
		}),
		facts:        None,
		hint:         None,
	}
}

/// Accepts every phase, but refuses `review` until its settings are changed.
struct Refuses {
	root:    PathBuf,
	changed: bool,
	seen:    Mutex<Vec<(String, u32)>>,
}

impl AdwHost for Refuses {
	type Error = Infallible;

	fn project_root(&self) -> &Path {
		&self.root
	}

	fn posture(&self) -> Result<Posture, Infallible> {
		Ok(UNCONFINED)
	}

	fn dispatch<'a>(
		&'a self,
		phase: &'a Phase,
		_spec: &'a PhaseSpec,
		attempt: u32,
		_correction: Option<&'a Str>,
		_inputs: &'a [SelectedInput],
		_cancel: &'a CancellationToken,
	) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
		self.seen.lock().push((phase.name.to_string(), attempt));
		let accepted = self.changed || phase.name.as_str() != "review";
		ready(Ok(if accepted {
			PhaseResult { accepted, feedback: Str::empty(), refusal: None, ..refused() }
		} else {
			refused()
		}))
	}
}

/// The system that owns the `pr.create` effect.
#[derive(Default)]
struct Forge {
	/// The key of every pull request a host created, one entry per creation.
	created: Mutex<Vec<String>>,
	/// The key of every lookup a reconciler served.
	asked:   Mutex<Vec<String>>,
}

/// How the host's gate settles an attempt whose effects happened.
#[derive(Clone, Copy)]
enum Gate {
	/// No gate: the host cannot settle without running the phase again.
	None,
	/// Accepts when every piece of evidence is a pull-request reference.
	Accepts,
	/// Rejects whatever the evidence says.
	Rejects,
	/// Rejects with [`judged_rejection`], the settle of a host that refused a
	/// judge's verdict.
	Judges,
}

/// A rejection with every ADR 0053 D4 settle field present.
fn judged_rejection() -> PhaseResult {
	PhaseResult {
		accepted:     false,
		feedback:     Str::new_static("criterion c1 is unmet"),
		verdict:      Some(Str::new_static("reject")),
		independent:  None,
		independence: None,
		reason:       Some(Str::new_static("accept-not-counted")),
		criteria:     Some(vec![CriterionRecord {
			id:       Str::new_static("c1"),
			met:      false,
			evidence: vec![EvidenceRef {
				reference: Str::new_static("gate:unit-tests"),
				resolved:  false,
				digest:    None,
			}],
		}]),
		confidence:   Some(800),
		probability:  Some(250),
		refusal:      None,
		facts:        None,
		hint:         None,
	}
}

/// Ships a pull request in `build` and accepts `review`.
struct Shipper {
	root:  PathBuf,
	forge: Arc<Forge>,
	seen:  Mutex<Vec<(String, u32)>>,
	gate:  Gate,
}

impl AdwHost for Shipper {
	type Error = Infallible;

	fn project_root(&self) -> &Path {
		&self.root
	}

	fn posture(&self) -> Result<Posture, Infallible> {
		Ok(UNCONFINED)
	}

	fn phase_posture(&self, phase: &Phase, _spec: &PhaseSpec) -> Result<Posture, Infallible> {
		Ok(if phase.name.as_str() == "build" {
			UNCONFINED
		} else {
			CONFINED
		})
	}

	fn confinement(
		&self,
		phase: &Phase,
		_spec: &PhaseSpec,
	) -> impl Future<Output = Result<Confinement, Infallible>> + Send {
		ready(Ok(if phase.name.as_str() == "build" {
			Confinement::Unconfined
		} else {
			Confinement::OmpConfined
		}))
	}

	fn dispatch<'a>(
		&'a self,
		phase: &'a Phase,
		_spec: &'a PhaseSpec,
		attempt: u32,
		_correction: Option<&'a Str>,
		_inputs: &'a [SelectedInput],
		_cancel: &'a CancellationToken,
	) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
		self
			.seen
			.lock()
			.push((phase.name.as_str().to_owned(), attempt));
		if phase.name.as_str() == "build" {
			let key = EffectKey::derive(RUN, "build", attempt, "pr.create").key;
			self.forge.created.lock().push(key.as_str().to_owned());
		}
		ready(Ok(PhaseResult {
			accepted:     true,
			feedback:     Str::default(),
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
		}))
	}

	fn settle_recovered<'a>(
		&'a self,
		_phase: &'a str,
		_spec: &'a PhaseSpec,
		_attempt: u32,
		evidence: &'a [Str],
	) -> impl Future<Output = Result<Option<PhaseResult>, Infallible>> + Send + 'a {
		ready(Ok(match self.gate {
			Gate::None => None,
			Gate::Accepts => Some(PhaseResult {
				accepted:     evidence
					.iter()
					.all(|found| found.as_str().starts_with("pr/")),
				feedback:     Str::default(),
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
			}),
			Gate::Rejects => Some(PhaseResult {
				accepted:     false,
				feedback:     Str::new_static("the pull request has no tests"),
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
			}),
			Gate::Judges => Some(judged_rejection()),
		}))
	}
}

/// Asks the fake forge whether the pull request for a key exists.
struct ForgeReconciler {
	forge: Arc<Forge>,
}

impl Reconciler for ForgeReconciler {
	fn reconcile<'a>(
		&'a self,
		key: &'a IdempotencyKey,
		_context: &'a EffectContext,
	) -> Reconciling<'a> {
		self.forge.asked.lock().push(key.as_str().to_owned());
		let found = self
			.forge
			.created
			.lock()
			.iter()
			.any(|created| created == key.as_str());
		Box::pin(ready(if found {
			Reconciliation::Happened(Str::from(format!("pr/{}", key.as_str())))
		} else {
			Reconciliation::NotHappened
		}))
	}
}

/// Answers every lookup the same way.
struct Fixed(Reconciliation);

impl Reconciler for Fixed {
	fn reconcile<'a>(
		&'a self,
		_key: &'a IdempotencyKey,
		_context: &'a EffectContext,
	) -> Reconciling<'a> {
		Box::pin(ready(self.0.clone()))
	}
}

/// Kills the process on the `nth` time `point` is reached.
struct CrashAt {
	point: Failpoint,
	nth:   usize,
	hits:  AtomicUsize,
}

impl CrashAt {
	const fn new(point: Failpoint, nth: usize) -> Self {
		Self { point, nth, hits: AtomicUsize::new(0) }
	}
}

impl Failpoints for CrashAt {
	fn crash_at(&self, point: Failpoint) -> bool {
		point == self.point && self.hits.fetch_add(1, Ordering::SeqCst) + 1 == self.nth
	}
}

/// One project, journal and forge.
struct World {
	project:    tempfile::TempDir,
	definition: WorkflowDefinition,
	journal:    PathBuf,
	forge:      Arc<Forge>,
}

impl World {
	/// A two-phase workflow whose `build` phase declares `effects`.
	fn new(effects: &[&str]) -> Self {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		let declared = effects
			.iter()
			.map(|effect| format!("\"{effect}\""))
			.collect::<Vec<_>>()
			.join(", ");
		fs::write(
			directory.join("ship.toml"),
			format!(
				"name = \"ship\"\n\n[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \
				 \"b\"\neffects = [{declared}]\n\n[[phase]]\nname = \"review\"\nkind = \
				 \"agent\"\nprompt = \"r\"\ndepends_on = [\"build\"]\n"
			),
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "ship").expect("definition");
		let journal = project.path().join("run.oms");
		Self { project, definition, journal, forge: Arc::new(Forge::default()) }
	}

	fn host(&self, gate: Gate) -> Shipper {
		Shipper {
			root: self.project.path().to_path_buf(),
			forge: Arc::clone(&self.forge),
			seen: Mutex::new(Vec::new()),
			gate,
		}
	}

	fn create(&self) -> RunLog {
		RunLog::create(&self.journal, self.start()).expect("create")
	}

	fn start(&self) -> RunStart {
		RunStart {
			run:                 Str::new_static(RUN),
			workflow:            Str::new_static("ship"),
			workflow_digest:     Str::from(self.definition.digest()),
			input_digest:        Str::default(),
			max_attempts:        MAX_ATTEMPTS,
			model:               Str::new_static("default"),
			model_explicit:      false,
			exec_policy:         Str::new_static("local-only"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new_static("/project"),
			workspace_head:      None,
			created:             Str::new_static("2026-12-16T00:00:00Z"),
			capabilities:        Vec::new(),
		}
	}

	fn records(&self) -> Vec<RunRecord> {
		RunLog::read(&self.journal).expect("read")
	}

	/// The engine state a journal replays to.
	fn snapshot(&self) -> omp_adw::RunSnapshot {
		let mut run = Run::new(self.definition.workflow().clone())
			.with_max_attempts(MAX_ATTEMPTS)
			.with_posture(UNCONFINED);
		replay(&mut run, &records_to_replay_events(&self.records()))
			.expect("the journal replays cleanly");
		run.snapshot()
	}

	/// Runs from the start and stops where `crash` says the process dies.
	async fn run_until(&self, host: &Shipper, crash: &CrashAt) {
		let mut log = self.create();
		let result = run_with(
			&self.definition,
			MAX_ATTEMPTS,
			host,
			&CancellationToken::new(),
			Some(&mut log),
			Some(crash),
		)
		.await;
		assert!(
			matches!(&result, Err(Error::Crashed(at)) if *at == crash.point),
			"the run stops at {:?}: {result:?}",
			crash.point
		);
	}

	/// Reopens the journal the way `omp adw resume` does and resumes it.
	async fn resume(
		&self,
		host: &Shipper,
		reconcilers: Option<&ReconcilerRegistry>,
		failpoints: Option<&dyn Failpoints>,
	) -> Result<RunExit<Infallible>, Error<Infallible>> {
		let (log, records) = RunLog::open(&self.journal, self.definition.digest()).expect("open");
		resume_with(
			&self.definition,
			MAX_ATTEMPTS,
			host,
			&CancellationToken::new(),
			log,
			&records,
			Recovery { reconcilers, failpoints },
		)
		.await
	}

	fn registry(&self) -> ReconcilerRegistry {
		let mut registry = ReconcilerRegistry::default();
		registry.register("pr.create", Arc::new(ForgeReconciler { forge: Arc::clone(&self.forge) }));
		registry
	}
}

fn dispatches(records: &[RunRecord]) -> Vec<(String, u32)> {
	records
		.iter()
		.filter_map(|record| match record {
			RunRecord::Dispatch(dispatch) => Some((dispatch.phase.to_string(), dispatch.attempt)),
			_ => None,
		})
		.collect()
}

fn settles(records: &[RunRecord], phase: &str) -> Vec<SettleStatus> {
	records
		.iter()
		.filter_map(|record| match record {
			RunRecord::Settle(settle) if settle.phase.as_str() == phase => Some(settle.status),
			_ => None,
		})
		.collect()
}

/// A journal whose `build` attempt declared `effects` and never settled.
fn open_attempt(world: &World, effects: &[&str]) {
	let mut log = world.create();
	log.append(&RunRecord::Dispatch(PhaseDispatch {
		phase:               Str::new_static("build"),
		attempt:             1,
		inputs:              Vec::new(),
		executor:            Str::new_static("native"),
		posture:             encode_posture(UNCONFINED),
		effects:             effects
			.iter()
			.map(|effect| EffectKey::derive(RUN, "build", 1, effect))
			.collect(),
		confinement:         Some(Confinement::Unconfined),
		unconfined_programs: Vec::new(),
		confinement_basis:   Some(ConfinementBasis::EffectiveCapabilities),
	}))
	.expect("open dispatch");
}

/// A refusal is no verdict on the work: with a budget of one attempt, the run
/// stops, no phase runs again, and a resume after the settings changed goes on
/// with the same attempt.
#[tokio::test]
async fn a_refused_attempt_stops_the_run_and_costs_nothing() {
	let world = World::new(&[]);
	let root = world.project.path().to_path_buf();
	let host = Refuses { root: root.clone(), changed: false, seen: Mutex::default() };
	let mut log = world.create();
	let exit = run_with(
		&world.definition,
		MAX_ATTEMPTS,
		&host,
		&CancellationToken::new(),
		Some(&mut log),
		None,
	)
	.await
	.expect("run");
	drop(log);
	assert_eq!(exit.status, RunStatus::Blocked);
	let expected = [("build".to_owned(), 1), ("review".to_owned(), 1)];
	assert_eq!(*host.seen.lock(), expected);
	let records = world.records();
	assert_eq!(settles(&records, "review"), []);
	assert!(
		matches!(records.last(), Some(RunRecord::Halt(halt))
			if halt.refusal == refused().refusal
				&& halt.reason == StopCause::CommandRefused.sentence()
				&& halt.texts.len() == 1),
		"{records:?}"
	);
	let reason = exit.reason.as_deref().unwrap_or_default();
	assert!(reason.contains("`curl` was refused"), "{reason}");

	// Resumed before anything changed, it stops at the same place again.
	for (changed, status) in [(false, RunStatus::Blocked), (true, RunStatus::Accepted)] {
		let host = Refuses { root: root.clone(), changed, seen: Mutex::default() };
		let (log, records) = RunLog::open(&world.journal, world.definition.digest()).expect("open");
		let exit = resume_with(
			&world.definition,
			MAX_ATTEMPTS,
			&host,
			&CancellationToken::new(),
			log,
			&records,
			Recovery::default(),
		)
		.await
		.expect("resume");
		assert_eq!(exit.status, status);
		assert_eq!(*host.seen.lock(), [("review".to_owned(), 1)]);
	}
	assert_eq!(settles(&world.records(), "review"), [SettleStatus::Accepted]);
}

/// A command phase whose requirement the host does not meet stops the run
/// before the agent phase in front of it is paid for.
#[tokio::test]
async fn an_unmet_requirement_of_a_later_command_stops_the_run_before_any_dispatch() {
	let world = World::new(&[]);
	let root = world.project.path().to_path_buf();
	fs::write(
		root.join(WORKFLOWS_DIR).join("strict.toml"),
		"[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \"b\"\n\n[[phase]]\nname = \
		 \"test\"\nkind = \"code\"\ncommand = [\"true\"]\ndepends_on = [\"build\"]\nrequires = { \
		 write = \"read-only\" }\n",
	)
	.expect("workflow file");
	let strict = definition::load(&root, "strict").expect("definition");
	let host = Refuses { root, changed: true, seen: Mutex::default() };
	let exit = run_with(&strict, MAX_ATTEMPTS, &host, &CancellationToken::new(), None, None)
		.await
		.expect("run");
	assert_eq!(exit.status, RunStatus::Blocked);
	assert!(host.seen.lock().is_empty(), "nothing was dispatched");
}

/// A phase that requires isolation counts as passed only when the journal says
/// that omp enforced it. Otherwise resume stops with the reason and runs
/// nothing: not the phase after it, and not the phase again.
#[tokio::test]
async fn a_pass_without_the_required_isolation_does_not_count_on_resume() {
	for (confinement, done, counts) in [
		(Some(Confinement::OmpConfined), false, true),
		(Some(Confinement::PartlyConfined), false, false),
		(Some(Confinement::Unconfined), false, false),
		(Some(Confinement::UnverifiedExternal), false, false),
		// A journal from before omp recorded it.
		(None, false, false),
		(Some(Confinement::OmpConfined), true, true),
		(Some(Confinement::PartlyConfined), true, false),
	] {
		let mut world = World::new(&[]);
		let root = world.project.path().to_path_buf();
		fs::write(
			root.join(WORKFLOWS_DIR).join("ship.toml"),
			"[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \"b\"\nrequires = { write = \
			 \"read-only\" }\n\n[[phase]]\nname = \"review\"\nkind = \"agent\"\nprompt = \
			 \"r\"\ndepends_on = [\"build\"]\n",
		)
		.expect("workflow file");
		world.definition = definition::load(&root, "ship").expect("definition");
		let mut log = world.create();
		let recorded = if done {
			&["build", "review"][..]
		} else {
			&["build"]
		};
		for phase in recorded {
			log.append(&RunRecord::Dispatch(PhaseDispatch {
				phase: Str::new_static(phase),
				attempt: 1,
				inputs: Vec::new(),
				executor: Str::new_static("native"),
				posture: encode_posture(CONFINED),
				effects: Vec::new(),
				confinement,
				unconfined_programs: Vec::new(),
				confinement_basis: Some(ConfinementBasis::EffectiveCapabilities),
			}))
			.expect("dispatch");
			log.append(&RunRecord::Settle(PhaseSettle {
				phase:        Str::new_static(phase),
				attempt:      1,
				status:       SettleStatus::Accepted,
				feedback:     Str::default(),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				texts:        Vec::new(),
				facts:        None,
			}))
			.expect("settle");
		}
		if done {
			log.append(&RunRecord::Done(RunDone { accepted: true }))
				.expect("done");
		}
		drop(log);

		let host = world.host(Gate::None);
		let exit = world.resume(&host, None, None).await.expect("resume");
		let case = format!("{confinement:?}, done {done}: {exit:?}");
		let ran = host.seen.lock().clone();
		if counts {
			assert_eq!(exit.status, RunStatus::Accepted, "{case}");
			assert_eq!(ran.len(), usize::from(!done), "{case}");
			continue;
		}
		assert_eq!(exit.status, RunStatus::Blocked, "{case}");
		assert_ne!(exit.code, 0, "{case}");
		assert!(ran.is_empty(), "{case}: ran {ran:?}");
		let reason = exit.reason.as_deref().unwrap_or_default();
		assert!(reason.contains("phase `build` requires isolation"), "{case}");
	}
}

/// ADR 0053 D6-G13 item 11, and the owner's decision on resume of 2026-12-29:
/// a journal of an older omp keeps its bytes, and what it says about a model
/// phase counts for no more than it was worth.
#[tokio::test]
async fn old_confinement_records_are_never_promoted() {
	const MARKED: Option<ConfinementBasis> = Some(ConfinementBasis::EffectiveCapabilities);
	let agent = "kind = \"agent\"\nprompt = \"b\"";
	let command = "kind = \"code\"\ncommand = [\"true\"]";
	for (kind, confinement, basis, programs, counts) in [
		(agent, Some(Confinement::OmpConfined), MARKED, vec![], true),
		(agent, Some(Confinement::OmpConfined), None, vec![], false),
		(agent, Some(Confinement::OmpConfined), Some(ConfinementBasis::Unknown), vec![], false),
		(agent, Some(Confinement::PartlyConfined), None, vec![], false),
		(agent, Some(Confinement::PartlyConfined), MARKED, vec!["extension host probe"], false),
		(agent, None, None, vec![], false),
		(command, Some(Confinement::OmpConfined), None, vec![], true),
		(command, Some(Confinement::Unconfined), None, vec![], false),
	] {
		let mut world = World::new(&[]);
		let root = world.project.path().to_path_buf();
		fs::write(
			root.join(WORKFLOWS_DIR).join("ship.toml"),
			format!(
				"[[phase]]\nname = \"first\"\n{kind}\nrequires = {{ write = \"read-only\" \
				 }}\n\n[[phase]]\nname = \"review\"\nkind = \"agent\"\nprompt = \"r\"\ndepends_on = \
				 [\"first\"]\n"
			),
		)
		.expect("workflow file");
		world.definition = definition::load(&root, "ship").expect("definition");
		let mut log = world.create();
		log.append(&RunRecord::Dispatch(PhaseDispatch {
			phase: Str::new_static("first"),
			attempt: 1,
			inputs: Vec::new(),
			executor: Str::new_static("native"),
			posture: encode_posture(CONFINED),
			effects: Vec::new(),
			confinement,
			unconfined_programs: programs.iter().copied().map(Str::new_static).collect(),
			confinement_basis: basis,
		}))
		.expect("dispatch");
		log.append(&RunRecord::Settle(PhaseSettle {
			phase:        Str::new_static("first"),
			attempt:      1,
			status:       SettleStatus::Accepted,
			feedback:     Str::default(),
			verdict:      None,
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			texts:        Vec::new(),
			facts:        None,
		}))
		.expect("settle");
		drop(log);
		let before = fs::read(&world.journal).expect("journal");

		let host = world.host(Gate::None);
		let exit = world.resume(&host, None, None).await.expect("resume");
		let case = format!("{kind}, {confinement:?}, {basis:?}: {exit:?}");
		let after = fs::read(&world.journal).expect("journal");
		assert!(after.starts_with(&before), "{case}: the old records keep their bytes");
		let ran = host.seen.lock().len();
		if counts {
			assert_eq!((exit.status, ran), (RunStatus::Accepted, 1), "{case}");
			continue;
		}
		assert_eq!((&exit.status, ran), (&RunStatus::Blocked, 0), "{case}");
		let told = exit.notices.join("\n");
		for part in ["phase `first` requires isolation", "Start a new run"]
			.into_iter()
			.chain(programs)
		{
			assert!(told.contains(part), "{part} in {told}");
		}
	}
}

/// A workflow without `requires` asks for no confinement, so its run goes on
/// from any state of an earlier phase. Resume changes no state on the way.
#[tokio::test]
async fn an_ordinary_workflow_resumes_from_any_recorded_confinement() {
	let marked = Some(ConfinementBasis::EffectiveCapabilities);
	for (confinement, basis) in [
		(Some(Confinement::PartlyConfined), marked),
		(Some(Confinement::UnverifiedExternal), marked),
		(Some(Confinement::Unconfined), marked),
		(Some(Confinement::OmpConfined), None),
		(None, None),
	] {
		let world = World::new(&[]);
		let mut log = world.create();
		log.append(&RunRecord::Dispatch(PhaseDispatch {
			phase: Str::new_static("build"),
			attempt: 1,
			inputs: Vec::new(),
			executor: Str::new_static("native"),
			posture: encode_posture(CONFINED),
			effects: Vec::new(),
			confinement,
			unconfined_programs: Vec::new(),
			confinement_basis: basis,
		}))
		.expect("dispatch");
		log.append(&RunRecord::Settle(PhaseSettle {
			phase:        Str::new_static("build"),
			attempt:      1,
			status:       SettleStatus::Accepted,
			feedback:     Str::default(),
			verdict:      None,
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			texts:        Vec::new(),
			facts:        None,
		}))
		.expect("settle");
		drop(log);
		let before = fs::read(&world.journal).expect("journal");
		let host = world.host(Gate::None);
		let exit = world.resume(&host, None, None).await.expect("resume");
		let case = format!("{confinement:?}, {basis:?}: {exit:?}");
		assert_eq!(exit.status, RunStatus::Accepted, "{case}");
		assert_eq!(host.seen.lock().len(), 1, "{case}: only the review runs");
		assert!(
			fs::read(&world.journal)
				.expect("journal")
				.starts_with(&before),
			"{case}"
		);
	}
}

/// A refused attempt that declared an effect may have had it before the
/// refusal, so it is reconciled like any other attempt that never settled.
#[tokio::test]
async fn a_refused_attempt_with_an_effect_is_not_simply_run_again() {
	let world = World::new(&["pr.create"]);
	open_attempt(&world, &["pr.create"]);
	let (mut log, _) = RunLog::open(&world.journal, world.definition.digest()).expect("open");
	log.append(&RunRecord::Halt(RunHalt {
		reason:  Str::new_static("refused"),
		refusal: refused().refusal,
		cause:   None,
		facts:   None,
		texts:   Vec::new(),
		phase:   None,
		attempt: None,
	}))
	.expect("halt");
	drop(log);

	let host = world.host(Gate::Accepts);
	let exit = world.resume(&host, None, None).await.expect("resume");
	assert_eq!(exit.status, RunStatus::Halted);
	assert!(host.seen.lock().is_empty(), "nobody knows whether the effect happened");
}

/// Acceptance test 1: the same terminal state as an uninterrupted run, with the
/// process killed at every dispatch and settle boundary of both phases.
#[tokio::test]
async fn a_run_killed_at_any_failpoint_recovers_to_the_uninterrupted_state() {
	let reference = World::new(&["pr.create"]);
	let mut log = reference.create();
	let exit = run_with(
		&reference.definition,
		MAX_ATTEMPTS,
		&reference.host(Gate::Accepts),
		&CancellationToken::new(),
		Some(&mut log),
		None,
	)
	.await
	.expect("uninterrupted run");
	assert_eq!(exit.status, RunStatus::Accepted);
	drop(log);
	let expected = reference.snapshot();
	for point in EVERY_FAILPOINT {
		// `build` is the first hit of each point, `review` the second.
		for nth in 1..=2 {
			let world = World::new(&["pr.create"]);
			let host = world.host(Gate::Accepts);
			world.run_until(&host, &CrashAt::new(point, nth)).await;
			if matches!(point, Failpoint::AfterDispatchAppend) && nth == 2 {
				let records = world.records();
				let dispatch = records
					.iter()
					.find_map(|record| match record {
						RunRecord::Dispatch(dispatch) if dispatch.phase.as_str() == "review" => {
							Some(dispatch)
						},
						_ => None,
					})
					.expect("review dispatch");
				assert_eq!(dispatch.posture, encode_posture(CONFINED));
			}
			let registry = world.registry();
			let exit = world
				.resume(&host, Some(&registry), None)
				.await
				.expect("resume");
			assert_eq!(exit.status, RunStatus::Accepted, "{point:?} hit {nth}");
			assert_eq!(world.snapshot(), expected, "{point:?} hit {nth}");
			assert_eq!(world.forge.created.lock().len(), 1, "{point:?} hit {nth}: one pull request");
		}
	}
}

/// Acceptance test 2: the pull request exists but `settle` was never written.
#[tokio::test]
async fn a_pull_request_that_exists_is_reconciled_and_not_created_again() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::Accepts);
	world
		.run_until(&host, &CrashAt::new(Failpoint::BeforeSettleAppend, 1))
		.await;
	let key = EffectKey::derive(RUN, "build", 1, "pr.create").key;
	let registry = world.registry();
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	assert_eq!(exit.status, RunStatus::Accepted);
	assert_eq!(
		*world.forge.asked.lock(),
		[key.as_str().to_owned()],
		"recovery asked about the key the dispatch recorded"
	);
	assert_eq!(world.forge.created.lock().len(), 1, "no second pull request");
	assert_eq!(settles(&world.records(), "build"), [SettleStatus::Accepted]);
	assert_eq!(
		exit
			.records
			.first()
			.map(|record| (record.phase.to_string(), record.attempt)),
		Some((String::from("build"), 1)),
		"the recovered attempt is reported with the resumed run's phases"
	);
}

#[tokio::test]
async fn an_effect_that_did_not_happen_is_dispatched_again_as_the_same_attempt() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::Accepts);
	world
		.run_until(&host, &CrashAt::new(Failpoint::AfterDispatchAppend, 1))
		.await;
	assert!(world.forge.created.lock().is_empty(), "the host never ran");
	let registry = world.registry();
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	assert_eq!(exit.status, RunStatus::Accepted, "a budget of one survives the recovery");
	let records = world.records();
	assert_eq!(dispatches(&records), [
		(String::from("build"), 1),
		(String::from("build"), 1),
		(String::from("review"), 1)
	]);
	assert!(
		!records
			.iter()
			.any(|record| matches!(record, RunRecord::Uncertain(_))),
		"an effect that did not happen is not uncertain"
	);
	assert_eq!(world.forge.created.lock().len(), 1);
}

#[tokio::test]
async fn an_effect_that_happened_is_settled_by_the_hosts_gate_not_by_the_effect() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::Rejects);
	world
		.run_until(&host, &CrashAt::new(Failpoint::BeforeSettleAppend, 1))
		.await;
	let registry = world.registry();
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	let records = world.records();
	assert_eq!(settles(&records, "build"), [SettleStatus::Rejected], "the gate decided");
	assert!(
		records.iter().any(|record| matches!(record,
			RunRecord::Settle(settle) if settle.feedback == FEEDBACK_NOT_KEPT && settle.texts.len() == 1)),
		"the journal holds a reference and not the text"
	);
	assert_eq!(exit.records[0].feedback, "the pull request has no tests", "the operator gets it");
	assert_eq!(exit.status, RunStatus::Halted);
	assert!(exit.reason.is_some(), "the operator is told why");
	assert_eq!(world.forge.created.lock().len(), 1, "the effect is not repeated");
}

/// ADR 0053 D4-G9: the settle that recovery writes to the journal keeps the
/// reason, the criteria and both scores of the result the host's gate returned.
#[tokio::test]
async fn a_recovered_settle_keeps_the_gates_reason_criteria_and_scores() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::Judges);
	world
		.run_until(&host, &CrashAt::new(Failpoint::BeforeSettleAppend, 1))
		.await;
	let registry = world.registry();
	world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	let records = world.records();
	let recovered: Vec<_> = records
		.iter()
		.filter_map(|record| match record {
			RunRecord::Settle(settle) if settle.phase.as_str() == "build" => Some(settle),
			_ => None,
		})
		.collect();
	let [settle] = recovered.as_slice() else {
		panic!("recovery settles the build attempt once: {records:?}");
	};
	let gate = judged_rejection();
	assert_eq!(settle.status, SettleStatus::Rejected);
	assert_eq!(settle.feedback, gate.feedback);
	assert_eq!(settle.verdict, gate.verdict);
	assert_eq!(settle.reason, gate.reason);
	let met = |criteria: &Option<Vec<CriterionRecord>>| -> Vec<bool> {
		criteria.iter().flatten().map(|entry| entry.met).collect()
	};
	assert_eq!(met(&settle.criteria), met(&gate.criteria));
	assert_eq!(settle.texts.len(), 2, "the id and the reference of the judge are texts");
	assert_eq!(settle.confidence, gate.confidence);
	assert_eq!(settle.probability, gate.probability);
	// The fixture leaves none of the four absent, so a dropped field cannot
	// compare equal.
	assert!(settle.reason.is_some() && settle.criteria.is_some());
	assert!(settle.confidence.is_some() && settle.probability.is_some());
	assert_ne!(settle.confidence, settle.probability, "the scores are not swapped");
}

#[tokio::test]
async fn a_host_with_no_gate_leaves_an_effect_that_happened_to_a_human() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::None);
	world
		.run_until(&host, &CrashAt::new(Failpoint::BeforeSettleAppend, 1))
		.await;
	let registry = world.registry();
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	assert_eq!(exit.status, RunStatus::Halted);
	let records = world.records();
	assert!(settles(&records, "build").is_empty(), "nothing settles an unsettled effect");
	let Some(RunRecord::Uncertain(uncertain)) = records.get(records.len() - 2) else {
		panic!("the attempt is recorded uncertain: {records:?}");
	};
	assert_eq!(uncertain.cause, Some(StopCause::NotSettledFromEvidence));
	assert_eq!(uncertain.reason, StopCause::NotSettledFromEvidence.sentence());
	assert!(exit.reason.expect("a reason").contains("evidence: pr/"));
	assert!(matches!(records.last(), Some(RunRecord::Halt(_))));
	assert_eq!(host.seen.lock().len(), 1, "build is not dispatched again");
	assert_eq!(world.forge.created.lock().len(), 1);
}

#[tokio::test]
async fn a_mix_of_happened_and_not_happened_needs_a_human() {
	let world = World::new(&["git.push", "pr.create"]);
	open_attempt(&world, &["git.push", "pr.create"]);
	let mut registry = ReconcilerRegistry::default();
	registry
		.register("git.push", Arc::new(Fixed(Reconciliation::Happened(Str::new_static("push/ok")))));
	registry.register("pr.create", Arc::new(Fixed(Reconciliation::NotHappened)));
	let host = world.host(Gate::Accepts);
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	assert_eq!(exit.status, RunStatus::Halted);
	assert!(host.seen.lock().is_empty(), "nothing is dispatched");
	let reason = exit.reason.expect("the operator is told why");
	assert!(reason.as_str().contains("git.push: happened"), "{reason}");
	assert!(reason.as_str().contains("pr.create: not happened"), "{reason}");
	let records = world.records();
	assert!(matches!(&records[records.len() - 2], RunRecord::Uncertain(_)));
}

#[tokio::test]
async fn an_unknown_result_needs_a_human() {
	let world = World::new(&["pr.create"]);
	open_attempt(&world, &["pr.create"]);
	let mut registry = ReconcilerRegistry::default();
	registry.register("pr.create", Arc::new(Fixed(Reconciliation::Unknown)));
	let host = world.host(Gate::Accepts);
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("resume");
	assert_eq!(exit.status, RunStatus::Halted);
	assert!(host.seen.lock().is_empty(), "an unknown effect is never retried");
	assert!(matches!(world.records().last(), Some(RunRecord::Halt(_))));
}

#[tokio::test]
async fn a_recorded_effect_with_no_reconciler_needs_a_human() {
	let world = World::new(&["pr.create"]);
	open_attempt(&world, &["pr.create"]);
	let host = world.host(Gate::Accepts);
	let exit = world.resume(&host, None, None).await.expect("resume");
	assert_eq!(exit.status, RunStatus::Halted);
	assert!(host.seen.lock().is_empty(), "an effect nobody can reconcile is never retried");
	let reason = exit.reason.expect("the operator is told why");
	assert!(reason.as_str().contains("pr.create: unknown"), "{reason}");
}

#[tokio::test]
async fn recovery_that_is_killed_again_still_converges() {
	let world = World::new(&["pr.create"]);
	let host = world.host(Gate::Accepts);
	world
		.run_until(&host, &CrashAt::new(Failpoint::BeforeSettleAppend, 1))
		.await;
	let registry = world.registry();
	let crash = CrashAt::new(Failpoint::AfterSettleAppend, 1);
	let first = world.resume(&host, Some(&registry), Some(&crash)).await;
	assert!(
		matches!(&first, Err(Error::Crashed(Failpoint::AfterSettleAppend))),
		"the first resume dies after journaling the recovered settle: {first:?}"
	);
	let exit = world
		.resume(&host, Some(&registry), None)
		.await
		.expect("the second resume");
	assert_eq!(exit.status, RunStatus::Accepted);
	assert_eq!(settles(&world.records(), "build"), [SettleStatus::Accepted], "settled once");
	assert_eq!(world.forge.asked.lock().len(), 1, "the second resume had nothing to reconcile");
	assert_eq!(world.forge.created.lock().len(), 1);
}
