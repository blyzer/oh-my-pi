//! Per-file review coverage, recorded apart from findings.

use omp_core::Str;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

/// Why a file was not fully reviewed.
///
/// ADR 0082 B3: truncated, omitted, failed or cancelled work stays explicitly
/// incomplete and says why.
#[derive(
	Clone,
	Copy,
	Debug,
	Display,
	EnumString,
	Eq,
	Hash,
	IntoStaticStr,
	PartialEq,
	Serialize,
	Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", ascii_case_insensitive)]
pub enum IncompleteReason {
	/// The diff preview cut the file's diff off (24,000 bytes at G7), so the
	/// reviewer never saw all of it.
	Truncated,
	/// The file's diff was never supplied to the reviewer.
	Omitted,
	/// The review of the file ended in an error.
	Failed,
	/// The review of the file was cancelled.
	Cancelled,
}

/// What is known about the review of one file.
///
/// A file is `Reviewed` only after its complete diff was supplied and its
/// review completed successfully (B3). Being inside the diff preview does not
/// prove review.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileCoverageStatus {
	/// A verdict was returned for the file's complete diff.
	Reviewed,
	/// The file was not fully reviewed.
	Incomplete {
		/// Why the review of the file is incomplete.
		reason: IncompleteReason,
	},
}

impl FileCoverageStatus {
	/// Whether the file was fully reviewed.
	pub const fn is_reviewed(self) -> bool {
		matches!(self, Self::Reviewed)
	}
}

/// The coverage of one file.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct FileCoverage {
	/// Repository-relative source path.
	pub file_path: Str,
	/// What is known about its review.
	pub status:    FileCoverageStatus,
}

/// What a review inspected, one entry per file.
///
/// Recorded apart from findings: an empty findings list never means approved
/// (ADR 0082 decision 3). Coverage is bound to the session's baseline and
/// candidate revisions (B3). The type has no `Default`: an empty coverage is a
/// statement that nothing was reviewed, not a stand-in for an unknown one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewCoverage {
	/// One entry per file in scope.
	pub files: Vec<FileCoverage>,
}

impl ReviewCoverage {
	/// Number of files in scope.
	pub const fn file_count(&self) -> usize {
		self.files.len()
	}

	/// Number of files that were fully reviewed.
	pub fn reviewed_count(&self) -> usize {
		self
			.files
			.iter()
			.filter(|file| file.status.is_reviewed())
			.count()
	}

	/// Number of files that were not fully reviewed.
	pub fn incomplete_count(&self) -> usize {
		self.file_count() - self.reviewed_count()
	}

	/// Whether at least one file is in scope and every one was fully reviewed.
	///
	/// An empty coverage is not complete: no files means nothing was inspected.
	pub fn is_complete(&self) -> bool {
		!self.files.is_empty() && self.reviewed_count() == self.file_count()
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::test_support::round_trip;

	fn file(path: &str, status: FileCoverageStatus) -> FileCoverage {
		FileCoverage { file_path: Str::new(path), status }
	}

	fn truncated() -> FileCoverageStatus {
		FileCoverageStatus::Incomplete { reason: IncompleteReason::Truncated }
	}

	#[test]
	fn an_empty_coverage_is_never_complete() {
		let coverage = ReviewCoverage { files: Vec::new() };
		assert_eq!(coverage.file_count(), 0);
		assert_eq!(coverage.reviewed_count(), 0);
		assert_eq!(coverage.incomplete_count(), 0);
		assert!(!coverage.is_complete());
	}

	#[test]
	fn coverage_is_complete_only_when_every_file_was_reviewed() {
		let mut coverage = ReviewCoverage {
			files: vec![
				file("a.rs", FileCoverageStatus::Reviewed),
				file("b.rs", FileCoverageStatus::Reviewed),
			],
		};
		assert!(coverage.is_complete());
		assert_eq!(coverage.reviewed_count(), 2);

		coverage.files.push(file("c.rs", truncated()));
		assert!(!coverage.is_complete());
		assert_eq!(coverage.file_count(), 3);
		assert_eq!(coverage.reviewed_count(), 2);
		assert_eq!(coverage.incomplete_count(), 1);
	}

	#[test]
	fn every_incomplete_reason_blocks_completeness() {
		for reason in [
			IncompleteReason::Truncated,
			IncompleteReason::Omitted,
			IncompleteReason::Failed,
			IncompleteReason::Cancelled,
		] {
			let coverage =
				ReviewCoverage { files: vec![file("a.rs", FileCoverageStatus::Incomplete { reason })] };
			assert!(!coverage.is_complete(), "{reason}");
		}
	}

	#[test]
	fn incomplete_reason_names_are_stable() {
		let all = [
			(IncompleteReason::Truncated, "truncated"),
			(IncompleteReason::Omitted, "omitted"),
			(IncompleteReason::Failed, "failed"),
			(IncompleteReason::Cancelled, "cancelled"),
		];
		for (reason, name) in all {
			assert_eq!(serde_json::to_value(reason).expect("serialize reason"), json!(name));
			assert_eq!(name.parse::<IncompleteReason>(), Ok(reason));
			assert_eq!(round_trip(&reason), reason);
		}
	}

	#[test]
	fn coverage_round_trips_with_a_tagged_status() {
		let coverage = ReviewCoverage {
			files: vec![file("a.rs", FileCoverageStatus::Reviewed), file("b.rs", truncated())],
		};
		assert_eq!(round_trip(&coverage), coverage);
		assert_eq!(
			serde_json::to_value(&coverage).expect("serialize coverage"),
			json!({
				"files": [
					{"file_path": "a.rs", "status": {"kind": "reviewed"}},
					{"file_path": "b.rs", "status": {"kind": "incomplete", "reason": "truncated"}},
				],
			})
		);
	}
}
