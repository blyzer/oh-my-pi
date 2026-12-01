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
	cp::Cp,
	dd::Dd,
	host::{Capture, Host, ScopedPathPolicy, run_caught, run_util, run_util_with_policy},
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

/// ADR 0054 slice 4: `cp` onto a write-denied destination fails and changes
/// nothing, whether the destination is new, existing, or named through its
/// directory.
#[test]
fn cp_refuses_a_write_denied_destination() {
	let tree = Tree::new();
	fs::write(tree.root.join("allowed/src"), b"new").expect("src");
	fs::write(tree.root.join("denied/old"), b"old").expect("old");
	let policy = Arc::new(WriteScope(tree.root.join("allowed")));
	for argv in
		[["allowed/src", "denied/new"], ["allowed/src", "denied/old"], ["allowed/src", "denied"]]
	{
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!(code, 1, "{argv:?}: {}", capture.err());
		assert!(capture.err().contains("sandbox denied write"), "{argv:?}: {}", capture.err());
	}
	assert!(!tree.root.join("denied/new").exists(), "a new destination is not created");
	assert!(!tree.root.join("denied/src").exists(), "nor one named through its directory");
	assert_eq!(fs::read(tree.root.join("denied/old")).expect("old"), b"old");
	assert_eq!(temp_names(&tree.root.join("denied")), Vec::<String>::new());
}

/// Defect (a) of slice 3: the file `cp` creates is never wider than the
/// destination's final mode, not even before its contents are written. The
/// policy reads the mode from the new descriptor the moment it exists.
#[test]
fn cp_creates_its_destination_no_wider_than_its_final_mode() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"secret").expect("src");
	set_mode(&allowed.join("src"), 0o600);
	let policy = Arc::new(CreationModes::new(&allowed));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/src", "allowed/dst"], "", &tree.root, policy.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"secret");
	assert_eq!(mode_of(&allowed.join("dst")), 0o600);
	let seen = policy.seen.lock().expect("seen");
	assert!(!seen.is_empty(), "the destination is created through the policy");
	for (path, mode) in seen.iter() {
		assert_eq!(mode & !0o600, 0, "{} was created {mode:o}, wider than 600", path.display());
	}
}

/// Defect (c) of slice 3: when the copy fails after its temporary file exists
/// (here the rename meets a directory put in the destination's place), no
/// temporary or partial file remains.
#[test]
fn cp_removes_its_temporary_file_when_the_copy_fails() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"contents").expect("src");
	let policy = Arc::new(BlockAfterTemp::new(&allowed, allowed.join("dst")));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/src", "allowed/dst"], "", &tree.root, policy.clone());
	assert!(policy.fired.load(Ordering::SeqCst), "the temporary file was created");
	assert_eq!(code, 1, "{}", capture.err());
	assert_eq!(temp_names(&allowed), Vec::<String>::new(), "no temporary file remains");
	assert_eq!(fs::read(allowed.join("dst/keep")).expect("keep"), b"keep");
}

/// Defect (g) of slice 3: `cp` onto the same file, by name, through a hard
/// link or through its directory, is refused and changes nothing.
#[test]
fn cp_onto_the_same_file_is_refused() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("f"), b"keep").expect("f");
	fs::hard_link(allowed.join("f"), allowed.join("g")).expect("hard link");
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [["allowed/f", "allowed/f"], ["allowed/f", "allowed/g"], ["allowed/f", "allowed"]] {
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!(code, 1, "{argv:?}");
		assert!(capture.err().contains("are the same file"), "{argv:?}: {}", capture.err());
	}
	assert_eq!(fs::read(allowed.join("f")).expect("f"), b"keep");
	let inode = |name: &str| fs::metadata(allowed.join(name)).expect("metadata").ino();
	assert_eq!(inode("f"), inode("g"), "the hard link is intact");
	assert_eq!(temp_names(&allowed), Vec::<String>::new());
}

/// Defect (g) of slice 3: a destination that is a symbolic link is replaced,
/// never written through, so its target outside the root is unchanged.
#[test]
fn cp_does_not_follow_a_destination_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::write(outside.join("target"), b"outside").expect("target");
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	std::os::unix::fs::symlink(outside.join("target"), allowed.join("link")).expect("link");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/src", "allowed/link"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(outside.join("target")).expect("target"), b"outside");
	let link = fs::symlink_metadata(allowed.join("link")).expect("replaced");
	assert!(link.file_type().is_file(), "the link itself is replaced");
	assert_eq!(fs::read(allowed.join("link")).expect("copy"), b"new");
}

/// Defect (g) of slice 3 and ADR 0054 D5: `cp` writes to no device but
/// `/dev/null`.
#[test]
fn cp_refuses_every_device_but_dev_null() {
	let dir = tempfile::tempdir().expect("workspace");
	let root = dir.path().canonicalize().expect("canonical workspace");
	fs::write(root.join("src"), b"x").expect("src");
	let (code, capture) = run_util::<Cp>(&["src", "/dev/zero"], "", root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("refusing to write to device '/dev/zero'"),
		"{}",
		capture.err()
	);
	let (code, capture) = run_util::<Cp>(&["src", "/dev/null"], "", root);
	assert_eq!((code, capture.err()), (0, String::new()));
}

/// A [`WriteScope`] that records the permission bits of every file its `open`
/// creates, read from the new descriptor before anything is written to it.
struct CreationModes {
	scope: WriteScope,
	seen:  std::sync::Mutex<Vec<(PathBuf, u32)>>,
}

impl CreationModes {
	fn new(root: &Path) -> Self {
		Self { scope: WriteScope(root.to_path_buf()), seen: std::sync::Mutex::default() }
	}
}

impl PathPolicy for CreationModes {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_read(path)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_write(path)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		let existed = path.symlink_metadata().is_ok();
		let file = self.scope.open(path, request)?;
		if !existed {
			let mode = file
				.metadata()
				.map_err(OpenError::from)?
				.permissions()
				.mode() & 0o7777;
			self
				.seen
				.lock()
				.expect("seen")
				.push((path.to_path_buf(), mode));
		}
		Ok(file)
	}
}

/// A [`WriteScope`] that puts a non-empty directory at `blocker` once a
/// hidden (temporary) file is created beside it, so the rename that would
/// finish a copy to `blocker` fails after its temporary file exists.
struct BlockAfterTemp {
	scope:   WriteScope,
	blocker: PathBuf,
	fired:   AtomicBool,
}

impl BlockAfterTemp {
	fn new(root: &Path, blocker: PathBuf) -> Self {
		Self { scope: WriteScope(root.to_path_buf()), blocker, fired: AtomicBool::new(false) }
	}
}

impl PathPolicy for BlockAfterTemp {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_read(path)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_write(path)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		let file = self.scope.open(path, request)?;
		let hidden = path
			.file_name()
			.is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
		if request.access == PathAccess::CreateNew
			&& hidden
			&& path.parent() == self.blocker.parent()
			&& !self.fired.swap(true, Ordering::SeqCst)
		{
			fs::create_dir(&self.blocker).expect("blocker");
			fs::write(self.blocker.join("keep"), b"keep").expect("keep");
		}
		Ok(file)
	}
}

/// ADR 0054 slice 4: `cp -r` copies a tree, creating DEST or copying into an
/// existing directory, and copies its links as links; without `-r` a
/// directory is refused.
#[test]
fn cp_recursive_copies_a_tree() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir_all(allowed.join("src/sub/deeper")).expect("tree");
	fs::write(allowed.join("src/a"), b"a").expect("a");
	fs::write(allowed.join("src/sub/deeper/b"), b"b").expect("b");
	std::os::unix::fs::symlink("a", allowed.join("src/link")).expect("link");
	set_mode(&allowed.join("src/sub"), 0o750);
	fs::create_dir(allowed.join("into")).expect("into");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/src", "allowed/plain"], "", &tree.root, policy.clone());
	assert_eq!(code, 1);
	assert!(
		capture
			.err()
			.contains("-r not specified; omitting directory"),
		"{}",
		capture.err()
	);
	assert!(!allowed.join("plain").exists());
	for argv in [["-r", "allowed/src", "allowed/copy"], ["-R", "allowed/src", "allowed/into"]] {
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
	}
	for copy in [allowed.join("copy"), allowed.join("into/src")] {
		assert_eq!(fs::read(copy.join("a")).expect("a"), b"a");
		assert_eq!(fs::read(copy.join("sub/deeper/b")).expect("b"), b"b");
		assert_eq!(fs::read_link(copy.join("link")).expect("link"), Path::new("a"));
		assert_eq!(mode_of(&copy.join("sub")) & !0o750, 0, "no wider than its source");
	}
}

/// Defect (b) of slice 3: `cp -r` admits every entry it writes, not only its
/// operand. Under a policy that admits `tree` but denies `tree/secret`, the
/// copy into `tree` refuses `secret`, leaves it untouched, and still copies
/// the admitted sibling.
#[test]
fn cp_recursive_admits_every_descendant() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	let (src, top) = (allowed.join("src"), allowed.join("tree"));
	fs::create_dir_all(src.join("secret/newdir")).expect("src");
	fs::write(src.join("open"), b"new").expect("open");
	fs::write(src.join("secret/f"), b"new").expect("secret f");
	fs::write(src.join("secret/g"), b"new").expect("secret g");
	fs::create_dir_all(top.join("secret")).expect("dest");
	fs::write(top.join("open"), b"old").expect("old open");
	fs::write(top.join("secret/f"), b"old").expect("old secret");
	let policy = Arc::new(DenyBeneath::new(&allowed, top.join("secret")));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-rT", "allowed/src", "allowed/tree"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert_eq!(fs::read(top.join("open")).expect("open"), b"new", "the admitted sibling is copied");
	assert_eq!(fs::read(top.join("secret/f")).expect("f"), b"old", "the denied file is unchanged");
	assert!(!top.join("secret/g").exists(), "no file is created in the denied directory");
	assert!(!top.join("secret/newdir").exists(), "nor a directory");
	assert_eq!(temp_names(&top.join("secret")), Vec::<String>::new());
}

/// ADR 0054 slice 4 acceptance: a destination directory swapped for a link
/// while `cp -r` runs does not redirect the copy out of the root; the entries
/// below it fail instead.
#[test]
fn cp_recursive_stays_inside_the_root_through_a_swapped_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	fs::create_dir_all(outside.join("real")).expect("outside dir");
	fs::write(outside.join("real/inner"), b"inner").expect("outside file");
	fs::create_dir_all(tree.root.join("tree/sub/deeper")).expect("tree");
	fs::write(tree.root.join("tree/sub/file"), b"x").expect("file");
	fs::write(tree.root.join("tree/sub/deeper/leaf"), b"y").expect("leaf");

	let policy = SwapPolicy::new(
		&tree.root,
		Trigger::Check(tree.root.join("copy/sub/deeper")),
		tree.root.join("copy/sub"),
		outside.join("real"),
	);
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-r", "tree", "copy"], "", &tree.root, Arc::new(policy));
	assert_eq!(code, 1, "descending into the swapped link must fail: {}", capture.err());
	assert!(capture.err().contains("copy/sub/deeper"), "{}", capture.err());
	assert!(tree.root.join("copy/sub.moved").is_dir(), "the copy did its work before the swap");
	let outside_names: Vec<String> = fs::read_dir(outside.join("real"))
		.expect("outside")
		.map(|entry| {
			entry
				.expect("entry")
				.file_name()
				.to_string_lossy()
				.into_owned()
		})
		.collect();
	assert_eq!(outside_names, ["inner"], "nothing is written beneath the link target");
	assert_eq!(fs::read(outside.join("real/inner")).expect("inner"), b"inner");
}

/// Defect (g) of slice 3: `cp -r` of a directory into its own subtree, or onto
/// itself, is refused before anything is written.
#[test]
fn cp_recursive_into_its_own_subtree_is_refused() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir_all(allowed.join("tree/sub")).expect("tree");
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [["-r", "allowed/tree", "allowed/tree/sub"], ["-r", "allowed/tree", "allowed/tree"]]
	{
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!(code, 1, "{argv:?}");
		assert!(capture.err().contains("into itself"), "{argv:?}: {}", capture.err());
	}
	assert!(!allowed.join("tree/sub/tree").exists());
	assert!(!allowed.join("tree/tree").exists());
}

/// A [`WriteScope`] that also denies writes beneath one directory inside it.
struct DenyBeneath {
	scope: WriteScope,
	deny:  PathBuf,
}

impl DenyBeneath {
	fn new(root: &Path, deny: PathBuf) -> Self {
		Self { scope: WriteScope(root.to_path_buf()), deny }
	}
}

impl PathPolicy for DenyBeneath {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_read(path)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		if path.starts_with(&self.deny) {
			return Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write });
		}
		self.scope.check_write(path)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if request.access != PathAccess::Read {
			self.check_write(path)?;
		}
		self.scope.open(path, request)
	}
}

/// ADR 0054 slice 4, links: without `-r` a source link is followed; `-P`, and
/// `-r` by default, copy the link itself; `-H` follows only the operands and
/// `-L` every link in the tree.
#[test]
fn cp_dereferences_source_links_as_gnu_does() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("f"), b"f").expect("f");
	fs::create_dir(allowed.join("dir")).expect("dir");
	fs::write(allowed.join("dir/inner"), b"i").expect("inner");
	std::os::unix::fs::symlink("inner", allowed.join("dir/link")).expect("tree link");
	std::os::unix::fs::symlink("f", allowed.join("flink")).expect("file link");
	std::os::unix::fs::symlink("dir", allowed.join("dlink")).expect("dir link");
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [
		&["allowed/flink", "allowed/followed"][..],
		&["-P", "allowed/flink", "allowed/kept"],
		&["-r", "allowed/dlink", "allowed/rkept"],
		&["-rH", "allowed/dlink", "allowed/hcopy"],
		&["-rL", "allowed/dir", "allowed/lcopy"],
	] {
		let (code, capture) = run_util_with_policy::<Cp>(argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
	}
	let is_link = |name: &str| {
		fs::symlink_metadata(allowed.join(name))
			.expect(name)
			.file_type()
			.is_symlink()
	};
	assert!(!is_link("followed"), "a plain cp follows the operand");
	assert_eq!(fs::read(allowed.join("followed")).expect("followed"), b"f");
	assert!(is_link("kept"), "-P copies the link");
	assert!(is_link("rkept"), "-r copies a link operand as a link");
	assert!(!is_link("hcopy") && is_link("hcopy/link"), "-H follows the operand only");
	assert!(!is_link("lcopy/link"), "-L follows links in the tree");
	assert_eq!(fs::read(allowed.join("lcopy/link")).expect("lcopy link"), b"i");
}

/// `cp -s` makes a symbolic link to the source instead of copying it and
/// replaces an existing destination only with `-f`.
#[test]
fn cp_symbolic_link_makes_a_link() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("f"), b"f").expect("f");
	fs::write(allowed.join("taken"), b"t").expect("taken");
	let source = allowed.join("f");
	let source = source.to_str().expect("utf-8 temp path");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-s", source, "allowed/s"], "", &tree.root, policy.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read_link(allowed.join("s")).expect("s"), allowed.join("f"));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-s", source, "allowed/taken"], "", &tree.root, policy.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("File exists"), "{}", capture.err());
	assert_eq!(fs::read(allowed.join("taken")).expect("taken"), b"t");
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-sf", source, "allowed/taken"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read_link(allowed.join("taken")).expect("taken"), allowed.join("f"));
}

/// `cp -l` hard-links the source, which can then be written through the
/// destination's name, so the source must be admitted for writing as well: a
/// link to a file outside the write root is refused.
#[test]
fn cp_hard_link_requires_the_source_to_be_writable() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(tree.root.join("denied/f"), b"outside").expect("denied f");
	fs::write(allowed.join("f"), b"inside").expect("allowed f");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) = run_util_with_policy::<Cp>(
		&["-l", "denied/f", "allowed/stolen"],
		"",
		&tree.root,
		policy.clone(),
	);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert!(!allowed.join("stolen").exists(), "no link to the outside file is made");
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-l", "allowed/f", "allowed/g"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	let inode = |name: &str| fs::metadata(allowed.join(name)).expect("metadata").ino();
	assert_eq!(inode("f"), inode("g"));
}

/// Defect (g) of slice 3 under `-r`: a destination entry that is a link to a
/// directory outside the root is not followed; the copy beneath it fails.
#[test]
fn cp_recursive_does_not_follow_a_destination_link() {
	let tree = Tree::new();
	let outside_dir = tempfile::tempdir().expect("outside");
	let outside = outside_dir
		.path()
		.canonicalize()
		.expect("canonical outside");
	let allowed = tree.root.join("allowed");
	fs::create_dir_all(allowed.join("src/sub")).expect("src");
	fs::write(allowed.join("src/sub/f"), b"x").expect("f");
	fs::create_dir(allowed.join("copy")).expect("copy");
	std::os::unix::fs::symlink(&outside, allowed.join("copy/sub")).expect("link");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-rT", "allowed/src", "allowed/copy"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert_eq!(fs::read_dir(&outside).expect("outside").count(), 0, "nothing is written beneath it");
}

/// ADR 0054 slice 4 acceptance: `-b`, `--backup=CONTROL` and `-S` keep the
/// replaced destination as a backup; a bad CONTROL is a usage error.
#[test]
fn cp_backup_keeps_the_replaced_destination() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let run = |argv: &[&str], dest: &str, old: &[u8]| {
		fs::write(allowed.join(dest), old).expect("old destination");
		let (code, capture) = run_util_with_policy::<Cp>(argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
		assert_eq!(fs::read(allowed.join(dest)).expect("replaced"), b"new", "{argv:?}");
	};
	run(&["-b", "allowed/src", "allowed/dst"], "dst", b"v1");
	assert_eq!(fs::read(allowed.join("dst~")).expect("simple backup"), b"v1");
	run(&["--backup=numbered", "allowed/src", "allowed/dst"], "dst", b"v2");
	run(&["--backup=t", "allowed/src", "allowed/dst"], "dst", b"v3");
	assert_eq!(fs::read(allowed.join("dst.~1~")).expect("numbered"), b"v2");
	assert_eq!(fs::read(allowed.join("dst.~2~")).expect("numbered"), b"v3");
	run(&["-b", "allowed/src", "allowed/dst"], "dst", b"v4");
	assert_eq!(
		fs::read(allowed.join("dst.~3~")).expect("existing"),
		b"v4",
		"existing follows numbered"
	);
	run(&["-S", ".old", "allowed/src", "allowed/other"], "other", b"o1");
	assert_eq!(fs::read(allowed.join("other.old")).expect("suffix backup"), b"o1");
	assert_eq!(temp_names(&allowed), Vec::<String>::new());
	let (code, capture) = run_util_with_policy::<Cp>(
		&["--backup=bogus", "allowed/src", "allowed/dst"],
		"",
		&tree.root,
		policy,
	);
	assert_eq!(code, 1);
	assert!(
		capture
			.err()
			.contains("invalid argument 'bogus' for 'backup type'"),
		"{}",
		capture.err()
	);
}

/// A backup is a write like the destination: a policy that denies the
/// backup's name refuses the copy and leaves the destination as it was.
#[test]
fn cp_backup_is_admitted_like_the_destination() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	fs::write(allowed.join("dst"), b"old").expect("dst");
	let policy = Arc::new(DenyBeneath::new(&allowed, allowed.join("dst~")));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-b", "allowed/src", "allowed/dst"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied write"), "{}", capture.err());
	assert!(!allowed.join("dst~").exists(), "no backup is made");
	assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"old", "the destination is unchanged");
	assert_eq!(temp_names(&allowed), Vec::<String>::new());
}

/// ADR 0054 slice 4 acceptance: `--preserve=xattr` copies the source's
/// extended attributes onto the copy; a plain copy does not.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn cp_preserve_xattr_copies_extended_attributes() {
	use crate::support::xattr::{get_xattr_fd, set_xattr_fd};

	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"x").expect("src");
	let name = c"user.omp.test";
	let src = File::options()
		.write(true)
		.open(allowed.join("src"))
		.expect("open src");
	if let Err(error) = set_xattr_fd(&src, name, b"value") {
		// A filesystem without user attributes (tmpfs before Linux 6.6) has
		// nothing to copy.
		assert_eq!(error.raw_os_error(), Some(libc::EOPNOTSUPP), "{error}");
		return;
	}
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in
		[&["--preserve=xattr", "allowed/src", "allowed/kept"][..], &["allowed/src", "allowed/plain"]]
	{
		let (code, capture) = run_util_with_policy::<Cp>(argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
	}
	let read = |file: &str| get_xattr_fd(&File::open(allowed.join(file)).expect("copy"), name);
	assert_eq!(read("kept").expect("the attribute is copied"), b"value");
	assert!(read("plain").is_err(), "a plain copy does not copy it");
}

/// `-p` keeps the source's mode and modification time; `--preserve=links` is
/// refused rather than silently ignored.
#[test]
fn cp_preserve_keeps_mode_and_timestamps() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"x").expect("src");
	set_mode(&allowed.join("src"), 0o640);
	let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
	File::options()
		.write(true)
		.open(allowed.join("src"))
		.expect("open src")
		.set_times(fs::FileTimes::new().set_modified(then))
		.expect("set times");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) = run_util_with_policy::<Cp>(
		&["-p", "allowed/src", "allowed/dst"],
		"",
		&tree.root,
		policy.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(mode_of(&allowed.join("dst")), 0o640);
	let modified = fs::metadata(allowed.join("dst"))
		.expect("dst")
		.modified()
		.expect("mtime");
	assert_eq!(modified, then);
	let (code, capture) = run_util_with_policy::<Cp>(
		&["--preserve=links", "allowed/src", "allowed/other"],
		"",
		&tree.root,
		policy,
	);
	assert_eq!(code, 1);
	assert!(capture.err().contains("cannot preserve links"), "{}", capture.err());
	assert!(!allowed.join("other").exists());
}

/// `cp -g` copies as usual; its stderr not being a terminal, it draws no bar.
#[test]
fn cp_progress_draws_nothing_off_a_terminal() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"x").expect("src");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-g", "allowed/src", "allowed/dst"], "", &tree.root, policy);
	assert_eq!((code, capture.out(), capture.err()), (0, String::new(), String::new()));
	assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"x");
}

/// Review B1 of PR #783: `-n` and `-b` hold when a link is copied as a link
/// (`-P`, and every link in a tree under `-r`): `-n` leaves an existing
/// destination alone and `-b` backs it up before it is replaced.
#[test]
fn cp_no_clobber_and_backup_hold_for_copied_links() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("real"), b"real").expect("real");
	std::os::unix::fs::symlink("real", allowed.join("lnk")).expect("link operand");
	fs::create_dir(allowed.join("src")).expect("src");
	std::os::unix::fs::symlink("../real", allowed.join("src/l")).expect("tree link");
	for dir in ["ntree", "btree"] {
		fs::create_dir(allowed.join(dir)).expect("existing tree");
	}
	for (name, contents) in [("kept", "P1"), ("backed", "P2"), ("ntree/l", "P3"), ("btree/l", "P4")]
	{
		fs::write(allowed.join(name), contents).expect("precious");
	}
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [
		["-n", "-P", "allowed/lnk", "allowed/kept"],
		["-b", "-P", "allowed/lnk", "allowed/backed"],
		["-rn", "-T", "allowed/src", "allowed/ntree"],
		["-rb", "-T", "allowed/src", "allowed/btree"],
	] {
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
	}
	let is_link = |name: &str| {
		fs::symlink_metadata(allowed.join(name))
			.expect(name)
			.file_type()
			.is_symlink()
	};
	let read = |name: &str| fs::read_to_string(allowed.join(name)).expect(name);
	assert!(!is_link("kept") && read("kept") == "P1", "-n leaves the destination alone");
	assert!(!is_link("ntree/l") && read("ntree/l") == "P3", "-rn leaves the tree entry alone");
	assert!(is_link("backed") && read("backed~") == "P2", "-b backs up the replaced file");
	assert!(is_link("btree/l") && read("btree/l~") == "P4", "-rb backs up the tree entry");
}

/// Runs `cp` with `argv` under `policy` on a thread with a 2 MiB stack, as a
/// test thread has, and fails if it does not finish within 60 s: a stack
/// overflow aborts the process and a hang times out, so neither passes.
fn run_bounded(root: &Path, policy: WriteScope, argv: &[&str]) -> (i32, String) {
	let root = root.to_path_buf();
	let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
	let (sender, receiver) = std::sync::mpsc::channel();
	std::thread::Builder::new()
		.stack_size(2 << 20)
		.spawn(move || {
			let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
			let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &root, Arc::new(policy));
			let _ = sender.send((code, capture.err()));
		})
		.expect("spawn");
	receiver
		.recv_timeout(std::time::Duration::from_secs(60))
		.expect("cp finished within 60 s")
}

/// Review B2 of PR #783: `cp -rL` through a link cycle (`loop -> .`) is
/// refused with a typed error instead of recursing until the stack overflows,
/// and nothing is created for the cycle.
#[test]
fn cp_dereferencing_a_link_cycle_is_refused() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir(allowed.join("d")).expect("d");
	fs::write(allowed.join("d/f"), b"f").expect("f");
	std::os::unix::fs::symlink(".", allowed.join("d/loop")).expect("loop");
	let (code, err) =
		run_bounded(&tree.root, WriteScope(allowed.clone()), &["-rL", "allowed/d", "allowed/out"]);
	assert_eq!(code, 1, "{err}");
	assert!(err.contains("cannot copy cyclic symbolic link 'allowed/d/loop'"), "{err}");
	assert_eq!(fs::read(allowed.join("out/f")).expect("f"), b"f");
	assert!(!allowed.join("out/loop").exists(), "nothing is made for the cycle");
}

/// Review B2 of PR #783: a tree nested deeper than `MAX_DEPTH` directories
/// stops there with a typed error; the levels above the bound are copied, on
/// a 2 MiB stack.
#[test]
fn cp_recursive_stops_at_its_depth_bound() {
	const DEPTH: usize = crate::cp::MAX_DEPTH;
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	let mut deepest = allowed.join("src");
	for _ in 0..DEPTH {
		deepest.push("a");
	}
	fs::create_dir_all(&deepest).expect("deep tree");
	let (code, err) =
		run_bounded(&tree.root, WriteScope(allowed.clone()), &["-r", "allowed/src", "allowed/out"]);
	assert_eq!(code, 1, "{err}");
	assert!(err.contains("directories nested more than"), "{err}");
	let mut copied = allowed.join("out");
	for _ in 1..DEPTH {
		copied.push("a");
	}
	assert!(copied.is_dir(), "every level within the bound is copied");
	assert!(!copied.join("a").exists(), "the level past the bound is not");
}

/// Review N1 of PR #783: a FIFO (or socket or device) operand is refused with
/// the typed special-file error before it is opened, so `cp` never blocks on
/// a FIFO without a writer; `/dev/null` still copies as an empty file.
#[test]
fn cp_refuses_a_special_source_without_blocking() {
	use std::os::unix::ffi::OsStrExt;

	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	let fifo = std::ffi::CString::new(allowed.join("fifo").as_os_str().as_bytes()).expect("path");
	// SAFETY: `fifo` is a NUL-terminated path that outlives the call.
	assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
	for argv in [&["allowed/fifo", "allowed/a"][..], &["-r", "allowed/fifo", "allowed/b"]] {
		let (code, err) = run_bounded(&tree.root, WriteScope(allowed.clone()), argv);
		assert_eq!(code, 1, "{argv:?}: {err}");
		assert!(err.contains("cannot copy special file 'allowed/fifo'"), "{argv:?}: {err}");
	}
	assert!(!allowed.join("a").exists() && !allowed.join("b").exists());
	let (code, err) =
		run_bounded(&tree.root, WriteScope(allowed.clone()), &["/dev/null", "allowed/empty"]);
	assert_eq!((code, err), (0, String::new()));
	assert_eq!(fs::read(allowed.join("empty")).expect("empty"), b"");
}

/// Review N2 of PR #783: `cp file newdir/` with `newdir` absent fails with
/// "Not a directory", as GNU does, instead of creating a file `newdir`.
#[test]
fn cp_refuses_a_trailing_slash_on_a_missing_destination() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("f"), b"f").expect("f");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/f", "allowed/newdir/"], "", &tree.root, policy);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("Not a directory"), "{}", capture.err());
	assert!(!allowed.join("newdir").exists(), "no file named newdir is made");
}

/// Review N3 of PR #783: new contents written over an existing set-user-ID or
/// set-group-ID file do not keep those bits, as GNU's in-place write does not.
#[test]
fn cp_clears_setuid_and_setgid_on_a_replaced_destination() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	fs::write(allowed.join("dst"), b"old").expect("dst");
	set_mode(&allowed.join("dst"), 0o6755);
	let before = mode_of(&allowed.join("dst"));
	assert_ne!(before & 0o4000, 0, "the fixture is set-user-ID");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["allowed/src", "allowed/dst"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"new");
	assert_eq!(mode_of(&allowed.join("dst")), before & 0o1777);
}

/// Review gap M11 of PR #783: `-n` leaves an existing destination file alone
/// and exits 0, for an operand and inside a tree.
#[test]
fn cp_no_clobber_leaves_existing_files_alone() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	for dir in ["t", "u"] {
		fs::create_dir(allowed.join(dir)).expect("dir");
	}
	for (name, contents) in [("src", "new"), ("dst", "old"), ("t/f", "new"), ("u/f", "old")] {
		fs::write(allowed.join(name), contents).expect("file");
	}
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [&["-n", "allowed/src", "allowed/dst"][..], &["-rn", "-T", "allowed/t", "allowed/u"]]
	{
		let (code, capture) = run_util_with_policy::<Cp>(argv, "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{argv:?}");
	}
	assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"old");
	assert_eq!(fs::read(allowed.join("u/f")).expect("u/f"), b"old");
}

/// Review gap M7b of PR #783: `-s` and `-l` onto the same file, by name or
/// through a hard link, are refused as the same file and leave it intact.
#[test]
fn cp_links_onto_the_same_file_are_refused() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("a"), b"keep").expect("a");
	fs::hard_link(allowed.join("a"), allowed.join("b")).expect("hard link");
	let policy = Arc::new(WriteScope(allowed.clone()));
	for argv in [["-s", "allowed/a", "allowed/a"], ["-l", "allowed/a", "allowed/a"], [
		"-l",
		"allowed/a",
		"allowed/b",
	]] {
		let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &tree.root, policy.clone());
		assert_eq!(code, 1, "{argv:?}");
		assert!(capture.err().contains("are the same file"), "{argv:?}: {}", capture.err());
	}
	assert!(
		fs::symlink_metadata(allowed.join("a"))
			.expect("a")
			.file_type()
			.is_file()
	);
	assert_eq!(fs::read(allowed.join("a")).expect("a"), b"keep");
	let inode = |name: &str| fs::metadata(allowed.join(name)).expect("metadata").ino();
	assert_eq!(inode("a"), inode("b"));
}

/// Review gaps M4b and M17 of PR #783: the temporary names of a backup (`-b`)
/// and of a link (`-s`, `-P`) are admitted like the destination, so a policy
/// that denies only those names refuses the copy and leaves the original.
#[test]
fn cp_temporary_names_are_admitted() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	std::os::unix::fs::symlink("src", allowed.join("lnk")).expect("lnk");
	for (part, argv) in [
		(".bak.", &["-b", "allowed/src", "allowed/dst"][..]),
		(".cp.", &["-sf", "allowed/src", "allowed/dst"]),
		(".cp.", &["-P", "allowed/lnk", "allowed/dst"]),
	] {
		fs::write(allowed.join("dst"), b"old").expect("dst");
		let policy = Arc::new(DenyNamed { scope: WriteScope(allowed.clone()), part });
		let (code, capture) = run_util_with_policy::<Cp>(argv, "", &tree.root, policy);
		assert_eq!(code, 1, "{argv:?}: {}", capture.err());
		assert!(capture.err().contains("sandbox denied write"), "{argv:?}: {}", capture.err());
		assert!(
			fs::symlink_metadata(allowed.join("dst"))
				.expect("dst")
				.file_type()
				.is_file()
		);
		assert_eq!(fs::read(allowed.join("dst")).expect("dst"), b"old", "{argv:?}");
		assert!(!allowed.join("dst~").exists(), "{argv:?}");
		assert_eq!(temp_names(&allowed), Vec::<String>::new(), "{argv:?}");
	}
}

/// Review gaps M15 and M16 of PR #783: a copied directory ends with its
/// source's mode less the umask whatever its owner bits: one without owner
/// write or search (0555, 0500) is narrowed back once its children are in,
/// and one with them (0700, 0750) is created no wider.
#[test]
fn cp_recursive_gives_directories_their_source_mode() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir(allowed.join("probe")).expect("probe");
	let umask = !mode_of(&allowed.join("probe")) & 0o777;
	let policy = Arc::new(WriteScope(allowed.clone()));
	let modes = [0o555, 0o500, 0o700, 0o750];
	for mode in modes {
		let src = allowed.join(format!("src{mode:o}"));
		fs::create_dir(&src).expect("src");
		fs::write(src.join("f"), b"f").expect("f");
		set_mode(&src, mode);
		let (src_arg, dst_arg) = (format!("allowed/src{mode:o}"), format!("allowed/dst{mode:o}"));
		let (code, capture) =
			run_util_with_policy::<Cp>(&["-r", &src_arg, &dst_arg], "", &tree.root, policy.clone());
		assert_eq!((code, capture.err()), (0, String::new()), "{mode:o}");
		let dst = allowed.join(format!("dst{mode:o}"));
		assert_eq!(fs::read(dst.join("f")).expect("copied file"), b"f", "{mode:o}");
		assert_eq!(mode_of(&dst), mode & !umask, "{mode:o} under umask {umask:o}");
	}
	for mode in modes {
		for prefix in ["src", "dst"] {
			set_mode(&allowed.join(format!("{prefix}{mode:o}")), 0o755);
		}
	}
}

/// A [`WriteScope`] that also denies writing any path whose file name contains
/// `part`.
struct DenyNamed {
	scope: WriteScope,
	part:  &'static str,
}

impl PathPolicy for DenyNamed {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.scope.check_read(path)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		if path
			.file_name()
			.is_some_and(|name| name.to_string_lossy().contains(self.part))
		{
			return Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write });
		}
		self.scope.check_write(path)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if request.access != PathAccess::Read {
			self.check_write(path)?;
		}
		self.scope.open(path, request)
	}
}

/// Review M26 of PR #783: the chain of source directories being copied is
/// popped as each one is finished, so two `-L` links to one directory are
/// both copied and neither is taken for a cycle.
#[test]
fn cp_dereferences_two_links_to_one_directory() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir_all(allowed.join("src/shared")).expect("shared");
	fs::write(allowed.join("src/shared/f"), b"f").expect("f");
	for link in ["l1", "l2"] {
		std::os::unix::fs::symlink("shared", allowed.join("src").join(link)).expect("link");
	}
	let policy = Arc::new(WriteScope(allowed.clone()));
	let (code, capture) =
		run_util_with_policy::<Cp>(&["-rL", "allowed/src", "allowed/out"], "", &tree.root, policy);
	assert_eq!((code, capture.err()), (0, String::new()));
	for dir in ["shared", "l1", "l2"] {
		assert_eq!(fs::read(allowed.join("out").join(dir).join("f")).expect(dir), b"f", "{dir}");
	}
}

/// Review M11c of PR #783: `-n` with `-s` or `-l` leaves an existing
/// destination alone and exits 0, as GNU does, instead of failing with
/// "File exists".
#[test]
fn cp_no_clobber_holds_for_made_links() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::write(allowed.join("src"), b"new").expect("src");
	fs::write(allowed.join("existing"), b"old").expect("existing");
	let policy = Arc::new(WriteScope(allowed.clone()));
	let source = fs::metadata(allowed.join("src")).expect("src").ino();
	for flags in ["-ns", "-nl"] {
		let (code, capture) = run_util_with_policy::<Cp>(
			&[flags, "allowed/src", "allowed/existing"],
			"",
			&tree.root,
			policy.clone(),
		);
		assert_eq!((code, capture.err()), (0, String::new()), "{flags}");
		let existing = fs::symlink_metadata(allowed.join("existing")).expect("existing");
		assert!(existing.file_type().is_file(), "{flags}: not replaced by a link");
		assert_ne!(existing.ino(), source, "{flags}: not hard-linked to the source");
		assert_eq!(fs::read(allowed.join("existing")).expect("existing"), b"old", "{flags}");
	}
}

/// Review N1 (race) of PR #783: a source swapped for a FIFO after `cp` looked
/// at it but before it opened it is refused, not waited on, as an operand and
/// inside a tree. A thread keeps renaming a hard link to a FIFO or to a
/// regular file over `d/victim`, so the name always exists. Every run must
/// finish within 5 s; the runs stop at the first that does not, or after 2000.
#[test]
fn cp_does_not_block_on_a_source_swapped_for_a_fifo() {
	use std::{os::unix::ffi::OsStrExt, sync::mpsc, time::Duration};

	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	fs::create_dir(allowed.join("d")).expect("d");
	fs::write(allowed.join("regular"), b"r").expect("regular");
	let fifo = std::ffi::CString::new(allowed.join("fifo").as_os_str().as_bytes()).expect("path");
	// SAFETY: `fifo` is a NUL-terminated path that outlives the call.
	assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
	fs::hard_link(allowed.join("regular"), allowed.join("d/victim")).expect("victim");
	let stop = Arc::new(AtomicBool::new(false));
	let swapper = {
		let (allowed, stop) = (allowed.clone(), Arc::clone(&stop));
		std::thread::spawn(move || {
			for source in ["fifo", "regular"].iter().cycle() {
				if stop.load(Ordering::Relaxed) {
					break;
				}
				fs::hard_link(allowed.join(source), allowed.join("staged")).expect("stage");
				fs::rename(allowed.join("staged"), allowed.join("d/victim")).expect("swap");
			}
		})
	};
	let mut blocked = None;
	for run in 0..2000 {
		let argv: &[&str] = if run % 2 == 0 {
			&["allowed/d/victim", "allowed/out"]
		} else {
			&["-rT", "allowed/d", "allowed/tree"]
		};
		let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
		let (root, policy) = (tree.root.clone(), WriteScope(allowed.clone()));
		let (sender, receiver) = mpsc::channel();
		std::thread::spawn(move || {
			let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
			let (code, capture) = run_util_with_policy::<Cp>(&argv, "", &root, Arc::new(policy));
			let _ = sender.send((code, capture.err()));
		});
		match receiver.recv_timeout(Duration::from_secs(5)) {
			Ok((code, err)) => assert!(
				(code, err.as_str()) == (0, "")
					|| (code == 1 && err.contains("cannot copy special file")),
				"run {run}: {code} {err}"
			),
			Err(_) => {
				blocked = Some(run);
				break;
			},
		}
	}
	stop.store(true, Ordering::Relaxed);
	swapper.join().expect("swapper");
	assert_eq!(blocked, None, "cp blocked on a FIFO swapped in for its source");
}

/// Review N1 of PR #783: a socket cannot be opened, so it is refused by its
/// own type with the special-file error, as a FIFO is.
#[test]
fn cp_refuses_a_socket_source() {
	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	let _socket = std::os::unix::net::UnixListener::bind(allowed.join("sock")).expect("socket");
	let (code, err) =
		run_bounded(&tree.root, WriteScope(allowed.clone()), &["allowed/sock", "allowed/copy"]);
	assert_eq!(code, 1, "{err}");
	assert!(err.contains("cannot copy special file 'allowed/sock'"), "{err}");
	assert!(!allowed.join("copy").exists());
}

// ADR 0054 slice 5: `dd`.

/// Runs `dd` on its own thread and cancels it after `after`. A copy that
/// ignores cancellation fails here instead of hanging the test run.
fn dd_cancelled_after(argv: &[&str], cwd: PathBuf, after: std::time::Duration) -> (i32, Capture) {
	let (mut host, capture) = Host::for_test("dd", Vec::<u8>::new(), cwd);
	let cancel = host.cancel_flag();
	let argv: Vec<String> = std::iter::once("dd")
		.chain(argv.iter().copied())
		.map(str::to_owned)
		.collect();
	let (sender, receiver) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		let parsed = <Dd as clap::Parser>::try_parse_from(argv).expect("dd parses its operands");
		let _ = sender.send(run_caught(parsed, &mut host));
	});
	std::thread::sleep(after);
	cancel.store(true, Ordering::Relaxed);
	let code = receiver
		.recv_timeout(std::time::Duration::from_secs(60))
		.expect("dd stopped within 60 s of cancellation");
	(code, capture)
}

/// ADR 0054 acceptance (slice 5): `of=` under a write-denied root fails,
/// creates nothing and changes nothing.
#[test]
fn dd_refuses_a_write_denied_output() {
	let tree = Tree::new();
	fs::write(tree.root.join("allowed/src"), b"new").expect("src");
	fs::write(tree.root.join("denied/old"), b"old").expect("old");
	let policy = Arc::new(WriteScope(tree.root.join("allowed")));
	for of in ["of=denied/new", "of=denied/old"] {
		let (code, capture) = run_util_with_policy::<Dd>(
			&["if=allowed/src", of, "status=none"],
			"",
			&tree.root,
			policy.clone(),
		);
		assert_eq!(code, 1, "{of}: {}", capture.err());
		assert!(capture.err().contains("sandbox denied write"), "{of}: {}", capture.err());
	}
	assert!(!tree.root.join("denied/new").exists(), "a new output is not created");
	assert_eq!(fs::read(tree.root.join("denied/old")).expect("old"), b"old");
}

/// ADR 0054 D5 and slice 5: `dd` writes to no device but `/dev/null`, and
/// refuses one before it opens it.
#[test]
fn dd_refuses_every_device_but_dev_null() {
	let dir = tempfile::tempdir().expect("workspace");
	let root = dir.path().canonicalize().expect("canonical workspace");
	fs::write(root.join("src"), b"x").expect("src");
	let (code, capture) =
		run_util::<Dd>(&["if=src", "of=/dev/zero", "status=none"], "", root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("refusing to write to device '/dev/zero'"),
		"{}",
		capture.err()
	);
	let (code, capture) = run_util::<Dd>(&["if=src", "of=/dev/null", "status=none"], "", root);
	assert_eq!((code, capture.err()), (0, String::new()));
}

/// ADR 0054 slice 5 and review N1 of PR #783: a FIFO input is refused by its
/// own type after a non-blocking open, so `dd` never waits for a writer.
#[test]
fn dd_refuses_a_fifo_input_without_blocking() {
	use std::os::unix::ffi::OsStrExt;

	let tree = Tree::new();
	let allowed = tree.root.join("allowed");
	let fifo = std::ffi::CString::new(allowed.join("fifo").as_os_str().as_bytes()).expect("path");
	// SAFETY: `fifo` is a NUL-terminated path that outlives the call.
	assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
	let (code, capture) = dd_cancelled_after(
		&["if=allowed/fifo", "status=none"],
		tree.root.clone(),
		std::time::Duration::from_millis(300),
	);
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("cannot read special file 'allowed/fifo'"),
		"{}",
		capture.err()
	);
}

/// ADR 0054 slice 5 acceptance: cancellation stops an endless copy and the
/// statistics are still printed.
#[test]
fn dd_cancellation_stops_an_endless_copy() {
	let tree = Tree::new();
	let (code, capture) = dd_cancelled_after(
		&["if=/dev/zero", "bs=4096"],
		tree.root.clone(),
		std::time::Duration::from_millis(20),
	);
	assert_eq!(code, 130, "{}", capture.err());
	assert!(capture.err().contains("records in"), "{}", capture.err());
}

#[test]
fn dd_copies_with_block_accounting() {
	let tree = Tree::new();
	let (code, capture) = run_util::<Dd>(&["bs=4"], "abcdef", tree.root.clone());
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(capture.stdout(), b"abcdef".to_vec());
	assert!(
		capture
			.err()
			.starts_with("1+1 records in\n1+1 records out\n"),
		"{}",
		capture.err()
	);
	assert!(capture.err().contains("6 bytes copied, "), "{}", capture.err());
}

#[test]
fn dd_skip_and_count_select_blocks_of_the_input() {
	let tree = Tree::new();
	fs::write(tree.root.join("f"), b"0123456789abcdefghijklmnopqrstuvwxyz").expect("f");
	let (code, capture) = run_util::<Dd>(
		&["if=f", "bs=1", "skip=10", "count=20", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.stdout()), (0, b"abcdefghijklmnopqrst".to_vec()));
}

/// Reblocking a large input block into small output blocks must stay linear:
/// each output block is cut from the gathered bytes once, not by copying the
/// whole remainder per block (PR #798 review).
#[test]
fn dd_reblocks_a_large_input_block_in_linear_time() {
	const INPUT: usize = 16 * 1024 * 1024;
	let tree = Tree::new();
	let data: Vec<u8> = (0..INPUT).map(|index| (index % 251) as u8).collect();
	fs::write(tree.root.join("f"), &data).expect("f");
	let started = std::time::Instant::now();
	let (code, capture) = run_util::<Dd>(
		&["if=f", "of=out", "ibs=16777216", "obs=512", "status=none"],
		"",
		tree.root.clone(),
	);
	let elapsed = started.elapsed();
	assert_eq!((code, capture.err()), (0, String::new()));
	assert!(fs::read(tree.root.join("out")).expect("out") == data, "output differs");
	assert!(
		elapsed < std::time::Duration::from_secs(5),
		"reblocking 16 MiB into 512-byte blocks took {elapsed:?}"
	);
}
/// GNU `dd.c`: a read error under `conv=noerror` with `conv=sync` replaces the
/// missing input with a full block of NULs and goes on, so later blocks keep
/// their offsets and the block counts toward `count=` (PR #798 review).
/// `/proc/self/mem` fails with EIO at every unmapped offset.
#[cfg(target_os = "linux")]
#[test]
fn dd_noerror_sync_pads_a_failed_block_with_nuls() {
	let tree = Tree::new();
	let (code, capture) = dd_cancelled_after(
		&["if=/proc/self/mem", "of=out", "ibs=512", "conv=noerror,sync", "count=3", "status=none"],
		tree.root.clone(),
		std::time::Duration::from_secs(2),
	);
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), vec![0u8; 3 * 512]);
}
/// A byte `count=` spends the bytes a padded failed block stepped over, as
/// GNU does by counting that block as a record (PR #798 review).
#[cfg(target_os = "linux")]
#[test]
fn dd_noerror_sync_spends_a_byte_count_on_failed_blocks() {
	let tree = Tree::new();
	let (code, capture) = dd_cancelled_after(
		&[
			"if=/proc/self/mem",
			"of=out",
			"ibs=512",
			"conv=noerror,sync",
			"count=1024B",
			"status=none",
		],
		tree.root.clone(),
		std::time::Duration::from_secs(2),
	);
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), vec![0u8; 1024]);
}
#[test]
fn dd_notrunc_keeps_the_tail_of_an_existing_output() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), b"XXXXXXXX").expect("out");
	let (code, capture) =
		run_util::<Dd>(&["of=out", "conv=notrunc", "status=none"], "ab", tree.root.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), b"abXXXXXX");
}

#[test]
fn dd_excl_and_nocreat_guard_the_output() {
	let tree = Tree::new();
	fs::write(tree.root.join("exists"), b"keep").expect("exists");
	let (code, capture) =
		run_util::<Dd>(&["of=exists", "conv=excl", "status=none"], "new", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("failed to open 'exists': File exists"),
		"{}",
		capture.err()
	);
	let (code, capture) =
		run_util::<Dd>(&["of=missing", "conv=nocreat", "status=none"], "new", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("failed to open 'missing'"), "{}", capture.err());
	assert_eq!(fs::read(tree.root.join("exists")).expect("exists"), b"keep");
	assert!(!tree.root.join("missing").exists());
}

#[test]
fn dd_converts_case_and_swaps_byte_pairs() {
	let tree = Tree::new();
	let (code, capture) = run_util::<Dd>(&["conv=ucase", "status=none"], "abc", tree.root.clone());
	assert_eq!((code, capture.stdout()), (0, b"ABC".to_vec()));
	let (code, capture) = run_util::<Dd>(&["conv=swab", "status=none"], "abcde", tree.root.clone());
	assert_eq!((code, capture.stdout()), (0, b"badce".to_vec()));
	let (code, capture) =
		run_util::<Dd>(&["conv=lcase,ucase", "status=none"], "abc", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("cannot combine lcase and ucase"), "{}", capture.err());
}

#[test]
fn dd_rejects_unknown_operands_and_bad_numbers() {
	let tree = Tree::new();
	let (code, capture) = run_util::<Dd>(&["foo=1"], "", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("unrecognized operand 'foo=1'"), "{}", capture.err());
	let (code, capture) = run_util::<Dd>(&["bs=ab"], "", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(capture.err().contains("invalid number: 'ab'"), "{}", capture.err());
}

/// A policy that writes anywhere and reads nothing beneath one root.
struct ReadDenyBeneath(PathBuf);

impl PathPolicy for ReadDenyBeneath {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		if path.starts_with(&self.0) {
			Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Read })
		} else {
			Ok(())
		}
	}

	fn check_write(&self, _path: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if matches!(request.access, PathAccess::Read | PathAccess::ReadWrite) {
			self.check_read(path)?;
		}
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

/// The largest block size 'dd' accepts (64 MiB). Mirrors MAX_BLOCK_BYTES.
const DD_BLOCK_LIMIT: u64 = 64 * 1024 * 1024;

/// Review fix: a block operand above the limit is refused at parse time, so
/// no buffer of that size is ever allocated. Red before the cap existed.
fn assert_block_limit_refused(operand: &str) {
	let tree = Tree::new();
	let text = format!("{operand}={}", DD_BLOCK_LIMIT + 1);
	let (code, capture) =
		run_util::<Dd>(&[text.as_str(), "count=0", "status=none"], "", tree.root.clone());
	assert_eq!(code, 1, "{text}: {}", capture.err());
	assert!(
		capture
			.err()
			.contains("exceeds the 67108864-byte block limit"),
		"{text}: {}",
		capture.err()
	);
}

#[test]
fn dd_refuses_a_bs_above_the_block_limit() {
	assert_block_limit_refused("bs");
}

#[test]
fn dd_refuses_an_ibs_above_the_block_limit() {
	assert_block_limit_refused("ibs");
}

#[test]
fn dd_refuses_an_obs_above_the_block_limit() {
	assert_block_limit_refused("obs");
}

#[test]
fn dd_refuses_a_cbs_above_the_block_limit() {
	assert_block_limit_refused("cbs");
}

/// Review fix: a terabyte block is refused before 'dd' allocates it. The
/// unguarded build aborted inside the allocator on this operand.
#[test]
fn dd_refuses_a_terabyte_block_before_allocating() {
	let tree = Tree::new();
	let (code, capture) =
		run_util::<Dd>(&["bs=1T", "count=1", "status=none"], "x", tree.root.clone());
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("exceeds the 67108864-byte block limit"),
		"{}",
		capture.err()
	);
}

/// The limit itself is accepted, so the cap is exactly 64 MiB.
#[test]
fn dd_accepts_a_block_at_the_limit() {
	let tree = Tree::new();
	let text = format!("bs={DD_BLOCK_LIMIT}");
	let (code, capture) =
		run_util::<Dd>(&[text.as_str(), "count=0", "status=none"], "", tree.root.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
}

/// Review fix (P2): a FIFO named as output is refused before it is opened. A
/// write-open of a FIFO with no reader blocks in open(2), and cancellation
/// cannot stop it. Red: the copy blocks, so the receive times out.
#[test]
fn dd_refuses_a_fifo_output_without_blocking() {
	use std::os::unix::ffi::OsStrExt;

	let tree = Tree::new();
	let fifo_path = tree.root.join("allowed").join("out-fifo");
	let fifo = std::ffi::CString::new(fifo_path.as_os_str().as_bytes()).expect("path");
	// SAFETY: the fifo path is NUL-terminated and outlives the call.
	assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
	let (mut host, capture) = Host::for_test("dd", Vec::<u8>::new(), tree.root.clone());
	let parsed = <Dd as clap::Parser>::try_parse_from(["dd", "of=allowed/out-fifo", "status=none"])
		.expect("dd parses its operands");
	let (sender, receiver) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		let _ = sender.send(run_caught(parsed, &mut host));
	});
	let code = receiver
		.recv_timeout(std::time::Duration::from_secs(5))
		.expect("dd returned without blocking on the FIFO");
	assert_eq!(code, 1, "{}", capture.err());
	assert!(
		capture
			.err()
			.contains("refusing to write to special file 'allowed/out-fifo'"),
		"{}",
		capture.err()
	);
}

/// Review fix (P2, Bugbot): seek= needs write access to the output only.
/// The copy never reads of=, so a write-allowed, read-denied path must work.
/// The output keeps its first two bytes and gets the new block after them.
#[test]
fn dd_seek_needs_only_write_access_to_the_output() {
	let tree = Tree::new();
	fs::write(tree.root.join("allowed/src"), b"zz").expect("src");
	fs::write(tree.root.join("denied/old"), b"ABCDEFGH").expect("old");
	let policy = Arc::new(ReadDenyBeneath(tree.root.join("denied")));
	let (code, capture) = run_util_with_policy::<Dd>(
		&["if=allowed/src", "of=denied/old", "bs=2", "seek=1", "status=none"],
		"",
		&tree.root,
		policy,
	);
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(fs::read(tree.root.join("denied/old")).expect("old"), b"ABzz");
}

/// Review fix (P2, Bugbot): GNU decides conv=sparse holes per assembled output
/// block. Here the zero input fragment sits inside a block that also holds
/// data, so that block must be written, not seeked over. Red: the fragment was
/// seeked over and the old bytes survived.
#[test]
fn dd_conv_sparse_decides_holes_per_output_block() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), b"XXXXXX").expect("out");
	let (code, capture) = run_util::<Dd>(
		&["ibs=2", "obs=4", "conv=sparse", "conv=notrunc", "of=out", "status=none"],
		"\x01\x01\x00\x00\x02\x02",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), b"\x01\x01\x00\x00\x02\x02");
}

/// Review fix: conv=block writes its padded output in block-sized pieces. 512
/// newlines at cbs=8192 are 4 MiB, which is 8192 full 512-byte records out, not
/// one unbounded write. Red: the old code wrote one 4 MiB block.
#[test]
fn dd_conv_block_writes_output_in_block_sized_pieces() {
	let tree = Tree::new();
	let (code, capture) =
		run_util::<Dd>(&["bs=512", "cbs=8192", "conv=block"], &"\n".repeat(512), tree.root.clone());
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(capture.stdout().len(), 512 * 8192);
	assert!(
		capture
			.err()
			.starts_with("1+0 records in\n8192+0 records out\n"),
		"{}",
		capture.err()
	);
}

/// One bs= block of the sparse tests.
const SPARSE_BLOCK: usize = 64 * 1024;
/// The byte that marks output the copy must leave alone.
const OLD_BYTE: u8 = b'X';

fn dd_block(byte: u8) -> Vec<u8> {
	vec![byte; SPARSE_BLOCK]
}

/// Checks that the zero run conv=sparse seeked over is a hole, so the file
/// allocates less than its length. Linux only: on this Mac st_blocks counts the
/// full length even for GNU dd's own output, so there is nothing to compare.
fn assert_has_hole(path: &Path, len: usize) {
	#[cfg(target_os = "linux")]
	{
		let allocated = fs::metadata(path).expect("stat").blocks() * 512;
		assert!(allocated < len as u64, "{allocated} bytes allocated of {len}: no hole");
	}
	#[cfg(not(target_os = "linux"))]
	let _ = (path, len);
}

/// Review round 3 (PR #798): the gather loop observes cancellation. With obs=1
/// a 64 MiB block is 64 Mi one-byte writes, so cancelling after 50 ms must stop
/// it inside the loop. Red before the fix: the loop never checks.
#[test]
fn dd_cancellation_stops_the_gather_loop() {
	let tree = Tree::new();
	let (code, capture) = dd_cancelled_after(
		&["if=/dev/zero", "ibs=64M", "count=1", "obs=1", "of=/dev/null"],
		tree.root.clone(),
		std::time::Duration::from_millis(50),
	);
	assert_eq!(code, 130, "{}", capture.err());
	assert!(capture.err().contains("records in"), "{}", capture.err());
}

/// Review round 3 (PR #798), GNU dd 9.12: oflag=append without conv=notrunc
/// cuts the output first, so "ab" replaces XXXXXXXX. Red before the fix: the
/// old open kept the old bytes and appended.
#[test]
fn dd_append_truncates_the_output_without_notrunc() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), b"XXXXXXXX").expect("out");
	let (code, capture) =
		run_util::<Dd>(&["of=out", "oflag=append", "status=none"], "ab", tree.root.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), b"ab");
}

/// GNU dd 9.12: with conv=notrunc an append copy keeps the old bytes.
#[test]
fn dd_append_keeps_the_old_bytes_with_notrunc() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), b"XXXXXXXX").expect("out");
	let (code, capture) = run_util::<Dd>(
		&["of=out", "oflag=append", "conv=notrunc", "status=none"],
		"ab",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), b"XXXXXXXXab");
}

/// GNU dd 9.12: with seek= an append copy is cut at the seek position, so
/// AAAAAAAAAA with seek=1 and "BB" becomes ABB.
#[test]
fn dd_append_with_seek_is_cut_at_the_seek_position() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), b"AAAAAAAAAA").expect("out");
	let (code, capture) = run_util::<Dd>(
		&["of=out", "oflag=append", "seek=1", "bs=1", "status=none"],
		"BB",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), b"ABB");
}

/// conv=sparse seeks over an all-zero output block, which leaves a hole in the
/// middle of the file. Bytes match GNU dd 9.12 (bs=65536 conv=sparse, file
/// input).
#[test]
fn dd_sparse_makes_a_zero_block_in_the_middle_a_hole() {
	let tree = Tree::new();
	let data = [dd_block(1), dd_block(0), dd_block(2)].concat();
	fs::write(tree.root.join("in"), &data).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "conv=sparse", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), data);
	assert_has_hole(&tree.root.join("out"), data.len());
}

/// A zero block at the end is seeked over too, and the file still ends where
/// the copy did: GNU dd 9.12 gives two blocks.
#[test]
fn dd_sparse_keeps_the_length_of_a_zero_tail() {
	let tree = Tree::new();
	let data = [dd_block(1), dd_block(0)].concat();
	fs::write(tree.root.join("in"), &data).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "conv=sparse", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), data);
	assert_has_hole(&tree.root.join("out"), data.len());
}

/// A final partial zero block keeps the length too: GNU dd 9.12 gives 1.5
/// blocks.
#[test]
fn dd_sparse_keeps_the_length_of_a_partial_zero_tail() {
	let tree = Tree::new();
	let mut data = dd_block(1);
	data.resize(data.len() + SPARSE_BLOCK / 2, 0);
	fs::write(tree.root.join("in"), &data).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "conv=sparse", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), data);
	assert_has_hole(&tree.root.join("out"), data.len());
}

/// Under notrunc a zero block is still seeked over, so the old bytes stay where
/// it lies. GNU dd 9.12 gives one block, an X block, then two.
#[test]
fn dd_sparse_keeps_old_bytes_under_a_zero_block() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 3 * SPARSE_BLOCK]).expect("out");
	let input = [dd_block(1), dd_block(0), dd_block(2)].concat();
	fs::write(tree.root.join("in"), &input).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "conv=sparse,notrunc", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	let expected = [dd_block(1), vec![OLD_BYTE; SPARSE_BLOCK], dd_block(2)].concat();
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), expected);
}

/// The sparse decision is per output block, not per input read (GNU dd 9.12,
/// ibs=2 obs=4). The block 1 1 0 0 is not all zero, so it is written with its
/// zeros. A decision per read would seek over the 0 0 pair and keep the X.
#[test]
fn dd_sparse_writes_an_output_block_that_mixes_zeros() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 8]).expect("out");
	let (code, capture) = run_util::<Dd>(
		&["ibs=2", "obs=4", "conv=sparse,notrunc", "of=out", "status=none"],
		"\x01\x01\x00\x00\x02\x02\x02\x02",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(
		fs::read(tree.root.join("out")).expect("out"),
		b"\x01\x01\x00\x00\x02\x02\x02\x02".to_vec()
	);
}

/// ibs above obs (GNU dd 9.12, ibs=8 obs=4): each 4-byte output block is
/// decided alone. The input 0000 1111 then 8 zeros gives X X X X, 1 1 1 1, then
/// 8 X.
#[test]
fn dd_sparse_decides_each_output_block_when_ibs_exceeds_obs() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 16]).expect("out");
	let (code, capture) = run_util::<Dd>(
		&["ibs=8", "obs=4", "conv=sparse,notrunc", "of=out", "status=none"],
		"\x00\x00\x00\x00\x01\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	let expected = [vec![OLD_BYTE; 4], vec![1; 4], vec![OLD_BYTE; 8]].concat();
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), expected);
}

/// ibs below obs (GNU dd 9.12, ibs=2 obs=8): a non-zero output block is written
/// whole, its leading zero pair included.
#[test]
fn dd_sparse_writes_a_block_whose_leading_pair_is_zero() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 8]).expect("out");
	let (code, capture) = run_util::<Dd>(
		&["ibs=2", "obs=8", "conv=sparse,notrunc", "of=out", "status=none"],
		"\x00\x00\x01\x01\x00\x00\x00\x00",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(
		fs::read(tree.root.join("out")).expect("out"),
		b"\x00\x00\x01\x01\x00\x00\x00\x00".to_vec()
	);
}

/// ibs below obs (GNU dd 9.12, ibs=2 obs=8): four zero pairs make one all-zero
/// output block, which is seeked over, so the X bytes stay. Then 8 ones.
#[test]
fn dd_sparse_seeks_over_a_zero_block_built_from_small_reads() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 16]).expect("out");
	let input = format!("{}{}", "\x00".repeat(8), "\x01".repeat(8));
	let (code, capture) = run_util::<Dd>(
		&["ibs=2", "obs=8", "conv=sparse,notrunc", "of=out", "status=none"],
		&input,
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	let expected = [vec![OLD_BYTE; 8], vec![1; 8]].concat();
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), expected);
}

/// seek= with sparse and no notrunc (GNU dd 9.12): the output is cut at the
/// seek position, the zero block becomes a hole, and the ones land after it.
#[test]
fn dd_sparse_with_seek_cuts_then_leaves_a_hole() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 3 * SPARSE_BLOCK]).expect("out");
	let input = [dd_block(0), dd_block(1)].concat();
	fs::write(tree.root.join("in"), &input).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "seek=1", "conv=sparse", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	let expected = [vec![OLD_BYTE; SPARSE_BLOCK], dd_block(0), dd_block(1)].concat();
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), expected);
	assert_has_hole(&tree.root.join("out"), expected.len());
}

/// seek= with sparse and notrunc (GNU dd 9.12): the bytes before the seek point
/// stay, and the zero block keeps the old bytes under it.
#[test]
fn dd_sparse_with_seek_and_notrunc_keeps_the_old_bytes() {
	let tree = Tree::new();
	fs::write(tree.root.join("out"), vec![OLD_BYTE; 3 * SPARSE_BLOCK]).expect("out");
	let input = [dd_block(0), dd_block(1)].concat();
	fs::write(tree.root.join("in"), &input).expect("in");
	let (code, capture) = run_util::<Dd>(
		&["if=in", "of=out", "bs=65536", "seek=1", "conv=sparse,notrunc", "status=none"],
		"",
		tree.root.clone(),
	);
	assert_eq!((code, capture.err()), (0, String::new()));
	let expected = [vec![OLD_BYTE; 2 * SPARSE_BLOCK], dd_block(1)].concat();
	assert_eq!(fs::read(tree.root.join("out")).expect("out"), expected);
}
