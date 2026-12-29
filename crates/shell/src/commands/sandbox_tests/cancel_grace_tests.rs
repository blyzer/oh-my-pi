//! The grace that a cancelled run gives a host which ends its children itself.

use std::time::{Duration, Instant};

use nix::{
	sys::signal::{self, Signal},
	unistd::Pid,
};

use super::*;
use crate::SpawnObserver;

/// Knows the programs a shell starts, and says how long it takes to end them.
#[derive(Default)]
struct Host {
	pids:  parking_lot::Mutex<Vec<i32>>,
	grace: parking_lot::Mutex<Duration>,
}

impl SpawnObserver for Host {
	fn on_spawn(&self, pid: i32, _pgid: Option<i32>) {
		self.pids.lock().push(pid);
	}

	fn cancel_grace(&self) -> Duration {
		*self.grace.lock()
	}
}

/// Runs `script` until the programs that wrote `ready1` and `ready2` are ready
/// and reported, cancels it and sends every program a SIGTERM, as a host does.
/// A program runs for a moment before it is reported. One that this did not
/// know yet would never be asked to stop, and live until the grace is over.
/// Returns how long the run went on after that.
async fn cancel_as_host(script: &str, dir: &Path, grace: Duration) -> crate::TestResult<Duration> {
	let mut shell: Shell = Shell::builder()
		.builtins(builtins::default_builtins())
		.build()
		.await?;
	shell.set_working_dir(dir)?;
	let token = CancellationToken::new();
	let host = Arc::new(Host::default());
	let mut params = shell.default_exec_params();
	params.set_protect_host_process(true);
	params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
	params.set_spawn_observer(host.clone());
	params.set_cancel_token(token.clone());
	let script = script.to_owned();
	let run = tokio::spawn(async move {
		let source = SourceInfo::from("(cancel grace test)");
		let _ = shell.run_string(script, &source, &params).await;
		Instant::now()
	});
	let limit = Instant::now() + Duration::from_secs(20);
	let reported = |ready: &str| {
		let pid = fs::read_to_string(dir.join(ready)).ok();
		let pid = pid.and_then(|pid| pid.trim_end().parse::<i32>().ok());
		pid.is_some_and(|pid| host.pids.lock().contains(&pid))
	};
	while !(reported("ready1") && reported("ready2")) {
		assert!(Instant::now() < limit, "the programs did not start");
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
	*host.grace.lock() = grace;
	let cancelled = Instant::now();
	token.cancel();
	for pid in host.pids.lock().iter() {
		let _ = signal::kill(Pid::from_raw(*pid), Signal::SIGTERM);
	}
	let ended = tokio::time::timeout(Duration::from_secs(20), run).await??;
	Ok(ended - cancelled)
}

/// Two programs side by side, `P1` and `P2`, wherever a shell can start them.
const SHAPES: &[&str] = &[
	"P1 | P2",
	"P2 | P1",
	"{ P1; } | P2",
	"P1 | { P2; }",
	"{ P1; } | { P2; }",
	"{ { P1; } | { P2; }; } | /bin/cat",
	"f() { P2; }; P1 | f",
	"P1 | /bin/echo \"$(P2)\"",
];

/// `shape` with programs that do `on_term1` and `on_term2` at a SIGTERM.
fn script(shape: &str, on_term1: &str, on_term2: &str) -> String {
	let program = |number, on_term| {
		std::format!(
			"/bin/sh -c 'trap \"{on_term}\" TERM; echo $$ >ready{number}; while :; do /bin/sleep \
			 0.05; done'"
		)
	};
	shape
		.replace("P1", &program(1, on_term1))
		.replace("P2", &program(2, on_term2))
}

/// Within the grace every program of a cancelled run can clean up, also one
/// that takes longer than the others and than the shell waits for a stage.
/// Without a grace the shell kills them at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_leaves_its_children_to_the_host() -> crate::TestResult<()> {
	for shape in SHAPES {
		for grace in [Duration::from_secs(15), Duration::ZERO] {
			let dir = tempfile::tempdir()?;
			let script = script(shape, "exit 0", "/bin/sleep 1; : >cleaned; exit 0");
			let took = cancel_as_host(&script, dir.path(), grace).await?;
			if grace.is_zero() {
				// What was killed at once would have been done by now.
				tokio::time::sleep(Duration::from_millis(1500)).await;
			}
			let cleaned = dir.path().join("cleaned").exists();
			assert_eq!(cleaned, !grace.is_zero(), "{shape}, grace {grace:?}, took {took:?}");
			assert!(took < Duration::from_secs(10), "{shape}, grace {grace:?}, took {took:?}");
		}
	}
	Ok(())
}

/// Programs that ignore the host are killed when the grace is over, one grace
/// for all of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_grace_of_a_cancelled_run_ends_for_all_children_at_once() -> crate::TestResult<()> {
	let grace = Duration::from_secs(2);
	for shape in SHAPES {
		let dir = tempfile::tempdir()?;
		let script = script(shape, ":", ":");
		let took = cancel_as_host(&script, dir.path(), grace).await?;
		assert!(took >= grace, "{shape}: {took:?}");
		assert!(took < grace * 2, "{shape}: {took:?}");
	}
	Ok(())
}

/// All waits of a run share one deadline. A host that gives no grace yet is
/// asked again: a builtin such as `timeout` can have cancelled its own command
/// before the host cancels the run.
#[test]
fn a_run_has_one_deadline_once_the_host_gives_a_grace() {
	let host = Arc::new(Host::default());
	let mut params = ExecutionParameters::default();
	params.set_spawn_observer(host.clone());
	let stage = params.clone();
	assert!(stage.cancel_grace().deadline().is_none());
	*host.grace.lock() = Duration::from_secs(5);
	let deadline = stage.cancel_grace().deadline();
	assert!(deadline.is_some());
	*host.grace.lock() = Duration::from_secs(9);
	assert_eq!(params.cancel_grace().deadline(), deadline);
}
