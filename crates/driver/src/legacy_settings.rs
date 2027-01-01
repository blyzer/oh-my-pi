//! v1 settings documents folded into archive-layer convars.
//!
//! v1's YAML `config.yml` (the v1 import's `settings` step) parses into one
//! [`LegacyMap`] tree. Each convar declares the v1 paths it takes over through
//! `"legacy.path"` metadata ([`LEGACY_PATH`]), and [`convert`] turns the value
//! found at one of those paths into the convar's typed value, including the
//! shape changes between v1 and v2 (inverted booleans, percentages,
//! millisecond counts, selector chains, path-scoped lists).
//!
//! A path is looked up the way v1's `getByPath` did: one map level per
//! `.`-separated segment. A `null` value is absent.

use std::{
	fmt, io,
	path::{Path, PathBuf},
};

use omp_con::{Kv, Span, TypeSpec, Value, ValueKind, VarView};
use omp_core::{Str, process_files};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use thiserror::Error;

/// Metadata key naming a v1 settings path a convar takes over.
pub const LEGACY_PATH: &str = "legacy.path";

/// One value of a legacy settings document.
#[derive(Clone, Debug, PartialEq)]
pub enum LegacyValue {
	/// YAML `null` or an empty value: treated as absent.
	Null,
	/// Boolean.
	Bool(bool),
	/// Integer that fits `i64`.
	Int(i64),
	/// Float (also integers beyond `i64`).
	Float(f64),
	/// String.
	Str(Str),
	/// Sequence.
	List(Vec<Self>),
	/// Nested table.
	Map(LegacyMap),
}

/// A legacy settings table, in document order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacyMap(Vec<(Str, LegacyValue)>);

impl LegacyValue {
	/// The string, when this is one.
	#[must_use]
	pub fn as_str(&self) -> Option<&str> {
		match self {
			Self::Str(value) => Some(value.as_str()),
			_ => None,
		}
	}

	/// The boolean, when this is one.
	#[must_use]
	pub const fn as_bool(&self) -> Option<bool> {
		match self {
			Self::Bool(value) => Some(*value),
			_ => None,
		}
	}

	/// The integer, when this is one.
	#[must_use]
	pub const fn as_int(&self) -> Option<i64> {
		match self {
			Self::Int(value) => Some(*value),
			_ => None,
		}
	}

	/// Any number as a float.
	#[must_use]
	pub const fn as_number(&self) -> Option<f64> {
		match self {
			Self::Int(value) => Some(*value as f64),
			Self::Float(value) => Some(*value),
			_ => None,
		}
	}

	/// The table, when this is one.
	#[must_use]
	pub const fn as_map(&self) -> Option<&LegacyMap> {
		match self {
			Self::Map(map) => Some(map),
			_ => None,
		}
	}
}

impl LegacyMap {
	/// Whether the table has no entries.
	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.0.is_empty()
	}

	/// Entries in document order.
	pub fn iter(&self) -> impl ExactSizeIterator<Item = (&Str, &LegacyValue)> + Clone + '_ {
		self.0.iter().map(|(key, value)| (key, value))
	}

	/// The value stored under `key`.
	#[must_use]
	pub fn get(&self, key: &str) -> Option<&LegacyValue> {
		self
			.0
			.iter()
			.find(|(candidate, _)| candidate == key)
			.map(|(_, value)| value)
	}

	/// Stores `value` under `key`, replacing an earlier value in place.
	pub fn insert(&mut self, key: Str, value: LegacyValue) {
		match self.0.iter_mut().find(|(candidate, _)| *candidate == key) {
			Some((_, slot)) => *slot = value,
			None => self.0.push((key, value)),
		}
	}

	/// The value at a `.`-separated path, one table level per segment. A
	/// `null` value is absent.
	#[must_use]
	pub fn value_at(&self, path: &str) -> Option<&LegacyValue> {
		let mut segments = path.split('.');
		let mut value = self.get(segments.next()?)?;
		for segment in segments {
			value = value.as_map()?.get(segment)?;
		}
		(*value != LegacyValue::Null).then_some(value)
	}
}

impl<'de> Deserialize<'de> for LegacyValue {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_any(ValueVisitor)
	}
}

impl<'de> Deserialize<'de> for LegacyMap {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		match LegacyValue::deserialize(deserializer)? {
			LegacyValue::Map(map) => Ok(map),
			LegacyValue::Null => Ok(Self::default()),
			_ => Err(de::Error::custom("expected a settings table")),
		}
	}
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
	type Value = LegacyValue;

	fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("a settings value")
	}

	fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
		Ok(LegacyValue::Bool(value))
	}

	fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
		Ok(LegacyValue::Int(value))
	}

	fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
		Ok(i64::try_from(value).map_or(LegacyValue::Float(value as f64), LegacyValue::Int))
	}

	fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
		Ok(LegacyValue::Float(value))
	}

	fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
		Ok(LegacyValue::Str(Str::new(value)))
	}

	fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
		Ok(LegacyValue::Str(Str::from(value)))
	}

	fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
		Ok(LegacyValue::Null)
	}

	fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
		Ok(LegacyValue::Null)
	}

	fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
		LegacyValue::deserialize(deserializer)
	}

	fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
		let mut values = Vec::with_capacity(seq.size_hint().unwrap_or(0));
		while let Some(value) = seq.next_element()? {
			values.push(value);
		}
		Ok(LegacyValue::List(values))
	}

	fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
		let mut table = LegacyMap::default();
		while let Some(LegacyKey(key)) = map.next_key()? {
			let value: LegacyValue = map.next_value()?;
			table.insert(key, value);
		}
		Ok(LegacyValue::Map(table))
	}
}

/// A table key: YAML allows scalars other than strings.
struct LegacyKey(Str);

impl<'de> Deserialize<'de> for LegacyKey {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct KeyVisitor;

		impl Visitor<'_> for KeyVisitor {
			type Value = LegacyKey;

			fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
				formatter.write_str("a scalar settings key")
			}

			fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::new(value)))
			}

			fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::from(value)))
			}

			fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::new_static(if value { "true" } else { "false" })))
			}

			fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::from(value.to_string())))
			}

			fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::from(value.to_string())))
			}

			fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
				Ok(LegacyKey(Str::from(value.to_string())))
			}
		}

		deserializer.deserialize_any(KeyVisitor)
	}
}

/// Why a legacy value does not convert into its convar's type.
#[derive(Debug, Error)]
pub enum LegacyValueError {
	/// A boolean was expected.
	#[error("expected a boolean")]
	ExpectedBool,
	/// An integer was expected.
	#[error("expected an integer")]
	ExpectedInt,
	/// A number was expected.
	#[error("expected a number")]
	ExpectedNumber,
	/// A string (or another scalar) was expected.
	#[error("expected a string")]
	ExpectedString,
	/// An enum variant name was expected.
	#[error("expected an enum name")]
	ExpectedEnum,
	/// `on` or `off` was expected.
	#[error("expected `on` or `off`")]
	ExpectedOnOff,
	/// A list was expected.
	#[error("expected a list")]
	ExpectedList,
	/// A table was expected.
	#[error("expected a table")]
	ExpectedTable,
	/// A duration string or millisecond count was expected.
	#[error("expected a duration")]
	ExpectedDuration,
	/// The duration text did not parse.
	#[error("invalid duration")]
	Duration(#[source] omp_core::DurationError),
	/// A millisecond or second count was negative.
	#[error("expected a non-negative count")]
	Negative,
	/// A kibibyte size does not fit a byte count.
	#[error("kilobyte value is out of range")]
	KibibytesOutOfRange,
	/// v2 has no such memory backend (v1 `hindsight`, `sharpshooter`).
	#[error("v2 has no `{backend}` memory backend")]
	UnsupportedMemoryBackend {
		/// The v1 backend name.
		backend: Str,
	},
}

/// A v1 settings document that could not be read.
#[derive(Debug, Error)]
pub enum LegacySettingsError {
	/// The settings file could not be read.
	#[error("could not read {}", path.display())]
	Read {
		/// The file.
		path:   PathBuf,
		/// Filesystem failure.
		#[source]
		source: io::Error,
	},
	/// The YAML settings file did not parse.
	#[error("{} is not a valid YAML settings table", path.display())]
	Yaml {
		/// The file.
		path:   PathBuf,
		/// Parse failure.
		#[source]
		source: serde_yaml::Error,
	},
}

fn read_text(path: &Path) -> Result<Option<String>, LegacySettingsError> {
	match process_files::read_to_string(path) {
		Ok(text) => Ok(Some(text)),
		Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(source) => Err(LegacySettingsError::Read { path: path.to_owned(), source }),
	}
}

/// Reads one YAML settings document (v1 `config.yml`). An empty or missing
/// file is an empty table.
///
/// # Errors
///
/// Returns [`LegacySettingsError`] when the file cannot be read, does not
/// parse, or is not a table.
pub fn read_yaml_document(path: &Path) -> Result<LegacyMap, LegacySettingsError> {
	let Some(text) = read_text(path)? else {
		return Ok(LegacyMap::default());
	};
	if text.trim().is_empty() {
		return Ok(LegacyMap::default());
	}
	serde_yaml::from_str::<LegacyMap>(&text)
		.map_err(|source| LegacySettingsError::Yaml { path: path.to_owned(), source })
}

/// What one convar takes from a legacy document.
#[derive(Debug)]
pub struct VarFold {
	/// Every declared legacy path present in the document, in declaration
	/// order.
	pub paths:   Vec<Str>,
	/// The folded value (`None` when the present paths set nothing), or the
	/// first path that failed.
	pub outcome: Result<Option<Value>, (Str, LegacyValueError)>,
}

/// Folds every legacy path `var` declares, in declaration order: each present
/// path converts on top of what the earlier ones produced. `None` when the
/// document has none of them.
#[must_use]
pub fn fold_var(document: &LegacyMap, var: &VarView<'_>) -> Option<VarFold> {
	let mut paths = Vec::new();
	let mut current = None;
	for path in var.meta_all(LEGACY_PATH) {
		let Some(value) = document.value_at(path) else {
			continue;
		};
		let path = Str::new(path);
		match convert(&path, value, var, current.take()) {
			Ok(value) => current = value,
			Err(error) => {
				paths.push(path.clone());
				return Some(VarFold { paths, outcome: Err((path, error)) });
			},
		}
		paths.push(path);
	}
	(!paths.is_empty()).then_some(VarFold { paths, outcome: Ok(current) })
}

/// Converts the value at legacy `path` into `var`'s value.
///
/// `current` is what the var's earlier legacy paths already produced; paths
/// that merge into a block (`thinkingBudgets`, `task.prewalk`) build on it,
/// or on the default. `Ok(None)` sets nothing.
///
/// # Errors
///
/// Returns [`LegacyValueError`] when the value has the wrong shape.
pub fn convert(
	path: &str,
	value: &LegacyValue,
	var: &VarView<'_>,
	current: Option<Value>,
) -> Result<Option<Value>, LegacyValueError> {
	let ty = var.ty;
	match path {
		"display.hideToolActivity" | "hideThinkingBlock" => {
			let hidden = value.as_bool().ok_or(LegacyValueError::ExpectedBool)?;
			return Ok(Some(Value::Bool(!hidden)));
		},
		"completion.notify" | "error.notify" | "ask.notify" if value.as_str().is_some() => {
			return match value.as_str() {
				Some("on") => Ok(Some(Value::Bool(true))),
				Some("off") => Ok(Some(Value::Bool(false))),
				_ => Err(LegacyValueError::ExpectedOnOff),
			};
		},
		"compaction.thresholdPercent" => {
			let percent = value.as_number().ok_or(LegacyValueError::ExpectedNumber)?;
			return Ok(Some(Value::Float(percent / 100.0)));
		},
		"compaction.thresholdTokens" if value.as_str() == Some("default") => {
			return Ok(Some(Value::Int(-1)));
		},
		"edit.mode" => {
			if let Some(revision) = value.as_str().and_then(edit_mode_revision) {
				return Ok(Some(Value::Str(Str::new_static(revision))));
			}
		},
		"providers.fireworksTier" if value.as_str() == Some("standard") => {
			return Ok(Some(Value::Enum(Str::new_static("none"))));
		},
		"share.store" if value.as_str() == Some("blob") => {
			return Ok(Some(Value::Enum(Str::new_static("http"))));
		},
		"doubleEscapeAction" if value.as_str() == Some("rewind") => {
			return Ok(Some(Value::Str(Str::new_static("branch"))));
		},
		"memory.backend" => match value.as_str() {
			// v1's `local` pipeline is the one that wrote learned lessons; the v1
			// import carries those into Mnemopi, so `local` turns Mnemopi on.
			Some("local") => return Ok(Some(Value::Enum(Str::new_static("mnemopi")))),
			Some(backend @ ("hindsight" | "sharpshooter")) => {
				return Err(LegacyValueError::UnsupportedMemoryBackend { backend: Str::new(backend) });
			},
			_ => {},
		},
		"task.maxRuntimeMs" | "irc.timeoutMs" | "task.agentIdleTtlMs" => {
			if let Some(millis) = value.as_int() {
				let millis = u64::try_from(millis).map_err(|_| LegacyValueError::Negative)?;
				return Ok(Some(Value::Duration(if millis == 0 {
					Span::NEVER
				} else {
					Span::millis(millis)
				})));
			}
		},
		"tools.maxTimeout" => {
			if let Some(seconds) = value.as_int() {
				let seconds = u64::try_from(seconds).map_err(|_| LegacyValueError::Negative)?;
				return Ok(Some(Value::Duration(if seconds == 0 {
					Span::NEVER
				} else {
					Span::secs(seconds)
				})));
			}
		},
		"tools.artifactSpillThreshold" | "tools.artifactTailBytes" | "tools.artifactHeadBytes" => {
			let kibibytes = value.as_number().ok_or(LegacyValueError::ExpectedNumber)?;
			let bytes = kibibytes * 1024.0;
			if !bytes.is_finite() || bytes < 0.0 || bytes > i64::MAX as f64 {
				return Err(LegacyValueError::KibibytesOutOfRange);
			}
			return Ok(Some(Value::Int(bytes.round() as i64)));
		},
		// Record of selector chains: a v1 list is a fallback chain, which v2
		// spells comma-separated.
		"modelRoles" | "task.agentModelOverrides" | "task.agentPrewalk" | "task.agentAdvisor" => {
			return string_record(value).map(|kv| Some(Value::Kv(kv)));
		},
		"enabledModels" | "disabledProviders" => {
			return path_scoped(value).map(|entries| Some(Value::List(entries)));
		},
		"thinkingBudgets" => {
			let levels = value.as_map().ok_or(LegacyValueError::ExpectedTable)?;
			let mut budgets = block_base(current, var);
			for (level, budget) in levels.iter() {
				let budget = budget.as_number().ok_or(LegacyValueError::ExpectedNumber)?;
				kv_insert(&mut budgets, level.clone(), Value::Int(budget as i64));
			}
			return Ok(Some(Value::Kv(budgets)));
		},
		// v1's switch for the bundled generic `task` agent, which the per-agent
		// map (declared first, so it wins) spells `task: on`.
		"task.prewalk" => {
			let enabled = value.as_bool().ok_or(LegacyValueError::ExpectedBool)?;
			let mut overrides = block_base(current, var);
			if enabled && overrides.get("task").is_none() {
				overrides
					.0
					.push((Str::new_static("task"), Value::Str(Str::new_static("on"))));
				return Ok(Some(Value::Kv(overrides)));
			}
			return Ok((!overrides.is_empty()).then_some(Value::Kv(overrides)));
		},
		_ => {},
	}
	to_value(value, ty).map(Some)
}

fn edit_mode_revision(mode: &str) -> Option<&'static str> {
	Some(match mode {
		"apply_patch" => "apply_patch.1",
		"hashline" => "hl.1",
		"patch" => "patch.2",
		"replace" => "rep.2",
		"sloppy" => "sloppy.1",
		_ => return None,
	})
}

/// The block a merging path builds on: what earlier paths produced, else the
/// var's default.
fn block_base(current: Option<Value>, var: &VarView<'_>) -> Kv {
	match current.unwrap_or_else(|| var.default()) {
		Value::Kv(kv) => kv,
		_ => Kv::new(),
	}
}

fn kv_insert(kv: &mut Kv, key: Str, value: Value) {
	match kv.0.iter_mut().find(|(candidate, _)| *candidate == key) {
		Some((_, slot)) => *slot = value,
		None => kv.0.push((key, value)),
	}
}

/// A record of strings, lists joined by commas, and booleans as `on`/`off`.
fn string_record(value: &LegacyValue) -> Result<Kv, LegacyValueError> {
	let map = value.as_map().ok_or(LegacyValueError::ExpectedTable)?;
	map.iter()
		.filter(|(_, value)| **value != LegacyValue::Null)
		.map(|(key, value)| {
			let text = match value {
				LegacyValue::Str(text) => text.clone(),
				LegacyValue::Bool(true) => Str::new_static("on"),
				LegacyValue::Bool(false) => Str::new_static("off"),
				LegacyValue::List(items) => {
					let mut joined = String::new();
					for item in items {
						let item = item.as_str().ok_or(LegacyValueError::ExpectedString)?;
						if !joined.is_empty() {
							joined.push(',');
						}
						joined.push_str(item);
					}
					Str::from(joined)
				},
				_ => return Err(LegacyValueError::ExpectedString),
			};
			Ok((key.clone(), Value::Str(text)))
		})
		.collect::<Result<Vec<_>, _>>()
		.map(Kv)
}

/// v1's path-scoped string lists: a bare string, or a table naming path
/// prefixes and the values that apply under them.
fn path_scoped(value: &LegacyValue) -> Result<Vec<Value>, LegacyValueError> {
	let LegacyValue::List(entries) = value else {
		return Err(LegacyValueError::ExpectedList);
	};
	entries
		.iter()
		.map(|entry| match entry {
			LegacyValue::Str(text) => {
				Ok(Value::Kv(Kv(vec![(Str::new_static("value"), Value::Str(text.clone()))])))
			},
			LegacyValue::Map(fields) => fields
				.iter()
				.map(|(field, values)| {
					let field = match field.as_str() {
						"pathPrefix" => Str::new_static("path_prefix"),
						"pathPrefixes" => Str::new_static("path_prefixes"),
						_ => field.clone(),
					};
					let values = match values {
						LegacyValue::Str(text) => vec![Value::Str(text.clone())],
						LegacyValue::List(items) => items
							.iter()
							.map(|item| {
								item
									.as_str()
									.map(|text| Value::Str(Str::new(text)))
									.ok_or(LegacyValueError::ExpectedString)
							})
							.collect::<Result<_, _>>()?,
						_ => return Err(LegacyValueError::ExpectedString),
					};
					Ok((field, Value::List(values)))
				})
				.collect::<Result<Vec<_>, _>>()
				.map(|fields| Value::Kv(Kv(fields))),
			_ => Err(LegacyValueError::ExpectedTable),
		})
		.collect()
}

fn scalar_text(value: &LegacyValue) -> Option<Str> {
	match value {
		LegacyValue::Str(text) => Some(text.clone()),
		LegacyValue::Bool(flag) => Some(Str::new_static(if *flag { "true" } else { "false" })),
		LegacyValue::Int(number) => Some(Str::from(number.to_string())),
		LegacyValue::Float(number) => Some(Str::from(number.to_string())),
		LegacyValue::Null | LegacyValue::List(_) | LegacyValue::Map(_) => None,
	}
}

fn to_value(value: &LegacyValue, ty: &TypeSpec) -> Result<Value, LegacyValueError> {
	match ty.kind {
		ValueKind::Bool => value
			.as_bool()
			.map(Value::Bool)
			.ok_or(LegacyValueError::ExpectedBool),
		ValueKind::Int => value
			.as_int()
			.map(Value::Int)
			.ok_or(LegacyValueError::ExpectedInt),
		ValueKind::Float => value
			.as_number()
			.map(Value::Float)
			.ok_or(LegacyValueError::ExpectedNumber),
		ValueKind::Str => scalar_text(value)
			.map(Value::Str)
			.ok_or(LegacyValueError::ExpectedString),
		ValueKind::Enum => value
			.as_str()
			.map(|text| Value::Enum(Str::new(text)))
			.ok_or(LegacyValueError::ExpectedEnum),
		ValueKind::Duration => {
			let span = if let Some(text) = value.as_str() {
				text.parse::<Span>().map_err(LegacyValueError::Duration)?
			} else {
				let millis = value
					.as_int()
					.and_then(|millis| u64::try_from(millis).ok())
					.ok_or(LegacyValueError::ExpectedDuration)?;
				Span::millis(millis)
			};
			Ok(Value::Duration(span))
		},
		ValueKind::List => {
			let LegacyValue::List(values) = value else {
				return Err(LegacyValueError::ExpectedList);
			};
			let elem = ty.elem.unwrap_or(TypeSpec::STR);
			values
				.iter()
				.map(|value| {
					if elem.kind == ValueKind::Kv
						&& let Some(text) = value.as_str()
					{
						return Ok(Value::Kv(Kv(vec![(
							Str::new_static("value"),
							Value::Str(Str::new(text)),
						)])));
					}
					to_value(value, elem)
				})
				.collect::<Result<Vec<_>, _>>()
				.map(Value::List)
		},
		ValueKind::Kv => value
			.as_map()
			.ok_or(LegacyValueError::ExpectedTable)
			.map(|table| Value::Kv(untyped_kv(table))),
	}
}

fn untyped_kv(table: &LegacyMap) -> Kv {
	Kv(table
		.iter()
		.filter(|(_, value)| **value != LegacyValue::Null)
		.map(|(key, value)| (key.clone(), untyped_value(value)))
		.collect())
}

fn untyped_value(value: &LegacyValue) -> Value {
	match value {
		LegacyValue::Str(text) => Value::Str(text.clone()),
		LegacyValue::Int(number) => Value::Int(*number),
		LegacyValue::Float(number) => Value::Float(*number),
		LegacyValue::Bool(flag) => Value::Bool(*flag),
		LegacyValue::Null => Value::Str(Str::default()),
		LegacyValue::List(values) => Value::List(values.iter().map(untyped_value).collect()),
		LegacyValue::Map(table) => Value::Kv(untyped_kv(table)),
	}
}

#[cfg(test)]
mod tests {
	use omp_con::Ctx;

	use super::*;

	fn yaml(text: &str) -> LegacyMap {
		serde_yaml::from_str(text).expect("yaml")
	}

	fn var<'c>(ctx: &'c Ctx, name: &str) -> VarView<'c> {
		ctx.vars()
			.find(|var| var.name == name)
			.expect("registered convar")
	}

	fn fold(ctx: &Ctx, document: &LegacyMap, name: &str) -> Option<Value> {
		fold_var(document, &var(ctx, name))
			.expect("a legacy path is present")
			.outcome
			.expect("converts")
	}

	#[test]
	fn yaml_parses_into_one_tree() {
		let from_yaml =
			yaml("retry:\n  enabled: false\n  maxRetries: 5\ntheme: ~\nbig: 18446744073709551615\n");
		assert_eq!(from_yaml.value_at("retry.enabled"), Some(&LegacyValue::Bool(false)));
		assert_eq!(from_yaml.value_at("retry.maxRetries"), Some(&LegacyValue::Int(5)));
		assert_eq!(from_yaml.value_at("theme"), None, "null is absent");
		assert_eq!(from_yaml.value_at("retry.enabled.deeper"), None);
		assert!(matches!(from_yaml.value_at("big"), Some(LegacyValue::Float(_))));
		assert!(serde_yaml::from_str::<LegacyMap>("- a\n- b\n").is_err(), "a list is not a table");
	}

	/// ADR 0084 R2 (delta row 22): v1 `providers.cacheRetention: none` imports
	/// as `none`, which turns caching off and requests no retention. The ADR
	/// lists this test under `crates/ai/src/settings.rs`; it lives here because
	/// the legacy importer is in this crate.
	#[test]
	fn cache_legacy_none_import_sets_limit_off() {
		let ctx = Ctx::new();
		let document = yaml("providers:\n  cacheRetention: none\n");
		let value = fold(&ctx, &document, "ai_cache_retention").expect("`none` is not the default");
		assert_eq!(value, Value::Enum(Str::new_static("none")));
		ctx.set("ai_cache_retention", value, omp_con::Origin::Archive)
			.expect("archive accepts the imported value");
		let mut chat = omp_ai::ChatRequest {
			messages:          std::sync::Arc::from([]),
			tools:             std::sync::Arc::from([]),
			hosted_tools:      std::sync::Arc::from([]),
			tool_choice:       omp_ai::Setting::Unset,
			output:            omp_ai::Setting::Unset,
			reasoning:         omp_ai::Setting::Unset,
			verbosity:         omp_ai::Setting::Unset,
			cache_retention:   omp_ai::Setting::Unset,
			cache_limit:       omp_ai::CacheLimit::Unlimited,
			cache_scope:       Default::default(),
			service_tier:      omp_ai::Setting::Unset,
			sampling:          omp_ai::Sampling::default(),
			max_output_tokens: None,
			top_logprobs:      None,
			safety:            std::sync::Arc::from([]),
			negotiation:       omp_ai::NegotiationPolicy::default(),
			forced_call:       None,
		};
		omp_ai::settings::InferenceSettings::from_con(&ctx).apply_chat_request(
			&mut chat,
			omp_catalog::ProviderFamily::Other,
			Some("anthropic"),
		);
		assert_eq!(chat.cache_limit, omp_ai::CacheLimit::Off);
		assert!(matches!(chat.cache_retention, omp_ai::Setting::Unset));
	}

	#[test]
	fn legacy_path_maps_providers_auto_thinking_max_effort() {
		let ctx = Ctx::new();
		for effort in ["xhigh", "max"] {
			let document = yaml(&format!("providers:\n  autoThinkingMaxEffort: {effort}\n"));
			assert_eq!(
				fold(&ctx, &document, "ai_auto_effort_ceiling"),
				Some(Value::Enum(Str::from(effort)))
			);
		}
	}

	#[test]
	fn converters_reshape_legacy_values() {
		let ctx = Ctx::new();
		let document = yaml(concat!(
			"compaction:\n  thresholdPercent: 80\n",
			"task:\n  agentIdleTtlMs: 90000\n  maxRuntimeMs: 0\n",
			"modelRoles:\n  default: anthropic/claude-opus\n  smol: [openai/gpt-mini, google/flash]\n",
			"thinkingBudgets:\n  high: 20000\n",
			"memory:\n  backend: local\n",
		));
		assert_eq!(fold(&ctx, &document, "ai_compact_threshold"), Some(Value::Float(0.8)));
		assert_eq!(
			fold(&ctx, &document, "sv_task_agent_idle_ttl"),
			Some(Value::Duration(Span::millis(90_000)))
		);
		assert_eq!(fold(&ctx, &document, "sv_task_max_runtime"), Some(Value::Duration(Span::NEVER)));
		assert_eq!(
			fold(&ctx, &document, "ai_model_roles"),
			Some(Value::Kv(Kv(vec![
				(Str::new("default"), Value::Str(Str::new("anthropic/claude-opus"))),
				(Str::new("smol"), Value::Str(Str::new("openai/gpt-mini,google/flash"))),
			])))
		);
		let Some(Value::Kv(budgets)) = fold(&ctx, &document, "ai_thinking_budgets") else {
			panic!("budgets are a block");
		};
		assert_eq!(budgets.get("high"), Some(&Value::Int(20_000)));
		assert_eq!(budgets.get("minimal"), Some(&Value::Int(1_024)), "unset levels keep defaults");
		assert_eq!(
			fold(&ctx, &document, "ai_memory_backend"),
			Some(Value::Enum(Str::new_static("mnemopi")))
		);
		// Inverted booleans need no registered convar to prove.
		let shown = convert(
			"hideThinkingBlock",
			&LegacyValue::Bool(true),
			&var(&ctx, "ai_compact_threshold"),
			None,
		)
		.expect("converts");
		assert_eq!(shown, Some(Value::Bool(false)));
	}

	#[test]
	fn merging_paths_build_on_earlier_ones() {
		let ctx = Ctx::new();
		let document = yaml("task:\n  prewalk: true\n  agentPrewalk:\n    explore: off\n");
		assert_eq!(
			fold(&ctx, &document, "sv_task_agent_prewalk"),
			Some(Value::Kv(Kv(vec![
				(Str::new("explore"), Value::Str(Str::new("off"))),
				(Str::new("task"), Value::Str(Str::new("on"))),
			])))
		);
		let explicit = yaml("task:\n  prewalk: true\n  agentPrewalk:\n    task: smol\n");
		assert_eq!(
			fold(&ctx, &explicit, "sv_task_agent_prewalk"),
			Some(Value::Kv(Kv(vec![(Str::new("task"), Value::Str(Str::new("smol")))]))),
			"an explicit per-agent entry wins over the generic switch"
		);
		assert_eq!(fold(&ctx, &yaml("task:\n  prewalk: false\n"), "sv_task_agent_prewalk"), None);
	}

	#[test]
	fn path_scoped_lists_rename_prefix_fields() {
		let ctx = Ctx::new();
		let document = yaml(concat!(
			"enabledModels:\n",
			"  - anthropic/*\n",
			"  - pathPrefix: ~/work\n    models: openai/*\n",
		));
		assert_eq!(
			fold(&ctx, &document, "ai_model_enabled_models"),
			Some(Value::List(vec![
				Value::Kv(Kv(vec![(Str::new("value"), Value::Str(Str::new("anthropic/*")))])),
				Value::Kv(Kv(vec![
					(Str::new("path_prefix"), Value::List(vec![Value::Str(Str::new("~/work"))])),
					(Str::new("models"), Value::List(vec![Value::Str(Str::new("openai/*"))])),
				])),
			]))
		);
	}

	#[test]
	fn dropped_memory_backends_are_typed_errors() {
		let ctx = Ctx::new();
		let fold =
			fold_var(&yaml("memory:\n  backend: hindsight\n"), &var(&ctx, "ai_memory_backend"))
				.expect("present");
		assert!(matches!(
			fold.outcome,
			Err((_, LegacyValueError::UnsupportedMemoryBackend { ref backend })) if backend == "hindsight"
		));
	}
}
