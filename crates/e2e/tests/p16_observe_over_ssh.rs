//! P16: an observer attached through a native SSH forward converges on the
//! host's tree and follows a live turn, the same convergence P14 proves over
//! the owner socket directly.
//!
//! Real components: the driver's `SessionWire` on its owner Unix socket, the
//! production kernel and session, the owner seam that serves a subscription
//! between turns, `omp_ssh`'s stream-local forwarder, and the generated gRPC
//! client dialled through that forwarder. The SSH host is the in-process
//! fixture in `omp_ssh::test_support`, not a real sshd.
//!
//! Resume, resynchronization and host restart are proven over the owner socket
//! by P14 and are not repeated here.

use std::{path::Path, sync::Arc, time::Duration};

use omp_agent::{DispatchPolicy, Kernel, RunControl, StaticPrompt, TurnInput};
use omp_ai::{BlockKind, ChatEvent, Completion, ExecutionReceipt, FinishReason, Usage};
use omp_app::{attach_cmd, cli::AttachArgs};
use omp_core::Str;
use omp_dom::{Dom, PropId, Value};
use omp_driver::{
	SessionWire,
	control_visibility::ControlVisibility,
	session_bridge::BridgeLimits,
	sessions::{IrcRelayPolicy, KernelHandle, SessionId, SessionRegistry},
};
use omp_e2e::{
	Context as _, Result,
	support::{ScriptedInference, create_session, within},
};
use omp_journal::blob::BlobStore;
use omp_proto::session::v1 as pb;
use omp_session::Session;
use omp_ssh::test_support;
use omp_tool::Registry;
use parking_lot::RwLock;

const BOUND: Duration = Duration::from_secs(30);
const SESSION: &str = "p16";
const FIRST_QUESTION: &str = "what the observer must already see";
const FIRST_ANSWER: &str = "history that precedes the attachment";
const SECOND_QUESTION: &str = "what the observer sees arrive live";
const SECOND_ANSWER: &str = "streamed after the observer attached";

fn reply(text: &'static str) -> Vec<ChatEvent> {
	vec![
		ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text },
		ChatEvent::TextDelta { index: 0, text: Str::new_static(text) },
		ChatEvent::Completed(Completion {
			reason:  FinishReason::Stop,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		}),
	]
}

/// The owner seam a session's holder serves between turns, as the chat
/// controller does.
struct Owner {
	requests: flume::Receiver<flume::Sender<omp_agent::steering::DomSubscription>>,
}

impl Owner {
	/// Answers one subscription request from the session this test holds.
	async fn serve_one(&self, session: &mut Session) -> Result<()> {
		let reply = within("subscription request", BOUND, self.requests.recv_async())
			.await?
			.context("the seam closed")?;
		reply
			.send(session.subscribe())
			.ok()
			.context("the requester went away")?;
		Ok(())
	}
}

/// Registers the live session and returns the owner seam.
fn register<C>(sessions: &SessionRegistry, kernel: &Kernel<C>, root: &Path) -> Owner {
	let (idle_tx, requests) = flume::unbounded();
	sessions.register(Str::new_static(SESSION), KernelHandle {
		id:             SessionId::new(SESSION),
		name:           Str::new_static(SESSION),
		up:             kernel.mailbox(),
		snapshot:       Arc::new(RwLock::new(Dom::new().snapshot())),
		topology:       omp_agent::SessionTopology::main(Str::new_static(SESSION)),
		relay:          IrcRelayPolicy::default(),
		autoreply:      None,
		idle_subscribe: Some(idle_tx),
		ask:            None,
		turn_activity:  Arc::default(),
		project_root:   Arc::from(root),
	});
	Owner { requests }
}

/// Builds a wire over `sessions`, redacting `*/provider` and `*/route` from
/// a caller that lacks `observe_host_local`.
fn build_wire(sessions: &Arc<SessionRegistry>) -> Result<Arc<SessionWire>> {
	Ok(Arc::new(SessionWire::new(
		Arc::clone(sessions),
		BridgeLimits::default(),
		Arc::new(
			ControlVisibility::from_entries(["*/provider", "*/route"]).context("redaction table")?,
		),
		Duration::from_secs(60),
	)))
}

fn attach_request(session: &str) -> pb::AttachRequest {
	pb::AttachRequest { session_id: session.to_owned(), resume_epoch: 0, resume_seq: 0 }
}

/// The observer's local replica of the host's tree.
#[derive(Default)]
struct Replica {
	dom:             Option<Dom>,
	partial:         Vec<u8>,
	/// Whether this attachment was sent a snapshot at all.
	snapshot_chunks: usize,
}

impl Replica {
	/// Folds one frame exactly as `omp attach` does. A resync is a failure
	/// here: this attachment starts from a fresh owner, so none is expected.
	fn fold(&mut self, frame: pb::attach_frame::Frame) -> Result<()> {
		match frame {
			pb::attach_frame::Frame::Welcome(_) | pb::attach_frame::Frame::Heartbeat(_) => {},
			pb::attach_frame::Frame::SnapshotChunk(chunk) => {
				self.snapshot_chunks += 1;
				self.partial.extend_from_slice(&chunk.bytes);
				if chunk.r#final {
					let snapshot =
						omp_dom::Snapshot::from_bytes(&self.partial).context("decode snapshot")?;
					self.partial.clear();
					self.dom = Some(Dom::from_snapshot(&snapshot));
				}
			},
			pb::attach_frame::Frame::Event(event) => {
				let decoded = omp_dom::wire::decode_event(&event.bytes).context("decode event")?;
				self
					.dom
					.as_mut()
					.context("an event arrived before any snapshot")?
					.apply_event(&decoded)
					.context("apply event")?;
			},
			pb::attach_frame::Frame::Resync(resync) => {
				return Err(omp_e2e::error(format!("unexpected resync: {}", resync.reason)));
			},
		}
		Ok(())
	}

	/// The replica's transcript text, for comparison with the host's.
	fn transcript(&self) -> String {
		self.dom.as_ref().map(transcript_of).unwrap_or_default()
	}
}

/// Every assistant and user text in document order.
///
/// Convergence is asserted on the transcript the tree projects, as P14 does,
/// because the canonical bytes are not a fixed point for a non-compact JSON
/// property (recorded in `TASKS.md`).
fn transcript_of(dom: &Dom) -> String {
	let mut out = String::new();
	for turn in dom.children(dom.body()) {
		for handle in dom.children(*turn) {
			let Some(node) = dom.get(*handle) else {
				continue;
			};
			if let Some(text) = node.prop(&PropId::Text.into()).and_then(Value::as_str) {
				out.push_str(text);
				out.push('\n');
			}
		}
	}
	out
}

/// Reads frames until `wanted` have arrived, folding each one.
async fn fold_frames<S>(stream: &mut S, replica: &mut Replica, wanted: usize) -> Result<()>
where
	S: futures::Stream<Item = std::result::Result<pb::AttachFrame, tonic::Status>> + Unpin,
{
	use futures::StreamExt as _;

	let mut seen = 0;
	while seen < wanted {
		let frame = within("attach frame", BOUND, stream.next())
			.await?
			.context("the stream ended early")?
			.context("the stream faulted")?;
		if let Some(body) = frame.frame {
			replica.fold(body)?;
			seen += 1;
		}
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn p16_an_observer_over_ssh_converges_and_follows_a_live_turn() -> Result<()> {
	let scratch = tempfile::tempdir().context("scratch")?;
	let data_dir = scratch.path().join("data");
	let project = scratch.path().join("project");
	std::fs::create_dir_all(&project).context("project root")?;

	let mut session = create_session(&scratch.path().join("p16.oms")).context("session")?;
	let (inference, _) = ScriptedInference::new([reply(FIRST_ANSWER), reply(SECOND_ANSWER)]);
	let mut kernel = Kernel::new(
		inference,
		Arc::new(Registry::new()),
		DispatchPolicy::new(BlobStore::open(scratch.path().join("blobs")).context("blobs")?),
		StaticPrompt(Str::new_static("P16")),
	);
	kernel
		.run_turn(
			&mut session,
			TurnInput { text: Str::new_static(FIRST_QUESTION), attachments: Vec::new() },
			RunControl::default(),
		)
		.await
		.context("history turn")?;

	let sessions = Arc::new(SessionRegistry::new());
	let owner = register(&sessions, &kernel, &project);
	let wire = build_wire(&sessions)?;
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.clone();
		async move { wire.serve(&data_dir).await }
	});

	// The forwarder connects upstream per accepted connection, so the owner
	// socket must exist before the first dial.
	let owner_socket = omp_driver::session_wire::socket_path(&data_dir);
	for _ in 0..200 {
		if owner_socket.exists() {
			break;
		}
		tokio::time::sleep(Duration::from_millis(25)).await;
	}
	if !owner_socket.exists() {
		return Err(omp_e2e::error(format!("the wire never bound {}", owner_socket.display())));
	}

	let ssh = test_support::spawn()
		.await
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let service = test_support::fixture_service(ssh.addr, scratch.path())
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let local = scratch.path().join("observe.sock");
	let forward = service
		.local_streamlocal_forward(
			test_support::FIXTURE_ALIAS,
			&local,
			&owner_socket.to_string_lossy(),
		)
		.await
		.context("forward the owner socket over ssh")?;
	let channel = omp_rpc::uds::connect(forward.path())
		.await
		.context("dial the forwarded owner socket")?;
	let mut client = pb::session_control_client::SessionControlClient::new(channel);

	// 1. Convergence over the forward. The session is idle, so the owner seam
	//    answers.
	let (attached, served) =
		tokio::join!(client.attach(attach_request(SESSION)), owner.serve_one(&mut session));
	served?;
	let mut stream = attached.context("attach over ssh")?.into_inner();
	let mut observer = Replica::default();
	fold_frames(&mut stream, &mut observer, 2).await?;
	assert!(observer.snapshot_chunks > 0, "the attachment over ssh opened with a snapshot");
	assert_eq!(
		observer.transcript(),
		transcript_of(session.dom()),
		"the replica over ssh starts at the host's tree"
	);
	assert!(
		observer.transcript().contains(FIRST_ANSWER),
		"the snapshot over ssh carries the history that precedes the attachment"
	);

	// 2. A turn the observer watches arrive through the forward.
	kernel
		.run_turn(
			&mut session,
			TurnInput { text: Str::new_static(SECOND_QUESTION), attachments: Vec::new() },
			RunControl::default(),
		)
		.await
		.context("watched turn")?;
	let host_transcript = transcript_of(session.dom());
	while !observer.transcript().contains(SECOND_ANSWER) {
		fold_frames(&mut stream, &mut observer, 1).await?;
	}
	assert_eq!(
		observer.transcript(),
		host_transcript,
		"the replica over ssh followed the host through a live turn"
	);

	drop(stream);
	forward.close().await.context("close the forward")?;
	host.abort();
	Ok(())
}

/// Runs the host's side of a watched attachment: answers the subscription and
/// runs a live turn that the attachment must carry.
async fn drive_watched_turn(
	owner: &Owner,
	session: &mut Session,
	kernel: &mut Kernel<ScriptedInference>,
) -> Result<()> {
	owner.serve_one(session).await?;
	kernel
		.run_turn(
			session,
			TurnInput { text: Str::new_static(SECOND_QUESTION), attachments: Vec::new() },
			RunControl::default(),
		)
		.await
		.context("watched turn")?;
	Ok(())
}

/// `omp attach --observe --via` is the command the operator runs. Its own path
/// (the forward, the dial, the observation and the close) runs against the same
/// host, and the observation attaches rather than being refused.
#[tokio::test(flavor = "multi_thread")]
async fn p16_the_attach_command_observes_over_the_forward() -> Result<()> {
	let scratch = tempfile::tempdir().context("scratch")?;
	let data_dir = scratch.path().join("data");
	let project = scratch.path().join("project");
	std::fs::create_dir_all(&project).context("project root")?;

	let mut session = create_session(&scratch.path().join("p16cmd.oms")).context("session")?;
	let (inference, _) = ScriptedInference::new([reply(FIRST_ANSWER), reply(SECOND_ANSWER)]);
	let mut kernel = Kernel::new(
		inference,
		Arc::new(Registry::new()),
		DispatchPolicy::new(BlobStore::open(scratch.path().join("blobs")).context("blobs")?),
		StaticPrompt(Str::new_static("P16")),
	);
	kernel
		.run_turn(
			&mut session,
			TurnInput { text: Str::new_static(FIRST_QUESTION), attachments: Vec::new() },
			RunControl::default(),
		)
		.await
		.context("history turn")?;

	let sessions = Arc::new(SessionRegistry::new());
	let owner = register(&sessions, &kernel, &project);
	let wire = build_wire(&sessions)?;
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.clone();
		async move { wire.serve(&data_dir).await }
	});
	let owner_socket = omp_driver::session_wire::socket_path(&data_dir);
	for _ in 0..200 {
		if owner_socket.exists() {
			break;
		}
		tokio::time::sleep(Duration::from_millis(25)).await;
	}
	if !owner_socket.exists() {
		return Err(omp_e2e::error(format!("the wire never bound {}", owner_socket.display())));
	}

	let ssh = test_support::spawn()
		.await
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let service = test_support::fixture_service(ssh.addr, scratch.path())
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let alias = Str::new(test_support::FIXTURE_ALIAS);
	let args = AttachArgs {
		session:       Some(Str::new(SESSION)),
		observe:       true,
		socket:        None,
		via:           Some(alias.clone()),
		remote_socket: Some(owner_socket),
		resume:        None,
		json:          false,
		project:       None,
	};

	// The command streams until its attachment ends, and this host never ends
	// it (connection tasks outlive the wire's serve task). The timeout is the
	// operator's interrupt. A refused attachment returns before the timeout, so
	// an elapsed timeout is the proof that the command attached and stayed
	// attached through the live turn.
	let (attached, driven) = tokio::join!(
		tokio::time::timeout(
			Duration::from_secs(5),
			attach_cmd::attach_over_forward(args, &service, &alias, &data_dir),
		),
		drive_watched_turn(&owner, &mut session, &mut kernel),
	);
	driven?;
	host.abort();
	let _ = host.await;

	match attached {
		Err(_elapsed) => Ok(()),
		Ok(outcome) => Err(omp_e2e::error(format!(
			"the command ended before the operator interrupted it: {outcome:?}"
		))),
	}
}
