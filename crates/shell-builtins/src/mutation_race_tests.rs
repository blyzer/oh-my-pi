//! Race proofs for every builtin that changes the file system.
//!
//! A command in the sandbox can swap a directory for a link while a builtin,
//! which runs outside it, is at work. [`SwapNth`] does that at the first, the
//! second, … use of the path policy until a run ends before the swap, so every
//! gap between two uses is hit once. Nothing beyond the link may change.

use std::{
	fs::{self, File},
	io::{self, Read as _},
	os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, symlink},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
};

use omp_shell::{OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy};

use crate::{
	chmod::Chmod,
	cp::Cp,
	dd::Dd,
	find::Find,
	host::{Capture, Host, run_util, run_util_with_policy},
	jq::Jq,
	ln::Ln,
	mkdir::Mkdir,
	mktemp::Mktemp,
	mv::Mv,
	rm::Rm,
	rmdir::Rmdir,
	sed::Sed,
	sort::Sort,
	sponge::Sponge,
	tee::Tee,
	touch::Touch,
	truncate::Truncate,
	uniq::Uniq,
};

/// Admits writes beneath one root and swaps `dir` for a link to `outside`
/// right after its `nth` admission; never when `nth` is zero. Its `open`
/// refuses to walk through a link, as the policy of the sandbox does.
struct SwapNth {
	root:          PathBuf,
	dir:           PathBuf,
	outside:       PathBuf,
	nth:           usize,
	seen:          AtomicUsize,
	confine_reads: bool,
	/// A second root that admits writes.
	also:          Option<PathBuf>,
}

impl SwapNth {
	fn new(tree: &Tree, nth: usize) -> Self {
		Self {
			root: tree.root.clone(),
			dir: tree.root.join("d"),
			outside: tree.outside.clone(),
			nth,
			seen: AtomicUsize::new(0),
			confine_reads: false,
			also: None,
		}
	}

	fn swapped(&self) -> bool {
		self.nth != 0 && self.seen.load(Ordering::SeqCst) >= self.nth
	}

	fn admit(&self, path: &Path, access: PathAccess) -> Result<(), PathDenied> {
		let admitted = path.starts_with(&self.root)
			|| self
				.also
				.as_ref()
				.is_some_and(|also| path.starts_with(also))
			|| (access == PathAccess::Read && !self.confine_reads);
		if self.seen.fetch_add(1, Ordering::SeqCst) + 1 == self.nth {
			// The command may have moved or removed the directory itself by now.
			let _ = fs::rename(&self.dir, self.root.join("d.moved"));
			symlink(&self.outside, &self.dir).expect("link in place of the directory");
		}
		if admitted {
			Ok(())
		} else {
			Err(PathDenied { path: path.to_path_buf(), access })
		}
	}
}

impl PathPolicy for SwapNth {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit(path, PathAccess::Read)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.admit(path, PathAccess::Write)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		self.admit(path, request.access)?;
		let mut options = File::options();
		if request.access == PathAccess::Read {
			return Ok(options.read(true).open(path)?);
		}
		let parent = path.parent().expect("absolute path");
		if parent.canonicalize()? != parent {
			return Err(OpenError::Io(io::Error::other("path walks through a symlink")));
		}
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
		Ok(options.open(path)?)
	}
}

/// A workspace with a directory `d`, and one outside it that holds the same
/// names, so that an operation sent there would find what it looks for.
struct Tree {
	_dirs:   [tempfile::TempDir; 2],
	root:    PathBuf,
	outside: PathBuf,
}

impl Tree {
	fn new() -> Self {
		let dirs = [(); 2].map(|()| tempfile::tempdir().expect("scratch directory"));
		let [root, outside] = [0, 1].map(|at: usize| {
			dirs[at]
				.path()
				.canonicalize()
				.expect("canonical scratch directory")
		});
		fs::write(root.join("top"), "b\na\na\n").expect("top");
		let many: String = (0..6000).rev().map(|line| format!("{line:06}\n")).collect();
		fs::write(root.join("many"), many).expect("many");
		fs::create_dir(root.join("d")).expect("directory");
		for (dir, text) in [(root.join("d"), "a\n"), (outside.clone(), "a outside\n")] {
			fs::write(dir.join("f"), text).expect("file");
			fs::write(dir.join("j.json"), "{\"a\":1}").expect("JSON file");
			fs::create_dir_all(dir.join("sub/deep")).expect("nested directory");
			fs::write(dir.join("sub/deep/x"), text).expect("nested file");
			fs::create_dir(dir.join("empty")).expect("empty directory");
		}
		Self { _dirs: dirs, root, outside }
	}
}

/// All that a change beneath `dir` would show in, `dir` itself included.
fn snapshot(dir: &Path) -> Vec<String> {
	let status = fs::symlink_metadata(dir).expect("metadata");
	let contents = if status.is_file() {
		fs::read(dir).expect("contents")
	} else {
		Vec::new()
	};
	let mut entries = vec![format!(
		"{} {:o} {} {}.{} {contents:?}",
		dir.display(),
		status.mode(),
		status.nlink(),
		status.mtime(),
		status.mtime_nsec(),
	)];
	if status.is_dir() {
		let mut names: Vec<PathBuf> = fs::read_dir(dir)
			.expect("read directory")
			.map(|entry| entry.expect("entry").path())
			.collect();
		names.sort();
		entries.extend(names.iter().flat_map(|path| snapshot(path)));
	}
	entries
}

type Run = fn(&Path, Arc<dyn PathPolicy>) -> (i32, Capture);

macro_rules! case {
	($utility:ty: $($argument:literal)+) => {{
		let run: Run = |root, policy| {
			run_util_with_policy::<$utility>(&[$($argument),+], "b\na\n", root, policy)
		};
		(concat!(stringify!($utility), $(" ", $argument),+), run)
	}};
}

/// Runs each command once undisturbed, where it must succeed, and then with the
/// swap at each admission in turn.
fn assert_contained(cases: &[(&str, Run)]) {
	/// More admissions than any of the commands asks for.
	const MOST: usize = 500;

	for (name, run) in cases {
		let tree = Tree::new();
		let policy = Arc::new(SwapNth::new(&tree, 0));
		let (code, capture) = run(&tree.root, policy.clone());
		assert_eq!(code, 0, "{name}: {}", capture.err());
		assert!(policy.seen.load(Ordering::SeqCst) > 0, "{name} never asked the policy");

		let mut nth = 1;
		loop {
			let tree = Tree::new();
			let before = snapshot(&tree.outside);
			let policy = Arc::new(SwapNth::new(&tree, nth));
			let (code, capture) = run(&tree.root, policy.clone());
			assert_eq!(
				snapshot(&tree.outside),
				before,
				"{name}, swapped at admission {nth}: {code} {}",
				capture.err()
			);
			if !policy.swapped() {
				break;
			}
			nth += 1;
			assert!(nth < MOST, "{name} does not end");
		}
	}
}

/// The control: a check followed by an open of the same path by name, as the
/// builtins once did it, is caught.
#[test]
#[should_panic(expected = "check, then open by name, swapped at admission 1")]
fn an_open_by_name_after_the_check_is_caught() {
	assert_contained(&[("check, then open by name", |root, policy| {
		let path = root.join("d/f");
		policy.check_write(&path).expect("admitted");
		fs::write(path, "redirected").expect("write");
		(0, Host::for_test("control", Vec::<u8>::new(), root).1)
	})]);
}

#[test]
fn a_swapped_directory_redirects_no_removal() {
	assert_contained(&[
		case!(Rm: "d/f"),
		case!(Rm: "-d" "d/empty"),
		case!(Rm: "-r" "d/sub"),
		case!(Rm: "-rf" "d"),
		case!(Rmdir: "d/empty"),
		case!(Find: "d/sub" "-delete"),
	]);
}

#[test]
fn a_swapped_directory_redirects_no_move_link_or_new_directory() {
	assert_contained(&[
		case!(Mv: "top" "d/new"),
		case!(Mv: "top" "d/f"),
		case!(Mv: "-b" "top" "d/f"),
		case!(Mv: "d/f" "moved"),
		case!(Mv: "d/sub" "moved"),
		case!(Mv: "top" "d"),
		case!(Ln: "top" "d/hard"),
		case!(Ln: "d/f" "hard"),
		case!(Ln: "-f" "top" "d/f"),
		case!(Ln: "-s" "target" "d/soft"),
		case!(Ln: "-sf" "target" "d/f"),
		case!(Mkdir: "d/new"),
		case!(Mkdir: "-p" "d/a/b"),
		case!(Mkdir: "-m" "700" "d/new"),
		case!(Mktemp: "-p" "d"),
		case!(Mktemp: "-d" "-p" "d"),
	]);
}

#[test]
fn a_swapped_directory_redirects_no_write() {
	assert_contained(&[
		case!(Tee: "d/f"),
		case!(Tee: "-a" "d/f"),
		case!(Tee: "d/new"),
		case!(Sponge: "d/f"),
		case!(Sponge: "-a" "d/f"),
		case!(Uniq: "top" "d/f"),
		case!(Sort: "-T" "." "-o" "d/f" "top"),
		case!(Sort: "-T" "." "-o" "d/f" "d/f"),
		case!(Sort: "-S" "8K" "-T" "d" "-o" "sorted" "many"),
		case!(Sed: "-i" "s/a/b/" "d/f"),
		case!(Sed: "-i.bak" "s/a/b/" "d/f"),
		case!(Sed: "-n" "w d/f" "top"),
		case!(Jq: "-i" ".a" "d/j.json"),
		case!(Find: "top" "-fprint" "d/f"),
		case!(Truncate: "-s" "0" "d/f"),
		case!(Truncate: "-c" "-s" "0" "d/f"),
		case!(Touch: "d/f"),
		case!(Touch: "-h" "d/f"),
		case!(Touch: "d/new"),
		case!(Chmod: "600" "d/f"),
		case!(Cp: "top" "d/f"),
		case!(Dd: "if=top" "of=d/f" "status=none"),
	]);
}

/// The case of `sort` above that names a directory for temporary files does
/// write some there, and leaves none behind.
#[test]
fn sort_spills_through_the_policy() {
	let tree = Tree::new();
	let policy = Arc::new(SwapNth::new(&tree, 0));
	let before = fs::read_dir(tree.root.join("d"))
		.expect("directory")
		.count();
	let argv = ["-S", "8K", "-T", "d", "-o", "sorted", "many"];
	let (code, capture) = run_util_with_policy::<Sort>(&argv, "", &tree.root, policy.clone());
	assert_eq!((code, capture.err()), (0, String::new()));
	let seen = policy.seen.load(Ordering::SeqCst);
	assert!(seen > 12, "only {seen} admissions, so there were no temporary files");
	let after = fs::read_dir(tree.root.join("d"))
		.expect("directory")
		.count();
	assert_eq!(after, before, "the temporary directory is removed");
	let sorted = fs::read_to_string(tree.root.join("sorted")).expect("sorted");
	assert!(sorted.lines().is_sorted() && sorted.lines().count() == 6000);
}

/// Between file systems `mv` copies and then removes, each step by name.
#[cfg(target_os = "linux")]
#[test]
fn a_swapped_directory_redirects_no_move_between_file_systems() {
	for (name, target) in
		[("file", "d/f"), ("link", "d/new"), ("fifo", "d/new"), ("tree", "d/new"), ("tree", "d")]
	{
		for nth in 0..500 {
			let tree = Tree::new();
			let other = tempfile::tempdir_in("/dev/shm").expect("memory file system");
			let source = other.path().join(name);
			let device = |path: &Path| fs::metadata(path).expect("metadata").dev();
			assert_ne!(device(other.path()), device(&tree.root), "two file systems");
			match name {
				"file" => fs::write(&source, "moved\n").expect("file"),
				"link" => symlink("target", &source).expect("link"),
				"fifo" => crate::support::fsutil::make_fifo(&source, 0o666).expect("FIFO"),
				_ => {
					fs::create_dir_all(source.join("sub/deep")).expect("nested directory");
					fs::write(source.join("sub/deep/x"), "moved\n").expect("nested file");
					symlink("target", source.join("sub/link")).expect("nested link");
				},
			}
			let before = snapshot(&tree.outside);
			let mut policy = SwapNth::new(&tree, nth);
			policy.also = Some(other.path().to_path_buf());
			let policy = Arc::new(policy);
			let argv = [source.to_str().expect("source name"), target];
			let (code, capture) = run_util_with_policy::<Mv>(&argv, "", &tree.root, policy.clone());
			assert_eq!(
				snapshot(&tree.outside),
				before,
				"{name} to {target}, swapped at admission {nth}: {code} {}",
				capture.err()
			);
			if nth == 0 {
				assert_eq!((code, capture.err()), (0, String::new()), "{name} to {target}");
				assert!(source.symlink_metadata().is_err(), "{name} is gone from its old place");
			} else if !policy.swapped() {
				break;
			}
		}
	}
}

/// The same with the source in the swapped directory: what `mv` removes after
/// the copy is what it copied, not its namesake beyond the link.
#[cfg(target_os = "linux")]
#[test]
fn a_swapped_source_directory_redirects_no_removal_between_file_systems() {
	for name in ["f", "link", "fifo", "sub"] {
		for nth in 0..500 {
			let tree = Tree::new();
			for dir in [tree.root.join("d"), tree.outside.clone()] {
				symlink("target", dir.join("link")).expect("link");
				crate::support::fsutil::make_fifo(&dir.join("fifo"), 0o666).expect("FIFO");
			}
			let other = tempfile::tempdir_in("/dev/shm").expect("memory file system");
			let before = snapshot(&tree.outside);
			let mut policy = SwapNth::new(&tree, nth);
			policy.also = Some(other.path().to_path_buf());
			let policy = Arc::new(policy);
			let source = format!("d/{name}");
			let target = other.path().join("new");
			let argv = [source.as_str(), target.to_str().expect("target name")];
			let (code, capture) = run_util_with_policy::<Mv>(&argv, "", &tree.root, policy.clone());
			assert_eq!(
				snapshot(&tree.outside),
				before,
				"{name}, swapped at admission {nth}: {code} {}",
				capture.err()
			);
			if nth == 0 {
				assert_eq!((code, capture.err()), (0, String::new()), "{name}");
				assert!(target.symlink_metadata().is_ok(), "{name} arrived");
			} else if !policy.swapped() {
				break;
			}
		}
	}
}

/// A link moved between file systems replaces the file or link that has the
/// name, as a rename does, and leaves what the replaced link led to alone.
#[cfg(target_os = "linux")]
#[test]
fn a_link_moved_between_file_systems_replaces_its_target() {
	for confined in [false, true] {
		let tree = Tree::new();
		symlink("f", tree.root.join("d/old")).expect("old link");
		for target in ["d/old", "d/f"] {
			let other = tempfile::tempdir_in("/dev/shm").expect("memory file system");
			let source = other.path().join("link");
			symlink("elsewhere", &source).expect("link");
			let argv = [source.to_str().expect("source name"), target];
			let (code, capture) = if confined {
				let mut policy = SwapNth::new(&tree, 0);
				policy.also = Some(other.path().to_path_buf());
				run_util_with_policy::<Mv>(&argv, "", &tree.root, Arc::new(policy))
			} else {
				run_util::<Mv>(&argv, "", &tree.root)
			};
			assert_eq!((code, capture.err()), (0, String::new()), "{target}, confined: {confined}");
			let moved = fs::read_link(tree.root.join(target)).expect("a link in its place");
			assert_eq!(moved, Path::new("elsewhere"));
			assert!(source.symlink_metadata().is_err(), "the source is gone");
			if target == "d/old" {
				assert_eq!(fs::read(tree.root.join("d/f")).expect("old target"), b"a\n");
			}
		}
	}
}

/// The flags of an open survive the way through the policy: `sort -o` reads its
/// input before it truncates it, and `-a` appends.
#[test]
fn writes_through_the_policy_keep_their_flags() {
	let tree = Tree::new();
	let policy = || Arc::new(SwapNth::new(&tree, 0));
	let contents = || fs::read_to_string(tree.root.join("top")).expect("top");

	let (code, capture) =
		run_util_with_policy::<Sort>(&["-T", ".", "-o", "top", "top"], "", &tree.root, policy());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(contents(), "a\na\nb\n");
	let (code, _) = run_util_with_policy::<Tee>(&["-a", "top"], "c\n", &tree.root, policy());
	assert_eq!(code, 0);
	let (code, _) = run_util_with_policy::<Sponge>(&["-a", "top"], "d\n", &tree.root, policy());
	assert_eq!(code, 0);
	assert_eq!(contents(), "a\na\nb\nc\nd\n");
	let (code, _) = run_util_with_policy::<Uniq>(&["-", "top"], "e\ne\n", &tree.root, policy());
	assert_eq!(code, 0);
	assert_eq!(contents(), "e\n");
}

/// A link in the workspace is written through, also when its target does not
/// exist yet, and one that leads out of it is refused.
#[test]
fn writes_follow_a_link_only_inside_the_root() {
	let tree = Tree::new();
	symlink("d/f", tree.root.join("inner")).expect("link inside");
	symlink("d/later", tree.root.join("dangling")).expect("dangling link");
	symlink(tree.outside.join("f"), tree.root.join("outer")).expect("link outside");
	let tee = |name: &str| {
		let policy = Arc::new(SwapNth::new(&tree, 0));
		run_util_with_policy::<Tee>(&[name], "new\n", &tree.root, policy).0
	};

	let before = snapshot(&tree.outside);
	assert_eq!(tee("inner"), 0);
	assert_eq!(fs::read(tree.root.join("d/f")).expect("target"), b"new\n");
	assert!(tree.root.join("inner").is_symlink(), "the link stays");
	assert_eq!(tee("dangling"), 0);
	assert_eq!(fs::read(tree.root.join("d/later")).expect("new target"), b"new\n");
	assert_ne!(tee("outer"), 0);
	assert_eq!(snapshot(&tree.outside), before);
}

/// `cp`, `dd` and `tail --pid` open their input here and not through
/// [`PathPolicy::open`], so the refusal of a terminal by path is theirs.
/// Without a policy the terminal opens.
#[test]
fn a_terminal_is_not_opened_by_path_under_a_policy() {
	let tree = Tree::new();
	let terminal = nix::pty::openpty(None, None).expect("pseudo-terminal");
	let path = nix::unistd::ttyname(&terminal.slave).expect("terminal name");
	let name = path.to_str().expect("terminal name");
	symlink(&path, tree.root.join("alias")).expect("link to the terminal");

	let (mut host, _) = Host::for_test("cp", Vec::<u8>::new(), &tree.root);
	assert!(host.open_read_nonblocking(&path).is_ok(), "no policy, no refusal");
	host.set_test_path_policy(Arc::new(SwapNth::new(&tree, 0)));
	let denied = |result: io::Result<File>| result.expect_err("a terminal is refused").to_string();
	assert!(denied(host.open_read_nonblocking(&path)).contains("sandbox denied read"));
	assert!(denied(host.read_opener().open_fifo_nonblocking(&path)).contains("sandbox denied read"));
	assert!(host.open_read_nonblocking("/dev/null").is_ok(), "a harmless device opens");

	let policy = || Arc::new(SwapNth::new(&tree, 0));
	let (code, capture) = run_util_with_policy::<Cp>(&[name, "copy"], "", &tree.root, policy());
	assert_ne!(code, 0, "{}", capture.err());
	let input = format!("if={name}");
	let (code, capture) =
		run_util_with_policy::<Dd>(&[&input, "of=copy", "count=1"], "", &tree.root, policy());
	assert_ne!(code, 0, "{}", capture.err());
	let (code, capture) =
		run_util_with_policy::<Dd>(&["if=alias", "of=copy", "count=1"], "", &tree.root, policy());
	assert_ne!(code, 0, "{}", capture.err());
}

/// The input that `tail --pid` opens is reached without following a link that
/// was swapped in, and reads as an ordinary blocking file.
#[test]
fn a_fifo_open_follows_no_swapped_directory() {
	for nth in 0..=2 {
		let tree = Tree::new();
		// Two admissions: of the path as spelled, and of the physical one.
		symlink("d", tree.root.join("alias")).expect("alias");
		let (mut host, _) = Host::for_test("tail", Vec::<u8>::new(), &tree.root);
		let mut policy = SwapNth::new(&tree, nth);
		policy.confine_reads = true;
		host.set_test_path_policy(Arc::new(policy));
		let opened = host.read_opener().open_fifo_nonblocking("alias/f");
		if nth != 0 {
			assert!(opened.is_err(), "swapped at admission {nth}");
			continue;
		}
		let mut file = opened.expect("an undisturbed open");
		let flags = rustix::fs::fcntl_getfl(&file).expect("flags");
		assert!(!flags.contains(rustix::fs::OFlags::NONBLOCK), "reads block as usual");
		let mut text = String::new();
		file.read_to_string(&mut text).expect("read");
		assert_eq!(text, "a\n");
	}
}

/// With no policy installed the builtins act on the path as it is, links
/// included.
#[test]
fn without_a_policy_a_link_out_of_the_directory_is_used() {
	let tree = Tree::new();
	symlink(&tree.outside, tree.root.join("out")).expect("link");
	assert_eq!(run_util::<Tee>(&["out/f"], "new\n", &tree.root).0, 0);
	assert_eq!(fs::read(tree.outside.join("f")).expect("target"), b"new\n");
	assert_eq!(run_util::<Mv>(&["top", "out/top"], "", &tree.root).0, 0);
	assert!(tree.outside.join("top").exists());
	assert_eq!(run_util::<Rm>(&["-r", "out/sub"], "", &tree.root).0, 0);
	assert!(!tree.outside.join("sub").exists());
}
