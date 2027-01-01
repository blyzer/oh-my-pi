//! Denied and protected files that have, or could get, another name.
//!
//! Every rule of the sandbox names a path, and so do the kernel policies under
//! it. Two things follow, and the tests here hold both, through the builtins of
//! the shell (`ln`) and through external programs (`/bin/ln`):
//!
//! - From inside, no new hard link to a denied or protected file can be made.
//! - A hard link made before, from outside, is the same file, and is denied as
//!   that. What the shell opens itself is told by device and inode. The kernel
//!   policies know only the names found when they were made; the test whose
//!   name ends in `_today` records what they miss, and is no promise.
//!
//! Nothing denied can be renamed either; `rename_tests` has more of that.

use std::{
	collections::BTreeSet,
	fs,
	os::unix::fs::MetadataExt as _,
	path::{Path, PathBuf},
};

use omp_core::Str;
use tempfile::TempDir;

use super::tests::{run_in_session, run_with_diags};
use crate::exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings};

/// Whether the kernel policy of this platform can run here. A Linux run that
/// sets `OMP_REQUIRE_LIVE_BUBBLEWRAP` fails without it.
pub(super) fn live_sandbox_available() -> bool {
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

/// Another name that exists already is the same file: it reads and writes no
/// more than the denied one, through a builtin, a redirection or a program.
#[tokio::test]
async fn live_sandbox_judges_an_older_link_by_the_file_it_is() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for (file, alias) in DENIED {
		let unreadable = file.ends_with("key");
		for command in [
			"cat A",
			"/bin/cat A",
			"/bin/cat < A",
			"cp A new; cat new",
			"echo changed >> A",
			"echo changed > A",
			"/bin/sh -c 'echo changed >> A'",
			"/bin/sh -c 'echo changed > A'",
			"mv A new; cat new; echo changed > new",
			"/bin/mv A new; /bin/cat new; /bin/sh -c 'echo changed > new'",
			"ln A new; cat new; echo changed > new",
			"/bin/ln A new; /bin/cat new; /bin/sh -c 'echo changed > new'",
		] {
			let tree = Tree::new();
			let script = command.replace('A', alias);
			let (_, output) = tree.run(&script).await;
			let content = fs::read_to_string(tree.ws.join(file)).expect("the denied file stays");
			// A rule against reads says nothing about writes.
			let kept = unreadable || content == "secret\n";
			if (unreadable && output.contains("secret")) || !kept {
				wrong.push(format!("{script}\n{output}"));
			}
		}
	}
	// The control: a file that is not denied keeps all its names, and what is
	// protected from writes only can be read.
	let tree = Tree::new();
	fs::hard_link(tree.ws.join("plain"), tree.ws.join("plain-too")).expect("another name");
	let (worked, output) = tree
		.run(
			"cat alias-hook && /bin/cat alias-hook && echo more >> plain-too && /bin/sh -c 'echo \
			 more >> plain-too' && echo new > plain && cat plain-too && /bin/mv plain-too other && \
			 ln other again",
		)
		.await;
	if !worked || !output.contains("new") {
		wrong.push(format!("an ordinary file with two names\n{output}"));
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A link made from outside while a session is open is known to the next
/// external program. The gap that is left: one outside every writable place is
/// not found, so a program reads the denied file through it, and the session
/// says so. What the shell opens itself is refused also then.
#[tokio::test]
async fn live_sandbox_programs_use_only_a_link_outside_the_searched_places() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for (command, program) in [
		("cat late-key", false),
		("/bin/cat < late-key", false),
		("cat ../away/other", false),
		("echo changed >> late-hook", false),
		("echo changed > late-hook", false),
		("/bin/cat late-key", false),
		("/bin/cat ../away/other", true),
		("/bin/sh -c 'echo changed >> late-hook'", false),
		("env /bin/cat late-key", false),
		("echo late-key | xargs /bin/cat", false),
	] {
		let tree = Tree::new();
		fs::hard_link(tree.ws.join("private/key"), tree.base.join("away/other"))
			.expect("a name outside");
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(&tree.settings(), &tree.ws);
		// The first command makes the shell learn what is denied.
		let script = format!(
			"cat alias-hook > ready; while ! test -e late-key; do sleep 0.01; done; {command}"
		);
		let ws = tree.ws.clone();
		let outside = std::thread::spawn(move || {
			while !ws.join("ready").exists() {
				std::thread::sleep(std::time::Duration::from_millis(5));
			}
			for (file, late) in [(".git/hooks/x", "late-hook"), ("private/key", "late-key")] {
				fs::hard_link(ws.join(file), ws.join(late)).expect("a later name");
			}
		});
		let limit = std::time::Duration::from_secs(60);
		let (_, output, said) = run_with_diags(&host, &tree.ws, &script, limit).await;
		outside.join().expect("the links are made");
		let key = tree.ws.join("private/key");
		if !said.contains(&format!("1 other name of {} not found", key.display())) {
			wrong.push(format!("{command}: the session does not say what is missing: {said}"));
		}
		let hook = fs::read_to_string(tree.ws.join(".git/hooks/x")).expect("the hook");
		if (output.contains("secret") || hook != "secret\n") != program {
			wrong.push(format!("{command}\n{hook}{output}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// With the most names that get a rule, and long ones, a program still starts:
/// the rules fit into the command line. The rest is named in the session.
#[tokio::test]
async fn live_sandbox_starts_programs_with_the_most_names() {
	if !live_sandbox_available() {
		return;
	}
	let tree = Tree::new();
	let directory = tree.ws.join("d".repeat(100));
	fs::create_dir(&directory).expect("directory");
	let name = |number: u32| directory.join(format!("{number:03}{}", "n".repeat(100)));
	for number in 0..700 {
		fs::hard_link(tree.ws.join("private/key"), name(number)).expect("a name");
	}
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(&tree.settings(), &tree.ws);
	let script = format!("/bin/cat plain; /bin/cat {}", name(0).display());
	let limit = std::time::Duration::from_secs(60);
	let (_, output, said) = run_with_diags(&host, &tree.ws, &script, limit).await;
	assert!(output.contains("plain") && !output.contains("secret"), "{output}");
	let told = format!("names of {} not covered", tree.ws.join("private/key").display());
	assert!(said.contains(&told), "{said}");
}

/// What the names cost a command, printed for a report and not judged:
/// `--run-ignored only --no-capture`.
#[test]
#[ignore = "a measurement"]
fn measure_programs_by_names() {
	use super::{ExecSandbox, SandboxConsumer};

	for names in [0, 64, 128, 256, 512] {
		let tree = Tree::new();
		for name in 0..names {
			let name = tree.ws.join(format!("name-{name}"));
			fs::hard_link(tree.ws.join("private/key"), name).expect("a name");
		}
		let sandbox =
			ExecSandbox::compile(&tree.settings(), &tree.ws, true, SandboxConsumer::Session)
				.expect("policy")
				.expect("sandbox");
		let mut times = (0..21)
			.map(|_| {
				let start = std::time::Instant::now();
				let output = sandbox
					.command("/bin/echo".as_ref(), &[])
					.current_dir(&tree.ws)
					.output()
					.expect("starts");
				assert!(output.status.success(), "{output:?}");
				start.elapsed()
			})
			.collect::<Vec<_>>();
		times.sort();
		println!("M {names} names: a program takes {:?}", times[times.len() / 2]);
	}
}

/// A denied file keeps its place: neither it nor a directory above it can be
/// moved, by a builtin or by a program, so no later command finds it under a
/// name the rule does not know.
#[tokio::test]
async fn live_sandbox_renames_no_denied_file_out_of_its_rule() {
	if !live_sandbox_available() {
		return;
	}
	let mut wrong = Vec::new();
	for script in [
		// By its own name the file stays closed: the control.
		"cat private/key",
		"/bin/cat private/key",
		"mv private/key new; cat new",
		"mv private new; cat new/key",
		"/bin/mv private/key new; cat new",
		"/bin/mv private new; cat new/key",
		"echo changed >> nested/deep/locked",
		"mv nested new; echo changed >> new/deep/locked",
		"/bin/mv nested new; echo changed >> new/deep/locked",
		"/bin/mv nested/deep new; echo changed >> new/locked",
		// Backups are renames or links of the file that is replaced.
		"mv -b plain private/key; cat private/key~",
		"cp -b plain private/key; cat private/key~",
		"ln -b plain private/key; cat private/key~",
		"sed -i.bak s/a/b/ private/key; cat private/key.bak",
	] {
		let tree = Tree::new();
		let locked = tree.ws.join("nested/deep/locked");
		let inode = fs::metadata(&locked).expect("locked").ino();
		let (_, output) = tree.run(script).await;
		assert_eq!(fs::metadata(&locked).expect("locked stays").ino(), inode, "{script}");
		let changed = fs::read_to_string(&locked)
			.expect("content")
			.contains("changed");
		if output.contains("secret") || changed {
			wrong.push(format!("{script}\nchanged: {changed}\n{output}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
