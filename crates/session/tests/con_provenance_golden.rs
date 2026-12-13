//! Golden session journals for convar provenance (`fixtures/journal-con/`).
//!
//! Each `con-*.oms` is one `<meta><con>` write of one writer, pinned as the
//! bytes a resume must read. `con-downgrade-refused.oms` is a journal a newer
//! build wrote with a provenance token this build does not know: opening it
//! refuses the whole session, and the file is left as it was.
use std::{fs, path::PathBuf};

use omp_session::{
	ComponentRegistry, Session, SessionError,
	components::con::{ConProvenance, ConWrite, con_writes},
};

const SCRIPT: &str = include_str!("../../../fixtures/journal-con/con-script.oms");
const CONSOLE: &str = include_str!("../../../fixtures/journal-con/con-console.oms");
const MODEL: &str = include_str!("../../../fixtures/journal-con/con-model.oms");
const UNKNOWN: &str = include_str!("../../../fixtures/journal-con/con-unknown-plain.oms");
const NEWER: &str = include_str!("../../../fixtures/journal-con/con-downgrade-refused.oms");
const ORIGINLESS: &str = include_str!("../../../fixtures/journal-con/con-originless.oms");

/// Copies one golden journal into a scratch directory the caller keeps alive.
fn copy(text: &str) -> (tempfile::TempDir, PathBuf) {
	let directory = tempfile::tempdir().expect("tempdir");
	let path = directory.path().join("golden.oms");
	fs::write(&path, text).expect("copy the golden journal");
	(directory, path)
}

fn resume(path: &PathBuf) -> Session {
	Session::open(path, ComponentRegistry::standard()).expect("the golden journal opens")
}

fn record(session: &Session, name: &str) -> ConWrite {
	con_writes(session.dom())
		.into_iter()
		.find(|write| write.name == name)
		.expect("the golden write is journaled")
}

#[test]
fn a_script_write_resumes_with_script_provenance() {
	let (_directory, path) = copy(SCRIPT);
	let session = resume(&path);
	let write = record(&session, "test::journal_plain");
	assert_eq!(write.provenance(), ConProvenance::Script);
	assert_eq!(write.value.as_str(), "5");
}

#[test]
fn a_console_write_resumes_with_user_provenance() {
	let (_directory, path) = copy(CONSOLE);
	let session = resume(&path);
	let write = record(&session, "test::journal_plain");
	assert_eq!(write.provenance(), ConProvenance::User);
	assert_eq!(write.value.as_str(), "4");
}

#[test]
fn a_model_write_resumes_with_model_provenance() {
	let (_directory, path) = copy(MODEL);
	let session = resume(&path);
	let write = record(&session, "test::journal_model");
	assert_eq!(write.provenance(), ConProvenance::Model);
	assert_eq!(write.value.as_str(), "9");
}

#[test]
fn an_unknown_origin_on_an_ordinary_write_still_resumes() {
	let (_directory, path) = copy(UNKNOWN);
	let session = resume(&path);
	let write = record(&session, "test::journal_plain");
	assert_eq!(write.provenance(), ConProvenance::Unknown);
	assert_eq!(write.value.as_str(), "7");
}

#[test]
fn a_newer_provenance_token_refuses_the_whole_session_untouched() {
	let (_directory, path) = copy(NEWER);
	let Err(error) = Session::open(&path, ComponentRegistry::standard()) else {
		panic!("a journal with a newer provenance token must not resume");
	};
	assert!(
		matches!(
			&error,
			SessionError::UnrecognisedProvenance { name, origin }
				if name.as_str() == "test::journal_model" && origin.as_str() == "session:agent"
		),
		"{error}"
	);
	assert_eq!(fs::read_to_string(&path).expect("read"), NEWER, "a refused journal is untouched");
}

#[test]
fn a_var_without_an_origin_refuses_the_whole_session_untouched() {
	let (_directory, path) = copy(ORIGINLESS);
	let Err(error) = Session::open(&path, ComponentRegistry::standard()) else {
		panic!("a var without an origin must not resume");
	};
	assert!(
		matches!(
			&error,
			SessionError::MissingProvenance { name } if name.as_str() == "test::journal_plain"
		),
		"{error}"
	);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		ORIGINLESS,
		"a refused journal is untouched"
	);
}
