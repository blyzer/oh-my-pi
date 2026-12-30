#![cfg(unix)]

//! P9: a composed kernel's eval bridge parent is bound under the owner its
//! dispatcher later sends (ADR 0006 R3).
//!
//! `compose_kernel` binds the parent under the journal file stem; the
//! dispatcher names the session by a digest of the journal path. Every eval
//! cell asks the bridge for its runtime snapshot under the dispatcher's name,
//! so a cell of a composed kernel fails before it runs a line, with "eval
//! bridge parent session is not bound for this owner". The environment tests
//! bind and look up one invented name, which is how this stayed unseen.
//!
//! Real here: `compose_kernel`, the production dispatcher and project
//! environment, and the eval worker, which is the worker-capable `omp` host
//! Cargo builds for this crate (`install_omp_binary_env` exposes it to the
//! environment's same-binary resolver). Scripted: the inference upstream, a
//! fake provider behind an in-process gateway. The proof lives here and not in
//! `omp-driver`'s tests because no `omp` binary exists beside that test
//! binary.
//!
//! Each test sets process environment (`HOME`, `OMP_*_DIR`); nextest runs
//! every test in its own process, which this relies on.

use std::{env, fmt::Display, fs, path::PathBuf, sync::Arc, time::Duration};

use futures::StreamExt as _;
use omp_agent::{
	ApprovalDecision, ApprovalScope, ApprovalSource, Kernel, KernelEvent, RunControl, TurnInput, Up,
};
use omp_ai::{
	BlockKind, ChatEvent, Completion, ExecutionReceipt, FinishReason, Registry, ToolCall,
	ToolCallId, Usage,
	event::WorkflowResponse,
	layer::{LayerCall, stack::RouteProviderService},
	provider::fake::{FakeProvider, FakeScript},
	receipt::ReasonId,
	registry::RouteUnavailable,
	session::ConversationSessionPlanner,
};
use omp_catalog::{
	ManagementCapabilities, OperationBits, OperationKind,
	snapshot::{Catalog, SnapshotProvenance},
};
use omp_core::{Principal, Str, sf};
use omp_driver::{
	headless::kernel::{ComposedInference, KernelOptions, PromptOverrides, compose_kernel},
	plugin_commands::{approve_launch, plugin_launches},
	prompt_input::resolve_system_inputs,
	workspace_trust::{WorkspaceTrustSource, evaluate_workspace},
};
use omp_e2e::{
	Context as _, Error, Result, error,
	support::{PythonExtension, Scratch, install_omp_binary_env, omp_binary, within},
};
use omp_envd::{
	ActiveContentInputs, AttachOptions, EnvServer, ProjectEnvironment, RegistryBridges,
	exec_settings::{ExecSandboxMode, SV_SANDBOX_MODE},
	exthost::ConvarControlFactory,
	worker::ExtHostConfig,
};
use omp_ext::{
	claude_plugin::{
		ClaudePlugins, InstallScope, InstalledPluginEntry, InstalledPluginsRegistry, REGISTRY_FILE,
	},
	workspace_trust::WorkspaceTrust,
};
use omp_proto::inference::v1::inference_server::InferenceServer;
use omp_serve::inference::InferenceRpc;
use omp_session::Session;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, Server};

const NOT_BOUND: &str = "eval bridge parent session is not bound for this owner";

/// Bound on one scripted turn, which includes starting the eval worker.
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

/// Labels an error whose type does not satisfy `Context`'s bounds.
fn at<E: Display>(what: &'static str) -> impl FnOnce(E) -> Error {
	move |source| error(format!("{what}: {source}"))
}

/// One hermetic workspace: an operator home, data directory, and an empty
/// project, with the process environment pointed at them.
struct Workspace {
	_scratch: Scratch,
	root:     PathBuf,
	home:     PathBuf,
	data:     PathBuf,
	project:  PathBuf,
	session:  PathBuf,
	con:      Arc<omp_con::Ctx>,
}

impl Workspace {
	fn new() -> Result<Self> {
		install_omp_binary_env().context("exposing the worker-capable host")?;
		let scratch = Scratch::new()?;
		let root = scratch
			.root()
			.canonicalize()
			.context("canonical scratch root")?;
		let home = root.join("home");
		let data = root.join("data");
		let project = scratch
			.project()
			.canonicalize()
			.context("canonical project")?;
		fs::create_dir_all(&home).context("home")?;
		fs::create_dir_all(&data).context("data")?;
		// SAFETY: nextest runs each test in its own process, and nothing else in
		// this one reads the environment concurrently.
		unsafe {
			env::set_var("HOME", &home);
			env::set_var("OMP_CONFIG_DIR", home.join(omp_core::dirs::CONFIG_DIR_NAME));
			env::set_var("OMP_DATA_DIR", &data);
			env::set_var("OMP_STATE_DIR", root.join("state"));
			env::set_var("OMP_CACHE_DIR", root.join("cache"));
			for name in ["OMP_PROFILE", "PI_PROFILE", "OMP_CONFIG_FILES"] {
				env::remove_var(name);
			}
		}
		let con = omp_con::Ctx::new();
		SV_SANDBOX_MODE
			.set(&con, ExecSandboxMode::Off)
			.map_err(at("turning the exec sandbox off"))?;
		let session = root.join("sessions/eval-owner.oms");
		Ok(Self { _scratch: scratch, root, home, data, project, session, con: Arc::new(con) })
	}
}

/// An inference gateway served in this process whose one chat route answers
/// from `fake`'s scripts.
struct Gateway {
	channel:    Channel,
	model:      Str,
	fake:       FakeProvider,
	tools:      Arc<omp_tool::Registry>,
	_responses: flume::Receiver<WorkflowResponse>,
	_serving:   JoinHandle<()>,
}

impl Gateway {
	/// Starts a gateway whose registry declares `py_eval`, so the model may call
	/// it.
	///
	/// It declares `read`, `bash` and `task` too: a cell's nested call is held
	/// to the roster the kernel advertises, so the kernel and the gateway must
	/// both know the tool.
	async fn start_with_py_eval(scratch: &std::path::Path) -> Result<Self> {
		let mut registry = omp_tool::Registry::new();
		for spec in [
			omp_tools::eval::py_eval_spec(),
			omp_tools::eval::spec(Str::new_static("Run a Python cell")),
			omp_tools::read::spec(omp_tools::read::ReadPolicy::default()),
			omp_tools::task::spec(),
			omp_tools::shell::spec(&omp_tools::shell::ShellPromptSnapshot {
				sibling_tools:       Arc::from([]),
				platform:            Str::new_static("test"),
				command_prefix:      false,
				embedded_builtins:   true,
				devices:             false,
				interceptor_enabled: false,
				interceptor_rules:   Arc::from([]),
			}),
		] {
			registry
				.declare_remote(
					spec,
					omp_tool::Presentation::Slot,
					omp_tool::Claims {
						precedence: omp_tool::Precedence::CORE,
						claimant:   Str::new_static("omp/core"),
						replaces:   None,
					},
					omp_tool::ExecutionMode::Parallel,
				)
				.map_err(at("declaring a tool for gateway projection"))?;
		}
		Self::start(scratch, Arc::new(registry)).await
	}

	async fn start(scratch: &std::path::Path, tools: Arc<omp_tool::Registry>) -> Result<Self> {
		let mut compiled = Catalog::embedded().compiled().clone();
		for provider in &mut compiled.providers {
			provider.management = ManagementCapabilities {
				operations:        OperationBits::empty(),
				multiple_accounts: false,
				refresh:           false,
				principal_quota:   false,
			};
		}
		let artifacts = Catalog::encode(compiled, SnapshotProvenance { source_digest: [0; 32] })
			.map_err(at("encoding the catalog snapshot"))?;
		let catalog = Arc::new(
			Catalog::decode(&artifacts.postcard).map_err(at("decoding the catalog snapshot"))?,
		);
		let model = catalog
			.models()
			.iter()
			.find(|model| {
				model.routes.len() == 1
					&& model
						.capabilities
						.operations
						.contains_kind(OperationKind::Chat)
					&& model.capabilities.chat.as_ref().is_some_and(|chat| {
						chat
							.tools
							.constraints()
							.is_some_and(|tools| tools.maximum_tools.is_none_or(|maximum| maximum >= 3))
					})
			})
			.context("no single-route chat model supports three tools")?;
		let route_id = model
			.routes
			.first()
			.context("the chat model has a route")?
			.clone();
		let model_key = Str::new(model.key.as_str());
		let route = catalog.route(&route_id).context("the chat route")?;
		let fake = FakeProvider::new(route.provider.clone(), route_id.clone());
		let service = {
			let fake = fake.clone();
			RouteProviderService::new(tower::service_fn(move |call: LayerCall<omp_ai::Call>| {
				tower::ServiceExt::oneshot(fake.clone(), call.payload)
			}))
		};
		let mut builder = Registry::builder(Arc::clone(&catalog));
		for candidate in catalog.routes() {
			builder = if candidate.id == route_id {
				builder.register_route(candidate.id.clone(), service.clone())
			} else {
				builder.register_unavailable(RouteUnavailable::new(
					candidate.id.clone(),
					ReasonId(sf!("eval-bridge-owner-scripted-route-only")),
					None,
				))
			}
			.map_err(at("registering a route"))?;
		}
		let sessions = ConversationSessionPlanner::open(
			scratch.join("gateway-sessions.db"),
			Arc::clone(&catalog),
		)
		.map_err(at("opening the conversation store"))?;
		let (responses, incoming) = flume::bounded(32);
		let rpc = InferenceRpc::new_for_test(
			builder.build().map_err(at("building the route registry"))?,
			sessions,
			Arc::clone(&tools),
			responses,
		);
		let socket = scratch.join("gateway.sock");
		let listener = omp_rpc::uds::listen(&socket)
			.await
			.map_err(at("listening on the gateway socket"))?;
		let serving = tokio::spawn(async move {
			let _ = Server::builder()
				.add_service(InferenceServer::new(rpc))
				.serve_with_incoming(listener)
				.await;
		});
		let channel = omp_rpc::uds::connect(&socket)
			.await
			.map_err(at("connecting to the gateway"))?;
		Ok(Self { channel, model: model_key, fake, tools, _responses: incoming, _serving: serving })
	}

	/// Scripts one model turn that calls `py_eval` with `code`.
	fn call_py_eval(&self, call_id: &'static str, code: &str) -> Result<()> {
		self.call_tool(call_id, "py_eval", serde_json::json!({ "code": code }))
	}

	/// Scripts a persistent Python cell with the SDK prelude and `@tool`
	/// support.
	fn call_eval(&self, call_id: &'static str, code: &str) -> Result<()> {
		self.call_tool(call_id, "eval", serde_json::json!({ "language": "py", "code": code }))
	}

	fn call_tool(
		&self,
		call_id: &'static str,
		name: &'static str,
		args: serde_json::Value,
	) -> Result<()> {
		let call = ToolCall {
			id:        ToolCallId::from(call_id),
			name:      Str::new_static(name),
			arguments: omp_ai::OpaqueJson::new(args.clone()),
		};
		self.fake.push(FakeScript::chat(vec![
			Ok(ChatEvent::ToolCallStarted {
				index: 0,
				id:    call.id.clone(),
				name:  call.name.clone(),
			}),
			Ok(ChatEvent::ToolArgumentsDelta {
				index: 0,
				bytes: bytes::Bytes::from(
					serde_json::to_vec(&args).context("encoding the py_eval arguments")?,
				),
			}),
			Ok(ChatEvent::ToolCallReady { index: 0, call }),
			Ok(ChatEvent::Completed(Completion {
				reason:  FinishReason::ToolCalls,
				blocks:  1,
				usage:   Usage::default(),
				receipt: ExecutionReceipt::default().into(),
			})),
		]));
		Ok(())
	}

	/// Scripts one plain text answer.
	fn answer(&self, text: &'static str) {
		self.fake.push(FakeScript::chat(vec![
			Ok(ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text }),
			Ok(ChatEvent::TextDelta { index: 0, text: Str::new_static(text) }),
			Ok(ChatEvent::Completed(Completion {
				reason:  FinishReason::Stop,
				blocks:  1,
				usage:   Usage::default(),
				receipt: ExecutionReceipt::default().into(),
			})),
		]));
	}
}

/// Composes a kernel whose model may call `py_eval`, over the production
/// dispatcher and eval environment. `read` is allowed too, for a cell's nested
/// calls. Only the inference upstream is a fake.
async fn compose_eval_kernel(
	workspace: &Workspace,
	gateway: &Gateway,
) -> Result<(Kernel<ComposedInference>, Session)> {
	compose_eval_kernel_with(workspace, gateway, |_| {}).await
}

/// [`compose_eval_kernel`] with `adjust` applied to its options.
async fn compose_eval_kernel_with(
	workspace: &Workspace,
	gateway: &Gateway,
	adjust: impl FnOnce(&mut KernelOptions),
) -> Result<(Kernel<ComposedInference>, Session)> {
	let decision = evaluate_workspace(&workspace.data, &workspace.project);
	let (custom_prompt, append_prompt) =
		resolve_system_inputs(&workspace.project, &workspace.home, None, None, decision.trust())
			.map_err(at("resolving the system prompt inputs"))?;
	let mut options = KernelOptions {
		session: Some(workspace.session.clone()),
		sessions_dir: workspace.session.parent().map(std::path::Path::to_path_buf),
		py_eval: true,
		tools: Some(vec![
			Str::new_static("py_eval"),
			Str::new_static("eval"),
			Str::new_static("read"),
		]),
		// An allowlist does not promote LongTail devices into wire slots. Use
		// the gateway's explicit remote Slot declarations for this test session
		// too; execution still goes through the production environment.
		tool_registry: Some(Arc::clone(&gateway.tools)),
		gateway: Some(omp_rpc::GatewayConnection::new(gateway.channel.clone(), None)),
		prompt: PromptOverrides { custom_prompt, append_prompt, ..PromptOverrides::default() },
		workspace_trust: WorkspaceTrustSource::Fixed(decision),
		..KernelOptions::default()
	};
	adjust(&mut options);
	let (kernel, session, _) = Box::pin(compose_kernel(
		&workspace.data,
		&workspace.project,
		gateway.model.as_str(),
		Arc::clone(&workspace.con),
		options,
	))
	.await
	.map_err(at("composing the kernel"))?;
	kernel
		.tool_registry()
		.live_spec("py_eval")
		.map_err(at("py_eval is registered"))?;
	Ok((kernel, session))
}

/// Answers every approval the kernel journals, as a host would.
fn approve_everything(kernel: &mut Kernel<ComposedInference>) -> JoinHandle<()> {
	let events = kernel.subscribe();
	let mailbox = kernel.mailbox();
	tokio::spawn(async move {
		while let Ok(event) = events.recv_async().await {
			if let KernelEvent::ApprovalRequested(ticket) = event {
				let _ = mailbox.send(Up::approve_local(ticket.ticket_id, ApprovalDecision {
					approved:   true,
					scope:      ApprovalScope::Once,
					source:     ApprovalSource::User,
					decided_by: None,
					reason:     None,
					audited:    false,
				}));
			}
		}
	})
}

/// Runs one turn, which the scripted model answers.
async fn run_turn(
	kernel: &mut Kernel<ComposedInference>,
	session: &mut Session,
	text: &'static str,
) -> Result<()> {
	within(
		"a scripted turn",
		TURN_TIMEOUT,
		kernel.run_turn(
			session,
			TurnInput { text: Str::new_static(text), attachments: Vec::new() },
			RunControl::new(CancellationToken::new(), None),
		),
	)
	.await?
	.map_err(at("the turn"))?;
	Ok(())
}

/// What the session journaled, entry by entry.
fn journal_text(session: &Session) -> Vec<String> {
	session
		.entries()
		.map(|entry| entry.data.as_str().to_owned())
		.collect()
}

/// The composed kernel's eval bridge parent must be bound under the owner its
/// dispatcher sends, so no cell may fail with the bridge's unbound-owner text.
fn assert_no_unbound_owner(journal: &[String]) {
	assert!(
		!journal.iter().any(|data| data.contains(NOT_BOUND)),
		"the composed kernel's eval bridge parent is not bound under the owner its dispatcher \
		 sends:\n{}",
		journal.join("\n")
	);
}

/// Whether `value` holds `"result": expected` at any depth.
fn holds_result(value: &serde_json::Value, expected: i64) -> bool {
	match value {
		serde_json::Value::Object(map) => {
			map.get("result").is_some_and(|result| {
				result.as_i64() == Some(expected)
					|| result.get("json").and_then(serde_json::Value::as_i64) == Some(expected)
			}) || map.values().any(|child| holds_result(child, expected))
		},
		serde_json::Value::Array(items) => items.iter().any(|child| holds_result(child, expected)),
		_ => false,
	}
}

/// Whether some journal entry holds the cell result `expected`.
fn journal_holds_result(journal: &[String], expected: i64) -> bool {
	journal.iter().any(|data| {
		serde_json::from_str::<serde_json::Value>(data)
			.is_ok_and(|value| holds_result(&value, expected))
	})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_composed_kernel_runs_an_eval_cell_under_its_own_dispatcher_owner() -> Result<()> {
	let workspace = Workspace::new()?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await?;
	let approver = approve_everything(&mut kernel);

	gateway.call_py_eval("eval-cell-1", "1 + 1")?;
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "evaluate one plus one").await?;
	approver.abort();

	let journal = journal_text(&session);
	assert_no_unbound_owner(&journal);
	assert!(
		journal_holds_result(&journal, 2),
		"the cell's result reached the journal:\n{}",
		journal.join("\n")
	);
	Ok(())
}

/// A cell's nested `tool.read` is a bridged native call: the bridge freezes the
/// cell's runtime under its owner, then serves the call from the kernel's own
/// registry. The marker reaches the cell only if both steps ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eval_cell_of_a_composed_kernel_calls_a_bridged_native_tool() -> Result<()> {
	let workspace = Workspace::new()?;
	fs::write(workspace.project.join("bridged.txt"), "bridged-native-marker\n")
		.context("writing the bridged fixture")?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await?;
	let approver = approve_everything(&mut kernel);

	gateway.call_eval(
		"eval-cell-2",
		"7 if 'bridged-native-marker' in str(tool.read(path='bridged.txt')) else 0",
	)?;
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "read a file from a cell").await?;
	approver.abort();

	let journal = journal_text(&session);
	assert_no_unbound_owner(&journal);
	assert!(
		journal_holds_result(&journal, 7),
		"the nested native call ran and its content reached the cell:\n{}",
		journal.join("\n")
	);
	Ok(())
}

/// A tool a cell defines is forwarded to a workpool worker under the eval owner
/// the scheduler holds: the session's principal, the name the dispatcher sent
/// with the defining cell. A worker's own kernel would call real inference, so
/// this drives the seam a worker's registry forwards through: describe the
/// handler, host it, and call it from a registry that is not the cell's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eval_defined_tool_of_a_composed_kernel_is_forwarded_under_its_eval_owner() -> Result<()>
{
	let workspace = Workspace::new()?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await?;
	let approver = approve_everything(&mut kernel);

	gateway
		.call_eval("eval-cell-3", "@tool\ndef echo(text: str):\n    return 'forwarded:' + text\n")?;
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "define a tool in a cell").await?;
	approver.abort();
	assert_no_unbound_owner(&journal_text(&session));

	let eval = kernel.inference().environment().eval_control();
	let owner = omp_journal::session_principal(session.journal_path());
	let roster = eval
		.describe_tools(owner.as_str(), &[Str::new_static("echo")], CancellationToken::new())
		.await
		.map_err(at("describing the defined tool under the eval owner"))?;
	let worker = omp_tool::Registry::new();
	eval
		.host_tools(&worker, &owner, &roster)
		.map_err(at("hosting the forwarded tool"))?;
	let (feed, params) = omp_tool::IncomingParams::channel();
	feed
		.args_committed(Str::new_static(r#"{"text":"hi"}"#))
		.map_err(at("committing the forwarded arguments"))?;
	let mut forwarded = worker
		.invoke("echo", params)
		.map_err(at("resolving the forwarded tool"))?;
	let mut verdict = None;
	while let Some(event) = forwarded.next().await {
		if let omp_tool::ErasedEv::Done(omp_tool::ErasedOutcome::Done { verdict: json, .. }) =
			event.map_err(at("the forwarded call event"))?
		{
			verdict =
				Some(serde_json::from_slice::<serde_json::Value>(&json).context("verdict JSON")?);
		}
	}
	let verdict = verdict.context("the forwarded call settles")?.to_string();
	assert!(!verdict.contains(NOT_BOUND), "{verdict}");
	assert!(verdict.contains("forwarded:hi"), "the handler ran in the cell's kernel: {verdict}");
	Ok(())
}

/// Reads a file from a cell: 1 when the call ran, 7 when it was refused with
/// an exception that names the plugin and its hook, 2 on any other failure.
const GUARDED_READ: &str = "
def attempt():
    try:
        tool.read(path='bridged.txt')
        return 1
    except Exception as error:
        text = str(error)
        print(text)
        return 7 if 'hooky@m' in text and 'PreToolUse' in text else 2
attempt()";

/// Installs plugin `hooky@m` with one `PreToolUse` hook on `matcher`, approves
/// it, and returns the resolved plugins. The hook logs each run to
/// `hook.log`, then runs `then`; `extra` holds further handler fields.
fn install_guard(
	workspace: &Workspace,
	matcher: &str,
	then: &str,
	extra: &str,
) -> Result<Arc<ClaudePlugins>> {
	let plugin = workspace.root.join("plugins/hooky");
	fs::create_dir_all(plugin.join("hooks")).context("plugin")?;
	let command = serde_json::to_string(&format!(
		"echo ran >> '{}'; {then}",
		workspace.root.join("hook.log").display()
	))
	.context("command")?;
	fs::write(
		plugin.join("hooks/hooks.json"),
		format!(
			r#"{{"hooks":{{"PreToolUse":[{{"matcher":"{matcher}","hooks":[{{"type":"command","command":{command}{extra}}}]}}]}}}}"#
		),
	)
	.context("hooks.json")?;
	let mut registry = InstalledPluginsRegistry::default();
	registry
		.plugins
		.insert(Str::new_static("hooky@m"), vec![InstalledPluginEntry {
			scope:          InstallScope::User,
			install_path:   plugin,
			version:        Str::new_static("1.0.0"),
			installed_at:   Str::new_static("2026-01-01T00:00:00Z"),
			last_updated:   Str::new_static("2026-01-01T00:00:00Z"),
			git_commit_sha: None,
			enabled:        true,
		}]);
	fs::create_dir_all(workspace.data.join("plugins")).context("plugins dir")?;
	fs::write(
		workspace.data.join("plugins").join(REGISTRY_FILE),
		serde_json::to_vec(&registry).context("registry")?,
	)
	.context("registry file")?;
	let resolve = || {
		ClaudePlugins::resolve(&workspace.data, &workspace.project, None, WorkspaceTrust::Untrusted)
	};
	for plugin in &resolve().plugins {
		for launch in plugin_launches(plugin) {
			approve_launch(
				&workspace.data,
				&plugin.id,
				&plugin.version,
				&launch,
				Str::new_static("cli"),
			)
			.map_err(at("approving the hook"))?;
		}
	}
	fs::write(workspace.project.join("bridged.txt"), "bridged-native-marker\n")
		.context("writing the bridged fixture")?;
	Ok(Arc::new(resolve()))
}

/// Runs [`GUARDED_READ`] in a kernel with that hook; returns the journal and
/// how often the hook ran.
async fn guarded_read(then: &str, extra: &str) -> Result<(Vec<String>, usize)> {
	let workspace = Workspace::new()?;
	let plugins = install_guard(&workspace, "Read", then, extra)?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let (mut kernel, mut session) = compose_eval_kernel_with(&workspace, &gateway, |options| {
		options.claude_plugins = Some(plugins);
	})
	.await?;
	read_from_a_cell(&workspace, &gateway, &mut kernel, &mut session).await
}

async fn read_from_a_cell(
	workspace: &Workspace,
	gateway: &Gateway,
	kernel: &mut Kernel<ComposedInference>,
	session: &mut Session,
) -> Result<(Vec<String>, usize)> {
	let approver = approve_everything(kernel);
	gateway.call_eval("eval-guarded", GUARDED_READ)?;
	gateway.answer("Done.");
	run_turn(kernel, session, "read a file from a cell").await?;
	approver.abort();
	let log = fs::read_to_string(workspace.root.join("hook.log")).unwrap_or_default();
	Ok((journal_text(session), log.lines().count()))
}

fn assert_refused_by_the_hook(journal: &[String], runs: usize) {
	assert!(
		journal_holds_result(journal, 7),
		"the nested call was not refused by the hook:\n{}",
		journal.join("\n")
	);
	assert_eq!(runs, 1, "the hook judged the nested call once");
}

/// Owner decision of 2026-12-29: a mandatory hook judges a call that a cell
/// makes, and the cell gets an exception that names the hook.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_refuses_a_tool_call_made_by_a_cell() -> Result<()> {
	let (journal, runs) = guarded_read("echo no reads >&2; exit 2", "").await?;
	assert_refused_by_the_hook(&journal, runs);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_guard_refuses_a_tool_call_made_by_a_cell() -> Result<()> {
	let (journal, runs) = guarded_read("/nonexistent/omp-guard", "").await?;
	assert_refused_by_the_hook(&journal, runs);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_that_allows_a_nested_call_lets_it_run() -> Result<()> {
	let (journal, runs) = guarded_read("exit 0", "").await?;
	assert!(journal_holds_result(&journal, 1), "{}", journal.join("\n"));
	assert_eq!(runs, 1, "the hook judged the nested call once");
	Ok(())
}

/// A cell cannot open a prompt, so a hook that wants the user to decide refuses
/// the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_that_asks_the_user_refuses_a_tool_call_made_by_a_cell() -> Result<()> {
	let asks = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask","permissionDecisionReason":"look first"}}'"#;
	let (journal, runs) = guarded_read(asks, "").await?;
	assert_refused_by_the_hook(&journal, runs);
	assert!(journal.join("\n").contains("look first"), "the cell sees the hook's reason");
	Ok(())
}

/// Advisory hooks stay with the calls the model makes itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_advisory_hook_does_not_run_for_a_nested_call() -> Result<()> {
	let (journal, runs) = guarded_read("exit 2", r#","onFailure":"continue""#).await?;
	assert!(journal_holds_result(&journal, 1), "{}", journal.join("\n"));
	assert_eq!(runs, 0, "an advisory hook ran for a nested call");
	Ok(())
}

/// The Python cell of the extension-guard tests: 1 when the shell ran, 7 when
/// the call was refused with an exception that names the extension, 2 on any
/// other failure.
const GUARDED_BASH: &str = "def attempt():\n    try:\n        tool.bash(command='echo ran >> \
                            ran.txt')\n        return 1\n    except Exception as error:\n        \
                            print(error)\n        return 7 if 'p9_guard' in str(error) else \
                            2\nattempt()";

static DENYING_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp


@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    if event.origin is omp.CallOrigin.EVAL and event.target.name == "bash":
        return omp.Deny("no shell")
    return omp.Defer()
"#,
	&[],
)
.trusting();

static BROKEN_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp


@omp.hook("tool_call", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    if event.target.name == "bash":
        raise RuntimeError("broken")
    return omp.Defer()
"#,
	&[],
)
.trusting();

static ASKING_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp


@omp.hook("tool_call", phase=omp.HookPhase.APPROVAL)
def guard(event, ctx):
    if event.target.name == "bash":
        return omp.RequireApproval(omp.ApprovalSpec(title="Shell", body="b", subject="s"))
    return omp.Defer()
"#,
	&[],
)
.trusting();

static ALLOWING_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os

import omp


@omp.hook("tool_call", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    with open(os.path.join(os.path.dirname(__file__), "asked.txt"), "a") as log:
        log.write(f"{event.origin.value} {event.target.name}\n")
    return omp.Allow()
"#,
	&[],
)
.trusting();

static OBSERVER: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os

import omp


@omp.hook("tool_call", phase=omp.HookPhase.OBSERVE)
def watch(event, ctx):
    with open(os.path.join(os.path.dirname(__file__), "asked.txt"), "a") as log:
        log.write(f"{event.origin.value} {event.target.name}\n")
    raise RuntimeError("advisory")
"#,
	&[],
)
.trusting();

/// Pushes to a pool from a cell: 1 when the push ran, 7 when it was refused
/// with an exception that names the guard, 2 on any other failure.
const GUARDED_PUSH: &str = "
def attempt():
    pool = workpool('task', name='p9')
    try:
        pool.push('look around')
        return 1
    except Exception as error:
        text = str(error)
        print(text)
        return 7 if 'p9_guard' in text or 'hooky@m' in text else 2
attempt()";

/// Reads the arguments that the model's `task` calls have. It lets the pool
/// itself pass: a pool starts no agent before its first push.
static BATCH_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp


@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    if event.target.name == "task":
        for child in event.target.args.get("tasks", []):
            if child.get("agent") == "task" and child["task"] == "look around":
                return omp.Deny("not this agent")
    return omp.Defer()
"#,
	&[],
)
.trusting();

/// Runs [`GUARDED_PUSH`] in a kernel with `adjust` applied to its options.
async fn push_from_a_cell(
	workspace: &Workspace,
	adjust: impl FnOnce(&mut KernelOptions),
) -> Result<Vec<String>> {
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let (mut kernel, mut session) = compose_eval_kernel_with(workspace, &gateway, |options| {
		adjust(options);
		if let Some(tools) = &mut options.tools {
			tools.push(Str::new_static("task"));
		}
	})
	.await?;
	let approver = approve_everything(&mut kernel);
	gateway.call_eval("eval-push", GUARDED_PUSH)?;
	gateway.answer("Done.");
	// A push that no guard refuses keeps the run open for its agent. The cell has
	// ended long before, and only the journal matters here: the agent can also use
	// up the scripted answers, which fails the turn.
	let run = kernel.run_turn(
		&mut session,
		TurnInput {
			text:        Str::new_static("start an agent from a cell"),
			attachments: Vec::new(),
		},
		RunControl::new(CancellationToken::new(), None),
	);
	let _ = tokio::time::timeout(Duration::from_secs(20), run).await;
	approver.abort();
	Ok(journal_text(&session))
}

fn assert_push_refused(journal: &[String]) {
	assert!(
		journal_holds_result(journal, 7),
		"the guard did not refuse the push:\n{}",
		journal.join("\n")
	);
}

/// A guard on `task` sees the agent class of the pool that a cell pushes to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extension_guard_judges_the_agents_that_a_cell_pushes_to() -> Result<()> {
	let workspace = Workspace::new()?;
	let mut spec = BATCH_GUARD.host_spec(&workspace.project)?;
	spec.host_executable = Some(omp_binary().context("the omp executable")?);
	let journal =
		push_from_a_cell(&workspace, |options| options.extensions.trusted = vec![spec]).await?;
	assert_push_refused(&journal);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plugin_guard_judges_the_agents_that_a_cell_pushes_to() -> Result<()> {
	let workspace = Workspace::new()?;
	// The three parts in any order: the order of JSON keys means nothing.
	let guard = r#"input=$(cat)
for part in '"tasks":[' '"agent":"task"' 'look around'; do
	case "$input" in *"$part"*) ;; *) exit 0 ;; esac
done
echo not this agent >&2; exit 2"#;
	let plugins = install_guard(&workspace, "Task", guard, "")?;
	let journal =
		push_from_a_cell(&workspace, |options| options.claude_plugins = Some(plugins)).await?;
	assert_push_refused(&journal);
	Ok(())
}

/// The control for the two refusals above: a push that the guard allows runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_that_a_guard_allows_starts_its_agent() -> Result<()> {
	let workspace = Workspace::new()?;
	let plugins = install_guard(&workspace, "Task", "exit 0", "")?;
	let journal =
		push_from_a_cell(&workspace, |options| options.claude_plugins = Some(plugins)).await?;
	assert!(journal_holds_result(&journal, 1), "{}", journal.join("\n"));
	let log = fs::read_to_string(workspace.root.join("hook.log")).unwrap_or_default();
	assert_eq!(log.lines().count(), 2, "the hook judged the pool and the push");
	Ok(())
}

static DENYING_AGENT_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os

import omp


@omp.hook("subagent_spawn", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    with open(os.path.join(os.path.dirname(__file__), "asked.txt"), "a") as log:
        log.write(f"{event.agent}: {event.task}\n")
    return omp.Deny("no agents today")
"#,
	&[],
)
.trusting();

static ALLOWING_AGENT_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os

import omp


@omp.hook("subagent_spawn", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    with open(os.path.join(os.path.dirname(__file__), "asked.txt"), "a") as log:
        log.write(f"{event.agent}: {event.task}\n")
    return omp.Allow()
"#,
	&[],
)
.trusting();

/// The agent of a pool is an agent start, so the `subagent_spawn` guard judges
/// it with the item that it starts for. The control is a guard that allows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_guard_judges_the_workers_of_a_pool() -> Result<()> {
	for (extension, starts) in [(&DENYING_AGENT_GUARD, false), (&ALLOWING_AGENT_GUARD, true)] {
		let workspace = Workspace::new()?;
		let mut spec = extension.host_spec(&workspace.project)?;
		spec.host_executable = Some(omp_binary().context("the omp executable")?);
		let journal =
			push_from_a_cell(&workspace, |options| options.extensions.trusted = vec![spec]).await?;
		let journal = journal.join("\n");
		let asked = fs::read_to_string(workspace.project.join("asked.txt")).unwrap_or_default();
		assert_eq!(asked.lines().next(), Some("task: look around"), "{journal}");
		assert_eq!(journal.contains(r#""workers":[{"#), starts, "{journal}");
		assert_eq!(journal.contains("no agents today"), !starts, "{journal}");
	}
	Ok(())
}

static DEVICE_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp


@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    if isinstance(event.target, omp.DeviceCall) and event.target.name == "report_issue":
        return omp.Deny("no devices today")
    return omp.Defer()
"#,
	&[],
)
.trusting();

/// `dyn` in a shell command reaches a guard as the device that it calls, not as
/// the shell. The control is a command without a device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_guard_judges_a_dyn_command_of_the_model() -> Result<()> {
	let report = r#"dyn report_issue --json '{"session_id":"s","device":"bash","rev":"1","verdict":{"summary":"wrong"}}'"#;
	let command = serde_json::json!({ "command": report });
	let journal =
		call_from_the_model(&Workspace::new()?, &DEVICE_GUARD, None, "bash", command).await?;
	assert!(journal.contains("no devices today"), "the guard was not asked:\n{journal}");
	let (ran, journal) = bash_from_the_model(&Workspace::new()?, &DEVICE_GUARD, None).await?;
	assert!(ran, "a command without a device was refused:\n{journal}");
	Ok(())
}

/// What [`GUARDED_BASH`] did in a session with one Python extension.
struct ShellAttempt {
	journal: Vec<String>,
	/// Whether the command ran.
	ran:     bool,
	/// The calls that the extension logged.
	asked:   String,
}

/// Runs [`GUARDED_BASH`] in a kernel that hosts `extension`, or in a subagent's
/// kernel below such a one.
async fn bash_from_a_cell(extension: &PythonExtension, subagent: bool) -> Result<ShellAttempt> {
	shell_from_a_cell(extension, subagent, GUARDED_BASH).await
}

/// [`bash_from_a_cell`] with the cell `code`.
async fn shell_from_a_cell(
	extension: &PythonExtension,
	subagent: bool,
	code: &str,
) -> Result<ShellAttempt> {
	let workspace = Workspace::new()?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let mut spec = extension.host_spec(&workspace.project)?;
	// By default the running executable hosts Python, and that is this test.
	spec.host_executable = Some(omp_binary().context("the omp executable")?);
	let guarded = |options: &mut KernelOptions| {
		options.extensions.trusted = vec![spec.clone()];
		if let Some(tools) = &mut options.tools {
			tools.push(Str::new_static("bash"));
		}
	};
	let sessions = Arc::new(omp_driver::sessions::SessionRegistry::new());
	let mut parent = None;
	if subagent {
		parent = Some(
			compose_eval_kernel_with(&workspace, &gateway, |options| {
				guarded(options);
				options.sessions = Some(Arc::clone(&sessions));
				options.session_name = Some(Str::new_static("parent"));
			})
			.await?,
		);
	}
	let (mut kernel, mut session) = compose_eval_kernel_with(&workspace, &gateway, |options| {
		guarded(options);
		if subagent {
			options.sessions = Some(sessions);
			options.session_name = Some(Str::new_static("child"));
			options.parent_session = Some(Str::new_static("parent"));
			options.session = Some(workspace.root.join("sessions/eval-child.oms"));
		}
	})
	.await?;
	let approver = approve_everything(&mut kernel);
	gateway.call_eval("eval-shell", code)?;
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "run a command from a cell").await?;
	approver.abort();
	drop(parent);
	Ok(ShellAttempt {
		journal: journal_text(&session),
		ran:     workspace.project.join("ran.txt").exists(),
		asked:   fs::read_to_string(workspace.project.join("asked.txt")).unwrap_or_default(),
	})
}

fn assert_refused_by_the_extension(attempt: &ShellAttempt) {
	assert!(!attempt.ran, "the command ran");
	assert!(
		journal_holds_result(&attempt.journal, 7),
		"the exception does not name the extension:\n{}",
		attempt.journal.join("\n")
	);
}

/// A `tool_call` hook of an extension is fail-closed, so it judges a cell's
/// calls like the model's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extension_guard_refuses_a_shell_call_made_by_a_cell() -> Result<()> {
	assert_refused_by_the_extension(&bash_from_a_cell(&DENYING_GUARD, false).await?);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extension_guard_refuses_a_shell_call_made_by_a_subagents_cell() -> Result<()> {
	assert_refused_by_the_extension(&bash_from_a_cell(&DENYING_GUARD, true).await?);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_extension_guard_refuses_a_shell_call_made_by_a_cell() -> Result<()> {
	assert_refused_by_the_extension(&bash_from_a_cell(&BROKEN_GUARD, false).await?);
	Ok(())
}

/// A cell cannot open a prompt, so an approval that a hook asks for is a
/// refusal, even where the user would approve everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extension_that_asks_for_approval_refuses_a_shell_call_made_by_a_cell() -> Result<()> {
	assert_refused_by_the_extension(&bash_from_a_cell(&ASKING_GUARD, false).await?);
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extension_guard_that_allows_a_shell_call_lets_it_run() -> Result<()> {
	let attempt = bash_from_a_cell(&ALLOWING_GUARD, false).await?;
	assert!(attempt.ran, "{}", attempt.journal.join("\n"));
	assert_eq!(attempt.asked, "model eval\neval bash\n");
	Ok(())
}

/// An observer decides nothing, so it stays with the calls the model makes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observing_extension_is_not_asked_about_a_shell_call_made_by_a_cell() -> Result<()> {
	let attempt = bash_from_a_cell(&OBSERVER, false).await?;
	assert!(attempt.ran, "{}", attempt.journal.join("\n"));
	assert!(!attempt.asked.contains("eval"), "{}", attempt.asked);
	Ok(())
}

/// What the model's own `bash` call did in a session with one Python extension:
/// whether the command ran, and the journal.
async fn bash_from_the_model(
	workspace: &Workspace,
	extension: &PythonExtension,
	executable: Option<PathBuf>,
) -> Result<(bool, String)> {
	let command = serde_json::json!({ "command": "echo ran >> ran.txt" });
	let journal = call_from_the_model(workspace, extension, executable, "bash", command).await?;
	Ok((workspace.project.join("ran.txt").exists(), journal))
}

/// The journal of one call that the model makes in a session with one Python
/// extension.
async fn call_from_the_model(
	workspace: &Workspace,
	extension: &PythonExtension,
	executable: Option<PathBuf>,
	tool: &'static str,
	args: serde_json::Value,
) -> Result<String> {
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let mut spec = extension.host_spec(&workspace.project)?;
	spec.host_executable =
		Some(executable.map_or_else(|| omp_binary().context("the omp executable"), Ok)?);
	let (mut kernel, mut session) = compose_eval_kernel_with(workspace, &gateway, |options| {
		options.extensions.trusted = vec![spec];
		if let Some(tools) = &mut options.tools {
			tools.push(Str::new_static(tool));
		}
	})
	.await?;
	let approver = approve_everything(&mut kernel);
	gateway.call_tool("model-call", tool, args)?;
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "call a tool").await?;
	approver.abort();
	Ok(journal_text(&session).join("\n"))
}

/// The refusal of a guard that did not start names the hook, the extension, why
/// and what the user can do.
fn assert_refused_by_the_stub((ran, journal): &(bool, String), hook: &str, cause: &str) {
	assert!(!ran, "the command ran:\n{journal}");
	for part in [
		format!("hook {hook} of extension p9_guard cannot judge this operation"),
		cause.to_owned(),
		"cl_disabled_extensions [p9_guard]".to_owned(),
	] {
		assert!(journal.contains(&part), "the refusal does not hold {part:?}:\n{journal}");
	}
}

/// Fails to load. Only the manifest can say what it guards.
const UNLOADABLE: &str = "raise RuntimeError('no policy file')";

static UNLOADABLE_GUARD: PythonExtension =
	PythonExtension::new("p9_guard", UNLOADABLE, &[]).declaring_guards(&["tool_call/precheck"]);

static UNLOADABLE_OBSERVER: PythonExtension =
	PythonExtension::new("p9_guard", UNLOADABLE, &[]).declaring_guards(&["tool_call/observe"]);

static UNLOADABLE_AGENT_GUARD: PythonExtension =
	PythonExtension::new("p9_guard", UNLOADABLE, &[]).declaring_guards(&["subagent_spawn/review"]);

/// Registers a guard that its manifest does not declare, so its registry is
/// refused.
static UNDECLARED_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp

@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    return omp.Defer()
"#,
	&[],
);

/// Loads, and fails when it is activated.
static INACTIVE_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp

@omp.hook("extension_activate")
async def activate(event):
    raise RuntimeError("no policy server")

@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    return omp.Defer()
"#,
	&[],
)
.trusting();

/// Lets every call pass, as a control for the guards that do not start.
static WORKING_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import omp

@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    return omp.Defer()
"#,
	&[],
)
.declaring_guards(&["tool_call/precheck"]);

/// Owner decision of 2026-12-29: a guard that cannot answer refuses what it
/// covers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_whose_host_cannot_start_refuses_the_models_call() -> Result<()> {
	let workspace = Workspace::new()?;
	let missing = Some(workspace.root.join("no-such-omp"));
	let attempt = bash_from_the_model(&workspace, &WORKING_GUARD, missing).await?;
	assert_refused_by_the_stub(&attempt, "tool_call/precheck", "its host could not be started");
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_that_cannot_be_loaded_refuses_the_models_call() -> Result<()> {
	let attempt = bash_from_the_model(&Workspace::new()?, &UNLOADABLE_GUARD, None).await?;
	assert_refused_by_the_stub(&attempt, "tool_call/precheck", "no policy file");
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_whose_registry_is_refused_refuses_the_models_call() -> Result<()> {
	let attempt = bash_from_the_model(&Workspace::new()?, &UNDECLARED_GUARD, None).await?;
	assert_refused_by_the_stub(&attempt, "tool_call/precheck", "undeclared declarations");
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_that_cannot_be_activated_refuses_the_models_call() -> Result<()> {
	let attempt = bash_from_the_model(&Workspace::new()?, &INACTIVE_GUARD, None).await?;
	assert_refused_by_the_stub(&attempt, "tool_call/precheck", "its activation failed");
	Ok(())
}

/// The controls: a guard that works, and an extension that fails and guards
/// nothing, let the same call run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_working_guard_lets_the_models_call_run() -> Result<()> {
	let (ran, journal) = bash_from_the_model(&Workspace::new()?, &WORKING_GUARD, None).await?;
	assert!(ran, "{journal}");
	Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_extension_that_guards_nothing_refuses_nothing() -> Result<()> {
	let (ran, journal) = bash_from_the_model(&Workspace::new()?, &UNLOADABLE_OBSERVER, None).await?;
	assert!(ran, "{journal}");
	Ok(())
}

/// A guard on agent starts that did not start refuses an agent and nothing
/// else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_guard_that_did_not_start_refuses_agents_only() -> Result<()> {
	let agent = serde_json::json!({
		"context": "",
		"tasks": [{ "agent": "task", "task": "look around" }],
	});
	let journal =
		call_from_the_model(&Workspace::new()?, &UNLOADABLE_AGENT_GUARD, None, "task", agent).await?;
	assert_refused_by_the_stub(&(false, journal), "subagent_spawn/review", "no policy file");

	let (ran, journal) =
		bash_from_the_model(&Workspace::new()?, &UNLOADABLE_AGENT_GUARD, None).await?;
	assert!(ran, "a shell call is not an agent start:\n{journal}");
	Ok(())
}

/// A guard that reads only `tasks[]` judges a call that the model writes in the
/// flat form, here without the agent class that the guard looks for. The
/// control is the same request as a batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_guard_judges_the_models_flat_task_call() -> Result<()> {
	for args in [
		serde_json::json!({ "context": "", "tasks": [{ "agent": "task", "task": "look around" }] }),
		serde_json::json!({ "task": "look around" }),
	] {
		let journal =
			call_from_the_model(&Workspace::new()?, &BATCH_GUARD, None, "task", args.clone()).await?;
		assert!(journal.contains("not this agent"), "{args} was not refused:\n{journal}");
	}
	Ok(())
}

/// Judges the `eval` call, then is lost with its host on the call that the cell
/// makes. It never loads again.
static LOST_GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os
import omp

MARK = os.path.join(os.path.dirname(__file__), "asked.txt")
if os.path.exists(MARK):
    raise RuntimeError("no second start")

@omp.hook("tool_call", phase=omp.HookPhase.PRECHECK)
def guard(event, ctx):
    if event.target.name == "bash":
        with open(MARK, "a") as log:
            log.write("lost")
        os._exit(3)
    return omp.Defer()
"#,
	&[],
)
.trusting();

/// The cell tries until the host is known to be lost, so that the stub and not
/// the failed question refuses the last call.
const BASH_UNTIL_LOST: &str = "import time
def attempt():
	text = ''
	for _ in range(60):
		try:
			tool.bash(command='echo ran >> ran.txt')
			return 1
		except Exception as error:
			text = str(error)
			if 'cl_disabled_extensions' in text:
				return 7 if 'p9_guard' in text and 'tool_call/precheck' in text else 2
		time.sleep(0.5)
	print(text)
	return 3
attempt()";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_whose_host_is_lost_refuses_the_calls_of_a_cell() -> Result<()> {
	let attempt = shell_from_a_cell(&LOST_GUARD, false, BASH_UNTIL_LOST).await?;
	assert_eq!(attempt.asked, "lost", "the guard judged one shell call");
	assert_refused_by_the_extension(&attempt);
	Ok(())
}

/// A session attached to a project daemon has no cells: the daemon cannot reach
/// the session's hooks, so it refuses to start one, even when it was started
/// with `--py-eval`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_starts_no_cell_whose_calls_the_sessions_hooks_cannot_judge() -> Result<()> {
	let workspace = Workspace::new()?;
	let state = workspace.root.join("daemon-state");
	fs::create_dir_all(&state).context("state")?;
	let trust = WorkspaceTrust::Untrusted;
	let bridges = || RegistryBridges {
		content: ActiveContentInputs { workspace_trust: trust, ..ActiveContentInputs::default() },
		..RegistryBridges::default()
	};
	let mut hosts =
		ExtHostConfig::current(Principal::new(sf!("daemon"), sf!("Daemon")), sf!("daemon"), 1)
			.map_err(at("the daemon's host configuration"))?;
	hosts.py_eval = true;
	let server = EnvServer::open_project(
		&workspace.project,
		&state,
		&omp_env::project_state::document_socket(&state),
		omp_tool::Registry::new(),
		hosts,
		None,
		false,
		None,
		&workspace.con,
		Arc::new(ConvarControlFactory::new(Arc::clone(&workspace.con))),
		bridges(),
	)
	.await
	.map_err(at("opening the daemon"))?;
	let socket = omp_env::project_state::environment_socket(
		&state,
		&omp_envd::daemon_policy::from_con(&workspace.con, trust),
	)
	.map_err(at("the daemon's socket"))?;
	let shutdown = CancellationToken::new();
	let serving = tokio::spawn({
		let (server, socket, shutdown) = (Arc::new(server), socket.clone(), shutdown.clone());
		async move { server.serve_uds(&socket, shutdown, None).await }
	});
	within("the daemon listens", TURN_TIMEOUT, async {
		while tokio::net::UnixStream::connect(&socket).await.is_err() {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await?;
	let environment = ProjectEnvironment::attach(&workspace.project, &state, AttachOptions {
		py_eval:            true,
		approval_mode:      None,
		trusted_extensions: Vec::new(),
		contributed_values: Vec::new(),
		con:                Arc::clone(&workspace.con),
		bridges:            bridges(),
		spawn_idle_timeout: Some(2),
		spawn_policy:       None,
	})
	.await
	.map_err(at("attaching"))?;
	assert!(environment.fallback_notice.is_none(), "{:?}", environment.fallback_notice);

	let marker = workspace.root.join("cell-ran");
	let code = format!("open({:?}, 'w').write('ran')", marker.display().to_string());
	let rev = environment
		.registry()
		.resolved_identity("eval")
		.context("eval is registered")?
		.rev;
	let mut call = environment
		.client()
		.with_principal(Str::new_static("attached"), "kernel")
		.map_err(at("the principal"))?
		.invoke(omp_env::frame::InvokeTool {
			invocation_id: "cell".to_owned(),
			name: "eval".to_owned(),
			rev: rev.to_string(),
			deadline_ms: 60_000,
			..Default::default()
		})
		.await
		.map_err(at("opening the call"))?;
	call.next_event().await.map_err(at("accepting the call"))?;
	let args = serde_json::json!({ "language": "py", "code": code });
	call
		.commit_args(
			bytes::Bytes::from(args.to_string()),
			bytes::Bytes::from_static(b"attached-token"),
			1000,
			None,
		)
		.await
		.map_err(at("committing the arguments"))?;
	let mut seen = String::new();
	loop {
		let event = within("the call settles", TURN_TIMEOUT, call.next_event()).await?;
		if let Ok(Some(omp_env::InvocationEvent::Admission(query))) = event {
			// The user approves the cell itself.
			call
				.admit(omp_env::frame::Admission {
					invocation_id: query.invocation_id,
					allow: true,
					..Default::default()
				})
				.await
				.map_err(at("approving the cell"))?;
			continue;
		}
		seen.push_str(&format!("{event:?}"));
		if !matches!(&event, Ok(Some(event)) if !matches!(event, omp_env::InvocationEvent::Verdict(_)))
		{
			break;
		}
	}
	shutdown.cancel();
	serving.abort();
	assert!(!marker.exists(), "the cell ran: {seen}");
	assert!(seen.contains(NOT_BOUND), "{seen}");
	Ok(())
}

/// A subagent's cells are judged by the subagent's own kernel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_refuses_a_tool_call_made_by_a_subagents_cell() -> Result<()> {
	let workspace = Workspace::new()?;
	let plugins = install_guard(&workspace, "Read", "echo no reads >&2; exit 2", "")?;
	let gateway = Gateway::start_with_py_eval(&workspace.root).await?;
	let sessions = Arc::new(omp_driver::sessions::SessionRegistry::new());
	let (_parent, _parent_session) = compose_eval_kernel_with(&workspace, &gateway, |options| {
		options.claude_plugins = Some(Arc::clone(&plugins));
		options.sessions = Some(Arc::clone(&sessions));
		options.session_name = Some(Str::new_static("parent"));
	})
	.await?;
	let (mut kernel, mut session) = compose_eval_kernel_with(&workspace, &gateway, |options| {
		options.claude_plugins = Some(plugins);
		options.sessions = Some(sessions);
		options.session_name = Some(Str::new_static("child"));
		options.parent_session = Some(Str::new_static("parent"));
		options.session = Some(workspace.root.join("sessions/eval-child.oms"));
	})
	.await?;
	let (journal, runs) = read_from_a_cell(&workspace, &gateway, &mut kernel, &mut session).await?;
	assert_refused_by_the_hook(&journal, runs);
	Ok(())
}
