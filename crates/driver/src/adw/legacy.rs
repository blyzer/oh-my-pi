//! The texts of a run for the person who owns them: the rewrite of one old
//! journal and the raw export (ADR 0053 D6-G13 item 11).
//!
//! Nothing here runs by itself. The commands of `omp adw evidence` call it
//! after a person has answered.

use std::path::{Path, PathBuf};

use omp_core::{Str, Ulid};
use omp_journal::{
	cleanup::{self, Cleaner, CleanupError, LineError},
	diagnostic::{not_stored, place_of},
	evidence::{EvidenceReference, NotStored, TextKind, TextRef},
	failure::{
		FEEDBACK_NOT_KEPT, FEEDBACK_STORED, StopCause, is_legacy, legacy_feedback, legacy_reason,
	},
	retention::{RetentionError, RetentionRecord, RetentionStart, release_limit},
	rewrite::{Rewrite, RewriteError},
	runlog::{RunLog, RunLogError, RunRecord},
};
use thiserror::Error;

use super::{
	evidence::{EvidenceStore, Resolution, TextPlace},
	texts::{Draft, EvidenceConfig, without_texts},
};

/// Why nothing was rewritten or exported.
#[derive(Debug, Error)]
pub enum LegacyError {
	/// The state of the run forbids it.
	#[error("the evidence of the run cannot be used")]
	Cleanup(#[from] CleanupError),
	/// The journal could not be replaced.
	#[error("the run journal was not rewritten")]
	Rewrite(#[from] RewriteError),
	/// The run has no usable retention record.
	#[error("the run has no usable retention record")]
	Retention(#[from] RetentionError),
	/// A file beside the record cannot be read.
	#[error("the state of the evidence of the run is unknown")]
	Standing(#[from] LineError),
	/// The journal cannot be read.
	#[error("the run journal cannot be read")]
	Journal(#[from] RunLogError),
	/// The setting has no valid value, so a new record would have no period.
	#[error("sv_adw_evidence_days must be a whole number from 1 to 30")]
	NoPeriod,
	/// The journal has no record that a limit could start from.
	#[error("the run journal has no start record")]
	NoStart,
	/// A text within the limit could not be stored, so nothing was changed.
	#[error("a text within the limit cannot be stored, so nothing was changed: {}", not_stored(*cause))]
	NotStored {
		/// Why.
		cause: NotStored,
	},
}

/// What a rewrite would do. The journal stays locked until this is gone.
pub struct Plan {
	runs:      PathBuf,
	run:       Ulid,
	config:    EvidenceConfig,
	rewrite:   Rewrite,
	/// The records without their texts.
	records:   Vec<RunRecord>,
	/// The texts that go, each with the index of its record.
	texts:     Vec<(usize, TextPlace, String)>,
	start:     RetentionStart,
	run_start: omp_journal::EntryId,
	missing:   bool,
	now_ms:    u64,
	limit_ms:  u64,
}

/// What a rewrite did or would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
	/// The texts that move into the store.
	pub moved:   usize,
	/// The texts that are dropped, because their limit has passed.
	pub dropped: usize,
}

/// Locks the journal of `run` and works out what a rewrite does. It changes
/// nothing.
///
/// # Errors
///
/// [`LegacyError`] for a run in flight, a quarantined, purged or unsupported
/// one, and one whose limit cannot be told.
pub fn plan(runs: &Path, run: Ulid, config: &EvidenceConfig) -> Result<Plan, LegacyError> {
	Cleaner::new(runs, (config.clock)()).may_rewrite(run)?;
	let path = runs.join(format!("{run}.{}", omp_journal::FILE_EXTENSION));
	let rewrite = omp_journal::patiently(
		|| Rewrite::open(&path),
		|error| matches!(error, RewriteError::Journal(error) if error.is_locked()),
	)?;
	let (run_start, dispatch) = rewrite.anchors();
	let run_start = run_start.ok_or(LegacyError::NoStart)?;
	let start = dispatch.map_or(RetentionStart::RunStart(run_start), RetentionStart::Dispatch);
	let anchor = dispatch.unwrap_or(run_start);
	let now_ms = (config.clock)().unwrap_or(0).max(rewrite.last_ms());
	let (missing, limit_ms) = match RetentionRecord::read(runs, run) {
		Ok(record) => (false, cleanup::standing(runs, &record)?.limit_ms),
		Err(RetentionError::Missing) => {
			let period = config.period.ok_or(LegacyError::NoPeriod)?;
			let period = u64::try_from(period.as_millis()).unwrap_or(u64::MAX);
			(true, anchor.as_ulid().timestamp_ms().saturating_add(period))
		},
		Err(error) => return Err(error.into()),
	};
	let mut records = rewrite.records().to_vec();
	let mut texts = Vec::new();
	for index in 0..records.len() {
		let (phase, attempt) = place_of(rewrite.records(), index);
		for draft in take_texts(&mut records[index]) {
			let place = TextPlace {
				phase: phase.clone(),
				attempt,
				kind: draft.kind,
				criterion: draft.criterion,
				index: draft.index,
			};
			texts.push((index, place, draft.text));
		}
	}
	Ok(Plan {
		runs: runs.to_path_buf(),
		run,
		config: config.clone(),
		rewrite,
		records,
		texts,
		start,
		run_start,
		missing,
		now_ms,
		limit_ms,
	})
}

/// Takes the free text of an older omp out of `record`. No phase can declare a
/// criterion yet, so every criterion id goes too.
fn take_texts(record: &mut RunRecord) -> Vec<Draft> {
	let mut drafts = Vec::new();
	match record {
		RunRecord::Settle(settle) => {
			if legacy_feedback(settle) {
				let text = std::mem::replace(&mut settle.feedback, Str::new_static(FEEDBACK_NOT_KEPT));
				drafts.push(Draft {
					kind:      TextKind::Feedback,
					criterion: None,
					index:     0,
					text:      text.to_string(),
				});
			}
			if let Some(criteria) = settle.criteria.take() {
				settle.criteria = Some(without_texts(criteria, &[], &mut drafts));
			}
		},
		RunRecord::Halt(halt) if legacy_reason(&halt.reason, halt.cause) => {
			drafts.push(Draft::detail(halt.reason.as_str()));
			halt.reason = Str::new_static(StopCause::NotRecorded.sentence());
			halt.cause = Some(StopCause::NotRecorded);
		},
		RunRecord::Uncertain(uncertain) if legacy_reason(&uncertain.reason, uncertain.cause) => {
			drafts.push(Draft::detail(uncertain.reason.as_str()));
			uncertain.reason = Str::new_static(StopCause::NotRecorded.sentence());
			uncertain.cause = Some(StopCause::NotRecorded);
		},
		_ => {},
	}
	drafts
}

impl Plan {
	/// How many texts move and how many are dropped.
	#[must_use]
	pub fn counts(&self) -> Counts {
		if self.now_ms >= self.limit_ms {
			Counts { moved: 0, dropped: self.texts.len() }
		} else {
			Counts { moved: self.texts.len(), dropped: 0 }
		}
	}

	/// The limit of the run in Unix milliseconds.
	#[must_use]
	pub const fn limit_ms(&self) -> u64 {
		self.limit_ms
	}

	/// Stores the texts that are within the limit and replaces the journal.
	///
	/// # Errors
	///
	/// [`LegacyError`], and the journal is as it was.
	pub fn apply(mut self) -> Result<Counts, LegacyError> {
		let counts = self.counts();
		if self.texts.is_empty() {
			return Ok(counts);
		}
		if self.missing {
			let period = self.config.period.ok_or(LegacyError::NoPeriod)?;
			RetentionRecord::create(&self.runs, self.run, self.run_start, self.start, period)?;
		}
		let store = if counts.moved == 0 {
			None
		} else {
			let store = EvidenceStore::open(&self.runs, self.run, self.config.keys.clone())
				.map_err(|error| LegacyError::NotStored { cause: error.cause() })?;
			Some(store)
		};
		for (index, place, text) in &self.texts {
			let reference = match &store {
				None => place.not_stored(NotStored::Expired),
				Some(store) => store
					.put(place, text, self.rewrite.records(), self.now_ms)
					.map_err(|error| LegacyError::NotStored { cause: error.cause() })?,
			};
			refer(&mut self.records[*index], reference, store.is_some());
		}
		let sha256 = self.rewrite.replace(&self.records)?;
		Cleaner::new(&self.runs, (self.config.clock)()).rewritten(
			self.run,
			sha256,
			counts.moved,
			counts.dropped,
		)?;
		Ok(counts)
	}
}

fn refer(record: &mut RunRecord, reference: TextRef, stored: bool) {
	match record {
		RunRecord::Settle(settle) => {
			if stored && reference.kind == TextKind::Feedback {
				settle.feedback = Str::new_static(FEEDBACK_STORED);
			}
			settle.texts.push(reference);
		},
		RunRecord::Halt(halt) => halt.texts.push(reference),
		RunRecord::Uncertain(uncertain) => uncertain.texts.push(reference),
		_ => {},
	}
}

/// One text of an attempt, or why there is none.
pub struct AttemptText {
	/// What the text is.
	pub kind: TextKind,
	/// The text, or the state of its reference in one word.
	pub text: Result<Str, &'static str>,
}

/// The texts of one attempt, from the store and from a journal of an older omp.
///
/// # Errors
///
/// [`LegacyError`] when the journal or the state of the evidence cannot be
/// read.
pub fn attempt_texts(
	runs: &Path,
	run: Ulid,
	phase: &str,
	attempt: u32,
	config: &EvidenceConfig,
) -> Result<Vec<AttemptText>, LegacyError> {
	let path = runs.join(format!("{run}.{}", omp_journal::FILE_EXTENSION));
	let (records, last_ms) = RunLog::read_with_time(&path)?;
	// A clock that went back behind the journal opens nothing again.
	let now_ms = (config.clock)().unwrap_or(u64::MAX).max(last_ms);
	let record = RetentionRecord::read(runs, run);
	let mut limit_ms = release_limit(run, &record).map_or(0, |limit| limit.at_ms);
	if let Ok(record) = &record {
		let standing = cleanup::standing(runs, record)?;
		limit_ms = if standing.authorized {
			standing.limit_ms
		} else {
			0
		};
	}
	let store = EvidenceStore::open(runs, run, config.keys.clone());
	let mut found = Vec::new();
	for index in 0..records.len() {
		let (at, ordinal) = place_of(&records, index);
		if at != phase || ordinal != attempt {
			continue;
		}
		if is_legacy(&records[index]) {
			for draft in take_texts(&mut records[index].clone()) {
				let text = if now_ms < limit_ms {
					Ok(Str::from(draft.text))
				} else {
					Err("expired")
				};
				found.push(AttemptText { kind: draft.kind, text });
			}
		}
		let texts = match &records[index] {
			RunRecord::Settle(settle) => &settle.texts,
			RunRecord::Halt(halt) => &halt.texts,
			RunRecord::Uncertain(uncertain) => &uncertain.texts,
			_ => continue,
		};
		for text in texts {
			let reference = EvidenceReference::new(run, at.clone(), ordinal, limit_ms, text.clone());
			let read = match &store {
				Err(_) => Err("missing"),
				Ok(store) => match store.resolve(&reference, now_ms) {
					Ok(Resolution::Text(text)) => Ok(Str::new(text.expose())),
					Ok(Resolution::Expired { .. }) => Err("expired"),
					Ok(Resolution::Missing) => Err("missing"),
					Ok(Resolution::NotStored(_)) => Err("not stored"),
					Ok(Resolution::Locked(_)) => Err("locked"),
					Ok(Resolution::Damaged) | Err(_) => Err("damaged"),
				},
			};
			found.push(AttemptText { kind: text.kind, text: read });
		}
	}
	Ok(found)
}
