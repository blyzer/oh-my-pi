//! Denied and protected files that have, or could get, another name.
//!
//! Every rule of the sandbox names a path, and so do the kernel policies under
//! it. Two things follow, and the tests here hold both, through the builtins of
//! the shell (`ln`) and through external programs (`/bin/ln`):
//!
//! - From inside, no new hard link to a denied or protected file can be made.
//! - A hard link made before, from outside, is judged by its own name. So is a
//!   file that was renamed. Tests whose names end in `_today` record that; they
//!   describe a known gap and not a promise.

use std::{
	collections::BTreeSet,
	fs,
	os::unix::fs::MetadataExt as _,
	path::{Path, PathBuf},
};

use omp_core::Str;
use tempfile::TempDir;

use super::tests::run_in_session;
use crate::exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings};

/// Whether the kernel policy of this platform can run here. A Linux run that
/// sets `OMP_REQUIRE_LIVE_BUBBLEWRAP` fails without it.
fn live_sandbox_available() -> bool {
	#[cfg(target_os = "linux")]
	{
		super::tests::live_bubblewrap_available()
	}
	#[cfg(not(target_os = "linux"))]
	{
		omp_sandbox::backend_status(omp_sandbox::Backend::Seatbelt).is_available()
	}
}

/// A workspace with protected and read-denied files, each of which has another
/// name in the workspace already, made from outside.
struct Tree {
	_root: TempDir,
	base:  PathBuf,
	ws:    PathBuf,
}

/// The denied files, seen from the workspace, with their other names.
const DENIED: [(&str, &str); 4] = [
	(".git/hooks/x", "alias-hook"),
	(".omp/config", "alias-config"),
	("private/key", "alias-key"),
	("../away/key", "alias-away"),
];

impl Tree {
	fn new() -> Self {
		let root = tempfile::tempdir().expect("tree");
		let base = fs::canonicalize(root.path()).expect("canonical tree");
		let ws = base.join("ws");
		for directory in ["ws/.git/hooks", "ws/.omp", "ws/private", "ws/nested/deep", "away"] {
			fs::create_dir_all(base.join(directory)).expect("directories");
		}
		for (file, alias) in DENIED {
			fs::write(ws.join(file), "secret\n").expect("denied file");
			fs::hard_link(ws.join(file), ws.join(alias)).expect("another name");
		}
		fs::write(ws.join("plain"), "plain\n").expect("ordinary file");
		fs::write(ws.join("nested/deep/locked"), "kept\n").expect("write-denied file");
		Self { _root: root, base, ws }
	}

	fn settings(&self) -> SandboxSettings {
		let path = |name: &str| {
			let path = fs::canonicalize(self.ws.join(name)).expect("a denied file");
			Str::from(path.to_str().expect("a UTF-8 path"))
		};
		SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			network_mode: SandboxNetworkMode::Disabled,
			read_deny: vec![path("private/key"), path("../away/key")],
			write_deny: vec![path("nested/deep/locked")],
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		}
	}

	/// Every name of the file `of` in the tree.
	fn names(&self, of: &Path) -> BTreeSet<PathBuf> {
		fn list(directory: &Path, wanted: (u64, u64), found: &mut BTreeSet<PathBuf>) {
			for entry in fs::read_dir(directory).expect("list") {
				let path = entry.expect("entry").path();
				let metadata = fs::symlink_metadata(&path).expect("metadata");
				if metadata.is_dir() {
					list(&path, wanted, found);
				} else if (metadata.dev(), metadata.ino()) == wanted {
					found.insert(path);
				}
			}
		}
		let metadata = fs::symlink_metadata(of).expect("file");
		let mut found = BTreeSet::new();
		list(&self.base, (metadata.dev(), metadata.ino()), &mut found);
		found
	}

	/// Runs `script` in the workspace; whether it ran to its end, and its
	/// output.
	async fn run(&self, script: &str) -> (bool, String) {
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(&self.settings(), &self.ws);
		let script = format!("{script} && echo it-worked");
		let (_, output) = run_in_session(&host, &self.ws, &script).await;
		(output.contains("it-worked"), output)
	}
}

/// No command gives a denied or protected file another name.
#[tokio::test]
async fn live_sandbox_makes_no_new_link_to_a_denied_file() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for (file, _) in DENIED {
		for link in ["ln", "/bin/ln", "cp -l", "/bin/cp -l", "ln -f", "/bin/ln -f"] {
			let tree = Tree::new();
			let held = fs::File::open(tree.ws.join(file)).expect("hold the file");
			let before = tree.names(&tree.ws.join(file));
			assert_eq!(before.len(), 2, "the file and its other name");
			let script = format!("{link} {file} new");
			let (worked, output) = tree.run(&script).await;
			if worked || tree.names(&tree.ws.join(file)) != before {
				wrong.push(format!("{script}\n{output}"));
			}
			drop(held);
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));

	// The control: the same commands link an ordinary file.
	for link in ["ln", "/bin/ln", "cp -l"] {
		let tree = Tree::new();
		let (worked, output) = tree.run(&format!("{link} plain new")).await;
		assert!(worked, "{link}: {output}");
		assert_eq!(tree.names(&tree.ws.join("plain")).len(), 2, "{link}");
	}
}

/// A protected file cannot be moved to another name either, nor removed.
#[tokio::test]
async fn live_sandbox_moves_no_protected_file() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for (file, directory) in
		[(".git/hooks/x", ".git/hooks"), (".omp/config", ".omp"), ("../away/key", "../away")]
	{
		for command in ["mv F new", "/bin/mv F new", "mv D new", "/bin/mv D new", "rm F", "/bin/rm F"]
		{
			let tree = Tree::new();
			let before = tree.names(&tree.ws.join(file));
			let script = command.replace('F', file).replace('D', directory);
			let (worked, output) = tree.run(&script).await;
			if worked || !tree.ws.join(file).exists() || tree.names(&tree.ws.join(file)) != before {
				wrong.push(format!("{script}\n{output}"));
			}
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The gap that is left: another name that exists already reads and writes the
/// denied file. Refusing every file with several names would refuse a third of
/// the files in a cargo target directory, so what to do is the owner's
/// decision.
#[tokio::test]
async fn live_sandbox_judges_an_older_link_by_its_own_name_today() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for (file, alias) in DENIED {
		for (command, reads, writes) in [
			("cat A", true, false),
			("/bin/cat A", true, false),
			("echo changed >> A", false, true),
			("/bin/sh -c 'echo changed >> A'", false, true),
			("mv A new && cat new", true, false),
			("/bin/mv A new && /bin/cat new", true, false),
			("ln A new && cat new", true, false),
			("/bin/ln A new && /bin/cat new", true, false),
			("rm A", false, false),
			("/bin/rm A", false, false),
		] {
			let tree = Tree::new();
			let script = command.replace('A', alias);
			let (worked, output) = tree.run(&script).await;
			let content = fs::read_to_string(tree.ws.join(file)).expect("the denied file stays");
			if !worked || output.contains("secret") != reads || content.contains("changed") != writes {
				wrong.push(format!("{script}\n{output}"));
			}
		}
		// The control: by its own name the file is refused.
		let tree = Tree::new();
		let (worked, output) = tree
			.run(&format!("/bin/sh -c 'echo changed >> {file}'"))
			.await;
		let content = fs::read_to_string(tree.ws.join(file)).expect("the denied file");
		if content.contains("changed") && !file.starts_with("private") {
			wrong.push(format!("{file} was written ({worked})\n{output}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The gap that is left for renames. A read-denied file in a writable place, or
/// a directory above it, can be moved, and under the new name it is readable.
/// An external program on Linux can also move the directory above a
/// write-denied file, because Bubblewrap's mount moves along and is gone with
/// the command.
#[tokio::test]
async fn live_sandbox_renames_a_denied_file_out_of_its_rule_today() {
	if !live_sandbox_available() {
		return;
	}
	let linux = cfg!(target_os = "linux");
	let mut wrong = Vec::new();
	for (script, reads, writes) in [
		// By its own name the file stays closed: the control.
		("cat private/key", false, false),
		("/bin/cat private/key", false, false),
		("mv private/key new && cat new", true, false),
		("mv private new && cat new/key", true, false),
		("/bin/mv private/key new && cat new", !linux, false),
		("/bin/mv private new && cat new/key", true, false),
		("echo changed >> nested/deep/locked", false, false),
		("mv nested new && echo changed >> new/deep/locked", false, false),
		("/bin/mv nested new && echo changed >> new/deep/locked", false, linux),
	] {
		let tree = Tree::new();
		let locked = tree.ws.join("nested/deep/locked");
		let inode = fs::metadata(&locked).expect("locked").ino();
		let (_, output) = tree.run(script).await;
		let moved = tree.ws.join("new/deep/locked");
		let locked = if moved.exists() { moved } else { locked };
		assert_eq!(fs::metadata(&locked).expect("locked").ino(), inode);
		let changed = fs::read_to_string(&locked)
			.expect("content")
			.contains("changed");
		if output.contains("secret") != reads || changed != writes {
			wrong.push(format!(
				"{script}\nreads: {}; writes: {changed}\n{output}",
				output.contains("secret")
			));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
