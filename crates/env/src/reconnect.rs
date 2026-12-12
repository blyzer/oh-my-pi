//! Bounded automatic reconnect for environment frame transports.
//!
//! ADR 0045's 2026-12-02 amendment makes the envd client reconnect on its own,
//! with bounded retries. A reconnecting link dials through an [`EnvConnector`].
//! After its transport is lost it waits [`ReconnectPolicy::delay`], dials
//! again, repeats its first `ClientHello`, and reattaches only when the daemon
//! answers with the same `ServerHello`. A daemon with a different identity or
//! schema revision is terminal, never a silent reattach. Only a lost or
//! unreachable transport is retried; protocol, authorization, schema and
//! version failures are terminal.
//!
//! The link keeps the client's channels stable across reconnects. When a
//! transport is lost, the link first sends a loss marker (request id
//! `LOSS_MARKER`) after every frame of that transport, so the consumer retires
//! in-flight requests in arrival order: a response received before the loss is
//! delivered, and a request still in flight fails with
//! `ClientError::OutcomeUnknown` and is never replayed. Once reconnecting
//! stops, every call fails with `ClientError::ReconnectFailed`.

use std::{
	collections::VecDeque,
	fmt,
	future::Future,
	io,
	pin::Pin,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use flume::{Receiver, Sender};
use omp_core::{FastHashMap, FastHashSet};
use omp_proto::env::v1::{
	ClientFrame, ProtocolError, ServerFrame, ServerHello, cancel_request, client_frame, server_frame,
};
use parking_lot::Mutex;
use thiserror::Error;
use tokio::{sync::watch, task::JoinHandle};

use crate::FramePipe;

/// Frames buffered in each direction of a reconnecting link.
pub(crate) const LINK_CAPACITY: usize = 64;

/// Slots of the remote queue reserved for control frames: cancels, revokes and
/// answers, which have no response route of their own. Data frames stop short
/// of them, so a control frame is not lost behind a full data queue.
pub(crate) const CONTROL_RESERVE: usize = 8;

/// Request id of the frame that marks a lost transport in a stable response
/// stream. Every frame before it belongs to the lost transport. The client
/// never allocates this id: its counter stops one short of it.
pub(crate) const LOSS_MARKER: u64 = u64::MAX;

/// Bounded exponential backoff for reconnecting an environment transport.
///
/// The defaults are the owner's 2026-12-02 decision, the numbers the realtime
/// voice reconnect in `omp-app` already uses: five attempts, a 250 ms base
/// delay and a 5 s maximum delay. Attempt `n` waits `base_delay * 2^(n - 1)`,
/// capped at `max_delay`, before it dials. The waits carry no jitter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReconnectPolicy {
	/// Dials made after one transport loss before the client gives up.
	pub attempts:        u32,
	/// Wait before the first attempt; each later attempt doubles it.
	pub base_delay:      Duration,
	/// Upper bound on the wait before any attempt.
	pub max_delay:       Duration,
	/// Upper bound on one attempt: its dial plus the repeated handshake. An
	/// attempt that exceeds it is a lost attempt and the next one follows.
	pub attempt_timeout: Duration,
}

impl ReconnectPolicy {
	/// Five attempts from a 250 ms base delay, capped at 5 s.
	pub const DEFAULT: Self = Self {
		attempts:        5,
		base_delay:      Duration::from_millis(250),
		max_delay:       Duration::from_secs(5),
		attempt_timeout: Duration::from_secs(5),
	};

	/// Returns the wait before attempt `attempt`, counted from 1.
	#[must_use]
	pub const fn delay(self, attempt: u32) -> Duration {
		let shift = attempt.saturating_sub(1);
		let factor = if shift >= u32::BITS {
			u32::MAX
		} else {
			1_u32 << shift
		};
		let nominal = self.base_delay.saturating_mul(factor);
		if nominal.as_nanos() > self.max_delay.as_nanos() {
			self.max_delay
		} else {
			nominal
		}
	}
}

impl Default for ReconnectPolicy {
	fn default() -> Self {
		Self::DEFAULT
	}
}

/// Completion of a dialed transport's frame pump: `Ok` when the peer closed it,
/// `Err` with the fault that stopped the pump otherwise.
pub type TransportEnd = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// The future of one dial, boxed once per connection establishment: a cold
/// `dyn` boundary dominated by real I/O.
pub type ConnectFuture<'a> = Pin<Box<dyn Future<Output = io::Result<DialedPipe>> + Send + 'a>>;

/// One freshly dialed environment transport.
pub struct DialedPipe {
	pipe: FramePipe,
	end:  Option<TransportEnd>,
}

impl DialedPipe {
	/// Wraps a transport whose pump reports no cause. Losing it counts as a
	/// clean close by the peer.
	#[must_use]
	pub const fn new(pipe: FramePipe) -> Self {
		Self { pipe, end: None }
	}

	/// Wraps a transport with the future that completes when its pump stops.
	///
	/// A pump that stops with an I/O error marking a lost or unreachable
	/// transport is reconnected. Any other error, such as a framing or decode
	/// fault, is terminal: the link ends without a reconnect.
	#[must_use]
	pub fn with_end(
		pipe: FramePipe,
		end: impl Future<Output = io::Result<()>> + Send + 'static,
	) -> Self {
		Self { pipe, end: Some(Box::pin(end)) }
	}

	/// Splits the transport from its pump completion.
	pub(crate) fn into_parts(self) -> (FramePipe, Option<TransportEnd>) {
		(self.pipe, self.end)
	}
}

impl fmt::Debug for DialedPipe {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("DialedPipe")
			.field("pipe", &self.pipe)
			.field("reports_end", &self.end.is_some())
			.finish()
	}
}

/// Dials a fresh environment transport for a reconnecting client.
///
/// A dial error whose kind marks a lost or unreachable transport (refused,
/// reset, missing socket, timeout) is retried. Any other error, for example
/// `PermissionDenied` from an owner check, is terminal.
pub trait EnvConnector: Send + Sync + 'static {
	/// Dials one new transport.
	fn connect(&self) -> ConnectFuture<'_>;
}

impl<F, Fut> EnvConnector for F
where
	F: Fn() -> Fut + Send + Sync + 'static,
	Fut: Future<Output = io::Result<DialedPipe>> + Send + 'static,
{
	fn connect(&self) -> ConnectFuture<'_> {
		Box::pin(self())
	}
}

/// Observable state of a reconnecting transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkStatus {
	/// The transport is up.
	Connected {
		/// Transport losses recovered so far.
		epoch: u32,
	},
	/// The transport was lost and the client is reconnecting.
	Reconnecting {
		/// The loss being repaired, counted from 1.
		epoch:   u32,
		/// The attempt being waited for or made, counted from 1. Attempt 0 means
		/// the loss was seen and the first dial has not started yet.
		attempt: u32,
	},
	/// Reconnecting stopped; every call fails with
	/// `ClientError::ReconnectFailed`.
	Failed,
}

/// How a transport was lost, or why one attempt could not reach the daemon.
#[derive(Debug, Error)]
pub enum LinkLoss {
	/// The peer closed the transport.
	#[error("environment transport closed by its peer")]
	Closed,
	/// The transport failed, or could not be dialed, with an I/O error that
	/// marks a lost or unreachable transport.
	#[error("environment transport lost")]
	Io(#[source] io::Error),
	/// The attempt did not reach a repeated handshake within its time bound.
	#[error("environment reattach attempt timed out after {after:?}")]
	TimedOut {
		/// The bound the attempt exceeded.
		after: Duration,
	},
}

/// Why a reconnecting client stopped reconnecting.
#[derive(Debug, Error)]
pub enum ReconnectFailure {
	/// Every attempt failed with a lost or unreachable transport.
	#[error("environment reconnect gave up after {attempts} attempts")]
	Exhausted {
		/// Attempts made.
		attempts: u32,
		/// Cause of the last failed attempt, or the loss itself when the
		/// policy allowed no attempt.
		#[source]
		last:     LinkLoss,
	},
	/// The transport stopped with a fault that is not a lost transport, such
	/// as a framing or decode error; no reconnect was attempted.
	#[error("environment transport failed with a protocol fault")]
	Fault(#[source] io::Error),
	/// A dial failed with an error that is not a lost transport, such as an
	/// authorization or ownership refusal.
	#[error("environment reconnect attempt {attempt} was refused")]
	Refused {
		/// Attempt that was refused.
		attempt: u32,
		/// The dial error.
		#[source]
		source:  io::Error,
	},
	/// The daemon answered the repeated hello with a protocol error.
	#[error("environment daemon rejected the repeated handshake on reconnect attempt {attempt}")]
	Handshake {
		/// Attempt whose handshake was rejected.
		attempt: u32,
		/// The daemon's protocol error.
		error:   ProtocolError,
	},
	/// The daemon answered the repeated hello with something other than a
	/// `ServerHello`.
	#[error("environment daemon sent an invalid handshake on reconnect attempt {attempt}")]
	InvalidHandshake {
		/// Attempt whose handshake was invalid.
		attempt: u32,
	},
	/// The daemon came back with a different schema revision.
	#[error("environment daemon changed {field} from {expected} to {actual} across a reconnect")]
	SchemaChanged {
		/// The `ServerHello` field that changed.
		field:    &'static str,
		/// Revision from the first handshake.
		expected: u32,
		/// Revision the daemon reported on reconnect.
		actual:   u32,
	},
	/// The daemon came back with a different identity.
	#[error("environment daemon identity changed across a reconnect: {field} differs")]
	IdentityChanged {
		/// The first `ServerHello` field that differs.
		field: &'static str,
	},
	/// A control frame (a cancel, a revoke or an answer) could not be queued
	/// behind a full remote queue. Such a frame is never dropped silently: the
	/// remote route ends with this cause.
	#[error("environment control frame could not be queued behind a full remote queue")]
	ControlQueueFull,
}

/// Why the router refused a new remote request before it was sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
	/// The remote route is redialing: the call was not sent and may be retried.
	Redialing,
	/// Reconnecting stopped: the call fails with the recorded cause.
	Terminal,
}

/// Which in-flight requests a transport loss fails.
#[derive(Debug)]
pub(crate) enum Loss {
	/// Every pending request of the link's client.
	All,
	/// Only these request ids.
	Requests(Vec<u64>),
	/// One new request the router refused before sending it. Its caller gets the
	/// refusal, and no outcome is claimed.
	Refused { request_id: u64, refusal: Refusal },
}

impl Loss {
	/// Whether this loss fails request `request_id`.
	pub(crate) fn covers(&self, request_id: u64) -> bool {
		match self {
			Self::All => true,
			Self::Requests(ids) => ids.contains(&request_id),
			Self::Refused { .. } => false,
		}
	}
}

/// The request a frame belongs to: the target of a Cancel, else the frame's own
/// id. `None` for connection-level frames.
fn named_request(frame: &ClientFrame) -> Option<u64> {
	let request_id = match frame.body.as_ref() {
		Some(client_frame::Body::Cancel(cancel)) => match cancel.target {
			Some(cancel_request::Target::TargetRequestId(request_id)) => request_id,
			_ => return None,
		},
		_ => frame.request_id,
	};
	(request_id != 0).then_some(request_id)
}

/// The loss marker frame that follows every frame of a lost transport.
pub(crate) fn loss_marker() -> ServerFrame {
	ServerFrame { request_id: LOSS_MARKER, body: None, ..ServerFrame::default() }
}

/// State one reconnecting link shares with the consumer of its frames.
pub(crate) struct Link {
	status:       watch::Sender<LinkStatus>,
	/// Requests a loss failed; their later frames are dropped, never replayed.
	retired:      Mutex<FastHashSet<u64>>,
	/// Retired requests whose callers have not yet observed `OutcomeUnknown`.
	unknown:      Mutex<FastHashSet<u64>>,
	/// The losses the consumer applies at successive markers, oldest first.
	losses:       Mutex<VecDeque<Loss>>,
	/// Whether reconnecting stopped. Set before the status reports `Failed`, so
	/// a call is refused without waiting on the status lock.
	failed:       AtomicBool,
	/// Refusals the router recorded for new requests, taken by each caller.
	refusals:     Mutex<FastHashMap<u64, Refusal>>,
	/// Cancels the router queued for requests it ended on the live connection. A
	/// retired request's Cancel passes the link filter only when granted on the
	/// epoch the filter forwards on; a loss
	/// clears every grant, and a grant of an older epoch is refused and
	/// consumed.
	granted:      Mutex<FastHashMap<u64, u32>>,
	/// Fresh remote requests the router queued whose frames the link filter has
	/// not forwarded. A saturation that ends one of them finds it here: its
	/// invoke is still queued, so the filter drops it and no Cancel is sent.
	/// This lock is taken before `retired`, so the filter's forward decision
	/// and the router's saturation decision cannot interleave.
	queued_opens: Mutex<FastHashSet<u64>>,
	/// Loss markers the consumer has applied; the link waits here for its own.
	applied:      watch::Sender<u64>,
	/// Why reconnecting stopped, once it has.
	failure:      Mutex<Option<Arc<ReconnectFailure>>>,
}

impl Link {
	pub(crate) fn new() -> Arc<Self> {
		let (status, _) = watch::channel(LinkStatus::Connected { epoch: 0 });
		Arc::new(Self {
			status,
			retired: Mutex::new(FastHashSet::default()),
			unknown: Mutex::new(FastHashSet::default()),
			losses: Mutex::new(VecDeque::new()),
			failed: AtomicBool::new(false),
			refusals: Mutex::new(FastHashMap::default()),
			granted: Mutex::new(FastHashMap::default()),
			queued_opens: Mutex::new(FastHashSet::default()),
			applied: watch::channel(0).0,
			failure: Mutex::new(None),
		})
	}

	pub(crate) fn acknowledge_loss(&self) {
		self.applied.send_modify(|count| *count += 1);
	}

	/// Resolves once the consumer has applied `target` loss markers.
	pub(crate) async fn wait_applied(&self, target: u64) {
		let mut applied = self.applied.subscribe();
		let _ = applied.wait_for(|count| *count >= target).await;
	}

	pub(crate) fn connected_epoch(&self) -> Option<u32> {
		let status = *self.status.borrow();
		match status {
			LinkStatus::Connected { epoch } => Some(epoch),
			LinkStatus::Reconnecting { .. } | LinkStatus::Failed => None,
		}
	}

	/// Grants the Cancel the router queues for request `request_id` on the live
	/// connection, past its retirement.
	pub(crate) fn grant_cancel(&self, request_id: u64, epoch: u32) {
		self.granted.lock().insert(request_id, epoch);
	}

	/// Takes the grant of a Cancel frame, if one was made for its target.
	pub(crate) fn take_granted_cancel(&self, frame: &ClientFrame, epoch: u32) -> bool {
		let Some(client_frame::Body::Cancel(cancel)) = frame.body.as_ref() else {
			return false;
		};
		let Some(omp_proto::env::v1::cancel_request::Target::TargetRequestId(request_id)) =
			cancel.target.as_ref()
		else {
			return false;
		};
		self.granted.lock().remove(request_id) == Some(epoch)
	}

	/// Queues a NEW remote request's frame. The request is recorded as queued
	/// and not yet forwarded, under the lock the link filter takes to forward
	/// it. The record is undone when the send fails.
	#[allow(
		clippy::result_large_err,
		reason = "the Err returns the frame to the router, which must not lose it"
	)]
	pub(crate) fn queue_opening(
		&self,
		remote_tx: &Sender<ClientFrame>,
		frame: ClientFrame,
	) -> Result<(), flume::TrySendError<ClientFrame>> {
		let request_id = frame.request_id;
		let mut queued = self.queued_opens.lock();
		queued.insert(request_id);
		let sent = remote_tx.try_send(frame);
		if sent.is_err() {
			queued.remove(&request_id);
		}
		sent
	}

	/// Ends request `request_id` for a saturation the router caused, when its
	/// invoke is still queued and the link filter has not forwarded it. The
	/// request is retired in the same step, so the filter drops its queued
	/// frames and the daemon never runs it: no Cancel is needed. Returns false
	/// when a frame of the request was already forwarded.
	pub(crate) fn claim_unforwarded(&self, request_id: u64) -> bool {
		let mut queued = self.queued_opens.lock();
		if !queued.remove(&request_id) {
			return false;
		}
		self.retired.lock().insert(request_id);
		true
	}

	/// Decides whether the link filter forwards `frame` on connection `epoch`.
	/// Deciding marks the frame's request as forwarded. A frame of a retired
	/// request is dropped, unless it is a Cancel granted on this epoch.
	pub(crate) fn admit(&self, frame: &ClientFrame, epoch: u32) -> bool {
		let Some(request_id) = named_request(frame) else {
			return true;
		};
		let retired = {
			let mut queued = self.queued_opens.lock();
			queued.remove(&request_id);
			self.retired.lock().contains(&request_id)
		};
		!retired || self.take_granted_cancel(frame, epoch)
	}

	/// Drops later frames of requests a lost transport took with it, without an
	/// Drops later frames of requests a lost transport took with it, without an
	/// unknown-outcome mark: frames still queued for that transport must not
	/// reach a new one.
	pub(crate) fn discard(&self, request_ids: impl Iterator<Item = u64>) {
		self.retired.lock().extend(request_ids);
	}

	pub(crate) fn subscribe(&self) -> watch::Receiver<LinkStatus> {
		self.status.subscribe()
	}

	pub(crate) fn set_status(&self, status: LinkStatus) {
		self.status.send_replace(status);
	}

	/// Queues the loss the consumer applies at the next marker. Each marker
	/// takes the oldest queued loss, so a marker and its loss pair up in order.
	pub(crate) fn push_loss(&self, loss: Loss) {
		self.losses.lock().push_back(loss);
	}

	/// Takes the loss queued for the marker being applied.
	pub(crate) fn take_loss(&self) -> Option<Loss> {
		self.losses.lock().pop_front()
	}

	/// Marks requests failed by a loss: their callers see `OutcomeUnknown` and
	/// their later frames are dropped.
	pub(crate) fn retire(&self, request_ids: impl Iterator<Item = u64>) {
		let mut retired = self.retired.lock();
		let mut unknown = self.unknown.lock();
		for request_id in request_ids {
			retired.insert(request_id);
			unknown.insert(request_id);
		}
	}

	/// Consumes the unknown-outcome mark of one retired request.
	pub(crate) fn take_unknown(&self, request_id: u64) -> bool {
		self.unknown.lock().remove(&request_id)
	}

	/// Forgets the unknown-outcome mark of a request whose caller went away.
	pub(crate) fn forget(&self, request_id: u64) {
		self.unknown.lock().remove(&request_id);
	}

	/// Whether `frame` belongs to, or cancels, a request a loss retired.
	pub(crate) fn is_retired(&self, frame: &ClientFrame) -> bool {
		let request_id = match frame.body.as_ref() {
			Some(client_frame::Body::Cancel(cancel)) => match cancel.target {
				Some(cancel_request::Target::TargetRequestId(request_id)) => request_id,
				_ => return false,
			},
			_ => frame.request_id,
		};
		request_id != 0 && self.retired.lock().contains(&request_id)
	}

	/// Records why reconnecting stopped.
	pub(crate) fn fail(&self, failure: ReconnectFailure) {
		self.fail_shared(Arc::new(failure));
	}

	/// Records a shared reason reconnecting stopped, such as another link's.
	pub(crate) fn fail_shared(&self, failure: Arc<ReconnectFailure>) {
		*self.failure.lock() = Some(failure);
		self.failed.store(true, Ordering::Release);
		self.status.send_replace(LinkStatus::Failed);
	}

	/// Records why the router refused request `request_id` before it was sent.
	pub(crate) fn refuse(&self, request_id: u64, refusal: Refusal) {
		self.refusals.lock().insert(request_id, refusal);
	}

	/// Takes the refusal the router recorded for request `request_id`, if any.
	pub(crate) fn take_refusal(&self, request_id: u64) -> Option<Refusal> {
		self.refusals.lock().remove(&request_id)
	}

	/// Whether reconnecting has stopped; a call made now fails with its cause.
	pub(crate) fn is_failed(&self) -> bool {
		self.failed.load(Ordering::Acquire)
	}

	pub(crate) fn failure(&self) -> Option<Arc<ReconnectFailure>> {
		self.failure.lock().clone()
	}
}

/// Creates the stable channels of one reconnecting link and starts its task.
///
/// The returned sender feeds client frames, the receiver yields server frames
/// (including loss markers), and the task owns the dialed transport. The task
/// stops when its frame senders are dropped, when `closed` fires, or when
/// reconnecting ends.
pub(crate) fn link_channels(
	first: DialedPipe,
	connector: impl EnvConnector,
	policy: ReconnectPolicy,
	link: Arc<Link>,
	closed: watch::Receiver<()>,
) -> (Sender<ClientFrame>, Receiver<ServerFrame>, JoinHandle<()>) {
	let (outgoing, requests) = flume::bounded(LINK_CAPACITY);
	let (responses, incoming) = flume::bounded(LINK_CAPACITY);
	let task =
		LinkTask { requests, responses, closed, connector: Arc::new(connector), policy, link };
	(outgoing, incoming, tokio::spawn(task.run(first)))
}

/// Bridges a reconnecting link's stable channels onto its current transport.
pub(crate) struct LinkTask {
	/// Client frames from the stable outgoing channel.
	requests:  Receiver<ClientFrame>,
	/// Server frames into the stable incoming channel.
	responses: Sender<ServerFrame>,
	/// Closes when the owner of the link is gone.
	closed:    watch::Receiver<()>,
	connector: Arc<dyn EnvConnector>,
	policy:    ReconnectPolicy,
	link:      Arc<Link>,
}

/// How forwarding over one transport ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flow {
	/// The transport was lost.
	Lost,
	/// The owner is gone.
	OwnerGone,
}

impl LinkTask {
	/// Forwards frames until the owner is gone or reconnecting stops.
	pub(crate) async fn run(self, first: DialedPipe) {
		let Self { requests, responses, mut closed, connector, policy, link } = self;
		let mut hello: Option<ClientFrame> = None;
		let mut server_hello: Option<ServerHello> = None;
		let mut current = first;
		let mut epoch = 0_u32;
		let mut markers = 0_u64;
		// Attempts spent in the current episode. A reattached transport that stays up
		// for max_delay starts a new episode; a loss sooner continues this one.
		let mut used = 0_u32;
		let mut attached_at = tokio::time::Instant::now();
		loop {
			let (pipe, end) = current.into_parts();
			let (outgoing, incoming) = pipe.into_parts();
			let flow = tokio::select! {
				 _ = closed.changed() => return,
				 flow = forward_requests(&requests, &outgoing, &link, &mut hello, epoch) => flow,
				 flow = forward_responses(&incoming, &responses, &mut server_hello) => flow,
			};
			drop(outgoing);
			drop(incoming);
			if flow == Flow::OwnerGone {
				return;
			}
			// Every frame of the lost transport is already on `responses`, so the
			// marker follows them and the consumer retires in arrival order.
			epoch += 1;
			link.set_status(LinkStatus::Reconnecting { epoch, attempt: 0 });
			// A grant is for the connection it was made on: a lost connection takes its
			// grants with it, so no queued Cancel reaches the next one.
			link.granted.lock().clear();
			link.push_loss(Loss::All);
			if responses.send_async(loss_marker()).await.is_err() {
				return;
			}
			markers += 1;
			tokio::select! {
				 _ = closed.changed() => return,
				 () = link.wait_applied(markers) => {},
			}
			let cause = tokio::select! {
				 _ = closed.changed() => return,
				 cause = settle(end) => cause,
			};
			let cause = match cause {
				Ok(cause) => cause,
				Err(fault) => {
					tracing::warn!(error = %fault, "environment transport failed; not reconnecting");
					link.fail(ReconnectFailure::Fault(fault));
					return;
				},
			};
			// A handshake that never completed has nothing to repeat: the
			// consumer sees an ordinary closed transport.
			let (Some(hello_frame), Some(expected)) = (hello.as_ref(), server_hello.as_ref()) else {
				link.set_status(LinkStatus::Failed);
				return;
			};
			tracing::warn!(epoch, "environment transport lost; reconnecting");
			if attached_at.elapsed() >= policy.max_delay {
				used = 0;
			}
			let restored = tokio::select! {
				 _ = closed.changed() => return,
				 restored = reestablish(connector.as_ref(), policy, hello_frame, expected, cause, &link, epoch, used) => restored,
			};
			match restored {
				Ok((next, attempt)) => {
					tracing::info!(epoch, "environment transport restored");
					link.set_status(LinkStatus::Connected { epoch });
					used = attempt;
					attached_at = tokio::time::Instant::now();
					current = next;
				},
				Err(failure) => {
					tracing::warn!(error = %failure, "environment reconnect stopped");
					link.fail(failure);
					return;
				},
			}
		}
	}
}

/// Forwards client frames to the transport, dropping frames of retired
/// requests and recording the first hello.
async fn forward_requests(
	requests: &Receiver<ClientFrame>,
	outgoing: &Sender<ClientFrame>,
	link: &Link,
	hello: &mut Option<ClientFrame>,
	epoch: u32,
) -> Flow {
	while let Ok(frame) = requests.recv_async().await {
		if !link.admit(&frame, epoch) {
			continue;
		}
		if hello.is_none()
			&& frame.request_id == 0
			&& matches!(frame.body, Some(client_frame::Body::Hello(_)))
		{
			*hello = Some(frame.clone());
		}
		if outgoing.send_async(frame).await.is_err() {
			return Flow::Lost;
		}
	}
	Flow::OwnerGone
}

/// Forwards server frames to the consumer, recording the first `ServerHello`.
async fn forward_responses(
	incoming: &Receiver<ServerFrame>,
	responses: &Sender<ServerFrame>,
	server_hello: &mut Option<ServerHello>,
) -> Flow {
	while let Ok(frame) = incoming.recv_async().await {
		// The marker id belongs to this link: a daemon frame cannot mark a loss.
		if frame.request_id == LOSS_MARKER {
			continue;
		}
		if server_hello.is_none()
			&& frame.request_id == 0
			&& let Some(server_frame::Body::Hello(hello)) = frame.body.as_ref()
		{
			*server_hello = Some(hello.clone());
		}
		if responses.send_async(frame).await.is_err() {
			return Flow::OwnerGone;
		}
	}
	Flow::Lost
}

/// Classifies how a lost transport's pump stopped: the loss when it was a lost
/// transport, the fault otherwise.
pub(crate) async fn settle(end: Option<TransportEnd>) -> Result<LinkLoss, io::Error> {
	let Some(end) = end else {
		return Ok(LinkLoss::Closed);
	};
	match end.await {
		Ok(()) => Ok(LinkLoss::Closed),
		Err(error) if is_transport_loss(error.kind()) => Ok(LinkLoss::Io(error)),
		Err(fault) => Err(fault),
	}
}

/// Redials until a transport is reattached or reconnecting must stop.
///
/// Before attempt `n` it waits `policy.delay(n)`. Each attempt dials, repeats
/// `hello` and requires `expected` back. A lost or unreachable transport moves
/// on to the next attempt; any other failure ends the loop at once.
pub(crate) async fn reestablish(
	connector: &dyn EnvConnector,
	policy: ReconnectPolicy,
	hello: &ClientFrame,
	expected: &ServerHello,
	lost: LinkLoss,
	link: &Link,
	epoch: u32,
	used: u32,
) -> Result<(DialedPipe, u32), ReconnectFailure> {
	let mut last = lost;
	for attempt in used.saturating_add(1)..=policy.attempts {
		link.set_status(LinkStatus::Reconnecting { epoch, attempt });
		tokio::time::sleep(policy.delay(attempt)).await;
		let attempted = tokio::time::timeout(
			policy.attempt_timeout,
			dial_and_handshake(connector, hello, expected, attempt),
		)
		.await;
		match attempted {
			Ok(Ok(dialed)) => return Ok((dialed, attempt)),
			Ok(Err(Rehello::Lost(loss))) => last = loss,
			Ok(Err(Rehello::Terminal(failure))) => return Err(failure),
			Err(_elapsed) => last = LinkLoss::TimedOut { after: policy.attempt_timeout },
		}
	}
	Err(ReconnectFailure::Exhausted { attempts: policy.attempts, last })
}

/// A failed repeated handshake.
enum Rehello {
	/// The new transport was lost too; the next attempt may succeed.
	Lost(LinkLoss),
	/// Reconnecting must stop.
	Terminal(ReconnectFailure),
}

/// One reattach attempt: dials, then repeats `hello` on the new transport.
async fn dial_and_handshake(
	connector: &dyn EnvConnector,
	hello: &ClientFrame,
	expected: &ServerHello,
	attempt: u32,
) -> Result<DialedPipe, Rehello> {
	let dialed = match connector.connect().await {
		Ok(dialed) => dialed,
		Err(error) if is_transport_loss(error.kind()) => {
			return Err(Rehello::Lost(LinkLoss::Io(error)));
		},
		Err(source) => return Err(Rehello::Terminal(ReconnectFailure::Refused { attempt, source })),
	};
	handshake(dialed, hello, expected, attempt).await
}

/// Repeats `hello` on a fresh transport and requires `expected` back.
async fn handshake(
	dialed: DialedPipe,
	hello: &ClientFrame,
	expected: &ServerHello,
	attempt: u32,
) -> Result<DialedPipe, Rehello> {
	let (pipe, end) = dialed.into_parts();
	let reply = if pipe.outgoing().send_async(hello.clone()).await.is_ok() {
		hello_reply(pipe.incoming()).await
	} else {
		None
	};
	let Some(reply) = reply else {
		drop(pipe);
		return Err(match settle(end).await {
			Ok(loss) => Rehello::Lost(loss),
			Err(fault) => Rehello::Terminal(ReconnectFailure::Fault(fault)),
		});
	};
	if reply.request_id != 0 {
		return Err(Rehello::Terminal(ReconnectFailure::InvalidHandshake { attempt }));
	}
	match reply.body {
		Some(server_frame::Body::Hello(actual)) => match hello_mismatch(expected, &actual) {
			Some(failure) => Err(Rehello::Terminal(failure)),
			None => Ok(DialedPipe { pipe, end }),
		},
		Some(server_frame::Body::Error(error)) => {
			Err(Rehello::Terminal(ReconnectFailure::Handshake { attempt, error }))
		},
		_ => Err(Rehello::Terminal(ReconnectFailure::InvalidHandshake { attempt })),
	}
}

/// Waits for the reply to a repeated hello, skipping unsolicited request-zero
/// events.
async fn hello_reply(incoming: &Receiver<ServerFrame>) -> Option<ServerFrame> {
	loop {
		let frame = incoming.recv_async().await.ok()?;
		let event = frame.request_id == 0
			&& !matches!(
				frame.body,
				Some(server_frame::Body::Hello(_) | server_frame::Body::Error(_))
			);
		if !event {
			return Some(frame);
		}
	}
}

/// Returns why `actual` is not the daemon that first answered `expected`.
///
/// Every `ServerHello` field counts: the schema revisions, the workspace, root,
/// document epoch, version, build, policy digest, workspace trust, sandbox
/// state and granted capabilities.
fn hello_mismatch(expected: &ServerHello, actual: &ServerHello) -> Option<ReconnectFailure> {
	if expected.schema_rev != actual.schema_rev {
		return Some(ReconnectFailure::SchemaChanged {
			field:    "schema_rev",
			expected: expected.schema_rev,
			actual:   actual.schema_rev,
		});
	}
	if expected.min_schema_rev != actual.min_schema_rev {
		return Some(ReconnectFailure::SchemaChanged {
			field:    "min_schema_rev",
			expected: expected.min_schema_rev,
			actual:   actual.min_schema_rev,
		});
	}
	let field = if expected.workspace_id != actual.workspace_id {
		"workspace_id"
	} else if expected.root_uri != actual.root_uri {
		"root_uri"
	} else if expected.server_epoch != actual.server_epoch {
		"server_epoch"
	} else if expected.server_version != actual.server_version {
		"server_version"
	} else if expected.server_build != actual.server_build {
		"server_build"
	} else if expected.policy_digest != actual.policy_digest {
		"policy_digest"
	} else if expected.workspace_trust != actual.workspace_trust {
		"workspace_trust"
	} else if expected.sandbox_state != actual.sandbox_state {
		"sandbox_state"
	} else if expected.capabilities != actual.capabilities {
		"capabilities"
	} else if expected != actual {
		"server_hello"
	} else {
		return None;
	};
	Some(ReconnectFailure::IdentityChanged { field })
}

/// Whether an I/O error marks a lost or unreachable transport, the only failure
/// a reconnect retries.
const fn is_transport_loss(kind: io::ErrorKind) -> bool {
	matches!(
		kind,
		io::ErrorKind::NotFound
			| io::ErrorKind::ConnectionRefused
			| io::ErrorKind::ConnectionReset
			| io::ErrorKind::ConnectionAborted
			| io::ErrorKind::NotConnected
			| io::ErrorKind::BrokenPipe
			| io::ErrorKind::TimedOut
			| io::ErrorKind::UnexpectedEof
			| io::ErrorKind::Interrupted
			| io::ErrorKind::AddrNotAvailable
			| io::ErrorKind::HostUnreachable
			| io::ErrorKind::NetworkUnreachable
			| io::ErrorKind::NetworkDown
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn cancel_of(request_id: u64) -> ClientFrame {
		ClientFrame {
			request_id: 0,
			body: Some(client_frame::Body::Cancel(omp_proto::env::v1::CancelRequest {
				target: Some(cancel_request::Target::TargetRequestId(request_id)),
				..Default::default()
			})),
			..ClientFrame::default()
		}
	}

	/// A Cancel the router granted on the connection of epoch 0 is refused on
	/// epoch 1, after the loss and the reconnect. The loss can land between the
	/// router's connected check and its grant, so a grant can outlive the
	/// connection it names; the epoch is what refuses it. The race is not
	/// reachable through the public API, so this pins the link rule directly.
	/// Mutation caught: `take_granted_cancel` ignoring the epoch, which
	/// forwards the stale Cancel to the replacement daemon.
	#[test]
	fn a_cancel_granted_on_an_old_epoch_is_refused_after_reconnect() {
		let link = Link::new();
		link.grant_cancel(7, 0);
		assert!(
			!link.take_granted_cancel(&cancel_of(7), 1),
			"a Cancel granted on epoch 0 passed the link on epoch 1"
		);
		assert!(
			!link.take_granted_cancel(&cancel_of(7), 0),
			"a refused grant was not consumed by the refusal"
		);

		link.grant_cancel(8, 1);
		assert!(link.take_granted_cancel(&cancel_of(8), 1), "a grant of the live epoch was refused");
	}
}
