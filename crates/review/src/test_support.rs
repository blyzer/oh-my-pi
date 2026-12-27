//! Fixtures shared by the unit tests of this crate.

use omp_core::Str;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
	CoverageRecorded, DispositionDecided, FileCoverage, FileCoverageStatus, Finding,
	FindingCategory, FindingDetails, FindingId, FindingPriority, FindingPublication,
	FindingRecorded, FindingState, FindingTransitioned, Recorded, ReviewBinding, ReviewDecision,
	ReviewEvent, ReviewSessionId, ReviewSource, ReviewTarget, Revision, SessionClosed,
	SessionOpened, SessionOutcome, SourceRef, TargetRef,
};

/// Serializes then deserializes a value, so a test sees what a journal sees.
pub fn round_trip<T>(value: &T) -> T
where
	T: Serialize + DeserializeOwned,
{
	let encoded = serde_json::to_string(value).expect("serialize review type");
	serde_json::from_str(&encoded).expect("deserialize review type")
}

/// A 40-character lowercase hex revision made of one repeated digit.
pub fn revision(fill: char) -> Revision {
	Revision::parse(&fill.to_string().repeat(40)).expect("forty lowercase hex characters")
}

/// The range from revision `a…` to revision `b…`.
pub fn range() -> ReviewTarget {
	ReviewTarget::RefRange { base: revision('a'), head: revision('b') }
}

/// An agent source with every optional fact present.
pub fn agent() -> ReviewSource {
	ReviewSource::Agent {
		area:       Str::new("security"),
		reviewer:   Str::new("reviewer-1"),
		invocation: Some(Str::new("run-7/agent-2")),
		model:      Some(Str::new("model-alpha")),
	}
}

/// S1 finding details.
pub fn details() -> FindingDetails {
	FindingDetails {
		title:      Str::new("Off by one"),
		body:       Str::new("The loop skips the last item."),
		priority:   FindingPriority::P1,
		confidence: 0.8,
		file_path:  Str::new("src/lib.rs"),
		line_start: 10,
		line_end:   12,
	}
}

/// A finding whose every recorded field is known.
pub fn finding(id: &str) -> Finding {
	Finding {
		id:          FindingId::from(id),
		details:     details(),
		target:      Recorded::Known(TargetRef::from(range())),
		category:    Recorded::Known(FindingCategory::BlockingIssue),
		source:      Recorded::Known(SourceRef::from(agent())),
		state:       Recorded::Known(FindingState::Open),
		publication: Recorded::Known(FindingPublication::Local),
		anchor:      Some(Str::new("for i in 0..len - 1 {")),
	}
}

/// A session id with the base and head of its target, and the S3 events
/// bound to them.
#[derive(Clone, Copy)]
pub struct At(pub &'static str, pub char, pub char);

pub const S0: At = At("S-0", 'a', 'b');
pub const S1: At = At("S-1", 'a', 'c');
pub const S2: At = At("S-2", 'a', 'd');

pub fn target(base: char, head: char) -> ReviewTarget {
	ReviewTarget::RefRange { base: revision(base), head: revision(head) }
}

impl At {
	pub fn id(self) -> ReviewSessionId {
		ReviewSessionId::from(self.0)
	}

	pub fn binding(self) -> ReviewBinding {
		ReviewBinding { baseline: revision(self.1), candidate: revision(self.2) }
	}

	pub fn opened_attempt(self, attempt: u32) -> ReviewEvent {
		ReviewEvent::SessionOpened(SessionOpened {
			session: self.id(),
			run: Str::new("01RUN"),
			phase: Str::new("review"),
			attempt,
			target: target(self.1, self.2),
			reviewers: vec![agent()],
		})
	}

	pub fn opened(self) -> ReviewEvent {
		self.opened_attempt(1)
	}

	pub fn recorded(self, finding: Finding) -> ReviewEvent {
		ReviewEvent::FindingRecorded(FindingRecorded {
			session: self.id(),
			binding: self.binding(),
			finding,
		})
	}

	pub fn moved(self, finding: &str, from: FindingState, to: FindingState) -> ReviewEvent {
		ReviewEvent::FindingTransitioned(FindingTransitioned {
			session: self.id(),
			binding: self.binding(),
			finding: FindingId::from(finding),
			from,
			to,
		})
	}

	pub fn covered(self, path: &str, status: FileCoverageStatus) -> ReviewEvent {
		ReviewEvent::CoverageRecorded(CoverageRecorded {
			session: self.id(),
			binding: self.binding(),
			file:    FileCoverage { file_path: Str::new(path), status },
		})
	}

	pub fn decided(self, decision: ReviewDecision) -> ReviewEvent {
		ReviewEvent::DispositionDecided(DispositionDecided {
			session: self.id(),
			binding: self.binding(),
			decision,
		})
	}

	pub fn closed_with(self, outcome: SessionOutcome) -> ReviewEvent {
		ReviewEvent::SessionClosed(SessionClosed {
			session: self.id(),
			binding: self.binding(),
			outcome,
		})
	}

	pub fn closed(self) -> ReviewEvent {
		self.closed_with(SessionOutcome::Completed)
	}
}
