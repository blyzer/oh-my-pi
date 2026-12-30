//! The record vocabulary and writer of an ADW run journal (ADR 0051 S1 to S3,
//! and the review records of ADR 0082 S3).
//!
//! A run journal is a normal journal file whose vocabulary is widened with the
//! [`vocabulary`] kinds. The first record is always [`RunStart`]; every later
//! entry names the previous one in `by`, so the file is a linear chain, and a
//! finished run (a [`RunDone`] or [`RunHalt`] record) accepts nothing more.

use std::path::Path;

use omp_core::{Str, hash32::Hasher};
use omp_review::ReviewEvent;
use serde::{Deserialize, Serialize};
use strum::IntoStaticStr;
use thiserror::Error;

use crate::{
	Entry, EntryDraft, EntryId, Journal, JournalError, Kind, KindError, Vocabulary,
	evidence::TextRef,
	failure::{FailureFacts, StopCause},
	idempotency::IdempotencyKey,
	kind::JOURNAL,
	retention::RetentionStart,
};

/// `adw.run.start@1`: the first record of a run journal.
pub const RUN_START: &str = "adw.run.start";
/// `adw.phase.dispatch@1`: a phase attempt was committed to run, before it
/// started.
pub const PHASE_DISPATCH: &str = "adw.phase.dispatch";
/// `adw.phase.settle@1`: a phase attempt finished and its result was decided.
pub const PHASE_SETTLE: &str = "adw.phase.settle";
/// `adw.phase.uncertain@1`: recovery found a dispatch with no settle.
pub const PHASE_UNCERTAIN: &str = "adw.phase.uncertain";
/// `adw.run.halt@1`: the run stopped without finishing.
pub const RUN_HALT: &str = "adw.run.halt";
/// `adw.run.done@1`: the run reached a terminal outcome.
pub const RUN_DONE: &str = "adw.run.done";
/// `review.session.opened@1`: a review session began (ADR 0082 S3).
pub const REVIEW_SESSION_OPENED: &str = "review.session.opened";
/// `review.finding.recorded@1`: a reviewer raised a finding.
pub const REVIEW_FINDING_RECORDED: &str = "review.finding.recorded";
/// `review.finding.transitioned@1`: a finding changed lifecycle state.
pub const REVIEW_FINDING_TRANSITIONED: &str = "review.finding.transitioned";
/// `review.coverage.recorded@1`: one file's review coverage was recorded.
pub const REVIEW_COVERAGE_RECORDED: &str = "review.coverage.recorded";
/// `review.disposition.decided@1`: a review decision was recorded.
pub const REVIEW_DISPOSITION_DECIDED: &str = "review.disposition.decided";
/// `review.session.closed@1`: a review session ended.
pub const REVIEW_SESSION_CLOSED: &str = "review.session.closed";

/// The kinds a run journal registers.
///
/// # Panics
///
/// Never in practice: every name is a valid constant and none is in the closed
/// set.
#[must_use]
pub fn vocabulary() -> Vocabulary {
	[
		RUN_START,
		PHASE_DISPATCH,
		PHASE_SETTLE,
		PHASE_UNCERTAIN,
		RUN_HALT,
		RUN_DONE,
		REVIEW_SESSION_OPENED,
		REVIEW_FINDING_RECORDED,
		REVIEW_FINDING_TRANSITIONED,
		REVIEW_COVERAGE_RECORDED,
		REVIEW_DISPOSITION_DECIDED,
		REVIEW_SESSION_CLOSED,
	]
	.into_iter()
	.fold(Vocabulary::builtin(), |vocabulary, name| {
		vocabulary
			.with(Kind::new(name, 1).expect("constant run kind names are valid"))
			.expect("run kinds are outside the closed set")
	})
}

/// Payload of `adw.run.start@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStart {
	/// The run id (a ULID).
	pub run:                 Str,
	/// The workflow name.
	pub workflow:            Str,
	/// Digest of the workflow definition; resume refuses a different one.
	pub workflow_digest:     Str,
	/// Digest of the run's inputs (the empty-string digest in v1).
	pub input_digest:        Str,
	/// The per-phase attempt budget.
	pub max_attempts:        u32,
	/// The model selector the run was started with.
	pub model:               Str,
	/// Whether the operator passed the model explicitly.
	pub model_explicit:      bool,
	/// The execution policy for code phases.
	pub exec_policy:         Str,
	/// Whether a remote code phase may fall back to local execution.
	pub exec_fallback_local: bool,
	/// Whether the workspace was trusted when the run started.
	pub workspace_trusted:   bool,
	/// Canonical project root.
	pub workspace_root:      Str,
	/// Git HEAD of the root, when it is a work tree.
	pub workspace_head:      Option<Str>,
	/// Creation time in the controller's canonical representation.
	pub created:             Str,
	/// What the user granted each phase beyond the sandbox settings, for this
	/// text of the workflow. Empty when no phase needed anything, and on every
	/// record written before this field existed.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub capabilities:        Vec<GrantedPhase>,
}

/// What the user granted one phase for the whole run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantedPhase {
	/// The phase.
	pub phase:   Str,
	/// Canonical directories that it may write in.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub write:   Vec<Str>,
	/// Endpoints that it may connect to, as `host:port`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub network: Vec<Str>,
	/// The canonical git directory that it may commit in.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub git:     Option<Str>,
	/// Tools whose cache of this project it may write.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub cache:   Vec<Str>,
}

/// An input version a dispatched attempt consumed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputVersion {
	/// The producing phase.
	pub phase:   Str,
	/// The accepted version of its output.
	pub version: u32,
}

/// An external effect a dispatched attempt may perform, with its idempotency
/// key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectKey {
	/// The effect name, for example `pr.create`.
	pub effect: Str,
	/// The key that makes the effect safe to retry or reconcile.
	pub key:    IdempotencyKey,
}

impl EffectKey {
	/// Derives the key of one declared effect of one phase attempt (ADR 0051
	/// D5, R1).
	///
	/// The key is the full 64-character hex SHA-256 of a length-prefixed
	/// encoding of the run id, the phase, the attempt and the effect name: each
	/// string is its byte length as a big-endian `u64` followed by its bytes,
	/// and the attempt is a big-endian `u32`. The prefixes keep a boundary
	/// shift (`("ab", "c")` against `("a", "bc")`) from colliding. The key is
	/// never truncated, and it stays inside [`IdempotencyKey::MAX_BYTES`].
	#[must_use]
	pub fn derive(run: &str, phase: &str, attempt: u32, effect: &str) -> Self {
		let mut hasher = Hasher::new();
		absorb(&mut hasher, run);
		absorb(&mut hasher, phase);
		hasher.update(attempt.to_be_bytes());
		absorb(&mut hasher, effect);
		Self {
			effect: Str::new(effect),
			key:    IdempotencyKey::new(hasher.finalize().to_hex().as_str()),
		}
	}
}

fn absorb(hasher: &mut Hasher, text: &str) {
	hasher.update((text.len() as u64).to_be_bytes());
	hasher.update(text);
}

/// What stood between an executed phase and the user's machine.
///
/// The value says who enforced the boundary, never how strict it was: that is
/// the posture. [`Self::isolates`] is the one rule for every gate, verdict or
/// attestation that needs isolation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Confinement {
	/// omp ran the phase, and its commands ran in omp's own sandbox.
	OmpConfined,
	/// omp ran an agent phase whose commands ran in omp's sandbox, but the agent
	/// could also start programs outside it. The record names them
	/// ([`PhaseDispatch::unconfined_programs`]).
	PartlyConfined,
	/// Something else confined the phase, and omp itself verified that it did.
	/// Nothing can be verified that way yet, so no host reports this value.
	IndependentlyConfined,
	/// omp ran the phase on this machine without a sandbox, because the user
	/// turned it off.
	Unconfined,
	/// An external agent or a remote runner ran the phase. Whatever confinement
	/// it claims, omp has not verified it. Every unknown value reads as this
	/// one.
	#[serde(other)]
	UnverifiedExternal,
}

impl Confinement {
	/// Whether omp's isolation guarantees hold for the phase.
	#[must_use]
	pub const fn isolates(self) -> bool {
		matches!(self, Self::OmpConfined)
	}
}

/// What a recorded confinement was derived from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfinementBasis {
	/// Everything by which the phase could act, its extension hosts and web
	/// tools included.
	EffectiveCapabilities,
	/// A basis that this build does not know. It proves nothing.
	#[serde(other)]
	Unknown,
}

/// Payload of `adw.phase.dispatch@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseDispatch {
	/// The phase.
	pub phase:               Str,
	/// The 1-based attempt ordinal.
	pub attempt:             u32,
	/// The input versions the attempt consumed.
	pub inputs:              Vec<InputVersion>,
	/// The executor assigned: `native` or a delegated executor id.
	pub executor:            Str,
	/// The posture the host resolved for this phase, as its kebab-case scopes.
	pub posture:             Str,
	/// The effects the attempt may perform, with their keys.
	pub effects:             Vec<EffectKey>,
	/// What confined the attempt. Absent on every record written before this
	/// field existed: such an attempt is unverified, never confined
	/// ([`Self::isolated`]).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub confinement:         Option<Confinement>,
	/// The programs that the attempt could start outside omp's sandbox, under
	/// [`Confinement::PartlyConfined`].
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub unconfined_programs: Vec<Str>,
	/// What [`Self::confinement`] was derived from. Absent on the records of an
	/// older omp, which looked only at the sandbox setting for a model phase and
	/// not at what the phase could start or send beside it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub confinement_basis:   Option<ConfinementBasis>,
}

impl PhaseDispatch {
	/// Whether the record shows that omp's isolation guarantees held, whatever
	/// kind of phase it is.
	#[must_use]
	pub fn isolated(&self) -> bool {
		self.isolated_in(true)
	}

	/// Whether the record shows that omp's isolation guarantees held for a phase
	/// that a model ran, or for one that omp ran without a model.
	///
	/// An older omp verified the second kind: it asked the host that ran the
	/// command. Its record of a model phase was never verified and counts for
	/// nothing.
	#[must_use]
	pub fn isolated_in(&self, model_phase: bool) -> bool {
		self.confinement.is_some_and(Confinement::isolates)
			&& (!model_phase
				|| self.confinement_basis == Some(ConfinementBasis::EffectiveCapabilities))
	}
}

/// How a phase attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
pub enum SettleStatus {
	/// The phase met its acceptance condition.
	#[strum(serialize = "accepted")]
	Accepted,
	/// The phase completed but did not meet it.
	#[strum(serialize = "rejected")]
	Rejected,
	/// The phase's host stopped before it produced a result.
	#[strum(serialize = "failed")]
	Failed,
}

/// What a judge's independence from its producer was found to be (ADR 0053
/// C-1, Slice B).
///
/// There is no `Independent` variant. Slice B may only say a verdict is not
/// independent or that independence is unknown, so a verdict cannot be
/// recorded as independent until the context digest exists and a variant is
/// added on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceValue {
	/// The producer and judge resolve to the same model.
	NotIndependent,
	/// Independence could not be established.
	Unknown,
}
/// Why an [`IndependenceRecord`] has its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceReason {
	/// Both routes resolve to the same classified model.
	SameModel,
	/// A route could not be resolved to one classified identity.
	UnresolvedIdentity,
	/// The models differ, but the judge's context is not shown to be fresh.
	ContextUnverified,
}
/// What forced a route (ADR 0053 C-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceCause {
	/// An explicit `--model` selected the route for every phase.
	ExplicitModel,
}
/// The independence of one judged phase, with the rule that decided it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndependenceRecord {
	/// The finding.
	pub value:  IndependenceValue,
	/// Why.
	pub reason: IndependenceReason,
	/// What forced the routes, when something did.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cause:  Option<IndependenceCause>,
}
/// The rule id recorded with every independence finding (ADR 0053 C-1).
pub const INDEPENDENCE_RULE: &str = "0053-C1/1";

/// Why the host rejected a phase, as the code a settle's `reason` holds (ADR
/// 0053 RF-5).
///
/// The table is closed: a new host rejection needs a new code by amendment.
/// Only the host writes a code. A judge's own `reject` or `needs_human` and a
/// gate rejection leave `reason` absent, and a judge's verdict has no key for
/// it, so a judge cannot claim one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
pub enum SettleReason {
	/// The evidence bundle or one of its digests could not be built (D6-G6,
	/// RF-4).
	#[strum(serialize = "evidence-uncomputable")]
	EvidenceUncomputable,
	/// A producing phase had no criteria, no passing gate and no honored claim
	/// (D5-G8, RF-6).
	#[strum(serialize = "unverified")]
	Unverified,
	/// The phase requires an independent verdict and did not get one (D5-G6,
	/// D5-G7).
	#[strum(serialize = "independence-required")]
	IndependenceRequired,
	/// The judge's answer is not a valid verdict (D4-G2).
	#[strum(serialize = "verdict-unparseable")]
	VerdictUnparseable,
	/// The judge accepted and the host did not count the accept (RF-2).
	#[strum(serialize = "accept-not-counted")]
	AcceptNotCounted,
	/// A reviewer's decision blocks the synthesizer's accept (RF-9).
	#[strum(serialize = "reviewer-floor")]
	ReviewerFloor,
	/// The judge was excluded (RF-13).
	#[strum(serialize = "judge-excluded")]
	JudgeExcluded,
}

/// One evidence reference of a judged criterion, with the host's result for it
/// (ADR 0053 D4-G9, RF-1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
	/// The reference as the judge wrote it.
	pub reference: Str,
	/// Whether the host resolved the reference. The host writes it; the judge
	/// cannot.
	pub resolved:  bool,
	/// The digest of a `file:` reference that resolved (RF-11). Absent
	/// otherwise.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub digest:    Option<Str>,
}

/// One criterion of a judge's verdict as the settle keeps it (ADR 0053 D4-G9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionRecord {
	/// The criterion id the judge named.
	pub id:       Str,
	/// The value the judge returned. The host never rewrites it (RF-1).
	pub met:      bool,
	/// The judge's references, each with the host's result.
	pub evidence: Vec<EvidenceRef>,
}

/// Payload of `adw.phase.settle@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseSettle {
	/// The phase.
	pub phase:        Str,
	/// The attempt ordinal.
	pub attempt:      u32,
	/// How the attempt ended.
	pub status:       SettleStatus,
	/// Verbatim feedback of a rejection; empty otherwise.
	pub feedback:     Str,
	/// The decision the host settled: "accept", "reject" or "needs-human". A
	/// judge's accept that the host did not count is "reject" (ADR 0053 RF-2).
	/// Absent when the phase had no verdict, and on a settle created before
	/// verdict tracking was added.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub verdict:      Option<Str>,
	/// Whether the judge route differs from the producer route (independent
	/// review). Absent when not applicable.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub independent:  Option<bool>,
	/// The independence finding for a judged phase (ADR 0053 Slice B).
	/// Absent when none was computed, including every settle written before
	/// this field existed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub independence: Option<IndependenceRecord>,
	/// The [`SettleReason`] code of a rejection the host wrote itself (ADR 0053
	/// RF-5). Absent otherwise, including every settle written before this
	/// field existed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason:       Option<Str>,
	/// The criteria of the judge's verdict (ADR 0053 D4-G9). Absent when no
	/// verdict was parsed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub criteria:     Option<Vec<CriterionRecord>>,
	/// The judge's confidence per thousand, 0 to 1000 (ADR 0053 D4-G9). Absent
	/// when the verdict gave none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub confidence:   Option<u16>,
	/// The judge's probability per thousand, 0 to 1000 (ADR 0053 D4-G9). Absent
	/// when the verdict gave none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub probability:  Option<u16>,
	/// The references to the texts of this record, which lie in the evidence
	/// store (ADR 0053 D6-G13 item 11).
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub texts:        Vec<TextRef>,
	/// What the host knows about a rejection besides the text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub facts:        Option<Box<FailureFacts>>,
}

/// A command the sandbox or the host refused, as data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityRefusal {
	/// What was missing: `read`, `write`, `remove`, `network`, `sandbox`, a
	/// posture scope (`write-scope`, `network-scope`, `approval-scope`),
	/// `isolation`, `external-agent` (the user's authorization for one),
	/// `workflow-grant` (the user's grant of what the phase needs), or
	/// `unidentified`.
	pub capability:  Str,
	/// The path, the `host:port`, the required scope, why there is no sandbox,
	/// the [`Confinement`] that does not isolate, or the external agent with its
	/// program. Absent when the refusal names none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub target:      Option<Str>,
	/// What refused it: `sandbox`, `egress-broker` or `host`.
	pub enforced_by: Str,
	/// What the phase must declare in the workflow file to get it, as a line of
	/// TOML. Absent when no declaration would help.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key:         Option<Str>,
}

/// Payload of `adw.phase.uncertain@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseUncertain {
	/// The phase.
	pub phase:   Str,
	/// The attempt ordinal.
	pub attempt: u32,
	/// Why recovery could not decide the attempt.
	pub reason:  Str,
	/// The cause whose fixed sentence `reason` is. Absent on every record
	/// written before this field existed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cause:   Option<StopCause>,
	/// What the host knows about it besides the text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub facts:   Option<Box<FailureFacts>>,
	/// The references to the texts of this record.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub texts:   Vec<TextRef>,
}

/// Payload of `adw.run.halt@1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunHalt {
	/// Why the run stopped. A halted run can be resumed (ADR 0051 R6).
	pub reason:  Str,
	/// What a refused command lacked. Absent when nothing was refused, and on
	/// every record written before this field existed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub refusal: Option<CapabilityRefusal>,
	/// The cause whose fixed sentence `reason` is. Absent on every record
	/// written before this field existed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cause:   Option<StopCause>,
	/// What the host knows about it besides the text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub facts:   Option<Box<FailureFacts>>,
	/// The references to the texts of this record.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub texts:   Vec<TextRef>,
	/// The phase that the run stopped at.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub phase:   Option<Str>,
	/// The attempt that the run stopped at. Absent when nothing was dispatched.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub attempt: Option<u32>,
}

impl RunHalt {
	/// A halt with the fixed sentence of `cause` and nothing else.
	#[must_use]
	pub const fn new(cause: StopCause) -> Self {
		Self {
			reason:  Str::new_static(cause.sentence()),
			refusal: None,
			cause:   Some(cause),
			facts:   None,
			texts:   Vec::new(),
			phase:   None,
			attempt: None,
		}
	}
}

/// The facts of a record, when it has some.
pub(crate) type FailureFactsRef<'a> = Option<&'a FailureFacts>;

/// Payload of `adw.run.done@1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunDone {
	/// Whether every phase was accepted.
	pub accepted: bool,
}

// ADR 0082 S3 decision 3(a). Measured on BuildBuddy at 6271a9f259: 288 bytes,
// the Review variant. The second-largest is RunStart at 232, a gap of 56, under
// clippy's threshold of 200.
const _: () = assert!(std::mem::size_of::<RunRecord>() <= 288, "RunRecord must stay compact");

/// One record of a run journal.
///
/// Not `Eq`: [`ReviewEvent`] holds a finding whose confidence is a float.
#[derive(Clone, Debug, PartialEq)]
pub enum RunRecord {
	/// The run began.
	Start(RunStart),
	/// An attempt was committed to run.
	Dispatch(PhaseDispatch),
	/// An attempt finished.
	Settle(PhaseSettle),
	/// Recovery could not decide an attempt.
	Uncertain(PhaseUncertain),
	/// The run stopped without finishing; resume may continue it.
	Halt(RunHalt),
	/// The run reached a terminal outcome.
	Done(RunDone),
	/// A review session recorded a fact (ADR 0082 S3). It never ends the run.
	Review(ReviewEvent),
}

impl RunRecord {
	/// The journal kind and single-line JSON payload of this record.
	///
	/// # Errors
	///
	/// [`RunLogError::Json`] when the payload cannot be serialized.
	pub fn encode(&self) -> Result<(Kind, Str), RunLogError> {
		let (name, json) = match self {
			Self::Start(payload) => (RUN_START, serde_json::to_string(payload)?),
			Self::Dispatch(payload) => (PHASE_DISPATCH, serde_json::to_string(payload)?),
			Self::Settle(payload) => (PHASE_SETTLE, serde_json::to_string(payload)?),
			Self::Uncertain(payload) => (PHASE_UNCERTAIN, serde_json::to_string(payload)?),
			Self::Halt(payload) => (RUN_HALT, serde_json::to_string(payload)?),
			Self::Done(payload) => (RUN_DONE, serde_json::to_string(payload)?),
			Self::Review(event) => encode_review(event)?,
		};
		Ok((Kind::new(name, 1)?, Str::new(json)))
	}

	/// Reads one journal entry as a run record.
	///
	/// # Errors
	///
	/// [`RunLogError::UnexpectedKind`] for a kind that is not a run record, and
	/// [`RunLogError::Json`] for a payload that does not parse.
	pub fn decode(entry: &Entry) -> Result<Self, RunLogError> {
		let data = entry.data.as_str();
		Ok(match entry.kind.name.as_str() {
			RUN_START => Self::Start(serde_json::from_str(data)?),
			PHASE_DISPATCH => Self::Dispatch(serde_json::from_str(data)?),
			PHASE_SETTLE => Self::Settle(serde_json::from_str(data)?),
			PHASE_UNCERTAIN => Self::Uncertain(serde_json::from_str(data)?),
			RUN_HALT => Self::Halt(serde_json::from_str(data)?),
			RUN_DONE => Self::Done(serde_json::from_str(data)?),
			REVIEW_SESSION_OPENED => {
				Self::Review(ReviewEvent::SessionOpened(serde_json::from_str(data)?))
			},
			REVIEW_FINDING_RECORDED => {
				Self::Review(ReviewEvent::FindingRecorded(serde_json::from_str(data)?))
			},
			REVIEW_FINDING_TRANSITIONED => {
				Self::Review(ReviewEvent::FindingTransitioned(serde_json::from_str(data)?))
			},
			REVIEW_COVERAGE_RECORDED => {
				Self::Review(ReviewEvent::CoverageRecorded(serde_json::from_str(data)?))
			},
			REVIEW_DISPOSITION_DECIDED => {
				Self::Review(ReviewEvent::DispositionDecided(serde_json::from_str(data)?))
			},
			REVIEW_SESSION_CLOSED => {
				Self::Review(ReviewEvent::SessionClosed(serde_json::from_str(data)?))
			},
			_ => return Err(RunLogError::UnexpectedKind { kind: entry.kind.clone() }),
		})
	}

	/// Whether this record ends the run for good.
	///
	/// Only [`RunRecord::Done`] does: a halt (cancellation, a failed host,
	/// a blocked phase) leaves the run resumable (ADR 0051 R6).
	#[must_use]
	pub const fn is_terminal(&self) -> bool {
		matches!(self, Self::Done(_))
	}
}

/// The kind name and JSON payload of one review event.
fn encode_review(event: &ReviewEvent) -> Result<(&'static str, String), serde_json::Error> {
	Ok(match event {
		ReviewEvent::SessionOpened(payload) => {
			(REVIEW_SESSION_OPENED, serde_json::to_string(payload)?)
		},
		ReviewEvent::FindingRecorded(payload) => {
			(REVIEW_FINDING_RECORDED, serde_json::to_string(payload)?)
		},
		ReviewEvent::FindingTransitioned(payload) => {
			(REVIEW_FINDING_TRANSITIONED, serde_json::to_string(payload)?)
		},
		ReviewEvent::CoverageRecorded(payload) => {
			(REVIEW_COVERAGE_RECORDED, serde_json::to_string(payload)?)
		},
		ReviewEvent::DispositionDecided(payload) => {
			(REVIEW_DISPOSITION_DECIDED, serde_json::to_string(payload)?)
		},
		ReviewEvent::SessionClosed(payload) => {
			(REVIEW_SESSION_CLOSED, serde_json::to_string(payload)?)
		},
	})
}

/// Why a run journal could not be created, read or extended.
#[derive(Debug, Error)]
pub enum RunLogError {
	/// The underlying journal failed.
	#[error("run journal failed")]
	Journal(#[from] JournalError),
	/// A record kind name was invalid.
	#[error("run record kind is invalid")]
	Kind(#[from] KindError),
	/// A record payload did not serialize or parse.
	#[error("run record payload is invalid")]
	Json(#[from] serde_json::Error),
	/// An entry is not a run record.
	#[error("entry kind {kind} is not a run record")]
	UnexpectedKind {
		/// The offending kind.
		kind: Kind,
	},
	/// The first record is not [`RunStart`], or the journal is empty.
	#[error("a run journal must begin with a start record")]
	MissingStart,
	/// Resume was asked for a different workflow definition than the run
	/// recorded.
	#[error("workflow digest differs: the run recorded {recorded}, resume has {expected}")]
	DigestMismatch {
		/// The digest in the journal.
		recorded: Str,
		/// The digest the caller holds.
		expected: Str,
	},
	/// A record was appended after the run finished.
	#[error("the run is finished and accepts no more records")]
	Finished,
}

/// A run journal open for appending.
#[derive(Debug)]
pub struct RunLog {
	journal:    Journal,
	last:       EntryId,
	/// The entry of the `RunStart`.
	start:      EntryId,
	/// The entry of the first dispatch, and whether this process appended it.
	dispatched: Option<(EntryId, bool)>,
	finished:   bool,
	run:        Str,
	records:    Vec<RunRecord>,
}

impl RunLogError {
	/// Whether another process, or another part of this one, holds the journal.
	#[must_use]
	pub const fn is_locked(&self) -> bool {
		matches!(self, Self::Journal(error) if error.is_locked())
	}
}

impl RunLog {
	/// Creates a run journal at `path` holding the genesis and `start`.
	///
	/// # Errors
	///
	/// [`RunLogError`] when the file exists or a record cannot be written.
	pub fn create(path: impl AsRef<Path>, start: RunStart) -> Result<Self, RunLogError> {
		Self::initialize(Journal::create_with(path, vocabulary())?, start)
	}

	/// Creates an owner-only run journal.
	///
	/// # Errors
	///
	/// As [`Self::create`].
	pub fn create_private(path: impl AsRef<Path>, start: RunStart) -> Result<Self, RunLogError> {
		Self::initialize(Journal::create_private_with(path, vocabulary())?, start)
	}

	fn initialize(mut journal: Journal, start: RunStart) -> Result<Self, RunLogError> {
		let genesis = serde_json::to_string(&crate::data::Genesis {
			version: crate::data::GENESIS_VERSION,
			cwd:     start.workspace_root.clone(),
			created: start.created.clone(),
		})?;
		let genesis = journal.append(EntryDraft {
			kind:  Kind::new(JOURNAL, 1)?,
			by:    None,
			prior: None,
			label: None,
			data:  Str::new(genesis),
		})?;
		let run = start.run.clone();
		let mut log = Self {
			journal,
			last: genesis.id,
			start: genesis.id,
			dispatched: None,
			finished: false,
			run,
			records: Vec::new(),
		};
		log.start = log.append(&RunRecord::Start(start))?;
		Ok(log)
	}

	/// Opens an existing run journal for appending and returns its records.
	///
	/// Refuses a journal that does not begin with a start record, and one whose
	/// recorded workflow digest differs from `expected_digest`.
	///
	/// # Errors
	///
	/// [`RunLogError`] as described above, or when the journal cannot be opened.
	pub fn open(
		path: impl AsRef<Path>,
		expected_digest: &str,
	) -> Result<(Self, Vec<RunRecord>), RunLogError> {
		let (journal, entries) = Journal::open_with(path, vocabulary())?;
		let records = decode_records(&entries)?;
		check_start(&records, expected_digest)?;
		let run = match records.first() {
			Some(RunRecord::Start(start)) => start.run.clone(),
			_ => return Err(RunLogError::MissingStart),
		};
		let last = entries
			.last()
			.map(|entry| entry.id)
			.ok_or(RunLogError::MissingStart)?;
		let finished = records.last().is_some_and(RunRecord::is_terminal);
		let mut ids = entries
			.iter()
			.filter(|entry| entry.kind.name.as_str() != JOURNAL)
			.map(|entry| entry.id)
			.zip(&records);
		let start = ids.next().map_or(last, |(id, _)| id);
		let dispatched = ids
			.find(|(_, record)| matches!(record, RunRecord::Dispatch(_)))
			.map(|(id, _)| (id, false));
		Ok((
			Self { journal, last, start, dispatched, finished, run, records: records.clone() },
			records,
		))
	}

	/// Reads a run journal without locking it or truncating a torn tail.
	///
	/// # Errors
	///
	/// [`RunLogError`] when the journal cannot be read or holds a non-run
	/// record.
	pub fn read(path: impl AsRef<Path>) -> Result<Vec<RunRecord>, RunLogError> {
		decode_records(&Journal::scan_with(path, &vocabulary())?)
	}

	/// As [`Self::read`], with the time of the last entry in Unix milliseconds.
	///
	/// # Errors
	///
	/// As [`Self::read`].
	pub fn read_with_time(path: impl AsRef<Path>) -> Result<(Vec<RunRecord>, u64), RunLogError> {
		let entries = Journal::scan_with(path, &vocabulary())?;
		let last_ms = entries
			.last()
			.map_or(0, |entry| entry.id.as_ulid().timestamp_ms());
		Ok((decode_records(&entries)?, last_ms))
	}

	/// The records of this run: those it was created or opened with, then
	/// each appended record once its journal write succeeded.
	#[must_use]
	pub fn records(&self) -> &[RunRecord] {
		&self.records
	}

	/// The journal file.
	#[must_use]
	pub fn path(&self) -> &Path {
		self.journal.path()
	}

	/// The time of the last entry in Unix milliseconds.
	#[must_use]
	pub const fn last_ms(&self) -> u64 {
		self.last.as_ulid().timestamp_ms()
	}

	/// The entry of the `RunStart`.
	#[must_use]
	pub const fn start_entry(&self) -> EntryId {
		self.start
	}

	/// Where the period of a new retention record starts, or `None` before the
	/// first dispatch: nothing is stored then. Only the process that appended
	/// that dispatch knows that nothing was stored before `now_ms`.
	#[must_use]
	pub fn retention_start(&self, now_ms: u64) -> Option<RetentionStart> {
		self.dispatched.map(|(dispatch, here)| {
			if here {
				RetentionStart::FirstStorage { dispatch, now_ms }
			} else {
				RetentionStart::Dispatch(dispatch)
			}
		})
	}

	/// The run id recorded in the start record.
	#[must_use]
	pub fn run_id(&self) -> &str {
		self.run.as_str()
	}

	/// Appends one record, chained to the previous entry.
	///
	/// # Errors
	///
	/// [`RunLogError::Finished`] after a terminal record, or a journal failure.
	pub fn append(&mut self, record: &RunRecord) -> Result<EntryId, RunLogError> {
		if self.finished {
			return Err(RunLogError::Finished);
		}
		let (kind, data) = record.encode()?;
		let entry = self.journal.append(EntryDraft {
			kind,
			by: Some(self.last),
			prior: None,
			label: None,
			data,
		})?;
		self.last = entry.id;
		if matches!(record, RunRecord::Dispatch(_)) {
			self.dispatched.get_or_insert((entry.id, true));
		}
		self.finished = record.is_terminal();
		self.records.push(record.clone());
		Ok(entry.id)
	}
}

fn decode_records(entries: &[Entry]) -> Result<Vec<RunRecord>, RunLogError> {
	entries
		.iter()
		.filter(|entry| !(entry.kind.name.as_str() == JOURNAL && entry.kind.rev == 1))
		.map(RunRecord::decode)
		.collect()
}

fn check_start(records: &[RunRecord], expected_digest: &str) -> Result<(), RunLogError> {
	let Some(RunRecord::Start(start)) = records.first() else {
		return Err(RunLogError::MissingStart);
	};
	if start.workflow_digest.as_str() != expected_digest {
		return Err(RunLogError::DigestMismatch {
			recorded: start.workflow_digest.clone(),
			expected: Str::new(expected_digest),
		});
	}
	Ok(())
}
