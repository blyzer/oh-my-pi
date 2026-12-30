//! The repository that a workflow phase commits in.
//!
//! The project's own git directory stays closed to every phase. One that may
//! commit gets a [`PrivateRepo`] in omp's state, and omp imports what it
//! committed after the phase. [`GitHold`] is the time in between.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use omp_core::Ulid;
use omp_vcs::git::{GitRepo, PrivateError, PrivateRepo};

/// What a commit never writes in a git directory: the settings, and what git
/// runs programs from or keeps other repositories in.
const NOT_COMMITTED: [&str; 10] = [
	"config",
	"config.lock",
	"config.worktree",
	"commondir",
	"gitdir",
	"hooks",
	"info",
	"modules",
	"remotes",
	"worktrees",
];

/// Why a phase cannot commit in a project.
#[derive(Debug, thiserror::Error)]
pub enum GitPlaceError {
	/// The project has no `.git` of its own.
	#[error("the project has no .git; run the workflow in the top directory of a repository")]
	Missing,
	/// `.git` is a link.
	#[error("{} is a link, and omp commits only where the project itself lies", path.display())]
	Link {
		/// The link.
		path: PathBuf,
	},
	/// The directory lacks what every repository has.
	#[error("{} is not a git directory", path.display())]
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
	#[error("{} cannot be used ({source})", path.display())]
	Io {
		/// The path concerned.
		path:   PathBuf,
		/// The refusal.
		#[source]
		source: io::Error,
	},
	/// The phase can have no repository of its own.
	#[error(transparent)]
	Private(#[from] PrivateError),
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> GitPlaceError + '_ {
	move |source| GitPlaceError::Io { path: path.to_path_buf(), source }
}

/// Where the repository of a project lies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitPlace {
	/// The canonical git directory of the checkout, as the user approves it.
	pub directory: PathBuf,
	/// The one with the objects and branches. Another one only in a linked
	/// worktree.
	pub common:    PathBuf,
}

impl GitPlace {
	/// Finds the repository of the project at the canonical path `root`.
	///
	/// # Errors
	///
	/// [`GitPlaceError`] when the project does not clearly own one.
	pub fn of(root: &Path) -> Result<Self, GitPlaceError> {
		let entry = root.join(".git");
		let kind = match fs::symlink_metadata(&entry) {
			Ok(entry) => entry.file_type(),
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				return Err(GitPlaceError::Missing);
			},
			Err(error) => return Err(at(&entry)(error)),
		};
		if kind.is_symlink() {
			return Err(GitPlaceError::Link { path: entry });
		}
		let directory = if kind.is_dir() {
			entry.clone()
		} else {
			let pointer = fs::read_to_string(&entry).map_err(at(&entry))?;
			let target = pointer
				.lines()
				.next()
				.and_then(|line| line.strip_prefix("gitdir: "))
				.ok_or_else(|| GitPlaceError::NotRepository { path: entry.clone() })?;
			root.join(target.trim())
		};
		let directory = fs::canonicalize(&directory).map_err(at(&directory))?;
		let common = match fs::read_to_string(directory.join("commondir")) {
			Ok(link) => {
				let common = directory.join(link.trim_end_matches(['\r', '\n']));
				fs::canonicalize(&common).map_err(at(&common))?
			},
			Err(error) if error.kind() == io::ErrorKind::NotFound => directory.clone(),
			Err(error) => return Err(at(&directory)(error)),
		};
		let whole = directory.join("HEAD").is_file()
			&& common.join("config").is_file()
			&& ["objects", "refs"]
				.iter()
				.all(|name| common.join(name).is_dir());
		if !whole {
			return Err(GitPlaceError::NotRepository { path: directory });
		}
		if common != directory {
			// Git writes the way back when it links a worktree. Without it `.git`
			// may name any repository.
			let ours = directory.starts_with(common.join("worktrees"))
				&& fs::read_to_string(directory.join("gitdir")).is_ok_and(|link| {
					let link = directory.join(link.trim());
					fs::canonicalize(link).ok() == fs::canonicalize(&entry).ok()
				});
			if !ours {
				return Err(GitPlaceError::NotOurs { path: directory });
			}
		}
		Ok(Self { directory, common })
	}

	/// Whether git writes `path` when it commits.
	#[must_use]
	pub fn commits_to(&self, path: &Path) -> bool {
		[&self.directory, &self.common]
			.into_iter()
			.find_map(|directory| path.strip_prefix(directory).ok())
			.and_then(|below| below.components().next())
			.is_some_and(|first| {
				let first = first.as_os_str();
				!NOT_COMMITTED
					.iter()
					.any(|name| first.eq_ignore_ascii_case(name))
			})
	}
}

/// The time of one phase that may commit, from before its sandbox is built
/// until omp has imported its commits. The private repository ends with it.
#[derive(Debug)]
pub struct GitHold {
	private: PrivateRepo,
	granted: PathBuf,
	top:     PathBuf,
	_lock:   fs::File,
}

impl GitHold {
	/// Prepares a private repository for a phase of the project at the canonical
	/// path `root`, whose git directory the user granted as `granted`. `state`
	/// is omp's directory for this project; one phase at a time holds it.
	///
	/// # Errors
	///
	/// [`GitPlaceError`]. The phase must not start then.
	pub fn take(root: &Path, granted: &Path, state: &Path) -> Result<Self, GitPlaceError> {
		let lock_path = state.join("git-grant.lock");
		let lock = fs::File::options()
			.create(true)
			.truncate(false)
			.write(true)
			.open(&lock_path)
			.map_err(at(&lock_path))?;
		match lock.try_lock() {
			Ok(()) => {},
			Err(fs::TryLockError::WouldBlock) => return Err(GitPlaceError::Busy),
			Err(fs::TryLockError::Error(error)) => return Err(at(&lock_path)(error)),
		}
		if GitPlace::of(root)?.directory != granted {
			return Err(GitPlaceError::Moved { path: granted.to_path_buf() });
		}
		let all = state.join("git");
		// What a killed omp left. Nobody imports that any more.
		let _ = fs::remove_dir_all(&all);
		// A new name each time: a process that outlives its phase can write in the
		// old directory, and must not write in the next one.
		let top = all.join(Ulid::generate().to_string());
		fs::create_dir_all(&top).map_err(at(&top))?;
		let top = fs::canonicalize(&top).map_err(at(&top))?;
		let repository = GitRepo::require(root).map_err(PrivateError::from)?;
		let private = PrivateRepo::create(repository, top.clone())?;
		Ok(Self { private, granted: granted.to_path_buf(), top, _lock: lock })
	}

	/// The git directory of the phase, the only one that it may write.
	#[must_use]
	pub fn directory(&self) -> PathBuf {
		self.private.directory()
	}

	/// The git directory of the project, which the user granted.
	#[must_use]
	pub fn granted(&self) -> &Path {
		&self.granted
	}

	/// Imports what the phase committed.
	///
	/// # Errors
	///
	/// [`PrivateError`] when the phase left more than omp imports. The branches
	/// of the project are then as they were.
	pub fn import(self) -> Result<(), PrivateError> {
		self.private.import()
	}
}

impl Drop for GitHold {
	fn drop(&mut self) {
		// The next phase removes what stays.
		let _ = fs::remove_dir_all(&self.top);
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;

	fn git(directory: &Path, arguments: &[&str]) {
		let done = std::process::Command::new("git")
			.args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
			.args(arguments)
			.current_dir(directory)
			.env("GIT_CONFIG_GLOBAL", "/dev/null")
			.env("GIT_CONFIG_NOSYSTEM", "1")
			.output()
			.expect("git");
		assert!(done.status.success(), "git {arguments:?}: {done:?}");
	}

	/// One phase at a time commits, only in the granted repository, and always
	/// in a new directory.
	#[test]
	fn a_hold_is_for_one_phase_and_the_granted_repository() {
		let base = tempfile::tempdir().expect("base");
		let base = fs::canonicalize(base.path()).expect("canonical");
		let (root, other, state) = (base.join("project"), base.join("other"), base.join("state"));
		for directory in [&root, &other, &state] {
			fs::create_dir_all(directory).expect("directory");
		}
		git(&root, &["init", "-q"]);
		git(&other, &["init", "-q"]);
		let granted = root.join(".git");
		let first = GitHold::take(&root, &granted, &state).expect("hold");
		let directory = first.directory();
		assert!(directory.join("HEAD").is_file());
		assert!(matches!(GitHold::take(&root, &granted, &state), Err(GitPlaceError::Busy)));
		drop(first);
		assert!(!directory.exists());
		let next = GitHold::take(&root, &granted, &state).expect("hold");
		assert_ne!(next.directory(), directory);
		drop(next);

		fs::rename(&granted, base.join("kept")).expect("move");
		fs::write(&granted, format!("gitdir: {}\n", other.join(".git").display())).expect("pointer");
		let refused = GitHold::take(&root, &granted, &state);
		assert!(matches!(refused, Err(GitPlaceError::Moved { .. })), "{refused:?}");
	}
}
