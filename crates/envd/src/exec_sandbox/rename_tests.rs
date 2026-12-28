//! Renames while the sandbox is on: nothing denied leaves its name, and
//! ordinary work goes on, also right beside what is denied.

use std::{
	fs,
	os::unix::fs::PermissionsExt as _,
	path::{Path, PathBuf},
	process::Command,
};

use omp_core::Str;
use tempfile::TempDir;

use super::{
	hard_link_tests::live_sandbox_available,
	tests::{run_in_session, run_in_session_within},
};
use crate::exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings};

/// `renameat2` and `renameatx_np` have no command of their own everywhere, so
/// this makes the system call: from, to, flags.
const RENAME: &str = r#"
my ($from, $to, $flags) = @ARGV;
my ($number, $here) = $^O eq 'darwin' ? (488, -2)
	: (`uname -m` =~ /x86_64/ ? 316 : 276, -100);
$flags += 0;
my $result = syscall($number, $here, $from, $here, $to, $flags);
print $result == 0 ? "renamed\n" : "refused: $!\n";
"#;

/// Whether the directories above a denied file are part of the workspace for a
/// rename. Bubblewrap before 0.8 has to mount each of them.
fn moves_freely() -> bool {
	if !cfg!(target_os = "linux") {
		return true;
	}
	let help = Command::new("bwrap")
		.arg("--help")
		.output()
		.expect("bwrap runs");
	let free = String::from_utf8_lossy(&help.stdout).contains("--disable-userns");
	if !free {
		eprintln!("this Bubblewrap is too old to pin directories out of view");
	}
	free
}

struct Tree {
	_root:    TempDir,
	ws:       PathBuf,
	settings: SandboxSettings,
}

impl Tree {
	fn new(read_deny: &[&str], write_deny: &[&str]) -> Self {
		let root = tempfile::tempdir().expect("tree");
		let ws = fs::canonicalize(root.path())
			.expect("canonical tree")
			.join("ws");
		fs::create_dir(&ws).expect("workspace");
		fs::write(ws.join("rename.pl"), RENAME).expect("program");
		let deny = |names: &[&str]| {
			names
				.iter()
				.map(|name| {
					let path = ws.join(name);
					fs::create_dir_all(path.parent().expect("a directory")).expect("directories");
					if !path.exists() {
						fs::write(&path, "secret\n").expect("denied file");
					}
					Str::from(path.to_str().expect("a UTF-8 path"))
				})
				.collect::<Vec<_>>()
		};
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			network_mode: SandboxNetworkMode::Disabled,
			read_deny: deny(read_deny),
			write_deny: deny(write_deny),
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		Self { _root: root, ws, settings }
	}

	async fn run(&self, script: &str) -> String {
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(&self.settings, &self.ws);
		run_in_session(&host, &self.ws, script).await.1
	}
}

/// Files move and get names across the directories above a nested denied file
/// as anywhere else, by `git mv` and by the bare system call.
#[tokio::test]
async fn live_sandbox_moves_files_across_directories_above_a_denied_file() {
	if !live_sandbox_available() || !moves_freely() {
		return;
	}
	let tree = Tree::new(&["repo/packages/app/.env"], &[]);
	let script = "set -e; cd repo; r() { /usr/bin/perl ../rename.pl \"$1\" \"$2\" 0; }; git init \
	              -q .; echo a > packages/app/a; echo l > packages/lib; mkdir packages/new; git \
	              add packages/app/a packages/lib; git mv packages/app/a top; git mv top \
	              packages/b; git mv packages/lib packages/app/lib; r packages/b packages/app/b; r \
	              packages/app/b c; r c packages/c; r packages/new new; r new packages/app/new; \
	              /bin/ln packages/c hard; r packages moved; r packages/app moved; echo it-worked";
	let output = tree.run(script).await;
	assert_eq!(output.matches("renamed\n").count(), 5, "{output}");
	assert_eq!(output.matches("refused").count(), 2, "{output}");
	assert!(output.contains("it-worked"), "{output}");
	assert!(tree.ws.join("repo/packages/app/.env").exists());
}

/// What holds those directories in place cannot be left behind: a program gets
/// no namespace of its own there. Without a nested denied file it does.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn live_sandbox_makes_no_user_namespace_beside_a_nested_denied_file() {
	if !live_sandbox_available() {
		return;
	}
	if !moves_freely() {
		return;
	}
	let number = if cfg!(target_arch = "x86_64") {
		272
	} else {
		97
	};
	let script = format!(
		"/usr/bin/perl -e 'print syscall({number}, 0x10020000) == 0 ? \"made\" : \"refused: $!\"'"
	);
	let nested = Tree::new(&["a/b/key"], &[]).run(&script).await;
	assert!(nested.contains("refused"), "{nested}");
	let flat = Tree::new(&["key"], &[]).run(&script).await;
	assert!(flat.contains("made"), "{flat}");
}

/// A denied path that is a link keeps its name too: without the link the rule
/// finds nothing.
#[tokio::test]
async fn live_sandbox_builtins_move_no_denied_link() {
	if !live_sandbox_available() {
		return;
	}
	let mut tree = Tree::new(&[], &[]);
	fs::create_dir_all(tree.ws.join("links")).expect("directory");
	fs::create_dir_all(tree.ws.join("store")).expect("directory");
	fs::write(tree.ws.join("store/key"), "secret").expect("file");
	let link = tree.ws.join("links/key");
	std::os::unix::fs::symlink(tree.ws.join("store/key"), &link).expect("link");
	std::os::unix::fs::symlink("nowhere", tree.ws.join("links/other")).expect("link");
	tree
		.settings
		.read_deny
		.push(Str::from(link.to_str().expect("a UTF-8 path")));
	for script in ["mv links/key moved", "mv links moved", "mv store/key moved"] {
		let output = tree.run(&format!("{script} && echo it-worked")).await;
		assert!(!output.contains("it-worked"), "{script}: {output}");
		assert!(link.is_symlink() && link.exists(), "{script}: {output}");
	}
	let output = tree.run("mv links/other moved && echo it-worked").await;
	assert!(output.contains("it-worked"), "{output}");
}

/// The umask belongs to the session: its builtins and its programs follow it,
/// and the process that runs the shell keeps its own.
#[tokio::test]
async fn live_sandbox_umask_is_the_one_of_the_session() {
	use std::os::unix::fs::MetadataExt as _;

	if !live_sandbox_available() {
		return;
	}
	let tree = Tree::new(&[], &[]);
	let output = tree
		.run("umask 027; umask; mkdir -p one/two; /bin/mkdir three; mkdir -m 777 four; echo x > five")
		.await;
	assert!(output.contains("0027"), "{output}");
	for (name, mode) in
		[("one", 0o750), ("one/two", 0o750), ("three", 0o750), ("four", 0o777), ("five", 0o640)]
	{
		let status = fs::metadata(tree.ws.join(name)).expect("an entry");
		assert_eq!(status.mode() & 0o777, mode, "{name}: {output}");
	}
	let own = tree.ws.join("own");
	fs::create_dir(&own).expect("directory");
	let own = fs::metadata(own).expect("status").mode() & 0o777;
	assert_eq!(own, 0o777 & !omp_shell::process_umask());
}

/// An exchange moves both sides, so a denied entry is refused on either one,
/// and so is a directory above it. Whatever else lies beside it moves.
#[tokio::test]
async fn live_sandbox_exchanges_no_denied_file() {
	if !live_sandbox_available() {
		return;
	}
	let exchange = 2;
	let no_replace = if cfg!(target_os = "linux") { 1 } else { 4 };
	let mut wrong = Vec::new();
	for (from, to, flags, renamed) in [
		("plain", "a/b/key", exchange, false),
		("a/b/key", "plain", exchange, false),
		("other", "a", exchange, false),
		("a", "other", exchange, false),
		("other", "a/b", exchange, false),
		("a/b", "other", exchange, false),
		("other", "c/d", exchange, false),
		("c", "other", exchange, false),
		("a/b/key", "new", no_replace, false),
		("a", "new", 0, false),
		("c/d", "new", 0, false),
		// The control: the same calls beside the denied files.
		("plain", "other/file", exchange, true),
		("a/b/x", "a/b/y", exchange, true),
		("a/b/sub", "a/b/moved", 0, true),
		("a/b/x", "a/b/new", no_replace, true),
		("other", "new", 0, true),
	] {
		let tree = Tree::new(&["a/b/key"], &["c/d/locked"]);
		for directory in ["other", "a/b/sub"] {
			fs::create_dir_all(tree.ws.join(directory)).expect("directory");
		}
		for file in ["plain", "other/file", "a/b/x", "a/b/y"] {
			fs::write(tree.ws.join(file), "plain\n").expect("file");
		}
		let script = format!("/usr/bin/perl rename.pl {from} {to} {flags}");
		let output = tree.run(&script).await;
		let kept = ["a/b/key", "c/d/locked"]
			.iter()
			.all(|file| fs::read(tree.ws.join(file)).is_ok_and(|content| content == b"secret\n"));
		if output.contains("renamed") != renamed || !kept {
			wrong.push(format!("{script}: kept: {kept}\n{output}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `git` in a repository whose hooks are protected and which holds a file that
/// must not be read, so that every directory above both keeps its place.
#[tokio::test]
async fn live_sandbox_git_works_beside_denied_files() {
	if !live_sandbox_available() {
		return;
	}
	// In a directory of its own: `.git` in the workspace itself is protected
	// whole.
	let tree = Tree::new(&["repo/config/key"], &[]);
	let repo = tree.ws.join("repo");
	let git = |arguments: &[&str]| {
		let output = Command::new("git")
			.args(arguments)
			.current_dir(&repo)
			.output()
			.expect("git runs");
		assert!(output.status.success(), "{arguments:?}: {output:?}");
	};
	git(&["init", "-q", "-b", "main"]);
	git(&["config", "user.name", "Test"]);
	git(&["config", "user.email", "test@example.com"]);
	fs::create_dir_all(repo.join(".git/hooks")).expect("hooks");
	fs::write(repo.join(".gitignore"), "config/key\n").expect("ignore");
	let mut settings = tree.settings.clone();
	let hooks = repo.join(".git/hooks");
	settings.write_deny = vec![Str::from(hooks.to_str().expect("a UTF-8 path"))];
	let tree = Tree { settings, ..tree };
	let output = tree
		.run(
			"set -e; cd repo; export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
			mkdir -p src config/more; echo one > src/a; echo one > config/more/b
			git add . ; git commit -qm one; echo step-commit
			git checkout -qb side; git mv config/more/b config/more/c; git mv config/more/c config/b
			git mv src/a src/b; echo two > src/b
			git commit -qam two; echo step-rename
			git checkout -q main; test -f config/more/b; git checkout -q side; test -f src/b; test -f \
			 config/b
			echo step-checkout
			git worktree add -q ../tree main; test -f ../tree/src/a; git worktree remove ../tree
			echo step-worktree
			git stash list; git gc -q --prune=now; git fsck; echo step-gc
			git merge-base main side; git branch -D main; echo step-branch",
		)
		.await;
	for step in ["commit", "rename", "checkout", "worktree", "gc", "branch"] {
		assert!(output.contains(&format!("step-{step}")), "{step}: {output}");
	}
	// The directory that holds a denied file is no file system of its own, so
	// `git mv` out of it works. With an old Bubblewrap it is one, and `mv` copies.
	let output = tree
		.run(
			"cd repo; git mv config/b src/c && echo renamed; test -e config/b && /bin/mv config/b \
			 src/c && git add -A config src && echo copied; test -f src/c && echo arrived",
		)
		.await;
	assert_eq!(output.contains("renamed"), moves_freely(), "{output}");
	assert_eq!(output.contains("copied"), !moves_freely(), "{output}");
	assert!(output.contains("arrived"), "{output}");
	// The control: the rules hold in the same session.
	let output = tree
		.run(
			"cd repo; /bin/sh -c 'echo bad > .git/hooks/x'; /bin/mv .git moved; /bin/mv config moved",
		)
		.await;
	assert!(!hooks.join("x").exists() && !repo.join("moved").exists(), "{output}");
}

/// `cargo build` hard-links and renames in `target`; here with a denied file
/// beside the sources and one in `target` itself.
#[tokio::test]
async fn live_sandbox_cargo_builds_beside_denied_files() {
	if !live_sandbox_available() {
		return;
	}
	let cargo = std::env::var_os("CARGO").expect("cargo runs the tests and names itself");
	let tools = Path::new(&cargo).parent().expect("a directory").display();
	let tree = Tree::new(&["krate/src/key", "krate/target/debug/key"], &[]);
	let krate = tree.ws.join("krate");
	fs::write(
		krate.join("Cargo.toml"),
		"[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[workspace]\n",
	)
	.expect("manifest");
	fs::write(krate.join("src/lib.rs"), "pub fn one() -> u8 { 1 }\n").expect("library");
	fs::write(krate.join("src/main.rs"), "fn main() { println!(\"{}\", probe::one()) }\n")
		.expect("program");
	let script = format!(
		"cd krate; export PATH={tools}:$PATH CARGO_HOME=$PWD/home CARGO_TARGET_DIR=$PWD/target \
		 TMPDIR=$PWD/tmp; mkdir -p tmp; unset RUSTC_WRAPPER RUSTFLAGS CARGO_ENCODED_RUSTFLAGS; for \
		 run in 1 2; do echo \"// $run\" >> src/lib.rs; cargo build --offline 2>&1 && \
		 target/debug/probe && echo built-$run; done"
	);
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(&tree.settings, &tree.ws);
	// Two builds, on a machine that may be busy with others.
	let limit = std::time::Duration::from_secs(300);
	let (_, output) = run_in_session_within(&host, &tree.ws, &script, limit).await;
	assert!(output.contains("built-1") && output.contains("built-2"), "{output}");
}

/// What package managers, editors and people do with names.
#[tokio::test]
async fn live_sandbox_ordinary_renames_work_beside_denied_files() {
	if !live_sandbox_available() {
		return;
	}
	// A file costs macOS far more than Linux, and the number proves nothing there.
	let files = if cfg!(target_os = "macos") { 100 } else { 3000 };
	let mut wrong = Vec::new();
	for (what, script) in [
		(
			"npm replaces a package in one step",
			"/usr/bin/perl rename.pl modules/one modules/.one-old 0; /usr/bin/perl rename.pl \
			 modules/.one-new modules/one 0; test $(cat modules/one/version) = 2",
		),
		(
			"an editor saves beside a denied file",
			"echo new > modules/two/.text.tmp; /usr/bin/perl rename.pl modules/two/.text.tmp \
			 modules/two/text 0; test $(cat modules/two/text) = new",
		),
		("a program moves a large tree", "/bin/mv big moved; test $(ls moved | wc -l) -eq FILES"),
		("a builtin moves a large tree", "mv big moved; test $(ls moved | wc -l) -eq FILES"),
		(
			"a program moves a large tree out of a directory above a denied file",
			"/bin/mv modules/big moved; test $(ls moved | wc -l) -eq FILES; test ! -e modules/big",
		),
		(
			"a builtin moves a large tree out of a directory above a denied file",
			"mv modules/big moved; test $(ls moved | wc -l) -eq FILES; test ! -e modules/big",
		),
		("a directory without a denied file", "/bin/mv modules/one modules/uno; mv modules/uno uno"),
		(
			"a backup",
			// `-b` is an option of GNU only.
			if cfg!(target_os = "macos") {
				"mv modules/two/text modules/two/text~; cp big/1 modules/two/text; test -f \
				 modules/two/text~"
			} else {
				"cp -b big/1 modules/two/text; test -f modules/two/text~"
			},
		),
		("an edit in place with a backup", "sed -i.bak s/old/new/ modules/two/text"),
		(
			"a link beside a denied file",
			"/bin/ln modules/two/text modules/two/link; rm modules/two/link",
		),
		("a directory whose denied file is missing", "mv absent moved; test -d moved"),
	] {
		let mut tree = Tree::new(&["modules/two/key"], &[]);
		let ws = &tree.ws;
		for (file, content) in [
			("modules/one/version", "1"),
			("modules/.one-new/version", "2"),
			("modules/two/text", "old"),
			("absent/other", ""),
		] {
			let path = ws.join(file);
			fs::create_dir_all(path.parent().expect("a directory")).expect("directories");
			fs::write(path, content).expect("file");
		}
		for directory in ["big", "modules/big"] {
			fs::create_dir(ws.join(directory)).expect("directory");
			let files = if script.contains("FILES") { files } else { 2 };
			for file in 0..files {
				fs::write(ws.join(directory).join(file.to_string()), "x").expect("file");
			}
		}
		let missing = ws.join("absent/key");
		if what.contains("missing") {
			tree
				.settings
				.read_deny
				.push(Str::from(missing.to_str().expect("a UTF-8 path")));
		}
		let script = script.replace("FILES", &files.to_string());
		let output = tree.run(&format!("set -e; {script}; echo it-worked")).await;
		if !output.contains("it-worked") || !tree.ws.join("modules/two/key").exists() {
			wrong.push(format!("{what}\n{output}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// An approval to write in a directory lets nothing in it leave its name that
/// must not be read, also for a program.
#[tokio::test]
async fn live_sandbox_an_approved_write_moves_no_read_denied_file() {
	use super::{ApprovedPathAccess, ApprovedPathScope, ExecSandbox, SandboxConsumer};

	if !live_sandbox_available() {
		return;
	}
	let tree = Tree::new(&["open/in/key"], &[]);
	let outside = tree.ws.with_file_name("outside");
	fs::create_dir_all(outside.join("in")).expect("directories");
	fs::write(outside.join("in/key"), "secret\n").expect("denied file");
	fs::write(outside.join("in/plain"), "plain\n").expect("file");
	fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).expect("mode");
	let mut settings = tree.settings.clone();
	settings
		.read_deny
		.push(Str::from(outside.join("in/key").to_str().expect("a UTF-8 path")));
	let session = ExecSandbox::compile(&settings, &tree.ws, false, SandboxConsumer::Session)
		.expect("sandbox")
		.expect("a sandbox");
	let scope = ApprovedPathScope::capture(&outside, ApprovedPathAccess::Write).expect("scope");
	let rerun = session
		.amended_scope(&scope)
		.expect("amended sandbox")
		.expect("a sandbox");
	let run = |script: &str| {
		rerun
			.command("/bin/sh".as_ref(), &["-c".as_ref(), script.as_ref()])
			.current_dir(&outside)
			.output()
			.expect("the command starts")
	};
	let control = run("/bin/mv in/plain in/moved");
	assert!(control.status.success(), "the approval holds: {control:?}");
	for script in ["/bin/mv in moved", "/bin/mv in/key moved"] {
		let output = run(script);
		assert!(!output.status.success(), "{script}: {output:?}");
		let key = fs::read(outside.join("in/key")).expect("the denied file stays");
		assert_eq!(key, b"secret\n", "{script}");
		// `mv` copies between file systems, and can leave the copy of what it saw
		// in the place of the file: nothing.
		for copy in ["moved", "moved/key"] {
			let copied = fs::read(outside.join(copy)).unwrap_or_default();
			assert!(copied.is_empty(), "{script}: {copy} holds {copied:?}");
		}
	}
}
