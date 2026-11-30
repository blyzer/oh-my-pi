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
//!
//! With `-r` every entry of the tree is admitted on its own and its parent is
//! walked again from `/` without following links, so a policy that denies
//! part of the destination tree is honoured and a directory swapped for a
//! link during the copy fails the walk instead of redirecting it. Symbolic
//! links in the tree are copied as links (GNU `-P`) unless `-L` follows
//! them; other special files are refused.
//!
//! `-s` makes symbolic links and `-l` hard links instead of copies. A hard
//! link lets the source be written through the destination's name, so `-l`
//! also admits the source for writing.

use std::{
	ffi::{OsStr, OsString},
	fs::{self, File, Metadata},
	io::{self, Write},
	os::unix::fs::{MetadataExt, PermissionsExt},
	path::{Path, PathBuf},
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser};
use indicatif::ProgressBar;
use omp_shell::{PathAccess, ShellExtensions, builtins::Registration};

use crate::{
	host::{Host, Utility, WriteSite, format_usage, matches_parser, util},
	support::{
		atomic_write,
		backup::{self as backup_control, BackupMode},
		file_backup, progress,
		quote::Quotable,
		safe_traversal::{DirFd, SymlinkBehavior},
		xattr,
	},
};

mod options {
	pub const CLI_DEREFERENCE: &str = "cli-dereference";
	pub const DEREFERENCE: &str = "dereference";
	pub const FORCE: &str = "force";
	pub const LINK: &str = "link";
	pub const NO_DEREFERENCE: &str = "no-dereference";
	pub const SYMBOLIC_LINK: &str = "symbolic-link";
	pub const NO_CLOBBER: &str = "no-clobber";
	pub const NO_TARGET_DIRECTORY: &str = "no-target-directory";
	pub const PATHS: &str = "paths";
	pub const PRESERVE: &str = "preserve";
	pub const PRESERVE_DEFAULT: &str = "preserve-default";
	pub const PROGRESS: &str = "progress";
	pub const RECURSIVE: &str = "recursive";
	pub const TARGET_DIRECTORY: &str = "target-directory";
	pub const VERBOSE: &str = "verbose";
}

/// The only device `cp` writes to (ADR 0054 D5).
const DEV_NULL: &str = "/dev/null";

/// How deep `-r` descends below its operand. Each level holds a directory
/// descriptor and a few stack frames, so a deeper tree (or an `-L` loop the
/// cycle check cannot see) ends with a typed error instead of exhausting
/// either.
pub(crate) const MAX_DEPTH: usize = 128;

/// How many temporary names a link copy tries before giving up.
const TEMP_ATTEMPTS: usize = 16;

/// Parsed `cp` invocation.
pub(crate) struct Cp {
	matches: ArgMatches,
}

matches_parser!(Cp, app);

/// The options that shape one copy.
struct Opts {
	backup:     BackupMode,
	deref:      Deref,
	force:      bool,
	make:       Make,
	no_clobber: bool,
	preserve:   Preserve,
	recursive:  bool,
	suffix:     String,
	verbose:    bool,
}

/// Which source links are followed (`-L`, `-H`, `-P`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Deref {
	/// Every link, in the operands and in a copied tree (`-L`; the default
	/// without `-r`).
	Always,
	/// The operands only (`-H`).
	Operands,
	/// None: links are copied as links (`-P`; the default with `-r`).
	Never,
}

/// The attributes `--preserve` and `-p` keep.
#[derive(Clone, Copy, Debug, Default)]
struct Preserve {
	mode:       bool,
	ownership:  bool,
	timestamps: bool,
	xattr:      bool,
}

/// The attributes named by `-p` and every `--preserve` list. `links` and
/// `context` are refused rather than silently dropped; `all` is every one
/// this `cp` keeps.
fn preserve(matches: &ArgMatches) -> Result<Preserve, CpFault> {
	let mut names: Vec<&str> = Vec::new();
	if matches.get_flag(options::PRESERVE_DEFAULT) {
		names.extend(["mode", "ownership", "timestamps"]);
	}
	if let Some(values) = matches.get_many::<String>(options::PRESERVE) {
		names.extend(values.map(String::as_str));
	}
	let mut preserve = Preserve::default();
	for name in names {
		match name {
			"mode" => preserve.mode = true,
			"ownership" => preserve.ownership = true,
			"timestamps" => preserve.timestamps = true,
			"xattr" => preserve.xattr = true,
			"all" => {
				preserve =
					Preserve { mode: true, ownership: true, timestamps: true, xattr: true };
			},
			"links" => return Err(CpFault::PreserveLinks),
			"context" => return Err(CpFault::PreserveContext),
			_ => {},
		}
	}
	Ok(preserve)
}

/// What a non-directory source becomes at its destination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Make {
	/// A copy of its contents.
	Copy,
	/// A symbolic link to it (`-s`).
	Symbolic,
	/// A hard link to it (`-l`).
	Hard,
}

impl Utility for Cp {
	const NAME: &'static str = "cp";

	fn run(self, host: &mut Host) -> i32 {
		let recursive = self.matches.get_flag(options::RECURSIVE);
		let deref = if self.matches.get_flag(options::DEREFERENCE) {
			Deref::Always
		} else if self.matches.get_flag(options::CLI_DEREFERENCE) {
			Deref::Operands
		} else if self.matches.get_flag(options::NO_DEREFERENCE) || recursive {
			Deref::Never
		} else {
			Deref::Always
		};
		let make = if self.matches.get_flag(options::SYMBOLIC_LINK) {
			Make::Symbolic
		} else if self.matches.get_flag(options::LINK) {
			Make::Hard
		} else {
			Make::Copy
		};
		let backup = match file_backup::determine_backup_mode(&self.matches, host) {
			Ok(backup) => backup,
			Err(fault) => {
				host.error(fault, 1);
				return host.exit_code();
			},
		};
		let preserve = match preserve(&self.matches) {
			Ok(preserve) => preserve,
			Err(fault) => {
				host.error(fault, 1);
				return host.exit_code();
			},
		};
		let opts = Opts {
			backup,
			deref,
			force: self.matches.get_flag(options::FORCE),
			make,
			no_clobber: self.matches.get_flag(options::NO_CLOBBER),
			preserve,
			recursive,
			suffix: file_backup::determine_backup_suffix(&self.matches, host),
			verbose: self.matches.get_flag(options::VERBOSE),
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
		let bar = self
			.matches
			.get_flag(options::PROGRESS)
			.then(|| progress::stderr_draw_target(host))
			.flatten()
			.map(|target| ProgressBar::with_draw_target(u64::try_from(jobs.len()).ok(), target));
		for (source, dest) in jobs {
			if host.is_cancelled() {
				break;
			}
			if let Err(fault) = copy_operand(host, &opts, &source, &dest) {
				host.error(fault, 1);
			}
			if let Some(bar) = &bar {
				bar.inc(1);
			}
		}
		if let Some(bar) = bar {
			bar.finish_and_clear();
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
			Arg::new(options::DEREFERENCE)
				.short('L')
				.long(options::DEREFERENCE)
				.action(ArgAction::SetTrue)
				.overrides_with_all([options::CLI_DEREFERENCE, options::NO_DEREFERENCE])
				.help("always follow symbolic links in SOURCE"),
		)
		.arg(
			Arg::new(options::CLI_DEREFERENCE)
				.short('H')
				.action(ArgAction::SetTrue)
				.overrides_with_all([options::DEREFERENCE, options::NO_DEREFERENCE])
				.help("follow command-line symbolic links in SOURCE"),
		)
		.arg(
			Arg::new(options::NO_DEREFERENCE)
				.short('P')
				.long(options::NO_DEREFERENCE)
				.action(ArgAction::SetTrue)
				.overrides_with_all([options::DEREFERENCE, options::CLI_DEREFERENCE])
				.help("never follow symbolic links in SOURCE"),
		)
		.arg(
			Arg::new(options::LINK)
				.short('l')
				.long(options::LINK)
				.action(ArgAction::SetTrue)
				.conflicts_with(options::SYMBOLIC_LINK)
				.help("hard link files instead of copying"),
		)
		.arg(
			Arg::new(options::SYMBOLIC_LINK)
				.short('s')
				.long(options::SYMBOLIC_LINK)
				.action(ArgAction::SetTrue)
				.help("make symbolic links instead of copying"),
		)
		.arg(
			Arg::new(options::PRESERVE)
				.long(options::PRESERVE)
				.value_name("ATTR_LIST")
				.num_args(0..=1)
				.require_equals(true)
				.value_delimiter(',')
				.default_missing_values(["mode", "ownership", "timestamps"])
				.action(ArgAction::Append)
				.value_parser(["mode", "ownership", "timestamps", "links", "context", "xattr", "all"])
				.help("preserve the specified attributes"),
		)
		.arg(
			Arg::new(options::PRESERVE_DEFAULT)
				.short('p')
				.action(ArgAction::SetTrue)
				.help("same as --preserve=mode,ownership,timestamps"),
		)
		.arg(
			Arg::new(options::PROGRESS)
				.short('g')
				.long(options::PROGRESS)
				.action(ArgAction::SetTrue)
				.help("show a progress bar on a terminal"),
		)
		.arg(backup_control::arguments::backup())
		.arg(backup_control::arguments::backup_no_args())
		.arg(backup_control::arguments::suffix())
		.arg(
			Arg::new(options::RECURSIVE)
				.short('r')
				.short_alias('R')
				.long(options::RECURSIVE)
				.action(ArgAction::SetTrue)
				.help("copy directories recursively"),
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

/// One entry of a copy: where it is read from and how both ends are spelled
/// in messages.
struct Entry<'a> {
	/// The source, resolved against the working directory.
	path:   &'a Path,
	/// The source as the user spelled it, extended by the entry's relative path.
	source: &'a Path,
	/// The destination, spelled likewise.
	dest:   &'a Path,
}

/// Copies one source operand to `dest`.
fn copy_operand(host: &mut Host, opts: &Opts, source: &OsStr, dest: &Path) -> Result<(), CpFault> {
	let shown = Path::new(source);
	let mut path = host.resolve(source);
	let is_link = fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
	if is_link && opts.deref != Deref::Never && opts.make != Make::Symbolic {
		// Followed: the read policy judges, and the copy opens, the link's
		// physical target.
		path = fs::canonicalize(&path).map_err(|error| open_fault(shown, error))?;
	}
	let entry = Entry { path: &path, source: shown, dest };
	let is_dir = fs::metadata(&path).is_ok_and(|meta| meta.is_dir());
	if !is_dir && ends_in_slash(dest) && !host.resolve(dest).is_dir() {
		return Err(CpFault::Create {
			quoted: quoted(dest),
			source: io::Error::from_raw_os_error(libc::ENOTDIR),
		});
	}
	if opts.make != Make::Copy && !is_dir {
		let site = host
			.open_write_site(dest)
			.map_err(|error| CpFault::Link { quoted: quoted(dest), source: error })?;
		make_link(host, opts, &entry, shown, &site)?;
		if opts.verbose {
			announce(host, &entry);
		}
		return Ok(());
	}
	if is_link && opts.deref == Deref::Never {
		let site = host
			.open_write_site(dest)
			.map_err(|error| CpFault::Link { quoted: quoted(dest), source: error })?;
		if copy_link(host, opts, &entry, &site)? && opts.verbose {
			announce(host, &entry);
		}
		return Ok(());
	}
	let (mut reader, meta) = open_source(host, &path, shown)?;
	if meta.is_dir() {
		if !opts.recursive {
			return Err(CpFault::OmitDirectory { quoted: quoted(shown) });
		}
		drop(reader);
		return copy_directory_operand(host, opts, &entry, &meta);
	}
	let site = host
		.open_write_site(dest)
		.map_err(|error| CpFault::Create { quoted: quoted(dest), source: error })?;
	if copy_file(host, opts, &mut reader, &meta, &entry, &site)? && opts.verbose {
		announce(host, &entry);
	}
	Ok(())
}

/// Whether `path` is spelled with a trailing `/`, which names a directory.
fn ends_in_slash(path: &Path) -> bool {
	use std::os::unix::ffi::OsStrExt;
	path.as_os_str().as_bytes().ends_with(b"/")
}

/// Opens the source `path` (shown as `shown`) for reading and returns it with
/// the metadata of the opened descriptor. Only a regular file, a directory
/// and `/dev/null` (read as empty) are taken: a FIFO without a writer would
/// block the copy and a device would be read without end. The open does not
/// wait ([`Host::open_read_nonblocking`]) and the type comes from the
/// descriptor, not from an earlier look at the path, so a FIFO swapped in
/// after that look is refused all the same. A socket cannot be opened at all
/// and is refused by its own type.
fn open_source(host: &Host, path: &Path, shown: &Path) -> Result<(File, Metadata), CpFault> {
	use std::os::unix::fs::FileTypeExt as _;

	let special = || CpFault::Special { quoted: quoted(shown) };
	let file = match host.open_read_nonblocking(path) {
		Ok(file) => file,
		Err(error)
			if error.kind() != io::ErrorKind::PermissionDenied
				&& fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket()) =>
		{
			return Err(special());
		},
		Err(error) => return Err(open_fault(shown, error)),
	};
	let meta = file
		.metadata()
		.map_err(|error| CpFault::Stat { quoted: quoted(shown), source: error })?;
	if !meta.is_file() && !meta.is_dir() && path != Path::new(DEV_NULL) {
		return Err(special());
	}
	set_blocking(&file).map_err(|error| CpFault::Open { quoted: quoted(shown), source: error })?;
	Ok((file, meta))
}

/// Clears the `O_NONBLOCK` that [`Host::open_read_nonblocking`] leaves set.
fn set_blocking(file: &File) -> io::Result<()> {
	use std::os::fd::AsFd as _;

	use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

	let flags = fcntl_getfl(file.as_fd())?;
	fcntl_setfl(file.as_fd(), flags & !OFlags::NONBLOCK)?;
	Ok(())
}

/// The fault for a source the read policy or the filesystem would not open.
fn open_fault(source: &Path, error: io::Error) -> CpFault {
	if error.kind() == io::ErrorKind::NotFound {
		CpFault::Stat { quoted: quoted(source), source: error }
	} else {
		CpFault::Open { quoted: quoted(source), source: error }
	}
}

fn announce(host: &mut Host, entry: &Entry<'_>) {
	let _ = writeln!(host.stdout, "{} -> {}", entry.source.quote(), entry.dest.quote());
}

/// `cp -r` of the directory operand `entry`. A destination inside the source
/// would copy the copy without end, so it is refused before anything is
/// written, as GNU does.
fn copy_directory_operand(
	host: &mut Host,
	opts: &Opts,
	entry: &Entry<'_>,
	meta: &Metadata,
) -> Result<(), CpFault> {
	let physical = fs::canonicalize(entry.path)
		.map_err(|error| CpFault::Stat { quoted: quoted(entry.source), source: error })?;
	let site = host
		.open_write_site(entry.dest)
		.map_err(|error| CpFault::CreateDir { quoted: quoted(entry.dest), source: error })?;
	if site.path.starts_with(&physical) {
		return Err(CpFault::IntoItself {
			source_quoted: quoted(entry.source),
			dest_quoted:   quoted(entry.dest),
		});
	}
	copy_dir(host, opts, entry, meta, &site, &mut Vec::new())
}

/// Copies the directory `entry` to `site`: creates it unless a directory is
/// already there, then copies each child, reporting a failed child and going
/// on to the next, as GNU does.
fn copy_dir(
	host: &mut Host,
	opts: &Opts,
	entry: &Entry<'_>,
	meta: &Metadata,
	site: &WriteSite,
	chain: &mut Vec<(u64, u64)>,
) -> Result<(), CpFault> {
	// `chain` holds the source directories being copied, outermost first:
	// under `-L` a link back to one of them is a cycle.
	let key = (meta.dev(), meta.ino());
	if chain.contains(&key) {
		return Err(CpFault::Cycle { quoted: quoted(entry.source) });
	}
	if chain.len() >= MAX_DEPTH {
		return Err(CpFault::TooDeep { quoted: quoted(entry.source) });
	}
	chain.push(key);
	let result = fill_dir(host, opts, entry, meta, site, chain);
	chain.pop();
	result
}

/// The body of [`copy_dir`]: makes the directory and copies its children.
fn fill_dir(
	host: &mut Host,
	opts: &Opts,
	entry: &Entry<'_>,
	meta: &Metadata,
	site: &WriteSite,
	chain: &mut Vec<(u64, u64)>,
) -> Result<(), CpFault> {
	let created = match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) if is_kind(&stat, libc::S_IFDIR) => false,
		Ok(_) => {
			return Err(CpFault::OverwriteNonDirectory {
				dest_quoted:   quoted(entry.dest),
				source_quoted: quoted(entry.source),
			});
		},
		Err(error) if error.kind() == io::ErrorKind::NotFound => {
			// No wider than the source's mode for anyone but the owner, who needs to
			// search and write it until its children are in; see `narrow_owner_bits`.
			site
				.dir
				.mkdir_at(&site.name, (meta.mode() & 0o777) | 0o700)
				.map_err(|error| CpFault::CreateDir { quoted: quoted(entry.dest), source: error })?;
			true
		},
		Err(error) => return Err(CpFault::Stat { quoted: quoted(entry.dest), source: error }),
	};
	if opts.verbose {
		announce(host, entry);
	}
	let names = list_dir(entry.path)
		.map_err(|error| CpFault::ReadDir { quoted: quoted(entry.source), source: error })?;
	for name in names {
		if host.is_cancelled() {
			break;
		}
		let (path, source, dest) =
			(entry.path.join(&name), entry.source.join(&name), entry.dest.join(&name));
		let child = Entry { path: &path, source: &source, dest: &dest };
		if let Err(fault) = copy_child(host, opts, &child, &site.path, &name, chain) {
			host.error(fault, 1);
		}
	}
	if created {
		narrow_owner_bits(site, meta.mode())
			.map_err(|error| CpFault::Attributes { quoted: quoted(entry.dest), source: error })?;
	}
	Ok(())
}

/// The names in the source directory `path`, sorted so the copy and its
/// messages come in a stable order.
fn list_dir(path: &Path) -> io::Result<Vec<OsString>> {
	let mut names = fs::read_dir(path)?
		.map(|entry| entry.map(|entry| entry.file_name()))
		.collect::<io::Result<Vec<_>>>()?;
	names.sort();
	Ok(names)
}

/// Gives a directory this copy created the umask-reduced mode of its source:
/// it had owner bits the source lacks only so its children could be written.
fn narrow_owner_bits(site: &WriteSite, source_mode: u32) -> io::Result<()> {
	if source_mode & 0o700 == 0o700 {
		return Ok(());
	}
	let stat = site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow)?;
	if !is_kind(&stat, libc::S_IFDIR) {
		return Ok(());
	}
	site
		.dir
		.chmod_at(&site.name, u32::from(stat.st_mode) & source_mode & 0o777)
}

/// Copies the child `entry` of a directory being copied to `name` in
/// `parent`, the physical path of the destination directory.
fn copy_child(
	host: &mut Host,
	opts: &Opts,
	entry: &Entry<'_>,
	parent: &Path,
	name: &OsStr,
	chain: &mut Vec<(u64, u64)>,
) -> Result<(), CpFault> {
	let meta = fs::symlink_metadata(entry.path)
		.map_err(|error| CpFault::Stat { quoted: quoted(entry.source), source: error })?;
	if meta.file_type().is_symlink() && opts.deref == Deref::Always {
		// `-L`: the link's physical target is read and copied in its place.
		let target = fs::canonicalize(entry.path)
			.map_err(|error| CpFault::Stat { quoted: quoted(entry.source), source: error })?;
		let followed = Entry { path: &target, source: entry.source, dest: entry.dest };
		return copy_child(host, opts, &followed, parent, name, chain);
	}
	let file_type = meta.file_type();
	if file_type.is_dir() {
		open_source(host, entry.path, entry.source)?;
		let site = entry_site(host, parent, name)
			.map_err(|error| CpFault::CreateDir { quoted: quoted(entry.dest), source: error })?;
		return copy_dir(host, opts, entry, &meta, &site, chain);
	}
	if file_type.is_symlink() {
		let site = entry_site(host, parent, name)
			.map_err(|error| CpFault::Link { quoted: quoted(entry.dest), source: error })?;
		if copy_link(host, opts, entry, &site)? && opts.verbose {
			announce(host, entry);
		}
		return Ok(());
	}
	if !file_type.is_file() {
		return Err(CpFault::Special { quoted: quoted(entry.source) });
	}
	if opts.make != Make::Copy {
		let site = entry_site(host, parent, name)
			.map_err(|error| CpFault::Link { quoted: quoted(entry.dest), source: error })?;
		make_link(host, opts, entry, entry.path, &site)?;
		if opts.verbose {
			announce(host, entry);
		}
		return Ok(());
	}
	let (mut reader, meta) = open_source(host, entry.path, entry.source)?;
	let site = entry_site(host, parent, name)
		.map_err(|error| CpFault::Create { quoted: quoted(entry.dest), source: error })?;
	if copy_file(host, opts, &mut reader, &meta, entry, &site)? && opts.verbose {
		announce(host, entry);
	}
	Ok(())
}

/// The write site of `name` in `parent`, the physical path of a destination
/// directory this copy reached. Every entry is admitted on its own, as a
/// policy may deny part of a tree, and `parent` is walked again from `/`
/// without following any link, so a directory swapped for a link during the
/// copy fails the walk instead of redirecting it.
fn entry_site(host: &Host, parent: &Path, name: &OsStr) -> io::Result<WriteSite> {
	let path = parent.join(name);
	host.admit_write(&path)?;
	let dir = DirFd::open_walk(parent, SymlinkBehavior::NoFollow)?;
	Ok(WriteSite { dir, name: name.to_os_string(), path })
}

/// Admits reading `path`, a source that is not opened (a symbolic link whose
/// target is read), through the installed policy.
fn admit_read(host: &Host, path: &Path) -> io::Result<()> {
	match host.path_policy() {
		Some(policy) => policy
			.check_read(path)
			.map_err(|denied| io::Error::new(io::ErrorKind::PermissionDenied, denied)),
		None => Ok(()),
	}
}

/// Recreates the symbolic link `entry` (GNU `-P`) at `site`: a link with the
/// same target is made under a temporary name and renamed over the
/// destination's name in the walked directory. An existing destination is
/// left alone under `-n` and backed up under `-b`, as for a file; `false`
/// when `-n` left it.
fn copy_link(
	host: &Host,
	opts: &Opts,
	entry: &Entry<'_>,
	site: &WriteSite,
) -> Result<bool, CpFault> {
	admit_read(host, entry.path).map_err(|error| open_fault(entry.source, error))?;
	let link = fs::symlink_metadata(entry.path)
		.map_err(|error| CpFault::Stat { quoted: quoted(entry.source), source: error })?;
	let target = fs::read_link(entry.path)
		.map_err(|error| CpFault::ReadLink { quoted: quoted(entry.source), source: error })?;
	let existing = match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) => Some(stat),
		Err(error) if error.kind() == io::ErrorKind::NotFound => None,
		Err(error) => return Err(CpFault::Stat { quoted: quoted(entry.dest), source: error }),
	};
	if let Some(stat) = existing {
		if is_kind(&stat, libc::S_IFDIR) {
			return Err(CpFault::OverwriteDirectory { quoted: quoted(entry.dest) });
		}
		if stat.st_dev as u64 == link.dev() && stat.st_ino as u64 == link.ino() {
			return Err(CpFault::SameFile {
				source_quoted: quoted(entry.source),
				dest_quoted:   quoted(entry.dest),
			});
		}
		if opts.no_clobber {
			return Ok(false);
		}
		back_up(host, opts, entry, site)?;
	}
	let fault = |error: io::Error| CpFault::Link { quoted: quoted(entry.dest), source: error };
	let temp = link_at_temp(host, site, &target).map_err(fault)?;
	site.dir.rename_at(&temp, &site.name).map_err(|error| {
		let _ = site.dir.unlink_at(&temp, false);
		fault(error)
	})?;
	Ok(true)
}

/// `-b`: keeps the existing destination at its backup name before it is
/// replaced; nothing without `-b`.
fn back_up(host: &Host, opts: &Opts, entry: &Entry<'_>, site: &WriteSite) -> Result<(), CpFault> {
	match file_backup::backup_name(&site.dir, &site.name, opts.backup, &opts.suffix) {
		Some(backup) => file_backup::make_backup(host, site, &backup)
			.map_err(|error| CpFault::Backup { quoted: quoted(entry.dest), source: error }),
		None => Ok(()),
	}
}

/// Makes a link to `target` under a fresh temporary name beside the site's
/// entry, admitted like the entry itself.
fn link_at_temp(host: &Host, site: &WriteSite, target: &Path) -> io::Result<OsString> {
	for _ in 0..TEMP_ATTEMPTS {
		let temp = atomic_write::temp_name(&site.name, "cp");
		host.admit_write(&site.path.with_file_name(&temp))?;
		match site.dir.symlink_at(target, &temp) {
			Ok(()) => return Ok(temp),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
			Err(error) => return Err(error),
		}
	}
	Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// `-s` or `-l`: makes `site` a symbolic link holding `target`, or a hard
/// link to the source, instead of a copy. An existing destination is
/// replaced only with `-f`, by renaming the new link over it.
fn make_link(
	host: &Host,
	opts: &Opts,
	entry: &Entry<'_>,
	target: &Path,
	site: &WriteSite,
) -> Result<(), CpFault> {
	let existing = match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) => Some(stat),
		Err(error) if error.kind() == io::ErrorKind::NotFound => None,
		Err(error) => return Err(CpFault::Stat { quoted: quoted(entry.dest), source: error }),
	};
	if let Some(stat) = existing {
		if is_kind(&stat, libc::S_IFDIR) {
			return Err(CpFault::OverwriteDirectory { quoted: quoted(entry.dest) });
		}
		if let Ok(meta) = fs::metadata(entry.path)
			&& stat.st_dev as u64 == meta.dev()
			&& stat.st_ino as u64 == meta.ino()
		{
			return Err(CpFault::SameFile {
				source_quoted: quoted(entry.source),
				dest_quoted:   quoted(entry.dest),
			});
		}
		if opts.no_clobber {
			return Ok(());
		}
		if !opts.force {
			let exists = io::Error::from_raw_os_error(libc::EEXIST);
			return Err(match opts.make {
				Make::Hard => CpFault::HardLink {
					dest_quoted:   quoted(entry.dest),
					source_quoted: quoted(entry.source),
					source:        exists,
				},
				_ => CpFault::Link { quoted: quoted(entry.dest), source: exists },
			});
		}
	}
	if opts.make == Make::Hard {
		return hard_link(host, entry, site);
	}
	let fault = |error: io::Error| CpFault::Link { quoted: quoted(entry.dest), source: error };
	let temp = link_at_temp(host, site, target).map_err(fault)?;
	site.dir.rename_at(&temp, &site.name).map_err(|error| {
		let _ = site.dir.unlink_at(&temp, false);
		fault(error)
	})
}

/// `-l`: hard-links the source at `site`. The link makes the source writable
/// through the destination's name, so its physical path is admitted for
/// writing (and reading) first; the link is made from the source's walked
/// directory without following a final link.
fn hard_link(host: &Host, entry: &Entry<'_>, site: &WriteSite) -> Result<(), CpFault> {
	let fault = |error: io::Error| CpFault::HardLink {
		dest_quoted:   quoted(entry.dest),
		source_quoted: quoted(entry.source),
		source:        error,
	};
	let physical = fs::canonicalize(entry.path).map_err(fault)?;
	admit_read(host, &physical).map_err(fault)?;
	host.admit_write(&physical).map_err(fault)?;
	let (Some(parent), Some(name)) = (physical.parent(), physical.file_name()) else {
		return Err(fault(io::Error::from_raw_os_error(libc::EISDIR)));
	};
	let from = DirFd::open_walk(parent, SymlinkBehavior::NoFollow).map_err(fault)?;
	for _ in 0..TEMP_ATTEMPTS {
		let temp = atomic_write::temp_name(&site.name, "cp");
		host
			.admit_write(&site.path.with_file_name(&temp))
			.map_err(fault)?;
		match from.link_at(name, &site.dir, &temp) {
			Ok(()) => {
				return site.dir.rename_at(&temp, &site.name).map_err(|error| {
					let _ = site.dir.unlink_at(&temp, false);
					fault(error)
				});
			},
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
			Err(error) => return Err(fault(error)),
		}
	}
	Err(fault(io::Error::from_raw_os_error(libc::EEXIST)))
}

fn is_kind(stat: &libc::stat, kind: libc::mode_t) -> bool {
	u32::from(stat.st_mode) & u32::from(libc::S_IFMT) == u32::from(kind)
}

/// Copies the open regular file `reader` (with metadata `meta`) to `site`;
/// `false` when `-n` left an existing destination alone.
fn copy_file(
	host: &Host,
	opts: &Opts,
	reader: &mut File,
	meta: &Metadata,
	entry: &Entry<'_>,
	site: &WriteSite,
) -> Result<bool, CpFault> {
	let existing = match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) => Some(stat),
		Err(error) if error.kind() == io::ErrorKind::NotFound => None,
		Err(error) => return Err(CpFault::Stat { quoted: quoted(entry.dest), source: error }),
	};
	// A new file gets the source's permission bits less the umask, the mode it
	// is created with. An existing regular file keeps its own mode: the
	// replacement is created no wider than it and set to it once written.
	let mut create_mode = meta.mode() & 0o777;
	let mut final_mode = None;
	if let Some(stat) = existing {
		if stat.st_dev as u64 == meta.dev() && stat.st_ino as u64 == meta.ino() {
			return Err(CpFault::SameFile {
				source_quoted: quoted(entry.source),
				dest_quoted:   quoted(entry.dest),
			});
		}
		if opts.no_clobber {
			return Ok(false);
		}
		let mode = u32::from(stat.st_mode);
		match mode & u32::from(libc::S_IFMT) {
			kind if kind == u32::from(libc::S_IFREG) => {
				create_mode = mode & 0o777;
				// New contents do not inherit set-user-ID or set-group-ID.
				final_mode = Some(mode & 0o1777);
			},
			kind if kind == u32::from(libc::S_IFLNK) => {},
			kind if kind == u32::from(libc::S_IFDIR) => {
				return Err(CpFault::OverwriteDirectory { quoted: quoted(entry.dest) });
			},
			_ if site.path == Path::new(DEV_NULL) => {
				write_dev_null(host, reader, entry.dest)?;
				return Ok(true);
			},
			_ => return Err(CpFault::Device { quoted: quoted(&site.path) }),
		}
	}
	if existing.is_some() {
		back_up(host, opts, entry, site)?;
	}
	if opts.preserve.mode {
		create_mode &= meta.mode() & 0o777;
		final_mode = Some(meta.mode() & 0o7777);
	}
	let preserve = opts.preserve;
	let finish = |source: &File, temp: &File| finish_copy(source, temp, meta, preserve, final_mode);
	replace(host, site, reader, create_mode, finish)
		.map_err(|error| CpFault::Write { quoted: quoted(entry.dest), source: error })?;
	Ok(true)
}

/// Applies what `--preserve` keeps to the written temporary file before it is
/// renamed into place: the owner (best effort, as GNU does for a user who may
/// not give files away), extended attributes, the final mode, then the
/// timestamps.
fn finish_copy(
	source: &File,
	temp: &File,
	meta: &Metadata,
	preserve: Preserve,
	final_mode: Option<u32>,
) -> io::Result<()> {
	if preserve.ownership {
		match std::os::unix::fs::fchown(temp, Some(meta.uid()), Some(meta.gid())) {
			Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {},
			result => result?,
		}
	}
	if preserve.xattr {
		xattr::copy_xattrs_fd(source, temp)?;
	}
	if let Some(mode) = final_mode {
		temp.set_permissions(std::fs::Permissions::from_mode(mode))?;
	}
	if preserve.timestamps {
		temp.set_times(
			fs::FileTimes::new()
				.set_accessed(meta.accessed()?)
				.set_modified(meta.modified()?),
		)?;
	}
	Ok(())
}

/// Writes `reader` into a sibling temporary file created with `create_mode`,
/// runs `finish` on the source and the written file, and renames it over the
/// site's name. Any failure after the temporary file exists removes it.
fn replace(
	host: &Host,
	site: &WriteSite,
	reader: &mut File,
	create_mode: u32,
	finish: impl FnOnce(&File, &File) -> io::Result<()>,
) -> io::Result<()> {
	let dir = site.path.parent().unwrap_or(Path::new("/"));
	let (temp_name, mut temp) =
		atomic_write::create_sibling_temp(host, dir, &site.name, "cp", create_mode)?;
	let result = io::copy(reader, &mut temp)
		.and_then(|_| finish(reader, &temp))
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
	/// A source directory could not be listed.
	#[error("cannot access {quoted}: {}", strip_errno(.source))]
	ReadDir { quoted: String, source: io::Error },
	/// Under `-L`, a link to a directory that is already being copied.
	#[error("cannot copy cyclic symbolic link {quoted}")]
	Cycle { quoted: String },
	/// A directory nested more than [`MAX_DEPTH`] levels below the operand.
	#[error("cannot copy {quoted}: directories nested more than {} deep", MAX_DEPTH)]
	TooDeep { quoted: String },
	/// A source link could not be read.
	#[error("cannot read symbolic link {quoted}: {}", strip_errno(.source))]
	ReadLink { quoted: String, source: io::Error },
	/// A directory source without `-r`.
	#[error("-r not specified; omitting directory {quoted}")]
	OmitDirectory { quoted: String },
	/// A directory copied into itself or its own subtree.
	#[error("cannot copy a directory, {source_quoted}, into itself, {dest_quoted}")]
	IntoItself { source_quoted: String, dest_quoted: String },
	/// The source and destination are one file.
	#[error("{source_quoted} and {dest_quoted} are the same file")]
	SameFile { source_quoted: String, dest_quoted: String },
	/// A file source onto an existing directory.
	#[error("cannot overwrite directory {quoted} with non-directory")]
	OverwriteDirectory { quoted: String },
	/// A directory source onto an existing non-directory.
	#[error("cannot overwrite non-directory {dest_quoted} with directory {source_quoted}")]
	OverwriteNonDirectory { dest_quoted: String, source_quoted: String },
	/// A FIFO, socket or device in a copied tree; `cp` copies none.
	#[error("cannot copy special file {quoted}")]
	Special { quoted: String },
	/// A destination that is a device other than `/dev/null` (ADR 0054 D5).
	#[error("refusing to write to device {quoted}")]
	Device { quoted: String },
	/// The destination could not be reached or created.
	#[error("cannot create regular file {quoted}: {}", strip_errno(.source))]
	Create { quoted: String, source: io::Error },
	/// A destination directory could not be reached or created.
	#[error("cannot create directory {quoted}: {}", strip_errno(.source))]
	CreateDir { quoted: String, source: io::Error },
	/// A hard link could not be admitted or made (`-l`).
	#[error("cannot create hard link {dest_quoted} to {source_quoted}: {}", strip_errno(.source))]
	HardLink { dest_quoted: String, source_quoted: String, source: io::Error },
	/// A destination link could not be reached or created.
	#[error("cannot create symbolic link {quoted}: {}", strip_errno(.source))]
	Link { quoted: String, source: io::Error },
	/// A created directory's mode could not be set.
	#[error("preserving permissions for {quoted}: {}", strip_errno(.source))]
	Attributes { quoted: String, source: io::Error },
	/// The contents could not be written or put in place.
	#[error("error writing {quoted}: {}", strip_errno(.source))]
	Write { quoted: String, source: io::Error },
	/// `--preserve=links`, which this `cp` does not keep.
	#[error("cannot preserve links: not supported by this cp")]
	PreserveLinks,
	/// `--preserve=context`, which this `cp` does not keep.
	#[error("cannot preserve context: not supported by this cp")]
	PreserveContext,
	/// The replaced destination could not be backed up (`-b`).
	#[error("cannot back up {quoted}: {}", strip_errno(.source))]
	Backup { quoted: String, source: io::Error },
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
