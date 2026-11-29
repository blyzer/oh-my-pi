//! Write-deny, symlink-swap and atomic-replace proofs for the opt-in builtins
//! `rmdir`, `chmod` and `sd` (ADR 0054 slice 3).
//!
//! Each command is refused under a write-denied root, and the directory walks
//! (`chmod -R`, `rmdir --parents`) and the atomic replace (`sd`) stay inside
//! the root when a directory is swapped for a link between admission and use.

use std::{
	fs::{self, File},
	io::{self, Read},
	os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use omp_shell::{OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy};

use crate::{
	chmod::Chmod,
	host::{Host, ScopedPathPolicy, run_util_with_policy},
	rmdir::Rmdir,
	sd::Sd,
	support::atomic_write,
};

/// A canonical scratch workspace with an admitted and a write-denied directory.
struct Tree {
	_dir: tempfile::TempDir,
	root: PathBuf,
}

impl Tree {
	fn new() -> Self {
		let dir = tempfile::tempdir().expect("workspace");
		let root = dir.path().canonicalize().expect("canonical workspace");
		fs::create_dir(root.join("allowed")).expect("allowed");
		fs::create_dir(root.join("denied")).expect("denied");
		Self { _dir: dir, root }
	}

	fn policy(&self) -> Arc<ScopedPathPolicy> {
		Arc::new(ScopedPathPolicy::new(self.root.join("allowed")))
	}
}

fn mode_of(path: &Path) -> u32 {
	fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn set_mode(path: &Path, mode: u32) {
	fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set mode");
}

fn temp_names(dir: &Path) -> Vec<String> {
	fs::read_dir(dir)
		.expect("read dir")
		.map(|entry| {
			entry
				.expect("entry")
				.file_name()
				.to_string_lossy()
				.into_owned()
		})
		.filter(|name| name.starts_with('.'))
		.collect()
}

#[test]
fn rmdir_refuses_a_write_denied_directory() {
	let tree = Tree::new();
	fs::create_dir(tree.root.join("denied/empty")).expect("denied dir");
	fs::create_dir(tree.root.join("allowed/empty")).expect("allowed dir");

	let (code, capture) =
		run_util_with_policy::<Rmdir>(&["denied/empty"], "", &tree.root, tree.policy());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert!(tree.root.join("denied/empty").is_dir(), "the denied directory must survive");

	let (code, capture) =
		run_util_with_policy::<Rmdir>(&["allowed/empty"], "", &tree.root, tree.policy());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert!(!tree.root.join("allowed/empty").exists(), "the admitted directory is removed");
}

#[test]
fn rmdir_parents_refuses_a_denied_ancestor() {
	let tree = Tree::new();
	fs::create_dir_all(tree.root.join("allowed/a/b")).expect("tree");

	// Only `a/b` is admitted: the walk up removes it, then stops at `a` with the
	// denial reported.
	let (code, capture) =
		run_util_with_policy::<Rmdir>(&["--parents", "a/b"], "", &tree.root.join("allowed"), {
			Arc::new(ScopedPathPolicy::new(tree.root.join("allowed/a/b")))
		});
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert!(!tree.root.join("allowed/a/b").exists());
	assert!(tree.root.join("allowed/a").is_dir(), "the denied ancestor must survive");
}

#[test]
fn chmod_refuses_a_write_denied_file() {
	let tree = Tree::new();
	for dir in ["denied", "allowed"] {
		let file = tree.root.join(dir).join("f");
		fs::write(&file, b"x").expect("file");
		set_mode(&file, 0o644);
	}

	let (code, capture) =
		run_util_with_policy::<Chmod>(&["600", "denied/f"], "", &tree.root, tree.policy());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert_eq!(mode_of(&tree.root.join("denied/f")), 0o644);

	let (code, capture) =
		run_util_with_policy::<Chmod>(&["-R", "600", "denied"], "", &tree.root, tree.policy());
	assert_eq!(code, 1, "{}", capture.err());
	assert_eq!(mode_of(&tree.root.join("denied/f")), 0o644, "-R must not reach a denied entry");

	let (code, capture) =
		run_util_with_policy::<Chmod>(&["600", "allowed/f"], "", &tree.root, tree.policy());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(mode_of(&tree.root.join("allowed/f")), 0o600);
}

#[test]
fn sd_refuses_a_write_denied_file() {
	let tree = Tree::new();
	for dir in ["denied", "allowed"] {
		fs::write(tree.root.join(dir).join("f"), b"old old").expect("file");
	}

	// Reads are admitted everywhere, so it is the write that is refused.
	let policy = Arc::new(WriteScope(tree.root.join("allowed")));
	let (code, capture) =
		run_util_with_policy::<Sd>(&["old", "new", "denied/f"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert_eq!(fs::read(tree.root.join("denied/f")).expect("denied"), b"old old");
	assert!(temp_names(&tree.root.join("denied")).is_empty(), "no temporary file is left");

	let policy = Arc::new(WriteScope(tree.root.join("allowed")));
	let (code, capture) =
		run_util_with_policy::<Sd>(&["old", "new", "allowed/f"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("allowed/f")).expect("allowed"), b"new new");
}

#[test]
fn chmod_recursive_stays_inside_the_root_through_a_swapped_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::create_dir_all(outside.join("real")).expect("outside dir");
	fs::write(outside.join("real/inner"), b"inner").expect("outside file");
	set_mode(&outside.join("real"), 0o755);
	set_mode(&outside.join("real/inner"), 0o644);
	fs::create_dir_all(tree.root.join("tree/sub")).expect("tree");
	fs::write(tree.root.join("tree/sub/file"), b"x").expect("file");
	set_mode(&tree.root.join("tree"), 0o755);

	let policy = SwapPolicy::new(
		&tree.root,
		Trigger::Check(tree.root.join("tree/sub")),
		tree.root.join("tree/sub"),
		outside.join("real"),
	);
	let (code, capture) =
		run_util_with_policy::<Chmod>(&["-R", "go-rwx", "tree"], "", &tree.root, Arc::new(policy));
	assert_eq!(code, 1, "descending into the swapped link must fail: {}", capture.err());
	assert!(capture.err().contains("tree/sub"), "{}", capture.err());
	assert_eq!(mode_of(&tree.root.join("tree")), 0o700, "the walk did its work before the swap");
	assert_eq!(mode_of(&outside.join("real")), 0o755, "the link target outside the root");
	assert_eq!(mode_of(&outside.join("real/inner")), 0o644, "the entry beneath the link target");
}

#[test]
fn chmod_recursive_admits_every_descendant() {
	let tree = Tree::new();
	let top = tree.root.join("tree");
	fs::create_dir_all(top.join("secret")).expect("tree");
	fs::write(top.join("open"), b"x").expect("open");
	fs::write(top.join("secret/f"), b"x").expect("secret file");
	set_mode(&top, 0o755);
	set_mode(&top.join("open"), 0o644);
	set_mode(&top.join("secret/f"), 0o644);
	set_mode(&top.join("secret"), 0o755);

	// `g+w`, not `600`: a mode that removed the search bit from `tree` would
	// make every child fail with EACCES whatever the policy said.
	let policy = Arc::new(WriteDeny(top.join("secret")));
	let (code, capture) =
		run_util_with_policy::<Chmod>(&["-R", "g+w", "tree"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert_eq!(mode_of(&top.join("secret")), 0o755, "the denied directory is unchanged");
	assert_eq!(mode_of(&top.join("secret/f")), 0o644, "the entry beneath it is unchanged");
	assert_eq!(mode_of(&top.join("open")), 0o664, "the admitted sibling is changed");
	assert_eq!(mode_of(&top), 0o775, "the admitted operand is changed");
}

#[test]
fn rmdir_parents_stays_inside_the_root_through_a_swapped_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::create_dir_all(tree.root.join("a/b/c")).expect("tree");
	fs::create_dir_all(outside.join("target/b")).expect("outside tree");

	let policy = SwapPolicy::new(
		&tree.root,
		Trigger::Check(tree.root.join("a/b")),
		tree.root.join("a"),
		outside.join("target"),
	);
	let (code, capture) =
		run_util_with_policy::<Rmdir>(&["--parents", "a/b/c"], "", &tree.root, Arc::new(policy));
	assert_eq!(code, 1, "the second step must fail through the link: {}", capture.err());
	assert!(!tree.root.join("a.moved/b/c").exists(), "the first step ran before the swap");
	assert!(tree.root.join("a.moved/b").is_dir(), "the second step must not run");
	assert!(outside.join("target/b").is_dir(), "the directory beyond the link survives");
}

#[test]
fn sd_in_place_replaces_the_file_atomically() {
	let tree = Tree::new();
	let file = tree.root.join("f");
	fs::write(&file, b"old old").expect("file");
	set_mode(&file, 0o640);
	let mut held = File::open(&file).expect("reader holding the old file");
	let inode = fs::metadata(&file).expect("metadata").ino();

	let policy = Arc::new(ScopedPathPolicy::new(&tree.root));
	let (code, capture) = run_util_with_policy::<Sd>(&["old", "new", "f"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));

	assert_eq!(fs::read(&file).expect("replaced"), b"new new");
	assert_ne!(fs::metadata(&file).expect("metadata").ino(), inode, "a rename swaps the inode");
	assert_eq!(mode_of(&file), 0o640, "the mode carries over");
	let mut before = String::new();
	held.read_to_string(&mut before).expect("old reader");
	assert_eq!(before, "old old", "a reader of the old file never sees a truncated file");
	assert!(temp_names(&tree.root).is_empty(), "no temporary file is left");
}

#[test]
fn atomic_replace_removes_its_temporary_file_when_the_rename_fails() {
	let tree = Tree::new();
	let (mut host, _) = Host::for_test("sd", Vec::<u8>::new(), &tree.root);
	host.set_test_path_policy(Arc::new(ScopedPathPolicy::new(&tree.root)));
	let target = tree.root.join("f");
	fs::write(&target, b"old").expect("file");

	// The temporary file is complete when `between` runs; turning the target
	// name into a non-empty directory then makes `renameat` fail.
	let result = atomic_write::replace_inner(&host, &target, b"new", "sd", || {
		assert!(!temp_names(&tree.root).is_empty(), "the temporary file exists before the rename");
		fs::remove_file(&target).expect("remove target");
		fs::create_dir(&target).expect("directory in its place");
		fs::write(target.join("child"), b"kept").expect("child");
	});
	assert!(result.is_err(), "a rename over a non-empty directory must fail");
	assert_eq!(fs::read(target.join("child")).expect("child"), b"kept");
	assert!(
		temp_names(&tree.root).is_empty(),
		"the temporary file is removed: {:?}",
		temp_names(&tree.root)
	);
}

#[test]
fn atomic_replace_refuses_a_target_the_policy_does_not_admit() {
	let tree = Tree::new();
	let (mut host, _) = Host::for_test("sd", Vec::<u8>::new(), &tree.root);
	host.set_test_path_policy(Arc::new(ScopedPathPolicy::new(tree.root.join("allowed"))));
	fs::write(tree.root.join("denied/f"), b"keep").expect("file");

	let result = atomic_write::replace(&host, &tree.root.join("denied/f"), b"new", "sd");
	assert_eq!(result.expect_err("denied").kind(), io::ErrorKind::PermissionDenied);
	assert_eq!(fs::read(tree.root.join("denied/f")).expect("kept"), b"keep");
	assert!(temp_names(&tree.root.join("denied")).is_empty());
}

#[test]
fn atomic_replace_never_exposes_contents_beyond_the_targets_mode() {
	let tree = Tree::new();
	let file = tree.root.join("f");
	fs::write(&file, b"old").expect("file");
	set_mode(&file, 0o640);
	let (mut host, _) = Host::for_test("sd", Vec::<u8>::new(), &tree.root);
	host.set_test_path_policy(Arc::new(ScopedPathPolicy::new(&tree.root)));

	let mut seen = None;
	let result = atomic_write::replace_observed(
		&host,
		&file,
		b"secret",
		"sd",
		|temp| seen = Some(temp.metadata().expect("temp metadata").permissions().mode() & 0o7777),
		|| {},
	);
	assert!(result.is_ok(), "{result:?}");
	let seen = seen.expect("the temporary file existed before its contents were written");
	assert_eq!(seen & !0o640, 0, "{seen:04o} is wider than the target's 0640 before the write");
	assert_eq!(mode_of(&file), 0o640, "the final mode is the target's");
	assert_eq!(fs::read(&file).expect("replaced"), b"secret");
}

#[test]
fn sd_in_place_stays_inside_the_root_when_its_directory_is_swapped_for_a_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::create_dir(tree.root.join("d")).expect("dir");
	fs::write(tree.root.join("d/f"), b"old").expect("file");
	fs::write(outside.join("f"), b"untouched").expect("outside file");

	let policy = SwapPolicy::new(
		&tree.root,
		Trigger::CreateIn(tree.root.join("d")),
		tree.root.join("d"),
		outside.clone(),
	);
	let (code, capture) =
		run_util_with_policy::<Sd>(&["old", "new", "d/f"], "", &tree.root, Arc::new(policy));
	assert_eq!(code, 1, "{}", capture.err());
	assert_eq!(fs::read(outside.join("f")).expect("outside"), b"untouched");
	assert!(temp_names(&outside).is_empty(), "no temporary file beyond the link");
	assert_eq!(fs::read(tree.root.join("d.moved/f")).expect("moved"), b"old");
}

#[test]
fn atomic_replace_renames_inside_the_directory_it_opened() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::create_dir(tree.root.join("d")).expect("dir");
	fs::write(tree.root.join("d/f"), b"old").expect("file");
	fs::write(outside.join("f"), b"untouched").expect("outside file");
	let (mut host, _) = Host::for_test("sd", Vec::<u8>::new(), &tree.root);
	host.set_test_path_policy(Arc::new(ScopedPathPolicy::new(&tree.root)));

	let result = atomic_write::replace_inner(&host, &tree.root.join("d/f"), b"new", "sd", || {
		// Plant a copy of the temporary file beyond the link a path-based rename
		// would follow, then swap the directory for that link.
		let temp = temp_names(&tree.root.join("d")).pop();
		if let Some(temp) = temp {
			fs::copy(tree.root.join("d").join(&temp), outside.join(&temp)).expect("plant");
		}
		swap_dir_for_link(&tree.root.join("d"), &outside);
	});
	assert!(result.is_ok(), "{result:?}");
	assert_eq!(fs::read(tree.root.join("d.moved/f")).expect("moved"), b"new");
	assert_eq!(fs::read(outside.join("f")).expect("outside"), b"untouched");
}

/// A policy that reads and writes anywhere except beneath one path.
struct WriteDeny(PathBuf);

impl PathPolicy for WriteDeny {
	fn check_read(&self, _path: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		if path.starts_with(&self.0) {
			Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write })
		} else {
			Ok(())
		}
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if request.access != PathAccess::Read {
			self.check_write(path)?;
		}
		File::open(path).map_err(OpenError::from)
	}
}

/// A policy that reads anywhere and writes only beneath one root.
struct WriteScope(PathBuf);

impl PathPolicy for WriteScope {
	fn check_read(&self, _path: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		if path.starts_with(&self.0) {
			Ok(())
		} else {
			Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write })
		}
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if request.access != PathAccess::Read {
			self.check_write(path)?;
		}
		let mut options = File::options();
		match request.access {
			PathAccess::Read => options.read(true),
			PathAccess::CreateNew => options.write(true).create_new(true),
			PathAccess::Truncate => options.write(true).create(true).truncate(true),
			PathAccess::Append => options.append(true).create(true),
			PathAccess::ReadWrite => options.read(true).write(true).create(true),
			PathAccess::Write => options.write(true).create(true),
		};
		options
			.custom_flags(libc::O_NOFOLLOW)
			.mode(request.create_mode);
		options.open(path).map_err(OpenError::from)
	}
}

/// Moves `dir` aside as `<dir>.moved` and puts a link to `outside` in its
/// place.
fn swap_dir_for_link(dir: &Path, outside: &Path) {
	let name = dir
		.file_name()
		.expect("name")
		.to_string_lossy()
		.into_owned();
	fs::rename(dir, dir.with_file_name(format!("{name}.moved"))).expect("move aside");
	std::os::unix::fs::symlink(outside, dir).expect("link in its place");
}

/// What makes a [`SwapPolicy`] swap its directory.
enum Trigger {
	/// The first write admission of this exact path.
	Check(PathBuf),
	/// The first create-new open of any file directly in this directory.
	CreateIn(PathBuf),
}

/// A root-scoped policy that swaps one directory for a link to `outside` once,
/// between a builtin's admission or open and what follows it. Its `open`
/// refuses a walk through a link, as `FilePolicy::open` does.
struct SwapPolicy {
	root:    PathBuf,
	trigger: Trigger,
	replace: PathBuf,
	outside: PathBuf,
	fired:   AtomicBool,
}

impl SwapPolicy {
	fn new(root: &Path, trigger: Trigger, replace: PathBuf, outside: PathBuf) -> Self {
		Self { root: root.to_path_buf(), trigger, replace, outside, fired: AtomicBool::new(false) }
	}

	fn fire(&self) {
		if !self.fired.swap(true, Ordering::SeqCst) {
			swap_dir_for_link(&self.replace, &self.outside);
		}
	}

	fn admit(&self, path: &Path, access: PathAccess) -> Result<(), PathDenied> {
		if path.starts_with(&self.root) {
			Ok(())
		} else {
			Err(PathDenied { path: path.to_path_buf(), access })
		}
	}
}

impl PathPolicy for SwapPolicy {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit(path, PathAccess::Read)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit(path, PathAccess::Write)?;
		if matches!(&self.trigger, Trigger::Check(trigger) if trigger == path) {
			self.fire();
		}
		Ok(())
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		self.admit(path, request.access)?;
		if request.access == PathAccess::CreateNew
			&& matches!(&self.trigger, Trigger::CreateIn(dir) if path.parent() == Some(dir.as_path()))
		{
			self.fire();
		}
		let parent = path.parent().expect("absolute path");
		if parent.canonicalize()? != parent {
			return Err(OpenError::Io(io::Error::other("path walks through a symlink")));
		}
		let mut options = File::options();
		match request.access {
			PathAccess::Read => options.read(true),
			PathAccess::CreateNew => options.write(true).create_new(true),
			PathAccess::Truncate => options.write(true).create(true).truncate(true),
			PathAccess::Append => options.append(true).create(true),
			PathAccess::ReadWrite => options.read(true).write(true).create(true),
			PathAccess::Write => options.write(true).create(true),
		};
		options
			.custom_flags(libc::O_NOFOLLOW)
			.mode(request.create_mode);
		options.open(path).map_err(OpenError::from)
	}
}
