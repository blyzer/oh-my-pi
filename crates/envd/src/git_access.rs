//! What a commit changes in a repository, and what stays closed beside it.
//!
//! `.git` holds the history and also what tells git to run programs. A workflow
//! phase that may commit gets the first and not the second. [`GitAccess`] names
//! both parts. Outside a phase with such a grant all of `.git` stays closed.
//!
//! The kernel cannot hold everything, so [`GitHold`] goes around the phase:
//!
//! - Bubblewrap covers only a path that exists. What is missing is created
//!   before the phase, and removed after it.
//! - The index and the unfinished steps of a rebase must stay writable, and
//!   both can make a later git command run a program. When no process of the
//!   phase is left, omp looks for that and takes it back.

use std::{
	collections::BTreeSet,
	ffi::{OsStr, OsString},
	fs, io,
	path::{Path, PathBuf},
	sync::atomic::{AtomicBool, Ordering},
};

use omp_core::Ulid;
use omp_vcs::git::GitRepo;

/// Directories of a repository that git runs programs from, reads settings
/// from, or keeps other repositories in.
const CLOSED_DIRECTORIES: [&str; 6] =
	["hooks", "info", "modules", "worktrees", "remotes", "branches"];

/// The settings of a repository.
const CONFIG: &str = "config";

/// The settings of one checkout.
const WORKTREE_CONFIG: &str = "config.worktree";

/// Says where the settings and the hooks of a checkout lie.
const COMMON_LINK: &str = "commondir";

/// "Here", for a repository that has no [`COMMON_LINK`]. An empty file would
/// stop git.
const COMMON_HERE: &str = ".\n";

/// The unfinished steps of a rebase, a mail import and a pick. Such a step can
/// be a command, which the next `git rebase --continue` runs.
const UNFINISHED: [&str; 3] = ["rebase-merge", "rebase-apply", "sequencer"];

/// What a commit in a linked worktree writes in the shared repository.
const SHARED: [&str; 3] = ["objects", "refs", "logs"];

/// Why a phase cannot get the git directory of a project.
#[derive(Debug, thiserror::Error)]
pub enum GitAccessError {
	/// The project has no `.git` of its own.
	#[error("the project has no .git; run the workflow in the top directory of a repository")]
	Missing,
	/// A link stands where the sandbox has to hold a real entry.
	#[error("{} is a link, which the sandbox cannot keep in place", path.display())]
	Link {
		/// The link.
		path: PathBuf,
	},
	/// The directory lacks what every repository has.
	#[error("{} is not a git directory that omp can open for a commit", path.display())]
	NotRepository {
		/// The directory.
		path: PathBuf,
	},
	/// `.git` names the git directory of another checkout.
	#[error("{} belongs to another checkout", path.display())]
	NotOurs {
		/// The git directory.
		path: PathBuf,
	},
	/// The project's git directory is not the one that the user approved.
	#[error("{} is not the git directory that was granted any more", path.display())]
	Moved {
		/// The granted git directory.
		path: PathBuf,
	},
	/// Another run holds the same repository.
	#[error("another workflow run commits in this project; wait until its phase ends")]
	Busy,
	/// The file system refused.
	#[error("{} cannot be prepared for a commit ({source})", path.display())]
	Io {
		/// The path concerned.
		path:   PathBuf,
		/// The refusal.
		#[source]
		source: io::Error,
	},
	/// The repository could not be read.
	#[error("the repository cannot be read ({source})")]
	Repository {
		/// The failure.
		#[from]
		source: omp_vcs::Error,
	},
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> GitAccessError + '_ {
	move |source| GitAccessError::Io { path: path.to_path_buf(), source }
}

/// The part of one repository that a commit writes.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct GitAccess {
	/// The canonical git directory of the checkout.
	directory: PathBuf,
	/// The directories to open.
	open:      Vec<PathBuf>,
	/// What stays closed inside them and in the checkout.
	closed:    Vec<PathBuf>,
	/// Unfinished steps that do not exist yet.
	absent:    Vec<PathBuf>,
}

impl GitAccess {
	/// Finds the repository of the project at the canonical path `root`.
	///
	/// # Errors
	///
	/// [`GitAccessError`] when a commit there cannot be told from the rest.
	pub fn of(root: &Path) -> Result<Self, GitAccessError> {
		let entry = root.join(".git");
		let kind = match fs::symlink_metadata(&entry) {
			Ok(entry) => entry.file_type(),
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				return Err(GitAccessError::Missing);
			},
			Err(error) => return Err(at(&entry)(error)),
		};
		if kind.is_symlink() {
			return Err(GitAccessError::Link { path: entry });
		}
		let directory = if kind.is_dir() {
			entry.clone()
		} else {
			let pointer = fs::read_to_string(&entry).map_err(at(&entry))?;
			let target = pointer
				.lines()
				.next()
				.and_then(|line| line.strip_prefix("gitdir: "))
				.ok_or_else(|| GitAccessError::NotRepository { path: entry.clone() })?;
			root.join(target.trim())
		};
		let directory = fs::canonicalize(&directory).map_err(at(&directory))?;
		let common = match fs::read_to_string(directory.join(COMMON_LINK)) {
			Ok(link) => {
				let common = directory.join(link.trim_end_matches(['\r', '\n']));
				fs::canonicalize(&common).map_err(at(&common))?
			},
			Err(error) if error.kind() == io::ErrorKind::NotFound => directory.clone(),
			Err(error) => return Err(at(&directory)(error)),
		};
		let whole = directory.join("HEAD").is_file()
			&& common.join(CONFIG).is_file()
			&& ["objects", "refs"]
				.iter()
				.all(|name| common.join(name).is_dir());
		if !whole {
			return Err(GitAccessError::NotRepository { path: directory });
		}

		let mut closed = vec![directory.join(WORKTREE_CONFIG), directory.join(COMMON_LINK)];
		let mut open = vec![directory.clone()];
		// Git reads most of these in the shared repository alone. They are closed
		// in a linked worktree too, so that nothing depends on which it reads.
		closed.push(directory.join(CONFIG));
		closed.extend(CLOSED_DIRECTORIES.map(|name| directory.join(name)));
		if common != directory {
			// Git writes the way back when it links a worktree. Without it `.git`
			// may name any repository.
			let back = directory.join("gitdir");
			let ours = directory.starts_with(common.join("worktrees"))
				&& fs::read_to_string(&back).is_ok_and(|link| {
					let link = directory.join(link.trim());
					fs::canonicalize(link).ok() == fs::canonicalize(&entry).ok()
				});
			if !ours {
				return Err(GitAccessError::NotOurs { path: directory });
			}
			closed.push(back);
			open.extend(
				SHARED
					.iter()
					.map(|name| common.join(name))
					.filter(|path| path.is_dir()),
			);
		}
		let mut absent = Vec::new();
		for name in UNFINISHED {
			let path = directory.join(name);
			let exists = fs::symlink_metadata(&path).is_ok();
			if !exists {
				absent.push(path.clone());
			}
			// Seatbelt closes also what does not exist, and a process can leave its
			// phase there. An empty directory for Bubblewrap would look like an
			// unfinished rebase to git.
			if exists || cfg!(target_os = "macos") {
				closed.push(path);
			}
		}
		if let Some(path) = open.iter().find(|path| is_link(path)).or_else(|| {
			cfg!(target_os = "linux")
				.then(|| closed.iter().find(|path| is_link(path)))
				.flatten()
		}) {
			return Err(GitAccessError::Link { path: path.clone() });
		}
		Ok(Self { directory, open, closed, absent })
	}

	/// The canonical git directory of the checkout, as the user approves it.
	#[must_use]
	pub fn directory(&self) -> &Path {
		&self.directory
	}

	/// The directories to open.
	#[must_use]
	pub fn open(&self) -> &[PathBuf] {
		&self.open
	}

	/// What stays closed, for the kernel and for omp's own writers.
	pub(crate) fn closed(&self) -> &[PathBuf] {
		&self.closed
	}

	/// Whether a commit writes at `path`, so that this access would open it.
	#[must_use]
	pub fn opens(&self, path: &Path) -> bool {
		self.open.iter().any(|open| path.starts_with(open))
			&& !self.closed.iter().any(|closed| path.starts_with(closed))
	}

	/// Whether `path` lies in no part that is closed already.
	fn opens_checkout(&self, path: &Path) -> bool {
		!self.closed.iter().any(|closed| path.starts_with(closed))
	}

	/// Refuses an access that the sandbox would not hold as it is named: a
	/// directory moved, or an entry that Bubblewrap would have to create.
	pub(crate) fn verify(&self) -> Result<(), (PathBuf, io::Error)> {
		for path in &self.open {
			let moved = |error| (path.clone(), error);
			if fs::canonicalize(path).map_err(moved)? != *path {
				return Err(moved(io::Error::other("a link leads away from the granted repository")));
			}
		}
		if cfg!(target_os = "linux") {
			for path in &self.closed {
				fs::symlink_metadata(path).map_err(|error| (path.clone(), error))?;
			}
		}
		Ok(())
	}
}

/// What git finds at a submodule: which `.git`, and which repository that
/// names.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Identity {
	entry:  (u64, u64),
	target: Option<(PathBuf, (u64, u64))>,
}

impl Identity {
	fn of(checkout: &Path) -> Option<Self> {
		let entry = checkout.join(".git");
		Some(Self {
			entry:  number(&entry)?,
			target: pointed(&entry).and_then(|target| {
				let number = number(&target)?;
				Some((target, number))
			}),
		})
	}
}

#[cfg(unix)]
fn number(path: &Path) -> Option<(u64, u64)> {
	use std::os::unix::fs::MetadataExt as _;

	let entry = fs::symlink_metadata(path).ok()?;
	Some((entry.dev(), entry.ino()))
}

/// There is no sandbox here that a grant could widen.
#[cfg(not(unix))]
fn number(path: &Path) -> Option<(u64, u64)> {
	fs::symlink_metadata(path).ok().map(|_| (0, 0))
}

/// The git directory that the file `entry` names.
fn pointed(entry: &Path) -> Option<PathBuf> {
	if !fs::symlink_metadata(entry).ok()?.is_file() {
		return None;
	}
	let pointer = fs::read_to_string(entry).ok()?;
	let target = pointer.lines().next()?.strip_prefix("gitdir: ")?.trim();
	fs::canonicalize(entry.parent()?.join(target)).ok()
}

/// Where the submodules of the repository at `root` are checked out.
fn checkouts(root: &Path, repository: &GitRepo) -> Result<Vec<PathBuf>, GitAccessError> {
	let known = repository.ref_tips()?;
	Ok(repository
		.gitlinks(&known)?
		.into_iter()
		.map(|link| root.join(link))
		.collect())
}

fn is_link(path: &Path) -> bool {
	fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink())
}

/// Something that a phase left behind and that would run a program later.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Seized {
	/// Where it was.
	pub path:     PathBuf,
	/// What it would have done.
	pub why:      &'static str,
	/// Where omp put it, when there was something to move.
	pub moved_to: Option<PathBuf>,
}

/// The time of one phase that may commit, from before its sandbox is built
/// until none of its processes is left.
#[derive(Debug)]
pub struct GitHold {
	root:     PathBuf,
	access:   GitAccess,
	/// What the repository could reach before the phase.
	tips:     BTreeSet<String>,
	links:    BTreeSet<String>,
	/// The checked-out submodules, and theirs, with what git finds there.
	subs:     Vec<(PathBuf, Option<Identity>)>,
	/// What omp created for the sandbox to cover.
	created:  Vec<PathBuf>,
	/// Whether a process of the phase may still run.
	outlived: AtomicBool,
	settled:  bool,
	_lock:    fs::File,
}

impl GitHold {
	/// Prepares the repository of the project at the canonical path `root`,
	/// whose git directory the user granted as `granted`. `state` is a directory
	/// of omp for this project; one phase at a time holds the repository.
	///
	/// # Errors
	///
	/// [`GitAccessError`]. The phase must not start then.
	pub fn take(root: &Path, granted: &Path, state: &Path) -> Result<Self, GitAccessError> {
		let lock_path = state.join("git-grant.lock");
		let lock = fs::File::options()
			.create(true)
			.truncate(false)
			.write(true)
			.open(&lock_path)
			.map_err(at(&lock_path))?;
		match lock.try_lock() {
			Ok(()) => {},
			Err(fs::TryLockError::WouldBlock) => return Err(GitAccessError::Busy),
			Err(fs::TryLockError::Error(error)) => return Err(at(&lock_path)(error)),
		}
		let access = GitAccess::of(root)?;
		if access.directory != granted {
			return Err(GitAccessError::Moved { path: granted.to_path_buf() });
		}
		let repository = GitRepo::require(root)?;
		let tips = repository.ref_tips()?;
		let links = repository.gitlinks(&tips)?;
		let mut hold = Self {
			root: root.to_path_buf(),
			access,
			tips,
			links,
			subs: Vec::new(),
			created: Vec::new(),
			outlived: AtomicBool::new(false),
			settled: false,
			_lock: lock,
		};
		hold.close_submodules(&repository)?;
		if cfg!(target_os = "linux") {
			hold.fill()?;
		}
		Ok(hold)
	}

	/// What the sandbox of the phase opens and closes.
	#[must_use]
	pub const fn access(&self) -> &GitAccess {
		&self.access
	}

	/// Records that a process of the phase did not end. It could change the
	/// repository after omp has looked, so the phase cannot count as done.
	pub fn outlived(&self) {
		self.outlived.store(true, Ordering::Release);
	}

	/// Closes the `.git` of every checked-out submodule: `git status` in the
	/// project follows it and obeys the settings it finds.
	fn close_submodules(&mut self, repository: &GitRepo) -> Result<(), GitAccessError> {
		let mut open = checkouts(&self.root, repository)?;
		while let Some(checkout) = open.pop() {
			if self.subs.iter().any(|(known, _)| *known == checkout) {
				continue;
			}
			let found = Identity::of(&checkout);
			if found.is_some() {
				let entry = checkout.join(".git");
				if cfg!(target_os = "linux") && is_link(&entry) {
					return Err(GitAccessError::Link { path: entry });
				}
				// Most lie in `modules`, which is closed, but one can lie in the
				// checkout.
				if let Some(target) =
					pointed(&entry).filter(|target| self.access.opens_checkout(target))
				{
					self.access.closed.push(target);
				}
				self.access.closed.push(entry);
				if let Ok(Some(nested)) = GitRepo::discover(&checkout)
					&& nested.root() == checkout
				{
					open.extend(checkouts(&checkout, &nested)?);
				}
			}
			self.subs.push((checkout, found));
		}
		Ok(())
	}

	/// Creates what is missing, so that a mount can cover it.
	fn fill(&mut self) -> Result<(), GitAccessError> {
		for path in self.access.closed.clone() {
			if fs::symlink_metadata(&path).is_ok() {
				// One that a run left behind when it was killed.
				if path.ends_with(COMMON_LINK)
					&& fs::read_to_string(&path).is_ok_and(|text| text == COMMON_HERE)
				{
					self.created.push(path);
				}
				continue;
			}
			let text = match path.file_name().and_then(|name| name.to_str()) {
				Some(COMMON_LINK) => Some(COMMON_HERE),
				Some(CONFIG | WORKTREE_CONFIG) => Some(""),
				_ => None,
			};
			self.created.push(path.clone());
			match text {
				// Git must never find the file without its text.
				Some(text) => {
					let whole = path.with_extension(format!("omp-{}", Ulid::generate()));
					fs::write(&whole, text)
						.and_then(|()| fs::rename(&whole, &path))
						.map_err(at(&path))?;
				},
				None => fs::create_dir(&path).map_err(at(&path))?,
			}
		}
		Ok(())
	}

	/// Ends the hold. Call it when no process of the phase is left.
	///
	/// Returns what the phase left behind that would run a program later. omp
	/// has moved it or taken it out of the index, and the phase must not count
	/// as done.
	pub fn settle(mut self) -> Vec<Seized> {
		self.end()
	}

	fn end(&mut self) -> Vec<Seized> {
		if std::mem::replace(&mut self.settled, true) {
			return Vec::new();
		}
		let mut seized = Vec::new();
		if self.outlived.load(Ordering::Acquire) {
			seized.push(Seized {
				path:     self.access.directory.clone(),
				why:      "a process of the phase did not end and can still write there",
				moved_to: None,
			});
		}
		for path in &self.access.absent {
			if fs::symlink_metadata(path).is_ok() {
				seized.push(Seized {
					path:     path.clone(),
					why:      "it holds unfinished steps, and such a step can be a command",
					moved_to: set_aside(&self.access.directory, path),
				});
			}
		}
		for (checkout, before) in &self.subs {
			if Identity::of(checkout) != *before {
				seized.push(Seized {
					path:     checkout.clone(),
					why:      "another repository stands in the place of a submodule",
					moved_to: set_aside(&self.root, &checkout.join(".git")),
				});
			}
		}
		if !self.check_links(&mut seized) {
			// Git may still read what omp cannot. A commit can hold the trap as
			// well as the index, so omp looks again without the index.
			let index = self.access.directory.join("index");
			seized.push(Seized {
				moved_to: set_aside(&self.access.directory, &index),
				path:     index,
				why:      "omp cannot read it to look for submodules",
			});
			if !self.check_links(&mut seized) {
				seized.push(
					Seized {
						path:     self.access.directory.clone(),
						why:      "omp cannot read this repository any more, so run no git command \
						           there 					           before you have looked at it",
						moved_to: None,
					},
				);
			}
		}
		for path in self.created.drain(..) {
			// Only what is still as omp made it. The user may have used it.
			let ours = match path.file_name().and_then(|name| name.to_str()) {
				Some(COMMON_LINK) => fs::read_to_string(&path).is_ok_and(|text| text == COMMON_HERE),
				Some(CONFIG | WORKTREE_CONFIG) => {
					fs::read_to_string(&path).is_ok_and(|text| text.is_empty())
				},
				_ => {
					let _ = fs::remove_dir(&path);
					false
				},
			};
			if ours {
				let _ = fs::remove_file(&path);
			}
		}
		seized
	}

	/// [`Self::take_back_links`], and whether that worked. The phase wrote what
	/// is read here, and the library can panic on a damaged index.
	fn check_links(&self, seized: &mut Vec<Seized>) -> bool {
		let check = std::panic::AssertUnwindSafe(|| self.take_back_links(seized));
		matches!(std::panic::catch_unwind(check), Ok(Ok(())))
	}

	/// Takes back the submodules that the phase added. `git status` goes into a
	/// submodule and obeys the settings there, and commands can write those.
	fn take_back_links(&self, seized: &mut Vec<Seized>) -> Result<(), omp_vcs::Error> {
		let repository = GitRepo::require(&self.root)?;
		let added = repository
			.gitlinks(&self.tips)?
			.into_iter()
			.filter(|link| !self.links.contains(link))
			.collect::<BTreeSet<_>>();
		if added.is_empty() {
			return Ok(());
		}
		for link in &added {
			let path = self.root.join(link);
			seized.push(Seized {
				moved_to: set_aside(&self.root, &path.join(".git")),
				path,
				why: "it was added as a submodule, and git runs what the settings of a submodule name",
			});
		}
		repository.drop_gitlinks(&added)
	}
}

impl Drop for GitHold {
	fn drop(&mut self) {
		for seized in self.end() {
			tracing::warn!(path = %seized.path.display(), why = seized.why, "taken back from a phase");
		}
	}
}

/// Gives `path` below `top` a name that git does not know. Returns the new one.
///
/// No link is followed. Where one stands on the way, or a file, that is what
/// gets the new name: git does not reach `path` through it any more either.
#[cfg(unix)]
fn set_aside(top: &Path, path: &Path) -> Option<PathBuf> {
	use rustix::fs::{Mode, OFlags, open, openat, renameat};

	let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
	let mut directory = open(top, flags, Mode::empty()).ok()?;
	let mut above = top.to_path_buf();
	let mut names = path.strip_prefix(top).ok()?.iter().peekable();
	while let Some(name) = names.next() {
		if names.peek().is_some()
			&& let Ok(next) = openat(&directory, name, flags, Mode::empty())
		{
			directory = next;
			above.push(name);
			continue;
		}
		let aside = aside_name(name);
		renameat(&directory, name, &directory, &aside).ok()?;
		return Some(above.join(aside));
	}
	None
}

#[cfg(not(unix))]
fn set_aside(_top: &Path, path: &Path) -> Option<PathBuf> {
	let aside = path.with_file_name(aside_name(path.file_name()?));
	fs::rename(path, &aside).ok().map(|()| aside)
}

fn aside_name(name: &OsStr) -> OsString {
	let mut aside = name.to_os_string();
	aside.push(format!(".omp-refused-{}", Ulid::generate()));
	aside
}

#[cfg(all(test, unix))]
#[path = "git_access_tests.rs"]
pub(crate) mod tests;
