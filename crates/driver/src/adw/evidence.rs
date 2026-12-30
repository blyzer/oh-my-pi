//! The evidence store of one ADW run (ADR 0053 D6-G13, items 8 to 11).
//!
//! Text that a judge or a command wrote is unchecked: it can hold a secret, and
//! no scanner is accepted yet. The owner allows it on disk only here, in a
//! store that is encrypted, closed to others and bound to the retention limit
//! of the run. When one of these protections is missing the text is not
//! stored, in any form, and [`EvidenceError::cause`] says which one.
//!
//! - *Encrypted.* Each text is sealed with AES-256-GCM before its first byte
//!   reaches the disk. The key comes from the credential store of the operating
//!   system ([`super::key_provider`]). The seal covers the retention record and
//!   the place of the text, so a text that is moved to another run, attempt or
//!   criterion does not open there.
//! - *Closed to others.* The directories have the mode 0700 and the files 0600.
//!   Sandboxed commands cannot read `<data>/adw/runs`
//!   ([`omp_envd::exec_settings`]). A run with a dispatch that was not wholly
//!   confined stores nothing ([`wholly_confined`]).
//! - *Time-bound.* A store exists only for a run with a valid
//!   [`RetentionRecord`], and takes nothing from its limit on.
//!
//! The store is a [`BlobStore`] at `<data>/adw/runs/<run id>.blobs`, and a
//! reference names the sealed bytes, so collection works on it unchanged.
//!
//! Nothing here turns an override on or authorizes one.

use std::{
	fmt, fs, io,
	path::{Path, PathBuf},
	sync::Arc,
};

use omp_ai::auth::{
	KeyError, KeyId,
	crypto::{self, CryptoError, EncryptedBlob, NONCE_BYTES},
};
use omp_core::{ExposeSecret as _, Hash32, SecretBox, Str, Ulid};
use omp_journal::{
	blob::{self, BlobRef, BlobStore},
	cleanup::{self, LineError, Standing},
	evidence::{EvidenceReference, NotStored, TextCheck, TextKind, TextRef, TextState},
	retention::{RetentionError, RetentionRecord},
	runlog::{Confinement, RunRecord},
};
use thiserror::Error;

use super::key_provider::{KeyProvider, KeyProviderKind};

const AAD_DOMAIN: &[u8] = b"omp-adw/evidence/v1";
const ENVELOPE_MAGIC: &[u8; 8] = b"OMPEVD\x00\x01";

/// Why a text was not stored or could not be looked up. No variant holds a
/// byte of the text.
#[derive(Debug, Error)]
pub enum EvidenceError {
	/// The run has no usable retention record, so the text has no limit.
	#[error("the run has no usable retention record")]
	Retention(#[from] RetentionError),
	/// A file beside the retention record cannot be read, so nobody knows
	/// whether the evidence may still be used.
	#[error("the state of the evidence of the run is unknown")]
	Standing(#[from] LineError),
	/// The limit of the run has passed.
	#[error("the retention limit of the run has passed")]
	Expired,
	/// A program of the run could read the store.
	#[error("a phase of the run was not wholly confined")]
	NotConfined,
	/// No approved provider gave a key.
	#[error("no approved key provider gave the evidence key")]
	Key(#[from] KeyError),
	/// Another user can reach the store, or this host cannot show that none can.
	#[error("the evidence store at {path} is not private to this user")]
	Exposed {
		/// The directory that failed the check.
		path: PathBuf,
	},
	/// The store directory could not be inspected.
	#[error("the evidence store could not be inspected")]
	Inspect(#[source] io::Error),
	/// The store could not read or write the sealed bytes.
	#[error("the evidence store could not be accessed")]
	Store(#[from] blob::Error),
	/// The text could not be sealed.
	#[error("the evidence could not be encrypted")]
	Seal(#[source] CryptoError),
	/// The reference belongs to another run.
	#[error("the evidence reference belongs to another run")]
	OtherRun,
}

impl EvidenceError {
	/// The value that a record holds for a text that was not stored because of
	/// this error.
	#[must_use]
	pub const fn cause(&self) -> NotStored {
		match self {
			Self::Retention(_) | Self::Standing(_) => NotStored::NoRetentionRecord,
			Self::Expired => NotStored::Expired,
			Self::NotConfined => NotStored::NotConfined,
			Self::Key(_) => NotStored::NoKey,
			Self::Exposed { .. }
			| Self::Inspect(_)
			| Self::Store(_)
			| Self::Seal(_)
			| Self::OtherRun => NotStored::PutFailed,
		}
	}
}

/// The place of a text in its run.
#[derive(Clone, Debug)]
pub struct TextPlace {
	/// The phase.
	pub phase:     Str,
	/// The 1-based attempt ordinal.
	pub attempt:   u32,
	/// What the text is.
	pub kind:      TextKind,
	/// As [`TextRef::criterion`].
	pub criterion: Option<u32>,
	/// As [`TextRef::index`].
	pub index:     u32,
}

impl TextPlace {
	/// The reference to a text of this place that was not stored.
	#[must_use]
	pub const fn not_stored(&self, cause: NotStored) -> TextRef {
		self.reference(TextState::NotStored { cause })
	}

	/// No scanner exists, so every text is unchecked.
	const fn reference(&self, state: TextState) -> TextRef {
		TextRef {
			kind: self.kind,
			criterion: self.criterion,
			index: self.index,
			check: TextCheck::Unchecked,
			state,
		}
	}
}

/// A text from the store. It is wiped on drop, [`fmt::Debug`] does not show
/// it, and it does not serialize, so it reaches no journal and no log by
/// accident.
pub struct StoredText {
	text:  SecretBox<String>,
	check: TextCheck,
}

impl StoredText {
	/// Borrows the text for one use, such as the correction in a request.
	#[must_use]
	pub fn expose(&self) -> &str {
		self.text.expose_secret()
	}

	/// Whether the text passed a check for secrets.
	#[must_use]
	pub const fn check(&self) -> TextCheck {
		self.check
	}
}

impl fmt::Debug for StoredText {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("StoredText")
			.field("text", &"[REDACTED]")
			.field("check", &self.check)
			.finish()
	}
}

/// What a reference resolves to. It is never other bytes than the sealed ones
/// that the reference names.
#[derive(Debug)]
pub enum Resolution {
	/// The text, with its classification.
	Text(StoredText),
	/// The limit has passed, also when the bytes are still there.
	Expired {
		/// The limit in Unix milliseconds.
		at_ms: u64,
	},
	/// The limit has not passed and the store does not hold the text.
	Missing,
	/// The text was never stored.
	NotStored(NotStored),
	/// The bytes are there and the key cannot be read now.
	Locked(KeyError),
	/// The bytes are there and are not the ones that the reference names.
	Damaged,
}

/// Whether omp's own sandbox held every dispatch in `records`. Only then is the
/// store closed to the run that it judges.
///
/// Only [`Confinement::OmpConfined`] says that. A partly confined phase does
/// not count, also when its record names no program: an empty list shows that
/// none was found, and not that nothing could act outside the sandbox. A record
/// of an older omp does not count either: it does not say whether a model ran
/// the phase, and for such a phase the state was never verified.
///
/// A command that was sent to a remote runner cannot reach the store, but it
/// counts as not confined for now: its record does not say whether it fell back
/// to this machine (`sv_exec_fallback_local`), where it can run without a
/// sandbox.
#[must_use]
pub fn wholly_confined(records: &[RunRecord]) -> bool {
	records.iter().all(|record| match record {
		RunRecord::Dispatch(dispatch) => match dispatch.confinement {
			Some(Confinement::OmpConfined) => dispatch.isolated(),
			Some(
				Confinement::PartlyConfined
				| Confinement::IndependentlyConfined
				| Confinement::Unconfined
				| Confinement::UnverifiedExternal,
			)
			| None => false,
		},
		_ => true,
	})
}

/// The evidence store of one run.
pub struct EvidenceStore {
	root:     PathBuf,
	keys:     Option<Arc<dyn KeyProvider>>,
	record:   RetentionRecord,
	standing: Standing,
}

impl EvidenceStore {
	/// Opens the store of `run` under `runs_dir`. It creates nothing and asks
	/// for no key: both happen with the first text. Without `keys` it stores
	/// nothing.
	///
	/// # Errors
	///
	/// [`EvidenceError::Retention`] when the run has no valid retention record
	/// on disk. Without one the evidence has no limit, so there is no store.
	/// [`EvidenceError::Standing`] when a file beside it cannot be read.
	pub fn open(
		runs_dir: &Path,
		run: Ulid,
		keys: Option<Arc<dyn KeyProvider>>,
	) -> Result<Self, EvidenceError> {
		let record = RetentionRecord::read(runs_dir, run)?;
		// A quarantine, a purge and a shortened limit count from here on. The
		// journal lock that the caller holds keeps them from changing meanwhile.
		let standing = cleanup::standing(runs_dir, &record)?;
		Ok(Self { root: runs_dir.join(format!("{run}.blobs")), keys, record, standing })
	}

	/// The retention record that the store is bound to.
	#[must_use]
	pub const fn record(&self) -> &RetentionRecord {
		&self.record
	}

	/// Seals `text`, writes it to disk with `fsync` and returns the reference
	/// to record. The caller appends the record only after this returns.
	///
	/// `records` are all records of the run journal so far. `now_ms` is the
	/// later of the clock and the time of the last journal entry, so a clock
	/// that steps back gives no longer period.
	///
	/// This can block on the credential store of the system.
	///
	/// # Errors
	///
	/// [`EvidenceError`] when the limit has passed or a protection is missing.
	/// Nothing is stored then, in any form; the caller records
	/// [`TextPlace::not_stored`] with the [`EvidenceError::cause`].
	pub fn put(
		&self,
		place: &TextPlace,
		text: &str,
		records: &[RunRecord],
		now_ms: u64,
	) -> Result<TextRef, EvidenceError> {
		if !wholly_confined(records) {
			return Err(EvidenceError::NotConfined);
		}
		if !self.standing.authorized || now_ms >= self.standing.limit_ms {
			return Err(EvidenceError::Expired);
		}
		let keys = self.keys.as_ref().ok_or(KeyError::Unavailable)?;
		let key = keys.active_key()?;
		let sealed = crypto::seal(&key, &self.covered(place, TextCheck::Unchecked), text.as_bytes())
			.map_err(EvidenceError::Seal)?;
		let envelope = encode(keys.kind(), &sealed).map_err(EvidenceError::Seal)?;
		let blob = self.private_blobs()?.put(&envelope)?;
		Ok(place.reference(TextState::Stored { sha256: blob.hash, len: blob.size }))
	}

	/// Resolves `reference`. `now_ms` is as for [`Self::put`].
	///
	/// This can block on the credential store of the system.
	///
	/// # Errors
	///
	/// [`EvidenceError`] when the reference belongs to another run or the store
	/// cannot be read.
	pub fn resolve(
		&self,
		reference: &EvidenceReference,
		now_ms: u64,
	) -> Result<Resolution, EvidenceError> {
		if reference.run.as_str() != self.record.run().to_string() {
			return Err(EvidenceError::OtherRun);
		}
		let blob = match reference.text.state {
			TextState::Stored { sha256, len } => BlobRef { hash: sha256, size: len },
			TextState::NotStored { cause } => return Ok(Resolution::NotStored(cause)),
		};
		let at_ms = self.standing.limit_ms.min(reference.limit_ms);
		if !self.standing.authorized || now_ms >= at_ms {
			return Ok(Resolution::Expired { at_ms });
		}
		if !self.root.try_exists().map_err(EvidenceError::Inspect)? {
			return Ok(Resolution::Missing);
		}
		let envelope = match BlobStore::open_private(&self.root)?.get(&blob) {
			Ok(envelope) => envelope,
			Err(blob::Error::NotFound) => return Ok(Resolution::Missing),
			Err(blob::Error::Corrupt { .. }) => return Ok(Resolution::Damaged),
			Err(error) => return Err(error.into()),
		};
		if Hash32::sum(&envelope) != blob.hash {
			return Ok(Resolution::Damaged);
		}
		let Some((kind, sealed)) = decode(&envelope) else {
			return Ok(Resolution::Damaged);
		};
		let key = match &self.keys {
			// The provider that sealed it, and no other, may answer for its key.
			Some(keys) if <&str>::from(keys.kind()) == kind => keys.key(&sealed.key_id),
			Some(_) => Err(KeyError::NotFound(sealed.key_id.clone())),
			None => Err(KeyError::Unavailable),
		};
		let key = match key {
			Ok(key) => key,
			Err(error) => return Ok(Resolution::Locked(error)),
		};
		let place = TextPlace {
			phase:     reference.phase.clone(),
			attempt:   reference.attempt,
			kind:      reference.text.kind,
			criterion: reference.text.criterion,
			index:     reference.text.index,
		};
		let covered = self.covered(&place, reference.text.check);
		let Ok(bytes) = crypto::open(&key, &covered, &sealed) else {
			return Ok(Resolution::Damaged);
		};
		let Ok(text) = std::str::from_utf8(bytes.expose_secret()) else {
			return Ok(Resolution::Damaged);
		};
		Ok(Resolution::Text(StoredText {
			text:  SecretBox::new(Box::new(text.to_owned())),
			check: reference.text.check,
		}))
	}

	/// The blob store, after a check that only this user can reach it. The
	/// check runs for every put, because a mode can change between two.
	fn private_blobs(&self) -> Result<BlobStore, EvidenceError> {
		let blobs = BlobStore::open_private(&self.root)?;
		for directory in [self.root.clone(), self.root.join("blobs"), self.root.join("tmp")] {
			require_private(&directory)?;
		}
		Ok(blobs)
	}

	/// What the seal of a text covers besides the text: the retention record,
	/// which covers the run and the limit, and the place of the text.
	fn covered(&self, place: &TextPlace, check: TextCheck) -> Vec<u8> {
		let mut bytes = AAD_DOMAIN.to_vec();
		bytes.extend_from_slice(self.record.digest().as_bytes());
		bytes.extend_from_slice(&place.attempt.to_be_bytes());
		bytes.extend_from_slice(&place.index.to_be_bytes());
		bytes.push(u8::from(place.criterion.is_some()));
		bytes.extend_from_slice(&place.criterion.unwrap_or_default().to_be_bytes());
		for part in [place.phase.as_str(), place.kind.into(), check.into()] {
			// The length keeps two neighbouring parts from trading bytes.
			bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
			bytes.extend_from_slice(part.as_bytes());
		}
		bytes
	}
}

/// Refuses a directory that another user can enter or that another user owns.
#[cfg(unix)]
fn require_private(path: &Path) -> Result<(), EvidenceError> {
	use std::os::unix::fs::MetadataExt as _;

	let metadata = fs::symlink_metadata(path).map_err(EvidenceError::Inspect)?;
	// SAFETY: `geteuid` has no preconditions and cannot fail.
	let user = unsafe { libc::geteuid() };
	if metadata.is_dir() && metadata.uid() == user && metadata.mode() & 0o077 == 0 {
		Ok(())
	} else {
		Err(EvidenceError::Exposed { path: path.to_path_buf() })
	}
}

/// No check of the access rights exists for this system, so nothing is stored.
#[cfg(not(unix))]
fn require_private(path: &Path) -> Result<(), EvidenceError> {
	Err(EvidenceError::Exposed { path: path.to_path_buf() })
}

/// The sealed bytes: the kind of the provider, the id of the key, the nonce and
/// the ciphertext. No part of the key is in them.
fn encode(kind: KeyProviderKind, sealed: &EncryptedBlob) -> Result<Vec<u8>, CryptoError> {
	let mut envelope = ENVELOPE_MAGIC.to_vec();
	for name in [kind.into(), sealed.key_id.as_str()] {
		let length = u8::try_from(name.len()).map_err(|_| CryptoError::MetadataTooLarge)?;
		envelope.push(length);
		envelope.extend_from_slice(name.as_bytes());
	}
	envelope.extend_from_slice(&sealed.nonce);
	envelope.extend_from_slice(&sealed.ciphertext);
	Ok(envelope)
}

fn decode(envelope: &[u8]) -> Option<(&str, EncryptedBlob)> {
	fn name(bytes: &[u8]) -> Option<(&str, &[u8])> {
		let (&length, rest) = bytes.split_first()?;
		let (name, rest) = rest.split_at_checked(usize::from(length))?;
		Some((std::str::from_utf8(name).ok()?, rest))
	}

	let (kind, rest) = name(envelope.strip_prefix(ENVELOPE_MAGIC)?)?;
	let (key_id, rest) = name(rest)?;
	let (nonce, ciphertext) = rest.split_first_chunk::<NONCE_BYTES>()?;
	Some((kind, EncryptedBlob {
		key_id:     KeyId::new(key_id),
		nonce:      *nonce,
		ciphertext: ciphertext.to_vec(),
	}))
}
