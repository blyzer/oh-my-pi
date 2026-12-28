//! One name a builtin creates, replaces, links, renames or removes.
//!
//! A path policy judges a path, but a system call resolves it again. A command
//! in the sandbox can swap a directory for a link in between, and the builtin,
//! which runs outside the sandbox, would then act wherever the link points.
//! With a policy installed a [`Place`] therefore holds the directory itself,
//! reached without following a link after the admission ([`write_site`]), and
//! acts on the name in it. Without one it is the path, used as it always was.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use omp_shell::PathPolicy;

use crate::host::Host;
#[cfg(unix)]
use crate::{
	host::{WriteSite, write_site},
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

impl Place {
	/// Admits `path` for writing and reaches it. A refusal reads as that of
	/// [`Host::ensure_writable`].
	#[cfg_attr(test, track_caller)]
	pub(crate) fn reach(host: &Host, path: impl AsRef<Path>) -> io::Result<Self> {
		Self::reach_with(host.path_policy().map(|policy| &**policy), host.resolve(path))
	}

	/// [`Self::reach`] for an absolute `path`, without a [`Host`].
	#[cfg_attr(test, track_caller)]
	pub(crate) fn reach_with(policy: Option<&dyn PathPolicy>, path: PathBuf) -> io::Result<Self> {
		let Some(policy) = policy else {
			return Ok(Self::Named(path));
		};
		// Judged as spelled first, so an error of the walk tells nothing about a
		// path outside the sandbox.
		policy.check_write(&path).map_err(io::Error::other)?;
		#[cfg(unix)]
		{
			write_site(Some(policy), path).map(Self::Held)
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

	/// Renames what is here to `to`, replacing what `to` holds as `rename(2)`
	/// does.
	pub(crate) fn rename_to(&self, to: &Self) -> io::Result<()> {
		match (self, to) {
			(Self::Named(from), Self::Named(to)) => fs::rename(from, to),
			#[cfg(unix)]
			(Self::Held(from), Self::Held(to)) => from.dir.rename_into(&from.name, &to.dir, &to.name),
			#[cfg(unix)]
			_ => Err(io::ErrorKind::InvalidInput.into()),
		}
	}

	/// Makes `new` another name of the file that is here.
	pub(crate) fn hard_link_to(&self, new: &Self) -> io::Result<()> {
		match (self, new) {
			(Self::Named(from), Self::Named(new)) => fs::hard_link(from, new),
			#[cfg(unix)]
			(Self::Held(from), Self::Held(new)) => from.dir.link_at(&from.name, &new.dir, &new.name),
			#[cfg(unix)]
			_ => Err(io::ErrorKind::InvalidInput.into()),
		}
	}

	/// Creates the directory unless it is there already.
	pub(crate) fn ensure_dir(&self) -> io::Result<()> {
		match self {
			Self::Named(path) => fs::create_dir_all(path),
			#[cfg(unix)]
			Self::Held(site) => match site.dir.mkdir_at(&site.name, 0o777) {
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

	/// Changes the permission bits.
	#[cfg(target_os = "linux")]
	pub(crate) fn set_mode(&self, mode: u32) -> io::Result<()> {
		use std::os::unix::fs::PermissionsExt as _;

		match self {
			Self::Named(path) => fs::set_permissions(path, fs::Permissions::from_mode(mode)),
			Self::Held(site) => site.dir.chmod_at(&site.name, mode),
		}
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
	pub(crate) fn make_fifo(&self) -> io::Result<()> {
		match self {
			Self::Named(path) => fsutil::make_fifo(path),
			Self::Held(site) => site.dir.mkfifo_at(&site.name, 0o666),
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
