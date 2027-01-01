//! A child process holding only a marker variable, so no test reads the
//! environment of the test process.

use std::{
	fs,
	path::PathBuf,
	process::{Child, Command, Stdio},
	thread,
	time::{Duration, Instant},
};

/// Value the child holds; no loaded text may contain it.
pub const MARKER: &str = "read-hole-marker";

/// A child that waits on its input.
pub struct MarkedProcess(Child);

impl MarkedProcess {
	pub fn spawn() -> Self {
		let child = Command::new("/bin/sh")
			.args(["-c", "read line"])
			.env_clear()
			.env("OMP_READ_HOLE", MARKER)
			.stdin(Stdio::piped())
			.spawn()
			.expect("marked child");
		let marked = Self(child);
		// `spawn` returns while the kernel still sets up the new program. Until it
		// has, the file is empty, and a test that finds no marker proves nothing.
		let deadline = Instant::now() + Duration::from_secs(10);
		while !fs::read_to_string(marked.environment())
			.expect("child environment")
			.contains(MARKER)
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
