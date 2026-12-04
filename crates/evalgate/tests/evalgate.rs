//! ADR 0061 slice R0: the pure gate, pinned to `OMPv1` `ratchet.ts` at
//! `c308970263`.
#![allow(
	clippy::suboptimal_flops,
	reason = "fixtures favour readable arithmetic over fused rounding"
)]

use std::collections::BTreeMap;

use omp_core::Str;
use omp_evalgate::{
	CaseMeans, DEFAULT_TEST_FRACTION, Decision, Direction, FlowState, GateError, GateOutcome, Goal,
	Mulberry32, PlanError, Reason, Row, RowError, SplitError, Stop, Variant, VariantData, Verdict,
	Warning, mean_and_half, paired, paired_delta, split_cases, t_critical,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Reps per case in every fixture flow.
const REPS: u32 = 2;
/// Vectors produced by `tests/golden/generate.ts` from the upstream functions.
const GOLDEN: &str = include_str!("golden/ratchet-c308970263.json");

#[derive(Deserialize)]
struct Golden {
	mulberry32:    Vec<PrngVector>,
	split:         Vec<SplitVector>,
	mean_and_half: Vec<SummaryVector>,
	paired:        Vec<PairedVector>,
}

#[derive(Deserialize)]
struct PrngVector {
	seed: u32,
	bits: Vec<String>,
}

#[derive(Deserialize)]
struct SplitVector {
	cases:         Vec<(String, String)>,
	test_fraction: String,
	seed:          u32,
	train:         Vec<String>,
	test:          Vec<String>,
}

#[derive(Deserialize)]
struct SummaryVector {
	values: Vec<String>,
	n:      usize,
	mean:   Option<String>,
	half:   Option<String>,
}

#[derive(Deserialize)]
struct PairedVector {
	ids:       Vec<String>,
	candidate: Vec<(String, String)>,
	reference: Vec<(String, String)>,
	direction: Direction,
	n:         usize,
	mean:      Option<String>,
	half:      Option<String>,
	verdict:   Verdict,
}

fn golden() -> Golden {
	serde_json::from_str(GOLDEN).expect("golden vectors parse")
}

fn float(bits: &str) -> f64 {
	f64::from_bits(u64::from_str_radix(bits, 16).expect("hex bit pattern"))
}

fn bits(value: f64) -> String {
	format!("{:016x}", value.to_bits())
}

fn tagged_cases(count: usize, tags: &[&'static str]) -> Vec<(String, &'static str)> {
	(0..count)
		.map(|index| (format!("case-{index:02}"), tags[index % tags.len()]))
		.collect()
}

fn pairs<'a>(cases: &'a [(String, &'static str)]) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
	cases.iter().map(|(id, tag)| (id.as_str(), *tag))
}

fn names(ids: &[Str]) -> Vec<String> {
	ids.iter().map(|id| id.as_str().to_owned()).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
	Train,
	Test,
}

/// A flow with goal `score`, the given guardrails, two reps and ten cases split
/// by seed 7.
fn flow(hold: &[&str]) -> FlowState {
	let mut state = FlowState::new();
	let hold = hold.iter().map(Str::new).collect();
	state.set_goal(Goal::new(Str::new("score"), None, hold, BTreeMap::new()).expect("goal"));
	state.set_reps(REPS).expect("reps");
	let cases = tagged_cases(10, &["easy", "hard"]);
	state
		.split_cases(pairs(&cases), DEFAULT_TEST_FRACTION, 7)
		.expect("split");
	state
}

/// Rows for every (case, rep) of the flow's split; `row` gives each row's
/// fields.
fn run(state: &FlowState, row: impl Fn(Side, usize) -> Value) -> VariantData {
	let mut rows = Vec::new();
	for (side, ids) in [(Side::Train, state.train_ids()), (Side::Test, state.test_ids())] {
		for (index, id) in ids.iter().enumerate() {
			for rep in 0..REPS {
				let mut value = row(side, index);
				value["prompt_id"] = json!(id.as_str());
				value["rep"] = json!(rep);
				rows.push(Row::parse(&value, None).expect("row"));
			}
		}
	}
	VariantData { rows, errors: Vec::new(), traces: Vec::new() }
}

/// Scores with a small per-case jitter, shifted per side.
fn scored(base: f64, train_shift: f64, test_shift: f64) -> impl Fn(Side, usize) -> Value {
	move |side, index| {
		let shift = if side == Side::Train {
			train_shift
		} else {
			test_shift
		};
		let jitter = 0.01 * (index % 3) as f64;
		json!({ "grade": { "score": base + jitter + shift } })
	}
}

/// [`scored`] plus a `latency_s` field around `latency`.
fn timed(
	base: f64,
	train_shift: f64,
	test_shift: f64,
	latency: f64,
) -> impl Fn(Side, usize) -> Value {
	let score = scored(base, train_shift, test_shift);
	move |side, index| {
		let mut value = score(side, index);
		value["latency_s"] = json!(latency + 0.1 * (index % 2) as f64);
		value
	}
}

/// A flow with its baseline gated, and the baseline's rows.
fn baseline(hold: &[&str], row: impl Fn(Side, usize) -> Value) -> (FlowState, VariantData) {
	let mut state = flow(hold);
	let data = run(&state, row);
	let outcome = state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("baseline gates");
	assert_eq!(outcome.round.decision, Decision::Baseline);
	(state, data)
}

fn v(round: u32) -> Variant {
	format!("v{round}").parse().expect("variant name")
}

/// Gates candidate `v<round>` built from `row` against `reference`.
fn gate(
	state: &mut FlowState,
	round: u32,
	row: impl Fn(Side, usize) -> Value,
	reference: &VariantData,
) -> GateOutcome {
	let data = run(state, row);
	state
		.gate(v(round), "change", &data, Some(reference))
		.expect("gate")
}

#[test]
fn test_trace_with_a_path_or_unknown_name_is_rejected() {
	let mut state = flow(&[]);
	for leaked in [
		format!("traces/{}_rep0.json", state.test_ids()[0]),
		format!("{}_rep0.JSON", state.test_ids()[0]),
		"notes.txt".to_owned(),
		"unknown_rep0.json".to_owned(),
		"_rep0.json".to_owned(),
		"traces/unknown_rep0.json".to_owned(),
	] {
		let mut data = run(&state, scored(0.5, 0.0, 0.0));
		let file = Str::new(leaked);
		data.traces.push(file.clone());
		assert_eq!(
			state.gate(Variant::BASELINE, "baseline", &data, None),
			Err(GateError::UnverifiableTrace { variant: Variant::BASELINE, file })
		);
	}
}

#[test]
fn train_traces_stay_accepted_beside_the_membership_check() {
	let mut state = flow(&[]);
	let mut data = run(&state, scored(0.5, 0.0, 0.0));
	for id in state.train_ids() {
		for rep in 0..REPS {
			data.traces.push(Str::new(format!("{id}_rep{rep}.json")));
		}
	}
	state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("every train transcript is accepted");
}

#[test]
fn test_trace_takes_precedence_over_unverifiable_trace() {
	let mut state = flow(&[]);
	let mut data = run(&state, scored(0.5, 0.0, 0.0));
	data.traces.push(Str::new("unknown_rep0.json"));
	let leaked = Str::new(format!("{}_rep0.json", state.test_ids()[0]));
	data.traces.push(leaked.clone());
	assert_eq!(
		state.gate(Variant::BASELINE, "baseline", &data, None),
		Err(GateError::TestTrace { variant: Variant::BASELINE, count: 1, file: leaked })
	);
}

#[test]
fn test_non_finite_cost_is_rejected() {
	let row = json!({ "prompt_id": "a", "grade": true });
	for cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
		assert_eq!(
			Row::parse(&row, Some(cost)),
			Err(RowError::NonFiniteCost { prompt_id: Str::new("a") })
		);
	}
	let priced = Row::parse(&row, Some(0.25)).expect("finite cost parses");
	assert_eq!(priced.metric("cost_usd"), Some(0.25));
}

#[test]
fn mulberry32_matches_upstream_vectors() {
	let vectors = golden().mulberry32;
	assert!(!vectors.is_empty());
	for vector in vectors {
		let mut random = Mulberry32::new(vector.seed);
		let actual: Vec<String> = vector
			.bits
			.iter()
			.map(|_| bits(random.next_f64()))
			.collect();
		assert_eq!(actual, vector.bits, "seed {}", vector.seed);
	}
}

#[test]
fn split_is_deterministic_for_a_seed() {
	let vectors = golden().split;
	assert!(!vectors.is_empty());
	for vector in vectors {
		let cases = || {
			vector
				.cases
				.iter()
				.map(|(id, tag)| (id.as_str(), tag.as_str()))
		};
		let fraction = float(&vector.test_fraction);
		let first = split_cases(cases(), fraction, vector.seed).expect("split");
		let second = split_cases(cases(), fraction, vector.seed).expect("split");
		assert_eq!(first, second);
		assert_eq!(names(first.train()), vector.train, "train, seed {}", vector.seed);
		assert_eq!(names(first.test()), vector.test, "test, seed {}", vector.seed);
		assert_eq!(first.seed(), vector.seed);
	}
}

#[test]
fn split_is_stratified_by_tag() {
	let cases = tagged_cases(10, &["easy", "hard"]);
	for seed in [1, 7, 42, 2024] {
		let split = split_cases(pairs(&cases), DEFAULT_TEST_FRACTION, seed).expect("split");
		for tag in ["easy", "hard"] {
			let held_out = split
				.test()
				.iter()
				.filter(|id| {
					cases
						.iter()
						.any(|(case, case_tag)| case.as_str() == id.as_str() && *case_tag == tag)
				})
				.count();
			assert_eq!(held_out, 2, "seed {seed}, tag {tag}: round(5 * 0.4) of each tag is held out");
		}
		assert_eq!(split.train().len() + split.test().len(), 10);
	}
}

#[test]
fn split_refuses_fewer_than_four_cases() {
	let cases = tagged_cases(3, &[""]);
	assert_eq!(
		split_cases(pairs(&cases), DEFAULT_TEST_FRACTION, 1),
		Err(SplitError::TooFewCases { cases: 3 })
	);
	let enough = tagged_cases(4, &[""]);
	assert!(split_cases(pairs(&enough), DEFAULT_TEST_FRACTION, 1).is_ok());
}

#[test]
fn split_refuses_after_baseline() {
	let (mut state, _) = baseline(&[], scored(0.5, 0.0, 0.0));
	let before = state.clone();
	let cases = tagged_cases(10, &["easy", "hard"]);
	let refused = state
		.split_cases(pairs(&cases), DEFAULT_TEST_FRACTION, 99)
		.cloned();
	assert_eq!(refused, Err(SplitError::Frozen));
	assert_eq!(state, before);
}

#[test]
fn split_moves_one_case_when_a_side_is_empty() {
	// Five tags of one case each: every bucket rounds to the same side.
	let cases = tagged_cases(5, &["t0", "t1", "t2", "t3", "t4"]);
	let low = split_cases(pairs(&cases), 0.4, 1).expect("split");
	assert_eq!((low.train().len(), low.test().len()), (4, 1));
	let high = split_cases(pairs(&cases), 0.6, 1).expect("split");
	assert_eq!((high.train().len(), high.test().len()), (1, 4));
}

#[test]
fn half_width_uses_t_table_then_1_96() {
	assert_eq!(t_critical(1), 12.706);
	assert_eq!(t_critical(30), 2.042);
	assert_eq!(t_critical(31), 1.96);
	assert_eq!(t_critical(0), 1.96);
	for (count, critical) in [(31_u32, 2.042), (32, 1.96)] {
		let values: Vec<f64> = (0..count).map(|index| f64::from(index % 5)).collect();
		let summary = mean_and_half(&values);
		let mean = summary.mean.expect("mean");
		let squares: f64 = values
			.iter()
			.map(|value| (value - mean) * (value - mean))
			.sum();
		let n = f64::from(count);
		assert_eq!(summary.half, Some(critical * (squares / (n - 1.0) / n).sqrt()), "{count} values");
	}
	assert_eq!(mean_and_half(&[0.5]).half, None);
	assert_eq!(mean_and_half(&[]).mean, None);
	let vectors = golden().mean_and_half;
	assert!(!vectors.is_empty());
	for vector in vectors {
		let values: Vec<f64> = vector.values.iter().map(|value| float(value)).collect();
		let summary = mean_and_half(&values);
		assert_eq!(summary.n, vector.n);
		assert_eq!(summary.mean.map(bits), vector.mean, "mean of {} values", vector.n);
		assert_eq!(summary.half.map(bits), vector.half, "half-width of {} values", vector.n);
	}
}

#[test]
fn paired_verdict_up_down_flat_at_the_boundary() {
	assert_eq!(paired_delta(&[0.5, 0.5], Direction::Higher).verdict, Verdict::Up);
	assert_eq!(paired_delta(&[-0.5, -0.5], Direction::Higher).verdict, Verdict::Down);
	// Zero gain with zero noise sits exactly on the boundary: flat, neither up nor
	// down.
	assert_eq!(paired_delta(&[0.0, 0.0], Direction::Higher).verdict, Verdict::Flat);
	// A gain inside its own half-width is flat.
	assert_eq!(paired_delta(&[0.0, 2.0], Direction::Higher).verdict, Verdict::Flat);
	// One pair has no half-width, so it never leaves flat.
	assert_eq!(paired_delta(&[5.0], Direction::Higher).verdict, Verdict::Flat);
	let vectors = golden().paired;
	assert!(!vectors.is_empty());
	for vector in vectors {
		let means = |values: &[(String, String)]| {
			let mut means = CaseMeans::default();
			for (id, value) in values {
				means.insert(id, "score", float(value));
			}
			means
		};
		let ids: Vec<Str> = vector.ids.iter().map(Str::new).collect();
		let delta = paired(
			&means(&vector.candidate),
			&means(&vector.reference),
			&ids,
			"score",
			vector.direction,
		);
		assert_eq!(delta.summary.n, vector.n, "{:?}", vector.ids);
		assert_eq!(delta.summary.mean.map(bits), vector.mean, "{:?}", vector.ids);
		assert_eq!(delta.summary.half.map(bits), vector.half, "{:?}", vector.ids);
		assert_eq!(delta.verdict, vector.verdict, "{:?}", vector.ids);
	}
}

#[test]
fn lower_is_better_for_cost_and_latency_by_default() {
	assert_eq!(Direction::default_for("cost_usd"), Direction::Lower);
	assert_eq!(Direction::default_for("latency_s"), Direction::Lower);
	assert_eq!(Direction::default_for("score"), Direction::Higher);
	let goal = Goal::new(
		Str::new("cost_usd"),
		None,
		vec![Str::new("latency_s"), Str::new("score")],
		BTreeMap::new(),
	)
	.expect("goal");
	assert_eq!(goal.direction(), Direction::Lower);
	assert_eq!(goal.direction_of("latency_s"), Direction::Lower);
	assert_eq!(goal.direction_of("score"), Direction::Higher);
	let overridden = Goal::new(
		Str::new("score"),
		None,
		vec![Str::new("latency_s")],
		BTreeMap::from([(Str::new("latency_s"), Direction::Higher)]),
	)
	.expect("goal");
	assert_eq!(overridden.direction_of("latency_s"), Direction::Higher);
	// A lower-is-better metric that grew is a regression.
	assert_eq!(paired_delta(&[0.5, 0.5], Direction::default_for("cost_usd")).verdict, Verdict::Down);
}

#[test]
fn errored_only_slots_force_rerun() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let mut candidate = run(&state, scored(0.5, 0.2, 0.2));
	let lost = candidate.rows.remove(0);
	let error = json!({ "prompt_id": lost.prompt_id(), "rep": lost.rep(), "error": "timeout" });
	candidate
		.errors
		.push(Row::parse(&error, None).expect("error row"));
	let outcome = state
		.gate(v(1), "change", &candidate, Some(&base))
		.expect("gate");
	assert_eq!(outcome.round.decision, Decision::Rerun);
	assert_eq!(outcome.round.reason, Reason::ErroredOnlyRerun);
	assert_eq!(outcome.errored_only, 1);
	assert_eq!(state.flat_rounds(), 0);
	// Gating the same variant again, now complete, replaces the rerun round.
	let outcome = gate(&mut state, 1, scored(0.5, 0.2, 0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Keep);
	assert_eq!(state.rounds().len(), 2);
}

#[test]
fn decision_guardrail_regressed_reverts() {
	let (mut state, base) = baseline(&["latency_s"], timed(0.5, 0.0, 0.0, 1.0));
	let outcome = gate(&mut state, 1, timed(0.5, 0.2, 0.2, 2.0), &base);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(outcome.round.reason, Reason::GuardrailRegressed);
	assert_eq!(outcome.regressed, vec![Str::new("latency_s")]);
	assert_eq!(state.best().map(|best| best.variant), Some(Variant::BASELINE));
}

#[test]
fn decision_target_regressed_reverts() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let outcome = gate(&mut state, 1, scored(0.5, -0.2, -0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(outcome.round.reason, Reason::TargetRegressed);
}

#[test]
fn decision_keep_needs_train_and_test_up() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let outcome = gate(&mut state, 1, scored(0.5, 0.2, 0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Keep);
	assert_eq!(outcome.round.reason, Reason::Keep);
	assert_eq!(outcome.deltas["score"].train.verdict, Verdict::Up);
	assert_eq!(outcome.deltas["score"].test.verdict, Verdict::Up);
	assert_eq!(state.best().map(|best| best.variant), Some(v(1)));
	assert_eq!(state.flat_rounds(), 0);
}

#[test]
fn decision_overfit_suspect_reverts() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let outcome = gate(&mut state, 1, scored(0.5, 0.2, 0.0), &base);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(outcome.round.reason, Reason::OverfitSuspect);
}

#[test]
fn decision_test_up_train_flat_reruns() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let outcome = gate(&mut state, 1, scored(0.5, 0.0, 0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Rerun);
	assert_eq!(outcome.round.reason, Reason::TestUpTrainFlat);
}

#[test]
fn decision_no_change_outside_noise_reverts() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	let outcome = gate(&mut state, 1, scored(0.5, 0.0, 0.0), &base);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(outcome.round.reason, Reason::NoChangeOutsideNoise);
}

#[test]
fn unmeasured_guardrail_refuses_and_records_nothing() {
	let mut state = flow(&["latency_s"]);
	let before = state.clone();
	let data = run(&state, scored(0.5, 0.0, 0.0));
	assert_eq!(
		state.gate(Variant::BASELINE, "baseline", &data, None),
		Err(GateError::UnmeasuredGuardrail {
			metric:  Str::new("latency_s"),
			variant: Variant::BASELINE,
		})
	);
	assert_eq!(state, before);

	let (mut state, base) = baseline(&["latency_s"], timed(0.5, 0.0, 0.0, 1.0));
	let before = state.clone();
	let data = run(&state, scored(0.5, 0.2, 0.2));
	assert_eq!(
		state.gate(v(1), "change", &data, Some(&base)),
		Err(GateError::UnmeasuredGuardrail { metric: Str::new("latency_s"), variant: v(1) })
	);
	assert_eq!(state, before);
}

#[test]
fn duplicate_slot_is_rejected() {
	let mut state = flow(&[]);
	let mut data = run(&state, scored(0.5, 0.0, 0.0));
	let copy = data.rows[0].clone();
	let (prompt_id, rep) = (Str::new(copy.prompt_id()), copy.rep());
	data.rows.push(copy);
	let before = state.clone();
	assert_eq!(
		state.gate(Variant::BASELINE, "baseline", &data, None),
		Err(GateError::DuplicateSlot { variant: Variant::BASELINE, count: 1, prompt_id, rep })
	);
	assert_eq!(state, before);
}

#[test]
fn test_trace_is_rejected() {
	let mut state = flow(&[]);
	let mut data = run(&state, scored(0.5, 0.0, 0.0));
	data
		.traces
		.push(Str::new(format!("{}_rep0.json", state.train_ids()[0])));
	let mut allowed = state.clone();
	allowed
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("train traces are allowed");
	let leaked = Str::new(format!("{}_rep1.json", state.test_ids()[0]));
	data.traces.push(leaked.clone());
	assert_eq!(
		state.gate(Variant::BASELINE, "baseline", &data, None),
		Err(GateError::TestTrace { variant: Variant::BASELINE, count: 1, file: leaked })
	);
}

#[test]
fn baseline_near_ceiling_warns() {
	let mut state = flow(&[]);
	let data = run(&state, scored(0.96, 0.0, 0.0));
	let outcome = state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("baseline");
	assert!(
		outcome
			.warnings
			.iter()
			.any(|warning| matches!(warning, Warning::NearCeiling { mean } if *mean >= 0.95)),
		"{:?}",
		outcome.warnings
	);
	let mut state = flow(&[]);
	let data = run(&state, scored(0.5, 0.0, 0.0));
	let outcome = state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("baseline");
	assert!(
		!outcome
			.warnings
			.iter()
			.any(|warning| matches!(warning, Warning::NearCeiling { .. }))
	);
}

#[test]
fn baseline_split_mismatch_warns() {
	let mut state = flow(&[]);
	let data = run(&state, scored(0.2, 0.0, 0.6));
	let outcome = state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("baseline");
	assert!(outcome.warnings.contains(&Warning::SplitMismatch), "{:?}", outcome.warnings);
	let mut state = flow(&[]);
	let data = run(&state, scored(0.5, 0.0, 0.0));
	let outcome = state
		.gate(Variant::BASELINE, "baseline", &data, None)
		.expect("baseline");
	assert!(!outcome.warnings.contains(&Warning::SplitMismatch), "{:?}", outcome.warnings);
}

#[test]
fn plateau_counter_rules() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	assert_eq!(state.flat_rounds(), 0, "the baseline starts the counter at 0");
	let outcome = gate(&mut state, 1, scored(0.5, 0.0, 0.0), &base);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(state.flat_rounds(), 1, "a revert increments the counter");
	let outcome = gate(&mut state, 2, scored(0.5, 0.0, 0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Rerun);
	assert_eq!(state.flat_rounds(), 1, "a rerun leaves the counter alone");
	let better = run(&state, scored(0.5, 0.2, 0.2));
	let outcome = state
		.gate(v(2), "change", &better, Some(&base))
		.expect("gate");
	assert_eq!(outcome.round.decision, Decision::Keep);
	assert_eq!(state.flat_rounds(), 0, "a keep resets the counter");
	assert_eq!(outcome.best.map(|best| best.variant), Some(v(2)));
	let outcome = gate(&mut state, 3, scored(0.5, 0.2, 0.2), &better);
	assert_eq!(outcome.round.decision, Decision::Revert);
	assert_eq!(state.flat_rounds(), 1);
	assert!(!outcome.progress.plateau);
}

#[test]
fn plateau_below_two_is_rejected() {
	assert_eq!(Stop::new(1, None), Err(PlanError::PlateauTooSmall { plateau: 1 }));
	assert_eq!(Stop::new(0, None), Err(PlanError::PlateauTooSmall { plateau: 0 }));
	assert_eq!(Stop::new(3, Some(0)), Err(PlanError::ZeroRounds));
	let stop = Stop::new(2, Some(5)).expect("stop");
	assert_eq!((stop.plateau(), stop.rounds()), (2, Some(5)));
	assert_eq!(Stop::default().plateau(), 3);
	// The smallest plateau ends the climb after two reverts in a row.
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	state.set_stop(stop);
	assert!(
		!gate(&mut state, 1, scored(0.5, 0.0, 0.0), &base)
			.progress
			.plateau
	);
	let outcome = gate(&mut state, 2, scored(0.5, 0.0, 0.0), &base);
	assert!(outcome.progress.plateau && outcome.progress.done);
}

#[test]
fn round_cap_ends_the_climb() {
	let (mut state, base) = baseline(&[], scored(0.5, 0.0, 0.0));
	state.set_stop(Stop::new(3, Some(2)).expect("stop"));
	assert!(!state.progress().done);
	let outcome = gate(&mut state, 1, scored(0.5, 0.0, 0.0), &base);
	assert!(!outcome.progress.done);
	let outcome = gate(&mut state, 2, scored(0.5, 0.2, 0.2), &base);
	assert_eq!(outcome.round.decision, Decision::Keep);
	assert!(outcome.progress.done && !outcome.progress.plateau);
}

#[test]
fn results_are_bit_identical_across_runs() {
	fn climb() -> Vec<String> {
		let (mut state, base) = baseline(&["latency_s"], timed(0.5, 0.0, 0.0, 1.0));
		let mut best = base;
		let mut transcript = Vec::new();
		for (round, train, test) in [(1, 0.2, 0.2), (2, 0.0, 0.1), (3, 0.3, 0.25)] {
			let data = run(&state, timed(0.5, train, test, 1.0));
			let outcome = state
				.gate(v(round), "change", &data, Some(&best))
				.expect("gate");
			if outcome.round.decision == Decision::Keep {
				best = data;
			}
			transcript.push(serde_json::to_string(&outcome).expect("outcome serializes"));
		}
		transcript.push(serde_json::to_string(&state).expect("state serializes"));
		transcript
	}
	assert_eq!(climb(), climb());
}
