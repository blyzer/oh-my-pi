//! Whether a sandboxed command can write to a named pipe of the host.
//!
//! A read-only mount does not make a named pipe in it read-only: the kernel
//! checks the mount for files and directories only. Landlock refuses the write,
//! inside Bubblewrap too. Where a kernel has no Landlock, the write arrives and
//! the plan does not claim otherwise (`pipe_guard_tests.rs` has the details).

#![cfg(unix)]

use std::{
	ffi::CString,
	fs::{self, File, OpenOptions},
	io::{ErrorKind, Read as _},
	os::unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _},
	path::{Path, PathBuf},
	process::Command,
};

use omp_sandbox::{Backend, Capability, Runner, SandboxSpec, WriteMode};

// The helper of the Linux backends is this image again.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
		{
			if let Err(error) = omp_sandbox::run_child_entry() {
				eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
			}
			std::process::exit(1);
		}
	}
	entry
};

const MESSAGE: &str = "written to the pipe";

/// A named pipe whose reading end the test, a host process, holds open.
struct Pipe {
	path:   PathBuf,
	reader: File,
}

impl Pipe {
	fn new(directory: &Path) -> Self {
		fs::create_dir(directory).expect("pipe directory");
		let path = directory.join("pipe");
		let name = CString::new(path.as_os_str().as_bytes()).expect("path");
		// SAFETY: `name` is a C string that outlives the call.
		assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
		// Open for writing too, so that a refused writer leaves an empty pipe
		// rather than its end, and no writer waits for a reader.
		let reader = OpenOptions::new()
			.read(true)
			.write(true)
			.custom_flags(libc::O_NONBLOCK)
			.open(&path)
			.expect("open the pipe");
		Self { path, reader }
	}

	/// Whether the message arrived since the last call.
	fn received(&mut self) -> bool {
		let mut buffer = [0; 64];
		match self.reader.read(&mut buffer) {
			Ok(length) => {
				assert_eq!(&buffer[..length], MESSAGE.as_bytes());
				true
			},
			Err(error) if error.kind() == ErrorKind::WouldBlock => false,
			Err(error) => panic!("read the pipe: {error}"),
		}
	}
}

/// What a command reaches: a pipe under its write grant, one that it may only
/// read, and one that a scoped read does not name.
fn reached(backend: Backend) -> [bool; 3] {
	let root = tempfile::tempdir_in("/var/tmp").expect("fixture");
	let mut granted = Pipe::new(&root.path().join("granted"));
	let mut visible = Pipe::new(&root.path().join("visible"));
	let script = format!("printf '{MESSAGE}' > \"$1\"");
	let arguments = |pipe: &Pipe| {
		["-c", &script, "sh"]
			.map(PathBuf::from)
			.into_iter()
			.chain([pipe.path.clone()])
			.collect::<Vec<_>>()
	};

	for pipe in [&mut granted, &mut visible] {
		let status = Command::new("/bin/sh")
			.args(arguments(pipe))
			.status()
			.expect("control");
		assert!(status.success() && pipe.received(), "without a sandbox the pipe works");
	}

	let mut attempt = |to_granted: bool, scoped: bool| {
		let pipe = if to_granted {
			&mut granted
		} else {
			&mut visible
		};
		let mut spec = SandboxSpec::new("/bin/sh");
		spec.args(arguments(pipe));
		spec.set_write(WriteMode::Scoped);
		spec
			.allow_write(root.path().join("granted"))
			.expect("write grant");
		if scoped {
			spec
				.allow_read(root.path().join("granted"))
				.expect("read grant");
		}
		spec.tolerate_missing(Capability::IpcRestrict);
		let runner = Runner::for_backend(backend);
		let plan = runner.compile(&spec).expect("plan");
		let prepared = runner.prepare(plan, &spec).expect("prepared sandbox");
		let output = prepared
			.command()
			.expect("command")
			.output()
			.expect("launch");
		let received = pipe.received();
		assert_eq!(
			output.status.success(),
			received,
			"the command and the reader disagree: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		received
	};
	let reached = [attempt(true, false), attempt(false, false), attempt(false, true)];
	// The command starts under a scoped read too, so a refusal is about the pipe.
	assert!(attempt(true, true), "a scoped read keeps the granted pipe");
	reached
}

#[cfg(target_os = "linux")]
fn available(backend: Backend, required: &str) -> bool {
	let available = omp_sandbox::backend_status(backend).is_available();
	assert!(
		available || std::env::var_os(required).is_none(),
		"{required} is set but {backend} is unavailable"
	);
	available
}

#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_lets_a_command_write_only_to_a_pipe_under_its_grant() {
	if available(Backend::Bubblewrap, "OMP_REQUIRE_LIVE_BUBBLEWRAP") {
		let open = !omp_sandbox::PipeGuard::detect().blocks();
		assert_eq!(reached(Backend::Bubblewrap), [true, open, false]);
	}
}

#[cfg(target_os = "linux")]
#[test]
fn live_landlock_lets_a_command_write_only_to_a_pipe_under_its_grant() {
	if available(Backend::Landlock, "OMP_REQUIRE_LIVE_LANDLOCK") {
		assert_eq!(reached(Backend::Landlock), [true, false, false]);
	}
}

#[cfg(target_os = "macos")]
#[test]
fn live_seatbelt_lets_a_command_write_only_to_a_pipe_under_its_grant() {
	if omp_sandbox::backend_status(Backend::Seatbelt).is_available() {
		assert_eq!(reached(Backend::Seatbelt), [true, false, false]);
	}
}
