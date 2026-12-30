//! `Kernel::run_local`: the `!`/`$` prefix modes journal an explicitly local
//! turn and never call inference.

use std::{sync::Arc, time::Duration};

use async_stream::stream;
use bytes::Bytes;
use futures::Stream;
use omp_agent::{
	DispatchPolicy, GateDecision, HookGate, HookPatch, HookPhase, Kernel, KernelEvent, LocalRunKind,
	OnFailure, RunControl, SourceRef, StaticPrompt, TurnStop, When,
};
use omp_core::Str;
use omp_dom::{KnownTag, PropId, PropKey, Tag, Value};
use omp_journal::{blob::BlobStore, kind};
use omp_proto::toolhost::v1::HookEventId;
use omp_session::project_thread;
use omp_tool::{
	Claims, Ev, IncomingParams, Part, Precedence, Presentation, PromptCaps, Registry, Tool,
	ToolSpec, ToolTerminal,
};
use parking_lot::Mutex;
use serde_json::{Value as Json, json};

mod support;

use support::{
	ScriptedInference, assert_all_entries_caused, fresh_session, journal_entries, registry, spec,
};

struct CaptureTool {
	spec: ToolSpec,
	seen: Arc<Mutex<Vec<Json>>>,
}
impl Tool for CaptureTool {
	type Fault = Json;
	type Params = Json;
	type Payload = Json;
	type Update = Json;

	fn spec(&self) -> &ToolSpec {
		&self.spec
	}

	fn call<'c>(
		&'c self,
		mut params: IncomingParams<'c>,
	) -> impl Stream<Item = Ev<Json, Json, Json>> + Send + 'c {
		stream! {
			 let args = params.whole::<Json>().await.expect("arguments decode");
			 self.seen.lock().push(args.clone());
			 yield Ev::Done(ToolTerminal::Done { result: Ok(args), useless: false });
		}
	}

	fn prompt(&self, view: Result<&Json, &Json>, _: &PromptCaps) -> Vec<Part> {
		vec![Part::Json {
			json: Bytes::from(serde_json::to_vec(view.unwrap_or_else(|fault| fault)).unwrap()),
		}]
	}
}
fn capture_registry(seen: Arc<Mutex<Vec<Json>>>) -> Arc<Registry> {
	let mut registry = Registry::new();
	for name in ["bash", "eval"] {
		registry
			.register(
				CaptureTool { spec: support::tool_spec(name, 1), seen: Arc::clone(&seen) },
				Presentation::Slot,
				Claims {
					precedence: Precedence::CORE,
					claimant:   Str::new_static("omp/core"),
					replaces:   None,
				},
			)
			.unwrap();
	}
	Arc::new(registry)
}
fn subscription(event: HookEventId) -> omp_agent::hooks::Subscription {
	omp_agent::hooks::Subscription {
		host: Str::new_static("test"),
		source: SourceRef {
			layer:        0,
			publisher:    Str::new_static("test"),
			extension_id: Str::new_static("local"),
		},
		id: 1,
		event,
		phase: HookPhase::Transform,
		order: 0,
		on_failure: OnFailure::Deny,
		when: When::default(),
	}
}

#[tokio::test]
async fn local_guard_unavailable_refuses_bash_and_eval_before_execution() {
	for (kind, event) in [
		(LocalRunKind::Bash, HookEventId::HookEventUserBash),
		(LocalRunKind::Eval, HookEventId::HookEventUserEval),
	] {
		let temp = tempfile::tempdir().unwrap();
		let seen = Arc::new(Mutex::new(Vec::new()));
		let (gate, receiver) = HookGate::channel_with_timeout(Duration::from_millis(10));
		gate.subscribe("test", vec![subscription(event)]).unwrap();
		drop(receiver);
		let (inference, _) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
		let mut kernel = Kernel::new(
			inference,
			capture_registry(Arc::clone(&seen)),
			DispatchPolicy::new(BlobStore::open(temp.path().join("blobs")).unwrap()),
			StaticPrompt(Str::new_static("test")),
		)
		.with_hook_gate(Arc::new(gate));
		let mut session = fresh_session(&temp.path().join("journal.oms"));
		let result = kernel
			.run_local(
				&mut session,
				omp_agent::LocalRun { kind, input: Str::new_static("original"), exclude: false },
				RunControl::default(),
			)
			.await;
		assert!(result.is_err(), "unavailable guard must deny {kind:?}");
		assert!(seen.lock().is_empty(), "executor must not run");
		assert!(session.dom().children(session.dom().body()).is_empty(), "no turn starts");
	}
}

#[tokio::test]
async fn local_without_extensions_preserves_executor_arguments() {
	let temp = tempfile::tempdir().unwrap();
	let seen = Arc::new(Mutex::new(Vec::new()));
	let (inference, _) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
	let mut kernel = Kernel::new(
		inference,
		capture_registry(Arc::clone(&seen)),
		DispatchPolicy::new(BlobStore::open(temp.path().join("blobs")).unwrap()),
		StaticPrompt(Str::new_static("test")),
	);
	let mut session = fresh_session(&temp.path().join("journal.oms"));
	for kind in [LocalRunKind::Bash, LocalRunKind::Eval] {
		let result = kernel
			.run_local(
				&mut session,
				omp_agent::LocalRun { kind, input: Str::new_static("original"), exclude: false },
				RunControl::default(),
			)
			.await
			.unwrap();
		assert_eq!(result.stop, TurnStop::Completed);
	}
	assert_eq!(*seen.lock(), vec![
		json!({"command":"original"}),
		json!({"language":"py", "code":"original"})
	]);
}

#[tokio::test]
async fn local_guard_transformed_arguments_reach_executor() {
	for (kind, event, field, exclude) in [
		(LocalRunKind::Bash, HookEventId::HookEventUserBash, "command", false),
		(LocalRunKind::Bash, HookEventId::HookEventUserBash, "command", true),
		(LocalRunKind::Eval, HookEventId::HookEventUserEval, "code", false),
		(LocalRunKind::Eval, HookEventId::HookEventUserEval, "code", true),
	] {
		let temp = tempfile::tempdir().unwrap();
		let seen = Arc::new(Mutex::new(Vec::new()));
		let (gate, receiver) = HookGate::channel();
		let gate = Arc::new(gate);
		gate.subscribe("test", vec![subscription(event)]).unwrap();
		let responder = {
			let gate = Arc::clone(&gate);
			tokio::spawn(async move {
				let dispatch = receiver.recv_async().await.unwrap();
				let mut payload: Json = serde_json::from_slice(&dispatch.payload).unwrap();
				payload[field] = json!("transformed");
				payload["exclude_from_context"] = json!(!exclude);
				if field == "command" {
					payload["cwd"] = json!("/guard-transformed");
					payload["env_overrides"] = json!({"GUARDED": "yes", "REMOVE": null});
				}
				gate
					.answer(dispatch.dispatch_id, vec![(
						1,
						GateDecision::Modify(HookPatch {
							target: None,
							args:   Some(Bytes::from(serde_json::to_vec(&payload).unwrap())),
						}),
					)])
					.unwrap();
			})
		};
		let (inference, _) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
		let mut kernel = Kernel::new(
			inference,
			capture_registry(Arc::clone(&seen)),
			DispatchPolicy::new(BlobStore::open(temp.path().join("blobs")).unwrap()),
			StaticPrompt(Str::new_static("test")),
		)
		.with_hook_gate(gate);
		let mut session = fresh_session(&temp.path().join("journal.oms"));
		let result = kernel
			.run_local(
				&mut session,
				omp_agent::LocalRun { kind, input: Str::new_static("original"), exclude },
				RunControl::default(),
			)
			.await
			.unwrap();
		responder.await.unwrap();
		assert_eq!(result.stop, TurnStop::Completed);
		assert_eq!(seen.lock()[0][field], "transformed");
		let dom = session.dom();
		let turn = *dom.children(dom.body()).last().unwrap();
		let element = dom.get(dom.children(turn)[0]).unwrap();
		assert_eq!(
			element
				.prop(&PropKey::Custom(Str::new_static(omp_agent::LOCAL_INPUT_PROP)))
				.and_then(Value::as_str),
			Some("transformed")
		);
		let projected = project_thread(dom);
		if exclude {
			assert!(!projected.is_empty(), "rewritten inclusion must reveal the run");
			assert!(format!("{projected:?}").contains("transformed"));
		} else {
			assert!(projected.is_empty(), "rewritten exclusion must hide the run");
		}
		if kind == LocalRunKind::Bash {
			assert_eq!(seen.lock()[0]["cwd"], "/guard-transformed");
			assert_eq!(seen.lock()[0]["env"], json!({"GUARDED": "yes", "REMOVE": null}));
		}
	}
}

#[tokio::test]
async fn local_guard_rejects_unsupported_effective_fields() {
	for (kind, event, field, value) in [
		(LocalRunKind::Bash, HookEventId::HookEventUserBash, "bash", json!({"program": "different"})),
		(LocalRunKind::Eval, HookEventId::HookEventUserEval, "language", json!("js")),
		(LocalRunKind::Eval, HookEventId::HookEventUserEval, "cwd", json!("/different")),
	] {
		let temp = tempfile::tempdir().unwrap();
		let seen = Arc::new(Mutex::new(Vec::new()));
		let (gate, receiver) = HookGate::channel();
		let gate = Arc::new(gate);
		gate.subscribe("test", vec![subscription(event)]).unwrap();
		let responder = {
			let gate = Arc::clone(&gate);
			tokio::spawn(async move {
				let dispatch = receiver.recv_async().await.unwrap();
				let mut payload: Json = serde_json::from_slice(&dispatch.payload).unwrap();
				payload[field] = value;
				gate
					.answer(dispatch.dispatch_id, vec![(
						1,
						GateDecision::Modify(HookPatch {
							target: None,
							args:   Some(Bytes::from(serde_json::to_vec(&payload).unwrap())),
						}),
					)])
					.unwrap();
			})
		};
		let (inference, _) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
		let mut kernel = Kernel::new(
			inference,
			capture_registry(Arc::clone(&seen)),
			DispatchPolicy::new(BlobStore::open(temp.path().join("blobs")).unwrap()),
			StaticPrompt(Str::new_static("test")),
		)
		.with_hook_gate(gate);
		let mut session = fresh_session(&temp.path().join("journal.oms"));
		let result = kernel
			.run_local(
				&mut session,
				omp_agent::LocalRun { kind, input: Str::new_static("original"), exclude: false },
				RunControl::default(),
			)
			.await;
		responder.await.unwrap();
		let error = result
			.expect_err("unsupported rewrite must be denied")
			.to_string();
		assert!(error.contains(field), "error must identify {field}: {error}");
		assert!(seen.lock().is_empty(), "executor must not run for {field}");
		assert!(session.dom().children(session.dom().body()).is_empty());
	}
}

#[tokio::test]
async fn local_run_journals_one_tool_turn_without_inference() {
	let directory = tempfile::tempdir().expect("temporary directory");
	let journal_path = directory.path().join("local.oms");
	let (inference, requests) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
	let mut kernel = Kernel::new(
		inference,
		registry([spec("bash", 1, "hi")]),
		DispatchPolicy::new(BlobStore::open(directory.path().join("blobs")).expect("blob store")),
		StaticPrompt(Str::new_static("test system")),
	);
	let events = kernel.subscribe();
	let mut session = fresh_session(&journal_path);

	let outcome = kernel
		.run_local(
			&mut session,
			omp_agent::LocalRun {
				kind:    LocalRunKind::Bash,
				input:   Str::new_static("echo hi"),
				exclude: false,
			},
			RunControl::default(),
		)
		.await
		.expect("local run completes");

	assert_eq!(outcome.stop, TurnStop::Completed);
	assert!(requests.lock().is_empty(), "no inference request left the kernel");
	let events = events.try_iter().collect::<Vec<_>>();
	assert!(matches!(events[0], KernelEvent::ToolReady { ref name, .. } if name == "bash"));
	assert!(matches!(events.last(), Some(KernelEvent::TurnEnded { stop: TurnStop::Completed })));

	let dom = session.dom();
	let turn = *dom.children(dom.body()).last().expect("one turn");
	let children = dom
		.children(turn)
		.iter()
		.map(|handle| dom.get(*handle).expect("node").tag.clone())
		.collect::<Vec<_>>();
	assert_eq!(children, [Tag::Custom(Str::new_static("bash"))], "only the local element");
	let element = dom.get(dom.children(turn)[0]).expect("tool element");
	assert_eq!(
		element
			.prop(&PropKey::from(PropId::Status))
			.and_then(Value::as_str),
		Some("ok")
	);
	assert!(
		element
			.prop(&PropKey::from(PropId::Id))
			.and_then(Value::as_str)
			.is_some_and(|id| id.starts_with("local-"))
	);
	assert_eq!(
		element
			.prop(&PropKey::Custom(Str::new_static(omp_agent::LOCAL_PRESENTATION_PROP)))
			.and_then(Value::as_str),
		Some(omp_agent::LOCAL_PRESENTATION_VALUE)
	);
	assert_eq!(
		element
			.prop(&PropKey::Custom(Str::new_static(omp_agent::LOCAL_INPUT_PROP)))
			.and_then(Value::as_str),
		Some("echo hi")
	);

	let entries = journal_entries(&journal_path);
	assert_all_entries_caused(&entries);
	let kinds = entries
		.iter()
		.map(|entry| entry.kind.name.as_str().to_owned())
		.collect::<Vec<_>>();
	assert!(kinds.contains(&kind::TURN_START.to_owned()));
	assert!(kinds.contains(&kind::TOOL_CALL.to_owned()));
	assert!(kinds.contains(&kind::TOOL_RESULT.to_owned()));
	assert!(!kinds.contains(&kind::MSG_ASSISTANT_START.to_owned()));
	assert!(!kinds.contains(&kind::MSG_USER.to_owned()));

	// The model sees what ran as a user message.
	let items = project_thread(dom);
	let texts = items
		.iter()
		.filter_map(|item| match item.kind.as_ref()? {
			omp_proto::thread::v1::item::Kind::Message(message) => Some(message),
			_ => None,
		})
		.filter(|message| message.role == omp_proto::thread::v1::Role::User as i32)
		.flat_map(|message| message.parts.iter())
		.filter_map(|part| match part.kind.as_ref()? {
			omp_proto::thread::v1::part::Kind::Text(text) => Some(text.clone()),
			_ => None,
		})
		.collect::<Vec<_>>();
	assert_eq!(texts.len(), 1, "one user message for the run: {items:?}");
	assert!(texts[0].starts_with("Ran `echo hi`\n"), "{}", texts[0]);
	assert!(texts[0].contains("```\nhi"), "{}", texts[0]);
	assert!(
		dom.get(turn)
			.is_some_and(|node| node.tag == Tag::Known(KnownTag::Turn))
	);
}

#[tokio::test]
async fn excluded_local_run_is_hidden_from_the_thread() {
	let directory = tempfile::tempdir().expect("temporary directory");
	let journal_path = directory.path().join("hidden.oms");
	let (inference, _) = ScriptedInference::new(Vec::<Vec<omp_ai::ChatEvent>>::new());
	let mut kernel = Kernel::new(
		inference,
		registry([spec("bash", 1, "hi")]),
		DispatchPolicy::new(BlobStore::open(directory.path().join("blobs")).expect("blob store")),
		StaticPrompt(Str::new_static("test system")),
	);
	let mut session = fresh_session(&journal_path);
	kernel
		.run_local(
			&mut session,
			omp_agent::LocalRun {
				kind:    LocalRunKind::Bash,
				input:   Str::new_static("echo hi"),
				exclude: true,
			},
			RunControl::default(),
		)
		.await
		.expect("local run completes");
	assert!(project_thread(session.dom()).is_empty(), "an excluded run projects nothing");
}
