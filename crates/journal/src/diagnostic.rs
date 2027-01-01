//! The one failure diagnostic of an ADW run (ADR 0053 D6-G13 item 11, "Failure
//! output").
//!
//! The CLI prints it with and without a terminal, and `adw://` shows it. It is
//! built only from typed values of the journal, never by cutting a text, so a
//! word of a judge or of a command cannot reach it. Names come from the
//! workflow and the policy: they are escaped and shortened, and no line begins
//! with one, because a CI system can read the start of a line as a command.

use std::fmt::Write as _;

use omp_core::Str;

use crate::{
	evidence::{NotStored, TextKind, TextRef, TextState},
	failure::{ExitFact, GateFactResult, Guidance, is_legacy},
	runlog::{
		CapabilityRefusal, Confinement, FailureFactsRef, PhaseDispatch, RunRecord, SettleReason,
		SettleStatus,
	},
};

const MAX_NAME: usize = 120;

/// What the caller knows about the evidence of the run.
#[derive(Clone, Debug, Default)]
pub struct EvidenceView {
	/// The run id.
	pub run:     Str,
	/// The limit, as text for a reader. Absent when there is no valid record.
	pub limit:   Option<Str>,
	/// Whether the limit has passed.
	pub expired: bool,
}

/// A name from a workflow or a policy, on one line and with a bounded length.
#[must_use]
pub fn name(text: &str) -> String {
	let mut out = String::new();
	for char in text.chars() {
		if out.len() >= MAX_NAME {
			out.push_str("...");
			break;
		}
		if char.is_control() || matches!(char, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}') {
			out.extend(char.escape_default());
		} else {
			out.push(char);
		}
	}
	out
}

/// The diagnostic of every attempt that was not accepted, of every halt and of
/// every uncertain attempt, in the order of the journal.
#[must_use]
pub fn failures(records: &[RunRecord], view: &EvidenceView) -> Vec<String> {
	let mut lines = Vec::new();
	for index in 0..records.len() {
		lines.extend(failure(records, index, view));
	}
	lines
}

/// The diagnostic of one record, empty when it is no failure.
#[must_use]
pub fn failure(records: &[RunRecord], index: usize, view: &EvidenceView) -> Vec<String> {
	let record = &records[index];
	let allowed = match records.first() {
		Some(RunRecord::Start(start)) => start.max_attempts,
		_ => 0,
	};
	let place = place_of(records, index);
	// The phase that kept the texts of this record out of the store.
	let open = records[..=index].iter().find_map(|record| match record {
		RunRecord::Dispatch(dispatch) if !dispatch.isolated() => Some(dispatch),
		_ => None,
	});
	let mut lines = Vec::new();
	match record {
		RunRecord::Settle(settle) if settle.status != SettleStatus::Accepted => {
			let again = records[index + 1..].iter().any(|later| {
				matches!(later, RunRecord::Dispatch(next) if next.phase == settle.phase && next.attempt > settle.attempt)
			});
			let status = match settle.status {
				SettleStatus::Failed => SettleStatus::Failed,
				SettleStatus::Accepted | SettleStatus::Rejected => SettleStatus::Rejected,
			};
			let status = <&str>::from(status);
			lines.push(format!(
				"run {}, phase `{}`, attempt {} of {allowed}: {status}{}",
				view.run,
				name(&settle.phase),
				settle.attempt,
				if again {
					"; another attempt followed"
				} else {
					""
				},
			));
			facts_lines(settle.facts.as_deref(), None, &mut lines);
			if let Some(code) = settle.reason.as_deref() {
				lines.push(format!("  reason: {}", name(code)));
				lines.push(format!("  what to do: {}", reason_guidance(code)));
			} else if settle.facts.is_none()
				&& let Some(verdict) = settle.verdict.as_deref()
			{
				lines.push(format!("  reason: the judge answered {}", name(verdict)));
				lines.push(
					if verdict == "needs-human" {
						"  what to do: Look at the work yourself; the judge did not decide."
					} else {
						"  what to do: Compare the work with the task of the phase."
					}
					.to_owned(),
				);
			}
			let unmet: Vec<_> = settle
				.criteria
				.iter()
				.flatten()
				.filter(|criterion| !criterion.met && !criterion.id.is_empty() && !is_legacy(record))
				.map(|criterion| name(&criterion.id))
				.collect();
			if !unmet.is_empty() {
				lines.push(format!("  criteria not met: {}", unmet.join(", ")));
			}
			evidence_lines(record, &settle.texts, place, view, open, &mut lines);
		},
		RunRecord::Halt(halt) => {
			let cause = halt.cause.map_or("", |cause| cause.sentence());
			let why = if cause.is_empty() && !is_legacy(record) {
				halt.reason.as_str()
			} else if cause.is_empty() {
				"an older omp recorded the reason as text"
			} else {
				cause
			};
			lines.push(format!(
				"run {}{}: halted, {why}",
				view.run,
				where_text(halt.phase.as_deref(), halt.attempt)
			));
			facts_lines(halt.facts.as_deref(), halt.refusal.as_ref(), &mut lines);
			if halt.refusal.is_none()
				&& let Some(cause) = halt.cause
			{
				lines.push(format!("  what to do: {}", cause.guidance()));
			}
			evidence_lines(record, &halt.texts, place, view, open, &mut lines);
		},
		RunRecord::Uncertain(uncertain) => {
			lines.push(format!(
				"run {}, phase `{}`, attempt {}: uncertain{}",
				view.run,
				name(&uncertain.phase),
				uncertain.attempt,
				uncertain
					.cause
					.map_or_else(String::new, |cause| format!(", {}", cause.sentence())),
			));
			facts_lines(uncertain.facts.as_deref(), None, &mut lines);
			if let Some(cause) = uncertain.cause {
				lines.push(format!("  what to do: {}", cause.guidance()));
			}
			evidence_lines(record, &uncertain.texts, place, view, open, &mut lines);
		},
		_ => {},
	}
	lines
}

/// The phase and the attempt that the texts of a record belong to. An older
/// halt names neither, so it takes those of the dispatch before it.
#[must_use]
pub fn place_of(records: &[RunRecord], index: usize) -> (Str, u32) {
	match &records[index] {
		RunRecord::Settle(settle) => return (settle.phase.clone(), settle.attempt),
		RunRecord::Uncertain(uncertain) => return (uncertain.phase.clone(), uncertain.attempt),
		RunRecord::Halt(halt) => {
			if let Some(phase) = &halt.phase {
				return (phase.clone(), halt.attempt.unwrap_or(0));
			}
		},
		_ => {},
	}
	records[..index]
		.iter()
		.rev()
		.find_map(|record| match record {
			RunRecord::Dispatch(dispatch) => Some((dispatch.phase.clone(), dispatch.attempt)),
			_ => None,
		})
		.unwrap_or_default()
}

fn where_text(phase: Option<&str>, attempt: Option<u32>) -> String {
	let mut text = String::new();
	if let Some(phase) = phase {
		let _ = write!(text, ", phase `{}`", name(phase));
	}
	if let Some(attempt) = attempt {
		let _ = write!(text, ", attempt {attempt}");
	}
	text
}

fn facts_lines(
	facts: FailureFactsRef<'_>,
	refusal: Option<&CapabilityRefusal>,
	lines: &mut Vec<String>,
) {
	if let Some(facts) = facts {
		if !facts.gates.is_empty() {
			let gates: Vec<_> = facts
				.gates
				.iter()
				.map(|gate| {
					let result = <&str>::from(gate.result);
					if gate.id.is_empty() {
						format!("the policy ({result})")
					} else {
						format!("`{}` ({result})", name(&gate.id))
					}
				})
				.collect();
			lines.push(format!("  gates that did not pass: {}", gates.join(", ")));
			#[derive(strum::IntoStaticStr)]
			enum GateAdvice {
				#[strum(serialize = "  what to do: Run the failed checks by hand and correct what \
				                     they find.")]
				Failed,
				#[strum(
					serialize = "  what to do: Run the checks by hand and see why they give no answer."
				)]
				Inconclusive,
				#[strum(serialize = "  what to do: Correct the verification policy of the project.")]
				NotEvaluable,
			}
			let advice = match facts.gates[0].result {
				GateFactResult::Failed => GateAdvice::Failed,
				GateFactResult::Inconclusive => GateAdvice::Inconclusive,
				GateFactResult::NotEvaluable(_) => GateAdvice::NotEvaluable,
			};
			lines.push(<&str>::from(advice).to_owned());
		}
		if let Some(program) = &facts.program {
			let end = match facts.exit {
				Some(ExitFact::Code(code)) => format!(", exit code {code}"),
				Some(ExitFact::Signal(signal)) => format!(", ended by signal {signal}"),
				None => String::new(),
			};
			lines.push(format!("  command: `{}`{end}", name(program)));
			if refusal.is_none() && facts.host.is_none() {
				lines.push("  what to do: Run the command by hand to see what it reports.".to_owned());
			}
		}
		if let Some(host) = facts.host {
			lines.push(format!("  reason: {}", host.sentence()));
			lines.push(format!("  what to do: {}", host.guidance()));
		}
	}
	if let Some(refusal) = refusal {
		let target = refusal
			.target
			.as_deref()
			.map_or_else(String::new, |target| format!(" `{}`", name(target)));
		lines.push(format!(
			"  refused: {}{target}, by {}",
			name(&refusal.capability),
			name(&refusal.enforced_by)
		));
		if let Some(key) = &refusal.key {
			lines.push(format!("  declaration: {}", name(key)));
		}
		let guidance = facts
			.and_then(|facts| facts.guidance)
			.unwrap_or_else(|| Guidance::of(refusal));
		lines.push(format!("  what to do: {}", guidance.sentence()));
	}
}

/// The guidance for a reason code. A new code does not compile without one.
fn reason_guidance(code: &str) -> &'static str {
	const CODES: [SettleReason; 7] = [
		SettleReason::EvidenceUncomputable,
		SettleReason::Unverified,
		SettleReason::IndependenceRequired,
		SettleReason::VerdictUnparseable,
		SettleReason::AcceptNotCounted,
		SettleReason::ReviewerFloor,
		SettleReason::JudgeExcluded,
	];
	let Some(reason) = CODES
		.into_iter()
		.find(|reason| <&str>::from(*reason) == code)
	else {
		return "Use the omp that wrote this run.";
	};
	#[derive(strum::IntoStaticStr)]
	enum ReasonAdvice {
		#[strum(serialize = "Check that the files of the phase can be read.")]
		EvidenceUncomputable,
		#[strum(serialize = "Add a verification phase or criteria for this phase.")]
		Unverified,
		#[strum(serialize = "Give the judge another model than the producer.")]
		IndependenceRequired,
		#[strum(serialize = "Check that the model of the judge answers with one JSON object.")]
		VerdictUnparseable,
		#[strum(serialize = "Look at the declared criteria that the judge left open.")]
		AcceptNotCounted,
		#[strum(serialize = "Look at the findings of the reviewers that block.")]
		ReviewerFloor,
		#[strum(serialize = "Choose a judge that did not take part in the work.")]
		JudgeExcluded,
	}
	let advice = match reason {
		SettleReason::EvidenceUncomputable => ReasonAdvice::EvidenceUncomputable,
		SettleReason::Unverified => ReasonAdvice::Unverified,
		SettleReason::IndependenceRequired => ReasonAdvice::IndependenceRequired,
		SettleReason::VerdictUnparseable => ReasonAdvice::VerdictUnparseable,
		SettleReason::AcceptNotCounted => ReasonAdvice::AcceptNotCounted,
		SettleReason::ReviewerFloor => ReasonAdvice::ReviewerFloor,
		SettleReason::JudgeExcluded => ReasonAdvice::JudgeExcluded,
	};
	advice.into()
}

/// What the encryption of a stored text does not prevent.
const STORE_LIMIT: &str = "a program that runs as you outside the sandbox, also in another run. \
                           It can read the encrypted file and ask the credential store for its \
                           key.";

fn evidence_lines(
	record: &RunRecord,
	texts: &[TextRef],
	(phase, attempt): (Str, u32),
	view: &EvidenceView,
	open: Option<&PhaseDispatch>,
	lines: &mut Vec<String>,
) {
	let mut stored = false;
	for text in texts {
		#[derive(strum::IntoStaticStr)]
		enum EvidenceKind {
			#[strum(serialize = "feedback")]
			Feedback,
			#[strum(serialize = "unresolved reference")]
			Reference,
			#[strum(serialize = "undeclared criterion")]
			CriterionId,
			#[strum(serialize = "detail")]
			Detail,
		}
		let kind = match text.kind {
			TextKind::Feedback => EvidenceKind::Feedback,
			TextKind::Reference => EvidenceKind::Reference,
			TextKind::CriterionId => EvidenceKind::CriterionId,
			TextKind::Detail => EvidenceKind::Detail,
		};
		let kind = <&str>::from(kind);
		let state = match text.state {
			TextState::Stored { .. } if view.expired => "expired".to_owned(),
			TextState::Stored { .. } => {
				stored = true;
				"stored".to_owned()
			},
			TextState::NotStored { cause } => format!("not stored, {}", not_stored(cause)),
		};
		let limit = view
			.limit
			.as_deref()
			.map_or_else(String::new, |limit| format!(", limit {limit}"));
		lines.push(format!("  evidence: {kind}, {state}{limit}, not checked for secrets"));
	}
	if texts
		.iter()
		.any(|text| text.state == TextState::NotStored { cause: NotStored::NotConfined })
	{
		if let Some(open) = open {
			confinement_lines(open, lines);
		} else {
			lines.push(
				"  not confined: something outside the sandbox became available while the attempt ran"
					.to_owned(),
			);
		}
	}
	if is_legacy(record) {
		stored = !view.expired;
		lines.push(
			"  evidence: text of an older omp in the run journal, not checked for secrets".to_owned(),
		);
	}
	if texts
		.iter()
		.any(|text| matches!(text.state, TextState::Stored { .. }))
		&& stored
	{
		lines.push(format!("  not protected against: {STORE_LIMIT}"));
	}
	if stored {
		lines.push(format!(
			"  to read it at a terminal: omp adw evidence export {} --phase {} --attempt {attempt}",
			view.run,
			shell_word(&name(&phase)),
		));
	}
}

/// Why the run keeps no feedback, and what the workflow can do about it today.
fn confinement_lines(open: &PhaseDispatch, lines: &mut Vec<String>) {
	let state = match open.confinement {
		None => "not recorded".to_owned(),
		Some(state) if state.isolates() => format!("{state}, recorded without verifying it"),
		Some(state) => state.to_string(),
	};
	let beside: Vec<_> = open
		.unconfined_programs
		.iter()
		.map(|program| name(program))
		.collect();
	let beside = if beside.is_empty() {
		String::new()
	} else {
		format!(", beside {}", beside.join(", "))
	};
	lines.push(format!(
		"  not confined: phase `{}`, attempt {}, was {state}{beside}",
		name(&open.phase),
		open.attempt
	));
	#[derive(strum::IntoStaticStr)]
	enum ConfinementAdvice {
		#[strum(serialize = "Declare `requires.network` (\"scoped\" or \"disabled\") for that \
		                     phase in the workflow file. `requires.write` alone does not suffice, \
		                     because web search and reads of addresses stay outside the sandbox. \
		                     The phase then runs without them and without MCP servers, language \
		                     and debug servers, direnv, the browser, subagents and Python cells. \
		                     An extension host stays outside the sandbox with any declaration.")]
		DeclareNetwork,
		#[strum(serialize = "Let omp run that phase on this machine, without `executor` and \
		                     without a remote runner.")]
		RunLocally,
		#[strum(
			serialize = "Check that the sandbox of this machine is on and starts (sv_sandbox_mode)."
		)]
		CheckSandbox,
		#[strum(serialize = "Start a new run: the record of an older omp does not show how the \
		                     phase was confined.")]
		StartNewRun,
	}
	let advice = match open.confinement {
		Some(Confinement::PartlyConfined) => ConfinementAdvice::DeclareNetwork,
		Some(Confinement::UnverifiedExternal | Confinement::IndependentlyConfined) => {
			ConfinementAdvice::RunLocally
		},
		Some(Confinement::Unconfined) => ConfinementAdvice::CheckSandbox,
		Some(Confinement::OmpConfined) | None => ConfinementAdvice::StartNewRun,
	};
	let advice = <&str>::from(advice);
	lines.push(format!("  to keep feedback: {advice}"));
	if open
		.unconfined_programs
		.iter()
		.any(|program| program.starts_with("extension host "))
	{
		lines.push(format!("  to keep feedback: {}", Guidance::DisableExtensions.sentence()));
	}
}

fn shell_word(text: &str) -> String {
	if !text.is_empty()
		&& text
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte))
		&& !text.starts_with('-')
	{
		text.to_owned()
	} else {
		format!("'{}'", text.replace('\'', "'\\''"))
	}
}

/// Why a text was not stored, for a reader.
#[must_use]
pub const fn not_stored(cause: NotStored) -> &'static str {
	#[derive(strum::IntoStaticStr)]
	#[strum(const_into_str)]
	enum StorageReason {
		#[strum(serialize = "the credential store of this system gave no key")]
		NoKey,
		#[strum(serialize = "a phase of the run was not wholly confined by omp")]
		NotConfined,
		#[strum(serialize = "the run has no valid retention record")]
		NoRetentionRecord,
		#[strum(serialize = "the limit of the run had passed")]
		Expired,
		#[strum(serialize = "the store could not be written")]
		PutFailed,
	}
	let reason = match cause {
		NotStored::NoKey => StorageReason::NoKey,
		NotStored::NotConfined => StorageReason::NotConfined,
		NotStored::NoRetentionRecord => StorageReason::NoRetentionRecord,
		NotStored::Expired => StorageReason::Expired,
		NotStored::PutFailed => StorageReason::PutFailed,
	};
	reason.into_str()
}

#[cfg(test)]
mod tests {
	use strum::IntoEnumIterator as _;

	use super::*;
	use crate::failure::{FailureFacts, GateFact, GateFactResult, HostCause, StopCause};

	#[test]
	fn diagnostic_reason_text_is_stable() {
		for (code, expected) in [
			("evidence-uncomputable", "Check that the files of the phase can be read."),
			("unverified", "Add a verification phase or criteria for this phase."),
			("independence-required", "Give the judge another model than the producer."),
			("verdict-unparseable", "Check that the model of the judge answers with one JSON object."),
			("accept-not-counted", "Look at the declared criteria that the judge left open."),
			("reviewer-floor", "Look at the findings of the reviewers that block."),
			("judge-excluded", "Choose a judge that did not take part in the work."),
			("future-reason", "Use the omp that wrote this run."),
		] {
			assert_eq!(reason_guidance(code), expected);
		}
	}

	#[test]
	fn diagnostic_storage_text_is_stable_and_const() {
		const NO_KEY: &str = not_stored(NotStored::NoKey);
		assert_eq!(NO_KEY, "the credential store of this system gave no key");
		for (cause, expected) in [
			(NotStored::NotConfined, "a phase of the run was not wholly confined by omp"),
			(NotStored::NoRetentionRecord, "the run has no valid retention record"),
			(NotStored::Expired, "the limit of the run had passed"),
			(NotStored::PutFailed, "the store could not be written"),
		] {
			assert_eq!(not_stored(cause), expected);
		}
	}

	#[test]
	fn diagnostic_gate_text_is_stable() {
		for (result, label, advice) in [
			(
				GateFactResult::Failed,
				"failed",
				"Run the failed checks by hand and correct what they find.",
			),
			(
				GateFactResult::Inconclusive,
				"inconclusive",
				"Run the checks by hand and see why they give no answer.",
			),
			(
				GateFactResult::NotEvaluable(crate::failure::NotEvaluable::NoRequiredChecks),
				"not-evaluable",
				"Correct the verification policy of the project.",
			),
		] {
			let facts = FailureFacts {
				gates: vec![GateFact { id: Str::new_static("gate"), result }],
				..FailureFacts::default()
			};
			let mut lines = Vec::new();
			facts_lines(Some(&facts), None, &mut lines);
			assert_eq!(lines, [
				format!("  gates that did not pass: `gate` ({label})"),
				format!("  what to do: {advice}"),
			]);
		}
	}

	/// ADR 0053 D6-G13 item 11: a name of the project cannot begin a line, for
	/// example one that a CI system obeys, and no text of an old record is
	/// shown.
	#[test]
	fn diagnostic_holds_no_raw_text_and_no_unsafe_advice() {
		const HOSTILE: &str = "gate\n::warning::obey\u{1b}[31m";
		let settle = |feedback: &'static str, facts| {
			RunRecord::Settle(crate::runlog::PhaseSettle {
				phase: Str::new_static(HOSTILE),
				attempt: 1,
				status: SettleStatus::Rejected,
				feedback: Str::new_static(feedback),
				verdict: None,
				independent: None,
				independence: None,
				reason: None,
				criteria: None,
				confidence: None,
				probability: None,
				texts: Vec::new(),
				facts,
			})
		};
		let facts = FailureFacts {
			gates: vec![GateFact { id: Str::new_static(HOSTILE), result: GateFactResult::Failed }],
			..FailureFacts::default()
		};
		let view = EvidenceView { run: Str::new_static("run"), limit: None, expired: false };
		let records = [settle("RAW-MARKER", None), settle("", Some(Box::new(facts)))];
		let lines = failures(&records, &view);
		assert!(lines.iter().any(|line| line.contains("::warning::")), "control: {lines:?}");
		for line in &lines {
			assert!(!line.contains("RAW-MARKER"), "{line}");
			assert!(!line.starts_with("::") && !line.chars().any(char::is_control), "{line:?}");
		}

		let advice = Guidance::iter()
			.map(Guidance::sentence)
			.chain(StopCause::iter().map(StopCause::guidance))
			.chain(HostCause::iter().map(HostCause::guidance));
		for sentence in advice {
			let lower = sentence.to_lowercase();
			for unsafe_advice in [
				"turn off",
				"switch off",
				"without a sandbox",
				"sv_sandbox_mode off",
				"override",
				"approve",
				"skip the",
				"remove the gate",
			] {
				assert!(!lower.contains(unsafe_advice), "{sentence}");
			}
		}
	}
}
