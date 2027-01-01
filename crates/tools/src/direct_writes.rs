//! Files that a tool changes itself, and not through the document authority.
//!
//! Such a tool takes a [`DirectWrites`]. In a confined session that holds the
//! tool to what omp's exec sandbox may write; everywhere else it has no limit
//! and the tool writes with the user's own rights.

use std::{fmt, fs, io, path::Path};

use omp_tool::WriteScopeDenied;

/// What a writer did with one file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorityWrite {
	/// This writer is not the document authority. The caller uses its own disk
	/// path.
	Unsupported,
	/// The document authority committed the bytes.
	Committed,
}

/// The limit on what a tool changes by itself, asked at each change.
pub trait DirectWrites: fmt::Debug + Send + Sync {
	/// The limit that holds now, or `None` where a tool may write as the user.
	fn limit(&self) -> Option<&dyn LimitedWrites>;

	/// Reads the authority bytes and the revision they were read at.
	///
	/// `Ok(None)` means this writer is not an authority. The pair is
	/// `(bytes, revision)`. The revision is opaque to the caller.
	fn read_base(&self, path: &Path) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
		let _ = path;
		Ok(None)
	}

	/// Commits every file in one document transaction.
	///
	/// Each item is `(path, previous, next, revision)`. `previous` and
	/// `revision` are the preview pin. The default is
	/// [`AuthorityWrite::Unsupported`]. An authority writer must not fall back
	/// to its own disk write, and must not replace `revision` with the live
	/// head. A later conflict must not leave an earlier file committed.
	fn commit_files(&self, files: &[(&Path, &[u8], &[u8], &[u8])]) -> io::Result<AuthorityWrite> {
		let _ = files;
		Ok(AuthorityWrite::Unsupported)
	}
}

/// The writers of a confined session. None of them follows a link that a
/// command puts in the place of a directory.
pub trait LimitedWrites {
	/// Admits a change to the file `path` names.
	fn admit(&self, path: &Path) -> Result<(), WriteScopeDenied>;

	/// Replaces the file `path` names in one step and keeps its mode.
	fn replace(&self, path: &Path, content: &[u8]) -> io::Result<()>;

	/// Opens the file `path` names to add to its end, creating a missing one.
	fn append(&self, path: &Path) -> io::Result<fs::File>;
}

/// No limit, for a host without confined sessions.
#[derive(Clone, Copy, Debug)]
pub struct Unlimited;

impl DirectWrites for Unlimited {
	fn limit(&self) -> Option<&dyn LimitedWrites> {
		None
	}
}
