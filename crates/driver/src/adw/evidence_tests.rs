//! Each protection of the evidence store on its own (ADR 0053 D6-G13 item 11).

use std::{fs, path::Path, sync::Arc, time::Duration};

use omp_ai::auth::{KeyError, KeyId, key::EncryptionKey};
use omp_core::{Hash32, Str, Ulid};
use omp_journal::{
	EntryId,
	evidence::{EvidenceReference, NotStored, TextCheck, TextKind, TextRef, TextState},
	retention::{MAX_RETENTION, RetentionRecord, RetentionStart},
	runlog::{Confinement, PhaseDispatch, RunRecord},
};
use tempfile::{TempDir, tempdir};

use super::{
	evidence::{EvidenceError, EvidenceStore, Resolution, TextPlace},
	key_provider::{KeyProvider, KeyProviderKind},
};

const RUN_MS: u64 = 1_800_000_000_000;
const NOW: u64 = RUN_MS + 10_000;
const TEXT: &str = "rejected: the token sk-very-secret is in the claim";

/// One fixed key, or none.
#[derive(Clone, Copy)]
struct TestKeys(Option<u8>);

impl KeyProvider for TestKeys {
	fn kind(&self) -> KeyProviderKind {
		KeyProviderKind::Headless
	}

	fn active_key(&self) -> Result<EncryptionKey, KeyError> {
		let byte = self.0.ok_or(KeyError::Unavailable)?;
		Ok(EncryptionKey::new(KeyId::new(format!("key-{byte}")), [byte; 32]))
	}

	fn key(&self, id: &KeyId) -> Result<EncryptionKey, KeyError> {
		let key = self.active_key()?;
		if key.id() == id {
			Ok(key)
		} else {
			Err(KeyError::NotFound(id.clone()))
		}
	}
}

fn ulid(millis: u64, tail: u8) -> Ulid {
	let mut bytes = [tail; 16];
	bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
	Ulid::from_bytes(bytes)
}

fn run() -> Ulid {
	ulid(RUN_MS, 1)
}

/// A runs directory whose run has a retention record.
fn runs() -> TempDir {
	let runs = tempdir().expect("runs");
	record(runs.path(), run(), MAX_RETENTION);
	runs
}

fn record(runs: &Path, run: Ulid, period: Duration) -> RetentionRecord {
	let dispatch = EntryId::from(ulid(RUN_MS + 5_000, 2));
	RetentionRecord::create(
		runs,
		run,
		EntryId::from(run),
		RetentionStart::Dispatch(dispatch),
		period,
	)
	.expect("record")
}

fn store(runs: &Path, keys: TestKeys) -> EvidenceStore {
	EvidenceStore::open(runs, run(), Some(Arc::new(keys))).expect("store")
}

fn place() -> TextPlace {
	TextPlace {
		phase:     Str::new_static("build"),
		attempt:   1,
		kind:      TextKind::Feedback,
		criterion: None,
		index:     0,
	}
}

fn dispatch(confinement: Option<Confinement>, programs: &[&'static str]) -> RunRecord {
	RunRecord::Dispatch(PhaseDispatch {
		phase: Str::new_static("build"),
		attempt: 1,
		inputs: Vec::new(),
		executor: Str::new_static("native"),
		posture: Str::default(),
		effects: Vec::new(),
		confinement,
		unconfined_programs: programs.iter().map(|name| Str::new_static(name)).collect(),
		confinement_basis: Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
	})
}

fn confined() -> Vec<RunRecord> {
	vec![dispatch(Some(Confinement::OmpConfined), &[])]
}

fn reference(store: &EvidenceStore, text: TextRef) -> EvidenceReference {
	EvidenceReference::new(run(), Str::new_static("build"), 1, store.record().limit_ms(), text)
}

fn text_of(resolution: Resolution) -> String {
	match resolution {
		Resolution::Text(text) => text.expose().to_owned(),
		other => panic!("no text: {other:?}"),
	}
}

/// Every file below `directory` with its bytes.
fn files(directory: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
	let mut found = Vec::new();
	for entry in fs::read_dir(directory).expect("list") {
		let path = entry.expect("entry").path();
		if path.is_dir() {
			found.extend(files(&path));
		} else {
			let bytes = fs::read(&path).expect("bytes");
			found.push((path, bytes));
		}
	}
	found
}

fn holds(bytes: &[u8], needle: &[u8]) -> bool {
	bytes.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn unchecked_text_is_sealed_and_marked() {
	let runs = runs();
	let store = store(runs.path(), TestKeys(Some(7)));
	let text = store.put(&place(), TEXT, &confined(), NOW).expect("stored");
	assert_eq!(text.check, TextCheck::Unchecked);
	let TextState::Stored { sha256, .. } = text.state else {
		panic!("not stored: {text:?}");
	};

	// Neither a piece of the text nor its hash is on the disk or in the
	// reference that a journal would hold.
	let json = serde_json::to_string(&text).expect("json");
	assert!(json.contains("unchecked"));
	assert!(!json.contains("sk-very-secret"));
	assert!(!json.contains(&Hash32::sum(TEXT).to_string()), "a hash of the text can be guessed");
	let on_disk = files(runs.path());
	assert!(
		on_disk
			.iter()
			.any(|(_, bytes)| Hash32::sum(bytes) == sha256),
		"the sealed bytes"
	);
	for (path, bytes) in &on_disk {
		assert!(!holds(bytes, b"sk-very-secret"), "plain text in {}", path.display());
		assert!(
			!path
				.to_string_lossy()
				.contains(&Hash32::sum(TEXT).to_string())
		);
	}

	let resolved = store
		.resolve(&reference(&store, text), NOW)
		.expect("resolve");
	assert!(!format!("{resolved:?}").contains("sk-very-secret"), "a log line would show it");
	let Resolution::Text(resolved) = resolved else {
		panic!("no text");
	};
	assert_eq!(resolved.check(), TextCheck::Unchecked);
	assert_eq!(resolved.expose(), TEXT, "the control: the holder of the key reads it");
	assert!(holds(TEXT.as_bytes(), b"sk-very-secret"), "the search finds what is there");
}

/// A record names a text only after its file is synchronized, and the file is
/// one that only the owner can open.
#[cfg(unix)]
#[test]
fn the_store_is_private_to_the_user() {
	use std::os::unix::fs::PermissionsExt as _;

	let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
	let runs = runs();
	let store = store(runs.path(), TestKeys(Some(7)));
	let text = store.put(&place(), TEXT, &confined(), NOW).expect("stored");
	let root = runs.path().join(format!("{}.blobs", run()));
	for directory in [root.clone(), root.join("blobs"), root.join("tmp")] {
		assert_eq!(mode(&directory), 0o700, "{}", directory.display());
	}
	for (path, _) in files(&root.join("blobs")) {
		assert_eq!(mode(&path), 0o600, "{}", path.display());
	}

	// A directory that others can enter stops the next put, before it writes.
	fs::set_permissions(root.join("blobs"), fs::Permissions::from_mode(0o755)).expect("open up");
	let before = files(&root).len();
	let error = store
		.put(&place(), "second", &confined(), NOW)
		.expect_err("exposed");
	assert!(matches!(error, EvidenceError::Exposed { .. }), "{error}");
	assert_eq!(error.cause(), NotStored::PutFailed);
	assert_eq!(files(&root).len(), before);

	fs::set_permissions(root.join("blobs"), fs::Permissions::from_mode(0o700)).expect("close");
	store
		.put(&place(), "second", &confined(), NOW)
		.expect("the control: a private store takes it");
	assert_eq!(
		text_of(
			store
				.resolve(&reference(&store, text), NOW)
				.expect("resolve")
		),
		TEXT
	);
}

#[test]
fn retention_record_is_written_before_the_first_evidence() {
	let runs = tempdir().expect("runs");
	let open = || EvidenceStore::open(runs.path(), run(), Some(Arc::new(TestKeys(Some(7)))));
	let error = open().err().expect("no record, no store");
	assert_eq!(error.cause(), NotStored::NoRetentionRecord);
	assert!(files(runs.path()).is_empty());

	fs::write(RetentionRecord::path(runs.path(), run()), "{}\n").expect("no record either");
	assert_eq!(open().err().expect("damaged").cause(), NotStored::NoRetentionRecord);
	fs::remove_file(RetentionRecord::path(runs.path(), run())).expect("remove");

	record(runs.path(), run(), MAX_RETENTION);
	open()
		.expect("the control: with a record there is one")
		.put(&place(), TEXT, &confined(), NOW)
		.expect("stored");
}

/// Each protection missing on its own, and nothing on the disk afterwards.
#[test]
fn missing_protection_stores_no_text() {
	let runs = runs();
	let before = files(runs.path()).len();
	let refused = |keys, records: &[RunRecord], now| {
		let error = store(runs.path(), keys)
			.put(&place(), TEXT, records, now)
			.expect_err("a protection is missing");
		assert_eq!(files(runs.path()).len(), before, "something was written");
		error.cause()
	};
	let key = TestKeys(Some(7));
	let limit = store(runs.path(), key).record().limit_ms();
	assert_eq!(refused(TestKeys(None), &confined(), NOW), NotStored::NoKey);
	assert_eq!(refused(key, &confined(), limit), NotStored::Expired);

	let ok = dispatch(Some(Confinement::OmpConfined), &[]);
	for open in [
		dispatch(None, &[]),
		dispatch(Some(Confinement::Unconfined), &[]),
		dispatch(Some(Confinement::UnverifiedExternal), &[]),
		dispatch(Some(Confinement::IndependentlyConfined), &[]),
		dispatch(Some(Confinement::PartlyConfined), &["MCP server files"]),
		dispatch(Some(Confinement::PartlyConfined), &[]),
	] {
		// One such dispatch counts for the whole run, also when a later one was
		// confined.
		let records = [open.clone(), ok.clone()];
		assert_eq!(refused(key, &records, NOW), NotStored::NotConfined, "{open:?}");
	}

	store(runs.path(), key)
		.put(&place(), TEXT, &[ok.clone(), ok], limit - 1)
		.expect("the control: with every protection it is stored");
}

/// A provider of another kind that holds the very same keys.
struct OtherKind(TestKeys);

impl KeyProvider for OtherKind {
	fn kind(&self) -> KeyProviderKind {
		KeyProviderKind::WindowsDpapiUser
	}

	fn active_key(&self) -> Result<EncryptionKey, KeyError> {
		self.0.active_key()
	}

	fn key(&self, id: &KeyId) -> Result<EncryptionKey, KeyError> {
		self.0.key(id)
	}
}

#[test]
fn evidence_key_comes_only_from_an_approved_provider() {
	let runs = runs();
	let open = |keys| EvidenceStore::open(runs.path(), run(), keys).expect("store");
	let before = files(runs.path()).len();
	let error = open(None)
		.put(&place(), TEXT, &confined(), NOW)
		.expect_err("no provider");
	assert_eq!(error.cause(), NotStored::NoKey);
	assert_eq!(files(runs.path()).len(), before);

	let store = store(runs.path(), TestKeys(Some(7)));
	let text = store.put(&place(), TEXT, &confined(), NOW).expect("stored");
	let good = reference(&store, text);
	let key = [7_u8; 32];
	for (path, bytes) in files(runs.path()) {
		let forms = [
			key.to_vec(),
			omp_core::hex::encode_n(&key).as_str().as_bytes().to_vec(),
			omp_core::base64::encode(&key).to_string().into_bytes(),
		];
		assert!(!forms.iter().any(|form| holds(&bytes, form)), "the key is in {}", path.display());
	}

	// The sealed bytes name their provider, so another one does not answer.
	let other: Arc<dyn KeyProvider> = Arc::new(OtherKind(TestKeys(Some(7))));
	for keys in [None, Some(other)] {
		let answer = open(keys).resolve(&good, NOW);
		assert!(matches!(answer, Ok(Resolution::Locked(_))), "{answer:?}");
	}
	assert_eq!(text_of(store.resolve(&good, NOW).expect("the control")), TEXT);
}

#[test]
fn text_references_expire_with_the_run() {
	let runs = runs();
	let store = store(runs.path(), TestKeys(Some(7)));
	let text = store.put(&place(), TEXT, &confined(), NOW).expect("stored");
	let mut reference = reference(&store, text);
	let limit = store.record().limit_ms();

	assert_eq!(text_of(store.resolve(&reference, limit - 1).expect("resolve")), TEXT);
	assert!(
		matches!(store.resolve(&reference, limit), Ok(Resolution::Expired { at_ms }) if at_ms == limit),
		"the bytes are still there, and the reference has expired"
	);

	// A reference cannot claim more time than the record gives, and an earlier
	// limit of its own holds.
	reference.limit_ms = u64::MAX;
	assert!(matches!(store.resolve(&reference, limit), Ok(Resolution::Expired { .. })));
	reference.limit_ms = NOW;
	assert!(matches!(store.resolve(&reference, NOW), Ok(Resolution::Expired { at_ms: NOW })));
}

/// A quarantined run stores nothing and gives nothing back, before its limit
/// too.
#[test]
fn a_quarantine_reaches_the_store() {
	use omp_journal::cleanup::Cleaner;

	let runs = runs();
	let keys = TestKeys(Some(7));
	let sound = store(runs.path(), keys);
	let text = sound.put(&place(), TEXT, &confined(), NOW).expect("stored");
	let reference = reference(&sound, text);
	assert_eq!(text_of(sound.resolve(&reference, NOW).expect("the control")), TEXT);

	// The run has no journal, so the pass quarantines it.
	Cleaner::new(runs.path(), Some(NOW)).pass().expect("pass");
	let quarantined = store(runs.path(), keys);
	let refused = quarantined.put(&place(), TEXT, &confined(), NOW);
	assert!(matches!(refused, Err(EvidenceError::Expired)), "{refused:?}");
	assert!(matches!(quarantined.resolve(&reference, NOW), Ok(Resolution::Expired { .. })));
}

/// The seal covers the place: the same sealed bytes under another reference,
/// another run or another limit do not open.
#[test]
fn a_text_that_is_moved_does_not_open() {
	let runs = runs();
	let store = store(runs.path(), TestKeys(Some(7)));
	let text = store.put(&place(), TEXT, &confined(), NOW).expect("stored");
	let good = reference(&store, text);
	let moved = |change: &dyn Fn(&mut EvidenceReference)| {
		let mut reference = good.clone();
		change(&mut reference);
		matches!(store.resolve(&reference, NOW), Ok(Resolution::Damaged))
	};
	assert!(moved(&|reference| reference.phase = Str::new_static("review")));
	assert!(moved(&|reference| reference.attempt = 2));
	assert!(moved(&|reference| reference.text.kind = TextKind::Detail));
	assert!(moved(&|reference| reference.text.criterion = Some(0)));
	assert!(moved(&|reference| reference.text.index = 1));
	assert!(moved(&|reference| reference.text.check = TextCheck::Passed), "nothing checked it");
	assert_eq!(text_of(store.resolve(&good, NOW).expect("the control")), TEXT);

	// The whole store under another run, whose record has the same dispatch.
	let other = ulid(RUN_MS, 9);
	record(runs.path(), other, MAX_RETENTION);
	let root = |run: Ulid| runs.path().join(format!("{run}.blobs"));
	fs::rename(root(run()), root(other)).expect("move the store");
	let foreign =
		EvidenceStore::open(runs.path(), other, Some(Arc::new(TestKeys(Some(7))))).expect("open");
	assert!(matches!(foreign.resolve(&good, NOW), Err(EvidenceError::OtherRun)));
	let mut claimed = good.clone();
	claimed.run = Str::new(other.to_string());
	assert!(matches!(foreign.resolve(&claimed, NOW), Ok(Resolution::Damaged)));
	assert!(matches!(store.resolve(&good, NOW), Ok(Resolution::Missing)));
	fs::rename(root(other), root(run())).expect("move it back");

	// A record that was replaced by one with another period.
	fs::remove_file(RetentionRecord::path(runs.path(), run())).expect("remove");
	record(runs.path(), run(), MAX_RETENTION - Duration::from_secs(1));
	let shorter =
		EvidenceStore::open(runs.path(), run(), Some(Arc::new(TestKeys(Some(7))))).expect("open");
	assert!(matches!(shorter.resolve(&good, NOW), Ok(Resolution::Damaged)));
}

/// Two criteria that the phase does not declare, each with one reference: their
/// texts have different places, so neither opens as the other.
#[test]
fn texts_of_two_undeclared_criteria_stay_apart() {
	let runs = runs();
	let store = store(runs.path(), TestKeys(Some(7)));
	let put = |criterion, text| {
		let place = TextPlace { kind: TextKind::Reference, criterion: Some(criterion), ..place() };
		let text = store.put(&place, text, &confined(), NOW).expect("stored");
		reference(&store, text)
	};
	let (first, second) = (put(0, "ref1"), put(1, "ref2"));
	let mut swapped = first.clone();
	swapped.text.state = second.text.state;
	assert!(matches!(store.resolve(&swapped, NOW), Ok(Resolution::Damaged)));
	assert_eq!(text_of(store.resolve(&first, NOW).expect("first")), "ref1");
	assert_eq!(text_of(store.resolve(&second, NOW).expect("second")), "ref2");
}

/// Every way to have no text has its own answer, and none gives other bytes.
#[test]
fn a_reference_resolves_to_its_text_or_says_why_not() {
	let runs = runs();
	let stored = store(runs.path(), TestKeys(Some(7)));
	let text = stored
		.put(&place(), TEXT, &confined(), NOW)
		.expect("stored");
	let good = reference(&stored, text.clone());

	for keys in [TestKeys(None), TestKeys(Some(8))] {
		let answer = store(runs.path(), keys).resolve(&good, NOW);
		assert!(matches!(answer, Ok(Resolution::Locked(_))), "{answer:?}");
	}

	let not_stored = reference(&stored, place().not_stored(NotStored::NoKey));
	let answer = stored.resolve(&not_stored, NOW);
	assert!(matches!(answer, Ok(Resolution::NotStored(NotStored::NoKey))), "{answer:?}");

	let TextState::Stored { sha256, .. } = text.state else {
		panic!("not stored");
	};
	let (path, bytes) = files(&runs.path().join(format!("{}.blobs", run())))
		.into_iter()
		.find(|(_, bytes)| Hash32::sum(bytes) == sha256)
		.expect("the sealed file");
	let mut flipped = bytes.clone();
	*flipped.last_mut().expect("bytes") ^= 1;
	for damaged in [flipped.as_slice(), &bytes[1..], b"", TEXT.as_bytes()] {
		fs::write(&path, damaged).expect("damage");
		let answer = stored.resolve(&good, NOW);
		assert!(matches!(answer, Ok(Resolution::Damaged)), "{answer:?}");
	}
	fs::write(&path, &bytes).expect("restore");
	assert_eq!(text_of(stored.resolve(&good, NOW).expect("the control")), TEXT);

	fs::remove_file(&path).expect("remove");
	assert!(matches!(stored.resolve(&good, NOW), Ok(Resolution::Missing)));
}
