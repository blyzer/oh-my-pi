//! ADR 0057 A1: the journal anonymizer's rules, golden outputs and canaries.

use std::{
	fs,
	path::{Path, PathBuf},
};

use omp_ast::{
	SupportLang,
	ops::{collect_matches, compile_pattern, resolve_strictness},
};
use omp_core::Str;
use omp_dom::PropId;
use omp_journal::{Entry, Kind, KindName};
use omp_session::anonymize::{Anonymizer, KNOWN_LABELS, KNOWN_TAGS, OPAQUE, REVIEW_NOTE};
use serde_json::{Value, json};

const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const BY: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
/// The built-in roster as the caller passes it: tool and model catalog
/// names, including a `provider/model` route (ADR 0057 D3).
const BUILTIN: &[&str] =
	&["bash", "read", "anthropic", "claude", "claude-opus-4", "anthropic/claude-opus-4"];

fn anonymizer() -> Anonymizer {
	Anonymizer::new(BUILTIN.iter().copied())
}

fn entry(kind: Kind, label: Option<&str>, data: &str) -> Entry {
	Entry {
		id: ID.parse().expect("valid entry id"),
		kind,
		by: Some(BY.parse().expect("valid entry id")),
		prior: None,
		label: label.map(Str::new),
		data: Str::new(data),
	}
}

fn known(kind: KindName, data: &Value) -> Entry {
	entry(Kind::known(kind), None, &data.to_string())
}

/// Anonymizes one entry with a fresh token table and returns its `data`.
fn anonymized(kind: KindName, data: &Value) -> Value {
	anonymizer().export().entry(&known(kind, data))["data"].clone()
}

fn ops(ops: &Value) -> Value {
	anonymized(KindName::Patch, &json!({ "ops": ops }))["ops"].clone()
}

fn hex(byte: &str) -> String {
	byte.repeat(32)
}

/// The wire name of one property.
fn prop(id: PropId) -> &'static str {
	id.into()
}

/// The marker of a single-line text of at most 16 chars.
fn short_marker(index: usize) -> String {
	format!("[redacted #{index}: up to 16 chars, up to 1 lines]")
}

#[test]
fn envelope_tokenizes_entry_ids_and_keeps_known_kind() {
	let out = anonymizer().export().entry(&entry(
		Kind::known(KindName::Journal),
		Some("session.switch"),
		r#"{"version":1}"#,
	));
	assert_eq!(
		out,
		json!({
			"id": "id_1",
			"kind": "journal@1",
			"by": "id_2",
			"prior": null,
			"label": "session.switch",
			"data": { "version": 1 },
		})
	);
}

#[test]
fn entry_ids_share_tokens_with_their_references() {
	let mut anonymizer = anonymizer();
	let mut export = anonymizer.export();
	let first = export.entry(&known(KindName::TurnStart, &json!({})));
	let mut next = known(
		KindName::Compaction,
		&json!({ "summary": { "h": hex("ab"), "n": 1 }, "boundary": ID }),
	);
	next.prior = Some(ID.parse().expect("valid entry id"));
	let second = export.entry(&next);
	assert_eq!(first["id"], "id_1");
	assert_eq!(first["by"], "id_2");
	assert_eq!(second["id"], "id_1");
	assert_eq!(second["prior"], "id_1");
	assert_eq!(second["data"]["boundary"], "id_1");
	let text = format!("{first}{second}");
	assert!(!text.contains(ID) && !text.contains(BY), "{text}");
}

#[test]
fn golden_output_per_kind() {
	let rows: Vec<(KindName, Value, Value)> = vec![
		(
			KindName::Journal,
			json!({
				"version": 1,
				"cwd": "/Users/alice/work",
				"created": "2026-12-03T10:00:00Z",
				"host": "alice-mbp",
			}),
			json!({
				"version": 1,
				"cwd": "/seg_1/seg_2/seg_3",
				"key_4": OPAQUE,
			}),
		),
		(KindName::TurnStart, json!({}), json!({})),
		(
			KindName::MsgUser,
			json!({
				"text": "hi there\nok",
				"attachments": [{ "h": hex("ab"), "n": 5, "mime": "image/png" }],
				"author": "Ada",
				"key": "submit-7",
			}),
			json!({
				"text": "[redacted #1: up to 16 chars, up to 2 lines]",
				"attachments": [{ "n": 5, "mime": "image/png" }],
				"author": "id_2",
				"key": "id_3",
			}),
		),
		(
			KindName::MsgAssistantStart,
			json!({ "model": "claude-opus-4", "provider": "anthropic", "route": "has space" }),
			json!({ "model": "claude-opus-4", "provider": "anthropic", "route": "id_1" }),
		),
		(
			KindName::Stream,
			json!({ "sid": 3, "op": "append", "node": 9, "prop": "text", "text": "hello" }),
			json!({
				"sid": 3,
				"op": "append",
				"node": 9,
				"prop": "text",
				"text": short_marker(1),
			}),
		),
		(
			KindName::MsgAssistantEnd,
			json!({ "stop_reason": "end_turn" }),
			json!({ "stop_reason": "end_turn" }),
		),
		(
			KindName::ToolCall,
			json!({
				"name": "my tool",
				"rev": 1,
				"call_id": "call_1",
				"i": "intent",
				"args": { "command": "ls" },
				"sid": 2,
			}),
			json!({
				"name": "id_1",
				"rev": 1,
				"call_id": "id_2",
				"i": OPAQUE,
				"args": OPAQUE,
				"sid": 2,
			}),
		),
		(
			KindName::ToolUpdate,
			json!({ "exit_code": 0, "stdout": "x", "nested": { "bytes": 12, "path": "/a" } }),
			json!({ "exit_code": 0, "key_1": OPAQUE, "key_2": { "bytes": 12, "key_3": OPAQUE } }),
		),
		(
			KindName::ToolResult,
			json!({
				"outcome": { "status": "ok", "count": 3, "text": "body" },
				"prompt_parts": ["x"],
				"source_blob": { "h": hex("cd"), "n": 17 },
			}),
			json!({
				"outcome": { "status": "ok", "count": 3, "key_1": OPAQUE },
				"prompt_parts": OPAQUE,
				"source_blob": { "n": 17 },
			}),
		),
		(
			KindName::TurnReceipt,
			json!({
				"tokens_in": 12_345,
				"tokens_out": 20,
				"cost_nano_usd": 98_765,
				"identity": { "role": "primary", "provider": "anthropic", "model": "claude" },
				"recoveries": [
					{ "attempt": 1, "kind": "json_repair", "rule": "r1", "input_bytes": 5, "steps": 2 }
				],
			}),
			json!({
				"tokens_in": 12_000,
				"tokens_out": 20,
				"cost_nano_usd": 98_000,
				"identity": { "role": "primary", "provider": "anthropic", "model": "claude" },
				"recoveries": [
					{ "attempt": 1, "kind": "json_repair", "rule": "id_1", "input_bytes": 5, "steps": 2 }
				],
			}),
		),
		(
			KindName::Patch,
			json!({
				"ops": [
					["ins", 1, null, {
						"tag": "user",
						"props": [["status", "done"], ["text", "hello"], ["secret", "x"]],
						"content": "body",
					}],
					["set", 2, "path", "/Users/alice/x.rs"],
					["mv", 3, 1, null],
					["rm", 4],
				],
				"idempotency": { "key": "K", "request": { "text": "x" } },
			}),
			json!({
				"ops": [
					["ins", 1, null, {
						"tag": "user",
						"props": [
							["status", "done"],
							["text", short_marker(1)],
							["key_2", OPAQUE],
						],
						"content": short_marker(3),
					}],
					["set", 2, "path", "/seg_4/seg_5/seg_6.rs"],
					["mv", 3, 1, null],
					["rm", 4],
				],
				"idempotency": { "key": "id_7", "request": OPAQUE },
			}),
		),
		(
			KindName::Compaction,
			json!({
				"summary": { "h": hex("ef"), "n": 100 },
				"boundary": ID,
				"method": "handoff",
				"tokens_before": 1000,
				"tokens_after": 100,
				"warning": "careful now",
				"frames": [{ "h": hex("12"), "n": 3, "mime": "image/png" }],
			}),
			json!({
				"summary": { "n": 100 },
				"boundary": "id_1",
				"method": "handoff",
				"tokens_before": 1000,
				"tokens_after": 100,
				"warning": short_marker(2),
				"frames": [{ "n": 3, "mime": "image/png" }],
			}),
		),
	];
	let mut kinds: Vec<&'static str> = rows.iter().map(|(kind, ..)| (*kind).into()).collect();
	kinds.sort_unstable();
	kinds.dedup();
	assert_eq!(kinds.len(), 12, "every closed kind has one golden row");
	for (kind, input, expected) in rows {
		assert_eq!(anonymized(kind, &input), expected, "golden output for {kind}");
	}
}

#[test]
fn builtin_tool_names_are_kept() {
	let out = anonymized(KindName::ToolCall, &json!({ "name": "bash", "rev": 1, "call_id": "c" }));
	assert_eq!(out["name"], "bash");
}

/// What a `set` of `"alice"` and of `12345` becomes under each property
/// rule.
#[derive(Clone, Copy, Debug)]
enum Expect {
	/// A closed table: the given value is kept, `"alice"` is tokenized and
	/// the number keeps two significant digits.
	Closed(&'static str),
	/// Tokenized string, number with two significant digits.
	Token,
	/// A structural integer: the string is opaque, the number exact.
	Exact,
	/// Text marker, number with two significant digits.
	Text,
	/// Mock path, number with two significant digits.
	Path,
	/// The string has the wrong shape for the rule; number with two
	/// significant digits.
	Shape,
	/// Both opaque.
	Opaque,
}

const PROP_GOLDEN: &[(PropId, Expect)] = &[
	(PropId::Id, Expect::Token),
	(PropId::Status, Expect::Closed("running")),
	(PropId::Rev, Expect::Exact),
	(PropId::I, Expect::Opaque),
	(PropId::Severity, Expect::Closed("error")),
	(PropId::Model, Expect::Closed("claude")),
	(PropId::Provider, Expect::Closed("anthropic")),
	(PropId::Route, Expect::Closed("anthropic/claude-opus-4")),
	(PropId::StopReason, Expect::Closed("end_turn")),
	(PropId::Text, Expect::Text),
	(PropId::Thinking, Expect::Text),
	(PropId::Name, Expect::Closed("bash")),
	(PropId::Kind, Expect::Closed("advisor")),
	(PropId::Engaged, Expect::Shape),
	(PropId::Sid, Expect::Exact),
	(PropId::Path, Expect::Path),
	(PropId::Lines, Expect::Shape),
	(PropId::Cause, Expect::Token),
	(PropId::Args, Expect::Opaque),
	(PropId::Outcome, Expect::Opaque),
	(PropId::Fault, Expect::Opaque),
	(PropId::Data, Expect::Shape),
	(PropId::CallId, Expect::Token),
	(PropId::TokensIn, Expect::Shape),
	(PropId::TokensOut, Expect::Shape),
	(PropId::CostNanoUsd, Expect::Shape),
	(PropId::CacheRead, Expect::Shape),
	(PropId::CacheWrite, Expect::Shape),
	(PropId::TtftMs, Expect::Shape),
	(PropId::DurationMs, Expect::Shape),
	(PropId::PremiumRequests, Expect::Shape),
	(PropId::Boundary, Expect::Token),
	(PropId::Summary, Expect::Text),
	(PropId::Method, Expect::Closed("handoff")),
	(PropId::TokensBefore, Expect::Shape),
	(PropId::TokensAfter, Expect::Shape),
	(PropId::Frames, Expect::Shape),
	(PropId::FrameCount, Expect::Shape),
	(PropId::Warning, Expect::Text),
	(PropId::Author, Expect::Token),
	(PropId::Synthetic, Expect::Shape),
	(PropId::Turn, Expect::Exact),
	(PropId::Order, Expect::Exact),
	(PropId::Revision, Expect::Exact),
	(PropId::Detail, Expect::Text),
	(PropId::Live, Expect::Shape),
	(PropId::Bytes, Expect::Shape),
	(PropId::Exit, Expect::Exact),
	(PropId::Signal, Expect::Closed("SIGTERM")),
	(PropId::Op, Expect::Token),
	(PropId::Until, Expect::Opaque),
	(PropId::Selector, Expect::Text),
	(PropId::Value, Expect::Opaque),
	(PropId::Label, Expect::Text),
	(PropId::Usage, Expect::Exact),
	(PropId::Mime, Expect::Closed("image/png")),
	(PropId::Blob, Expect::Opaque),
	(PropId::Truncated, Expect::Shape),
	(PropId::Recovery, Expect::Path),
	(PropId::Continuation, Expect::Text),
	(PropId::Omitted, Expect::Shape),
	(PropId::Unit, Expect::Closed("lines")),
];

#[test]
fn golden_output_per_prop_id() {
	assert_eq!(PROP_GOLDEN.len(), PropId::ALL.len(), "one golden row per PropId");
	for &prop in PropId::ALL {
		let Some(&(_, expect)) = PROP_GOLDEN.iter().find(|(row, _)| *row == prop) else {
			panic!("PropId {prop} has no anonymizer golden row");
		};
		let name: &'static str = prop.into();
		let text = match expect {
			Expect::Closed(_) | Expect::Token => json!("id_1"),
			Expect::Text => json!(short_marker(1)),
			Expect::Path => json!("seg_1"),
			Expect::Exact | Expect::Shape | Expect::Opaque => json!(OPAQUE),
		};
		let number = match expect {
			Expect::Exact => json!(12_345),
			Expect::Opaque => json!(OPAQUE),
			Expect::Closed(_) | Expect::Token | Expect::Text | Expect::Path | Expect::Shape => {
				json!(12_000)
			},
		};
		assert_eq!(
			ops(&json!([["set", 1, name, "alice"]])),
			json!([["set", 1, name, text]]),
			"string value of {prop}"
		);
		assert_eq!(
			ops(&json!([["set", 1, name, 12_345]])),
			json!([["set", 1, name, number]]),
			"number value of {prop}"
		);
		if let Expect::Closed(value) = expect {
			assert_eq!(
				ops(&json!([["set", 1, name, value]])),
				json!([["set", 1, name, value]]),
				"known value of {prop}"
			);
		}
	}
}

#[test]
fn typed_data_payload_goes_through_its_rules() {
	let out = ops(&json!([["ins", 1, null, {
		"tag": "user",
		"props": [["data", { "files": [{
			"path": "src/main.rs",
			"content": "fn main() {}",
			"state": "lines",
			"line_count": 1,
		}] }]],
	}]]));
	assert_eq!(
		out,
		json!([["ins", 1, null, {
			"tag": "user",
			"props": [["data", { "files": [{
				"path": "seg_1/seg_2.rs",
				"content": short_marker(3),
				"state": "lines",
				"line_count": 1,
			}] }]],
		}]])
	);
}

/// A label or a tag that a journal construct puts in the session tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Site {
	/// The `label` of a journal entry or of a transaction.
	Label,
	/// A custom tag of a session-tree node.
	Tag,
}

/// One syntax form that builds a label or a tag, matched through `omp-ast`.
struct Form {
	site:     Site,
	context:  &'static str,
	selector: Option<&'static str>,
}

/// Every syntax form that builds a label or a tag. A form that only passes a
/// value on is listed in `PASSED_ON` instead.
const FORMS: &[Form] = &[
	Form {
		site:     Site::Label,
		context:  "fn f() { S { label: $V }; }",
		selector: Some("field_initializer"),
	},
	Form {
		site:     Site::Label,
		context:  "fn f() { S { label }; }",
		selector: Some("shorthand_field_initializer"),
	},
	Form { site: Site::Label, context: "$R.commit($K, $B, $V, $P, $D)", selector: None },
	Form { site: Site::Tag, context: "Tag::Custom($V)", selector: None },
	Form { site: Site::Tag, context: "insert_root($D, $T, $V)", selector: None },
	Form { site: Site::Tag, context: "insert_root_with($D, $T, $V, $$$R)", selector: None },
];

/// Values that a form passes on rather than builds, as (file under `src`,
/// expression, where the value is built). Each one is covered because its
/// origin is a scanned site or a default-deny rule of the anonymizer.
const PASSED_ON: &[(&str, &str, &str)] = &[
	("session.rs", "label", "the `label` of `commit`; its callers are scanned"),
	("session.rs", "txn.label", "a transaction's label, built by its caller at a scanned site"),
	("fold.rs", "entry.label", "a journal entry's label, written at a scanned site"),
	(
		"fold.rs",
		"payload.name",
		"a tool name from a payload; a custom tag is kept only from KNOWN_TAGS",
	),
	(
		"components/lifecycle.rs",
		"tag",
		"the `tag` of `insert_root` and `insert_root_with`; their call sites are scanned",
	),
];

/// Returns `text` ready for the scan: `vec![` becomes `[` at the same width, so
/// the struct literals inside a macro parse, and every `#[cfg(test)] mod` is
/// blanked with its line breaks kept, so line numbers stay true.
fn production(text: &str) -> String {
	const MARKER: &str = "#[cfg(test)]";
	let text = text.replace("vec![", "    [");
	let mut out = String::with_capacity(text.len());
	let mut rest = text.as_str();
	while let Some(start) = rest.find(MARKER) {
		let after = &rest[start + MARKER.len()..];
		let body = after.trim_start();
		if !body.starts_with("mod ") {
			out.push_str(&rest[..start + MARKER.len()]);
			rest = after;
			continue;
		}
		let Some(open) = body.find('{') else { break };
		let mut depth = 0_usize;
		let mut close = body.len();
		for (index, byte) in body.bytes().enumerate().skip(open) {
			match byte {
				b'{' => depth += 1,
				b'}' => {
					depth -= 1;
					if depth == 0 {
						close = index + 1;
						break;
					}
				},
				_ => {},
			}
		}
		let block_end = rest.len() - body.len() + close;
		out.push_str(&rest[..start]);
		out.extend(
			rest[start..block_end]
				.chars()
				.map(|ch| if ch == '\n' { '\n' } else { ' ' }),
		);
		rest = &rest[block_end..];
	}
	out.push_str(rest);
	out
}

/// One match of a form: its line, its text and the text bound to each
/// metavariable, keyed by its name without the `$`.
struct Hit {
	line:  usize,
	text:  String,
	binds: Vec<(String, String)>,
}

impl Hit {
	fn bind(&self, name: &str) -> Option<&str> {
		self
			.binds
			.iter()
			.find(|(key, _)| key == name)
			.map(|(_, value)| value.as_str())
	}
}

/// Matches `context` (with `selector`) against `text` and returns every hit.
fn hits(text: &str, context: &str, selector: Option<&str>) -> Vec<Hit> {
	let pattern = compile_pattern(context, selector, &resolve_strictness(None), SupportLang::Rust)
		.expect("the scan pattern compiles");
	collect_matches(text, SupportLang::Rust, std::slice::from_ref(&pattern))
		.into_iter()
		.map(|found| Hit {
			line:  found.line,
			text:  found.text.as_str().to_owned(),
			binds: found
				.bindings
				.iter()
				.map(|binding| {
					let name = binding.name.as_str().trim_start_matches('$');
					(name.to_owned(), binding.value.as_str().to_owned())
				})
				.collect(),
		})
		.collect()
}

/// A `const` in one file, for a label or tag that is passed by name.
struct Const {
	file:  String,
	name:  String,
	value: String,
}

fn constants(files: &[(String, String)]) -> Vec<Const> {
	let mut out = Vec::new();
	for (file, text) in files {
		for context in
			["const $N: $T = $V;", "pub const $N: $T = $V;", "pub(crate) const $N: $T = $V;"]
		{
			for hit in hits(text, context, None) {
				if let (Some(name), Some(value)) = (hit.bind("N"), hit.bind("V")) {
					out.push(Const {
						file:  file.clone(),
						name:  name.to_owned(),
						value: value.to_owned(),
					});
				}
			}
		}
	}
	out
}

/// The text of a plain string literal, without its quotes.
fn literal(text: &str) -> Option<&str> {
	text
		.strip_prefix('"')?
		.strip_suffix('"')
		.filter(|inner| !inner.contains(['"', '\\']))
}

/// The string value of the constant `name` as `file` sees it: its own file's
/// declaration, else the one declaration in the scanned source.
fn constant(consts: &[Const], file: &str, name: &str) -> Option<String> {
	let own: Vec<&Const> = consts
		.iter()
		.filter(|item| item.file == file && item.name == name)
		.collect();
	let named: Vec<&Const> = if own.is_empty() {
		consts.iter().filter(|item| item.name == name).collect()
	} else {
		own
	};
	let mut values: Vec<&str> = named
		.iter()
		.filter_map(|item| literal(&item.value))
		.collect();
	values.sort_unstable();
	values.dedup();
	match values.as_slice() {
		[only] => Some((*only).to_owned()),
		_ => None,
	}
}

/// Strips the wrappers that keep a label or tag the same: `Some`, the `Str`
/// constructors, `String::from`, `&` and `.clone()`.
fn peel(expr: &str) -> &str {
	let mut expr = expr.trim();
	loop {
		let inner = ["Some", "Str::new_static", "Str::new", "Str::from", "String::from"]
			.into_iter()
			.find_map(|name| call_inside(expr, name))
			.or_else(|| expr.strip_suffix(".clone()"))
			.or_else(|| expr.strip_prefix('&'));
		match inner {
			Some(inner) => expr = inner.trim(),
			None => return expr,
		}
	}
}

/// The argument of `name(...)` when the call's parentheses close at the end.
fn call_inside<'a>(expr: &'a str, name: &str) -> Option<&'a str> {
	let inner = expr
		.strip_prefix(name)?
		.strip_prefix('(')?
		.strip_suffix(')')?;
	let mut depth = 0_usize;
	for byte in inner.bytes() {
		match byte {
			b'(' => depth += 1,
			b')' if depth == 0 => return None,
			b')' => depth -= 1,
			_ => {},
		}
	}
	(depth == 0).then_some(inner)
}

/// What a label or tag argument is: nothing, a string literal, a name, or a
/// value built at run time.
enum Shape<'a> {
	Absent,
	Literal(&'a str),
	Named(&'a str),
	Built,
}

fn shape(expr: &str) -> Shape<'_> {
	let inner = peel(expr);
	if inner.is_empty() || inner == "None" {
		Shape::Absent
	} else if let Some(text) = literal(inner) {
		Shape::Literal(text)
	} else if inner
		.chars()
		.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.')
	{
		Shape::Named(inner)
	} else {
		Shape::Built
	}
}

fn is_constant(name: &str) -> bool {
	name
		.chars()
		.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

/// The problem with a literal that its closed table does not hold, if any.
fn rule(site: Site, text: &str) -> Option<String> {
	match site {
		Site::Label if !KNOWN_LABELS.contains(&text) => {
			Some(format!("`{text}` is not in KNOWN_LABELS, so it has no anonymizer rule"))
		},
		Site::Tag if !KNOWN_TAGS.contains(&text) => {
			Some(format!("`{text}` is not in KNOWN_TAGS, so it has no anonymizer rule"))
		},
		_ => None,
	}
}

/// One construct that puts a label or a tag in the session tree, and its value
/// when the scan can read it.
struct Found {
	site:  Site,
	value: Option<String>,
}

/// Finds every construct that builds a label or a tag in `files` (each a path
/// under `src` and its text). Returns the constructs and one problem for each
/// that no anonymizer rule covers.
fn scan(files: &[(String, String)]) -> (Vec<Found>, Vec<String>) {
	let files: Vec<(String, String)> = files
		.iter()
		.map(|(file, text)| (file.clone(), production(text)))
		.collect();
	let consts = constants(&files);
	let mut found = Vec::new();
	let mut problems = Vec::new();
	let mut passed = [false; PASSED_ON.len()];
	for (file, text) in &files {
		let file = file.as_str();
		for form in FORMS {
			for hit in hits(text, form.context, form.selector) {
				let expr = hit
					.bind("V")
					.map_or_else(|| hit.text.clone(), str::to_owned);
				let (value, problem) = match shape(&expr) {
					Shape::Absent => continue,
					Shape::Literal(literal_text) => {
						(Some(literal_text.to_owned()), rule(form.site, literal_text))
					},
					Shape::Named(name) if is_constant(name) => match constant(&consts, file, name) {
						Some(value) => {
							let problem = rule(form.site, &value);
							(Some(value), problem)
						},
						None => (
							None,
							Some(format!(
								"constant `{name}` has no single string value in the scanned source"
							)),
						),
					},
					Shape::Named(name) => {
						match PASSED_ON
							.iter()
							.position(|(from, origin, _)| *from == file && *origin == name)
						{
							Some(index) => {
								passed[index] = true;
								(None, None)
							},
							None => (
								None,
								Some(format!(
									"passes `{name}` on, and PASSED_ON does not list where it is built"
								)),
							),
						}
					},
					Shape::Built => {
						(None, Some("built at run time, so no closed table can hold it".to_owned()))
					},
				};
				if let Some(problem) = problem {
					problems.push(format!("{file}:{}: {:?} `{expr}`: {problem}", hit.line, form.site));
				}
				found.push(Found { site: form.site, value });
			}
		}
	}
	for (index, (origin_file, origin, _)) in PASSED_ON.iter().enumerate() {
		let scanned = files.iter().any(|(name, _)| name.as_str() == *origin_file);
		if scanned && !passed[index] {
			problems
				.push(format!("{origin_file}: `{origin}` is in PASSED_ON but matches no construct"));
		}
	}
	(found, problems)
}

/// Every `.rs` file under `crates/session/src`, as its path under `src` and its
/// text.
fn source_files() -> Vec<(String, String)> {
	let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
	let mut paths = Vec::new();
	rust_files(&src, &mut paths);
	paths.sort();
	paths
		.into_iter()
		.map(|path| {
			let name = path
				.strip_prefix(&src)
				.expect("a file under src")
				.to_string_lossy()
				.replace('\\', "/");
			(name, fs::read_to_string(&path).expect("read source file"))
		})
		.collect()
}

#[test]
fn label_scan_skips_only_test_modules() {
	let text = "fn a() { Txn { label: Some(Str::new_static(\"live.one\")), ops } \
	            }\n#[cfg(test)]\nmod tests { fn t() { Txn { label: \
	            Some(Str::new_static(\"test.only\")) }; } }\nfn b() { Txn { label: \
	            Some(Str::new_static(\"live.two\")), ops } }";
	let (found, _) = scan(&[("fixture.rs".to_owned(), text.to_owned())]);
	let values: Vec<Option<&str>> = found.iter().map(|site| site.value.as_deref()).collect();
	assert_eq!(values, [Some("live.one"), Some("live.two")]);
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
	for item in fs::read_dir(dir).expect("read source directory") {
		let path = item.expect("source directory entry").path();
		if path.is_dir() {
			rust_files(&path, out);
		} else if path.extension().is_some_and(|extension| extension == "rs") {
			out.push(path);
		}
	}
}

#[test]
fn custom_tags_are_kept_only_from_known_tags() {
	let tagged = |tag: &str| ops(&json!([["ins", 1, null, { "tag": tag }]]));
	for kept in ["tool:session-exit", "tool:checkpoint", "tool:todo"] {
		assert_eq!(tagged(kept), json!([["ins", 1, null, { "tag": kept }]]), "{kept}");
	}
	assert_eq!(tagged("tool:secret-widget"), json!([["ins", 1, null, { "tag": OPAQUE }]]));
	assert_eq!(tagged("todo"), json!([["ins", 1, null, { "tag": "todo" }]]));
}

#[test]
fn label_and_tag_scan_reads_constants_and_flags_the_rest() {
	let text = "const KEPT: &str = \"session.switch\";\nconst SECRET: &str = \"secret.label\";\nfn \
	            a() -> Txn { Txn { cause, label: Some(Str::new_static(KEPT)), ops } }\nfn b() -> \
	            Txn { Txn { cause, label: Some(Str::new_static(SECRET)), ops } }\nfn c(n: u8) -> \
	            Txn { Txn { cause, label: Some(Str::new(format!(\"step {n}\"))), ops } }\nfn d() \
	            -> Tag { Tag::Custom(Str::new_static(\"secret-tag\")) }\nfn e() -> Tag { \
	            Tag::Custom(Str::new_static(\"entry\")) }\n";
	let (found, problems) = scan(&[("fixture.rs".to_owned(), text.to_owned())]);
	let values: Vec<Option<&str>> = found.iter().map(|site| site.value.as_deref()).collect();
	assert_eq!(values, [
		Some("session.switch"),
		Some("secret.label"),
		None,
		Some("secret-tag"),
		Some("entry")
	]);
	assert_eq!(problems.len(), 3, "{problems:#?}");
	assert!(
		problems
			.iter()
			.any(|problem| problem.contains("secret.label")),
		"{problems:#?}"
	);
	assert!(
		problems
			.iter()
			.any(|problem| problem.contains("built at run time")),
		"{problems:#?}"
	);
	assert!(
		problems
			.iter()
			.any(|problem| problem.contains("secret-tag")),
		"{problems:#?}"
	);
}

/// Label and tag sites in `crates/session/src` at this commit. A new site needs
/// a rule, and these counts change with it.
const SITE_COUNTS: (usize, usize) = (16, 16);

#[test]
fn every_label_and_tag_built_in_session_source_has_a_rule() {
	let (found, problems) = scan(&source_files());
	let labels = found.iter().filter(|site| site.site == Site::Label).count();
	let tags = found.iter().filter(|site| site.site == Site::Tag).count();
	assert!(problems.is_empty(), "constructs with no anonymizer rule: {problems:#?}");
	assert_eq!(
		(labels, tags),
		SITE_COUNTS,
		"a label or tag site was added or removed: give it a rule and update SITE_COUNTS"
	);
}

#[test]
fn labels_are_kept_only_from_the_table() {
	let mut anonymizer = anonymizer();
	let mut export = anonymizer.export();
	let data = r#"{"ops":[]}"#;
	let known = export.entry(&entry(Kind::known(KindName::Patch), Some("file.mention"), data));
	let other = export.entry(&entry(Kind::known(KindName::Patch), Some("CANARY-LABEL"), data));
	let none = export.entry(&entry(Kind::known(KindName::Patch), None, data));
	assert_eq!(known["label"], "file.mention");
	// Table indices 1 and 2 are the entry ids of the first entry.
	assert_eq!(other["label"], "label_3");
	assert_eq!(none["label"], Value::Null);
}

#[test]
fn unknown_kind_is_opaque_whole() {
	for (kind, expected) in [
		(Kind::new("ext.secret", 1).expect("valid kind"), "kind_1@1"),
		(Kind::new("patch", 2).expect("valid kind"), "kind_1@2"),
	] {
		let out = anonymizer()
			.export()
			.entry(&entry(kind, None, r#"{"text":"CANARY"}"#));
		assert_eq!(out["kind"], expected);
		assert_eq!(out["data"], OPAQUE);
	}
}

#[test]
fn unknown_tag_is_opaque() {
	assert_eq!(
		ops(&json!([["ins", 1, null, { "tag": "secret-widget" }]])),
		json!([["ins", 1, null, { "tag": OPAQUE }]])
	);
}

#[test]
fn unknown_prop_and_custom_key_are_opaque() {
	assert_eq!(
		ops(&json!([["set", 1, "custom:secret", "x"], ["set", 1, "not-a-prop", 5]])),
		json!([["set", 1, "key_1", OPAQUE], ["set", 1, "key_2", OPAQUE]])
	);
}

#[test]
fn unknown_payloads_and_fields_are_opaque() {
	assert_eq!(
		ops(&json!([["set", 1, "data", { "unknown": "CANARY" }]])),
		json!([["set", 1, "data", OPAQUE]])
	);
	assert_eq!(
		anonymized(KindName::MsgAssistantEnd, &json!({ "stop_reason": "x", "extra": "CANARY" })),
		json!({ "stop_reason": "id_1", "key_2": OPAQUE })
	);
	assert_eq!(anonymized(KindName::Patch, &json!({ "ops": [["bogus"]] }))["ops"], OPAQUE);
	let out = anonymizer()
		.export()
		.entry(&entry(Kind::known(KindName::MsgUser), None, "not json"));
	assert_eq!(out["data"], OPAQUE);
}

#[test]
fn mock_paths_keep_structure_only() {
	for (path, expected) in [
		("local://notes/todo.md", "local://seg_1/seg_2.md"),
		(r"C:\Users\alice\a.txt", r"C:\seg_1\seg_2\seg_3.txt"),
		("~/../src/lib.rs:10-20", "~/../seg_1/seg_2.rs:10-20"),
		(".env", "seg_1"),
		("/tmp/report.alice", "/seg_1/seg_2"),
		("notes/archive.tar.gz", "seg_1/seg_2.gz"),
	] {
		assert_eq!(anonymized(KindName::Journal, &json!({ "cwd": path }))["cwd"], expected, "{path}");
	}
}

#[test]
fn one_token_table_spans_entries() {
	let entries = [
		known(KindName::Journal, &json!({ "cwd": "/Users/alice/work" })),
		known(KindName::Patch, &json!({ "ops": [["set", 1, "path", "/Users/alice/work/x.rs"]] })),
	];
	let mut anonymizer = anonymizer();
	let mut export = anonymizer.export();
	let first = export.entry(&entries[0]);
	let second = export.entry(&entries[1]);
	assert_eq!(first["data"]["cwd"], "/seg_1/seg_2/seg_3");
	// Table indices 4 and 5 are the entry ids, which both entries share.
	assert_eq!(first["id"], "id_4");
	assert_eq!(first["by"], "id_5");
	assert_eq!(second["id"], "id_4");
	assert_eq!(second["data"]["ops"][0][3], "/seg_1/seg_2/seg_3/seg_6.rs");
}

#[test]
fn canary_set_does_not_survive() {
	let path = "/Users/alice/work/payroll/secret.rs";
	let blob = hex("ab");
	let file_body = format!("<file path=\"{path}\">\nCANARY-FILE-BODY\n</file>");
	let entries = [
		known(
			KindName::Journal,
			&json!({ "version": 1, "cwd": "/Users/alice/work/payroll", "created": "2026-12-03T10:00:00Z" }),
		),
		entry(
			Kind::known(KindName::MsgUser),
			Some("CANARY-LABEL"),
			&json!({
				"text": "CANARY-USER-TEXT",
				"attachments": [{ "h": blob, "n": 5, "mime": "image/png" }],
			})
			.to_string(),
		),
		known(
			KindName::ToolCall,
			&json!({ "name": "read", "rev": 1, "call_id": "c1", "i": "read the payroll", "args": { "path": path } }),
		),
		known(
			KindName::ToolCall,
			&json!({ "name": "bash", "rev": 1, "call_id": "c2", "args": { "command": format!("cat {path}") } }),
		),
		known(
			KindName::ToolResult,
			&json!({ "outcome": { "content": "CANARY-TOOL-OUTPUT", "path": path, "status": "ok" } }),
		),
		known(
			KindName::Stream,
			&json!({ "sid": 1, "op": "append", "node": 4, "prop": "text", "text": "CANARY-STREAM" }),
		),
		entry(
			Kind::known(KindName::Patch),
			Some("file.mention"),
			&json!({ "ops": [["ins", 1, null, {
				"tag": "user",
				"props": [
					["file_mention", true],
					["data", { "files": [{
						"path": path,
						"content": "CANARY-FILE-BODY",
						"state": "lines",
						"line_count": 1,
					}] }],
				],
				"content": file_body,
			}]] })
			.to_string(),
		),
		known(
			KindName::Patch,
			&json!({ "ops": [["ins", 1, null, {
				"tag": "notice",
				"props": [["data", {
					"direction": "incoming",
					"from": "alice",
					"body": "CANARY-IRC",
					"timestamp_ms": 5,
				}]],
			}]] }),
		),
		known(
			KindName::Patch,
			&json!({ "ops": [
				["set", 2, "CANARY-CUSTOM-KEY", "CANARY-CUSTOM-VALUE"],
				["set", 2, "data", { "unknown": "CANARY-PAYLOAD" }],
			] }),
		),
		known(
			KindName::Compaction,
			&json!({ "summary": { "h": blob, "n": 9 }, "boundary": ID, "warning": "CANARY-COMPACTION" }),
		),
	];
	let output = anonymizer().journal(&entries);
	assert_eq!(output.lines().count(), entries.len());
	for line in output.lines() {
		serde_json::from_str::<Value>(line).expect("every output line is JSON");
	}
	for canary in [
		"CANARY",
		"alice",
		"Users",
		"work",
		"payroll",
		"secret",
		"2026-12-03",
		"timestamp_ms",
		ID,
		BY,
		blob.as_str(),
	] {
		assert!(!output.contains(canary), "{canary} survived:\n{output}");
	}
}

#[test]
fn identifier_shaped_paths_are_tokenized() {
	let out = anonymized(
		KindName::MsgAssistantStart,
		&json!({ "model": "anthropic/claude-opus-4", "provider": "Users/alice/work/payroll/secret", "route": "/Users/alice/x" }),
	);
	assert_eq!(out["model"], "anthropic/claude-opus-4");
	assert_eq!(out["provider"], "id_1");
	assert_eq!(out["route"], "id_2");
	let text = out.to_string();
	assert!(!text.contains("alice") && !text.contains("payroll"), "{text}");
}

/// Review finding 1: a value with the identifier shape is kept only from a
/// closed table.
#[test]
fn identifier_shaped_personal_values_are_tokenized() {
	assert_eq!(
		anonymized(
			KindName::MsgAssistantStart,
			&json!({ "model": "alice@example.com", "provider": "alice-mbp.local", "route": "anthropic/claude-opus-4" }),
		),
		json!({ "model": "id_1", "provider": "id_2", "route": "anthropic/claude-opus-4" })
	);
	assert_eq!(
		anonymized(KindName::MsgAssistantEnd, &json!({ "stop_reason": "\u{430}lice" }))
			["stop_reason"],
		"id_1"
	);
	let call = anonymized(
		KindName::ToolCall,
		&json!({ "name": "bash", "rev": 1, "call_id": "sk-live-0123456789abcdef" }),
	);
	assert_eq!(call["call_id"], "id_1");
	assert_eq!(
		anonymized(
			KindName::TurnReceipt,
			&json!({ "identity": { "role": "primary", "provider": "C:/secret", "model": "eyJhbGciOiJub25lIn0.e30.deadbeef" } }),
		)["identity"],
		json!({ "role": "primary", "provider": "id_1", "model": "id_2" })
	);
	assert_eq!(
		ops(&json!([
			["set", 1, prop(PropId::Status), "alice/secret"],
			["set", 1, prop(PropId::Kind), "deadbeefdeadbeefdeadbeefdeadbeef"],
			["set", 1, prop(PropId::Mime), "alice/secret"],
		])),
		json!([["set", 1, prop(PropId::Status), "id_1"], ["set", 1, prop(PropId::Kind), "id_2"], [
			"set",
			1,
			prop(PropId::Mime),
			"id_1"
		],])
	);
}

/// Review finding 3: a status key keeps only a known status or signal name.
#[test]
fn tool_status_keeps_only_known_names() {
	assert_eq!(
		anonymized(
			KindName::ToolUpdate,
			&json!({ "status": "alice@example.com", "signal": "SIGKILL", "exit_code": 137, "code": "ENOENT alice" }),
		),
		json!({ "status": "id_1", "signal": "SIGKILL", "exit_code": 137, "code": "id_2" })
	);
	assert_eq!(
		anonymized(
			KindName::ToolResult,
			&json!({ "outcome": { "status": "failed", "exit": "TERM" } })
		),
		json!({ "outcome": { "status": "failed", "exit": "TERM" } })
	);
}

/// Review finding 5: absolute times are dropped and numbers keep two
/// significant digits, except structural integers.
#[test]
fn times_are_dropped_and_counts_keep_two_digits() {
	assert_eq!(
		anonymized(
			KindName::TurnReceipt,
			&json!({ "tokens_in": 123_456, "cost_nano_usd": 99, "duration_ms": 1_764_756_000_123_u64 }),
		),
		json!({ "tokens_in": 120_000, "cost_nano_usd": 99, "duration_ms": 1_700_000_000_000_u64 })
	);
	assert_eq!(
		anonymized(KindName::Journal, &json!({ "version": 1, "created": "2026-12-03T10:00:00Z" })),
		json!({ "version": 1 })
	);
	assert_eq!(
		ops(&json!([
			["set", 1, prop(PropId::Data), {
				"direction": "incoming",
				"body": "x",
				"timestamp_ms": 1_764_756_000_123_u64,
			}],
			["set", 2, prop(PropId::Until), 1_764_756_000_123_u64],
			["set", 3, prop(PropId::Turn), 12_345],
		])),
		json!([
			["set", 1, prop(PropId::Data), { "direction": "incoming", "body": short_marker(1) }],
			["set", 2, prop(PropId::Until), OPAQUE],
			["set", 3, prop(PropId::Turn), 12_345],
		])
	);
}

/// Review finding 7: a marker gives a size class, not the exact length.
#[test]
fn text_markers_give_only_a_size_class() {
	for (text, expected) in [
		("pw", "[redacted #1: up to 16 chars, up to 1 lines]"),
		("hunter2-hunter2!", "[redacted #1: up to 16 chars, up to 1 lines]"),
		("a longer secret\nwith two lines", "[redacted #1: up to 32 chars, up to 2 lines]"),
	] {
		assert_eq!(
			anonymized(KindName::MsgUser, &json!({ "text": text }))["text"],
			expected,
			"{text}"
		);
	}
}

#[test]
fn review_note_says_rule_based() {
	assert!(REVIEW_NOTE.contains("rule-based, not a guarantee"));
}

/// Second review, finding (a): tokens are per export. Inside one export the
/// same secret gets one token; across two exports of one anonymizer the same
/// secret never gets the same token.
#[test]
fn each_export_has_its_own_token_table() {
	let user = |author: &str| known(KindName::MsgUser, &json!({ "author": author }));
	let author = |out: &str, line: usize| -> String {
		let entry: Value = serde_json::from_str(out.lines().nth(line).expect("one line per entry"))
			.expect("JSON line");
		entry["data"]["author"]
			.as_str()
			.expect("token string")
			.to_owned()
	};
	let mut anonymizer = anonymizer();
	let first = anonymizer.journal(&[user("bob@example.com"), user("alice@example.com")]);
	let second = anonymizer.journal(&[user("alice@example.com")]);
	let same = anonymizer.journal(&[user("alice@example.com"), user("alice@example.com")]);
	assert_ne!(author(&first, 0), author(&first, 1), "two secrets, two tokens");
	assert_eq!(author(&same, 0), author(&same, 1), "one export: one token per secret");
	assert_ne!(author(&first, 1), author(&second, 0), "alice in two exports");
	assert_ne!(author(&first, 1), author(&same, 0), "alice in two exports");
	assert_ne!(author(&second, 0), author(&same, 0), "alice in two exports");
	for out in [&first, &second, &same] {
		assert!(!out.contains("alice") && !out.contains("bob"), "{out}");
	}
}

/// Second review, finding (b): a caller-supplied built-in name is kept only
/// when it has the name shape `^[a-z0-9][a-z0-9_.-]*(/[a-z0-9][a-z0-9_.-]*)?$`
/// and at most 64 bytes; any other value, such as an email or a path, is
/// tokenized.
#[test]
fn builtin_names_outside_the_name_shape_are_tokenized() {
	let kept = |name: &str| -> bool {
		let out = Anonymizer::new([name])
			.journal(&[known(KindName::ToolCall, &json!({ "name": name, "rev": 1 }))]);
		let entry: Value = serde_json::from_str(out.trim_end()).expect("one JSON line");
		entry["data"]["name"] == name
	};
	let longest = "a".repeat(64);
	for name in ["bash", "claude-opus-4", "gpt-4.1", "web_search", "0x", longest.as_str()] {
		assert!(kept(name), "{name} has the name shape");
	}
	let too_long = "a".repeat(65);
	for name in [
		"alice@example.com",
		"/Users/alice/x",
		r"C:\secret",
		"Alice",
		"-flag",
		".hidden",
		"has space",
		"\u{430}lice",
		"",
		too_long.as_str(),
	] {
		assert!(!kept(name), "{name} is outside the name shape");
	}
}

/// Owner decision 2026-12-03: a supplied route name written `provider/model`
/// is kept in clear, up to the same 64-byte limit.
#[test]
fn provider_model_route_names_are_kept() {
	let route = "anthropic/claude-opus-4";
	let longest = format!("{}/{}", "a".repeat(31), "b".repeat(32));
	for name in [route, "openai/gpt-4.1", "x/y", longest.as_str()] {
		let out = Anonymizer::new([name]).journal(&[known(
			KindName::MsgAssistantStart,
			&json!({ "model": name, "provider": "anthropic", "route": name }),
		)]);
		let entry: Value = serde_json::from_str(out.trim_end()).expect("one JSON line");
		assert_eq!(entry["data"]["route"], name, "{name}");
		assert_eq!(entry["data"]["model"], name, "{name}");
	}
}

/// A supplied name with a space, a second slash, an empty side or any other
/// punctuation is still tokenized.
#[test]
fn names_with_spaces_or_other_punctuation_are_tokenized() {
	let too_long = format!("{}/{}", "a".repeat(32), "b".repeat(32));
	for name in [
		"anthropic/claude opus",
		"anthropic /claude",
		"a//b",
		"a/b/c",
		"/claude",
		"anthropic/",
		"anthropic/-claude",
		"anthropic/.claude",
		"Anthropic/claude",
		"anthropic:claude",
		"anthropic+claude",
		"anthropic@claude",
		r"anthropic\claude",
		"anthropic/claude?x",
		"anthropic/claude#x",
		"anthropic,claude",
		too_long.as_str(),
	] {
		let out = Anonymizer::new([name])
			.journal(&[known(KindName::MsgAssistantStart, &json!({ "route": name }))]);
		let entry: Value = serde_json::from_str(out.trim_end()).expect("one JSON line");
		let token = entry["data"]["route"].as_str().expect("token string");
		assert!(token.starts_with("id_"), "{name:?} must be tokenized, got {token}");
	}
}

/// Second review, finding (c): a structural integer that looks like an
/// epoch time (at least `1_000_000_000`) keeps two significant digits like
/// other numbers.
#[test]
fn epoch_sized_structural_integers_keep_two_digits() {
	const EPOCH: u64 = 1_764_756_000;
	const ROUNDED: u64 = 1_700_000_000;
	for id in [
		PropId::Turn,
		PropId::Revision,
		PropId::Exit,
		PropId::Usage,
		PropId::Rev,
		PropId::Sid,
		PropId::Order,
	] {
		assert_eq!(
			ops(&json!([["set", 1, prop(id), 999_999_999], ["set", 2, prop(id), EPOCH]])),
			json!([["set", 1, prop(id), 999_999_999], ["set", 2, prop(id), ROUNDED]]),
			"{id}"
		);
	}
	assert_eq!(
		ops(&json!([["set", 1, prop(PropId::Turn), 1_764_756_000_123_u64], [
			"set",
			2,
			prop(PropId::Exit),
			-1_764_756_000_i64
		],])),
		json!([["set", 1, prop(PropId::Turn), 1_700_000_000_000_u64], [
			"set",
			2,
			prop(PropId::Exit),
			-1_700_000_000_i64
		],])
	);
	assert_eq!(
		anonymized(KindName::ToolUpdate, &json!({ "exit_code": EPOCH, "code": 137 })),
		json!({ "exit_code": ROUNDED, "code": 137 })
	);
	assert_eq!(
		anonymized(KindName::ToolCall, &json!({ "name": "bash", "rev": EPOCH })),
		json!({ "name": "bash", "rev": ROUNDED })
	);
	assert_eq!(
		anonymized(KindName::Journal, &json!({ "version": EPOCH })),
		json!({ "version": ROUNDED })
	);
	let kind = Kind::new("ext.secret", 1_764_756_000).expect("valid kind");
	let out = anonymizer().journal(&[entry(kind, None, "{}")]);
	let line: Value = serde_json::from_str(out.trim_end()).expect("one JSON line");
	assert_eq!(line["kind"], "kind_1@1700000000");
}

/// The keys of a tool result or update that hold an exit status.
const STATUS_KEYS: [&str; 6] = ["code", "exit", "exitCode", "exit_code", "signal", "status"];

fn status_update(key: &str, value: &Value) -> Value {
	let mut map = serde_json::Map::new();
	map.insert(key.to_owned(), value.clone());
	Value::Object(map)
}

/// A number under a status key is kept exactly only when it is a
/// conventional exit status or signal number, `0..=255` (an exit status is
/// one byte, and `128 + signal` stays inside it). Any other number keeps two
/// significant digits like a count, so an arbitrary `code` is not a side
/// channel.
#[test]
fn tool_status_numbers_keep_only_conventional_codes() {
	for key in STATUS_KEYS {
		for code in [0_u64, 1, 2, 9, 15, 64, 99, 100, 126, 127, 128, 130, 137, 143, 255] {
			let input = status_update(key, &json!(code));
			assert_eq!(anonymized(KindName::ToolUpdate, &input), input, "{key}={code}");
		}
		for (given, kept) in [
			(json!(256), json!(250)),
			(json!(1000), json!(1000)),
			(json!(65_535), json!(65_000)),
			(json!(482_913), json!(480_000)),
			(json!(4_294_967_295_u64), json!(4_200_000_000_u64)),
			(json!(-137), json!(-130)),
			(json!(-482_913), json!(-480_000)),
			(json!(i64::from(i32::MIN)), json!(-2_100_000_000_i64)),
			(json!(0.123_456_789_123_f64), json!(0.12)),
			(json!(137.0), json!(140.0)),
			(json!(12_345_678_912.5), json!(12_000_000_000.0)),
		] {
			assert_eq!(
				anonymized(KindName::ToolUpdate, &status_update(key, &given)),
				status_update(key, &kept),
				"{key}={given}"
			);
		}
		// A small negative number is a signal reported as `-N`; two digits keep it.
		for code in [-1, -9, -15] {
			let input = status_update(key, &json!(code));
			assert_eq!(anonymized(KindName::ToolUpdate, &input), input, "{key}={code}");
		}
	}
}

/// A status number nested in a result, and a number under an unlisted key,
/// follow the same rules: the unlisted key is tokenized and its number
/// keeps two digits.
#[test]
fn tool_status_numbers_hold_inside_nested_results() {
	assert_eq!(
		anonymized(
			KindName::ToolUpdate,
			&json!({ "code": 482_913, "fraction": 0.123_456_789_123_f64 })
		),
		json!({ "code": 480_000, "key_1": 0.12 })
	);
	assert_eq!(
		anonymized(
			KindName::ToolResult,
			&json!({ "outcome": { "exit_code": 126, "signal": 15, "status": 482_913 } })
		),
		json!({ "outcome": { "exit_code": 126, "signal": 15, "status": 480_000 } })
	);
}
