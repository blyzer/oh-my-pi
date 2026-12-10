//! Rule-based anonymizer for session journals (ADR 0057 D3, amended
//! 2026-12-03).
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
//! No string is kept because of its shape. A string is kept only when a
//! closed table holds it: a journal or tool enum, a fixed vocabulary in this
//! module, or the caller's built-in roster (only names of the shape
//! a name of the shape `^[a-z0-9][a-z0-9_.-]*(/[a-z0-9][a-z0-9_.-]*)?$` and at
//! most 64 bytes, so a `provider/model` route is kept). Every other string is
//! tokenized, and so is every entry id, because a ULID carries its creation
//! time. Absolute times are dropped, a number keeps two significant digits
//! unless it is a structural integer below [`EPOCH_FLOOR`], and a text marker
//! gives a size class instead of an exact length.
//!
//! Each export has its own token table (see [`Export`]): equal originals map
//! to equal tokens inside one export. Tokens are numbered from one counter
//! per [`Anonymizer`], so a token never repeats across the exports of one
//! anonymizer: the same secret in two exports gets two different tokens. The
//! output keeps the entry order and the length of every list. The redaction is
//! rule-based, not a guarantee; see [`REVIEW_NOTE`].
//!
//! The module is pure: it reads entries and returns values, with no file
//! system, settings or process access.

use std::collections::{HashMap, HashSet};

use omp_dom::{Handle, NodeSpec, Op, PropId, PropKey, Tag, Value as DomValue};
use omp_journal::{
	Entry, KindName,
	data::{
		AdvisorMessage, AdvisorSeverity, AsyncJobStatus, AsyncResult, FileMentions,
		InferenceRecoveryKind, IrcDirection, IrcTraffic, LaunchCompletion, LaunchDaemonFaultKind,
		LaunchDaemonStatus, MsgUser, ReceiptRole, SkillPrompt, StreamOp, WorkpoolMode,
		WorkpoolObservation,
	},
};
use omp_tool::{DiagKind, Severity as DiagSeverity, Unit as OmittedUnit};
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value, json};

/// Replacement for a value that has no rule or is opaque by rule.
pub const OPAQUE: &str = "[opaque]";

/// Note that goes with every export: the redaction is rule-based.
pub const REVIEW_NOTE: &str = "This export was anonymized by fixed rules. The redaction is \
                               rule-based, not a guarantee: review the output before you share it.";

/// Entry labels chosen by code. They are kept; any other label becomes a
/// placeholder.
///
/// A test fails when a label built in `crates/session/src`, as a literal, a
/// constant or a `format!`, is missing here. The test is
/// `every_label_and_tag_built_in_session_source_has_a_rule` in
/// `crates/session/tests/anonymize.rs`.
pub const KNOWN_LABELS: &[&str] = &[
	"con.remove",
	"con.write",
	"file.mention",
	"jobs.estimate",
	"jobs.insert",
	"jobs.restart",
	"jobs.status",
	"jobs.submitting",
	"session.exit",
	"session.exit.acknowledge",
	"session.switch",
	"skill.prompt",
];

/// Custom tags chosen by code, kept as `tool:<name>`, the journal's form of a
/// custom tag. Any other custom tag is opaque. `todo` is listed because a
/// custom `todo` is a different tag from `KnownTag::Todo`.
pub const KNOWN_TAGS: &[&str] = &[
	"active-tool",
	"checkpoint",
	"deferred-activation",
	"entry",
	"foreign-artifact",
	"plan-mode",
	"session-exit",
	"session-transitions",
	"todo",
	"tool-roster",
	"turn-counter",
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

/// Keys of a tool result or update that hold an exit status. A number under
/// one is an exit code or signal number and is kept exactly; a string is
/// kept only when it is a known status or signal name.
const STATUS_KEYS: &[&str] = &["code", "exit", "exitCode", "exit_code", "signal", "status"];

/// Lifecycle statuses kept as written: the values code writes on a `status`
/// prop, plus the common outcomes of a tool result.
const STATUSES: &[&str] = &[
	"aborted",
	"blocked",
	"canceled",
	"cancelled",
	"completed",
	"denied",
	"done",
	"error",
	"exited",
	"failed",
	"failure",
	"idle",
	"interrupted",
	"killed",
	"live",
	"ok",
	"open",
	"partial",
	"pending",
	"queued",
	"rejected",
	"running",
	"sent",
	"skipped",
	"started",
	"stopped",
	"succeeded",
	"success",
	"timed_out",
	"timeout",
	"waiting",
];

/// Provider stop reasons kept as written: the observability vocabulary plus
/// the values provider adapters and importers write.
const STOP_REASONS: &[&str] = &[
	"aborted",
	"content_filter",
	"end_turn",
	"error",
	"length",
	"max_tokens",
	"pause_turn",
	"refusal",
	"stop",
	"stop_sequence",
	"toolUse",
	"tool_calls",
	"tool_use",
];

/// Signal names kept as written, with or without the `SIG` prefix.
const SIGNALS: &[&str] = &[
	"ABRT", "ALRM", "BUS", "CHLD", "CONT", "FPE", "HUP", "ILL", "INT", "KILL", "PIPE", "QUIT",
	"SEGV", "STOP", "TERM", "TRAP", "TSTP", "TTIN", "TTOU", "USR1", "USR2", "WINCH", "XCPU", "XFSZ",
];

/// Node kinds code writes on a `kind` prop. Every [`DiagKind`] is kept too.
const NODE_KINDS: &[&str] = &[
	"advisor",
	"approval",
	"custom",
	"diagnostics",
	"error",
	"execution",
	"file",
	"image",
	"info",
	"irc",
	"job",
	"notice",
	"queued",
	"subagent",
	"text",
	"tool",
	"warn",
	"warning",
];

/// Maintenance methods of a compaction: the `<compaction>` vocabulary plus
/// `clear`.
const METHODS: &[&str] =
	&["auto", "branch", "clear", "handoff", "remote", "shake", "snapcompact", "soft"];

/// Materialization states of a mentioned file.
const FILE_STATES: &[&str] = &["image", "lines", "skipped_binary", "too_large"];

/// MIME types kept as written.
const MIME_TYPES: &[&str] = &[
	"application/gzip",
	"application/json",
	"application/octet-stream",
	"application/pdf",
	"application/xml",
	"application/zip",
	"audio/mpeg",
	"audio/ogg",
	"audio/wav",
	"image/bmp",
	"image/gif",
	"image/jpeg",
	"image/png",
	"image/svg+xml",
	"image/tiff",
	"image/webp",
	"text/css",
	"text/csv",
	"text/html",
	"text/javascript",
	"text/markdown",
	"text/plain",
	"text/xml",
	"video/mp4",
	"video/webm",
];

/// File extensions a mock path keeps. A path segment with any other
/// extension is tokenized whole.
const EXTENSIONS: &[&str] = &[
	"bash", "c", "cc", "cfg", "cjs", "conf", "cpp", "cs", "css", "csv", "diff", "gif", "go", "gz",
	"h", "hpp", "html", "ini", "java", "jpeg", "jpg", "js", "json", "jsonl", "jsx", "kt", "lock",
	"log", "lua", "md", "mjs", "nix", "patch", "pdf", "php", "png", "proto", "ps1", "py", "rb",
	"rs", "scss", "sh", "sql", "svelte", "svg", "swift", "tar", "toml", "ts", "tsx", "txt", "vue",
	"webp", "xml", "yaml", "yml", "zig", "zip", "zsh",
];

/// Smallest size class of a text marker, in chars, so short secrets share
/// one class.
const MARKER_MIN_CHARS: usize = 16;

/// The smallest structural integer that is not kept exactly.
///
/// A value of this magnitude or more may be a Unix time in seconds or in
/// milliseconds, so it keeps two significant digits like other numbers.
pub const EPOCH_FLOOR: u64 = 1_000_000_000;

/// The longest built-in name the caller can have kept, in bytes.
const BUILTIN_NAME_MAX: usize = 64;

/// How one JSON value is anonymized.
///
/// Booleans and null are kept under every rule except [`Rule::Opaque`] and
/// [`Rule::Drop`]. A number keeps two significant digits (see [`coarse`]),
/// except under [`Rule::Exact`] (see [`exact`]). A value whose shape does
/// not fit its rule is opaque.
#[derive(Clone, Copy, Debug)]
enum Rule {
	/// Kept when the closed table holds it, else tokenized.
	Listed(&'static [&'static str]),
	/// Kept when the closed check (a journal or tool enum) accepts it, else
	/// tokenized.
	Check(fn(&str) -> bool),
	/// Kept when it is a caller-supplied built-in name, else tokenized.
	Builtin,
	/// Always tokenized: user names and machine-minted ids.
	Token,
	/// A structural integer (a handle, revision, ordinal or exit code), kept
	/// exactly below [`EPOCH_FLOOR`] and with two significant digits from
	/// there. Any other shape is opaque.
	Exact,
	/// A count, size, duration or flag: a number keeps two significant
	/// digits and a boolean is kept. Any other shape is opaque.
	Scalar,
	/// Replaced by a marker with a size class.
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
	List(&'static Self),
}

/// One field name and its rule.
type Field = (&'static str, Rule);

/// A blob reference: the hash is dropped, size and `mime` are kept.
const BLOB: Rule =
	Rule::Struct(&[("h", Rule::Drop), ("n", Rule::Scalar), ("mime", Rule::Listed(MIME_TYPES))]);
const BLOBS: Rule = Rule::List(&BLOB);

/// The genesis payload; the creation time is dropped.
const GENESIS: Rule =
	Rule::Struct(&[("version", Rule::Exact), ("cwd", Rule::Path), ("created", Rule::Drop)]);
const TURN_START: Rule = Rule::Struct(&[]);
const MSG_USER: Rule = Rule::Struct(&[
	("text", Rule::Text),
	("attachments", BLOBS),
	("author", Rule::Token),
	("key", Rule::Token),
]);
const MSG_ASSISTANT_START: Rule =
	Rule::Struct(&[("model", Rule::Builtin), ("provider", Rule::Builtin), ("route", Rule::Builtin)]);
const STREAM: Rule = Rule::Struct(&[
	("sid", Rule::Exact),
	("op", Rule::Check(variant::<StreamOp>)),
	("node", Rule::Exact),
	("prop", Rule::PropName),
	("text", Rule::Text),
]);
const MSG_ASSISTANT_END: Rule = Rule::Struct(&[("stop_reason", Rule::Listed(STOP_REASONS))]);
const TOOL_CALL: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("rev", Rule::Exact),
	("call_id", Rule::Token),
	("i", Rule::Opaque),
	("args", Rule::Opaque),
	("sid", Rule::Exact),
]);
const TOOL_RESULT: Rule = Rule::Struct(&[
	("outcome", Rule::Output),
	("fault", Rule::Output),
	("prompt_parts", Rule::Opaque),
	("source_blob", BLOB),
]);
const RECEIPT_IDENTITY: Rule = Rule::Struct(&[
	("role", Rule::Check(variant::<ReceiptRole>)),
	("provider", Rule::Builtin),
	("model", Rule::Builtin),
]);
const RECOVERY: Rule = Rule::Struct(&[
	("attempt", Rule::Exact),
	("kind", Rule::Check(variant::<InferenceRecoveryKind>)),
	("rule", Rule::Token),
	("input_bytes", Rule::Scalar),
	("steps", Rule::Exact),
]);
const TURN_RECEIPT: Rule = Rule::Struct(&[
	("tokens_in", Rule::Scalar),
	("tokens_out", Rule::Scalar),
	("cost_nano_usd", Rule::Scalar),
	("cache_read", Rule::Scalar),
	("cache_write", Rule::Scalar),
	("ttft_ms", Rule::Scalar),
	("duration_ms", Rule::Scalar),
	("premium_requests_millionths", Rule::Scalar),
	("identity", RECEIPT_IDENTITY),
	("recoveries", Rule::List(&RECOVERY)),
]);
const PATCH: Rule = Rule::Struct(&[
	("ops", Rule::Ops),
	("idempotency", Rule::Struct(&[("key", Rule::Token), ("request", Rule::Opaque)])),
]);
const COMPACTION: Rule = Rule::Struct(&[
	("summary", BLOB),
	("boundary", Rule::Token),
	("method", Rule::Listed(METHODS)),
	("tokens_before", Rule::Scalar),
	("tokens_after", Rule::Scalar),
	("warning", Rule::Text),
	("frames", BLOBS),
]);

const MENTIONED_FILE: Rule = Rule::Struct(&[
	("path", Rule::Path),
	("content", Rule::Text),
	("state", Rule::Listed(FILE_STATES)),
	("line_count", Rule::Scalar),
	("byte_size", Rule::Scalar),
	("attachment", BLOB),
]);
const FILE_MENTIONS: Rule = Rule::Struct(&[("files", Rule::List(&MENTIONED_FILE))]);
const SKILL_PROMPT: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("args", Rule::Text),
	("path", Rule::Path),
	("prompt_body", Rule::Text),
	("line_count", Rule::Scalar),
]);
const ADVISOR_NOTE: Rule = Rule::Struct(&[
	("advisor", Rule::Builtin),
	("severity", Rule::Check(variant::<AdvisorSeverity>)),
	("note", Rule::Text),
]);
const ADVISOR_MESSAGE: Rule = Rule::Struct(&[("notes", Rule::List(&ADVISOR_NOTE))]);
const ASYNC_JOB: Rule = Rule::Struct(&[
	("id", Rule::Token),
	("type", Rule::Builtin),
	("label", Rule::Text),
	("duration_ms", Rule::Scalar),
	("status", Rule::Check(variant::<AsyncJobStatus>)),
	("artifact", Rule::Path),
	("fault", Rule::Text),
]);
const ASYNC_RESULT: Rule = Rule::Struct(&[("jobs", Rule::List(&ASYNC_JOB))]);
const DAEMON_FAULT: Rule = Rule::Struct(&[
	("kind", Rule::Check(variant::<LaunchDaemonFaultKind>)),
	("message", Rule::Text),
	("signal", Rule::Check(signal)),
]);
const DAEMON: Rule = Rule::Struct(&[
	("name", Rule::Builtin),
	("status", Rule::Check(variant::<LaunchDaemonStatus>)),
	("exit_code", Rule::Exact),
	("duration_ms", Rule::Scalar),
	("fault", DAEMON_FAULT),
]);
const LAUNCH_COMPLETION: Rule = Rule::Struct(&[("daemons", Rule::List(&DAEMON))]);
const IRC_TRAFFIC: Rule = Rule::Struct(&[
	("direction", Rule::Check(variant::<IrcDirection>)),
	("from", Rule::Token),
	("to", Rule::Token),
	("body", Rule::Text),
	("reply_to", Rule::Token),
	("pool", Rule::Token),
	("mode", Rule::Check(variant::<WorkpoolMode>)),
	("timestamp_ms", Rule::Drop),
]);
const WORKPOOL_OBSERVATION: Rule = Rule::Struct(&[
	("pool", Rule::Token),
	("from", Rule::Token),
	("to", Rule::Token),
	("body", Rule::Text),
	("mode", Rule::Check(variant::<WorkpoolMode>)),
	("reply_to", Rule::Token),
	("timestamp_ms", Rule::Drop),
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
		PropId::Rev
		| PropId::Sid
		| PropId::Turn
		| PropId::Order
		| PropId::Revision
		| PropId::Exit
		| PropId::Usage => Rule::Exact,
		PropId::Engaged
		| PropId::Lines
		| PropId::TokensIn
		| PropId::TokensOut
		| PropId::CostNanoUsd
		| PropId::CacheRead
		| PropId::CacheWrite
		| PropId::TtftMs
		| PropId::DurationMs
		| PropId::PremiumRequests
		| PropId::TokensBefore
		| PropId::TokensAfter
		| PropId::FrameCount
		| PropId::Synthetic
		| PropId::Live
		| PropId::Bytes
		| PropId::Truncated
		| PropId::Omitted => Rule::Scalar,
		PropId::Id
		| PropId::Cause
		| PropId::CallId
		| PropId::Boundary
		| PropId::Op
		| PropId::Author => Rule::Token,
		PropId::Status => Rule::Listed(STATUSES),
		PropId::StopReason => Rule::Listed(STOP_REASONS),
		PropId::Method => Rule::Listed(METHODS),
		PropId::Mime => Rule::Listed(MIME_TYPES),
		PropId::Severity => Rule::Check(severity),
		PropId::Kind => Rule::Check(node_kind),
		PropId::Signal => Rule::Check(signal),
		PropId::Unit => Rule::Check(variant::<OmittedUnit>),
		PropId::Name | PropId::Model | PropId::Provider | PropId::Route => Rule::Builtin,
		PropId::Text
		| PropId::Thinking
		| PropId::Summary
		| PropId::Warning
		| PropId::Detail
		| PropId::Selector
		| PropId::Label
		| PropId::Continuation => Rule::Text,
		PropId::Path | PropId::Recovery => Rule::Path,
		PropId::Data => Rule::Data,
		PropId::Frames => BLOBS,
		// `until` is a deadline, an absolute time.
		PropId::I
		| PropId::Args
		| PropId::Outcome
		| PropId::Fault
		| PropId::Value
		| PropId::Blob
		| PropId::Until => Rule::Opaque,
	}
}

/// Returns whether `value` is the wire name of one variant of the closed
/// enum `T`.
fn variant<T: DeserializeOwned>(value: &str) -> bool {
	serde_json::from_value::<T>(Value::String(value.to_owned())).is_ok()
}

/// A diagnostic or advisor severity.
fn severity(value: &str) -> bool {
	variant::<DiagSeverity>(value) || variant::<AdvisorSeverity>(value)
}

/// A node kind code writes, or a diagnostic kind.
fn node_kind(value: &str) -> bool {
	NODE_KINDS.contains(&value) || variant::<DiagKind>(value)
}

/// A signal name, with or without the `SIG` prefix.
fn signal(value: &str) -> bool {
	SIGNALS.contains(&value.strip_prefix("SIG").unwrap_or(value))
}

/// A status or signal name under a tool result's status key.
fn exit_status(value: &str) -> bool {
	STATUSES.contains(&value) || signal(value)
}

/// The anonymizer's fixed rules, the built-in names it keeps and the token
/// counter shared by its exports.
///
/// Each [`Self::export`] (and each [`Self::journal`] call) starts its own token
/// table, but the numbers come from one counter, so reusing one value for
/// several exports never gives the same secret the same token in two of them.
pub struct Anonymizer {
	builtin: HashSet<String>,
	minted:  usize,
}

impl Anonymizer {
	/// Creates an anonymizer that keeps the given built-in names.
	///
	/// The caller passes the built-in roster only: the built-in tool names and
	/// the built-in model catalog's model, provider and route names, never a
	/// value read from a session, a setting or the user. A name is kept only
	/// when it has the shape `^[a-z0-9][a-z0-9_.-]*(/[a-z0-9][a-z0-9_.-]*)?$`
	/// and at most 64 bytes; any other supplied value, such as an email or a
	/// path, is not kept and is tokenized wherever it appears. A route written
	/// `provider/model` has the shape and is kept. Every other tool, skill,
	/// advisor, daemon, job type, model, provider or route name is tokenized.
	pub fn new<I, S>(builtin_names: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		let builtin = builtin_names
			.into_iter()
			.map(Into::into)
			.filter(|name: &String| builtin_name_shape(name))
			.collect();
		Self { builtin, minted: 0 }
	}

	/// Starts one export with an empty token table.
	pub fn export(&mut self) -> Export<'_> {
		Export { builtin: &self.builtin, minted: &mut self.minted, tokens: HashMap::new() }
	}

	/// Returns the anonymized entries as JSON Lines, one entry per line.
	///
	/// Each call is one export with its own token table.
	pub fn journal(&mut self, entries: &[Entry]) -> String {
		let mut export = self.export();
		let mut out = String::new();
		for entry in entries {
			out.push_str(&export.entry(entry).to_string());
			out.push('\n');
		}
		out
	}
}

/// One export and its token table.
///
/// Equal originals get equal tokens across every entry this value reads. A
/// token is the order of first appearance, so the same token in two exports
/// says nothing about the originals.
pub struct Export<'a> {
	builtin: &'a HashSet<String>,
	minted:  &'a mut usize,
	tokens:  HashMap<String, usize>,
}

impl Export<'_> {
	/// Returns one anonymized entry as a JSON object with the journal's
	/// `id`, `kind`, `by`, `prior`, `label` and `data` envelope.
	///
	/// Entry ids are tokenized like other machine ids, because a ULID carries
	/// its creation time; a `boundary` or `cause` naming the same entry gets
	/// the same token. A kind outside the closed vocabulary is tokenized and
	/// its payload is opaque whole.
	pub fn entry(&mut self, entry: &Entry) -> Value {
		let known = if entry.kind.is_known() {
			entry.kind.name.as_str().parse::<KindName>().ok()
		} else {
			None
		};
		let (kind, data) = if let Some(name) = known {
			(entry.kind.to_string(), self.payload(kind_rule(name), entry.data.as_str()))
		} else {
			let token = self.index(entry.kind.name.as_str());
			let rev = exact(&Number::from(entry.kind.rev));
			(format!("kind_{token}@{rev}"), opaque())
		};
		let label = entry.label.as_ref().map(|label| self.label(label.as_str()));
		let id = self.token(&entry.id.to_string());
		let by = entry.by.map(|by| self.token(&by.to_string()));
		let prior = entry.prior.map(|prior| self.token(&prior.to_string()));
		json!({
			"id": id,
			"kind": kind,
			"by": by,
			"prior": prior,
			"label": label,
			"data": data,
		})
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
		match value {
			Value::Null | Value::Bool(_) => return Some(value.clone()),
			Value::Number(number) if matches!(rule, Rule::Exact) => return Some(exact(number)),
			Value::Number(number) => return Some(coarse(number)),
			_ => {},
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
			(Rule::Listed(table), Value::String(text)) => Value::String(self.listed(table, text)),
			(Rule::Check(check), Value::String(text)) => Value::String(self.checked(check, text)),
			(Rule::Builtin, Value::String(text)) => Value::String(self.builtin_name(text)),
			(Rule::Token, Value::String(text)) => Value::String(self.token(text)),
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

	/// Keeps the exit status and numeric fields of a tool result or update.
	fn output(&mut self, value: &Value) -> Value {
		match value {
			Value::Null | Value::Bool(_) => value.clone(),
			Value::Number(number) => coarse(number),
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
					let item = if STATUS_KEYS.contains(&key.as_str()) {
						match item {
							Value::String(text) => Value::String(self.checked(exit_status, text)),
							Value::Number(number) => status_number(number),
							_ => self.output(item),
						}
					} else {
						self.output(item)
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
		let tag = Self::tag(&node.tag);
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

	/// A known tag keeps its name. A custom tag keeps `tool:<name>` only when
	/// [`KNOWN_TAGS`] holds the name; any other custom tag is opaque.
	fn tag(tag: &Tag) -> String {
		match tag {
			Tag::Known(known) => <&'static str>::from(*known).to_owned(),
			Tag::Custom(name) if KNOWN_TAGS.contains(&name.as_str()) => {
				format!("tool:{}", name.as_str())
			},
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

	/// Returns the table index of `original`, minting the next number of the
	/// anonymizer's counter when this export has not seen it.
	fn index(&mut self, original: &str) -> usize {
		if let Some(index) = self.tokens.get(original) {
			return *index;
		}
		*self.minted += 1;
		self.tokens.insert(original.to_owned(), *self.minted);
		*self.minted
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

	/// Keeps `value` when the closed table holds it, else tokenizes it.
	fn listed(&mut self, table: &[&str], value: &str) -> String {
		if table.contains(&value) {
			value.to_owned()
		} else {
			self.token(value)
		}
	}

	/// Keeps `value` when the closed check accepts it, else tokenizes it.
	fn checked(&mut self, check: fn(&str) -> bool, value: &str) -> String {
		if check(value) {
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

	fn prop_name(&mut self, value: &str) -> String {
		if value.parse::<PropId>().is_ok() {
			value.to_owned()
		} else {
			self.key(value)
		}
	}

	/// Returns `[redacted #N: up to C chars, up to L lines]`. C and L are size
	/// classes (powers of two, C at least [`MARKER_MIN_CHARS`]), not exact
	/// counts, so a marker does not give away the length of a secret.
	fn marker(&mut self, text: &str) -> String {
		let index = self.index(text);
		let chars = size_class(text.chars().count(), MARKER_MIN_CHARS);
		let lines = size_class(text.lines().count(), 1);
		format!("[redacted #{index}: up to {chars} chars, up to {lines} lines]")
	}

	/// Tokenizes every path segment except `.`, `..` and `~`, keeping
	/// separators, scheme, drive, a known extension (see [`EXTENSIONS`]) and a
	/// trailing read selector.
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

	/// Tokenizes one path segment. An extension in [`EXTENSIONS`] is kept; a
	/// segment with any other extension is tokenized whole.
	fn segment(&mut self, segment: &str) -> String {
		if matches!(segment, "" | "." | ".." | "~") {
			return segment.to_owned();
		}
		let (stem, extension) = match segment.rfind('.') {
			Some(dot) if dot > 0 && EXTENSIONS.contains(&&segment[dot + 1..]) => segment.split_at(dot),
			_ => (segment, ""),
		};
		format!("seg_{}{extension}", self.index(stem))
	}
}

fn opaque() -> Value {
	Value::String(OPAQUE.to_owned())
}

/// The largest exit status or signal number kept exactly. A Unix exit status is
/// one byte, and the conventional `128 + signal` codes stay inside it (130 is
/// SIGINT, 137 SIGKILL, 143 SIGTERM). A larger integer under a status key is
/// not a conventional code, so it is treated as an arbitrary number.
const STATUS_MAX: u64 = 255;

/// Keeps a number under a tool status key (`code`, `exit`, `exitCode`,
/// `exit_code`, `signal`, `status`) exactly when it is a conventional exit
/// status or signal number, 0 to 255 (see [`STATUS_MAX`]). Any other number,
/// a float, a negative value or a larger integer, keeps two significant digits
/// (see [`coarse`]). [`exact`] is unchanged and still serves the other
/// structural integers.
fn status_number(number: &Number) -> Value {
	match number.as_u64() {
		Some(value) if value <= STATUS_MAX => Value::Number(number.clone()),
		_ => coarse(number),
	}
}

/// Keeps a structural integer exactly while it is below [`EPOCH_FLOOR`] in
/// magnitude; from there it may be an epoch time, so it keeps two
/// significant digits (see [`coarse`]).
fn exact(number: &Number) -> Value {
	let epoch_like = if let Some(value) = number.as_u64() {
		value >= EPOCH_FLOOR
	} else if let Some(value) = number.as_i64() {
		value.unsigned_abs() >= EPOCH_FLOOR
	} else {
		number.as_f64().is_none_or(|value| value.abs() >= 1e9)
	};
	if epoch_like {
		coarse(number)
	} else {
		Value::Number(number.clone())
	}
}

/// Returns whether `name` has the built-in name shape
/// `^[a-z0-9][a-z0-9_.-]*(/[a-z0-9][a-z0-9_.-]*)?$` and at most
/// [`BUILTIN_NAME_MAX`] bytes. A segment starts with an ASCII lowercase letter
/// or digit and continues with lowercase letters, digits, `_`, `.` or `-`; one
/// optional slash joins a provider and a model.
fn builtin_name_shape(name: &str) -> bool {
	fn segment(part: &str) -> bool {
		part.starts_with(|ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit())
			&& part.bytes().all(|byte| {
				byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
			})
	}
	(1..=BUILTIN_NAME_MAX).contains(&name.len())
		&& match name.split_once('/') {
			Some((provider, model)) => segment(provider) && segment(model),
			None => segment(name),
		}
}

/// Keeps two significant digits of a number, so a count, size or time keeps
/// its magnitude but not its exact value: `12345` becomes `12000`. An
/// integer is rounded toward zero.
fn coarse(number: &Number) -> Value {
	if let Some(value) = number.as_u64() {
		Value::from(two_digits(value))
	} else if let Some(value) = number.as_i64() {
		let magnitude = i64::try_from(two_digits(value.unsigned_abs())).unwrap_or(i64::MAX);
		Value::from(-magnitude)
	} else {
		number
			.as_f64()
			.and_then(|value| format!("{value:.1e}").parse::<f64>().ok())
			.and_then(Number::from_f64)
			.map_or(Value::Null, Value::Number)
	}
}

/// Rounds `value` toward zero to two significant decimal digits.
const fn two_digits(value: u64) -> u64 {
	let mut scale = 1;
	while value / scale >= 100 {
		scale *= 10;
	}
	value / scale * scale
}

/// Returns the smallest power of two that is at least `count` and `floor`.
pub fn size_class(count: usize, floor: usize) -> usize {
	count
		.max(floor)
		.checked_next_power_of_two()
		.unwrap_or(usize::MAX)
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
