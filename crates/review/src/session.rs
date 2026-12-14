//! The review session object and the outcome values it carries.

use omp_core::string_id;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

use crate::{Finding, Recorded, ReviewCoverage, ReviewSource, ReviewTarget, Revision};

string_id!(
	/// Stable identity of one review session.
	///
	/// The ADW driver that writes the session's journal records mints it (ADR
	/// 0082 O4); this crate has no clock or entropy and mints nothing.
	ReviewSessionId
);

/// What a review approval decides (ADR 0082 G10).
///
/// This is the value only. It is a different type from the permission
/// `ApprovalDecision`, and this crate does not depend on the crate that
/// defines that one, so no conversion between them exists. `Accept` does not
/// authorize publishing, merging or skipping verification; only `Publish`
/// authorizes publication. The recorded approval, with its revision binding and
/// its authorization rules, belongs to the review-approval slice.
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
pub enum ReviewDecision {
	/// The review is accepted. It grants no authority beyond itself.
	Accept,
	/// The change goes back for revision.
	Revise,
	/// Publication of findings is authorized.
	Publish,
}

/// The outcome of a session, kept per session (ADR 0082 G5).
///
/// It is the latest review decision, or `Undecided` while none exists. It is
/// evidence for the approval step, not a gate and not a permission.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "decision", rename_all = "snake_case")]
pub enum ReviewDisposition {
	/// No review decision has been recorded.
	Undecided,
	/// The latest recorded review decision.
	Decided(ReviewDecision),
}

/// A recorded review: its target, reviewers, findings, coverage and outcome.
///
/// ADR 0082 G1 and G3. `baseline` and `candidate` are the resolved revisions
/// that findings and coverage were recorded against; for a `RefRange` target
/// they are its base and head, and [`ReviewSession::bindings_agree`] checks
/// that they still are. Every field a `review@1` record lacks is [`Recorded`]
/// and stays unknown on read (G11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewSession {
	/// Stable identity of the session.
	pub id:          ReviewSessionId,
	/// What was reviewed.
	pub target:      Recorded<ReviewTarget>,
	/// The revision the change is measured from.
	pub baseline:    Recorded<Revision>,
	/// The revision under review.
	pub candidate:   Recorded<Revision>,
	/// Who took part in the review.
	pub reviewers:   Recorded<Vec<ReviewSource>>,
	/// Findings raised so far.
	pub findings:    Vec<Finding>,
	/// What was inspected.
	pub coverage:    Recorded<ReviewCoverage>,
	/// The session's outcome.
	pub disposition: Recorded<ReviewDisposition>,
}

impl ReviewSession {
	/// Opens a session with no findings and nothing reviewed yet.
	///
	/// Coverage starts known and empty, the truthful state of a review that has
	/// inspected nothing; an empty coverage is not complete.
	pub fn open(id: ReviewSessionId, target: ReviewTarget, reviewers: Vec<ReviewSource>) -> Self {
		let (base, head) = target.endpoints();
		let baseline = base.clone();
		let candidate = head.clone();
		Self {
			id,
			target: Recorded::Known(target),
			baseline: Recorded::Known(baseline),
			candidate: Recorded::Known(candidate),
			reviewers: Recorded::Known(reviewers),
			findings: Vec::new(),
			coverage: Recorded::Known(ReviewCoverage { files: Vec::new() }),
			disposition: Recorded::Known(ReviewDisposition::Undecided),
		}
	}

	/// Whether the recorded baseline and candidate agree with the target.
	///
	/// A revision that was not recorded cannot disagree.
	pub fn bindings_agree(&self) -> bool {
		let Some(target) = self.target.known() else {
			return true;
		};
		let (base, head) = target.endpoints();
		self
			.baseline
			.known()
			.is_none_or(|baseline| baseline == base)
			&& self
				.candidate
				.known()
				.is_none_or(|candidate| candidate == head)
	}
}

#[cfg(test)]
mod tests {
	use omp_core::Str;
	use serde_json::json;

	use super::*;
	use crate::{
		FileCoverage, FileCoverageStatus,
		test_support::{agent, finding, range, revision, round_trip},
	};

	fn session() -> ReviewSession {
		ReviewSession::open(ReviewSessionId::from("S-1"), range(), vec![agent()])
	}

	#[test]
	fn review_decision_names_are_stable() {
		let all = [
			(ReviewDecision::Accept, "accept"),
			(ReviewDecision::Revise, "revise"),
			(ReviewDecision::Publish, "publish"),
		];
		for (decision, name) in all {
			assert_eq!(serde_json::to_value(decision).expect("serialize decision"), json!(name));
			assert_eq!(name.parse::<ReviewDecision>(), Ok(decision));
			assert_eq!(round_trip(&decision), decision);
		}
	}

	#[test]
	fn disposition_round_trips_with_a_tagged_wire_form() {
		assert_eq!(
			serde_json::to_value(ReviewDisposition::Undecided).expect("serialize undecided"),
			json!({"kind": "undecided"})
		);
		let decided = ReviewDisposition::Decided(ReviewDecision::Revise);
		assert_eq!(
			serde_json::to_value(decided).expect("serialize decided"),
			json!({"kind": "decided", "decision": "revise"})
		);
		assert_eq!(round_trip(&decided), decided);
		assert_eq!(round_trip(&ReviewDisposition::Undecided), ReviewDisposition::Undecided);
	}

	#[test]
	fn open_binds_baseline_and_candidate_to_the_target() {
		let session = session();
		assert_eq!(session.baseline, Recorded::Known(revision('a')));
		assert_eq!(session.candidate, Recorded::Known(revision('b')));
		assert_eq!(session.disposition, Recorded::Known(ReviewDisposition::Undecided));
		assert_eq!(session.reviewers, Recorded::Known(vec![agent()]));
		assert!(session.findings.is_empty());
		assert!(session.bindings_agree());
	}

	#[test]
	fn a_session_with_no_findings_is_not_a_complete_review() {
		let session = session();
		let coverage = session
			.coverage
			.known()
			.expect("a fresh session records its coverage");
		assert!(session.findings.is_empty());
		assert!(!coverage.is_complete());
	}

	#[test]
	fn bindings_disagree_only_when_a_known_revision_differs() {
		let mut session = session();
		session.baseline = Recorded::Known(revision('c'));
		assert!(!session.bindings_agree());

		session.baseline = Recorded::Unknown;
		assert!(session.bindings_agree());

		session.candidate = Recorded::Known(revision('d'));
		assert!(!session.bindings_agree());

		session.target = Recorded::Unknown;
		assert!(session.bindings_agree());
	}

	#[test]
	fn a_full_session_round_trips() {
		let mut session = session();
		session.findings.push(finding("F-1"));
		session.coverage = Recorded::Known(ReviewCoverage {
			files: vec![FileCoverage {
				file_path: Str::new("src/lib.rs"),
				status:    FileCoverageStatus::Reviewed,
			}],
		});
		session.disposition = Recorded::Known(ReviewDisposition::Decided(ReviewDecision::Revise));
		assert_eq!(round_trip(&session), session);
	}

	#[test]
	fn a_session_of_unknowns_round_trips_without_defaults() {
		let session = ReviewSession {
			id:          ReviewSessionId::from("S-2"),
			target:      Recorded::Unknown,
			baseline:    Recorded::Unknown,
			candidate:   Recorded::Unknown,
			reviewers:   Recorded::Unknown,
			findings:    Vec::new(),
			coverage:    Recorded::Unknown,
			disposition: Recorded::Unknown,
		};
		let decoded = round_trip(&session);
		assert_eq!(decoded, session);
		assert!(decoded.coverage.is_unknown());
		assert!(decoded.disposition.is_unknown());
		assert!(decoded.reviewers.is_unknown());
	}

	#[test]
	fn a_session_missing_a_recorded_field_fails_to_decode() {
		for field in ["target", "baseline", "candidate", "reviewers", "coverage", "disposition"] {
			let mut value = serde_json::to_value(session()).expect("serialize session");
			value.as_object_mut().expect("session object").remove(field);
			assert!(serde_json::from_value::<ReviewSession>(value).is_err(), "{field}");
		}
	}
}
