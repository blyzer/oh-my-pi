//! The Windows Credential Manager: generic credentials of the user, which
//! Windows encrypts under the user's logon.

use std::{ptr, slice};

use windows_sys::Win32::{
	Foundation::{ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, GetLastError},
	Security::Credentials::{
		CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
	},
};
use zeroize::{Zeroize as _, Zeroizing};

use super::{SERVICE, Vault, VaultError};

pub struct CredentialManager;

impl Vault for CredentialManager {
	fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
		let target = target(name);
		let mut found: *mut CREDENTIALW = ptr::null_mut();
		// SAFETY: `target` ends with a NUL and outlives the call, and `found` is a
		// valid place for the pointer that the call returns.
		if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut found) } == 0 {
			return match last_error() {
				ERROR_NOT_FOUND => Ok(None),
				code => Err(refusal(code)),
			};
		}
		// SAFETY: the call succeeded, so `found` points to one credential that is
		// this function's alone until `CredFree`.
		let credential = unsafe { &*found };
		let secret = if credential.CredentialBlob.is_null() {
			Zeroizing::default()
		} else {
			// SAFETY: a returned credential holds `CredentialBlobSize` bytes at
			// `CredentialBlob`, and nothing else refers to them.
			let blob = unsafe {
				slice::from_raw_parts_mut(
					credential.CredentialBlob,
					credential.CredentialBlobSize as usize,
				)
			};
			let secret = Zeroizing::new(blob.to_vec());
			blob.zeroize();
			secret
		};
		// SAFETY: `found` came from `CredReadW` and is not used after this.
		unsafe { CredFree(found.cast()) };
		Ok(Some(secret))
	}

	fn write(&self, name: &str, secret: &[u8]) -> Result<(), VaultError> {
		let mut target = target(name);
		let mut blob = Zeroizing::new(secret.to_vec());
		let credential = CREDENTIALW {
			Type: CRED_TYPE_GENERIC,
			TargetName: target.as_mut_ptr(),
			CredentialBlobSize: u32::try_from(blob.len()).map_err(|_| VaultError::Refused)?,
			CredentialBlob: blob.as_mut_ptr(),
			// Of this user on this machine: it does not roam with a profile.
			Persist: CRED_PERSIST_LOCAL_MACHINE,
			..CREDENTIALW::default()
		};
		// SAFETY: every pointer in `credential` is null or refers to a buffer that
		// outlives the call, with the length given.
		if unsafe { CredWriteW(&raw const credential, 0) } == 0 {
			return Err(refusal(last_error()));
		}
		Ok(())
	}
}

fn target(name: &str) -> Vec<u16> {
	format!("{SERVICE}/{name}\0").encode_utf16().collect()
}

fn last_error() -> u32 {
	// SAFETY: `GetLastError` has no preconditions.
	unsafe { GetLastError() }
}

const fn refusal(code: u32) -> VaultError {
	// A service or a network logon has no credential set.
	if code == ERROR_NO_SUCH_LOGON_SESSION {
		VaultError::Unavailable
	} else {
		VaultError::Refused
	}
}
