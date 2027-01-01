//! Byte-exact contracts for the failure vocabularies, including const getters.

use omp_core::Str;
use omp_journal::{
	failure::{Guidance, HostCause, StopCause},
	runlog::CapabilityRefusal,
};
use strum::IntoEnumIterator as _;

macro_rules! check_vocabulary {
	($name:ident, $($variant:ident => ($wire:literal, $sentence:literal $(, $guidance:literal)?)),* $(,)?) => {{
		const SENTENCES: &[&str] = &[$($name::$variant.sentence()),*];
		assert_eq!(SENTENCES, &[$($sentence),*]);
		let variants = [$($name::$variant),*];
		assert_eq!($name::iter().collect::<Vec<_>>(), variants);
		$(
			let json = serde_json::to_string(&$name::$variant).unwrap();
			assert_eq!(json, concat!("\"", $wire, "\""));
			assert_eq!(serde_json::from_str::<$name>(&json).unwrap(), $name::$variant);
			$(
				const { assert!(!$name::$variant.guidance().is_empty()); }
				assert_eq!($name::$variant.guidance(), $guidance);
			)?
		)*
	}};
}

#[test]
fn stop_causes_preserve_text_wire_names_iteration_and_static_conversion() {
	check_vocabulary!(StopCause,
		Cancelled => ("cancelled", "cancelled", "Resume the run to go on."),
		NoPhaseCanProceed => ("no-phase-can-proceed", "no phase can proceed", "Check the inputs that the phases of the workflow declare."),
		NoExecutionDetail => ("no-execution-detail", "a phase carries no execution detail", "Declare how the phase runs in the workflow file."),
		CannotRun => ("cannot-run", "a phase cannot run on this host", "Look at what was refused, and at what the phase declares that it needs."),
		RequirementNotMet => ("requirement-not-met", "this host does not meet a requirement of a phase", "Compare the `requires` of the phase with the sandbox settings of this machine."),
		CommandRefused => ("command-refused", "a command of a phase was refused", "Look at what was refused, and at what the phase declares that it needs."),
		HostFailed => ("host-failed", "a phase failed in its host", "Check the program, the network and the model of the phase, then resume."),
		PassNotProven => ("pass-not-proven", "a phase that passed is not shown to have been isolated", "Start a new run: omp does not repeat that attempt."),
		EffectsUnknown => ("effects-unknown", "an attempt was dispatched and never settled; its effects are unknown", "Look at what the attempt changed before you start a new run."),
		NotSettledFromEvidence => ("not-settled-from-evidence", "an attempt was dispatched and never settled; its effects happened, but no gate settled them", "Look at what the attempt changed before you start a new run."),
		NotRecorded => ("not-recorded", "the reason of an older omp is no longer in this journal", "Look at the attempts of the run."),
	);
	for cause in StopCause::iter() {
		let static_name: &'static str = cause.into();
		assert_eq!(serde_json::to_string(&cause).unwrap(), format!("\"{static_name}\""));
	}
}

#[test]
fn host_causes_preserve_text_wire_names_and_iteration() {
	check_vocabulary!(HostCause,
		Cancelled => ("cancelled", "cancelled", "Resume the run to go on."),
		NoResult => ("no-result", "The delegated executor returned no text, so the phase has no result.", "Check the executor of the phase and its model."),
		NoEvidence => ("no-evidence", "Phase has no verification evidence and does not declare accept_on_claim. Unverified phases are rejected by default (ADR 0053 O1).", "Add a verification phase before this one."),
		VerificationIncomplete => ("verification-incomplete", "INCONCLUSIVE: native verification did not complete.", "Run the declared checks by hand and see that their tools are installed."),
	);
}

#[test]
fn guidance_preserves_text_wire_names_and_iteration() {
	check_vocabulary!(Guidance,
		NetworkHost => ("network-host", "If the command needs this host, add it to sv_sandbox_allow_domains in your own config.cfg."),
		NetworkPort => ("network-port", "If the command needs this port, add it to sv_sandbox_allow_ports in your own config.cfg."),
		NetworkHostAndPort => ("network-host-and-port", "If the command needs this address, add the host to sv_sandbox_allow_domains and the port to sv_sandbox_allow_ports in your own config.cfg."),
		InstallSandbox => ("install-sandbox", "Check that the sandbox of this system is installed (Bubblewrap on Linux) and starts."),
		CorrectSandboxSettings => ("correct-sandbox-settings", "Correct the sv_sandbox_* settings in your own config.cfg."),
		DeclareNeed => ("declare-need", "Check whether the phase needs this, and declare it in the workflow file."),
		RunInOmpSandbox => ("run-in-omp-sandbox", "Let omp run the phase on this machine, where it can verify the isolation."),
		DisableExtensions => ("disable-extensions", "Name the extensions in cl_disabled_extensions for this run: omp does not confine their hosts together with the phase."),
		ReviewExternalAgent => ("review-external-agent", "Read what the workflow lets the external agent do, or let omp run the phase itself."),
		CompareRequirement => ("compare-requirement", "Compare the `requires` of the phase with the sandbox settings of this machine."),
		ReviewRepository => ("review-repository", "Look at the commits and the git settings that the phase left."),
		DeleteEvidence => ("delete-evidence", "Read what omp reports at its start about the evidence of this run, use `omp adw evidence repair` or `purge` for it, then resume."),
		ReviewCommand => ("review-command", "Check whether the command of the phase needs this access."),
	);
}

#[test]
fn capability_guidance_preserves_aliases_fallback_and_key_precedence() {
	for (capability, expected) in [
		("network", Guidance::NetworkHostAndPort),
		("sandbox", Guidance::InstallSandbox),
		("workflow-grant", Guidance::DeclareNeed),
		("isolation", Guidance::RunInOmpSandbox),
		("external-agent", Guidance::ReviewExternalAgent),
		("write-scope", Guidance::CompareRequirement),
		("network-scope", Guidance::CompareRequirement),
		("approval-scope", Guidance::CompareRequirement),
		("posture", Guidance::CompareRequirement),
		("git", Guidance::ReviewRepository),
		("stored-evidence", Guidance::DeleteEvidence),
		("", Guidance::ReviewCommand),
		("unknown", Guidance::ReviewCommand),
		("NETWORK", Guidance::ReviewCommand),
		(" network", Guidance::ReviewCommand),
		("Network", Guidance::ReviewCommand),
		("Requirement", Guidance::ReviewCommand),
		("network-host-and-port", Guidance::ReviewCommand),
	] {
		let mut refusal = CapabilityRefusal {
			capability:  Str::new_static(capability),
			target:      None,
			enforced_by: Str::new_static("host"),
			key:         None,
		};
		assert_eq!(Guidance::of(&refusal), expected, "{capability}");
		refusal.key = Some(Str::new_static(""));
		assert_eq!(Guidance::of(&refusal), Guidance::DeclareNeed, "{capability}");
	}
}
