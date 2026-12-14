//! ADR 0078 S1 multi-process proof. Separate OS processes that share one
//! credential store make one provider refresh per expiry, and a leader that
//! dies holding the refresh lease hands off to a peer without replaying its
//! token.
//!
//! The provider is a file-backed stub. `provider.txt` holds the one refresh
//! token it accepts and its grant and replay counts, guarded by an exclusive
//! lock file. `stored.txt` is the refresh token the credential side keeps for
//! the next refresh. The SQLite store carries the lease, the published result
//! and the generation, as in production.
//!
//! Each child is this test binary run with `--exact s1_child`; that test does
//! nothing unless `OMP_S1_ROLE` is set.

use std::{
	env, fs,
	io::ErrorKind,
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
	sync::Arc,
	time::{Duration, SystemTime},
};

use omp_ai::{
	AccountId, PrincipalId,
	account::{
		CredentialFreshness, RefreshCoordinator, RefreshPolicy, RefreshRequest, RefreshedCredential,
	},
	auth::{
		key::{HeadlessKeySource, KeyId},
		store::{CredentialOrigin, CredentialStore, OAuthCredentialImport},
	},
};
use omp_core::{SecretString, Ulid};

const KEY: [u8; 32] = [7; 32];
const ROLE: &str = "OMP_S1_ROLE";
const DIR: &str = "OMP_S1_DIR";
/// Exit status of a child that dies while it holds the refresh lease.
const CRASH_STATUS: i32 = 77;
const ACCOUNT: &str = "anthropic:s1-multiprocess";
const PRINCIPAL: &str = "s1-user";
const ONE_HOUR: Duration = Duration::from_secs(3_600);

fn policy() -> RefreshPolicy {
	RefreshPolicy {
		lease_ttl:         Duration::from_millis(300),
		renew_interval:    Duration::from_millis(100),
		max_peer_handoffs: 4,
	}
}

fn fresh_dir(name: &str) -> PathBuf {
	let dir = env::temp_dir().join(format!(
		"omp-adr0078-s1-{name}-{}-{}",
		std::process::id(),
		Ulid::generate()
	));
	fs::create_dir_all(&dir).expect("scenario directory");
	dir
}

fn open_store(dir: &Path) -> Arc<CredentialStore> {
	Arc::new(
		CredentialStore::open(
			dir.join("credentials.sqlite"),
			Arc::new(HeadlessKeySource::new(KeyId::new("key"), KEY)),
		)
		.expect("open the shared credential store"),
	)
}

/// Seeds the account with one expiring grant at generation 1, and the provider
/// and credential side with the token that grant carries.
fn seed(dir: &Path) {
	let store = open_store(dir);
	let now = SystemTime::now();
	store
		.import_oauth_bundle(OAuthCredentialImport {
			account_id:    AccountId::new(ACCOUNT),
			principal_id:  PrincipalId::new(PRINCIPAL),
			access_token:  SecretString::from("access-rt-0"),
			refresh_token: SecretString::from("rt-0"),
			expires_at:    now,
			imported_at:   now,
			origin:        CredentialOrigin::Persistent,
		})
		.expect("seed the account");
	fs::write(dir.join("stored.txt"), "rt-0").expect("stored token");
	fs::write(dir.join("provider.txt"), "rt-0\n0\n0\n").expect("provider ledger");
}

/// The provider stub's state: the one refresh token it accepts, and its counts.
struct Ledger {
	accepted: String,
	grants:   u64,
	replays:  u64,
}

impl Ledger {
	fn read(dir: &Path) -> Self {
		let text = fs::read_to_string(dir.join("provider.txt")).expect("provider ledger");
		let mut lines = text.lines();
		let mut next = || lines.next().expect("ledger line").to_owned();
		Self {
			accepted: next(),
			grants:   next().parse().expect("grant count"),
			replays:  next().parse().expect("replay count"),
		}
	}

	fn write(&self, dir: &Path) {
		let text = format!("{}\n{}\n{}\n", self.accepted, self.grants, self.replays);
		fs::write(dir.join("provider.txt"), text).expect("provider ledger");
	}
}

/// Exclusive use of the provider stub, released on drop.
struct ProviderLock(PathBuf);

impl ProviderLock {
	fn take(dir: &Path) -> Self {
		let path = dir.join("provider.lock");
		loop {
			match fs::OpenOptions::new()
				.write(true)
				.create_new(true)
				.open(&path)
			{
				Ok(_) => return Self(path),
				Err(error) if error.kind() == ErrorKind::AlreadyExists => {
					std::thread::sleep(Duration::from_millis(1));
				},
				Err(error) => panic!("provider lock: {error}"),
			}
		}
	}
}

impl Drop for ProviderLock {
	fn drop(&mut self) {
		let _ = fs::remove_file(&self.0);
	}
}

/// One grant at the provider. It accepts only the token it last issued, rotates
/// it, and counts a presented spent token as a replay.
fn grant(dir: &Path, presented: &str) -> String {
	let _lock = ProviderLock::take(dir);
	let mut ledger = Ledger::read(dir);
	if presented != ledger.accepted {
		ledger.replays += 1;
		ledger.write(dir);
		panic!("provider refused a spent refresh token");
	}
	ledger.grants += 1;
	ledger.accepted = format!("rt-{}", ledger.grants);
	ledger.write(dir);
	ledger.accepted.clone()
}

/// Refreshes the account once through the production coordinator, from this
/// process. The crash role exits while it holds the lease, before any grant.
async fn refresh(dir: &Path, crash: bool) {
	let store = open_store(dir);
	let now = SystemTime::now();
	let owner = format!("{}-{}", std::process::id(), Ulid::generate());
	let coordinator = RefreshCoordinator::new(owner, policy()).expect("coordinator");
	let request = RefreshRequest {
		account:      AccountId::new(ACCOUNT),
		principal:    PrincipalId::new(PRINCIPAL),
		rejected:     CredentialFreshness {
			generation:  1,
			issued_at:   Some(now),
			expires_at:  Some(now),
			observed_at: now,
		},
		requested_at: now,
	};
	let (operation_store, dir_owned) = (Arc::clone(&store), dir.to_path_buf());
	let outcome = coordinator
		.refresh(Arc::clone(&store), request, move |_lease| async move {
			if crash {
				std::process::exit(CRASH_STATUS);
			}
			let presented = fs::read_to_string(dir_owned.join("stored.txt")).expect("stored token");
			let next = grant(&dir_owned, presented.trim());
			fs::write(dir_owned.join("stored.txt"), &next).expect("persist the rotated token");
			let metadata = operation_store
				.import_oauth_bundle(OAuthCredentialImport {
					account_id:    AccountId::new(ACCOUNT),
					principal_id:  PrincipalId::new(PRINCIPAL),
					access_token:  SecretString::from(format!("access-{next}")),
					refresh_token: SecretString::from(next),
					expires_at:    now + ONE_HOUR,
					imported_at:   now,
					origin:        CredentialOrigin::Persistent,
				})
				.expect("persist the rotated grant");
			Ok(RefreshedCredential {
				account:   AccountId::new(ACCOUNT),
				principal: PrincipalId::new(PRINCIPAL),
				freshness: CredentialFreshness {
					generation:  metadata.generation,
					issued_at:   Some(now),
					expires_at:  Some(now + ONE_HOUR),
					observed_at: now,
				},
			})
		})
		.await
		.expect("refresh");
	fs::write(
		dir.join(format!("outcome-{}.txt", std::process::id())),
		format!(
			"generation={}\n{:?}",
			outcome.result.freshness.generation, outcome.result.receipt.steps
		),
	)
	.expect("outcome");
}

/// Child entry point. It does nothing unless the parent set the role.
#[test]
fn s1_child() {
	let Some(role) = env::var_os(ROLE) else {
		return;
	};
	let dir = PathBuf::from(env::var_os(DIR).expect("scenario directory"));
	let crash = role == "crash";
	tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.expect("runtime")
		.block_on(refresh(&dir, crash));
}

fn spawn_child(dir: &Path, role: &str) -> Child {
	Command::new(env::current_exe().expect("test binary"))
		.args(["--exact", "s1_child", "--nocapture", "--test-threads=1"])
		.env(ROLE, role)
		.env(DIR, dir)
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.expect("spawn child")
}

fn generation(dir: &Path) -> u64 {
	let account = AccountId::new(ACCOUNT);
	open_store(dir)
		.metadata(&account)
		.expect("account metadata")
		.expect("the account is stored")
		.generation
}

/// The secret-free outcome each child that finished a refresh wrote.
fn outcomes(dir: &Path) -> Vec<String> {
	fs::read_dir(dir)
		.expect("scenario directory")
		.filter_map(Result::ok)
		.filter(|entry| entry.file_name().to_string_lossy().starts_with("outcome-"))
		.map(|entry| fs::read_to_string(entry.path()).expect("outcome"))
		.collect()
}

#[test]
fn two_processes_one_expiring_account_make_one_provider_refresh() {
	let dir = fresh_dir("two-processes");
	seed(&dir);
	let children = [spawn_child(&dir, "refresh"), spawn_child(&dir, "refresh")];
	for child in children {
		let output = child.wait_with_output().expect("child output");
		assert!(
			output.status.success(),
			"a child refresh failed:\n{}",
			String::from_utf8_lossy(&output.stderr)
		);
	}

	let ledger = Ledger::read(&dir);
	assert_eq!(ledger.grants, 1, "exactly one provider grant per expiry");
	assert_eq!(ledger.replays, 0, "no spent refresh token was presented");
	assert_eq!(generation(&dir), 2, "the store holds the one rotated generation");
	let outcomes = outcomes(&dir);
	assert_eq!(outcomes.len(), 2, "both processes finished");
	for outcome in outcomes {
		assert!(
			outcome.starts_with("generation=2\n"),
			"every process ends on generation 2: {outcome}"
		);
	}
	let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_leader_killed_holding_the_lease_hands_off_without_replaying_the_token() {
	let dir = fresh_dir("leader-killed");
	seed(&dir);
	let crashed = spawn_child(&dir, "crash")
		.wait_with_output()
		.expect("crashed child output");
	assert_eq!(
		crashed.status.code(),
		Some(CRASH_STATUS),
		"the leader died while holding the lease:\n{}",
		String::from_utf8_lossy(&crashed.stderr)
	);
	assert_eq!(Ledger::read(&dir).grants, 0, "the leader died before its grant");

	// The dead leader's lease stands until it expires; a peer waits it out and
	// refreshes once with the token the provider still accepts.
	let survivor = spawn_child(&dir, "refresh")
		.wait_with_output()
		.expect("survivor output");
	assert!(
		survivor.status.success(),
		"the peer refresh failed:\n{}",
		String::from_utf8_lossy(&survivor.stderr)
	);
	let ledger = Ledger::read(&dir);
	assert_eq!(ledger.grants, 1, "the peer refreshed once, after the lease expired");
	assert_eq!(ledger.replays, 0, "the dead leader's token was never replayed");
	assert_eq!(generation(&dir), 2, "the store holds the one rotated generation");
	let outcomes = outcomes(&dir);
	assert_eq!(outcomes.len(), 1, "only the peer finished");
	assert!(
		outcomes[0].contains("PersistentLeaseObserved")
			&& outcomes[0].contains("PersistentLeaseExpired"),
		"the peer waited out the dead leader's lease: {}",
		outcomes[0]
	);
	let _ = fs::remove_dir_all(&dir);
}
