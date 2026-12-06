#![cfg(unix)]

//! Which sandbox backend a user extension's host needs on this machine.

use omp_sandbox::Backend;

use crate::{Result, error};

// Linux confinement re-executes the current image as the sandbox child before
// entering the program. A proof runs inside a libtest binary, which would
// reject the child argument, so dispatch that existing entry before libtest
// parses argv, exactly as the application does; no alternate sandbox host is
// introduced. The plain `.init_array` section runs after std has recorded
// argv.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
		{
			match omp_sandbox::run_child_entry() {
				Ok(()) => std::process::exit(0),
				Err(error) => {
					eprintln!("sandbox child: {error}");
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

/// Whether this machine can run a user extension's sandboxed host (ADR 0075).
///
/// macOS needs Seatbelt and Linux needs Bubblewrap; any other host skips. A
/// host that has a backend but cannot run it is an error, so a missing `bwrap`
/// or a refused user namespace never turns the proof into a silent skip.
pub fn runs_user_extension_hosts(proof: &str) -> Result<bool> {
	let backend = if cfg!(target_os = "macos") {
		Backend::Seatbelt
	} else if cfg!(target_os = "linux") {
		// Reference the entry so the linker keeps the object that holds it.
		#[cfg(target_os = "linux")]
		std::hint::black_box(&SANDBOX_CHILD_ENTRY);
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
