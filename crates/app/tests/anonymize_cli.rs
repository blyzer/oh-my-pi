//! ADR 0057 A2: `omp anonymize` writes the anonymized archive and prints the
//! review note, and the source journal stays byte-identical.

use std::{fs, process::Command};

use omp_ar::Archive;
use omp_session::{ComponentRegistry, Session, anonymize::REVIEW_NOTE};

const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const CANARY: &str = "CANARY-CLI-USER-TEXT";

#[test]
fn anonymize_writes_a_canary_free_archive_and_leaves_the_source_unchanged() {
	let scratch = tempfile::tempdir().expect("scratch directory");
	let project = scratch.path().join("project");
	let data = scratch.path().join("data");
	let config = scratch.path().join("config");
	let out = scratch.path().join("out");
	for dir in [&project, &config, &out] {
		fs::create_dir_all(dir).expect("directory");
	}
	let canonical_project = project.canonicalize().expect("canonical project");
	let sessions = omp_env::project_state::directory(&data, &canonical_project)
		.expect("project state directory")
		.join("sessions");
	fs::create_dir_all(&sessions).expect("sessions directory");
	let journal = sessions.join(format!("{ID}.oms"));
	let mut session = Session::create(&journal, ComponentRegistry::standard()).expect("session");
	session.begin_turn().expect("turn");
	session.user(CANARY, Vec::new()).expect("user message");
	drop(session);
	let source = fs::read(&journal).expect("source journal");

	// A leading `--cwd` is stripped before a non-launch command (`cli.rs`:
	// `strips_leading_launch_options_from_non_launch_commands_only`), so the
	// command reads the project from the process working directory.
	let output = Command::new(env!("CARGO_BIN_EXE_omp"))
		.current_dir(&canonical_project)
		.env("OMP_DATA_DIR", &data)
		.env("OMP_CONFIG_DIR", &config)
		.args(["anonymize", ID, "-o"])
		.arg(&out)
		.output()
		.expect("run omp anonymize");
	assert!(
		output.status.success(),
		"anonymize failed: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	assert_eq!(
		fs::read(&journal).expect("source journal"),
		source,
		"the source journal is byte-identical"
	);

	let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
	assert!(stdout.contains(REVIEW_NOTE), "the review note is printed:\n{stdout}");

	let archive_path = out.join(format!("omp-anonymized-{ID}.zip"));
	let zip = fs::read(&archive_path).expect("archive written");
	let mut archive = Archive::from_bytes(&zip).expect("zip");
	let project_path = canonical_project.to_str().expect("UTF-8 project path");
	for member in ["session.anon.jsonl", "manifest.json"] {
		let text = String::from_utf8(archive.read(member).expect("member")).expect("UTF-8 member");
		for needle in [CANARY, ID, project_path] {
			assert!(!text.contains(needle), "{member} leaked {needle}:\n{text}");
		}
	}
}
