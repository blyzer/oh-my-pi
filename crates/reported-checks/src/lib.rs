//! Provider-reported check status (ADR 0053, `VerificationIR` slice 2).
//!
//! A [`ReportedCheck`] is what a CI provider or a forge *says*. It is not what
//! the host established: it carries no evidence, no scope and no outcome, and
//! this crate builds no admission step, so a reported item is never turned into
//! a `CheckObservation` and cannot change a gate verdict.
//!
//! The type is in memory only in slice 2. Version it by payload name if it is
//! ever journaled (slice 1 draft VIR-O4,
//! `docs/research/adr0053-verification-ir-slice1-draft.md`; ADR 0053 itself has
//! O1 to O3 only).

use omp_core::Str;
use omp_forge::{Check, CheckState};
use serde::{Deserialize, Serialize};

/// Which adapter reported an item.
///
/// There is no `green_loop` variant: that cache is never admitted and is not in
/// the slice 2 type (slice 1 draft VIR-O9,
/// `docs/research/adr0053-verification-ir-slice1-draft.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedSource {
	/// An `omp-ci` pipeline job. The adapter arrives in slice 3.
	Ci,
	/// An `omp_forge::Check`.
	Forge,
}

/// The state a provider reported, collapsed onto six values.
///
/// `ReportedSuccess` and `ReportedFailure` say *reported* on purpose: a
/// provider's success is not a host-established pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedState {
	/// Not finished: queued, running or waiting on a manual action.
	Pending,
	/// The provider reported success.
	ReportedSuccess,
	/// The provider reported failure.
	ReportedFailure,
	/// The item errored before it could pass or fail.
	Errored,
	/// The item does not apply, or was skipped.
	SkippedOrNeutral,
	/// The item was cancelled.
	Cancelled,
}

impl From<CheckState> for ReportedState {
	fn from(state: CheckState) -> Self {
		// A total match: `CheckState` is an exhaustive enum, so an unknown
		// state cannot occur here. The rule for an unknown state on decode
		// belongs to the first slice that decodes a batch.
		match state {
			CheckState::Pending => Self::Pending,
			CheckState::Success => Self::ReportedSuccess,
			CheckState::Failure => Self::ReportedFailure,
			CheckState::Error => Self::Errored,
			CheckState::Neutral => Self::SkippedOrNeutral,
		}
	}
}

/// One item as a provider reported it. Fields are as reported, except that an
/// empty `web_url` is `None` (adapters and decoder). The decoder normalises no
/// other field, and none is checked against the host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedCheck {
	/// Which adapter reported it.
	pub source:      ReportedSource,
	/// Provider that owns the item, as a string. `None` when the source has
	/// none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub provider:    Option<Str>,
	/// Opaque provider id of this item. `None` when the source has none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub id:          Option<Str>,
	/// The pipeline a job belongs to. `None` when the source has none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pipeline_id: Option<Str>,
	/// Name as reported; never normalised. May be empty.
	pub name:        Str,
	/// Reported state.
	pub state:       ReportedState,
	/// The flag as `forge::Check` carries it; the host decides which checks are
	/// required. Read by nothing in slice 2: only the policy's own required
	/// flag ever counts toward a verdict.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub required:    Option<bool>,
	/// Revision the item ran against. `None` when the source has none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision:    Option<Str>,
	/// Browser URL. An empty string is `None`, from the adapter and when
	/// decoded from the wire.
	#[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "non_empty")]
	pub web_url:     Option<Str>,
}

/// Decode an optional string, mapping `""` to `None`.
fn non_empty<'de, D>(deserializer: D) -> Result<Option<Str>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	Ok(Option::<Str>::deserialize(deserializer)?.filter(|value| !value.is_empty()))
}
impl From<&Check> for ReportedCheck {
	fn from(check: &Check) -> Self {
		Self {
			source:      ReportedSource::Forge,
			provider:    None,
			id:          None,
			pipeline_id: None,
			name:        check.name.clone(),
			state:       check.state.into(),
			required:    Some(check.required),
			revision:    None,
			web_url:     check.web_url.clone().filter(|url| !url.is_empty()),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const ALL_STATES: [CheckState; 5] = [
		CheckState::Pending,
		CheckState::Success,
		CheckState::Failure,
		CheckState::Error,
		CheckState::Neutral,
	];

	#[test]
	fn every_check_state_maps_per_the_draft_table() {
		let expected = [
			ReportedState::Pending,
			ReportedState::ReportedSuccess,
			ReportedState::ReportedFailure,
			ReportedState::Errored,
			ReportedState::SkippedOrNeutral,
		];
		for (state, want) in ALL_STATES.into_iter().zip(expected) {
			assert_eq!(ReportedState::from(state), want, "{state:?}");
		}
	}

	#[test]
	fn a_neutral_check_does_not_become_a_reported_success() {
		// `CheckState::satisfies_required` is true only for `Success`; the
		// reported mapping must not blur `Neutral` into success.
		assert_ne!(ReportedState::from(CheckState::Neutral), ReportedState::ReportedSuccess);
		assert!(!CheckState::Neutral.satisfies_required());
	}

	#[test]
	fn a_forge_check_carries_only_what_forge_reports() {
		let check = Check::new("build", CheckState::Failure, true).with_web_url("https://x/y");
		let got = ReportedCheck::from(&check);
		assert_eq!(got.source, ReportedSource::Forge);
		assert_eq!(got.name.as_str(), "build");
		assert_eq!(got.state, ReportedState::ReportedFailure);
		assert_eq!(got.required, Some(true));
		assert_eq!(got.web_url.as_deref(), Some("https://x/y"));
		// `forge::Check` has no provider, id, pipeline or revision.
		assert!(got.provider.is_none() && got.id.is_none());
		assert!(got.pipeline_id.is_none() && got.revision.is_none());
	}

	#[test]
	fn required_is_copied_in_both_directions() {
		for required in [true, false] {
			let check = Check::new("t", CheckState::Pending, required);
			assert_eq!(ReportedCheck::from(&check).required, Some(required));
		}
	}
	#[test]
	fn an_empty_web_url_on_the_wire_is_none() {
		let json = r#"{"source":"forge","name":"t","state":"pending","web_url":""}"#;
		let got: ReportedCheck = serde_json::from_str(json).expect("decode");
		assert_eq!(got.web_url, None);
	}
	#[test]
	fn an_unknown_state_or_source_is_refused() {
		let state = r#"{"source":"forge","name":"t","state":"bogus"}"#;
		let source = r#"{"source":"bogus","name":"t","state":"pending"}"#;
		assert!(serde_json::from_str::<ReportedCheck>(state).is_err());
		assert!(serde_json::from_str::<ReportedCheck>(source).is_err());
	}
	#[test]
	fn an_empty_web_url_is_none() {
		let check = Check::new("lint", CheckState::Success, false).with_web_url("");
		assert_eq!(ReportedCheck::from(&check).web_url, None);
	}

	#[test]
	fn the_name_is_never_normalised() {
		let check = Check::new("  Build / Linux  ", CheckState::Pending, false);
		assert_eq!(ReportedCheck::from(&check).name.as_str(), "  Build / Linux  ");
	}

	#[test]
	fn the_wire_form_is_snake_case_and_omits_absent_fields() {
		let got = ReportedCheck::from(&Check::new("t", CheckState::Neutral, false));
		let json = serde_json::to_value(&got).expect("serialise");
		assert_eq!(json["source"], "forge");
		assert_eq!(json["state"], "skipped_or_neutral");
		for absent in ["provider", "id", "pipeline_id", "revision", "web_url"] {
			assert!(json.get(absent).is_none(), "{absent} must be omitted when absent");
		}
	}

	#[test]
	fn an_unknown_field_is_refused() {
		let json = r#"{"source":"forge","name":"t","state":"pending","bogus":1}"#;
		let err = serde_json::from_str::<ReportedCheck>(json).expect_err("deny_unknown_fields");
		assert!(err.to_string().contains("bogus"), "{err}");
	}

	#[test]
	fn the_wire_form_round_trips() {
		let got = ReportedCheck::from(&Check::new("t", CheckState::Error, true).with_web_url("u"));
		let back: ReportedCheck =
			serde_json::from_str(&serde_json::to_string(&got).expect("ser")).expect("de");
		assert_eq!(back, got);
	}
}
