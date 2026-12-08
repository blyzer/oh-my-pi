//! Conformance of the in-house Tern Surface Protocol (TSP) layers against the
//! official `tern-sdk` 0.2.0 crate (ADR 0041).
//!
//! Dev-only: nothing here changes product code. Each test asserts either that
//! the two sides agree, or the difference it documents, so a change on either
//! side fails the test.

use std::time::{Duration, Instant};

use bytes::BytesMut;
use omp_tui::{
	InputDecoder, InputEvent, Key as NativeKey, KeyEvent, Mods, MouseButton, TerminalResponse,
	tsp::{
		PROGRAM_FEATURES, frame,
		frame::Incoming,
		hello_query,
		wire::{self, Event as NativeEvent, Reply as NativeReply, Verb},
	},
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tern_sdk::{
	input::{self, Item},
	keys::{self, Key as SdkKey},
	wire as sdk,
	wire::{Event as SdkEvent, Reply as SdkReply},
};

// ---------------------------------------------------------------- helpers

fn map(value: Value) -> Map<String, Value> {
	match value {
		Value::Object(map) => map,
		other => panic!("expected a JSON object, got {other}"),
	}
}

fn object(body: &str) -> Map<String, Value> {
	map(serde_json::from_str(body).expect("a JSON object"))
}

/// One message, encoded by the in-house encoder.
fn native_bytes<T: Serialize>(verb: Verb, value: &T, limit: usize) -> String {
	let mut out = BytesMut::new();
	frame::Encoder::new(limit)
		.json(verb, value, &mut out)
		.expect("serializes");
	String::from_utf8(out.to_vec()).expect("TSP JSON is ASCII")
}

/// One message, encoded by the SDK encoder.
fn sdk_bytes(message: &sdk::Message, limit: usize) -> String {
	let bytes = sdk::Encoder::new(limit).encode(message).expect("encodes");
	String::from_utf8(bytes).expect("TSP JSON is ASCII")
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	haystack
		.windows(needle.len())
		.position(|window| window == needle)
}

/// The payloads (between `ESC _` and `ESC \\`) of every APC string in `bytes`.
fn payloads(bytes: &[u8]) -> Vec<&[u8]> {
	let mut found = Vec::new();
	let mut rest = bytes;
	while let Some(start) = find(rest, b"\x1b_") {
		let after = &rest[start + 2..];
		let end = find(after, b"\x1b\\").expect("a terminated message");
		found.push(&after[..end]);
		rest = &after[end + 2..];
	}
	found
}

/// The JSON body of a single un-chunked message.
fn body_of(text: &str) -> Value {
	let payload = payloads(text.as_bytes())[0];
	let raw = frame::split(payload).expect("a TSP message");
	serde_json::from_slice(raw.body).expect("a JSON body")
}

fn native_frame() -> wire::Frame {
	let card = wire::Node {
		id: "n1".into(),
		k:  wire::Kind::Card,
		p:  map(json!({"title": "Deploy", "status": "done"})),
		c:  vec![wire::Node {
			id: "n2".into(),
			k:  wire::Kind::Md,
			p:  map(json!({"text": "hi"})),
			c:  Vec::new(),
		}],
	};
	wire::Frame {
		sf:  "s1".into(),
		s:   7,
		ops: vec![
			wire::Op::Add { parent: "main".into(), before: None, node: card },
			wire::Op::Add {
				parent: "n1".into(),
				before: Some("n2".into()),
				node:   wire::Node {
					id: "n3".into(),
					k:  wire::Kind::Text,
					p:  Map::new(),
					c:  Vec::new(),
				},
			},
			wire::Op::Set { id: "n1".into(), props: map(json!({"status": null, "tone": "warn"})) },
			wire::Op::Text { id: "n2".into(), mode: wire::TextMode::Append, text: "more".into() },
			wire::Op::Splice { id: "n2".into(), at: 2, del: 1, text: "e".into() },
			wire::Op::Move { id: "n3".into(), parent: "main".into(), before: None },
			wire::Op::Del("n3".into()),
			wire::Op::Settle("n1".into()),
			wire::Op::Focus(Some("f1".into())),
			wire::Op::Focus(None),
			wire::Op::Reveal("n2".into(), wire::Reveal::Nearest),
			wire::Op::Scroll("main".into(), wire::ScrollBy::PageDown),
			wire::Op::Suspend,
			wire::Op::Resume,
		],
	}
}

fn sdk_frame() -> sdk::Frame {
	let card = sdk::WireNode {
		id: "n1".into(),
		k:  "card".into(),
		p:  map(json!({"title": "Deploy", "status": "done"})),
		c:  vec![sdk::WireNode {
			id: "n2".into(),
			k:  "md".into(),
			p:  map(json!({"text": "hi"})),
			c:  Vec::new(),
		}],
	};
	sdk::Frame {
		sf:  "s1".into(),
		s:   7,
		ops: vec![
			sdk::Op::Add { parent: "main".into(), before: None, node: card },
			sdk::Op::Add {
				parent: "n1".into(),
				before: Some("n2".into()),
				node:   sdk::WireNode {
					id: "n3".into(),
					k:  "text".into(),
					p:  Map::new(),
					c:  Vec::new(),
				},
			},
			sdk::Op::Set { id: "n1".into(), props: map(json!({"status": null, "tone": "warn"})) },
			sdk::Op::Text { id: "n2".into(), mode: sdk::TextMode::Append, text: "more".into() },
			sdk::Op::Splice { id: "n2".into(), at: 2, del: 1, text: "e".into() },
			sdk::Op::Move { id: "n3".into(), parent: "main".into(), before: None },
			sdk::Op::Del { id: "n3".into() },
			sdk::Op::Settle { id: "n1".into() },
			sdk::Op::Focus { id: Some("f1".into()) },
			sdk::Op::Focus { id: None },
			sdk::Op::Reveal { id: "n2".into(), at: sdk::RevealAt::Nearest },
			sdk::Op::Scroll { id: "main".into(), by: sdk::ScrollBy::PageDown },
			sdk::Op::Suspend,
			sdk::Op::Resume,
		],
	}
}

// ------------------------------------------------- program -> terminal

#[test]
fn hello_query_is_byte_identical() {
	let message = sdk::Message::Query(sdk::Query::Hello {
		app:      Some("omp".into()),
		ver:      Some(env!("CARGO_PKG_VERSION").into()),
		features: PROGRAM_FEATURES
			.iter()
			.map(|feature| (*feature).into())
			.collect(),
	});
	let ours = String::from_utf8(hello_query().to_vec()).expect("TSP JSON is ASCII");
	assert_eq!(ours, sdk_bytes(&message, 65_536));
}

#[test]
fn blobs_query_and_close_are_byte_identical() {
	let query = wire::Query::Blobs { ids: vec!["ab".into()] };
	let query_sdk = sdk::Message::Query(sdk::Query::Blobs { ids: vec!["ab".into()] });
	assert_eq!(native_bytes(Verb::Query, &query, 65_536), sdk_bytes(&query_sdk, 65_536));

	let close = wire::Close { id: "s1".into(), keep: true };
	let close_sdk = sdk::Message::Close(sdk::Close { id: "s1".into(), keep: true });
	assert_eq!(native_bytes(Verb::Close, &close, 65_536), sdk_bytes(&close_sdk, 65_536));
}

#[test]
fn frame_ops_are_byte_identical() {
	let ours = native_bytes(Verb::Frame, &native_frame(), 65_536);
	let theirs = sdk_bytes(&sdk::Message::Frame(sdk_frame()), 65_536);
	assert_eq!(ours, theirs);
}

#[test]
fn open_is_identical_but_for_the_adopt_and_listen_order() {
	let listen_only = wire::Open {
		id:     "s1".into(),
		mode:   wire::Mode::Inline,
		title:  Some("omp".into()),
		role:   Some("omp.session".into()),
		adopt:  None,
		listen: Some(true),
	};
	let listen_only_sdk = sdk::Open {
		id: "s1".into(),
		mode: Some(sdk::Mode::Inline),
		title: Some("omp".into()),
		role: Some("omp.session".into()),
		listen: Some(true),
		..sdk::Open::default()
	};
	assert_eq!(
		native_bytes(Verb::Open, &listen_only, 65_536),
		sdk_bytes(&sdk::Message::Open(listen_only_sdk), 65_536)
	);

	// With both flags set the bytes differ in key order only. The in-house
	// struct writes `adopt` before `listen`; the SDK writes `listen` first.
	let both = wire::Open { adopt: Some(true), ..listen_only };
	let both_sdk = sdk::Open {
		id: "s1".into(),
		mode: Some(sdk::Mode::Inline),
		title: Some("omp".into()),
		role: Some("omp.session".into()),
		listen: Some(true),
		adopt: Some(true),
		..sdk::Open::default()
	};
	let ours = native_bytes(Verb::Open, &both, 65_536);
	let theirs = sdk_bytes(&sdk::Message::Open(both_sdk), 65_536);
	assert!(ours.contains(r#""adopt":true,"listen":true"#), "in-house order: {ours}");
	assert!(theirs.contains(r#""listen":true,"adopt":true"#), "SDK order: {theirs}");
	assert_eq!(body_of(&ours), body_of(&theirs), "the same meaning");
}

#[test]
fn chunk_cuts_agree_and_only_the_chunk_id_differs() {
	// Both sides cut at the same bytes (the same rule as Tern's tsp_chunks).
	// The chunk id is 16 hex digits in-house and base 36 in the SDK.
	let ours = native_bytes(Verb::Frame, &native_frame(), 64);
	let theirs = sdk_bytes(&sdk::Message::Frame(sdk_frame()), 64);
	assert!(ours.contains("c=0000000000000001;"), "in-house chunk ids are 16 hex digits");
	assert!(theirs.contains("c=1;"), "the SDK numbers chunks in base 36");
	assert_eq!(ours.replace("c=0000000000000001;", "c=N;"), theirs.replace("c=1;", "c=N;"));
}

#[test]
fn blob_differs_only_by_the_id_parameter() {
	let data: &[u8] = b"png bytes";
	let mut out = BytesMut::new();
	let digest = frame::Encoder::default().blob(data, Some("image/png"), &mut out);
	let hex = digest.to_hex();
	let ours = String::from_utf8(out.to_vec()).expect("TSP JSON is ASCII");
	let blob = sdk::Blob::new(data.to_vec(), Some("image/png".into())).expect("a small blob");
	let theirs = sdk_bytes(&sdk::Message::Blob(blob), 65_536);
	// Both name the blob by the same SHA-256. Only the in-house frame also
	// sends the id as a parameter, which the SDK leaves out.
	assert_eq!(sdk::blob_id(data), hex.as_str());
	let without_id = ours.replace(&format!("id={};", hex.as_str()), "");
	assert_eq!(without_id, theirs);
	assert_ne!(ours, theirs);
}

// ------------------------------------------------------ cross decoding

#[test]
fn in_house_decodes_the_sdk_frame_and_open() {
	let theirs = sdk_bytes(&sdk::Message::Frame(sdk_frame()), 65_536);
	let payload = payloads(theirs.as_bytes())[0];
	let raw = frame::split(payload).expect("a TSP message");
	assert_eq!(raw.verb, "f");
	let decoded: wire::Frame =
		serde_json::from_slice(raw.body).expect("the in-house Frame decodes the SDK body");
	assert_eq!(decoded, native_frame());

	let open = sdk::Message::Open(sdk::Open {
		id: "s1".into(),
		mode: Some(sdk::Mode::Inline),
		title: Some("omp".into()),
		role: Some("omp.session".into()),
		listen: Some(true),
		adopt: Some(true),
		..sdk::Open::default()
	});
	let text = sdk_bytes(&open, 65_536);
	let decoded: wire::Open = serde_json::from_value(body_of(&text)).expect("an in-house Open");
	assert_eq!(decoded, wire::Open {
		id:     "s1".into(),
		mode:   wire::Mode::Inline,
		title:  Some("omp".into()),
		role:   Some("omp.session".into()),
		adopt:  Some(true),
		listen: Some(true),
	});
}

#[test]
fn sdk_decodes_the_in_house_node() {
	// The SDK has no decoder for program -> terminal frames (Frame, Op, Open,
	// Close and Query derive only Serialize). Its node type does decode.
	let value = serde_json::to_value(native_frame()).expect("serializes");
	let node: sdk::WireNode =
		serde_json::from_value(value["ops"][0][4].clone()).expect("the SDK node decodes");
	assert_eq!(node.id, "n1");
	assert_eq!(node.k, "card");
	assert_eq!(node.c.len(), 1);
}

// ------------------------------------------------------------- replies

const HELLO: &str = r#"{"r":"hello","v":1,"term":"tern","ver":"0.9.44","kinds":["col","row","card","md","tool"],"features":["blobs","settle","adopt","dock","flow"],"apc":65536,"credits":2,"cols":120,"cell":{"w":8,"h":17},"dark":true,"reduceMotion":false,"hour12":false}"#;

#[test]
fn hello_reply_decodes_the_same_on_both_sides() {
	let Some(Incoming::Reply(NativeReply::Hello(ours))) = frame::decode("r", HELLO.as_bytes())
	else {
		panic!("the in-house hello reply decodes");
	};
	let SdkReply::Hello(theirs) = SdkReply::decode(object(HELLO)) else {
		panic!("the SDK hello reply decodes");
	};
	let kinds: Vec<String> = ours
		.kinds
		.iter()
		.map(|kind| kind.as_str().to_owned())
		.collect();
	assert_eq!(kinds, theirs.kinds);
	assert_eq!(ours.apc, Some(65_536));
	assert_eq!(theirs.apc, 65_536);
	assert_eq!(ours.credits, Some(2));
	assert_eq!(theirs.credits, 2);
	assert_eq!(ours.cols, Some(120));
	assert_eq!(theirs.cols, 120);
	assert_eq!(ours.cell.map(|cell| (cell.w, cell.h)), Some((8, 17)));
	assert_eq!(theirs.cell, Some(sdk::Cell { w: 8.0, h: 17.0 }));
	assert_eq!(ours.dark, Some(true));
	assert!(theirs.dark);
	assert_eq!(ours.reduce_motion, Some(false));
	assert!(!theirs.reduce_motion);
	assert_eq!(theirs.ver, "0.9.44");
}

#[test]
fn fractional_cell_drops_the_whole_hello_in_house_only() {
	let body = HELLO.replace(r#""cell":{"w":8,"h":17}"#, r#""cell":{"w":8.5,"h":17}"#);
	assert!(
		frame::decode("r", body.as_bytes()).is_none(),
		"the in-house Cell is u32, so the whole reply is lost"
	);
	let SdkReply::Hello(theirs) = SdkReply::decode(object(&body)) else {
		panic!("the SDK keeps the reply");
	};
	assert_eq!(theirs.cell, Some(sdk::Cell { w: 8.5, h: 17.0 }));
}

#[test]
fn unknown_reply_kind_is_unknown_on_the_sdk_and_none_in_house() {
	let body = r#"{"r":"future","x":1}"#;
	assert!(frame::decode("r", body.as_bytes()).is_none());
	assert!(matches!(SdkReply::decode(object(body)), SdkReply::Unknown(_)));
}

// -------------------------------------------------------------- events

fn native_event(body: &str) -> Option<NativeEvent> {
	match frame::decode("e", body.as_bytes())? {
		Incoming::Event(event) => Some(event),
		Incoming::Reply(_) => None,
	}
}

fn sdk_event(body: &str) -> SdkEvent {
	SdkEvent::decode(object(body))
}

const SAMPLES: &[&str] = &[
	r#"{"ev":"ack","sf":"s1","s":3}"#,
	r#"{"ev":"resize","sf":"s1","cols":120,"cell":{"w":8,"h":17},"visible":true}"#,
	r#"{"ev":"theme","dark":false}"#,
	r#"{"ev":"motion","reduce":true}"#,
	r#"{"ev":"visible","sf":"s1","visible":false}"#,
	r#"{"ev":"toggle","sf":"s1","id":"n1","collapsed":true}"#,
	r#"{"ev":"select","sf":"s1","id":"list","item":"row2"}"#,
	r#"{"ev":"activate","sf":"s1","id":"list","item":"row2","values":{"q":"x"}}"#,
	r#"{"ev":"action","sf":"s1","id":"n1","act":"pin","value":"on","mods":["shift"]}"#,
	r#"{"ev":"change","sf":"s1","id":"sw","value":true,"checked":true}"#,
	r#"{"ev":"focus","sf":"s1","id":"f1"}"#,
	r#"{"ev":"edit","sf":"s1","id":"f1","from":1,"to":2,"text":"x","cursor":2,"len":5}"#,
	r#"{"ev":"undo","sf":"s1","id":"f1"}"#,
	r#"{"ev":"send","sf":"s1","id":"c1","text":"hello"}"#,
	r#"{"ev":"error","sf":"s1","s":4,"op":2,"msg":"bad op"}"#,
	r#"{"ev":"gone","sf":"s1","ids":["a","b"]}"#,
];

#[test]
fn event_samples_agree() {
	for body in SAMPLES {
		let input = object(body);
		let ours = native_event(body).unwrap_or_else(|| panic!("the in-house decoder drops {body}"));
		let ours_json = serde_json::to_value(&ours).expect("serializes");
		for (key, value) in &input {
			assert_eq!(ours_json.get(key.as_str()), Some(value), "{body}: in-house keeps {key}");
		}
		let theirs = sdk_event(body);
		assert!(!matches!(theirs, SdkEvent::Unknown(_)), "{body}: the SDK names it");
		assert_eq!(theirs.name(), input["ev"].as_str().unwrap_or_default());
		assert_eq!(theirs.sf(), input.get("sf").and_then(Value::as_str), "{body}: sf");
		assert_eq!(theirs.id(), input.get("id").and_then(Value::as_str), "{body}: id");
	}
}

#[test]
fn unknown_event_is_unknown_on_both_sides() {
	let body = r#"{"ev":"future","x":1}"#;
	assert!(matches!(native_event(body), Some(NativeEvent::Unknown)));
	assert!(matches!(sdk_event(body), SdkEvent::Unknown(_)));
}

#[test]
fn action_with_an_object_value_is_dropped_in_house() {
	let body =
		r#"{"ev":"action","sf":"s1","id":"table","act":"sort","value":{"col":"name","dir":"asc"}}"#;
	assert!(native_event(body).is_none(), "in-house Action.value is a string");
	assert!(matches!(
		sdk_event(body),
		SdkEvent::Action(action) if action.value.as_ref().is_some_and(|value| value["col"] == "name")
	));
}

#[test]
fn select_with_a_numeric_item_is_dropped_in_house() {
	let body = r#"{"ev":"select","sf":"s1","id":"frames","item":3}"#;
	assert!(native_event(body).is_none(), "in-house Select.item is a string");
	assert!(matches!(sdk_event(body), SdkEvent::Select(select) if select.item == "3"));
}

#[test]
fn toggle_in_the_open_form_is_dropped_in_house() {
	let body = r#"{"ev":"toggle","id":"menu1","open":true}"#;
	assert!(native_event(body).is_none(), "in-house Toggle needs sf and collapsed");
	assert!(matches!(
		sdk_event(body),
		SdkEvent::Toggle(toggle) if toggle.sf.is_none() && !toggle.collapsed && toggle.open == Some(true)
	));
}

#[test]
fn resize_without_cols_is_dropped_in_house() {
	let body = r#"{"ev":"resize","sf":"s1","visible":true}"#;
	assert!(native_event(body).is_none(), "in-house Resize.cols is required");
	assert!(matches!(
		sdk_event(body),
		SdkEvent::Resize(resize) if resize.cols == 0 && resize.visible == Some(true)
	));
}

#[test]
fn fields_the_in_house_model_does_not_name_are_ignored() {
	let change = r#"{"ev":"change","sf":"s1","id":"msg","on":true}"#;
	let ours = native_event(change).expect("the in-house Change decodes");
	assert!(
		serde_json::to_value(&ours)
			.expect("serializes")
			.get("on")
			.is_none()
	);
	assert!(matches!(sdk_event(change), SdkEvent::Change(event) if event.on == Some(true)));

	let error = r#"{"ev":"error","sheet":"main","msg":"bad sheet"}"#;
	assert!(native_event(error).is_some(), "the in-house Error decodes");
	assert!(matches!(
		sdk_event(error),
		SdkEvent::Error(event) if event.sheet.as_deref() == Some("main")
	));
}

// --------------------------------------------------------------- input

/// Feeds `chunks` to the in-house decoder with chord events on, then lets the
/// timeout release any held prefix.
fn ours_raw(chunks: &[&[u8]]) -> Vec<InputEvent> {
	let mut decoder = InputDecoder::new();
	decoder.keymap_mut().set_chord_events(true);
	let now = Instant::now();
	let mut events = Vec::new();
	for chunk in chunks {
		decoder.feed(chunk, now, &mut events);
	}
	decoder.tick(now + Duration::from_secs(1), &mut events);
	events
}

/// The spelling both sides agree on: modifiers, then the key name.
/// The modifiers a key is held with.
struct Held {
	ctrl:  bool,
	alt:   bool,
	shift: bool,
	meta:  bool,
}

fn spell(name: &str, held: Held) -> String {
	let mut out = String::new();
	for (on, prefix) in
		[(held.ctrl, "ctrl+"), (held.alt, "alt+"), (held.shift, "shift+"), (held.meta, "meta+")]
	{
		if on {
			out.push_str(prefix);
		}
	}
	out.push_str(name);
	out
}

fn ours_norm_key(key: NativeKey, mods: Mods) -> String {
	let (name, upper) = match key {
		NativeKey::Char(character) => {
			(character.to_lowercase().collect::<String>(), character.is_uppercase())
		},
		NativeKey::Space => ("space".to_owned(), false),
		NativeKey::Enter => ("enter".to_owned(), false),
		NativeKey::Tab => ("tab".to_owned(), false),
		NativeKey::Backspace => ("backspace".to_owned(), false),
		NativeKey::Esc => ("escape".to_owned(), false),
		NativeKey::Up => ("up".to_owned(), false),
		NativeKey::Down => ("down".to_owned(), false),
		NativeKey::Left => ("left".to_owned(), false),
		NativeKey::Right => ("right".to_owned(), false),
		NativeKey::Home => ("home".to_owned(), false),
		NativeKey::End => ("end".to_owned(), false),
		NativeKey::PageUp => ("page_up".to_owned(), false),
		NativeKey::PageDown => ("page_down".to_owned(), false),
		NativeKey::Function(number) => (format!("f{number}"), false),
		other => (format!("{other:?}"), false),
	};
	spell(&name, Held {
		ctrl:  mods.ctrl,
		alt:   mods.alt,
		shift: mods.shift || upper,
		meta:  mods.super_key,
	})
}

fn ours_norm_tsp(payload: &str, reader: &mut frame::Reader) -> Option<String> {
	match reader.feed(payload.as_bytes())? {
		Incoming::Reply(_) => Some("reply".to_owned()),
		Incoming::Event(NativeEvent::Ack { sf, s }) => Some(format!("ack:{}:{s}", sf.as_str())),
		Incoming::Event(NativeEvent::Theme { dark }) => Some(format!("theme:{dark}")),
		Incoming::Event(NativeEvent::Unknown) => Some("event:unknown".to_owned()),
		Incoming::Event(_) => Some("event".to_owned()),
	}
}

fn ours_norm_event(event: &InputEvent, reader: &mut frame::Reader) -> Option<String> {
	Some(match event {
		InputEvent::Chord(KeyEvent { chord, pressed: true, .. }) => {
			ours_norm_key(chord.key, chord.mods)
		},
		InputEvent::Chord(_) => return None,
		InputEvent::Key(key) => format!("key:{key:?}"),
		InputEvent::Paste(text) => format!("paste:{}", text.as_str()),
		InputEvent::Focus(focused) => format!("focus:{focused}"),
		InputEvent::Mouse(_) => "mouse".to_owned(),
		InputEvent::Response(TerminalResponse::DeviceAttributes(_)) => "da1".to_owned(),
		InputEvent::Response(
			TerminalResponse::ApplicationProgramCommand(payload) | TerminalResponse::Osc(payload),
		) => return ours_norm_tsp(payload.as_str(), reader),
		InputEvent::Response(_) => "response".to_owned(),
	})
}

fn ours_norm(chunks: &[&[u8]]) -> Vec<String> {
	let mut reader = frame::Reader::new();
	ours_raw(chunks)
		.iter()
		.filter_map(|event| ours_norm_event(event, &mut reader))
		.collect()
}

fn sdk_norm_key(key: &SdkKey) -> String {
	if key.name == "paste" {
		return format!("paste:{}", key.text.as_deref().unwrap_or_default());
	}
	spell(&key.name, Held { ctrl: key.ctrl, alt: key.alt, shift: key.shift, meta: key.meta })
}

fn sdk_norm_event(event: &SdkEvent) -> String {
	match event {
		SdkEvent::Ack(ack) => format!("ack:{}:{}", ack.sf, ack.s),
		SdkEvent::Theme(theme) => format!("theme:{}", theme.dark),
		SdkEvent::Unknown(_) => "event:unknown".to_owned(),
		_ => "event".to_owned(),
	}
}

fn sdk_norm(chunks: &[&[u8]]) -> Vec<String> {
	let mut parser = input::Parser::new();
	let mut keys = keys::Decoder::new();
	let mut items = Vec::new();
	for chunk in chunks {
		items.extend(parser.feed(chunk));
	}
	items.extend(parser.flush());
	let mut out = Vec::new();
	for item in items {
		match item {
			Item::Keys(bytes) => out.extend(keys.feed(&bytes).iter().map(sdk_norm_key)),
			Item::Reply(_) => out.push("reply".to_owned()),
			Item::Event(event) => out.push(sdk_norm_event(&event)),
			Item::Da1 => out.push("da1".to_owned()),
			Item::Osc5522(_) => out.push("osc5522".to_owned()),
		}
	}
	out.extend(keys.flush().iter().map(sdk_norm_key));
	out
}

#[test]
fn ordinary_keys_agree() {
	let cases: [(&[u8], &str); 14] = [
		(b"a", "a"),
		(b"A", "shift+a"),
		(b"\r", "enter"),
		(b"\t", "tab"),
		(b"\x7f", "backspace"),
		(b"\x03", "ctrl+c"),
		(b"\x1b[A", "up"),
		(b"\x1bOA", "up"),
		(b"\x1b[1;5C", "ctrl+right"),
		(b"\x1b[5~", "page_up"),
		(b"\x1b[15~", "f5"),
		(b"\x1bx", "alt+x"),
		(b"\x1b[99;5u", "ctrl+c"),
		(b"\x1b[?62;4c", "da1"),
	];
	for (bytes, expected) in cases {
		assert_eq!(ours_norm(&[bytes]), [expected], "in-house: {bytes:?}");
		assert_eq!(sdk_norm(&[bytes]), [expected], "SDK: {bytes:?}");
	}
}

#[test]
fn a_mixed_stream_agrees_whole_and_byte_by_byte() {
	let stream =
		"ab\x1b[A\u{e9}\x1b[?62;4c\x1b_tsp;e;{\"ev\":\"ack\",\"sf\":\"s1\",\"s\":3}\x1b\\c\x03";
	let expected = ["a", "b", "up", "\u{e9}", "da1", "ack:s1:3", "c", "ctrl+c"];
	let whole: [&[u8]; 1] = [stream.as_bytes()];
	let bytes: Vec<&[u8]> = stream.as_bytes().chunks(1).collect();
	assert_eq!(ours_norm(&whole), expected);
	assert_eq!(sdk_norm(&whole), expected);
	assert_eq!(ours_norm(&bytes), expected);
	assert_eq!(sdk_norm(&bytes), expected);
}

#[test]
fn a_lone_escape_is_released_by_a_timeout_or_a_flush() {
	assert_eq!(ours_norm(&[b"\x1b".as_slice()]), ["escape"]);
	assert_eq!(sdk_norm(&[b"\x1b".as_slice()]), ["escape"]);
}

#[test]
fn bracketed_paste_is_one_event_and_a_forged_message_stays_text() {
	let forged = b"\x1b[200~\x1b_tsp;e;{\"ev\":\"theme\",\"dark\":false}\x1b\\\x1b[201~";
	let ours = ours_norm(&[forged.as_slice()]);
	assert_eq!(ours.len(), 1, "one paste, no event");
	assert!(ours[0].starts_with("paste:"));
	assert!(!ours[0].contains('\u{1b}'), "the in-house paste is sanitized");
	let theirs = sdk_norm(&[forged.as_slice()]);
	assert_eq!(theirs.len(), 1, "one paste, no event");
	assert!(theirs[0].starts_with("paste:\u{1b}_tsp;"), "the SDK keeps the raw bytes");
}

#[test]
fn mouse_and_focus_reach_only_the_in_house_decoder() {
	let chunks: [&[u8]; 2] = [b"\x1b[<0;10;5M", b"\x1b[I"];
	let events = ours_raw(&chunks);
	assert_eq!(events.len(), 2);
	assert!(matches!(
		&events[0],
		InputEvent::Mouse(report)
			if report.col == 9 && report.row == 4 && report.button == MouseButton::Left && report.pressed
	));
	assert!(matches!(&events[1], InputEvent::Focus(true)));
	assert!(sdk_norm(&chunks).is_empty(), "the SDK key decoder drops mouse and focus");
}

#[test]
fn modify_other_keys_is_in_house_only() {
	assert_eq!(ours_norm(&[b"\x1b[27;5;99~".as_slice()]), ["ctrl+c"]);
	assert!(sdk_norm(&[b"\x1b[27;5;99~".as_slice()]).is_empty(), "the SDK drops it");
}

#[test]
fn backspace_0x08_and_nul_are_decoded_differently() {
	assert_eq!(ours_norm(&[b"\x08".as_slice()]), ["backspace"]);
	assert_eq!(sdk_norm(&[b"\x08".as_slice()]), ["ctrl+backspace"]);
	assert!(ours_norm(&[b"\x00".as_slice()]).is_empty(), "the in-house decoder drops NUL");
	assert_eq!(sdk_norm(&[b"\x00".as_slice()]), ["ctrl+space"]);
}

#[test]
fn an_uppercase_letter_is_a_char_in_house_and_a_shifted_name_in_the_sdk() {
	let events = ours_raw(&[b"A".as_slice()]);
	assert!(matches!(
		&events[..],
		[InputEvent::Chord(KeyEvent { chord, .. })]
			if chord.key == NativeKey::Char('A') && !chord.mods.shift
	));
	let keys = keys::Decoder::new().feed(b"A");
	assert_eq!(keys.len(), 1);
	assert_eq!(keys[0].name, "a");
	assert!(keys[0].shift);
}

#[test]
fn a_hello_reply_reaches_both_readers_through_the_input_path() {
	let bytes = format!("\x1b_tsp;r;{HELLO}\x1b\\");
	let events = ours_raw(&[bytes.as_bytes()]);
	assert_eq!(events.len(), 1);
	let InputEvent::Response(TerminalResponse::ApplicationProgramCommand(payload)) = &events[0]
	else {
		panic!("the in-house input decoder passes TSP through as an APC response");
	};
	let Some(Incoming::Reply(NativeReply::Hello(native))) =
		frame::Reader::new().feed(payload.as_bytes())
	else {
		panic!("the in-house reader decodes the hello reply");
	};
	let items = input::Parser::new().feed(bytes.as_bytes());
	let Some(Item::Reply(SdkReply::Hello(theirs))) = items.first() else {
		panic!("the SDK parser decodes the hello reply");
	};
	let kinds: Vec<String> = native
		.kinds
		.iter()
		.map(|kind| kind.as_str().to_owned())
		.collect();
	assert_eq!(kinds, theirs.kinds);
	assert_eq!(native.apc, Some(65_536));
	assert_eq!(theirs.apc, 65_536);
}
