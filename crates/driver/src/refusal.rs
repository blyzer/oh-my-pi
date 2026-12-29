//! What a person reads, and a journal keeps, when a command was refused.
//!
//! `omp adw run` and `omp cleanse` start commands that nobody approves one by
//! one. When the sandbox or the host refuses such a command, both report the
//! same typed record and the same text.

use omp_core::{Str, StrMut, sf};
use omp_exec::{MissingCapability, NetworkRule, NoSandbox, Refusal};
use omp_journal::runlog::CapabilityRefusal;

/// The refusal as a run journal keeps it.
pub fn record(refusal: &Refusal) -> CapabilityRefusal {
	let (capability, target) = match &refusal.missing {
		MissingCapability::Read { path } => ("read", Some(path.clone())),
		MissingCapability::Write { path } => ("write", Some(path.clone())),
		MissingCapability::Remove { path } => ("remove", Some(path.clone())),
		MissingCapability::Network { host, port, .. } => ("network", Some(sf!("{host}:{port}"))),
		MissingCapability::Sandbox { cause } => ("sandbox", Some(sf!("{cause}"))),
		MissingCapability::Unidentified => ("unidentified", None),
	};
	CapabilityRefusal {
		capability: Str::new_static(capability),
		target,
		enforced_by: sf!("{}", refusal.enforced_by),
	}
}

/// The refusal of `program`, what to do about it, and the program's own output.
pub fn explain(program: &str, refusal: &Refusal, stdout: &[u8], stderr: &[u8]) -> Str {
	let mut text = StrMut::new(format!("`{program}` was {refusal}.\n"));
	if let Some(remedy) = remedy(&refusal.missing) {
		text.push_str(remedy);
		text.push_str("\n");
	}
	text.push_str(&String::from_utf8_lossy(stdout));
	text.push_str(&String::from_utf8_lossy(stderr));
	text.freeze()
}

/// What the user can change so that the command is not refused again. Each
/// answer is followed to a successful run by a test in
/// `crates/e2e/tests/adw_host_reach_tests.rs`. A path has none: which setting
/// opens it, if any, depends on the rule that closed it.
const fn remedy(missing: &MissingCapability) -> Option<&'static str> {
	Some(match missing {
		MissingCapability::Network { rule: NetworkRule::Host, .. } => {
			"This command cannot ask for approval; add the host to sv_sandbox_allow_domains in your \
			 own config.cfg."
		},
		MissingCapability::Network { rule: NetworkRule::Port, .. } => {
			"This command cannot ask for approval; add the port to sv_sandbox_allow_ports in your own \
			 config.cfg."
		},
		MissingCapability::Network { rule: NetworkRule::HostAndPort, .. } => {
			"This command cannot ask for approval; add the host to sv_sandbox_allow_domains and the \
			 port to sv_sandbox_allow_ports in your own config.cfg."
		},
		MissingCapability::Sandbox { cause: NoSandbox::BackendUnavailable }
			if cfg!(target_os = "linux") =>
		{
			"Install Bubblewrap if `bwrap` is missing, or set sv_sandbox_mode off in your own \
			 config.cfg to run commands without a sandbox."
		},
		MissingCapability::Sandbox { cause: NoSandbox::PolicyRejected } => {
			"Correct the sv_sandbox_* settings in your own config.cfg."
		},
		MissingCapability::Sandbox { .. } => {
			"Set sv_sandbox_mode off in your own config.cfg to run commands without a sandbox."
		},
		MissingCapability::Read { .. }
		| MissingCapability::Write { .. }
		| MissingCapability::Remove { .. }
		| MissingCapability::Unidentified => return None,
	})
}
