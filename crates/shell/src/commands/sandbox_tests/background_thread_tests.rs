//! Background jobs, process substitutions and coprocesses: a builtin that waits
//! in one of them keeps nothing else from running, and none of them outlives
//! its session.

use std::{
	fs,
	io::{self, Read as _},
	path::Path,
	sync::mpsc,
	thread,
	time::Duration,
};

use tokio::time;

use super::*;
use crate::stages::{self, StageSlots};

/// Every script here ends by construction, so one that takes this long hangs.
const TIME_LIMIT: Duration = Duration::from_secs(20);

/// Runs `script` in a new directory on a runtime with a single worker, and
/// returns what it wrote to the file `out`. A run that hangs is an error.
///
/// Each script starts a program after the part that reads: while the shell
/// waits for it, the only worker is free to run that part, which would then
/// block it for good.
pub(super) fn output_on_one_worker(script: &str) -> crate::TestResult<String> {
	let dir = tempfile::tempdir()?;
	let (sender, receiver) = mpsc::channel();
	let (text, path) = (script.to_owned(), dir.path().to_path_buf());
	// A thread that can be left behind when it hangs.
	thread::spawn(move || {
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.expect("runtime");
		let ran = runtime
			.block_on(try_fd_script(&text, &path, None, false))
			.map_err(|error| error.to_string());
		let _ = sender.send(ran);
	});
	let (success, stderr) = receiver
		.recv_timeout(TIME_LIMIT)
		.map_err(|error| std::format!("{script}: {error}"))??;
	assert!(success, "{script}: {stderr}");
	Ok(fs::read_to_string(dir.path().join("out"))?)
}

#[test]
fn a_reading_job_leaves_the_script_running() -> crate::TestResult<()> {
	let fed = "/usr/bin/mkfifo p; exec 3<>p
		{ read -r a <&3; echo \"got $a\" >out; } &
		/bin/echo; echo fed >&3; wait";
	assert_eq!(output_on_one_worker(fed)?, "got fed\n");

	let ended = "/usr/bin/mkfifo p; exec 3<>p 4<p
		{ exec 3>&-; read -r a <&4; echo \"status $?\" >out; } &
		/bin/echo; exec 3>&-; wait";
	assert_eq!(output_on_one_worker(ended)?, "status 1\n");
	Ok(())
}

#[test]
fn a_reading_input_substitution_leaves_the_script_running() -> crate::TestResult<()> {
	let script = "/usr/bin/mkfifo p; exec 3<>p
		exec 4< <(read -r a <&3; echo \"got $a\")
		/bin/echo; echo fed >&3; read -r b <&4; echo \"$b\" >out";
	assert_eq!(output_on_one_worker(script)?, "got fed\n");
	Ok(())
}

#[test]
fn a_reading_output_substitution_leaves_the_script_running() -> crate::TestResult<()> {
	let fed = "/usr/bin/mkfifo p; exec 3<>p
		exec 4> >(read -r a; echo \"got $a\" >out; echo done >&3)
		/bin/echo; echo fed >&4; read -r b <&3";
	assert_eq!(output_on_one_worker(fed)?, "got fed\n");

	let ended = "/usr/bin/mkfifo p; exec 3<>p
		exec 4> >(read -r a; echo \"status $?\" >out; echo done >&3)
		/bin/echo; exec 4>&-; read -r b <&3";
	assert_eq!(output_on_one_worker(ended)?, "status 1\n");
	Ok(())
}

#[test]
fn a_reading_coprocess_leaves_the_script_running() -> crate::TestResult<()> {
	let fed = "coproc { read -r a; echo \"got $a\"; }
		/bin/echo; echo fed >&${COPROC[1]}
		read -r b <&${COPROC[0]}; echo \"$b\" >out";
	assert_eq!(output_on_one_worker(fed)?, "got fed\n");

	let ended = "coproc { read -r a; echo \"status $?\" >out; }
		/bin/echo; eval \"exec ${COPROC[1]}>&-\"; wait";
	assert_eq!(output_on_one_worker(ended)?, "status 1\n");
	Ok(())
}

/// A session in `dir` that ran a script, and the reading end of the pipe that
/// the script had as descriptor 8.
struct Session {
	shell: Shell,
	/// The token of the run of the script.
	run:   CancellationToken,
	held:  mpsc::Receiver<io::Result<usize>>,
}

/// The error of a job is reported once, and the job is gone then: the next
/// `wait` finds nothing to wait for.
#[test]
fn a_failed_job_can_be_waited_for_again() -> crate::TestResult<()> {
	let script = "{ /bin/echo <missing; } &
		wait
		wait
		echo \"status $?\" >out";
	assert_eq!(output_on_one_worker(script)?, "status 0\n");
	Ok(())
}

/// What a test needs to end what a session left running.
struct Ending {
	shell: Shell,
	run:   CancellationToken,
}

impl Session {
	/// Waits until nothing holds descriptor 8 any more.
	async fn nothing_left(held: mpsc::Receiver<io::Result<usize>>) -> crate::TestResult<()> {
		let end = tokio::task::spawn_blocking(move || held.recv_timeout(TIME_LIMIT)).await?;
		assert_eq!(end??, 0);
		Ok(())
	}
}

/// Runs `script` to its end. What it leaves running keeps descriptor 8 open.
async fn session_after(script: &str, dir: &Path) -> crate::TestResult<Session> {
	limited_session_after(script, dir, None).await
}

/// The same in a session with the given limits on jobs and on stages.
async fn limited_session_after(
	script: &str,
	dir: &Path,
	limits: Option<(StageLimits, StageLimits)>,
) -> crate::TestResult<Session> {
	let (mut reader, writer) = io::pipe()?;
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	if let Some((jobs, stages)) = limits {
		shell.job_limits = jobs;
		shell.stage_limits = stages;
	}
	shell.set_working_dir(dir)?;
	let run = CancellationToken::new();
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_cancel_token(run.clone());
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_fd(8, writer.into());
	let result = time::timeout(
		TIME_LIMIT,
		shell.run_string(script, &SourceInfo::from("(session test)"), &params),
	)
	.await??;
	assert!(result.is_success(), "{script}");
	// As envd does, because a bare `exec` keeps the files of the run.
	shell.release_run_files(&params);
	drop(params);
	let (sender, held) = mpsc::channel();
	thread::spawn(move || {
		let mut byte = [0];
		let _ = sender.send(reader.read(&mut byte));
	});
	Ok(Session { shell, run, held })
}

/// Each of these waits in a builtin for input that never comes. `started` shows
/// that it does so when the script ends.
const WAITING: &[(&str, &str)] = &[
	("job", "{ : >started; read -r a <&3; } &"),
	("job in a job", "{ { : >started; read -r a <&3; } & wait; } &"),
	("pipeline in a job", "{ { : >started; read -r a <&3; } | read -r b; } &"),
	("substitution in a job", "{ s=$(: >started; read -r a <&3); } &"),
	("input substitution", "exec 4< <(: >started; read -r a <&3)"),
	("output substitution", "exec 4> >(: >started; read -r a <&3)"),
	("left by a job", "{ : > >(: >started; read -r a <&3); } & wait"),
	("left by a subshell", "(: > >(: >started; read -r a <&3))"),
	("coprocess", "coproc { : >started; read -r a <&3; }"),
	("open to write", "/usr/bin/mkfifo q; { : >started; echo x >q; } &"),
	("open to read", "/usr/bin/mkfifo q; { : >started; read -r a <q; } &"),
	("open for a program", "/usr/bin/mkfifo q; { : >started; } & /bin/cat <q &"),
	("open for a script", "/usr/bin/mkfifo q; { : >started; . ./q; } &"),
];

/// What a script leaves waiting stays when the script ends, and is gone, with
/// its thread and its descriptors, once the session is.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_waits_outlives_its_session() -> crate::TestResult<()> {
	what_waits_ends_with(|session| drop(session.shell)).await
}

/// The same when the run of the script is cancelled and the session stays.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_waits_outlives_a_cancelled_run() -> crate::TestResult<()> {
	let mut sessions = Vec::new();
	what_waits_ends_with(|session| {
		session.run.cancel();
		sessions.push(session.shell);
	})
	.await
}

/// The same when the session ends before the runtime has had a turn. The shell
/// does not yield between the start of each and its end, and there is only one
/// worker.
#[tokio::test]
async fn nothing_outlives_a_session_that_ends_at_once() -> crate::TestResult<()> {
	for (what, start) in WAITING {
		// These wait for something of their own first.
		if start.ends_with("wait") || start.starts_with('(') {
			continue;
		}
		let dir = tempfile::tempdir()?;
		let script = std::format!(
			"/usr/bin/mkfifo p; exec 3<>p
			{start}
			while [[ ! -e started ]]; do :; done"
		);
		let Session { shell, held, .. } = session_after(&script, dir.path()).await?;
		drop(shell);
		Session::nothing_left(held)
			.await
			.map_err(|error| std::format!("{what}: {error}"))?;
	}
	Ok(())
}

async fn what_waits_ends_with(mut ending: impl FnMut(Ending)) -> crate::TestResult<()> {
	for (what, start) in WAITING {
		let dir = tempfile::tempdir()?;
		let script = std::format!(
			"/usr/bin/mkfifo p; exec 3<>p
			{start}
			while [[ ! -e started ]]; do /bin/sleep 0.01; done"
		);
		let Session { shell, run, held } = session_after(&script, dir.path()).await?;
		assert!(matches!(held.try_recv(), Err(mpsc::TryRecvError::Empty)), "{what} ended early");
		ending(Ending { shell, run });
		Session::nothing_left(held)
			.await
			.map_err(|error| std::format!("{what}: {error}"))?;
	}
	Ok(())
}

/// A disowned job is no longer the session's to end.
#[tokio::test(flavor = "multi_thread")]
async fn a_disowned_job_goes_on_after_its_session() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let script = "/usr/bin/mkfifo p; exec 3<>p
		{ read -r a <&3; read -r b < <(read -r c <&3; echo \"$c\"); echo \"$a $b\" >out; } &
		disown";
	let Session { shell, held, .. } = session_after(script, dir.path()).await?;
	let mut input = fs::File::options()
		.read(true)
		.write(true)
		.open(dir.path().join("p"))?;
	drop(shell);
	io::Write::write_all(&mut input, b"one\ntwo\n")?;
	Session::nothing_left(held).await?;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "one two\n");
	Ok(())
}

pub(super) fn limits(session: usize, patience: Duration) -> StageLimits {
	StageLimits::new(session, Arc::new(StageSlots::new(100)), patience)
}

/// Jobs that never end take nothing from the pipelines. One more than there is
/// room for waits, however long, and runs once another one ends.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_jobs_leave_room_for_pipelines() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let script = "/usr/bin/mkfifo p q; exec 3<>p 5<>q 2>err
		{ : >one; read -r a <&3; } &
		coproc { : >two; read -r a <&5; }
		while [[ ! -e one || ! -e two ]]; do /bin/sleep 0.01; done
		{ echo piped; } | { read -r a; echo \"$a\" >out; }
		{ : >three; } &
		jobs >jobs";
	let jobs = limits(2, Duration::from_millis(100)).of_jobs();
	let stages = limits(2, TIME_LIMIT);
	let mut session = limited_session_after(script, dir.path(), Some((jobs, stages))).await?;
	let errors = fs::read_to_string(dir.path().join("err"))?;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "piped\n", "{errors}");
	assert_eq!(errors, "");
	let jobs = fs::read_to_string(dir.path().join("jobs"))?;
	assert_eq!(jobs.lines().filter(|line| line.contains("Running")).count(), 3, "{jobs}");
	assert!(!dir.path().join("three").exists());

	let mut pipe = fs::File::options()
		.read(true)
		.write(true)
		.open(dir.path().join("p"))?;
	io::Write::write_all(&mut pipe, b"go\n")?;
	let params = session.shell.default_exec_params();
	let source = SourceInfo::from("(wait)");
	let wait = session.shell.run_string("wait %3", &source, &params);
	assert!(time::timeout(TIME_LIMIT, wait).await??.is_success());
	assert!(dir.path().join("three").exists());
	drop(session.shell);
	Session::nothing_left(session.held).await
}

/// More short jobs at once than there is room for all run.
#[tokio::test(flavor = "multi_thread")]
async fn jobs_above_the_limit_wait_their_turn() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let script = "for i in {1..40}; do { /bin/sleep 0.02; echo $i >>out; } & done; wait";
	let all = Some((limits(3, TIME_LIMIT).of_jobs(), limits(1, TIME_LIMIT)));
	limited_session_after(script, dir.path(), all).await?;
	let mut lines: Vec<u32> = fs::read_to_string(dir.path().join("out"))?
		.lines()
		.map(str::parse)
		.collect::<Result<_, _>>()?;
	lines.sort_unstable();
	assert_eq!(lines, (1..=40).collect::<Vec<_>>());
	Ok(())
}

/// Waits until it is cancelled, without blocking.
#[derive(clap::Parser)]
pub(super) struct Pause {}

impl builtins::Command for Pause {
	type Error = crate::Error;

	async fn execute<SE: crate::ShellExtensions>(
		&self,
		context: ExecutionContext<'_, SE>,
	) -> Result<ExecutionResult, Self::Error> {
		context.cancel_token().expect("a token").cancelled().await;
		Ok(ExecutionResult::success())
	}
}

/// A job that is one program, or one builtin that never blocks, takes no thread
/// and no place from the others. What could block does.
#[tokio::test(flavor = "multi_thread")]
async fn jobs_that_never_block_are_not_limited() -> crate::TestResult<()> {
	let run = async |script: &str| -> crate::TestResult<(String, bool, bool)> {
		let dir = tempfile::tempdir()?;
		let (mut reader, writer) = io::pipe()?;
		let mut shell: Shell = Shell::builder()
			.builtins(builtins::default_builtins())
			.build()
			.await?;
		shell.register_builtin("pause", builtins::builtin::<Pause, _>().never_blocks());
		shell.job_limits = limits(1, Duration::from_millis(100)).of_jobs();
		shell.set_working_dir(dir.path())?;
		let mut params = shell.default_exec_params();
		params.set_protect_host_process(true);
		params.set_cancel_token(CancellationToken::new());
		params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
		params.set_fd(8, writer.into());
		let source = SourceInfo::from("(job place test)");
		time::timeout(TIME_LIMIT, shell.run_string(script, &source, &params)).await??;
		drop(params);
		// A job asks for its slot before `&` returns. Whether it has one shows in
		// the slots: the queue only learns it from the job's first turn. And `last`
		// is looked for afterwards, so a job that got one and ended is seen too.
		let queued = shell
			.job_limits
			.jobs()
			.is_some_and(|jobs| jobs.len() > shell.job_limits.taken());
		let errors = fs::read_to_string(dir.path().join("err"))?;
		let last = dir.path().join("last").exists();
		// They end with the session all the same.
		drop(shell);
		let (sender, held) = mpsc::channel();
		thread::spawn(move || sender.send(reader.read(&mut [0])));
		Session::nothing_left(held).await?;
		Ok((errors, last, queued))
	};

	let free = "exec 2>err; for i in {1..20}; do
			pause & A=1 pause & pause 9</dev/null & /bin/sleep 60 & A=1 /bin/sleep 60 &
		done
		{ : >last; } & wait %101";
	assert_eq!(run(free).await?, (String::new(), true, false));

	// These take the only slot, so the next job stays in the queue.
	for job in [
		"{ pause; }",
		"pause && :",
		"f() { pause; }; f",
		"pause() { read -r a < <(/bin/sleep 60); }; pause",
	] {
		let script = std::format!("exec 2>err; {job} & {{ : >last; }} &");
		assert_eq!(run(&script).await?, (String::new(), false, true), "{job}");
	}
	Ok(())
}

/// A substitution that is refused says why, and is empty for its command.
#[tokio::test(flavor = "multi_thread")]
async fn a_substitution_above_the_limit_is_refused() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let script = "/usr/bin/mkfifo p; exec 3<>p 2>err
		{ read -r a < <(: >one; read -r a <&3); } &
		while [[ ! -e one ]]; do /bin/sleep 0.01; done
		read -r b < <(echo never); echo \"status $? [$b]\" >out";
	let all = Some((limits(1, TIME_LIMIT).of_jobs(), limits(1, Duration::from_millis(100))));
	let session = limited_session_after(script, dir.path(), all).await?;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "status 1 []\n");
	assert_eq!(
		fs::read_to_string(dir.path().join("err"))?,
		"error: cannot start another pipeline stage: 1 are running\n"
	);
	drop(session.shell);
	Session::nothing_left(session.held).await
}

/// All limits together leave room for the threads of the runtime on a Mac that
/// allows 2048.
#[test]
fn the_limits_leave_threads_for_the_runtime() {
	const { assert!(stages::PROCESS_LIMIT + stages::PROCESS_JOB_LIMIT <= 1536) };
	const { assert!(stages::SESSION_JOB_LIMIT * 2 <= stages::PROCESS_JOB_LIMIT) };
}
