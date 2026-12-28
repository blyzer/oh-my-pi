//! A child process whose procfs files the guards are tested against, so no
//! test reads the environment of the test process.

use std::{
	fs,
	os::unix::process::CommandExt as _,
	path::PathBuf,
	process::{Child, Command, Stdio},
	thread,
	time::{Duration, Instant},
};

/// First argument of the child: its `cmdline` starts like a GIF image.
pub const MARKED_COMMAND: &str = "GIF89a-read-hole-marker";

/// A child that waits on its input and holds only a marker variable.
pub struct MarkedProcess(Child);

impl MarkedProcess {
	pub fn spawn() -> Self {
		let child = Command::new("/bin/sh")
			.arg0(MARKED_COMMAND)
			.args(["-c", "read line"])
			.env_clear()
			.env("OMP_READ_HOLE", "marker")
			.stdin(Stdio::piped())
			.spawn()
			.expect("marked child");
		let marked = Self(child);
		// `spawn` returns while the kernel still sets up the new program. Until it
		// has, the file is empty, and a test that finds no marker proves nothing.
		let deadline = Instant::now() + Duration::from_secs(10);
		while !fs::read_to_string(marked.environment())
			.expect("child environment")
			.contains("OMP_READ_HOLE=marker")
		{
			assert!(Instant::now() < deadline, "the marker must be in the child's environment");
			thread::sleep(Duration::from_millis(1));
		}
		marked
	}

	/// Directory procfs keeps for the child.
	pub fn directory(&self) -> PathBuf {
		PathBuf::from(format!("/proc/{}", self.0.id()))
	}

	pub fn environment(&self) -> PathBuf {
		self.directory().join("environ")
	}
}

impl Drop for MarkedProcess {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}
