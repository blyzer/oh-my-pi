//! What a person reads, and a journal keeps, when a command was refused.
//!
//! `omp adw run` and `omp cleanse` start commands that nobody approves one by
//! one. When the sandbox or the host refuses such a command, both report the
//! same typed record and the same text.

use omp_core::{Str, StrMut, sf};
use omp_exec::{MissingCapability, NetworkRule, NoSandbox, Refusal};
use omp_ext::external_agent::{ExternalProgram, WorkflowText};
use omp_journal::{
	failure::Guidance,
	runlog::{CapabilityRefusal, Confinement},
};

use crate::adw::RefusedCommand;

/// The refusal of an external agent that the user did not authorize for this
/// text of the workflow.
pub fn external_agent(text: &WorkflowText, agent: &ExternalProgram) -> RefusedCommand {
	let program = agent.program.display();
	RefusedCommand {
		refusal:  CapabilityRefusal {
			capability:  Str::new_static("external-agent"),
			target:      Some(sf!("{} ({program})", agent.executor)),
			enforced_by: Str::new_static("host"),
			key:         None,
		},
		text:     sf!(
			"`{}` is an external agent (`{program}`). omp does not confine it and has not verified \
			 the sandbox it claims, so it was not started.\nTo let this workflow start it anyway, \
			 run this in a terminal: omp trust --external {} {}",
			agent.executor,
			shell_word(&text.workflow),
			shell_word(&text.workspace.to_string_lossy()),
		),
		guidance: None,
	}
}

/// The refusal of a phase that requires isolation and would run where only
/// somebody else's sandbox could provide it: in the external agent `agent`, or
/// on the remote runner.
pub fn isolation(confinement: Confinement, agent: Option<&str>) -> RefusedCommand {
	let advice = agent.map_or_else(
		|| Str::new_static("Run it on this machine: --exec-policy local-only"),
		|id| sf!("Remove `executor = \"{id}\"` from the phase, so that omp runs it."),
	);
	RefusedCommand {
		refusal:  CapabilityRefusal {
			capability:  Str::new_static("isolation"),
			target:      Some(sf!("{confinement}")),
			enforced_by: Str::new_static("host"),
			key:         None,
		},
		text:     sf!(
			"it requires isolation, and omp has not verified any where the phase would run \
			 ({confinement}).\n{advice}"
		),
		guidance: None,
	}
}

/// The refusal of a phase that omp does not confine while texts of the run are
/// still stored: a program of the phase could read them.
pub fn stored_evidence() -> RefusedCommand {
	RefusedCommand {
		refusal:  CapabilityRefusal {
			capability:  Str::new_static("stored-evidence"),
			target:      None,
			enforced_by: Str::new_static("host"),
			key:         None,
		},
		text:     Str::new_static(
			"omp does not confine it fully, and texts that this run stored could not be deleted. A \
			 program of the phase could read them.",
		),
		guidance: None,
	}
}

/// How a phase gets what it lacked, given the `key` that declares it.
pub fn declare(key: &str) -> Str {
	sf!(
		"To let the phase do this, add this line to it in the workflow file: {key}\nThe next `omp \
		 adw run` at a terminal then asks you once."
	)
}

/// `text` as one word of a POSIX shell command.
pub fn shell_word(text: &str) -> Str {
	let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte);
	if !text.is_empty() && !text.starts_with('-') && text.bytes().all(plain) {
		Str::new(text)
	} else {
		sf!("'{}'", text.replace('\'', "'\\''"))
	}
}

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
		key: None,
	}
}

/// What a reader of the journal is told to do about `refusal`. The rule that
/// refused is only known here.
pub const fn guidance(refusal: &Refusal) -> Guidance {
	match &refusal.missing {
		MissingCapability::Network { rule: NetworkRule::Host, .. } => Guidance::NetworkHost,
		MissingCapability::Network { rule: NetworkRule::Port, .. } => Guidance::NetworkPort,
		MissingCapability::Network { rule: NetworkRule::HostAndPort, .. } => {
			Guidance::NetworkHostAndPort
		},
		MissingCapability::Sandbox { cause: NoSandbox::PolicyRejected } => {
			Guidance::CorrectSandboxSettings
		},
		MissingCapability::Sandbox { .. } => Guidance::InstallSandbox,
		MissingCapability::Read { .. }
		| MissingCapability::Write { .. }
		| MissingCapability::Remove { .. }
		| MissingCapability::Unidentified => Guidance::ReviewCommand,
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
