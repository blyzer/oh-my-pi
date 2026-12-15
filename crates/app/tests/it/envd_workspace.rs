//! Workspace-generation and detach-in-place integration contracts.

use std::{
	fs,
	future::Future,
	path::{Path, PathBuf},
	time::Duration,
};

use bytes::Bytes;
use omp_core::Str;
use omp_envd::{
	blobs::BlobHost,
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	exec::{ExecHost, ProcessEvent, ProcessViewer},
	workspace::{WorkspaceHost, WorkspaceOperationError, WorkspaceOperations, WorktreeMerge},
};
use omp_exec::ExecEvent;
use omp_proto::env::v1::{
	AttachOutput, ConflictReason, CreateWorktree, DestroyWorktree, ExecRequest, MergeMode,
	MergeWorktree, OpenSessionRequest, RestoreWorkspace, Script, SnapshotWorkspace,
};
use tempfile::TempDir;
use tokio::{io, time};
use tokio_util::sync::CancellationToken;
use url::Url;

const DEADLINE: Duration = Duration::from_secs(10);

async fn within<T>(future: impl Future<Output = T>) -> T {
	time::timeout(DEADLINE, future)
		.await
		.expect("workspace operation exceeded its deterministic deadline")
}

async fn operations(root: &TempDir, state: &TempDir) -> (WorkspaceOperations, DocumentHost) {
	let config = ServerConfig::new(root.path()).expect("document config");
	let environment = Environment::new(config).expect("document authority");
	let (client, server) = io::duplex(256 * 1024);
	tokio::spawn(serve_connection(environment.clone(), server, ConnectionConfig::default()));
	let documents = within(DocumentHost::connect(client))
		.await
		.expect("document host");
	let (external_client, external_server) = io::duplex(256 * 1024);
	tokio::spawn(serve_connection(environment, external_server, ConnectionConfig::default()));
	let external = within(DocumentHost::connect(external_client))
		.await
		.expect("external document host");
	let workspace = WorkspaceHost::open(root.path()).expect("workspace host");
	let blobs = BlobHost::open(state.path().join("blobs")).expect("blob host");
	let operations =
		WorkspaceOperations::open(workspace, documents, blobs, state.path().join("worktrees"))
			.expect("workspace operations");
	(operations, external)
}

#[tokio::test]
async fn snapshot_restore_is_content_addressed_and_always_produces_undo() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"before\n").expect("fixture");
	fs::write(root.path().join("deleted.txt"), b"restore me\n").expect("deleted fixture");
	let (operations, external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();

	assert!(matches!(
		operations.snapshot(&SnapshotWorkspace { wire_revision: 0, ..Default::default() }, &cancel),
		Err(WorkspaceOperationError::WireRevision)
	));
	let snapshot = operations
		.snapshot(
			&SnapshotWorkspace { wire_revision: omp_proto::SCHEMA_REV, ..Default::default() },
			&cancel,
		)
		.expect("snapshot");
	let duplicate = operations
		.snapshot(
			&SnapshotWorkspace { wire_revision: omp_proto::SCHEMA_REV, ..Default::default() },
			&cancel,
		)
		.expect("duplicate snapshot");
	assert_eq!(snapshot.snapshot_id, duplicate.snapshot_id);
	assert_eq!(snapshot.manifest_hash.as_ref(), duplicate.manifest_hash.as_ref());

	fs::write(root.path().join("tracked.txt"), b"after\n").expect("mutate fixture");
	fs::remove_file(root.path().join("deleted.txt")).expect("delete fixture");
	fs::write(root.path().join("untracked.txt"), b"discard me\n").expect("untracked fixture");
	let uri = Str::from(
		Url::from_file_path(root.path().join("tracked.txt"))
			.expect("tracked file URI")
			.to_string(),
	);
	let external_lease = within(external.open(uri, None, &cancel))
		.await
		.expect("external lease");
	let dry_run = within(operations.restore(
		&RestoreWorkspace {
			snapshot_id: snapshot.snapshot_id.clone(),
			dry_run: true,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		},
		&cancel,
	))
	.await
	.expect("dry-run restore");
	assert_ne!(dry_run.undo_snapshot_id, "");
	assert_eq!(dry_run.conflicts.len(), 1);
	assert_eq!(dry_run.conflicts[0].reason, ConflictReason::OpenLease as i32);
	within(external.close(external_lease, &cancel))
		.await
		.expect("release external lease");
	assert_eq!(std::fs::read(root.path().join("tracked.txt")).unwrap(), b"after\n");

	let restored = within(operations.restore(
		&RestoreWorkspace {
			snapshot_id: snapshot.snapshot_id,
			wire_revision: omp_proto::SCHEMA_REV,
			..Default::default()
		},
		&cancel,
	))
	.await
	.expect("restore");
	assert_ne!(restored.undo_snapshot_id, "");
	assert!(!restored.partial);
	assert!(restored.conflicts.is_empty());
	assert_eq!(std::fs::read(root.path().join("tracked.txt")).unwrap(), b"before\n");
	assert_eq!(std::fs::read(root.path().join("deleted.txt")).unwrap(), b"restore me\n");
	assert!(!root.path().join("untracked.txt").exists());
	assert_eq!(restored.written, 2);
	assert_eq!(restored.deleted, 1);
}

#[tokio::test]
async fn snapshot_rejects_parent_escape_and_observes_cancellation() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"content").expect("fixture");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	assert!(
		operations
			.snapshot(
				&SnapshotWorkspace {
					paths: vec!["../outside".to_owned()],
					wire_revision: omp_proto::SCHEMA_REV,
					..Default::default()
				},
				&cancel,
			)
			.is_err()
	);
	cancel.cancel();
	assert!(
		operations
			.snapshot(
				&SnapshotWorkspace { wire_revision: omp_proto::SCHEMA_REV, ..Default::default() },
				&cancel
			)
			.is_err()
	);
}

#[tokio::test]
async fn workspace_snapshots_are_project_scoped_and_cancel_before_mutation() {
	let root_a = TempDir::new().expect("workspace a");
	let state_a = TempDir::new().expect("state a");
	let root_b = TempDir::new().expect("workspace b");
	let state_b = TempDir::new().expect("state b");
	fs::write(root_a.path().join("file.txt"), b"checkpoint").expect("fixture a");
	fs::write(root_b.path().join("file.txt"), b"other project").expect("fixture b");
	let (operations_a, _) = operations(&root_a, &state_a).await;
	let (operations_b, _) = operations(&root_b, &state_b).await;
	let active = CancellationToken::new();
	let snapshot = operations_a
		.snapshot(
			&SnapshotWorkspace { wire_revision: omp_proto::SCHEMA_REV, ..Default::default() },
			&active,
		)
		.expect("snapshot a");

	assert!(
		within(operations_b.restore(
			&RestoreWorkspace {
				snapshot_id: snapshot.snapshot_id.clone(),
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			},
			&active,
		))
		.await
		.is_err(),
		"a project cannot consume another project's snapshot identity"
	);

	fs::write(root_a.path().join("file.txt"), b"dirty").expect("dirty a");
	let cancelled = CancellationToken::new();
	cancelled.cancel();
	assert!(
		within(operations_a.restore(
			&RestoreWorkspace {
				snapshot_id: snapshot.snapshot_id,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			},
			&cancelled,
		))
		.await
		.is_err()
	);
	assert_eq!(fs::read(root_a.path().join("file.txt")).expect("unchanged dirty file"), b"dirty");
}

#[tokio::test]
async fn worktree_isolation_applies_clean_patch_and_preserves_conflict_recovery() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"parent\n").expect("fixture");
	let (operations, external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let created = operations
		.create_worktree(&CreateWorktree { name: "agent".to_owned(), ..Default::default() }, &cancel)
		.expect("create worktree");
	let worktree_root = Url::parse(&created.root_uri)
		.expect("root URI")
		.to_file_path()
		.expect("file URI");
	fs::write(worktree_root.join("tracked.txt"), b"child\n").expect("child mutation");
	assert_eq!(std::fs::read(root.path().join("tracked.txt")).unwrap(), b"parent\n");
	let reopened = WorkspaceOperations::open(
		WorkspaceHost::open(root.path()).expect("reopened workspace"),
		external,
		BlobHost::open(state.path().join("blobs")).expect("reopened blobs"),
		state.path().join("worktrees"),
	)
	.expect("reopen worktree registry");

	let patch = reopened
		.merge_worktree(
			&MergeWorktree {
				id: created.id.clone(),
				mode: MergeMode::Patch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await
		.expect("patch disposition");
	assert!(patch.artifact.is_some());
	assert!(patch.branch.is_none());
	assert!(patch.conflicts.is_empty());
	assert_eq!(std::fs::read(root.path().join("tracked.txt")).unwrap(), b"child\n");
	let branch = reopened
		.merge_worktree(
			&MergeWorktree {
				id: created.id.clone(),
				mode: MergeMode::Branch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await
		.expect("branch disposition");
	assert!(branch.artifact.is_some());
	assert_eq!(branch.branch.as_deref(), Some(format!("omp/agent/{}", created.id).as_str()));

	let conflicting = reopened
		.create_worktree(
			&CreateWorktree { name: "conflict".to_owned(), ..Default::default() },
			&cancel,
		)
		.expect("conflicting worktree");
	let conflicting_root = Url::parse(&conflicting.root_uri)
		.expect("conflicting root URI")
		.to_file_path()
		.expect("conflicting file URI");
	fs::write(conflicting_root.join("tracked.txt"), b"isolated\n")
		.expect("isolated conflicting mutation");
	fs::write(root.path().join("tracked.txt"), b"parent-diverged\n")
		.expect("parent conflicting mutation");
	let conflict = reopened
		.merge_worktree(
			&MergeWorktree {
				id: conflicting.id.clone(),
				mode: MergeMode::Patch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await
		.expect("conflict disposition");
	assert!(conflict.artifact.is_some());
	assert_eq!(conflict.conflicts.len(), 1);
	assert_eq!(conflict.conflicts[0].path, "tracked.txt");
	assert_eq!(std::fs::read(root.path().join("tracked.txt")).unwrap(), b"parent-diverged\n");
	let conflict_branch = reopened
		.merge_worktree(
			&MergeWorktree {
				id: conflicting.id.clone(),
				mode: MergeMode::Branch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await
		.expect("conflict branch disposition");
	assert!(conflict_branch.artifact.is_some());
	assert_eq!(
		conflict_branch.branch.as_deref(),
		Some(format!("omp/agent/{}", conflicting.id).as_str())
	);
	assert_eq!(conflict_branch.conflicts.len(), 1);
	reopened
		.destroy_worktree(
			&DestroyWorktree { id: conflicting.id, force: true, ..Default::default() },
			&cancel,
		)
		.expect("destroy conflicting worktree");
	assert!(!conflicting_root.exists());

	reopened
		.destroy_worktree(
			&DestroyWorktree { id: created.id, force: true, ..Default::default() },
			&cancel,
		)
		.expect("destroy worktree");
	assert!(!worktree_root.exists());
}

/// Creates an isolated worktree and returns its id and the absolute path of its
/// root.
fn isolated_worktree(
	operations: &WorkspaceOperations,
	name: &str,
	cancel: &CancellationToken,
) -> (String, PathBuf) {
	let created = operations
		.create_worktree(&CreateWorktree { name: name.to_owned(), ..Default::default() }, cancel)
		.expect("create worktree");
	let root = Url::parse(&created.root_uri)
		.expect("root URI")
		.to_file_path()
		.expect("file URI");
	(created.id, root)
}

/// Makes `root` a real git repository. The VCS preflight of an isolated
/// worktree opens the repository, so a bare `.git` directory does not exercise
/// the ignore rules.
fn init_repository(root: &Path) {
	let status = std::process::Command::new("git")
		.args(["init", "-q", "-b", "main"])
		.current_dir(root)
		.status()
		.expect("git init");
	assert!(status.success(), "git init failed");
}

/// Runs the Patch disposition of an isolated worktree under the deterministic
/// deadline.
async fn patch_merge(
	operations: &WorkspaceOperations,
	id: &str,
	cancel: &CancellationToken,
) -> WorktreeMerge {
	within(operations.merge_worktree(
		&MergeWorktree { id: id.to_owned(), mode: MergeMode::Patch as i32, ..Default::default() },
		cancel,
	))
	.await
	.expect("patch disposition")
}

#[cfg(unix)]
#[tokio::test]
async fn isolated_merge_refuses_to_delete_a_base_file_the_child_replaced_with_a_symlink() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"parent\n").expect("fixture");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	fs::remove_file(child.join("tracked.txt")).expect("child removes base file");
	std::os::unix::fs::symlink("elsewhere.txt", child.join("tracked.txt")).expect("child link");

	let merge = patch_merge(&operations, &id, &cancel).await;

	assert_eq!(merge.conflicts.len(), 1);
	assert_eq!(merge.conflicts[0].path, "tracked.txt");
	assert_eq!(merge.conflicts[0].reason, ConflictReason::PathChanged as i32);
	assert_eq!(fs::read(root.path().join("tracked.txt")).expect("parent file"), b"parent\n");
}

#[tokio::test]
async fn isolated_merge_refuses_to_delete_a_base_file_the_child_replaced_with_a_directory() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"parent\n").expect("fixture");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	fs::remove_file(child.join("tracked.txt")).expect("child removes base file");
	fs::create_dir(child.join("tracked.txt")).expect("child directory");
	fs::write(child.join("tracked.txt").join("inner"), b"child\n").expect("child file");

	let merge = patch_merge(&operations, &id, &cancel).await;

	assert!(
		merge
			.conflicts
			.iter()
			.any(|conflict| conflict.path == "tracked.txt"
				&& conflict.reason == ConflictReason::PathChanged as i32)
	);
	assert!(root.path().join("tracked.txt").is_file());
	assert_eq!(fs::read(root.path().join("tracked.txt")).expect("parent file"), b"parent\n");
}

#[tokio::test]
async fn isolated_merge_refuses_to_delete_a_base_file_the_child_ignore_rules_hide() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	init_repository(root.path());
	fs::write(root.path().join("ignored.log"), b"parent\n").expect("fixture");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	init_repository(&child);
	fs::write(child.join(".gitignore"), b"*.log\n").expect("child ignore rule");

	let merge = patch_merge(&operations, &id, &cancel).await;

	assert_eq!(merge.conflicts.len(), 1);
	assert_eq!(merge.conflicts[0].path, "ignored.log");
	assert_eq!(merge.conflicts[0].reason, ConflictReason::PathChanged as i32);
	assert_eq!(fs::read(root.path().join("ignored.log")).expect("parent file"), b"parent\n");
}

#[cfg(unix)]
#[tokio::test]
async fn isolated_merge_refuses_to_write_through_a_parent_relative_symlink() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::create_dir(root.path().join("src")).expect("fixture directory");
	fs::write(root.path().join("src").join("existing.txt"), b"src\n").expect("fixture");
	std::os::unix::fs::symlink("src", root.path().join("vendor")).expect("parent link");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	// S2 replays the base link into the view; the child replaces it with a
	// directory.
	fs::remove_file(child.join("vendor")).expect("child link");
	fs::create_dir(child.join("vendor")).expect("child directory");
	fs::write(child.join("vendor").join("x"), b"child\n").expect("child write");

	let merge = patch_merge(&operations, &id, &cancel).await;

	// S4 (D6) also reports the kind change at `vendor` itself, next to `vendor/x`,
	// so this pins the `vendor/x` conflict and that nothing else is conflicted.
	assert!(
		merge
			.conflicts
			.iter()
			.any(|conflict| conflict.path == "vendor/x"
				&& conflict.reason == ConflictReason::PathChanged as i32),
		"{:?}",
		merge.conflicts
	);
	assert!(
		merge
			.conflicts
			.iter()
			.all(|conflict| conflict.path == "vendor" || conflict.path == "vendor/x"),
		"{:?}",
		merge.conflicts
	);
	assert!(!root.path().join("src").join("x").exists());
	let link = fs::symlink_metadata(root.path().join("vendor")).expect("parent link");
	assert!(link.file_type().is_symlink());
}

#[cfg(unix)]
#[tokio::test]
async fn isolated_merge_refuses_to_create_a_file_over_a_parent_symlink() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("tracked.txt"), b"parent\n").expect("fixture");
	std::os::unix::fs::symlink("tracked.txt", root.path().join("link")).expect("parent link");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	// S2 replays the base link into the view; the child replaces it with a file.
	fs::remove_file(child.join("link")).expect("child link");
	fs::write(child.join("link"), b"child\n").expect("child file");

	let merge = patch_merge(&operations, &id, &cancel).await;

	assert_eq!(merge.conflicts.len(), 1);
	assert_eq!(merge.conflicts[0].path, "link");
	assert_eq!(merge.conflicts[0].reason, ConflictReason::PathChanged as i32);
	let link = fs::symlink_metadata(root.path().join("link")).expect("parent link");
	assert!(link.file_type().is_symlink());
	assert_eq!(fs::read(root.path().join("tracked.txt")).expect("target"), b"parent\n");
}

#[tokio::test]
async fn isolated_merge_still_deletes_a_base_file_the_child_removed() {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	fs::write(root.path().join("gone.txt"), b"parent\n").expect("fixture");
	let (operations, _external) = operations(&root, &state).await;
	let cancel = CancellationToken::new();
	let (id, child) = isolated_worktree(&operations, "agent", &cancel);
	fs::remove_file(child.join("gone.txt")).expect("child removes base file");

	let merge = patch_merge(&operations, &id, &cancel).await;

	assert!(merge.conflicts.is_empty());
	assert!(!root.path().join("gone.txt").exists());
}

#[tokio::test]
async fn detach_reparents_the_exact_foreground_process_without_cancelling_it() {
	let root = TempDir::new().expect("workspace");
	let host = ExecHost::new();
	let cwd_uri = Url::from_directory_path(root.path())
		.expect("cwd URI")
		.to_string();
	let opened = host
		.open_session(OpenSessionRequest { cwd_uri, ..Default::default() })
		.await
		.expect("session");
	let (_, run) = host
		.exec(
			ExecRequest {
				session: opened.session,
				source: Some(Script {
					text: "sleep 0.1; printf retained".to_owned(),
					..Default::default()
				}),
				..Default::default()
			},
			None,
		)
		.await
		.expect("foreground execution");
	assert!(matches!(within(run.next_event()).await, Some(ExecEvent::Started { .. })));
	let started = host
		.detach_exec(run.id(), "retained-job", None)
		.expect("detach in place");
	assert_eq!(started.generation, 1);
	drop(run);

	let attachment = host
		.attach_output(
			&AttachOutput { name: "retained-job".to_owned(), generation: 1, ..Default::default() },
			ProcessViewer::Host,
		)
		.expect("attachment");
	let mut terminal = attachment.state.status.is_some();
	let mut output = Vec::new();
	for frame in attachment.backlog {
		output.extend_from_slice(&frame.data);
	}
	while !terminal {
		match within(attachment.events.recv_async())
			.await
			.expect("process event")
		{
			ProcessEvent::Output(frame) => output.extend_from_slice(&frame.data),
			ProcessEvent::State(info) => terminal = info.status.is_some(),
		}
	}
	assert_eq!(Bytes::from(output), Bytes::from_static(b"retained"));
}
