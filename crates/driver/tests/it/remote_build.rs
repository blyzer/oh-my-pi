//! The `remote_build` capability on a real kernel turn: a scripted model calls
//! the registered tool, the host answers its approval prompt with
//! `Up::Approve`, and the producer journals the execution job. The backend is a
//! fake that counts connections and starts (a REAPI upload happens in
//! `start`), and its run settles at once, so no test touches the network and
//! no turn waits on remote work.

use std::{
	collections::VecDeque,
	future::ready,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use futures::stream;
use omp_agent::{
	ApprovalDecision, ApprovalScope, ApprovalSource, ApprovalTicket, DispatchPolicy, Inference,
	JobBoard, JobRecord, Kernel, KernelEvent, RunControl, SessionMutation, StaticPrompt,
	TicketState, TurnInput, Up,
};
use omp_ai::{
	BlockKind, ChatEvent, ChatRequest, ChatStream, Completion, ContentPart, ExecutionReceipt,
	FinishReason, RequestId, ResponseMeta, ToolCall, ToolCallId, ToolResultContent, Usage,
};
use omp_catalog::{ProviderId, RouteId};
use omp_core::{Hash32, Str};
use omp_dom::{PropKey, Value};
use omp_driver::{
	exec_composer::{
		ExecutionSettings, PreparedExecution, REMOTE_POSTURE, RemoteError, SV_EXEC_ACCEPTED,
		SV_EXEC_REMOTE_ENDPOINT, SV_EXEC_REMOTE_IMAGE,
	},
	headless::kernel::{EnvToolExecutor, SettingsAdmission, install_tool_authority},
	remote_build::{RemoteBuildHost, RemoteBuildTool, SV_EXEC_AGENT_RUNS, enabled},
};
use omp_exec::{
	BackendCapabilities, BackendId, BuildCommand, BuildSystemAdapter as _, CachePolicy,
	CancelOutcome, CargoJust, Digest, ExecutionBackend, ExecutionError, ExecutionEvent, ExecutionId,
	ExecutionRequest, ExecutionRun, ExecutionState, ReattachContext, ReattachHandle, RecoverError,
	Recovered, RecoveryKey, RepoPins,
};
use omp_session::{ComponentRegistry, Session, components::jobs};
use parking_lot::Mutex;
use serde_json::{Value as Json, json};
use tokio_util::sync::CancellationToken;

/// A scripted model: the request that opens a turn makes the next scripted
/// `remote_build` call, under its scripted call id, and every other request
/// (after a tool result or a job's async result) closes the turn.
struct Script {
	calls:  VecDeque<(&'static str, Json)>,
	/// Turn inputs seen so far: a request carrying one more opens a turn.
	opened: usize,
	seen:   Arc<Mutex<Seen>>,
}

/// What the scripted model was sent.
#[derive(Default)]
struct Seen {
	/// The tool names each request offered, in request order.
	offered: Vec<Vec<Str>>,
	/// The tool results the latest request carried: text, and whether each is
	/// an error.
	results: Vec<(String, bool)>,
}

impl Inference for Script {
	fn chat(
		&mut self,
		request: ChatRequest,
	) -> impl Future<Output = Result<ChatStream, omp_ai::Error>> + Send {
		{
			let mut seen = self.seen.lock();
			seen
				.offered
				.push(request.tools.iter().map(|tool| tool.name.clone()).collect());
			seen.results = results(&request);
		}
		let inputs = turn_inputs(&request);
		let call = if inputs > self.opened {
			self.opened = inputs;
			self.calls.pop_front()
		} else {
			None
		};
		let events = match call {
			Some((id, arguments)) => tool_call(id, &arguments),
			None => closing_text(),
		};
		ready(Ok(ChatStream::ordinary(Box::pin(stream::iter(events.into_iter().map(Ok))))))
	}
}

/// How many turn inputs `request` carries.
fn turn_inputs(request: &ChatRequest) -> usize {
	request
		.messages
		.iter()
		.flat_map(|message| message.content.iter())
		.filter(|part| matches!(part, ContentPart::Text { text, .. } if text.contains(TURN_INPUT)))
		.count()
}

const TURN_INPUT: &str = "run the build";

fn results(request: &ChatRequest) -> Vec<(String, bool)> {
	request
		.messages
		.iter()
		.flat_map(|message| message.content.iter())
		.filter_map(|part| match part {
			ContentPart::ToolResult { content, is_error, .. } => Some((
				content
					.iter()
					.filter_map(|content| match content {
						ToolResultContent::Text(text) => Some(text.as_str()),
						_ => None,
					})
					.collect(),
				*is_error,
			)),
			_ => None,
		})
		.collect()
}

fn meta() -> ResponseMeta {
	ResponseMeta {
		request_id:          RequestId::from("remote-build-test"),
		provider:            ProviderId::from("test"),
		route:               RouteId::from("test/route"),
		model:               None,
		provider_request_id: None,
		created_at:          std::time::SystemTime::UNIX_EPOCH,
	}
}

/// One `remote_build` call with the provider call id `id`.
fn tool_call(id: &str, arguments: &Json) -> Vec<ChatEvent> {
	let call = ToolCall {
		id:        ToolCallId::from(id),
		name:      Str::new_static("remote_build"),
		arguments: omp_ai::OpaqueJson::new(arguments.clone()),
	};
	vec![
		ChatEvent::Started(meta()),
		ChatEvent::ToolCallStarted { index: 0, id: call.id.clone(), name: call.name.clone() },
		ChatEvent::ToolArgumentsDelta {
			index: 0,
			bytes: bytes::Bytes::from(serde_json::to_vec(arguments).expect("arguments")),
		},
		ChatEvent::ToolCallReady { index: 0, call },
		ChatEvent::Completed(Completion {
			reason:  FinishReason::ToolCalls,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		}),
	]
}

fn closing_text() -> Vec<ChatEvent> {
	vec![
		ChatEvent::Started(meta()),
		ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text },
		ChatEvent::TextDelta { index: 0, text: Str::new_static("done") },
		ChatEvent::Completed(Completion {
			reason:  FinishReason::Stop,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		}),
	]
}

/// The host half of a remote build, recording every call it gets.
#[derive(Clone, Default)]
struct FakeHost(Arc<HostCalls>);

#[derive(Default)]
struct HostCalls {
	prepared:  AtomicUsize,
	/// The transport URL of every connection, in order.
	connected: Mutex<Vec<String>>,
	/// Backend starts: a REAPI upload happens in `start`.
	started:   AtomicUsize,
	/// What `recovery_key` answers.
	key:       Mutex<Key>,
	/// What `recover` answers.
	lookup:    Mutex<Lookup>,
	/// How `start` ends.
	start_as:  Mutex<StartAs>,
	/// A resume declaration that replaces the connected backend's `Reattach`.
	resume:    Mutex<Option<omp_exec::ResumeSupport>>,
	/// Whether the host reports the composed backend as the delegated residual.
	delegated: Mutex<bool>,
	/// Lookups: `recover` calls.
	recovered: AtomicUsize,
}

impl FakeHost {
	/// (prepares, connections, starts) so far.
	fn calls(&self) -> (usize, usize, usize) {
		(
			self.0.prepared.load(Ordering::SeqCst),
			self.0.connected.lock().len(),
			self.0.started.load(Ordering::SeqCst),
		)
	}

	fn connected(&self) -> Vec<String> {
		self.0.connected.lock().clone()
	}

	/// Waits for the job's starting owner to call `start`.
	async fn started(&self, count: usize) {
		tokio::time::timeout(Duration::from_secs(5), async {
			while self.0.started.load(Ordering::SeqCst) < count {
				tokio::time::sleep(Duration::from_millis(1)).await;
			}
		})
		.await
		.expect("the starting owner calls start");
	}
}

impl RemoteBuildHost for FakeHost {
	type Backend = FakeBackend;

	fn uses_delegated_backend(&self, _settings: &ExecutionSettings) -> bool {
		*self.0.delegated.lock()
	}

	fn prepare<'a>(
		&'a self,
		_settings: &'a ExecutionSettings,
		command: &'a BuildCommand,
	) -> impl Future<Output = Result<PreparedExecution, RemoteError>> + Send + 'a {
		self.0.prepared.fetch_add(1, Ordering::SeqCst);
		let pins = pins();
		ready(
			CargoJust::default()
				.plan(command, &pins)
				.map(|plan| PreparedExecution { request: plan.requests[0].clone(), pins })
				.map_err(RemoteError::Plan),
		)
	}

	fn connect<'a>(
		&'a self,
		settings: &'a ExecutionSettings,
		_pins: &'a RepoPins,
		_cancel: &'a CancellationToken,
	) -> impl Future<Output = Result<FakeBackend, RemoteError>> + Send + 'a {
		self
			.0
			.connected
			.lock()
			.push(settings.destination_identity().endpoint.to_string());
		let mut capabilities = capabilities();
		let resume = *self.0.resume.lock();
		if let Some(resume) = resume {
			capabilities.resume = resume;
		}
		ready(Ok(FakeBackend {
			id: BackendId::new_static("remote"),
			capabilities,
			calls: Arc::clone(&self.0),
		}))
	}
}

#[derive(Clone)]
struct FakeBackend {
	id:           BackendId,
	capabilities: BackendCapabilities,
	calls:        Arc<HostCalls>,
}

impl ExecutionBackend for FakeBackend {
	type Run = FakeRun;

	fn id(&self) -> &BackendId<str> {
		&self.id
	}

	fn capabilities(&self) -> &BackendCapabilities {
		&self.capabilities
	}

	async fn start(&self, _request: ExecutionRequest) -> Result<FakeRun, ExecutionError> {
		self.calls.started.fetch_add(1, Ordering::SeqCst);
		let end = *self.calls.start_as.lock();
		match end {
			StartAs::Settles => Ok(FakeRun { settled: false }),
			StartAs::Fails => Err(ExecutionError::SubmissionUnknown),
		}
	}

	async fn reattach(
		&self,
		_handle: ReattachHandle,
		_context: ReattachContext,
	) -> Result<FakeRun, ExecutionError> {
		Err(ExecutionError::ResumeUnsupported { backend: self.id.clone() })
	}

	fn recovery_key(
		&self,
		request: &ExecutionRequest,
	) -> impl Future<Output = Result<Option<RecoveryKey>, ExecutionError>> + Send + '_ {
		let mode = *self.calls.key.lock();
		ready(match mode {
			Key::Withheld => Ok(None),
			Key::Issued => Ok(Some(self.key_for(&request.id))),
			Key::Refused => Err(ExecutionError::InputRefused {
				path: Str::new_static("secret.env"),
				rule: Str::new_static("*.env"),
			}),
		})
	}

	fn recover(
		&self,
		key: RecoveryKey,
		_context: ReattachContext,
	) -> impl Future<Output = Result<Recovered<FakeRun>, RecoverError>> + Send + '_ {
		self.calls.recovered.fetch_add(1, Ordering::SeqCst);
		let answer = *self.calls.lookup.lock();
		ready(match answer {
			Lookup::Unavailable => Err(RecoverError::Unavailable),
			Lookup::NotFound => Err(RecoverError::NotFound),
			Lookup::Ambiguous(candidates) => Err(RecoverError::Ambiguous { candidates }),
			Lookup::Found => Ok(Recovered {
				run:    FakeRun { settled: false },
				handle: ReattachHandle::new(
					self.id.clone(),
					Str::new_static("operations/recovered"),
					key.id,
				),
			}),
		})
	}
}

/// A run that settles on its first event: the backend had no capacity.
struct FakeRun {
	settled: bool,
}

impl ExecutionRun for FakeRun {
	async fn next_event(&mut self) -> Option<ExecutionEvent> {
		(!std::mem::replace(&mut self.settled, true)).then(|| {
			ExecutionEvent::Settled(Err(ExecutionError::Capacity {
				backend: BackendId::new_static("remote"),
			}))
		})
	}

	async fn cancel(&self) -> CancelOutcome {
		CancelOutcome::Cancelled
	}

	fn detach(self) -> ReattachHandle {
		ReattachHandle::new(
			BackendId::new_static("remote"),
			Str::new_static("operations/1"),
			ExecutionId::new_static("detached"),
		)
	}
}

fn capabilities() -> BackendCapabilities {
	BackendCapabilities {
		platforms:      [omp_exec::Platform::LINUX_X86_64].into(),
		needs:          Default::default(),
		max_timeout:    None,
		action_cache:   omp_exec::CacheSupport::None,
		cancel:         omp_exec::CancelSupport::BestEffort,
		resume:         omp_exec::ResumeSupport::Reattach,
		max_blob_bytes: None,
		warm_caches:    false,
		enforced:       REMOTE_POSTURE,
	}
}

/// What the fake backend's `recovery_key` answers.
#[derive(Clone, Copy, Default)]
enum Key {
	/// A backend with no lookup issues no key, as before recovery existed.
	#[default]
	Withheld,
	/// A key naming the request's own id and this backend.
	Issued,
	/// A tracked file matches an upload deny rule, so the action cannot be
	/// built.
	Refused,
}

/// What the fake backend's `recover` answers.
#[derive(Clone, Copy, Default)]
enum Lookup {
	/// The trait default: this backend cannot look an operation up.
	#[default]
	Unavailable,
	/// The lookup found no operation for the key.
	NotFound,
	/// This many distinct operations matched the key.
	Ambiguous(usize),
	/// The lookup found the operation the original `start` submitted.
	Found,
}

/// How the fake backend's `start` ends.
#[derive(Clone, Copy, Default)]
enum StartAs {
	/// A run that settles at once.
	#[default]
	Settles,
	/// The submission failed after the request may have reached the backend.
	Fails,
}

impl FakeBackend {
	/// The key a backend with a lookup issues for the request `id`.
	fn key_for(&self, id: &ExecutionId) -> RecoveryKey {
		RecoveryKey::new(
			self.id.clone(),
			id.clone(),
			Digest::new(Hash32::new([7; 32]), 42),
			Str::new_static("test"),
			CachePolicy::Off,
		)
	}
}

fn pins() -> RepoPins {
	RepoPins::for_image(
		omp_exec::ImageDigest::parse(
			"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
		)
		.expect("digest"),
	)
}

/// The operator's console: a digest-pinned image and `endpoint`, with agent
/// runs left at their default.
fn operator(endpoint: &'static str) -> Arc<omp_con::Ctx> {
	let ctx = omp_con::Ctx::new();
	SV_EXEC_REMOTE_ENDPOINT
		.set(&ctx, Str::new_static(endpoint))
		.expect("endpoint");
	SV_EXEC_REMOTE_IMAGE
		.set(
			&ctx,
			Str::new_static(
				"image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			),
		)
		.expect("image");
	Arc::new(ctx)
}

/// [`operator`] with `sv_exec_agent_runs` set and ADR 0047 C1 left unrecorded,
/// the default: `sv_exec_accepted` is false.
fn agent_runs_unaccepted(endpoint: &'static str) -> Arc<omp_con::Ctx> {
	let ctx = operator(endpoint);
	SV_EXEC_AGENT_RUNS.set(&ctx, true).expect("agent runs");
	ctx
}

/// [`agent_runs_unaccepted`] with the operator's C1 acceptance marker
/// (`sv_exec_accepted`) set, the only state in which a remote build may run.
fn agent_runs(endpoint: &'static str) -> Arc<omp_con::Ctx> {
	let ctx = agent_runs_unaccepted(endpoint);
	SV_EXEC_ACCEPTED.set(&ctx, true).expect("c1 accepted");
	ctx
}

fn test_pkg() -> Json {
	json!({ "recipe": "test-pkg", "package": "omp-exec", "i": "Testing remotely" })
}

/// The user's answer. An approval is given for the whole session, the widest
/// answer there is, so a test can show it covers no other prompt.
fn answer(approved: bool) -> ApprovalDecision {
	ApprovalDecision {
		approved,
		scope: if approved {
			ApprovalScope::Session
		} else {
			ApprovalScope::Once
		},
		source: ApprovalSource::User,
		decided_by: None,
		reason: None,
		audited: false,
	}
}

/// How the host answers one approval prompt.
#[derive(Clone, Copy)]
enum Reply {
	/// [`answer`]: approve or deny.
	Answer(bool),
	/// Interrupt the turn instead of answering.
	Interrupt,
	/// Approve using a non-human source.
	NonHuman(ApprovalSource),
	/// Record a prior submission under this ticket, then approve it.
	Spent,
}

/// One kernel composed with the capability as `compose_kernel` composes it,
/// serving a fresh session, and a host that answers every approval prompt.
struct Fixture {
	_scratch: tempfile::TempDir,
	kernel:   Kernel<Script>,
	session:  Session,
	host:     FakeHost,
	seen:     Arc<Mutex<Seen>>,
	/// Approval prompts the host was asked to answer.
	asked:    Arc<AtomicUsize>,
	answers:  tokio::task::JoinHandle<()>,
}

impl Fixture {
	/// `reply` answers each prompt from its 1-based number and the host its
	/// requirement names.
	fn compose(
		ctx: Arc<omp_con::Ctx>,
		calls: Vec<(&'static str, Json)>,
		reply: impl Fn(usize, &str) -> Reply + Send + 'static,
	) -> Self {
		Self::compose_with_authority(ctx, calls, reply, true)
	}

	fn compose_with_authority(
		ctx: Arc<omp_con::Ctx>,
		calls: Vec<(&'static str, Json)>,
		reply: impl Fn(usize, &str) -> Reply + Send + 'static,
		install_authority: bool,
	) -> Self {
		let scratch = tempfile::tempdir().expect("scratch");
		let spill =
			omp_journal::blob::BlobStore::open(scratch.path().join("artifacts")).expect("spill");
		let session = Session::create_with_blob_store(
			scratch.path().join("remote-build.oms"),
			ComponentRegistry::standard(),
			spill.clone(),
		)
		.expect("session");
		let remote_build = enabled(&ctx);
		let registry = omp_tool::Registry::new();
		let registry = match remote_build {
			Some(remote_build) => remote_build
				.declare(&registry)
				.expect("declare remote_build"),
			None => registry,
		};
		let seen = Arc::<Mutex<Seen>>::default();
		let model = Script { calls: calls.into(), opened: 0, seen: Arc::clone(&seen) };
		let kernel = Kernel::new(
			model,
			Arc::new(registry),
			DispatchPolicy::new(spill),
			StaticPrompt(Str::new_static("test")),
		);
		let mut kernel = if install_authority {
			let (environment, _transport) = omp_env::EnvClient::in_process(0);
			let approvals = kernel.approval_route();
			let admission = SettingsAdmission::new(&ctx, None, scratch.path());
			install_tool_authority(
				kernel,
				&session,
				EnvToolExecutor::new(environment, approvals),
				admission,
			)
		} else {
			kernel
		};
		let host = FakeHost::default();
		if let Some(remote_build) = remote_build {
			let approvals = kernel.approval_route();
			kernel = kernel.with_session_tool(Arc::new(RemoteBuildTool::new(
				remote_build,
				ctx,
				approvals,
				host.clone(),
				omp_agent::ExecutionOwner::Session(Str::new_static("Main")),
			)));
		}
		let events = kernel.subscribe();
		let mailbox = kernel.mailbox();
		let asked = Arc::new(AtomicUsize::new(0));
		let answers = tokio::spawn({
			let asked = Arc::clone(&asked);
			async move {
				while let Ok(event) = events.recv_async().await {
					if let KernelEvent::ApprovalRequested(ticket) = event {
						let number = asked.fetch_add(1, Ordering::SeqCst) + 1;
						let host = ticket
							.reasons
							.first()
							.map_or("", |reason| reason.subject.as_str());
						let message = match reply(number, host) {
							Reply::Answer(approved) => {
								Up::approve_local(ticket.ticket_id, answer(approved))
							},
							Reply::NonHuman(source) => {
								let mut decision = answer(true);
								decision.source = source;
								Up::approve_local(ticket.ticket_id, decision)
							},
							Reply::Spent => {
								let approval = ticket.ticket_id.clone();
								let mutation = SessionMutation::new(move |session| {
									let cause = session.head().expect("active turn");
									let insert =
										jobs::insert_execution(session.dom(), cause, jobs::ExecutionSpec {
											id: Str::new_static("already-submitted"),
											owner: Str::new_static("Main"),
											started: Str::new_static("0"),
											backend: Str::new_static("remote"),
											request: Str::new_static("{}"),
											output_mode: Str::new_static("{}"),
											destination: Str::new_static("{}"),
											deadline: Str::new_static("9999999999999"),
											approval,
											recovery_key: None,
										})
										.expect("jobs subtree");
									let cause = session.patch(insert).expect("insert prior job");
									let board = JobBoard::new();
									board.rebuild(session);
									let handle = board
										.list()
										.into_iter()
										.find(|job| job.id.as_str() == "already-submitted")
										.expect("prior job")
										.handle;
									session
										.patch(jobs::mark_execution_submitting(cause, handle))
										.expect("mark prior submission");
									// A prior submission has no live owner in this fixture. Reconcile it
									// so the kernel does not wait forever for an owner that cannot wake it.
									board.poll(session).expect("settle prior submitted job");
								});
								mailbox
									.send(Up::SessionMutation(mutation))
									.expect("record prior submission");
								Up::approve_local(ticket.ticket_id, answer(true))
							},
							Reply::Interrupt => Up::Interrupt,
						};
						let _ = mailbox.send(message);
					}
				}
			}
		});
		Self { _scratch: scratch, kernel, session, host, seen, asked, answers }
	}

	async fn turn(&mut self) {
		tokio::time::timeout(
			Duration::from_secs(60),
			self.kernel.run_turn(
				&mut self.session,
				TurnInput { text: Str::new_static(TURN_INPUT), attachments: Vec::new() },
				RunControl::default(),
			),
		)
		.await
		.expect("the turn settles")
		.expect("turn");
	}

	/// Every approval prompt the session journaled, in filing order.
	fn prompts(&self) -> Vec<ApprovalTicket> {
		let dom = self.session.dom();
		let prompts = omp_session::components::prompts::prompts_handle(dom).expect("prompts");
		dom.children(prompts)
			.iter()
			.filter_map(|handle| dom.get(*handle))
			.filter_map(|node| {
				node
					.prop(&PropKey::Custom(Str::new_static("ticket")))
					.and_then(Value::as_str)
			})
			.map(|encoded| serde_json::from_str(encoded).expect("ticket JSON"))
			.collect()
	}

	/// Every job the session journaled.
	fn jobs(&self) -> Vec<JobRecord> {
		let board = JobBoard::new();
		board.rebuild(&self.session);
		board.list()
	}

	/// The model-visible text of the latest tool result, and whether it is an
	/// error.
	fn last_result(&self) -> (String, bool) {
		self
			.seen
			.lock()
			.results
			.last()
			.cloned()
			.expect("a tool result")
	}

	/// Whether any request offered the model `remote_build`.
	fn offered(&self) -> bool {
		self
			.seen
			.lock()
			.offered
			.iter()
			.any(|tools| tools.iter().any(|name| name.as_str() == "remote_build"))
	}
}

impl Drop for Fixture {
	fn drop(&mut self) {
		self.answers.abort();
	}
}

#[tokio::test]
async fn remote_build_is_off_by_default_and_unavailable() {
	let ctx = operator("grpcs://build-a.example");
	assert!(!SV_EXEC_AGENT_RUNS.get(&ctx));
	assert!(enabled(&ctx).is_none());
	let mut fixture = Fixture::compose(ctx, Vec::new(), |_, _| Reply::Answer(true));
	fixture.turn().await;
	assert!(!fixture.offered(), "the model was offered remote_build");
	assert!(matches!(
		fixture.kernel.tool_registry().live_spec("remote_build"),
		Err(omp_tool::RegistryError::UnknownTool { .. })
	));
	assert_eq!(fixture.host.calls(), (0, 0, 0));
}

#[tokio::test]
async fn a_denied_prompt_connects_uploads_and_journals_nothing() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(false),
	);
	fixture.turn().await;
	assert!(fixture.offered(), "the model was not offered remote_build");
	let prompts = fixture.prompts();
	assert_eq!(prompts.len(), 1, "{prompts:?}");
	let prompt = &prompts[0];
	assert_eq!(prompt.invocation_id.as_deref(), Some("call-1"));
	assert_eq!(prompt.state, TicketState::Decided);
	assert_eq!(prompt.decision.as_ref().map(|decision| decision.approved), Some(false));
	assert_eq!(prompt.reasons.len(), 1, "{prompt:?}");
	let reason = &prompt.reasons[0];
	assert_eq!(reason.kind.as_str(), "network");
	assert_eq!(reason.subject.as_str(), "build-a.example");
	assert_eq!(reason.scopes, [Str::new_static("once")]);
	assert_eq!(reason.default, Some(false));
	assert_eq!(reason.unreachable.as_str(), "deny");
	assert!(reason.require_human);
	assert_eq!(fixture.host.calls(), (1, 0, 0), "capture only: no connection and no start");
	assert!(fixture.jobs().is_empty(), "a denied run journals no job");
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"not_approved","host":"build-a.example""#), "{result}");
}

#[tokio::test]
async fn remote_build_refuses_until_c1_is_recorded_as_accepted() {
	let ctx = agent_runs_unaccepted("grpcs://build-a.example");
	assert!(!SV_EXEC_ACCEPTED.get(&ctx), "C1 must default to unaccepted");
	// The user would approve: the refusal comes first, so nothing asks.
	let mut fixture =
		Fixture::compose(ctx, vec![("call-1", test_pkg())], |_, _| Reply::Answer(true));
	fixture.turn().await;
	assert!(fixture.offered(), "the model was not offered remote_build");
	assert_eq!(fixture.host.calls(), (0, 0, 0), "no capture, connection or start while C1 is open");
	assert!(fixture.prompts().is_empty(), "no approval prompt while C1 is open");
	assert!(fixture.jobs().is_empty(), "a refused build journals no job");
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"not_accepted""#), "{result}");
}

#[tokio::test]
async fn a_tool_policy_denial_prevents_prompts_connections_and_jobs() {
	let ctx = agent_runs("grpcs://build-a.example");
	omp_tool_settings::SV_TOOLS_APPROVAL
		.set(
			&ctx,
			omp_con::Kv(vec![(
				Str::new_static("remote_build"),
				omp_con::Value::Str(Str::new_static("deny")),
			)]),
		)
		.expect("deny remote_build");
	let mut fixture =
		Fixture::compose(ctx, vec![("call-1", test_pkg())], |_, _| Reply::Answer(true));
	fixture.turn().await;
	assert!(fixture.offered());
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains("denied by approval policy"), "{result}");
	assert!(fixture.prompts().is_empty());
	assert_eq!(fixture.asked.load(Ordering::SeqCst), 0);
	assert_eq!(fixture.host.calls(), (0, 0, 0));
	assert!(fixture.jobs().is_empty());
}

#[tokio::test]
async fn a_missing_tool_admission_authority_fails_closed() {
	let mut fixture = Fixture::compose_with_authority(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
		false,
	);
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains("tool admission is not configured"), "{result}");
	assert!(fixture.prompts().is_empty());
	assert_eq!(fixture.asked.load(Ordering::SeqCst), 0);
	assert_eq!(fixture.host.calls(), (0, 0, 0));
	assert!(fixture.jobs().is_empty());
}

#[tokio::test]
async fn non_deny_tool_policies_still_require_one_human_network_approval() {
	for policy in ["allow", "prompt"] {
		let ctx = agent_runs("grpcs://build-a.example");
		omp_tool_settings::SV_TOOLS_APPROVAL
			.set(
				&ctx,
				omp_con::Kv(vec![(
					Str::new_static("remote_build"),
					omp_con::Value::Str(Str::new(policy)),
				)]),
			)
			.expect("set tool policy");
		let mut fixture =
			Fixture::compose(ctx, vec![("call-1", test_pkg())], |_, _| Reply::Answer(true));
		fixture.turn().await;
		let prompts = fixture.prompts();
		assert_eq!(prompts.len(), 1, "{policy}: {prompts:?}");
		assert_eq!(fixture.asked.load(Ordering::SeqCst), 1);
		assert_eq!(prompts[0].reasons.len(), 1);
		let reason = &prompts[0].reasons[0];
		assert_eq!(reason.kind.as_str(), "network");
		assert_eq!(reason.scopes, [Str::new_static("once")]);
		assert!(reason.require_human);
		assert_eq!(reason.subject.as_str(), "build-a.example");
		fixture.host.started(1).await;
		assert_eq!(fixture.host.calls(), (1, 1, 1));
		assert_eq!(fixture.jobs().len(), 1);
	}
}

#[tokio::test]
async fn nonhuman_approval_does_not_authorize_a_remote_build() {
	for source in [ApprovalSource::Forwarded, ApprovalSource::Config, ApprovalSource::Extension] {
		let mut fixture = Fixture::compose(
			agent_runs("grpcs://build-a.example"),
			vec![("call-1", test_pkg())],
			move |_, _| Reply::NonHuman(source),
		);
		fixture.turn().await;
		let (result, is_error) = fixture.last_result();
		assert!(is_error, "{source:?}: {result}");
		assert!(result.contains(r#""kind":"not_approved""#), "{result}");
		assert_eq!(fixture.prompts().len(), 1);
		assert_eq!(fixture.host.calls(), (1, 0, 0));
		assert!(fixture.jobs().is_empty());
	}
}

#[tokio::test]
async fn a_spent_approval_maps_to_a_fault_without_starting_another_job() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Spent,
	);
	fixture.turn().await;
	let prompts = fixture.prompts();
	assert_eq!(prompts.len(), 1, "{prompts:?}");
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"approval_spent""#), "{result}");
	assert!(result.contains(prompts[0].ticket_id.as_str()), "{result}");
	assert_eq!(fixture.host.calls(), (1, 1, 0));
	let jobs = fixture.jobs();
	assert_eq!(jobs.len(), 1, "{jobs:?}");
	assert_eq!(jobs[0].id.as_str(), "already-submitted");
	assert_eq!(jobs[0].status.as_str(), "failed");
}

#[tokio::test]
async fn endpoint_change_during_approval_keeps_the_approved_destination() {
	let ctx = agent_runs("grpcs://build-a.example");
	let destination = serde_json::to_string(
		&ExecutionSettings::generic(&ctx)
			.expect("settings A")
			.destination_identity(),
	)
	.expect("destination A");
	let changed_ctx = Arc::clone(&ctx);
	let mut fixture =
		Fixture::compose(Arc::clone(&ctx), vec![("call-1", test_pkg())], move |_, host| {
			assert_eq!(host, "build-a.example");
			SV_EXEC_REMOTE_ENDPOINT
				.set(&changed_ctx, Str::new_static("grpcs://build-b.example"))
				.expect("endpoint B");
			Reply::Answer(true)
		});
	fixture.turn().await;
	assert_eq!(
		ExecutionSettings::generic(&ctx)
			.expect("settings B")
			.endpoint_host(),
		"build-b.example"
	);
	fixture.host.started(1).await;
	assert_eq!(fixture.host.connected(), ["https://build-a.example:443"]);
	let jobs = fixture.jobs();
	assert_eq!(jobs.len(), 1, "{jobs:?}");
	let node = fixture.session.dom().get(jobs[0].handle).expect("job node");
	assert_eq!(
		node
			.prop(&PropKey::Custom(Str::new_static(jobs::EXECUTION_DESTINATION)))
			.and_then(Value::as_str),
		Some(destination.as_str())
	);
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	assert!(result.contains("https://build-a.example:443"), "{result}");
}

#[tokio::test]
async fn a_grant_for_host_a_does_not_authorize_host_b() {
	let ctx = agent_runs("grpcs://build-a.example");
	let calls = vec![("call-1", test_pkg()), ("call-2", test_pkg())];
	let mut fixture =
		Fixture::compose(Arc::clone(&ctx), calls, |_, host| Reply::Answer(host == "build-a.example"));
	fixture.turn().await;
	let executions = fixture.jobs();
	assert_eq!(executions.len(), 1, "{executions:?}");
	let job = &executions[0];
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	assert!(result.contains(job.id.as_str()), "{result}");
	assert!(result.contains("https://build-a.example:443"), "{result}");
	fixture.host.started(1).await;
	assert_eq!(fixture.host.connected(), ["https://build-a.example:443"]);
	let prompts = fixture.prompts();
	assert_eq!(prompts.len(), 1, "{prompts:?}");
	let node = fixture.session.dom().get(job.handle).expect("job node");
	let recorded = |key: &'static str| {
		node
			.prop(&PropKey::Custom(Str::new_static(key)))
			.and_then(Value::as_str)
			.map(str::to_owned)
	};
	let destination = serde_json::to_string(
		&ExecutionSettings::generic(&ctx)
			.expect("settings")
			.destination_identity(),
	)
	.expect("destination");
	assert_eq!(recorded(jobs::EXECUTION_DESTINATION), Some(destination));
	assert_eq!(
		recorded(jobs::EXECUTION_APPROVAL).as_deref(),
		Some(prompts[0].ticket_id.as_str()),
		"the job names the journaled prompt that approved it"
	);
	assert_eq!(
		recorded(jobs::EXECUTION_REQUEST).as_deref(),
		Some(r#"{"recipe":"test-pkg","package":"omp-exec"}"#)
	);

	SV_EXEC_REMOTE_ENDPOINT
		.set(&ctx, Str::new_static("grpcs://build-b.example"))
		.expect("endpoint B");
	fixture.turn().await;
	let prompts = fixture.prompts();
	assert_eq!(prompts.len(), 2, "host B is asked for again: {prompts:?}");
	assert_eq!(fixture.asked.load(Ordering::SeqCst), 2);
	assert_eq!(prompts[1].reasons[0].subject.as_str(), "build-b.example");
	assert_eq!(
		prompts[1]
			.decision
			.as_ref()
			.map(|decision| decision.approved),
		Some(false),
		"host A's session-wide answer decided nothing for host B"
	);
	assert_eq!(fixture.host.connected(), ["https://build-a.example:443"], "B is never reached");
	assert_eq!(fixture.host.calls(), (2, 1, 1));
	assert_eq!(fixture.jobs().len(), 1);
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"not_approved","host":"build-b.example""#), "{result}");
}

/// A call whose own prompt goes unanswered is not authorized by an earlier
/// approval journaled for the same call id, as a retried call's would be: it
/// connects to nothing.
#[tokio::test]
async fn an_earlier_approval_for_the_same_call_authorizes_nothing() {
	let calls = vec![("call-1", test_pkg()), ("call-1", test_pkg())];
	let mut fixture = Fixture::compose(agent_runs("grpcs://build-a.example"), calls, |number, _| {
		if number == 1 {
			Reply::Answer(true)
		} else {
			Reply::Interrupt
		}
	});
	fixture.turn().await;
	fixture.host.started(1).await;
	assert_eq!(fixture.jobs().len(), 1);

	fixture.turn().await;
	let prompts = fixture.prompts();
	assert_eq!(prompts.len(), 2, "{prompts:?}");
	assert!(
		prompts
			.iter()
			.all(|prompt| prompt.invocation_id.as_deref() == Some("call-1")),
		"{prompts:?}"
	);
	assert_eq!(
		prompts[0]
			.decision
			.as_ref()
			.map(|decision| decision.approved),
		Some(true)
	);
	assert_ne!(prompts[1].state, TicketState::Decided, "the second prompt was never answered");
	assert_eq!(fixture.host.calls(), (2, 1, 1), "the second call captured, then connected nothing");
	assert_eq!(fixture.jobs().len(), 1);
}

#[tokio::test]
async fn remote_recipe_package_arity_is_checked_before_approval() {
	let recipes: Vec<_> = omp_exec::CARGO_JUST_RECIPES
		.iter()
		.filter(|class| {
			matches!(
				class.eligibility,
				omp_exec::Eligibility::RemotePreferred | omp_exec::Eligibility::RemoteRequired
			)
		})
		.map(|class| class.recipe)
		.collect();
	assert!(recipes.contains(&"test-pkg"));
	assert!(recipes.contains(&"check-pkg"));
	assert!(recipes.contains(&"clippy"));
	let calls = recipes
		.iter()
		.map(|&recipe| {
			let args = if matches!(recipe, "test-pkg" | "check-pkg") {
				json!({ "recipe": recipe, "i": "Testing remotely" })
			} else {
				json!({ "recipe": recipe, "package": "omp-exec", "i": "Testing remotely" })
			};
			(recipe, args)
		})
		.collect();
	let mut fixture =
		Fixture::compose(agent_runs("grpcs://build-a.example"), calls, |_, _| Reply::Answer(true));
	for recipe in recipes {
		fixture.turn().await;
		let (result, is_error) = fixture.last_result();
		assert!(is_error, "{recipe}: {result}");
		assert!(
			result.contains(&format!(r#""kind":"invalid_arity","recipe":"{recipe}""#)),
			"{result}"
		);
	}
	assert!(fixture.prompts().is_empty());
	assert_eq!(fixture.asked.load(Ordering::SeqCst), 0);
	assert_eq!(fixture.host.calls(), (0, 0, 0));
	assert!(fixture.jobs().is_empty());
}

#[tokio::test]
async fn valid_package_and_zero_argument_recipes_run() {
	let calls = vec![
		("call-1", json!({ "recipe": "check-pkg", "package": "omp-exec", "i": "Check" })),
		("call-2", json!({ "recipe": "clippy", "i": "Lint" })),
	];
	let mut fixture =
		Fixture::compose(agent_runs("grpcs://build-a.example"), calls, |_, _| Reply::Answer(true));
	for count in 1..=2 {
		fixture.turn().await;
		let (result, is_error) = fixture.last_result();
		assert!(!is_error, "{result}");
		fixture.host.started(count).await;
		assert_eq!(fixture.prompts().len(), count);
		assert_eq!(fixture.jobs().len(), count);
	}
}

#[tokio::test]
async fn only_remote_eligible_cargo_just_recipes_run() {
	let calls = vec![
		("call-1", json!({ "recipe": "fmt", "i": "Formatting remotely" })),
		("call-2", json!({ "recipe": "cargo", "i": "Building remotely" })),
		("call-3", json!({ "recipe": "test-pkg", "package": "fmt", "i": "Testing remotely" })),
	];
	let refusals = [
		r#""kind":"ineligible","recipe":"fmt""#,
		r#""kind":"ineligible","recipe":"cargo""#,
		r#""kind":"invalid_package","package":"fmt""#,
	];
	let mut fixture =
		Fixture::compose(agent_runs("grpcs://build-a.example"), calls, |_, _| Reply::Answer(true));
	for refusal in refusals {
		fixture.turn().await;
		let (result, is_error) = fixture.last_result();
		assert!(is_error, "{result}");
		assert!(result.contains(refusal), "{result}");
	}
	assert!(fixture.prompts().is_empty());
	assert_eq!(fixture.asked.load(Ordering::SeqCst), 0);
	assert_eq!(fixture.host.calls(), (0, 0, 0), "refused before planning, asking or connecting");
	assert!(fixture.jobs().is_empty());
}

/// The recovery key the producer journaled for `job`, if it wrote one.
fn journaled_key(fixture: &Fixture, job: &JobRecord) -> Option<String> {
	fixture
		.session
		.dom()
		.get(job.handle)?
		.prop(&PropKey::Custom(Str::new_static(jobs::EXECUTION_RECOVERY_KEY)))
		.and_then(Value::as_str)
		.map(str::to_owned)
}

#[tokio::test]
async fn remote_build_journals_the_recovery_key_its_backend_issues() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	*fixture.host.0.key.lock() = Key::Issued;
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	fixture.host.started(1).await;
	let recorded = fixture.jobs();
	assert_eq!(recorded.len(), 1);
	let stored = journaled_key(&fixture, &recorded[0]).expect("the job journals the backend's key");
	let key: RecoveryKey = serde_json::from_str(&stored).expect("the journaled key decodes");
	assert_eq!(key.id.as_inner(), &recorded[0].id);
	assert_eq!(key.backend.as_str(), "remote");
	assert_eq!(fixture.host.calls(), (1, 1, 1));
}

#[tokio::test]
async fn a_backend_that_issues_no_key_journals_none_and_still_starts() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	fixture.host.started(1).await;
	let recorded = fixture.jobs();
	assert_eq!(recorded.len(), 1);
	assert_eq!(journaled_key(&fixture, &recorded[0]), None);
}

#[tokio::test]
async fn a_backend_that_cannot_resume_is_refused_before_any_key_or_job() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	*fixture.host.0.resume.lock() = Some(omp_exec::ResumeSupport::Unsupported);
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"not_resumable""#), "{result}");
	assert_eq!(fixture.host.calls(), (1, 1, 0), "connected, but nothing started");
	assert!(fixture.jobs().is_empty(), "a refused backend journals no job");
}
#[tokio::test]
async fn a_snapshot_only_backend_is_refused_because_attach_cannot_read_snapshots() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	*fixture.host.0.resume.lock() = Some(omp_exec::ResumeSupport::Snapshot);
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"not_resumable""#), "{result}");
	assert_eq!(fixture.host.calls(), (1, 1, 0), "connected, but nothing started");
	assert!(fixture.jobs().is_empty(), "a refused backend journals no job");
}
#[tokio::test]
async fn the_accepted_delegated_residual_still_starts_without_resume() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	*fixture.host.0.resume.lock() = Some(omp_exec::ResumeSupport::Unsupported);
	*fixture.host.0.delegated.lock() = true;
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	fixture.host.started(1).await;
	assert_eq!(fixture.jobs().len(), 1);
}
#[tokio::test]
async fn a_backend_that_cannot_issue_a_key_starts_and_journals_nothing() {
	let mut fixture = Fixture::compose(
		agent_runs("grpcs://build-a.example"),
		vec![("call-1", test_pkg())],
		|_, _| Reply::Answer(true),
	);
	*fixture.host.0.key.lock() = Key::Refused;
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(is_error, "{result}");
	assert!(result.contains(r#""kind":"capture""#), "{result}");
	assert_eq!(fixture.host.calls(), (1, 1, 0), "connected, but nothing started");
	assert!(fixture.jobs().is_empty(), "no key to journal means no job to lose");
}

/// The job is still `submission-unknown` with no handle, so `omp jobs attach`
/// can try again.
fn assert_attachable(fixture: &Fixture, job: &Str) {
	let record = fixture
		.jobs()
		.into_iter()
		.find(|record| &record.id == job)
		.expect("the job is journaled");
	assert_eq!(record.execution_state, Some(ExecutionState::SubmissionUnknown), "{record:?}");
	assert_eq!(record.reattach_handle, None, "{record:?}");
}

/// ADR 0040 window 4 on a real kernel turn: a keyed `remote_build` job whose
/// start failed after the request may have reached the backend, then a fresh
/// board over the journal, as a restarted process opens it. Returns the
/// fixture, that board, the job id, and the operator's settings.
async fn window_four() -> (Fixture, JobBoard, Str, ExecutionSettings) {
	let ctx = agent_runs("grpcs://build-a.example");
	let settings = ExecutionSettings::generic(&ctx).expect("operator settings");
	let mut fixture =
		Fixture::compose(ctx, vec![("call-1", test_pkg())], |_, _| Reply::Answer(true));
	*fixture.host.0.key.lock() = Key::Issued;
	*fixture.host.0.start_as.lock() = StartAs::Fails;
	fixture.turn().await;
	let (result, is_error) = fixture.last_result();
	assert!(!is_error, "{result}");
	fixture.host.started(1).await;
	let board = JobBoard::new();
	board.rebuild(&fixture.session);
	board
		.poll(&mut fixture.session)
		.expect("the orphaned job settles");
	let job = fixture
		.jobs()
		.pop()
		.expect("the producer journaled its job")
		.id;
	assert_attachable(&fixture, &job);
	assert_eq!(fixture.host.calls().2, 1, "the producer started the action once");
	(fixture, board, job, settings)
}

/// Recovers `job` as `omp jobs attach` does: the journal validates it, a
/// backend connects, and its read-only `recover` runs.
async fn recover(
	fixture: &mut Fixture,
	board: &JobBoard,
	job: &Str,
	settings: &ExecutionSettings,
) -> Result<JobRecord, omp_agent::jobs::ExecutionReattachError> {
	let recovery =
		board.prepare_recovery(&fixture.session, job.as_str(), &settings.destination_identity())?;
	let backend = fixture
		.host
		.connect(settings, &pins(), &CancellationToken::new())
		.await
		.expect("the fake host connects");
	board
		.recover_execution(&mut fixture.session, recovery, backend)
		.await
}

#[tokio::test]
async fn a_found_operation_resumes_a_window_four_job_with_no_new_start() {
	let (mut fixture, board, job, settings) = window_four().await;
	*fixture.host.0.lookup.lock() = Lookup::Found;
	let record = recover(&mut fixture, &board, &job, &settings)
		.await
		.expect("the lookup finds the operation");
	assert_eq!(record.execution_state, Some(ExecutionState::Accepted));
	assert!(
		record
			.reattach_handle
			.as_deref()
			.is_some_and(|handle| handle.contains("operations/recovered")),
		"{record:?}"
	);
	let ids = [job.clone()];
	tokio::time::timeout(
		Duration::from_secs(5),
		board.wait(&mut fixture.session, Some(ids.as_slice())),
	)
	.await
	.expect("the recovered run settles")
	.expect("the journal takes the settlement")
	.expect("the job is still listed");
	assert_eq!(fixture.host.calls().2, 1, "recovery never starts the action again");
	assert_eq!(fixture.host.0.recovered.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unavailable_or_empty_lookup_leaves_a_window_four_job_attachable() {
	let (mut fixture, board, job, settings) = window_four().await;
	*fixture.host.0.lookup.lock() = Lookup::Unavailable;
	let error = recover(&mut fixture, &board, &job, &settings)
		.await
		.expect_err("an unavailable lookup recovers nothing");
	assert!(
		matches!(error, omp_agent::jobs::ExecutionReattachError::Recover(RecoverError::Unavailable)),
		"{error:?}"
	);
	assert_attachable(&fixture, &job);
	*fixture.host.0.lookup.lock() = Lookup::NotFound;
	let error = recover(&mut fixture, &board, &job, &settings)
		.await
		.expect_err("an empty lookup recovers nothing");
	assert!(
		matches!(error, omp_agent::jobs::ExecutionReattachError::Recover(RecoverError::NotFound)),
		"{error:?}"
	);
	assert_attachable(&fixture, &job);
	// Retryable: the same job recovers once the operation becomes visible.
	*fixture.host.0.lookup.lock() = Lookup::Found;
	let record = recover(&mut fixture, &board, &job, &settings)
		.await
		.expect("a later attach finds the operation");
	assert_eq!(record.execution_state, Some(ExecutionState::Accepted));
	assert_eq!(fixture.host.calls().2, 1, "no attempt started the action again");
	assert_eq!(fixture.host.0.recovered.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn an_ambiguous_lookup_never_picks_an_operation() {
	let (mut fixture, board, job, settings) = window_four().await;
	*fixture.host.0.lookup.lock() = Lookup::Ambiguous(2);
	let error = recover(&mut fixture, &board, &job, &settings)
		.await
		.expect_err("two matches recover nothing");
	assert!(
		matches!(
			error,
			omp_agent::jobs::ExecutionReattachError::Recover(RecoverError::Ambiguous {
				candidates: 2,
			})
		),
		"{error:?}"
	);
	assert_attachable(&fixture, &job);
	assert_eq!(fixture.host.calls().2, 1, "an ambiguous lookup never starts the action again");
}
