//! Who produced a finding.

use std::sync::Arc;

use omp_core::Str;
use serde::{Deserialize, Serialize};

/// The origin of a finding or the identity of a reviewer.
///
/// ADR 0082 G9 and B9. The finding itself has no separate reviewer field: the
/// reviewer identity lives only here.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewSource {
	/// A person.
	Human {
		/// Stable handle of the person.
		handle: Str,
	},
	/// An agent running one review area.
	///
	/// An area name alone does not identify who produced a finding, so the
	/// stable reviewer identity is required next to it (B9).
	Agent {
		/// Review area the agent ran, the `pr-review` `config.area`.
		area:       Str,
		/// Stable identity of the reviewer or agent.
		reviewer:   Str,
		/// Identity of the subagent invocation, where available.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		invocation: Option<Str>,
		/// Model that answered, where available.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		model:      Option<Str>,
	},
}

/// A shared, immutable handle to a [`ReviewSource`].
///
/// A finding names its source and every journal record clones the finding, so
/// the four-string `Agent` form is held once behind an `Arc`. The handle is one
/// pointer wide, a clone is a reference-count bump, and equality and hashing
/// forward to the source. It serializes as the source itself, so the wire form
/// is the one `ReviewSource` already has.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceRef(Arc<ReviewSource>);

impl SourceRef {
	/// Holds `source` behind a shared handle.
	pub fn new(source: ReviewSource) -> Self {
		Self(Arc::new(source))
	}

	/// Borrows the source the handle holds.
	pub fn as_source(&self) -> &ReviewSource {
		&self.0
	}
}

impl From<ReviewSource> for SourceRef {
	fn from(source: ReviewSource) -> Self {
		Self::new(source)
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::test_support::{agent, round_trip};

	#[test]
	fn human_and_agent_round_trip_with_tagged_wire_forms() {
		let human = ReviewSource::Human { handle: Str::new("alice") };
		assert_eq!(round_trip(&human), human);
		assert_eq!(
			serde_json::to_value(&human).expect("serialize human"),
			json!({"kind": "human", "handle": "alice"})
		);

		let agent = agent();
		assert_eq!(round_trip(&agent), agent);
		assert_eq!(
			serde_json::to_value(&agent).expect("serialize agent"),
			json!({
				"kind": "agent",
				"area": "security",
				"reviewer": "reviewer-1",
				"invocation": "run-7/agent-2",
				"model": "model-alpha",
			})
		);
	}

	#[test]
	fn optional_agent_facts_are_omitted_when_absent_and_decode_without_them() {
		let sparse = ReviewSource::Agent {
			area:       Str::new("security"),
			reviewer:   Str::new("reviewer-1"),
			invocation: None,
			model:      None,
		};
		let encoded = serde_json::to_value(&sparse).expect("serialize sparse agent");
		assert_eq!(encoded, json!({"kind": "agent", "area": "security", "reviewer": "reviewer-1"}));
		assert_eq!(round_trip(&sparse), sparse);
	}

	#[test]
	fn an_area_alone_does_not_identify_an_agent() {
		let area_only = json!({"kind": "agent", "area": "security"});
		assert!(serde_json::from_value::<ReviewSource>(area_only).is_err());
	}
}
