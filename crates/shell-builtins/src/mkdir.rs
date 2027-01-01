//! `mkdir` builtin: create directories.
//!
//! Ported from uutils coreutils 0.8.0.

use std::{
	ffi::OsString,
	fmt::{self, Display},
	io::{self, Write},
	path::{self, Path},
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser, parser::ValuesRef};
use omp_shell::{ShellExtensions, builtins::Registration};

#[cfg(unix)]
#[cfg(not(windows))]
use crate::support::mode;
#[cfg(all(unix, target_os = "linux"))]
use crate::support::xattr as fsxattr;
use crate::{
	host::{Host, Utility, format_usage, matches_parser, util},
	support::{fsutil, place::Place, quote::Quotable},
};

const DEFAULT_PERM: u32 = 0o777;

mod options {
	pub const MODE: &str = "mode";
	pub const PARENTS: &str = "parents";
	pub const VERBOSE: &str = "verbose";
	pub const DIRS: &str = "dirs";
	pub const SECURITY_CONTEXT: &str = "z";
	pub const CONTEXT: &str = "context";
}

struct Config {
	recursive: bool,
	mode:      u32,
	/// Whether `-m` gave the mode.
	exact:     bool,
	verbose:   bool,
}

#[cfg(windows)]
fn get_mode(_matches: &ArgMatches, _umask: u32) -> Result<u32, String> {
	Ok(DEFAULT_PERM)
}

#[cfg(not(windows))]
fn get_mode(matches: &ArgMatches, umask: u32) -> Result<u32, String> {
	if let Some(mode_arg) = matches.get_one::<String>(options::MODE) {
		mode::parse_chmod(DEFAULT_PERM, mode_arg, true, umask)
	} else {
		// If no mode argument is specified, return the mode derived from umask.
		Ok(!umask & DEFAULT_PERM)
	}
}

#[derive(Debug)]
enum MkdirError {
	Message(String),
	Io { context: Option<String>, source: io::Error },
}

impl MkdirError {
	fn io(source: io::Error) -> Self {
		Self::Io { context: None, source }
	}

	#[cfg(all(unix, target_os = "linux"))]
	fn io_with_context(source: io::Error, context: String) -> Self {
		Self::Io { context: Some(context), source }
	}
}

impl Display for MkdirError {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Message(message) => formatter.write_str(message),
			Self::Io { context, source } => {
				if let Some(context) = context {
					write!(formatter, "{context}: ")?;
				}
				formatter.write_str(&normalized_io_message(source))
			},
		}
	}
}

fn normalized_io_message(error: &io::Error) -> String {
	if error.raw_os_error().is_none() {
		return error.to_string();
	}

	use io::ErrorKind::{
		AddrInUse, AddrNotAvailable, AlreadyExists, BrokenPipe, ConnectionAborted, ConnectionRefused,
		ConnectionReset, Interrupted, InvalidData, InvalidInput, NotConnected, NotFound,
		PermissionDenied, TimedOut, UnexpectedEof, WouldBlock, WriteZero,
	};
	match error.kind() {
		NotFound => "No such file or directory".into(),
		PermissionDenied => "Permission denied".into(),
		ConnectionRefused => "Connection refused".into(),
		ConnectionReset => "Connection reset".into(),
		ConnectionAborted => "Connection aborted".into(),
		NotConnected => "Not connected".into(),
		AddrInUse => "Address in use".into(),
		AddrNotAvailable => "Address not available".into(),
		BrokenPipe => "Broken pipe".into(),
		AlreadyExists => "Already exists".into(),
		WouldBlock => "Would block".into(),
		InvalidInput => "Invalid input".into(),
		InvalidData => "Invalid data".into(),
		TimedOut => "Timed out".into(),
		WriteZero => "Write zero".into(),
		Interrupted => "Interrupted".into(),
		UnexpectedEof => "Unexpected end of file".into(),
		_ => error
			.to_string()
			.split_once(" (os error ")
			.map_or_else(|| error.to_string(), |(message, _)| message.to_string()),
	}
}

/// Parsed `mkdir` invocation.
pub(crate) struct Mkdir {
	matches: ArgMatches,
}

matches_parser!(Mkdir, app);

impl Utility for Mkdir {
	const NAME: &'static str = "mkdir";

	fn run(self, host: &mut Host) -> i32 {
		let dirs = self
			.matches
			.get_many::<OsString>(options::DIRS)
			.unwrap_or_default();
		let config = match get_mode(&self.matches, host.umask()) {
			Ok(mode) => Config {
				recursive: self.matches.get_flag(options::PARENTS),
				mode,
				exact: self.matches.contains_id(options::MODE),
				verbose: self.matches.get_flag(options::VERBOSE),
			},
			Err(message) => {
				host.error(message, 1);
				return 1;
			},
		};

		exec(dirs, &config, host);
		host.exit_code()
	}
}

fn app() -> Command {
	Command::new(Mkdir::NAME)
		.version("0.8.0")
		.about("Create the given DIRECTORY(ies) if they do not exist")
		.override_usage(format_usage("mkdir [OPTION]... DIRECTORY..."))
		.infer_long_args(true)
		.after_help("Each MODE is of the form [ugoa]*([-+=]([rwxXst]*|[ugo]))+|[-+=]?[0-7]+.")
		.arg(
			Arg::new(options::MODE)
				.short('m')
				.long(options::MODE)
				.help("set file mode (not implemented on windows)")
				.allow_hyphen_values(true)
				.num_args(1),
		)
		.arg(
			Arg::new(options::PARENTS)
				.short('p')
				.long(options::PARENTS)
				.help("make parent directories as needed")
				.overrides_with(options::PARENTS)
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::VERBOSE)
				.short('v')
				.long(options::VERBOSE)
				.help("print a message for each printed directory")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::SECURITY_CONTEXT)
				.short('Z')
				.help("set SELinux security context of each created directory to the default type")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new(options::CONTEXT)
				.long(options::CONTEXT)
				.value_name("CTX")
				.help(
					"like -Z, or if CTX is specified then set the SELinux or SMACK security context to \
					 CTX",
				),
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

fn exec(dirs: ValuesRef<'_, OsString>, config: &Config, host: &mut Host) {
	for dir in dirs {
		if let Err(error) = mkdir(Path::new(dir), config, host) {
			host.error(error, 1);
		}
	}
}

/// Creates a directory at `path`, including parents when requested.
fn mkdir(path: &Path, config: &Config, host: &mut Host) -> Result<(), MkdirError> {
	if path.as_os_str().is_empty() {
		return Err(MkdirError::Message(
			"cannot create directory '': No such file or directory".into(),
		));
	}
	// `mkdir -p foo/.` succeeds, although `std::fs::create_dir("foo/.")` does not.
	let path = fsutil::dir_strip_dot_for_creation(path);
	create_dir(&path, false, config, host)
}

// Uses an iterative approach instead of recursion to avoid stack overflow with
// deep nesting.
fn create_dir(
	path: &Path,
	is_parent: bool,
	config: &Config,
	host: &mut Host,
) -> Result<(), MkdirError> {
	let path_exists = host.resolve(path).exists();
	if path_exists && !config.recursive {
		return Err(MkdirError::Message(format!("{}: File exists", path.maybe_quote())));
	}
	if path == Path::new("") {
		return Ok(());
	}

	if config.recursive {
		let mut dirs_to_create = Vec::with_capacity(16);
		let mut current = path;
		while let Some(parent) = current.parent() {
			if parent == Path::new("") {
				break;
			}
			dirs_to_create.push(parent);
			current = parent;
		}

		for dir in dirs_to_create.iter().rev() {
			if !host.resolve(dir).exists() {
				create_single_dir(dir, true, config, host)?;
			}
		}
	}

	create_single_dir(path, is_parent, config, host)
}

/// Creates a directory with `mode`. The umask belongs to the whole process, so
/// it stays; the bits it took are added once the directory is there, which was
/// never open to more users than asked for.
///
/// `by_acl` says whether a default ACL of the directory above decides; the
/// kernel leaves the umask out then. When that could not be told, the directory
/// is made with `mode` and nothing is added.
#[cfg(unix)]
fn create_dir_with_mode(place: &Place, mode: u32, by_acl: &io::Result<bool>) -> io::Result<()> {
	match by_acl {
		Ok(true) => return place.create_dir(0o777),
		Err(_) => return place.create_dir(mode),
		Ok(false) => {},
	}
	if mode & 0o777 & omp_shell::process_umask() == 0 {
		return place.create_dir(mode);
	}
	// Its owner must be able to open it for that.
	place.create_dir(mode | 0o500)?;
	place.set_dir_mode(mode)
}

#[cfg(not(unix))]
fn create_dir_with_mode(place: &Place, _mode: u32, _by_acl: &io::Result<bool>) -> io::Result<()> {
	use std::fs;
	fs::create_dir(place.path())
}

fn create_single_dir(
	path: &Path,
	is_parent: bool,
	config: &Config,
	host: &mut Host,
) -> Result<(), MkdirError> {
	let fs_path = host.resolve(path);
	let path_exists = fs_path.exists();
	// Nothing is made where something is, so `-p` over an existing directory
	// outside the writable roots is no write.
	let place = if path_exists {
		Place::Named(fs_path.clone())
	} else {
		Place::reach(host, path).map_err(MkdirError::io)?
	};

	#[cfg(unix)]
	let create_mode = if is_parent {
		// Parents made by `-p` use the umask-derived mode with `u+wx` restored.
		(!host.umask() & 0o777) | 0o300
	} else {
		config.mode
	};
	#[cfg(not(unix))]
	let create_mode = config.mode;

	// A default ACL of the directory above decides alone, unless `-m` does.
	#[cfg(unix)]
	let by_acl = fs_path
		.parent()
		.filter(|_| is_parent || !config.exact)
		.map_or(Ok(false), omp_shell::has_default_acl);
	#[cfg(not(unix))]
	let by_acl = Ok(false);

	let created = if path_exists && host.path_policy().is_some() {
		// Not left to the system call: what was there may be gone by now, and the
		// path was not admitted.
		Err(io::ErrorKind::AlreadyExists.into())
	} else {
		create_dir_with_mode(&place, create_mode, &by_acl)
	};
	match created {
		Ok(()) => {
			if config.verbose {
				writeln!(host.stdout, "mkdir: created directory {}", path.quote())
					.map_err(MkdirError::io)?;
			}

			#[cfg(all(unix, target_os = "linux"))]
			if !path_exists && matches!(by_acl, Ok(false)) {
				let acl_perm_bits = fsxattr::get_acl_perm_bits_from_xattr(&fs_path);
				if acl_perm_bits != 0 {
					place
						.set_dir_mode(create_mode | acl_perm_bits)
						.map_err(|source| {
							MkdirError::io_with_context(
								source,
								format!("cannot set permissions {}", path.quote()),
							)
						})?;
				}
			}

			Ok(())
		},
		Err(_) if fs_path.is_dir() => {
			let ends_with_parent_dir =
				matches!(path.components().next_back(), Some(path::Component::ParentDir));
			if config.verbose && is_parent && config.recursive && !ends_with_parent_dir {
				writeln!(host.stdout, "mkdir: created directory {}", path.quote())
					.map_err(MkdirError::io)?;
			}
			Ok(())
		},
		Err(source) => Err(MkdirError::io(source)),
	}
}

/// Creates the `mkdir` builtin registration.
pub(crate) fn mkdir_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Mkdir, SE>()
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::Mkdir;
	use crate::host::run_util;

	/// When the system does not say whether a default ACL decides, the directory
	/// is not open to more users than the umask of the session allows.
	#[cfg(unix)]
	#[test]
	fn an_unknown_default_acl_keeps_the_umask() {
		use std::{io, os::unix::fs::PermissionsExt as _};

		use super::{Place, create_dir_with_mode};

		#[cfg(target_os = "linux")]
		omp_shell::has_default_acl(std::path::Path::new("/missing/directory"))
			.expect_err("an unexpected error is no answer");
		let root = tempfile::tempdir().expect("directory");
		assert!(!omp_shell::has_default_acl(root.path()).expect("an answer"));
		for mode in [0o700, 0o750, 0o755] {
			let path = root.path().join(format!("{mode:o}"));
			let unknown = Err(io::ErrorKind::PermissionDenied.into());
			create_dir_with_mode(&Place::Named(path.clone()), mode, &unknown).expect("created");
			let made = fs::metadata(&path).expect("entry").permissions().mode() & 0o777;
			assert_eq!(made & !mode, 0, "{made:o} is wider than {mode:o}");
		}
	}

	/// The mode is exact and the umask of the process stays, also with many at
	/// once and beside threads that create files.
	#[cfg(unix)]
	#[test]
	fn directories_get_exact_modes_and_the_umask_stays() {
		use std::os::unix::fs::PermissionsExt as _;

		let root = tempfile::tempdir().expect("directory");
		let mode =
			|path: &std::path::Path| fs::metadata(path).expect("entry").permissions().mode() & 0o7777;
		fs::write(root.path().join("probe"), "").expect("file");
		let plain = mode(&root.path().join("probe"));
		std::thread::scope(|scope| {
			for thread in 0..8 {
				let root = root.path();
				scope.spawn(move || {
					for round in 0..50 {
						let name = format!("d-{thread}-{round}");
						let (code, _) = run_util::<Mkdir>(&["-m", "777", &name], "", root);
						assert_eq!(code, 0);
						assert_eq!(mode(&root.join(&name)), 0o777);
						let file = root.join(format!("f-{thread}-{round}"));
						fs::write(&file, "").expect("file");
						assert_eq!(mode(&file), plain, "the umask changed");
					}
				});
			}
		});
	}

	#[test]
	fn creates_relative_operand_under_host_cwd() {
		let cwd = tempfile::tempdir().unwrap();
		let (code, capture) = run_util::<Mkdir>(&["child"], "", cwd.path());
		assert_eq!(code, 0, "{}", capture.err());
		assert!(cwd.path().join("child").is_dir());
	}

	#[test]
	fn parents_creates_the_whole_path() {
		let cwd = tempfile::tempdir().unwrap();
		let (code, capture) = run_util::<Mkdir>(&["-p", "a/b/c"], "", cwd.path());
		assert_eq!(code, 0, "{}", capture.err());
		assert!(cwd.path().join("a/b/c").is_dir());
	}

	#[test]
	fn verbose_uses_the_user_supplied_path() {
		let cwd = tempfile::tempdir().unwrap();
		let (code, capture) = run_util::<Mkdir>(&["-v", "shown"], "", cwd.path());
		assert_eq!(code, 0, "{}", capture.err());
		assert_eq!(capture.out(), "mkdir: created directory 'shown'\n");
	}

	#[test]
	fn reports_existing_directory_and_continues() {
		let cwd = tempfile::tempdir().unwrap();
		fs::create_dir(cwd.path().join("exists")).unwrap();
		let (code, capture) = run_util::<Mkdir>(&["exists", "created"], "", cwd.path());
		assert_eq!(code, 1);
		assert_eq!(capture.err(), "mkdir: exists: File exists\n");
		assert!(cwd.path().join("created").is_dir());
	}

	#[cfg(unix)]
	#[test]
	fn explicit_mode_applies_to_leaf_but_parents_keep_owner_write_and_search() {
		use std::os::unix::fs::PermissionsExt;

		let cwd = tempfile::tempdir().unwrap();
		let (code, capture) = run_util::<Mkdir>(&["-p", "-m", "000", "parent/leaf"], "", cwd.path());
		assert_eq!(code, 0, "{}", capture.err());
		let leaf_mode = fs::metadata(cwd.path().join("parent/leaf"))
			.unwrap()
			.permissions()
			.mode()
			& 0o777;
		assert_eq!(leaf_mode, 0o000);
		let parent_mode = fs::metadata(cwd.path().join("parent"))
			.unwrap()
			.permissions()
			.mode()
			& 0o777;
		assert_eq!(parent_mode & 0o300, 0o300);
	}
}
