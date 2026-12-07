//! The typed three-way merge of an isolated worktree (ADR 0073 D6, slice S4).
//!
//! Entries compare by kind and payload: a file by mode and hash, a symlink by
//! target, a directory by existence. Only leaf directories are recorded, so a
//! path is a directory when its manifest records it or holds any entry beneath
//! it (D5). For each path the child changed, the checks run in D6's order: a
//! link the child writes is classified with D3 against the merge target, then
//! resolved on disk in the parent, and its target must be in normal form; a
//! kind change is a conflict and never a delete; only then does the three-way
//! compare apply.
//!
//! A base directory the child removed is removed only when the base manifest
//! records it and it is empty in the parent. A directory that merely became
//! empty because the merge deleted its files stays.
//!
//! The result is a [MergePlan] in apply order and one conflict per path that
//! cannot merge. Any conflict blocks the whole apply (D8).

use std::{
	collections::{BTreeMap, BTreeSet},
	fs, io,
	path::{Path, PathBuf},
};

use omp_core::{Hash32, Str, sf};
use omp_proto::env::v1 as pb;

use super::{
	Manifest, Slot, delete_detail, is_manifest_path, lstat_slot, selected, slot_error,
	view::{self, MAX_LINK_CHAIN, Omission, WalkedLink},
	workspace_conflict,
};

/// The detail of a child link whose target is not in normal form (D6, O5).
pub(super) const UNVERBATIM: &str = "unverbatim";

/// One kind-typed step of a merge plan (ADR 0073 D6).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeOperation {
	/// Writes a regular file, creating it or replacing the parent's file.
	WriteFile {
		/// Workspace-relative path.
		path: Str,
		/// Permission bits, masked to `0o7777`.
		mode: u32,
		/// Hash of the content blob.
		hash: Hash32,
	},
	/// Deletes a regular file the child removed.
	DeleteFile {
		/// Workspace-relative path.
		path: Str,
	},
	/// Makes a directory the child created, with the default mode (D5).
	CreateDirectory {
		/// Workspace-relative path.
		path: Str,
	},
	/// Removes, with `rmdir`, a directory the base recorded and the child
	/// removed.
	RemoveDirectory {
		/// Workspace-relative path.
		path: Str,
	},
	/// Makes a symbolic link with the raw target the child wrote.
	CreateLink {
		/// Workspace-relative path.
		path:   Str,
		/// Raw link target, in normal form.
		target: Vec<u8>,
	},
	/// Removes a symbolic link the child removed or re-pointed.
	RemoveLink {
		/// Workspace-relative path.
		path: Str,
	},
}

impl MergeOperation {
	/// The workspace-relative path the operation changes.
	pub const fn path(&self) -> &Str {
		match self {
			Self::WriteFile { path, .. }
			| Self::DeleteFile { path }
			| Self::CreateDirectory { path }
			| Self::RemoveDirectory { path }
			| Self::CreateLink { path, .. }
			| Self::RemoveLink { path } => path,
		}
	}

	/// Whether the operation removes an entry rather than writing one.
	pub const fn is_removal(&self) -> bool {
		matches!(
			self,
			Self::DeleteFile { .. } | Self::RemoveDirectory { .. } | Self::RemoveLink { .. }
		)
	}
}

/// The kind-typed operations of one merge, in the order D6 applies them.
///
/// Removals come first, children before parents: links and files, then
/// directories, deepest first. Creations follow, parents before children:
/// directories, then files, then links. A re-pointed link is a removal and a
/// creation at the same path.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MergePlan {
	operations: Vec<MergeOperation>,
}

impl MergePlan {
	/// The operations in apply order.
	pub const fn operations(&self) -> &[MergeOperation] {
		self.operations.as_slice()
	}
}

/// The roots a merge reads with `lstat`. It writes to neither.
#[derive(Clone, Copy)]
pub(super) struct Roots<'a> {
	/// The parent workspace root.
	pub(super) parent: &'a Path,
	/// The child view root.
	pub(super) child:  &'a Path,
}

/// The plan of one typed merge and the paths that cannot merge.
pub(super) struct TypedMerge {
	/// The operations for the paths that merge.
	pub(super) plan:      MergePlan,
	/// One conflict per path that cannot merge, in path order.
	pub(super) conflicts: Vec<pb::WorkspaceConflict>,
}

/// Merges the child's changes against the base into the parent, by kind (ADR
/// 0073 D6). It reads the parent and child roots with `lstat` and writes
/// nothing.
pub(super) fn merge_by_kind<'a>(
	base: &'a Manifest,
	parent: &'a Manifest,
	child: &'a Manifest,
	roots: Roots<'a>,
) -> TypedMerge {
	let mut merge = Merge {
		before: Kinds::new(base),
		after: Kinds::new(child),
		current: Kinds::new(parent),
		refused: classify_links(base, parent, child),
		roots,
		planner: Planner::default(),
		conflicts: Vec::new(),
	};
	let paths = merge
		.before
		.paths()
		.chain(merge.after.paths())
		.collect::<BTreeSet<_>>();
	for path in paths {
		merge.path(path);
	}
	TypedMerge { plan: merge.planner.finish(), conflicts: merge.conflicts }
}

/// What a manifest holds at one path, for the kind compare (D5, D6).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Node<'a> {
	File { mode: u32, hash: &'a [u8; 32] },
	Directory,
	Link(&'a [u8]),
}

impl Node<'_> {
	const fn kind(self) -> &'static str {
		match self {
			Self::File { .. } => "file",
			Self::Directory => "directory",
			Self::Link(_) => "symlink",
		}
	}
}

/// One manifest read by path and kind. Only leaf directories are recorded, so
/// every proper ancestor of a recorded path is a directory too (D5).
struct Kinds<'a> {
	manifest: &'a Manifest,
	/// Every proper ancestor of a recorded path.
	holders:  BTreeSet<&'a str>,
}

impl<'a> Kinds<'a> {
	fn new(manifest: &'a Manifest) -> Self {
		let mut holders = BTreeSet::new();
		for path in recorded(manifest) {
			for (at, _) in path.match_indices('/') {
				holders.insert(&path[..at]);
			}
		}
		Self { manifest, holders }
	}

	fn node(&self, path: &str) -> Option<Node<'a>> {
		if let Some(entry) = self.manifest.entries.get(path) {
			return Some(Node::File { mode: entry.mode, hash: &entry.hash });
		}
		if let Some(target) = self.manifest.links.get(path) {
			return Some(Node::Link(target));
		}
		(self.manifest.directories.contains(path) || self.holders.contains(path))
			.then_some(Node::Directory)
	}

	/// Every path the manifest records or implies.
	fn paths(&self) -> impl Iterator<Item = &'a str> + '_ {
		recorded(self.manifest).chain(self.holders.iter().copied())
	}

	/// Whether the manifest records the path as a directory of its own.
	fn records_directory(&self, path: &str) -> bool {
		self.manifest.directories.contains(path)
	}

	/// Whether the manifest holds any entry beneath the path.
	fn holds_beneath(&self, path: &str) -> bool {
		self.holders.contains(path)
	}
}

/// Every path a manifest records, of every kind.
fn recorded(manifest: &Manifest) -> impl Iterator<Item = &str> {
	manifest
		.entries
		.keys()
		.chain(&manifest.directories)
		.chain(manifest.links.keys())
		.map(|path| path.as_str())
}

/// One typed merge while it walks the paths the child changed.
struct Merge<'a> {
	before:    Kinds<'a>,
	after:     Kinds<'a>,
	current:   Kinds<'a>,
	/// The links the child writes that D3 refuses against the merge target.
	refused:   BTreeMap<String, Omission>,
	roots:     Roots<'a>,
	planner:   Planner,
	conflicts: Vec<pb::WorkspaceConflict>,
}

impl<'a> Merge<'a> {
	/// Plans one path, or records why it cannot merge. A path the child holds
	/// as the base held it is not a change.
	fn path(&mut self, path: &'a str) {
		let old = self.before.node(path);
		let new = self.after.node(path);
		if old == new {
			return;
		}
		// A directory the base holds only as the parent of its files stays when the
		// child drops those files: D6 removes only a directory the base records.
		if new.is_none() && old == Some(Node::Directory) && !self.before.records_directory(path) {
			return;
		}
		if let Err(conflict) = self.plan(path, old, new) {
			self.conflicts.push(conflict);
		}
	}

	fn plan(
		&mut self,
		path: &str,
		old: Option<Node<'a>>,
		new: Option<Node<'a>>,
	) -> Result<(), pb::WorkspaceConflict> {
		if !is_manifest_path(Path::new(path)) {
			return Err(conflict(path, pb::ConflictReason::OutsideRoot, None));
		}
		if let Some(Node::Link(target)) = new {
			self.check_link(path, target)?;
		}
		if let (Some(old), Some(new)) = (old, new)
			&& old.kind() != new.kind()
		{
			return Err(conflict(
				path,
				pb::ConflictReason::PathChanged,
				Some(sf!(
					"the child changed a {} to a {}; a kind change never merges",
					old.kind(),
					new.kind()
				)),
			));
		}
		let now = self.current.node(path);
		if now != old && now != new {
			return Err(conflict(
				path,
				pb::ConflictReason::PathChanged,
				Some(sf!("parent and isolated workspace both changed relative to baseline")),
			));
		}
		if now == new {
			return Ok(());
		}
		match (old, new) {
			(_, Some(Node::File { mode, hash })) => {
				self.planner.push(MergeOperation::WriteFile {
					path: Str::from(path),
					mode,
					hash: Hash32::new(*hash),
				});
				Ok(())
			},
			(_, Some(Node::Directory)) => self.create_directory(path),
			(old, Some(Node::Link(target))) => self.create_link(path, old.is_some(), target),
			(Some(old), None) => self.remove(path, old),
			(None, None) => Ok(()),
		}
	}

	/// Checks a link the child writes, in D6's order: D3 against the merge
	/// target, then the physical check in the parent, then normal form.
	fn check_link(&self, path: &str, target: &[u8]) -> Result<(), pb::WorkspaceConflict> {
		if let Some(&reason) = self.refused.get(path) {
			return Err(link_conflict(path, reason));
		}
		match resolve_on_disk(self.roots.parent, path, target) {
			Ok(None) => {},
			Ok(Some(reason)) => return Err(link_conflict(path, reason)),
			Err(error) => return Err(slot_error(Str::from(path), &error)),
		}
		if !is_normal_form(target) {
			return Err(conflict(path, pb::ConflictReason::PathChanged, Some(sf!(UNVERBATIM))));
		}
		Ok(())
	}

	/// Makes a directory the child created. The parent root must hold nothing
	/// there; a directory already there is the same kind on both sides, so
	/// nothing is made (D8 create rule).
	fn create_directory(&mut self, path: &str) -> Result<(), pb::WorkspaceConflict> {
		match lstat_slot(self.roots.parent, Path::new(path)) {
			Ok(Slot::Absent) => {
				self
					.planner
					.push(MergeOperation::CreateDirectory { path: Str::from(path) });
				Ok(())
			},
			Ok(Slot::Dir) => Ok(()),
			Ok(slot) => Err(occupied(path, slot)),
			Err(error) => Err(slot_error(Str::from(path), &error)),
		}
	}

	/// Writes a link the child made or re-pointed. A new link needs a free
	/// slot in the parent root, and a re-pointed one needs the parent's link
	/// still there (D8 create rule).
	fn create_link(
		&mut self,
		path: &str,
		replaces: bool,
		target: &[u8],
	) -> Result<(), pb::WorkspaceConflict> {
		let expected = if replaces { Slot::Link } else { Slot::Absent };
		match lstat_slot(self.roots.parent, Path::new(path)) {
			Ok(slot) if slot == expected => {
				if replaces {
					self
						.planner
						.push(MergeOperation::RemoveLink { path: Str::from(path) });
				}
				self.planner.push(MergeOperation::CreateLink {
					path:   Str::from(path),
					target: target.to_vec(),
				});
				Ok(())
			},
			Ok(slot) => Err(occupied(path, slot)),
			Err(error) => Err(slot_error(Str::from(path), &error)),
		}
	}

	/// Removes a base entry the child removed. The removal needs the path
	/// confirmed absent in the child root (D8), so an entry the child's ignore
	/// rules hide is never removed.
	fn remove(&mut self, path: &str, old: Node<'a>) -> Result<(), pb::WorkspaceConflict> {
		match lstat_slot(self.roots.child, Path::new(path)) {
			Ok(Slot::Absent) => {},
			Ok(slot) => {
				let detail = match old {
					Node::File { .. } => delete_detail(slot),
					Node::Directory | Node::Link(_) => {
						sf!("the child root still holds an entry at the path, hidden from its snapshot")
					},
				};
				return Err(conflict(path, pb::ConflictReason::PathChanged, Some(detail)));
			},
			Err(error) => return Err(slot_error(Str::from(path), &error)),
		}
		match old {
			Node::File { .. } => {
				self
					.planner
					.push(MergeOperation::DeleteFile { path: Str::from(path) });
			},
			Node::Link(_) => {
				self
					.planner
					.push(MergeOperation::RemoveLink { path: Str::from(path) });
			},
			Node::Directory => return self.remove_directory(path),
		}
		Ok(())
	}

	/// Removes a base directory the child removed (D6). Only a directory the
	/// base manifest records is removed; one that only held entries stays. The
	/// parent must hold nothing in it, in its manifest and on disk, where
	/// ignored entries show too; otherwise the path is PathChanged, not a
	/// deletion.
	fn remove_directory(&mut self, path: &str) -> Result<(), pb::WorkspaceConflict> {
		if !self.before.records_directory(path) {
			return Ok(());
		}
		let filled = || {
			conflict(
				path,
				pb::ConflictReason::PathChanged,
				Some(sf!("the parent holds entries in a directory the child removed")),
			)
		};
		if self.current.holds_beneath(path) {
			return Err(filled());
		}
		match lstat_slot(self.roots.parent, Path::new(path)) {
			Ok(Slot::Dir) => {},
			Ok(slot) => return Err(occupied(path, slot)),
			Err(error) => return Err(slot_error(Str::from(path), &error)),
		}
		let empty = fs::read_dir(self.roots.parent.join(path))
			.map(|mut entries| entries.next().is_none())
			.map_err(|error| slot_error(Str::from(path), &error))?;
		if !empty {
			return Err(filled());
		}
		self
			.planner
			.push(MergeOperation::RemoveDirectory { path: Str::from(path) });
		Ok(())
	}
}

/// Plans a restore by kind (ADR 0073 D7): the operations that make the paths
/// `target` selects hold what it records, compared by kind and payload with
/// `current`, the workspace as captured just before. It reads `root` with
/// `lstat` and writes nothing. As in D6, only a directory that `current`
/// records itself is removed, and only when it is empty on disk; a directory
/// that only held entries stays. A link is planned only when its target does
/// not resolve on disk through a link and is in normal form.
pub(super) fn restore_by_kind<'a>(
	target: &'a Manifest,
	current: &'a Manifest,
	root: &'a Path,
) -> TypedMerge {
	let mut restore = Restore {
		want: Kinds::new(target),
		have: Kinds::new(current),
		root,
		planner: Planner::default(),
		conflicts: Vec::new(),
	};
	let paths = restore
		.want
		.paths()
		.chain(
			restore
				.have
				.paths()
				.filter(|path| selected(path, &target.prefixes)),
		)
		.collect::<BTreeSet<_>>();
	for path in paths {
		restore.path(path);
	}
	TypedMerge { plan: restore.planner.finish(), conflicts: restore.conflicts }
}

/// One restore by kind while it walks the selected paths.
struct Restore<'a> {
	/// What the restored snapshot records.
	want:      Kinds<'a>,
	/// What the workspace held when the restore began.
	have:      Kinds<'a>,
	root:      &'a Path,
	planner:   Planner,
	conflicts: Vec<pb::WorkspaceConflict>,
}

impl<'a> Restore<'a> {
	/// Plans one path, or records why it cannot be restored.
	fn path(&mut self, path: &'a str) {
		let want = self.want.node(path);
		let have = self.have.node(path);
		if want == have {
			return;
		}
		if let Err(conflict) = self.plan(path, have, want) {
			self.conflicts.push(conflict);
		}
	}

	fn plan(
		&mut self,
		path: &str,
		have: Option<Node<'a>>,
		want: Option<Node<'a>>,
	) -> Result<(), pb::WorkspaceConflict> {
		if !is_manifest_path(Path::new(path)) {
			return Err(conflict(path, pb::ConflictReason::OutsideRoot, None));
		}
		if have == Some(Node::Directory) && !self.have.records_directory(path) {
			// A directory that only holds entries stays, as in D6; its entries are
			// planned on their own paths.
			return if want.is_none() {
				Ok(())
			} else {
				Err(conflict(
					path,
					pb::ConflictReason::PathChanged,
					Some(sf!("a restore cannot change the kind of a directory that holds entries")),
				))
			};
		}
		if let Some(Node::Link(target)) = want {
			self.check_link(path, target)?;
		}
		let create = match have {
			Some(Node::File { .. }) => {
				if !matches!(want, Some(Node::File { .. })) {
					self
						.planner
						.push(MergeOperation::DeleteFile { path: Str::from(path) });
				}
				true
			},
			Some(Node::Link(_)) => {
				self
					.planner
					.push(MergeOperation::RemoveLink { path: Str::from(path) });
				true
			},
			Some(Node::Directory) => {
				self.remove_directory(path)?;
				true
			},
			None => self.free(path, want)?,
		};
		if create {
			match want {
				Some(Node::File { mode, hash }) => self.planner.push(MergeOperation::WriteFile {
					path: Str::from(path),
					mode,
					hash: Hash32::new(*hash),
				}),
				Some(Node::Directory) => self
					.planner
					.push(MergeOperation::CreateDirectory { path: Str::from(path) }),
				Some(Node::Link(target)) => self.planner.push(MergeOperation::CreateLink {
					path:   Str::from(path),
					target: target.to_vec(),
				}),
				None => {},
			}
		}
		Ok(())
	}

	/// A path `current` lacks may still hold an entry its snapshot skipped, such
	/// as an ignored one. A real directory there already serves a planned
	/// directory, and anything else is a conflict. Returns whether to create
	/// the entry.
	fn free(&self, path: &str, want: Option<Node<'a>>) -> Result<bool, pb::WorkspaceConflict> {
		match lstat_slot(self.root, Path::new(path)) {
			// A blocked path lies below an entry that the plan replaces with a
			// directory first; the apply re-checks its ancestors.
			Ok(Slot::Absent | Slot::Blocked) => Ok(true),
			Ok(Slot::Dir) if want == Some(Node::Directory) => Ok(false),
			Ok(Slot::File | Slot::Dir | Slot::Link) => Err(conflict(
				path,
				pb::ConflictReason::PathChanged,
				Some(sf!("the workspace holds an entry at the path that its manifest lacks")),
			)),
			Err(error) => Err(slot_error(Str::from(path), &error)),
		}
	}

	/// Removes a directory `current` records itself, when it is empty on disk.
	fn remove_directory(&mut self, path: &str) -> Result<(), pb::WorkspaceConflict> {
		match lstat_slot(self.root, Path::new(path)) {
			Ok(Slot::Dir) => {},
			Ok(Slot::Absent | Slot::File | Slot::Link | Slot::Blocked) => {
				return Err(conflict(
					path,
					pb::ConflictReason::PathChanged,
					Some(sf!("the workspace no longer holds the directory its manifest records")),
				));
			},
			Err(error) => return Err(slot_error(Str::from(path), &error)),
		}
		let empty = fs::read_dir(self.root.join(path))
			.map(|mut entries| entries.next().is_none())
			.map_err(|error| slot_error(Str::from(path), &error))?;
		if !empty {
			return Err(conflict(
				path,
				pb::ConflictReason::PathChanged,
				Some(sf!("the workspace holds entries in a directory its snapshot lacks")),
			));
		}
		self
			.planner
			.push(MergeOperation::RemoveDirectory { path: Str::from(path) });
		Ok(())
	}

	/// Checks a link the restore writes: resolved on disk in the workspace with
	/// `lstat` (D6, physical check), then in normal form (O5).
	fn check_link(&self, path: &str, target: &[u8]) -> Result<(), pb::WorkspaceConflict> {
		match resolve_on_disk(self.root, path, target) {
			Ok(None) => {},
			Ok(Some(reason)) => return Err(link_conflict(path, reason)),
			Err(error) => return Err(slot_error(Str::from(path), &error)),
		}
		if !is_normal_form(target) {
			return Err(conflict(path, pb::ConflictReason::PathChanged, Some(sf!(UNVERBATIM))));
		}
		Ok(())
	}
}

fn conflict(path: &str, reason: pb::ConflictReason, detail: Option<Str>) -> pb::WorkspaceConflict {
	workspace_conflict(Str::from(path), reason, detail)
}

/// The conflict for a child link that D3 refuses (D6): `unrepresentable` is
/// PathChanged, and every other reason is OutsideRoot.
fn link_conflict(path: &str, reason: Omission) -> pb::WorkspaceConflict {
	let code = match reason {
		Omission::Unrepresentable => pb::ConflictReason::PathChanged,
		Omission::Absolute | Omission::EscapesRoot | Omission::ViaSymlink => {
			pb::ConflictReason::OutsideRoot
		},
	};
	conflict(path, code, Some(sf!("{reason}")))
}

/// The conflict for a parent slot that holds another kind than the plan needs.
fn occupied(path: &str, slot: Slot) -> pb::WorkspaceConflict {
	let detail = match slot {
		Slot::Absent => sf!("the parent root no longer holds the path"),
		Slot::File => sf!("the parent root holds a file at the path"),
		Slot::Dir => sf!("the parent root holds a directory at the path"),
		Slot::Link => sf!("the parent root holds a symlink at the path"),
		Slot::Blocked => sf!("a write below a parent symlink or file"),
	};
	conflict(path, pb::ConflictReason::PathChanged, Some(detail))
}

/// Classifies with D3 every link the child writes, against the merge target:
/// the parent's links with the child's link changes laid over them (D6). The
/// parent's links include those the view omitted, so a child link through one
/// of them is refused too.
fn classify_links(
	base: &Manifest,
	parent: &Manifest,
	child: &Manifest,
) -> BTreeMap<String, Omission> {
	let mut links = parent
		.links
		.iter()
		.map(|(path, target)| (path.as_str(), target.as_slice()))
		.collect::<BTreeMap<_, _>>();
	let mut written = BTreeSet::new();
	for path in base.links.keys().chain(child.links.keys()) {
		let new = child.links.get(path);
		if base.links.get(path) == new {
			continue;
		}
		if let Some(target) = new {
			links.insert(path.as_str(), target.as_slice());
			written.insert(path.as_str());
		} else {
			links.remove(path.as_str());
		}
	}
	let walked = links
		.into_iter()
		.map(|(path, target)| WalkedLink {
			path:     path.to_owned(),
			target:   std::str::from_utf8(target).ok().map(str::to_owned),
			selected: written.contains(path),
		})
		.collect::<Vec<_>>();
	view::omitted(&walked)
		.into_iter()
		.map(|link| (link.path, link.reason))
		.collect()
}

/// Resolves a child link's target on disk in the parent, one component at a
/// time with `lstat` (D6, physical check). The parent manifest lacks ignored
/// paths, so this sees links the lexical check cannot, and names resolve as
/// the filesystem resolves them, so a case-folding volume folds them. A link
/// before the last component is `via-symlink`; a final-component link is
/// followed with `readlink`, and the link is `via-symlink` when that link's own
/// chain fails D3 or passes [MAX_LINK_CHAIN] links. A missing component ends
/// the check: nothing there can be followed.
fn resolve_on_disk(root: &Path, link: &str, target: &[u8]) -> io::Result<Option<Omission>> {
	let from = Path::new(link).parent().unwrap_or_else(|| Path::new(""));
	resolve(root, from, target, &mut Vec::new())
}

/// Resolves `target` from the directory `from`, relative to `root`, with
/// `chain` holding the links followed so far.
fn resolve(
	root: &Path,
	from: &Path,
	target: &[u8],
	chain: &mut Vec<PathBuf>,
) -> io::Result<Option<Omission>> {
	let Some(target) = std::str::from_utf8(target)
		.ok()
		.filter(|target| !target.is_empty() && !target.contains('\0'))
	else {
		return Ok(Some(Omission::Unrepresentable));
	};
	if target.starts_with('/') {
		return Ok(Some(Omission::Absolute));
	}
	let mut at = from.to_path_buf();
	let mut names = target.split('/').peekable();
	while let Some(name) = names.next() {
		match name {
			"" | "." => continue,
			".." => {
				if !at.pop() {
					return Ok(Some(Omission::EscapesRoot));
				}
				continue;
			},
			_ => at.push(name),
		}
		let kind = match fs::symlink_metadata(root.join(&at)) {
			Ok(metadata) => metadata.file_type(),
			Err(error)
				if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
			{
				return Ok(None);
			},
			Err(error) => return Err(error),
		};
		if kind.is_dir() {
			continue;
		}
		if !kind.is_symlink() {
			// A file: anything below it fails with ENOTDIR on use.
			return Ok(None);
		}
		if names.peek().is_some() {
			return Ok(Some(Omission::ViaSymlink));
		}
		if chain.contains(&at) {
			// A cycle: nothing in it can leave the root (D3).
			return Ok(None);
		}
		if chain.len() >= MAX_LINK_CHAIN {
			return Ok(Some(Omission::ViaSymlink));
		}
		let next = fs::read_link(root.join(&at))?
			.into_os_string()
			.into_encoded_bytes();
		let parent = at.parent().map(Path::to_path_buf).unwrap_or_default();
		chain.push(at);
		let outcome = resolve(root, &parent, &next, chain)?;
		chain.pop();
		return Ok(outcome.map(|_| Omission::ViaSymlink));
	}
	Ok(None)
}

/// Whether a link target is in normal form: every component a plain name, with
/// no `.`, `..` or empty component (D6). `CreateSymlink` rebuilds a target's
/// spelling from the path it resolves to, so a target that is not in normal
/// form may not be written back as the child spelled it (O5).
fn is_normal_form(target: &[u8]) -> bool {
	!target.is_empty()
		&& target
			.split(|&byte| byte == b'/')
			.all(|name| !name.is_empty() && name != b"." && name != b"..")
}

/// Collects the operations by phase, and orders them as D6 applies them.
#[derive(Default)]
struct Planner {
	/// Link and file removals.
	unlinks: Vec<MergeOperation>,
	rmdirs:  Vec<MergeOperation>,
	mkdirs:  Vec<MergeOperation>,
	writes:  Vec<MergeOperation>,
	links:   Vec<MergeOperation>,
}

impl Planner {
	fn push(&mut self, operation: MergeOperation) {
		let phase = match operation {
			MergeOperation::DeleteFile { .. } | MergeOperation::RemoveLink { .. } => &mut self.unlinks,
			MergeOperation::RemoveDirectory { .. } => &mut self.rmdirs,
			MergeOperation::CreateDirectory { .. } => &mut self.mkdirs,
			MergeOperation::WriteFile { .. } => &mut self.writes,
			MergeOperation::CreateLink { .. } => &mut self.links,
		};
		phase.push(operation);
	}

	/// Removals deepest first, links and files before directories; then
	/// creations parents first, directories before files before links. Paths
	/// arrive sorted, and a parent sorts before every path beneath it.
	fn finish(mut self) -> MergePlan {
		deepest_first(&mut self.unlinks);
		deepest_first(&mut self.rmdirs);
		let mut operations = self.unlinks;
		operations.append(&mut self.rmdirs);
		operations.append(&mut self.mkdirs);
		operations.append(&mut self.writes);
		operations.append(&mut self.links);
		MergePlan { operations }
	}
}

/// Sorts removals so that every path comes before its ancestors.
fn deepest_first(operations: &mut [MergeOperation]) {
	operations.sort_by(|left, right| {
		depth(right.path())
			.cmp(&depth(left.path()))
			.then_with(|| right.path().cmp(left.path()))
	});
}

fn depth(path: &str) -> usize {
	path.matches('/').count()
}

#[cfg(test)]
mod tests {
	use std::fs;

	use omp_core::{Hash32, Str};
	use omp_proto::env::v1 as pb;
	use tempfile::TempDir;

	use super::{
		super::{
			Manifest,
			manifest::{Entry, Kind, Tree},
		},
		MergeOperation, Roots, merge_by_kind,
	};

	fn file(path: &str, hash: u8) -> Entry {
		Entry { path: Str::from(path), kind: Kind::File { mode: 0o644, hash: [hash; 32] } }
	}

	fn directory(path: &str) -> Entry {
		Entry { path: Str::from(path), kind: Kind::Directory }
	}

	fn link(path: &str, target: &str) -> Entry {
		Entry { path: Str::from(path), kind: Kind::Symlink { target: target.as_bytes().to_vec() } }
	}

	fn manifest(entries: Vec<Entry>) -> Manifest {
		Manifest::from_tree(Tree { prefixes: Vec::new(), entries })
	}

	/// ADR 0073 D6: removals come first, children before parents, and creations
	/// come parents first. A base directory that held files and only became
	/// empty is not in the plan.
	#[test]
	fn plan_orders_removals_before_creations_and_keeps_emptied_directories() {
		let parent_root = TempDir::new().expect("parent root");
		let child_root = TempDir::new().expect("child root");
		fs::create_dir(parent_root.path().join("e")).expect("the parent holds the directory e");
		let base =
			manifest(vec![file("gone.txt", 1), file("d/old.txt", 2), directory("e"), link("l1", "x")]);
		let parent = base.clone();
		let child = manifest(vec![file("n/f.txt", 9), link("l2", "n/f.txt")]);

		let merged = merge_by_kind(&base, &parent, &child, Roots {
			parent: parent_root.path(),
			child:  child_root.path(),
		});

		assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
		assert_eq!(merged.plan.operations(), &[
			MergeOperation::DeleteFile { path: Str::from("d/old.txt") },
			MergeOperation::RemoveLink { path: Str::from("l1") },
			MergeOperation::DeleteFile { path: Str::from("gone.txt") },
			MergeOperation::RemoveDirectory { path: Str::from("e") },
			MergeOperation::CreateDirectory { path: Str::from("n") },
			MergeOperation::WriteFile {
				path: Str::from("n/f.txt"),
				mode: 0o644,
				hash: Hash32::new([9; 32]),
			},
			MergeOperation::CreateLink { path: Str::from("l2"), target: b"n/f.txt".to_vec() },
		]);
	}

	/// ADR 0073 D6: a kind change is a conflict, and the plan holds nothing for
	/// that path.
	#[test]
	fn a_kind_change_conflicts_and_plans_nothing() {
		let parent_root = TempDir::new().expect("parent root");
		let child_root = TempDir::new().expect("child root");
		let base = manifest(vec![file("x", 1)]);
		let parent = base.clone();
		let child = manifest(vec![link("x", "y")]);

		let merged = merge_by_kind(&base, &parent, &child, Roots {
			parent: parent_root.path(),
			child:  child_root.path(),
		});

		assert_eq!(merged.conflicts.len(), 1, "{:?}", merged.conflicts);
		assert_eq!(merged.conflicts[0].path, "x");
		assert_eq!(merged.conflicts[0].reason, pb::ConflictReason::PathChanged as i32);
		assert!(merged.plan.operations().is_empty(), "{:?}", merged.plan);
	}
}
