//! `tar` builtin: create, list and extract tar archives (ADR 0054 slice 6).
//!
//! An opt-in, unix-only port onto the omp2 host seam, behind the
//! `cap-shell-archive` feature. Every extracted entry is written through a
//! no-follow write site (`Host::open_write_site`) and a sibling temporary
//! file, so a link swapped in mid-run cannot redirect it. Extraction refuses
//! absolute member names, `..` components, a member whose parent passes
//! through a symlink made earlier in the same archive, hard links whose target
//! is absolute, `..`, or not a regular file, and setuid or setgid regular
//! files. Devices and FIFOs are never created.
//!
//! Deviations from GNU tar in this port: absolute names are refused rather
//! than stripped; `-C` applies to the whole run; hard links are archived as
//! copies; `-p`, `-m`, `-k`, `-v` and `-O` are not implemented.

use std::{
	collections::HashSet,
	ffi::{OsStr, OsString},
	fs::{self, File},
	io::{self, BufReader, BufWriter, Read, Write},
	os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
	path::{Component, Path, PathBuf},
};

use clap::{Arg, ArgAction, ArgMatches, Command};
use omp_shell::{PathAccess, PathPolicy, ShellExtensions, builtins::Registration};

use crate::{
	host::{Host, StreamWriter, Utility, WriteSite, matches_parser, util},
	support::{atomic_write, place, safe_traversal::SymlinkBehavior},
};

/// The exit status of a run that cancellation stopped (a shell's `SIGINT`).
const CANCELLED: i32 = 130;
const TRAILER: &str = "tar: Exiting with failure status due to previous errors";

pub(crate) struct Tar {
	matches: ArgMatches,
}

matches_parser!(Tar, app);

fn app() -> Command {
	Command::new("tar")
		.arg(
			Arg::new("create")
				.short('c')
				.long("create")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new("extract")
				.short('x')
				.long("extract")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new("list")
				.short('t')
				.long("list")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new("file")
				.short('f')
				.long("file")
				.value_name("ARCHIVE")
				.value_parser(clap::value_parser!(OsString))
				.action(ArgAction::Set),
		)
		.arg(
			Arg::new("directory")
				.short('C')
				.long("directory")
				.value_name("DIR")
				.value_parser(clap::value_parser!(OsString))
				.action(ArgAction::Set),
		)
		.arg(
			Arg::new("gzip")
				.short('z')
				.long("gzip")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new("bzip2")
				.short('j')
				.long("bzip2")
				.action(ArgAction::SetTrue),
		)
		.arg(
			Arg::new("xz")
				.short('J')
				.long("xz")
				.action(ArgAction::SetTrue),
		)
		.arg(Arg::new("zstd").long("zstd").action(ArgAction::SetTrue))
		.arg(
			Arg::new("operands")
				.value_name("FILE")
				.value_parser(clap::value_parser!(OsString))
				.action(ArgAction::Append),
		)
}

impl Utility for Tar {
	const NAME: &'static str = "tar";
	const USAGE_ERROR: u8 = 2;

	fn run(self, host: &mut Host) -> i32 {
		let config = match Config::from_matches(&self.matches) {
			Ok(config) => config,
			Err(message) => {
				host.error(message, 2);
				let _ =
					writeln!(host.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
				return 2;
			},
		};
		match config.mode {
			Mode::Create => create(host, &config),
			Mode::List => list(host, &config),
			Mode::Extract => extract(host, &config),
		}
		let status = host.exit_code();
		if status == 2 {
			let _ = writeln!(host.stderr, "{TRAILER}");
		}
		status
	}
}

/// Creates the `tar` builtin registration.
pub(crate) fn tar_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Tar, SE>()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
	Create,
	Extract,
	List,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
	Gzip,
	Bzip2,
	Xz,
	Zstd,
}

impl Codec {
	/// The compression a stream's first bytes identify.
	fn from_magic(prefix: &[u8]) -> Option<Self> {
		if prefix.starts_with(&[0x1f, 0x8b]) {
			Some(Self::Gzip)
		} else if prefix.starts_with(b"BZh") {
			Some(Self::Bzip2)
		} else if prefix.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
			Some(Self::Xz)
		} else if prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
			Some(Self::Zstd)
		} else {
			None
		}
	}
}

struct Config {
	mode:      Mode,
	archive:   OsString,
	directory: Option<OsString>,
	codec:     Option<Codec>,
	operands:  Vec<OsString>,
}

impl Config {
	fn from_matches(matches: &ArgMatches) -> Result<Self, &'static str> {
		let modes: Vec<Mode> =
			[("create", Mode::Create), ("extract", Mode::Extract), ("list", Mode::List)]
				.into_iter()
				.filter(|(id, _)| matches.get_flag(id))
				.map(|(_, mode)| mode)
				.collect();
		let mode = match modes.as_slice() {
			[mode] => *mode,
			[] => {
				return Err(
					"You must specify one of the '-Acdtrux', '--delete' or '--test-label' options",
				);
			},
			_ => {
				return Err(
					"You may not specify more than one '-Acdtrux', '--delete' or '--test-label' option",
				);
			},
		};
		let codecs: Vec<Codec> =
			[("gzip", Codec::Gzip), ("bzip2", Codec::Bzip2), ("xz", Codec::Xz), ("zstd", Codec::Zstd)]
				.into_iter()
				.filter(|(id, _)| matches.get_flag(id))
				.map(|(_, codec)| codec)
				.collect();
		if codecs.len() > 1 {
			return Err("Conflicting compression options");
		}
		Ok(Self {
			mode,
			archive: matches
				.get_one::<OsString>("file")
				.cloned()
				.unwrap_or_else(|| OsString::from("-")),
			directory: matches.get_one::<OsString>("directory").cloned(),
			codec: codecs.first().copied(),
			operands: matches
				.get_many::<OsString>("operands")
				.map(|values| values.cloned().collect())
				.unwrap_or_default(),
		})
	}

	fn is_stdio(&self) -> bool {
		self.archive.as_os_str() == "-"
	}
}

/// A diagnostic. It stays typed until [`Host::error`] renders it once.
#[derive(Debug, thiserror::Error)]
enum Fault {
	#[error("{quoted}: Cannot open: {}", strip_errno(.source))]
	Open { quoted: String, source: io::Error },
	#[error("{quoted}: {what}: {}", strip_errno(.source))]
	Member { quoted: String, what: &'static str, source: io::Error },
	#[error("{quoted}: Member name contains '..'")]
	DotDot { quoted: String },
	#[error("{quoted}: Member name is absolute; refused")]
	Absolute { quoted: String },
	#[error("{quoted}: Path leads through a symbolic link made by this archive")]
	ThroughLink { quoted: String },
	#[error("{quoted}: setuid or setgid member refused")]
	SetId { quoted: String },
	#[error("{quoted}: Cannot mknod: Operation not permitted")]
	Special { quoted: String },
	#[error("{quoted}: Not found in archive")]
	Missing { quoted: String },
	#[error("Cannot write: {}", strip_errno(.source))]
	Write { source: io::Error },
	#[error("Unexpected EOF in archive")]
	Eof,
	#[error("This does not look like a tar archive")]
	NotTar,
}

fn strip_errno(error: &io::Error) -> String {
	let mut message = error.to_string();
	if let Some(position) = message.find(" (os error ") {
		message.truncate(position);
	}
	message
}

fn quote(name: &[u8]) -> String {
	String::from_utf8_lossy(name).into_owned()
}

fn member(shown: &str, what: &'static str, source: io::Error) -> Fault {
	Fault::Member { quoted: shown.to_owned(), what, source }
}

/// The kind bits of a `stat` result, comparable with `S_IFDIR` and friends.
fn kind_of(stat: &libc::stat) -> u32 {
	u32::from(stat.st_mode) & u32::from(libc::S_IFMT)
}

fn is_dir(stat: &libc::stat) -> bool {
	kind_of(stat) == u32::from(libc::S_IFDIR)
}

fn is_file(stat: &libc::stat) -> bool {
	kind_of(stat) == u32::from(libc::S_IFREG)
}

/// Admits reading `path` through the installed policy, as `cp` does.
fn admit_read(host: &Host, path: &Path) -> io::Result<()> {
	match host.path_policy() {
		Some(policy) => policy
			.check_read(path)
			.map_err(|denied| io::Error::new(io::ErrorKind::PermissionDenied, denied)),
		None => Ok(()),
	}
}

// ── Create ────────────────────────────────────────────────────────────────────

/// The compressor between the tar stream and the archive sink.
enum Encoder {
	Plain(Box<dyn Write>),
	Gzip(flate2::write::GzEncoder<Box<dyn Write>>),
	Bzip2(bzip2::write::BzEncoder<Box<dyn Write>>),
	Xz(lzma_rust2::XzWriter<Box<dyn Write>>),
	Zstd(zstd::stream::write::Encoder<'static, Box<dyn Write>>),
}

impl Encoder {
	fn new(sink: Box<dyn Write>, codec: Option<Codec>) -> io::Result<Self> {
		Ok(match codec {
			None => Self::Plain(sink),
			Some(Codec::Gzip) => {
				Self::Gzip(flate2::write::GzEncoder::new(sink, flate2::Compression::default()))
			},
			Some(Codec::Bzip2) => {
				Self::Bzip2(bzip2::write::BzEncoder::new(sink, bzip2::Compression::default()))
			},
			Some(Codec::Xz) => {
				Self::Xz(lzma_rust2::XzWriter::new(sink, lzma_rust2::XzOptions::with_preset(6))?)
			},
			Some(Codec::Zstd) => Self::Zstd(zstd::stream::write::Encoder::new(sink, 0)?),
		})
	}

	fn finish(self) -> io::Result<()> {
		let mut sink = match self {
			Self::Plain(sink) => sink,
			Self::Gzip(encoder) => encoder.finish()?,
			Self::Bzip2(encoder) => encoder.finish()?,
			Self::Xz(encoder) => encoder.finish()?,
			Self::Zstd(encoder) => encoder.finish()?,
		};
		sink.flush()
	}
}

impl Write for Encoder {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		match self {
			Self::Plain(out) => out.write(buf),
			Self::Gzip(out) => out.write(buf),
			Self::Bzip2(out) => out.write(buf),
			Self::Xz(out) => out.write(buf),
			Self::Zstd(out) => out.write(buf),
		}
	}

	fn flush(&mut self) -> io::Result<()> {
		match self {
			Self::Plain(out) => out.flush(),
			Self::Gzip(out) => out.flush(),
			Self::Bzip2(out) => out.flush(),
			Self::Xz(out) => out.flush(),
			Self::Zstd(out) => out.flush(),
		}
	}
}

fn create(host: &mut Host, config: &Config) {
	if config.operands.is_empty() {
		host.error("Cowardly refusing to create an empty archive", 2);
		return;
	}
	let sink: Box<dyn Write> = if config.is_stdio() {
		if host.stdout.is_terminal() {
			host.error("Refusing to write archive contents to terminal (missing -f option?)", 2);
			return;
		}
		Box::new(StreamWriter::block(host.stdout_clone()))
	} else {
		match host.open_write(host.resolve(&config.archive), PathAccess::Truncate) {
			Ok(file) => Box::new(BufWriter::new(file)),
			Err(source) => {
				host.error(Fault::Open { quoted: quote(config.archive.as_encoded_bytes()), source }, 2);
				return;
			},
		}
	};
	let encoder = match Encoder::new(sink, config.codec) {
		Ok(encoder) => encoder,
		Err(source) => {
			host.error(Fault::Write { source }, 2);
			return;
		},
	};
	let mut builder = ::tar::Builder::new(encoder);
	let written = add_operands(host, &mut builder, config)
		.and_then(|()| builder.into_inner())
		.and_then(Encoder::finish);
	if let Err(source) = written {
		host.error(Fault::Write { source }, 2);
	}
}

/// Archives every operand under its name with leading `/` and `..` dropped.
fn add_operands(
	host: &mut Host,
	builder: &mut ::tar::Builder<Encoder>,
	config: &Config,
) -> io::Result<()> {
	for operand in &config.operands {
		if host.is_cancelled() {
			return Err(io::Error::from(io::ErrorKind::Interrupted));
		}
		let mut name: PathBuf = Path::new(operand)
			.components()
			.filter_map(|part| match part {
				Component::Normal(name) => Some(name),
				_ => None,
			})
			.collect();
		if name.as_os_str().is_empty() {
			// `.` names the working tree and is archived under `.`; any other
			// operand with no normal component (`/`, `..`) is reported, not
			// dropped, so a create never succeeds with an empty archive.
			if !operand.is_empty()
				&& Path::new(operand)
					.components()
					.all(|part| matches!(part, Component::CurDir))
			{
				name = PathBuf::from(".");
			} else {
				let shown = quote(operand.as_encoded_bytes());
				host.error(
					member_fault(&shown, "Cannot add", io::Error::from(io::ErrorKind::InvalidInput)),
					2,
				);
				continue;
			}
		}
		let mut path = host.resolve(operand);
		if name == Path::new(".") {
			// `.` is the directory itself, not a link to it: the shell's logical
			// cwd may be a symlink, and an `lstat` of that would archive one link.
			if let Ok(physical) = fs::canonicalize(&path) {
				path = physical;
			}
		}
		add(host, builder, &path, &name)?;
	}
	Ok(())
}

/// Archives `path` as `member`, recursing into directories. `Err` is a failure
/// to write the archive; problems with a file are reported and skipped.
fn add(
	host: &mut Host,
	builder: &mut ::tar::Builder<Encoder>,
	path: &Path,
	member: &Path,
) -> io::Result<()> {
	let shown = quote(member.as_os_str().as_encoded_bytes());
	let meta = match fs::symlink_metadata(path) {
		Ok(meta) => meta,
		Err(source) => {
			host.error(member_fault(&shown, "Cannot stat", source), 2);
			return Ok(());
		},
	};
	let mut header = ::tar::Header::new_gnu();
	header.set_mode(meta.mode() & 0o7777);
	header.set_mtime(meta.mtime().max(0).unsigned_abs());
	let file_type = meta.file_type();
	if file_type.is_dir() {
		header.set_entry_type(::tar::EntryType::Directory);
		header.set_size(0);
		builder.append_data(&mut header, member, io::empty())?;
		if let Err(source) = admit_read(host, path) {
			host.error(member_fault(&shown, "Cannot open", source), 2);
			return Ok(());
		}
		let mut names = match host.list_dir(path) {
			Ok(names) => names,
			Err(source) => {
				host.error(member_fault(&shown, "Cannot open", source), 2);
				return Ok(());
			},
		};
		names.sort();
		for name in names {
			add(host, builder, &path.join(&name), &member.join(&name))?;
		}
	} else if file_type.is_file() {
		header.set_entry_type(::tar::EntryType::Regular);
		header.set_size(meta.len());
		let file = match host.open_regular(path) {
			Ok(file) => file,
			Err(source) => {
				host.error(member_fault(&shown, "Cannot open", source), 2);
				return Ok(());
			},
		};
		builder.append_data(&mut header, member, file)?;
	} else if file_type.is_symlink() {
		let target = match host.read_link(path) {
			Ok(target) => target,
			Err(source) => {
				host.error(member_fault(&shown, "Cannot readlink", source), 2);
				return Ok(());
			},
		};
		header.set_entry_type(::tar::EntryType::Symlink);
		header.set_size(0);
		builder.append_link(&mut header, member, target)?;
	} else {
		let _ = writeln!(host.stderr, "tar: {shown}: file type not archived; file ignored");
	}
	Ok(())
}

fn member_fault(shown: &str, what: &'static str, source: io::Error) -> Fault {
	member(shown, what, source)
}

// ── List and extract
// ──────────────────────────────────────────────────────────

/// Opens the archive (stdin or a file) and decompresses it: by the codec named,
/// else by the stream's magic bytes.
fn open_input(host: &Host, config: &Config) -> io::Result<Box<dyn Read>> {
	let mut source: Box<dyn Read> = if config.is_stdio() {
		Box::new(BufReader::new(host.stdin.file().try_clone()?))
	} else {
		Box::new(BufReader::new(host.open_read(host.resolve(&config.archive))?))
	};
	let mut prefix = [0u8; 6];
	let mut filled = 0;
	while filled < prefix.len() {
		match source.read(&mut prefix[filled..]) {
			Ok(0) => break,
			Ok(read) => filled += read,
			Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
			Err(error) => return Err(error),
		}
	}
	let codec = config
		.codec
		.or_else(|| Codec::from_magic(&prefix[..filled]));
	let stream: Box<dyn Read> = Box::new(io::Cursor::new(prefix).take(filled as u64).chain(source));
	let decoded: Box<dyn Read> = match codec {
		None => stream,
		Some(Codec::Gzip) => Box::new(flate2::read::MultiGzDecoder::new(stream)),
		Some(Codec::Bzip2) => Box::new(bzip2::read::MultiBzDecoder::new(stream)),
		Some(Codec::Xz) => Box::new(lzma_rust2::XzReader::new(stream, true)),
		Some(Codec::Zstd) => Box::new(zstd::stream::read::Decoder::new(stream)?),
	};
	Ok(decoded)
}

/// Whether the member `name` is one of the operands, or lies inside one; marks
/// the operands it matches.
fn selected(operands: &[OsString], found: &mut [bool], name: &str) -> bool {
	if operands.is_empty() {
		return true;
	}
	let name = name.trim_end_matches('/');
	let mut any = false;
	for (index, operand) in operands.iter().enumerate() {
		let operand = operand.to_string_lossy();
		let operand = operand.trim_end_matches('/');
		if name == operand
			|| name
				.strip_prefix(operand)
				.is_some_and(|rest| rest.starts_with('/'))
		{
			found[index] = true;
			any = true;
		}
	}
	any
}

fn report_missing(host: &mut Host, config: &Config, found: &[bool]) {
	for (operand, found) in config.operands.iter().zip(found) {
		if !found {
			host.error(Fault::Missing { quoted: quote(operand.as_encoded_bytes()) }, 2);
		}
	}
}

fn list(host: &mut Host, config: &Config) {
	let input = match open_input(host, config) {
		Ok(input) => input,
		Err(source) => {
			host.error(Fault::Open { quoted: quote(config.archive.as_encoded_bytes()), source }, 2);
			return;
		},
	};
	let mut archive = ::tar::Archive::new(input);
	let Ok(entries) = archive.entries() else {
		host.error(Fault::NotTar, 2);
		return;
	};
	let mut found = vec![false; config.operands.len()];
	let mut out = host.stdout_writer();
	for entry in entries {
		let Ok(entry) = entry else {
			host.error(Fault::Eof, 2);
			break;
		};
		let raw = entry.path_bytes().into_owned();
		let name = quote(&raw);
		if selected(&config.operands, &mut found, &name) {
			let _ = writeln!(out, "{name}");
		}
	}
	let _ = out.flush();
	report_missing(host, config, &found);
}

fn extract(host: &mut Host, config: &Config) {
	let root = match &config.directory {
		Some(dir) => host.resolve(dir),
		None => host.cwd().to_path_buf(),
	};
	let root = match fs::canonicalize(&root) {
		Ok(root) if root.is_dir() => root,
		Ok(_) => {
			let source = io::Error::from(io::ErrorKind::NotADirectory);
			host.error(Fault::Open { quoted: quote(root.as_os_str().as_encoded_bytes()), source }, 2);
			return;
		},
		Err(source) => {
			host.error(Fault::Open { quoted: quote(root.as_os_str().as_encoded_bytes()), source }, 2);
			return;
		},
	};
	let input = match open_input(host, config) {
		Ok(input) => input,
		Err(source) => {
			host.error(Fault::Open { quoted: quote(config.archive.as_encoded_bytes()), source }, 2);
			return;
		},
	};
	let mut archive = ::tar::Archive::new(input);
	let Ok(entries) = archive.entries() else {
		host.error(Fault::NotTar, 2);
		return;
	};
	let mut extractor = Extractor { root, links: HashSet::new() };
	let mut found = vec![false; config.operands.len()];
	for entry in entries {
		if host.is_cancelled() {
			host.error("interrupted", CANCELLED);
			return;
		}
		let Ok(mut entry) = entry else {
			host.error(Fault::Eof, 2);
			break;
		};
		let raw = entry.path_bytes().into_owned();
		let name = quote(&raw);
		if !selected(&config.operands, &mut found, &name) {
			continue;
		}
		extractor.member(host, &mut entry, &raw);
	}
	report_missing(host, config, &found);
}

/// The extraction state: the canonical destination and the symlinks this
/// archive has created, by their relative member paths.
struct Extractor {
	root:  PathBuf,
	links: HashSet<PathBuf>,
}

impl Extractor {
	fn member<R: Read>(&mut self, host: &mut Host, entry: &mut ::tar::Entry<'_, R>, raw: &[u8]) {
		let shown = quote(raw);
		if let Err(fault) = self.apply(&*host, entry, raw, &shown) {
			host.error(fault, 2);
		}
	}

	fn apply<R: Read>(
		&mut self,
		host: &Host,
		entry: &mut ::tar::Entry<'_, R>,
		raw: &[u8],
		shown: &str,
	) -> Result<(), Fault> {
		if raw.starts_with(b"/") {
			return Err(Fault::Absolute { quoted: shown.to_owned() });
		}
		if raw.split(|&byte| byte == b'/').any(|part| part == b"..") {
			return Err(Fault::DotDot { quoted: shown.to_owned() });
		}
		let parts: Vec<OsString> = raw
			.split(|&byte| byte == b'/')
			.filter(|part| !part.is_empty() && *part != b".")
			.map(|part| <OsString as std::os::unix::ffi::OsStringExt>::from_vec(part.to_vec()))
			.collect();
		if parts.is_empty() {
			return Ok(());
		}
		for end in 1..parts.len() {
			let prefix: PathBuf = parts[..end].iter().collect();
			if self.links.contains(&prefix) {
				return Err(Fault::ThroughLink { quoted: shown.to_owned() });
			}
		}
		let rel: PathBuf = parts.iter().collect();
		let kind = entry.header().entry_type();
		let mode = entry.header().mode().unwrap_or(0o644);
		let link: Option<Vec<u8>> = entry.link_name_bytes().map(|target| target.into_owned());
		let (parents, _) = parts.split_at(parts.len() - 1);
		if kind.is_dir() {
			return ensure_dirs(host, &self.root, &parts, shown);
		}
		ensure_dirs(host, &self.root, parents, shown)?;
		if kind.is_file() {
			if mode & 0o6000 != 0 {
				return Err(Fault::SetId { quoted: shown.to_owned() });
			}
			return write_file(host, &self.root, &rel, entry, mode, shown);
		}
		if kind.is_symlink() {
			make_link(host, &self.root, &rel, &link.unwrap_or_default(), shown)?;
			self.links.insert(rel);
			return Ok(());
		}
		if kind.is_hard_link() {
			let target = link.unwrap_or_default();
			let target_parts: Vec<&[u8]> = target
				.split(|&byte| byte == b'/')
				.filter(|part| !part.is_empty() && *part != b".")
				.collect();
			for end in 1..target_parts.len() {
				let prefix: PathBuf = target_parts[..end]
					.iter()
					.map(|part| Path::new(OsStr::from_bytes(part)))
					.collect();
				if self.links.contains(&prefix) {
					return Err(Fault::ThroughLink { quoted: quote(&target) });
				}
			}
			return make_hard_link(host, &self.root, &rel, &target, shown);
		}
		Err(Fault::Special { quoted: shown.to_owned() })
	}
}

/// Creates `parts` as directories under `root`, each through a no-follow site.
fn ensure_dirs(host: &Host, root: &Path, parts: &[OsString], shown: &str) -> Result<(), Fault> {
	for end in 1..=parts.len() {
		let rel: PathBuf = parts[..end].iter().collect();
		let site = host
			.open_write_site(root.join(&rel))
			.map_err(|source| member(shown, "Cannot mkdir", source))?;
		match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
			Ok(stat) if is_dir(&stat) => {},
			Ok(_) => {
				return Err(member(
					shown,
					"Cannot mkdir",
					io::Error::from(io::ErrorKind::NotADirectory),
				));
			},
			Err(source) if source.kind() == io::ErrorKind::NotFound => {
				site
					.dir
					.mkdir_at(&site.name, 0o777 & !host.umask())
					.map_err(|source| member(shown, "Cannot mkdir", source))?;
			},
			Err(source) => return Err(member(shown, "Cannot mkdir", source)),
		}
	}
	Ok(())
}

/// Clears `site` for a new non-directory: an existing entry is removed, never
/// written through; an existing directory is refused.
fn clear(site: &WriteSite, shown: &str) -> Result<(), Fault> {
	match site.dir.stat_at(&site.name, SymlinkBehavior::NoFollow) {
		Ok(stat) if is_dir(&stat) => {
			Err(member(shown, "Cannot open", io::Error::from(io::ErrorKind::IsADirectory)))
		},
		Ok(_) => site
			.dir
			.unlink_at(&site.name, false)
			.map_err(|source| member(shown, "Cannot open", source)),
		Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
		Err(source) => Err(member(shown, "Cannot open", source)),
	}
}

/// Writes `data` to `rel` under `root` through a sibling temporary file that is
/// renamed over the name in its no-follow directory.
fn write_file<R: Read>(
	host: &Host,
	root: &Path,
	rel: &Path,
	data: &mut R,
	mode: u32,
	shown: &str,
) -> Result<(), Fault> {
	let site = host
		.open_write_site(root.join(rel))
		.map_err(|source| member(shown, "Cannot open", source))?;
	let parent = site.path.parent().unwrap_or(root);
	let (temp, mut file) =
		atomic_write::create_sibling_temp(host, parent, &site.name, "tar", mode & 0o777)
			.map_err(|source| member(shown, "Cannot open", source))?;
	let written = io::copy(data, &mut file).map(drop).and_then(|()| {
		drop(file);
		site.dir.rename_at(&temp, &site.name)
	});
	if let Err(source) = written {
		let _ = site.dir.unlink_at(&temp, false);
		return Err(member(shown, "Cannot write", source));
	}
	Ok(())
}

/// Recreates the symbolic link `rel` with `target` under `root`.
fn make_link(
	host: &Host,
	root: &Path,
	rel: &Path,
	target: &[u8],
	shown: &str,
) -> Result<(), Fault> {
	let site = host
		.open_write_site(root.join(rel))
		.map_err(|source| member(shown, "Cannot open", source))?;
	clear(&site, shown)?;
	site
		.dir
		.symlink_at(Path::new(OsStr::from_bytes(target)), &site.name)
		.map_err(|source| member(shown, "Cannot create symbolic link", source))
}

/// Hard-links `rel` to the regular file `target`, which must be a relative
/// name that stays under `root` and is reached without following a link.
fn make_hard_link(
	host: &Host,
	root: &Path,
	rel: &Path,
	target: &[u8],
	shown: &str,
) -> Result<(), Fault> {
	if target.starts_with(b"/") {
		return Err(Fault::Absolute { quoted: quote(target) });
	}
	if target.split(|&byte| byte == b'/').any(|part| part == b"..") {
		return Err(Fault::DotDot { quoted: quote(target) });
	}
	let source_rel: PathBuf = target
		.split(|&byte| byte == b'/')
		.filter(|part| !part.is_empty() && *part != b".")
		.map(|part| Path::new(OsStr::from_bytes(part)).to_path_buf())
		.collect();
	let source = host
		.open_write_site(root.join(&source_rel))
		.map_err(|source| member(shown, "Cannot hard link", source))?;
	// `open_write_site` resolves links in the parent once and admits the physical
	// path, so a link that already exists beneath the root can lead outside it.
	if !source.path.starts_with(root) {
		return Err(member(shown, "Cannot hard link", io::Error::from(io::ErrorKind::InvalidInput)));
	}
	place::admit_move(host.path_policy().map(|policy| &**policy), &source.path)
		.map_err(|source| member(shown, "Cannot hard link", source))?;
	match source.dir.stat_at(&source.name, SymlinkBehavior::NoFollow) {
		Ok(stat) if is_file(&stat) => {},
		Ok(_) => {
			return Err(member(
				shown,
				"Cannot hard link",
				io::Error::from(io::ErrorKind::InvalidInput),
			));
		},
		Err(source) => return Err(member(shown, "Cannot hard link", source)),
	}
	let dest = host
		.open_write_site(root.join(rel))
		.map_err(|source| member(shown, "Cannot open", source))?;
	clear(&dest, shown)?;
	source
		.dir
		.link_at(&source.name, &dest.dir, &dest.name)
		.map_err(|source| member(shown, "Cannot hard link", source))
}

#[cfg(test)]
#[path = "tar_tests.rs"]
mod tests;
