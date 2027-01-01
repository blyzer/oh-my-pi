//! Keeps the file tools of an agent out of the directory of the ADW runs.
//!
//! That directory holds the evidence stores, the retention records and the run
//! journals (ADR 0053 D6-G13 item 11). The exec sandbox denies it to commands
//! ([`crate::exec_settings`]); the read, search and edit tools open files in
//! this process, where the sandbox does not apply, so they ask here. The host
//! itself does not: `adw://` still shows a run.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::{
	exec_settings::{canonical_protected_location, is_runs_dir, protected_spelling},
	path_deny::{lies_within, on_disk},
};

/// A file tool asked for something in the directory of the ADW runs.
#[derive(Debug, Error)]
#[error("refused: {} lies with the records of the ADW runs, which only omp itself reads", path.display())]
pub struct ReadRefused {
	path: PathBuf,
}

/// The directories of ADW runs that no file tool reads.
#[derive(Clone, Debug, Default)]
pub struct ReadGuard {
	closed: Vec<PathBuf>,
}

impl ReadGuard {
	/// The guard for the run directories among the `protected` locations.
	pub fn new(protected: &[PathBuf]) -> Self {
		let closed = protected
			.iter()
			.filter(|path| is_runs_dir(path))
			.map(|path| on_disk(&protected_spelling(path.clone())).into_owned())
			.collect();
		Self { closed }
	}

	/// Refuses `path` when, links followed, it is or lies in a closed directory,
	/// whether or not it exists.
	///
	/// A path that cannot be resolved passes: opening it fails as well.
	pub fn admit(&self, path: &Path) -> Result<(), ReadRefused> {
		if self.closed.is_empty() {
			return Ok(());
		}
		match canonical_protected_location(path) {
			Ok(canonical) if self.holds(&canonical) => Err(ReadRefused { path: path.to_path_buf() }),
			_ => Ok(()),
		}
	}

	/// The guard for a walk from the canonical `root`: it is empty, and asks
	/// the file system nothing, when no closed directory lies below.
	pub fn below(&self, root: &Path) -> Self {
		let root = on_disk(root);
		let closed = self
			.closed
			.iter()
			.filter(|closed| lies_within(closed, &root))
			.cloned()
			.collect();
		Self { closed }
	}

	/// Whether the canonical `path` is or lies in a closed directory.
	pub fn holds(&self, path: &Path) -> bool {
		if self.closed.is_empty() {
			return false;
		}
		let path = on_disk(path);
		self.closed.iter().any(|closed| lies_within(&path, closed))
	}
}

#[cfg(all(test, unix))]
mod tests;
