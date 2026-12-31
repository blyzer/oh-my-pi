//! Why an attempt or a run did not go on, as closed values (ADR 0053 D6-G13
//! item 11).
//!
//! A run journal has no limit, so it holds no free text: no word of a judge, of
//! a command or of an error. What a reader needs stands here as typed values,
//! and the text lies in the evidence store ([`crate::evidence`]).

use omp_core::{Str, sf};
use serde::{Deserialize, Serialize};

use crate::runlog::{CapabilityRefusal, PhaseSettle, PhaseUncertain, RunHalt, RunRecord};

/// The `feedback` of a settle whose text is in the store.
pub const FEEDBACK_STORED: &str = "The feedback is in the evidence store of the run.";
/// The `feedback` of a settle whose text was not kept.
pub const FEEDBACK_NOT_KEPT: &str = "The feedback was not kept.";
/// The `feedback` of a rejection by gates alone.
pub const FEEDBACK_GATES: &str = "The gates that did not pass are in this record.";

// Keep the text beside each variant while retaining the public const getters.
macro_rules! failure_vocabulary {
	(
		$(#[$meta:meta])*
		pub enum $name:ident {
			$($(#[$variant_meta:meta])* $variant:ident => ($sentence:literal, $guidance:literal),)*
		}
	) => {
		failure_vocabulary! {
			$(#[$meta])*
			pub enum $name {
				$($(#[$variant_meta])* $variant => $sentence,)*
			}
		}
		impl $name {
			/// What a person can do.
			#[must_use]
			pub const fn guidance(self) -> &'static str {
				match self { $(Self::$variant => $guidance,)* }
			}
		}
	};
	(
		$(#[$meta:meta])*
		pub enum $name:ident {
			$($(#[$variant_meta:meta])* $variant:ident => $sentence:literal,)*
		}
	) => {
		$(#[$meta])*
		pub enum $name { $($(#[$variant_meta])* $variant,)* }
		impl $name {
			/// The fixed sentence.
			#[must_use]
			pub const fn sentence(self) -> &'static str {
				match self { $(Self::$variant => $sentence,)* }
			}
		}
	};
}

failure_vocabulary! {
	/// Why a run stopped or an attempt could not be decided. The `reason` of the
	/// record is [`Self::sentence`], without a name or a number.
	#[derive(
		Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr, strum::EnumIter,
	)]
	#[serde(rename_all = "kebab-case")]
	#[strum(serialize_all = "kebab-case")]
	pub enum StopCause {
		/// Somebody cancelled the run.
		Cancelled => ("cancelled", "Resume the run to go on."),
		/// The graph cannot go on.
		NoPhaseCanProceed => (
			"no phase can proceed",
			"Check the inputs that the phases of the workflow declare."
		),
		/// The workflow says nothing about how to run the phase.
		NoExecutionDetail => (
			"a phase carries no execution detail",
			"Declare how the phase runs in the workflow file."
		),
		/// The host does not start the phase.
		CannotRun => (
			"a phase cannot run on this host",
			"Look at what was refused, and at what the phase declares that it needs."
		),
		/// The host does not meet a requirement of the phase.
		RequirementNotMet => (
			"this host does not meet a requirement of a phase",
			"Compare the `requires` of the phase with the sandbox settings of this machine."
		),
		/// The sandbox or the host refused a command of the attempt.
		CommandRefused => (
			"a command of a phase was refused",
			"Look at what was refused, and at what the phase declares that it needs."
		),
		/// The host of the phase failed.
		HostFailed => (
			"a phase failed in its host",
			"Check the program, the network and the model of the phase, then resume."
		),
		/// The journal does not show that a passed phase was isolated.
		PassNotProven => (
			"a phase that passed is not shown to have been isolated",
			"Start a new run: omp does not repeat that attempt."
		),
		/// An interrupted attempt may have had effects.
		EffectsUnknown => (
			"an attempt was dispatched and never settled; its effects are unknown",
			"Look at what the attempt changed before you start a new run."
		),
		/// The effects happened and no gate settled the attempt.
		NotSettledFromEvidence => (
			"an attempt was dispatched and never settled; its effects happened, but no gate \
			 settled them",
			"Look at what the attempt changed before you start a new run."
		),
		/// An older omp wrote the reason as free text, and the rewrite command took
		/// it out of the journal. The text does not say which of the others it was.
		NotRecorded => (
			"the reason of an older omp is no longer in this journal",
			"Look at the attempts of the run."
		),
	}
}

failure_vocabulary! {
	/// Why the host rejected an attempt with no judge and no reason code.
	#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter)]
	#[serde(rename_all = "kebab-case")]
	pub enum HostCause {
		/// The attempt was cancelled.
		Cancelled => ("cancelled", "Resume the run to go on."),
		/// The phase gave no result.
		NoResult => (
			"The delegated executor returned no text, so the phase has no result.",
			"Check the executor of the phase and its model."
		),
		/// Nothing verified the phase.
		NoEvidence => (
			"Phase has no verification evidence and does not declare accept_on_claim. Unverified \
			 phases are rejected by default (ADR 0053 O1).",
			"Add a verification phase before this one."
		),
		/// The verification did not complete.
		VerificationIncomplete => (
			"INCONCLUSIVE: native verification did not complete.",
			"Run the declared checks by hand and see that their tools are installed."
		),
	}
}

/// Why a verification policy could not be evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotEvaluable {
	/// The policy declares no required check.
	NoRequiredChecks,
	/// A check has an empty identity.
	EmptyCheckId,
	/// A check is declared more than once.
	DuplicateRequirement,
	/// An observation names a check that the policy does not declare.
	UnknownObservation,
	/// A check has more than one observation.
	DuplicateObservation,
}

/// How a gate did not pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "kebab-case")]
pub enum GateFactResult {
	/// The check failed.
	#[strum(serialize = "failed")]
	Failed,
	/// The check gave no answer.
	#[strum(serialize = "inconclusive")]
	Inconclusive,
	/// The policy itself could not be evaluated.
	#[strum(serialize = "not-evaluable")]
	NotEvaluable(NotEvaluable),
}

/// One gate that did not pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateFact {
	/// The declared id. Empty when the policy as a whole cannot be evaluated.
	pub id:     Str,
	/// How it did not pass.
	pub result: GateFactResult,
}

/// How a command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExitFact {
	/// With this exit code.
	Code(i32),
	/// By this signal.
	Signal(i32),
}

failure_vocabulary! {
	/// What a person can do about a refusal. The host picks the value while it
	/// still knows which rule refused. No sentence advises to switch off a gate, a
	/// sandbox or a protection, or to approve something.
	#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter)]
	#[serde(rename_all = "kebab-case")]
	pub enum Guidance {
		/// The host is not in the allow-list.
		NetworkHost => "If the command needs this host, add it to sv_sandbox_allow_domains in your own \
							 config.cfg.",
		/// The port is not in the allow-list.
		NetworkPort => "If the command needs this port, add it to sv_sandbox_allow_ports in your own \
							 config.cfg.",
		/// Neither is.
		NetworkHostAndPort => "If the command needs this address, add the host to \
									  sv_sandbox_allow_domains and the port to sv_sandbox_allow_ports in your \
									  own config.cfg.",
		/// The sandbox of this system is not installed or does not start.
		InstallSandbox => "Check that the sandbox of this system is installed (Bubblewrap on Linux) \
								 and starts.",
		/// The sandbox settings are contradictory.
		CorrectSandboxSettings => "Correct the sv_sandbox_* settings in your own config.cfg.",
		/// The phase has to declare what it needs.
		DeclareNeed => "Check whether the phase needs this, and declare it in the workflow file.",
		/// The phase runs where omp has verified no isolation.
		RunInOmpSandbox => "Let omp run the phase on this machine, where it can verify the isolation.",
		/// An extension host runs beside a phase that requires isolation.
		DisableExtensions => "Name the extensions in cl_disabled_extensions for this run: omp does not \
									 confine their hosts together with the phase.",
		/// The external agent has no authorization for this text of the workflow.
		ReviewExternalAgent => "Read what the workflow lets the external agent do, or let omp run the \
										phase itself.",
		/// The host does not meet a declared requirement.
		CompareRequirement => "Compare the `requires` of the phase with the sandbox settings of this \
									  machine.",
		/// The phase left something in the repository.
		ReviewRepository => "Look at the commits and the git settings that the phase left.",
		/// Texts of the run could not be deleted before a phase that omp does not
		/// confine.
		DeleteEvidence => "Read what omp reports at its start about the evidence of this run, use \
								`omp adw evidence repair` or `purge` for it, then resume.",
		/// Nothing more is known.
		ReviewCommand => "Check whether the command of the phase needs this access.",
	}
}

// Capability names are not the serialized names of Guidance.
#[derive(strum::EnumString)]
enum RefusalCapability {
	#[strum(serialize = "network")]
	Network,
	#[strum(serialize = "sandbox")]
	Sandbox,
	#[strum(serialize = "workflow-grant")]
	WorkflowGrant,
	#[strum(serialize = "isolation")]
	Isolation,
	#[strum(serialize = "external-agent")]
	ExternalAgent,
	#[strum(
		serialize = "write-scope",
		serialize = "network-scope",
		serialize = "approval-scope",
		serialize = "posture"
	)]
	Requirement,
	#[strum(serialize = "git")]
	Git,
	#[strum(serialize = "stored-evidence")]
	StoredEvidence,
}

impl Guidance {
	/// The guidance for a refusal whose rule is no longer known.
	#[must_use]
	pub fn of(refusal: &CapabilityRefusal) -> Self {
		if refusal.key.is_some() {
			return Self::DeclareNeed;
		}
		match refusal.capability.parse::<RefusalCapability>() {
			Ok(RefusalCapability::Network) => Self::NetworkHostAndPort,
			Ok(RefusalCapability::Sandbox) => Self::InstallSandbox,
			Ok(RefusalCapability::WorkflowGrant) => Self::DeclareNeed,
			Ok(RefusalCapability::Isolation) => Self::RunInOmpSandbox,
			Ok(RefusalCapability::ExternalAgent) => Self::ReviewExternalAgent,
			Ok(RefusalCapability::Requirement) => Self::CompareRequirement,
			Ok(RefusalCapability::Git) => Self::ReviewRepository,
			Ok(RefusalCapability::StoredEvidence) => Self::DeleteEvidence,
			Err(_) => Self::ReviewCommand,
		}
	}
}

/// What the host knows about a failure besides the text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureFacts {
	/// The gates that did not pass.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub gates:    Vec<GateFact>,
	/// The declared program of a command.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub program:  Option<Str>,
	/// How the command ended.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub exit:     Option<ExitFact>,
	/// Why the host itself rejected.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub host:     Option<HostCause>,
	/// What to do about a refusal.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub guidance: Option<Guidance>,
}

impl FailureFacts {
	/// The correction that these facts alone give, or `None` when the reason is
	/// a text.
	#[must_use]
	pub fn correction(&self) -> Option<Str> {
		if let Some(host) = self.host {
			return Some(Str::new_static(host.sentence()));
		}
		let first = self.gates.first()?;
		if let GateFactResult::NotEvaluable(cause) = first.result {
			let id = &first.id;
			let why = match cause {
				NotEvaluable::NoRequiredChecks => {
					Str::new_static("the policy declares no required check")
				},
				NotEvaluable::EmptyCheckId => Str::new_static("a check has an empty identity"),
				NotEvaluable::DuplicateRequirement => sf!("check `{id}` is declared more than once"),
				NotEvaluable::UnknownObservation => {
					sf!("an observation names undeclared check `{id}`")
				},
				NotEvaluable::DuplicateObservation => sf!("check `{id}` has more than one observation"),
			};
			return Some(sf!(
				"Verification could not be evaluated: {why}. A required gate that cannot be evaluated \
				 rejects the phase (ADR 0053 D1)."
			));
		}
		let ids: Vec<&str> = self
			.gates
			.iter()
			.filter(|gate| gate.result == first.result)
			.map(|gate| gate.id.as_str())
			.collect();
		let ids = ids.join(", ");
		Some(if first.result == GateFactResult::Failed {
			sf!("Verification failed. Failed checks: {ids}")
		} else {
			sf!("Verification inconclusive. Checks: {ids}")
		})
	}
}

/// Whether `record` holds free text of an older omp. Text that only equals
/// words of the host counts too: without the typed field beside it nobody knows
/// who wrote it.
#[must_use]
pub fn is_legacy(record: &RunRecord) -> bool {
	match record {
		RunRecord::Settle(settle) => {
			legacy_feedback(settle)
				|| settle.criteria.iter().flatten().any(|criterion| {
					criterion
						.evidence
						.iter()
						.any(|evidence| !evidence.resolved && !evidence.reference.is_empty())
				})
		},
		RunRecord::Halt(RunHalt { reason, cause, .. })
		| RunRecord::Uncertain(PhaseUncertain { reason, cause, .. }) => legacy_reason(reason, *cause),
		RunRecord::Start(_) | RunRecord::Dispatch(_) | RunRecord::Done(_) | RunRecord::Review(_) => {
			false
		},
	}
}

/// Whether the `feedback` of a settle is free text of an older omp.
#[must_use]
pub fn legacy_feedback(settle: &PhaseSettle) -> bool {
	!settle.feedback.is_empty()
		&& settle.reason.is_none()
		&& settle.texts.is_empty()
		&& settle.facts.is_none()
}

/// Whether the `reason` of a halt or an uncertain record is free text.
#[must_use]
pub fn legacy_reason(reason: &str, cause: Option<StopCause>) -> bool {
	cause.map_or_else(
		|| {
			reason != StopCause::Cancelled.sentence()
				&& reason != StopCause::NoPhaseCanProceed.sentence()
		},
		|cause| reason != cause.sentence(),
	)
}
