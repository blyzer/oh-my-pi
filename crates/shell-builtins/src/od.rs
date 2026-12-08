//! `od` builtin: dump files in octal and other formats (ADR 0054 slice 7).
//!
//! Ported from the pi-builtins `od`, itself a port of uutils coreutils 0.8.0
//! (MIT, Copyright (c) uutils developers). The clap model, legacy format flags,
//! traditional `[+]OFFSET` operands, and `-j`/`-N` size parsing follow uutils.
//! Type decoding, column padding, input skipping, and float rendering are
//! implemented to match GNU `od` byte for byte, which uutils does not
//! reproduce.
//!
//! Input is opened with [`Host::open_read`], so the read policy applies. `-j`
//! seeks a regular file it opened and reads and discards everything else,
//! standard input included. No operand sizes an allocation: `-j`, `-N` and
//! `-S` are counters; `-w` is capped at [`MAX_BYTES_PER_BLOCK`]; format widths
//! come from the type letter and a size of 1, 2, 4 or 8; output is written out
//! whenever the pending text reaches [`FLUSH_BYTES`]; and a `-S` string
//! waiting for its NUL is held up to [`MAX_STRING_BYTES`] bytes. Past either
//! cap `od` fails with a diagnostic where GNU allocates without limit.

use std::{
	ffi::OsString,
	fs::File,
	io::{self, Read, Seek, Write},
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser, parser::ValueSource};
use omp_shell::{ShellExtensions, builtins::Registration};
use thiserror::Error;

use crate::{
	host::{Host, Utility, format_usage, matches_parser, util},
	support::{
		clap_ext::ShortcutValueParser,
		parse::{ParseSizeError, Parser},
		quote::Quotable,
	},
};

mod options {
	pub const HELP: &str = "help";
	pub const ADDRESS_RADIX: &str = "address-radix";
	pub const SKIP_BYTES: &str = "skip-bytes";
	pub const READ_BYTES: &str = "read-bytes";
	pub const ENDIAN: &str = "endian";
	pub const STRINGS: &str = "strings";
	pub const FORMAT: &str = "format";
	pub const OUTPUT_DUPLICATES: &str = "output-duplicates";
	pub const TRADITIONAL: &str = "traditional";
	pub const WIDTH: &str = "width";
	pub const FILENAME: &str = "FILENAME";
}

/// Legacy single-letter format options: clap id, the `-t` spec it stands for,
/// and its help line (`None` for GNU's obsolescent, undocumented aliases).
const LEGACY_FORMATS: [(&str, &str, Option<&str>); 20] = [
	("a", "a", Some("same as -t a,  select named characters, ignoring high-order bit")),
	("B", "o2", None),
	("b", "o1", Some("same as -t o1, select octal bytes")),
	("c", "c", Some("same as -t c,  select printable characters or backslash escapes")),
	("D", "u4", None),
	("d", "u2", Some("same as -t u2, select unsigned decimal 2-byte units")),
	("e", "fD", None),
	("F", "fD", None),
	("f", "fF", Some("same as -t fF, select floats")),
	("H", "x4", None),
	("h", "x2", None),
	("I", "dL", None),
	("i", "dI", Some("same as -t dI, select decimal ints")),
	("L", "dL", None),
	("l", "dL", Some("same as -t dL, select decimal longs")),
	("O", "o4", None),
	("o", "o2", Some("same as -t o2, select octal 2-byte units")),
	("s", "d2", Some("same as -t d2, select decimal 2-byte units")),
	("X", "x4", None),
	("x", "x2", Some("same as -t x2, select hexadecimal 2-byte units")),
];

/// Options whose presence selects the modern operand syntax (GNU `modern`).
const MODERN_OPTIONS: [&str; 7] = [
	options::ADDRESS_RADIX,
	options::SKIP_BYTES,
	options::READ_BYTES,
	options::STRINGS,
	options::FORMAT,
	options::OUTPUT_DUPLICATES,
	options::WIDTH,
];

/// Size suffixes GNU `od` accepts for BYTES (`xstrtol` with `bEGKkMmPQRTYZ0`).
const BYTE_SUFFIXES: &[&str] = &[
	"b", "K", "KB", "KD", "KiB", "k", "kB", "kD", "kiB", "M", "MB", "MD", "MiB", "m", "mB", "mD",
	"miB", "G", "GB", "GD", "GiB", "T", "TB", "TD", "TiB", "P", "PB", "PD", "PiB", "E", "EB", "ED",
	"EiB", "Z", "ZB", "ZD", "ZiB", "Y", "YB", "YD", "YiB", "R", "RB", "RD", "RiB", "Q", "QB", "QD",
	"QiB",
];

const AFTER_HELP: &str = "\
If first and second call formats both apply, the second format is assumed
if the last operand begins with + or (if there are 2 operands) a digit.
An OFFSET operand means -j OFFSET.  LABEL is the pseudo-address
at first byte printed, incremented when dump is progressing.
For OFFSET and LABEL, a 0x or 0X prefix indicates hexadecimal;
suffixes may be . for octal and b for multiply by 512.

TYPE is made up of one or more of these specifications:
  a          named character, ignoring high-order bit
  c          printable character or backslash escape
  d[SIZE]    signed decimal, SIZE bytes per integer
  f[SIZE]    floating point, SIZE bytes per float
  o[SIZE]    octal, SIZE bytes per integer
  u[SIZE]    unsigned decimal, SIZE bytes per integer
  x[SIZE]    hexadecimal, SIZE bytes per integer

SIZE is a number.  For TYPE in [doux], SIZE may also be C for
sizeof(char), S for sizeof(short), I for sizeof(int) or L for
sizeof(long).  If TYPE is f, SIZE may also be B for Brain 16 bit,
H for Half precision float, F for sizeof(float), D for sizeof(double),
or L for sizeof(long double).

Adding a z suffix to any type displays printable characters at the end of
each output line.

BYTES is hex with 0x or 0X prefix, and may have a multiplier suffix:
  b    512
  KB   1000
  K    1024
  MB   1000*1000
  M    1024*1024
and so on for G, T, P, E, Z, Y, R, Q.
Binary prefixes can be used, too: KiB=K, MiB=M, and so on.";

const DEFAULT_BYTES_PER_BLOCK: i64 = 16;

/// The widest output line `-w` accepts, in input bytes. GNU accepts any width
/// that fits memory; here a line is bounded so no operand sizes a buffer.
const MAX_BYTES_PER_BLOCK: i64 = 1 << 16;

/// Pending output is written out once it reaches this many bytes.
const FLUSH_BYTES: usize = 1 << 16;

/// The longest `-S` string held while it waits for its terminating NUL.
const MAX_STRING_BYTES: usize = 1 << 20;

/// The exit status of a dump that cancellation stopped (a shell's `SIGINT`).
const CANCELLED: i32 = 130;

/// The exit status of a dump whose reader went away (a shell's `SIGPIPE`).
const SIGPIPE_EXIT: i32 = 141;

/// GNU's `ERANGE` text. It is fixed here, as in `nl`, because the platform's
/// own text differs (macOS says "Result too large").
const ERANGE: &str = "Numerical result out of range";

/// Strips the " (os error N)" tail from an I/O error's text.
fn strip_errno(error: &io::Error) -> String {
	let mut message = error.to_string();
	if let Some(position) = message.find(" (os error ") {
		message.truncate(position);
	}
	message
}

/// A diagnostic `od` reports as `od: <message>`.
#[derive(Debug, Error)]
enum OdFault {
	/// A BYTES argument of `-j`, `-N` or `-S` that does not fit.
	#[error("{option} argument {} too large", .value.quote())]
	TooLarge { option: &'static str, value: String },
	/// A BYTES argument with a suffix GNU does not accept.
	#[error("invalid suffix in {option} argument {}", .value.quote())]
	InvalidSuffix { option: &'static str, value: String },
	/// A BYTES argument that is not a number.
	#[error("invalid {option} argument {}", .value.quote())]
	InvalidArgument { option: &'static str, value: String },
	/// A `-w` width past [`MAX_BYTES_PER_BLOCK`].
	#[error("-w argument {} too large; at most {} bytes per line", .value.quote(), MAX_BYTES_PER_BLOCK)]
	WidthCap { value: String },
	/// An `-A` radix that is not one of `doxn`.
	#[error("invalid output address radix '{radix}'; it must be one character from [doxn]")]
	Radix { radix: char },
	/// A `-t` argument that is not a type string.
	#[error("invalid type string {}", .spec.quote())]
	TypeString { spec: String },
	/// A `-t` integer size no C type of this system has.
	#[error(
		"invalid type string {};\nthis system doesn't provide a {size}-byte integral type",
		.spec.quote()
	)]
	IntegralSize { spec: String, size: i64 },
	/// A `-t` float size no C type of this system has.
	#[error(
		"invalid type string {};\nthis system doesn't provide a {size}-byte floating point type",
		.spec.quote()
	)]
	FloatSize { spec: String, size: i64 },
	/// A `-t` argument with a character that names no type.
	#[error("invalid character '{ch}' in type string {}", .spec.quote())]
	TypeChar { ch: char, spec: String },
	/// `-S` together with a `-t` type.
	#[error("no type may be specified when dumping strings")]
	StringsWithTypes,
	/// Another operand after the file in `--traditional` mode.
	#[error(
		"extra operand {}\nod: compatibility mode supports at most one file\nTry 'od --help' for more \
		 information.",
		.operand.quote()
	)]
	ExtraOperand { operand: OsString },
	/// A traditional offset operand that overflows.
	#[error("{}: {ERANGE}", .operand.maybe_quote())]
	OffsetRange { operand: OsString },
	/// `-j` plus `-N` overflows.
	#[error("skip-bytes + read-bytes is too large")]
	SkipPlusRead,
	/// `-j` is past the end of the combined input.
	#[error("cannot skip past end of combined input")]
	SkipPastEnd,
	/// The pseudo-address of a traditional label overflows.
	#[error("pseudo address too large for input")]
	PseudoOverflow,
	/// A `-S` string longer than [`MAX_STRING_BYTES`] waiting for its NUL.
	#[error("string longer than {limit} bytes while looking for its terminator")]
	StringTooLong { limit: usize },
	/// An input that could not be opened or read.
	#[error("{name}: {}", strip_errno(.source))]
	Io { name: String, source: io::Error },
	/// Standard output could not be written.
	#[error("write error: {}", strip_errno(.source))]
	Write { source: io::Error },
}

/// Reports `fault` as `od: <fault>` and returns the exit status 1.
fn report(host: &mut Host, fault: OdFault) -> i32 {
	host.error(fault, 1);
	1
}

fn app() -> Command {
	let mut app = Command::new(Od::NAME)
		.version("0.8.0")
		.about(
			"Write an unambiguous representation, octal bytes by default, of FILE to standard \
			 output.  With more than one FILE argument, concatenate them in the listed order to form \
			 the input.\n\nWith no FILE, or when FILE is -, read standard input.",
		)
		.override_usage(format_usage(
			"od [OPTION]... [FILE]...\nod [-abcdfilosx]... [FILE] [[+]OFFSET[.][b]]\nod \
			 --traditional [OPTION]... [FILE] [[+]OFFSET[.][b] [+][LABEL][.][b]]",
		))
		.after_help(AFTER_HELP)
		.infer_long_args(true)
		.args_override_self(true)
		// `-h` is a legacy format flag.
		.disable_help_flag(true)
		.arg(
			Arg::new(options::HELP)
				.long(options::HELP)
				.help("display this help and exit")
				.action(ArgAction::Help),
		)
		.arg(
			Arg::new(options::ADDRESS_RADIX)
				.short('A')
				.long(options::ADDRESS_RADIX)
				.allow_hyphen_values(true)
				.value_name("RADIX")
				.help(
					"output format for file offsets; RADIX is one of [doxn], for Decimal, Octal, Hex \
					 or None",
				),
		)
		.arg(
			Arg::new(options::ENDIAN)
				.long(options::ENDIAN)
				.value_name("big|little")
				.value_parser(ShortcutValueParser::new(["big", "little"]))
				.help("swap input bytes according the specified order"),
		)
		.arg(
			Arg::new(options::SKIP_BYTES)
				.short('j')
				.long(options::SKIP_BYTES)
				.allow_hyphen_values(true)
				.value_name("BYTES")
				.help("skip BYTES input bytes first"),
		)
		.arg(
			Arg::new(options::READ_BYTES)
				.short('N')
				.long(options::READ_BYTES)
				.allow_hyphen_values(true)
				.value_name("BYTES")
				.help("limit dump to BYTES input bytes"),
		)
		.arg(
			Arg::new(options::STRINGS)
				.short('S')
				.long(options::STRINGS)
				.value_name("BYTES")
				.num_args(0..=1)
				.default_missing_value("3")
				.help(
					"show only NUL terminated strings of at least BYTES (default 3) printable \
					 characters",
				),
		)
		.arg(
			Arg::new(options::FORMAT)
				.short('t')
				.long(options::FORMAT)
				.allow_hyphen_values(true)
				.value_name("TYPE")
				.action(ArgAction::Append)
				.help("select output format or formats"),
		)
		.arg(
			Arg::new(options::OUTPUT_DUPLICATES)
				.short('v')
				.long(options::OUTPUT_DUPLICATES)
				.action(ArgAction::SetTrue)
				.help("do not use * to mark line suppression"),
		)
		.arg(
			Arg::new(options::WIDTH)
				.short('w')
				.long(options::WIDTH)
				.value_name("BYTES")
				.num_args(0..=1)
				.default_missing_value("32")
				.help("output BYTES bytes per output line; 32 is implied when BYTES is not specified"),
		)
		.arg(
			Arg::new(options::TRADITIONAL)
				.long(options::TRADITIONAL)
				.action(ArgAction::SetTrue)
				.help("accept arguments in third form above"),
		)
		.arg(
			Arg::new(options::FILENAME)
				.hide(true)
				.action(ArgAction::Append)
				.value_parser(ValueParser::os_string())
				.value_hint(clap::ValueHint::FilePath),
		);
	// Each occurrence records its spec and argv index, so formats accumulate
	// in command-line order alongside `-t`.
	for (id, spec, help) in LEGACY_FORMATS {
		let short = id.chars().next().unwrap_or_default();
		let arg = Arg::new(id)
			.short(short)
			.action(ArgAction::Append)
			.num_args(0)
			.default_missing_value(spec);
		app = app.arg(match help {
			Some(help) => arg.help(help),
			None => arg.hide(true),
		});
	}
	app
}

/// Parsed `od` invocation.
pub(crate) struct Od {
	matches: ArgMatches,
}

matches_parser!(Od, app);

impl Utility for Od {
	const NAME: &'static str = "od";

	fn run(self, host: &mut Host) -> i32 {
		let mut out = host.stdout_writer();
		let code = match run_od(host, &mut out, &self.matches) {
			Ok(code) | Err(code) => code,
		};
		match out.flush() {
			Ok(()) => code,
			Err(err) if err.kind() == io::ErrorKind::BrokenPipe => SIGPIPE_EXIT,
			Err(err) => {
				host.error(OdFault::Write { source: err }, 1);
				1
			},
		}
	}
}

/// Creates the `od` builtin registration.
pub(crate) fn od_builtin<SE: ShellExtensions>() -> Registration<SE> {
	util::<Od, SE>()
}

// ── Numbers ────────────────────────────────────────────────────────────────

/// Parses a BYTES argument of `option` (`-j`, `-N`, `-S`): decimal, `0`
/// octal, or `0x` hex, with GNU's multiplier suffixes, at most `i64::MAX`.
fn parse_bytes(value: &str, option: &'static str) -> Result<i64, OdFault> {
	let hex;
	let text = match value.strip_prefix("0X") {
		Some(rest) => {
			hex = format!("0x{rest}");
			hex.as_str()
		},
		None => value,
	};
	let parsed = Parser::default().with_allow_list(BYTE_SUFFIXES).parse(text);
	let value = value.to_owned();
	match parsed {
		Ok(n) => i64::try_from(n).map_err(|_| OdFault::TooLarge { option, value }),
		Err(ParseSizeError::SizeTooBig(_)) => Err(OdFault::TooLarge { option, value }),
		// A leading digit always parses as a number in GNU, so what follows
		// it (`08`, `0x`) is a bad suffix.
		Err(ParseSizeError::InvalidSuffix(_)) => Err(OdFault::InvalidSuffix { option, value }),
		Err(_) if value.starts_with(|c: char| c.is_ascii_digit()) => {
			Err(OdFault::InvalidSuffix { option, value })
		},
		Err(_) => Err(OdFault::InvalidArgument { option, value }),
	}
}

/// Parses `-w`'s BYTES: GNU reads it as plain decimal without suffixes, a
/// grammar `parse_size` (octal on a leading `0`, suffixes) cannot express.
/// A width past [`MAX_BYTES_PER_BLOCK`] is refused.
fn parse_width(value: &str) -> Result<i64, OdFault> {
	let digits = value.bytes().take_while(u8::is_ascii_digit).count();
	if digits == 0 {
		return Err(OdFault::InvalidArgument { option: "-w", value: value.to_owned() });
	}
	if digits < value.len() {
		return Err(OdFault::InvalidSuffix { option: "-w", value: value.to_owned() });
	}
	match value.parse::<i64>() {
		Ok(0) => Err(OdFault::InvalidArgument { option: "-w", value: value.to_owned() }),
		Ok(n) if n > MAX_BYTES_PER_BLOCK => Err(OdFault::WidthCap { value: value.to_owned() }),
		Ok(n) => Ok(n),
		Err(_) => Err(OdFault::TooLarge { option: "-w", value: value.to_owned() }),
	}
}

/// Parses a traditional `[+]OFFSET[.][b]` operand (uutils
/// `parse_offset_operand`, with GNU's radix rules): octal by default, decimal
/// with a `.`, hex with `0x`; `b` multiplies by 512 and `B` by 1024.
/// `Ok(None)` when `arg` is not an offset; `Err` when it overflows.
fn parse_offset_operand(arg: &str) -> Result<Option<i64>, ()> {
	let s = arg.strip_prefix('+').unwrap_or(arg);
	if !s.starts_with(|c: char| c.is_ascii_digit()) {
		return Ok(None);
	}
	let decimal = s
		.find('.')
		.filter(|&dot| matches!(&s[dot + 1..], "" | "b" | "B"));
	let text = match decimal {
		Some(dot) => format!("{}{}", &s[..dot], &s[dot + 1..]),
		None => s.to_owned(),
	};
	let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
		Some(hex) if decimal.is_none() => (hex, 16),
		_ => (text.as_str(), if decimal.is_some() { 10 } else { 8 }),
	};
	let len = digits
		.find(|c: char| !c.is_digit(radix))
		.unwrap_or(digits.len());
	let multiplier: u64 = match &digits[len..] {
		"" => 1,
		"b" => 512,
		"B" => 1024,
		_ => return Ok(None),
	};
	if len == 0 {
		return Ok(None);
	}
	u64::from_str_radix(&digits[..len], radix)
		.ok()
		.and_then(|n| n.checked_mul(multiplier))
		.and_then(|n| i64::try_from(n).ok())
		.map(Some)
		.ok_or(())
}

// ── Format specs ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
	Signed,
	Unsigned,
	Octal,
	Hex,
	Half,
	Brain,
	Float,
	Double,
	Named,
	Char,
}

#[derive(Debug, Clone)]
struct Spec {
	kind:  Kind,
	size:  usize,
	width: i64,
	pad:   i64,
	z:     bool,
}

/// Decodes one `-t` argument (GNU `decode_format_string`), appending to
/// `specs`.
///
/// Kept from GNU rather than uutils `parse_type_string`: sizes follow this
/// platform's C types (`fL` is `double` here, 16-byte types are rejected) and
/// the diagnostics are GNU's. A width is the type letter's digits or one of
/// 1, 2, 4, 8 bytes, never an operand-sized value.
fn decode_format(arg: &str, specs: &mut Vec<Spec>) -> Result<(), OdFault> {
	let spec_text = || arg.to_owned();
	let mut s = arg.as_bytes();
	while let Some(&c) = s.split_off_first() {
		let (kind, size, width) = match c {
			b'd' | b'o' | b'u' | b'x' => {
				let size = match s.first() {
					Some(b'C') => 1,
					Some(b'S') => 2,
					Some(b'I') => 4,
					Some(b'L') => 8,
					_ => 0,
				};
				let size = if size != 0 {
					s = &s[1..];
					size
				} else {
					match leading_int(s) {
						None => return Err(OdFault::TypeString { spec: spec_text() }),
						Some((0, 0)) => 4,
						Some((n, len)) => {
							if !matches!(n, 1 | 2 | 4 | 8) {
								return Err(OdFault::IntegralSize { spec: spec_text(), size: n });
							}
							s = &s[len..];
							n as usize
						},
					}
				};
				let bits = 8 * size as i64;
				let (kind, width) = match c {
					b'd' => (Kind::Signed, bits_strlen(bits - 1) + 1),
					b'o' => (Kind::Octal, (bits + 2) / 3),
					b'u' => (Kind::Unsigned, bits_strlen(bits)),
					_ => (Kind::Hex, (bits + 3) / 4),
				};
				(kind, size, width)
			},
			b'f' => {
				let letter = match s.first() {
					Some(b'B') => Some((Kind::Brain, 2)),
					Some(b'H') => Some((Kind::Half, 2)),
					Some(b'F') => Some((Kind::Float, 4)),
					Some(b'D' | b'L') => Some((Kind::Double, 8)),
					_ => None,
				};
				let (kind, size) = match letter {
					Some(found) => {
						s = &s[1..];
						found
					},
					None => match leading_int(s) {
						None => return Err(OdFault::TypeString { spec: spec_text() }),
						Some((0, 0)) => (Kind::Double, 8),
						Some((n, len)) => {
							let kind = match n {
								2 => Kind::Half,
								4 => Kind::Float,
								8 => Kind::Double,
								_ => return Err(OdFault::FloatSize { spec: spec_text(), size: n }),
							};
							s = &s[len..];
							(kind, n as usize)
						},
					},
				};
				let width = match kind {
					Kind::Double => 24,
					_ => 15,
				};
				(kind, size, width)
			},
			b'a' => (Kind::Named, 1, 3),
			b'c' => (Kind::Char, 1, 3),
			_ => {
				// `c` was the first byte of what was left, and everything
				// consumed before it was ASCII, so it starts a character.
				let at = arg.len() - s.len() - 1;
				let ch = arg[at..]
					.chars()
					.next()
					.unwrap_or(char::REPLACEMENT_CHARACTER);
				return Err(OdFault::TypeChar { ch, spec: spec_text() });
			},
		};
		let z = s.first() == Some(&b'z');
		if z {
			s = &s[1..];
		}
		specs.push(Spec { kind, size, width, pad: 0, z });
	}
	Ok(())
}

/// GNU `simple_strtoi`: `Some((value, digits))`, `None` on `int` overflow.
fn leading_int(s: &[u8]) -> Option<(i64, usize)> {
	let mut sum: i64 = 0;
	let mut len = 0;
	for &c in s.iter().take_while(|c| c.is_ascii_digit()) {
		sum = sum * 10 + i64::from(c - b'0');
		if sum > i64::from(i32::MAX) {
			return None;
		}
		len += 1;
	}
	Some((sum, len))
}

/// `INT_BITS_STRLEN_BOUND`: decimal digits needed for `bits` bits.
const fn bits_strlen(bits: i64) -> i64 {
	(bits * 146 + 484) / 485
}

// ── Value rendering ────────────────────────────────────────────────────────

const fn is_print(c: u8) -> bool {
	matches!(c, 0x20..=0x7e)
}

const CHARNAME: [&str; 33] = [
	"nul", "soh", "stx", "etx", "eot", "enq", "ack", "bel", "bs", "ht", "nl", "vt", "ff", "cr",
	"so", "si", "dle", "dc1", "dc2", "dc3", "dc4", "nak", "syn", "etb", "can", "em", "sub", "esc",
	"fs", "gs", "rs", "us", "sp",
];

/// C `%.{prec}g` without `#`.
///
/// Not uucore's `num_format::Float` (`FloatVariant::Shortest`): it rounds
/// exact ties away from zero (`3.39453125` → `3.3945313` at 8 digits) where C
/// rounds them to even (`3.3945312`), which `-tfH`/`-tfB` hit constantly.
/// Rust's `{:.*e}` rounds the exact binary value half-to-even, like glibc.
fn format_g(x: f64, prec: usize) -> String {
	if x.is_nan() {
		// glibc spells a negative NaN `-nan`; other C libraries drop the sign.
		return if x.is_sign_negative() && cfg!(target_os = "linux") {
			"-nan".into()
		} else {
			"nan".into()
		};
	}
	if x.is_infinite() {
		return if x < 0.0 { "-inf".into() } else { "inf".into() };
	}
	if x == 0.0 {
		return if x.is_sign_negative() {
			"-0".into()
		} else {
			"0".into()
		};
	}
	let prec = prec.max(1);
	let sci = format!("{:.*e}", prec - 1, x);
	let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
	let exp: i64 = exp.parse().unwrap_or(0);
	let strip = |text: &str| -> String {
		if text.contains('.') {
			text.trim_end_matches('0').trim_end_matches('.').to_owned()
		} else {
			text.to_owned()
		}
	};
	if exp < -4 || exp >= prec as i64 {
		let sign = if exp < 0 { '-' } else { '+' };
		format!("{}e{sign}{:02}", strip(mantissa), exp.abs())
	} else {
		strip(&format!("{:.*}", (prec as i64 - 1 - exp) as usize, x))
	}
}

/// gnulib `ftoastr`/`dtoastr`: the shortest `%g` that reads back exactly.
/// uutils pads fixed precisions instead, so its float columns differ from GNU.
fn float_to_str(x: f64, single: bool) -> String {
	let (min, dig, bound) = if single {
		(f64::from(f32::MIN_POSITIVE), 6, 9)
	} else {
		(f64::MIN_POSITIVE, 15, 17)
	};
	let mut prec = if x.abs() < min { 1 } else { dig };
	loop {
		let text = format_g(x, prec);
		let exact = if single {
			text.parse::<f32>().is_ok_and(|back| f64::from(back) == x)
		} else {
			text.parse::<f64>().is_ok_and(|back| back == x)
		};
		if exact || prec >= bound {
			return text;
		}
		prec += 1;
	}
}

fn half_to_f32(bits: u16) -> f32 {
	let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
	let exp = i32::from((bits >> 10) & 0x1f);
	let mant = f32::from(bits & 0x3ff);
	match exp {
		0 => sign * mant * 2f32.powi(-24),
		31 if mant == 0.0 => sign * f32::INFINITY,
		31 => f32::from_bits(
			u32::from(bits & 0x8000) << 16 | 0x7fc0_0000 | (u32::from(bits & 0x3ff) << 13),
		),
		_ => sign * (1.0 + mant / 1024.0) * 2f32.powi(exp - 15),
	}
}

/// Renders one datum of `spec` starting at `bytes`.
fn render(spec: &Spec, bytes: &[u8], big_endian: bool, text: &mut String) {
	use std::fmt::Write as _;
	let raw = if big_endian {
		bytes.iter().fold(0u64, |acc, &b| acc << 8 | u64::from(b))
	} else {
		bytes
			.iter()
			.rev()
			.fold(0u64, |acc, &b| acc << 8 | u64::from(b))
	};
	let width = spec.width as usize;
	text.clear();
	let _ = match spec.kind {
		Kind::Signed => {
			let shift = 64 - 8 * spec.size;
			write!(text, "{}", ((raw << shift) as i64) >> shift)
		},
		Kind::Unsigned => write!(text, "{raw}"),
		Kind::Octal => write!(text, "{raw:0width$o}"),
		Kind::Hex => write!(text, "{raw:0width$x}"),
		Kind::Half => write!(text, "{}", float_to_str(f64::from(half_to_f32(raw as u16)), true)),
		Kind::Brain => {
			write!(text, "{}", float_to_str(f64::from(f32::from_bits((raw as u32) << 16)), true))
		},
		Kind::Float => write!(text, "{}", float_to_str(f64::from(f32::from_bits(raw as u32)), true)),
		Kind::Double => write!(text, "{}", float_to_str(f64::from_bits(raw), false)),
		Kind::Named => {
			let c = bytes[0] & 0x7f;
			match c {
				127 => text.write_str("del"),
				0..=0x20 => text.write_str(CHARNAME[usize::from(c)]),
				_ => text.write_char(char::from(c)),
			}
		},
		Kind::Char => match bytes[0] {
			0 => text.write_str("\\0"),
			7 => text.write_str("\\a"),
			8 => text.write_str("\\b"),
			0x0c => text.write_str("\\f"),
			b'\n' => text.write_str("\\n"),
			b'\r' => text.write_str("\\r"),
			b'\t' => text.write_str("\\t"),
			0x0b => text.write_str("\\v"),
			c if is_print(c) => text.write_char(char::from(c)),
			c => write!(text, "{c:03o}"),
		},
	};
}

/// Total padding before field `i` of `fields` (GNU `pad_at`).
const fn pad_at(fields: i64, i: i64, pad: i64) -> i64 {
	pad / fields * i + (pad % fields) * i / fields
}

// ── Addresses ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddrStyle {
	None,
	Std,
	Paren,
	Label,
}

struct Addr {
	style:         AddrStyle,
	base:          u32,
	pad:           usize,
	pseudo_offset: i64,
}

impl Addr {
	fn std(&self, out: &mut Vec<u8>, address: i64) {
		let digits = match self.base {
			10 => format!("{address:0width$}", width = self.pad),
			16 => format!("{address:0width$x}", width = self.pad),
			_ => format!("{address:0width$o}", width = self.pad),
		};
		out.extend_from_slice(digits.as_bytes());
	}

	/// GNU `format_address`; `c == 0` appends nothing. `Err` when the
	/// pseudo-address overflows.
	fn write(&self, out: &mut Vec<u8>, address: i64, c: u8) -> Result<(), ()> {
		match self.style {
			AddrStyle::None => return Ok(()),
			AddrStyle::Std => self.std(out, address),
			AddrStyle::Paren => {
				out.push(b'(');
				self.std(out, address);
				out.push(b')');
			},
			AddrStyle::Label => {
				self.std(out, address);
				out.extend_from_slice(b" (");
				self.std(out, address.checked_add(self.pseudo_offset).ok_or(())?);
				out.push(b')');
			},
		}
		if c != 0 {
			out.push(c);
		}
		Ok(())
	}
}

// ── Input ──────────────────────────────────────────────────────────────────

enum Source {
	Stdin,
	File(File),
	Dir,
}

/// Why skipping stopped short.
enum SkipStop {
	/// The combined input ends before the skip does.
	TooShort,
	/// The host asked the command to stop.
	Cancelled,
}

/// The concatenation of the operand files (GNU `file_list`/`in_stream`).
struct Inputs {
	names:    Vec<OsString>,
	next:     usize,
	current:  Option<Source>,
	name:     OsString,
	buffered: bool,
	buf:      Vec<u8>,
	pos:      usize,
	len:      usize,
	/// Pending read error for the current file, reported on close.
	error:    Option<io::Error>,
}

impl Inputs {
	fn display(&self) -> String {
		if self.name == "-" {
			"standard input".to_owned()
		} else {
			self.name.maybe_quote().to_string()
		}
	}

	/// GNU `open_next_file`.
	fn open_next(&mut self, host: &mut Host) -> bool {
		let mut ok = true;
		while self.current.is_none() {
			let Some(name) = self.names.get(self.next).cloned() else {
				return ok;
			};
			self.next += 1;
			self.name = name;
			self.pos = 0;
			self.len = 0;
			if self.name == "-" {
				self.current = Some(Source::Stdin);
				continue;
			}
			match host.open_read(&self.name) {
				// A directory opens but cannot be read; the read reports it.
				Ok(file) if file.metadata().is_ok_and(|meta| meta.is_dir()) => {
					self.current = Some(Source::Dir)
				},
				Ok(file) => self.current = Some(Source::File(file)),
				Err(source) => {
					host.error(OdFault::Io { name: self.display(), source }, 1);
					ok = false;
				},
			}
		}
		ok
	}

	/// GNU `check_and_close`.
	fn close(&mut self, host: &mut Host) -> bool {
		self.current = None;
		self.pos = 0;
		self.len = 0;
		match self.error.take() {
			Some(source) => {
				host.error(OdFault::Io { name: self.display(), source }, 1);
				false
			},
			None => true,
		}
	}

	fn raw_read(&mut self, host: &mut Host, dst: &mut [u8]) -> io::Result<usize> {
		match self.current.as_mut() {
			Some(Source::Stdin) => host.stdin.read(dst),
			Some(Source::File(file)) => file.read(dst),
			Some(Source::Dir) => Err(io::Error::from_raw_os_error(libc::EISDIR)),
			None => Ok(0),
		}
	}

	/// Reads from the current file only; `0` means EOF or error.
	fn read(&mut self, host: &mut Host, dst: &mut [u8]) -> usize {
		if self.pos == self.len && self.buffered && dst.len() < 8192 {
			if self.buf.is_empty() {
				self.buf.resize(64 * 1024, 0);
			}
			let mut buf = std::mem::take(&mut self.buf);
			let n = self.read_retry(host, &mut buf);
			self.buf = buf;
			self.pos = 0;
			self.len = n;
		}
		if self.pos < self.len {
			let n = dst.len().min(self.len - self.pos);
			dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
			self.pos += n;
			return n;
		}
		self.read_retry(host, dst)
	}

	fn read_retry(&mut self, host: &mut Host, dst: &mut [u8]) -> usize {
		loop {
			match self.raw_read(host, dst) {
				Ok(n) => return n,
				Err(err) if err.kind() == io::ErrorKind::Interrupted => {},
				Err(err) => {
					self.error = Some(err);
					return 0;
				},
			}
		}
	}

	/// GNU `read_block`: fills up to `dst.len()` bytes across files.
	fn read_block(&mut self, host: &mut Host, dst: &mut [u8]) -> (usize, bool) {
		let mut ok = true;
		let mut filled = 0;
		while self.current.is_some() {
			while filled < dst.len() {
				let n = self.read(host, &mut dst[filled..]);
				if n == 0 {
					break;
				}
				filled += n;
			}
			if filled == dst.len() {
				break;
			}
			ok &= self.close(host);
			ok &= self.open_next(host);
		}
		(filled, ok)
	}

	/// GNU `read_char`.
	fn read_char(&mut self, host: &mut Host) -> (Option<u8>, bool) {
		let mut ok = true;
		let mut byte = [0u8];
		while self.current.is_some() {
			if self.read(host, &mut byte) == 1 {
				return (Some(byte[0]), ok);
			}
			ok &= self.close(host);
			ok &= self.open_next(host);
		}
		(None, ok)
	}

	/// GNU `skip`: seeks a regular file and reads and discards anything else,
	/// polling for cancellation between reads.
	fn skip(&mut self, host: &mut Host, mut n: i64) -> Result<bool, SkipStop> {
		let mut ok = true;
		if n == 0 {
			return Ok(true);
		}
		while self.current.is_some() {
			if let Some(Source::File(file)) = self.current.as_mut()
				&& let Ok(meta) = file.metadata()
				&& meta.is_file()
			{
				let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
				if size < n {
					n -= size;
				} else {
					if let Err(err) = file.seek_relative(n) {
						self.error = Some(err);
					}
					n = 0;
				}
			} else {
				let mut scratch = [0u8; 8192];
				while n > 0 {
					if host.is_cancelled() {
						return Err(SkipStop::Cancelled);
					}
					let want = scratch.len().min(usize::try_from(n).unwrap_or(usize::MAX));
					let got = self.read(host, &mut scratch[..want]);
					if got == 0 {
						if self.error.is_some() {
							n = 0;
						}
						break;
					}
					n -= got as i64;
				}
			}
			if n == 0 {
				break;
			}
			ok &= self.close(host);
			ok &= self.open_next(host);
		}
		if n != 0 {
			return Err(SkipStop::TooShort);
		}
		Ok(ok)
	}
}

// ── Output ─────────────────────────────────────────────────────────────────

/// Standard output, the line being assembled, and the host that reports what
/// goes wrong with either.
struct Sink<'a, W: Write> {
	host: &'a mut Host,
	out:  &'a mut W,
	line: Vec<u8>,
}

impl<W: Write> Sink<'_, W> {
	/// Writes out the pending text. `Err` is the exit status when the dump
	/// cannot go on (the reader went away, or the write failed).
	fn emit(&mut self) -> Result<(), i32> {
		let result = self.out.write_all(&self.line);
		self.line.clear();
		match result {
			Ok(()) => Ok(()),
			Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Err(SIGPIPE_EXIT),
			Err(source) => Err(report(self.host, OdFault::Write { source })),
		}
	}

	/// Writes out the pending text once it is long enough to matter, so a
	/// wide line never sits whole in memory.
	fn emit_if_full(&mut self) -> Result<(), i32> {
		if self.line.len() >= FLUSH_BYTES {
			self.emit()
		} else {
			Ok(())
		}
	}

	/// Appends an address (GNU `format_address`).
	fn address(&mut self, addr: &Addr, address: i64, terminator: u8) -> Result<(), i32> {
		addr
			.write(&mut self.line, address, terminator)
			.map_err(|()| report(self.host, OdFault::PseudoOverflow))
	}
}

// ── Option handling ────────────────────────────────────────────────────────

struct Config {
	specs:        Vec<Spec>,
	addr:         Addr,
	skip:         i64,
	end_offset:   i64,
	abbreviate:   bool,
	strings:      Option<i64>,
	desired:      i64,
	swap:         bool,
	files:        Vec<OsString>,
	pseudo_start: Option<i64>,
}

/// The file operands, possibly with a traditional offset and label (uutils
/// `CommandLineInputs`).
#[derive(Debug, PartialEq, Eq)]
enum CommandLineInputs {
	FileNames(Vec<OsString>),
	FileAndOffset(Option<OsString>, i64, Option<i64>),
}

/// Reads an offset operand; overflowing ones are an error, GNU reports them
/// with `ERANGE` text.
fn offset_operand(arg: &OsString) -> Result<Option<i64>, OdFault> {
	match arg.to_str() {
		Some(text) => {
			parse_offset_operand(text).map_err(|()| OdFault::OffsetRange { operand: arg.clone() })
		},
		None => Ok(None),
	}
}

/// Interprets the operands (uutils `parse_inputs`, with GNU's selection
/// rules): without modern options, a last operand starting with `+` (or, of
/// two, a digit) is an offset; `--traditional` also takes a label.
fn parse_inputs(
	matches: &ArgMatches,
	mut inputs: Vec<OsString>,
) -> Result<CommandLineInputs, OdFault> {
	let traditional = matches.get_flag(options::TRADITIONAL);
	let modern = MODERN_OPTIONS
		.iter()
		.any(|id| matches.value_source(id) == Some(ValueSource::CommandLine));
	if modern && !traditional {
		return Ok(CommandLineInputs::FileNames(inputs));
	}
	let leads = |arg: &OsString, digit: bool| {
		arg.to_str()
			.and_then(|s| s.bytes().next())
			.is_some_and(|c| c == b'+' || (digit && c.is_ascii_digit()))
	};
	match inputs.len() {
		1 if traditional || leads(&inputs[0], false) => {
			if let Some(offset) = offset_operand(&inputs[0])? {
				return Ok(CommandLineInputs::FileAndOffset(None, offset, None));
			}
		},
		2 if traditional || leads(&inputs[1], true) => {
			if let Some(offset) = offset_operand(&inputs[1])? {
				if traditional && let Some(start) = offset_operand(&inputs[0])? {
					return Ok(CommandLineInputs::FileAndOffset(None, start, Some(offset)));
				}
				inputs.truncate(1);
				return Ok(CommandLineInputs::FileAndOffset(inputs.pop(), offset, None));
			}
		},
		3 if traditional => {
			if let Some(offset) = offset_operand(&inputs[1])?
				&& let Some(label) = offset_operand(&inputs[2])?
			{
				inputs.truncate(1);
				return Ok(CommandLineInputs::FileAndOffset(inputs.pop(), offset, Some(label)));
			}
		},
		_ => {},
	}
	Ok(CommandLineInputs::FileNames(inputs))
}

fn run_od<W: Write>(host: &mut Host, out: &mut W, matches: &ArgMatches) -> Result<i32, i32> {
	let mut cfg = Config {
		specs:        Vec::new(),
		addr:         Addr {
			style:         AddrStyle::Std,
			base:          8,
			pad:           7,
			pseudo_offset: 0,
		},
		skip:         0,
		end_offset:   -1,
		abbreviate:   !matches.get_flag(options::OUTPUT_DUPLICATES),
		strings:      None,
		desired:      0,
		swap:         false,
		files:        Vec::new(),
		pseudo_start: None,
	};

	// `-t` values and legacy flags accumulate in command-line order.
	let mut formats: Vec<(usize, &String)> = Vec::new();
	for id in std::iter::once(options::FORMAT).chain(LEGACY_FORMATS.iter().map(|(id, ..)| *id)) {
		if let (Some(indices), Some(values)) =
			(matches.indices_of(id), matches.get_many::<String>(id))
		{
			formats.extend(indices.zip(values));
		}
	}
	formats.sort_unstable_by_key(|&(index, _)| index);
	let mut ok = true;
	for (_, format) in formats {
		if let Err(fault) = decode_format(format, &mut cfg.specs) {
			host.error(fault, 1);
			ok = false;
		}
	}
	if !ok {
		return Err(1);
	}

	if let Some(radix) = matches.get_one::<String>(options::ADDRESS_RADIX) {
		let first = radix.chars().next().unwrap_or('\0');
		let (style, base, pad) = match first {
			'd' => (AddrStyle::Std, 10, 7),
			'o' => (AddrStyle::Std, 8, 7),
			'x' => (AddrStyle::Std, 16, 6),
			'n' => (AddrStyle::None, 8, 0),
			_ => return Err(report(host, OdFault::Radix { radix: first })),
		};
		cfg.addr = Addr { style, base, pad, pseudo_offset: 0 };
	}
	if let Some(value) = matches.get_one::<String>(options::SKIP_BYTES) {
		cfg.skip = parse_bytes(value, "-j").map_err(|fault| report(host, fault))?;
	}
	let max_bytes = match matches.get_one::<String>(options::READ_BYTES) {
		Some(value) => parse_bytes(value, "-N").map_err(|fault| report(host, fault))?,
		None => -1,
	};
	if let Some(value) = matches.get_one::<String>(options::STRINGS) {
		let min = parse_bytes(value, "-S").map_err(|fault| report(host, fault))?;
		// GNU allocates `min + 1` bytes, so it refuses the largest value.
		if min == i64::MAX {
			return Err(report(host, OdFault::TooLarge { option: "-S", value: value.clone() }));
		}
		cfg.strings = Some(min);
	}
	if let Some(value) = matches.get_one::<String>(options::WIDTH) {
		cfg.desired = parse_width(value).map_err(|fault| report(host, fault))?;
	}
	if let Some(endian) = matches.get_one::<String>(options::ENDIAN) {
		cfg.swap = (endian == "big") != cfg!(target_endian = "big");
	}
	if cfg.strings.is_some() && !cfg.specs.is_empty() {
		return Err(report(host, OdFault::StringsWithTypes));
	}

	let operands = matches
		.get_many::<OsString>(options::FILENAME)
		.into_iter()
		.flatten()
		.cloned()
		.collect();
	match parse_inputs(matches, operands).map_err(|fault| report(host, fault))? {
		CommandLineInputs::FileNames(files) => {
			if matches.get_flag(options::TRADITIONAL)
				&& let Some(extra) = files.get(1)
			{
				return Err(report(host, OdFault::ExtraOperand { operand: extra.clone() }));
			}
			cfg.files = files;
		},
		CommandLineInputs::FileAndOffset(file, offset, label) => {
			cfg.files.extend(file);
			cfg.skip = offset;
			cfg.pseudo_start = label;
		},
	}

	if cfg.pseudo_start.is_some() {
		if cfg.addr.style == AddrStyle::None {
			cfg.addr = Addr {
				style:         AddrStyle::Paren,
				base:          8,
				pad:           7,
				pseudo_offset: 0,
			};
		} else {
			cfg.addr.style = AddrStyle::Label;
		}
	}
	if max_bytes >= 0 {
		match cfg.skip.checked_add(max_bytes) {
			Some(end) => cfg.end_offset = end,
			None => return Err(report(host, OdFault::SkipPlusRead)),
		}
	}
	if cfg.specs.is_empty() {
		let _ = decode_format("oS", &mut cfg.specs);
	}
	if cfg.files.is_empty() {
		cfg.files.push(OsString::from("-"));
	}

	let mut inputs = Inputs {
		names:    std::mem::take(&mut cfg.files),
		next:     0,
		current:  None,
		name:     OsString::new(),
		buffered: cfg.end_offset < 0 || cfg.strings.is_some(),
		buf:      Vec::new(),
		pos:      0,
		len:      0,
		error:    None,
	};
	let mut ok = inputs.open_next(host);
	if inputs.current.is_none() {
		return Ok(i32::from(!ok));
	}
	match inputs.skip(host, cfg.skip) {
		Ok(skipped) => ok &= skipped,
		Err(SkipStop::TooShort) => return Err(report(host, OdFault::SkipPastEnd)),
		Err(SkipStop::Cancelled) => return Err(CANCELLED),
	}
	if inputs.current.is_none() {
		return Ok(i32::from(!ok));
	}
	cfg.addr.pseudo_offset = cfg.pseudo_start.map_or(0, |start| start - cfg.skip);

	let mut sink = Sink { host, out, line: Vec::new() };
	let ok = if let Some(min) = cfg.strings {
		ok & dump_strings(&mut sink, &mut inputs, &cfg, min)?
	} else {
		ok & dump(&mut sink, &mut inputs, &mut cfg)?
	};
	Ok(i32::from(!ok))
}

fn lcm_of(specs: &[Spec]) -> i64 {
	fn gcd(a: i64, b: i64) -> i64 {
		if b == 0 { a } else { gcd(b, a % b) }
	}
	specs.iter().fold(1, |l, spec| {
		let size = spec.size as i64;
		l / gcd(l, size) * size
	})
}

struct BlockWriter {
	first:           bool,
	prev_pair_equal: bool,
	big_endian:      bool,
	bytes_per_block: usize,
	field:           String,
}

impl BlockWriter {
	/// GNU `write_block`: one line per format, or a `*` for a repeated block.
	/// Each line is written out as soon as it is complete.
	fn write<W: Write>(
		&mut self,
		sink: &mut Sink<'_, W>,
		cfg: &Config,
		offset: i64,
		n_bytes: usize,
		prev: &[u8],
		curr: &[u8],
	) -> Result<(), i32> {
		let bpb = self.bytes_per_block;
		if cfg.abbreviate && !self.first && n_bytes == bpb && prev[..bpb] == curr[..bpb] {
			if !self.prev_pair_equal {
				sink.line.extend_from_slice(b"*\n");
				self.prev_pair_equal = true;
			}
		} else {
			self.prev_pair_equal = false;
			for (i, spec) in cfg.specs.iter().enumerate() {
				let fields = (bpb / spec.size) as i64;
				let blank = ((bpb - n_bytes) / spec.size) as i64;
				if i == 0 {
					sink.address(&cfg.addr, offset, 0)?;
				} else {
					sink.line.resize(sink.line.len() + cfg.addr.pad, b' ');
				}
				let mut pad_remaining = spec.pad;
				let mut index = fields;
				let mut at = 0;
				while blank < index {
					let next_pad = pad_at(fields, index - 1, spec.pad);
					let width = (pad_remaining - next_pad + spec.width) as usize;
					render(spec, &curr[at..at + spec.size], self.big_endian, &mut self.field);
					let _ = write!(sink.line, "{:>width$}", self.field);
					at += spec.size;
					pad_remaining = next_pad;
					index -= 1;
				}
				if spec.z {
					let fill = blank * spec.width + pad_at(fields, blank, spec.pad);
					sink.line.resize(sink.line.len() + fill as usize, b' ');
					sink.line.extend_from_slice(b"  >");
					sink.line.extend(
						curr[..n_bytes]
							.iter()
							.map(|&c| if is_print(c) { c } else { b'.' }),
					);
					sink.line.push(b'<');
				}
				sink.line.push(b'\n');
				sink.emit_if_full()?;
			}
		}
		self.first = false;
		Ok(())
	}
}

/// GNU `dump`.
fn dump<W: Write>(
	sink: &mut Sink<'_, W>,
	inputs: &mut Inputs,
	cfg: &mut Config,
) -> Result<bool, i32> {
	let l_c_m = lcm_of(&cfg.specs);
	let bytes_per_block = if cfg.desired != 0 {
		if cfg.desired % l_c_m == 0 {
			cfg.desired
		} else {
			let _ = writeln!(
				sink.host.stderr,
				"od: warning: invalid width {}; using {l_c_m} instead",
				cfg.desired
			);
			l_c_m
		}
	} else if l_c_m < DEFAULT_BYTES_PER_BLOCK {
		DEFAULT_BYTES_PER_BLOCK - DEFAULT_BYTES_PER_BLOCK % l_c_m
	} else {
		l_c_m
	};
	// `-w` is capped at parse time, and the other sources of a width are
	// bounded by the type sizes, so this is at most `MAX_BYTES_PER_BLOCK`.
	let mut width_per_block = 0;
	for spec in &cfg.specs {
		let fields = bytes_per_block / spec.size as i64;
		width_per_block = width_per_block.max((spec.width + 1) * fields);
	}
	for spec in &mut cfg.specs {
		let fields = bytes_per_block / spec.size as i64;
		spec.pad = width_per_block - spec.width * fields;
	}

	let bpb = bytes_per_block as usize;
	let mut storage = vec![0u8; bpb * 2];
	let (mut a, mut b) = storage.split_at_mut(bpb);

	let mut writer = BlockWriter {
		first:           true,
		prev_pair_equal: false,
		big_endian:      cfg!(target_endian = "big") != cfg.swap,
		bytes_per_block: bpb,
		field:           String::new(),
	};
	let mut ok = true;
	let mut offset = cfg.skip;
	let mut n_read;
	loop {
		let bound = if cfg.end_offset < 0 {
			i64::MAX
		} else {
			cfg.end_offset - offset
		};
		if bound <= 0 {
			n_read = 0;
			break;
		}
		if sink.host.is_cancelled() {
			return Err(CANCELLED);
		}
		let needed = bpb.min(usize::try_from(bound).unwrap_or(usize::MAX));
		let (got, read_ok) = inputs.read_block(sink.host, &mut b[..needed]);
		n_read = got;
		ok &= read_ok;
		if n_read < bpb {
			break;
		}
		writer.write(sink, cfg, offset, n_read, a, b)?;
		sink.emit()?;
		offset += n_read as i64;
		std::mem::swap(&mut a, &mut b);
		if !ok {
			break;
		}
	}
	if n_read > 0 {
		let l_c_m = l_c_m as usize;
		let to_write = (n_read + l_c_m - 1) / l_c_m * l_c_m;
		b[n_read..to_write].fill(0);
		writer.write(sink, cfg, offset, n_read, a, b)?;
		offset += n_read as i64;
	}
	if ok || offset != 0 {
		sink.address(&cfg.addr, offset, b'\n')?;
	}
	sink.emit()?;
	if cfg.end_offset >= 0 && cfg.end_offset <= offset {
		ok &= inputs.close(sink.host);
	}
	Ok(ok)
}

/// GNU `dump_strings`. A string is held until its NUL arrives, up to
/// [`MAX_STRING_BYTES`]; a longer one is an error, not an allocation.
fn dump_strings<W: Write>(
	sink: &mut Sink<'_, W>,
	inputs: &mut Inputs,
	cfg: &Config,
	min: i64,
) -> Result<bool, i32> {
	let end = cfg.end_offset;
	let mut address = cfg.skip;
	let mut ok = true;
	let mut buf: Vec<u8> = Vec::new();
	loop {
		if sink.host.is_cancelled() {
			return Err(CANCELLED);
		}
		if end >= 0 && (end < min || end - min < address) {
			break;
		}
		buf.clear();
		// `None`: gave up on this string; `Some(true)`: NUL-terminated.
		let mut state = Some(false);
		while !(end >= 0 && end <= address) {
			let (c, read_ok) = inputs.read_char(sink.host);
			ok &= read_ok;
			let Some(c) = c else {
				sink.emit()?;
				return Ok(ok);
			};
			address += 1;
			buf.push(c);
			if c == 0 {
				state = Some(true);
				break;
			}
			if !is_print(c) {
				state = None;
				break;
			}
			if buf.len() >= MAX_STRING_BYTES {
				sink.emit()?;
				return Err(report(sink.host, OdFault::StringTooLong { limit: MAX_STRING_BYTES }));
			}
		}
		let Some(nul) = state else { continue };
		if (buf.len() - usize::from(nul)) as i64 >= min {
			sink.address(&cfg.addr, address - buf.len() as i64, b' ')?;
			sink.line.extend(buf.iter().take_while(|&&c| c != 0));
			sink.line.push(b'\n');
			sink.emit()?;
		}
	}
	sink.emit()?;
	ok &= inputs.close(sink.host);
	Ok(ok)
}

#[cfg(test)]
#[path = "od_tests.rs"]
mod tests;
