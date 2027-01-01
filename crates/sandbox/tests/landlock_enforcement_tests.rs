//! Live Landlock enforcement, by the policy that the backend really builds.
//!
//! Every operation runs three times on a fresh fixture: without a sandbox,
//! which shows that it works at all, inside the grants and outside them. The
//! tests skip on a kernel without the required Landlock version, except in a
//! run that sets `OMP_REQUIRE_LIVE_LANDLOCK`, where they fail.

#![cfg(target_os = "linux")]

use std::{
	collections::BTreeMap,
	env,
	ffi::CString,
	fs::{self, File, OpenOptions},
	io::{self, Write as _},
	net::{Ipv4Addr, TcpListener, TcpStream},
	os::{
		fd::AsRawFd as _,
		linux::net::SocketAddrExt as _,
		unix::{
			fs::symlink,
			net::{SocketAddr, UnixListener, UnixStream},
		},
	},
	path::Path,
	process::{Command, exit},
};

use omp_sandbox::{Backend, Capability, NetworkMode, Runner, SandboxSpec, WriteMode};
use tempfile::TempDir;

/// Makes this image perform one operation, print its error number and exit.
const PROBE_ARG: &str = "--landlock-probe";

// The Landlock helper and the sandboxed command are this image again.
#[used]
#[unsafe(link_section = ".init_array")]
static CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		let mut args = env::args().skip(1);
		match args.next().as_deref() {
			Some(omp_sandbox::HIDDEN_CHILD_ARG) => {
				if let Err(error) = omp_sandbox::run_child_entry() {
					eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
				}
				exit(1);
			},
			Some(PROBE_ARG) => {
				let args: Vec<String> = args.collect();
				let errno = match operate(&args) {
					Ok(()) => 0,
					Err(error) => error.raw_os_error().unwrap_or(-1),
				};
				println!("{errno}");
				exit(0);
			},
			_ => {},
		}
	}
	entry
};

fn check(result: libc::c_int) -> io::Result<()> {
	if result < 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

fn operate(args: &[String]) -> io::Result<()> {
	let args: Vec<&str> = args.iter().map(String::as_str).collect();
	let c_path = |path: &str| CString::new(path).map_err(io::Error::other);
	match args[..] {
		["read", path] => fs::read(path).map(drop),
		["list", path] => fs::read_dir(path).map(drop),
		["execute", path] => Command::new(path).status().map(drop),
		["write", path] => OpenOptions::new()
			.write(true)
			.open(path)?
			.write_all(b"changed"),
		// SAFETY: the path is a C string that outlives the call.
		["truncate", path] => check(unsafe { libc::truncate(c_path(path)?.as_ptr(), 0) }),
		// Truncates without write access to the content, which has a right of its own.
		// SAFETY: as above; the descriptor lives until this process exits.
		["open_truncate", path] => {
			check(unsafe { libc::open(c_path(path)?.as_ptr(), libc::O_RDONLY | libc::O_TRUNC) })
		},
		["create", path] => File::create_new(path).map(drop),
		["mkdir", path] => fs::create_dir(path),
		["symlink", path] => symlink("target", path),
		// SAFETY: the path is a C string that outlives the call.
		["fifo", path] => check(unsafe { libc::mkfifo(c_path(path)?.as_ptr(), 0o600) }),
		["unlink", path] => fs::remove_file(path),
		["rmdir", path] => fs::remove_dir(path),
		["rename", from, to] => fs::rename(from, to),
		["link", from, to] => fs::hard_link(from, to),
		["terminal_number", device] => {
			let device = File::open(device)?;
			let mut number: libc::c_uint = 0;
			// SAFETY: the call writes one unsigned integer to `number`.
			check(unsafe { libc::ioctl(device.as_raw_fd(), libc::TIOCGPTN, &mut number) })
		},
		["connect", port] => {
			let port = port.parse().map_err(io::Error::other)?;
			TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map(drop)
		},
		["bind"] => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map(drop),
		["abstract", name] => {
			UnixStream::connect_addr(&SocketAddr::from_abstract_name(name)?).map(drop)
		},
		_ => Err(io::Error::other("unknown operation")),
	}
}

/// The error number of an operation, 0 for success.
fn errno_of(command: &mut Command, what: &str) -> i32 {
	let output = command.output().expect("launch the probe");
	assert!(output.status.success(), "{what}: {}", String::from_utf8_lossy(&output.stderr));
	String::from_utf8_lossy(&output.stdout)
		.trim()
		.parse()
		.unwrap_or_else(|_| panic!("{what} printed {output:?}"))
}

fn on_host(args: &[&str]) -> i32 {
	let image = env::current_exe().expect("test image");
	errno_of(Command::new(image).arg(PROBE_ARG).args(args), &format!("{args:?} on the host"))
}

fn in_sandbox(args: &[&str], configure: impl FnOnce(&mut SandboxSpec)) -> i32 {
	let mut spec = SandboxSpec::new(env::current_exe().expect("test image"));
	spec.arg(PROBE_ARG).args(args);
	spec.tolerate_missing(Capability::IpcRestrict);
	configure(&mut spec);
	let runner = Runner::for_backend(Backend::Landlock);
	let plan = runner.compile(&spec).expect("Landlock plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Landlock");
	errno_of(&mut prepared.command().expect("command"), &format!("{args:?} in the sandbox"))
}

fn live_landlock_available() -> bool {
	if omp_sandbox::backend_status(Backend::Landlock).is_available() {
		return true;
	}
	assert!(
		env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(),
		"OMP_REQUIRE_LIVE_LANDLOCK is set but Landlock is unavailable"
	);
	eprintln!("skipped: Landlock is unavailable");
	false
}

/// Two like directories in one file system: `in` is granted, `out` is not.
struct Fixture(TempDir);

impl Fixture {
	fn new() -> Self {
		let root = tempfile::tempdir_in("/var/tmp").expect("fixture");
		for place in ["in", "out"] {
			let place = root.path().join(place);
			fs::create_dir_all(place.join("empty")).expect("directories");
			fs::write(place.join("file"), "data").expect("file");
			fs::copy("/bin/true", place.join("program")).expect("program");
		}
		Self(root)
	}

	fn path(&self, name: &str) -> String {
		self
			.0
			.path()
			.join(name)
			.into_os_string()
			.into_string()
			.expect("UTF-8 path")
	}

	/// Every entry with its type and, for a small file, its content.
	fn state(&self) -> BTreeMap<String, String> {
		fn walk(directory: &Path, state: &mut BTreeMap<String, String>) {
			for entry in fs::read_dir(directory).expect("list") {
				let path = entry.expect("entry").path();
				let data = fs::symlink_metadata(&path).expect("metadata");
				let mut text = format!("{:?} {}", data.file_type(), data.len());
				if data.is_file() && data.len() < 64 {
					text += &fs::read_to_string(&path).expect("content");
				}
				state.insert(path.display().to_string(), text);
				if data.is_dir() {
					walk(&path, state);
				}
			}
		}
		let mut state = BTreeMap::new();
		walk(self.0.path(), &mut state);
		state
	}
}

/// Runs `operation` on `names` of a fresh fixture, sandboxed with a write grant
/// on `in` or not at all. Returns its error number and whether it changed
/// anything.
fn change(sandboxed: bool, operation: &str, names: &[&str]) -> (i32, bool) {
	let fixture = Fixture::new();
	let before = fixture.state();
	let paths: Vec<String> = names.iter().map(|name| fixture.path(name)).collect();
	let mut args = vec![operation];
	args.extend(paths.iter().map(String::as_str));
	let errno = if sandboxed {
		in_sandbox(&args, |spec| {
			spec.set_write(WriteMode::Scoped);
			spec.allow_write(fixture.path("in")).expect("write grant");
		})
	} else {
		on_host(&args)
	};
	(errno, fixture.state() != before)
}

#[test]
fn live_landlock_changes_files_inside_the_write_grant_only() {
	if !live_landlock_available() {
		return;
	}
	for (operation, names) in [
		("write", &["file"][..]),
		("truncate", &["file"]),
		("open_truncate", &["file"]),
		("create", &["new"]),
		("mkdir", &["new"]),
		("symlink", &["new"]),
		("fifo", &["new"]),
		("unlink", &["file"]),
		("rmdir", &["empty"]),
		("rename", &["file", "new"]),
		("link", &["file", "new"]),
	] {
		let at = |place: &str| -> Vec<String> {
			names.iter().map(|name| format!("{place}/{name}")).collect()
		};
		let (inside, outside) = (at("in"), at("out"));
		let inside: Vec<&str> = inside.iter().map(String::as_str).collect();
		let outside: Vec<&str> = outside.iter().map(String::as_str).collect();
		assert_eq!(change(false, operation, &outside), (0, true), "{operation} without a sandbox");
		assert_eq!(change(true, operation, &inside), (0, true), "{operation} inside the grant");
		assert_eq!(
			change(true, operation, &outside),
			(libc::EACCES, false),
			"{operation} outside the grant"
		);
	}
}

/// A move or a link across the border would carry a file out of its rules.
#[test]
fn live_landlock_moves_and_links_nothing_across_the_border_of_the_grant() {
	if !live_landlock_available() {
		return;
	}
	for operation in ["rename", "link"] {
		for names in [["in/file", "out/new"], ["out/file", "in/new"]] {
			assert_eq!(
				change(false, operation, &names),
				(0, true),
				"{operation} {names:?} without a sandbox"
			);
			let (errno, changed) = change(true, operation, &names);
			assert!(
				[libc::EACCES, libc::EXDEV].contains(&errno) && !changed,
				"{operation} {names:?}: error {errno}, changed {changed}"
			);
		}
	}
}

#[test]
fn live_landlock_reads_and_runs_only_what_a_scoped_read_names() {
	if !live_landlock_available() {
		return;
	}
	let fixture = Fixture::new();
	let granted = fixture.path("in");
	for (operation, name) in [("read", "file"), ("list", "empty"), ("execute", "program")] {
		let inside = fixture.path(&format!("in/{name}"));
		let outside = fixture.path(&format!("out/{name}"));
		assert_eq!(on_host(&[operation, &outside]), 0, "{operation} without a sandbox");
		assert_eq!(
			in_sandbox(&[operation, &outside], |_| {}),
			0,
			"{operation} with every read allowed"
		);
		for (path, errno) in [(&inside, 0), (&outside, libc::EACCES)] {
			let result = in_sandbox(&[operation, path], |spec| {
				spec.allow_read(&granted).expect("read grant");
			});
			assert_eq!(result, errno, "{operation} {path} with a scoped read");
		}
	}
}

/// `TIOCGPTN` asks a new pseudo-terminal for its number and changes nothing.
#[test]
fn live_landlock_controls_devices_inside_the_write_grant_only() {
	if !live_landlock_available() {
		return;
	}
	let probe = ["terminal_number", "/dev/ptmx"];
	assert_eq!(on_host(&probe), 0, "without a sandbox");
	assert_eq!(in_sandbox(&probe, |_| {}), libc::EACCES, "outside the grant");
	let inside = in_sandbox(&probe, |spec| {
		spec.set_write(WriteMode::Scoped);
		spec.allow_write("/dev").expect("write grant");
	});
	assert_eq!(inside, 0, "inside the grant");
}

/// The network mode is the grant here: the backend adds no port rules, its
/// system call filter decides.
#[test]
fn live_landlock_connects_and_listens_only_in_the_modes_that_allow_it() {
	if !live_landlock_available() {
		return;
	}
	let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("server");
	let port = server.local_addr().expect("address").port().to_string();
	let name = format!("omp-landlock-test-{}", std::process::id());
	let address = SocketAddr::from_abstract_name(&name).expect("abstract name");
	let _host = UnixListener::bind_addr(&address).expect("abstract socket");
	let refused = libc::EPERM;
	for (probe, disabled, outbound, enabled) in [
		(&["connect", port.as_str()][..], refused, 0, 0),
		(&["bind"], refused, refused, 0),
		(&["abstract", name.as_str()], refused, refused, 0),
	] {
		assert_eq!(on_host(probe), 0, "{probe:?} without a sandbox");
		for (network, errno) in [
			(NetworkMode::Disabled, disabled),
			(NetworkMode::Outbound, outbound),
			(NetworkMode::Enabled, enabled),
		] {
			let result = in_sandbox(probe, |spec| {
				spec.set_network(network);
			});
			assert_eq!(result, errno, "{probe:?}, network {network}");
		}
	}
}
