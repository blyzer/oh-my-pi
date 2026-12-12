//! ADR 0045 (2026-12-02 amendment): bounded automatic reconnect of the
//! environment client. A scripted connector stands in for the daemon socket;
//! Tokio time is paused, so the backoff never sleeps for real.

use std::{
	collections::VecDeque,
	io,
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
	time::Duration,
};

use bytes::Bytes;
use omp_core::{FastHashSet, Str};
use omp_env::{
	ClientError, DialedPipe, EnvClient, EnvConnector, FramePipe, InProcessEnvTransport, LinkLoss,
	LinkStatus, PartitionError, PartitionedEnvTransport, ReconnectFailure, ReconnectPolicy, frame,
	frame::{client_frame, server_frame},
	in_process_frames,
};
use parking_lot::Mutex;
use tokio::{task::JoinHandle, time::Instant};

/// What one dial does.
#[derive(Clone, Copy, Debug)]
enum Dial {
	/// Accept, handing a fresh server transport to the test.
	Accept,
	/// Fail with an I/O error of this kind.
	Fail(io::ErrorKind),
	/// Never complete: the dial hangs.
	Hang,
}

/// The fake daemon behind a scripted connector.
struct Daemon {
	dials:   Arc<AtomicU32>,
	servers: flume::Receiver<InProcessEnvTransport>,
}

impl Daemon {
	/// Dials made so far, the first connection included.
	fn dials(&self) -> u32 {
		self.dials.load(Ordering::SeqCst)
	}

	/// The server half of the next accepted dial.
	async fn next_server(&self) -> InProcessEnvTransport {
		self
			.servers
			.recv_async()
			.await
			.expect("the connector is alive")
	}
}

/// A connector whose dials follow `script`, accepting once it runs out.
fn scripted(script: impl IntoIterator<Item = Dial>) -> (Daemon, impl EnvConnector) {
	let dials = Arc::new(AtomicU32::new(0));
	let script = Arc::new(Mutex::new(script.into_iter().collect::<VecDeque<_>>()));
	let (accepted, servers) = flume::unbounded();
	let counter = Arc::clone(&dials);
	let connector = move || {
		counter.fetch_add(1, Ordering::SeqCst);
		let dial = script.lock().pop_front().unwrap_or(Dial::Accept);
		let accepted = accepted.clone();
		async move {
			match dial {
				Dial::Fail(kind) => Err(io::Error::from(kind)),
				Dial::Hang => std::future::pending().await,
				Dial::Accept => {
					let (pipe, server) = in_process_frames(0);
					let _ = accepted.send(server);
					Ok(DialedPipe::new(pipe))
				},
			}
		}
	};
	(Daemon { dials, servers }, connector)
}

fn client_hello() -> frame::ClientHello {
	frame::ClientHello {
		client: "reconnect-test".into(),
		schema_rev: omp_env::SCHEMA_REV,
		..frame::ClientHello::default()
	}
}

fn daemon_hello() -> frame::ServerHello {
	frame::ServerHello {
		schema_rev: 7,
		min_schema_rev: 7,
		server_version: "fake-daemon".into(),
		server_epoch: b"epoch-one".to_vec().into(),
		..frame::ServerHello::default()
	}
}

fn hello_frame(reply: frame::ServerHello) -> frame::ServerFrame {
	frame::ServerFrame {
		body: Some(server_frame::Body::Hello(reply)),
		..frame::ServerFrame::default()
	}
}

/// Answers the hello a transport receives with `reply`.
async fn accept(server: &InProcessEnvTransport, reply: frame::ServerHello) {
	let hello = server.recv().await.expect("the client hello");
	assert_eq!(hello.request_id, 0);
	assert!(matches!(hello.body, Some(client_frame::Body::Hello(_))), "{hello:?}");
	server
		.send(hello_frame(reply))
		.await
		.expect("send the daemon hello");
}

/// Connects (the first dial accepts) and then follows `script` on reconnect.
async fn connected(
	script: impl IntoIterator<Item = Dial>,
) -> (EnvClient, JoinHandle<()>, Daemon, InProcessEnvTransport) {
	let (daemon, connector) = scripted(std::iter::once(Dial::Accept).chain(script));
	let (client, link) = EnvClient::connect(connector, ReconnectPolicy::DEFAULT)
		.await
		.expect("first dial");
	let server = daemon.next_server().await;
	let (served, ()) = tokio::join!(client.hello(client_hello()), accept(&server, daemon_hello()));
	served.expect("handshake");
	(client, link, daemon, server)
}

/// Waits until the client's link reports `status`.
async fn link_reaches(client: &EnvClient, status: LinkStatus) {
	let mut link = client.link_status().expect("a reconnecting client");
	link
		.wait_for(|current| *current == status)
		.await
		.expect("the link state outlives the client");
}

fn current_status(client: &EnvClient) -> LinkStatus {
	let status = *client
		.link_status()
		.expect("a reconnecting client")
		.borrow();
	status
}

async fn list(client: &EnvClient) -> Result<frame::ProcessList, ClientError> {
	client.list_processes(frame::ListProcesses::default()).await
}

/// Answers the next frame, which must be a `ListProcesses` call, and returns
/// its request id.
async fn serve_list(server: &InProcessEnvTransport) -> u64 {
	let call = server.recv().await.expect("the call frame");
	assert!(matches!(call.body, Some(client_frame::Body::ListProcesses(_))), "{call:?}");
	server
		.send(frame::ServerFrame {
			request_id: call.request_id,
			body: Some(server_frame::Body::ProcessList(frame::ProcessList::default())),
			..frame::ServerFrame::default()
		})
		.await
		.expect("reply");
	call.request_id
}

/// The total backoff before attempts 1 through `attempts`.
fn backoff(attempts: u32) -> Duration {
	let policy = ReconnectPolicy::DEFAULT;
	(1..=attempts).map(|attempt| policy.delay(attempt)).sum()
}

/// The terminal failure a call reports once reconnecting has stopped.
async fn failure_after_stop(client: &EnvClient) -> Arc<ReconnectFailure> {
	match list(client).await {
		Err(ClientError::ReconnectFailed(failure)) => failure,
		other => panic!("expected ReconnectFailed, got {other:?}"),
	}
}

fn invoke(invocation_id: &str, name: &str) -> frame::InvokeTool {
	frame::InvokeTool {
		invocation_id: invocation_id.into(),
		name: name.into(),
		..frame::InvokeTool::default()
	}
}

fn update(request_id: u64, invocation_id: &str) -> frame::ServerFrame {
	frame::ServerFrame {
		request_id,
		body: Some(server_frame::Body::Update(frame::Update {
			invocation_id: invocation_id.into(),
			..frame::Update::default()
		})),
		..frame::ServerFrame::default()
	}
}

// Real time: the held hello must outlast only milliseconds, far inside the 5 s
// attempt bound, which paused time would expire while the test waits on the
// reader thread.
#[tokio::test]
async fn a_remote_call_during_reconnect_fails_fast_and_is_not_replayed() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (daemon, connector) = scripted([]);
	let mut remote_tools = FastHashSet::default();
	remote_tools.insert(Str::from("bash"));
	let (client, _router) = PartitionedEnvTransport::spawn_reconnecting(
		local_pipe,
		DialedPipe::new(remote_pipe),
		Arc::new(remote_tools),
		connector,
		ReconnectPolicy::DEFAULT,
	);
	let (served, (), ()) = tokio::join!(
		client.hello(client_hello()),
		accept(&local, daemon_hello()),
		accept(&remote, daemon_hello()),
	);
	served.expect("partitioned hello");
	drop(remote);

	// The repeated hello stays unanswered, so the remote route is still redialing.
	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");

	// Remote calls made while redialing fail at once and none is queued for the
	// daemon.
	for index in 0..70 {
		let mut call = client
			.invoke(invoke(&format!("redialing-{index}"), "bash"))
			.await
			.expect("open a remote call");
		let outcome = call.next_event().await;
		let error = outcome.expect_err("a remote call made while redialing must fail");
		assert!(matches!(error, ClientError::RemoteRedialing), "{error:?}");
	}

	// The Local route keeps serving while the remote route redials.
	let mut local_call = client
		.invoke(invoke("local-call", "ask"))
		.await
		.expect("open the local call");
	let local_frame = local
		.recv()
		.await
		.expect("the local call reaches the session host");
	local
		.send(update(local_frame.request_id, "local-call"))
		.await
		.expect("local update");
	let event = local_call
		.next_event()
		.await
		.expect("the Local route serves during the remote redial");
	assert!(matches!(event, Some(omp_env::InvocationEvent::Update(_))), "{event:?}");

	// Once the daemon answers the repeated hello, the first call it receives is the
	// new one.
	replacement
		.send(hello_frame(daemon_hello()))
		.await
		.expect("answer the repeated hello");
	let (_after, sent) = first_sent_call(&client, &replacement, "after-reconnect").await;
	match sent.body {
		Some(client_frame::Body::InvokeTool(request)) => {
			assert_eq!(request.invocation_id, "after-reconnect");
		},
		other => panic!("a call made while redialing was replayed: {other:?}"),
	}
}

#[test]
fn the_default_policy_is_five_attempts_from_250_ms_capped_at_5_s() {
	let policy = ReconnectPolicy::DEFAULT;
	assert_eq!(policy, ReconnectPolicy {
		attempts:        5,
		base_delay:      Duration::from_millis(250),
		max_delay:       Duration::from_secs(5),
		attempt_timeout: Duration::from_secs(5),
	});
	let delays = (1..=6)
		.map(|attempt| policy.delay(attempt))
		.collect::<Vec<_>>();
	assert_eq!(delays, [250, 500, 1_000, 2_000, 4_000, 5_000].map(Duration::from_millis));
	assert_eq!(policy.delay(u32::MAX), Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn reconnect_succeeds_on_the_third_attempt() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let missing = Dial::Fail(io::ErrorKind::NotFound);
	let (client, _link, daemon, server) = connected([refused, missing]).await;
	let lost_at = Instant::now();
	drop(server);

	let replacement = daemon.next_server().await;
	accept(&replacement, daemon_hello()).await;
	link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	assert_eq!(daemon.dials(), 1 + 3, "the first dial and three reconnect attempts");
	assert!(lost_at.elapsed() >= backoff(3), "reconnected after {:?}", lost_at.elapsed());

	let (listed, _) = tokio::join!(list(&client), serve_list(&replacement));
	listed.expect("a new call works after the reconnect");
}

#[tokio::test(start_paused = true)]
async fn reconnect_gives_up_after_five_attempts_with_a_typed_error() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (client, link, daemon, server) = connected([refused; 5]).await;
	let lost_at = Instant::now();
	drop(server);

	link
		.await
		.expect("the link task ends after its last attempt");
	assert_eq!(daemon.dials(), 1 + 5, "the first dial and exactly five reconnect attempts");
	assert!(lost_at.elapsed() >= backoff(5), "gave up after {:?}", lost_at.elapsed());
	assert_eq!(current_status(&client), LinkStatus::Failed);
	let failure = failure_after_stop(&client).await;
	let ReconnectFailure::Exhausted { attempts, last } = failure.as_ref() else {
		panic!("expected Exhausted, got {failure:?}");
	};
	assert_eq!(*attempts, 5);
	assert!(
		matches!(last, LinkLoss::Io(cause) if cause.kind() == io::ErrorKind::ConnectionRefused),
		"{last:?}"
	);
}

#[tokio::test(start_paused = true)]
async fn an_in_flight_call_fails_with_outcome_unknown_and_is_never_replayed() {
	let (client, _link, daemon, server) = connected([]).await;
	let caller = client.clone();
	let call = tokio::spawn(async move { list(&caller).await });
	let sent = server
		.recv()
		.await
		.expect("the call reaches the first daemon");
	assert!(matches!(sent.body, Some(client_frame::Body::ListProcesses(_))), "{sent:?}");
	drop(server);

	let error = call
		.await
		.expect("call task")
		.expect_err("an in-flight call must not succeed");
	assert!(
		matches!(error, ClientError::OutcomeUnknown { request_id } if request_id == sent.request_id),
		"{error:?}"
	);

	let replacement = daemon.next_server().await;
	accept(&replacement, daemon_hello()).await;
	link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	let (listed, fresh) = tokio::join!(list(&client), serve_list(&replacement));
	listed.expect("a new call works after the reconnect");
	assert_ne!(fresh, sent.request_id, "the lost call was replayed");
	let extra = tokio::time::timeout(Duration::from_secs(1), replacement.recv()).await;
	assert!(extra.is_err(), "the replacement received an extra frame: {extra:?}");
}

#[tokio::test(start_paused = true)]
async fn a_response_received_before_the_loss_is_delivered_not_marked_unknown() {
	let (client, _link, _daemon, server) = connected([]).await;
	let caller = client.clone();
	let call = tokio::spawn(async move { list(&caller).await });
	let sent = server.recv().await.expect("the call reaches the daemon");
	server
		.send(frame::ServerFrame {
			request_id: sent.request_id,
			body: Some(server_frame::Body::ProcessList(frame::ProcessList::default())),
			..frame::ServerFrame::default()
		})
		.await
		.expect("the response is sent before the transport drops");
	drop(server);

	call
		.await
		.expect("call task")
		.expect("a response received before the loss is delivered");
}

#[tokio::test(start_paused = true)]
async fn a_refused_reconnect_is_terminal_and_never_retried() {
	let (client, link, daemon, server) =
		connected([Dial::Fail(io::ErrorKind::PermissionDenied)]).await;
	drop(server);

	link.await.expect("the link task ends at the refusal");
	assert_eq!(daemon.dials(), 1 + 1, "a refused dial is never retried");
	let failure = failure_after_stop(&client).await;
	assert!(
		matches!(
			 failure.as_ref(),
			 ReconnectFailure::Refused { attempt: 1, source }
				  if source.kind() == io::ErrorKind::PermissionDenied
		),
		"{failure:?}"
	);
}

#[tokio::test(start_paused = true)]
async fn a_rejected_reconnect_handshake_is_terminal_and_never_retried() {
	let (client, link, daemon, server) = connected([]).await;
	drop(server);

	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");
	replacement
		.send(frame::ServerFrame {
			body: Some(server_frame::Body::Error(frame::ProtocolError {
				code: frame::ProtocolErrorCode::PermissionDenied as i32,
				message: "client is not authorized".into(),
				..frame::ProtocolError::default()
			})),
			..frame::ServerFrame::default()
		})
		.await
		.expect("send the rejection");

	link.await.expect("the link task ends at the rejection");
	assert_eq!(daemon.dials(), 1 + 1, "a rejected handshake is never retried");
	let failure = failure_after_stop(&client).await;
	assert!(
		matches!(failure.as_ref(), ReconnectFailure::Handshake { attempt: 1, .. }),
		"{failure:?}"
	);
}

#[tokio::test(start_paused = true)]
async fn a_framing_fault_is_terminal_and_never_redialed() {
	let dials = Arc::new(AtomicU32::new(0));
	let (fault, faults) = flume::bounded::<io::ErrorKind>(1);
	let (accepted, servers) = flume::unbounded::<InProcessEnvTransport>();
	let counter = Arc::clone(&dials);
	let connector = move || {
		counter.fetch_add(1, Ordering::SeqCst);
		let (pipe, server) = in_process_frames(0);
		let _ = accepted.send(server);
		let faults = faults.clone();
		async move {
			let end = async move {
				match faults.recv_async().await {
					Ok(kind) => Err(io::Error::from(kind)),
					Err(_) => Ok(()),
				}
			};
			Ok::<_, io::Error>(DialedPipe::with_end(pipe, end))
		}
	};
	let (client, link) = EnvClient::connect(connector, ReconnectPolicy::DEFAULT)
		.await
		.expect("first dial");
	let server = servers.recv_async().await.expect("first server");
	let (served, ()) = tokio::join!(client.hello(client_hello()), accept(&server, daemon_hello()));
	served.expect("handshake");

	fault
		.send(io::ErrorKind::InvalidData)
		.expect("the pump end is listening");
	drop(server);

	link.await.expect("the link task ends at the fault");
	assert_eq!(dials.load(Ordering::SeqCst), 1, "a framing fault is never redialed");
	let failure = failure_after_stop(&client).await;
	assert!(
		matches!(
			 failure.as_ref(),
			 ReconnectFailure::Fault(source) if source.kind() == io::ErrorKind::InvalidData
		),
		"{failure:?}"
	);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_client_during_backoff_stops_the_retry_loop_at_once() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (client, link, daemon, server) = connected([refused; 5]).await;
	drop(server);
	link_reaches(&client, LinkStatus::Reconnecting { epoch: 1, attempt: 1 }).await;

	let dropped_at = Instant::now();
	drop(client);
	link
		.await
		.expect("the link task returns instead of retrying");
	assert!(dropped_at.elapsed() < backoff(1), "the retry loop kept sleeping after the drop");
	assert_eq!(daemon.dials(), 1, "no reconnect dial after the client dropped");
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_link_task_during_backoff_stops_the_retry_loop() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (client, link, daemon, server) = connected([refused; 5]).await;
	drop(server);
	link_reaches(&client, LinkStatus::Reconnecting { epoch: 1, attempt: 1 }).await;

	link.abort();
	let cancelled = link.await.expect_err("the link task was cancelled");
	assert!(cancelled.is_cancelled());
	tokio::time::advance(backoff(5)).await;
	assert_eq!(daemon.dials(), 1, "no reconnect dial after the link task was cancelled");
	assert!(matches!(list(&client).await, Err(ClientError::TransportClosed)));
}

#[tokio::test(start_paused = true)]
async fn a_daemon_with_a_new_identity_is_never_reattached() {
	let (client, link, daemon, server) = connected([]).await;
	drop(server);

	let replacement = daemon.next_server().await;
	let restarted =
		frame::ServerHello { server_epoch: b"epoch-two".to_vec().into(), ..daemon_hello() };
	accept(&replacement, restarted).await;

	link
		.await
		.expect("the link task ends at the identity check");
	assert_eq!(daemon.dials(), 1 + 1, "an identity change is never retried");
	assert_eq!(current_status(&client), LinkStatus::Failed);
	let failure = failure_after_stop(&client).await;
	assert!(
		matches!(failure.as_ref(), ReconnectFailure::IdentityChanged { field: "server_epoch" }),
		"{failure:?}"
	);
}

#[tokio::test(start_paused = true)]
async fn a_daemon_with_a_new_schema_revision_is_never_reattached() {
	let (client, link, daemon, server) = connected([]).await;
	drop(server);

	let replacement = daemon.next_server().await;
	accept(&replacement, frame::ServerHello { schema_rev: 8, ..daemon_hello() }).await;

	link.await.expect("the link task ends at the schema check");
	assert_eq!(daemon.dials(), 1 + 1, "a schema change is never retried");
	let failure = failure_after_stop(&client).await;
	assert!(
		matches!(failure.as_ref(), ReconnectFailure::SchemaChanged {
			field:    "schema_rev",
			expected: 7,
			actual:   8,
		}),
		"{failure:?}"
	);
}

// Real time, for the same reason as the fail-fast test: the held hello is
// answered well inside the attempt bound.
#[tokio::test]
async fn a_reconnecting_remote_route_does_not_block_the_local_route() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (daemon, connector) = scripted([]);
	let mut remote_tools = FastHashSet::default();
	remote_tools.insert(Str::from("bash"));
	let (client, _router) = PartitionedEnvTransport::spawn_reconnecting(
		local_pipe,
		DialedPipe::new(remote_pipe),
		Arc::new(remote_tools),
		connector,
		ReconnectPolicy::DEFAULT,
	);
	let (served, (), ()) = tokio::join!(
		client.hello(client_hello()),
		accept(&local, daemon_hello()),
		accept(&remote, daemon_hello()),
	);
	served.expect("partitioned hello");

	let mut remote_call = client
		.invoke(invoke("remote-call", "bash"))
		.await
		.expect("open the remote call");
	let remote_frame = remote
		.recv()
		.await
		.expect("the remote call reaches the daemon");
	assert!(
		matches!(remote_frame.body, Some(client_frame::Body::InvokeTool(_))),
		"{remote_frame:?}"
	);
	let mut local_call = client
		.invoke(invoke("local-call", "ask"))
		.await
		.expect("open the local call");
	let local_frame = local
		.recv()
		.await
		.expect("the local call reaches the session host");

	drop(remote);
	let error = remote_call
		.next_event()
		.await
		.expect_err("the remote call was in flight");
	assert!(
		matches!(error, ClientError::OutcomeUnknown { request_id } if request_id == remote_frame.request_id),
		"{error:?}"
	);

	// The remote route redials and holds its repeated hello unanswered.
	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");

	// While the remote route reconnects, the Local backend keeps serving.
	local
		.send(update(local_frame.request_id, "local-call"))
		.await
		.expect("local update");
	let event = local_call
		.next_event()
		.await
		.expect("a local event while the remote reconnects");
	assert!(matches!(event, Some(omp_env::InvocationEvent::Update(_))), "{event:?}");
	let mut second = client
		.invoke(invoke("local-second", "ask"))
		.await
		.expect("a new local call");
	let second_frame = local
		.recv()
		.await
		.expect("the new local call reaches the session host");
	local
		.send(update(second_frame.request_id, "local-second"))
		.await
		.expect("second local update");
	let event = second
		.next_event()
		.await
		.expect("the new local call is served");
	assert!(matches!(event, Some(omp_env::InvocationEvent::Update(_))), "{event:?}");

	// Answering the repeated hello restores the remote route.
	replacement
		.send(hello_frame(daemon_hello()))
		.await
		.expect("replacement hello");
	// The link takes the answer and reattaches before the next request is routed.
	tokio::time::sleep(Duration::from_millis(1)).await;
	let (listed, _) = tokio::join!(list(&client), serve_list(&replacement));
	listed.expect("a remote call succeeds after the remote route reconnects");
}

/// Review 822b P1-1: a Cancel that cannot be queued behind a full remote queue
/// is never dropped silently. The remote route must fail with a typed cause
/// that every later remote call reports. Mutation caught: the reviewed `Ok(())`
/// for an owner-less frame that finds the queue full.
///
/// The room a Cancel finds is not fixed: the link queue holds 64 frames, data
/// frames stop at 56, and the forwarder moves frames out of the queue into the
/// daemon's 8-deep pipe (and holds one more) as it gets scheduled. So 8 to 17
/// Cancels fit, depending on whether the forwarder has run yet. Sixteen drops
/// fail the route only when the Cancels reach the router first; otherwise they
/// all fit and nothing fails. Every admitted call is dropped here, and there
/// are at least 56 of them, so the route fails on any schedule.
#[tokio::test]
async fn a_cancel_that_cannot_be_queued_fails_the_remote_route_with_a_typed_cause() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let mut calls = stall_remote(&client, 256).await;
	// The router reads the invokes in order. The daemon never reads, so the router
	// admits calls up to the queue's data limit and refuses the rest. The last
	// call's refusal therefore proves that the router handled every invoke before
	// it.
	let refused =
		tokio::time::timeout(Duration::from_secs(5), calls.last_mut().expect("calls").next_event())
			.await
			.expect("the call that found the queue full is answered")
			.expect_err("a call that cannot be queued must fail");
	assert!(
		matches!(&refused, ClientError::Protocol(error)
			if error.code == frame::ProtocolErrorCode::ResourceExhausted as i32),
		"{refused:?}"
	);
	// Dropping an invocation cancels its request: each drop sends one Cancel frame.
	// The router discards the Cancels of the refused calls (their ids are
	// retired), and the Cancels of the admitted calls compete for the room
	// described above.
	drop(calls);
	tokio::time::timeout(Duration::from_secs(5), link_reaches(&client, LinkStatus::Failed))
		.await
		.expect("a Cancel that cannot be queued must fail the remote route, not vanish");
	let failure = failure_after_stop(&client).await;
	assert!(matches!(failure.as_ref(), ReconnectFailure::ControlQueueFull), "{failure:?}");
}

/// Review 822b P1-2: a NEW remote call made while the remote route redials is
/// refused with the typed `RemoteRedialing` error, because it was never sent.
/// Mutation caught: the reviewed fail-fast answer, a `Protocol(Internal)` text.
/// The assertion checks the variant name so this file compiles against the
/// reviewed API.
#[tokio::test]
async fn a_new_remote_call_while_redialing_is_refused_with_the_typed_error() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	drop(remote);
	// The repeated hello stays unanswered, so the remote route is still redialing.
	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");

	let mut call = client
		.invoke(invoke("redialing-new", "bash"))
		.await
		.expect("open a remote call");
	let error = tokio::time::timeout(Duration::from_secs(5), call.next_event())
		.await
		.expect("a refused call is answered at once")
		.expect_err("a new remote call while redialing must be refused");
	assert!(matches!(error, ClientError::RemoteRedialing), "{error:?}");
}

/// Owner decision 5: a reconnecting or exhausted remote route must not take
/// down the Local route. Mutation caught: refusing every call on the client
/// after exhaustion (the reviewed `send_wire` check, which refuses Local calls
/// too).
#[tokio::test(start_paused = true)]
async fn the_local_route_keeps_serving_after_the_remote_route_is_exhausted() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (_daemon, connector) = scripted([refused; 5]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	drop(remote);
	bounded(link_reaches(&client, LinkStatus::Failed))
		.await
		.expect("reconnecting must stop after five refused attempts");

	let mut local_call = client
		.invoke(invoke("local-after-exhaustion", "ask"))
		.await
		.expect("the Local route accepts a call after the remote route is exhausted");
	let local_frame = local
		.recv()
		.await
		.expect("the local call reaches the session host");
	local
		.send(update(local_frame.request_id, "local-after-exhaustion"))
		.await
		.expect("local update");
	let event = local_call
		.next_event()
		.await
		.expect("the Local route serves after the remote route is exhausted");
	assert!(matches!(event, Some(omp_env::InvocationEvent::Update(_))), "{event:?}");
}

/// The remote tool names that route to the remote route.
/// Opens remote calls until one is sent to `server`, and returns that call with
/// the first frame the server received. A call refused while the remote route
/// still redials was never sent, so opening another is allowed: this waits for
/// the reconnect by its effect, not by a timer.
async fn first_sent_call(
	client: &EnvClient,
	server: &InProcessEnvTransport,
	invocation_id: &str,
) -> (omp_env::Invocation, frame::ClientFrame) {
	for _ in 0..1_000 {
		let mut call = client
			.invoke(invoke(invocation_id, "bash"))
			.await
			.expect("open a remote call");
		tokio::select! {
			sent = server.recv() => {
				return (call, sent.expect("a frame reaches the reconnected daemon"));
			},
			outcome = call.next_event() => {
				let error = outcome.expect_err("a call that was not sent fails");
				assert!(matches!(error, ClientError::RemoteRedialing), "{error:?}");
			},
		}
		tokio::time::sleep(Duration::from_millis(2)).await;
	}
	panic!("the remote route never reconnected");
}

/// Owner decision 3 (no replay across connections): nothing of a request that
/// never reached the new connection is sent on it, including its Cancel.
/// Dropping an invocation that ended with an error does not relinquish its
/// guard, so the drop queues `Cancel(TargetRequestId(id))` on a client thread.
/// A request refused while redialing was never sent, so its Cancel must be
/// dropped too, whenever it is routed. Here the refused handle is dropped after
/// the reconnect, which is the ordering where the router forwards the Cancel
/// unless the refused id is retired. The lost request's Cancel is covered by
/// the same rule. The fresh request's Cancel must be the first frame the new
/// daemon receives. Mutation caught: `refuse_request` (and the saturation
/// refusal) not retiring the refused id, so its Cancel is forwarded. A 100 ms
/// real-time window lets the client thread queue the dropped Cancels; the fixed
/// code never sends them, so it does not depend on that window.
#[tokio::test]
async fn a_cancel_for_a_request_of_the_lost_connection_never_reaches_the_new_one() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;

	// In flight on the first connection when it is lost.
	let mut lost = client
		.invoke(invoke("lost-in-flight", "bash"))
		.await
		.expect("open a remote call");
	let first = remote
		.recv()
		.await
		.expect("the call reaches the first daemon");
	assert!(matches!(first.body, Some(client_frame::Body::InvokeTool(_))), "{first:?}");
	drop(remote);
	let error = lost.next_event().await.expect_err("the lost call fails");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");

	// Refused while the remote route redials, so never sent.
	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");
	let mut refused = client
		.invoke(invoke("refused-while-redialing", "bash"))
		.await
		.expect("open a remote call");
	let error = refused.next_event().await.expect_err("the call is refused");
	assert!(matches!(error, ClientError::RemoteRedialing), "{error:?}");

	// Reconnect, and send one request on the new connection.
	replacement
		.send(hello_frame(daemon_hello()))
		.await
		.expect("answer the repeated hello");
	let (fresh, sent) = first_sent_call(&client, &replacement, "after-reconnect").await;
	let Some(client_frame::Body::InvokeTool(request)) = sent.body.as_ref() else {
		panic!("a frame of an old request reached the new connection: {sent:?}");
	};
	assert_eq!(request.invocation_id, "after-reconnect");
	let fresh_id = sent.request_id;

	drop(lost);
	drop(refused);
	// The client queues each Cancel on its own thread: let those threads run before
	// the fresh request's Cancel is queued.
	tokio::time::sleep(Duration::from_millis(100)).await;
	drop(fresh);
	let next = tokio::time::timeout(Duration::from_secs(5), replacement.recv())
		.await
		.expect("the Cancel of the new request arrives")
		.expect("a frame");
	let is_fresh_cancel = matches!(
		&next.body,
		Some(client_frame::Body::Cancel(cancel))
			if matches!(
				cancel.target,
				Some(frame::cancel_request::Target::TargetRequestId(id)) if id == fresh_id
			)
	);
	assert!(
		is_fresh_cancel,
		"a frame of a request that never reached the new connection was sent on it: {next:?}"
	);
}

/// Review 822c P1-1: a remote request whose follow-up frame finds the bounded
/// queue full is ended as OutcomeUnknown while its daemon keeps running it on
/// the live connection. The router must therefore cancel the request on that
/// connection, through the control slots, before it retires the request. The
/// daemon reads the owner's invoke first, so the request is running there, and
/// then stops reading, so the queue fills to its data limit and the follow-up
/// saturates. Paused time: the drain's timeout fires once the daemon has no
/// more frames. Mutation caught: ending the request without queuing its Cancel
/// (the reviewed `end_in_flight_as_unknown`).
#[tokio::test(start_paused = true)]
async fn a_request_ended_by_saturation_is_cancelled_on_the_live_daemon() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;

	let mut owner = client
		.invoke(invoke("saturated-owner", "bash"))
		.await
		.expect("open the owner");
	let delivered = remote
		.recv()
		.await
		.expect("the owner's invoke reaches the daemon");
	let owner_id = delivered.request_id;
	match &delivered.body {
		Some(client_frame::Body::InvokeTool(request))
			if request.invocation_id == "saturated-owner" => {},
		other => panic!("the first frame is not the owner's invoke: {other:?}"),
	}

	// The daemon never reads again. Kept alive, so no drop queues a Cancel of its
	// own.
	let _stalled = stall_remote(&client, 120).await;
	owner
		.commit_args(Bytes::new(), Bytes::new(), 0, None)
		.await
		.expect("the follow-up is accepted into the caller's stream");
	let error = owner
		.next_event()
		.await
		.expect_err("the saturated request ends as outcome unknown");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");

	let mut seen = 0_usize;
	let mut cancelled = false;
	while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(50), remote.recv()).await {
		seen += 1;
		if let Some(client_frame::Body::Cancel(cancel)) = frame.body.as_ref() {
			let targets_owner = matches!(
				cancel.target,
				Some(frame::cancel_request::Target::TargetRequestId(id)) if id == owner_id
			);
			if targets_owner {
				cancelled = true;
				break;
			}
		}
	}
	assert!(
		cancelled,
		"the daemon kept running the saturated request: no Cancel of request {owner_id} reached the \
		 live connection ({seen} frames after the owner's invoke)"
	);
}

fn remote_tools() -> Arc<FastHashSet<Str>> {
	let mut tools = FastHashSet::default();
	tools.insert(Str::from("bash"));
	Arc::new(tools)
}

/// Waits for `work` with a 30 s bound in REAL time. Paused time cannot bound
/// these waits: a link also waits on the client's reader thread, and when the
/// runtime is idle paused time jumps straight to the next timer, which would
/// expire early.
async fn bounded<T>(work: impl std::future::Future<Output = T>) -> Result<T, &'static str> {
	let (expired_tx, expired) = tokio::sync::oneshot::channel::<()>();
	std::thread::spawn(move || {
		std::thread::sleep(Duration::from_secs(30));
		let _ = expired_tx.send(());
	});
	tokio::select! {
		value = work => Ok(value),
		_ = expired => Err("did not finish within 30 s of real time"),
	}
}

/// Starts a partitioned client whose remote route dials through `connector`
/// and completes the hello on both routes.
async fn partitioned(
	connector: impl EnvConnector,
	remote: &InProcessEnvTransport,
	local: &InProcessEnvTransport,
	remote_pipe: DialedPipe,
	local_pipe: FramePipe,
) -> (EnvClient, JoinHandle<Result<(), PartitionError>>) {
	let (client, router) = PartitionedEnvTransport::spawn_reconnecting(
		local_pipe,
		remote_pipe,
		remote_tools(),
		connector,
		ReconnectPolicy::DEFAULT,
	);
	let (served, (), ()) = tokio::join!(
		client.hello(client_hello()),
		accept(local, daemon_hello()),
		accept(&remote, daemon_hello()),
	);
	served.expect("partitioned hello");
	(client, router)
}

/// Sends `count` remote calls that the daemon never reads.
async fn stall_remote(client: &EnvClient, count: usize) -> Vec<omp_env::Invocation> {
	let mut calls = Vec::new();
	for index in 0..count {
		calls.push(
			client
				.invoke(invoke(&format!("stalled-{index}"), "bash"))
				.await
				.expect("open a remote call"),
		);
	}
	calls
}

/// A remote route whose daemon never reads fills its bounded queue. The router
/// must answer the call it cannot queue with a typed saturation error, and the
/// Local route must keep serving. Mutation caught: an awaited send in the
/// router (the Local frame never arrives and the saturated call never answers).
#[tokio::test]
async fn a_stalled_remote_route_saturates_with_a_typed_error_and_never_blocks_local() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let mut calls = stall_remote(&client, 256).await;

	let mut local_call = client
		.invoke(invoke("local-call", "ask"))
		.await
		.expect("open the local call");
	let local_frame = tokio::time::timeout(Duration::from_secs(5), local.recv())
		.await
		.expect("a saturated remote route must not block the Local route")
		.expect("the local frame");
	local
		.send(update(local_frame.request_id, "local-call"))
		.await
		.expect("local update");
	let event = tokio::time::timeout(Duration::from_secs(5), local_call.next_event())
		.await
		.expect("the Local call is served")
		.expect("the Local event");
	assert!(matches!(event, Some(omp_env::InvocationEvent::Update(_))), "{event:?}");

	let saturated =
		tokio::time::timeout(Duration::from_secs(5), calls.last_mut().expect("calls").next_event())
			.await
			.expect("the call that found the queue full is answered")
			.expect_err("a call that cannot be queued must fail");
	assert!(
		matches!(&saturated, ClientError::Protocol(error)
			if error.code == frame::ProtocolErrorCode::ResourceExhausted as i32),
		"{saturated:?}"
	);
	assert!(!matches!(saturated, ClientError::OutcomeUnknown { .. }), "{saturated:?}");
}

/// Dropping the last client must end the router even while the remote route is
/// stalled. Mutation caught: an awaited send in the router, which blocks on a
/// full queue and never sees the client drop.
#[tokio::test]
async fn dropping_the_client_while_the_remote_route_is_stalled_ends_the_router() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let calls = stall_remote(&client, 256).await;

	// Each invocation holds a client clone, so the invocations end with the client.
	drop(calls);
	drop(client);
	let ended = tokio::time::timeout(Duration::from_secs(5), router)
		.await
		.expect("a stalled router must still end once its client is gone")
		.expect("the router task");
	assert!(matches!(ended, Err(PartitionError::ClientClosed)), "{ended:?}");
}

/// Owner decision 4: once reconnecting stops on the production (partitioned)
/// route, a remote call fails with `ReconnectFailed` carrying the attempt count
/// and the last cause. Mutation caught: answering with the pre-amendment
/// `Protocol(Internal, "remote environment backend closed")`.
#[tokio::test(start_paused = true)]
async fn exhaustion_on_the_partitioned_route_fails_remote_calls_with_the_typed_error() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (_daemon, connector) = scripted([refused; 5]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	// The daemon dies: the remote route loses its transport and redials, and every
	// dial is refused.
	drop(remote);

	let failure = bounded(async {
		link_reaches(&client, LinkStatus::Failed).await;
		failure_after_stop(&client).await
	})
	.await
	.expect("reconnecting must stop after five refused attempts");
	let ReconnectFailure::Exhausted { attempts, last } = failure.as_ref() else {
		panic!("expected Exhausted, got {failure:?}");
	};
	assert_eq!(*attempts, 5);
	assert!(
		matches!(last, LinkLoss::Io(cause) if cause.kind() == io::ErrorKind::ConnectionRefused),
		"{last:?}"
	);
}

/// Owner decision 5 (bounded time): a dial that never completes is a timed-out
/// attempt, and the next attempt reattaches. Mutation caught: no attempt
/// timeout, so the link waits in the dial forever.
#[tokio::test(start_paused = true)]
async fn a_dial_that_never_completes_times_out_and_the_next_attempt_succeeds() {
	let (client, _link, daemon, server) = connected([Dial::Hang]).await;
	drop(server);

	bounded(async {
		let replacement = daemon.next_server().await;
		accept(&replacement, daemon_hello()).await;
		link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	})
	.await
	.expect("a hung dial must time out and the next attempt must reattach");
	assert_eq!(daemon.dials(), 1 + 2, "the first dial, the hung attempt and the reattach");
}

/// A daemon that accepts the socket but never answers the repeated hello must
/// not hold the link forever. Mutation caught: no timeout around the handshake.
#[tokio::test(start_paused = true)]
async fn a_handshake_that_never_answers_times_out_and_the_next_attempt_succeeds() {
	let (client, _link, daemon, server) = connected([]).await;
	drop(server);

	bounded(async {
		let silent = daemon.next_server().await;
		let repeated = silent.recv().await.expect("the repeated hello");
		assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");
		let replacement = daemon.next_server().await;
		accept(&replacement, daemon_hello()).await;
		link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	})
	.await
	.expect("a silent handshake must time out and the next attempt must reattach");
	assert_eq!(daemon.dials(), 1 + 2, "the first dial, the silent attempt and the reattach");
}

/// Attempt-budget rule (decision 1, recorded for ratification): a transport
/// that is lost again before it has stayed up for `max_delay` does not refresh
/// the budget. A flapping peer therefore exhausts five attempts in total.
/// Mutation caught: resetting the attempt count on every successful handshake.
#[tokio::test(start_paused = true)]
async fn a_flapping_daemon_exhausts_one_attempt_budget_across_its_reattaches() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (client, link, daemon, server) =
		connected([Dial::Accept, refused, refused, refused, refused]).await;
	drop(server);

	let flapping = daemon.next_server().await;
	accept(&flapping, daemon_hello()).await;
	link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	drop(flapping);

	let failure = bounded(async {
		link
			.await
			.expect("the link task ends after the budget is spent");
		failure_after_stop(&client).await
	})
	.await
	.expect("a flapping daemon must exhaust the shared budget");
	let ReconnectFailure::Exhausted { attempts, last } = failure.as_ref() else {
		panic!("expected Exhausted, got {failure:?}");
	};
	assert_eq!(*attempts, 5);
	assert!(
		matches!(last, LinkLoss::Io(cause) if cause.kind() == io::ErrorKind::ConnectionRefused),
		"{last:?}"
	);
	assert_eq!(daemon.dials(), 1 + 1 + 4, "the first dial, one reattach and four attempts");
}

/// The guard for the flapping rule: a reattached transport that stays up for
/// `max_delay` starts a fresh budget, so five refused attempts follow. Mutation
/// caught: carrying the budget over without a stability window.
#[tokio::test(start_paused = true)]
async fn a_transport_that_stays_up_for_max_delay_resets_the_attempt_budget() {
	let refused = Dial::Fail(io::ErrorKind::ConnectionRefused);
	let (client, link, daemon, server) =
		connected([Dial::Accept, refused, refused, refused, refused, refused]).await;
	drop(server);

	let stable = daemon.next_server().await;
	accept(&stable, daemon_hello()).await;
	link_reaches(&client, LinkStatus::Connected { epoch: 1 }).await;
	tokio::time::sleep(ReconnectPolicy::DEFAULT.max_delay).await;
	drop(stable);

	let failure = bounded(async {
		link
			.await
			.expect("the link task ends after the fresh budget is spent");
		failure_after_stop(&client).await
	})
	.await
	.expect("a fresh budget must still end in exhaustion");
	let ReconnectFailure::Exhausted { attempts, .. } = failure.as_ref() else {
		panic!("expected Exhausted, got {failure:?}");
	};
	assert_eq!(*attempts, 5);
	assert_eq!(daemon.dials(), 1 + 1 + 5, "the first dial, one reattach and five fresh attempts");
}

/// Owner decision 3 on the production route: frames queued for a request when
/// its transport drops are never written to the new daemon. This passes at the
/// reviewed head only because `lose_remote` discards the lost ids; it is kept
/// as the guard for that fix.
#[tokio::test(start_paused = true)]
async fn queued_frames_of_a_lost_remote_request_never_reach_the_new_daemon() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(1);
	let (daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	// The daemon reads nothing: one frame fills the one-slot pipe and the rest
	// queue.
	let lost = stall_remote(&client, 8).await;
	drop(remote);
	let replacement = daemon.next_server().await;
	accept(&replacement, daemon_hello()).await;
	tokio::time::sleep(Duration::from_millis(1)).await;
	let _after = client
		.invoke(invoke("after-reconnect", "bash"))
		.await
		.expect("open a call after the reconnect");
	let sent = replacement
		.recv()
		.await
		.expect("the new call reaches the reconnected daemon");
	match sent.body {
		Some(client_frame::Body::InvokeTool(request)) => {
			assert_eq!(request.invocation_id, "after-reconnect");
		},
		other => panic!("a queued frame of a lost request reached the new daemon: {other:?}"),
	}
	drop(lost);
}

/// Review 822c (final, the reviewer's test): the Cancel the router queues for a
/// request it ended by saturation is granted for the live connection only. The
/// daemon dies with that Cancel still queued behind its unread frames; the
/// replacement daemon must not receive it. Mutation caught: a loss that does
/// not clear the grants (`link.granted.lock().clear()` removed from the link's
/// loss branch).
#[tokio::test]
async fn a_cancel_granted_on_saturation_never_reaches_the_replacement_daemon() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let mut owner = client
		.invoke(invoke("saturated-owner", "bash"))
		.await
		.expect("open the owner");
	remote
		.recv()
		.await
		.expect("the owner's invoke reaches the daemon");
	let _stalled = stall_remote(&client, 120).await;
	owner
		.commit_args(Bytes::new(), Bytes::new(), 0, None)
		.await
		.expect("the follow-up is accepted into the caller's stream");
	let error = owner
		.next_event()
		.await
		.expect_err("the saturated request ends as outcome unknown");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");

	drop(remote);
	let replacement = daemon.next_server().await;
	let repeated = replacement.recv().await.expect("the repeated hello");
	assert!(matches!(repeated.body, Some(client_frame::Body::Hello(_))), "{repeated:?}");
	replacement
		.send(hello_frame(daemon_hello()))
		.await
		.expect("answer the repeated hello");
	let (_fresh, sent) = first_sent_call(&client, &replacement, "after-reconnect").await;
	assert!(
		matches!(sent.body, Some(client_frame::Body::InvokeTool(_))),
		"a frame of the lost connection reached the replacement daemon: {sent:?}"
	);
}

/// Review 822c (final): after saturation ends a request, nothing more of it
/// reaches the daemon. The router sends its one granted Cancel; the Cancel that
/// the caller's dropped handle queues afterwards is dropped as retired. Real
/// time, because the dropped handle queues its Cancel on a client thread.
/// Mutation caught: `end_in_flight_as_unknown` not retiring the request
/// (`reconnect.remote.discard(std::iter::once(request_id))` removed), so the
/// caller's Cancel is forwarded to the live daemon as a second Cancel.
#[tokio::test]
async fn nothing_of_a_request_ended_by_saturation_reaches_the_daemon_after_its_cancel() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let mut owner = client
		.invoke(invoke("ended-owner", "bash"))
		.await
		.expect("open the owner");
	let delivered = remote
		.recv()
		.await
		.expect("the owner's invoke reaches the daemon");
	assert!(matches!(delivered.body, Some(client_frame::Body::InvokeTool(_))), "{delivered:?}");
	let owner_id = delivered.request_id;
	let _stalled = stall_remote(&client, 120).await;
	owner
		.commit_args(Bytes::new(), Bytes::new(), 0, None)
		.await
		.expect("the follow-up is accepted into the caller's stream");
	let error = owner
		.next_event()
		.await
		.expect_err("the saturated request ends as outcome unknown");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");
	// The ended handle is dropped without being relinquished, so it queues its
	// own Cancel for the owner on a client thread.
	drop(owner);
	tokio::time::sleep(Duration::from_millis(100)).await;
	let mut owner_frames = Vec::new();
	while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(200), remote.recv()).await {
		let targets_owner = matches!(&frame.body, Some(client_frame::Body::Cancel(cancel))
			if matches!(cancel.target, Some(frame::cancel_request::Target::TargetRequestId(id)) if id == owner_id));
		if frame.request_id == owner_id || targets_owner {
			owner_frames.push(frame);
		}
	}
	assert_eq!(
		owner_frames.len(),
		1,
		"only the router's Cancel of request {owner_id} may reach the daemon: {owner_frames:?}"
	);
	assert!(matches!(owner_frames[0].body, Some(client_frame::Body::Cancel(_))), "{owner_frames:?}");
}

/// Review 822c (final): when saturation ends a request and the router's Cancel
/// for it cannot be queued because all 64 slots are full, the remote route
/// fails with `ControlQueueFull`; the request is never left running on the
/// daemon without a Cancel. Probe calls fill the data limit (56) until one is
/// refused, then interrupts of queued calls fill the 8 reserved control slots.
/// Real time, so the link's forwarder has stopped before the slots are counted.
/// Mutation caught: ignoring a failed `try_send` of that Cancel (the
/// `Ok(false)` arm of `end_in_flight_as_unknown` and its `ControlQueueFull`
/// branch).
#[tokio::test]
async fn a_saturation_cancel_that_cannot_be_queued_fails_the_remote_route() {
	// partition.rs CONTROL_RESERVE: the slots only control frames may take.
	const RESERVED_CONTROL_SLOTS: usize = 8;
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;
	let mut owner = client
		.invoke(invoke("unqueued-cancel-owner", "bash"))
		.await
		.expect("open the owner");
	remote
		.recv()
		.await
		.expect("the owner's invoke reaches the daemon");
	let mut stalled = stall_remote(&client, 120).await;
	// Let the forwarder fill the daemon's pipe and stop.
	tokio::time::sleep(Duration::from_millis(100)).await;
	// Top the queue up to its data limit: a probe that is queued never answers,
	// and the first refused probe proves the limit is reached. Every queued call
	// stays alive, so no dropped handle queues a Cancel into a control slot.
	loop {
		let mut probe = client
			.invoke(invoke("probe", "bash"))
			.await
			.expect("open a probe call");
		let outcome = tokio::time::timeout(Duration::from_millis(200), probe.next_event()).await;
		match outcome {
			Err(_) => stalled.push(probe),
			Ok(Err(refused)) => {
				assert!(
					matches!(&refused, ClientError::Protocol(error)
						if error.code == frame::ProtocolErrorCode::ResourceExhausted as i32),
					"{refused:?}"
				);
				break;
			},
			Ok(Ok(event)) => panic!("a stalled daemon answered a probe: {event:?}"),
		}
	}
	for call in stalled.iter().take(RESERVED_CONTROL_SLOTS) {
		call
			.interrupt(Str::from("fill a control slot"))
			.await
			.expect("queue an interrupt of a queued call");
	}
	owner
		.commit_args(Bytes::new(), Bytes::new(), 0, None)
		.await
		.expect("the follow-up is accepted into the caller's stream");
	tokio::time::timeout(Duration::from_secs(5), link_reaches(&client, LinkStatus::Failed))
		.await
		.expect("a Cancel that cannot be queued must fail the remote route");
	let failure = failure_after_stop(&client).await;
	assert!(matches!(failure.as_ref(), ReconnectFailure::ControlQueueFull), "{failure:?}");
	drop(owner);
}

/// Owner decision 2026-12-09: Stdin is data. A stdin burst that finds the
/// remote queue full ends only its own request as `OutcomeUnknown`, with a
/// Cancel on the live daemon. The route stays up: the Cancel takes a control
/// slot, and a later call still reaches the daemon. Mutation caught: Stdin
/// classed as control, which fails the whole remote route with
/// `ControlQueueFull`.
#[tokio::test(start_paused = true)]
async fn stdin_saturation_ends_only_its_own_request() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;

	let mut run = client
		.exec(frame::ExecRequest::default())
		.await
		.expect("open the exec");
	let delivered = remote.recv().await.expect("the exec reaches the daemon");
	assert!(matches!(delivered.body, Some(client_frame::Body::Exec(_))), "{delivered:?}");
	let exec_id = delivered.request_id;

	// The daemon never reads again. Kept alive, so no drop queues a Cancel of its
	// own.
	let _stalled = stall_remote(&client, 120).await;
	let input = frame::StdinFrame {
		exec: Bytes::new(),
		input: Some(frame::stdin_frame::Input::Data(Bytes::from_static(b"burst"))),
		..Default::default()
	};
	run.stdin(input)
		.await
		.expect("the stdin is accepted into the caller's stream");
	let outcome = bounded(run.next_event())
		.await
		.expect("the exec ends within 30 s of real time");
	let error = outcome.expect_err("the exec ends as outcome unknown");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");

	let mut cancelled = false;
	while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(50), remote.recv()).await {
		if let Some(client_frame::Body::Cancel(cancel)) = frame.body.as_ref() {
			cancelled |= matches!(
				 cancel.target,
				 Some(frame::cancel_request::Target::TargetRequestId(id)) if id == exec_id
			);
		}
	}
	assert!(cancelled, "the daemon kept running the exec: no Cancel of request {exec_id} arrived");

	// The queue has drained. A later call still reaches the daemon, so the remote
	// route was not failed with ControlQueueFull.
	let _later = client
		.invoke(invoke("after-stdin", "bash"))
		.await
		.expect("the remote route still accepts calls");
	let mut reached = false;
	while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(50), remote.recv()).await {
		if let Some(client_frame::Body::InvokeTool(request)) = frame.body.as_ref() {
			reached |= request.invocation_id == "after-stdin";
		}
	}
	assert!(reached, "the call after the stdin burst never reached the daemon");
	drop(run);
}

/// Owner decision 2026-12-12: a request ended by saturation whose invoke was
/// never forwarded is not run, and no Cancel is sent for it. The daemon reads
/// nothing, so the link filter forwards eight frames and holds the ninth; the
/// owner's invoke is queued behind it and is never forwarded. Its follow-up
/// saturates the queue and the owner ends as outcome unknown. Once the daemon
/// drains, the filter drops the invoke and no Cancel frame exists. Mutation
/// caught: the router queuing a Cancel for a never-forwarded invoke, which the
/// daemon would receive as a no-op.
#[tokio::test(start_paused = true)]
async fn a_saturated_request_whose_invoke_was_never_forwarded_is_not_run_or_cancelled() {
	let (local_pipe, local) = in_process_frames(8);
	let (remote_pipe, remote) = in_process_frames(8);
	let (_daemon, connector) = scripted([]);
	let (client, _router) =
		partitioned(connector, &remote, &local, DialedPipe::new(remote_pipe), local_pipe).await;

	// Nine calls: eight reach the transport, the ninth is held by the filter.
	let _held = stall_remote(&client, 9).await;
	let mut owner = client
		.invoke(invoke("never-forwarded-owner", "bash"))
		.await
		.expect("open the owner");
	let _stalled = stall_remote(&client, 120).await;
	owner
		.commit_args(Bytes::new(), Bytes::new(), 0, None)
		.await
		.expect("the follow-up is accepted into the caller's stream");
	let error = owner
		.next_event()
		.await
		.expect_err("the saturated request ends as outcome unknown");
	assert!(matches!(error, ClientError::OutcomeUnknown { .. }), "{error:?}");

	let mut owner_forwarded = false;
	let mut cancel_sent = false;
	while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(50), remote.recv()).await {
		match frame.body.as_ref() {
			Some(client_frame::Body::InvokeTool(request)) => {
				owner_forwarded |= request.invocation_id == "never-forwarded-owner";
			},
			Some(client_frame::Body::Cancel(_)) => cancel_sent = true,
			_ => {},
		}
	}
	assert!(!owner_forwarded, "the owner's invoke was forwarded, so the daemon would run it");
	assert!(!cancel_sent, "a Cancel was sent for an invoke the daemon never saw");
	drop(owner);
}
