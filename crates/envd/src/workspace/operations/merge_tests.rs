//! ADR 0073 S4 seam tests. A parent change between the merge plan and its apply
//! must be caught (D6, M3), and a failure part-way through the apply must name
//! the committed plans and the recovery snapshot (O4). Both need the
//! crate-private `merge_worktree_before_apply` seam, so they live beside it.

use std::fs;

use omp_proto::{
	SCHEMA_REV,
	env::v1::{
		ConflictReason, CreateWorktree, MergeMode, MergeWorktree, RestoreWorkspace, SnapshotWorkspace,
	},
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::{
	blobs::BlobHost,
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	workspace::{WorkspaceHost, WorkspaceOperations},
};

async fn operations(root: &std::path::Path, state: &std::path::Path) -> WorkspaceOperations {
	let config = ServerConfig::new(root).expect("document config");
	let environment = Environment::new(config).expect("document authority");
	let (client, server) = tokio::io::duplex(256 * 1024);
	tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
	let documents = DocumentHost::connect(client).await.expect("document host");
	let workspace = WorkspaceHost::open(root).expect("workspace host");
	let blobs = BlobHost::open(state.join("blobs")).expect("blob host");
	WorkspaceOperations::open(workspace, documents, blobs, state.join("worktrees"))
		.expect("workspace operations")
}

fn patch(id: &str) -> MergeWorktree {
	MergeWorktree { id: id.to_owned(), mode: MergeMode::Patch as i32, ..Default::default() }
}

fn view_path(root_uri: &str) -> std::path::PathBuf {
	url::Url::parse(root_uri)
		.expect("view URI")
		.to_file_path()
		.expect("view file path")
}

/// The parent replaces an ancestor of a planned write with a link to a
/// directory outside the root. The apply must refuse the write, not write
/// through the link.
#[cfg(unix)]
#[tokio::test]
async fn parent_replacing_an_ancestor_between_plan_and_apply_is_refused() {
	use std::os::unix::fs::symlink;

	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	let outside = TempDir::new().expect("outside");
	fs::create_dir(root.path().join("sub")).expect("sub");
	fs::write(root.path().join("sub/x.txt"), b"parent-x\n").expect("base file");
	fs::write(outside.path().join("x.txt"), b"outside\n").expect("outside file");
	let operations = operations(root.path(), state.path()).await;
	let created = operations
		.create_worktree(
			&CreateWorktree { name: "ancestor".to_owned(), ..Default::default() },
			&CancellationToken::new(),
		)
		.expect("create worktree");
	fs::write(view_path(&created.root_uri).join("sub/x.txt"), b"child-x\n").expect("child edit");

	let parent = root.path().to_path_buf();
	let outside_path = outside.path().to_path_buf();
	let merge = operations
		.merge_worktree_before_apply(&patch(&created.id), &CancellationToken::new(), move || {
			fs::remove_dir_all(parent.join("sub")).expect("parent removes sub");
			symlink(&outside_path, parent.join("sub")).expect("parent links sub outside");
		})
		.await;

	assert_eq!(
		fs::read(outside.path().join("x.txt")).expect("outside file"),
		b"outside\n",
		"the apply wrote through a replaced ancestor (ADR 0073 D6)"
	);
	let merge = merge.expect("merge");
	assert!(
		merge
			.conflicts
			.iter()
			.any(|conflict| conflict.path == "sub/x.txt"
				&& conflict.reason == ConflictReason::ModifiedAfterSnapshot as i32),
		"{:?}",
		merge.conflicts
	);
}

/// The apply stops at the second plan because the parent changed that file
/// after the plan was built. The result must name the committed first plan
/// and the recovery snapshot, and restoring the recovery snapshot must put the
/// parent back to its state before the merge.
#[tokio::test]
async fn failure_part_way_through_the_apply_reports_committed_plans_and_recovery() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("a.txt"), b"parent-a\n").expect("a");
	fs::write(root.path().join("z.txt"), b"parent-z\n").expect("z");
	let operations = operations(root.path(), state.path()).await;
	let created = operations
		.create_worktree(
			&CreateWorktree { name: "partway".to_owned(), ..Default::default() },
			&CancellationToken::new(),
		)
		.expect("create worktree");
	let view = view_path(&created.root_uri);
	fs::write(view.join("a.txt"), b"child-a\n").expect("child a");
	fs::write(view.join("z.txt"), b"child-z\n").expect("child z");

	let parent = root.path().to_path_buf();
	let merge = operations
		.merge_worktree_before_apply(&patch(&created.id), &CancellationToken::new(), move || {
			fs::write(parent.join("z.txt"), b"parent-z-edited\n").expect("external edit");
		})
		.await
		.expect("merge");

	assert!(
		merge
			.conflicts
			.iter()
			.any(|conflict| conflict.path == "z.txt"
				&& conflict.reason == ConflictReason::ModifiedAfterSnapshot as i32),
		"{:?}",
		merge.conflicts
	);
	let committed: Vec<&str> = merge
		.committed_plans
		.iter()
		.map(|path| path.as_str())
		.collect();
	assert_eq!(committed, ["a.txt"], "a.txt committed before z.txt stopped the apply");
	let recovery = merge.recovery_snapshot.expect("recovery snapshot id");
	operations
		.restore(
			&RestoreWorkspace {
				snapshot_id: recovery.to_string(),
				dry_run: false,
				wire_revision: SCHEMA_REV,
				..Default::default()
			},
			&CancellationToken::new(),
		)
		.await
		.expect("restore the recovery snapshot");
	assert_eq!(
		fs::read(root.path().join("a.txt")).expect("a"),
		b"parent-a\n",
		"the recovery snapshot restores the parent to its state before the merge"
	);
}

/// ADR 0073 D7: a restore compares and applies kinds, with the typed operations
/// of a merge. Restoring a snapshot brings back the link and the empty
/// directory it held, and removes a link and an empty directory made after it.
#[cfg(unix)]
#[tokio::test]
async fn restore_applies_links_and_empty_directories_by_kind() {
	use std::os::unix::fs::symlink;

	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("a.txt"), b"a\n").expect("a");
	fs::create_dir(root.path().join("kept")).expect("kept directory");
	symlink("a.txt", root.path().join("link")).expect("link");
	let operations = operations(root.path(), state.path()).await;
	let snapshot = operations
		.snapshot(
			&SnapshotWorkspace { wire_revision: SCHEMA_REV, ..Default::default() },
			&CancellationToken::new(),
		)
		.expect("snapshot");
	fs::remove_dir(root.path().join("kept")).expect("remove the directory");
	fs::remove_file(root.path().join("link")).expect("remove the link");
	fs::create_dir(root.path().join("later")).expect("a later directory");
	symlink("a.txt", root.path().join("later-link")).expect("a later link");

	let restored = operations
		.restore(
			&RestoreWorkspace {
				snapshot_id: snapshot.snapshot_id.clone(),
				dry_run: false,
				wire_revision: SCHEMA_REV,
				..Default::default()
			},
			&CancellationToken::new(),
		)
		.await
		.expect("restore");

	assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
	assert!(root.path().join("kept").is_dir(), "the snapshot's empty directory is back");
	assert_eq!(
		fs::read_link(root.path().join("link")).expect("the snapshot's link is back"),
		std::path::Path::new("a.txt")
	);
	assert!(
		fs::symlink_metadata(root.path().join("later")).is_err(),
		"the directory made after the snapshot is removed"
	);
	assert!(
		fs::symlink_metadata(root.path().join("later-link")).is_err(),
		"the link made after the snapshot is removed"
	);
}
