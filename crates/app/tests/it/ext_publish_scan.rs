//! ADR 0061 S1: `omp ext publish` scans the wheel for credential-shaped values
//! under `--scan-secrets` or the `sv_ext_publish_scan` convar, and is
//! otherwise unchanged.
//!
//! The credential is assembled at run time so this file holds no literal a
//! secret scanner would mistake for a real key.

use std::{
	fs,
	path::{Path, PathBuf},
	process::{Command, Output},
};

const UPLOAD_AUTHORITY: &str = "publishing requires a configured signed index upload authority";
const FOUND: &str = "credential-shaped values found";

fn aws_key() -> String {
	format!("AKIA{}", "ABCDEFGHIJKLMNOP")
}

fn clean_members() -> Vec<(&'static str, String)> {
	vec![
		("demo/__init__.py", "VERSION = \"1.0\"\n".to_owned()),
		("demo-1.0.dist-info/METADATA", "Name: demo\nVersion: 1.0\n".to_owned()),
	]
}

fn leaky_members() -> Vec<(&'static str, String)> {
	vec![
		("demo/__init__.py", "VERSION = \"1.0\"\n".to_owned()),
		("demo/config.py", format!("# settings\nAWS_ACCESS_KEY_ID = \"{}\"\n", aws_key())),
	]
}

struct Fixture {
	scratch: tempfile::TempDir,
}

impl Fixture {
	fn new() -> Self {
		let scratch = tempfile::tempdir().expect("scratch directory");
		for dir in ["project", "data", "config"] {
			fs::create_dir_all(scratch.path().join(dir)).expect("directory");
		}
		Self { scratch }
	}

	fn dir(&self, name: &str) -> PathBuf {
		self.scratch.path().join(name)
	}

	fn wheel(&self, members: &[(&str, String)]) -> PathBuf {
		let bytes = omp_ar::zip::encode(members.iter().map(|(path, text)| (*path, text.as_bytes())))
			.expect("zip bytes");
		let wheel = self.dir("demo-1.0-py3-none-any.whl");
		fs::write(&wheel, bytes).expect("wheel");
		wheel
	}

	fn config(&self, text: &str) {
		fs::write(self.dir("config").join("config.cfg"), text).expect("config.cfg");
	}

	fn publish(&self, wheel: &Path, flags: &[&str]) -> Output {
		Command::new(env!("CARGO_BIN_EXE_omp"))
			.current_dir(self.dir("project"))
			.env("HOME", self.scratch.path())
			.env("OMP_DATA_DIR", self.dir("data"))
			.env("OMP_CONFIG_DIR", self.dir("config"))
			.arg("ext")
			.arg("--project")
			.arg(self.dir("project"))
			.arg("--data-dir")
			.arg(self.dir("data"))
			.arg("publish")
			.arg(wheel)
			.args(flags)
			.output()
			.expect("run omp ext publish")
	}
}

fn stdout(output: &Output) -> String {
	String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
	String::from_utf8_lossy(&output.stderr).into_owned()
}

fn validated(wheel: &Path) -> String {
	let size = fs::metadata(wheel).expect("wheel metadata").len();
	format!("validated {} ({size} bytes)", wheel.display())
}

fn assert_no_credential(output: &Output) {
	let key = aws_key();
	assert!(!stdout(output).contains(&key), "stdout echoed the credential");
	assert!(!stderr(output).contains(&key), "stderr echoed the credential");
}

#[test]
fn no_flag_publish_output_is_unchanged() {
	let fixture = Fixture::new();
	let wheel = fixture.wheel(&leaky_members());

	let dry = fixture.publish(&wheel, &["--dry-run"]);
	assert!(dry.status.success(), "dry run failed: {}", stderr(&dry));
	assert_eq!(stdout(&dry), format!("{}\n", validated(&wheel)));

	let live = fixture.publish(&wheel, &[]);
	assert!(!live.status.success());
	assert_eq!(stdout(&live), format!("{}\n", validated(&wheel)));
	assert!(stderr(&live).contains(UPLOAD_AUTHORITY), "{}", stderr(&live));

	let allow_only = fixture.publish(&wheel, &["--dry-run", "--allow-secrets"]);
	assert!(allow_only.status.success(), "{}", stderr(&allow_only));
	assert_eq!(
		stdout(&allow_only),
		stdout(&dry),
		"--allow-secrets alone starts no scan and changes no output"
	);
}

#[test]
fn scan_reports_under_the_flag() {
	let fixture = Fixture::new();

	let clean = fixture.wheel(&clean_members());
	let report = fixture.publish(&clean, &["--scan-secrets", "--dry-run"]);
	assert!(report.status.success(), "{}", stderr(&report));
	assert_eq!(stdout(&report), format!("{}\nfiles scanned: 2, findings: 0\n", validated(&clean)));

	let leaky = fixture.wheel(&leaky_members());
	let report = fixture.publish(&leaky, &["--scan-secrets", "--dry-run", "--allow-secrets"]);
	assert!(report.status.success(), "{}", stderr(&report));
	assert_eq!(
		stdout(&report),
		format!(
			"{}\nfiles scanned: 2, findings: 1\ndemo/config.py:2: AwsAccessKey\n",
			validated(&leaky)
		)
	);
	assert_no_credential(&report);
}

#[test]
fn finding_fails_publish_unless_allow_secrets() {
	let fixture = Fixture::new();
	let wheel = fixture.wheel(&leaky_members());

	let refused = fixture.publish(&wheel, &["--scan-secrets"]);
	assert!(!refused.status.success());
	let message = stderr(&refused);
	assert!(message.contains(FOUND), "{message}");
	assert!(message.contains("--allow-secrets"), "{message}");
	assert!(!message.contains(UPLOAD_AUTHORITY), "the scan gate comes first: {message}");
	assert!(stdout(&refused).contains("demo/config.py:2: AwsAccessKey"));
	assert_no_credential(&refused);

	let allowed = fixture.publish(&wheel, &["--scan-secrets", "--allow-secrets"]);
	assert!(!allowed.status.success(), "publishing still needs its upload authority");
	let message = stderr(&allowed);
	assert!(message.contains(UPLOAD_AUTHORITY), "{message}");
	assert!(!message.contains(FOUND), "{message}");
	assert!(stdout(&allowed).contains("demo/config.py:2: AwsAccessKey"));
	assert_no_credential(&allowed);
}

#[test]
fn dry_run_reports_without_uploading() {
	let fixture = Fixture::new();
	let wheel = fixture.wheel(&leaky_members());
	let before = fs::read(&wheel).expect("wheel bytes");

	let refused = fixture.publish(&wheel, &["--scan-secrets", "--dry-run"]);
	assert!(!refused.status.success(), "a dry run fails on a finding like a real publish");
	assert!(stdout(&refused).contains("demo/config.py:2: AwsAccessKey"));
	let message = stderr(&refused);
	assert!(message.contains(FOUND), "{message}");
	assert!(!message.contains(UPLOAD_AUTHORITY), "{message}");

	let allowed = fixture.publish(&wheel, &["--scan-secrets", "--dry-run", "--allow-secrets"]);
	assert!(allowed.status.success(), "{}", stderr(&allowed));
	assert!(stdout(&allowed).contains("demo/config.py:2: AwsAccessKey"));
	assert!(!stderr(&allowed).contains(UPLOAD_AUTHORITY));

	assert_eq!(fs::read(&wheel).expect("wheel bytes"), before, "the wheel is only read");
}

#[test]
fn sv_ext_publish_scan_makes_the_scan_the_default() {
	let fixture = Fixture::new();
	fixture.config("sv_ext_publish_scan 1\n");

	let leaky = fixture.wheel(&leaky_members());
	let refused = fixture.publish(&leaky, &["--dry-run"]);
	assert!(!refused.status.success());
	assert!(stdout(&refused).contains("demo/config.py:2: AwsAccessKey"));
	assert!(stderr(&refused).contains(FOUND), "{}", stderr(&refused));

	let clean = fixture.wheel(&clean_members());
	let report = fixture.publish(&clean, &["--dry-run"]);
	assert!(report.status.success(), "{}", stderr(&report));
	assert_eq!(stdout(&report), format!("{}\nfiles scanned: 2, findings: 0\n", validated(&clean)));
}

#[test]
fn an_unreadable_wheel_fails_only_when_scanning() {
	let fixture = Fixture::new();
	let wheel = fixture.dir("demo-1.0-py3-none-any.whl");
	fs::write(&wheel, b"this is not a zip archive").expect("wheel");

	let unscanned = fixture.publish(&wheel, &["--dry-run"]);
	assert!(unscanned.status.success(), "{}", stderr(&unscanned));
	assert_eq!(stdout(&unscanned), format!("{}\n", validated(&wheel)));

	let scanned = fixture.publish(&wheel, &["--scan-secrets", "--dry-run"]);
	assert!(!scanned.status.success(), "an unscannable wheel must not pass the scan");
	assert!(!stdout(&scanned).contains("files scanned"), "{}", stdout(&scanned));
}
