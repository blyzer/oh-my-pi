//! Applies a kind-typed plan through the document authority (ADR 0073 D6, D7,
//! O5). Regular files go through document transactions. Directories and links
//! go through the separate CreateDirectory, CreateSymlink and RemovePath
//! requests, with `recursive` false, under the workspace lease the caller
//! holds.
//!
//! Each plan is re-checked just before it is applied: every ancestor of its
//! path must still be a real directory, and the path itself must still hold
//! what the plan was made against. A mismatch is `ModifiedAfterSnapshot`. The
//! lease covers the plans' own paths and not their ancestors, so the re-check
//! narrows the window and does not close it (O10); the caller's recovery
//! snapshot covers what remains.
//!
//! The apply is not atomic. It stops at the first failure, and the plans that
//! already committed stay committed: nothing is rolled back (D6).

use std::{
	collections::{BTreeMap, BTreeSet},
	fs, io,
	path::{Path, PathBuf},
};

use omp_core::{Hash32, Str, sf};
use omp_proto::{document::v1 as document_pb, env::v1 as pb};
use tokio_util::sync::CancellationToken;

use super::{
	ApplyFailure, DocumentError, DocumentLease, Manifest, ManifestEntry, MergeOperation, MergePlan,
	RestorePlan, Slot, WorkspaceError, WorkspaceOperationError, WorkspaceOperations, checked_join,
	file_uri, lstat_slot, map_operation_error, merge::UNVERBATIM, workspace_conflict,
};

/// The documents a plan opened before the workspace lease, by path.
pub(super) type PlanLeases = BTreeMap<Str, DocumentLease>;

/// What one apply did.
#[derive(Default)]
pub(super) struct Applied {
	/// The paths of the plans that committed, in apply order.
	pub(super) committed: Vec<Str>,
	/// The conflict of the plan that stopped the apply, if one did.
	pub(super) stopped:   Option<pb::WorkspaceConflict>,
	/// Whether the plan that stopped the apply may have left effects.
	pub(super) effects:   bool,
	/// The committed plans that wrote an entry.
	pub(super) written:   u64,
	/// The committed plans that removed an entry.
	pub(super) deleted:   u64,
}

/// The paths the workspace lease names for `plan`, in plan order. A path
/// below a directory the plan creates has no existing parent when the lease is
/// taken, so the lease on that directory covers it: the lease table matches by
/// path prefix.
pub(super) fn lease_paths(plan: &MergePlan) -> Vec<Str> {
	let created = plan
		.operations()
		.iter()
		.filter_map(|operation| match operation {
			MergeOperation::CreateDirectory { path } => Some(path.as_str()),
			_ => None,
		})
		.collect::<BTreeSet<_>>();
	let mut seen = BTreeSet::new();
	let mut paths = Vec::new();
	for operation in plan.operations() {
		let path = operation.path().as_str();
		let covered = path
			.match_indices('/')
			.any(|(at, _)| created.contains(&path[..at]));
		if !covered && seen.insert(path) {
			paths.push(operation.path().clone());
		}
	}
	paths
}

/// Why one plan did not commit.
struct Stop {
	reason:  pb::ConflictReason,
	detail:  Option<Str>,
	/// Whether the plan may have left effects before it stopped.
	effects: bool,
}

impl Stop {
	/// The path no longer holds what the plan was made against.
	fn modified(detail: Str) -> Self {
		Self {
			reason:  pb::ConflictReason::ModifiedAfterSnapshot,
			detail:  Some(detail),
			effects: false,
		}
	}

	/// A failed `lstat`, link read or directory read.
	fn io(error: &io::Error) -> Self {
		let reason = if error.kind() == io::ErrorKind::PermissionDenied {
			pb::ConflictReason::Permission
		} else {
			pb::ConflictReason::PathChanged
		};
		Self { reason, detail: Some(sf!("the path could not be read: {error}")), effects: false }
	}

	fn operation(error: &WorkspaceOperationError) -> Self {
		Self { reason: map_operation_error(error), detail: Some(sf!("{error}")), effects: false }
	}

	/// A document-authority failure. The authority refuses a request before it
	/// changes anything; a lost or malformed response leaves the effect unknown.
	fn document(error: &DocumentError) -> Self {
		let DocumentError::Protocol { code, message } = error else {
			return Self {
				reason:  pb::ConflictReason::GenerationChanged,
				detail:  Some(sf!("{error}")),
				effects: true,
			};
		};
		let reason = match document_pb::ProtocolErrorCode::try_from(*code) {
			Ok(document_pb::ProtocolErrorCode::PermissionDenied) => pb::ConflictReason::Permission,
			Ok(document_pb::ProtocolErrorCode::PreconditionFailed) => pb::ConflictReason::OpenLease,
			Ok(
				document_pb::ProtocolErrorCode::NotFound
				| document_pb::ProtocolErrorCode::AlreadyExists
				| document_pb::ProtocolErrorCode::NotADirectory
				| document_pb::ProtocolErrorCode::IsADirectory
				| document_pb::ProtocolErrorCode::DirectoryNotEmpty
				| document_pb::ProtocolErrorCode::RevisionExpired
				| document_pb::ProtocolErrorCode::ContentModified,
			) => pb::ConflictReason::ModifiedAfterSnapshot,
			_ => pb::ConflictReason::PathChanged,
		};
		// An open-lease conflict names its holder in the detail, so the authority's
		// message is kept for every other reason only.
		let detail = (reason != pb::ConflictReason::OpenLease).then(|| message.clone());
		Self { reason, detail, effects: false }
	}
}

impl From<ApplyFailure> for Stop {
	fn from(failure: ApplyFailure) -> Self {
		Self { reason: failure.reason, detail: None, effects: failure.effects }
	}
}

impl WorkspaceOperations {
	/// Opens, before the workspace lease is taken, the documents the plan writes
	/// or deletes. The authority refuses an open under a lease, even one this
	/// connection holds, so the restore has always opened its documents first. A
	/// file under a directory the plan creates has no parent yet: no document is
	/// opened for it, and it is created by URI instead.
	pub(super) async fn open_plan_documents(
		&self,
		plan: &MergePlan,
		cancel: &CancellationToken,
	) -> Result<PlanLeases, WorkspaceOperationError> {
		let root = self.inner.workspace.root();
		let mut leases = PlanLeases::new();
		for operation in plan.operations() {
			let (path, writes) = match operation {
				MergeOperation::WriteFile { path, .. } => (path, true),
				MergeOperation::DeleteFile { path } if !replaced_by_another_kind(plan, path) => {
					(path, false)
				},
				_ => continue,
			};
			let Ok(slot) = lstat_slot(root, Path::new(path.as_str())) else {
				continue;
			};
			let openable = if writes {
				matches!(slot, Slot::Absent | Slot::File)
			} else {
				slot == Slot::File
			};
			if !openable || !parent_is_directory(root, path) {
				continue;
			}
			let uri = file_uri(&checked_join(root, path.as_str())?)?;
			let lease = self.inner.documents.open(uri, None, cancel).await?;
			leases.insert(path.clone(), lease);
		}
		Ok(leases)
	}

	/// Applies `plan` in order, under the workspace lease the caller holds.
	/// `prior` is the manifest the plan was made against: the parent for a
	/// merge, the workspace before a restore. The apply stops at the first plan
	/// that fails and leaves the committed ones in place.
	pub(super) async fn apply_plan(
		&self,
		plan: &MergePlan,
		prior: &Manifest,
		leases: &mut PlanLeases,
		cancel: &CancellationToken,
	) -> Result<Applied, WorkspaceOperationError> {
		let mut applied = Applied::default();
		for operation in plan.operations() {
			if cancel.is_cancelled() {
				return Err(WorkspaceError::Cancelled.into());
			}
			match self
				.apply_operation(plan, operation, prior, leases, cancel)
				.await
			{
				Ok(()) => {
					if operation.is_removal() {
						applied.deleted += 1;
					} else {
						applied.written += 1;
					}
					applied.committed.push(operation.path().clone());
				},
				Err(stop) => {
					applied.effects = stop.effects;
					applied.stopped =
						Some(workspace_conflict(operation.path().clone(), stop.reason, stop.detail));
					break;
				},
			}
		}
		Ok(applied)
	}

	/// Re-checks one plan just before it is applied, then applies it.
	async fn apply_operation(
		&self,
		plan: &MergePlan,
		operation: &MergeOperation,
		prior: &Manifest,
		leases: &mut PlanLeases,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		check_ancestors(self.inner.workspace.root(), operation.path().as_str())?;
		match operation {
			MergeOperation::WriteFile { path, mode, hash } => {
				self
					.write_file(path, *mode, hash, prior, leases, cancel)
					.await
			},
			// A file that the plan replaces with a directory or a link is removed
			// by path, not through its document: a document opened for the file
			// stays open for about 250 ms after its lease is released, and the
			// authority refuses to create a link or a directory where a document is
			// open. So no document is opened for it.
			MergeOperation::DeleteFile { path } if replaced_by_another_kind(plan, path) => {
				self.delete_file_by_path(path, prior, cancel).await
			},
			MergeOperation::DeleteFile { path } => self.delete_file(path, prior, leases, cancel).await,
			MergeOperation::CreateDirectory { path } => self.create_directory(path, cancel).await,
			MergeOperation::RemoveDirectory { path } => self.remove_directory(path, cancel).await,
			MergeOperation::CreateLink { path, target } => {
				self.create_link(path, target, cancel).await
			},
			MergeOperation::RemoveLink { path } => self.remove_link(path, prior, cancel).await,
		}
	}

	/// The absolute path of a workspace-relative path, and its file URI.
	fn locate(&self, path: &Str) -> Result<(PathBuf, Str), Stop> {
		let absolute = checked_join(self.inner.workspace.root(), path.as_str())
			.map_err(|error| Stop::operation(&error))?;
		let uri = file_uri(&absolute).map_err(|error| Stop::operation(&error))?;
		Ok((absolute, uri))
	}

	/// What the workspace holds at a path, by `lstat`.
	fn slot_at(&self, path: &Str) -> Result<Slot, Stop> {
		lstat_slot(self.inner.workspace.root(), Path::new(path.as_str()))
			.map_err(|error| Stop::io(&error))
	}

	/// Checks that the path still holds the kind the plan was made against.
	fn expect_slot(&self, path: &Str, expected: Slot) -> Result<(), Stop> {
		if self.slot_at(path)? == expected {
			Ok(())
		} else {
			Err(Stop::modified(sf!("the path no longer holds what the plan was made against")))
		}
	}

	/// Hashes the regular file at `absolute` the way a snapshot does, and checks
	/// it against the entry the plan was made against.
	fn expect_content(
		&self,
		absolute: &Path,
		expected: &ManifestEntry,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		let (blob, mode) = self
			.hash_file(absolute, cancel)
			.map_err(|error| Stop::operation(&error))?;
		if blob.hash == expected.hash && mode == expected.mode {
			Ok(())
		} else {
			Err(Stop::modified(sf!("the file changed after the plan was made")))
		}
	}

	/// Checks an opened document against the file the plan recorded at its path.
	/// The document was opened before the lease, so a change after the check
	/// fails the commit on the document's revision.
	fn check_lease(
		&self,
		path: &Str,
		lease: &DocumentLease,
		expected: Option<&ManifestEntry>,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		let Some(entry) = expected else {
			return Ok(());
		};
		if !document_present(lease) {
			return Err(Stop::modified(sf!(
				"the document is gone: the plan recorded a file at the path"
			)));
		}
		let (absolute, _) = self.locate(path)?;
		self.expect_content(&absolute, entry, cancel)
	}

	/// Writes a regular file. A file the plan recorded is replaced only while it
	/// still holds that content. A path the plan recorded nothing at is written
	/// whatever it holds: a file the snapshot skipped (an ignored one) is
	/// replaced, as the three-way rule decides (ADR 0073 D8).
	async fn write_file(
		&self,
		path: &Str,
		mode: u32,
		hash: &Hash32,
		prior: &Manifest,
		leases: &mut PlanLeases,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		let expected = prior.entries.get(path);
		let fits = match (expected, self.slot_at(path)?) {
			(Some(_), slot) => slot == Slot::File,
			(None, slot) => matches!(slot, Slot::Absent | Slot::File),
		};
		if !fits {
			return Err(Stop::modified(sf!(
				"the path no longer holds what the plan was made against"
			)));
		}
		let (_, uri) = self.locate(path)?;
		let entry = ManifestEntry { path: path.clone(), mode, hash: *hash.as_bytes() };
		let plan = match leases.remove(path) {
			Some(lease) => {
				self.check_lease(path, &lease, expected, cancel)?;
				if document_present(&lease) {
					RestorePlan::Replace { entry, lease }
				} else {
					RestorePlan::Create { entry, uri, lease: Some(lease) }
				}
			},
			// The plan makes the parent, so no document was opened for the path. It
			// can record no file there: a recorded file's parent is a directory.
			None if expected.is_none() => RestorePlan::Create { entry, uri, lease: None },
			None => {
				return Err(Stop::modified(sf!(
					"the document for the path was not opened before the lease"
				)));
			},
		};
		self
			.apply_restore_plan(plan, cancel)
			.await
			.map_err(Stop::from)
	}

	/// Deletes a regular file through its document, on the document's revision.
	async fn delete_file(
		&self,
		path: &Str,
		prior: &Manifest,
		leases: &mut PlanLeases,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		let expected = prior_file(prior, path)?;
		self.expect_slot(path, Slot::File)?;
		let Some(lease) = leases.remove(path) else {
			return Err(Stop::modified(sf!(
				"the document for the path was not opened before the lease"
			)));
		};
		self.check_lease(path, &lease, Some(expected), cancel)?;
		self
			.apply_restore_plan(RestorePlan::Delete { path: path.clone(), lease }, cancel)
			.await
			.map_err(Stop::from)
	}

	/// Deletes a regular file by path, after its content is checked.
	async fn delete_file_by_path(
		&self,
		path: &Str,
		prior: &Manifest,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		let expected = prior_file(prior, path)?;
		self.expect_slot(path, Slot::File)?;
		let (absolute, uri) = self.locate(path)?;
		self.expect_content(&absolute, expected, cancel)?;
		self.remove_path(&uri, cancel).await
	}

	/// Makes a directory the plan creates, with the default mode (D5).
	async fn create_directory(&self, path: &Str, cancel: &CancellationToken) -> Result<(), Stop> {
		self.expect_slot(path, Slot::Absent)?;
		let (_, uri) = self.locate(path)?;
		self
			.inner
			.documents
			.create_directory(
				document_pb::CreateDirectoryRequest {
					uri:           uri.to_string(),
					recursive:     false,
					existing_leaf: document_pb::ExistingDirectoryPolicy::FailIfExists as i32,
				},
				cancel,
			)
			.await
			.map(|_| ())
			.map_err(|error| Stop::document(&error))
	}

	/// Removes, with `rmdir`, a directory the plan removes. It must still be
	/// empty.
	async fn remove_directory(&self, path: &Str, cancel: &CancellationToken) -> Result<(), Stop> {
		self.expect_slot(path, Slot::Dir)?;
		let (absolute, uri) = self.locate(path)?;
		let empty = fs::read_dir(&absolute)
			.map(|mut entries| entries.next().is_none())
			.map_err(|error| Stop::io(&error))?;
		if !empty {
			return Err(Stop::modified(sf!("the directory is no longer empty")));
		}
		self.remove_path(&uri, cancel).await
	}

	/// Makes a link with the plan's target, then reads it back. `CreateSymlink`
	/// rebuilds the spelling of a target from the path it resolves to, so a
	/// spelling that comes back different is `unverbatim` (O5). The link stays,
	/// and the recovery snapshot covers it.
	async fn create_link(
		&self,
		path: &Str,
		target: &[u8],
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		self.expect_slot(path, Slot::Absent)?;
		let unverbatim = |effects| Stop {
			reason: pb::ConflictReason::PathChanged,
			detail: Some(sf!(UNVERBATIM)),
			effects,
		};
		let Ok(spelled) = std::str::from_utf8(target) else {
			return Err(unverbatim(false));
		};
		let (absolute, link_uri) = self.locate(path)?;
		let resolved = absolute
			.parent()
			.map_or_else(|| PathBuf::from(spelled), |parent| parent.join(spelled));
		let target_uri = file_uri(&resolved).map_err(|error| Stop::operation(&error))?;
		let target_kind = if fs::metadata(&resolved).is_ok_and(|metadata| metadata.is_dir()) {
			document_pb::SymlinkTargetKind::Directory
		} else {
			document_pb::SymlinkTargetKind::File
		};
		self
			.inner
			.documents
			.create_symlink(
				document_pb::CreateSymlinkRequest {
					target:      Some(document_pb::SymlinkTarget {
						uri:  target_uri.to_string(),
						form: document_pb::SymlinkTargetForm::Relative as i32,
					}),
					link_uri:    link_uri.to_string(),
					target_kind: target_kind as i32,
					overwrite:   document_pb::DestinationOverwritePolicy::FailIfExists as i32,
				},
				cancel,
			)
			.await
			.map_err(|error| Stop::document(&error))?;
		match fs::read_link(&absolute) {
			Ok(written) if written.as_os_str().as_encoded_bytes() == target => Ok(()),
			Ok(_) => Err(unverbatim(true)),
			Err(error) => Err(Stop { effects: true, ..Stop::io(&error) }),
		}
	}

	/// Removes a link the plan removes. It must still have the target the plan
	/// was made against.
	async fn remove_link(
		&self,
		path: &Str,
		prior: &Manifest,
		cancel: &CancellationToken,
	) -> Result<(), Stop> {
		self.expect_slot(path, Slot::Link)?;
		let (absolute, uri) = self.locate(path)?;
		let current = fs::read_link(&absolute).map_err(|error| Stop::io(&error))?;
		if prior.links.get(path).map(Vec::as_slice) != Some(current.as_os_str().as_encoded_bytes()) {
			return Err(Stop::modified(sf!("the link changed after the plan was made")));
		}
		self.remove_path(&uri, cancel).await
	}

	/// Removes a file, a link or an empty directory with `RemovePath`, with
	/// `recursive` false (O5).
	async fn remove_path(&self, uri: &Str, cancel: &CancellationToken) -> Result<(), Stop> {
		self
			.inner
			.documents
			.remove(
				document_pb::RemovePathRequest {
					uri:       uri.to_string(),
					recursive: false,
					revision:  None,
				},
				cancel,
			)
			.await
			.map(|_| ())
			.map_err(|error| Stop::document(&error))
	}
}

/// Whether the document opened at a path holds a file there.
fn document_present(lease: &DocumentLease) -> bool {
	matches!(
		document_pb::DocumentPresence::try_from(lease.head().presence),
		Ok(document_pb::DocumentPresence::Present)
	)
}

/// The file the plan's manifest records at `path`.
fn prior_file<'a>(prior: &'a Manifest, path: &Str) -> Result<&'a ManifestEntry, Stop> {
	prior
		.entries
		.get(path)
		.ok_or_else(|| Stop::modified(sf!("the plan's manifest records no file at the path")))
}

/// Whether the plan creates a directory or a link at a path it deletes a file
/// from.
fn replaced_by_another_kind(plan: &MergePlan, path: &Str) -> bool {
	plan.operations().iter().any(|operation| {
		matches!(
			operation,
			MergeOperation::CreateDirectory { path: other }
				| MergeOperation::CreateLink { path: other, .. } if other == path
		)
	})
}

/// Whether the parent of `path` is a real directory now, or `path` is at the
/// root.
fn parent_is_directory(root: &Path, path: &Str) -> bool {
	match path.as_str().rsplit_once('/') {
		None => true,
		Some((parent, _)) => matches!(lstat_slot(root, Path::new(parent)), Ok(Slot::Dir)),
	}
}

/// Re-checks, just before a plan is applied, that every ancestor of `path` is
/// still a real directory, as the plan was made against (ADR 0073 D6, M3).
fn check_ancestors(root: &Path, path: &str) -> Result<(), Stop> {
	let Some((parent, _)) = path.rsplit_once('/') else {
		return Ok(());
	};
	match lstat_slot(root, Path::new(parent)) {
		Ok(Slot::Dir) => Ok(()),
		Ok(Slot::Absent | Slot::File | Slot::Link | Slot::Blocked) => {
			Err(Stop::modified(sf!("an ancestor of the path is no longer a real directory")))
		},
		Err(error) => Err(Stop::io(&error)),
	}
}
