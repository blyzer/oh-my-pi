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
	private:  PrivateRepo,
	granted:  PathBuf,
	top:      PathBuf,
	imported: bool,
	_lock:    fs::File,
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
		// Keep interrupted phases: their stashes can hold the user's only copy.
		if all.exists() {
			for entry in fs::read_dir(&all).map_err(at(&all))? {
				let entry = entry.map_err(at(&all))?;
				preserve(&entry.path());
			}
		}
		// A new name each time: a process that outlives its phase can write in the
		// old directory, and must not write in the next one.
		let top = all.join(Ulid::generate().to_string());
		fs::create_dir_all(&top).map_err(at(&top))?;
		let top = fs::canonicalize(&top).map_err(at(&top))?;
		let repository = GitRepo::require(root).map_err(PrivateError::from)?;
		let private = PrivateRepo::create(repository, top.clone())?;
		Ok(Self { private, granted: granted.to_path_buf(), top, imported: false, _lock: lock })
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
	pub fn import(mut self) -> Result<(), PrivateError> {
		self.private.import()?;
		self.imported = true;
		Ok(())
	}
}

impl Drop for GitHold {
	fn drop(&mut self) {
		if self.imported {
			let _ = fs::remove_dir_all(&self.top);
		} else {
			preserve(&self.top);
		}
	}
}

/// Failed imports are evidence and may hold the only copy of a stash. Never
/// remove them, even if moving them or writing the recovery note fails.
fn preserve(top: &Path) {
	let Some(state) = top.parent().and_then(Path::parent) else {
		return;
	};
	let saved = state.join("git-recovery");
	let destination = saved.join(top.file_name().unwrap_or_default());
	let kept = if fs::create_dir_all(&saved)
		.and_then(|()| fs::rename(top, &destination))
		.is_ok()
	{
		destination
	} else {
		top.to_path_buf()
	};
	let note = "This phase was not imported. Its stash, index and commits are preserved in \
	            phase/.\n\nBefore running Git here, review phase/config, all its includes, hooks \
	            and objects/info/alternates: the phase could change them. Do not apply this index \
	            over your current checkout. After reviewing those files, use Git with \
	            --git-dir=<saved>/phase and a SEPARATE empty --work-tree to inspect refs/stash \
	            (`git stash show -p`) and branches (`git log --all`). Export the desired patch \
	            with `git diff <base> <commit>` or `git stash show -p`, review it, then apply it \
	            to a separate clone. Never reset your current checkout to this index.\n";
	let _ = fs::write(kept.join("RECOVER.txt"), note);
	eprintln!(
		"The phase was not imported. Its Git data is preserved at {}. Read RECOVER.txt there before \
		 recovering stashes or commits; its settings are untrusted.",
		kept.display()
	);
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

	#[test]
	fn refused_cancelled_and_interrupted_stashes_survive_the_next_phase() {
		for ending in ["refused", "cancelled", "killed"] {
			let base = tempfile::tempdir().expect("base");
			let root = base.path().join("project");
			let state = base.path().join("state");
			fs::create_dir_all(&root).expect("root");
			fs::create_dir_all(&state).expect("state");
			git(&root, &["init", "-q"]);
			fs::write(root.join("file"), "before\n").expect("file");
			git(&root, &["add", "file"]);
			git(&root, &["commit", "-qm", "base"]);
			fs::write(root.join("file"), "only copy of my work\n").expect("edits");
			let granted = fs::canonicalize(root.join(".git")).expect("git dir");
			let hold = GitHold::take(&root, &granted, &state).expect("hold");
			let directory = hold.directory();
			let done = std::process::Command::new("git")
				.args(["-c", "user.name=a", "-c", "user.email=a@b", "stash", "push"])
				.env("GIT_DIR", &directory)
				.current_dir(&root)
				.output()
				.expect("stash");
			assert!(done.status.success(), "{done:?}");
			assert_eq!(fs::read_to_string(root.join("file")).expect("file"), "before\n", "control");
			if ending == "refused" {
				assert!(hold.import().is_err());
			} else if ending == "killed" {
				// A killed process runs no Drop. Release only the OS lock, like exit.
				hold._lock.unlock().expect("unlock");
				std::mem::forget(hold);
			} else {
				drop(hold);
			}
			let next = GitHold::take(&root, &granted, &state).expect("next");
			let saved = fs::read_dir(state.join("git-recovery"))
				.expect("recovery")
				.next()
				.expect("saved")
				.expect("entry")
				.path();
			assert!(saved.join("RECOVER.txt").is_file());
			let shown = std::process::Command::new("git")
				.args(["stash", "show", "-p"])
				.env("GIT_DIR", saved.join("phase"))
				.current_dir(&root)
				.output()
				.expect("show stash");
			assert!(shown.status.success(), "{ending}: {shown:?}");
			assert!(
				String::from_utf8_lossy(&shown.stdout).contains("only copy of my work"),
				"{ending}"
			);
			drop(next);
		}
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
		assert!(
			state
				.join("git-recovery")
				.read_dir()
				.expect("saved")
				.next()
				.is_some()
		);
		let next = GitHold::take(&root, &granted, &state).expect("hold");
		assert_ne!(next.directory(), directory);
		drop(next);

		fs::rename(&granted, base.join("kept")).expect("move");
		fs::write(&granted, format!("gitdir: {}\n", other.join(".git").display())).expect("pointer");
		let refused = GitHold::take(&root, &granted, &state);
		assert!(matches!(refused, Err(GitPlaceError::Moved { .. })), "{refused:?}");
	}
}
