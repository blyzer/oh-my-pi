#![allow(missing_docs, reason = "strum IntoStaticStr emits undocumented inherent methods")]
//! Subscription masks and the per-invocation hook decision procedure.

use std::{
	collections::BTreeMap,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use bytes::{Bytes, BytesMut};
use flume::Receiver;
use omp_core::{Str, sf};
use omp_proto::toolhost::v1::HookEventId;
use omp_tool::{Registry, ToolIdentity};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use smallvec::SmallVec;
use strum::{Display, EnumString, IntoStaticStr};
use thiserror::Error;

use crate::{approvals::ApprovalSpec, director::BoxFut};

/// Ordered stage in the hook decision procedure.
#[allow(missing_docs, reason = "strum IntoStaticStr generates undocumented as_str")]
#[derive(
	Clone,
	Copy,
	Debug,
	Deserialize,
	Display,
	EnumString,
	Eq,
	Hash,
	IntoStaticStr,
	Ord,
	PartialEq,
	PartialOrd,
	Serialize,
)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", const_into_str)]
pub enum HookPhase {
	/// Pure, deterministic deny-only checks.
	Precheck  = 0,
	/// Totally ordered request transformations.
	Transform = 1,
	/// Parallel, budgeted review.
	Review    = 2,
	/// Approval requirements and final admission votes.
	Approval  = 3,
	/// Asynchronous observation after the outcome is fixed.
	Observe   = 4,
}

impl HookPhase {
	/// Every hook phase in decision-procedure order.
	pub const ALL: [Self; 5] =
		[Self::Precheck, Self::Transform, Self::Review, Self::Approval, Self::Observe];

	/// Returns the stable zero-based position in the hook procedure.
	pub const fn ordinal(self) -> u8 {
		self as u8
	}
}

/// Canonical answer returned by a gateable hook.
#[allow(missing_docs, reason = "strum IntoStaticStr generates undocumented as_str")]
#[derive(
	Clone,
	Copy,
	Debug,
	Deserialize,
	Display,
	EnumString,
	Eq,
	Hash,
	IntoStaticStr,
	PartialEq,
	Serialize,
)]
#[repr(u8)]
#[serde(rename_all = "PascalCase")]
#[strum(serialize_all = "PascalCase", const_into_str)]
pub enum HookDecision {
	/// Cast an affirmative vote.
	Allow           = 0,
	/// Refuse the operation.
	Deny            = 1,
	/// Replace or patch the mutable request fields.
	Modify          = 2,
	/// Abstain without changing the procedure.
	Defer           = 3,
	/// Ask Core to create or merge a durable approval requirement.
	RequireApproval = 4,
}

impl HookDecision {
	/// Every hook decision arm in canonical vocabulary order.
	pub const ALL: [Self; 5] =
		[Self::Allow, Self::Deny, Self::Modify, Self::Defer, Self::RequireApproval];

	/// Returns whether this decision is legal in `phase`.
	pub const fn is_legal_in(self, phase: HookPhase) -> bool {
		matches!(
			(phase, self),
			(HookPhase::Precheck, Self::Deny | Self::Defer)
				| (HookPhase::Transform, Self::Modify | Self::Defer)
				| (HookPhase::Review, Self::Allow | Self::Deny | Self::Defer)
				| (HookPhase::Approval, Self::Allow | Self::Deny | Self::Defer | Self::RequireApproval)
				| (HookPhase::Observe, Self::Defer)
		)
	}
}

/// The number of atomic words needed by the stable hook catalog through ordinal
/// 127.
pub(crate) const MASK_WORDS: usize = 2;
/// A transform phase may make exactly one ordered pass.
pub const MODIFY_ROUNDS: u8 = 1;
/// No event may have more than this many observe-only handlers.
pub const OBSERVE_HANDLER_CAP: usize = 64;

/// The composition rule for one mutable event field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Composition {
	/// Later ordered writes replace the preceding value.
	Replace   = 1,
	/// Values are appended in subscription order.
	Append    = 2,
	/// Values are narrowed by intersection.
	Intersect = 3,
}

/// Failure policy declared by a hook subscription.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum OnFailure {
	/// A failed host abstains.
	Defer = 1,
	/// A failed host is represented by a synthetic denial.
	Deny  = 2,
}

/// Data-only filter evaluated by Core before dispatching a subscription.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct When {
	/// Tool names accepted by this subscription; empty accepts every name.
	pub names:   Vec<Str>,
	/// Target names accepted by this subscription; empty accepts every target.
	pub targets: Vec<Str>,
}

impl When {
	/// Returns whether this filter accepts the supplied target and name.
	pub fn matches(&self, target: &str, name: &str) -> bool {
		(self.names.is_empty() || self.names.iter().any(|value| value.as_str() == name))
			&& (self.targets.is_empty() || self.targets.iter().any(|value| value.as_str() == target))
	}
}

/// Authenticated extension provenance used to order and journal domain replies.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceRef {
	/// Install-layer ordering key.
	pub layer:        u32,
	/// Publisher identity within the layer.
	pub publisher:    Str,
	/// Stable extension identity within the publisher.
	pub extension_id: Str,
}

/// One registered handler and the Core-validated ordering facts it declared.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Subscription {
	/// Authenticated host identity.
	pub host:       Str,
	/// Authenticated extension provenance for deterministic domain ordering.
	pub source:     SourceRef,
	/// Per-host subscription identity.
	pub id:         u32,
	/// Stable catalog event.
	pub event:      HookEventId,
	/// Stage in which the subscription participates.
	pub phase:      HookPhase,
	/// Stable total ordering key used only by TRANSFORM.
	pub order:      i32,
	/// Host-loss behavior cross-checked at activation.
	pub on_failure: OnFailure,
	/// Core-side data-only applicability predicate.
	pub when:       When,
}

/// A gateable admission event. Its two mutable fields use REPLACE composition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GateEvent {
	/// Environment-fixed requested call target.
	pub requested_target:    Str,
	/// Canonical requested argument bytes.
	pub requested_args:      Bytes,
	/// Effective target after accepted transforms.
	pub effective_target:    Str,
	/// Effective arguments after accepted transforms.
	pub effective_args:      Bytes,
	/// Incremented after each accepted transform so later phases derive fresh
	/// facts.
	pub derived_ir_revision: u32,
}

impl GateEvent {
	/// Creates an unmodified gate event from canonical requested facts.
	pub fn new(target: Str, args: Bytes) -> Self {
		Self {
			requested_target:    target.clone(),
			requested_args:      args.clone(),
			effective_target:    target,
			effective_args:      args,
			derived_ir_revision: 0,
		}
	}
}

/// A decoded domain-specific hook result.
///
/// Domain events are fail-open: malformed, absent, and failed host replies
/// return [`DomainReturn::fail_open`] rather than becoming an admission denial.
pub trait DomainReturn: Sized + Clone {
	/// Decodes `HookDecision.domain` bytes emitted by a host.
	fn decode_domain(bytes: &[u8]) -> Option<Self>;
	/// Returns this family's specified fail-open result.
	fn fail_open() -> Self;
	/// Combines replies in deterministic subscription order.
	fn merge_domain(self, next: Self) -> Self {
		let _ = self;
		next
	}
}

impl DomainReturn for () {
	fn decode_domain(_: &[u8]) -> Option<Self> {
		Some(())
	}

	fn fail_open() -> Self {}
}

/// Domain result for `agent_settled`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentSettled {
	/// Continue the agent loop with another turn.
	Continue,
	/// Settle the current agent invocation.
	Settle,
}

impl DomainReturn for AgentSettled {
	fn decode_domain(bytes: &[u8]) -> Option<Self> {
		match bytes {
			b"continue" => Some(Self::Continue),
			b"settle" => Some(Self::Settle),
			_ => None,
		}
	}

	fn fail_open() -> Self {
		Self::Settle
	}
}

/// Domain result for `provider_error`.
///
/// The wire payload is a JSON array of model-route names in failover order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderFailover(pub Bytes);

impl ProviderFailover {
	/// Decodes the validated failover chain.
	pub fn routes(&self) -> Vec<Str> {
		serde_json::from_slice(self.0.as_ref()).unwrap_or_default()
	}
}

impl DomainReturn for ProviderFailover {
	fn decode_domain(bytes: &[u8]) -> Option<Self> {
		let routes = serde_json::from_slice::<Vec<Str>>(bytes).ok()?;
		(!routes.is_empty()).then(|| Self(Bytes::copy_from_slice(bytes)))
	}

	fn fail_open() -> Self {
		Self(Bytes::new())
	}
}

/// Hook payload emitted after a retryable provider failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderErrorEvent {
	/// Stable classified failure code.
	pub code:    Str,
	/// Durable turn that failed.
	pub turn_id: Str,
}

impl HookEvent for ProviderErrorEvent {
	type Return = ProviderFailover;

	const ID: HookEventId = HookEventId::HookEventProviderError;
	const REV: u32 = 1;

	fn encode_into(&self, out: &mut BytesMut) {
		out.extend_from_slice(self.code.as_bytes());
		out.extend_from_slice(b"\n");
		out.extend_from_slice(self.turn_id.as_bytes());
	}

	fn apply(&mut self, _: &HookPatch) -> Result<(), GateError> {
		Ok(())
	}
}

/// Most consecutive `continue` answers one submission honours before the yield
/// stands; mirrors `SETTLE_CONTINUATION_CAP` in the Python limits.
pub const SETTLE_CONTINUATION_CAP: u32 = 8;

/// Hook payload emitted at the candidate-yield seam. Extensions answer
/// `continue` to run another turn or `settle` (the fail-open default) to let
/// the yield stand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentSettledEvent {
	/// Revision-2 JSON `AgentSettledEvent` payload.
	pub payload: Bytes,
}

impl HookEvent for AgentSettledEvent {
	type Return = AgentSettled;

	const ID: HookEventId = HookEventId::HookEventAgentSettled;
	const REV: u32 = 2;

	fn encode_into(&self, out: &mut BytesMut) {
		out.extend_from_slice(&self.payload);
	}

	fn apply(&mut self, _: &HookPatch) -> Result<(), GateError> {
		Ok(())
	}
}

/// Domain result for `thread_projection`; validation is owned by `context`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextPatch(pub Bytes);

impl DomainReturn for ContextPatch {
	fn decode_domain(bytes: &[u8]) -> Option<Self> {
		Some(Self(Bytes::copy_from_slice(bytes)))
	}

	fn fail_open() -> Self {
		Self(Bytes::new())
	}
}

/// A hook event with a stable wire identity and reversible patch application.
pub trait HookEvent {
	/// Stable dense catalog identity.
	const ID: HookEventId;
	/// Schema revision of the encoded payload.
	const REV: u32;
	/// Domain return family, or `()` for ordinary five-arm decisions.
	type Return: DomainReturn;
	/// Encodes the event payload into the supplied reusable buffer.
	fn encode_into(&self, out: &mut BytesMut);
	/// Applies an accepted transform under the event's fixed composition table.
	fn apply(&mut self, patch: &HookPatch) -> Result<(), GateError>;
}

impl HookEvent for GateEvent {
	type Return = ();

	const ID: HookEventId = HookEventId::HookEventToolCall;
	const REV: u32 = 1;

	fn encode_into(&self, out: &mut BytesMut) {
		out.extend_from_slice(self.effective_target.as_bytes());
		out.extend_from_slice(b"\n");
		out.extend_from_slice(&self.effective_args);
	}

	fn apply(&mut self, patch: &HookPatch) -> Result<(), GateError> {
		if let Some(target) = &patch.target {
			self.effective_target = target.clone();
		}
		if let Some(args) = &patch.args {
			self.effective_args = args.clone();
		}
		self.derived_ir_revision = self.derived_ir_revision.saturating_add(1);
		Ok(())
	}
}

/// One accepted mutation returned by a TRANSFORM subscription.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HookPatch {
	/// Replacement target, subject to the caller's capability bounds.
	pub target: Option<Str>,
	/// Replacement canonical argument bytes.
	pub args:   Option<Bytes>,
}

/// A decision response returned by a host or a synthetic failure stub.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GateDecision {
	/// An affirmative vote.
	Allow,
	/// A terminal refusal and stable reason.
	Deny(Str),
	/// A terminal refusal retaining its canonical structured evidence.
	DenyPolicy(std::sync::Arc<omp_tool::PolicyDenied>),
	/// A legal TRANSFORM patch.
	Modify(HookPatch),
	/// No opinion.
	Defer,
	/// A domain-family payload encoded in the existing wire `domain` field.
	Domain(Bytes),
	/// One legal APPROVAL requirement.
	RequireApproval(ApprovalSpec),
	/// Legal APPROVAL requirements and the composed transform from a delegated
	/// host.
	RequireApprovals {
		/// Every merged requirement.
		specs: Vec<ApprovalSpec>,
		/// Effective payload after the host's ordered TRANSFORM phase.
		patch: Option<HookPatch>,
	},
}

impl GateDecision {
	const fn arm(&self) -> Option<HookDecision> {
		Some(match self {
			Self::Allow => HookDecision::Allow,
			Self::Deny(_) | Self::DenyPolicy(_) => HookDecision::Deny,
			Self::Modify(_) => HookDecision::Modify,
			Self::Defer => HookDecision::Defer,
			Self::RequireApproval(_) | Self::RequireApprovals { .. } => HookDecision::RequireApproval,
			Self::Domain(_) => return None,
		})
	}
}

/// One dispatch offered to a host. A receiver responds through
/// [`HookGate::answer`].
#[derive(Debug)]
pub struct HookDispatch {
	/// Correlates the host reply with a pending decision.
	pub dispatch_id:   u64,
	/// Event identity.
	pub event:         HookEventId,
	/// Event revision.
	pub rev:           u32,
	/// Current decision stage.
	pub phase:         HookPhase,
	/// Subscriptions selected for this host and stage.
	pub subscriptions: Vec<Subscription>,
	/// Reusable encoded event payload.
	pub payload:       Bytes,
	/// The extension callbacks that wait for the decision.
	pub callers:       crate::Callers,
}

/// A durable record of one winning transform overwrite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransformTrail {
	/// Subscription that supplied the mutation.
	pub subscription_id:  u32,
	/// Previous effective target.
	pub previous_target:  Str,
	/// Previous effective argument bytes.
	pub previous_args:    Bytes,
	/// Resulting effective target.
	pub effective_target: Str,
	/// Resulting effective argument bytes.
	pub effective_args:   Bytes,
}

/// The completed per-invocation decision result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GateOutcome {
	/// No handler denied and no human ticket is required.
	Allow {
		/// Effective event after all accepted transforms.
		event: GateEvent,
		/// Ordered transform overwrite audit trail.
		trail: Vec<TransformTrail>,
	},
	/// A handler or synthetic stub refused the invocation.
	Deny {
		/// Effective event at the point of refusal.
		event:  GateEvent,
		/// Stable refusal reason.
		reason: Str,
		/// Canonical structured denial when supplied by the live composer.
		policy: Option<std::sync::Arc<omp_tool::PolicyDenied>>,
		/// Ordered transform overwrite audit trail before refusal.
		trail:  Vec<TransformTrail>,
	},
	/// Approval requirements are merged by the Core-owned ticket book.
	Approval {
		/// Effective event awaiting human or external approval.
		event: GateEvent,
		/// All approval requirements returned during APPROVAL.
		specs: Vec<ApprovalSpec>,
		/// Ordered transform overwrite audit trail.
		trail: Vec<TransformTrail>,
	},
}

/// Typed result of a gateable lifecycle seam before its caller performs the
/// admitted operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LifecycleAdmission {
	/// Effective payload after the one ordered transform pass.
	pub payload:   JsonValue,
	/// Every APPROVAL requirement, in deterministic dispatch order.
	pub approvals: Vec<ApprovalSpec>,
	/// Ordered transform evidence retained for the caller's durable record.
	pub trail:     Vec<TransformTrail>,
	/// Model-visible context in-process hosts contributed, in host order. A
	/// seam that owns a turn journals it; others discard it.
	pub context:   Vec<HookContext>,
}

/// Wire role for an `agent_settled` continuation item.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HookContextRole {
	/// Mid-thread system/developer item (prefix-cache friendly).
	#[default]
	System,
	/// Compatible user-role injection.
	User,
}

impl HookContextRole {
	/// Parses the Continue JSON `role` field; unknown values become
	/// [`Self::System`].
	#[must_use]
	pub fn parse(value: &str) -> Self {
		match value {
			"user" => Self::User,
			_ => Self::System,
		}
	}

	/// Wire spelling for journals and tests.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::System => "system",
			Self::User => "user",
		}
	}
}

/// Model-visible context one hook host contributed at a seam.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookContext {
	/// Producer name journaled beside the text (for example a plugin id).
	pub source:         Str,
	/// The context the model reads.
	pub body:           Str,
	/// When false, transcript actors hide the item (bookkeeping marker).
	pub visible:        bool,
	/// Injected item wire role (`system` vs `user`).
	pub role:           HookContextRole,
	/// Collapse earlier continuation items from the same source into markers.
	pub collapse_prior: bool,
}

impl HookContext {
	/// Hidden system-role context (the historical default for hook seams).
	#[must_use]
	pub fn new(source: impl Into<Str>, body: impl Into<Str>) -> Self {
		Self {
			source:         source.into(),
			body:           body.into(),
			visible:        false,
			role:           HookContextRole::System,
			collapse_prior: false,
		}
	}
}

/// The answer an in-process hook host gives for one gateable event.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum NativeVerdict {
	/// No opinion; the procedure continues unchanged.
	#[default]
	Defer,
	/// Refuse the operation with a reason the caller surfaces.
	Deny(Str),
	/// Proceed with this replacement payload (REPLACE composition).
	Modify(JsonValue),
	/// `agent_settled` only: run another turn instead of settling.
	Continue,
}

/// One in-process host reply: its verdict plus any model-visible context.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NativeReply {
	/// The host's decision.
	pub verdict: NativeVerdict,
	/// Context for the model; only seams that own a turn journal it
	/// (`before_agent_start`, and `agent_settled` when it continues).
	pub context: Vec<HookContext>,
}

impl NativeReply {
	/// A reply with no opinion and no context.
	#[must_use]
	pub const fn defer() -> Self {
		Self { verdict: NativeVerdict::Defer, context: Vec::new() }
	}
}

/// How long a session's end waits for in-process `session_shutdown` hosts
/// before the process (or the session switch) goes on without them.
pub const SESSION_SHUTDOWN_BUDGET: Duration = Duration::from_millis(1500);

/// The production default of [`SESSION_SHUTDOWN_BUDGET`], as the payload's
/// `budget` field. This field is informational only: it is written once, before
/// any host is known. The budget actually applied is each host's
/// `shutdown_budget()`, bounded per hook by the driver.
const SESSION_SHUTDOWN_BUDGET_TEXT: &str = "1500ms";

/// Why a session ends (Python `ShutdownReason`).
#[derive(Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ShutdownReason {
	/// The user quit.
	UserExit,
	/// A one-shot (print-mode) run finished normally.
	Completed,
	/// A termination signal ended the process.
	Signal,
	/// The host switched to another session.
	Switch,
	/// The run failed.
	Fatal,
	/// Another host took the session over.
	HostReplaced,
}

/// Why the host switches sessions (Python `SwitchReason`).
#[derive(Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum SwitchReason {
	/// A fresh session (`/new`, dropping the current one, a saved plan).
	New,
	/// A stored session was resumed.
	Resume,
	/// A copy of a stored session was opened.
	Fork,
	/// The session moved to another project.
	Handoff,
}

/// The `session_shutdown` payload: the session whose end the host reached.
///
/// It serializes as Python's `SessionShutdownEvent`, plus the switch reason
/// and the switched-to journal. In-process hosts follow a switch through
/// [`NativeHookHost::session_switched`], which every switch delivers, not
/// through this payload, which an already-ended session never sends.
#[derive(Clone, Debug, Serialize)]
pub struct SessionShutdown {
	/// The ending session's name (its journal file name).
	pub session_id:             Str,
	/// Why it ends.
	pub reason:                 ShutdownReason,
	budget:                     &'static str,
	/// The session the host switches to, when it switches.
	pub target_session:         Option<Str>,
	/// Why the host switches, when it switches.
	pub switch_reason:          Option<SwitchReason>,
	/// The journal of the session the host switches to.
	pub target_transcript_path: Option<std::path::PathBuf>,
}

impl SessionShutdown {
	/// The end of `session` for `reason`.
	#[must_use]
	pub fn new(session: &omp_session::Session, reason: ShutdownReason) -> Self {
		Self {
			session_id: journal_name(session),
			reason,
			budget: SESSION_SHUTDOWN_BUDGET_TEXT,
			target_session: None,
			switch_reason: None,
			target_transcript_path: None,
		}
	}

	/// The end of `session` because the host switches to `next`.
	#[must_use]
	pub fn switching(
		session: &omp_session::Session,
		next: &omp_session::Session,
		reason: SwitchReason,
	) -> Self {
		Self {
			target_session: Some(journal_name(next)),
			switch_reason: Some(reason),
			target_transcript_path: Some(next.journal_path().to_path_buf()),
			..Self::new(session, ShutdownReason::Switch)
		}
	}
}

/// The `session_start` payload: the session a controller starts serving,
/// at launch or once a switch to it is committed
/// ([`LifecycleHooks::session_start`]).
///
/// It serializes as Python's `SessionStartEvent`, plus the switch reason
/// when a switch started it (in-process hosts read it; Python ignores it).
#[derive(Clone, Debug, Serialize)]
pub struct SessionStart {
	/// The session's name (its journal file name).
	pub session_id:       Str,
	/// The project root.
	pub root:             std::path::PathBuf,
	/// The working directory the session starts in.
	pub cwd:              std::path::PathBuf,
	dirs:                 [(); 0],
	/// Whether the session already holds a conversation (a resumed,
	/// forked, or handed-off journal).
	pub resumed:          bool,
	forked_from:          Option<()>,
	agent:                Option<()>,
	trust:                &'static str,
	/// The journal head the session starts at.
	pub head_event:       Option<omp_journal::EntryId>,
	prompt_rev:           &'static str,
	/// The session the controller served before, when a switch started this
	/// one.
	pub previous_session: Option<Str>,
	/// Why the controller switched, when a switch started this session.
	pub switch_reason:    Option<SwitchReason>,
}

impl SessionStart {
	/// `session` starts at launch, in the project at `root`.
	#[must_use]
	pub fn launch(session: &omp_session::Session, root: &std::path::Path) -> Self {
		let dom = session.dom();
		Self {
			session_id:       journal_name(session),
			root:             root.to_path_buf(),
			cwd:              root.to_path_buf(),
			dirs:             [],
			resumed:          !dom.children(dom.body()).is_empty(),
			forked_from:      None,
			agent:            None,
			trust:            "trusted",
			head_event:       session.head(),
			prompt_rev:       "1",
			previous_session: None,
			switch_reason:    None,
		}
	}

	/// `next` starts because the controller switched to it from `previous`
	/// for `reason`, in the project at `root`.
	#[must_use]
	pub fn switched(
		previous: &omp_session::Session,
		next: &omp_session::Session,
		reason: SwitchReason,
		root: &std::path::Path,
	) -> Self {
		Self {
			previous_session: Some(journal_name(previous)),
			switch_reason: Some(reason),
			..Self::launch(next, root)
		}
	}
}

/// The session a controller switched to, as in-process hook hosts follow
/// it ([`NativeHookHost::session_switched`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSwitched {
	/// Its name (its journal file name).
	pub session_id:      Str,
	/// Its journal.
	pub transcript_path: std::path::PathBuf,
}

impl SessionSwitched {
	/// The switch to `next`.
	#[must_use]
	pub fn to(next: &omp_session::Session) -> Self {
		Self {
			session_id:      journal_name(next),
			transcript_path: next.journal_path().to_path_buf(),
		}
	}
}

/// A session's name on the lifecycle surface: its journal file name.
pub fn journal_name(session: &omp_session::Session) -> Str {
	session
		.journal_path()
		.file_name()
		.and_then(|name| name.to_str())
		.map_or_else(|| Str::new_static("session"), Str::new)
}

/// A Rust-native hook host registered on the same [`HookGate`] extension
/// hosts use, without an out-of-process transport.
///
/// Native hosts answer before the extension procedure: a denial
/// short-circuits it, a modification is the payload extension hosts then see,
/// and observations reach native hosts beside extension observers. A
/// `tool_call` rewritten after that is put to every native host once more: the
/// call that runs is the call they judged. The
/// boxed future is the quarantined cold `dyn` boundary: every production
/// host performs process or network I/O per decision, and the gate only
/// dispatches events a host declared in [`HookGate::attach_native`].
pub trait NativeHookHost: Send + Sync + 'static {
	/// Decides one gateable (or `agent_settled`) event. `session_shutdown`
	/// arrives here too: the session's end awaits the reply for at most
	/// [`NativeHookHost::shutdown_budget`] and ignores its verdict.
	fn decide<'a>(&'a self, event: HookEventId, payload: &'a JsonValue) -> BoxFut<'a, NativeReply>;
	/// How long a session's end awaits this host's `session_shutdown` reply:
	/// [`SESSION_SHUTDOWN_BUDGET`] by default. `None` awaits the reply with no
	/// wall-clock bound of the end's own; the host's hook deadlines still apply.
	fn shutdown_budget(&self) -> Option<Duration> {
		Some(SESSION_SHUTDOWN_BUDGET)
	}
	/// Observes one lifecycle notification; must not block the caller.
	fn observe(&self, event: HookEventId, payload: &JsonValue) {
		let _ = (event, payload);
	}
	/// The host now serves `next`: the controller switched sessions
	/// ([`LifecycleHooks::session_switched`]). Delivered to every attached
	/// host on every switch, whatever events it declared and whether or not
	/// the previous session's end (`session_shutdown`) ran; must not block.
	fn session_switched(&self, next: &SessionSwitched) {
		let _ = next;
	}
}

/// `agent_settled` outcome plus the context a continuing host contributed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettledReply {
	/// Continue or settle.
	pub decision: AgentSettled,
	/// Model-visible context to journal before the continuation turn.
	pub context:  Vec<HookContext>,
}

/// Who makes a tool call. Hooks read it, and it decides only which hooks have a
/// say: a fail-open hook judges the model's own calls and no others. It never
/// excuses a call from a hook that must judge it.
#[derive(Clone, Copy, Debug, Default, Eq, IntoStaticStr, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum CallOrigin {
	/// The model, in its answer or through a provider workflow.
	#[default]
	Model,
	/// Code that the session runs: an `eval` cell, `dyn` in a shell command, or
	/// an extension that invokes a device.
	Eval,
}

/// What a tool call reaches: the `kind` of its target, which hooks read.
#[derive(Clone, Copy, Debug, Default, Eq, IntoStaticStr, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum TargetKind {
	/// A tool of the roster.
	#[default]
	Core,
	/// A device that code reaches past the roster, an MCP mount included.
	Device,
	/// An MCP endpoint, identified by its server and original tool name.
	Mcp,
}

/// One tool call to authorize, before it runs.
#[derive(Clone, Debug)]
pub struct CallRequest<'a> {
	/// Who makes the call.
	pub origin:     CallOrigin,
	/// The session that owns the call.
	pub session_id: &'a str,
	/// The turn the call belongs to.
	pub turn_id:    &'a str,
	/// The call's own identity.
	pub call_id:    &'a str,
	/// What `identity` is.
	pub kind:       TargetKind,
	/// The resolved tool.
	pub identity:   ToolIdentity,
	/// The arguments the tool gets.
	pub args:       JsonValue,
	/// The exact argument text, when the caller has it.
	pub raw_args:   Option<&'a str>,
}

/// The call that may run. Hooks can have changed its tool and arguments.
#[derive(Clone, Debug)]
pub struct AuthorizedCall {
	/// The tool to run.
	pub identity:  ToolIdentity,
	/// The arguments to run it with.
	pub args:      JsonValue,
	/// Approvals that must be settled before the call runs.
	pub approvals: Vec<ApprovalSpec>,
}

/// Why a call must not run.
#[derive(Clone, Debug)]
pub enum CallRefusal<D> {
	/// The caller's own rules (deny list, roster) refuse the call with these
	/// arguments.
	Rules {
		/// The rule's answer.
		denial: D,
		/// The arguments it refused.
		args:   JsonValue,
	},
	/// A hook refused the call, or could not judge it.
	Hook(Str),
	/// The arguments have no canonical form, so nobody can judge them.
	Arguments(Str),
}

/// The caller's own rules for a tool call, such as its deny list and roster.
///
/// A trait and not a closure, so that every rule set is a named type that says
/// what it checks: a caller cannot pass rules that allow everything without
/// declaring such a type.
pub trait CallRules<D>: Send + Sync {
	/// Refuses a call of `tool` with `args`, by its resolved name.
	fn check(&self, tool: &str, args: &JsonValue) -> Result<(), D>;
}

/// The canonical arguments of a call whose tool accepts more than one shape.
/// Rules and hooks judge this form and the tool runs it. It is returned even
/// when it equals `args`: a hook that matches text depends on the order of the
/// fields, which equality ignores.
fn canonical_call_args(
	identity: &ToolIdentity,
	origin: CallOrigin,
	args: &JsonValue,
) -> Result<Option<JsonValue>, Str> {
	use omp_tool::task;

	if !task::is_task(identity) {
		return Ok(None);
	}
	let extra = match origin {
		CallOrigin::Model => task::ExtraChildFields::Refuse,
		CallOrigin::Eval => task::ExtraChildFields::Keep,
	};
	task::canonical_args(args, extra).map(Some).map_err(fault)
}

/// Renders why a call has no canonical form, once, for whoever made the call.
fn fault(cause: omp_tool::task::TaskArgsError) -> Str {
	sf!("{cause}")
}

/// [`canonicalize_tool_call`] at the gate of `event`.
fn canonicalize_for(event: HookEventId, payload: &mut JsonValue) -> Result<(), LifecycleHookError> {
	if event != HookEventId::HookEventToolCall {
		return Ok(());
	}
	canonicalize_tool_call(payload).map_err(|reason| LifecycleHookError::Denied { event, reason })
}

fn changed_badly(reason: &Str) -> Str {
	sf!("a hook changed this call into one that cannot be judged: {reason}")
}

/// Brings a `tool_call` payload that a hook may have changed back to the
/// canonical arguments of its tool, in every place that states them, so the
/// next hook judges what would run. The error is the reason to refuse.
pub fn canonicalize_tool_call(payload: &mut JsonValue) -> Result<(), Str> {
	let field = |pointer| payload.pointer(pointer).and_then(JsonValue::as_str);
	// Only a tool of the roster can be `task`, whatever a device is called.
	if field("/target/kind") == Some(TargetKind::Device.into()) {
		return Ok(());
	}
	let Some(name) = field("/target/name") else {
		return Ok(());
	};
	// `family@n`, as [`LifecycleHooks::authorize_call`] writes it.
	let family = field("/target/rev")
		.and_then(|rev| rev.rsplit_once('@'))
		.map_or("", |(family, _)| family);
	let identity =
		ToolIdentity { name: Str::new(name), rev: omp_tool::Rev { family: Str::new(family), n: 0 } };
	if !omp_tool::task::is_task(&identity) {
		return Ok(());
	}
	let origin = if field("/origin") == Some(<&str>::from(CallOrigin::Eval)) {
		CallOrigin::Eval
	} else {
		CallOrigin::Model
	};
	let args = payload.get("args").unwrap_or(&JsonValue::Null);
	let args = canonical_call_args(&identity, origin, args)
		.map_err(|reason| changed_badly(&reason))?
		.unwrap_or_else(|| args.clone());
	let raw = omp_core::base64::encode(args.to_string().as_bytes()).into_string();
	for (pointer, value) in [
		("/raw_args", serde_json::json!({ "$bytes": raw })),
		("/target/args", args.clone()),
		("/batch/0/target/args", args.clone()),
		("/args", args),
	] {
		if let Some(place) = payload.pointer_mut(pointer) {
			*place = value;
		}
	}
	Ok(())
}

/// Which extension subscriptions have a say in a gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExtensionVoters {
	/// No extension is asked.
	Nobody,
	/// Every subscription whose failure denies ([`OnFailure::Deny`]).
	Guards,
	/// Every subscription.
	Everyone,
}

impl LifecycleHooks {
	/// Decides whether one tool call may run. This is the only such decision,
	/// whoever makes the call: `rules` (deny list and roster) come first, then
	/// the hooks, then `rules` again when a hook changed the call.
	///
	/// A call that `eval` code makes goes to every extension subscription that
	/// is fail-closed ([`OnFailure::Deny`]); the others judge only the model's
	/// calls. In-process hosts answer for every origin and read it from the
	/// payload.
	pub async fn authorize_call<D>(
		&self,
		registry: &Registry,
		call: CallRequest<'_>,
		rules: &dyn CallRules<D>,
	) -> Result<AuthorizedCall, CallRefusal<D>> {
		let event = HookEventId::HookEventToolCall;
		let CallRequest { origin, session_id, turn_id, call_id, kind, identity, args, raw_args } =
			call;
		let (args, raw_args) = match canonical_call_args(&identity, origin, &args) {
			Ok(None) => (args, raw_args),
			// The text that the model sent is not what is judged and runs.
			Ok(Some(canonical)) => (canonical, None),
			Err(reason) => {
				return Err(match rules.check(identity.name.as_str(), &args) {
					Err(denial) => CallRefusal::Rules { denial, args },
					Ok(()) => CallRefusal::Arguments(reason),
				});
			},
		};
		if let Err(denial) = rules.check(identity.name.as_str(), &args) {
			return Err(CallRefusal::Rules { denial, args });
		}
		let extensions = match origin {
			CallOrigin::Model if self.gate.subscribed(event) => ExtensionVoters::Everyone,
			CallOrigin::Eval if self.gate.guarded(event) => ExtensionVoters::Guards,
			CallOrigin::Model | CallOrigin::Eval => ExtensionVoters::Nobody,
		};
		if extensions == ExtensionVoters::Nobody && !self.gate.native_subscribed(event) {
			return Ok(AuthorizedCall { identity, args, approvals: Vec::new() });
		}
		let encoded;
		let raw = if let Some(raw) = raw_args {
			raw
		} else {
			encoded = args.to_string();
			encoded.as_str()
		};
		let mut target = serde_json::json!({
			"kind": kind,
			"name": identity.name,
			"rev": sf!("{}@{}", identity.rev.family, identity.rev.n),
			"args": args,
		});
		if kind == TargetKind::Device {
			target["family"] = identity.rev.family.as_str().into();
			target["rev"] = identity.rev.n.to_string().into();
		}
		if kind == TargetKind::Mcp {
			let Some((server, tool)) = identity.name.split_once('/') else {
				return Err(CallRefusal::Hook(sf!("MCP target has no server and tool")));
			};
			target["server"] = server.into();
			target["tool"] = tool.into();
		}
		let payload = serde_json::json!({
			"call_id": call_id,
			"invocation_id": call_id,
			"target": target,
			"kind": kind,
			"args": args,
			"raw_args": { "$bytes": omp_core::base64::encode(raw.as_bytes()).into_string() },
			"repaired": false,
			"turn_id": turn_id,
			"session_id": session_id,
			"cwd": ".",
			"origin": origin,
			"batch": [{ "call_id": call_id, "target": target }],
			"deadline": JsonValue::Null,
			"bash": JsonValue::Null,
		});
		let hook = |reason| CallRefusal::Hook(Str::new_static(reason));
		let mut admission = match self.evaluate_with(event, payload, extensions).await {
			Ok(admission) => admission,
			Err(LifecycleHookError::Denied { reason, .. }) => return Err(CallRefusal::Hook(reason)),
			Err(error) => {
				tracing::warn!(?error, "tool-call lifecycle hook failed");
				return Err(hook("tool-call lifecycle hook failed"));
			},
		};
		if kind != TargetKind::Core {
			let mut original = target;
			let mut effective = admission.payload["target"].clone();
			for identity in [&mut original, &mut effective] {
				if let Some(object) = identity.as_object_mut() {
					object.remove("args");
				}
			}
			if original != effective {
				return Err(CallRefusal::Hook(sf!(
					"a hook changed the identity of a device or MCP endpoint"
				)));
			}
		}
		let Some(name) = admission
			.payload
			.pointer("/target/name")
			.and_then(JsonValue::as_str)
		else {
			return Err(hook("tool-call hook removed the target name"));
		};
		let renamed = name != identity.name.as_str();
		let target = if renamed {
			registry
				.resolved_identity(name)
				.ok_or_else(|| hook("tool-call hook selected an unknown target"))?
		} else {
			identity
		};
		let Some(judged) = admission.payload.get_mut("args").map(JsonValue::take) else {
			return Err(hook("tool-call hook removed canonical arguments"));
		};
		// A hook can also have turned another call into this one.
		let judged = match canonical_call_args(&target, origin, &judged) {
			Ok(canonical) => canonical.unwrap_or(judged),
			Err(reason) => return Err(CallRefusal::Hook(changed_badly(&reason))),
		};
		if (renamed || judged != args)
			&& let Err(denial) = rules.check(target.name.as_str(), &judged)
		{
			return Err(CallRefusal::Rules { denial, args: judged });
		}
		Ok(AuthorizedCall { identity: target, args: judged, approvals: admission.approvals })
	}

	/// [`Self::authorize_call`] for a call that code makes and not the model
	/// ([`CallOrigin::Eval`]). It cannot open a prompt, so an approval that a
	/// hook asks for is a refusal.
	pub async fn authorize_nested<D>(
		&self,
		registry: &Registry,
		session_id: &str,
		kind: TargetKind,
		identity: ToolIdentity,
		args: JsonValue,
		rules: &dyn CallRules<D>,
	) -> Result<(ToolIdentity, JsonValue), CallRefusal<D>> {
		let call_id = sf!("nested-{}", omp_core::Ulid::generate());
		let call = CallRequest {
			origin: CallOrigin::Eval,
			session_id,
			turn_id: "turn",
			call_id: call_id.as_str(),
			kind,
			identity,
			args,
			raw_args: None,
		};
		let AuthorizedCall { identity, args, approvals } =
			self.authorize_call(registry, call, rules).await?;
		let Some(spec) = approvals.first() else {
			return Ok((identity, args));
		};
		// The last evidence of an approval names the hook that asked for it.
		Err(CallRefusal::Hook(sf!(
			"a hook asked for an approval, which a nested call cannot open: {}",
			spec.evidence.last().unwrap_or(&spec.title)
		)))
	}
}

/// Domain gate result retaining each valid responder's authenticated
/// provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DomainOutcome<R> {
	/// Family-composed result, or the family's fail-open default.
	pub winner:        R,
	/// Decoded contributions in deterministic `(layer, publisher, extension_id)`
	/// order.
	pub contributions: SmallVec<(SourceRef, R), 2>,
}

/// Error returned by a production lifecycle hook gate.
#[derive(Debug, Error)]
pub enum LifecycleHookError {
	/// A subscribed hook denied the lifecycle transition.
	#[error("hook {event:?} denied the lifecycle transition: {reason}")]
	Denied {
		/// Closed event identity.
		event:  HookEventId,
		/// Stable extension-supplied denial reason.
		reason: Str,
	},
	/// A lifecycle seam cannot open a durable approval ticket.
	#[error("hook {event:?} requested approval at a lifecycle seam")]
	ApprovalUnsupported {
		/// Closed event identity.
		event: HookEventId,
	},
	/// A transform returned bytes outside the JSON payload contract.
	#[error("hook {event:?} returned a malformed transformed payload")]
	MalformedTransform {
		/// Closed event identity.
		event:  HookEventId,
		/// Typed JSON decoding failure.
		#[source]
		source: serde_json::Error,
	},
	/// Encoding the caller-owned JSON payload failed.
	#[error("hook {event:?} payload could not be encoded")]
	MalformedPayload {
		/// Closed event identity.
		event:  HookEventId,
		/// Typed JSON encoding failure.
		#[source]
		source: serde_json::Error,
	},
}

/// Cloneable production seam for lifecycle admission and observation.
///
/// The wrapper keeps the unsubscribed path to one bitmap load and returns the
/// caller's payload without serializing it. Kernel and environment owners can
/// clone this handle without exposing dispatch internals.
#[derive(Clone)]
pub struct LifecycleHooks {
	gate: Arc<HookGate>,
}

impl LifecycleHooks {
	/// Wraps the live extension hook gate.
	#[must_use]
	pub const fn new(gate: Arc<HookGate>) -> Self {
		Self { gate }
	}

	/// Returns the shared gate for facilities which install subscriptions.
	#[must_use]
	pub const fn hook_gate(&self) -> &Arc<HookGate> {
		&self.gate
	}

	/// Whether any extension or in-process host subscribes `event`.
	#[inline]
	#[must_use]
	pub fn subscribed(&self, event: HookEventId) -> bool {
		self.gate.subscribed(event) || self.gate.native_subscribed(event)
	}

	/// Runs every in-process host subscribed to `event` in attachment order:
	/// a denial short-circuits, a modification replaces the payload the next
	/// host (and then the extension procedure) sees. Also returns whether a
	/// host changed the payload.
	async fn native_gate(
		&self,
		event: HookEventId,
		mut payload: JsonValue,
	) -> Result<(JsonValue, Vec<HookContext>, bool), LifecycleHookError> {
		let mut context = Vec::new();
		let mut rewritten = false;
		for host in self.gate.native_hosts(event) {
			let reply = host.decide(event, &payload).await;
			context.extend(reply.context);
			match reply.verdict {
				NativeVerdict::Deny(reason) => {
					return Err(LifecycleHookError::Denied { event, reason });
				},
				NativeVerdict::Modify(mut next) => {
					canonicalize_for(event, &mut next)?;
					rewritten |= next != payload;
					payload = next;
				},
				NativeVerdict::Defer | NativeVerdict::Continue => {},
			}
		}
		Ok((payload, context, rewritten))
	}

	/// Evaluates a revision-1 JSON lifecycle gate without silently authorizing
	/// an unresolved approval requirement.
	///
	/// In-process hosts answer before the extension procedure. A `tool_call`
	/// that anything rewrote after a host saw it is judged once more by every
	/// host, in its final form ([`Self::judge_final_call`]).
	pub async fn evaluate(
		&self,
		event: HookEventId,
		payload: JsonValue,
	) -> Result<LifecycleAdmission, LifecycleHookError> {
		let extensions = if self.gate.subscribed(event) {
			ExtensionVoters::Everyone
		} else {
			ExtensionVoters::Nobody
		};
		self.evaluate_with(event, payload, extensions).await
	}

	/// [`Self::evaluate`], asking only the `extensions` that have a say.
	async fn evaluate_with(
		&self,
		event: HookEventId,
		payload: JsonValue,
		extensions: ExtensionVoters,
	) -> Result<LifecycleAdmission, LifecycleHookError> {
		let native = self.gate.native_subscribed(event);
		let (payload, mut context, mut rewritten) = if native {
			self.native_gate(event, payload).await?
		} else {
			(payload, Vec::new(), false)
		};
		let mut admission = if extensions == ExtensionVoters::Nobody {
			LifecycleAdmission {
				payload,
				approvals: Vec::new(),
				trail: Vec::new(),
				context: Vec::new(),
			}
		} else {
			let mut admission = self.extension_gate(event, &payload, extensions).await?;
			if admission.payload != payload {
				canonicalize_for(event, &mut admission.payload)?;
			}
			rewritten |= admission.payload != payload;
			admission
		};
		if native && rewritten && event == HookEventId::HookEventToolCall {
			self
				.judge_final_call(&admission.payload, &mut context)
				.await?;
		}
		admission.context = context;
		Ok(admission)
	}

	/// Asks every in-process host about the call that will run. A host may
	/// refuse it but not change it again, so each host is asked at most twice
	/// per call.
	async fn judge_final_call(
		&self,
		payload: &JsonValue,
		context: &mut Vec<HookContext>,
	) -> Result<(), LifecycleHookError> {
		let event = HookEventId::HookEventToolCall;
		for host in self.gate.native_hosts(event) {
			let reply = host.decide(event, payload).await;
			context.extend(reply.context);
			match reply.verdict {
				NativeVerdict::Deny(reason) => {
					return Err(LifecycleHookError::Denied { event, reason });
				},
				NativeVerdict::Modify(mut next) => {
					canonicalize_for(event, &mut next)?;
					if next != *payload {
						return Err(LifecycleHookError::Denied {
							event,
							reason: Str::new_static(
								"hooks kept rewriting this call, so no hook could judge the call that \
								 would run",
							),
						});
					}
				},
				NativeVerdict::Defer | NativeVerdict::Continue => {},
			}
		}
		Ok(())
	}

	/// Runs the extension hosts' procedure over `payload`.
	async fn extension_gate(
		&self,
		event: HookEventId,
		payload: &JsonValue,
		voters: ExtensionVoters,
	) -> Result<LifecycleAdmission, LifecycleHookError> {
		let encoded = serde_json::to_vec(payload)
			.map_err(|source| LifecycleHookError::MalformedPayload { event, source })?;
		let (effective, approvals, trail) = match self
			.gate
			.decide(event, GateEvent::new(Str::default(), Bytes::from(encoded)), voters)
			.await
		{
			GateOutcome::Allow { event: effective, trail } => (effective, Vec::new(), trail),
			GateOutcome::Deny { reason, .. } => {
				return Err(LifecycleHookError::Denied { event, reason });
			},
			GateOutcome::Approval { event: effective, specs, trail } => (effective, specs, trail),
		};
		let payload = serde_json::from_slice(&effective.effective_args)
			.map_err(|source| LifecycleHookError::MalformedTransform { event, source })?;
		Ok(LifecycleAdmission { payload, approvals, trail, context: Vec::new() })
	}

	/// [`Self::evaluate`] for a caller with no durable approval owner: an
	/// approval requirement is an error, never silently authorized.
	pub async fn admit(
		&self,
		event: HookEventId,
		payload: JsonValue,
	) -> Result<LifecycleAdmission, LifecycleHookError> {
		let admission = self.evaluate(event, payload).await?;
		if admission.approvals.is_empty() {
			Ok(admission)
		} else {
			Err(LifecycleHookError::ApprovalUnsupported { event })
		}
	}

	/// Runs a lifecycle gate whose caller has no durable approval owner.
	///
	/// Callers which can file a prompt use [`Self::evaluate`] and must settle
	/// every returned requirement before performing the operation.
	pub async fn gate(
		&self,
		event: HookEventId,
		payload: JsonValue,
	) -> Result<JsonValue, LifecycleHookError> {
		Ok(self.admit(event, payload).await?.payload)
	}

	/// Asks subscribed hosts whether a candidate yield should settle or
	/// continue (`agent_settled`); unsubscribed and failed replies settle.
	/// In-process hosts answer first; the first `Continue` wins with its
	/// context.
	pub async fn agent_settled(&self, payload: JsonValue) -> SettledReply {
		let event = HookEventId::HookEventAgentSettled;
		for host in self.gate.native_hosts(event) {
			let reply = host.decide(event, &payload).await;
			if reply.verdict == NativeVerdict::Continue {
				return SettledReply { decision: AgentSettled::Continue, context: reply.context };
			}
		}
		let settle = SettledReply { decision: AgentSettled::Settle, context: Vec::new() };
		if !self.gate.subscribed(event) {
			return settle;
		}
		let Ok(encoded) = serde_json::to_vec(&payload) else {
			return settle;
		};
		let decision = self
			.gate
			.gate_domain(&AgentSettledEvent { payload: Bytes::from(encoded) })
			.await
			.winner;
		SettledReply { decision, context: Vec::new() }
	}

	/// Reaches the end of a session (quit, a finished one-shot run, a switch
	/// to another session): in-process hosts that declared
	/// `session_shutdown` run concurrently, each for at most its
	/// [`NativeHookHost::shutdown_budget`], their verdicts ignored; a host past
	/// its budget is dropped with a `warn!` naming the event. Then extension
	/// observers get the lossy observation. Nothing here blocks or fails the
	/// end past the budgets.
	pub async fn session_shutdown(&self, shutdown: &SessionShutdown) {
		let event = HookEventId::HookEventSessionShutdown;
		let native = self.gate.native_subscribed(event);
		if !native && !self.gate.subscribed(event) {
			return;
		}
		let payload = match serde_json::to_value(shutdown) {
			Ok(payload) => payload,
			Err(error) => {
				tracing::debug!(
					error = &error as &dyn std::error::Error,
					"session_shutdown payload not encoded"
				);
				return;
			},
		};
		if native {
			let hosts = self.gate.native_hosts(event);
			futures::future::join_all(hosts.iter().map(|host| {
				let reply = host.decide(event, &payload);
				let budget = host.shutdown_budget();
				async move {
					let Some(budget) = budget else {
						let _ = reply.await;
						return;
					};
					if tokio::time::timeout(budget, reply).await.is_err() {
						tracing::warn!(
							event = ?event,
							session = %shutdown.session_id,
							reason = %shutdown.reason,
							?budget,
							"a session-end hook outlived its shutdown budget; the event was dropped"
						);
					}
				}
			}))
			.await;
		}
		if self.gate.subscribed(event)
			&& let Ok(encoded) = serde_json::to_vec(&payload)
		{
			self.gate.notify_payload(event, 1, Bytes::from(encoded));
		}
	}

	/// Starts `start`'s session on the lifecycle surface (`session_start`):
	/// every controller calls it once at launch and once per committed
	/// switch, after the switch's `session_switched` observation, so hosts
	/// see the new session begin whether the process just started or
	/// `/new`, `/resume`, a fork, or a hand-off moved it.
	///
	/// # Errors
	///
	/// A subscribed host denied the start, requested approval (a lifecycle
	/// seam cannot file one), or returned a malformed payload.
	pub async fn session_start(&self, start: &SessionStart) -> Result<(), LifecycleHookError> {
		let event = HookEventId::HookEventSessionStart;
		if !self.subscribed(event) {
			return Ok(());
		}
		let payload = serde_json::to_value(start)
			.map_err(|source| LifecycleHookError::MalformedPayload { event, source })?;
		self.admit(event, payload).await.map(drop)
	}

	/// Switches the controller from `previous` to `next`: when `ending` names
	/// why a live `previous` ends, its end runs first
	/// ([`Self::session_shutdown`]); an already-ended one (an ACP
	/// `session/close`) passes `None` and does not end twice. Either way every
	/// in-process host then follows the switch
	/// ([`Self::session_switched`]). The future borrows neither session. The
	/// controller then commits the switch and starts `next`
	/// ([`Self::session_start`]).
	pub fn session_switch<'a>(
		&'a self,
		previous: &omp_session::Session,
		next: &omp_session::Session,
		ending: Option<SwitchReason>,
	) -> impl Future<Output = ()> + Send + use<'a> {
		let shutdown = ending.map(|reason| SessionShutdown::switching(previous, next, reason));
		let switched = SessionSwitched::to(next);
		async move {
			if let Some(shutdown) = shutdown {
				self.session_shutdown(&shutdown).await;
			}
			self.notify_switched(&switched);
		}
	}

	/// Tells every attached in-process host that the controller now serves
	/// `next` ([`NativeHookHost::session_switched`]), so what a host reports
	/// about its session names `next`. A controller calls it on every
	/// switch, once the switch is committed.
	pub fn session_switched(&self, next: &omp_session::Session) {
		self.notify_switched(&SessionSwitched::to(next));
	}

	fn notify_switched(&self, next: &SessionSwitched) {
		for host in self.gate.native_hosts_all() {
			host.session_switched(next);
		}
	}

	/// Publishes a revision-1 JSON lifecycle observation.
	///
	/// A full observer queue remains lossy and is accounted by [`HookGate`].
	pub fn notify(&self, event: HookEventId, payload: JsonValue) -> Result<(), LifecycleHookError> {
		for host in self.gate.native_hosts(event) {
			host.observe(event, &payload);
		}
		if !self.gate.subscribed(event) {
			return Ok(());
		}
		let encoded = serde_json::to_vec(&payload)
			.map_err(|source| LifecycleHookError::MalformedPayload { event, source })?;
		self.gate.notify_payload(event, 1, Bytes::from(encoded));
		Ok(())
	}
}

/// Invalid dispatch input or illegal host decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GateError {
	/// A decision arm was not legal for the phase which reported it.
	IllegalDecision,
	/// The response did not correspond to a pending dispatch.
	UnknownDispatch,
}

struct Pending {
	response: flume::Sender<Vec<(u32, GateDecision)>>,
}

struct PendingGuard<'a> {
	gate: &'a HookGate,
	id:   u64,
}

impl Drop for PendingGuard<'_> {
	fn drop(&mut self) {
		self.gate.pending.lock().remove(self.id);
	}
}

/// One guard that nothing can answer for: every operation it covers is refused
/// with `refusal`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClosedGuard {
	/// The event the guard decides about.
	pub event:   HookEventId,
	/// Why, and what the user can do. It names the extension and the hook.
	pub refusal: Str,
}

/// The masks before [`ClosedGuard`]s are added, and those guards by owner.
#[derive(Default)]
struct GuardTable {
	mask:        [u64; MASK_WORDS],
	fail_closed: [u64; MASK_WORDS],
	closed:      BTreeMap<Str, Box<[ClosedGuard]>>,
}

/// Core-owned subscription bitmap, dispatch queue, and pending reply table.
///
/// Unsubscribed emission performs only one relaxed load, one bit-and, and a
/// branch; it does not construct a payload or frame.
pub struct HookGate {
	mask:              [AtomicU64; MASK_WORDS],
	fail_closed:       [AtomicU64; MASK_WORDS],
	guards:            Mutex<GuardTable>,
	dispatch:          flume::Sender<HookDispatch>,
	pending:           Mutex<omp_core::SparseMap<u64, Pending>>,
	next_id:           AtomicU64,
	subscriptions:     Mutex<Vec<Subscription>>,
	dropped_notifies:  AtomicU64,
	delegated:         bool,
	timeout_override:  Option<Duration>,
	tool_call_timeout: Duration,
	native_mask:       [AtomicU64; MASK_WORDS],
	native:            RwLock<Vec<(u128, Arc<dyn NativeHookHost>)>>,
}

impl HookGate {
	/// Creates a gate and the bounded lossy observer-dispatch receiver.
	pub fn channel() -> (Self, Receiver<HookDispatch>) {
		Self::channel_inner(false, None, Duration::from_secs(30))
	}

	/// Creates a gate with a narrower decision deadline.
	///
	/// Production uses the catalog deadlines; this constructor supports
	/// focused hosts and deterministic timeout tests without changing event
	/// policy.
	pub fn channel_with_timeout(timeout: Duration) -> (Self, Receiver<HookDispatch>) {
		Self::channel_inner(false, Some(timeout), Duration::from_secs(30))
	}

	/// Creates a gate whose subscribed decisions are composed by the receiver.
	///
	/// Unlike [`Self::channel`], this mode emits one dispatch for the complete
	/// event. The receiver owns phase ordering, failure policy, and callback
	/// composition and answers with one final decision.
	pub fn delegated_channel() -> (Self, Receiver<HookDispatch>) {
		Self::channel_inner(true, None, Duration::from_secs(30))
	}

	/// Creates a delegated gate with a host-composition deadline for tool-call
	/// admission. The host applies the configured per-handler deadline; this
	/// outer bound prevents an unavailable composer from waiting forever.
	pub fn delegated_channel_with_tool_call_timeout(
		timeout: Duration,
	) -> (Self, Receiver<HookDispatch>) {
		Self::channel_inner(true, None, timeout)
	}

	fn channel_inner(
		delegated: bool,
		timeout_override: Option<Duration>,
		tool_call_timeout: Duration,
	) -> (Self, Receiver<HookDispatch>) {
		let (dispatch, receive) = flume::bounded(OBSERVE_HANDLER_CAP);
		(
			Self {
				mask: [const { AtomicU64::new(0) }; MASK_WORDS],
				fail_closed: [const { AtomicU64::new(0) }; MASK_WORDS],
				guards: Mutex::new(GuardTable::default()),
				dispatch,
				pending: Mutex::new(omp_core::SparseMap::new()),
				next_id: AtomicU64::new(1),
				subscriptions: Mutex::new(Vec::new()),
				dropped_notifies: AtomicU64::new(0),
				delegated,
				timeout_override,
				tool_call_timeout,
				native_mask: [const { AtomicU64::new(0) }; MASK_WORDS],
				native: RwLock::new(Vec::new()),
			},
			receive,
		)
	}

	fn decision_timeout(&self, event: HookEventId) -> Duration {
		self.timeout_override.unwrap_or_else(|| match event {
			HookEventId::HookEventToolCall => self.tool_call_timeout,
			HookEventId::HookEventToolResult | HookEventId::HookEventSubagentSpawn => {
				Duration::from_secs(30)
			},
			HookEventId::HookEventSessionShutdown => SESSION_SHUTDOWN_BUDGET,
			_ => Duration::from_secs(5),
		})
	}

	fn delegated_failure(
		&self,
		event_id: HookEventId,
		event: GateEvent,
		reason: &'static str,
	) -> GateOutcome {
		let (word, bit) = event_position(event_id);
		if self.fail_closed[word].load(Ordering::Relaxed) & bit != 0 {
			GateOutcome::Deny {
				event,
				reason: Str::new_static(reason),
				policy: None,
				trail: Vec::new(),
			}
		} else {
			GateOutcome::Allow { event, trail: Vec::new() }
		}
	}

	/// Publishes the complete subscription and fail-closed bitmaps for a
	/// delegated gate. `fail_closed` holds the events that a subscription
	/// outside [`HookPhase::Observe`] answers with [`OnFailure::Deny`]: an
	/// observer decides nothing.
	pub fn replace_masks(&self, mask: u128, fail_closed: u128) {
		let mut guards = self.guards.lock();
		guards.mask = [mask as u64, (mask >> 64) as u64];
		guards.fail_closed = [fail_closed as u64, (fail_closed >> 64) as u64];
		self.publish_masks(&guards);
	}

	/// Publishes what is subscribed plus every closed guard. The caller holds
	/// the table, so two changes cannot publish out of order.
	fn publish_masks(&self, guards: &GuardTable) {
		let mut closed = [0_u64; MASK_WORDS];
		for guard in guards.closed.values().flatten() {
			let (word, bit) = event_position(guard.event);
			closed[word] |= bit;
		}
		for (word, closed) in closed.into_iter().enumerate() {
			self.mask[word].store(guards.mask[word] | closed, Ordering::Release);
			self.fail_closed[word].store(guards.fail_closed[word] | closed, Ordering::Release);
		}
	}

	/// Refuses every operation that `guards` cover, for every caller, until
	/// [`Self::open_guards`]. Replaces what `owner` closed before.
	///
	/// This is the fail-closed stub of an extension that cannot answer
	/// (`docs/py/05-hooks.md` §3.13). No extension reaches it: the CONTROL
	/// protocol has no operation that opens a guard.
	pub fn close_guards(&self, owner: Str, guards: Box<[ClosedGuard]>) {
		let mut table = self.guards.lock();
		table.closed.insert(owner, guards);
		self.publish_masks(&table);
	}

	/// Lifts what `owner` closed: its hooks answer again.
	pub fn open_guards(&self, owner: &str) {
		let mut table = self.guards.lock();
		table.closed.remove(owner);
		self.publish_masks(&table);
	}

	/// The refusal of the first closed guard of `event`.
	pub fn closed_guard(&self, event: HookEventId) -> Option<Str> {
		if !self.guarded(event) {
			return None;
		}
		self
			.guards
			.lock()
			.closed
			.values()
			.flatten()
			.find(|guard| guard.event == event)
			.map(|guard| guard.refusal.clone())
	}

	/// Replaces one host's subscriptions and publishes their event bits.
	pub fn subscribe(
		&self,
		host: &str,
		subscriptions: impl IntoIterator<Item = Subscription>,
	) -> Result<(), GateError> {
		let mut subscriptions = subscriptions.into_iter().collect::<Vec<_>>();
		for subscription in &mut subscriptions {
			if subscription.host.as_str() != host {
				return Err(GateError::UnknownDispatch);
			}
		}
		let observe = subscriptions
			.iter()
			.filter(|value| value.phase == HookPhase::Observe)
			.count();
		if observe > OBSERVE_HANDLER_CAP {
			return Err(GateError::IllegalDecision);
		}
		let mut registered = self.subscriptions.lock();
		registered.retain(|value| value.host.as_str() != host);
		registered.extend(subscriptions);
		let mut mask = [0_u64; MASK_WORDS];
		let mut guards = [0_u64; MASK_WORDS];
		for subscription in registered.iter() {
			let (word, bit) = event_position(subscription.event);
			mask[word] |= bit;
			if subscription.phase != HookPhase::Observe && subscription.on_failure == OnFailure::Deny {
				guards[word] |= bit;
			}
		}
		let mut table = self.guards.lock();
		table.mask = mask;
		table.fail_closed = guards;
		self.publish_masks(&table);
		Ok(())
	}

	/// Attaches an in-process host for `events`. It answers before the
	/// extension procedure of every event it declared, in attachment order.
	pub fn attach_native(&self, host: Arc<dyn NativeHookHost>, events: &[HookEventId]) {
		let mask = events
			.iter()
			.fold(0_u128, |mask, event| mask | (1_u128 << (*event as u32)));
		let mut native = self.native.write();
		native.push((mask, host));
		let combined = native.iter().fold(0_u128, |all, (mask, _)| all | mask);
		self.native_mask[0].store(combined as u64, Ordering::Release);
		self.native_mask[1].store((combined >> 64) as u64, Ordering::Release);
	}

	/// Whether an attached in-process host declared `event`.
	#[inline]
	pub fn native_subscribed(&self, event: HookEventId) -> bool {
		let (word, bit) = event_position(event);
		self.native_mask[word].load(Ordering::Relaxed) & bit != 0
	}

	/// Every attached in-process host, in attachment order.
	fn native_hosts_all(&self) -> SmallVec<Arc<dyn NativeHookHost>, 2> {
		self
			.native
			.read()
			.iter()
			.map(|(_, host)| Arc::clone(host))
			.collect()
	}

	/// The in-process hosts that declared `event`, in attachment order.
	fn native_hosts(&self, event: HookEventId) -> SmallVec<Arc<dyn NativeHookHost>, 2> {
		if !self.native_subscribed(event) {
			return SmallVec::new();
		}
		let bit = 1_u128 << (event as u32);
		self
			.native
			.read()
			.iter()
			.filter(|(mask, _)| mask & bit != 0)
			.map(|(_, host)| Arc::clone(host))
			.collect()
	}

	/// Returns whether an event has any subscribed or fail-closed stub bit.
	#[inline]
	pub fn subscribed(&self, event: HookEventId) -> bool {
		let (word, bit) = event_position(event);
		self.mask[word].load(Ordering::Relaxed) & bit != 0
	}

	/// Whether a fail-closed subscription decides about `event`.
	#[inline]
	pub fn guarded(&self, event: HookEventId) -> bool {
		let (word, bit) = event_position(event);
		self.fail_closed[word].load(Ordering::Relaxed) & bit != 0
	}

	/// Emits an observation without waiting; a full queue is accounted and
	/// dropped.
	pub fn notify<E: HookEvent>(&self, event: &E) {
		if !self.subscribed(E::ID) {
			return;
		}
		let mut encoded = BytesMut::new();
		event.encode_into(&mut encoded);
		self.notify_payload(E::ID, E::REV, encoded.freeze());
	}

	fn notify_payload(&self, event: HookEventId, rev: u32, payload: Bytes) {
		let dispatch = HookDispatch {
			dispatch_id: self.next_id.fetch_add(1, Ordering::Relaxed),
			event,
			rev,
			phase: HookPhase::Observe,
			subscriptions: self.selected(event, HookPhase::Observe, "", ""),
			payload,
			callers: crate::Callers::default(),
		};
		if self.dispatch.try_send(dispatch).is_err() {
			self.dropped_notifies.fetch_add(1, Ordering::Relaxed);
		}
	}

	/// Returns the number of observer frames dropped due to bounded
	/// backpressure.
	pub fn dropped_notifies(&self) -> u64 {
		self.dropped_notifies.load(Ordering::Relaxed)
	}

	/// Resolves one host dispatch after validating the subscription ids and
	/// phase.
	pub fn answer(
		&self,
		dispatch_id: u64,
		decisions: Vec<(u32, GateDecision)>,
	) -> Result<(), GateError> {
		let pending = self
			.pending
			.lock()
			.remove(dispatch_id)
			.ok_or(GateError::UnknownDispatch)?;
		pending
			.response
			.send(decisions)
			.map_err(|_| GateError::UnknownDispatch)
	}

	/// Runs the phase-ordered decision procedure without boxing its future.
	pub async fn gate(&self, event_id: HookEventId, event: GateEvent) -> GateOutcome {
		self
			.decide(event_id, event, ExtensionVoters::Everyone)
			.await
	}

	/// [`Self::gate`] among `voters`. The composer of a delegated gate selects
	/// them itself, by the call origin in the payload.
	async fn decide(
		&self,
		event_id: HookEventId,
		mut event: GateEvent,
		voters: ExtensionVoters,
	) -> GateOutcome {
		if let Some(reason) = self.closed_guard(event_id) {
			return GateOutcome::Deny { event, reason, policy: None, trail: Vec::new() };
		}
		if self.delegated {
			return self.gate_delegated(event_id, event).await;
		}
		let mut trail = Vec::new();
		let mut approvals = Vec::new();
		for phase in
			[HookPhase::Precheck, HookPhase::Transform, HookPhase::Review, HookPhase::Approval]
		{
			let replies = self.dispatch_phase(event_id, &event, phase, voters).await;
			for (subscription, decision) in replies {
				if decision.arm().is_none_or(|arm| !arm.is_legal_in(phase)) {
					return GateOutcome::Deny {
						event,
						reason: sf!("illegal hook decision"),
						policy: None,
						trail,
					};
				}
				match decision {
					GateDecision::Deny(reason) => {
						return GateOutcome::Deny { event, reason, policy: None, trail };
					},
					GateDecision::DenyPolicy(policy) => {
						return GateOutcome::Deny {
							event,
							reason: policy.reason.clone(),
							policy: Some(policy),
							trail,
						};
					},
					GateDecision::Modify(patch) => {
						let previous_target = event.effective_target.clone();
						let previous_args = event.effective_args.clone();
						let _ = event.apply(&patch);
						trail.push(TransformTrail {
							subscription_id: subscription.id,
							previous_target,
							previous_args,
							effective_target: event.effective_target.clone(),
							effective_args: event.effective_args.clone(),
						});
					},
					GateDecision::RequireApproval(spec) => approvals.push(spec),
					GateDecision::RequireApprovals { specs, patch } => {
						if let Some(patch) = patch {
							let previous_target = event.effective_target.clone();
							let previous_args = event.effective_args.clone();
							let _ = event.apply(&patch);
							trail.push(TransformTrail {
								subscription_id: subscription.id,
								previous_target,
								previous_args,
								effective_target: event.effective_target.clone(),
								effective_args: event.effective_args.clone(),
							});
						}
						approvals.extend(specs);
					},
					GateDecision::Allow | GateDecision::Defer | GateDecision::Domain(_) => {},
				}
			}
		}
		if approvals.is_empty() {
			GateOutcome::Allow { event, trail }
		} else {
			GateOutcome::Approval { event, specs: approvals, trail }
		}
	}

	async fn gate_delegated(&self, event_id: HookEventId, mut event: GateEvent) -> GateOutcome {
		let dispatch_id = self.next_id.fetch_add(1, Ordering::Relaxed);
		let (reply, receive) = flume::bounded(1);
		self
			.pending
			.lock()
			.insert(dispatch_id, Pending { response: reply });
		let _pending = PendingGuard { gate: self, id: dispatch_id };
		let mut payload = BytesMut::new();
		event.encode_into(&mut payload);
		let dispatch = HookDispatch {
			dispatch_id,
			event: event_id,
			rev: GateEvent::REV,
			phase: HookPhase::Review,
			subscriptions: Vec::new(),
			payload: payload.freeze(),
			callers: crate::Callers::current(),
		};
		if self.dispatch.send_async(dispatch).await.is_err() {
			return self.delegated_failure(event_id, event, "required hook host unavailable");
		}
		let decisions =
			match tokio::time::timeout(self.decision_timeout(event_id), receive.recv_async()).await {
				Ok(Ok(decisions)) => decisions,
				Ok(Err(_)) => {
					return self.delegated_failure(event_id, event, "required hook host failed");
				},
				Err(_) => {
					return self.delegated_failure(event_id, event, "required hook host timed out");
				},
			};
		let Some((subscription_id, decision)) = decisions.into_iter().next() else {
			return self.delegated_failure(event_id, event, "required hook host returned no decision");
		};
		match decision {
			GateDecision::Allow | GateDecision::Defer => {
				GateOutcome::Allow { event, trail: Vec::new() }
			},
			GateDecision::Deny(reason) => {
				GateOutcome::Deny { event, reason, policy: None, trail: Vec::new() }
			},
			GateDecision::DenyPolicy(policy) => GateOutcome::Deny {
				event,
				reason: policy.reason.clone(),
				policy: Some(policy),
				trail: Vec::new(),
			},
			GateDecision::RequireApproval(spec) => {
				GateOutcome::Approval { event, specs: vec![spec], trail: Vec::new() }
			},
			GateDecision::RequireApprovals { specs, patch } => {
				let mut trail = Vec::new();
				if let Some(patch) = patch {
					let previous_target = event.effective_target.clone();
					let previous_args = event.effective_args.clone();
					if event.apply(&patch).is_err() {
						return self.delegated_failure(
							event_id,
							event,
							"illegal composed hook modification",
						);
					}
					trail.push(TransformTrail {
						subscription_id,
						previous_target,
						previous_args,
						effective_target: event.effective_target.clone(),
						effective_args: event.effective_args.clone(),
					});
				}
				GateOutcome::Approval { event, specs, trail }
			},
			GateDecision::Modify(patch) => {
				let previous_target = event.effective_target.clone();
				let previous_args = event.effective_args.clone();
				if event.apply(&patch).is_err() {
					return self.delegated_failure(
						event_id,
						event,
						"illegal composed hook modification",
					);
				}
				let trail = vec![TransformTrail {
					subscription_id,
					previous_target,
					previous_args,
					effective_target: event.effective_target.clone(),
					effective_args: event.effective_args.clone(),
				}];
				GateOutcome::Allow { event, trail }
			},
			GateDecision::Domain(_) => {
				self.delegated_failure(event_id, event, "illegal composed hook decision")
			},
		}
	}

	/// Dispatches a domain-return event and preserves each valid responder.
	///
	/// Contributions are ordered by `(layer, publisher, extension_id)` so
	/// callers can select a winner and journal deterministic losers. Missing,
	/// malformed, and failed replies retain the family's fail-open default.
	pub async fn gate_domain<'gate, E: HookEvent>(
		&'gate self,
		event: &'gate E,
	) -> DomainOutcome<E::Return> {
		let mut result = DomainReturn::fail_open();
		let mut contributions: SmallVec<(SourceRef, E::Return), 2> = SmallVec::new();
		if !self.subscribed(E::ID) {
			return DomainOutcome { winner: result, contributions };
		}
		let mut payload = BytesMut::new();
		event.encode_into(&mut payload);
		let payload = payload.freeze();
		for phase in HookPhase::ALL {
			let mut subscriptions = self.selected(E::ID, phase, "", "");
			subscriptions.sort_by_key(|subscription| subscription.source.clone());
			for subscription in subscriptions {
				let dispatch_id = self.next_id.fetch_add(1, Ordering::Relaxed);
				let (reply, receive) = flume::bounded(1);
				self
					.pending
					.lock()
					.insert(dispatch_id, Pending { response: reply });
				let _pending = PendingGuard { gate: self, id: dispatch_id };
				let dispatch = HookDispatch {
					dispatch_id,
					event: E::ID,
					rev: E::REV,
					phase,
					subscriptions: vec![subscription.clone()],
					payload: payload.clone(),
					callers: crate::Callers::current(),
				};
				if self.dispatch.send_async(dispatch).await.is_err() {
					continue;
				}
				let Ok(Ok(decisions)) =
					tokio::time::timeout(self.decision_timeout(E::ID), receive.recv_async()).await
				else {
					continue;
				};
				for (reported_id, decision) in decisions {
					if reported_id != subscription.id {
						continue;
					}
					if let GateDecision::Domain(bytes) = decision
						&& let Some(next) = <E::Return as DomainReturn>::decode_domain(&bytes)
					{
						result = result.merge_domain(next.clone());
						contributions.push((subscription.source.clone(), next));
					}
				}
			}
		}
		DomainOutcome { winner: result, contributions }
	}

	async fn dispatch_phase(
		&self,
		event_id: HookEventId,
		event: &GateEvent,
		phase: HookPhase,
		voters: ExtensionVoters,
	) -> Vec<(Subscription, GateDecision)> {
		let mut selected = self.selected(
			event_id,
			phase,
			event.effective_target.as_str(),
			event.effective_target.as_str(),
		);
		if voters != ExtensionVoters::Everyone {
			selected.retain(|subscription| subscription.on_failure == OnFailure::Deny);
		}
		if phase == HookPhase::Transform {
			selected.sort_by_key(|subscription| {
				(subscription.order, subscription.host.clone(), subscription.id)
			});
		}
		let mut replies = Vec::new();
		for subscription in selected {
			let id = self.next_id.fetch_add(1, Ordering::Relaxed);
			let (reply, receive) = flume::bounded(1);
			self.pending.lock().insert(id, Pending { response: reply });
			let _pending = PendingGuard { gate: self, id };
			let mut payload = BytesMut::new();
			event.encode_into(&mut payload);
			let dispatch = HookDispatch {
				dispatch_id: id,
				event: event_id,
				rev: GateEvent::REV,
				phase,
				subscriptions: vec![subscription.clone()],
				payload: payload.freeze(),
				callers: crate::Callers::current(),
			};
			if self.dispatch.send_async(dispatch).await.is_err() {
				if subscription.on_failure == OnFailure::Deny {
					replies
						.push((subscription, GateDecision::Deny(sf!("required hook host unavailable"))));
				}
				continue;
			}
			match tokio::time::timeout(self.decision_timeout(event_id), receive.recv_async()).await {
				Ok(Ok(decisions)) => {
					for (reported, decision) in decisions {
						if reported == subscription.id {
							replies.push((subscription.clone(), decision));
						} else {
							replies.push((
								subscription.clone(),
								GateDecision::Deny(sf!("hook reported a different subscription",)),
							));
						}
					}
				},
				Ok(Err(_)) if subscription.on_failure == OnFailure::Deny => {
					replies.push((subscription, GateDecision::Deny(sf!("required hook host failed"))));
				},
				Err(_) if subscription.on_failure == OnFailure::Deny => {
					replies
						.push((subscription, GateDecision::Deny(sf!("required hook host timed out"))));
				},
				Ok(Err(_)) | Err(_) => {},
			}
		}
		replies
	}

	fn selected(
		&self,
		event: HookEventId,
		phase: HookPhase,
		target: &str,
		name: &str,
	) -> Vec<Subscription> {
		self
			.subscriptions
			.lock()
			.iter()
			.filter(|subscription| {
				subscription.event == event
					&& subscription.phase == phase
					&& subscription.when.matches(target, name)
			})
			.cloned()
			.collect()
	}
}

/// Maps a hook event to its `(word, bit)` slot in a split subscription mask.
pub(crate) const fn event_position(event: HookEventId) -> (usize, u64) {
	let ordinal = event as usize;
	(ordinal / 64, 1_u64 << (ordinal % 64))
}

#[cfg(test)]
mod tests {
	#[test]
	fn settle_cap_matches_the_python_limit() {
		let limits = include_str!("../../py/python/omp/limits.py");
		assert_eq!(super::SETTLE_CONTINUATION_CAP, 8);
		assert!(limits.contains("SETTLE_CONTINUATION_CAP: Final[int] = 8"));
	}

	use std::{sync::Arc, time::Duration};

	use bytes::Bytes;
	use omp_core::{Str, sf};
	use omp_proto::toolhost::v1::HookEventId;

	use super::{
		AgentSettled, DomainReturn, GateDecision, GateError, GateEvent, GateOutcome, HookDecision,
		HookEvent, HookGate, HookPatch, HookPhase, LifecycleHookError, LifecycleHooks, MODIFY_ROUNDS,
		OBSERVE_HANDLER_CAP, OnFailure, ProviderFailover, SourceRef, Subscription, When,
	};

	#[test]
	fn delegated_tool_call_timeout_does_not_change_other_hook_deadlines() {
		let configured = Duration::from_millis(125);
		let (gate, _receiver) = HookGate::delegated_channel_with_tool_call_timeout(configured);
		assert_eq!(gate.decision_timeout(HookEventId::HookEventToolCall), configured);
		assert_eq!(gate.decision_timeout(HookEventId::HookEventToolResult), Duration::from_secs(30));
	}

	#[test]
	fn hook_decision_phase_legality_matches_documented_arms() {
		use HookDecision::{Allow, Defer, Deny, Modify, RequireApproval};
		use HookPhase::{Approval, Observe, Precheck, Review, Transform};

		assert!(Deny.is_legal_in(Precheck) && Defer.is_legal_in(Precheck));
		assert!(!Allow.is_legal_in(Precheck) && !Modify.is_legal_in(Precheck));
		assert!(Modify.is_legal_in(Transform) && Defer.is_legal_in(Transform));
		assert!(!Deny.is_legal_in(Transform) && !RequireApproval.is_legal_in(Transform));
		assert!(Allow.is_legal_in(Review) && Deny.is_legal_in(Review) && Defer.is_legal_in(Review));
		assert!(!Modify.is_legal_in(Review) && !RequireApproval.is_legal_in(Review));
		assert!(
			Allow.is_legal_in(Approval)
				&& Deny.is_legal_in(Approval)
				&& Defer.is_legal_in(Approval)
				&& RequireApproval.is_legal_in(Approval)
		);
		assert!(!Modify.is_legal_in(Approval));
		assert!(Defer.is_legal_in(Observe));
		assert!(!Allow.is_legal_in(Observe) && !Deny.is_legal_in(Observe));
		assert_eq!(MODIFY_ROUNDS, 1);
		assert_eq!(OBSERVE_HANDLER_CAP, 64);
	}

	#[tokio::test]
	async fn lifecycle_hooks_bypass_unsubscribed_payload_without_dispatch() {
		let (gate, receiver) = HookGate::channel();
		let hooks = LifecycleHooks::new(Arc::new(gate));
		let payload = serde_json::json!({"turn_id": "t"});
		assert_eq!(
			hooks
				.gate(HookEventId::HookEventTurnStart, payload.clone())
				.await
				.expect("unsubscribed lifecycle gate"),
			payload,
		);
		hooks
			.notify(HookEventId::HookEventTurnEnd, serde_json::json!({"turn_id": "t"}))
			.expect("unsubscribed lifecycle observation");
		assert!(receiver.try_recv().is_err());
	}

	#[tokio::test]
	async fn lifecycle_hooks_preserve_typed_denials() {
		let (gate, receiver) = HookGate::channel();
		let mut precheck = subscription(HookPhase::Precheck, 41);
		precheck.event = HookEventId::HookEventTurnStart;
		gate.subscribe("test", [precheck]).unwrap();
		let gate = Arc::new(gate);
		let hooks = LifecycleHooks::new(Arc::clone(&gate));
		let work = hooks.gate(HookEventId::HookEventTurnStart, serde_json::json!({"turn_id": "t"}));
		let driver = async {
			let dispatch = receiver.recv_async().await.unwrap();
			gate
				.answer(dispatch.dispatch_id, vec![(41, GateDecision::Deny(sf!("blocked")))])
				.unwrap();
		};
		let (outcome, ()) = tokio::join!(work, driver);
		assert!(matches!(
			outcome,
			Err(LifecycleHookError::Denied {
				event: HookEventId::HookEventTurnStart,
				ref reason,
			}) if reason == "blocked"
		));
	}

	#[tokio::test]
	async fn lifecycle_hooks_preserve_malformed_transform_source() {
		let (gate, receiver) = HookGate::channel();
		let mut transform = subscription(HookPhase::Transform, 43);
		transform.event = HookEventId::HookEventTurnStart;
		gate.subscribe("test", [transform]).unwrap();
		let gate = Arc::new(gate);
		let hooks = LifecycleHooks::new(Arc::clone(&gate));
		let work = hooks.gate(HookEventId::HookEventTurnStart, serde_json::json!({"turn_id": "t"}));
		let driver = async {
			let dispatch = receiver.recv_async().await.unwrap();
			gate
				.answer(dispatch.dispatch_id, vec![(
					43,
					GateDecision::Modify(HookPatch {
						target: None,
						args:   Some(Bytes::from_static(b"{")),
					}),
				)])
				.unwrap();
		};
		let (outcome, ()) = tokio::join!(work, driver);
		assert!(matches!(
			outcome,
			Err(LifecycleHookError::MalformedTransform { event: HookEventId::HookEventTurnStart, .. })
		));
	}

	#[test]
	fn lifecycle_hooks_publish_observations() {
		let (gate, receiver) = HookGate::channel();
		let mut observe = subscription(HookPhase::Observe, 42);
		observe.event = HookEventId::HookEventTurnEnd;
		gate.subscribe("test", [observe]).unwrap();
		let hooks = LifecycleHooks::new(Arc::new(gate));
		hooks
			.notify(
				HookEventId::HookEventTurnEnd,
				serde_json::json!({"turn_id": "t", "status": "complete"}),
			)
			.expect("lifecycle observation");
		let dispatch = receiver.try_recv().expect("turn_end dispatch");
		assert_eq!(dispatch.event, HookEventId::HookEventTurnEnd);
		assert_eq!(
			serde_json::from_slice::<serde_json::Value>(&dispatch.payload).unwrap(),
			serde_json::json!({"turn_id": "t", "status": "complete"}),
		);
	}

	#[test]
	fn provider_failover_requires_a_nonempty_typed_route_chain() {
		let failover =
			ProviderFailover::decode_domain(br#"["model-a","model-b"]"#).expect("valid route chain");
		assert_eq!(failover.routes(), vec![sf!("model-a"), sf!("model-b")]);
		assert!(ProviderFailover::decode_domain(b"[]").is_none());
		assert!(ProviderFailover::decode_domain(b"not-json").is_none());
	}

	fn subscription(phase: HookPhase, id: u32) -> Subscription {
		Subscription {
			host: sf!("test"),
			source: SourceRef {
				layer:        0,
				publisher:    sf!("test"),
				extension_id: sf!("test"),
			},
			id,
			event: HookEventId::HookEventToolCall,
			phase,
			order: 0,
			on_failure: OnFailure::Defer,
			when: When::default(),
		}
	}

	#[test]
	fn mask_fast_path_stays_empty_until_subscription() {
		let (gate, _) = HookGate::channel();
		assert!(!gate.subscribed(HookEventId::HookEventToolCall));
		assert!(!gate.subscribed(HookEventId::HookEventMcpNotification));
		let tool = subscription(HookPhase::Observe, 1);
		let mut mcp = subscription(HookPhase::Observe, 2);
		mcp.event = HookEventId::HookEventMcpNotification;
		gate.subscribe("test", [tool, mcp]).unwrap();
		assert!(gate.subscribed(HookEventId::HookEventToolCall));
		assert!(gate.subscribed(HookEventId::HookEventMcpNotification));
	}

	#[tokio::test]
	async fn transform_is_ordered_and_trails_every_overwrite() {
		let (gate, receiver) = HookGate::channel();
		let mut first = subscription(HookPhase::Transform, 1);
		first.order = 1;
		let mut second = subscription(HookPhase::Transform, 2);
		second.order = 2;
		gate.subscribe("test", [first, second]).unwrap();
		let gate_future = gate.gate(
			HookEventId::HookEventToolCall,
			GateEvent::new(sf!("bash"), Bytes::from_static(b"{}")),
		);
		let driver = async {
			for expected in [1, 2] {
				let dispatch = receiver.recv_async().await.unwrap();
				let patch = HookPatch {
					target: None,
					args:   Some(Bytes::from(format!("{{\"n\":{expected}}}"))),
				};
				gate
					.answer(dispatch.dispatch_id, vec![(expected, GateDecision::Modify(patch))])
					.unwrap();
			}
		};
		let (outcome, ()) = tokio::join!(gate_future, driver);
		let GateOutcome::Allow { event, trail } = outcome else {
			panic!("expected allow");
		};
		assert_eq!(event.effective_args, Bytes::from_static(b"{\"n\":2}"));
		assert_eq!(trail.len(), 2);
	}

	#[tokio::test]
	async fn deny_short_circuits_later_phases() {
		let (gate, rx) = HookGate::channel();
		gate
			.subscribe("test", [
				subscription(HookPhase::Precheck, 1),
				subscription(HookPhase::Review, 2),
			])
			.unwrap();
		let work = gate.gate(
			HookEventId::HookEventToolCall,
			GateEvent::new(sf!("bash"), Bytes::from_static(b"{}")),
		);
		let driver = async {
			let dispatch = rx.recv_async().await.unwrap();
			gate
				.answer(dispatch.dispatch_id, vec![(1, GateDecision::Deny(sf!("no")))])
				.unwrap();
		};
		let (outcome, ()) = tokio::join!(work, driver);
		assert!(matches!(outcome, GateOutcome::Deny { .. }));
		assert!(rx.try_recv().is_err());
	}
	#[tokio::test]
	async fn fail_closed_subscription_synthesizes_deny_when_host_is_gone() {
		let (gate, receiver) = HookGate::channel();
		let mut required = subscription(HookPhase::Precheck, 3);
		required.on_failure = OnFailure::Deny;
		gate.subscribe("test", [required]).unwrap();
		drop(receiver);
		assert!(matches!(
			gate
				.gate(
					HookEventId::HookEventToolCall,
					GateEvent::new(sf!("bash"), Bytes::from_static(b"{}")),
				)
				.await,
			super::GateOutcome::Deny { .. }
		));
	}
	#[derive(Clone)]
	struct SettledEvent;
	impl HookEvent for SettledEvent {
		type Return = AgentSettled;

		const ID: HookEventId = HookEventId::HookEventAgentSettled;
		const REV: u32 = 1;

		fn encode_into(&self, _: &mut bytes::BytesMut) {}

		fn apply(&mut self, _: &HookPatch) -> Result<(), GateError> {
			Ok(())
		}
	}

	#[tokio::test]
	async fn domain_return_decodes_existing_domain_arm() {
		let (gate, rx) = HookGate::channel();
		let mut domain_subscription = subscription(HookPhase::Review, 9);
		domain_subscription.event = HookEventId::HookEventAgentSettled;
		gate.subscribe("test", [domain_subscription]).unwrap();
		let gate_future = gate.gate_domain(&SettledEvent);
		let driver = async {
			let dispatch = rx.recv_async().await.unwrap();
			gate
				.answer(dispatch.dispatch_id, vec![(
					9,
					GateDecision::Domain(Bytes::from_static(b"continue")),
				)])
				.unwrap();
		};
		let (outcome, ()) = tokio::join!(gate_future, driver);
		assert_eq!(outcome.winner, super::AgentSettled::Continue);
		assert_eq!(outcome.contributions.len(), 1);
	}

	/// One decision for every origin: the caller's rules, the hooks, then the
	/// rules again on what a hook made of the call. Extension hosts are asked
	/// about the model's calls only.
	#[tokio::test]
	async fn a_nested_call_passes_the_rules_and_the_in_process_hosts() {
		let (gate, receiver) = HookGate::channel();
		gate
			.subscribe("test", [subscription(HookPhase::Transform, 1)])
			.unwrap();
		let host = Arc::new(JudgingHost {
			judge: |payload: &serde_json::Value, _| {
				assert_eq!(payload["origin"], "eval");
				if payload["args"]["command"] == "ls" {
					let mut payload = payload.clone();
					payload["args"]["command"] = "rewritten".into();
					return super::NativeVerdict::Modify(payload);
				}
				super::NativeVerdict::Defer
			},
			asked: std::sync::atomic::AtomicUsize::new(0),
		});
		gate.attach_native(host, &[HookEventId::HookEventToolCall]);
		let hooks = LifecycleHooks::new(Arc::new(gate));
		let registry = omp_tool::Registry::new();
		struct RefusedCommand(Option<&'static str>);
		impl super::CallRules<()> for RefusedCommand {
			fn check(&self, _: &str, args: &serde_json::Value) -> Result<(), ()> {
				match self.0 {
					Some(refused) if args["command"] == refused => Err(()),
					_ => Ok(()),
				}
			}
		}
		for refused in [None, Some("ls"), Some("rewritten")] {
			let decision = hooks
				.authorize_call(
					&registry,
					super::CallRequest {
						origin:     super::CallOrigin::Eval,
						session_id: "s",
						turn_id:    "t",
						call_id:    "c",
						kind:       super::TargetKind::Core,
						identity:   omp_tool::ToolIdentity {
							name: sf!("bash"),
							rev:  omp_tool::Rev { family: Str::default(), n: 1 },
						},
						args:       serde_json::json!({"command": "ls"}),
						raw_args:   None,
					},
					&RefusedCommand(refused),
				)
				.await;
			match (refused, decision) {
				(None, Ok(call)) => assert_eq!(call.args["command"], "rewritten"),
				(Some(command), Err(super::CallRefusal::Rules { args, .. })) => {
					assert_eq!(args["command"], command);
				},
				other => panic!("{other:?}"),
			}
		}
		assert!(receiver.is_empty(), "a fail-open extension was asked about a nested call");
	}

	/// A nested call goes to every subscription that is fail-closed and to no
	/// other; without one, no extension host is asked at all.
	#[tokio::test]
	async fn a_nested_call_asks_only_the_fail_closed_subscriptions() {
		struct Unrestricted;
		impl super::CallRules<()> for Unrestricted {
			fn check(&self, _: &str, _: &serde_json::Value) -> Result<(), ()> {
				Ok(())
			}
		}
		let advisory = subscription(HookPhase::Review, 1);
		let mut guard = subscription(HookPhase::Review, 2);
		guard.on_failure = OnFailure::Deny;
		let mut observer = subscription(HookPhase::Observe, 3);
		observer.on_failure = OnFailure::Deny;
		let registry = omp_tool::Registry::new();
		for (origin, guarded, expected) in [
			(super::CallOrigin::Eval, false, vec![]),
			(super::CallOrigin::Eval, true, vec![2]),
			(super::CallOrigin::Model, true, vec![1, 2]),
		] {
			let (gate, receiver) = HookGate::channel();
			let gate = Arc::new(gate);
			let mut subscriptions = vec![advisory.clone(), observer.clone()];
			if guarded {
				subscriptions.push(guard.clone());
			}
			gate.subscribe("test", subscriptions).unwrap();
			let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
			let host = tokio::spawn({
				let (gate, asked) = (Arc::clone(&gate), Arc::clone(&asked));
				async move {
					while let Ok(dispatch) = receiver.recv_async().await {
						let id = dispatch.subscriptions[0].id;
						asked.lock().push(id);
						let decision = if id == 2 {
							GateDecision::Deny(sf!("no"))
						} else {
							GateDecision::Defer
						};
						gate
							.answer(dispatch.dispatch_id, vec![(id, decision)])
							.unwrap();
					}
				}
			});
			let decision = LifecycleHooks::new(gate)
				.authorize_call(
					&registry,
					super::CallRequest {
						origin,
						session_id: "s",
						turn_id: "t",
						call_id: "c",
						kind: super::TargetKind::Core,
						identity: omp_tool::ToolIdentity {
							name: sf!("bash"),
							rev:  omp_tool::Rev { family: Str::default(), n: 1 },
						},
						args: serde_json::json!({}),
						raw_args: None,
					},
					&Unrestricted,
				)
				.await;
			host.abort();
			assert_eq!(decision.is_err(), guarded, "{origin:?}: {decision:?}");
			assert_eq!(*asked.lock(), expected, "{origin:?}");
		}
	}

	/// A closed guard refuses its event for every caller and asks no host, and
	/// leaves every other event alone. A later subscription does not open it.
	#[tokio::test]
	async fn a_closed_guard_refuses_model_calls_and_nested_calls() {
		struct Unrestricted;
		impl super::CallRules<()> for Unrestricted {
			fn check(&self, _: &str, _: &serde_json::Value) -> Result<(), ()> {
				Ok(())
			}
		}
		let (gate, receiver) = HookGate::channel();
		let gate = Arc::new(gate);
		let hooks = LifecycleHooks::new(Arc::clone(&gate));
		let registry = omp_tool::Registry::new();
		let decide = async |origin| {
			hooks
				.authorize_call(
					&registry,
					super::CallRequest {
						origin,
						session_id: "s",
						turn_id: "t",
						call_id: "c",
						kind: super::TargetKind::Core,
						identity: omp_tool::ToolIdentity {
							name: sf!("bash"),
							rev:  omp_tool::Rev { family: Str::default(), n: 1 },
						},
						args: serde_json::json!({}),
						raw_args: None,
					},
					&Unrestricted,
				)
				.await
		};
		let origins = [super::CallOrigin::Model, super::CallOrigin::Eval];
		for origin in origins {
			assert!(decide(origin).await.is_ok(), "control: nothing guards {origin:?}");
		}
		gate.close_guards(
			sf!("acme"),
			Box::new([super::ClosedGuard {
				event:   HookEventId::HookEventToolCall,
				refusal: sf!("acme is down"),
			}]),
		);
		gate.replace_masks(0, 0);
		gate.subscribe("test", []).unwrap();
		for origin in origins {
			match decide(origin).await {
				Err(super::CallRefusal::Hook(reason)) => assert_eq!(reason, "acme is down"),
				other => panic!("{origin:?}: {other:?}"),
			}
		}
		assert!(!gate.subscribed(HookEventId::HookEventSubagentSpawn));
		gate.open_guards("another");
		assert!(decide(super::CallOrigin::Eval).await.is_err(), "only its owner opens a guard");
		gate.open_guards("acme");
		for origin in origins {
			assert!(decide(origin).await.is_ok(), "{origin:?} after the guard is back");
		}
		assert!(receiver.is_empty(), "a closed guard asked a host");
	}

	/// A scripted in-process host recording what it saw.
	struct ScriptedHost {
		reply:    super::NativeReply,
		seen:     parking_lot::Mutex<Vec<(HookEventId, serde_json::Value)>>,
		observed: parking_lot::Mutex<Vec<HookEventId>>,
	}

	impl ScriptedHost {
		fn new(reply: super::NativeReply) -> Arc<Self> {
			Arc::new(Self {
				reply,
				seen: parking_lot::Mutex::new(Vec::new()),
				observed: parking_lot::Mutex::new(Vec::new()),
			})
		}
	}

	impl super::NativeHookHost for ScriptedHost {
		fn decide<'a>(
			&'a self,
			event: HookEventId,
			payload: &'a serde_json::Value,
		) -> crate::director::BoxFut<'a, super::NativeReply> {
			self.seen.lock().push((event, payload.clone()));
			Box::pin(std::future::ready(self.reply.clone()))
		}

		fn observe(&self, event: HookEventId, _: &serde_json::Value) {
			self.observed.lock().push(event);
		}
	}

	fn context(body: &'static str) -> Vec<super::HookContext> {
		vec![super::HookContext::new(sf!("p@m"), Str::new_static(body))]
	}

	#[tokio::test]
	async fn native_denial_short_circuits_the_extension_procedure() {
		let (gate, receiver) = HookGate::channel();
		let mut precheck = subscription(HookPhase::Precheck, 1);
		precheck.event = HookEventId::HookEventBeforeAgentStart;
		gate.subscribe("test", [precheck]).unwrap();
		let host = ScriptedHost::new(super::NativeReply {
			verdict: super::NativeVerdict::Deny(sf!("plugin says no")),
			context: Vec::new(),
		});
		gate.attach_native(host.clone(), &[HookEventId::HookEventBeforeAgentStart]);
		let hooks = LifecycleHooks::new(Arc::new(gate));
		let outcome = hooks
			.evaluate(HookEventId::HookEventBeforeAgentStart, serde_json::json!({"text": "hi"}))
			.await;
		assert!(matches!(
			outcome,
			Err(LifecycleHookError::Denied { ref reason, .. }) if reason == "plugin says no"
		));
		assert_eq!(host.seen.lock().len(), 1);
		assert!(receiver.try_recv().is_err(), "no extension dispatch after a native denial");
	}

	/// An in-process host answering through `judge`, counting its calls.
	struct JudgingHost<F> {
		judge: F,
		asked: std::sync::atomic::AtomicUsize,
	}

	impl<F> super::NativeHookHost for JudgingHost<F>
	where
		F: Fn(&serde_json::Value, usize) -> super::NativeVerdict + Send + Sync + 'static,
	{
		fn decide<'a>(
			&'a self,
			_: HookEventId,
			payload: &'a serde_json::Value,
		) -> crate::director::BoxFut<'a, super::NativeReply> {
			let asked = self
				.asked
				.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
			let verdict = (self.judge)(payload, asked);
			Box::pin(std::future::ready(super::NativeReply { verdict, context: context("judged") }))
		}
	}

	fn call(command: &str) -> serde_json::Value {
		serde_json::json!({"target": {"name": "bash"}, "args": {"command": command}})
	}

	/// Runs the `tool_call` gate over `call("ls")` with a host answering through
	/// `judge` and an extension transform that makes it `call(rewrite)`; returns
	/// the outcome and how often the host was asked.
	async fn judged(
		judge: impl Fn(&serde_json::Value, usize) -> super::NativeVerdict + Send + Sync + 'static,
		rewrite: &str,
	) -> (Result<super::LifecycleAdmission, LifecycleHookError>, usize) {
		let (gate, receiver) = HookGate::channel();
		gate
			.subscribe("test", [subscription(HookPhase::Transform, 1)])
			.unwrap();
		let host = Arc::new(JudgingHost { judge, asked: std::sync::atomic::AtomicUsize::new(0) });
		gate.attach_native(host.clone(), &[HookEventId::HookEventToolCall]);
		let gate = Arc::new(gate);
		let hooks = LifecycleHooks::new(Arc::clone(&gate));
		let extension = async {
			let dispatch = receiver.recv_async().await.unwrap();
			let patch = HookPatch {
				target: None,
				args:   Some(Bytes::from(serde_json::to_vec(&call(rewrite)).unwrap())),
			};
			gate
				.answer(dispatch.dispatch_id, vec![(1, GateDecision::Modify(patch))])
				.unwrap();
		};
		let (outcome, ()) =
			tokio::join!(hooks.evaluate(HookEventId::HookEventToolCall, call("ls")), extension);
		(outcome, host.asked.load(std::sync::atomic::Ordering::Relaxed))
	}

	/// In-process hosts answer first, so an extension can rewrite the call they
	/// allowed. They judge the call that will run.
	#[tokio::test]
	async fn in_process_hosts_judge_the_call_an_extension_rewrote() {
		let guard = |payload: &serde_json::Value, _| {
			if payload["args"]["command"] == "rm" {
				super::NativeVerdict::Deny(sf!("guarded"))
			} else {
				super::NativeVerdict::Defer
			}
		};
		let (outcome, asked) = judged(guard, "rm").await;
		assert!(
			matches!(outcome, Err(LifecycleHookError::Denied { ref reason, .. }) if reason == "guarded"),
			"{outcome:?}"
		);
		assert_eq!(asked, 2);

		let (outcome, asked) = judged(guard, "pwd").await;
		let admission = outcome.expect("a harmless rewrite runs");
		assert_eq!(admission.payload, call("pwd"));
		assert_eq!((asked, admission.context.len()), (2, 2), "both judgements keep their context");

		let (outcome, asked) = judged(guard, "ls").await;
		outcome.expect("unchanged");
		assert_eq!(asked, 1, "an unchanged call is judged once");
	}

	/// The second judgement decides; it may not rewrite again.
	#[tokio::test]
	async fn a_host_that_keeps_rewriting_the_call_is_refused() {
		let restless = |_: &serde_json::Value, asked| {
			super::NativeVerdict::Modify(call(&format!("echo {asked}")))
		};
		let (outcome, asked) = judged(restless, "pwd").await;
		assert!(matches!(outcome, Err(LifecycleHookError::Denied { .. })), "{outcome:?}");
		assert_eq!(asked, 2);

		let settled = |_: &serde_json::Value, _| super::NativeVerdict::Modify(call("safe"));
		let (outcome, _) = judged(settled, "safe").await;
		assert_eq!(outcome.expect("a stable rewrite runs").payload, call("safe"));
	}

	#[tokio::test]
	async fn native_hosts_modify_and_contribute_context_without_extensions() {
		let (gate, receiver) = HookGate::channel();
		let host = ScriptedHost::new(super::NativeReply {
			verdict: super::NativeVerdict::Modify(serde_json::json!({"text": "rewritten"})),
			context: context("extra"),
		});
		gate.attach_native(host, &[HookEventId::HookEventBeforeAgentStart]);
		assert!(!gate.subscribed(HookEventId::HookEventBeforeAgentStart));
		assert!(gate.native_subscribed(HookEventId::HookEventBeforeAgentStart));
		assert!(!gate.native_subscribed(HookEventId::HookEventToolCall));
		let hooks = LifecycleHooks::new(Arc::new(gate));
		assert!(hooks.subscribed(HookEventId::HookEventBeforeAgentStart));
		let admission = hooks
			.admit(HookEventId::HookEventBeforeAgentStart, serde_json::json!({"text": "hi"}))
			.await
			.unwrap();
		assert_eq!(admission.payload, serde_json::json!({"text": "rewritten"}));
		assert_eq!(admission.context, context("extra"));
		assert!(receiver.try_recv().is_err());
	}

	#[tokio::test]
	async fn native_continue_wins_agent_settled_with_its_context() {
		let (gate, _receiver) = HookGate::channel();
		let host = ScriptedHost::new(super::NativeReply {
			verdict: super::NativeVerdict::Continue,
			context: context("keep going"),
		});
		gate.attach_native(host, &[HookEventId::HookEventAgentSettled]);
		let hooks = LifecycleHooks::new(Arc::new(gate));
		let settled = hooks.agent_settled(serde_json::json!({})).await;
		assert_eq!(settled.decision, AgentSettled::Continue);
		assert_eq!(settled.context, context("keep going"));

		let (gate, _receiver) = HookGate::channel();
		gate.attach_native(ScriptedHost::new(super::NativeReply::defer()), &[
			HookEventId::HookEventAgentSettled,
		]);
		let settled = LifecycleHooks::new(Arc::new(gate))
			.agent_settled(serde_json::json!({}))
			.await;
		assert_eq!(settled.decision, AgentSettled::Settle);
	}

	#[test]
	fn observations_reach_native_hosts_that_declared_the_event() {
		let (gate, _receiver) = HookGate::channel();
		let host = ScriptedHost::new(super::NativeReply::defer());
		gate.attach_native(host.clone(), &[HookEventId::HookEventTurnEnd]);
		let hooks = LifecycleHooks::new(Arc::new(gate));
		hooks
			.notify(HookEventId::HookEventTurnEnd, serde_json::json!({}))
			.unwrap();
		hooks
			.notify(HookEventId::HookEventTurnStart, serde_json::json!({}))
			.unwrap();
		assert_eq!(*host.observed.lock(), [HookEventId::HookEventTurnEnd]);
	}
}
