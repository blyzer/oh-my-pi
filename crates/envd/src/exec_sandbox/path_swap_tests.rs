//! Entries swapped between the policy's check and the use of what it judged.
//!
//! Each test stops the policy at a named point ([`pause`]), changes the tree as
//! a process in the background could, and lets it go on. Nothing depends on
//! timing, and a test fails when its point is never reached.

use std::{
	cell::Cell,
	collections::BTreeMap,
	fs, io,
	io::{Read as _, Write as _},
	os::unix::fs::symlink,
	path::{Path, PathBuf},
	rc::Rc,
};

use omp_shell::{OpenRequest, PathAccess};
use tempfile::TempDir;

use super::{
	ApprovedPathAccess, ApprovedPathScope, ExecSandbox, FilePolicy, NetworkMode, SandboxDenialFact,
	WriteMode, pause, policy_parts, policy_parts_with_approved_scope,
};
use crate::exec_settings::{ExecSandboxMode, SandboxSettings};

/// A workspace in `home`, and `outside`, which holds the same names. A path
/// that is redirected finds an entry there instead of an error.
struct Tree {
	_root: TempDir,
	base:  PathBuf,
	ws:    PathBuf,
}

impl Tree {
	fn new() -> Self {
		let root = tempfile::tempdir().expect("tree");
		let base = fs::canonicalize(root.path()).expect("canonical tree");
		for (home, content) in [("home", "inside"), ("outside", "secret")] {
			let directory = base.join(home).join("ws/dir/sub");
			fs::create_dir_all(&directory).expect("directories");
			fs::write(directory.join("file"), content).expect("file");
		}
		let ws = base.join("home/ws");
		Self { _root: root, base, ws }
	}

	fn settings() -> SandboxSettings {
		SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		}
	}

	fn policy(&self) -> FilePolicy {
		policy_parts(&Self::settings(), &self.ws, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy
	}

	/// Puts a link to the entry of the same name in `outside` in the place of
	/// `home/{name}`; an empty name stands for `home` itself.
	fn swap(&self, name: &str) -> impl FnOnce() + 'static {
		let inside = join(&self.base.join("home"), name);
		let outside = join(&self.base.join("outside"), name);
		let aside = self.base.join("aside");
		move || {
			fs::rename(&inside, aside).expect("move the judged entry away");
			symlink(outside, inside).expect("put a link in its place");
		}
	}

	/// Every entry in `outside`, with the content of the files.
	fn outside(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
		fn list(directory: &Path, found: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
			for entry in fs::read_dir(directory).expect("list") {
				let path = entry.expect("entry").path();
				if path.is_dir() {
					list(&path, found);
					found.insert(path, None);
				} else {
					let content = fs::read(&path).expect("content");
					found.insert(path, Some(content));
				}
			}
		}
		let mut found = BTreeMap::new();
		list(&self.base.join("outside"), &mut found);
		found
	}
}

fn join(directory: &Path, name: &str) -> PathBuf {
	if name.is_empty() {
		directory.to_path_buf()
	} else {
		directory.join(name)
	}
}

/// Runs `run` and, the first time it reaches `point`, `swap`.
fn swapped<T>(point: &'static str, swap: impl FnOnce() + 'static, run: impl FnOnce() -> T) -> T {
	let reached = Rc::new(Cell::new(false));
	let mut swap = Some(swap);
	let seen = Rc::clone(&reached);
	let result = pause::with(
		Box::new(move |at| {
			if at == point
				&& let Some(swap) = swap.take()
			{
				swap();
				seen.set(true);
			}
		}),
		run,
	);
	assert!(reached.get(), "{point} is never reached");
	result
}

fn amended(
	settings: &SandboxSettings,
	workspace: &Path,
	scope: &ApprovedPathScope,
) -> Result<FilePolicy, omp_sandbox::SandboxError> {
	policy_parts_with_approved_scope(
		settings,
		workspace,
		WriteMode::Scoped,
		NetworkMode::Disabled,
		None,
		None,
		Some(scope),
	)
	.map(|parts| parts.file_policy)
}

/// A file the policy opens is the one it judged: whatever on its path becomes a
/// link afterwards, up to a directory above the workspace, nothing outside is
/// read, changed or created.
#[test]
fn an_open_never_follows_an_entry_swapped_after_the_check() {
	let mut wrong = Vec::new();
	for point in ["open root", "open directory", "open file"] {
		for name in ["ws/dir/sub/file", "ws/dir/sub", "ws/dir", "ws", ""] {
			for access in [
				PathAccess::Read,
				PathAccess::Write,
				PathAccess::Truncate,
				PathAccess::Append,
				PathAccess::ReadWrite,
				PathAccess::CreateNew,
			] {
				let tree = Tree::new();
				let policy = tree.policy();
				let before = tree.outside();
				let file = tree.ws.join(if access == PathAccess::CreateNew {
					"dir/sub/new"
				} else {
					"dir/sub/file"
				});
				let opened = swapped(point, tree.swap(name), || {
					policy.open(&file, OpenRequest { access, create_mode: 0o600 })
				});
				let mut read = String::new();
				if let Ok(mut opened) = opened {
					if matches!(access, PathAccess::Read | PathAccess::ReadWrite) {
						opened.read_to_string(&mut read).expect("read");
					}
					if access != PathAccess::Read {
						opened.write_all(b"changed").expect("write");
					}
				}
				if read.contains("secret") || tree.outside() != before {
					wrong.push(format!("{access:?} with home/{name} swapped at `{point}`"));
				}
			}
		}
	}
	assert!(wrong.is_empty(), "reached outside:\n{}", wrong.join("\n"));
}

/// The control of the test above: without a swap the same opens work.
#[test]
fn an_open_works_when_nothing_is_swapped() {
	let tree = Tree::new();
	let policy = tree.policy();
	let file = tree.ws.join("dir/sub/file");
	for access in [PathAccess::Read, PathAccess::ReadWrite, PathAccess::Append] {
		let mut content = String::new();
		let mut opened = swapped(
			"open file",
			|| {},
			|| policy.open(&file, OpenRequest { access, create_mode: 0o600 }),
		)
		.expect("open");
		if access != PathAccess::Append {
			opened.read_to_string(&mut content).expect("read");
			assert_eq!(content, "inside");
		}
	}
}

/// What the user is asked about is what is approved: a scope whose directory
/// becomes a link while it is captured is not captured with the identity of the
/// place the link leads to.
#[test]
fn an_approval_is_not_captured_through_a_swapped_entry() {
	for name in ["ws/dir/sub/file", "ws/dir/sub", "ws/dir", ""] {
		for access in [ApprovedPathAccess::Read, ApprovedPathAccess::Write] {
			let tree = Tree::new();
			let requested = tree.ws.join("dir/sub/file");
			let captured = swapped("anchor scope", tree.swap(name), || {
				ApprovedPathScope::capture(&requested, access)
			});
			assert!(
				captured.and_then(|scope| scope.verify()).is_err(),
				"home/{name} was swapped, and the approval of {} holds",
				requested.display()
			);
		}
	}
}

/// Between the approval and the rerun, and while the rerun's policy is built,
/// nothing on the approved path can be replaced.
#[test]
fn a_rerun_is_refused_when_its_scope_was_swapped() {
	let settings = Tree::settings();
	for name in ["ws/dir/sub/file", "ws/dir/sub", "ws/dir", ""] {
		for access in [ApprovedPathAccess::Read, ApprovedPathAccess::Write] {
			for point in [None, Some("grant scope")] {
				let tree = Tree::new();
				// Another workspace, so that a swap changes nothing but the scope.
				let workspace = tree.base.join("elsewhere");
				fs::create_dir(&workspace).expect("workspace");
				let scope =
					ApprovedPathScope::capture(&tree.ws.join("dir/sub/file"), access).expect("scope");
				amended(&settings, &workspace, &scope).expect("control: nothing is swapped");
				let rerun = if let Some(point) = point {
					swapped(point, tree.swap(name), || amended(&settings, &workspace, &scope))
				} else {
					tree.swap(name)();
					amended(&settings, &workspace, &scope)
				};
				assert!(rerun.is_err(), "{access:?}: home/{name} was swapped at {point:?}");
			}
		}
	}
}

/// The same for the approval of a link: retargeted, or no link any more.
#[test]
fn an_approved_link_that_changed_is_not_rerun() {
	fn retarget(link: &Path, target: &Path) -> io::Result<()> {
		fs::remove_file(link)?;
		symlink(target, link)
	}
	let settings = Tree::settings();
	for point in ["capture link", "between", "grant scope"] {
		for becomes_file in [false, true] {
			let tree = Tree::new();
			let hooks = tree.ws.join(".git/hooks");
			fs::create_dir_all(&hooks).expect("hooks");
			let link = hooks.join("hook");
			symlink(tree.ws.join("dir/sub/file"), &link).expect("link");
			let session = ExecSandbox::with_test_disabled_network(&settings, &tree.ws);
			let freeze = || {
				session
					.freeze_amendment(&SandboxDenialFact::WritePath(link.clone()))
					.expect("an approval is offered")
			};
			let change = {
				let (link, target) = (link.clone(), tree.base.join("outside/ws/dir/sub/file"));
				move || {
					if becomes_file {
						fs::remove_file(&link).expect("remove the link");
						fs::write(&link, "").expect("a file in its place");
					} else {
						retarget(&link, &target).expect("retarget");
					}
				}
			};
			let rerun = match point {
				"capture link" => {
					let scope = swapped(point, change, freeze);
					amended(&settings, &tree.ws, &scope)
				},
				"between" => {
					let scope = freeze();
					amended(&settings, &tree.ws, &scope).expect("control: nothing is swapped");
					change();
					amended(&settings, &tree.ws, &scope)
				},
				_ => {
					let scope = freeze();
					swapped(point, change, || amended(&settings, &tree.ws, &scope))
				},
			};
			assert!(rerun.is_err(), "changed at `{point}`, into a file: {becomes_file}");
		}
	}
}
