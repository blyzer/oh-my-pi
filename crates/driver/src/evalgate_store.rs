//! Host-owned storage for `/ratchet` flows (ADR 0061 D7, R1).
//!
//! A flow's plan, split, rounds, best round and approval digests live under the
//! owner's data directory, never in the project tree or the sandbox. The
//! directory is keyed by a digest of the canonical project path and by the flow
//! name, so one flow resolves to the same state in every session and two flows
//! never share one.

use std::{
	collections::BTreeMap,
	fs, io,
	path::{Component, Path, PathBuf},
};

use omp_core::{Hash32, dirs::DataDirError};
use omp_evalgate::{FileEntry, FlowState, PlanInput, files_digest, plan_digest};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Directory under the data root that holds every flow store.
pub const STORE_DIR_NAME: &str = "evalgate";
/// File inside a flow directory that holds its state and approvals.
pub const STATE_FILE_NAME: &str = "state.json";
/// Longest accepted flow name, in bytes.
pub const MAX_FLOW_NAME_LEN: usize = 64;

/// Failure to open, read or write a flow store.
#[derive(Debug, Error)]
pub enum StoreError {
	/// The flow name is not one portable path component.
	#[error(
		"flow name {name:?} must be 1 to 64 ASCII letters, digits, '-' or '_', starting with a \
		 letter or digit"
	)]
	InvalidFlowName { name: String },
	/// A configured path is absolute, empty, or climbs out of the project.
	#[error("configured path {rel:?} must be relative and stay inside the project")]
	PathOutsideProject { rel: String },
	/// The owner's data directory could not be resolved.
	#[error(transparent)]
	DataDir(#[from] DataDirError),
	/// The project root could not be canonicalized.
	#[error("project root {path:?} cannot be resolved")]
	Project {
		path:   PathBuf,
		#[source]
		source: io::Error,
	},
	/// A stored or configured file could not be read or written.
	#[error("I/O failed at {path:?}")]
	Io {
		path:   PathBuf,
		#[source]
		source: io::Error,
	},
	/// The stored state does not parse in this format.
	#[error("flow state at {path:?} is corrupt")]
	Corrupt {
		path:   PathBuf,
		#[source]
		source: serde_json::Error,
	},
	/// The state could not be encoded.
	#[error("flow state cannot be encoded")]
	Encode(#[source] serde_json::Error),
	/// The plan could not be encoded for its digest.
	#[error("plan cannot be encoded for its digest")]
	PlanEncoding(#[source] serde_json::Error),
	/// The atomic commit failed or was refused.
	#[error(transparent)]
	Commit(#[from] omp_cache::atomic::Error),
}

/// Approval stages the host asks about (ADR 0061 D10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
	/// The train and test case inputs.
	Inputs,
	/// The grader and harness files.
	Grader,
	/// The plan: goal, reps, stop rule, command, paths, split ids and prices.
	Plan,
}

/// One flow's stored state: its gate state and the digest each stage was
/// approved at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoredFlow {
	/// The gate's state. Only the gate changes it.
	#[serde(default)]
	pub state:     FlowState,
	/// Digest each stage was approved at. A current digest that differs makes
	/// the approval stale.
	#[serde(default)]
	pub approvals: BTreeMap<Stage, Hash32>,
}

impl StoredFlow {
	/// Records approval of `stage` at `digest`.
	pub fn approve(&mut self, stage: Stage, digest: Hash32) {
		self.approvals.insert(stage, digest);
	}

	/// Whether `stage` was approved at exactly `current`.
	#[must_use]
	pub fn approval_is_current(&self, stage: Stage, current: Hash32) -> bool {
		self.approvals.get(&stage) == Some(&current)
	}
}

/// Checks that `name` is one portable path component.
///
/// # Errors
///
/// Returns [`StoreError::InvalidFlowName`] unless `name` is 1 to 64 ASCII
/// letters, digits, `-` or `_`, starting with a letter or digit.
pub fn validate_flow_name(name: &str) -> Result<(), StoreError> {
	let starts = name
		.as_bytes()
		.first()
		.is_some_and(u8::is_ascii_alphanumeric);
	let body = name
		.bytes()
		.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
	if starts && body && name.len() <= MAX_FLOW_NAME_LEN {
		Ok(())
	} else {
		Err(StoreError::InvalidFlowName { name: name.to_owned() })
	}
}

/// Stable key for a project: SHA-256 of its canonical path bytes.
#[must_use]
pub fn project_key(canonical_root: &Path) -> Hash32 {
	Hash32::sum(canonical_root.as_os_str().as_encoded_bytes())
}

/// The directory that holds one flow under `data_root`.
///
/// `canonical_root` must already be canonical, so one project keys the same way
/// in every session.
///
/// # Errors
///
/// Returns [`StoreError::InvalidFlowName`] for an unsafe flow name.
pub fn flow_dir(
	data_root: &Path,
	canonical_root: &Path,
	flow: &str,
) -> Result<PathBuf, StoreError> {
	validate_flow_name(flow)?;
	Ok(data_root
		.join(STORE_DIR_NAME)
		.join(project_key(canonical_root).to_string())
		.join(flow))
}

/// The directory that holds one flow, under the owner's data directory.
///
/// # Errors
///
/// Fails when the flow name is unsafe, the project root cannot be
/// canonicalized, or the data directory cannot be resolved.
pub fn flow_dir_for_project(project_root: &Path, flow: &str) -> Result<PathBuf, StoreError> {
	validate_flow_name(flow)?;
	let canonical = fs::canonicalize(project_root)
		.map_err(|source| StoreError::Project { path: project_root.to_path_buf(), source })?;
	let data_root = omp_core::dirs::data_dir(None)?;
	flow_dir(&data_root, &canonical, flow)
}

/// Reads a flow's stored state. A flow with no state file is new and empty.
///
/// # Errors
///
/// Returns [`StoreError::Corrupt`] when the file does not parse, and
/// [`StoreError::Io`] when it cannot be read.
pub fn load(flow_dir: &Path) -> Result<StoredFlow, StoreError> {
	let path = flow_dir.join(STATE_FILE_NAME);
	match fs::read(&path) {
		Ok(bytes) => {
			serde_json::from_slice(&bytes).map_err(|source| StoreError::Corrupt { path, source })
		},
		Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(StoredFlow::default()),
		Err(source) => Err(StoreError::Io { path, source }),
	}
}

/// Writes a flow's state atomically, creating its directory first.
///
/// # Errors
///
/// Returns an error when the directory cannot be created, the state cannot be
/// encoded, or the commit fails.
pub fn save(flow_dir: &Path, stored: &StoredFlow) -> Result<(), StoreError> {
	fs::create_dir_all(flow_dir)
		.map_err(|source| StoreError::Io { path: flow_dir.to_path_buf(), source })?;
	let bytes = serde_json::to_vec_pretty(stored).map_err(StoreError::Encode)?;
	omp_cache::atomic::commit(&flow_dir.join(STATE_FILE_NAME), &bytes, || true)?;
	Ok(())
}

/// Rejects configured paths that are empty, absolute, or climb out of the
/// project.
fn ensure_relative(rel: &str) -> Result<(), StoreError> {
	let inside = Path::new(rel)
		.components()
		.all(|part| matches!(part, Component::Normal(_)));
	if inside && !rel.is_empty() {
		Ok(())
	} else {
		Err(StoreError::PathOutsideProject { rel: rel.to_owned() })
	}
}

/// Reads `rel` under `root`: a missing path, one file, or every file below a
/// directory. Symbolic links are not followed into directories.
fn collect(
	root: &Path,
	rel: &str,
	out: &mut Vec<(String, Option<Vec<u8>>)>,
) -> Result<(), StoreError> {
	let path = root.join(rel);
	let meta = match fs::symlink_metadata(&path) {
		Ok(meta) => meta,
		Err(source) if source.kind() == io::ErrorKind::NotFound => {
			out.push((rel.to_owned(), None));
			return Ok(());
		},
		Err(source) => return Err(StoreError::Io { path, source }),
	};
	if meta.is_dir() {
		let listing =
			fs::read_dir(&path).map_err(|source| StoreError::Io { path: path.clone(), source })?;
		for entry in listing {
			let entry = entry.map_err(|source| StoreError::Io { path: path.clone(), source })?;
			let child = format!("{rel}/{}", entry.file_name().to_string_lossy());
			collect(root, &child, out)?;
		}
	} else {
		let bytes = fs::read(&path).map_err(|source| StoreError::Io { path, source })?;
		out.push((rel.to_owned(), Some(bytes)));
	}
	Ok(())
}

/// Digest of an `inputs` or `grader` stage: the configured paths' bytes, read
/// now from `project_root`.
///
/// # Errors
///
/// Fails on an unsafe configured path or an unreadable file.
pub fn files_stage_digest(project_root: &Path, paths: &[String]) -> Result<Hash32, StoreError> {
	let mut owned = Vec::new();
	for rel in paths {
		ensure_relative(rel)?;
		collect(project_root, rel, &mut owned)?;
	}
	let entries: Vec<FileEntry<'_>> = owned
		.iter()
		.map(|(rel, bytes)| FileEntry { rel: rel.as_str(), bytes: bytes.as_deref() })
		.collect();
	Ok(files_digest(&entries))
}

/// Digest of the `plan` stage.
///
/// # Errors
///
/// Returns [`StoreError::PlanEncoding`] if the plan cannot be encoded.
pub fn plan_stage_digest(plan: PlanInput<'_>) -> Result<Hash32, StoreError> {
	plan_digest(plan).map_err(StoreError::PlanEncoding)
}

#[cfg(test)]
mod tests {
	use std::{fs, path::PathBuf};

	use tempfile::TempDir;

	use super::*;

	/// The canonical form of a fresh temporary directory.
	fn canonical(dir: &TempDir) -> PathBuf {
		fs::canonicalize(dir.path()).expect("canonical temp dir")
	}

	#[test]
	fn flow_dir_is_stable_across_sessions_for_one_project_and_flow() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		let first = flow_dir(data.path(), &root, "inbox-routing").expect("flow dir");
		let second = flow_dir(data.path(), &root, "inbox-routing").expect("flow dir");
		assert_eq!(first, second);
	}

	#[test]
	fn flow_dir_differs_across_flows_of_one_project() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		let inbox = flow_dir(data.path(), &root, "inbox").expect("flow dir");
		let routing = flow_dir(data.path(), &root, "routing").expect("flow dir");
		assert_ne!(inbox, routing);
		assert_eq!(inbox.parent(), routing.parent());
	}

	#[test]
	fn flow_dir_differs_across_projects() {
		let data = TempDir::new().expect("data dir");
		let repo_a = TempDir::new().expect("repo a");
		let repo_b = TempDir::new().expect("repo b");
		let a = flow_dir(data.path(), &canonical(&repo_a), "inbox").expect("flow dir");
		let b = flow_dir(data.path(), &canonical(&repo_b), "inbox").expect("flow dir");
		assert_ne!(a, b);
	}

	#[test]
	fn flow_dir_sits_under_the_data_root_not_the_project() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		let dir = flow_dir(data.path(), &root, "inbox").expect("flow dir");
		assert!(dir.starts_with(data.path().join(STORE_DIR_NAME)));
		assert!(!dir.starts_with(&root));
	}

	#[test]
	fn unsafe_flow_names_are_refused() {
		let long = "a".repeat(MAX_FLOW_NAME_LEN + 1);
		for name in ["", "../escape", "a/b", ".hidden", "with space", long.as_str()] {
			assert!(validate_flow_name(name).is_err(), "{name:?} should be refused");
		}
		assert!(validate_flow_name("inbox-routing_2").is_ok());
	}

	#[test]
	fn approval_digest_changes_when_approved_content_changes() {
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		fs::create_dir_all(root.join("cases")).expect("cases dir");
		fs::write(root.join("cases/a.jsonl"), br#"{"id":1}"#).expect("write case");
		let paths = vec!["cases".to_owned()];

		let approved = files_stage_digest(&root, &paths).expect("digest");
		let mut stored = StoredFlow::default();
		stored.approve(Stage::Inputs, approved);
		assert!(stored.approval_is_current(Stage::Inputs, approved));

		fs::write(root.join("cases/a.jsonl"), br#"{"id":2}"#).expect("edit case");
		let after = files_stage_digest(&root, &paths).expect("digest");
		assert_ne!(approved, after);
		assert!(!stored.approval_is_current(Stage::Inputs, after));
	}

	#[test]
	fn state_round_trips_and_a_new_flow_is_empty() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		assert_eq!(load(&dir).expect("load new flow"), StoredFlow::default());

		let mut stored = StoredFlow::default();
		stored.approve(Stage::Plan, Hash32::sum(b"plan"));
		save(&dir, &stored).expect("save");
		assert_eq!(load(&dir).expect("load saved flow"), stored);
	}

	#[test]
	fn corrupt_state_is_refused() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		fs::create_dir_all(&dir).expect("flow dir");
		fs::write(dir.join(STATE_FILE_NAME), b"{not json").expect("write corrupt state");
		assert!(matches!(load(&dir), Err(StoreError::Corrupt { .. })));
	}

	#[test]
	fn configured_paths_must_stay_inside_the_project() {
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		for rel in ["/etc/passwd", "../outside", "", "./cases"] {
			let paths = vec![rel.to_owned()];
			assert!(files_stage_digest(&root, &paths).is_err(), "{rel:?} should be refused");
		}
	}
}
