//! Takes the free text of an older omp out of one run journal (ADR 0053 D6-G13
//! item 11, "The rewrite command").
//!
//! A person starts it, for one run. No start, pass or resume does. The entries
//! keep their number, order, ids and every other value, which is checked on the
//! new bytes before they replace the file. After a stop there is the old
//! journal or the new one, whole.

use std::{
	fs::{self, File, OpenOptions},
	io::{self, Write as _},
	path::Path,
};

use omp_core::Hash32;
use serde_json::Value;
use thiserror::Error;

use crate::{
	Entry, EntryId, Journal, JournalError,
	kind::JOURNAL,
	runlog::{self, RunLogError, RunRecord},
	sse,
};

/// Why a journal was not rewritten. It is as it was then.
#[derive(Debug, Error)]
pub enum RewriteError {
	/// The journal could not be opened or locked.
	#[error("the run journal could not be opened")]
	Journal(#[from] JournalError),
	/// A record could not be read or written.
	#[error("a record of the run journal is not valid")]
	Record(#[from] RunLogError),
	/// The new file could not be written.
	#[error("the new run journal could not be written")]
	Io(#[from] io::Error),
	/// The new entries could not be encoded.
	#[error("the new run journal could not be encoded")]
	Encode(#[from] sse::SseError),
	/// A value other than a text would change.
	#[error("the rewrite would change another value of the run journal")]
	OtherValue,
}

/// A run journal that is locked for a rewrite.
pub struct Rewrite {
	journal: Journal,
	entries: Vec<Entry>,
	records: Vec<RunRecord>,
}

impl Rewrite {
	/// Opens and locks the journal at `path`.
	///
	/// # Errors
	///
	/// [`RewriteError`] when another process holds it or it does not decode.
	pub fn open(path: &Path) -> Result<Self, RewriteError> {
		let (journal, entries) = Journal::open_with(path, runlog::vocabulary())?;
		let records = decode(&entries)?;
		Ok(Self { journal, entries, records })
	}

	/// The records, in order.
	#[must_use]
	pub fn records(&self) -> &[RunRecord] {
		&self.records
	}

	/// The ids of the first record and of the first dispatch.
	#[must_use]
	pub fn anchors(&self) -> (Option<EntryId>, Option<EntryId>) {
		let ids = self
			.entries
			.iter()
			.filter(|entry| entry.kind.name.as_str() != JOURNAL)
			.map(|entry| entry.id)
			.zip(&self.records);
		let mut start = None;
		for (id, record) in ids {
			start.get_or_insert(id);
			if matches!(record, RunRecord::Dispatch(_)) {
				return (start, Some(id));
			}
		}
		(start, None)
	}

	/// The time of the last entry in Unix milliseconds.
	#[must_use]
	pub fn last_ms(&self) -> u64 {
		self
			.entries
			.last()
			.map_or(0, |entry| entry.id.as_ulid().timestamp_ms())
	}

	/// Replaces the journal by one with `records`, and returns the SHA-256 of
	/// the new file.
	///
	/// # Errors
	///
	/// [`RewriteError`], and the journal is as it was.
	pub fn replace(self, records: &[RunRecord]) -> Result<Hash32, RewriteError> {
		let vocabulary = runlog::vocabulary();
		let mut new = records.iter();
		let mut encoded = Vec::new();
		for entry in &self.entries {
			let mut entry = entry.clone();
			if entry.kind.name.as_str() != JOURNAL {
				let record = new.next().ok_or(RewriteError::OtherValue)?;
				let (kind, data) = record.encode()?;
				if kind != entry.kind {
					return Err(RewriteError::OtherValue);
				}
				// An untouched record keeps its bytes.
				if *record != RunRecord::decode(&entry)? {
					entry.data = data;
				}
			}
			sse::encode_with(&entry, &mut encoded, &vocabulary)?;
		}
		if new.next().is_some() {
			return Err(RewriteError::OtherValue);
		}
		let path = self.journal.path().to_path_buf();
		let staging = path.with_extension("oms.rewrite");
		match fs::remove_file(&staging) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
			_ => {},
		}
		let permissions = fs::metadata(&path)?.permissions();
		let mut options = OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt as _;
			options.mode(0o600);
		}
		let mut staged = options.open(&staging)?;
		let result = (|| {
			staged.write_all(&encoded)?;
			staged.set_permissions(permissions)?;
			staged.sync_all()?;
			// What is on the disk is compared, and not what was meant.
			let written = Journal::scan_with(&staging, &vocabulary)?;
			if !same_but_texts(&self.entries, &written)? {
				return Err(RewriteError::OtherValue);
			}
			let _lock = self.journal.close_for_replace();
			fs::rename(&staging, &path)?;
			if let Some(parent) = path.parent() {
				File::open(parent)?.sync_all()?;
			}
			Ok(Hash32::sum(&encoded))
		})();
		if result.is_err() {
			let _ = fs::remove_file(&staging);
		}
		result
	}
}

fn decode(entries: &[Entry]) -> Result<Vec<RunRecord>, RunLogError> {
	entries
		.iter()
		.filter(|entry| entry.kind.name.as_str() != JOURNAL)
		.map(RunRecord::decode)
		.collect()
}

/// Whether the entries are equal in everything but the fields that held a text
/// and the references that took their place.
fn same_but_texts(old: &[Entry], new: &[Entry]) -> Result<bool, RunLogError> {
	if old.len() != new.len() {
		return Ok(false);
	}
	for (old, new) in old.iter().zip(new) {
		let head =
			|entry: &Entry| (entry.id, entry.kind.clone(), entry.by, entry.prior, entry.label.clone());
		if head(old) != head(new) || without_texts(old)? != without_texts(new)? {
			return Ok(false);
		}
	}
	Ok(true)
}

fn without_texts(entry: &Entry) -> Result<Value, RunLogError> {
	let mut value: Value = serde_json::from_str(entry.data.as_str())?;
	let kind = entry.kind.name.as_str();
	if let Some(fields) = value.as_object_mut() {
		if kind == runlog::PHASE_SETTLE {
			fields.remove("feedback");
			fields.remove("texts");
			for criterion in fields
				.get_mut("criteria")
				.and_then(Value::as_array_mut)
				.into_iter()
				.flatten()
			{
				if let Some(criterion) = criterion.as_object_mut() {
					criterion.remove("id");
					for evidence in criterion
						.get_mut("evidence")
						.and_then(Value::as_array_mut)
						.into_iter()
						.flatten()
					{
						if evidence.get("resolved") == Some(&Value::Bool(false))
							&& let Some(evidence) = evidence.as_object_mut()
						{
							evidence.remove("reference");
						}
					}
				}
			}
		} else if kind == runlog::RUN_HALT || kind == runlog::PHASE_UNCERTAIN {
			fields.remove("reason");
			fields.remove("cause");
			fields.remove("texts");
		}
	}
	Ok(value)
}
