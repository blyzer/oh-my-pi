//! One name a builtin creates, replaces, links, renames or removes.
//!
//! A path policy judges a path, but a system call resolves it again. A command
//! in the sandbox can swap a directory for a link in between, and the builtin,
//! which runs outside the sandbox, would then act wherever the link points.
//! With a policy installed a [`Place`] therefore holds the directory itself,
//! reached without following a link after the admission ([`checked_site`]), and
//! acts on the name in it. Without one it is the path, used as it always was.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use omp_shell::{PathDenied, PathPolicy};

use crate::host::{Check, Host};
#[cfg(unix)]
use crate::{
	host::{WriteSite, checked_site},
	support::{
		fsutil,
		safe_traversal::{DirFd, SymlinkBehavior},
	},
};

/// Where a change that is not a file open lands. Its operations never follow a
/// link the name itself holds.
pub(crate) enum Place {
	/// No policy is installed: ordinary operations on the path.
	Named(PathBuf),
	/// The admitted name in its held directory.
	#[cfg(unix)]
	Held(WriteSite),
}

/// The refusal of another name for an entry.
#[derive(Debug, thiserror::Error)]
#[error("{0}, which has to keep its name")]
struct MoveDenied(#[source] PathDenied);

/// Admits another name for the entry at the physical `path`: a rename, a
/// backup, a hard link.
pub(crate) fn admit_move(policy: Option<&dyn PathPolicy>, path: &Path) -> io::Result<()> {
	policy.map_or(Ok(()), |policy| {
		policy
			.check_move(path)
			.map_err(|denied| io::Error::other(MoveDenied(denied)))
	})
}

/// A [`Place`] whose entry may get another name. Only this can be renamed or
/// linked, so no caller can leave out the question.
pub(crate) struct Movable<'a>(&'a Place);

impl Movable<'_> {
	/// Renames what is here to `to`, replacing what `to` holds as `rename(2)`
	/// does.
	pub(crate) fn rename_to(&self, to: &Place) -> io::Result<()> {
		match (self.0, to) {
			(Place::Named(from), Place::Named(to)) => fs::rename(from, to),
			#[cfg(unix)]
			(Place::Held(from), Place::Held(to)) => from.dir.rename_into(&from.name, &to.dir, &to.name),
			#[cfg(unix)]
			_ => Err(io::ErrorKind::InvalidInput.into()),
		}
	}

	/// Makes `new` another name of the file that is here.
	pub(crate) fn hard_link_to(&self, new: &Place) -> io::Result<()> {
		match (self.0, new) {
			(Place::Named(from), Place::Named(new)) => fs::hard_link(from, new),
			#[cfg(unix)]
			(Place::Held(from), Place::Held(new)) => from.dir.link_at(&from.name, &new.dir, &new.name),
			#[cfg(unix)]
			_ => Err(io::ErrorKind::InvalidInput.into()),
		}
	}
}

impl Place {
	/// Asks the policy whether the entry here may get another name.
	pub(crate) fn to_move(&self, host: &Host) -> io::Result<Movable<'_>> {
		admit_move(host.path_policy().map(|policy| &**policy), self.path())?;
		Ok(Movable(self))
	}

	/// Admits `path` for writing and reaches it. A refusal reads as that of
	/// [`Host::ensure_writable`].
	#[cfg_attr(test, track_caller)]
	pub(crate) fn reach(host: &Host, path: impl AsRef<Path>) -> io::Result<Self> {
		Self::reach_with(host.path_policy().map(|policy| &**policy), host.resolve(path))
	}

	/// [`Self::reach`] for an absolute `path`, without a [`Host`].
	#[cfg_attr(test, track_caller)]
	pub(crate) fn reach_with(policy: Option<&dyn PathPolicy>, path: PathBuf) -> io::Result<Self> {
		Self::reach_checked(policy, path, |policy, path| policy.check_write(path))
	}

	/// [`Self::reach`] for an entry to remove, which is judged as the entry it
	/// is: a link by where it stands.
	#[cfg_attr(test, track_caller)]
	pub(crate) fn reach_to_remove(host: &Host, path: impl AsRef<Path>) -> io::Result<Self> {
		Self::reach_checked(
			host.path_policy().map(|policy| &**policy),
			host.resolve(path),
			|policy, path| policy.check_remove(path),
		)
	}

	#[cfg_attr(test, track_caller)]
	fn reach_checked(
		policy: Option<&dyn PathPolicy>,
		path: PathBuf,
		check: Check,
	) -> io::Result<Self> {
		let Some(policy) = policy else {
			return Ok(Self::Named(path));
		};
		// Judged as spelled first, so an error of the walk tells nothing about a
		// path outside the sandbox.
		check(policy, &path).map_err(io::Error::other)?;
		#[cfg(unix)]
		{
			checked_site(Some(policy), path, check).map(Self::Held)
		}
		#[cfg(not(unix))]
		{
			Ok(Self::Named(path))
		}
	}

	/// The path; the admitted physical one when the directory is held.
	pub(crate) fn path(&self) -> &Path {
		match self {
			Self::Named(path) => path,
			#[cfg(unix)]
			Self::Held(site) => &site.path,
		}
	}

	/// Removes a file or a link.
	pub(crate) fn remove_file(&self) -> io::Result<()> {
		match self {
			Self::Named(path) => fs::remove_file(path),
			#[cfg(unix)]
			Self::Held(site) => site.dir.unlink_at(&site.name, false),
		}
	}

	/// Removes an empty directory.
	pub(crate) fn remove_dir(&self) -> io::Result<()> {
		match self {
			Self::Named(path) => fs::remove_dir(path),
			#[cfg(unix)]
			Self::Held(site) => site.dir.unlink_at(&site.name, true),
		}
	}

	/// Removes a directory with all it holds, following no link. The policy
	/// admits a directory only when nothing beneath it is protected.
	pub(crate) fn remove_dir_all(&self) -> io::Result<()> {
		match self {
			Self::Named(path) => fs::remove_dir_all(path),
			#[cfg(unix)]
			Self::Held(site) => remove_tree(&site.dir, &site.name),
		}
	}

	/// Creates the directory, with all permissions less `umask`, unless it is
	/// there already.
	pub(crate) fn ensure_dir(&self, umask: u32) -> io::Result<()> {
		match self {
			#[cfg(unix)]
			Self::Named(path) => {
				use std::os::unix::fs::DirBuilderExt as _;

				fs::DirBuilder::new()
					.recursive(true)
					.mode(0o777 & !umask)
					.create(path)
			},
			#[cfg(not(unix))]
			Self::Named(path) => {
				let _ = umask;
				fs::create_dir_all(path)
			},
			#[cfg(unix)]
			Self::Held(site) => match site.dir.mkdir_at(&site.name, 0o777 & !umask) {
				Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
					site
						.dir
						.open_subdir(&site.name, SymlinkBehavior::NoFollow)?;
					Ok(())
				},
				result => result,
			},
		}
	}
}

#[cfg(unix)]
impl Place {
	/// Creates a directory with `mode`, before the umask.
	pub(crate) fn create_dir(&self, mode: u32) -> io::Result<()> {
		use std::os::unix::fs::DirBuilderExt as _;

		match self {
			Self::Named(path) => fs::DirBuilder::new().mode(mode).create(path),
			Self::Held(site) => site.dir.mkdir_at(&site.name, mode),
		}
	}

	/// Changes the permission bits of the directory here, and keeps the others,
	/// such as a set-group-ID bit that the directory above handed down. The name
	/// may lead elsewhere by now, also to another name of a protected file, so
	/// it is opened as a directory first.
	pub(crate) fn set_dir_mode(&self, mode: u32) -> io::Result<()> {
		let dir = match self {
			Self::Named(path) => DirFd::open(path, SymlinkBehavior::NoFollow)?,
			Self::Held(site) => site
				.dir
				.open_subdir(&site.name, SymlinkBehavior::NoFollow)?,
		};
		let others = u32::from(dir.stat()?.st_mode) & 0o7000;
		dir.set_mode(mode | others)
	}

	/// Creates a symbolic link that holds `target`.
	pub(crate) fn symlink(&self, target: &Path) -> io::Result<()> {
		match self {
			Self::Named(path) => std::os::unix::fs::symlink(target, path),
			Self::Held(site) => site.dir.symlink_at(target, &site.name),
		}
	}

	/// Reads what the symbolic link here holds.
	#[cfg(unix)]
	pub(crate) fn read_link(&self) -> io::Result<PathBuf> {
		match self {
			Self::Named(path) => fs::read_link(path),
			Self::Held(site) => site.dir.read_link_at(&site.name),
		}
	}

	/// Opens what is here to read or set its extended attributes.
	#[cfg(not(any(target_os = "macos", target_os = "redox")))]
	pub(crate) fn open_for_attributes(&self) -> io::Result<fs::File> {
		match self {
			Self::Named(path) => fs::File::open(path),
			Self::Held(site) => site.dir.open_read_nonblocking_at(&site.name),
		}
	}

	/// Creates a FIFO with mode `0666`, before the umask.
	pub(crate) fn make_fifo(&self, umask: u32) -> io::Result<()> {
		let mode = 0o666 & !umask;
		match self {
			Self::Named(path) => fsutil::make_fifo(path, mode),
			Self::Held(site) => site.dir.mkfifo_at(&site.name, mode),
		}
	}
}

#[cfg(unix)]
fn remove_tree(dir: &DirFd, name: &std::ffi::OsStr) -> io::Result<()> {
	let stat = dir.stat_at(name, SymlinkBehavior::NoFollow)?;
	if u32::from(stat.st_mode) & u32::from(libc::S_IFMT) != u32::from(libc::S_IFDIR) {
		return dir.unlink_at(name, false);
	}
	let held = dir.open_subdir(name, SymlinkBehavior::NoFollow)?;
	for entry in held.read_dir()? {
		remove_tree(&held, &entry)?;
	}
	dir.unlink_at(name, true)
}
