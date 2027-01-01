//! Redirections that open a named pipe: each waits for the other end, as in
//! bash, and keeps nothing else from running meanwhile.

use std::{fs, path::Path};

use super::{
	background_thread_tests::output_on_one_worker,
	job_queue_tests::{run, session, until},
	*,
};

/// With a single worker, which an open that blocks would stop for good.
#[test]
fn both_ends_meet_on_one_worker() -> crate::TestResult<()> {
	for (script, expected) in [
		("/bin/cat <p >out & echo fed >p; wait", "fed\n"),
		("/bin/echo fed >p & /bin/cat <p >out; wait", "fed\n"),
		("{ echo fed >p; } & read -r a <p; echo \"$a\" >out; wait", "fed\n"),
		("{ read -r a <p; echo \"$a\" >out; } & /bin/echo fed >p; wait", "fed\n"),
		("echo fed >p & /bin/cat <p >out; wait", "fed\n"),
		("/bin/echo fed >>p & /bin/cat <p >out; wait", "fed\n"),
		("/bin/sh -c 'echo a; echo b >&2' &>p & /bin/cat <p >out; wait", "a\nb\n"),
		("{ . ./p; } & echo 'echo sourced >out' >p; wait", "sourced\n"),
		// The other end comes and goes without a word.
		("/bin/cat <p >out & : >p; wait", ""),
		("{ : <p; echo over >out; } & : >p; wait", "over\n"),
		// A program from outside is the other end.
		("/bin/sh -c 'echo fed >p' & /bin/cat <p >out; wait", "fed\n"),
		("/bin/sh -c 'cat <p >out' & echo fed >p; wait", "fed\n"),
		// Afterwards a program that reads waits for input, and gets no error.
		(
			"{ exec 5>p; /bin/sleep 0.2; echo late >&5; } & exec 4<p; /bin/cat <&4 >out; wait",
			"late\n",
		),
	] {
		let output = output_on_one_worker(&std::format!("/usr/bin/mkfifo p; {script}"))?;
		assert_eq!(output, expected, "{script}");
	}
	Ok(())
}

/// With a writer there already, the job is its program: it has a process id,
/// and can be killed.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_peer_is_there_is_its_program() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let script = "/usr/bin/mkfifo p; exec 3<>p; /bin/sleep 60 <p & pid=$!
		kill %1; echo \"$? ${pid:+set}\" >out; wait %1";
	let limit = std::time::Duration::from_secs(20);
	tokio::time::timeout(limit, run(&mut shell, &params, script)).await??;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "0 set\n");
	Ok(())
}

/// A disowned job goes on after its session, but one that still waits for the
/// other end has not begun: a late writer finds nobody.
#[tokio::test(flavor = "multi_thread")]
async fn a_disowned_wait_ends_with_its_session() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let waits = Arc::clone(shell.job_limits.jobs().ok_or("no queue")?.pipe_waits());
	let all = waits.available_permits();
	run(&mut shell, &params, "/usr/bin/mkfifo p; /bin/cat <p >out & disown").await?;
	until(|| waits.available_permits() == all - 1).await?;
	drop((shell, params));
	until(|| waits.available_permits() == all).await?;
	let pipe = dir.path().join("p");
	until(|| {
		use std::os::unix::fs::OpenOptionsExt as _;

		fs::File::options()
			.write(true)
			.custom_flags(libc::O_NONBLOCK)
			.open(&pipe)
			.is_err_and(|error| error.raw_os_error() == Some(libc::ENXIO))
	})
	.await?;
	assert!(!dir.path().join("out").exists());
	Ok(())
}

/// There is an end to how many can wait, and the one too many says so.
#[tokio::test(flavor = "multi_thread")]
async fn too_many_waits_are_refused() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let (mut shell, params, _) = session(dir.path(), 1).await?;
	let waits = Arc::clone(shell.job_limits.jobs().ok_or("no queue")?.pipe_waits());
	let all = u32::try_from(waits.available_permits())?;
	let held = waits.acquire_many_owned(all).await?;
	let script = "/usr/bin/mkfifo p; /bin/cat <p >out; echo \"status $?\" >said";
	run(&mut shell, &params, script).await?;
	assert_eq!(fs::read_to_string(dir.path().join("said"))?, "status 1\n");
	let err = fs::read_to_string(dir.path().join("err"))?;
	assert!(err.contains("too many redirections wait"), "{err}");
	drop(held);
	Ok(())
}

/// The same where a policy opens the files.

#[derive(Default)]
struct Policy;

impl crate::PathPolicy for Policy {
	fn check_read(&self, _path: &Path) -> Result<(), crate::PathDenied> {
		Ok(())
	}

	fn check_write(&self, _path: &Path) -> Result<(), crate::PathDenied> {
		Ok(())
	}

	fn open(&self, path: &Path, request: crate::OpenRequest) -> Result<fs::File, crate::OpenError> {
		use std::os::unix::fs::FileTypeExt as _;

		// Where the system does not show a writer, a thread blocks to read.
		let may_block = cfg!(not(target_os = "linux")) && request.access == crate::PathAccess::Read;
		assert!(
			may_block
				|| !path
					.metadata()
					.is_ok_and(|metadata| metadata.file_type().is_fifo()),
			"would block"
		);
		self.open_with(path, request, 0)
	}

	fn open_without_waiting(
		&self,
		path: &Path,
		request: crate::OpenRequest,
	) -> Result<fs::File, crate::OpenError> {
		self.open_with(path, request, libc::O_NONBLOCK)
	}
}

impl Policy {
	fn open_with(
		&self,
		path: &Path,
		request: crate::OpenRequest,
		flags: i32,
	) -> Result<fs::File, crate::OpenError> {
		use std::os::unix::fs::OpenOptionsExt as _;

		let read = request.access == crate::PathAccess::Read;
		let mut options = fs::File::options();
		options
			.read(read)
			.write(!read)
			.append(request.access == crate::PathAccess::Append)
			.create(!read)
			.custom_flags(flags);
		Ok(options.open(path)?)
	}
}

#[tokio::test]
async fn a_policy_opens_named_pipes_without_waiting() -> crate::TestResult<()> {
	let dir = tempfile::tempdir()?;
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	shell.set_working_dir(dir.path())?;
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_path_policy(Arc::new(Policy));
	let script = "/usr/bin/mkfifo p; /bin/cat <p >out & echo fed >p; wait
		{ echo again >p; } & read -r a <p; echo \"$a\" >>out; wait";
	let source = SourceInfo::from("(named pipe test)");
	let limit = std::time::Duration::from_secs(20);
	tokio::time::timeout(limit, shell.run_string(script, &source, &params)).await??;
	assert_eq!(fs::read_to_string(dir.path().join("out"))?, "fed\nagain\n");
	Ok(())
}
