//! Pipeline stages and command substitutions that run at the same time: none
//! keeps another one from running, and a pipeline waits for all of its stages.

use std::{
	fs,
	path::Path,
	sync::mpsc,
	thread,
	time::{Duration, Instant},
};

use tokio::time;

use super::*;
use crate::stages::StageSlots;

/// Every script here ends by construction, so one that takes this long hangs.
const TIME_LIMIT: Duration = Duration::from_secs(20);

/// Runs `script` in `dir` on a runtime with a single worker, and returns
/// whether it succeeded, and its standard error. A run that hangs is an error.
fn run_on_one_worker(script: &str, dir: &Path) -> crate::TestResult<(bool, String)> {
	let (sender, receiver) = mpsc::channel();
	let (script, path) = (script.to_owned(), dir.to_path_buf());
	// A thread that can be left behind when it hangs.
	thread::spawn(move || {
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.expect("runtime");
		let ran = runtime
			.block_on(try_fd_script(&script, &path, None, false))
			.map_err(|error| error.to_string());
		let _ = sender.send(ran);
	});
	Ok(receiver.recv_timeout(TIME_LIMIT)??)
}

/// A builtin in a command substitution that waits for the stage before it does
/// not keep that stage from going on. With a single worker, which the builtin
/// would block, the hang is certain.
#[test]
fn reading_substitutions_leave_the_other_stages_running() -> crate::TestResult<()> {
	let read = "$(read -r a; read -r b; echo \"$a $b\")";
	for reader in [
		std::format!("echo \"{read}\""),
		std::format!("{{ s={read}; echo \"$s\"; }}"),
		std::format!("{{ echo \"$(echo \"{read}\")\"; }}"),
		std::format!("/bin/echo \"{read}\" | /bin/cat"),
	] {
		let dir = tempfile::tempdir()?;
		let script = std::format!("{{ /bin/echo one; /bin/echo two; }} | {reader} >out");
		let (success, stderr) = run_on_one_worker(&script, dir.path())
			.map_err(|error| std::format!("{script}: {error}"))?;
		assert!(success, "{script}: {stderr}");
		assert_eq!(fs::read_to_string(dir.path().join("out"))?, "one two\n", "{script}");
	}
	Ok(())
}

/// A stage has started when the shell goes on to the next one. With `lastpipe`
/// the next one can block the only worker, and nothing would start it then.
#[test]
fn a_stage_starts_before_a_builtin_blocks_the_only_worker() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let script = "shopt -s lastpipe
		{ echo one; echo two; } | { read -r a; read -r b; }
		echo \"$a $b\" >out";
	let (success, stderr) = run_on_one_worker(script, dir.path())?;
	assert!(success, "{stderr}");
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "one two\n", "{stderr}");
	Ok(())
}

/// A stage whose expansion fails ends alone, as it does in bash: the stages
/// before it end first, those after it run, and so does the rest of the script.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_expansion_ends_its_own_stage_only() -> crate::TestResult<()> {
	for stage in [
		"echo ${x:?}",
		"${x:?}",
		"echo $((1/0))",
		"y=${x:?}",
		"y=${x:?} /bin/echo",
		"y=${x:?} echo",
		"[[ ${x:?} ]]",
		"{ echo ${x:?}; }",
	] {
		let dir = tempfile::tempdir()?;
		let script = std::format!(
			"{{ /bin/sleep 0.2; : >late; }} | {stage}
			case $? in 0) echo passed;; *) echo failed;; esac >out
			[[ -e late ]] && echo waited >>out
			{stage} | {{ /bin/cat; echo next; }} >>out
			echo \"status $?\" >>out"
		);
		let (_, stderr) = try_fd_script(&script, dir.path(), None, false).await?;
		let out = fs::read_to_string(dir.path().join("out")).unwrap_or_default();
		assert_eq!(out, "failed\nwaited\nnext\nstatus 0\n", "{script}: {stderr}");
		assert_eq!(stderr.lines().count(), 2, "one message for each stage: {script}: {stderr}");
	}
	Ok(())
}

/// Runs `script` in `root` under a policy that hides the directory `hidden`.
async fn run_with_hidden_root(script: &str, root: &Path) -> crate::TestResult<(bool, String)> {
	let mut stderr = tempfile::tempfile()?;
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	shell.set_working_dir(root)?;
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_path_policy(Arc::new(HiddenRoot(root.join("hidden"))));
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_fd(OpenFiles::STDERR_FD, stderr.try_clone()?.into());
	let result = shell
		.run_string(script, &SourceInfo::from("(denied expansion test)"), &params)
		.await?;
	let mut text = String::new();
	io::Seek::rewind(&mut stderr)?;
	io::Read::read_to_string(&mut stderr, &mut text)?;
	Ok((result.is_success(), text))
}

/// What the path policy refuses to an expansion fails the whole command, which
/// is how the host comes to offer an approval, but not before the other stages
/// have ended. A file that is only missing fails its stage alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_denied_expansion_fails_the_command_after_the_other_stages() -> crate::TestResult<()> {
	for (name, denied) in [("hidden", true), ("missing", false)] {
		for pipeline in [
			"{ /bin/sleep 0.2; : >late; } | echo \"$(<DIR/x)\"",
			"echo \"$(<DIR/x)\" | { /bin/sleep 0.2; : >late; }",
		] {
			let dir = tempfile::tempdir()?;
			let root = dir.path().canonicalize()?;
			let script = std::format!("{pipeline}; : >after").replace("DIR", name);
			let (success, stderr) = run_with_hidden_root(&script, &root).await?;
			let case = std::format!("{script}: {stderr}");
			assert_eq!(success, !denied, "{case}");
			assert_eq!(stderr.matches("sandbox denied").count(), usize::from(denied), "{case}");
			assert!(root.join("late").exists(), "{case}");
			assert_eq!(root.join("after").exists(), !denied, "{case}");
		}
	}
	Ok(())
}

/// A denied redirection of a simple command is a status of 1 and a message, as
/// any other redirection that fails. So bash's rules decide whether a pipeline
/// fails with it: as the last stage it does, before that only with `pipefail`.
#[tokio::test(flavor = "multi_thread")]
async fn a_denied_simple_redirection_follows_the_status_rules_of_bash() -> crate::TestResult<()> {
	for (script, success) in [
		("echo x >hidden/x", false),
		(": | echo x >hidden/x", false),
		("set -o pipefail; echo x >hidden/x | :", false),
		("echo x >hidden/x | :", true),
	] {
		let dir = tempfile::tempdir()?;
		let root = dir.path().canonicalize()?;
		let (ran, stderr) = run_with_hidden_root(script, &root).await?;
		assert_eq!(ran, success, "{script}: {stderr}");
		assert_eq!(stderr.matches("sandbox denied").count(), 1, "{script}: {stderr}");
	}
	Ok(())
}

/// Runs `script` in `dir` in a new session that has `limits`, with `held` as
/// descriptor 8. Returns the shell too, whose background jobs go on for as long
/// as it lives.
async fn run_limited(
	script: &str,
	dir: &Path,
	limits: StageLimits,
	held: Option<OpenFile>,
) -> crate::TestResult<(bool, String, Shell)> {
	let mut stderr = tempfile::tempfile()?;
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	shell.stage_limits = limits;
	shell.set_working_dir(dir)?;
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_fd(OpenFiles::STDERR_FD, stderr.try_clone()?.into());
	if let Some(held) = held {
		params.set_fd(8, held);
	}
	let result = time::timeout(
		TIME_LIMIT,
		shell.run_string(script, &SourceInfo::from("(stage limit test)"), &params),
	)
	.await??;
	let mut text = String::new();
	io::Seek::rewind(&mut stderr)?;
	io::Read::read_to_string(&mut stderr, &mut text)?;
	Ok((result.is_success(), text, shell))
}

/// Two stages that stay in the background until descriptor 8 ends.
const HOLD_TWO: &str = "{ : >one; read -r -u 8 a; } | { : >two; read -r b; } &
	while [[ ! -e one || ! -e two ]]; do /bin/sleep 0.01; done
";

/// A stage in the queue is patient for as long as others end, however long that
/// takes together, and is refused once none has ended for a while.
#[tokio::test(start_paused = true)]
async fn a_queued_stage_is_refused_only_when_none_ends() -> crate::TestResult<()> {
	let patience = Duration::from_secs(10);
	let limits = StageLimits::new(1, Arc::new(StageSlots::new(10)), patience);
	let start = time::Instant::now();
	let stages = (0..4).map(|_| {
		let slot = limits.clone().take();
		async move {
			let slot = slot.await?;
			time::sleep(patience * 9 / 10).await;
			drop(slot);
			Ok::<_, ErrorKind>(())
		}
	});
	futures::future::try_join_all(stages).await?;
	assert!(start.elapsed() > patience * 3, "{:?}", start.elapsed());

	let held = limits.clone().take().await?;
	let start = time::Instant::now();
	assert!(matches!(limits.take().await, Err(ErrorKind::TooManyStages { limit: 1 })));
	assert!(start.elapsed() >= patience, "{:?}", start.elapsed());
	drop(held);
	Ok(())
}

/// More pipelines at once than there is room for all run, some after others.
#[tokio::test(flavor = "multi_thread")]
async fn stages_above_the_limit_of_a_session_wait_their_turn() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let limits = StageLimits::new(3, Arc::new(StageSlots::new(100)), TIME_LIMIT);
	let script = "for i in {1..40}; do
			{ /bin/sleep 0.05; echo $i; } | { read -r a; echo \"$a\" >>out; } &
		done; wait";
	let start = Instant::now();
	let (success, stderr, _) = run_limited(script, dir.path(), limits, None).await?;
	assert!(success, "{stderr}");
	// Three at a time at the most, so 14 rounds.
	assert!(start.elapsed() > Duration::from_millis(650), "{:?}", start.elapsed());
	let mut lines: Vec<u32> = fs::read_to_string(dir.path().join("out"))?
		.lines()
		.map(str::parse)
		.collect::<Result<_, _>>()?;
	lines.sort_unstable();
	assert_eq!(lines, (1..=40).collect::<Vec<_>>(), "{stderr}");
	Ok(())
}

/// A session whose slots are all held is refused another stage. A second
/// session in the same process still has its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_session_leaves_room_for_others() -> crate::TestResult<()> {
	let process = Arc::new(StageSlots::new(4));
	let limits = || StageLimits::new(2, Arc::clone(&process), Duration::from_millis(200));
	let next = "echo x | { read -r c; echo \"$c\" >next; }";
	let (reader, writer) = io::pipe()?;

	let first = tempfile::tempdir()?;
	let script = std::format!("{HOLD_TWO}{next}");
	let (success, stderr, held) =
		run_limited(&script, first.path(), limits(), Some(reader.into())).await?;
	assert!(!success, "{stderr}");
	assert!(stderr.contains("cannot start another pipeline stage: 2 are running"), "{stderr}");
	assert!(!first.path().join("next").exists());

	let second = tempfile::tempdir()?;
	let (success, stderr, _) = run_limited(next, second.path(), limits(), None).await?;
	assert!(success, "{stderr}");
	assert_eq!(fs::read_to_string(second.path().join("next"))?, "x\n");
	drop((writer, held));
	Ok(())
}

/// Where sessions together reach the limit of the process, the next stage waits
/// too, whichever session it is of, and runs once there is room.
#[tokio::test(flavor = "multi_thread")]
async fn the_limit_of_the_process_holds_for_all_sessions() -> crate::TestResult<()> {
	let process = Arc::new(StageSlots::new(2));
	let limits = |patience| StageLimits::new(2, Arc::clone(&process), patience);
	let next = "echo x | { read -r c; echo \"$c\" >next; }";
	let (reader, writer) = io::pipe()?;
	let first = tempfile::tempdir()?;
	let (success, stderr, held) =
		run_limited(HOLD_TWO, first.path(), limits(TIME_LIMIT), Some(reader.into())).await?;
	assert!(success, "{stderr}");

	let second = tempfile::tempdir()?;
	let (success, stderr, _) =
		run_limited(next, second.path(), limits(Duration::from_millis(50)), None).await?;
	assert!(!success, "{stderr}");
	assert!(stderr.contains("cannot start another pipeline stage: 2 are running"), "{stderr}");

	let third = tempfile::tempdir()?;
	let waiting = run_limited(next, third.path(), limits(TIME_LIMIT), None);
	tokio::pin!(waiting);
	assert!(
		time::timeout(Duration::from_millis(300), waiting.as_mut())
			.await
			.is_err()
	);
	drop(writer);
	let (success, stderr, _) = waiting.await?;
	assert!(success, "{stderr}");
	assert_eq!(fs::read_to_string(third.path().join("next"))?, "x\n");
	drop(held);
	Ok(())
}

/// Subshells and substitutions take from the slots of their session. A nesting
/// deeper than the limit, where every level waits for the next, is refused
/// instead of waiting for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_nesting_above_the_limit_is_refused() -> crate::TestResult<()> {
	for level in ["f $(($1-1)) | /bin/cat", "(f $(($1-1)) | /bin/cat)", "echo \"$(f $(($1-1)))\""] {
		for (depth, fits) in [(4, true), (5, false)] {
			let dir = tempfile::tempdir()?;
			let process = Arc::new(StageSlots::new(100));
			let limits = StageLimits::new(4, process, Duration::from_millis(200));
			let script =
				std::format!("f() {{ if (($1)); then {level}; else echo deep; fi; }}; f {depth} >out");
			let (_, stderr, _) = run_limited(&script, dir.path(), limits, None).await?;
			let refused = stderr.contains("cannot start another pipeline stage: 4 are running");
			assert_eq!(refused, !fits, "{script}: {stderr}");
			let out = fs::read_to_string(dir.path().join("out"))?;
			assert_eq!(out == "deep\n", fits, "{script}: {out}: {stderr}");
		}
	}
	Ok(())
}

/// One session may not take all that the process has.
#[test]
fn a_session_has_a_part_of_the_process_limit() {
	assert!(crate::stages::SESSION_LIMIT * 2 <= crate::stages::PROCESS_LIMIT);
}
