//! The retention record of an ADW run (ADR 0053 D6-G13, items 8 and 9).
//!
//! `<data>/adw/runs/<run id>.retention` holds when the evidence of the run
//! expires. It lies beside the per-run store and not in it, and it can be
//! checked without the run journal, so the limit stays known when the journal
//! is damaged or gone.
//!
//! The host writes the first line once, after the first dispatch and
//! immediately before it stores the first evidence, whose time starts the
//! period. Nothing rewrites it: a resume, a repair, a later
//! attempt and a changed setting all leave the limit where it was. Lines that
//! other steps append below it do not take part in the check of the limit.
//!
//! The digest shows damage and not forgery. What keeps a forged record out is
//! that `<data>/adw` is closed to the writes of sandboxed commands.

use std::{
	fs::{self, File, OpenOptions},
	io::{self, BufRead as _, BufReader, Read as _, Write as _},
	path::{Path, PathBuf},
	time::Duration,
};

use omp_core::{Hash32, Str, Ulid, UlidParseError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::EntryId;

/// Extension of a retention record.
pub const RETENTION_EXTENSION: &str = "retention";

/// The longest time that the evidence of a run is kept, counted from the first
/// storage.
pub const MAX_RETENTION: Duration = Duration::from_hours(30 * 24);

const MAX_RETENTION_MS: u64 = MAX_RETENTION.as_millis() as u64;
const VERSION: u32 = 1;
const DOMAIN: &str = "omp.adw.retention.v1";
/// More than the first line of any valid record.
const MAX_LINE: u64 = 4096;

/// The first line of the file: the six values and their digest.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
	version:   u32,
	run:       Str,
	anchor:    Str,
	start_ms:  u64,
	period_ms: u64,
	limit_ms:  u64,
	sha256:    Hash32,
}

impl Line {
	/// The digest of the six values, as a tagged tuple in JSON.
	fn digest(&self) -> Result<Hash32, serde_json::Error> {
		let bytes = serde_json::to_vec(&(
			DOMAIN,
			self.version,
			&self.run,
			&self.anchor,
			self.start_ms,
			self.period_ms,
			self.limit_ms,
		))?;
		Ok(Hash32::sum(bytes))
	}
}

/// The one field that every version of the line has.
#[derive(Deserialize)]
struct Version {
	version: u32,
}

/// What a new record takes its anchor and its start from.
///
/// The anchor is the journal entry that ties the record to its journal. The
/// start begins the period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetentionStart {
	/// This process appended the first dispatch of the run and is about to store
	/// the first evidence. The period starts now, or at the dispatch when the
	/// clock is behind it.
	FirstStorage {
		/// The entry id of the first dispatch.
		dispatch: EntryId,
		/// The clock in Unix milliseconds.
		now_ms:   u64,
	},
	/// Another process appended the first dispatch, so nobody knows whether it
	/// stored evidence. The period starts at that dispatch, which is the
	/// earliest time there can be.
	Dispatch(EntryId),
	/// The rewrite of an old journal without a dispatch. The period starts at
	/// its `RunStart`.
	RunStart(EntryId),
}

impl RetentionStart {
	const fn anchor(self) -> EntryId {
		match self {
			Self::FirstStorage { dispatch, .. } | Self::Dispatch(dispatch) => dispatch,
			Self::RunStart(entry) => entry,
		}
	}

	fn start_ms(self) -> u64 {
		let anchored = self.anchor().as_ulid().timestamp_ms();
		match self {
			Self::FirstStorage { now_ms, .. } => now_ms.max(anchored),
			Self::Dispatch(_) | Self::RunStart(_) => anchored,
		}
	}
}

/// When the evidence of one run expires.
///
/// A value exists only for a record that is on disk and passed every check:
/// [`Self::create`] and [`Self::read`] are the only ways to get one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionRecord {
	run:       Ulid,
	anchor:    EntryId,
	start_ms:  u64,
	period_ms: u64,
	limit_ms:  u64,
	digest:    Hash32,
}

/// Why a run has no usable retention record.
#[derive(Debug, Error)]
pub enum RetentionError {
	/// The run has no record.
	#[error("the run has no retention record")]
	Missing,
	/// The record could not be read or written.
	#[error("the retention record could not be accessed")]
	Io(#[from] io::Error),
	/// The first line has no end: the file is torn or is no record.
	#[error("the retention record is incomplete")]
	Incomplete,
	/// The first line is not the JSON of a record.
	#[error("the retention record does not parse")]
	Json(#[from] serde_json::Error),
	/// A newer build wrote the record.
	#[error("the retention record has version {found}, which this build cannot read")]
	Version {
		/// The version in the file.
		found: u32,
	},
	/// The six values do not match their digest.
	#[error("the retention record does not match its digest")]
	Digest,
	/// The record names another run than its file name.
	#[error("the retention record belongs to another run")]
	OtherRun,
	/// The anchor is not an entry id.
	#[error("the anchor in the retention record is not an entry id")]
	AnchorId(#[source] UlidParseError),
	/// The anchor is earlier than the run.
	#[error("the anchor in the retention record is earlier than the run")]
	AnchorBeforeRun,
	/// The start is earlier than the anchor.
	#[error("the start in the retention record is earlier than its anchor")]
	StartBeforeAnchor,
	/// The period is zero or above [`MAX_RETENTION`].
	#[error("the retention period must be positive and at most 30 days, not {period_ms} ms")]
	Period {
		/// The refused period in milliseconds.
		period_ms: u64,
	},
	/// The limit is not the start plus the period.
	#[error("the limit in the retention record is not the start plus the period")]
	Limit,
	/// The run already has a record with the anchor of another journal.
	#[error("the retention record of the run has another anchor")]
	OtherAnchor,
}

impl RetentionRecord {
	/// Writes the record of `run` in `runs_dir`, synchronized to disk, and
	/// returns it.
	///
	/// The limit is the start plus `period`. A run that already has a valid
	/// record keeps it, whatever `start` and `period` say now. That includes a
	/// record with `run_start`, the entry id of the `RunStart`, as its anchor: a
	/// resume can add the first dispatch after it. The caller holds the lock of
	/// the run journal.
	///
	/// # Errors
	///
	/// [`RetentionError`] when a value is refused, when the file cannot be
	/// written, or when the run has a record that is damaged, has another anchor
	/// or comes from a newer build. That record stays as it is.
	pub fn create(
		runs_dir: &Path,
		run: Ulid,
		run_start: EntryId,
		start: RetentionStart,
		period: Duration,
	) -> Result<Self, RetentionError> {
		let period_ms = u64::try_from(period.as_millis()).unwrap_or(u64::MAX);
		let record = Self::checked(run, start.anchor(), start.start_ms(), period_ms)?;
		match Self::read(runs_dir, run) {
			Ok(existing) if existing.anchor == record.anchor || existing.anchor == run_start => {
				return Ok(existing);
			},
			Ok(_) => return Err(RetentionError::OtherAnchor),
			Err(RetentionError::Missing) => {},
			Err(error) => return Err(error),
		}
		let mut line = serde_json::to_string(&Line {
			version:   VERSION,
			run:       Str::new(run.to_string()),
			anchor:    Str::new(record.anchor.to_string()),
			start_ms:  record.start_ms,
			period_ms: record.period_ms,
			limit_ms:  record.limit_ms,
			sha256:    record.digest,
		})?;
		line.push('\n');
		// The complete file appears under its name in one step, so a crash leaves
		// either no record or a whole one. A link, unlike a rename, never
		// replaces a record that is there.
		let staging = runs_dir.join(format!(".{run}.{RETENTION_EXTENSION}.new"));
		match fs::remove_file(&staging) {
			Ok(()) => {},
			Err(error) if error.kind() == io::ErrorKind::NotFound => {},
			Err(error) => return Err(error.into()),
		}
		let mut options = OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt as _;
			options.mode(0o600);
		}
		let written = options.open(&staging).and_then(|mut file| {
			file.write_all(line.as_bytes())?;
			file.sync_all()?;
			fs::hard_link(&staging, Self::path(runs_dir, run))
		});
		let removed = fs::remove_file(&staging);
		written?;
		removed?;
		File::open(runs_dir)?.sync_all()?;
		Ok(record)
	}

	/// Reads the record of `run` and checks it without the run journal.
	///
	/// # Errors
	///
	/// [`RetentionError`] naming the first check that failed. For an
	/// authorization the limit then counts as passed; for a report and a
	/// release [`release_limit`] gives it.
	pub fn read(runs_dir: &Path, run: Ulid) -> Result<Self, RetentionError> {
		let mut options = OpenOptions::new();
		options.read(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt as _;
			options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
		}
		let file = match options.open(Self::path(runs_dir, run)) {
			Ok(file) => file,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				return Err(RetentionError::Missing);
			},
			Err(error) => return Err(error.into()),
		};
		let mut text = Vec::new();
		BufReader::new(file.take(MAX_LINE)).read_until(b'\n', &mut text)?;
		if text.last() != Some(&b'\n') {
			return Err(RetentionError::Incomplete);
		}
		// The version on its own first: a newer line can have other fields, and it
		// is not a damaged one.
		let Version { version } = serde_json::from_slice(&text)?;
		if version != VERSION {
			return Err(RetentionError::Version { found: version });
		}
		let line: Line = serde_json::from_slice(&text)?;
		if line.sha256 != line.digest()? {
			return Err(RetentionError::Digest);
		}
		if line.run.as_str() != run.to_string() {
			return Err(RetentionError::OtherRun);
		}
		let anchor = line
			.anchor
			.as_str()
			.parse()
			.map_err(RetentionError::AnchorId)?;
		let record = Self::checked(run, anchor, line.start_ms, line.period_ms)?;
		if record.limit_ms != line.limit_ms {
			return Err(RetentionError::Limit);
		}
		Ok(record)
	}

	/// The path of the record of `run`.
	#[must_use]
	pub fn path(runs_dir: &Path, run: Ulid) -> PathBuf {
		runs_dir.join(format!("{run}.{RETENTION_EXTENSION}"))
	}

	/// The run.
	#[must_use]
	pub const fn run(&self) -> Ulid {
		self.run
	}

	/// The entry that ties the record to its journal: the first dispatch, or
	/// `RunStart` for an old journal that had no dispatch.
	#[must_use]
	pub const fn anchor(&self) -> EntryId {
		self.anchor
	}

	/// When the period started, in Unix milliseconds.
	#[must_use]
	pub const fn start_ms(&self) -> u64 {
		self.start_ms
	}

	/// The limit in Unix milliseconds.
	#[must_use]
	pub const fn limit_ms(&self) -> u64 {
		self.limit_ms
	}

	/// Whether `entry` is the entry that ties the record to its journal.
	#[must_use]
	pub fn is_anchored_at(&self, entry: EntryId) -> bool {
		self.anchor == entry
	}

	/// The digest of the six values. Evidence is sealed under it, so evidence
	/// opens only under the record it was stored with.
	#[must_use]
	pub const fn digest(&self) -> Hash32 {
		self.digest
	}

	/// Whether the limit has passed at `now_ms`: evidence at the exact end of
	/// its period is expired.
	#[must_use]
	pub const fn expired_at(&self, now_ms: u64) -> bool {
		now_ms >= self.limit_ms
	}

	fn checked(
		run: Ulid,
		anchor: EntryId,
		start_ms: u64,
		period_ms: u64,
	) -> Result<Self, RetentionError> {
		if period_ms == 0 || period_ms > MAX_RETENTION_MS {
			return Err(RetentionError::Period { period_ms });
		}
		let anchor_ms = anchor.as_ulid().timestamp_ms();
		if anchor_ms < run.timestamp_ms() {
			return Err(RetentionError::AnchorBeforeRun);
		}
		if start_ms < anchor_ms {
			return Err(RetentionError::StartBeforeAnchor);
		}
		let limit_ms = start_ms
			.checked_add(period_ms)
			.ok_or(RetentionError::Limit)?;
		let line = Line {
			version: VERSION,
			run: Str::new(run.to_string()),
			anchor: Str::new(anchor.to_string()),
			start_ms,
			period_ms,
			limit_ms,
			sha256: Hash32::sum([]),
		};
		let digest = line.digest()?;
		Ok(Self { run, anchor, start_ms, period_ms, limit_ms, digest })
	}
}

/// Where a [`ReleaseLimit`] was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LimitSource {
	/// A person shortened or purged the evidence of the run.
	Shortened,
	/// The retention record.
	Record,
	/// The time in the run id plus [`MAX_RETENTION`]: the record is absent or
	/// not valid.
	RunId,
}

/// The limit that a report and a removal go by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseLimit {
	/// The limit in Unix milliseconds.
	pub at_ms:  u64,
	/// Where it was read.
	pub source: LimitSource,
}

/// The limit of `run` for a report and a removal: that of its record, or else
/// the time in the run id plus [`MAX_RETENTION`].
///
/// `None` when a newer build wrote the record. This build cannot read the limit
/// then, and nothing may be removed because of a schema that it does not know.
///
/// The run id is made before anything is stored, so the second is not later
/// than 30 days after the first storage, unless the clock was set back between
/// the two. Without a valid record nothing can be authorized or read; this
/// limit only says when the bytes have to go.
#[must_use]
pub const fn release_limit(
	run: Ulid,
	record: &Result<RetentionRecord, RetentionError>,
) -> Option<ReleaseLimit> {
	match record {
		Ok(record) => Some(ReleaseLimit { at_ms: record.limit_ms, source: LimitSource::Record }),
		Err(RetentionError::Version { .. }) => None,
		Err(_) => Some(ReleaseLimit {
			at_ms:  run.timestamp_ms() + MAX_RETENTION_MS,
			source: LimitSource::RunId,
		}),
	}
}
