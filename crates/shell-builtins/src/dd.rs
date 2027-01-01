//! `dd` builtin: copy a file, converting and formatting according to its
//! operands (ADR 0054 slice 5).
//!
//! An independent port of the upstream `dd` (uutils coreutils lineage, MIT)
//! onto the omp2 host seam. The input is opened with
//! [`Host::open_read_nonblocking`], so the read policy applies and an open
//! never waits for a writer. A FIFO or socket input is refused by its own type;
//! a character or block device is read, and a read that would block polls, so
//! cancellation is observed. The output is opened with [`Host::open_write`],
//! so the write policy judges the one open; no device but `/dev/null` is
//! written (ADR 0054 D5), and the device and FIFO or socket checks run before
//! the open. Block operands are capped at 64 MiB (MAX_BLOCK_BYTES). Without
//! `if=` or `of=` the command's own standard streams are used, and seeks on
//! them go through their descriptors when they have one.
//!
//! Not ported: `iflag`/`oflag` open flags other than `append`,
//! `fullblock` and `sync`/`dsync` on output (which syncs once, at the end);
//! the rest are accepted and ignored. `status=progress` prints the final
//! statistics only. GNU's partial-read and "cannot skip" diagnostics are not
//! printed. Input that cannot seek is read and discarded up to the skip.

mod tables;

use std::{
	ffi::{OsStr, OsString},
	fs::File,
	io::{self, Read, Seek, SeekFrom, Write},
	os::{
		fd::AsFd as _,
		unix::{ffi::OsStrExt as _, fs::FileTypeExt as _},
	},
	path::Path,
	time::Instant,
};

use clap::{Arg, ArgMatches, Command};
use omp_shell::{PathAccess, ShellExtensions, builtins::Registration};

use crate::{
	host::{Host, Utility, follow_links, matches_parser, util},
	support::{openfile, quote::Quotable},
};

/// The operand list; every operand is `NAME=VALUE`.
const OPERANDS: &str = "operands";

/// The one device `dd` writes to (ADR 0054 D5).
const DEV_NULL: &str = "/dev/null";

/// The exit status of a copy that cancellation stopped (a shell's `SIGINT`).
const CANCELLED: i32 = 130;

/// How long a read that would block waits before it checks for cancellation.
const POLL_MS: i32 = 200;

// `conv=` bits.
const C_ASCII: u32 = 1 << 0;
const C_EBCDIC: u32 = 1 << 1;
const C_IBM: u32 = 1 << 2;
const C_BLOCK: u32 = 1 << 3;
const C_UNBLOCK: u32 = 1 << 4;
const C_LCASE: u32 = 1 << 5;
const C_UCASE: u32 = 1 << 6;
const C_SWAB: u32 = 1 << 7;
const C_NOERROR: u32 = 1 << 8;
const C_NOTRUNC: u32 = 1 << 9;
const C_SYNC: u32 = 1 << 10;
const C_NOCREAT: u32 = 1 << 11;
const C_EXCL: u32 = 1 << 12;
const C_FDATASYNC: u32 = 1 << 13;
const C_FSYNC: u32 = 1 << 14;
const C_SPARSE: u32 = 1 << 15;

const CONVERSIONS: &[(&str, u32)] = &[
	("ascii", C_ASCII | C_UNBLOCK),
	("ebcdic", C_EBCDIC | C_BLOCK),
	("ibm", C_IBM | C_BLOCK),
	("block", C_BLOCK),
	("unblock", C_UNBLOCK),
	("lcase", C_LCASE),
	("ucase", C_UCASE),
	("sparse", C_SPARSE),
	("swab", C_SWAB),
	("sync", C_SYNC),
	("excl", C_EXCL),
	("nocreat", C_NOCREAT),
	("notrunc", C_NOTRUNC),
	("noerror", C_NOERROR),
	("fdatasync", C_FDATASYNC),
	("fsync", C_FSYNC),
];

// `iflag=` and `oflag=` bits. The other names GNU accepts are accepted and
// have no bits.
const F_FULLBLOCK: u32 = 1 << 0;
const F_APPEND: u32 = 1 << 1;
const F_SYNC: u32 = 1 << 2;

const IFLAGS: &[(&str, u32)] = &[
	("fullblock", F_FULLBLOCK),
	("append", 0),
	("binary", 0),
	("cio", 0),
	("direct", 0),
	("directory", 0),
	("dsync", 0),
	("noatime", 0),
	("nocache", 0),
	("noctty", 0),
	("nofollow", 0),
	("nolinks", 0),
	("nonblock", 0),
	("sync", 0),
	("text", 0),
];

const OFLAGS: &[(&str, u32)] = &[
	("append", F_APPEND),
	("sync", F_SYNC),
	("dsync", F_SYNC),
	("binary", 0),
	("cio", 0),
	("direct", 0),
	("directory", 0),
	("noatime", 0),
	("nocache", 0),
	("noctty", 0),
	("nofollow", 0),
	("nolinks", 0),
	("nonblock", 0),
	("text", 0),
];

const SI_UNITS: &[&str] = &["B", "kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB", "RB", "QB"];
const IEC_UNITS: &[&str] =
	&["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB", "RiB", "QiB"];

/// What `status=` prints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Status {
	None,
	NoXfer,
	Default,
}

/// A `skip=`, `seek=` or `count=` operand: a block count, or a byte count
/// when its spelling ends in `B`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Amount {
	value: u64,
	bytes: bool,
}

/// A `dd` diagnostic. It stays typed until [`Host::error`] renders it once.
#[derive(Debug, thiserror::Error)]
enum DdFault {
	/// An operand name that is not one `dd` knows.
	#[error("unrecognized operand {quoted}")]
	Unrecognized { quoted: String },
	/// A number that is not one, or is too large.
	#[error("invalid number: {quoted}{reason}")]
	InvalidNumber { quoted: String, reason: &'static str },
	/// A `conv=`, `iflag=` or `oflag=` symbol that is not one `dd` knows.
	#[error("invalid {kind} {quoted}")]
	Symbol { kind: &'static str, quoted: String },
	/// A `status=` level that is not one `dd` knows.
	#[error("invalid status level {quoted}")]
	Status { quoted: String },
	/// Two conversions that cannot be combined.
	#[error("cannot combine {first} and {second}")]
	Combine { first: &'static str, second: &'static str },
	/// Three conversions of which two may not be combined.
	#[error("cannot combine any two of {{ascii,ebcdic,ibm}}")]
	CombineAny,
	/// A block size above MAX_BLOCK_BYTES, refused before any buffer exists.
	#[error("{operand}={value} exceeds the {max}-byte block limit")]
	BlockTooLarge { operand: &'static str, value: u64, max: u64 },
	/// A buffer the copy needs could not be allocated.
	#[error("cannot allocate a {bytes}-byte buffer")]
	Alloc { bytes: u64 },
	/// A FIFO or socket was named as output; dd refuses to block opening one.
	#[error("refusing to write to special file {quoted}")]
	SpecialOutput { quoted: String },
	/// A file could not be opened.
	#[error("failed to open {quoted}: {}", strip_errno(.source))]
	Open { quoted: String, source: io::Error },
	/// A FIFO or socket was named as input; `dd` refuses to block on one.
	#[error("cannot read special file {quoted}")]
	Special { quoted: String },
	/// A device other than `/dev/null` was named as output (ADR 0054 D5).
	#[error("refusing to write to device {quoted}")]
	Device { quoted: String },
	/// The input could not be read.
	#[error("error reading {quoted}: {}", strip_errno(.source))]
	Read { quoted: String, source: io::Error },
	/// The output could not be written.
	#[error("error writing {quoted}: {}", strip_errno(.source))]
	Write { quoted: String, source: io::Error },
	/// The output could not be positioned.
	#[error("cannot seek {quoted}: {}", strip_errno(.source))]
	Seek { quoted: String, source: io::Error },
	/// The output could not be truncated to its length.
	#[error("failed to truncate to {size} bytes in output file {quoted}: {}", strip_errno(.source))]
	Truncate { quoted: String, size: u64, source: io::Error },
	/// The output could not be flushed to storage.
	#[error("failed to {what} {quoted}: {}", strip_errno(.source))]
	Sync { what: &'static str, quoted: String, source: io::Error },
}

/// Parsed `dd` invocation: the operands, verbatim.
pub(crate) struct Dd {
	matches: ArgMatches,
}

matches_parser!(Dd, app);

impl Utility for Dd {
	const NAME: &'static str = "dd";

	fn run(self, host: &mut Host) -> i32 {
		let operands: Vec<OsString> = self
			.matches
			.get_many::<OsString>(OPERANDS)
			.map(|values| values.cloned().collect())
			.unwrap_or_default();
		match Settings::parse(host, &operands) {
			Ok(settings) => Copier::new(host, settings).main(),
			Err(code) => code,
		}
	}
}

fn app() -> Command {
	Command::new(Dd::NAME).arg(
		Arg::new(OPERANDS)
			.num_args(0..)
			.value_parser(clap::value_parser!(OsString)),
	)
}

/// Creates the `dd` builtin registration.
pub(crate) fn dd_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Dd, SE>()
}

/// Everything the operands select, after GNU's cross-operand rules.
struct Settings {
	input:  Option<OsString>,
	output: Option<OsString>,
	ibs:    usize,
	obs:    usize,
	cbs:    usize,
	/// No `bs=`: partial input blocks are gathered into `obs` blocks.
	gather: bool,
	conv:   u32,
	iflags: u32,
	oflags: u32,
	status: Status,
	skip:   Amount,
	seek:   Amount,
	count:  Option<Amount>,
}

impl Settings {
	/// Reads the `NAME=VALUE` operands. The last value of a name wins, and the
	/// combinations GNU refuses are refused here, before anything is opened.
	fn parse(host: &mut Host, operands: &[OsString]) -> Result<Self, i32> {
		let mut input = None;
		let mut output = None;
		let mut block = None;
		let mut ibs = None;
		let mut obs = None;
		let mut cbs = None;
		let mut conv = 0;
		let mut iflags = 0;
		let mut oflags = 0;
		let mut status = Status::Default;
		let mut skip = Amount::default();
		let mut seek = Amount::default();
		let mut count = None;
		for operand in operands {
			let bytes = operand.as_bytes();
			let Some(eq) = bytes.iter().position(|&byte| byte == b'=') else {
				return fail(host, DdFault::Unrecognized { quoted: quoted(operand) });
			};
			let value = OsStr::from_bytes(&bytes[eq + 1..]);
			let text = std::str::from_utf8(&bytes[eq + 1..]).unwrap_or("");
			match &bytes[..eq] {
				b"if" => input = Some(value.to_os_string()),
				b"of" => output = Some(value.to_os_string()),
				b"bs" => block = Some(block_size(host, "bs", text)?),
				b"ibs" => ibs = Some(block_size(host, "ibs", text)?),
				b"obs" => obs = Some(block_size(host, "obs", text)?),
				b"cbs" => cbs = Some(block_size(host, "cbs", text)?),
				b"count" => count = Some(amount(host, text)?),
				b"skip" | b"iseek" => skip = amount(host, text)?,
				b"seek" | b"oseek" => seek = amount(host, text)?,
				b"conv" => conv |= symbols(host, text, CONVERSIONS, "conversion")?,
				b"iflag" => iflags |= symbols(host, text, IFLAGS, "input flag")?,
				b"oflag" => oflags |= symbols(host, text, OFLAGS, "output flag")?,
				b"status" => status = status_level(host, text)?,
				_ => return fail(host, DdFault::Unrecognized { quoted: quoted(operand) }),
			}
		}
		if (conv & (C_ASCII | C_EBCDIC | C_IBM)).count_ones() > 1 {
			return fail(host, DdFault::CombineAny);
		}
		if conv & C_BLOCK != 0 && conv & C_UNBLOCK != 0 {
			return fail(host, DdFault::Combine { first: "block", second: "unblock" });
		}
		if conv & C_LCASE != 0 && conv & C_UCASE != 0 {
			return fail(host, DdFault::Combine { first: "lcase", second: "ucase" });
		}
		if conv & C_EXCL != 0 && conv & C_NOCREAT != 0 {
			return fail(host, DdFault::Combine { first: "excl", second: "nocreat" });
		}
		// `conv=block` and `unblock` need a record size.
		let cbs = cbs.unwrap_or(0);
		if cbs == 0 {
			conv &= !(C_BLOCK | C_UNBLOCK);
		}
		let (ibs, obs) = match block {
			Some(size) => (size, size),
			None => (ibs.unwrap_or(512), obs.unwrap_or(512)),
		};
		Ok(Self {
			input,
			output,
			ibs,
			obs,
			cbs,
			gather: block.is_none(),
			conv,
			iflags,
			oflags,
			status,
			skip,
			seek,
			count,
		})
	}
}

/// Reports `fault` and returns the exit status it sets.
fn fail<T>(host: &mut Host, fault: DdFault) -> Result<T, i32> {
	host.error(fault, 1);
	Err(1)
}

/// A zeroed buffer of len bytes, or the fault when the allocator refuses. The
/// reserve is fallible, so a host short of memory reports a fault instead of
/// aborting the shell.
fn zeroed(len: usize) -> Result<Vec<u8>, DdFault> {
	let mut buf = Vec::new();
	buf.try_reserve_exact(len)
		.map_err(|_| DdFault::Alloc { bytes: len as u64 })?;
	buf.resize(len, 0);
	Ok(buf)
}

/// The bytes a `skip=`, `seek=` or `count=`-style amount stands for.
fn bytes_of(amount: Amount, block: usize) -> u64 {
	if amount.bytes {
		amount.value
	} else {
		amount.value.saturating_mul(block as u64)
	}
}

/// Largest block an operand may name: ibs, obs, bs and cbs. A block is one
/// buffer the shell process holds, so one operand may not ask for more memory
/// than a copy can use. The value is a chosen bound, not a measured one.
const MAX_BLOCK_BYTES: u64 = 64 * 1024 * 1024;

/// A block size: a positive number of bytes, at most MAX_BLOCK_BYTES.
fn block_size(host: &mut Host, operand: &'static str, text: &str) -> Result<usize, i32> {
	let parsed = amount(host, text)?;
	if parsed.bytes || parsed.value == 0 {
		return fail(host, DdFault::InvalidNumber { quoted: quoted(text), reason: "" });
	}
	if parsed.value > MAX_BLOCK_BYTES {
		return fail(host, DdFault::BlockTooLarge {
			operand,
			value: parsed.value,
			max: MAX_BLOCK_BYTES,
		});
	}
	Ok(parsed.value as usize)
}

fn amount(host: &mut Host, text: &str) -> Result<Amount, i32> {
	match parse_number(text) {
		Ok(parsed) => Ok(parsed),
		Err(NumberError::Invalid) => {
			fail(host, DdFault::InvalidNumber { quoted: quoted(text), reason: "" })
		},
		Err(NumberError::Overflow) => fail(host, DdFault::InvalidNumber {
			quoted: quoted(text),
			reason: ": Value too large for defined data type",
		}),
	}
}

#[derive(Debug, Eq, PartialEq)]
enum NumberError {
	Invalid,
	Overflow,
}

/// Parses `N`, `N`x`M`... with the GNU suffixes. A trailing `B` after a digit
/// counts bytes rather than blocks.
fn parse_number(text: &str) -> Result<Amount, NumberError> {
	let (body, bytes) = match text.strip_suffix('B') {
		Some(body) if body.ends_with(|c: char| c.is_ascii_digit()) => (body, true),
		_ => (text, false),
	};
	let mut product: u128 = 1;
	for factor in body.split('x') {
		product = product
			.checked_mul(parse_factor(factor)?)
			.ok_or(NumberError::Overflow)?;
	}
	let value = u64::try_from(product).map_err(|_| NumberError::Overflow)?;
	Ok(Amount { value, bytes })
}

fn parse_factor(factor: &str) -> Result<u128, NumberError> {
	let digits = factor.bytes().take_while(u8::is_ascii_digit).count();
	if digits == 0 {
		return Err(NumberError::Invalid);
	}
	let number: u128 = factor[..digits]
		.parse()
		.map_err(|_| NumberError::Overflow)?;
	let unit = match &factor[digits..] {
		"" | "c" => 1,
		"w" => 2,
		"b" => 512,
		suffix => unit_multiplier(suffix).ok_or(NumberError::Invalid)?,
	};
	number.checked_mul(unit).ok_or(NumberError::Overflow)
}

/// `K` and `KiB` are 1024; `kB` is 1000; each later letter is another power.
fn unit_multiplier(suffix: &str) -> Option<u128> {
	let letter = suffix.chars().next()?;
	let power = match letter {
		'k' | 'K' => 1,
		'M' => 2,
		'G' => 3,
		'T' => 4,
		'P' => 5,
		'E' => 6,
		'Z' => 7,
		'Y' => 8,
		'R' => 9,
		'Q' => 10,
		_ => return None,
	};
	let base: u128 = match &suffix[letter.len_utf8()..] {
		"" | "iB" => 1024,
		"B" => 1000,
		_ => return None,
	};
	Some(base.pow(power))
}

/// Reads a comma-separated list of `table` names into their bits.
fn symbols(
	host: &mut Host,
	text: &str,
	table: &[(&str, u32)],
	kind: &'static str,
) -> Result<u32, i32> {
	let mut bits = 0;
	for symbol in text.split(',') {
		match table.iter().find(|entry| entry.0 == symbol) {
			Some(entry) => bits |= entry.1,
			None => return fail(host, DdFault::Symbol { kind, quoted: quoted(symbol) }),
		}
	}
	Ok(bits)
}

fn status_level(host: &mut Host, text: &str) -> Result<Status, i32> {
	match text {
		"none" => Ok(Status::None),
		"noxfer" => Ok(Status::NoXfer),
		"default" | "progress" => Ok(Status::Default),
		_ => fail(host, DdFault::Status { quoted: quoted(text) }),
	}
}

/// The byte table `conv=` applies, the replacement for a newline and a space
/// under that table, and whether any translation is needed at all.
fn translation(conv: u32) -> ([u8; 256], bool, u8, u8) {
	let mut trans: [u8; 256] = std::array::from_fn(|index| index as u8);
	let mut translate = false;
	let mut newline = b'\n';
	let mut space = b' ';
	if conv & C_ASCII != 0 {
		remap(&mut trans, &tables::EBCDIC_TO_ASCII);
		translate = true;
	}
	if conv & C_UCASE != 0 {
		trans
			.iter_mut()
			.for_each(|byte| *byte = byte.to_ascii_uppercase());
		translate = true;
	} else if conv & C_LCASE != 0 {
		trans
			.iter_mut()
			.for_each(|byte| *byte = byte.to_ascii_lowercase());
		translate = true;
	}
	let target = if conv & C_EBCDIC != 0 {
		Some(&tables::ASCII_TO_EBCDIC)
	} else if conv & C_IBM != 0 {
		Some(&tables::ASCII_TO_IBM)
	} else {
		None
	};
	if let Some(table) = target {
		remap(&mut trans, table);
		translate = true;
		newline = table[usize::from(b'\n')];
		space = table[usize::from(b' ')];
	}
	(trans, translate, newline, space)
}

fn remap(trans: &mut [u8; 256], table: &[u8; 256]) {
	for byte in trans.iter_mut() {
		*byte = table[usize::from(*byte)];
	}
}

/// Clamps a byte offset to the range `lseek` takes.
fn to_i64(value: u64) -> i64 {
	i64::try_from(value).unwrap_or(i64::MAX)
}

fn transfer_size(bytes: u64) -> String {
	if bytes < 1000 {
		return format!("{bytes} bytes");
	}
	format!(
		"{bytes} bytes ({}, {})",
		scaled(bytes as f64, 1000.0, SI_UNITS),
		scaled(bytes as f64, 1024.0, IEC_UNITS)
	)
}

/// `value` in the largest unit of `units` that keeps it below `base`.
fn scaled(value: f64, base: f64, units: &[&str]) -> String {
	let mut value = value;
	let mut index = 0;
	while value >= base && index + 1 < units.len() {
		value /= base;
		index += 1;
	}
	if index == 0 {
		format!("{value:.0} {}", units[0])
	} else {
		format!("{value:.1} {}", units[index])
	}
}

/// Formats a name for a diagnostic, quoted the way GNU quotes it.
fn quoted(path: impl AsRef<Path>) -> String {
	path.as_ref().quote().to_string()
}

/// Formats an I/O error without its platform-specific numeric errno suffix.
fn strip_errno(error: &io::Error) -> String {
	let mut message = error.to_string();
	if let Some(position) = message.find(" (os error ") {
		message.truncate(position);
	}
	message
}

/// The copy: its open files, its conversion state and its statistics.
struct Copier<'h> {
	host:       &'h mut Host,
	s:          Settings,
	input:      Option<File>,
	output:     Option<File>,
	trans:      [u8; 256],
	translate:  bool,
	newline:    u8,
	space:      u8,
	/// The byte `conv=swab` holds back from an odd-length block.
	swab_carry: Option<u8>,
	/// The column in the current `conv=block` record, and whether the record's
	/// tail is being dropped after it reached `cbs`.
	col:        usize,
	truncating: bool,
	/// The bytes of the current `conv=unblock` record.
	unblock:    Vec<u8>,
	/// Output gathered into `obs` blocks when `bs=` is absent.
	gathered:   Vec<u8>,
	/// A read error was skipped under `conv=sync`: the empty block that
	/// `read_block` returned is a block to pad, not the end of the input.
	sync_skip:  bool,
	r_full:     u64,
	r_partial:  u64,
	w_full:     u64,
	w_partial:  u64,
	r_truncate: u64,
	w_bytes:    u64,
	/// The last write was a sparse seek over zeros, not a write.
	final_seek: bool,
	start:      Instant,
}

impl<'h> Copier<'h> {
	fn new(host: &'h mut Host, s: Settings) -> Self {
		let (trans, translate, newline, space) = translation(s.conv);
		Self {
			host,
			s,
			input: None,
			output: None,
			trans,
			translate,
			newline,
			space,
			swab_carry: None,
			col: 0,
			truncating: false,
			unblock: Vec::new(),
			gathered: Vec::new(),
			sync_skip: false,
			r_full: 0,
			r_partial: 0,
			w_full: 0,
			w_partial: 0,
			r_truncate: 0,
			w_bytes: 0,
			final_seek: false,
			start: Instant::now(),
		}
	}

	fn main(mut self) -> i32 {
		if let Err(code) = self.open_files() {
			return code;
		}
		self.start = Instant::now();
		let mut code = match self.copy() {
			Ok(()) => 0,
			Err(code) => code,
		};
		if code == 0
			&& let Err(sync_code) = self.sync_output()
		{
			code = sync_code;
		}
		self.print_stats();
		code
	}

	/// Opens `if=` and then `of=`, in GNU's order. A refused or failed open
	/// stops the run before anything is copied.
	fn open_files(&mut self) -> Result<(), i32> {
		if let Some(name) = self.s.input.clone() {
			let file = match self.host.open_read_nonblocking(&name) {
				Ok(file) => file,
				Err(source) => {
					let shown = quoted(&name);
					return Err(self.fail(DdFault::Open { quoted: shown, source }));
				},
			};
			let file_type = match file.metadata() {
				Ok(meta) => meta.file_type(),
				Err(source) => {
					let shown = quoted(&name);
					return Err(self.fail(DdFault::Read { quoted: shown, source }));
				},
			};
			if file_type.is_fifo() || file_type.is_socket() {
				return Err(self.fail(DdFault::Special { quoted: quoted(&name) }));
			}
			self.input = Some(file);
		}

		let Some(name) = self.s.output.clone() else {
			return Ok(());
		};
		let resolved = self.host.resolve(&name);
		let kind = std::fs::metadata(&resolved)
			.ok()
			.map(|meta| meta.file_type());
		if kind.is_some_and(|kind| kind.is_char_device() || kind.is_block_device())
			&& resolved.as_path() != Path::new(DEV_NULL)
		{
			return Err(self.fail(DdFault::Device { quoted: quoted(&name) }));
		}
		if kind.is_some_and(|kind| kind.is_fifo() || kind.is_socket()) {
			// A write-open of a FIFO with no reader blocks in open(2), where
			// cancellation cannot reach it, so the name is refused first.
			return Err(self.fail(DdFault::SpecialOutput { quoted: quoted(&name) }));
		}
		if self.s.conv & C_NOCREAT != 0 && kind.is_none() {
			let shown = quoted(&name);
			let source = io::Error::from_raw_os_error(libc::ENOENT);
			return Err(self.fail(DdFault::Open { quoted: shown, source }));
		}
		let seek_total = bytes_of(self.s.seek, self.s.obs);
		// seek= and notrunc keep the output bytes before the seek position, so they
		// open write-only and never truncate. oflag=append keeps the old bytes on its
		// own, so it is cut below unless notrunc is given, as GNU dd 9.12 does. The
		// copy never reads the output, so it asks for no read access.
		let access = if self.s.conv & C_EXCL != 0 {
			PathAccess::CreateNew
		} else if self.s.oflags & F_APPEND != 0 {
			PathAccess::Append
		} else if seek_total > 0 || self.s.conv & C_NOTRUNC != 0 {
			PathAccess::Write
		} else {
			PathAccess::Truncate
		};
		// The name can be a FIFO by now. What the policy refuses, a write through
		// a link, still goes to it; nothing waits on a new file.
		let direct = self.host.path_policy().is_some()
			&& access != PathAccess::CreateNew
			&& follow_links(&resolved).is_ok_and(|physical| physical == resolved);
		let opened = if direct {
			self.host.open_output_nonblocking(&name, access)
		} else {
			self.host.open_write(&name, access)
		};
		let file = match opened {
			Ok(file) => file,
			Err(source) => {
				let shown = quoted(&name);
				return Err(self.fail(DdFault::Open { quoted: shown, source }));
			},
		};
		if self.s.conv & C_NOTRUNC == 0 && (seek_total > 0 || self.s.oflags & F_APPEND != 0) {
			// Only a file has a length to set; a device fails here silently.
			if let Err(source) = file.set_len(seek_total) {
				let is_file = file
					.metadata()
					.is_ok_and(|meta| meta.is_file() || meta.is_dir());
				if is_file {
					let shown = quoted(&name);
					let size = seek_total;
					return Err(self.fail(DdFault::Truncate { quoted: shown, size, source }));
				}
			}
		}
		self.output = Some(file);
		Ok(())
	}

	/// The copy loop: skip, seek, read blocks until EOF or `count=`, convert
	/// and write each one, then flush what is gathered.
	fn copy(&mut self) -> Result<(), i32> {
		let ibs = self.s.ibs;
		let skip = bytes_of(self.s.skip, ibs);
		if skip > 0 {
			self.skip_input(skip)?;
		}
		let seek = bytes_of(self.s.seek, self.s.obs);
		if seek > 0
			&& let Err(source) = self.seek_output(SeekFrom::Current(to_i64(seek)))
		{
			let shown = self.output_name();
			return Err(self.fail(DdFault::Seek { quoted: shown, source }));
		}
		let mut records_left = match self.s.count {
			Some(Amount { value, bytes: false }) => Some(value),
			_ => None,
		};
		let mut bytes_left = match self.s.count {
			Some(Amount { value, bytes: true }) => Some(value),
			_ => None,
		};
		loop {
			if self.host.is_cancelled() {
				return Err(CANCELLED);
			}
			if records_left == Some(0) || bytes_left == Some(0) {
				break;
			}
			let mut want = ibs;
			if let Some(left) = bytes_left {
				want = want.min(usize::try_from(left).unwrap_or(usize::MAX));
			}
			let Some(mut data) = self.read_block(want)? else {
				continue;
			};
			let padded = std::mem::take(&mut self.sync_skip);
			if data.is_empty() && !padded {
				if self.host.is_cancelled() {
					return Err(CANCELLED);
				}
				break;
			}
			if data.len() == ibs {
				self.r_full += 1;
			} else {
				self.r_partial += 1;
			}
			if let Some(left) = records_left.as_mut() {
				*left -= 1;
			}
			if let Some(left) = bytes_left.as_mut() {
				// A padded failed block holds no bytes, but the input stepped over
				// `want` of them, and GNU counts it as a record.
				let spent = if padded { want } else { data.len() };
				*left = left.saturating_sub(spent as u64);
			}
			self.process(&mut data)?;
		}
		self.finish_records()?;
		if self.final_seek {
			self.extend_sparse_tail()?;
		}
		Ok(())
	}

	/// Reads one input block of up to `want` bytes. `Ok(None)` means a read
	/// error was reported under `conv=noerror` and its block was skipped; under
	/// `conv=sync` an empty block comes back with `sync_skip` set, for `process`
	/// to pad.
	/// As in GNU `dd.c`, a skipped block alone leaves the exit status at 0;
	/// the copy fails only when the input cannot be advanced past it.
	/// `Host::error` also records status 1 on the host, and `Copier::main`
	/// does not read it back (`cat` and `rm` do), so that is what keeps the
	/// exit at 0 here.
	fn read_block(&mut self, want: usize) -> Result<Option<Vec<u8>>, i32> {
		let fullblock = self.s.iflags & F_FULLBLOCK != 0;
		let mut buf = match zeroed(want) {
			Ok(buf) => buf,
			Err(fault) => return Err(self.fail(fault)),
		};
		let mut total = 0;
		while total < want {
			match self.read_once(&mut buf[total..]) {
				Ok(0) => break,
				Ok(n) => {
					total += n;
					if !fullblock {
						break;
					}
				},
				Err(error) if error.kind() == io::ErrorKind::Interrupted => {
					if self.host.is_cancelled() {
						return Err(CANCELLED);
					}
				},
				Err(source) => {
					let shown = self.input_name();
					let fault = DdFault::Read { quoted: shown, source };
					if self.s.conv & C_NOERROR == 0 {
						return Err(self.fail(fault));
					}
					self.host.error(fault, 1);
					if total > 0 {
						break;
					}
					return match self.seek_input(SeekFrom::Current(to_i64(want as u64))) {
						// GNU dd.c: with conv=sync the missing input becomes a block
						// of padding and the copy goes on; without it the block is
						// skipped.
						Ok(_) if self.s.conv & C_SYNC != 0 => {
							self.sync_skip = true;
							Ok(Some(Vec::new()))
						},
						Ok(_) => Ok(None),
						Err(_) => Err(1),
					};
				},
			}
		}
		buf.truncate(total);
		Ok(Some(buf))
	}

	/// One read from the input, waiting out a read that would block so a
	/// cancellation is seen. Cancellation while waiting reads as `Interrupted`.
	fn read_once(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		match self.input.as_mut() {
			Some(file) => loop {
				match file.read(buf) {
					Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
						if self.host.is_cancelled() {
							return Err(io::Error::from(io::ErrorKind::Interrupted));
						}
						openfile::poll_readable(file.as_fd(), POLL_MS)?;
					},
					result => return result,
				}
			},
			None => self.host.stdin.read(buf),
		}
	}

	/// Skips `total` input bytes: seeks when the input can, otherwise reads and
	/// drops them.
	fn skip_input(&mut self, total: u64) -> Result<(), i32> {
		if self.seek_input(SeekFrom::Current(to_i64(total))).is_ok() {
			return Ok(());
		}
		let mut buf = match zeroed(self.s.ibs) {
			Ok(buf) => buf,
			Err(fault) => return Err(self.fail(fault)),
		};
		let mut left = total;
		while left > 0 {
			if self.host.is_cancelled() {
				return Err(CANCELLED);
			}
			let want = usize::try_from(left.min(self.s.ibs as u64)).unwrap_or(usize::MAX);
			match self.read_once(&mut buf[..want]) {
				Ok(0) => break,
				Ok(n) => left -= n as u64,
				Err(error) if error.kind() == io::ErrorKind::Interrupted => {
					if self.host.is_cancelled() {
						return Err(CANCELLED);
					}
				},
				Err(source) => {
					let shown = self.input_name();
					return Err(self.fail(DdFault::Read { quoted: shown, source }));
				},
			}
		}
		Ok(())
	}

	/// Pads a short block under `conv=sync`, then converts it and writes it.
	fn process(&mut self, data: &mut Vec<u8>) -> Result<(), i32> {
		if self.s.conv & C_SYNC != 0 && data.len() < self.s.ibs {
			let pad = if self.s.conv & (C_BLOCK | C_UNBLOCK) != 0 {
				b' '
			} else {
				0
			};
			if data.try_reserve_exact(self.s.ibs - data.len()).is_err() {
				return Err(self.fail(DdFault::Alloc { bytes: self.s.ibs as u64 }));
			}
			data.resize(self.s.ibs, pad);
		}
		if self.s.conv & C_SWAB != 0 {
			if let Some(carry) = self.swab_carry.take() {
				data.insert(0, carry);
			}
			if data.len() % 2 == 1 {
				self.swab_carry = data.pop();
			}
			for pair in data.chunks_exact_mut(2) {
				pair.swap(0, 1);
			}
		}
		self.convert_and_emit(data)
	}

	fn convert_and_emit(&mut self, data: &mut [u8]) -> Result<(), i32> {
		if self.translate {
			for byte in data.iter_mut() {
				*byte = self.trans[usize::from(*byte)];
			}
		}
		if self.s.conv & (C_BLOCK | C_UNBLOCK) != 0 {
			let mut out = Vec::with_capacity(data.len());
			if self.s.conv & C_BLOCK != 0 {
				self.block(data, &mut out)?;
			} else {
				self.unblock(data, &mut out);
			}
			self.emit(&out)
		} else {
			self.emit(data)
		}
	}

	/// conv=block: each newline pads its record to cbs with spaces, and a record
	/// longer than cbs is cut, counting each cut once. Whole obs pieces are
	/// written as the padded output grows, so the buffer holds at most one block
	/// and one record, and each newline observes cancellation.
	fn block(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), i32> {
		let cbs = self.s.cbs;
		let obs = self.s.obs;
		for &byte in data {
			if byte == self.newline {
				if self.host.is_cancelled() {
					return Err(CANCELLED);
				}
				let pad = cbs.saturating_sub(self.col);
				out.resize(out.len() + pad, self.space);
				self.col = 0;
				self.truncating = false;
				self.flush_pieces(out, obs)?;
			} else if self.col < cbs {
				out.push(byte);
				self.col += 1;
			} else if !self.truncating {
				self.truncating = true;
				self.r_truncate += 1;
			}
		}
		Ok(())
	}

	/// Writes each whole size-byte piece of out and keeps the remainder.
	fn flush_pieces(&mut self, out: &mut Vec<u8>, size: usize) -> Result<(), i32> {
		let whole = out.len() / size * size;
		for piece in out[..whole].chunks(size) {
			self.emit(piece)?;
		}
		out.drain(..whole);
		Ok(())
	}

	/// `conv=unblock`: each `cbs` record loses its trailing spaces and gains a
	/// newline.
	fn unblock(&mut self, data: &[u8], out: &mut Vec<u8>) {
		for &byte in data {
			self.unblock.push(byte);
			if self.unblock.len() == self.s.cbs {
				self.flush_unblock(out, true);
			}
		}
	}

	fn flush_unblock(&mut self, out: &mut Vec<u8>, newline: bool) {
		let keep = self
			.unblock
			.iter()
			.rposition(|&byte| byte != self.space)
			.map_or(0, |index| index + 1);
		out.extend_from_slice(&self.unblock[..keep]);
		self.unblock.clear();
		if newline {
			out.push(self.newline);
		}
	}

	/// Writes converted bytes: gathered into `obs` blocks when `bs=` is absent,
	/// or written as they come. A run of zeros under `conv=sparse` is seeked
	/// over.
	fn emit(&mut self, data: &[u8]) -> Result<(), i32> {
		if data.is_empty() {
			return Ok(());
		}
		if self.s.gather {
			self.gathered.extend_from_slice(data);
			let obs = self.s.obs;
			// Cut the output blocks from one buffer and drop the written
			// prefix once: splitting the remainder off per block copies it
			// every time, which is quadratic when `ibs` is far above `obs`.
			let mut buffer = std::mem::take(&mut self.gathered);
			let mut consumed = 0;
			let mut result = Ok(());
			for block in buffer.chunks_exact(obs) {
				// A cancelled copy stops before the next block is written.
				if self.host.is_cancelled() {
					result = Err(CANCELLED);
					break;
				}
				consumed += obs;
				if let Err(code) = self.write_block(block) {
					result = Err(code);
					break;
				}
			}
			buffer.drain(..consumed);
			self.gathered = buffer;
			result
		} else {
			self.write_block(data)
		}
	}

	fn flush_gathered(&mut self) -> Result<(), i32> {
		if self.gathered.is_empty() {
			return Ok(());
		}
		let block = std::mem::take(&mut self.gathered);
		self.write_block(&block)
	}

	/// Writes one output block. Under conv=sparse an all-zero block is seeked
	/// over: holes are decided per output block, not per input
	/// fragment.
	fn write_block(&mut self, data: &[u8]) -> Result<(), i32> {
		if self.s.conv & C_SPARSE != 0
			&& data.iter().all(|&byte| byte == 0)
			&& self
				.seek_output(SeekFrom::Current(to_i64(data.len() as u64)))
				.is_ok()
		{
			self.final_seek = true;
			self.count_write(data.len());
			return Ok(());
		}
		self.final_seek = false;
		self.write_out(data)?;
		self.count_write(data.len());
		Ok(())
	}

	fn count_write(&mut self, len: usize) {
		if len == self.s.obs {
			self.w_full += 1;
		} else {
			self.w_partial += 1;
		}
		self.w_bytes += len as u64;
	}

	fn write_out(&mut self, data: &[u8]) -> Result<(), i32> {
		let mut written = 0;
		while written < data.len() {
			let result = match self.output.as_mut() {
				Some(file) => file.write(&data[written..]),
				None => self.host.stdout.write(&data[written..]),
			};
			match result {
				Ok(0) => {
					let shown = self.output_name();
					let source = io::Error::from(io::ErrorKind::WriteZero);
					return Err(self.fail(DdFault::Write { quoted: shown, source }));
				},
				Ok(n) => written += n,
				Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
				Err(source) => {
					let shown = self.output_name();
					return Err(self.fail(DdFault::Write { quoted: shown, source }));
				},
			}
		}
		Ok(())
	}

	/// The end of the input: a held swab byte, the last record of `block` or
	/// `unblock`, and the gathered output.
	fn finish_records(&mut self) -> Result<(), i32> {
		if let Some(carry) = self.swab_carry.take() {
			let mut data = [carry];
			self.convert_and_emit(&mut data)?;
		}
		if self.s.conv & C_BLOCK != 0 && self.col > 0 {
			let mut tail = Vec::new();
			while self.col < self.s.cbs {
				tail.push(self.space);
				self.col += 1;
			}
			self.col = 0;
			self.emit(&tail)?;
		}
		if self.s.conv & C_UNBLOCK != 0 && !self.unblock.is_empty() {
			let mut out = Vec::new();
			self.flush_unblock(&mut out, false);
			self.emit(&out)?;
		}
		self.flush_gathered()
	}

	/// A run of zeros ended with a seek: the output is extended to where the
	/// copy stopped, so a trailing hole keeps its length.
	fn extend_sparse_tail(&mut self) -> Result<(), i32> {
		let Ok(position) = self.seek_output(SeekFrom::Current(0)) else {
			return Ok(());
		};
		let stat = match self.output.as_ref() {
			Some(file) => openfile::stat_fd(file.as_fd()),
			None => openfile::stat_stream(&self.host.stdout),
		};
		let Ok(stat) = stat else {
			return Ok(());
		};
		if stat.regular && stat.size < position {
			let result = match self.output.as_ref() {
				Some(file) => file.set_len(position),
				None => openfile::truncate_stream(&self.host.stdout, position),
			};
			if let Err(source) = result {
				let shown = self.output_name();
				return Err(self.fail(DdFault::Truncate { quoted: shown, size: position, source }));
			}
		}
		Ok(())
	}

	/// `fsync` or `fdatasync` at the end, for `conv=fsync`, `conv=fdatasync`
	/// and `oflag=sync`/`dsync`. A descriptor that cannot sync is not an error.
	fn sync_output(&mut self) -> Result<(), i32> {
		let wanted = self.s.conv & (C_FSYNC | C_FDATASYNC) != 0 || self.s.oflags & F_SYNC != 0;
		if !wanted {
			return Ok(());
		}
		let data_only = self.s.conv & C_FSYNC == 0 && self.s.conv & C_FDATASYNC != 0;
		let result = match self.output.as_ref() {
			Some(file) => {
				if data_only {
					file.sync_data()
				} else {
					file.sync_all()
				}
			},
			None => openfile::sync_stream(&self.host.stdout, data_only),
		};
		match result {
			Ok(()) => Ok(()),
			Err(source) if matches!(source.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) => {
				Ok(())
			},
			Err(source) => {
				let what = if data_only { "fdatasync" } else { "fsync" };
				let shown = self.output_name();
				Err(self.fail(DdFault::Sync { what, quoted: shown, source }))
			},
		}
	}

	fn seek_input(&mut self, pos: SeekFrom) -> io::Result<u64> {
		match self.input.as_mut() {
			Some(file) => file.seek(pos),
			None => openfile::seek_stream(self.host.stdin.file(), pos),
		}
	}

	fn seek_output(&mut self, pos: SeekFrom) -> io::Result<u64> {
		match self.output.as_mut() {
			Some(file) => file.seek(pos),
			None => openfile::seek_stream(&self.host.stdout, pos),
		}
	}

	/// The record counts and the transfer line, printed on stderr as GNU prints
	/// them.
	fn print_stats(&mut self) {
		if self.s.status == Status::None {
			return;
		}
		let _ = write!(
			self.host.stderr,
			"{}+{} records in\n{}+{} records out\n",
			self.r_full, self.r_partial, self.w_full, self.w_partial
		);
		if self.r_truncate > 0 {
			let plural = if self.r_truncate == 1 { "" } else { "s" };
			let _ = writeln!(self.host.stderr, "{} truncated record{plural}", self.r_truncate);
		}
		if self.s.status == Status::NoXfer {
			return;
		}
		let elapsed = self.start.elapsed().as_secs_f64();
		let rate = if elapsed > 0.0 {
			format!("{}/s", scaled(self.w_bytes as f64 / elapsed, 1000.0, SI_UNITS))
		} else {
			"Infinity B/s".to_owned()
		};
		let _ = writeln!(
			self.host.stderr,
			"{} copied, {elapsed:.6} s, {rate}",
			transfer_size(self.w_bytes)
		);
		let _ = self.host.stderr.flush();
	}

	fn input_name(&self) -> String {
		match &self.s.input {
			Some(name) => quoted(name),
			None => quoted("standard input"),
		}
	}

	fn output_name(&self) -> String {
		match &self.s.output {
			Some(name) => quoted(name),
			None => quoted("standard output"),
		}
	}

	/// Reports `fault` and returns the exit status it sets.
	fn fail(&mut self, fault: DdFault) -> i32 {
		self.host.error(fault, 1);
		1
	}
}
