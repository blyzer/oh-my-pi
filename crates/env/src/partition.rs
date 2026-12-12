//! Raw frame transports and deterministic client-side environment partitioning.

use std::{io, sync::Arc};

use flume::{Receiver, Sender};
use omp_core::{FastHashMap, FastHashSet, Str};
use omp_proto::env::v1::{
	ApprovalWithdrawn, ClientFrame, ReflectionWithdrawn, ServerFrame, client_frame, data_request,
	server_frame,
};
use thiserror::Error;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
	ClientError, DialedPipe, EnvClient, EnvConnector, InProcessEnvTransport, ReconnectPolicy,
	reconnect::{
		CONTROL_RESERVE, LINK_CAPACITY, LOSS_MARKER, Link, Loss, ReconnectFailure, Refusal,
		link_channels,
	},
};

/// Client-side endpoints of a raw environment frame transport.
#[derive(Debug)]
pub struct FramePipe {
	outgoing: Sender<ClientFrame>,
	incoming: Receiver<ServerFrame>,
}

impl FramePipe {
	/// Creates a raw client frame pipe from transport-owned endpoints.
	#[must_use]
	pub const fn new(outgoing: Sender<ClientFrame>, incoming: Receiver<ServerFrame>) -> Self {
		Self { outgoing, incoming }
	}

	/// Returns the endpoint used to send client frames.
	#[must_use]
	pub const fn outgoing(&self) -> &Sender<ClientFrame> {
		&self.outgoing
	}

	/// Returns the endpoint used to receive server frames.
	#[must_use]
	pub const fn incoming(&self) -> &Receiver<ServerFrame> {
		&self.incoming
	}

	/// Splits the pipe into its client-frame sender and server-frame receiver.
	#[must_use]
	pub fn into_parts(self) -> (Sender<ClientFrame>, Receiver<ServerFrame>) {
		(self.outgoing, self.incoming)
	}
}

/// Creates paired raw client endpoints and an in-process server transport.
///
/// A capacity of zero selects unbounded channels. A nonzero capacity creates
/// bounded channels with backpressure in both directions.
#[must_use]
pub fn in_process_frames(capacity: usize) -> (FramePipe, InProcessEnvTransport) {
	let (outgoing, requests) = channel(capacity);
	let (responses, incoming) = channel(capacity);
	(FramePipe::new(outgoing, incoming), InProcessEnvTransport::from_parts(requests, responses))
}

/// A failure that terminates a partition router task.
#[derive(Debug, Error)]
pub enum PartitionError {
	/// The final client transport closed.
	#[error("partitioned environment client transport closed")]
	ClientClosed,
	/// A backend transport closed.
	#[error("{backend} environment backend transport closed")]
	BackendClosed {
		/// Stable backend name used for diagnostics.
		backend: &'static str,
	},
	/// A backend rejected the hello exchange.
	#[error("{backend} environment backend rejected the hello")]
	Handshake {
		/// Stable backend name used for diagnostics.
		backend: &'static str,
		/// Typed protocol rejection.
		#[source]
		source:  ClientError,
	},
	/// A peer sent a non-hello frame during negotiation.
	#[error("{backend} environment peer sent an invalid hello")]
	InvalidHandshake {
		/// Stable peer name used for diagnostics.
		backend: &'static str,
	},
}

/// Deterministically partitions one environment client across two frame
/// backends.
pub struct PartitionedEnvTransport;

impl PartitionedEnvTransport {
	/// Spawns one router and returns the sole ID-minting client plus its task.
	///
	/// The returned join handle resolves to `Result<(), PartitionError>`. The
	/// router performs both backend handshakes when the client sends its hello,
	/// exposes only the remote backend's hello, and then merges backend frames.
	#[must_use]
	pub fn spawn(
		local: FramePipe,
		remote: FramePipe,
		remote_tools: Arc<FastHashSet<Str>>,
	) -> (EnvClient, JoinHandle<Result<(), PartitionError>>) {
		let (client, final_transport) = EnvClient::in_process(0);
		let task = tokio::spawn(route(final_transport, local, remote, remote_tools));
		(client, task)
	}

	/// Starts the router with a remote route that reconnects after a lost
	/// transport (ADR 0045, 2026-12-02 amendment).
	///
	/// `remote` is the first dialed daemon transport. After it is lost the link
	/// redials through `connector` per `policy`, repeats the client's hello, and
	/// reattaches only to a daemon whose `ServerHello` is unchanged. Remote
	/// requests in flight at the loss fail with `ClientError::OutcomeUnknown`
	/// and are never replayed. When reconnecting stops, the remote route closes
	/// with `ClientError::ReconnectFailed`-class outcomes and the Local backend
	/// keeps serving.
	#[must_use]
	pub fn spawn_reconnecting(
		local: FramePipe,
		remote: DialedPipe,
		remote_tools: Arc<FastHashSet<Str>>,
		connector: impl EnvConnector,
		policy: ReconnectPolicy,
	) -> (EnvClient, JoinHandle<Result<(), PartitionError>>) {
		let remote_link = Link::new();
		let client_link = Link::new();
		let (alive, closed) = watch::channel(());
		let (outgoing, incoming, _link_task) =
			link_channels(remote, connector, policy, Arc::clone(&remote_link), closed);
		let remote_pipe = FramePipe::new(outgoing, incoming);
		let (client, final_transport) = EnvClient::in_process_linked(0, Arc::clone(&client_link));
		let reconnect = Reconnect { remote: remote_link, client: client_link };
		let task = tokio::spawn(async move {
			let _alive = alive;
			route_reconnecting(final_transport, local, remote_pipe, remote_tools, Some(reconnect))
				.await
		});
		(client, task)
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Backend {
	Local,
	Remote,
}

impl Backend {
	const fn name(self) -> &'static str {
		match self {
			Self::Local => "local",
			Self::Remote => "remote",
		}
	}
}

async fn route(
	final_transport: InProcessEnvTransport,
	local: FramePipe,
	remote: FramePipe,
	remote_tools: Arc<FastHashSet<Str>>,
) -> Result<(), PartitionError> {
	route_reconnecting(final_transport, local, remote, remote_tools, None).await
}

/// Routes frames between the client and both backends, with an optional
/// reconnecting remote route.
async fn route_reconnecting(
	final_transport: InProcessEnvTransport,
	local: FramePipe,
	remote: FramePipe,
	remote_tools: Arc<FastHashSet<Str>>,
	reconnect: Option<Reconnect>,
) -> Result<(), PartitionError> {
	let (client_rx, client_tx) = final_transport.into_parts();
	let (local_tx, local_rx) = local.into_parts();
	let (mut remote_tx, remote_rx) = remote.into_parts();

	let forwarded = client_rx
		.recv_async()
		.await
		.map_err(|_| PartitionError::ClientClosed)?;
	if forwarded.request_id != 0
		|| !matches!(forwarded.body.as_ref(), Some(client_frame::Body::Hello(_)))
	{
		return Err(PartitionError::InvalidHandshake { backend: "client" });
	}
	local_tx
		.send_async(forwarded.clone())
		.await
		.map_err(|_| PartitionError::BackendClosed { backend: Backend::Local.name() })?;
	remote_tx
		.send_async(forwarded)
		.await
		.map_err(|_| PartitionError::BackendClosed { backend: Backend::Remote.name() })?;

	let (local_hello, remote_hello) = tokio::join!(
		receive_hello(&local_rx, Backend::Local),
		receive_hello(&remote_rx, Backend::Remote),
	);
	let _local_hello = local_hello?;
	let remote_hello = remote_hello?;
	client_tx
		.send_async(remote_hello)
		.await
		.map_err(|_| PartitionError::ClientClosed)?;

	let mut routes = Routes::default();
	let mut local_open = true;
	let mut remote_open = true;

	loop {
		tokio::select! {
			frame = client_rx.recv_async() => {
				let frame = frame.map_err(|_| PartitionError::ClientClosed)?;
				let (backend, invocation) = route_client_frame(&frame, &remote_tools, &routes);
				// A request is new when no route for its id exists yet.
				let link_epoch = if backend == Backend::Remote {
					reconnect.as_ref().and_then(|reconnect| reconnect.remote.connected_epoch())
				} else {
					None
				};
				let fresh_request = frame.request_id != 0
					&& opens_response_route(&frame)
					&& !routes.requests.contains_key(&frame.request_id);
				if backend == Backend::Remote
					&& reconnect
						.as_ref()
						.is_some_and(|reconnect| reconnect.remote.is_retired(&frame))
				{
					// The loss retired this request, so its frames never reach a new transport.
					continue;
				}
				if let Some(client_frame::Body::InvokeTool(invoke)) = frame.body.as_ref() {
					routes.invocations.insert(Str::from(invoke.invocation_id.clone()), backend);
				}
				if frame.request_id != 0 && opens_response_route(&frame) {
					routes.requests.insert(frame.request_id, backend);
					if let Some(invocation) = invocation {
						routes.request_invocations.insert(frame.request_id, invocation);
					}
				}
				let relayed = match frame.body.as_ref() {
					Some(client_frame::Body::ApprovalAnswer(answer)) => {
						routes.approvals.remove(&(frame.request_id, answer.query_id));
						Some(("approval", answer.query_id))
					},
					Some(client_frame::Body::ReflectionAnswer(answer)) => {
						routes.reflections.remove(&(frame.request_id, answer.query_id));
						Some(("reflection", answer.query_id))
					},
					_ => None,
				};
				if let Some((relay, query_id)) = relayed {
					let open = match backend { Backend::Local => local_open, Backend::Remote => remote_open };
					if !open {
						// The query closed with its backend and the router already
						// withdrew it from the client; nothing is left to answer it.
						tracing::debug!(
							request_id = frame.request_id,
							query_id,
							relay,
							backend = backend.name(),
							"dropped a relayed answer for a closed backend"
						);
						continue;
					}
				}
				if backend == Backend::Remote
					&& let Some(reconnect) = reconnect.as_ref()
					&& (!remote_open || reconnect.remote.is_failed() || link_epoch.is_none())
				{
					// Owner decision for ratification: a NEW request made while the remote route
					// redials fails at once, so it cannot stall Local or reach the new daemon late.
					// Frames of a request already in flight are dropped; its loss marker ends it as
					// OutcomeUnknown.
					if fresh_request {
						let refusal = if !remote_open || reconnect.remote.is_failed() {
							if let Some(failure) = reconnect.remote.failure() {
								reconnect.client.fail_shared(failure);
							}
							Refusal::Terminal
						} else {
							Refusal::Redialing
						};
						refuse_request(reconnect, &client_tx, &mut routes, frame.request_id, refusal).await?;
					}
					continue;
				}
				if backend == Backend::Remote && !remote_open {
					if frame.request_id != 0 {
						client_tx
							.send_async(ServerFrame {
								request_id: frame.request_id,
								body: Some(server_frame::Body::Error(omp_proto::env::v1::ProtocolError {
									code: omp_proto::env::v1::ProtocolErrorCode::Internal as i32,
									message: "remote environment backend closed".to_owned(),
									..Default::default()
								})),
								..ServerFrame::default()
							})
							.await
							.map_err(|_| PartitionError::ClientClosed)?;
					}
					continue;
				}
				if backend == Backend::Remote && let Some(reconnect) = reconnect.as_ref() {
					let Some(epoch) = link_epoch else {
						// Not connected: the refusal above has already ended this frame.
						continue;
					};
					// Never await here: a stalled remote route must not stop the Local route or
					// the client drop. A full queue is answered, not waited for.
					// A NEW request is never control: it must not take the reserved slots.
					let control = !fresh_request && is_control_frame(&frame);
					let limit = if control { LINK_CAPACITY } else { LINK_CAPACITY - CONTROL_RESERVE };
					let queued = if remote_tx.len() < limit {
						if fresh_request {
							reconnect.remote.queue_opening(&remote_tx, frame)
						} else {
							remote_tx.try_send(frame)
						}
					} else {
						Err(flume::TrySendError::Full(frame))
					};
					match queued {
						Ok(()) => {},
						Err(flume::TrySendError::Full(_frame)) if control => {
							// A control frame is never dropped silently. The remote route ends with a
							// typed cause, so every caller that waits on it learns the outcome.
							reconnect.remote.fail(ReconnectFailure::ControlQueueFull);
							remote_tx = dead_sender();
							if let Some(failure) = reconnect.remote.failure() {
								reconnect.client.fail_shared(failure);
							}
							lose_remote(reconnect, &client_tx, &mut routes).await?;
							remote_open = false;
							withdraw_relayed(Backend::Remote, &client_tx, &mut routes).await?;
						},
						Err(flume::TrySendError::Full(frame)) if fresh_request => {
							end_fresh_request(&mut routes, frame.request_id);
							// Retired like a redial refusal: the failed call's Cancel must not be sent
							// on the remote queue, where it would take a control slot for a request
							// the daemon never saw.
							reconnect.remote.discard(std::iter::once(frame.request_id));
							send_error(
								&client_tx,
								frame.request_id,
								omp_proto::env::v1::ProtocolErrorCode::ResourceExhausted,
								"remote environment backend is saturated",
							)
							.await?;
						},
						Err(flume::TrySendError::Full(frame)) => {
							if !end_in_flight_as_unknown(reconnect, &client_tx, &remote_tx, &mut routes, &frame, epoch).await? {
								// The Cancel of the ended request cannot be queued: the remote route fails with
								// the typed control error, as for any control frame.
								reconnect.remote.fail(ReconnectFailure::ControlQueueFull);
								remote_tx = dead_sender();
								if let Some(failure) = reconnect.remote.failure() {
									reconnect.client.fail_shared(failure);
								}
								lose_remote(reconnect, &client_tx, &mut routes).await?;
								remote_open = false;
								withdraw_relayed(Backend::Remote, &client_tx, &mut routes).await?;
							}
						},
						// The link ended; its closed branch fails the remote route.
						Err(flume::TrySendError::Disconnected(_)) => {},
					}
				} else {
					let target = match backend { Backend::Local => &local_tx, Backend::Remote => &remote_tx };
					target.send_async(frame).await.map_err(|_| PartitionError::BackendClosed { backend: backend.name() })?;
				}
			}
			frame = local_rx.recv_async(), if local_open => {
				if let Ok(frame) = frame {
					// The loss marker is the router's own frame, never a backend's.
					if frame.request_id != LOSS_MARKER {
						forward_server_frame(frame, Backend::Local, &client_tx, &mut routes).await?;
					}
				} else {
					local_open = false;
					withdraw_relayed(Backend::Local, &client_tx, &mut routes).await?;
				}
			},
			frame = remote_rx.recv_async(), if remote_open => {
				if let Ok(frame) = frame {
					if frame.request_id == LOSS_MARKER && let Some(reconnect) = reconnect.as_ref() {
						lose_remote(reconnect, &client_tx, &mut routes).await?;
						withdraw_relayed(Backend::Remote, &client_tx, &mut routes).await?;
					} else {
						forward_server_frame(frame, Backend::Remote, &client_tx, &mut routes).await?;
					}
				} else {
					if let Some(reconnect) = reconnect.as_ref() {
						let failure = reconnect.remote.failure().unwrap_or_else(|| {
							Arc::new(ReconnectFailure::Fault(io::Error::new(
								io::ErrorKind::BrokenPipe,
								"remote environment link ended",
							)))
						});
						reconnect.client.fail_shared(failure);
						lose_remote(reconnect, &client_tx, &mut routes).await?;
					}
					let closed_requests = routes
						.requests
						.iter()
						.filter_map(|(request_id, backend)| (*backend == Backend::Remote).then_some(*request_id))
						.collect::<Vec<_>>();
					for request_id in closed_requests {
						client_tx
							.send_async(ServerFrame {
								request_id,
								body: Some(server_frame::Body::Error(omp_proto::env::v1::ProtocolError {
									code: omp_proto::env::v1::ProtocolErrorCode::Internal as i32,
									message: "remote environment backend closed".to_owned(),
									..Default::default()
								})),
								..ServerFrame::default()
							})
							.await
							.map_err(|_| PartitionError::ClientClosed)?;
						routes.requests.remove(&request_id);
						if let Some(invocation) = routes.request_invocations.remove(&request_id) {
							routes.invocations.remove(&invocation);
						}
					}
					remote_open = false;
					withdraw_relayed(Backend::Remote, &client_tx, &mut routes).await?;
				}
			},
		}
		if !local_open && !remote_open {
			return Err(PartitionError::BackendClosed { backend: "local and remote" });
		}
	}
}

/// Router-owned correlation tables.
#[derive(Default)]
struct Routes {
	/// Backend serving each open invocation.
	invocations:         FastHashMap<Str, Backend>,
	/// Backend serving each request that opened a response route.
	requests:            FastHashMap<u64, Backend>,
	/// Invocation pinned by each request route.
	request_invocations: FastHashMap<u64, Str>,
	/// Relayed approval queries forwarded to the client and not yet answered
	/// or withdrawn, keyed by `(request_id, query_id)` and owned by the backend
	/// that raised them. They outlive their request route, because a detached
	/// command keeps its prompt open after the issuing request ended.
	approvals:           FastHashMap<(u64, u64), Backend>,
	/// Relayed reflection queries forwarded to the client and not yet
	/// answered or withdrawn, keyed and owned like `approvals`.
	reflections:         FastHashMap<(u64, u64), Backend>,
}

/// The reconnecting remote route's shared state: its link and the client's.
pub(crate) struct Reconnect {
	/// The remote link, which reports why reconnecting stopped.
	pub(crate) remote: Arc<Link>,
	/// The client's link, whose pending requests a remote loss retires.
	pub(crate) client: Arc<Link>,
}

/// Fails every remote request the router routed, then marks the loss on the
/// client's link. The marker follows the frames already forwarded, so responses
/// received before the loss are delivered first.
async fn lose_remote(
	reconnect: &Reconnect,
	client: &Sender<ServerFrame>,
	routes: &mut Routes,
) -> Result<(), PartitionError> {
	let lost = routes
		.requests
		.extract_if(|_, backend| *backend == Backend::Remote)
		.map(|(request_id, _)| request_id)
		.collect::<Vec<u64>>();
	for request_id in &lost {
		if let Some(invocation) = routes.request_invocations.remove(request_id) {
			routes.invocations.remove(&invocation);
		}
	}
	routes
		.invocations
		.retain(|_, backend| *backend != Backend::Remote);
	reconnect.remote.discard(lost.iter().copied());
	reconnect.client.push_loss(Loss::Requests(lost));
	reconnect.remote.acknowledge_loss();
	client
		.send_async(ServerFrame { request_id: LOSS_MARKER, ..ServerFrame::default() })
		.await
		.map_err(|_| PartitionError::ClientClosed)
}

/// Control frames take the reserved queue slots, and a control frame that
/// cannot be queued fails the remote route. Every frame kind is control by
/// default, so a new kind is never silently droppable. The only data frames are
/// the stream chunks and stdin, whose loss ends their request as
/// `OutcomeUnknown` with a Cancel on the live daemon (see
/// `end_in_flight_as_unknown`).
fn is_control_frame(frame: &ClientFrame) -> bool {
	!matches!(
		frame.body,
		Some(
			client_frame::Body::ArgText(_)
				| client_frame::Body::Stdin(_)
				| client_frame::Body::ArgsCommitted(_)
				| client_frame::Body::BlobPutChunk(_)
		)
	)
}

/// A sender whose receiver is already gone. Replacing the router's sender with
/// it drops the last request sender of the remote link, which then ends.
fn dead_sender() -> Sender<ClientFrame> {
	let (sender, _receiver) = flume::bounded(1);
	sender
}

/// Refuses a NEW remote request before it is sent. The refusal travels as a
/// loss marker, in order with the frames the client already holds, and the
/// client fails the call with the matching typed error. The id is retired: the
/// Cancel that the failed call's guard queues on drop, and any later frame of
/// the request, are never sent on a transport, because the daemon never saw the
/// request.
async fn refuse_request(
	reconnect: &Reconnect,
	client: &Sender<ServerFrame>,
	routes: &mut Routes,
	request_id: u64,
	refusal: Refusal,
) -> Result<(), PartitionError> {
	end_fresh_request(routes, request_id);
	reconnect.remote.discard(std::iter::once(request_id));
	reconnect
		.client
		.push_loss(Loss::Refused { request_id, refusal });
	client
		.send_async(ServerFrame { request_id: LOSS_MARKER, ..ServerFrame::default() })
		.await
		.map_err(|_| PartitionError::ClientClosed)
}

/// Forgets the route of a request the router refused before sending it.
fn end_fresh_request(routes: &mut Routes, request_id: u64) {
	routes.requests.remove(&request_id);
	if let Some(invocation) = routes.request_invocations.remove(&request_id) {
		routes.invocations.remove(&invocation);
	}
}

/// Answers request `request_id` with a typed protocol error.
async fn send_error(
	client: &Sender<ServerFrame>,
	request_id: u64,
	code: omp_proto::env::v1::ProtocolErrorCode,
	message: &str,
) -> Result<(), PartitionError> {
	client
		.send_async(ServerFrame {
			request_id,
			body: Some(server_frame::Body::Error(omp_proto::env::v1::ProtocolError {
				code: code as i32,
				message: message.to_owned(),
				..Default::default()
			})),
			..ServerFrame::default()
		})
		.await
		.map_err(|_| PartitionError::ClientClosed)
}

/// The invocation a follow-up frame belongs to, when its body names one.
fn frame_invocation(frame: &ClientFrame) -> Option<&str> {
	match frame.body.as_ref()? {
		client_frame::Body::ArgText(value) => Some(value.invocation_id.as_str()),
		client_frame::Body::ArgsCommitted(value) => Some(value.invocation_id.as_str()),
		client_frame::Body::Interrupt(value) => Some(value.invocation_id.as_str()),
		client_frame::Body::Admission(value) => Some(value.invocation_id.as_str()),
		_ => None,
	}
}

/// Ends the in-flight remote request a follow-up frame belongs to, because the
/// bounded remote queue is full and the frame cannot be sent. The caller sees
/// `OutcomeUnknown`, and no frame of that request reaches a later transport.
async fn end_in_flight_as_unknown(
	reconnect: &Reconnect,
	client: &Sender<ServerFrame>,
	remote_tx: &Sender<ClientFrame>,
	routes: &mut Routes,
	frame: &ClientFrame,
	epoch: u32,
) -> Result<bool, PartitionError> {
	let owner = if frame.request_id != 0 && routes.requests.contains_key(&frame.request_id) {
		Some(frame.request_id)
	} else {
		frame_invocation(frame).and_then(|id| {
			routes
				.request_invocations
				.iter()
				.find(|(_, invocation)| invocation.as_str() == id)
				.map(|(request_id, _)| *request_id)
		})
	};
	let Some(request_id) = owner else {
		// No live request owns the frame: it belongs to a request already ended.
		return Ok(true);
	};
	// A request whose invoke is still queued is ended without a Cancel: the link
	// filter drops that invoke, so the daemon never runs it (ADR 0045, owner
	// decision 2026-12-12). Otherwise the daemon keeps running the request on this
	// live connection, so its Cancel is granted on this connection's epoch; a loss
	// clears the grant, and a grant of an older epoch is refused. If it cannot be
	// queued, the caller fails the route.
	let claimed = reconnect.remote.claim_unforwarded(request_id);
	if !claimed {
		reconnect.remote.grant_cancel(request_id, epoch);
		let cancel = ClientFrame {
			request_id: 0,
			body: Some(client_frame::Body::Cancel(omp_proto::env::v1::CancelRequest {
				target: Some(omp_proto::env::v1::cancel_request::Target::TargetRequestId(request_id)),
				..Default::default()
			})),
			scope: frame.scope.clone(),
			..ClientFrame::default()
		};
		if remote_tx.try_send(cancel).is_err() {
			return Ok(false);
		}
	}
	end_fresh_request(routes, request_id);
	reconnect.remote.discard(std::iter::once(request_id));
	reconnect.client.push_loss(Loss::Requests(vec![request_id]));
	client
		.send_async(ServerFrame { request_id: LOSS_MARKER, ..ServerFrame::default() })
		.await
		.map_err(|_| PartitionError::ClientClosed)?;
	Ok(true)
}

/// Withdraws every open approval and reflection query that `backend` raised.
///
/// The merged client transport outlives one backend, so the client would
/// otherwise hold the queries of a backend that can neither take their
/// answers nor withdraw them.
async fn withdraw_relayed(
	backend: Backend,
	client: &Sender<ServerFrame>,
	routes: &mut Routes,
) -> Result<(), PartitionError> {
	let approvals = routes
		.approvals
		.extract_if(|_, owner| *owner == backend)
		.map(|((request_id, query_id), _)| {
			(request_id, server_frame::Body::ApprovalWithdrawn(ApprovalWithdrawn { query_id }))
		});
	let reflections = routes
		.reflections
		.extract_if(|_, owner| *owner == backend)
		.map(|((request_id, query_id), _)| {
			(request_id, server_frame::Body::ReflectionWithdrawn(ReflectionWithdrawn { query_id }))
		});
	for (request_id, body) in approvals.chain(reflections) {
		client
			.send_async(ServerFrame { request_id, body: Some(body), ..ServerFrame::default() })
			.await
			.map_err(|_| PartitionError::ClientClosed)?;
	}
	Ok(())
}

async fn receive_hello(
	receiver: &Receiver<ServerFrame>,
	backend: Backend,
) -> Result<ServerFrame, PartitionError> {
	let frame = receiver
		.recv_async()
		.await
		.map_err(|_| PartitionError::BackendClosed { backend: backend.name() })?;
	if frame.request_id != 0 {
		return Err(PartitionError::InvalidHandshake { backend: backend.name() });
	}
	match frame.body.as_ref() {
		Some(server_frame::Body::Hello(_)) => Ok(frame),
		Some(server_frame::Body::Error(error)) => Err(PartitionError::Handshake {
			backend: backend.name(),
			source:  ClientError::Protocol(error.clone()),
		}),
		_ => Err(PartitionError::InvalidHandshake { backend: backend.name() }),
	}
}

fn route_client_frame(
	frame: &ClientFrame,
	remote_tools: &FastHashSet<Str>,
	routes: &Routes,
) -> (Backend, Option<Str>) {
	let Routes { invocations, requests, reflections, .. } = routes;
	let remote = Backend::Remote;
	let local = Backend::Local;
	match frame.body.as_ref() {
		Some(client_frame::Body::Hello(_)) => (remote, None),
		Some(client_frame::Body::InvokeTool(invoke)) => {
			let id = Str::from(invoke.invocation_id.clone());
			let backend = if remote_tools.contains(invoke.name.as_str()) {
				remote
			} else {
				local
			};
			// The router owns this map; this insertion is performed by the caller below.
			(backend, Some(id))
		},
		Some(client_frame::Body::ArgText(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		Some(client_frame::Body::ArgsCommitted(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		Some(client_frame::Body::Interrupt(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		Some(client_frame::Body::Admission(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		Some(client_frame::Body::EditRepairAnswer(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		Some(client_frame::Body::AcpDocumentAnswer(value)) => {
			invocation_route(&value.invocation_id, invocations)
		},
		// The backend that raised the query owns the issuing request; a request
		// whose route ended (a detached command) defaults to the environment.
		Some(client_frame::Body::ApprovalAnswer(_)) => {
			(requests.get(&frame.request_id).copied().unwrap_or(remote), None)
		},
		// Only the backend that raised a reflection query can take its answer;
		// the query outlives its request route as an approval's does.
		Some(client_frame::Body::ReflectionAnswer(answer)) => (
			reflections
				.get(&(frame.request_id, answer.query_id))
				.or_else(|| requests.get(&frame.request_id))
				.copied()
				.unwrap_or(remote),
			None,
		),
		// Only the environment relays approvals, so only it holds this
		// connection's session grants.
		Some(client_frame::Body::RevokeApprovalGrants(_)) => (remote, None),
		Some(client_frame::Body::Cancel(cancel)) => match cancel.target.as_ref() {
			Some(omp_proto::env::v1::cancel_request::Target::TargetRequestId(id)) => {
				(requests.get(id).copied().unwrap_or(remote), None)
			},
			Some(omp_proto::env::v1::cancel_request::Target::InvocationId(id)) => {
				invocation_route(id, invocations)
			},
			Some(omp_proto::env::v1::cancel_request::Target::Exec(_)) | None => (remote, None),
		},
		Some(client_frame::Body::Data(data)) => (route_data(data.body.as_ref()), None),
		Some(client_frame::Body::WorkspaceUpdateCheck(_)) => (local, None),
		Some(
			client_frame::Body::EvalReset(_)
			| client_frame::Body::AcpBind(_)
			| client_frame::Body::OpenSession(_)
			| client_frame::Body::CloseSession(_)
			| client_frame::Body::Exec(_)
			| client_frame::Body::Stdin(_)
			| client_frame::Body::Signal(_)
			| client_frame::Body::Resize(_)
			| client_frame::Body::StartProcess(_)
			| client_frame::Body::ListProcesses(_)
			| client_frame::Body::AttachOutput(_)
			| client_frame::Body::SendInput(_)
			| client_frame::Body::SignalProcess(_)
			| client_frame::Body::StopProcess(_)
			| client_frame::Body::BlobStat(_)
			| client_frame::Body::BlobGet(_)
			| client_frame::Body::BlobPutChunk(_)
			| client_frame::Body::BlobPutCommit(_)
			| client_frame::Body::BlobDelete(_)
			| client_frame::Body::Retire(_)
			| client_frame::Body::HttpRequest(_)
			| client_frame::Body::InvokeDevice(_)
			| client_frame::Body::Shutdown(_)
			| client_frame::Body::RegisterPresence(_)
			| client_frame::Body::ReleasePresence(_)
			| client_frame::Body::GetProcess(_)
			| client_frame::Body::RestartProcess(_),
		)
		| None => (remote, None),
	}
}

const fn opens_response_route(frame: &ClientFrame) -> bool {
	!matches!(
		frame.body.as_ref(),
		Some(
			client_frame::Body::AcpDocumentAnswer(_)
				| client_frame::Body::ApprovalAnswer(_)
				| client_frame::Body::ReflectionAnswer(_)
				| client_frame::Body::RevokeApprovalGrants(_)
		)
	)
}

fn invocation_route(id: &str, routes: &FastHashMap<Str, Backend>) -> (Backend, Option<Str>) {
	let id = Str::from(id);
	(routes.get(&id).copied().unwrap_or(Backend::Remote), Some(id))
}

const fn route_data(body: Option<&data_request::Body>) -> Backend {
	match body {
		Some(
			data_request::Body::Worker(_)
			| data_request::Body::Site(_)
			| data_request::Body::Resource(_)
			| data_request::Body::Mcp(_),
		) => Backend::Local,
		Some(
			data_request::Body::Document(_)
			| data_request::Body::Walk(_)
			| data_request::Body::Search(_)
			| data_request::Body::Workspace(_)
			| data_request::Body::Worktree(_)
			| data_request::Body::DetachExec(_)
			| data_request::Body::RepositorySnapshot(_)
			| data_request::Body::PrivilegedMutation(_)
			| data_request::Body::ExecSession(_)
			| data_request::Body::DapLaunch(_)
			| data_request::Body::DapAttach(_)
			| data_request::Body::DapAction(_)
			| data_request::Body::HostInfo(_)
			| data_request::Body::WorkspaceRoots(_)
			| data_request::Body::Visibility(_),
		)
		| None => Backend::Remote,
	}
}

async fn forward_server_frame(
	frame: ServerFrame,
	backend: Backend,
	client: &Sender<ServerFrame>,
	routes: &mut Routes,
) -> Result<(), PartitionError> {
	match frame.body.as_ref() {
		Some(server_frame::Body::Verdict(verdict)) => {
			let id = Str::from(verdict.invocation_id.clone());
			routes.invocations.remove(&id);
			routes.request_invocations.retain(|request, invocation| {
				let keep = invocation != &id;
				if !keep {
					routes.requests.remove(request);
				}
				keep
			});
		},
		Some(server_frame::Body::Error(_)) => {
			routes.requests.remove(&frame.request_id);
			if let Some(invocation) = routes.request_invocations.remove(&frame.request_id) {
				routes.invocations.remove(&invocation);
			}
		},
		Some(server_frame::Body::ApprovalQuery(query)) => {
			routes
				.approvals
				.insert((frame.request_id, query.query_id), backend);
		},
		Some(server_frame::Body::ApprovalWithdrawn(withdrawn)) => {
			routes
				.approvals
				.remove(&(frame.request_id, withdrawn.query_id));
		},
		Some(server_frame::Body::ReflectionQuery(query)) => {
			routes
				.reflections
				.insert((frame.request_id, query.query_id), backend);
		},
		Some(server_frame::Body::ReflectionWithdrawn(withdrawn)) => {
			routes
				.reflections
				.remove(&(frame.request_id, withdrawn.query_id));
		},
		_ => {},
	}
	client
		.send_async(frame)
		.await
		.map_err(|_| PartitionError::ClientClosed)
}

fn channel<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
	if capacity == 0 {
		flume::unbounded()
	} else {
		flume::bounded(capacity)
	}
}
#[cfg(test)]
mod tests {
	use std::time::Duration;

	use omp_proto::env::v1::{
		AcpBind, AcpDocumentAnswer, AcpReadQuery, AcpWriteQuery, ApprovalAnswer, ApprovalDecision,
		ApprovalQuery, ApprovalSpec, ArgText, ClientHello, DataRequest, DocumentOp, EditRepairAnswer,
		EditRepairQuery, EvalResetRequest, InvokeTool, ReflectionAnswer, ReflectionQuery,
		RegisterPresence, RevokeApprovalGrants, ServerHello, Update, reflection_answer,
	};

	use super::*;
	use crate::{ApprovalQueryEvent, ReflectionQueryEvent};

	fn frame_of(body: client_frame::Body) -> ClientFrame {
		ClientFrame { request_id: 7, body: Some(body), ..ClientFrame::default() }
	}

	/// Review 822c P1-2: frames the daemon awaits are control; only the stream
	/// chunks that a lost frame can end without the daemon hanging are data.
	/// Mutation caught: the reviewed data default, which classed Signal, Stdin,
	/// Resize, answers and Admission as data (silently droppable).
	#[test]
	fn frames_the_daemon_awaits_are_control_and_only_stream_chunks_and_stdin_are_data() {
		for body in [
			client_frame::Body::Signal(Default::default()),
			client_frame::Body::Resize(Default::default()),
			client_frame::Body::EditRepairAnswer(Default::default()),
			client_frame::Body::Admission(Default::default()),
			client_frame::Body::Cancel(Default::default()),
			client_frame::Body::Interrupt(Default::default()),
		] {
			let frame = frame_of(body);
			assert!(is_control_frame(&frame), "not control: {frame:?}");
		}
		for body in [
			client_frame::Body::ArgText(Default::default()),
			client_frame::Body::ArgsCommitted(Default::default()),
			client_frame::Body::BlobPutChunk(Default::default()),
			client_frame::Body::Stdin(Default::default()),
		] {
			let frame = frame_of(body);
			assert!(!is_control_frame(&frame), "not data: {frame:?}");
		}
	}

	#[test]
	fn visibility_receipts_route_to_environment_authority() {
		let body = data_request::Body::Visibility(omp_proto::env::v1::VisibilityAuthorization {
			..Default::default()
		});
		assert_eq!(route_data(Some(&body)), Backend::Remote);
	}

	async fn receive(transport: &InProcessEnvTransport) -> ClientFrame {
		tokio::time::timeout(Duration::from_secs(2), transport.recv())
			.await
			.expect("backend receive timed out")
			.expect("router closed backend")
	}

	async fn send(pipe: &FramePipe, frame: ClientFrame) {
		tokio::time::timeout(Duration::from_secs(2), pipe.outgoing().send_async(frame))
			.await
			.expect("client send timed out")
			.expect("router closed client input");
	}

	fn frame(request_id: u64, body: client_frame::Body) -> ClientFrame {
		ClientFrame { request_id, body: Some(body), ..ClientFrame::default() }
	}

	#[test]
	fn edit_repair_answers_follow_the_invoking_backend() {
		let remote_tools = FastHashSet::default();
		let mut invocations = FastHashMap::default();
		invocations.insert(Str::from("local-edit"), Backend::Local);
		invocations.insert(Str::from("remote-edit"), Backend::Remote);
		let requests = FastHashMap::default();

		for (invocation_id, expected) in [
			("local-edit", Backend::Local),
			("remote-edit", Backend::Remote),
			("missing-edit", Backend::Remote),
		] {
			let answer = frame(
				91,
				client_frame::Body::EditRepairAnswer(EditRepairAnswer {
					invocation_id: invocation_id.into(),
					..EditRepairAnswer::default()
				}),
			);
			let (actual, pinned_invocation) = route_client_frame(&answer, &remote_tools, &Routes {
				invocations: invocations.clone(),
				requests: requests.clone(),
				..Routes::default()
			});
			assert_eq!(actual, expected);
			assert_eq!(pinned_invocation.as_deref(), Some(invocation_id));
		}
	}

	#[test]
	fn approval_answers_follow_the_owning_request_backend() {
		let remote_tools = FastHashSet::default();
		let mut invocations = FastHashMap::default();
		invocations.insert(Str::from("local-call"), Backend::Local);
		let mut requests = FastHashMap::default();
		requests.insert(71, Backend::Local);
		requests.insert(72, Backend::Remote);

		for (request_id, expected) in
			[(71, Backend::Local), (72, Backend::Remote), (73, Backend::Remote)]
		{
			let answer = frame(
				request_id,
				client_frame::Body::ApprovalAnswer(ApprovalAnswer { query_id: 1, decision: None }),
			);
			let (actual, pinned_invocation) = route_client_frame(&answer, &remote_tools, &Routes {
				invocations: invocations.clone(),
				requests: requests.clone(),
				..Routes::default()
			});
			assert_eq!(actual, expected);
			assert!(pinned_invocation.is_none(), "an approval answer pinned an invocation");
			assert!(!opens_response_route(&answer));
		}
	}

	#[tokio::test]
	async fn approval_queries_merge_without_rewriting_routes() {
		let (client, merged) = flume::unbounded();
		let mut routes = Routes::default();
		routes
			.invocations
			.insert(Str::from("bash-1"), Backend::Remote);
		routes.requests.insert(81, Backend::Remote);
		routes.request_invocations.insert(81, Str::from("bash-1"));
		let frames = [
			ServerFrame {
				request_id: 81,
				body: Some(server_frame::Body::ApprovalQuery(ApprovalQuery {
					query_id:      1,
					invocation_id: None,
					reasons:       vec![ApprovalSpec {
						kind: "sandbox_amendment".into(),
						subject: "echo x > .git/a".into(),
						..ApprovalSpec::default()
					}],
					created_at_ms: 5,
				})),
				..ServerFrame::default()
			},
			ServerFrame {
				request_id: 81,
				body: Some(server_frame::Body::ApprovalWithdrawn(ApprovalWithdrawn { query_id: 1 })),
				..ServerFrame::default()
			},
		];

		let open = [Some(Backend::Remote), None];
		for (frame, open) in frames.into_iter().zip(open) {
			forward_server_frame(frame.clone(), Backend::Remote, &client, &mut routes)
				.await
				.expect("merge approval frame");
			assert_eq!(
				merged
					.recv_async()
					.await
					.expect("receive merged approval frame"),
				frame
			);
			assert_eq!(routes.approvals.get(&(81, 1)).copied(), open);
		}
		assert_eq!(routes.requests.get(&81), Some(&Backend::Remote));
		assert_eq!(routes.request_invocations.get(&81).map(Str::as_str), Some("bash-1"));
		assert_eq!(routes.invocations.get("bash-1"), Some(&Backend::Remote));
	}

	fn approval_query(request_id: u64, query_id: u64) -> ServerFrame {
		ServerFrame {
			request_id,
			body: Some(server_frame::Body::ApprovalQuery(ApprovalQuery {
				query_id,
				..ApprovalQuery::default()
			})),
			..ServerFrame::default()
		}
	}

	fn approval_withdrawn(request_id: u64, query_id: u64) -> ServerFrame {
		ServerFrame {
			request_id,
			body: Some(server_frame::Body::ApprovalWithdrawn(ApprovalWithdrawn { query_id })),
			..ServerFrame::default()
		}
	}

	fn approval_answer(request_id: u64, query_id: u64) -> ClientFrame {
		frame(
			request_id,
			client_frame::Body::ApprovalAnswer(ApprovalAnswer { query_id, decision: None }),
		)
	}

	async fn merged(pipe: &FramePipe) -> ServerFrame {
		tokio::time::timeout(Duration::from_secs(2), pipe.incoming().recv_async())
			.await
			.expect("merged frame timed out")
			.expect("router closed final responses")
	}

	async fn accept_hello(backend: &InProcessEnvTransport) {
		assert!(matches!(receive(backend).await.body, Some(client_frame::Body::Hello(_))));
		backend
			.send(ServerFrame {
				body: Some(server_frame::Body::Hello(ServerHello::default())),
				..ServerFrame::default()
			})
			.await
			.expect("send backend hello");
	}

	/// A closed backend can neither decide nor withdraw the prompts it raised,
	/// so the router withdraws exactly its unanswered queries, keeps the other
	/// backend's open, and drops a late answer instead of ending the client.
	#[tokio::test]
	async fn closing_a_backend_withdraws_only_its_open_approval_queries() {
		let (final_pipe, final_transport) = in_process_frames(8);
		let (local_pipe, local_transport) = in_process_frames(8);
		let (remote_pipe, remote_transport) = in_process_frames(8);
		let mut tools = FastHashSet::default();
		tools.insert(Str::from("bash"));
		let router = tokio::spawn(route(final_transport, local_pipe, remote_pipe, Arc::new(tools)));

		send(&final_pipe, frame(0, client_frame::Body::Hello(ClientHello::default()))).await;
		accept_hello(&local_transport).await;
		accept_hello(&remote_transport).await;
		assert!(matches!(merged(&final_pipe).await.body, Some(server_frame::Body::Hello(_))));

		// Requests 81 and 82 run the daemon's bash; 90 runs a local tool.
		for (request_id, name) in [(81, "bash"), (82, "bash"), (90, "ask")] {
			let invoke = InvokeTool {
				invocation_id: format!("call-{request_id}"),
				name: name.into(),
				..InvokeTool::default()
			};
			send(&final_pipe, frame(request_id, client_frame::Body::InvokeTool(invoke))).await;
		}
		for (backend, request_id) in
			[(&remote_transport, 81), (&remote_transport, 82), (&local_transport, 90)]
		{
			assert_eq!(receive(backend).await.request_id, request_id);
		}
		for (backend, request_id, query_id) in
			[(&remote_transport, 81, 1), (&remote_transport, 82, 2), (&local_transport, 90, 1)]
		{
			backend
				.send(approval_query(request_id, query_id))
				.await
				.expect("send approval query");
		}
		let mut queried = Vec::new();
		for _ in 0..3 {
			let query = merged(&final_pipe).await;
			assert!(matches!(query.body, Some(server_frame::Body::ApprovalQuery(_))));
			queried.push(query.request_id);
		}
		queried.sort_unstable();
		assert_eq!(queried, [81, 82, 90]);

		send(&final_pipe, approval_answer(82, 2)).await;
		assert_eq!(receive(&remote_transport).await, approval_answer(82, 2));

		drop(remote_transport);
		let closed_first = merged(&final_pipe).await;
		assert_eq!(closed_first.request_id, 81);
		assert!(matches!(closed_first.body, Some(server_frame::Body::Error(_))));
		let closed_second = merged(&final_pipe).await;
		assert_eq!(closed_second.request_id, 82);
		assert!(matches!(closed_second.body, Some(server_frame::Body::Error(_))));
		assert_eq!(merged(&final_pipe).await, approval_withdrawn(81, 1));
		// The late answer to the closed daemon is dropped; the router still
		// carries the local backend's answer that follows it.
		send(&final_pipe, approval_answer(81, 1)).await;
		send(&final_pipe, approval_answer(90, 1)).await;
		assert_eq!(receive(&local_transport).await, approval_answer(90, 1));

		// Only (81, 1) was withdrawn: the answered daemon query and the local
		// query produce nothing ahead of the next local frame.
		let sentinel = ServerFrame {
			request_id: 90,
			body: Some(server_frame::Body::Update(Update {
				invocation_id: "call-90".into(),
				..Update::default()
			})),
			..ServerFrame::default()
		};
		local_transport
			.send(sentinel.clone())
			.await
			.expect("send local update");
		assert_eq!(merged(&final_pipe).await, sentinel);

		drop(final_pipe);
		let result = tokio::time::timeout(Duration::from_secs(2), router)
			.await
			.expect("router shutdown timed out")
			.expect("router task panicked");
		assert!(matches!(result, Err(PartitionError::ClientClosed)), "{result:?}");
	}

	/// A partitioned client's response transport outlives the daemon, so the
	/// daemon's open prompt reaches the client's queue as a withdrawal and can
	/// no longer be answered.
	#[tokio::test]
	async fn partitioned_client_loses_daemon_queries_when_the_daemon_closes() {
		const WAIT: Duration = Duration::from_secs(2);
		let (local_pipe, local_transport) = in_process_frames(8);
		let (remote_pipe, remote_transport) = in_process_frames(8);
		let (client, router) =
			PartitionedEnvTransport::spawn(local_pipe, remote_pipe, Arc::new(FastHashSet::default()));
		let (hello, (), ()) = tokio::join!(
			client.hello(ClientHello::default()),
			accept_hello(&local_transport),
			accept_hello(&remote_transport),
		);
		hello.expect("partitioned hello");
		let approvals = client.approval_queries();

		remote_transport
			.send(approval_query(81, 1))
			.await
			.expect("send daemon approval query");
		assert!(matches!(
			tokio::time::timeout(WAIT, approvals.recv_async())
				.await
				.expect("approval query timed out"),
			Ok(ApprovalQueryEvent::Requested { request_id: 81, .. })
		));

		drop(remote_transport);
		assert_eq!(
			tokio::time::timeout(WAIT, approvals.recv_async())
				.await
				.expect("approval withdrawal timed out"),
			Ok(ApprovalQueryEvent::Withdrawn { request_id: 81, query_id: 1 })
		);
		assert!(matches!(
			client
				.answer_approval(81, 1, ApprovalDecision {
					approved: true,
					..ApprovalDecision::default()
				})
				.await,
			Err(ClientError::ApprovalQueryClosed { request_id: 81, query_id: 1 })
		));

		drop(client);
		let result = tokio::time::timeout(WAIT, router)
			.await
			.expect("router shutdown timed out")
			.expect("router task panicked");
		// The session host stayed open, so only the client's close ends it.
		assert!(matches!(result, Err(PartitionError::ClientClosed)), "{result:?}");
		drop(local_transport);
	}

	/// W8 evidence (ADR 0045): a closed remote backend leaves an in-flight
	/// invocation stream pending, and a later remote-bound frame ends the
	/// router, dropping an unrelated local stream. This pins the containment
	/// gap; the containment fix inverts it into the acceptance test.
	#[tokio::test]
	async fn w8_probe_remote_close_leaves_stream_pending_then_drops_local_stream() {
		const WAIT: Duration = Duration::from_millis(200);
		let (local_pipe, local_transport) = in_process_frames(8);
		let (remote_pipe, remote_transport) = in_process_frames(8);
		let mut remote_tools = FastHashSet::default();
		remote_tools.insert(Str::from("bash"));
		let (client, router) =
			PartitionedEnvTransport::spawn(local_pipe, remote_pipe, Arc::new(remote_tools));
		let (hello, (), ()) = tokio::join!(
			client.hello(ClientHello::default()),
			accept_hello(&local_transport),
			accept_hello(&remote_transport),
		);
		hello.expect("partitioned hello");

		let mut remote = client
			.invoke(InvokeTool {
				invocation_id: "remote-in-flight".into(),
				name: "bash".into(),
				..InvokeTool::default()
			})
			.await
			.expect("open remote invocation");
		assert!(matches!(
			receive(&remote_transport).await.body,
			Some(client_frame::Body::InvokeTool(_))
		));
		let mut local = client
			.invoke(InvokeTool {
				invocation_id: "local-in-flight".into(),
				name: "ask".into(),
				..InvokeTool::default()
			})
			.await
			.expect("open local invocation");
		assert!(matches!(
			receive(&local_transport).await.body,
			Some(client_frame::Body::InvokeTool(_))
		));

		drop(remote_transport);
		assert!(
			tokio::time::timeout(WAIT, remote.next_event())
				.await
				.expect("remote close should terminate the invocation")
				.is_err(),
			"the closed remote invocation did not receive a typed terminal error"
		);

		let _ = client
			.invoke(InvokeTool {
				invocation_id: "remote-after-close".into(),
				name: "bash".into(),
				..InvokeTool::default()
			})
			.await;
		assert!(
			tokio::time::timeout(WAIT, local.next_event())
				.await
				.is_err(),
			"local invocation was terminated when remote backend closed"
		);

		drop(remote);
		drop(local);
		drop(client);
		let result = tokio::time::timeout(Duration::from_secs(2), router)
			.await
			.expect("router shutdown timed out")
			.expect("router task panicked");
		assert!(matches!(result, Err(PartitionError::ClientClosed)));
	}

	#[test]
	fn grant_revocation_routes_to_the_environment_and_opens_no_route() {
		let revoke = frame(0, client_frame::Body::RevokeApprovalGrants(RevokeApprovalGrants {}));
		let (backend, invocation) =
			route_client_frame(&revoke, &FastHashSet::default(), &Routes::default());
		assert_eq!(backend, Backend::Remote);
		assert!(invocation.is_none());
		assert!(!opens_response_route(&revoke));
	}

	#[test]
	fn acp_bind_always_routes_to_the_environment_backend() {
		let bind = frame(
			0,
			client_frame::Body::AcpBind(AcpBind {
				documents:     true,
				fs_timeout_ms: 5_000,
				read_text:     true,
				write_text:    true,
			}),
		);
		let (backend, invocation) =
			route_client_frame(&bind, &FastHashSet::default(), &Routes::default());
		assert_eq!(backend, Backend::Remote);
		assert!(invocation.is_none());
	}

	#[test]
	fn acp_answers_follow_the_invoking_backend_without_correlation() {
		let remote_tools = FastHashSet::default();
		let mut invocations = FastHashMap::default();
		invocations.insert(Str::from("local-acp"), Backend::Local);
		invocations.insert(Str::from("remote-acp"), Backend::Remote);
		let requests = FastHashMap::default();

		for (invocation_id, expected) in [
			("local-acp", Backend::Local),
			("remote-acp", Backend::Remote),
			("missing-acp", Backend::Remote),
		] {
			let document_answer = frame(
				91,
				client_frame::Body::AcpDocumentAnswer(AcpDocumentAnswer {
					invocation_id: invocation_id.into(),
					..AcpDocumentAnswer::default()
				}),
			);
			let (actual, pinned_invocation) =
				route_client_frame(&document_answer, &remote_tools, &Routes {
					invocations: invocations.clone(),
					requests: requests.clone(),
					..Routes::default()
				});
			assert_eq!(actual, expected);
			assert_eq!(pinned_invocation.as_deref(), Some(invocation_id));
			assert!(!opens_response_route(&document_answer));
		}
	}

	#[test]
	fn eval_reset_always_routes_to_the_environment_backend() {
		let reset = frame(91, client_frame::Body::EvalReset(EvalResetRequest {}));
		let (backend, invocation) =
			route_client_frame(&reset, &FastHashSet::default(), &Routes::default());
		assert_eq!(backend, Backend::Remote);
		assert!(invocation.is_none());
	}

	#[tokio::test]
	async fn acp_queries_merge_without_rewriting() {
		let (client, merged) = flume::unbounded();
		let mut routes = Routes::default();
		let frames = [
			ServerFrame {
				request_id: 81,
				body: Some(server_frame::Body::AcpReadQuery(AcpReadQuery {
					query_id:      1,
					invocation_id: "remote-acp".into(),
					path:          "one.rs".into(),
				})),
				..ServerFrame::default()
			},
			ServerFrame {
				request_id: 82,
				body: Some(server_frame::Body::AcpWriteQuery(AcpWriteQuery {
					query_id:      2,
					invocation_id: "remote-acp".into(),
					path:          "two.rs".into(),
					content:       "updated".into(),
					base:          Some("before".into()),
				})),
				..ServerFrame::default()
			},
		];

		for frame in frames {
			forward_server_frame(frame.clone(), Backend::Remote, &client, &mut routes)
				.await
				.expect("merge ACP request");
			assert_eq!(
				merged
					.recv_async()
					.await
					.expect("receive merged ACP request"),
				frame
			);
		}
	}

	#[tokio::test]
	async fn edit_repair_queries_merge_without_rewriting() {
		let (client, merged) = flume::unbounded();
		let mut routes = Routes::default();
		let query = ServerFrame {
			request_id: 91,
			body: Some(server_frame::Body::EditRepairQuery(EditRepairQuery {
				invocation_id: "remote-edit".into(),
				prompt:        None,
			})),
			..ServerFrame::default()
		};

		forward_server_frame(query.clone(), Backend::Remote, &client, &mut routes)
			.await
			.expect("merge repair query");
		assert_eq!(merged.recv_async().await.expect("receive merged query"), query);
	}

	#[tokio::test]
	async fn partitions_raw_frames_and_merges_responses() {
		let (final_pipe, final_transport) = in_process_frames(8);
		let (local_pipe, local_transport) = in_process_frames(8);
		let (remote_pipe, remote_transport) = in_process_frames(8);
		let mut tools = FastHashSet::default();
		tools.insert(Str::from("read"));
		let router = tokio::spawn(route(final_transport, local_pipe, remote_pipe, Arc::new(tools)));

		// A closing backend makes the router answer its pending requests with an error,
		// so the backends stay open until both responses are read; otherwise that
		// error races them.
		let (local_release, local_held) = tokio::sync::oneshot::channel::<()>();
		let (remote_release, remote_held) = tokio::sync::oneshot::channel::<()>();

		let local = tokio::spawn(async move {
			assert!(matches!(
				receive(&local_transport).await.body,
				Some(client_frame::Body::Hello(_))
			));
			local_transport
				.send(ServerFrame {
					body: Some(server_frame::Body::Hello(ServerHello {
						server_build: "local".into(),
						..ServerHello::default()
					})),
					..ServerFrame::default()
				})
				.await
				.expect("send local hello");

			let ask = receive(&local_transport).await;
			assert!(matches!(
				ask.body,
				Some(client_frame::Body::InvokeTool(InvokeTool { ref name, .. })) if name == "ask"
			));
			assert!(matches!(
				receive(&local_transport).await.body,
				Some(client_frame::Body::ArgText(_))
			));
			let worker = receive(&local_transport).await;
			assert!(matches!(
				worker.body,
				Some(client_frame::Body::Data(DataRequest {
					body: Some(data_request::Body::Worker(_)),
					..
				}))
			));
			local_transport
				.send(ServerFrame {
					request_id: 4,
					body: Some(server_frame::Body::Update(Update {
						invocation_id: "local-response".into(),
						..Update::default()
					})),
					..ServerFrame::default()
				})
				.await
				.expect("send local response");
			let _ = local_held.await;
		});

		let remote = tokio::spawn(async move {
			assert!(matches!(
				receive(&remote_transport).await.body,
				Some(client_frame::Body::Hello(_))
			));
			remote_transport
				.send(ServerFrame {
					body: Some(server_frame::Body::Hello(ServerHello {
						server_build: "daemon".into(),
						..ServerHello::default()
					})),
					..ServerFrame::default()
				})
				.await
				.expect("send daemon hello");

			let document = receive(&remote_transport).await;
			assert!(matches!(
				document.body,
				Some(client_frame::Body::Data(DataRequest {
					body: Some(data_request::Body::Document(_)),
					..
				}))
			));
			let read = receive(&remote_transport).await;
			assert!(matches!(
				read.body,
				Some(client_frame::Body::InvokeTool(InvokeTool { ref name, .. })) if name == "read"
			));
			assert!(matches!(
				receive(&remote_transport).await.body,
				Some(client_frame::Body::ArgText(_))
			));
			assert!(matches!(
				receive(&remote_transport).await.body,
				Some(client_frame::Body::RegisterPresence(_))
			));
			remote_transport
				.send(ServerFrame {
					request_id: 1,
					body: Some(server_frame::Body::Update(Update {
						invocation_id: "remote-response".into(),
						..Update::default()
					})),
					..ServerFrame::default()
				})
				.await
				.expect("send remote response");
			let _ = remote_held.await;
		});

		send(&final_pipe, frame(0, client_frame::Body::Hello(ClientHello::default()))).await;
		let hello = tokio::time::timeout(Duration::from_secs(2), final_pipe.incoming().recv_async())
			.await
			.expect("hello timed out")
			.expect("router closed final responses");
		assert!(matches!(
			hello.body,
			Some(server_frame::Body::Hello(ServerHello { ref server_build, .. }))
				if server_build == "daemon"
		));

		send(
			&final_pipe,
			frame(
				1,
				client_frame::Body::Data(DataRequest {
					body: Some(data_request::Body::Document(DocumentOp::default())),
					..DataRequest::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(
				2,
				client_frame::Body::InvokeTool(InvokeTool {
					invocation_id: "ask-1".into(),
					name: "ask".into(),
					..InvokeTool::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(
				2,
				client_frame::Body::ArgText(ArgText {
					invocation_id: "ask-1".into(),
					..ArgText::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(
				3,
				client_frame::Body::InvokeTool(InvokeTool {
					invocation_id: "read-1".into(),
					name: "read".into(),
					..InvokeTool::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(
				3,
				client_frame::Body::ArgText(ArgText {
					invocation_id: "read-1".into(),
					..ArgText::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(
				4,
				client_frame::Body::Data(DataRequest {
					body: Some(data_request::Body::Worker(Default::default())),
					..DataRequest::default()
				}),
			),
		)
		.await;
		send(
			&final_pipe,
			frame(5, client_frame::Body::RegisterPresence(RegisterPresence::default())),
		)
		.await;

		let first = tokio::time::timeout(Duration::from_secs(2), final_pipe.incoming().recv_async())
			.await
			.expect("first merged response timed out")
			.expect("router closed final responses");
		let second = tokio::time::timeout(Duration::from_secs(2), final_pipe.incoming().recv_async())
			.await
			.expect("second merged response timed out")
			.expect("router closed final responses");
		let ids = [first, second].map(|frame| match frame.body {
			Some(server_frame::Body::Update(update)) => update.invocation_id,
			other => panic!("unexpected merged frame: {other:?}"),
		});
		assert!(ids.contains(&"local-response".to_owned()));
		assert!(ids.contains(&"remote-response".to_owned()));
		local_release.send(()).expect("local backend released");
		remote_release.send(()).expect("remote backend released");

		local.await.expect("local backend task");
		remote.await.expect("remote backend task");
		drop(final_pipe);
		let result = tokio::time::timeout(Duration::from_secs(2), router)
			.await
			.expect("router shutdown timed out")
			.expect("router task panicked");
		assert!(result.is_err());
	}

	fn reflection_answer(request_id: u64, query_id: u64) -> ClientFrame {
		frame(
			request_id,
			client_frame::Body::ReflectionAnswer(ReflectionAnswer {
				query_id,
				body: Some(reflection_answer::Body::Answer("Deploys go to fly.io.".into())),
			}),
		)
	}

	/// A reflection answer goes to the backend that raised its query, even
	/// after the issuing request's route ended; it opens no route of its own.
	#[test]
	fn reflection_answers_follow_the_backend_that_raised_the_query() {
		let mut routes = Routes::default();
		routes.reflections.insert((71, 1), Backend::Local);
		routes.requests.insert(72, Backend::Local);
		for (request_id, expected) in
			[(71, Backend::Local), (72, Backend::Local), (73, Backend::Remote)]
		{
			let answer = reflection_answer(request_id, 1);
			let (actual, pinned_invocation) =
				route_client_frame(&answer, &FastHashSet::default(), &routes);
			assert_eq!(actual, expected, "request {request_id}");
			assert!(pinned_invocation.is_none(), "a reflection answer pinned an invocation");
			assert!(!opens_response_route(&answer));
		}
	}

	/// The daemon's reflection query reaches the partitioned client's queue,
	/// its answer reaches the daemon on the query's request, and a query still
	/// open when the daemon closes is withdrawn and can no longer be answered.
	#[tokio::test]
	async fn reflection_queries_round_trip_and_close_with_their_backend() {
		const WAIT: Duration = Duration::from_secs(2);
		let (local_pipe, local_transport) = in_process_frames(8);
		let (remote_pipe, remote_transport) = in_process_frames(8);
		let (client, router) =
			PartitionedEnvTransport::spawn(local_pipe, remote_pipe, Arc::new(FastHashSet::default()));
		let (hello, (), ()) = tokio::join!(
			client.hello(ClientHello::default()),
			accept_hello(&local_transport),
			accept_hello(&remote_transport),
		);
		hello.expect("partitioned hello");
		let reflections = client.reflection_queries();
		let query = |request_id, query_id| ServerFrame {
			request_id,
			body: Some(server_frame::Body::ReflectionQuery(ReflectionQuery {
				query_id,
				question: "deploy target".into(),
				context: None,
				evidence: vec!["The deploy target is fly.io".into()],
			})),
			..ServerFrame::default()
		};

		remote_transport
			.send(query(81, 1))
			.await
			.expect("send daemon reflection query");
		let Ok(ReflectionQueryEvent::Requested { request_id: 81, query: received }) =
			tokio::time::timeout(WAIT, reflections.recv_async())
				.await
				.expect("reflection query timed out")
		else {
			panic!("the daemon's reflection query did not reach the client");
		};
		assert_eq!(received.evidence, ["The deploy target is fly.io"]);
		let Some(client_frame::Body::ReflectionAnswer(answer)) = reflection_answer(81, 1).body else {
			unreachable!("built as a reflection answer");
		};
		client
			.answer_reflection(81, answer)
			.await
			.expect("answer the open query");
		assert_eq!(receive(&remote_transport).await, reflection_answer(81, 1));

		remote_transport
			.send(query(82, 2))
			.await
			.expect("send a second reflection query");
		assert!(matches!(
			tokio::time::timeout(WAIT, reflections.recv_async())
				.await
				.expect("second reflection query timed out"),
			Ok(ReflectionQueryEvent::Requested { request_id: 82, .. })
		));
		drop(remote_transport);
		assert_eq!(
			tokio::time::timeout(WAIT, reflections.recv_async())
				.await
				.expect("reflection withdrawal timed out"),
			Ok(ReflectionQueryEvent::Withdrawn { request_id: 82, query_id: 2 })
		);
		assert!(matches!(
			client
				.answer_reflection(82, ReflectionAnswer { query_id: 2, body: None })
				.await,
			Err(ClientError::ReflectionQueryClosed { request_id: 82, query_id: 2 })
		));

		drop(client);
		let result = tokio::time::timeout(WAIT, router)
			.await
			.expect("router shutdown timed out")
			.expect("router task panicked");
		assert!(matches!(result, Err(PartitionError::ClientClosed)), "{result:?}");
		drop(local_transport);
	}
}
