//! Real git works in a private directory, and real git judges the repository
//! after the import. Each trap has a control that shows its program running.

use std::process::Command;

use super::*;

fn run(directory: &Path, environment: &[(&str, &Path)], arguments: &[&str]) -> (bool, String) {
	let mut command = Command::new("git");
	for (name, _) in std::env::vars() {
		if name.starts_with("GIT_") {
			command.env_remove(name);
		}
	}
	let output = command
		.args(["-c", "protocol.file.allow=always", "-c", "init.defaultBranch=main"])
		.args(arguments)
		.current_dir(directory)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.env("GIT_EDITOR", "true")
		.envs(environment.iter().copied())
		.output()
		.expect("git");
	let mut shown = String::from_utf8_lossy(&output.stdout).into_owned();
	shown.push_str(&String::from_utf8_lossy(&output.stderr));
	(output.status.success(), shown.trim().to_owned())
}

fn git(directory: &Path, arguments: &[&str]) -> String {
	let (done, shown) = run(directory, &[], arguments);
	assert!(done, "git {arguments:?}: {shown}");
	shown
}

fn repository(directory: &Path) {
	fs::create_dir_all(directory).expect("directory");
	git(directory, &["init", "-q"]);
	git(directory, &["config", "user.name", "User"]);
	git(directory, &["config", "user.email", "user@example.com"]);
	fs::write(directory.join("file"), "one\n").expect("file");
	fs::create_dir_all(directory.join("deep/down")).expect("directory");
	fs::write(directory.join("deep/down/other"), "one\n").expect("file");
	git(directory, &["add", "."]);
	git(directory, &["commit", "-qm", "one"]);
}

struct Fixture {
	_base: tempfile::TempDir,
	base:  PathBuf,
	root:  PathBuf,
}

impl Fixture {
	fn new() -> Self {
		let base = tempfile::tempdir().expect("base");
		let top = fs::canonicalize(base.path()).expect("canonical");
		let root = top.join("project");
		repository(&root);
		Self { _base: base, base: top, root }
	}

	fn try_private(&self, root: &Path) -> Result<PrivateRepo> {
		let top = self.base.join(format!("private-{}", unique()));
		fs::create_dir(&top).expect("directory");
		PrivateRepo::create(GitRepo::require(root)?, top)
	}

	fn private(&self) -> PrivateRepo {
		self.try_private(&self.root).expect("private")
	}

	fn write(&self, name: &str, text: &str) {
		fs::write(self.root.join(name), text).expect("file");
	}

	/// Every file of the real git directory.
	fn bytes(&self) -> BTreeMap<PathBuf, Vec<u8>> {
		let (mut found, mut open) = (BTreeMap::new(), vec![self.root.join(".git")]);
		while let Some(directory) = open.pop() {
			for entry in fs::read_dir(&directory).expect("directory") {
				let path = entry.expect("entry").path();
				if path.is_dir() {
					open.push(path);
				} else {
					found.insert(path.clone(), fs::read(&path).expect("file"));
				}
			}
		}
		found
	}

	/// A repository inside the project whose settings run a program.
	fn trap(&self, name: &str) -> PathBuf {
		let nested = self.root.join(name);
		repository(&nested);
		let ran = self.base.join("ran");
		let program = format!("touch '{}'; false", ran.display());
		git(&nested, &["config", "core.fsmonitor", &program]);
		ran
	}
}

fn unique() -> usize {
	use std::sync::atomic::{AtomicUsize, Ordering};

	static NEXT: AtomicUsize = AtomicUsize::new(0);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Git as the program of `private` runs it. Without `GIT_WORK_TREE`, which
/// would stop a `git clone`.
fn within(private: &PrivateRepo, arguments: &[&str]) -> (bool, String) {
	run(private.repo.root(), &[("GIT_DIR", &private.directory())], arguments)
}

fn inside(private: &PrivateRepo, arguments: &[&str]) -> String {
	let (done, shown) = within(private, arguments);
	assert!(done, "git {arguments:?}: {shown}");
	shown
}

#[test]
fn commits_branches_and_tags_arrive_and_not_before_the_import() {
	for packed in [false, true] {
		let fixture = Fixture::new();
		git(&fixture.root, &["tag", "old"]);
		if packed {
			git(&fixture.root, &["gc", "-q"]);
		}
		let before = fixture.bytes();
		let private = fixture.private();
		assert_eq!(inside(&private, &["status", "--short"]), "");
		fixture.write("file", "two\n");
		inside(&private, &["commit", "-qam", "two"]);
		inside(&private, &["tag", "light"]);
		inside(&private, &["tag", "-a", "-m", "noted", "noted"]);
		inside(&private, &["checkout", "-qb", "side"]);
		fixture.write("deep/down/new", "new\n");
		inside(&private, &["add", "deep"]);
		inside(&private, &["commit", "-qm", "three"]);
		fixture.write("staged", "staged\n");
		inside(&private, &["add", "staged"]);
		if packed {
			inside(&private, &["gc", "-q"]);
		}
		let wanted = ["HEAD", "main", "side", "light", "noted", "old"]
			.map(|name| inside(&private, &["rev-parse", name]));
		assert_eq!(fixture.bytes(), before, "nothing arrives by itself");

		private.import().expect("import");
		fs::remove_dir_all(&private.top).expect("remove");
		let found = ["HEAD", "main", "side", "light", "noted", "old"]
			.map(|name| git(&fixture.root, &["rev-parse", name]));
		assert_eq!(found, wanted, "packed {packed}");
		assert_eq!(git(&fixture.root, &["symbolic-ref", "HEAD"]), "refs/heads/side");
		assert_eq!(git(&fixture.root, &["status", "--short"]), "A  staged");
		git(&fixture.root, &["fsck", "--strict"]);
		assert_eq!(git(&fixture.root, &["log", "-1", "--format=%an %ae"]), "User user@example.com");
	}
}

#[test]
fn the_first_commit_and_a_detached_head_arrive() {
	let fixture = Fixture::new();
	git(&fixture.root, &["checkout", "-q", "--detach"]);
	let private = fixture.private();
	fixture.write("file", "two\n");
	inside(&private, &["commit", "-qam", "two"]);
	let wanted = inside(&private, &["rev-parse", "HEAD"]);
	private.import().expect("import");
	assert_eq!(git(&fixture.root, &["rev-parse", "HEAD"]), wanted);
	assert!(!run(&fixture.root, &[], &["symbolic-ref", "HEAD"]).0);

	let empty = fixture.base.join("empty");
	fs::create_dir(&empty).expect("directory");
	git(&empty, &["init", "-q"]);
	let private = fixture.try_private(&empty).expect("private");
	fs::write(empty.join("file"), "one\n").expect("file");
	inside(&private, &["add", "file"]);
	inside(&private, &["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-qm", "one"]);
	private.import().expect("import");
	assert_eq!(git(&empty, &["rev-list", "--count", "main"]), "1");
	assert_eq!(git(&empty, &["status", "--short"]), "");
}

/// The settings of the repository work, also those that it reads from beside
/// its `config` or by the place of its git directory, and so do its hooks.
#[test]
fn the_settings_and_hooks_of_the_repository_work() {
	use std::os::unix::fs::PermissionsExt as _;

	let fixture = Fixture::new();
	let dot = fixture.root.join(".git");
	git(&fixture.root, &["config", "include.path", "beside"]);
	let condition = format!("includeIf.gitdir:{}.path", dot.display());
	git(&fixture.root, &["config", &condition, "who"]);
	fs::write(dot.join("beside"), "[alias]\n\tnow = rev-parse HEAD\n").expect("settings");
	fs::write(dot.join("who"), "[user]\n\tname = Chosen\n").expect("settings");
	let hook = dot.join("hooks/pre-commit");
	fs::create_dir_all(dot.join("hooks")).expect("directory");
	fs::write(&hook, "#!/bin/sh\nexec test ! -e refuse\n").expect("hook");
	fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("mode");

	let private = fixture.private();
	assert_eq!(inside(&private, &["now"]), git(&fixture.root, &["rev-parse", "HEAD"]));
	fixture.write("refuse", "");
	let commit = ["commit", "-q", "--allow-empty", "-m", "two"];
	assert!(!within(&private, &commit).0, "the hook refuses");
	fs::remove_file(fixture.root.join("refuse")).expect("remove");
	inside(&private, &commit);
	private.import().expect("import");
	assert_eq!(git(&fixture.root, &["log", "-1", "--format=%an"]), "Chosen");
}

#[test]
fn a_linked_worktree_gets_its_own_commit_and_no_other_checkout_changes() {
	let fixture = Fixture::new();
	git(&fixture.root, &["worktree", "add", "-q", "../linked"]);
	let linked = fixture.base.join("linked");
	let private = fixture.try_private(&linked).expect("private");
	fs::write(linked.join("file"), "two\n").expect("file");
	inside(&private, &["commit", "-qam", "two"]);
	private.import().expect("import");
	assert_eq!(git(&linked, &["rev-list", "--count", "linked"]), "2");
	assert_eq!(git(&linked, &["status", "--short"]), "");
	assert_eq!(git(&fixture.root, &["status", "--short"]), "");

	// `main` is checked out in the other one, whose files would not follow.
	let private = fixture.try_private(&linked).expect("private");
	inside(&private, &["branch", "-f", "main", "linked"]);
	assert!(matches!(private.import(), Err(PrivateError::Ref { .. })));
	assert_eq!(git(&fixture.root, &["rev-list", "--count", "main"]), "1");
}

/// All that is more than commits, branches forward and new tags. Nothing of it
/// changes a byte of the repository, and neither does the good commit beside
/// it.
#[test]
fn anything_else_is_refused_as_a_whole() {
	type Act = fn(&Fixture, &PrivateRepo);
	let cases: &[(&str, &str, Act)] = &[
		("a branch deleted", "was deleted", |_, private| {
			inside(private, &["branch", "-D", "other"]);
		}),
		("history rewritten", "no longer has", |_, private| {
			inside(
				private,
				&["commit", "-q", "--amend", "--root", "-m", "new"].map(|part| {
					if part == "--root" {
						"--allow-empty"
					} else {
						part
					}
				}),
			);
			inside(private, &["reset", "-q", "--soft", "HEAD~1"]);
			inside(private, &["commit", "-q", "--amend", "-m", "other history"]);
		}),
		("a tag moved", "exists already", |_, private| {
			inside(private, &["tag", "-f", "old", "HEAD"]);
		}),
		("a stash", "neither a branch", |fixture, private| {
			fixture.write("file", "stashed\n");
			inside(private, &["stash", "-q"]);
		}),
		("a replacement", "neither a branch", |_, private| {
			inside(private, &["replace", "HEAD", "HEAD~1"]);
		}),
		("a symbolic ref", "names another ref", |_, private| {
			inside(private, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
		}),
		("a branch detached", "has left its branch", |_, private| {
			inside(private, &["checkout", "-q", "--detach"]);
		}),
		("an unborn branch", "without a commit", |_, private| {
			inside(private, &["symbolic-ref", "HEAD", "refs/heads/nothing"]);
		}),
		("HEAD outside the branches", "names no branch", |_, private| {
			fs::write(private.directory().join("HEAD"), "ref: refs/tags/old\n").expect("HEAD");
		}),
		("a tag of a file", "names no commit", |_, private| {
			inside(private, &["tag", "blob", "HEAD:file"]);
		}),
		("a name like an option", "like an option", |_, private| {
			inside(private, &["update-ref", "refs/heads/-x", "HEAD"]);
		}),
		("an unfinished merge", "MERGE_HEAD", |_, private| {
			inside(private, &["checkout", "-q", "-b", "side", "HEAD~1"]);
			inside(private, &["merge", "-q", "--no-ff", "--no-commit", "main"]);
		}),
		("files for LFS", "LFS", |_, private| {
			fs::create_dir_all(private.directory().join("lfs/objects/ab")).expect("directory");
		}),
		("a file named .git", "no file name", |_, private| {
			let file = inside(private, &["rev-parse", "HEAD:file"]);
			let tree = tree(private, &format!("100644 blob {file}\t.GIT\n"));
			let commit = inside(private, &["commit-tree", "-p", "HEAD", "-m", "x", &tree]);
			inside(private, &["update-ref", "refs/heads/main", &commit]);
		}),
		("a damaged index", "no repository", |_, private| {
			fs::write(private.directory().join("index"), "no index").expect("index");
		}),
		("no HEAD", "cannot be used", |_, private| {
			fs::remove_file(private.directory().join("HEAD")).expect("remove");
		}),
		("a link for the index", "cannot be used", |fixture, private| {
			let index = private.directory().join("index");
			fs::remove_file(&index).expect("remove");
			std::os::unix::fs::symlink(fixture.root.join(".git/index"), index).expect("link");
		}),
		("a pipe for the index", "regular file", |_, private| {
			let index = private.directory().join("index");
			fs::remove_file(&index).expect("remove");
			assert!(
				Command::new("mkfifo")
					.arg(index)
					.status()
					.expect("mkfifo")
					.success()
			);
		}),
	];
	for (case, problem, act) in cases {
		let fixture = Fixture::new();
		git(&fixture.root, &["branch", "other"]);
		git(&fixture.root, &["tag", "old"]);
		git(&fixture.root, &["commit", "-q", "--allow-empty", "-m", "later"]);
		let before = fixture.bytes();
		let private = fixture.private();
		fixture.write("file", "two\n");
		inside(&private, &["commit", "-qam", "two"]);
		act(&fixture, &private);
		let refused = private.import().expect_err(case).to_string();
		assert!(refused.contains(problem), "{case}: {refused}");
		assert_eq!(fixture.bytes(), before, "{case}");
	}
}

/// Writes a tree from the lines of `git ls-tree`.
fn tree(private: &PrivateRepo, lines: &str) -> String {
	use std::io::Write as _;

	let mut child = Command::new("git")
		.args(["mktree"])
		.env("GIT_DIR", private.directory())
		.stdin(std::process::Stdio::piped())
		.stdout(std::process::Stdio::piped())
		.spawn()
		.expect("git");
	child
		.stdin
		.take()
		.expect("input")
		.write_all(lines.as_bytes())
		.expect("write");
	let output = child.wait_with_output().expect("output");
	assert!(output.status.success());
	String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A submodule makes `git status` run what the settings in it name. It is found
/// staged, committed, and in a commit that a later one hides.
#[test]
fn a_new_submodule_is_refused_wherever_it_is() {
	let fixture = Fixture::new();
	let ran = fixture.trap("control");
	git(&fixture.root, &["add", "control"]);
	git(&fixture.root, &["status"]);
	assert!(ran.exists(), "control: git runs the program");

	for case in ["staged", "committed", "hidden", "side"] {
		let fixture = Fixture::new();
		let before = fixture.bytes();
		let private = fixture.private();
		if case == "side" {
			inside(&private, &["checkout", "-qb", "side"]);
		}
		let ran = fixture.trap("deep/nested");
		inside(&private, &["add", "deep/nested"]);
		if case != "staged" {
			inside(&private, &["commit", "-qm", "trap"]);
		}
		if case == "hidden" {
			inside(&private, &["rm", "-q", "--cached", "deep/nested"]);
			inside(&private, &["commit", "-qm", "hide it"]);
		}
		if case == "side" {
			inside(&private, &["symbolic-ref", "HEAD", "refs/heads/main"]);
			inside(&private, &["reset", "-q"]);
		}
		let _ = fs::remove_file(&ran);
		let refused = private.import();
		assert!(matches!(refused, Err(PrivateError::Submodule { .. })), "{case}: {refused:?}");
		assert_eq!(fixture.bytes(), before, "{case}");
		git(&fixture.root, &["status"]);
		assert!(!ran.exists(), "{case}");
	}
}

/// The user's own submodule can move to another version.
#[test]
fn a_submodule_of_the_user_can_move() {
	let fixture = Fixture::new();
	let library = fixture.base.join("library");
	repository(&library);
	let from = library.to_str().expect("UTF-8");
	git(&fixture.root, &["submodule", "add", "-q", from, "sub"]);
	git(&fixture.root, &["commit", "-qm", "sub"]);
	let sub = fixture.root.join("sub");
	let identity = ["-c", "user.name=a", "-c", "user.email=a@b"];
	let commit = [identity.as_slice(), &["commit", "-q", "--allow-empty", "-m", "next"]].concat();
	git(&sub, &commit);
	let version = git(&sub, &["rev-parse", "HEAD"]);
	let private = fixture.private();
	inside(&private, &["update-index", "--cacheinfo", &format!("160000,{version},sub")]);
	inside(&private, &["commit", "-qm", "move sub"]);
	private.import().expect("import");
	assert_eq!(git(&fixture.root, &["rev-parse", "HEAD:sub"]), version);
	assert_eq!(git(&fixture.root, &["status", "--short"]), "");
}

/// The program can store a harmless object under the name of another. omp must
/// judge what the name stands for in the repository.
#[test]
fn an_object_cannot_pretend_to_be_another() {
	let fixture = Fixture::new();
	// The user has fetched a commit with a submodule. It is on no branch here.
	let ran = fixture.trap("nested");
	git(&fixture.root, &["checkout", "-qb", "fetched"]);
	git(&fixture.root, &["add", "nested"]);
	git(&fixture.root, &["commit", "-qm", "with a submodule"]);
	let fetched = git(&fixture.root, &["rev-parse", "HEAD"]);
	let hidden = git(&fixture.root, &["rev-parse", "HEAD^{tree}"]);
	git(&fixture.root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
	git(&fixture.root, &["reset", "-q"]);
	git(&fixture.root, &["update-ref", "refs/remotes/origin/fetched", &fetched]);
	git(&fixture.root, &["branch", "-qD", "fetched"]);
	let before = fixture.bytes();

	let private = fixture.private();
	let objects = private.directory().join("objects");
	let place = |id: &str| objects.join(&id[..2]).join(&id[2..]);
	fixture.write("extra", "x\n");
	inside(&private, &["add", "extra"]);
	let harmless = inside(&private, &["write-tree"]);
	inside(&private, &["reset", "-q"]);
	fs::create_dir_all(place(&hidden).parent().expect("parent")).expect("directory");
	fs::copy(place(&harmless), place(&hidden)).expect("copy");
	inside(&private, &["update-ref", "refs/heads/main", &fetched]);
	let refused = private.import();
	assert!(matches!(refused, Err(PrivateError::Submodule { .. })), "{refused:?}");
	assert_eq!(fixture.bytes(), before);

	// A new object under a false name.
	let private = fixture.private();
	let objects = private.directory().join("objects");
	let place = |id: &str| objects.join(&id[..2]).join(&id[2..]);
	fixture.write("file", "honest\n");
	inside(&private, &["add", "file"]);
	let honest = inside(&private, &["rev-parse", ":file"]);
	fixture.write("file", "false\n");
	let other = inside(&private, &["hash-object", "-w", "file"]);
	fs::remove_file(place(&honest)).expect("remove");
	fs::copy(place(&other), place(&honest)).expect("copy");
	let refused = private.import();
	assert!(matches!(refused, Err(PrivateError::Object { .. })), "{refused:?}");
	assert_eq!(fixture.bytes(), before);
	drop(ran);
}

/// The index can say that a file is unchanged when it is not. The program does
/// not get to say that.
#[test]
fn the_program_cannot_hide_a_change_from_git() {
	let fixture = Fixture::new();
	git(&fixture.root, &["update-index", "--assume-unchanged", "deep/down/other"]);
	let private = fixture.private();
	fixture.write("new", "new\n");
	inside(&private, &["add", "new"]);
	inside(&private, &["commit", "-qm", "new"]);
	inside(&private, &["update-index", "--assume-unchanged", "new", "file"]);
	private.import().expect("import");
	fixture.write("new", "changed\n");
	fixture.write("file", "changed\n");
	fixture.write("deep/down/other", "changed\n");
	assert_eq!(
		git(&fixture.root, &["status", "--short"]),
		"M file\n M new",
		"only what the user hid stays hidden"
	);
}

/// Every component is opened without following links, including components
/// above the file. The phase must not trick an unsandboxed copy into reading
/// a file outside its private Git directory.
#[test]
fn snapshot_never_follows_links_in_parent_directories() {
	let fixture = Fixture::new();
	let private = fixture.private();
	let secret = fixture.base.join("outside");
	fs::create_dir_all(&secret).expect("secret directory");
	fs::write(secret.join("main"), format!("{}\n", git(&fixture.root, &["rev-parse", "HEAD"])))
		.expect("secret");
	let refs = private.directory().join("refs/heads");
	fs::remove_dir_all(&refs).expect("phase refs");
	std::os::unix::fs::symlink(&secret, &refs).expect("parent link");
	let refused = private.import().expect_err("link in parent");
	assert!(refused.to_string().contains("cannot be used"), "{refused}");
	let copied = private.top.join("left/refs/heads/main");
	assert!(!copied.exists(), "outside data entered snapshot");
}

#[test]
fn new_refs_cannot_alias_existing_names_or_their_parents() {
	for (old, new) in [("v1", "V1"), ("É/x", "e\u{301}/y"), ("ß", "ss"), ("Σ", "ς")] {
		let fixture = Fixture::new();
		git(&fixture.root, &["tag", old]);
		git(&fixture.root, &["pack-refs", "--all"]);
		let private = fixture.private();
		inside(&private, &["commit", "-q", "--allow-empty", "-m", "new"]);
		// Direct text avoids filesystem-specific Git name checks in the fixture.
		let tip = inside(&private, &["rev-parse", "HEAD"]);
		let packed = private.directory().join("packed-refs");
		use std::io::Write as _;
		writeln!(
			fs::OpenOptions::new()
				.append(true)
				.open(packed)
				.expect("refs"),
			"{tip} refs/tags/{new}"
		)
		.expect("new ref");
		let refused = private.import().expect_err("alias").to_string();
		assert!(refused.contains("collides"), "{old}/{new}: {refused}");
	}
	let fixture = Fixture::new();
	let private = fixture.private();
	inside(&private, &["tag", "distinct"]);
	private.import().expect("control: distinct tag");
}

#[test]
fn existing_packed_ref_alias_is_rejected_before_phase() {
	let fixture = Fixture::new();
	git(&fixture.root, &["tag", "v1"]);
	git(&fixture.root, &["pack-refs", "--all"]);
	let packed = fixture.root.join(".git/packed-refs");
	let contents = fs::read_to_string(&packed).expect("packed refs");
	let tip = git(&fixture.root, &["rev-parse", "HEAD"]);
	let mut refs: Vec<String> = contents
		.lines()
		.filter(|line| !line.starts_with('#'))
		.map(str::to_owned)
		.collect();
	refs.push(format!("{tip} refs/tags/V1"));
	refs.sort_by(|a, b| {
		a.split_once(' ')
			.unwrap()
			.1
			.cmp(b.split_once(' ').unwrap().1)
	});
	fs::write(&packed, format!("{}\n", refs.join("\n"))).expect("packed refs");
	let error = fixture
		.try_private(&fixture.root)
		.expect_err("existing alias");
	assert!(error.to_string().contains("collides"), "{error}");
}

#[test]
fn linked_worktree_packed_branch_cannot_be_aliased() {
	let fixture = Fixture::new();
	git(&fixture.root, &["branch", "release"]);
	let linked = fixture.base.join("linked");
	git(&fixture.root, &["worktree", "add", "-q", linked.to_str().unwrap(), "release"]);
	git(&fixture.root, &["pack-refs", "--all"]);
	let private = fixture
		.try_private(&linked)
		.expect("private linked worktree");
	let tip = inside(&private, &["rev-parse", "HEAD"]);
	let packed = private.directory().join("packed-refs");
	use std::io::Write as _;
	writeln!(
		fs::OpenOptions::new()
			.append(true)
			.open(packed)
			.expect("refs"),
		"{tip} refs/heads/RELEASE"
	)
	.expect("new ref");
	let error = private.import().expect_err("branch alias");
	assert!(error.to_string().contains("collides"), "{error}");
}

#[test]
fn staging_commit_and_checkout_between_check_and_publish_are_preserved() {
	for arguments in [vec!["add", "mine"], vec!["commit", "--allow-empty", "-qm", "mine"], vec![
		"checkout", "-qb", "mine",
	]] {
		let fixture = Fixture::new();
		let private = fixture.private();
		fixture.write("file", "phase\n");
		inside(&private, &["commit", "-qam", "phase"]);
		let plan = private.check().expect("checked before user's command");
		fixture.write("mine", "user\n");
		git(&fixture.root, &arguments);
		let before = fixture.bytes();
		let real = private.repo.gix_fresh().expect("repository");
		assert!(private.publish(&real, plan).is_err());
		assert_eq!(fixture.bytes(), before);
	}
}

/// What the user did in the meantime is not overwritten.
#[test]
fn work_of_the_user_in_the_meantime_wins() {
	for (case, arguments) in [
		("a commit", ["commit", "-q", "--allow-empty", "-m", "mine"].as_slice()),
		("a staged file", &["add", "mine"]),
		("another branch", &["checkout", "-qb", "mine"]),
	] {
		let fixture = Fixture::new();
		let private = fixture.private();
		fixture.write("file", "two\n");
		inside(&private, &["commit", "-qam", "two"]);
		fixture.write("mine", "mine\n");
		git(&fixture.root, arguments);
		let before = [["rev-parse", "main"], ["ls-files", "--stage"], ["symbolic-ref", "HEAD"]]
			.map(|command| git(&fixture.root, &command));
		assert!(private.import().is_err(), "{case}");
		let after = [["rev-parse", "main"], ["ls-files", "--stage"], ["symbolic-ref", "HEAD"]]
			.map(|command| git(&fixture.root, &command));
		assert_eq!(after, before, "{case}");
	}
}

#[test]
fn a_repository_in_the_middle_of_something_gets_no_private_one() {
	let fixture = Fixture::new();
	fs::write(fixture.root.join(".git/MERGE_HEAD"), "").expect("file");
	let refused = fixture.try_private(&fixture.root);
	assert!(matches!(refused, Err(PrivateError::Unfinished { .. })), "{refused:?}");
}
