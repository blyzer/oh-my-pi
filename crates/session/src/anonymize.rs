//! Rule-based anonymizer for session journals (ADR 0057 D3).
//!
//! [`Anonymizer`] turns journal entries into anonymized JSON objects with the
//! same `id`, `kind`, `by`, `prior`, `label` and `data` envelope. The output
//! is for sharing; it is not a resumable journal.
//!
//! The rules deny by default. Every field that leaves has an explicit rule.
//! A field, property, tag, kind or payload without one is replaced by
//! [`OPAQUE`], under a tokenized key where it has a key. The rules go down to
//! DOM operations, node tags, [`PropId`] properties and the typed `data`
//! payloads, because a journal keeps most of its content inside `patch`
//! entries.
//!
//! One [`Anonymizer`] holds one token table, so equal originals map to equal
//! tokens across every entry it reads. The redaction is rule-based, not a
//! guarantee; see [`REVIEW_NOTE`].
//!
//! The module is pure: it reads entries and returns values, with no file
//! system, settings or process access.

use std::collections::{HashMap, HashSet};

use omp_dom::{Handle, NodeSpec, Op, PropId, PropKey, Tag, Value as DomValue};
use omp_journal::{
	Entry, KindName,
	data::{
		AdvisorMessage, AsyncResult, FileMentions, IrcTraffic, LaunchCompletion, MsgUser,
		SkillPrompt, WorkpoolObservation,
	},
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// Replacement for a value that has no rule or is opaque by rule.
pub const OPAQUE: &str = "[opaque]";

/// Note that goes with every export: the redaction is rule-based.
pub const REVIEW_NOTE: &str = "This export was anonymized by fixed rules. The redaction is \
                               rule-based, not a guarantee: review the output before you share it.";

/// Entry labels chosen by code. They are kept; any other label becomes a
/// placeholder.
///
/// A test fails when a label literal given to `Str::new_static` in
/// `crates/session/src` is missing here.
pub const KNOWN_LABELS: &[&str] = &[
	"con.remove",
	"con.write",
	"file.mention",
	"jobs.insert",
	"jobs.restart",
	"jobs.status",
	"jobs.submitting",
	"session.exit",
	"session.exit.acknowledge",
	"session.switch",
	"skill.prompt",
];

/// Keys of a tool result or update that are kept as written. Any other key
/// is tokenized.
const OUTPUT_KEYS: &[&str] = &[
	"added",
	"bytes",
	"code",
	"count",
	"duration_ms",
	"elapsed_ms",
	"exit",
	"exitCode",
	"exit_code",
	"lines",
	"matches",
	"ok",
	"removed",
	"signal",
	"status",
	"success",
	"total",
	"truncated",
];

/// Keys of a tool result or update whose string value is an exit status,
/// kept by the identifier rule.
const STATUS_KEYS: &[&str] = &["code", "exit", "exitCode", "exit_code", "signal", "status"];

/// How one JSON value is anonymized.
///
/// Numbers, booleans and null are kept under every rule except
/// [`Rule::Opaque`] and [`Rule::Drop`]. A value whose shape does not fit its
/// rule is opaque.
#[derive(Clone, Copy, Debug)]
enum Rule {
	/// Kept when it has the identifier shape, else tokenized.
	Ident,
	/// Kept when it is a caller-supplied built-in name, else tokenized.
	Builtin,
	/// Always tokenized.
	Token,
	/// Kept when it has a timestamp shape, else tokenized.
	Time,
	/// Replaced by a size-annotated marker.
	Text,
	/// Replaced by a mock path.
	Path,
	/// A property name: kept when it is a [`PropId`], else tokenized.
	PropName,
	/// Replaced whole by [`OPAQUE`].
	Opaque,
	/// Removed from the output.
	Drop,
	/// A tool result or update: exit status and numeric fields only.
	Output,
	/// A `patch` operation list.
	Ops,
	/// A DOM `data` property: one of the typed payloads, else opaque.
	Data,
	/// An object with one rule per field; any other field is opaque under a
	/// tokenized key.
	Struct(&'static [Field]),
	/// An array whose items share one rule.
	List(&'static Rule),
}

/// One field name and its rule.
type Field = (&'static str, Rule);

/// A blob reference: the hash is dropped, size and `mime` are kept.
const BLOB: Rule = Rule::Struct(&[("h", Rule::Drop), ("n", Rule::Ident), ("mime", Rule::Ident)]);
const BLOBS: Rule = Rule::List(&BLOB);

const GENESIS: Rule =
	Rule::Struct(&[("version", Rule::Ident), ("cwd", Rule::Path), ("created", Rule::Time)]);
const TURN_START: Rule = Rule::Struct(&[]);
const MSG_USER: Rule = Rule::Struct(&[
	("text", Rule::Text),
	("attachments", BLOBS),
	("author", Rule::Token),
	("key", Rule::Token),
]);
const MSG_ASSISTANT_START: Rule =
	Rule::Struct(&[("model", Rule::Ident), ("provider", Rule::Ident), ("route", Rule::Ident)]);
const STREAM: Rule = Rule::Struct(&[
	("sid", Rule::Ident),
	("op", Rule::Ident),
	("node", Rule::Ident),
	("prop", Rule::PropName),
	("text", Rule::Text),
]);
const MSG_ASSISTANT_END: Rule = Rule::Struct(&[("stop_reason", Rule::Ident)]);
const TOOL_CALL: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("rev", Rule::Ident),
	("call_id", Rule::Ident),
	("i", Rule::Opaque),
	("args", Rule::Opaque),
	("sid", Rule::Ident),
]);
const TOOL_RESULT: Rule = Rule::Struct(&[
	("outcome", Rule::Output),
	("fault", Rule::Output),
	("prompt_parts", Rule::Opaque),
	("source_blob", BLOB),
]);
const RECEIPT_IDENTITY: Rule =
	Rule::Struct(&[("role", Rule::Ident), ("provider", Rule::Ident), ("model", Rule::Ident)]);
const RECOVERY: Rule = Rule::Struct(&[
	("attempt", Rule::Ident),
	("kind", Rule::Ident),
	("rule", Rule::Ident),
	("input_bytes", Rule::Ident),
	("steps", Rule::Ident),
]);
const TURN_RECEIPT: Rule = Rule::Struct(&[
	("tokens_in", Rule::Ident),
	("tokens_out", Rule::Ident),
	("cost_nano_usd", Rule::Ident),
	("cache_read", Rule::Ident),
	("cache_write", Rule::Ident),
	("ttft_ms", Rule::Ident),
	("duration_ms", Rule::Ident),
	("premium_requests_millionths", Rule::Ident),
	("identity", RECEIPT_IDENTITY),
	("recoveries", Rule::List(&RECOVERY)),
]);
const PATCH: Rule = Rule::Struct(&[
	("ops", Rule::Ops),
	("idempotency", Rule::Struct(&[("key", Rule::Token), ("request", Rule::Opaque)])),
]);
const COMPACTION: Rule = Rule::Struct(&[
	("summary", BLOB),
	("boundary", Rule::Ident),
	("method", Rule::Ident),
	("tokens_before", Rule::Ident),
	("tokens_after", Rule::Ident),
	("warning", Rule::Text),
	("frames", BLOBS),
]);

const MENTIONED_FILE: Rule = Rule::Struct(&[
	("path", Rule::Path),
	("content", Rule::Text),
	("state", Rule::Ident),
	("line_count", Rule::Ident),
	("byte_size", Rule::Ident),
	("attachment", BLOB),
]);
const FILE_MENTIONS: Rule = Rule::Struct(&[("files", Rule::List(&MENTIONED_FILE))]);
const SKILL_PROMPT: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("args", Rule::Text),
	("path", Rule::Path),
	("prompt_body", Rule::Text),
	("line_count", Rule::Ident),
]);
const ADVISOR_NOTE: Rule =
	Rule::Struct(&[("advisor", Rule::Builtin), ("severity", Rule::Ident), ("note", Rule::Text)]);
const ADVISOR_MESSAGE: Rule = Rule::Struct(&[("notes", Rule::List(&ADVISOR_NOTE))]);
const ASYNC_JOB: Rule = Rule::Struct(&[
	("id", Rule::Ident),
	("type", Rule::Ident),
	("label", Rule::Text),
	("duration_ms", Rule::Ident),
	("status", Rule::Ident),
	("artifact", Rule::Path),
	("fault", Rule::Text),
]);
const ASYNC_RESULT: Rule = Rule::Struct(&[("jobs", Rule::List(&ASYNC_JOB))]);
const DAEMON_FAULT: Rule =
	Rule::Struct(&[("kind", Rule::Ident), ("message", Rule::Text), ("signal", Rule::Ident)]);
const DAEMON: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("status", Rule::Ident),
	("exit_code", Rule::Ident),
	("duration_ms", Rule::Ident),
	("fault", DAEMON_FAULT),
]);
const LAUNCH_COMPLETION: Rule = Rule::Struct(&[("daemons", Rule::List(&DAEMON))]);
const IRC_TRAFFIC: Rule = Rule::Struct(&[
	("direction", Rule::Ident),
	("from", Rule::Token),
	("to", Rule::Token),
	("body", Rule::Text),
	("reply_to", Rule::Ident),
	("pool", Rule::Token),
	("mode", Rule::Ident),
	("timestamp_ms", Rule::Ident),
]);
const WORKPOOL_OBSERVATION: Rule = Rule::Struct(&[
	("pool", Rule::Token),
	("from", Rule::Token),
	("to", Rule::Token),
	("body", Rule::Text),
	("mode", Rule::Ident),
	("reply_to", Rule::Ident),
	("timestamp_ms", Rule::Ident),
]);

/// Returns the payload rule of one closed journal kind.
const fn kind_rule(kind: KindName) -> Rule {
	match kind {
		KindName::Journal => GENESIS,
		KindName::TurnStart => TURN_START,
		KindName::MsgUser => MSG_USER,
		KindName::MsgAssistantStart => MSG_ASSISTANT_START,
		KindName::Stream => STREAM,
		KindName::MsgAssistantEnd => MSG_ASSISTANT_END,
		KindName::ToolCall => TOOL_CALL,
		KindName::ToolUpdate => Rule::Output,
		KindName::ToolResult => TOOL_RESULT,
		KindName::TurnReceipt => TURN_RECEIPT,
		KindName::Patch => PATCH,
		KindName::Compaction => COMPACTION,
	}
}

/// Returns the rule of one well-known DOM property.
///
/// The match has no wildcard, so a new [`PropId`] does not compile until it
/// has a rule.
const fn prop_rule(prop: PropId) -> Rule {
	match prop {
		PropId::Id
		| PropId::Status
		| PropId::Rev
		| PropId::Severity
		| PropId::Model
		| PropId::Provider
		| PropId::Route
		| PropId::StopReason
		| PropId::Kind
		| PropId::Engaged
		| PropId::Sid
		| PropId::Lines
		| PropId::Cause
		| PropId::CallId
		| PropId::TokensIn
		| PropId::TokensOut
		| PropId::CostNanoUsd
		| PropId::CacheRead
		| PropId::CacheWrite
		| PropId::TtftMs
		| PropId::DurationMs
		| PropId::PremiumRequests
		| PropId::Boundary
		| PropId::Method
		| PropId::TokensBefore
		| PropId::TokensAfter
		| PropId::FrameCount
		| PropId::Synthetic
		| PropId::Turn
		| PropId::Order
		| PropId::Revision
		| PropId::Live
		| PropId::Bytes
		| PropId::Exit
		| PropId::Signal
		| PropId::Op
		| PropId::Until
		| PropId::Usage
		| PropId::Mime
		| PropId::Truncated
		| PropId::Recovery
		| PropId::Continuation
		| PropId::Omitted
		| PropId::Unit => Rule::Ident,
		PropId::Name => Rule::Builtin,
		PropId::Author => Rule::Token,
		PropId::Text
		| PropId::Thinking
		| PropId::Summary
		| PropId::Warning
		| PropId::Detail
		| PropId::Selector
		| PropId::Label => Rule::Text,
		PropId::Path => Rule::Path,
		PropId::Data => Rule::Data,
		PropId::Frames => BLOBS,
		PropId::I | PropId::Args | PropId::Outcome | PropId::Fault | PropId::Value | PropId::Blob => {
			Rule::Opaque
		},
	}
}

/// One anonymization run with one token table.
///
/// Equal originals get equal tokens across every entry this value reads.
pub struct Anonymizer {
	builtin: HashSet<String>,
	tokens:  HashMap<String, usize>,
}

impl Anonymizer {
	/// Creates an anonymizer with an empty token table.
	///
	/// `builtin_names` lists the names kept as written, such as the built-in
	/// tool roster. Every other tool, skill, advisor, daemon or node name is
	/// tokenized.
	pub fn new<I, S>(builtin_names: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		Self { builtin: builtin_names.into_iter().map(Into::into).collect(), tokens: HashMap::new() }
	}

	/// Returns one anonymized entry as a JSON object with the journal's
	/// `id`, `kind`, `by`, `prior`, `label` and `data` envelope.
	///
	/// Machine-minted ids are kept. A kind outside the closed vocabulary is
	/// tokenized and its payload is opaque whole.
	pub fn entry(&mut self, entry: &Entry) -> Value {
		let known = if entry.kind.is_known() {
			entry.kind.name.as_str().parse::<KindName>().ok()
		} else {
			None
		};
		let (kind, data) = match known {
			Some(name) => (entry.kind.to_string(), self.payload(kind_rule(name), entry.data.as_str())),
			None => {
				let token = self.index(entry.kind.name.as_str());
				(format!("kind_{token}@{}", entry.kind.rev), opaque())
			},
		};
		let label = entry.label.as_ref().map(|label| self.label(label.as_str()));
		json!({
			"id": entry.id.to_string(),
			"kind": kind,
			"by": entry.by.map(|id| id.to_string()),
			"prior": entry.prior.map(|id| id.to_string()),
			"label": label,
			"data": data,
		})
	}

	/// Returns the anonymized entries as JSON Lines, one entry per line.
	pub fn journal(&mut self, entries: &[Entry]) -> String {
		let mut out = String::new();
		for entry in entries {
			out.push_str(&self.entry(entry).to_string());
			out.push('\n');
		}
		out
	}

	fn payload(&mut self, rule: Rule, data: &str) -> Value {
		match serde_json::from_str::<Value>(data) {
			Ok(value) => self.apply(rule, &value).unwrap_or_else(opaque),
			Err(_) => opaque(),
		}
	}

	/// Applies one rule; `None` removes the field.
	fn apply(&mut self, rule: Rule, value: &Value) -> Option<Value> {
		if matches!(rule, Rule::Drop) {
			return None;
		}
		if matches!(rule, Rule::Opaque) {
			return Some(opaque());
		}
		if matches!(value, Value::Null | Value::Bool(_) | Value::Number(_)) {
			return Some(value.clone());
		}
		let out = match (rule, value) {
			(Rule::Struct(fields), Value::Object(map)) => self.object(fields, map),
			(Rule::List(item), Value::Array(items)) => Value::Array(
				items
					.iter()
					.filter_map(|entry| self.apply(*item, entry))
					.collect(),
			),
			(Rule::Output, _) => self.output(value),
			(Rule::Ops, _) => self.ops(value),
			(Rule::Data, _) => self.data(value),
			(Rule::Ident, Value::String(text)) => Value::String(self.ident(text)),
			(Rule::Builtin, Value::String(text)) => Value::String(self.builtin_name(text)),
			(Rule::Token, Value::String(text)) => Value::String(self.token(text)),
			(Rule::Time, Value::String(text)) => Value::String(self.time(text)),
			(Rule::Text, Value::String(text)) => Value::String(self.marker(text)),
			(Rule::Path, Value::String(text)) => Value::String(self.mock_path(text)),
			(Rule::PropName, Value::String(text)) => Value::String(self.prop_name(text)),
			_ => opaque(),
		};
		Some(out)
	}

	/// Applies per-field rules; a field without one is opaque under a
	/// tokenized key.
	fn object(&mut self, fields: &[Field], map: &Map<String, Value>) -> Value {
		let mut out = Map::new();
		for (key, value) in map {
			if let Some(&(name, rule)) = fields.iter().find(|(name, _)| *name == key.as_str()) {
				if let Some(value) = self.apply(rule, value) {
					out.insert(name.to_owned(), value);
				}
			} else {
				let key = self.key(key);
				out.insert(key, opaque());
			}
		}
		Value::Object(out)
	}

	/// Keeps exit status and numeric fields of a tool result or update.
	fn output(&mut self, value: &Value) -> Value {
		match value {
			Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
			Value::String(_) => opaque(),
			Value::Array(items) => Value::Array(items.iter().map(|item| self.output(item)).collect()),
			Value::Object(map) => {
				let mut out = Map::new();
				for (key, item) in map {
					let name = if OUTPUT_KEYS.contains(&key.as_str()) {
						key.clone()
					} else {
						self.key(key)
					};
					let item = match item {
						Value::String(text) if STATUS_KEYS.contains(&key.as_str()) => {
							Value::String(self.ident(text))
						},
						_ => self.output(item),
					};
					out.insert(name, item);
				}
				Value::Object(out)
			},
		}
	}

	/// Parses a `patch` operation list; an unparsable list is opaque.
	fn ops(&mut self, value: &Value) -> Value {
		match serde_json::from_str::<Vec<Op>>(&value.to_string()) {
			Ok(ops) => Value::Array(ops.iter().map(|op| self.op(op)).collect()),
			Err(_) => opaque(),
		}
	}

	/// Keeps the operation kind, handles and structure of one operation.
	fn op(&mut self, op: &Op) -> Value {
		match op {
			Op::Ins { parent, after, node } => {
				let node = self.node(node);
				json!(["ins", handle_json(*parent), after.map(handle_json), node])
			},
			Op::Rm(handle) => json!(["rm", handle_json(*handle)]),
			Op::Set { h, prop, value } => {
				let (key, value) = self.prop(prop, value);
				json!(["set", handle_json(*h), key, value])
			},
			Op::Mv { h, parent, after } => {
				json!(["mv", handle_json(*h), handle_json(*parent), after.map(handle_json)])
			},
		}
	}

	/// Anonymizes one inserted node: known tags kept, props by rule, content
	/// (which can hold a file body) replaced by a marker.
	fn node(&mut self, node: &NodeSpec) -> Value {
		let mut out = Map::new();
		let tag = self.tag(&node.tag);
		out.insert("tag".to_owned(), Value::String(tag));
		if !node.props.is_empty() {
			let mut props = Vec::with_capacity(node.props.len());
			for (key, value) in &node.props {
				let (key, value) = self.prop(key, value);
				props.push(json!([key, value]));
			}
			out.insert("props".to_owned(), Value::Array(props));
		}
		if let Some(content) = &node.content {
			let marker = self.marker(content.as_str());
			out.insert("content".to_owned(), Value::String(marker));
		}
		Value::Object(out)
	}

	fn tag(&mut self, tag: &Tag) -> String {
		match tag {
			Tag::Known(known) => <&'static str>::from(*known).to_owned(),
			Tag::Custom(_) => OPAQUE.to_owned(),
		}
	}

	/// A well-known property goes through its [`prop_rule`]; a custom key is
	/// opaque under a tokenized key.
	fn prop(&mut self, key: &PropKey, value: &DomValue) -> (String, Value) {
		match key {
			PropKey::Known(prop) => {
				let value = self
					.apply(prop_rule(*prop), &dom_json(value))
					.unwrap_or_else(opaque);
				(<&'static str>::from(*prop).to_owned(), value)
			},
			PropKey::Custom(name) => (self.key(name.as_str()), opaque()),
		}
	}

	/// Applies the typed-payload rules to a DOM `data` value. A payload that
	/// decodes as none of the typed payloads is opaque.
	fn data(&mut self, value: &Value) -> Value {
		if !value.is_object() {
			return opaque();
		}
		let raw = value.to_string();
		let rule = if decodes::<FileMentions>(&raw) {
			FILE_MENTIONS
		} else if decodes::<SkillPrompt>(&raw) {
			SKILL_PROMPT
		} else if decodes::<AdvisorMessage>(&raw) {
			ADVISOR_MESSAGE
		} else if decodes::<AsyncResult>(&raw) {
			ASYNC_RESULT
		} else if decodes::<LaunchCompletion>(&raw) {
			LAUNCH_COMPLETION
		} else if decodes::<IrcTraffic>(&raw) {
			IRC_TRAFFIC
		} else if decodes::<WorkpoolObservation>(&raw) {
			WORKPOOL_OBSERVATION
		} else if decodes::<MsgUser>(&raw) {
			MSG_USER
		} else {
			return opaque();
		};
		self.apply(rule, value).unwrap_or_else(opaque)
	}

	/// Returns the table index of `original`, minting the next one when new.
	fn index(&mut self, original: &str) -> usize {
		let next = self.tokens.len() + 1;
		*self.tokens.entry(original.to_owned()).or_insert(next)
	}

	fn token(&mut self, original: &str) -> String {
		format!("id_{}", self.index(original))
	}

	fn key(&mut self, original: &str) -> String {
		format!("key_{}", self.index(original))
	}

	fn label(&mut self, label: &str) -> String {
		if KNOWN_LABELS.contains(&label) {
			label.to_owned()
		} else {
			format!("label_{}", self.index(label))
		}
	}

	fn ident(&mut self, value: &str) -> String {
		if is_identifier(value) {
			value.to_owned()
		} else {
			self.token(value)
		}
	}

	fn builtin_name(&mut self, value: &str) -> String {
		if self.builtin.contains(value) {
			value.to_owned()
		} else {
			self.token(value)
		}
	}

	fn time(&mut self, value: &str) -> String {
		if is_time(value) {
			value.to_owned()
		} else {
			self.token(value)
		}
	}

	fn prop_name(&mut self, value: &str) -> String {
		if value.parse::<PropId>().is_ok() {
			value.to_owned()
		} else {
			self.key(value)
		}
	}

	/// Returns `[redacted #N: C chars, L lines]`.
	fn marker(&mut self, text: &str) -> String {
		let index = self.index(text);
		let chars = text.chars().count();
		let lines = text.lines().count();
		format!("[redacted #{index}: {chars} chars, {lines} lines]")
	}

	/// Tokenizes every path segment except `.`, `..` and `~`, keeping
	/// separators, scheme, drive, extension and a trailing read selector.
	fn mock_path(&mut self, path: &str) -> String {
		let mut out = String::with_capacity(path.len());
		let mut rest = path;
		if let Some((scheme, tail)) = path
			.split_once("://")
			.filter(|(scheme, _)| is_scheme(scheme))
		{
			out.push_str(scheme);
			out.push_str("://");
			rest = tail;
		} else if has_drive(path) {
			out.push_str(&path[..2]);
			rest = &path[2..];
		}
		let (body, selector) = split_selector(rest);
		let mut start = 0;
		for (index, ch) in body.char_indices() {
			if ch == '/' || ch == '\\' {
				let segment = self.segment(&body[start..index]);
				out.push_str(&segment);
				out.push(ch);
				start = index + ch.len_utf8();
			}
		}
		let segment = self.segment(&body[start..]);
		out.push_str(&segment);
		out.push_str(selector);
		out
	}

	fn segment(&mut self, segment: &str) -> String {
		if matches!(segment, "" | "." | ".." | "~") {
			return segment.to_owned();
		}
		let (stem, extension) = match segment.rfind('.') {
			Some(dot) if dot > 0 && is_extension(&segment[dot + 1..]) => segment.split_at(dot),
			_ => (segment, ""),
		};
		format!("seg_{}{extension}", self.index(stem))
	}
}

fn opaque() -> Value {
	Value::String(OPAQUE.to_owned())
}

fn handle_json(handle: Handle) -> Value {
	serde_json::to_value(handle).unwrap_or(Value::Null)
}

fn dom_json(value: &DomValue) -> Value {
	match value {
		DomValue::Null => Value::Null,
		DomValue::Bool(flag) => Value::Bool(*flag),
		DomValue::Int(number) => Value::from(*number),
		DomValue::Float(number) => {
			serde_json::Number::from_f64(*number).map_or(Value::Null, Value::Number)
		},
		DomValue::Str(text) => Value::String(text.as_str().to_owned()),
		DomValue::Json(raw) => serde_json::from_str(raw.get()).unwrap_or_else(|_| opaque()),
	}
}

fn decodes<T: DeserializeOwned>(raw: &str) -> bool {
	serde_json::from_str::<T>(raw).is_ok()
}

/// The identifier shape `^[\w.:/@+-]{1,128}$`, refusing absolute and home
/// paths, and any value with more than one `/`, which can carry a user path.
fn is_identifier(value: &str) -> bool {
	(1..=128).contains(&value.chars().count())
		&& !value.starts_with(['/', '~'])
		&& value.matches('/').count() <= 1
		&& value
			.chars()
			.all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '/' | '@' | '+' | '-'))
}

fn is_time(value: &str) -> bool {
	(1..=40).contains(&value.len())
		&& value.bytes().all(|byte| {
			byte.is_ascii_digit() || matches!(byte, b'-' | b':' | b'.' | b'T' | b'Z' | b'+')
		})
}

fn is_scheme(value: &str) -> bool {
	(1..=32).contains(&value.len())
		&& value.starts_with(|ch: char| ch.is_ascii_lowercase())
		&& value.bytes().all(|byte| {
			byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'+' | b'.' | b'-')
		})
}

const fn has_drive(path: &str) -> bool {
	let bytes = path.as_bytes();
	bytes.len() >= 2
		&& bytes[0].is_ascii_alphabetic()
		&& bytes[1] == b':'
		&& (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_extension(value: &str) -> bool {
	(1..=10).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Splits a trailing read selector such as `:10-20` or `:L5` off a path.
fn split_selector(path: &str) -> (&str, &str) {
	if let Some(colon) = path.rfind(':') {
		let selector = &path[colon + 1..];
		if colon > 0
			&& selector.starts_with(|ch: char| ch.is_ascii_digit() || ch == 'L')
			&& selector
				.chars()
				.all(|ch| ch.is_ascii_digit() || matches!(ch, '-' | ',' | '+' | 'L'))
		{
			return path.split_at(colon);
		}
	}
	(path, "")
}
