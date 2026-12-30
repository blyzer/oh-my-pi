//! The run journal chains its records, resumes only the same definition, and
//! stops at a terminal record.

use omp_core::Str;
use omp_journal::{
	Journal, JournalError,
	idempotency::IdempotencyKey,
	runlog::{
		Confinement, ConfinementBasis, CriterionRecord, EffectKey, EvidenceRef, INDEPENDENCE_RULE,
		IndependenceCause, IndependenceReason, IndependenceRecord, IndependenceValue, InputVersion,
		PHASE_SETTLE, PhaseDispatch, PhaseSettle, RunDone, RunHalt, RunLog, RunLogError, RunRecord,
		RunStart, SettleReason, SettleStatus, vocabulary,
	},
};
use omp_review::{
	DispositionDecided, ReviewBinding, ReviewDecision, ReviewEvent, ReviewSessionId, ReviewSource,
	ReviewTarget, Revision, SessionClosed, SessionOpened, SessionOutcome,
};
use tempfile::tempdir;

fn review_session() -> ReviewSessionId {
	ReviewSessionId::from("S-1")
}

fn review_binding() -> ReviewBinding {
	ReviewBinding {
		baseline:  Revision::parse(&"a".repeat(40)).expect("revision"),
		candidate: Revision::parse(&"b".repeat(40)).expect("revision"),
	}
}

fn review_opened() -> RunRecord {
	let binding = review_binding();
	RunRecord::Review(ReviewEvent::SessionOpened(SessionOpened {
		session:   review_session(),
		run:       Str::new_static("01RUN"),
		phase:     Str::new_static("build"),
		attempt:   1,
		target:    ReviewTarget::RefRange { base: binding.baseline, head: binding.candidate },
		reviewers: vec![ReviewSource::Human { handle: Str::new_static("alice") }],
	}))
}

fn review_decided() -> RunRecord {
	RunRecord::Review(ReviewEvent::DispositionDecided(DispositionDecided {
		session:  review_session(),
		binding:  review_binding(),
		decision: ReviewDecision::Accept,
	}))
}

fn review_closed() -> RunRecord {
	RunRecord::Review(ReviewEvent::SessionClosed(SessionClosed {
		session: review_session(),
		binding: review_binding(),
		outcome: SessionOutcome::Completed,
	}))
}

#[cfg(unix)]
#[test]
fn private_run_log_has_owner_only_mode() {
	use std::os::unix::fs::PermissionsExt as _;
	let dir = tempfile::tempdir().expect("directory");
	let path = dir.path().join("run.oms");
	let _log = RunLog::create_private(&path, start("digest")).expect("run log");
	assert_eq!(
		std::fs::metadata(path)
			.expect("journal")
			.permissions()
			.mode()
			& 0o777,
		0o600
	);
}

fn start(digest: &str) -> RunStart {
	RunStart {
		run:                 Str::new_static("01RUN"),
		workflow:            Str::new_static("ship"),
		workflow_digest:     Str::new(digest),
		input_digest:        Str::new_static("empty"),
		max_attempts:        3,
		model:               Str::new_static("default"),
		model_explicit:      false,
		exec_policy:         Str::new_static("local-only"),
		exec_fallback_local: false,
		workspace_trusted:   true,
		workspace_root:      Str::new_static("/work/app"),
		workspace_head:      Some(Str::new_static("abc123")),
		created:             Str::new_static("2026-11-12T00:00:00Z"),
		capabilities:        Vec::new(),
	}
}

fn dispatch(attempt: u32) -> RunRecord {
	RunRecord::Dispatch(PhaseDispatch {
		phase: Str::new_static("build"),
		attempt,
		inputs: vec![InputVersion { phase: Str::new_static("plan"), version: 1 }],
		executor: Str::new_static("native"),
		posture: Str::new_static("write=workspace-write network=disabled approval=never"),
		effects: vec![EffectKey {
			effect: Str::new_static("pr.create"),
			key:    IdempotencyKey::parse(&"a".repeat(64)).expect("key"),
		}],
		confinement: Some(Confinement::OmpConfined),
		unconfined_programs: vec![Str::new_static("direnv")],
		confinement_basis: Some(ConfinementBasis::EffectiveCapabilities),
	})
}

/// A journal from before the state existed, and one from a later omp with a
/// state this one does not know, never read as confined.
#[test]
fn only_a_recorded_omp_confinement_counts_as_isolated() {
	let RunRecord::Dispatch(confined) = dispatch(1) else {
		panic!("a dispatch");
	};
	assert!(confined.isolated());
	// An older omp wrote no basis, and a newer one can write another.
	for basis in [None, Some(ConfinementBasis::Unknown)] {
		let unverified = PhaseDispatch { confinement_basis: basis, ..confined.clone() };
		assert!(!unverified.isolated() && !unverified.isolated_in(true), "{basis:?}");
		assert!(unverified.isolated_in(false), "control: a command was verified");
	}
	let mut json = serde_json::to_value(&confined).expect("encode");
	for (state, read) in [
		(Some("omp-confined"), Some(Confinement::OmpConfined)),
		(Some("independently-confined"), Some(Confinement::IndependentlyConfined)),
		(Some("unconfined"), Some(Confinement::Unconfined)),
		(Some("unverified-external"), Some(Confinement::UnverifiedExternal)),
		(Some("certified-by-the-agent"), Some(Confinement::UnverifiedExternal)),
		(None, None),
	] {
		let fields = json.as_object_mut().expect("an object");
		match state {
			Some(state) => fields.insert("confinement".to_owned(), state.into()),
			None => fields.remove("confinement"),
		};
		let old: PhaseDispatch = serde_json::from_value(json.clone()).expect("decode");
		assert_eq!(old.confinement, read);
		assert_eq!(old.isolated(), state == Some("omp-confined"), "{state:?}");
	}
}

const fn settle(attempt: u32, status: SettleStatus) -> RunRecord {
	RunRecord::Settle(PhaseSettle {
		phase: Str::new_static("build"),
		attempt,
		status,
		feedback: Str::empty(),
		verdict: None,
		independent: None,
		independence: None,
		reason: None,
		criteria: None,
		confidence: None,
		probability: None,
		texts: Vec::new(),
		facts: None,
	})
}

/// Golden vector (ADR 0051 D5, R1): the full SHA-256 of the length-prefixed
/// encoding of (run, phase, attempt, effect). Changing it changes every
/// idempotency key a recorded run has already journaled.
#[test]
fn effect_key_golden_vector_pins_the_journaled_value() {
	let key = EffectKey::derive("01JADWTEST0000000000000000", "build", 1, "pr.create");
	assert_eq!(key.effect.as_str(), "pr.create");
	assert_eq!(key.key.as_str(), "9946337dcc81bf45047942c049882694abb620f9491acfeadb0039f203a6cb8e");
	assert_eq!(key.key.as_str().len(), 64);
	key.key
		.validate()
		.expect("a derived key fits the idempotency bound");
}

#[test]
fn effect_keys_change_with_the_attempt_and_the_effect() {
	let base = EffectKey::derive("01RUN", "build", 1, "pr.create");
	assert_ne!(base.key, EffectKey::derive("01RUN", "build", 2, "pr.create").key);
	assert_ne!(base.key, EffectKey::derive("01RUN", "build", 1, "git.push").key);
	assert_ne!(base.key, EffectKey::derive("01RUN", "review", 1, "pr.create").key);
	assert_ne!(base.key, EffectKey::derive("01OTHER", "build", 1, "pr.create").key);
}

/// The length prefix keeps a boundary shift from colliding: the same bytes
/// split differently across run and phase must give different keys.
#[test]
fn effect_keys_do_not_collide_across_a_boundary_shift() {
	assert_ne!(EffectKey::derive("ab", "c", 1, "x").key, EffectKey::derive("a", "bc", 1, "x").key);
}

#[test]
fn records_round_trip_in_order_and_chain_through_by() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut log = RunLog::create(&path, start("d1")).expect("create");
		log.append(&dispatch(1)).expect("dispatch");
		log.append(&settle(1, SettleStatus::Accepted))
			.expect("settle");
	}
	let records = RunLog::read(&path).expect("read");
	assert_eq!(records.len(), 3);
	assert_eq!(records[1], dispatch(1));
	assert_eq!(records[2], settle(1, SettleStatus::Accepted));
	let entries = Journal::scan_with(&path, &vocabulary()).expect("scan");
	assert_eq!(entries.len(), 4);
	assert!(entries[0].by.is_none());
	for pair in entries.windows(2) {
		assert_eq!(pair[1].by, Some(pair[0].id), "entries must chain through by");
		assert!(!pair[1].data.contains('\n'));
	}
}

#[test]
fn resume_returns_the_records_and_appends_after_them() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	RunLog::create(&path, start("d1"))
		.expect("create")
		.append(&dispatch(1))
		.expect("dispatch");
	let (mut log, records) = RunLog::open(&path, "d1").expect("open");
	assert_eq!(records.len(), 2);
	log.append(&settle(1, SettleStatus::Failed))
		.expect("append");
	drop(log);
	assert_eq!(RunLog::read(&path).expect("read").len(), 3);
}

#[test]
fn resume_refuses_a_different_workflow_definition() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	RunLog::create(&path, start("d1")).expect("create");
	let refused = RunLog::open(&path, "d2");
	assert!(matches!(refused, Err(RunLogError::DigestMismatch { .. })), "{refused:?}");
}

#[test]
fn a_finished_run_accepts_no_more_records() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	let mut log = RunLog::create(&path, start("d1")).expect("create");
	log.append(&RunRecord::Done(RunDone { accepted: true }))
		.expect("done");
	assert!(matches!(log.append(&dispatch(1)), Err(RunLogError::Finished)));
	drop(log);
	let (mut reopened, _) = RunLog::open(&path, "d1").expect("open");
	assert!(matches!(reopened.append(&dispatch(1)), Err(RunLogError::Finished)));
}

#[test]
fn a_halted_run_can_be_resumed() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	let mut log = RunLog::create(&path, start("d1")).expect("create");
	log.append(&RunRecord::Halt(RunHalt {
		reason:  Str::new_static("cancelled"),
		refusal: None,
		cause:   None,
		facts:   None,
		texts:   Vec::new(),
		phase:   None,
		attempt: None,
	}))
	.expect("halt");
	drop(log);
	let (mut reopened, records) = RunLog::open(&path, "d1").expect("open");
	assert!(matches!(records.last(), Some(RunRecord::Halt(_))));
	reopened
		.append(&dispatch(1))
		.expect("a halted run accepts the resumed dispatch");
}

#[test]
fn a_journal_that_does_not_begin_with_a_start_record_is_refused() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut journal = Journal::create_with(&path, vocabulary()).expect("create");
		let genesis = journal
			.append(omp_journal::EntryDraft {
				kind:  omp_journal::Kind::new(omp_journal::kind::JOURNAL, 1).expect("kind"),
				by:    None,
				prior: None,
				label: None,
				data:  Str::new_static(r#"{"version":1,"cwd":"/tmp","created":"now"}"#),
			})
			.expect("genesis");
		let (kind, data) = dispatch(1).encode().expect("encode");
		journal
			.append(omp_journal::EntryDraft {
				kind,
				by: Some(genesis.id),
				prior: None,
				label: None,
				data,
			})
			.expect("dispatch");
	}
	assert!(matches!(RunLog::open(&path, "d1"), Err(RunLogError::MissingStart)));
}

#[test]
fn a_session_reader_refuses_a_run_journal() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	RunLog::create(&path, start("d1")).expect("create");
	assert!(matches!(Journal::scan(&path), Err(JournalError::NewerRevision { .. })));
}

/// Writes a run journal whose genesis declares `version`, the way a build of
/// that version would, then the start record.
fn run_journal_declaring(path: &std::path::Path, version: u32) {
	let mut journal = Journal::create_with(path, vocabulary()).expect("create");
	let genesis = journal
		.append(omp_journal::EntryDraft {
			kind:  omp_journal::Kind::new(omp_journal::kind::JOURNAL, 1).expect("kind"),
			by:    None,
			prior: None,
			label: None,
			data:  Str::new(format!(r#"{{"version":{version},"cwd":"/work/app","created":"now"}}"#)),
		})
		.expect("genesis");
	let (kind, data) = RunRecord::Start(start("d1")).encode().expect("encode");
	journal
		.append(omp_journal::EntryDraft {
			kind,
			by: Some(genesis.id),
			prior: None,
			label: None,
			data,
		})
		.expect("start");
}

/// A run log written at genesis version 1 (before this bump) still reads and
/// resumes in this build.
#[test]
fn a_version_1_run_log_still_reads_and_resumes() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	run_journal_declaring(&path, 1);
	let records = RunLog::read(&path).expect("a version 1 run log reads");
	assert_eq!(records, vec![RunRecord::Start(start("d1"))]);
	let (mut log, resumed) = RunLog::open(&path, "d1").expect("a version 1 run log resumes");
	assert_eq!(resumed.len(), 1);
	log.append(&dispatch(1))
		.expect("append after a version 1 genesis");
	drop(log);
	assert_eq!(RunLog::read(&path).expect("read").len(), 2);
}

/// A run log declaring a genesis newer than this build is refused by read and
/// resume, the same typed error a session journal gets.
#[test]
fn a_run_log_newer_than_this_build_is_refused() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	let newer = omp_journal::data::GENESIS_VERSION + 1;
	run_journal_declaring(&path, newer);
	for refused in [RunLog::read(&path).map(|_| ()), RunLog::open(&path, "d1").map(|_| ())] {
		let error = refused.expect_err("a newer run log is refused");
		match error {
			RunLogError::Journal(JournalError::NewerGenesisVersion { found, supported }) => {
				assert_eq!(found, newer);
				assert_eq!(supported, omp_journal::data::GENESIS_VERSION);
			},
			other => panic!("expected NewerGenesisVersion, got {other:?}"),
		}
	}
}

/// A run log this build creates declares the shared genesis version.
#[test]
fn a_new_run_log_declares_the_current_genesis_version() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	RunLog::create(&path, start("d1")).expect("create");
	let entries = Journal::scan_with(&path, &vocabulary()).expect("scan");
	let genesis: omp_journal::data::Genesis =
		serde_json::from_str(entries[0].data.as_str()).expect("genesis payload");
	assert_eq!(genesis.version, omp_journal::data::GENESIS_VERSION);
}

/// Review records sit between a dispatch and its settle, chain through `by`
/// like the adw kinds, and read back in order.
#[test]
fn review_records_round_trip_in_order_and_chain_through_by() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut log = RunLog::create(&path, start("d1")).expect("create");
		log.append(&dispatch(1)).expect("dispatch");
		log.append(&review_opened()).expect("opened");
		log.append(&review_decided()).expect("decided");
		log.append(&review_closed()).expect("closed");
		log.append(&settle(1, SettleStatus::Accepted))
			.expect("settle");
	}
	let records = RunLog::read(&path).expect("read");
	assert_eq!(records.len(), 6);
	assert_eq!(records[1], dispatch(1));
	assert_eq!(records[2], review_opened());
	assert_eq!(records[3], review_decided());
	assert_eq!(records[4], review_closed());
	assert_eq!(records[5], settle(1, SettleStatus::Accepted));
	let entries = Journal::scan_with(&path, &vocabulary()).expect("scan");
	assert_eq!(entries.len(), 7);
	for pair in entries.windows(2) {
		assert_eq!(pair[1].by, Some(pair[0].id), "entries must chain through by");
	}
}

/// A review record is not a terminal record: it appends to a finished run no
/// more than any other record does.
#[test]
fn a_finished_run_refuses_review_records() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	let mut log = RunLog::create(&path, start("d1")).expect("create");
	log.append(&RunRecord::Done(RunDone { accepted: true }))
		.expect("done");
	assert!(matches!(log.append(&review_opened()), Err(RunLogError::Finished)));
	drop(log);
	let (mut reopened, _) = RunLog::open(&path, "d1").expect("open");
	assert!(matches!(reopened.append(&review_closed()), Err(RunLogError::Finished)));
}

#[test]
fn a_run_log_with_review_records_still_resumes() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut log = RunLog::create(&path, start("d1")).expect("create");
		log.append(&dispatch(1)).expect("dispatch");
		log.append(&review_opened()).expect("opened");
	}
	let (mut log, records) = RunLog::open(&path, "d1").expect("open");
	assert_eq!(records.len(), 3);
	assert_eq!(records[2], review_opened());
	log.append(&settle(1, SettleStatus::Accepted))
		.expect("append after a review record");
	drop(log);
	let entries = Journal::scan_with(&path, &vocabulary()).expect("scan");
	assert_eq!(entries.len(), 5);
	assert_eq!(
		entries[4].by,
		Some(entries[3].id),
		"the next append chains from the last review record"
	);
}
/// ADR 0053 Slice B (G6): the field is additive on `adw.phase.settle@1`. A
/// settle written before the field existed still parses, and it records no
/// independence.
#[test]
fn a_settle_written_before_independence_existed_still_parses() {
	let old = r#"{"phase":"build","attempt":1,"status":"accepted","feedback":""}"#;
	let parsed: PhaseSettle = serde_json::from_str(old).expect("an old settle parses");
	assert_eq!(parsed.independence, None);
	assert_eq!(parsed.independent, None);
}
/// An absent record is not serialized, so a phase with nothing to say adds no
/// bytes to the journal.
#[test]
fn an_absent_independence_record_is_not_serialized() {
	let RunRecord::Settle(settle) = settle(1, SettleStatus::Accepted) else {
		unreachable!("settle() builds a Settle");
	};
	let json = serde_json::to_string(&settle).expect("serialize");
	assert!(!json.contains("independence"), "unexpected field in {json}");
}
/// The record round-trips, and the rule id is the one C-1 names.
#[test]
fn an_independence_record_round_trips() {
	let record = IndependenceRecord {
		value:  IndependenceValue::NotIndependent,
		reason: IndependenceReason::SameModel,
		cause:  Some(IndependenceCause::ExplicitModel),
	};
	let RunRecord::Settle(mut settle) = settle(1, SettleStatus::Rejected) else {
		unreachable!("settle() builds a Settle");
	};
	settle.independence = Some(record);
	let json = serde_json::to_string(&settle).expect("serialize");
	assert!(json.contains("\"not_independent\""), "{json}");
	assert!(json.contains("\"same_model\""), "{json}");
	assert!(json.contains("\"explicit_model\""), "{json}");
	let back: PhaseSettle = serde_json::from_str(&json).expect("parse");
	assert_eq!(back.independence, Some(record));
	assert_eq!(INDEPENDENCE_RULE, "0053-C1/1");
}
/// Slice B must never record a verdict as independent (ADR 0053 Implementation
/// gate). The type has no such variant, so a journal that claims one does not
/// parse; this pins the guarantee at the wire.
#[test]
fn a_journal_cannot_claim_a_verdict_is_independent() {
	for claimed in ["independent", "true", "different_model"] {
		let json = format!(
			r#"{{"phase":"r","attempt":1,"status":"accepted","feedback":"","independence":{{"value":"{claimed}","reason":"same_model"}}}}"#
		);
		assert!(
			serde_json::from_str::<PhaseSettle>(&json).is_err(),
			"a settle claiming `{claimed}` must not parse"
		);
	}
}

/// ADR 0053 D4-G9 and RF-5: `reason`, `criteria`, `confidence` and
/// `probability` are additive on `adw.phase.settle@1`. A run journal whose
/// settle was written before they existed still reads, resumes and takes more
/// records, and that settle records none of them.
#[test]
fn a_settle_written_before_the_verdict_fields_existed_still_replays() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	RunLog::create(&path, start("d1"))
		.expect("create")
		.append(&dispatch(1))
		.expect("dispatch");
	{
		// The bytes a build before this change wrote for a judged rejection.
		let (mut journal, entries) = Journal::open_with(&path, vocabulary()).expect("open");
		journal
			.append(omp_journal::EntryDraft {
				kind:  omp_journal::Kind::new(PHASE_SETTLE, 1).expect("kind"),
				by:    entries.last().map(|entry| entry.id),
				prior: None,
				label: None,
				data:  Str::new_static(
					r#"{"phase":"build","attempt":1,"status":"rejected","feedback":"tests missing","verdict":"reject"}"#,
				),
			})
			.expect("an old settle");
	}

	let records = RunLog::read(&path).expect("a journal with an old settle reads");
	let RunRecord::Settle(old) = &records[2] else {
		panic!("expected a settle, got {:?}", records[2]);
	};
	assert_eq!(old.status, SettleStatus::Rejected);
	assert_eq!(old.feedback, "tests missing");
	assert_eq!(old.verdict.as_deref(), Some("reject"));
	assert_eq!(old.reason, None);
	assert_eq!(old.criteria, None);
	assert_eq!(old.confidence, None);
	assert_eq!(old.probability, None);

	let (mut log, resumed) =
		RunLog::open(&path, "d1").expect("a journal with an old settle resumes");
	assert_eq!(resumed.len(), 3);
	log.append(&dispatch(2))
		.expect("append after an old settle");
}

/// A settle with none of the new fields serializes to the bytes it had before
/// they existed, so a phase with no verdict adds nothing to the journal.
#[test]
fn absent_verdict_fields_are_not_serialized() {
	let RunRecord::Settle(settle) = settle(1, SettleStatus::Accepted) else {
		unreachable!("settle() builds a Settle");
	};
	assert_eq!(
		serde_json::to_string(&settle).expect("serialize"),
		r#"{"phase":"build","attempt":1,"status":"accepted","feedback":""}"#
	);
}

/// The settle keeps the judge's `met` beside the host's `resolved` for each
/// reference (ADR 0053 RF-1), and the scores as integers per thousand (D4-G9).
#[test]
fn a_judged_settle_round_trips_its_reason_criteria_and_scores() {
	let RunRecord::Settle(mut settle) = settle(1, SettleStatus::Rejected) else {
		unreachable!("settle() builds a Settle");
	};
	settle.reason = Some(Str::new_static(SettleReason::AcceptNotCounted.into()));
	settle.criteria = Some(vec![CriterionRecord {
		id:       Str::new_static("c1"),
		met:      true,
		evidence: vec![EvidenceRef {
			reference: Str::new_static("gate:unit-tests"),
			resolved:  false,
			digest:    None,
		}],
	}]);
	settle.confidence = Some(800);
	settle.probability = Some(1000);

	let json = serde_json::to_string(&settle).expect("serialize");
	assert!(
		json.ends_with(
			r#""reason":"accept-not-counted","criteria":[{"id":"c1","met":true,"evidence":[{"reference":"gate:unit-tests","resolved":false}]}],"confidence":800,"probability":1000}"#
		),
		"{json}"
	);
	let back: PhaseSettle = serde_json::from_str(&json).expect("parse");
	assert_eq!(back, settle);
}

/// The `reason` codes are the closed table of ADR 0053 RF-5. The match is
/// exhaustive, so a new code has to be given its wire string here.
#[test]
fn settle_reason_codes_are_the_fixed_table() {
	let codes = [
		SettleReason::EvidenceUncomputable,
		SettleReason::Unverified,
		SettleReason::IndependenceRequired,
		SettleReason::VerdictUnparseable,
		SettleReason::AcceptNotCounted,
		SettleReason::ReviewerFloor,
		SettleReason::JudgeExcluded,
	];
	for code in codes {
		let expected = match code {
			SettleReason::EvidenceUncomputable => "evidence-uncomputable",
			SettleReason::Unverified => "unverified",
			SettleReason::IndependenceRequired => "independence-required",
			SettleReason::VerdictUnparseable => "verdict-unparseable",
			SettleReason::AcceptNotCounted => "accept-not-counted",
			SettleReason::ReviewerFloor => "reviewer-floor",
			SettleReason::JudgeExcluded => "judge-excluded",
		};
		assert_eq!(<&'static str>::from(code), expected);
	}
}

#[test]
fn a_record_is_kept_by_the_log_only_after_its_write_succeeds() {
	let dir = tempdir().expect("tempdir");
	let path = dir.path().join("run.jsonl");
	let mut log = RunLog::create(&path, start("digest")).expect("create");
	assert_eq!(log.records(), [RunRecord::Start(start("digest"))].as_slice());

	let dispatch = RunRecord::Dispatch(PhaseDispatch {
		phase:               Str::new_static("plan"),
		attempt:             1,
		inputs:              Vec::new(),
		executor:            Str::new_static("native"),
		posture:             Str::new_static(""),
		effects:             Vec::new(),
		confinement:         None,
		unconfined_programs: Vec::new(),
		confinement_basis:   Some(ConfinementBasis::EffectiveCapabilities),
	});
	log.append(&dispatch).expect("append a dispatch");
	// A write the journal refuses: data over its hard cap. The crate has no
	// failure seam, and this is a real refusal by the journal write.
	let oversized = RunRecord::Halt(RunHalt {
		reason:  Str::new("x".repeat(omp_journal::sse::DATA_HARD_CAP + 1)),
		refusal: None,
		cause:   None,
		facts:   None,
		texts:   Vec::new(),
		phase:   None,
		attempt: None,
	});
	assert!(log.append(&oversized).is_err());
	let kept = vec![RunRecord::Start(start("digest")), dispatch.clone()];
	assert_eq!(log.records(), kept.as_slice());
	assert_eq!(RunLog::read(&path).expect("read"), kept);

	// After a terminal record the log refuses before writing and keeps nothing.
	log.append(&RunRecord::Done(RunDone { accepted: true }))
		.expect("append done");
	assert!(matches!(log.append(&dispatch), Err(RunLogError::Finished)));
	let kept = log.records().to_vec();
	drop(log);
	let (reopened, records) = RunLog::open(&path, "digest").expect("open");
	assert_eq!(records.len(), 3);
	assert_eq!(reopened.records(), records.as_slice());
	assert_eq!(kept, records);
}

/// ADR 0053 D6-G13 item 11: an omp that does not know the references still
/// reads the settle and corrects with its fixed sentence, and a settle without
/// a text has the bytes that it always had.
#[test]
fn older_build_reads_a_settle_with_text_references() {
	#[derive(serde::Deserialize)]
	struct OldSettle {
		phase:    Str,
		status:   SettleStatus,
		feedback: Str,
	}
	let RunRecord::Settle(mut settle) = settle(1, SettleStatus::Rejected) else {
		unreachable!("settle() builds a Settle");
	};
	let bare = serde_json::to_value(&settle).expect("encode");
	for added in ["texts", "facts"] {
		assert!(bare.get(added).is_none(), "control: `{added}` is not written: {bare}");
	}
	settle.feedback = Str::new_static(omp_journal::failure::FEEDBACK_NOT_KEPT);
	settle.texts = vec![omp_journal::evidence::TextRef {
		kind:      omp_journal::evidence::TextKind::Feedback,
		criterion: None,
		index:     0,
		check:     omp_journal::evidence::TextCheck::Unchecked,
		state:     omp_journal::evidence::TextState::NotStored {
			cause: omp_journal::evidence::NotStored::NoKey,
		},
	}];
	let bytes = serde_json::to_vec(&settle).expect("encode");
	let old: OldSettle = serde_json::from_slice(&bytes).expect("an older omp reads it");
	assert_eq!((old.phase, old.status), (settle.phase, SettleStatus::Rejected));
	assert_eq!(old.feedback, omp_journal::failure::FEEDBACK_NOT_KEPT);
}
