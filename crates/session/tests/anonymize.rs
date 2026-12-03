//! ADR 0057 A1: the journal anonymizer's rules, golden outputs and canaries.

use std::{
	fs,
	path::{Path, PathBuf},
};

use omp_core::Str;
use omp_dom::PropId;
use omp_journal::{Entry, Kind, KindName};
use omp_session::anonymize::{Anonymizer, KNOWN_LABELS, OPAQUE, REVIEW_NOTE};
use serde_json::{Value, json};

const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const BY: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
/// The built-in roster as the caller passes it: tool and model catalog
/// names. A route with a slash is not on it, because every supplied name
/// must have the name shape (ADR 0057 D3).
const BUILTIN: &[&str] = &["bash", "read", "anthropic", "claude", "claude-opus-4"];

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
	(PropId::Route, Expect::Token),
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

/// Returns every `label: Some(Str::new_static("..."))` literal outside test
/// modules.
fn label_literals(text: &str) -> Vec<String> {
	const NEEDLE: &str = "label: Some(Str::new_static(\"";
	let code = without_test_modules(text);
	let code = code.as_str();
	let mut out = Vec::new();
	let mut rest = code;
	while let Some(start) = rest.find(NEEDLE) {
		let after = &rest[start + NEEDLE.len()..];
		let Some(end) = after.find('"') else { break };
		out.push(after[..end].to_owned());
		rest = &after[end..];
	}
	out
}

/// Returns `text` with every `#[cfg(test)] mod ... { ... }` block removed, so
/// only production source feeds the label scan.
fn without_test_modules(text: &str) -> String {
	const MARKER: &str = "#[cfg(test)]";
	let mut out = String::new();
	let mut rest = text;
	while let Some(start) = rest.find(MARKER) {
		out.push_str(&rest[..start]);
		let after_marker = &rest[start + MARKER.len()..];
		let after = after_marker.trim_start();
		if !after.starts_with("mod ") {
			out.push_str(MARKER);
			rest = after_marker;
			continue;
		}
		let Some(open) = after.find('{') else { break };
		let mut depth = 0_usize;
		let mut end = after.len();
		for (index, byte) in after.bytes().enumerate().skip(open) {
			match byte {
				b'{' => depth += 1,
				b'}' => {
					depth -= 1;
					if depth == 0 {
						end = index + 1;
						break;
					}
				},
				_ => {},
			}
		}
		rest = &after[end..];
	}
	out.push_str(rest);
	out
}

#[test]
fn label_scan_skips_only_test_modules() {
	let text = "fn a() { Txn { label: Some(Str::new_static(\"live.one\")), ops } \
	            }\n#[cfg(test)]\nmod tests { fn t() { Txn { label: \
	            Some(Str::new_static(\"test.only\")) }; } }\nfn b() { Txn { label: \
	            Some(Str::new_static(\"live.two\")), ops } }";
	assert_eq!(label_literals(text), vec!["live.one".to_owned(), "live.two".to_owned()]);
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
fn every_label_literal_in_session_source_has_a_rule() {
	let mut files = Vec::new();
	rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
	let mut found = 0_usize;
	let mut missing = Vec::new();
	for file in files {
		let text = fs::read_to_string(&file).expect("read source file");
		for literal in label_literals(&text) {
			found += 1;
			if !KNOWN_LABELS.contains(&literal.as_str()) {
				missing.push(format!("{}: {literal}", file.display()));
			}
		}
	}
	assert!(found > 0, "the label scan found no literals; the needle is stale");
	assert!(missing.is_empty(), "labels without an anonymizer rule: {missing:?}");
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
	assert_eq!(out["model"], "id_1");
	assert_eq!(out["provider"], "id_2");
	assert_eq!(out["route"], "id_3");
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
		json!({ "model": "id_1", "provider": "id_2", "route": "id_3" })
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
/// when it has the name shape `^[a-z0-9][a-z0-9_.-]{0,63}$`; any other
/// value, such as an email or a path, is tokenized.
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
		"anthropic/claude-opus-4",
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
