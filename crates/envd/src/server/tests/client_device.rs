/// ADR 0081 piece 1 and piece 2: the `InvokeDevice` frame, run over the wire
/// against an embedded Environment whose `exec_buildbuddy` root is a native
/// test double. The double declares what the BuildBuddy `exec` parent declares
/// for every leaf (`extensions/buildbuddy/src/omp_buildbuddy/devices.py`): one
/// fetch with credentials, on the host. It counts the calls that reach it, so a
/// test can tell a call that ran from one that was asked for or refused.
mod client_device {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use super::*;

	/// What one `InvokeDevice` call met first.
	enum Met {
		/// It settled without asking anything.
		Ran(Result<pb::DeviceResult, omp_env::ClientError>),
		/// It asked first, and the call waits for the answer.
		Asked {
			request_id: u64,
			query:      Box<pb::ApprovalQuery>,
			call:       JoinHandle<Result<pb::DeviceResult, omp_env::ClientError>>,
		},
	}

	/// A native `exec` device that counts its calls and answers each with an
	/// operation identity, as `exec_buildbuddy/start` does.
	struct ExecDouble {
		spec:  omp_tool::ToolSpec,
		calls: Arc<AtomicUsize>,
	}

	impl omp_tool::Tool for ExecDouble {
		type Fault = serde_json::Value;
		type Params = serde_json::Value;
		type Payload = serde_json::Value;
		type Update = serde_json::Value;

		fn spec(&self) -> &omp_tool::ToolSpec {
			&self.spec
		}

		fn call<'c>(
			&'c self,
			_params: IncomingParams<'c>,
		) -> impl futures::Stream<
			Item = omp_tool::Ev<serde_json::Value, serde_json::Value, serde_json::Value>,
		> + Send
		+ 'c {
			self.calls.fetch_add(1, Ordering::SeqCst);
			futures::stream::once(async {
				omp_tool::Ev::Done(ToolTerminal::Done {
					result:  Ok(serde_json::json!({"operation": "op-1"})),
					useless: false,
				})
			})
		}

		fn prompt(
			&self,
			view: Result<&serde_json::Value, &serde_json::Value>,
			_caps: &omp_tool::PromptCaps,
		) -> Vec<omp_tool::Part> {
			match view {
				Ok(value) => vec![omp_tool::Part::Text { text: Str::from(value.to_string()) }],
				Err(_) => Vec::new(),
			}
		}
	}

	/// The `exec_buildbuddy` root as the BuildBuddy parent declares it: one
	/// fetch with credentials for every leaf, run on the host.
	fn exec_spec() -> omp_tool::ToolSpec {
		omp_tool::ToolSpec {
			name:            sf!("exec_buildbuddy"),
			rev:             omp_tool::Rev { family: sf!("buildbuddy"), n: 1 },
			description:     sf!("exec_buildbuddy test double"),
			schema:          Bytes::from_static(br#"{"type":"object"}"#),
			constraint:      omp_tool::Constraint::None,
			effects:         Effects {
				fetch: Some(omp_tool::FetchEffects { credentials: true }),
				..Effects::empty()
			},
			confinement:     Confinement::Host,
			projection_code: [3; 32],
		}
	}

	fn claims() -> omp_tool::Claims {
		omp_tool::Claims {
			precedence: omp_tool::Precedence::DEFAULT,
			claimant:   sf!("omp/test"),
			replaces:   None,
		}
	}

	/// An embedded Environment whose `exec_buildbuddy` root is the native
	/// double, under the approval `mode` (`sv_tools_approval_mode`). Returns
	/// the call counter.
	async fn exec_daemon(
		mode: &str,
	) -> (Arc<EnvServer>, Arc<AtomicUsize>, tempfile::TempDir, tempfile::TempDir) {
		let calls = Arc::new(AtomicUsize::new(0));
		let mut registry = Registry::new();
		registry
			.register(
				ExecDouble { spec: exec_spec(), calls: Arc::clone(&calls) },
				omp_tool::Presentation::Device,
				claims(),
			)
			.expect("register the exec double");
		let mode = format!("sv_tools_approval_mode {mode}");
		let (server, root, state) = configured_probe_daemon(registry, &[mode.as_str()]).await;
		(server, calls, root, state)
	}

	/// A client that advertises the approval relay, so each prompt a call needs
	/// reaches it as an `ApprovalQuery` on that call's own request.
	async fn relay_client(server: &Arc<EnvServer>) -> (EnvClient, JoinHandle<()>) {
		let (client, transport) = EnvClient::in_process(64);
		client.set_admitter(AllowAdmission);
		let host = Arc::clone(server);
		let serving = tokio::spawn(async move { host.serve_in_process(transport).await });
		client
			.hello(pb::ClientHello {
				client: "client-device".to_owned(),
				schema_rev: omp_proto::SCHEMA_REV,
				capabilities: vec![omp_env::APPROVAL_RELAY_CAPABILITY.to_owned()],
				..pb::ClientHello::default()
			})
			.await
			.expect("relay hello");
		(client, serving)
	}

	fn invoke(id: &str, path: &str, rev: &str, args: &'static [u8]) -> pb::InvokeDevice {
		pb::InvokeDevice {
			invocation_id: id.to_owned(),
			path: path.to_owned(),
			rev: rev.to_owned(),
			deadline_ms: 0,
			args: Bytes::from_static(args),
			..pb::InvokeDevice::default()
		}
	}

	fn decision(approved: bool) -> pb::ApprovalDecision {
		pb::ApprovalDecision {
			approved,
			scope: "once".to_owned(),
			source: "user".to_owned(),
			..pb::ApprovalDecision::default()
		}
	}

	/// The leaf's JSON value. A native tool's result is its prompt text, so the
	/// frame carries that text as a JSON string and the value is one level
	/// down.
	fn json_of(result: &pb::DeviceResult) -> serde_json::Value {
		let text: String = serde_json::from_slice(&result.result_json).expect("JSON string result");
		serde_json::from_str(&text).expect("the leaf's JSON value")
	}

	/// Sends `request` and reports whether the call asked first or settled
	/// without asking.
	async fn call_and_watch(client: &EnvClient, request: pb::InvokeDevice) -> Met {
		let queries = client.approval_queries();
		let caller = client.clone();
		let mut call = tokio::spawn(async move { caller.invoke_device(request).await });
		let first = time::timeout(RELAY_WAIT, async {
			tokio::select! {
				event = queries.recv_async() => Ok(event.expect("approval queue")),
				settled = &mut call => Err(settled.expect("device call task")),
			}
		})
		.await
		.expect("the device call neither asked nor settled");
		match first {
			Ok(omp_env::ApprovalQueryEvent::Requested { request_id, query }) => {
				Met::Asked { request_id, query: Box::new(query), call }
			},
			Ok(withdrawn) => panic!("unexpected withdrawal: {withdrawn:?}"),
			Err(settled) => Met::Ran(settled),
		}
	}

	/// ADR 0081, second review, "A paid call is allowed by default". The `exec`
	/// parent declares one fetch with credentials for every leaf, and `write`
	/// admits every tier up to `write`, so the tier alone lets
	/// `exec_buildbuddy/start` through. `exec_buildbuddy/start` starts remote
	/// execution the operator pays for: it must ask first, and it must ask for
	/// the leaf's own path, so a grant for a sibling cannot cover it. Refused,
	/// it never reaches the leaf; approved, it runs once.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn exec_start_asks_before_it_runs_under_write() {
		let (server, calls, _root, _state) = exec_daemon("write").await;
		let (client, serving) = relay_client(&server).await;

		let Met::Asked { request_id, query, call } = call_and_watch(
			&client,
			invoke("start-refused", "exec_buildbuddy/start", "buildbuddy.1", b"{}"),
		)
		.await
		else {
			panic!(
				"`exec_buildbuddy/start` ran under `write` without asking: no approval query for the \
				 leaf or its named host ({} call(s) reached the leaf)",
				calls.load(Ordering::SeqCst)
			);
		};
		assert!(
			query
				.reasons
				.iter()
				.any(|reason| reason.subject.ends_with("exec_buildbuddy/start")),
			"the query does not name the leaf, so a grant for a sibling could cover it: {:?}",
			query
				.reasons
				.iter()
				.map(|reason| reason.subject.as_str())
				.collect::<Vec<_>>()
		);
		client
			.answer_approval(request_id, query.query_id, decision(false))
			.await
			.expect("refuse the query");
		let refused = format!("{:?}", call.await.expect("device call task"));
		assert!(refused.contains("denied by approval policy"), "{refused}");
		assert_eq!(
			calls.load(Ordering::SeqCst),
			0,
			"a refused `exec_buildbuddy/start` reached the leaf"
		);

		let Met::Asked { request_id, query, call } = call_and_watch(
			&client,
			invoke("start-approved", "exec_buildbuddy/start", "buildbuddy.1", b"{}"),
		)
		.await
		else {
			panic!("`exec_buildbuddy/start` ran without asking after a refusal");
		};
		client
			.answer_approval(request_id, query.query_id, decision(true))
			.await
			.expect("approve the query");
		let result = call
			.await
			.expect("device call task")
			.expect("an approved `exec_buildbuddy/start` runs");
		assert_eq!(json_of(&result), serde_json::json!({"operation": "op-1"}));
		assert_eq!(
			calls.load(Ordering::SeqCst),
			1,
			"an approved `exec_buildbuddy/start` did not run once"
		);
		drop(client);
		serving.abort();
	}

	/// The named-host check: under `always-ask` a fetching leaf asks for the
	/// hosts it reaches, and a refusal keeps it from the leaf. Under `write`
	/// the same call asks for nothing, because admission allows it before the
	/// named-host requirements are built. Both are pinned here.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn under_always_ask_the_named_fetch_asks_before_it_runs() {
		let (server, calls, _root, _state) = exec_daemon("always-ask").await;
		let (client, serving) = relay_client(&server).await;
		let Met::Asked { request_id, query, call } = call_and_watch(
			&client,
			invoke("fetch-asks", "exec_buildbuddy/describe", "buildbuddy.1", b"{}"),
		)
		.await
		else {
			panic!("`exec_buildbuddy/describe` ran under `always-ask` without asking its host");
		};
		assert!(
			query.reasons.iter().all(|reason| reason.kind == "network"),
			"a fetch under `always-ask` asks only for its network: {:?}",
			query.reasons
		);
		client
			.answer_approval(request_id, query.query_id, decision(false))
			.await
			.expect("refuse the query");
		let refused = format!("{:?}", call.await.expect("device call task"));
		assert!(refused.contains("denied by approval policy"), "{refused}");
		assert_eq!(calls.load(Ordering::SeqCst), 0);
		drop(client);
		serving.abort();
	}

	/// The other leaves the driver calls keep the mode's answer: under `write`,
	/// `describe`, `poll`, `get_log` and `cancel` run through the frame without
	/// asking, and each reaches the leaf once.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn the_other_exec_leaves_run_unasked_under_write() {
		let (server, calls, _root, _state) = exec_daemon("write").await;
		let (client, serving) = relay_client(&server).await;
		for (done, leaf) in [
			"exec_buildbuddy/describe",
			"exec_buildbuddy/poll",
			"exec_buildbuddy/get_log",
			"exec_buildbuddy/cancel",
		]
		.into_iter()
		.enumerate()
		{
			let request =
				invoke(&format!("leaf-{done}"), leaf, "buildbuddy.1", br#"{"operation":"op-1"}"#);
			let Met::Ran(result) = call_and_watch(&client, request).await else {
				panic!("`{leaf}` asked under `write`");
			};
			let result = result.unwrap_or_else(|error| panic!("`{leaf}` was refused: {error:?}"));
			assert_eq!(json_of(&result), serde_json::json!({"operation": "op-1"}), "{leaf}");
			assert_eq!(calls.load(Ordering::SeqCst), done + 1, "`{leaf}` did not reach the leaf once");
		}
		drop(client);
		serving.abort();
	}

	/// The frame's `rev` changes nothing: the leaf runs at the revision the
	/// registry resolved, whatever the client sent, and never answers
	/// differently for it.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn the_frame_rev_changes_nothing() {
		let (server, calls, _root, _state) = exec_daemon("write").await;
		let (client, serving) = relay_client(&server).await;
		for (done, rev) in ["", "test.1", "buildbuddy.1", "nonsense.99"]
			.into_iter()
			.enumerate()
		{
			let request = invoke(&format!("rev-{done}"), "exec_buildbuddy/describe", rev, b"{}");
			let Met::Ran(result) = call_and_watch(&client, request).await else {
				panic!("`exec_buildbuddy/describe` at rev {rev:?} asked under `write`");
			};
			let result = result.unwrap_or_else(|error| panic!("rev {rev:?} was refused: {error:?}"));
			assert_eq!(json_of(&result), serde_json::json!({"operation": "op-1"}), "rev {rev:?}");
			assert_eq!(calls.load(Ordering::SeqCst), done + 1, "rev {rev:?} did not reach the leaf");
		}
		drop(client);
		serving.abort();
	}

	/// The refusal order ADR 0081 records: a leaf the remote environment owns is
	/// judged and asked for first, and refused only after it was approved
	/// (`DynHost::call_from`, the `ToolRoute::Remote` arm). A refused prompt is
	/// admission's refusal and never reaches the route.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn a_remote_exec_leaf_is_refused_after_it_was_asked_for() {
		let mut registry = Registry::new();
		registry
			.declare_remote(
				exec_spec(),
				omp_tool::Presentation::Device,
				claims(),
				omp_tool::ExecutionMode::Parallel,
			)
			.expect("declare the remote exec double");
		let (server, _root, _state) =
			configured_probe_daemon(registry, &["sv_tools_approval_mode always-ask"]).await;
		let (client, serving) = relay_client(&server).await;

		let Met::Asked { request_id, query, call } = call_and_watch(
			&client,
			invoke("remote-refused", "exec_buildbuddy/describe", "buildbuddy.1", b"{}"),
		)
		.await
		else {
			panic!("a remote `exec_buildbuddy/describe` settled under `always-ask` before it asked");
		};
		client
			.answer_approval(request_id, query.query_id, decision(false))
			.await
			.expect("refuse the query");
		let refused = format!("{:?}", call.await.expect("device call task"));
		assert!(
			refused.contains("denied by approval policy") && !refused.contains("remote environment"),
			"{refused}"
		);

		let Met::Asked { request_id, query, call } = call_and_watch(
			&client,
			invoke("remote-approved", "exec_buildbuddy/describe", "buildbuddy.1", b"{}"),
		)
		.await
		else {
			panic!("a remote `exec_buildbuddy/describe` settled under `always-ask` before it asked");
		};
		client
			.answer_approval(request_id, query.query_id, decision(true))
			.await
			.expect("approve the query");
		let refused = format!("{:?}", call.await.expect("device call task"));
		assert!(refused.contains("owned by the remote environment host"), "{refused}");
		drop(client);
		serving.abort();
	}

	/// The client reaches the delegate roots only. The retired shared `exec`
	/// root and roots that name no delegate are refused before their path is
	/// looked up, so nothing under them runs (ADR 0081, owner decision
	/// 2026-12-10).
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn a_root_that_is_not_a_delegate_root_is_refused_before_lookup() {
		let (server, calls, _root, _state) = exec_daemon("write").await;
		let (client, serving) = relay_client(&server).await;
		for path in ["exec/describe", "exec_/describe", "ci_host/status"] {
			let request =
				invoke(&format!("refused-{}", path.replace('/', "-")), path, "buildbuddy.1", b"{}");
			let refused = format!("{:?}", client.invoke_device(request).await);
			assert!(
				refused.contains("the device root is not invocable by a client"),
				"{path}: {refused}"
			);
		}
		assert_eq!(calls.load(Ordering::SeqCst), 0, "a refused root reached a leaf");
		drop(client);
		serving.abort();
	}

	/// Owner decision 2026-12-11 (ADR 0058 C1 P1-5, option A): `InvokeTool`
	/// refuses a list-only entry as the Eval bridge does, and a roster tool
	/// beside it still runs. The list-only entry is the real `config` device.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn invoke_tool_refuses_a_list_only_device_and_runs_a_roster_tool() {
		let roster_calls = Arc::new(AtomicUsize::new(0));
		let mut registry = Registry::new();
		registry
			.register(
				omp_tools::config_device::tool(Arc::new(omp_con::Ctx::new()), |text: &str| {
					text.to_owned()
				}),
				omp_tool::Presentation::Device,
				omp_tool::Claims {
					precedence: omp_tool::Precedence::ENHANCEMENT,
					claimant:   sf!("omp/core"),
					replaces:   None,
				},
			)
			.expect("register the config device");
		registry
			.register(
				ExecDouble {
					spec:  omp_tool::ToolSpec {
						name: sf!("roster_probe"),
						effects: Effects::empty(),
						..exec_spec()
					},
					calls: Arc::clone(&roster_calls),
				},
				omp_tool::Presentation::Slot,
				claims(),
			)
			.expect("register the roster double");
		let (server, _root, _state) = configured_probe_daemon(registry, &[]).await;
		let (client, serving) =
			scoped_probe_client(&server, pb::ApprovalMode::Yolo, AllowAdmission).await;

		let config_rev = server
			.registry()
			.live_identity("config")
			.map(|(_, rev)| rev.to_string())
			.expect("the config device is registered");
		let refused: Result<Option<omp_env::InvocationEvent>, omp_env::ClientError> = async {
			let mut invocation = client
				.invoke(pb::InvokeTool {
					invocation_id: "config-invoke-refused".to_owned(),
					name: "config".to_owned(),
					rev: config_rev,
					..pb::InvokeTool::default()
				})
				.await?;
			invocation.next_event().await
		}
		.await;
		let Err(omp_env::ClientError::Protocol(error)) = refused else {
			panic!("a list-only device invoked through InvokeTool was not refused: {refused:?}");
		};
		assert_eq!(error.code, pb::ProtocolErrorCode::PermissionDenied as i32, "{}", error.message);
		assert!(error.message.contains("list-only"), "unexpected device refusal: {}", error.message);

		invoke_probe(&client, &server, "roster_probe", "roster-invoke", serde_json::json!({}), None)
			.await
			.expect("the roster tool still runs through InvokeTool");
		assert_eq!(roster_calls.load(Ordering::SeqCst), 1, "the roster tool did not run");
		drop(client);
		serving.abort();
	}
}
