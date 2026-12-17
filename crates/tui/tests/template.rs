//! Runtime template layer (ADR 0031, slice D8a-1): the closed `{#if}` /
//! `{#each}` / `{@render}` grammar, its escaping contexts and limits, and the
//! ADR's Read card rendered from runtime markup.

use omp_core::Str;
use omp_tui::{
	Component, HostFlag, HostFlags, MarkupOrigin, SlotRegistry, TEMPLATE_MAX_BYTES,
	TEMPLATE_MAX_DEPTH, TEMPLATE_MAX_ITERATIONS, Template, TemplateError, TemplateErrorKind, Ui,
	UiContext, parse_template_with_origin, test_support::frame_row_text,
};
use serde_json::{Value, json};

/// The text node a limit leaves behind where output stopped.
const ELLIPSIS: &str = "<text>…</text>";

fn compile(source: &str) -> Template {
	Template::compile(&Str::new(source)).expect("the template compiles")
}

fn reject(source: &str) -> TemplateError {
	Template::compile(&Str::new(source)).expect_err("the template is rejected")
}

fn expand_with(source: &str, data: &Value, flags: &HostFlags, slots: &SlotRegistry) -> String {
	compile(source)
		.instantiate(data, flags, slots)
		.as_str()
		.to_owned()
}

fn expand(source: &str, data: &Value) -> String {
	expand_with(source, data, &HostFlags::new(), &SlotRegistry::new())
}

/// Renders markup the way a card is shown and returns its rows.
fn rows(source: &str, width: u16) -> Vec<String> {
	let ui = Ui::from_markup(source, width, UiContext::default()).expect("the markup parses");
	(0..ui.height())
		.map(|row| frame_row_text(ui.frame(), row))
		.collect()
}

#[test]
fn markup_without_braces_passes_through_unchanged() {
	let source = "<box bc=muted>\n  <text bold>hi</text>\n  <hr title=\"x\"/>\n</box>";
	assert_eq!(expand(source, &json!({})), source);
}

#[test]
fn comments_are_copied_verbatim() {
	assert_eq!(expand("<!-- {x} {#if} -->", &json!({"x": 1})), "<!-- {x} {#if} -->");
}

#[test]
fn text_interpolation_is_escaped_and_wrapped_in_a_text_leaf() {
	let data = json!({"name": "a & b <i>"});
	assert_eq!(expand("<box>{name}</box>", &data), "<box><text>a &amp; b &lt;i></text></box>");
}

#[test]
fn raw_body_interpolation_is_escaped_without_a_wrapper() {
	let data = json!({"code": "if a < b && c"});
	assert_eq!(expand("<pre>{code}</pre>", &data), "<pre>if a &lt; b &amp;&amp; c</pre>");
}

#[test]
fn every_raw_body_tag_escapes_in_place_and_other_tags_wrap() {
	let data = json!({"v": "a & <b>"});
	for tag in [
		"pre", "latex", "callout", "diff", "json", "files", "quote", "choice", "qr", "text",
		"button", "icon",
	] {
		assert_eq!(
			expand(&format!("<{tag}>{{v}}</{tag}>"), &data),
			format!("<{tag}>a &amp; &lt;b></{tag}>"),
			"<{tag}>"
		);
	}
	assert_eq!(expand("<row>{v}</row>", &data), "<row><text>a &amp; &lt;b></text></row>");
}

#[test]
fn a_raw_body_ends_at_its_closing_tag() {
	let data = json!({"v": "x"});
	assert_eq!(
		expand("<pre>{v}</pre>{v}<pre/>{v}", &data),
		"<pre>x</pre><text>x</text><pre/><text>x</text>"
	);
}

#[test]
fn attribute_interpolation_is_always_double_quoted_and_escaped() {
	let data = json!({"url": "a\"b&c<d", "t": "x"});
	assert_eq!(
		expand("<a href={url} title='t'>x</a>", &data),
		"<a href=\"a&quot;b&amp;c&lt;d\" title='t'>x</a>"
	);
	assert_eq!(expand("<hr title={t}/>", &data), "<hr title=\"x\"/>");
}

#[test]
fn scalars_render_as_json_scalars_and_containers_compactly() {
	let data = json!({"n": 3, "b": true, "z": null, "s": "x", "arr": [1, 2], "obj": {"k": "v"}});
	assert_eq!(
		expand("<pre>{n} {b} {z} {s} {arr} {obj}</pre>", &data),
		"<pre>3 true  x [1,2] {\"k\":\"v\"}</pre>"
	);
}

#[test]
fn missing_paths_are_empty_and_never_an_error() {
	let data = json!({"a": {"b": 1}});
	assert_eq!(expand("<box>x{nope.deeper}y</box>", &data), "<box>xy</box>");
	assert_eq!(expand("<pre>x{a.b.c}y{a.9}z</pre>", &data), "<pre>xyz</pre>");
	assert_eq!(expand("<a href={nope}>x</a>", &data), "<a href=\"\">x</a>");
}

#[test]
fn paths_walk_objects_and_array_indexes() {
	let data = json!({"a": {"b": [{"c": "deep"}, {"c": "other"}]}});
	assert_eq!(expand("<pre>{a.b.0.c}/{a.b.1.c}</pre>", &data), "<pre>deep/other</pre>");
}

#[test]
fn braces_in_data_are_never_reinterpreted() {
	let data = json!({"v": "{#if x}{@render usage}{/if}{{"});
	assert_eq!(expand("<pre>{v}</pre>", &data), "<pre>{#if x}{@render usage}{/if}{{</pre>");
}

#[test]
fn a_double_brace_is_a_literal_brace() {
	assert_eq!(expand("<pre>{{#if x}</pre>", &json!({})), "<pre>{#if x}</pre>");
	assert_eq!(expand("<a title=\"{{x\">y</a>", &json!({})), "<a title=\"{x\">y</a>");
}

#[test]
fn if_selects_a_branch_by_truthiness() {
	let template = compile("<pre>{#if v}yes{:else}no{/if}</pre>");
	let run = |data: &Value| {
		template
			.instantiate(data, &HostFlags::new(), &SlotRegistry::new())
			.as_str()
			.to_owned()
	};
	// Missing, null, false, "", 0 and [] are false; everything else is true.
	for falsy in [
		json!({}),
		json!({"v": null}),
		json!({"v": false}),
		json!({"v": ""}),
		json!({"v": 0}),
		json!({"v": 0.0}),
		json!({"v": []}),
	] {
		assert_eq!(run(&falsy), "<pre>no</pre>", "{falsy}");
	}
	for truthy in [
		json!({"v": "x"}),
		json!({"v": " "}),
		json!({"v": "false"}),
		json!({"v": 1}),
		json!({"v": -1}),
		json!({"v": true}),
		json!({"v": [0]}),
		json!({"v": {}}),
	] {
		assert_eq!(run(&truthy), "<pre>yes</pre>", "{truthy}");
	}
}

#[test]
fn if_without_else_renders_nothing_when_false() {
	assert_eq!(expand("<pre>a{#if v}b{/if}c</pre>", &json!({})), "<pre>ac</pre>");
}

#[test]
fn negation_and_equality_conditions() {
	let template = compile(
		"<pre>{#if !v}N{/if}{#if v=ok}A{/if}{#if v='two words'}B{/if}{#if v=3}C{/if}{#if \
		 v=true}D{/if}</pre>",
	);
	let run = |data: &Value| {
		template
			.instantiate(data, &HostFlags::new(), &SlotRegistry::new())
			.as_str()
			.to_owned()
	};
	assert_eq!(run(&json!({"v": "ok"})), "<pre>A</pre>");
	assert_eq!(run(&json!({"v": "two words"})), "<pre>B</pre>");
	assert_eq!(run(&json!({"v": 3})), "<pre>C</pre>");
	assert_eq!(run(&json!({"v": true})), "<pre>D</pre>");
	assert_eq!(run(&json!({"v": "other"})), "<pre></pre>");
	assert_eq!(run(&json!({"v": ["ok"]})), "<pre></pre>");
	// Missing and null are falsy and equal nothing.
	assert_eq!(run(&json!({})), "<pre>N</pre>");
	assert_eq!(run(&json!({"v": null})), "<pre>N</pre>");
}

#[test]
fn a_quoted_literal_may_contain_a_closing_brace() {
	let data = json!({"v": "a}b"});
	assert_eq!(expand("<pre>{#if v='a}b'}hit{/if}</pre>", &data), "<pre>hit</pre>");
}

#[test]
fn host_flags_gate_blocks() {
	let template = compile("<pre>{#if @expanded}open{:else}shut{/if}{#if !@focused}!f{/if}</pre>");
	let data = json!({});
	let slots = SlotRegistry::new();
	let run = |flags: &HostFlags| {
		template
			.instantiate(&data, flags, &slots)
			.as_str()
			.to_owned()
	};
	let expanded = HostFlags::new().with(HostFlag::Expanded);
	let both = expanded.clone().with(HostFlag::Focused);
	assert_eq!(run(&HostFlags::new()), "<pre>shut!f</pre>");
	assert_eq!(run(&expanded), "<pre>open!f</pre>");
	assert_eq!(run(&both), "<pre>open</pre>");
}

#[test]
fn each_binds_the_item_and_the_index() {
	let data = json!({"xs": ["a", "b"], "rows": [{"name": "r0"}, {"name": "r1"}]});
	assert_eq!(
		expand("{#each xs as x, i}<pre>{i}={x}</pre>{/each}", &data),
		"<pre>0=a</pre><pre>1=b</pre>"
	);
	assert_eq!(
		expand("{#each rows as r}<pre>{r.name}</pre>{/each}", &data),
		"<pre>r0</pre><pre>r1</pre>"
	);
	// The index is a number: zero is falsy, so this joins items with a comma.
	assert_eq!(
		expand("{#each xs as x, i}{#if i}, {/if}<pre>{x}</pre>{/each}", &data),
		"<pre>a</pre>, <pre>b</pre>"
	);
}

#[test]
fn each_else_renders_for_empty_missing_and_non_array_values() {
	let source = "{#each xs as x}<pre>{x}</pre>{:else}<pre>none</pre>{/each}";
	for data in [json!({"xs": []}), json!({}), json!({"xs": "text"}), json!({"xs": {"k": 1}})] {
		assert_eq!(expand(source, &data), "<pre>none</pre>", "{data}");
	}
}

#[test]
fn bindings_shadow_outer_names_and_the_root_stays_reachable() {
	let data = json!({"xs": ["a", "b"], "ys": ["1"], "title": "T"});
	assert_eq!(
		expand(
			"{#each xs as x}{#each ys as x}<pre>{x}</pre>{/each}<pre>{x}{title}</pre>{/each}",
			&data
		),
		"<pre>1</pre><pre>aT</pre><pre>1</pre><pre>bT</pre>"
	);
}

#[test]
fn blocks_nest_across_if_and_each() {
	let data = json!({"groups": [{"on": true, "items": [1, 2]}, {"on": false, "items": [3]}]});
	assert_eq!(
		expand(
			"{#each groups as g}{#if g.on}{#each g.items as \
			 n}<pre>{n}</pre>{/each}{:else}<pre>off</pre>{/if}{/each}",
			&data
		),
		"<pre>1</pre><pre>2</pre><pre>off</pre>"
	);
}

#[test]
fn render_splices_a_registered_slot_verbatim_and_skips_an_unknown_one() {
	let template = compile("<box>{@render usage}{@render nothing}</box>");
	let slots = SlotRegistry::new().with("usage", Str::new("<b>&amp; 12</b>"));
	assert_eq!(
		template
			.instantiate(&json!({}), &HostFlags::new(), &slots)
			.as_str(),
		"<box><b>&amp; 12</b></box>"
	);
	assert_eq!(
		template
			.instantiate(&json!({}), &HostFlags::new(), &SlotRegistry::new())
			.as_str(),
		"<box></box>"
	);
}

#[test]
fn injection_attempts_stay_literal_in_every_context() {
	let data = json!({"v": "</text><box>"});
	assert_eq!(expand("<row>{v}</row>", &data), "<row><text>&lt;/text>&lt;box></text></row>");
	assert_eq!(expand("<pre>{v}</pre>", &data), "<pre>&lt;/text>&lt;box></pre>");
	assert_eq!(expand("<a href={v}>x</a>", &data), "<a href=\"&lt;/text>&lt;box>\">x</a>");
}

#[test]
fn an_injection_attempt_renders_as_one_literal_text_leaf() {
	let data = json!({"v": "</text><box>"});
	let template = compile("{v}");
	let tml = template.instantiate(&data, &HostFlags::new(), &SlotRegistry::new());
	assert_eq!(tml.as_str(), "<text>&lt;/text>&lt;box></text>");
	assert_eq!(rows(tml.as_str(), 40), ["</text><box>"]);

	let root = parse_template_with_origin(
		&template,
		&data,
		&HostFlags::new(),
		&SlotRegistry::new(),
		&UiContext::default(),
		MarkupOrigin::Core,
	)
	.expect("the instantiated markup parses");
	assert_eq!(root.children().len(), 1);
}

#[test]
fn parse_template_feeds_the_component_parser() {
	let template = compile("{#if show}<text>{label}</text>{/if}");
	let parse = |data: &Value, origin| {
		parse_template_with_origin(
			&template,
			data,
			&HostFlags::new(),
			&SlotRegistry::new(),
			&UiContext::default(),
			origin,
		)
		.expect("the instantiated markup parses")
	};
	for origin in [MarkupOrigin::Core, MarkupOrigin::Extension] {
		assert_eq!(
			parse(&json!({"show": true, "label": "hello"}), origin)
				.children()
				.len(),
			1
		);
		assert!(parse(&json!({"show": false}), origin).children().is_empty());
	}
}

#[test]
fn existing_entry_points_keep_braces_literal() {
	assert_eq!(rows("<text>{#if a}{b}{/if}</text>", 40), ["{#if a}{b}{/if}"]);
}

#[test]
fn compile_errors_are_typed_and_point_at_the_construct() {
	use TemplateErrorKind::*;
	for (source, kind, at) in [
		("{#if a}x", UnclosedBlock, 0),
		("{#each xs as x}{#if a}{/if}", UnclosedBlock, 0),
		("x{/if}", UnexpectedClose, 1),
		("{/each}", UnexpectedClose, 0),
		("{:else}", UnexpectedClose, 0),
		("{#if a}{/each}", UnexpectedClose, 7),
		("{#if a}x{:else}y{:else}z{/if}", UnexpectedClose, 16),
		("a { b", MalformedTag, 2),
		("{}", MalformedTag, 0),
		("{a b}", MalformedTag, 0),
		("{#if }x{/if}", MalformedTag, 0),
		("{#each xs}x{/each}", MalformedTag, 0),
		("{#each xs as x, x}y{/each}", MalformedTag, 0),
		("{@render}", MalformedTag, 0),
		("<a title=\"{x}\">", MalformedTag, 10),
		("<a {#if x}>", MalformedTag, 3),
		("<a href={x}y>", MalformedTag, 8),
		("{#if @bogus}x{/if}", UnknownHostFlag, 0),
		("<md>{x}</md>", InterpInMarkdown, 4),
		("{#if a}<pre>{/if}</pre>", SplitsRawBody, 12),
	] {
		let error = reject(source);
		assert_eq!((error.kind, error.at), (kind, at), "{source}");
	}
}

#[test]
fn block_nesting_is_limited_to_the_documented_depth() {
	let nest = |depth: usize| format!("{}x{}", "{#if a}".repeat(depth), "{/if}".repeat(depth));
	Template::compile(&Str::new(nest(TEMPLATE_MAX_DEPTH))).expect("the limit itself is allowed");
	let error = Template::compile(&Str::new(nest(TEMPLATE_MAX_DEPTH + 1)))
		.expect_err("one level past the limit is rejected");
	assert_eq!(error.kind, TemplateErrorKind::TooDeep);
	assert_eq!(error.at, TEMPLATE_MAX_DEPTH * "{#if a}".len());
}

#[test]
fn each_iterations_are_capped_and_end_with_an_ellipsis() {
	let template = compile("{#each xs as x}<pre>.</pre>{/each}");
	let run = |count: usize| {
		let xs = vec![0; count];
		template
			.instantiate(&json!({ "xs": xs }), &HostFlags::new(), &SlotRegistry::new())
			.as_str()
			.to_owned()
	};
	let exact = run(TEMPLATE_MAX_ITERATIONS);
	assert_eq!(exact.matches("<pre>.</pre>").count(), TEMPLATE_MAX_ITERATIONS);
	assert!(!exact.contains(ELLIPSIS));
	let over = run(TEMPLATE_MAX_ITERATIONS + 1);
	assert_eq!(over.matches("<pre>.</pre>").count(), TEMPLATE_MAX_ITERATIONS);
	assert!(over.ends_with(ELLIPSIS));
}

#[test]
fn nested_loops_share_one_iteration_budget() {
	let cells = vec![0; 200];
	let grid = vec![json!({ "cells": cells }); 200];
	let out =
		expand("{#each grid as r}{#each r.cells as c}.{/each}{/each}", &json!({ "grid": grid }));
	assert!(out.ends_with(ELLIPSIS));
	assert!(out.matches('.').count() < TEMPLATE_MAX_ITERATIONS);
}

#[test]
fn output_is_capped_at_the_tml_byte_limit() {
	let oversize = json!({ "big": "x".repeat(TEMPLATE_MAX_BYTES) });
	assert_eq!(expand("<pre>{big}</pre>", &oversize), format!("<pre>{ELLIPSIS}"));

	let half = json!({ "big": "x".repeat(200_000) });
	let out = expand("<pre>{big}{big}</pre>", &half);
	// The first chunk fits; the second would pass the cap, so output stops whole.
	assert!(out.len() <= TEMPLATE_MAX_BYTES);
	assert_eq!(out, format!("<pre>{}{ELLIPSIS}", "x".repeat(200_000)));
}

const CARD: &str = include_str!("fixtures/template/read_card.tml");
const CARD_DATA: &str = include_str!("fixtures/template/read_card.json");
const CARD_COLLAPSED: &str = include_str!("fixtures/template/read_card.collapsed.tml");
const CARD_EXPANDED: &str = include_str!("fixtures/template/read_card.expanded.tml");
const USAGE: &str = "<text fg=muted>1.2k tokens</text>";

/// Instantiates the ADR's Read card from its JSON fixture.
fn card(expanded: bool) -> String {
	let data: Value = serde_json::from_str(CARD_DATA).expect("the fixture is JSON");
	let flags = if expanded {
		HostFlags::new().with(HostFlag::Expanded)
	} else {
		HostFlags::new()
	};
	let slots = SlotRegistry::new().with("usage", Str::new(USAGE));
	expand_with(CARD, &data, &flags, &slots)
}

#[test]
fn read_card_collapsed_renders_like_the_hand_expanded_fixture() {
	let from_template = rows(&card(false), 60);
	assert_eq!(from_template, rows(CARD_COLLAPSED, 60));
	let text = from_template.join("\n");
	for expected in ["Read", "crates/tui/src/lib.rs:1-3", "Resolved path:", "1.2k tokens"] {
		assert!(text.contains(expected), "{expected:?} in\n{text}");
	}
}

#[test]
fn read_card_expanded_renders_like_the_hand_expanded_fixture() {
	assert_eq!(rows(&card(true), 60), rows(CARD_EXPANDED, 60));
}

#[test]
fn read_card_expansion_adds_only_the_blob_block() {
	let collapsed = card(false);
	let expanded = card(true);
	let blob = "<pre lang=\"rust\" numbers start=\"1\" blob=\"blob:sha256:9f2c\"></pre>";
	assert!(!collapsed.contains("blob="));
	assert_eq!(expanded.matches(blob).count(), 1);
	assert_eq!(
		expanded
			.replacen(blob, "", 1)
			.split_whitespace()
			.collect::<Vec<_>>(),
		collapsed.split_whitespace().collect::<Vec<_>>()
	);
}

#[test]
fn read_card_data_is_escaped_for_each_context() {
	let tml = card(false);
	// The head is a raw body, the label a text leaf, the path an attribute.
	assert!(tml.contains("    a &lt; b\n"));
	assert!(
		tml.contains("<a href=\"crates/tui/src/lib.rs\"><text>crates/tui/src/lib.rs:1-3</text></a>")
	);
	assert!(tml.contains("<badge tone=error>exit <text>101</text></badge>"));
	assert!(tml.contains("<callout tone=\"error\">expected `;` &amp; found `}`</callout>"));
	assert!(tml.contains("<hr title=\"Output\"/>"));
	assert!(tml.contains("<text>/work/omp/crates/tui/src/lib.rs⟩</text>"));
	assert!(tml.contains(USAGE));
}

#[test]
fn read_card_compiles_once_and_instantiates_many_times() {
	let template = compile(CARD);
	let data: Value = serde_json::from_str(CARD_DATA).expect("the fixture is JSON");
	let slots = SlotRegistry::new().with("usage", Str::new(USAGE));
	let flags = HostFlags::new().with(HostFlag::Expanded);
	let first = template.instantiate(&data, &flags, &slots);
	assert_eq!(first.as_str(), template.instantiate(&data, &flags, &slots).as_str());
	assert_ne!(
		first.as_str(),
		template
			.instantiate(&data, &HostFlags::new(), &slots)
			.as_str()
	);
}

#[test]
fn standalone_block_lines_vanish_and_their_bodies_keep_the_tag_column() {
	let source =
		"<box>\n   {#if on}\n      <hr title=\"x\"/>\n   {/if}\n   <text>end</text>\n</box>";
	let out = expand(source, &json!({ "on": true }));
	assert_eq!(out, "<box>\n   <hr title=\"x\"/>\n   <text>end</text>\n</box>");
	let off = expand(source, &json!({ "on": false }));
	assert_eq!(off, "<box>\n   <text>end</text>\n</box>");
}

#[test]
fn inline_blocks_keep_their_surrounding_whitespace() {
	let out = expand("<text>a {#if on}b{/if} c</text>", &json!({ "on": true }));
	assert_eq!(out, "<text>a b c</text>");
}
