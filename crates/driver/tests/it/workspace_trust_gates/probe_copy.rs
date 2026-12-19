//! ADR 0056 P3 acceptance: a completion probe runs on a private copy of the
//! child's journal, leaves the child's journal byte-identical, and under
//! `AlwaysAsk` with no UI refuses write and shell calls inside the copy.
//!
//! The gateway declares `write` and `bash` so the probe's declared tools are
//! live; each probe's request must reach the scripted model, or the test fails.
use std::{path::Path, sync::Arc, time::Duration};

use omp_driver::subagent::probe::{ProbeSource, ask_source};

use super::*;

/// A gateway whose registry declares the two tools the probe copy offers.
async fn gateway_with_write_and_bash(scratch: &Path) -> Gateway {
	let snapshot = omp_tools::shell::ShellPromptSnapshot {
		sibling_tools:       Arc::default(),
		platform:            Str::new_static("macos"),
		command_prefix:      false,
		embedded_builtins:   true,
		devices:             true,
		interceptor_enabled: false,
		interceptor_rules:   Arc::default(),
	};
	let mut registry = omp_tool::Registry::new();
	for spec in [omp_tools::write::spec(), omp_tools::shell::spec(&snapshot)] {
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
			.expect("declare probe tool for gateway projection");
	}
	Gateway::start_with_tool_support(scratch, Arc::new(registry), true).await
}

fn probe_source(workspace: &Workspace, gateway: &Gateway) -> ProbeSource {
	ProbeSource {
		id:           Str::new_static("probe-child"),
		model:        gateway.model.clone(),
		session_path: workspace.session.clone(),
		data_dir:     workspace.data.clone(),
		project_root: workspace.project.clone(),
		ctx:          Arc::clone(&workspace.con),
		options:      KernelOptions {
			gateway: Some(omp_rpc::GatewayConnection::new(gateway.channel.clone(), None)),
			tools: Some(vec![Str::new_static("write"), Str::new_static("bash")]),
			..KernelOptions::default()
		},
	}
}

/// Scripts one tool call as the probe copy's only model request.
fn script_tool_call(gateway: &Gateway, name: &'static str, args: serde_json::Value) {
	let call = ToolCall {
		id:        ToolCallId::from("probe-call"),
		name:      Str::new_static(name),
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

/// Composes the child as a launch does and runs one turn, so its journal
/// exists.
async fn child_journal(workspace: &Workspace, gateway: &Gateway) {
	let (mut kernel, mut session) = workspace.compose(gateway).await;
	turn(gateway, &mut kernel, &mut session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_leaves_the_child_journal_byte_identical() {
	let workspace = Workspace::new();
	let _daemon = workspace.daemon(WorkspaceTrust::Untrusted).await;
	let gateway = gateway_with_write_and_bash(workspace.home.parent().expect("scratch")).await;
	child_journal(&workspace, &gateway).await;
	let before = fs::read(&workspace.session).expect("child journal before");
	gateway.answer("{\"pct\": 40, \"stage\": \"reading\", \"watch\": \"tests\"}");
	let reply = tokio::time::timeout(
		Duration::from_secs(120),
		ask_source(&probe_source(&workspace, &gateway)),
	)
	.await
	.expect("the probe turn ends");
	assert!(!gateway.fake.take_calls().is_empty(), "the probe reached the scripted model");
	assert!(reply.contains("\"pct\""), "the probe answered: {reply}");
	let after = fs::read(&workspace.session).expect("child journal after");
	assert_eq!(before, after, "the child journal is byte-identical after a probe");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alwaysask_without_a_ui_refuses_a_write_and_a_shell_call_in_the_probe_copy() {
	let workspace = Workspace::new();
	let _daemon = workspace.daemon(WorkspaceTrust::Untrusted).await;
	let gateway = gateway_with_write_and_bash(workspace.home.parent().expect("scratch")).await;
	child_journal(&workspace, &gateway).await;

	let written = workspace.project.join("probe-write.txt");
	script_tool_call(
		&gateway,
		"write",
		serde_json::json!({
			"path": written.display().to_string(),
			"content": "probe",
		}),
	);
	let _ = tokio::time::timeout(
		Duration::from_secs(120),
		ask_source(&probe_source(&workspace, &gateway)),
	)
	.await
	.expect("the write probe ends with no UI");
	assert!(!gateway.fake.take_calls().is_empty(), "the write probe reached the scripted model");
	assert!(!written.exists(), "a write inside the probe copy is refused");

	let touched = workspace.project.join("probe-shell.txt");
	script_tool_call(
		&gateway,
		"bash",
		serde_json::json!({
			"command": format!("touch {}", touched.display()),
		}),
	);
	let _ = tokio::time::timeout(
		Duration::from_secs(120),
		ask_source(&probe_source(&workspace, &gateway)),
	)
	.await
	.expect("the shell probe ends with no UI");
	assert!(!gateway.fake.take_calls().is_empty(), "the shell probe reached the scripted model");
	assert!(!touched.exists(), "a shell call inside the probe copy is refused");
}
