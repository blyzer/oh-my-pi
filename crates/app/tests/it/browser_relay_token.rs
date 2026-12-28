//! The managed relay gets its token through the environment, so the running
//! `omp browser-relay` must require it and show it to no other process.

use std::{
	io::{BufRead as _, BufReader},
	process::{Command, Stdio},
};

use omp_envd::browser_relay::RELAY_TOKEN_ENV;

const TOKEN: &str = "relay-token-marker";

/// What another process of this user can read of how `pid` was started.
#[cfg(target_os = "linux")]
fn startup_strings(pid: u32) -> Vec<u8> {
	use std::fs;

	let mut shown = fs::read(format!("/proc/{pid}/cmdline")).expect("arguments");
	assert!(!shown.is_empty(), "the relay must still be running");
	// The kernel refuses this one, except to a privileged test runner.
	shown.extend(fs::read(format!("/proc/{pid}/environ")).unwrap_or_default());
	shown
}

/// What another process of this user can read of how `pid` was started.
#[cfg(target_os = "macos")]
fn startup_strings(pid: u32) -> Vec<u8> {
	let shown = Command::new("/bin/ps")
		.args(["eww", "-o", "command=", "-p", &pid.to_string()])
		.output()
		.expect("ps")
		.stdout;
	assert!(!shown.is_empty(), "the relay must still be running");
	shown
}

#[test]
fn a_relay_requires_the_token_from_its_environment_and_hides_it() {
	let scratch = tempfile::tempdir().expect("scratch directory");
	let mut relay = Command::new(env!("CARGO_BIN_EXE_omp"))
		.args(["browser-relay", "serve", "--port", "0"])
		.current_dir(scratch.path())
		.env("OMP_DATA_DIR", scratch.path().join("data"))
		.env("OMP_CONFIG_DIR", scratch.path().join("config"))
		.env(RELAY_TOKEN_ENV, TOKEN)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.spawn()
		.expect("relay");
	// Kept to the end: the relay goes on printing, and a closed pipe would stop it.
	let mut output = BufReader::new(relay.stdout.take().expect("relay output"))
		.lines()
		.map_while(Result::ok);
	let endpoint = output.find(|line| line.contains("extension endpoint"));
	let shown = endpoint.is_some().then(|| startup_strings(relay.id()));
	relay.kill().expect("stop relay");
	relay.wait().expect("reap relay");

	let endpoint = endpoint.expect("the relay announces its endpoint");
	assert!(endpoint.ends_with("?token=***"), "{endpoint}");
	let is_shown = shown
		.expect("startup strings")
		.windows(TOKEN.len())
		.any(|window| window == TOKEN.as_bytes());
	assert!(!is_shown, "another process can read the relay's token");
}
