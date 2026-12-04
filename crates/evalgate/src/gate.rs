//! Round sequencing, the keep/revert decision and the plateau counters
//! (upstream `gateVariant`).

use std::{collections::BTreeMap, fmt, iter, num::NonZeroU32, str::FromStr};

use omp_core::{FastHashSet, Str};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::{
	rows::{CaseMeans, Row, paired},
	split::{Split, SplitError, split_cases},
	stats::{Direction, PairedDelta, SplitSummary, Verdict},
};

/// Reverts in a row that end the climb when the plan sets no other value.
pub const DEFAULT_PLATEAU: u32 = 3;
/// Metric every round reports besides the goal's: the priced cost of a row.
const COST_METRIC: &str = "cost_usd";
/// A unit-interval baseline target mean at or above this is near its ceiling.
const NEAR_CEILING: f64 = 0.95;
/// Cases a guardrail needs on each split before the gate can hold it.
const MIN_MEASURED: usize = 2;

/// A gated run: `baseline` (round 0) or candidate `v<N>` (round `N`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Variant(u32);

/// A variant name that is neither `baseline` nor `v<N>` with `N >= 1`.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
#[error("variant must be \"baseline\" or v<N> with N >= 1")]
pub struct VariantError;

impl Variant {
	/// The first round, run before any change.
	pub const BASELINE: Self = Self(0);

	/// Candidate `v<round>`.
	pub const fn candidate(round: NonZeroU32) -> Self {
		Self(round.get())
	}

	/// The variant gated in `round`.
	pub const fn for_round(round: u32) -> Self {
		Self(round)
	}

	/// Round number: 0 for the baseline, `N` for `v<N>`.
	pub const fn round(self) -> u32 {
		self.0
	}

	/// Whether this is the baseline.
	pub const fn is_baseline(self) -> bool {
		self.0 == 0
	}
}

impl fmt::Display for Variant {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if self.is_baseline() {
			f.write_str("baseline")
		} else {
			write!(f, "v{}", self.0)
		}
	}
}

impl FromStr for Variant {
	type Err = VariantError;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		if text == "baseline" {
			return Ok(Self::BASELINE);
		}
		let digits = text.strip_prefix('v').ok_or(VariantError)?;
		if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
			return Err(VariantError);
		}
		// Digits are validated above; the only parse failure left is overflow.
		digits
			.parse::<NonZeroU32>()
			.ok()
			.map(Self::candidate)
			.ok_or(VariantError)
	}
}

impl Serialize for Variant {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.collect_str(self)
	}
}

impl<'de> Deserialize<'de> for Variant {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		Str::deserialize(deserializer)?
			.as_str()
			.parse()
			.map_err(de::Error::custom)
	}
}

/// What the gate did with a round.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
	/// The first round; it becomes the best round.
	Baseline,
	/// The change won on train and on test; it becomes the best round.
	Keep,
	/// The change is undone; the plateau counter grows.
	Revert,
	/// The evidence is not conclusive yet; gate the same variant again.
	Rerun,
}

/// Why the gate decided what it did, listed in upstream's order of precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
	/// The baseline round.
	Baseline,
	/// Some (case, rep) slots only errored.
	ErroredOnlyRerun,
	/// A guardrail moved the wrong way outside noise on train or test.
	GuardrailRegressed,
	/// The target moved the wrong way outside noise on train or test.
	TargetRegressed,
	/// The target improved outside noise on train and on test.
	Keep,
	/// The target improved on train only.
	OverfitSuspect,
	/// The target improved on test only; more reps decide it.
	TestUpTrainFlat,
	/// Nothing moved outside noise.
	NoChangeOutsideNoise,
}

impl Reason {
	/// The decision this reason produces.
	pub const fn decision(self) -> Decision {
		match self {
			Self::Baseline => Decision::Baseline,
			Self::Keep => Decision::Keep,
			Self::ErroredOnlyRerun | Self::TestUpTrainFlat => Decision::Rerun,
			Self::GuardrailRegressed
			| Self::TargetRegressed
			| Self::OverfitSuspect
			| Self::NoChangeOutsideNoise => Decision::Revert,
		}
	}
}

/// Something the gate noticed but did not refuse.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Warning {
	/// Result rows for cases outside the split; they were ignored.
	StrayIds {
		/// Distinct ids outside the split.
		count: usize,
	},
	/// Truncated rows; their grades are left out of quality means.
	Truncated {
		/// Truncated rows among the scored ones.
		count: usize,
	},
	/// Infrastructure error rows recorded for the variant.
	InfraErrors {
		/// Error rows.
		count: usize,
	},
	/// The baseline target mean is at or above 0.95 on a unit-interval metric.
	NearCeiling {
		/// Baseline target mean over every split case.
		mean: f64,
	},
	/// Train and test baseline means differ by more than their combined noise.
	SplitMismatch,
}

/// Why a plan value was refused.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
	/// A guardrail repeats the target metric.
	#[error("goal.hold must not include the target metric")]
	HoldIncludesTarget,
	/// `reps` is zero.
	#[error("reps must be a positive integer")]
	ZeroReps,
	/// `reps` shrank after the baseline.
	#[error(
		"reps cannot shrink after the baseline ({current} to {requested}); rounds would stop being \
		 comparable"
	)]
	RepsShrink {
		/// Reps in force.
		current:   u32,
		/// Reps asked for.
		requested: u32,
	},
	/// `stop.plateau` is below 2.
	#[error("stop.plateau must be at least 2, got {plateau}")]
	PlateauTooSmall {
		/// The value asked for.
		plateau: u32,
	},
	/// `stop.rounds` is zero.
	#[error("stop.rounds must be a positive integer")]
	ZeroRounds,
}

/// What the climb optimizes and what it must not break.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
	target:     Str,
	direction:  Direction,
	hold:       Vec<Str>,
	directions: BTreeMap<Str, Direction>,
}

impl Goal {
	/// Builds a goal. `direction` defaults by metric name
	/// ([`Direction::default_for`]); `directions` overrides guardrail
	/// directions. A guardrail may not repeat the target.
	pub fn new(
		target: Str,
		direction: Option<Direction>,
		hold: Vec<Str>,
		directions: BTreeMap<Str, Direction>,
	) -> Result<Self, PlanError> {
		if hold.contains(&target) {
			return Err(PlanError::HoldIncludesTarget);
		}
		let direction = direction.unwrap_or_else(|| Direction::default_for(target.as_str()));
		Ok(Self { target, direction, hold, directions })
	}

	/// Metric the climb optimizes.
	pub fn target(&self) -> &str {
		self.target.as_str()
	}

	/// Which way the target improves.
	pub const fn direction(&self) -> Direction {
		self.direction
	}

	/// Guardrail metrics that must not regress outside noise.
	pub const fn hold(&self) -> &[Str] {
		self.hold.as_slice()
	}

	/// Direction of any metric: the target's, an override, or the default by
	/// name.
	pub fn direction_of(&self, metric: &str) -> Direction {
		if metric == self.target.as_str() {
			return self.direction;
		}
		self
			.directions
			.get(metric)
			.copied()
			.unwrap_or_else(|| Direction::default_for(metric))
	}

	/// Metrics every round reports: the target, the guardrails, then cost,
	/// without repeats.
	fn metrics(&self) -> Vec<Str> {
		let mut metrics: Vec<Str> = Vec::with_capacity(self.hold.len() + 2);
		let named = iter::once(self.target.as_str())
			.chain(self.hold.iter().map(Str::as_str))
			.chain(iter::once(COST_METRIC));
		for metric in named {
			if !metrics.iter().any(|seen| seen.as_str() == metric) {
				metrics.push(Str::new(metric));
			}
		}
		metrics
	}
}

/// When the climb ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
	plateau: u32,
	rounds:  Option<NonZeroU32>,
}

impl Stop {
	/// `plateau` reverts in a row end the climb (at least 2); `rounds` caps
	/// candidate rounds.
	pub const fn new(plateau: u32, rounds: Option<u32>) -> Result<Self, PlanError> {
		if plateau < 2 {
			return Err(PlanError::PlateauTooSmall { plateau });
		}
		let rounds = match rounds {
			None => None,
			Some(cap) => match NonZeroU32::new(cap) {
				Some(cap) => Some(cap),
				None => return Err(PlanError::ZeroRounds),
			},
		};
		Ok(Self { plateau, rounds })
	}

	/// Reverts in a row that end the climb.
	pub const fn plateau(self) -> u32 {
		self.plateau
	}

	/// Cap on candidate rounds, if any.
	pub const fn rounds(self) -> Option<u32> {
		match self.rounds {
			Some(cap) => Some(cap.get()),
			None => None,
		}
	}
}

impl Default for Stop {
	fn default() -> Self {
		Self { plateau: DEFAULT_PLATEAU, rounds: None }
	}
}

/// One recorded round. The host adds the time it was recorded; this crate reads
/// no clock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Round {
	/// The gated variant; its round number is [`Variant::round`].
	pub variant:   Variant,
	/// What the candidate changed; `baseline` for the baseline.
	pub change:    Str,
	/// What the gate did.
	pub decision:  Decision,
	/// Why.
	pub reason:    Reason,
	/// Per-metric summaries over train cases.
	pub train:     BTreeMap<Str, SplitSummary>,
	/// Per-metric summaries over test cases.
	pub test:      BTreeMap<Str, SplitSummary>,
	/// Infrastructure error rows.
	pub errors:    usize,
	/// Truncated rows among the scored ones.
	pub truncated: usize,
}

/// The round later candidates are compared with.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Best {
	/// Its variant.
	pub variant:    Variant,
	/// Its test mean of the target.
	pub test_score: Option<f64>,
}

/// The runner's output for one variant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VariantData {
	/// Rows from `results.jsonl`.
	pub rows:   Vec<Row>,
	/// Rows from `errors.jsonl`.
	pub errors: Vec<Row>,
	/// File names under `traces/`.
	pub traces: Vec<Str>,
}

/// Paired deltas of one metric on each split.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitDeltas {
	/// Over train cases.
	pub train: PairedDelta,
	/// Over test cases.
	pub test:  PairedDelta,
}

impl SplitDeltas {
	/// Whether the metric moved the wrong way outside noise on either split.
	pub const fn regressed(self) -> bool {
		matches!(self.train.verdict, Verdict::Down) || matches!(self.test.verdict, Verdict::Down)
	}
}

/// Whether the climb should stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
	/// The plateau counter reached the plan's plateau.
	pub plateau: bool,
	/// The plateau was reached or the round cap was.
	pub done:    bool,
}

/// The recorded round and what the gate saw on the way.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GateOutcome {
	/// The round as recorded.
	pub round:        Round,
	/// Variant the candidate was compared with; `None` for the baseline and
	/// errored-only reruns.
	pub reference:    Option<Variant>,
	/// Guardrails that regressed.
	pub regressed:    Vec<Str>,
	/// (case, rep) slots that only errored.
	pub errored_only: usize,
	/// Paired deltas per metric against the reference.
	pub deltas:       BTreeMap<Str, SplitDeltas>,
	/// What the gate noticed without refusing.
	pub warnings:     Vec<Warning>,
	/// The best round after this one.
	pub best:         Option<Best>,
	/// Whether the climb should stop.
	pub progress:     Progress,
}

/// Why the gate refused a round. A refused round records nothing.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum GateError {
	/// No goal is set.
	#[error("set a goal before gating")]
	NoGoal,
	/// No reps are set.
	#[error("set reps before gating")]
	NoReps,
	/// The cases are not split.
	#[error("split the cases before gating")]
	NoSplit,
	/// The variant is not the next in sequence and not a rerun of the last.
	#[error("next variant is {expected}; got {got}")]
	OutOfSequence {
		/// The variant the gate expects.
		expected: Variant,
		/// The variant offered.
		got:      Variant,
	},
	/// Two result rows for one (case, rep) slot.
	#[error(
		"{variant}/results.jsonl has {count} duplicate (case, rep) slots, first {prompt_id}#{rep}; \
		 keep one row per slot and re-gate"
	)]
	DuplicateSlot {
		/// The gated variant.
		variant:   Variant,
		/// Distinct duplicated slots.
		count:     usize,
		/// Case of the first duplicated slot.
		prompt_id: Str,
		/// Rep of the first duplicated slot.
		rep:       u32,
	},
	/// Slots with neither a result row nor an error row.
	#[error("{variant} is incomplete: {missing} (case, rep) slots have no result or error row")]
	Incomplete {
		/// The gated variant.
		variant: Variant,
		/// Slots missing.
		missing: usize,
	},
	/// The baseline has slots that only errored.
	#[error(
		"baseline has {count} slots that only errored; fix the harness and resume the run until \
		 every slot is scored"
	)]
	BaselineErrored {
		/// Errored-only slots.
		count: usize,
	},
	/// Transcripts exist for held-out test cases.
	#[error(
		"{variant}/traces holds {count} transcripts for test cases, first {file}; the runner must \
		 write traces for train cases only"
	)]
	TestTrace {
		/// The gated variant.
		variant: Variant,
		/// Leaked transcripts.
		count:   usize,
		/// First leaked file.
		file:    Str,
	},
	/// A transcript is not provably a train case's.
	#[error(
		"{variant}/traces holds {file}, which is not named <train id>_rep<k>.json; the gate cannot \
		 prove it is not a test case's transcript"
	)]
	UnverifiableTrace {
		/// The gated variant.
		variant: Variant,
		/// First file that is not an exact train transcript name.
		file:    Str,
	},
	/// No row carries the target metric.
	#[error("no row carries the target metric {target}")]
	NoTargetMetric {
		/// The target metric.
		target: Str,
	},
	/// A guardrail has fewer than two measured cases on train or test.
	#[error(
		"guardrail {metric} has fewer than 2 measured cases on train or test in {variant}; the gate \
		 cannot hold a guardrail it cannot measure"
	)]
	UnmeasuredGuardrail {
		/// The guardrail.
		metric:  Str,
		/// The gated variant.
		variant: Variant,
	},
	/// A candidate was offered before any baseline was recorded as best.
	#[error("no best round to compare {variant} with")]
	NoBest {
		/// The gated variant.
		variant: Variant,
	},
	/// The caller did not pass the best round's rows.
	#[error("gating {variant} needs the rows of the best round {reference}")]
	MissingReference {
		/// The gated variant.
		variant:   Variant,
		/// The best round.
		reference: Variant,
	},
	/// A guardrail has fewer than two cases measured on both sides on train or
	/// test.
	#[error(
		"guardrail {metric} has fewer than 2 cases measured in both {variant} and {reference} on \
		 train or test; the gate cannot compare it"
	)]
	UnpairedGuardrail {
		/// The guardrail.
		metric:    Str,
		/// The gated variant.
		variant:   Variant,
		/// The best round.
		reference: Variant,
	},
}

/// One flow's plan, split and rounds: the state the host stores and only the
/// gate changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowState {
	goal:        Option<Goal>,
	reps:        Option<NonZeroU32>,
	stop:        Stop,
	split:       Option<Split>,
	rounds:      Vec<Round>,
	best:        Option<Best>,
	flat_rounds: u32,
}

/// A round judged but not yet recorded.
struct Judged {
	round:        Round,
	rerun:        bool,
	reference:    Option<Variant>,
	regressed:    Vec<Str>,
	errored_only: usize,
	deltas:       BTreeMap<Str, SplitDeltas>,
	warnings:     Vec<Warning>,
	test_score:   Option<f64>,
}

impl FlowState {
	/// An empty flow: no goal, reps or split, default stop rule.
	pub fn new() -> Self {
		Self::default()
	}

	/// The goal, once set.
	pub const fn goal(&self) -> Option<&Goal> {
		self.goal.as_ref()
	}

	/// Reps per case, once set.
	pub const fn reps(&self) -> Option<u32> {
		match self.reps {
			Some(reps) => Some(reps.get()),
			None => None,
		}
	}

	/// The stop rule.
	pub const fn stop(&self) -> Stop {
		self.stop
	}

	/// The split, once made.
	pub const fn split(&self) -> Option<&Split> {
		self.split.as_ref()
	}

	/// Train case ids; empty before the split.
	pub const fn train_ids(&self) -> &[Str] {
		match &self.split {
			Some(split) => split.train(),
			None => &[],
		}
	}

	/// Test case ids; empty before the split.
	pub const fn test_ids(&self) -> &[Str] {
		match &self.split {
			Some(split) => split.test(),
			None => &[],
		}
	}

	/// Recorded rounds, oldest first.
	pub const fn rounds(&self) -> &[Round] {
		self.rounds.as_slice()
	}

	/// The round later candidates are compared with.
	pub const fn best(&self) -> Option<Best> {
		self.best
	}

	/// Reverts since the last baseline or keep.
	pub const fn flat_rounds(&self) -> u32 {
		self.flat_rounds
	}

	/// Whether the baseline has been gated, which freezes the split.
	pub const fn baseline_gated(&self) -> bool {
		!self.rounds.is_empty()
	}

	/// Sets the goal.
	pub fn set_goal(&mut self, goal: Goal) {
		self.goal = Some(goal);
	}

	/// Sets reps per case; they may not shrink once the baseline is gated.
	pub fn set_reps(&mut self, reps: u32) -> Result<(), PlanError> {
		let Some(requested) = NonZeroU32::new(reps) else {
			return Err(PlanError::ZeroReps);
		};
		if let Some(current) = self.reps
			&& self.baseline_gated()
			&& requested < current
		{
			return Err(PlanError::RepsShrink { current: current.get(), requested: reps });
		}
		self.reps = Some(requested);
		Ok(())
	}

	/// Sets the stop rule.
	pub const fn set_stop(&mut self, stop: Stop) {
		self.stop = stop;
	}

	/// Splits the cases ([`split_cases`]); refused once the baseline is gated.
	pub fn split_cases<'a, I>(
		&mut self,
		cases: I,
		test_fraction: f64,
		seed: u32,
	) -> Result<&Split, SplitError>
	where
		I: IntoIterator<Item = (&'a str, &'a str)>,
	{
		let split = split_cases(cases, test_fraction, seed)?;
		if self.baseline_gated() {
			return Err(SplitError::Frozen);
		}
		Ok(self.split.insert(split))
	}

	/// The variant the next round must gate: `baseline` first, then `v<last
	/// round + 1>`.
	pub fn expected_variant(&self) -> Variant {
		self.rounds.last().map_or(Variant::BASELINE, |last| {
			Variant::for_round(last.variant.round().saturating_add(1))
		})
	}

	/// Whether the climb should stop: plateau reached, or the round cap.
	pub fn progress(&self) -> Progress {
		let plateau = self.flat_rounds >= self.stop.plateau();
		let climbed = self
			.rounds
			.iter()
			.filter(|round| !round.variant.is_baseline())
			.count();
		let capped = self
			.stop
			.rounds()
			.is_some_and(|cap| climbed >= cap as usize);
		Progress { plateau, done: plateau || capped }
	}

	/// Gates `variant` and records the round. `reference` holds the rows of the
	/// best round and is required for candidates. A refused round changes
	/// nothing.
	pub fn gate(
		&mut self,
		variant: Variant,
		change: &str,
		candidate: &VariantData,
		reference: Option<&VariantData>,
	) -> Result<GateOutcome, GateError> {
		let judged = self.judge(variant, change, candidate, reference)?;
		if judged.rerun
			&& let Some(last) = self.rounds.last_mut()
		{
			*last = judged.round.clone();
		} else {
			self.rounds.push(judged.round.clone());
		}
		match judged.round.decision {
			Decision::Baseline | Decision::Keep => {
				self.best = Some(Best { variant, test_score: judged.test_score });
				self.flat_rounds = 0;
			},
			Decision::Revert => self.flat_rounds = self.flat_rounds.saturating_add(1),
			Decision::Rerun => {},
		}
		Ok(GateOutcome {
			round:        judged.round,
			reference:    judged.reference,
			regressed:    judged.regressed,
			errored_only: judged.errored_only,
			deltas:       judged.deltas,
			warnings:     judged.warnings,
			best:         self.best,
			progress:     self.progress(),
		})
	}

	fn judge(
		&self,
		variant: Variant,
		change: &str,
		candidate: &VariantData,
		reference: Option<&VariantData>,
	) -> Result<Judged, GateError> {
		let goal = self.goal.as_ref().ok_or(GateError::NoGoal)?;
		let reps = self.reps.ok_or(GateError::NoReps)?.get();
		let split = self.split.as_ref().ok_or(GateError::NoSplit)?;
		let rerun = self
			.rounds
			.last()
			.is_some_and(|last| last.variant == variant && last.decision == Decision::Rerun);
		let expected = self.expected_variant();
		if !rerun && variant != expected {
			return Err(GateError::OutOfSequence { expected, got: variant });
		}

		// Completeness: every (case, rep) slot is scored or recorded as an
		// infrastructure error. A result row supersedes error rows for its slot
		// (errors.jsonl is append-only across resumes), but two result rows for one
		// slot would count as extra reps.
		let mut slots = FastHashSet::default();
		let mut duplicates = FastHashSet::default();
		let mut first_duplicate = None;
		for row in &candidate.rows {
			let slot = (row.prompt_id(), row.rep());
			if !slots.insert(slot) && duplicates.insert(slot) && first_duplicate.is_none() {
				first_duplicate = Some(slot);
			}
		}
		if let Some((prompt_id, rep)) = first_duplicate {
			return Err(GateError::DuplicateSlot {
				variant,
				count: duplicates.len(),
				prompt_id: Str::new(prompt_id),
				rep,
			});
		}
		let errors: FastHashSet<(&str, u32)> = candidate
			.errors
			.iter()
			.map(|row| (row.prompt_id(), row.rep()))
			.collect();
		let split_ids = || split.train().iter().chain(split.test());
		let mut missing = 0;
		let mut errored_only = 0;
		for id in split_ids() {
			for rep in 0..reps {
				let slot = (id.as_str(), rep);
				if slots.contains(&slot) {
					continue;
				}
				if errors.contains(&slot) {
					errored_only += 1;
				} else {
					missing += 1;
				}
			}
		}
		if missing > 0 {
			return Err(GateError::Incomplete { variant, missing });
		}
		if variant.is_baseline() && errored_only > 0 {
			return Err(GateError::BaselineErrored { count: errored_only });
		}

		// Held-out isolation: no transcript may exist for a test case.
		let test_ids: FastHashSet<&str> = split.test().iter().map(Str::as_str).collect();
		let mut leaked = candidate
			.traces
			.iter()
			.filter(|file| trace_case(file.as_str()).is_some_and(|id| test_ids.contains(id)));
		if let Some(file) = leaked.next() {
			return Err(GateError::TestTrace {
				variant,
				count: 1 + leaked.count(),
				file: file.clone(),
			});
		}
		// Only a transcript provably named for a train case remains acceptable; any
		// other name (unparsable, empty or unknown id) could still be a held-out one.
		let train_ids: FastHashSet<&str> = split.train().iter().map(Str::as_str).collect();
		if let Some(file) = candidate
			.traces
			.iter()
			.find(|file| !trace_case(file.as_str()).is_some_and(|id| train_ids.contains(id)))
		{
			return Err(GateError::UnverifiableTrace { variant, file: file.clone() });
		}

		let known: FastHashSet<&str> = split_ids().map(Str::as_str).collect();
		let mut warnings = Vec::new();
		let strays: FastHashSet<&str> = candidate
			.rows
			.iter()
			.map(Row::prompt_id)
			.filter(|id| !known.contains(id))
			.collect();
		if !strays.is_empty() {
			warnings.push(Warning::StrayIds { count: strays.len() });
		}
		let scored: Vec<&Row> = candidate
			.rows
			.iter()
			.filter(|row| known.contains(row.prompt_id()))
			.collect();
		let means = CaseMeans::from_rows(scored.iter().copied());
		let metrics = goal.metrics();
		let mut train = BTreeMap::new();
		let mut test = BTreeMap::new();
		for metric in &metrics {
			train.insert(metric.clone(), means.summarize(split.train(), metric.as_str()));
			test.insert(metric.clone(), means.summarize(split.test(), metric.as_str()));
		}
		let target = goal.target();
		let (train_target, test_target): (SplitSummary, SplitSummary) = (train[target], test[target]);
		if train_target.n == 0 && test_target.n == 0 {
			return Err(GateError::NoTargetMetric { target: Str::new(target) });
		}
		let truncated = scored.iter().filter(|row| row.is_truncated()).count();
		if truncated > 0 {
			warnings.push(Warning::Truncated { count: truncated });
		}
		if !candidate.errors.is_empty() {
			warnings.push(Warning::InfraErrors { count: candidate.errors.len() });
		}
		// A guardrail with no measurement would read as flat and pass silently.
		let measured = |summaries: &BTreeMap<Str, SplitSummary>, metric: &str| {
			summaries
				.get(metric)
				.is_some_and(|summary| summary.n >= MIN_MEASURED)
		};
		if let Some(metric) = goal
			.hold()
			.iter()
			.find(|metric| !measured(&train, metric.as_str()) || !measured(&test, metric.as_str()))
		{
			return Err(GateError::UnmeasuredGuardrail { metric: metric.clone(), variant });
		}

		let mut deltas = BTreeMap::new();
		let mut regressed: Vec<Str> = Vec::new();
		let mut reference_variant = None;
		let reason = if variant.is_baseline() {
			let overall = means.summarize(split_ids(), target);
			let unit_interval = scored.iter().all(|row| {
				row.metric(target)
					.is_none_or(|value| (0.0..=1.0).contains(&value))
			});
			if goal.direction() == Direction::Higher
				&& unit_interval
				&& let Some(mean) = overall.mean
				&& mean >= NEAR_CEILING
			{
				warnings.push(Warning::NearCeiling { mean });
			}
			if let (Some(train_mean), Some(test_mean), Some(train_half), Some(test_half)) =
				(train_target.mean, test_target.mean, train_target.half, test_target.half)
				&& (train_mean - test_mean).abs() > train_half.hypot(test_half)
			{
				warnings.push(Warning::SplitMismatch);
			}
			Reason::Baseline
		} else if errored_only > 0 {
			Reason::ErroredOnlyRerun
		} else {
			let best = self.best.ok_or(GateError::NoBest { variant })?;
			let reference =
				reference.ok_or(GateError::MissingReference { variant, reference: best.variant })?;
			reference_variant = Some(best.variant);
			let reference_means = CaseMeans::from_rows(
				reference
					.rows
					.iter()
					.filter(|row| known.contains(row.prompt_id())),
			);
			for metric in &metrics {
				let direction = goal.direction_of(metric.as_str());
				let delta = SplitDeltas {
					train: paired(&means, &reference_means, split.train(), metric.as_str(), direction),
					test:  paired(&means, &reference_means, split.test(), metric.as_str(), direction),
				};
				deltas.insert(metric.clone(), delta);
			}
			if let Some(metric) = goal.hold().iter().find(|metric| {
				let delta: SplitDeltas = deltas[metric.as_str()];
				delta.train.summary.n < MIN_MEASURED || delta.test.summary.n < MIN_MEASURED
			}) {
				return Err(GateError::UnpairedGuardrail {
					metric: metric.clone(),
					variant,
					reference: best.variant,
				});
			}
			regressed = goal
				.hold()
				.iter()
				.filter(|metric| deltas[metric.as_str()].regressed())
				.cloned()
				.collect();
			let target_delta: SplitDeltas = deltas[target];
			let train_up = target_delta.train.verdict == Verdict::Up;
			let test_up = target_delta.test.verdict == Verdict::Up;
			if !regressed.is_empty() {
				Reason::GuardrailRegressed
			} else if target_delta.regressed() {
				Reason::TargetRegressed
			} else if train_up && test_up {
				Reason::Keep
			} else if train_up {
				Reason::OverfitSuspect
			} else if test_up {
				Reason::TestUpTrainFlat
			} else {
				Reason::NoChangeOutsideNoise
			}
		};

		let round = Round {
			variant,
			change: Str::new(if variant.is_baseline() {
				"baseline"
			} else {
				change
			}),
			decision: reason.decision(),
			reason,
			train,
			test,
			errors: candidate.errors.len(),
			truncated,
		};
		Ok(Judged {
			round,
			rerun,
			reference: reference_variant,
			regressed,
			errored_only,
			deltas,
			warnings,
			test_score: test_target.mean,
		})
	}
}

/// Case id of a trace file named `<id>_rep<k>.json` (upstream
/// `/^(.*)_rep\d+\.json$/`). A name with a path separator is not a bare file
/// name, so its case cannot be read and it yields `None`.
fn trace_case(file: &str) -> Option<&str> {
	if file.contains(['/', '\\']) {
		return None;
	}
	let stem = file.strip_suffix(".json")?;
	let at = stem.rfind("_rep")?;
	let digits = &stem[at + "_rep".len()..];
	(!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(&stem[..at])
}
