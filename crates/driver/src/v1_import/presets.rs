//! The `modelPresets` key of the `settings` step (ADR 0057, slice P3).
//!
//! # v1 shape
//!
//! v1 keeps named model presets under `modelPresets` in the user
//! `config.yml`, one mapping per preset:
//!
//! ```yaml
//! modelPresets:
//!   fast:
//!     modelRoles: { default: anthropic/claude-haiku, smol: openai/gpt-mini }
//!     defaultThinkingLevel: low
//! ```
//!
//! Taken from upstream can1357/oh-my-pi at `c308970263`:
//! `packages/coding-agent/src/config/model-presets.ts` (`parseModelPreset`,
//! `PRESET_NAME_PATTERN`, `isDefaultThinkingLevel`) and
//! `packages/coding-agent/src/config/model-settings.ts` (`ModelPreset`,
//! `cfgModelPresets`, id `modelPresets`, type `record`). v1 also accepted
//! presets in a project config; v2 does not (ADR 0057 O4).
//!
//! # Mapping rules
//!
//! Each v1 preset becomes one entry of `ai_model_presets`, the
//! `omp_catalog::presets` convar: `<name> { roles { <role> <selector> }
//! thinking <effort> }`.
//!
//! - The name must pass `omp_catalog::presets::is_preset_name`, the same
//!   `^[a-zA-Z][\w-]*$` rule v1 used.
//! - `modelRoles` must be a mapping. Each value must be a non-blank string,
//!   copied verbatim, so a `:auto` selector suffix survives.
//! - `defaultThinkingLevel`: absent or null leaves the effort alone. One of
//!   `minimal`, `low`, `medium`, `high`, `xhigh`, `max` becomes `thinking`.
//!   `auto` is kept out of the preset (a v2 preset cannot hold it, ADR 0057
//!   D2): the preset imports with its roles and the report says the effort was
//!   not kept. Any other value, `off` included, makes the preset unmappable.
//! - Other fields of a v1 preset are ignored, as v1 ignored them.
//! - Every mapped preset is then checked alone by the `ai_model_presets`
//!   validator in a scratch `Ctx`. One it refuses is unmappable, so the
//!   convar's own rules have the last word.
//!
//! An unmappable preset is reported with its reason and kept as a comment in
//! `config.cfg`; it is never dropped silently. Project `config.yml` files
//! cannot take presets (the convar is not project-scoped): every preset there
//! is reported as not migratable and kept as a comment.

use omp_catalog::presets::{AI_MODEL_PRESETS, is_preset_name};
use omp_con::{Ctx, Kv, Origin, Value};
use omp_core::Str;
use thiserror::Error;

use super::{
	ImportMode, ImportOutcome,
	report::{Attention, NotMigratable, SkipReason},
};
use crate::legacy_settings::{LegacyMap, LegacyValue};

/// The v1 settings key that holds the presets.
pub(super) const KEY: &str = "modelPresets";

/// Thinking efforts v1 and v2 both name, as `defaultThinkingLevel` spells them.
const EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// The result of mapping one `modelPresets` value.
#[derive(Debug, Default)]
pub(super) struct Plan {
	/// One `(subject, outcome)` per v1 preset, in document order.
	pub(super) entries:  Vec<(String, ImportOutcome)>,
	/// The `ai_model_presets` line for the mapped presets, if any.
	pub(super) line:     Option<String>,
	/// Comment lines (with the `// ` prefix) for presets not written.
	pub(super) comments: Vec<String>,
}

/// Maps `document`'s `modelPresets` for one destination. `None` when the
/// document has no `modelPresets` key. `assigned` says the destination cfg
/// already sets `ai_model_presets`, which is then never replaced.
pub(super) fn plan(
	document: &LegacyMap,
	project: bool,
	assigned: bool,
	mode: ImportMode,
) -> Option<Plan> {
	let value = document.get(KEY)?;
	let LegacyValue::Map(presets) = value else {
		return Some(Plan {
			entries: vec![(
				KEY.to_owned(),
				ImportOutcome::NotMigratable(NotMigratable::ValueRejected),
			)],
			comments: vec![format!("// {KEY}: not a mapping of presets, not imported")],
			..Plan::default()
		});
	};
	let mut plan = Plan::default();
	let mut accepted = Vec::new();
	for (name, preset) in presets.iter() {
		let subject = format!("{KEY}.{name} -> {}", AI_MODEL_PRESETS.name());
		let mapped = match convert(name, preset) {
			Ok(mapped) => mapped,
			Err(failure) => {
				plan
					.entries
					.push((subject, ImportOutcome::NotMigratable(NotMigratable::ValueRejected)));
				plan
					.comments
					.push(PresetComment { name: name.clone(), failure }.to_string());
				continue;
			},
		};
		if project {
			plan
				.entries
				.push((subject, ImportOutcome::NotMigratable(NotMigratable::NotProjectScoped)));
			plan
				.comments
				.push(format!("// {KEY}.{name}: set it in your user config"));
			continue;
		}
		if !validates(name, &mapped.value) {
			plan
				.entries
				.push((subject, ImportOutcome::NotMigratable(NotMigratable::ValueRejected)));
			plan
				.comments
				.push(format!("// {KEY}.{name}: ai_model_presets refuses it"));
			continue;
		}
		let outcome = if assigned {
			ImportOutcome::Skipped(SkipReason::TargetExists)
		} else if mapped.thinking_auto {
			ImportOutcome::NeedsAttention(Attention::ThinkingNotKept)
		} else if mode == ImportMode::Apply {
			ImportOutcome::Imported
		} else {
			ImportOutcome::WouldImport
		};
		if !assigned {
			accepted.push((name.clone(), mapped.value));
		}
		plan.entries.push((subject, outcome));
	}
	if !accepted.is_empty() {
		plan.line = Some(format!("{} {}", AI_MODEL_PRESETS.name(), Value::Kv(Kv(accepted))));
	}
	Some(plan)
}

/// One v1 preset mapped to a v2 preset value.
struct Mapped {
	/// The `ai_model_presets` entry value: `{ roles {...} [thinking <effort>]
	/// }`.
	value:         Value,
	/// v1 said `defaultThinkingLevel: auto`, which the value does not keep.
	thinking_auto: bool,
}

/// Maps one v1 preset, or says why it cannot be.
/// Why one v1 preset cannot become a v2 preset.
#[derive(Debug, Error)]
enum ConvertError {
	#[error("the name must start with a letter, then letters, digits, `-` or `_`")]
	BadName,
	#[error("it is not a mapping")]
	NotAMapping,
	#[error("`modelRoles` is missing or not a mapping")]
	RolesMissing,
	#[error("role `{role}` is not a model selector")]
	RoleNotSelector { role: String },
	#[error("`defaultThinkingLevel` is not a thinking level")]
	ThinkingLevel,
}

/// The comment line that keeps an unmappable v1 preset visible in `config.cfg`.
#[derive(Debug, Error)]
#[error("// modelPresets.{name}: {failure}")]
struct PresetComment {
	name:    Str,
	#[source]
	failure: ConvertError,
}

fn convert(name: &str, preset: &LegacyValue) -> Result<Mapped, ConvertError> {
	if !is_preset_name(name) {
		return Err(ConvertError::BadName);
	}
	let LegacyValue::Map(fields) = preset else {
		return Err(ConvertError::NotAMapping);
	};
	let Some(LegacyValue::Map(roles)) = fields.get("modelRoles") else {
		return Err(ConvertError::RolesMissing);
	};
	let mut role_values = Vec::with_capacity(roles.iter().len());
	for (role, selector) in roles.iter() {
		match selector.as_str() {
			Some(selector) if !selector.trim().is_empty() => {
				role_values.push((role.clone(), Value::Str(Str::from(selector))));
			},
			_ => return Err(ConvertError::RoleNotSelector { role: role.clone() }),
		}
	}
	let mut parts = vec![(Str::new_static("roles"), Value::Kv(Kv(role_values)))];
	let mut thinking_auto = false;
	match fields.get("defaultThinkingLevel") {
		None | Some(LegacyValue::Null) => {},
		Some(level) => match level.as_str() {
			Some("auto") => thinking_auto = true,
			Some(level) if EFFORTS.contains(&level) => {
				parts.push((Str::new_static("thinking"), Value::Str(Str::from(level))));
			},
			_ => return Err(ConvertError::ThinkingLevel),
		},
	}
	Ok(Mapped { value: Value::Kv(Kv(parts)), thinking_auto })
}

/// Whether `ai_model_presets` accepts this one preset, judged alone in a
/// scratch context so no other preset or live setting can affect the answer.
fn validates(name: &str, value: &Value) -> bool {
	let ctx = Ctx::new();
	ctx.set(
		AI_MODEL_PRESETS.name(),
		Value::Kv(Kv(vec![(Str::from(name), value.clone())])),
		Origin::Archive,
	)
	.is_ok()
}
