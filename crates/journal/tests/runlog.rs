//! The run journal chains its records, resumes only the same definition, and
//! stops at a terminal record.

use omp_core::Str;
use omp_journal::{
	Journal, JournalError,
	idempotency::IdempotencyKey,
	runlog::{
		EffectKey, InputVersion, PhaseDispatch, PhaseSettle, RunDone, RunHalt, RunLog, RunLogError,
		RunRecord, RunStart, SettleStatus, vocabulary,
	},
};
use tempfile::tempdir;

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
	})
}

fn settle(attempt: u32, status: SettleStatus) -> RunRecord {
	RunRecord::Settle(PhaseSettle {
		phase: Str::new_static("build"),
		attempt,
		status,
		feedback: Str::empty(),
		verdict: None,
		independent: None,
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
	log.append(&RunRecord::Halt(RunHalt { reason: Str::new_static("cancelled") }))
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
