//! Explicit "not recorded" marker for fields a historical record lacks.

use serde::{Deserialize, Serialize};

/// A value that a stored record may not hold.
///
/// ADR 0082 G11 and B5: data that a `review@1` record lacks stays explicitly
/// unknown when it is read. It is never defaulted to a value such as `Open`, an
/// empty coverage or an agent source. This type has no `Default`, no conversion
/// from `Option` and no serde default, so a field that is absent from the wire
/// fails to decode, and `Unknown` appears only where a writer put it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Recorded<T> {
	/// The record held this value.
	Known(T),
	/// The record did not hold this value and none is assumed.
	Unknown,
}

impl<T> Recorded<T> {
	/// Borrows the value when the record held one.
	pub const fn known(&self) -> Option<&T> {
		match self {
			Self::Known(value) => Some(value),
			Self::Unknown => None,
		}
	}

	/// Whether the record lacked this value.
	pub const fn is_unknown(&self) -> bool {
		matches!(self, Self::Unknown)
	}
}

impl<T> From<T> for Recorded<T> {
	fn from(value: T) -> Self {
		Self::Known(value)
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::test_support::round_trip;

	#[test]
	fn known_and_unknown_round_trip_with_distinct_wire_forms() {
		let known = Recorded::Known(7_u8);
		let unknown = Recorded::<u8>::Unknown;
		assert_eq!(round_trip(&known), known);
		assert_eq!(round_trip(&unknown), unknown);
		assert_eq!(
			serde_json::to_value(&known).expect("serialize known"),
			json!({"status": "known", "value": 7})
		);
		assert_eq!(
			serde_json::to_value(&unknown).expect("serialize unknown"),
			json!({"status": "unknown"})
		);
	}

	#[test]
	fn an_absent_value_never_decodes_as_unknown() {
		assert!(serde_json::from_value::<Recorded<u8>>(json!({"status": "known"})).is_err());
		assert!(serde_json::from_value::<Recorded<u8>>(json!({})).is_err());
		assert!(serde_json::from_value::<Recorded<u8>>(json!(null)).is_err());
	}

	#[test]
	fn known_borrows_only_a_recorded_value() {
		assert_eq!(Recorded::Known(3_u8).known(), Some(&3));
		assert_eq!(Recorded::<u8>::Unknown.known(), None);
		assert!(Recorded::<u8>::Unknown.is_unknown());
		assert!(!Recorded::from(3_u8).is_unknown());
	}
}
