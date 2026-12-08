//! Every builtin that reads a file's contents does so through the installed
//! path policy (`Host::open_read`), so a `read_deny` root hides the file from
//! all of them: each run on a hidden file fails as the builtin fails on an
//! unreadable one, and none of them prints a byte of it. The same file outside
//! the hidden root reads normally, so each refusal is the policy's.

use std::{fs, path::PathBuf, sync::Arc};

use crate::{
	b2sum::B2sum,
	base32::Base32,
	cat::Cat,
	cksum::Cksum,
	cmp::Cmp,
	combine::Combine,
	comm::Comm,
	cut::Cut,
	date::Date,
	diff::Diff,
	grep::Grep,
	head::Head,
	host::{Capture, HiddenRoot, Utility, run_util, run_util_with_policy},
	isutf8::Isutf8,
	jq::Jq,
	paste::Paste,
	rg::Rg,
	sed::Sed,
	sort::Sort,
	tac::Tac,
	tail::Tail,
	uniq::Uniq,
	wc::Wc,
	xargs::Xargs,
};

/// What the hidden file holds; no refused read may print it.
const SECRET: &str = "omp-secret-marker";

/// A workspace holding `hidden/secret` and identical admitted copies `open`
/// and `mirror/secret`.
struct Fixture {
	_dir: tempfile::TempDir,
	root: PathBuf,
}

impl Fixture {
	fn new() -> Self {
		let dir = tempfile::tempdir().expect("workspace");
		let root = dir.path().canonicalize().expect("canonical workspace");
		fs::create_dir(root.join("hidden")).expect("hidden root");
		fs::create_dir(root.join("mirror")).expect("admitted mirror");
		for name in ["hidden/secret", "mirror/secret", "open"] {
			fs::write(root.join(name), format!("{SECRET}\n")).expect("file");
		}
		fs::write(root.join("hidden/secret.json"), format!("\"{SECRET}\"\n")).expect("json");
		Self { _dir: dir, root }
	}

	fn policy(&self) -> Arc<HiddenRoot> {
		Arc::new(HiddenRoot(self.root.join("hidden")))
	}

	/// Runs `U` in the workspace under the hidden-root policy.
	fn run<U: Utility>(&self, argv: &[&str]) -> (i32, Capture) {
		run_util_with_policy::<U>(argv, "", &self.root, self.policy())
	}
}

/// Asserts `U` refuses `argv`, which names a hidden file: a non-zero exit, the
/// policy's denial on stderr, and no secret on either stream.
fn refused<U: Utility>(fixture: &Fixture, argv: &[&str]) {
	let (code, capture) = fixture.run::<U>(argv);
	let name = U::NAME;
	assert_ne!(code, 0, "{name} {argv:?} read a hidden file: {}", capture.out());
	assert!(!capture.out().contains(SECRET), "{name} {argv:?} printed the secret");
	assert!(!capture.err().contains(SECRET), "{name} {argv:?} leaked the secret");
	assert!(
		capture.err().contains("sandbox denied read"),
		"{name} {argv:?} reports the denial: {}",
		capture.err()
	);
}

/// Asserts `U` reads the admitted `argv` and prints the content.
fn admitted_reads<U: Utility>(fixture: &Fixture, argv: &[&str]) {
	let (code, capture) = fixture.run::<U>(argv);
	assert_eq!(code, 0, "{} {argv:?}: {}", U::NAME, capture.err());
	assert!(capture.out().contains(SECRET), "{} {argv:?}: {}", U::NAME, capture.out());
}

/// The three builtins the acceptance names: `cat`, `head` and `grep` refuse
/// a hidden path, by relative and absolute spelling, and read the admitted
/// twin.
#[test]
fn cat_head_and_grep_refuse_hidden_paths() {
	let fixture = Fixture::new();
	let absolute = fixture.root.join("hidden/secret");
	let absolute = absolute.to_str().expect("UTF-8 workspace");
	for path in ["hidden/secret", absolute] {
		refused::<Cat>(&fixture, &[path]);
		refused::<Head>(&fixture, &[path]);
		refused::<Grep>(&fixture, &["omp", path]);
	}
	// Recursive grep meets the hidden file through the walk.
	refused::<Grep>(&fixture, &["-r", "omp", "hidden"]);
	admitted_reads::<Cat>(&fixture, &["open"]);
	admitted_reads::<Head>(&fixture, &["open"]);
	admitted_reads::<Grep>(&fixture, &["omp", "open"]);

	// `cat a hidden b` reports the hidden one and keeps going, as for any
	// unreadable operand.
	let (code, capture) = fixture.run::<Cat>(&["open", "hidden/secret", "open"]);
	assert_eq!(code, 1);
	assert_eq!(capture.out(), format!("{SECRET}\n{SECRET}\n"));
}

/// Every other builtin that reads file contents refuses the hidden file too.
#[test]
fn every_reading_builtin_refuses_hidden_paths() {
	let fixture = Fixture::new();
	let secret = "hidden/secret";
	refused::<B2sum>(&fixture, &[secret]);
	refused::<Base32>(&fixture, &[secret]);
	refused::<Cksum>(&fixture, &[secret]);
	refused::<Cmp>(&fixture, &[secret, "open"]);
	refused::<Combine>(&fixture, &[secret, "and", "open"]);
	refused::<Comm>(&fixture, &[secret, "open"]);
	refused::<Cut>(&fixture, &["-c1-", secret]);
	refused::<Date>(&fixture, &["-f", secret]);
	refused::<Diff>(&fixture, &[secret, "open"]);
	refused::<Diff>(&fixture, &["-r", "hidden", "mirror"]);
	refused::<Grep>(&fixture, &["-f", secret, "open"]);
	refused::<Isutf8>(&fixture, &[secret]);
	refused::<Jq>(&fixture, &[".", "hidden/secret.json"]);
	refused::<Jq>(&fixture, &["--rawfile", "s", secret, "-n", "$s"]);
	refused::<Paste>(&fixture, &[secret]);
	refused::<Rg>(&fixture, &["omp", secret]);
	refused::<Rg>(&fixture, &["omp", "hidden"]);
	refused::<Sed>(&fixture, &["", secret]);
	refused::<Sed>(&fixture, &["-f", secret, "open"]);
	refused::<Sort>(&fixture, &[secret]);
	refused::<Sort>(&fixture, &["-m", secret, "open"]);
	refused::<Sort>(&fixture, &["-c", secret]);
	refused::<Tac>(&fixture, &[secret]);
	refused::<Tail>(&fixture, &[secret]);
	refused::<Uniq>(&fixture, &[secret]);
	refused::<Wc>(&fixture, &[secret]);
	refused::<Xargs>(&fixture, &["-a", secret, "echo"]);

	admitted_reads::<Sort>(&fixture, &["open"]);
	admitted_reads::<Tail>(&fixture, &["open"]);
	admitted_reads::<Jq>(&fixture, &["-r", "--rawfile", "s", "open", "-n", "$s"]);
	admitted_reads::<Rg>(&fixture, &["omp", "open"]);
}

/// A script-named `r` file is read through the policy: sed treats an
/// unreadable `r` file as empty (POSIX), so the hidden one adds nothing.
#[test]
fn sed_r_files_honour_the_read_policy() {
	let fixture = Fixture::new();
	let (code, capture) = fixture.run::<Sed>(&["r hidden/secret", "open"]);
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(capture.out(), format!("{SECRET}\n"), "only the admitted input line");
	let (code, capture) = run_util::<Sed>(&["r hidden/secret", "open"], "", &fixture.root);
	assert_eq!(code, 0, "{}", capture.err());
	assert_eq!(capture.out(), format!("{SECRET}\n{SECRET}\n"), "no policy, the r file reads");
}

/// A missing file under a policy is the ordinary missing file, never a
/// sandbox denial.
#[test]
fn missing_files_stay_missing_under_a_policy() {
	let fixture = Fixture::new();
	let (code, capture) = fixture.run::<Cat>(&["absent"]);
	assert_eq!(code, 1);
	assert!(capture.err().contains("No such file or directory"), "{}", capture.err());
	assert!(!capture.err().contains("sandbox denied"), "{}", capture.err());
}

/// Write-everything, read-nothing-beneath-one-root policy: the read refusal is
/// the only thing between a builtin and the hidden file, so a builtin that
/// reads around the policy is seen (the whole-root [`HiddenRoot`] would also
/// refuse the write that follows).
#[cfg(unix)]
mod read_only_denial {
	use std::{
		fs::{self, File},
		os::unix::fs::{OpenOptionsExt, PermissionsExt},
		path::{Path, PathBuf},
		sync::Arc,
	};

	use omp_shell::{OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy};

	use super::{Fixture, SECRET};
	use crate::{chmod::Chmod, cp::Cp, dd::Dd, host::run_util_with_policy, sd::Sd};

	struct ReadDeny(PathBuf);

	impl PathPolicy for ReadDeny {
		fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
			if path.starts_with(&self.0) {
				Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Read })
			} else {
				Ok(())
			}
		}

		fn check_write(&self, _path: &Path) -> Result<(), PathDenied> {
			Ok(())
		}

		fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
			if request.access == PathAccess::Read {
				self.check_read(path)?;
			}
			let mut options = File::options();
			match request.access {
				PathAccess::Read => options.read(true),
				PathAccess::CreateNew => options.write(true).create_new(true),
				PathAccess::Truncate => options.write(true).create(true).truncate(true),
				PathAccess::Append => options.append(true).create(true),
				PathAccess::ReadWrite => options.read(true).write(true).create(true),
				PathAccess::Write => options.write(true).create(true),
			};
			options
				.custom_flags(libc::O_NOFOLLOW)
				.mode(request.create_mode);
			options.open(path).map_err(OpenError::from)
		}
	}

	fn mode_of(path: &Path) -> u32 {
		fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
	}

	/// The fixture with its hidden file at a mode no other file has.
	fn fixture() -> Fixture {
		let fixture = Fixture::new();
		fs::set_permissions(fixture.root.join("hidden/secret"), fs::Permissions::from_mode(0o640))
			.expect("secret mode");
		fs::set_permissions(fixture.root.join("open"), fs::Permissions::from_mode(0o644))
			.expect("open mode");
		fixture
	}

	fn policy(fixture: &Fixture) -> Arc<ReadDeny> {
		Arc::new(ReadDeny(fixture.root.join("hidden")))
	}

	/// Asserts a refusal that read nothing, printed nothing and changed nothing.
	fn assert_refused_untouched(fixture: &Fixture, code: i32, out: &str, err: &str) {
		assert_eq!(code, 1, "{err}");
		assert_eq!(out, "", "nothing may be printed");
		assert!(err.contains("sandbox denied read"), "{err}");
		assert!(!out.contains(SECRET) && !err.contains(SECRET));
		assert_eq!(
			fs::read_to_string(fixture.root.join("hidden/secret")).expect("secret"),
			format!("{SECRET}\n"),
			"the hidden file's bytes are unchanged"
		);
		assert_eq!(mode_of(&fixture.root.join("hidden/secret")), 0o640);
	}

	#[test]
	fn sd_preview_honours_the_read_policy() {
		let fixture = fixture();
		let (code, capture) = run_util_with_policy::<Sd>(
			&["-p", "omp", "zzz", "hidden/secret"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
	}

	#[test]
	fn sd_in_place_honours_the_read_policy() {
		let fixture = fixture();
		let (code, capture) = run_util_with_policy::<Sd>(
			&["omp", "zzz", "hidden/secret"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		let leftovers = fs::read_dir(fixture.root.join("hidden"))
			.expect("hidden dir")
			.filter_map(Result::ok)
			.filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
			.count();
		assert_eq!(leftovers, 0, "no temporary file is left");
	}

	/// Defect (d) of slice 3: `cp` reads its source through the read policy;
	/// a refused source prints nothing and creates no destination.
	#[test]
	fn cp_honours_the_read_policy() {
		let fixture = fixture();
		for argv in
			[&["hidden/secret", "copy"][..], &["hidden/secret", "mirror"], &["-r", "hidden", "copy"]]
		{
			let (code, capture) =
				run_util_with_policy::<Cp>(&argv, "", &fixture.root, policy(&fixture));
			assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		}
		assert!(!fixture.root.join("copy").exists(), "no destination is created");
		assert_eq!(
			fs::read_to_string(fixture.root.join("mirror/secret")).expect("mirror"),
			format!("{SECRET}\n"),
			"an existing destination is unchanged"
		);
	}

	/// Defect (d) of slice 3: `cp -r` reads every file of a tree through the
	/// read policy: a refused file is reported and not copied.
	#[test]
	fn cp_recursive_honours_the_read_policy_per_file() {
		let fixture = fixture();
		let dest_dir = tempfile::tempdir().expect("dest");
		let dest = dest_dir.path().join("copy");
		let dest_arg = dest.to_str().expect("utf-8 temp path");
		let policy = Arc::new(ReadDeny(fixture.root.join("mirror/secret")));
		let (code, capture) =
			run_util_with_policy::<Cp>(&["-r", "mirror", dest_arg], "", &fixture.root, policy);
		assert_eq!(code, 1, "{}", capture.err());
		assert_eq!(capture.out(), "");
		assert!(capture.err().contains("sandbox denied read"), "{}", capture.err());
		assert!(!capture.err().contains(SECRET));
		assert!(dest.is_dir(), "the admitted directory is copied");
		assert!(!dest.join("secret").exists(), "the refused file is not");
	}

	/// Review gap M3b of PR #783: `cp -l` admits its source for reading as
	/// well; a hard link to a read-denied file is refused and nothing is made.
	#[test]
	fn cp_hard_link_honours_the_read_policy() {
		let fixture = fixture();
		let (code, capture) = run_util_with_policy::<Cp>(
			&["-l", "hidden/secret", "copy"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		assert!(fs::symlink_metadata(fixture.root.join("copy")).is_err(), "no link is made");
	}

	/// Review gap M10 of PR #783: copying a link as a link (`-P`) reads it
	/// through the read policy; a link under a read-denied root is refused.
	#[test]
	fn cp_copying_a_link_honours_the_read_policy() {
		let fixture = fixture();
		std::os::unix::fs::symlink("secret", fixture.root.join("hidden/link")).expect("link");
		let (code, capture) = run_util_with_policy::<Cp>(
			&["-P", "hidden/link", "copy"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		assert!(fs::symlink_metadata(fixture.root.join("copy")).is_err(), "no link is made");
	}

	/// Review gap M13 of PR #783: `cp -r` opens every subdirectory through the
	/// read policy before it makes or lists it; a read-denied one is refused,
	/// not created and not listed, and its siblings are copied.
	#[test]
	fn cp_recursive_refuses_a_read_denied_subdirectory() {
		let fixture = fixture();
		let dest_dir = tempfile::tempdir().expect("dest");
		let dest = dest_dir.path().join("copy");
		let dest_arg = dest.to_str().expect("utf-8 temp path");
		let (code, capture) =
			run_util_with_policy::<Cp>(&["-r", ".", dest_arg], "", &fixture.root, policy(&fixture));
		assert_eq!(code, 1, "{}", capture.err());
		assert!(capture.err().contains("sandbox denied read"), "{}", capture.err());
		assert!(!capture.out().contains(SECRET) && !capture.err().contains(SECRET));
		assert!(dest.join("open").is_file(), "an admitted sibling is copied");
		assert!(!dest.join("hidden").exists(), "the refused directory is not made");
	}

	/// ADR 0054 slice 5: `dd` reads its input through the read policy, so a
	/// denied input is refused before the output is opened and prints nothing.
	#[test]
	fn dd_honours_the_read_policy() {
		let fixture = fixture();
		let (code, capture) = run_util_with_policy::<Dd>(
			&["if=hidden/secret", "of=dd-out", "status=none"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		assert!(!fixture.root.join("dd-out").exists(), "the output is not created");

		// The same command copies the admitted input.
		let (code, capture) = run_util_with_policy::<Dd>(
			&["if=mirror/secret", "of=dd-copy", "status=none"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_eq!((code, capture.err()), (0, String::new()));
		assert_eq!(
			fs::read(fixture.root.join("dd-copy")).expect("copy"),
			format!("{SECRET}\n").as_bytes()
		);
	}

	#[test]
	fn chmod_reference_honours_the_read_policy() {
		let fixture = fixture();
		let (code, capture) = run_util_with_policy::<Chmod>(
			&["--reference=hidden/secret", "open"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_refused_untouched(&fixture, code, &capture.out(), &capture.err());
		assert_eq!(mode_of(&fixture.root.join("open")), 0o644, "the target keeps its mode");

		// The same command reads the reference once it is admitted.
		let (code, capture) = run_util_with_policy::<Chmod>(
			&["--reference=mirror/secret", "open"],
			"",
			&fixture.root,
			policy(&fixture),
		);
		assert_eq!((code, capture.err()), (0, String::new()));
	}
}

/// ADR 0054 slice 7: each text utility reads its file operands only through
/// the policy, in the style of `sed_r_files_honour_the_read_policy`: the
/// hidden operand is refused with the denial on stderr and no secret printed,
/// and the admitted twin reads normally.
#[cfg(unix)]
mod slice_seven_read_policy {
	use super::{Fixture, SECRET, admitted_reads, refused};
	use crate::{fold::Fold, nl::Nl, od::Od, strings::Strings};

	#[test]
	fn nl_honours_the_read_policy() {
		let fixture = Fixture::new();
		refused::<Nl>(&fixture, &["hidden/secret"]);
		admitted_reads::<Nl>(&fixture, &["open"]);
	}

	#[test]
	fn fold_honours_the_read_policy() {
		let fixture = Fixture::new();
		refused::<Fold>(&fixture, &["hidden/secret"]);
		refused::<Fold>(&fixture, &["-w", "8", "hidden/secret"]);
		admitted_reads::<Fold>(&fixture, &["open"]);
	}

	#[test]
	fn od_honours_the_read_policy() {
		let fixture = Fixture::new();
		refused::<Od>(&fixture, &["hidden/secret"]);
		refused::<Od>(&fixture, &["-c", "hidden/secret"]);
		// `od -c` spells the bytes out with spaces, so check the status alone.
		let (code, capture) = fixture.run::<Od>(&["-c", "open"]);
		assert_eq!((code, capture.err()), (0, String::new()));
	}

	#[test]
	fn strings_honours_the_read_policy() {
		let fixture = Fixture::new();
		refused::<Strings>(&fixture, &["hidden/secret"]);
		refused::<Strings>(&fixture, &["-n", "4", "hidden/secret"]);
		admitted_reads::<Strings>(&fixture, &["open"]);
	}

	/// The secret never appears in a refusal's output, whichever command.
	#[test]
	fn slice_seven_refusals_never_print_the_secret() {
		let fixture = Fixture::new();
		let (_, capture) = fixture.run::<Od>(&["hidden/secret"]);
		assert!(!capture.out().contains(SECRET));
		assert!(!capture.err().contains(SECRET));
	}
}
