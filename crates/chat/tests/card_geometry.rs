//! Compact and pulse card forms at three widths (ADR 0034, "Viewport
//! geometry"), and the live surface that paints them. The snapshots pin each
//! form's shape; the surface test pins that older finished cards contract to
//! them under row pressure and never drop a call (D9a).

use omp_chat::{
	BlockKind, LocalFacts, ModelBadge,
	cards::{CardRegistry, CardStatus, CardView},
	render_surface,
};

#[path = "../src/test_support.rs"]
mod test_support;
use omp_core::Str;
use omp_dom::{KnownTag, Node, PropId, Tag, Value as DomValue};
use omp_tui::{Charset, Size, Ui, UiContext, frame_text};
use serde_json::{Value, json};
use smallvec::SmallVec;

const WIDTHS: [u16; 3] = [28, 56, 96];

#[derive(Clone, Copy)]
enum Form {
	Compact,
	Pulse,
}

fn node(tag: KnownTag, content: &str) -> Node {
	Node {
		tag:     Tag::Known(tag),
		props:   Default::default(),
		kids:    Vec::new(),
		content: Some(Str::new(content)),
	}
}

/// A settled `<result>` carrying the journaled `CallOutcome::Ok` envelope.
fn settled(payload: &Value) -> Node {
	let mut result = node(KnownTag::Result, "");
	result.props.push((
		PropId::Outcome.into(),
		DomValue::Json(
			serde_json::value::to_raw_value(&json!({"kind": "ok", "value": payload}))
				.expect("outcome JSON"),
		),
	));
	result
}

fn section(path: &str, diff: &str) -> Value {
	json!({
		"path": path, "canonical_path": path, "op": "update", "move_dest": null,
		"old_revision": "r1", "new_revision": "r2", "applied_ops": [], "resolved_edits": [],
		"rebased": false, "before": [], "after": [], "header": null, "diff": diff,
		"preview": "", "first_changed_line": null, "block_resolutions": [], "warnings": [],
		"diagnostics": [], "diagnostics_complete": true
	})
}

/// One form of one card at every test width, each block headed by its width.
fn at_widths(registry: &CardRegistry, tool: &str, view: &CardView<'_>, form: Form) -> String {
	WIDTHS
		.iter()
		.map(|&width| {
			let ui = UiContext::default();
			let component = match form {
				Form::Compact => registry.render_compact(tool, view, &ui),
				Form::Pulse => registry.render_pulse(tool, view, &ui),
			};
			let rendered = Ui::from_root(component, width, ui);
			let rows = frame_text(rendered.frame())
				.lines()
				.map(|line| line.trim_end().to_owned())
				.collect::<Vec<_>>()
				.join("\n");
			format!("── width {width} ──\n{rows}")
		})
		.collect::<Vec<_>>()
		.join("\n")
}

/// A settled or live card view with no notices, usage or start instant, so the
/// rendered text does not depend on the clock.
const fn view<'a>(
	input: &'a Node,
	result: Option<&'a Node>,
	output: Option<&'a str>,
	status: CardStatus,
) -> CardView<'a> {
	CardView {
		input,
		result,
		diag: None,
		notices: SmallVec::new(),
		usage: None,
		status,
		output,
		started: None,
	}
}

#[test]
fn bash_compact_and_pulse_show_the_command_and_latest_output() {
	let registry = CardRegistry::standard();
	let input = node(KnownTag::Input, r#"{"command":"cargo test -p omp-chat"}"#);
	let output = "running 12 tests\ntest result: ok. 12 passed\nFinished in 3.1s";
	let view = view(&input, None, Some(output), CardStatus::Done);
	insta::assert_snapshot!("bash_compact", at_widths(&registry, "bash", &view, Form::Compact));
	insta::assert_snapshot!("bash_pulse", at_widths(&registry, "bash", &view, Form::Pulse));
}

#[test]
fn read_compact_and_pulse_show_the_target_and_newest_row() {
	let registry = CardRegistry::standard();
	let input = node(KnownTag::Input, r#"{"path":"crates/chat/src/cards/bash.rs"}"#);
	let result = settled(&json!({"parts": [{"kind": "text", "text": "1:alpha\n2:beta\n3:gamma"}]}));
	let view = view(&input, Some(&result), None, CardStatus::Done);
	insta::assert_snapshot!("read_compact", at_widths(&registry, "read", &view, Form::Compact));
	insta::assert_snapshot!("read_pulse", at_widths(&registry, "read", &view, Form::Pulse));
}

#[test]
fn read_title_separates_verb_and_target_like_the_full_card() {
	let registry = CardRegistry::standard();
	let input = node(KnownTag::Input, r#"{"path":"crates/chat/src/cards/bash.rs"}"#);
	let running = view(&input, None, None, CardStatus::InProgress);
	let running = at_widths(&registry, "read", &running, Form::Compact);
	assert!(running.contains("Read: crates/chat/src/cards/bash.rs"), "{running}");
	let result = settled(&json!({"parts": [{"kind": "text", "text": "1:alpha"}]}));
	let done = view(&input, Some(&result), None, CardStatus::Done);
	let done = at_widths(&registry, "read", &done, Form::Compact);
	assert!(done.contains("Read crates/chat/src/cards/bash.rs"), "{done}");
	assert!(!done.contains("Read:"), "{done}");
}

#[test]
fn edit_compact_and_pulse_show_the_path_and_last_changed_line() {
	let registry = CardRegistry::standard();
	let input = node(KnownTag::Input, r#"{"file_path":"src/chat.rs"}"#);
	let result = settled(
		&json!({"sections": [section("src/chat.rs", "@@ -1,2 +1,2 @@\n keep\n-alpha\n+ALPHA")]}),
	);
	let view = view(&input, Some(&result), None, CardStatus::Done);
	insta::assert_snapshot!("edit_compact", at_widths(&registry, "edit", &view, Form::Compact));
	insta::assert_snapshot!("edit_pulse", at_widths(&registry, "edit", &view, Form::Pulse));
}

#[test]
fn unknown_tool_compact_and_pulse_use_the_generic_card() {
	let registry = CardRegistry::standard();
	let input = node(KnownTag::Input, r#"{"query":"alpha beta"}"#);
	let view = view(&input, None, Some("step 1\nstep 2 done"), CardStatus::Done);
	insta::assert_snapshot!(
		"generic_compact",
		at_widths(&registry, "custom_tool", &view, Form::Compact)
	);
	insta::assert_snapshot!(
		"generic_pulse",
		at_widths(&registry, "custom_tool", &view, Form::Pulse)
	);
}

#[test]
fn only_blocks_that_change_in_place_take_the_compact_forms() {
	// Owner decision Q2 (ADR 0034): assistant text never contracts.
	assert!(BlockKind::Tool.takes_geometry_forms());
	assert!(BlockKind::Thinking.takes_geometry_forms());
	assert!(BlockKind::Local.takes_geometry_forms());
	assert!(!BlockKind::Assistant.takes_geometry_forms());
	assert!(!BlockKind::User.takes_geometry_forms());
}

/// A finished session with one settled `bash` call per command.
fn bash_session(commands: &[&str]) -> test_support::ScratchSession {
	let mut session = test_support::ScratchSession::create("geometry.oms");
	session.begin_turn().expect("turn");
	session.user("run them", Vec::new()).expect("user");
	session
		.assistant_start("test/model", "test", "test/model")
		.expect("assistant");
	for (ordinal, command) in (1..).zip(commands) {
		let arguments =
			serde_json::value::RawValue::from_string(json!({ "command": command }).to_string())
				.expect("arguments");
		let call = session
			.call("bash", ordinal, &format!("call-{ordinal}"), None, Some(arguments), None)
			.expect("call");
		let outcome = serde_json::value::RawValue::from_string(
			json!({ "content": [{ "type": "text", "text": format!("out {ordinal}") }] }).to_string(),
		)
		.expect("outcome");
		session.settle(call, outcome).expect("settle");
	}
	session.assistant_end("stop").expect("assistant end");
	session
}

/// The headless surface the host would paint at `width` x `height`, one string
/// per row.
fn surface_rows(session: &mut omp_session::Session, width: u16, height: u16) -> Vec<String> {
	let (snapshot, _events) = session.subscribe();
	let badge = ModelBadge {
		identifier:     Str::new_static("anthropic/claude-fable-5"),
		name:           Str::new_static("Claude Fable 5"),
		provider:       Str::new_static("anthropic"),
		context_window: Some(1_000_000),
		reasoning:      true,
	};
	let ui = UiContext { charset: Charset::Unicode, ..UiContext::default() };
	let frame =
		render_surface(&snapshot, &badge, &LocalFacts::default(), Size::new(width, height), &ui);
	frame_text(&frame)
		.lines()
		.map(|line| line.trim_end().to_owned())
		.collect()
}

/// Production path (ADR 0034 D9a): the surface the host paints contracts the
/// older finished cards first as rows run out, never regains detail while
/// shrinking, and never drops a call.
#[test]
fn the_live_surface_contracts_older_cards_first_and_never_drops_a_call() {
	let commands = ["echo one", "echo two", "echo three", "echo four"];
	let mut session = bash_session(&commands);
	let mut previous: Option<Vec<bool>> = None;
	let mut contracted = false;
	for height in (36..=80_u16).rev() {
		let rows = surface_rows(&mut session, 80, height);
		let dump = rows.join("\n");
		let mut full = Vec::new();
		for command in commands {
			assert!(
				rows.iter().any(|row| row.contains(&format!("$ {command}"))),
				"`{command}` vanished at height {height}:\n{dump}"
			);
			full.push(
				rows
					.iter()
					.any(|row| row.contains(&format!("│ $ {command}"))),
			);
		}
		if previous.is_none() {
			assert!(full.iter().all(|full| *full), "every card is full with room to spare:\n{dump}");
		}
		for pair in full.windows(2) {
			assert!(
				pair[0] <= pair[1],
				"a newer card contracted before an older one at {height}:\n{dump}"
			);
		}
		if let Some(previous) = &previous {
			for (now, before) in full.iter().zip(previous) {
				assert!(now <= before, "a card regained detail while shrinking to {height}:\n{dump}");
			}
		}
		contracted |= full.iter().any(|full| !full);
		previous = Some(full);
	}
	assert!(contracted, "no card ever contracted between 80 and 36 rows");
}
