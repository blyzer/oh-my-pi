//! ADR 0061 E1 spike: can a Director continue a flow from a typed journal
//! entry?
//!
//! Spike only; nothing here is product code. `GateLoop` is the shape R4 would
//! add next to `directors::evalgate::Evalgate`. It is test-local so the
//! repository's Director set is unchanged.
//!
//! Gates, frozen before the first run (see
//! `docs/research/adr0061-e1-director-spike.md`):
//!
//! - G1: continues across a prose-only yield while the latest typed outcome is
//!   not done.
//! - G2: stops when the latest typed outcome is done, and does not re-arm.
//! - G3: fails safe. Malformed, foreign-flow, wrong-tool or prose "entries"
//!   never count, and a flow that never reports done is bounded.
//! - G4: survives a resume that rebuilds the stack from the DOM alone.
//! - G5: coexists with the other owners of the Loop slot and with a pending
//!   user question.
//! - G6 (host-written entry) cannot be tested from this crate: the note cites
//!   the code that shows no bridge handler writes to the session today.

use omp_agent::{
	BindValue, Director, DirectorCx, DirectorEffect, DirectorStack, LoopDecision, Slot, TurnView,
	Verdict, directors::goal::Goal, state_int, state_str, turn_settled_successfully,
};
use omp_core::Str;
use omp_dom::{Dom, Handle, KnownTag, Node, PropId, PropKey, Tag, Value};

use crate::harness::{Call, Harness};

const ID: &str = "evalgate_spike";
const FLOW: &str = "inbox-routing";
const TOOL: &str = "eval";
const CLAIMS: &[Slot] = &[Slot::Mode, Slot::Loop];
/// Continuations allowed without a new gate round before the Director stops.
const MAX_IDLE: i64 = 2;

/// One typed outcome of the host gate, as the eval cell returned it.
#[derive(Debug, PartialEq, Eq)]
struct GateEntry {
	flow:  String,
	round: i64,
	done:  bool,
}

/// Reads the typed entry from one settled `eval` call, or `None` when the call
/// is not an `ok` eval call or its outcome is not exactly the typed shape.
fn gate_entry(dom: &Dom, call: Handle) -> Option<GateEntry> {
	let node = dom.get(call)?;
	if !matches!(&node.tag, Tag::Custom(name) if name == TOOL)
		|| node
			.prop(&PropKey::from(PropId::Status))
			.and_then(Value::as_str)
			!= Some("ok")
	{
		return None;
	}
	dom.children(call).iter().copied().find_map(|child| {
		let result = dom.get(child)?;
		if result.tag != Tag::Known(KnownTag::Result) {
			return None;
		}
		let Some(Value::Json(raw)) = result.prop(&PropKey::from(PropId::Outcome)) else {
			return None;
		};
		let outcome: serde_json::Value = serde_json::from_str(raw.get()).ok()?;
		let entry = outcome.get("value")?.get("evalgate")?;
		Some(GateEntry {
			flow:  entry.get("flow")?.as_str()?.to_owned(),
			round: entry.get("round")?.as_i64()?,
			done:  entry.get("done")?.as_bool()?,
		})
	})
}

/// Newest typed entry for `flow` across every turn, so a prose-only final turn
/// still sees the outcome recorded by an earlier one.
fn latest_entry(dom: &Dom, flow: &str) -> Option<GateEntry> {
	dom.children(dom.body()).iter().rev().find_map(|&turn| {
		dom.children(turn)
			.iter()
			.rev()
			.find_map(|&call| gate_entry(dom, call).filter(|entry| entry.flow == flow))
	})
}

/// Continues while the latest recorded gate outcome says not done.
struct GateLoop {
	flow:       String,
	max_rounds: i64,
	rounds:     i64,
	last_round: i64,
	idle:       i64,
}

impl GateLoop {
	fn new(flow: &str, max_rounds: i64) -> Self {
		Self { flow: flow.to_owned(), max_rounds, rounds: 0, last_round: -1, idle: 0 }
	}

	fn from_node(node: &Node) -> Self {
		let flow = state_str(node, "flow").map_or_else(String::new, |flow| flow.to_string());
		let mut director = Self::new(&flow, state_int(node, "max_rounds").unwrap_or(0));
		director.rounds = state_int(node, "rounds").unwrap_or(0);
		director.last_round = state_int(node, "last_round").unwrap_or(-1);
		director.idle = state_int(node, "idle").unwrap_or(0);
		director
	}
}

impl Director for GateLoop {
	fn id(&self) -> &str {
		ID
	}

	fn claims(&self) -> &[Slot] {
		CLAIMS
	}

	fn state(&self) -> Vec<(Str, BindValue)> {
		vec![
			(Str::new_static("flow"), BindValue::Str(Str::new(self.flow.clone()))),
			(Str::new_static("max_rounds"), BindValue::Int(self.max_rounds)),
			(Str::new_static("rounds"), BindValue::Int(self.rounds)),
			(Str::new_static("last_round"), BindValue::Int(self.last_round)),
			(Str::new_static("idle"), BindValue::Int(self.idle)),
		]
	}

	fn evaluate(&self, dom: &Dom, _cx: &DirectorCx<'_>, _turn: &TurnView) -> DirectorEffect {
		let Some(entry) = latest_entry(dom, &self.flow) else {
			return DirectorEffect::new(Verdict::Pass);
		};
		if entry.done {
			return DirectorEffect::new(Verdict::Done).with_aside("Evalgate flow is done.");
		}
		if self.rounds >= self.max_rounds {
			return DirectorEffect::new(Verdict::Done).with_aside("Evalgate round cap reached.");
		}
		let idle = if entry.round == self.last_round {
			self.idle + 1
		} else {
			0
		};
		if idle >= MAX_IDLE {
			return DirectorEffect::new(Verdict::Done)
				.with_aside("No new gate round was recorded after the reminder.");
		}
		// Same test autoresearch uses: never self-prompt over a waiting question.
		let pending_user_input =
			!dom.children(dom.queues()).is_empty() && dom.count("queues prompt").unwrap_or(0) > 0;
		if pending_user_input {
			return DirectorEffect::new(Verdict::Pass);
		}
		DirectorEffect::new(Verdict::Continue {
			reminder: Some(Str::new_static(
				"The latest recorded gate outcome is not done. Run the next round.",
			)),
		})
		.with_update("rounds", BindValue::Int(self.rounds + 1))
		.with_update("last_round", BindValue::Int(entry.round))
		.with_update("idle", BindValue::Int(idle))
	}
}

fn engaged(max_rounds: i64) -> Harness {
	let mut world = Harness::new();
	world.register(ID, |node| Box::new(GateLoop::from_node(node)));
	world.engage(GateLoop::new(FLOW, max_rounds));
	world
}

/// A cell that called the host op and returned its typed result.
fn gate(round: i64, done: bool) -> Call<'static> {
	Call::new(TOOL, serde_json::json!({"code": "return evalgate(flow).gate(change)"})).with_outcome(
		serde_json::json!({
			"value": {"evalgate": {"flow": FLOW, "round": round, "decision": "revert", "done": done}}
		}),
	)
}

/// A cell that never called the op and returns the same shape by itself.
fn forged(round: i64, done: bool) -> Call<'static> {
	Call::new(TOOL, serde_json::json!({"code": "return {evalgate: {flow, round, done}}"}))
		.with_outcome(serde_json::json!({
			"value": {"evalgate": {"flow": FLOW, "round": round, "done": done}}
		}))
}

const fn is_continue(decision: &LoopDecision) -> bool {
	matches!(decision, LoopDecision::Continue { .. })
}

#[test]
fn g1_continues_on_a_prose_only_yield_while_the_latest_outcome_is_not_done() {
	let mut world = engaged(8);
	assert!(is_continue(&world.turn("", &[gate(1, false)], 5)));
	// The model now tries to stop with prose only. The recorded outcome decides.
	assert!(is_continue(&world.turn("I believe the work is finished.", &[], 5)));
	assert_eq!(world.state_int(ID, "rounds"), Some(2));
	assert!(world.active().contains(&ID));
}

#[test]
fn g1_journals_a_reminder_that_names_the_next_step() {
	let mut world = engaged(8);
	world.turn("", &[gate(1, false)], 5);
	assert!(
		world
			.developer_texts()
			.iter()
			.any(|text| text.contains("not done") && text.contains("next round")),
		"the continuation reminder is journaled as a developer message"
	);
}

#[test]
fn g2_stops_when_the_latest_outcome_is_done_and_does_not_rearm() {
	let mut world = engaged(8);
	assert!(is_continue(&world.turn("", &[gate(1, false)], 5)));
	assert_eq!(world.turn("", &[gate(2, true)], 5), LoopDecision::Yield);
	assert!(!world.active().contains(&ID), "a finished flow releases the Loop slot");
	assert_eq!(world.turn("anything else?", &[], 5), LoopDecision::Yield);
}

#[test]
fn g2_the_newest_entry_wins_in_both_directions() {
	let mut reopened = engaged(8);
	reopened.observe_only("", &[gate(1, true)], 1);
	reopened.observe_only("", &[gate(2, false)], 1);
	assert!(is_continue(&reopened.turn("", &[], 1)), "a later not-done entry reopens the flow");

	let mut finished = engaged(8);
	finished.observe_only("", &[gate(1, false)], 1);
	finished.observe_only("", &[gate(2, true)], 1);
	assert_eq!(finished.turn("", &[], 1), LoopDecision::Yield);
}

#[test]
fn g3_malformed_foreign_and_prose_entries_never_count() {
	let mut world = engaged(8);
	let outcome = |value: serde_json::Value| serde_json::json!({ "value": value });
	world.observe_only(
		"",
		&[
			// done is a string, not a bool
			Call::new(TOOL, serde_json::json!({})).with_outcome(outcome(
				serde_json::json!({"evalgate": {"flow": FLOW, "round": 1, "done": "false"}}),
			)),
			// another flow
			Call::new(TOOL, serde_json::json!({})).with_outcome(outcome(
				serde_json::json!({"evalgate": {"flow": "other", "round": 1, "done": false}}),
			)),
			// right shape, wrong tool
			Call::new("bash", serde_json::json!({})).with_outcome(outcome(
				serde_json::json!({"evalgate": {"flow": FLOW, "round": 1, "done": false}}),
			)),
			// right shape, not under `value`
			Call::new(TOOL, serde_json::json!({})).with_outcome(
				serde_json::json!({"evalgate": {"flow": FLOW, "round": 1, "done": false}}),
			),
			// round missing
			Call::new(TOOL, serde_json::json!({}))
				.with_outcome(outcome(serde_json::json!({"evalgate": {"flow": FLOW, "done": false}}))),
		],
		1,
	);
	assert_eq!(
		world.turn("evalgate flow=inbox-routing done=false", &[], 1),
		LoopDecision::Yield,
		"nothing above is a typed entry, and assistant prose is never evidence"
	);
	assert_eq!(world.state_int(ID, "rounds"), Some(0));
	// The reader is live: one well-formed entry now continues the flow.
	world.observe_only("", &[gate(1, false)], 1);
	assert!(is_continue(&world.turn("", &[], 1)));
}

#[test]
fn g3_a_cell_that_returns_the_same_shape_is_indistinguishable_from_the_op() {
	// Known limit of reading the eval result: the journal holds the cell's return
	// value, not proof that the host op produced it. Only the call input differs.
	let mut world = engaged(8);
	assert!(is_continue(&world.turn("", &[forged(1, false)], 1)));
	// Forging `done` can only end the loop early, which costs the forger the loop.
	assert_eq!(world.turn("", &[forged(2, true)], 1), LoopDecision::Yield);
}

#[test]
fn g3_a_flow_that_never_reports_done_is_bounded_by_the_round_cap() {
	let mut world = engaged(3);
	for round in 1..=3 {
		assert!(is_continue(&world.turn("", &[forged(round, false)], 1)));
	}
	assert_eq!(world.state_int(ID, "rounds"), Some(3));
	assert_eq!(world.turn("", &[forged(4, false)], 1), LoopDecision::Yield);
	assert!(!world.active().contains(&ID));
}

#[test]
fn g3_a_model_that_ignores_the_reminder_is_released_after_two_idle_yields() {
	let mut world = engaged(8);
	assert!(is_continue(&world.turn("", &[gate(1, false)], 1)));
	assert!(is_continue(&world.turn("still thinking", &[], 1)));
	assert_eq!(world.turn("still thinking", &[], 1), LoopDecision::Yield);
	assert!(!world.active().contains(&ID));
}

#[test]
fn g4_counters_survive_a_stack_rebuilt_from_the_dom() {
	let mut world = engaged(8);
	assert!(is_continue(&world.turn("", &[gate(1, false)], 1)));
	world.stack = DirectorStack::from_dom(world.session.dom(), &world.registry);
	assert!(world.active().contains(&ID));
	assert_eq!(world.state_str(ID, "flow").as_deref(), Some(FLOW));
	assert!(is_continue(&world.turn("resumed", &[], 1)));
	assert_eq!(world.state_int(ID, "rounds"), Some(2));
	assert_eq!(world.state_int(ID, "idle"), Some(1));
}

#[test]
fn g5_queues_behind_goal_for_the_loop_slot_and_is_promoted_when_it_completes() {
	let mut world = Harness::new();
	world.register(ID, |node| Box::new(GateLoop::from_node(node)));
	world.engage(Goal::new("finish first", None));
	world.engage(GateLoop::new(FLOW, 3));
	assert_eq!(world.queued(), vec![ID]);
	world.turn("", &[Call::new("goal", serde_json::json!({"op": "complete"}))], 4);
	assert_eq!(world.active(), vec![ID]);
	assert!(world.queued().is_empty());
}

#[test]
fn g5_passes_while_a_user_question_is_pending() {
	let mut world = engaged(8);
	world.add_pending_ask();
	assert_eq!(world.turn("", &[gate(1, false)], 1), LoopDecision::Yield);
	assert!(world.active().contains(&ID), "the engagement is held, not dropped");
}

#[test]
fn the_harness_settled_eval_call_satisfies_the_authenticated_shape_check() {
	let mut world = engaged(8);
	world.observe_only("", &[gate(1, false)], 1);
	let dom = world.session.dom();
	let turn = *dom.children(dom.body()).last().expect("turn");
	assert!(turn_settled_successfully(dom, turn, TOOL));
}
