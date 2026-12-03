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
const BUILTIN: &[&str] = &["bash", "read"];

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
	anonymizer().entry(&known(kind, data))["data"].clone()
}

fn ops(ops: &Value) -> Value {
	anonymized(KindName::Patch, &json!({ "ops": ops }))["ops"].clone()
}

fn hex(byte: &str) -> String {
	byte.repeat(32)
}

#[test]
fn envelope_keeps_ids_and_known_kind() {
	let out = anonymizer().entry(&entry(
		Kind::known(KindName::Journal),
		Some("session.switch"),
		r#"{"version":1}"#,
	));
	assert_eq!(
		out,
		json!({
			"id": ID,
			"kind": "journal@1",
			"by": BY,
			"prior": null,
			"label": "session.switch",
			"data": { "version": 1 },
		})
	);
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
				"created": "2026-12-03T10:00:00Z",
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
				"text": "[redacted #1: 11 chars, 2 lines]",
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
				"text": "[redacted #1: 5 chars, 1 lines]",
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
				"call_id": "call_1",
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
				"tokens_in": 10,
				"tokens_out": 20,
				"cost_nano_usd": 30,
				"identity": { "role": "primary", "provider": "anthropic", "model": "claude" },
				"recoveries": [
					{ "attempt": 1, "kind": "json_repair", "rule": "r1", "input_bytes": 5, "steps": 2 }
				],
			}),
			json!({
				"tokens_in": 10,
				"tokens_out": 20,
				"cost_nano_usd": 30,
				"identity": { "role": "primary", "provider": "anthropic", "model": "claude" },
				"recoveries": [
					{ "attempt": 1, "kind": "json_repair", "rule": "r1", "input_bytes": 5, "steps": 2 }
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
							["text", "[redacted #1: 5 chars, 1 lines]"],
							["key_2", OPAQUE],
						],
						"content": "[redacted #3: 4 chars, 1 lines]",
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
				"method": "llm",
				"tokens_before": 1000,
				"tokens_after": 100,
				"warning": "careful now",
				"frames": [{ "h": hex("12"), "n": 3, "mime": "image/png" }],
			}),
			json!({
				"summary": { "n": 100 },
				"boundary": ID,
				"method": "llm",
				"tokens_before": 1000,
				"tokens_after": 100,
				"warning": "[redacted #1: 11 chars, 1 lines]",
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

/// What a `set` of `"alice"` and of `7` becomes under each property rule.
#[derive(Clone, Copy, Debug)]
enum Expect {
	/// Identifier rule: both kept.
	Keep,
	/// Tokenized string, number kept.
	Token,
	/// Text marker, number kept.
	Text,
	/// Mock path, number kept.
	Path,
	/// The string has the wrong shape for the rule, number kept.
	Shape,
	/// Both opaque.
	Opaque,
}

const PROP_GOLDEN: &[(PropId, Expect)] = &[
	(PropId::Id, Expect::Keep),
	(PropId::Status, Expect::Keep),
	(PropId::Rev, Expect::Keep),
	(PropId::I, Expect::Opaque),
	(PropId::Severity, Expect::Keep),
	(PropId::Model, Expect::Keep),
	(PropId::Provider, Expect::Keep),
	(PropId::Route, Expect::Keep),
	(PropId::StopReason, Expect::Keep),
	(PropId::Text, Expect::Text),
	(PropId::Thinking, Expect::Text),
	(PropId::Name, Expect::Token),
	(PropId::Kind, Expect::Keep),
	(PropId::Engaged, Expect::Keep),
	(PropId::Sid, Expect::Keep),
	(PropId::Path, Expect::Path),
	(PropId::Lines, Expect::Keep),
	(PropId::Cause, Expect::Keep),
	(PropId::Args, Expect::Opaque),
	(PropId::Outcome, Expect::Opaque),
	(PropId::Fault, Expect::Opaque),
	(PropId::Data, Expect::Shape),
	(PropId::CallId, Expect::Keep),
	(PropId::TokensIn, Expect::Keep),
	(PropId::TokensOut, Expect::Keep),
	(PropId::CostNanoUsd, Expect::Keep),
	(PropId::CacheRead, Expect::Keep),
	(PropId::CacheWrite, Expect::Keep),
	(PropId::TtftMs, Expect::Keep),
	(PropId::DurationMs, Expect::Keep),
	(PropId::PremiumRequests, Expect::Keep),
	(PropId::Boundary, Expect::Keep),
	(PropId::Summary, Expect::Text),
	(PropId::Method, Expect::Keep),
	(PropId::TokensBefore, Expect::Keep),
	(PropId::TokensAfter, Expect::Keep),
	(PropId::Frames, Expect::Shape),
	(PropId::FrameCount, Expect::Keep),
	(PropId::Warning, Expect::Text),
	(PropId::Author, Expect::Token),
	(PropId::Synthetic, Expect::Keep),
	(PropId::Turn, Expect::Keep),
	(PropId::Order, Expect::Keep),
	(PropId::Revision, Expect::Keep),
	(PropId::Detail, Expect::Text),
	(PropId::Live, Expect::Keep),
	(PropId::Bytes, Expect::Keep),
	(PropId::Exit, Expect::Keep),
	(PropId::Signal, Expect::Keep),
	(PropId::Op, Expect::Keep),
	(PropId::Until, Expect::Keep),
	(PropId::Selector, Expect::Text),
	(PropId::Value, Expect::Opaque),
	(PropId::Label, Expect::Text),
	(PropId::Usage, Expect::Keep),
	(PropId::Mime, Expect::Keep),
	(PropId::Blob, Expect::Opaque),
	(PropId::Truncated, Expect::Keep),
	(PropId::Recovery, Expect::Keep),
	(PropId::Continuation, Expect::Keep),
	(PropId::Omitted, Expect::Keep),
	(PropId::Unit, Expect::Keep),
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
			Expect::Keep => json!("alice"),
			Expect::Token => json!("id_1"),
			Expect::Text => json!("[redacted #1: 5 chars, 1 lines]"),
			Expect::Path => json!("seg_1"),
			Expect::Shape | Expect::Opaque => json!(OPAQUE),
		};
		let number = if matches!(expect, Expect::Opaque) {
			json!(OPAQUE)
		} else {
			json!(7)
		};
		assert_eq!(
			ops(&json!([["set", 1, name, "alice"]])),
			json!([["set", 1, name, text]]),
			"string value of {prop}"
		);
		assert_eq!(
			ops(&json!([["set", 1, name, 7]])),
			json!([["set", 1, name, number]]),
			"number value of {prop}"
		);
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
				"content": "[redacted #3: 12 chars, 1 lines]",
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
	let data = r#"{"ops":[]}"#;
	let known = anonymizer.entry(&entry(Kind::known(KindName::Patch), Some("file.mention"), data));
	let other = anonymizer.entry(&entry(Kind::known(KindName::Patch), Some("CANARY-LABEL"), data));
	let none = anonymizer.entry(&entry(Kind::known(KindName::Patch), None, data));
	assert_eq!(known["label"], "file.mention");
	assert_eq!(other["label"], "label_1");
	assert_eq!(none["label"], Value::Null);
}

#[test]
fn unknown_kind_is_opaque_whole() {
	for (kind, expected) in [
		(Kind::new("ext.secret", 1).expect("valid kind"), "kind_1@1"),
		(Kind::new("patch", 2).expect("valid kind"), "kind_1@2"),
	] {
		let out = anonymizer().entry(&entry(kind, None, r#"{"text":"CANARY"}"#));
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
		json!({ "stop_reason": "x", "key_1": OPAQUE })
	);
	assert_eq!(anonymized(KindName::Patch, &json!({ "ops": [["bogus"]] }))["ops"], OPAQUE);
	let out = anonymizer().entry(&entry(Kind::known(KindName::MsgUser), None, "not json"));
	assert_eq!(out["data"], OPAQUE);
}

#[test]
fn mock_paths_keep_structure_only() {
	for (path, expected) in [
		("local://notes/todo.md", "local://seg_1/seg_2.md"),
		(r"C:\Users\alice\a.txt", r"C:\seg_1\seg_2\seg_3.txt"),
		("~/../src/lib.rs:10-20", "~/../seg_1/seg_2.rs:10-20"),
		(".env", "seg_1"),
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
	let first = anonymizer.entry(&entries[0]);
	let second = anonymizer.entry(&entries[1]);
	assert_eq!(first["data"]["cwd"], "/seg_1/seg_2/seg_3");
	assert_eq!(second["data"]["ops"][0][3], "/seg_1/seg_2/seg_3/seg_4.rs");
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
	for canary in ["CANARY", "alice", "Users", "work", "payroll", "secret", blob.as_str()] {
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

#[test]
fn review_note_says_rule_based() {
	assert!(REVIEW_NOTE.contains("rule-based, not a guarantee"));
}
