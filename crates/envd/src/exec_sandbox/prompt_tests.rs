//! What a prompt asks for: every entry an approval opens is named, and nothing
//! that the command does not touch is asked for.

use std::{
	fs,
	os::unix::fs::symlink,
	path::{Path, PathBuf},
};

use omp_core::{Str, sf};
use tempfile::TempDir;

use super::{ApprovedPathScope, ExecSandbox, SandboxDenialFact, tests::run_in_session};
use crate::exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings};

/// A workspace and a directory outside it, which holds a link to the workspace.
struct Tree {
	_root:    TempDir,
	base:     PathBuf,
	ws:       PathBuf,
	settings: SandboxSettings,
}

impl Tree {
	fn new() -> Self {
		let root = tempfile::tempdir().expect("tree");
		let base = fs::canonicalize(root.path()).expect("canonical tree");
		let ws = base.join("ws");
		for directory in ["ws/.git/hooks", "ws/dir", "home/kept"] {
			fs::create_dir_all(base.join(directory)).expect("directories");
		}
		fs::write(base.join("home/kept/file"), "kept").expect("file");
		symlink(base.join("home/kept"), ws.join("out")).expect("link");
		symlink(base.join("home/kept/file"), ws.join("dir/out-file")).expect("link");
		symlink(&ws, base.join("home/proj-link")).expect("link");
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			network_mode: SandboxNetworkMode::Disabled,
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		Self { _root: root, base, ws, settings }
	}

	fn session(&self) -> std::sync::Arc<ExecSandbox> {
		ExecSandbox::with_test_disabled_network(&self.settings, &self.ws)
	}

	fn refused_removal(session: &ExecSandbox, path: &Path) -> Option<ApprovedPathScope> {
		let denied = session
			.file_policy
			.check_remove(path)
			.expect_err("a refused removal");
		session.freeze_amendment(&SandboxDenialFact::RemoveEntry(denied.path))
	}
}

/// `touch .` in the workspace: an approval opens the protected places in it as
/// well, and the prompt says so.
#[test]
fn a_prompt_names_the_protection_it_lifts() {
	let tree = Tree::new();
	let session = tree.session();
	let label = |path: &Path| -> Str {
		let denied = session
			.file_policy
			.check_write(path)
			.expect_err("a refused write");
		session
			.freeze_amendment(&SandboxDenialFact::WritePath(denied.path))
			.expect("an approval is offered")
			.label()
	};
	assert_eq!(
		label(&tree.ws.join(".")),
		sf!("write {} (this also lifts the protection of .agents, .git, .omp)", tree.ws.display())
	);
	// Nothing protected lies below these.
	for path in [tree.ws.join(".git/hooks"), tree.base.join("home/kept")] {
		assert_eq!(label(&path), sf!("write {}", path.display()));
	}
}

/// Removing a link changes the directory it stands in, and nothing where it
/// leads. A write through it is judged by both, as before.
#[test]
fn the_removal_of_a_link_is_judged_by_the_link() {
	let tree = Tree::new();
	let policy = &tree.session().file_policy;
	for link in ["out", "dir/out-file"] {
		let link = tree.ws.join(link);
		assert!(policy.check_remove(&link).is_ok(), "{}", link.display());
		assert!(policy.check_write(&link).is_err(), "{}", link.display());
	}
	for refused in [
		// The directory behind the link, and what lies in it.
		tree.ws.join("out/"),
		tree.ws.join("out/file"),
		tree.base.join("home/proj-link"),
		tree.ws.join(".git"),
		tree.ws.join(".git/hooks"),
		tree.ws.clone(),
		PathBuf::from("/dev/null"),
	] {
		assert!(policy.check_remove(&refused).is_err(), "{}", refused.display());
	}
}

/// `rm ~/proj-link`: the approval is for the link, and opens nothing of the
/// workspace it leads to.
#[test]
fn the_approval_to_remove_a_link_covers_the_link_alone() {
	let tree = Tree::new();
	let session = tree.session();
	let link = tree.base.join("home/proj-link");
	let scope = Tree::refused_removal(&session, &link).expect("an approval is offered");
	assert_eq!(scope.label(), sf!("write {} (the link itself)", link.display()));
	let rerun = session
		.amended_scope(&scope)
		.expect("amended sandbox")
		.expect("a sandbox");
	let policy = &rerun.file_policy;
	assert!(policy.check_remove(&link).is_ok());
	for refused in [
		tree.ws.join(".git"),
		tree.ws.join(".git/hooks"),
		tree.ws.clone(),
		tree.base.join("home/kept"),
		link.join(".git"),
	] {
		assert!(policy.check_remove(&refused).is_err(), "{}", refused.display());
	}
}

/// A link through which a protected location is reached is part of it.
#[test]
fn no_approval_is_offered_for_a_link_above_a_protected_location() {
	let mut tree = Tree::new();
	let link = tree.base.join("home/state");
	symlink(tree.base.join("home/kept"), &link).expect("link");
	tree.settings.protected_write_paths = vec![link.join("grants")];
	assert!(Tree::refused_removal(&tree.session(), &link).is_none());
}

/// The same through a session: `rm` asks for the entry.
#[tokio::test]
async fn live_sandbox_rm_removes_a_workspace_link_that_leads_outside() {
	if !super::hard_link_tests::live_sandbox_available() {
		return;
	}
	let tree = Tree::new();
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(&tree.settings, &tree.ws);
	let (_, output) = run_in_session(&host, &tree.ws, "rm out && rm -r dir && echo it-worked").await;
	assert!(output.contains("it-worked"), "{output}");
	assert!(!tree.ws.join("dir").exists(), "{output}");
	assert!(fs::symlink_metadata(tree.ws.join("out")).is_err(), "{output}");
	assert_eq!(fs::read(tree.base.join("home/kept/file")).expect("file"), b"kept");
	let (_, output) =
		run_in_session(&host, &tree.ws, "rm ../home/proj-link && echo it-worked").await;
	assert!(!output.contains("it-worked"), "{output}");
	assert!(fs::symlink_metadata(tree.base.join("home/proj-link")).is_ok());
}
