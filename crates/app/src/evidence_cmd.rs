//! Cleanup of the evidence of ADW runs: the pass at every start and at least
//! once a day, and the commands a person runs (ADR 0053 D6-G13, items 8 and 9).
//!
//! A pass belongs to the process and not to the command. Whatever it finds or
//! cannot do, it stops no command and changes no exit status.

use std::{
	fs,
	io::{self, BufRead, IsTerminal as _, Write},
	path::Path,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use miette::{IntoDiagnostic as _, miette};
use omp_core::{Str, Ulid, sf};
use omp_driver::adw::{
	key_provider::evidence_key_provider,
	legacy,
	texts::{EvidenceConfig, evidence_period},
};
use omp_journal::{
	cleanup::{
		Action, ActionReport, Cleaner, ExportAuthorization, ExportEvent, ExternalRetention, Finding,
		RunReport,
	},
	evidence::TextKind,
	retention::{LimitSource, ReleaseLimit},
};

use crate::cli::EvidenceCommand;

const DAY: Duration = Duration::from_hours(24);
/// How often a running process asks the clock whether a pass is due. A long
/// timer can stand still while the machine sleeps.
const TICK: Duration = Duration::from_mins(10);
const COVERAGE: &str = "This limit covers the run's own evidence store. Text that an older omp \
                        wrote into a run journal stays until `omp adw evidence rewrite`, and \
                        copies that a model provider or a delegated program keeps are not covered.";

fn clock() -> Option<u64> {
	let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
	u64::try_from(elapsed.as_millis()).ok()
}

/// Runs the pass of this start and keeps a daily one going in the background.
pub async fn at_start() {
	let Ok(data_dir) = omp_core::dirs::data_dir(None) else {
		return;
	};
	let runs = omp_envd::tool_url::runs_dir(&data_dir);
	let first = runs.clone();
	let found = tokio::task::spawn_blocking(move || pass_lines(&first, clock())).await;
	for line in found.unwrap_or_default() {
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
		keys:   evidence_key_provider(),
		period: evidence_period(&con),
		clock:  std::sync::Arc::new(clock),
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
		return Err(miette!(
			"this needs your own answer: run the command in a terminal. omp has no authorization \
			 that could replace it yet"
		));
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

const WARNING: &str = "WARNING: This text is not checked for secrets. Outside its own store omp \
                       cannot limit or delete it. A CI system keeps logs and artifacts under its \
                       own rules, which OMP2 does not control.";

/// Which texts leave and where they go.
struct Export<'a> {
	run:     Ulid,
	phase:   &'a str,
	attempt: u32,
	output:  Option<&'a Path>,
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
	for text in &found {
		let kind: &str = text.kind.into();
		match &text.text {
			Ok(body) => {
				writeln!(out, "{kind}: {} bytes", body.len()).into_diagnostic()?;
				texts.push((text.kind, kind, body.as_str()));
			},
			Err(state) => writeln!(out, "{kind}: {state}").into_diagnostic()?,
		}
	}
	if texts.is_empty() {
		return Err(miette!("none of these texts can be read"));
	}
	if let Some(path) = output {
		outside_data_dir(path, runs)?;
	}
	writeln!(out, "{WARNING}").into_diagnostic()?;
	confirm(run, terminal, input, out)?;

	let cleaner = Cleaner::new(runs, (config.clock)());
	let at_ms = || (config.clock)().unwrap_or(0);
	// On the disk before the first byte leaves, or nothing leaves.
	cleaner
		.exported(run, &ExportEvent::Begin {
			at_ms: at_ms(),
			phase: Str::new(phase),
			attempt,
			kinds: texts.iter().map(|(kind, ..)| *kind).collect(),
			texts: texts.len(),
			bytes: texts.iter().map(|(.., text)| text.len() as u64).sum(),
			destination: output
				.map_or_else(|| Str::new_static("terminal"), |path| sf!("file {}", path.display())),
			authorization: ExportAuthorization::Terminal,
			retention: ExternalRetention::ManagedByDestination,
		})
		.into_diagnostic()?;
	let written = match output {
		None => write_texts(&texts, true, out),
		Some(path) => create_private(path).and_then(|mut file| {
			write_texts(&texts, false, &mut file)?;
			file.sync_all()
		}),
	};
	cleaner
		.exported(run, &ExportEvent::End { at_ms: at_ms(), complete: written.is_ok() })
		.into_diagnostic()?;
	written.into_diagnostic()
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
fn write_texts(
	texts: &[(TextKind, &str, &str)],
	terminal: bool,
	out: &mut impl Write,
) -> io::Result<()> {
	writeln!(out, "{WARNING}")?;
	for (_, kind, text) in texts {
		writeln!(out, "\n--- {kind} ---")?;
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
fn outside_data_dir(path: &Path, runs: &Path) -> miette::Result<()> {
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
	use std::{cell::RefCell, fs, path::PathBuf, rc::Rc, sync::Arc};

	use omp_ai::auth::{KeyError, KeyId, key::EncryptionKey};
	use omp_driver::adw::key_provider::{KeyProvider, KeyProviderKind};
	use omp_journal::runlog::{
		Confinement, PhaseDispatch, PhaseSettle, RunLog, RunRecord, RunStart, SettleStatus,
	};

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
			keys:   Some(Arc::new(Keys)),
			period: Some(DAY * 30),
			clock:  Arc::new(move || clock().map(|now| now + days * DAY_MS)),
		}
	}

	/// A run of an older omp with the judge's text in its journal.
	fn old_run(runs: &Path) -> (Ulid, PathBuf) {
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
			workspace_root:      Str::new_static("/project"),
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
	fn raw_text_leaves_only_after_the_answer_of_a_person() {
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
}
