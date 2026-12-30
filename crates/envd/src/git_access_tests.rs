//! What a commit opens, what omp puts in place for the sandbox, and what it
//! takes back. Git itself says whether a trap works: each has a control that
//! shows the program running.

use std::{collections::BTreeMap, process::Command};

use super::*;

/// Git as the user runs it, without the settings of this machine.
pub fn git(directory: &Path, arguments: &[&str]) -> (bool, String) {
	let output = Command::new("git")
		.args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
		.args(["-c", "protocol.file.allow=always", "-c", "init.defaultBranch=main"])
		.args(arguments)
		.current_dir(directory)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.output()
		.expect("git");
	let mut shown = String::from_utf8_lossy(&output.stdout).into_owned();
	shown.push_str(&String::from_utf8_lossy(&output.stderr));
	(output.status.success(), shown)
}

fn done(directory: &Path, arguments: &[&str]) -> String {
	let (done, shown) = git(directory, arguments);
	assert!(done, "git {arguments:?}: {shown}");
	shown
}

/// Makes `directory` a repository with one commit.
pub fn repository(directory: &Path) {
	fs::create_dir_all(directory).expect("directory");
	done(directory, &["init", "-q"]);
	fs::write(directory.join("file"), "one\n").expect("file");
	done(directory, &["add", "file"]);
	done(directory, &["commit", "-qm", "one"]);
}

struct Fixture {
	_base: tempfile::TempDir,
	root:  PathBuf,
	state: PathBuf,
}

impl Fixture {
	fn new() -> Self {
		let base = tempfile::tempdir().expect("base");
		let top = fs::canonicalize(base.path()).expect("canonical");
		let (root, state) = (top.join("project"), top.join("state"));
		fs::create_dir(&state).expect("state");
		repository(&root);
		Self { _base: base, root, state }
	}

	fn hold(&self) -> GitHold {
		GitHold::take(&self.root, &self.root.join(".git"), &self.state).expect("hold")
	}

	/// Every entry of the git directory but its objects.
	fn entries(&self) -> BTreeMap<PathBuf, Vec<u8>> {
		let mut found = BTreeMap::new();
		let mut open = vec![self.root.join(".git")];
		while let Some(directory) = open.pop() {
			for entry in fs::read_dir(&directory).expect("directory") {
				let path = entry.expect("entry").path();
				if path.is_dir() && !path.ends_with("objects") {
					open.push(path.clone());
				}
				found.insert(path.clone(), fs::read(&path).unwrap_or_default());
			}
		}
		found
	}
}

/// A nested repository whose settings run a program, staged as a submodule.
fn trap(root: &Path, name: &str, ran: &Path) {
	let nested = root.join(name);
	repository(&nested);
	let program = format!("touch '{}'; false", ran.display());
	done(&nested, &["config", "core.fsmonitor", &program]);
	done(root, &["add", name]);
	let _ = fs::remove_file(ran);
}

#[test]
fn a_commit_opens_the_history_and_not_what_runs_programs() {
	let fixture = Fixture::new();
	let dot = fixture.root.join(".git");
	let access = GitAccess::of(&fixture.root).expect("access");
	assert_eq!(access.directory(), dot);
	for open in ["index.lock", "HEAD", "COMMIT_EDITMSG", "objects/ab/cd", "refs/heads/main.lock"] {
		assert!(access.opens(&dot.join(open)), "{open}");
	}
	for closed in [
		"hooks/pre-commit",
		"config",
		"config.worktree",
		"commondir",
		"info/attributes",
		"modules/sub/config",
		"modules/sub/hooks/pre-commit",
		"worktrees/other/config.worktree",
		"worktrees/other/commondir",
		"remotes/origin",
		"branches/origin",
	] {
		assert!(!access.opens(&dot.join(closed)), "{closed}");
	}
	assert!(!access.opens(&fixture.root.join("file")), "the checkout is no part of it");
}

/// A linked worktree commits into the repository it shares, without the
/// settings, the hooks and the other checkouts there.
#[test]
fn a_linked_worktree_opens_only_what_its_own_commit_writes() {
	let fixture = Fixture::new();
	let shared = fixture.root.join(".git");
	for name in ["linked", "other"] {
		done(&fixture.root, &["worktree", "add", "-q", &format!("../{name}")]);
	}
	let linked = fixture.root.with_file_name("linked");
	let own = shared.join("worktrees/linked");
	let access = GitAccess::of(&linked).expect("access");
	assert_eq!(access.directory(), own);
	for open in ["worktrees/linked/index.lock", "objects/ab/cd", "refs/heads/linked", "logs/refs/x"]
	{
		assert!(access.opens(&shared.join(open)), "{open}");
	}
	for closed in [
		"HEAD",
		"index",
		"config",
		"hooks/pre-commit",
		"info/attributes",
		"commondir",
		"worktrees/linked/config.worktree",
		"worktrees/linked/config",
		"worktrees/linked/hooks/pre-commit",
		"worktrees/linked/info/attributes",
		"worktrees/linked/commondir",
		"worktrees/linked/gitdir",
		"worktrees/linked/modules/sub/config",
		"worktrees/other/index",
		"worktrees/new/commondir",
	] {
		assert!(!access.opens(&shared.join(closed)), "{closed}");
	}

	// A `.git` that names the git directory of another checkout.
	fs::write(
		linked.join(".git"),
		format!("gitdir: {}\n", shared.join("worktrees/other").display()),
	)
	.expect("pointer");
	assert!(matches!(GitAccess::of(&linked), Err(GitAccessError::NotOurs { .. })));
}

#[test]
fn a_project_without_a_repository_of_its_own_gets_nothing() {
	let fixture = Fixture::new();
	let inside = fixture.root.join("inside");
	fs::create_dir(&inside).expect("directory");
	assert!(matches!(GitAccess::of(&inside), Err(GitAccessError::Missing)));
	fs::create_dir(inside.join(".git")).expect("directory");
	assert!(matches!(GitAccess::of(&inside), Err(GitAccessError::NotRepository { .. })));
	fs::remove_dir(inside.join(".git")).expect("remove");
	std::os::unix::fs::symlink(fixture.root.join(".git"), inside.join(".git")).expect("link");
	assert!(matches!(GitAccess::of(&inside), Err(GitAccessError::Link { .. })));
	let other = GitHold::take(&fixture.root, &inside.join(".git"), &fixture.state);
	assert!(matches!(other, Err(GitAccessError::Moved { .. })), "{other:?}");
}

/// Bubblewrap covers only what exists. So nothing that must stay closed is
/// missing while the phase runs, git works with it, and nothing stays.
#[test]
fn what_the_sandbox_has_to_cover_exists_only_during_the_phase() {
	let fixture = Fixture::new();
	let dot = fixture.root.join(".git");
	for name in ["hooks", "info"] {
		fs::remove_dir_all(dot.join(name)).expect("template directory");
	}
	let before = fixture.entries();
	let hold = fixture.hold();
	if cfg!(target_os = "linux") {
		for path in hold.access().closed() {
			assert!(path.exists(), "{}", path.display());
		}
		fs::remove_dir(dot.join("hooks")).expect("remove");
		assert!(hold.access().verify().is_err(), "no sandbox without its mount points");
		fs::create_dir(dot.join("hooks")).expect("hooks");
	}
	hold.access().verify().expect("control");
	fs::write(fixture.root.join("file"), "two\n").expect("file");
	assert!(done(&fixture.root, &["status", "--short"]).contains("M file"));
	assert!(done(&fixture.root, &["status"]).starts_with("On branch main"));
	done(&fixture.root, &["stash", "-q"]);
	done(&fixture.root, &["stash", "drop", "-q"]);
	done(&fixture.root, &["fsck"]);
	GitRepo::require(&fixture.root)
		.and_then(|repository| repository.head_sha())
		.expect("omp reads it too");
	assert_eq!(hold.settle(), []);
	let after = fixture.entries();
	for path in before.keys().chain(after.keys()) {
		let name = path.strip_prefix(&dot).expect("inside");
		if ["logs", "refs", "index", "ORIG_HEAD"]
			.iter()
			.any(|used| name.starts_with(used))
		{
			continue;
		}
		assert_eq!(before.contains_key(path), after.contains_key(path), "{}", name.display());
	}
}

/// A run that was killed leaves a file that says "here". Git works with it,
/// and the next phase removes it.
#[cfg(target_os = "linux")]
#[test]
fn what_a_killed_run_left_is_removed_by_the_next() {
	let fixture = Fixture::new();
	let link = fixture.root.join(".git/commondir");
	fs::write(&link, COMMON_HERE).expect("left behind");
	done(&fixture.root, &["status"]);
	assert_eq!(fixture.hold().settle(), []);
	assert!(!link.exists());
}

/// Without a hold the staged repository runs its program on `git status`. The
/// hold takes it back, also out of a commit that the phase checked out.
#[test]
fn a_submodule_that_a_phase_adds_is_taken_back() {
	let fixture = Fixture::new();
	let ran = fixture.state.join("ran");
	trap(&fixture.root, "control", &ran);
	done(&fixture.root, &["status"]);
	assert!(ran.exists(), "control: git runs the program");
	done(&fixture.root, &["rm", "-qf", "--cached", "control"]);
	fs::remove_dir_all(fixture.root.join("control")).expect("remove");

	for committed in [false, true] {
		let hold = fixture.hold();
		trap(&fixture.root, "nested", &ran);
		if committed {
			done(&fixture.root, &["commit", "-qm", "trap"]);
		}
		let _ = fs::remove_file(&ran);
		let seized = hold.settle();
		assert_eq!(seized.len(), 1, "{seized:?}");
		assert_eq!(seized[0].path, fixture.root.join("nested"));
		let aside = seized[0].moved_to.clone().expect("moved");
		assert!(aside.join("config").is_file(), "nothing is lost");
		let index = done(&fixture.root, &["ls-files", "--stage"]);
		assert!(index.contains("file") && !index.contains("nested"), "{index}");
		for command in [["status"].as_slice(), &["diff"], &["reset", "-q", "--hard"], &["status"]] {
			done(&fixture.root, command);
			assert!(!ran.exists(), "committed {committed}: git {command:?} ran the program");
		}
		fs::remove_dir_all(fixture.root.join("nested")).expect("remove");
	}
}

/// The branch that a phase leaves can hold the trap too, although neither the
/// index nor `HEAD` does.
#[test]
fn a_submodule_on_another_branch_is_found() {
	let fixture = Fixture::new();
	let ran = fixture.state.join("ran");
	let hold = fixture.hold();
	done(&fixture.root, &["checkout", "-qb", "side"]);
	trap(&fixture.root, "nested", &ran);
	done(&fixture.root, &["commit", "-qm", "trap"]);
	fs::rename(fixture.root.join("nested/.git"), fixture.state.join("kept")).expect("move");
	done(&fixture.root, &["checkout", "-qf", "main"]);
	fs::create_dir_all(fixture.root.join("nested")).expect("directory");
	fs::rename(fixture.state.join("kept"), fixture.root.join("nested/.git")).expect("move");
	let seized = hold.settle();
	assert_eq!(seized.len(), 1, "{seized:?}");
	let _ = fs::remove_file(&ran);
	done(&fixture.root, &["checkout", "-qf", "side"]);
	done(&fixture.root, &["status"]);
	assert!(!ran.exists());
}

/// A submodule that the user has stays usable: its `.git` is closed for the
/// phase, and a commit that moves it to another version is an ordinary one.
#[test]
fn a_submodule_of_the_user_is_closed_and_stays() {
	let fixture = Fixture::new();
	let library = fixture.state.join("library");
	repository(&library);
	let from = library.to_str().expect("UTF-8");
	done(&fixture.root, &["submodule", "add", "-q", from, "sub"]);
	done(&fixture.root, &["commit", "-qm", "sub"]);
	let sub = fixture.root.join("sub");
	let hold = fixture.hold();
	assert!(hold.access().closed().contains(&sub.join(".git")), "{hold:?}");
	assert!(
		!hold
			.access()
			.opens(&fixture.root.join(".git/modules/sub/config"))
	);
	fs::write(sub.join("file"), "two\n").expect("file");
	done(&sub, &["commit", "-qam", "two"]);
	done(&fixture.root, &["commit", "-qam", "move sub"]);
	assert_eq!(hold.settle(), []);
	assert!(sub.join(".git").exists());
	assert_eq!(done(&fixture.root, &["status", "--short"]), "");
}

/// Linux lets a command move the directory above a closed `.git`. What then
/// stands in its place is no submodule of the user, at any depth, and also
/// where one was not checked out.
#[test]
fn a_repository_in_the_place_of_a_submodule_is_taken_back() {
	let fixture = Fixture::new();
	let (library, deep) = (fixture.state.join("library"), fixture.state.join("deep"));
	repository(&deep);
	repository(&library);
	done(&library, &["submodule", "add", "-q", deep.to_str().expect("UTF-8"), "deep"]);
	done(&library, &["commit", "-qm", "deep"]);
	for name in ["sub", "unused"] {
		done(&fixture.root, &["submodule", "add", "-q", library.to_str().expect("UTF-8"), name]);
	}
	done(&fixture.root, &["submodule", "update", "-q", "--init", "--recursive", "sub"]);
	done(&fixture.root, &["commit", "-qm", "sub"]);
	done(&fixture.root, &["submodule", "deinit", "-q", "-f", "unused"]);
	let ran = fixture.state.join("ran");
	let program = format!("touch '{}'; false", ran.display());

	for name in ["sub", "sub/deep", "unused"] {
		let place = fixture.root.join(name);
		let kept = fixture.state.join("kept");
		for held in [false, true] {
			let hold = held.then(|| fixture.hold());
			fs::rename(&place, &kept).expect("move");
			repository(&place);
			done(&place, &["config", "core.fsmonitor", &program]);
			let _ = fs::remove_file(&ran);
			let seized = hold.map(GitHold::settle).unwrap_or_default();
			assert_eq!(!seized.is_empty(), held, "{name}: {seized:?}");
			let _ = git(&fixture.root, &["status"]);
			assert_eq!(ran.exists(), !held, "{name}, held {held}");
			fs::remove_dir_all(&place).expect("remove");
			fs::rename(&kept, &place).expect("move");
		}
	}
}

/// `git rebase --continue` runs the commands of an unfinished rebase.
#[test]
fn unfinished_steps_that_a_phase_leaves_are_taken_back() {
	let fixture = Fixture::new();
	let ran = fixture.state.join("ran");
	fs::write(fixture.root.join("file"), "two\n").expect("file");
	done(&fixture.root, &["commit", "-qam", "two"]);
	let stop = ["-c", "sequence.editor=true", "rebase", "-q", "-i", "-x", "false", "HEAD~1"];
	let steps = fixture.root.join(".git/rebase-merge");
	for held in [false, true] {
		let hold = held.then(|| fixture.hold());
		let _ = git(&fixture.root, &stop);
		fs::write(steps.join("git-rebase-todo"), format!("exec touch '{}'\n", ran.display()))
			.expect("steps");
		let seized = hold.map(GitHold::settle).unwrap_or_default();
		assert_eq!(seized.len(), usize::from(held), "{seized:?}");
		let _ = git(&fixture.root, &["rebase", "--continue"]);
		assert_eq!(ran.exists(), !held, "held {held}");
		let _ = fs::remove_file(&ran);
		done(&fixture.root, &["checkout", "-qf", "main"]);
	}

	// What the user has not finished is closed, and stays.
	let _ = git(&fixture.root, &stop);
	let hold = fixture.hold();
	assert!(hold.access().closed().contains(&steps));
	assert_eq!(hold.settle(), []);
	assert!(steps.is_dir());
}

/// An index that omp cannot read is not one that git should. It does not hide
/// what the commit holds.
#[test]
fn an_unreadable_index_is_set_aside_and_hides_nothing() {
	for damaged in ["", "no index", "DIRC\0\0\0\x02\x7f\0\0\0 and then too little of it"] {
		let fixture = Fixture::new();
		let ran = fixture.state.join("ran");
		let hold = fixture.hold();
		trap(&fixture.root, "nested", &ran);
		done(&fixture.root, &["commit", "-qm", "trap"]);
		fs::write(fixture.root.join(".git/index"), damaged).expect("index");
		let _ = fs::remove_file(&ran);
		let seized = hold.settle();
		let paths = seized
			.iter()
			.map(|one| one.path.clone())
			.collect::<Vec<_>>();
		assert!(paths.contains(&fixture.root.join(".git/index")), "{damaged:?}: {seized:?}");
		assert!(paths.contains(&fixture.root.join("nested")), "{damaged:?}: {seized:?}");
		done(&fixture.root, &["reset", "-q", "--hard"]);
		done(&fixture.root, &["status"]);
		assert!(!ran.exists(), "{damaged:?}");
	}
}

/// omp itself moves nothing outside the project when a link stands on the way
/// to what it takes back.
#[test]
fn what_is_taken_back_is_not_followed_out_of_the_project() {
	let fixture = Fixture::new();
	let elsewhere = fixture.state.join("elsewhere");
	repository(&elsewhere.join("nested"));
	fs::create_dir(fixture.root.join("way")).expect("directory");
	std::os::unix::fs::symlink(&elsewhere, fixture.root.join("way/link")).expect("link");
	let aside = set_aside(&fixture.root, &fixture.root.join("way/link/nested/.git"));
	assert!(elsewhere.join("nested/.git").is_dir());
	assert!(is_link(&aside.expect("the link has moved")));
	assert!(!is_link(&fixture.root.join("way/link")));
}

/// A process that is still there can write after the check.
#[test]
fn a_phase_whose_process_goes_on_does_not_count() {
	let fixture = Fixture::new();
	assert_eq!(fixture.hold().settle(), [], "control");
	let hold = fixture.hold();
	hold.outlived();
	assert_eq!(hold.settle().len(), 1);
}

#[test]
fn one_phase_at_a_time_holds_a_repository() {
	let fixture = Fixture::new();
	let hold = fixture.hold();
	let second = GitHold::take(&fixture.root, &fixture.root.join(".git"), &fixture.state);
	assert!(matches!(second, Err(GitAccessError::Busy)), "{second:?}");
	drop(hold);
	fixture.hold();
}
