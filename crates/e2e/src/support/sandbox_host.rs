#![cfg(unix)]

//! Which sandbox backend a user extension's host needs on this machine.

use std::env;

use omp_sandbox::{Backend, ProbeFailure, SandboxOperation};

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
					eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

/// Set to `1` only by the hosted Linux CI job that runs the P9 proofs
/// (`p9_p10_linux` in `.github/workflows/ci.yml`). It accepts exactly one
/// runner limit, described at [`skips_probe_failure`]; no other environment
/// sets it.
const HOSTED_LOOPBACK_SKIP_ENV: &str = "OMP_E2E_HOSTED_BWRAP_LOOPBACK_SKIP";

/// The diagnostic line a hosted runner's Bubblewrap probe prints when it may
/// not configure loopback inside the new network namespace (ADR 0075).
const BWRAP_LOOPBACK_REFUSAL: &str = "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted";

/// Whether a failed live probe is skipped instead of failing the proof.
///
/// Only the Bubblewrap probe's refusal to configure loopback is skipped, and
/// only when the hosted job opted in. The refusal must be a whole line of the
/// probe's diagnostic. Every other probe failure stays an error, including the
/// same line from another backend or another probe operation.
fn skips_probe_failure(failure: &ProbeFailure, hosted_opt_in: bool) -> bool {
	hosted_opt_in && is_loopback_refusal(failure)
}

fn is_loopback_refusal(failure: &ProbeFailure) -> bool {
	match failure {
		ProbeFailure::Rejected {
			backend: Backend::Bubblewrap,
			operation: SandboxOperation::Probe,
			diagnostic,
			..
		} => String::from_utf8_lossy(diagnostic)
			.lines()
			.any(|line| line.trim() == BWRAP_LOOPBACK_REFUSAL),
		_ => false,
	}
}

/// Whether this machine can run a user extension's sandboxed host (ADR 0075).
///
/// macOS needs Seatbelt and Linux needs Bubblewrap; any other host skips. A
/// host that has a backend but cannot run it is an error, so a missing `bwrap`
/// or a refused user namespace never turns the proof into a silent skip. The
/// one exception is the hosted runner's loopback refusal (see
/// `skips_probe_failure`): that case returns `false` and prints a NOT EXERCISED
/// line, so it is never a silent pass.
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
		let hosted_opt_in = env::var(HOSTED_LOOPBACK_SKIP_ENV).is_ok_and(|value| value == "1");
		if skips_probe_failure(failure, hosted_opt_in) {
			eprintln!(
				"{proof} NOT EXERCISED on this runner: the {backend:?} probe was refused with \
				 `{BWRAP_LOOPBACK_REFUSAL}`, a runner limit on loopback in a new network namespace \
				 (ADR 0075). The hosted CI job accepts that limit; BuildBuddy's remote-p9-linux-gates \
				 run with Bubblewrap is the evidence for this proof."
			);
			return Ok(false);
		}
		return Err(error(format!(
			"{proof} needs the {backend:?} sandbox backend, and its probe failed: {failure} \
			 ({failure:?})"
		)));
	}
	Ok(true)
}

#[cfg(test)]
mod tests {
	use std::io;

	use omp_core::CowBytes;
	use omp_sandbox::{Backend, ProbeFailure, SandboxOperation};

	use super::skips_probe_failure;

	const REFUSAL: &[u8] = b"bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n";

	fn rejected(
		backend: Backend,
		operation: SandboxOperation,
		diagnostic: &'static [u8],
	) -> ProbeFailure {
		ProbeFailure::Rejected {
			backend,
			operation,
			status: Some(1),
			diagnostic: CowBytes::from_static(diagnostic),
		}
	}

	#[test]
	fn the_loopback_refusal_is_skipped_only_when_the_hosted_job_opted_in() {
		let failure = rejected(Backend::Bubblewrap, SandboxOperation::Probe, REFUSAL);
		assert!(skips_probe_failure(&failure, true));
		assert!(!skips_probe_failure(&failure, false), "a developer machine must fail hard");
	}

	#[test]
	fn the_refusal_is_skipped_as_one_line_among_others() {
		let failure = rejected(
			Backend::Bubblewrap,
			SandboxOperation::Probe,
			b"bwrap: warning: noise\nbwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n",
		);
		assert!(skips_probe_failure(&failure, true));
	}

	#[test]
	fn a_longer_line_that_only_contains_the_refusal_still_fails() {
		let failure = rejected(
			Backend::Bubblewrap,
			SandboxOperation::Probe,
			b"bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted, retry\n",
		);
		assert!(!skips_probe_failure(&failure, true));
	}

	#[test]
	fn other_bubblewrap_probe_diagnostics_still_fail() {
		let failure = rejected(
			Backend::Bubblewrap,
			SandboxOperation::Probe,
			b"bwrap: No such file or directory\n",
		);
		assert!(!skips_probe_failure(&failure, true));
	}

	#[test]
	fn the_refusal_at_another_operation_still_fails() {
		let failure = rejected(Backend::Bubblewrap, SandboxOperation::Launch, REFUSAL);
		assert!(!skips_probe_failure(&failure, true));
	}

	#[test]
	fn the_refusal_from_another_backend_still_fails() {
		let failure = rejected(Backend::Seatbelt, SandboxOperation::Probe, REFUSAL);
		assert!(!skips_probe_failure(&failure, true));
	}

	#[test]
	fn a_probe_that_could_not_start_still_fails() {
		let failure = ProbeFailure::Start {
			backend:   Backend::Bubblewrap,
			operation: SandboxOperation::Probe,
			source:    io::Error::from(io::ErrorKind::NotFound),
		};
		assert!(!skips_probe_failure(&failure, true));
	}

	#[test]
	fn a_missing_configuration_still_fails() {
		let failure = ProbeFailure::Configuration {
			backend:  Backend::Bubblewrap,
			variable: "OMP_SANDBOX_BWRAP",
		};
		assert!(!skips_probe_failure(&failure, true));
	}
}
