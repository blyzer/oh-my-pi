//! What a run may still do after it ended: nothing.
//!
//! No test here waits for a while and then looks. Every script first blocks in
//! a program that reads the fifo `gate`, so opening `gate` for writing returns
//! once the script is there. Its stage holds the fifo `alive` open, as does
//! every program the stage starts, so `alive` reads to its end once the stage
//! has returned and none of its programs is left. Only then is the workspace
//! examined. The controls let the same script go on and find what it writes.

use std::os::unix::fs::OpenOptionsExt as _;

use nix::{
	fcntl::{FcntlArg, OFlag, fcntl},
	sys::stat::Mode,
	unistd::mkfifo,
};

use super::*;

/// Bounds each wait. Only a failing test reaches it.
const LIMIT: Duration = Duration::from_secs(60);

/// Mostly long enough for a script to reach its gate before the run times out.
/// [`at_the_gate`] tries again with more where it is not.
const RUN_TIMEOUT: Duration = Duration::from_secs(2);

/// Waits at the gate, then writes a file and starts a program.
const BODY: &str = "/bin/cat gate >/dev/null; echo x >wrote; /usr/bin/touch started";

/// Cleans up when it is asked to stop. A shell forgets a signal that reaches it
/// just as it starts a program, so the last program it starts says `ready`.
const POLITE: &str = "/bin/sh -c 'trap \"echo bye >clean; exit 0\" TERM; /bin/sh -c \"echo ready \
                      >gate; exec /bin/sleep 600\" & wait'";

/// The ways a run ends early.
#[derive(Clone, Copy, Debug)]
enum Ending {
	Cancel,
	Kill,
	Timeout,
	RunDropped,
	SessionClosed,
	HostDropped,
}

/// Whether the in-shell file policy is installed. It has no launcher, so these
/// tests run on every unix host.
#[derive(Clone, Copy, Debug)]
enum Policy {
	None,
	Installed,
}

struct Fixture {
	root:    tempfile::TempDir,
	host:    Option<ExecHost>,
	session: Bytes,
	alive:   Option<fs::File>,
}

/// Runs a blocking call on a thread of its own, so a call that never returns
/// fails the test and does not hang it.
async fn bounded<T: Send + 'static>(
	call: impl FnOnce() -> T + Send + 'static,
) -> Result<T, &'static str> {
	let (sender, receiver) = flume::bounded(1);
	thread::spawn(move || {
		let _ = sender.send(call());
	});
	time::timeout(LIMIT, receiver.recv_async())
		.await
		.map_err(|_| "nothing happened within the limit")?
		.map_err(|_| "the waiting thread is gone")
}

impl Fixture {
	async fn open(policy: Policy) -> Self {
		let root = tempfile::tempdir().expect("workspace");
		for fifo in ["gate", "alive"] {
			mkfifo(&root.path().join(fifo), Mode::from_bits_truncate(0o600)).expect("fifo");
		}
		let alive = fs::OpenOptions::new()
			.read(true)
			.custom_flags(OFlag::O_NONBLOCK.bits())
			.open(root.path().join("alive"))
			.expect("alive opens");
		fcntl(&alive, FcntlArg::F_SETFL(OFlag::empty())).expect("alive blocks");
		let host = ExecHost::new();
		if matches!(policy, Policy::Installed) {
			let secret = root.path().join("secret");
			fs::create_dir(&secret).expect("secret root");
			let settings = SandboxSettings {
				mode: ExecSandboxMode::Off,
				read_deny: vec![Str::from(secret.to_string_lossy().as_ref())],
				..Default::default()
			};
			host.configure_sandbox(&settings, root.path());
		}
		let session = host
			.open_session(OpenSessionRequest {
				cwd_uri: Url::from_directory_path(root.path())
					.expect("root URI")
					.to_string(),
				..OpenSessionRequest::default()
			})
			.await
			.expect("session opens")
			.session;
		assert_eq!(
			host.inner.sessions.lock()[&session].sandbox.is_some(),
			matches!(policy, Policy::Installed),
		);
		Self { root, host: Some(host), session, alive: Some(alive) }
	}

	fn host(&self) -> &ExecHost {
		self.host.as_ref().expect("the host is still there")
	}

	async fn start(&self, script: &str, timeout: Option<Duration>) -> ExecRun {
		let request = ExecRequest {
			session: self.session.clone(),
			source: Some(v1::Script { text: script.to_owned(), ..Default::default() }),
			..Default::default()
		};
		self
			.host()
			.exec(request, timeout)
			.await
			.expect("the script starts")
			.1
	}

	/// Waits until a program of the script reads the gate. While the returned
	/// file is open, that program stays there.
	async fn gate_reached(&self) -> Result<fs::File, &'static str> {
		let gate = self.root.path().join("gate");
		bounded(move || fs::OpenOptions::new().write(true).open(gate).expect("gate")).await
	}

	/// Waits until the stage has returned and none of its programs is left.
	async fn stage_gone(&mut self) -> Result<(), &'static str> {
		let mut alive = self.alive.take().expect("asked once");
		bounded(move || {
			let _ = alive.read_to_end(&mut Vec::new());
		})
		.await
	}

	fn has(&self, name: &str) -> bool {
		self.root.path().join(name).exists()
	}

	fn end(&mut self, run: ExecRun, ending: Ending) -> Option<ExecRun> {
		match ending {
			Ending::Timeout => {},
			Ending::Cancel => run.cancel(),
			Ending::RunDropped => {
				drop(run);
				return None;
			},
			Ending::Kill => {
				self.control(&run, ExecControlKind::Kill, 0);
			},
			Ending::SessionClosed => {
				self
					.host()
					.close_session(&self.session)
					.expect("session closes");
			},
			Ending::HostDropped => drop(self.host.take()),
		}
		Some(run)
	}

	fn control(&self, run: &ExecRun, control: ExecControlKind, grace_ms: u64) {
		let accepted = self
			.host()
			.control(&ExecControlRequest {
				exec: Bytes::copy_from_slice(run.id()),
				control: control as i32,
				grace_ms,
				wire_revision: omp_proto::SCHEMA_REV,
				..ExecControlRequest::default()
			})
			.expect("the control is known")
			.accepted;
		assert!(accepted);
	}
}

async fn exited(run: &ExecRun) {
	time::timeout(LIMIT, async {
		loop {
			match run.next_event().await {
				Some(ExecEvent::Exit(_)) => break,
				Some(_) => {},
				None => panic!("the stream closed before the exit"),
			}
		}
	})
	.await
	.expect("the run ends")
}

/// Every kind of stage that outlives the pipeline it belongs to.
fn stages() -> Vec<(&'static str, String)> {
	vec![
		("compound", format!("{{ {BODY}; }} 2>alive | true")),
		("subshell", format!("( {BODY} ) 2>alive | true")),
		("function", format!("f() {{ {BODY}; }}; f 2>alive | true")),
		("builtin", format!("eval '{BODY}' 2>alive | true")),
		("substitution", format!("echo \"$({{ {BODY}; }} 2>alive)\" | true")),
		(
			"substitution in a redirected command",
			"{ echo \"$(/bin/cat gate)\" >wrote; /usr/bin/touch started; } 2>alive | true".to_owned(),
		),
		(
			"and-or list",
			"{ /bin/cat gate >/dev/null && echo x >wrote || echo x >wrote; /usr/bin/touch started; } \
			 2>alive | true"
				.to_owned(),
		),
		("nested shell", format!("/bin/sh -c '{BODY}' 2>alive | true")),
		("background job", format!("{{ {BODY}; }} 2>alive >/dev/null & wait")),
		// The job keeps the output of the run open, so the run goes on.
		("background job of a finished script", format!("{{ {BODY}; }} 2>alive >/dev/null &")),
	]
}

/// Starts `script` and waits until it is at its gate. A run that is to time out
/// must still go on by then: one that a busy machine kept from its gate starts
/// again, in a new workspace and with twice the time.
async fn at_the_gate(
	script: &str,
	policy: Policy,
	ending: Ending,
	terminal: bool,
) -> Result<(Fixture, ExecRun, fs::File), &'static str> {
	let mut timeout = matches!(ending, Ending::Timeout).then_some(RUN_TIMEOUT);
	loop {
		let fixture = Fixture::open(policy).await;
		if terminal {
			fixture
				.host()
				.inner
				.sessions
				.lock()
				.get_mut(&fixture.session)
				.expect("open session")
				.pty = Some(PtySpec { rows: 24, columns: 80, ..Default::default() });
		}
		let run = fixture.start(script, timeout).await;
		let gate = tokio::select! {
			biased;
			gate = fixture.gate_reached() => Some(gate?),
			() = exited(&run), if timeout.is_some_and(|timeout| timeout < LIMIT) => None,
		};
		if let Some(gate) = gate {
			return Ok((fixture, run, gate));
		}
		timeout = timeout.map(|timeout| timeout * 2);
	}
}

/// Ends `script` while it waits at its gate. Returns what it still did.
async fn still_did(script: &str, policy: Policy, ending: Ending) -> Result<(), &'static str> {
	let (mut fixture, run, gate) = at_the_gate(script, policy, ending, false).await?;
	let run = fixture.end(run, ending);
	fixture.stage_gone().await?;
	drop((gate, run));
	if fixture.has("wrote") {
		return Err("wrote a file");
	}
	if fixture.has("started") {
		return Err("started a program");
	}
	Ok(())
}

async fn no_stage_outlives(ending: Ending) {
	let stages = stages();
	let cases = [Policy::None, Policy::Installed]
		.into_iter()
		.flat_map(|policy| {
			stages
				.iter()
				.map(move |(name, script)| (policy, name, script))
		})
		.map(|(policy, name, script)| async move {
			still_did(script, policy, ending)
				.await
				.err()
				.map(|fault| format!("{name}, policy {policy:?}: {fault}"))
		});
	let faults: Vec<_> = futures::future::join_all(cases)
		.await
		.into_iter()
		.flatten()
		.collect();
	assert!(faults.is_empty(), "after {ending:?}:\n{}", faults.join("\n"));
}

#[tokio::test]
async fn no_stage_acts_after_a_cancel() {
	no_stage_outlives(Ending::Cancel).await;
}

#[tokio::test]
async fn no_stage_acts_after_a_kill() {
	no_stage_outlives(Ending::Kill).await;
}

#[tokio::test]
async fn no_stage_acts_after_a_timeout() {
	no_stage_outlives(Ending::Timeout).await;
}

#[tokio::test]
async fn no_stage_acts_after_its_run_is_dropped() {
	no_stage_outlives(Ending::RunDropped).await;
}

#[tokio::test]
async fn no_stage_acts_after_its_session_closes() {
	no_stage_outlives(Ending::SessionClosed).await;
}

#[tokio::test]
async fn no_stage_acts_after_the_host_is_dropped() {
	no_stage_outlives(Ending::HostDropped).await;
}

/// The control of the tests above: let go, each script does write its file and
/// start its program.
#[tokio::test]
async fn every_stage_acts_when_its_run_goes_on() {
	for (name, script) in stages() {
		for policy in [Policy::None, Policy::Installed] {
			let mut fixture = Fixture::open(policy).await;
			let run = fixture.start(&script, None).await;
			drop(fixture.gate_reached().await.expect(name));
			fixture.stage_gone().await.expect(name);
			exited(&run).await;
			assert!(fixture.has("wrote"), "{name}, policy {policy:?}");
			assert!(fixture.has("started"), "{name}, policy {policy:?}");
		}
	}
}

/// A program that a builtin starts itself reports no process group.
#[tokio::test]
async fn a_program_started_by_a_builtin_ends_with_the_run() {
	for script in [
		"{ exec /bin/cat gate; } 2>alive >/dev/null | true",
		"{ echo x | ifne /bin/cat gate; } 2>alive >/dev/null | true",
		"{ echo x | xargs /bin/cat gate; } 2>alive >/dev/null | true",
		"{ timeout 600 /bin/cat gate; } 2>alive >/dev/null | true",
	] {
		let mut fixture = Fixture::open(Policy::None).await;
		let run = fixture.start(script, None).await;
		let gate = fixture.gate_reached().await.expect(script);
		run.cancel();
		fixture.stage_gone().await.expect(script);
		drop(gate);
	}
}

/// A builtin that waits in a system call cannot be stopped there. Let go after
/// the end of its run, it returns to a stage that does nothing more.
#[tokio::test]
async fn a_stage_stuck_in_a_builtin_does_nothing_more() {
	for policy in [Policy::None, Policy::Installed] {
		let mut fixture = Fixture::open(policy).await;
		let run = fixture
			.start(
				"{ cat gate >/dev/null; echo x >wrote; /usr/bin/touch started; } 2>alive | true",
				None,
			)
			.await;
		let gate = fixture.gate_reached().await.expect("the builtin runs");
		run.cancel();
		drop(gate);
		fixture.stage_gone().await.expect("the stage returns");
		assert!(!fixture.has("wrote"), "policy {policy:?}");
		assert!(!fixture.has("started"), "policy {policy:?}");
	}
}

/// A run that waits at an approval prompt still has its `&` programs. A cancel
/// there ends them like any other cancel.
#[tokio::test]
async fn a_cancel_at_the_approval_prompt_ends_the_jobs() {
	let mut fixture = Fixture::open(Policy::Installed).await;
	fs::write(fixture.root.path().join("secret/key"), "key\n").expect("secret file");
	let (route, inbox) = ApprovalRoute::new(Arc::new(omp_contract::ApprovalBook::new()), None);
	fixture.host().bind_sandbox_approval_route(Some(route));
	let run = fixture
		.start("/bin/cat gate >/dev/null 2>alive & cat secret/key", None)
		.await;
	let gate = fixture.gate_reached().await.expect("the job runs");
	let prompt = time::timeout(LIMIT, inbox.recv())
		.await
		.expect("the user is asked")
		.expect("a request");
	run.cancel();
	exited(&run).await;
	fixture.stage_gone().await.expect("the job ends");
	drop((gate, prompt));
}

/// A program that left the run with `nohup` or `setsid` may still hold its
/// output. The run ends all the same, and the program lives on: it can write
/// more than a pipe holds and is not killed for it.
#[tokio::test]
async fn a_detached_program_does_not_hold_an_ended_run() {
	let program = "/bin/sh -c '/bin/cat gate; /usr/bin/head -c 300000 /dev/zero && echo x >wrote'";
	let mut scripts = vec![format!("nohup {program} 2>alive & /bin/sleep 600")];
	if Path::new("/usr/bin/setsid").exists() {
		scripts.push(format!("/usr/bin/setsid --fork {program} 2>alive; /bin/sleep 600"));
	}
	// The script ends first here, and the program alone holds the output.
	scripts.push(format!("nohup {program} 2>alive &"));
	let mut cases = Vec::new();
	for script in &scripts {
		for ending in [Ending::Cancel, Ending::Kill, Ending::Timeout] {
			for terminal in [false, true] {
				cases.push(detached_program_lives_on(script, ending, terminal));
			}
		}
	}
	futures::future::join_all(cases).await;
}

async fn detached_program_lives_on(script: &str, ending: Ending, terminal: bool) {
	let case = format!("{ending:?}, terminal {terminal}: {script}");
	let (mut fixture, run, gate) = at_the_gate(script, Policy::None, ending, terminal)
		.await
		.expect(&case);
	let run = fixture.end(run, ending).expect("the run is still held");
	exited(&run).await;
	assert!(!fixture.has("wrote"), "{case}");
	drop(gate);
	fixture.stage_gone().await.expect(&case);
	assert!(fixture.has("wrote"), "{case}");
}

/// A program reported after the end of its run may have started others in its
/// group by then. They end with it.
#[tokio::test]
async fn the_group_of_a_program_reported_after_the_end_is_killed() {
	use std::os::unix::process::CommandExt as _;

	let end = RunEnd::new(Arc::new(SpawnBook {
		groups:  Mutex::new(Vec::new()),
		pids:    Mutex::new(Vec::new()),
		session: None,
	}));
	assert!(end.stop(Duration::ZERO));
	let mut leader = Command::new("/bin/sh")
		.args(["-c", "/bin/sleep 600 & echo ready; wait"])
		.stdout(Stdio::piped())
		.process_group(0)
		.spawn()
		.expect("the shell starts");
	let mut output = leader.stdout.take().expect("piped");
	let mut ready = [0; 6];
	output.read_exact(&mut ready).expect("the group is there");
	let pid = leader.id() as i32;
	end.on_spawn(pid, Some(pid));
	leader.wait().expect("the leader ends");
	// Both held the pipe.
	let rest = bounded(move || output.read_to_end(&mut Vec::new())).await;
	let _ = signal_process_group(pid, ProcessSignal::Kill);
	rest.expect("the group ends").expect("read");
}

/// A program that starts just as its run ends is killed as it is reported,
/// whether or not it has a process group of its own.
#[test]
fn a_program_reported_after_the_end_is_killed() {
	use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

	let start = || {
		Command::new("/bin/cat")
			.stdin(Stdio::piped())
			.stdout(Stdio::null())
			.process_group(0)
			.spawn()
			.expect("cat starts")
	};
	for grouped in [true, false] {
		let end = RunEnd::new(Arc::new(SpawnBook {
			groups:  Mutex::new(Vec::new()),
			pids:    Mutex::new(Vec::new()),
			session: None,
		}));
		let report = |child: &process::Child| {
			let pid = child.id() as i32;
			end.on_spawn(pid, grouped.then_some(pid));
		};
		// The control: while the run lasts, the program reads to its end.
		let mut timely = start();
		report(&timely);
		drop(timely.stdin.take());
		assert!(timely.wait().expect("timely").success());

		assert!(end.stop(Duration::ZERO));
		let mut late = start();
		let input = late.stdin.take();
		report(&late);
		let status = late.wait().expect("late");
		drop(input);
		assert_eq!(status.signal(), Some(Signal::SIGKILL as i32), "grouped: {grouped}");
	}
}

/// The path policy and the spawn wrapper of a run refuse everything once the
/// run has ended, and nothing while a job may still use them after a normal
/// end. The refusal is no denial that could ask the user for an approval.
#[tokio::test]
async fn the_rights_of_a_run_end_with_it() {
	let fixture = Fixture::open(Policy::Installed).await;
	let sandbox = fixture.host().inner.sessions.lock()[&fixture.session]
		.sandbox
		.clone()
		.expect("the policy is installed");
	let attempt = sandbox.begin_attempt(None);
	let end = Arc::new(RunEnd::new(Arc::new(SpawnBook {
		groups:  Mutex::new(Vec::new()),
		pids:    Mutex::new(Vec::new()),
		session: None,
	})));
	let policy = RunPolicy { end: end.clone(), attempt: attempt.clone() };
	let wrapper = RunWrapper { end: end.clone(), attempt: Some(attempt.clone()) };
	let path = fixture.root.path().join("file");
	let request = OpenRequest { access: PathAccess::Truncate, create_mode: 0o600 };

	end.settle();
	assert!(!end.stop(Duration::ZERO), "a cancel after the normal end changes nothing");
	assert!(!end.token.is_cancelled());
	policy.open(&path, request).expect("a job writes");
	policy.check_write(&path).expect("a job may write");
	policy.check_read(&path).expect("a job may read");
	assert!(policy.admits_write(&path));
	assert!(wrapper.launcher().is_none());

	end.close();
	assert!(end.token.is_cancelled());
	assert!(matches!(policy.open(&path, request), Err(OpenError::Denied(_))));
	policy.check_write(&path).expect_err("no write");
	policy.check_read(&path).expect_err("no read");
	assert!(!policy.admits_write(&path));
	let (launcher, args) = wrapper.launcher().expect("a launcher that cannot run");
	Command::new(launcher)
		.args(args)
		.arg("/bin/echo")
		.spawn()
		.expect_err("no program");
	assert!(attempt.take_facts().denial.is_none());
}

/// A program can be at work before the shell has reported it. If its run ends
/// in between, it gets the same grace as the programs that were reported, and
/// not a kill. What ignores the request is killed when the grace is over.
#[tokio::test]
async fn a_program_reported_during_the_grace_keeps_it() {
	use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

	let polite = "trap 'echo bye; exit 0' TERM; /bin/sh -c 'echo ready; exec /bin/sleep 600 \
	              >/dev/null' & wait";
	let stubborn = "trap '' TERM; /bin/sh -c 'echo ready; exec /bin/sleep 600 >/dev/null' & wait";
	for (script, grouped) in [(polite, true), (polite, false), (stubborn, true)] {
		let mut child = Command::new("/bin/sh")
			.args(["-c", script])
			.stdout(Stdio::piped())
			.process_group(0)
			.spawn()
			.expect("the shell starts");
		let mut output = child.stdout.take().expect("piped");
		let mut ready = [0; 6];
		output.read_exact(&mut ready).expect("the trap is set");
		let pid = child.id() as i32;

		let end = RunEnd::new(Arc::new(SpawnBook {
			groups:  Mutex::new(Vec::new()),
			pids:    Mutex::new(Vec::new()),
			session: None,
		}));
		let polite = script == polite;
		let grace = if polite {
			LIMIT * 2
		} else {
			Duration::from_millis(50)
		};
		assert!(end.stop(grace));
		let (said, status) = tokio::select! {
			biased;
			// The run is asked to stop first, and has nothing in its books.
			() = async {
				end.terminate(async {
					end.on_spawn(pid, grouped.then_some(pid));
				})
				.await;
				future::pending().await
			} => unreachable!(),
			ended = bounded(move || {
				let mut said = String::new();
				output.read_to_string(&mut said).expect("output");
				(said, child.wait().expect("the shell ends"))
			}) => ended.expect(script),
		};
		// Without a group of its own only the shell is asked.
		let _ = signal_process_group(pid, ProcessSignal::Kill);
		if polite {
			assert_eq!(said, "bye\n", "grouped: {grouped}");
			assert!(status.success(), "grouped: {grouped}");
		} else {
			assert_eq!(said, "");
			assert_eq!(status.signal(), Some(Signal::SIGKILL as i32));
		}
	}
}

/// A program in a stage gets the time to clean up that the client asks for.
#[tokio::test]
async fn a_program_in_a_stage_keeps_its_grace() {
	let mut fixture = Fixture::open(Policy::None).await;
	let run = fixture
		.start(&format!("{{ {POLITE}; }} 2>alive | true"), None)
		.await;
	let gate = fixture.root.path().join("gate");
	let ready = bounded(move || fs::read_to_string(gate).expect("gate"))
		.await
		.expect("the program starts");
	assert_eq!(ready, "ready\n");
	fixture.control(&run, ExecControlKind::Terminate, 30_000);
	fixture.stage_gone().await.expect("the program ends");
	let clean = fs::read_to_string(fixture.root.path().join("clean")).expect("it cleaned up");
	assert_eq!(clean, "bye\n");
}

/// A run that ends after the shell has started a program and before the shell
/// waits for it leaves the program its grace as well.
#[tokio::test]
async fn a_program_keeps_its_grace_before_the_shell_waits_for_it() {
	/// Ends the run while the shell reports the program.
	struct EndsAtSpawn {
		end:  Arc<RunEnd>,
		gate: PathBuf,
	}

	impl SpawnObserver for EndsAtSpawn {
		fn on_spawn(&self, pid: i32, pgid: Option<i32>) {
			self.end.on_spawn(pid, pgid);
			assert_eq!(fs::read_to_string(&self.gate).expect("gate"), "ready\n");
			assert!(self.end.stop(LIMIT));
		}

		fn cancel_grace(&self) -> Duration {
			self.end.cancel_grace()
		}
	}

	let fixture = Fixture::open(Policy::None).await;
	let end = Arc::new(RunEnd::new(Arc::new(SpawnBook {
		groups:  Mutex::new(Vec::new()),
		pids:    Mutex::new(Vec::new()),
		session: None,
	})));
	let mut shell = Shell::builder()
		.profile(omp_shell::ProfileLoadBehavior::Skip)
		.rc(omp_shell::RcLoadBehavior::Skip)
		.working_dir(fixture.root.path().to_path_buf())
		.builtins(omp_shell::builtins::default_builtins())
		.build()
		.await
		.expect("shell");
	let mut params = shell.default_exec_params();
	params.process_group_policy = omp_shell::ProcessGroupPolicy::NewProcessGroup;
	params.set_cancel_token(end.token.clone());
	let gate = fixture.root.path().join("gate");
	params.set_spawn_observer(Arc::new(EndsAtSpawn { end: end.clone(), gate }));
	let source = SourceInfo::from("test");
	let script = shell.run_string(POLITE.to_owned(), &source, &params);
	tokio::pin!(script);
	// The script comes first: by the time the program is asked to stop, a shell
	// that gives it up has done so.
	let asked = async {
		end.token.cancelled().await;
		end.signal(ProcessSignal::Terminate);
	};
	let ended = time::timeout(LIMIT / 2, async { tokio::join!(biased; script, asked) }).await;
	end.signal(ProcessSignal::Kill);
	assert!(ended.is_ok(), "the shell waits for the program");
	let clean = fs::read_to_string(fixture.root.path().join("clean")).expect("it cleaned up");
	assert_eq!(clean, "bye\n");
}

/// A `&` job that does not hold the output of its run, so the run ends first.
fn detached_job() -> String {
	format!("{{ {{ {BODY}; }} & }} 2>alive >/dev/null")
}

/// A `&` job outlives the normal end of its run, also when the run is dropped
/// after that, and goes on writing files and starting programs.
#[tokio::test]
async fn a_background_job_survives_a_normal_end() {
	for policy in [Policy::None, Policy::Installed] {
		let mut fixture = Fixture::open(policy).await;
		let run = fixture.start(&detached_job(), None).await;
		exited(&run).await;
		let gate = fixture.gate_reached().await.expect("the job runs");
		run.cancel();
		drop(run);
		drop(gate);
		fixture.stage_gone().await.expect("the job ends");
		assert!(fixture.has("wrote"), "policy {policy:?}");
		assert!(fixture.has("started"), "policy {policy:?}");
	}
}

/// The same job ends with its session.
#[tokio::test]
async fn a_background_job_ends_with_its_session() {
	for policy in [Policy::None, Policy::Installed] {
		let mut fixture = Fixture::open(policy).await;
		let run = fixture.start(&detached_job(), None).await;
		exited(&run).await;
		let gate = fixture.gate_reached().await.expect("the job runs");
		let run = fixture.end(run, Ending::SessionClosed);
		fixture.stage_gone().await.expect("the job ends");
		drop((gate, run));
		assert!(!fixture.has("wrote"), "policy {policy:?}");
		assert!(!fixture.has("started"), "policy {policy:?}");
	}
}

/// A run that became a named process no longer belongs to its session.
#[tokio::test]
async fn a_detached_run_survives_its_session() {
	let mut fixture = Fixture::open(Policy::None).await;
	let run = fixture
		.start(&format!("{{ {BODY}; }} 2>alive | true"), None)
		.await;
	let gate = fixture.gate_reached().await.expect("the script runs");
	fixture
		.host()
		.detach_exec(run.id(), "kept", None)
		.expect("the run is kept");
	drop(fixture.end(run, Ending::SessionClosed));
	drop(gate);
	fixture.stage_gone().await.expect("the script ends");
	assert!(fixture.has("wrote"));
	assert!(fixture.has("started"));
}
