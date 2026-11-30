//! `cp` builtin: copy files and directories (ADR 0054 slice 4).
//!
//! An independent port of the upstream `cp` (uutils coreutils lineage, MIT)
//! onto the omp2 host seam. Every source is opened with [`Host::open_read`],
//! so the read policy applies. Every destination is reached with
//! [`Host::open_write_site`]: its physical path is admitted by the write
//! policy and its parent directory is walked without following links. The
//! contents go to a sibling temporary file created through the policy with a
//! mode no wider than the destination's final one, which is renamed over the
//! destination's name inside that directory descriptor; a failed copy removes
//! it. A destination that is a symbolic link is replaced, never written
//! through, and no device other than `/dev/null` is written (ADR 0054 D5).

use std::{
	ffi::{OsStr, OsString},
	fs::{File, Metadata},
	io::{self, Write},
	os::unix::fs::{MetadataExt, PermissionsExt},
	path::{Path, PathBuf},
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser};
use omp_shell::{PathAccess, ShellExtensions, builtins::Registration};

use crate::{
	host::{Host, Utility, WriteSite, format_usage, matches_parser, util},
	support::{atomic_write, quote::Quotable, safe_traversal::SymlinkBehavior},
};

mod options {
	pub const FORCE: &str = "force";
	pub const NO_CLOBBER: &str = "no-clobber";
	pub const NO_TARGET_DIRECTORY: &str = "no-target-directory";
	pub const PATHS: &str = "paths";
	pub const TARGET_DIRECTORY: &str = "target-directory";
	pub const VERBOSE: &str = "verbose";
}

/// The only device `cp` writes to (ADR 0054 D5).
const DEV_NULL: &str = "/dev/null";

/// Parsed `cp` invocation.
pub(crate) struct Cp {
	matches: ArgMatches,
}

matches_parser!(Cp, app);

/// The options that shape one copy.
struct Opts {
	no_clobber: bool,
	verbose:    bool,
}

impl Utility for Cp {
	const NAME: &'static str = "cp";

	fn run(self, host: &mut Host) -> i32 {
		let opts = Opts {
			no_clobber: self.matches.get_flag(options::NO_CLOBBER),
			verbose:    self.matches.get_flag(options::VERBOSE),
		};
		let paths: Vec<OsString> = self
			.matches
			.get_many::<OsString>(options::PATHS)
			.unwrap_or_default()
			.cloned()
			.collect();
		let target = self.matches.get_one::<OsString>(options::TARGET_DIRECTORY);
		let no_target = self.matches.get_flag(options::NO_TARGET_DIRECTORY);
		let jobs = match plan(host, &paths, target, no_target) {
			Ok(jobs) => jobs,
			Err(fault) => {
				host.error(fault, 1);
				return host.exit_code();
			},
		};
		for (source, dest) in jobs {
			if host.is_cancelled() {
				break;
			}
			if let Err(fault) = copy_operand(host, &opts, &source, &dest) {
				host.error(fault, 1);
			}
		}
		host.exit_code()
	}
}

fn app() -> Command {
	Command::new(Cp::NAME)
		.version("0.8.0")
		.about("Copy SOURCE to DEST, or multiple SOURCE(s) to DIRECTORY.")
		.override_usage(format_usage(
			"cp [OPTION]... [-T] SOURCE DEST\ncp [OPTION]... SOURCE... DIRECTORY\ncp [OPTION]... -t \
			 DIRECTORY SOURCE...",
		))
		.infer_long_args(true)
		.arg(
			Arg::new(options::TARGET_DIRECTORY)
				.short('t')
				.long(options::TARGET_DIRECTORY)
				.value_name("DIRECTORY")
				.value_parser(ValueParser::os_string())
				.value_hint(clap::ValueHint::DirPath)
				.conflicts_with(options::NO_TARGET_DIRECTORY)
				.help("copy all SOURCE arguments into DIRECTORY"),
		)
		.arg(
			Arg::new(options::NO_TARGET_DIRECTORY)
				.short('T')
				.long(options::NO_TARGET_DIRECTORY)
				.action(ArgAction::SetTrue)
				.help("treat DEST as a normal file"),
		)
		.arg(
			Arg::new(options::FORCE)
				.short('f')
				.long(options::FORCE)
				.action(ArgAction::SetTrue)
				.help("replace an existing destination (cp always replaces it by renaming)"),
		)
		.arg(
			Arg::new(options::NO_CLOBBER)
				.short('n')
				.long(options::NO_CLOBBER)
				.action(ArgAction::SetTrue)
				.overrides_with(options::FORCE)
				.help("do not overwrite an existing file"),
		)
		.arg(
			Arg::new(options::VERBOSE)
				.short('v')
				.long(options::VERBOSE)
				.action(ArgAction::SetTrue)
				.help("explain what is being done"),
		)
		.arg(
			Arg::new(options::PATHS)
				.action(ArgAction::Append)
				.value_parser(ValueParser::os_string())
				.value_hint(clap::ValueHint::AnyPath),
		)
}

/// The `(source, destination)` pairs an invocation names, as GNU `cp` reads
/// its operands: `-t DIRECTORY`, `-T`, or a final operand that is a directory.
fn plan(
	host: &Host,
	paths: &[OsString],
	target: Option<&OsString>,
	no_target: bool,
) -> Result<Vec<(OsString, PathBuf)>, CpFault> {
	if let Some(dir) = target {
		if paths.is_empty() {
			return Err(CpFault::MissingOperand);
		}
		if !host.resolve(dir).is_dir() {
			return Err(CpFault::NotADirectory { quoted: quoted(dir) });
		}
		return Ok(paths
			.iter()
			.map(|source| (source.clone(), into_dir(dir, source)))
			.collect());
	}
	match paths {
		[] => Err(CpFault::MissingOperand),
		[only] => Err(CpFault::MissingDestination { quoted: quoted(only) }),
		[source, dest] if no_target || !host.resolve(dest).is_dir() => {
			Ok(vec![(source.clone(), PathBuf::from(dest))])
		},
		[_, _, extra, ..] if no_target => Err(CpFault::ExtraOperand { quoted: quoted(extra) }),
		[sources @ .., dest] => {
			if !host.resolve(dest).is_dir() {
				return Err(CpFault::NotADirectory { quoted: quoted(dest) });
			}
			Ok(sources
				.iter()
				.map(|source| (source.clone(), into_dir(dest, source)))
				.collect())
		},
	}
}

/// `dir/<last component of source>`.
fn into_dir(dir: &OsStr, source: &OsStr) -> PathBuf {
	let name = Path::new(source).file_name().unwrap_or(source);
	Path::new(dir).join(name)
}

fn quoted(path: impl AsRef<Path>) -> String {
	path.as_ref().quote().to_string()
}

/// Copies one source operand to `dest`.
fn copy_operand(host: &mut Host, opts: &Opts, source: &OsStr, dest: &Path) -> Result<(), CpFault> {
	let mut reader = host.open_read(source).map_err(|error| {
		if error.kind() == io::ErrorKind::NotFound {
			CpFault::Stat { quoted: quoted(source), source: error }
		} else {
			CpFault::Open { quoted: quoted(source), source: error }
		}
	})?;
	let meta = reader
		.metadata()
		.map_err(|error| CpFault::Stat { quoted: quoted(source), source: error })?;
	if meta.is_dir() {
		return Err(CpFault::OmitDirectory { quoted: quoted(source) });
	}
	if copy_file(host, opts, &mut reader, &meta, source, dest)? && opts.verbose {
		let _ = writeln!(host.stdout, "{} -> {}", Path::new(source).quote(), dest.quote());
	}
	Ok(())
}

/// Copies the open regular file `reader` (with metadata `meta`) to `dest`;
/// `false` when `-n` left an existing destination alone.
fn copy_file(
	host: &Host,
	opts: &Opts,
	reader: &mut File,
	meta: &Metadata,
	source: &OsStr,
	dest: &Path,
) -> Result<bool, CpFault> {
	let site = host
		.open_write_site(dest)
		.map_err(|error| CpFault::Create { quoted: quoted(dest), source: error })?;
	let existing = match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) => Some(stat),
		Err(error) if error.kind() == io::ErrorKind::NotFound => None,
		Err(error) => return Err(CpFault::Stat { quoted: quoted(dest), source: error }),
	};
	// A new file gets the source's permission bits less the umask, the mode it
	// is created with. An existing regular file keeps its own mode: the
	// replacement is created no wider than it and set to it once written.
	let mut create_mode = meta.mode() & 0o777;
	let mut final_mode = None;
	if let Some(stat) = existing {
		if stat.st_dev as u64 == meta.dev() && stat.st_ino as u64 == meta.ino() {
			return Err(CpFault::SameFile {
				source_quoted: quoted(source),
				dest_quoted:   quoted(dest),
			});
		}
		if opts.no_clobber {
			return Ok(false);
		}
		let mode = u32::from(stat.st_mode);
		match mode & u32::from(libc::S_IFMT) {
			kind if kind == u32::from(libc::S_IFREG) => {
				create_mode = mode & 0o777;
				final_mode = Some(mode & 0o7777);
			},
			kind if kind == u32::from(libc::S_IFLNK) => {},
			kind if kind == u32::from(libc::S_IFDIR) => {
				return Err(CpFault::OverwriteDirectory { quoted: quoted(dest) });
			},
			_ if site.path == Path::new(DEV_NULL) => {
				write_dev_null(host, reader, dest)?;
				return Ok(true);
			},
			_ => return Err(CpFault::Device { quoted: quoted(&site.path) }),
		}
	}
	replace(host, &site, reader, create_mode, final_mode)
		.map_err(|error| CpFault::Write { quoted: quoted(dest), source: error })?;
	Ok(true)
}

/// Writes `reader` into a sibling temporary file created with `create_mode`,
/// sets `final_mode` once the contents are in, and renames it over the
/// site's name. Any failure after the temporary file exists removes it.
fn replace(
	host: &Host,
	site: &WriteSite,
	reader: &mut File,
	create_mode: u32,
	final_mode: Option<u32>,
) -> io::Result<()> {
	let dir = site.path.parent().unwrap_or(Path::new("/"));
	let (temp_name, mut temp) =
		atomic_write::create_sibling_temp(host, dir, &site.name, "cp", create_mode)?;
	let result = io::copy(reader, &mut temp)
		.and_then(|_| match final_mode {
			Some(mode) => temp.set_permissions(std::fs::Permissions::from_mode(mode)),
			None => Ok(()),
		})
		.and_then(|()| {
			drop(temp);
			site.dir.rename_at(&temp_name, &site.name)
		});
	if result.is_err() {
		let _ = site.dir.unlink_at(&temp_name, false);
	}
	result
}

/// Copies `reader` to `/dev/null` through the policy's own open.
fn write_dev_null(host: &Host, reader: &mut File, dest: &Path) -> Result<(), CpFault> {
	let mut null = host
		.open_write(DEV_NULL, PathAccess::Write)
		.map_err(|error| CpFault::Create { quoted: quoted(dest), source: error })?;
	io::copy(reader, &mut null)
		.map(drop)
		.map_err(|error| CpFault::Write { quoted: quoted(dest), source: error })
}

/// A `cp` diagnostic. It stays typed until [`Host::error`] renders it once.
#[derive(Debug, thiserror::Error)]
enum CpFault {
	/// No operand at all.
	#[error("missing file operand")]
	MissingOperand,
	/// A source and no destination.
	#[error("missing destination file operand after {quoted}")]
	MissingDestination { quoted: String },
	/// A third operand under `-T`.
	#[error("extra operand {quoted}")]
	ExtraOperand { quoted: String },
	/// Several sources, or `-t`, and a destination that is no directory.
	#[error("target {quoted} is not a directory")]
	NotADirectory { quoted: String },
	/// A path could not be examined.
	#[error("cannot stat {quoted}: {}", strip_errno(.source))]
	Stat { quoted: String, source: io::Error },
	/// A source could not be opened for reading.
	#[error("cannot open {quoted} for reading: {}", strip_errno(.source))]
	Open { quoted: String, source: io::Error },
	/// A directory source without `-r`.
	#[error("-r not specified; omitting directory {quoted}")]
	OmitDirectory { quoted: String },
	/// The source and destination are one file.
	#[error("{source_quoted} and {dest_quoted} are the same file")]
	SameFile { source_quoted: String, dest_quoted: String },
	/// A file source onto an existing directory.
	#[error("cannot overwrite directory {quoted} with non-directory")]
	OverwriteDirectory { quoted: String },
	/// A destination that is a device other than `/dev/null` (ADR 0054 D5).
	#[error("refusing to write to device {quoted}")]
	Device { quoted: String },
	/// The destination could not be reached or created.
	#[error("cannot create regular file {quoted}: {}", strip_errno(.source))]
	Create { quoted: String, source: io::Error },
	/// The contents could not be written or put in place.
	#[error("error writing {quoted}: {}", strip_errno(.source))]
	Write { quoted: String, source: io::Error },
}

/// Formats an I/O error without its platform-specific numeric errno suffix.
fn strip_errno(error: &io::Error) -> String {
	let mut message = error.to_string();
	if let Some(position) = message.find(" (os error ") {
		message.truncate(position);
	}
	message
}

/// Creates the `cp` builtin registration.
pub(crate) fn cp_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Cp, SE>()
}
