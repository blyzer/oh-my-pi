//! Where the free text of a run goes and what a resume gets back (ADR 0053
//! D6-G13 item 11, "Tests of Slice C"). Each test has a control in which the
//! rule does not apply.

use std::{
	collections::VecDeque,
	fs,
	future::Future,
	io,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use omp_adw::{ApprovalScope, NetworkScope, Phase, Posture, SelectedInput, WriteScope};
use omp_ai::auth::{KeyError, KeyId, key::EncryptionKey};
use omp_core::{Str, Ulid};
use omp_ext::workspace_trust::inventory::WORKFLOWS_DIR;
use omp_journal::{
	diagnostic::{self, EvidenceView},
	evidence::{NotStored, TextKind, TextState},
	failure::{FEEDBACK_NOT_KEPT, FEEDBACK_STORED, StopCause, is_legacy},
	retention::RetentionRecord,
	runlog::{
		CapabilityRefusal, Confinement, CriterionRecord, EvidenceRef, PhaseSettle, RunHalt, RunLog,
		RunRecord, RunStart, SettleStatus,
	},
};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::{
	AdwHost, Error, Failpoint, Failpoints, PhaseResult, PhaseSpec, Recovery, RunExit, RunStatus,
	WorkflowDefinition, definition,
	key_provider::{KeyProvider, KeyProviderKind},
	legacy, resume_with, run_with,
	texts::{EvidenceConfig, FreshGate, system_clock},
};

const FEEDBACK: &str = "JUDGE-WROTE the token sk-very-secret is in the claim";
const CRITERION: &str = "JUDGE-ID";
const REFERENCE: &str = "JUDGE-REFERENCE";
const OUTPUT: &str = "PROGRAM-PRINTED password=1";
const FAILURE: &str = "BACKEND-SAID something";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

struct Keys;

impl KeyProvider for Keys {
	fn kind(&self) -> KeyProviderKind {
		KeyProviderKind::Headless
	}

	fn active_key(&self) -> Result<EncryptionKey, KeyError> {
		Ok(EncryptionKey::new(KeyId::new("key"), [7; 32]))
	}

	fn key(&self, _id: &KeyId) -> Result<EncryptionKey, KeyError> {
		self.active_key()
	}
}

/// A host that answers from a script and remembers what it was asked.
struct Host {
	root:        PathBuf,
	config:      EvidenceConfig,
	script:      Mutex<VecDeque<Result<PhaseResult, io::Error>>>,
	confinement: Mutex<VecDeque<Confinement>>,
	corrections: Mutex<Vec<Option<String>>>,
	gates:       Mutex<Vec<Vec<String>>>,
	can_verify:  bool,
	/// The clock jumps to this value while a phase works.
	jump:        Option<(Arc<AtomicU64>, u64)>,
}

impl AdwHost for Host {
	type Error = io::Error;

	fn project_root(&self) -> &Path {
		&self.root
	}

	fn posture(&self) -> Result<Posture, io::Error> {
		Ok(Posture {
			write:    WriteScope::ReadOnly,
			network:  NetworkScope::Disabled,
			approval: ApprovalScope::AlwaysAsk,
		})
	}

	fn evidence(&self) -> EvidenceConfig {
		self.config.clone()
	}

	fn confinement<'a>(
		&'a self,
		_phase: &'a Phase,
		_spec: &'a PhaseSpec,
	) -> impl Future<Output = Result<Confinement, io::Error>> + Send + 'a {
		let next = self.confinement.lock().pop_front();
		std::future::ready(Ok(next.unwrap_or(Confinement::OmpConfined)))
	}

	async fn unconfined_programs(&self, _phase: &Phase) -> Result<Vec<Str>, io::Error> {
		Ok(vec![Str::new_static("MCP server helper")])
	}

	fn run_gates_again(&self, gates: Vec<FreshGate>) -> bool {
		self.gates.lock().push(
			gates
				.iter()
				.map(|gate| gate.phase.name.as_str().to_owned())
				.collect(),
		);
		self.can_verify || gates.is_empty()
	}

	async fn dispatch(
		&self,
		_phase: &Phase,
		_spec: &PhaseSpec,
		_attempt: u32,
		correction: Option<&Str>,
		_inputs: &[SelectedInput],
		_cancel: &CancellationToken,
	) -> Result<PhaseResult, io::Error> {
		self
			.corrections
			.lock()
			.push(correction.map(|text| text.to_string()));
		if let Some((clock, to)) = &self.jump {
			clock.store(*to, Ordering::SeqCst);
			tokio::time::sleep(Duration::from_secs(1200)).await;
		}
		self.script.lock().pop_front().expect("a scripted result")
	}
}

fn accepted() -> PhaseResult {
	PhaseResult {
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
	}
}

fn criteria() -> Vec<CriterionRecord> {
	// Two ids that the phase does not declare are two texts at two places.
	(0..2)
		.map(|number| CriterionRecord {
			id:       Str::from(format!("{CRITERION}-{number}")),
			met:      number == 0,
			evidence: vec![EvidenceRef {
				reference: Str::from(format!("{REFERENCE}-{number}")),
				resolved:  false,
				digest:    None,
			}],
		})
		.collect()
}

fn rejected() -> PhaseResult {
	PhaseResult {
		accepted: false,
		feedback: Str::new_static(FEEDBACK),
		verdict: Some(Str::new_static("reject")),
		criteria: Some(criteria()),
		confidence: Some(800),
		..accepted()
	}
}

fn refused() -> PhaseResult {
	PhaseResult {
		accepted: false,
		feedback: Str::new_static(OUTPUT),
		refusal: Some(CapabilityRefusal {
			capability:  Str::new_static("network"),
			target:      Some(Str::new_static("example.org:443")),
			enforced_by: Str::new_static("sandbox"),
			key:         None,
		}),
		..accepted()
	}
}

struct World {
	dir:        tempfile::TempDir,
	definition: WorkflowDefinition,
	run:        Ulid,
	clock:      Arc<AtomicU64>,
}

impl World {
	fn new(phases: &str) -> Self {
		let dir = tempfile::tempdir().expect("project");
		let workflows = dir.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&workflows).expect("workflow directory");
		fs::write(workflows.join("ship.toml"), phases).expect("workflow file");
		fs::create_dir(dir.path().join("runs")).expect("runs");
		let definition = definition::load(dir.path(), "ship").expect("definition");
		let clock = Arc::new(AtomicU64::new(system_clock().expect("clock")));
		Self { dir, definition, run: Ulid::generate(), clock }
	}

	fn one_phase() -> Self {
		Self::new("[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \"b\"\n")
	}

	fn runs(&self) -> PathBuf {
		self.dir.path().join("runs")
	}

	fn journal(&self) -> PathBuf {
		self.runs().join(format!("{}.oms", self.run))
	}

	fn config(&self) -> EvidenceConfig {
		let clock = Arc::clone(&self.clock);
		EvidenceConfig {
			keys:    Some(Arc::new(Keys)),
			period:  Some(Duration::from_hours(24 * 30)),
			clock:   Arc::new(move || Some(clock.load(Ordering::SeqCst))),
			judged:  None,
			exposed: false,
		}
	}

	fn pass(&self, days: u64) {
		self.clock.fetch_add(days * DAY_MS, Ordering::SeqCst);
	}

	fn host(&self, script: impl IntoIterator<Item = PhaseResult>) -> Host {
		Host {
			root:        self.dir.path().to_path_buf(),
			config:      self.config(),
			script:      Mutex::new(script.into_iter().map(Ok).collect()),
			confinement: Mutex::default(),
			corrections: Mutex::default(),
			gates:       Mutex::default(),
			can_verify:  true,
			jump:        None,
		}
	}

	fn create(&self) -> RunLog {
		RunLog::create(self.journal(), RunStart {
			run:                 Str::from(self.run.to_string()),
			workflow:            Str::new_static("ship"),
			workflow_digest:     Str::from(self.definition.digest()),
			input_digest:        Str::default(),
			max_attempts:        3,
			model:               Str::new_static("default"),
			model_explicit:      false,
			exec_policy:         Str::new_static("local-only"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new_static("/project"),
			workspace_head:      None,
			created:             Str::new_static("2026-12-29T00:00:00Z"),
			capabilities:        Vec::new(),
		})
		.expect("create")
	}

	async fn start(&self, host: &Host, stop: Option<Failpoint>) -> Option<RunExit<io::Error>> {
		let mut log = self.create();
		let stop = stop.map(|point| Stop { point, before: 0.into() });
		let stop = stop.as_ref().map(|stop| stop as &dyn Failpoints);
		let cancel = CancellationToken::new();
		match run_with(&self.definition, 3, host, &cancel, Some(&mut log), stop).await {
			Ok(exit) => Some(exit),
			Err(Error::Crashed(_)) => None,
			Err(error) => panic!("the run fails: {error:?}"),
		}
	}

	async fn resume(&self, host: &Host) -> RunExit<io::Error> {
		let (log, records) = RunLog::open(self.journal(), self.definition.digest()).expect("open");
		let cancel = CancellationToken::new();
		resume_with(&self.definition, 3, host, &cancel, log, &records, Recovery::default())
			.await
			.expect("resume")
	}

	/// Stops the process before the dispatch that follows the first rejection.
	async fn rejected_once(&self, host: &Host) {
		let mut log = self.create();
		let stop = Stop { point: Failpoint::BeforeDispatchAppend, before: 1.into() };
		let cancel = CancellationToken::new();
		let run = run_with(&self.definition, 3, host, &cancel, Some(&mut log), Some(&stop)).await;
		assert!(matches!(run, Err(Error::Crashed(_))), "{run:?}");
	}

	fn records(&self) -> Vec<RunRecord> {
		RunLog::read(self.journal()).expect("read")
	}

	fn settles(&self) -> Vec<PhaseSettle> {
		self
			.records()
			.into_iter()
			.filter_map(|record| match record {
				RunRecord::Settle(settle) => Some(settle),
				_ => None,
			})
			.collect()
	}

	/// The files under the runs directory that hold one of the texts.
	fn leaks(&self) -> Vec<PathBuf> {
		files(&self.runs())
			.into_iter()
			.filter(|path| {
				let bytes = fs::read(path).expect("bytes");
				[FEEDBACK, CRITERION, REFERENCE, OUTPUT, FAILURE]
					.iter()
					.any(|text| {
						bytes
							.windows(text.len())
							.any(|part| part == text.as_bytes())
					})
			})
			.collect()
	}

	fn sealed(&self) -> usize {
		let store = self.runs().join(format!("{}.blobs/blobs", self.run));
		if store.exists() {
			files(&store).len()
		} else {
			0
		}
	}

	fn diagnostic(&self) -> String {
		let view = EvidenceView { run: Str::from(self.run.to_string()), ..EvidenceView::default() };
		diagnostic::failures(&self.records(), &view).join("\n")
	}
}

struct Stop {
	point:  Failpoint,
	/// How often the process passes the point before.
	before: AtomicU64,
}

impl Failpoints for Stop {
	fn crash_at(&self, point: Failpoint) -> bool {
		point == self.point
			&& self
				.before
				.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
				.is_err()
	}
}

fn files(directory: &Path) -> Vec<PathBuf> {
	let mut found = Vec::new();
	for entry in fs::read_dir(directory).expect("list") {
		let path = entry.expect("entry").path();
		if path.is_dir() {
			found.extend(files(&path));
		} else {
			found.push(path);
		}
	}
	found
}

/// What the fields of the run journal and every other file of the run hold
/// after a rejection, a refused command and a failed host.
#[tokio::test]
async fn run_journal_holds_no_unrestricted_text() {
	let world = World::one_phase();
	let host = world.host([rejected(), refused()]);
	let exit = world.start(&host, None).await.expect("an end");
	assert!(matches!(exit.status, RunStatus::Blocked), "{:?}", exit.status);
	assert_eq!(world.leaks(), Vec::<PathBuf>::new());
	assert!(!world.records().iter().any(is_legacy));

	let settle = &world.settles()[0];
	assert_eq!(settle.feedback, FEEDBACK_STORED);
	// The metadata stays.
	assert_eq!((settle.verdict.as_deref(), settle.confidence), (Some("reject"), Some(800)));
	let criteria = settle.criteria.as_ref().expect("criteria");
	assert_eq!(criteria.iter().map(|entry| entry.met).collect::<Vec<_>>(), [true, false]);
	let mut places: Vec<_> = settle
		.texts
		.iter()
		.map(|text| (<&str>::from(text.kind), text.criterion, text.index))
		.collect();
	assert_eq!(places.len(), 5, "{places:?}");
	places.dedup();
	assert_eq!(places.len(), 5, "no two texts share a place");
	let records = world.records();
	let Some(RunRecord::Halt(halt)) = records.last() else {
		panic!("no halt: {records:?}");
	};
	assert_eq!(halt.reason, StopCause::CommandRefused.sentence());
	assert_eq!((halt.phase.as_deref(), halt.attempt), (Some("build"), Some(2)));
	assert!(matches!(halt.texts[0].state, TextState::Stored { .. }));
	assert_eq!(world.sealed(), 6);

	// Control: the next attempt and the operator of this process got the texts.
	assert_eq!(*host.corrections.lock(), [None, Some(FEEDBACK.to_owned())]);
	assert!(exit.reason.expect("a reason").contains(OUTPUT));
}

#[tokio::test]
async fn the_error_of_a_host_goes_into_the_store() {
	let world = World::one_phase();
	let host = world.host([]);
	host.script.lock().push_back(Err(io::Error::other(FAILURE)));
	let exit = world.start(&host, None).await.expect("an end");
	assert!(matches!(exit.status, RunStatus::Failed(_)));
	assert_eq!(world.leaks(), Vec::<PathBuf>::new());
	let found =
		legacy::attempt_texts(&world.runs(), world.run, "build", 1, &world.config()).expect("texts");
	assert_eq!(found.len(), 1);
	assert_eq!(found[0].text.as_deref(), Ok(FAILURE));
}

#[tokio::test]
async fn text_is_stored_before_the_record_that_names_it() {
	let world = World::one_phase();
	let crashed = world.host([rejected()]);
	assert!(
		world
			.start(&crashed, Some(Failpoint::BeforeSettleAppend))
			.await
			.is_none()
	);
	assert_eq!(world.sealed(), 5, "the texts are on the disk");
	assert!(world.settles().is_empty(), "and no record names them yet");

	let named = World::one_phase();
	let host = named.host([rejected()]);
	assert!(
		named
			.start(&host, Some(Failpoint::AfterSettleAppend))
			.await
			.is_none()
	);
	assert_eq!(named.settles()[0].texts.len(), 5, "control: the record names what is there");
}

/// Each protection on its own. The run goes on with the text in memory.
#[tokio::test]
async fn missing_protection_stores_no_text() {
	for (cause, states) in [
		(Some(NotStored::NoKey), vec![]),
		(Some(NotStored::NoRetentionRecord), vec![]),
		(Some(NotStored::NotConfined), vec![Confinement::PartlyConfined]),
		(Some(NotStored::NotConfined), vec![Confinement::UnverifiedExternal]),
		(Some(NotStored::NotConfined), vec![Confinement::Unconfined]),
		(None, vec![]),
	] {
		let world = World::one_phase();
		let mut host = world.host([rejected(), accepted()]);
		host.confinement.lock().extend(states);
		match cause {
			Some(NotStored::NoKey) => host.config.keys = None,
			Some(NotStored::NoRetentionRecord) => host.config.period = None,
			_ => {},
		}
		let exit = world.start(&host, None).await.expect("an end");
		assert_eq!(exit.code, 0, "{cause:?}");
		assert_eq!(*host.corrections.lock(), [None, Some(FEEDBACK.to_owned())], "{cause:?}");
		assert_eq!(world.leaks(), Vec::<PathBuf>::new(), "{cause:?}");
		let settle = &world.settles()[0];
		let Some(cause) = cause else {
			assert_eq!(settle.feedback, FEEDBACK_STORED, "control");
			assert_eq!(world.sealed(), 5, "control");
			continue;
		};
		assert_eq!(world.sealed(), 0, "{cause:?}");
		assert_eq!(settle.feedback, FEEDBACK_NOT_KEPT);
		for text in &settle.texts {
			assert_eq!(text.state, TextState::NotStored { cause });
		}
		assert!(world.diagnostic().contains(diagnostic::not_stored(cause)), "{cause:?}");
	}
}

/// The diagnostic names the phase that was not confined, what ran beside it and
/// what the workflow file can declare today. A run that kept its feedback says
/// nothing of the kind.
#[tokio::test]
async fn a_partly_confined_phase_is_told_how_to_keep_its_feedback() {
	for (state, told) in [(Confinement::PartlyConfined, true), (Confinement::OmpConfined, false)] {
		let world = World::one_phase();
		let host = world.host([rejected(), accepted()]);
		host.confinement.lock().push_back(state);
		world.start(&host, None).await;
		let shown = world.diagnostic();
		for part in [
			"phase `build`, attempt 1, was partly-confined",
			"MCP server helper",
			"Declare `requires.network`",
			"`requires.write` alone does not suffice",
		] {
			assert_eq!(shown.contains(part), told, "{part:?} in\n{shown}");
		}
		assert!(!shown.contains("JUDGE"), "{shown}");
	}
}

/// A program outside the sandbox could read the store and ask for the key. The
/// host is asked before each attempt and again after it.
#[tokio::test]
async fn confinement_is_derived_again_when_capabilities_change() {
	use Confinement::{OmpConfined, PartlyConfined};
	for (states, left, stored) in [
		// Before and after the first attempt, then before and after the second.
		([OmpConfined, OmpConfined, OmpConfined, OmpConfined], 5, true),
		([OmpConfined, OmpConfined, PartlyConfined, OmpConfined], 0, true),
		([OmpConfined, PartlyConfined, OmpConfined, OmpConfined], 0, false),
	] {
		let world = World::one_phase();
		let host = world.host([rejected(), accepted()]);
		host.confinement.lock().extend(states);
		world.start(&host, None).await.expect("an end");
		assert_eq!(world.sealed(), left, "{states:?}");
		assert_eq!(world.leaks(), Vec::<PathBuf>::new(), "{states:?}");
		let records = world.records();
		let first = records
			.iter()
			.find_map(|record| match record {
				RunRecord::Dispatch(dispatch) => Some(dispatch),
				_ => None,
			})
			.expect("a dispatch");
		assert!(first.isolated(), "{states:?}: the record of the dispatch stays");
		let settle = &world.settles()[0];
		assert_eq!(settle.feedback == FEEDBACK_STORED, stored, "{states:?}");
		let shown = world.diagnostic();
		assert_eq!(shown.contains("while the attempt ran"), !stored, "{shown}");
	}
}

/// A resume gives no run the right to keep feedback that its record does not
/// give, also when the resumed phases themselves are confined.
#[tokio::test]
async fn a_resume_makes_no_run_eligible_for_retention() {
	for (state, kept) in [(Confinement::PartlyConfined, false), (Confinement::OmpConfined, true)] {
		let world = World::one_phase();
		let first = world.host([rejected()]);
		first.confinement.lock().push_back(state);
		world.rejected_once(&first).await;
		let host = world.host([rejected(), accepted()]);
		assert_eq!(world.resume(&host).await.code, 0, "{state}: it resumes");
		assert_eq!(world.sealed() != 0, kept, "{state}");
		let record = RetentionRecord::read(&world.runs(), world.run);
		assert_eq!(record.is_ok(), kept, "{state}: and starts no period");
	}
}

/// An attempt that starts before the limit and ends after it goes the way it
/// would without a limit, and leaves nothing behind.
#[tokio::test(start_paused = true)]
async fn attempt_that_spans_the_limit_settles_as_without_it() {
	for script in [vec![accepted()], vec![rejected(), accepted()], vec![rejected(), rejected()]] {
		let mut ends = Vec::new();
		for days in [1, 31] {
			let world = World::one_phase();
			world.rejected_once(&world.host([rejected()])).await;
			let mut host = world.host(script.clone());
			let to = world.clock.load(Ordering::SeqCst) + days * DAY_MS;
			host.jump = Some((Arc::clone(&world.clock), to));
			let exit = world.resume(&host).await;
			let settled: Vec<_> = world
				.settles()
				.into_iter()
				.map(|settle| (settle.attempt, settle.status, settle.verdict, settle.confidence))
				.collect();
			ends.push((exit.code, settled, host.corrections.lock().clone()));
			assert_eq!(world.sealed() == 0, days == 31, "after {days} days");
		}
		assert_eq!(ends[0], ends[1]);
	}
}

#[tokio::test(start_paused = true)]
async fn running_host_releases_the_contents_at_the_limit() {
	for (days, left) in [(31, 0), (1, 5)] {
		let world = World::one_phase();
		world.rejected_once(&world.host([rejected()])).await;
		assert_eq!(world.sealed(), 5);
		let mut host = world.host([accepted()]);
		let to = world.clock.load(Ordering::SeqCst) + days * DAY_MS;
		host.jump = Some((Arc::clone(&world.clock), to));
		let exit = world.resume(&host).await;
		assert_eq!(exit.code, 0, "the attempt settles as without a limit");
		assert_eq!(world.sealed(), left, "after {days} days");
		assert_eq!(host.corrections.lock()[0].as_deref(), Some(FEEDBACK));
	}
}

/// A resume reads the feedback back. When it cannot, the attempt is a fresh one
/// with a notice, and every mandatory gate runs again after its work.
#[tokio::test]
async fn resume_without_feedback_gives_a_notice_and_runs_every_gate_again() {
	let workflow = "[[phase]]\nname = \"check\"\nkind = \"code\"\nverification = \
	                VERIFICATION\n\n[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \
	                \"b\"\ndepends_on = [\"check\"]\n"
		.replace("VERIFICATION", "{ packages = [\"omp-core\"] }");
	for (case, cause) in [
		("readable", None),
		("after the limit", Some("expired")),
		("no key", Some("locked")),
		("no file", Some("missing")),
		("gate cannot run", Some("missing")),
	] {
		let world = World::new(&workflow);
		let mut log = world.create();
		let first = world.host([accepted(), rejected()]);
		let stop = Stop { point: Failpoint::BeforeDispatchAppend, before: 2.into() };
		let cancel = CancellationToken::new();
		let run = run_with(&world.definition, 3, &first, &cancel, Some(&mut log), Some(&stop)).await;
		assert!(matches!(run, Err(Error::Crashed(_))), "{case}: {run:?}");
		drop(log);
		let record = RetentionRecord::read(&world.runs(), world.run).expect("record");

		let mut host = world.host([accepted()]);
		match case {
			"after the limit" => world.pass(31),
			"no key" => host.config.keys = None,
			"no file" | "gate cannot run" => {
				fs::remove_dir_all(world.runs().join(format!("{}.blobs", world.run))).expect("store");
			},
			_ => {},
		}
		if case == "gate cannot run" {
			host.can_verify = false;
			host.script.lock().extend([Ok(accepted()), Ok(accepted())]);
		}
		let exit = world.resume(&host).await;
		let correction = host.corrections.lock()[0].clone().expect("a correction");
		assert_eq!(
			RetentionRecord::read(&world.runs(), world.run).expect("record"),
			record,
			"{case}: no new period"
		);
		let Some(cause) = cause else {
			assert_eq!(correction, FEEDBACK, "control");
			assert_eq!(*host.gates.lock(), [Vec::<String>::new()], "control");
			assert!(exit.notices.is_empty(), "control");
			continue;
		};
		for part in [
			"phase: `build`",
			"rejected attempt: 1",
			"previous feedback: unavailable",
			&format!("cause: {cause}"),
		] {
			assert!(correction.contains(part), "{case}: no {part:?} in {correction}");
		}
		assert!(!correction.contains("JUDGE"), "{case}");
		assert!(exit.notices[0].contains(cause), "{case}: {:?}", exit.notices);
		assert_eq!(host.gates.lock()[0], ["check"], "{case}");
		if case == "gate cannot run" {
			assert_ne!(exit.code, 0, "{case}: an attempt without its gates is not accepted");
			let settles = world.settles();
			let facts = settles[2].facts.as_ref().expect("facts");
			assert_eq!(facts.gates[0].id, "check");
		} else {
			assert_eq!(exit.code, 0, "{case}");
		}
	}
}

/// Writes a journal as an older omp did, with the texts in its fields.
fn legacy_world(confinement: Confinement) -> World {
	legacy_in(World::one_phase(), confinement)
}

fn legacy_in(world: World, confinement: Confinement) -> World {
	let mut log = world.create();
	log.append(&RunRecord::Dispatch(omp_journal::runlog::PhaseDispatch {
		phase:               Str::new_static("build"),
		attempt:             1,
		inputs:              Vec::new(),
		executor:            Str::new_static("native"),
		posture:             Str::new_static("read-only/disabled/always-ask"),
		effects:             Vec::new(),
		confinement:         Some(confinement),
		unconfined_programs: Vec::new(),
		confinement_basis:   Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
	}))
	.expect("dispatch");
	log.append(&RunRecord::Settle(PhaseSettle {
		phase:        Str::new_static("build"),
		attempt:      1,
		status:       SettleStatus::Rejected,
		feedback:     Str::new_static(FEEDBACK),
		verdict:      Some(Str::new_static("reject")),
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     Some(criteria()),
		confidence:   Some(800),
		probability:  None,
		texts:        Vec::new(),
		facts:        None,
	}))
	.expect("settle");
	log.append(&RunRecord::Halt(RunHalt {
		reason: Str::new_static(OUTPUT),
		cause: None,
		..RunHalt::new(StopCause::Cancelled)
	}))
	.expect("halt");
	world
}

#[tokio::test]
async fn legacy_journal_is_read_and_never_overridden() {
	let world = legacy_world(Confinement::OmpConfined);
	assert!(world.records().iter().any(is_legacy));
	let before = fs::read(world.journal()).expect("journal");
	let shown = world.diagnostic();
	assert!(shown.contains("text of an older omp"), "{shown}");
	assert!(!shown.contains("JUDGE") && !shown.contains(OUTPUT), "{shown}");

	world.pass(3);
	let host = world.host([rejected(), accepted()]);
	assert_eq!(world.resume(&host).await.code, 0);
	assert_eq!(host.corrections.lock()[0].as_deref(), Some(FEEDBACK), "used as before");
	let after = fs::read(world.journal()).expect("journal");
	assert!(after.starts_with(&before), "a resume rewrites nothing");
	let appended = String::from_utf8_lossy(&after[before.len()..]).into_owned();
	assert!(!appended.contains("JUDGE"), "no new text goes into it: {appended}");
	let record = RetentionRecord::read(&world.runs(), world.run).expect("record");
	assert!(record.start_ms() < world.clock.load(Ordering::SeqCst) - 2 * DAY_MS);
}

#[test]
fn rewrite_moves_or_drops_the_text_and_keeps_every_other_value() {
	for (days, moved) in [(1, true), (31, false)] {
		let world = legacy_world(Confinement::OmpConfined);
		let (before, old) = (world.records(), world.settles()[0].clone());
		assert!(!world.leaks().is_empty());
		world.pass(days);
		let plan = legacy::plan(&world.runs(), world.run, &world.config()).expect("plan");
		assert_eq!(world.records(), before, "a plan changes nothing");
		let counts = plan.apply().expect("rewrite");
		let expected = if moved { (6, 0) } else { (0, 6) };
		assert_eq!((counts.moved, counts.dropped), expected);
		assert_eq!(world.leaks(), Vec::<PathBuf>::new(), "after {days} days");
		assert_eq!(world.sealed(), counts.moved);
		assert!(!world.records().iter().any(is_legacy));
		assert_eq!(world.records().len(), before.len());

		let new = world.settles()[0].clone();
		assert_eq!(
			(new.status, &new.verdict, new.confidence, new.attempt),
			(old.status, &old.verdict, old.confidence, old.attempt)
		);
		let met = |settle: &PhaseSettle| {
			let criteria = settle.criteria.as_ref().expect("criteria");
			criteria.iter().map(|entry| entry.met).collect::<Vec<_>>()
		};
		assert_eq!(met(&new), met(&old));
		let found = legacy::attempt_texts(&world.runs(), world.run, "build", 1, &world.config())
			.expect("texts");
		assert_eq!(found.len(), 6);
		let feedback = found
			.iter()
			.find(|text| text.kind == TextKind::Feedback)
			.expect("feedback");
		assert_eq!(feedback.text.as_deref().ok(), moved.then_some(FEEDBACK));
		let retention = world.runs().join(format!("{}.retention", world.run));
		let lines = fs::read_to_string(retention).expect("retention");
		assert!(lines.contains("\"rewritten\""), "{lines}");
		// A second rewrite finds nothing.
		let again = legacy::plan(&world.runs(), world.run, &world.config()).expect("plan");
		assert_eq!(again.counts(), legacy::Counts { moved: 0, dropped: 0 });
	}
}

#[test]
fn rewrite_that_cannot_store_changes_nothing() {
	for (confinement, keys, cause) in [
		(Confinement::OmpConfined, false, NotStored::NoKey),
		(Confinement::PartlyConfined, true, NotStored::NotConfined),
	] {
		let world = legacy_world(confinement);
		let before = fs::read(world.journal()).expect("journal");
		let mut config = world.config();
		if !keys {
			config.keys = None;
		}
		let plan = legacy::plan(&world.runs(), world.run, &config).expect("plan");
		let refused = plan
			.apply()
			.expect_err("a text within the limit is not dropped");
		assert!(
			matches!(refused, legacy::LegacyError::NotStored { cause: found } if found == cause),
			"{refused:?}"
		);
		assert_eq!(fs::read(world.journal()).expect("journal"), before);

		// Control: after the limit nothing has to be stored, so it goes through.
		world.pass(31);
		let plan = legacy::plan(&world.runs(), world.run, &config).expect("plan");
		assert_eq!(plan.apply().expect("rewrite").dropped, 6);
	}
}

/// The journal of a real older omp says nothing that shows how a phase was
/// confined, so its text never enters the store: the rewrite waits for the
/// limit and then drops it.
#[test]
fn rewrite_of_an_unverified_run_stores_nothing_and_drops_after_the_limit() {
	let world = World::one_phase();
	let source = legacy_world(Confinement::OmpConfined);
	let mut log = world.create();
	for record in source.records().into_iter().skip(1) {
		let record = match record {
			RunRecord::Dispatch(dispatch) => RunRecord::Dispatch(omp_journal::runlog::PhaseDispatch {
				confinement_basis: None,
				..dispatch
			}),
			other => other,
		};
		log.append(&record).expect("record");
	}
	drop(log);
	let before = fs::read(world.journal()).expect("journal");
	let refused = legacy::plan(&world.runs(), world.run, &world.config())
		.expect("plan")
		.apply();
	assert!(
		matches!(refused, Err(legacy::LegacyError::NotStored { cause: NotStored::NotConfined })),
		"{refused:?}"
	);
	assert_eq!(fs::read(world.journal()).expect("journal"), before);
	assert_eq!(world.sealed(), 0);

	world.pass(31);
	let done = legacy::plan(&world.runs(), world.run, &world.config())
		.expect("plan")
		.apply()
		.expect("after the limit no key and no confinement is needed");
	assert_eq!(done.moved, 0);
	assert!(done.dropped > 0);
	assert_eq!(world.leaks(), Vec::<PathBuf>::new());
}

/// A phase that omp does not confine could read the stored texts, so it does
/// not start while they cannot be deleted.
#[tokio::test]
async fn an_unconfined_phase_waits_until_the_stored_texts_are_gone() {
	for damaged in [true, false] {
		let world = World::one_phase();
		world.rejected_once(&world.host([rejected()])).await;
		let stored = world.sealed();
		assert_ne!(stored, 0);
		if damaged {
			let quarantine = world.runs().join(format!("{}.quarantine", world.run));
			fs::write(quarantine, "damaged\n").expect("damage");
		}
		let host = world.host([accepted()]);
		host
			.confinement
			.lock()
			.extend([Confinement::PartlyConfined; 2]);
		let exit = world.resume(&host).await;
		let started = host.corrections.lock().len();
		if damaged {
			assert!(matches!(exit.status, RunStatus::Blocked) && started == 0, "{exit:?}");
			assert_eq!(world.sealed(), stored);
			let shown = world.diagnostic();
			assert!(shown.contains("omp adw evidence repair"), "{shown}");
		} else {
			assert_eq!((exit.code, started), (0, 1), "control: {exit:?}");
			assert_eq!(world.sealed(), 0);
		}
	}
}

/// The person who has a stored text also learns what does not protect it.
#[tokio::test]
async fn a_stored_text_comes_with_the_limit_of_its_protection() {
	for (state, stored) in [(Confinement::OmpConfined, true), (Confinement::PartlyConfined, false)] {
		let world = World::one_phase();
		let host = world.host([rejected()]);
		host.confinement.lock().extend([state; 2]);
		world.rejected_once(&host).await;
		let shown = world.diagnostic();
		assert_eq!(shown.contains("also in another run"), stored, "{shown}");
	}
}

/// The pass of an omp that starts elsewhere holds the lock for a moment only.
#[tokio::test]
async fn a_resume_waits_briefly_for_a_held_lock() {
	let world = World::one_phase();
	let held = world.create();
	let release = tokio::spawn(async move {
		tokio::time::sleep(Duration::from_millis(200)).await;
		drop(held);
	});
	let digest = world.definition.digest();
	let held = super::resume::open_log(&world.journal(), digest)
		.await
		.expect("the lock came free");
	release.await.expect("release");
	let refused = super::resume::open_log(&world.journal(), digest).await;
	assert!(refused.is_err_and(|error| error.is_locked()), "control: a run in flight stays locked");
	drop(held);
}

/// The last entry of the journal is later than the limit, whatever the clock
/// says now.
#[test]
fn a_clock_set_back_opens_no_expired_text() {
	for (age, open) in [(31, false), (1, true)] {
		let mut world = World::one_phase();
		let began = system_clock().expect("clock") - age * DAY_MS;
		let mut id = [7; 16];
		id[..6].copy_from_slice(&began.to_be_bytes()[2..]);
		world.run = Ulid::from_bytes(id);
		let world = legacy_in(world, Confinement::OmpConfined);
		world.clock.store(began + DAY_MS / 2, Ordering::SeqCst);
		let found = legacy::attempt_texts(&world.runs(), world.run, "build", 1, &world.config())
			.expect("texts");
		assert!(!found.is_empty());
		for text in found {
			assert_eq!(text.text.is_ok(), open, "{age} days: {:?}", text.text);
		}
	}
}
