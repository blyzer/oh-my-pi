//! Read-only `adw://` resolver over recorded ADW workflow run journals.
//!
//! Runs are written by `omp adw run` to `<data dir>/adw/runs/<run-id>.oms`
//! (ADR 0051). This resolver only reads them, through the lock-free
//! [`RunLog::read`], so it can inspect a run that is still executing.

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
};

use omp_core::{CowBytes, Str, dirs::DataDirError};
use omp_journal::{
	cleanup,
	diagnostic::{self, EvidenceView, name},
	failure::legacy_reason,
	retention::RetentionRecord,
	runlog::{
		PhaseDispatch, PhaseSettle, PhaseUncertain, RunHalt, RunLog, RunLogError, RunRecord,
		RunStart, SettleStatus,
	},
};
use omp_tools::read::{
	Fault,
	resolver::{
		LineOffsetCache, Resolve, ResourceCompletion, ResourceEntry, ResourceList, fuzzy_score,
	},
	selector::ParsedSelector,
};

/// File extension of a run journal.
pub const RUN_EXTENSION: &str = "oms";
/// Description attached to every run completion.
const RUN_DESCRIPTION: &str = "recorded ADW workflow run";

/// Why an `adw://` resource could not be served.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AdwError {
	/// The data directory holding `adw/runs` could not be resolved.
	#[error("the ADW data directory is unavailable")]
	DataDir {
		/// The data-directory resolution failure.
		#[source]
		source: DataDirError,
	},
	/// A run id was empty, escaped the runs directory, or held odd characters.
	#[error(transparent)]
	InvalidRunId(#[from] InvalidRunId),
	/// No journal exists for the run id.
	#[error("unknown ADW run: adw://{id}. Read adw://runs to list recorded runs.")]
	UnknownRun {
		/// The run id that has no journal.
		id: String,
	},
	/// The runs directory could not be listed.
	#[error("could not list ADW runs in {}", path.display())]
	Io {
		/// Directory that failed.
		path:   PathBuf,
		/// The OS failure.
		#[source]
		source: std::io::Error,
	},
	/// A run journal could not be read.
	#[error("ADW run {id} is unreadable")]
	Log {
		/// Run id.
		id:     String,
		/// The journal failure.
		#[source]
		source: RunLogError,
	},
}

impl From<AdwError> for Fault {
	fn from(error: AdwError) -> Self {
		let message = Str::new(render_chain(&error));
		match error {
			AdwError::InvalidRunId(_) => Self::Invalid { message },
			_ => Self::Source { message },
		}
	}
}

/// Renders an error and its source chain on one line. This is the single
/// model-facing render point for `adw://` failures.
fn render_chain(error: &(dyn std::error::Error + 'static)) -> String {
	let mut text = String::new();
	let _ = write!(text, "{error}");
	let mut source = error.source();
	while let Some(cause) = source {
		let _ = write!(text, ": {cause}");
		source = cause.source();
	}
	one_line(&text)
}

/// Read-only resolver for recorded ADW workflow runs.
#[derive(Debug)]
pub(crate) struct AdwResolver {
	/// `<data dir>/adw/runs`, or why it could not be resolved.
	runs: Result<PathBuf, DataDirError>,
}

impl AdwResolver {
	/// Resolver over an explicit runs directory.
	#[cfg(test)]
	pub(crate) fn new(runs_dir: PathBuf) -> Self {
		Self { runs: Ok(runs_dir) }
	}

	/// Resolver over `<data dir>/adw/runs`, the directory `omp adw run`
	/// writes to. A data directory that cannot be resolved is reported by
	/// every read as a typed fault instead of failing registration.
	pub(crate) fn from_data_dir() -> Self {
		Self { runs: omp_core::dirs::data_dir(None).map(|dir| runs_dir(&dir)) }
	}

	fn runs_dir(&self) -> Result<&Path, AdwError> {
		self
			.runs
			.as_deref()
			.map_err(|source| AdwError::DataDir { source: source.clone() })
	}

	/// Run ids with a journal on disk, newest first (ids are ULIDs).
	fn run_files(&self) -> Result<Vec<(String, PathBuf)>, AdwError> {
		let dir = self.runs_dir()?;
		scan_runs(dir).map_err(|source| AdwError::Io { path: dir.to_path_buf(), source })
	}

	fn load(&self, id: &str) -> Result<Vec<RunRecord>, AdwError> {
		validate_run_id(id)?;
		let path = self.runs_dir()?.join(format!("{id}.{RUN_EXTENSION}"));
		if !path.is_file() {
			return Err(AdwError::UnknownRun { id: id.to_owned() });
		}
		read_records(&path).map_err(|source| AdwError::Log { id: id.to_owned(), source })
	}

	fn render_runs(&self) -> Result<String, AdwError> {
		let dir = self.runs_dir()?;
		let mut rows = Vec::new();
		let mut skipped = Vec::new();
		for (id, path) in self.run_files()? {
			match read_records(&path) {
				Ok(records) => {
					if let Some(start) = start_of(&records) {
						rows.push((
							start.created.to_string(),
							id,
							start.workflow.to_string(),
							outcome(&records),
						));
					}
				},
				Err(source) => skipped.push((id, source)),
			}
		}
		rows.sort_unstable_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
		let mut out = String::from("# ADW runs\n\n");
		let _ = writeln!(
			out,
			"Recorded under {}, newest first. Read adw://<run-id> for phases.\n",
			dir.display()
		);
		if rows.is_empty() {
			out.push_str("No ADW runs recorded.\n");
		}
		for (started, id, workflow, outcome) in &rows {
			let _ = write!(out, "- adw://{id} | workflow: {workflow}");
			if !started.is_empty() {
				let _ = write!(out, " | started: {started}");
			}
			let _ = writeln!(out, " | outcome: {outcome}");
		}
		if !skipped.is_empty() {
			let _ = writeln!(out, "\nSkipped {} unreadable run log(s):", skipped.len());
			for (id, source) in skipped {
				let _ = writeln!(out, "- adw://{id}: {}", render_chain(&source));
			}
		}
		Ok(out)
	}

	fn render_run(&self, id: &str) -> Result<String, AdwError> {
		let records = self.load(id)?;
		let start = start_of(&records).ok_or_else(|| AdwError::Log {
			id:     id.to_owned(),
			source: RunLogError::MissingStart,
		})?;
		let mut out = format!("# ADW run {id}\n\n");
		let _ = writeln!(out, "- Workflow: {}", start.workflow);
		let _ = writeln!(out, "- Project: {}", start.workspace_root);
		if let Some(head) = &start.workspace_head {
			let _ = writeln!(out, "- Project head: {head}");
		}
		if !start.created.is_empty() {
			let _ = writeln!(out, "- Started: {}", start.created);
		}
		let _ = writeln!(
			out,
			"- Exec policy: {}{}",
			start.exec_policy,
			if start.exec_fallback_local {
				" (local fallback allowed)"
			} else {
				""
			}
		);
		let _ = writeln!(out, "- Workspace trusted: {}", yes_no(start.workspace_trusted));
		for held in &start.capabilities {
			let write = held.write.iter().map(|path| format!("write {path}"));
			let network = held
				.network
				.iter()
				.map(|endpoint| format!("network {endpoint}"));
			let git = held.git.iter().map(|path| format!("commit in {path}"));
			let cache = held.cache.iter().map(|tool| format!("cache {tool}"));
			let granted = write
				.chain(network)
				.chain(git)
				.chain(cache)
				.collect::<Vec<_>>()
				.join(", ");
			let _ = writeln!(out, "- Granted to phase {}: {}", held.phase, one_line(&granted));
		}
		let _ = writeln!(
			out,
			"- Model: {}{}",
			start.model,
			if start.model_explicit {
				" (explicit)"
			} else {
				""
			}
		);
		let _ = writeln!(out, "- Max attempts per phase: {}", start.max_attempts);
		let _ = writeln!(out, "- Outcome: {}", outcome(&records));
		let phases = phases_of(&records);
		let _ = writeln!(out, "- Isolation: {}", isolation(&phases));
		out.push_str("\n## Phases\n");
		if phases.is_empty() {
			out.push_str("\nNo phase has been dispatched.\n");
		}
		for phase in &phases {
			let _ = writeln!(out, "\n### {}", phase.name);
			for attempt in &phase.attempts {
				let _ = writeln!(out, "{}", attempt_line(attempt));
			}
		}
		let failures = diagnostic::failures(&records, &evidence_view(self.runs_dir()?, id));
		if !failures.is_empty() {
			out.push_str("\n## Failures\n\n");
			for line in failures {
				let _ = writeln!(out, "{line}");
			}
		}
		out.push_str("\n## Result\n\n");
		let _ = writeln!(out, "{}", result_line(&records));
		Ok(out)
	}
}

/// `<data dir>/adw/runs`, the directory `omp adw run` records run journals in.
#[must_use]
pub fn runs_dir(data_dir: &Path) -> PathBuf {
	data_dir.join("adw").join("runs")
}

/// What a reader is told about the evidence of the run `id`.
#[must_use]
pub fn evidence_view(runs_dir: &Path, id: &str) -> EvidenceView {
	let standing = id
		.parse::<omp_core::Ulid>()
		.ok()
		.and_then(|run| RetentionRecord::read(runs_dir, run).ok())
		.and_then(|record| cleanup::standing(runs_dir, &record).ok());
	let now = jiff::Timestamp::now().as_millisecond();
	let limit = standing.and_then(|standing| i64::try_from(standing.limit_ms).ok());
	EvidenceView {
		run:     Str::new(id),
		limit:   limit
			.and_then(|limit| jiff::Timestamp::from_millisecond(limit).ok())
			.map(|limit| Str::from(limit.to_string())),
		expired: limit.is_some_and(|limit| now >= limit),
	}
}

/// The reason of a halt in words of omp.
fn halt_reason(halt: &RunHalt) -> &str {
	if legacy_reason(&halt.reason, halt.cause) {
		"an older omp recorded the reason as text"
	} else {
		halt.reason.as_str()
	}
}

/// A run id that was empty, escaped the runs directory, or held odd characters.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
	"invalid ADW run id '{id}': ids may contain only ASCII letters, digits, '-', '_' and '.', and \
	 cannot contain path separators or '..'"
)]
pub struct InvalidRunId {
	/// The rejected run id.
	pub id: String,
}

/// Rejects ids that could leave the runs directory or name no ULID-like file.
///
/// # Errors
///
/// [`InvalidRunId`] when `id` is empty, starts with `.`, contains `..`, or
/// holds a character other than an ASCII letter, digit, `-`, `_` or `.`.
pub fn validate_run_id(id: &str) -> Result<&str, InvalidRunId> {
	let valid = !id.is_empty()
		&& !id.starts_with('.')
		&& !id.contains("..")
		&& id
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
	if valid {
		Ok(id)
	} else {
		Err(InvalidRunId { id: id.to_owned() })
	}
}

/// Ids of the runs with a journal under `runs_dir`, newest first (ids are
/// ULIDs). A directory that does not exist holds no runs.
///
/// # Errors
///
/// The directory exists but cannot be read.
pub fn recorded_run_ids(runs_dir: &Path) -> Result<Vec<String>, std::io::Error> {
	Ok(scan_runs(runs_dir)?.into_iter().map(|(id, _)| id).collect())
}

/// Journals under `dir` whose file stem is a valid run id, newest first.
fn scan_runs(dir: &Path) -> Result<Vec<(String, PathBuf)>, std::io::Error> {
	let entries = match std::fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
		Err(error) => return Err(error),
	};
	let mut runs = entries
		.filter_map(Result::ok)
		.filter_map(|entry| {
			let path = entry.path();
			if path.extension().and_then(|ext| ext.to_str()) != Some(RUN_EXTENSION) {
				return None;
			}
			let id = path.file_stem()?.to_str()?.to_owned();
			validate_run_id(&id).ok()?;
			Some((id, path))
		})
		.collect::<Vec<_>>();
	runs.sort_unstable_by(|left, right| right.0.cmp(&left.0));
	Ok(runs)
}

/// Splits a resource into its target: the run listing (`None`) or one run id.
fn target(resource: &str) -> Option<&str> {
	let resource = resource.strip_suffix('/').unwrap_or(resource);
	(!resource.is_empty() && resource != "runs").then_some(resource)
}

fn read_records(path: &Path) -> Result<Vec<RunRecord>, RunLogError> {
	let records = RunLog::read(path)?;
	if start_of(&records).is_none() {
		return Err(RunLogError::MissingStart);
	}
	Ok(records)
}

const fn start_of(records: &[RunRecord]) -> Option<&RunStart> {
	match records.first() {
		Some(RunRecord::Start(start)) => Some(start),
		_ => None,
	}
}

fn one_line(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ")
}

const fn yes_no(value: bool) -> &'static str {
	if value { "yes" } else { "no" }
}

/// Where a run stands, judged from its last record. A halted run may be
/// resumed, so only `Done` is final.
fn outcome(records: &[RunRecord]) -> String {
	match records.last() {
		Some(RunRecord::Done(done)) if done.accepted => "done".to_owned(),
		Some(RunRecord::Done(_)) => "done (not accepted)".to_owned(),
		Some(RunRecord::Halt(halt)) => format!("halted: {}", halt_reason(halt)),
		Some(RunRecord::Uncertain(uncertain)) => {
			format!("uncertain: phase {} attempt {}", uncertain.phase, uncertain.attempt)
		},
		_ => "in progress".to_owned(),
	}
}

fn result_line(records: &[RunRecord]) -> String {
	match records.last() {
		Some(RunRecord::Done(done)) if done.accepted => "Done: every phase was accepted.".to_owned(),
		Some(RunRecord::Done(_)) => "Done: the run finished without being accepted.".to_owned(),
		Some(RunRecord::Halt(halt)) => format!("Halted: {}", halt_reason(halt)),
		Some(RunRecord::Uncertain(uncertain)) => format!(
			"Uncertain: phase {} attempt {} could not be decided.",
			name(&uncertain.phase),
			uncertain.attempt
		),
		_ => "In progress: no halt or done record yet.".to_owned(),
	}
}

#[derive(Default)]
struct Attempt {
	number:    u32,
	dispatch:  Option<PhaseDispatch>,
	settle:    Option<PhaseSettle>,
	uncertain: Option<PhaseUncertain>,
}

struct PhaseView {
	name:     String,
	attempts: Vec<Attempt>,
}

/// Groups records by phase, then attempt, in first-seen order.
fn phases_of(records: &[RunRecord]) -> Vec<PhaseView> {
	fn attempt<'a>(phases: &'a mut Vec<PhaseView>, phase: &str, number: u32) -> &'a mut Attempt {
		let index = phases
			.iter()
			.position(|view| view.name == phase)
			.unwrap_or_else(|| {
				phases.push(PhaseView { name: phase.to_owned(), attempts: Vec::new() });
				phases.len() - 1
			});
		let attempts = &mut phases[index].attempts;
		let slot = attempts
			.iter()
			.position(|candidate| candidate.number == number)
			.unwrap_or_else(|| {
				attempts.push(Attempt { number, ..Attempt::default() });
				attempts.len() - 1
			});
		&mut attempts[slot]
	}
	let mut phases = Vec::new();
	for record in records {
		match record {
			RunRecord::Dispatch(dispatch) => {
				attempt(&mut phases, &dispatch.phase, dispatch.attempt).dispatch =
					Some(dispatch.clone());
			},
			RunRecord::Settle(settle) => {
				attempt(&mut phases, &settle.phase, settle.attempt).settle = Some(settle.clone());
			},
			RunRecord::Uncertain(uncertain) => {
				attempt(&mut phases, &uncertain.phase, uncertain.attempt).uncertain =
					Some(uncertain.clone());
			},
			RunRecord::Start(_) | RunRecord::Halt(_) | RunRecord::Done(_) | RunRecord::Review(_) => {},
		}
	}
	phases
}

/// Which phases ran without omp's own confinement. Whoever relies on this run
/// must not take their results for isolated work.
fn isolation(phases: &[PhaseView]) -> String {
	let ran = || {
		phases.iter().filter_map(|phase| {
			let mut dispatched = phase
				.attempts
				.iter()
				.filter_map(|attempt| attempt.dispatch.as_ref())
				.peekable();
			dispatched.peek()?;
			Some((phase.name.as_str(), dispatched.all(PhaseDispatch::isolated)))
		})
	};
	if ran().next().is_none() {
		return "no phase has run".to_owned();
	}
	let open = ran()
		.filter(|(_, isolated)| !isolated)
		.map(|(name, _)| name)
		.collect::<Vec<_>>();
	if open.is_empty() {
		"omp confined every phase".to_owned()
	} else {
		format!("not shown to be confined by omp: {}", open.join(", "))
	}
}

fn attempt_line(attempt: &Attempt) -> String {
	let mut line = format!("- attempt {}: ", attempt.number);
	match &attempt.dispatch {
		Some(dispatch) => {
			let _ = write!(line, "dispatched to {}", dispatch.executor);
			if !dispatch.posture.is_empty() {
				let _ = write!(line, " (posture {})", dispatch.posture);
			}
			match dispatch.confinement {
				Some(confinement) => {
					let _ = write!(line, "; {confinement}");
					if confinement.isolates() && !dispatch.isolated() {
						line.push_str(" (recorded by an older omp, which did not verify model phases)");
					}
					if !dispatch.unconfined_programs.is_empty() {
						let programs = dispatch.unconfined_programs.join(", ");
						let _ = write!(line, " (not confined: {programs})");
					}
				},
				None => line.push_str("; unverified (confinement not recorded)"),
			}
			if !dispatch.inputs.is_empty() {
				let inputs = dispatch
					.inputs
					.iter()
					.map(|input| format!("{} v{}", input.phase, input.version))
					.collect::<Vec<_>>()
					.join(", ");
				let _ = write!(line, "; inputs {inputs}");
			}
		},
		None => line.push_str("no dispatch record"),
	}
	line.push_str(" -> ");
	if let Some(settle) = &attempt.settle {
		line.push_str(match settle.status {
			SettleStatus::Accepted => "accepted",
			SettleStatus::Rejected => "rejected",
			SettleStatus::Failed => "failed",
		});
	} else if attempt.uncertain.is_some() {
		line.push_str("uncertain");
	} else {
		line.push_str("not settled");
	}
	line
}

impl Resolve for AdwResolver {
	async fn read<'a>(
		&'a self,
		resource: &'a str,
		selector: &'a ParsedSelector,
	) -> Result<CowBytes<'static>, Fault> {
		let text = match target(resource) {
			None => self.render_runs()?,
			Some(id) => self.render_run(id)?,
		};
		// Run logs grow while a run executes, so line offsets are never reused.
		super::select_bytes(
			&LineOffsetCache::default(),
			resource,
			CowBytes::from(text.into_bytes()),
			selector,
		)
	}

	async fn list(
		&self,
		resource: &str,
		max_entries: usize,
		max_bytes: usize,
	) -> Result<ResourceList, Fault> {
		if let Some(id) = target(resource) {
			validate_run_id(id).map_err(AdwError::from)?;
			return Err(Fault::Invalid {
				message: Str::new_static("ADW runs cannot be listed; read the run to see its phases."),
			});
		}
		let mut entries = Vec::new();
		let mut bytes = 0usize;
		let mut truncated = false;
		for (id, path) in self.run_files()? {
			let entry_bytes = id.len().saturating_mul(2).saturating_add(6);
			if entries.len() == max_entries || bytes.saturating_add(entry_bytes) > max_bytes {
				truncated = true;
				break;
			}
			bytes += entry_bytes;
			let size = std::fs::metadata(&path).map_or(0, |meta| meta.len());
			entries.push(ResourceEntry {
				uri: Str::new(format!("adw://{id}")),
				name: Str::new(id),
				directory: false,
				size,
			});
		}
		Ok(ResourceList { entries, truncated })
	}

	async fn complete(
		&self,
		query: &str,
		max_results: usize,
	) -> Result<Vec<ResourceCompletion>, Fault> {
		let query = query.trim();
		let query = query
			.strip_prefix("adw://")
			.unwrap_or(query)
			.trim_start_matches('/');
		let mut candidates =
			vec![("runs".to_owned(), Str::new_static("recorded ADW workflow runs index"))];
		candidates.extend(
			self
				.run_files()?
				.into_iter()
				.map(|(id, _)| (id, Str::new_static(RUN_DESCRIPTION))),
		);
		let mut matches = candidates
			.into_iter()
			.filter_map(|(path, description)| {
				Some(ResourceCompletion {
					value: Str::new(format!("adw://{path}")),
					description,
					score: fuzzy_score(query, &path)?,
				})
			})
			.collect::<Vec<_>>();
		matches.sort_unstable_by(|left, right| {
			right
				.score
				.cmp(&left.score)
				.then_with(|| left.value.cmp(&right.value))
		});
		matches.truncate(max_results);
		Ok(matches)
	}
}

#[cfg(test)]
mod tests {
	use omp_journal::runlog::{Confinement, EffectKey, InputVersion, RunDone};
	use omp_review::{
		DispositionDecided, ReviewBinding, ReviewDecision, ReviewEvent, ReviewSessionId, Revision,
	};

	use super::*;

	fn start(run: &str, workflow: &str, created: &str) -> RunStart {
		RunStart {
			run:                 Str::new(run),
			workflow:            Str::new(workflow),
			workflow_digest:     Str::new("digest"),
			input_digest:        Str::default(),
			max_attempts:        3,
			model:               Str::new("test-model"),
			model_explicit:      false,
			exec_policy:         Str::new("sandboxed"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new("/work/project"),
			workspace_head:      None,
			created:             Str::new(created),
			capabilities:        Vec::new(),
		}
	}

	fn dispatch(phase: &str, attempt: u32) -> RunRecord {
		RunRecord::Dispatch(PhaseDispatch {
			phase: Str::new(phase),
			attempt,
			inputs: Vec::<InputVersion>::new(),
			executor: Str::new("native"),
			posture: Str::new("workspace-write"),
			effects: Vec::<EffectKey>::new(),
			confinement: Some(Confinement::OmpConfined),
			unconfined_programs: Vec::new(),
			confinement_basis: Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
		})
	}

	fn settle(phase: &str, attempt: u32, status: SettleStatus, feedback: &str) -> RunRecord {
		RunRecord::Settle(PhaseSettle {
			phase: Str::new(phase),
			attempt,
			status,
			feedback: Str::new(feedback),
			verdict: None,
			independent: None,
			independence: None,
			reason: None,
			criteria: None,
			confidence: None,
			probability: None,
			texts: Vec::new(),
			facts: None,
		})
	}

	/// A review decision record, the kind a review session writes.
	fn review_record() -> RunRecord {
		let revision = Revision::parse(&"c".repeat(40)).expect("revision");
		RunRecord::Review(ReviewEvent::DispositionDecided(DispositionDecided {
			session:  ReviewSessionId::from("S-1"),
			binding:  ReviewBinding { baseline: revision.clone(), candidate: revision },
			decision: ReviewDecision::Accept,
		}))
	}

	fn write_run(dir: &Path, run: &str, workflow: &str, created: &str, records: &[RunRecord]) {
		let mut log =
			RunLog::create(dir.join(format!("{run}.oms")), start(run, workflow, created)).unwrap();
		for record in records {
			log.append(record).unwrap();
		}
	}

	async fn read(resolver: &AdwResolver, resource: &str) -> Result<String, Fault> {
		resolver
			.read(resource, &ParsedSelector::None)
			.await
			.map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
	}

	/// The CLI prints the lines of [`diagnostic::failures`], which knows of no
	/// terminal, and this view shows the same ones.
	#[tokio::test]
	async fn failure_diagnostic_is_the_same_with_and_without_a_terminal() {
		let temp = tempfile::tempdir().unwrap();
		let run = "01DDDDDDDDDDDDDDDDDDDDDDDD";
		let records = [dispatch("build", 1), settle("build", 1, SettleStatus::Rejected, "RAW")];
		write_run(temp.path(), run, "ship", "2026-12-29T00:00:00Z", &records);
		let stored = RunLog::read(temp.path().join(format!("{run}.oms"))).unwrap();
		let lines = diagnostic::failures(&stored, &evidence_view(temp.path(), run));
		assert!(lines.len() > 1, "{lines:?}");
		let resolver = AdwResolver::new(temp.path().to_path_buf());
		let shown = read(&resolver, run).await.unwrap();
		assert!(shown.contains(&lines.join("\n")), "{lines:?} in {shown}");
		assert!(!shown.contains("RAW"), "{shown}");
	}

	/// A run says which phases omp did not confine. A record from before the
	/// state existed counts as one of them.
	#[tokio::test]
	async fn a_run_names_the_phases_that_omp_did_not_confine() {
		let under = |phase: &str, state: Option<Confinement>| match dispatch(phase, 1) {
			RunRecord::Dispatch(record) => {
				RunRecord::Dispatch(PhaseDispatch { confinement: state, ..record })
			},
			other => other,
		};
		let temp = tempfile::tempdir().unwrap();
		let confined = under("build", Some(Confinement::OmpConfined));
		let unmarked = match dispatch("older", 1) {
			RunRecord::Dispatch(record) => {
				RunRecord::Dispatch(PhaseDispatch { confinement_basis: None, ..record })
			},
			other => other,
		};
		for (run, records, isolation) in [
			("01AAAAAAAAAAAAAAAAAAAAAAAA", vec![], "no phase has run"),
			("01BBBBBBBBBBBBBBBBBBBBBBBB", vec![confined.clone()], "omp confined every phase"),
			(
				"01CCCCCCCCCCCCCCCCCCCCCCCC",
				vec![
					confined,
					under("agent", Some(Confinement::UnverifiedExternal)),
					under("open", Some(Confinement::Unconfined)),
					under("old", None),
					unmarked,
				],
				"not shown to be confined by omp: agent, open, old, older",
			),
		] {
			write_run(temp.path(), run, "ship", "2026-01-01T00:00:00Z", &records);
			let detail = read(&AdwResolver::new(temp.path().to_path_buf()), run)
				.await
				.unwrap();
			assert!(detail.contains(&format!("- Isolation: {isolation}\n")), "{detail}");
			if records.len() > 1 {
				for state in [
					"; omp-confined ->",
					"; omp-confined (recorded by an older omp",
					"; unverified-external",
					"; unconfined",
					"; unverified (",
				] {
					assert_eq!(detail.matches(state).count(), 1, "{state}\n{detail}");
				}
			}
		}
	}

	#[tokio::test]
	async fn listing_shows_outcomes_newest_first_and_detail_shows_phases() {
		let temp = tempfile::tempdir().unwrap();
		write_run(temp.path(), "01AAAAAAAAAAAAAAAAAAAAAAAA", "ship", "2026-01-01T00:00:00Z", &[
			dispatch("build", 1),
			settle("build", 1, SettleStatus::Accepted, ""),
			RunRecord::Done(RunDone { accepted: true }),
		]);
		write_run(temp.path(), "01BBBBBBBBBBBBBBBBBBBBBBBB", "ship", "2026-01-02T00:00:00Z", &[
			dispatch("build", 1),
			settle("build", 1, SettleStatus::Rejected, "tests fail"),
			dispatch("build", 2),
			RunRecord::Halt(RunHalt {
				reason:  Str::new("operator cancelled"),
				refusal: None,
				cause:   None,
				facts:   None,
				texts:   Vec::new(),
				phase:   None,
				attempt: None,
			}),
		]);
		write_run(temp.path(), "01CCCCCCCCCCCCCCCCCCCCCCCC", "other", "2026-01-03T00:00:00Z", &[
			dispatch("scan", 1),
		]);
		std::fs::write(temp.path().join("01DDDDDDDDDDDDDDDDDDDDDDDD.oms"), b"not a journal").unwrap();
		let resolver = AdwResolver::new(temp.path().to_path_buf());

		let listing = read(&resolver, "runs").await.unwrap();
		assert_eq!(listing, read(&resolver, "").await.unwrap());
		assert!(listing.contains("outcome: done\n"), "{listing}");
		assert!(
			listing.contains("outcome: halted: an older omp recorded the reason as text"),
			"{listing}"
		);
		assert!(listing.contains("outcome: in progress"), "{listing}");
		assert!(listing.contains("Skipped 1 unreadable run log(s)"), "{listing}");
		let newest = listing.find("01CCCC").unwrap();
		let middle = listing.find("01BBBB").unwrap();
		let oldest = listing.find("01AAAA").unwrap();
		assert!(newest < middle && middle < oldest, "{listing}");

		let detail = read(&resolver, "01BBBBBBBBBBBBBBBBBBBBBBBB").await.unwrap();
		assert!(detail.contains("- Workflow: ship"), "{detail}");
		assert!(detail.contains("- Project: /work/project"), "{detail}");
		assert!(detail.contains("- Exec policy: sandboxed"), "{detail}");
		assert!(detail.contains("### build"), "{detail}");
		assert!(!detail.contains("tests fail") && !detail.contains("operator cancelled"), "{detail}");
		assert!(
			detail.contains(
				"attempt 1: dispatched to native (posture workspace-write); omp-confined -> rejected"
			),
			"{detail}"
		);
		assert!(
			detail.contains(
				"attempt 2: dispatched to native (posture workspace-write); omp-confined -> not \
				 settled"
			),
			"{detail}"
		);
		assert!(detail.contains("Halted: an older omp recorded the reason as text"), "{detail}");

		let entries = resolver.list("runs", 10, 4096).await.unwrap();
		assert_eq!(entries.entries.len(), 4);
		let completions = resolver.complete("01BB", 5).await.unwrap();
		assert_eq!(completions[0].value.as_str(), "adw://01BBBBBBBBBBBBBBBBBBBBBBBB");
	}

	/// A review record is listed with its run and takes no part in the phase
	/// fold, so a run whose last record is one reads as in progress (ADR 0082
	/// S3).
	#[tokio::test]
	async fn the_adw_resolver_lists_review_records() {
		let temp = tempfile::tempdir().unwrap();
		write_run(temp.path(), "01EEEEEEEEEEEEEEEEEEEEEEEE", "ship", "2026-01-04T00:00:00Z", &[
			dispatch("build", 1),
			review_record(),
			settle("build", 1, SettleStatus::Accepted, ""),
			review_record(),
		]);
		let resolver = AdwResolver::new(temp.path().to_path_buf());

		let listing = read(&resolver, "runs").await.unwrap();
		assert!(listing.contains("adw://01EEEEEEEEEEEEEEEEEEEEEEEE"), "{listing}");
		assert!(listing.contains("outcome: in progress"), "{listing}");

		let detail = read(&resolver, "01EEEEEEEEEEEEEEEEEEEEEEEE").await.unwrap();
		assert!(detail.contains("### build"), "{detail}");
		assert!(!detail.contains("### review"), "{detail}");
		assert!(detail.contains("In progress: no halt or done record yet."), "{detail}");
	}

	#[tokio::test]
	async fn run_ids_that_leave_the_runs_directory_are_rejected() {
		let temp = tempfile::tempdir().unwrap();
		let resolver = AdwResolver::new(temp.path().to_path_buf());
		for resource in ["../x", "..", "a/b", "a\\b", ".hidden", "x..y"] {
			let fault = read(&resolver, resource).await.unwrap_err();
			assert!(matches!(fault, Fault::Invalid { .. }), "{resource}: {fault:?}");
			assert!(resolver.list(resource, 10, 1024).await.is_err(), "{resource}");
		}
		let missing = read(&resolver, "01ZZZZZZZZZZZZZZZZZZZZZZZZ")
			.await
			.unwrap_err();
		assert!(missing.message().contains("unknown ADW run"), "{missing:?}");
	}

	#[tokio::test]
	async fn missing_runs_directory_lists_as_empty() {
		let temp = tempfile::tempdir().unwrap();
		let resolver = AdwResolver::new(temp.path().join("absent"));
		assert!(
			read(&resolver, "runs")
				.await
				.unwrap()
				.contains("No ADW runs recorded.")
		);
	}

	/// Reads one full `adw://` URI the way the read tool does: parse, then
	/// dispatch through the registry table.
	async fn registry_read(
		table: &omp_tools::read::resolver::ResolverTable<super::super::UrlResolver>,
		uri: &str,
	) -> Result<String, Fault> {
		let parsed = omp_tools::read::selector::parse_uri(uri)
			.expect("uri parses")
			.expect("uri has a scheme");
		assert_eq!(parsed.scheme, omp_tools::read::resolver::Scheme::Adw);
		table
			.read(parsed.scheme, parsed.resource, &parsed.selector)
			.await
			.expect("adw:// has a registered reader")
			.map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
	}

	#[tokio::test]
	async fn adw_reads_through_the_url_registry() {
		let temp = tempfile::tempdir().unwrap();
		let run = "01EEEEEEEEEEEEEEEEEEEEEEEE";
		write_run(temp.path(), run, "ship", "2026-02-01T00:00:00Z", &[
			dispatch("build", 1),
			settle("build", 1, SettleStatus::Rejected, "tests fail"),
			dispatch("build", 2),
			RunRecord::Halt(RunHalt {
				reason:  Str::new("operator cancelled"),
				refusal: None,
				cause:   None,
				facts:   None,
				texts:   Vec::new(),
				phase:   None,
				attempt: None,
			}),
		]);
		let mut builder = omp_tools::read::resolver::ResolverTable::builder();
		builder
			.register(
				super::super::adw_scheme_entry(),
				super::super::UrlResolver::Adw(AdwResolver::new(temp.path().to_path_buf())),
			)
			.expect("adw resolver is unique");
		let table = builder.build();

		let listing = registry_read(&table, "adw://runs").await.unwrap();
		assert!(listing.contains(&format!("adw://{run}")), "{listing}");
		assert!(
			listing.contains("outcome: halted: an older omp recorded the reason as text"),
			"{listing}"
		);
		assert_eq!(listing, registry_read(&table, "adw://").await.unwrap());

		let detail = registry_read(&table, &format!("adw://{run}"))
			.await
			.unwrap();
		assert!(detail.contains("### build"), "{detail}");
		assert!(
			detail.contains("attempt 1: ")
				&& detail.contains("-> rejected")
				&& !detail.contains("tests fail"),
			"{detail}"
		);
		assert!(detail.contains("attempt 2: ") && detail.contains("not settled"), "{detail}");
		assert!(detail.contains("Halted: an older omp recorded the reason as text"), "{detail}");

		let refused = registry_read(&table, "adw://../x").await.unwrap_err();
		assert!(matches!(refused, Fault::Invalid { .. }), "{refused:?}");
	}
}
