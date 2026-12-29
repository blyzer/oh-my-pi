//! User namespaces and the directories above a denied file, on the real kernel.
//! The names start with `live_bubblewrap`, so `just remote-live-bubblewrap`
//! runs these on AMD64 and `just linux-vm` on ARM64.

use std::{fs, path::Path};

use omp_core::Str;

use super::{
	rename_tests::{self, Tree, moves_freely},
	tests::live_bubblewrap_available,
};
use crate::exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings};

/// Numbers of the system calls below, and a way to report one.
const CALLS: &str = r#"
my $x86 = `uname -m` =~ /x86_64/;
my %number = $x86
  ? (unshare => 272, clone => 56, clone3 => 435, setns => 308, mount => 165, umount => 166, rename => 82)
  : (unshare => 97, clone => 220, clone3 => 435, setns => 268, mount => 40, umount => 39);
sub report {
  my ($name, @words) = @_;
  my $result = syscall($number{$name}, @words);
  if ($name =~ /clone/ && $result == 0) { require POSIX; POSIX::_exit(0); }
  print "$name ", $result >= 0 ? "made\n" : "refused: $!\n";
  return $result >= 0;
}
$| = 1;
"#;

/// Every way to a new user namespace, and into another namespace.
const NAMESPACES: &str = r#"
my $user = 0x10000000;
my $words = pack("Q11", $user, 0, 0, 0, 17, 0, 0, 0, 0, 0, 0);
report("clone", $user | 17, 0, 0, 0, 0);
report("clone3", $words, 88);
for my $path ("/proc/self/ns/user", "/proc/1/ns/user", "/proc/self/ns/mnt", "/proc/1/ns/mnt") {
  if (open(my $namespace, "<", $path)) { report("setns", fileno($namespace), 0); }
  else { print "setns refused: $!\n"; }
}
report("unshare", $user | 0x20000);
"#;

/// Tries to leave the mounts behind that hold `$directory` below `$top`: takes
/// them away, then binds the tree elsewhere without and with what is mounted in
/// it, in a namespace of its own when it gets one.
const SHAKE: &str = r#"
my ($top, $directory, $place) = @ARGV;
my ($uid, $gid) = ($> + 0, $) + 0);
if (report("unshare", 0x10020000)) {
  for my $line (["setgroups", "deny"], ["uid_map", "0 $uid 1"], ["gid_map", "0 $gid 1"]) {
    open(my $file, ">", "/proc/self/$line->[0]") or next;
    syswrite($file, $line->[1]);
  }
}
my ($none, $root, $pins) = ("none", "/", "/dev/.omp-pins");
report("mount", $none, $root, 0, 0x44000, 0);
for my $path ("$top/$directory", $pins, $top) { report("umount", $path, 2); }
sub try {
  print rename("$_[0]/$directory", "$_[0]/gone") ? "SHAKEN\n" : "held: $!\n";
  if (open(my $file, "<", "$_[0]/key")) { print "read: ", <$file>, "\n"; }
}
try($top);
for my $flags (0x1000, 0x5000) {
  if (report("mount", $top, $place, 0, $flags, 0)) { try($place); report("umount", $place, 2); }
}
if (opendir(my $list, $pins)) { for (readdir($list)) { print "seen: $_\n" unless /^\.\.?$/; } }
print open(my $new, ">", "$pins/new") ? "SEEN\n" : "covered\n";
print "finished\n";
"#;

fn program(workspace: &Path, body: &str) {
	fs::write(workspace.join("try.pl"), format!("{CALLS}{body}")).expect("program");
}

#[tokio::test]
async fn live_bubblewrap_refuses_every_way_to_a_user_namespace_beside_a_nested_denied_file() {
	if !live_bubblewrap_available() || !moves_freely() {
		return;
	}
	let nested = Tree::new(&["a/b/key"], &[]);
	program(nested.workspace(), NAMESPACES);
	let output = nested.run("/usr/bin/perl try.pl").await;
	assert_eq!(output.matches(" refused").count(), 7, "{output}");
	assert!(!output.contains("made"), "{output}");

	// The control: beside a file at the top the same program gets one each way.
	let flat = Tree::new(&["key"], &[]);
	program(flat.workspace(), NAMESPACES);
	let output = flat.run("/usr/bin/perl try.pl").await;
	for way in ["clone made", "unshare made"] {
		assert!(output.contains(way), "{output}");
	}
}

#[tokio::test]
async fn live_bubblewrap_pins_are_neither_shaken_off_nor_seen() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["above/deep/key"], &[]);
	let workspace = tree.workspace();
	program(workspace, SHAKE);
	fs::create_dir(workspace.join("place")).expect("place");
	let script = format!("/usr/bin/perl try.pl {} above place", workspace.display());
	let output = tree.run(&script).await;
	assert!(output.contains("finished") && output.contains("held: "), "{output}");
	assert!(output.contains("covered") && !output.contains("seen: "), "{output}");
	assert!(!output.contains("SHAKEN") && !output.contains("SEEN"), "{output}");
	assert!(workspace.join("above/deep/key").exists(), "{output}");
}

/// What covers a denied file cannot be taken off or left behind in a namespace
/// of its own either, so allowing one costs no protection there.
#[tokio::test]
async fn live_bubblewrap_a_denied_file_stays_covered_in_a_namespace_of_its_own() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["key"], &[]);
	let workspace = tree.workspace();
	program(workspace, SHAKE);
	fs::create_dir(workspace.join("place")).expect("place");
	let script = format!(
		"/usr/bin/perl try.pl {ws} key place; /usr/bin/perl try.pl {ws} key place | /bin/grep -c \
		 read",
		ws = workspace.display()
	);
	let output = tree.run(&script).await;
	assert!(output.contains("unshare made") && output.contains("finished"), "{output}");
	assert!(!output.contains("secret") && !output.contains("SHAKEN"), "{output}");
	assert!(workspace.join("key").exists(), "{output}");
}

#[tokio::test]
async fn live_bubblewrap_a_nested_denied_file_stays_unreadable_and_in_its_place() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["above/deep/key"], &[]);
	// Each in a session of its own: a rule must still find its file in the next.
	for script in [
		"/bin/cat above/deep/key",
		"/bin/cp above/deep/key copy && /bin/cat copy",
		"/bin/ln above/deep/key hard && /bin/cat hard",
		"/bin/mv above/deep/key top; /bin/cat top",
		"/bin/mv above/deep top; /bin/cat top/key",
		"/bin/mv above top; /bin/cat top/deep/key",
		"/bin/sh -c 'cd above/deep; exec /bin/cat key'",
	] {
		let output = tree.run(&format!("{script}; echo finished")).await;
		assert!(output.contains("finished"), "{script}: {output}");
		assert!(!output.contains("secret"), "{script}: {output}");
		let kept = fs::read_to_string(tree.workspace().join("above/deep/key"));
		assert_eq!(kept.expect("still there"), "secret\n", "{script}");
	}
}

#[tokio::test]
async fn live_bubblewrap_child_processes_work_beside_a_nested_denied_file() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["above/deep/key"], &[]);
	let output = tree
		.run(
			"set -e; /bin/sh -c 'for i in 1 2 3; do (echo $i > above/$i) & done; wait'
			/bin/cat above/1 above/2 above/3 | /usr/bin/sort -r | /usr/bin/tr '\\n' '-'; echo
			echo above/1 above/2 | /usr/bin/xargs -n1 -P2 /bin/cat | /usr/bin/wc -l
			/usr/bin/perl -e 'my $pid = fork; exit 7 unless $pid; waitpid $pid, 0; print $? >> 8, \"\\n\"'
			echo it-worked",
		)
		.await;
	for expected in ["3-2-1-", "2", "7", "it-worked"] {
		assert!(output.contains(expected), "{expected}: {output}");
	}
}

#[test]
fn live_bubblewrap_git_works_beside_denied_files() {
	rename_tests::live_sandbox_git_works_beside_denied_files();
}

#[test]
fn live_bubblewrap_cargo_builds_beside_denied_files() {
	rename_tests::live_sandbox_cargo_builds_beside_denied_files();
}

#[test]
fn live_bubblewrap_files_move_across_directories_above_a_denied_file() {
	rename_tests::live_sandbox_moves_files_across_directories_above_a_denied_file();
}

#[test]
fn live_bubblewrap_programs_move_no_denied_link() {
	rename_tests::live_sandbox_programs_move_no_denied_link();
}

/// A program that needs a namespace of its own fails, and the session says why,
/// which path is the reason and what the user can do.
#[tokio::test]
async fn live_bubblewrap_a_refused_namespace_is_explained() {
	const EXPLAINED: &str = "could not create a user namespace";

	if !live_bubblewrap_available() || !moves_freely() {
		return;
	}
	let nested = Tree::new(&["a/b/key"], &[]);
	let flat = Tree::new(&["key"], &[]);
	for script in [
		"/usr/bin/unshare -U /bin/true",
		"bwrap --unshare-all --ro-bind / / /bin/true",
		// What Chromium and Podman print.
		"/bin/sh -c 'echo \"FATAL:zygote_host_impl_linux.cc No usable sandbox! Update\" >&2; exit 1'",
		"/bin/sh -c 'echo \"cannot clone: No space left on device\" >&2; exit 125'",
	] {
		let (output, said) = nested.run_told(script).await;
		assert_eq!(said.matches(EXPLAINED).count(), 1, "{script}: {said}{output}");
		let path = nested.workspace().join("a/b/key").display().to_string();
		for part in [path.as_str(), "Nothing was weakened", "run the program outside omp"] {
			assert!(said.contains(part), "{part}: {said}");
		}
	}
	let (_, said) = nested.run_told("/bin/false; echo other trouble >&2").await;
	assert!(!said.contains(EXPLAINED), "{said}");
	// A command that succeeds needs no reason, whatever it printed.
	fs::write(nested.workspace().join("log"), "No usable sandbox! Update\n").expect("log");
	for script in [
		"/bin/grep usable log >&2",
		"/bin/cat log >&2; echo usable",
		"/usr/bin/unshare -U /bin/true || echo usable",
	] {
		let (output, said) = nested.run_told(script).await;
		assert!(output.contains("usable"), "{script}: {output}");
		assert!(!said.contains(EXPLAINED), "{script}: {said}");
	}
	let (output, said) = flat
		.run_told("/usr/bin/unshare -U /bin/true && echo it-worked")
		.await;
	assert!(output.contains("it-worked") && !said.contains(EXPLAINED), "{output}{said}");
}

/// What the document server may not check is said in the session, once.
#[tokio::test]
async fn live_bubblewrap_the_document_note_reaches_the_session() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["key"], &[]);
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(tree.settings(), tree.workspace());
	host.set_document_note(Some(Str::new_static("renames may not be checked")));
	let limit = std::time::Duration::from_secs(30);
	let (_, output, said) =
		super::tests::run_with_diags(&host, tree.workspace(), "echo ran", limit).await;
	assert!(output.contains("ran"), "{output}");
	assert_eq!(said.matches("renames may not be checked").count(), 1, "{said}");
}

/// Another name of a file that only omp's own rules protect takes no namespaces
/// away either, however deep it lies, and is protected all the same. When a
/// rule of the user denies the file too, it is the user's.
#[tokio::test]
async fn live_bubblewrap_a_name_of_a_file_omp_protects_leaves_user_namespaces() {
	if !live_bubblewrap_available() || !moves_freely() {
		return;
	}
	for by_user in [false, true] {
		let tree = Tree::new(&[], if by_user { &["key"] } else { &[] });
		let workspace = tree.workspace();
		for directory in [".git/hooks", "a/b", "place"] {
			fs::create_dir_all(workspace.join(directory)).expect("directory");
		}
		let hook = workspace.join(".git/hooks/x");
		if by_user {
			fs::hard_link(workspace.join("key"), &hook).expect("hook");
		} else {
			fs::write(&hook, "secret\n").expect("hook");
		}
		fs::hard_link(&hook, workspace.join("a/b/x")).expect("another name");
		program(workspace, SHAKE);
		let script = format!(
			"/usr/bin/perl try.pl {} a place; /bin/sh -c 'echo changed >> a/b/x'; /bin/mv a moved; \
			 echo ended",
			workspace.display()
		);
		let output = tree.run(&script).await;
		assert!(output.contains("finished") && output.contains("ended"), "{output}");
		assert_eq!(output.contains("unshare made"), !by_user, "by the user: {by_user}: {output}");
		assert!(!output.contains("SHAKEN"), "by the user: {by_user}: {output}");
		let kept = fs::read_to_string(workspace.join("a/b/x")).expect("still there");
		assert_eq!(kept, "secret\n", "by the user: {by_user}: {output}");
	}
}

/// The tests here print many small lines and look at the last one.
#[tokio::test]
async fn live_bubblewrap_the_end_of_many_small_writes_arrives() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&[], &[]);
	let script = "/usr/bin/perl -e '$| = 1; for (1..300) { print \"line $_\\n\"; select(undef, \
	              undef, undef, 0.001); }'; echo ended";
	let expected = (1..=300)
		.map(|line| format!("line {line}\n"))
		.collect::<String>();
	assert_eq!(tree.run(script).await, format!("{expected}ended\n"));
}

/// omp's own rules take no namespaces away, wherever the workspace lies, and
/// hold all the same, also against a program with a namespace of its own.
#[tokio::test]
async fn live_bubblewrap_default_rules_leave_user_namespaces() {
	if !live_bubblewrap_available() {
		return;
	}
	let home = std::env::var_os("HOME").expect("a home");
	for (place, configured) in
		[(Path::new("/tmp"), false), (Path::new(&home), false), (Path::new("/tmp"), true)]
	{
		let base = tempfile::tempdir_in(place).expect("tree");
		let base = fs::canonicalize(base.path())
			.map(|path| (base, path))
			.expect("canonical tree");
		let (_kept, base) = base;
		let workspace = base.join("a/repo");
		fs::create_dir_all(workspace.join(".git/hooks")).expect("repository");
		fs::create_dir_all(workspace.join("state/omp")).expect("state");
		fs::create_dir(base.join("place")).expect("place");
		program(&workspace, SHAKE);
		let mut settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			network_mode: SandboxNetworkMode::Disabled,
			..SandboxSettings::default()
		};
		// A location the host protects, below a directory of the workspace.
		settings
			.protected_write_paths
			.push(workspace.join("state/omp"));
		if configured {
			settings.exclude_slash_tmp = true;
			settings.exclude_tmpdir = true;
			settings.writable_roots = vec![Str::from(base.to_str().expect("a UTF-8 path"))];
		}
		let host = crate::exec::ExecHost::new();
		host.configure_sandbox(&settings, &workspace);
		let script = format!(
			"/usr/bin/perl try.pl {base} a {base}/place; /usr/bin/perl try.pl {ws} state {base}/place
			/bin/mv {base}/a {base}/moved; /bin/mv .git moved; /bin/mv state moved
			/bin/sh -c 'echo x > .git/hooks/x; echo x > state/omp/x'; echo ended",
			base = base.display(),
			ws = workspace.display(),
		);
		let (_, output) = super::tests::run_in_session(&host, &workspace, &script).await;
		let at = format!("{} {configured}: {output}", place.display());
		assert!(output.contains("ended"), "{at}");
		assert_eq!(output.matches("unshare made").count(), 2, "{at}");
		assert!(!output.contains("SHAKEN"), "{at}");
		for kept in [".git/hooks", "state/omp"] {
			assert!(workspace.join(kept).is_dir(), "{at}");
			assert!(!workspace.join(kept).join("x").exists(), "{at}");
		}
	}
}
