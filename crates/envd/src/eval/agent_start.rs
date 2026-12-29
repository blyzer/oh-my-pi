//! The one shape in which hooks see the agents that a cell starts.
//!
//! `agent()`, `workpool()` and `WorkPool.push()` have arguments of their own,
//! but hooks judge them as calls of the `task` tool. Hooks therefore get the
//! batch arguments of that tool, `{context, tasks: [{task, agent, ...}]}`, and
//! the call that runs is rebuilt from the arguments that the hooks approved.

use omp_contract::eval_bridge::{BridgeHostError, ParentSessionHost, WorkpoolTerms};
use omp_core::{Str, sf};
use serde_json::{Map, Value, json};

/// What a cell asked for, and what the hooks do not see of it.
pub(super) enum AgentStart {
	/// `agent()`: one child.
	Agent,
	/// `workpool()`: it fixes the agent class and the context of later pushes,
	/// so its one child has no task yet.
	Pool {
		/// The handles of the cell's own tools. The hooks see the tool names.
		registrations: Option<Value>,
	},
	/// `WorkPool.push()`: one child for each item, on the terms of the pool.
	Push { pool: Str, terms: WorkpoolTerms },
}

impl AgentStart {
	/// The start that `agent()` asks for, and its arguments as hooks see them.
	pub(super) fn agent(args: Value) -> Result<(Self, Value), BridgeHostError> {
		let mut child = object(args)?;
		// The host refuses a start without a prompt.
		if let Some(prompt) = child.remove("prompt") {
			child.insert("task".to_owned(), prompt);
		}
		Ok((Self::Agent, batch(json!(""), vec![Value::Object(child)])))
	}

	/// The start that a workpool operation asks for, and its arguments as hooks
	/// see them. Other operations start no agent and keep their arguments.
	pub(super) fn workpool(
		args: Value,
		parent: &dyn ParentSessionHost,
	) -> Result<(Option<Self>, Value), BridgeHostError> {
		// The scheduler trims its strings, so ` push` is a push too.
		let trimmed = |key| args.get(key).and_then(Value::as_str).map(str::trim);
		match trimmed("op") {
			Some("create") => Ok(Self::pool(object(args)?)),
			Some("push") => {
				let pool = Str::new(trimmed("name").unwrap_or_default());
				let terms = parent
					.workpool_terms(pool.as_str())
					.ok_or_else(|| BridgeHostError::message(sf!("unknown workpool `{pool}`")))?;
				let items = args
					.get("items")
					.and_then(Value::as_array)
					.ok_or_else(|| BridgeHostError::message("a workpool push needs a list of items"))?;
				let children = items
					.iter()
					.map(|item| pushed(&pool, &terms, item))
					.collect();
				let judged = batch(shared(&terms), children);
				Ok((Some(Self::Push { pool, terms }), judged))
			},
			_ => Ok((None, args)),
		}
	}

	fn pool(mut child: Map<String, Value>) -> (Option<Self>, Value) {
		child.remove("op");
		let registrations = child.remove("tool_registrations");
		let context = child.remove("context").unwrap_or_else(|| json!(""));
		for key in ["agent", "name"] {
			if let Some(Value::String(text)) = child.get_mut(key) {
				*text = text.trim().to_owned();
			}
		}
		child.insert("task".to_owned(), json!(""));
		(Some(Self::Pool { registrations }), batch(context, vec![Value::Object(child)]))
	}

	/// The arguments to run, from the ones that the hooks approved. A change
	/// that the cell's call has no place for refuses it: to drop the change
	/// would run what no hook approved.
	pub(super) fn into_args(self, judged: Value) -> Result<Value, BridgeHostError> {
		self.rebuild(judged).ok_or_else(|| {
			BridgeHostError::message(
				"a hook changed this agent start in a way that the cell's call cannot carry",
			)
		})
	}

	fn rebuild(self, judged: Value) -> Option<Value> {
		let Value::Object(mut judged) = judged else {
			return None;
		};
		let context = judged.remove("context")?;
		let Some(Value::Array(children)) = judged.remove("tasks") else {
			return None;
		};
		if !judged.is_empty() {
			return None;
		}
		match self {
			Self::Agent => {
				let mut args = only_child(children)?;
				if let Some(prompt) = args.remove("task") {
					args.insert("prompt".to_owned(), prompt);
				}
				(context == "").then_some(Value::Object(args))
			},
			Self::Pool { registrations } => {
				let mut args = only_child(children)?;
				if args.remove("task")? != "" {
					return None;
				}
				args.insert("op".to_owned(), json!("create"));
				if context != "" {
					args.insert("context".to_owned(), context);
				}
				if let Some(registrations) = registrations {
					args.insert("tool_registrations".to_owned(), registrations);
				}
				Some(Value::Object(args))
			},
			Self::Push { pool, terms } => {
				let items = children
					.iter()
					.map(|child| {
						let item = child.get("task")?;
						(*child == pushed(&pool, &terms, item)).then(|| item.clone())
					})
					.collect::<Option<Vec<_>>>()?;
				(context == shared(&terms))
					.then(|| json!({ "op": "push", "name": pool, "items": items }))
			},
		}
	}
}

fn object(args: Value) -> Result<Map<String, Value>, BridgeHostError> {
	match args {
		Value::Object(args) => Ok(args),
		_ => Err(BridgeHostError::message("the arguments of an agent start must be an object")),
	}
}

fn batch(context: Value, children: Vec<Value>) -> Value {
	json!({ "context": context, "tasks": children })
}

fn shared(terms: &WorkpoolTerms) -> Value {
	json!(terms.context.as_deref().unwrap_or_default())
}

fn pushed(pool: &Str, terms: &WorkpoolTerms, item: &Value) -> Value {
	json!({ "task": item, "agent": terms.agent, "name": pool })
}

fn only_child(children: Vec<Value>) -> Option<Map<String, Value>> {
	let [Value::Object(child)] = <[Value; 1]>::try_from(children).ok()? else {
		return None;
	};
	Some(child)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn push() -> AgentStart {
		AgentStart::Push {
			pool:  sf!("p"),
			terms: WorkpoolTerms { agent: sf!("scout"), context: Some(sf!("shared")) },
		}
	}

	/// What the hooks leave alone runs as the cell asked for it.
	#[test]
	fn an_approved_agent_start_runs_with_its_own_arguments() {
		let args = json!({"prompt": "go", "agent": "scout", "merge": true, "handle": true});
		let (start, judged) = AgentStart::agent(args.clone()).expect("agent");
		assert_eq!(start.into_args(judged).expect("unchanged"), args);

		let args = json!({
			"op": "create", "agent": "scout", "name": "p", "context": "shared",
			"tools": ["mine"], "tool_registrations": [{"name": "mine"}],
		});
		let (start, judged) = AgentStart::pool(object(args.clone()).expect("object"));
		assert_eq!(
			judged,
			json!({"context": "shared", "tasks": [
				{"task": "", "agent": "scout", "name": "p", "tools": ["mine"]},
			]})
		);
		assert_eq!(start.expect("starts").into_args(judged).expect("unchanged"), args);
	}

	/// A hook can change what the cell's call has a place for.
	#[test]
	fn a_change_that_the_call_can_carry_is_what_runs() {
		let (start, _) = AgentStart::agent(json!({"prompt": "go"})).expect("agent");
		assert_eq!(
			start
				.into_args(json!({"context": "", "tasks": [{"task": "stay", "agent": "scout"}]}))
				.expect("rewritten"),
			json!({"prompt": "stay", "agent": "scout"})
		);
		let kept = json!({"context": "shared", "tasks": [
			{"task": "stay", "agent": "scout", "name": "p"},
		]});
		assert_eq!(
			push().into_args(kept).expect("rewritten"),
			json!({"op": "push", "name": "p", "items": ["stay"]})
		);
	}

	/// Any other change would be lost, so the start is refused.
	#[test]
	fn a_change_that_the_call_cannot_carry_refuses_the_start() {
		let child = json!({"task": "go", "agent": "scout", "name": "p"});
		for judged in [
			json!({"context": "shared", "tasks": [{"task": "go", "agent": "task", "name": "p"}]}),
			json!({"context": "shared", "tasks": [
				{"task": "go", "agent": "scout", "name": "p", "isolated": true},
			]}),
			json!({"context": "other", "tasks": [child]}),
			json!({"context": "shared", "tasks": [child], "effort": "lo"}),
			json!({"task": "go", "agent": "scout"}),
		] {
			assert!(push().into_args(judged.clone()).is_err(), "a push took {judged}");
		}
		for judged in [
			json!({"context": "new", "tasks": [{"task": "go"}]}),
			json!({"context": "", "tasks": []}),
			json!({"context": "", "tasks": [{"task": "a"}, {"task": "b"}]}),
		] {
			assert!(AgentStart::Agent.into_args(judged.clone()).is_err(), "an agent took {judged}");
		}
		let named = json!({"context": "", "tasks": [{"task": "go", "agent": "scout"}]});
		assert!(
			AgentStart::Pool { registrations: None }
				.into_args(named)
				.is_err()
		);
	}
}
