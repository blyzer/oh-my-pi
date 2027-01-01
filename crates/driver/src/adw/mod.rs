//! Host for the AI developer workflow domain.
//!
//! `omp-adw` is a pure state machine: it decides which phase may dispatch, how
//! many attempts one has consumed, and what a rejection invalidates. It
//! performs no I/O. This module is the other half — it reads the project's
//! workflow declaration, resolves the execution posture the domain compares
//! requirements against, dispatches what the domain hands back, and reports
//! outcomes in.
//!
//! The split is load-bearing: acceptance is host-owned, so gate results arrive
//! here as observed evidence and go *into* the domain, rather than the domain
//! reaching out for them.

pub mod capabilities;
pub mod definition;
pub mod evidence;
#[cfg(test)]
mod evidence_tests;
pub mod failpoint;
pub mod git_hold;
pub mod independence;
pub mod key_provider;
pub mod legacy;
pub mod production;
pub mod reconcile;
mod recover;
#[cfg(test)]
mod recover_tests;
pub mod remote;
pub mod resume;
pub mod review;
pub mod texts;
#[cfg(test)]
mod texts_tests;
mod verdict;

use std::{error::Error as StdError, future::Future, path::Path};

pub use definition::{DefinitionError, PhaseSpec, WorkflowDefinition};
pub use failpoint::{Failpoint, Failpoints};
use omp_adw::{
	NetworkScope, OnReject, Outcome, Phase, PhaseKind, PhaseName, Posture, PostureError,
	ReplayError, ReplayEvent, Run, RunError, SelectedInput, Step, WriteScope,
};
use omp_core::{Str, sf};
use omp_journal::{
	failure::{ExitFact, FailureFacts, GateFact, GateFactResult, Guidance, StopCause},
	runlog::{
		CapabilityRefusal, Confinement, CriterionRecord, EffectKey, IndependenceRecord, InputVersion,
		PhaseDispatch, RunDone, RunHalt, RunLog, RunLogError, RunRecord, SettleStatus,
	},
};
pub use recover::{Recovery, resume_with};
use tokio_util::sync::CancellationToken;

use self::texts::{Draft, EvidenceConfig, FreshGate, Held, Job};

/// What a dispatched phase reported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PhaseResult {
	/// Whether the phase met its acceptance condition.
	pub accepted:     bool,
	/// Why the phase was rejected, forwarded verbatim as the next attempt's
	/// correction. Legacy providers leave this empty when accepted; native
	/// verification retains its evidence journal reference on acceptance too.
	pub feedback:     Str,
	/// The decision the host settled: "accept", "reject" or "needs-human". A
	/// judge's accept that the host did not count is "reject" (ADR 0053 RF-2).
	/// Absent when the phase was judged without a verdict.
	pub verdict:      Option<Str>,
	/// Whether the judge route differs from the producer route (independent
	/// review). Absent when not applicable.
	pub independent:  Option<bool>,
	/// The independence finding for a judged phase (ADR 0053 Slice B). Absent
	/// when none was computed.
	pub independence: Option<IndependenceRecord>,
	/// The `SettleReason` code of a rejection the host wrote itself (ADR 0053
	/// RF-5). Absent on an acceptance, on a judge's own `reject` or
	/// `needs_human`, and on a gate rejection.
	pub reason:       Option<Str>,
	/// The criteria of the judge's verdict, each reference with the host's
	/// result (ADR 0053 D4-G9, RF-1). Absent when no verdict was parsed.
	pub criteria:     Option<Vec<CriterionRecord>>,
	/// The judge's confidence per thousand (ADR 0053 D4-G9).
	pub confidence:   Option<u16>,
	/// The judge's probability per thousand (ADR 0053 D4-G9).
	pub probability:  Option<u16>,
	/// What a refused command lacked. Absent when nothing was refused. A refusal
	/// is no verdict on the work: the run stops with this attempt still open.
	pub refusal:      Option<CapabilityRefusal>,
	/// What the host knows about a rejection besides the text. When
	/// [`FailureFacts::correction`] gives one, `feedback` is that sentence and
	/// no free text.
	pub facts:        Option<Box<FailureFacts>>,
	/// What the user could change in the workflow file, for the user alone. A
	/// model that reads it could widen its own sandbox, so it is neither
	/// feedback nor in the journal.
	pub hint:         Option<Str>,
}

/// A command or an external agent that its host refuses to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedCommand {
	/// What is missing, for the journal.
	pub refusal:  CapabilityRefusal,
	/// The same for a reader, with what to do about it.
	pub text:     Str,
	/// What a reader of the journal is told to do. `None` takes the guidance of
	/// the refusal itself.
	pub guidance: Option<Guidance>,
}

/// The disposition of one settled phase attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::Display, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum PhaseStatus {
	/// The phase met its acceptance condition.
	Accepted,
	/// The phase completed but did not meet its acceptance condition.
	Rejected,
	/// The phase's host stopped before it produced a result.
	Failed,
}

/// One settled phase, recorded in dispatch order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PhaseRecord {
	/// The phase that ran.
	pub phase:               Str,
	/// The attempt ordinal this record describes.
	pub attempt:             u32,
	/// The disposition of this attempt.
	pub status:              PhaseStatus,
	/// What the run decided in response, rendered for the operator.
	pub decision:            Str,
	/// What the host reported for this attempt (a code phase's captured
	/// output, a reviewer's reason). Empty when the host stopped before
	/// producing a result.
	pub feedback:            Str,
	/// As [`PhaseResult::hint`].
	pub hint:                Option<Str>,
	/// What confined the attempt. Absent when none was dispatched, and for an
	/// attempt from a journal that does not record it: it is not known to have
	/// been confined.
	pub confinement:         Option<Confinement>,
	/// The programs that the attempt could start outside omp's sandbox, under
	/// [`Confinement::PartlyConfined`].
	pub unconfined_programs: Vec<Str>,
}

/// The typed failure of one phase dispatch.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("workflow phase `{phase}` attempt {attempt} failed")]
pub struct PhaseFailure<E: StdError + 'static> {
	/// The phase whose host dispatch failed.
	pub phase:   Str,
	/// The attempt ordinal whose host dispatch failed.
	pub attempt: u32,
	/// The host error that stopped this run.
	#[source]
	pub source:  E,
}

/// How a run finished.
#[derive(Debug, Eq, PartialEq)]
pub enum RunStatus<E: StdError + 'static> {
	/// Every phase was accepted.
	Accepted,
	/// The run halted without accepting every phase.
	Halted,
	/// A phase required a posture the host did not resolve.
	Blocked,
	/// A dispatched phase's host failed.
	Failed(PhaseFailure<E>),
	/// The operator cancelled the run.
	Cancelled,
}

/// The settled result of one workflow run.
#[derive(Debug, Eq, PartialEq)]
pub struct RunExit<E: StdError + 'static> {
	/// Process exit status: 0 accepted, 1 halted, blocked, or failed, 130
	/// cancelled.
	pub code:    u8,
	/// How the run finished.
	pub status:  RunStatus<E>,
	/// Every settled attempt, in dispatch order.
	pub records: Vec<PhaseRecord>,
	/// Why the run stopped, when it did not accept or fail.
	pub reason:  Option<Str>,
	/// What the person has to know about feedback that a resume could not read.
	pub notices: Vec<Str>,
}

/// Production seams for posture resolution and phase dispatch.
///
/// Deliberately narrow: the domain already decided *what* runs next, so a host
/// only resolves the posture it can honestly report and executes one phase.
pub trait AdwHost: Sync {
	/// Typed host failure.
	type Error: StdError + Send + Sync + 'static;

	/// The project root this run executes against.
	fn project_root(&self) -> &Path;

	/// Reports the posture the host actually resolved.
	///
	/// Reported once, before the first dispatch. A host that cannot determine
	/// its posture must say so by failing rather than guessing: the domain
	/// treats an unreported posture as unverified and refuses phases that
	/// declare requirements, which is the safe direction.
	fn posture(&self) -> Result<Posture, Self::Error>;
	/// Reports the actual placement's posture for one phase. Hosts with one
	/// execution environment inherit the run-wide value.
	fn phase_posture(&self, _phase: &Phase, _spec: &PhaseSpec) -> Result<Posture, Self::Error> {
		self.posture()
	}

	/// Refuses a phase before its dispatch is journaled. A refusal ran nothing,
	/// so the run halts with no open dispatch that resume would treat as
	/// possibly effectful.
	fn admit(&self, _phase: &Phase, _spec: &PhaseSpec) -> Result<(), Self::Error> {
		Ok(())
	}

	/// What will confine `phase` where this host runs it. A host claims
	/// [`Confinement::OmpConfined`] only for a boundary that omp enforces
	/// itself.
	fn confinement<'a>(
		&'a self,
		phase: &'a Phase,
		spec: &'a PhaseSpec,
	) -> impl Future<Output = Result<Confinement, Self::Error>> + Send + 'a {
		let _ = (phase, spec);
		// A host that does not say has nothing verified.
		std::future::ready(Ok(Confinement::UnverifiedExternal))
	}

	/// Whether a phase that ran as `state` met a `requires` that bounds it. The
	/// record of the phase stays what it is, and only
	/// [`Confinement::OmpConfined`] counts where full confinement is needed.
	fn holds_requirement(&self, _phase: &Phase, state: Confinement) -> bool {
		state.isolates()
	}

	/// What a native agent phase can use to act outside omp's sandbox.
	fn unconfined_programs<'a>(
		&'a self,
		_phase: &'a Phase,
	) -> impl Future<Output = Result<Vec<Str>, Self::Error>> + Send + 'a {
		std::future::ready(Ok(Vec::new()))
	}

	/// What this host offers to keep the texts of a run. The default keeps none.
	fn evidence(&self) -> EvidenceConfig {
		EvidenceConfig::default()
	}

	/// Has the next dispatch run every one of `gates` after its work and before
	/// its result, so that no earlier observation counts. A host that cannot
	/// answers `false`, and the attempt is not accepted.
	fn run_gates_again(&self, gates: Vec<FreshGate>) -> bool {
		gates.is_empty()
	}

	/// Why this host would not start `phase`. Asked for every phase of
	/// `definition` still to run, before the first dispatch, so that no agent
	/// phase is paid for in a run that cannot finish.
	fn preflight<'a>(
		&'a self,
		_definition: &'a WorkflowDefinition,
		_phase: &'a Phase,
		_spec: &'a PhaseSpec,
	) -> impl Future<Output = Result<Option<RefusedCommand>, Self::Error>> + Send + 'a {
		std::future::ready(Ok(None))
	}

	/// Settles an attempt that was dispatched and never settled, after every
	/// effect it declared was found to have happened (ADR 0051 R1, D9).
	///
	/// `evidence` is what the systems that own the effects reported. It is
	/// evidence only: the host decides from it and from its own gates whether
	/// the phase met its acceptance condition, and answers `None` when it has no
	/// gate that can decide without running the phase again. The default answers
	/// `None`, so an attempt whose effects happened is never accepted merely
	/// because they happened: resume stops and a human decides.
	///
	/// # Errors
	///
	/// The host's own failure; resume treats it as needing a human.
	fn settle_recovered<'a>(
		&'a self,
		_phase: &'a str,
		_spec: &'a PhaseSpec,
		_attempt: u32,
		_evidence: &'a [Str],
	) -> impl Future<Output = Result<Option<PhaseResult>, Self::Error>> + Send + 'a {
		std::future::ready(Ok(None))
	}

	/// Runs one phase and reports what it produced.
	fn dispatch<'a>(
		&'a self,
		phase: &'a Phase,
		spec: &'a PhaseSpec,
		attempt: u32,
		correction: Option<&'a Str>,
		inputs: &'a [SelectedInput],
		cancel: &'a CancellationToken,
	) -> impl Future<Output = Result<PhaseResult, Self::Error>> + Send + 'a;
}

/// A workflow run that could not proceed.
#[derive(Debug, thiserror::Error)]
pub enum Error<E: StdError + 'static> {
	/// The project declares no such workflow, or it is invalid.
	#[error("workflow definition could not be loaded")]
	Definition(#[from] DefinitionError),
	/// The domain refused a transition.
	#[error("workflow run rejected a transition")]
	Transition(#[from] RunError),
	/// Posture resolution failed before a phase could be recorded.
	#[error("workflow runtime posture resolution failed")]
	Posture(#[source] E),
	/// Journal write failed.
	#[error("workflow run log write failed")]
	Journal(#[from] RunLogError),
	/// Replay of recorded journal events failed.
	#[error("workflow run log replay failed")]
	Replay(#[from] ReplayError),
	/// A test failpoint stopped the process here (ADR 0051 R6). Returned only
	/// when the caller passed [`Failpoints`].
	#[error("the process stopped at failpoint {0:?}")]
	Crashed(Failpoint),
}

/// Drives one workflow to acceptance, halt, block, failure, or cancellation.
///
/// # Errors
///
/// Returns [`Error`] when posture resolution fails before any phase can be
/// recorded or when the domain refuses a transition. A halted, blocked, failed,
/// or cancelled run is a normal outcome carried in [`RunExit`].
pub async fn run<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	run_with_log(definition, max_attempts, host, cancel, None).await
}

/// Drives one workflow from its first phase, appending every dispatch, settle
/// and stop to `log` before the engine applies it (ADR 0051 D3).
///
/// # Errors
///
/// As [`run`], plus [`Error::Journal`] when an append fails.
pub async fn run_with_log<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
	log: Option<&mut RunLog>,
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	run_with(definition, max_attempts, host, cancel, log, None).await
}
/// Drives one workflow as [`run_with_log`] does, stopping where `failpoints`
/// says the process dies (ADR 0051 R6). Production passes `None`.
///
/// # Errors
///
/// As [`run_with_log`], plus [`Error::Crashed`] when a failpoint stops the
/// process.
pub async fn run_with<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
	log: Option<&mut RunLog>,
	failpoints: Option<&dyn Failpoints>,
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	let posture = host.posture().map_err(Error::Posture)?;
	let run = Run::new(definition.workflow().clone())
		.with_max_attempts(max_attempts)
		.with_posture(posture);
	drive(definition, max_attempts, host, cancel, log, run, failpoints, Vec::new()).await
}

/// Resumes a run from its journal (ADR 0051 D5, D6).
///
/// The recorded dispatches and settles are replayed into a fresh engine, which
/// then continues. An attempt dispatched and never settled is dispatched again
/// with the same ordinal only when it could not have had an effect: its
/// recorded posture was read-only with networking disabled and it declared no
/// external effects. Any other such attempt is uncertain and is never silently
/// retried: resume records it, halts, and dispatches nothing.
///
/// # Errors
///
/// [`Error::Replay`] when the journal disagrees with the workflow, and the
/// errors of [`run_with_log`].
pub async fn resume_from_log<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
	log: RunLog,
	records: &[RunRecord],
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	resume_with(definition, max_attempts, host, cancel, log, records, Recovery::default()).await
}

/// Converts recorded [`RunRecord`]s into the [`ReplayEvent`]s the engine
/// replays.
///
/// A second dispatch of the same attempt is the redispatch of an interrupted
/// one, so only the later dispatch is kept. Records that carry no engine
/// transition (start, uncertain, halt, done) are skipped.
#[must_use]
pub fn records_to_replay_events(records: &[RunRecord]) -> Vec<ReplayEvent> {
	let mut events: Vec<ReplayEvent> = Vec::with_capacity(records.len());
	for record in records {
		match record {
			RunRecord::Dispatch(dispatch) => {
				let phase = PhaseName::new(dispatch.phase.clone());
				if let Some(ReplayEvent::Dispatch { phase: open, attempt, .. }) = events.last()
					&& *open == phase
					&& *attempt == dispatch.attempt
				{
					events.pop();
				}
				events.push(ReplayEvent::Dispatch {
					phase,
					attempt: dispatch.attempt,
					posture: parse_posture(&dispatch.posture),
				});
			},
			RunRecord::Settle(settle) => events.push(ReplayEvent::Settle {
				phase:    PhaseName::new(settle.phase.clone()),
				accepted: settle.status == SettleStatus::Accepted,
				feedback: settle.feedback.clone(),
			}),
			RunRecord::Start(_)
			| RunRecord::Uncertain(_)
			| RunRecord::Halt(_)
			| RunRecord::Done(_)
			| RunRecord::Review(_) => {},
		}
	}
	events
}

/// The posture as its three kebab-case scopes, the form a dispatch record
/// stores and [`parse_posture`] reads back.
fn encode_posture(posture: Posture) -> Str {
	Str::from(format!("{}/{}/{}", posture.write, posture.network, posture.approval))
}

fn parse_posture(text: &str) -> Option<Posture> {
	let mut scopes = text.split('/');
	let posture = Posture {
		write:    scopes.next()?.parse().ok()?,
		network:  scopes.next()?.parse().ok()?,
		approval: scopes.next()?.parse().ok()?,
	};
	scopes.next().is_none().then_some(posture)
}

fn open_dispatch<'a>(
	records: &'a [RunRecord],
	phase: &PhaseName,
	attempt: u32,
) -> Option<&'a PhaseDispatch> {
	records.iter().rev().find_map(|record| match record {
		RunRecord::Dispatch(dispatch)
			if dispatch.attempt == attempt && dispatch.phase.as_str() == phase.as_str() =>
		{
			Some(dispatch)
		},
		_ => None,
	})
}

/// The keys of the effects one attempt may perform, derived from the run id
/// the log records (ADR 0051 D5). Empty without a log: nothing can be recovered
/// without a journal, so nothing needs a key.
fn effect_keys(
	log: Option<&RunLog>,
	definition: &WorkflowDefinition,
	phase: &PhaseName<str>,
	attempt: u32,
) -> Vec<EffectKey> {
	let Some(log) = log else {
		return Vec::new();
	};
	definition
		.effects(phase)
		.iter()
		.map(|effect| EffectKey::derive(log.run_id(), phase.as_str(), attempt, effect.as_str()))
		.collect()
}

/// Whether the attempt cannot have changed anything. Its posture proves that
/// only where omp enforced it: a journal without the confinement, or a claim by
/// an external sandbox, proves nothing.
fn had_no_effect(dispatch: &PhaseDispatch, model_phase: bool) -> bool {
	dispatch.effects.is_empty()
		&& dispatch.isolated_in(model_phase)
		&& parse_posture(&dispatch.posture).is_some_and(|posture| {
			posture.write == WriteScope::ReadOnly && posture.network == NetworkScope::Disabled
		})
}

/// Whether a model runs `phase`.
const fn is_model_phase(phase: &Phase) -> bool {
	matches!(phase.kind, PhaseKind::Agent | PhaseKind::Review)
}

fn recorded_uncertain(records: &[RunRecord], phase: &PhaseName, attempt: u32) -> bool {
	records.iter().any(|record| {
		matches!(record, RunRecord::Uncertain(uncertain)
			if uncertain.attempt == attempt && uncertain.phase.as_str() == phase.as_str())
	})
}

#[allow(clippy::too_many_arguments, reason = "the one loop of a run")]
async fn drive<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
	mut log: Option<&mut RunLog>,
	mut run: Run,
	failpoints: Option<&dyn Failpoints>,
	// The phases whose rejection lost its text. Until each is accepted, the
	// mandatory gates run again after every attempt.
	mut owed: Vec<Str>,
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	let evidence = host.evidence();
	let mut records = Vec::new();
	// The domain reports *that* a run halted; only the phase's declared
	// rejection route says why. Captured where both are in scope so the
	// operator is told the actual cause, not a plausible one.
	let mut halt_reason = None;
	let start = run.snapshot();
	if !start.halted && !cancel.is_cancelled() {
		for (phase, state) in run.workflow().phases().iter().zip(&start.phases) {
			let Some(spec) = definition.spec(&phase.name) else {
				continue;
			};
			if state.status == omp_adw::PhaseStatus::Passed {
				continue;
			}
			match host.preflight(definition, phase, spec).await {
				Ok(None) => {},
				Ok(Some(refused)) => return cannot_run(&mut log, records, phase, refused),
				Err(source) => {
					let attempt = state.attempts + 1;
					return host_failed(&mut log, &evidence, records, phase, attempt, None, source)
						.await;
				},
			}
			let external = spec.external_agent().map(Str::as_str);
			if (matches!(spec, PhaseSpec::Command { .. }) || external.is_some())
				&& !phase.requires.is_empty()
			{
				let posture = host.phase_posture(phase, spec).map_err(Error::Posture)?;
				if let Err(unmet) = phase.requires.check(&phase.name, &posture) {
					return unmet_requirement(&mut log, records, &unmet);
				}
				if needs_isolation(phase.requires) {
					let confinement = host
						.confinement(phase, spec)
						.await
						.map_err(Error::Posture)?;
					if !host.holds_requirement(phase, confinement) {
						let refused = crate::refusal::isolation(confinement, external);
						return cannot_run(&mut log, records, phase, refused);
					}
				}
			}
		}
	}
	loop {
		if let Some(held) = log.as_deref().and_then(|log| Held::new(log, &evidence)) {
			held.release();
		}
		if cancel.is_cancelled() {
			append(&mut log, || RunRecord::Halt(RunHalt::new(StopCause::Cancelled)))?;
			return Ok(cancelled(records));
		}
		let mut posture_error = None;
		let mut dispatched_posture = None;
		let step = run.next_step_with_posture(|phase| {
			let spec = definition.spec(&phase.name)?;
			match host.phase_posture(phase, spec) {
				Ok(posture) => {
					dispatched_posture = Some(posture);
					Some(posture)
				},
				Err(error) => {
					posture_error = Some(error);
					None
				},
			}
		});
		if let Some(error) = posture_error {
			return Err(Error::Posture(error));
		}
		match step {
			Step::Run { phase, attempt, correction, inputs } => {
				let Some(spec) = definition.spec(&phase.name) else {
					// Unreachable by construction: the loader rejects a phase
					// without execution detail. Treated as a halt rather than a
					// panic so a future loader change degrades visibly.
					let reason =
						Str::from(format!("phase `{}` carries no execution detail", phase.name.as_str()));
					append(&mut log, || {
						RunRecord::Halt(halt(StopCause::NoExecutionDetail, phase.name.as_str(), None))
					})?;
					return Ok(halted(records, Some(reason)));
				};
				// The scheduler only resolves posture when a phase has requirements.
				// A journal still needs the actual posture for safe crash recovery.
				if log.is_some() && dispatched_posture.is_none() {
					dispatched_posture = Some(host.phase_posture(&phase, spec).map_err(Error::Posture)?);
				}
				if let Err(source) = host.admit(&phase, spec) {
					return host_failed(&mut log, &evidence, records, &phase, attempt, None, source)
						.await;
				}
				let mut confinement = host
					.confinement(&phase, spec)
					.await
					.map_err(Error::Posture)?;
				let mut unconfined_programs = beside(host, &phase, confinement).await?;
				if needs_isolation(phase.requires) && !host.holds_requirement(&phase, confinement) {
					let agent = spec.external_agent().map(Str::as_str);
					let refused = crate::refusal::isolation(confinement, agent);
					return cannot_run(&mut log, records, &phase, refused);
				}
				let gates = if owed.is_empty() {
					Vec::new()
				} else {
					fresh_gates(definition, &run, log.as_deref())
				};
				for gate in &gates {
					let state = host
						.confinement(&gate.phase, &gate.spec)
						.await
						.map_err(Error::Posture)?;
					if !state.isolates() {
						// The gate runs in this attempt, so the record of the attempt
						// has to say it.
						if confinement.isolates() {
							confinement = Confinement::PartlyConfined;
						}
						unconfined_programs.push(sf!("verification {}", gate.phase.name.as_str()));
					}
				}
				let gate_ids: Vec<Str> = gates
					.iter()
					.map(|gate| Str::new(gate.phase.name.as_str()))
					.collect();
				let gates_run = host.run_gates_again(gates);
				failpoint::crash::<H::Error>(failpoints, Failpoint::BeforeDispatchAppend)?;
				if !confinement.isolates()
					&& let Some(held) = log.as_deref().and_then(|log| Held::new(log, &evidence))
					&& !held.remove()
				{
					return cannot_run(&mut log, records, &phase, crate::refusal::stored_evidence());
				}
				let effects = effect_keys(log.as_deref(), definition, &phase.name, attempt);
				append(&mut log, || {
					RunRecord::Dispatch(PhaseDispatch {
						phase: Str::new(phase.name.as_str()),
						attempt,
						inputs: inputs
							.iter()
							.map(|input| InputVersion {
								phase:   Str::new(input.phase.as_str()),
								version: input.version,
							})
							.collect(),
						executor: match spec {
							PhaseSpec::Prompt { executor: Some(id), .. } => id.clone(),
							_ => Str::new_static("native"),
						},
						posture: dispatched_posture
							.map_or_else(|| Str::new_static("unreported"), encode_posture),
						effects,
						confinement: Some(confinement),
						unconfined_programs: unconfined_programs.clone(),
						confinement_basis: Some(
							omp_journal::runlog::ConfinementBasis::EffectiveCapabilities,
						),
					})
				})?;
				failpoint::crash::<H::Error>(failpoints, Failpoint::AfterDispatchAppend)?;
				let work = host.dispatch(&phase, spec, attempt, correction.as_ref(), &inputs, cancel);
				let outcome = match log.as_deref().and_then(|log| Held::new(log, &evidence)) {
					Some(held) => held.during(work).await,
					None => work.await,
				};
				// What the phase could use can have changed while it ran. Its record
				// stays, and what it left behind is not stored.
				let mut evidence = evidence.clone();
				if confinement.isolates() && log.is_some() {
					let after = host.confinement(&phase, spec).await;
					evidence.exposed = !after.is_ok_and(Confinement::isolates);
					if evidence.exposed
						&& let Some(held) = log.as_deref().and_then(|log| Held::new(log, &evidence))
					{
						// A failure is logged. It stops the next unconfined phase.
						let _ = held.remove();
					}
				}
				let stopped =
					|| RunRecord::Halt(halt(StopCause::Cancelled, phase.name.as_str(), Some(attempt)));
				let mut result = match outcome {
					Ok(result) => result,
					Err(_) if cancel.is_cancelled() => {
						append(&mut log, stopped)?;
						return Ok(cancelled(records));
					},
					Err(source) => {
						let ran = Some((confinement, unconfined_programs));
						return host_failed(&mut log, &evidence, records, &phase, attempt, ran, source)
							.await;
					},
				};
				// A phase stopped by cancellation did not fail on its merits:
				// feeding it back as a rejection would schedule (and report) a
				// retry the run will never dispatch.
				if cancel.is_cancelled() {
					append(&mut log, stopped)?;
					return Ok(cancelled(records));
				}
				if let Some(refusal) = result.refusal {
					let reason = sf!(
						"phase `{}` attempt {attempt}: {}",
						phase.name.as_str(),
						result.feedback.trim_end()
					);
					let drafts = if result.feedback.is_empty() {
						Vec::new()
					} else {
						vec![Draft::detail(result.feedback.as_str())]
					};
					let texts = keep(log.as_deref(), &evidence, &phase, attempt, drafts).await;
					let record = RunHalt {
						refusal: Some(refusal),
						facts: result.facts,
						texts,
						..halt(StopCause::CommandRefused, phase.name.as_str(), Some(attempt))
					};
					return blocked(&mut log, records, reason, record);
				}
				if result.accepted && !gate_ids.is_empty() && !gates_run {
					result = not_verified_again(&gate_ids);
				}
				if let Some(log) = log.as_deref_mut() {
					let (mut settle, drafts) = texts::settle(phase.name.as_str(), attempt, &result);
					let kept = keep(Some(log), &evidence, &phase, attempt, drafts).await;
					texts::refer(&mut settle, kept);
					failpoint::crash::<H::Error>(failpoints, Failpoint::BeforeSettleAppend)?;
					log.append(&RunRecord::Settle(settle))?;
				} else {
					failpoint::crash::<H::Error>(failpoints, Failpoint::BeforeSettleAppend)?;
				}
				failpoint::crash::<H::Error>(failpoints, Failpoint::AfterSettleAppend)?;
				if result.accepted {
					owed.retain(|rejected| rejected != phase.name.as_str());
				}
				let feedback = result.feedback.clone();
				let outcome = if result.accepted {
					run.accept(&phase.name)?
				} else {
					run.reject(&phase.name, result.feedback)?
				};
				if matches!(outcome, Outcome::Halted { .. }) {
					halt_reason = Some(match phase.on_reject {
						OnReject::Halt => Str::from(format!(
							"phase `{}` was rejected and halts the run",
							phase.name.as_str()
						)),
						OnReject::Retry => Str::from(format!(
							"phase `{}` exhausted its {max_attempts} attempts",
							phase.name.as_str()
						)),
						OnReject::Correct => Str::from(format!(
							"phase `{}` was rejected with no upstream phase to correct",
							phase.name.as_str()
						)),
					});
				}
				records.push(PhaseRecord {
					phase: Str::new(phase.name.as_str()),
					attempt,
					status: if result.accepted {
						PhaseStatus::Accepted
					} else {
						PhaseStatus::Rejected
					},
					decision: describe(&outcome),
					feedback,
					hint: result.hint,
					confinement: Some(confinement),
					unconfined_programs,
				});
			},
			// Dispatch is serial, so nothing is ever in flight here; a wait
			// with an empty ready set means the graph cannot progress.
			Step::Wait => {
				let record = RunHalt::new(StopCause::NoPhaseCanProceed);
				let reason = record.reason.clone();
				append(&mut log, || RunRecord::Halt(record))?;
				return Ok(halted(records, Some(reason)));
			},
			// Blocked on posture is resumable: the host's posture may change.
			Step::Blocked { error } => {
				return unmet_requirement(&mut log, records, &error);
			},
			Step::Done { accepted: true } => {
				append(&mut log, || RunRecord::Done(RunDone { accepted: true }))?;
				return Ok(RunExit {
					code: 0,
					status: RunStatus::Accepted,
					records,
					reason: None,
					notices: Vec::new(),
				});
			},
			// The engine halted the run on a rejection route: that is final,
			// and replay reproduces it, so the journal ends here.
			Step::Done { accepted: false } => {
				append(&mut log, || RunRecord::Done(RunDone { accepted: false }))?;
				return Ok(halted(records, halt_reason));
			},
		}
	}
}

/// What runs beside a phase that is only partly confined.
async fn beside<H: AdwHost>(
	host: &H,
	phase: &Phase,
	confinement: Confinement,
) -> Result<Vec<Str>, Error<H::Error>> {
	if confinement != Confinement::PartlyConfined {
		return Ok(Vec::new());
	}
	host
		.unconfined_programs(phase)
		.await
		.map_err(Error::Posture)
}

/// Stores the texts of one attempt. There is nothing to store without a
/// journal.
fn keep(
	log: Option<&RunLog>,
	evidence: &EvidenceConfig,
	phase: &Phase,
	attempt: u32,
	drafts: Vec<Draft>,
) -> impl Future<Output = Vec<omp_journal::evidence::TextRef>> + Send + use<> {
	let job = log.map(|log| Job::new(log, evidence, phase.name.as_str(), attempt, drafts));
	async move {
		match job {
			Some(job) => job.keep().await,
			None => Vec::new(),
		}
	}
}

/// The verification phases whose pass is in force, with what they consumed.
fn fresh_gates(definition: &WorkflowDefinition, run: &Run, log: Option<&RunLog>) -> Vec<FreshGate> {
	let states = run.snapshot().phases;
	run.workflow()
		.phases()
		.iter()
		.zip(&states)
		.filter(|(_, state)| state.status == omp_adw::PhaseStatus::Passed)
		.filter_map(|(phase, _)| {
			let spec = definition.spec(&phase.name)?;
			if !matches!(spec, PhaseSpec::Verification(_)) {
				return None;
			}
			let phase: &Phase = phase.as_ref();
			let inputs = log
				.into_iter()
				.flat_map(RunLog::records)
				.filter_map(|record| match record {
					RunRecord::Dispatch(dispatch) if dispatch.phase == phase.name.as_str() => {
						Some(&dispatch.inputs)
					},
					_ => None,
				})
				.last()
				.into_iter()
				.flatten()
				.map(|input| SelectedInput {
					phase:   PhaseName::new(input.phase.clone()),
					version: input.version,
				})
				.collect();
			Some(FreshGate { phase: phase.clone(), spec: spec.clone(), inputs })
		})
		.collect()
}

/// What is known about a command that ran.
fn failed_command(program: &str, outcome: omp_exec::Outcome) -> FailureFacts {
	FailureFacts {
		program: Some(Str::new(program)),
		exit: Some(match outcome {
			omp_exec::Outcome::Exited { code } => ExitFact::Code(code),
			omp_exec::Outcome::Signalled { signal } => ExitFact::Signal(signal),
		}),
		..FailureFacts::default()
	}
}

/// The rejection of an attempt whose mandatory gates could not run again.
fn not_verified_again(gates: &[Str]) -> PhaseResult {
	let facts = FailureFacts {
		gates: gates
			.iter()
			.map(|id| GateFact { id: id.clone(), result: GateFactResult::Inconclusive })
			.collect(),
		..FailureFacts::default()
	};
	PhaseResult {
		accepted:     false,
		feedback:     facts.correction().unwrap_or_default(),
		verdict:      Some(Str::new_static("reject")),
		independent:  None,
		independence: None,
		reason:       None,
		criteria:     None,
		confidence:   None,
		probability:  None,
		refusal:      None,
		facts:        Some(Box::new(facts)),
		hint:         None,
	}
}

/// Whether `requires` asks for a boundary around the phase. Only omp's own
/// counts for it: what an external sandbox claims is not verified.
pub(crate) fn needs_isolation(requires: omp_adw::Requirement) -> bool {
	requires
		.write
		.is_some_and(|scope| scope != WriteScope::Unconfined)
		|| bounds_network(requires)
}

/// Whether `requires` bounds the network. The requests that omp itself sends
/// for a tool do not pass the sandbox or its allow-list, so such a phase gets
/// none of them.
pub(crate) fn bounds_network(requires: omp_adw::Requirement) -> bool {
	requires
		.network
		.is_some_and(|scope| scope != NetworkScope::Unrestricted)
}

/// A halt at `phase`. The attempt is absent when nothing was dispatched.
fn halt(cause: StopCause, phase: &str, attempt: Option<u32>) -> RunHalt {
	RunHalt { phase: Some(Str::new(phase)), attempt, ..RunHalt::new(cause) }
}

/// Ends a run at a phase that its host refuses to start.
fn cannot_run<E: StdError + 'static>(
	log: &mut Option<&mut RunLog>,
	records: Vec<PhaseRecord>,
	phase: &Phase,
	refused: RefusedCommand,
) -> Result<RunExit<E>, Error<E>> {
	let reason = sf!("phase `{}` cannot run: {}", phase.name.as_str(), refused.text.trim_end());
	let guidance = refused
		.guidance
		.or_else(|| Some(Guidance::of(&refused.refusal)));
	let record = RunHalt {
		refusal: Some(refused.refusal),
		facts: Some(Box::new(FailureFacts { guidance, ..FailureFacts::default() })),
		..halt(StopCause::CannotRun, phase.name.as_str(), None)
	};
	blocked(log, records, reason, record)
}

/// Ends a run that lacks a capability. It can be resumed once the user provides
/// it; no attempt is counted.
fn blocked<E: StdError + 'static>(
	log: &mut Option<&mut RunLog>,
	records: Vec<PhaseRecord>,
	reason: Str,
	record: RunHalt,
) -> Result<RunExit<E>, Error<E>> {
	append(log, || RunRecord::Halt(record))?;
	Ok(RunExit {
		code: 1,
		status: RunStatus::Blocked,
		records,
		reason: Some(reason),
		notices: Vec::new(),
	})
}

/// Ends a run at a phase whose requirement the host does not meet.
fn unmet_requirement<E: StdError + 'static>(
	log: &mut Option<&mut RunLog>,
	records: Vec<PhaseRecord>,
	unmet: &PostureError,
) -> Result<RunExit<E>, Error<E>> {
	let (PostureError::Unreported { phase }
	| PostureError::Write { phase, .. }
	| PostureError::Network { phase, .. }
	| PostureError::Approval { phase, .. }) = unmet;
	let record = RunHalt {
		refusal: Some(posture_refusal(unmet)),
		..halt(StopCause::RequirementNotMet, phase.as_str(), None)
	};
	blocked(log, records, sf!("{unmet}"), record)
}

/// The requirement the host does not meet, as the journal keeps it.
fn posture_refusal(error: &PostureError) -> CapabilityRefusal {
	let (capability, target) = match error {
		PostureError::Unreported { .. } => ("posture", None),
		PostureError::Write { required, .. } => {
			("write-scope", Some(Str::from(required.to_string())))
		},
		PostureError::Network { required, .. } => {
			("network-scope", Some(Str::from(required.to_string())))
		},
		PostureError::Approval { required, .. } => {
			("approval-scope", Some(Str::from(required.to_string())))
		},
	};
	CapabilityRefusal {
		capability: Str::new_static(capability),
		target,
		enforced_by: Str::new_static("host"),
		key: None,
	}
}

/// Appends one record when the run is journaled; builds it only then.
fn append(
	log: &mut Option<&mut RunLog>,
	record: impl FnOnce() -> RunRecord,
) -> Result<(), RunLogError> {
	if let Some(log) = log.as_mut() {
		log.append(&record())?;
	}
	Ok(())
}

/// Journals a phase its host could not run, and ends the run with it.
async fn host_failed<E: StdError + 'static>(
	log: &mut Option<&mut RunLog>,
	evidence: &EvidenceConfig,
	mut records: Vec<PhaseRecord>,
	phase: &Phase,
	attempt: u32,
	ran: Option<(Confinement, Vec<Str>)>,
	source: E,
) -> Result<RunExit<E>, Error<E>> {
	let drafts = if ran.is_some() {
		vec![Draft::detail(texts::error_text(&source))]
	} else {
		Vec::new()
	};
	let texts = keep(log.as_deref(), evidence, phase, attempt, drafts).await;
	let dispatched = ran.is_some().then_some(attempt);
	append(log, || {
		RunRecord::Halt(RunHalt {
			texts,
			..halt(StopCause::HostFailed, phase.name.as_str(), dispatched)
		})
	})?;
	let (confinement, unconfined_programs) = ran.unzip();
	records.push(PhaseRecord {
		phase: Str::new(phase.name.as_str()),
		attempt,
		status: PhaseStatus::Failed,
		decision: Str::new_static("failed"),
		hint: None,
		feedback: Str::default(),
		confinement,
		unconfined_programs: unconfined_programs.unwrap_or_default(),
	});
	Ok(failed(records, phase.name.as_str(), attempt, source))
}

fn failed<E: StdError + 'static>(
	records: Vec<PhaseRecord>,
	phase: &str,
	attempt: u32,
	source: E,
) -> RunExit<E> {
	RunExit {
		code: 1,
		status: RunStatus::Failed(PhaseFailure { phase: Str::new(phase), attempt, source }),
		records,
		reason: None,
		notices: Vec::new(),
	}
}

const fn cancelled<E: StdError + 'static>(records: Vec<PhaseRecord>) -> RunExit<E> {
	RunExit { code: 130, status: RunStatus::Cancelled, records, reason: None, notices: Vec::new() }
}

const fn halted<E: StdError + 'static>(
	records: Vec<PhaseRecord>,
	reason: Option<Str>,
) -> RunExit<E> {
	RunExit { code: 1, status: RunStatus::Halted, records, reason, notices: Vec::new() }
}
fn describe(outcome: &Outcome) -> Str {
	match outcome {
		Outcome::Accepted { version, invalidated, .. } if invalidated.is_empty() => {
			Str::from(format!("accepted as v{version}"))
		},
		Outcome::Accepted { version, invalidated, .. } => Str::from(format!(
			"accepted as v{version}; invalidated {}",
			join(invalidated.iter().map(|name| name.as_str()))
		)),
		Outcome::Retried { attempt, .. } => Str::from(format!("retrying as attempt {attempt}")),
		Outcome::Rewound { phase, .. } => Str::from(format!("rewound to `{}`", phase.as_str())),
		Outcome::Halted { .. } => Str::new_static("halted the run"),
	}
}

fn join<'a>(names: impl Iterator<Item = &'a str>) -> String {
	let mut text = String::new();
	for name in names {
		if !text.is_empty() {
			text.push_str(", ");
		}
		text.push_str(name);
	}
	text
}

#[cfg(test)]
mod tests {
	use std::{convert::Infallible, fs, future::ready, path::PathBuf};

	use omp_adw::{ApprovalScope, NetworkScope, WriteScope, replay};
	use omp_ext::workspace_trust::{WorkspaceTrust, inventory::WORKFLOWS_DIR};
	use omp_journal::runlog::PhaseSettle;
	use omp_review::{
		DispositionDecided, ReviewBinding, ReviewDecision, ReviewEvent, ReviewSessionId, Revision,
	};

	use super::*;

	/// Cancels the run from inside its first dispatch and reports the phase
	/// rejected, as a code phase whose process tree was killed does.
	struct CancelledMidPhase {
		root: PathBuf,
	}

	impl AdwHost for CancelledMidPhase {
		type Error = Infallible;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, Infallible> {
			Ok(Posture {
				write:    WriteScope::Unconfined,
				network:  NetworkScope::Unrestricted,
				approval: ApprovalScope::Write,
			})
		}

		fn dispatch<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
			_attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
			cancel.cancel();
			ready(Ok(PhaseResult {
				accepted:     false,
				feedback:     Str::new_static("killed"),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			}))
		}
	}

	#[tokio::test]
	async fn a_phase_cut_short_by_cancellation_settles_the_run_without_a_retry() {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("slow.toml"),
			"name = \"slow\"\n\n[[phase]]\nname = \"wait\"\nkind = \"code\"\ncommand = [\"sleep\", \
			 \"60\"]\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "slow").expect("definition");
		let host = CancelledMidPhase { root: project.path().to_path_buf() };

		let exit = run(&definition, 3, &host, &CancellationToken::new())
			.await
			.expect("run");

		assert_eq!(exit.status, RunStatus::Cancelled);
		assert_eq!(exit.code, 130);
		assert!(
			exit.records.is_empty(),
			"a cancelled attempt is not a rejection: {:?}",
			exit.records
		);
	}

	#[derive(Debug, thiserror::Error)]
	#[error("provider rejected the request")]
	struct ProviderFailure;

	/// Host whose first model dispatch ends with the provider's typed error.
	struct ProviderFails {
		root: PathBuf,
	}

	impl AdwHost for ProviderFails {
		type Error = ProviderFailure;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, ProviderFailure> {
			Ok(Posture {
				write:    WriteScope::Unconfined,
				network:  NetworkScope::Unrestricted,
				approval: ApprovalScope::Write,
			})
		}

		fn dispatch<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
			_attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			_cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, ProviderFailure>> + Send + 'a {
			ready(Err(ProviderFailure))
		}
	}

	#[tokio::test]
	async fn a_provider_failure_settles_as_a_recorded_run_outcome() {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("plan.toml"),
			"name = \"plan\"\n\n[[phase]]\nname = \"plan\"\nkind = \"agent\"\nprompt = \"Plan it.\"\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "plan").expect("definition");
		let host = ProviderFails { root: project.path().to_path_buf() };

		let exit = run(&definition, 3, &host, &CancellationToken::new())
			.await
			.expect("provider failure settles as a recorded outcome");

		assert_eq!(exit.code, 1);
		assert_eq!(exit.records, vec![PhaseRecord {
			phase:               Str::new_static("plan"),
			attempt:             1,
			status:              PhaseStatus::Failed,
			decision:            Str::new_static("failed"),
			hint:                None,
			feedback:            Str::default(),
			confinement:         Some(Confinement::UnverifiedExternal),
			unconfined_programs: Vec::new(),
		}]);
		assert!(matches!(
			exit.status,
			RunStatus::Failed(PhaseFailure { phase, attempt: 1, source: ProviderFailure })
				if phase == Str::new_static("plan")
		));
	}

	#[derive(Debug, thiserror::Error)]
	#[error("child turn was interrupted")]
	struct CancelledHostError;

	/// Host whose child reports cancellation as a typed dispatch error.
	struct CancelledWithHostError {
		root: PathBuf,
	}

	impl AdwHost for CancelledWithHostError {
		type Error = CancelledHostError;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, CancelledHostError> {
			Ok(Posture {
				write:    WriteScope::Unconfined,
				network:  NetworkScope::Unrestricted,
				approval: ApprovalScope::Write,
			})
		}

		fn dispatch<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
			_attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, CancelledHostError>> + Send + 'a {
			cancel.cancel();
			ready(Err(CancelledHostError))
		}
	}

	#[tokio::test]
	async fn a_host_error_after_cancellation_settles_as_cancelled() {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("plan.toml"),
			"name = \"plan\"\n\n[[phase]]\nname = \"plan\"\nkind = \"agent\"\nprompt = \"Plan it.\"\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "plan").expect("definition");
		let host = CancelledWithHostError { root: project.path().to_path_buf() };

		let exit = run(&definition, 3, &host, &CancellationToken::new())
			.await
			.expect("cancelled run");

		assert!(matches!(exit.status, RunStatus::Cancelled));
		assert!(exit.records.is_empty());
		assert!(exit.records.is_empty());
	}

	struct RefusesBeforeDispatch {
		root: PathBuf,
	}

	impl AdwHost for RefusesBeforeDispatch {
		type Error = std::io::Error;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, std::io::Error> {
			Ok(CONFINED)
		}

		fn admit(&self, _phase: &Phase, _spec: &PhaseSpec) -> Result<(), std::io::Error> {
			Err(std::io::Error::other("untrusted workspace"))
		}

		fn dispatch<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
			_attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			_cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, std::io::Error>> + Send + 'a {
			ready(Err(std::io::Error::other("a refused phase was dispatched")))
		}
	}

	#[tokio::test]
	async fn a_phase_refused_before_dispatch_journals_no_dispatch() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		let host = RefusesBeforeDispatch { root: project.path().to_path_buf() };
		let exit = run_with_log(&definition, 2, &host, &CancellationToken::new(), Some(&mut log))
			.await
			.expect("a refusal is a run outcome, not an error");
		assert!(matches!(exit.status, RunStatus::Failed(_)), "{:?}", exit.status);
		assert_eq!(record_kinds(&path), ["start", "halt"], "a refused phase journaled a dispatch");
	}

	/// Reads its own journal from inside the dispatch it authorizes.
	struct ReadsJournalInDispatch {
		root:    PathBuf,
		journal: PathBuf,
	}

	impl AdwHost for ReadsJournalInDispatch {
		type Error = Infallible;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, Infallible> {
			Ok(CONFINED)
		}

		fn dispatch<'a>(
			&'a self,
			phase: &'a Phase,
			_spec: &'a PhaseSpec,
			attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			_cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
			let durable = RunLog::read(&self.journal)
				.expect("read")
				.iter()
				.any(|record| {
					matches!(record, RunRecord::Dispatch(dispatch)
					if dispatch.phase.as_str() == phase.name.as_str() && dispatch.attempt == attempt)
				});
			assert!(durable, "the host ran before its dispatch was journaled");
			ready(Ok(PhaseResult {
				accepted:     true,
				feedback:     Str::default(),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			}))
		}
	}

	#[tokio::test]
	async fn a_dispatch_is_journaled_before_its_host_runs() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		let host =
			ReadsJournalInDispatch { root: project.path().to_path_buf(), journal: path.clone() };
		let exit = run_with_log(&definition, 2, &host, &CancellationToken::new(), Some(&mut log))
			.await
			.expect("run");
		assert_eq!(exit.status, RunStatus::Accepted);
	}

	#[tokio::test]
	async fn run_journals_dispatch_settle_and_done_in_order() {
		let (project, definition) = two_phase_project();
		let host = Scripted::new(project.path(), CONFINED);
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		let exit = run_with_log(&definition, 2, &host, &CancellationToken::new(), Some(&mut log))
			.await
			.expect("run");
		assert_eq!(exit.status, RunStatus::Accepted);
		let kinds: Vec<&str> = RunLog::read(&path)
			.expect("read")
			.iter()
			.map(|record| match record {
				RunRecord::Start(_) => "start",
				RunRecord::Dispatch(_) => "dispatch",
				RunRecord::Settle(_) => "settle",
				RunRecord::Uncertain(_) => "uncertain",
				RunRecord::Halt(_) => "halt",
				RunRecord::Done(_) => "done",
				RunRecord::Review(_) => "review",
			})
			.collect();
		assert_eq!(kinds, ["start", "dispatch", "settle", "dispatch", "settle", "done"]);
	}

	#[tokio::test]
	async fn resume_continues_without_redispatching_a_settled_phase() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		log.append(&dispatch("build", CONFINED)).expect("dispatch");
		log.append(&settle("build")).expect("settle");
		log.append(&dispatch("review", CONFINED))
			.expect("open dispatch");
		drop(log);

		let (log, records) = RunLog::open(&path, definition.digest()).expect("open");
		let host = Scripted::new(project.path(), CONFINED);
		let exit = resume_from_log(&definition, 2, &host, &CancellationToken::new(), log, &records)
			.await
			.expect("resume");

		assert_eq!(exit.status, RunStatus::Accepted);
		assert_eq!(*host.seen.lock(), [(String::from("review"), 1)]);
		let events = records_to_replay_events(&RunLog::read(&path).expect("read"));
		let mut replayed = Run::new(definition.workflow().clone()).with_max_attempts(2);
		replay(&mut replayed, &events).expect("the resumed journal replays cleanly");
	}

	#[tokio::test]
	async fn resume_halts_on_an_open_dispatch_that_could_have_written() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		log.append(&dispatch("build", UNCONFINED))
			.expect("open dispatch");
		drop(log);

		let (log, records) = RunLog::open(&path, definition.digest()).expect("open");
		let host = Scripted::new(project.path(), UNCONFINED);
		let exit = resume_from_log(&definition, 2, &host, &CancellationToken::new(), log, &records)
			.await
			.expect("resume");

		assert_eq!(exit.status, RunStatus::Halted);
		assert!(host.seen.lock().is_empty(), "an uncertain attempt is never retried");
		let records = RunLog::read(&path).expect("read");
		assert!(matches!(&records[records.len() - 2], RunRecord::Uncertain(u) if u.attempt == 1));
		assert!(matches!(records.last(), Some(RunRecord::Halt(_))));
	}

	#[tokio::test]
	async fn a_cancelled_run_resumes() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		let cancel = CancellationToken::new();
		cancel.cancel();
		let host = Scripted::new(project.path(), CONFINED);
		let exit = run_with_log(&definition, 2, &host, &cancel, Some(&mut log))
			.await
			.expect("run");
		assert_eq!(exit.status, RunStatus::Cancelled);
		drop(log);

		let (log, records) = RunLog::open(&path, definition.digest()).expect("open");
		let exit = resume_from_log(&definition, 2, &host, &CancellationToken::new(), log, &records)
			.await
			.expect("resume");
		assert_eq!(exit.status, RunStatus::Accepted);
	}

	#[tokio::test]
	async fn resuming_a_finished_run_reports_it_without_dispatching() {
		let (project, definition) = two_phase_project();
		let path = project.path().join("run.oms");
		let mut log = RunLog::create(&path, start(&definition)).expect("create");
		let host = Scripted::new(project.path(), CONFINED);
		run_with_log(&definition, 2, &host, &CancellationToken::new(), Some(&mut log))
			.await
			.expect("run");
		drop(log);
		host.seen.lock().clear();

		let (log, records) = RunLog::open(&path, definition.digest()).expect("open");
		let exit = resume_from_log(&definition, 2, &host, &CancellationToken::new(), log, &records)
			.await
			.expect("resuming a finished run is not an error");
		assert_eq!(exit.status, RunStatus::Accepted);
		assert!(host.seen.lock().is_empty());
		assert_eq!(RunLog::read(&path).expect("read").len(), records.len(), "nothing appended");
	}

	#[test]
	fn posture_round_trips_through_its_journal_form() {
		for posture in [CONFINED, UNCONFINED] {
			assert_eq!(parse_posture(&encode_posture(posture)), Some(posture));
		}
		assert_eq!(parse_posture("unreported"), None);
	}

	const CONFINED: Posture = Posture {
		write:    WriteScope::ReadOnly,
		network:  NetworkScope::Disabled,
		approval: ApprovalScope::AlwaysAsk,
	};
	const UNCONFINED: Posture = Posture {
		write:    WriteScope::Unconfined,
		network:  NetworkScope::Unrestricted,
		approval: ApprovalScope::Write,
	};

	/// Accepts every phase and records what it was asked to dispatch.
	struct Scripted {
		root:    PathBuf,
		posture: Posture,
		seen:    std::sync::Arc<parking_lot::Mutex<Vec<(String, u32)>>>,
	}

	impl Scripted {
		fn new(root: &Path, posture: Posture) -> Self {
			Self {
				root: root.to_path_buf(),
				posture,
				seen: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
			}
		}
	}

	impl AdwHost for Scripted {
		type Error = Infallible;

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, Infallible> {
			Ok(self.posture)
		}

		fn dispatch<'a>(
			&'a self,
			phase: &'a Phase,
			_spec: &'a PhaseSpec,
			attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			_cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
			self
				.seen
				.lock()
				.push((phase.name.as_str().to_owned(), attempt));
			ready(Ok(PhaseResult {
				accepted:     true,
				feedback:     Str::default(),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			}))
		}
	}

	fn two_phase_project() -> (tempfile::TempDir, WorkflowDefinition) {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("flow.toml"),
			"name = \"flow\"\n\n[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \
			 \"b\"\n\n[[phase]]\nname = \"review\"\nkind = \"agent\"\nprompt = \"r\"\ndepends_on = \
			 [\"build\"]\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "flow").expect("definition");
		(project, definition)
	}

	fn start(definition: &WorkflowDefinition) -> omp_journal::runlog::RunStart {
		omp_journal::runlog::RunStart {
			run:                 Str::new_static("01JADWTEST0000000000000000"),
			workflow:            Str::new_static("flow"),
			workflow_digest:     Str::from(definition.digest()),
			input_digest:        Str::default(),
			max_attempts:        2,
			model:               Str::new_static("default"),
			model_explicit:      false,
			exec_policy:         Str::new_static("local-only"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new_static("/project"),
			workspace_head:      None,
			created:             Str::new_static("2026-11-12T00:00:00Z"),
			capabilities:        Vec::new(),
		}
	}

	fn dispatch(phase: &'static str, posture: Posture) -> RunRecord {
		RunRecord::Dispatch(PhaseDispatch {
			phase:               Str::new_static(phase),
			attempt:             1,
			inputs:              Vec::new(),
			executor:            Str::new_static("native"),
			posture:             encode_posture(posture),
			effects:             Vec::new(),
			confinement:         Some(Confinement::OmpConfined),
			unconfined_programs: Vec::new(),
			confinement_basis:   Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
		})
	}

	/// A read-only posture shows that an attempt changed nothing only when omp
	/// enforced it. A journal without the state, or somebody else's claim, does
	/// not.
	#[test]
	fn only_an_attempt_that_omp_confined_is_known_to_have_had_no_effect() {
		let RunRecord::Dispatch(confined) = dispatch("plan", CONFINED) else {
			panic!("a dispatch");
		};
		assert!(had_no_effect(&confined, true));
		// An older omp did not verify the state of a model phase.
		let unmarked = PhaseDispatch { confinement_basis: None, ..confined.clone() };
		assert!(!had_no_effect(&unmarked, true));
		assert!(had_no_effect(&unmarked, false), "control: a command");
		for confinement in [
			None,
			Some(Confinement::Unconfined),
			Some(Confinement::PartlyConfined),
			Some(Confinement::IndependentlyConfined),
			Some(Confinement::UnverifiedExternal),
		] {
			let attempt = PhaseDispatch { confinement, ..confined.clone() };
			assert!(!had_no_effect(&attempt, true), "{confinement:?}");
		}
	}

	/// A phase that requires isolation gets none from a host that has not
	/// verified any, and nothing runs before the refusal.
	#[test]
	fn a_phase_that_requires_isolation_refuses_an_unverified_host() {
		use futures::FutureExt as _;

		struct Claims {
			root: PathBuf,
		}
		impl AdwHost for Claims {
			type Error = Infallible;

			fn project_root(&self) -> &Path {
				&self.root
			}

			fn posture(&self) -> Result<Posture, Infallible> {
				Ok(CONFINED)
			}

			fn dispatch<'a>(
				&'a self,
				_phase: &'a Phase,
				_spec: &'a PhaseSpec,
				_attempt: u32,
				_correction: Option<&'a Str>,
				_inputs: &'a [SelectedInput],
				_cancel: &'a CancellationToken,
			) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
				std::future::pending()
			}
		}

		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("flow.toml"),
			"[[phase]]\nname = \"plan\"\nkind = \"agent\"\nprompt = \"Plan it.\"\n\n[[phase]]\nname \
			 = \"check\"\nkind = \"code\"\ncommand = [\"true\"]\ndepends_on = \
			 [\"plan\"]\n[phase.requires]\nwrite = \"workspace-write\"\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "flow").expect("definition");
		let host = Claims { root: project.path().to_path_buf() };
		let exit = run(&definition, 1, &host, &CancellationToken::new())
			.now_or_never()
			.expect("nothing was dispatched")
			.expect("a recorded outcome");
		assert!(matches!(exit.status, RunStatus::Blocked), "{:?}", exit.status);
		let reason = exit.reason.expect("a reason");
		assert!(
			reason.contains("`check` cannot run") && reason.contains("unverified-external"),
			"{reason}"
		);
	}

	fn settle(phase: &'static str) -> RunRecord {
		RunRecord::Settle(PhaseSettle {
			phase:        Str::new_static(phase),
			attempt:      1,
			status:       SettleStatus::Accepted,
			feedback:     Str::default(),
			verdict:      None,
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			texts:        Vec::new(),
			facts:        None,
		})
	}

	#[allow(
		clippy::unnecessary_wraps,
		reason = "the host factory is fallible by signature; this test host never fails"
	)]
	fn opened(
		host: Scripted,
		trust: WorkspaceTrust,
	) -> Result<resume::OpenedHost<Scripted>, Infallible> {
		Ok(resume::OpenedHost { host, trust })
	}

	fn resume_request<'a>(
		run: resume::RunRef<'a>,
		project: &'a Path,
		require_trusted: bool,
	) -> resume::ResumeRequest<'a> {
		resume::ResumeRequest { run, project, require_trusted, approval_ceiling: None }
	}

	#[tokio::test]
	async fn adw_resume_refuses_an_invalid_or_unknown_run_id_before_any_host_opens() {
		let (project, _definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let cancel = CancellationToken::new();
		let reached = std::cell::Cell::new(false);

		let invalid = resume::resume(
			resume_request(
				resume::RunRef::Id { runs_dir: &runs, id: "../escape" },
				project.path(),
				false,
			),
			|_| {
				reached.set(true);
				opened(Scripted::new(project.path(), CONFINED), WorkspaceTrust::Trusted)
			},
			&cancel,
		)
		.await;
		assert!(matches!(invalid, Err(resume::ResumeError::InvalidRunId(_))), "{invalid:?}");

		let unknown = resume::resume(
			resume_request(
				resume::RunRef::Id { runs_dir: &runs, id: "01JMISSING0000000000000000" },
				project.path(),
				false,
			),
			|_| {
				reached.set(true);
				opened(Scripted::new(project.path(), CONFINED), WorkspaceTrust::Trusted)
			},
			&cancel,
		)
		.await;
		assert!(matches!(unknown, Err(resume::ResumeError::UnknownRun { .. })), "{unknown:?}");
		assert!(!reached.get(), "a refused run id opens no host");
	}

	/// A declared effect reaches the dispatch record under the key the log's run
	/// id and the attempt derive (ADR 0051 D5). Without a log nothing is keyed.
	#[tokio::test]
	async fn a_declared_effect_is_recorded_with_its_derived_key_on_dispatch() {
		let project = tempfile::tempdir().expect("project");
		let directory = project.path().join(WORKFLOWS_DIR);
		fs::create_dir_all(&directory).expect("workflow directory");
		fs::write(
			directory.join("ship.toml"),
			"name = \"ship\"\n\n[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \
			 \"b\"\neffects = [\"pr.create\"]\n",
		)
		.expect("workflow file");
		let definition = definition::load(project.path(), "ship").expect("definition");
		let run = "01JADWTEST0000000000000000";
		let journal = project.path().join("run.oms");
		let mut log = RunLog::create(&journal, start(&definition)).expect("create");
		run_with_log(
			&definition,
			2,
			&Scripted::new(project.path(), CONFINED),
			&CancellationToken::new(),
			Some(&mut log),
		)
		.await
		.expect("run");
		drop(log);
		let dispatches: Vec<PhaseDispatch> = RunLog::read(&journal)
			.expect("read")
			.into_iter()
			.filter_map(|record| match record {
				RunRecord::Dispatch(dispatch) => Some(dispatch),
				_ => None,
			})
			.collect();
		assert_eq!(dispatches.len(), 1);
		assert_eq!(dispatches[0].effects, vec![EffectKey::derive(run, "build", 1, "pr.create")]);
	}

	#[tokio::test]
	async fn adw_resume_reports_a_finished_run_without_dispatching() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		let mut log = RunLog::create(&journal, start(&definition)).expect("create");
		run_with_log(
			&definition,
			2,
			&Scripted::new(project.path(), CONFINED),
			&CancellationToken::new(),
			Some(&mut log),
		)
		.await
		.expect("run");
		drop(log);
		let recorded = RunLog::read(&journal).expect("read").len();

		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let outcome = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await
		.expect("a finished run is not an error");
		assert!(
			matches!(outcome, resume::ResumeOutcome::Finished { accepted: true, .. }),
			"{outcome:?}"
		);
		assert!(seen.lock().is_empty(), "a finished run dispatches nothing");
		assert_eq!(RunLog::read(&journal).expect("read").len(), recorded, "nothing is appended");
	}

	#[tokio::test]
	async fn adw_resume_refuses_an_untrusted_workspace_before_any_phase_dispatches() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		drop(RunLog::create(&journal, start(&definition)).expect("create"));
		let recorded = RunLog::read(&journal).expect("read").len();

		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let refused = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Untrusted),
			&CancellationToken::new(),
		)
		.await;
		assert!(matches!(refused, Err(resume::ResumeError::UntrustedWorkspace)), "{refused:?}");
		assert!(seen.lock().is_empty(), "no phase dispatches in an untrusted workspace");
		assert_eq!(RunLog::read(&journal).expect("read").len(), recorded, "nothing is appended");
	}

	#[tokio::test]
	async fn adw_resume_refuses_a_changed_definition_before_any_phase_dispatches() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		drop(RunLog::create(&journal, start(&definition)).expect("create"));
		let recorded = RunLog::read(&journal).expect("read").len();

		// The run started from the original text; editing the prompt changes the
		// definition's digest, so resume must refuse before any phase dispatches.
		fs::write(
			project.path().join(WORKFLOWS_DIR).join("flow.toml"),
			r#"name = "flow"

[[phase]]
name = "build"
kind = "agent"
prompt = "changed"

[[phase]]
name = "review"
kind = "agent"
prompt = "r"
depends_on = ["build"]
"#,
		)
		.expect("edit workflow");

		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let refused = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await;
		assert!(matches!(refused, Err(resume::ResumeError::DigestMismatch { .. })), "{refused:?}");
		assert!(seen.lock().is_empty(), "a changed definition dispatches nothing");
		assert_eq!(RunLog::read(&journal).expect("read").len(), recorded, "nothing is appended");
	}

	#[tokio::test]
	async fn adw_resume_continues_a_halted_run_through_the_shared_path() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		let mut log = RunLog::create(&journal, start(&definition)).expect("create");
		log.append(&dispatch("build", CONFINED)).expect("dispatch");
		log.append(&settle("build")).expect("settle");
		log.append(&RunRecord::Halt(RunHalt {
			reason:  Str::new_static("stopped by the operator"),
			refusal: None,
			cause:   None,
			facts:   None,
			texts:   Vec::new(),
			phase:   None,
			attempt: None,
		}))
		.expect("halt");
		drop(log);

		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let outcome = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await
		.expect("the halted run resumes");
		let exit = match outcome {
			resume::ResumeOutcome::Resumed { exit, .. } => exit,
			other => panic!("the halted run was not resumed: {other:?}"),
		};
		assert_eq!(exit.status, RunStatus::Accepted);
		assert_eq!(*seen.lock(), [(String::from("review"), 1)]);
		let events = records_to_replay_events(&RunLog::read(&journal).expect("read"));
		let mut replayed = Run::new(definition.workflow().clone()).with_max_attempts(2);
		replay(&mut replayed, &events).expect("the resumed journal replays cleanly");
	}

	#[tokio::test]
	async fn adw_resume_refuses_host_approval_above_the_request_ceiling() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		drop(RunLog::create(&journal, start(&definition)).expect("create"));
		let recorded = RunLog::read(&journal).expect("read").len();

		let host = Scripted::new(project.path(), UNCONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let mut request =
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true);
		request.approval_ceiling = Some(ApprovalScope::AlwaysAsk);
		let refused = resume::resume(
			request,
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await;
		assert!(
			matches!(
				refused,
				Err(resume::ResumeError::ApprovalExceedsCeiling {
					host:    ApprovalScope::Write,
					ceiling: ApprovalScope::AlwaysAsk,
				})
			),
			"{refused:?}"
		);
		assert!(seen.lock().is_empty(), "the refused host dispatches nothing");
		assert_eq!(RunLog::read(&journal).expect("read").len(), recorded, "nothing is appended");

		let host = Scripted::new(project.path(), CONFINED);
		let mut request =
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true);
		request.approval_ceiling = Some(ApprovalScope::Write);
		let allowed = resume::resume(
			request,
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await
		.expect("approval within the ceiling resumes");
		assert!(matches!(allowed, resume::ResumeOutcome::Resumed { .. }), "{allowed:?}");
	}

	/// Cancels the run from inside its first dispatch and reports the phase
	/// killed, under a posture with no possible effects so the attempt can be
	/// dispatched again.
	struct CancelOnFirstDispatch {
		root: PathBuf,
	}

	impl AdwHost for CancelOnFirstDispatch {
		type Error = Infallible;

		fn confinement<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
		) -> impl Future<Output = Result<Confinement, Infallible>> + Send + 'a {
			ready(Ok(Confinement::OmpConfined))
		}

		fn project_root(&self) -> &Path {
			&self.root
		}

		fn posture(&self) -> Result<Posture, Infallible> {
			Ok(CONFINED)
		}

		fn dispatch<'a>(
			&'a self,
			_phase: &'a Phase,
			_spec: &'a PhaseSpec,
			_attempt: u32,
			_correction: Option<&'a Str>,
			_inputs: &'a [SelectedInput],
			cancel: &'a CancellationToken,
		) -> impl Future<Output = Result<PhaseResult, Infallible>> + Send + 'a {
			cancel.cancel();
			ready(Ok(PhaseResult {
				accepted:     false,
				feedback:     Str::new_static("killed"),
				verdict:      None,
				independent:  None,
				independence: None,
				reason:       None,
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			}))
		}
	}

	/// The journal's record kinds, in order.
	fn record_kinds(path: &Path) -> Vec<&'static str> {
		RunLog::read(path)
			.expect("read")
			.iter()
			.map(|record| match record {
				RunRecord::Start(_) => "start",
				RunRecord::Dispatch(_) => "dispatch",
				RunRecord::Settle(_) => "settle",
				RunRecord::Uncertain(_) => "uncertain",
				RunRecord::Halt(_) => "halt",
				RunRecord::Done(_) => "done",
				RunRecord::Review(_) => "review",
			})
			.collect()
	}

	/// A review record between a dispatch and its settle is not a phase
	/// transition, so the replay events are the same with or without it (ADR
	/// 0082 S3).
	#[test]
	fn review_records_do_not_disturb_phase_replay() {
		let binding = ReviewBinding {
			baseline:  Revision::parse(&"a".repeat(40)).expect("revision"),
			candidate: Revision::parse(&"b".repeat(40)).expect("revision"),
		};
		let review = RunRecord::Review(ReviewEvent::DispositionDecided(DispositionDecided {
			session: ReviewSessionId::from("S-1"),
			binding,
			decision: ReviewDecision::Revise,
		}));
		let plain = [dispatch("build", UNCONFINED), settle("build")];
		let with_review = [dispatch("build", UNCONFINED), review, settle("build")];
		let events = records_to_replay_events(&plain);
		assert_eq!(events.len(), 2);
		assert_eq!(records_to_replay_events(&with_review), events);
	}

	#[tokio::test]
	async fn adw_resume_cancelled_before_dispatch_dispatches_nothing_and_resumes_later() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		drop(RunLog::create(&journal, start(&definition)).expect("create"));

		let cancelled = CancellationToken::new();
		cancelled.cancel();
		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let outcome = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Trusted),
			&cancelled,
		)
		.await
		.expect("a cancelled resume is not an error");
		let (exit, cancelled) = match outcome {
			resume::ResumeOutcome::Resumed { exit, cancelled, .. } => (exit, cancelled),
			other => panic!("the resume was not started: {other:?}"),
		};
		assert_eq!(exit.status, RunStatus::Cancelled);
		assert_eq!(cancelled, Some(resume::CancelledAt::BeforeAnyPhase));
		assert!(seen.lock().is_empty(), "a cancelled resume dispatches nothing");
		assert_eq!(record_kinds(&journal), ["start", "halt"], "nothing but the halt is appended");

		let host = Scripted::new(project.path(), CONFINED);
		let seen = std::sync::Arc::clone(&host.seen);
		let outcome = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| opened(host, WorkspaceTrust::Trusted),
			&CancellationToken::new(),
		)
		.await
		.expect("the cancelled log resumes");
		let exit = match outcome {
			resume::ResumeOutcome::Resumed { exit, .. } => exit,
			other => panic!("the resume was not started: {other:?}"),
		};
		assert_eq!(exit.status, RunStatus::Accepted);
		assert_eq!(*seen.lock(), [(String::from("build"), 1), (String::from("review"), 1)]);
	}

	#[tokio::test]
	async fn adw_resume_cancelled_mid_phase_dispatches_no_further_phase() {
		let (project, definition) = two_phase_project();
		let runs = project.path().join("runs");
		fs::create_dir_all(&runs).expect("runs directory");
		let id = "01JADWTEST0000000000000000";
		let journal = runs.join(format!("{id}.oms"));
		drop(RunLog::create(&journal, start(&definition)).expect("create"));

		let host = CancelOnFirstDispatch { root: project.path().to_path_buf() };
		let outcome = resume::resume(
			resume_request(resume::RunRef::Id { runs_dir: &runs, id }, project.path(), true),
			|_| Ok::<_, Infallible>(resume::OpenedHost { host, trust: WorkspaceTrust::Trusted }),
			&CancellationToken::new(),
		)
		.await
		.expect("a cancelled resume is not an error");
		let (exit, cancelled) = match outcome {
			resume::ResumeOutcome::Resumed { exit, cancelled, .. } => (exit, cancelled),
			other => panic!("the resume was not started: {other:?}"),
		};
		assert_eq!(exit.status, RunStatus::Cancelled);
		assert_eq!(
			cancelled,
			Some(resume::CancelledAt::Interrupted {
				phase:            Str::new_static("build"),
				attempt:          1,
				may_have_effects: false,
			})
		);
		assert_eq!(
			record_kinds(&journal),
			["start", "dispatch", "halt"],
			"the cancelled build stays in flight; review is never dispatched"
		);
	}
}
