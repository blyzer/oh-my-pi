//! Typed references to the texts of an ADW run (ADR 0053 D6-G13, items 10
//! and 11).
//!
//! Unrestricted text, such as the feedback of a judge, lies sealed in the
//! per-run evidence store and expires with the run. A record holds one of
//! these references in its place. It has no byte of the text and no hash of it
//! either: the hash is that of the sealed bytes, so a journal, which has no
//! limit, gives nothing from which a short secret could be guessed. No field
//! is one that blob collection takes for a root
//! ([`crate::gc::journal_blob_roots`]), so a reference cannot keep the text
//! past its limit.

use omp_core::{Hash32, Str, Ulid};
use serde::{Deserialize, Serialize};

/// What a text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum TextKind {
	/// The feedback of a rejection.
	Feedback,
	/// An evidence reference that a judge wrote and the host did not resolve.
	Reference,
	/// A criterion id that the phase does not declare.
	CriterionId,
	/// The text of an error or of a command.
	Detail,
}

/// Whether a text passed a check for secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum TextCheck {
	/// An accepted scanner passed the text. Nothing writes this value: no
	/// scanner is accepted yet.
	Passed,
	/// No check ran, so the text can hold a secret. A value of a newer build
	/// reads as this one.
	#[serde(other)]
	Unchecked,
}

/// Why a text is not in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "kebab-case")]
pub enum NotStored {
	/// No approved provider gave a key, so the text could not be sealed.
	NoKey,
	/// A dispatch of the run was not wholly confined, so its programs could
	/// read the store.
	NotConfined,
	/// The run has no valid retention record, so the text has no limit.
	NoRetentionRecord,
	/// The limit of the run had passed.
	Expired,
	/// The store could not be written, or it is not private to this user.
	PutFailed,
}

/// Whether the store holds a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextState {
	/// The sealed text was on disk before this value was recorded.
	Stored {
		/// SHA-256 of the sealed bytes, which is their address in the store.
		sha256: Hash32,
		/// Length of the sealed bytes.
		len:    u64,
	},
	/// The text was not kept.
	NotStored {
		/// Why.
		cause: NotStored,
	},
}

/// The reference that a record of a run journal holds in place of a text. The
/// record gives the run, the phase and the attempt, and the retention record
/// gives the limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRef {
	/// What the text is.
	pub kind:      TextKind,
	/// The place from 0 in the `criteria` of the record, for a
	/// [`TextKind::Reference`] and a [`TextKind::CriterionId`] only. A place and
	/// not an id: two criteria that the phase does not declare have no id that
	/// could tell them apart.
	pub criterion: Option<u32>,
	/// For a [`TextKind::Reference`] the place in the `evidence` of that
	/// criterion, for a [`TextKind::Detail`] the place among the texts of the
	/// record, otherwise 0. No two texts of one record share the kind, the
	/// criterion and the index.
	pub index:     u32,
	/// Whether the text passed a check for secrets.
	pub check:     TextCheck,
	/// Whether and where the store holds it.
	pub state:     TextState,
}

/// The complete reference, for a place outside the run journal such as the
/// session of a retry: it names the run, the attempt and the limit itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceReference {
	/// The run id (a ULID).
	pub run:      Str,
	/// The phase.
	pub phase:    Str,
	/// The 1-based attempt ordinal.
	pub attempt:  u32,
	/// The limit of the run in Unix milliseconds. From this instant on the
	/// reference resolves to "expired".
	pub limit_ms: u64,
	/// The text.
	pub text:     TextRef,
}

impl EvidenceReference {
	/// Completes `text` with the place where its record lies.
	#[must_use]
	pub fn new(run: Ulid, phase: Str, attempt: u32, limit_ms: u64, text: TextRef) -> Self {
		Self { run: Str::new(run.to_string()), phase, attempt, limit_ms, text }
	}
}
