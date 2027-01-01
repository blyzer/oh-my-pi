//! Hides what this process was started with from the user's other processes.
//!
//! Any process may read the startup environment of the same user's other
//! processes, and omp's environment can hold provider API keys. What the two
//! interfaces return decides what has to be overwritten:
//!
//! - macOS: `sysctl(KERN_PROCARGS2)` (`ps eww`) copies the target's live memory
//!   from `p_argslen` bytes below `p->user_stack` up to it, where `exec` put
//!   the strings (xnu `sysctl_procargsx`, `exec_copyout_strings`).
//!   `sysctl(KERN_USRSTACK64)` returns that same `user_stack`.
//! - Linux: `/proc/<pid>/environ` copies the target's live memory between
//!   `mm->env_start` and `mm->env_end` (`environ_read`), which
//!   `/proc/self/stat` reports as fields 50 and 51.
//!
//! So [`protect_process`] moves the environment to the heap and overwrites the
//! original strings. The heap copies are still in memory. On Linux the process
//! therefore also becomes non-dumpable, which closes `/proc/<pid>/mem`,
//! `environ`, `maps`, `fd`, `exe`, `cwd` and `root`, and `ptrace`, to every
//! other process without `CAP_SYS_PTRACE` (`__ptrace_may_access`). macOS has no
//! such switch: there, whether a debugger may attach is decided by the code
//! signature.
//!
//! # What still works in a non-dumpable process
//!
//! The kernel never refuses a process access to itself, so `/proc/self/fd`,
//! `exe`, `maps`, `stat` and `status` keep working, also in a forked child.
//! `exec` makes a child dumpable again, so tools and Bubblewrap are not
//! affected. What does stop working:
//!
//! - The kernel writes no core dump.
//! - `/proc/self/environ`, `/proc/self/mem` and the writable files of
//!   `/proc/self` belong to root, and an ordinary user cannot open them.
//! - A service that identifies its caller through `/proc/<pid>/root` or
//!   `/proc/<pid>/exe` cannot. `xdg-desktop-portal` is one. A call to such a
//!   service must hold an [`InspectionWindow`].
//!
//! # Attaching a debugger
//!
//! Start omp with `OMP_ALLOW_DEBUGGER=1` ([`ALLOW_DEBUGGER_ENV`]) to keep the
//! process dumpable, for `gdb -p`, `strace -p`, `perf` or core dumps. It is off
//! by default. The startup environment is overwritten all the same.

use std::io;

use parking_lot::Mutex;

/// Environment variable that keeps this process open to a debugger.
///
/// Any value except the empty string and `0` turns it on. It is read once, from
/// the process's own environment, by [`protect_process`]. It has an effect only
/// on Linux; see the [module documentation](self).
pub const ALLOW_DEBUGGER_ENV: &str = "OMP_ALLOW_DEBUGGER";

/// Whether the user's other processes may inspect this one after startup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Inspection {
	/// Refuse inspection, unless [`ALLOW_DEBUGGER_ENV`] is set.
	Refused,
	/// Leave the process open to inspection.
	///
	/// For a role that runs the user's own program with the environment it was
	/// given: every program it starts shows the same environment, so closing the
	/// role hides nothing, while its supervisor needs `/proc/<pid>/exe`.
	Allowed,
}

/// Why a process could not be protected completely.
#[derive(Debug, thiserror::Error)]
pub enum ProtectError {
	/// The memory that holds the startup environment was not found, so nothing
	/// was overwritten.
	#[error("the startup environment could not be located")]
	LocateEnvironment(#[source] io::Error),
	/// The process is still open to inspection.
	#[error("the process could not be closed to inspection")]
	RefuseInspection(#[source] io::Error),
}

/// Hides the startup environment, and on Linux the memory, of this process from
/// the user's other processes.
///
/// [`std::env`], C's `getenv` and `setenv`, and the environment that children
/// inherit work as before. The arguments are not touched. A string that the
/// environment refers to but that does not lie in the startup block was put
/// there by someone else, and is left alone. Outside macOS and Linux this does
/// nothing.
///
/// # Errors
///
/// Both steps are always tried; the first failure is returned. The process can
/// go on after an error, but it is not fully protected.
///
/// # Safety
///
/// The process must have only one thread, and nothing may hold a pointer or
/// reference into the environment. Call it as the first statement of `main`.
pub unsafe fn protect_process(inspection: Inspection) -> Result<(), ProtectError> {
	#[cfg(any(target_os = "macos", target_os = "linux"))]
	// SAFETY: the caller upholds the same contract.
	let hidden = unsafe { environment::hide() }.map_err(ProtectError::LocateEnvironment);
	#[cfg(not(any(target_os = "macos", target_os = "linux")))]
	let hidden = Ok(());

	let refuse =
		cfg!(target_os = "linux") && inspection == Inspection::Refused && !debugger_allowed();
	let closed = if refuse {
		set_dumpable(false)
			.map(|()| *OPEN_WINDOWS.lock() = Some(0))
			.map_err(ProtectError::RefuseInspection)
	} else {
		Ok(())
	};

	hidden.and(closed)
}

/// How many [`InspectionWindow`]s are open, or `None` while this process does
/// not refuse inspection and a window has nothing to do.
static OPEN_WINDOWS: Mutex<Option<usize>> = Mutex::new(None);

/// Lets the user's other processes inspect this one until it is dropped, also
/// by a panic. Made by [`allow_inspection`].
#[derive(Debug)]
#[must_use = "the process is closed again as soon as the window is dropped"]
pub struct InspectionWindow {
	counted: bool,
}

/// Opens this process to inspection for a call to a service that identifies its
/// caller through `/proc/<pid>`.
///
/// Windows can overlap: the process closes when the last one is dropped. Where
/// [`protect_process`] did not close the process (macOS,
/// [`Inspection::Allowed`], [`ALLOW_DEBUGGER_ENV`]), a window does nothing.
///
/// # What is exposed
///
/// While a window is open, every process of the user can read all memory of
/// this process and attach to it with `ptrace`, as if it were not protected.
/// That memory includes API keys and the heap copies of the environment. Only
/// `/proc/<pid>/environ` stays blank, because its strings were overwritten. The
/// kernel checks access when a file is opened, so whoever opened
/// `/proc/<pid>/mem` or attached in that time keeps the access afterwards. Hold
/// a window around the identifying call alone, never while waiting for the
/// user.
pub fn allow_inspection() -> InspectionWindow {
	let mut windows = OPEN_WINDOWS.lock();
	let Some(open) = windows.as_mut() else {
		return InspectionWindow { counted: false };
	};
	if *open == 0
		&& let Err(error) = set_dumpable(true)
	{
		tracing::warn!(?error, "the process could not be opened to inspection");
	}
	*open += 1;
	InspectionWindow { counted: true }
}

impl Drop for InspectionWindow {
	fn drop(&mut self) {
		if !self.counted {
			return;
		}
		let mut windows = OPEN_WINDOWS.lock();
		if let Some(open) = windows.as_mut() {
			*open -= 1;
			if *open == 0
				&& let Err(error) = set_dumpable(false)
			{
				tracing::error!(?error, "the process could not be closed to inspection again");
			}
		}
	}
}

fn debugger_allowed() -> bool {
	std::env::var_os(ALLOW_DEBUGGER_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

#[cfg(target_os = "linux")]
fn set_dumpable(dumpable: bool) -> io::Result<()> {
	// SAFETY: `PR_SET_DUMPABLE` takes one integer and changes only this process.
	if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, libc::c_ulong::from(dumpable), 0, 0, 0) } == 0 {
		Ok(())
	} else {
		Err(io::Error::last_os_error())
	}
}

/// Never called: only Linux has a process to close.
#[cfg(not(target_os = "linux"))]
fn set_dumpable(_: bool) -> io::Result<()> {
	Err(io::ErrorKind::Unsupported.into())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod environment {
	use std::{
		ffi::{CStr, c_char},
		io,
		ops::Range,
		ptr, slice,
	};

	use zeroize::Zeroize as _;

	/// Moves the environment to the heap and overwrites the original strings.
	///
	/// # Safety
	///
	/// As for [`protect_process`](super::protect_process).
	pub(super) unsafe fn hide() -> io::Result<()> {
		let block = startup_block()?;
		let variable = environ();
		// SAFETY: `variable` is the C library's `environ`, and the caller
		// guarantees that no other thread uses the environment.
		let mut entry = unsafe { *variable };
		if entry.is_null() {
			return Ok(());
		}
		let mut originals = Vec::new();
		loop {
			// SAFETY: `environ` is an array that ends with a null pointer, and
			// `entry` has not passed it.
			let string = unsafe { *entry };
			if string.is_null() {
				break;
			}
			originals.push(string);
			// SAFETY: this entry was not the last, so there is a next one.
			entry = unsafe { entry.add(1) };
		}

		// The copies are never freed: `getenv` hands out pointers into them for
		// the life of the process.
		let mut copies = originals
			.iter()
			// SAFETY: every environment entry is a NUL-terminated string.
			.map(|&string| unsafe { CStr::from_ptr(string) }.to_owned().into_raw())
			.collect::<Vec<*mut c_char>>();
		copies.push(ptr::null_mut());
		// SAFETY: as above. The C library replaces an array that it did not
		// allocate instead of resizing it.
		unsafe { *variable = Box::leak(copies.into_boxed_slice()).as_mut_ptr() };

		for string in originals {
			let start = string.addr();
			if !block.contains(&start) {
				continue;
			}
			// SAFETY: the string is still NUL-terminated: at most, an earlier turn
			// overwrote it with zeros.
			let length = unsafe { CStr::from_ptr(string) }.count_bytes();
			if length < block.end - start {
				// SAFETY: these bytes lie in the startup block, which is writable
				// stack memory above every frame. `environ` no longer refers to
				// them, and the caller guarantees that nothing else does.
				unsafe { slice::from_raw_parts_mut(string.cast::<u8>(), length) }.zeroize();
			}
		}
		Ok(())
	}

	#[cfg(target_os = "macos")]
	fn environ() -> *mut *mut *mut c_char {
		// SAFETY: the call has no precondition and returns a static's address.
		unsafe { libc::_NSGetEnviron() }
	}

	#[cfg(target_os = "linux")]
	fn environ() -> *mut *mut *mut c_char {
		unsafe extern "C" {
			static mut environ: *mut *mut c_char;
		}
		&raw mut environ
	}

	/// The addresses from the argument pointers, which `exec` puts right below
	/// the strings, to the end of what `KERN_PROCARGS2` returns.
	#[cfg(target_os = "macos")]
	fn startup_block() -> io::Result<Range<usize>> {
		let mut end = 0_usize;
		let mut size = size_of_val(&end);
		let mut name = [libc::CTL_KERN, libc::KERN_USRSTACK64];
		// SAFETY: `name` holds two elements, and `end` is writable for the `size`
		// bytes that this 64-bit value has.
		let result = unsafe {
			libc::sysctl(
				name.as_mut_ptr(),
				2,
				(&raw mut end).cast(),
				&raw mut size,
				ptr::null_mut(),
				0,
			)
		};
		if result != 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: the call has no precondition and returns a static's address.
		let start = unsafe { *libc::_NSGetArgv() }.addr();
		// The block lies above every frame. A lower address means that something
		// replaced `argv`, and the range would take in foreign memory.
		let frame = (&raw const size).addr();
		if frame < start && start < end {
			Ok(start..end)
		} else {
			Err(io::ErrorKind::InvalidData.into())
		}
	}

	/// The addresses that `/proc/<pid>/environ` returns.
	#[cfg(target_os = "linux")]
	fn startup_block() -> io::Result<Range<usize>> {
		parse_stat(&std::fs::read("/proc/self/stat")?)
			.ok_or_else(|| io::ErrorKind::InvalidData.into())
	}

	/// Reads `env_start` and `env_end`, fields 50 and 51, from a `stat` line.
	/// The kernel reports zero for an address that it does not disclose.
	#[cfg(target_os = "linux")]
	pub(super) fn parse_stat(stat: &[u8]) -> Option<Range<usize>> {
		// Field 2 is the command name in parentheses. It can hold any byte, so
		// count from the last parenthesis.
		let name_end = stat.iter().rposition(|&byte| byte == b')')?;
		let mut fields = str::from_utf8(&stat[name_end + 1..])
			.ok()?
			.split_ascii_whitespace()
			.skip(47);
		let start = fields.next()?.parse().ok()?;
		let end = fields.next()?.parse().ok()?;
		(start != 0 && start <= end).then_some(start..end)
	}
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
	use std::{
		env,
		io::{BufRead as _, BufReader, Write as _},
		process::{Child, ChildStdin, ChildStdout, Command, Stdio},
	};

	use super::*;

	const PROTECTED: &str = "--self-protect-test-process";
	const GRANDCHILD: &str = "--self-protect-test-grandchild";

	const KEY: &str = "OMP_SELF_PROTECT_TEST_KEY";
	const VALUE: &str = "startup-marker-5d0f7c1b";
	const REMOVED: &str = "OMP_SELF_PROTECT_TEST_REMOVED";
	const ADDED: &str = "OMP_SELF_PROTECT_TEST_ADDED";
	const FOREIGN: &str = "OMP_SELF_PROTECT_TEST_FOREIGN";

	/// Runs the two test roles before libtest starts its threads, so that the
	/// process has one thread, as it has in the first statement of `main`.
	#[used]
	#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
	#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func,mod_init_funcs"))]
	static TEST_ROLE: extern "C" fn() = {
		extern "C" fn entry() {
			let mut arguments = env::args().skip(1);
			match arguments.next().as_deref() {
				Some(PROTECTED) => protected(&arguments.next().expect("a mode")),
				Some(GRANDCHILD) => report("grandchild"),
				_ => return,
			}
			std::process::exit(0);
		}
		entry
	};

	fn report(who: &str) {
		for name in [KEY, REMOVED, ADDED] {
			println!("{who} {name}={}", env::var(name).unwrap_or_default());
		}
		#[cfg(target_os = "linux")]
		// SAFETY: `PR_GET_DUMPABLE` takes no pointer and changes nothing.
		println!("{who} dumpable={}", unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) });
	}

	/// Tells the test that a step is done and waits until it has looked.
	fn pause(step: &str) {
		println!("{step}");
		io::stdin()
			.read_line(&mut String::new())
			.expect("the test answers");
	}

	/// Opens and closes windows, and pauses at each state for the test to look.
	fn windows() {
		let first = allow_inspection();
		pause("first window");
		let second = allow_inspection();
		pause("nested window");
		drop(first);
		pause("one window left");
		drop(second);
		pause("all windows closed");
		let unwound = std::panic::catch_unwind(|| {
			let _window = allow_inspection();
			std::panic::resume_unwind(Box::new("a panic in a window"));
		});
		assert!(unwound.is_err());
		pause("window unwound");
	}

	fn protected(mode: &str) {
		pause("started");
		// A string that the C library allocated: `protect_process` must not
		// overwrite it.
		// SAFETY: this process has one thread.
		unsafe { env::set_var(FOREIGN, "foreign") };
		let name = std::ffi::CString::new(FOREIGN).expect("no NUL");
		// SAFETY: `name` is NUL-terminated.
		let foreign = unsafe { libc::getenv(name.as_ptr()) };
		assert!(!foreign.is_null());

		let inspection = if mode == "allowed" {
			Inspection::Allowed
		} else {
			Inspection::Refused
		};
		// SAFETY: this process has one thread, and `foreign` does not point into
		// the startup block.
		unsafe { protect_process(inspection) }.expect("protect the process");
		pause("protected");
		if mode == "windows" {
			windows();
		}
		// Must change nothing in the end, whether the process is closed or not.
		drop(allow_inspection());

		// SAFETY: the C library never frees a string that it replaces, and the
		// environment no longer refers to this one.
		let foreign = unsafe { std::ffi::CStr::from_ptr(foreign) };
		println!("foreign {}", foreign.to_string_lossy());
		// SAFETY: this process has one thread.
		unsafe {
			env::set_var(ADDED, "added");
			env::remove_var(REMOVED);
		}
		report("self");
		assert!(env::vars().any(|(name, value)| name == KEY && value == VALUE));
		#[cfg(target_os = "linux")]
		own_proc_files_work();

		let mut grandchild = Command::new(env::current_exe().expect("test binary"));
		grandchild.arg(GRANDCHILD);
		// Its Linux fallback lists `/proc/self/fd` in the forked child.
		crate::fd_seal::seal_undeclared(&mut grandchild, Vec::new());
		assert!(grandchild.status().expect("run the grandchild").success());
	}

	/// What omp itself does with `/proc/self` in a process it has closed.
	#[cfg(target_os = "linux")]
	fn own_proc_files_work() {
		use std::{fs, os::fd::AsRawFd as _};

		let file = fs::File::open("/proc/version").expect("open a file");
		fs::File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).expect("reopen a descriptor");
		fs::read_dir("/proc/self/fd").expect("list the descriptors");
		fs::read_link("/proc/self/exe").expect("name the executable");
		fs::read_to_string("/proc/self/status").expect("read the status");
	}

	/// A process that this test looks at from outside.
	struct Target {
		child:  Child,
		input:  ChildStdin,
		output: BufReader<ChildStdout>,
	}

	impl Target {
		fn start(inspection: &str, extra: &[(&str, &str)]) -> Self {
			let mut child = Command::new(env::current_exe().expect("test binary"))
				.args([PROTECTED, inspection])
				.env_remove(ALLOW_DEBUGGER_ENV)
				.env(KEY, VALUE)
				.env(REMOVED, "removed")
				.envs(extra.iter().copied())
				.stdin(Stdio::piped())
				.stdout(Stdio::piped())
				.spawn()
				.expect("start the test process");
			let input = child.stdin.take().expect("piped");
			let output = BufReader::new(child.stdout.take().expect("piped"));
			Self { child, input, output }
		}

		/// Waits until the process has done `step`; it then stands still.
		fn reached(&mut self, step: &str) {
			let mut line = String::new();
			self.output.read_line(&mut line).expect("read a step");
			assert_eq!(line.trim_end(), step);
		}

		fn go_on(&mut self) {
			self.input.write_all(b"\n").expect("answer the process");
		}

		/// Lets the process run to its end and returns what it reported.
		fn finish(mut self) -> Vec<String> {
			self.go_on();
			let report = self
				.output
				.lines()
				.map(|line| line.expect("read the report"));
			let report = report.collect::<Vec<_>>();
			assert!(self.child.wait().expect("wait").success(), "{report:?}");
			report
		}
	}

	fn assert_environment_works(report: &[String]) {
		assert!(report.contains(&"foreign foreign".to_owned()), "{report:?}");
		for who in ["self", "grandchild"] {
			for (name, value) in [(KEY, VALUE), (REMOVED, ""), (ADDED, "added")] {
				assert!(report.contains(&format!("{who} {name}={value}")), "{report:?}");
			}
		}
	}

	#[cfg(target_os = "macos")]
	mod outside {
		use super::*;

		/// What `ps eww` reads: the arguments and environment of process `pid`.
		fn process_arguments(pid: u32) -> Vec<u8> {
			let pid = i32::try_from(pid).expect("a process number");
			let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
			let mut bytes = vec![0_u8; 1024 * 1024];
			let mut size = bytes.len();
			// SAFETY: `name` holds three elements, and `bytes` is writable for
			// `size` bytes.
			let result = unsafe {
				libc::sysctl(
					name.as_mut_ptr(),
					3,
					bytes.as_mut_ptr().cast(),
					&raw mut size,
					std::ptr::null_mut(),
					0,
				)
			};
			assert_eq!(result, 0, "{}", io::Error::last_os_error());
			bytes.truncate(size);
			bytes
		}

		fn shows(pid: u32, text: &str) -> bool {
			process_arguments(pid)
				.windows(text.len())
				.any(|window| window == text.as_bytes())
		}

		#[test]
		fn the_startup_environment_disappears_from_the_process_arguments() {
			let mut target = Target::start("refused", &[]);
			let pid = target.child.id();
			target.reached("started");
			assert!(shows(pid, VALUE), "control: the marker is readable before protection");
			target.go_on();
			target.reached("protected");
			assert!(!shows(pid, VALUE), "the marker is still readable");
			assert!(shows(pid, PROTECTED), "the arguments were overwritten");
			assert_environment_works(&target.finish());
		}
	}

	#[cfg(target_os = "linux")]
	mod outside {
		use std::{fs, io::ErrorKind, os::unix::fs::FileExt as _};

		use super::*;

		fn holds(bytes: &[u8]) -> bool {
			bytes
				.windows(VALUE.len())
				.any(|window| window == VALUE.as_bytes())
		}

		fn environment_shows_marker(pid: u32) -> io::Result<bool> {
			fs::read(format!("/proc/{pid}/environ")).map(|bytes| holds(&bytes))
		}

		/// Searches the stack and heap of `pid` through `/proc/<pid>/mem`.
		fn memory_shows_marker(pid: u32) -> io::Result<bool> {
			let memory = fs::File::open(format!("/proc/{pid}/mem"))?;
			let maps = fs::read_to_string(format!("/proc/{pid}/maps"))?;
			for line in maps.lines().filter(|line| line.contains(" rw-p ")) {
				let (range, _) = line.split_once(' ').expect("a mapping");
				let (start, end) = range.split_once('-').expect("a range");
				let start = u64::from_str_radix(start, 16).expect("an address");
				let end = u64::from_str_radix(end, 16).expect("an address");
				let mut bytes = vec![0; usize::try_from(end - start).expect("a size")];
				// Some mappings, such as guard pages, cannot be read.
				if memory.read_exact_at(&mut bytes, start).is_ok() && holds(&bytes) {
					return Ok(true);
				}
			}
			Ok(false)
		}

		/// Makes this thread an ordinary reader. A test runner can be root, whose
		/// `CAP_SYS_PTRACE` opens every process.
		fn drop_ptrace_capability() {
			const VERSION_3: u32 = 0x2008_0522;
			const CAP_SYS_PTRACE: u32 = 19;
			let header = [VERSION_3, 0];
			// Two sets of effective, permitted and inheritable bits.
			let mut sets = [0_u32; 6];
			// SAFETY: version 3 of the call reads two words from `header` and
			// writes six to `sets`.
			let read = unsafe { libc::syscall(libc::SYS_capget, header.as_ptr(), sets.as_mut_ptr()) };
			assert_eq!(read, 0, "{}", io::Error::last_os_error());
			sets[0] &= !(1 << CAP_SYS_PTRACE);
			// SAFETY: as above, and the call only reads both.
			let written = unsafe { libc::syscall(libc::SYS_capset, header.as_ptr(), sets.as_ptr()) };
			assert_eq!(written, 0, "{}", io::Error::last_os_error());
		}

		fn started(inspection: &str, extra: &[(&str, &str)]) -> (Target, u32) {
			drop_ptrace_capability();
			let mut target = Target::start(inspection, extra);
			let pid = target.child.id();
			target.reached("started");
			assert!(environment_shows_marker(pid).expect("control: environ is readable"));
			assert!(memory_shows_marker(pid).expect("control: memory is readable"));
			target.go_on();
			target.reached("protected");
			(target, pid)
		}

		fn dumpable(report: &[String], who: &str) -> bool {
			report.contains(&format!("{who} dumpable=1"))
		}

		#[test]
		fn a_protected_process_is_closed_and_its_children_are_not() {
			let (target, pid) = started("refused", &[]);
			for file in ["environ", "mem", "maps"] {
				let error = fs::read(format!("/proc/{pid}/{file}")).expect_err(file);
				assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{file}: {error}");
			}
			let report = target.finish();
			assert_environment_works(&report);
			assert!(!dumpable(&report, "self"), "{report:?}");
			assert!(dumpable(&report, "grandchild"), "{report:?}");
		}

		#[test]
		fn a_window_opens_the_process_until_the_last_one_is_dropped() {
			let (mut target, pid) = started("windows", &[]);
			let refused = |step: &str| {
				for file in ["environ", "mem"] {
					let error = fs::File::open(format!("/proc/{pid}/{file}")).expect_err(step);
					assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{step}, {file}: {error}");
				}
			};
			refused("before");
			for step in ["first window", "nested window", "one window left"] {
				target.go_on();
				target.reached(step);
				// What the portal opens to identify its caller.
				fs::File::open(format!("/proc/{pid}/root")).expect(step);
				assert!(memory_shows_marker(pid).expect(step), "{step}");
				assert!(!environment_shows_marker(pid).expect(step), "{step}");
			}
			for step in ["all windows closed", "window unwound"] {
				target.go_on();
				target.reached(step);
				refused(step);
			}
			let report = target.finish();
			assert!(!dumpable(&report, "self"), "{report:?}");
		}

		/// The process stays readable here, so this shows that the strings
		/// themselves are gone, and that the arguments are not.
		#[test]
		fn the_startup_environment_disappears_from_an_open_process() {
			let debugger: &[_] = &[(ALLOW_DEBUGGER_ENV, "1")];
			for (inspection, extra) in [("allowed", &[] as &[_]), ("refused", debugger)] {
				let (target, pid) = started(inspection, extra);
				assert!(!environment_shows_marker(pid).expect("environ is readable"), "{inspection}");
				assert!(memory_shows_marker(pid).expect("a debugger can read"), "{inspection}");
				let arguments = fs::read_to_string(format!("/proc/{pid}/cmdline")).expect("cmdline");
				assert!(arguments.contains(PROTECTED), "{arguments:?}");
				let report = target.finish();
				assert_environment_works(&report);
				assert!(dumpable(&report, "self"), "{report:?}");
			}
		}

		#[test]
		fn the_block_is_read_after_a_hostile_command_name() {
			let middle = "0 ".repeat(46);
			let line = |start, end| format!("7 (a) S 1 (b) S {middle}{start} {end} 0\n");
			let parse = |line: String| environment::parse_stat(line.as_bytes());
			assert_eq!(parse(line(4096, 8192)), Some(4096..8192));
			assert_eq!(parse(line(4096, 4096)), Some(4096..4096));
			assert_eq!(parse(line(0, 0)), None);
			assert_eq!(parse("7 (a) S 1".to_owned()), None);
		}
	}
}
