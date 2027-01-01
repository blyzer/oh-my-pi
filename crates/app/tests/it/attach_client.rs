//! `omp attach` against a real owner socket.
//!
//! The unit tests fold frames the host never sent; this one dials the socket
//! the driver binds, so the command's own path — socket resolution, dial,
//! and the listing it prints — is exercised end to end.

use std::{path::Path, sync::Arc, time::Duration};

use omp_app::{attach_cmd, cli::AttachArgs};
use omp_core::Str;
use omp_driver::{
	SessionWire,
	control_visibility::ControlVisibility,
	session_bridge::BridgeLimits,
	sessions::{IrcRelayPolicy, KernelHandle, SessionId, SessionRegistry},
};
use parking_lot::RwLock;

/// Registers one session. Listing never reaches the kernel, so the mailbox
/// this handle carries is never read.
fn registered(sessions: &SessionRegistry, id: &'static str, root: &Path) {
	let (up, _mailbox) = flume::unbounded();
	sessions.register(Str::new(id), KernelHandle {
		id: SessionId::new(id),
		name: Str::new(id),
		up,
		snapshot: Arc::new(RwLock::new(omp_dom::Dom::new().snapshot())),
		topology: omp_agent::SessionTopology::main(Str::new(id)),
		relay: IrcRelayPolicy::default(),
		autoreply: None,
		idle_subscribe: None,
		ask: None,
		turn_activity: Arc::default(),
		project_root: Arc::from(root),
	});
}

/// Waits until a host answers on `socket`.
///
/// The socket file appears at `bind`, before `listen`, and a dial in that gap
/// is refused, so the file's existence says nothing about readiness. A dial
/// that succeeds does. The probe connection is dropped at once.
async fn host_answers(socket: &Path) {
	let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
	loop {
		let Err(error) = tokio::net::UnixStream::connect(socket).await else {
			return;
		};
		assert!(
			tokio::time::Instant::now() < deadline,
			"no host answered {} within 10s: {error}",
			socket.display()
		);
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
}

fn args(session: Option<&str>) -> AttachArgs {
	AttachArgs {
		session:       session.map(Str::new),
		observe:       true,
		socket:        None,
		resume:        None,
		json:          false,
		project:       None,
		via:           None,
		remote_socket: None,
	}
}

/// The cause of the old flake, held in one place. A socket that is bound but
/// not yet listening already exists on disk and refuses a dial, so waiting for
/// the file let a client dial a host that was not ready. `host_answers` must
/// return only once the socket listens.
#[tokio::test(flavor = "multi_thread")]
async fn a_bound_socket_is_not_a_host_until_it_listens() {
	use std::sync::atomic::{AtomicBool, Ordering};

	let dir = tempfile::tempdir().expect("a directory");
	let socket = dir.path().join("late.sock");
	let bound = tokio::net::UnixSocket::new_stream().expect("a socket");
	bound.bind(&socket).expect("the socket binds");
	assert!(socket.exists(), "the file exists from bind");
	assert!(
		tokio::net::UnixStream::connect(&socket).await.is_err(),
		"a bound socket that does not listen refuses a dial"
	);

	// Set before `listen`, so a dial that succeeds can only come after it.
	let listening = Arc::new(AtomicBool::new(false));
	let late = tokio::spawn({
		let listening = Arc::clone(&listening);
		async move {
			tokio::time::sleep(Duration::from_millis(150)).await;
			listening.store(true, Ordering::SeqCst);
			bound.listen(16).expect("the socket listens")
		}
	});
	host_answers(&socket).await;
	assert!(listening.load(Ordering::SeqCst), "the wait returned before the socket listened");
	drop(late.await.expect("the listener task"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_lists_what_the_local_host_serves() {
	let data_dir = tempfile::tempdir().expect("a data directory");
	let project = tempfile::tempdir().expect("a project root");
	let sessions = Arc::new(SessionRegistry::new());
	registered(&sessions, "live", project.path());
	let wire = Arc::new(SessionWire::new(
		Arc::clone(&sessions),
		BridgeLimits::default(),
		Arc::new(ControlVisibility::from_entries(["*/provider"]).expect("the table parses")),
		Duration::from_secs(60),
	));
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.path().to_path_buf();
		async move { wire.serve(&data_dir).await }
	});
	let socket = omp_driver::session_wire::socket_path(data_dir.path());
	host_answers(&socket).await;

	attach_cmd::run(args(None), data_dir.path())
		.await
		.expect("the command lists the host's sessions");

	// A session the host does not serve is refused rather than reported as an
	// empty attachment.
	let missing = attach_cmd::run(args(Some("absent")), data_dir.path())
		.await
		.expect_err("an unknown session has nothing to observe");
	assert!(
		format!("{missing:?}").contains("refused the attachment"),
		"the client reports the host's refusal, got {missing:?}"
	);

	host.abort();
}

/// `attach --via` reaches the owner socket through a native SSH forward and
/// lists the host's sessions across it. The SSH host is the in-process fixture,
/// so the forward, the dial and the listing are real; only the host is local.
#[tokio::test(flavor = "multi_thread")]
async fn attach_over_an_ssh_forward_lists_the_host_sessions() {
	let data_dir = tempfile::tempdir().expect("a data directory");
	let project = tempfile::tempdir().expect("a project root");
	let keys = tempfile::tempdir().expect("a key directory");
	let sessions = Arc::new(SessionRegistry::new());
	registered(&sessions, "live", project.path());
	let wire = Arc::new(SessionWire::new(
		Arc::clone(&sessions),
		BridgeLimits::default(),
		Arc::new(ControlVisibility::from_entries(["*/provider"]).expect("the table parses")),
		Duration::from_secs(60),
	));
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.path().to_path_buf();
		async move { wire.serve(&data_dir).await }
	});
	let socket = omp_driver::session_wire::socket_path(data_dir.path());
	host_answers(&socket).await;

	let ssh = omp_ssh::test_support::spawn()
		.await
		.expect("an in-process ssh host");
	let service =
		omp_ssh::test_support::fixture_service(ssh.addr, keys.path()).expect("the fixture service");
	let alias = Str::new(omp_ssh::test_support::FIXTURE_ALIAS);
	let mut via = args(None);
	via.via = Some(alias.clone());
	via.remote_socket = Some(socket.clone());

	attach_cmd::attach_over_forward(via, &service, &alias, data_dir.path())
		.await
		.expect("the listing crosses the ssh forward");

	// A local socket named where a remote one belongs is refused before any dial.
	let mut local = args(None);
	local.via = Some(alias.clone());
	local.socket = Some(socket.clone());
	assert!(
		attach_cmd::attach_over_forward(local, &service, &alias, data_dir.path())
			.await
			.is_err(),
		"--socket is refused on the --via path"
	);

	host.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_host_is_an_error_naming_the_socket() {
	let data_dir = tempfile::tempdir().expect("a data directory");
	let error = attach_cmd::run(args(Some("live")), data_dir.path())
		.await
		.expect_err("nothing serves this data directory");
	let rendered = format!("{error:?}");
	assert!(
		rendered.contains("no session host answers") && rendered.contains("session.sock"),
		"the error names the socket it dialled, got {rendered}"
	);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_must_be_declared_read_only() {
	let data_dir = tempfile::tempdir().expect("a data directory");
	let sessions = Arc::new(SessionRegistry::new());
	let wire = Arc::new(SessionWire::new(
		Arc::clone(&sessions),
		BridgeLimits::default(),
		Arc::new(ControlVisibility::from_entries(["*/provider"]).expect("the table parses")),
		Duration::from_secs(60),
	));
	let host = tokio::spawn({
		let wire = Arc::clone(&wire);
		let data_dir = data_dir.path().to_path_buf();
		async move { wire.serve(&data_dir).await }
	});
	let socket = omp_driver::session_wire::socket_path(data_dir.path());
	host_answers(&socket).await;

	let mut bare = args(Some("live"));
	bare.observe = false;
	let error = attach_cmd::run(bare, data_dir.path())
		.await
		.expect_err("an attachment without --observe is refused");
	assert!(
		format!("{error:?}").contains("read-only"),
		"the client says why it refused, got {error:?}"
	);

	host.abort();
}
