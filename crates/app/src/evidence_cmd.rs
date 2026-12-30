//! Cleanup of the evidence of ADW runs: the pass at every start and at least
//! once a day, and the commands a person runs (ADR 0053 D6-G13, items 8 and 9).
//!
//! A pass belongs to the process and not to the command. Whatever it finds or
//! cannot do, it stops no command and changes no exit status.

use std::{
	fs,
	io::{self, BufRead, IsTerminal as _, Write},
	path::{Path, PathBuf},
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use miette::{IntoDiagnostic as _, miette};
use omp_core::{Str, Ulid, sf};
use omp_driver::adw::{
	capabilities::Places,
	key_provider::evidence_key_provider,
	legacy,
	texts::{EvidenceConfig, RunText, TextCollector, evidence_period},
};
use omp_ext::{
	evidence_export::{EvidenceExportGrant, ExportBinding},
	external_agent::WorkflowText,
	trust::{GrantsFile, grants_path},
};
use omp_journal::{
	cleanup::{
		Action, ActionReport, Cleaner, ExportAuthorization, ExportEvent, ExternalRetention, Finding,
		RunReport,
	},
	diagnostic::name,
	evidence::TextKind,
	retention::{LimitSource, ReleaseLimit},
	runlog::{RunLog, RunRecord, RunStart},
};

use crate::cli::EvidenceCommand;

const DAY: Duration = Duration::from_hours(24);
/// How often a running process asks the clock whether a pass is due. A long
/// timer can stand still while the machine sleeps.
const TICK: Duration = Duration::from_mins(10);
const COVERAGE: &str = "This limit covers the run's own evidence store. Text that an older omp \
                        wrote into a run journal stays until `omp adw evidence rewrite`, and \
                        copies that a model provider or a delegated program keeps are not \
                        covered. Copies in session data are not covered yet.";

fn clock() -> Option<u64> {
	let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
	u64::try_from(elapsed.as_millis()).ok()
}

/// How long a command waits for the pass of its start. A longer pass goes on
/// beside the command and writes its lines to the log.
const START_WAIT: Duration = Duration::from_millis(250);

/// Runs `pass` on a thread of its own and gives its lines when it ends within
/// `wait`. The process does not wait for the thread when it exits: a pass that
/// is cut off is like a crash, and the next start goes on with it.
async fn first_pass(wait: Duration, pass: impl FnOnce() -> Vec<Str> + Send + 'static) -> Vec<Str> {
	let (done, found) = tokio::sync::oneshot::channel();
	std::thread::spawn(move || {
		for line in done.send(pass()).err().into_iter().flatten() {
			tracing::warn!(target: "omp::adw::evidence", "{line}");
		}
	});
	tokio::time::timeout(wait, found)
		.await
		.ok()
		.and_then(Result::ok)
		.unwrap_or_default()
}

/// Runs the pass of this start and keeps a daily one going in the background.
pub async fn at_start() {
	let Ok(data_dir) = omp_core::dirs::data_dir(None) else {
		return;
	};
	let runs = omp_envd::tool_url::runs_dir(&data_dir);
	let first = runs.clone();
	for line in first_pass(START_WAIT, move || pass_lines(&first, clock())).await {
		eprintln!("{line}");
	}
	tokio::spawn(daily(clock().unwrap_or(0), clock, move || {
		// A terminal interface can own the screen by now, so these go to the log.
		// What stays unresolved is printed again at the next start.
		for line in pass_lines(&runs, clock()) {
			tracing::warn!(target: "omp::adw::evidence", "{line}");
		}
	}));
}

/// Whether the next pass must run now, so that it is not later than a day after
/// the last one. A clock that went back does not put it off.
const fn due(last_ms: u64, now_ms: u64) -> bool {
	now_ms < last_ms || now_ms - last_ms + TICK.as_millis() as u64 > DAY.as_millis() as u64
}

async fn daily(mut last_ms: u64, clock: impl Fn() -> Option<u64>, mut pass: impl FnMut()) {
	loop {
		tokio::time::sleep(TICK).await;
		let Some(now_ms) = clock() else { continue };
		if due(last_ms, now_ms) {
			pass();
			last_ms = now_ms;
		}
	}
}

/// The lines of one pass; none when there is nothing to say.
fn pass_lines(runs: &Path, now_ms: Option<u64>) -> Vec<Str> {
	let mut lines: Vec<_> = match Cleaner::new(runs, now_ms).pass() {
		Ok(reports) => reports.iter().map(report_line).collect(),
		Err(error) => vec![sf!("error: the evidence of ADW runs could not be checked: {error}")],
	};
	lines.extend(legacy_line(runs, now_ms));
	if !lines.is_empty() {
		lines.push(Str::new_static(COVERAGE));
	}
	lines
}

fn time(at_ms: u64) -> Str {
	i64::try_from(at_ms)
		.ok()
		.and_then(|at| jiff::Timestamp::from_millisecond(at).ok())
		.map_or_else(|| sf!("{at_ms} ms"), |at| Str::from(at.to_string()))
}

fn limit_text(limit: Option<ReleaseLimit>) -> Str {
	let Some(limit) = limit else {
		return Str::new_static("limit unknown to this omp");
	};
	let source = match limit.source {
		LimitSource::Shortened => "shortened",
		LimitSource::Record => "from its retention record",
		LimitSource::RunId => "from its run id",
	};
	sf!("limit {}, {source}", time(limit.at_ms))
}

fn report_line(report: &RunReport) -> Str {
	let run = report.run;
	let limit = limit_text(report.limit);
	let delay = if report.expired && report.delay_ms != 0 {
		sf!(", {} late", humantime(report.delay_ms))
	} else {
		Str::default()
	};
	let violation = if report.is_violation() {
		sf!(" Retention violation: {} object(s) are still stored after the limit.", report.left)
	} else {
		Str::default()
	};
	let commands = sf!("Run `omp adw evidence repair {run}` or `omp adw evidence purge {run}`.");
	match &report.finding {
		Finding::Released { objects, bytes } => sf!(
			"ADW run {run}: evidence expired ({limit}{delay}); deleted {objects} object(s), {bytes} \
			 bytes."
		),
		Finding::Pending { cause } => sf!(
			"error: ADW run {run}: evidence expired ({limit}{delay}) and could not be deleted: \
			 {cause}.{violation} The next pass tries again."
		),
		Finding::Quarantined { cause, unsaved, .. } => {
			let cause = cause.map_or_else(
				|| Str::new_static("quarantine-file"),
				|cause| Str::from(cause.to_string()),
			);
			let unsaved = unsaved
				.as_ref()
				.map_or_else(Str::default, |error| sf!(" The quarantine was not recorded: {error}."));
			sf!(
				"error: ADW run {run}: its journal cannot be used ({cause}), so its evidence is \
				 quarantined ({limit}{delay}).{violation}{unsaved} {commands}"
			)
		},
		Finding::Unsupported => sf!(
			"error: ADW run {run}: written by a newer omp ({limit}{delay}); nothing of it was \
			 changed.{violation} Use that omp."
		),
		Finding::DamagedLines { count } => sf!(
			"error: ADW run {run}: {count} line(s) of its retention record do not verify ({limit}); \
			 its evidence can no longer be used."
		),
		Finding::Failed(error) => {
			sf!("error: ADW run {run}: {error} ({limit}{delay}).{violation} {commands}")
		},
	}
}

fn humantime(delay_ms: u64) -> Str {
	let minutes = delay_ms / 60_000;
	match (minutes / (24 * 60), minutes / 60 % 24, minutes % 60) {
		(0, 0, 0) => Str::new_static("less than a minute"),
		(days, hours, minutes) => sf!("{days}d {hours}h {minutes}m"),
	}
}

/// Runs one evidence command.
pub fn run(command: &EvidenceCommand) -> miette::Result<()> {
	let data_dir = omp_core::dirs::data_dir(None).into_diagnostic()?;
	let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
	let runs = omp_envd::tool_url::runs_dir(&data_dir);
	let (mut input, mut out) = (io::stdin().lock(), io::stdout().lock());
	match command {
		EvidenceCommand::Rewrite { run } => {
			let config = evidence_config()?;
			return rewrite(run_id(run)?, &runs, &config, terminal, &mut input, &mut out);
		},
		EvidenceCommand::Export { run, phase, attempt, output } => {
			let asked =
				Export { run: run_id(run)?, phase, attempt: *attempt, output: output.as_deref() };
			return export(&asked, &runs, &evidence_config()?, terminal, &mut input, &mut out);
		},
		_ => {},
	}
	run_with(command, &runs, clock(), terminal, &mut input, &mut out)
}

/// The run, the action and whether it is a dry run, for the commands that only
/// change files beside the journal.
const fn action_of(command: &EvidenceCommand) -> Option<(&Str, Action, bool)> {
	match command {
		EvidenceCommand::Repair { run } => Some((run, Action::Repair, false)),
		EvidenceCommand::Purge { run, dry_run } => Some((run, Action::Purge, *dry_run)),
		EvidenceCommand::Shorten { run, days, dry_run } => {
			Some((run, Action::Shorten { days: *days }, *dry_run))
		},
		EvidenceCommand::Rewrite { .. } | EvidenceCommand::Export { .. } => None,
	}
}

fn run_id(run: &Str) -> miette::Result<Ulid> {
	run.as_str()
		.parse()
		.map_err(|_| miette!("`{run}` is not a run id"))
}

fn run_with(
	command: &EvidenceCommand,
	runs: &Path,
	now_ms: Option<u64>,
	terminal: bool,
	input: &mut impl BufRead,
	out: &mut impl Write,
) -> miette::Result<()> {
	let Some((run, action, dry_run)) = action_of(command) else {
		return Ok(());
	};
	let run: Ulid = run
		.as_str()
		.parse()
		.map_err(|_| miette!("`{run}` is not a run id"))?;
	let cleaner = Cleaner::new(runs, now_ms);
	// A repair takes nothing away that the limit does not, so it asks nothing.
	if action != Action::Repair {
		let plan = cleaner.act(run, action, false).into_diagnostic()?;
		writeln!(out, "{}", action_text(&plan, true)).into_diagnostic()?;
		if dry_run {
			return Ok(());
		}
		if !terminal {
			return Err(miette!("this needs your own answer: run the command in a terminal"));
		}
		write!(out, "Type the run id to continue: ").into_diagnostic()?;
		out.flush().into_diagnostic()?;
		let mut answer = String::new();
		input.read_line(&mut answer).into_diagnostic()?;
		if answer.trim() != run.to_string() {
			return Err(miette!("that is not the run id; nothing was changed"));
		}
	}
	let done = cleaner.act(run, action, true).into_diagnostic()?;
	writeln!(out, "{}", action_text(&done, false)).into_diagnostic()?;
	if done.left != 0 {
		return Err(miette!(
			"{} object(s) could not be deleted; the next pass tries again",
			done.left
		));
	}
	Ok(())
}

fn action_text(report: &ActionReport, plan: bool) -> Str {
	let (verb, left) = if plan {
		("Objects that would be deleted at once", Str::default())
	} else {
		("Objects deleted", sf!("\nObjects still stored: {}", report.left))
	};
	sf!(
		"Run {}\nBefore: {}\nAfter: limit {}\n{verb}: {} ({} bytes){left}\nOverrides that become \
		 void: none, overrides are off in this omp\n{COVERAGE}",
		report.run,
		limit_text(Some(report.limit)),
		time(report.limit_after_ms),
		report.objects,
		report.bytes,
	)
}

/// The keys and the period for the commands that store or read texts.
fn evidence_config() -> miette::Result<EvidenceConfig> {
	let project = std::env::current_dir().into_diagnostic()?;
	let con = crate::process_ctx_with(&project, omp_con::Ctx::builder())?;
	Ok(EvidenceConfig {
		keys:    evidence_key_provider(),
		period:  evidence_period(&con),
		clock:   std::sync::Arc::new(clock),
		judged:  None,
		exposed: false,
	})
}

/// Lets the person type the run id. Without a terminal there is no person.
fn confirm(
	run: Ulid,
	terminal: bool,
	input: &mut impl BufRead,
	out: &mut impl Write,
) -> miette::Result<()> {
	if !terminal {
		return Err(miette!("this needs your own answer: run the command in a terminal"));
	}
	write!(out, "Type the run id to continue: ").into_diagnostic()?;
	out.flush().into_diagnostic()?;
	let mut answer = String::new();
	input.read_line(&mut answer).into_diagnostic()?;
	if answer.trim() == run.to_string() {
		Ok(())
	} else {
		Err(miette!("that is not the run id; nothing was changed"))
	}
}

/// Takes the texts of an older omp out of the journal of one run.
fn rewrite(
	run: Ulid,
	runs: &Path,
	config: &EvidenceConfig,
	terminal: bool,
	input: &mut impl BufRead,
	out: &mut impl Write,
) -> miette::Result<()> {
	let plan = legacy::plan(runs, run, config).into_diagnostic()?;
	let counts = plan.counts();
	if counts.moved + counts.dropped == 0 {
		writeln!(out, "The journal of run {run} holds no text of an older omp.").into_diagnostic()?;
		return Ok(());
	}
	writeln!(
		out,
		"Run {run}, limit {}\nTexts that move into the evidence store: {}\nTexts that are deleted, \
		 because their limit has passed: {}\nEvery other value of the journal stays. No backup is \
		 kept, because it would hold the texts.",
		time(plan.limit_ms()),
		counts.moved,
		counts.dropped,
	)
	.into_diagnostic()?;
	confirm(run, terminal, input, out)?;
	let done = plan.apply().into_diagnostic()?;
	writeln!(out, "Rewritten: {} moved, {} deleted.", done.moved, done.dropped).into_diagnostic()
}

/// What a person has to know before a raw text leaves.
pub const WARNING: &str = "WARNING: This text is not checked for secrets. Outside its own store \
                           omp cannot limit or delete it. A CI system keeps logs and artifacts \
                           under its own rules, which OMP2 does not control.";

/// Which texts leave and where they go.
struct Export<'a> {
	run:     Ulid,
	phase:   &'a str,
	attempt: u32,
	output:  Option<&'a Path>,
}

/// The destination as an authorization and the export record name it.
pub fn destination(output: Option<&Path>) -> io::Result<Str> {
	let Some(path) = output else {
		return Ok(Str::new_static("output"));
	};
	let name = path.file_name().ok_or_else(|| {
		io::Error::new(io::ErrorKind::InvalidInput, "the destination names no file")
	})?;
	let parent = match path.parent() {
		Some(parent) if !parent.as_os_str().is_empty() => parent,
		_ => Path::new("."),
	};
	let path = fs::canonicalize(parent)?.join(name);
	Ok(sf!("file {}", path.display()))
}

/// The kinds of text that `row` lets out.
fn permitted(row: &EvidenceExportGrant) -> Vec<TextKind> {
	row.kinds
		.iter()
		.filter_map(|kind| text_kind(kind))
		.collect()
}

/// The kind of text that is called `name`.
pub fn text_kind(name: &str) -> Option<TextKind> {
	serde_json::from_value(serde_json::Value::from(name)).ok()
}

/// The row in `data_dir` that lets `run` export to `destination`. It is read
/// again for each export, so a revoked one does not count.
fn authorized(
	data_dir: &Path,
	places: &Places,
	run: &ExportBinding,
	destination: &str,
) -> miette::Result<EvidenceExportGrant> {
	places.check_store().into_diagnostic()?;
	let grants = GrantsFile::read(&grants_path(data_dir)).into_diagnostic()?;
	grants
		.evidence_export(run, destination)
		.cloned()
		.map_err(|refusal| miette!("no raw text was exported: {refusal}"))
}

/// What the journal of a finished run holds of its effective definition.
fn on_record(start: &RunStart) -> ExportBinding {
	ExportBinding {
		text:           WorkflowText {
			workspace:       PathBuf::from(start.workspace_root.as_str()),
			workflow:        start.workflow.clone(),
			workflow_digest: start.workflow_digest.clone(),
		},
		model:          start.model.clone(),
		model_explicit: start.model_explicit,
		exec_policy:    start.exec_policy.clone(),
		dependencies:   None,
	}
}

/// Looks for the authorization of a finished run.
fn authorized_by_row(
	runs: &Path,
	run: Ulid,
	destination: &str,
) -> miette::Result<EvidenceExportGrant> {
	let path = runs.join(format!("{run}.{}", omp_journal::FILE_EXTENSION));
	let records = RunLog::read(&path).into_diagnostic()?;
	let Some(RunRecord::Start(start)) = records.first() else {
		return Err(miette!("the run journal has no start record"));
	};
	let binding = on_record(start);
	let data_dir = runs.parent().and_then(Path::parent).unwrap_or(runs);
	let project = &binding.text.workspace;
	let con = crate::process_ctx_with(project, omp_con::Ctx::builder())?;
	authorized(data_dir, &Places::new(project, data_dir, &con), &binding, destination)
}

/// Gives the raw texts of one attempt to the person who asks for them.
fn export(
	asked: &Export<'_>,
	runs: &Path,
	config: &EvidenceConfig,
	terminal: bool,
	input: &mut impl BufRead,
	out: &mut impl Write,
) -> miette::Result<()> {
	let &Export { run, phase, attempt, output } = asked;
	let found = legacy::attempt_texts(runs, run, phase, attempt, config).into_diagnostic()?;
	if found.is_empty() {
		return Err(miette!("attempt {attempt} of that phase has no text"));
	}
	let mut texts = Vec::new();
	for text in found {
		let kind: &str = text.kind.into();
		match text.text {
			Ok(body) => {
				writeln!(out, "{kind}: {} bytes", body.len()).into_diagnostic()?;
				texts.push(RunText { phase: Str::new(phase), attempt, kind: text.kind, text: body });
			},
			Err(state) => writeln!(out, "{kind}: {state}").into_diagnostic()?,
		}
	}
	if texts.is_empty() {
		return Err(miette!("none of these texts can be read"));
	}
	let to = destination(output).into_diagnostic()?;
	let mut leaving = Leaving::new(run, runs, config, output, to, terminal)?;
	if terminal {
		writeln!(out, "{WARNING}").into_diagnostic()?;
		confirm(run, terminal, input, out)?;
	} else {
		leaving.row = Some(authorized_by_row(runs, run, &leaving.to)?);
	}
	leaving.send(texts, out)
}

/// An export that was authorized, by a person or by `row`.
struct Leaving<'a> {
	run:      Ulid,
	runs:     &'a Path,
	config:   &'a EvidenceConfig,
	output:   Option<&'a Path>,
	to:       Str,
	terminal: bool,
	row:      Option<EvidenceExportGrant>,
}

impl<'a> Leaving<'a> {
	fn new(
		run: Ulid,
		runs: &'a Path,
		config: &'a EvidenceConfig,
		output: Option<&'a Path>,
		to: Str,
		terminal: bool,
	) -> miette::Result<Self> {
		if let Some(path) = output {
			outside_data_dir(path, runs)?;
		}
		Ok(Self { run, runs, config, output, to, terminal, row: None })
	}

	/// Lets the permitted ones of `texts` out, one attempt after the other, and
	/// names each kind that stays.
	fn send(&self, mut texts: Vec<RunText>, out: &mut impl Write) -> miette::Result<()> {
		if let Some(row) = &self.row {
			let permitted = permitted(row);
			let mut kept = Vec::new();
			texts.retain(|text| {
				let leaves = permitted.contains(&text.kind);
				if !leaves && !kept.contains(&text.kind) {
					kept.push(text.kind);
				}
				leaves
			});
			for kind in kept {
				let kind: &str = kind.into();
				writeln!(out, "Not exported, because you did not permit this kind: {kind}")
					.into_diagnostic()?;
			}
		}
		if texts.is_empty() {
			return Err(miette!("no raw text was exported: there is none that may leave"));
		}
		let mut file = None;
		for attempt in texts.chunk_by(|a, b| a.phase == b.phase && a.attempt == b.attempt) {
			self.send_attempt(attempt, &mut file, out)?;
		}
		Ok(())
	}

	fn send_attempt(
		&self,
		texts: &[RunText],
		file: &mut Option<fs::File>,
		out: &mut impl Write,
	) -> miette::Result<()> {
		let cleaner = Cleaner::new(self.runs, (self.config.clock)());
		let at_ms = || (self.config.clock)().unwrap_or(0);
		// On the disk before the first byte leaves, or nothing leaves.
		cleaner
			.exported(self.run, &ExportEvent::Begin {
				at_ms:         at_ms(),
				phase:         texts[0].phase.clone(),
				attempt:       texts[0].attempt,
				kinds:         texts.iter().map(|text| text.kind).collect(),
				texts:         texts.len(),
				bytes:         texts.iter().map(|text| text.text.len() as u64).sum(),
				destination:   self.to.clone(),
				authorization: self
					.row
					.as_ref()
					.map_or(ExportAuthorization::Terminal, |row| ExportAuthorization::Row {
						digest: sf!("{}", row.digest()),
					}),
				retention:     ExternalRetention::ManagedByDestination,
			})
			.into_diagnostic()?;
		let written = match self.output {
			None => write_texts(texts, self.terminal, out),
			Some(path) => (|| {
				if file.is_none() {
					*file = Some(create_private(path)?);
				}
				let Some(file) = file else { return Ok(()) };
				write_texts(texts, false, file)?;
				file.sync_all()
			})(),
		};
		cleaner
			.exported(self.run, &ExportEvent::End { at_ms: at_ms(), complete: written.is_ok() })
			.into_diagnostic()?;
		written.into_diagnostic()
	}
}

/// An export that `--export-evidence` asks for at the end of a run. It never
/// asks a person, and nothing that it says or fails at changes the run.
pub struct AtEnd {
	output:    Option<PathBuf>,
	/// The texts of the attempts that this process judges.
	pub texts: TextCollector,
	/// What the run started with.
	bound:     miette::Result<ExportBinding>,
}

impl AtEnd {
	/// `asked` is `-` for the output of the command, or a file.
	pub fn new(asked: &Path, bound: miette::Result<ExportBinding>) -> Self {
		let output = (asked != Path::new("-")).then(|| asked.to_path_buf());
		Self { output, texts: TextCollector::default(), bound }
	}

	/// Exports the texts when a row lets `now`, the definition in force at the
	/// end, do it.
	pub fn finish(
		self,
		journal: &Path,
		data_dir: &Path,
		places: &Places,
		now: miette::Result<ExportBinding>,
		out: &mut impl Write,
	) -> miette::Result<()> {
		let texts = std::mem::take(&mut *self.texts.lock());
		if texts.is_empty() {
			return Err(miette!("no raw text was exported: this process judged no attempt with one"));
		}
		let bound = self.bound?;
		if bound != now? {
			return Err(miette!(
				"no raw text was exported: the workflow or what it depends on changed during the run"
			));
		}
		let run = journal
			.file_stem()
			.and_then(|stem| stem.to_str())
			.and_then(|stem| stem.parse().ok())
			.ok_or_else(|| miette!("the run journal has no run id"))?;
		let runs = journal.parent().unwrap_or(journal);
		let to = destination(self.output.as_deref()).into_diagnostic()?;
		let row = authorized(data_dir, places, &bound, &to)?;
		let config = EvidenceConfig::default();
		let terminal = self.output.is_none() && io::stdout().is_terminal();
		let mut leaving = Leaving::new(run, runs, &config, self.output.as_deref(), to, terminal)?;
		leaving.row = Some(row);
		leaving.send(texts, out)
	}
}

fn create_private(path: &Path) -> io::Result<fs::File> {
	let mut options = fs::OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt as _;
		options.mode(0o600);
	}
	options.open(path)
}

/// Writes the warning and the texts. A terminal gets no control character of a
/// text, because it would obey it.
fn write_texts(texts: &[RunText], terminal: bool, out: &mut impl Write) -> io::Result<()> {
	writeln!(out, "{WARNING}")?;
	for RunText { phase, attempt, kind, text } in texts {
		let kind: &str = (*kind).into();
		writeln!(out, "\n--- phase `{}`, attempt {attempt}, {kind} ---", name(phase))?;
		if terminal {
			for char in text.chars() {
				if char.is_control() && !matches!(char, '\n' | '\t') {
					write!(out, "{}", char.escape_default())?;
				} else {
					write!(out, "{char}")?;
				}
			}
			writeln!(out)?;
		} else {
			out.write_all(text.as_bytes())?;
			writeln!(out)?;
		}
	}
	out.flush()
}

/// Refuses a file in omp's own data, where no limit would cover it.
pub fn outside_data_dir(path: &Path, runs: &Path) -> miette::Result<()> {
	let parent = match path.parent() {
		Some(parent) if !parent.as_os_str().is_empty() => parent,
		_ => Path::new("."),
	};
	let parent = fs::canonicalize(parent).into_diagnostic()?;
	let data = runs.parent().and_then(Path::parent).unwrap_or(runs);
	let data = fs::canonicalize(data).into_diagnostic()?;
	if parent.starts_with(&data) {
		return Err(miette!("choose a file outside the data directory of omp"));
	}
	Ok(())
}

/// One line for the journals of an older omp whose texts are past their limit.
/// No pass changes a journal.
fn legacy_line(runs: &Path, now_ms: Option<u64>) -> Option<Str> {
	let found = Cleaner::new(runs, now_ms).legacy_runs().ok()?;
	let first = found.first()?;
	Some(sf!(
		"error: {} ADW run(s) hold text of an older omp in their journal after its limit. Retention \
		 violation. Run `omp adw evidence rewrite <run>` for each, first {first}.",
		found.len()
	))
}

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, rc::Rc, sync::Arc};

	use omp_ai::auth::{KeyError, KeyId, key::EncryptionKey};
	use omp_driver::adw::key_provider::{KeyProvider, KeyProviderKind};
	use omp_ext::{evidence_export::ExportDependencies, workspace_trust::TrustChannel};
	use omp_journal::runlog::{Confinement, PhaseDispatch, PhaseSettle, SettleStatus};

	use super::*;

	const DAY_MS: u64 = 24 * 60 * 60 * 1000;

	/// A run whose journal is gone, with one sealed object.
	fn lost_run(runs: &Path) -> Ulid {
		let run = Ulid::generate();
		omp_journal::blob::BlobStore::open_private(runs.join(format!("{run}.blobs")))
			.expect("store")
			.put(b"sealed")
			.expect("put");
		run
	}

	fn purge(run: Ulid, dry_run: bool) -> EvidenceCommand {
		EvidenceCommand::Purge { run: Str::from(run.to_string()), dry_run }
	}

	#[test]
	fn a_purge_needs_a_terminal_and_the_run_id() {
		let runs = tempfile::tempdir().expect("runs");
		let run = lost_run(runs.path());
		let now = Some(run.timestamp_ms());
		let ask = |command: &EvidenceCommand, terminal, answer: &str| {
			let mut out = Vec::new();
			let result =
				run_with(command, runs.path(), now, terminal, &mut answer.as_bytes(), &mut out);
			(result.is_ok(), String::from_utf8(out).expect("text"))
		};
		let id = format!("{run}\n");
		let quarantine = runs.path().join(format!("{run}.quarantine"));

		let (with, without) = (ask(&purge(run, true), true, ""), ask(&purge(run, true), false, ""));
		assert!(with.0 && with == without, "a dry run says the same with and without a terminal");
		assert!(with.1.contains("deleted at once: 1 (6 bytes)"), "{}", with.1);
		assert!(!ask(&purge(run, false), false, &id).0, "no terminal");
		assert!(!ask(&purge(run, false), true, "yes\n").0, "another answer");
		assert!(!quarantine.exists(), "none of these changed anything");

		assert!(ask(&purge(run, false), true, &id).0, "control: the run id purges it");
		assert!(quarantine.exists());
		assert!(pass_lines(runs.path(), now).is_empty());
	}

	#[tokio::test]
	async fn a_command_does_not_wait_for_a_long_pass() {
		let line = || vec![Str::new_static("line")];
		assert_eq!(first_pass(Duration::from_secs(60), line).await, line(), "control");
		let (release, held) = std::sync::mpsc::channel::<()>();
		let long = move || {
			let _ = held.recv();
			line()
		};
		let found =
			tokio::time::timeout(Duration::from_secs(30), first_pass(Duration::from_millis(20), long))
				.await;
		assert_eq!(found, Ok(Vec::new()));
		drop(release);
	}

	#[test]
	fn a_report_names_the_copies_that_the_limit_does_not_cover() {
		let runs = tempfile::tempdir().expect("runs");
		assert!(pass_lines(runs.path(), clock()).is_empty(), "control: nothing to say");
		lost_run(runs.path());
		let lines = pass_lines(runs.path(), clock()).join("\n");
		assert!(lines.contains("Copies in session data are not covered yet."), "{lines}");
	}

	#[test]
	fn every_pass_reports_an_unresolved_retention_violation() {
		let runs = tempfile::tempdir().expect("runs");
		let run = lost_run(runs.path());
		let limit = run.timestamp_ms() + 30 * DAY_MS;
		let early = pass_lines(runs.path(), Some(limit - 1));
		assert!(early[0].contains("quarantined") && !early[0].contains("violation"), "{}", early[0]);
		for _ in 0..2 {
			let lines = pass_lines(runs.path(), Some(limit + 3 * DAY_MS));
			for part in [
				"error",
				&run.to_string(),
				"missing",
				"from its run id",
				"3d 0h 0m late",
				"Retention violation: 1",
				"evidence repair",
				"evidence purge",
			] {
				assert!(lines[0].contains(part), "`{part}` in: {}", lines[0]);
			}
			assert_eq!(lines[1].as_str(), COVERAGE);
		}
		fs::remove_dir_all(runs.path().join(format!("{run}.blobs"))).expect("resolve");
		let lines = pass_lines(runs.path(), Some(limit + 3 * DAY_MS));
		assert!(!lines[0].contains("violation"), "control: nothing is left: {}", lines[0]);
	}

	#[tokio::test(start_paused = true)]
	async fn a_running_process_passes_at_least_once_a_day() {
		let began = tokio::time::Instant::now();
		let now = move || Some(began.elapsed().as_millis() as u64);
		let passes = Rc::new(RefCell::new(Vec::new()));
		let seen = Rc::clone(&passes);
		let task = daily(0, now, move || seen.borrow_mut().extend(now()));
		let _ = tokio::time::timeout(Duration::from_hours(24 * 5), task).await;
		let passes = passes.borrow();
		assert!(passes.len() >= 5, "{passes:?}");
		let mut last = 0;
		for at in passes.iter() {
			assert!(at - last <= DAY_MS, "{passes:?}");
			assert!(at - last > DAY_MS / 2, "and not all the time: {passes:?}");
			last = *at;
		}
		assert!(due(DAY_MS, 0), "a clock that went back does not put it off");
		assert!(!due(0, DAY_MS / 2));
	}

	const TEXT: &str = "JUDGE-WROTE password=1 \u{1b}[31mred";

	struct Keys;

	impl KeyProvider for Keys {
		fn kind(&self) -> KeyProviderKind {
			KeyProviderKind::Headless
		}

		fn active_key(&self) -> Result<EncryptionKey, KeyError> {
			Ok(EncryptionKey::new(KeyId::new("key"), [7; 32]))
		}

		fn key(&self, _id: &KeyId) -> Result<EncryptionKey, KeyError> {
			self.active_key()
		}
	}

	/// Keys and a clock that is `days` ahead.
	fn config(days: u64) -> EvidenceConfig {
		EvidenceConfig {
			keys:    Some(Arc::new(Keys)),
			period:  Some(DAY * 30),
			clock:   Arc::new(move || clock().map(|now| now + days * DAY_MS)),
			judged:  None,
			exposed: false,
		}
	}

	/// A run of an older omp with the judge's text in its journal.
	fn old_run(runs: &Path) -> (Ulid, PathBuf) {
		old_run_in(runs, "/project")
	}

	fn old_run_in(runs: &Path, project: &str) -> (Ulid, PathBuf) {
		fs::create_dir_all(runs).expect("runs");
		let run = Ulid::generate();
		let path = runs.join(format!("{run}.{}", omp_journal::FILE_EXTENSION));
		let mut log = RunLog::create(path.clone(), RunStart {
			run:                 Str::from(run.to_string()),
			workflow:            Str::new_static("ship"),
			workflow_digest:     Str::new_static("digest"),
			input_digest:        Str::default(),
			max_attempts:        3,
			model:               Str::new_static("default"),
			model_explicit:      false,
			exec_policy:         Str::new_static("local-only"),
			exec_fallback_local: false,
			workspace_trusted:   true,
			workspace_root:      Str::new(project),
			workspace_head:      None,
			created:             Str::new_static("2026-12-29T00:00:00Z"),
			capabilities:        Vec::new(),
		})
		.expect("create");
		log.append(&RunRecord::Dispatch(PhaseDispatch {
			phase:               Str::new_static("review"),
			attempt:             1,
			inputs:              Vec::new(),
			executor:            Str::new_static("native"),
			posture:             Str::new_static("read-only/disabled/always-ask"),
			effects:             Vec::new(),
			confinement:         Some(Confinement::OmpConfined),
			unconfined_programs: Vec::new(),
			confinement_basis:   Some(omp_journal::runlog::ConfinementBasis::EffectiveCapabilities),
		}))
		.expect("dispatch");
		log.append(&RunRecord::Settle(PhaseSettle {
			phase:        Str::new_static("review"),
			attempt:      1,
			status:       SettleStatus::Rejected,
			feedback:     Str::new_static(TEXT),
			verdict:      Some(Str::new_static("reject")),
			independent:  None,
			independence: None,
			reason:       None,
			criteria:     None,
			confidence:   None,
			probability:  None,
			texts:        Vec::new(),
			facts:        None,
		}))
		.expect("settle");
		(run, path)
	}

	fn rewritten(run: Ulid, runs: &Path, days: u64, terminal: bool, answer: &str) -> (bool, String) {
		let mut out = Vec::new();
		let done = rewrite(run, runs, &config(days), terminal, &mut answer.as_bytes(), &mut out);
		(done.is_ok(), String::from_utf8(out).expect("text"))
	}

	#[test]
	fn a_rewrite_needs_a_terminal_and_the_run_id() {
		let data = tempfile::tempdir().expect("data");
		let runs = data.path().join("adw/runs");
		let (run, journal) = old_run(&runs);
		let id = format!("{run}\n");
		let before = fs::read(&journal).expect("journal");
		for (terminal, answer) in [(false, id.as_str()), (true, "yes\n"), (true, "")] {
			let (done, shown) = rewritten(run, &runs, 1, terminal, answer);
			assert!(!done && !shown.contains("JUDGE"), "{shown}");
			assert_eq!(fs::read(&journal).expect("journal"), before);
		}
		let (done, shown) = rewritten(run, &runs, 1, true, &id);
		assert!(done && shown.contains("Rewritten: 1 moved, 0 deleted"), "{shown}");
		let after = fs::read(&journal).expect("journal");
		assert!(!String::from_utf8_lossy(&after).contains("JUDGE"));
		assert!(
			rewritten(run, &runs, 1, true, "")
				.1
				.contains("holds no text"),
			"once is enough"
		);
	}

	#[test]
	fn a_pass_reports_an_old_journal_after_its_limit_and_changes_nothing() {
		let data = tempfile::tempdir().expect("data");
		let runs = data.path().join("adw/runs");
		let (run, journal) = old_run(&runs);
		let before = fs::read(&journal).expect("journal");
		let at = |days: u64| pass_lines(&runs, clock().map(|now| now + days * DAY_MS)).join("\n");
		assert!(!at(29).contains("evidence rewrite <run>"), "control: {}", at(29));
		let late = at(31);
		assert!(late.contains("Retention violation") && late.contains(&run.to_string()), "{late}");
		assert!(!late.contains("JUDGE"), "{late}");
		assert_eq!(fs::read(&journal).expect("journal"), before, "no pass rewrites it");
	}

	#[test]
	fn raw_export_needs_a_trusted_user_and_warns() {
		let dir = tempfile::tempdir().expect("dir");
		let runs = dir.path().join("data/adw/runs");
		let (run, _) = old_run(&runs);
		let id = format!("{run}\n");
		assert!(rewritten(run, &runs, 1, true, &id).0);
		let ask = |output: Option<&Path>, days, terminal, answer: &str| {
			let asked = Export { run, phase: "review", attempt: 1, output };
			let mut out = Vec::new();
			let done =
				export(&asked, &runs, &config(days), terminal, &mut answer.as_bytes(), &mut out);
			(done.is_ok(), String::from_utf8(out).expect("text"))
		};
		let events = || -> Vec<String> {
			fs::read_to_string(runs.join(format!("{run}.exports")))
				.unwrap_or_default()
				.lines()
				.map(str::to_owned)
				.collect()
		};
		for (days, terminal, answer) in
			[(1, false, id.as_str()), (1, true, "yes\n"), (31, true, id.as_str())]
		{
			let (done, shown) = ask(None, days, terminal, answer);
			assert!(!done && !shown.contains("JUDGE"), "{shown}");
		}
		assert!(events().is_empty(), "nothing left: {:?}", events());

		let (done, shown) = ask(None, 1, true, &id);
		assert!(done && shown.contains("JUDGE-WROTE password=1"), "{shown}");
		assert!(shown.contains("which OMP2 does not control"), "{shown}");
		assert!(!shown.contains('\u{1b}'), "a terminal gets no control character");
		assert_eq!(events().len(), 2, "a begin and an end");

		let inside = dir.path().join("data/copy.txt");
		assert!(!ask(Some(&inside), 1, true, &id).0 && !inside.exists());
		let outside = dir.path().join("copy.txt");
		let (done, shown) = ask(Some(&outside), 1, true, &id);
		assert!(done && !shown.contains("JUDGE"), "{shown}");
		assert!(fs::read_to_string(&outside).expect("copy").contains(TEXT));
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let mode = fs::metadata(&outside).expect("copy").permissions().mode();
			assert_eq!(mode & 0o777, 0o600);
		}
		assert!(!ask(Some(&outside), 1, true, &id).0, "it replaces no file");
		let all = events().join("\n");
		assert!(!all.contains("JUDGE") && all.contains("\"complete\":false"), "{all}");
	}

	/// A data directory where a grant counts, a project and a finished run in
	/// it. Temporary directories are open to commands, so it is in the home.
	struct Granted {
		_dir:    tempfile::TempDir,
		data:    PathBuf,
		runs:    PathBuf,
		run:     Ulid,
		journal: PathBuf,
		binding: ExportBinding,
	}

	const DETAIL: &str = "PROGRAM-PRINTED token=2";

	impl Granted {
		fn new() -> Self {
			let home = std::env::var_os("HOME").expect("test home");
			let dir = tempfile::tempdir_in(home).expect("dir");
			let root = dir.path().canonicalize().expect("root");
			let (data, project) = (root.join("data"), root.join("project"));
			fs::create_dir_all(data.join("ext")).expect("data");
			fs::create_dir_all(&project).expect("project");
			let runs = data.join("adw/runs");
			let (run, journal) = old_run_in(&runs, project.to_str().expect("utf-8"));
			let binding = ExportBinding {
				text:           WorkflowText {
					workspace:       project,
					workflow:        Str::new_static("ship"),
					workflow_digest: Str::new_static("digest"),
				},
				model:          Str::new_static("default"),
				model_explicit: false,
				exec_policy:    Str::new_static("local-only"),
				dependencies:   Some(ExportDependencies::default()),
			};
			Self { _dir: dir, data, runs, run, journal, binding }
		}

		fn grant(&self, binding: &ExportBinding, kinds: &[&'static str]) {
			GrantsFile::persist_evidence_export(
				&grants_path(&self.data),
				binding.clone(),
				kinds.iter().copied().map(Str::new_static).collect(),
				Str::new_static("output"),
				TrustChannel::Cli,
			)
			.expect("grant");
		}

		/// What `--export-evidence` does at the end of a run under `bound`.
		fn at_end(&self, to: &Path, bound: &ExportBinding, now: &ExportBinding) -> (String, String) {
			let at_end = AtEnd::new(to, Ok(bound.clone()));
			at_end
				.texts
				.lock()
				.extend([(TextKind::Feedback, TEXT), (TextKind::Detail, DETAIL)].map(
					|(kind, text)| RunText {
						phase: Str::new_static("review"),
						attempt: 1,
						kind,
						text: Str::new_static(text),
					},
				));
			let places =
				Places::new(&bound.text.workspace, &self.data, &omp_con::Ctx::builder().build());
			let mut out = Vec::new();
			let done = at_end.finish(&self.journal, &self.data, &places, Ok(now.clone()), &mut out);
			let refused = done
				.err()
				.map(|error| error.to_string())
				.unwrap_or_default();
			(refused, String::from_utf8(out).expect("text"))
		}

		fn events(&self) -> String {
			fs::read_to_string(self.runs.join(format!("{}.exports", self.run))).unwrap_or_default()
		}
	}

	/// ADR 0053 D6-G13 item 11, the authorization where there is no terminal.
	#[test]
	fn export_without_a_terminal_is_bound_to_its_authorization() {
		let w = Granted::new();
		let output = Path::new("-");
		let refuses = |to: &Path, bound: &ExportBinding, now: &ExportBinding, named: &str| {
			let before = w.events();
			let (refused, shown) = w.at_end(to, bound, now);
			assert!(refused.contains(named), "{named:?} in {refused:?}");
			assert!(!format!("{refused}{shown}").contains("JUDGE"), "{shown}");
			assert_eq!(w.events(), before, "nothing left");
		};
		refuses(output, &w.binding, &w.binding, "not authorized");

		w.grant(&w.binding, &["feedback"]);
		for _ in 0..2 {
			let (refused, shown) = w.at_end(output, &w.binding, &w.binding);
			assert!(refused.is_empty() && shown.contains("JUDGE-WROTE"), "control: {refused}");
			assert!(shown.starts_with("Not exported") && shown.contains("kind: detail"), "{shown}");
			assert!(shown.contains(WARNING) && !shown.contains(DETAIL), "{shown}");
		}
		let changed = |change: fn(&mut ExportBinding)| {
			let mut binding = w.binding.clone();
			change(&mut binding);
			binding
		};
		for (change, named) in [
			(
				(|run| run.text.workflow_digest = Str::new_static("new")) as fn(&mut ExportBinding),
				"text",
			),
			(|run| run.model = Str::new_static("new"), "model"),
			(|run| run.exec_policy = Str::new_static("remote-only"), "execution policy"),
			(
				|run| {
					run.dependencies
						.as_mut()
						.expect("known")
						.verification_policy = Some(omp_core::Hash32::sum(b"rules"));
				},
				"verification policy",
			),
		] {
			let other = changed(change);
			refuses(output, &other, &other, named);
			refuses(output, &w.binding, &other, "changed during the run");
		}
		refuses(&w.data.with_file_name("copy.txt"), &w.binding, &w.binding, "destination");

		// The command takes the values from the journal of the run.
		let command = || {
			let asked = Export { run: w.run, phase: "review", attempt: 1, output: None };
			let mut out = Vec::new();
			let done = export(&asked, &w.runs, &config(1), false, &mut io::empty(), &mut out);
			let refused = done
				.err()
				.map(|error| error.to_string())
				.unwrap_or_default();
			(refused, String::from_utf8(out).expect("text"))
		};
		let (refused, shown) = command();
		assert!(refused.is_empty() && shown.contains("JUDGE-WROTE"), "control: {refused}");
		w.grant(
			&changed(|run| {
				run.dependencies
					.as_mut()
					.expect("known")
					.verification_policy = Some(omp_core::Hash32::sum(b"rules"));
			}),
			&["feedback"],
		);
		let (refused, shown) = command();
		assert!(refused.contains("not on record") && !shown.contains("JUDGE"), "{refused}");

		w.grant(&w.binding, &["feedback"]);
		let workspace = &w.binding.text.workspace;
		GrantsFile::revoke_evidence_exports(&grants_path(&w.data), workspace, Some("ship"))
			.expect("revoke");
		refuses(output, &w.binding, &w.binding, "not authorized");
		assert!(command().0.contains("not authorized"));
	}

	/// ADR 0053 D6-G13 item 11, the export event.
	#[test]
	fn export_event_is_recorded_without_the_payload() {
		let w = Granted::new();
		w.grant(&w.binding, &["feedback", "detail"]);
		assert!(
			w.at_end(Path::new("-"), &w.binding, &w.binding)
				.0
				.is_empty()
		);
		let row = GrantsFile::read(&grants_path(&w.data))
			.expect("grants")
			.evidence_exports[0]
			.digest()
			.to_string();
		let events = w.events();
		let lines: Vec<_> = events.lines().collect();
		assert_eq!(lines.len(), 2, "a begin and an end: {events}");
		let bytes = format!("\"bytes\":{}", TEXT.len() + DETAIL.len());
		for part in [
			"\"event\":\"begin\"",
			"\"phase\":\"review\"",
			"\"attempt\":1",
			"\"feedback\",\"detail\"",
			"\"texts\":2",
			&bytes,
			"\"destination\":\"output\"",
			&row,
			"managed-by-destination",
		] {
			assert!(lines[0].contains(part), "{part} in {}", lines[0]);
		}
		assert!(lines[1].contains("\"complete\":true"), "{}", lines[1]);
		for text in [TEXT, DETAIL] {
			let digest = omp_core::Hash32::sum(text).to_string();
			let hex = digest.trim_start_matches("sha256:");
			assert!(!events.contains(hex), "no hash of a text: {events}");
		}
		assert!(!events.contains("JUDGE") && !events.contains("PROGRAM"), "{events}");

		assert!(rewritten(w.run, &w.runs, 1, true, &format!("{}\n", w.run)).0, "evidence to purge");
		let purged = Cleaner::new(&w.runs, clock()).act(w.run, Action::Purge, true);
		assert!(purged.is_ok(), "{purged:?}");
		assert_eq!(w.events(), events, "a purge keeps it");

		// Without a record nothing leaves.
		let path = w.runs.join(format!("{}.exports", w.run));
		fs::remove_file(&path).expect("remove");
		fs::create_dir(&path).expect("a directory in its place");
		let (refused, shown) = w.at_end(Path::new("-"), &w.binding, &w.binding);
		assert!(!refused.is_empty() && !shown.contains("JUDGE"), "{shown}");
	}
}
