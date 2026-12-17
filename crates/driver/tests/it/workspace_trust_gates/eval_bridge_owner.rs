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
async fn gateway_with_py_eval(scratch: &Path) -> Gateway {
	let mut registry = omp_tool::Registry::new();
	registry
		.declare_remote(
			omp_tools::eval::py_eval_spec(),
			omp_tool::Presentation::Slot,
			omp_tool::Claims {
				precedence: omp_tool::Precedence::CORE,
				claimant:   Str::new_static("omp/core"),
				replaces:   None,
			},
			omp_tool::ExecutionMode::Parallel,
		)
		.expect("declare py_eval for gateway projection");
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
	let decision = evaluate_workspace(&workspace.data, &workspace.project);
	let (custom_prompt, append_prompt) =
		resolve_system_inputs(&workspace.project, &workspace.home, None, None, decision.trust())
			.expect("prompt inputs");
	let options = KernelOptions {
		session: Some(workspace.session.clone()),
		sessions_dir: workspace.session.parent().map(Path::to_path_buf),
		py_eval: true,
		tools: Some(vec![Str::new_static("py_eval")]),
		gateway: Some(gateway.channel.clone()),
		prompt: PromptOverrides { custom_prompt, append_prompt, ..PromptOverrides::default() },
		workspace_trust: WorkspaceTrustSource::Fixed(decision),
		..KernelOptions::default()
	};
	let (mut kernel, mut session, _) = Box::pin(compose_kernel(
		&workspace.data,
		&workspace.project,
		gateway.model.as_str(),
		Arc::clone(&workspace.con),
		options,
	))
	.await
	.expect("composition");
	assert!(kernel.tool_registry().live_spec("py_eval").is_ok(), "py_eval is registered");

	// Answers every approval the kernel journals, as a host would.
	let events = kernel.subscribe();
	let mailbox = kernel.mailbox();
	let approver = tokio::spawn(async move {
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
	});

	call_py_eval(&gateway, "eval-cell-1", "1 + 1");
	gateway.answer("Done.");
	timeout(
		Duration::from_secs(120),
		kernel.run_turn(
			&mut session,
			TurnInput {
				text:        Str::new_static("evaluate one plus one"),
				attachments: Vec::new(),
			},
			RunControl::new(CancellationToken::new(), None),
		),
	)
	.await
	.expect("turn settles")
	.expect("turn");
	approver.abort();

	let journal = session
		.entries()
		.map(|entry| entry.data.as_str().to_owned())
		.collect::<Vec<_>>();
	assert!(
		!journal.iter().any(|data| data.contains(NOT_BOUND)),
		"the composed kernel's eval bridge parent is not bound under the owner its dispatcher \
		 sends:\n{}",
		journal.join("\n")
	);
	assert!(
		journal.iter().any(|data| {
			serde_json::from_str::<serde_json::Value>(data).is_ok_and(|value| holds_result(&value, 2))
		}),
		"the cell's result reached the journal:\n{}",
		journal.join("\n")
	);
}
