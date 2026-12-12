//! Approval digests: content hashes that bind an approval to exact bytes (ADR
//! 0061 D7, R1).
//!
//! The host reads the workspace files and passes them in, so this module does
//! no I/O and reads no clock. Each digest changes whenever the approved content
//! changes, which makes the approval stale.

use std::collections::BTreeMap;

use omp_core::Hash32;
use serde::Serialize;

use crate::{Goal, Stop};

/// One configured path as the host read it.
#[derive(Clone, Copy, Debug)]
pub struct FileEntry<'a> {
	/// POSIX path relative to the project root.
	pub rel:   &'a str,
	/// The file's bytes, or `None` when the configured path does not exist.
	pub bytes: Option<&'a [u8]>,
}

/// SHA-256 over the configured files in sorted relative-path order.
///
/// A missing path contributes `missing:<rel>` followed by a NUL byte. A present
/// file contributes its relative path, a NUL byte, its bytes, and a NUL byte.
/// The result does not depend on the order of `files`.
#[must_use]
pub fn files_digest(files: &[FileEntry<'_>]) -> Hash32 {
	let mut sorted: Vec<&FileEntry<'_>> = files.iter().collect();
	sorted.sort_by(|left, right| left.rel.cmp(right.rel));
	let mut hasher = Hash32::hasher();
	for file in sorted {
		match file.bytes {
			None => {
				hasher.update(b"missing:");
				hasher.update(file.rel);
				hasher.update([0_u8]);
			},
			Some(bytes) => {
				hasher.update(file.rel);
				hasher.update([0_u8]);
				hasher.update(bytes);
				hasher.update([0_u8]);
			},
		}
	}
	hasher.finalize()
}

/// A price override for one model, in USD per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PriceOverride {
	/// Price of input tokens.
	pub input:  f64,
	/// Price of output tokens.
	pub output: f64,
}

/// The plan fields an approval binds.
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
	/// Target metric and guardrails.
	pub goal:       &'a Goal,
	/// Repetitions per case.
	pub reps:       u32,
	/// Plateau and round cap.
	pub stop:       Stop,
	/// Command the runner executes.
	pub command:    &'a str,
	/// Paths the climb may change.
	pub change:     &'a [String],
	/// Paths the climb must not change.
	pub off_limits: &'a [String],
	/// Train case ids.
	pub train_ids:  &'a [String],
	/// Test case ids.
	pub test_ids:   &'a [String],
	/// Price overrides, keyed by model.
	pub prices:     &'a BTreeMap<String, PriceOverride>,
}

#[derive(Serialize)]
struct Canonical<'a> {
	goal:       &'a Goal,
	reps:       u32,
	stop:       Stop,
	command:    &'a str,
	change:     &'a [String],
	off_limits: &'a [String],
	train_ids:  &'a [String],
	test_ids:   &'a [String],
	prices:     &'a BTreeMap<String, PriceOverride>,
}

/// SHA-256 over the plan's canonical bytes.
///
/// The layout is defined here, not by v1's JSON; only the staleness behaviour
/// is part of the contract. Fields serialize in declaration order and prices
/// sort by model, so equal plans always hash equal.
///
/// # Errors
///
/// Returns the serialization error if a field cannot be encoded.
pub fn plan_digest(plan: PlanInput<'_>) -> Result<Hash32, serde_json::Error> {
	let canonical = Canonical {
		goal:       plan.goal,
		reps:       plan.reps,
		stop:       plan.stop,
		command:    plan.command,
		change:     plan.change,
		off_limits: plan.off_limits,
		train_ids:  plan.train_ids,
		test_ids:   plan.test_ids,
		prices:     plan.prices,
	};
	Ok(Hash32::sum(serde_json::to_vec(&canonical)?))
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;

	use omp_core::Str;

	use super::*;

	fn goal() -> Goal {
		Goal::new(Str::new("pass"), None, Vec::new(), BTreeMap::new()).expect("goal")
	}

	#[test]
	fn files_digest_ignores_input_order() {
		let forward = [FileEntry { rel: "cases/a.jsonl", bytes: Some(&b"one"[..]) }, FileEntry {
			rel:   "harness/grade.ts",
			bytes: Some(&b"grade"[..]),
		}];
		let reversed = [forward[1], forward[0]];
		assert_eq!(files_digest(&forward), files_digest(&reversed));
	}

	#[test]
	fn missing_path_hashes_differently_from_empty_file() {
		let missing = [FileEntry { rel: "cases", bytes: None }];
		let empty = [FileEntry { rel: "cases", bytes: Some(&b""[..]) }];
		assert_ne!(files_digest(&missing), files_digest(&empty));
	}

	#[test]
	fn changing_a_file_changes_the_digest() {
		let before = [FileEntry { rel: "harness/grade.ts", bytes: Some(&b"v1"[..]) }];
		let after = [FileEntry { rel: "harness/grade.ts", bytes: Some(&b"v2"[..]) }];
		assert_ne!(files_digest(&before), files_digest(&after));
	}

	#[test]
	fn plan_digest_changes_when_the_plan_changes() {
		let goal = goal();
		let change: Vec<String> = vec!["prompts/system.md".to_owned()];
		let off_limits: Vec<String> = Vec::new();
		let train: Vec<String> = vec!["c1".to_owned()];
		let test: Vec<String> = vec!["c2".to_owned()];
		let prices: BTreeMap<String, PriceOverride> = BTreeMap::new();
		let stop = Stop::default();
		let digest = |command: &str, reps: u32| {
			plan_digest(PlanInput {
				goal: &goal,
				reps,
				stop,
				command,
				change: &change,
				off_limits: &off_limits,
				train_ids: &train,
				test_ids: &test,
				prices: &prices,
			})
			.expect("plan encodes")
		};
		let base = digest("bun eval/run.ts", 2);
		assert_eq!(base, digest("bun eval/run.ts", 2));
		assert_ne!(base, digest("bun eval/run.ts --fast", 2));
		assert_ne!(base, digest("bun eval/run.ts", 3));
	}
}
