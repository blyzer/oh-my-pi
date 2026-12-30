//! Cleanup of the evidence of ADW runs (ADR 0053 D6-G13, items 8 and 9).
//!
//! From its limit on the evidence of a run expires, and a pass removes its
//! bytes. These are two facts, and every record here keeps them apart: the time
//! at which the reference expired, and for each object whether it was deleted
//! or is still pending.
//!
//! A pass judges a run only with its journal. When the journal is damaged, the
//! run is quarantined: nothing of it is removed until a person repairs or
//! purges it, and every pass reports it. When a newer omp wrote the journal or
//! a file beside it, this build writes and removes nothing at all.
//!
//! Nothing here moves a limit to a later time, writes a run journal, or turns
//! an override on. The per-run store has no independent owners: whatever lies
//! in it goes at the limit.

use std::{
	collections::BTreeSet,
	fs::{self, File},
	io,
	path::{Path, PathBuf},
};

use omp_core::{Hash32, Str, Ulid};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use crate::linefile::LineError;
use crate::{
	EntryId, Journal, JournalError, JournalNamespaceLock, WriterLock,
	blob::BlobRef,
	evidence::TextKind,
	holds_newer,
	linefile::{LineFile, Lines},
	retention::{
		LimitSource, RETENTION_EXTENSION, ReleaseLimit, RetentionError, RetentionRecord,
		release_limit,
	},
	runlog::{self, RunRecord},
};

/// Extension of the per-run store.
pub const STORE_EXTENSION: &str = "blobs";
/// Extension of the quarantine file.
pub const QUARANTINE_EXTENSION: &str = "quarantine";
/// Extension of the file that says that a run without a valid retention record
/// was purged.
pub const PURGED_EXTENSION: &str = "purged";

/// Extension of the file that records the raw exports of a run.
pub const EXPORTS_EXTENSION: &str = "exports";

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// `blobs/<2>/<2>/<hash>` is the deepest that a store goes.
const MAX_DEPTH: usize = 8;

/// Why the journal of a run cannot be used.
#[derive(
	Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumIter,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Damage {
	/// There is no journal.
	Missing,
	/// The journal cannot be opened or read.
	Unreadable,
	/// The journal does not decode.
	Undecodable,
	/// The journal does not begin with a `RunStart`.
	NoRunStart,
	/// The journal belongs to another run.
	OtherRun,
	/// The journal does not hold the anchor of the retention record.
	OtherAnchor,
}

/// What the read of a run gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalState {
	/// The journal is sound.
	Readable {
		/// Its last entry.
		last: EntryId,
	},
	/// A newer omp wrote it. That is no damage, and this build must leave the
	/// run alone.
	Unsupported,
	/// It cannot be used.
	Damaged(Damage),
}

/// Whether an object of an expired run is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case", deny_unknown_fields)]
enum ObjectState {
	Deleted { at_ms: u64 },
	Pending { cause: Str },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectLine {
	/// Absent for a file that an interrupted put left behind.
	sha256: Option<Hash32>,
	len:    u64,
	object: ObjectState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Operation {
	Shorten,
	Purge,
}

/// A line below the six values of a retention record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum RetentionLine {
	/// A person moved the limit to an earlier time.
	Shortened {
		operation:       Operation,
		at_ms:           u64,
		limit_before_ms: u64,
		limit_after_ms:  u64,
		objects:         usize,
		bytes:           u64,
	},
	/// The references expired. What became of the objects stands apart.
	Released {
		at_ms:                u64,
		reference_expired_ms: u64,
		objects:              Vec<ObjectLine>,
	},
	/// A phase that omp does not confine was about to start, so the texts went
	/// before their limit.
	Removed { at_ms: u64, objects: Vec<ObjectLine> },
	/// The rewrite command took the texts of an older omp out of the journal.
	Rewritten { at_ms: u64, sha256: Hash32, moved: usize, dropped: usize },
}

/// A line of the quarantine file. The last one gives the state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case", deny_unknown_fields)]
enum QuarantineLine {
	Quarantined {
		cause:        Damage,
		at_ms:        u64,
		limit_ms:     u64,
		limit_source: LimitSource,
	},
	Repaired {
		at_ms:      u64,
		last_entry: Str,
		complete:   bool,
	},
	Purged {
		at_ms:   u64,
		objects: usize,
		bytes:   u64,
	},
}

/// The purge of a run that has no valid retention record.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgedLine {
	at_ms:           u64,
	limit_before_ms: u64,
	objects:         usize,
	bytes:           u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quarantine {
	None,
	/// `None` when the last line of the file does not verify.
	Active(Option<Damage>),
	Repaired,
	Purged,
}

/// A line of the export file. It holds no text and no hash of one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ExportEvent {
	/// Written before the first byte leaves.
	Begin {
		/// The time in Unix milliseconds.
		at_ms:         u64,
		/// The phase.
		phase:         Str,
		/// The attempt.
		attempt:       u32,
		/// The kinds of the texts.
		kinds:         Vec<TextKind>,
		/// The number of texts.
		texts:         usize,
		/// Their length.
		bytes:         u64,
		/// Where they go.
		destination:   Str,
		/// Who authorized it.
		authorization: ExportAuthorization,
		/// That omp does not control how long the destination keeps them.
		retention:     ExternalRetention,
	},
	/// Written after the last byte.
	End {
		/// The time in Unix milliseconds.
		at_ms:    u64,
		/// Whether every byte was written.
		complete: bool,
	},
}

/// How an export was authorized.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportAuthorization {
	/// A person confirmed it at a terminal.
	Terminal,
	/// The user had authorized it before.
	Row {
		/// Digest of the row in the grant file.
		digest: Str,
	},
}

/// Who controls how long an exported text is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalRetention {
	/// The destination, and not omp.
	ManagedByDestination,
}

/// What the evidence of a run may still be used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
	/// The earliest limit that verifies, in Unix milliseconds.
	pub limit_ms:   u64,
	/// Whether the evidence can be used at all. It cannot while the run is
	/// quarantined, after a purge, and when a line of the retention record does
	/// not verify.
	pub authorized: bool,
}

/// The standing of the run of `record`, read without its journal.
///
/// # Errors
///
/// [`LineError`] when a file beside the record cannot be read or comes from a
/// newer build.
pub fn standing(runs_dir: &Path, record: &RetentionRecord) -> Result<Standing, LineError> {
	let files = Files { runs: runs_dir, run: record.run() };
	let facts = files.facts_with(Ok(*record))?;
	Ok(Standing {
		limit_ms:   facts
			.limit()
			.map_or_else(|| record.limit_ms(), |limit| limit.at_ms),
		authorized: facts.damaged == 0
			&& facts.purged.is_none()
			&& matches!(facts.quarantine, Quarantine::None | Quarantine::Repaired),
	})
}

/// What a pass found out about one run. A run with nothing to say gives none.
#[derive(Debug)]
pub struct RunReport {
	/// The run.
	pub run:      Ulid,
	/// Its limit, when this build can read it.
	pub limit:    Option<ReleaseLimit>,
	/// Whether the limit has passed, as far as this build can read it.
	pub expired:  bool,
	/// How long ago.
	pub delay_ms: u64,
	/// The objects that are still there.
	pub left:     usize,
	/// What happened.
	pub finding:  Finding,
}

impl RunReport {
	/// Whether evidence is still there after its limit.
	#[must_use]
	pub const fn is_violation(&self) -> bool {
		self.expired && self.left != 0
	}
}

/// What a pass did with a run or could not do.
#[derive(Debug)]
pub enum Finding {
	/// Everything whose limit had passed was removed.
	Released {
		/// The number of objects.
		objects: usize,
		/// Their length.
		bytes:   u64,
	},
	/// Objects could not be removed after the limit.
	Pending {
		/// The first cause.
		cause: Str,
	},
	/// The journal cannot be used, so nothing was removed.
	Quarantined {
		/// Why. `None` when the quarantine file itself is damaged.
		cause:   Option<Damage>,
		/// Why the quarantine file could not be written. The run is treated as
		/// quarantined all the same.
		unsaved: Option<LineError>,
	},
	/// A newer omp wrote the run.
	Unsupported,
	/// Lines of the retention record do not verify.
	DamagedLines {
		/// How many.
		count: usize,
	},
	/// The run could not be examined or recorded.
	Failed(CleanupError),
}

/// Why an operation on the evidence of a run did not happen.
#[derive(Debug, Error)]
pub enum CleanupError {
	/// A newer omp wrote the run.
	#[error("the run was written by a newer omp; use that omp")]
	Unsupported,
	/// Another process has the run open.
	#[error("the run is in flight: another process holds its journal")]
	InFlight,
	/// There is no evidence of the run.
	#[error("no evidence of this run is stored")]
	UnknownRun,
	/// The run is not quarantined, so there is nothing to repair.
	#[error("the run is not quarantined")]
	NotQuarantined,
	/// The run is quarantined.
	#[error("the run is quarantined; repair or purge it first")]
	Quarantined,
	/// The journal still cannot be used.
	#[error("the run journal still cannot be used: {0}")]
	StillDamaged(Damage),
	/// The journal can be read again, so the evidence can be saved.
	#[error("the run journal can be read again; repair the run instead of purging it")]
	RepairInstead,
	/// The evidence was purged before.
	#[error("the evidence of the run was already purged")]
	Purged,
	/// Only a purge makes the limit of a run without a valid record earlier.
	#[error("the run has no valid retention record, so its period cannot be shortened")]
	NoRecord(#[source] RetentionError),
	/// The new limit is not earlier than the one in force.
	#[error("the new limit is not earlier than the limit in force")]
	NotEarlier,
	/// The clock cannot be read.
	#[error("the clock cannot be read")]
	Clock,
	/// A file could not be accessed.
	#[error("the evidence of the run could not be accessed")]
	Io(#[from] io::Error),
	/// The lock of the journal could not be taken.
	#[error("the run journal could not be locked")]
	Lock(#[source] JournalError),
	/// A file of events could not be read or written.
	#[error(transparent)]
	Line(LineError),
}

impl From<LineError> for CleanupError {
	fn from(error: LineError) -> Self {
		match error {
			LineError::Newer => Self::Unsupported,
			error => Self::Line(error),
		}
	}
}

/// An act of a person on the evidence of one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
	/// Ends the quarantine of a run whose journal can be read again.
	Repair,
	/// Removes the evidence of the run now.
	Purge,
	/// Sets the limit to the same start plus this many days.
	Shorten {
		/// Whole days.
		days: u32,
	},
}

/// What an [`Action`] did, or would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionReport {
	/// The run.
	pub run:            Ulid,
	/// The limit before it.
	pub limit:          ReleaseLimit,
	/// The limit after it, never later than the one before.
	pub limit_after_ms: u64,
	/// The objects that go at once.
	pub objects:        usize,
	/// Their length.
	pub bytes:          u64,
	/// Objects that had to go and are still there.
	pub left:           usize,
}

/// Runs passes and actions over one runs directory at one time.
#[derive(Clone, Copy, Debug)]
pub struct Cleaner<'a> {
	runs:   &'a Path,
	now_ms: Option<u64>,
	remove: fn(&Path) -> io::Result<()>,
}

impl<'a> Cleaner<'a> {
	/// `now_ms` is the clock in Unix milliseconds, or `None` when it cannot be
	/// read.
	#[must_use]
	pub fn new(runs_dir: &'a Path, now_ms: Option<u64>) -> Self {
		Self { runs: runs_dir, now_ms, remove: |path| fs::remove_file(path) }
	}

	/// Examines every run that has evidence, a retention record or a file of
	/// this module. A run in flight is left to the host that holds it.
	///
	/// # Errors
	///
	/// An I/O error when the runs directory cannot be listed. What goes wrong
	/// with one run is a [`Finding`] and does not stop the others.
	pub fn pass(&self) -> io::Result<Vec<RunReport>> {
		let entries = match fs::read_dir(self.runs) {
			Ok(entries) => entries,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
			Err(error) => return Err(error),
		};
		let mut runs = BTreeSet::new();
		for entry in entries {
			let name = entry?.file_name();
			if let Some((run, extension)) = name.to_str().and_then(|name| name.split_once('.'))
				&& [STORE_EXTENSION, RETENTION_EXTENSION, QUARANTINE_EXTENSION, PURGED_EXTENSION]
					.contains(&extension)
				&& let Ok(run) = run.parse::<Ulid>()
			{
				runs.insert(run);
			}
		}
		Ok(runs
			.into_iter()
			.flat_map(|run| self.pass_run(run))
			.collect())
	}

	fn pass_run(&self, run: Ulid) -> Vec<RunReport> {
		let files = Files { runs: self.runs, run };
		let mut limit = None;
		match self.examine(&files, &mut limit) {
			Ok(reports) => reports,
			Err(CleanupError::InFlight) => Vec::new(),
			Err(error) => {
				vec![RunReport {
					run,
					limit,
					expired: self.expired(limit),
					delay_ms: self.delay(limit),
					left: files.objects().map_or(0, |objects| objects.len()),
					finding: match error {
						CleanupError::Unsupported => Finding::Unsupported,
						error => Finding::Failed(error),
					},
				}]
			},
		}
	}

	const fn expired(&self, limit: Option<ReleaseLimit>) -> bool {
		matches!((self.now_ms, limit), (Some(now), Some(limit)) if now >= limit.at_ms)
	}

	fn delay(&self, limit: Option<ReleaseLimit>) -> u64 {
		limit.map_or(0, |limit| self.now_ms.unwrap_or(0).saturating_sub(limit.at_ms))
	}

	fn examine(
		&self,
		files: &Files<'_>,
		seen: &mut Option<ReleaseLimit>,
	) -> Result<Vec<RunReport>, CleanupError> {
		// The limit is read first, so an unsupported file beside the record still
		// leaves a limit to report.
		*seen = release_limit(files.run, &RetentionRecord::read(self.runs, files.run));
		let _lock = files.lock()?;
		let facts = files.facts()?;
		if facts.quarantine == Quarantine::Purged {
			return Ok(Vec::new());
		}
		let limit = facts.limit().ok_or(CleanupError::Unsupported)?;
		*seen = Some(limit);
		let state = files.journal_state(facts.record.as_ref().ok());
		let mut reports = Vec::new();
		if facts.damaged != 0 && state != JournalState::Unsupported {
			reports.push(RunReport {
				run:      files.run,
				limit:    Some(limit),
				expired:  false,
				delay_ms: 0,
				left:     0,
				finding:  Finding::DamagedLines { count: facts.damaged },
			});
		}
		let quarantined = |cause, unsaved| -> Result<RunReport, CleanupError> {
			Ok(RunReport {
				run:      files.run,
				limit:    Some(limit),
				expired:  self.expired(Some(limit)),
				delay_ms: self.delay(Some(limit)),
				left:     files.objects()?.len(),
				finding:  Finding::Quarantined { cause, unsaved },
			})
		};
		match (state, facts.quarantine) {
			(JournalState::Unsupported, _) => return Err(CleanupError::Unsupported),
			(_, Quarantine::Active(cause)) => reports.push(quarantined(cause, None)?),
			(JournalState::Damaged(cause), _) => {
				let unsaved = files.quarantine(cause, self.now_ms, limit).err();
				reports.push(quarantined(Some(cause), unsaved)?);
			},
			(JournalState::Readable { last }, _) => {
				let now = self.now_ms.unwrap_or(0).max(time_of(last));
				if now >= limit.at_ms {
					let done = self.release(files, &facts, limit.at_ms, now)?;
					let finding = match done.cause {
						Some(cause) => Finding::Pending { cause },
						None if done.objects != 0 => {
							Finding::Released { objects: done.objects, bytes: done.bytes }
						},
						None => return Ok(reports),
					};
					reports.push(RunReport {
						run: files.run,
						limit: Some(limit),
						expired: true,
						delay_ms: now - limit.at_ms,
						left: done.left,
						finding,
					});
				}
			},
		}
		Ok(reports)
	}

	/// Removes every object of an expired run and records what became of each.
	fn release(
		&self,
		files: &Files<'_>,
		facts: &Facts,
		limit_ms: u64,
		now_ms: u64,
	) -> Result<Removal, CleanupError> {
		let removal = self.remove_all(files, now_ms)?;
		let pending = |objects: &[ObjectLine]| -> Vec<ObjectLine> {
			objects
				.iter()
				.filter(|line| matches!(line.object, ObjectState::Pending { .. }))
				.cloned()
				.collect()
		};
		let last = facts.lines.iter().rev().find_map(|line| match line {
			RetentionLine::Released { objects, .. } => Some(pending(objects)),
			_ => None,
		});
		// A pass that changes nothing adds no line, or the file would grow at every
		// start.
		if facts.record.is_ok()
			&& (removal.objects != 0 || last.as_ref() != Some(&pending(&removal.lines)))
		{
			files.retention().append(&RetentionLine::Released {
				at_ms:                now_ms,
				reference_expired_ms: limit_ms,
				objects:              removal.lines.clone(),
			})?;
		}
		Ok(removal)
	}

	fn remove_all(&self, files: &Files<'_>, now_ms: u64) -> io::Result<Removal> {
		let mut removal = Removal::default();
		let mut parents = BTreeSet::new();
		for (path, sha256, len) in files.objects()? {
			let object = match (self.remove)(&path) {
				Err(error) if error.kind() != io::ErrorKind::NotFound => {
					let cause = Str::from(error.kind().to_string());
					removal.left += 1;
					removal.cause.get_or_insert_with(|| cause.clone());
					ObjectState::Pending { cause }
				},
				_ => {
					removal.objects += 1;
					removal.bytes += len;
					parents.extend(path.parent().map(Path::to_path_buf));
					ObjectState::Deleted { at_ms: now_ms }
				},
			};
			removal.lines.push(ObjectLine { sha256, len, object });
		}
		for parent in parents {
			File::open(parent)?.sync_all()?;
		}
		Ok(removal)
	}

	/// The release step of a host that holds the journal lock of `run` (ADR 0053
	/// D6-G13 item 8). `last_ms` is the time of its last entry. It gives `None`
	/// while there is nothing to say.
	///
	/// # Errors
	///
	/// [`CleanupError`] when the files of the run cannot be used.
	pub fn release_held(&self, run: Ulid, last_ms: u64) -> Result<Option<RunReport>, CleanupError> {
		let files = Files { runs: self.runs, run };
		if !files.exist()? {
			return Ok(None);
		}
		let facts = files.facts()?;
		if matches!(facts.quarantine, Quarantine::Active(_) | Quarantine::Purged) {
			return Ok(None);
		}
		let limit = facts.limit().ok_or(CleanupError::Unsupported)?;
		let now = self.now_ms.unwrap_or(0).max(last_ms);
		if now < limit.at_ms {
			return Ok(None);
		}
		let done = self.release(&files, &facts, limit.at_ms, now)?;
		let finding = match done.cause {
			Some(cause) => Finding::Pending { cause },
			None if done.objects != 0 => {
				Finding::Released { objects: done.objects, bytes: done.bytes }
			},
			None => return Ok(None),
		};
		Ok(Some(RunReport {
			run,
			limit: Some(limit),
			expired: true,
			delay_ms: now - limit.at_ms,
			left: done.left,
			finding,
		}))
	}

	/// Removes the stored texts of `run` before a phase starts that omp does not
	/// confine. The caller holds the journal lock. It gives the number of
	/// objects that are still there.
	///
	/// # Errors
	///
	/// [`CleanupError`] when the files of the run cannot be used.
	pub fn remove_held(&self, run: Ulid, last_ms: u64) -> Result<usize, CleanupError> {
		let files = Files { runs: self.runs, run };
		if files.objects()?.is_empty() {
			return Ok(0);
		}
		let facts = files.facts()?;
		if matches!(facts.quarantine, Quarantine::Active(_) | Quarantine::Purged) {
			return Err(CleanupError::Quarantined);
		}
		let now = self.now_ms.unwrap_or(0).max(last_ms);
		let done = self.remove_all(&files, now)?;
		if facts.record.is_ok() {
			files
				.retention()
				.append(&RetentionLine::Removed { at_ms: now, objects: done.lines })?;
		}
		Ok(done.left)
	}

	/// Refuses a rewrite of a run that is quarantined, purged or of a newer omp.
	///
	/// # Errors
	///
	/// [`CleanupError`] naming the state.
	pub fn may_rewrite(&self, run: Ulid) -> Result<(), CleanupError> {
		let files = Files { runs: self.runs, run };
		let facts = files.facts()?;
		match files.journal_state(facts.record.as_ref().ok()) {
			JournalState::Unsupported => Err(CleanupError::Unsupported),
			JournalState::Damaged(cause) => Err(CleanupError::StillDamaged(cause)),
			JournalState::Readable { .. } => match facts.quarantine {
				Quarantine::Active(_) => Err(CleanupError::Quarantined),
				Quarantine::Purged => Err(CleanupError::Purged),
				Quarantine::None | Quarantine::Repaired => Ok(()),
			},
		}
	}

	/// Records a rewrite of the journal of `run`.
	///
	/// # Errors
	///
	/// [`CleanupError`] when the line cannot be written.
	pub fn rewritten(
		&self,
		run: Ulid,
		sha256: Hash32,
		moved: usize,
		dropped: usize,
	) -> Result<(), CleanupError> {
		let at_ms = self.now_ms.unwrap_or(0);
		let line = RetentionLine::Rewritten { at_ms, sha256, moved, dropped };
		Ok(Files { runs: self.runs, run }.retention().append(&line)?)
	}

	/// The runs whose journal holds free text of an older omp after their limit.
	/// Nothing but the rewrite command changes them.
	///
	/// # Errors
	///
	/// An I/O error when the runs directory cannot be listed. A journal that
	/// cannot be read is left out.
	pub fn legacy_runs(&self) -> io::Result<Vec<Ulid>> {
		let entries = match fs::read_dir(self.runs) {
			Ok(entries) => entries,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
			Err(error) => return Err(error),
		};
		let mut runs = Vec::new();
		for entry in entries {
			let name = entry?.file_name();
			let Some(run) = name
				.to_str()
				.and_then(|name| name.strip_suffix(".oms"))
				.and_then(|run| run.parse::<Ulid>().ok())
			else {
				continue;
			};
			let files = Files { runs: self.runs, run };
			if self.expired(files.facts().ok().and_then(|facts| facts.limit()))
				&& runlog::RunLog::read(files.path(crate::FILE_EXTENSION))
					.is_ok_and(|records| records.iter().any(crate::failure::is_legacy))
			{
				runs.push(run);
			}
		}
		runs.sort_unstable();
		Ok(runs)
	}

	/// Records the begin or the end of a raw export of `run`.
	///
	/// # Errors
	///
	/// [`CleanupError`] when the line cannot be written. Nothing may be exported
	/// then.
	pub fn exported(&self, run: Ulid, event: &ExportEvent) -> Result<(), CleanupError> {
		Ok(Files { runs: self.runs, run }
			.file(EXPORTS_EXTENSION)
			.append(event)?)
	}

	/// Does `action`, or only says what it would do when `apply` is false. The
	/// second changes no byte.
	///
	/// # Errors
	///
	/// [`CleanupError`] when the action is refused. Nothing was changed then,
	/// except when a file could not be written: a shortened limit that is on
	/// record stands, and the next pass goes on with it.
	pub fn act(&self, run: Ulid, action: Action, apply: bool) -> Result<ActionReport, CleanupError> {
		let files = Files { runs: self.runs, run };
		if !files.exist()? {
			return Err(CleanupError::UnknownRun);
		}
		let _lock = if apply {
			Some(files.lock()?)
		} else if Journal::is_live(files.path(crate::FILE_EXTENSION)).map_err(CleanupError::Lock)? {
			return Err(CleanupError::InFlight);
		} else {
			None
		};
		let facts = files.facts()?;
		let limit = facts.limit().ok_or(CleanupError::Unsupported)?;
		let state = files.journal_state(facts.record.as_ref().ok());
		if facts.quarantine == Quarantine::Purged {
			return Err(CleanupError::Purged);
		}
		let clock = self.now_ms.ok_or(CleanupError::Clock)?;
		let objects = files.objects()?;
		let mut report =
			ActionReport { run, limit, limit_after_ms: limit.at_ms, objects: 0, bytes: 0, left: 0 };
		let all = (objects.len(), objects.iter().map(|object| object.2).sum::<u64>());
		let active = matches!(facts.quarantine, Quarantine::Active(_));
		let last = match state {
			JournalState::Readable { last } => last,
			JournalState::Unsupported => return Err(CleanupError::Unsupported),
			JournalState::Damaged(cause) => {
				return match action {
					Action::Purge => {
						(report.objects, report.bytes) = all;
						if apply {
							if !active {
								files.quarantine(cause, self.now_ms, limit)?;
							}
							let done = self.remove_all(&files, clock)?;
							(report.objects, report.bytes, report.left) = done.counts();
							// Until everything is gone the run stays quarantined.
							if done.left == 0 {
								files.quarantine_file().append(&QuarantineLine::Purged {
									at_ms:   clock,
									objects: done.objects,
									bytes:   done.bytes,
								})?;
							}
						}
						Ok(report)
					},
					Action::Repair => Err(CleanupError::StillDamaged(cause)),
					Action::Shorten { .. } => Err(CleanupError::Quarantined),
				};
			},
		};
		let now = clock.max(time_of(last));
		match (action, active) {
			(Action::Repair, false) => return Err(CleanupError::NotQuarantined),
			(Action::Purge, true) => return Err(CleanupError::RepairInstead),
			(Action::Shorten { .. }, true) => return Err(CleanupError::Quarantined),
			(Action::Repair, true) => {
				if apply {
					// No journal marks exist yet, so nothing shows that the journal lacks
					// no record: the recovery is not a complete one.
					files.quarantine_file().append(&QuarantineLine::Repaired {
						at_ms:      now,
						last_entry: Str::from(last.to_string()),
						complete:   false,
					})?;
				}
			},
			(Action::Purge | Action::Shorten { .. }, false) => {
				let (operation, after) = match (action, &facts.record) {
					(Action::Shorten { days }, Ok(record)) => {
						(Operation::Shorten, record.start_ms() + u64::from(days) * DAY_MS)
					},
					(Action::Shorten { .. }, Err(_)) => {
						return Err(match facts.record {
							Err(error) => CleanupError::NoRecord(error),
							Ok(_) => CleanupError::NotEarlier,
						});
					},
					_ => (Operation::Purge, now),
				};
				if after >= limit.at_ms {
					return Err(CleanupError::NotEarlier);
				}
				report.limit_after_ms = after;
				if apply {
					let (objects, bytes) = if now >= after { all } else { (0, 0) };
					if facts.record.is_ok() {
						files.retention().append(&RetentionLine::Shortened {
							operation,
							at_ms: now,
							limit_before_ms: limit.at_ms,
							limit_after_ms: after,
							objects,
							bytes,
						})?;
					} else {
						files.purged().append(&PurgedLine {
							at_ms: now,
							limit_before_ms: limit.at_ms,
							objects,
							bytes,
						})?;
					}
				}
			},
		}
		if now >= report.limit_after_ms {
			(report.objects, report.bytes) = all;
			if apply {
				let done = self.release(&files, &facts, report.limit_after_ms, now)?;
				(report.objects, report.bytes, report.left) = done.counts();
			}
		}
		Ok(report)
	}
}

#[derive(Default)]
struct Removal {
	objects: usize,
	bytes:   u64,
	left:    usize,
	cause:   Option<Str>,
	lines:   Vec<ObjectLine>,
}

impl Removal {
	const fn counts(&self) -> (usize, u64, usize) {
		(self.objects, self.bytes, self.left)
	}
}

const fn time_of(entry: EntryId) -> u64 {
	entry.as_ulid().timestamp_ms()
}

/// What the files beside the journal say.
struct Facts {
	run:        Ulid,
	record:     Result<RetentionRecord, RetentionError>,
	lines:      Vec<RetentionLine>,
	damaged:    usize,
	quarantine: Quarantine,
	purged:     Option<u64>,
}

impl Facts {
	/// The earliest limit that verifies. `None` when a newer build wrote the
	/// record.
	fn limit(&self) -> Option<ReleaseLimit> {
		let original = release_limit(self.run, &self.record)?;
		let earlier = self
			.lines
			.iter()
			.filter_map(|line| match line {
				RetentionLine::Shortened { limit_after_ms, .. } => Some(*limit_after_ms),
				_ => None,
			})
			.chain(self.purged)
			.min()
			.filter(|limit| *limit < original.at_ms);
		Some(earlier.map_or(original, |at_ms| ReleaseLimit { at_ms, source: LimitSource::Shortened }))
	}
}

/// The files of one run.
struct Files<'a> {
	runs: &'a Path,
	run:  Ulid,
}

impl Files<'_> {
	fn path(&self, extension: &str) -> PathBuf {
		self.runs.join(format!("{}.{extension}", self.run))
	}

	fn file(&self, extension: &'static str) -> LineFile {
		LineFile {
			path:   self.path(extension),
			run:    self.run,
			what:   extension,
			headed: extension == RETENTION_EXTENSION,
		}
	}

	fn retention(&self) -> LineFile {
		self.file(RETENTION_EXTENSION)
	}

	fn quarantine_file(&self) -> LineFile {
		self.file(QUARANTINE_EXTENSION)
	}

	fn purged(&self) -> LineFile {
		self.file(PURGED_EXTENSION)
	}

	fn exist(&self) -> io::Result<bool> {
		for extension in
			[STORE_EXTENSION, RETENTION_EXTENSION, QUARANTINE_EXTENSION, PURGED_EXTENSION]
		{
			if self.path(extension).try_exists()? {
				return Ok(true);
			}
		}
		Ok(false)
	}

	/// The lock that a running host holds. It also works without a journal.
	fn lock(&self) -> Result<(JournalNamespaceLock, WriterLock), CleanupError> {
		let journal = self.path(crate::FILE_EXTENSION);
		let locked = JournalNamespaceLock::acquire_shared(&journal)
			.and_then(|namespace| Ok((namespace, WriterLock::acquire(&journal)?)));
		locked.map_err(|error| match error {
			JournalError::Locked { .. } | JournalError::NamespaceLocked { .. } => {
				CleanupError::InFlight
			},
			error => CleanupError::Lock(error),
		})
	}

	fn facts(&self) -> Result<Facts, LineError> {
		self.facts_with(RetentionRecord::read(self.runs, self.run))
	}

	fn facts_with(
		&self,
		record: Result<RetentionRecord, RetentionError>,
	) -> Result<Facts, LineError> {
		if matches!(record, Err(RetentionError::Version { .. })) {
			return Err(LineError::Newer);
		}
		let lines: Lines<RetentionLine> = self.retention().read()?.unwrap_or_default();
		let quarantine = match self.quarantine_file().read::<QuarantineLine>()? {
			None => Quarantine::None,
			Some(lines) if !lines.last_ok => Quarantine::Active(None),
			Some(lines) => match lines.events.last() {
				None => Quarantine::Active(None),
				Some(QuarantineLine::Quarantined { cause, .. }) => Quarantine::Active(Some(*cause)),
				Some(QuarantineLine::Repaired { .. }) => Quarantine::Repaired,
				Some(QuarantineLine::Purged { .. }) => Quarantine::Purged,
			},
		};
		let purged = self
			.purged()
			.read::<PurgedLine>()?
			.and_then(|lines| lines.events.iter().map(|line| line.at_ms).min());
		// Only a newer version of it matters here.
		self.file(EXPORTS_EXTENSION).read::<ExportEvent>()?;
		Ok(Facts {
			run: self.run,
			record,
			lines: lines.events,
			damaged: lines.damaged,
			quarantine,
			purged,
		})
	}

	fn quarantine(
		&self,
		cause: Damage,
		now_ms: Option<u64>,
		limit: ReleaseLimit,
	) -> Result<(), LineError> {
		self.quarantine_file().append(&QuarantineLine::Quarantined {
			cause,
			at_ms: now_ms.unwrap_or(0),
			limit_ms: limit.at_ms,
			limit_source: limit.source,
		})
	}

	/// Reads the journal. It cuts no torn tail and writes nothing.
	fn journal_state(&self, record: Option<&RetentionRecord>) -> JournalState {
		let path = self.path(crate::FILE_EXTENSION);
		let vocabulary = runlog::vocabulary();
		let damage = match Journal::scan_with(&path, &vocabulary) {
			Ok(entries) => {
				let mut entries = entries
					.iter()
					.filter(|entry| entry.kind.name.as_str() != crate::kind::JOURNAL)
					.map(|entry| RunRecord::decode(entry).map(|record| (entry.id, record)));
				let (first, mut last) = match entries.next() {
					Some(Ok((id, RunRecord::Start(start)))) => {
						if start.run.as_str() != self.run.to_string() {
							return JournalState::Damaged(Damage::OtherRun);
						}
						(id, id)
					},
					Some(Err(_)) => return JournalState::Damaged(Damage::Undecodable),
					_ => return JournalState::Damaged(Damage::NoRunStart),
				};
				let mut dispatch = None;
				for entry in entries {
					let Ok((id, record)) = entry else {
						return JournalState::Damaged(Damage::Undecodable);
					};
					if matches!(record, RunRecord::Dispatch(_)) {
						dispatch.get_or_insert(id);
					}
					last = id;
				}
				if record.is_none_or(|record| {
					record.is_anchored_at(first) || dispatch.is_some_and(|id| record.is_anchored_at(id))
				}) {
					return JournalState::Readable { last };
				}
				return JournalState::Damaged(Damage::OtherAnchor);
			},
			Err(JournalError::NewerRevision { .. } | JournalError::NewerGenesisVersion { .. }) => {
				return JournalState::Unsupported;
			},
			Err(JournalError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Damage::Missing,
			Err(JournalError::Io(_)) => Damage::Unreadable,
			Err(_) => Damage::Undecodable,
		};
		if damage == Damage::Undecodable && holds_newer(&path, &vocabulary).unwrap_or(false) {
			return JournalState::Unsupported;
		}
		JournalState::Damaged(damage)
	}

	/// Every file of the store: its path, its hash and its length. An absent
	/// store has none.
	fn objects(&self) -> io::Result<Vec<(PathBuf, Option<Hash32>, u64)>> {
		let mut objects = Vec::new();
		let root = self.path(STORE_EXTENSION);
		for leaf in ["blobs", "tmp"] {
			walk(&root.join(leaf), 0, &mut objects)?;
		}
		objects.sort();
		Ok(objects)
	}
}

/// Lists the files below `directory` without following a symbolic link.
fn walk(
	directory: &Path,
	depth: usize,
	objects: &mut Vec<(PathBuf, Option<Hash32>, u64)>,
) -> io::Result<()> {
	if depth > MAX_DEPTH {
		return Err(io::Error::other("the evidence store is nested too deeply"));
	}
	let entries = match fs::read_dir(directory) {
		Ok(entries) => entries,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
		Err(error) => return Err(error),
	};
	for entry in entries {
		let entry = entry?;
		if entry.file_type()?.is_dir() {
			walk(&entry.path(), depth + 1, objects)?;
			continue;
		}
		let len = entry.metadata()?.len();
		let hash = entry
			.file_name()
			.to_str()
			.and_then(|name| BlobRef::parse_hex(name, len).ok())
			.map(|reference| reference.hash);
		objects.push((entry.path(), hash, len));
	}
	Ok(())
}

#[cfg(test)]
mod tests;
