//! The arguments of the `task` tool and their one canonical form.
//!
//! The model may send one child flat (`{task, agent, ...}`) or a batch
//! (`{context, tasks: [...]}`). A guard that reads one shape must not miss the
//! other, so every gate turns the arguments into the batch form with
//! [`canonical_args`] before it asks anyone, and the call runs that form. The
//! types are here, and not beside the tool, because the gates cannot depend on
//! the tool's crate.

use std::borrow::Cow;

use omp_core::Str;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ToolIdentity;

/// Stable name of the tool.
pub const TOOL: &str = "task";

/// The agent class of a child that names none.
pub const DEFAULT_AGENT: &str = "task";

/// The fields of [`ChildRequest`] on the wire.
const CHILD_FIELDS: [&str; 7] =
	["task", "name", "agent", "effort", "outputSchema", "schemaMode", "isolated"];

/// Requested enforcement for an effective output schema.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	serde::Deserialize,
	Eq,
	PartialEq,
	schemars::JsonSchema,
	serde::Serialize,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", ascii_case_insensitive)]
pub enum SchemaMode {
	/// Keep bounded invalid output and surface the violation as a warning.
	#[default]
	Permissive,
	/// Turn every invalid final payload into a failed child.
	Strict,
}

/// Coarse per-child reasoning effort.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskEffort {
	/// Lowest reasoning level supported by the selected model.
	Lo,
	/// Middle reasoning level supported by the selected model.
	Med,
	/// Highest reasoning level supported by the selected model.
	Hi,
}

/// One requested child run.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChildRequest {
	/// Complete child assignment.
	pub task:          Str,
	/// Optional stable display name.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name:          Option<Str>,
	/// Agent class; omitted selects the configured default.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub agent:         Option<Str>,
	/// Coarse reasoning effort for this child.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub effort:        Option<TaskEffort>,
	/// Invocation-specific JSON output schema; its presence overrides the
	/// selected agent's schema.
	#[serde(rename = "outputSchema", skip_serializing_if = "Option::is_none")]
	pub output_schema: Option<serde_json::Value>,
	/// Validation behavior for a caller-provided or inherited output schema.
	#[serde(rename = "schemaMode", skip_serializing_if = "Option::is_none")]
	pub schema_mode:   Option<SchemaMode>,
	/// Run this child in an isolated whole-workspace view. The driver isolates
	/// every child regardless of this value; ADR 0007 records that no setting
	/// selects an isolation mode.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub isolated:      Option<bool>,
}

/// One concurrent batch request.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BatchRequest {
	/// Shared goal, constraints, and interface contract for every child.
	pub context: Str,
	/// Independent child assignments. The driver runs these concurrently.
	pub tasks:   Vec<ChildRequest>,
}

/// Model arguments for `task@2`.
///
/// The flat form preserves the established single-child contract. The batch
/// form adds shared context without forcing simple callers to wrap one item.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Params {
	/// One child request.
	Single(ChildRequest),
	/// Concurrent child requests.
	Batch(BatchRequest),
}

impl JsonSchema for Params {
	fn inline_schema() -> bool {
		true
	}

	fn schema_name() -> Cow<'static, str> {
		"TaskParams".into()
	}

	fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
		json_schema!({
			"type": "object",
			"properties": {
				"name": {"type": "string"},
				"agent": {"type": "string"},
				"task": {"type": "string"},
				"effort": {"type": "string", "enum": ["lo", "med", "hi"]},
				"outputSchema": {
					"oneOf": [
						{"type": "object"},
						{"type": "boolean"},
						{"type": "string"},
						{"type": "null"}
					]
				},
				"schemaMode": {"type": "string", "enum": ["permissive", "strict"]},
				"isolated": {"type": "boolean"},
				"context": {"type": "string"},
				"tasks": {
					"type": "array",
					"items": {
						"type": "object",
						"properties": {
							"name": {"type": "string"},
							"agent": {"type": "string"},
							"task": {"type": "string"},
							"effort": {"type": "string", "enum": ["lo", "med", "hi"]},
							"outputSchema": {
								"oneOf": [
									{"type": "object"},
									{"type": "boolean"},
									{"type": "string"},
									{"type": "null"}
								]
							},
							"schemaMode": {
								"type": "string",
								"enum": ["permissive", "strict"]
							},
							"isolated": {"type": "boolean"}
						},
						"required": ["task"],
						"additionalProperties": false
					}
				}
			},
			"oneOf": [
				{"required": ["task"]},
				{"required": ["context", "tasks"]}
			],
			"additionalProperties": false
		})
	}
}

impl Params {
	/// The one canonical form of both wire shapes: a batch in which every child
	/// names its agent class. Guards judge this form and the scheduler runs it.
	#[must_use]
	pub fn into_batch(self) -> BatchRequest {
		let mut batch = match self {
			Self::Single(child) => BatchRequest { context: Str::new_static(""), tasks: vec![child] },
			Self::Batch(batch) => batch,
		};
		for child in &mut batch.tasks {
			child
				.agent
				.get_or_insert_with(|| Str::new_static(DEFAULT_AGENT));
		}
		batch
	}

	/// Returns the number of requested children without allocating.
	#[must_use]
	pub const fn len(&self) -> usize {
		match self {
			Self::Single(_) => 1,
			Self::Batch(batch) => batch.tasks.len(),
		}
	}

	/// Returns whether the batch form omitted every child.
	#[must_use]
	pub const fn is_empty(&self) -> bool {
		matches!(self, Self::Batch(batch) if batch.tasks.is_empty())
	}
}

/// Why arguments of the `task` tool have no canonical form.
#[derive(Debug, thiserror::Error)]
pub enum TaskArgsError {
	/// The arguments are not one JSON object.
	#[error("the arguments of `task` must be one JSON object")]
	NotAnObject,
	/// The arguments mix the two forms, so they name two different requests.
	#[error(
		"the arguments of `task` mix its two forms: `{field}` belongs to one child, `context` and 		 `tasks` to a batch. Send {{task, agent, ...}} or {{context, tasks: [{{task, agent, ...}}]}}, 		 not both"
	)]
	Ambiguous {
		/// The child field beside the batch fields.
		field: &'static str,
	},
	/// The arguments fit the form that they use badly.
	#[error("invalid arguments of `task`: {source}")]
	Invalid {
		/// Typed decoding failure.
		#[source]
		source: serde_json::Error,
	},
}

/// Who may add fields to a child that the `task` tool does not have.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtraChildFields {
	/// Nobody: the arguments are those of the tool.
	Refuse,
	/// The `agent()` and `workpool()` starts of an `eval` cell, which are judged
	/// as `task` calls and have fields of their own. They stay in place.
	Keep,
}

/// Whether `identity` is the native `task` tool. Another tool of that name,
/// such as one of an attached client, has a revision family.
#[must_use]
pub fn is_task(identity: &ToolIdentity) -> bool {
	identity.name == TOOL && identity.rev.family.is_empty()
}

/// The canonical form of `args` ([`Params::into_batch`]) with the protocol
/// fields of the call kept. A canonical form maps to itself.
pub fn canonical_args(args: &Value, extra: ExtraChildFields) -> Result<Value, TaskArgsError> {
	let mut args = args.as_object().ok_or(TaskArgsError::NotAnObject)?.clone();
	let protocol = ["i", "notrunc"].map(|field| (field, args.remove(field)));
	let batch = args.contains_key("tasks") || args.contains_key("context");
	if batch
		&& let Some(field) = CHILD_FIELDS
			.into_iter()
			.find(|field| args.contains_key(*field))
	{
		return Err(TaskArgsError::Ambiguous { field });
	}
	let extras = match (extra, args.get_mut("tasks").and_then(Value::as_array_mut)) {
		(ExtraChildFields::Keep, Some(children)) => children.iter_mut().map(take_extras).collect(),
		(ExtraChildFields::Keep | ExtraChildFields::Refuse, _) => Vec::new(),
	};
	// Each form is decoded by its own type, whose errors name the field.
	let args = Value::Object(args);
	let params = if batch {
		serde_json::from_value(args).map(Params::Batch)
	} else {
		serde_json::from_value(args).map(Params::Single)
	};
	let invalid = |source| TaskArgsError::Invalid { source };
	let mut canonical =
		serde_json::to_value(params.map_err(invalid)?.into_batch()).map_err(invalid)?;
	if let Some(children) = canonical.get_mut("tasks").and_then(Value::as_array_mut) {
		for (child, extras) in children.iter_mut().zip(extras) {
			if let Some(child) = child.as_object_mut() {
				child.extend(extras);
			}
		}
	}
	if let Some(canonical) = canonical.as_object_mut() {
		for (field, value) in protocol {
			if let Some(value) = value {
				canonical.insert(field.to_owned(), value);
			}
		}
	}
	Ok(canonical)
}

/// Removes the fields of `child` that [`ChildRequest`] does not have.
fn take_extras(child: &mut Value) -> Map<String, Value> {
	let Some(fields) = child.as_object_mut() else {
		return Map::new();
	};
	let (known, extras) = std::mem::take(fields)
		.into_iter()
		.partition(|(field, _)| CHILD_FIELDS.contains(&field.as_str()));
	*fields = known;
	extras
}
