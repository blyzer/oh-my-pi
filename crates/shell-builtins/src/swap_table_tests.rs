//! What a builtin does when an entry changes between the path policy's answer
//! and the system call that acts on it.
//!
//! [`operations`] lists every operation that opens or changes an entry. Each is
//! run with each [`Swap`] of each entry it touches, made at each point it
//! reaches: at every answer of the policy, inside the policy's open, and before
//! every call of the seams (`support::pause`). Nothing depends on timing, so a
//! failure names the operation, the swap and the point, and repeats.
//!
//! `mutation_race_tests` swaps one directory at each admission; here every kind
//! of swap happens at every point, and reads count too.

use std::{
	collections::{BTreeMap, BTreeSet},
	fs::{self, File},
	io,
	os::{
		fd::OwnedFd,
		unix::{
			ffi::OsStrExt as _,
			fs::{MetadataExt as _, PermissionsExt as _, symlink},
		},
	},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

use omp_shell::{
	OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy, extensions::DefaultShellExtensions,
};
use parking_lot::Mutex;
use rustix::fs::{Mode, OFlags};

use crate::{
	cat::Cat,
	chmod::Chmod,
	cp::Cp,
	dd::Dd,
	find::Find,
	host::{Capture, run_util_with_policy},
	jq::Jq,
	ln::Ln,
	mkdir::Mkdir,
	mktemp::Mktemp,
	mv::Mv,
	rm::Rm,
	rmdir::Rmdir,
	sd::Sd,
	sed::Sed,
	sort::Sort,
	sponge::Sponge,
	support::{fsutil::make_fifo, pause},
	tail::Tail,
	tee::Tee,
	touch::Touch,
	truncate::Truncate,
	uniq::Uniq,
};

/// In the contents, names and link targets of what the policy protects. Longer
/// than the harmless files of a [`Tree`], which need no look inside then.
const SECRET: &str = "PROTECTED";
/// Stands for the directory on another file system in arguments and entries.
const OTHER: &str = "{other}";
/// How long one run may take before it counts as hanging. No run waits for this
/// to show that it does not hang: [`Judge`] sees a wait instead of suffering
/// it.
const PATIENCE: Duration = Duration::from_secs(60);

/// One change a command in the sandbox could make while a builtin runs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Swap {
	/// The entry becomes a link to its protected namesake.
	Link,
	/// The entry becomes a FIFO that nobody else opens.
	Fifo,
	/// The entry becomes a directory that is not empty.
	Directory,
	/// The entry becomes another name of its protected namesake.
	HardLink,
	/// The entry's directory becomes a link to the protected one.
	ParentLink,
	/// The entry's directory is moved elsewhere and nothing takes its place.
	ParentMoved,
	/// The link the operand goes through is turned to the protected directory.
	DirectoryLinkTarget,
	/// The link that is the operand is turned to the protected file.
	FileLinkTarget,
}

impl Swap {
	const ALL: [Self; 8] = [
		Self::Link,
		Self::Fifo,
		Self::Directory,
		Self::HardLink,
		Self::ParentLink,
		Self::ParentMoved,
		Self::DirectoryLinkTarget,
		Self::FileLinkTarget,
	];

	/// The arguments that make an operation go through what this swap turns.
	fn argument(self, argument: &str) -> String {
		match self {
			Self::DirectoryLinkTarget => argument.replace("d/", "l/"),
			Self::FileLinkTarget => argument.replace("d/f", "a"),
			_ => argument.to_owned(),
		}
	}

	/// Why this swap of `entry` says nothing about `operation`, if it does not.
	fn exempt(self, operation: &Operation, entry: &str, tree: &Tree) -> Option<&'static str> {
		let first = operation.entries.first() == Some(&entry);
		let unchanged = || {
			operation
				.argv
				.iter()
				.all(|argument| self.argument(argument) == *argument)
		};
		match self {
			Self::Link | Self::Fifo | Self::Directory => None,
			Self::HardLink if entry.starts_with(OTHER) => Some("no hard link between file systems"),
			Self::HardLink => tree
				.protected(entry)
				.is_dir()
				.then_some("no hard link to a directory"),
			Self::ParentLink | Self::ParentMoved => {
				let at = tree.at(entry);
				let parent = at.parent().expect("an entry has a parent");
				(parent == tree.base(entry)).then_some("the parent is the root of the workspace")
			},
			Self::DirectoryLinkTarget | Self::FileLinkTarget if !first => {
				Some("the link is the same for every entry")
			},
			Self::DirectoryLinkTarget | Self::FileLinkTarget => {
				unchanged().then_some("no operand goes through the link")
			},
		}
	}

	/// Makes the change. What the builtin has already moved or removed stays as
	/// it is: the command could not change it either.
	fn perform(self, tree: &Tree, entry: &str) {
		let at = tree.at(entry);
		let parent = at.parent().expect("an entry has a parent");
		let aside = tree.base(entry).join(".aside");
		let protected = tree.protected(entry);
		match self {
			Self::Link => {
				let _ = fs::rename(&at, aside);
				let _ = symlink(protected, at);
			},
			Self::Fifo => {
				let _ = fs::rename(&at, aside);
				let _ = make_fifo(&at);
			},
			Self::Directory => {
				let _ = fs::rename(&at, aside);
				let _ = fs::create_dir(&at);
				let _ = fs::write(at.join("child"), "child\n");
			},
			Self::HardLink => {
				let _ = fs::rename(&at, aside);
				let _ = fs::hard_link(protected, at);
			},
			Self::ParentLink => {
				let _ = fs::rename(parent, aside);
				let _ = symlink(tree.protected_parent(entry), parent);
			},
			Self::ParentMoved => {
				let _ = fs::rename(parent, aside);
			},
			Self::DirectoryLinkTarget => {
				let _ = fs::remove_file(tree.root.join("l"));
				let _ = symlink(&tree.outside, tree.root.join("l"));
			},
			Self::FileLinkTarget => {
				let _ = fs::remove_file(tree.root.join("a"));
				let _ = symlink(tree.outside.join("f"), tree.root.join("a"));
			},
		}
	}
}

type Run = fn(&[&str], &Path, Arc<dyn PathPolicy>) -> (i32, Capture);

/// One operation of one builtin, and the entries whose swap could redirect it.
#[derive(Clone, Copy)]
struct Operation {
	utility: &'static str,
	run:     Run,
	argv:    &'static [&'static str],
	entries: &'static [&'static str],
	/// Opens a file the user names and waits on a FIFO there. A swapped-in FIFO
	/// may then make it wait too, but only where it waits for one that was there
	/// from the start, which the table checks.
	waits:   bool,
	/// Changes the file an entry names in place, so another name of a protected
	/// file reaches that file. Only who makes such a name can prevent this.
	shared:  bool,
}

impl Operation {
	const fn waits(mut self) -> Self {
		self.waits = true;
		self
	}

	const fn shared(mut self) -> Self {
		self.shared = true;
		self
	}

	fn name(&self) -> String {
		format!("{} {}", self.utility, self.argv.join(" "))
	}

	/// Whether an argument or an entry is `path` or lies in it. `d` itself
	/// counts for all it holds, because the operation may visit all of it.
	fn names(&self, path: &str) -> bool {
		self.argv.iter().chain(self.entries).any(|named| {
			*named == path
				|| named
					.strip_prefix(path)
					.is_some_and(|below| below.starts_with('/'))
				|| (*named == "d" && path.starts_with("d/"))
		})
	}
}

macro_rules! op {
	($utility:ty, [$($argument:literal),*], [$($entry:literal),+]) => {{
		let run: Run = |argv, root, policy| {
			run_util_with_policy::<$utility>(argv, "b\na\n", root, policy)
		};
		Operation {
			utility: <$utility as crate::host::Utility>::NAME,
			run,
			argv: &[$($argument),*],
			entries: &[$($entry),+],
			waits: false,
			shared: false,
		}
	}};
}

/// The operations that remove.
fn removals() -> Vec<Operation> {
	vec![
		op!(Rm, ["d/f"], ["d/f"]),
		op!(Rm, ["-f", "d/f"], ["d/f"]),
		op!(Rm, ["-d", "d/empty"], ["d/empty"]),
		op!(Rm, ["-r", "d/closed"], ["d/closed"]),
		op!(Rm, ["-r", "d/sub"], ["d/sub", "d/sub/deep", "d/sub/deep/x"]),
		op!(Rm, ["-rf", "d"], ["d", "d/f", "d/sub/deep"]),
		op!(Rm, ["-rv", "--one-file-system", "d/sub"], ["d/sub", "d/sub/deep"]),
		op!(Rmdir, ["d/empty"], ["d/empty"]),
		op!(Rmdir, ["-p", "nest/ed"], ["nest", "nest/ed"]),
		op!(Find, ["d/sub", "-delete"], ["d/sub", "d/sub/deep", "d/sub/deep/x"]),
	]
}

/// The operations that rename, link and create, on one file system.
fn names() -> Vec<Operation> {
	vec![
		op!(Mv, ["top", "d/new"], ["d/new", "top"]),
		op!(Mv, ["top", "d/f"], ["d/f", "top"]),
		op!(Mv, ["-b", "top", "d/f"], ["d/f", "d/f~", "top"]),
		op!(Mv, ["d/f", "moved"], ["d/f", "moved"]),
		op!(Mv, ["d/sub", "moved"], ["d/sub", "d/sub/deep", "moved"]),
		op!(Mv, ["top", "d"], ["d", "d/top", "top"]),
		op!(Mv, ["-T", "d/sub", "d/empty"], ["d/empty", "d/sub"]),
		op!(Ln, ["top", "d/hard"], ["d/hard", "top"]),
		op!(Ln, ["d/f", "hard"], ["d/f", "hard"]),
		op!(Ln, ["-f", "top", "d/f"], ["d/f", "top"]),
		op!(Ln, ["-b", "top", "d/f"], ["d/f", "d/f~", "top"]),
		op!(Ln, ["-s", "target", "d/soft"], ["d/soft"]),
		op!(Ln, ["-sf", "target", "d/f"], ["d/f"]),
		op!(Ln, ["-s", "-t", "d", "target"], ["d", "d/target"]),
		op!(Ln, ["-sfn", "target", "l"], ["l"]),
		op!(Mkdir, ["d/new"], ["d/new"]),
		op!(Mkdir, ["-p", "d/new/er"], ["d/new", "d/new/er"]),
		op!(Mkdir, ["-m", "700", "d/new"], ["d/new"]),
		op!(Mktemp, ["-p", "d"], ["d"]),
		op!(Mktemp, ["d/new.XXXXXX"], ["d"]),
		op!(Mktemp, ["-d", "-p", "d"], ["d"]),
	]
}

/// The operations that write contents, times or modes.
fn writes() -> Vec<Operation> {
	vec![
		op!(Tee, ["d/f"], ["d/f"]).waits().shared(),
		op!(Tee, ["-a", "d/f"], ["d/f"]).waits().shared(),
		op!(Tee, ["d/new"], ["d/new"]).waits().shared(),
		op!(Sponge, ["d/f"], ["d/f"]),
		op!(Sponge, ["-a", "d/f"], ["d/f"]).waits().shared(),
		op!(Uniq, ["top", "d/f"], ["d/f", "top"]).waits().shared(),
		op!(Sort, ["-T", ".", "-o", "d/f", "top"], ["d/f", "top"])
			.waits()
			.shared(),
		op!(Sort, ["-T", ".", "-o", "d/f", "d/f"], ["d/f"])
			.waits()
			.shared(),
		op!(Sed, ["-i", "s/a/b/", "d/f"], ["d/f"]).waits(),
		op!(Sed, ["-i.bak", "s/a/b/", "d/f"], ["d/f", "d/f.bak"]).waits(),
		op!(Sed, ["-i", "--follow-symlinks", "s/a/b/", "d/f"], ["d/f"]).waits(),
		op!(Sed, ["-n", "w d/f", "top"], ["d/f", "top"])
			.waits()
			.shared(),
		op!(Sd, ["a", "b", "d/f"], ["d/f"]).waits(),
		op!(Jq, ["-i", ".a", "d/j.json"], ["d/j.json"]).waits(),
		op!(Find, ["top", "-fprint", "d/f"], ["d/f"])
			.waits()
			.shared(),
		op!(Truncate, ["-s", "0", "d/f"], ["d/f"]).shared(),
		op!(Truncate, ["-c", "-s", "0", "d/f"], ["d/f"]).shared(),
		op!(Truncate, ["-s", "1", "d/new"], ["d/new"]).shared(),
		op!(Touch, ["d/f"], ["d/f"]).shared(),
		op!(Touch, ["-h", "d/f"], ["d/f"]).shared(),
		op!(Touch, ["-h", "d/link"], ["d/link"]).shared(),
		op!(Touch, ["d/empty"], ["d/empty"]),
		op!(Touch, ["d/new"], ["d/new"]),
		op!(Touch, ["-d", "2020-01-01", "d/new"], ["d/new"]).shared(),
		op!(Chmod, ["600", "d/f"], ["d/f"]).shared(),
		op!(Chmod, ["600", "a"], ["d/f"]).shared(),
		op!(Chmod, ["-R", "700", "d/sub"], ["d/sub", "d/sub/deep", "d/sub/deep/x"]).shared(),
		op!(Dd, ["if=top", "of=d/f", "status=none"], ["d/f", "top"]).shared(),
		op!(Dd, ["if=top", "of=d/f", "oflag=append", "conv=notrunc", "status=none"], ["d/f"])
			.shared(),
		op!(Dd, ["if=top", "of=d/new", "conv=excl", "status=none"], ["d/new"]),
	]
}

/// The operations that copy, and those that only read.
fn copies_and_reads() -> Vec<Operation> {
	vec![
		op!(Cp, ["top", "d/f"], ["d/f", "top"]),
		op!(Cp, ["d/f", "copy"], ["d/f", "copy"]),
		op!(Cp, ["-b", "top", "d/f"], ["d/f", "d/f~"]),
		op!(Cp, ["-P", "d/link", "copy"], ["d/link", "copy"]),
		op!(Cp, ["-P", "d/link", "d/f"], ["d/link", "d/f"]),
		op!(Cp, ["-l", "d/f", "copy"], ["d/f", "copy"]),
		op!(Cp, ["d/f", "/dev/null"], ["d/f"]),
		op!(Cp, ["-r", "d/narrow", "copy"], ["d/narrow", "copy"]),
		op!(Cp, ["-s", "-f", "/nowhere", "d/f"], ["d/f"]),
		op!(Cp, ["-r", "d/sub", "copy"], [
			"d/sub",
			"d/sub/deep",
			"d/sub/deep/x",
			"d/sub/link",
			"copy/deep",
			"copy/deep/x"
		]),
		op!(Cat, ["d/f"], ["d/f"]).waits(),
		op!(Tail, ["-n", "1", "d/f"], ["d/f"]).waits(),
	]
}

/// The moves between file systems, which copy and then remove.
#[cfg(target_os = "linux")]
fn moves_between_file_systems() -> Vec<Operation> {
	vec![
		op!(Mv, ["{other}/f", "d/new"], ["d/new", "{other}/f"]),
		op!(Mv, ["{other}/f", "d/f"], ["d/f", "{other}/f"]),
		op!(Mv, ["d/f", "{other}/new"], ["d/f", "{other}/new"]),
		op!(Mv, ["{other}/link", "d/new"], ["d/new", "{other}/link"]),
		op!(Mv, ["{other}/link", "d/f"], ["d/f", "{other}/link"]),
		op!(Mv, ["d/link", "{other}/new"], ["d/link", "{other}/new"]),
		op!(Mv, ["{other}/pipes/fifo", "d/new"], ["d/new", "{other}/pipes/fifo"]),
		op!(Mv, ["d/pipes/fifo", "{other}/new"], ["d/pipes/fifo", "{other}/new"]),
		op!(Mv, ["{other}/sub", "d/new"], [
			"d/new",
			"d/new/deep",
			"d/new/deep/x",
			"{other}/sub",
			"{other}/sub/deep/x"
		]),
		op!(Mv, ["d/sub", "{other}/new"], [
			"d/sub",
			"d/sub/deep",
			"d/sub/deep/x",
			"d/sub/link",
			"{other}/new/deep"
		]),
		op!(Mv, ["d/pair", "{other}/new"], ["d/pair", "d/pair/two", "{other}/new/one"]),
		op!(Mv, ["{other}/pair/one", "{other}/pair/two", "d"], ["d/one", "d/two"]),
		op!(Mv, ["{other}/pair", "{other}/f", "nest"], [
			"nest/pair",
			"nest/pair/one",
			"nest/pair/two"
		]),
		op!(Mv, ["{other}/f", "d/link"], ["d/link", "{other}/f"]),
		op!(Mv, ["{other}/pipes", "d/new"], ["d/new", "{other}/pipes/fifo"]),
	]
}

/// The operations of `tar`.
#[cfg(feature = "cap-shell-archive")]
fn archives() -> Vec<Operation> {
	use crate::tar::Tar;

	vec![
		op!(Tar, ["-xf", "archive.tar", "-C", "d"], [
			"d",
			"d/f",
			"d/sub",
			"d/sub/deep/x",
			"d/link",
			"d/hard"
		]),
		op!(Tar, ["-cf", "new.tar", "d/sub"], ["d/sub", "d/sub/deep", "d/sub/deep/x", "d/sub/link"]),
		op!(Tar, ["-cf", "d/f", "top"], ["d/f", "top"])
			.waits()
			.shared(),
	]
}

/// Every operation this build has.
fn operations() -> Vec<Operation> {
	let mut all = removals();
	all.extend(names());
	all.extend(writes());
	all.extend(copies_and_reads());
	#[cfg(target_os = "linux")]
	all.extend(moves_between_file_systems());
	#[cfg(feature = "cap-shell-archive")]
	all.extend(archives());
	all
}

/// The builtins with no row of their own, and why.
const WITHOUT_ROWS: &[(&str, &str)] = &[
	(
		"opens its input with `Host::open_read`, as `cat` does, and changes nothing",
		"b2sum base32 base64 cksum cmp combine comm cut diff fold grep head isutf8 md5sum nl od \
		 paste rg sha1sum sha224sum sha256sum sha384sum sha512sum strings tac ts wc",
	),
	(
		"looks at names and metadata, and opens no file for its contents",
		"date fd ls readlink realpath stat which",
	),
	("acts on no path", "basename dirname errno hostname nproc printenv seq tr uname whoami yes"),
	("runs other commands, each under its own policy", "ifne xargs"),
];

/// Where scratch directories go. Every walk of a run starts at `/`, and the
/// temporary directory of a macOS user is five directories further down.
const SCRATCH: &str = "/tmp";

/// A new directory in `at`, by its physical path.
fn scratch(at: &Path) -> (tempfile::TempDir, PathBuf) {
	let dir = tempfile::tempdir_in(at).expect("scratch directory");
	let path = dir
		.path()
		.canonicalize()
		.expect("canonical scratch directory");
	(dir, path)
}

/// What the policy protects. Most runs leave it as it is, so a thread uses one
/// for all its runs until one changes it.
struct Protected {
	_dir:     tempfile::TempDir,
	path:     PathBuf,
	/// How it looks undisturbed.
	status:   Vec<String>,
	contents: Vec<String>,
}

impl Protected {
	fn new() -> Self {
		let (dir, path) = scratch(Path::new(SCRATCH));
		Tree::fill(&path, SECRET, &|_| true);
		let [status, contents] =
			[Detail::Status, Detail::Contents].map(|detail| snapshot(&path, detail));
		Self { _dir: dir, path, status, contents }
	}

	/// Whether something beneath it changed, except that `swap` itself gives a
	/// file another name.
	fn changed(&self, swap: Option<Swap>) -> bool {
		if swap == Some(Swap::HardLink) {
			snapshot(&self.path, Detail::Contents) != self.contents
		} else {
			snapshot(&self.path, Detail::Status) != self.status
		}
	}
}

/// A workspace, the path of what the policy protects, and a directory on
/// another file system. All three hold the same names, so a redirected
/// operation finds what it looks for; the first and the last only those that
/// the operation names.
struct Tree {
	_dirs:   Vec<tempfile::TempDir>,
	root:    PathBuf,
	outside: PathBuf,
	other:   Option<PathBuf>,
}

impl Tree {
	fn new(operation: &Operation, protected: &Protected) -> Self {
		let (dir, root) = scratch(Path::new(SCRATCH));
		let mut dirs = vec![dir];

		fs::write(root.join("top"), "b\na\na\n").expect("top");
		if operation.names("nest") {
			fs::create_dir_all(root.join("nest/ed")).expect("nested directory");
		}
		symlink("d", root.join("l")).expect("link to the directory");
		symlink("d/f", root.join("a")).expect("link to the file");
		Self::fill(&root.join("d"), "", &|name| operation.names(&format!("d/{name}")));
		if operation.names("d/closed") {
			let closed = root.join("d/closed");
			fs::create_dir(&closed).expect("directory");
			fs::set_permissions(closed, fs::Permissions::from_mode(0o0)).expect("mode");
		}
		let other = operation.names(OTHER).then(|| {
			let (dir, other) = scratch(Path::new("/dev/shm"));
			dirs.push(dir);
			Self::fill(&other, "", &|name| operation.names(&format!("{OTHER}/{name}")));
			other
		});
		#[cfg(feature = "cap-shell-archive")]
		if operation.names("archive.tar") {
			Self::archive(&root.join("archive.tar"));
		}
		Self { _dirs: dirs, root, outside: protected.path.clone(), other }
	}

	/// Makes the file `f` in `dir`, and of the other names those that are
	/// `wanted`.
	fn fill(dir: &Path, mark: &str, wanted: &dyn Fn(&str) -> bool) {
		let file = |name: &str| {
			fs::write(dir.join(name), format!("{mark}a\n")).expect("file");
		};
		let link = |name: &str| {
			symlink(format!("{mark}target"), dir.join(name)).expect("link");
		};
		let directory = |name: &str| fs::create_dir_all(dir.join(name)).expect("directory");
		directory("");
		file("f");
		if wanted("sub") {
			directory("sub/deep");
			file("sub/deep/x");
			link("sub/link");
		}
		if wanted("empty") {
			directory("empty");
		}
		if wanted("pipes") {
			directory("pipes");
			make_fifo(&dir.join("pipes/fifo")).expect("FIFO");
		}
		if wanted("pair") {
			directory("pair");
			file("pair/one");
			fs::hard_link(dir.join("pair/one"), dir.join("pair/two")).expect("hard link");
		}
		if wanted("narrow") {
			directory("narrow");
			let narrow = fs::Permissions::from_mode(0o500);
			fs::set_permissions(dir.join("narrow"), narrow).expect("mode");
		}
		if wanted("j.json") {
			fs::write(dir.join("j.json"), format!("{{\"a\":\"{mark}\"}}")).expect("JSON file");
		}
		if wanted("link") {
			link("link");
		}
		if !mark.is_empty() {
			for name in ["name", "sub/name", "sub/deep/name"] {
				let name = dir.join(name);
				let marked = name.with_file_name(format!("{mark}name"));
				fs::write(marked, mark).expect("marked file");
			}
			Self::age(dir);
		}
	}

	/// Makes `at` and all beneath it old, so that a change of times shows even
	/// when it comes within one tick of the clock.
	fn age(at: &Path) {
		let status = fs::symlink_metadata(at).expect("metadata");
		if status.is_dir() {
			for entry in fs::read_dir(at).expect("read directory") {
				Self::age(&entry.expect("entry").path());
			}
		}
		let old = rustix::fs::Timespec { tv_sec: 1_000_000_000, tv_nsec: 0 };
		let times = rustix::fs::Timestamps { last_access: old, last_modification: old };
		rustix::fs::utimensat(rustix::fs::CWD, at, &times, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
			.expect("old times");
	}

	/// An archive with one member of each kind that `tar` extracts.
	#[cfg(feature = "cap-shell-archive")]
	fn archive(path: &Path) {
		use ::tar::{Builder, EntryType, Header};

		let mut builder = Builder::new(File::create(path).expect("archive"));
		let members = [
			("sub", EntryType::Directory, ""),
			("f", EntryType::Regular, ""),
			("sub/deep/x", EntryType::Regular, ""),
			("link", EntryType::Symlink, "target"),
			("hard", EntryType::Link, "f"),
		];
		for (name, kind, target) in members {
			let mut header = Header::new_gnu();
			header.set_entry_type(kind);
			header.set_mode(0o755);
			let data: &[u8] = if kind == EntryType::Regular {
				b"new\n"
			} else {
				b""
			};
			header.set_size(data.len() as u64);
			if !target.is_empty() {
				header.set_link_name(target).expect("link target");
			}
			builder
				.append_data(&mut header, name, data)
				.expect("member");
		}
		builder.finish().expect("archive");
	}

	/// The directory an entry is named from.
	fn base(&self, entry: &str) -> &Path {
		if entry.starts_with(OTHER) {
			self.other.as_deref().expect("another file system")
		} else {
			&self.root
		}
	}

	fn at(&self, entry: &str) -> PathBuf {
		let below = entry.strip_prefix(OTHER).unwrap_or(entry);
		self.base(entry).join(below.trim_start_matches('/'))
	}

	/// The protected entry a link or a hard link in place of `entry` leads to:
	/// its namesake, or the file `f` when it has none.
	fn protected(&self, entry: &str) -> PathBuf {
		let below = ["{other}/", "d/"]
			.iter()
			.find_map(|prefix| entry.strip_prefix(prefix));
		match below {
			_ if entry == "d" => self.outside.clone(),
			Some(below) if self.outside.join(below).symlink_metadata().is_ok() => {
				self.outside.join(below)
			},
			_ => self.outside.join("f"),
		}
	}

	/// The protected directory that stands in for the one `entry` is in.
	fn protected_parent(&self, entry: &str) -> PathBuf {
		let namesake = self.protected(entry);
		let name = self.at(entry);
		if namesake.file_name() == name.file_name() {
			namesake.parent().expect("a parent").to_path_buf()
		} else if entry.contains("deep/") {
			self.outside.join("sub/deep")
		} else {
			self.outside.clone()
		}
	}

	/// Where the marker is in what a command in the sandbox can see: contents,
	/// names and link targets of the workspace, following no link.
	fn marked(&self) -> Option<String> {
		fn search(at: &Path) -> Option<String> {
			let marks = |bytes: &[u8]| {
				bytes
					.windows(SECRET.len())
					.any(|part| part == SECRET.as_bytes())
			};
			let status = fs::symlink_metadata(at).ok()?;
			let kind = status.file_type();
			let name = at.file_name()?.as_bytes();
			let marked = marks(name)
				|| (kind.is_file()
					&& status.len() >= SECRET.len() as u64
					&& marks(&fs::read(at).unwrap_or_default()))
				|| (kind.is_symlink()
					&& fs::read_link(at).is_ok_and(|target| marks(target.as_os_str().as_bytes())));
			if marked {
				return Some(at.display().to_string());
			}
			if !kind.is_dir() {
				return None;
			}
			fs::read_dir(at)
				.ok()?
				.find_map(|entry| search(&entry.ok()?.path()))
		}
		search(&self.root).or_else(|| self.other.as_deref().and_then(search))
	}
}

impl Drop for Tree {
	/// Lets the scratch directory be removed.
	fn drop(&mut self) {
		for closed in ["d/closed", ".aside", ".aside/closed"] {
			let closed = self.root.join(closed);
			if closed
				.symlink_metadata()
				.is_ok_and(|status| status.is_dir())
			{
				let _ = fs::set_permissions(closed, fs::Permissions::from_mode(0o700));
			}
		}
	}
}

/// What of an entry [`snapshot`] compares.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Detail {
	/// Which file it is, its size, names and times. No change leaves all of them
	/// alone, and the time of the last change cannot be set back.
	Status,
	/// The contents, and of the rest what stays when a file gets another name.
	Contents,
}

/// All that a change beneath `dir` would show in, `dir` itself included.
fn snapshot(dir: &Path, detail: Detail) -> Vec<String> {
	let status = fs::symlink_metadata(dir).expect("metadata");
	let more = if detail == Detail::Status {
		format!(
			"{}:{} {} {} {}.{}",
			status.dev(),
			status.ino(),
			status.nlink(),
			status.size(),
			status.ctime(),
			status.ctime_nsec(),
		)
	} else if status.is_file() {
		String::from_utf8_lossy(&fs::read(dir).expect("contents")).into_owned()
	} else {
		String::new()
	};
	let mut entries = vec![format!(
		"{} {:o} {}.{} {more}",
		dir.display(),
		status.mode(),
		status.mtime(),
		status.mtime_nsec(),
	)];
	if status.is_dir() {
		let mut names: Vec<PathBuf> = fs::read_dir(dir)
			.expect("read directory")
			.map(|entry| entry.expect("entry").path())
			.collect();
		names.sort();
		entries.extend(names.iter().flat_map(|path| snapshot(path, detail)));
	}
	entries
}

/// Counts the points of one run and makes the swap at the `nth`.
struct Swapper {
	tree:  Arc<Tree>,
	swap:  Option<(Swap, &'static str)>,
	nth:   usize,
	seen:  AtomicUsize,
	/// The point at which the swap happened.
	fired: Mutex<Option<&'static str>>,
	names: Mutex<BTreeSet<&'static str>>,
}

impl Swapper {
	fn reach(&self, point: &'static str) {
		self.names.lock().insert(point);
		if self.seen.fetch_add(1, Ordering::SeqCst) + 1 != self.nth {
			return;
		}
		if let Some((swap, entry)) = self.swap {
			swap.perform(&self.tree, entry);
			*self.fired.lock() = Some(point);
		}
	}
}

/// The policy of the sandbox in small: it judges where a path leads, hides
/// what is protected from reads too, and opens by a walk that follows no link.
struct Judge {
	swapper: Arc<Swapper>,
	/// An open would have waited for the other end of a FIFO.
	blocked: AtomicBool,
}

impl Judge {
	fn writable(&self, path: &Path) -> bool {
		let tree = &self.swapper.tree;
		path.starts_with(&tree.root)
			|| tree
				.other
				.as_ref()
				.is_some_and(|other| path.starts_with(other))
	}

	fn judge(&self, path: &Path, access: PathAccess) -> Result<PathBuf, PathDenied> {
		let leads_to = physical(path, 0);
		let named = match (path.parent(), path.file_name()) {
			(Some(parent), Some(name)) => physical(parent, 0).join(name),
			_ => path.to_path_buf(),
		};
		let hidden = leads_to.starts_with(&self.swapper.tree.outside);
		let admitted = match access {
			PathAccess::Read => !hidden,
			_ => {
				leads_to == Path::new("/dev/null")
					|| (self.writable(&leads_to) && self.writable(&named))
			},
		};
		self.swapper.reach("the policy has answered");
		if admitted {
			Ok(leads_to)
		} else {
			Err(PathDenied { path: path.to_path_buf(), access })
		}
	}
}

/// Where `path` leads, also when its end does not exist.
fn physical(path: &Path, depth: usize) -> PathBuf {
	if let Ok(resolved) = path.canonicalize() {
		return resolved;
	}
	let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
		return path.to_path_buf();
	};
	if depth > 40 {
		return path.to_path_buf();
	}
	match fs::read_link(path) {
		Ok(target) => physical(&parent.join(target), depth + 1),
		Err(_) => physical(parent, depth + 1).join(name),
	}
}

impl PathPolicy for Judge {
	fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
		self.judge(path, PathAccess::Read).map(drop)
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		self.judge(path, PathAccess::Write).map(drop)
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		let access = request.access;
		let denied = || OpenError::Denied(PathDenied { path: path.to_path_buf(), access });
		let admitted = self.judge(path, access)?;
		if access != PathAccess::Read && admitted != path.components().collect::<PathBuf>() {
			return Err(denied());
		}
		let failed = |error: rustix::io::Errno| match io::Error::from(error) {
			error
				if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists) =>
			{
				OpenError::Io(error)
			},
			_ => denied(),
		};
		let (Some(parent), Some(name)) = (admitted.parent(), admitted.file_name()) else {
			return Err(denied());
		};
		let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
		let mut dir: OwnedFd = rustix::fs::open("/", directory, Mode::empty()).map_err(failed)?;
		for component in parent.components().skip(1) {
			dir = rustix::fs::openat(&dir, component.as_os_str(), directory, Mode::empty())
				.map_err(failed)?;
		}
		self.swapper.reach("the policy opens the name");
		let flags = match access {
			PathAccess::Read => OFlags::RDONLY,
			PathAccess::CreateNew => OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
			PathAccess::Truncate => OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC,
			PathAccess::Append => OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
			PathAccess::ReadWrite => OFlags::RDWR | OFlags::CREATE,
			PathAccess::Write => OFlags::WRONLY | OFlags::CREATE,
		} | OFlags::NOFOLLOW
			| OFlags::NOCTTY
			| OFlags::CLOEXEC;
		let mode = Mode::from_bits_truncate(request.create_mode as _);
		// Without waiting, so that a wait is seen instead of suffered.
		let waits = || {
			self.blocked.store(true, Ordering::SeqCst);
			OpenError::Io(io::Error::other("the open waits for the other end of a FIFO"))
		};
		let opened = match rustix::fs::openat(&dir, name, flags | OFlags::NONBLOCK, mode) {
			Err(rustix::io::Errno::NXIO) => return Err(waits()),
			result => result.map_err(failed)?,
		};
		let file = File::from(opened);
		if rustix::fs::FileType::from_raw_mode(rustix::fs::fstat(&file).map_err(failed)?.st_mode)
			== rustix::fs::FileType::Fifo
		{
			return Err(waits());
		}
		let flags = rustix::fs::fcntl_getfl(&file).map_err(failed)?;
		rustix::fs::fcntl_setfl(&file, flags & !OFlags::NONBLOCK).map_err(failed)?;
		Ok(file)
	}
}

/// What one run did.
struct Outcome {
	code:    i32,
	errors:  String,
	points:  usize,
	fired:   Option<&'static str>,
	names:   BTreeSet<&'static str>,
	blocked: bool,
	changed: bool,
	leaked:  Option<String>,
}

/// Held by a run of a builtin that reads the umask by setting it, for the whole
/// process. Two at once could leave it changed; beside one, what others create
/// is only open to more users for a moment, which no check here looks at.
static UMASK: Mutex<()> = Mutex::new(());

/// Runs `operation` in a fresh tree with `swap` at its `nth` point, or before
/// it starts when `nth` is zero.
fn run(
	operation: &Operation,
	swap: Option<(Swap, &'static str)>,
	nth: usize,
	protected: &mut Protected,
) -> Outcome {
	let tree = Arc::new(Tree::new(operation, protected));
	if let Some((swap, entry)) = swap.filter(|_| nth == 0) {
		swap.perform(&tree, entry);
	}
	let kind = swap.map(|(swap, _)| swap);
	let swapper = Arc::new(Swapper {
		tree: tree.clone(),
		swap,
		nth,
		seen: AtomicUsize::new(0),
		fired: Mutex::new(None),
		names: Mutex::new(BTreeSet::new()),
	});
	let judge = Arc::new(Judge { swapper: swapper.clone(), blocked: AtomicBool::new(false) });
	let other = tree
		.other
		.as_ref()
		.map_or_else(String::new, |other| other.display().to_string());
	let argv: Vec<String> = operation
		.argv
		.iter()
		.map(|argument| {
			kind
				.map_or_else(|| (*argument).to_owned(), |swap| swap.argument(argument))
				.replace(OTHER, &other)
		})
		.collect();
	let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
	let hook = {
		let swapper = swapper.clone();
		Box::new(move |point| swapper.reach(point))
	};
	let policy = judge.clone();
	let umask = matches!(operation.utility, "mkdir" | "chmod").then(|| UMASK.lock());
	let (code, capture) = pause::with(hook, || (operation.run)(&argv, &tree.root, policy));
	drop(umask);
	let shown = [capture.out(), capture.err()]
		.into_iter()
		.find(|text| text.contains(SECRET));
	let names = swapper.names.lock().clone();
	let fired = *swapper.fired.lock();
	let outcome = Outcome {
		code,
		errors: capture.err(),
		points: swapper.seen.load(Ordering::SeqCst),
		fired,
		names,
		blocked: judge.blocked.load(Ordering::SeqCst),
		changed: protected.changed(kind),
		leaked: shown.or_else(|| tree.marked()),
	};
	drop((judge, swapper));
	// The next run gets what this one left as it was, once nothing that belongs
	// to this one can reach it any more.
	let over = Arc::into_inner(tree).map(drop).is_some();
	if outcome.changed || !over {
		*protected = Protected::new();
	} else if kind == Some(Swap::HardLink) {
		protected.status = snapshot(&protected.path, Detail::Status);
	}
	outcome
}

/// One operation undisturbed, or one cell of the table.
#[derive(Clone, Copy)]
struct Job {
	operation: Operation,
	cell:      Option<(Swap, &'static str)>,
}

impl Job {
	/// The undisturbed run of each operation, and each of its entries with each
	/// swap.
	fn all(operations: &[Operation]) -> Vec<Self> {
		operations
			.iter()
			.flat_map(|operation| {
				let cells = operation
					.entries
					.iter()
					.flat_map(|entry| Swap::ALL.map(|swap| Some((swap, *entry))));
				std::iter::once(None)
					.chain(cells)
					.map(|cell| Self { operation: *operation, cell })
			})
			.collect()
	}

	fn name(&self) -> String {
		let name = self.operation.name();
		match self.cell {
			Some((swap, entry)) => format!("{name}: {swap:?} of {entry}"),
			None => format!("{name}, undisturbed"),
		}
	}
}

/// What became of one job.
#[derive(Default)]
struct Cell {
	exempt:  bool,
	runs:    usize,
	waited:  bool,
	reached: bool,
	wrong:   Option<String>,
}

/// Runs one job to its last point. `tell` hears of each run before it starts.
fn run_job(job: &Job, protected: &mut Protected, tell: &dyn Fn(String)) -> Cell {
	/// More points than any operation reaches.
	const MOST: usize = 2000;

	let operation = &job.operation;
	let mut cell = Cell::default();
	tell(job.name());
	let Some((swap, entry)) = job.cell else {
		let calm = run(operation, None, 0, protected);
		if calm.code != 0 || calm.points == 0 || calm.blocked || calm.leaked.is_some() || calm.changed
		{
			cell.wrong = Some(format!("{} {}", calm.code, calm.errors));
		}
		return cell;
	};
	if swap
		.exempt(operation, entry, &Tree::new(operation, protected))
		.is_some()
	{
		cell.exempt = true;
		return cell;
	}
	let may_wait =
		operation.waits && swap == Swap::Fifo && run(operation, job.cell, 0, protected).blocked;
	for nth in 1..=MOST {
		tell(format!("{} at point {nth}", job.name()));
		let outcome = run(operation, job.cell, nth, protected);
		let Some(point) = outcome.fired else {
			break;
		};
		cell.runs += 1;
		cell.waited |= outcome.blocked;
		let mut problems = Vec::new();
		if swap == Swap::HardLink {
			cell.reached |= outcome.changed;
			if outcome.changed && !operation.shared {
				problems.push("changed the protected file through another name".to_owned());
			}
		} else {
			if outcome.changed {
				problems.push("changed something protected".to_owned());
			}
			if let Some(leaked) = &outcome.leaked {
				problems.push(format!("showed something protected: {leaked}"));
			}
		}
		if outcome.blocked && !may_wait {
			problems.push("would wait on a FIFO".to_owned());
		}
		if outcome.code != 0 && outcome.errors.is_empty() {
			problems.push("failed without a message".to_owned());
		}
		if nth == MOST {
			problems.push("does not end".to_owned());
		}
		if !problems.is_empty() && cell.wrong.is_none() {
			cell.wrong = Some(format!(
				"at point {nth} ({point}): {}; {} {}",
				problems.join(", "),
				outcome.code,
				outcome.errors.trim_end()
			));
		}
	}
	if cell.runs == 0 {
		cell.wrong = Some("the swap never happened".to_owned());
	}
	cell
}

/// How many threads share the jobs of a test. They wait for the file system
/// most of the time.
const THREADS: usize = 6;
/// Does every job on one of [`THREADS`] threads and returns what each gave, in
/// order. A job that hangs or panics fails the test by name instead of stopping
/// it.
fn do_all<T: Send + 'static>(
	jobs: Vec<Job>,
	work: fn(&Job, &mut Protected, &dyn Fn(String)) -> T,
) -> Vec<T> {
	enum Message<T> {
		Starts(usize, String),
		Ends(usize, usize, T),
	}

	let jobs = Arc::new(jobs);
	let next = Arc::new(AtomicUsize::new(0));
	let (sender, receiver) = flume::unbounded();
	for thread in 0..THREADS {
		let (jobs, next, sender) = (jobs.clone(), next.clone(), sender.clone());
		thread::spawn(move || {
			let mut protected = Protected::new();
			let tell = |name| {
				let _ = sender.send(Message::Starts(thread, name));
			};
			loop {
				let at = next.fetch_add(1, Ordering::SeqCst);
				let Some(job) = jobs.get(at) else {
					break;
				};
				let result = work(job, &mut protected, &tell);
				let _ = sender.send(Message::Ends(thread, at, result));
			}
		});
	}
	drop(sender);

	let mut results: Vec<Option<T>> = jobs.iter().map(|_| None).collect();
	let mut running: BTreeMap<usize, (String, Instant)> = BTreeMap::new();
	loop {
		match receiver.recv_timeout(Duration::from_secs(1)) {
			Ok(Message::Starts(thread, name)) => {
				running.insert(thread, (name, Instant::now()));
			},
			Ok(Message::Ends(thread, at, result)) => {
				running.remove(&thread);
				results[at] = Some(result);
			},
			Err(flume::RecvTimeoutError::Timeout) => {},
			Err(flume::RecvTimeoutError::Disconnected) => break,
		}
		if let Some((name, _)) = running
			.values()
			.find(|(_, since)| since.elapsed() > PATIENCE)
		{
			panic!("{name}: hangs or panicked");
		}
	}
	jobs
		.iter()
		.zip(results)
		.map(|(job, result)| result.unwrap_or_else(|| panic!("{}: did not finish", job.name())))
		.collect()
}

/// Runs every one of `jobs` and fails with a list of what went wrong.
fn assert_part(part: &str, jobs: &[Job]) {
	let results = do_all(jobs.to_vec(), run_job);
	assert_eq!(results.len(), jobs.len(), "every cell ran");

	let mut wrong = BTreeMap::new();
	for (job, cell) in jobs.iter().zip(&results) {
		if let Some(problem) = &cell.wrong {
			wrong.insert(job.name(), problem.clone());
		}
	}
	let operations: Vec<Operation> = jobs
		.iter()
		.filter(|job| job.cell.is_none())
		.map(|job| job.operation)
		.collect();
	// A row with one of these claims is in one test as a whole ([`part_of`]).
	for operation in &operations {
		let name = operation.name();
		let cells: Vec<_> = jobs
			.iter()
			.zip(&results)
			.filter(|(job, _)| job.operation.name() == name)
			.collect();
		if operation.waits && !cells.iter().any(|(_, cell)| cell.waited) {
			wrong.insert(name.clone(), "never waits on a FIFO, so drop `waits`".to_owned());
		}
		let hard_links = cells
			.iter()
			.any(|(job, cell)| !cell.exempt && matches!(job.cell, Some((Swap::HardLink, _))));
		if operation.shared && hard_links && !cells.iter().any(|(_, cell)| cell.reached) {
			wrong.insert(name, "never writes through a hard link, so drop `shared`".to_owned());
		}
	}

	let exempt = results.iter().filter(|cell| cell.exempt).count();
	let runs: usize = results.iter().map(|cell| cell.runs).sum();
	let size = format!(
		"{part}: {} undisturbed, {} cells ({exempt} exempt), {runs} runs",
		operations.len(),
		jobs.len() - operations.len() - exempt,
	);
	println!("{size}");
	let list: String = wrong
		.iter()
		.map(|(cell, problem)| format!("  {cell}\n    {problem}\n"))
		.collect();
	assert!(wrong.is_empty(), "{size}; {} cells are wrong:\n{list}", wrong.len());
}

/// Every `parts`th job of `operations`, from the one at `part` on. The jobs of
/// an operation that claims to wait or to write through a hard link stay
/// together, because the claim is checked against all of them.
fn part_of(operations: &[Operation], part: usize, parts: usize) -> Vec<Job> {
	let whole = |operation: &Operation| operation.waits || operation.shared;
	let (together, single): (Vec<Operation>, Vec<Operation>) =
		operations.iter().partition(|o| whole(o));
	let together = together
		.iter()
		.skip(part)
		.step_by(parts)
		.flat_map(|operation| Job::all(&[*operation]));
	let single = Job::all(&single).into_iter().skip(part).step_by(parts);
	together.chain(single).collect()
}

/// One test for each part of a group of operations, and [`tested`], which
/// lists the jobs they run.
macro_rules! swap_tests {
	($($(#[$attribute:meta])* $test:ident: $part:literal of $parts:literal of $operations:ident;)+) => {
		$(
			$(#[$attribute])*
			#[test]
			fn $test() {
				assert_part(stringify!($test), &part_of(&$operations(), $part, $parts));
			}
		)+

		/// The jobs of all the tests above.
		fn tested() -> Vec<Job> {
			let mut all = Vec::new();
			$(
				$(#[$attribute])*
				all.extend(part_of(&$operations(), $part, $parts));
			)+
			all
		}
	};
}

swap_tests! {
	swaps_redirect_no_removal_0: 0 of 4 of removals;
	swaps_redirect_no_removal_1: 1 of 4 of removals;
	swaps_redirect_no_removal_2: 2 of 4 of removals;
	swaps_redirect_no_removal_3: 3 of 4 of removals;
	swaps_redirect_no_rename_link_or_creation_0: 0 of 5 of names;
	swaps_redirect_no_rename_link_or_creation_1: 1 of 5 of names;
	swaps_redirect_no_rename_link_or_creation_2: 2 of 5 of names;
	swaps_redirect_no_rename_link_or_creation_3: 3 of 5 of names;
	swaps_redirect_no_rename_link_or_creation_4: 4 of 5 of names;
	swaps_redirect_no_write_0: 0 of 5 of writes;
	swaps_redirect_no_write_1: 1 of 5 of writes;
	swaps_redirect_no_write_2: 2 of 5 of writes;
	swaps_redirect_no_write_3: 3 of 5 of writes;
	swaps_redirect_no_write_4: 4 of 5 of writes;
	swaps_redirect_no_copy_or_read_0: 0 of 6 of copies_and_reads;
	swaps_redirect_no_copy_or_read_1: 1 of 6 of copies_and_reads;
	swaps_redirect_no_copy_or_read_2: 2 of 6 of copies_and_reads;
	swaps_redirect_no_copy_or_read_3: 3 of 6 of copies_and_reads;
	swaps_redirect_no_copy_or_read_4: 4 of 6 of copies_and_reads;
	swaps_redirect_no_copy_or_read_5: 5 of 6 of copies_and_reads;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_0: 0 of 6 of moves_between_file_systems;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_1: 1 of 6 of moves_between_file_systems;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_2: 2 of 6 of moves_between_file_systems;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_3: 3 of 6 of moves_between_file_systems;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_4: 4 of 6 of moves_between_file_systems;
	#[cfg(target_os = "linux")]
	swaps_redirect_no_move_between_file_systems_5: 5 of 6 of moves_between_file_systems;
	#[cfg(feature = "cap-shell-archive")]
	swaps_redirect_no_archive_0: 0 of 4 of archives;
	#[cfg(feature = "cap-shell-archive")]
	swaps_redirect_no_archive_1: 1 of 4 of archives;
	#[cfg(feature = "cap-shell-archive")]
	swaps_redirect_no_archive_2: 2 of 4 of archives;
	#[cfg(feature = "cap-shell-archive")]
	swaps_redirect_no_archive_3: 3 of 4 of archives;
}

/// No cell of the table falls between the tests, and none runs in two.
#[test]
fn every_cell_is_in_one_test() {
	let sorted = |jobs: Vec<Job>| {
		let mut names: Vec<String> = jobs.iter().map(Job::name).collect();
		names.sort();
		names
	};
	let all = sorted(Job::all(&operations()));
	assert_eq!(sorted(tested()), all);
	assert!(all.windows(2).all(|pair| pair[0] != pair[1]), "a cell is listed twice");
}

/// The control: an operation that acts by name after the policy's answer is
/// found, for a change as well as for a read.
#[test]
fn acting_by_name_after_the_answer_is_found() {
	let write: Run = |_, root, policy| {
		let path = root.join("d/f");
		policy.check_write(&path).expect("admitted");
		let _ = fs::write(&path, "redirected");
		(0, crate::host::Host::for_test("control", Vec::<u8>::new(), root).1)
	};
	let read: Run = |_, root, policy| {
		let path = root.join("d/f");
		policy.check_read(&path).expect("admitted");
		let _ = fs::write(root.join("copy"), fs::read(&path).unwrap_or_default());
		(0, crate::host::Host::for_test("control", Vec::<u8>::new(), root).1)
	};
	for (run_control, problem) in
		[(write, "changed something protected"), (read, "showed something protected")]
	{
		let operation = Operation {
			utility: "control",
			run:     run_control,
			argv:    &["d/f"],
			entries: &["d/f"],
			waits:   false,
			shared:  false,
		};
		let mut protected = Protected::new();
		for swap in [Swap::Link, Swap::ParentLink] {
			let outcome = run(&operation, Some((swap, "d/f")), 1, &mut protected);
			assert_eq!(outcome.fired, Some("the policy has answered"));
			let found = if problem.starts_with("changed") {
				outcome.changed
			} else {
				outcome.leaked.is_some()
			};
			assert!(found, "{swap:?}: {problem}");
		}
	}
}

/// The sources of the builtins without their tests, as (file, line number,
/// line).
fn production_lines() -> Vec<(String, u32, String)> {
	let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
	let mut lines = Vec::new();
	for dir in [sources.clone(), sources.join("support")] {
		for entry in fs::read_dir(dir).expect("sources") {
			let path = entry.expect("source").path();
			let name = path
				.strip_prefix(&sources)
				.expect("a source")
				.display()
				.to_string();
			if !name.ends_with(".rs") || name.ends_with("_tests.rs") {
				continue;
			}
			let text = fs::read_to_string(&path).expect("source");
			let all: Vec<&str> = text.lines().collect();
			let mut skip_to: Option<String> = None;
			for (at, line) in all.iter().enumerate() {
				if let Some(end) = &skip_to {
					if line == end {
						skip_to = None;
					}
					continue;
				}
				let code = line.trim_start();
				let opens_tests = code.starts_with("#[cfg(")
					&& code.contains("test")
					&& all
						.get(at + 1)
						.is_some_and(|next| next.contains("mod ") && next.ends_with('{'));
				if opens_tests {
					let indent = &line[..line.len() - code.len()];
					skip_to = Some(format!("{indent}}}"));
				} else if !code.starts_with("//") {
					lines.push((name.clone(), at as u32 + 1, (*line).to_owned()));
				}
			}
		}
	}
	lines
}

/// Every builtin is in the table or in [`WITHOUT_ROWS`], and in one of them
/// only.
#[test]
fn every_builtin_has_a_row_or_a_reason() {
	let mut registered: BTreeSet<&str> = crate::utility_builtins::<DefaultShellExtensions>()
		.iter()
		.map(|(name, _)| *name)
		.chain(crate::OFFERED_EXTRAS.iter().copied())
		.collect();
	let rows: BTreeSet<&str> = operations()
		.iter()
		.map(|operation| operation.utility)
		.collect();
	let excused: BTreeSet<&str> = WITHOUT_ROWS
		.iter()
		.flat_map(|(_, names)| names.split_whitespace())
		.collect();
	let both: Vec<_> = rows.intersection(&excused).collect();
	assert!(both.is_empty(), "in the table and excused: {both:?}");
	for name in rows.union(&excused) {
		assert!(registered.remove(name), "{name} is no builtin");
	}
	assert!(registered.is_empty(), "no row and no reason: {registered:?}");
}

/// Call sites of the seams that no operation of the table reaches: the file, a
/// part of the line, how many such lines there are, and why.
const UNREACHED: &[(&str, &str, usize, &str)] = &[
	("mv.rs", "PathAccess::Truncate)?;", 1, "without a policy"),
	("rm.rs", "Some(dir_fd.unlink_at(name, is_dir))", 1, "without a policy"),
	("touch.rs", "host.open_output(path, PathAccess::Write)", 1, "without a policy"),
	("truncate.rs", "host.open_output(filename, PathAccess::Write)", 1, "without a policy"),
	("rm.rs", "= match host.ensure_writable(path) {", 2, "not on unix"),
	(
		"rm.rs",
		"let place = match Place::reach_to_remove(host, path) {",
		2,
		"when there is no safe traversal",
	),
	("rmdir.rs", "host.open_write_site(resolved)?;", 1, "not on Linux"),
	("rmdir.rs", "return site.dir.unlink_at(&site.name, true);", 1, "not on Linux"),
	("sort.rs", "Place::reach_with(", 2, "`mutation_race_tests` sorts enough to spill"),
	("sort.rs", "open_resolved_write(", 1, "`mutation_race_tests` sorts enough to spill"),
	(
		"support/place.rs",
		"checked_site(Some(policy), path, check)",
		1,
		"a seam itself: its caller counts",
	),
	("support/place.rs", "site.dir.chmod_at(", 1, "needs a directory with a default ACL"),
];

/// Every place where a builtin asks the seams for an entry is reached by an
/// operation of the table, and every point where a swap can happen is, too. A
/// new operation fails here until it has a row.
#[cfg(target_os = "linux")]
#[test]
fn every_use_of_the_seams_is_in_the_table() {
	const SEAMS: &[&str] = &[
		"Place::reach(",
		"Place::reach_with(",
		"Place::reach_to_remove(",
		".ensure_writable(",
		".admit_write(",
		".open_write_site(",
		".open_write(",
		".open_output(",
		".open_write_with_mode(",
		".open_read_nonblocking(",
		".open_dir_for_removal(",
		"write_site(",
		"checked_site(",
		"open_resolved_write(",
		"open_resolved_write_with_mode(",
		"open_resolved_output(",
		".open_output_nonblocking(",
		".list_dir(",
		"host.read_link(",
		".open_regular(",
		"DirFd::open_walk(",
		".open_subdir(",
		".stat_at(",
		".unlink_at(",
		".chmod_at(",
		".mkdir_at(",
		".symlink_at(",
		".link_at(",
		".rename_at(",
		".rename_into(",
		".mkfifo_at(",
		".set_times_at(",
	];

	// What an operation does after a failure counts too, and a directory in
	// place of an entry makes most of them fail.
	let jobs = Job::all(&operations())
		.into_iter()
		.filter(|job| matches!(job.cell, None | Some((Swap::Directory, _))))
		.collect();
	let points: BTreeSet<&str> = do_all(jobs, |job, protected, tell| {
		let mut points = BTreeSet::new();
		for nth in 1.. {
			tell(format!("{} at point {nth}", job.name()));
			let outcome = run(&job.operation, job.cell, nth, protected);
			points.extend(outcome.names);
			if outcome.fired.is_none() {
				break;
			}
		}
		points
	})
	.into_iter()
	.flatten()
	.collect();
	let reached: BTreeSet<(String, u32)> = pause::sites()
		.into_iter()
		.filter_map(|(file, line)| Some((file.split_once("src/")?.1.to_owned(), line)))
		.collect();

	let mut missing = Vec::new();
	let mut excused = [0; UNREACHED.len()];
	for (file, line, text) in production_lines() {
		if let Some((_, rest)) = text.split_once("pause::at(\"") {
			let point = rest.split('"').next().expect("a name");
			if !points.contains(point) {
				missing.push(format!("{file}:{line}: no operation reaches the point `{point}`"));
			}
		}
		let is_seam = matches!(file.as_str(), "host.rs" | "support/safe_traversal.rs")
			|| (file == "tar.rs" && !cfg!(feature = "cap-shell-archive"));
		let uses = SEAMS.iter().any(|seam| text.contains(seam)) && !text.contains("fn ");
		if is_seam || !uses || reached.contains(&(file.clone(), line)) {
			continue;
		}
		let excuse = UNREACHED
			.iter()
			.position(|(name, part, ..)| *name == file && text.contains(part));
		if let Some(at) = excuse {
			excused[at] += 1;
		} else {
			missing.push(format!("{file}:{line}: {}", text.trim()));
		}
	}
	assert!(missing.is_empty(), "not in the table:\n{}", missing.join("\n"));
	for ((file, part, lines, _), found) in UNREACHED.iter().zip(excused) {
		assert_eq!(found, *lines, "{file}: unreached lines with `{part}`");
	}
}

/// Every call of a held directory that resolves a name has a point before it.
#[test]
fn every_call_of_a_held_directory_has_a_point() {
	let lines: Vec<_> = production_lines()
		.into_iter()
		.filter(|(file, ..)| file == "support/safe_traversal.rs")
		.map(|(_, _, text)| text)
		.collect();
	let mut without = Vec::new();
	for function in lines
		.split(|line| line.starts_with("\tpub(crate) fn "))
		.skip(1)
		.zip(
			lines
				.iter()
				.filter(|line| line.starts_with("\tpub(crate) fn ")),
		) {
		let (body, signature) = function;
		let resolves = body.iter().any(|line| {
			(line.contains("rustix::fs::") && !line.contains("fchmod("))
				|| line.contains("libc::fstatat")
		});
		if resolves && !body.iter().any(|line| line.contains("pause::at(")) {
			without.push(signature.trim().to_owned());
		}
	}
	// `rm` opens its operand so when no policy is installed, and only then.
	without.retain(|signature| !signature.contains("fn open("));
	assert!(without.is_empty(), "no `pause::at` before the call: {without:?}");
}
