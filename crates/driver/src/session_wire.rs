//! Driver-side session-control authority and its owner-only UDS listener
//! (ADR 0039 R1).
//!
//! [`SessionWire`] is the one component that knows both the DOM and the wire.
//! It reads [`SessionRegistry`] for what exists, owns one [`SessionBridge`] per
//! attached session, and implements [`SessionControlAuthority`], which
//! `omp-serve` projects over gRPC. Serve never names a driver type, because
//! driver already depends on serve.
//!
//! R1 is owner-local. The socket is the authenticator: the `run` directory is
//! 0700 and the socket 0600, so no other OS user can connect. The reads and
//! `Open` of a new session are served, the latter only for a context holding
//! [`ControlScope::Control`], and so are approval decisions, for one holding
//! [`ControlScope::Approve`]; the owner socket grants both. `AnswerUi` is
//! served for a context holding [`ControlScope::AnswerUi`], which the owner
//! socket grants too: the answer goes to the session's
//! [`AskRoute`](crate::headless::AskRoute), the route the owner's own terminal
//! answers through, and never through the kernel mailbox. Device
//! authentication and TCP belong to later phases, and the projection answers
//! the remaining mutating verbs `UNIMPLEMENTED` until then.
//!
//! `Submit` (R2) reaches a running turn through the kernel mailbox, gated by
//! the scope its command arm needs. Nothing on this side starts a turn, so an
//! idle session refuses it at once; a turn that ends before draining it is
//! covered by a bounded wait that reports the outcome unknown, not refused.
//!
//! Redaction is a property of the caller, not of the bridge: a context without
//! [`ControlScope::ObserveHostLocal`] is served through [`ControlVisibility`],
//! and one that holds it is served unredacted. The policy is polled, never
//! held across an await, because `dyn PropPolicy` is not `Sync` and a tonic
//! stream must be `Send`. [`Subscriber::idle`] exists for exactly that split.

use std::{
	path::{Path, PathBuf},
	sync::{Arc, atomic::Ordering},
	time::Duration,
};

use omp_agent::{
	ApprovalDecision, ApprovalDelivery, ApprovalOutcome, ApprovalScope, SubmitCommand,
	SubmitReceipt, TurnControl, Up, steering::DomSubscription,
};
use omp_core::{FastHashMap, Str};
use omp_dom::redact::PropPolicy;
use omp_journal::idempotency::IdempotencyKey;
use omp_proto::session::v1 as pb;
use omp_serve::{
	inference::RpcStream,
	session::{
		ControlContext, ControlScope, SessionControlAuthority, SessionControlError, SessionControlRpc,
	},
};
use omp_tools::ask::Selection;
use parking_lot::Mutex;
use strum::VariantArray as _;
use tonic::Status;

use crate::{
	control_visibility::ControlVisibility,
	headless::{AnswerOrigin, AskReply},
	session_bridge::{BridgeLimits, Closure, Cursor, Delivery, Polled, SessionBridge, Subscriber},
	sessions::{KernelHandle, SessionId, SessionRegistry},
};

omp_con::var! {
	/// Idle interval, in milliseconds, between heartbeat frames on an
	/// attachment that has nothing else to deliver.
	pub static SV_CONTROL_HEARTBEAT_MS = sv_control_heartbeat_ms: u32 {
		default: 15_000,
		min: 1,
		flags: archive,
	};
}

/// Largest snapshot payload carried by one [`pb::SnapshotChunk`].
///
/// A snapshot is split at this boundary so one frame never approaches the
/// transport's message limit, which the listener sets explicitly below.
const SNAPSHOT_CHUNK_BYTES: usize = 256 * 1024;

/// Largest encoded message the session listener accepts or produces.
const CONTROL_MESSAGE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// How long a kernel has to answer [`Up::Subscribe`] before the authority
/// reports it unavailable.
///
/// A kernel mid-turn answers from its mailbox as soon as the turn yields, so
/// this bounds a wedged kernel rather than a busy one.
const SUBSCRIBE_BUDGET: Duration = Duration::from_secs(5);

/// How long a kernel has to answer [`Up::Approve`] before the outcome is
/// reported unknown.
///
/// Elapsing proves nothing about the decision. A kernel drains its mailbox
/// only inside a turn, and a decision it has observed may still be
/// committing: the journal's durable write has no time bound. The caller
/// recovers by retrying under the same idempotency key.
const APPROVE_BUDGET: Duration = Duration::from_secs(5);

/// How long a kernel has to answer [`Up::Submit`] before the authority reports
/// the outcome unknown.
///
/// A turn drains its mailbox at every safe point, so this bounds the race in
/// which the turn ends between the activity check and the drain. The command
/// then waits for the next turn, which drops it unapplied once this caller has
/// stopped waiting. A kernel that already took it may still commit it, because
/// the journal write has no time bound, so the answer is "unknown" and the
/// recovery is a retry under the same key.
const SUBMIT_BUDGET: Duration = Duration::from_secs(5);

/// Failure to bind or serve the owner-only session socket.
#[derive(Debug, thiserror::Error)]
pub enum SessionWireError {
	/// The owner-only `run` directory could not be created or restricted.
	#[error("could not create owner-only run directory {path}")]
	RunDirectory {
		/// Directory the listener owns.
		path:   PathBuf,
		/// Underlying filesystem failure.
		#[source]
		source: std::io::Error,
	},
	/// Another process already serves this socket.
	#[error("a session host already listens on {path}")]
	AlreadyListening {
		/// Socket a live host holds.
		path: PathBuf,
	},
	/// The socket could not be bound or restricted to its owner.
	#[error("could not bind session socket {path}")]
	BindSocket {
		/// Socket the listener owns.
		path:   PathBuf,
		/// Underlying filesystem or socket failure.
		#[source]
		source: std::io::Error,
	},
	/// The transport refused to listen on the owner socket.
	#[error("could not listen on session socket {path}")]
	Listen {
		/// Socket the listener owns.
		path:   PathBuf,
		/// Underlying transport failure.
		#[source]
		source: omp_rpc::Error,
	},
	/// The gRPC server stopped with an error.
	#[error("the session control server failed")]
	Serve {
		/// Underlying transport failure.
		#[source]
		source: tonic::transport::Error,
	},
}

/// Reads the live session registry, owns one bridge per attached session,
/// answers the read-only session-control verbs, and relays approval decisions.
pub struct SessionWire {
	sessions:  Arc<SessionRegistry>,
	bridges:   Mutex<FastHashMap<SessionId, Arc<SessionBridge>>>,
	limits:    BridgeLimits,
	redaction: Arc<ControlVisibility>,
	heartbeat: Duration,
	open_host: Option<std::sync::Arc<dyn OpenHost>>,
	/// Sessions already minted for a client's `idempotency_key`.
	///
	/// ADR 0039 journals the key on the entry a mutation creates and reads it
	/// back from the DOM, so no side table is needed. `Open{NewSession}` has no
	/// such entry: the session IS what it creates, and there is nothing to
	/// read back before it exists. A retried open would otherwise mint a
	/// second session and strand the first, so the mapping lives here.
	///
	/// The sweep makes one claim and no more: a successful keyed open removes
	/// every entry whose session the registry no longer knows, so no stale
	/// entry survives across it.
	///
	/// That is not a size bound. One entry exists per live keyed session, so
	/// N successful opens under N keys hold N entries, and retiring all of
	/// them without another successful keyed open leaves N stale entries in
	/// place. An open that fails before the insert (no host, or an id the
	/// host never registered) does not sweep at all. Growth is driven by how
	/// many distinct keys a client uses and how often it opens again, neither
	/// of which this map controls.
	///
	/// Nothing else retires an entry: the registry owns session lifetime and
	/// does not know this map exists, and a hook from it to here would make
	/// two owners of one fact. That is the trade: no coupling, and no bound
	/// stronger than the sentence above.
	///
	/// Async, because the guard is held across the host's `open_new` so that
	/// two concurrent retries of one key cannot both miss the map.
	opened:    tokio::sync::Mutex<FastHashMap<Str, SessionId>>,
}

/// Composes and registers a new session. `SessionWire` does not construct a
/// kernel.
#[tonic::async_trait]
pub trait OpenHost: Send + Sync + 'static {
	/// Registers the new kernel on the shared registry and returns its id.
	async fn open_new(
		&self,
		project_root: &std::path::Path,
	) -> Result<SessionId, SessionControlError>;
}

impl SessionWire {
	/// Builds an authority over a live registry.
	///
	/// `redaction` is the table applied to a caller that lacks
	/// [`ControlScope::ObserveHostLocal`].
	#[must_use]
	pub fn new(
		sessions: Arc<SessionRegistry>,
		limits: BridgeLimits,
		redaction: Arc<ControlVisibility>,
		heartbeat: Duration,
	) -> Self {
		Self {
			sessions,
			bridges: Mutex::default(),
			limits,
			redaction,
			heartbeat,
			open_host: None,
			opened: tokio::sync::Mutex::default(),
		}
	}

	/// Builds an authority with every bound read from `ctx`.
	///
	/// # Errors
	/// Returns the table error when `sv_control_host_local_props` holds an
	/// entry this build cannot parse.
	pub fn from_ctx(
		sessions: Arc<SessionRegistry>,
		ctx: &omp_con::Ctx,
	) -> Result<Self, crate::control_visibility::VisibilityTableError> {
		let heartbeat = Duration::from_millis(u64::from(SV_CONTROL_HEARTBEAT_MS.get(ctx)));
		Ok(Self::new(
			sessions,
			BridgeLimits::from_con(ctx),
			Arc::new(ControlVisibility::from_ctx(ctx)?),
			heartbeat,
		))
	}

	/// Installs the host `Open` of a new session calls.
	#[must_use]
	pub fn with_open_host(mut self, host: std::sync::Arc<dyn OpenHost>) -> Self {
		self.open_host = Some(host);
		self
	}

	/// The epoch of this session's bridge, or zero when none has started.
	fn epoch_of(&self, id: &SessionId) -> u64 {
		self
			.bridges
			.lock()
			.get(id)
			.map_or(0, |bridge| bridge.epoch().get())
	}

	/// Returns this session's bridge, starting one over a fresh kernel
	/// subscription when none is live.
	async fn bridge_for(
		&self,
		handle: &KernelHandle,
	) -> Result<Arc<SessionBridge>, SessionControlError> {
		{
			let mut bridges = self.bridges.lock();
			match bridges.get(&handle.id) {
				// A bridge whose kernel dropped its subscription is cached but
				// dead: every later attach would fault on a session that is
				// still live. Evict it and subscribe again.
				Some(bridge) if bridge.closed().is_some() => {
					bridges.remove(&handle.id);
				},
				Some(bridge) => return Ok(Arc::clone(bridge)),
				None => {},
			}
		}
		let subscription = subscribe(handle).await?;
		let bridge =
			Arc::new(SessionBridge::start(handle.id.clone(), subscription, self.limits.clone()));
		// Another attach may have started one while this task awaited the
		// kernel; the first insertion wins and the loser's bridge is dropped.
		Ok(Arc::clone(
			self
				.bridges
				.lock()
				.entry(handle.id.clone())
				.or_insert(bridge),
		))
	}

	/// The redaction policy this caller is served through, if any.
	fn policy_for(&self, context: &ControlContext) -> Option<Arc<ControlVisibility>> {
		(!context.scopes().contains(ControlScope::ObserveHostLocal))
			.then(|| Arc::clone(&self.redaction))
	}

	/// Serves session control on the owner-only socket under `data_dir`.
	///
	/// The `run` directory is created 0700 and the socket 0600, and a socket
	/// left by a dead host is replaced rather than refused. A socket a live
	/// host still answers is refused.
	///
	/// # Errors
	/// Returns [`SessionWireError`] when the socket cannot be owned, or when
	/// the server stops with a transport failure.
	#[cfg(unix)]
	pub async fn serve(self: Arc<Self>, data_dir: &Path) -> Result<(), SessionWireError> {
		use tonic::transport::Server;

		let socket = bind_owner_socket(data_dir).await?;
		let authority: Arc<dyn SessionControlAuthority> = self;
		let inner =
			pb::session_control_server::SessionControlServer::new(SessionControlRpc::new(authority))
				.max_decoding_message_size(CONTROL_MESSAGE_MAX_BYTES)
				.max_encoding_message_size(CONTROL_MESSAGE_MAX_BYTES);
		let service = tonic::service::interceptor::InterceptedService::new(inner, owner_identity);
		let incoming = omp_rpc::uds::listen(&socket.path)
			.await
			.map_err(|source| SessionWireError::Listen { path: socket.path.clone(), source })?;
		restrict_socket(&socket.path)?;
		tracing::info!(socket = %socket.path.display(), "session control listening");
		Server::builder()
			.add_service(service)
			.serve_with_incoming(incoming)
			.await
			.map_err(|source| SessionWireError::Serve { source })
	}
}

/// Establishes the caller's identity for a request on the owner socket.
///
/// The socket is the authenticator: its directory is 0700 and the socket 0600,
/// so only the owning OS user can have reached this point. The owner holds the
/// scopes ADR 0039 A4 grants this socket, written as an explicit set rather
/// than every variant: `admin` is "never grantable" and `approve_persist` is
/// "never granted" by default, so deriving from the enum would hand a later
/// variant authority nobody decided to give it. Adding a scope here is a
/// deliberate act, and `the_owner_socket_grants_only_its_decided_scopes` fails
/// until it is made.
#[cfg(unix)]
fn owner_identity(mut request: tonic::Request<()>) -> Result<tonic::Request<()>, Status> {
	request
		.extensions_mut()
		.insert(ControlContext::new(OWNER_PRINCIPAL, OWNER_SCOPES.iter().copied().collect()));
	Ok(request)
}

/// The scopes the owner socket grants, smallest set that serves every verb this
/// revision answers there. It is deliberately not `ControlScope::VARIANTS`.
#[cfg(unix)]
const OWNER_SCOPES: &[ControlScope] = &[
	ControlScope::Observe,
	ControlScope::ObserveHostLocal,
	ControlScope::Prompt,
	ControlScope::Interrupt,
	ControlScope::Approve,
	ControlScope::AnswerUi,
	ControlScope::Control,
];

/// Principal every caller on the owner socket speaks for.
#[cfg(unix)]
const OWNER_PRINCIPAL: &str = "owner";

/// The owner socket a session host binds under `data_dir`.
///
/// The client dials this path, so both sides read it from here.
#[must_use]
pub fn socket_path(data_dir: &Path) -> PathBuf {
	data_dir
		.join(omp_envd::exec_settings::OWNER_RUN_DIR)
		.join("session.sock")
}

/// An owner-only socket path this process has claimed.
#[cfg(unix)]
struct OwnerSocket {
	path: PathBuf,
}

/// Claims `<data_dir>/run/session.sock` for this process.
#[cfg(unix)]
async fn bind_owner_socket(data_dir: &Path) -> Result<OwnerSocket, SessionWireError> {
	use std::{fs, os::unix::fs::PermissionsExt as _};

	let run = data_dir.join("run");
	fs::create_dir_all(&run)
		.map_err(|source| SessionWireError::RunDirectory { path: run.clone(), source })?;
	fs::set_permissions(&run, fs::Permissions::from_mode(0o700))
		.map_err(|source| SessionWireError::RunDirectory { path: run.clone(), source })?;

	let path = socket_path(data_dir);
	if path.exists() {
		// A socket whose owner is gone refuses the connection; one a live host
		// still answers must not be stolen.
		if tokio::net::UnixStream::connect(&path).await.is_ok() {
			return Err(SessionWireError::AlreadyListening { path });
		}
		fs::remove_file(&path)
			.map_err(|source| SessionWireError::BindSocket { path: path.clone(), source })?;
	}
	// `uds::listen` binds and `restrict_socket` chmods immediately after, so
	// the socket exists briefly at the process umask. The 0700 directory above
	// is the defense during that window: no other user can traverse to it.
	Ok(OwnerSocket { path })
}

/// Restricts a bound socket to its owner.
#[cfg(unix)]
fn restrict_socket(path: &Path) -> Result<(), SessionWireError> {
	use std::{fs, os::unix::fs::PermissionsExt as _};

	fs::set_permissions(path, fs::Permissions::from_mode(0o600))
		.map_err(|source| SessionWireError::BindSocket { path: path.to_path_buf(), source })
}

/// Asks a live kernel for a DOM subscription within [`SUBSCRIBE_BUDGET`].
async fn subscribe(handle: &KernelHandle) -> Result<DomSubscription, SessionControlError> {
	// A session is held by its kernel inside a turn and by its owner between
	// turns, and only the holder can subscribe to the DOM. Ask both and take
	// whichever answers; the loser's subscription is dropped unused.
	let (reply, subscription) = flume::bounded(2);
	let mailbox = handle.up.send(Up::Subscribe(reply.clone())).is_ok();
	let idle = handle
		.idle_subscribe
		.as_ref()
		.is_some_and(|idle| idle.send(reply).is_ok());
	if !(mailbox || idle) {
		return Err(SessionControlError::SessionNotLive { session_id: handle.id.clone().into() });
	}
	match tokio::time::timeout(SUBSCRIBE_BUDGET, subscription.recv_async()).await {
		Ok(Ok(subscription)) => Ok(subscription),
		Ok(Err(_)) => {
			Err(SessionControlError::SessionNotLive { session_id: handle.id.clone().into() })
		},
		Err(_) => Err(SessionControlError::HostUnavailable),
	}
}

/// The kernel command a wire arm asks for, or the refusal of an arm this host
/// cannot run now.
///
/// `prompt` starts a turn, which nothing behind this wire can do, and it is
/// idle-only, so it is refused either way. Every other arm needs a running
/// turn to journal it.
fn submit_command(
	command: Option<pb::control_command::Command>,
	active: bool,
) -> Result<SubmitCommand, SessionControlError> {
	use pb::control_command::Command;
	match command.ok_or(SessionControlError::MissingCommand)? {
		Command::Prompt(_) if active => Err(SessionControlError::SessionBusy),
		Command::Prompt(_) => Err(SessionControlError::SessionIdle),
		_ if !active => Err(SessionControlError::SessionIdle),
		Command::Steer(pb::SteerCommand { text }) => Ok(SubmitCommand::Steer(Str::from(text))),
		Command::Queue(pb::QueueCommand { text }) => Ok(SubmitCommand::Queue(Str::from(text))),
		Command::Interrupt(_) => Ok(SubmitCommand::Turn(TurnControl::Interrupt)),
		Command::AbortTools(_) => Ok(SubmitCommand::Turn(TurnControl::AbortTools)),
		Command::Pause(pb::PauseCommand { pause }) => Ok(SubmitCommand::Pause(pause)),
		Command::Cancel(_) => Ok(SubmitCommand::Turn(TurnControl::Cancel)),
	}
}

/// Projects the kernel's receipt onto the wire. A replay keeps the original
/// entry: with `seq` zero and the key absent from the DOM, it is the one answer
/// that leads a client back to a submission whose first receipt it lost.
fn command_receipt(idempotency_key: String, receipt: SubmitReceipt) -> pb::CommandReceipt {
	let (accepted, seq) = match receipt {
		SubmitReceipt::Applied { seq, .. } => (true, seq),
		SubmitReceipt::Duplicate { .. } => (false, 0),
	};
	pb::CommandReceipt { idempotency_key, accepted, seq, entry_id: receipt.entry().to_string() }
}

/// Projects one live handle into its wire reference.
fn session_ref(handle: &KernelHandle, epoch: u64) -> pb::SessionRef {
	pb::SessionRef {
		session_id: handle.id.as_str().to_owned(),
		label: handle.name.as_str().to_owned(),
		is_live: true,
		epoch,
		project_root: handle.project_root.to_string_lossy().into_owned(),
	}
}

/// The resume cursor a request carries, if it carries one this bridge could
/// possibly serve.
fn resume_cursor(session: &SessionId, request: &pb::AttachRequest) -> Option<Cursor> {
	(request.resume_epoch != 0).then(|| Cursor {
		session: session.clone(),
		epoch:   crate::session_bridge::Epoch::from_wire(request.resume_epoch),
		seq:     crate::session_bridge::Seq::from_wire(request.resume_seq),
	})
}

/// The scopes a welcome frame reports back to the caller.
///
/// A grant is a ceiling the client is entitled to read back (ADR 0039 A4), so
/// this walks every `ControlScope` rather than a hand-kept list: a scope added
/// for a new verb is advertised by construction instead of being dropped here.
fn granted_scopes(context: &ControlContext) -> Vec<String> {
	ControlScope::VARIANTS
		.iter()
		.copied()
		.filter(|scope| context.scopes().contains(*scope))
		.map(|scope| <&'static str>::from(scope).to_owned())
		.collect()
}

/// Splits one snapshot into ordered chunks, the last marked final.
///
/// An empty snapshot still produces one final chunk, so a client always sees
/// the boundary it folds on.
fn snapshot_frames(epoch: u64, seq: u64, snapshot: &[u8]) -> Vec<pb::AttachFrame> {
	let mut chunks = snapshot.chunks(SNAPSHOT_CHUNK_BYTES).peekable();
	let mut frames = Vec::new();
	let mut index = 0_u32;
	while let Some(chunk) = chunks.next() {
		frames.push(frame(pb::attach_frame::Frame::SnapshotChunk(pb::SnapshotChunk {
			epoch,
			seq,
			index,
			bytes: bytes::Bytes::copy_from_slice(chunk),
			r#final: chunks.peek().is_none(),
		})));
		index = index.saturating_add(1);
	}
	if frames.is_empty() {
		frames.push(frame(pb::attach_frame::Frame::SnapshotChunk(pb::SnapshotChunk {
			epoch,
			seq,
			index: 0,
			bytes: bytes::Bytes::new(),
			r#final: true,
		})));
	}
	frames
}

const fn frame(body: pb::attach_frame::Frame) -> pb::AttachFrame {
	pb::AttachFrame { frame: Some(body) }
}

/// Renders a closure as the stream's terminal status.
///
/// Only [`Closure::Detached`] ends a stream successfully. Every other closure
/// truncated the stream mid-session, so the client must learn that its cursor
/// outlived what this host can serve.
fn closure_status(closure: Closure) -> Option<Status> {
	match closure {
		Closure::Detached => None,
		Closure::SubscriptionLost => Some(Status::aborted(
			"the host dropped this session's kernel subscription; the stream is truncated",
		)),
		Closure::Replica | Closure::Encode | Closure::Panicked => {
			Some(Status::internal("the session bridge failed; the stream is truncated"))
		},
	}
}

/// Pumps one subscriber into attach frames until the bridge closes.
fn attach_stream(
	mut subscriber: Subscriber,
	bridge: Arc<SessionBridge>,
	policy: Option<Arc<ControlVisibility>>,
	label: Str,
	context: ControlContext,
	heartbeat: Duration,
	opening: Option<pb::WelcomeFrame>,
) -> RpcStream<pb::AttachFrame> {
	let scopes = granted_scopes(&context);
	Box::pin(async_stream::stream! {
		// The synthesized welcome is emitted lazily: a cursor the bridge
		// refuses is answered with a resync and a welcome of its own, and the
		// client must not see two headers for one attachment.
		let mut opening = opening;
		let mut idle = tokio::time::interval(heartbeat);
		idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
		idle.tick().await;
		let mut pending: std::collections::VecDeque<pb::AttachFrame> =
			std::collections::VecDeque::new();
		loop {
			if let Some(next) = pending.pop_front() {
				yield Ok(next);
				continue;
			}
			// The policy reference never crosses an await: polling here and
			// awaiting in `idle` is what keeps this stream `Send`.
			let polled = {
				let policy = policy.as_deref().map(|policy| policy as &dyn PropPolicy);
				subscriber.try_next(policy)
			};
			match polled {
				Polled::Ready(Delivery::Welcome { cursor, snapshot }) => {
					opening = None;
					let epoch = cursor.epoch.get();
					let seq = cursor.seq.get();
					yield Ok(frame(pb::attach_frame::Frame::Welcome(pb::WelcomeFrame {
						epoch,
						head_seq: seq,
						label: label.as_str().to_owned(),
						granted_scopes: scopes.clone(),
					})));
					pending.extend(snapshot_frames(epoch, seq, snapshot.as_bytes()));
				},
				Polled::Ready(Delivery::Event { cursor, bytes }) => {
					if let Some(welcome) = opening.take() {
						yield Ok(frame(pb::attach_frame::Frame::Welcome(welcome)));
					}
					yield Ok(frame(pb::attach_frame::Frame::Event(pb::EventFrame {
						epoch: cursor.epoch.get(),
						seq:   cursor.seq.get(),
						bytes,
					})));
				},
				Polled::Ready(Delivery::Resync { reason }) => {
					opening = None;
					yield Ok(frame(pb::attach_frame::Frame::Resync(pb::ResyncFrame {
						reason: reason.to_string(),
					})));
				},
				Polled::Closed(closure) => {
					if let Some(status) = closure_status(closure) {
						yield Err(status);
					}
					return;
				},
				Polled::Empty => {
					tokio::select! {
						live = subscriber.idle() => if !live {
							// The wake channel closed; the next poll reports
							// the closure that explains why.
							continue;
						},
						_ = idle.tick() => {
							if let Some(welcome) = opening.take() {
								yield Ok(frame(pb::attach_frame::Frame::Welcome(welcome)));
							}
							yield Ok(frame(pb::attach_frame::Frame::Heartbeat(
								pb::HeartbeatFrame { head_seq: bridge.head().get() },
							)));
						},
					}
				},
			}
		}
	})
}

/// The provisional encoding of [`pb::UiAnswer::answer`]: a JSON object whose
/// `answers` field holds one [`Selection`] per answered question, or the
/// string `cancelled` when the caller dismisses the dialog.
///
/// ADR 0039 R2 leaves this encoding to the owner. The named alternatives are a
/// proto `oneof`, a typed sub-message, or this JSON. Only this type reads the
/// bytes, so settling the choice changes nothing outside it.
#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum ProvisionalUiAnswer {
	/// Selections in question order.
	Answers(Vec<Selection>),
	/// The caller dismissed the dialog, as the owner's terminal does on Esc.
	Cancelled,
}

impl ProvisionalUiAnswer {
	/// Decodes one answer payload; an empty one is malformed like any other.
	fn decode(bytes: &[u8]) -> Result<AskReply, serde_json::Error> {
		serde_json::from_slice::<Self>(bytes).map(|answer| match answer {
			Self::Answers(selections) => AskReply::Answers(selections),
			Self::Cancelled => AskReply::Cancelled,
		})
	}

	/// Encodes `reply` the way [`Self::decode`] reads it, so no test spells
	/// the byte shape.
	#[cfg(test)]
	fn encode(reply: AskReply) -> Vec<u8> {
		let answer = match reply {
			AskReply::Answers(selections) => Self::Answers(selections),
			AskReply::Cancelled => Self::Cancelled,
		};
		serde_json::to_vec(&answer).expect("a reply encodes")
	}
}

#[tonic::async_trait]
impl SessionControlAuthority for SessionWire {
	async fn list(
		&self,
		_context: ControlContext,
		request: pb::ListSessionsRequest,
	) -> Result<pb::SessionList, SessionControlError> {
		let root = request.project_root.trim();
		let mut sessions = self
			.sessions
			.list()
			.into_iter()
			.filter(|handle| root.is_empty() || handle.project_root.as_os_str() == root)
			.map(|handle| {
				let epoch = self.epoch_of(&handle.id);
				session_ref(&handle, epoch)
			})
			.collect::<Vec<_>>();
		// The registry is a hash map, so its iteration order is arbitrary. A
		// session id is a ULID, whose lexical order is its mint order, so
		// sorting descending is most-recent first as the wire promises.
		sessions.sort_unstable_by(|left, right| right.session_id.cmp(&left.session_id));
		Ok(pb::SessionList { sessions })
	}

	async fn attach(
		&self,
		context: ControlContext,
		request: pb::AttachRequest,
	) -> Result<RpcStream<pb::AttachFrame>, SessionControlError> {
		let id = SessionId::from_ref(request.session_id.as_str());
		let handle = self
			.sessions
			.lookup(id)
			.ok_or_else(|| SessionControlError::UnknownSession {
				session_id: Str::new(request.session_id.as_str()),
			})?;
		let bridge = self.bridge_for(&handle).await?;
		let cursor = resume_cursor(&handle.id, &request);
		let subscriber = bridge.subscribe(cursor.as_ref());
		// A served cursor replays events and nothing else, but the proto makes
		// the welcome the first frame of every attachment: it is where a client
		// learns the session header and its granted scopes. Synthesize it here
		// rather than make the bridge resend a snapshot the client already has.
		let opening = cursor.is_some().then(|| pb::WelcomeFrame {
			epoch:          bridge.epoch().get(),
			head_seq:       bridge.head().get(),
			label:          handle.name.as_str().to_owned(),
			granted_scopes: granted_scopes(&context),
		});
		Ok(attach_stream(
			subscriber,
			Arc::clone(&bridge),
			self.policy_for(&context),
			handle.name.clone(),
			context,
			self.heartbeat,
			opening,
		))
	}

	async fn approve(
		&self,
		context: ControlContext,
		request: pb::ApproveRequest,
		lifetime: ApprovalScope,
		key: IdempotencyKey,
	) -> Result<pb::CommandReceipt, SessionControlError> {
		// Checked here as well, as `open_session` checks `control`: the
		// authority is public, so a projection other than `SessionControlRpc`
		// can reach it without running that gate.
		context.require_approve(&lifetime)?;
		let handle = self
			.sessions
			.lookup(SessionId::from_ref(request.session_id.as_str()))
			.ok_or_else(|| SessionControlError::UnknownSession {
				session_id: Str::new(request.session_id.as_str()),
			})?;
		if let Some(expected) = request.expected_epoch {
			let actual = self.epoch_of(&handle.id);
			if expected != actual {
				return Err(SessionControlError::EpochMismatch { expected, actual });
			}
		}
		let ticket_id = Str::new(request.ticket_id.as_str());
		let reason = (!request.reason.is_empty()).then(|| Str::new(request.reason.as_str()));
		let decision = ApprovalDecision::external(
			request.approved,
			lifetime,
			context.principal().clone(),
			reason,
		);
		let (reply, outcome) = flume::bounded(1);
		handle
			.up
			.send(Up::Approve {
				id: ticket_id.clone(),
				decision,
				delivery: ApprovalDelivery::Remote { key, reply },
			})
			.map_err(|_| SessionControlError::SessionNotLive {
				session_id: handle.id.clone().into(),
			})?;
		// Giving up drops `outcome`, which cancels a message the kernel has
		// not observed yet. One it has observed may still commit, and a kernel
		// that drops the message unanswered may have stopped mid-commit, so
		// neither case can claim the decision was not applied.
		let outcome = match tokio::time::timeout(APPROVE_BUDGET, outcome.recv_async()).await {
			Ok(Ok(outcome)) => outcome?,
			Ok(Err(_)) | Err(_) => return Err(SessionControlError::MutationOutcomeUnknown),
		};
		let (accepted, seq, entry) = match outcome {
			ApprovalOutcome::Applied { entry, seq } => (true, seq, entry),
			ApprovalOutcome::Duplicate { entry } => (false, 0, entry),
			ApprovalOutcome::NotPending => {
				return Err(SessionControlError::ApprovalNotPending { ticket_id });
			},
		};
		Ok(pb::CommandReceipt {
			idempotency_key: request.idempotency_key,
			accepted,
			seq,
			entry_id: entry.to_string(),
		})
	}

	async fn open_session(
		&self,
		context: ControlContext,
		request: pb::OpenSessionRequest,
	) -> Result<pb::SessionRef, SessionControlError> {
		// The authority is public, so a projection other than
		// `SessionControlRpc` can reach this directly. Minting a session is a
		// mutation (ADR 0039 A4 grants `Open` to `control`), so the grant is
		// checked here too rather than trusting every future caller to have
		// run its own gate.
		if !context.scopes().contains(ControlScope::Control) {
			return Err(SessionControlError::MissingScope { scope: ControlScope::Control });
		}
		let opens_new = matches!(request.kind, Some(pb::open_session_request::Kind::NewSession(_)));
		if !opens_new {
			let id = SessionId::from_ref(request.session_id.as_str());
			return if self.sessions.lookup(id).is_none() {
				Err(SessionControlError::UnknownSession {
					session_id: Str::new(request.session_id.as_str()),
				})
			} else {
				Err(SessionControlError::HostUnavailable)
			};
		}
		// A retry carries the key its first attempt used (ADR 0039: every
		// mutation carries one). Answering with the session that key already
		// minted is what makes `Open` exactly-once as observed; minting a
		// second one would strand the first, which stays live and attached to
		// nothing the client knows about.
		//
		// The guard is held across the mint, so two concurrent retries of one
		// key cannot both miss the map and both open. It is an async mutex
		// because a blocking one must never be held across an await. Opens
		// compose a kernel and are rare, so serializing them costs nothing
		// that matters. An absent key cannot be matched to anything, so it
		// skips the gate entirely rather than queueing behind keyed opens.
		let key = Str::new(request.idempotency_key.as_str());
		let mut minted = if key.is_empty() {
			None
		} else {
			Some(self.opened.lock().await)
		};
		if let Some(seen) = minted.as_ref()
			&& let Some(id) = seen.get(&key)
			&& let Some(handle) = self.sessions.lookup(id)
		{
			return Ok(session_ref(&handle, self.epoch_of(&handle.id)));
		}
		let host = self
			.open_host
			.as_ref()
			.ok_or(SessionControlError::HostUnavailable)?;
		let id = host
			.open_new(std::path::Path::new(request.project_root.as_str()))
			.await?;
		let handle =
			self
				.sessions
				.lookup(&id)
				.ok_or_else(|| SessionControlError::UnknownSession {
					session_id: Str::new(id.as_str()),
				})?;
		// Recorded only now: a host that answered an id it never registered
		// has not opened anything, and a key pointing at one would refuse
		// every later retry instead of opening.
		if let Some(seen) = minted.as_mut() {
			// Swept here rather than on retirement, because the registry owns
			// lifetime and knows nothing of this map. A key whose session has
			// gone is simply stale. This removes every stale entry, so none
			// survives a successful keyed open. It is not a size bound and
			// it is not prompt: an entry lives until some later keyed open
			// gets this far.
			seen.retain(|_, minted| self.sessions.lookup(minted).is_some());
			seen.insert(key, id);
		}
		Ok(session_ref(&handle, self.epoch_of(&handle.id)))
	}

	async fn answer_ui(
		&self,
		context: ControlContext,
		request: pb::UiAnswer,
	) -> Result<pb::CommandReceipt, SessionControlError> {
		// Checked here as well as at the projection, for the reason
		// `open_session` gives: the authority is public.
		if !context.scopes().contains(ControlScope::AnswerUi) {
			return Err(SessionControlError::MissingScope { scope: ControlScope::AnswerUi });
		}
		if request.request_id.is_empty() {
			return Err(SessionControlError::InvalidUiRequestId);
		}
		let request_id = Str::new(request.request_id.as_str());
		let reply = ProvisionalUiAnswer::decode(&request.answer).map_err(|source| {
			SessionControlError::InvalidUiAnswer { request_id: request_id.clone(), source }
		})?;
		let handle = self
			.sessions
			.lookup(SessionId::from_ref(request.session_id.as_str()))
			.ok_or_else(|| SessionControlError::UnknownSession {
				session_id: Str::new(request.session_id.as_str()),
			})?;
		if let Some(expected) = request.expected_epoch {
			let actual = self.epoch_of(&handle.id);
			if expected != actual {
				return Err(SessionControlError::EpochMismatch { expected, actual });
			}
		}
		let route = handle
			.ask
			.as_ref()
			.ok_or_else(|| SessionControlError::NoUiRoute { session_id: handle.id.clone().into() })?;
		// The route hands the reply to the waiting request and returns: it
		// neither waits on the kernel nor touches the session.
		if !route.answer(request_id.as_str(), AnswerOrigin::OwnerSocket, reply) {
			return Err(SessionControlError::UiRequestNotWaiting { request_id });
		}
		Ok(pb::CommandReceipt {
			idempotency_key: request.idempotency_key,
			accepted: true,
			..pb::CommandReceipt::default()
		})
	}

	async fn submit(
		&self,
		context: ControlContext,
		request: pb::ControlCommand,
	) -> Result<pb::CommandReceipt, SessionControlError> {
		// Checked here as well as in the projection, because the authority is
		// public, and before the registry: a caller without the arm's scope
		// cannot tell a live session from an absent one.
		context.require_submit(&request)?;
		let key = IdempotencyKey::parse(&request.idempotency_key)
			.map_err(|source| SessionControlError::Mutation { source: source.into() })?;
		let handle = self
			.sessions
			.lookup(SessionId::from_ref(request.session_id.as_str()))
			.ok_or_else(|| SessionControlError::UnknownSession {
				session_id: Str::new(request.session_id.as_str()),
			})?;
		if let Some(expected) = request.expected_epoch {
			let actual = self.epoch_of(&handle.id);
			if expected != actual {
				return Err(SessionControlError::EpochMismatch { expected, actual });
			}
		}
		// A fast path, not a guarantee: the turn can end between this load and
		// its next mailbox drain, which the bounded wait below covers.
		let active = handle.turn_activity.load(Ordering::Acquire);
		let command = submit_command(request.command, active)?;
		let (reply, answer) = flume::bounded(1);
		handle
			.up
			.send(Up::Submit { command, author: context.principal().clone(), key, reply })
			.map_err(|_| SessionControlError::SessionNotLive {
				session_id: handle.id.clone().into(),
			})?;
		match tokio::time::timeout(SUBMIT_BUDGET, answer.recv_async()).await {
			Ok(Ok(Ok(receipt))) => Ok(command_receipt(request.idempotency_key, receipt)),
			Ok(Ok(Err(omp_session::SessionError::NoActiveTurn))) => {
				Err(SessionControlError::SessionIdle)
			},
			Ok(Ok(Err(source))) => Err(SessionControlError::Mutation { source }),
			// Unanswered in time, or dropped unanswered: the kernel may already
			// have journaled the command, and that write has no time bound.
			Ok(Err(_)) | Err(_) => Err(SessionControlError::MutationOutcomeUnknown),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use omp_core::Str;
	use omp_dom::{Dom, KnownTag, NodeSpec, Op, PropId, Txn, Value};
	use omp_journal::EntryId;
	use omp_serve::session::ScopeSet;
	use parking_lot::RwLock;

	use super::*;
	use crate::sessions::IrcRelayPolicy;

	/// A kernel that answers `Up::Subscribe` from a DOM the test drives.
	struct FakeKernel {
		dom:    Dom,
		drain:  flume::Receiver<omp_dom::Event>,
		to:     Arc<parking_lot::Mutex<Vec<flume::Sender<omp_dom::Event>>>>,
		_serve: tokio::task::JoinHandle<()>,
	}

	/// Registers one session whose kernel answers subscriptions, and returns
	/// the producer side.
	fn registered(
		sessions: &SessionRegistry,
		id: &'static str,
		root: &'static str,
	) -> (FakeKernel, Arc<RwLock<omp_dom::Snapshot>>) {
		let mut dom = Dom::new();
		let body = dom.body();
		dom.apply(&Txn {
			cause: EntryId::default(),
			label: None,
			ops:   vec![Op::Ins { parent: body, after: None, node: NodeSpec::new(KnownTag::Turn) }],
		})
		.expect("a turn inserts under the body");
		let turn = dom.children(body).last().copied().expect("the seeded turn");
		dom.apply(&Txn {
			cause: EntryId::default(),
			label: None,
			ops:   vec![Op::Ins {
				parent: turn,
				after:  None,
				node:   NodeSpec::new(KnownTag::Assistant)
					.with_prop(PropId::Provider, Value::Str(Str::new_static("secret-provider")))
					.with_prop(PropId::Text, Value::Str(Str::new_static("visible"))),
			}],
		})
		.expect("an assistant inserts under the turn");
		let (snapshot, drain) = dom.subscribe();
		let (up, mailbox) = flume::unbounded();
		let to: Arc<parking_lot::Mutex<Vec<flume::Sender<omp_dom::Event>>>> =
			Arc::new(parking_lot::Mutex::new(Vec::new()));
		let fanout = Arc::clone(&to);
		let seeded = snapshot.clone();
		// One channel per subscription, as a real kernel hands out: dropping
		// the senders is how a test makes a bridge lose its subscription.
		let serve = tokio::spawn(async move {
			while let Ok(message) = mailbox.recv_async().await {
				if let Up::Subscribe(reply) = message {
					let (sender, events) = flume::unbounded();
					fanout.lock().push(sender);
					let _ = reply.send((seeded.clone(), events));
				}
			}
		});
		let detached = Arc::new(RwLock::new(snapshot));
		sessions.register(Str::new(id), KernelHandle {
			id: SessionId::new(id),
			name: Str::new(id),
			up,
			snapshot: Arc::clone(&detached),
			topology: omp_agent::SessionTopology::main(Str::new(id)),
			relay: IrcRelayPolicy::default(),
			autoreply: None,
			idle_subscribe: None,
			ask: None,
			turn_activity: Arc::default(),
			project_root: Arc::from(Path::new(root)),
		});
		(FakeKernel { dom, drain, to, _serve: serve }, detached)
	}

	impl FakeKernel {
		/// Publishes an edit to every attached bridge.
		fn publish(&mut self, text: &'static str) {
			let body = self.dom.body();
			let turn = self
				.dom
				.children(body)
				.last()
				.copied()
				.expect("the seeded turn");
			self
				.dom
				.apply(&Txn {
					cause: EntryId::default(),
					label: None,
					ops:   vec![Op::Ins {
						parent: turn,
						after:  None,
						node:   NodeSpec::new(KnownTag::User)
							.with_prop(PropId::Text, Value::Str(Str::new(text))),
					}],
				})
				.expect("edit applies");
			for event in self.drain.try_iter() {
				for sender in self.to.lock().iter() {
					let _ = sender.send(event.clone());
				}
			}
		}

		/// Drops every subscription this kernel has handed out.
		fn drop_subscribers(&self) {
			self.to.lock().clear();
		}
	}

	fn wire(sessions: Arc<SessionRegistry>) -> Arc<SessionWire> {
		Arc::new(SessionWire::new(
			sessions,
			BridgeLimits::default(),
			Arc::new(
				ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
			),
			Duration::from_secs(60),
		))
	}

	fn observer() -> ControlContext {
		ControlContext::new("owner", ScopeSet::from_iter([ControlScope::Observe]))
	}

	/// The grant a caller on the owner socket actually arrives with. It mirrors
	/// `OWNER_SCOPES`, which `the_owner_socket_grants_only_its_decided_scopes`
	/// pins against the real interceptor: a helper that withheld `Control`
	/// would make every verb below look reachable without it.
	fn owner() -> ControlContext {
		ControlContext::new(
			"owner",
			ScopeSet::from_iter([
				ControlScope::Observe,
				ControlScope::ObserveHostLocal,
				ControlScope::Prompt,
				ControlScope::Interrupt,
				ControlScope::Approve,
				ControlScope::AnswerUi,
				ControlScope::Control,
			]),
		)
	}

	/// Drains the frames already queued on an attachment.
	async fn ready(stream: &mut RpcStream<pb::AttachFrame>) -> Vec<pb::attach_frame::Frame> {
		use futures::StreamExt as _;

		let mut out = Vec::new();
		while let Ok(Some(frame)) =
			tokio::time::timeout(Duration::from_millis(250), stream.next()).await
		{
			out.push(
				frame
					.expect("the stream does not fault")
					.frame
					.expect("a frame body"),
			);
		}
		out
	}

	/// The heartbeat carries the bridge's head, which is what lets an idle
	/// client tell "current" from "hung".
	#[tokio::test]
	async fn a_heartbeat_reports_the_bridge_head() {
		use futures::StreamExt as _;

		let sessions = Arc::new(SessionRegistry::new());
		let (mut kernel, _) = registered(&sessions, "live", "/workspace/live");
		let wire = Arc::new(SessionWire::new(
			Arc::clone(&sessions),
			BridgeLimits::default(),
			Arc::new(
				ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
			),
			Duration::from_millis(50),
		));

		let mut stream = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.expect("attaching succeeds");
		kernel.publish("one more");

		// A 50 ms heartbeat never lets the stream fall idle, so read a bounded
		// prefix rather than draining it.
		let mut head = None;
		let mut heartbeat = None;
		for _ in 0..24 {
			let next = tokio::time::timeout(Duration::from_millis(500), stream.next())
				.await
				.expect("the stream produces a frame")
				.expect("the stream does not end")
				.expect("the stream does not fault")
				.frame
				.expect("a frame body");
			match next {
				pb::attach_frame::Frame::Event(event) => head = Some(event.seq),
				pb::attach_frame::Frame::Heartbeat(beat) if head.is_some() => {
					heartbeat = Some(beat.head_seq);
					break;
				},
				_ => {},
			}
		}
		assert_eq!(
			heartbeat.expect("an idle stream heartbeats"),
			head.expect("the published edit arrives"),
			"the heartbeat carries the bridge head"
		);
	}

	/// A cursor the bridge can serve replays events, and the proto still makes
	/// the welcome the first frame of the attachment.
	#[tokio::test]
	async fn a_served_cursor_still_opens_with_a_welcome() {
		let sessions = Arc::new(SessionRegistry::new());
		let (mut kernel, _) = registered(&sessions, "live", "/workspace/live");
		let wire = wire(Arc::clone(&sessions));

		let mut first = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.expect("attaching succeeds");
		let opening = ready(&mut first).await;
		let (epoch, head) = opening
			.iter()
			.find_map(|frame| match frame {
				pb::attach_frame::Frame::Welcome(welcome) => Some((welcome.epoch, welcome.head_seq)),
				_ => None,
			})
			.expect("the first attachment opens with a welcome");
		drop(first);
		kernel.publish("after the detach");

		let mut resumed = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				resume_epoch: epoch,
				resume_seq: head,
				..pb::AttachRequest::default()
			})
			.await
			.expect("attaching succeeds");
		let frames = ready(&mut resumed).await;
		assert!(
			matches!(frames.first(), Some(pb::attach_frame::Frame::Welcome(_))),
			"a served cursor opens with a welcome, got {frames:?}"
		);
		assert!(
			frames
				.iter()
				.any(|frame| matches!(frame, pb::attach_frame::Frame::Event(_))),
			"the replayed event follows it, got {frames:?}"
		);
		assert_eq!(
			frames
				.iter()
				.filter(|frame| matches!(frame, pb::attach_frame::Frame::Welcome(_)))
				.count(),
			1,
			"one header per attachment, got {frames:?}"
		);
		assert!(
			!frames
				.iter()
				.any(|frame| matches!(frame, pb::attach_frame::Frame::SnapshotChunk(_))),
			"a served cursor resends no snapshot, got {frames:?}"
		);
	}

	/// A grant is a ceiling the client is entitled to read back (ADR 0039 A4).
	/// The welcome used to list the two read scopes and nothing else, so a
	/// caller holding `control` was told it held less than it did. A fresh
	/// attach and a resumed one build their welcome apart, so both must report
	/// the grant exactly.
	#[tokio::test]
	async fn the_welcome_frame_reports_control_exactly_when_it_is_held() {
		let sessions = Arc::new(SessionRegistry::new());
		let (mut kernel, _) = registered(&sessions, "live", "/workspace/live");
		let wire = wire(Arc::clone(&sessions));

		let welcome_for = async |held: ScopeSet, resume: (u64, u64)| {
			let mut stream = wire
				.attach(ControlContext::new("device", held), pb::AttachRequest {
					session_id: "live".to_owned(),
					resume_epoch: resume.0,
					resume_seq: resume.1,
					..pb::AttachRequest::default()
				})
				.await
				.expect("attaching succeeds");
			let welcome = ready(&mut stream)
				.await
				.into_iter()
				.find_map(|frame| match frame {
					pb::attach_frame::Frame::Welcome(welcome) => Some(welcome),
					_ => None,
				})
				.expect("an attachment opens with a welcome");
			let mut names = welcome.granted_scopes.clone();
			names.sort();
			(welcome, names)
		};

		let controlling = owner().scopes();
		let observing = ScopeSet::from_iter([ControlScope::Observe]);

		let (opened, controller_names) = welcome_for(controlling, (0, 0)).await;
		assert_eq!(
			controller_names,
			[
				"answer_ui",
				"approve",
				"control",
				"interrupt",
				"observe",
				"observe_host_local",
				"prompt"
			],
			"a fresh attach lists the owner grant"
		);
		let (_, observer_names) = welcome_for(observing, (0, 0)).await;
		assert_eq!(observer_names, ["observe"], "a fresh attach does not list it");

		kernel.publish("after the detach");
		let cursor = (opened.epoch, opened.head_seq);
		let (_, controller_names) = welcome_for(controlling, cursor).await;
		assert_eq!(
			controller_names,
			[
				"answer_ui",
				"approve",
				"control",
				"interrupt",
				"observe",
				"observe_host_local",
				"prompt"
			],
			"a resumed attach lists the owner grant"
		);
		let (_, observer_names) = welcome_for(observing, cursor).await;
		assert_eq!(observer_names, ["observe"], "a resumed attach does not list it");
	}

	/// A bridge that lost its subscription is dead; caching it would kill
	/// every later attach to a session that is still live.
	#[tokio::test]
	async fn a_closed_bridge_is_evicted_rather_than_reused() {
		let sessions = Arc::new(SessionRegistry::new());
		let (kernel, _) = registered(&sessions, "live", "/workspace/live");
		let wire = wire(Arc::clone(&sessions));
		let request =
			|| pb::AttachRequest { session_id: "live".to_owned(), ..pb::AttachRequest::default() };

		let mut first = wire
			.attach(owner(), request())
			.await
			.expect("attaching succeeds");
		assert!(!ready(&mut first).await.is_empty(), "the first attachment is served");
		// Hold the Arc, do not record its address: once the evicted bridge is
		// dropped the allocator is free to hand the same address back, and the
		// identity check below would then compare two different bridges equal.
		let cached = {
			let bridges = wire.bridges.lock();
			Arc::clone(
				bridges
					.get(&SessionId::new("live"))
					.expect("the bridge is cached"),
			)
		};

		let mut second = wire
			.attach(owner(), request())
			.await
			.expect("attaching succeeds");
		assert!(!ready(&mut second).await.is_empty(), "the second attachment is served");
		assert!(
			Arc::ptr_eq(&cached, &{
				let bridges = wire.bridges.lock();
				Arc::clone(
					bridges
						.get(&SessionId::new("live"))
						.expect("the bridge is cached"),
				)
			}),
			"a live bridge is shared, not rebuilt"
		);

		drop(first);
		drop(second);
		kernel.drop_subscribers();
		let closed = tokio::time::timeout(Duration::from_secs(5), async {
			loop {
				let bridge = {
					let bridges = wire.bridges.lock();
					Arc::clone(
						bridges
							.get(&SessionId::new("live"))
							.expect("the bridge is cached"),
					)
				};
				if bridge.closed().is_some() {
					return;
				}
				tokio::time::sleep(Duration::from_millis(10)).await;
			}
		})
		.await;
		assert!(closed.is_ok(), "the bridge notices its lost subscription");

		let mut third = wire
			.attach(owner(), request())
			.await
			.expect("attaching succeeds");
		let frames = ready(&mut third).await;
		assert!(
			matches!(frames.first(), Some(pb::attach_frame::Frame::Welcome(_))),
			"the session is still live, so a fresh bridge serves it, got {frames:?}"
		);
		assert!(
			!Arc::ptr_eq(&cached, &{
				let bridges = wire.bridges.lock();
				Arc::clone(
					bridges
						.get(&SessionId::new("live"))
						.expect("the bridge is cached"),
				)
			}),
			"the dead bridge was evicted"
		);
		assert!(cached.closed().is_some(), "the evicted bridge is the dead one");
	}

	#[tokio::test]
	async fn list_filters_by_project_root_and_fills_every_reference() {
		let sessions = Arc::new(SessionRegistry::new());
		let (_here, _) = registered(&sessions, "here", "/workspace/here");
		let (_elsewhere, _) = registered(&sessions, "elsewhere", "/workspace/elsewhere");
		let wire = wire(Arc::clone(&sessions));

		let all = wire
			.list(owner(), pb::ListSessionsRequest::default())
			.await
			.expect("listing succeeds");
		assert_eq!(all.sessions.len(), 2);

		let scoped = wire
			.list(owner(), pb::ListSessionsRequest { project_root: "/workspace/here".to_owned() })
			.await
			.expect("listing succeeds");
		let [only] = scoped.sessions.as_slice() else {
			panic!("one session lives under that root, got {scoped:?}");
		};
		assert_eq!(only.session_id, "here");
		assert_eq!(only.label, "here");
		assert_eq!(only.project_root, "/workspace/here");
		assert!(only.is_live);
		assert_eq!(only.epoch, 0, "no bridge has started for it yet");
	}

	#[tokio::test]
	async fn attach_emits_a_welcome_then_a_final_snapshot_chunk_then_events() {
		let sessions = Arc::new(SessionRegistry::new());
		let (mut kernel, _) = registered(&sessions, "live", "/workspace");
		let wire = wire(Arc::clone(&sessions));

		let mut stream = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.expect("attach succeeds");

		let opening = ready(&mut stream).await;
		let [pb::attach_frame::Frame::Welcome(welcome), rest @ ..] = opening.as_slice() else {
			panic!("an attachment opens with a welcome, got {opening:?}");
		};
		assert_eq!(welcome.label, "live");
		assert!(welcome.epoch != 0, "a started bridge has an epoch");
		let chunks = rest
			.iter()
			.map(|frame| match frame {
				pb::attach_frame::Frame::SnapshotChunk(chunk) => chunk,
				other => panic!("the welcome is followed by snapshot chunks, got {other:?}"),
			})
			.collect::<Vec<_>>();
		assert!(!chunks.is_empty(), "a snapshot always produces at least one chunk");
		assert!(chunks.last().expect("a chunk").r#final, "the last chunk is marked final");
		assert!(
			chunks.iter().rev().skip(1).all(|chunk| !chunk.r#final),
			"only the last chunk is final",
		);
		assert!(
			chunks
				.iter()
				.all(|chunk| chunk.bytes.len() <= SNAPSHOT_CHUNK_BYTES),
			"no chunk exceeds the frame bound",
		);

		kernel.publish("after the snapshot");
		let live = ready(&mut stream).await;
		let [pb::attach_frame::Frame::Event(event)] = live.as_slice() else {
			panic!("a published edit arrives as one event, got {live:?}");
		};
		assert_eq!(event.epoch, welcome.epoch);
		assert!(event.seq > welcome.head_seq, "an event advances the cursor");
	}

	#[tokio::test]
	async fn an_observer_without_host_local_scope_sees_provider_metadata_blanked() {
		let sessions = Arc::new(SessionRegistry::new());
		let (_kernel, _) = registered(&sessions, "live", "/workspace");
		let wire = wire(Arc::clone(&sessions));

		let snapshot_of = async |context: ControlContext| {
			let mut stream = wire
				.attach(context, pb::AttachRequest {
					session_id: "live".to_owned(),
					..pb::AttachRequest::default()
				})
				.await
				.expect("attach succeeds");
			let frames = ready(&mut stream).await;
			frames
				.into_iter()
				.filter_map(|frame| match frame {
					pb::attach_frame::Frame::SnapshotChunk(chunk) => Some(chunk.bytes),
					_ => None,
				})
				.fold(Vec::new(), |mut all, chunk| {
					all.extend_from_slice(&chunk);
					all
				})
		};

		let unredacted = String::from_utf8(snapshot_of(owner()).await).expect("utf-8 snapshot");
		assert!(
			unredacted.contains("secret-provider"),
			"a caller holding observe_host_local sees provider metadata",
		);

		let redacted = String::from_utf8(snapshot_of(observer()).await).expect("utf-8 snapshot");
		assert!(
			!redacted.contains("secret-provider"),
			"a caller without observe_host_local does not, got {redacted}",
		);
		assert!(redacted.contains("visible"), "redaction blanks the property, not the node");
	}

	#[tokio::test]
	async fn a_stale_cursor_resyncs_before_its_fresh_snapshot() {
		let sessions = Arc::new(SessionRegistry::new());
		let (_kernel, _) = registered(&sessions, "live", "/workspace");
		let wire = wire(Arc::clone(&sessions));

		let mut stream = wire
			.attach(owner(), pb::AttachRequest {
				session_id:   "live".to_owned(),
				resume_epoch: 1,
				resume_seq:   9_999,
			})
			.await
			.expect("attach succeeds");

		let frames = ready(&mut stream).await;
		let [pb::attach_frame::Frame::Resync(resync), pb::attach_frame::Frame::Welcome(_), rest @ ..] =
			frames.as_slice()
		else {
			panic!("a stale cursor resyncs before its welcome, got {frames:?}");
		};
		assert!(!resync.reason.is_empty(), "a resync says why");
		assert!(
			rest
				.iter()
				.any(|frame| matches!(frame, pb::attach_frame::Frame::SnapshotChunk(_))),
			"the welcome is followed by a fresh snapshot",
		);
	}

	/// A kernel drains its mailbox only inside a turn, so an idle session is
	/// served by whoever holds it between turns.
	#[tokio::test]
	async fn an_idle_kernel_is_served_through_the_owner_seam() {
		let sessions = Arc::new(SessionRegistry::new());
		let (kernel, _) = registered(&sessions, "live", "/workspace/live");
		let (idle_tx, idle_rx) = flume::unbounded::<flume::Sender<DomSubscription>>();
		// Replace the handle with one whose mailbox nobody drains: that is an
		// interactive session sitting between turns.
		let (stalled, stalled_mailbox) = flume::unbounded();
		let handle = sessions
			.lookup(SessionId::from_ref("live"))
			.expect("the session is registered");
		sessions.register(Str::new("live"), KernelHandle {
			up: stalled,
			idle_subscribe: Some(idle_tx),
			turn_activity: Arc::default(),
			..handle
		});
		let seam = {
			let snapshot = kernel.dom.snapshot();
			let drain = kernel.drain.clone();
			tokio::spawn(async move {
				// A real owner answers from the session it holds; this one
				// answers from the same tree and event stream.
				while let Ok(reply) = idle_rx.recv_async().await {
					let _ = reply.send((snapshot.clone(), drain.clone()));
				}
			})
		};
		let wire = wire(Arc::clone(&sessions));

		let mut stream = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.expect("the owner seam serves the attachment");
		let frames = ready(&mut stream).await;
		assert!(
			matches!(frames.first(), Some(pb::attach_frame::Frame::Welcome(_))),
			"the attachment opens even though the kernel never answered, got {frames:?}"
		);
		assert!(
			stalled_mailbox.try_recv().is_ok(),
			"the mailbox was asked too, so a session mid-turn is still served"
		);
		seam.abort();
	}

	struct RegisteringHost {
		sessions: Arc<SessionRegistry>,
		register: bool,
	}

	#[tonic::async_trait]
	impl OpenHost for RegisteringHost {
		async fn open_new(&self, _project_root: &Path) -> Result<SessionId, SessionControlError> {
			if self.register {
				registered(&self.sessions, "01JNEW", "/work/new");
				Ok(SessionId::new("01JNEW"))
			} else {
				Ok(SessionId::new("not-registered"))
			}
		}
	}

	fn wire_with(sessions: Arc<SessionRegistry>, host: Arc<RegisteringHost>) -> SessionWire {
		SessionWire::new(
			sessions,
			BridgeLimits::default(),
			Arc::new(
				ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
			),
			Duration::from_secs(60),
		)
		.with_open_host(host)
	}

	#[tokio::test]
	async fn open_new_returns_only_a_registered_session() {
		let sessions = Arc::new(SessionRegistry::new());
		let wire = wire_with(
			Arc::clone(&sessions),
			Arc::new(RegisteringHost { sessions: Arc::clone(&sessions), register: true }),
		);
		let opened = wire
			.open_session(owner(), pb::OpenSessionRequest {
				project_root: "/work/new".to_owned(),
				kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
				..pb::OpenSessionRequest::default()
			})
			.await
			.expect("a registered kernel is a session");
		assert_eq!(opened.session_id, "01JNEW");
		assert!(sessions.lookup(&SessionId::new("01JNEW")).is_some());

		let missing = wire_with(
			Arc::clone(&sessions),
			Arc::new(RegisteringHost { sessions: Arc::clone(&sessions), register: false }),
		);
		let refusal = missing
			.open_session(owner(), pb::OpenSessionRequest {
				project_root: "/work/new".to_owned(),
				kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
				..pb::OpenSessionRequest::default()
			})
			.await
			.expect_err("an unregistered id is not a session");
		assert!(matches!(refusal, SessionControlError::UnknownSession { .. }));
	}

	/// Mints a distinct id per call and counts them, so a second mint is
	/// visible rather than masked by a fake that always answers the same id.
	struct CountingHost {
		sessions: Arc<SessionRegistry>,
		opens:    Arc<std::sync::atomic::AtomicUsize>,
	}

	#[tonic::async_trait]
	impl OpenHost for CountingHost {
		async fn open_new(&self, _project_root: &Path) -> Result<SessionId, SessionControlError> {
			let n = self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			// Suspends before registering, so a caller that reached here has
			// given every other caller a chance to reach it too. Without a
			// suspension point the host is atomic to the scheduler and a
			// concurrency test cannot observe overlap at all. An
			// implementation that released its guard before awaiting the
			// host lets the second caller in here; one that holds it leaves
			// the second blocked on the mutex, so the yield cannot deadlock.
			tokio::task::yield_now().await;
			// `SessionId` borrows its text, so the ids are literals rather
			// than a formatted counter. Distinctness is what the tests read.
			let id = ["01JNEW1", "01JNEW2", "01JNEW3"][n % 3];
			registered(&self.sessions, id, "/work/new");
			Ok(SessionId::new(id))
		}
	}

	/// A retry carries the key its first attempt used, and must answer the
	/// session that key already minted (ADR 0039: exactly-once as observed).
	/// Minting a second would strand the first, which stays live and attached
	/// to nothing the client can name. A key whose session is gone is stale
	/// and opens a fresh one, and an absent key never deduplicates at all.
	#[tokio::test]
	async fn a_retried_open_answers_the_session_its_key_already_minted() {
		let sessions = Arc::new(SessionRegistry::new());
		let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
		let wire = SessionWire::new(
			Arc::clone(&sessions),
			BridgeLimits::default(),
			Arc::new(
				ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
			),
			Duration::from_secs(60),
		)
		.with_open_host(Arc::new(CountingHost {
			sessions: Arc::clone(&sessions),
			opens:    Arc::clone(&opens),
		}));
		let keyed = |key: &str| pb::OpenSessionRequest {
			project_root: "/work/new".to_owned(),
			idempotency_key: key.to_owned(),
			kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
			..pb::OpenSessionRequest::default()
		};

		let first = wire
			.open_session(owner(), keyed("retry-me"))
			.await
			.expect("the first open mints a session");
		let again = wire
			.open_session(owner(), keyed("retry-me"))
			.await
			.expect("the retry answers rather than refusing");
		assert_eq!(first.session_id, again.session_id, "a retry is not a second session");
		assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 1, "the host was asked once");

		// A different key is a different intent, and no key cannot be matched
		// to anything, so neither deduplicates.
		wire
			.open_session(owner(), keyed("another"))
			.await
			.expect("a different key opens its own session");
		wire
			.open_session(owner(), keyed(""))
			.await
			.expect("an absent key always opens");
		assert_eq!(
			opens.load(std::sync::atomic::Ordering::SeqCst),
			3,
			"only the matching key deduplicated",
		);
	}

	/// Two retries of one key can arrive at once. The lookup and the mint are
	/// one critical section for exactly that reason: were the guard dropped
	/// before the host call, both would miss the map and both would open,
	/// which is the stranded session the key exists to prevent.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn concurrent_retries_of_one_key_mint_once() {
		let sessions = Arc::new(SessionRegistry::new());
		let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
		let wire = Arc::new(
			SessionWire::new(
				Arc::clone(&sessions),
				BridgeLimits::default(),
				Arc::new(
					ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
				),
				Duration::from_secs(60),
			)
			.with_open_host(Arc::new(CountingHost {
				sessions: Arc::clone(&sessions),
				opens:    Arc::clone(&opens),
			})),
		);
		let race = |wire: Arc<SessionWire>| async move {
			wire
				.open_session(owner(), pb::OpenSessionRequest {
					project_root: "/work/new".to_owned(),
					idempotency_key: "raced".to_owned(),
					kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
					..pb::OpenSessionRequest::default()
				})
				.await
				.expect("both callers are answered")
		};
		let (left, right) = tokio::join!(race(Arc::clone(&wire)), race(Arc::clone(&wire)));

		assert_eq!(left.session_id, right.session_id, "both callers name one session");
		assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 1, "the host was asked once");
	}

	/// A host that answers an id it never registered has not opened anything.
	/// Recording the key against it would refuse every later retry instead of
	/// opening, so the mapping is committed only after registration holds.
	#[tokio::test]
	async fn a_failed_open_leaves_its_key_free() {
		let sessions = Arc::new(SessionRegistry::new());
		let wire = wire_with(
			Arc::clone(&sessions),
			Arc::new(RegisteringHost { sessions: Arc::clone(&sessions), register: false }),
		);
		let keyed = pb::OpenSessionRequest {
			project_root: "/work/new".to_owned(),
			idempotency_key: "first-failed".to_owned(),
			kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
			..pb::OpenSessionRequest::default()
		};
		wire
			.open_session(owner(), keyed.clone())
			.await
			.expect_err("an unregistered id is not a session");

		let refusal = wire
			.open_session(owner(), keyed)
			.await
			.expect_err("the key is free, so the retry opens again and fails again");
		assert!(
			matches!(refusal, SessionControlError::UnknownSession { .. }),
			"a stale mapping would have refused differently",
		);
	}

	/// A successful keyed open removes entries whose session the registry no
	/// longer knows. Without the sweep a key whose session was retired stays
	/// forever, which is what makes the map grow with every distinct key a
	/// client ever sends. This pins the removal, not a size bound: the map
	/// still holds one entry per live keyed session.
	#[tokio::test]
	async fn retiring_a_session_drops_the_key_that_minted_it() {
		let sessions = Arc::new(SessionRegistry::new());
		let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
		let wire = SessionWire::new(
			Arc::clone(&sessions),
			BridgeLimits::default(),
			Arc::new(
				ControlVisibility::from_entries(["*/provider"]).expect("the seeded table parses"),
			),
			Duration::from_secs(60),
		)
		.with_open_host(Arc::new(CountingHost {
			sessions: Arc::clone(&sessions),
			opens:    Arc::clone(&opens),
		}));
		let keyed = |key: &str| pb::OpenSessionRequest {
			project_root: "/work/new".to_owned(),
			idempotency_key: key.to_owned(),
			kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
			..pb::OpenSessionRequest::default()
		};

		let first = wire
			.open_session(owner(), keyed("retired"))
			.await
			.expect("the first open");
		assert_eq!(wire.opened.lock().await.len(), 1, "the key that minted it is recorded");

		sessions.remove(&SessionId::from_ref(first.session_id.as_str()));
		// A second key, so the sweep is the only thing that can drop the
		// first: overwriting the same key would hide an unbounded map.
		wire
			.open_session(owner(), keyed("live"))
			.await
			.expect("a later open");

		let held = wire.opened.lock().await;
		assert_eq!(held.len(), 1, "the retired session's key is gone, not merely shadowed");
		assert!(held.contains_key(&Str::new("live")), "the live session keeps its key");
	}

	/// The RPC projection gates `Open` on `control`, but the authority is
	/// public and a second projection would reach it directly. A caller holding
	/// only the read scopes must be refused here, not merely at the seam that
	/// happens to front it today, and the host must never be asked to mint
	/// anything for it.
	#[tokio::test]
	async fn opening_without_the_control_scope_is_refused_at_the_authority() {
		let sessions = Arc::new(SessionRegistry::new());
		let host = Arc::new(RegisteringHost { sessions: Arc::clone(&sessions), register: true });
		let wire = wire_with(Arc::clone(&sessions), Arc::clone(&host));
		let observing = ControlContext::new(
			"device",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::ObserveHostLocal]),
		);

		let refusal = wire
			.open_session(observing, pb::OpenSessionRequest {
				project_root: "/work/new".to_owned(),
				kind: Some(pb::open_session_request::Kind::NewSession(pb::NewSession {})),
				..pb::OpenSessionRequest::default()
			})
			.await
			.expect_err("an observe grant does not open a session");

		assert!(matches!(refusal, SessionControlError::MissingScope {
			scope: ControlScope::Control,
		}));
		assert!(
			sessions.lookup(&SessionId::new("01JNEW")).is_none(),
			"a refused open never reaches the host"
		);
	}

	/// Resume and fork look the id up before anything else, so an id this host
	/// does not hold is no session and both answer `UnknownSession` rather than
	/// invent one. A live id is a different case: neither kind is served yet, so
	/// that lookup answers `HostUnavailable`, which this test does not cover.
	#[tokio::test]
	async fn resuming_or_forking_a_session_that_is_not_live_is_unknown() {
		let sessions = Arc::new(SessionRegistry::new());
		let wire = wire(Arc::clone(&sessions));

		for kind in [
			pb::open_session_request::Kind::Resume(pb::ResumeSession {}),
			pb::open_session_request::Kind::Fork(pb::ForkSession::default()),
		] {
			let refusal = wire
				.open_session(owner(), pb::OpenSessionRequest {
					session_id: "absent".to_owned(),
					kind: Some(kind),
					..pb::OpenSessionRequest::default()
				})
				.await
				.expect_err("resume and fork need a session this host holds");
			assert!(
				matches!(refusal, SessionControlError::UnknownSession { .. }),
				"an id that is not live is unknown, got {refusal:?}"
			);
		}
	}

	/// The scope check runs before the registry lookup, for every kind. A
	/// caller without `Control` must not learn which ids are live by comparing
	/// `MissingScope` against `UnknownSession`, so resume and fork answer the
	/// scope first even though they are refused either way. Moving the check
	/// below the kind branch would turn this verb into an id oracle, and the
	/// `NewSession` tests alone would not notice.
	#[tokio::test]
	async fn resume_and_fork_answer_the_missing_scope_before_the_registry() {
		let sessions = Arc::new(SessionRegistry::new());
		let wire = wire(Arc::clone(&sessions));
		let observing = ControlContext::new(
			"device",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::ObserveHostLocal]),
		);

		for kind in [
			pb::open_session_request::Kind::Resume(pb::ResumeSession {}),
			pb::open_session_request::Kind::Fork(pb::ForkSession::default()),
		] {
			let refusal = wire
				.open_session(observing.clone(), pb::OpenSessionRequest {
					session_id: "absent".to_owned(),
					kind: Some(kind),
					..pb::OpenSessionRequest::default()
				})
				.await
				.expect_err("an observe grant does not open a session");

			assert!(
				matches!(refusal, SessionControlError::MissingScope { scope: ControlScope::Control }),
				"the scope is answered before the registry, got {refusal:?}"
			);
		}
	}

	#[tokio::test]
	async fn attaching_to_an_unknown_session_is_not_found() {
		let sessions = Arc::new(SessionRegistry::new());
		let wire = wire(Arc::clone(&sessions));

		let refusal = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "absent".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.err()
			.expect("an unknown session cannot be attached");
		assert!(matches!(refusal, SessionControlError::UnknownSession { .. }));
	}

	/// Registers a session whose mailbox the test reads, so the test answers
	/// every `Up::Approve` the wire sends as the kernel would.
	fn approving(sessions: &SessionRegistry) -> flume::Receiver<Up> {
		let (up, mailbox) = flume::unbounded();
		sessions.register(Str::new_static("live"), KernelHandle {
			id: SessionId::new("live"),
			name: Str::new_static("live"),
			up,
			snapshot: Arc::new(RwLock::new(Dom::new().snapshot())),
			topology: omp_agent::SessionTopology::main(Str::new_static("live")),
			relay: IrcRelayPolicy::default(),
			autoreply: None,
			idle_subscribe: None,
			ask: None,
			turn_activity: Arc::default(),
			project_root: Arc::from(Path::new("/workspace/live")),
		});
		mailbox
	}

	fn approval(key: &str) -> pb::ApproveRequest {
		pb::ApproveRequest {
			session_id: "live".to_owned(),
			idempotency_key: key.to_owned(),
			ticket_id: "ticket-1".to_owned(),
			approved: true,
			scope: "session".to_owned(),
			reason: "looks right".to_owned(),
			..pb::ApproveRequest::default()
		}
	}

	/// Decides one approval through the wire while the kernel side answers it
	/// with `answer`, after checking the decision the wire asked for.
	async fn decided(
		wire: &SessionWire,
		mailbox: &flume::Receiver<Up>,
		answer: Result<ApprovalOutcome, omp_agent::ApprovalError>,
	) -> Result<pb::CommandReceipt, SessionControlError> {
		let kernel = async {
			let Ok(Up::Approve { id, decision, delivery: ApprovalDelivery::Remote { key, reply } }) =
				mailbox.recv_async().await
			else {
				panic!("the wire sends the kernel a keyed approval");
			};
			assert_eq!(id.as_str(), "ticket-1");
			assert_eq!(
				decision,
				ApprovalDecision::external(
					true,
					ApprovalScope::Session,
					Str::new_static("owner"),
					Some(Str::new_static("looks right")),
				),
				"the authenticated principal decides, never the request"
			);
			assert_eq!(key.as_str(), "approve-7");
			reply.send(answer).expect("the wire is waiting");
		};
		let request = approval("approve-7");
		let key = IdempotencyKey::new_static("approve-7");
		tokio::join!(wire.approve(owner(), request, ApprovalScope::Session, key), kernel).0
	}

	/// Advisory ledger item 9 at the wire: an applied decision answers its
	/// journal position, and a retry the kernel recognizes answers the same
	/// entry with none.
	#[tokio::test]
	async fn an_approval_answers_its_journal_entry_and_a_retry_the_same_entry() {
		let sessions = Arc::new(SessionRegistry::new());
		let mailbox = approving(&sessions);
		let wire = wire(Arc::clone(&sessions));
		let entry = EntryId::default();

		let applied = decided(&wire, &mailbox, Ok(ApprovalOutcome::Applied { entry, seq: 4 }))
			.await
			.expect("the decision applies");
		assert_eq!(applied, pb::CommandReceipt {
			idempotency_key: "approve-7".to_owned(),
			accepted:        true,
			seq:             4,
			entry_id:        entry.to_string(),
		});
		let replayed = decided(&wire, &mailbox, Ok(ApprovalOutcome::Duplicate { entry }))
			.await
			.expect("the retry replays");
		assert_eq!(replayed, pb::CommandReceipt {
			idempotency_key: "approve-7".to_owned(),
			accepted:        false,
			seq:             0,
			entry_id:        entry.to_string(),
		});

		let refused = decided(&wire, &mailbox, Ok(ApprovalOutcome::NotPending))
			.await
			.expect_err("a ticket that is not pending is refused");
		assert!(
			matches!(&refused, SessionControlError::ApprovalNotPending { ticket_id } if ticket_id.as_str() == "ticket-1"),
			"{refused:?}"
		);
		let reused = omp_session::SessionError::KeyConflict {
			key:      IdempotencyKey::new_static("approve-7"),
			existing: entry,
		};
		let conflict = decided(&wire, &mailbox, Err(reused.into()))
			.await
			.expect_err("a key reused for another decision is refused");
		assert_eq!(Status::from(conflict).code(), tonic::Code::AlreadyExists);
	}

	/// A kernel that never answers, or drops the message unanswered, leaves the
	/// outcome unknown rather than refused. Giving up cancels the message for
	/// a kernel that has not observed it yet.
	#[tokio::test(start_paused = true)]
	async fn an_unanswered_approval_reports_an_unknown_outcome() {
		let sessions = Arc::new(SessionRegistry::new());
		let mailbox = approving(&sessions);
		let wire = wire(Arc::clone(&sessions));

		let unanswered = wire
			.approve(
				owner(),
				approval("approve-7"),
				ApprovalScope::Session,
				IdempotencyKey::new_static("approve-7"),
			)
			.await;
		assert!(
			matches!(unanswered, Err(SessionControlError::MutationOutcomeUnknown)),
			"{unanswered:?}"
		);
		let Ok(Up::Approve { delivery: ApprovalDelivery::Remote { reply, .. }, .. }) =
			mailbox.try_recv()
		else {
			panic!("the approval is still queued for the kernel");
		};
		assert!(reply.is_disconnected(), "a kernel that drains it later finds its caller gone");

		let dropped = tokio::join!(
			wire.approve(
				owner(),
				approval("approve-8"),
				ApprovalScope::Session,
				IdempotencyKey::new_static("approve-8"),
			),
			async {
				mailbox.recv_async().await.expect("the wire dispatches");
			},
		)
		.0;
		assert!(matches!(dropped, Err(SessionControlError::MutationOutcomeUnknown)), "{dropped:?}");
	}

	/// Every refusal the wire can decide alone happens before the kernel sees
	/// anything.
	#[tokio::test]
	async fn approvals_without_their_grant_session_or_epoch_never_reach_the_kernel() {
		let sessions = Arc::new(SessionRegistry::new());
		let mailbox = approving(&sessions);
		let wire = wire(Arc::clone(&sessions));
		let key = || IdempotencyKey::new_static("approve-7");
		let controlling = ControlContext::new(
			"owner",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::Control]),
		);

		let refusal = wire
			.approve(controlling, approval("approve-7"), ApprovalScope::Session, key())
			.await
			.expect_err("control does not decide approvals");
		assert!(
			matches!(refusal, SessionControlError::MissingScope { scope: ControlScope::Approve }),
			"{refusal:?}"
		);
		let refusal = wire
			.approve(owner(), approval("approve-7"), ApprovalScope::Persist, key())
			.await
			.expect_err("the owner socket does not persist approvals");
		assert!(
			matches!(refusal, SessionControlError::MissingScope {
				scope: ControlScope::ApprovePersist,
			}),
			"{refusal:?}"
		);
		let absent = pb::ApproveRequest { session_id: "absent".to_owned(), ..approval("approve-7") };
		let refusal = wire
			.approve(owner(), absent, ApprovalScope::Session, key())
			.await
			.expect_err("an unknown session is refused");
		assert!(matches!(refusal, SessionControlError::UnknownSession { .. }), "{refusal:?}");
		let stale = pb::ApproveRequest { expected_epoch: Some(9), ..approval("approve-7") };
		let refusal = wire
			.approve(owner(), stale, ApprovalScope::Session, key())
			.await
			.expect_err("a stale epoch is refused");
		assert!(
			matches!(refusal, SessionControlError::EpochMismatch { expected: 9, actual: 0 }),
			"{refusal:?}"
		);
		assert!(mailbox.is_empty(), "no refused approval reached the kernel");
	}

	/// A grant for every `Submit` arm, without the owner's host-local scope.
	fn submitter() -> ControlContext {
		ControlContext::new(
			"owner",
			ScopeSet::from_iter([
				ControlScope::Observe,
				ControlScope::Prompt,
				ControlScope::Interrupt,
				ControlScope::Control,
			]),
		)
	}

	/// Registers a session whose mailbox the test reads, inside a turn when
	/// `active`.
	fn mailbox(sessions: &SessionRegistry, id: &'static str, active: bool) -> flume::Receiver<Up> {
		let (up, mailbox) = flume::unbounded();
		sessions.register(Str::new(id), KernelHandle {
			id: SessionId::new(id),
			name: Str::new(id),
			up,
			snapshot: Arc::new(RwLock::new(Dom::new().snapshot())),
			topology: omp_agent::SessionTopology::main(Str::new(id)),
			relay: IrcRelayPolicy::default(),
			autoreply: None,
			idle_subscribe: None,
			ask: None,
			turn_activity: Arc::new(std::sync::atomic::AtomicBool::new(active)),
			project_root: Arc::from(Path::new("/workspace")),
		});
		mailbox
	}

	fn command(session_id: &str, command: pb::control_command::Command) -> pb::ControlCommand {
		pb::ControlCommand {
			session_id: session_id.to_owned(),
			idempotency_key: "01JSUBMIT".to_owned(),
			command: Some(command),
			..pb::ControlCommand::default()
		}
	}

	fn steer(session_id: &str) -> pb::ControlCommand {
		command(
			session_id,
			pb::control_command::Command::Steer(pb::SteerCommand { text: "redirect".to_owned() }),
		)
	}

	fn prompt(session_id: &str) -> pb::ControlCommand {
		command(
			session_id,
			pb::control_command::Command::Prompt(pb::PromptCommand { text: "start".to_owned() }),
		)
	}

	#[tokio::test]
	async fn submit_answers_the_missing_scope_before_the_registry() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "live", true);
		let wire = wire(Arc::clone(&sessions));
		let prompting = ControlContext::new(
			"device",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::Prompt]),
		);

		for session_id in ["live", "absent"] {
			let interrupt =
				command(session_id, pb::control_command::Command::Interrupt(pb::InterruptCommand {}));
			let refusal = wire
				.submit(prompting.clone(), interrupt)
				.await
				.expect_err("a prompt grant does not interrupt");
			assert!(
				matches!(refusal, SessionControlError::MissingScope { scope: ControlScope::Interrupt }),
				"{session_id}: the same refusal whether or not the session exists, got {refusal:?}"
			);
		}
		assert!(kernel.is_empty(), "a refused command never reaches the kernel");
	}

	#[tokio::test]
	async fn an_idle_session_refuses_a_submit_without_reaching_the_kernel() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "idle", false);
		let wire = wire(Arc::clone(&sessions));

		for request in [steer("idle"), prompt("idle")] {
			let refusal = wire
				.submit(submitter(), request)
				.await
				.expect_err("nothing here runs a turn");
			assert!(matches!(refusal, SessionControlError::SessionIdle), "got {refusal:?}");
		}
		assert!(kernel.is_empty(), "an idle refusal is immediate, never enqueued");
	}

	#[tokio::test]
	async fn a_prompt_during_a_turn_is_refused_as_busy() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "live", true);
		let wire = wire(Arc::clone(&sessions));

		let refusal = wire
			.submit(submitter(), prompt("live"))
			.await
			.expect_err("a prompt is idle-only");
		assert!(matches!(refusal, SessionControlError::SessionBusy), "got {refusal:?}");
		assert!(kernel.is_empty());
	}

	/// The flag read `true` but the turn ended before draining. The answer is
	/// unknown, and the parked command has lost its receiver, so the next drain
	/// withdraws it instead of applying it unannounced.
	#[tokio::test(start_paused = true)]
	async fn a_submit_no_turn_drains_is_outcome_unknown_after_the_bound() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "ending", true);
		let wire = wire(Arc::clone(&sessions));

		let started = tokio::time::Instant::now();
		let refusal = wire
			.submit(submitter(), steer("ending"))
			.await
			.expect_err("no turn answers");
		assert!(matches!(refusal, SessionControlError::MutationOutcomeUnknown), "got {refusal:?}");
		assert_eq!(started.elapsed(), SUBMIT_BUDGET, "the wait is bounded, not open-ended");
		let Ok(Up::Submit { reply, .. }) = kernel.try_recv() else {
			panic!("the steer was sent to the kernel");
		};
		assert!(reply.is_disconnected(), "no receiver is left for a late drain to answer");
	}

	#[tokio::test]
	async fn the_receipt_keeps_the_original_entry_on_replay() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "live", true);
		let wire = wire(Arc::clone(&sessions));
		let entry = EntryId::from(omp_core::Ulid::generate());
		let answers = [SubmitReceipt::Applied { entry, seq: 7 }, SubmitReceipt::Duplicate { entry }];
		let serve = tokio::spawn(async move {
			for answer in answers {
				let Ok(Up::Submit { command, author, key, reply }) = kernel.recv_async().await else {
					panic!("the authority sends the command");
				};
				assert!(matches!(&command, SubmitCommand::Steer(text) if text.as_str() == "redirect"));
				assert_eq!((author.as_str(), key.as_str()), ("owner", "01JSUBMIT"));
				reply.send(Ok(answer)).expect("the authority is waiting");
			}
		});

		let first = wire
			.submit(submitter(), steer("live"))
			.await
			.expect("applied");
		let replay = wire
			.submit(submitter(), steer("live"))
			.await
			.expect("replayed");
		serve.await.expect("the kernel answered both");
		assert_eq!(first, pb::CommandReceipt {
			idempotency_key: "01JSUBMIT".to_owned(),
			accepted:        true,
			seq:             7,
			entry_id:        entry.to_string(),
		});
		assert_eq!(replay, pb::CommandReceipt {
			idempotency_key: "01JSUBMIT".to_owned(),
			accepted:        false,
			seq:             0,
			entry_id:        entry.to_string(),
		});
	}

	#[tokio::test]
	async fn a_kernel_refusal_keeps_its_type_on_the_wire() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "live", true);
		let wire = wire(Arc::clone(&sessions));
		let existing = EntryId::from(omp_core::Ulid::generate());
		let serve = tokio::spawn(async move {
			let answers =
				[omp_session::SessionError::NoActiveTurn, omp_session::SessionError::KeyConflict {
					key: IdempotencyKey::new_static("01JSUBMIT"),
					existing,
				}];
			for answer in answers {
				let Ok(Up::Submit { reply, .. }) = kernel.recv_async().await else {
					panic!("the authority sends the command");
				};
				reply.send(Err(answer)).expect("the authority is waiting");
			}
		});

		let ended = wire
			.submit(submitter(), steer("live"))
			.await
			.expect_err("the turn ended");
		assert!(matches!(ended, SessionControlError::SessionIdle), "got {ended:?}");
		let reused = wire
			.submit(submitter(), steer("live"))
			.await
			.expect_err("the key is taken");
		assert!(
			matches!(
				&reused,
				SessionControlError::Mutation {
					source: omp_session::SessionError::KeyConflict { existing: named, .. }
				} if *named == existing
			),
			"got {reused:?}"
		);
		serve.await.expect("the kernel answered both");
	}

	#[tokio::test]
	async fn a_stale_epoch_or_an_invalid_key_never_reaches_the_kernel() {
		let sessions = Arc::new(SessionRegistry::new());
		let kernel = mailbox(&sessions, "live", true);
		let wire = wire(Arc::clone(&sessions));

		let stale = pb::ControlCommand { expected_epoch: Some(3), ..steer("live") };
		let refusal = wire
			.submit(submitter(), stale)
			.await
			.expect_err("no bridge has epoch 3");
		assert!(
			matches!(refusal, SessionControlError::EpochMismatch { expected: 3, actual: 0 }),
			"got {refusal:?}"
		);
		let keyless = pb::ControlCommand { idempotency_key: String::new(), ..steer("live") };
		let refusal = wire
			.submit(submitter(), keyless)
			.await
			.expect_err("every mutation is keyed");
		assert!(
			matches!(refusal, SessionControlError::Mutation {
				source: omp_session::SessionError::InvalidIdempotencyKey(
					omp_journal::idempotency::IdempotencyKeyError::Empty
				),
			}),
			"got {refusal:?}"
		);
		assert!(kernel.is_empty());
	}

	/// ADR 0039 A4 decides what the owner socket grants. `admin` is "never
	/// grantable" and `approve_persist` is "never granted" by default, so the
	/// grant is a list, not `ControlScope::VARIANTS`: deriving it would hand a
	/// later variant authority nobody chose. Every scope is a row below, so a
	/// variant added to the enum fails here until someone decides whether the
	/// owner holds it, and a swapped scope fails where a count would still pass.
	#[cfg(unix)]
	#[test]
	fn the_owner_socket_grants_only_its_decided_scopes() {
		use std::collections::BTreeMap;

		let request = owner_identity(tonic::Request::new(()))
			.expect("a caller that reached the owner socket is the owner");
		let context = request
			.extensions()
			.get::<ControlContext>()
			.expect("the interceptor inserts the caller's identity");

		let held = ControlScope::VARIANTS
			.iter()
			.map(|&scope| (scope, context.scopes().contains(scope)))
			.collect::<BTreeMap<_, _>>();
		assert_eq!(
			held,
			BTreeMap::from([
				(ControlScope::Observe, true),
				(ControlScope::ObserveHostLocal, true),
				// The owner prompts, steers, and queues from its own terminal.
				(ControlScope::Prompt, true),
				// Interrupting its own turn is the owner's Ctrl-C.
				(ControlScope::Interrupt, true),
				// The owner answers its own prompts, for at most the session.
				(ControlScope::Approve, true),
				// A persisted decision outlives the session and becomes policy;
				// A4 grants it to nobody by default, the owner socket included.
				(ControlScope::ApprovePersist, false),
				// The owner answers UI requests in its own terminal, so
				// withholding this here would weaken the socket for no gain.
				(ControlScope::AnswerUi, true),
				(ControlScope::Control, true),
			]),
			"the owner socket holds exactly the scopes ADR 0039 A4 decided",
		);
	}

	#[tokio::test]
	async fn a_truncated_stream_faults_and_a_detached_one_does_not() {
		assert!(
			closure_status(Closure::Detached).is_none(),
			"the host detaching on its own terms ends the stream successfully",
		);
		for truncated in
			[Closure::SubscriptionLost, Closure::Replica, Closure::Encode, Closure::Panicked]
		{
			assert!(
				closure_status(truncated).is_some(),
				"{truncated} truncated the stream, so the client must learn it faulted",
			);
		}
	}

	/// Bound on every wait in the UI answer tests below.
	const UI_BOUND: Duration = Duration::from_secs(5);

	fn ui_question() -> omp_tools::ask::Question {
		omp_tools::ask::Question {
			id:          Str::new_static("q"),
			question:    Str::new_static("Pick one"),
			header:      None,
			options:     vec![omp_tools::ask::OptionItem {
				label:       Str::new_static("yes"),
				description: None,
				preview:     None,
			}],
			multi:       false,
			recommended: None,
		}
	}

	fn ui_selection() -> Selection {
		Selection {
			id:           Str::new_static("q"),
			selected:     vec![Str::new_static("yes")],
			custom_input: Some(Str::new_static("exact input")),
			note:         Some(Str::new_static("exact note")),
			timed_out:    false,
		}
	}

	fn ui_reply(request_id: &str, reply: AskReply) -> pb::UiAnswer {
		pb::UiAnswer {
			session_id: "live".to_owned(),
			idempotency_key: "answer-1".to_owned(),
			request_id: request_id.to_owned(),
			answer: ProvisionalUiAnswer::encode(reply).into(),
			..Default::default()
		}
	}

	fn ui_answer(request_id: &str, answers: &[Selection]) -> pb::UiAnswer {
		ui_reply(request_id, AskReply::Answers(answers.to_vec()))
	}

	fn ui_wire(route: Option<crate::headless::AskRoute>) -> (Arc<SessionWire>, FakeKernel) {
		let sessions = Arc::new(SessionRegistry::new());
		let (kernel, _) = registered(&sessions, "live", "/work/omp");
		let handle = sessions
			.lookup(SessionId::from_ref("live"))
			.expect("registered session");
		sessions.register(Str::new_static("live"), KernelHandle { ask: route, ..handle });
		(wire(sessions), kernel)
	}

	#[tokio::test]
	async fn answer_ui_resolves_exact_values_and_refuses_missing_or_settled_calls() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("call-1"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let selection = ui_selection();
		let request = ui_answer("call-1", std::slice::from_ref(&selection));
		let receipt = wire
			.answer_ui(owner(), request.clone())
			.await
			.expect("answer accepted");
		assert_eq!(
			(
				receipt.idempotency_key.as_str(),
				receipt.accepted,
				receipt.seq,
				receipt.entry_id.as_str()
			),
			("answer-1", true, 0, ""),
			"the receipt echoes the key and names no journal entry"
		);
		let presentation = tokio::time::timeout(UI_BOUND, pending)
			.await
			.expect("resolved before the deadline");
		assert_eq!(presentation.expect("presentation resolved").selections, vec![selection]);
		for request in [request, ui_answer("unknown", &[])] {
			let refusal = wire
				.answer_ui(owner(), request)
				.await
				.expect_err("call not waiting");
			assert!(matches!(refusal, SessionControlError::UiRequestNotWaiting { .. }));
			assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::NotFound);
		}
	}

	#[tokio::test]
	async fn answer_ui_rejects_absent_route_unknown_session_and_malformed_requests() {
		let (wire, _kernel) = ui_wire(None);
		let refusal = wire
			.answer_ui(owner(), ui_answer("call-1", &[]))
			.await
			.expect_err("no route");
		assert!(matches!(refusal, SessionControlError::NoUiRoute { .. }));
		assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::Unimplemented);

		let (wire, _kernel) = ui_wire(Some(crate::headless::AskRoute::new()));
		let mut elsewhere = ui_answer("call-1", &[]);
		elsewhere.session_id = "missing".to_owned();
		let refusal = wire
			.answer_ui(owner(), elsewhere)
			.await
			.expect_err("unknown session");
		assert!(matches!(refusal, SessionControlError::UnknownSession { .. }));
		assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::NotFound);

		let refusal = wire
			.answer_ui(owner(), ui_answer("", &[]))
			.await
			.expect_err("empty id");
		assert!(matches!(refusal, SessionControlError::InvalidUiRequestId));
		assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::InvalidArgument);
		for payload in [b"\xff".to_vec(), Vec::new()] {
			let mut malformed = ui_answer("call-1", &[]);
			malformed.answer = payload.into();
			let refusal = wire
				.answer_ui(owner(), malformed)
				.await
				.expect_err("undecodable answer");
			assert!(matches!(refusal, SessionControlError::InvalidUiAnswer { .. }));
			assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::InvalidArgument);
		}
	}

	/// The projection gates the scope first; the authority checks it again
	/// because it is public, and refuses before it touches the route.
	#[tokio::test]
	async fn the_authority_refuses_a_caller_without_answer_ui_before_the_route() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("call-1"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let prompter = ControlContext::new(
			"device",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::Prompt]),
		);
		let refusal = wire
			.answer_ui(prompter, ui_answer("call-1", &[ui_selection()]))
			.await
			.expect_err("prompt does not answer UI");
		assert!(matches!(refusal, SessionControlError::MissingScope {
			scope: ControlScope::AnswerUi,
		}));
		assert_eq!(route.pending(), [Str::new_static("call-1")], "the request still waits");
	}

	/// `expected_epoch` guards `AnswerUi` as it guards `Approve` and `Submit`:
	/// an answer chosen from another bridge start's view never reaches the
	/// route, and one chosen from the live bridge's view is delivered.
	#[tokio::test]
	async fn answer_ui_from_another_bridge_epoch_never_reaches_the_route() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let mut stream = wire
			.attach(owner(), pb::AttachRequest {
				session_id: "live".to_owned(),
				..pb::AttachRequest::default()
			})
			.await
			.expect("attach succeeds");
		let opening = ready(&mut stream).await;
		let Some(pb::attach_frame::Frame::Welcome(welcome)) = opening.first() else {
			panic!("an attachment opens with a welcome, got {opening:?}");
		};
		let epoch = welcome.epoch;
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("call-1"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let selection = ui_selection();
		let answer = ui_answer("call-1", std::slice::from_ref(&selection));

		let stale = pb::UiAnswer { expected_epoch: Some(epoch ^ 1), ..answer.clone() };
		let refusal = wire
			.answer_ui(owner(), stale)
			.await
			.expect_err("a stale epoch is refused");
		assert!(
			matches!(
				refusal,
				SessionControlError::EpochMismatch { expected, actual }
					if expected == epoch ^ 1 && actual == epoch
			),
			"got {refusal:?}"
		);
		assert_eq!(tonic::Status::from(refusal).code(), tonic::Code::FailedPrecondition);
		assert_eq!(
			route.pending(),
			[Str::new_static("call-1")],
			"the stale answer delivered nothing"
		);

		let current = pb::UiAnswer { expected_epoch: Some(epoch), ..answer };
		let receipt = wire
			.answer_ui(owner(), current)
			.await
			.expect("the live epoch answers");
		assert!(receipt.accepted);
		let presentation = tokio::time::timeout(UI_BOUND, pending)
			.await
			.expect("resolved before the deadline");
		assert_eq!(presentation.expect("presentation resolved").selections, vec![selection]);
	}

	/// One thread holds the session and the kernel's mailbox, which nobody
	/// drains, across the presenter's await; another thread answers. Every
	/// wait is bounded, so a path that needed the holder or the mailbox would
	/// fail at the deadline instead of hanging.
	#[tokio::test(flavor = "multi_thread")]
	async fn answer_ui_resolves_while_another_thread_holds_the_session() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let sessions = Arc::new(SessionRegistry::new());
		let (up, mailbox) = flume::unbounded();
		sessions.register(Str::new_static("live"), KernelHandle {
			id: SessionId::new("live"),
			name: Str::new_static("live"),
			up,
			snapshot: Arc::new(RwLock::new(Dom::new().snapshot())),
			topology: omp_agent::SessionTopology::main(Str::new_static("live")),
			relay: IrcRelayPolicy::default(),
			autoreply: None,
			idle_subscribe: None,
			ask: Some(route.clone()),
			turn_activity: Arc::default(),
			project_root: Arc::from(Path::new("/work/omp")),
		});
		let wire = wire(sessions);
		let dir = tempfile::tempdir().expect("session directory");
		let journal = dir.path().join("held.oms");
		let (ready_tx, ready_rx) = flume::bounded(1);
		let (resolved_tx, resolved_rx) = flume::bounded(1);
		let holder = std::thread::spawn(move || {
			let mut session =
				omp_session::Session::create(&journal, omp_session::ComponentRegistry::standard())
					.expect("session");
			let runtime = tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
				.expect("runtime");
			runtime.block_on(async {
				let held = &mut session;
				let question = [ui_question()];
				let mut pending = route.present(&question, Some("held-call"));
				assert!(futures::poll!(pending.as_mut()).is_pending());
				let entries_before = held.entry_count();
				ready_tx.send(()).expect("signal registration");
				let presentation = tokio::time::timeout(UI_BOUND, pending)
					.await
					.expect("answered before the deadline")
					.expect("answer delivered");
				let appended = held.entry_count() - entries_before;
				resolved_tx
					.send((presentation.selections, mailbox.len(), appended))
					.expect("report the outcome");
			});
		});
		tokio::time::timeout(UI_BOUND, ready_rx.recv_async())
			.await
			.expect("session held before the deadline")
			.expect("registration signal");
		let expected = ui_selection();
		let request = ui_answer("held-call", std::slice::from_ref(&expected));
		let (answered_tx, answered_rx) = flume::bounded(1);
		let answerer = std::thread::spawn(move || {
			let runtime = tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
				.expect("runtime");
			let result = runtime.block_on(wire.answer_ui(owner(), request));
			answered_tx.send(result).expect("report the answer");
		});
		let receipt = tokio::time::timeout(UI_BOUND, answered_rx.recv_async())
			.await
			.expect("answer completed while the session was held")
			.expect("answer thread replied")
			.expect("answer accepted");
		assert!(receipt.accepted);
		let (received, queued, appended) = tokio::time::timeout(UI_BOUND, resolved_rx.recv_async())
			.await
			.expect("presenter completed before the deadline")
			.expect("presenter replied");
		assert_eq!(received, vec![expected]);
		assert_eq!(queued, 0, "the answer never entered the kernel mailbox");
		assert_eq!(appended, 0, "answering appended nothing to the held session");
		answerer.join().expect("answer thread");
		holder.join().expect("holder thread");
	}

	/// Serves this wire over a fresh socket under dir whose interceptor
	/// stamps every request with context, as the owner socket stamps the
	/// owner's grant, and returns the server task and a client dialed to it.
	#[cfg(unix)]
	async fn serve_as(
		wire: Arc<SessionWire>,
		context: ControlContext,
		dir: &Path,
	) -> (
		tokio::task::JoinHandle<()>,
		pb::session_control_client::SessionControlClient<tonic::transport::Channel>,
	) {
		let socket = dir.join("control.sock");
		let authority: Arc<dyn SessionControlAuthority> = wire;
		let service = tonic::service::interceptor::InterceptedService::new(
			pb::session_control_server::SessionControlServer::new(SessionControlRpc::new(authority)),
			move |mut request: tonic::Request<()>| {
				request.extensions_mut().insert(context.clone());
				Ok(request)
			},
		);
		let incoming = omp_rpc::uds::listen(&socket)
			.await
			.expect("the test socket binds");
		let server = tokio::spawn(async move {
			let _ = tonic::transport::Server::builder()
				.add_service(service)
				.serve_with_incoming(incoming)
				.await;
		});
		let channel = tokio::time::timeout(UI_BOUND, omp_rpc::uds::connect(&socket))
			.await
			.expect("dialed before the deadline")
			.expect("the test socket answers");
		(server, pb::session_control_client::SessionControlClient::new(channel))
	}

	/// The authorization boundary over the real transport: tonic client,
	/// socket, interceptor, serve projection, this authority, and the route.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn answer_ui_over_the_wire_requires_its_own_scope() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("call-1"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let selection = ui_selection();
		let answer = ui_answer("call-1", std::slice::from_ref(&selection));
		for (holder, scopes) in [
			("prompt", [ControlScope::Observe, ControlScope::Prompt].as_slice()),
			("control", [ControlScope::Observe, ControlScope::Control].as_slice()),
			("observer", [ControlScope::Observe].as_slice()),
		] {
			let dir = tempfile::tempdir().expect("socket directory");
			let context = ControlContext::new("device", scopes.iter().copied().collect());
			let (server, mut client) = serve_as(Arc::clone(&wire), context, dir.path()).await;
			let status = tokio::time::timeout(UI_BOUND, client.answer_ui(answer.clone()))
				.await
				.expect("answered before the deadline")
				.expect_err("answer_ui is a grant of its own");
			assert_eq!(status.code(), tonic::Code::PermissionDenied, "{holder}");
			assert_eq!(status.message(), "the caller does not hold the answer_ui scope", "{holder}");
			assert_eq!(
				route.pending(),
				[Str::new_static("call-1")],
				"a {holder} holder delivered nothing"
			);
			server.abort();
		}
		let dir = tempfile::tempdir().expect("socket directory");
		let holder = ControlContext::new(
			"device",
			ScopeSet::from_iter([ControlScope::Observe, ControlScope::AnswerUi]),
		);
		let (server, mut client) = serve_as(Arc::clone(&wire), holder, dir.path()).await;
		let receipt = tokio::time::timeout(UI_BOUND, client.answer_ui(answer))
			.await
			.expect("answered before the deadline")
			.expect("an answer_ui holder answers")
			.into_inner();
		assert_eq!((receipt.idempotency_key.as_str(), receipt.accepted), ("answer-1", true));
		let presentation = tokio::time::timeout(UI_BOUND, pending)
			.await
			.expect("resolved before the deadline");
		assert_eq!(presentation.expect("presentation resolved").selections, vec![selection]);
		server.abort();
	}

	/// Serves this wire on the production owner socket under `data_dir`, with
	/// its own interceptor and grant, and returns the host task and a client
	/// dialed to it.
	#[cfg(unix)]
	async fn serve_owner(
		wire: &Arc<SessionWire>,
		data_dir: &Path,
	) -> (
		tokio::task::JoinHandle<Result<(), SessionWireError>>,
		pb::session_control_client::SessionControlClient<tonic::transport::Channel>,
	) {
		let host = tokio::spawn({
			let wire = Arc::clone(wire);
			let data_dir = data_dir.to_path_buf();
			async move { wire.serve(&data_dir).await }
		});
		let socket = socket_path(data_dir);
		let channel = tokio::time::timeout(UI_BOUND, async {
			loop {
				if let Ok(channel) = omp_rpc::uds::connect(&socket).await {
					break channel;
				}
				tokio::time::sleep(Duration::from_millis(25)).await;
			}
		})
		.await
		.expect("the owner socket binds before the deadline");
		(host, pb::session_control_client::SessionControlClient::new(channel))
	}

	/// The production owner socket, with its own interceptor and grant,
	/// answers a waiting request end to end.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn the_owner_socket_answers_a_waiting_ui_request() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("owner-call"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let data_dir = tempfile::tempdir().expect("data directory");
		let (host, mut client) = serve_owner(&wire, data_dir.path()).await;
		let selection = ui_selection();
		let receipt = tokio::time::timeout(
			UI_BOUND,
			client.answer_ui(ui_answer("owner-call", std::slice::from_ref(&selection))),
		)
		.await
		.expect("answered before the deadline")
		.expect("the owner holds answer_ui")
		.into_inner();
		assert!(receipt.accepted);
		let presentation = tokio::time::timeout(UI_BOUND, pending)
			.await
			.expect("resolved before the deadline");
		assert_eq!(presentation.expect("presentation resolved").selections, vec![selection]);
		host.abort();
	}

	/// A remote caller dismisses a waiting request through the production
	/// owner socket. The presenter fails with the fault the owner's own Esc
	/// produces, not the one a host that went away leaves, and the dismissal
	/// settles the request.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn the_owner_socket_dismisses_a_waiting_ui_request() {
		use omp_tools::ask::AskPresenter as _;
		let route = crate::headless::AskRoute::new();
		let (wire, _kernel) = ui_wire(Some(route.clone()));
		let question = [ui_question()];
		let mut pending = route.present(&question, Some("owner-call"));
		assert!(futures::poll!(pending.as_mut()).is_pending());
		let data_dir = tempfile::tempdir().expect("data directory");
		let (host, mut client) = serve_owner(&wire, data_dir.path()).await;
		let dismissal = ui_reply("owner-call", AskReply::Cancelled);
		let receipt = tokio::time::timeout(UI_BOUND, client.answer_ui(dismissal.clone()))
			.await
			.expect("dismissed before the deadline")
			.expect("the owner holds answer_ui")
			.into_inner();
		assert_eq!(
			(
				receipt.idempotency_key.as_str(),
				receipt.accepted,
				receipt.seq,
				receipt.entry_id.as_str()
			),
			("answer-1", true, 0, ""),
			"a dismissal is receipted like an answer"
		);
		let fault = tokio::time::timeout(UI_BOUND, pending)
			.await
			.expect("resolved before the deadline")
			.expect_err("a dismissal presents no selections");
		assert_eq!(fault, omp_tools::ask::Fault::cancelled());
		let status = tokio::time::timeout(UI_BOUND, client.answer_ui(dismissal))
			.await
			.expect("refused before the deadline")
			.expect_err("a dismissed request no longer waits");
		assert_eq!(status.code(), tonic::Code::NotFound);
		host.abort();
	}
}
