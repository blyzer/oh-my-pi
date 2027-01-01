//! Dependency scope, change sets, the touch test and what a finding reads as
//! (ADR 0082 S4 R2 to R5).
//!
//! Everything here is derived for one head and never written. `omp-review`
//! does no I/O: the caller (S8) resolves which revisions are known, runs
//! `git diff` and lists manifests, and hands the results in. A change set is
//! measured from a record's scope revision to the new head, never as a chain,
//! so a change that was reverted before the new head does not touch.

use std::collections::BTreeMap;

use omp_core::Str;
use thiserror::Error;

use crate::{
	Finding, FindingFingerprint, FindingState, Recorded, ReviewFold, ReviewSession, Revision,
	transition::{predecessor_equal, session_base},
};

/// The dependency manifest names, a closed list (S4 R2). A lockfile is never a
/// manifest, and an ecosystem not on the list has no dependency scope.
pub const MANIFEST_NAMES: [&str; 4] = ["Cargo.toml", "package.json", "pyproject.toml", "go.mod"];

/// Whether a repository-relative path names a dependency manifest.
pub fn is_manifest(path: &str) -> bool {
	MANIFEST_NAMES.contains(&split_path(path).1)
}

/// A path's directory (`""` for the repository root) and file name.
fn split_path(path: &str) -> (&str, &str) {
	path.rsplit_once('/').unwrap_or(("", path))
}

/// The directories above a file, nearest first, ending at the root `""`.
fn ancestors(file: &str) -> Vec<&str> {
	let mut dirs = Vec::new();
	let mut dir = split_path(file).0;
	loop {
		dirs.push(dir);
		if dir.is_empty() {
			return dirs;
		}
		dir = split_path(dir).0;
	}
}

/// The lines of a file a record depends on.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ScopeLines {
	/// The whole file.
	WholeFile,
	/// One-based inclusive lines at the scope revision.
	Range {
		/// First line.
		start: u64,
		/// Last line.
		end:   u64,
	},
}

/// What a record depends on, derived and never stored (S4 R2).
///
/// The caller resolves "known" (the revision resolves to a commit in the
/// object store) before it calls [`touch`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingScope {
	/// The candidate of the session that holds the record; one per record.
	pub revision:       Recorded<Revision>,
	/// Whether `revision` is recorded and resolves.
	pub revision_known: bool,
	/// Whether the record's target is recorded and both its revisions resolve.
	pub target_known:   bool,
	/// The record's file, `details.file_path`.
	pub file:           Str,
	/// The lines of `file` the record depends on.
	pub lines:          ScopeLines,
}

impl FindingScope {
	/// The scope of `record`, held by `session`.
	///
	/// `resolves` says whether a revision resolves to a commit in the object
	/// store; it is the only definition of known. A fresh record (its target is
	/// the session's target, or unknown) with `1 <= line_start <= line_end` has
	/// those lines; a carried record, and a record without a valid line range,
	/// has the whole file.
	pub fn new(
		record: &Finding,
		session: &ReviewSession,
		resolves: impl Fn(&Revision) -> bool,
	) -> Self {
		let fresh = record.target.known().is_none_or(|target| {
			session
				.target
				.known()
				.is_some_and(|own| own == target.as_target())
		});
		let (start, end) = (record.details.line_start, record.details.line_end);
		let lines = if fresh && (1..=end).contains(&start) {
			ScopeLines::Range { start, end }
		} else {
			ScopeLines::WholeFile
		};
		Self {
			revision: session.candidate.clone(),
			revision_known: session.candidate.known().is_some_and(&resolves),
			target_known: record.target.known().is_some_and(|target| {
				let (base, head) = target.as_target().endpoints();
				resolves(base) && resolves(head)
			}),
			file: record.details.file_path.clone(),
			lines,
		}
	}
}

/// One hunk of a `-U0` diff, as its old-side coordinates.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Hunk {
	/// The `start` of the `-` side of the hunk header.
	pub start: u64,
	/// The `count` of the `-` side; `0` is an insertion after `start`.
	pub count: u64,
}

/// Why a hunk header does not parse.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum HunkHeaderError {
	/// The text is not a `@@ -start[,count] +start[,count] @@` header.
	#[error("malformed hunk header")]
	Malformed,
}

impl Hunk {
	/// Parses the old side of a unified hunk header.
	///
	/// A `-` side with no `,count` means a count of 1, because git omits a
	/// count of 1: `@@ -5 +6 @@` changes line 5.
	///
	/// # Errors
	///
	/// [`HunkHeaderError::Malformed`] for any other text.
	pub fn parse_header(header: &str) -> Result<Self, HunkHeaderError> {
		let malformed = || HunkHeaderError::Malformed;
		let rest = header.strip_prefix("@@ -").ok_or_else(malformed)?;
		let (old, rest) = rest.split_once(' ').ok_or_else(malformed)?;
		if !rest.starts_with('+') || !rest.contains(" @@") {
			return Err(malformed());
		}
		let (start, count) = old.split_once(',').unwrap_or((old, "1"));
		let number = |text: &str| -> Result<u64, HunkHeaderError> {
			if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
				return Err(malformed());
			}
			text.parse().map_err(|_| malformed())
		};
		Ok(Self { start: number(start)?, count: number(count)? })
	}

	/// The old-side lines the hunk covers, inclusive: `start..=start+count-1`,
	/// or `start..=start+1` for an insertion after `start`.
	const fn covers(self) -> (u64, u64) {
		if self.count == 0 {
			(self.start, self.start.saturating_add(1))
		} else {
			(self.start, self.start.saturating_add(self.count - 1))
		}
	}

	const fn overlaps(self, start: u64, end: u64) -> bool {
		let (first, last) = self.covers();
		first <= end && last >= start
	}
}

/// What happened to one path between the two revisions of a change set.
///
/// There is no rename: under `--no-renames` a moved file is `Deleted` plus
/// `Added`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChangeKind {
	/// The content changed in these hunks; `mode_changed` when the mode changed
	/// too.
	Modified {
		/// The hunks, old-side coordinates.
		hunks:        Vec<Hunk>,
		/// Whether the file mode changed as well.
		mode_changed: bool,
	},
	/// The path is gone at `to`.
	Deleted,
	/// The path is new at `to`.
	Added,
	/// The path changed type (raw status `T`, for example a file to a symlink).
	TypeChanged,
	/// A binary change.
	Binary,
	/// Only the mode changed.
	ModeOnly,
}

/// One path's change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChange {
	/// Repository-relative path.
	pub path:   Str,
	/// What happened to it.
	pub change: ChangeKind,
}

/// The files part of a change set: complete listings, or not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChangeFiles {
	/// Every listing succeeded.
	Complete {
		/// One entry per changed path.
		changes:           Vec<FileChange>,
		/// The manifest paths present at `from`.
		manifests_at_from: Vec<Str>,
		/// For every finding file asked about, whether it exists at `from`.
		presence_at_from:  BTreeMap<Str, bool>,
	},
	/// A diff failed or did not parse, or a listing failed.
	Incomplete,
}

impl ChangeFiles {
	/// Assembles the three listings; any that failed (`None`) makes the whole
	/// `Incomplete`.
	pub fn from_listings(
		changes: Option<Vec<FileChange>>,
		manifests_at_from: Option<Vec<Str>>,
		presence_at_from: Option<BTreeMap<Str, bool>>,
	) -> Self {
		match (changes, manifests_at_from, presence_at_from) {
			(Some(changes), Some(manifests_at_from), Some(presence_at_from)) => {
				Self::Complete { changes, manifests_at_from, presence_at_from }
			},
			_ => Self::Incomplete,
		}
	}
}

/// The changes from a scope revision to a new head (S4 R3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeSet {
	/// The revision measured from; must be the scope's revision.
	pub from:  Revision,
	/// The revision measured to; must be the head.
	pub to:    Revision,
	/// What changed between them.
	pub files: ChangeFiles,
}

/// Why a scope was touched.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TouchReason {
	/// The target or the scope revision is not known: the record cannot be
	/// placed in a lineage.
	Unknown,
	/// What changed cannot be told.
	Incomplete,
	/// The path is gone.
	PathGone,
	/// The content the record depends on changed.
	Content,
	/// A manifest the record depends on changed.
	Dependency,
}

/// Whether a change set touches a scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Touch {
	/// Nothing the record depends on changed.
	Untouched,
	/// Touched, with every reason that fired, each once, in rule order.
	Touched(Vec<TouchReason>),
}

/// A change set that does not belong to the scope or the head. It never reads
/// as `Untouched`: the caller refuses the carry or the read.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum ScopeError {
	/// The change set is not measured from the scope revision.
	#[error("the change set is not measured from the scope revision")]
	RevisionMismatch,
	/// The change set is not measured to the head.
	#[error("the change set is not measured to the head")]
	HeadMismatch,
}

/// The touch test (S4 R4).
///
/// Rules 0 to 3 return at once; rule 4 returns the first outcome that
/// applies; rules 5 to 8 keep every reason that fires, in rule order, each
/// once at its first position.
///
/// # Errors
///
/// [`ScopeError`] when a supplied change set is not measured from the scope
/// revision to `head`.
pub fn touch(
	scope: &FindingScope,
	state: &FindingState,
	change_set: Option<&ChangeSet>,
	head: &Revision,
) -> Result<Touch, ScopeError> {
	// Rule 0: an obsolete governing record is exempt.
	if matches!(state, FindingState::Obsolete) {
		return Ok(Touch::Untouched);
	}
	// Rule 1: a record that cannot be placed in a lineage.
	if !scope.target_known || !scope.revision_known {
		return Ok(Touch::Touched(vec![TouchReason::Unknown]));
	}
	// Rule 2: a change set measured from elsewhere or to elsewhere.
	if let Some(change_set) = change_set {
		if scope.revision.known() != Some(&change_set.from) {
			return Err(ScopeError::RevisionMismatch);
		}
		if change_set.to != *head {
			return Err(ScopeError::HeadMismatch);
		}
	}
	// Rule 3: nothing can be told.
	let incomplete = Ok(Touch::Touched(vec![TouchReason::Incomplete]));
	let Some(ChangeSet {
		files: ChangeFiles::Complete { changes, manifests_at_from, presence_at_from },
		..
	}) = change_set
	else {
		return incomplete;
	};
	let Some(&present) = presence_at_from.get(scope.file.as_str()) else {
		return incomplete;
	};

	let entries = entries_for(changes, &scope.file);
	// Rule 4: the first outcome that applies.
	if entries.contains(&&ChangeKind::Deleted) {
		return Ok(Touch::Touched(vec![TouchReason::PathGone]));
	}
	let added = entries.contains(&&ChangeKind::Added);
	if !present {
		// Wider reading of clause 1 (re-check of round 9, F6): any entry but
		// `Added` for a path marked absent is `PathGone`.
		let reason = if added {
			TouchReason::Content
		} else {
			TouchReason::PathGone
		};
		return Ok(Touch::Touched(vec![reason]));
	}
	if added {
		return incomplete;
	}

	let mut reasons = Vec::new();
	// Rule 5: a change of type, a binary change or a mode change.
	for change in &entries {
		if matches!(
			change,
			ChangeKind::TypeChanged
				| ChangeKind::Binary
				| ChangeKind::ModeOnly
				| ChangeKind::Modified { mode_changed: true, .. }
		) {
			push_once(&mut reasons, TouchReason::Content);
		}
	}
	// Rule 6: whole-file scope, and a modification with nothing to measure.
	for change in &entries {
		if let ChangeKind::Modified { hunks, mode_changed } = change {
			if scope.lines == ScopeLines::WholeFile && !hunks.is_empty() {
				push_once(&mut reasons, TouchReason::Content);
			}
			if hunks.is_empty() && !mode_changed {
				push_once(&mut reasons, TouchReason::Incomplete);
			}
		}
	}
	// Rule 7: line scope, any overlapping hunk.
	if let ScopeLines::Range { start, end } = scope.lines {
		for change in &entries {
			if let ChangeKind::Modified { hunks, .. } = change
				&& hunks.iter().any(|hunk| hunk.overlaps(start, end))
			{
				push_once(&mut reasons, TouchReason::Content);
			}
		}
	}
	// Rule 8: the nearest manifest, or an added one as near or nearer.
	if dependency_touched(&scope.file, changes, manifests_at_from) {
		push_once(&mut reasons, TouchReason::Dependency);
	}
	// Rule 9, named dependencies: none until Q1 lands.

	if reasons.is_empty() {
		Ok(Touch::Untouched)
	} else {
		Ok(Touch::Touched(reasons))
	}
}

/// The entries for `file`. A path both `Deleted` and `Added` is one
/// `TypeChanged`, as the patch part of `git diff` prints a type change (S4
/// R3).
fn entries_for<'a>(changes: &'a [FileChange], file: &str) -> Vec<&'a ChangeKind> {
	let entries: Vec<&ChangeKind> = changes
		.iter()
		.filter(|change| change.path.as_str() == file)
		.map(|change| &change.change)
		.collect();
	if entries.contains(&&ChangeKind::Deleted) && entries.contains(&&ChangeKind::Added) {
		return entries
			.into_iter()
			.map(|change| match change {
				ChangeKind::Deleted | ChangeKind::Added => &ChangeKind::TypeChanged,
				other => other,
			})
			.collect();
	}
	entries
}

/// Adds `reason` unless it is already present, so each reason appears once,
/// at its first position.
fn push_once(reasons: &mut Vec<TouchReason>, reason: TouchReason) {
	if !reasons.contains(&reason) {
		reasons.push(reason);
	}
}

/// Rule 8. A change to a nearest manifest (every manifest in the nearest
/// directory above the file holding one at `from`), or an `Added` manifest
/// nearer than it or in that same directory (R2: a directory with several
/// manifests has all of them as nearest). With no manifest above the file at
/// `from`, the nearest `Added` manifest above it. Other manifests and every
/// lockfile touch nothing.
fn dependency_touched(file: &str, changes: &[FileChange], manifests_at_from: &[Str]) -> bool {
	let dirs = ancestors(file);
	let depth = |path: &str| -> Option<usize> {
		if !is_manifest(path) {
			return None;
		}
		let dir = split_path(path).0;
		dirs.iter().position(|ancestor| *ancestor == dir)
	};
	let nearest = manifests_at_from
		.iter()
		.filter_map(|manifest| depth(manifest.as_str()))
		.min();
	let mut added = changes
		.iter()
		.filter(|change| change.change == ChangeKind::Added)
		.filter_map(|change| depth(change.path.as_str()));
	match nearest {
		Some(level) => {
			changes.iter().any(|change| {
				depth(change.path.as_str()) == Some(level) && manifests_at_from.contains(&change.path)
			}) || added.any(|depth| depth <= level)
		},
		None => added.next().is_some(),
	}
}

/// What a finding reads as at one head (S4 R5); derived, never written.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Applicability {
	/// Holds at this head as recorded.
	Current,
	/// A disposition or an open finding needs to be revalidated.
	NeedsRevalidation,
	/// A verified finding needs to be verified again.
	NeedsReverification,
	/// `Obsolete`: exempt, never current, resolved or verified.
	Exempt,
	/// A new `Open` record whose predecessor was resolved.
	Regression,
}

/// The facts the fold derives about one record, for [`applicability`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FoldView<'a> {
	/// The record is a carried copy (set into `Open` by revalidation).
	pub carried:      bool,
	/// For a carried copy: the state of the first record on its chain of
	/// carried copies that is not an undecided carried copy.
	pub chain_origin: Option<&'a FindingState>,
	/// The state of the same-fingerprint predecessor, resolved through the
	/// chain of carried copies; `None` when the record has no fingerprint or
	/// no predecessor.
	pub predecessor:  Option<&'a FindingState>,
}

/// What `record` reads as, given the fold's view of it and its touch.
///
/// The order of reads: `Exempt`; an undecided carried copy; `Regression`;
/// then the state-by-touch reads.
pub const fn applicability(record: &Finding, view: &FoldView<'_>, touch: &Touch) -> Applicability {
	let Some(state) = record.state.known() else {
		// A state that was not recorded is not known to hold here.
		return Applicability::NeedsRevalidation;
	};
	if matches!(state, FindingState::Obsolete) {
		return Applicability::Exempt;
	}
	let open = matches!(state, FindingState::Open);
	if view.carried && open {
		// An undecided carried copy, whatever `touch` says.
		return if matches!(view.chain_origin, Some(FindingState::VerifiedResolved)) {
			Applicability::NeedsReverification
		} else {
			Applicability::NeedsRevalidation
		};
	}
	if !view.carried
		&& open
		&& matches!(view.predecessor, Some(FindingState::Fixed | FindingState::VerifiedResolved))
	{
		return Applicability::Regression;
	}
	match (touch, state) {
		(Touch::Untouched, _) => Applicability::Current,
		(Touch::Touched(_), FindingState::VerifiedResolved) => Applicability::NeedsReverification,
		(Touch::Touched(_), _) => Applicability::NeedsRevalidation,
	}
}

/// One record of a fold with the facts the R5 reads derive for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordView<'a> {
	/// The session that holds the record.
	pub session: &'a ReviewSession,
	/// The record as folded.
	pub record:  &'a Finding,
	/// What the fold derives about the record, for [`applicability`].
	pub view:    FoldView<'a>,
}

/// The [`FoldView`] of every record of `fold`, in the journal order of their
/// `finding.recorded` events (S4 R5).
///
/// - A carried copy's `chain_origin` is the state of the first record on its
///   chain of carried copies that is not an undecided carried copy. The chain
///   follows the predecessor of guard P: the P-equal record in the latest
///   earlier session with the same base that holds one before the copy, the
///   last of several in journal order (R5 "Predecessor").
/// - A fresh record's `predecessor` is the state of the record that governs its
///   fingerprint at its session's candidate, over the records that precede it
///   in the sessions opened before its own, resolved through the chain of
///   carried copies. A carried copy's `predecessor` is its `chain_origin`. A
///   record with no fingerprint has none.
/// - Every state is the one folded up to the record that reads it, which is
///   what guard P saw when the fold accepted the record.
///
/// A record the fold did not order (a `ReviewFold` built by hand) is placed
/// after the ordered ones, session by session, and read in its recorded state.
pub fn fold_views(fold: &ReviewFold) -> Vec<RecordView<'_>> {
	FoldReads::new(fold).views()
}

/// The record of `fold` that governs `record`'s fingerprint for `head`
/// within `base` (S4 R5 "Governing record").
///
/// That is the record in a session with candidate `head` and base `base`, the
/// last in journal order if several sessions share `head`; otherwise the
/// latest record, in journal order, of a session with base `base`. Other
/// bases never govern. Matching uses the full fingerprint (file, category and
/// anchor). A record with no fingerprint (no or a blank anchor, or an unknown
/// category) is never matched and governs only itself: the answer is then the
/// record itself, when a session of `fold` with base `base` holds it.
pub fn governing_record<'a>(
	fold: &'a ReviewFold,
	record: &Finding,
	base: &Revision,
	head: &Revision,
) -> Option<&'a Finding> {
	let reads = FoldReads::new(fold);
	let at = match record.fingerprint() {
		Some(fingerprint) => {
			reads.governing(&fingerprint, base, head, reads.entries.len(), reads.sessions.len())
		},
		None => reads
			.entries
			.iter()
			.position(|entry| entry.record.id == record.id && reads.base(entry.session) == Some(base)),
	};
	at.map(|at| reads.entries[at].record)
}

/// The state every record is recorded in.
static OPEN: FindingState = FindingState::Open;

/// The records of a fold in journal order, with what the R5 reads need.
struct FoldReads<'a> {
	sessions: Vec<&'a ReviewSession>,
	entries:  Vec<ReadEntry<'a>>,
}

/// One record of a fold.
struct ReadEntry<'a> {
	/// The index of its session in `FoldReads::sessions`.
	session:     usize,
	record:      &'a Finding,
	fingerprint: Option<FindingFingerprint>,
	/// A carried copy: its target is recorded and is not its session's.
	carried:     bool,
	/// Its position in journal order.
	recorded:    usize,
	/// Its folded state holds for a reader after this position; before it,
	/// the record was `Open`.
	settled:     usize,
}

impl<'a> FoldReads<'a> {
	fn new(fold: &'a ReviewFold) -> Self {
		let sessions: Vec<&ReviewSession> =
			fold.sessions.iter().map(|folded| &folded.session).collect();
		let mut held: Vec<(usize, &Finding)> = sessions
			.iter()
			.enumerate()
			.flat_map(|(index, session)| session.findings.iter().map(move |record| (index, record)))
			.collect();
		let mut entries = Vec::with_capacity(held.len());
		let mut next = 0;
		for order in &fold.order {
			let Some(at) = held
				.iter()
				.position(|(_, record)| record.id == order.finding)
			else {
				continue;
			};
			let (session, record) = held.remove(at);
			let settled = order.transitioned.unwrap_or(order.recorded);
			next = next.max(settled.max(order.recorded).saturating_add(1));
			entries.push(ReadEntry::new(sessions[session], session, record, order.recorded, settled));
		}
		// Records the fold did not order: after the others, in their recorded
		// state.
		for (session, record) in held {
			entries.push(ReadEntry::new(sessions[session], session, record, next, 0));
			next = next.saturating_add(1);
		}
		Self { sessions, entries }
	}

	fn base(&self, session: usize) -> Option<&'a Revision> {
		session_base(self.sessions[session])
	}

	/// The state of the entry at `at` as a reader at `position` sees it.
	fn state_at(&self, at: usize, position: usize) -> Option<&'a FindingState> {
		let entry = &self.entries[at];
		if entry.settled < position {
			entry.record.state.known()
		} else {
			Some(&OPEN)
		}
	}

	/// The state of the entry at `at` for a reader at `position`, resolved
	/// through the chain of carried copies: an undecided carried copy gives way
	/// to the record it was carried from, and every link is read at the
	/// reader's `position`, not when the link after it was recorded (R5
	/// "Predecessor"). A link always precedes the copy, so the walk ends.
	fn resolved(&self, at: usize, position: usize) -> Option<&'a FindingState> {
		let state = self.state_at(at, position);
		if self.entries[at].carried && matches!(state, Some(FindingState::Open)) {
			self
				.carried_from(at)
				.and_then(|from| self.resolved(from, position))
		} else {
			state
		}
	}

	/// The predecessor of guard P of the carried copy at `at`.
	fn carried_from(&self, at: usize) -> Option<usize> {
		let entry = &self.entries[at];
		let base = self.base(entry.session)?;
		self.entries[..at]
			.iter()
			.enumerate()
			.filter(|(_, held)| {
				held.session < entry.session
					&& self.base(held.session) == Some(base)
					&& predecessor_equal(held.record, entry.record)
			})
			.max_by_key(|(index, held)| (held.session, *index))
			.map(|(index, _)| index)
	}

	/// The same-fingerprint predecessor of the fresh record at `at`.
	fn raised_after(&self, at: usize) -> Option<usize> {
		let entry = &self.entries[at];
		let fingerprint = entry.fingerprint.as_ref()?;
		let session = self.sessions[entry.session];
		self.governing(
			fingerprint,
			self.base(entry.session)?,
			session.candidate.known()?,
			at,
			entry.session,
		)
	}

	/// The governing record of `fingerprint` for `head` within `base`, over the
	/// first `before` entries and the sessions before `sessions_before`.
	fn governing(
		&self,
		fingerprint: &FindingFingerprint,
		base: &Revision,
		head: &Revision,
		before: usize,
		sessions_before: usize,
	) -> Option<usize> {
		self.entries[..before]
			.iter()
			.enumerate()
			.filter(|(_, held)| {
				held.session < sessions_before
					&& held.fingerprint.as_ref() == Some(fingerprint)
					&& self.base(held.session) == Some(base)
			})
			.max_by_key(|(index, held)| {
				(self.sessions[held.session].candidate.known() == Some(head), *index)
			})
			.map(|(index, _)| index)
	}

	fn views(&self) -> Vec<RecordView<'a>> {
		let mut views = Vec::with_capacity(self.entries.len());
		for (at, entry) in self.entries.iter().enumerate() {
			let view = if entry.carried {
				let origin = self
					.carried_from(at)
					.and_then(|from| self.resolved(from, entry.recorded));
				FoldView {
					carried:      true,
					chain_origin: origin,
					predecessor:  entry.fingerprint.as_ref().and(origin),
				}
			} else {
				let predecessor = self
					.raised_after(at)
					.and_then(|from| self.resolved(from, entry.recorded));
				FoldView { carried: false, chain_origin: None, predecessor }
			};
			views.push(RecordView {
				session: self.sessions[entry.session],
				record: entry.record,
				view,
			});
		}
		views
	}
}

impl<'a> ReadEntry<'a> {
	fn new(
		session: &ReviewSession,
		index: usize,
		record: &'a Finding,
		recorded: usize,
		settled: usize,
	) -> Self {
		let carried = record
			.target
			.known()
			.is_some_and(|target| session.target.known() != Some(target.as_target()));
		Self { session: index, record, fingerprint: record.fingerprint(), carried, recorded, settled }
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		FileCoverageStatus, FindingCategory, FindingId, FindingPriority, FindingPublication,
		FoldError, Guard, RejectionReason, ReviewEvent, ReviewSessionId, ReviewTarget, TargetRef,
		fold,
		test_support::{At, S0, S1, S2, agent, finding, revision, target},
	};

	const FILE: &str = "src/lib.rs";

	fn lines() -> ScopeLines {
		ScopeLines::Range { start: 10, end: 12 }
	}

	/// A known scope at revision `b…` for `file`.
	fn scope_of(file: &str, lines: ScopeLines) -> FindingScope {
		FindingScope {
			revision: Recorded::Known(revision('b')),
			revision_known: true,
			target_known: true,
			file: Str::new(file),
			lines,
		}
	}

	fn scope(lines: ScopeLines) -> FindingScope {
		scope_of(FILE, lines)
	}

	fn head() -> Revision {
		revision('c')
	}

	fn hunk(start: u64, count: u64) -> Hunk {
		Hunk { start, count }
	}

	fn entry(path: &str, change: ChangeKind) -> FileChange {
		FileChange { path: Str::new(path), change }
	}

	fn modified(path: &str, hunks: &[Hunk]) -> FileChange {
		entry(path, ChangeKind::Modified { hunks: hunks.to_vec(), mode_changed: false })
	}

	/// A complete change set from `b…` to `c…`.
	fn complete(
		changes: Vec<FileChange>,
		manifests: &[&str],
		presence: &[(&str, bool)],
	) -> ChangeSet {
		ChangeSet {
			from:  revision('b'),
			to:    head(),
			files: ChangeFiles::Complete {
				changes,
				manifests_at_from: manifests.iter().map(Str::new).collect(),
				presence_at_from: presence
					.iter()
					.map(|(path, present)| (Str::new(path), *present))
					.collect(),
			},
		}
	}

	/// A complete change set in which the scope file exists at `from`.
	fn present(changes: Vec<FileChange>) -> ChangeSet {
		complete(changes, &[], &[(FILE, true)])
	}

	fn open_touch(scope: &FindingScope, change_set: &ChangeSet) -> Result<Touch, ScopeError> {
		touch(scope, &FindingState::Open, Some(change_set), &head())
	}

	#[allow(clippy::unnecessary_wraps, reason = "compared with the Result that touch returns")]
	fn touched(reasons: &[TouchReason]) -> Result<Touch, ScopeError> {
		Ok(Touch::Touched(reasons.to_vec()))
	}

	fn reason(text: &str) -> RejectionReason {
		RejectionReason::parse(text).expect("non-blank reason")
	}

	fn every_state() -> [FindingState; 6] {
		[
			FindingState::Open,
			FindingState::Fixed,
			FindingState::RejectedWithReason { reason: reason("not a bug") },
			FindingState::Waived,
			FindingState::Obsolete,
			FindingState::VerifiedResolved,
		]
	}

	fn session_at(base: char, head: char) -> ReviewSession {
		let target = ReviewTarget::RefRange { base: revision(base), head: revision(head) };
		ReviewSession::open(ReviewSessionId::from("S-1"), target, vec![agent()])
	}

	const fn resolves_all(_: &Revision) -> bool {
		true
	}

	// --- Scope ---

	#[test]
	fn a_record_has_one_scope_revision_the_candidate_of_its_session() {
		let session = session_at('a', 'b');
		for state in every_state() {
			let record = Finding { state: Recorded::Known(state.clone()), ..finding("F-1") };
			let scope = FindingScope::new(&record, &session, resolves_all);
			assert_eq!(scope.revision, Recorded::Known(revision('b')), "{state:?}");
			assert!(scope.revision_known && scope.target_known, "{state:?}");
		}
		// A carried record's scope revision is its own session's candidate, not
		// its target's head.
		let later = session_at('a', 'c');
		let scope = FindingScope::new(&finding("F-2"), &later, resolves_all);
		assert_eq!(scope.revision, Recorded::Known(revision('c')));

		// Known means resolves: a candidate that no longer resolves is unknown,
		// and so is a target with an endpoint that does not.
		let gone = revision('b');
		let scope = FindingScope::new(&finding("F-1"), &session, |rev| *rev != gone);
		assert!(!scope.revision_known && !scope.target_known);
		let mut unrecorded = session_at('a', 'b');
		unrecorded.candidate = Recorded::Unknown;
		let scope = FindingScope::new(&finding("F-1"), &unrecorded, resolves_all);
		assert_eq!(scope.revision, Recorded::Unknown);
		assert!(!scope.revision_known && scope.target_known);
		let untargeted = Finding { target: Recorded::Unknown, ..finding("F-1") };
		assert!(!FindingScope::new(&untargeted, &session, resolves_all).target_known);
	}

	#[test]
	fn scope_of_a_fresh_record_is_its_lines_at_its_session_candidate() {
		let session = session_at('a', 'b');
		let scope = FindingScope::new(&finding("F-1"), &session, resolves_all);
		assert_eq!(scope, scope_of(FILE, lines()));
		// An unknown target is fresh by S4's choice.
		let untargeted = Finding { target: Recorded::Unknown, ..finding("F-1") };
		assert_eq!(FindingScope::new(&untargeted, &session, resolves_all).lines, lines());
	}

	#[test]
	fn a_finding_without_a_valid_line_range_has_whole_file_scope() {
		let session = session_at('a', 'b');
		for (start, end) in [(0, 0), (0, 5), (7, 6)] {
			let mut record = finding("F-1");
			record.details.line_start = start;
			record.details.line_end = end;
			let scope = FindingScope::new(&record, &session, resolves_all);
			assert_eq!(scope.lines, ScopeLines::WholeFile, "{start}..{end}");
		}
		let mut single = finding("F-1");
		single.details.line_start = 4;
		single.details.line_end = 4;
		let scope = FindingScope::new(&single, &session, resolves_all);
		assert_eq!(scope.lines, ScopeLines::Range { start: 4, end: 4 });
	}

	#[test]
	fn a_carried_record_has_whole_file_scope() {
		// `F-2` keeps its target `a..b` in a session at `a..c`.
		let later = session_at('a', 'c');
		let scope = FindingScope::new(&finding("F-2"), &later, resolves_all);
		assert_eq!(scope.lines, ScopeLines::WholeFile);
		assert_eq!(scope.file, Str::new(FILE));
		assert!(scope.target_known);
		// Whole-file scope: an edit far from the record's lines touches.
		let far = present(vec![modified(FILE, &[hunk(400, 2)])]);
		let carried = FindingScope { revision: Recorded::Known(revision('b')), ..scope };
		assert_eq!(open_touch(&carried, &far), touched(&[TouchReason::Content]));
	}

	#[test]
	fn an_ecosystem_not_on_the_manifest_list_has_no_dependency_scope() {
		for name in MANIFEST_NAMES {
			assert!(is_manifest(name), "{name}");
			assert!(is_manifest(&format!("crates/x/{name}")), "{name}");
		}
		let others = ["requirements.txt", "pom.xml", "Gemfile", "Cargo.lock", "Pipfile"];
		for name in others {
			assert!(!is_manifest(name), "{name}");
		}
		let file = "app/main.py";
		let scope = scope_of(file, ScopeLines::WholeFile);
		let listed: Vec<String> = others.iter().map(|name| format!("app/{name}")).collect();
		let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
		let mut changes: Vec<FileChange> = listed
			.iter()
			.map(|path| modified(path, &[hunk(1, 1)]))
			.collect();
		changes.push(entry("app/setup.cfg", ChangeKind::Added));
		let change_set = complete(changes, &listed, &[(file, true)]);
		assert_eq!(open_touch(&scope, &change_set), Ok(Touch::Untouched));
	}

	// --- Touch ---

	#[test]
	fn a_change_in_another_file_leaves_the_scope_untouched() {
		let change_set = present(vec![modified("src/other.rs", &[hunk(11, 1)])]);
		assert_eq!(open_touch(&scope(lines()), &change_set), Ok(Touch::Untouched));
		assert_eq!(open_touch(&scope(ScopeLines::WholeFile), &change_set), Ok(Touch::Untouched));
	}

	#[test]
	fn a_hunk_inside_the_line_range_touches_the_scope() {
		for overlapping in
			[hunk(10, 1), hunk(12, 1), hunk(11, 1), hunk(8, 3), hunk(12, 5), hunk(1, 50)]
		{
			let change_set = present(vec![modified(FILE, &[hunk(90, 1), overlapping])]);
			assert_eq!(
				open_touch(&scope(lines()), &change_set),
				touched(&[TouchReason::Content]),
				"{overlapping:?}"
			);
		}
	}

	#[test]
	fn a_hunk_outside_the_line_range_leaves_the_scope_untouched() {
		for outside in [hunk(1, 9), hunk(13, 4), hunk(200, 1), hunk(8, 0)] {
			let change_set = present(vec![modified(FILE, &[outside])]);
			assert_eq!(open_touch(&scope(lines()), &change_set), Ok(Touch::Untouched), "{outside:?}");
		}
	}

	#[test]
	fn an_insertion_after_the_last_line_touches_the_scope() {
		let change_set = present(vec![modified(FILE, &[hunk(12, 0)])]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::Content]));
		// An insertion after the line before the range covers the first line.
		let before = present(vec![modified(FILE, &[hunk(9, 0)])]);
		assert_eq!(open_touch(&scope(lines()), &before), touched(&[TouchReason::Content]));
	}

	#[test]
	fn a_deletion_starting_on_the_next_line_leaves_the_scope_untouched() {
		for next in [hunk(13, 1), hunk(13, 3)] {
			let change_set = present(vec![modified(FILE, &[next])]);
			assert_eq!(open_touch(&scope(lines()), &change_set), Ok(Touch::Untouched), "{next:?}");
		}
	}

	#[test]
	fn a_hunk_header_without_a_count_means_one_line() {
		assert_eq!(Hunk::parse_header("@@ -5 +6 @@"), Ok(hunk(5, 1)));
		assert_eq!(Hunk::parse_header("@@ -2,0 +3 @@"), Ok(hunk(2, 0)));
		assert_eq!(Hunk::parse_header("@@ -10,3 +10,4 @@ fn main() {"), Ok(hunk(10, 3)));
		assert_eq!(Hunk::parse_header("@@ -0,0 +1,7 @@"), Ok(hunk(0, 0)));
		for malformed in ["", "@@ +5 -6 @@", "@@ -x +6 @@", "@@ -5,y +6 @@", "@@ -5 +6", "-5 +6 @@"] {
			assert_eq!(
				Hunk::parse_header(malformed),
				Err(HunkHeaderError::Malformed),
				"{malformed:?}"
			);
		}
		// `@@ -12 +12 @@` changes line 12 only: it touches 10..=12, not 13..=14.
		let one = Hunk::parse_header("@@ -12 +12 @@").expect("header");
		let change_set = present(vec![modified(FILE, &[one])]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::Content]));
		let below = scope(ScopeLines::Range { start: 13, end: 14 });
		assert_eq!(open_touch(&below, &change_set), Ok(Touch::Untouched));
	}

	#[test]
	fn a_change_elsewhere_in_the_file_touches_a_whole_file_scope() {
		let change_set = present(vec![modified(FILE, &[hunk(500, 1)])]);
		assert_eq!(
			open_touch(&scope(ScopeLines::WholeFile), &change_set),
			touched(&[TouchReason::Content])
		);
		assert_eq!(open_touch(&scope(lines()), &change_set), Ok(Touch::Untouched));
	}

	#[test]
	fn a_modified_entry_with_no_hunk_is_incomplete() {
		let change_set = present(vec![modified(FILE, &[])]);
		for lines in [lines(), ScopeLines::WholeFile] {
			assert_eq!(open_touch(&scope(lines), &change_set), touched(&[TouchReason::Incomplete]));
		}
	}

	#[test]
	fn a_deleted_path_touches_every_state_including_verified() {
		let change_set = present(vec![entry(FILE, ChangeKind::Deleted)]);
		for state in every_state() {
			if state == FindingState::Obsolete {
				continue;
			}
			for lines in [lines(), ScopeLines::WholeFile] {
				assert_eq!(
					touch(&scope(lines), &state, Some(&change_set), &head()),
					touched(&[TouchReason::PathGone]),
					"{state:?}"
				);
			}
		}
	}

	#[test]
	fn a_path_absent_at_from_and_absent_at_to_is_path_gone() {
		let change_set =
			complete(vec![modified("src/other.rs", &[hunk(1, 1)])], &[], &[(FILE, false)]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::PathGone]));
		let empty = complete(Vec::new(), &[], &[(FILE, false)]);
		assert_eq!(
			open_touch(&scope(ScopeLines::WholeFile), &empty),
			touched(&[TouchReason::PathGone])
		);
	}

	#[test]
	fn a_deleted_entry_for_a_path_absent_at_from_is_path_gone() {
		let change_set = complete(vec![entry(FILE, ChangeKind::Deleted)], &[], &[(FILE, false)]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::PathGone]));
	}

	#[test]
	fn a_modified_entry_for_a_path_absent_at_from_is_path_gone() {
		// The wider reading of rule 4 clause 1 (re-check of round 9, F6): any
		// entry but `Added` or `Deleted` for a path marked absent is `PathGone`.
		for change in [
			ChangeKind::Modified { hunks: vec![hunk(11, 1)], mode_changed: false },
			ChangeKind::Modified { hunks: vec![hunk(11, 1)], mode_changed: true },
			ChangeKind::TypeChanged,
			ChangeKind::Binary,
			ChangeKind::ModeOnly,
		] {
			let change_set = complete(vec![entry(FILE, change.clone())], &[], &[(FILE, false)]);
			assert_eq!(
				open_touch(&scope(lines()), &change_set),
				touched(&[TouchReason::PathGone]),
				"{change:?}"
			);
		}
	}

	#[test]
	fn a_path_absent_at_from_with_an_added_entry_touches_content() {
		let change_set = complete(vec![entry(FILE, ChangeKind::Added)], &[], &[(FILE, false)]);
		for lines in [lines(), ScopeLines::WholeFile] {
			assert_eq!(open_touch(&scope(lines), &change_set), touched(&[TouchReason::Content]));
		}
	}

	#[test]
	fn an_added_entry_for_a_path_present_at_from_is_incomplete() {
		let change_set = present(vec![entry(FILE, ChangeKind::Added)]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::Incomplete]));
	}

	#[test]
	fn a_file_to_symlink_change_is_a_type_change_not_path_gone() {
		let raw = present(vec![entry(FILE, ChangeKind::TypeChanged)]);
		assert_eq!(open_touch(&scope(lines()), &raw), touched(&[TouchReason::Content]));
		// The patch part prints it as a deletion plus an addition of the same
		// path; that pair is the same type change (S4 R3).
		let pair = present(vec![entry(FILE, ChangeKind::Deleted), entry(FILE, ChangeKind::Added)]);
		assert_eq!(open_touch(&scope(lines()), &pair), touched(&[TouchReason::Content]));
	}

	#[test]
	fn a_type_binary_or_mode_only_change_touches_content() {
		for change in [ChangeKind::TypeChanged, ChangeKind::Binary, ChangeKind::ModeOnly] {
			let change_set = present(vec![entry(FILE, change.clone())]);
			for lines in [lines(), ScopeLines::WholeFile] {
				assert_eq!(
					open_touch(&scope(lines), &change_set),
					touched(&[TouchReason::Content]),
					"{change:?}"
				);
			}
		}
	}

	#[test]
	fn a_mode_change_with_hunks_touches_content() {
		// The hunk is far from the line scope: the mode change alone touches.
		let change_set = present(vec![entry(FILE, ChangeKind::Modified {
			hunks:        vec![hunk(300, 1)],
			mode_changed: true,
		})]);
		for lines in [lines(), ScopeLines::WholeFile] {
			assert_eq!(open_touch(&scope(lines), &change_set), touched(&[TouchReason::Content]));
		}
	}

	const CRATE_FILE: &str = "crates/x/src/lib.rs";

	fn crate_scope() -> FindingScope {
		scope_of(CRATE_FILE, ScopeLines::Range { start: 10, end: 12 })
	}

	fn crate_touch(changes: Vec<FileChange>, manifests: &[&str]) -> Result<Touch, ScopeError> {
		open_touch(&crate_scope(), &complete(changes, manifests, &[(CRATE_FILE, true)]))
	}

	#[test]
	fn the_nearest_manifest_touches() {
		let manifests = ["Cargo.toml", "crates/x/Cargo.toml"];
		for change in [
			ChangeKind::Modified { hunks: vec![hunk(3, 1)], mode_changed: false },
			ChangeKind::Deleted,
			ChangeKind::ModeOnly,
		] {
			let changes = vec![entry("crates/x/Cargo.toml", change.clone())];
			assert_eq!(
				crate_touch(changes, &manifests),
				touched(&[TouchReason::Dependency]),
				"{change:?}"
			);
		}
		// A manifest in the file's own directory is nearest.
		let manifests = ["crates/x/Cargo.toml", "crates/x/src/Cargo.toml"];
		let changes = vec![modified("crates/x/src/Cargo.toml", &[hunk(1, 1)])];
		assert_eq!(crate_touch(changes, &manifests), touched(&[TouchReason::Dependency]));
	}

	#[test]
	fn a_directory_with_several_manifests_touches_on_any_of_them() {
		let manifests = ["crates/x/Cargo.toml", "crates/x/package.json", "crates/x/go.mod"];
		for manifest in manifests {
			let changes = vec![modified(manifest, &[hunk(1, 1)])];
			assert_eq!(
				crate_touch(changes, &manifests),
				touched(&[TouchReason::Dependency]),
				"{manifest}"
			);
		}
	}

	#[test]
	fn a_nearer_added_manifest_touches() {
		let changes = vec![entry("crates/x/src/package.json", ChangeKind::Added)];
		assert_eq!(
			crate_touch(changes, &["crates/x/Cargo.toml"]),
			touched(&[TouchReason::Dependency])
		);
	}

	#[test]
	fn an_added_manifest_beside_the_nearest_manifest_touches_the_scope() {
		// R2: a directory with several manifests has all of them as nearest, so
		// a manifest added beside the nearest one is nearest too.
		let beside = vec![entry("crates/x/package.json", ChangeKind::Added)];
		assert_eq!(
			crate_touch(beside, &["Cargo.toml", "crates/x/Cargo.toml"]),
			touched(&[TouchReason::Dependency])
		);
		// The same in the file's own directory.
		let own = vec![entry("crates/x/src/go.mod", ChangeKind::Added)];
		assert_eq!(
			crate_touch(own, &["crates/x/src/Cargo.toml"]),
			touched(&[TouchReason::Dependency])
		);
		// A lockfile added beside the nearest manifest still touches nothing.
		let lockfile = vec![entry("crates/x/Cargo.lock", ChangeKind::Added)];
		assert_eq!(crate_touch(lockfile, &["crates/x/Cargo.toml"]), Ok(Touch::Untouched));
	}

	#[test]
	fn a_farther_added_manifest_does_not_touch() {
		let changes = vec![entry("crates/package.json", ChangeKind::Added)];
		assert_eq!(crate_touch(changes, &["crates/x/Cargo.toml"]), Ok(Touch::Untouched));
	}

	#[test]
	fn an_added_manifest_above_a_file_with_no_manifest_touches() {
		// No manifest above the file at `from`: the nearest added one touches.
		let changes = vec![
			entry("crates/x/Cargo.toml", ChangeKind::Added),
			entry("Cargo.toml", ChangeKind::Added),
		];
		assert_eq!(crate_touch(changes, &[]), touched(&[TouchReason::Dependency]));
		let root_only = vec![entry("package.json", ChangeKind::Added)];
		assert_eq!(
			crate_touch(root_only, &["other/Cargo.toml"]),
			touched(&[TouchReason::Dependency])
		);
		// A manifest added beside the file, not above it, does not.
		let aside = vec![entry("crates/y/Cargo.toml", ChangeKind::Added)];
		assert_eq!(crate_touch(aside, &[]), Ok(Touch::Untouched));
	}

	#[test]
	fn a_farther_manifest_does_not_touch() {
		let manifests = ["package.json", "crates/package.json", "crates/x/Cargo.toml"];
		for farther in ["package.json", "crates/package.json"] {
			let changes = vec![modified(farther, &[hunk(1, 1)])];
			assert_eq!(crate_touch(changes, &manifests), Ok(Touch::Untouched), "{farther}");
		}
	}

	#[test]
	fn a_root_workspace_manifest_change_does_not_touch_a_crate_finding() {
		// R10 cost 4: a `[workspace.dependencies]` bump in the root manifest is in
		// a farther manifest than `crates/x/Cargo.toml`.
		let changes = vec![modified("Cargo.toml", &[hunk(40, 1)])];
		assert_eq!(
			crate_touch(changes, &["Cargo.toml", "crates/x/Cargo.toml"]),
			Ok(Touch::Untouched)
		);
	}

	#[test]
	fn a_lockfile_never_touches() {
		for lockfile in
			["crates/x/Cargo.lock", "Cargo.lock", "crates/x/package-lock.json", "crates/x/go.sum"]
		{
			let manifests = ["crates/x/Cargo.toml", lockfile];
			for change in [
				ChangeKind::Modified { hunks: vec![hunk(1, 1)], mode_changed: false },
				ChangeKind::Added,
				ChangeKind::Deleted,
			] {
				let changes = vec![entry(lockfile, change.clone())];
				assert_eq!(
					crate_touch(changes, &manifests),
					Ok(Touch::Untouched),
					"{lockfile} {change:?}"
				);
			}
		}
	}

	#[test]
	fn an_incomplete_change_set_touches_every_scope() {
		let change_set =
			ChangeSet { from: revision('b'), to: head(), files: ChangeFiles::Incomplete };
		for state in every_state() {
			if state == FindingState::Obsolete {
				continue;
			}
			for lines in [lines(), ScopeLines::WholeFile] {
				assert_eq!(
					touch(&scope(lines), &state, Some(&change_set), &head()),
					touched(&[TouchReason::Incomplete]),
					"{state:?}"
				);
			}
		}
	}

	#[test]
	fn a_missing_change_set_for_a_known_scope_is_incomplete() {
		for lines in [lines(), ScopeLines::WholeFile] {
			assert_eq!(
				touch(&scope(lines), &FindingState::VerifiedResolved, None, &head()),
				touched(&[TouchReason::Incomplete])
			);
		}
	}

	#[test]
	fn a_presence_map_without_the_scope_file_is_incomplete() {
		let change_set =
			complete(vec![modified(FILE, &[hunk(11, 1)])], &[], &[("src/other.rs", true)]);
		assert_eq!(open_touch(&scope(lines()), &change_set), touched(&[TouchReason::Incomplete]));
	}

	#[test]
	fn a_change_set_from_another_revision_is_refused() {
		let change_set = ChangeSet { from: revision('d'), ..present(Vec::new()) };
		assert_eq!(open_touch(&scope(lines()), &change_set), Err(ScopeError::RevisionMismatch));
	}

	#[test]
	fn a_change_set_to_another_head_is_refused() {
		let change_set = ChangeSet { to: revision('d'), ..present(Vec::new()) };
		assert_eq!(open_touch(&scope(lines()), &change_set), Err(ScopeError::HeadMismatch));
	}

	#[test]
	fn a_change_set_wrong_at_both_ends_is_a_revision_mismatch() {
		let change_set = ChangeSet { from: revision('d'), to: revision('e'), ..present(Vec::new()) };
		assert_eq!(open_touch(&scope(lines()), &change_set), Err(ScopeError::RevisionMismatch));
	}

	#[test]
	fn a_failed_manifest_listing_is_an_incomplete_change_set() {
		let changes = || Some(vec![modified(FILE, &[hunk(500, 1)])]);
		let presence = || Some(BTreeMap::from([(Str::new(FILE), true)]));
		let manifests = || Some(vec![Str::new("Cargo.toml")]);
		assert_eq!(ChangeFiles::from_listings(changes(), None, presence()), ChangeFiles::Incomplete);
		assert_eq!(
			ChangeFiles::from_listings(None, manifests(), presence()),
			ChangeFiles::Incomplete
		);
		assert_eq!(ChangeFiles::from_listings(changes(), manifests(), None), ChangeFiles::Incomplete);

		let failed = ChangeSet {
			from:  revision('b'),
			to:    head(),
			files: ChangeFiles::from_listings(changes(), None, presence()),
		};
		assert_eq!(open_touch(&scope(lines()), &failed), touched(&[TouchReason::Incomplete]));

		let listed = ChangeSet {
			from:  revision('b'),
			to:    head(),
			files: ChangeFiles::from_listings(changes(), manifests(), presence()),
		};
		assert_eq!(open_touch(&scope(lines()), &listed), Ok(Touch::Untouched));
	}

	#[test]
	fn a_scope_error_never_reads_as_untouched() {
		let empty = present(Vec::new());
		assert_eq!(open_touch(&scope(lines()), &empty), Ok(Touch::Untouched));
		for wrong in [ChangeSet { from: revision('d'), ..empty.clone() }, ChangeSet {
			to: revision('d'),
			..empty
		}] {
			for state in every_state() {
				if state == FindingState::Obsolete {
					continue;
				}
				let got = touch(&scope(lines()), &state, Some(&wrong), &head());
				assert!(got.is_err(), "{state:?}: {got:?}");
			}
		}
	}

	#[test]
	fn an_empty_change_set_leaves_every_scope_untouched() {
		let empty =
			complete(Vec::new(), &["crates/x/Cargo.toml"], &[(FILE, true), (CRATE_FILE, true)]);
		for state in every_state() {
			for scope in [scope(lines()), scope(ScopeLines::WholeFile), crate_scope()] {
				assert_eq!(
					touch(&scope, &state, Some(&empty), &head()),
					Ok(Touch::Untouched),
					"{state:?}"
				);
			}
		}
	}

	#[test]
	fn an_obsolete_record_is_exempt() {
		let obsolete = FindingState::Obsolete;
		let deleted = present(vec![entry(FILE, ChangeKind::Deleted)]);
		let wrong = ChangeSet { from: revision('d'), ..deleted.clone() };
		let incomplete = ChangeSet { files: ChangeFiles::Incomplete, ..deleted.clone() };
		for change_set in [Some(&deleted), Some(&wrong), Some(&incomplete), None] {
			assert_eq!(touch(&scope(lines()), &obsolete, change_set, &head()), Ok(Touch::Untouched));
		}
	}

	#[test]
	fn an_obsolete_record_with_an_unknown_target_is_exempt() {
		let unknown = FindingScope { target_known: false, revision_known: false, ..scope(lines()) };
		let deleted = present(vec![entry(FILE, ChangeKind::Deleted)]);
		for change_set in [Some(&deleted), None] {
			assert_eq!(
				touch(&unknown, &FindingState::Obsolete, change_set, &head()),
				Ok(Touch::Untouched)
			);
		}
	}

	#[test]
	fn every_touch_reason_that_fires_is_kept_in_rule_order() {
		let manifest = modified("src/Cargo.toml", &[hunk(1, 1)]);
		let with = |change: ChangeKind| {
			complete(vec![entry(FILE, change), manifest.clone()], &["src/Cargo.toml"], &[(FILE, true)])
		};
		// Rule 6 (no hunk) then rule 8.
		let no_hunk = with(ChangeKind::Modified { hunks: Vec::new(), mode_changed: false });
		assert_eq!(
			open_touch(&scope(lines()), &no_hunk),
			touched(&[TouchReason::Incomplete, TouchReason::Dependency])
		);
		// Rule 5 and rule 7 both say content: it is kept once, at rule 5.
		let mode_and_hunk =
			ChangeKind::Modified { hunks: vec![hunk(11, 1)], mode_changed: true };
		let alone = present(vec![entry(FILE, mode_and_hunk.clone())]);
		assert_eq!(open_touch(&scope(lines()), &alone), touched(&[TouchReason::Content]));
		assert_eq!(
			open_touch(&scope(lines()), &with(mode_and_hunk.clone())),
			touched(&[TouchReason::Content, TouchReason::Dependency])
		);
		// Rules 5 and 6 on a whole-file scope: content once.
		assert_eq!(
			open_touch(&scope(ScopeLines::WholeFile), &with(mode_and_hunk)),
			touched(&[TouchReason::Content, TouchReason::Dependency])
		);
		// Rule 8 alone.
		let only_manifest = complete(vec![manifest.clone()], &["src/Cargo.toml"], &[(FILE, true)]);
		assert_eq!(open_touch(&scope(lines()), &only_manifest), touched(&[TouchReason::Dependency]));
	}

	#[test]
	fn an_unknown_target_is_touched_whatever_change_set_is_supplied() {
		let unknown = FindingScope { target_known: false, ..scope(lines()) };
		assert_unknown_whatever_change_set(&unknown);
	}

	#[test]
	fn an_unknown_revision_is_touched_whatever_change_set_is_supplied() {
		let unknown = FindingScope { revision_known: false, ..scope(lines()) };
		assert_unknown_whatever_change_set(&unknown);
		let unrecorded =
			FindingScope { revision: Recorded::Unknown, revision_known: false, ..scope(lines()) };
		assert_unknown_whatever_change_set(&unrecorded);
	}

	/// Rule 1 precedes rules 2 and 3: no change set, an incomplete one, one from
	/// another revision or to another head, or an empty one.
	fn assert_unknown_whatever_change_set(scope: &FindingScope) {
		let empty = present(Vec::new());
		let change_sets = [
			None,
			Some(ChangeSet { files: ChangeFiles::Incomplete, ..empty.clone() }),
			Some(ChangeSet { from: revision('d'), ..empty.clone() }),
			Some(ChangeSet { to: revision('d'), ..empty.clone() }),
			Some(empty),
		];
		for state in every_state() {
			if state == FindingState::Obsolete {
				continue;
			}
			for change_set in &change_sets {
				assert_eq!(
					touch(scope, &state, change_set.as_ref(), &head()),
					touched(&[TouchReason::Unknown]),
					"{state:?} {change_set:?}"
				);
			}
		}
	}

	// --- Reads that need no fold (S4 R5) ---

	fn record_in(state: FindingState) -> Finding {
		Finding { state: Recorded::Known(state), ..finding("F-1") }
	}

	const FRESH: FoldView<'static> =
		FoldView { carried: false, chain_origin: None, predecessor: None };

	fn content() -> Touch {
		Touch::Touched(vec![TouchReason::Content])
	}

	#[test]
	fn obsolete_reads_exempt_never_current() {
		let record = record_in(FindingState::Obsolete);
		let verified = FindingState::VerifiedResolved;
		for view in [FRESH, FoldView {
			carried:      true,
			chain_origin: Some(&verified),
			predecessor:  Some(&verified),
		}] {
			for touch in [Touch::Untouched, content()] {
				assert_eq!(applicability(&record, &view, &touch), Applicability::Exempt);
			}
		}
	}

	#[test]
	fn an_untouched_finding_keeps_its_state_reason_and_publication() {
		// Through the read: untouched, every state but `Obsolete` holds as
		// recorded.
		for state in every_state() {
			if state == FindingState::Obsolete {
				continue;
			}
			assert_eq!(
				applicability(&record_in(state.clone()), &FRESH, &Touch::Untouched),
				Applicability::Current,
				"{state:?}"
			);
		}
		// Through a fold: a reviewed finding rejected with a reason, left
		// untouched by a head change from `b` to `c` in another file.
		let reviewed = Recorded::Known(FindingPublication::Reviewed);
		let rejected = FindingState::RejectedWithReason { reason: reason("not a bug") };
		let events = [
			S0.opened(),
			S0.recorded(Finding { publication: reviewed.clone(), ..finding("F-1") }),
			S0.moved("F-1", OPEN, rejected.clone()),
			S0.closed(),
		];
		let fold = folded(&events);
		let read = view_of(&fold, "F-1");
		let scope = FindingScope::new(read.record, read.session, resolves_all);
		let elsewhere = present(vec![modified("src/other.rs", &[hunk(1, 1)])]);
		let untouched =
			touch(&scope, &rejected, Some(&elsewhere), &head()).expect("measured from b to c");
		assert_eq!(untouched, Touch::Untouched);
		assert_eq!(applicability(read.record, &read.view, &untouched), Applicability::Current);
		// The state with its reason, and the publication, are the recorded ones.
		assert_eq!(read.record.state, Recorded::Known(rejected));
		assert_eq!(read.record.publication, reviewed);
	}

	#[test]
	fn a_touched_disposition_reads_as_needs_revalidation() {
		let decided = [
			FindingState::Open,
			FindingState::Fixed,
			FindingState::RejectedWithReason { reason: reason("not a bug") },
			FindingState::Waived,
		];
		let open = FindingState::Open;
		for state in decided {
			let record = record_in(state.clone());
			for touch in [content(), Touch::Touched(vec![TouchReason::Unknown])] {
				assert_eq!(
					applicability(&record, &FRESH, &touch),
					Applicability::NeedsRevalidation,
					"{state:?}"
				);
			}
			// A carried copy a human has decided reads by the same list.
			if state != FindingState::Open {
				let view =
					FoldView { carried: true, chain_origin: Some(&open), predecessor: None };
				assert_eq!(applicability(&record, &view, &content()), Applicability::NeedsRevalidation);
				assert_eq!(applicability(&record, &view, &Touch::Untouched), Applicability::Current);
			}
		}
	}

	#[test]
	fn a_touched_verified_finding_reads_as_needs_reverification() {
		let record = record_in(FindingState::VerifiedResolved);
		assert_eq!(applicability(&record, &FRESH, &content()), Applicability::NeedsReverification);
		assert_eq!(applicability(&record, &FRESH, &Touch::Untouched), Applicability::Current);
	}

	#[test]
	fn an_undecided_carried_copy_reads_needs_revalidation_at_its_own_candidate() {
		let record = record_in(FindingState::Open);
		for origin in [
			FindingState::Open,
			FindingState::Fixed,
			FindingState::RejectedWithReason { reason: reason("not a bug") },
			FindingState::Waived,
		] {
			let view =
				FoldView { carried: true, chain_origin: Some(&origin), predecessor: None };
			// Against its own candidate the change set is empty: untouched.
			assert_eq!(
				applicability(&record, &view, &Touch::Untouched),
				Applicability::NeedsRevalidation,
				"{origin:?}"
			);
		}
	}

	#[test]
	fn an_undecided_carried_copy_of_a_verified_finding_reads_needs_reverification() {
		let record = record_in(FindingState::Open);
		let verified = FindingState::VerifiedResolved;
		let view = FoldView {
			carried:      true,
			chain_origin: Some(&verified),
			predecessor:  Some(&verified),
		};
		for touch in [Touch::Untouched, content()] {
			assert_eq!(applicability(&record, &view, &touch), Applicability::NeedsReverification);
		}
	}

	#[test]
	fn a_regression_read_outranks_current_and_needs_revalidation() {
		let record = record_in(FindingState::Open);
		for resolved in [FindingState::Fixed, FindingState::VerifiedResolved] {
			let view =
				FoldView { carried: false, chain_origin: None, predecessor: Some(&resolved) };
			for touch in [Touch::Untouched, content()] {
				assert_eq!(
					applicability(&record, &view, &touch),
					Applicability::Regression,
					"{resolved:?}"
				);
			}
		}
		for unresolved in [
			FindingState::Open,
			FindingState::RejectedWithReason { reason: reason("not a bug") },
			FindingState::Waived,
			FindingState::Obsolete,
		] {
			let view =
				FoldView { carried: false, chain_origin: None, predecessor: Some(&unresolved) };
			assert_eq!(applicability(&record, &view, &Touch::Untouched), Applicability::Current);
			assert_eq!(applicability(&record, &view, &content()), Applicability::NeedsRevalidation);
		}
		// Only an `Open` record reads as a regression.
		let fixed = FindingState::Fixed;
		let view = FoldView { carried: false, chain_origin: None, predecessor: Some(&fixed) };
		assert_eq!(
			applicability(&record_in(FindingState::Waived), &view, &Touch::Untouched),
			Applicability::Current
		);
	}

	#[test]
	fn a_carried_copy_never_reads_as_regression() {
		let record = record_in(FindingState::Open);
		let fixed = FindingState::Fixed;
		let view =
			FoldView { carried: true, chain_origin: Some(&fixed), predecessor: Some(&fixed) };
		for touch in [Touch::Untouched, content()] {
			assert_eq!(applicability(&record, &view, &touch), Applicability::NeedsRevalidation);
		}
	}

	// --- Reads through a fold (S4 R5): `fold_views` and `governing_record` ---

	const S3: At = At("S-3", 'a', 'e');
	const REVIEWED: FileCoverageStatus = FileCoverageStatus::Reviewed;
	const OPEN: FindingState = FindingState::Open;

	/// `finding(id)` raised fresh in the session `at`: its target is the
	/// session's, its file, category and anchor are those of `finding`.
	fn raised(id: &str, at: At) -> Finding {
		Finding { target: Recorded::Known(TargetRef::from(target(at.1, at.2))), ..finding(id) }
	}

	/// A carried copy of `of`: the same record under a new id, `Open`.
	fn copy(id: &str, of: &Finding) -> Finding {
		Finding { id: FindingId::from(id), state: Recorded::Known(OPEN), ..of.clone() }
	}

	fn folded(events: &[ReviewEvent]) -> ReviewFold {
		fold(events).expect("the fold accepts the events")
	}

	fn with(mut events: Vec<ReviewEvent>, more: &[ReviewEvent]) -> Vec<ReviewEvent> {
		events.extend_from_slice(more);
		events
	}

	fn view_of<'a>(fold: &'a ReviewFold, id: &str) -> RecordView<'a> {
		let views = fold_views(fold);
		views
			.into_iter()
			.find(|read| read.record.id == id)
			.expect("the record has a view")
	}

	fn reads(fold: &ReviewFold, id: &str, touch: &Touch) -> Applicability {
		let read = view_of(fold, id);
		applicability(read.record, &read.view, touch)
	}

	fn governing(fold: &ReviewFold, record: &Finding, base: char, head: char) -> Option<FindingId> {
		governing_record(fold, record, &revision(base), &revision(head)).map(|held| held.id.clone())
	}

	#[allow(clippy::unnecessary_wraps, reason = "compared with the Option that governing returns")]
	fn id(text: &str) -> Option<FindingId> {
		Some(FindingId::from(text))
	}

	/// `F-1` raised at `b` and fixed, in a closed session.
	fn fixed_history() -> Vec<ReviewEvent> {
		vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.moved("F-1", OPEN, FindingState::Fixed),
			S0.closed(),
		]
	}

	/// `F-1` raised at `b`, carried to `c` as `F-2` and verified there by a
	/// complete re-review (R6 case 3).
	fn verified_history() -> Vec<ReviewEvent> {
		vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.closed(),
			S1.opened(),
			S1.covered(FILE, REVIEWED),
			S1.recorded(copy("F-2", &finding("F-1"))),
			S1.moved("F-2", OPEN, FindingState::VerifiedResolved),
			S1.closed(),
		]
	}

	#[test]
	fn the_governing_record_is_chosen_by_candidate_then_journal_order_within_the_base() {
		let again = At("S-1b", 'a', 'c');
		let rebased = At("S-9", 'f', 'c');
		let events = vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S1.opened(),
			again.opened(),
			// Two sessions at `c`: `G-2` is recorded first, in the session opened
			// later; `G-1` is the last in journal order, and is fixed.
			again.recorded(raised("G-2", again)),
			S1.recorded(raised("G-1", S1)),
			S1.moved("G-1", OPEN, FindingState::Fixed),
			S2.opened(),
			S2.recorded(raised("H-1", S2)),
			rebased.opened(),
			rebased.recorded(raised("X-1", rebased)),
		];
		let fold = folded(&events);
		let probe = finding("F-1");
		// At `c`: the last record in journal order of the sessions at `c`, though
		// `H-1` at `d` is later in journal order.
		assert_eq!(governing(&fold, &probe, 'a', 'c'), id("G-1"));
		assert_eq!(governing(&fold, &probe, 'a', 'b'), id("F-1"));
		// No session at `e`: the latest record of the base. Another base never
		// governs, though `X-1` is the latest record of all.
		assert_eq!(governing(&fold, &probe, 'a', 'e'), id("H-1"));
		assert_eq!(governing(&fold, &probe, 'f', 'c'), id("X-1"));
		assert_eq!(governing(&fold, &probe, 'b', 'c'), None);
		// Raised again at `c`, the finding reads its predecessor through that
		// choice: `G-1` was fixed, so a regression (`G-2` is still open).
		let later = At("S-1c", 'a', 'c');
		let fold = folded(&with(events, &[later.opened(), later.recorded(raised("K-1", later))]));
		assert_eq!(view_of(&fold, "K-1").view.predecessor, Some(&FindingState::Fixed));
		assert_eq!(reads(&fold, "K-1", &Touch::Untouched), Applicability::Regression);
	}

	#[test]
	fn fingerprint_matching_uses_file_category_and_anchor_only() {
		// Everything but file, category and anchor differs: the same finding.
		let mut same = raised("R-same", S1);
		same.details.title = Str::new("Another title");
		same.details.body = Str::new("Another body.");
		same.details.priority = FindingPriority::P3;
		same.details.line_start = 40;
		same.details.line_end = 41;
		same.source = Recorded::Unknown;
		let mut file = raised("R-file", S1);
		file.details.file_path = Str::new("src/main.rs");
		let category =
			Finding { category: Recorded::Known(FindingCategory::Nit), ..raised("R-category", S1) };
		let anchor = Finding { anchor: Some(Str::new("while i < len {")), ..raised("R-anchor", S1) };
		let others = [file, category, anchor];
		let mut events = with(fixed_history(), &[S1.opened(), S1.recorded(same.clone())]);
		events.extend(others.iter().cloned().map(|record| S1.recorded(record)));
		let fold = folded(&events);

		assert_eq!(governing(&fold, &same, 'a', 'b'), id("F-1"));
		assert_eq!(view_of(&fold, "R-same").view.predecessor, Some(&FindingState::Fixed));
		assert_eq!(reads(&fold, "R-same", &Touch::Untouched), Applicability::Regression);
		// Another file, category or anchor: another finding, which governs its
		// own fingerprint and has no predecessor.
		for other in &others {
			let name = other.id.as_str();
			assert_eq!(governing(&fold, other, 'a', 'b'), Some(other.id.clone()), "{name}");
			assert_eq!(view_of(&fold, name).view.predecessor, None, "{name}");
			assert_eq!(reads(&fold, name, &Touch::Untouched), Applicability::Current, "{name}");
		}
	}

	#[test]
	fn a_finding_without_an_anchor_governs_only_itself() {
		for anchor in [None, Some(Str::new("")), Some(Str::new(" \t "))] {
			let first = Finding { anchor: anchor.clone(), ..finding("F-1") };
			let again = Finding { anchor: anchor.clone(), ..raised("F-2", S1) };
			let events = [
				S0.opened(),
				S0.recorded(first.clone()),
				S0.moved("F-1", OPEN, FindingState::Fixed),
				S0.closed(),
				S1.opened(),
				S1.recorded(again.clone()),
			];
			let fold = folded(&events);
			// Raised again after a fix, it is not matched: no predecessor, no
			// regression.
			assert_eq!(view_of(&fold, "F-2").view.predecessor, None, "{anchor:?}");
			assert_eq!(reads(&fold, "F-2", &Touch::Untouched), Applicability::Current, "{anchor:?}");
			// Each governs itself at any head, and nothing else.
			assert_eq!(governing(&fold, &again, 'a', 'b'), id("F-2"), "{anchor:?}");
			assert_eq!(governing(&fold, &first, 'a', 'c'), id("F-1"), "{anchor:?}");
			assert_eq!(governing(&fold, &finding("F-9"), 'a', 'b'), None, "{anchor:?}");
		}
		// The same history with an anchor on both is a regression.
		let events = with(fixed_history(), &[S1.opened(), S1.recorded(raised("F-2", S1))]);
		assert_eq!(reads(&folded(&events), "F-2", &Touch::Untouched), Applicability::Regression);
	}

	#[test]
	fn a_finding_with_an_unknown_category_governs_only_itself_and_blocks_verified() {
		let unknown = |record: Finding| Finding { category: Recorded::Unknown, ..record };
		let events = [
			S0.opened(),
			S0.recorded(unknown(finding("F-1"))),
			S0.moved("F-1", OPEN, FindingState::Fixed),
			S0.closed(),
			S1.opened(),
			S1.recorded(unknown(raised("F-2", S1))),
		];
		let fold = folded(&events);
		assert_eq!(view_of(&fold, "F-2").view.predecessor, None);
		assert_eq!(reads(&fold, "F-2", &Touch::Untouched), Applicability::Current);
		assert_eq!(governing(&fold, &unknown(finding("F-1")), 'a', 'c'), id("F-1"));
		// An unknown category is never matched, not even by a known one.
		assert_eq!(governing(&fold, &finding("F-9"), 'a', 'c'), None);

		// For guard V an unknown category is every category: a live finding of
		// the file with one keeps the carried copy from `VerifiedResolved`.
		let verify = |other: Finding| {
			vec![
				S0.opened(),
				S0.recorded(finding("F-1")),
				S0.closed(),
				S1.opened(),
				S1.covered(FILE, REVIEWED),
				S1.recorded(copy("F-2", &finding("F-1"))),
				S1.recorded(other),
				S1.moved("F-2", OPEN, FindingState::VerifiedResolved),
			]
		};
		let blocker = Finding { anchor: Some(Str::new("other")), ..unknown(raised("U-1", S1)) };
		let refused = crate::fold(&verify(blocker)).expect_err("guard V refuses");
		assert_eq!(refused, FoldError::GuardRefused(Guard::Verified));
		let nit = Finding { category: Recorded::Known(FindingCategory::Nit), ..raised("U-1", S1) };
		let fold = folded(&verify(nit));
		assert_eq!(governing(&fold, &finding("F-1"), 'a', 'c'), id("F-2"));
		assert_eq!(reads(&fold, "F-2", &Touch::Untouched), Applicability::Current);
		assert_eq!(reads(&fold, "F-2", &content()), Applicability::NeedsReverification);
	}

	#[test]
	fn case_1_needs_the_full_fingerprint() {
		let prefix = with(fixed_history(), &[
			S1.opened(),
			S1.covered(FILE, REVIEWED),
			S1.recorded(copy("F-2", &finding("F-1"))),
		]);
		// The same file and category with another anchor is not `F-1` raised
		// again: no predecessor and no regression.
		let elsewhere = Finding { anchor: Some(Str::new("while i < len {")), ..raised("R-1", S1) };
		let fold = folded(&with(prefix.clone(), &[S1.recorded(elsewhere.clone())]));
		assert_eq!(view_of(&fold, "R-1").view.predecessor, None);
		assert_eq!(reads(&fold, "R-1", &Touch::Untouched), Applicability::Current);
		// Guard V needs only file and category, so the same record blocks the
		// carried copy from `VerifiedResolved`.
		let verify = S1.moved("F-2", OPEN, FindingState::VerifiedResolved);
		let refused = crate::fold(&with(prefix.clone(), &[S1.recorded(elsewhere), verify.clone()]));
		assert_eq!(refused, Err(FoldError::GuardRefused(Guard::Verified)));
		folded(&with(prefix.clone(), &[verify]));
		// The full fingerprint is `F-1` raised again: a regression of the fix.
		let fold = folded(&with(prefix, &[S1.recorded(raised("R-2", S1))]));
		assert_eq!(view_of(&fold, "R-2").view.predecessor, Some(&FindingState::Fixed));
		assert_eq!(reads(&fold, "R-2", &Touch::Untouched), Applicability::Regression);
	}

	#[test]
	fn an_untouched_verified_finding_raised_again_reads_as_regression() {
		let events = with(verified_history(), &[S2.opened(), S2.recorded(raised("F-3", S2))]);
		let fold = folded(&events);
		// No session at `d` held the finding before: the verified copy governs.
		assert_eq!(governing(&fold, &finding("F-1"), 'a', 'c'), id("F-2"));
		// Untouched, the verified record reads as current ...
		assert_eq!(reads(&fold, "F-2", &Touch::Untouched), Applicability::Current);
		// ... and raised again at `d` it is a regression, touched or not.
		assert_eq!(view_of(&fold, "F-3").view.predecessor, Some(&FindingState::VerifiedResolved));
		for touch in [Touch::Untouched, content()] {
			assert_eq!(reads(&fold, "F-3", &touch), Applicability::Regression, "{touch:?}");
		}
	}

	#[test]
	fn a_finding_raised_again_after_a_carry_keeps_the_regression_read() {
		let events = with(fixed_history(), &[
			// Carried twice and never decided (R6 case 4).
			S1.opened(),
			S1.recorded(copy("F-2", &finding("F-1"))),
			S1.closed(),
			S2.opened(),
			S2.recorded(copy("F-3", &finding("F-1"))),
			S2.closed(),
			S3.opened(),
			S3.recorded(raised("F-4", S3)),
		]);
		let fold = folded(&events);
		// Before `e` the undecided copy `F-3` governs; its chain of carried
		// copies resolves to the fixed `F-1`.
		assert_eq!(governing(&fold, &finding("F-1"), 'a', 'd'), id("F-3"));
		assert_eq!(governing(&fold, &finding("F-1"), 'a', 'e'), id("F-4"));
		assert_eq!(view_of(&fold, "F-3").view.chain_origin, Some(&FindingState::Fixed));
		assert_eq!(view_of(&fold, "F-4").view.predecessor, Some(&FindingState::Fixed));
		for touch in [Touch::Untouched, content()] {
			assert_eq!(reads(&fold, "F-4", &touch), Applicability::Regression, "{touch:?}");
		}
	}

	#[test]
	fn a_second_carry_keeps_the_needs_reverification_read() {
		let events = with(verified_history(), &[
			S2.opened(),
			S2.recorded(copy("F-3", &finding("F-1"))),
			S2.closed(),
			S3.opened(),
			S3.recorded(copy("F-4", &finding("F-1"))),
		]);
		let fold = folded(&events);
		// `F-3` is carried from the verified `F-2`; `F-4` from the undecided
		// `F-3`, whose chain resolves to `F-2`.
		for name in ["F-3", "F-4"] {
			let read = view_of(&fold, name);
			assert!(read.view.carried, "{name}");
			assert_eq!(read.view.chain_origin, Some(&FindingState::VerifiedResolved), "{name}");
			for touch in [Touch::Untouched, content()] {
				assert_eq!(
					reads(&fold, name, &touch),
					Applicability::NeedsReverification,
					"{name} {touch:?}"
				);
			}
		}
	}

	#[test]
	fn a_chain_link_is_read_at_the_moment_of_the_record_that_follows_it() {
		// `F-2` is carried from `F-1` and left open; `F-3` is carried from
		// `F-2`. Then `F-2` is verified, in its still-open session. `F-4`,
		// recorded last, is carried from `F-3`: its chain reaches `F-2` and reads
		// it as folded by then (R5 "Predecessor"), not as `F-3` saw it.
		let events = [
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.closed(),
			S1.opened(),
			S1.covered(FILE, REVIEWED),
			S1.recorded(copy("F-2", &finding("F-1"))),
			S2.opened(),
			S2.recorded(copy("F-3", &finding("F-1"))),
			S1.moved("F-2", OPEN, FindingState::VerifiedResolved),
			S3.opened(),
			S3.recorded(copy("F-4", &finding("F-1"))),
		];
		let fold = folded(&events);
		// `F-3` was recorded while `F-2` was still open.
		assert_eq!(view_of(&fold, "F-3").view.chain_origin, Some(&OPEN));
		// `F-4` was recorded after `F-2` was verified.
		assert_eq!(view_of(&fold, "F-4").view.chain_origin, Some(&FindingState::VerifiedResolved));
		for touch in [Touch::Untouched, content()] {
			assert_eq!(reads(&fold, "F-4", &touch), Applicability::NeedsReverification, "{touch:?}");
		}
	}

	#[test]
	fn a_predecessor_state_is_the_one_folded_when_the_record_was_recorded() {
		// `F-1` is fixed after `R-1` raised it again at `c`: `R-1` saw it open
		// (R5 "Predecessor"), so it is no regression.
		let events = [
			S0.opened(),
			S0.recorded(finding("F-1")),
			S1.opened(),
			S1.recorded(raised("R-1", S1)),
			S0.moved("F-1", OPEN, FindingState::Fixed),
			S2.opened(),
			S2.recorded(copy("F-2", &finding("F-1"))),
		];
		let fold = folded(&events);
		assert_eq!(view_of(&fold, "R-1").view.predecessor, Some(&OPEN));
		assert_eq!(reads(&fold, "R-1", &Touch::Untouched), Applicability::Current);
		// A copy recorded after the fix sees it fixed.
		assert_eq!(view_of(&fold, "F-2").view.chain_origin, Some(&FindingState::Fixed));
	}

	#[test]
	fn a_head_change_changes_no_publication_value_of_a_touched_finding() {
		let reviewed = Recorded::Known(FindingPublication::Reviewed);
		let first = Finding { publication: reviewed.clone(), ..finding("F-1") };
		let events = [
			S0.opened(),
			S0.recorded(first.clone()),
			S0.closed(),
			S1.opened(),
			S1.recorded(copy("F-2", &first)),
		];
		let fold = folded(&events);
		// The head moves from `b` to `c` and the change touches `F-1`'s lines.
		let at_b = view_of(&fold, "F-1").session;
		let scope = FindingScope::new(&first, at_b, resolves_all);
		let change_set = present(vec![modified(FILE, &[hunk(11, 1)])]);
		let moved = touch(&scope, &OPEN, Some(&change_set), &head()).expect("measured from b to c");
		assert_eq!(moved, Touch::Touched(vec![TouchReason::Content]));
		assert_eq!(reads(&fold, "F-1", &moved), Applicability::NeedsRevalidation);
		// The copy at `c` is undecided; it and `F-1` keep the reviewed value.
		assert!(view_of(&fold, "F-2").view.carried);
		assert_eq!(reads(&fold, "F-2", &Touch::Untouched), Applicability::NeedsRevalidation);
		let views = fold_views(&fold);
		assert_eq!(views.len(), 2);
		for read in views {
			assert_eq!(read.record.publication, reviewed, "{}", read.record.id.as_str());
		}
		// No S3 event changes a publication value, so the check above cannot be
		// made to fail by a head change. What can fail is the fold: it refuses a
		// carried copy whose publication is not its predecessor's.
		let local =
			Finding { publication: Recorded::Known(FindingPublication::Local), ..copy("F-3", &first) };
		let mut other = events.to_vec();
		other.push(S1.recorded(local));
		assert_eq!(crate::fold(&other).err(), Some(FoldError::PublicationMismatch));
	}
}
