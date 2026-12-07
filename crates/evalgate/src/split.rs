//! The frozen train/test split (upstream `splitCases`).

use std::cmp::Ordering;

use omp_core::Str;
use serde::{Deserialize, Serialize};

use crate::prng::Mulberry32;

/// Share of each tag's cases held out for test when the plan sets no other
/// value.
pub const DEFAULT_TEST_FRACTION: f64 = 0.4;
/// Fewest cases a split accepts; smaller sets are scored whole.
pub const MIN_SPLIT_CASES: usize = 4;

/// Train and test case ids, each sorted, and the seed that produced them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
	train: Vec<Str>,
	test:  Vec<Str>,
	seed:  u32,
}

impl Split {
	/// Train case ids, sorted.
	pub const fn train(&self) -> &[Str] {
		self.train.as_slice()
	}

	/// Held-out test case ids, sorted.
	pub const fn test(&self) -> &[Str] {
		self.test.as_slice()
	}

	/// Seed that reproduces this split.
	pub const fn seed(&self) -> u32 {
		self.seed
	}
}

/// Why a split was refused.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum SplitError {
	/// `test_fraction` is not strictly between 0 and 1.
	#[error("test_fraction must be between 0 and 1")]
	BadFraction,
	/// Fewer than [`MIN_SPLIT_CASES`] cases.
	#[error("a split needs at least 4 cases, got {cases}; score the whole set instead")]
	TooFewCases {
		/// Cases offered.
		cases: usize,
	},
	/// A case id is listed twice.
	#[error("case {id} is listed twice")]
	DuplicateCase {
		/// The repeated id.
		id: Str,
	},
	/// The baseline is gated; re-splitting would invalidate every round.
	#[error(
		"the split is frozen once the baseline is gated; re-splitting would invalidate every round"
	)]
	Frozen,
}

/// Splits `(id, primary tag)` cases into train and test, stratified by tag.
///
/// Ids are sorted in JavaScript's UTF-16 order and grouped by tag in first-seen
/// order. Each tag is shuffled by a Fisher-Yates pass from the end, driven by
/// [`Mulberry32`], and `round(len * test_fraction)` of its cases go to test. If
/// one side ends up empty, one case moves to it. The caller chooses the seed;
/// this crate has no randomness of its own.
pub fn split_cases<'a, I>(cases: I, test_fraction: f64, seed: u32) -> Result<Split, SplitError>
where
	I: IntoIterator<Item = (&'a str, &'a str)>,
{
	let valid = test_fraction > 0.0 && test_fraction < 1.0;
	if !valid {
		return Err(SplitError::BadFraction);
	}
	let mut cases: Vec<(&str, &str)> = cases.into_iter().collect();
	if cases.len() < MIN_SPLIT_CASES {
		return Err(SplitError::TooFewCases { cases: cases.len() });
	}
	cases.sort_by(|left, right| js_order(left.0, right.0));
	if let Some(pair) = cases.windows(2).find(|pair| pair[0].0 == pair[1].0) {
		return Err(SplitError::DuplicateCase { id: Str::new(pair[0].0) });
	}
	let mut buckets: Vec<(&str, Vec<&str>)> = Vec::new();
	for &(id, tag) in &cases {
		if let Some((_, bucket)) = buckets.iter_mut().find(|(seen, _)| *seen == tag) {
			bucket.push(id);
		} else {
			buckets.push((tag, vec![id]));
		}
	}
	let mut random = Mulberry32::new(seed);
	let mut train = Vec::with_capacity(cases.len());
	let mut test = Vec::with_capacity(cases.len());
	for (_, mut bucket) in buckets {
		for index in (1..bucket.len()).rev() {
			let swap = (random.next_f64() * (index + 1) as f64).floor() as usize;
			bucket.swap(index, swap);
		}
		let test_count = (bucket.len() as f64 * test_fraction).round() as usize;
		test.extend_from_slice(&bucket[..test_count]);
		train.extend_from_slice(&bucket[test_count..]);
	}
	// Tiny tag buckets can round to an empty side; move one case so both splits
	// exist.
	if test.is_empty()
		&& let Some(id) = train.pop()
	{
		test.push(id);
	}
	if train.is_empty()
		&& let Some(id) = test.pop()
	{
		train.push(id);
	}
	train.sort_by(|left, right| js_order(left, right));
	test.sort_by(|left, right| js_order(left, right));
	Ok(Split {
		train: train.into_iter().map(Str::new).collect(),
		test: test.into_iter().map(Str::new).collect(),
		seed,
	})
}

/// JavaScript's default string order: UTF-16 code units, not UTF-8 bytes.
fn js_order(left: &str, right: &str) -> Ordering {
	left.encode_utf16().cmp(right.encode_utf16())
}
