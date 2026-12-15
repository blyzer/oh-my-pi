//! The events a review session writes to an ADW run journal (ADR 0082 S3).
//!
//! A [`ReviewEvent`] is one fact about one session: it opened, a finding was
//! recorded or changed state, a file's coverage was recorded, a decision was
//! made, or it closed. Every type here is a pure serde value. None names a
//! journal kind and nothing here folds events into a
//! [`ReviewSession`](crate::ReviewSession): the record kind names and the
//! encoding live in `omp-journal`, and the fold belongs to a later slice.
//!
//! Payload fields are frozen at revision 1 of their kind. Changing one means a
//! new revision, never an edit in place.

use omp_core::Str;
use serde::{Deserialize, Serialize};

use crate::{
	FileCoverage, Finding, FindingId, FindingState, ReviewDecision, ReviewSessionId, ReviewSource,
	ReviewTarget, Revision,
};

/// The two revisions a session's findings and coverage were recorded against.
///
/// Every event after [`SessionOpened`] carries one, so a later fold can check
/// it against the target the session opened with.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ReviewBinding {
	/// The revision the change is measured from.
	pub baseline:  Revision,
	/// The revision under review.
	pub candidate: Revision,
}

/// How a session ended.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionOutcome {
	/// The review ran to its end.
	Completed,
	/// The review stopped before its end.
	Abandoned {
		/// Why it stopped.
		reason: Str,
	},
}

/// Payload of `review.session.opened`: a session began.
///
/// A re-dispatched attempt opens a new session. A session whose attempt never
/// settled is left unclosed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionOpened {
	/// The session this event opens.
	pub session:   ReviewSessionId,
	/// The ADW run that produced the session.
	pub run:       Str,
	/// The ADW phase that produced the session.
	pub phase:     Str,
	/// The 1-based attempt of that phase that produced the session.
	pub attempt:   u32,
	/// What is reviewed.
	pub target:    ReviewTarget,
	/// Who takes part in the review.
	pub reviewers: Vec<ReviewSource>,
}

/// Payload of `review.finding.recorded`: a reviewer raised a finding.
///
/// The finding is the S2 [`Finding`] whole. It is recorded in state `Open`;
/// checking that is the fold's work, not this type's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FindingRecorded {
	/// The session the finding belongs to.
	pub session: ReviewSessionId,
	/// The revisions the finding was recorded against.
	pub binding: ReviewBinding,
	/// The finding.
	pub finding: Finding,
}

/// Payload of `review.finding.transitioned`: a finding changed state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FindingTransitioned {
	/// The session the finding belongs to.
	pub session: ReviewSessionId,
	/// The revisions the transition was recorded against.
	pub binding: ReviewBinding,
	/// The finding that moved.
	pub finding: FindingId,
	/// The state it left.
	pub from:    FindingState,
	/// The state it entered.
	pub to:      FindingState,
}

/// Payload of `review.coverage.recorded`: one file's coverage was recorded.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CoverageRecorded {
	/// The session the coverage belongs to.
	pub session: ReviewSessionId,
	/// The revisions the coverage was recorded against.
	pub binding: ReviewBinding,
	/// The file and whether it was reviewed.
	pub file:    FileCoverage,
}

/// Payload of `review.disposition.decided`: a review decision was recorded.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DispositionDecided {
	/// The session the decision belongs to.
	pub session:  ReviewSessionId,
	/// The revisions the decision was recorded against.
	pub binding:  ReviewBinding,
	/// The decision. It is the value only, not a permission.
	pub decision: ReviewDecision,
}

/// Payload of `review.session.closed`: a session ended.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionClosed {
	/// The session that ended.
	pub session: ReviewSessionId,
	/// The revisions the session ended against.
	pub binding: ReviewBinding,
	/// How it ended.
	pub outcome: SessionOutcome,
}

/// One review fact written to a run journal.
///
/// One variant per record kind, so a `match` over events grows by one arm per
/// kind. The journal picks the record kind from the variant and writes the
/// payload struct alone; the kind names live in `omp-journal`.
///
/// It is not `Eq`: a [`Finding`] holds a floating-point confidence.
#[derive(Clone, Debug, PartialEq)]
pub enum ReviewEvent {
	/// A session began.
	SessionOpened(SessionOpened),
	/// A finding was recorded.
	FindingRecorded(FindingRecorded),
	/// A finding changed state.
	FindingTransitioned(FindingTransitioned),
	/// One file's coverage was recorded.
	CoverageRecorded(CoverageRecorded),
	/// A review decision was recorded.
	DispositionDecided(DispositionDecided),
	/// A session ended.
	SessionClosed(SessionClosed),
}

// ADR 0082 S3 decision 3(a). Measured on BuildBuddy at 6271a9f259: 288 bytes,
// the largest variant FindingRecorded. The second-largest is
// FindingTransitioned at 160, a gap of 128, under clippy's large_enum_variant
// threshold of 200.
const _: () = assert!(std::mem::size_of::<ReviewEvent>() <= 288, "ReviewEvent must stay compact");

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::*;
	use crate::{
		FileCoverageStatus, IncompleteReason, Recorded,
		test_support::{agent, finding, range, revision, round_trip},
	};

	fn session() -> ReviewSessionId {
		ReviewSessionId::from("S-1")
	}

	fn binding() -> ReviewBinding {
		ReviewBinding { baseline: revision('a'), candidate: revision('b') }
	}

	/// One event of every kind, in the order a session writes them.
	fn every_kind() -> Vec<ReviewEvent> {
		vec![
			ReviewEvent::SessionOpened(SessionOpened {
				session:   session(),
				run:       Str::new("01RUN"),
				phase:     Str::new("review"),
				attempt:   2,
				target:    range(),
				reviewers: vec![agent()],
			}),
			ReviewEvent::FindingRecorded(FindingRecorded {
				session: session(),
				binding: binding(),
				finding: finding("F-1"),
			}),
			ReviewEvent::FindingTransitioned(FindingTransitioned {
				session: session(),
				binding: binding(),
				finding: FindingId::from("F-1"),
				from:    FindingState::Open,
				to:      FindingState::Fixed,
			}),
			ReviewEvent::CoverageRecorded(CoverageRecorded {
				session: session(),
				binding: binding(),
				file:    FileCoverage {
					file_path: Str::new("src/lib.rs"),
					status:    FileCoverageStatus::Incomplete { reason: IncompleteReason::Truncated },
				},
			}),
			ReviewEvent::DispositionDecided(DispositionDecided {
				session:  session(),
				binding:  binding(),
				decision: ReviewDecision::Revise,
			}),
			ReviewEvent::SessionClosed(SessionClosed {
				session: session(),
				binding: binding(),
				outcome: SessionOutcome::Abandoned { reason: Str::new("attempt superseded") },
			}),
		]
	}

	/// The payload of an event as one JSON value: what a journal record holds.
	fn payload(event: &ReviewEvent) -> Value {
		match event {
			ReviewEvent::SessionOpened(payload) => serde_json::to_value(payload),
			ReviewEvent::FindingRecorded(payload) => serde_json::to_value(payload),
			ReviewEvent::FindingTransitioned(payload) => serde_json::to_value(payload),
			ReviewEvent::CoverageRecorded(payload) => serde_json::to_value(payload),
			ReviewEvent::DispositionDecided(payload) => serde_json::to_value(payload),
			ReviewEvent::SessionClosed(payload) => serde_json::to_value(payload),
		}
		.expect("serialize an event payload")
	}

	/// Reads `payload` back as the same kind as `like`.
	fn read_back(like: &ReviewEvent, payload: Value) -> ReviewEvent {
		match like {
			ReviewEvent::SessionOpened(_) => {
				ReviewEvent::SessionOpened(serde_json::from_value(payload).expect("session opened"))
			},
			ReviewEvent::FindingRecorded(_) => {
				ReviewEvent::FindingRecorded(serde_json::from_value(payload).expect("finding recorded"))
			},
			ReviewEvent::FindingTransitioned(_) => ReviewEvent::FindingTransitioned(
				serde_json::from_value(payload).expect("finding transitioned"),
			),
			ReviewEvent::CoverageRecorded(_) => ReviewEvent::CoverageRecorded(
				serde_json::from_value(payload).expect("coverage recorded"),
			),
			ReviewEvent::DispositionDecided(_) => ReviewEvent::DispositionDecided(
				serde_json::from_value(payload).expect("disposition decided"),
			),
			ReviewEvent::SessionClosed(_) => {
				ReviewEvent::SessionClosed(serde_json::from_value(payload).expect("session closed"))
			},
		}
	}

	#[test]
	fn review_event_round_trips_through_json_for_every_kind() {
		let mut seen = [false; 6];
		for event in every_kind() {
			// No wildcard: a seventh kind stops this test compiling until it has a sample.
			let slot = match &event {
				ReviewEvent::SessionOpened(_) => 0,
				ReviewEvent::FindingRecorded(_) => 1,
				ReviewEvent::FindingTransitioned(_) => 2,
				ReviewEvent::CoverageRecorded(_) => 3,
				ReviewEvent::DispositionDecided(_) => 4,
				ReviewEvent::SessionClosed(_) => 5,
			};
			seen[slot] = true;
			let text = serde_json::to_string(&payload(&event)).expect("write the payload");
			let value: Value = serde_json::from_str(&text).expect("parse the payload");
			assert_eq!(read_back(&event, value), event);
		}
		assert!(seen.iter().all(|kind| *kind), "every kind has a sample: {seen:?}");
	}

	#[test]
	fn finding_recorded_carries_the_s2_finding_unchanged() {
		let unknowns =
			Finding { category: Recorded::Unknown, source: Recorded::Unknown, ..finding("F-2") };
		for original in [finding("F-1"), unknowns] {
			let recorded =
				FindingRecorded { session: session(), binding: binding(), finding: original.clone() };
			let value = serde_json::to_value(&recorded).expect("serialize");
			assert_eq!(value["finding"], serde_json::to_value(&original).expect("serialize finding"));
			assert_eq!(round_trip(&recorded).finding, original);
		}
	}

	#[test]
	fn payload_wire_shapes_are_frozen_at_revision_1() {
		let keys: Vec<Vec<String>> = every_kind()
			.iter()
			.map(|event| {
				let Value::Object(fields) = payload(event) else {
					panic!("an event payload is a JSON object");
				};
				let mut names: Vec<String> = fields.keys().cloned().collect();
				names.sort();
				names
			})
			.collect();
		assert_eq!(
			json!(keys),
			json!([
				["attempt", "phase", "reviewers", "run", "session", "target"],
				["binding", "finding", "session"],
				["binding", "finding", "from", "session", "to"],
				["binding", "file", "session"],
				["binding", "decision", "session"],
				["binding", "outcome", "session"],
			])
		);
		assert_eq!(
			serde_json::to_value(SessionOutcome::Completed).expect("serialize"),
			json!({"kind": "completed"})
		);
		assert_eq!(
			serde_json::to_value(SessionOutcome::Abandoned { reason: Str::new("superseded") })
				.expect("serialize"),
			json!({"kind": "abandoned", "reason": "superseded"})
		);
	}
}
