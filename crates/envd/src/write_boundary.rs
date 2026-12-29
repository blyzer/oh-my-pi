//! The exec sandbox's write boundary, for writers in the omp process.
//!
//! The sandbox holds the programs that a session starts. The file tools write
//! from the omp process itself, where no kernel policy applies. A confined
//! environment (`omp_tools::roster::SelectedRoster::is_confined`) promises that
//! nothing of the session gets past the sandbox, so its document host carries a
//! [`WriteBoundary`] and asks it before every change.
//!
//! The boundary has no rules of its own: it asks the path policy compiled with
//! the sandbox, the one that already judges a redirection of the shell. So a
//! file tool can write what `bash` can write, and nothing else. Unlike `bash`
//! it offers no approval for a refused path.

#[cfg(unix)]
use std::fs;
use std::{fmt, io, path::Path, sync::Arc};

use omp_core::Str;
use omp_tool::WriteScopeDenied;
use url::Url;

use crate::exec_sandbox::ExecSandbox;

/// What the writers of one confined environment may change.
#[derive(Clone)]
pub(crate) struct WriteBoundary {
	/// `None` when no sandbox was constructed. Then nothing may change: a
	/// confined environment without a sandbox has no boundary to hold to.
	sandbox: Option<Arc<ExecSandbox>>,
}

impl fmt::Debug for WriteBoundary {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("WriteBoundary")
			.finish_non_exhaustive()
	}
}

impl WriteBoundary {
	pub(crate) const fn new(sandbox: Option<Arc<ExecSandbox>>) -> Self {
		Self { sandbox }
	}

	/// Admits a change to what the absolute `path` names. Links are followed, so
	/// a link inside the boundary that leads out of it is refused.
	pub(crate) fn admit_path(&self, path: &Path) -> Result<(), WriteScopeDenied> {
		self.judge(path, |sandbox| sandbox.admits_host_write(path))
	}

	/// Admits the removal of the entry `path` names, judged by where it stands
	/// and not by where a link there leads.
	pub(crate) fn admit_removal(&self, path: &Path) -> Result<(), WriteScopeDenied> {
		self.judge(path, |sandbox| sandbox.admits_host_removal(path))
	}

	/// Admits a change to `uri`. Only a `file:` URI names something the sandbox
	/// can judge; a write to any other resource leaves the boundary.
	pub(crate) fn admit_uri(&self, uri: &str) -> Result<(), WriteScopeDenied> {
		match file_path(uri) {
			Some(path) => self.admit_path(&path),
			None => Err(refused(uri)),
		}
	}

	/// As [`Self::admit_removal`], for a URI.
	pub(crate) fn admit_uri_removal(&self, uri: &str) -> Result<(), WriteScopeDenied> {
		match file_path(uri) {
			Some(path) => self.admit_removal(&path),
			None => Err(refused(uri)),
		}
	}

	fn judge(
		&self,
		path: &Path,
		admits: impl FnOnce(&ExecSandbox) -> bool,
	) -> Result<(), WriteScopeDenied> {
		if self.sandbox.as_deref().is_some_and(admits) {
			Ok(())
		} else {
			Err(refused(&path.to_string_lossy()))
		}
	}

	/// Creates the missing directories above `path`.
	///
	/// This and [`Self::replace`] walk from the writable root and follow no
	/// link, so a directory that a command swaps for a link after the check
	/// fails the write instead of redirecting it.
	#[cfg(unix)]
	pub(crate) fn create_parents(&self, path: &Path) -> io::Result<()> {
		self.sandbox(path)?.open_write_parent(path).map(drop)
	}

	/// Replaces the file `path` names with what `write` puts into a new one, in
	/// one step. Missing directories are created, and the file keeps the mode of
	/// the one it replaces. `io_fault` turns the boundary's own failures into
	/// the caller's error.
	#[cfg(unix)]
	pub(crate) fn replace<E>(
		&self,
		path: &Path,
		io_fault: impl Fn(io::Error) -> E,
		write: impl FnOnce(fs::File) -> Result<(), E>,
	) -> Result<(), E> {
		use rustix::fs::{AtFlags, FileType, Mode, OFlags};

		let (directory, name) = self
			.sandbox(path)
			.and_then(|sandbox| sandbox.open_write_parent(path))
			.map_err(&io_fault)?;
		let temporary = crate::tool_document::unique_temp_path(Path::new(&name));
		let file = rustix::fs::openat(
			&directory,
			&temporary,
			OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
			Mode::from_raw_mode(0o666),
		)
		.map(fs::File::from)
		.map_err(|error| io_fault(error.into()))?;
		let replaced = (|| {
			if let Ok(old) = rustix::fs::statat(&directory, &name, AtFlags::SYMLINK_NOFOLLOW)
				&& FileType::from_raw_mode(old.st_mode) == FileType::RegularFile
			{
				let mode = Mode::from_raw_mode(old.st_mode) & Mode::from_raw_mode(0o777);
				rustix::fs::fchmod(&file, mode).map_err(|error| io_fault(error.into()))?;
			}
			let written = file.try_clone().map_err(&io_fault)?;
			write(file)?;
			written.sync_all().map_err(&io_fault)?;
			rustix::fs::renameat(&directory, &temporary, &directory, &name)
				.map_err(|error| io_fault(error.into()))
		})();
		if replaced.is_err() {
			let _ = rustix::fs::unlinkat(&directory, &temporary, AtFlags::empty());
		}
		replaced
	}

	/// Makes the regular file `path` names executable. Returns whether that
	/// changed its mode.
	#[cfg(unix)]
	pub(crate) fn make_executable(&self, path: &Path) -> bool {
		use std::os::unix::fs::PermissionsExt as _;

		let Some(sandbox) = self.sandbox.as_deref() else {
			return false;
		};
		let Ok(file) = sandbox.open_host_write(path) else {
			return false;
		};
		let Ok(metadata) = file.metadata() else {
			return false;
		};
		let mut permissions = metadata.permissions();
		let next = permissions.mode() | 0o111;
		if !metadata.is_file() || next == permissions.mode() {
			return false;
		}
		permissions.set_mode(next);
		file.set_permissions(permissions).is_ok()
	}

	#[cfg(unix)]
	fn sandbox(&self, path: &Path) -> io::Result<&ExecSandbox> {
		self.sandbox.as_deref().ok_or_else(|| {
			io::Error::new(io::ErrorKind::PermissionDenied, refused(&path.to_string_lossy()))
		})
	}

	// No sandbox can be constructed on these systems, so nothing is admitted and
	// no writer gets this far.
	#[cfg(not(unix))]
	pub(crate) fn create_parents(&self, path: &Path) -> io::Result<()> {
		Err(io::Error::new(io::ErrorKind::PermissionDenied, refused(&path.to_string_lossy())))
	}

	#[cfg(not(unix))]
	pub(crate) fn replace<E>(
		&self,
		path: &Path,
		io_fault: impl Fn(io::Error) -> E,
		_write: impl FnOnce(std::fs::File) -> Result<(), E>,
	) -> Result<(), E> {
		self.create_parents(path).map_err(io_fault)
	}

	#[cfg(not(unix))]
	pub(crate) const fn make_executable(&self, _path: &Path) -> bool {
		false
	}
}

fn file_path(uri: &str) -> Option<std::path::PathBuf> {
	Url::parse(uri)
		.ok()
		.filter(|url| url.scheme() == "file")
		.and_then(|url| url.to_file_path().ok())
}

fn refused(target: &str) -> WriteScopeDenied {
	WriteScopeDenied::OutsideSandbox { target: Str::new(target) }
}
