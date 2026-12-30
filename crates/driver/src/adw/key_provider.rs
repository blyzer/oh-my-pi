//! Where the key of the ADW evidence stores comes from.
//!
//! The owner's decision of 2026-12-29: the key lies in the credential store of
//! the operating system and never as plain text beside what it protects, and
//! where no such store answers, no evidence is kept. [`KeyProvider`] is the
//! contract, with a backend for the macOS Keychain, the Linux Secret Service
//! and the Windows Credential Manager. A headless key-management backend is one
//! more implementation of the trait; this build has none, so a host without a
//! credential store has no key.
//!
//! [`evidence_key_provider`] is the one place that chooses.

#[cfg(windows)]
mod credential_manager;
#[cfg(target_os = "linux")]
mod secret_service;

use std::sync::Arc;

use omp_ai::auth::{KeyError, KeyId, key::EncryptionKey};
#[cfg(target_os = "macos")]
use omp_ai::auth::{KeySource as _, OsCredentialKeySource};
#[cfg(any(target_os = "linux", windows, test))]
use zeroize::Zeroizing;

/// Names the entries of the evidence key in every credential store. It is not
/// the name of the credential key: neither key opens what the other sealed.
const SERVICE: &str = "dev.omp.adw-evidence";

/// The kind of place that a provider takes its key from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum KeyProviderKind {
	/// The Keychain of the user on macOS.
	MacosKeychain,
	/// The Secret Service of the user's session on Linux.
	LinuxSecretService,
	/// The Credential Manager of the user on Windows.
	WindowsCredentialManager,
	/// A key file that Windows DPAPI encrypts for the user. No build constructs
	/// one: the Credential Manager serves Windows.
	WindowsDpapiUser,
	/// A key-management service for hosts without a user session. No build
	/// constructs one yet. One is approved only when the user configured it in
	/// his own settings, never a project or a workflow.
	Headless,
}

/// An approved source of the key that seals evidence.
///
/// An implementation never writes the key to a file, and answers with an error
/// when its store is absent, locked or refuses. Calls can block on the store,
/// so an async caller makes them on a blocking thread.
pub trait KeyProvider: Send + Sync {
	/// Where the key lies.
	fn kind(&self) -> KeyProviderKind;

	/// The key for new evidence, created on first use.
	///
	/// # Errors
	///
	/// [`KeyError`] when the store has no answer. The caller then stores
	/// nothing.
	fn active_key(&self) -> Result<EncryptionKey, KeyError>;

	/// The key that sealed stored evidence, by the id beside the ciphertext. It
	/// creates nothing.
	///
	/// # Errors
	///
	/// [`KeyError`] when the store does not hold the key or has no answer.
	fn key(&self, id: &KeyId) -> Result<EncryptionKey, KeyError>;
}

/// The approved provider for this system, or `None` when it has none. It does
/// no work until a key is asked for.
#[must_use]
pub fn evidence_key_provider() -> Option<Arc<dyn KeyProvider>> {
	#[cfg(target_os = "macos")]
	return Some(Arc::new(MacosKeychain(OsCredentialKeySource::new(SERVICE, "evidence"))));
	#[cfg(target_os = "linux")]
	return Some(Arc::new(VaultKeys {
		vault: secret_service::SecretService,
		kind:  KeyProviderKind::LinuxSecretService,
	}));
	#[cfg(windows)]
	return Some(Arc::new(VaultKeys {
		vault: credential_manager::CredentialManager,
		kind:  KeyProviderKind::WindowsCredentialManager,
	}));
	#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
	None
}

#[cfg(target_os = "macos")]
struct MacosKeychain(OsCredentialKeySource);

#[cfg(target_os = "macos")]
impl KeyProvider for MacosKeychain {
	fn kind(&self) -> KeyProviderKind {
		KeyProviderKind::MacosKeychain
	}

	fn active_key(&self) -> Result<EncryptionKey, KeyError> {
		match self.0.active_key() {
			// Only a Keychain that answered "no such item" gets a new key. One that
			// is locked or refused keeps the key that it has.
			Err(KeyError::Unavailable | KeyError::NotFound(_)) => {
				self.0.rotate()?;
				self.0.active_key()
			},
			answer => answer,
		}
	}

	fn key(&self, id: &KeyId) -> Result<EncryptionKey, KeyError> {
		self.0.key(id)
	}
}

/// Why a credential store gave no answer.
#[cfg(any(target_os = "linux", windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VaultError {
	/// No store is running, or it has no place to keep an entry.
	Unavailable,
	/// The store is locked, refused, or failed.
	Refused,
}

#[cfg(any(target_os = "linux", windows, test))]
impl From<VaultError> for KeyError {
	fn from(error: VaultError) -> Self {
		match error {
			VaultError::Unavailable => Self::Unavailable,
			VaultError::Refused => Self::OsCredential,
		}
	}
}

/// One credential store of an operating system: named secrets of the user.
#[cfg(any(target_os = "linux", windows, test))]
trait Vault: Send + Sync {
	/// The secret under `name`, or `None` when the store answers that it has
	/// none.
	fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError>;

	/// Stores `secret` under `name`, replacing an earlier one.
	fn write(&self, name: &str, secret: &[u8]) -> Result<(), VaultError>;
}

/// The keys in a [`Vault`]: each under its id, and one entry that names the
/// active id. Two processes that create a key together both keep theirs, so
/// neither loses what it sealed.
#[cfg(any(target_os = "linux", windows, test))]
struct VaultKeys<V> {
	vault: V,
	kind:  KeyProviderKind,
}

#[cfg(any(target_os = "linux", windows, test))]
impl<V: Vault> VaultKeys<V> {
	const ACTIVE: &str = "active";

	fn entry(id: &KeyId) -> String {
		format!("key:{id}")
	}

	fn create(&self) -> Result<EncryptionKey, KeyError> {
		use ring::rand::{SecureRandom as _, SystemRandom};

		let random = SystemRandom::new();
		let mut id = [0_u8; 16];
		let mut bytes = Zeroizing::new([0_u8; 32]);
		random.fill(&mut id).map_err(|_| KeyError::Random)?;
		random.fill(bytes.as_mut()).map_err(|_| KeyError::Random)?;
		let id = KeyId::new(omp_core::hex::encode_n(&id).as_str());
		// The key first: a stop between the two leaves an unused key and not an
		// active id without one.
		self.vault.write(&Self::entry(&id), bytes.as_ref())?;
		self.vault.write(Self::ACTIVE, id.as_str().as_bytes())?;
		Ok(EncryptionKey::new(id, *bytes))
	}
}

#[cfg(any(target_os = "linux", windows, test))]
impl<V: Vault> KeyProvider for VaultKeys<V> {
	fn kind(&self) -> KeyProviderKind {
		self.kind
	}

	fn active_key(&self) -> Result<EncryptionKey, KeyError> {
		let Some(id) = self.vault.read(Self::ACTIVE)? else {
			return self.create();
		};
		let id = std::str::from_utf8(&id).map_err(|_| KeyError::InvalidLength)?;
		match self.key(&KeyId::new(id)) {
			Err(KeyError::NotFound(_)) => self.create(),
			answer => answer,
		}
	}

	fn key(&self, id: &KeyId) -> Result<EncryptionKey, KeyError> {
		let bytes = self
			.vault
			.read(&Self::entry(id))?
			.ok_or_else(|| KeyError::NotFound(id.clone()))?;
		let bytes: [u8; 32] = bytes
			.as_slice()
			.try_into()
			.map_err(|_| KeyError::InvalidLength)?;
		Ok(EncryptionKey::new(id.clone(), bytes))
	}
}

#[cfg(test)]
mod tests;
