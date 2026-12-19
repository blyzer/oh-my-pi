//! Host-owned storage for `/ratchet` flows (ADR 0061 D7, R1).
//!
//! A flow's plan, split, rounds, best round, approval digests and round
//! snapshots live under the owner's data directory, never in the project tree
//! or the sandbox. The directory is keyed by a digest of the canonical project
//! path and by the flow name, so one flow resolves to the same state in every
//! session and two flows never share one.

use std::{
	collections::BTreeMap,
	fs, io,
	path::{Component, Path, PathBuf},
};

use omp_core::{Hash32, dirs::DataDirError};
use omp_evalgate::{FileEntry, FlowState, PlanInput, Variant, files_digest, plan_digest};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Directory under the data root that holds every flow store.
pub const STORE_DIR_NAME: &str = omp_envd::exec_settings::EVALGATE_STORE_DIR;
/// File inside a flow directory that holds its state, approvals and digests.
pub const STATE_FILE_NAME: &str = "state.json";
/// Directory inside a flow directory that holds the round snapshots.
pub const ROUNDS_DIR_NAME: &str = "rounds";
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
	InvalidFlowName {
		/// Flow name that failed validation.
		name: String,
	},
	/// A configured path is absolute, empty, or climbs out of the project.
	#[error("configured path {rel:?} must be relative and stay inside the project")]
	PathOutsideProject {
		/// Configured path that failed validation.
		rel: String,
	},
	/// The owner's data directory could not be resolved.
	#[error(transparent)]
	DataDir(#[from] DataDirError),
	/// The project root could not be canonicalized.
	#[error("project root {path:?} cannot be resolved")]
	Project {
		/// Project root that could not be resolved.
		path:   PathBuf,
		/// Underlying canonicalization error.
		#[source]
		source: io::Error,
	},
	/// A stored or configured file could not be read or written.
	#[error("I/O failed at {path:?}")]
	Io {
		/// File or directory involved in the failed operation.
		path:   PathBuf,
		/// Underlying filesystem error.
		#[source]
		source: io::Error,
	},
	/// The stored state does not parse in this format.
	#[error("flow state at {path:?} is corrupt")]
	Corrupt {
		/// State file that could not be decoded.
		path:   PathBuf,
		/// Underlying JSON decoding error.
		#[source]
		source: serde_json::Error,
	},
	/// The state on disk moved on since this copy was loaded, so this save would
	/// overwrite another save.
	#[error(
		"flow state at {path:?} changed on disk (loaded revision {expected}, found {found}); reopen \
		 the flow"
	)]
	Stale {
		/// State file whose revision changed.
		path:     PathBuf,
		/// Revision observed when the flow was loaded.
		expected: u64,
		/// Revision currently stored on disk.
		found:    u64,
	},
	/// The state could not be encoded.
	#[error("flow state cannot be encoded")]
	Encode(#[source] serde_json::Error),
	/// The plan could not be encoded for its digest.
	#[error("plan cannot be encoded for its digest")]
	PlanEncoding(#[source] serde_json::Error),
	/// The round has no recorded snapshot to load.
	#[error("round {variant} has no recorded snapshot")]
	RoundNotRecorded {
		/// Variant whose result snapshot is missing.
		variant: String,
	},
	/// A round snapshot no longer matches the digest recorded for it.
	#[error("round snapshot at {path:?} no longer matches its recorded digest")]
	SnapshotTampered {
		/// Snapshot whose contents do not match the recorded digest.
		path: PathBuf,
	},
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

/// One flow's stored state: its gate state, the digest each stage was approved
/// at, and the digest of each gated round's result snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoredFlow {
	/// The gate's state. Only the gate changes it.
	#[serde(default)]
	pub state:      FlowState,
	/// Digest each stage was approved at. A current digest that differs makes
	/// the approval stale.
	#[serde(default)]
	pub approvals:  BTreeMap<Stage, Hash32>,
	/// Digest of the result rows each round was judged on, keyed by variant
	/// name.
	#[serde(default)]
	pub round_rows: BTreeMap<String, Hash32>,
	/// Host-owned configuration (ADR 0061 R2); absent in older state files.
	#[serde(default)]
	pub config:     FlowConfig,
	/// Saves this state has made; a save applies only to the revision it loaded
	/// (L5).
	#[serde(default)]
	pub revision:   u64,
}

/// A price the operator set for one model, in USD per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredPrice {
	/// Input-token price in USD per million tokens.
	pub input:  f64,
	/// Output-token price in USD per million tokens.
	pub output: f64,
}

/// Host-owned configuration of one flow, set by init and plan (ADR 0061 R2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowConfig {
	/// Case and training-input paths, relative to the project root.
	#[serde(default)]
	pub cases:      Vec<String>,
	/// Harness and grader paths, relative to the project root.
	#[serde(default)]
	pub harness:    Vec<String>,
	/// Paths changed by the experiment, relative to the project root.
	#[serde(default)]
	pub change:     Vec<String>,
	/// Paths the experiment must not modify, relative to the project root.
	#[serde(default)]
	pub off_limits: Vec<String>,
	/// Command template used to run a variant.
	#[serde(default)]
	pub command:    Option<String>,
	/// Operator-set prices keyed by model identifier.
	#[serde(default)]
	pub prices:     BTreeMap<String, StoredPrice>,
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

	/// Whether changed case inputs can no longer join this flow. Once the
	/// baseline is gated the split and the cases are frozen, so an input whose
	/// approval no longer matches needs a new flow.
	#[must_use]
	pub fn changed_inputs_need_new_flow(&self, current: Hash32) -> bool {
		self.state.baseline_gated() && !self.approval_is_current(Stage::Inputs, current)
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
pub fn save(flow_dir: &Path, stored: &mut StoredFlow) -> Result<(), StoreError> {
	fs::create_dir_all(flow_dir)
		.map_err(|source| StoreError::Io { path: flow_dir.to_path_buf(), source })?;
	let path = flow_dir.join(STATE_FILE_NAME);
	// The check and the commit run under one lock, so two saves in this process
	// cannot both pass the check for the same revision.
	let _guard = SAVE_LOCK.lock();
	let found = load(flow_dir)?.revision;
	if found != stored.revision {
		return Err(StoreError::Stale { path, expected: stored.revision, found });
	}
	stored.revision += 1;
	let committed = match serde_json::to_vec_pretty(stored) {
		Ok(bytes) => omp_cache::atomic::commit(&path, &bytes, || true).map_err(StoreError::from),
		Err(source) => Err(StoreError::Encode(source)),
	};
	if committed.is_err() {
		stored.revision -= 1;
	}
	committed
}

/// Serializes every save in this process (see [`save`]).
static SAVE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Snapshots the result rows a round was judged on and records their digest,
/// then saves the state. The snapshot is the store's own copy: later edits to
/// the workspace results file do not reach it.
///
/// # Errors
///
/// Fails when the snapshot or the state cannot be written.
pub fn snapshot_round(
	flow_dir: &Path,
	stored: &mut StoredFlow,
	variant: Variant,
	rows: &[u8],
) -> Result<Hash32, StoreError> {
	let rounds = flow_dir.join(ROUNDS_DIR_NAME);
	fs::create_dir_all(&rounds).map_err(|source| StoreError::Io { path: rounds.clone(), source })?;
	omp_cache::atomic::commit(&rounds.join(format!("{variant}.jsonl")), rows, || true)?;
	let digest = Hash32::sum(rows);
	stored.round_rows.insert(variant.to_string(), digest);
	save(flow_dir, stored)?;
	Ok(digest)
}

/// Loads the snapshot a round was judged on, refusing one that no longer
/// matches the digest recorded for it.
///
/// # Errors
///
/// Returns [`StoreError::RoundNotRecorded`] when the round has no recorded
/// digest, [`StoreError::SnapshotTampered`] when the snapshot differs from it,
/// and [`StoreError::Io`] when the snapshot cannot be read.
pub fn load_round_snapshot(
	flow_dir: &Path,
	stored: &StoredFlow,
	variant: Variant,
) -> Result<Vec<u8>, StoreError> {
	let name = variant.to_string();
	let Some(recorded) = stored.round_rows.get(&name).copied() else {
		return Err(StoreError::RoundNotRecorded { variant: name });
	};
	let path = flow_dir
		.join(ROUNDS_DIR_NAME)
		.join(format!("{variant}.jsonl"));
	let bytes = fs::read(&path).map_err(|source| StoreError::Io { path: path.clone(), source })?;
	if Hash32::sum(&bytes) == recorded {
		Ok(bytes)
	} else {
		Err(StoreError::SnapshotTampered { path })
	}
}

/// Rejects configured paths that are empty, absolute, or climb out of the
/// project.
pub(crate) fn ensure_relative(rel: &str) -> Result<(), StoreError> {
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

/// One configured file as the host read it, for the approval preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileListing {
	/// POSIX path relative to the project root.
	pub rel:        String,
	/// Byte length, or `None` when the configured path does not exist.
	pub size:       Option<u64>,
	/// The first 12 hex digits of the file's SHA-256, or `None` when missing.
	pub short_hash: Option<String>,
}

/// The digest of a file stage and the files it covers, from one read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageFiles {
	/// The digest an approval binds.
	pub digest:  Hash32,
	/// Every file the digest saw, sorted by path.
	pub listing: Vec<FileListing>,
}

/// Reads the configured paths of an `inputs` or `grader` stage once: the digest
/// the approval binds and the listing the preview shows come from the same
/// bytes.
///
/// # Errors
///
/// Fails on an unsafe configured path or an unreadable file.
pub fn files_stage_read(project_root: &Path, paths: &[String]) -> Result<StageFiles, StoreError> {
	let mut owned = Vec::new();
	for rel in paths {
		ensure_relative(rel)?;
		collect(project_root, rel, &mut owned)?;
	}
	let entries: Vec<FileEntry<'_>> = owned
		.iter()
		.map(|(rel, bytes)| FileEntry { rel: rel.as_str(), bytes: bytes.as_deref() })
		.collect();
	let digest = files_digest(&entries);
	let mut listing: Vec<FileListing> = owned
		.iter()
		.map(|(rel, bytes)| FileListing {
			rel:        rel.clone(),
			size:       bytes
				.as_ref()
				.map(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
			short_hash: bytes
				.as_deref()
				.map(|bytes| Hash32::sum(bytes).to_string()[..12].to_owned()),
		})
		.collect();
	listing.sort_by(|left, right| left.rel.cmp(&right.rel));
	Ok(StageFiles { digest, listing })
}

/// Digest of an `inputs` or `grader` stage: the configured paths' bytes, read
/// now from `project_root`.
///
/// # Errors
///
/// Fails on an unsafe configured path or an unreadable file.
pub fn files_stage_digest(project_root: &Path, paths: &[String]) -> Result<Hash32, StoreError> {
	Ok(files_stage_read(project_root, paths)?.digest)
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
	use std::{collections::BTreeMap, fs, path::PathBuf};

	use omp_core::Str;
	use omp_evalgate::{
		DEFAULT_TEST_FRACTION, Decision, Goal, PriceOverride, Row, SplitError, Stop, VariantData,
	};
	use serde_json::json;
	use tempfile::TempDir;

	use super::*;

	/// The canonical form of a fresh temporary directory.
	fn canonical(dir: &TempDir) -> PathBuf {
		fs::canonicalize(dir.path()).expect("canonical temp dir")
	}

	/// Ten cases, alternating between two tags.
	fn case_list() -> Vec<(String, &'static str)> {
		(0..10)
			.map(|n| (format!("case-{n}"), if n % 2 == 0 { "easy" } else { "hard" }))
			.collect()
	}

	/// A flow whose baseline is gated, so its split is frozen.
	fn gated_flow() -> FlowState {
		let mut state = FlowState::new();
		state
			.set_goal(Goal::new(Str::new("score"), None, Vec::new(), BTreeMap::new()).expect("goal"));
		state.set_reps(2).expect("reps");
		let cases = case_list();
		state
			.split_cases(cases.iter().map(|(id, tag)| (id.as_str(), *tag)), DEFAULT_TEST_FRACTION, 7)
			.expect("split");
		let mut rows = Vec::new();
		for id in state.train_ids().iter().chain(state.test_ids()) {
			for rep in 0_u32..2 {
				let value = json!({ "prompt_id": id.as_str(), "rep": rep, "grade": { "score": 0.5 } });
				rows.push(Row::parse(&value, None).expect("row"));
			}
		}
		let data = VariantData { rows, errors: Vec::new(), traces: Vec::new() };
		let outcome = state
			.gate(Variant::BASELINE, "baseline", &data, None)
			.expect("baseline gates");
		assert_eq!(outcome.round.decision, Decision::Baseline);
		state
	}

	/// The plan digest for a fixed plan that differs only in `command`.
	fn plan_digest_with(command: &str) -> Hash32 {
		let goal = Goal::new(Str::new("score"), None, Vec::new(), BTreeMap::new()).expect("goal");
		let change: Vec<String> = vec!["prompts/system.md".to_owned()];
		let off_limits: Vec<String> = Vec::new();
		let train: Vec<String> = vec!["case-0".to_owned()];
		let test: Vec<String> = vec!["case-1".to_owned()];
		let prices: BTreeMap<String, PriceOverride> = BTreeMap::new();
		plan_stage_digest(PlanInput {
			goal: &goal,
			reps: 2,
			stop: Stop::default(),
			command,
			change: &change,
			off_limits: &off_limits,
			train_ids: &train,
			test_ids: &test,
			prices: &prices,
		})
		.expect("plan digest")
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
	fn state_is_not_under_the_workspace() {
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
	fn edit_to_cases_makes_inputs_approval_stale() {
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
	fn edit_to_harness_makes_grader_approval_stale() {
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		fs::create_dir_all(root.join("harness")).expect("harness dir");
		fs::write(root.join("harness/grade.ts"), b"score = 1").expect("write grader");
		let paths = vec!["harness".to_owned()];

		let approved = files_stage_digest(&root, &paths).expect("digest");
		let mut stored = StoredFlow::default();
		stored.approve(Stage::Grader, approved);

		fs::write(root.join("harness/grade.ts"), b"score = 0").expect("edit grader");
		let after = files_stage_digest(&root, &paths).expect("digest");
		assert!(!stored.approval_is_current(Stage::Grader, after));
	}

	#[test]
	fn plan_change_makes_plan_approval_stale() {
		let mut stored = StoredFlow::default();
		stored.approve(Stage::Plan, plan_digest_with("bun eval/run.ts"));
		assert!(stored.approval_is_current(Stage::Plan, plan_digest_with("bun eval/run.ts")));
		assert!(!stored.approval_is_current(Stage::Plan, plan_digest_with("bun eval/run.ts --fast")));
	}

	#[test]
	fn missing_path_hashes_differently_from_empty_file() {
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		let paths = vec!["cases.jsonl".to_owned()];
		let missing = files_stage_digest(&root, &paths).expect("digest");
		fs::write(root.join("cases.jsonl"), b"").expect("empty file");
		let empty = files_stage_digest(&root, &paths).expect("digest");
		assert_ne!(missing, empty);
	}

	#[test]
	fn digest_ignores_file_order_on_disk() {
		let first = TempDir::new().expect("first repo");
		let second = TempDir::new().expect("second repo");
		fs::create_dir_all(first.path().join("cases")).expect("cases dir");
		fs::write(first.path().join("cases/a.jsonl"), b"a").expect("write a");
		fs::write(first.path().join("cases/b.jsonl"), b"b").expect("write b");
		fs::create_dir_all(second.path().join("cases")).expect("cases dir");
		fs::write(second.path().join("cases/b.jsonl"), b"b").expect("write b");
		fs::write(second.path().join("cases/a.jsonl"), b"a").expect("write a");
		let paths = vec!["cases".to_owned()];
		assert_eq!(
			files_stage_digest(&canonical(&first), &paths).expect("digest"),
			files_stage_digest(&canonical(&second), &paths).expect("digest"),
		);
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

	#[test]
	fn state_round_trips_and_a_new_flow_is_empty() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		assert_eq!(load(&dir).expect("load new flow"), StoredFlow::default());

		let mut stored = StoredFlow::default();
		stored.approve(Stage::Plan, Hash32::sum(b"plan"));
		save(&dir, &mut stored).expect("save");
		assert_eq!(load(&dir).expect("load saved flow"), stored);
	}

	#[test]
	fn a_stale_copy_cannot_overwrite_a_newer_save() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		let mut first = load(&dir).expect("load");
		let mut second = load(&dir).expect("load");
		first.approve(Stage::Plan, Hash32::sum(b"first"));
		save(&dir, &mut first).expect("first save");
		second.approve(Stage::Plan, Hash32::sum(b"second"));
		assert!(matches!(save(&dir, &mut second), Err(StoreError::Stale { .. })));
		assert_eq!(load(&dir).expect("reload").approvals, first.approvals);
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
	fn split_cannot_change_after_baseline() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		save(&dir, &mut StoredFlow { state: gated_flow(), ..StoredFlow::default() }).expect("save");

		let mut state = load(&dir).expect("reload").state;
		assert!(state.baseline_gated());
		let cases = case_list();
		let refused = state.split_cases(
			cases.iter().map(|(id, tag)| (id.as_str(), *tag)),
			DEFAULT_TEST_FRACTION,
			99,
		);
		assert!(matches!(refused, Err(SplitError::Frozen)));
	}

	#[test]
	fn changing_cases_after_baseline_needs_a_new_flow() {
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		fs::create_dir_all(root.join("cases")).expect("cases dir");
		fs::write(root.join("cases/a.jsonl"), br#"{"id":1}"#).expect("write case");
		let paths = vec!["cases".to_owned()];

		let approved = files_stage_digest(&root, &paths).expect("digest");
		let mut stored = StoredFlow { state: gated_flow(), ..StoredFlow::default() };
		stored.approve(Stage::Inputs, approved);
		assert!(!stored.changed_inputs_need_new_flow(approved));

		fs::write(root.join("cases/a.jsonl"), br#"{"id":2}"#).expect("edit case");
		let after = files_stage_digest(&root, &paths).expect("digest");
		assert!(stored.changed_inputs_need_new_flow(after));

		let plain = StoredFlow::default();
		assert!(!plain.changed_inputs_need_new_flow(after));
	}

	#[test]
	fn recorded_round_ignores_later_edits_to_results_files() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let root = canonical(&repo);
		let dir = flow_dir(data.path(), &root, "inbox").expect("flow dir");
		fs::create_dir_all(root.join("runs")).expect("runs dir");
		fs::write(root.join("runs/results.jsonl"), br#"{"score":1}"#).expect("write results");
		let rows = fs::read(root.join("runs/results.jsonl")).expect("read results");

		let mut stored = StoredFlow::default();
		snapshot_round(&dir, &mut stored, Variant::BASELINE, &rows).expect("snapshot");

		fs::write(root.join("runs/results.jsonl"), br#"{"score":0}"#).expect("later edit");
		let reloaded = load(&dir).expect("reload");
		assert_eq!(
			load_round_snapshot(&dir, &reloaded, Variant::BASELINE).expect("load snapshot"),
			rows,
		);
	}

	#[test]
	fn round_snapshot_that_no_longer_matches_is_refused() {
		let data = TempDir::new().expect("data dir");
		let repo = TempDir::new().expect("repo dir");
		let dir = flow_dir(data.path(), &canonical(&repo), "inbox").expect("flow dir");
		let mut stored = StoredFlow::default();
		snapshot_round(&dir, &mut stored, Variant::BASELINE, br#"{"score":1}"#).expect("snapshot");

		fs::write(dir.join(ROUNDS_DIR_NAME).join("baseline.jsonl"), br#"{"score":9}"#)
			.expect("tamper");
		assert!(matches!(
			load_round_snapshot(&dir, &stored, Variant::BASELINE),
			Err(StoreError::SnapshotTampered { .. })
		));
		assert!(matches!(
			load_round_snapshot(&dir, &stored, "v1".parse().expect("variant")),
			Err(StoreError::RoundNotRecorded { .. })
		));
	}
}
