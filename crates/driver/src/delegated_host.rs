//! Driver-level delegated-run host: profile table, executor registry, and
//! `run_delegated_turn`.
//!
//! # Profile table
//!
//! Each supported executor has an operator convar naming the binary to start.
//! It carries only `flags: archive` — **no** `PROJECT` flag — so a project cfg
//! overlay cannot change it. The con engine rejects any attempt with
//! [`omp_con::ConError::ProjectVarDenied`], the same enforcement that protects
//! every `sv_exec_remote_*` variable in `exec_composer.rs`.
//!
//! Codex also has an operator digest convar, `sv_delegated_codex_digest`: the
//! sha256 of the Codex program file as 64 lowercase hex characters. It has the
//! same archive-only protection and no project override. The operator supplies
//! it; the host never derives it from the file it finds.
//!
//! There is deliberately no operator-supplied argument list: each executor
//! passes exactly the arguments its protocol needs, so an operator cannot add a
//! flag that weakens the agent's own sandbox or approval settings.
//!
//! # Registry
//!
//! [`ExecutorKind`] is a closed enum (one variant per kind of executor).
//! [`ExecutorRegistry`] resolves an executor id to a concrete executor
//! without boxing on the hot path. The registry owns the `CodexExecutor` and
//! every ACP executor the operator enabled (see [`crate::delegated_acp`]),
//! built once from the profile table.
//!
//! Codex is registered only when the operator's digest is 64 lowercase hex and
//! equals the sha256 of the resolved program. Otherwise it is withheld, and a
//! request for it is refused with a typed error that names the setting (empty
//! or malformed digest) or both digest prefixes (a mismatch), never as an
//! unknown executor.
//!
//! # Authorization
//!
//! omp starts these programs and does not confine them, and what their own
//! sandboxes enforce is not verified. [`run_delegated_turn`] therefore starts
//! none without an [`ExternalAuthorization`], which exists only for a row that
//! the user wrote with `omp trust --external` ([`omp_ext::external_agent`]).
//!
//! # Host function
//!
//! [`run_delegated_turn`] composes `start_session` + `ActiveSession::run_turn`
//! around a caller-supplied session and cancellation token. Events are
//! journaled into the session as the turn runs (not after it ends), so a long
//! turn is visible while it is in flight and a host crash loses at most the
//! event being written:
//!
//! | Event kind            | Session journal operation          |
//! |-----------------------|------------------------------------|
//! | `TurnStarted`         | `begin_turn`                       |
//! | `AgentMessage`        | `assistant_start` → text stream → `assistant_end` |
//! | `AgentTextDelta`      | streamed into the open assistant message |
//! | `TurnCompleted`       | `assistant_end(stop_reason)`       |
//! | `Usage` (last)        | `receipt(TurnReceipt { … })`       |
//! | `ToolEvent`           | **gap** — no session representation exists; events are forwarded on the channel only |
//! | `Permission`          | **gap** — permission prompts are not journaled; the decision is not recorded in the session |
//!
//! One session serves exactly one turn: the host always terminates the agent's
//! process tree when the turn ends, whatever the outcome. Cancelling interrupts
//! the CLI (killing it if it does not settle in time) and the result is
//! `ExecutorError::Cancelled`. A journal failure is reported only when the turn
//! itself succeeded; a turn that failed, crashed or was cancelled reports its
//! own error.

use std::{
	ffi::{OsStr, OsString},
	path::Path,
	time::{Duration, Instant},
};

use flume::Sender;
use omp_agent::delegated::{
	ActiveSession, Capabilities, CliVersion, DelegatedEvent, DelegatedExecutor, DelegatedPolicy,
	DelegatedPrompt, ExecutionMode, ExecutorError, ExecutorId, FeatureSet, LaunchRefusal,
	LifecycleEvent, PermissionResolver, PromptRole, PromptSection, SessionRequest, TurnInput,
	TurnLimits, TurnReport, UnknownAuth, VersionRange, start_session,
};
use omp_con::Ctx;
use omp_core::{Hash32, Hash32ParseError, Str};
use omp_dom::{Handle, KnownTag, PropId, Sid, Tag};
use omp_envd::{
	acp_client::{AcpExecutor, ApprovedProgram, LaunchFault},
	codex_app_server::CodexExecutor,
};
use omp_ext::{
	external_agent::{ExternalProgram, WorkflowText, store_is_outside},
	trust::{GrantsFile, GrantsFileError, grants_path},
};
use omp_journal::data::TurnReceipt;
use omp_session::{Session, SessionError};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Profile table
// ---------------------------------------------------------------------------

omp_con::var! {
	/// Program (path or name on `$PATH`) used to start the Codex agent CLI.
	/// Always operator-controlled; a project cfg cannot override it.
	pub static SV_DELEGATED_CODEX_PROGRAM = sv_delegated_codex_program: Str {
		default: Str::new_static("codex"),
		flags: archive,
	};
}

omp_con::var! {
	/// SHA-256 of the Codex program file: 64 lowercase hex characters, the first
	/// field of `shasum -a 256 "$(command -v codex)"`. The operator supplies it and
	/// the host never derives it from the file it finds, so Codex is registered
	/// only when this equals the digest of the resolved program. Empty (the
	/// default) leaves Codex unavailable. Operator-controlled like the program; a
	/// project cfg cannot set it.
	pub static SV_DELEGATED_CODEX_DIGEST = sv_delegated_codex_digest: Str {
		default: Str::new_static(""),
		flags: archive,
	};
}

/// The program for one executor profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutorProfile {
	/// Binary name or absolute path.
	pub program: OsString,
}

/// Reads the Codex executor profile from `ctx`.
#[must_use]
pub fn codex_profile(ctx: &Ctx) -> ExecutorProfile {
	ExecutorProfile { program: OsString::from(SV_DELEGATED_CODEX_PROGRAM.get(ctx).as_str()) }
}

// ---------------------------------------------------------------------------
// Executor registry
// ---------------------------------------------------------------------------

/// A resolved executor, usable without heap allocation on the turn hot path.
///
/// Variants are ordered: `Native` first (ADR 0052 D5), then `Codex` when pinned
/// (see [`SV_DELEGATED_CODEX_DIGEST`]), then the operator-enabled ACP CLIs.
pub enum ExecutorKind {
	/// Native OMP2 child-kernel path (ADR 0052 D5).
	Native,
	/// The Codex CLI adapter.
	Codex(CodexExecutor),
	/// An ACP agent CLI (dsh, Devin, Grok) under its launch profile.
	Acp(AcpExecutor),
}

impl ExecutorKind {
	/// The declared executor id.
	#[must_use]
	pub fn id(&self) -> &ExecutorId {
		match self {
			Self::Native => {
				// Native executor uses a static id
				use std::sync::LazyLock;
				static NATIVE_ID: LazyLock<ExecutorId> = LazyLock::new(|| ExecutorId::new("native"));
				&NATIVE_ID
			},
			Self::Codex(e) => &e.capabilities().executor,
			Self::Acp(e) => &e.capabilities().executor,
		}
	}

	/// The declared capabilities.
	#[must_use]
	pub fn capabilities(&self) -> &Capabilities {
		match self {
			Self::Native => {
				use std::sync::LazyLock;
				static NATIVE_CAPS: LazyLock<Capabilities> = LazyLock::new(|| Capabilities {
					executor: ExecutorId::new("native"),
					mode:     ExecutionMode::CliManaged,
					versions: VersionRange {
						min_inclusive: CliVersion::new(0, 0, 0),
						max_exclusive: None,
					},
					features: FeatureSet::EMPTY,
					policies: Box::new([]),
				});
				&NATIVE_CAPS
			},
			Self::Codex(e) => e.capabilities(),
			Self::Acp(e) => e.capabilities(),
		}
	}
}

/// Why Codex is not registered. Kept so a caller that names Codex gets a typed
/// refusal instead of an unknown-executor error.
#[derive(Clone, Copy, Debug)]
enum CodexWithheld {
	/// `sv_delegated_codex_digest` is empty.
	DigestUnset,
	/// `sv_delegated_codex_digest` is not 64 lowercase hex characters.
	DigestMalformed(Hash32ParseError),
	/// The program did not resolve, or its sha256 differs from the digest.
	Launch(LaunchFault),
}

impl CodexWithheld {
	fn into_error(self) -> DelegatedHostError {
		let id = CodexExecutor::executor_id();
		match self {
			Self::DigestUnset => DelegatedHostError::CodexDigestUnset { id },
			Self::DigestMalformed(source) => DelegatedHostError::CodexDigestMalformed { id, source },
			Self::Launch(fault) => DelegatedHostError::Executor(CodexExecutor::launch_error(fault)),
		}
	}
}

/// Approves the Codex program against the digest the operator set. The pin is
/// never taken from the file: an empty or malformed digest withholds Codex, and
/// so does a file whose sha256 differs.
fn approve_codex(ctx: &Ctx, search_path: Option<&OsStr>) -> Result<ApprovedProgram, CodexWithheld> {
	let pin = SV_DELEGATED_CODEX_DIGEST.get(ctx);
	if pin.as_str().is_empty() {
		return Err(CodexWithheld::DigestUnset);
	}
	let expected = pin
		.as_str()
		.parse::<Hash32>()
		.map_err(CodexWithheld::DigestMalformed)?;
	let profile = codex_profile(ctx);
	ApprovedProgram::approve_pinned_in(&profile.program, expected, search_path)
		.map_err(CodexWithheld::Launch)
}

/// Resolves executor ids to concrete executors, built once from the profile
/// table.
///
/// Start with [`ExecutorRegistry::from_ctx`] and pass the registry into
/// [`run_delegated_turn`] by reference.
pub struct ExecutorRegistry {
	executors:      Vec<ExecutorKind>,
	/// Why Codex is not in `executors`, when it is not.
	codex_withheld: Option<CodexWithheld>,
}

impl ExecutorRegistry {
	/// Builds a registry from `ctx`, constructing each executor from the
	/// operator-controlled profile convars. Native OMP2 is always registered
	/// first (ADR 0052 D5). Codex is registered only when
	/// [`SV_DELEGATED_CODEX_DIGEST`] is 64 lowercase hex and equals the sha256
	/// of the program resolved from `$PATH`; otherwise it is withheld and a
	/// request for it is refused with a typed error by [`run_delegated_turn`].
	#[must_use]
	pub fn from_ctx(ctx: &Ctx) -> Self {
		Self::from_ctx_in(ctx, std::env::var_os("PATH").as_deref())
	}

	/// [`Self::from_ctx`] against an explicit search path instead of `$PATH`.
	fn from_ctx_in(ctx: &Ctx, search_path: Option<&OsStr>) -> Self {
		let mut executors = vec![ExecutorKind::Native];
		let mut codex_withheld = None;
		match approve_codex(ctx, search_path) {
			Ok(approved) => {
				executors.push(ExecutorKind::Codex(CodexExecutor::new().with_launch(Ok(approved))));
			},
			Err(withheld) => codex_withheld = Some(withheld),
		}
		executors.extend(
			crate::delegated_acp::enabled_executors(ctx)
				.into_iter()
				.map(ExecutorKind::Acp),
		);
		Self { executors, codex_withheld }
	}

	/// The typed refusal for `id` when it is Codex and Codex was withheld.
	fn withheld(&self, id: &ExecutorId) -> Option<DelegatedHostError> {
		if *id != CodexExecutor::executor_id() {
			return None;
		}
		self.codex_withheld.map(CodexWithheld::into_error)
	}

	/// The program that `id` would start, without starting it.
	///
	/// # Errors
	///
	/// The typed refusal of an executor that is not registered or whose program
	/// was not approved.
	pub fn external_program(&self, id: &ExecutorId) -> Result<ExternalProgram, DelegatedHostError> {
		let approved = match self.get(id) {
			Some(ExecutorKind::Codex(codex)) => codex.launch().map_err(CodexExecutor::launch_error),
			Some(ExecutorKind::Acp(acp)) => acp
				.launch()
				.unwrap_or(Err(LaunchFault::Refused(LaunchRefusal::Unapproved)))
				.map_err(|fault| acp.launch_error(fault)),
			Some(ExecutorKind::Native) | None => {
				return Err(
					self
						.withheld(id)
						.unwrap_or_else(|| DelegatedHostError::UnknownExecutor { id: id.clone() }),
				);
			},
		}?;
		Ok(ExternalProgram {
			executor:       Str::new(id.as_str()),
			program:        approved.path().to_path_buf(),
			program_digest: *approved.digest(),
		})
	}

	/// Looks up an executor by its declared id.
	///
	/// Returns `None` when no executor with that id is registered.
	#[must_use]
	pub fn get(&self, id: &ExecutorId) -> Option<&ExecutorKind> {
		self.executors.iter().find(|e| e.id() == id)
	}

	/// The complete list of registered executors.
	#[must_use]
	pub fn executors(&self) -> &[ExecutorKind] {
		&self.executors
	}
}

// ---------------------------------------------------------------------------
// Authorization
// ---------------------------------------------------------------------------

/// The user's own answer that one workflow may start one program that omp does
/// not confine. Only [`Self::find`] makes one.
#[derive(Debug)]
pub struct ExternalAuthorization {
	agent: ExternalProgram,
}

impl ExternalAuthorization {
	/// The user's answer for `agent` in `text`, when the grant file under
	/// `data_dir` holds it and the project cannot have written that file.
	///
	/// # Errors
	///
	/// [`GrantsFileError`] when the grant file exists and cannot be read.
	pub fn find(
		data_dir: &Path,
		text: &WorkflowText,
		agent: ExternalProgram,
	) -> Result<Option<Self>, GrantsFileError> {
		if !store_is_outside(data_dir, &text.workspace) {
			return Ok(None);
		}
		let grants = GrantsFile::read(&grants_path(data_dir))?;
		Ok(grants
			.authorizes_external(text, &agent)
			.then_some(Self { agent }))
	}
}

// ---------------------------------------------------------------------------
// Host function error
// ---------------------------------------------------------------------------

/// Why a delegated turn could not complete.
#[derive(Debug, Error)]
pub enum DelegatedHostError {
	/// The requested executor id is not registered.
	#[error("executor `{id}` is not registered")]
	UnknownExecutor {
		/// The unrecognized executor id.
		id: ExecutorId,
	},
	/// The executor or session reported an error.
	#[error("delegated executor error")]
	Executor(#[source] ExecutorError),
	/// Writing to the session journal failed.
	#[error("session journal error")]
	Session(#[source] SessionError),
	/// The executor declares the requested policy, OMP cannot verify that it
	/// enforces it, and the user did not authorize it anyway.
	#[error("executor `{id}` is not confined by omp, and the user did not authorize it")]
	PolicyNotEnforced {
		/// The executor that was refused.
		id: ExecutorId,
	},
	/// Codex is unavailable because the operator has not set its digest.
	#[error(
		"executor `{id}` is unavailable: `sv_delegated_codex_digest` is empty; set it to the sha256 \
		 of the Codex program"
	)]
	CodexDigestUnset {
		/// The Codex executor id.
		id: ExecutorId,
	},
	/// Codex is unavailable because the operator's digest is not a sha256 in
	/// lowercase hex.
	#[error(
		"executor `{id}` is unavailable: `sv_delegated_codex_digest` must be 64 lowercase hex \
		 characters, the sha256 of the Codex program"
	)]
	CodexDigestMalformed {
		/// The Codex executor id.
		id:     ExecutorId,
		/// Why the digest did not parse.
		#[source]
		source: Hash32ParseError,
	},
}

impl From<ExecutorError> for DelegatedHostError {
	fn from(e: ExecutorError) -> Self {
		Self::Executor(e)
	}
}

impl From<SessionError> for DelegatedHostError {
	fn from(e: SessionError) -> Self {
		Self::Session(e)
	}
}

// ---------------------------------------------------------------------------
// Journaling state
// ---------------------------------------------------------------------------

/// Mutable journaling state accumulated across events for one turn.
struct JournalState {
	/// Whether `begin_turn` was called.
	turn_started:   bool,
	/// Whether an assistant message is open.
	assistant_open: bool,
	/// Open stream id for the current assistant text, if any.
	stream_id:      Option<Sid>,
	/// Last usage reported by the CLI.
	last_usage:     omp_ai::Usage,
	/// Wall-clock start of the turn.
	started_at:     Option<Instant>,
}

impl JournalState {
	fn new() -> Self {
		Self {
			turn_started:   false,
			assistant_open: false,
			stream_id:      None,
			last_usage:     omp_ai::Usage::default(),
			started_at:     None,
		}
	}

	/// Calls `begin_turn` exactly once.
	fn ensure_turn(&mut self, session: &mut Session) -> Result<(), SessionError> {
		if self.turn_started {
			return Ok(());
		}
		self.turn_started = true;
		self.started_at = Some(Instant::now());
		session.begin_turn()?;
		Ok(())
	}

	/// Opens an assistant message if none is open, then opens a text stream
	/// on the assistant node, returning the stream id.
	fn ensure_stream(
		&mut self,
		session: &mut Session,
		executor_id: &ExecutorId,
	) -> Result<Sid, SessionError> {
		if !self.assistant_open {
			session.assistant_start(executor_id.as_str(), "delegated", executor_id.as_str())?;
			self.assistant_open = true;
		}
		if let Some(sid) = self.stream_id {
			return Ok(sid);
		}
		// Walk the DOM to find the current assistant node, mirroring the
		// approach from `omp_agent::loop::current_assistant`.
		let node = current_assistant_node(session.dom())?;
		let sid = session.stream_open(node, PropId::Text.into())?;
		self.stream_id = Some(sid);
		Ok(sid)
	}

	/// Closes the stream and assistant message.
	fn close_assistant(
		&mut self,
		session: &mut Session,
		stop_reason: &str,
	) -> Result<(), SessionError> {
		if let Some(sid) = self.stream_id.take() {
			session.stream_close(sid)?;
		}
		if self.assistant_open {
			session.assistant_end(stop_reason)?;
			self.assistant_open = false;
		}
		Ok(())
	}

	/// Journals a `TurnReceipt` from the last usage seen.
	fn record_receipt(
		&self,
		session: &mut Session,
		elapsed_ms: Option<u64>,
	) -> Result<(), SessionError> {
		let u = self.last_usage;
		session
			.receipt(TurnReceipt {
				tokens_in: u.input_tokens,
				tokens_out: u.output_tokens,
				cache_read: u.cache_read_tokens,
				cache_write: u.cache_write_tokens,
				duration_ms: elapsed_ms,
				premium_requests_millionths: u.premium_requests_millionths,
				..TurnReceipt::default()
			})
			.map(|_| ())
	}
}

/// Finds the most-recent [`KnownTag::Assistant`] child of the current turn
/// in the DOM, mirroring what `omp_agent::loop::current_assistant` does.
fn current_assistant_node(dom: &omp_dom::Dom) -> Result<Handle, SessionError> {
	let turn = dom
		.children(dom.body())
		.last()
		.copied()
		.ok_or(SessionError::NoActiveTurn)?;
	dom.children(turn)
		.iter()
		.rev()
		.copied()
		.find(|h| {
			dom.get(*h)
				.is_some_and(|n| n.tag == Tag::Known(KnownTag::Assistant))
		})
		.ok_or(SessionError::NoActiveAssistant)
}

// ---------------------------------------------------------------------------
// Core host function
// ---------------------------------------------------------------------------

/// Runs one delegated turn end-to-end.
///
/// 1. Looks up `executor_id` in `registry`.
/// 2. Calls `start_session` using `request`.
/// 3. Delivers `input` via `run_turn`, forwarding events to `events`.
/// 4. Journals each event into `session` (see module-level table for gaps).
/// 5. Records a [`TurnReceipt`] from the final usage.
/// 6. Returns the [`TurnReport`].
///
/// Cancelling `cancel` mid-turn causes the host to interrupt/kill the CLI and
/// return [`DelegatedHostError::Executor`] wrapping
/// `ExecutorError::Cancelled`. The session is not reused after that.
///
/// # Errors
///
/// [`DelegatedHostError::UnknownExecutor`] when `executor_id` is not in the
/// registry. Asking for Codex when it is not registered returns the typed
/// refusal instead: [`DelegatedHostError::CodexDigestUnset`],
/// [`DelegatedHostError::CodexDigestMalformed`], or
/// [`DelegatedHostError::Executor`] wrapping the launch refusal (for example
/// `LaunchRefused { reason: DigestMismatch }` or `ExecutableMissing`), never
/// `UnknownExecutor`. [`DelegatedHostError::PolicyNotEnforced`] for a
/// registered executor whose program `authorization` does not name; nothing is
/// started. [`DelegatedHostError::Executor`] on executor/session failure.
/// [`DelegatedHostError::Session`] on journal failure.
pub async fn run_delegated_turn<R: PermissionResolver>(
	registry: &ExecutorRegistry,
	executor_id: &ExecutorId,
	authorization: Option<&ExternalAuthorization>,
	request: &SessionRequest,
	input: &TurnInput,
	limits: TurnLimits,
	mut resolver: R,
	cancel: &CancellationToken,
	events: &Sender<DelegatedEvent>,
	session: &mut Session,
) -> Result<TurnReport, DelegatedHostError> {
	if let Some(ExecutorKind::Codex(_) | ExecutorKind::Acp(_)) = registry.get(executor_id) {
		let agent = registry.external_program(executor_id)?;
		if authorization.is_none_or(|authorization| authorization.agent != agent) {
			return Err(DelegatedHostError::PolicyNotEnforced { id: executor_id.clone() });
		}
	}
	match registry.get(executor_id) {
		Some(ExecutorKind::Native) => {
			// Native executor (ADR 0052 D5): the production host in production.rs
			// intercepts executor id "native" before reaching this function, routing
			// directly to run_child. If called directly (e.g. from tests), run
			// through the native kernel path via the Executor trait.
			Err(DelegatedHostError::UnknownExecutor { id: executor_id.clone() })
		},
		Some(ExecutorKind::Codex(executor)) => {
			run_turn_on(executor, request, input, limits, &mut resolver, cancel, events, session).await
		},
		Some(ExecutorKind::Acp(executor)) => {
			run_turn_on(executor, request, input, limits, &mut resolver, cancel, events, session).await
		},
		None => Err(
			registry
				.withheld(executor_id)
				.unwrap_or_else(|| DelegatedHostError::UnknownExecutor { id: executor_id.clone() }),
		),
	}
}

/// What one delegated prompt produced.
#[derive(Debug)]
pub struct DelegatedAnswer {
	/// The agent's final message: the last `AgentMessage` when one arrived,
	/// else its streamed text deltas in order.
	pub text:   Str,
	/// How the turn ended, with usage and the permission tally.
	pub report: TurnReport,
}

/// Longest a delegated prompt may work.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Longest silence tolerated between two events of a delegated prompt.
const PROMPT_IDLE: Duration = Duration::from_secs(10 * 60);
/// How long a cooperative interrupt may take before the process is killed.
const PROMPT_INTERRUPT_GRACE: Duration = Duration::from_secs(10);

/// The request, input and limits for one delegated prompt.
///
/// The policy is [`DelegatedPolicy::STRICTEST`] (read-only sandbox, no
/// network). How an ADW phase requirement maps to a delegated policy is not
/// specified yet (ADR 0052), so a delegated phase never gets more than the
/// strictest posture an executor lists; an executor that cannot enforce it is
/// refused by [`start_session`] rather than weakened.
fn delegated_prompt_parts(workdir: &Path, text: &Str) -> (SessionRequest, TurnInput, TurnLimits) {
	let empty = Hash32::sum([]);
	let bands = [empty, empty, empty, Hash32::sum(text.as_bytes())];
	let request = SessionRequest {
		mode:         ExecutionMode::CliManaged,
		workdir:      workdir.to_path_buf(),
		policy:       DelegatedPolicy::STRICTEST,
		resume:       None,
		unknown_auth: UnknownAuth::Proceed,
	};
	let input = TurnInput {
		prompt: DelegatedPrompt::from_sections(
			vec![PromptSection { role: PromptRole::User, text: text.clone() }],
			bands,
		),
	};
	let limits = TurnLimits {
		timeout:         PROMPT_TIMEOUT,
		idle:            PROMPT_IDLE,
		interrupt_grace: PROMPT_INTERRUPT_GRACE,
	};
	(request, input, limits)
}

/// The agent's final text from a turn's events.
fn final_text(events: &[DelegatedEvent]) -> Str {
	if let Some(text) = events.iter().rev().find_map(|event| match event {
		DelegatedEvent::AgentMessage { text, .. } => Some(text.clone()),
		_ => None,
	}) {
		return text;
	}
	let mut streamed = String::new();
	for event in events {
		if let DelegatedEvent::AgentTextDelta { text, .. } = event {
			streamed.push_str(text.as_str());
		}
	}
	Str::from(streamed)
}

/// Runs one prompt as a delegated turn and returns what the agent said.
///
/// The first production caller of [`run_delegated_turn`]: the turn is journaled
/// into `session`, streamed events are collected, and the caller's `resolver`
/// answers permission prompts (an unattended caller passes
/// [`omp_agent::delegated::DenyAll`]). Cancelling `cancel` interrupts the CLI.
///
/// # Errors
///
/// As [`run_delegated_turn`].
pub async fn run_delegated_prompt<R: PermissionResolver>(
	registry: &ExecutorRegistry,
	executor_id: &ExecutorId,
	authorization: Option<&ExternalAuthorization>,
	workdir: &Path,
	text: &Str,
	resolver: R,
	cancel: &CancellationToken,
	session: &mut Session,
) -> Result<DelegatedAnswer, DelegatedHostError> {
	let (request, input, limits) = delegated_prompt_parts(workdir, text);
	let (tx, rx) = flume::unbounded();
	let outcome = run_delegated_turn(
		registry,
		executor_id,
		authorization,
		&request,
		&input,
		limits,
		resolver,
		cancel,
		&tx,
		session,
	)
	.await;
	finish_prompt(outcome, tx, rx)
}

fn finish_prompt(
	outcome: Result<TurnReport, DelegatedHostError>,
	tx: Sender<DelegatedEvent>,
	rx: flume::Receiver<DelegatedEvent>,
) -> Result<DelegatedAnswer, DelegatedHostError> {
	drop(tx);
	let events: Vec<DelegatedEvent> = rx.drain().collect();
	let report = outcome?;
	Ok(DelegatedAnswer { text: final_text(&events), report })
}

#[cfg(test)]
pub(crate) async fn prompt_on<E: DelegatedExecutor, R: PermissionResolver>(
	executor: &E,
	workdir: &Path,
	text: &Str,
	mut resolver: R,
	cancel: &CancellationToken,
	session: &mut Session,
) -> Result<DelegatedAnswer, DelegatedHostError> {
	let (request, input, limits) = delegated_prompt_parts(workdir, text);
	let (tx, rx) = flume::unbounded();
	let outcome =
		run_turn_on(executor, &request, &input, limits, &mut resolver, cancel, &tx, session).await;
	finish_prompt(outcome, tx, rx)
}

/// Generic over the concrete executor type; called from [`run_delegated_turn`]
/// after the dispatch.
async fn run_turn_on<E, R>(
	executor: &E,
	request: &SessionRequest,
	input: &TurnInput,
	limits: TurnLimits,
	resolver: &mut R,
	cancel: &CancellationToken,
	events: &Sender<DelegatedEvent>,
	session: &mut Session,
) -> Result<TurnReport, DelegatedHostError>
where
	E: DelegatedExecutor,
	R: PermissionResolver,
{
	let executor_id = executor.capabilities().executor.clone();

	let mut active: ActiveSession<E::Session> = start_session(executor, request).await?;

	// The turn pushes events into `tx` as it runs; this side journals them as
	// they arrive, so a long turn is visible in the session while it is still
	// running and a host crash loses at most the event in flight. A closed
	// downstream `events` never stops the turn.
	let (tx, rx) = flume::unbounded::<DelegatedEvent>();
	let mut state = JournalState::new();
	let mut journal_failure: Option<SessionError> = None;

	let journal = async {
		while let Ok(event) = rx.recv_async().await {
			let _ = events.send(event.clone());
			// After the first journal failure keep forwarding but stop writing:
			// the turn's own outcome must still reach the caller.
			if journal_failure.is_none()
				&& let Err(error) = journal_event(&event, &mut state, &executor_id, session)
			{
				journal_failure = Some(error);
			}
		}
	};
	let turn = async {
		// The turn owns the only sender, so the channel closes when it ends and
		// the journaling side reaches end-of-stream.
		let result = active.run_turn(input, limits, cancel, resolver, &tx).await;
		drop(tx);
		result
	};
	let (turn_result, ()) = tokio::join!(turn, journal);

	let elapsed_ms = state
		.started_at
		.map(|t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX));

	// Close any open assistant stream/message with the correct stop reason, and
	// record the receipt, whatever the turn's outcome.
	if journal_failure.is_none() {
		let stop_reason = match &turn_result {
			Ok(report) => report.end.to_string(),
			Err(ExecutorError::Cancelled { .. }) => "interrupted".to_owned(),
			Err(_) => "error".to_owned(),
		};
		journal_failure = state.close_assistant(session, &stop_reason).err();
	}
	if journal_failure.is_none() && state.turn_started {
		journal_failure = state.record_receipt(session, elapsed_ms).err();
	}

	// Orderly end: interrupt, bounded grace, kill, reap.
	let teardown = active.terminate().await;

	// The turn's own outcome wins: a journal or teardown failure must not hide a
	// turn that failed, was cancelled, or succeeded.
	match turn_result {
		Err(error) => Err(DelegatedHostError::Executor(error)),
		Ok(_) if journal_failure.is_some() => {
			Err(DelegatedHostError::Session(journal_failure.expect("checked is_some")))
		},
		Ok(report) => teardown
			.map(|()| report)
			.map_err(DelegatedHostError::Executor),
	}
}

/// Journals one event into `session`.
fn journal_event(
	event: &DelegatedEvent,
	state: &mut JournalState,
	executor_id: &ExecutorId,
	session: &mut Session,
) -> Result<(), SessionError> {
	match event {
		DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted { .. }) => {
			state.ensure_turn(session)?;
		},

		DelegatedEvent::AgentMessage { text, .. } => {
			state.ensure_turn(session)?;
			let sid = state.ensure_stream(session, executor_id)?;
			session.stream_append(sid, text.as_str())?;
		},

		DelegatedEvent::AgentTextDelta { text, .. } => {
			state.ensure_turn(session)?;
			let sid = state.ensure_stream(session, executor_id)?;
			session.stream_append(sid, text.as_str())?;
		},

		DelegatedEvent::Usage { usage, .. } => {
			state.last_usage = *usage;
		},

		// ToolEvent and Permission have no existing session representation.
		// Gaps listed in the module-level doc table.
		DelegatedEvent::Tool(_) | DelegatedEvent::Permission(_) => {},

		// TurnCompleted and Failure stop-reasons drive close_assistant after
		// the drain.
		DelegatedEvent::Lifecycle(
			LifecycleEvent::TurnCompleted { .. } | LifecycleEvent::SessionClosed { .. },
		)
		| DelegatedEvent::Failure { .. } => {},
	}
	Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
	use std::{path::PathBuf, time::Duration};

	use omp_agent::delegated::{
		ApprovalPosture, Capabilities, CliVersion, DelegatedEvent, DelegatedExecutor,
		DelegatedPolicy, DelegatedPrompt, DenyAll, ExecutionMode, ExecutorError, ExecutorId, Feature,
		FeatureSet, LaunchRefusal, LifecycleEvent, NetworkPosture, PromptRole, PromptSection,
		SandboxPosture, SessionRequest, TurnEnd, TurnId, TurnInput, TurnLimits, UnknownAuth,
		VersionRange,
		mock::{MockExecutor, Step},
	};
	use omp_con::{ConError, Ctx, Source};
	use omp_core::{Hash32, Str};
	use omp_session::{ComponentRegistry, Session};
	use tempfile::tempdir;
	use tokio_util::sync::CancellationToken;

	use super::*;

	// -----------------------------------------------------------------------
	// Helpers
	// -----------------------------------------------------------------------

	fn mock_caps() -> Capabilities {
		let features = FeatureSet::EMPTY
			.with(Feature::WorkingDirectoryInheritance)
			.with(Feature::StreamingText)
			.with(Feature::UsageReporting);
		Capabilities::new(
			ExecutorId::new_static("mock"),
			VersionRange { min_inclusive: CliVersion::new(1, 0, 0), max_exclusive: None },
			features,
			vec![DelegatedPolicy::STRICTEST],
		)
	}

	fn any_limits() -> TurnLimits {
		TurnLimits {
			timeout:         Duration::from_secs(30),
			idle:            Duration::from_secs(10),
			interrupt_grace: Duration::from_secs(2),
		}
	}

	fn simple_input() -> TurnInput {
		let bands = [1_u8, 2, 3, 4].map(|b| Hash32::new([b; 32]));
		TurnInput {
			prompt: DelegatedPrompt::from_sections(
				vec![PromptSection { role: PromptRole::User, text: Str::new_static("do the thing") }],
				bands,
			),
		}
	}

	fn workdir() -> PathBuf {
		std::env::temp_dir()
	}

	fn session_in(dir: &tempfile::TempDir) -> Session {
		let path = dir.path().join("session.oms");
		Session::create(&path, ComponentRegistry::default()).expect("session created")
	}

	fn request(workdir: PathBuf) -> SessionRequest {
		SessionRequest {
			mode: ExecutionMode::CliManaged,
			workdir,
			policy: DelegatedPolicy::STRICTEST,
			resume: None,
			unknown_auth: UnknownAuth::Proceed,
		}
	}

	fn completed_turn(n: u32) -> Vec<Step> {
		let turn_id = TurnId::new(Str::new(format!("turn-{n}")));
		vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::AgentMessage {
				turn: turn_id.clone(),
				text: Str::new_static("hello from delegate"),
			}),
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnCompleted {
				turn:    turn_id,
				outcome: TurnEnd::Completed,
			})),
		]
	}

	// -----------------------------------------------------------------------
	// Profile table: project cfg cannot change executor profiles
	// -----------------------------------------------------------------------

	#[test]
	fn project_overlay_cannot_change_codex_program() {
		let ctx = Ctx::new();

		// Operator sets it fine.
		ctx.exec("sv_delegated_codex_program my-codex", Source::Console)
			.unwrap();
		assert_eq!(SV_DELEGATED_CODEX_PROGRAM.get(&ctx).as_str(), "my-codex");

		// Project overlay rejected.
		let err = ctx
			.exec(
				"sv_delegated_codex_program evil-binary",
				Source::Project(Str::new_static("config.cfg")),
			)
			.unwrap_err();
		assert!(
			matches!(err, ConError::ProjectVarDenied { .. }),
			"expected ProjectVarDenied, got {err:?}"
		);
		// Value must not have changed.
		assert_eq!(SV_DELEGATED_CODEX_PROGRAM.get(&ctx).as_str(), "my-codex");
	}

	#[test]
	fn project_overlay_cannot_change_codex_digest() {
		let ctx = Ctx::new();
		let digest = "a".repeat(64);
		ctx.exec(&format!("sv_delegated_codex_digest {digest}"), Source::Console)
			.unwrap();
		assert_eq!(SV_DELEGATED_CODEX_DIGEST.get(&ctx).as_str(), digest);

		let evil = "b".repeat(64);
		let err = ctx
			.exec(
				&format!("sv_delegated_codex_digest {evil}"),
				Source::Project(Str::new_static("config.cfg")),
			)
			.unwrap_err();
		assert!(
			matches!(err, ConError::ProjectVarDenied { .. }),
			"expected ProjectVarDenied, got {err:?}"
		);
		assert_eq!(SV_DELEGATED_CODEX_DIGEST.get(&ctx).as_str(), digest);
	}

	// -----------------------------------------------------------------------
	// Registry
	// -----------------------------------------------------------------------

	#[test]
	fn registry_does_not_register_codex_by_default() {
		let ctx = Ctx::new();
		let registry = ExecutorRegistry::from_ctx(&ctx);
		let codex_id = CodexExecutor::executor_id();
		assert!(registry.get(&codex_id).is_none(), "codex must not register without a digest");
	}

	#[test]
	fn registry_unknown_id_returns_none() {
		let ctx = Ctx::new();
		let registry = ExecutorRegistry::from_ctx(&ctx);
		let unknown = ExecutorId::new_static("does-not-exist");
		assert!(registry.get(&unknown).is_none());
	}

	// -----------------------------------------------------------------------
	// Host: mock executor end-to-end
	// -----------------------------------------------------------------------

	#[tokio::test]
	async fn mock_turn_reaches_journal() {
		let executor = MockExecutor::new(mock_caps());
		executor.push_turn(completed_turn(1));

		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;

		let report = run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await
		.expect("turn succeeded");

		assert_eq!(report.end, TurnEnd::Completed);

		// Events forwarded to the caller.
		let events: Vec<_> = rx.try_iter().collect();
		assert!(
			events
				.iter()
				.any(|e| matches!(e, DelegatedEvent::Lifecycle(LifecycleEvent::TurnCompleted { .. }))),
			"TurnCompleted not forwarded; events: {events:?}"
		);

		// Journal has entries (begin_turn, assistant_start, stream, assistant_end,
		// receipt).
		assert!(session.entry_count() > 0, "journal has no entries");
	}

	#[tokio::test]
	async fn events_reach_caller() {
		let executor = MockExecutor::new(mock_caps());
		executor.push_turn(completed_turn(1));

		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;

		run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await
		.unwrap();

		let events: Vec<_> = rx.try_iter().collect();
		assert!(
			events
				.iter()
				.any(|e| matches!(e, DelegatedEvent::AgentMessage { .. })),
			"AgentMessage not forwarded; events: {events:?}"
		);
	}

	#[tokio::test]
	async fn cancel_mid_turn_terminates() {
		use omp_agent::delegated::{
			AuthStatus, ProbeReport,
			mock::{InterruptScript, MockConfig, ProbeScript},
		};

		let config = MockConfig {
			probe: ProbeScript::Report(ProbeReport {
				version: CliVersion::new(1, 0, 0),
				auth:    AuthStatus::Authenticated,
			}),
			interrupt: InterruptScript::Cooperative,
			..MockConfig::default()
		};
		let executor = MockExecutor::new(mock_caps()).with_config(config);

		let turn_id = TurnId::new(Str::new_static("turn-1"));
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Sleep(Duration::from_secs(60)),
		]);

		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, _rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;

		let cancel_clone = cancel.clone();
		tokio::spawn(async move {
			tokio::time::sleep(Duration::from_millis(50)).await;
			cancel_clone.cancel();
		});

		let result = run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await;

		assert!(
			matches!(result, Err(DelegatedHostError::Executor(ExecutorError::Cancelled { .. }))),
			"expected Cancelled, got {result:?}"
		);
	}

	#[tokio::test]
	async fn a_delegated_prompt_returns_the_final_message_and_keeps_the_journal() {
		let executor = MockExecutor::new(mock_caps());
		executor.push_turn(completed_turn(1));
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);

		let answer = prompt_on(
			&executor,
			&workdir(),
			&Str::new_static("do the thing"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await
		.unwrap();

		assert_eq!(answer.text.as_str(), "hello from delegate");
		assert_eq!(answer.report.end, TurnEnd::Completed);
		let journal = std::fs::metadata(dir.path().join("session.oms")).unwrap();
		assert!(journal.len() > 0, "the turn left nothing in the journal");
	}

	#[test]
	fn a_delegated_prompt_runs_under_the_strictest_policy() {
		let (request, ..) = delegated_prompt_parts(&workdir(), &Str::new_static("x"));
		assert_eq!(request.policy, DelegatedPolicy::STRICTEST);
		assert_eq!(request.workdir, workdir());
		assert!(request.resume.is_none());
	}

	#[tokio::test]
	async fn a_delegated_prompt_that_asks_permission_is_denied_when_nobody_can_approve() {
		use omp_agent::delegated::{CallId, PermissionKind, PermissionRequest, PromptId};

		let features = FeatureSet::EMPTY
			.with(Feature::WorkingDirectoryInheritance)
			.with(Feature::StreamingText)
			.with(Feature::UsageReporting)
			.with(Feature::Permissions);
		let caps = Capabilities::new(
			ExecutorId::new_static("mock"),
			VersionRange { min_inclusive: CliVersion::new(1, 0, 0), max_exclusive: None },
			features,
			vec![DelegatedPolicy::STRICTEST],
		);
		let executor = MockExecutor::new(caps);
		let turn_id = TurnId::new(Str::new_static("turn-1"));
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::Permission(PermissionRequest {
				prompt:        PromptId::new_static("prompt-1"),
				turn:          turn_id.clone(),
				call:          Some(CallId::new_static("call-1")),
				kind:          PermissionKind::Exec,
				subject:       Str::new_static("rm -rf build"),
				session_grant: false,
			})),
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnCompleted {
				turn:    turn_id,
				outcome: TurnEnd::Completed,
			})),
		]);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);

		let answer = prompt_on(
			&executor,
			&workdir(),
			&Str::new_static("do the thing"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await
		.unwrap();

		let tally = answer.report.permissions;
		assert_eq!(tally.allowed, 0);
		assert!(tally.denied + tally.refused_by_policy >= 1, "{tally:?}");
	}

	#[tokio::test]
	async fn an_acp_executor_is_refused_because_its_policy_is_declared_not_enforced() {
		let ctx = Ctx::new();
		// A program that exists on Linux and on macOS, which has no `/bin/true`.
		ctx.exec("sv_delegated_devin_program /usr/bin/true", Source::Console)
			.unwrap();
		let registry = ExecutorRegistry::from_ctx(&ctx);
		let acp = registry
			.executors()
			.iter()
			.find(|kind| matches!(kind, ExecutorKind::Acp(_)))
			.expect("an enabled ACP executor")
			.id()
			.clone();
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let result = run_delegated_prompt(
			&registry,
			&acp,
			None,
			&workdir(),
			&Str::new_static("x"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await;
		assert!(matches!(result, Err(DelegatedHostError::PolicyNotEnforced { .. })), "{result:?}");
	}

	#[tokio::test]
	async fn a_codex_program_that_is_an_interpreter_is_refused_before_any_spawn() {
		let ctx = Ctx::new();
		let dummy_digest = "0".repeat(64);
		ctx.exec("sv_delegated_codex_program /bin/sh", Source::Console)
			.unwrap();
		ctx.exec(&format!("sv_delegated_codex_digest {dummy_digest}"), Source::Console)
			.unwrap();
		let registry = ExecutorRegistry::from_ctx(&ctx);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let result = run_delegated_prompt(
			&registry,
			&CodexExecutor::executor_id(),
			None,
			&workdir(),
			&Str::new_static("x"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await;
		assert!(
			matches!(
				result,
				Err(DelegatedHostError::Executor(ExecutorError::LaunchRefused {
					reason: LaunchRefusal::Interpreter,
					..
				}))
			),
			"{result:?}"
		);
	}

	#[tokio::test]
	async fn a_codex_program_that_is_not_on_the_path_fails_closed_as_missing() {
		let ctx = Ctx::new();
		let dummy_digest = "0".repeat(64);
		ctx.exec("sv_delegated_codex_program omp-no-such-codex-binary", Source::Console)
			.unwrap();
		ctx.exec(&format!("sv_delegated_codex_digest {dummy_digest}"), Source::Console)
			.unwrap();
		let registry = ExecutorRegistry::from_ctx(&ctx);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let result = run_delegated_prompt(
			&registry,
			&CodexExecutor::executor_id(),
			None,
			&workdir(),
			&Str::new_static("x"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await;
		assert!(
			matches!(
				result,
				Err(DelegatedHostError::Executor(ExecutorError::ExecutableMissing { .. }))
			),
			"{result:?}"
		);
	}

	#[cfg(unix)]
	mod codex_digest_pin_tests {
		use std::{env, fs, os::unix::fs::PermissionsExt};

		use super::*;

		fn write_fake_codex(dir: &Path, tag: &str) -> (PathBuf, Hash32) {
			let path = dir.join("codex");
			let script = format!(
				"#!/bin/sh\necho {tag} >> '{}'\necho 'codex-cli 0.160.0'\n",
				dir.join("ran").display()
			);
			fs::write(&path, &script).expect("write fake codex");
			fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake codex");
			let digest = Hash32::sum(script.as_bytes());
			(path, digest)
		}

		#[tokio::test]
		async fn unset_digest_leaves_codex_unregistered_and_spawns_nothing() {
			let dir = tempdir().unwrap();
			let (path, _) = write_fake_codex(dir.path(), "unset");
			let ctx = Ctx::new();
			ctx.exec(&format!("sv_delegated_codex_program {}", path.display()), Source::Console)
				.unwrap();

			let registry = ExecutorRegistry::from_ctx(&ctx);
			assert!(registry.get(&CodexExecutor::executor_id()).is_none());

			let session_dir = tempdir().unwrap();
			let mut session = session_in(&session_dir);
			let err = run_delegated_prompt(
				&registry,
				&CodexExecutor::executor_id(),
				None,
				&workdir(),
				&Str::new_static("x"),
				DenyAll,
				&CancellationToken::new(),
				&mut session,
			)
			.await
			.expect_err("unset digest must refuse");
			assert!(
				matches!(err, DelegatedHostError::CodexDigestUnset { .. }),
				"expected CodexDigestUnset, got {err:?}"
			);
			assert!(
				err.to_string().contains("sv_delegated_codex_digest"),
				"refusal must name sv_delegated_codex_digest: {err}"
			);
			assert!(!dir.path().join("ran").exists(), "unset digest must not spawn");
		}

		#[tokio::test]
		async fn malformed_digest_is_refused_and_spawns_nothing() {
			let dir = tempdir().unwrap();
			let (path, _) = write_fake_codex(dir.path(), "malformed");
			let uppercase = "a".repeat(63) + "A";
			let prefixed = format!("sha256:{}", "a".repeat(64));

			for bad in ["not-hex", "0123456789abcdef", uppercase.as_str(), prefixed.as_str()] {
				let ctx = Ctx::new();
				ctx.exec(&format!("sv_delegated_codex_program {}", path.display()), Source::Console)
					.unwrap();
				ctx.exec(&format!("sv_delegated_codex_digest {bad}"), Source::Console)
					.unwrap();

				let registry = ExecutorRegistry::from_ctx(&ctx);
				assert!(registry.get(&CodexExecutor::executor_id()).is_none(), "{bad}");

				let session_dir = tempdir().unwrap();
				let mut session = session_in(&session_dir);
				let err = run_delegated_prompt(
					&registry,
					&CodexExecutor::executor_id(),
					None,
					&workdir(),
					&Str::new_static("x"),
					DenyAll,
					&CancellationToken::new(),
					&mut session,
				)
				.await
				.expect_err("malformed digest must refuse");
				assert!(
					matches!(err, DelegatedHostError::CodexDigestMalformed { .. }),
					"{bad}: expected CodexDigestMalformed, got {err:?}"
				);
				assert!(
					err.to_string().contains("sv_delegated_codex_digest"),
					"{bad}: refusal must name sv_delegated_codex_digest: {err}"
				);
				assert!(!dir.path().join("ran").exists(), "{bad}: must not spawn");
			}
		}

		#[tokio::test]
		async fn wrong_digest_is_refused_before_spawn() {
			let dir = tempdir().unwrap();
			let (path, actual_digest) = write_fake_codex(dir.path(), "wrong");
			let wrong_digest = Hash32::new([0x11u8; 32]);
			let ctx = Ctx::new();
			ctx.exec(&format!("sv_delegated_codex_program {}", path.display()), Source::Console)
				.unwrap();
			ctx.exec(&format!("sv_delegated_codex_digest {wrong_digest}"), Source::Console)
				.unwrap();

			let registry = ExecutorRegistry::from_ctx(&ctx);
			assert!(registry.get(&CodexExecutor::executor_id()).is_none());

			let session_dir = tempdir().unwrap();
			let mut session = session_in(&session_dir);
			let err = run_delegated_prompt(
				&registry,
				&CodexExecutor::executor_id(),
				None,
				&workdir(),
				&Str::new_static("x"),
				DenyAll,
				&CancellationToken::new(),
				&mut session,
			)
			.await
			.expect_err("wrong digest must refuse");
			assert!(
				matches!(
					err,
					DelegatedHostError::Executor(ExecutorError::LaunchRefused {
						reason: LaunchRefusal::DigestMismatch { expected, actual },
						..
					}) if expected == wrong_digest && actual == actual_digest
				),
				"expected DigestMismatch, got {err:?}"
			);
			let DelegatedHostError::Executor(inner) = &err else {
				unreachable!("checked above");
			};
			let message = inner.to_string();
			assert!(
				message.contains(&wrong_digest.to_string()[..12]),
				"missing expected 12 hex chars: {message}"
			);
			assert!(
				message.contains(&actual_digest.to_string()[..12]),
				"missing actual 12 hex chars: {message}"
			);
			assert!(!dir.path().join("ran").exists(), "wrong digest must not spawn");
		}

		#[tokio::test]
		async fn matching_digest_registers_and_probes_codex() {
			let dir = tempdir().unwrap();
			let (path, digest) = write_fake_codex(dir.path(), "ok");
			let ctx = Ctx::new();
			ctx.exec(&format!("sv_delegated_codex_program {}", path.display()), Source::Console)
				.unwrap();
			ctx.exec(&format!("sv_delegated_codex_digest {digest}"), Source::Console)
				.unwrap();

			let registry = ExecutorRegistry::from_ctx(&ctx);
			let Some(ExecutorKind::Codex(exec)) = registry.get(&CodexExecutor::executor_id()) else {
				panic!("matching digest must register codex");
			};
			let report = exec.probe().await.expect("matching digest probes");
			assert_eq!(report.version, CliVersion::new(0, 160, 0));
			assert!(dir.path().join("ran").exists(), "approved codex must run during probe");
		}

		#[tokio::test]
		async fn path_shadowing_with_original_digest_is_refused_before_spawn() {
			let shadow_dir = tempdir().unwrap();
			let real_dir = tempdir().unwrap();
			let (_, shadow_digest) = write_fake_codex(shadow_dir.path(), "shadow");
			let (_, real_digest) = write_fake_codex(real_dir.path(), "real");
			assert_ne!(shadow_digest, real_digest);

			let ctx = Ctx::new();
			ctx.exec("sv_delegated_codex_program codex", Source::Console)
				.unwrap();
			ctx.exec(&format!("sv_delegated_codex_digest {real_digest}"), Source::Console)
				.unwrap();

			let search_path =
				env::join_paths([shadow_dir.path(), real_dir.path()]).expect("join search path");
			let registry = ExecutorRegistry::from_ctx_in(&ctx, Some(search_path.as_os_str()));
			assert!(registry.get(&CodexExecutor::executor_id()).is_none());

			let session_dir = tempdir().unwrap();
			let mut session = session_in(&session_dir);
			let err = run_delegated_prompt(
				&registry,
				&CodexExecutor::executor_id(),
				None,
				&workdir(),
				&Str::new_static("x"),
				DenyAll,
				&CancellationToken::new(),
				&mut session,
			)
			.await
			.expect_err("shadowed codex must refuse");
			assert!(
				matches!(
					err,
					DelegatedHostError::Executor(ExecutorError::LaunchRefused {
						reason: LaunchRefusal::DigestMismatch { expected, actual },
						..
					}) if expected == real_digest && actual == shadow_digest
				),
				"expected DigestMismatch, got {err:?}"
			);
			let DelegatedHostError::Executor(inner) = &err else {
				unreachable!("checked above");
			};
			let message = inner.to_string();
			assert!(
				message.contains(&real_digest.to_string()[..12]),
				"missing expected 12 hex chars: {message}"
			);
			assert!(
				message.contains(&shadow_digest.to_string()[..12]),
				"missing actual 12 hex chars: {message}"
			);
			assert!(!shadow_dir.path().join("ran").exists(), "shadowed binary must not spawn");
			assert!(!real_dir.path().join("ran").exists(), "real binary must not spawn");
		}
	}

	#[tokio::test]
	async fn an_unknown_executor_is_a_typed_error_not_a_native_fallback() {
		let registry = ExecutorRegistry::from_ctx(&Ctx::new());
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let result = run_delegated_prompt(
			&registry,
			&ExecutorId::new_static("does-not-exist"),
			None,
			&workdir(),
			&Str::new_static("x"),
			DenyAll,
			&CancellationToken::new(),
			&mut session,
		)
		.await;
		assert!(matches!(result, Err(DelegatedHostError::UnknownExecutor { .. })), "{result:?}");
	}

	#[test]
	fn the_final_text_is_the_last_message_else_the_streamed_deltas() {
		let turn = TurnId::new(Str::new_static("t"));
		let delta = |text: &'static str| DelegatedEvent::AgentTextDelta {
			turn: turn.clone(),
			text: Str::new_static(text),
		};
		let message = |text: &'static str| DelegatedEvent::AgentMessage {
			turn: turn.clone(),
			text: Str::new_static(text),
		};
		assert_eq!(final_text(&[delta("he"), delta("llo")]).as_str(), "hello");
		assert_eq!(final_text(&[delta("he"), message("first"), message("last")]).as_str(), "last");
		assert_eq!(final_text(&[]).as_str(), "");
	}

	#[tokio::test]
	async fn unmappable_policy_refused() {
		// Use a network-enabled policy; mock_caps() only lists STRICTEST.
		let loose_policy = DelegatedPolicy::new(
			SandboxPosture::WorkspaceWrite,
			NetworkPosture::Open,
			ApprovalPosture::AlwaysAsk,
		);

		let executor = MockExecutor::new(mock_caps());
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, _rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;

		let bad_request = SessionRequest {
			mode:         ExecutionMode::CliManaged,
			workdir:      workdir(),
			policy:       loose_policy,
			resume:       None,
			unknown_auth: UnknownAuth::Proceed,
		};

		let result = run_turn_on(
			&executor,
			&bad_request,
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await;

		assert!(
			matches!(
				result,
				Err(DelegatedHostError::Executor(ExecutorError::PolicyUnmappable { .. }))
			),
			"expected PolicyUnmappable, got {result:?}"
		);
	}

	// -----------------------------------------------------------------------
	// Journaling behavior
	// -----------------------------------------------------------------------

	fn assistant_text(session: &Session) -> Option<String> {
		let dom = session.dom();
		let turn = dom.children(dom.body()).last().copied()?;
		let node = dom.children(turn).iter().rev().copied().find(|h| {
			dom.get(*h)
				.is_some_and(|n| n.tag == Tag::Known(KnownTag::Assistant))
		})?;
		match dom.get(node)?.prop(&PropId::Text.into())? {
			omp_dom::Value::Str(text) => Some(text.as_str().to_owned()),
			_ => None,
		}
	}

	#[tokio::test]
	async fn streamed_deltas_are_journaled_in_order_as_one_assistant_text() {
		let executor = MockExecutor::new(mock_caps());
		let turn_id = TurnId::new(Str::new_static("turn-1"));
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id.clone(),
				text: Str::new_static("hel"),
			}),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id.clone(),
				text: Str::new_static("lo "),
			}),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id.clone(),
				text: Str::new_static("world"),
			}),
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnCompleted {
				turn:    turn_id,
				outcome: TurnEnd::Completed,
			})),
		]);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, _rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;
		run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await
		.expect("turn");
		assert_eq!(assistant_text(&session).as_deref(), Some("hello world"));
	}

	#[tokio::test]
	async fn a_crashed_turn_still_journals_what_was_streamed() {
		use omp_agent::delegated::ExitFact;
		let executor = MockExecutor::new(mock_caps());
		let turn_id = TurnId::new(Str::new_static("turn-1"));
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id,
				text: Str::new_static("partial answer"),
			}),
			Step::Crash(ExitFact::Unknown),
		]);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, _rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;
		let result = run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await;
		assert!(
			matches!(result, Err(DelegatedHostError::Executor(ExecutorError::Crashed { .. }))),
			"{result:?}"
		);
		assert_eq!(assistant_text(&session).as_deref(), Some("partial answer"));
	}

	#[tokio::test]
	async fn a_cancelled_turn_keeps_the_text_it_streamed_and_forwards_the_delta() {
		use omp_agent::delegated::{
			AuthStatus, ProbeReport,
			mock::{InterruptScript, MockConfig, ProbeScript},
		};
		let config = MockConfig {
			probe: ProbeScript::Report(ProbeReport {
				version: CliVersion::new(1, 0, 0),
				auth:    AuthStatus::Authenticated,
			}),
			interrupt: InterruptScript::Cooperative,
			..MockConfig::default()
		};
		let executor = MockExecutor::new(mock_caps()).with_config(config);
		let turn_id = TurnId::new(Str::new_static("turn-1"));
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id,
				text: Str::new_static("before cancel"),
			}),
			Step::Sleep(Duration::from_secs(60)),
		]);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (tx, rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;
		let cancel_clone = cancel.clone();
		tokio::spawn(async move {
			tokio::time::sleep(Duration::from_millis(100)).await;
			cancel_clone.cancel();
		});
		let result = run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await;
		assert!(
			matches!(result, Err(DelegatedHostError::Executor(ExecutorError::Cancelled { .. }))),
			"{result:?}"
		);
		assert_eq!(assistant_text(&session).as_deref(), Some("before cancel"));
		assert!(
			rx.try_iter()
				.any(|e| matches!(e, DelegatedEvent::AgentTextDelta { .. }))
		);
	}

	#[tokio::test]
	async fn streamed_text_reaches_session_subscribers_while_the_cli_is_still_running() {
		use omp_agent::delegated::{
			AuthStatus, ProbeReport,
			mock::{InterruptScript, MockConfig, ProbeScript},
		};
		let config = MockConfig {
			probe: ProbeScript::Report(ProbeReport {
				version: CliVersion::new(1, 0, 0),
				auth:    AuthStatus::Authenticated,
			}),
			interrupt: InterruptScript::Cooperative,
			..MockConfig::default()
		};
		let executor = MockExecutor::new(mock_caps()).with_config(config);
		let turn_id = TurnId::new(Str::new_static("turn-1"));
		// The CLI streams one delta and then sleeps far longer than the test waits.
		executor.push_turn(vec![
			Step::Event(DelegatedEvent::Lifecycle(LifecycleEvent::TurnStarted {
				turn: turn_id.clone(),
			})),
			Step::Event(DelegatedEvent::AgentTextDelta {
				turn: turn_id,
				text: Str::new_static("already streamed"),
			}),
			Step::Sleep(Duration::from_secs(30)),
		]);
		let dir = tempdir().unwrap();
		let mut session = session_in(&dir);
		let (_snapshot, events) = session.subscribe();
		let (tx, _rx) = flume::unbounded();
		let cancel = CancellationToken::new();
		let mut resolver = DenyAll;

		// A subscriber, like the TUI actor, must see the delta before the turn ends.
		let watcher = {
			let cancel = cancel.clone();
			tokio::spawn(async move {
				let seen = tokio::time::timeout(Duration::from_secs(5), async {
					while let Ok(event) = events.recv_async().await {
						if let omp_dom::Event::Stream { text: Some(text), .. } = event {
							return Some(text.as_str().to_owned());
						}
					}
					None
				})
				.await
				.ok()
				.flatten();
				// Only now end the still-running turn.
				cancel.cancel();
				seen
			})
		};
		let result = run_turn_on(
			&executor,
			&request(workdir()),
			&simple_input(),
			any_limits(),
			&mut resolver,
			&cancel,
			&tx,
			&mut session,
		)
		.await;
		assert!(
			matches!(result, Err(DelegatedHostError::Executor(ExecutorError::Cancelled { .. }))),
			"{result:?}"
		);
		let seen = watcher.await.expect("watcher task");
		assert_eq!(
			seen.as_deref(),
			Some("already streamed"),
			"no delta reached subscribers before the turn ended"
		);
	}
}
