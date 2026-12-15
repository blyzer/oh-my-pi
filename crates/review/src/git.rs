//! Resolved revisions and the git ref range a review targets.

use std::sync::Arc;

use omp_core::Str;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const SHA1_HEX_LEN: usize = 40;
const SHA256_HEX_LEN: usize = 64;

/// A resolved, immutable git commit id in lowercase hexadecimal.
///
/// ADR 0082 B3 and B4 bind coverage and findings to exact commit ids, never to
/// names that can move. The type accepts 40 characters (SHA-1) or 64 (SHA-256)
/// of `0-9a-f` and nothing else, on every path including serde, which a plain
/// branded string id cannot enforce. Uppercase is refused so one commit has one
/// spelling.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Str", into = "Str")]
pub struct Revision(Str);

/// Why text is not a resolved revision.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum RevisionError {
	/// The text is neither 40 nor 64 characters long, so it is not a commit id.
	#[error("revision is {length} bytes long, expected 40 or 64")]
	Length {
		/// Byte length of the rejected text.
		length: usize,
	},
	/// The text holds a character outside `0-9a-f`.
	#[error("revision holds a character that is not lowercase hexadecimal")]
	NotLowercaseHex,
}

impl Revision {
	/// Validates untrusted text as a resolved revision.
	pub fn parse(text: &str) -> Result<Self, RevisionError> {
		check_revision(text)?;
		Ok(Self(Str::new(text)))
	}

	/// Borrows the commit id.
	pub fn as_str(&self) -> &str {
		self.0.as_str()
	}
}

impl TryFrom<Str> for Revision {
	type Error = RevisionError;

	fn try_from(value: Str) -> Result<Self, Self::Error> {
		check_revision(value.as_str())?;
		Ok(Self(value))
	}
}

impl From<Revision> for Str {
	fn from(value: Revision) -> Self {
		value.0
	}
}

fn check_revision(text: &str) -> Result<(), RevisionError> {
	let length = text.len();
	if length != SHA1_HEX_LEN && length != SHA256_HEX_LEN {
		return Err(RevisionError::Length { length });
	}
	if !text
		.bytes()
		.all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
	{
		return Err(RevisionError::NotLowercaseHex);
	}
	Ok(())
}

/// What a review looked at, as a git ref range.
///
/// ADR 0082 G3 makes the target an enum of git ref ranges and B4 fixes the
/// first variant, `RefRange`, with resolved revisions. Other variants are
/// deferred by the owner.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
	/// The change that `head` makes relative to `base`.
	RefRange {
		/// The revision the change is measured from.
		base: Revision,
		/// The revision under review.
		head: Revision,
	},
}

impl ReviewTarget {
	/// The base and head revisions, in that order.
	pub const fn endpoints(&self) -> (&Revision, &Revision) {
		match self {
			Self::RefRange { base, head } => (base, head),
		}
	}
}

/// A shared, immutable handle to a [`ReviewTarget`].
///
/// A finding records the range it was raised on and every journal record clones
/// the finding, so the two-revision range is held once behind an `Arc`. The
/// handle is one pointer wide, a clone is a reference-count bump, and equality
/// and hashing forward to the target. It serializes as the target itself, so
/// the wire form is the one `ReviewTarget` already has.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TargetRef(Arc<ReviewTarget>);

impl TargetRef {
	/// Holds `target` behind a shared handle.
	pub fn new(target: ReviewTarget) -> Self {
		Self(Arc::new(target))
	}

	/// Borrows the target the handle holds.
	pub fn as_target(&self) -> &ReviewTarget {
		&self.0
	}
}

impl From<ReviewTarget> for TargetRef {
	fn from(target: ReviewTarget) -> Self {
		Self::new(target)
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::test_support::{range, revision, round_trip};

	#[test]
	fn parse_accepts_sha1_and_sha256_lowercase_hex() {
		assert!(Revision::parse(&"a".repeat(40)).is_ok());
		assert!(Revision::parse(&"0123456789abcdef".repeat(4)).is_ok());
	}

	#[test]
	fn parse_rejects_names_wrong_lengths_and_non_lowercase_hex() {
		assert_eq!(Revision::parse("main"), Err(RevisionError::Length { length: 4 }));
		assert_eq!(Revision::parse(&"a".repeat(41)), Err(RevisionError::Length { length: 41 }));
		assert_eq!(Revision::parse(&"A".repeat(40)), Err(RevisionError::NotLowercaseHex));
		assert_eq!(Revision::parse(&"g".repeat(40)), Err(RevisionError::NotLowercaseHex));
	}

	#[test]
	fn serde_enforces_the_same_rule_as_parse() {
		assert!(serde_json::from_value::<Revision>(json!("main")).is_err());
		assert!(serde_json::from_value::<Revision>(json!("A".repeat(40))).is_err());
		let decoded: Revision =
			serde_json::from_value(json!("b".repeat(40))).expect("valid revision");
		assert_eq!(decoded, revision('b'));
		assert_eq!(
			serde_json::to_value(&decoded).expect("serialize revision"),
			json!("b".repeat(40))
		);
	}

	#[test]
	fn ref_range_round_trips_with_a_tagged_wire_form() {
		let target = range();
		assert_eq!(round_trip(&target), target);
		assert_eq!(
			serde_json::to_value(&target).expect("serialize target"),
			json!({"kind": "ref_range", "base": "a".repeat(40), "head": "b".repeat(40)})
		);
	}

	#[test]
	fn endpoints_name_base_then_head() {
		let target = range();
		assert_eq!(target.endpoints(), (&revision('a'), &revision('b')));
	}
}
