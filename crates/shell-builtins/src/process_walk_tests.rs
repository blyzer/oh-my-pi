//! With no sandbox the search builtins read a process's files in procfs, as
//! `cat` does; behind a launcher or a path policy their walks refuse them.

use std::{
	ffi::{OsStr, OsString},
	path::PathBuf,
	process::{Child, Command, Stdio},
	sync::Arc,
};

use omp_shell::SpawnWrapper;

use crate::{
	fd::FdCli,
	find::Find,
	grep::Grep,
	host::{Capture, HiddenRoot, Host, Utility, run_util, run_util_with_policy},
	rg::Rg,
};

const REFUSAL: &str = "belongs to a running process";

/// A child that waits on its input and holds no environment.
struct Waiting(Child);

impl Waiting {
	fn spawn() -> Self {
		let child = Command::new("/bin/sh")
			.args(["-c", "read line"])
			.env_clear()
			.stdin(Stdio::piped())
			.spawn()
			.expect("child");
		Self(child)
	}

	/// The directory procfs keeps for the child's threads.
	fn threads(&self) -> String {
		format!("/proc/{}/task", self.0.id())
	}

	fn thread_status(&self) -> String {
		format!("{}/{}/status", self.threads(), self.0.id())
	}
}

impl Drop for Waiting {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}

/// Runs `U` behind a policy that itself admits everything in procfs, so a
/// refusal is the walker's.
fn confined<U: Utility>(argv: &[&str]) -> (i32, Capture) {
	run_util_with_policy::<U>(argv, "", "/", Arc::new(HiddenRoot(PathBuf::from("/absent"))))
}

#[test]
fn grep_and_find_take_a_named_process_file_only_without_a_policy() {
	let status = "/proc/self/status";
	let (code, capture) = run_util::<Grep>(&["-c", "^Name:", status], "", "/");
	assert_eq!((code, capture.out(), capture.err()), (0, "1\n".to_owned(), String::new()));
	let hidden = Arc::new(HiddenRoot(PathBuf::from("/proc/self")));
	let (code, capture) = run_util_with_policy::<Grep>(&["-c", "^Name:", status], "", "/", hidden);
	assert_eq!((code, capture.out()), (2, String::new()));

	let (code, capture) = run_util::<Find>(&[status], "", "/");
	assert_eq!((code, capture.out(), capture.err()), (0, format!("{status}\n"), String::new()));
	let (code, capture) = confined::<Find>(&[status]);
	assert_eq!((code, capture.out()), (1, String::new()));
	assert!(capture.err().contains(REFUSAL), "{}", capture.err());
}

#[test]
fn walks_enter_a_process_only_without_a_policy() {
	fn check<U: Utility>(argv: &[&str], status: &str) {
		let (_, capture) = run_util::<U>(argv, "", "/");
		assert!(
			capture.out().lines().any(|line| line == status),
			"{}: {} {}",
			U::NAME,
			capture.out(),
			capture.err()
		);
		let (code, capture) = confined::<U>(argv);
		assert_ne!(code, 0, "{}", U::NAME);
		assert_eq!(capture.out(), "", "{}", U::NAME);
		assert!(capture.err().contains(REFUSAL), "{}: {}", U::NAME, capture.err());
	}

	let child = Waiting::spawn();
	let (threads, status) = (child.threads(), child.thread_status());
	let threads = threads.as_str();
	check::<Grep>(&["-rl", "--include=status", "^Name:", threads], &status);
	check::<Find>(&[threads, "-maxdepth", "2", "-name", "status"], &status);
	check::<Rg>(&["-l", "--max-depth", "2", "-g", "status", "^Name:", threads], &status);
	check::<FdCli>(&["--max-depth", "2", "^status$", threads], &status);
}

#[test]
fn a_launcher_alone_keeps_walks_out_of_processes() {
	struct Launcher;

	impl SpawnWrapper for Launcher {
		fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
			Some((OsStr::new("/launcher"), &[]))
		}

		fn env_allowed(&self, _key: &str) -> bool {
			true
		}
	}

	let (mut host, _) = Host::for_test("find", "", "/");
	assert!(host.walks_enter_processes());
	host.set_test_spawn_wrapper(Arc::new(Launcher));
	assert!(!host.walks_enter_processes());
}
