//! Findings and the category, lifecycle and publication values they carry.

use omp_core::{Str, string_id};
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};
use thiserror::Error;

use crate::{FindingDetails, Recorded, SourceRef, TargetRef};

string_id!(
	/// Stable identity of one finding.
	///
	/// Unique across sessions, so a journal record can name a finding without
	/// naming its session. The writer mints it; this crate has no clock or
	/// entropy and mints nothing.
	FindingId
);

/// What kind of remark a finding is.
///
/// The list is the one in the parked architecture notes (lines 1315-1323),
/// taken as the starting set by ADR 0082 decision 2.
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
pub enum FindingCategory {
	/// A defect that must be fixed before the change lands.
	BlockingIssue,
	/// An optional improvement.
	Suggestion,
	/// A question for the author.
	Question,
	/// A minor style remark.
	Nit,
	/// A concern about the shape of the design.
	DesignConcern,
	/// A concern about security.
	SecurityConcern,
	/// A concern about performance.
	PerformanceConcern,
	/// Behavior the change adds that no check covers.
	VerificationGap,
	/// A remark that something was done well.
	Praise,
}

/// How far a finding has travelled toward external publication.
///
/// Publication is kept per finding and apart from the session's disposition
/// (ADR 0082 G5). A value here is a record, not a permission: only a `publish`
/// review approval authorizes posting a finding anywhere (G10). The states are
/// the ones in the parked notes (lines 1592-1595).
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
pub enum FindingPublication {
	/// Kept locally; nothing is queued for a forge.
	Local,
	/// A reviewer went over the local finding.
	Reviewed,
	/// A `publish` review approval named the finding.
	ApprovedForPublication,
	/// The finding was posted externally.
	Published,
}

/// Why a finding was rejected, never blank.
///
/// ADR 0082 G6 requires a reason for `RejectedWithReason`, so this type
/// refuses text that is empty or only whitespace on every path, serde included.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Str", into = "Str")]
pub struct RejectionReason(Str);

/// Why text is not a rejection reason.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum RejectionReasonError {
	/// The text is empty or only whitespace.
	#[error("rejection reason is blank")]
	Blank,
}

impl RejectionReason {
	/// Validates untrusted text as a rejection reason.
	pub fn parse(text: &str) -> Result<Self, RejectionReasonError> {
		check_reason(text)?;
		Ok(Self(Str::new(text)))
	}

	/// Borrows the reason text.
	pub fn as_str(&self) -> &str {
		self.0.as_str()
	}
}

impl TryFrom<Str> for RejectionReason {
	type Error = RejectionReasonError;

	fn try_from(value: Str) -> Result<Self, Self::Error> {
		check_reason(value.as_str())?;
		Ok(Self(value))
	}
}

impl From<RejectionReason> for Str {
	fn from(value: RejectionReason) -> Self {
		value.0
	}
}

fn check_reason(text: &str) -> Result<(), RejectionReasonError> {
	if is_blank(text) {
		return Err(RejectionReasonError::Blank);
	}
	Ok(())
}

/// Whether text is empty or only whitespace: the one definition of blank that
/// a rejection reason and a fingerprint anchor share.
fn is_blank(text: &str) -> bool {
	text.trim().is_empty()
}

/// The lifecycle state of a finding.
///
/// ADR 0082 G6 fixes who sets each state; [`FindingState::set_by`] states it.
/// The table of legal moves from one state to another is not part of this
/// type: B8 assigns it to the lifecycle-operations slice.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FindingState {
	/// The reviewer raised it and nothing has resolved it.
	Open,
	/// The author fixed it. Not verified until a re-review finds it gone.
	Fixed,
	/// A human or the approval step declined it. A finding is not an order.
	RejectedWithReason {
		/// Why the finding was declined.
		reason: RejectionReason,
	},
	/// Accepted as it is, on purpose.
	Waived,
	/// No longer applies to the current head. It never means resolved or
	/// verified (B8).
	Obsolete,
	/// A re-review found the finding gone.
	VerifiedResolved,
}

/// Who or what sets a lifecycle state (ADR 0082 G6).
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
pub enum StateSetter {
	/// The reviewer that raised the finding.
	Reviewer,
	/// A human or the approval step.
	HumanOrApproval,
	/// Revalidation of a carried record at a new head: a carried copy entering
	/// `Open`, or a carried `Open` copy becoming `Obsolete` (ADR 0082 S4 R6,
	/// R7). Not recorded data.
	Revalidation,
	/// A re-review that finds the finding gone.
	ReReview,
}

impl FindingState {
	/// Who may set this state.
	pub const fn set_by(&self) -> StateSetter {
		match self {
			Self::Open => StateSetter::Reviewer,
			Self::Fixed | Self::RejectedWithReason { .. } | Self::Waived => {
				StateSetter::HumanOrApproval
			},
			Self::Obsolete => StateSetter::Revalidation,
			Self::VerifiedResolved => StateSetter::ReReview,
		}
	}
}

/// What a re-review matches a finding on (ADR 0082 O9).
///
/// File, category and anchor text. Two findings with equal fingerprints are
/// the same finding for matching; the text is compared exactly, so any
/// normalization is a decision for the slice that matches.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct FindingFingerprint {
	/// Repository-relative source path.
	pub file_path: Str,
	/// Category of the finding.
	pub category:  FindingCategory,
	/// The source text the finding points at, when it points at text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub anchor:    Option<Str>,
}

/// One review finding with its provenance, lifecycle and publication state.
///
/// ADR 0082 G2: the S1 fields live in `details` and are not repeated, so no
/// second finding shape exists. Every field a `review@1` record lacks is
/// [`Recorded`] and stays unknown on read (G11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
	/// Stable identity of the finding.
	pub id:          FindingId,
	/// Title, body, priority, confidence, path and line range.
	pub details:     FindingDetails,
	/// The range the finding was recorded against; a head change binds a
	/// finding to the range it was raised on.
	pub target:      Recorded<TargetRef>,
	/// Kind of remark.
	pub category:    Recorded<FindingCategory>,
	/// Who produced it.
	pub source:      Recorded<SourceRef>,
	/// Lifecycle state.
	pub state:       Recorded<FindingState>,
	/// Publication state, kept per finding.
	pub publication: Recorded<FindingPublication>,
	/// The source text the finding points at, when it points at text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub anchor:      Option<Str>,
}

impl Finding {
	/// The matching key of this finding, or none when its category is unknown
	/// or it has no usable anchor.
	///
	/// A finding whose category was not recorded cannot be matched, because
	/// matching on a guessed category would be a default. A finding with no
	/// anchor, or a blank one (empty or only whitespace, the test a
	/// [`RejectionReason`] applies), cannot be matched either: file and category
	/// alone would make every such finding in a file the same finding (ADR 0082
	/// S4 R5). Such a finding governs only itself.
	pub fn fingerprint(&self) -> Option<FindingFingerprint> {
		let category = *self.category.known()?;
		let anchor = self
			.anchor
			.as_ref()
			.filter(|anchor| !is_blank(anchor.as_str()))?;
		Some(FindingFingerprint {
			file_path: self.details.file_path.clone(),
			category,
			anchor: Some(anchor.clone()),
		})
	}
}

// ADR 0082 S3 decision 3(a). Measured on BuildBuddy at 6271a9f259: 216 bytes.
// Source and target are Arc handles (8 bytes each), so a clone is a pointer
// copy.
const _: () = assert!(std::mem::size_of::<Finding>() <= 216, "Finding must stay compact");

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::{
		FindingPriority,
		test_support::{finding, round_trip},
	};

	fn reason(text: &str) -> RejectionReason {
		RejectionReason::parse(text).expect("non-blank reason")
	}

	fn every_state() -> [FindingState; 6] {
		[
			FindingState::Open,
			FindingState::Fixed,
			FindingState::RejectedWithReason { reason: reason("duplicate of F-3") },
			FindingState::Waived,
			FindingState::Obsolete,
			FindingState::VerifiedResolved,
		]
	}

	#[test]
	fn category_names_match_the_notes_list() {
		let all = [
			(FindingCategory::BlockingIssue, "blocking_issue"),
			(FindingCategory::Suggestion, "suggestion"),
			(FindingCategory::Question, "question"),
			(FindingCategory::Nit, "nit"),
			(FindingCategory::DesignConcern, "design_concern"),
			(FindingCategory::SecurityConcern, "security_concern"),
			(FindingCategory::PerformanceConcern, "performance_concern"),
			(FindingCategory::VerificationGap, "verification_gap"),
			(FindingCategory::Praise, "praise"),
		];
		for (category, name) in all {
			assert_eq!(serde_json::to_value(category).expect("serialize category"), json!(name));
			assert_eq!(name.parse::<FindingCategory>(), Ok(category));
			assert_eq!(category.to_string(), name);
			assert_eq!(round_trip(&category), category);
		}
	}

	#[test]
	fn publication_names_match_the_notes_list() {
		let all = [
			(FindingPublication::Local, "local"),
			(FindingPublication::Reviewed, "reviewed"),
			(FindingPublication::ApprovedForPublication, "approved_for_publication"),
			(FindingPublication::Published, "published"),
		];
		for (publication, name) in all {
			assert_eq!(serde_json::to_value(publication).expect("serialize publication"), json!(name));
			assert_eq!(name.parse::<FindingPublication>(), Ok(publication));
			assert_eq!(round_trip(&publication), publication);
		}
	}

	#[test]
	fn a_rejection_reason_cannot_be_blank_on_any_path() {
		assert_eq!(RejectionReason::parse(""), Err(RejectionReasonError::Blank));
		assert_eq!(RejectionReason::parse(" \t\n"), Err(RejectionReasonError::Blank));
		assert!(serde_json::from_value::<RejectionReason>(json!("")).is_err());
		assert!(serde_json::from_value::<RejectionReason>(json!("  ")).is_err());
		assert_eq!(reason("duplicate of F-3").as_str(), "duplicate of F-3");
	}

	#[test]
	fn every_state_round_trips_with_a_tagged_wire_form() {
		for state in every_state() {
			assert_eq!(round_trip(&state), state);
		}
		assert_eq!(
			serde_json::to_value(FindingState::Open).expect("serialize open"),
			json!({"kind": "open"})
		);
		assert_eq!(
			serde_json::to_value(FindingState::RejectedWithReason { reason: reason("not a bug") })
				.expect("serialize rejection"),
			json!({"kind": "rejected_with_reason", "reason": "not a bug"})
		);
		assert_eq!(
			serde_json::to_value(FindingState::VerifiedResolved).expect("serialize verified"),
			json!({"kind": "verified_resolved"})
		);
	}

	#[test]
	fn a_rejection_without_a_usable_reason_does_not_decode() {
		assert!(
			serde_json::from_value::<FindingState>(json!({"kind": "rejected_with_reason"})).is_err()
		);
		assert!(
			serde_json::from_value::<FindingState>(
				json!({"kind": "rejected_with_reason", "reason": " "})
			)
			.is_err()
		);
	}

	#[test]
	fn acknowledged_is_not_a_state() {
		assert!(serde_json::from_value::<FindingState>(json!({"kind": "acknowledged"})).is_err());
	}

	#[test]
	fn g6_names_who_sets_each_state() {
		let expected = [
			StateSetter::Reviewer,
			StateSetter::HumanOrApproval,
			StateSetter::HumanOrApproval,
			StateSetter::HumanOrApproval,
			StateSetter::Revalidation,
			StateSetter::ReReview,
		];
		for (state, setter) in every_state().iter().zip(expected) {
			assert_eq!(state.set_by(), setter, "{state:?}");
		}
	}

	#[test]
	fn obsolete_is_set_by_a_head_change_and_never_by_a_re_review() {
		assert_eq!(FindingState::Obsolete.set_by(), StateSetter::Revalidation);
		assert_eq!(FindingState::VerifiedResolved.set_by(), StateSetter::ReReview);
		assert_ne!(FindingState::Obsolete.set_by(), FindingState::VerifiedResolved.set_by());
	}

	#[test]
	fn setter_names_are_stable() {
		let all = [
			(StateSetter::Reviewer, "reviewer"),
			(StateSetter::HumanOrApproval, "human_or_approval"),
			(StateSetter::Revalidation, "revalidation"),
			(StateSetter::ReReview, "re_review"),
		];
		for (setter, name) in all {
			assert_eq!(serde_json::to_value(setter).expect("serialize setter"), json!(name));
			assert_eq!(setter.to_string(), name);
			assert_eq!(round_trip(&setter), setter);
		}
	}

	#[test]
	fn a_finding_round_trips_and_omits_an_absent_anchor() {
		let value = finding("F-1");
		assert_eq!(round_trip(&value), value);

		let mut without_anchor = finding("F-2");
		without_anchor.anchor = None;
		let encoded = serde_json::to_value(&without_anchor).expect("serialize finding");
		assert!(encoded.get("anchor").is_none());
		assert_eq!(round_trip(&without_anchor), without_anchor);
	}

	#[test]
	fn a_finding_keeps_the_wire_form_of_its_target_and_source() {
		let value = serde_json::to_value(finding("F-6")).expect("serialize finding");
		assert_eq!(
			value["target"],
			json!({"status": "known", "value": {
				"kind": "ref_range", "base": "a".repeat(40), "head": "b".repeat(40)
			}})
		);
		assert_eq!(
			value["source"],
			json!({"status": "known", "value": {
				"kind": "agent", "area": "security", "reviewer": "reviewer-1",
				"invocation": "run-7/agent-2", "model": "model-alpha"
			}})
		);
	}

	#[test]
	fn the_finding_id_is_a_transparent_string() {
		assert_eq!(serde_json::to_value(FindingId::from("F-1")).expect("serialize id"), json!("F-1"));
	}

	#[test]
	fn a_finding_of_unknowns_stays_unknown_and_is_never_defaulted() {
		let mut value = finding("F-3");
		value.target = Recorded::Unknown;
		value.category = Recorded::Unknown;
		value.source = Recorded::Unknown;
		value.state = Recorded::Unknown;
		value.publication = Recorded::Unknown;
		value.anchor = None;
		let decoded = round_trip(&value);
		assert_eq!(decoded, value);
		assert!(decoded.target.is_unknown());
		assert!(decoded.category.is_unknown());
		assert!(decoded.source.is_unknown());
		assert!(decoded.state.is_unknown());
		assert!(decoded.publication.is_unknown());
	}

	#[test]
	fn a_finding_missing_a_recorded_field_fails_to_decode() {
		for field in ["target", "category", "source", "state", "publication"] {
			let mut value = serde_json::to_value(finding("F-4")).expect("serialize finding");
			value.as_object_mut().expect("finding object").remove(field);
			assert!(serde_json::from_value::<Finding>(value).is_err(), "{field}");
		}
	}

	#[test]
	fn the_fingerprint_is_file_category_and_anchor_only() {
		let first = finding("F-1");
		let mut second = finding("F-2");
		second.details.title = Str::new("A different title");
		second.details.priority = FindingPriority::P3;
		assert!(first.fingerprint().is_some());
		assert_eq!(first.fingerprint(), second.fingerprint());
		assert_eq!(round_trip(&first.fingerprint()), first.fingerprint());

		second.anchor = Some(Str::new("another line"));
		assert_ne!(first.fingerprint(), second.fingerprint());

		second.anchor = first.anchor.clone();
		second.category = Recorded::Known(FindingCategory::Nit);
		assert_ne!(first.fingerprint(), second.fingerprint());

		second.category = first.category.clone();
		second.details.file_path = Str::new("src/other.rs");
		assert_ne!(first.fingerprint(), second.fingerprint());
	}

	#[test]
	fn a_finding_with_an_unknown_category_has_no_fingerprint() {
		let mut value = finding("F-5");
		value.category = Recorded::Unknown;
		assert_eq!(value.fingerprint(), None);
	}

	#[test]
	fn a_finding_without_an_anchor_has_no_fingerprint() {
		let mut value = finding("F-7");
		value.anchor = None;
		assert_eq!(value.fingerprint(), None);
	}

	#[test]
	fn a_blank_anchor_has_no_fingerprint() {
		for blank in ["", " ", " \t\n"] {
			let mut value = finding("F-8");
			value.anchor = Some(Str::new(blank));
			assert_eq!(value.fingerprint(), None, "{blank:?}");
		}
	}
}
