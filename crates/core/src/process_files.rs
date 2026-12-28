//! Files that procfs keeps for a process: its environment, its memory, its
//! descriptors.
//!
//! omp's own file tools open paths in the host process, whose environment holds
//! provider keys. They ask here before an open and after it, because a path can
//! change in between. Only Linux has such files; elsewhere every answer is no.

use std::{
	fs::{self, File},
	io::{self, Read as _},
	path::{Path, PathBuf},
};

use thiserror::Error;

/// A path that is a process's own directory in procfs, or lies in one.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error(
	"refused: {} belongs to a running process and can expose its memory or environment",
	.path.display()
)]
pub struct ProcessFileRefused {
	/// The refused path.
	pub path: PathBuf,
}

impl From<ProcessFileRefused> for io::Error {
	fn from(refused: ProcessFileRefused) -> Self {
		Self::new(io::ErrorKind::PermissionDenied, refused)
	}
}

/// Opens the `resolved` path read-only unless it is a process's own file.
///
/// # Errors
///
/// A refusal is [`io::ErrorKind::PermissionDenied`] carrying
/// [`ProcessFileRefused`]; every other error is the open's own.
pub fn open_file(resolved: &Path) -> io::Result<File> {
	let refused = || ProcessFileRefused { path: resolved.to_path_buf() };
	if names_process(resolved) {
		return Err(refused().into());
	}
	#[cfg(all(test, target_os = "linux"))]
	swap_tests::pause();
	let file = File::open(resolved)?;
	if is_process_file(&file) {
		return Err(refused().into());
	}
	Ok(file)
}

/// [`std::fs::read`] for a path that is not resolved yet, refusing a process's
/// own file.
///
/// # Errors
///
/// As [`open_file`]. A path that opens but does not resolve is refused too:
/// only a link procfs keeps for an open descriptor does that.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
	let mut bytes = Vec::new();
	open_unresolved(path)?.read_to_end(&mut bytes)?;
	Ok(bytes)
}

/// [`std::fs::read_to_string`] for a path that is not resolved yet, refusing a
/// process's own file.
///
/// # Errors
///
/// As [`read`], and [`io::ErrorKind::InvalidData`] for text that is not UTF-8.
pub fn read_to_string(path: &Path) -> io::Result<String> {
	io::read_to_string(open_unresolved(path)?)
}

/// [`std::fs::copy`] that refuses to copy a process's own file: the copy would
/// be a plain file that no later check can tell apart.
///
/// # Errors
///
/// As [`read`], and those of writing `to`.
#[cfg(target_os = "linux")]
pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
	use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

	let mut source = open_unresolved(from)?;
	let metadata = source.metadata()?;
	if !metadata.is_file() {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"the source path is not an existing regular file",
		));
	}
	let permissions = metadata.permissions();
	let mut target = fs::OpenOptions::new()
		.write(true)
		.create(true)
		.truncate(true)
		.mode(permissions.mode())
		.open(to)?;
	// The mode above is cut by the umask, and an existing file keeps its own.
	if target.metadata()?.is_file() {
		target.set_permissions(permissions)?;
	}
	io::copy(&mut source, &mut target)
}

/// [`std::fs::copy`]: only Linux has process files to refuse.
///
/// # Errors
///
/// Those of [`std::fs::copy`].
#[cfg(not(target_os = "linux"))]
pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
	fs::copy(from, to)
}

fn open_unresolved(path: &Path) -> io::Result<File> {
	if !cfg!(target_os = "linux") {
		return File::open(path);
	}
	match fs::canonicalize(path) {
		Ok(resolved) => open_file(&resolved),
		Err(_) if fs::metadata(path).is_ok() => {
			Err(ProcessFileRefused { path: path.to_path_buf() }.into())
		},
		Err(error) => Err(error),
	}
}

/// Whether `path` lies in the main procfs outside every numbered directory.
/// Only there does a path tell that no process is behind it: procfs or one
/// process's directory can be mounted anywhere else under any name.
#[cfg(target_os = "linux")]
fn in_shared_procfs(path: &Path) -> bool {
	path.strip_prefix("/proc").is_ok_and(|inside| {
		!inside.components().any(|component| {
			component
				.as_os_str()
				.as_encoded_bytes()
				.iter()
				.all(u8::is_ascii_digit)
		})
	})
}

/// Whether the resolved `path` can be a process's own directory in procfs or
/// lie in one: a numbered directory of `/proc`, where `self` and
/// `thread-self` resolve, or anything on a procfs mounted elsewhere.
///
/// A final link is judged as the link, not as its target. What is missing or
/// unreachable has nothing to open, so its directory decides, and
/// [`is_process_file`] judges the descriptor if it appears before the open.
/// Any other failure to inspect counts as a process.
#[cfg(target_os = "linux")]
pub fn names_process(path: &Path) -> bool {
	use rustix::{
		fs::{PROC_SUPER_MAGIC, statfs},
		io::Errno,
	};

	if path.starts_with("/proc") {
		return !in_shared_procfs(path);
	}
	for prefix in path.ancestors() {
		match statfs(prefix) {
			Ok(filesystem) if filesystem.f_type != PROC_SUPER_MAGIC => return false,
			Err(Errno::NOENT | Errno::NOTDIR | Errno::ACCESS) => {},
			// `statfs` followed a link; the link itself lies in its directory.
			_ if fs::symlink_metadata(prefix).is_ok_and(|metadata| metadata.is_symlink()) => {},
			_ => return true,
		}
	}
	false
}

/// Only Linux's procfs opens a process's memory and environment as files.
#[cfg(not(target_os = "linux"))]
pub const fn names_process(_path: &Path) -> bool {
	false
}

/// Whether the open `file` can be one procfs keeps for a process. On procfs
/// only a path in the main `/proc`, outside its numbered directories, clears
/// it; the path is the one the kernel reports for the descriptor. A descriptor
/// that cannot be inspected counts as a process's.
#[cfg(target_os = "linux")]
pub fn is_process_file(file: &File) -> bool {
	use std::os::fd::AsRawFd as _;

	match rustix::fs::fstatfs(file) {
		Ok(filesystem) if filesystem.f_type != rustix::fs::PROC_SUPER_MAGIC => false,
		Ok(_) => fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
			.map_or(true, |path| !in_shared_procfs(&path)),
		Err(_) => true,
	}
}

/// See [`names_process`].
#[cfg(not(target_os = "linux"))]
pub const fn is_process_file(_file: &File) -> bool {
	false
}

#[cfg(all(test, target_os = "linux"))]
#[path = "process_files_swap_tests.rs"]
mod swap_tests;

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use std::{
		env,
		os::{fd::AsRawFd as _, unix::fs::symlink},
		process::Command,
	};

	use super::*;

	/// Names the directory a process was bound to, in the re-run of
	/// [`a_process_bound_to_another_name_is_refused`].
	const BOUND: &str = "OMP_TEST_BOUND_PROCESS";

	#[test]
	fn only_the_unnumbered_part_of_the_main_procfs_is_shared() {
		for path in ["/proc", "/proc/meminfo", "/proc/sys/kernel/ostype"] {
			assert!(in_shared_procfs(Path::new(path)), "{path}");
		}
		// The last three are what the kernel reports for a process bound
		// elsewhere, a second procfs, and a mount out of reach.
		for path in [
			"/proc/1",
			"/proc/1/environ",
			"/proc/1/task/1/environ",
			"/proc/fs/1/environ",
			"/mnt/bound/environ",
			"/mnt/proc/meminfo",
			"/environ",
		] {
			assert!(!in_shared_procfs(Path::new(path)), "{path}");
		}
	}

	/// Binds a process's own directory to a name without a number, in a user
	/// namespace of its own, and re-runs itself there.
	#[test]
	fn a_process_bound_to_another_name_is_refused() {
		if let Some(bound) = env::var_os(BOUND).map(PathBuf::from) {
			for name in ["environ", "maps"] {
				let path = bound.join(name);
				let opened = File::open(&path).expect("the bind mount is readable");
				assert!(names_process(&path), "{name} by path");
				assert!(is_process_file(&opened), "{name} by descriptor");
				assert!(open_file(&path).is_err(), "{name} opened");
				assert!(read(&path).is_err(), "{name} read");
			}
			assert!(names_process(&bound));
			assert!(names_process(&bound.join("absent")));
			return;
		}
		let directory = tempfile::tempdir().expect("directory");
		let bound = directory.path().join("bound");
		fs::create_dir(&bound).expect("mount point");
		let in_namespace = || {
			let mut command = Command::new("unshare");
			command
				.args(["--user", "--map-root-user", "--mount", "sh", "-c"])
				.arg("mount --rbind \"/proc/$$\" \"$0\" && exec \"$@\"")
				.arg(&bound);
			command
		};
		let allowed = in_namespace().arg("true").output();
		if !allowed.is_ok_and(|output| output.status.success()) {
			// This host lets no unprivileged user namespace bind a process.
			// `only_the_unnumbered_part_of_the_main_procfs_is_shared` still judges
			// the paths the kernel reports for such a mount.
			return;
		}
		let output = in_namespace()
			.arg(env::current_exe().expect("test binary"))
			.args(["--exact", "process_files::tests::a_process_bound_to_another_name_is_refused"])
			.env(BOUND, &bound)
			.output()
			.expect("re-run");
		let report = String::from_utf8_lossy(&output.stdout);
		assert!(output.status.success() && report.contains("1 passed"), "{report}");
	}

	#[test]
	fn a_link_is_judged_as_the_link_and_a_read_as_its_target() {
		let directory = tempfile::tempdir().expect("directory");
		let shared = directory.path().join("shared");
		symlink("/proc/version", &shared).expect("shared link");
		let process = directory.path().join("process");
		symlink("/proc/self/environ", &process).expect("process link");
		assert!(!names_process(&shared));
		assert!(!names_process(&process));

		assert!(
			read_to_string(&shared)
				.expect("shared file")
				.starts_with("Linux")
		);
		let held = File::open("/proc/self/environ").expect("held descriptor");
		let descriptor = PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd()));
		let (pipe, _writer) = io::pipe().expect("pipe");
		let unresolvable = PathBuf::from(format!("/dev/fd/{}", pipe.as_raw_fd()));
		for path in [&process, &descriptor, &unresolvable] {
			let error = read(path).map(drop).expect_err("process file");
			assert!(
				error
					.get_ref()
					.is_some_and(|source| source.is::<ProcessFileRefused>()),
				"{}",
				path.display()
			);
		}
	}

	#[test]
	fn copy_keeps_the_mode_and_leaves_no_copy_of_a_process_file() {
		use std::os::unix::fs::PermissionsExt as _;

		let directory = tempfile::tempdir().expect("directory");
		let from = directory.path().join("from");
		let to = directory.path().join("to");
		fs::write(&from, "contents").expect("source");
		fs::set_permissions(&from, fs::Permissions::from_mode(0o750)).expect("source mode");
		fs::write(&to, "a longer old text").expect("old target");
		assert_eq!(copy(&from, &to).expect("copy"), 8);
		assert_eq!(fs::read_to_string(&to).expect("target"), "contents");
		let mode = fs::metadata(&to).expect("target metadata").permissions();
		assert_eq!(mode.mode() & 0o777, 0o750);

		let link = directory.path().join("link");
		symlink("/proc/self/environ", &link).expect("process link");
		let leaked = directory.path().join("leaked");
		let error = copy(&link, &leaked).expect_err("process file");
		assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
		assert!(!leaked.exists());
	}

	#[test]
	fn reads_keep_the_errors_of_std() {
		let directory = tempfile::tempdir().expect("directory");
		let binary = directory.path().join("binary");
		fs::write(&binary, b"\xff").expect("binary file");
		assert_eq!(read(&binary).expect("bytes"), b"\xff");
		let kind = |path: &Path| read_to_string(path).expect_err("no text").kind();
		assert_eq!(kind(&binary), io::ErrorKind::InvalidData);
		assert_eq!(kind(&directory.path().join("absent")), io::ErrorKind::NotFound);
	}

	#[test]
	fn open_file_refuses_a_process_before_and_after_the_open() {
		// The first is caught by its name. `self` is a link the caller did not
		// resolve, so only the opened descriptor shows where it leads.
		let own = PathBuf::from(format!("/proc/{}/environ", std::process::id()));
		assert!(names_process(&own));
		assert!(!names_process(Path::new("/proc/self/environ")));
		for path in [own.as_path(), Path::new("/proc/self/environ")] {
			let error = open_file(path).expect_err("process file");
			assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
			let refused = error
				.get_ref()
				.and_then(|source| source.downcast_ref::<ProcessFileRefused>())
				.expect("typed refusal");
			assert_eq!(refused.path, path);
			assert_eq!(
				error.to_string(),
				format!(
					"refused: {} belongs to a running process and can expose its memory or environment",
					path.display()
				)
			);
		}
	}

	#[test]
	fn open_file_opens_everything_else() {
		let directory = tempfile::tempdir().expect("directory");
		let numeric = directory.path().join("123");
		fs::write(&numeric, "plain").expect("numeric file");
		for path in [Path::new("/proc/meminfo"), Path::new("/proc/version"), &numeric] {
			assert!(open_file(path).is_ok(), "{}", path.display());
		}
		let missing = open_file(&directory.path().join("absent")).expect_err("missing file");
		assert_eq!(missing.kind(), io::ErrorKind::NotFound);
	}
}
