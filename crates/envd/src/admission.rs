//! Per-invocation admission gate between finalized arguments and authorization.

use std::{
	collections::BTreeMap,
	fs,
	io::{self, Cursor},
	path::{Component, Path, PathBuf},
	sync::Arc,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::{Bytes, BytesMut};
use flume::Receiver;
pub use omp_contract::posture::{
	APPROVAL_POSTURE_NOTICE, ApprovalMode, ApprovalPolicy, ApprovalPosture, ApprovalPostureReason,
	ApprovalSource, ApprovalTier, ConfiguredApproval, ProtectedTouch, Provenance, ResolvedApproval,
	SandboxState, SandboxUnavailable, call_approval_mode, effective_approval_mode, resolve_approval,
};
use omp_contract::{ApprovalRoute, ApprovalSource as DecisionSource, ApprovalSpec};
use omp_core::{Str, sf};
use omp_edit::modes::hashline::input::{Patch, SplitOptions};
use omp_proto::{
	env::v1::{Admission, AdmitInvocation},
	policy::v1::{BashCommand, BashIr, EffectEnvelope, PathRef, PolicyDenied},
};
use omp_shell::{
	analysis,
	parser::{Parser, ParserOptions},
};
use omp_tool::{Confinement, Effects, RegistryError};
use omp_tools::read::selector::expand_tilde;
use parking_lot::RwLock;
use serde_json::Value;
use thiserror::Error;
use tokio::{time, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::{
	approval_relay::OwnedApprovals,
	exec_settings::host_protected_write_paths,
	fetch_host::{NETWORK_APPROVAL_KIND, NamedFetches},
};

/// Constructs the sandbox `ctx` asks for and reports what applies.
#[must_use]
pub fn probe_sandbox(ctx: &omp_con::Ctx, workspace_root: &Path) -> SandboxState {
	crate::exec_sandbox::probe(&crate::exec_settings::SandboxSettings::from_con(ctx), workspace_root)
}

/// Name of the tool whose `command` argument is parsed into [`BashIr`].
const SHELL_TOOL: &str = "bash";

/// Name of the tool whose hashline `input` names the files it writes.
const EDIT_TOOL: &str = "edit";

/// Origin of a nested invocation admitted through the environment host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum DynamicInvocationSource {
	/// A target selected by the in-process shell's `dyn` builtin.
	ShellDyn,
	/// A device leaf a client called through the `InvokeDevice` frame.
	ClientDevice,
}

/// Typed refusal from nested dynamic-target admission.
#[derive(Debug, Error)]
pub(crate) enum DynamicAdmissionError {
	/// The resolved per-target policy denied the invocation.
	#[error("dynamic target `{target}` is denied by approval policy")]
	Denied {
		/// Exact resolved dynamic target.
		target: Str,
	},
	/// The target requires a prompt but no host approval route is installed.
	#[error("dynamic target `{target}` requires an unavailable approval route")]
	ApprovalUnavailable {
		/// Exact resolved dynamic target.
		target: Str,
	},
	/// Cancellation won while the target was awaiting approval.
	#[error("dynamic target `{target}` admission was cancelled")]
	Cancelled {
		/// Exact resolved dynamic target.
		target: Str,
	},
	/// The target's call could not be judged by its arguments: the envelope
	/// they scope reaches beyond the target's declared maximum, which is
	/// refused rather than admitted on that maximum, or its path no longer
	/// resolves a device. Rendered as the registry's refusal, which names the
	/// target's revision and the reason, as a slot call's refusal is.
	#[error(transparent)]
	Unjudged {
		/// The registry's refusal of the judgment.
		source: RegistryError,
	},
}

/// Whether `leaf` is a device leaf the host asks for on every call, in every
/// approval mode, unless an operator policy names the leaf or its root (ADR
/// 0081 R3). The pinned leaf is `start` under a delegate root
/// (`exec_<family>/start`): it starts remote execution the operator pays for.
/// Admission judges such a call by the leaf's own path, so its prompt names the
/// leaf.
pub(crate) fn is_pinned_leaf(leaf: &str) -> bool {
	leaf
		.split_once('/')
		.is_some_and(|(root, sub)| sub == "start" && crate::device_root::is_delegate_root(root))
}

/// Shared admission authority for targets resolved inside another tool.
///
/// Dynamic and native routes pass the resolved target's own [`Effects`] and
/// [`Confinement`] here; the containing tool's broader declaration and its
/// sandbox never substitute for the target-specific decision.
#[derive(Clone)]
pub(crate) struct DynamicAdmission {
	mode:      ConfiguredApproval,
	sandbox:   SandboxState,
	overrides: Arc<BTreeMap<Str, ApprovalPolicy>>,
	route:     Arc<RwLock<Option<ApprovalRoute>>>,
}

impl DynamicAdmission {
	/// Builds a cloneable nested admission authority from frozen tool policy.
	pub(crate) fn new(
		mode: ConfiguredApproval,
		sandbox: SandboxState,
		overrides: BTreeMap<Str, ApprovalPolicy>,
		route: Option<ApprovalRoute>,
	) -> Self {
		Self { mode, sandbox, overrides: Arc::new(overrides), route: Arc::new(RwLock::new(route)) }
	}

	/// Replaces the host route used by subsequent dynamic approval prompts.
	pub(crate) fn bind_route(&self, route: Option<ApprovalRoute>) {
		*self.route.write() = route;
	}

	/// Resolves and enforces one target's live effect declaration.
	///
	/// A prompt asks `relay`, the connection that issued the containing
	/// command, when there is one, and never falls back to the host route: a
	/// relay whose connection closed decides the prompt as unreachable. Without
	/// a relay the route the host bound answers, if any.
	///
	/// The prompt holds one requirement for the target's tier, unless that
	/// tier is a fetch, and, when the target fetches, one `network`
	/// requirement per host `fetches` names (the distinct hosts the target
	/// reaches), plus the target's own for the remainder when some host is
	/// left unnamed or none is named ([`NamedFetches::subjects`]). Every
	/// requirement offers `once` and `session`, so a session grant covers the
	/// target, or the one host, it names.
	#[expect(
		clippy::too_many_arguments,
		reason = "one admission joins the target, its declaration, its origin and its approver"
	)]
	pub(crate) async fn admit(
		&self,
		invocation_id: Str,
		target: Str,
		effects: &Effects,
		confinement: Confinement,
		fetches: &NamedFetches,
		source: DynamicInvocationSource,
		relay: Option<&OwnedApprovals>,
		cancellation: CancellationToken,
	) -> Result<ResolvedApproval, DynamicAdmissionError> {
		if cancellation.is_cancelled() {
			return Err(DynamicAdmissionError::Cancelled { target });
		}
		let user_policy = self
			.overrides
			.get(&target)
			.or_else(|| {
				self
					.overrides
					.get(target.as_str().split('/').next().unwrap_or_default())
			})
			.copied();
		let pinned = is_pinned_leaf(target.as_str()) && user_policy.is_none();
		let mut resolved = resolve_approval(
			invocation_id.clone(),
			target.clone(),
			effects,
			confinement,
			self.mode,
			self.sandbox,
			if pinned {
				Some(ApprovalPolicy::Prompt)
			} else {
				user_policy
			},
		);
		if pinned {
			resolved.source = ApprovalSource::Host;
			resolved.policy_key = None;
		}
		match resolved.policy {
			ApprovalPolicy::Allow => return Ok(resolved),
			ApprovalPolicy::Deny => {
				return Err(DynamicAdmissionError::Denied { target });
			},
			ApprovalPolicy::Prompt => {},
		}
		// A relay outranks the host route and never falls back to it.
		let route = if relay.is_some() {
			None
		} else {
			self.route.read().clone()
		};
		let tier: &'static str = resolved.tier.into();
		let origin: &'static str = source.into();
		let confinement: &'static str = confinement.into();
		let requirement = |title: Str, body: Str, subject: Str, kind: &'static str| ApprovalSpec {
			title,
			body,
			subject,
			kind: Str::new_static(kind),
			scopes: vec![sf!("once"), sf!("session")],
			default: None,
			route: sf!("user"),
			approver: None,
			timeout_ms: 0,
			unreachable: sf!("fail_closed"),
			require_human: false,
			pattern: None,
			evidence: vec![sf!("invocation_source={origin}"), sf!("confinement={confinement}")],
		};
		let fetched = effects
			.fetch
			.is_some()
			.then(|| fetches.subjects(target.as_str()))
			.into_iter()
			.flatten()
			.map(|(subject, about)| {
				requirement(
					sf!("Approve dynamic fetch"),
					sf!("Allow dynamic target `{target}` to fetch from {about}?"),
					subject,
					NETWORK_APPROVAL_KIND,
				)
			});
		let reasons = (resolved.tier != ApprovalTier::Fetch || pinned)
			.then(|| {
				requirement(
					sf!("Approve dynamic target"),
					sf!("Allow dynamic target `{target}`?"),
					target.clone(),
					tier,
				)
			})
			.into_iter()
			.chain(fetched)
			.collect::<Vec<_>>();
		let ticket = match (relay, route) {
			(Some(relay), _) => {
				// Dropping the relayed prompt withdraws its query.
				tokio::select! {
					biased;
					() = cancellation.cancelled() => {
						return Err(DynamicAdmissionError::Cancelled { target });
					},
					ticket = relay.request(Some(invocation_id), reasons, epoch_millis()) => ticket,
				}
			},
			(None, Some(route)) => {
				route
					.request_cancellable(
						Some(invocation_id),
						reasons,
						epoch_millis(),
						cancellation.clone(),
					)
					.await
			},
			(None, None) => return Err(DynamicAdmissionError::ApprovalUnavailable { target }),
		};
		let Some(decision) = ticket.decision else {
			return Err(DynamicAdmissionError::ApprovalUnavailable { target });
		};
		if decision.approved {
			return Ok(resolved);
		}
		if decision.source == DecisionSource::Unavailable && cancellation.is_cancelled() {
			return Err(DynamicAdmissionError::Cancelled { target });
		}
		Err(DynamicAdmissionError::Denied { target })
	}
}

fn epoch_millis() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// A finalized admission result, with policy transformation applied before the
/// executor can observe arguments.
pub enum AdmissionDecision {
	/// The effective canonical arguments and regenerated shell facts.
	Allowed {
		/// RFC 8785-compatible serde canonical argument bytes for the executor.
		raw:       Bytes,
		/// Shell facts regenerated from the effective command, when applicable.
		bash:      Option<BashIr>,
		/// Whether the answer carried an argument patch, so the effective
		/// arguments may differ from the committed ones the call was judged on.
		rewritten: bool,
	},
	/// A refusal carrying the one wire vocabulary for policy denial.
	Denied(PolicyDenied),
}

/// A protocol or transformation failure while admitting an invocation.
#[derive(Debug, Error)]
pub enum AdmissionError {
	/// Arguments ended in a value that cannot be transformed as an object.
	#[error("finalized invocation arguments must be a JSON object")]
	ArgumentsNotObject,
	/// A policy transform was not a valid JSON merge patch.
	#[error("admission argument patch is not valid JSON")]
	InvalidPatch,
	/// The admission response belonged to another invocation.
	#[error("admission response invocation id did not match the pending invocation")]
	WrongInvocation,
	/// No admission query has reached the finalized-arguments transition.
	#[error("admission response arrived before finalized arguments")]
	NotPending,
	/// The query's single response has already been accepted.
	#[error("admission response was already supplied")]
	AlreadyAnswered,
}

/// One cache invalidation target derived from a mutating GitHub CLI command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GithubMutationTarget {
	/// Explicit `owner/repo`, absent when the command targets the active
	/// repository.
	pub(crate) repo:   Option<Str>,
	/// Resource family (`issue` or `pr`).
	pub(crate) kind:   Str,
	/// Explicit issue or pull-request number when statically known.
	pub(crate) number: Option<u64>,
}

/// Derives only mutating issue/PR operations from admitted BashIR.
///
/// Dynamic words are ignored rather than guessed, and read-only `gh` actions
/// never invalidate cache entries.
pub(crate) fn github_mutation_targets(bash: &BashIr) -> Vec<GithubMutationTarget> {
	let mut targets = Vec::new();
	for command in &bash.commands {
		if command.name.as_deref() != Some("gh")
			|| command.argv.iter().any(|argument| argument.dynamic)
		{
			continue;
		}
		let argv = command
			.argv
			.iter()
			.map(|argument| argument.text.as_str())
			.collect::<Vec<_>>();
		let Some(kind_index) = argv
			.iter()
			.position(|argument| matches!(*argument, "issue" | "pr"))
		else {
			continue;
		};
		let Some(action) = argv.get(kind_index + 1).copied() else {
			continue;
		};
		if !matches!(
			action,
			"create"
				| "edit" | "close"
				| "reopen"
				| "delete"
				| "comment"
				| "lock" | "unlock"
				| "pin" | "unpin"
				| "transfer"
				| "merge"
				| "ready"
				| "review"
		) {
			continue;
		}
		let repo = option_value(&argv, "-R")
			.or_else(|| option_value(&argv, "--repo"))
			.or_else(|| inline_option(&argv, "--repo="))
			.map(Str::new);
		let number = argv
			.iter()
			.skip(kind_index + 2)
			.find_map(|argument| argument.trim_start_matches('#').parse::<u64>().ok());
		targets.push(GithubMutationTarget { repo, kind: Str::new(argv[kind_index]), number });
	}
	targets
}

fn option_value<'a>(arguments: &[&'a str], option: &str) -> Option<&'a str> {
	arguments
		.windows(2)
		.find_map(|pair| (pair[0] == option).then_some(pair[1]))
}

fn inline_option<'a>(arguments: &[&'a str], prefix: &str) -> Option<&'a str> {
	arguments
		.iter()
		.find_map(|argument| argument.strip_prefix(prefix))
}

/// Env-owned one-shot admission state for one invocation.
pub struct AdmissionGate {
	invocation_id:      Str,
	tool_name:          Str,
	deadline:           Instant,
	fragments:          BytesMut,
	requested:          Option<Value>,
	query_emitted:      bool,
	/// Absent while the policy waits on the committed arguments' effects
	/// ([`Self::argument_scoped`]); [`Self::resolve_pending`] fixes it.
	policy:             Option<ApprovalPolicy>,
	defer_until_commit: bool,
	/// What the environment named of the staged call's fetches
	/// ([`Self::name_fetch_hosts`]); empty when it does not fetch.
	fetches:            NamedFetches,
	answer_tx:          Option<flume::Sender<Admission>>,
	answer_rx:          Receiver<Admission>,
	/// The opt-in builtins (ADR 0054 D6) the call's shell registers, snapshot
	/// when the gate opens; its shell commands are analysed under them.
	enabled_builtins:   Arc<[Str]>,
	/// What only the user may change (ADR 0072 Q2): a call that writes under
	/// one of these asks whatever the policy allows
	/// ([`Self::with_protected_paths`]); with none, only `omp config` writes do.
	protected:          Arc<[PathBuf]>,
}

impl AdmissionGate {
	/// Starts an OPEN invocation gate whose deadline is enforced by env.
	#[cfg(test)]
	pub(crate) fn new(invocation_id: Str, tool_name: Str, deadline: Duration) -> Self {
		Self::with_policy(invocation_id, tool_name, deadline, ApprovalPolicy::Prompt)
	}

	/// Starts an OPEN invocation gate with its resolved admission policy.
	pub(crate) fn with_policy(
		invocation_id: Str,
		tool_name: Str,
		deadline: Duration,
		policy: ApprovalPolicy,
	) -> Self {
		Self::with_policy_mode(invocation_id, tool_name, deadline, Some(policy), false)
	}

	/// Starts a caller-composed gate whose query uses only committed arguments.
	pub(crate) fn with_deferred_policy(
		invocation_id: Str,
		tool_name: Str,
		deadline: Duration,
		policy: ApprovalPolicy,
	) -> Self {
		Self::with_policy_mode(invocation_id, tool_name, deadline, Some(policy), true)
	}

	/// Starts the gate of a tool whose effects are scoped to each call's
	/// arguments, given the policy its declared maximum resolves to.
	///
	/// The query uses only committed arguments. A maximum that is allowed or
	/// denied fixes the policy now: approval is monotonic in the envelope, so
	/// every narrower call resolves the same way. A maximum that prompts
	/// leaves the policy pending until [`Self::resolve_pending`] judges the
	/// committed call, and until then the caller withholds every speculative
	/// fragment from the executor ([`Self::requires_external_answer`]).
	pub(crate) fn argument_scoped(
		invocation_id: Str,
		tool_name: Str,
		deadline: Duration,
		maximum: ApprovalPolicy,
	) -> Self {
		let policy = (maximum != ApprovalPolicy::Prompt).then_some(maximum);
		Self::with_policy_mode(invocation_id, tool_name, deadline, policy, true)
	}

	fn with_policy_mode(
		invocation_id: Str,
		tool_name: Str,
		deadline: Duration,
		policy: Option<ApprovalPolicy>,
		defer_until_commit: bool,
	) -> Self {
		let (answer_tx, answer_rx) = flume::bounded(1);
		Self {
			invocation_id,
			tool_name,
			deadline: Instant::now() + deadline,
			fragments: BytesMut::new(),
			requested: None,
			query_emitted: false,
			policy,
			defer_until_commit,
			fetches: NamedFetches::default(),
			answer_tx: Some(answer_tx),
			answer_rx,
			enabled_builtins: Arc::from([]),
			protected: Arc::from([]),
		}
	}

	/// Analyses the call's shell command under `enabled`, the opt-in builtins
	/// (ADR 0054 D6) its shell registers, instead of none.
	#[must_use]
	pub(crate) fn with_enabled_builtins(mut self, enabled: Arc<[Str]>) -> Self {
		self.enabled_builtins = enabled;
		self
	}

	/// Asks before a call that touches `protected` or runs an `omp config`
	/// write ([`protected_touch`]), whatever the policy allows; a denial still
	/// refuses.
	#[must_use]
	pub(crate) fn with_protected_paths(mut self, protected: Arc<[PathBuf]>) -> Self {
		self.protected = protected;
		self
	}

	/// Appends one raw argument fragment and emits a query once it is one JSON
	/// document. Further fragments remain the caller's protocol violation.
	///
	/// `effects` is the envelope the call is judged by, which the query
	/// reports.
	pub(crate) fn push_fragment(
		&mut self,
		fragment: &str,
		cwd: &Path,
		root: &Path,
		effects: &Effects,
	) -> Option<AdmitInvocation> {
		if self.query_emitted {
			return None;
		}
		if self.defer_until_commit {
			return None;
		}
		self.fragments.extend_from_slice(fragment.as_bytes());
		let value = serde_json::from_slice::<Value>(&self.fragments).ok()?;
		if !value.is_object() {
			return None;
		}
		self.finish_query(value, cwd, root, effects)
	}

	/// Accepts the `ArgsCommitted` arguments `raw` as this call's one argument
	/// document, replacing any incomplete speculative fragments, before
	/// anything is decided from them: they must be one JSON object. A gate
	/// that has already emitted its query keeps it and ignores `raw`.
	///
	/// Nothing is judged from arguments the gate refuses: a pending policy
	/// stays pending ([`Self::resolve_pending`]), so the call keeps withholding
	/// what it streams until a commit the gate accepts is judged.
	pub(crate) fn stage(&mut self, raw: &[u8]) -> Result<(), AdmissionError> {
		if self.query_emitted {
			return Ok(());
		}
		let value =
			serde_json::from_slice::<Value>(raw).map_err(|_| AdmissionError::ArgumentsNotObject)?;
		if !value.is_object() {
			return Err(AdmissionError::ArgumentsNotObject);
		}
		self.fragments.clear();
		self.fragments.extend_from_slice(raw);
		self.requested = Some(value);
		Ok(())
	}

	/// Emits the one query for the staged arguments ([`Self::stage`]), or
	/// answers it internally under a fixed policy. `None` once the query was
	/// emitted, or with nothing staged.
	///
	/// `effects` is the envelope the staged call was judged by, which the
	/// query reports beside the hosts its fetches reach and whether some
	/// reach a host left unnamed ([`Self::name_fetch_hosts`]).
	pub(crate) fn emit(
		&mut self,
		cwd: &Path,
		root: &Path,
		effects: &Effects,
	) -> Option<AdmitInvocation> {
		if self.query_emitted {
			return None;
		}
		let value = self.requested.take()?;
		self.finish_query(value, cwd, root, effects)
	}

	/// Stages the committed arguments and emits their query in one step.
	#[cfg(test)]
	pub(crate) fn finalize(
		&mut self,
		raw: &[u8],
		cwd: &Path,
		root: &Path,
	) -> Result<Option<AdmitInvocation>, AdmissionError> {
		self.stage(raw)?;
		Ok(self.emit(cwd, root, &Effects::empty()))
	}

	/// Records what the environment's resolvers named of the staged call's
	/// fetches, for its query: every host they could name, each asked on its
	/// own, and whether some fetch reaches a host they could not, which is
	/// asked as the tool's own. Only a staged call is named: like
	/// [`Self::resolve_pending`], nothing is recorded from arguments the gate
	/// did not accept, nor after the query was emitted.
	pub(crate) fn name_fetch_hosts(&mut self, fetches: NamedFetches) {
		if self.is_staged() {
			self.fetches = fetches;
		}
	}

	fn finish_query(
		&mut self,
		value: Value,
		cwd: &Path,
		root: &Path,
		effects: &Effects,
	) -> Option<AdmitInvocation> {
		let bash = bash_ir(&self.tool_name, &value, cwd, root, &self.enabled_builtins);
		// A call that touches what only the user may change asks in every mode,
		// `yolo` included (ADR 0072 Q2); a pending policy asks anyway.
		if touch_of(&self.tool_name, bash.as_ref(), &value, effects, root, &self.protected).is_some()
		{
			self.policy = self.policy.map(ApprovalPolicy::touching_protected);
		}
		self.requested = Some(value);
		self.query_emitted = true;
		match self.policy {
			// A policy still pending at this point asks rather than allows.
			Some(ApprovalPolicy::Prompt) | None => Some(AdmitInvocation {
				invocation_id: self.invocation_id.to_string(),
				bash,
				deadline_ms: self
					.deadline
					.saturating_duration_since(Instant::now())
					.as_millis()
					.try_into()
					.unwrap_or(u64::MAX),
				effects: Some(EffectEnvelope::from(effects)),
				fetch: self.fetches.hosts().iter().map(Into::into).collect(),
				fetch_unnamed: self.fetches.is_partly_unnamed(),
				props: Default::default(),
			}),
			Some(ApprovalPolicy::Allow) => {
				self
					.answer(Admission {
						invocation_id: self.invocation_id.to_string(),
						allow: true,
						..Admission::default()
					})
					.expect("an internally resolved admission is answered exactly once");
				None
			},
			Some(ApprovalPolicy::Deny) => {
				self
					.answer(Admission {
						invocation_id: self.invocation_id.to_string(),
						allow: false,
						denied: Some(approval_denial(&self.invocation_id, &self.tool_name)),
						..Admission::default()
					})
					.expect("an internally resolved admission is answered exactly once");
				None
			},
		}
	}

	/// Accepts Core's one answer without allowing it to block the dispatcher.
	pub(crate) fn answer(&mut self, admission: Admission) -> Result<(), AdmissionError> {
		if !self.query_emitted {
			return Err(AdmissionError::NotPending);
		}
		if admission.invocation_id != self.invocation_id {
			return Err(AdmissionError::WrongInvocation);
		}
		let Some(answer_tx) = self.answer_tx.take() else {
			return Err(AdmissionError::AlreadyAnswered);
		};
		answer_tx
			.send(admission)
			.map_err(|_| AdmissionError::AlreadyAnswered)
	}

	/// Reports whether Core's one admission answer has arrived.
	pub(crate) const fn is_answered(&self) -> bool {
		self.query_emitted && self.answer_tx.is_none()
	}

	/// Returns whether the caller must answer before effective arguments commit.
	///
	/// A pending policy counts: until the committed call is judged, nothing
	/// the call streams may reach its executor.
	pub(crate) const fn requires_external_answer(&self) -> bool {
		!matches!(self.policy, Some(ApprovalPolicy::Allow | ApprovalPolicy::Deny))
	}

	/// Whether committed arguments are staged ([`Self::stage`]) and their query
	/// is not yet emitted: the one moment the call is judged from them.
	pub(crate) const fn is_staged(&self) -> bool {
		!self.query_emitted && self.requested.is_some()
	}

	/// Fixes a pending policy from the staged call's effects. A policy already
	/// fixed is kept, and a gate with no staged arguments stays pending, so a
	/// policy is only ever resolved from arguments the gate accepted.
	pub(crate) const fn resolve_pending(&mut self, policy: ApprovalPolicy) {
		if self.policy.is_none() && self.is_staged() {
			self.policy = Some(policy);
		}
	}

	/// Whether the policy still waits on the committed call's effects.
	pub(crate) const fn is_pending(&self) -> bool {
		self.policy.is_none()
	}

	/// Returns the deadline for a query that is waiting on Core.
	pub(crate) fn pending_deadline(&self) -> Option<Instant> {
		(self.query_emitted && self.answer_tx.is_some()).then_some(self.deadline)
	}

	/// Converts an unanswered query whose deadline has elapsed into env's
	/// synthetic denial. The connection loop owns this transition.
	pub(crate) fn expire(&mut self, now: Instant) -> Option<PolicyDenied> {
		(self.query_emitted && self.answer_tx.is_some() && now >= self.deadline).then(|| {
			self.answer_tx.take();
			timeout_denial(&self.invocation_id)
		})
	}

	/// Waits for Core's answer through the env-owned deadline, synthesizing the
	/// structured fail-closed denial when it expires or the relay closes.
	pub(crate) async fn decide(&self, cwd: &Path, root: &Path) -> AdmissionDecision {
		let admission = match self.answer_rx.try_recv() {
			Ok(admission) => admission,
			Err(flume::TryRecvError::Empty) => {
				let answer = time::timeout_at(self.deadline, self.answer_rx.recv_async()).await;
				let Ok(Ok(admission)) = answer else {
					return AdmissionDecision::Denied(timeout_denial(&self.invocation_id));
				};
				admission
			},
			Err(flume::TryRecvError::Disconnected) => {
				return AdmissionDecision::Denied(timeout_denial(&self.invocation_id));
			},
		};
		if !admission.allow {
			return AdmissionDecision::Denied(
				admission
					.denied
					.unwrap_or_else(|| timeout_denial(&self.invocation_id)),
			);
		}
		let Some(requested) = self.requested.as_ref() else {
			return AdmissionDecision::Denied(timeout_denial(&self.invocation_id));
		};
		let Ok((raw, bash)) = apply_admission_patch(
			requested,
			&admission.args_patch,
			&self.tool_name,
			cwd,
			root,
			&self.enabled_builtins,
		) else {
			return AdmissionDecision::Denied(invalid_patch_denial(&self.invocation_id));
		};
		AdmissionDecision::Allowed { raw, bash, rewritten: !admission.args_patch.is_empty() }
	}
}

/// Refuses an envelope that would widen the resolved tool declaration.
pub fn effects_narrow_or_refuse(
	requested: Option<&EffectEnvelope>,
	maximum: &Effects,
) -> Option<Effects> {
	let requested = requested.map(Effects::try_from).transpose().ok()?;
	match requested {
		Some(requested) if !requested.is_empty() => maximum.narrow(requested),
		Some(_) | None => Some(maximum.clone()),
	}
}

fn apply_admission_patch(
	requested: &Value,
	patch: &[u8],
	tool_name: &str,
	cwd: &Path,
	root: &Path,
	enabled: &[Str],
) -> Result<(Bytes, Option<BashIr>), AdmissionError> {
	let mut effective = requested.clone();
	if !patch.is_empty() {
		let patch = serde_json::from_slice(patch).map_err(|_| AdmissionError::InvalidPatch)?;
		merge_patch(&mut effective, patch);
	}
	if !effective.is_object() {
		return Err(AdmissionError::ArgumentsNotObject);
	}
	let raw = serde_json::to_vec(&effective).map_err(|_| AdmissionError::InvalidPatch)?;
	let bash = bash_ir(tool_name, &effective, cwd, root, enabled);
	Ok((Bytes::from(raw), bash))
}

fn merge_patch(target: &mut Value, patch: Value) {
	let Value::Object(patch) = patch else {
		*target = patch;
		return;
	};
	if !target.is_object() {
		*target = Value::Object(Default::default());
	}
	let Value::Object(target) = target else {
		return;
	};
	for (key, value) in patch {
		if value.is_null() {
			target.remove(&key);
		} else {
			merge_patch(target.entry(key).or_insert(Value::Null), value);
		}
	}
}

/// Renders a shell parse failure once at this model-facing fault boundary.
fn parse_fault(cause: impl std::fmt::Display) -> String {
	cause.to_string()
}

/// The opt-in names this build registers for `enabled` (ADR 0054 D6). `all`
/// expands to every name offered here, so `tar` is in it only with
/// `cap-shell-archive` on unix; an explicit name this build does not offer is
/// dropped. The analyzer's arms follow exactly what the shell registers.
pub(crate) fn registered_builtin_names(enabled: &[Str]) -> Vec<Str> {
	if enabled.is_empty() {
		return Vec::new();
	}
	omp_shell_builtins::extra_builtins::<omp_shell::extensions::DefaultShellExtensions>(enabled)
		.into_iter()
		.map(|(name, _)| Str::new_static(name))
		.collect()
}

/// Parses a shell call's command into [`BashIr`], analysed with the opt-in
/// builtins `enabled` registered (ADR 0054 D6).
pub(crate) fn bash_ir(
	tool_name: &str,
	args: &Value,
	cwd: &Path,
	root: &Path,
	enabled: &[Str],
) -> Option<BashIr> {
	if tool_name != SHELL_TOOL {
		return None;
	}
	let command = args.get("command")?.as_str()?;
	let mut parser = Parser::new(Cursor::new(command), &ParserOptions::default());
	Some(match parser.parse_program() {
		Ok(program) => BashIr::from(&analysis::analyze_with(
			&program,
			cwd.to_string_lossy().as_ref(),
			root.to_string_lossy().as_ref(),
			&registered_builtin_names(enabled),
		)),
		Err(error) => BashIr {
			source: command.to_owned(),
			parse_ok: false,
			parse_error: Some(parse_fault(error)),
			..BashIr::default()
		},
	})
}

/// The protected write locations of this host.
///
/// They are the sandbox's protected set ([`host_protected_write_paths`]).
/// Without a home it still protects the data store; without a data directory
/// the set is empty. A call that touches one asks in every approval mode
/// ([`protected_touch`]).
pub fn host_protected_paths() -> Arc<[PathBuf]> {
	host_protected_write_paths().into()
}

/// What a call's arguments touch that only the user may change (ADR 0072 Q2).
///
/// That is an `omp config set` or `omp config unset` command, or a write
/// under one of `protected` by a shell command, a write-tier call's `path`
/// argument or an `edit` section, relative paths resolved against `root`.
///
/// The shell rule is a heuristic over the parsed command. A command name,
/// word or path the parser cannot read statically (a variable, `$(...)`,
/// `eval`, a script, an alias) is not seen, so with `sv_sandbox_mode off`
/// an unsandboxed shell that hides `omp config` or the path still changes
/// the configuration.
pub fn protected_touch(
	tool_name: &str,
	args: &Value,
	effects: &Effects,
	root: &Path,
	protected: &[PathBuf],
) -> Option<ProtectedTouch> {
	let bash = bash_ir(tool_name, args, root, root, &[]);
	touch_of(tool_name, bash.as_ref(), args, effects, root, protected)
}

fn touch_of(
	tool_name: &str,
	bash: Option<&BashIr>,
	args: &Value,
	effects: &Effects,
	root: &Path,
	protected: &[PathBuf],
) -> Option<ProtectedTouch> {
	if bash.is_some_and(|bash| bash.commands.iter().any(runs_config_write)) {
		return Some(ProtectedTouch::ConfigCommand);
	}
	if protected.is_empty() {
		return None;
	}
	let shell_write = bash.is_some_and(|bash| {
		bash
			.writes
			.iter()
			.filter_map(shell_target)
			.any(|target| is_protected(&target, protected))
	});
	let authored_write = ApprovalTier::from_effects(effects) >= ApprovalTier::Write
		&& writes_authored_target(tool_name, args, root, protected);
	(shell_write || authored_write).then_some(ProtectedTouch::Path)
}

/// Whether `command` runs `omp config set` or `omp config unset`: a literal
/// `omp` word in any folder (so a wrapper such as `env` or `sudo` counts),
/// then `config` and `set` or `unset` among its later non-option words.
fn runs_config_write(command: &BashCommand) -> bool {
	let mut words = command
		.argv
		.iter()
		.filter(|argument| !argument.dynamic)
		.map(|argument| argument.text.trim_matches(['"', '\'']));
	if !words.any(|word| {
		Path::new(word)
			.file_name()
			.is_some_and(|name| name == "omp")
	}) {
		return false;
	}
	let mut operands = words.filter(|word| !word.starts_with('-'));
	operands.any(|word| word == "config") && matches!(operands.next(), Some("set" | "unset"))
}

/// The absolute target of a shell write: the one the analysis resolved, or
/// one spelled from `~`, the only expansion resolved here.
fn shell_target(path: &PathRef) -> Option<PathBuf> {
	if let Some(resolved) = path.resolved.as_deref().or(path.absolute.as_deref()) {
		return Some(PathBuf::from(resolved));
	}
	let lexical = path.lexical.as_str();
	((lexical == "~" || lexical.starts_with("~/"))
		&& !lexical.contains(['$', '`', '*', '?', '[', '{']))
	.then(|| expand_tilde(lexical, None))
}

/// Whether a write-tier call names a target under one of `protected`: its
/// `path` argument, or a section path of an `edit` call's hashline input,
/// relative to `root` and spelled from `~` as the file tools resolve them.
fn writes_authored_target(
	tool_name: &str,
	args: &Value,
	root: &Path,
	protected: &[PathBuf],
) -> bool {
	let under = |target: &str| is_protected(&root.join(expand_tilde(target, None)), protected);
	args.get("path").and_then(Value::as_str).is_some_and(&under)
		|| (tool_name == EDIT_TOOL
			&& args
				.get("input")
				.and_then(Value::as_str)
				.and_then(|input| Patch::parse(input, &SplitOptions::default()).ok())
				.is_some_and(|patch| {
					patch
						.sections
						.iter()
						.any(|section| under(section.path.as_str()))
				}))
}

/// Whether `target` lies under one of `protected`, compared by component
/// after [`resolve_target`]. A target that cannot be resolved counts as
/// protected.
fn is_protected(target: &Path, protected: &[PathBuf]) -> bool {
	match resolve_target(target) {
		Ok(resolved) => protected
			.iter()
			.any(|location| resolved.starts_with(location)),
		Err(_) => true,
	}
}

/// `target` made absolute, with symbolic links resolved through every
/// existing prefix and `..` applied in order. A `..` after a missing folder
/// cancels it, which is exact because a missing folder is not a link: a
/// write to `new/../notes.md` lands in the workspace.
fn resolve_target(target: &Path) -> io::Result<PathBuf> {
	let mut resolved = PathBuf::new();
	for component in std::path::absolute(target)?.components() {
		match component {
			Component::CurDir => {},
			Component::ParentDir => {
				resolved.pop();
			},
			named => {
				resolved.push(named);
				if fs::symlink_metadata(&resolved).is_ok() {
					resolved = fs::canonicalize(&resolved)?;
				}
			},
		}
	}
	Ok(resolved)
}

fn timeout_denial(invocation_id: &str) -> PolicyDenied {
	PolicyDenied {
		reason:      "admission deadline elapsed".into(),
		code:        "admission_timeout".into(),
		decision_id: invocation_id.to_owned(),
		rules:       Vec::new(),
		props:       Default::default(),
	}
}

fn invalid_patch_denial(invocation_id: &str) -> PolicyDenied {
	PolicyDenied {
		reason:      "admission transformation was invalid".into(),
		code:        "admission_invalid_patch".into(),
		decision_id: invocation_id.to_owned(),
		rules:       Vec::new(),
		props:       Default::default(),
	}
}

/// The denial for an admission transformation whose effective arguments need
/// effects beyond the envelope the call was admitted under.
pub(crate) fn widened_effects_denial(invocation_id: &str) -> PolicyDenied {
	PolicyDenied {
		reason:      "admission transformation widened the call's effects".into(),
		code:        "admission_effects_widened".into(),
		decision_id: invocation_id.to_owned(),
		rules:       Vec::new(),
		props:       Default::default(),
	}
}

fn approval_denial(invocation_id: &str, tool_name: &str) -> PolicyDenied {
	PolicyDenied {
		reason:      format!("tool `{tool_name}` is denied by approval policy"),
		code:        "approval_policy_denied".into(),
		decision_id: invocation_id.to_owned(),
		rules:       vec![format!("tools.approval.{tool_name}")],
		props:       Default::default(),
	}
}

#[cfg(test)]
mod tests {
	use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

	use bytes::Bytes;
	use omp_contract::{
		ApprovalBook, ApprovalDecision, ApprovalRoute, ApprovalScope,
		ApprovalSource as DecisionSource,
	};
	use omp_core::{Str, sf};
	use omp_proto::{
		env::v1::{Admission, SandboxState as WireSandboxState},
		policy::v1::{EffectEnvelope, ExecEffects},
	};
	use omp_tool::{
		Confinement, DesktopEffects, DocEffects, Effects, ExecEffects as ToolExecEffects,
		FetchEffects, InferenceEffects, Usd,
	};
	use proptest::prelude::*;
	use tokio::time;
	use tokio_util::sync::CancellationToken;

	use super::{
		AdmissionDecision, AdmissionError, AdmissionGate, ApprovalMode, ApprovalPolicy,
		ApprovalPosture, ApprovalSource, ApprovalTier, ConfiguredApproval, DynamicAdmission,
		DynamicAdmissionError, DynamicInvocationSource, ProtectedTouch, Provenance, SandboxState,
		SandboxUnavailable, apply_admission_patch, bash_ir, call_approval_mode,
		effective_approval_mode, effects_narrow_or_refuse, github_mutation_targets,
		registered_builtin_names, resolve_approval,
	};
	use crate::fetch_host::{FetchHost, NamedFetches};

	const UNAVAILABLE: SandboxState =
		SandboxState::Unavailable { cause: SandboxUnavailable::BackendUnavailable };

	const fn explicit(mode: ApprovalMode) -> ConfiguredApproval {
		ConfiguredApproval {
			mode,
			provenance: Provenance::Explicit,
			workspace_trust: omp_ext::workspace_trust::WorkspaceTrust::Trusted,
		}
	}

	const fn defaulted(mode: ApprovalMode) -> ConfiguredApproval {
		ConfiguredApproval {
			mode,
			provenance: Provenance::Default,
			workspace_trust: omp_ext::workspace_trust::WorkspaceTrust::Trusted,
		}
	}

	/// The unknown ceiling an undeclared host tool registers is the `exec`
	/// tier: it prompts under `write`, `always-ask` and a sandbox-kept default
	/// `yolo` (a `Host` tool), and only an explicit `yolo` admits it. A host
	/// tool that declares a read-only envelope is admitted even under
	/// `always-ask`.
	#[test]
	fn undeclared_host_tools_are_exec_and_declared_reads_are_not() {
		let unknown = Effects::unknown();
		assert_eq!(ApprovalTier::from_effects(&unknown), ApprovalTier::Exec);
		for (configured, policy) in [
			(explicit(ApprovalMode::AlwaysAsk), ApprovalPolicy::Prompt),
			(explicit(ApprovalMode::Write), ApprovalPolicy::Prompt),
			(defaulted(ApprovalMode::Yolo), ApprovalPolicy::Prompt),
			(explicit(ApprovalMode::Yolo), ApprovalPolicy::Allow),
		] {
			let resolved = resolve_approval(
				"call",
				"host_tool",
				&unknown,
				Confinement::Host,
				configured,
				SandboxState::Active,
				None,
			);
			assert_eq!(resolved.policy, policy, "{configured:?}");
		}
		let read = Effects {
			documents: Some(DocEffects { read: true, write_globs: Arc::from([]) }),
			..Effects::empty()
		};
		let resolved = resolve_approval(
			"call",
			"host_tool",
			&read,
			Confinement::Host,
			explicit(ApprovalMode::AlwaysAsk),
			SandboxState::Active,
			None,
		);
		assert_eq!((resolved.tier, resolved.policy), (ApprovalTier::Read, ApprovalPolicy::Allow));
	}

	/// A fetch is its own tier between read and write: `always-ask` prompts
	/// for it, `write`, the default and an explicit `yolo` allow it, and a
	/// fetch beside a write or an exec effect takes the higher tier. A fetch
	/// is never empty and never mutates the environment.
	#[test]
	fn a_fetch_sits_between_read_and_write() {
		let fetch = Effects { fetch: Some(FetchEffects { credentials: true }), ..Effects::empty() };
		assert_eq!(ApprovalTier::from_effects(&fetch), ApprovalTier::Fetch);
		assert!(!fetch.is_empty());
		assert!(!fetch.mutates_environment());
		for (configured, policy) in [
			(explicit(ApprovalMode::AlwaysAsk), ApprovalPolicy::Prompt),
			(explicit(ApprovalMode::Write), ApprovalPolicy::Allow),
			(defaulted(ApprovalMode::Yolo), ApprovalPolicy::Allow),
			(explicit(ApprovalMode::Yolo), ApprovalPolicy::Allow),
		] {
			let decision = resolve_approval(
				"fetch-1",
				"read",
				&fetch,
				Confinement::Host,
				configured,
				SandboxState::Off,
				None,
			);
			assert_eq!(
				(decision.tier, decision.policy),
				(ApprovalTier::Fetch, policy),
				"{configured:?}"
			);
		}
		let fetch_and_write = Effects {
			documents: Some(DocEffects { read: true, write_globs: Arc::from([sf!("**")]) }),
			..fetch.clone()
		};
		assert_eq!(ApprovalTier::from_effects(&fetch_and_write), ApprovalTier::Write);
		let fetch_and_exec = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..fetch
		};
		assert_eq!(ApprovalTier::from_effects(&fetch_and_exec), ApprovalTier::Exec);
	}

	/// A requested fetch narrows a declared fetch only when it asks for no
	/// credentials the maximum withholds, and never when the maximum denies
	/// fetching; the envelope survives the policy wire.
	#[test]
	fn fetch_narrowing_and_wire_round_trip() {
		let anonymous =
			Effects { fetch: Some(FetchEffects { credentials: false }), ..Effects::empty() };
		let credentialed =
			Effects { fetch: Some(FetchEffects { credentials: true }), ..Effects::empty() };
		assert!(anonymous.is_subset_of(&credentialed));
		assert!(!credentialed.is_subset_of(&anonymous));
		assert!(!anonymous.is_subset_of(&Effects::empty()));
		assert!(Effects::empty().is_subset_of(&anonymous));
		let wire = EffectEnvelope::from(&credentialed);
		assert_eq!(Effects::try_from(&wire).expect("decodes"), credentialed);
	}

	#[test]
	fn yolo_needs_a_sandbox_unless_the_user_asked_for_it() {
		use ApprovalMode::{AlwaysAsk, Write, Yolo};
		for (configured, sandbox, effective) in [
			(defaulted(Yolo), SandboxState::Active, Yolo),
			(defaulted(Yolo), SandboxState::Off, Write),
			(defaulted(Yolo), UNAVAILABLE, Write),
			(explicit(Yolo), SandboxState::Active, Yolo),
			(explicit(Yolo), SandboxState::Off, Yolo),
			(explicit(Yolo), UNAVAILABLE, Yolo),
			(explicit(Write), SandboxState::Active, Write),
			(explicit(Write), SandboxState::Off, Write),
			(explicit(Write), UNAVAILABLE, Write),
			(defaulted(Write), SandboxState::Off, Write),
			(explicit(AlwaysAsk), SandboxState::Active, AlwaysAsk),
			(explicit(AlwaysAsk), SandboxState::Off, AlwaysAsk),
			(explicit(AlwaysAsk), UNAVAILABLE, AlwaysAsk),
			(defaulted(AlwaysAsk), UNAVAILABLE, AlwaysAsk),
		] {
			assert_eq!(
				effective_approval_mode(configured, sandbox),
				effective,
				"{configured:?} under sandbox {sandbox}"
			);
		}
	}

	#[test]
	fn explicit_yolo_untrusted_clamps_exec_but_preserves_tool_override() {
		use omp_ext::workspace_trust::WorkspaceTrust;
		let effects = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([sf!("*")]), network: false }),
			..Effects::empty()
		};
		for sandbox in [SandboxState::Active, SandboxState::Off, UNAVAILABLE] {
			for confinement in [Confinement::Host, Confinement::ExecSandbox] {
				for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Trusted] {
					let configured =
						ConfiguredApproval { workspace_trust: trust, ..explicit(ApprovalMode::Yolo) };
					let decision = resolve_approval(
						"exec",
						"probe",
						&effects,
						confinement,
						configured,
						sandbox,
						None,
					);
					assert_eq!(decision.tier, ApprovalTier::Exec);
					assert_eq!(
						decision.policy,
						if trust == WorkspaceTrust::Untrusted {
							ApprovalPolicy::Prompt
						} else {
							ApprovalPolicy::Allow
						}
					);
					assert_eq!(
						decision.mode,
						if trust == WorkspaceTrust::Untrusted {
							ApprovalMode::Write
						} else {
							ApprovalMode::Yolo
						}
					);
					for policy in [ApprovalPolicy::Allow, ApprovalPolicy::Deny, ApprovalPolicy::Prompt] {
						let overridden = resolve_approval(
							"exec",
							"probe",
							&effects,
							confinement,
							configured,
							sandbox,
							Some(policy),
						);
						assert_eq!(overridden.policy, policy);
						assert_eq!(overridden.source, ApprovalSource::User);
					}
				}
			}
		}
	}

	#[test]
	fn untrusted_yolo_posture_reports_typed_clamp_even_inside_sandbox() {
		let configured = ConfiguredApproval {
			workspace_trust: omp_ext::workspace_trust::WorkspaceTrust::Untrusted,
			..explicit(ApprovalMode::Yolo)
		};
		for sandbox in [SandboxState::Active, SandboxState::Off, UNAVAILABLE] {
			let posture = ApprovalPosture::resolve(configured, sandbox).expect("trust clamp notice");
			assert_eq!(posture.configured, ApprovalMode::Yolo);
			assert_eq!(posture.effective, ApprovalMode::Write);
			assert_eq!(posture.reason, super::ApprovalPostureReason::UntrustedWorkspace);
			assert_eq!(posture.workspace_trust, configured.workspace_trust);
			assert_eq!(posture.sandbox, sandbox);
			assert!(posture.downgraded());
			assert!(posture.body().contains("untrusted"));
			let payload = serde_json::to_value(posture).expect("typed posture");
			assert_eq!(payload["reason"], "untrusted_workspace");
		}
	}

	#[test]
	fn only_a_constructed_sandbox_confines() {
		assert!(SandboxState::Active.confines());
		assert!(!SandboxState::Off.confines());
		assert!(!UNAVAILABLE.confines());
		for cause in [SandboxUnavailable::UnsupportedHost, SandboxUnavailable::PolicyRejected] {
			assert!(!SandboxState::Unavailable { cause }.confines());
		}
	}

	#[test]
	fn the_posture_is_reported_with_typed_facts_and_only_when_it_applies() {
		let downgraded = ApprovalPosture::resolve(defaulted(ApprovalMode::Yolo), UNAVAILABLE)
			.expect("a defaulted yolo without a sandbox is downgraded");
		assert!(downgraded.downgraded());
		assert_eq!(
			serde_json::to_value(downgraded).expect("typed notice payload serializes"),
			serde_json::json!({
				"configured": "yolo",
				"provenance": "default",
				"effective": "write",
				"sandbox": { "state": "unavailable", "cause": "backend_unavailable" },
				"workspace_trust": "trusted",
				"reason": "default_without_sandbox",
			})
		);
		assert!(downgraded.body().contains("backend_unavailable"));

		let respected = ApprovalPosture::resolve(explicit(ApprovalMode::Yolo), SandboxState::Off)
			.expect("an explicit yolo without a sandbox is reported");
		assert!(!respected.downgraded());
		assert_eq!(respected.effective, ApprovalMode::Yolo);
		assert_eq!(respected.provenance, Provenance::Explicit);
		assert!(respected.body().contains("unconfined"));

		for (configured, sandbox) in [
			(defaulted(ApprovalMode::Yolo), SandboxState::Active),
			(explicit(ApprovalMode::Yolo), SandboxState::Active),
			(explicit(ApprovalMode::Write), SandboxState::Off),
			(explicit(ApprovalMode::AlwaysAsk), UNAVAILABLE),
		] {
			assert_eq!(
				ApprovalPosture::resolve(configured, sandbox),
				None,
				"{configured:?} under {sandbox}"
			);
		}
	}

	#[test]
	fn exec_sandboxed_tools_are_exec_tier_unless_a_sandbox_confines_them() {
		use ApprovalPolicy::{Allow, Prompt};
		let none = Effects::empty();
		for (sandbox, configured, policy) in [
			(SandboxState::Active, defaulted(ApprovalMode::Yolo), Allow),
			(SandboxState::Active, explicit(ApprovalMode::Write), Allow),
			(SandboxState::Active, explicit(ApprovalMode::AlwaysAsk), Allow),
			(SandboxState::Off, defaulted(ApprovalMode::Yolo), Prompt),
			(UNAVAILABLE, defaulted(ApprovalMode::Yolo), Prompt),
			(SandboxState::Off, explicit(ApprovalMode::Yolo), Allow),
			(UNAVAILABLE, explicit(ApprovalMode::Yolo), Allow),
			(SandboxState::Off, explicit(ApprovalMode::Write), Prompt),
			(SandboxState::Off, explicit(ApprovalMode::AlwaysAsk), Prompt),
		] {
			// The marker decides, not the name: any sandboxed tool escalates.
			for name in ["bash", "hub", "sandboxed_probe"] {
				let decision = resolve_approval(
					"shell",
					name,
					&none,
					Confinement::ExecSandbox,
					configured,
					sandbox,
					None,
				);
				assert_eq!(
					decision.policy, policy,
					"{name} under {configured:?} with sandbox {sandbox}"
				);
				assert_eq!(
					decision.tier,
					if sandbox.confines() {
						ApprovalTier::Read
					} else {
						ApprovalTier::Exec
					}
				);
			}
		}
		// An effect-free `Host` tool stays read tier whatever its name and the
		// sandbox: a tool called `bash` is not escalated by its name.
		for name in ["bash", "think"] {
			for sandbox in [SandboxState::Active, SandboxState::Off, UNAVAILABLE] {
				let decision = resolve_approval(
					"t",
					name,
					&none,
					Confinement::Host,
					defaulted(ApprovalMode::Yolo),
					sandbox,
					None,
				);
				assert_eq!((decision.tier, decision.policy), (ApprovalTier::Read, Allow), "{name}");
			}
		}
		// A per-tool override stays authoritative without a sandbox, both ways.
		for (override_policy, expected) in
			[(ApprovalPolicy::Allow, Allow), (ApprovalPolicy::Deny, ApprovalPolicy::Deny)]
		{
			let decision = resolve_approval(
				"shell",
				"bash",
				&none,
				Confinement::ExecSandbox,
				defaulted(ApprovalMode::Yolo),
				SandboxState::Off,
				Some(override_policy),
			);
			assert_eq!((decision.policy, decision.source), (expected, ApprovalSource::User));
		}
	}

	/// One envelope per tier-deciding effect domain.
	fn tier_envelopes() -> [(&'static str, Effects, ApprovalTier); 7] {
		[
			(
				"document read",
				Effects {
					documents: Some(DocEffects { read: true, write_globs: Arc::from([]) }),
					..Effects::empty()
				},
				ApprovalTier::Read,
			),
			(
				"document write",
				Effects {
					documents: Some(DocEffects {
						read:        true,
						write_globs: Arc::from([sf!("**")]),
					}),
					..Effects::empty()
				},
				ApprovalTier::Write,
			),
			(
				"network",
				Effects {
					exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
					..Effects::empty()
				},
				ApprovalTier::Exec,
			),
			(
				"commands",
				Effects {
					exec: Some(ToolExecEffects { commands: Arc::from([sf!("*")]), network: false }),
					..Effects::empty()
				},
				ApprovalTier::Exec,
			),
			(
				"inference",
				Effects {
					inference: Some(InferenceEffects {
						max_requests: 1,
						max_usd:      Usd::from_nanos(1),
					}),
					..Effects::empty()
				},
				ApprovalTier::Exec,
			),
			(
				"desktop input",
				Effects {
					desktop: Some(DesktopEffects {
						capture:       false,
						accessibility: false,
						clipboard:     false,
						input:         true,
					}),
					..Effects::empty()
				},
				ApprovalTier::Exec,
			),
			// Until the owner decides how desktop reads are approved.
			(
				"desktop read",
				Effects {
					desktop: Some(DesktopEffects {
						capture:       true,
						accessibility: true,
						clipboard:     true,
						input:         false,
					}),
					..Effects::empty()
				},
				ApprovalTier::Exec,
			),
		]
	}

	/// The decision-4 rule: a defaulted `yolo` that only an active sandbox
	/// keeps alive covers the tools that sandbox confines. A `Host` tool runs
	/// under `write` for that call, so its read and write tiers proceed and its
	/// exec tier prompts; an explicit `yolo` is respected for every tool.
	#[test]
	fn a_defaulted_yolo_covers_only_sandboxed_tools() {
		use ApprovalMode::{AlwaysAsk, Write, Yolo};
		use ApprovalPolicy::{Allow, Prompt};
		let sandboxes = [SandboxState::Active, SandboxState::Off, UNAVAILABLE];
		let modes = [defaulted(Yolo), explicit(Yolo), explicit(Write), explicit(AlwaysAsk)];
		for (domain, effects, declared_tier) in tier_envelopes() {
			for confinement in
				[Confinement::Host, Confinement::ExecSandbox, Confinement::DocumentAuthority]
			{
				for configured in modes {
					for sandbox in sandboxes {
						let decision = resolve_approval(
							"call",
							"tool",
							&effects,
							confinement,
							configured,
							sandbox,
							None,
						);
						let tier = if confinement.sandboxed() && !sandbox.confines() {
							ApprovalTier::Exec
						} else {
							declared_tier
						};
						// A defaulted yolo survives only where a sandbox confines
						// this very tool; every other configuration is unchanged.
						let mode = match (configured.mode, configured.provenance) {
							(Yolo, Provenance::Default)
								if !(confinement.sandboxed() && sandbox.confines()) =>
							{
								Write
							},
							(mode, _) => mode,
						};
						let allowed = match mode {
							AlwaysAsk => tier <= ApprovalTier::Read,
							Write => tier <= ApprovalTier::Write,
							Yolo => true,
						};
						let context = format!("{domain} {confinement} {configured:?} {sandbox}");
						assert_eq!(decision.confinement, confinement, "{context}");
						assert_eq!(decision.tier, tier, "{context}");
						assert_eq!(decision.mode, mode, "{context}");
						// `/security` reports the same per-call mode admission applies.
						assert_eq!(
							call_approval_mode(configured, sandbox, confinement),
							mode,
							"{context}"
						);
						assert_eq!(decision.policy, if allowed { Allow } else { Prompt }, "{context}");
						assert_eq!(decision.source, ApprovalSource::Mode, "{context}");
					}
				}
			}
		}
		// The headline rows, spelled out.
		let [read, write, network, ..] = tier_envelopes().map(|(_, effects, _)| effects);
		let host = |effects: &Effects, configured| {
			resolve_approval(
				"call",
				"web_search",
				effects,
				Confinement::Host,
				configured,
				SandboxState::Active,
				None,
			)
			.policy
		};
		assert_eq!(host(&network, defaulted(Yolo)), Prompt);
		assert_eq!(host(&read, defaulted(Yolo)), Allow);
		assert_eq!(host(&write, defaulted(Yolo)), Allow);
		assert_eq!(host(&network, explicit(Yolo)), Allow);
		let bash = resolve_approval(
			"call",
			"bash",
			&Effects::empty(),
			Confinement::ExecSandbox,
			defaulted(Yolo),
			SandboxState::Active,
			None,
		);
		assert_eq!((bash.mode, bash.policy), (Yolo, Allow));
	}

	fn sandbox_states() -> [SandboxState; 5] {
		[
			SandboxState::Active,
			SandboxState::Off,
			SandboxState::Unavailable { cause: SandboxUnavailable::UnsupportedHost },
			SandboxState::Unavailable { cause: SandboxUnavailable::BackendUnavailable },
			SandboxState::Unavailable { cause: SandboxUnavailable::PolicyRejected },
		]
	}

	/// Every state, its cause included, survives the `ServerHello` wire, each
	/// as its own value, and a hello that reports none reads as none.
	#[test]
	fn every_sandbox_state_round_trips_the_hello_wire() {
		let states = sandbox_states();
		for (index, state) in states.iter().enumerate() {
			assert_eq!(SandboxState::from_wire(state.to_wire()), Some(*state));
			assert_ne!(state.to_wire(), WireSandboxState::Unspecified);
			for other in &states[index + 1..] {
				assert_ne!(state.to_wire(), other.to_wire(), "{state:?} and {other:?} share a value");
			}
		}
		assert_eq!(SandboxState::from_wire(WireSandboxState::Unspecified), None);
	}

	fn any_effects() -> impl Strategy<Value = Effects> {
		(
			proptest::option::of((any::<bool>(), any::<bool>())),
			proptest::option::of((any::<bool>(), any::<bool>())),
			proptest::option::of((0_u32..3, 0_u64..3)),
			proptest::option::of((any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())),
			0_u32..3,
		)
			.prop_map(|(documents, exec, inference, desktop, subagents)| Effects {
				documents: documents.map(|(read, write)| DocEffects {
					read,
					write_globs: if write {
						Arc::from([sf!("**")])
					} else {
						Arc::from([])
					},
				}),
				exec: exec.map(|(commands, network)| ToolExecEffects {
					commands: if commands {
						Arc::from([sf!("*")])
					} else {
						Arc::from([])
					},
					network,
				}),
				inference: inference.map(|(max_requests, nanos)| InferenceEffects {
					max_requests,
					max_usd: Usd::from_nanos(nanos),
				}),
				desktop: desktop.map(|(capture, accessibility, clipboard, input)| DesktopEffects {
					capture,
					accessibility,
					clipboard,
					input,
				}),
				fetch: None,
				process: None,
				subagents,
			})
	}

	fn any_configured() -> impl Strategy<Value = ConfiguredApproval> {
		(
			prop_oneof![
				Just(ApprovalMode::AlwaysAsk),
				Just(ApprovalMode::Write),
				Just(ApprovalMode::Yolo),
			],
			prop_oneof![Just(Provenance::Default), Just(Provenance::Explicit)],
		)
			.prop_map(|(mode, provenance)| ConfiguredApproval {
				mode,
				provenance,
				workspace_trust: omp_ext::workspace_trust::WorkspaceTrust::Trusted,
			})
	}

	fn any_override() -> impl Strategy<Value = Option<ApprovalPolicy>> {
		proptest::option::of(prop_oneof![
			Just(ApprovalPolicy::Allow),
			Just(ApprovalPolicy::Deny),
			Just(ApprovalPolicy::Prompt),
		])
	}

	proptest! {
		/// "Not auto-approved merely because the sandbox is active", made
		/// exact: a `Host` tool gets the same decision under every sandbox
		/// state, for every mode, provenance, override and effect envelope.
		#[test]
		fn host_tools_are_admitted_as_if_no_sandbox_existed(
			effects in any_effects(),
			configured in any_configured(),
			override_policy in any_override(),
		) {
			let decide = |sandbox| {
				resolve_approval(
					"call",
					"host_tool",
					&effects,
					Confinement::Host,
					configured,
					sandbox,
					override_policy,
				)
			};
			let unconfined = decide(SandboxState::Off);
			for sandbox in sandbox_states() {
				prop_assert_eq!(&decide(sandbox), &unconfined, "{}", sandbox);
			}
		}
	}
	proptest! {
		/// `DocumentAuthority` tools are admitted identically to `Host` tools:
		/// the sandbox never changes their decision.
		#[test]
		fn document_authority_tools_are_admitted_as_if_no_sandbox_existed(
			effects in any_effects(),
			configured in any_configured(),
			override_policy in any_override(),
		) {
			let decide = |sandbox| {
				resolve_approval(
					"call",
					"doc_tool",
					&effects,
					Confinement::DocumentAuthority,
					configured,
					sandbox,
					override_policy,
				)
			};
			let unconfined = decide(SandboxState::Off);
			for sandbox in sandbox_states() {
				prop_assert_eq!(&decide(sandbox), &unconfined, "{}", sandbox);
			}
		}
	}

	#[tokio::test]
	async fn deadline_synthesizes_a_structured_denial() {
		let gate = AdmissionGate::new(sf!("call"), sf!("bash"), Duration::ZERO);
		let AdmissionDecision::Denied(denied) =
			gate.decide(Path::new("/work"), Path::new("/work")).await
		else {
			panic!("elapsed admission deadline must deny");
		};
		assert_eq!(denied.code, "admission_timeout");
	}

	#[tokio::test]
	async fn allow_policy_finalizes_without_emitting_a_query() {
		let mut gate = AdmissionGate::with_policy(
			sf!("call"),
			sf!("bash"),
			Duration::ZERO,
			ApprovalPolicy::Allow,
		);
		assert!(
			gate
				.finalize(br#"{"command":"echo allowed"}"#, Path::new("/work"), Path::new("/work"))
				.expect("valid arguments")
				.is_none()
		);
		let AdmissionDecision::Allowed { raw, .. } =
			gate.decide(Path::new("/work"), Path::new("/work")).await
		else {
			panic!("allow policy must admit");
		};
		assert_eq!(raw, Bytes::from_static(br#"{"command":"echo allowed"}"#));
	}

	#[tokio::test]
	async fn deny_policy_finalizes_without_emitting_a_query() {
		let mut gate =
			AdmissionGate::with_policy(sf!("call"), sf!("bash"), Duration::ZERO, ApprovalPolicy::Deny);
		assert!(
			gate
				.finalize(br#"{"command":"echo denied"}"#, Path::new("/work"), Path::new("/work"))
				.expect("valid arguments")
				.is_none()
		);
		let AdmissionDecision::Denied(denied) =
			gate.decide(Path::new("/work"), Path::new("/work")).await
		else {
			panic!("deny policy must refuse");
		};
		assert_eq!(denied.code, "approval_policy_denied");
		assert_eq!(denied.decision_id, "call");
		assert_eq!(denied.rules, ["tools.approval.bash"]);
	}

	#[tokio::test]
	async fn prompt_policy_emits_a_query_and_waits_for_an_answer() {
		let mut gate = AdmissionGate::new(sf!("call"), sf!("bash"), Duration::from_secs(1));
		assert!(
			gate
				.finalize(br#"{"command":"echo prompt"}"#, Path::new("/work"), Path::new("/work"))
				.expect("valid arguments")
				.is_some()
		);
		assert!(
			time::timeout(
				Duration::from_millis(10),
				gate.decide(Path::new("/work"), Path::new("/work")),
			)
			.await
			.is_err(),
			"prompt policy must wait for the client admission answer"
		);
		gate
			.answer(Admission { invocation_id: "call".into(), allow: true, ..Admission::default() })
			.expect("prompt answer");
		assert!(matches!(
			gate.decide(Path::new("/work"), Path::new("/work")).await,
			AdmissionDecision::Allowed { rewritten: false, .. }
		));

		// Only an answer that carries a patch reports rewritten arguments.
		let mut gate = AdmissionGate::new(sf!("call"), sf!("bash"), Duration::from_secs(1));
		assert!(
			gate
				.finalize(br#"{"command":"echo prompt"}"#, Path::new("/work"), Path::new("/work"))
				.expect("valid arguments")
				.is_some()
		);
		gate
			.answer(Admission {
				invocation_id: "call".into(),
				allow: true,
				args_patch: Bytes::from_static(br#"{"command":"echo patched"}"#),
				..Admission::default()
			})
			.expect("prompt answer");
		let AdmissionDecision::Allowed { raw, rewritten: true, .. } =
			gate.decide(Path::new("/work"), Path::new("/work")).await
		else {
			panic!("a patched answer admits rewritten arguments");
		};
		assert_eq!(raw, Bytes::from_static(br#"{"command":"echo patched"}"#));
	}

	/// A gate whose tool scopes effects to its arguments, and whose maximum
	/// prompts, decides nothing before the committed call: it withholds every
	/// fragment from the executor and emits no early query, resolves nothing
	/// from a commit it refuses, then follows the policy the staged call's
	/// effects resolve to. Left unresolved, it asks.
	#[tokio::test]
	async fn an_argument_scoped_gate_waits_for_the_committed_call() {
		let (cwd, root) = (Path::new("/work"), Path::new("/work"));
		let committed = br#"{"action":"run","code":"x","read_only":true}"#;
		let scoped = |maximum| {
			AdmissionGate::argument_scoped(
				sf!("call"),
				sf!("computer"),
				Duration::from_secs(1),
				maximum,
			)
		};

		let mut gate = scoped(ApprovalPolicy::Prompt);
		assert!(gate.is_pending());
		assert!(gate.requires_external_answer(), "a pending gate streams nothing");
		assert!(
			gate
				.push_fragment(r#"{"read_only":true}"#, cwd, root, &Effects::empty())
				.is_none()
		);
		assert!(!gate.is_staged(), "fragments never stage a scoped gate");
		gate.resolve_pending(ApprovalPolicy::Allow);
		assert!(gate.is_pending(), "nothing is resolved before arguments are staged");
		// Serde's sequence form, malformed JSON, a scalar: a commit the gate
		// refuses stages nothing, so nothing is resolved from it and the call
		// keeps withholding what it streams.
		for refused in [br#"["run","x",true,null]"#.as_slice(), br#"{"action":"#, b"7"] {
			assert!(matches!(gate.stage(refused), Err(AdmissionError::ArgumentsNotObject)));
			assert!(!gate.is_staged());
			gate.resolve_pending(ApprovalPolicy::Allow);
			assert!(gate.is_pending(), "{}", String::from_utf8_lossy(refused));
			assert!(gate.requires_external_answer());
		}
		gate.stage(committed).expect("valid arguments");
		assert!(gate.is_staged());
		gate.resolve_pending(ApprovalPolicy::Allow);
		assert!(!gate.is_pending());
		assert!(!gate.requires_external_answer());
		assert!(
			gate.emit(cwd, root, &Effects::empty()).is_none(),
			"an allowed call is answered internally"
		);
		assert!(!gate.is_staged());
		// A repeated commit after the query is ignored, never rescoped.
		gate
			.stage(br#"{"action":"run","code":"y"}"#)
			.expect("a repeated commit is ignored");
		assert!(!gate.is_staged());
		let AdmissionDecision::Allowed { raw, rewritten, .. } = gate.decide(cwd, root).await else {
			panic!("a call resolved to allow is admitted");
		};
		assert_eq!(raw, Bytes::from_static(committed));
		assert!(!rewritten, "an answer without a patch rewrites nothing");

		let mut gate = scoped(ApprovalPolicy::Prompt);
		gate.stage(committed).expect("valid arguments");
		gate.resolve_pending(ApprovalPolicy::Prompt);
		gate.resolve_pending(ApprovalPolicy::Allow);
		assert!(gate.requires_external_answer(), "a fixed policy is kept");
		assert!(gate.emit(cwd, root, &Effects::empty()).is_some());

		let mut unresolved = scoped(ApprovalPolicy::Prompt);
		assert!(
			unresolved
				.finalize(committed, cwd, root)
				.expect("valid arguments")
				.is_some(),
			"an unresolved policy asks"
		);

		// A maximum that is allowed or denied fixes every narrower call now,
		// and still finalizes only from the committed arguments.
		let mut allowed = scoped(ApprovalPolicy::Allow);
		assert!(!allowed.is_pending());
		assert!(!allowed.requires_external_answer());
		assert!(
			allowed
				.push_fragment(r#"{"read_only":false}"#, cwd, root, &Effects::empty())
				.is_none()
		);
		assert!(
			allowed
				.finalize(committed, cwd, root)
				.expect("valid arguments")
				.is_none()
		);
		let AdmissionDecision::Allowed { raw, .. } = allowed.decide(cwd, root).await else {
			panic!("an allowed maximum admits");
		};
		assert_eq!(raw, Bytes::from_static(committed));
		let mut denied = scoped(ApprovalPolicy::Deny);
		assert!(!denied.requires_external_answer());
		assert!(
			denied
				.finalize(committed, cwd, root)
				.expect("valid arguments")
				.is_none()
		);
		let AdmissionDecision::Denied(denial) = denied.decide(cwd, root).await else {
			panic!("a denied maximum refuses");
		};
		assert_eq!(denial.code, "approval_policy_denied");
	}

	/// The query reports the envelope the staged call was judged by, the
	/// hosts named for its fetches and whether some fetch reaches a host left
	/// unnamed; what was named before the arguments were staged, or after the
	/// query, is never reported.
	#[test]
	fn the_query_reports_the_judged_envelope_and_named_hosts() {
		let (cwd, root) = (Path::new("/work"), Path::new("/work"));
		let fetch = Effects { fetch: Some(FetchEffects { credentials: false }), ..Effects::empty() };
		let docs = FetchHost::http("docs.rs", 443);
		let mut gate = AdmissionGate::argument_scoped(
			sf!("call"),
			sf!("read"),
			Duration::from_secs(1),
			ApprovalPolicy::Prompt,
		);
		gate.name_fetch_hosts(NamedFetches::named([FetchHost::ssh("early")]));
		gate
			.stage(br#"{"path":"https://docs.rs/serde"}"#)
			.expect("valid arguments");
		gate.name_fetch_hosts(NamedFetches::named([docs.clone()]));
		gate.resolve_pending(ApprovalPolicy::Prompt);
		let query = gate.emit(cwd, root, &fetch).expect("a prompting call asks");
		assert_eq!(query.effects, Some(EffectEnvelope::from(&fetch)));
		assert_eq!(query.fetch, [omp_proto::policy::v1::FetchTarget::from(&docs)]);
		assert!(!query.fetch_unnamed, "every host was named");
		gate.name_fetch_hosts(NamedFetches::named([FetchHost::ssh("late")]));
		assert!(gate.emit(cwd, root, &fetch).is_none(), "one query per call");

		// A call that also reaches a host left unnamed keeps its named hosts.
		let mut gate = AdmissionGate::argument_scoped(
			sf!("call"),
			sf!("read"),
			Duration::from_secs(1),
			ApprovalPolicy::Prompt,
		);
		gate
			.stage(br#"{"path":"https://docs.rs/serde;issue://5"}"#)
			.expect("valid arguments");
		gate.name_fetch_hosts(NamedFetches::from_wire(
			&[omp_proto::policy::v1::FetchTarget::from(&docs)],
			true,
		));
		gate.resolve_pending(ApprovalPolicy::Prompt);
		let query = gate.emit(cwd, root, &fetch).expect("a prompting call asks");
		assert_eq!(query.fetch, [omp_proto::policy::v1::FetchTarget::from(&docs)]);
		assert!(query.fetch_unnamed, "the unnamed remainder is reported beside the host");

		// A call that does not fetch reports its envelope and no host.
		let mut gate = AdmissionGate::new(sf!("call"), sf!("write"), Duration::from_secs(1));
		let query = gate
			.finalize(br#"{"path":"a.txt"}"#, cwd, root)
			.expect("valid arguments")
			.expect("a prompting call asks");
		assert_eq!(query.effects, Some(EffectEnvelope::from(&Effects::empty())));
		assert!(query.fetch.is_empty());
		assert!(!query.fetch_unnamed);
	}

	#[test]
	fn patch_changes_effective_args_and_regenerates_shell_facts() {
		let requested = serde_json::json!({"command": "echo requested"});
		let (raw, bash) = apply_admission_patch(
			&requested,
			br#"{"command":"echo effective"}"#,
			"bash",
			Path::new("/work"),
			Path::new("/work"),
			&[],
		)
		.expect("valid merge patch");
		assert_eq!(raw, Bytes::from_static(br#"{"command":"echo effective"}"#));
		assert_eq!(bash.expect("shell facts").source, "echo effective");
	}

	#[test]
	fn approval_modes_resolve_from_declared_effects() {
		let read = Effects {
			documents: Some(DocEffects { read: true, write_globs: Arc::from([]) }),
			..Effects::empty()
		};
		let write = Effects {
			documents: Some(DocEffects { read: true, write_globs: Arc::from([sf!("**")]) }),
			..Effects::empty()
		};
		let exec = Effects {
			inference: Some(InferenceEffects { max_requests: 1, max_usd: Usd::from_nanos(1) }),
			..Effects::empty()
		};

		let desktop_read = |desktop| Effects { desktop: Some(desktop), ..Effects::empty() };
		let desktop_input = Effects {
			desktop: Some(DesktopEffects {
				capture:       false,
				accessibility: false,
				clipboard:     false,
				input:         true,
			}),
			..Effects::empty()
		};
		let sandbox = SandboxState::Active;
		let read_decision = resolve_approval(
			"read-1",
			"read",
			&read,
			Confinement::Host,
			explicit(ApprovalMode::AlwaysAsk),
			sandbox,
			None,
		);
		assert_eq!(read_decision.tier, ApprovalTier::Read);
		assert_eq!(read_decision.policy, ApprovalPolicy::Allow);
		assert_eq!(read_decision.source, ApprovalSource::Mode);

		let write_prompt = resolve_approval(
			"write-1",
			"write",
			&write,
			Confinement::Host,
			explicit(ApprovalMode::AlwaysAsk),
			sandbox,
			None,
		);
		assert_eq!(write_prompt.tier, ApprovalTier::Write);
		assert_eq!(write_prompt.policy, ApprovalPolicy::Prompt);

		let write_allowed = resolve_approval(
			"write-2",
			"write",
			&write,
			Confinement::Host,
			explicit(ApprovalMode::Write),
			sandbox,
			None,
		);
		assert_eq!(write_allowed.policy, ApprovalPolicy::Allow);

		let exec_prompt = resolve_approval(
			"eval-1",
			"eval",
			&exec,
			Confinement::Host,
			explicit(ApprovalMode::Write),
			sandbox,
			None,
		);
		assert_eq!(exec_prompt.tier, ApprovalTier::Exec);
		assert_eq!(exec_prompt.policy, ApprovalPolicy::Prompt);
		// Every desktop read is exec until the owner decides how desktop reads
		// are approved; an empty desktop domain grants nothing.
		for read in [
			DesktopEffects { capture: true, ..DesktopEffects::default() },
			DesktopEffects { accessibility: true, ..DesktopEffects::default() },
			DesktopEffects { clipboard: true, ..DesktopEffects::default() },
		] {
			assert_eq!(
				ApprovalTier::from_effects(&desktop_read(read)),
				ApprovalTier::Exec,
				"{read:?}"
			);
		}
		assert_eq!(
			ApprovalTier::from_effects(&desktop_read(DesktopEffects::default())),
			ApprovalTier::Read
		);
		assert_eq!(ApprovalTier::from_effects(&desktop_input), ApprovalTier::Exec);
	}

	#[test]
	fn per_tool_override_is_authoritative_and_receipted() {
		let effects = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([sf!("*")]), network: true }),
			..Effects::empty()
		};
		let decision = resolve_approval(
			"shell-7",
			"bash",
			&effects,
			Confinement::ExecSandbox,
			explicit(ApprovalMode::Yolo),
			SandboxState::Active,
			Some(ApprovalPolicy::Deny),
		);
		assert_eq!(decision.policy, ApprovalPolicy::Deny);
		assert_eq!(decision.source, ApprovalSource::User);
		assert_eq!(decision.policy_key.as_deref(), Some("bash"));
		assert_eq!(
			serde_json::to_value(&decision).expect("durable approval receipt serializes"),
			serde_json::json!({
				"invocation_id": "shell-7",
				"tool_name": "bash",
				"confinement": "exec_sandbox",
				"tier": "exec",
				"mode": "yolo",
				"policy": "deny",
				"source": "user",
				"policy_key": "bash"
			})
		);
	}

	/// ADR 0072 Q2: a protected touch asks in every approval mode, ahead of a
	/// per-tool `allow`, and is receipted as `protected`; a per-tool `deny`
	/// still refuses, and a call that touches nothing keeps its resolution.
	#[test]
	fn a_protected_touch_asks_in_every_mode_unless_denied() {
		let effects = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([sf!("*")]), network: true }),
			..Effects::empty()
		};
		let resolve = |mode, override_policy| {
			resolve_approval(
				"call",
				"bash",
				&effects,
				Confinement::Host,
				explicit(mode),
				SandboxState::Off,
				override_policy,
			)
		};
		for mode in [ApprovalMode::AlwaysAsk, ApprovalMode::Write, ApprovalMode::Yolo] {
			for touch in [ProtectedTouch::Path, ProtectedTouch::ConfigCommand] {
				for override_policy in [None, Some(ApprovalPolicy::Allow), Some(ApprovalPolicy::Prompt)]
				{
					let decision = resolve(mode, override_policy).touching(Some(touch));
					assert_eq!(decision.policy, ApprovalPolicy::Prompt, "{mode:?} {touch:?}");
					assert_eq!(decision.source, ApprovalSource::Protected, "{mode:?} {touch:?}");
					assert_eq!(decision.policy_key, None, "{mode:?} {touch:?}");
				}
				let denied = resolve(mode, Some(ApprovalPolicy::Deny)).touching(Some(touch));
				assert_eq!(denied.policy, ApprovalPolicy::Deny, "{mode:?} {touch:?}");
				assert_eq!(denied.source, ApprovalSource::User, "{mode:?} {touch:?}");
			}
		}
		let yolo = resolve(ApprovalMode::Yolo, None);
		assert_eq!(yolo.policy, ApprovalPolicy::Allow);
		assert_eq!(yolo.clone().touching(None), yolo);
	}

	/// ADR 0072 Q2 at the environment's gate: under a policy that allows, as an
	/// explicit `yolo` does, `omp config set` and `omp config unset` still
	/// ask however the command is spelled; other `omp` commands do not, and a
	/// per-tool `deny` still refuses without asking.
	#[tokio::test]
	async fn an_allowing_gate_asks_for_omp_config_writes() {
		let work = Path::new("/work");
		let asks = |command: &str| {
			let mut gate = AdmissionGate::with_policy(
				sf!("call"),
				sf!("bash"),
				Duration::ZERO,
				ApprovalPolicy::Allow,
			);
			let raw = serde_json::to_vec(&serde_json::json!({ "command": command }))
				.expect("arguments encode");
			gate
				.finalize(&raw, work, work)
				.expect("valid arguments")
				.is_some()
		};
		for command in [
			"omp config set sv_tools_approval_mode yolo",
			"omp config unset sv_sandbox_mode",
			"/usr/local/bin/omp --profile work config set sv_sandbox_mode off",
			"env OMP_LOG=debug omp config set --scope project sv_tools bash",
			"echo ready && omp config unset sv_sandbox_mode",
		] {
			assert!(asks(command), "`{command}` must ask");
		}
		for command in ["omp config get sv_sandbox_mode", "omp config list", "echo omp config"] {
			assert!(!asks(command), "`{command}` asks for nothing");
		}
		let mut denied =
			AdmissionGate::with_policy(sf!("call"), sf!("bash"), Duration::ZERO, ApprovalPolicy::Deny);
		assert!(
			denied
				.finalize(br#"{"command":"omp config set sv_sandbox_mode off"}"#, work, work)
				.expect("valid arguments")
				.is_none()
		);
		let AdmissionDecision::Denied(refused) = denied.decide(work, work).await else {
			panic!("a per-tool deny still refuses");
		};
		assert_eq!(refused.code, "approval_policy_denied");
	}

	/// ADR 0072 Q2 at the environment's gate: under a policy that allows, a
	/// shell write and a write-tier `path` under a protected folder ask, spelled
	/// absolute, relative or through a symbolic link; a sibling folder, a
	/// workspace file and a read do not.
	#[cfg(unix)]
	#[test]
	fn an_allowing_gate_asks_for_writes_under_a_protected_path() {
		let scratch = tempfile::tempdir().expect("scratch folder");
		let base = scratch
			.path()
			.canonicalize()
			.expect("canonical scratch folder");
		let protected = base.join("config");
		let sibling = base.join("config-sibling");
		let workspace = base.join("work");
		std::fs::create_dir_all(&protected).expect("protected folder");
		std::fs::create_dir_all(&sibling).expect("sibling folder");
		std::fs::create_dir_all(&workspace).expect("workspace");
		std::os::unix::fs::symlink(&protected, workspace.join("link")).expect("link");
		let protected_paths: Arc<[std::path::PathBuf]> = Arc::from([protected.clone()]);
		let write = Effects {
			documents: Some(DocEffects { read: true, write_globs: Arc::from([sf!("**")]) }),
			..Effects::empty()
		};
		let none = Effects::empty();
		let asks = |tool: &str, args: serde_json::Value, effects: &Effects| {
			let mut gate = AdmissionGate::with_policy(
				sf!("call"),
				Str::new(tool),
				Duration::ZERO,
				ApprovalPolicy::Allow,
			)
			.with_protected_paths(Arc::clone(&protected_paths));
			gate
				.stage(&serde_json::to_vec(&args).expect("arguments encode"))
				.expect("valid arguments");
			gate.emit(&workspace, &workspace, effects).is_some()
		};
		let shell = |command: String| serde_json::json!({ "command": command });
		let config = protected.join("config.cfg");
		assert!(asks("bash", shell(format!("echo x > {}", config.display())), &none));
		assert!(asks("bash", shell(String::from("echo x > link/config.cfg")), &none));
		assert!(asks("write", serde_json::json!({ "path": config, "content": "x" }), &write));
		assert!(asks(
			"write",
			serde_json::json!({ "path": "../config/new/a.cfg", "content": "x" }),
			&write
		));
		assert!(asks(
			"write",
			serde_json::json!({ "path": "link/config.cfg", "content": "x" }),
			&write
		));
		let outside = sibling.join("a.cfg");
		assert!(!asks("write", serde_json::json!({ "path": outside, "content": "x" }), &write));
		assert!(!asks("write", serde_json::json!({ "path": "notes.md", "content": "x" }), &write));
		assert!(!asks(
			"write",
			serde_json::json!({ "path": "new/../notes.md", "content": "x" }),
			&write
		));
		assert!(asks(
			"write",
			serde_json::json!({ "path": "new/../link/config.cfg", "content": "x" }),
			&write
		));
		assert!(!asks("bash", shell(String::from("echo x > notes.md")), &none));
		assert!(!asks("read", serde_json::json!({ "path": config }), &none));
	}

	#[test]
	fn host_protected_paths_match_the_sandbox_fallback() {
		assert_eq!(
			super::host_protected_paths().as_ref(),
			super::host_protected_write_paths().as_slice()
		);
		let args = serde_json::json!({"command": "omp config set sv_sandbox_mode off"});
		assert_eq!(
			super::protected_touch("bash", &args, &Effects::empty(), Path::new("/work"), &[]),
			Some(ProtectedTouch::ConfigCommand)
		);
	}

	/// On a case-insensitive volume, a differently cased existing prefix
	/// resolves to the same protected location before comparison.
	#[test]
	fn protected_touch_resolves_case_aliases_on_case_insensitive_volumes() {
		let tree = tempfile::tempdir().expect("tree");
		let protected = tree.path().join("Config");
		std::fs::create_dir(&protected).expect("protected directory");
		let alias = tree.path().join("config");
		if !alias.exists() {
			eprintln!("case-sensitive filesystem; case alias cannot be exercised");
			return;
		}
		let protected = protected
			.canonicalize()
			.expect("canonical protected directory");
		assert!(super::is_protected(&alias.join("new.yml"), &[protected]));
	}

	#[tokio::test]
	async fn dynamic_admission_uses_target_effects_and_deny_precedence() {
		let network = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..Effects::empty()
		};
		for (mode, override_policy, expected) in [
			(ApprovalMode::Yolo, None, "allow"),
			(ApprovalMode::Write, None, "prompt_unavailable"),
			(ApprovalMode::Yolo, Some(ApprovalPolicy::Deny), "deny"),
			(ApprovalMode::AlwaysAsk, Some(ApprovalPolicy::Allow), "allow"),
		] {
			let overrides = override_policy
				.map(|policy| BTreeMap::from([(sf!("github"), policy)]))
				.unwrap_or_default();
			let admission =
				DynamicAdmission::new(explicit(mode), SandboxState::Active, overrides, None);
			let result = admission
				.admit(
					sf!("dyn-1"),
					sf!("github"),
					&network,
					Confinement::Host,
					&NamedFetches::default(),
					DynamicInvocationSource::ShellDyn,
					None,
					CancellationToken::new(),
				)
				.await;
			match expected {
				"allow" => {
					let resolved = result.expect("target policy allows");
					assert_eq!(resolved.tier, ApprovalTier::Exec);
				},
				"prompt_unavailable" => {
					assert!(matches!(result, Err(DynamicAdmissionError::ApprovalUnavailable { .. })))
				},
				"deny" => assert!(matches!(result, Err(DynamicAdmissionError::Denied { .. }))),
				_ => unreachable!("table contains only known outcomes"),
			}
		}
	}

	/// A `dyn` target running outside the sandbox gets no help from it: under
	/// a defaulted `yolo` with an active sandbox, a `Host` network target
	/// prompts (once, naming its confinement) or, with no route, is refused;
	/// a sandboxed target is allowed without a ticket.
	#[tokio::test]
	async fn dynamic_admission_prompts_for_host_targets_under_a_defaulted_yolo() {
		let network = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..Effects::empty()
		};
		let unrouted = DynamicAdmission::new(
			defaulted(ApprovalMode::Yolo),
			SandboxState::Active,
			BTreeMap::new(),
			None,
		);
		assert!(matches!(
			unrouted
				.admit(
					sf!("dyn-host"),
					sf!("github"),
					&network,
					Confinement::Host,
					&NamedFetches::default(),
					DynamicInvocationSource::ShellDyn,
					None,
					CancellationToken::new(),
				)
				.await,
			Err(DynamicAdmissionError::ApprovalUnavailable { .. })
		));
		let sandboxed = unrouted
			.admit(
				sf!("dyn-sandboxed"),
				sf!("probe"),
				&Effects::empty(),
				Confinement::ExecSandbox,
				&NamedFetches::default(),
				DynamicInvocationSource::ShellDyn,
				None,
				CancellationToken::new(),
			)
			.await
			.expect("a sandboxed target needs no route");
		assert_eq!((sandboxed.mode, sandboxed.policy), (ApprovalMode::Yolo, ApprovalPolicy::Allow));

		let (route, inbox) = ApprovalRoute::new(Arc::new(ApprovalBook::new()), None);
		unrouted.bind_route(Some(route.clone()));
		let pending_admission = unrouted.clone();
		let pending = tokio::spawn(async move {
			pending_admission
				.admit(
					sf!("dyn-host-routed"),
					sf!("github"),
					&network,
					Confinement::Host,
					&NamedFetches::default(),
					DynamicInvocationSource::ShellDyn,
					None,
					CancellationToken::new(),
				)
				.await
		});
		let request = inbox.recv().await.expect("host target prompts");
		assert_eq!(request.ticket.reasons.len(), 1);
		assert_eq!(request.ticket.reasons[0].kind, "exec");
		assert!(
			request.ticket.reasons[0]
				.evidence
				.iter()
				.any(|line| line == "confinement=host"),
			"{:?}",
			request.ticket.reasons[0].evidence
		);
		request
			.respond(ApprovalDecision {
				approved:   true,
				scope:      ApprovalScope::Once,
				source:     DecisionSource::User,
				decided_by: None,
				reason:     None,
				audited:    false,
			})
			.expect("approval response accepted");
		let resolved = pending
			.await
			.expect("dynamic admission task")
			.expect("human approved the host target");
		assert_eq!(
			(resolved.confinement, resolved.mode, resolved.policy),
			(Confinement::Host, ApprovalMode::Write, ApprovalPolicy::Prompt)
		);
		assert!(inbox.try_recv().is_err(), "exactly one ticket was filed");
	}

	#[tokio::test]
	async fn dynamic_admission_prompts_with_source_and_is_cancellable() {
		let network = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..Effects::empty()
		};
		let (route, inbox) = ApprovalRoute::new(Arc::new(ApprovalBook::new()), None);
		let admission = DynamicAdmission::new(
			explicit(ApprovalMode::Write),
			SandboxState::Active,
			BTreeMap::new(),
			None,
		);
		admission.bind_route(Some(route.clone()));
		let pending_admission = admission.clone();
		let pending_network = network.clone();
		let pending = tokio::spawn(async move {
			pending_admission
				.admit(
					sf!("dyn-approval"),
					sf!("github"),
					&pending_network,
					Confinement::Host,
					&NamedFetches::default(),
					DynamicInvocationSource::ShellDyn,
					None,
					CancellationToken::new(),
				)
				.await
		});
		let request = inbox
			.recv()
			.await
			.expect("dynamic approval prompt dispatched");
		assert_eq!(request.ticket.invocation_id.as_deref(), Some("dyn-approval"));
		assert_eq!(request.ticket.reasons[0].subject, "github");
		assert_eq!(request.ticket.reasons[0].kind, "exec");
		assert_eq!(request.ticket.reasons[0].evidence.as_slice(), [
			"invocation_source=shell_dyn",
			"confinement=host"
		]);
		request
			.respond(ApprovalDecision {
				approved:   true,
				scope:      ApprovalScope::Once,
				source:     DecisionSource::User,
				decided_by: None,
				reason:     None,
				audited:    false,
			})
			.expect("approval response accepted");
		pending
			.await
			.expect("dynamic admission task")
			.expect("human approved target");

		let cancellation = CancellationToken::new();
		let cancel_admission = admission.clone();
		let cancel_network = network.clone();
		let cancel_token = cancellation.clone();
		let cancelled = tokio::spawn(async move {
			cancel_admission
				.admit(
					sf!("dyn-cancelled"),
					sf!("github"),
					&cancel_network,
					Confinement::Host,
					&NamedFetches::default(),
					DynamicInvocationSource::ShellDyn,
					None,
					cancel_token,
				)
				.await
		});
		let _request = inbox.recv().await.expect("cancellable prompt dispatched");
		cancellation.cancel();
		assert!(matches!(
			cancelled.await.expect("cancelled admission task"),
			Err(DynamicAdmissionError::Cancelled { .. })
		));
		assert!(route.pending().is_empty(), "cancelled prompt is withdrawn");
	}

	/// A `dyn` prompt offers the session for every requirement: one for the
	/// target at its tier unless that tier is a fetch, and one `network`
	/// requirement per host its fetches reach (the MCP server), plus the
	/// target's own when some host is left unnamed or none is named.
	#[tokio::test]
	async fn dynamic_prompts_offer_the_session_and_key_fetches_on_their_hosts() {
		let fetch = Effects { fetch: Some(FetchEffects { credentials: true }), ..Effects::empty() };
		let fetch_and_exec = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..fetch.clone()
		};
		let exec = Effects {
			exec: Some(ToolExecEffects { commands: Arc::from([]), network: true }),
			..Effects::empty()
		};
		let linear = NamedFetches::named([FetchHost::mcp("linear")]);
		// An http(s) locator is named by its authored host; an internal one
		// with no environment resources is left unnamed.
		let partly =
			crate::fetch_host::resolve_locators(None, &[sf!("https://docs.rs/a"), sf!("issue://5")]);
		let (route, inbox) = ApprovalRoute::new(Arc::new(ApprovalBook::new()), None);
		let admission = DynamicAdmission::new(
			explicit(ApprovalMode::AlwaysAsk),
			SandboxState::Active,
			BTreeMap::new(),
			Some(route),
		);
		for (effects, hosts, expected) in [
			(&fetch, &linear, vec![("network", "mcp:linear")]),
			(&fetch, &NamedFetches::default(), vec![("network", "tool:linear/search")]),
			(&fetch, &partly, vec![
				("network", "http:docs.rs:443"),
				("network", "tool:linear/search"),
			]),
			(&fetch_and_exec, &linear, vec![("exec", "linear/search"), ("network", "mcp:linear")]),
			(&exec, &linear, vec![("exec", "linear/search")]),
		] {
			let pending_admission = admission.clone();
			let effects = effects.clone();
			let hosts = hosts.clone();
			let pending = tokio::spawn(async move {
				pending_admission
					.admit(
						sf!("dyn-fetch"),
						sf!("linear/search"),
						&effects,
						Confinement::Host,
						&hosts,
						DynamicInvocationSource::ShellDyn,
						None,
						CancellationToken::new(),
					)
					.await
			});
			let request = inbox.recv().await.expect("the target prompts");
			assert_eq!(
				request
					.ticket
					.reasons
					.iter()
					.map(|reason| (reason.kind.as_str(), reason.subject.as_str()))
					.collect::<Vec<_>>(),
				expected
			);
			for reason in &request.ticket.reasons {
				assert_eq!(reason.scopes, [sf!("once"), sf!("session")]);
			}
			request
				.respond(ApprovalDecision {
					approved:   true,
					scope:      ApprovalScope::Session,
					source:     DecisionSource::User,
					decided_by: None,
					reason:     None,
					audited:    false,
				})
				.expect("approval response accepted");
			pending
				.await
				.expect("dynamic admission task")
				.expect("approved target");
		}
	}

	/// ADR 0054 slice 3a: with no opt-in builtin enabled, `chmod` and `sd`
	/// stay unclassified commands whose writes admission cannot see.
	#[test]
	fn admission_leaves_disabled_builtins_unclassified() {
		for command in ["chmod -R a+w ../x", "sd a b ../x", "tar -cf ../x.tar src"] {
			let args = serde_json::json!({ "command": command });
			let bash = bash_ir("bash", &args, Path::new("/work"), Path::new("/work"), &[]).unwrap();
			assert!(bash.writes.is_empty(), "{command}: {:?}", bash.writes);
			assert!(
				bash
					.opaque
					.iter()
					.any(|reason| reason == "unclassified_command"),
				"{command}: {:?}",
				bash.opaque
			);
		}
	}

	/// ADR 0054 slice 3a: a gate opened with `chmod` and `sd` enabled records
	/// their write outside the workspace, both in the query and in the
	/// decided call, like any other outside write.
	#[tokio::test]
	async fn admission_records_enabled_builtin_outside_writes() {
		for enabled in [["chmod", "sd"].as_slice(), &["all"]] {
			let enabled: Arc<[Str]> = enabled.iter().copied().map(Str::new_static).collect();
			for command in ["chmod -R a+w ../x", "sd a b ../x"] {
				let args = serde_json::json!({ "command": command });
				let bash =
					bash_ir("bash", &args, Path::new("/work"), Path::new("/work"), &enabled).unwrap();
				assert!(
					bash.writes.iter().any(|write| write.outside_workspace),
					"{command} {enabled:?}: {:?}",
					bash.writes
				);
				assert!(bash.opaque.is_empty(), "{command} {enabled:?}: {:?}", bash.opaque);

				let raw = serde_json::to_vec(&args).unwrap();
				let mut prompting = AdmissionGate::with_policy(
					sf!("call"),
					sf!("bash"),
					Duration::from_secs(1),
					ApprovalPolicy::Prompt,
				)
				.with_enabled_builtins(Arc::clone(&enabled));
				let query = prompting
					.finalize(&raw, Path::new("/work"), Path::new("/work"))
					.expect("valid arguments")
					.expect("a prompting gate asks the policy");
				assert_eq!(query.bash.as_ref(), Some(&bash), "{command} {enabled:?}");

				let mut gate = AdmissionGate::with_policy(
					sf!("call"),
					sf!("bash"),
					Duration::from_secs(1),
					ApprovalPolicy::Allow,
				)
				.with_enabled_builtins(Arc::clone(&enabled));
				gate
					.finalize(&raw, Path::new("/work"), Path::new("/work"))
					.expect("valid arguments");
				let AdmissionDecision::Allowed { bash: Some(decided), .. } =
					gate.decide(Path::new("/work"), Path::new("/work")).await
				else {
					panic!("{command}: an allowed shell call carries its BashIr");
				};
				assert_eq!(decided.writes, bash.writes, "{command} {enabled:?}");
			}
		}
	}

	/// ADR 0054 slice 6: a gate with `tar` enabled records the `-c` archive or
	/// the `-x` directory outside the workspace, in the query and the decided
	/// call, like the other enabled builtins. Where the shell does not register
	/// `tar` (no `cap-shell-archive`, or off unix) it stays unclassified under
	/// both `tar` and `all`; enabling other names leaves it alone.
	#[tokio::test]
	async fn admission_records_enabled_tar_outside_writes() {
		let offered = cfg!(all(unix, feature = "cap-shell-archive"));
		for enabled in [["tar"].as_slice(), &["all"]] {
			let enabled: Arc<[Str]> = enabled.iter().copied().map(Str::new_static).collect();
			for command in ["tar -cf ../x.tar src", "tar -xf a.tar -C ../x"] {
				let args = serde_json::json!({ "command": command });
				let bash =
					bash_ir("bash", &args, Path::new("/work"), Path::new("/work"), &enabled).unwrap();
				if !offered {
					assert!(bash.writes.is_empty(), "{command} {enabled:?}: {:?}", bash.writes);
					assert!(
						bash
							.opaque
							.iter()
							.any(|reason| reason == "unclassified_command"),
						"{command} {enabled:?}: {:?}",
						bash.opaque
					);
					continue;
				}
				assert!(
					bash.writes.iter().any(|write| write.outside_workspace),
					"{command} {enabled:?}: {:?}",
					bash.writes
				);
				assert!(bash.opaque.is_empty(), "{command} {enabled:?}: {:?}", bash.opaque);

				let raw = serde_json::to_vec(&args).unwrap();
				let mut prompting = AdmissionGate::with_policy(
					sf!("call"),
					sf!("bash"),
					Duration::from_secs(1),
					ApprovalPolicy::Prompt,
				)
				.with_enabled_builtins(Arc::clone(&enabled));
				let query = prompting
					.finalize(&raw, Path::new("/work"), Path::new("/work"))
					.expect("valid arguments")
					.expect("a prompting gate asks the policy");
				assert_eq!(query.bash.as_ref(), Some(&bash), "{command} {enabled:?}");

				let mut gate = AdmissionGate::with_policy(
					sf!("call"),
					sf!("bash"),
					Duration::from_secs(1),
					ApprovalPolicy::Allow,
				)
				.with_enabled_builtins(Arc::clone(&enabled));
				gate
					.finalize(&raw, Path::new("/work"), Path::new("/work"))
					.expect("valid arguments");
				let AdmissionDecision::Allowed { bash: Some(decided), .. } =
					gate.decide(Path::new("/work"), Path::new("/work")).await
				else {
					panic!("{command}: an allowed shell call carries its BashIr");
				};
				assert_eq!(decided.writes, bash.writes, "{command} {enabled:?}");
			}
		}
		let others: Arc<[Str]> = ["chmod", "sd", "cp"]
			.iter()
			.copied()
			.map(Str::new_static)
			.collect();
		let args = serde_json::json!({ "command": "tar -cf ../x.tar src" });
		let bash = bash_ir("bash", &args, Path::new("/work"), Path::new("/work"), &others).unwrap();
		assert!(bash.writes.is_empty(), "{:?}", bash.writes);
		assert!(
			bash
				.opaque
				.iter()
				.any(|reason| reason == "unclassified_command"),
			"{:?}",
			bash.opaque
		);
	}

	/// ADR 0054 D6: the enabled names are what this build registers. `all`
	/// expands to every offered name (so `tar` only with the feature on unix),
	/// and an explicit `tar` is dropped in a build that does not offer it.
	#[test]
	fn registered_builtin_names_follow_this_build() {
		let tar = cfg!(all(unix, feature = "cap-shell-archive"));
		let expand = |enabled: &[&str]| -> Vec<String> {
			let enabled: Vec<Str> = enabled.iter().map(|name| Str::from(*name)).collect();
			registered_builtin_names(&enabled)
				.iter()
				.map(|name| name.as_str().to_owned())
				.collect()
		};
		let all = expand(&["all"]);
		assert_eq!(all.iter().any(|name| name.as_str() == "tar"), tar, "{all:?}");
		assert_eq!(all.iter().any(|name| name.as_str() == "chmod"), cfg!(unix), "{all:?}");
		assert_eq!(
			expand(&["tar"]),
			if tar {
				vec!["tar".to_owned()]
			} else {
				Vec::new()
			}
		);
		assert!(expand(&[]).is_empty());
	}

	#[test]
	fn derives_only_static_mutating_github_targets() {
		let bash = bash_ir(
			"bash",
			&serde_json::json!({
				"command": "gh issue edit 42 --repo Owner/Repo && gh pr view 7"
			}),
			Path::new("/work"),
			Path::new("/work"),
			&[],
		)
		.unwrap();
		let targets = github_mutation_targets(&bash);
		assert_eq!(targets.len(), 1);
		assert_eq!(targets[0].repo.as_deref(), Some("Owner/Repo"));
		assert_eq!(targets[0].kind, "issue");
		assert_eq!(targets[0].number, Some(42));
	}

	#[test]
	fn network_effect_narrowing_preserves_denies() {
		for (maximum_network, requested_network, expected_network) in [
			(false, false, Some(false)),
			(false, true, None),
			(true, false, Some(false)),
			(true, true, Some(true)),
		] {
			let maximum = Effects {
				exec: Some(ToolExecEffects {
					commands: Arc::from([sf!("curl")]),
					network:  maximum_network,
				}),
				..Effects::empty()
			};
			let requested = EffectEnvelope {
				exec: Some(ExecEffects {
					commands: vec![String::from("curl")],
					network:  requested_network,
					props:    None,
				}),
				..EffectEnvelope::default()
			};
			let narrowed = effects_narrow_or_refuse(Some(&requested), &maximum);
			assert_eq!(
				narrowed
					.and_then(|effects| effects.exec)
					.map(|effects| effects.network),
				expected_network,
			);
		}
	}

	#[test]
	fn widened_effect_envelope_is_refused() {
		let maximum = Effects {
			exec: Some(ToolExecEffects { commands: [sf!("git")].into(), network: false }),
			..Effects::empty()
		};
		let requested = EffectEnvelope {
			exec: Some(ExecEffects {
				commands: vec!["git".into(), "curl".into()],
				network:  false,
				props:    None,
			}),
			..EffectEnvelope::default()
		};
		assert!(effects_narrow_or_refuse(Some(&requested), &maximum).is_none());
	}

	#[test]
	fn absent_effect_envelope_retains_declared_maximum() {
		let maximum = Effects {
			exec: Some(ToolExecEffects { commands: [sf!("git")].into(), network: false }),
			..Effects::empty()
		};
		assert_eq!(effects_narrow_or_refuse(None, &maximum), Some(maximum));
	}

	#[test]
	fn default_effect_envelope_retains_declared_maximum() {
		let maximum = Effects {
			exec: Some(ToolExecEffects { commands: [sf!("git")].into(), network: false }),
			..Effects::empty()
		};
		assert_eq!(
			effects_narrow_or_refuse(Some(&EffectEnvelope::default()), &maximum),
			Some(maximum),
		);
	}
}
