//! Claude-format plugin hooks through the production seams: an installed
//! plugin resolved from omp's registry, a real project environment, the
//! kernel's hook gate, and each hook command run by the environment's
//! in-process shell. A scripted model calls `bash`; the hooks block it,
//! annotate its result, add prompt context, time out, or never run — never
//! without the operator's approval of the hook's command and trigger.

use std::{
	future::ready,
	path::{Path, PathBuf},
	sync::Arc,
	time::{Duration, Instant},
};

use futures::stream;
use omp_agent::{
	DispatchPolicy, Inference, Kernel, LifecycleHooks, RunControl, SessionShutdown, SessionStart,
	ShutdownReason, StaticPrompt, SwitchReason, TurnInput,
};
use omp_ai::{
	BlockKind, ChatEvent, ChatRequest, ChatStream, Completion, ErrorKind, ErrorPhase,
	ExecutionReceipt, FinishReason, RequestId, ResponseMeta, RetryAction, ToolCall, ToolCallId,
	Usage,
};
use omp_catalog::{ProviderId, RouteId};
use omp_core::{Hash32, Str};
use omp_driver::{
	plugin_commands::{
		CommandSelection, HookMigration, approve_commands_as, approve_launch, blocked_launches,
		command_sets, plugin_launches, withdraw_command,
	},
	plugin_hooks::{PluginHookHost, PluginHookSession},
	subagent::AgentName,
};
use omp_envd::{
	AttachOptions, ProjectEnvironment, RegistryBridges,
	mcp::{McpConfigPaths, McpSettings},
};
use omp_ext::{
	claude_hooks::HookFailurePolicy,
	claude_plugin::{
		ClaudePlugins, InstallScope, InstalledPluginEntry, InstalledPluginsRegistry, REGISTRY_FILE,
	},
	plugin_command::{PluginCommandBlocked, PluginId, PluginLaunchKind},
	workspace_trust::WorkspaceTrust,
};
use omp_proto::toolhost::v1::HookEventId;
use omp_session::{ComponentRegistry, Session};
use parking_lot::Mutex;

use crate::support;

/// The control plane of a hook proof. `bash` is the hooks' subject, so it must
/// run the same on every host: with the sandbox off and `bash` allowed per
/// tool, neither the host's OS sandbox support nor the approval mode (the
/// shipped default) decides whether the hooks fire.
fn hermetic_con() -> Arc<omp_con::Ctx> {
	let con = omp_con::Ctx::new();
	omp_envd::exec_settings::SV_SANDBOX_MODE
		.set(&con, omp_envd::exec_settings::ExecSandboxMode::Off)
		.expect("sandbox off");
	omp_tool_settings::SV_TOOLS_APPROVAL
		.set(
			&con,
			omp_con::Kv(vec![(
				Str::new_static("bash"),
				omp_con::Value::Str(Str::new_static("allow")),
			)]),
		)
		.expect("allow bash");
	Arc::new(con)
}

/// One `bash` call, then a closing text turn; every request's messages are
/// recorded so tests can see what reached the model. With `fail`, the first
/// request fails with that provider error instead.
struct BashThenText {
	command:  String,
	turns:    usize,
	requests: Arc<Mutex<Vec<String>>>,
	fail:     Option<ErrorKind>,
}

impl Inference for BashThenText {
	fn chat(
		&mut self,
		request: ChatRequest,
	) -> impl Future<Output = Result<ChatStream, omp_ai::Error>> + Send {
		self.turns += 1;
		self.requests.lock().push(format!("{:?}", request.messages));
		if let Some(kind) = self.fail {
			return ready(Err(omp_ai::Error::new(
				kind,
				ErrorPhase::Planning,
				RetryAction::Never,
				ExecutionReceipt::default(),
			)));
		}
		let meta = ResponseMeta {
			request_id:          RequestId::from("plugin-hooks"),
			provider:            ProviderId::from("test"),
			route:               RouteId::from("test/route"),
			model:               None,
			provider_request_id: None,
			created_at:          std::time::SystemTime::UNIX_EPOCH,
		};
		let events = if self.turns == 1 {
			let arguments =
				serde_json::json!({ "command": self.command, "i": "Proving plugin hooks" });
			let call = ToolCall {
				id:        ToolCallId::from("bash-1"),
				name:      Str::new_static("bash"),
				arguments: omp_ai::OpaqueJson::new(arguments.clone()),
			};
			vec![
				ChatEvent::Started(meta),
				ChatEvent::ToolCallStarted {
					index: 0,
					id:    call.id.clone(),
					name:  call.name.clone(),
				},
				ChatEvent::ToolArgumentsDelta {
					index: 0,
					bytes: bytes::Bytes::from(serde_json::to_vec(&arguments).expect("args")),
				},
				ChatEvent::ToolCallReady { index: 0, call },
				ChatEvent::Completed(Completion {
					reason:  FinishReason::ToolCalls,
					blocks:  1,
					usage:   Usage::default(),
					receipt: ExecutionReceipt::default().into(),
				}),
			]
		} else {
			vec![
				ChatEvent::Started(meta),
				ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text },
				ChatEvent::TextDelta { index: 0, text: Str::new_static("done") },
				ChatEvent::Completed(Completion {
					reason:  FinishReason::Stop,
					blocks:  1,
					usage:   Usage::default(),
					receipt: ExecutionReceipt::default().into(),
				}),
			]
		};
		ready(Ok(ChatStream::ordinary(Box::pin(stream::iter(events.into_iter().map(Ok))))))
	}
}

/// A workspace, an omp data directory, and one installed plugin.
struct Fixture {
	scratch: tempfile::TempDir,
	root:    PathBuf,
	data:    PathBuf,
	plugin:  PathBuf,
}

impl Fixture {
	/// Installs plugin `hooky@m` (enabled or not) declaring `hooks_json`.
	fn new(hooks_json: &str, enabled: bool) -> Self {
		let scratch = tempfile::tempdir().expect("scratch");
		let root = scratch.path().join("workspace");
		let data = scratch.path().join("data");
		let plugin = scratch.path().join("plugins/hooky");
		std::fs::create_dir_all(&root).expect("workspace");
		std::fs::create_dir_all(plugin.join("hooks")).expect("plugin");
		std::fs::write(plugin.join("hooks/hooks.json"), hooks_json).expect("hooks.json");
		let mut registry = InstalledPluginsRegistry::default();
		registry
			.plugins
			.insert(Str::new_static("hooky@m"), vec![InstalledPluginEntry {
				scope: InstallScope::User,
				install_path: plugin.clone(),
				version: Str::new_static("1.0.0"),
				installed_at: Str::new_static("2026-01-01T00:00:00Z"),
				last_updated: Str::new_static("2026-01-01T00:00:00Z"),
				git_commit_sha: None,
				enabled,
			}]);
		let registry_path = data.join("plugins").join(REGISTRY_FILE);
		std::fs::create_dir_all(registry_path.parent().expect("parent")).expect("plugins dir");
		std::fs::write(&registry_path, serde_json::to_vec(&registry).expect("registry"))
			.expect("registry file");
		Self { scratch, root, data, plugin }
	}

	/// Approves every hook command the plugin currently declares, as
	/// `omp ext trust hooky@m --approve-commands` does.
	fn approved(self) -> Self {
		let plugins = ClaudePlugins::resolve(&self.data, &self.root, None, WorkspaceTrust::Untrusted);
		for plugin in &plugins.plugins {
			for launch in plugin_launches(plugin) {
				approve_launch(
					&self.data,
					&plugin.id,
					&plugin.version,
					&launch,
					Str::new_static("cli"),
				)
				.expect("persist approval");
			}
		}
		self
	}

	/// Every hook launch of the plugin the operator has not approved.
	fn blocked(&self) -> Vec<PluginCommandBlocked> {
		let plugins = ClaudePlugins::resolve(&self.data, &self.root, None, WorkspaceTrust::Untrusted);
		let agent_plugins = McpConfigPaths::new(&self.scratch.path().join("home/.o2"), &self.root)
			.with_command_approvals(plugins.command_approvals.clone());
		blocked_launches(&plugins, &agent_plugins, &McpSettings::default())
	}

	/// The plugin's `${CLAUDE_PLUGIN_DATA}`.
	fn plugin_data(&self) -> PathBuf {
		omp_ext::claude_plugin::plugin_data_dir(&self.data, "hooky@m")
	}

	/// Runs one turn whose model calls `bash` with `command`.
	async fn run(&self, command: &str) -> Outcome {
		let harness = self.harness(command, Kind::default()).await;
		harness.turn().await
	}

	/// [`Self::run`] in a second session, as after `/restart`.
	async fn rerun(&self, command: &str) -> Outcome {
		std::fs::remove_file(self.scratch.path().join("hooks.oms")).expect("first session");
		self.run(command).await
	}

	/// A kernel and session in the workspace, the session's tool authority
	/// installed as `compose_kernel` installs it and the plugin host attached.
	async fn harness(&self, command: &str, kind: Kind) -> Harness {
		let plugins = ClaudePlugins::resolve(&self.data, &self.root, None, WorkspaceTrust::Untrusted);
		assert_eq!(plugins.diagnostics.len(), kind.diagnostics, "{:?}", plugins.diagnostics);
		let state = self.scratch.path().join("state");
		std::fs::create_dir_all(&state).expect("state");
		let con = hermetic_con();
		let environment = ProjectEnvironment::attach(&self.root, &state, AttachOptions {
			py_eval:            false,
			approval_mode:      None,
			trusted_extensions: Vec::new(),
			contributed_values: Vec::new(),
			con:                Arc::clone(&con),
			bridges:            RegistryBridges::default(),
			spawn_idle_timeout: Some(2),
			spawn_policy:       None,
		})
		.await
		.expect("environment");
		let spill =
			omp_journal::blob::BlobStore::open(self.scratch.path().join("artifacts")).expect("spill");
		let journal = self.scratch.path().join("hooks.oms");
		let session =
			Session::create_with_blob_store(&journal, ComponentRegistry::standard(), spill.clone())
				.expect("session");
		let requests = Arc::new(Mutex::new(Vec::new()));
		let gate = environment.admission_gate();
		let kernel = Kernel::new(
			BashThenText {
				command:  command.to_owned(),
				turns:    0,
				requests: Arc::clone(&requests),
				fail:     kind.fail,
			},
			environment.registry(),
			DispatchPolicy::new(spill),
			StaticPrompt(Str::new_static("test")),
		)
		.with_hook_gate(Arc::clone(&gate));
		let kernel = support::install_authority(
			kernel,
			&environment,
			&session,
			&con,
			None,
			WorkspaceTrust::Untrusted,
			&self.root,
		);
		let host = PluginHookHost::new(
			environment.client().clone(),
			PluginHookSession {
				session_id:      Str::new_static("hooks"),
				transcript:      journal,
				project_root:    std::fs::canonicalize(&self.root).expect("root"),
				data_dir:        self.data.clone(),
				subagent:        kind.subagent.is_some(),
				agent:           kind
					.subagent
					.map(|name| AgentName::new(Str::new_static(name))),
				hook_depth:      kind.hook_depth,
				idle_prompt:     kind.idle_prompt,
				shutdown_budget: kind.shutdown_budget,
			},
			&plugins,
		);
		let installed = host.is_some();
		if let Some(host) = host {
			host.bind_mailbox(kernel.mailbox());
			host.attach(&gate);
		}
		Harness { environment, kernel, session, requests, installed }
	}
}

/// What kind of kernel a harness runs.
#[derive(Clone, Copy)]
struct Kind {
	/// A subagent of this agent class.
	subagent:        Option<&'static str>,
	/// The model's first request fails with this provider error.
	fail:            Option<ErrorKind>,
	/// The idle wait before `idle_prompt`; `None` never raises it.
	idle_prompt:     Option<Duration>,
	/// The session's shutdown budget; `None` waits for each hook to finish.
	shutdown_budget: Option<Duration>,
	/// How many plugin hooks lead to this session.
	hook_depth:      u32,
	/// How many plugin declarations do not load.
	diagnostics:     usize,
}

impl Default for Kind {
	fn default() -> Self {
		Self {
			subagent:        None,
			fail:            None,
			idle_prompt:     None,
			shutdown_budget: Some(omp_agent::SESSION_SHUTDOWN_BUDGET),
			hook_depth:      0,
			diagnostics:     0,
		}
	}
}

/// A live kernel, its environment, and its session.
struct Harness {
	environment: ProjectEnvironment,
	kernel:      Kernel<BashThenText>,
	session:     Session,
	requests:    Arc<Mutex<Vec<String>>>,
	installed:   bool,
}

impl Harness {
	fn lifecycle(&self) -> LifecycleHooks {
		self
			.kernel
			.lifecycle_hooks()
			.expect("the kernel has a hook gate")
	}

	/// Runs one turn and settles; a failing turn is an outcome, not a panic.
	async fn run_turn(&mut self) -> Duration {
		let started = Instant::now();
		let _ = tokio::time::timeout(
			Duration::from_secs(90),
			self.kernel.run_turn(
				&mut self.session,
				TurnInput { text: Str::new_static("run it"), attachments: Vec::new() },
				RunControl::default(),
			),
		)
		.await
		.expect("turn settles");
		started.elapsed()
	}

	/// Runs one turn that must succeed, then tears the kernel down.
	async fn turn(mut self) -> Outcome {
		let started = Instant::now();
		tokio::time::timeout(
			Duration::from_secs(90),
			self.kernel.run_turn(
				&mut self.session,
				TurnInput { text: Str::new_static("run it"), attachments: Vec::new() },
				RunControl::default(),
			),
		)
		.await
		.expect("turn settles")
		.expect("turn");
		let elapsed = started.elapsed();
		self.finish(elapsed)
	}

	fn finish(self, elapsed: Duration) -> Outcome {
		let journal = std::fs::read_to_string(self.session.journal_path()).expect("journal");
		let postures = support::posture_notices(&self.session);
		let Self { environment, kernel, session, requests, installed } = self;
		drop(kernel);
		drop(session);
		drop(environment);
		let requests = requests.lock().clone();
		Outcome { journal, requests, elapsed, installed, postures }
	}
}

/// Waits (bounded) for a background hook to write `path`.
async fn written(path: &Path) -> String {
	let deadline = Instant::now() + Duration::from_secs(30);
	loop {
		if let Ok(text) = std::fs::read_to_string(path)
			&& !text.is_empty()
		{
			return text;
		}
		assert!(Instant::now() < deadline, "{} was never written", path.display());
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

fn json(text: &str) -> serde_json::Value {
	serde_json::from_str(text).unwrap_or_else(|error| panic!("hook stdin is JSON ({error}): {text}"))
}

struct Outcome {
	journal:   String,
	requests:  Vec<String>,
	elapsed:   Duration,
	installed: bool,
	/// Payload of every approval-posture notice the session journaled.
	postures:  Vec<serde_json::Value>,
}

fn read(path: &Path) -> String {
	std::fs::read_to_string(path).unwrap_or_default()
}

const BASH: &str = "echo hi-from-bash; echo ran > marker.txt";

#[tokio::test]
async fn pre_tool_use_exit_2_blocks_the_mapped_tool_with_stderr_as_the_reason() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/pre.json\"; echo 'rm is not allowed here' >&2; exit 2"}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	assert!(!fixture.root.join("marker.txt").exists(), "the blocked bash never ran");
	assert!(
		outcome.journal.contains("rm is not allowed here"),
		"the model reads the block reason: {}",
		outcome.journal
	);
	let input = read(&fixture.plugin_data().join("pre.json"));
	let input: serde_json::Value = serde_json::from_str(&input).expect("stdin payload is JSON");
	assert_eq!(input["hook_event_name"], "PreToolUse");
	assert_eq!(input["tool_name"], "Bash");
	assert_eq!(input["tool_input"]["command"], BASH);
	assert_eq!(input["tool_use_id"], "bash-1");
	assert_eq!(input["session_id"], "hooks");
}

/// The hook's input is sent, and ends, before the environment gets to its
/// command.
#[tokio::test]
async fn a_pre_tool_use_hook_reads_input_sent_before_its_command_starts() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","timeout":60,
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/pre.json\"; echo 'read and refused' >&2; exit 2"}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	harness
		.environment
		.exec_host()
		.start_next_run_after_its_input();
	let outcome = harness.turn().await;
	assert!(!fixture.root.join("marker.txt").exists(), "the blocked bash never ran");
	assert!(outcome.journal.contains("read and refused"), "{}", outcome.journal);
	let input = json(&read(&fixture.plugin_data().join("pre.json")));
	assert_eq!(input["tool_input"]["command"], BASH);
}

/// Without its input a hook could only wait for its timeout.
#[tokio::test]
async fn a_hook_that_does_not_get_its_input_fails_at_once() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","timeout":600,
			"command":"cat; exit 2"}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	harness.environment.exec_host().refuse_next_input();
	let outcome = harness.turn().await;
	assert!(outcome.journal.contains("hook did not get its input"), "{}", outcome.journal);
	assert!(!outcome.journal.contains("timed out"), "{}", outcome.journal);
}

/// More input than a pipe holds, for a hook that reads none of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_that_does_not_read_its_input_still_blocks() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","timeout":60,
			"command":"echo 'refused unread' >&2; exit 2"}]}]}}"#,
		true,
	)
	.approved();
	let command = format!("{BASH}; : {}", "x".repeat(300_000));
	let outcome = fixture.run(&command).await;
	assert!(!fixture.root.join("marker.txt").exists(), "the blocked bash never ran");
	assert!(outcome.journal.contains("refused unread"), "the hook's own verdict counts");
}

#[tokio::test]
async fn pre_tool_use_json_decision_block_blocks_the_mapped_tool() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Edit|Bash","hooks":[{"type":"command",
			"command":"printf '%s' '{\"decision\":\"block\",\"reason\":\"json says no\"}'"}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	eprintln!("DEBUGJOURNAL {}", outcome.journal);
	assert!(!fixture.root.join("marker.txt").exists(), "the blocked bash never ran");
	assert!(outcome.journal.contains("json says no"), "{}", outcome.journal);
}

#[tokio::test]
async fn post_tool_use_receives_the_tool_response_and_annotates_the_result() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/post.json\"; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PostToolUse\",\"additionalContext\":\"post-context-7\"}}'"}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	assert!(fixture.root.join("marker.txt").exists(), "PostToolUse never blocks");
	let input = read(&fixture.plugin_data().join("post.json"));
	let input: serde_json::Value = serde_json::from_str(&input).expect("stdin payload is JSON");
	assert_eq!(input["hook_event_name"], "PostToolUse");
	assert_eq!(input["tool_name"], "Bash");
	assert!(
		input["tool_response"].to_string().contains("hi-from-bash"),
		"the hook reads the tool's output: {input}"
	);
	assert!(
		outcome
			.requests
			.last()
			.is_some_and(|request| request.contains("post-context-7")),
		"the context annotates the result the model reads: {:?}",
		outcome.requests
	);
	assert_eq!(
		outcome.postures,
		[support::downgraded_default_yolo()],
		"the shipped default without a sandbox is reported once"
	);
}

#[tokio::test]
async fn user_prompt_submit_context_reaches_the_model_as_hook_context() {
	let fixture = Fixture::new(
		r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command",
			"command":"printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"UserPromptSubmit\",\"additionalContext\":\"prompt-context-42\"},\"systemMessage\":\"hello from hooky\"}'"}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	assert!(
		outcome.requests[0].contains("prompt-context-42"),
		"the first request carries the context: {:?}",
		outcome.requests
	);
	assert!(outcome.journal.contains("prompt-context-42"));
	assert!(
		outcome.journal.contains("hello from hooky"),
		"systemMessage is a hook notice: {}",
		outcome.journal
	);
}

/// Changed by the owner's decision of 2026-12-29 ("Default unclassified
/// PreToolUse hooks to block"): before it, this hook's timeout let the call
/// run. Only that assertion changed; the hook is still terminated at its
/// timeout and still reported.
#[tokio::test]
async fn a_hook_past_its_timeout_is_terminated_and_reported_and_blocks_the_call() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
			"command":"sleep 30; exit 2","timeout":1}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	assert!(!fixture.root.join("marker.txt").exists(), "an unclassified hook fails closed");
	assert!(
		outcome.elapsed < Duration::from_secs(20),
		"terminated at its timeout: {:?}",
		outcome.elapsed
	);
	assert!(outcome.journal.contains("timed out after 1000ms"), "{}", outcome.journal);
}

/// One `PreToolUse` hook on `Bash` running `command`, with extra handler
/// fields (`,"onFailure":"block"`).
fn guard(command: &str, extra: &str) -> String {
	let command = serde_json::to_string(command).expect("json string");
	format!(
		r#"{{"hooks":{{"PreToolUse":[{{"matcher":"Bash","hooks":[{{"type":"command","command":{command}{extra}}}]}}]}}}}"#
	)
}

/// Every way a hook command can end without a decision.
const FAILURES: [(&str, &str, &str); 9] = [
	("not found", "/nonexistent/omp-guard", "status code 127"),
	("not executable", "/etc/passwd", "status code 126"),
	("exit 1", "echo broke >&2; exit 1", "status code 1"),
	(
		"exit 1 with an allowing decision",
		r#"echo '{"decision":"approve"}'; exit 1"#,
		"status code 1",
	),
	("killed", "sh -c 'kill -9 $$'", "hook"),
	("invalid JSON", r#"echo '{"decision":}'"#, "invalid JSON output"),
	("cut-off JSON", r#"echo '{"decision":"block"'"#, "invalid JSON output"),
	(
		"unknown decision",
		r#"echo '{"hookSpecificOutput":{"permissionDecision":"denied"}}'"#,
		"invalid JSON output",
	),
	("timeout", "sleep 30", "timed out after 1000ms"),
];

#[tokio::test]
async fn a_failed_pre_tool_use_hook_blocks_whether_unclassified_or_declared_so() {
	for (how, command, cause) in FAILURES {
		for extra in [r#","timeout":1"#, r#","timeout":1,"onFailure":"block""#] {
			// Only the timeout case may race its own deadline.
			let extra = if how == "timeout" {
				extra.to_owned()
			} else {
				extra.replace(":1", ":60")
			};
			let fixture = Fixture::new(&guard(command, &extra), true).approved();
			let outcome = fixture.run(BASH).await;
			assert!(!fixture.root.join("marker.txt").exists(), "{how}{extra}: the tool ran");
			for part in ["hooky@m", "PreToolUse Bash", cause, "--revoke-command"] {
				assert!(outcome.journal.contains(part), "{how}: names {part}: {}", outcome.journal);
			}
		}
	}
}

#[tokio::test]
async fn a_hook_approved_as_continue_lets_the_call_run_with_a_warning() {
	for (how, command, _) in FAILURES {
		let timeout = if how == "timeout" { 1 } else { 60 };
		let extra = format!(r#","timeout":{timeout},"onFailure":"continue""#);
		let fixture = Fixture::new(&guard(command, &extra), true).approved();
		let outcome = fixture.run(BASH).await;
		assert!(fixture.root.join("marker.txt").exists(), "{how}: {}", outcome.journal);
		if !matches!(how, "exit 1 with an allowing decision" | "cut-off JSON" | "unknown decision") {
			assert!(outcome.journal.contains("did not stop the action"), "{how}: {}", outcome.journal);
		}
	}
	// Fail open covers failures only: its own refusal still counts.
	let extra = r#","onFailure":"continue""#;
	let fixture = Fixture::new(&guard("echo no >&2; exit 2", extra), true).approved();
	fixture.run(BASH).await;
	assert!(!fixture.root.join("marker.txt").exists(), "exit 2 is a decision");
}

/// The operator approved `exit 2` as a guard. Whatever then changes in the
/// plugin, the registry or the project, the call does not run until the
/// operator decides.
#[tokio::test]
async fn an_approved_guard_cannot_be_weakened_or_removed_without_the_operator() {
	const COMMAND: &str = "echo guarded >&2; exit 2";
	for (attempt, changed, diagnostics) in [
		("fail open", guard(COMMAND, r#","timeout":60,"onFailure":"continue""#), 0),
		("a shorter timeout", guard(COMMAND, r#","timeout":0.001"#), 0),
		("background", guard(COMMAND, r#","timeout":60,"async":true"#), 0),
		("another command", guard("true", r#","timeout":60"#), 0),
		("an unknown policy", guard(COMMAND, r#","timeout":60,"onFailure":"ignore""#), 1),
		("no hook", r#"{"hooks":{}}"#.to_owned(), 0),
		("a broken file", "{".to_owned(), 1),
	] {
		let fixture = Fixture::new(&guard(COMMAND, r#","timeout":60"#), true).approved();
		std::fs::write(fixture.plugin.join("hooks/hooks.json"), changed).expect("change");
		let harness = fixture
			.harness(BASH, Kind { diagnostics, ..Kind::default() })
			.await;
		let outcome = harness.turn().await;
		assert!(!fixture.root.join("marker.txt").exists(), "{attempt}: the tool ran");
		assert!(outcome.journal.contains("approved hook"), "{attempt}: {}", outcome.journal);
	}

	// A new plugin version, a disabled plugin, and an uninstalled one.
	let registry = |fixture: &Fixture| fixture.data.join("plugins").join(REGISTRY_FILE);
	for (attempt, from, to) in [
		("an update", r#""version":"1.0.0""#, r#""version":"1.0.1""#),
		("disabling", r#""enabled":true"#, r#""enabled":false"#),
		("uninstalling", "hooky@m", "other@m"),
	] {
		let fixture = Fixture::new(&guard(COMMAND, r#","timeout":60"#), true).approved();
		let path = registry(&fixture);
		let text = std::fs::read_to_string(&path).expect("registry");
		assert!(text.contains(from), "{attempt}: {text}");
		std::fs::write(&path, text.replace(from, to)).expect("registry");
		let outcome = fixture.run(BASH).await;
		assert!(!fixture.root.join("marker.txt").exists(), "{attempt}: the tool ran");
		assert!(outcome.journal.contains("approved hook"), "{attempt}: {}", outcome.journal);
	}
}

/// The refusal of a missing guard covers the calls the guard covered, not
/// every tool.
#[tokio::test]
async fn a_missing_guard_refuses_only_the_tools_it_matched() {
	let fixture = Fixture::new(&guard("exit 2", "").replace("Bash", "Read"), true).approved();
	std::fs::write(fixture.plugin.join("hooks/hooks.json"), r#"{"hooks":{}}"#).expect("change");
	fixture.run(BASH).await;
	assert!(fixture.root.join("marker.txt").exists(), "a Read guard says nothing about Bash");
}

/// Records the approval `omp ext trust` wrote before hooks had failure terms.
fn approve_without_terms(fixture: &Fixture) {
	let plugins =
		ClaudePlugins::resolve(&fixture.data, &fixture.root, None, WorkspaceTrust::Untrusted);
	for plugin in &plugins.plugins {
		for launch in plugin_launches(plugin) {
			let launch = launch.with_hook_terms(None);
			approve_launch(
				&fixture.data,
				&plugin.id,
				&plugin.version,
				&launch,
				Str::new_static("cli"),
			)
			.expect("persist approval");
		}
	}
}

/// omp's own approval policy decides about a call that the model makes itself.
#[tokio::test]
async fn a_hook_that_asks_leaves_the_models_own_call_to_the_approval_policy() {
	let asks = r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask"}}'"#;
	let fixture = Fixture::new(&guard(asks, ""), true).approved();
	let outcome = fixture.run(BASH).await;
	assert!(fixture.root.join("marker.txt").exists(), "{}", outcome.journal);
}

/// An extension may retarget a call to `bash@<owner>`, which runs `bash`.
#[tokio::test]
async fn a_guard_judges_a_call_retargeted_to_a_named_owner_of_its_tool() {
	let fixture = Fixture::new(&guard("echo guarded >&2; exit 2", ""), true).approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	for (name, refused) in [("bash", true), ("bash@core", true), ("read@core", false)] {
		let payload = serde_json::json!({
			"call_id": "c1", "target": {"name": name, "args": {}}, "args": {"command": "ls"},
		});
		let outcome = harness
			.lifecycle()
			.evaluate(HookEventId::HookEventToolCall, payload)
			.await;
		assert_eq!(outcome.is_err(), refused, "{name}: {outcome:?}");
	}
}

/// A hook whose command starts `omp` cannot trigger itself without end: at the
/// depth limit it fails without running, under its own failure policy.
#[tokio::test]
async fn a_hook_at_the_depth_limit_fails_without_running() {
	for (extra, runs) in [("", false), (r#","onFailure":"continue""#, true)] {
		let fixture =
			Fixture::new(&guard("echo $OMP_PLUGIN_HOOK_DEPTH > depth.txt", extra), true).approved();
		let kind = Kind { hook_depth: 3, ..Kind::default() };
		let outcome = fixture.harness(BASH, kind).await.turn().await;
		assert_eq!(fixture.root.join("marker.txt").exists(), runs, "{}", outcome.journal);
		assert!(!fixture.root.join("depth.txt").exists(), "the hook ran");
		assert!(outcome.journal.contains("levels of hooks"), "{}", outcome.journal);
	}
	let fixture =
		Fixture::new(&guard("echo $OMP_PLUGIN_HOOK_DEPTH > depth.txt", ""), true).approved();
	let kind = Kind { hook_depth: 2, ..Kind::default() };
	fixture.harness(BASH, kind).await.turn().await;
	assert_eq!(read(&fixture.root.join("depth.txt")).trim(), "3", "the command's own depth");
}

/// An approval from before hook terms never said that the hook may run in the
/// background, where it cannot refuse anything.
#[tokio::test]
async fn an_earlier_approval_does_not_cover_a_background_hook() {
	let fixture = Fixture::new(&guard("exit 2", r#","async":true"#), true);
	approve_without_terms(&fixture);
	assert_eq!(fixture.blocked().len(), 1, "asks again");
	let plugins =
		ClaudePlugins::resolve(&fixture.data, &fixture.root, None, WorkspaceTrust::Untrusted);
	assert!(HookMigration::pending(&plugins).is_none(), "nothing to carry over");
}

#[tokio::test]
async fn a_hook_approved_before_policies_blocks_and_is_named_once() {
	let resolve = |fixture: &Fixture| {
		ClaudePlugins::resolve(&fixture.data, &fixture.root, None, WorkspaceTrust::Untrusted)
	};
	let fixture = Fixture::new(&guard("exit 1", r#","timeout":60"#), true);
	approve_without_terms(&fixture);
	assert!(fixture.blocked().is_empty(), "the earlier approval still holds");
	fixture.run(BASH).await;
	assert!(!fixture.root.join("marker.txt").exists(), "its failure blocks now");

	let migration = HookMigration::pending(&resolve(&fixture)).expect("named");
	let text = migration.to_string();
	for part in [
		"hooky@m",
		"PreToolUse Bash",
		"timeout 60s",
		"--on-failure continue",
		"exit 127",
		"`jq`",
		"--revoke-command",
	] {
		assert!(text.contains(part), "names {part}: {text}");
	}
	assert!(HookMigration::pending(&resolve(&fixture)).is_some(), "looking changes nothing");
	let mut stderr = Vec::new();
	migration.announce(&fixture.data, &mut stderr);
	let line = String::from_utf8(stderr).expect("utf-8");
	assert_eq!(line, format!("warning: {text}\n"));
	assert!(HookMigration::pending(&resolve(&fixture)).is_none(), "shown once");
	assert!(fixture.blocked().is_empty(), "still approved");

	// An earlier approval never accepted a fail-open hook.
	let fixture = Fixture::new(&guard("exit 1", r#","onFailure":"continue""#), true);
	approve_without_terms(&fixture);
	fixture.run(BASH).await;
	assert!(!fixture.root.join("marker.txt").exists(), "the plugin cannot decide that alone");
}

/// The two ways out a refusal names, taken while the broken hook refuses every
/// `bash` call: neither needs a tool.
#[tokio::test]
async fn the_operator_can_mark_a_broken_hook_advisory_or_turn_it_off() {
	let sets = |fixture: &Fixture| {
		let plugins =
			ClaudePlugins::resolve(&fixture.data, &fixture.root, None, WorkspaceTrust::Untrusted);
		let paths = McpConfigPaths::new(&fixture.scratch.path().join("home/.o2"), &fixture.root);
		command_sets(PluginId::from_ref("hooky@m"), &plugins, &paths)
	};
	let broken = || Fixture::new(&guard("exit 1", ""), true).approved();
	let plugin = PluginId::from_ref("hooky@m");

	let advisory = broken();
	advisory.run(BASH).await;
	assert!(!advisory.root.join("marker.txt").exists(), "locked");
	let current = sets(&advisory);
	let digest = current[0].command_digest(&current[0].launches[0]);
	approve_commands_as(
		&advisory.data,
		&current,
		plugin,
		CommandSelection::Digests(&[digest]),
		Str::new_static("cli"),
		Some(HookFailurePolicy::Continue),
		&[digest],
	)
	.expect("mark advisory");
	let outcome = advisory.rerun(BASH).await;
	assert!(advisory.root.join("marker.txt").exists(), "advisory: {}", outcome.journal);
	assert!(outcome.journal.contains("did not stop the action"), "{}", outcome.journal);

	let off = broken();
	off.run(BASH).await;
	assert!(!off.root.join("marker.txt").exists(), "locked");
	assert_eq!(withdraw_command(&off.data, &sets(&off), plugin, &digest).expect("withdraw"), 1);
	off.rerun(BASH).await;
	assert!(off.root.join("marker.txt").exists(), "turned off");

	// Approving a changed guard replaces the one it stands for.
	let updated = broken();
	let changed = guard("exit 0", "");
	std::fs::write(updated.plugin.join("hooks/hooks.json"), changed).expect("change");
	let approve = |confirmed: &[Hash32]| {
		approve_commands_as(
			&updated.data,
			&sets(&updated),
			plugin,
			CommandSelection::All,
			Str::new_static("cli"),
			None,
			confirmed,
		)
	};
	let refused = approve(&[]).expect_err("nobody confirmed that the old guard goes");
	assert!(refused.to_string().contains(&digest.to_string()), "{refused}");
	approve(&[digest]).expect("approve the change");
	updated.run(BASH).await;
	assert!(updated.root.join("marker.txt").exists(), "the new guard decides");
}

/// Cancelling the turn ends its hooks too; that is not a failing hook.
#[tokio::test]
async fn a_cancelled_turn_leaves_no_hook_refusal() {
	let fixture =
		Fixture::new(&guard(r#"echo up > "$CLAUDE_PLUGIN_DATA/up"; sleep 30; exit 1"#, ""), true)
			.approved();
	let started = fixture.plugin_data().join("up");
	let mut harness = fixture.harness(BASH, Kind::default()).await;
	let cancel = tokio_util::sync::CancellationToken::new();
	let turn = harness.kernel.run_turn(
		&mut harness.session,
		TurnInput { text: Str::new_static("run it"), attachments: Vec::new() },
		RunControl::new(cancel.clone(), None),
	);
	let stop = async {
		written(&started).await;
		cancel.cancel();
	};
	let (settled, ()) =
		tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(turn, stop) })
			.await
			.expect("a cancelled turn does not wait for its hook");
	drop(settled);
	let outcome = harness.finish(Duration::ZERO);
	assert!(!fixture.root.join("marker.txt").exists(), "the cancelled call never ran");
	assert!(!outcome.journal.contains("--revoke-command"), "{}", outcome.journal);
	assert!(!outcome.journal.contains("hook failed"), "{}", outcome.journal);
}

#[tokio::test]
async fn a_disabled_plugin_contributes_no_hooks() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command",
			"command":"touch \"$CLAUDE_PLUGIN_DATA/ran\"; exit 2"}]}]}}"#,
		false,
	);
	let outcome = fixture.run(BASH).await;
	assert!(!outcome.installed, "no enabled plugin, no hook host");
	assert!(fixture.root.join("marker.txt").exists(), "nothing blocked the call");
	assert!(!fixture.plugin_data().join("ran").exists(), "the hook never ran");
}

#[tokio::test]
async fn commands_run_in_the_in_process_shell_with_the_plugin_root_expanded_and_exported() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
			"command":"printf '%s|%s|%s|%s' \"${CLAUDE_PLUGIN_ROOT}\" \"$CLAUDE_PLUGIN_ROOT\" \"$(type -t cat)\" \"$(pwd):$PWD\" > \"${CLAUDE_PLUGIN_ROOT}/env.txt\""},
			{"type":"command","command":"touch","args":["${CLAUDE_PLUGIN_ROOT}/it's exec form.txt"]}]}]}}"#,
		true,
	)
	.approved();
	fixture.run(BASH).await;
	let root = std::fs::canonicalize(&fixture.plugin).expect("plugin root");
	let workspace = std::fs::canonicalize(&fixture.root).expect("workspace");
	assert!(
		root.join("it's exec form.txt").exists(),
		"exec form expands `${{CLAUDE_PLUGIN_ROOT}}` in args and keeps each arg one word"
	);
	let recorded = read(&root.join("env.txt"));
	let fields = recorded.split('|').collect::<Vec<_>>();
	assert_eq!(fields.len(), 4, "{recorded}");
	assert_eq!(fields[0], root.to_string_lossy(), "`${{CLAUDE_PLUGIN_ROOT}}` is expanded");
	assert_eq!(fields[1], root.to_string_lossy(), "`CLAUDE_PLUGIN_ROOT` is exported");
	assert_eq!(
		fields[2], "builtin",
		"omp's in-process interpreter (builtin coreutils) ran the hook"
	);
	let workspace = workspace.to_string_lossy();
	assert_eq!(fields[3], format!("{workspace}:{workspace}"), "the hook runs in the project root");
}

#[tokio::test]
async fn a_blocking_stop_hook_continues_the_loop_with_its_reason() {
	let fixture = Fixture::new(
		r#"{"hooks":{"Stop":[{"hooks":[{"type":"command",
			"command":"if [ -f \"$CLAUDE_PLUGIN_DATA/once\" ]; then exit 0; fi; touch \"$CLAUDE_PLUGIN_DATA/once\"; echo 'run the tests first' >&2; exit 2"}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture.run(BASH).await;
	assert_eq!(outcome.requests.len(), 3, "the stop was blocked once: {:?}", outcome.requests);
	assert!(
		outcome.requests[2].contains("run the tests first"),
		"the continuation carries the reason: {:?}",
		outcome.requests
	);
}

const GUARD: &str = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
	"command":"touch \"$CLAUDE_PLUGIN_DATA/ran\"; echo 'guarded' >&2; exit 2"}]}]}}"#;

#[tokio::test]
async fn an_unapproved_hook_is_never_registered_and_is_named() {
	let fixture = Fixture::new(GUARD, true);
	let blocked = fixture.blocked();
	let [hook] = &blocked[..] else {
		panic!("the hook awaits approval: {blocked:?}");
	};
	assert_eq!(hook.kind, PluginLaunchKind::Hook);
	assert_eq!(hook.plugin, "hooky@m");
	assert_eq!(hook.server, "PreToolUse Bash", "the notice names the event and matcher");
	let notice = hook.to_string();
	assert!(notice.contains(r#"would run `touch "$CLAUDE_PLUGIN_DATA/ran";"#), "{notice}");
	assert!(
		notice.contains(&format!("omp ext trust hooky@m --approve-command {}", hook.digest)),
		"{notice}"
	);

	let outcome = fixture.run(BASH).await;
	assert!(!outcome.installed, "no approved hook, no hook host");
	assert!(fixture.root.join("marker.txt").exists(), "nothing blocked the call");
	assert!(!fixture.plugin_data().join("ran").exists(), "the hook never ran");
	assert!(!outcome.journal.contains("guarded"), "{}", outcome.journal);
}

#[tokio::test]
async fn an_approved_hook_is_asked_again_when_its_command_or_trigger_changes() {
	// Every other test here runs an approved hook.
	let fixture = Fixture::new(GUARD, true).approved();
	assert!(fixture.blocked().is_empty());

	// Widening the matcher changes when the command runs: asked again.
	let widened = GUARD.replace(r#""matcher":"Bash""#, r#""matcher":"Bash|Edit""#);
	std::fs::write(fixture.plugin.join("hooks/hooks.json"), &widened).expect("widen");
	assert_eq!(
		fixture
			.blocked()
			.iter()
			.map(|blocked| blocked.server.as_str())
			.collect::<Vec<_>>(),
		["PreToolUse Bash|Edit"]
	);

	// A changed command is a new approval; the old one admits nothing.
	let changed = GUARD.replace("guarded", "changed");
	std::fs::write(fixture.plugin.join("hooks/hooks.json"), &changed).expect("change");
	assert_eq!(fixture.blocked().len(), 1);
	let outcome = fixture.run(BASH).await;
	// Owner's decision of 2026-12-29: before it, the call then ran unguarded.
	assert!(outcome.installed, "the approved guard is still required");
	assert!(!fixture.root.join("marker.txt").exists(), "no call without the approved guard");
	assert!(!fixture.plugin_data().join("ran").exists(), "the changed hook never ran");
}

#[tokio::test]
async fn session_end_runs_once_at_the_end_with_its_payload_and_cannot_outlive_the_budget() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","timeout":60,
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/end.json\"; echo end >> \"$CLAUDE_PLUGIN_DATA/ends\"; sleep 30"}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	assert!(harness.installed);
	let started = Instant::now();
	harness
		.lifecycle()
		.session_shutdown(&SessionShutdown::new(&harness.session, ShutdownReason::UserExit))
		.await;
	let waited = started.elapsed();
	assert!(
		waited < omp_agent::SESSION_SHUTDOWN_BUDGET + Duration::from_secs(2),
		"a hook sleeping past the budget does not hold the end: {waited:?}"
	);
	let input = json(&read(&fixture.plugin_data().join("end.json")));
	assert_eq!(input["hook_event_name"], "SessionEnd");
	assert_eq!(input["reason"], "prompt_input_exit");
	assert_eq!(input["session_id"], "hooks");
	assert!(
		input["transcript_path"]
			.as_str()
			.is_some_and(|path| path.ends_with("hooks.oms")),
		"{input}"
	);
	let root = std::fs::canonicalize(&fixture.root).expect("root");
	assert_eq!(input["cwd"], root.to_string_lossy().as_ref());
	assert_eq!(read(&fixture.plugin_data().join("ends")), "end\n", "it ran exactly once");
	drop(harness);
}

#[tokio::test]
async fn a_switch_ends_the_session_as_clear_and_the_host_follows_the_next_session() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","timeout":60,
			"command":"cat >> \"$CLAUDE_PLUGIN_DATA/ends.jsonl\"; echo >> \"$CLAUDE_PLUGIN_DATA/ends.jsonl\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture
		.harness(BASH, Kind { shutdown_budget: None, ..Kind::default() })
		.await;
	let next_path = fixture.scratch.path().join("next.oms");
	let next = Session::create(&next_path, ComponentRegistry::standard()).expect("next session");
	let lifecycle = harness.lifecycle();
	lifecycle
		.session_switch(&harness.session, &next, Some(SwitchReason::New))
		.await;
	lifecycle
		.session_switch(&next, &harness.session, Some(SwitchReason::Resume))
		.await;
	let written = read(&fixture.plugin_data().join("ends.jsonl"));
	let ends = written
		.lines()
		.filter(|line| !line.trim().is_empty())
		.map(json)
		.collect::<Vec<_>>();
	assert_eq!(ends.len(), 2, "the file as it is: {written:?}");
	assert_eq!(ends[0]["reason"], "clear", "`/new` is Claude Code's `/clear`");
	assert_eq!(ends[0]["session_id"], "hooks");
	assert_eq!(ends[1]["reason"], "resume");
	assert_eq!(ends[1]["session_id"], "next", "the host followed the switch");
	assert!(
		ends[1]["transcript_path"]
			.as_str()
			.is_some_and(|path| path.ends_with("next.oms")),
		"{:?}",
		ends[1]
	);
	drop(harness);
}

/// A switch away from a session that already ended (ACP `session/close`)
/// runs no second `SessionEnd`, yet the host still follows it: a later hook
/// names the next session. The plugin declares no `SessionEnd` hook, so the
/// host never sees `session_shutdown` at all.
#[tokio::test]
async fn the_host_follows_every_switch_even_when_no_session_end_runs() {
	let fixture = Fixture::new(
		r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/prompt.json\""}]}]}}"#,
		true,
	)
	.approved();
	let mut harness = fixture.harness(BASH, Kind::default()).await;
	assert!(harness.installed);
	let next_path = fixture.scratch.path().join("next.oms");
	let next = Session::create(&next_path, ComponentRegistry::standard()).expect("next session");
	harness
		.lifecycle()
		.session_switch(&harness.session, &next, None)
		.await;
	harness.session = next;
	harness.run_turn().await;
	let input = json(&read(&fixture.plugin_data().join("prompt.json")));
	assert_eq!(input["hook_event_name"], "UserPromptSubmit");
	assert_eq!(input["session_id"], "next", "the host followed the switch: {input}");
	assert!(
		input["transcript_path"]
			.as_str()
			.is_some_and(|path| path.ends_with("next.oms")),
		"{input}"
	);
	drop(harness);
}

#[tokio::test]
async fn a_session_end_matcher_filters_on_the_reason() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionEnd":[{"matcher":"clear","hooks":[{"type":"command",
			"command":"touch \"$CLAUDE_PLUGIN_DATA/cleared\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	harness
		.lifecycle()
		.session_shutdown(&SessionShutdown::new(&harness.session, ShutdownReason::Signal))
		.await;
	assert!(!fixture.plugin_data().join("cleared").exists(), "a signal is `other`, not `clear`");
	drop(harness);
}

#[tokio::test]
async fn stop_failure_runs_when_a_turn_fails_on_a_provider_error() {
	let fixture = Fixture::new(
		r#"{"hooks":{"StopFailure":[{"matcher":"rate_limit","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/failure.json\""}]}],
			"Stop":[{"hooks":[{"type":"command","command":"touch \"$CLAUDE_PLUGIN_DATA/stopped\""}]}]}}"#,
		true,
	)
	.approved();
	let mut harness = fixture
		.harness(BASH, Kind { fail: Some(ErrorKind::RateLimited), ..Kind::default() })
		.await;
	harness.run_turn().await;
	let input = json(&written(&fixture.plugin_data().join("failure.json")).await);
	assert_eq!(input["hook_event_name"], "StopFailure");
	assert_eq!(input["error"], "rate_limit");
	assert_eq!(input["error_details"], "rate_limited");
	assert!(!fixture.plugin_data().join("stopped").exists(), "StopFailure runs instead of Stop");
	drop(harness);
}

#[tokio::test]
async fn post_compact_and_notification_run_at_their_observations() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PostCompact":[{"matcher":"manual","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/compact.json\""}]}],
			"Notification":[{"matcher":"permission_prompt","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/notification.json\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	let lifecycle = harness.lifecycle();
	// The payloads the compaction Director and the approval route publish.
	lifecycle
		.notify(
			HookEventId::HookEventCompactionDone,
			serde_json::json!({
				"preparation_id": "1", "tiers_run": ["local"], "from_extension": null,
				"tokens_before": 10, "tokens_after": 2, "first_kept_id": "1", "epoch": 1,
				"summary_bytes": 7, "warning": null, "reason": "manual", "summary": "summary",
			}),
		)
		.expect("notify");
	lifecycle
		.notify(
			HookEventId::HookEventToolApprovalRequested,
			serde_json::json!({
				"call_id": "bash-1", "ticket_id": 1,
				"target": {"kind": "core", "name": "rm -rf build", "rev": "", "args": {}},
				"reasons": ["run `rm -rf build`"], "requested_by": "user",
			}),
		)
		.expect("notify");
	let compact = json(&written(&fixture.plugin_data().join("compact.json")).await);
	assert_eq!(compact["hook_event_name"], "PostCompact");
	assert_eq!(compact["trigger"], "manual");
	assert_eq!(compact["compact_summary"], "summary");
	let notification = json(&written(&fixture.plugin_data().join("notification.json")).await);
	assert_eq!(notification["hook_event_name"], "Notification");
	assert_eq!(notification["notification_type"], "permission_prompt");
	assert!(
		notification["message"]
			.as_str()
			.is_some_and(|message| message.contains("rm -rf build")),
		"{notification}"
	);
	drop(harness);
}

#[tokio::test]
async fn subagent_start_runs_on_a_subagents_first_prompt_and_opens_its_context() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SubagentStart":[{"matcher":"reviewer","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/start.json\"; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"SubagentStart\",\"additionalContext\":\"subagent-context-9\"}}'"}]}],
			"UserPromptSubmit":[{"hooks":[{"type":"command","command":"touch \"$CLAUDE_PLUGIN_DATA/prompted\""}]}]}}"#,
		true,
	)
	.approved();
	let outcome = fixture
		.harness(BASH, Kind { subagent: Some("reviewer"), ..Kind::default() })
		.await
		.turn()
		.await;
	let input = json(&read(&fixture.plugin_data().join("start.json")));
	assert_eq!(input["hook_event_name"], "SubagentStart");
	assert_eq!(input["agent_type"], "reviewer");
	assert_eq!(input["agent_id"], "hooks");
	assert!(
		outcome.requests[0].contains("subagent-context-9"),
		"the subagent's first request carries the context: {:?}",
		outcome.requests
	);
	assert!(
		!fixture.plugin_data().join("prompted").exists(),
		"prompt events stay with the main session"
	);
}

const ENDING: &str = r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command",
	"command":"touch \"$CLAUDE_PLUGIN_DATA/ended\""}]}],
	"PostCompact":[{"hooks":[{"type":"command","command":"touch \"$CLAUDE_PLUGIN_DATA/compacted\""}]}]}}"#;

#[tokio::test]
async fn newly_mapped_events_still_need_the_operators_approval() {
	let fixture = Fixture::new(ENDING, true);
	let mut blocked = fixture
		.blocked()
		.iter()
		.map(|blocked| blocked.server.to_string())
		.collect::<Vec<_>>();
	blocked.sort();
	assert_eq!(blocked, ["PostCompact", "SessionEnd"]);
	let harness = fixture.harness(BASH, Kind::default()).await;
	assert!(!harness.installed, "no approved hook, no hook host");
	harness
		.lifecycle()
		.session_shutdown(&SessionShutdown::new(&harness.session, ShutdownReason::UserExit))
		.await;
	assert!(!fixture.plugin_data().join("ended").exists(), "the unapproved hook never ran");
	drop(harness);
}

#[tokio::test]
async fn an_unsupported_event_is_named_once_per_plugin() {
	// The same unsupported event in the hooks file and the manifest.
	let fixture = Fixture::new(
		r#"{"hooks":{"CwdChanged":[{"hooks":[{"type":"command","command":"a"}]}],
			"PostToolBatch":[{"hooks":[{"type":"command","command":"b"}]}]}}"#,
		true,
	);
	std::fs::create_dir_all(fixture.plugin.join(".claude-plugin")).expect("manifest dir");
	std::fs::write(
		fixture.plugin.join(".claude-plugin/plugin.json"),
		r#"{"name":"hooky","hooks":{"CwdChanged":[{"hooks":[{"type":"command","command":"c"}]}]}}"#,
	)
	.expect("manifest");
	let plugins =
		ClaudePlugins::resolve(&fixture.data, &fixture.root, None, WorkspaceTrust::Untrusted);
	let unsupported = plugins
		.unsupported_hook_events()
		.map(ToString::to_string)
		.collect::<Vec<_>>();
	assert_eq!(unsupported.len(), 2, "{unsupported:?}");
	for (event, notice) in ["CwdChanged", "PostToolBatch"].iter().zip(&unsupported) {
		assert!(
			notice.contains("plugin `hooky@m`")
				&& notice.contains(event)
				&& notice.contains("not supported by omp; this hook will not run"),
			"{notice}"
		);
	}
	assert!(fixture.blocked().is_empty(), "an unsupported hook is never a launch awaiting approval");
}

/// The JSON lines a hook appended to `path`.
fn lines(path: &Path) -> Vec<serde_json::Value> {
	read(path)
		.lines()
		.filter(|line| !line.trim().is_empty())
		.map(json)
		.collect()
}

#[tokio::test]
async fn session_start_runs_on_every_start_with_the_source_that_started_it() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command",
			"command":"cat >> \"$CLAUDE_PLUGIN_DATA/starts.jsonl\"; echo >> \"$CLAUDE_PLUGIN_DATA/starts.jsonl\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	let root = std::fs::canonicalize(&fixture.root).expect("root");
	let next =
		Session::create(fixture.scratch.path().join("next.oms"), ComponentRegistry::standard())
			.expect("next session");
	let lifecycle = harness.lifecycle();
	lifecycle
		.session_start(&SessionStart::launch(&harness.session, &root))
		.await
		.expect("launch");
	for reason in
		[SwitchReason::New, SwitchReason::Resume, SwitchReason::Fork, SwitchReason::Handoff]
	{
		lifecycle
			.session_switch(&harness.session, &next, Some(reason))
			.await;
		lifecycle
			.session_start(&SessionStart::switched(&harness.session, &next, reason, &root))
			.await
			.expect("switched start");
	}
	let starts = lines(&fixture.plugin_data().join("starts.jsonl"));
	let sources = starts
		.iter()
		.map(|start| start["source"].as_str().unwrap_or_default())
		.collect::<Vec<_>>();
	assert_eq!(sources, ["startup", "clear", "resume", "fork", "resume"], "{starts:?}");
	assert_eq!(starts[0]["session_id"], "hooks");
	assert_eq!(starts[1]["hook_event_name"], "SessionStart");
	assert_eq!(starts[1]["session_id"], "next", "the host serves the started session");
	drop(harness);
}

#[tokio::test]
async fn a_finished_print_run_ends_its_session_as_other() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionEnd":[{"matcher":"other","hooks":[{"type":"command","timeout":60,
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/end.json\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture
		.harness(BASH, Kind { shutdown_budget: None, ..Kind::default() })
		.await;
	harness
		.lifecycle()
		.session_shutdown(&SessionShutdown::new(&harness.session, ShutdownReason::Completed))
		.await;
	let input = json(&read(&fixture.plugin_data().join("end.json")));
	assert_eq!(input["reason"], "other", "a finished `-p` run is no user exit: {input}");
	drop(harness);
}

#[tokio::test]
async fn post_model_switch_runs_on_a_model_change_and_never_on_a_thinking_one() {
	let fixture = Fixture::new(
		r#"{"hooks":{"PostModelSwitch":[{"matcher":".*opus.*","hooks":[{"type":"command",
			"command":"cat >> \"$CLAUDE_PLUGIN_DATA/switches.jsonl\"; echo >> \"$CLAUDE_PLUGIN_DATA/switches.jsonl\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture.harness(BASH, Kind::default()).await;
	let lifecycle = harness.lifecycle();
	let change = |from: &str, to: &str, reason: &str, thinking: Option<&str>| {
		let model = |key: &str| {
			let (provider, model) = key.split_once('/').expect("catalog key");
			serde_json::json!({"provider": provider, "api": "", "model": model})
		};
		serde_json::json!({
			"from_model": model(from), "to_model": model(to), "role": "default",
			"reason": reason, "previous_thinking": "high", "thinking": thinking,
		})
	};
	let path = fixture.plugin_data().join("switches.jsonl");
	// One observation at a time: each hook appends its line before the next
	// change is published. A hook appends its payload and then, in a second
	// command, the newline that ends the line, so only terminated lines count
	// as observed: counting the unterminated one would publish the next change
	// while this hook's newline is still pending, and the two payloads would
	// share a line.
	let publish = async |payload: serde_json::Value, expected: usize| {
		lifecycle
			.notify(HookEventId::HookEventModelChanged, payload)
			.expect("notify");
		let deadline = Instant::now() + Duration::from_secs(30);
		loop {
			let text = read(&path);
			let terminated = text.rfind('\n').map_or("", |end| &text[..end]);
			if terminated
				.lines()
				.filter(|line| !line.trim().is_empty())
				.count() >= expected
			{
				break;
			}
			assert!(Instant::now() < deadline, "switch {expected} reaches the hook");
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	};
	// Thinking only: the model repeats, so no switch; nor does a target the
	// matcher filters out.
	lifecycle
		.notify(
			HookEventId::HookEventModelChanged,
			change("anthropic/claude-opus-5", "anthropic/claude-opus-5", "user", Some("low")),
		)
		.expect("notify");
	lifecycle
		.notify(
			HookEventId::HookEventModelChanged,
			change("anthropic/claude-opus-5", "openai/gpt-9", "user", Some("high")),
		)
		.expect("notify");
	publish(change("openai/gpt-9", "anthropic/claude-opus-5", "user", Some("medium")), 1).await;
	publish(change("anthropic/claude-opus-5", "bedrock/claude-opus-5", "fallback", None), 2).await;
	tokio::time::sleep(Duration::from_millis(500)).await;
	let switches = lines(&path);
	assert_eq!(switches.len(), 2, "{switches:?}");
	assert_eq!(switches[0]["hook_event_name"], "PostModelSwitch");
	assert_eq!(switches[0]["source"], "user_request");
	assert_eq!(switches[0]["from_model"], "gpt-9");
	assert_eq!(switches[0]["to_model"], "claude-opus-5");
	assert_eq!(switches[0]["effort"], serde_json::json!({"level": "medium"}));
	assert_eq!(switches[1]["source"], "automatic", "a fallback is omp's own switch");
	assert_eq!(switches[1]["from_model"], "claude-opus-5");
	assert_eq!(switches[1]["to_model"], "claude-opus-5");
	assert!(switches[1].get("effort").is_none(), "no reasoning request: {:?}", switches[1]);
	drop(harness);
}

#[tokio::test]
async fn idle_prompt_raises_once_a_run_end_stays_quiet_and_is_withdrawn_by_a_switch() {
	let fixture = Fixture::new(
		r#"{"hooks":{"Notification":[{"matcher":"idle_prompt","hooks":[{"type":"command",
			"command":"cat >> \"$CLAUDE_PLUGIN_DATA/idle.jsonl\"; echo >> \"$CLAUDE_PLUGIN_DATA/idle.jsonl\""}]}]}}"#,
		true,
	)
	.approved();
	let wait = Duration::from_millis(400);
	let harness = fixture
		.harness(BASH, Kind { idle_prompt: Some(wait), ..Kind::default() })
		.await;
	let lifecycle = harness.lifecycle();
	let run_end = serde_json::json!({
		"submission_id": "1",
		"summary": {"committed_turns": 1, "interrupted": false, "stop": "completed"},
		"continued": false, "error": null, "error_kind": null, "assistant_text": "done",
	});
	let path = fixture.plugin_data().join("idle.jsonl");
	// A switch inside the wait withdraws it.
	lifecycle
		.notify(HookEventId::HookEventAgentEnd, run_end.clone())
		.expect("notify");
	let next =
		Session::create(fixture.scratch.path().join("next.oms"), ComponentRegistry::standard())
			.expect("next session");
	lifecycle.session_switched(&next);
	tokio::time::sleep(wait * 3).await;
	assert!(lines(&path).is_empty(), "a switched-away run end raises nothing");
	// A quiet run end raises it once the wait passed.
	let ended = Instant::now();
	lifecycle
		.notify(HookEventId::HookEventAgentEnd, run_end)
		.expect("notify");
	let idle = json(&written(&path).await);
	assert!(ended.elapsed() >= wait, "not before the wait");
	assert_eq!(idle["hook_event_name"], "Notification");
	assert_eq!(idle["notification_type"], "idle_prompt");
	assert_eq!(idle["session_id"], "next");
	drop(harness);
}

#[tokio::test]
async fn agent_completed_runs_when_a_subagents_run_ends() {
	let fixture = Fixture::new(
		r#"{"hooks":{"Notification":[{"matcher":"agent_completed","hooks":[{"type":"command",
			"command":"cat > \"$CLAUDE_PLUGIN_DATA/completed.json\""}]}]}}"#,
		true,
	)
	.approved();
	let mut harness = fixture
		.harness(BASH, Kind {
			subagent: Some("reviewer"),
			idle_prompt: Some(Duration::from_millis(1)),
			..Kind::default()
		})
		.await;
	harness.run_turn().await;
	let completed = json(&written(&fixture.plugin_data().join("completed.json")).await);
	assert_eq!(completed["notification_type"], "agent_completed");
	assert_eq!(completed["agent_type"], "reviewer");
	assert_eq!(completed["agent_id"], "hooks");
	assert_eq!(completed["summary"], "done");
	drop(harness);
}

#[tokio::test]
async fn a_session_end_past_a_zero_shutdown_budget_is_dropped_and_the_switch_goes_on() {
	let fixture = Fixture::new(
		r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command",
			"command":"cat >> \"$CLAUDE_PLUGIN_DATA/ends.jsonl\"; echo >> \"$CLAUDE_PLUGIN_DATA/ends.jsonl\""}]}]}}"#,
		true,
	)
	.approved();
	let harness = fixture
		.harness(BASH, Kind { shutdown_budget: Some(Duration::ZERO), ..Kind::default() })
		.await;
	let next_path = fixture.scratch.path().join("next.oms");
	let next = Session::create(&next_path, ComponentRegistry::standard()).expect("next session");
	harness
		.lifecycle()
		.session_switch(&harness.session, &next, Some(SwitchReason::New))
		.await;
	assert_eq!(
		read(&fixture.plugin_data().join("ends.jsonl")),
		"",
		"a zero budget ends the wait before the hook can start"
	);
	drop(harness);
}
