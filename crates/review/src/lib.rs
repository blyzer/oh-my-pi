//! Review contract: finding parsing, and the finding, session and coverage
//! types.
//!
//! S1 holds the finding, verdict and priority types with their parsers. S2 adds
//! the pure serde types for a review session (ADR 0082): `ReviewSession`,
//! `Finding`, `ReviewCoverage` and the values they carry. S3 adds the
//! `ReviewEvent` payloads a run journal records. S4 adds the fold of those
//! events into sessions (`fold.rs`: `fold`, `ReviewFold`), the legal-transition
//! table of a finding's lifecycle (`transition.rs`: `can_become`), and the
//! derived scope, touch test and reads of `scope.rs` (`touch`,
//! `applicability`, `fold_views`, `governing_record`). ADR 0053 D4 adds the
//! flat `Verdict` a judge returns and its strict parser. Nothing here does I/O.

use omp_core::{Str, sf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::{Display, EnumString, IntoStaticStr};

mod coverage;
mod event;
mod finding;
mod fold;
mod git;
mod provenance;
mod recorded;
mod scope;
mod session;
#[cfg(test)]
mod test_support;
mod transition;
mod verdict;

pub use coverage::{FileCoverage, FileCoverageStatus, IncompleteReason, ReviewCoverage};
pub use event::{
	CoverageRecorded, DispositionDecided, FindingRecorded, FindingTransitioned, ReviewBinding,
	ReviewEvent, SessionClosed, SessionOpened, SessionOutcome,
};
pub use finding::{
	Finding, FindingCategory, FindingFingerprint, FindingId, FindingPublication, FindingState,
	RejectionReason, RejectionReasonError, StateSetter,
};
pub use fold::{FoldError, FoldedSession, ReviewFold, carried_publication, fold};
pub use git::{ReviewTarget, Revision, RevisionError, TargetRef};
pub use provenance::{ReviewSource, SourceRef};
pub use recorded::Recorded;
pub use scope::{
	Applicability, ChangeFiles, ChangeKind, ChangeSet, FileChange, FindingScope, FoldView, Hunk,
	HunkHeaderError, MANIFEST_NAMES, RecordView, ScopeError, ScopeLines, Touch, TouchReason,
	applicability, fold_views, governing_record, is_manifest, touch,
};
pub use session::{ReviewDecision, ReviewDisposition, ReviewSession, ReviewSessionId};
pub use transition::{Guard, GuardContext, TransitionError, can_become};
pub use verdict::{
	CriterionKey, CriterionVerdict, Decision, Verdict, VerdictKey, VerdictParseError, VerdictRule,
	parse_verdict,
};

/// Normalized review finding priority, ordered from release-blocking to minor.
#[derive(
	Clone,
	Copy,
	Debug,
	Display,
	EnumString,
	Eq,
	IntoStaticStr,
	Ord,
	PartialEq,
	PartialOrd,
	Serialize,
	Deserialize,
)]
#[serde(rename_all = "UPPERCASE")]
#[strum(ascii_case_insensitive)]
pub enum FindingPriority {
	/// Release-blocking defect.
	P0,
	/// High-priority defect.
	P1,
	/// Normal-priority defect.
	P2,
	/// Minor defect.
	P3,
}

impl FindingPriority {
	/// Stable zero-based severity order.
	pub const fn ordinal(self) -> u8 {
		match self {
			Self::P0 => 0,
			Self::P1 => 1,
			Self::P2 => 2,
			Self::P3 => 3,
		}
	}

	/// Stable semantic status symbol used by presentation layers.
	pub const fn status_symbol(self) -> &'static str {
		match self {
			Self::P0 => "status.error",
			Self::P1 | Self::P2 => "status.warning",
			Self::P3 => "status.info",
		}
	}
}

/// One fully validated reviewer finding.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FindingDetails {
	/// Concise imperative finding title.
	pub title:      Str,
	/// Finding explanation and impact.
	pub body:       Str,
	/// Normalized P0-P3 priority.
	pub priority:   FindingPriority,
	/// Reviewer confidence in the inclusive range 0..=1.
	pub confidence: f64,
	/// Repository-relative source path.
	pub file_path:  Str,
	/// Inclusive one-based starting line.
	pub line_start: u64,
	/// Inclusive one-based ending line.
	pub line_end:   u64,
}

/// Final correctness verdict attached to a review.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewVerdict {
	/// Whether the reviewed change is free of blocking findings.
	pub overall_correctness: OverallCorrectness,
	/// Short plain-text verdict summary.
	pub explanation:         Str,
	/// Reviewer confidence in the inclusive range 0..=1.
	pub confidence:          f64,
}

/// Normalized overall review correctness.
#[derive(
	Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", ascii_case_insensitive)]
pub enum OverallCorrectness {
	/// No blocking defect was found.
	Correct,
	/// At least one blocking defect was found.
	Incorrect,
}

/// Converts canonical strings or numeric ordinals into P0-P3 priority.
pub fn normalize_finding_priority(value: &Value) -> Option<FindingPriority> {
	match value {
		Value::String(value) => value.parse().ok(),
		Value::Number(value) => match value.as_u64()? {
			0 => Some(FindingPriority::P0),
			1 => Some(FindingPriority::P1),
			2 => Some(FindingPriority::P2),
			3 => Some(FindingPriority::P3),
			_ => None,
		},
		_ => None,
	}
}

/// Parses a reviewer finding, rejecting incomplete or out-of-range payloads.
pub fn parse_finding_details(value: &Value) -> Option<FindingDetails> {
	let object = value.as_object()?;
	let confidence = finite_confidence(object.get("confidence")?)?;
	let line_start = positive_integer(object.get("line_start")?)?;
	let line_end = positive_integer(object.get("line_end")?)?;
	if line_end < line_start {
		return None;
	}
	Some(FindingDetails {
		title: Str::new(object.get("title")?.as_str()?),
		body: Str::new(object.get("body")?.as_str()?),
		priority: normalize_finding_priority(object.get("priority")?)?,
		confidence,
		file_path: nonempty_string(object.get("file_path")?)?,
		line_start,
		line_end,
	})
}

/// Parses the final reviewer verdict and validates its confidence bound.
pub fn parse_review_verdict(value: &Value) -> Option<ReviewVerdict> {
	let object = value.as_object()?;
	Some(ReviewVerdict {
		overall_correctness: object.get("overall_correctness")?.as_str()?.parse().ok()?,
		explanation:         nonempty_string(object.get("explanation")?)?,
		confidence:          finite_confidence(object.get("confidence")?)?,
	})
}

/// Produces a deterministic one-line verdict summary for logs and compact UI.
pub fn verdict_summary(verdict: &ReviewVerdict, findings: &[FindingDetails]) -> Str {
	let highest = findings.iter().map(|finding| finding.priority).min();
	match highest {
		Some(priority) => sf!(
			"{} ({:.0}% confidence): {} finding(s), highest {} — {}",
			verdict.overall_correctness,
			verdict.confidence * 100.0,
			findings.len(),
			priority,
			verdict.explanation
		),
		None => sf!(
			"{} ({:.0}% confidence): no findings — {}",
			verdict.overall_correctness,
			verdict.confidence * 100.0,
			verdict.explanation
		),
	}
}

fn finite_confidence(value: &Value) -> Option<f64> {
	let value = value.as_f64()?;
	value
		.is_finite()
		.then_some(value)
		.filter(|value| (0.0..=1.0).contains(value))
}

fn positive_integer(value: &Value) -> Option<u64> {
	value.as_u64().filter(|value| *value > 0)
}

fn nonempty_string(value: &Value) -> Option<Str> {
	let value = value.as_str()?;
	(!value.is_empty()).then(|| Str::new(value))
}

#[cfg(test)]
mod tests {
	use serde::de::DeserializeOwned;
	use serde_json::{Value, json};

	use super::*;

	fn round_trip<T>(value: &T) -> T
	where
		T: Serialize + DeserializeOwned,
	{
		let encoded = serde_json::to_string(value).expect("serialize review type");
		serde_json::from_str(&encoded).expect("deserialize review type")
	}

	fn finding(priority: FindingPriority) -> FindingDetails {
		FindingDetails {
			title: Str::new("Off by one"),
			body: Str::new("The loop skips the last item."),
			priority,
			confidence: 0.8,
			file_path: Str::new("src/lib.rs"),
			line_start: 10,
			line_end: 12,
		}
	}

	fn finding_json() -> Value {
		json!({
			"title": "Off by one",
			"body": "The loop skips the last item.",
			"priority": "P1",
			"confidence": 0.8,
			"file_path": "src/lib.rs",
			"line_start": 10,
			"line_end": 12,
		})
	}

	#[test]
	fn finding_priority_round_trips_as_uppercase_name() {
		for priority in
			[FindingPriority::P0, FindingPriority::P1, FindingPriority::P2, FindingPriority::P3]
		{
			assert_eq!(round_trip(&priority), priority);
		}
		assert_eq!(
			serde_json::to_string(&FindingPriority::P2).expect("serialize priority"),
			"\"P2\""
		);
	}

	#[test]
	fn finding_details_round_trips_unchanged() {
		let value = finding(FindingPriority::P1);
		assert_eq!(round_trip(&value), value);
	}

	#[test]
	fn overall_correctness_round_trips_as_snake_case() {
		for verdict in [OverallCorrectness::Correct, OverallCorrectness::Incorrect] {
			assert_eq!(round_trip(&verdict), verdict);
		}
		assert_eq!(
			serde_json::to_string(&OverallCorrectness::Incorrect).expect("serialize verdict"),
			"\"incorrect\""
		);
	}

	#[test]
	fn review_verdict_round_trips_unchanged() {
		let value = ReviewVerdict {
			overall_correctness: OverallCorrectness::Incorrect,
			explanation:         Str::new("Blocks release."),
			confidence:          0.25,
		};
		assert_eq!(round_trip(&value), value);
	}

	#[test]
	fn normalize_accepts_canonical_names_and_ordinals_only() {
		assert_eq!(normalize_finding_priority(&json!("P1")), Some(FindingPriority::P1));
		assert_eq!(normalize_finding_priority(&json!("p3")), Some(FindingPriority::P3));
		assert_eq!(normalize_finding_priority(&json!(0)), Some(FindingPriority::P0));
		assert_eq!(normalize_finding_priority(&json!(3)), Some(FindingPriority::P3));
		assert_eq!(normalize_finding_priority(&json!(4)), None);
		assert_eq!(normalize_finding_priority(&json!(-1)), None);
		assert_eq!(normalize_finding_priority(&json!("P4")), None);
		assert_eq!(normalize_finding_priority(&json!(true)), None);
	}

	#[test]
	fn parse_finding_details_accepts_a_complete_payload() {
		assert_eq!(parse_finding_details(&finding_json()), Some(finding(FindingPriority::P1)));
	}

	#[test]
	fn parse_finding_details_rejects_incomplete_or_out_of_range_payloads() {
		let mut missing_title = finding_json();
		missing_title
			.as_object_mut()
			.expect("object")
			.remove("title");
		assert!(parse_finding_details(&missing_title).is_none());

		let mut inverted_lines = finding_json();
		inverted_lines["line_end"] = json!(9);
		assert!(parse_finding_details(&inverted_lines).is_none());

		let mut zero_line = finding_json();
		zero_line["line_start"] = json!(0);
		assert!(parse_finding_details(&zero_line).is_none());

		let mut over_confidence = finding_json();
		over_confidence["confidence"] = json!(1.5);
		assert!(parse_finding_details(&over_confidence).is_none());

		let mut empty_path = finding_json();
		empty_path["file_path"] = json!("");
		assert!(parse_finding_details(&empty_path).is_none());
	}

	#[test]
	fn parse_review_verdict_accepts_known_verdicts_only() {
		let valid = json!({
			"overall_correctness": "incorrect",
			"explanation": "Blocks release.",
			"confidence": 0.9,
		});
		assert_eq!(
			parse_review_verdict(&valid),
			Some(ReviewVerdict {
				overall_correctness: OverallCorrectness::Incorrect,
				explanation:         Str::new("Blocks release."),
				confidence:          0.9,
			})
		);

		let mut unknown_verdict = valid.clone();
		unknown_verdict["overall_correctness"] = json!("maybe");
		assert!(parse_review_verdict(&unknown_verdict).is_none());

		let mut empty_explanation = valid.clone();
		empty_explanation["explanation"] = json!("");
		assert!(parse_review_verdict(&empty_explanation).is_none());

		let mut over_confidence = valid;
		over_confidence["confidence"] = json!(1.01);
		assert!(parse_review_verdict(&over_confidence).is_none());
	}

	#[test]
	fn verdict_summary_names_the_highest_priority_or_no_findings() {
		let verdict = ReviewVerdict {
			overall_correctness: OverallCorrectness::Incorrect,
			explanation:         Str::new("Needs a fix."),
			confidence:          0.9,
		};
		assert_eq!(
			verdict_summary(&verdict, &[]),
			"incorrect (90% confidence): no findings — Needs a fix."
		);

		let findings = [finding(FindingPriority::P2), finding(FindingPriority::P1)];
		assert_eq!(
			verdict_summary(&verdict, &findings),
			"incorrect (90% confidence): 2 finding(s), highest P1 — Needs a fix."
		);
	}
}
