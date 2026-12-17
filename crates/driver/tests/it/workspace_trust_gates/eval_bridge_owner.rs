//! ADR 0006 R3: a composed kernel's eval bridge parent is bound under the
//! owner its dispatcher later sends.
//!
//! `compose_kernel` binds the parent under the journal file stem; the
//! dispatcher names the session by a digest of the journal path. Every eval
//! cell asks the bridge for its runtime snapshot under the dispatcher's name,
//! so a cell of a composed kernel fails before it runs a line, with "eval
//! bridge parent session is not bound for this owner". The environment tests
//! bind and look up one invented name, which is how this stayed unseen.
//!
//! The model is scripted and the dispatcher, environment and eval worker are
//! the production ones: only the inference upstream is a fake.
use std::{path::Path, sync::Arc, time::Duration};

use omp_agent::{ApprovalDecision, ApprovalScope, ApprovalSource, KernelEvent, Up};
use tokio::time::timeout;

use super::*;

const NOT_BOUND: &str = "eval bridge parent session is not bound for this owner";

/// A gateway whose registry declares `py_eval`, so the model may call it.
///
/// It declares `read` too: a cell's nested `tool.read` call is held to the
/// roster the kernel advertises, so the kernel and the gateway must both know
/// the tool.
async fn gateway_with_py_eval(scratch: &Path) -> Gateway {
	let mut registry = omp_tool::Registry::new();
	for spec in [
		omp_tools::eval::py_eval_spec(),
		omp_tools::read::spec(omp_tools::read::ReadPolicy::default()),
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
			.expect("declare a tool for gateway projection");
	}
	Gateway::start_with_tool_support(scratch, Arc::new(registry), true).await
}

/// Scripts one model turn that calls `py_eval` with `code`.
fn call_py_eval(gateway: &Gateway, call_id: &'static str, code: &str) {
	let args = serde_json::json!({ "code": code });
	let call = ToolCall {
		id:        ToolCallId::from(call_id),
		name:      Str::new_static("py_eval"),
		arguments: omp_ai::OpaqueJson::new(args.clone()),
	};
	gateway.fake.push(FakeScript::chat(vec![
		Ok(ChatEvent::ToolCallStarted { index: 0, id: call.id.clone(), name: call.name.clone() }),
		Ok(ChatEvent::ToolArgumentsDelta {
			index: 0,
			bytes: bytes::Bytes::from(serde_json::to_vec(&args).expect("arguments")),
		}),
		Ok(ChatEvent::ToolCallReady { index: 0, call }),
		Ok(ChatEvent::Completed(Completion {
			reason:  FinishReason::ToolCalls,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		})),
	]));
}

/// Whether `value` holds `"result": expected` at any depth.
fn holds_result(value: &serde_json::Value, expected: i64) -> bool {
	match value {
		serde_json::Value::Object(map) => {
			map.get("result").and_then(serde_json::Value::as_i64) == Some(expected)
				|| map.values().any(|child| holds_result(child, expected))
		},
		serde_json::Value::Array(items) => items.iter().any(|child| holds_result(child, expected)),
		_ => false,
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_composed_kernel_runs_an_eval_cell_under_its_own_dispatcher_owner() {
	let workspace = Workspace::new();
	let gateway = gateway_with_py_eval(workspace.home.parent().expect("scratch")).await;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await;
	let approver = approve_everything(&mut kernel);

	call_py_eval(&gateway, "eval-cell-1", "1 + 1");
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "evaluate one plus one").await;
	approver.abort();

	let journal = journal_text(&session);
	assert_no_unbound_owner(&journal);
	assert!(
		journal.iter().any(|data| {
			serde_json::from_str::<serde_json::Value>(data).is_ok_and(|value| holds_result(&value, 2))
		}),
		"the cell's result reached the journal:\n{}",
		journal.join("\n")
	);
}

/// A cell's nested `tool.read` is a bridged native call: the bridge freezes the
/// cell's runtime under its owner, then serves the call from the kernel's own
/// registry. The marker reaches the cell only if both steps ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eval_cell_of_a_composed_kernel_calls_a_bridged_native_tool() {
	let workspace = Workspace::new();
	write(&workspace.project.join("bridged.txt"), "bridged-native-marker\n");
	let gateway = gateway_with_py_eval(workspace.home.parent().expect("scratch")).await;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await;
	let approver = approve_everything(&mut kernel);

	call_py_eval(
		&gateway,
		"eval-cell-2",
		"7 if 'bridged-native-marker' in str(tool.read(path='bridged.txt')) else 0",
	);
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "read a file from a cell").await;
	approver.abort();

	let journal = journal_text(&session);
	assert_no_unbound_owner(&journal);
	assert!(
		journal.iter().any(|data| {
			serde_json::from_str::<serde_json::Value>(data).is_ok_and(|value| holds_result(&value, 7))
		}),
		"the nested native call ran and its content reached the cell:\n{}",
		journal.join("\n")
	);
}

/// A tool a cell defines is forwarded to a workpool worker under the eval owner
/// the scheduler holds: the session's principal, the name the dispatcher sent
/// with the defining cell. A worker's own kernel would call real inference, so
/// this drives the seam a worker's registry forwards through: describe the
/// handler, host it, and call it from a registry that is not the cell's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_eval_defined_tool_of_a_composed_kernel_is_forwarded_under_its_eval_owner() {
	use futures::StreamExt as _;

	let workspace = Workspace::new();
	let gateway = gateway_with_py_eval(workspace.home.parent().expect("scratch")).await;
	let (mut kernel, mut session) = compose_eval_kernel(&workspace, &gateway).await;
	let approver = approve_everything(&mut kernel);

	call_py_eval(
		&gateway,
		"eval-cell-3",
		"@tool\ndef echo(text: str):\n    return 'forwarded:' + text\n",
	);
	gateway.answer("Done.");
	run_turn(&mut kernel, &mut session, "define a tool in a cell").await;
	approver.abort();
	assert_no_unbound_owner(&journal_text(&session));

	let eval = kernel.inference().environment().eval_control();
	let owner = omp_journal::session_principal(session.journal_path());
	let roster = eval
		.describe_tools(owner.as_str(), &[Str::new_static("echo")], CancellationToken::new())
		.await
		.expect("the defined tool is described under the eval owner");
	let worker = omp_tool::Registry::new();
	eval
		.host_tools(&worker, &owner, &roster)
		.expect("host the forwarded tool");
	let (feed, params) = omp_tool::IncomingParams::channel();
	feed
		.args_committed(Str::new_static(r#"{"text":"hi"}"#))
		.expect("forwarded call stays live");
	let mut forwarded = worker
		.invoke("echo", params)
		.expect("forwarded tool resolves");
	let mut verdict = None;
	while let Some(event) = forwarded.next().await {
		if let omp_tool::ErasedEv::Done(omp_tool::ErasedOutcome::Done { verdict: json, .. }) =
			event.expect("forwarded call event")
		{
			verdict = Some(serde_json::from_slice::<serde_json::Value>(&json).expect("verdict JSON"));
		}
	}
	let verdict = verdict.expect("the forwarded call settles").to_string();
	assert!(!verdict.contains(NOT_BOUND), "{verdict}");
	assert!(verdict.contains("forwarded:hi"), "the handler ran in the cell's kernel: {verdict}");
}

/// Composes a kernel whose model may call `py_eval`, over the production
/// dispatcher and eval environment. `read` is allowed too, for a cell's nested
/// calls. Only the inference upstream is a fake.
async fn compose_eval_kernel(
	workspace: &Workspace,
	gateway: &Gateway,
) -> (Kernel<ComposedInference>, Session) {
	let decision = evaluate_workspace(&workspace.data, &workspace.project);
	let (custom_prompt, append_prompt) =
		resolve_system_inputs(&workspace.project, &workspace.home, None, None, decision.trust())
			.expect("prompt inputs");
	let options = KernelOptions {
		session: Some(workspace.session.clone()),
		sessions_dir: workspace.session.parent().map(Path::to_path_buf),
		py_eval: true,
		tools: Some(vec![Str::new_static("py_eval"), Str::new_static("read")]),
		gateway: Some(gateway.channel.clone()),
		prompt: PromptOverrides { custom_prompt, append_prompt, ..PromptOverrides::default() },
		workspace_trust: WorkspaceTrustSource::Fixed(decision),
		..KernelOptions::default()
	};
	let (kernel, session, _) = Box::pin(compose_kernel(
		&workspace.data,
		&workspace.project,
		gateway.model.as_str(),
		Arc::clone(&workspace.con),
		options,
	))
	.await
	.expect("composition");
	assert!(kernel.tool_registry().live_spec("py_eval").is_ok(), "py_eval is registered");
	(kernel, session)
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
) {
	timeout(
		Duration::from_secs(120),
		kernel.run_turn(
			session,
			TurnInput { text: Str::new_static(text), attachments: Vec::new() },
			RunControl::new(CancellationToken::new(), None),
		),
	)
	.await
	.expect("turn settles")
	.expect("turn");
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
