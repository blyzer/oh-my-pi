use omp_core::FastHashMap;
use parking_lot::Mutex;

use super::*;

/// A credential store in memory whose reads can fail. It still takes writes
/// then, so a key that is made too early shows.
#[derive(Default)]
struct MemoryVault {
	entries: Mutex<FastHashMap<String, Vec<u8>>>,
	failure: Mutex<Option<VaultError>>,
}

impl Vault for MemoryVault {
	fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
		let failure = *self.failure.lock();
		if let Some(failure) = failure {
			return Err(failure);
		}
		Ok(self.entries.lock().get(name).cloned().map(Zeroizing::new))
	}

	fn write(&self, name: &str, secret: &[u8]) -> Result<(), VaultError> {
		self.entries.lock().insert(name.to_owned(), secret.to_vec());
		Ok(())
	}
}

fn keys() -> VaultKeys<MemoryVault> {
	VaultKeys { vault: MemoryVault::default(), kind: KeyProviderKind::Headless }
}

#[test]
fn a_key_is_created_once_and_found_again_by_its_id() {
	let keys = keys();
	let first = keys.active_key().expect("created");
	let again = keys.active_key().expect("found");
	assert_eq!(first.id(), again.id());
	assert_eq!(keys.key(first.id()).expect("by id").id(), first.id());
	assert_eq!(keys.vault.entries.lock().len(), 2, "one key and one pointer");

	// Control: an id that the store does not hold is no key.
	assert!(matches!(keys.key(&KeyId::new("other")), Err(KeyError::NotFound(_))));
}

/// A locked store holds a key that cannot be seen. A new one in its place
/// would close everything that the old one sealed.
#[test]
fn a_store_without_an_answer_gives_no_key_and_gets_none() {
	let keys = keys();
	for (failure, unavailable) in [(VaultError::Refused, false), (VaultError::Unavailable, true)] {
		*keys.vault.failure.lock() = Some(failure);
		let error = keys.active_key().expect_err("no key");
		assert_eq!(matches!(error, KeyError::Unavailable), unavailable, "{failure:?}: {error}");
		assert!(keys.vault.entries.lock().is_empty());
	}
	*keys.vault.failure.lock() = None;
	keys
		.active_key()
		.expect("the control: an open store gives one");
}

#[test]
fn two_processes_that_create_a_key_together_both_keep_theirs() {
	let keys = keys();
	let first = keys.create().expect("first");
	let second = keys.create().expect("second");
	assert_ne!(first.id(), second.id());
	keys.key(first.id()).expect("the overtaken key still opens");
	assert_eq!(keys.active_key().expect("active").id(), second.id());
}

/// Only the kind is checked: asking for a key here would open the Keychain of
/// whoever runs the test.
#[test]
fn every_supported_system_has_its_own_provider() {
	let expected = if cfg!(target_os = "macos") {
		Some(KeyProviderKind::MacosKeychain)
	} else if cfg!(target_os = "linux") {
		Some(KeyProviderKind::LinuxSecretService)
	} else if cfg!(windows) {
		Some(KeyProviderKind::WindowsCredentialManager)
	} else {
		None
	};
	assert_eq!(evidence_key_provider().map(|keys| keys.kind()), expected);
}
