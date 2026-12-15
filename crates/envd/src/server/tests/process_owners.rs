// ADR 0076 S2b, council section 4: the owner view over the wire. Included into
// server::tests after scope_gates.rs, so its imports and helpers apply here.
//
// Alpha, beta and gamma are extension connections. Alpha and beta hold
// env.process on a trusted-tier host, the tier the worker profile lets reach
// the process surface; gamma holds no env.process grant. The trusted connection
// is the daemon's own. All share one process table on one server, as the
// daemon's connections do.

/// Alpha, beta and gamma (extension connections) and the trusted connection, on
/// one server.
struct ProcessPair {
	alpha:   Frames,
	beta:    Frames,
	gamma:   Frames,
	trusted: Frames,
	exec:    ExecHost,
	cwd_uri: String,
	_root:   tempfile::TempDir,
	_state:  tempfile::TempDir,
}

/// Connects three extension hosts at 'tier' and one trusted connection. Alpha
/// and beta hold env.exec and env.process; gamma holds env.exec only.
async fn process_pair_server(tier: &str) -> ProcessPair {
	let capabilities = ["env.exec", "env.process"];
	let (server, exec, root, state) =
		test_server_with_scopes(&capabilities, false, HostKey::new("workspace", "trusted", "setup"))
			.await;
	let mut extensions = Vec::new();
	for (name, granted) in [
		("alpha", &["env.exec", "env.process"][..]),
		("beta", &["env.exec", "env.process"][..]),
		("gamma", &["env.exec"][..]),
	] {
		let host = HostKey::new("workspace", tier, name);
		let grants = Grants::supported(granted.iter().copied());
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
		let policy = ConnectionPolicy::extension(host, grants.iter())
			.with_scopes(omp_ext::scope::ScopeGrants::default());
		extensions.push(connect_test_frames(Arc::clone(&server), &capabilities, policy).await);
	}
	let gamma = extensions.pop().expect("gamma connection");
	let beta = extensions.pop().expect("beta connection");
	let alpha = extensions.pop().expect("alpha connection");
	let trusted = connect_test_frames(
		server,
		&capabilities,
		ConnectionPolicy::external(None).with_scopes(omp_ext::scope::ScopeGrants::default()),
	)
	.await;
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("workspace URI")
		.to_string();
	ProcessPair { alpha, beta, gamma, trusted, exec, cwd_uri, _root: root, _state: state }
}

/// Starts 'name' on the exec host as the owner's process, as the owner's own
/// extension connection would, and returns its generation.
async fn start_as(pair: &ProcessPair, name: &str, owner: &str) -> u64 {
	let owner = format!("extension:workspace:trusted:{owner}");
	pair
		.exec
		.start_process(
			named_start(name, "sleep 30", &pair.cwd_uri),
			Some(omp_core::Str::from(owner.as_str())),
		)
		.await
		.expect("owner's process")
		.generation
}

/// The error code and message of a refused frame; panics naming 'what' when the
/// frame was not refused.
fn refused_as(frame: &pb::ServerFrame, what: &str) -> (i32, String) {
	let Some(server_frame::Body::Error(error)) = &frame.body else {
		panic!("{what} was not refused: {frame:?}");
	};
	(error.code, error.message.clone())
}

/// One named-process control frame for each control the owner view governs,
/// naming 'name' at 'generation'.
fn control_frames(name: &str, generation: u64) -> Vec<(u64, &'static str, client_frame::Body)> {
	vec![
		(
			2,
			"get",
			client_frame::Body::GetProcess(env_pb::GetProcess {
				name: name.to_owned(),
				generation,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			}),
		),
		(
			3,
			"attach",
			client_frame::Body::AttachOutput(env_pb::AttachOutput {
				name: name.to_owned(),
				generation,
				max_bytes: 1024,
				..Default::default()
			}),
		),
		(
			4,
			"signal",
			client_frame::Body::SignalProcess(env_pb::SignalProcess {
				name: name.to_owned(),
				signal: "TERM".to_owned(),
				generation,
				..Default::default()
			}),
		),
		(
			5,
			"stop",
			client_frame::Body::StopProcess(env_pb::StopProcess {
				name: name.to_owned(),
				generation,
				..Default::default()
			}),
		),
		(
			6,
			"restart",
			client_frame::Body::RestartProcess(env_pb::RestartProcess {
				name: name.to_owned(),
				generation,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			}),
		),
		(
			7,
			"input",
			client_frame::Body::SendInput(env_pb::SendInput {
				name: name.to_owned(),
				input: Some(env_pb::send_input::Input::Data(Bytes::from_static(b"x"))),
				generation,
				..Default::default()
			}),
		),
	]
}

/// ADR 0076 S2b: an extension lists only its own processes; the trusted
/// connection lists both.
#[tokio::test]
async fn process_list_shows_an_extension_only_its_own_processes() {
	let pair = process_pair_server("trusted").await;
	start_as(&pair, "alpha-proc", "alpha").await;
	start_as(&pair, "beta-proc", "beta").await;
	assert_eq!(listed_names(&pair.alpha, 1, true).await, ["alpha-proc"]);
	assert_eq!(listed_names(&pair.beta, 1, true).await, ["beta-proc"]);
	let trusted = listed_names(&pair.trusted, 1, false).await;
	assert!(trusted.iter().any(|name| name == "alpha-proc"), "{trusted:?}");
	assert!(trusted.iter().any(|name| name == "beta-proc"), "{trusted:?}");
}

/// ADR 0076 S2b: get, attach, signal, stop, restart and input against another
/// owner's process are `NotFound`, and the owner still reaches its own process.
#[tokio::test]
async fn process_get_attach_signal_stop_restart_and_input_refuse_another_owner_as_not_found() {
	let pair = process_pair_server("trusted").await;
	let generation = start_as(&pair, "guarded", "alpha").await;
	for (request_id, what, body) in control_frames("guarded", generation) {
		let (reply, _) = call_owned(&pair.beta, request_id, body).await;
		let (code, message) = refused_as(&reply, what);
		assert_eq!(code, pb::ProtocolErrorCode::NotFound as i32, "{what}: {message}");
	}
	let (reply, _) = call_owned(
		&pair.alpha,
		1,
		client_frame::Body::GetProcess(env_pb::GetProcess {
			name: "guarded".to_owned(),
			generation,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		}),
	)
	.await;
	assert!(matches!(reply.body, Some(server_frame::Body::ProcessInfo(_))), "{reply:?}");
}

/// ADR 0076 S2b: a start under a name another owner holds is refused without a
/// takeover; the holder keeps its process, and a start under a free name works.
#[tokio::test]
async fn beta_start_under_a_name_alpha_holds_is_refused_without_takeover() {
	let pair = process_pair_server("trusted").await;
	let generation = start_as(&pair, "guarded", "alpha").await;
	let (reply, _) = call_owned(
		&pair.beta,
		2,
		client_frame::Body::StartProcess(named_start("guarded", "printf takeover", &pair.cwd_uri)),
	)
	.await;
	let (code, message) = refused_as(&reply, "beta's start under alpha's name");
	assert_eq!(code, pb::ProtocolErrorCode::AlreadyExists as i32, "{message}");
	let (reply, _) = call_owned(
		&pair.alpha,
		2,
		client_frame::Body::GetProcess(env_pb::GetProcess {
			name: "guarded".to_owned(),
			generation,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		}),
	)
	.await;
	assert!(matches!(reply.body, Some(server_frame::Body::ProcessInfo(_))), "{reply:?}");
	let (reply, _) = call_owned(
		&pair.beta,
		3,
		client_frame::Body::StartProcess(named_start("beta-own", "sleep 30", &pair.cwd_uri)),
	)
	.await;
	assert!(matches!(reply.body, Some(server_frame::Body::ProcessStarted(_))), "{reply:?}");
}

/// ADR 0076 S2b: the trusted connection keeps the table-wide view and controls
/// both owners' processes.
#[tokio::test]
async fn trusted_connection_controls_both_owners_processes() {
	let pair = process_pair_server("trusted").await;
	let alpha_generation = start_as(&pair, "alpha-proc", "alpha").await;
	let beta_generation = start_as(&pair, "beta-proc", "beta").await;
	let (reply, _) = call(
		&pair.trusted,
		1,
		client_frame::Body::GetProcess(env_pb::GetProcess {
			name: "alpha-proc".to_owned(),
			generation: alpha_generation,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		}),
	)
	.await;
	assert!(matches!(reply.body, Some(server_frame::Body::ProcessInfo(_))), "{reply:?}");
	let (reply, _) = call(
		&pair.trusted,
		2,
		client_frame::Body::StopProcess(env_pb::StopProcess {
			name: "beta-proc".to_owned(),
			generation: beta_generation,
			..Default::default()
		}),
	)
	.await;
	assert!(!matches!(reply.body, Some(server_frame::Body::Error(_))), "{reply:?}");
}

/// ADR 0076 S2b: an extension whose manifest does not grant env.process is
/// refused at the gate, before the owner view applies.
#[tokio::test]
async fn extension_without_the_env_process_grant_is_refused_at_the_gate() {
	let pair = process_pair_server("trusted").await;
	let (reply, _) = call_owned(
		&pair.gamma,
		1,
		client_frame::Body::ListProcesses(env_pb::ListProcesses::default()),
	)
	.await;
	let (code, message) = refused_as(&reply, "gamma's list");
	assert_eq!(code, pb::ProtocolErrorCode::PermissionDenied as i32, "{message}");
	assert!(message.contains("env.process"), "{message}");
}
