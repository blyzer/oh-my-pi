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
use std::{
	ffi::OsStr,
	fs,
	os::fd::{AsFd, OwnedFd},
	path::PathBuf,
};
use std::{
	fmt, io,
	path::Path,
	sync::{Arc, OnceLock},
};

use omp_core::Str;
use omp_tool::WriteScopeDenied;
use omp_tools::direct_writes::{DirectWrites, LimitedWrites};
use url::Url;

use crate::{docs::DocumentHost, exec_sandbox::ExecSandbox, write_scope};

/// The boundary of a session once its sandbox exists. A document host and the
/// document server behind it hold the same one, so that the server can judge
/// what it opened after the host has judged the path.
pub(crate) type SharedBoundary = Arc<OnceLock<WriteBoundary>>;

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

	/// Admits a change to the entry `name` of an opened `directory`, judged by
	/// where that directory stands now. A path can lead elsewhere after it was
	/// admitted; an opened directory cannot.
	#[cfg(unix)]
	pub(crate) fn admit_entry(&self, directory: &impl AsFd, name: &OsStr) -> io::Result<()> {
		self.admit_opened(&opened_path(directory)?.join(name))
	}

	/// As [`Self::admit_entry`], for an opened file or directory itself.
	#[cfg(unix)]
	pub(crate) fn admit_file(&self, file: &impl AsFd) -> io::Result<()> {
		self.admit_opened(&opened_path(file)?)
	}

	#[cfg(unix)]
	fn admit_opened(&self, path: &Path) -> io::Result<()> {
		self
			.admit_removal(path)
			.map_err(|denied| io::Error::new(io::ErrorKind::PermissionDenied, denied))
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
		self.replace_in(path, io_fault, |_, _, file| write(file))
	}

	/// As [`Self::replace`], for a writer that also reads the old file: `write`
	/// gets the directory it stands in, its name there and the new file.
	#[cfg(unix)]
	pub(crate) fn replace_in<E>(
		&self,
		path: &Path,
		io_fault: impl Fn(io::Error) -> E,
		write: impl FnOnce(&OwnedFd, &OsStr, fs::File) -> Result<(), E>,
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
			write(&directory, &name, file)?;
			written.sync_all().map_err(&io_fault)?;
			rustix::fs::renameat(&directory, &temporary, &directory, &name)
				.map_err(|error| io_fault(error.into()))
		})();
		if replaced.is_err() {
			let _ = rustix::fs::unlinkat(&directory, &temporary, AtFlags::empty());
		}
		replaced
	}

	/// Opens the file `path` names to add to its end. A missing one is created,
	/// with the directories above it.
	#[cfg(unix)]
	pub(crate) fn append(&self, path: &Path) -> io::Result<fs::File> {
		self.create_parents(path)?;
		self.sandbox(path)?.open_host_append(path)
	}

	/// Gives the regular file `path` names the permission bits `mode`.
	#[cfg(unix)]
	pub(crate) fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
		use std::os::unix::fs::PermissionsExt as _;

		use rustix::fs::{Mode, OFlags};

		let (directory, name) = self.sandbox(path)?.open_write_parent(path)?;
		let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
		let file = fs::File::from(rustix::fs::openat(&directory, &name, flags, Mode::empty())?);
		if !file.metadata()?.is_file() {
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
		}
		file.set_permissions(fs::Permissions::from_mode(mode))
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
	pub(crate) fn admit_entry<T>(&self, _directory: &T, name: &std::ffi::OsStr) -> io::Result<()> {
		self.create_parents(Path::new(name))
	}

	#[cfg(not(unix))]
	pub(crate) fn admit_file<T>(&self, _file: &T) -> io::Result<()> {
		self.create_parents(Path::new("an opened file"))
	}

	#[cfg(not(unix))]
	pub(crate) fn append(&self, path: &Path) -> io::Result<std::fs::File> {
		Err(io::Error::new(io::ErrorKind::PermissionDenied, refused(&path.to_string_lossy())))
	}

	#[cfg(not(unix))]
	pub(crate) fn set_mode(&self, path: &Path, _mode: u32) -> io::Result<()> {
		self.create_parents(path)
	}

	#[cfg(not(unix))]
	pub(crate) const fn make_executable(&self, _path: &Path) -> bool {
		false
	}
}

/// For the tools that change files without the document host.
impl DirectWrites for DocumentHost {
	fn limit(&self) -> Option<&dyn LimitedWrites> {
		self
			.write_boundary()
			.map(|boundary| boundary as &dyn LimitedWrites)
	}

	fn read_base(&self, path: &std::path::Path) -> std::io::Result<Option<(Vec<u8>, Vec<u8>)>> {
		if self.write_boundary().is_none() {
			return Ok(None);
		}
		self.read_base_blocking(path).map(Some)
	}

	fn commit_files(
		&self,
		files: &[(&std::path::Path, &[u8], &[u8], &[u8])],
	) -> std::io::Result<omp_tools::direct_writes::AuthorityWrite> {
		// No sandbox boundary: the session writes as the user, including
		// through its own links, and keeps the recovery snapshot. The
		// authority path does neither.
		if self.write_boundary().is_none() {
			return Ok(omp_tools::direct_writes::AuthorityWrite::Unsupported);
		}
		self.commit_files_text_blocking(files)?;
		Ok(omp_tools::direct_writes::AuthorityWrite::Committed)
	}
}

impl LimitedWrites for WriteBoundary {
	fn admit(&self, path: &Path) -> Result<(), WriteScopeDenied> {
		if let Some(scope) = write_scope::current() {
			scope.admit_path(path)?;
		}
		self.admit_path(path)
	}

	fn replace(&self, path: &Path, content: &[u8]) -> io::Result<()> {
		self.replace(path, |error| error, |mut file| io::Write::write_all(&mut file, content))
	}

	fn append(&self, path: &Path) -> io::Result<std::fs::File> {
		self.append(path)
	}
}

/// Where an opened file or directory stands now.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn opened_path(file: &impl AsFd) -> io::Result<PathBuf> {
	use std::os::fd::AsRawFd as _;

	fs::read_link(format!("/proc/self/fd/{}", file.as_fd().as_raw_fd()))
}

#[cfg(target_vendor = "apple")]
fn opened_path(file: &impl AsFd) -> io::Result<PathBuf> {
	use std::os::unix::ffi::OsStringExt as _;

	let path = rustix::fs::getpath(file)?;
	Ok(PathBuf::from(std::ffi::OsString::from_vec(path.into_bytes())))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_vendor = "apple"))))]
fn opened_path(_file: &impl AsFd) -> io::Result<PathBuf> {
	Err(io::ErrorKind::Unsupported.into())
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
