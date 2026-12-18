//! Named model presets (ADR 0057, slice P1): the `ai_model_presets` convar,
//! its validator, and the pure save and apply over the console.
//!
//! A preset is a named snapshot of `ai_model_roles` and `ai_default_thinking`.
//! Apply validates the stored preset first, then writes the roles as **one
//! whole value** (the way the model picker's role write does), then the
//! thinking effort, then `writecfg`. The console has no rollback, so when the
//! thinking write fails after the roles write, apply writes the captured
//! previous roles back.
//!
//! Apply does not read `ai_model_role_storage`: nothing consumes that scope
//! yet, so apply writes where the picker writes, the global `config.cfg`
//! (owner answer O3). Presets are global only; the convar is not `project`, so
//! a project cfg cannot define one (owner answer O4).
//!
//! Every leaf is a string. The console's kv-leaf inference reads a bare
//! `true`, `false`, integer or float as a non-string, so the validator refuses
//! such a leaf: a preset value can never change type on reload.

use omp_con::{ConError, ConResult, Ctx, Kv, Source, Value};
use omp_core::Str;

use crate::{
	ThinkingEffort,
	selection::selector_chain_valid,
	settings::{AI_DEFAULT_THINKING, AI_MODEL_ROLES},
};

/// Field of a preset holding role name to model selector.
const ROLES: &str = "roles";
/// Field of a preset holding the default thinking effort.
const THINKING: &str = "thinking";

omp_con::var! {
	/// Named model presets: a name to `{roles {<role> <selector> …} thinking <effort>}`.
	pub static AI_MODEL_PRESETS = ai_model_presets: Kv {
		default: Kv::new(),
		validate: validate_presets,
		flags: archive,
	};
}

fn validate_presets(_: &Ctx, value: &Kv) -> Result<(), Str> {
	check_presets(value).map_err(|_| {
		Str::new_static(
			"model presets map a name (a letter, then letters, digits, `-` or `_`) to `{roles \
			 {<role> <selector> …} thinking <effort>}`; every leaf is a string that does not read as \
			 a boolean or a number",
		)
	})
}

/// Why a stored or saved preset value is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PresetFault {
	/// The name does not match `^[a-zA-Z][A-Za-z0-9_-]*$`.
	#[error("a preset name starts with a letter, then letters, digits, `-` or `_`")]
	Name,
	/// Two presets share one name.
	#[error("a preset name appears twice")]
	DuplicateName,
	/// The preset is not a block of `roles` and an optional `thinking`.
	#[error("a preset is a block of `roles` and an optional `thinking`")]
	Shape,
	/// A role name is empty or appears twice.
	#[error("preset role names are non-empty and appear once")]
	Role,
	/// A selector is not a non-empty string that stays a string on reload.
	#[error("a preset selector is a non-empty string that does not read as a boolean or a number")]
	Selector,
	/// The thinking effort is not one `ai_default_thinking` accepts.
	#[error("a preset thinking effort is one of off, minimal, low, medium, high, xhigh or max")]
	Thinking,
}

/// Failure to save or apply a model preset.
#[derive(Debug, thiserror::Error)]
pub enum PresetError {
	/// The name does not match `^[a-zA-Z][A-Za-z0-9_-]*$`.
	#[error("`{name}` is not a valid preset name: use a letter, then letters, digits, `-` or `_`")]
	InvalidName {
		/// The name as given.
		name: Str,
	},
	/// No preset has this name.
	#[error("no model preset named `{name}`")]
	Missing {
		/// The name as given.
		name: Str,
	},
	/// The preset's values are refused; nothing was written.
	#[error("model preset `{name}` is invalid")]
	Invalid {
		/// The preset's name.
		name:  Str,
		/// What is wrong with it.
		#[source]
		fault: PresetFault,
	},
	/// Writing `ai_model_presets` failed; nothing changed.
	#[error("writing the model presets failed")]
	Presets(#[source] ConError),
	/// Writing `ai_model_roles` failed; nothing changed.
	#[error("writing the model roles failed")]
	Roles(#[source] ConError),
	/// Writing `ai_default_thinking` failed; the previous roles were written
	/// back.
	#[error("writing the thinking effort failed; the previous model roles were restored")]
	Thinking(#[source] ConError),
	/// Writing `ai_default_thinking` failed, and writing the previous roles
	/// back failed too: the preset's roles stay applied.
	#[error("writing the thinking effort failed, then restoring the previous model roles failed")]
	Restore(#[source] ConError),
	/// `writecfg` failed: the change holds for this session only.
	#[error("saving config.cfg failed; the change holds for this session only")]
	Save(#[source] ConError),
}

/// One stored preset.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPreset {
	/// Role name to model selector, as `ai_model_roles` holds them. A
	/// selector keeps its `:auto` thinking suffix.
	pub roles:    Kv,
	/// Default thinking effort; `None` leaves `ai_default_thinking` alone.
	pub thinking: Option<ThinkingEffort>,
}

impl ModelPreset {
	fn from_value(value: &Value) -> Result<Self, PresetFault> {
		check_preset(value)?;
		let Value::Kv(fields) = value else {
			return Err(PresetFault::Shape);
		};
		let Some(Value::Kv(roles)) = fields.get(ROLES) else {
			return Err(PresetFault::Shape);
		};
		let thinking = fields
			.get(THINKING)
			.and_then(Value::as_str)
			.and_then(|effort| effort.parse().ok());
		Ok(Self { roles: roles.clone(), thinking })
	}

	fn to_value(&self) -> Value {
		let mut fields = vec![(Str::new_static(ROLES), Value::Kv(self.roles.clone()))];
		if let Some(thinking) = self.thinking {
			let effort: &'static str = thinking.into();
			fields.push((Str::new_static(THINKING), Value::Str(Str::new_static(effort))));
		}
		Value::Kv(Kv(fields))
	}
}

/// What a preset apply left overridden.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PresetApplied {
	/// Roles, sorted by name, whose value differs from the preset's: in the
	/// effective `ai_model_roles` (an engagement layer outranks the write), or
	/// in a project overlay of it, which outranks the saved value on the next
	/// start.
	pub shadowed_roles:    Vec<Str>,
	/// Whether the effective `ai_default_thinking` differs from the preset's.
	pub shadowed_thinking: bool,
}

/// Whether `name` is a valid preset name: `^[a-zA-Z][A-Za-z0-9_-]*$`.
#[must_use]
pub fn is_preset_name(name: &str) -> bool {
	let mut chars = name.chars();
	chars
		.next()
		.is_some_and(|first| first.is_ascii_alphabetic())
		&& chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Saves the effective `ai_model_roles` and `ai_default_thinking` as preset
/// `name`, replacing a preset of that name, as one whole `ai_model_presets`
/// write, then `writecfg`.
///
/// # Errors
///
/// [`PresetError::InvalidName`] for a bad name, [`PresetError::Invalid`] when
/// a current selector would not stay a string, [`PresetError::Presets`] when
/// the write fails, [`PresetError::Save`] when `writecfg` fails.
pub fn save_preset(ctx: &Ctx, name: &str) -> Result<ModelPreset, PresetError> {
	if !is_preset_name(name) {
		return Err(PresetError::InvalidName { name: Str::from(name) });
	}
	let preset = ModelPreset {
		roles:    AI_MODEL_ROLES.get(ctx),
		thinking: Some(AI_DEFAULT_THINKING.get(ctx)),
	};
	let value = preset.to_value();
	check_preset(&value).map_err(|fault| PresetError::Invalid { name: Str::from(name), fault })?;
	let mut presets = AI_MODEL_PRESETS.get(ctx);
	presets.0.retain(|(other, _)| other.as_str() != name);
	presets.0.push((Str::from(name), value));
	console(ctx, &format!("{} {}", AI_MODEL_PRESETS.name(), Value::Kv(presets)))
		.map_err(PresetError::Presets)?;
	console(ctx, "writecfg").map_err(PresetError::Save)?;
	Ok(preset)
}

/// Applies preset `name` through the console: see [`apply_preset_with`].
///
/// # Errors
///
/// As [`apply_preset_with`].
pub fn apply_preset(ctx: &Ctx, name: &str) -> Result<PresetApplied, PresetError> {
	apply_preset_with(ctx, name, |script| console(ctx, script))
}

/// Applies preset `name`, sending each console write through `exec`.
///
/// The stored preset is validated before anything is written. Then the roles
/// go out as one whole `ai_model_roles` value, then the thinking effort (when
/// the preset has one), then `writecfg`. When the thinking write fails, the
/// roles value captured before the apply is written back. Where the roles
/// land does not depend on `ai_model_role_storage`.
///
/// # Errors
///
/// [`PresetError::Missing`], [`PresetError::Invalid`] and
/// [`PresetError::Roles`] change nothing; [`PresetError::Thinking`] means the
/// previous roles are back; [`PresetError::Restore`] means they could not be
/// restored; [`PresetError::Save`] means the preset holds for this session
/// only.
pub fn apply_preset_with(
	ctx: &Ctx,
	name: &str,
	mut exec: impl FnMut(&str) -> ConResult<()>,
) -> Result<PresetApplied, PresetError> {
	let presets = AI_MODEL_PRESETS.get(ctx);
	let Some(stored) = presets
		.iter()
		.rev()
		.find_map(|(other, value)| (other.as_str() == name).then_some(value))
	else {
		return Err(PresetError::Missing { name: Str::from(name) });
	};
	let preset = ModelPreset::from_value(stored)
		.map_err(|fault| PresetError::Invalid { name: Str::from(name), fault })?;
	let previous = AI_MODEL_ROLES.get(ctx);
	let roles = AI_MODEL_ROLES.name();
	exec(&format!("{roles} {}", Value::Kv(preset.roles.clone()))).map_err(PresetError::Roles)?;
	if let Some(thinking) = preset.thinking {
		let effort: &'static str = thinking.into();
		if let Err(error) = exec(&format!("{} {effort}", AI_DEFAULT_THINKING.name())) {
			return Err(match exec(&format!("{roles} {}", Value::Kv(previous))) {
				Ok(()) => PresetError::Thinking(error),
				Err(restore) => PresetError::Restore(restore),
			});
		}
	}
	let applied = shadows(ctx, &preset);
	exec("writecfg").map_err(PresetError::Save)?;
	Ok(applied)
}

fn console(ctx: &Ctx, script: &str) -> ConResult<()> {
	ctx.exec(script, Source::Console).map(drop)
}

/// Re-reads the effective roles and thinking effort, and the project overlay
/// of the roles, and names what differs from `preset`.
fn shadows(ctx: &Ctx, preset: &ModelPreset) -> PresetApplied {
	let mut shadowed_roles = differing_roles(&preset.roles, &AI_MODEL_ROLES.get(ctx));
	if let Some(Value::Kv(project)) = ctx.project_value(AI_MODEL_ROLES.name()) {
		shadowed_roles.extend(differing_roles(&preset.roles, &project));
	}
	shadowed_roles.sort_unstable();
	shadowed_roles.dedup();
	let shadowed_thinking = preset
		.thinking
		.is_some_and(|thinking| thinking != AI_DEFAULT_THINKING.get(ctx));
	PresetApplied { shadowed_roles, shadowed_thinking }
}

fn differing_roles(expected: &Kv, actual: &Kv) -> Vec<Str> {
	expected
		.iter()
		.chain(actual.iter())
		.filter(|(role, _)| expected.get(role.as_str()) != actual.get(role.as_str()))
		.map(|(role, _)| role.clone())
		.collect()
}

fn check_presets(presets: &Kv) -> Result<(), PresetFault> {
	for (index, (name, preset)) in presets.iter().enumerate() {
		if !is_preset_name(name.as_str()) {
			return Err(PresetFault::Name);
		}
		if presets.iter().take(index).any(|(other, _)| other == name) {
			return Err(PresetFault::DuplicateName);
		}
		check_preset(preset)?;
	}
	Ok(())
}

fn check_preset(preset: &Value) -> Result<(), PresetFault> {
	let Value::Kv(fields) = preset else {
		return Err(PresetFault::Shape);
	};
	let mut roles = None;
	let mut thinking = None;
	for (key, value) in fields.iter() {
		let slot = match key.as_str() {
			ROLES => &mut roles,
			THINKING => &mut thinking,
			_ => return Err(PresetFault::Shape),
		};
		if slot.replace(value).is_some() {
			return Err(PresetFault::Shape);
		}
	}
	let Some(Value::Kv(roles)) = roles else {
		return Err(PresetFault::Shape);
	};
	for (index, (role, selector)) in roles.iter().enumerate() {
		if role.trim().is_empty() || roles.iter().take(index).any(|(other, _)| other == role) {
			return Err(PresetFault::Role);
		}
		if !selector
			.as_str()
			.is_some_and(|text| stays_a_string(text) && selector_chain_valid(text))
		{
			return Err(PresetFault::Selector);
		}
	}
	if let Some(thinking) = thinking
		&& thinking
			.as_str()
			.is_none_or(|effort| effort.parse::<ThinkingEffort>().is_err())
	{
		return Err(PresetFault::Thinking);
	}
	Ok(())
}

/// Whether `text` is non-empty and stays a string through the console's
/// kv-leaf inference, which reads `true`, `false`, integers and floats as
/// non-strings.
pub(crate) fn stays_a_string(text: &str) -> bool {
	!text.trim().is_empty()
		&& text != "true"
		&& text != "false"
		&& text.parse::<i64>().is_err()
		&& text.parse::<f64>().is_err()
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use omp_con::Origin;
	use parking_lot::Mutex;

	use super::*;
	use crate::settings::{AI_MODEL_ROLE_STORAGE, ModelRoleStorage};

	const fn sn(text: &'static str) -> Str {
		Str::new_static(text)
	}

	/// A console whose `writecfg` keeps the saved text.
	fn saving_ctx() -> (Ctx, Arc<Mutex<String>>) {
		let saved = Arc::new(Mutex::new(String::new()));
		let sink = Arc::clone(&saved);
		let ctx = Ctx::builder()
			.saver(move |_, contents| {
				contents.clone_into(&mut sink.lock());
				Ok(())
			})
			.build();
		(ctx, saved)
	}

	fn run(ctx: &Ctx, line: &str) {
		ctx.exec(line, Source::Console).expect(line);
	}

	#[test]
	fn a_saved_preset_round_trips_through_config_and_apply() {
		let (ctx, saved) = saving_ctx();
		run(
			&ctx,
			r#"ai_model_roles {default anthropic/claude-sonnet-4-5 smol "openai/gpt-5-mini:auto"}"#,
		);
		run(&ctx, "ai_default_thinking low");
		let preset = save_preset(&ctx, "fast").expect("save");
		assert_eq!(preset.thinking, Some(ThinkingEffort::Low));
		let config = saved.lock().clone();
		assert!(
			config
				.lines()
				.any(|line| line.starts_with("ai_model_presets ")),
			"the preset is saved:\n{config}"
		);

		// The next start replays the saved config: every leaf is still a string.
		let next = Ctx::new();
		next
			.exec(&config, Source::Config(sn("config.cfg")))
			.expect("replay the saved config");
		assert_eq!(AI_MODEL_PRESETS.get(&next), AI_MODEL_PRESETS.get(&ctx));

		run(&ctx, "ai_model_roles {default other/model}");
		run(&ctx, "ai_default_thinking high");
		let applied = apply_preset(&ctx, "fast").expect("apply");
		assert_eq!(applied, PresetApplied::default());
		assert_eq!(AI_MODEL_ROLES.get(&ctx), preset.roles);
		assert_eq!(
			AI_MODEL_ROLES.get(&ctx).get("smol").and_then(Value::as_str),
			Some("openai/gpt-5-mini:auto"),
			"the `:auto` selector survives"
		);
		assert_eq!(AI_DEFAULT_THINKING.get(&ctx), ThinkingEffort::Low);
		let config = saved.lock().clone();
		assert!(
			config.lines().any(|line| line == "ai_default_thinking low"),
			"apply saves config.cfg:\n{config}"
		);
	}

	#[test]
	fn a_failing_thinking_write_restores_the_previous_roles() {
		let (ctx, _saved) = saving_ctx();
		run(&ctx, "ai_model_presets {fast {roles {default fast/model} thinking low}}");
		run(&ctx, "ai_model_roles {default kept/model smol kept/small}");
		let before = AI_MODEL_ROLES.get(&ctx);
		let mut writes = Vec::new();
		let error = apply_preset_with(&ctx, "fast", |script| {
			writes.push(script.to_owned());
			if script.starts_with("ai_default_thinking ") {
				Err(ConError::NoSaver)
			} else {
				console(&ctx, script)
			}
		})
		.expect_err("the thinking write fails");
		assert!(matches!(error, PresetError::Thinking(ConError::NoSaver)), "{error:?}");
		assert_eq!(writes.len(), 3, "roles, thinking, then the restore: {writes:?}");
		assert!(writes[0].contains("fast/model"), "the preset's roles went out first: {writes:?}");
		assert_eq!(AI_MODEL_ROLES.get(&ctx), before, "the previous roles are back");
		assert_eq!(AI_DEFAULT_THINKING.get(&ctx), ThinkingEffort::High);
	}

	#[test]
	fn leaves_the_console_reads_as_non_strings_are_refused() {
		let ctx = Ctx::new();
		for leaf in ["true", "false", "1", "1.5"] {
			for line in [
				format!("ai_model_presets {{p {{roles {{default {leaf}}}}}}}"),
				format!("ai_model_presets {{p {{roles {{default a/b}} thinking {leaf}}}}}"),
			] {
				assert!(ctx.exec(&line, Source::Console).is_err(), "`{line}` is refused");
			}
			// The same text as a typed string is refused too: it would reload as
			// a non-string.
			let roles = Kv(vec![(sn("default"), Value::Str(Str::from(leaf)))]);
			let preset = Kv(vec![(sn("roles"), Value::Kv(roles))]);
			let typed = Kv(vec![(sn("p"), Value::Kv(preset))]);
			assert!(AI_MODEL_PRESETS.set(&ctx, typed).is_err(), "string `{leaf}` is refused");
		}
		assert_eq!(AI_MODEL_PRESETS.get(&ctx), Kv::new());
		for line in [
			"ai_model_presets {1fast {roles {default a/b}}}",
			"ai_model_presets {p {roles {default a/b}} p {roles {default a/b}}}",
			"ai_model_presets {p {roles {default a/b} extra x}}",
			"ai_model_presets {p {thinking low}}",
			"ai_model_presets {p {roles {default a/b} thinking auto}}",
		] {
			assert!(ctx.exec(line, Source::Console).is_err(), "`{line}` is refused");
		}
		run(&ctx, "ai_model_presets {p {roles {default a/b}} q-2 {roles {} thinking xhigh}}");
		assert!(matches!(save_preset(&ctx, "-x"), Err(PresetError::InvalidName { .. })));
		assert!(matches!(apply_preset(&ctx, "nope"), Err(PresetError::Missing { .. })));
	}

	#[test]
	fn apply_writes_where_the_picker_writes_whatever_the_role_storage() {
		let (ctx, saved) = saving_ctx();
		AI_MODEL_ROLE_STORAGE
			.set(&ctx, ModelRoleStorage::Project)
			.expect("role storage");
		run(&ctx, "ai_model_presets {p {roles {default a/b}}}");
		apply_preset(&ctx, "p").expect("apply");
		assert_eq!(ctx.value_origin("ai_model_roles").expect("origin"), Origin::Session);
		assert_eq!(ctx.project_value("ai_model_roles"), None);
		let config = saved.lock().clone();
		assert!(
			config
				.lines()
				.any(|line| line.starts_with("ai_model_roles ") && line.contains("a/b")),
			"the roles reach config.cfg:\n{config}"
		);
	}

	#[test]
	fn a_role_an_overlay_or_engagement_shadows_is_reported_by_name() {
		let (ctx, _saved) = saving_ctx();
		run(&ctx, "ai_model_presets {p {roles {default a/b smol c/d} thinking low}}");
		let project = Kv(vec![
			(sn("default"), Value::Str(sn("a/b"))),
			(sn("smol"), Value::Str(sn("project/small"))),
		]);
		AI_MODEL_ROLES
			.set_in(&ctx, project, Origin::Project)
			.expect("project overlay");
		let applied = apply_preset(&ctx, "p").expect("apply");
		assert_eq!(applied.shadowed_roles, [sn("smol")]);
		assert!(!applied.shadowed_thinking);

		let engaged = Kv(vec![(sn("default"), Value::Str(sn("director/model")))]);
		let layer = ctx.push_layer(sn("director"), &[(sn("ai_model_roles"), Value::Kv(engaged))]);
		let applied = apply_preset(&ctx, "p").expect("apply under an engagement");
		assert_eq!(applied.shadowed_roles, [sn("default"), sn("smol")]);
		ctx.pop_layer(layer);
	}
}
