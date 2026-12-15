//! Fixtures shared by the unit tests of this crate.

use omp_core::Str;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
	Finding, FindingCategory, FindingDetails, FindingId, FindingPriority, FindingPublication,
	FindingState, Recorded, ReviewSource, ReviewTarget, Revision, SourceRef, TargetRef,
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
