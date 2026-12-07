//! Runner rows and per-case means (upstream `asRow`, `rowMetrics`, `caseMeans`,
//! `paired`).

use std::iter::FusedIterator;

use omp_core::{FastHashMap, Str};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::stats::{Direction, PairedDelta, SplitSummary, mean_and_half, paired_delta};

/// Row `status` that excludes the row's grade from quality means.
const TRUNCATED: &str = "truncated";

/// One runner row from `results.jsonl` or `errors.jsonl`, reduced to what the
/// gate reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
	prompt_id: Str,
	rep:       u32,
	truncated: bool,
	metrics:   Vec<(Str, f64)>,
}

/// A JSON line that is not a usable row.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum RowError {
	/// The line is not an object with a string `prompt_id`.
	#[error("every row needs a string prompt_id")]
	MissingPromptId,
	/// The host-priced `cost_usd` is NaN or infinite.
	#[error("row {prompt_id} has a non-finite cost_usd")]
	NonFiniteCost {
		/// Case the row belongs to.
		prompt_id: Str,
	},
	/// `rep` is present but not a non-negative integer.
	#[error("row {prompt_id} has an invalid rep")]
	InvalidRep {
		/// Case the row belongs to.
		prompt_id: Str,
	},
}

impl Row {
	/// Reads one JSON line as upstream `asRow` and `rowMetrics` do.
	///
	/// Every numeric top-level field except `rep` and `cost_usd` is a metric.
	/// Unless the row's `status` is `truncated`, its `grade` adds metrics: a
	/// boolean or number becomes `score`, and an object contributes each
	/// boolean or numeric entry. `cost_usd` is the row's priced cost, computed
	/// by the host; a `cost_usd` field the runner wrote is ignored, as upstream
	/// ignores it.
	pub fn parse(value: &Value, cost_usd: Option<f64>) -> Result<Self, RowError> {
		let Some(object) = value.as_object() else {
			return Err(RowError::MissingPromptId);
		};
		let Some(prompt_id) = object.get("prompt_id").and_then(Value::as_str) else {
			return Err(RowError::MissingPromptId);
		};
		let prompt_id = Str::new(prompt_id);
		let rep = match object.get("rep") {
			None | Some(Value::Null) => 0,
			Some(rep) => match rep.as_f64() {
				Some(rep) if rep >= 0.0 && rep.fract() == 0.0 && rep <= f64::from(u32::MAX) => {
					rep as u32
				},
				_ => return Err(RowError::InvalidRep { prompt_id }),
			},
		};
		let truncated = object.get("status").and_then(Value::as_str) == Some(TRUNCATED);
		let mut metrics = Vec::new();
		for (key, value) in object {
			if key == "rep" || key == "cost_usd" {
				continue;
			}
			if let Some(number) = value.as_f64() {
				set(&mut metrics, key, number);
			}
		}
		if !truncated {
			match object.get("grade") {
				Some(Value::Bool(pass)) => set(&mut metrics, "score", f64::from(u8::from(*pass))),
				Some(Value::Number(number)) => {
					if let Some(number) = number.as_f64() {
						set(&mut metrics, "score", number);
					}
				},
				Some(Value::Object(grade)) => {
					for (key, value) in grade {
						match value {
							Value::Bool(pass) => set(&mut metrics, key, f64::from(u8::from(*pass))),
							Value::Number(number) => {
								if let Some(number) = number.as_f64() {
									set(&mut metrics, key, number);
								}
							},
							_ => {},
						}
					}
				},
				_ => {},
			}
		}
		if let Some(cost) = cost_usd {
			if !cost.is_finite() {
				return Err(RowError::NonFiniteCost { prompt_id });
			}
			set(&mut metrics, "cost_usd", cost);
		}
		Ok(Self { prompt_id, rep, truncated, metrics })
	}

	/// Case id.
	pub fn prompt_id(&self) -> &str {
		self.prompt_id.as_str()
	}

	/// Repetition index; 0 when the row omits it.
	pub const fn rep(&self) -> u32 {
		self.rep
	}

	/// Whether the runner marked the row `truncated`.
	pub const fn is_truncated(&self) -> bool {
		self.truncated
	}

	/// Value of one metric, if the row carries it.
	pub fn metric(&self, name: &str) -> Option<f64> {
		self
			.metrics
			.iter()
			.find(|(metric, _)| metric.as_str() == name)
			.map(|&(_, value)| value)
	}

	/// Every metric of the row, in first-seen order.
	pub fn metrics(
		&self,
	) -> impl DoubleEndedIterator<Item = (&str, f64)> + ExactSizeIterator + FusedIterator + Clone + '_
	{
		self
			.metrics
			.iter()
			.map(|(metric, value)| (metric.as_str(), *value))
	}
}

/// Sets `key` to `value`, replacing an earlier value as upstream's `Map.set`
/// does.
fn set(metrics: &mut Vec<(Str, f64)>, key: &str, value: f64) {
	if let Some(slot) = metrics
		.iter_mut()
		.find(|(metric, _)| metric.as_str() == key)
	{
		slot.1 = value;
	} else {
		metrics.push((Str::new(key), value));
	}
}

/// Per-case mean of every metric over the case's reps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaseMeans {
	cases: FastHashMap<Str, Vec<(Str, f64)>>,
}

impl CaseMeans {
	/// Averages each metric over the reps of each case, summing in row order
	/// from 0.
	pub fn from_rows<'r>(rows: impl IntoIterator<Item = &'r Row>) -> Self {
		let mut sums: FastHashMap<Str, Vec<(Str, f64, u32)>> = FastHashMap::default();
		for row in rows {
			let per_case = sums.entry(row.prompt_id.clone()).or_default();
			for (metric, value) in &row.metrics {
				let found = per_case.iter().position(|(name, ..)| name == metric);
				let index = found.unwrap_or_else(|| {
					per_case.push((metric.clone(), 0.0, 0));
					per_case.len() - 1
				});
				let entry = &mut per_case[index];
				entry.1 += value;
				entry.2 += 1;
			}
		}
		let cases = sums
			.into_iter()
			.map(|(id, per_case)| {
				let means = per_case
					.into_iter()
					.map(|(metric, sum, count)| (metric, sum / f64::from(count)))
					.collect();
				(id, means)
			})
			.collect();
		Self { cases }
	}

	/// Sets one case's mean for one metric directly.
	pub fn insert(&mut self, id: &str, metric: &str, value: f64) {
		let per_case = self.cases.entry(Str::new(id)).or_default();
		set(per_case, metric, value);
	}

	/// Mean of `metric` for case `id`.
	pub fn get(&self, id: &str, metric: &str) -> Option<f64> {
		self
			.cases
			.get(id)?
			.iter()
			.find(|(name, _)| name.as_str() == metric)
			.map(|&(_, value)| value)
	}

	/// Mean and half-width of `metric` over the listed cases that carry it, in
	/// list order.
	pub fn summarize<'i>(
		&self,
		ids: impl IntoIterator<Item = &'i Str>,
		metric: &str,
	) -> SplitSummary {
		let values: Vec<f64> = ids
			.into_iter()
			.filter_map(|id| self.get(id.as_str(), metric))
			.collect();
		mean_and_half(&values)
	}
}

/// Paired delta of `metric` over the listed cases both sides measured, in list
/// order.
pub fn paired(
	candidate: &CaseMeans,
	reference: &CaseMeans,
	ids: &[Str],
	metric: &str,
	direction: Direction,
) -> PairedDelta {
	let diffs: Vec<f64> = ids
		.iter()
		.filter_map(|id| {
			Some(candidate.get(id.as_str(), metric)? - reference.get(id.as_str(), metric)?)
		})
		.collect();
	paired_delta(&diffs, direction)
}
