//! Background jobs above the limit: each waits for its turn, however long that
//! takes, and only those that could block a thread count.

use std::{fs, path::Path, time::Duration};

use tokio::time;

use super::{
	background_thread_tests::{Pause, limits},
	*,
};

const TIME_LIMIT: Duration = Duration::from_secs(20);

/// Waits for an hour, without blocking.
#[derive(clap::Parser)]
struct Nap {}

impl builtins::Command for Nap {
	type Error = crate::Error;

	async fn execute<SE: crate::ShellExtensions>(
		&self,
		_context: ExecutionContext<'_, SE>,
	) -> Result<ExecutionResult, Self::Error> {
		time::sleep(Duration::from_secs(3600)).await;
		Ok(ExecutionResult::success())
	}
}

/// Stands for a builtin that runs the command in its arguments.
#[derive(clap::Parser)]
struct Wrapper {
	#[arg(allow_hyphen_values = true)]
	_args: Vec<String>,
}

impl builtins::Command for Wrapper {
	type Error = crate::Error;

	async fn execute<SE: crate::ShellExtensions>(
		&self,
		context: ExecutionContext<'_, SE>,
	) -> Result<ExecutionResult, Self::Error> {
		context.cancel_token().expect("a token").cancelled().await;
		Ok(ExecutionResult::success())
	}
}

fn note(running: usize, waiting: usize) -> String {
	std::format!(
		"note: background jobs: {running} running, {waiting} waiting until others end; if all that \
		 run wait for those, only a cancel ends this\n"
	)
}

/// Waits until `is_so`, which a job brings about once it has started.
pub(super) async fn until(is_so: impl Fn() -> bool) -> Result<(), time::error::Elapsed> {
	time::timeout(TIME_LIMIT, async {
		while !is_so() {
			time::sleep(Duration::from_millis(1)).await;
		}
	})
	.await
}

/// A session in `dir` with room for `jobs` jobs, and the parameters of a run.
pub(super) async fn session(
	dir: &Path,
	jobs: usize,
) -> crate::TestResult<(Shell, ExecutionParameters, CancellationToken)> {
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	shell.register_builtin("nap", builtins::builtin::<Nap, _>());
	shell.register_builtin("pause", builtins::builtin::<Pause, _>().never_blocks());
	shell.job_limits = limits(jobs, Duration::from_secs(15)).of_jobs();
	shell.set_working_dir(dir)?;
	let run = CancellationToken::new();
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_cancel_token(run.clone());
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_fd(OpenFiles::STDERR_FD, fs::File::create(dir.join("err"))?.into());
	Ok((shell, params, run))
}

pub(super) async fn run(
	shell: &mut Shell,
	params: &ExecutionParameters,
	script: &str,
) -> Result<ExecutionResult, crate::Error> {
	let source = SourceInfo::from("(job queue test)");
	shell.run_string(script, &source, params).await
}

/// The jobs before it take an hour each, by a clock that jumps ahead when all
/// wait. The last one still runs, and `wait` waits for it.
#[tokio::test(start_paused = true)]
async fn a_queued_job_runs_however_long_the_others_take() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let start = time::Instant::now();
	let script = "{ nap; echo one >>out; } & { nap; echo two >>out; } & { echo three >>out; } &
		wait";
	let result = run(&mut shell, &params, script).await?;
	assert!(result.is_success());
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "one\ntwo\nthree\n");
	// Told once, though the last one waits for two hours.
	assert_eq!(fs::read_to_string(dir.path().join("err"))?, note(1, 2));
	assert!(start.elapsed() >= Duration::from_secs(7200), "{:?}", start.elapsed());
	Ok(())
}

/// Whoever waits hears of it once, and again when jobs wait another time.
#[tokio::test(start_paused = true)]
async fn each_queue_is_told_of_once() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let script = "{ nap; } & { :; } & { :; } & wait; { nap; } & { :; } & wait";
	assert!(run(&mut shell, &params, script).await?.is_success());
	assert_eq!(fs::read_to_string(dir.path().join("err"))?, note(1, 2) + &note(1, 1));
	Ok(())
}

/// When all that run wait for one that cannot start, that one fails and says
/// why, and the others go on.
#[tokio::test(start_paused = true)]
async fn a_job_that_all_others_wait_for_is_refused() -> crate::TestResult<()> {
	for (script, expected) in [
		(
			"{ { { echo never >>out; } & wait %1; echo \"inner $?\" >>out; } &
			wait %1; echo \"outer $?\" >>out; } & wait",
			["inner 1", "outer 0"].as_slice(),
		),
		(
			"for i in 1 2; do
				{ : >up$i; while [[ ! -e up1 || ! -e up2 ]]; do :; done
				{ :; } & wait %1; echo \"status $?\" >>out; } &
			done; wait",
			&["status 0", "status 1"],
		),
	] {
		let dir = tempfile::tempdir()?;
		let (mut shell, params, _) = session(dir.path(), 2).await?;
		run(&mut shell, &params, script).await?;
		let out = fs::read_to_string(dir.path().join("out"))?;
		let mut lines: Vec<_> = out.lines().collect();
		lines.sort_unstable();
		assert_eq!(lines, expected, "{script}");
		let err = fs::read_to_string(dir.path().join("err"))?;
		let refused = "error: cannot start another background job: 2 are running\n";
		assert_eq!(err.matches(refused).count(), 1, "{script}: {err}");
	}
	Ok(())
}

/// As long as one of them can end by itself, nothing is refused.
#[tokio::test(start_paused = true)]
async fn a_job_that_can_start_later_is_not_refused() -> crate::TestResult<()> {
	let waits = "{ : >up; { :; } & wait %1; echo \"status $?\" >>out; } &";
	for other in [
		"nap",
		"nap & wait",
		"/bin/sleep 0.2 & wait",
		"{ nap; } | { nap; }",
		"while [[ ! -e up ]]; do :; done; wait",
	] {
		let dir = tempfile::tempdir()?;
		let (mut shell, params, _) = session(dir.path(), 2).await?;
		shell.register_builtin("nap", builtins::builtin::<Nap, _>().never_blocks());
		let script = std::format!("{{ {other}; }} & {waits} wait");
		run(&mut shell, &params, &script).await?;
		assert_eq!(fs::read_to_string(dir.path().join("out"))?, "status 0\n", "{other}");
		let err = fs::read_to_string(dir.path().join("err"))?;
		assert!(!err.contains("error"), "{other}: {err}");
	}
	Ok(())
}

/// A cancelled run takes its jobs out of the queue at once: nobody gives a slot
/// back here.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_leaves_the_queue() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, cancel) = session(dir.path(), 1).await?;
	let held = shell.job_limits.clone().take().await?;
	run(&mut shell, &params, "{ : >ran; } &").await?;
	cancel.cancel();
	let waited = time::timeout(TIME_LIMIT, shell.jobs_mut().wait_all()).await?;
	assert!(waited.is_err_and(|error| matches!(error.kind(), ErrorKind::Interrupted)));
	assert_eq!(shell.job_limits.taken(), 1);
	drop(held);
	assert_eq!(shell.job_limits.taken(), 0);
	assert!(!dir.path().join("ran").exists());
	Ok(())
}

/// `jobs`, `$!` and `wait %n` make no difference between a job that runs and
/// one in the queue.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_job_is_a_job_like_any_other() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let script = "/usr/bin/mkfifo p; exec 3<>p
		{ read -r a <&3; } & first=$!; { echo ran >out; } & second=$!
		jobs >jobs; echo \"[$first] [$second]\" >pids";
	assert!(run(&mut shell, &params, script).await?.is_success());
	let jobs = fs::read_to_string(dir.path().join("jobs"))?;
	assert_eq!(jobs.lines().filter(|line| line.contains("Running")).count(), 2, "{jobs}");
	let pids = fs::read_to_string(dir.path().join("pids"))?;
	let (first, second) = pids.trim_end().split_once(' ').ok_or("two")?;
	assert_eq!(first, second);
	assert!(!dir.path().join("out").exists());

	let mut pipe = fs::File::options()
		.read(true)
		.write(true)
		.open(dir.path().join("p"))?;
	pipe.write_all(b"go\n")?;
	let wait = "wait %2; echo \"status $?\" >>out";
	time::timeout(TIME_LIMIT, run(&mut shell, &params, wait)).await??;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "ran\nstatus 0\n");
	Ok(())
}

/// The slots that each of these holds while it runs.
#[tokio::test(flavor = "multi_thread")]
async fn only_jobs_that_can_block_take_a_slot() -> crate::TestResult<()> {
	let wraps = |args: &[&str]| (args.len() > 1).then_some(1);
	for (taken, job) in [
		(0, "pause"),
		(0, "A=1 pause"),
		(0, "pause >log 2>&1"),
		(0, "/bin/sleep 60"),
		(0, "A=1 /bin/sleep 60 >log"),
		(0, "/bin/cat <q"),
		(0, "wrapper 5 /bin/sleep 60 $HOME"),
		(0, "A=1 wrapper 5 pause >log"),
		(1, "wrapper"),
		(1, "wrapper 5 nap"),
		(1, "wrapper 5 $PWD"),
		(1, "wrapper $PWD /bin/sleep"),
		(1, "wrapper 5 if"),
		(1, "wrapper 5 'pause'"),
		(1, "f() { pause; }; wrapper 5 f"),
		(1, "{ pause; }"),
		(1, "pause && :"),
		(1, "pause | pause"),
		(1, "! pause"),
		(1, "name=pause; $name"),
		(1, "f() { pause; }; f"),
		(1, "pause() { { command pause; }; }; pause"),
	] {
		let dir = tempfile::tempdir()?;
		let (mut shell, params, _) = session(dir.path(), 1).await?;
		let wrapper = builtins::builtin::<Wrapper, _>().wraps_command(wraps);
		shell.register_builtin("wrapper", wrapper);
		// Without a slot of its own, the first job leaves the only one to the next.
		let next = if taken == 0 { "{ :; } & wait %2" } else { "" };
		let script = std::format!("/usr/bin/mkfifo q; {job} &\n{next}");
		time::timeout(TIME_LIMIT, run(&mut shell, &params, &script))
			.await
			.map_err(|_| std::format!("{job} takes a slot"))??;
		if taken == 1 {
			until(|| shell.job_limits.taken() == 1)
				.await
				.map_err(|_| std::format!("{job} takes no slot"))?;
		}
	}
	Ok(())
}

/// But whoever reads from it does not wait for ever: it is refused, and empty.
#[tokio::test(start_paused = true)]
async fn a_substitution_that_exec_keeps_is_refused_in_the_end() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	run(&mut shell, &params, "exec 4< <(nap) 5< <(nap)").await?;
	let refused = "cannot start another background job: 1 are running";
	time::sleep(Duration::from_secs(16)).await;
	until(|| fs::read_to_string(dir.path().join("err")).is_ok_and(|err| err.contains(refused)))
		.await?;
	Ok(())
}

/// What `exec` keeps for the rest of the session leaves the slots to the
/// pipelines. Any other substitution is part of a command, as a stage is.
#[tokio::test(flavor = "multi_thread")]
async fn a_substitution_that_exec_keeps_counts_as_a_job() -> crate::TestResult<()> {
	for (jobs, stages, script) in [
		(1, 0, "exec 4> >(/bin/cat)"),
		(2, 0, "exec 4> >(/bin/cat) 5> >(/bin/cat)"),
		(0, 1, "/bin/sleep 60 4> >(/bin/cat) &"),
	] {
		let dir = tempfile::tempdir()?;
		let (mut shell, params, _) = session(dir.path(), 9).await?;
		shell.stage_limits = limits(9, TIME_LIMIT);
		run(&mut shell, &params, script).await?;
		until(|| shell.job_limits.taken() + shell.stage_limits.taken() == jobs + stages).await?;
		assert_eq!(shell.job_limits.taken(), jobs, "{script}");
	}
	Ok(())
}
