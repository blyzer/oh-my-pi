//! Review sessions in an ADW run journal (ADR 0082 S4).
//!
//! [`record`] is the write side: it folds the log's review records plus the
//! new event and appends only if the fold accepts. It only fails early:
//! `RunLog::append` is public and skips it. [`sessions`] is the read side and
//! the gate that cannot be bypassed: it folds the review records it is given
//! and returns the [`FoldError`], and it marks a session the run left unclosed
//! as orphaned. Orphaned is a read, never a refusal.

use std::iter;

use omp_journal::runlog::{RunLog, RunLogError, RunRecord};
use omp_review::{FoldError, ReviewEvent, ReviewFold, ReviewSessionId, fold};
use thiserror::Error;

/// Why [`record`] wrote nothing.
#[derive(Debug, Error)]
pub enum RecordError {
	/// The review fold refuses the event.
	#[error("the review fold refuses the event")]
	Fold(#[from] FoldError),
	/// The run journal refused the record.
	#[error("the run journal refused the review record")]
	Log(#[from] RunLogError),
}

/// Appends `event` to `log` as a review record, only if the fold of the log's
/// review records plus `event` accepts it.
///
/// # Errors
///
/// [`RecordError::Fold`] when the fold refuses the event, in which case
/// nothing is written; [`RecordError::Log`] when the journal write fails.
pub fn record(log: &mut RunLog, event: ReviewEvent) -> Result<(), RecordError> {
	fold(review_events(log.records()).chain(iter::once(&event)))?;
	log.append(&RunRecord::Review(event))?;
	Ok(())
}

/// Folds the review records of a run journal into sessions and marks the
/// orphaned ones.
///
/// # Errors
///
/// The [`FoldError`] of the first review record the fold refuses, including
/// one appended with `RunLog::append` around [`record`].
pub fn sessions(records: &[RunRecord]) -> Result<ReviewFold, FoldError> {
	let mut folded = fold(review_events(records))?;
	for session in &mut folded.sessions {
		if session.outcome.is_none() {
			session.orphaned = left_unclosed(records, &session.session.id);
		}
	}
	Ok(folded)
}

/// Whether the run left an unclosed session behind, once and for all.
///
/// Case 1: a `Halt` follows the session's last review record. Read at the
/// moment the halt was appended, the session's last review record preceded
/// it, so the case holds for any halt after the session's `opened`, whatever
/// is appended later. Case 2: after the session's `opened`, a `Dispatch` of
/// the session's phase with the same or a greater attempt; a crash writes no
/// halt, and recovery dispatches the same attempt again.
fn left_unclosed(records: &[RunRecord], id: &ReviewSessionId) -> bool {
	let Some((at, opened)) = records
		.iter()
		.enumerate()
		.find_map(|(at, record)| match record {
			RunRecord::Review(ReviewEvent::SessionOpened(opened)) if opened.session == *id => {
				Some((at, opened))
			},
			_ => None,
		})
	else {
		return false;
	};
	records[at + 1..].iter().any(|record| match record {
		RunRecord::Halt(_) => true,
		RunRecord::Dispatch(dispatch) => {
			dispatch.phase == opened.phase && dispatch.attempt >= opened.attempt
		},
		_ => false,
	})
}

fn review_events(records: &[RunRecord]) -> impl Iterator<Item = &ReviewEvent> {
	records.iter().filter_map(|record| match record {
		RunRecord::Review(event) => Some(event),
		_ => None,
	})
}

#[cfg(test)]
mod tests {
	use omp_core::Str;
	use omp_journal::runlog::{PhaseDispatch, RunHalt, RunStart};
	use omp_review::{
		CoverageRecorded, DispositionDecided, FileCoverage, FileCoverageStatus, ReviewBinding,
		ReviewDecision, ReviewSource, ReviewTarget, Revision, SessionClosed, SessionOpened,
		SessionOutcome,
	};
	use tempfile::tempdir;

	use super::*;

	const DIGEST: &str = "digest";

	fn revision(fill: char) -> Revision {
		Revision::parse(&fill.to_string().repeat(40)).expect("forty lowercase hex characters")
	}

	fn session_id(id: &str) -> ReviewSessionId {
		ReviewSessionId::from(id)
	}

	fn binding() -> ReviewBinding {
		ReviewBinding { baseline: revision('a'), candidate: revision('b') }
	}

	fn opened(attempt: u32) -> ReviewEvent {
		ReviewEvent::SessionOpened(SessionOpened {
			session: session_id("S-1"),
			run: Str::new_static("01RUN"),
			phase: Str::new_static("review"),
			attempt,
			target: ReviewTarget::RefRange { base: revision('a'), head: revision('b') },
			reviewers: vec![ReviewSource::Human { handle: Str::new_static("alice") }],
		})
	}

	fn covered_in(session: &str, path: &str) -> ReviewEvent {
		ReviewEvent::CoverageRecorded(CoverageRecorded {
			session: session_id(session),
			binding: binding(),
			file:    FileCoverage {
				file_path: Str::new(path),
				status:    FileCoverageStatus::Reviewed,
			},
		})
	}

	fn covered(path: &str) -> ReviewEvent {
		covered_in("S-1", path)
	}

	fn decided() -> ReviewEvent {
		ReviewEvent::DispositionDecided(DispositionDecided {
			session:  session_id("S-1"),
			binding:  binding(),
			decision: ReviewDecision::Revise,
		})
	}

	fn closed() -> ReviewEvent {
		ReviewEvent::SessionClosed(SessionClosed {
			session: session_id("S-1"),
			binding: binding(),
			outcome: SessionOutcome::Completed,
		})
	}

	fn start() -> RunStart {
		RunStart {
			run:                 Str::new_static("01RUN"),
			workflow:            Str::new_static("ship"),
			workflow_digest:     Str::new_static(DIGEST),
			input_digest:        Str::new_static("empty"),
			max_attempts:        3,
			model:               Str::new_static("default"),
			model_explicit:      false,
			exec_policy:         Str::new_static("local-only"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new_static("/work/app"),
			workspace_head:      None,
			created:             Str::new_static("2026-12-26T00:00:00Z"),
			capabilities:        Vec::new(),
		}
	}

	fn dispatch(phase: &'static str, attempt: u32) -> RunRecord {
		RunRecord::Dispatch(PhaseDispatch {
			phase: Str::new_static(phase),
			attempt,
			inputs: Vec::new(),
			executor: Str::new_static("native"),
			posture: Str::new_static(""),
			effects: Vec::new(),
			confinement: None,
			unconfined_programs: Vec::new(),
			confinement_basis: Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
		})
	}

	fn halt() -> RunRecord {
		RunRecord::Halt(RunHalt {
			reason:  Str::new_static("cancelled"),
			refusal: None,
			cause:   None,
			facts:   None,
			texts:   Vec::new(),
			phase:   None,
			attempt: None,
		})
	}

	fn review(event: ReviewEvent) -> RunRecord {
		RunRecord::Review(event)
	}

	/// Whether the only session of `records` reads as orphaned.
	fn orphaned(records: &[RunRecord]) -> bool {
		let folded = sessions(records).expect("the review records fold");
		assert_eq!(folded.sessions.len(), 1);
		folded.sessions[0].orphaned
	}

	fn run(records: &[RunRecord]) -> Vec<RunRecord> {
		let mut all = vec![RunRecord::Start(start())];
		all.extend_from_slice(records);
		all
	}

	#[test]
	fn a_session_whose_run_halted_before_close_folds_as_orphaned() {
		let records =
			run(&[dispatch("review", 1), review(opened(1)), review(covered("src/a.rs")), halt()]);
		assert!(orphaned(&records));
		// The fold alone never sets it.
		assert!(!fold(review_events(&records)).expect("fold").sessions[0].orphaned);
	}

	#[test]
	fn a_session_whose_attempt_was_redispatched_without_a_halt_is_orphaned() {
		// A crash writes no halt; recovery dispatches the same attempt again.
		let same = run(&[
			dispatch("review", 1),
			review(opened(1)),
			review(covered("src/a.rs")),
			dispatch("review", 1),
		]);
		assert!(orphaned(&same));
		let greater = run(&[dispatch("review", 1), review(opened(1)), dispatch("review", 2)]);
		assert!(orphaned(&greater));
	}

	#[test]
	fn an_orphaned_session_stays_orphaned_after_a_later_event() {
		let records = run(&[
			dispatch("review", 1),
			review(opened(1)),
			dispatch("review", 1),
			review(covered("src/b.rs")),
			dispatch("build", 1),
		]);
		assert!(orphaned(&records));
	}

	#[test]
	fn a_session_orphaned_by_a_halt_stays_orphaned_after_a_later_event() {
		let records = run(&[
			dispatch("review", 1),
			review(opened(1)),
			halt(),
			review(covered("src/b.rs")),
			review(decided()),
		]);
		assert!(orphaned(&records));
	}

	#[test]
	fn a_later_dispatch_of_another_phase_or_a_lesser_attempt_does_not_orphan_a_session() {
		let records = run(&[
			dispatch("review", 2),
			review(opened(2)),
			dispatch("build", 3),
			dispatch("review", 1),
			review(covered("src/a.rs")),
		]);
		assert!(!orphaned(&records));
		assert!(!orphaned(&run(&[dispatch("review", 1), review(opened(1))])));
	}

	#[test]
	fn a_closed_session_is_never_orphaned() {
		let closed_first = run(&[
			dispatch("review", 1),
			review(opened(1)),
			review(closed()),
			halt(),
			dispatch("review", 1),
		]);
		assert!(!orphaned(&closed_first));
		let closed_after_halt =
			run(&[dispatch("review", 1), review(opened(1)), halt(), review(closed())]);
		assert!(!orphaned(&closed_after_halt));
		let folded = sessions(&closed_after_halt).expect("fold");
		assert_eq!(folded.sessions[0].outcome, Some(SessionOutcome::Completed));
	}

	#[test]
	fn a_session_written_as_review_records_reads_back_equal_after_reopen() {
		let dir = tempdir().expect("tempdir");
		let path = dir.path().join("run.jsonl");
		let mut log = RunLog::create(&path, start()).expect("create");
		for event in [opened(1), covered("src/a.rs"), covered("src/b.rs"), decided(), closed()] {
			record(&mut log, event).expect("record");
		}
		let before = sessions(log.records()).expect("fold before");
		assert_eq!(before.sessions.len(), 1);
		assert_eq!(before.sessions[0].session.findings.len(), 0);
		drop(log);

		let (reopened, records) = RunLog::open(&path, DIGEST).expect("open");
		assert_eq!(reopened.records(), records.as_slice());
		assert_eq!(sessions(&records).expect("fold after"), before);
		assert_eq!(sessions(&RunLog::read(&path).expect("read")).expect("fold read"), before);
	}

	#[test]
	fn fold_after_resume_equals_fold_before_restart() {
		let dir = tempdir().expect("tempdir");
		let path = dir.path().join("run.jsonl");
		let mut log = RunLog::create(&path, start()).expect("create");
		log.append(&dispatch("review", 1)).expect("dispatch");
		record(&mut log, opened(1)).expect("open the session");
		record(&mut log, covered("src/a.rs")).expect("coverage");
		let before = sessions(log.records()).expect("fold before");
		drop(log);

		let (mut resumed, _) = RunLog::open(&path, DIGEST).expect("resume");
		assert_eq!(sessions(resumed.records()).expect("fold after"), before);
		// The resumed log knows the history: a duplicate is still a duplicate,
		// a close is accepted, and an event after it is refused.
		record(&mut resumed, closed()).expect("close after resume");
		let refused = record(&mut resumed, covered("src/c.rs"));
		assert!(matches!(refused, Err(RecordError::Fold(FoldError::AfterClose))), "{refused:?}");
		let after = sessions(resumed.records()).expect("fold");
		assert_eq!(after.sessions[0].outcome, Some(SessionOutcome::Completed));
	}

	#[test]
	fn an_invalid_event_never_reaches_the_journal() {
		let dir = tempdir().expect("tempdir");
		let path = dir.path().join("run.jsonl");
		let mut log = RunLog::create(&path, start()).expect("create");
		record(&mut log, opened(1)).expect("open the session");
		let on_disk = RunLog::read(&path).expect("read");
		let wrong_binding = ReviewEvent::CoverageRecorded(CoverageRecorded {
			session: session_id("S-1"),
			binding: ReviewBinding { baseline: revision('a'), candidate: revision('c') },
			file:    FileCoverage {
				file_path: Str::new("src/a.rs"),
				status:    FileCoverageStatus::Reviewed,
			},
		});
		for (event, error) in [
			(covered_in("S-9", "src/a.rs"), FoldError::UnknownSession),
			(wrong_binding, FoldError::BindingMismatch),
			(
				ReviewEvent::SessionOpened(SessionOpened {
					attempt: 2,
					..match opened(1) {
						ReviewEvent::SessionOpened(payload) => payload,
						_ => unreachable!("opened builds an opened event"),
					}
				}),
				FoldError::Conflict,
			),
		] {
			let refused = record(&mut log, event);
			assert!(matches!(refused, Err(RecordError::Fold(got)) if got == error), "{refused:?}");
			assert_eq!(RunLog::read(&path).expect("read"), on_disk);
			assert_eq!(log.records(), on_disk.as_slice());
		}
	}

	#[test]
	fn a_review_record_appended_around_record_is_refused_by_sessions() {
		let dir = tempdir().expect("tempdir");
		let path = dir.path().join("run.jsonl");
		let mut log = RunLog::create(&path, start()).expect("create");
		record(&mut log, opened(1)).expect("open the session");
		log.append(&review(covered_in("S-9", "src/a.rs")))
			.expect("append skips record");
		let read = RunLog::read(&path).expect("read");
		assert_eq!(sessions(&read), Err(FoldError::UnknownSession));
		assert_eq!(sessions(log.records()), Err(FoldError::UnknownSession));
	}
}
