//! The retention record of a run and the typed references to its texts (ADR
//! 0053 D6-G13, items 8 to 11).

use std::{fs, path::Path, time::Duration};

use omp_core::{Hash32, Str, Ulid};
use omp_journal::{
	EntryDraft, EntryId, Journal, Kind,
	blob::BlobRef,
	evidence::{EvidenceReference, TextCheck, TextKind, TextRef, TextState},
	gc::journal_blob_roots,
	retention::{
		LimitSource, MAX_RETENTION, RetentionError, RetentionRecord, RetentionStart, release_limit,
	},
};
use tempfile::tempdir;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const RUN_MS: u64 = 1_800_000_000_000;

/// A ULID with a chosen time.
fn ulid(millis: u64, tail: u8) -> Ulid {
	let mut bytes = [tail; 16];
	bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
	Ulid::from_bytes(bytes)
}

fn run() -> Ulid {
	ulid(RUN_MS, 1)
}

fn dispatch() -> EntryId {
	EntryId::from(ulid(RUN_MS + 5_000, 2))
}

fn run_start() -> EntryId {
	EntryId::from(ulid(RUN_MS + 1_000, 4))
}

fn create(
	runs: &Path,
	dispatch: EntryId,
	period: Duration,
) -> Result<RetentionRecord, RetentionError> {
	RetentionRecord::create(runs, run(), run_start(), RetentionStart::Dispatch(dispatch), period)
}

fn first_storage(runs: &Path, now_ms: u64) -> RetentionRecord {
	let start = RetentionStart::FirstStorage { dispatch: dispatch(), now_ms };
	RetentionRecord::create(runs, run(), run_start(), start, MAX_RETENTION).expect("record")
}

/// A record line whose digest matches its values, as only a forger or a
/// defect would write it.
fn line(
	version: u32,
	run: &str,
	anchor: &str,
	start_ms: u64,
	period_ms: u64,
	limit_ms: u64,
) -> String {
	let values = ("omp.adw.retention.v1", version, run, anchor, start_ms, period_ms, limit_ms);
	let digest = Hash32::sum(serde_json::to_vec(&values).expect("tuple"));
	let line = serde_json::json!({
		"version": version, "run": run, "anchor": anchor, "start_ms": start_ms,
		"period_ms": period_ms, "limit_ms": limit_ms, "sha256": digest,
	});
	format!("{line}\n")
}

fn read_line(runs: &Path, text: &str) -> Result<RetentionRecord, RetentionError> {
	fs::write(RetentionRecord::path(runs, run()), text).expect("write record");
	RetentionRecord::read(runs, run())
}

#[test]
fn limit_is_counted_from_the_first_storage() {
	let runs = tempdir().expect("runs");
	let stored = RUN_MS + 3 * DAY_MS;
	let record = first_storage(runs.path(), stored);
	assert_eq!(record.limit_ms(), stored + 30 * DAY_MS, "not from the run id or the dispatch");
	assert_eq!(record.anchor(), dispatch(), "and the dispatch ties it to its journal");
	assert_eq!(first_storage(runs.path(), stored + DAY_MS), record, "a later text changes nothing");

	// A clock behind the dispatch does not start the period before it.
	let behind = tempdir().expect("runs");
	assert_eq!(first_storage(behind.path(), RUN_MS).start_ms(), RUN_MS + 5_000);

	// Control: a process that did not append the dispatch cannot know whether
	// evidence was stored, so it takes the earliest time there can be.
	let resumed = tempdir().expect("runs");
	let record = create(resumed.path(), dispatch(), MAX_RETENTION).expect("record");
	assert_eq!(record.limit_ms(), RUN_MS + 5_000 + 30 * DAY_MS);
}

#[test]
fn evidence_at_the_exact_end_of_its_period_is_expired() {
	let runs = tempdir().expect("runs");
	let record = create(runs.path(), dispatch(), Duration::from_secs(60)).expect("record");
	assert!(record.expired_at(record.limit_ms()));
	assert!(!record.expired_at(record.limit_ms() - 1), "one millisecond earlier it is not");
}

/// The directory holds nothing but the record: no journal is needed.
#[test]
fn limit_is_verified_without_the_journal() {
	let runs = tempdir().expect("runs");
	let written = create(runs.path(), dispatch(), MAX_RETENTION).expect("record");
	let names: Vec<_> = fs::read_dir(runs.path())
		.expect("list")
		.map(|entry| entry.expect("entry").file_name())
		.collect();
	assert_eq!(names, [format!("{}.retention", run()).as_str()], "one file, and no staging file");
	let read = RetentionRecord::read(runs.path(), run()).expect("valid without a journal");
	assert_eq!(read, written);

	let release = release_limit(run(), &Ok(read)).expect("a limit");
	assert_eq!((release.at_ms, release.source), (written.limit_ms(), LimitSource::Record));
	let absent = release_limit(run(), &Err(RetentionError::Missing)).expect("a limit");
	assert_eq!((absent.at_ms, absent.source), (RUN_MS + 30 * DAY_MS, LimitSource::RunId));
}

/// Each check of the record on its own: the digest of every line matches its
/// values, so only the named check can refuse it.
#[test]
fn a_record_that_fails_one_check_is_not_valid() {
	let runs = tempdir().expect("runs");
	let runs = runs.path();
	let (id, first) = (run().to_string(), dispatch().to_string());
	let start = RUN_MS + 5_000;

	read_line(runs, &line(1, &id, &first, start, DAY_MS, start + DAY_MS))
		.expect("the control is valid");

	assert!(matches!(
		read_line(runs, &line(2, &id, &first, start, DAY_MS, start + DAY_MS)),
		Err(RetentionError::Version { found: 2 })
	));
	let other = ulid(RUN_MS, 9).to_string();
	assert!(matches!(
		read_line(runs, &line(1, &other, &first, start, DAY_MS, start + DAY_MS)),
		Err(RetentionError::OtherRun)
	));
	assert!(matches!(
		read_line(runs, &line(1, &id, "not a ulid", start, DAY_MS, start + DAY_MS)),
		Err(RetentionError::AnchorId(_))
	));
	let before = ulid(RUN_MS - 1, 2).to_string();
	assert!(matches!(
		read_line(runs, &line(1, &id, &before, RUN_MS - 1, DAY_MS, RUN_MS - 1 + DAY_MS)),
		Err(RetentionError::AnchorBeforeRun)
	));
	assert!(matches!(
		read_line(runs, &line(1, &id, &first, start - 1, DAY_MS, start - 1 + DAY_MS)),
		Err(RetentionError::StartBeforeAnchor)
	));
	assert!(matches!(
		read_line(runs, &line(1, &id, &first, u64::MAX, DAY_MS, u64::MAX)),
		Err(RetentionError::Limit)
	));
	for period in [0, 30 * DAY_MS + 1] {
		assert!(matches!(
			read_line(runs, &line(1, &id, &first, start, period, start + period)),
			Err(RetentionError::Period { period_ms }) if period_ms == period
		));
	}
	assert!(matches!(
		read_line(runs, &line(1, &id, &first, start, DAY_MS, start + 2 * DAY_MS)),
		Err(RetentionError::Limit)
	));

	let valid = line(1, &id, &first, start, DAY_MS, start + DAY_MS);
	assert!(matches!(
		read_line(runs, &valid.replace("\"period_ms\":86400000", "\"period_ms\":86400001")),
		Err(RetentionError::Digest)
	));
	assert!(matches!(read_line(runs, valid.trim_end()), Err(RetentionError::Incomplete)));
	fs::remove_file(RetentionRecord::path(runs, run())).expect("remove");
	assert!(matches!(RetentionRecord::read(runs, run()), Err(RetentionError::Missing)));
}

#[cfg(unix)]
#[test]
fn a_link_is_no_retention_record() {
	let runs = tempdir().expect("runs");
	let elsewhere = runs.path().join("elsewhere");
	let start = RUN_MS + 5_000;
	let text = line(1, &run().to_string(), &dispatch().to_string(), start, DAY_MS, start + DAY_MS);
	fs::write(&elsewhere, &text).expect("target");
	std::os::unix::fs::symlink(&elsewhere, RetentionRecord::path(runs.path(), run())).expect("link");
	assert!(matches!(RetentionRecord::read(runs.path(), run()), Err(RetentionError::Io(_))));

	// Control: the same bytes under the name itself are a valid record.
	fs::remove_file(RetentionRecord::path(runs.path(), run())).expect("unlink");
	read_line(runs.path(), &text).expect("valid");
}

#[test]
fn recorded_limit_is_never_extended() {
	let runs = tempdir().expect("runs");
	let first = create(runs.path(), dispatch(), Duration::from_secs(3600)).expect("record");
	let path = RetentionRecord::path(runs.path(), run());
	let bytes = fs::read(&path).expect("bytes");

	// A resume with a raised setting, and one that takes a later dispatch for
	// the first.
	let again = create(runs.path(), dispatch(), MAX_RETENTION).expect("the recorded values");
	assert_eq!(again.limit_ms(), first.limit_ms());
	let later = EntryId::from(ulid(RUN_MS + DAY_MS, 3));
	assert!(matches!(create(runs.path(), later, MAX_RETENTION), Err(RetentionError::OtherAnchor)));
	assert_eq!(fs::read(&path).expect("bytes"), bytes, "the file is as it was");

	// Control: without a record the raised setting does count.
	let fresh = tempdir().expect("runs");
	let raised = create(fresh.path(), dispatch(), MAX_RETENTION).expect("record");
	assert!(raised.limit_ms() > first.limit_ms());
}

/// The rewrite of an old journal without a dispatch counts from its
/// `RunStart`. The dispatch that a resume adds later changes nothing.
#[test]
fn a_record_that_counts_from_the_run_start_stays_valid() {
	let runs = tempdir().expect("runs");
	let old = RetentionRecord::create(
		runs.path(),
		run(),
		run_start(),
		RetentionStart::RunStart(run_start()),
		MAX_RETENTION,
	)
	.expect("record");
	assert_eq!(old.anchor(), run_start());
	assert_eq!(old.limit_ms(), RUN_MS + 1_000 + 30 * DAY_MS);
	assert_eq!(create(runs.path(), dispatch(), MAX_RETENTION).expect("resume"), old);
	assert!(old.limit_ms() < dispatch().as_ulid().timestamp_ms() + 30 * DAY_MS, "never later");

	// Control: a record that counts from a dispatch does not fit a journal
	// without one.
	let other = tempdir().expect("runs");
	create(other.path(), dispatch(), MAX_RETENTION).expect("record");
	assert!(matches!(
		RetentionRecord::create(
			other.path(),
			run(),
			run_start(),
			RetentionStart::RunStart(run_start()),
			MAX_RETENTION
		),
		Err(RetentionError::OtherAnchor)
	));
}

/// A damaged record is evidence of its own: writing a new one would start the
/// period again.
#[test]
fn a_damaged_record_is_not_replaced() {
	let runs = tempdir().expect("runs");
	let path = RetentionRecord::path(runs.path(), run());
	fs::write(&path, "{\"version\":1").expect("torn record");
	assert!(matches!(
		create(runs.path(), dispatch(), MAX_RETENTION),
		Err(RetentionError::Incomplete)
	));
	assert_eq!(fs::read_to_string(&path).expect("bytes"), "{\"version\":1");

	// Control: a staging file that a crash left does not stop the first write.
	fs::remove_file(&path).expect("remove");
	fs::write(runs.path().join(format!(".{}.retention.new", run())), "half").expect("staging");
	create(runs.path(), dispatch(), MAX_RETENTION).expect("record");
}

#[test]
fn a_period_above_thirty_days_writes_no_record() {
	let runs = tempdir().expect("runs");
	for period in [Duration::ZERO, MAX_RETENTION + Duration::from_millis(1)] {
		assert!(matches!(
			create(runs.path(), dispatch(), period),
			Err(RetentionError::Period { .. })
		));
		assert_eq!(fs::read_dir(runs.path()).expect("list").count(), 0, "nothing is written");
	}
	create(runs.path(), dispatch(), MAX_RETENTION).expect("exactly thirty days is allowed");
}

/// Later steps append lines below the record; they change nothing about the
/// limit.
#[test]
fn lines_below_the_record_do_not_change_the_limit() {
	let runs = tempdir().expect("runs");
	let record = create(runs.path(), dispatch(), MAX_RETENTION).expect("record");
	let path = RetentionRecord::path(runs.path(), run());
	let mut text = fs::read_to_string(&path).expect("bytes");
	text.push_str(&line(
		1,
		&run().to_string(),
		&dispatch().to_string(),
		RUN_MS + 5_000,
		1,
		RUN_MS + 5_001,
	));
	text.push_str("torn");
	assert_eq!(read_line(runs.path(), &text).expect("valid"), record);

	// Control: the same line at the top is the record.
	let (_, below) = text.split_once('\n').expect("two lines");
	assert_ne!(read_line(runs.path(), below).expect("valid").limit_ms(), record.limit_ms());
}

/// An older build must not take the record of a newer one for a damaged one.
#[test]
fn a_record_of_a_newer_build_says_so() {
	let runs = tempdir().expect("runs");
	let path = RetentionRecord::path(runs.path(), run());
	fs::write(&path, "{\"version\":2,\"a_new_field\":true}\n").expect("newer");
	let newer = RetentionRecord::read(runs.path(), run());
	assert!(matches!(newer, Err(RetentionError::Version { found: 2 })), "{newer:?}");
	assert_eq!(release_limit(run(), &newer), None, "nothing is removed for a limit it cannot read");

	// Control: the same field in a record of this version is damage.
	fs::write(&path, "{\"version\":1,\"a_new_field\":true}\n").expect("damaged");
	let damaged = RetentionRecord::read(runs.path(), run());
	assert!(matches!(damaged, Err(RetentionError::Json(_))), "{damaged:?}");
	assert!(release_limit(run(), &damaged).is_some());
}

const FEEDBACK: &str = "the token in blob:sha256: is sk-very-secret";
const SEALED: &[u8] = b"sealed bytes";

fn reference() -> EvidenceReference {
	let text = TextRef {
		kind:      TextKind::Feedback,
		criterion: Some(0),
		index:     0,
		check:     TextCheck::Unchecked,
		state:     TextState::Stored { sha256: Hash32::sum(SEALED), len: SEALED.len() as u64 },
	};
	EvidenceReference::new(run(), Str::new_static("build"), 2, RUN_MS + DAY_MS, text)
}

fn roots_of(data: String) -> usize {
	let directory = tempdir().expect("directory");
	let path = directory.path().join("session.oms");
	let mut journal = Journal::create(&path).expect("journal");
	let genesis = serde_json::json!({"version": 1, "cwd": "/", "created": "2026-12-29T00:00:00Z"});
	let mut by = None;
	for (kind, data) in [("journal", genesis.to_string()), ("tool.result", data)] {
		let entry = journal
			.append(EntryDraft {
				kind: Kind::new(kind, 1).expect("kind"),
				by,
				prior: None,
				label: None,
				data: Str::new(data),
			})
			.expect("append");
		by = Some(entry.id);
	}
	drop(journal);
	journal_blob_roots(&[path]).expect("roots").len()
}

#[test]
fn typed_evidence_reference_holds_no_bytes_and_is_no_root() {
	let json = serde_json::to_string(&reference()).expect("json");
	assert!(json.contains(&Hash32::sum(SEALED).to_string()), "it names the sealed bytes");
	assert!(!json.contains(&Hash32::sum(FEEDBACK).to_string()), "and has no hash of the text");
	assert_eq!(roots_of(json), 0, "collection would keep the text past its limit");

	// Control: collection does find the same digest in a blob reference.
	let blob = BlobRef { hash: Hash32::sum(SEALED), size: SEALED.len() as u64 };
	assert_eq!(roots_of(serde_json::json!({ "text": blob }).to_string()), 1);
}

/// The owner's answer of 2026-12-29: the reference states that nothing checked
/// the text.
#[test]
fn the_unchecked_classification_is_in_every_reference() {
	let mut value = serde_json::to_value(reference()).expect("json");
	assert_eq!(value["text"]["check"], "unchecked");
	assert_eq!(
		serde_json::from_value::<EvidenceReference>(value.clone()).expect("same"),
		reference()
	);

	// A value of a newer build reads as unchecked, and an absent one is refused.
	value["text"]["check"] = "passed_by_a_newer_scanner".into();
	let newer: EvidenceReference = serde_json::from_value(value.clone()).expect("newer value");
	assert_eq!(newer.text.check, TextCheck::Unchecked);
	value["text"]
		.as_object_mut()
		.expect("object")
		.remove("check");
	assert!(serde_json::from_value::<EvidenceReference>(value.clone()).is_err());

	// Control: only the value that says so reads as passed.
	value["text"]["check"] = "passed".into();
	let passed: EvidenceReference = serde_json::from_value(value).expect("passed");
	assert_eq!(passed.text.check, TextCheck::Passed);
}
