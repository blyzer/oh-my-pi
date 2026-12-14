//! ADR 0078 mixed-version evidence, run on the new tree (test/adr0078-mixed-version).
//!
//! The fixtures under tests/fixtures/mixed are files written by the PRE-S1 tree
//! (commit 98b29b390b, schema 4, production refresh owner "omp-auth-refresh") and
//! are read here by the new code. The lease handoff runs across OS processes:
//! each child is this test binary run with --exact mixed_child.
//!
//! Log lines start with NEW, HEXN4 or HEX5. HEXN4 and HEX5 carry the bytes of
//! the files this run writes, so the fixtures for the old-binary run can be
//! rebuilt from the BuildBuddy log.

use std::{
	env, fs,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::Arc,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use omp_ai::{
	AccountId,
	auth::{
		key::{HeadlessKeySource, KeyId},
		store::{CredentialStore, LeaseOutcome, StoreError, StoreOptions},
	},
};
use omp_core::Ulid;
use rusqlite::Connection;

const KEY: [u8; 32] = [7; 32];
const ROLE: &str = "OMP_MIXED_ROLE";
const DIR: &str = "OMP_MIXED_DIR";
const NOW_MS: &str = "OMP_MIXED_NOW_MS";
const ACCOUNT: &str = "anthropic:mixed-version";
const OLD_OWNER: &str = "omp-auth-refresh";
/// Fifty years: a fixture lease must stay held whatever the wall clock reads.
const LONG_TTL: Duration = Duration::from_secs(50 * 365 * 24 * 3_600);
const DUMP_CHUNK: usize = 48;

fn keys() -> Arc<HeadlessKeySource> {
	Arc::new(HeadlessKeySource::new(KeyId::new("key"), KEY))
}

fn fixture(name: &str) -> PathBuf {
	Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mixed").join(name)
}

fn copy_fixture(dir: &Path, name: &str) -> PathBuf {
	let path = dir.join("credentials.sqlite");
	fs::copy(fixture(name), &path).expect("copy the fixture");
	path
}

fn raw(path: &Path) -> Connection {
	Connection::open(path).expect("raw database")
}

fn user_version(path: &Path) -> u32 {
	raw(path)
		.pragma_query_value(None, "user_version", |row| row.get(0))
		.expect("user_version")
}

fn table_exists(path: &Path, name: &str) -> bool {
	raw(path)
		.query_row(
			"SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
			[name],
			|row| row.get::<_, i64>(0),
		)
		.expect("sqlite_master")
		== 1
}

/// (kind, owner, epoch, expires_at_ms) of the single lease row.
fn lease_row(path: &Path) -> (String, String, u64, u64) {
	raw(path)
		.query_row("SELECT kind, owner, epoch, expires_at_ms FROM leases LIMIT 1", [], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, u64>(2)?,
				row.get::<_, u64>(3)?,
			))
		})
		.expect("the lease row")
}

/// Folds the WAL into the main file, so the file alone is the whole database.
fn fold(path: &Path) {
	raw(path)
		.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
		.expect("fold the WAL");
}

fn hex(bytes: &[u8]) -> String {
	bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn dump(path: &Path, tag: &str) {
	fold(path);
	let bytes = fs::read(path).expect("database file");
	println!("NEW {tag}_bytes={}", bytes.len());
	for chunk in bytes.chunks(DUMP_CHUNK) {
		println!("{tag} {}", hex(chunk));
	}
	println!("{tag}_END");
}


/// Child entry point. It does nothing unless the parent set the role.
#[test]
fn mixed_child() {
	let Ok(_) = env::var(ROLE) else {
		return;
	};
	let dir = PathBuf::from(env::var_os(DIR).expect("scenario directory"));
	let path = dir.join("credentials.sqlite");
	let store = CredentialStore::open(&path, keys()).expect("new code opens the file, flag off");
	let (kind, _, _, _) = lease_row(&path);
	let owner = format!("{}-{}", std::process::id(), Ulid::generate());
	let now = match env::var(NOW_MS) {
		Ok(ms) => UNIX_EPOCH + Duration::from_millis(ms.parse().expect("milliseconds")),
		Err(_) => SystemTime::now(),
	};
	match store
		.try_acquire_lease(&AccountId::new(ACCOUNT), &kind, &owner, now, LONG_TTL)
		.expect("lease call")
	{
		LeaseOutcome::Held { owner: holder, epoch, expires_at_ms } => println!(
			"NEW child owner={owner} outcome=Held holder={holder} epoch={epoch} expires_at_ms={expires_at_ms}"
		),
		LeaseOutcome::Acquired(_) => println!("NEW child owner={owner} outcome=Acquired"),
	}
}

/// Runs one child process against the scenario directory and returns its outcome line.
fn spawn_child(dir: &Path, now_ms: Option<u64>) -> String {
	let mut command = Command::new(env::current_exe().expect("test binary"));
	command
		.args(["--exact", "mixed_child", "--nocapture", "--test-threads=1"])
		.env(ROLE, "1")
		.env(DIR, dir)
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	if let Some(ms) = now_ms {
		command.env(NOW_MS, ms.to_string());
	}
	let output = command.output().expect("spawn the child process");
	let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
	assert!(
		output.status.success(),
		"child failed:\n{stdout}{}",
		String::from_utf8_lossy(&output.stderr)
	);
	// libtest prints "test mixed_child ... " without a newline before the test's own
	// output, so the child's line can begin mid-line.
	stdout
		.lines()
		.find_map(|line| line.find("NEW child ").map(|at| line[at..].to_owned()))
		.expect("the child reports its outcome")
}

/// Claim 1, half one: the new code opens a pre-S1 file with the flag off and
/// leaves it at schema 4, with the old lease and credential intact.
#[test]
fn pre_s1_file_opens_flag_off_at_schema_four() {
	let dir = tempfile::tempdir().expect("temporary directory");
	let path = copy_fixture(dir.path(), "old-schema4.sqlite");
	{
		let store = CredentialStore::open(&path, keys()).expect("open the pre-S1 file");
		let metadata = store
			.metadata(&AccountId::new(ACCOUNT))
			.expect("metadata")
			.expect("the account is stored");
		assert_eq!(metadata.generation, 1);
		assert_eq!(store.list_metadata().expect("list").len(), 1);
	}
	assert_eq!(user_version(&path), 4);
	assert!(!table_exists(&path, "refresh_send_markers"));
	let (kind, owner, epoch, _) = lease_row(&path);
	assert_eq!(owner, OLD_OWNER);
	println!("NEW flag_off user_version=4 lease_kind={kind} lease_owner={owner} epoch={epoch}");
}

/// Claim 1, half two: with the flag on, the new code migrates the same file to
/// schema 5. The file it writes is the one an older binary must refuse.
#[test]
fn flag_on_migrates_pre_s1_file_to_schema_five_and_keeps_its_lease() {
	let dir = tempfile::tempdir().expect("temporary directory");
	let path = copy_fixture(dir.path(), "old-schema4.sqlite");
	let before = lease_row(&path);
	{
		let store = CredentialStore::open_with(
			&path,
			keys(),
			StoreOptions { refresh_send_marker: true },
		)
		.expect("the flag-on open migrates");
		assert_eq!(store.list_metadata().expect("list").len(), 1);
	}
	assert_eq!(user_version(&path), 5);
	assert!(table_exists(&path, "refresh_send_markers"));
	assert_eq!(lease_row(&path), before);
	println!("NEW flag_on user_version=5 lease_owner={}", before.1);
	dump(&path, "HEX5");
}

/// Claim 2, real processes: a fresh process sees the pre-S1 lease as held by
/// its owner string, and takes it over only after expiry, in a second process.
/// The file it leaves (flag off, schema 4) is dumped for the old-binary run.
#[test]
fn pre_s1_lease_is_held_for_a_new_process_then_handed_off_between_processes() {
	let dir = tempfile::tempdir().expect("temporary directory");
	let path = copy_fixture(dir.path(), "old-schema4.sqlite");
	let (_, old_owner, old_epoch, expires_ms) = lease_row(&path);
	assert_eq!(old_owner, OLD_OWNER);

	let held = spawn_child(dir.path(), None);
	println!("{held}");
	assert!(held.contains("outcome=Held"), "{held}");
	assert!(held.contains(&format!("holder={OLD_OWNER} ")), "{held}");

	let taken = spawn_child(dir.path(), Some(expires_ms + 1));
	println!("{taken}");
	assert!(taken.contains("outcome=Acquired"), "{taken}");
	let new_owner = taken
		.split(" owner=")
		.nth(1)
		.and_then(|rest| rest.split(' ').next())
		.expect("the child's owner")
		.to_owned();

	let (_, owner, epoch, _) = lease_row(&path);
	assert_eq!(owner, new_owner);
	assert!(epoch > old_epoch, "the takeover must bump the epoch: {old_epoch} -> {epoch}");
	assert_eq!(user_version(&path), 4);
	println!("NEW handoff old_owner={old_owner} old_epoch={old_epoch} new_owner={owner} new_epoch={epoch} user_version=4");
	dump(&path, "HEXN4");
}

/// The refusal text an older binary prints, pinned on the new side.
#[test]
fn newer_schema_error_text_is_pinned() {
	assert_eq!(
		StoreError::NewerSchema { found: 5, supported: 4 }.to_string(),
		"credential store schema 5 is newer than supported schema 4"
	);
}
