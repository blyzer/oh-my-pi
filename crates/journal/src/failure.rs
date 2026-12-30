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

/// Why a run stopped or an attempt could not be decided. The `reason` of the
/// record is [`Self::sentence`], without a name or a number.
#[derive(
	Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr, strum::EnumIter,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum StopCause {
	/// Somebody cancelled the run.
	Cancelled,
	/// The graph cannot go on.
	NoPhaseCanProceed,
	/// The workflow says nothing about how to run the phase.
	NoExecutionDetail,
	/// The host does not start the phase.
	CannotRun,
	/// The host does not meet a requirement of the phase.
	RequirementNotMet,
	/// The sandbox or the host refused a command of the attempt.
	CommandRefused,
	/// The host of the phase failed.
	HostFailed,
	/// The journal does not show that a passed phase was isolated.
	PassNotProven,
	/// An interrupted attempt may have had effects.
	EffectsUnknown,
	/// The effects happened and no gate settled the attempt.
	NotSettledFromEvidence,
	/// An older omp wrote the reason as free text, and the rewrite command took
	/// it out of the journal. The text does not say which of the others it was.
	NotRecorded,
}

impl StopCause {
	/// The fixed sentence of the cause.
	#[must_use]
	pub const fn sentence(self) -> &'static str {
		match self {
			Self::Cancelled => "cancelled",
			Self::NoPhaseCanProceed => "no phase can proceed",
			Self::NoExecutionDetail => "a phase carries no execution detail",
			Self::CannotRun => "a phase cannot run on this host",
			Self::RequirementNotMet => "this host does not meet a requirement of a phase",
			Self::CommandRefused => "a command of a phase was refused",
			Self::HostFailed => "a phase failed in its host",
			Self::PassNotProven => "a phase that passed is not shown to have been isolated",
			Self::EffectsUnknown => {
				"an attempt was dispatched and never settled; its effects are unknown"
			},
			Self::NotSettledFromEvidence => {
				"an attempt was dispatched and never settled; its effects happened, but no gate \
				 settled them"
			},
			Self::NotRecorded => "the reason of an older omp is no longer in this journal",
		}
	}

	/// What a person can do.
	#[must_use]
	pub const fn guidance(self) -> &'static str {
		match self {
			Self::Cancelled => "Resume the run to go on.",
			Self::NoPhaseCanProceed => "Check the inputs that the phases of the workflow declare.",
			Self::NoExecutionDetail => "Declare how the phase runs in the workflow file.",
			Self::CannotRun | Self::CommandRefused => {
				"Look at what was refused, and at what the phase declares that it needs."
			},
			Self::RequirementNotMet => {
				"Compare the `requires` of the phase with the sandbox settings of this machine."
			},
			Self::HostFailed => {
				"Check the program, the network and the model of the phase, then resume."
			},
			Self::PassNotProven => "Start a new run: omp does not repeat that attempt.",
			Self::EffectsUnknown | Self::NotSettledFromEvidence => {
				"Look at what the attempt changed before you start a new run."
			},
			Self::NotRecorded => "Look at the attempts of the run.",
		}
	}
}

/// Why the host rejected an attempt with no judge and no reason code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter)]
#[serde(rename_all = "kebab-case")]
pub enum HostCause {
	/// The attempt was cancelled.
	Cancelled,
	/// The phase gave no result.
	NoResult,
	/// Nothing verified the phase.
	NoEvidence,
	/// The verification did not complete.
	VerificationIncomplete,
}

impl HostCause {
	/// The fixed sentence of the cause, which is also the correction.
	#[must_use]
	pub const fn sentence(self) -> &'static str {
		match self {
			Self::Cancelled => "cancelled",
			Self::NoResult => "The delegated executor returned no text, so the phase has no result.",
			Self::NoEvidence => {
				"Phase has no verification evidence and does not declare accept_on_claim. Unverified \
				 phases are rejected by default (ADR 0053 O1)."
			},
			Self::VerificationIncomplete => "INCONCLUSIVE: native verification did not complete.",
		}
	}

	/// What a person can do.
	#[must_use]
	pub const fn guidance(self) -> &'static str {
		match self {
			Self::Cancelled => "Resume the run to go on.",
			Self::NoResult => "Check the executor of the phase and its model.",
			Self::NoEvidence => "Add a verification phase before this one.",
			Self::VerificationIncomplete => {
				"Run the declared checks by hand and see that their tools are installed."
			},
		}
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

/// What a person can do about a refusal. The host picks the value while it
/// still knows which rule refused. No sentence advises to switch off a gate, a
/// sandbox or a protection, or to approve something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter)]
#[serde(rename_all = "kebab-case")]
pub enum Guidance {
	/// The host is not in the allow-list.
	NetworkHost,
	/// The port is not in the allow-list.
	NetworkPort,
	/// Neither is.
	NetworkHostAndPort,
	/// The sandbox of this system is not installed or does not start.
	InstallSandbox,
	/// The sandbox settings are contradictory.
	CorrectSandboxSettings,
	/// The phase has to declare what it needs.
	DeclareNeed,
	/// The phase runs where omp has verified no isolation.
	RunInOmpSandbox,
	/// An extension host runs beside a phase that requires isolation.
	DisableExtensions,
	/// The external agent has no authorization for this text of the workflow.
	ReviewExternalAgent,
	/// The host does not meet a declared requirement.
	CompareRequirement,
	/// The phase left something in the repository.
	ReviewRepository,
	/// Texts of the run could not be deleted before a phase that omp does not
	/// confine.
	DeleteEvidence,
	/// Nothing more is known.
	ReviewCommand,
}

impl Guidance {
	/// The guidance for a refusal whose rule is no longer known.
	#[must_use]
	pub fn of(refusal: &CapabilityRefusal) -> Self {
		if refusal.key.is_some() {
			return Self::DeclareNeed;
		}
		match refusal.capability.as_str() {
			"network" => Self::NetworkHostAndPort,
			"sandbox" => Self::InstallSandbox,
			"workflow-grant" => Self::DeclareNeed,
			"isolation" => Self::RunInOmpSandbox,
			"external-agent" => Self::ReviewExternalAgent,
			"write-scope" | "network-scope" | "approval-scope" | "posture" => Self::CompareRequirement,
			"git" => Self::ReviewRepository,
			"stored-evidence" => Self::DeleteEvidence,
			_ => Self::ReviewCommand,
		}
	}

	/// The fixed sentence.
	#[must_use]
	pub const fn sentence(self) -> &'static str {
		match self {
			Self::NetworkHost => {
				"If the command needs this host, add it to sv_sandbox_allow_domains in your own \
				 config.cfg."
			},
			Self::NetworkPort => {
				"If the command needs this port, add it to sv_sandbox_allow_ports in your own \
				 config.cfg."
			},
			Self::NetworkHostAndPort => {
				"If the command needs this address, add the host to sv_sandbox_allow_domains and the \
				 port to sv_sandbox_allow_ports in your own config.cfg."
			},
			Self::InstallSandbox => {
				"Check that the sandbox of this system is installed (Bubblewrap on Linux) and starts."
			},
			Self::CorrectSandboxSettings => {
				"Correct the sv_sandbox_* settings in your own config.cfg."
			},
			Self::DeclareNeed => {
				"Check whether the phase needs this, and declare it in the workflow file."
			},
			Self::RunInOmpSandbox => {
				"Let omp run the phase on this machine, where it can verify the isolation."
			},
			Self::DisableExtensions => {
				"Name the extensions in cl_disabled_extensions for this run: omp does not confine \
				 their hosts together with the phase."
			},
			Self::ReviewExternalAgent => {
				"Read what the workflow lets the external agent do, or let omp run the phase itself."
			},
			Self::CompareRequirement => {
				"Compare the `requires` of the phase with the sandbox settings of this machine."
			},
			Self::ReviewRepository => "Look at the commits and the git settings that the phase left.",
			Self::DeleteEvidence => {
				"Read what omp reports at its start about the evidence of this run, use `omp adw \
				 evidence repair` or `purge` for it, then resume."
			},
			Self::ReviewCommand => "Check whether the command of the phase needs this access.",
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
