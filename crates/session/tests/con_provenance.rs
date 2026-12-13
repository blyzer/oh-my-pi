//! The journal's `<meta><con>` provenance tokens (ADR 0072 D2; option A2 of
//! `docs/research/journal-convar-provenance.md`). Typed tokens round-trip; a
//! record without a recognised token reads as unknown provenance; a token
//! from a newer build refuses the session on resume, and no
//! layer label is ever read as an actor.

use omp_core::Str;
use omp_session::{
	ComponentRegistry, Session, SessionError,
	components::con::{ConProvenance, ConWrite, con_write_txn, con_writes},
};

fn open(path: &std::path::Path) -> Session {
	if path.exists() {
		Session::open(path, ComponentRegistry::standard()).expect("session opens")
	} else {
		Session::create(path, ComponentRegistry::standard()).expect("session creates")
	}
}

/// Writes one `<con><var>` record the way a given writer did.
fn write(session: &mut Session, name: &str, value: &str, origin: &str) {
	let record =
		ConWrite { name: Str::new(name), value: Str::new(value), origin: Str::new(origin) };
	let cause = session.head().expect("head");
	let txn = con_write_txn(session.dom(), cause, &record).expect("con write");
	session.patch(txn).expect("patch");
}

fn provenance(session: &Session, name: &str) -> ConProvenance {
	con_writes(session.dom())
		.into_iter()
		.find(|record| record.name == name)
		.expect("the record is journaled")
		.provenance()
}

#[test]
fn typed_tokens_round_trip_as_their_provenance() {
	let directory = tempfile::tempdir().expect("tempdir");
	let path = directory.path().join("typed.oms");
	let mut session = open(&path);
	write(&mut session, "a", "1", ConProvenance::User.origin_token());
	write(&mut session, "b", "2", ConProvenance::Script.origin_token());
	write(&mut session, "c", "3", ConProvenance::Model.origin_token());
	drop(session);

	let reopened = open(&path);
	assert_eq!(provenance(&reopened, "a"), ConProvenance::User);
	assert_eq!(provenance(&reopened, "b"), ConProvenance::Script);
	assert_eq!(provenance(&reopened, "c"), ConProvenance::Model);
	let origins: Vec<_> = con_writes(reopened.dom())
		.into_iter()
		.map(|record| record.origin.to_string())
		.collect();
	assert_eq!(origins, ["session:user", "session:script", "session:model"]);
}

#[test]
fn legacy_session_origin_reads_as_unknown() {
	let directory = tempfile::tempdir().expect("tempdir");
	let path = directory.path().join("legacy.oms");
	let mut session = open(&path);
	write(&mut session, "ai_thinking", "low", "session");
	drop(session);

	let reopened = open(&path);
	assert_eq!(provenance(&reopened, "ai_thinking"), ConProvenance::Unknown);
}

#[test]
fn director_origin_reads_as_unknown() {
	let directory = tempfile::tempdir().expect("tempdir");
	let path = directory.path().join("director.oms");
	let mut session = open(&path);
	write(&mut session, "ai_thinking", "low", "director");
	drop(session);

	let reopened = open(&path);
	assert_eq!(provenance(&reopened, "ai_thinking"), ConProvenance::Unknown);
}

/// A journal a newer build wrote carries a token this build does not know.
/// Resuming refuses the whole session: nothing is replayed with provenance
/// this build cannot read.
#[test]
fn unrecognised_tokens_refuse_the_session_on_resume() {
	let directory = tempfile::tempdir().expect("tempdir");
	for (index, origin) in
		["session:admin", "Session:User", "session:user ", "session:model:extra", ""]
			.into_iter()
			.enumerate()
	{
		let path = directory.path().join(format!("unknown-{index}.oms"));
		let mut session = open(&path);
		write(&mut session, "a", "1", origin);
		drop(session);
		let before = std::fs::read(&path).expect("read journal");

		let Err(error) = Session::open(&path, ComponentRegistry::standard()) else {
			panic!("{origin:?} must refuse the session");
		};
		assert!(matches!(error, SessionError::UnrecognisedProvenance { .. }), "{origin:?}: {error}");
		assert_eq!(
			std::fs::read(&path).expect("read journal"),
			before,
			"{origin:?}: a refused resume must leave the journal byte-identical"
		);
	}
}

/// An older writer rewrites a value with the legacy layer label: the record's
/// provenance falls to unknown, so a stale actor is never read back.
#[test]
fn an_older_writer_rewrite_resets_provenance_to_unknown() {
	let directory = tempfile::tempdir().expect("tempdir");
	let path = directory.path().join("rewrite.oms");
	let mut session = open(&path);
	write(&mut session, "ai_model", "a/model", ConProvenance::Model.origin_token());
	write(&mut session, "ai_model", "b/model", "session");
	drop(session);

	let reopened = open(&path);
	let record = con_writes(reopened.dom())
		.into_iter()
		.find(|record| record.name == "ai_model")
		.expect("journaled");
	assert_eq!(record.value, "b/model");
	assert_eq!(record.provenance(), ConProvenance::Unknown);
}

#[test]
fn every_provenance_token_round_trips_through_the_grammar() {
	for provenance in [ConProvenance::User, ConProvenance::Script, ConProvenance::Model] {
		assert_eq!(ConProvenance::from_origin(provenance.origin_token()), provenance);
	}
	assert_eq!(ConProvenance::Unknown.origin_token(), "session");
	assert_eq!(ConProvenance::from_origin("session"), ConProvenance::Unknown);
}
