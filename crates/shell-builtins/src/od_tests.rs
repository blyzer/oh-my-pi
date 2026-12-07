//! Golden tests for `od` (ADR 0054 slice 7).
//!
//! Expected status and bytes come from GNU coreutils 9.12 `od` under
//! `LC_ALL=C` with the same argv and input, its diagnostics shown as `od:`.
//! Where this port follows uutils or chooses its own behaviour, the case pins
//! the port's output instead, and says so:
//!
//! - a bare `-S` means `-S3`, as uutils defines it (GNU's short `-S` requires
//!   an argument, so GNU fails on it); the golden is GNU's `-S3` output;
//! - `-S` followed by a type is refused with this port's message (GNU reports a
//!   getopt error for the bare form and a different one for `-S -t…`);
//! - `-w` above 65536 is refused, a cap this port adds;
//! - unknown options and bad `--endian` values get clap's messages, checked for
//!   status and a non-empty stderr only;
//! - `--help` is checked for its usage line.

use std::fs;

use tempfile::tempdir;

use super::Od;
use crate::host::run_util;

/// Runs `od` with `input` on standard input and checks the status and both
/// streams.
fn stdin_case(args: &[&str], input: &str, code: i32, out: &str, err: &str) {
	let dir = tempdir().unwrap();
	let (got, capture) = run_util::<Od>(args, input, dir.path());
	let (stdout, stderr) = (capture.out(), capture.err());
	assert_eq!((got, stdout.as_str(), stderr.as_str()), (code, out, err), "od {args:?}");
}

/// Runs `od` in a fresh directory holding `files` and `dirs`, with no standard
/// input.
fn dir_case(
	args: &[&str],
	files: &[(&str, &[u8])],
	dirs: &[&str],
	code: i32,
	out: &str,
	err: &str,
) {
	let dir = tempdir().unwrap();
	for (name, bytes) in files {
		fs::write(dir.path().join(name), bytes).unwrap();
	}
	for name in dirs {
		fs::create_dir(dir.path().join(name)).unwrap();
	}
	let (got, capture) = run_util::<Od>(args, "", dir.path());
	let (stdout, stderr) = (capture.out(), capture.err());
	assert_eq!((got, stdout.as_str(), stderr.as_str()), (code, out, err), "od {args:?}");
}

/// Runs `od` where clap reports the usage error: status 1, nothing on stdout,
/// and an explanation on stderr.
fn clap_error(args: &[&str]) {
	let dir = tempdir().unwrap();
	let (got, capture) = run_util::<Od>(args, "", dir.path());
	assert_eq!(got, 1, "od {args:?}");
	assert_eq!(capture.out(), "", "od {args:?}");
	assert!(!capture.err().is_empty(), "od {args:?}");
}

/// Runs `od --help`, which prints the usage line and exits 0.
fn help() {
	let dir = tempdir().unwrap();
	let (got, capture) = run_util::<Od>(&["--help"], "", dir.path());
	assert_eq!(got, 0);
	assert!(capture.out().contains("Usage: od [OPTION]... [FILE]..."), "{}", capture.out());
}

/// Address radix (`-A`): octal default, decimal, hex, none; bad radix.
#[test]
fn address_radix() {
	stdin_case(&["-tx1"], "abc", 0, "0000000 61 62 63\n0000003\n", "");
	stdin_case(
		&["-Ad", "-tx1"],
		"abcdefghijklmnopqrstuvwxyz0123456789",
		0,
		"0000000 61 62 63 64 65 66 67 68 69 6a 6b 6c 6d 6e 6f 70\n0000016 71 72 73 74 75 76 77 78 \
		 79 7a 30 31 32 33 34 35\n0000032 36 37 38 39\n0000036\n",
		"",
	);
	stdin_case(
		&["-Ax", "-tx1"],
		"abcdefghijklmnopqrstuvwxyz0123456789",
		0,
		"000000 61 62 63 64 65 66 67 68 69 6a 6b 6c 6d 6e 6f 70\n000010 71 72 73 74 75 76 77 78 79 \
		 7a 30 31 32 33 34 35\n000020 36 37 38 39\n000024\n",
		"",
	);
	stdin_case(
		&["-Ao", "-tx1"],
		"abcdefghijklmnopqrstuvwxyz0123456789",
		0,
		"0000000 61 62 63 64 65 66 67 68 69 6a 6b 6c 6d 6e 6f 70\n0000020 71 72 73 74 75 76 77 78 \
		 79 7a 30 31 32 33 34 35\n0000040 36 37 38 39\n0000044\n",
		"",
	);
	stdin_case(&["-An", "-tx1"], "abc", 0, " 61 62 63\n", "");
	stdin_case(
		&["-An", "-tx1"],
		&"a".repeat(40),
		0,
		" 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n*\n 61 61 61 61 61 61 61 61\n",
		"",
	);
	stdin_case(
		&["-A", "q"],
		"",
		1,
		"",
		"od: invalid output address radix 'q'; it must be one character from [doxn]\n",
	);
}

/// Skip (`-j`) and read limit (`-N`): seeks, suffixes, overflow, and the
/// operand errors.
#[test]
fn skip_and_read() {
	stdin_case(
		&["-j", "3", "-N", "5", "-to1"],
		"abcdefghij",
		0,
		"0000003 144 145 146 147 150\n0000010\n",
		"",
	);
	stdin_case(&["-j", "0x2", "-c"], "abcd", 0, "0000002   c   d\n0000004\n", "");
	stdin_case(
		&["-j", "010", "-c"],
		"abcdefghijklmnop",
		0,
		"0000010   i   j   k   l   m   n   o   p\n0000020\n",
		"",
	);
	stdin_case(
		&["-j", "1KB", "-N", "3", "-c"],
		&("a".repeat(1000) + "xyz"),
		0,
		"0001750   x   y   z\n0001753\n",
		"",
	);
	stdin_case(&["-N", "0"], "abc", 0, "0000000\n", "");
	stdin_case(&["-N", "2", "-tx1"], "abc", 0, "0000000 61 62\n0000002\n", "");
	stdin_case(&["+1"], "abc", 0, "0000001 061542\n0000003\n", "");
	stdin_case(&["-j", "9"], "abc", 1, "", "od: cannot skip past end of combined input\n");
	stdin_case(
		&["-j", "9223372036854775807", "-N", "1"],
		"abc",
		1,
		"",
		"od: skip-bytes + read-bytes is too large\n",
	);
	stdin_case(&["-j", "08"], "abc", 1, "", "od: invalid suffix in -j argument '08'\n");
	stdin_case(&["-j", "-1"], "abc", 1, "", "od: invalid -j argument '-1'\n");
	stdin_case(&["-N", "1g"], "abc", 1, "", "od: invalid suffix in -N argument '1g'\n");
	stdin_case(&["-N", "9E"], "abc", 1, "", "od: -N argument '9E' too large\n");
}

/// Type specifiers (`-t`, legacy `-b -c -d -o -x` and friends): char, named,
/// signed, unsigned, octal, hex; sizes; the `z` suffix; command-line order.
#[test]
fn types() {
	stdin_case(&["-c"], "a\tb\n\0\u{7f}", 0, "0000000   a  \\t   b  \\n  \\0 177\n0000006\n", "");
	stdin_case(
		&["-c", "-w4"],
		"a\\b\"\u{b}\u{7}",
		0,
		"0000000   a   \\   b   \"\n0000004  \\v  \\a\n0000006\n",
		"",
	);
	stdin_case(&["-ta"], "\u{1}A ", 0, "0000000 soh   A  sp\n0000003\n", "");
	stdin_case(&["-ta"], "\u{7f}\u{1b}\0", 0, "0000000 del esc nul\n0000003\n", "");
	stdin_case(
		&["-tx1z"],
		"abc",
		0,
		"0000000 61 62 63                                         >abc<\n0000003\n",
		"",
	);
	stdin_case(
		&["-w2", "-tx1z"],
		"abc",
		0,
		"0000000 61 62  >ab<\n0000002 63     >c<\n0000003\n",
		"",
	);
	stdin_case(
		&["-c", "-tx1", "-b"],
		"A",
		0,
		"0000000   A\n         41\n        101\n0000001\n",
		"",
	);
	stdin_case(&["-bc"], "A", 0, "0000000 101\n          A\n0000001\n", "");
	stdin_case(&["-tdI"], "\u{1}\0\0\0", 0, "0000000           1\n0000004\n", "");
	dir_case(&["-td1"], &[("f", &[0x80, 0xff, 0x01, 0x7f][..])], &[], 0, "0000000\n", "");
	dir_case(&["-tu1"], &[("f", &[0x80, 0xff, 0x01, 0x7f][..])], &[], 0, "0000000\n", "");
	dir_case(
		&["-tu2"],
		&[("f", &[0x00, 0x80, 0xff, 0xff, 0x01, 0x00, 0x34, 0x12][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(
		&["-td2"],
		&[("f", &[0x00, 0x80, 0xff, 0xff, 0x01, 0x00, 0x34, 0x12][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(
		&["-to4"],
		&[("f", &[0x00, 0x80, 0xff, 0xff, 0x01, 0x00, 0x34, 0x12][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(
		&["-tx8"],
		&[("f", &[0x80, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(
		&["-td8"],
		&[("f", &[0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7f, 0x00][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(&["-tuC", "-tuS"], &[("f", &[0x01, 0x02, 0x03, 0x04][..])], &[], 0, "0000000\n", "");
	dir_case(
		&["-tuL"],
		&[("f", &[0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
	dir_case(
		&["-tdI"],
		&[("f", &[0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x80][..])],
		&[],
		0,
		"0000000\n",
		"",
	);
}

/// Float types (`-tf`): float, half, brain, double, specials, and the size
/// error.
#[test]
fn floats() {
	dir_case(&["-An", "-tfF", "-w4"], &[("f", &[0x00, 0x00, 0x40, 0x3f][..])], &[], 0, "", "");
	dir_case(&["-An", "-tfH", "-w2"], &[("f", &[0x04, 0x3c][..])], &[], 0, "", "");
	dir_case(&["-An", "-tfB", "-w2"], &[("f", &[0x80, 0x3f, 0xc0, 0x40][..])], &[], 0, "", "");
	dir_case(
		&["-An", "-tfD"],
		&[("f", &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x3f][..])],
		&[],
		0,
		"",
		"",
	);
	dir_case(
		&["-An", "-tfF"],
		&[("f", &[0x00, 0x00, 0x80, 0x7f, 0x00, 0x00, 0xc0, 0xff][..])],
		&[],
		0,
		"",
		"",
	);
	dir_case(
		&["-An", "-tfF"],
		&[("f", &[0x00, 0x00, 0x80, 0x3f, 0xcd, 0xcc, 0x8c, 0x3f][..])],
		&[],
		0,
		"",
		"",
	);
	stdin_case(
		&["-tf3"],
		"",
		1,
		"",
		"od: invalid type string 'f3';\nthis system doesn't provide a 3-byte floating point type\n",
	);
}

/// `--endian`: byte swapping of multi-byte integers.
#[test]
fn endianness() {
	stdin_case(&["-Ax", "-td2", "--endian=big"], "\u{1}\u{2}", 0, "000000    258\n000002\n", "");
	stdin_case(&["-Ax", "-td2", "--endian=little"], "\u{1}\u{2}", 0, "000000    513\n000002\n", "");
	stdin_case(
		&["-Ax", "-tx4", "--endian=big"],
		"\u{1}\u{2}\u{3}\u{4}",
		0,
		"000000 01020304\n000004\n",
		"",
	);
	clap_error(&["--endian=middle", "-tx1"]);
}

/// Line width (`-w`): explicit, implied, invalid (warning and error), and the
/// cap.
#[test]
fn width() {
	stdin_case(
		&["-w16", "-tx1"],
		"abcdefghijklmnopqrstu",
		0,
		"0000000 61 62 63 64 65 66 67 68 69 6a 6b 6c 6d 6e 6f 70\n0000020 71 72 73 74 75\n0000025\n",
		"",
	);
	stdin_case(
		&["-w", "-tx1"],
		&"a".repeat(40),
		0,
		"0000000 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 \
		 61 61 61 61 61\n0000040 61 61 61 61 61 61 61 61\n0000050\n",
		"",
	);
	stdin_case(
		&["-w3", "-tx2"],
		"abcdef",
		0,
		"0000000 6261\n0000002 6463\n0000004 6665\n0000006\n",
		"od: warning: invalid width 3; using 2 instead\n",
	);
	stdin_case(&["-w0"], "abc", 1, "", "od: invalid -w argument '0'\n");
	stdin_case(&["-w1K"], "abc", 1, "", "od: invalid suffix in -w argument '1K'\n");
	stdin_case(
		&["-w010", "-tx1"],
		"aaaaaaaaaaaa",
		0,
		"0000000 61 61 61 61 61 61 61 61 61 61\n0000012 61 61\n0000014\n",
		"",
	);
	stdin_case(
		&["-w100000"],
		"abc",
		1,
		"",
		"od: -w argument '100000' too large; at most 65536 bytes per line\n",
	);
}

/// Duplicate suppression: `*` line squeezing, `-v` to disable it.
#[test]
fn duplicates() {
	stdin_case(
		&["-tx1"],
		&"a".repeat(48),
		0,
		"0000000 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n*\n0000060\n",
		"",
	);
	stdin_case(
		&["-v", "-tx1"],
		&"a".repeat(48),
		0,
		"0000000 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n0000020 61 61 61 61 61 61 61 61 \
		 61 61 61 61 61 61 61 61\n0000040 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n0000060\n",
		"",
	);
	stdin_case(
		&["-An", "-tx1"],
		&"a".repeat(40),
		0,
		" 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n*\n 61 61 61 61 61 61 61 61\n",
		"",
	);
	stdin_case(
		&["-An", "-tx1", "-v"],
		&"a".repeat(40),
		0,
		" 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61 61\n 61 61 61 61 61 61 61 61 61 61 61 61 61 \
		 61 61 61\n 61 61 61 61 61 61 61 61\n",
		"",
	);
}

/// `-S` strings: minimum length, default, terminator handling, and its
/// conflicts.
#[test]
fn strings() {
	stdin_case(&["-S"], "ab\0hello\0xyz\0", 0, "0000003 hello\n0000011 xyz\n", "");
	stdin_case(&["-S4"], "hi\0hello\0x", 0, "0000003 hello\n", "");
	stdin_case(&["-S", "3", "-A", "d"], "ab\u{1}cde\0\nfgh\0", 0, "0000003 cde\n0000008 fgh\n", "");
	stdin_case(&["-S"], "no nul terminator here", 0, "", "");
	stdin_case(&["-S", "-tx1"], "abc", 1, "", "od: no type may be specified when dumping strings\n");
	stdin_case(
		&["-S", "9223372036854775807"],
		"abc",
		1,
		"",
		"od: -S argument '9223372036854775807' too large\n",
	);
}

/// Traditional operand form (`--traditional`, `[+]OFFSET[.][b]`, labels) and
/// the modern `+OFFSET` operand.
#[test]
fn traditional() {
	stdin_case(&["--traditional", "-c", "+1"], "abc", 0, "0000001   b   c\n0000003\n", "");
	stdin_case(&["--traditional", "-c", "-", "+1"], "abc", 0, "0000001   b   c\n0000003\n", "");
	stdin_case(
		&["--traditional", "-tx1", "-", "2", "+3"],
		"abcdef",
		0,
		"0000002 (0000003) 63 64 65 66\n0000006 (0000007)\n",
		"",
	);
	stdin_case(
		&["--traditional", "a", "b"],
		"",
		1,
		"",
		"od: extra operand 'b'\nod: compatibility mode supports at most one file\nTry 'od --help' \
		 for more information.\n",
	);
	stdin_case(
		&["+1b", "-c"],
		&("a".repeat(600) + "z"),
		0,
		"0001000   a   a   a   a   a   a   a   a   a   a   a   a   a   a   a   a\n*\n0001120   a   \
		 a   a   a   a   a   a   a   z\n0001131\n",
		"",
	);
	{
		// `strerror(ERANGE)` is the platform's wording (macOS "Result too large",
		// Linux "Numerical result out of range"); GNU od prints the same text.
		let range = std::io::Error::from_raw_os_error(libc::ERANGE).to_string();
		let range = range.split(" (os error").next().unwrap_or_default();
		let err = format!("od: +7777777777777777777777: {range}\n");
		stdin_case(&["+7777777777777777777777"], "abc", 1, "", &err);
	}
	stdin_case(&["+08"], "abc", 1, "", "od: +08: No such file or directory\n");
}

/// Input sources: stdin (`-` and no operand), concatenated files, offsets with
/// files, missing files, directories, help.
#[test]
fn inputs() {
	stdin_case(&["-tx1", "-"], "ab", 0, "0000000 61 62\n0000002\n", "");
	stdin_case(&["-tx1"], "", 0, "0000000\n", "");
	dir_case(
		&["-c", "a", "b"],
		&[("a", &[0x61, 0x62][..]), ("b", &[0x63, 0x64][..])],
		&[],
		0,
		"0000000   a   b   c   d\n0000004\n",
		"",
	);
	dir_case(
		&["-c", "f", "+1"],
		&[("f", &[0x61, 0x62, 0x63][..])],
		&[],
		0,
		"0000001   b   c\n0000003\n",
		"",
	);
	dir_case(&["-c", "nosuch"], &[], &[], 1, "", "od: nosuch: No such file or directory\n");
	dir_case(
		&["-c", "nosuch", "f"],
		&[("f", &[0x61, 0x62][..])],
		&[],
		1,
		"0000000   a   b\n0000002\n",
		"od: nosuch: No such file or directory\n",
	);
	dir_case(&["-c", "d"], &[], &["d"], 1, "", "od: d: Is a directory\n");
	help();
}

/// Bad type specifiers and unknown options.
#[test]
fn bad_specifiers() {
	stdin_case(&["-tq"], "", 1, "", "od: invalid character 'q' in type string 'q'\n");
	stdin_case(
		&["-td3"],
		"",
		1,
		"",
		"od: invalid type string 'd3';\nthis system doesn't provide a 3-byte integral type\n",
	);
	stdin_case(
		&["-tx0"],
		"",
		1,
		"",
		"od: invalid type string 'x0';\nthis system doesn't provide a 0-byte integral type\n",
	);
	stdin_case(&["-tx99999999999"], "", 1, "", "od: invalid type string 'x99999999999'\n");
	stdin_case(&["-t", ""], "abc", 0, "0000000 061141 000143\n0000003\n", "");
	stdin_case(&["-tfz"], "", 0, "0000000\n", "");
	clap_error(&["-q"]);
}
