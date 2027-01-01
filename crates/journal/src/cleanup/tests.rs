use std::time::Duration;

use strum::IntoEnumIterator as _;
use tempfile::TempDir;

use super::*;
use crate::{
	retention::{MAX_RETENTION, RetentionStart},
	runlog::{PhaseDispatch, RunLog, RunStart},
};

struct Stored {
	dir:   TempDir,
	run:   Ulid,
	limit: u64,
}

fn start(run: Ulid) -> RunStart {
	serde_json::from_value(serde_json::json!({
		"run": run.to_string(), "workflow": "w", "workflow_digest": "d", "input_digest": "",
		"max_attempts": 1, "model": "m", "model_explicit": false, "exec_policy": "local",
		"exec_fallback_local": false, "workspace_trusted": true, "workspace_root": "/",
		"workspace_head": null, "created": "",
	}))
	.expect("start")
}

fn dispatch() -> RunRecord {
	let dispatch: PhaseDispatch = serde_json::from_value(serde_json::json!({
		"phase": "p", "attempt": 1, "inputs": [], "executor": "native", "posture": "", "effects": [],
	}))
	.expect("dispatch");
	RunRecord::Dispatch(dispatch)
}

impl Stored {
	/// A run with a sound journal, a record and two objects in its store.
	fn new() -> Self {
		let dir = tempfile::tempdir().expect("runs");
		let run = Ulid::generate();
		let path = dir.path().join(format!("{run}.oms"));
		let mut log = RunLog::create_private(&path, start(run)).expect("journal");
		let anchor = log.append(&dispatch()).expect("dispatch");
		drop(log);
		let from = RetentionStart::Dispatch(anchor);
		let record = RetentionRecord::create(dir.path(), run, anchor, from, MAX_RETENTION)
			.expect("retention record");
		let store = crate::blob::BlobStore::open_private(dir.path().join(format!("{run}.blobs")))
			.expect("store");
		store.put(b"sealed one").expect("put");
		store.put(b"sealed two").expect("put");
		Self { dir, run, limit: record.limit_ms() }
	}

	fn files(&self) -> Files<'_> {
		Files { runs: self.dir.path(), run: self.run }
	}

	fn path(&self, extension: &str) -> PathBuf {
		self.files().path(extension)
	}

	fn at(&self, now_ms: u64) -> Cleaner<'_> {
		Cleaner::new(self.dir.path(), Some(now_ms))
	}

	fn pass(&self, now_ms: u64) -> Vec<RunReport> {
		self.at(now_ms).pass().expect("pass")
	}

	fn objects(&self) -> usize {
		self.files().objects().expect("objects").objects
	}

	/// Every file and its bytes, without the empty lock files.
	fn bytes(&self) -> Vec<(PathBuf, Vec<u8>)> {
		fn collect(directory: &Path, into: &mut Vec<(PathBuf, Vec<u8>)>) {
			for entry in fs::read_dir(directory).expect("list") {
				let path = entry.expect("entry").path();
				if path.is_dir() {
					collect(&path, into);
				} else if path.extension().is_none_or(|extension| extension != "lock") {
					let bytes = fs::read(&path).expect("read");
					into.push((path, bytes));
				}
			}
		}
		let mut files = Vec::new();
		collect(self.dir.path(), &mut files);
		files.sort();
		files
	}

	fn record_line(&self) -> String {
		let text = fs::read_to_string(self.path("retention")).expect("record");
		text.lines().next().expect("first line").to_owned()
	}

	fn events(&self) -> Vec<QuarantineLine> {
		self
			.files()
			.quarantine_file()
			.read()
			.expect("quarantine file")
			.map_or_else(Vec::new, |lines| lines.events)
	}

	fn break_journal(&self) -> Vec<u8> {
		let sound = fs::read(self.path("oms")).expect("journal");
		let mut broken = sound.clone();
		broken.extend_from_slice(b"not a frame\n\n");
		fs::write(self.path("oms"), broken).expect("damage");
		sound
	}

	fn mend(&self, sound: &[u8]) {
		fs::write(self.path("oms"), sound).expect("restore");
	}
}

fn refuse(_: &Dir, _: &Path) -> io::Result<()> {
	Err(io::ErrorKind::PermissionDenied.into())
}

#[cfg(not(unix))]
#[test]
fn unsupported_traversal_fails_closed_and_remains_reported() {
	let run = Stored::new();
	let before = run.bytes();
	let error = open_runs(&run.dir.path().join("missing"))
		.err()
		.expect("unsupported");
	assert_eq!(error.kind(), io::ErrorKind::Unsupported);
	for _ in 0..2 {
		let reports = run.pass(run.limit);
		assert!(
			matches!(&reports[..], [RunReport { finding: Finding::Failed(CleanupError::Io(error)), .. }] if error.kind() == io::ErrorKind::Unsupported)
		);
		assert_eq!(run.bytes(), before);
	}
	assert!(
		matches!(run.at(run.limit).release_held(run.run, run.limit), Err(CleanupError::Io(error)) if error.kind() == io::ErrorKind::Unsupported)
	);
}

#[test]
fn expired_contents_are_deleted_at_the_exact_limit() {
	let run = Stored::new();
	let before = run.bytes();
	assert!(run.pass(run.limit - 1).is_empty(), "one millisecond earlier nothing is reported");
	assert_eq!(run.bytes(), before, "and nothing is removed");

	let reports = run.pass(run.limit);
	assert!(matches!(reports[..], [RunReport {
		delay_ms: 0,
		left: 0,
		finding: Finding::Released { objects: 2, bytes: 20 },
		..
	}]));
	assert_eq!(run.objects(), 0);
	assert!(run.path("oms").exists() && run.path("retention").exists(), "the records stay");

	let after = run.bytes();
	assert!(run.pass(run.limit + 1).is_empty(), "a later pass has nothing to say");
	assert_eq!(run.bytes(), after, "and the record does not grow");
}

#[test]
fn late_collection_pass_releases_and_reports() {
	let run = Stored::new();
	let reports = run.pass(run.limit + 3 * DAY_MS);
	assert_eq!(reports[0].delay_ms, 3 * DAY_MS);
	assert!(!reports[0].is_violation(), "a removal that came late is no violation");
}

#[test]
fn an_expired_reference_and_a_deleted_object_are_two_facts() {
	let run = Stored::new();
	let cleaner = Cleaner { remove: refuse, ..run.at(run.limit + 5) };
	for pass in 0..2 {
		let reports = cleaner.pass().expect("pass");
		assert!(matches!(reports[0].finding, Finding::Pending { .. }), "pass {pass}");
		assert!(reports[0].is_violation(), "every pass reports what is left");
	}
	let facts = run.files().facts().expect("facts");
	let [RetentionLine::Released { reference_expired_ms, objects, .. }] = &facts.lines[..] else {
		panic!("one line for two equal passes: {:?}", facts.lines);
	};
	assert_eq!(*reference_expired_ms, run.limit, "the reference expired at the limit");
	assert!(
		objects
			.iter()
			.all(|line| matches!(line.object, ObjectState::Pending { .. }))
	);
	assert_eq!(run.objects(), 2, "and the objects are still there");

	run.pass(run.limit + 9);
	let facts = run.files().facts().expect("facts");
	let Some(RetentionLine::Released { reference_expired_ms, objects, .. }) = facts.lines.last()
	else {
		panic!("a release line");
	};
	assert_eq!(*reference_expired_ms, run.limit);
	assert!(
		objects
			.iter()
			.all(|line| line.object == ObjectState::Deleted { at_ms: run.limit + 9 })
	);
}

/// A clock that is behind the journal, or that cannot be read, does not show
/// that the limit has not passed.
#[test]
fn clock_behind_the_journal_counts_as_expired() {
	let run = Stored::new();
	// A period of one millisecond is over before the next entry is written.
	let short = tempfile::tempdir().expect("runs");
	let id = Ulid::generate();
	let path = short.path().join(format!("{id}.oms"));
	let mut log = RunLog::create_private(&path, start(id)).expect("journal");
	let anchor = log.append(&dispatch()).expect("dispatch");
	let from = RetentionStart::Dispatch(anchor);
	RetentionRecord::create(short.path(), id, anchor, from, Duration::from_millis(1))
		.expect("record");
	std::thread::sleep(Duration::from_millis(5));
	log.append(&dispatch()).expect("later entry");
	drop(log);
	crate::blob::BlobStore::open_private(short.path().join(format!("{id}.blobs")))
		.expect("store")
		.put(b"sealed")
		.expect("put");
	for clock in [Some(0), None] {
		let cleaner = Cleaner { remove: refuse, ..Cleaner::new(short.path(), clock) };
		assert!(cleaner.pass().expect("pass")[0].is_violation(), "{clock:?}");
	}
	// Control: the same clock leaves a run alone whose limit is later than its
	// last entry.
	assert!(run.pass(0).is_empty());
}

#[test]
fn a_run_in_flight_is_left_to_its_host() {
	let run = Stored::new();
	let lock = run.files().lock().expect("lock");
	assert!(run.pass(run.limit).is_empty());
	for action in [Action::Repair, Action::Purge, Action::Shorten { days: 1 }] {
		for apply in [true, false] {
			let refused = run.at(run.limit - 1).act(run.run, action, apply);
			assert!(matches!(refused, Err(CleanupError::InFlight)), "{action:?} {apply}");
		}
	}
	assert_eq!(run.objects(), 2);
	drop(lock);
	assert_eq!(run.pass(run.limit).len(), 1, "control: without the lock the pass releases it");
}

#[test]
fn unreadable_journal_quarantines_its_evidence() {
	for cause in Damage::iter() {
		let run = Stored::new();
		let journal = run.path("oms");
		match cause {
			Damage::Missing => fs::remove_file(&journal).expect("remove"),
			Damage::Unreadable => {
				fs::remove_file(&journal).expect("remove");
				fs::create_dir(&journal).expect("a directory cannot be read as a journal");
			},
			Damage::Undecodable => drop(run.break_journal()),
			Damage::NoRunStart => fs::write(&journal, b"").expect("empty"),
			Damage::OtherRun | Damage::OtherAnchor => {
				let id = if cause == Damage::OtherRun {
					Ulid::generate()
				} else {
					run.run
				};
				fs::remove_file(&journal).expect("remove");
				let mut log = RunLog::create_private(&journal, start(id)).expect("journal");
				log.append(&dispatch()).expect("dispatch");
			},
			// Its own tests cover every place of a link.
			Damage::LinkedStore => continue,
		}
		let before = run.bytes();
		for now in [run.limit - 1, run.limit + DAY_MS] {
			let reports = run.pass(now);
			assert!(
				matches!(reports[..], [RunReport {
					finding: Finding::Quarantined { cause: Some(found), unsaved: None },
					..
				}] if found == cause),
				"{cause}: {reports:?}"
			);
			assert_eq!(reports[0].is_violation(), now >= run.limit, "{cause}");
		}
		assert!(
			matches!(run.events()[..], [QuarantineLine::Quarantined { limit_ms, .. }]
				if limit_ms == run.limit),
			"{cause}: one line with the original limit"
		);
		let mut after = run.bytes();
		after.retain(|(path, _)| path.extension().is_none_or(|e| e != QUARANTINE_EXTENSION));
		assert_eq!(after, before, "{cause}: every other file is as it was");
	}

	// Control: a torn tail is no damage.
	let run = Stored::new();
	let mut torn = fs::read(run.path("oms")).expect("journal");
	torn.extend_from_slice(b"id: half a fr");
	fs::write(run.path("oms"), &torn).expect("tear");
	assert!(matches!(run.pass(run.limit)[0].finding, Finding::Released { .. }));
	assert!(!run.path(QUARANTINE_EXTENSION).exists());
	assert_eq!(fs::read(run.path("oms")).expect("journal"), torn, "and the pass does not cut it");
}

#[test]
fn a_quarantine_that_cannot_be_written_still_holds() {
	let run = Stored::new();
	run.break_journal();
	fs::create_dir(run.path(QUARANTINE_EXTENSION)).expect("block the file");
	let reports = run.pass(run.limit);
	assert!(!matches!(reports[0].finding, Finding::Released { .. }), "{reports:?}");
	assert!(reports[0].is_violation());
	assert_eq!(run.objects(), 2);
}

#[test]
fn limit_without_a_valid_record_is_the_run_id() {
	let run = Stored::new();
	fs::write(run.path("retention"), b"damaged\n").expect("damage");
	let limit = run.run.timestamp_ms() + 30 * DAY_MS;
	assert!(run.pass(limit - 1).iter().all(|report| !report.expired));
	assert_eq!(run.objects(), 2);
	let reports = run.pass(limit);
	assert_eq!(
		reports.last().expect("report").limit,
		Some(ReleaseLimit { at_ms: limit, source: LimitSource::RunId })
	);
	assert_eq!(run.objects(), 0);
	assert_eq!(fs::read(run.path("retention")).expect("record"), b"damaged\n", "never replaced");
}

#[test]
fn repair_keeps_the_original_limit() {
	let run = Stored::new();
	let sound = run.break_journal();
	let record = run.record_line();
	run.pass(run.limit - DAY_MS);
	let repair = |now| run.at(now).act(run.run, Action::Repair, true);

	let before = run.bytes();
	let refused = repair(run.limit - DAY_MS);
	assert!(matches!(refused, Err(CleanupError::StillDamaged(Damage::Undecodable))));
	assert_eq!(run.bytes(), before, "a repair that fails changes nothing");

	run.mend(&sound);
	assert!(
		matches!(run.pass(run.limit - DAY_MS)[0].finding, Finding::Quarantined { .. }),
		"only a person ends the quarantine"
	);
	let report = repair(run.limit - DAY_MS).expect("repair before the limit");
	assert_eq!((report.limit.at_ms, report.limit_after_ms), (run.limit, run.limit));
	assert_eq!(run.objects(), 2, "nothing goes before the limit");
	assert!(matches!(run.events()[..], [_, QuarantineLine::Repaired { complete: false, .. }]));
	assert!(run.pass(run.limit - 1).is_empty());

	// Damaged again: the original limit, and a purge is possible.
	run.break_journal();
	run.pass(run.limit - 1);
	assert!(matches!(run.events()[..], [_, _, QuarantineLine::Quarantined { limit_ms, .. }]
		if limit_ms == run.limit));

	// Repaired after the limit: the evidence goes in the same command.
	run.mend(&sound);
	let report = repair(run.limit + 3 * DAY_MS).expect("repair after the limit");
	assert_eq!((report.objects, report.left), (2, 0));
	assert_eq!(run.objects(), 0);
	assert_eq!(run.record_line(), record, "the six values are as they were");
	assert_eq!(fs::read(run.path("oms")).expect("journal"), sound, "and so is the journal");
	assert!(matches!(repair(run.limit), Err(CleanupError::NotQuarantined)));
}

#[test]
fn purge_is_explicit_and_leaves_the_records() {
	let run = Stored::new();
	let sound = run.break_journal();
	let record = run.record_line();
	let broken = fs::read(run.path("oms")).expect("journal");
	run.pass(run.limit - DAY_MS);
	let now = run.limit - DAY_MS;

	run.mend(&sound);
	let refused = run.at(now).act(run.run, Action::Purge, true);
	assert!(matches!(refused, Err(CleanupError::RepairInstead)), "the evidence can be saved");
	fs::write(run.path("oms"), &broken).expect("damage");

	let before = run.bytes();
	let dry = run
		.at(now)
		.act(run.run, Action::Purge, false)
		.expect("dry run");
	assert_eq!((dry.objects, dry.bytes), (2, 20));
	assert_eq!(run.bytes(), before, "a dry run changes no byte");

	let stopped = Cleaner { remove: refuse, ..run.at(now) };
	assert_eq!(
		stopped
			.act(run.run, Action::Purge, true)
			.expect("stopped")
			.left,
		2
	);
	assert_eq!(run.events().len(), 1, "an interrupted purge leaves the run quarantined");

	let report = run
		.at(now)
		.act(run.run, Action::Purge, true)
		.expect("purge");
	assert_eq!((report.objects, report.left), (2, 0));
	assert_eq!(run.objects(), 0);
	assert!(matches!(run.events()[..], [_, QuarantineLine::Purged { objects: 2, bytes: 20, .. }]));
	assert_eq!(run.record_line(), record);
	assert_eq!(fs::read(run.path("oms")).expect("journal"), broken);
	assert!(run.pass(run.limit + 1).is_empty(), "a purged run is no longer reported");
	assert_eq!(run.events().len(), 2, "and nothing follows the purge");
	assert!(matches!(run.at(now).act(run.run, Action::Purge, true), Err(CleanupError::Purged)));
}

#[test]
fn unsupported_journal_is_left_untouched() {
	type Edit = fn(&Stored);
	fn append(run: &Stored, bytes: &[u8]) {
		let mut journal = fs::read(run.path("oms")).expect("journal");
		journal.extend_from_slice(bytes);
		fs::write(run.path("oms"), journal).expect("write");
	}
	/// The last frame of the journal again, with a kind of a newer build.
	fn newer(run: &Stored) -> Vec<u8> {
		let journal = fs::read_to_string(run.path("oms")).expect("journal");
		let frame = journal.trim_end().rsplit("\n\n").next().expect("frame");
		assert!(frame.contains("adw.phase.dispatch@1"), "{frame}");
		format!("{}\n\n", frame.replace("adw.phase.dispatch@1", "adw.phase.dispatch@2")).into_bytes()
	}
	let cases: [(&str, Edit); 6] = [
		("a newer kind", |run| append(run, &newer(run))),
		("a newer genesis", |run| {
			let journal = fs::read_to_string(run.path("oms")).expect("journal");
			let version = crate::data::GENESIS_VERSION;
			let edited = journal.replacen(
				&format!("\"version\":{version}"),
				&format!("\"version\":{}", version + 1),
				1,
			);
			assert_ne!(edited, journal);
			fs::write(run.path("oms"), edited).expect("write");
		}),
		("a newer kind behind a damaged frame", |run| {
			let newer = newer(run);
			append(run, b"not a frame\n\n");
			append(run, &newer);
		}),
		("a torn tail behind a newer kind", |run| {
			append(run, &newer(run));
			append(run, b"id: half");
		}),
		("a newer record", |run| {
			fs::write(run.path("retention"), b"{\"version\":2}\n").expect("write");
		}),
		("a newer quarantine file", |run| {
			fs::write(run.path("quarantine"), b"2 x\n").expect("write");
		}),
	];
	for (name, edit) in cases {
		let run = Stored::new();
		edit(&run);
		let before = run.bytes();
		for now in [run.limit - 1, run.limit + 1] {
			let reports = run.pass(now);
			assert!(
				matches!(reports[..], [RunReport { finding: Finding::Unsupported, .. }]),
				"{name}: {reports:?}"
			);
			let known = reports[0].limit.is_some();
			assert_eq!(known, name != "a newer record");
			assert_eq!(reports[0].is_violation(), known && now > run.limit, "{name}");
			for action in [Action::Repair, Action::Purge, Action::Shorten { days: 1 }] {
				let refused = run.at(now).act(run.run, action, true);
				assert!(matches!(refused, Err(CleanupError::Unsupported)), "{name}: {action:?}");
			}
		}
		assert_eq!(run.bytes(), before, "{name}: every file is as it was");
	}
}

#[test]
fn shorten_and_purge_are_explicit_and_audited() {
	let run = Stored::new();
	let record = run.record_line();
	let day_five = run.limit - 25 * DAY_MS;
	let now = day_five - DAY_MS;
	let shorten = |days, apply| run.at(now).act(run.run, Action::Shorten { days }, apply);

	let before = run.bytes();
	assert_eq!(shorten(5, false).expect("dry run").limit_after_ms, day_five);
	assert!(matches!(shorten(30, true), Err(CleanupError::NotEarlier)), "an equal limit");
	assert!(matches!(shorten(31, true), Err(CleanupError::NotEarlier)), "a later limit");
	assert_eq!(run.bytes(), before);

	shorten(5, true).expect("shorten");
	assert_eq!(run.record_line(), record, "the original period stays on record");
	assert!(matches!(run.files().facts().expect("facts").lines[..], [RetentionLine::Shortened {
		operation: Operation::Shorten,
		limit_before_ms,
		limit_after_ms,
		..
	}] if (limit_before_ms, limit_after_ms) == (run.limit, day_five)));
	assert!(matches!(shorten(6, true), Err(CleanupError::NotEarlier)), "never later again");
	let valid = RetentionRecord::read(run.dir.path(), run.run).expect("record");
	let standing = standing(run.dir.path(), &valid).expect("standing");
	assert_eq!(standing, Standing { limit_ms: day_five, authorized: true });
	assert!(run.pass(day_five - 1).is_empty());
	assert_eq!(run.objects(), 2);
	run.pass(day_five);
	assert_eq!(run.objects(), 0);

	// A purge that stops after its line: the next pass goes on.
	let run = Stored::new();
	let stopped = Cleaner { remove: refuse, ..run.at(now) };
	assert_eq!(
		stopped
			.act(run.run, Action::Purge, true)
			.expect("purge")
			.left,
		2
	);
	assert_eq!(run.objects(), 2);
	assert!(matches!(run.pass(now + 1)[0].finding, Finding::Released { objects: 2, .. }));

	// A line that cannot be written changes nothing.
	let run = Stored::new();
	let mut permissions = fs::metadata(run.path("retention"))
		.expect("record")
		.permissions();
	permissions.set_readonly(true);
	fs::set_permissions(run.path("retention"), permissions).expect("read only");
	if fs::OpenOptions::new()
		.append(true)
		.open(run.path("retention"))
		.is_err()
	{
		run.at(now)
			.act(run.run, Action::Purge, true)
			.expect_err("no line");
		assert_eq!(run.objects(), 2);
	}

	// Without a valid record only a purge works, in a file of its own.
	let run = Stored::new();
	fs::write(run.path("retention"), b"damaged\n").expect("damage");
	let refused = run.at(now).act(run.run, Action::Shorten { days: 1 }, true);
	assert!(matches!(refused, Err(CleanupError::NoRecord(_))));
	run.at(now)
		.act(run.run, Action::Purge, true)
		.expect("purge");
	assert!(run.path(PURGED_EXTENSION).exists());
	assert_eq!(run.objects(), 0);
	assert_eq!(fs::read(run.path("retention")).expect("record"), b"damaged\n");
}

#[test]
fn a_line_that_does_not_verify_authorizes_nothing() {
	let run = Stored::new();
	let now = run.limit - 26 * DAY_MS;
	run.at(now)
		.act(run.run, Action::Shorten { days: 5 }, true)
		.expect("shorten");
	let valid = RetentionRecord::read(run.dir.path(), run.run).expect("record");
	let text = fs::read_to_string(run.path("retention")).expect("record");
	let edited = text.replace("\"operation\":\"shorten\"", "\"operation\":\"purge\"");
	assert_ne!(edited, text);
	fs::write(run.path("retention"), edited).expect("edit");
	assert!(
		!standing(run.dir.path(), &valid)
			.expect("standing")
			.authorized
	);
	for _ in 0..2 {
		assert!(matches!(run.pass(now)[0].finding, Finding::DamagedLines { count: 1 }));
	}
	assert_eq!(run.objects(), 2, "the original limit holds for the removal");
}

/// The evidence of a quarantined or purged run cannot be used.
#[test]
fn quarantine_and_purge_end_the_use_of_the_evidence() {
	let run = Stored::new();
	let valid = RetentionRecord::read(run.dir.path(), run.run).expect("record");
	let usable = || {
		standing(run.dir.path(), &valid)
			.expect("standing")
			.authorized
	};
	assert!(usable());
	let sound = run.break_journal();
	run.pass(0);
	assert!(!usable());
	run.mend(&sound);
	run.at(0)
		.act(run.run, Action::Repair, true)
		.expect("repair");
	assert!(usable(), "a repaired run can be read again");
	run.break_journal();
	run.at(0).act(run.run, Action::Purge, true).expect("purge");
	assert!(!usable());
}

/// Where a link can stand in a store, and what it leads to.
#[cfg(unix)]
fn linked(level: &str) -> (Stored, TempDir) {
	let run = Stored::new();
	let target = tempfile::tempdir().expect("target");
	let deep = target.path().join("blobs/ab/cd");
	fs::create_dir_all(&deep).expect("target directories");
	for directory in [target.path(), &target.path().join("blobs"), &deep] {
		fs::write(directory.join("thesis.txt"), b"of the user").expect("file of the user");
	}
	let store = run.path(STORE_EXTENSION);
	let shard = fs::read_dir(store.join("blobs"))
		.expect("shards")
		.next()
		.expect("one shard")
		.expect("shard")
		.path();
	let (link, to) = match level {
		"store" => (store, target.path().to_path_buf()),
		"blobs" => (store.join("blobs"), target.path().to_path_buf()),
		"tmp" => (store.join("tmp"), target.path().to_path_buf()),
		"shard" => (shard, target.path().to_path_buf()),
		"file" => (store.join("blobs/link"), target.path().join("thesis.txt")),
		_ => unreachable!("{level}"),
	};
	if link.is_dir() {
		fs::remove_dir_all(&link).expect("make room");
	}
	std::os::unix::fs::symlink(to, link).expect("link");
	(run, target)
}

#[cfg(unix)]
fn survives(target: &TempDir) -> bool {
	["thesis.txt", "blobs/thesis.txt", "blobs/ab/cd/thesis.txt"]
		.iter()
		.all(|name| fs::read(target.path().join(name)).is_ok_and(|bytes| bytes == b"of the user"))
}

#[cfg(unix)]
const LEVELS: [&str; 5] = ["store", "blobs", "tmp", "shard", "file"];

/// A link in the store is damage: a pass at the limit, the release and the
/// removal of a running host remove nothing, and nothing goes behind the link.
#[cfg(unix)]
#[test]
fn no_removal_follows_a_link_and_a_link_is_damage() {
	for level in LEVELS {
		let (run, target) = linked(level);
		let left = run.objects();
		let reports = run.pass(run.limit);
		assert!(
			matches!(reports[0].finding, Finding::Quarantined {
				cause:   Some(Damage::LinkedStore),
				unsaved: None,
			}),
			"{level}: {reports:?}"
		);
		assert_eq!(run.objects(), left, "{level}: a person has to look first");
		assert!(survives(&target), "{level}");

		let (run, target) = linked(level);
		let left = run.objects();
		let held = run.at(run.limit).release_held(run.run, run.limit);
		assert!(
			matches!(held, Err(CleanupError::StillDamaged(Damage::LinkedStore))),
			"{level}: {held:?}"
		);
		assert_eq!(run.objects(), left, "{level}");
		assert!(survives(&target), "{level}");

		let (run, target) = linked(level);
		let held = run.at(run.limit - 1).remove_held(run.run, 0);
		assert!(
			matches!(held, Err(CleanupError::StillDamaged(Damage::LinkedStore))),
			"{level}: {held:?}"
		);
		assert!(survives(&target), "{level}");
		assert_eq!(run.events().len(), 1, "{level}: the quarantine is recorded");
	}
}

/// The explicit purge removes the link itself and every real object.
#[cfg(unix)]
#[test]
fn a_purge_removes_a_link_and_not_its_target() {
	for level in LEVELS {
		let (run, target) = linked(level);
		let repair = run.at(run.limit - 1).act(run.run, Action::Repair, true);
		assert!(
			matches!(repair, Err(CleanupError::StillDamaged(Damage::LinkedStore))),
			"{level}: {repair:?}"
		);
		let report = run
			.at(run.limit - 1)
			.act(run.run, Action::Purge, true)
			.expect("purge");
		assert_eq!((report.left, run.objects()), (0, 0), "{level}");
		assert!(survives(&target), "{level}");
	}
}

/// The directory of the runs itself can be replaced too.
#[cfg(unix)]
#[test]
fn a_linked_runs_directory_is_not_cleaned() {
	let run = Stored::new();
	let other = tempfile::tempdir().expect("other");
	let link = other.path().join("runs");
	std::os::unix::fs::symlink(run.dir.path(), &link).expect("link");
	let reports = Cleaner::new(&link, Some(run.limit)).pass();
	assert!(
		!matches!(&reports, Ok(reports) if reports
			.iter()
			.any(|report| matches!(report.finding, Finding::Released { .. }))),
		"{reports:?}"
	);
	assert_eq!(run.objects(), 2);
	run.pass(run.limit);
	assert_eq!(run.objects(), 0, "control: under its own name it is");
}

/// The open itself refuses links, not just the metadata check before it.
#[cfg(unix)]
#[test]
fn directory_opens_never_follow_links() {
	let root = tempfile::tempdir().expect("root");
	fs::create_dir(root.path().join("real")).expect("directory");
	std::os::unix::fs::symlink("real", root.path().join("link")).expect("link");
	assert!(open_runs(&root.path().join("link")).is_err());
	let parent = open_runs(root.path()).expect("parent");
	assert!(open_child(&parent, Path::new("link")).is_err());
	assert!(open_child(&parent, Path::new("real")).is_ok(), "control");
}

/// Even a replacement after the inventory and after the directory was opened
/// cannot redirect deletion to another directory.
#[cfg(unix)]
#[test]
fn a_directory_replaced_during_deletion_cannot_redirect_it() {
	use std::cell::RefCell;
	thread_local! {
		static SWAP: RefCell<Option<(PathBuf, PathBuf, PathBuf)>> = const { RefCell::new(None) };
	}
	fn remove(parent: &Dir, name: &Path) -> io::Result<()> {
		SWAP.with(|swap| {
			if let Some((live, moved, target)) = swap.borrow_mut().take() {
				fs::rename(&live, moved)?;
				std::os::unix::fs::symlink(target, live)?;
			}
			parent.remove_file(name)
		})
	}
	let run = Stored::new();
	let blobs = run.path(STORE_EXTENSION).join("blobs");
	let shard = fs::read_dir(&blobs)
		.expect("shards")
		.next()
		.expect("shard")
		.expect("entry")
		.path();
	let leaf = fs::read_dir(&shard)
		.expect("second shard")
		.next()
		.expect("second shard")
		.expect("entry")
		.path();
	let target = tempfile::tempdir().expect("target");
	for entry in fs::read_dir(&leaf).expect("objects") {
		let entry = entry.expect("object");
		fs::write(target.path().join(entry.file_name()), b"the user's file").expect("target file");
	}
	let before = fs::read_dir(target.path()).expect("target").count();
	assert_ne!(before, 0, "a path-based deletion would find a matching name");
	SWAP.with(|swap| {
		*swap.borrow_mut() = Some((leaf.clone(), run.dir.path().join("moved"), target.path().into()));
	});
	let cleaner = Cleaner { remove, ..run.at(run.limit) };
	cleaner.pass().expect("pass");
	assert!(leaf.is_symlink(), "the swap happened");
	let after = fs::read_dir(target.path()).expect("target");
	let mut found = 0;
	for entry in after {
		assert_eq!(fs::read(entry.expect("file").path()).expect("target bytes"), b"the user's file");
		found += 1;
	}
	assert_eq!(found, before);
}

/// A run with nothing left is not looked at again: neither its journal nor its
/// lock.
#[test]
fn a_finished_run_costs_the_next_pass_nothing() {
	let run = Stored::new();
	run.break_journal();
	assert_eq!(
		run.pass(run.limit - 1).len(),
		1,
		"control: a journal of a run with evidence is read"
	);

	let run = Stored::new();
	assert!(matches!(run.pass(run.limit)[0].finding, Finding::Released { .. }));
	run.break_journal();
	let before = run.bytes();
	assert!(run.pass(run.limit + 1).is_empty(), "its journal is not read again");
	assert_eq!(run.bytes(), before);
}

/// A journal past its limit is read once for text of an older omp.
#[test]
fn an_old_journal_is_searched_once() {
	let run = Stored::new();
	let settle = serde_json::from_value(serde_json::json!({
		"phase": "p", "attempt": 1, "status": "rejected", "feedback": "text of a judge",
	}))
	.expect("settle");
	let (mut log, _) = RunLog::open(run.path("oms"), "d").expect("open");
	log.append(&RunRecord::Settle(settle)).expect("append");
	drop(log);
	let legacy = |now| run.at(now).legacy_runs().expect("runs");
	assert_eq!(legacy(run.limit - 1), [], "control: nothing before the limit");
	assert_eq!(legacy(run.limit), [run.run]);
	let len = fs::metadata(run.path("oms")).expect("journal").len();
	fs::write(run.path("oms"), vec![b'x'; usize::try_from(len).expect("length")]).expect("garbage");
	assert_eq!(legacy(run.limit), [run.run], "the answer is known");
	fs::write(run.path("oms"), b"shorter").expect("garbage");
	assert_eq!(legacy(run.limit), [], "control: another length is read again");
}

/// A person's command waits for a lock that a pass holds for a moment.
#[test]
fn an_act_waits_briefly_for_a_held_lock() {
	let run = Stored::new();
	std::thread::scope(|scope| {
		let lock = run.files().lock().expect("lock");
		assert!(matches!(run.files().lock(), Err(CleanupError::InFlight)), "control: it is held");
		scope.spawn(move || {
			std::thread::sleep(Duration::from_millis(200));
			drop(lock);
		});
		let report = run
			.at(run.limit - 1)
			.act(run.run, Action::Purge, true)
			.expect("purge");
		assert_eq!(report.objects, 2);
	});
}
