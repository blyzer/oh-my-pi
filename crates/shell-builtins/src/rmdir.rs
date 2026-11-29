//! `rmdir` builtin: remove empty directories.
//!
//! Diagnostics: `failed to remove directory` for ancestors, the
//! `Symbolic link not followed` hint, permission errors ignored on non-empty
//! directories under `--ignore-fail-on-non-empty`).

use std::{
	ffi::{OsStr, OsString},
	fs,
	io::{self, Write},
	path::Path,
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser};
use omp_shell::{ShellExtensions, builtins::Registration};

use crate::{
	host::{Host, Utility, format_usage, matches_parser, util},
	support::quote::Quotable,
};

mod options {
	pub const IGNORE_FAIL_NON_EMPTY: &str = "ignore-fail-on-non-empty";
	pub const PARENTS: &str = "parents";
	pub const VERBOSE: &str = "verbose";
	pub const DIRS: &str = "dirs";
}

/// Parsed `rmdir` invocation.
pub(crate) struct Rmdir {
	matches: ArgMatches,
}

matches_parser!(Rmdir, app);

struct Opts {
	ignore:  bool,
	parents: bool,
	verbose: bool,
}

impl Utility for Rmdir {
	const NAME: &'static str = "rmdir";

	fn run(self, host: &mut Host) -> i32 {
		let opts = Opts {
			ignore:  self.matches.get_flag(options::IGNORE_FAIL_NON_EMPTY),
			parents: self.matches.get_flag(options::PARENTS),
			verbose: self.matches.get_flag(options::VERBOSE),
		};
		let dirs: Vec<OsString> = self
			.matches
			.get_many::<OsString>(options::DIRS)
			.unwrap_or_default()
			.cloned()
			.collect();
		for dir in &dirs {
			if host.is_cancelled() {
				break;
			}
			remove_operand(host, dir, &opts);
		}
		host.exit_code()
	}
}

fn app() -> Command {
	Command::new(Rmdir::NAME)
		.version("0.8.0")
		.about("Remove the DIRECTORY(ies), if they are empty.")
		.override_usage(format_usage("rmdir [OPTION]... DIRECTORY..."))
		.infer_long_args(true)
		.arg(
			Arg::new(options::IGNORE_FAIL_NON_EMPTY)
				.long(options::IGNORE_FAIL_NON_EMPTY)
				.help("ignore each failure to remove a non-empty directory")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::PARENTS)
				.short('p')
				.long(options::PARENTS)
				.help(
					"remove DIRECTORY and its ancestors; e.g., 'rmdir -p a/b' is similar to 'rmdir a/b \
					 a'",
				)
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::VERBOSE)
				.short('v')
				.long(options::VERBOSE)
				.help("output a diagnostic for every directory processed")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::DIRS)
				.action(ArgAction::Append)
				.num_args(1..)
				.required(true)
				.value_parser(ValueParser::os_string())
				.value_hint(clap::ValueHint::DirPath),
		)
}

/// GNU `errno_rmdir_non_empty`: ENOTEMPTY or EEXIST.
fn is_non_empty_error(error: &io::Error) -> bool {
	matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::AlreadyExists)
}

/// GNU `errno_may_be_non_empty`: EACCES, EPERM, EROFS, EBUSY.
fn may_be_non_empty_error(error: &io::Error) -> bool {
	matches!(
		error.kind(),
		io::ErrorKind::PermissionDenied
			| io::ErrorKind::ReadOnlyFilesystem
			| io::ErrorKind::ResourceBusy
	)
}

/// GNU `ignorable_failure`.
fn ignorable(host: &Host, opts: &Opts, error: &io::Error, dir: &OsStr) -> bool {
	opts.ignore
		&& (is_non_empty_error(error)
			|| (may_be_non_empty_error(error) && directory_non_empty(host, dir)))
}

/// Whether `dir` is a readable directory holding at least one entry.
///
/// Only decides whether a failure is ignorable; nothing is mutated. A directory
/// the read policy hides is never reported as non-empty.
fn directory_non_empty(host: &Host, dir: &OsStr) -> bool {
	let path = host.resolve(dir);
	if host
		.path_policy()
		.is_some_and(|policy| policy.check_read(&path).is_err())
	{
		return false;
	}
	fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

fn verbose(host: &mut Host, dir: &OsStr) {
	let _ = writeln!(host.stdout, "rmdir: removing directory, {}", Path::new(dir).quote());
}

/// Removes the empty directory `dir`.
///
/// The entry is reached through [`Host::open_write_site`]: its physical path
/// is admitted by the installed policy, and the removal is an `unlinkat` with
/// `AT_REMOVEDIR` from a parent descriptor walked without following links, so
/// a directory swapped for a link after the admission cannot redirect it. The
/// entry's own link is not followed either: `rmdir link` fails with
/// `ENOTDIR`, as in POSIX.
#[cfg(unix)]
fn rmdir(host: &Host, dir: &OsStr) -> io::Result<()> {
	reject_dot_component(host, dir)?;
	// Linux refuses `rmdir("link/")` with `ENOTDIR`; elsewhere the trailing
	// slash resolves the link and the directory it names is removed.
	#[cfg(not(target_os = "linux"))]
	if dir.as_encoded_bytes().ends_with(b"/")
		&& let Ok(resolved) = fs::canonicalize(host.resolve(dir))
	{
		let site = host.open_write_site(resolved)?;
		return site.dir.unlink_at(&site.name, true);
	}
	let site = host.open_write_site(dir)?;
	site.dir.unlink_at(&site.name, true)
}

/// Removes the empty directory `dir` once the host's policy admits it.
#[cfg(not(unix))]
fn rmdir(host: &Host, dir: &OsStr) -> io::Result<()> {
	fs::remove_dir(host.ensure_writable(dir)?)
}

/// POSIX `rmdir(2)` refuses a final `.` (`EINVAL`) or `..` (`ENOTEMPTY`) once
/// the directory holding it resolves. Resolving them to the directory they
/// stand for, as [`Host::open_write_site`] does for other mutations, would
/// make `rmdir e/.` remove `e` and `rmdir x/..` the working directory.
#[cfg(unix)]
fn reject_dot_component(host: &Host, dir: &OsStr) -> io::Result<()> {
	use std::os::unix::ffi::OsStrExt;

	let bytes = dir.as_bytes();
	let end = bytes
		.iter()
		.rposition(|byte| *byte != b'/')
		.map_or(0, |i| i + 1);
	let trimmed = &bytes[..end];
	let start = trimmed
		.iter()
		.rposition(|byte| *byte == b'/')
		.map_or(0, |i| i + 1);
	let refusal = match &trimmed[start..] {
		b"." => io::Error::from_raw_os_error(libc::EINVAL),
		b".." => io::Error::from_raw_os_error(libc::ENOTEMPTY),
		_ => return Ok(()),
	};
	let parent = if start == 0 {
		OsStr::new(".")
	} else {
		OsStr::from_bytes(&trimmed[..start])
	};
	if !fs::metadata(host.resolve(parent))?.is_dir() {
		return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
	}
	Err(refusal)
}

fn remove_operand(host: &mut Host, dir: &OsStr, opts: &Opts) {
	if opts.verbose {
		verbose(host, dir);
	}
	let Err(error) = rmdir(host, dir) else {
		if opts.parents {
			remove_parents(host, dir, opts);
		}
		return;
	};
	if ignorable(host, opts, &error, dir) {
		return;
	}
	let quoted = Path::new(dir).quote();
	if error.kind() == io::ErrorKind::NotADirectory && symlink_with_trailing_slash(host, dir) {
		host.error(format_args!("failed to remove {quoted}: Symbolic link not followed"), 1);
	} else {
		host.error(format_args!("failed to remove {quoted}: {}", strip_errno(&error)), 1);
	}
}

/// GNU's diagnosis of `rmdir symlink/` failing with ENOTDIR (Linux): the
/// operand ends in `/`, names a directory (or can't be followed for another
/// reason), and its last component is a symlink.
fn symlink_with_trailing_slash(host: &Host, dir: &OsStr) -> bool {
	let bytes = dir.as_encoded_bytes();
	if bytes.last() != Some(&b'/') {
		return false;
	}
	match fs::metadata(host.resolve(dir)) {
		Ok(meta) if !meta.is_dir() => return false,
		Err(error) if error.kind() == io::ErrorKind::NotADirectory => return false,
		_ => {},
	}
	let stripped = strip_trailing_slashes(bytes);
	// SAFETY: `stripped` is a prefix of `bytes` ending before an ASCII `/`.
	let stripped = unsafe { OsStr::from_encoded_bytes_unchecked(stripped) };
	fs::symlink_metadata(host.resolve(stripped)).is_ok_and(|meta| meta.is_symlink())
}

/// GNU `strip_trailing_slashes`: drops trailing `/`s but keeps a lone root.
fn strip_trailing_slashes(bytes: &[u8]) -> &[u8] {
	let mut end = bytes.len();
	while end > 1 && bytes[end - 1] == b'/' {
		end -= 1;
	}
	&bytes[..end]
}

/// GNU `remove_parents`: removes each ancestor named in `dir`, stopping at the
/// first failure.
fn remove_parents(host: &mut Host, dir: &OsStr, opts: &Opts) {
	let mut current = strip_trailing_slashes(dir.as_encoded_bytes());
	loop {
		if host.is_cancelled() {
			return;
		}
		let Some(mut slash) = current.iter().rposition(|&b| b == b'/') else {
			return;
		};
		while slash > 0 && current[slash] == b'/' {
			slash -= 1;
		}
		current = &current[..=slash];
		// SAFETY: `current` is a prefix of the operand cut just before an ASCII `/`
		// (or the lone leading `/`), which is a valid encoded-bytes boundary.
		let parent = unsafe { OsStr::from_encoded_bytes_unchecked(current) };
		if opts.verbose {
			verbose(host, parent);
		}
		if let Err(error) = rmdir(host, parent) {
			if !ignorable(host, opts, &error, parent) {
				host.error(
					format_args!(
						"failed to remove directory {}: {}",
						Path::new(parent).quote(),
						strip_errno(&error)
					),
					1,
				);
			}
			return;
		}
	}
}

/// Formats an I/O error without its platform-specific numeric errno suffix.
fn strip_errno(error: &io::Error) -> String {
	let mut message = error.to_string();
	if let Some(position) = message.find(" (os error ") {
		message.truncate(position);
	}
	message
}

/// Creates the `rmdir` builtin registration.
pub(crate) fn rmdir_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Rmdir, SE>()
}

#[cfg(test)]
mod tests {
	use std::{fs, path::PathBuf};

	use super::*;
	use crate::host::run_util;

	fn run(cwd: &Path, args: &[&str]) -> (i32, String, String) {
		let (code, capture) = run_util::<Rmdir>(args, "", cwd.to_path_buf());
		(code, capture.out(), capture.err())
	}

	fn tempdir() -> (tempfile::TempDir, PathBuf) {
		let dir = tempfile::tempdir().unwrap();
		let canon = fs::canonicalize(dir.path()).unwrap();
		(dir, canon)
	}

	#[test]
	fn removes_empty_dir_relative_to_host_cwd() {
		let (_d, root) = tempdir();
		fs::create_dir(root.join("e")).unwrap();
		assert_eq!(run(&root, &["e"]), (0, String::new(), String::new()));
		assert!(!root.join("e").exists());
	}

	#[test]
	fn non_empty_fails_unless_ignored() {
		let (_d, root) = tempdir();
		fs::create_dir_all(root.join("n/x")).unwrap();
		assert_eq!(
			run(&root, &["n"]),
			(1, String::new(), "rmdir: failed to remove 'n': Directory not empty\n".into())
		);
		assert_eq!(
			run(&root, &["--ignore-fail-on-non-empty", "n"]),
			(0, String::new(), String::new())
		);
		assert!(root.join("n/x").exists());
	}

	#[test]
	fn parents_removes_every_ancestor() {
		let (_d, root) = tempdir();
		fs::create_dir_all(root.join("a/b/c")).unwrap();
		assert_eq!(run(&root, &["-p", "a//b/c/"]), (0, String::new(), String::new()));
		assert!(!root.join("a").exists());
	}

	#[test]
	fn parents_verbose_stops_at_non_empty_ancestor() {
		let (_d, root) = tempdir();
		fs::create_dir_all(root.join("p/q/r")).unwrap();
		fs::create_dir(root.join("p/s")).unwrap();
		assert_eq!(
			run(&root, &["-pv", "p/q/r"]),
			(
				1,
				"rmdir: removing directory, 'p/q/r'\nrmdir: removing directory, 'p/q'\nrmdir: \
				 removing directory, 'p'\n"
					.into(),
				"rmdir: failed to remove directory 'p': Directory not empty\n".into()
			)
		);
		fs::create_dir_all(root.join("p/q")).unwrap();
		assert_eq!(
			run(&root, &["-p", "--ignore-fail-on-non-empty", "p/q"]),
			(0, String::new(), String::new())
		);
	}

	#[test]
	fn missing_and_file_operands_continue() {
		let (_d, root) = tempdir();
		fs::write(root.join("f"), "").unwrap();
		fs::create_dir(root.join("e")).unwrap();
		assert_eq!(
			run(&root, &["x", "f", "e"]),
			(
				1,
				String::new(),
				"rmdir: failed to remove 'x': No such file or directory\nrmdir: failed to remove 'f': \
				 Not a directory\n"
					.into()
			)
		);
		assert!(!root.join("e").exists());
	}

	#[cfg(unix)]
	#[test]
	fn symlink_without_slash_is_not_a_directory() {
		let (_d, root) = tempdir();
		fs::create_dir(root.join("d")).unwrap();
		std::os::unix::fs::symlink("d", root.join("l")).unwrap();
		assert_eq!(
			run(&root, &["l"]),
			(1, String::new(), "rmdir: failed to remove 'l': Not a directory\n".into())
		);
	}

	/// Linux refuses `rmdir("l/")` with ENOTDIR and GNU explains why; macOS
	/// removes the target directory.
	#[cfg(unix)]
	#[test]
	fn symlink_with_trailing_slash_follows_platform() {
		let (_d, root) = tempdir();
		fs::create_dir(root.join("d")).unwrap();
		std::os::unix::fs::symlink("d", root.join("l")).unwrap();
		let result = run(&root, &["l/"]);
		if cfg!(target_os = "linux") {
			assert_eq!(
				result,
				(1, String::new(), "rmdir: failed to remove 'l/': Symbolic link not followed\n".into())
			);
		} else {
			assert_eq!(result, (0, String::new(), String::new()));
			assert!(!root.join("d").exists());
		}
	}

	#[test]
	fn dot_operand_is_invalid() {
		let (_d, root) = tempdir();
		fs::create_dir(root.join("e")).unwrap();
		assert_eq!(
			run(&root, &["e/."]),
			(1, String::new(), "rmdir: failed to remove 'e/.': Invalid argument\n".into())
		);
		assert!(root.join("e").exists());
	}

	/// Linux refuses a final `..` with ENOTEMPTY; Windows must not fold it away
	/// and remove the parent (here the empty working directory).
	#[cfg(any(target_os = "linux", windows))]
	#[test]
	fn dot_dot_operand_is_refused() {
		let (_d, root) = tempdir();
		assert_eq!(
			run(&root, &["x/.."]),
			(1, String::new(), "rmdir: failed to remove 'x/..': No such file or directory\n".into())
		);
		fs::create_dir(root.join("e")).unwrap();
		assert_eq!(
			run(&root, &["e/.."]),
			(1, String::new(), "rmdir: failed to remove 'e/..': Directory not empty\n".into())
		);
		assert_eq!(
			run(&root, &["--ignore-fail-on-non-empty", "e/.."]),
			(0, String::new(), String::new())
		);
		assert!(root.join("e").exists());
	}

	#[cfg(windows)]
	#[test]
	fn normalized_operands_do_not_remove_another_directory() {
		for operand in ["e.", "e ", "e./child"] {
			let (dir, root) = tempdir();
			fs::create_dir(root.join("e")).unwrap();
			if operand == "e./child" {
				fs::create_dir(root.join("e/child")).unwrap();
			}
			fs::create_dir(root.join("victim")).unwrap();
			for cwd in [root.as_path(), dir.path()] {
				assert_eq!(run(cwd, &[operand]).0, 1, "{operand}");
				assert!(root.join("e").is_dir(), "{operand}");
				if operand == "e./child" {
					assert!(root.join("e/child").is_dir(), "{operand}");
				}
				assert!(root.join("victim").is_dir(), "{operand}");
			}
		}
	}

	/// A verbatim cwd is accessed literally, so its trailing-dot components
	/// must not make every relative operand unremovable.
	#[cfg(windows)]
	#[test]
	fn verbatim_cwd_components_are_not_scanned() {
		let (_dir, root) = tempdir();
		let literal = root.join("literal.");
		fs::create_dir(&literal).unwrap();
		fs::create_dir(literal.join("child")).unwrap();
		assert_eq!(run(&literal, &["child"]), (0, String::new(), String::new()));
		assert!(!literal.join("child").exists());
	}

	#[cfg(windows)]
	#[test]
	fn explicit_verbatim_operands_keep_literal_trailing_dots() {
		let (_dir, root) = tempdir();
		let literal = root.join("literal.");
		fs::create_dir(&literal).unwrap();
		assert_eq!(run(&root, &[literal.to_str().unwrap()]).0, 0);
		assert!(!literal.exists());
	}
}
