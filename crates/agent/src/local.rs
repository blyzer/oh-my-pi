//! User-local execution for the interactive `!` (bash) and `$` (eval)
//! prefix modes.
//!
//! These execute locally without asking the provider. The executor is shared
//! with the corresponding tool, but the durable element is explicitly marked
//! as a local run so actors never present it as a model-issued tool call. Its
//! optional context projection remains a user-authored local-execution
//! message.

use omp_core::{Str, Ulid};
use omp_dom::{Op, PropKey, Txn, Value};
use omp_session::{
	Session,
	projection::{LOCAL_CONTEXT_EXCLUDED, LOCAL_CONTEXT_PROP},
};
use omp_tool::RegistryError;
use serde_json::value::RawValue;
use strum::{EnumProperty, IntoStaticStr};

use crate::{
	Inference, Kernel, KernelError, KernelEvent, RunControl, TurnOutcome, TurnStop,
	loop_::{ReadyCall, cancelled_outcome, current_turn, outcome},
};

/// DOM property selecting the dedicated local-run presenter.
pub const LOCAL_PRESENTATION_PROP: &str = "presentation";
/// [`LOCAL_PRESENTATION_PROP`] value for user-local execution.
pub const LOCAL_PRESENTATION_VALUE: &str = "local-run";
/// DOM property distinguishing `!` from `$`.
pub const LOCAL_KIND_PROP: &str = "local-kind";
/// DOM property carrying the submitted command/code without requiring an
/// actor to decode tool arguments.
pub const LOCAL_INPUT_PROP: &str = "local-input";
/// [`LOCAL_CONTEXT_PROP`] value allowing the completed run into context.
pub const LOCAL_CONTEXT_INCLUDED: &str = "included";

/// Closed user-local executor roster.
#[derive(Clone, Copy, Debug, EnumProperty, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "snake_case")]
pub enum LocalRunKind {
	/// `!` — the stateful in-process Bash interpreter.
	#[strum(props(input = "command"))]
	Bash,
	/// `$` — the persistent Python eval kernel.
	#[strum(props(input = "code", language = "py"))]
	Eval,
}

/// One user-local invocation the host asked to run without inference.
#[derive(Clone, Debug)]
pub struct LocalRun {
	/// Executor selected by the submitted prefix.
	pub kind:    LocalRunKind,
	/// Command or code after the prefix.
	pub input:   Str,
	/// Keep the completed run out of the model's context.
	pub exclude: bool,
}

impl LocalRun {
	fn args(&self) -> Box<RawValue> {
		let input_key = self
			.kind
			.get_str("input")
			.expect("every local executor defines an input key");
		let mut args = serde_json::json!({});
		if let Some(language) = self.kind.get_str("language") {
			args["language"] = serde_json::json!(language);
		}
		args[input_key] = serde_json::json!(self.input.as_str());
		serde_json::value::to_raw_value(&args).expect("local arguments are JSON literals")
	}
}

impl<C: Inference> Kernel<C> {
	/// Input guards run before a turn or an executor starts. Unsubscribed input
	/// has exactly the old arguments and does not construct a hook payload.
	async fn judge_local(
		&self,
		session: &mut Session,
		run: &LocalRun,
		control: &RunControl,
	) -> Result<(Box<RawValue>, LocalRun), KernelError> {
		use omp_proto::toolhost::v1::HookEventId;
		use serde_json::{Value as Json, json};
		let event = match run.kind {
			LocalRunKind::Bash => HookEventId::HookEventUserBash,
			LocalRunKind::Eval => HookEventId::HookEventUserEval,
		};
		let Some(hooks) = self.lifecycle_hooks() else {
			return Ok((run.args(), run.clone()));
		};
		if !hooks.hook_gate().subscribed(event) && !hooks.hook_gate().native_subscribed(event) {
			return Ok((run.args(), run.clone()));
		}
		let meta = session.dom().get(session.dom().meta());
		let facts =
			meta.and_then(|node| node.prop(&PropKey::Custom(Str::new_static("prompt-facts"))));
		let cwd = match facts {
			Some(Value::Json(raw)) => serde_json::from_str::<Json>(raw.get())
				.ok()
				.and_then(|facts| facts["cwd"].as_str().map(str::to_owned)),
			_ => None,
		}
		.unwrap_or_else(|| {
			std::env::current_dir()
				.map_or_else(|_| String::from("."), |path| path.to_string_lossy().into_owned())
		});
		let sent = match run.kind {
			LocalRunKind::Bash => {
				json!({"command":run.input, "cwd":cwd, "exclude_from_context":run.exclude, "bash":null, "env_overrides":{}})
			},
			LocalRunKind::Eval => {
				json!({"code":run.input, "language":"py", "cwd":cwd, "exclude_from_context":run.exclude})
			},
		};
		let effective = tokio::select! {
			biased;
			() = control.cancelled() => return Err(crate::LifecycleHookError::Denied { event, reason: Str::new_static("local input cancelled") }.into()),
			result = hooks.gate(event, sent.clone()) => result?,
		};
		let refused = || crate::LifecycleHookError::Denied {
			event,
			reason: Str::new_static("input hook returned malformed effective execution arguments"),
		};
		let text = run
			.kind
			.get_str("input")
			.expect("every local executor defines an input key");
		let input = effective[text].as_str().ok_or_else(refused)?;
		let exclude = effective["exclude_from_context"]
			.as_bool()
			.ok_or_else(refused)?;
		let effective_run = LocalRun { kind: run.kind, input: Str::from(input), exclude };
		let unsupported =
			|reason| crate::LifecycleHookError::Denied { event, reason: Str::new_static(reason) };
		let object = effective.as_object().ok_or_else(refused)?;
		let allowed: &[&str] = match run.kind {
			LocalRunKind::Bash => &["command", "cwd", "exclude_from_context", "bash", "env_overrides"],
			LocalRunKind::Eval => &["code", "language", "cwd", "exclude_from_context"],
		};
		if object.keys().any(|key| !allowed.contains(&key.as_str())) {
			return Err(unsupported("input hook returned unsupported field").into());
		}
		let mut args: Json = serde_json::from_str(run.args().get())?;
		args[text] = input.into();
		if run.kind == LocalRunKind::Bash {
			match effective.get("bash") {
				Some(&Json::Null) => {},
				Some(_) => return Err(unsupported("input hook bash IR rewrite is unsupported").into()),
				None => return Err(refused().into()),
			}
			let env = effective["env_overrides"].as_object().ok_or_else(refused)?;
			if env
				.values()
				.any(|value| !value.is_null() && !value.is_string())
			{
				return Err(refused().into());
			}
			args["env"] = Json::Object(env.clone());
			let next_cwd = effective["cwd"].as_str().ok_or_else(refused)?;
			if next_cwd != cwd {
				args["cwd"] = next_cwd.into();
			}
		} else {
			if effective["language"].as_str().ok_or_else(refused)? != "py" {
				return Err(unsupported("input hook eval language rewrite is unsupported").into());
			}
			if effective["cwd"].as_str().ok_or_else(refused)? != cwd {
				return Err(unsupported("input hook eval cwd rewrite is unsupported").into());
			}
		}
		Ok((serde_json::value::to_raw_value(&args)?, effective_run))
	}

	/// Runs one user-local command as its own turn: no user message and no
	/// inference. The tool executor and cancellation scope are reused, while
	/// the journaled DOM identity remains `presentation=local-run`.
	pub async fn run_local(
		&mut self,
		session: &mut Session,
		run: LocalRun,
		control: RunControl,
	) -> Result<TurnOutcome, KernelError> {
		if control.is_expired() || self.cancel.is_session_cancelled() {
			return Ok(cancelled_outcome());
		}
		let name: &'static str = run.kind.into();
		let identity = self
			.dispatcher
			.registry()
			.resolved_identity(name)
			.ok_or_else(|| RegistryError::UnknownTool { name: Str::new_static(name) })?;
		let (args, run) = self.judge_local(session, &run, &control).await?;
		let turn_cancel = self.cancel.begin_turn();
		session.begin_turn()?;
		self.apply_live_components(session)?;
		let call_id = Str::new(format!("local-{}", Ulid::generate()));
		let entry = session.call(
			Str::new_static(name),
			crate::journal_revision(&identity.rev),
			call_id.clone(),
			None,
			Some(args.clone()),
			None,
		)?;
		self.apply_live_components(session)?;
		let turn = current_turn(session)?;
		let Some(element) = session.dom().children(turn).last().copied() else {
			return Err(KernelError::MissingResponseStart);
		};
		let context = if run.exclude {
			LOCAL_CONTEXT_EXCLUDED
		} else {
			LOCAL_CONTEXT_INCLUDED
		};
		session.patch(Txn {
			cause: entry,
			label: Some(Str::new_static("local.run")),
			ops:   vec![
				Op::Set {
					h:     element,
					prop:  PropKey::Custom(Str::new_static(LOCAL_PRESENTATION_PROP)),
					value: Value::Str(Str::new_static(LOCAL_PRESENTATION_VALUE)),
				},
				Op::Set {
					h:     element,
					prop:  PropKey::Custom(Str::new_static(LOCAL_KIND_PROP)),
					value: Value::Str(Str::new_static(name)),
				},
				Op::Set {
					h:     element,
					prop:  PropKey::Custom(Str::new_static(LOCAL_INPUT_PROP)),
					value: Value::Str(run.input.clone()),
				},
				Op::Set {
					h:     element,
					prop:  PropKey::Custom(Str::new_static(LOCAL_CONTEXT_PROP)),
					value: Value::Str(Str::new_static(context)),
				},
			],
		})?;
		self.events.publish(KernelEvent::ToolReady {
			call_id: call_id.clone(),
			name:    identity.name.clone(),
		});
		let mut steering = Vec::new();
		let dispatched = self
			.dispatch_call(
				session,
				ReadyCall { entry, identity, call_id, args },
				&turn_cancel,
				&control,
				&mut steering,
			)
			.await;
		// Steering typed while a local command runs has no inference to
		// land in; it goes back to the mailbox for the next model turn.
		for (text, attachments) in steering {
			let _ = self
				.mailbox_tx
				.send(crate::Up::Steer { text, attachments, author: None });
		}
		let stop = match dispatched {
			Ok(_) if turn_cancel.is_turn_cancelled() => TurnStop::Cancelled,
			Ok(true) | Err(_) => TurnStop::Failed,
			Ok(false) => TurnStop::Completed,
		};
		self.events.publish(KernelEvent::TurnEnded { stop });
		dispatched.map(|_| outcome(stop, String::new(), 0, 0))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn local_run_names_and_argument_wire_format_are_stable() {
		for (kind, name, expected) in [
			(LocalRunKind::Bash, "bash", r#"{"command":"say \"hi\"\nλ"}"#),
			(LocalRunKind::Eval, "eval", r#"{"language":"py","code":"say \"hi\"\nλ"}"#),
		] {
			let actual_name: &'static str = kind.into();
			assert_eq!(actual_name, name);
			let run = LocalRun { kind, input: Str::new_static("say \"hi\"\nλ"), exclude: false };
			assert_eq!(run.args().get(), expected, "{kind:?}");
		}
	}
}
