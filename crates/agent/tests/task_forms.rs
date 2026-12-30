//! The `task` tool accepts two argument forms. Rules and hooks must decide the
//! same about equal requests, whatever form the model or a hook wrote them in.

use std::sync::Arc;

use omp_agent::{
	AuthorizedCall, BoxFut, CallOrigin, CallRefusal, CallRequest, CallRules, HookGate,
	LifecycleHooks, NativeHookHost, NativeReply, NativeVerdict,
};
use omp_core::{Str, sf};
use omp_proto::toolhost::v1::HookEventId;
use omp_tool::{Registry, Rev, ToolIdentity, task::Params};
use parking_lot::Mutex;
use proptest::prelude::*;
use serde_json::{Map, Value, json};

/// An in-process hook that answers through a function and keeps what it saw.
struct Hook {
	judge: fn(&Value) -> NativeVerdict,
	seen:  Mutex<Vec<Value>>,
}

impl NativeHookHost for Hook {
	fn decide<'a>(&'a self, _: HookEventId, payload: &'a Value) -> BoxFut<'a, NativeReply> {
		self.seen.lock().push(payload.clone());
		let verdict = (self.judge)(payload);
		Box::pin(std::future::ready(NativeReply { verdict, context: Vec::new() }))
	}
}

/// Whether `args` start an agent of `class`, read from `tasks[]` alone.
fn starts(args: &Value, class: &str) -> bool {
	args["tasks"]
		.as_array()
		.is_some_and(|tasks| tasks.iter().any(|child| child["agent"] == class))
}

/// A guard that knows only the batch form.
fn no_scouts(payload: &Value) -> NativeVerdict {
	if starts(&payload["args"], "scout") {
		NativeVerdict::Deny(sf!("no scouts"))
	} else {
		NativeVerdict::Defer
	}
}

/// Permission rules that know only the batch form.
struct NoDefaultAgents;

impl CallRules<Str> for NoDefaultAgents {
	fn check(&self, _: &str, args: &Value) -> Result<(), Str> {
		if starts(args, "task") {
			return Err(sf!("no default agents"));
		}
		Ok(())
	}
}

struct NoRules;

impl CallRules<Str> for NoRules {
	fn check(&self, _: &str, _: &Value) -> Result<(), Str> {
		Ok(())
	}
}

/// The decision about a call of `tool`, and what each hook saw of it.
fn decide(
	tool: ToolIdentity,
	origin: CallOrigin,
	args: &Value,
	judges: &[fn(&Value) -> NativeVerdict],
	rules: &dyn CallRules<Str>,
) -> (Result<AuthorizedCall, CallRefusal<Str>>, Vec<Vec<Value>>) {
	let gate = HookGate::channel().0;
	let hooks = judges
		.iter()
		.map(|judge| Arc::new(Hook { judge: *judge, seen: Mutex::new(Vec::new()) }))
		.collect::<Vec<_>>();
	for hook in &hooks {
		gate.attach_native(Arc::clone(hook) as Arc<dyn NativeHookHost>, &[
			HookEventId::HookEventToolCall,
		]);
	}
	let raw = args.to_string();
	let decision = tokio::runtime::Builder::new_current_thread()
		.build()
		.expect("runtime")
		.block_on(LifecycleHooks::new(Arc::new(gate)).authorize_call(
			&Registry::new(),
			CallRequest {
				origin,
				session_id: "s",
				turn_id: "t",
				call_id: "c",
				kind: omp_contract::TargetKind::Core,
				identity: tool,
				args: args.clone(),
				raw_args: Some(&raw),
			},
			rules,
		));
	(decision, hooks.iter().map(|hook| hook.seen.lock().clone()).collect())
}

fn tool(name: &'static str, family: &'static str) -> ToolIdentity {
	ToolIdentity { name: Str::new_static(name), rev: Rev { family: Str::new_static(family), n: 2 } }
}

fn task() -> ToolIdentity {
	tool("task", "")
}

/// The fields of one child. An absent agent is the default one.
fn child() -> impl Strategy<Value = Map<String, Value>> {
	(
		"[a-z ]{0,12}",
		prop::option::of(prop::sample::select(vec!["scout", "task", "reviewer"])),
		prop::option::of("[a-z]{1,6}"),
		prop::option::of(prop::sample::select(vec!["lo", "med", "hi"])),
		prop::option::of(any::<bool>()),
		prop::option::of(prop::sample::select(vec!["strict", "permissive"])),
	)
		.prop_map(|(task, agent, name, effort, isolated, mode)| {
			let mut child = Map::from_iter([("task".to_owned(), json!(task))]);
			for (field, value) in [
				("agent", agent.map(Value::from)),
				("name", name.map(Value::from)),
				("effort", effort.map(Value::from)),
				("isolated", isolated.map(Value::from)),
				("schemaMode", mode.map(Value::from)),
			] {
				child.extend(value.map(|value| (field.to_owned(), value)));
			}
			child
		})
}

/// Every way to write the request for `child`.
fn spellings(child: &Map<String, Value>) -> Vec<Value> {
	let mut nulls = child.clone();
	for field in ["agent", "name", "effort", "isolated", "schemaMode", "outputSchema"] {
		nulls.entry(field).or_insert(Value::Null);
	}
	let mut named = child.clone();
	named.entry("agent").or_insert_with(|| json!("task"));
	[child.clone(), nulls, named]
		.into_iter()
		.flat_map(|child| [json!({ "context": "", "tasks": [child] }), Value::Object(child)])
		.collect()
}

/// A decision without the parts that a caller cannot act on.
fn outcome(decision: Result<AuthorizedCall, CallRefusal<Str>>) -> String {
	match decision {
		Ok(call) => format!("runs {}", call.args),
		Err(CallRefusal::Rules { denial, args }) => format!("rules: {denial} {args}"),
		Err(CallRefusal::Hook(reason)) => format!("hook: {reason}"),
		Err(other) => format!("{other:?}"),
	}
}

proptest! {
	#[test]
	fn equal_requests_get_equal_decisions(child in child(), nested in any::<bool>()) {
		let origin = if nested { CallOrigin::Eval } else { CallOrigin::Model };
		let [no_rules, strict]: [&dyn CallRules<Str>; 2] = [&NoRules, &NoDefaultAgents];
		for rules in [no_rules, strict] {
			let decisions = spellings(&child)
				.iter()
				.map(|args| {
					let (decision, seen) = decide(task(), origin, args, &[no_scouts], rules);
					(outcome(decision), seen[0].clone())
				})
				.collect::<Vec<_>>();
			for (decision, seen) in &decisions {
				prop_assert_eq!(decision, &decisions[0].0);
				prop_assert_eq!(seen, &decisions[0].1);
			}
		}
	}

	/// The call that runs is the request that was sent, and the arguments that
	/// the hooks saw: in every place of the payload that states them.
	#[test]
	fn what_runs_is_what_was_judged(child in child()) {
		for args in spellings(&child) {
			let (decision, seen) =
				decide(task(), CallOrigin::Model, &args, &[|_| NativeVerdict::Defer], &NoRules);
			let runs = decision.map_err(|refusal| TestCaseError::fail(format!("{refusal:?}")))?.args;
			let payload = &seen[0][0];
			let raw = omp_core::base64::decode(payload["raw_args"]["$bytes"].as_str().unwrap_or(""))
				.into_vec()
				.expect("base64");
			for judged in [
				&payload["args"],
				&payload["target"]["args"],
				&payload["batch"][0]["target"]["args"],
				&serde_json::from_slice(&raw).expect("raw arguments"),
			] {
				prop_assert_eq!(judged, &runs);
			}
			let typed = |args: &Value| {
				omp_tool::decode_params::<Params>(&args.to_string()).map(Params::into_batch)
			};
			prop_assert_eq!(typed(&runs).expect("canonical"), typed(&args).expect("request"));
		}
	}
}

/// A request in both forms is two requests. Nobody is asked about it. The
/// control is a request in one form.
#[test]
fn mixed_forms_are_refused_before_any_hook() {
	for args in [
		json!({"task": "a", "tasks": [{"task": "b"}], "context": ""}),
		json!({"task": "a", "tasks": [{"task": "b"}]}),
		json!({"task": "a", "context": "c"}),
		json!({"agent": "scout", "context": "", "tasks": [{"task": "b"}]}),
	] {
		let (decision, seen) = decide(task(), CallOrigin::Model, &args, &[no_scouts], &NoRules);
		match decision {
			Err(CallRefusal::Arguments(reason)) => assert!(reason.contains("not both"), "{reason}"),
			other => panic!("{args}: {other:?}"),
		}
		assert_eq!(seen, [Vec::<Value>::new()], "a hook was asked about {args}");
	}
	let single = json!({"context": "", "tasks": [{"task": "b"}]});
	let (decision, seen) = decide(task(), CallOrigin::Model, &single, &[no_scouts], &NoRules);
	assert!(decision.is_ok(), "control: {decision:?}");
	assert_eq!(seen[0].len(), 1);
}

fn rewrite(payload: &Value, args: Value) -> NativeVerdict {
	let mut payload = payload.clone();
	payload["args"] = args;
	NativeVerdict::Modify(payload)
}

/// The next hook judges a rewritten call in the canonical form too. The
/// control rewrites to that form.
#[test]
fn a_hook_cannot_hide_an_agent_from_the_next_one_in_the_flat_form() {
	let args = json!({"task": "go", "agent": "reviewer"});
	let flat: fn(&Value) -> NativeVerdict =
		|payload| rewrite(payload, json!({"task": "go", "agent": "scout"}));
	let batch: fn(&Value) -> NativeVerdict = |payload| {
		rewrite(payload, json!({"context": "", "tasks": [{"task": "go", "agent": "scout"}]}))
	};
	for rewriting in [batch, flat] {
		let (decision, _) =
			decide(task(), CallOrigin::Model, &args, &[rewriting, no_scouts], &NoRules);
		assert_eq!(outcome(decision), "hook: no scouts");
	}
}

/// A rewrite that leaves both forms in the call refuses it.
#[test]
fn a_hook_that_mixes_the_forms_refuses_the_call() {
	let mixing: fn(&Value) -> NativeVerdict = |payload| {
		let mut args = payload["args"].clone();
		args["agent"] = json!("reviewer");
		rewrite(payload, args)
	};
	let args = json!({"context": "", "tasks": [{"task": "go"}]});
	let (decision, _) = decide(task(), CallOrigin::Model, &args, &[mixing], &NoRules);
	let refusal = outcome(decision);
	assert!(refusal.starts_with("hook: a hook changed this call"), "{refusal}");
}

/// Controls: another tool, and a client's own tool that is named `task`, keep
/// their arguments. So do the fields that only an agent start of a cell has.
#[test]
fn other_arguments_stay_as_they_are() {
	let args = json!({"task": "a", "tasks": 3});
	for identity in [tool("bash", ""), tool("task", "host/client/1")] {
		let (decision, seen) = decide(identity, CallOrigin::Model, &args, &[no_scouts], &NoRules);
		assert_eq!(decision.expect("runs").args, args);
		assert_eq!(seen[0][0]["args"], args);
	}
	let start = json!({"context": "", "tasks": [
		{"task": "a", "agent": "reviewer", "apply": true, "handle": true},
		{"task": "b", "agent": "reviewer", "tools": ["mine"]},
	]});
	let (decision, _) = decide(task(), CallOrigin::Eval, &start, &[no_scouts], &NoRules);
	assert_eq!(decision.expect("runs").args, start);
	let (decision, _) = decide(task(), CallOrigin::Model, &start, &[no_scouts], &NoRules);
	assert!(matches!(decision, Err(CallRefusal::Arguments(_))), "{decision:?}");
}
