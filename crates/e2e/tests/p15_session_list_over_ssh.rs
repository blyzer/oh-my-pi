//! P15: the owner socket answers a session listing when it is reached over a
//! native SSH forward, with the same owner-socket authority P14 proves locally.
//!
//! Real components: the driver's `SessionWire` on its owner Unix socket, the
//! production kernel and session registry, `omp_ssh`'s stream-local forwarder,
//! and the generated gRPC client dialled through that forwarder. The SSH host
//! is the in-process fixture in `omp_ssh::test_support`, not a real sshd.

use std::{path::Path, sync::Arc, time::Duration};

use omp_agent::{DispatchPolicy, Kernel, StaticPrompt};
use omp_ai::ChatEvent;
use omp_core::Str;
use omp_dom::Dom;
use omp_driver::{
	SessionWire,
	control_visibility::ControlVisibility,
	session_bridge::BridgeLimits,
	sessions::{IrcRelayPolicy, KernelHandle, SessionId, SessionRegistry},
};
use omp_e2e::{
	Context as _, Result,
	support::{ScriptedInference, within},
};
use omp_journal::blob::BlobStore;
use omp_proto::session::v1 as pb;
use omp_ssh::test_support;
use omp_tool::Registry;
use parking_lot::RwLock;

const BOUND: Duration = Duration::from_secs(30);
const SESSION: &str = "p15";

/// Registers the live session the owner socket will list.
fn register<C>(sessions: &SessionRegistry, kernel: &Kernel<C>, root: &Path) {
	let (idle_tx, _) = flume::unbounded();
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

#[tokio::test(flavor = "multi_thread")]
async fn p15_the_owner_socket_lists_its_sessions_over_an_ssh_forward() -> Result<()> {
	let scratch = tempfile::tempdir().context("scratch")?;
	let data_dir = scratch.path().join("data");
	let project = scratch.path().join("project");
	std::fs::create_dir_all(&project).context("project root")?;

	let (inference, _) = ScriptedInference::new(Vec::<Vec<ChatEvent>>::new());
	let kernel = Kernel::new(
		inference,
		Arc::new(Registry::new()),
		DispatchPolicy::new(BlobStore::open(scratch.path().join("blobs")).context("blobs")?),
		StaticPrompt(Str::new_static("P15")),
	);

	let sessions = Arc::new(SessionRegistry::new());
	register(&sessions, &kernel, &project);
	let wire = build_wire(&sessions)?;
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.clone();
		async move { wire.serve(&data_dir).await }
	});

	// The forwarder connects upstream per accepted connection, so the owner
	// socket must exist before the first dial.
	let owner = omp_driver::session_wire::socket_path(&data_dir);
	for _ in 0..200 {
		if owner.exists() {
			break;
		}
		tokio::time::sleep(Duration::from_millis(25)).await;
	}
	if !owner.exists() {
		return Err(omp_e2e::error(format!("the wire never bound {}", owner.display())));
	}

	let ssh = test_support::spawn()
		.await
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let service = test_support::fixture_service(ssh.addr, scratch.path())
		.map_err(|error| omp_e2e::error(error.to_string()))?;
	let local = scratch.path().join("via.sock");
	let forward = service
		.local_streamlocal_forward(test_support::FIXTURE_ALIAS, &local, &owner.to_string_lossy())
		.await
		.context("forward the owner socket over ssh")?;

	let channel = omp_rpc::uds::connect(forward.path())
		.await
		.context("dial the forwarded owner socket")?;
	let mut client = pb::session_control_client::SessionControlClient::new(channel);
	let listed =
		within("listing over ssh", BOUND, client.list_sessions(pb::ListSessionsRequest::default()))
			.await?
			.context("list sessions through the forward")?
			.into_inner()
			.sessions;

	assert_eq!(listed.len(), 1, "the one live session is listed through the forward");
	assert_eq!(listed[0].session_id, SESSION);
	assert_eq!(
		listed[0].project_root,
		project.to_string_lossy(),
		"the reference carries the session's project root over the forward"
	);

	forward.close().await.context("close the forward")?;
	host.abort();
	Ok(())
}
