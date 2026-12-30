//! Resume-time reconciliation (ADR 0051 D5, R1).
//!
//! A phase with a `dispatch` and no `settle` is uncertain: the process died
//! somewhere between the two appends, so the effects the attempt declared may
//! or may not have happened. [`resume_with`] asks the system that owns each
//! effect, through the reconciler registered under the effect's name, and acts
//! on what all of them say together (R1's all-or-none rule):
//!
//! - none happened: the attempt is dispatched again with the same ordinal and
//!   spends no budget, so a retried effect reuses its idempotency key;
//! - all happened: the host's gates settle the attempt from the evidence
//!   ([`AdwHost::settle_recovered`]); an effect that happened is never accepted
//!   because it happened (D9);
//! - anything else, or a host with no gate: a human decides, and the run halts
//!   in a resumable state.
use std::error::Error as StdError;

use omp_adw::{Outcome, Phase, PhaseName, Run, replay};
use omp_core::{Str, sf};
use omp_journal::{
	diagnostic::name as name_of,
	failure::StopCause,
	runlog::{
		CapabilityRefusal, EffectKey, PhaseDispatch, PhaseUncertain, RunHalt, RunLog, RunRecord,
	},
};
use tokio_util::sync::CancellationToken;

use super::{
	AdwHost, Error, PhaseRecord, PhaseResult, PhaseStatus, RunExit, RunStatus, WorkflowDefinition,
	blocked, describe, drive,
	failpoint::{self, Failpoint, Failpoints},
	had_no_effect, halt, halted, is_model_phase, needs_isolation, open_dispatch,
	reconcile::{
		EffectContext, EffectSettlement, ReconcilerRegistry, Reconciliation, settle_effects,
	},
	recorded_uncertain,
	texts::{self, Draft, EvidenceConfig, Job},
};

/// What resume may use to decide an attempt that was dispatched and never
/// settled. The default registers no reconciler and no failpoint.
#[derive(Clone, Copy, Default)]
pub struct Recovery<'a> {
	/// Reconcilers by effect name. `None` registers none, so an attempt that
	/// declared an effect needs a human.
	pub reconcilers: Option<&'a ReconcilerRegistry>,
	/// Crash points for the resumed run, so a test can kill recovery itself
	/// (ADR 0051 R6). Production passes `None`.
	pub failpoints:  Option<&'a dyn Failpoints>,
}

/// What resume does with the attempt that was dispatched and never settled.
enum Decision {
	/// Dispatch the same attempt again; it spends no budget.
	Redispatch,
	/// The host's gate settled the attempt from the evidence.
	Settle(PhaseResult),
	/// A human decides; the reason is recorded and the run halts.
	NeedsHuman(Stop),
}

/// Why resume cannot decide an attempt.
struct Stop {
	cause:   StopCause,
	/// For the operator of this process.
	reason:  Str,
	/// Whether `reason` says more than the journal records in fields.
	details: bool,
}

/// What recovery settled, so the resumed run reports it with its own phases.
struct Recovered {
	record: PhaseRecord,
	halted: bool,
}

/// Resumes a run from its journal, reconciling the attempt that was dispatched
/// and never settled (ADR 0051 D5, R1).
///
/// The recorded dispatches and settles are replayed into a fresh engine, which
/// then continues. An attempt dispatched and never settled is decided by
/// [`Recovery`]:
///
/// - it could not have had an effect (a read-only posture with networking
///   disabled, and no declared effect): dispatched again, same ordinal;
/// - it declared effects: each is reconciled through its registered reconciler,
///   and the results settle together (all happened, none happened, or a human
///   decides);
/// - it declared none but could have written: uncertain, never retried.
///
/// A human decision records `adw.phase.uncertain` and `adw.run.halt`,
/// dispatches nothing, and leaves the run resumable.
///
/// A phase that passed keeps its result, with one exception: a phase that
/// requires isolation and whose journal does not show it blocks the run.
///
/// # Errors
///
/// [`Error::Replay`] when the journal disagrees with the workflow,
/// [`Error::Crashed`] when a failpoint stops the process, and the errors of
/// [`super::run_with_log`].
pub async fn resume_with<H: AdwHost>(
	definition: &WorkflowDefinition,
	max_attempts: u32,
	host: &H,
	cancel: &CancellationToken,
	mut log: RunLog,
	records: &[RunRecord],
	recovery: Recovery<'_>,
) -> Result<RunExit<H::Error>, Error<H::Error>> {
	// A journal that already ended in `Done` is final: report its outcome
	// without dispatching, since the log refuses any further append.
	if let Some(RunRecord::Done(done)) = records.last() {
		if done.accepted
			&& let Some(unproven) =
				unproven_pass(definition.workflow().phases().iter().map(AsRef::as_ref), records)
		{
			return Ok(RunExit {
				code:    1,
				status:  RunStatus::Blocked,
				records: Vec::new(),
				notices: vec![unproven.reason.clone()],
				reason:  Some(unproven.reason),
			});
		}
		return Ok(if done.accepted {
			RunExit {
				code:    0,
				status:  RunStatus::Accepted,
				records: Vec::new(),
				reason:  None,
				notices: Vec::new(),
			}
		} else {
			halted(Vec::new(), Some(Str::new_static("the recorded run already ended rejected")))
		});
	}
	let posture = host.posture().map_err(Error::Posture)?;
	let mut run = Run::new(definition.workflow().clone())
		.with_max_attempts(max_attempts)
		.with_posture(posture);
	let evidence = host.evidence();
	texts::date_old_run(&log, &evidence, records);
	let corrections = texts::replayed(&log, &evidence, records).await;
	let replayed = replay(&mut run, &corrections.events)?;
	let mut recovered = None;
	if let Some((phase, attempt)) = replayed.in_flight {
		let dispatch = open_dispatch(records, &phase, attempt);
		let decision = if ended_refused(records) {
			Decision::Redispatch
		} else {
			decide(host, definition, &recovery, log.run_id(), &phase, attempt, dispatch).await
		};
		match decision {
			Decision::Redispatch => run.interrupt(&phase)?,
			Decision::Settle(result) => {
				recovered = Some(
					settle_attempt(
						&mut log,
						&mut run,
						&phase,
						attempt,
						result,
						dispatch,
						recovery.failpoints,
						&evidence,
					)
					.await?,
				);
			},
			Decision::NeedsHuman(Stop { cause, reason, details }) => {
				if !recorded_uncertain(records, &phase, attempt) {
					let drafts = if details {
						vec![Draft::detail(reason.as_str())]
					} else {
						Vec::new()
					};
					let job = Job::new(&log, &evidence, phase.as_str(), attempt, drafts);
					let texts = job.keep().await;
					log.append(&RunRecord::Uncertain(PhaseUncertain {
						phase: Str::new(phase.as_str()),
						attempt,
						reason: Str::new_static(cause.sentence()),
						cause: Some(cause),
						facts: None,
						texts,
					}))?;
				}
				log.append(&RunRecord::Halt(halt(cause, phase.as_str(), Some(attempt))))?;
				return Ok(halted(Vec::new(), Some(reason)));
			},
		}
	}
	let passed = run.snapshot().phases;
	let passed = definition
		.workflow()
		.phases()
		.iter()
		.zip(&passed)
		.filter(|(_, state)| state.status == omp_adw::PhaseStatus::Passed)
		.map(|(phase, _)| phase.as_ref());
	if let Some(unproven) = unproven_pass(passed, records) {
		let recovered = recovered
			.into_iter()
			.map(|recovered| recovered.record)
			.collect();
		let record = RunHalt {
			refusal: Some(unproven.refusal),
			..halt(StopCause::PassNotProven, &unproven.phase, None)
		};
		let mut exit = blocked(&mut Some(&mut log), recovered, unproven.reason.clone(), record)?;
		exit.notices.push(unproven.reason);
		return Ok(exit);
	}
	let owed: Vec<Str> = corrections
		.lost
		.iter()
		.map(|lost| lost.phase.clone())
		.collect();
	// Only a notice that a phase still waits for says something to a person.
	let waiting = run.snapshot().phases;
	let notices = corrections
		.lost
		.iter()
		.filter(|lost| {
			waiting
				.iter()
				.any(|state| state.correction.as_ref() == Some(&lost.notice))
		})
		.map(|lost| texts::person_notice(&lost.notice, lost.cause))
		.collect();
	let mut exit =
		drive(definition, max_attempts, host, cancel, Some(&mut log), run, recovery.failpoints, owed)
			.await?;
	exit.notices = notices;
	if let Some(recovered) = recovered {
		if recovered.halted && exit.reason.is_none() {
			exit.reason = Some(Str::from(format!(
				"recovered phase `{}` attempt {} was rejected and halts the run",
				recovered.record.phase.as_str(),
				recovered.record.attempt
			)));
		}
		exit.records.insert(0, recovered.record);
	}
	Ok(exit)
}

/// Why a run cannot build on a phase that its journal calls passed.
struct UnprovenPass {
	phase:   Str,
	reason:  Str,
	refusal: CapabilityRefusal,
}

/// The first of the `passed` phases that requires isolation and whose journal
/// does not show that omp enforced it for the attempt that passed.
///
/// The phase does not run again: without a boundary the attempt can have
/// changed anything, and resume never repeats such an attempt.
fn unproven_pass<'a>(
	passed: impl IntoIterator<Item = &'a Phase>,
	records: &[RunRecord],
) -> Option<UnprovenPass> {
	passed
		.into_iter()
		.filter(|phase| needs_isolation(phase.requires))
		.find_map(|phase| {
			let name = phase.name.as_str();
			let attempt = records.iter().rev().find_map(|record| match record {
				RunRecord::Dispatch(dispatch) if dispatch.phase == name => Some(dispatch),
				_ => None,
			});
			if attempt.is_some_and(|attempt| attempt.isolated_in(is_model_phase(phase))) {
				return None;
			}
			let recorded = match attempt {
				Some(PhaseDispatch {
					confinement: Some(state),
					confinement_basis,
					unconfined_programs,
					..
				}) => {
					if state.isolates() && confinement_basis.is_none() {
						sf!("{state}, which an older omp recorded without verifying it,")
					} else if unconfined_programs.is_empty() {
						sf!("{state}")
					} else {
						let beside: Vec<_> = unconfined_programs
							.iter()
							.map(|program| name_of(program))
							.collect();
						sf!("{state} (beside the sandbox: {})", beside.join(", "))
					}
				},
				_ => Str::new_static("no confinement"),
			};
			Some(UnprovenPass {
				phase:   Str::new(name),
				reason:  sf!(
					"phase `{}` requires isolation, but the journal records {recorded} for the attempt \
					 that passed, so omp does not count it. omp does not run the phase again either, \
					 because that attempt may have changed something. Start a new run.",
					name_of(name)
				),
				refusal: CapabilityRefusal {
					capability:  Str::new_static("isolation"),
					target:      Some(recorded),
					enforced_by: Str::new_static("host"),
					key:         None,
				},
			})
		})
}

/// Whether the last dispatched attempt is known to have ended in a refusal that
/// lets it run again: the record right after its dispatch says so, and it
/// either started no command or declared no effect that it could have had
/// before.
///
/// A run that stops for a missing capability before it dispatches writes the
/// same record. Behind an open dispatch it only does so once an earlier resume
/// decided that the attempt may run again.
fn ended_refused(records: &[RunRecord]) -> bool {
	let last = records
		.iter()
		.rposition(|record| matches!(record, RunRecord::Dispatch(_)));
	match last.map(|index| &records[index..]) {
		Some(
			[
				RunRecord::Dispatch(dispatch),
				RunRecord::Halt(RunHalt { refusal: Some(refusal), .. }),
				..,
			],
		) => refusal.enforced_by == "host" || dispatch.effects.is_empty(),
		_ => false,
	}
}

/// Decides one attempt that was dispatched and never settled.
async fn decide<H: AdwHost>(
	host: &H,
	definition: &WorkflowDefinition,
	recovery: &Recovery<'_>,
	run_id: &str,
	phase: &PhaseName,
	attempt: u32,
	dispatch: Option<&PhaseDispatch>,
) -> Decision {
	let unknown = |detail: &str| {
		Decision::NeedsHuman(Stop {
			cause:   StopCause::EffectsUnknown,
			reason:  Str::from(format!(
				"phase `{}` attempt {attempt} was dispatched and never settled; its effects are \
				 unknown{detail}",
				phase.as_str()
			)),
			details: !detail.is_empty(),
		})
	};
	let Some(dispatch) = dispatch else {
		return unknown("");
	};
	let model_phase = definition
		.workflow()
		.phases()
		.iter()
		.any(|declared| declared.name == *phase && is_model_phase(declared));
	if had_no_effect(dispatch, model_phase) {
		return Decision::Redispatch;
	}
	if dispatch.effects.is_empty() {
		return unknown("");
	}
	let mut results = Vec::with_capacity(dispatch.effects.len());
	for effect in &dispatch.effects {
		let context = EffectContext {
			run: Str::new(run_id),
			phase: Str::new(phase.as_str()),
			attempt,
			effect: effect.effect.clone(),
		};
		results.push(
			match recovery
				.reconcilers
				.and_then(|registry| registry.get(effect.effect.as_str()))
			{
				Some(reconciler) => reconciler.reconcile(&effect.key, &context).await,
				// A recorded effect nobody can reconcile is unknown, never
				// assumed absent: retrying it could repeat the effect.
				None => Reconciliation::Unknown,
			},
		);
	}
	match settle_effects(&results) {
		EffectSettlement::NotHappened => Decision::Redispatch,
		EffectSettlement::Happened(evidence) => {
			settle_from_evidence(host, definition, phase, attempt, &evidence).await
		},
		EffectSettlement::NoEffects | EffectSettlement::NeedsHuman => {
			unknown(&format!(" ({})", summarize(&dispatch.effects, &results)))
		},
	}
}

/// Asks the host's gates to settle an attempt whose every effect happened.
async fn settle_from_evidence<H: AdwHost>(
	host: &H,
	definition: &WorkflowDefinition,
	phase: &PhaseName,
	attempt: u32,
	evidence: &[Str],
) -> Decision {
	let listed = evidence
		.iter()
		.map(Str::as_str)
		.collect::<Vec<_>>()
		.join(", ");
	let Some(spec) = definition.spec(phase) else {
		return Decision::NeedsHuman(Stop {
			cause:   StopCause::NoExecutionDetail,
			reason:  Str::from(format!(
				"phase `{}` attempt {attempt} carries no execution detail to settle from its evidence \
				 ({listed})",
				phase.as_str()
			)),
			details: true,
		});
	};
	match host
		.settle_recovered(phase.as_str(), spec, attempt, evidence)
		.await
	{
		Ok(Some(result)) => Decision::Settle(result),
		Ok(None) => Decision::NeedsHuman(Stop {
			cause:   StopCause::NotSettledFromEvidence,
			reason:  Str::from(format!(
				"phase `{}` attempt {attempt} was dispatched and never settled; its effects happened \
				 (evidence: {listed}) but no gate settled them",
				phase.as_str()
			)),
			details: true,
		}),
		Err(error) => Decision::NeedsHuman(Stop {
			cause:   StopCause::NotSettledFromEvidence,
			// lintx-allow: error-format human-facing halt reason; rendered once at this boundary
			reason:  Str::from(format!(
				"phase `{}` attempt {attempt} was dispatched and never settled; its effects happened \
				 (evidence: {listed}) but the host could not settle them: {error}",
				phase.as_str()
			)),
			details: true,
		}),
	}
}

/// Journals the settle the host's gate decided, then applies it to the run
/// exactly as the driver loop does for an attempt it ran itself.
async fn settle_attempt<E: StdError + 'static>(
	log: &mut RunLog,
	run: &mut Run,
	phase: &PhaseName,
	attempt: u32,
	result: PhaseResult,
	dispatch: Option<&PhaseDispatch>,
	failpoints: Option<&dyn Failpoints>,
	evidence: &EvidenceConfig,
) -> Result<Recovered, Error<E>> {
	let (mut settle, drafts) = texts::settle(phase.as_str(), attempt, &result);
	let kept = Job::new(log, evidence, phase.as_str(), attempt, drafts)
		.keep()
		.await;
	texts::refer(&mut settle, kept);
	log.append(&RunRecord::Settle(settle))?;
	failpoint::crash(failpoints, Failpoint::AfterSettleAppend)?;
	let outcome = if result.accepted {
		run.accept(phase)?
	} else {
		run.reject(phase, result.feedback.clone())?
	};
	Ok(Recovered {
		halted: matches!(outcome, Outcome::Halted { .. }),
		record: PhaseRecord {
			phase: Str::new(phase.as_str()),
			attempt,
			status: if result.accepted {
				PhaseStatus::Accepted
			} else {
				PhaseStatus::Rejected
			},
			decision: describe(&outcome),
			hint: None,
			feedback: result.feedback,
			confinement: dispatch.and_then(|dispatch| dispatch.confinement),
			unconfined_programs: dispatch
				.map(|dispatch| dispatch.unconfined_programs.clone())
				.unwrap_or_default(),
		},
	})
}

/// One line naming what each effect's reconciler found, for the operator.
fn summarize(effects: &[EffectKey], results: &[Reconciliation]) -> String {
	effects
		.iter()
		.zip(results)
		.map(|(effect, result)| {
			let found = match result {
				Reconciliation::Happened(_) => "happened",
				Reconciliation::NotHappened => "not happened",
				Reconciliation::Unknown => "unknown",
			};
			format!("{}: {found}", effect.effect.as_str())
		})
		.collect::<Vec<_>>()
		.join(", ")
}
