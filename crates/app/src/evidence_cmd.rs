//! Cleanup of the evidence of ADW runs: the pass at every start and at least
//! once a day, and the commands a person runs (ADR 0053 D6-G13, items 8 and 9).
//!
//! A pass belongs to the process and not to the command. Whatever it finds or
//! cannot do, it stops no command and changes no exit status.

use std::{
	io::{self, BufRead, IsTerminal as _, Write},
	path::Path,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use miette::{IntoDiagnostic as _, miette};
use omp_core::{Str, Ulid, sf};
use omp_journal::{
	cleanup::{Action, ActionReport, Cleaner, Finding, RunReport},
	retention::{LimitSource, ReleaseLimit},
};

use crate::cli::EvidenceCommand;

const DAY: Duration = Duration::from_hours(24);
/// How often a running process asks the clock whether a pass is due. A long
/// timer can stand still while the machine sleeps.
const TICK: Duration = Duration::from_mins(10);
const COVERAGE: &str = "This limit covers the run's own evidence store. Copies in session data \
                        and text in run journals are not covered yet.";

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
	run_with(
		command,
		&omp_envd::tool_url::runs_dir(&data_dir),
		clock(),
		terminal,
		&mut io::stdin().lock(),
		&mut io::stdout().lock(),
	)
}

fn run_with(
	command: &EvidenceCommand,
	runs: &Path,
	now_ms: Option<u64>,
	terminal: bool,
	input: &mut impl BufRead,
	out: &mut impl Write,
) -> miette::Result<()> {
	let (run, action, dry_run) = match command {
		EvidenceCommand::Repair { run } => (run, Action::Repair, false),
		EvidenceCommand::Purge { run, dry_run } => (run, Action::Purge, *dry_run),
		EvidenceCommand::Shorten { run, days, dry_run } => {
			(run, Action::Shorten { days: *days }, *dry_run)
		},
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

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, fs, rc::Rc};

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
}
