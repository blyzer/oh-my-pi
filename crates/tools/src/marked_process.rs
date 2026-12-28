//! A child process whose procfs files the guards are tested against, so no
//! test reads the environment of the test process.

use std::{
	os::unix::process::CommandExt as _,
	path::PathBuf,
	process::{Child, Command, Stdio},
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
		Self(child)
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
