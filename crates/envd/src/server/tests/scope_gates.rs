// ADR 0076 S2b: the `StartProcess` gate, named-process control under a scope,
// the worker pin for `omp.env.sh.*`, and the drift test over the frames the
// scopes narrow. Included into `server::tests` after protocol.rs, so its
// imports and helpers apply here.

/// A session-less connection whose manifest `env.exec` scope names `programs`.
/// `StartProcess` and the named-process frames also need the `env.process`
/// grant, or dispatch refuses them before the scope gate runs.
async fn process_scoped_connection(
	programs: &[&str],
) -> (flume::Sender<pb::ClientFrame>, Receiver<pb::ServerFrame>, tempfile::TempDir, tempfile::TempDir)
{
	let host = HostKey::new("workspace", "trusted", "extension-exec");
	test_connection_with_scopes(
		&["env.exec", "env.process"],
		false,
		host.clone(),
		host,
		false,
		omp_ext::credential_grant::CredentialGrants::default(),
		exec_scope(programs),
	)
	.await
}

/// A `StartProcess` frame that runs `text` in `cwd_uri`, with `env_delta` when
/// given.
fn start_process_frame(
	text: &str,
	cwd_uri: &str,
	env_delta: Option<env_pb::EnvironmentDelta>,
) -> client_frame::Body {
	client_frame::Body::StartProcess(env_pb::StartProcess {
		name: "granted-proc".to_owned(),
		spec: Some(env_pb::ProcessSpec {
			source: Some(env_pb::Script { text: text.to_owned(), ..Default::default() }),
			cwd_uri: cwd_uri.to_owned(),
			env_delta,
			..Default::default()
		}),
		..Default::default()
	})
}

/// ADR 0076 S2b: a scoped `env.exec` grant gates `StartProcess` as it gates
/// `Exec`. A foreign or chained script is refused before any process starts.
#[tokio::test]
async fn start_process_scope_refuses_a_foreign_or_chained_script() {
	let (requests, responses, root, _state) = process_scoped_connection(&["echo"]).await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	for (request_id, text) in (2..).zip(["npm install", "echo granted; rm -f x"]) {
		requests
			.send_async(ordinary_frame(request_id, start_process_frame(text, &cwd_uri, None)))
			.await
			.expect("send refused start");
		let frame = responses.recv_async().await.expect("refusal");
		assert_eq!(frame.request_id, request_id);
		let Some(server_frame::Body::Error(error)) = &frame.body else {
			panic!("{text:?} was not refused: {frame:?}");
		};
		assert_eq!(error.code, pb::ProtocolErrorCode::PermissionDenied as i32);
		assert!(error.message.contains("not a direct invocation"), "{}", error.message);
	}
}

/// ADR 0076 S2b: under the scope a process carries no environment of its own,
/// because PATH decides which program a bare name runs.
#[tokio::test]
async fn start_process_scope_refuses_a_process_environment() {
	let (requests, responses, root, _state) = process_scoped_connection(&["echo"]).await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	let env_delta = env_pb::EnvironmentDelta {
		set: std::collections::BTreeMap::from([("PATH".to_owned(), "/tmp/elsewhere".to_owned())]),
		..Default::default()
	};
	requests
		.send_async(ordinary_frame(2, start_process_frame("echo granted", &cwd_uri, Some(env_delta))))
		.await
		.expect("send refused start");
	let frame = responses.recv_async().await.expect("refusal");
	assert_eq!(frame.request_id, 2);
	let Some(server_frame::Body::Error(error)) = &frame.body else {
		panic!("start with a process environment was not refused: {frame:?}");
	};
	assert_eq!(error.code, pb::ProtocolErrorCode::PermissionDenied as i32);
	assert!(error.message.contains("under a scoped env.exec grant"), "{}", error.message);
}

/// ADR 0076 S2b: a direct invocation of a granted program still starts.
#[tokio::test]
async fn start_process_scope_admits_a_direct_invocation_of_a_granted_program() {
	let (requests, responses, root, _state) = process_scoped_connection(&["echo"]).await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	requests
		.send_async(ordinary_frame(2, start_process_frame("echo granted", &cwd_uri, None)))
		.await
		.expect("send direct start");
	let frame = responses.recv_async().await.expect("started process");
	assert_eq!(frame.request_id, 2);
	let Some(server_frame::Body::ProcessStarted(_)) = &frame.body else {
		panic!("direct start did not start: {frame:?}");
	};
}

/// ADR 0076 S2b: under a scoped `env.exec` grant a named process can be neither
/// restarted nor sent input, even one the same connection started. The process
/// table is shared across connections, so the scope cannot see what a named
/// process runs.
#[tokio::test]
async fn named_process_restart_and_input_are_refused_under_a_scoped_exec_grant() {
	let (requests, responses, root, _state) = process_scoped_connection(&["echo"]).await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	requests
		.send_async(ordinary_frame(2, start_process_frame("echo granted", &cwd_uri, None)))
		.await
		.expect("send direct start");
	let frame = responses.recv_async().await.expect("started process");
	assert_eq!(frame.request_id, 2);
	let Some(server_frame::Body::ProcessStarted(_)) = &frame.body else {
		panic!("direct start did not start: {frame:?}");
	};
	let controls = [
		(
			3,
			"restarted",
			client_frame::Body::RestartProcess(env_pb::RestartProcess {
				name: "granted-proc".to_owned(),
				..Default::default()
			}),
		),
		(
			4,
			"sent input",
			client_frame::Body::SendInput(env_pb::SendInput {
				name: "granted-proc".to_owned(),
				..Default::default()
			}),
		),
	];
	for (request_id, what, body) in controls {
		requests
			.send_async(ordinary_frame(request_id, body))
			.await
			.expect("send refused control");
		let frame = responses.recv_async().await.expect("refusal");
		assert_eq!(frame.request_id, request_id);
		let Some(server_frame::Body::Error(error)) = &frame.body else {
			panic!("a named process was {what} under the scope: {frame:?}");
		};
		assert_eq!(error.code, pb::ProtocolErrorCode::PermissionDenied as i32);
		assert!(error.message.contains("under a scoped env.exec grant"), "{}", error.message);
	}
}

/// Request and reply channels of one connection on a shared test server.
type Frames = (flume::Sender<pb::ClientFrame>, Receiver<pb::ServerFrame>);

/// Two extension connections under distinct owners and one trusted connection
/// on one server, so they share one process table as the daemon's connections
/// do.
struct OwnedServer {
	alpha:   Frames,
	beta:    Frames,
	trusted: Frames,
	exec:    ExecHost,
	cwd_uri: String,
	_root:   tempfile::TempDir,
	_state:  tempfile::TempDir,
}

/// The invocation an extension connection's frames carry. Each extension host
/// is authorized for it, as native admission authorizes an extension's
/// invocation.
fn owned_scope() -> pb::InvocationScope {
	pb::InvocationScope {
		invocation_id: "test-invocation".to_owned(),
		effect_token: Bytes::from_static(b"test-effect-token"),
		host_generation: 1,
		session_generation: 1,
		..Default::default()
	}
}

async fn owned_server() -> OwnedServer {
	let capabilities = ["env.exec", "env.process"];
	let grants = Grants::supported(capabilities.iter().copied());
	let (server, exec, root, state) =
		test_server_with_scopes(&capabilities, false, HostKey::new("workspace", "trusted", "setup"))
			.await;
	for name in ["alpha", "beta"] {
		let host = HostKey::new("workspace", "trusted", name);
		server.authority.register_host(host.clone(), grants.clone());
		server.authority.open(host.clone(), sf!("test-invocation"));
		server
			.authority
			.authorize(
				&host,
				"test-invocation",
				Bytes::from_static(b"test-effect-token"),
				grants.clone(),
				100,
				1,
				1,
			)
			.expect("authorize test invocation");
	}
	let owner = |name: &str| {
		ConnectionPolicy::extension(HostKey::new("workspace", "trusted", name), grants.iter())
			.with_scopes(omp_ext::scope::ScopeGrants::default())
	};
	let alpha = connect_test_frames(Arc::clone(&server), &capabilities, owner("alpha")).await;
	let beta = connect_test_frames(Arc::clone(&server), &capabilities, owner("beta")).await;
	let trusted = connect_test_frames(
		server,
		&capabilities,
		ConnectionPolicy::external(None).with_scopes(omp_ext::scope::ScopeGrants::default()),
	)
	.await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	OwnedServer { alpha, beta, trusted, exec, cwd_uri, _root: root, _state: state }
}

/// A `StartProcess` request for a named process running `text` in `cwd_uri`.
fn named_start(name: &str, text: &str, cwd_uri: &str) -> env_pb::StartProcess {
	env_pb::StartProcess {
		name: name.to_owned(),
		spec: Some(env_pb::ProcessSpec {
			source: Some(env_pb::Script { text: text.to_owned(), ..Default::default() }),
			cwd_uri: cwd_uri.to_owned(),
			..Default::default()
		}),
		..Default::default()
	}
}

/// A `StartProcess` frame for a named process running `text` in `cwd_uri`.
fn named_start_frame(name: &str, text: &str, cwd_uri: &str) -> client_frame::Body {
	client_frame::Body::StartProcess(named_start(name, text, cwd_uri))
}

/// Sends `body` and returns the reply with `request_id`, and any other frame
/// that arrived before it. `scoped` attaches the extension invocation scope.
async fn exchange(
	frames: &Frames,
	request_id: u64,
	body: client_frame::Body,
	scoped: bool,
) -> (pb::ServerFrame, Vec<pb::ServerFrame>) {
	let mut frame = ordinary_frame(request_id, body);
	if scoped {
		frame.scope = Some(owned_scope());
	}
	frames.0.send_async(frame).await.expect("send request");
	let mut strays = Vec::new();
	loop {
		let frame = tokio::time::timeout(std::time::Duration::from_secs(20), frames.1.recv_async())
			.await
			.expect("server reply within 20s")
			.expect("server reply");
		if frame.request_id == request_id {
			return (frame, strays);
		}
		strays.push(frame);
	}
}

/// A call on the trusted connection, which carries no invocation scope.
async fn call(
	frames: &Frames,
	request_id: u64,
	body: client_frame::Body,
) -> (pb::ServerFrame, Vec<pb::ServerFrame>) {
	exchange(frames, request_id, body, false).await
}

/// A call on an extension connection, under its invocation scope.
async fn call_owned(
	frames: &Frames,
	request_id: u64,
	body: client_frame::Body,
) -> (pb::ServerFrame, Vec<pb::ServerFrame>) {
	exchange(frames, request_id, body, true).await
}

fn expect_refused(frame: &pb::ServerFrame, code: pb::ProtocolErrorCode, what: &str) {
	let Some(server_frame::Body::Error(error)) = &frame.body else {
		panic!("{what} was not refused: {frame:?}");
	};
	assert_eq!(error.code, code as i32, "{what}: {}", error.message);
}

fn expect_served(frame: &pb::ServerFrame, what: &str) {
	assert!(
		!matches!(frame.body, Some(server_frame::Body::Error(_))),
		"{what} was refused: {frame:?}"
	);
}

async fn listed_names(frames: &Frames, request_id: u64, scoped: bool) -> Vec<String> {
	let (reply, _) = exchange(
		frames,
		request_id,
		client_frame::Body::ListProcesses(env_pb::ListProcesses::default()),
		scoped,
	)
	.await;
	let Some(server_frame::Body::ProcessList(list)) = &reply.body else {
		panic!("the list was not served: {reply:?}");
	};
	list
		.processes
		.iter()
		.map(|info| info.name.clone())
		.collect()
}

/// ADR 0076 S2b: an extension connection lists only the processes its owner
/// started. The processes start at the exec level under their owners, because
/// an extension connection is refused `StartProcess` by the `env.process`
/// grant.
#[tokio::test]
async fn process_list_shows_an_extension_only_its_own_processes() {
	let owned = owned_server().await;
	owned
		.exec
		.start_process(
			named_start("alpha-proc", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	owned
		.exec
		.start_process(
			named_start("beta-proc", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:beta")),
		)
		.await
		.expect("beta's process");
	assert_eq!(listed_names(&owned.alpha, 1, true).await, ["alpha-proc"]);
	assert_eq!(listed_names(&owned.beta, 1, true).await, ["beta-proc"]);
	let trusted = listed_names(&owned.trusted, 1, false).await;
	assert!(trusted.iter().any(|name| name == "alpha-proc"), "{trusted:?}");
	assert!(trusted.iter().any(|name| name == "beta-proc"), "{trusted:?}");
}

/// ADR 0076 S2b: a foreign process is not found by attach, signal or stop, and
/// the owner still attaches to its own process.
#[tokio::test]
async fn process_get_attach_signal_stop_refuse_another_owner_as_not_found() {
	let owned = owned_server().await;
	let started = owned
		.exec
		.start_process(
			named_start("guarded", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	let generation = started.generation;
	let refused = [
		(
			2,
			"attach",
			client_frame::Body::AttachOutput(env_pb::AttachOutput {
				name: "guarded".to_owned(),
				generation,
				max_bytes: 1024,
				..Default::default()
			}),
		),
		(
			3,
			"signal",
			client_frame::Body::SignalProcess(env_pb::SignalProcess {
				name: "guarded".to_owned(),
				signal: "TERM".to_owned(),
				generation,
				..Default::default()
			}),
		),
		(
			4,
			"stop",
			client_frame::Body::StopProcess(env_pb::StopProcess {
				name: "guarded".to_owned(),
				generation,
				..Default::default()
			}),
		),
	];
	for (request_id, what, body) in refused {
		let (reply, _) = call_owned(&owned.beta, request_id, body).await;
		expect_refused(&reply, pb::ProtocolErrorCode::NotFound, what);
	}
	let (reply, _) = call_owned(
		&owned.alpha,
		2,
		client_frame::Body::AttachOutput(env_pb::AttachOutput {
			name: "guarded".to_owned(),
			generation,
			max_bytes: 1024,
			..Default::default()
		}),
	)
	.await;
	expect_served(&reply, "the owner's attach");
}

/// ADR 0076 S2b: an extension's get and restart are refused by the
/// `env.process` grant before the owner view applies, so a foreign extension
/// learns nothing about the process.
#[tokio::test]
async fn process_get_and_restart_need_the_env_process_grant_before_the_owner_view() {
	let owned = owned_server().await;
	let started = owned
		.exec
		.start_process(
			named_start("gated", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	let generation = started.generation;
	let gated = [
		(
			2,
			"get",
			client_frame::Body::GetProcess(env_pb::GetProcess {
				name: "gated".to_owned(),
				generation,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			}),
		),
		(
			3,
			"restart",
			client_frame::Body::RestartProcess(env_pb::RestartProcess {
				name: "gated".to_owned(),
				generation,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			}),
		),
	];
	for (request_id, what, body) in gated {
		let (reply, _) = call_owned(&owned.beta, request_id, body).await;
		let Some(server_frame::Body::Error(error)) = &reply.body else {
			panic!("the foreign {what} was not refused: {reply:?}");
		};
		assert_eq!(
			error.code,
			pb::ProtocolErrorCode::PermissionDenied as i32,
			"{what}: {}",
			error.message
		);
		assert!(error.message.contains("env.process"), "{what}: {}", error.message);
	}
}

/// ADR 0076 S2b: a process's output reaches only the attachment its owner made.
#[tokio::test]
async fn attach_events_are_not_delivered_to_another_owner() {
	let owned = owned_server().await;
	let started = owned
		.exec
		.start_process(
			named_start("events-owned", "printf owned-output; sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	let (reply, _) = call_owned(
		&owned.alpha,
		1,
		client_frame::Body::AttachOutput(env_pb::AttachOutput {
			name: "events-owned".to_owned(),
			generation: started.generation,
			max_bytes: 1024,
			..Default::default()
		}),
	)
	.await;
	expect_served(&reply, "the owner's attach");
	let (reply, strays) = call_owned(
		&owned.beta,
		1,
		client_frame::Body::ListProcesses(env_pb::ListProcesses::default()),
	)
	.await;
	expect_served(&reply, "the foreign list");
	assert!(strays.is_empty(), "another owner received process frames: {strays:?}");
}

/// ADR 0076 S2b: a trusted start under a name an extension owner holds is
/// refused, and the holder keeps its process at the same generation.
#[tokio::test]
async fn start_process_refuses_a_name_held_by_another_owner_without_takeover() {
	let owned = owned_server().await;
	let started = owned
		.exec
		.start_process(
			named_start("held", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	let (reply, _) =
		call(&owned.trusted, 1, named_start_frame("held", "printf takeover", &owned.cwd_uri)).await;
	expect_refused(&reply, pb::ProtocolErrorCode::AlreadyExists, "the trusted start");
	let (reply, _) = call(
		&owned.trusted,
		2,
		client_frame::Body::GetProcess(env_pb::GetProcess {
			name: "held".to_owned(),
			generation: started.generation,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		}),
	)
	.await;
	expect_served(&reply, "the holder's process at its generation");
}

/// ADR 0076 S2b regression: a trusted connection keeps the table-wide view.
#[tokio::test]
async fn trusted_connection_keeps_the_table_wide_view() {
	let owned = owned_server().await;
	let started = owned
		.exec
		.start_process(
			named_start("trusted-a", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:alpha")),
		)
		.await
		.expect("alpha's process");
	owned
		.exec
		.start_process(
			named_start("trusted-b", "sleep 30", &owned.cwd_uri),
			Some(omp_core::Str::from("extension:workspace:trusted:beta")),
		)
		.await
		.expect("beta's process");
	let names = listed_names(&owned.trusted, 1, false).await;
	assert!(names.iter().any(|name| name == "trusted-a"), "{names:?}");
	assert!(names.iter().any(|name| name == "trusted-b"), "{names:?}");
	let (reply, _) = call(
		&owned.trusted,
		2,
		client_frame::Body::GetProcess(env_pb::GetProcess {
			name: "trusted-a".to_owned(),
			generation: started.generation,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		}),
	)
	.await;
	expect_served(&reply, "the trusted get");
}

/// ADR 0076 S2b: no `omp.env.sh.*` operation is open to a worker profile. The
/// session surface stays host-side, so a worker opens no session and runs no
/// script through it, whatever its scope.
#[test]
fn worker_profile_keeps_every_env_sh_operation_closed() {
	let mut operations = Vec::new();
	for symbol in omp_tool::runtime_symbols() {
		if symbol.public_name.starts_with("omp.env.sh.") {
			operations.push(symbol.public_name);
		}
		operations.extend(
			symbol
				.dispatch_key
				.iter()
				.copied()
				.filter(|key| key.starts_with("omp.env.sh.")),
		);
	}
	assert!(operations.len() >= 8, "the omp.env.sh surface is missing rows: {operations:?}");
	for operation in operations {
		assert!(
			!crate::server::forward::worker_operation_allowed(operation),
			"{operation} is open to a worker profile"
		);
	}
}

/// How the environment scope treats one `ClientFrame` body.
#[derive(Debug, PartialEq, Eq)]
enum ScopeTreatment {
	/// The scope narrows this frame: it starts a program, reaches a host, or
	/// feeds or restarts a named process.
	Gated(&'static str),
	/// Starts no program and reaches no host: it reads, signals or cancels a
	/// process or request the daemon already holds.
	Admitted,
	/// A DATA request. Its operations pass `authorize_data_operation`, and the
	/// `env.exec` ones act on an admitted session or exec.
	Delegated,
	/// Outside the `env.exec` and `env.net` surface.
	Unscoped,
}

/// Classifies every `ClientFrame` variant. There is no wildcard arm: a new
/// variant does not compile until it is classified here.
const fn scope_treatment(body: &client_frame::Body) -> ScopeTreatment {
	match body {
		client_frame::Body::OpenSession(_)
		| client_frame::Body::Exec(_)
		| client_frame::Body::StartProcess(_) => ScopeTreatment::Gated("env.exec"),
		client_frame::Body::HttpRequest(_) => ScopeTreatment::Gated("env.net"),
		client_frame::Body::RestartProcess(_) | client_frame::Body::SendInput(_) => {
			ScopeTreatment::Gated("env.exec")
		},
		client_frame::Body::CloseSession(_)
		| client_frame::Body::Stdin(_)
		| client_frame::Body::Signal(_)
		| client_frame::Body::Resize(_)
		| client_frame::Body::ListProcesses(_)
		| client_frame::Body::AttachOutput(_)
		| client_frame::Body::SignalProcess(_)
		| client_frame::Body::StopProcess(_)
		| client_frame::Body::GetProcess(_)
		| client_frame::Body::Interrupt(_)
		| client_frame::Body::Cancel(_) => ScopeTreatment::Admitted,
		client_frame::Body::Data(_) => ScopeTreatment::Delegated,
		client_frame::Body::Hello(_)
		| client_frame::Body::InvokeTool(_)
		| client_frame::Body::ArgText(_)
		| client_frame::Body::ArgsCommitted(_)
		| client_frame::Body::BlobStat(_)
		| client_frame::Body::BlobGet(_)
		| client_frame::Body::BlobPutChunk(_)
		| client_frame::Body::BlobPutCommit(_)
		| client_frame::Body::BlobDelete(_)
		| client_frame::Body::Retire(_)
		| client_frame::Body::Admission(_)
		| client_frame::Body::Shutdown(_)
		| client_frame::Body::RegisterPresence(_)
		| client_frame::Body::ReleasePresence(_)
		| client_frame::Body::WorkspaceUpdateCheck(_)
		| client_frame::Body::EditRepairAnswer(_)
		| client_frame::Body::EvalReset(_)
		| client_frame::Body::AcpBind(_)
		| client_frame::Body::AcpDocumentAnswer(_)
		| client_frame::Body::ApprovalAnswer(_)
		| client_frame::Body::RevokeApprovalGrants(_)
		| client_frame::Body::ReflectionAnswer(_)
		| client_frame::Body::InvokeDevice(_) => ScopeTreatment::Unscoped,
	}
}

/// ADR 0076 S2 drift: every frame the `env.exec` and `env.net` scopes narrow is
/// gated, and no frame that the mapping sends to those capabilities is
/// `Unscoped`. The exhaustive `scope_treatment` fails this build for an
/// unclassified frame.
#[test]
fn scope_gates_cover_every_env_exec_and_env_net_frame() {
	let frames = [
		("OpenSession", client_frame::Body::OpenSession(Default::default())),
		("Exec", client_frame::Body::Exec(Default::default())),
		("StartProcess", client_frame::Body::StartProcess(Default::default())),
		("HttpRequest", client_frame::Body::HttpRequest(Default::default())),
		("RestartProcess", client_frame::Body::RestartProcess(Default::default())),
		("SendInput", client_frame::Body::SendInput(Default::default())),
		("CloseSession", client_frame::Body::CloseSession(Default::default())),
		("Stdin", client_frame::Body::Stdin(Default::default())),
		("Signal", client_frame::Body::Signal(Default::default())),
		("Resize", client_frame::Body::Resize(Default::default())),
		("ListProcesses", client_frame::Body::ListProcesses(Default::default())),
		("AttachOutput", client_frame::Body::AttachOutput(Default::default())),
		("SignalProcess", client_frame::Body::SignalProcess(Default::default())),
		("StopProcess", client_frame::Body::StopProcess(Default::default())),
		("GetProcess", client_frame::Body::GetProcess(Default::default())),
	];
	let mut gated = Vec::new();
	for (name, body) in &frames {
		let treatment = scope_treatment(body);
		let reaches_scope = crate::server::forward::frame_data_operation(body)
			.is_some_and(|(_, capability)| matches!(capability, "env.exec" | "env.net"));
		assert!(
			!reaches_scope || treatment != ScopeTreatment::Unscoped,
			"{name} reaches env.exec or env.net without a scope treatment"
		);
		if matches!(treatment, ScopeTreatment::Gated(_)) {
			gated.push(*name);
		}
	}
	assert_eq!(gated, [
		"OpenSession",
		"Exec",
		"StartProcess",
		"HttpRequest",
		"RestartProcess",
		"SendInput"
	]);
}
