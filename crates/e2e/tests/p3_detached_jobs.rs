//! P3: detached work has one durable DOM identity and one runtime kill
//! boundary.

use std::{sync::Arc, time::Duration};

use async_stream::stream;
use bytes::Bytes;
use omp_agent::{
	CancelTree, DispatchOptions, DispatchPolicy, DispatchRequest, Dispatcher, JobBoard,
	ToolCancellation,
};
use omp_core::Str;
use omp_journal::blob::BlobStore;
use omp_session::{
	ComponentRegistry, Session,
	components::jobs::{self, JobSpec},
};
use omp_tool::{
	Claims, Constraint, Effects, Ev, IncomingParams, Part, Precedence, Presentation, PromptCaps,
	Registry, Rev, Tool, ToolSpec, ToolTerminal,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

struct SlowTool(ToolSpec);

impl SlowTool {
	fn new() -> Self {
		Self(ToolSpec {
			name:            Str::new_static("slow"),
			rev:             Rev { family: Str::new_static("e2e"), n: 1 },
			description:     Str::new_static("detaches after the blocking budget"),
			schema:          Bytes::from_static(br#"{"type":"object","additionalProperties":false}"#),
			constraint:      Constraint::None,
			effects:         Effects::empty(),
			confinement:     omp_tool::Confinement::Host,
			projection_code: [1; 32],
		})
	}
}

impl Tool for SlowTool {
	type Fault = Value;
	type Params = Value;
	type Payload = Value;
	type Update = Value;

	fn spec(&self) -> &ToolSpec {
		&self.0
	}

	fn call<'c>(
		&'c self,
		mut params: IncomingParams<'c>,
	) -> impl futures::Stream<Item = Ev<Value, Value, Value>> + Send + 'c {
		stream! {
			let _ = params.committed().await;
			tokio::time::sleep(Duration::from_secs(1)).await;
			yield Ev::Done(ToolTerminal::Done { result: Ok(serde_json::json!({"done": true})), useless: false });
		}
	}

	fn prompt(&self, _view: Result<&Value, &Value>, _caps: &PromptCaps) -> Vec<Part> {
		Vec::new()
	}
}

fn registry() -> Arc<Registry> {
	let mut registry = Registry::new();
	registry
		.register(SlowTool::new(), Presentation::Slot, Claims {
			precedence: Precedence::CORE,
			claimant:   Str::new_static("omp-e2e"),
			replaces:   None,
		})
		.expect("slow tool registers");
	Arc::new(registry)
}

#[tokio::test]
async fn p3_dispatcher_detaches_work_after_the_central_blocking_limit() {
	let temp = tempfile::tempdir().expect("P3 scratch");
	let tools = registry();
	let identity = tools.resolved_identity("slow").expect("identity");
	let policy =
		DispatchPolicy::new(BlobStore::open(temp.path().join("blobs")).expect("blob store"))
			.with_limits(64 * 1024, 512, Duration::from_millis(10));
	let dispatcher = Dispatcher::new(Arc::clone(&tools), policy);
	let path = temp.path().join("detached.oms");
	let mut session = Session::create(&path, ComponentRegistry::standard()).expect("session");
	session.begin_turn().expect("turn");
	session.user("detach", Vec::new()).expect("user");
	let args = serde_json::value::to_raw_value(&serde_json::json!({})).expect("args");
	let call = session
		.call("slow", 1, "slow-1", None, Some(args.clone()), None)
		.expect("call");
	let report = dispatcher
		.dispatch(&mut session, DispatchRequest {
			identity,
			call_id: Str::new_static("slow-1"),
			call,
			args,
			options: DispatchOptions { notrunc: false },
			cancellation: ToolCancellation::Background(
				CancelTree::new().begin_turn().background_tool(),
			),
		})
		.await
		.expect("dispatch");
	let detached = report.detached.expect("detached job reference");
	assert!(!detached.id.is_empty());
	let job = session
		.dom()
		.select("meta jobs job")
		.expect("selector")
		.next()
		.expect("detached result projects into meta jobs");
	assert_eq!(
		session
			.dom()
			.get(job)
			.and_then(|node| node.prop(&omp_dom::PropKey::from(omp_dom::PropId::Id)))
			.and_then(omp_dom::Value::as_str),
		Some(detached.id.as_str()),
	);
	let journal = std::fs::read_to_string(path).expect("journal");
	assert!(journal.contains("event: tool.result@1"));
	assert!(journal.contains("\"kind\":\"detached\""));
}

#[tokio::test]
async fn p3_job_board_rebuilds_from_meta_jobs_and_rewind_terminates_runtime() {
	let temp = tempfile::tempdir().expect("P3 scratch");
	let mut session = Session::create(temp.path().join("jobs.oms"), ComponentRegistry::standard())
		.expect("session");
	let before = session.head().expect("genesis");
	let txn = jobs::insert(session.dom(), before, JobSpec {
		id:      Str::new_static("job-1"),
		kind:    Str::new_static("tool"),
		owner:   Str::new_static("Main"),
		started: Str::new_static("1"),
		agent:   None,
		lease:   None,
	})
	.expect("jobs root");
	session.patch(txn).expect("insert job");
	let handle = session
		.dom()
		.select("jobs job[id=job-1]")
		.expect("selector")
		.next()
		.expect("job element");
	let cancel = CancellationToken::new();
	let board = JobBoard::new();
	assert!(board.attach(session.dom(), handle, cancel.clone()));
	assert_eq!(board.list().len(), 1);
	let work = session.rewind(before).expect("rewind");
	board.apply_lifecycle(&session, &work).await;
	assert!(cancel.is_cancelled());
	assert!(board.list().is_empty());
}

/// O5 uses the production environment executor, not a fake shell run. The
/// dispatcher sends its blocking limit to envd as the invocation deadline.
#[cfg(unix)]
mod foreground {
	use omp_agent::{Kernel, StaticPrompt};
	use omp_driver::headless::kernel::EnvToolExecutor;
	use omp_e2e::support::{EnvHarness, Scratch, ScriptedInference};
	use omp_tool::JobOwner;

	use super::*;

	async fn detached_owner(timeout: Option<f64>) -> JobOwner {
		let scratch = Scratch::new().expect("foreground scratch");
		let environment = EnvHarness::spawn(&scratch, Registry::new())
			.await
			.expect("production environment");
		let spec = environment
			.registry()
			.live_spec("bash")
			.expect("bash registered")
			.clone();
		let mut registry = Registry::new();
		registry
			.declare_remote(
				spec,
				Presentation::Slot,
				Claims {
					precedence: Precedence::CORE,
					claimant:   Str::new_static("omp-e2e"),
					replaces:   None,
				},
				omp_tool::ExecutionMode::Parallel,
			)
			.expect("remote bash declaration");
		let registry = Arc::new(registry);
		let policy =
			DispatchPolicy::new(BlobStore::open(scratch.root().join("blobs")).expect("blob store"));
		assert_eq!(policy.blocking_limit, Duration::from_secs(30));
		let (inference, _) = ScriptedInference::new([]);
		let kernel = Kernel::new(
			inference,
			Arc::clone(&registry),
			policy.clone(),
			StaticPrompt(Str::default()),
		);
		let dispatcher = Dispatcher::new(Arc::clone(&registry), policy).with_external_executor(
			Arc::new(EnvToolExecutor::new(environment.client_clone(), kernel.approval_route())),
		);
		let mut session =
			Session::create(scratch.root().join("foreground.oms"), ComponentRegistry::standard())
				.expect("session");
		session.begin_turn().expect("turn");
		session.user("foreground job", Vec::new()).expect("user");
		let mut arguments = serde_json::json!({
			"i": "Checking foreground job ownership",
			"command": "printf 'foreground-ready\n'; while [ ! -e release ]; do sleep 0.01; done; printf 'foreground-live\n'; sleep 90",
			"async": false
		});
		if let Some(timeout) = timeout {
			arguments["timeout"] = serde_json::json!(timeout);
		}
		let args = serde_json::value::to_raw_value(&arguments).expect("args");
		let identity = registry.resolved_identity("bash").expect("bash identity");
		let call = session
			.call("bash", 2, "foreground", None, Some(args.clone()), None)
			.expect("call");
		let tree = CancelTree::new();
		let report = tokio::time::timeout(
			Duration::from_secs(40),
			dispatcher.dispatch(&mut session, DispatchRequest {
				identity,
				call_id: Str::new_static("foreground"),
				call,
				args,
				options: DispatchOptions { notrunc: false },
				cancellation: ToolCancellation::Background(tree.begin_turn().background_tool()),
			}),
		)
		.await
		.expect("dispatch stays bounded")
		.expect("foreground dispatch");
		let detached = report.detached.expect("foreground call detaches");
		if let JobOwner::NamedProcess { name, generation } = &detached.owner {
			assert!(!name.is_empty());
			assert!(*generation > 0);
			let mut tail = environment
				.client()
				.tail_output(omp_env::TailOutput {
					name:          name.clone(),
					generation:    *generation,
					history_bytes: 8192,
				})
				.await
				.expect("named owner can be tailed");
			// Foreground bytes were streamed to the card before promotion. The
			// named process starts its log at promotion; prove its future bytes.
			std::fs::write(scratch.project().join("release"), "").expect("release promoted job");
			tokio::time::timeout(Duration::from_secs(5), async {
				let mut output = Vec::new();
				loop {
					let event = tail
						.next_event()
						.await
						.expect("tail event")
						.expect("live tail");
					match event {
						omp_env::OutputTailEvent::Output { offset, data } => {
							assert_eq!(offset, output.len() as u64);
							assert!(!data.is_empty());
							output.extend_from_slice(&data);
							if output.len() >= b"foreground-live\n".len() {
								assert_eq!(output, b"foreground-live\n");
								break;
							}
						},
						omp_env::OutputTailEvent::State(state) => {
							assert_eq!(
								state.process.expect("process").state,
								omp_env::frame::ProcessState::Running as i32
							);
						},
						other => panic!("unexpected pre-release history: {other:?}"),
					}
				}
			})
			.await
			.expect("promoted process produces live output");
		}
		tree.cancel_session();
		let owner = detached.owner;
		environment
			.shutdown()
			.await
			.expect("stop environment and its processes");
		owner
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn p3_default_foreground_bash_detaches_as_agent_loop_not_a_tailable_process() {
		assert!(matches!(detached_owner(None).await, JobOwner::AgentLoop { .. }));
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn p3_short_foreground_timeout_detaches_a_tailable_named_process() {
		assert!(matches!(detached_owner(Some(3.0)).await, JobOwner::NamedProcess { .. }));
	}
}
