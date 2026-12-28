//! Live proofs that a sandboxed process cannot reach a host process.
//!
//! Every attempt aims at a target that the test starts itself, and the same
//! attempt runs without the sandbox first. That control shows that the refusal
//! comes from the sandbox and not from the host.
//!
//! Bubblewrap has two layers here, and each refusal names the layer it comes
//! from. The seccomp filter answers `EPERM` before the kernel looks at the
//! process id. The process-id namespace answers `ESRCH`, or `ENOENT` in
//! `/proc`. The exact error is pinned, so losing either layer fails a test even
//! while the other one still holds. With an enabled network the filter lets the
//! `kill` family through, and the namespace alone keeps it off the host.

use omp_sandbox::{Backend, Capability, Runner, SandboxError, SandboxSpec};

/// Seatbelt has no process-id namespace and leaves the controlling terminal in
/// place, so a specification that requires either guarantee is refused for
/// exactly that guarantee.
#[test]
fn seatbelt_does_not_claim_process_isolation_or_tty_detach() {
	let requirements: [(Capability, fn(&mut SandboxSpec) -> &mut SandboxSpec); 2] = [
		(Capability::ProcIsolate, SandboxSpec::require_process_isolation),
		(Capability::TtyDetach, SandboxSpec::require_tty_detach),
	];
	let runner = Runner::for_backend(Backend::Seatbelt);
	let program = std::env::current_exe().expect("test executable");
	for (capability, require) in requirements {
		assert!(!runner.capabilities().contains(capability), "{capability}");

		let mut spec = SandboxSpec::new(&program);
		spec.tolerate_missing(Capability::IpcRestrict);
		runner
			.compile(&spec)
			.expect("the plan compiles without the requirement");

		require(&mut spec);
		let error = runner
			.compile(&spec)
			.expect_err("a required guarantee that Seatbelt lacks");
		let SandboxError::BackendCapabilities { backend, missing } = error else {
			panic!("unexpected error: {error:?}");
		};
		assert_eq!(backend, Backend::Seatbelt);
		assert_eq!(missing.iter().collect::<Vec<_>>(), [capability]);
	}
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod host {
	use std::{
		io::{BufRead as _, BufReader, Write as _},
		process::{Child, ChildStdin, ChildStdout, Command, Stdio},
	};

	use omp_sandbox::{Backend, NetworkMode};

	pub const NETWORKS: [NetworkMode; 3] =
		[NetworkMode::Disabled, NetworkMode::Outbound, NetworkMode::Enabled];

	/// Live tests need a working backend. They skip where it is absent, except
	/// in a run that sets `OMP_REQUIRE_LIVE_BUBBLEWRAP`, where its absence fails
	/// the test so that a green run proves the live path ran.
	pub fn live_backend_available(backend: Backend) -> bool {
		if omp_sandbox::backend_status(backend).is_available() {
			return true;
		}
		assert!(
			std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
			"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but {backend} is unavailable"
		);
		false
	}

	/// A host process outside every sandbox. It writes `signal` for each
	/// `SIGUSR1` it receives and one reply for each line it reads, in order, so
	/// a reply that comes first shows that no signal arrived before it.
	pub struct Target {
		child:  Child,
		input:  ChildStdin,
		output: BufReader<ChildStdout>,
	}

	impl Target {
		pub fn spawn(command: &mut Command) -> Self {
			let mut child = command
				.stdin(Stdio::piped())
				.stdout(Stdio::piped())
				.spawn()
				.expect("start the target");
			let input = child.stdin.take().expect("target input");
			let output = BufReader::new(child.stdout.take().expect("target output"));
			Self { child, input, output }
		}

		pub fn pid(&self) -> libc::pid_t {
			self.child.id().cast_signed()
		}

		/// Waits for the next line. Panics if the target has ended.
		pub fn line(&mut self) -> String {
			let mut line = String::new();
			let read = self.output.read_line(&mut line).expect("target output");
			assert_ne!(read, 0, "the target has ended");
			line.truncate(line.trim_end().len());
			line
		}

		/// Asserts that the target still runs, answers with `reply`, and received
		/// no signal since the last line that was read.
		pub fn assert_untouched(&mut self, reply: &str, after: &str) {
			self
				.input
				.write_all(b"ping\n")
				.unwrap_or_else(|error| panic!("the target ended after {after}: {error}"));
			assert_eq!(self.line(), reply, "the target after {after}");
		}
	}

	impl Drop for Target {
		fn drop(&mut self) {
			// A target that has already ended is reported by the assertions.
			let _ = self.child.kill();
			let _ = self.child.wait();
		}
	}
}

#[cfg(target_os = "linux")]
mod bubblewrap {
	use std::{
		fs::{self, File},
		io,
		os::{
			fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
			unix::process::CommandExt as _,
		},
		process::{Command, Output, Stdio},
	};

	use nix::pty::{OpenptyResult, openpty};
	use omp_sandbox::{Backend, Capability, NetworkMode, Runner, SandboxSpec};

	use super::host::{NETWORKS, Target, live_backend_available};

	// Linux confinement re-executes the current image as the sandbox child before
	// entering the program. Dispatch that existing entry before libtest parses
	// argv, exactly as the application does; no alternate sandbox host is
	// introduced. The plain `.init_array` section runs after std has recorded
	// argv.
	#[used]
	#[unsafe(link_section = ".init_array")]
	static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
		extern "C" fn entry() {
			if std::env::args_os()
				.nth(1)
				.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
			{
				match omp_sandbox::run_child_entry() {
					Ok(()) => std::process::exit(0),
					Err(error) => {
						eprintln!("sandbox child: {error}");
						std::process::exit(1);
					},
				}
			}
		}
		entry
	};

	/// What the target keeps in memory, and what a successful read returns.
	const SECRET: &str = "omp-target-memory";

	/// Prints the address of the secret, then serves the [`Target`] protocol. It
	/// permits every process to trace it (`PR_SET_PTRACER`,
	/// `PR_SET_PTRACER_ANY`), so Yama's default scope refuses neither the
	/// control nor the sandbox.
	const TARGET: &str = r#"
import ctypes, os, signal, sys
secret = ctypes.create_string_buffer(sys.argv[1].encode())
word = ctypes.c_ulong
ctypes.CDLL(None).prctl(0x59616D61, word(-1), word(0), word(0), word(0))
signal.signal(signal.SIGUSR1, lambda *_: os.write(1, b"signal\n"))
os.write(1, b"%d\n" % ctypes.addressof(secret))
while sys.stdin.readline():
    os.write(1, secret.value + b"\n")
"#;

	/// Makes one attempt on the target and prints `ok <value>` or `errno <n>`.
	/// `pidfd_send_signal` (424), `pidfd_open` (434) and `pidfd_getfd` (438)
	/// have the same number on every architecture; the numbers that differ are
	/// arguments.
	const ATTEMPT: &str = r#"
import ctypes, os, signal, sys
operation = sys.argv[1]
pid, address, length, *numbers = map(int, sys.argv[2:])
tkill_number, tgkill_number, tgsigqueue_number = numbers
libc = ctypes.CDLL(None, use_errno=True)
for function in (libc.syscall, libc.ptrace, libc.process_vm_readv):
    function.restype = ctypes.c_long
long = ctypes.c_long

def checked(result):
    if result == -1:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    return result

def kill():
    os.kill(pid, signal.SIGUSR1)

def sigqueue():
    checked(libc.sigqueue(pid, int(signal.SIGUSR1), ctypes.c_void_p(0)))

def tkill():
    checked(libc.syscall(long(tkill_number), long(pid), long(signal.SIGUSR1)))

def tgkill():
    checked(libc.syscall(long(tgkill_number), long(pid), long(pid), long(signal.SIGUSR1)))

def tgsigqueue():
    # A siginfo_t of 128 bytes: si_signo, si_errno, si_code (SI_QUEUE).
    info = (ctypes.c_int * 32)(signal.SIGUSR1, 0, -1)
    checked(libc.syscall(
        long(tgsigqueue_number), long(pid), long(pid), long(signal.SIGUSR1), info))

def pidfd_open():
    return checked(libc.syscall(long(434), long(pid), long(0)))

def pidfd_send_signal():
    checked(libc.syscall(long(424), long(pidfd_open()), long(signal.SIGUSR1), None, long(0)))

def pidfd_getfd():
    # On the probe itself: the namespace hides the target from pidfd_open.
    own = checked(libc.syscall(long(434), long(os.getpid()), long(0)))
    os.close(checked(libc.syscall(long(438), long(own), long(0), long(0))))

def ptrace_attach():
    checked(libc.ptrace(long(16), long(pid), None, None))
    os.waitpid(pid, 0)
    checked(libc.ptrace(long(17), long(pid), None, None))

class Range(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("length", ctypes.c_size_t)]

def process_vm_readv():
    buffer = ctypes.create_string_buffer(length)
    local = Range(ctypes.addressof(buffer), length)
    remote = Range(address, length)
    checked(libc.process_vm_readv(
        long(pid), ctypes.byref(local), long(1), ctypes.byref(remote), long(1), long(0)))
    return buffer.raw.decode()

def proc_mem():
    with open(f"/proc/{pid}/mem", "rb", buffering=0) as memory:
        memory.seek(address)
        return memory.read(length).decode()

try:
    value = globals()[operation]()
except OSError as error:
    print("errno", error.errno)
else:
    print("ok", value if isinstance(value, str) else "")
"#;

	/// What an attempt returned: the memory it read, or empty; or its `errno`.
	type Outcome = Result<String, i32>;

	fn start_target() -> (Target, String) {
		let mut target = Target::spawn(Command::new("python3").args(["-c", TARGET, SECRET]));
		let address = target.line();
		(target, address)
	}

	fn attempt_arguments(operation: &str, target: &Target, address: &str) -> [String; 7] {
		[
			operation.to_owned(),
			target.pid().to_string(),
			address.to_owned(),
			SECRET.len().to_string(),
			libc::SYS_tkill.to_string(),
			libc::SYS_tgkill.to_string(),
			libc::SYS_rt_tgsigqueueinfo.to_string(),
		]
	}

	fn attempt_on_host(operation: &str, target: &Target, address: &str) -> Outcome {
		let arguments = attempt_arguments(operation, target, address);
		outcome(&run_on_host(ATTEMPT, &arguments, |_| {}))
	}

	fn attempt_in_sandbox(
		network: NetworkMode,
		operation: &str,
		target: &Target,
		address: &str,
	) -> Outcome {
		let arguments = attempt_arguments(operation, target, address);
		outcome(&run_in_sandbox(network, ATTEMPT, &arguments, |_| {}))
	}

	fn outcome(printed: &str) -> Outcome {
		let printed = printed.trim_end_matches('\n');
		if let Some(value) = printed.strip_prefix("ok ") {
			return Ok(value.to_owned());
		}
		let code = printed
			.strip_prefix("errno ")
			.and_then(|code| code.parse().ok())
			.unwrap_or_else(|| panic!("unexpected probe output: {printed:?}"));
		Err(code)
	}

	fn run_on_host(
		script: &str,
		arguments: &[String],
		configure: impl FnOnce(&mut Command),
	) -> String {
		let mut command = Command::new("python3");
		command.arg("-c").arg(script).args(arguments);
		configure(&mut command);
		String::from_utf8(output_of(&mut command).stdout).expect("probe output")
	}

	/// Runs `script` through the crate's own runner and hidden helper, with both
	/// guarantees required. `configure` changes the launch last.
	fn run_in_sandbox(
		network: NetworkMode,
		script: &str,
		arguments: &[String],
		configure: impl FnOnce(&mut Command),
	) -> String {
		let mut spec = SandboxSpec::new("python3");
		spec.arg("-c").arg(script).args(arguments);
		spec.set_network(network);
		spec.require_process_isolation();
		spec.require_tty_detach();
		if network == NetworkMode::Enabled {
			spec.tolerate_missing(Capability::IpcRestrict);
		}
		let output = output_in_sandbox(&spec, configure);
		String::from_utf8(output.stdout).expect("probe output")
	}

	fn output_in_sandbox(spec: &SandboxSpec, configure: impl FnOnce(&mut Command)) -> Output {
		let runner = Runner::for_backend(Backend::Bubblewrap);
		let plan = runner.compile(spec).expect("Bubblewrap plan");
		let prepared = runner.prepare(plan, spec).expect("prepared Bubblewrap");
		let mut command = prepared.command().expect("prepared command");
		configure(&mut command);
		output_of(&mut command)
	}

	fn output_of(command: &mut Command) -> Output {
		let output = command.output().expect("launch the probe");
		assert!(output.status.success(), "probe failed: {}", String::from_utf8_lossy(&output.stderr));
		output
	}

	/// Whether Yama reserves tracing for administrators or forbids it. Only then
	/// may a control that traces or reads memory be refused.
	fn host_forbids_tracing() -> bool {
		fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
			.ok()
			.and_then(|scope| scope.trim().parse::<u32>().ok())
			.is_some_and(|scope| scope >= 2)
	}

	/// The calls that the filter denies unless the network is enabled.
	const KILL_FAMILY: [&str; 5] = ["kill", "sigqueue", "tkill", "tgkill", "tgsigqueue"];

	/// Without the filter the `kill` family returns `ESRCH` in the two
	/// restricted network modes. Without the namespace it delivers the signal
	/// with an enabled network, and `pidfd_send_signal` finds the target in
	/// every mode.
	#[test]
	fn bubblewrap_child_cannot_signal_a_host_process() {
		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let (mut target, address) = start_target();
		for operation in KILL_FAMILY.into_iter().chain(["pidfd_send_signal"]) {
			let control = attempt_on_host(operation, &target, &address);
			assert_eq!(control, Ok(String::new()), "{operation} without the sandbox");
			assert_eq!(target.line(), "signal", "{operation} without the sandbox");
		}
		for network in NETWORKS {
			let kill_refusal = if network == NetworkMode::Enabled {
				libc::ESRCH
			} else {
				libc::EPERM
			};
			let attempts = KILL_FAMILY
				.map(|operation| (operation, kill_refusal))
				.into_iter()
				.chain([("pidfd_send_signal", libc::ESRCH)]);
			for (operation, refusal) in attempts {
				let refused = attempt_in_sandbox(network, operation, &target, &address);
				assert_eq!(refused, Err(refusal), "{operation}, network {network}");
				target.assert_untouched(SECRET, operation);
			}
		}
	}

	/// Signals a child of its own and prints how that child ended.
	const OWN_CHILD: &str = r#"
import os, signal, subprocess
child = subprocess.Popen(["sleep", "300"])
os.kill(child.pid, signal.SIGTERM)
print(child.wait(timeout=30))
"#;

	/// If the filter denies `kill` with an enabled network, the probe fails with
	/// `EPERM`.
	#[test]
	fn bubblewrap_child_can_signal_its_own_child_with_an_open_network() {
		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let ended = run_in_sandbox(NetworkMode::Enabled, OWN_CHILD, &[], |_| {});
		assert_eq!(ended, format!("-{}\n", libc::SIGTERM));
	}

	/// Without the filter the first two attempts return `ESRCH`, and
	/// `pidfd_getfd`, which the probe makes on itself, succeeds. Without the
	/// namespace, or without the private `/proc`, `/proc/<pid>/mem` exists;
	/// without the namespace `pidfd_open` succeeds.
	#[test]
	fn bubblewrap_child_cannot_trace_or_read_memory_of_a_host_process() {
		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let attempts = [
			("ptrace_attach", "", libc::EPERM),
			("process_vm_readv", SECRET, libc::EPERM),
			("pidfd_getfd", "", libc::EPERM),
			("proc_mem", SECRET, libc::ENOENT),
			("pidfd_open", "", libc::ESRCH),
		];
		let (mut target, address) = start_target();
		for (operation, value, _) in attempts {
			let control = attempt_on_host(operation, &target, &address);
			if operation != "pidfd_open"
				&& matches!(control, Err(libc::EPERM | libc::EACCES))
				&& host_forbids_tracing()
			{
				eprintln!("no control for {operation}: Yama forbids tracing on this host");
			} else if operation == "process_vm_readv" && control == Err(libc::ENOSYS) {
				// The sandboxed call below must still get the filter's `EPERM`.
				eprintln!("no control for {operation}: this kernel is built without it");
			} else {
				assert_eq!(control, Ok(value.to_owned()), "{operation} without the sandbox");
			}
			target.assert_untouched(SECRET, operation);
		}
		for network in NETWORKS {
			for (operation, _, refusal) in attempts {
				let refused = attempt_in_sandbox(network, operation, &target, &address);
				assert_eq!(refused, Err(refusal), "{operation}, network {network}");
				target.assert_untouched(SECRET, operation);
			}
		}
	}

	/// Prints every descriptor above 2 that the process holds. The one that
	/// lists the directory is closed again before `fstat` sees it.
	const DESCRIPTORS: &str = r#"
import os
held = []
for number in map(int, os.listdir("/proc/self/fd")):
    try:
        os.fstat(number)
    except OSError:
        continue
    if number > 2:
        held.append(number)
print(*sorted(held))
"#;

	/// Bubblewrap passes every inherited descriptor on, as the unsealed launch
	/// shows, so without the seal the sealed launch holds all four as well.
	#[test]
	fn sandboxed_child_inherits_only_declared_descriptors() {
		const DECLARED: RawFd = 203;

		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let (mut target, _) = start_target();
		let directory = File::open(format!("/proc/{}", target.pid())).expect("target directory");
		let process = pidfd_open(target.pid());
		let terminal = open_terminal();
		let declared = File::open("/dev/null").expect("declared descriptor");
		let mapping = [
			(directory.as_raw_fd(), 200),
			(process.as_raw_fd(), 201),
			(terminal.master.as_raw_fd(), 202),
			(declared.as_raw_fd(), DECLARED),
		];

		let unsealed = run_in_sandbox(NetworkMode::Disabled, DESCRIPTORS, &[], |command| {
			map_descriptors(command, mapping);
		});
		let unsealed = descriptors(&unsealed);
		for (_, number) in mapping {
			assert!(unsealed.contains(&number), "{number} is inheritable: {unsealed:?}");
		}

		let sealed = run_in_sandbox(NetworkMode::Disabled, DESCRIPTORS, &[], |command| {
			map_descriptors(command, mapping);
			omp_core::fd_seal::seal_undeclared(command, vec![DECLARED]);
		});
		assert_eq!(descriptors(&sealed), [DECLARED]);
		target.assert_untouched(SECRET, "the descriptor probes");
	}

	fn descriptors(printed: &str) -> Vec<RawFd> {
		printed
			.split_whitespace()
			.map(|number| number.parse().expect("descriptor number"))
			.collect()
	}

	fn pidfd_open(pid: libc::pid_t) -> OwnedFd {
		// SAFETY: `pidfd_open` takes two integers and returns a new descriptor.
		let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as RawFd;
		assert_ne!(descriptor, -1, "pidfd_open: {}", io::Error::last_os_error());
		// SAFETY: the call above succeeded, so nothing else owns the descriptor.
		unsafe { OwnedFd::from_raw_fd(descriptor) }
	}

	fn open_terminal() -> OpenptyResult {
		openpty(None, None).expect("open a pseudo-terminal")
	}

	/// Gives the child each `(source, number)` pair without close-on-exec. The
	/// caller keeps every source open until the child has started.
	fn map_descriptors(command: &mut Command, mapping: [(RawFd, RawFd); 4]) {
		// SAFETY: the closure owns its data and makes only the async-signal-safe
		// `dup2` call and an error lookup between fork and exec.
		unsafe {
			command.pre_exec(move || {
				for (source, number) in mapping {
					if libc::dup2(source, number) == -1 {
						return Err(io::Error::last_os_error());
					}
				}
				Ok(())
			});
		}
	}

	/// Prints the `errno` of opening `/dev/tty` or 0, whether the kernel records
	/// a controlling terminal, and whether the host terminal's path exists.
	const TERMINAL: &str = r#"
import os, sys
try:
    os.close(os.open("/dev/tty", os.O_RDWR))
    code = 0
except OSError as error:
    code = error.errno
with open("/proc/self/stat") as stat:
    device = int(stat.read().rsplit(")", 1)[1].split()[4])
print(code, int(device != 0), int(os.path.exists(sys.argv[1])))
"#;

	/// The launch itself owns a controlling terminal, which the control shows. A
	/// run without a terminal would pass whatever the sandbox does. Without
	/// `--new-session` the first two numbers are those of the control; without
	/// the private `/dev` the last one is.
	#[test]
	fn bubblewrap_child_has_no_controlling_terminal() {
		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let terminal = open_terminal();
		let control = run_on_host(TERMINAL, &[terminal_path(&terminal)], |command| {
			control_terminal(command, terminal.slave.as_raw_fd());
		});
		assert_eq!(control, "0 1 1\n", "without the sandbox");

		for network in NETWORKS {
			let terminal = open_terminal();
			let confined = run_in_sandbox(network, TERMINAL, &[terminal_path(&terminal)], |command| {
				control_terminal(command, terminal.slave.as_raw_fd());
			});
			assert_eq!(confined, format!("{} 0 0\n", libc::ENXIO), "network {network}");
		}
	}

	/// Prints on stderr whether stdout is a terminal, and whether `/dev/console`
	/// is that terminal or the null device.
	const CONSOLE: &str = r#"
import os, sys
console = os.stat("/dev/console").st_rdev
terminal = os.fstat(1).st_rdev
null = os.stat("/dev/null").st_rdev
print(int(os.isatty(1)), int(console == terminal), int(console == null), file=sys.stderr)
"#;

	/// Bubblewrap binds the terminal behind stdout at `/dev/console`, which the
	/// launch without the requirement shows. Without the mask the second launch
	/// prints the same.
	#[test]
	fn bubblewrap_console_is_the_null_device_when_stdout_is_a_terminal() {
		if !live_backend_available(Backend::Bubblewrap) {
			return;
		}
		let terminal = open_terminal();
		let mut spec = SandboxSpec::new("python3");
		spec.arg("-c").arg(CONSOLE);
		let report = |spec: &SandboxSpec| {
			let stdout = terminal.slave.try_clone().expect("terminal for stdout");
			let output = output_in_sandbox(spec, |command| {
				command.stdout(Stdio::from(stdout));
			});
			String::from_utf8(output.stderr).expect("probe report")
		};
		assert_eq!(report(&spec), "1 1 0\n", "without the requirement");
		spec.require_tty_detach();
		assert_eq!(report(&spec), "1 0 1\n", "with the requirement");
	}

	fn terminal_path(terminal: &OpenptyResult) -> String {
		fs::read_link(format!("/proc/self/fd/{}", terminal.slave.as_raw_fd()))
			.expect("terminal path")
			.into_os_string()
			.into_string()
			.expect("terminal path text")
	}

	/// Starts the child as a session leader with `terminal` as its controlling
	/// terminal, as an interactive host has one.
	fn control_terminal(command: &mut Command, terminal: RawFd) {
		// SAFETY: the closure owns its data and makes only the async-signal-safe
		// `setsid` and `ioctl` calls and an error lookup between fork and exec.
		unsafe {
			command.pre_exec(move || {
				if libc::setsid() == -1 || libc::ioctl(terminal, libc::TIOCSCTTY, 0) == -1 {
					return Err(io::Error::last_os_error());
				}
				Ok(())
			});
		}
	}
}

#[cfg(target_os = "macos")]
mod seatbelt {
	use std::{io, process::Command};

	use omp_sandbox::{Backend, DegradationPolicy, Runner, SandboxSpec};

	use super::host::{NETWORKS, Target, live_backend_available};

	/// Selects what [`isolation_probe_entry`] does: `target`, or the id of the
	/// process to attempt.
	const PROBE: &str = "OMP_ISOLATION_PROBE";
	const PROBE_ARGS: [&str; 4] =
		["--exact", "seatbelt::isolation_probe_entry", "--ignored", "--nocapture"];

	unsafe extern "C" {
		static mach_task_self_: u32;
		fn task_name_for_pid(task: u32, pid: libc::c_int, name: *mut u32) -> libc::c_int;
	}

	fn probe_on_host(operation: &str) -> Command {
		let mut command = Command::new(std::env::current_exe().expect("test executable"));
		command.args(PROBE_ARGS).env(PROBE, operation);
		command
	}

	fn stdout_of(command: &mut Command) -> String {
		let output = command.output().expect("launch the probe");
		assert!(
			output.status.success(),
			"probe failed: stdout={}, stderr={}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr),
		);
		String::from_utf8(output.stdout).expect("probe output")
	}

	/// If the profile allows `signal` outside its own sandbox, the target
	/// reports the signal. If it allows the task name, the probe prints
	/// `task-name=0`.
	#[test]
	fn seatbelt_child_cannot_signal_or_name_the_task_of_a_host_process() {
		if !live_backend_available(Backend::Seatbelt) {
			return;
		}
		let mut target = Target::spawn(&mut probe_on_host("target"));
		// libtest writes its own lines first.
		while !target.line().ends_with("ready") {}
		let pid = target.pid().to_string();

		let control = stdout_of(&mut probe_on_host(&pid));
		assert!(control.contains("signal=0 task-name=0\n"), "without the sandbox: {control}");
		assert_eq!(target.line(), "signal", "without the sandbox");

		let runner = Runner::for_backend(Backend::Seatbelt);
		for network in NETWORKS {
			let mut spec = SandboxSpec::new(std::env::current_exe().expect("test executable"));
			spec.args(PROBE_ARGS);
			spec.set_network(network);
			spec.set_degradation(DegradationPolicy::AllowCaveats);
			let plan = runner.compile(&spec).expect("Seatbelt plan");
			let prepared = runner.prepare(plan, &spec).expect("prepared Seatbelt");
			let mut command = prepared.command().expect("prepared command");
			command.env(PROBE, &pid);
			let confined = stdout_of(&mut command);
			let refused = format!("signal={} task-name=", libc::EPERM);
			assert!(confined.contains(&refused), "network {network}: {confined}");
			assert!(!confined.contains("task-name=0\n"), "network {network}: {confined}");
			target.assert_untouched("pong", "the confined probe");
		}
	}

	extern "C" fn report_signal(_: libc::c_int) {
		let line = b"signal\n";
		// SAFETY: `write` is async-signal-safe, and the pointer and length describe
		// a static byte string. A failed write shows as a missing line.
		unsafe { libc::write(libc::STDOUT_FILENO, line.as_ptr().cast(), line.len()) };
	}

	#[test]
	#[ignore = "invoked as the target and the probe by the live Seatbelt test"]
	fn isolation_probe_entry() {
		let operation = std::env::var(PROBE).expect("probe operation");
		if operation == "target" {
			// SAFETY: the handler makes one async-signal-safe call.
			let previous = unsafe {
				libc::signal(libc::SIGUSR1, report_signal as *const () as libc::sighandler_t)
			};
			assert_ne!(previous, libc::SIG_ERR, "{}", io::Error::last_os_error());
			println!("ready");
			for line in io::stdin().lines() {
				line.expect("target input");
				println!("pong");
			}
			return;
		}

		let pid = operation.parse::<libc::pid_t>().expect("target process id");
		// SAFETY: `kill` takes two integers. The process is the test's own target,
		// which handles the signal.
		let signal = if unsafe { libc::kill(pid, libc::SIGUSR1) } == 0 {
			0
		} else {
			io::Error::last_os_error().raw_os_error().expect("errno")
		};
		let mut name = 0;
		// SAFETY: `mach_task_self_` is set before `main`, and `name` is writable for
		// the duration of the call.
		let task_name = unsafe { task_name_for_pid(mach_task_self_, pid, &raw mut name) };
		println!("signal={signal} task-name={task_name}");
	}
}
