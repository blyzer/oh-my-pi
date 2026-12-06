#![cfg(unix)]

//! Which sandbox backend a user extension's host needs on this machine.

use omp_sandbox::Backend;

use crate::{Result, error};

/// Whether this machine can run a user extension's sandboxed host (ADR 0075).
///
/// macOS needs Seatbelt and Linux needs Bubblewrap; any other host skips. A
/// host that has a backend but cannot run it is an error, so a missing `bwrap`
/// or a refused user namespace never turns the proof into a silent skip.
pub fn runs_user_extension_hosts(proof: &str) -> Result<bool> {
	let backend = if cfg!(target_os = "macos") {
		Backend::Seatbelt
	} else if cfg!(target_os = "linux") {
		Backend::Bubblewrap
	} else {
		eprintln!(
			"{proof} skipped: a user extension's host needs a sandbox backend, and only macOS \
			 (Seatbelt) and Linux (Bubblewrap) have one"
		);
		return Ok(false);
	};
	if let Some(failure) = omp_sandbox::backend_status(backend).failure() {
		return Err(error(format!(
			"{proof} needs the {backend:?} sandbox backend, and its probe failed: {failure} \
			 ({failure:?})"
		)));
	}
	Ok(true)
}
