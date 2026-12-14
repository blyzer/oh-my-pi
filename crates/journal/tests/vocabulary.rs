//! A journal can accept a registered vocabulary without widening session
//! journals.

use std::str::FromStr;

use omp_core::Str;
use omp_journal::{
	EntryDraft, Journal, JournalError, Kind, KindError, KindName, Vocabulary,
	kind::{JOURNAL, TURN_START},
	runlog::{
		PHASE_DISPATCH, PHASE_SETTLE, PHASE_UNCERTAIN, REVIEW_COVERAGE_RECORDED,
		REVIEW_DISPOSITION_DECIDED, REVIEW_FINDING_RECORDED, REVIEW_FINDING_TRANSITIONED,
		REVIEW_SESSION_CLOSED, REVIEW_SESSION_OPENED, RUN_DONE, RUN_HALT, RUN_START,
	},
};
use tempfile::tempdir;

fn kind(name: &'static str) -> Kind {
	Kind { name: Str::new_static(name), rev: 1 }
}

fn genesis() -> EntryDraft {
	EntryDraft {
		kind:  kind(JOURNAL),
		by:    None,
		prior: None,
		label: None,
		data:  Str::new_static(r#"{"version":1,"cwd":"/tmp","created":"now"}"#),
	}
}

fn run_kind() -> Kind {
	Kind::new("adw.run.start", 1).expect("valid kind")
}

fn run_vocabulary() -> Vocabulary {
	Vocabulary::builtin().with(run_kind()).expect("registered")
}

fn run_entry(by: omp_journal::EntryId) -> EntryDraft {
	EntryDraft {
		kind:  run_kind(),
		by:    Some(by),
		prior: None,
		label: None,
		data:  Str::new_static(r#"{"run":"r1"}"#),
	}
}

#[test]
fn a_session_journal_still_rejects_an_unregistered_kind() {
	let directory = tempdir().expect("tempdir");
	let mut journal = Journal::create(directory.path().join("session.oms")).expect("create");
	let genesis = journal.append(genesis()).expect("genesis");
	let refused = journal.append(run_entry(genesis.id));
	assert!(matches!(refused, Err(JournalError::UnknownKind { .. })), "{refused:?}");
}

#[test]
fn a_run_journal_accepts_its_registered_kind_and_reads_it_back() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut journal = Journal::create_with(&path, run_vocabulary()).expect("create");
		let genesis = journal.append(genesis()).expect("genesis");
		let written = journal.append(run_entry(genesis.id)).expect("run entry");
		assert_eq!(written.kind, run_kind());
	}
	let (_journal, entries) = Journal::open_with(&path, run_vocabulary()).expect("open");
	assert_eq!(entries.len(), 2);
	assert_eq!(entries[1].kind, run_kind());
	assert_eq!(
		Journal::scan_with(&path, &run_vocabulary())
			.expect("scan")
			.len(),
		2
	);
}

#[test]
fn a_session_reader_refuses_a_run_journal_instead_of_misreading_it() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut journal = Journal::create_with(&path, run_vocabulary()).expect("create");
		let genesis = journal.append(genesis()).expect("genesis");
		journal.append(run_entry(genesis.id)).expect("run entry");
	}
	assert!(matches!(Journal::scan(&path), Err(JournalError::NewerRevision { .. })));
	assert!(matches!(Journal::open(&path), Err(JournalError::NewerRevision { .. })));
}

#[test]
fn a_run_journal_accepts_only_what_it_registered() {
	let directory = tempdir().expect("tempdir");
	let mut journal =
		Journal::create_with(directory.path().join("run.oms"), run_vocabulary()).expect("create");
	let genesis = journal.append(genesis()).expect("genesis");
	let other = Kind::new("adw.phase.dispatch", 1).expect("valid kind");
	let refused = journal.append(EntryDraft {
		kind:  other,
		by:    Some(genesis.id),
		prior: None,
		label: None,
		data:  Str::new_static("{}"),
	});
	assert!(matches!(refused, Err(JournalError::UnknownKind { .. })), "{refused:?}");
}

/// The run vocabulary as a build before ADR 0082 S3 wrote it: six adw kinds.
fn vocabulary_before_review() -> Vocabulary {
	[RUN_START, PHASE_DISPATCH, PHASE_SETTLE, PHASE_UNCERTAIN, RUN_HALT, RUN_DONE]
		.into_iter()
		.fold(Vocabulary::builtin(), |vocabulary, name| {
			vocabulary.with(kind(name)).expect("registered")
		})
}

const REVIEW_KINDS: [&str; 6] = [
	REVIEW_SESSION_OPENED,
	REVIEW_FINDING_RECORDED,
	REVIEW_FINDING_TRANSITIONED,
	REVIEW_COVERAGE_RECORDED,
	REVIEW_DISPOSITION_DECIDED,
	REVIEW_SESSION_CLOSED,
];

#[test]
fn a_vocabulary_without_the_review_kinds_refuses_a_journal_that_holds_them() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	{
		let mut journal =
			Journal::create_with(&path, omp_journal::runlog::vocabulary()).expect("create");
		let genesis = journal.append(genesis()).expect("genesis");
		journal
			.append(EntryDraft {
				kind:  kind(REVIEW_SESSION_OPENED),
				by:    Some(genesis.id),
				prior: None,
				label: None,
				data:  Str::new_static("{}"),
			})
			.expect("review record");
	}
	let older = vocabulary_before_review();
	let refused = Journal::scan_with(&path, &older);
	assert!(
		matches!(&refused, Err(JournalError::NewerRevision { kind }) if kind.name.as_str().starts_with("review.")),
		"{refused:?}"
	);
	assert!(matches!(Journal::open_with(&path, older), Err(JournalError::NewerRevision { .. })));
}

#[test]
fn a_review_kind_at_an_unknown_revision_is_refused() {
	let directory = tempdir().expect("tempdir");
	let path = directory.path().join("run.oms");
	let newer_kind = Kind::new(REVIEW_SESSION_OPENED, 2).expect("valid kind");
	{
		let newer = omp_journal::runlog::vocabulary()
			.with(newer_kind.clone())
			.expect("registered");
		let mut journal = Journal::create_with(&path, newer).expect("create");
		let genesis = journal.append(genesis()).expect("genesis");
		journal
			.append(EntryDraft {
				kind:  newer_kind.clone(),
				by:    Some(genesis.id),
				prior: None,
				label: None,
				data:  Str::new_static("{}"),
			})
			.expect("revision 2 record in its own vocabulary");
	}
	assert!(matches!(
		Journal::scan_with(&path, &omp_journal::runlog::vocabulary()),
		Err(JournalError::NewerRevision { .. })
	));
	let other = directory.path().join("refused.oms");
	let mut journal =
		Journal::create_with(&other, omp_journal::runlog::vocabulary()).expect("create");
	let genesis = journal.append(genesis()).expect("genesis");
	let refused = journal.append(EntryDraft {
		kind:  newer_kind,
		by:    Some(genesis.id),
		prior: None,
		label: None,
		data:  Str::new_static("{}"),
	});
	assert!(matches!(refused, Err(JournalError::UnknownKind { .. })), "{refused:?}");
}

/// ADR 0082 S3 widens only the run vocabulary: no review kind is a session
/// kind, and a session journal still refuses one.
#[test]
fn the_session_journal_vocabulary_is_unchanged() {
	for name in REVIEW_KINDS {
		assert!(!Vocabulary::builtin().accepts(&kind(name)), "{name} is not a session kind");
		assert!(KindName::from_str(name).is_err(), "{name} is not in the closed set");
	}
	let directory = tempdir().expect("tempdir");
	let mut journal = Journal::create(directory.path().join("session.oms")).expect("create");
	let genesis = journal.append(genesis()).expect("genesis");
	let refused = journal.append(EntryDraft {
		kind:  kind(REVIEW_SESSION_OPENED),
		by:    Some(genesis.id),
		prior: None,
		label: None,
		data:  Str::new_static("{}"),
	});
	assert!(matches!(refused, Err(JournalError::UnknownKind { .. })), "{refused:?}");
}

#[test]
fn the_builtin_kinds_cannot_be_registered_again() {
	let known = kind(TURN_START);
	assert!(matches!(Vocabulary::builtin().with(known), Err(KindError::AlreadyKnown)));
}
