//! Noise-aware statistics: mean and 95% half-width over case means, and the
//! paired verdict.

use serde::{Deserialize, Serialize};

/// Two-sided 95% Student-t critical values for 1 to 30 degrees of freedom
/// (upstream `T_CRITICAL`).
pub const T_CRITICAL: [f64; 30] = [
	12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.16,
	2.145, 2.131, 2.12, 2.11, 2.101, 2.093, 2.086, 2.08, 2.074, 2.069, 2.064, 2.06, 2.056, 2.052,
	2.048, 2.045, 2.042,
];
/// Critical value above 30 degrees of freedom: the normal approximation.
pub const NORMAL_CRITICAL: f64 = 1.96;
/// Metrics where a smaller value is better unless the goal says otherwise.
const LOWER_BY_DEFAULT: [&str; 2] = ["cost_usd", "latency_s"];

/// Which way a metric improves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
	/// Larger is better.
	Higher,
	/// Smaller is better.
	Lower,
}

impl Direction {
	/// Upstream default: `cost_usd` and `latency_s` improve downwards, every
	/// other metric upwards.
	pub fn default_for(metric: &str) -> Self {
		if LOWER_BY_DEFAULT.contains(&metric) {
			Self::Lower
		} else {
			Self::Higher
		}
	}
}

/// Paired verdict of a candidate against a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
	/// The gain clears the half-width.
	Up,
	/// The loss clears the half-width.
	Down,
	/// Neither: the change is inside noise, or there is too little data to tell.
	Flat,
}

/// Mean and noise of one metric over the cases of one split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SplitSummary {
	/// Cases that carry a value.
	pub n:    usize,
	/// Mean over case means; `None` without cases.
	pub mean: Option<f64>,
	/// 95% confidence half-width over case means; `None` below two cases.
	pub half: Option<f64>,
}

/// Summary of per-case candidate-minus-reference differences, with its verdict.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedDelta {
	/// Summary of the differences over cases both sides measured.
	#[serde(flatten)]
	pub summary: SplitSummary,
	/// Verdict after orienting the mean by the metric's direction.
	pub verdict: Verdict,
}

/// Critical value for `df` degrees of freedom: the t table up to 30, then 1.96.
pub const fn t_critical(df: usize) -> f64 {
	if let Some(index) = df.checked_sub(1)
		&& index < T_CRITICAL.len()
	{
		return T_CRITICAL[index];
	}
	NORMAL_CRITICAL
}

/// Mean of `values` and, from two values on, `t(n - 1) * sqrt(variance / n)`
/// with the sample variance (divided by `n - 1`). Sums run in slice order, as
/// upstream's `reduce` does.
#[allow(
	clippy::suboptimal_flops,
	reason = "upstream order: a fused multiply-add would change the bits"
)]
pub fn mean_and_half(values: &[f64]) -> SplitSummary {
	let n = values.len();
	if n == 0 {
		return SplitSummary { n, mean: None, half: None };
	}
	let count = n as f64;
	let mut sum = 0.0;
	for value in values {
		sum += value;
	}
	let mean = sum / count;
	if n < 2 {
		return SplitSummary { n, mean: Some(mean), half: None };
	}
	let mut squares = 0.0;
	for value in values {
		let deviation = value - mean;
		squares += deviation * deviation;
	}
	let variance = squares / (count - 1.0);
	SplitSummary { n, mean: Some(mean), half: Some(t_critical(n - 1) * (variance / count).sqrt()) }
}

/// Verdict over per-case differences: `up` when the oriented gain minus the
/// half-width is above 0, `down` when the gain plus the half-width is below 0,
/// otherwise `flat`.
pub fn paired_delta(diffs: &[f64], direction: Direction) -> PairedDelta {
	let summary = mean_and_half(diffs);
	let verdict = match (summary.mean, summary.half) {
		(Some(mean), Some(half)) => {
			let gain = match direction {
				Direction::Higher => mean,
				Direction::Lower => -mean,
			};
			if gain - half > 0.0 {
				Verdict::Up
			} else if gain + half < 0.0 {
				Verdict::Down
			} else {
				Verdict::Flat
			}
		},
		_ => Verdict::Flat,
	};
	PairedDelta { summary, verdict }
}
