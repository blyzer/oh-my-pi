//! Anonymized session export (ADR 0057 D3, slice A2).
//!
//! One path serves `omp anonymize` and, in a later slice, the chat `/dump anon`
//! service. [`export_session`] reads a journal with [`Journal::scan`], which is
//! read-only and takes no writer lock, so a live session can be exported and
//! no file of the session is touched. It runs the rule-based [`Anonymizer`]
//! over the committed entries and returns a zip with two members:
//! [`JOURNAL_MEMBER`] and [`MANIFEST_MEMBER`]. The zip is not a resumable
//! journal. It carries no log, profile, setting or system fact, and it never
//! goes through the diagnostics bundle (`create_bundle`).
//!
//! The redaction is rule-based, not a guarantee. The manifest carries
//! [`REVIEW_NOTE`], and the caller shows it to the user.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use omp_journal::{Entry, Journal, JournalError};
use omp_session::anonymize::{Anonymizer, REVIEW_NOTE, size_class};
use serde_json::{Value, json};

use crate::{
	consult::{self, ConsultError},
	sessions::SessionIndex,
};

/// Zip member that holds one anonymized entry per line.
pub const JOURNAL_MEMBER: &str = "session.anon.jsonl";
/// Zip member that holds the manifest.
pub const MANIFEST_MEMBER: &str = "manifest.json";

/// Why a session could not be exported.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
	/// The selector did not name one session under the sessions directory.
	#[error(transparent)]
	Source(#[from] ConsultError),
	/// The sessions directory holds no session journal.
	#[error("no session journal in `{dir}`")]
	NoSession {
		/// The searched directory.
		dir: PathBuf,
	},
	/// The journal could not be read.
	#[error("session journal could not be read")]
	Journal(#[from] JournalError),
	/// The archive could not be built.
	#[error("anonymized archive could not be built")]
	Archive(#[from] omp_ar::Error),
	/// A filesystem operation failed.
	#[error("session directory could not be read")]
	Io(#[from] io::Error),
}

/// Resolves `selector` to one session journal under `sessions_dir`.
///
/// A token with no path separator and no `.` is a session id or an id prefix
/// of at least [`consult::MIN_PREFIX_LEN`] characters, matched as
/// [`consult::resolve_source`] matches it. Anything else is a path that must
/// lie under `sessions_dir`. No selector names the most recently modified
/// journal.
///
/// Unlike [`consult::resolve_source`], this accepts a session that another
/// process has open: [`Journal::scan`] reads only the committed prefix, without
/// the writer lock, and no saved model is needed. Nothing is created, locked or
/// repaired.
///
/// # Errors
///
/// Returns the first refusal: an empty selector, an unknown, ambiguous or too
/// short id, a path outside `sessions_dir`, a v1 `.jsonl` transcript, or a
/// missing or empty sessions directory.
pub fn resolve_session(
	sessions_dir: &Path,
	selector: Option<&str>,
) -> Result<PathBuf, ExportError> {
	let root = fs::canonicalize(sessions_dir).map_err(|error| match error.kind() {
		io::ErrorKind::NotFound => ExportError::NoSession { dir: sessions_dir.to_path_buf() },
		_ => ExportError::Io(error),
	})?;
	let path = match selector.map(str::trim) {
		None => newest(&root)?,
		Some("") => return Err(ConsultError::EmptySelector.into()),
		Some(selector) if selector.contains(['/', '\\']) || selector.contains('.') => {
			consult::confine(&root, selector)?
		},
		Some(selector) => consult::by_id(&root, selector)?,
	};
	if path.extension().and_then(|value| value.to_str()) == Some("jsonl") {
		return Err(ConsultError::ForeignTranscript { path }.into());
	}
	Ok(path)
}

/// The most recently modified session under `root`.
///
/// It reads the same [`SessionIndex`] an id selector does, so the default
/// export and `omp anonymize <id>` agree on what a session is: nested
/// directories count and a file the index cannot read does not.
fn newest(root: &Path) -> Result<PathBuf, ExportError> {
	let index = SessionIndex::open(root)?;
	let session = index
		.list()
		.into_iter()
		.next()
		.ok_or_else(|| ExportError::NoSession { dir: root.to_path_buf() })?;
	Ok(consult::confine(root, &session.path.to_string_lossy())?)
}

/// The built-in names the anonymizer keeps: the tool roster, and the embedded
/// model catalog's provider, route and model names.
///
/// Nothing read from a session, a setting or the user is in the list.
#[must_use]
pub fn builtin_names() -> Vec<String> {
	let catalog = omp_catalog::snapshot::Catalog::embedded();
	omp_tools::roster::ROSTER
		.iter()
		.map(|entry| entry.name)
		.chain(
			catalog
				.providers()
				.iter()
				.map(|provider| provider.id.as_str()),
		)
		.chain(catalog.routes().iter().map(|route| route.id.as_str()))
		.chain(catalog.models().iter().map(|model| model.key.as_str()))
		.map(str::to_owned)
		.collect()
}

/// Reads `journal` with [`Journal::scan`] and returns the anonymized archive.
///
/// The built-in roster is [`builtin_names`]. The journal is only read: no
/// lock, sidecar, repair or write.
///
/// # Errors
///
/// Returns [`ExportError::Journal`] when the journal cannot be read, and
/// [`ExportError::Archive`] when the archive cannot be built.
pub fn export_session(journal: &Path) -> Result<Vec<u8>, ExportError> {
	let entries = Journal::scan(journal)?;
	export_entries(&entries, &mut Anonymizer::new(builtin_names()))
}

/// Anonymizes already scanned `entries` into the archive.
///
/// The manifest names the power-of-two size class of the entry count, as the
/// anonymizer's text markers do, and never the exact count.
///
/// # Errors
///
/// Returns [`ExportError::Archive`] when the archive cannot be built.
pub fn export_entries(
	entries: &[Entry],
	anonymizer: &mut Anonymizer,
) -> Result<Vec<u8>, ExportError> {
	let journal = anonymizer.journal(entries);
	let manifest = format!("{:#}\n", manifest(entries.len()));
	let members = [(JOURNAL_MEMBER, journal.as_bytes()), (MANIFEST_MEMBER, manifest.as_bytes())];
	Ok(omp_ar::zip::encode(members)?)
}

fn manifest(entries: usize) -> Value {
	json!({
		 "format": "omp-anonymized-session",
		 "version": 1,
		 "tool": "omp",
		 "tool_version": env!("CARGO_PKG_VERSION"),
		 "entries_at_most": size_class(entries, 1),
		 "note": REVIEW_NOTE,
	})
}

#[cfg(test)]
mod tests {
	use std::{
		collections::BTreeMap,
		fs,
		path::Path,
		time::{Duration, SystemTime},
	};

	use omp_ar::Archive;
	use omp_core::Str;
	use omp_journal::{EntryDraft, EntryId, Journal, Kind, KindName};
	use omp_session::anonymize::REVIEW_NOTE;
	use serde_json::{Value, json};
	use tempfile::tempdir;

	use super::{ExportError, JOURNAL_MEMBER, MANIFEST_MEMBER, export_session, resolve_session};
	use crate::consult::ConsultError;

	const ID: &str = "01JABCDEFGHJKMNPQRSTVWXYZ0";
	const OTHER: &str = "01JBBBBBBBBBBBBBBBBBBBBBBB";
	const PATH: &str = "/Users/alice/work/payroll/secret.rs";

	fn blob() -> String {
		"ab".repeat(32)
	}

	fn draft(
		kind: KindName,
		by: Option<EntryId>,
		prior: Option<EntryId>,
		label: Option<&str>,
		data: &Value,
	) -> EntryDraft {
		EntryDraft {
			kind: Kind::known(kind),
			by,
			prior,
			label: label.map(Str::new),
			data: Str::new(data.to_string().as_str()),
		}
	}

	/// The ADR 0057 canary entries after the genesis: a username-bearing path
	/// in a tool argument, a shell command and a file mention, a file body, a
	/// label, user and assistant text, a compaction summary, an IRC body, an
	/// attachment with a known blob hash, a custom node prop and an unknown
	/// payload.
	fn canary_entries(boundary: &str) -> Vec<(KindName, Option<&'static str>, Value)> {
		let blob = blob();
		let file_body = format!("<file path=\"{PATH}\">\nCANARY-FILE-BODY\n</file>");
		vec![
			(
				KindName::MsgUser,
				Some("CANARY-LABEL"),
				json!({
					 "text": "CANARY-USER-TEXT",
					 "attachments": [{ "h": blob.as_str(), "n": 5, "mime": "image/png" }],
				}),
			),
			(
				KindName::ToolCall,
				None,
				json!({ "name": "read", "rev": 1, "call_id": "c1", "i": "read the payroll", "args": { "path": PATH } }),
			),
			(
				KindName::ToolCall,
				None,
				json!({ "name": "bash", "rev": 1, "call_id": "c2", "args": { "command": format!("cat {PATH}") } }),
			),
			(
				KindName::ToolResult,
				None,
				json!({ "outcome": { "content": "CANARY-TOOL-OUTPUT", "path": PATH, "status": "ok" } }),
			),
			(
				KindName::Stream,
				None,
				json!({ "sid": 1, "op": "append", "node": 4, "prop": "text", "text": "CANARY-STREAM" }),
			),
			(
				KindName::Patch,
				Some("file.mention"),
				json!({ "ops": [["ins", 1, null, {
                    "tag": "user",
                    "props": [
                        ["file_mention", true],
                        ["data", { "files": [{
                            "path": PATH,
                            "content": "CANARY-FILE-BODY",
                            "state": "lines",
                            "line_count": 1,
                        }] }],
                    ],
                    "content": file_body,
                }]] }),
			),
			(
				KindName::Patch,
				None,
				json!({ "ops": [["ins", 1, null, {
                    "tag": "notice",
                    "props": [["data", {
                        "direction": "incoming",
                        "from": "alice",
                        "body": "CANARY-IRC",
                        "timestamp_ms": 5,
                    }]],
                }]] }),
			),
			(
				KindName::Patch,
				None,
				json!({ "ops": [
                    ["set", 2, "CANARY-CUSTOM-KEY", "CANARY-CUSTOM-VALUE"],
                    ["set", 2, "data", { "unknown": "CANARY-PAYLOAD" }],
                ] }),
			),
			(
				KindName::Compaction,
				None,
				json!({
					 "summary": { "h": blob.as_str(), "n": 9 },
					 "boundary": boundary,
					 "warning": "CANARY-COMPACTION",
				}),
			),
		]
	}

	/// Writes the canary journal and returns the id of every entry in it.
	fn write_canary_journal(path: &Path) -> Vec<String> {
		let mut journal = Journal::create(path).expect("create");
		let genesis = journal
			.append(draft(
				KindName::Journal,
				None,
				None,
				None,
				&json!({ "version": 1, "cwd": "/Users/alice/work/payroll", "created": "2026-12-03T10:00:00Z" }),
			))
			.expect("genesis");
		let mut ids = vec![genesis.id.to_string()];
		let mut last = genesis.id;
		for (kind, label, data) in canary_entries(&genesis.id.to_string()) {
			let entry = journal
				.append(draft(kind, Some(genesis.id), Some(last), label, &data))
				.expect("append");
			last = entry.id;
			ids.push(entry.id.to_string());
		}
		ids
	}

	fn members(zip: &[u8]) -> (String, Value) {
		let mut archive = Archive::from_bytes(zip).expect("zip");
		assert_eq!(archive.entries().count(), 2, "the zip holds the journal and the manifest");
		let journal =
			String::from_utf8(archive.read(JOURNAL_MEMBER).expect("journal")).expect("UTF-8");
		let manifest = serde_json::from_slice(&archive.read(MANIFEST_MEMBER).expect("manifest"))
			.expect("manifest JSON");
		(journal, manifest)
	}

	fn listing(dir: &Path) -> BTreeMap<String, (u64, SystemTime)> {
		fs::read_dir(dir)
			.expect("read_dir")
			.map(|entry| {
				let entry = entry.expect("entry");
				let meta = entry.metadata().expect("meta");
				(
					entry.file_name().to_string_lossy().into_owned(),
					(meta.len(), meta.modified().expect("mtime")),
				)
			})
			.collect()
	}

	fn stamp(path: &Path, seconds: u64) {
		fs::File::options()
			.write(true)
			.open(path)
			.expect("open")
			.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
			.expect("set mtime");
	}

	#[test]
	fn the_archive_is_one_anonymized_line_per_entry_and_a_manifest() {
		let dir = tempdir().expect("dir");
		let path = dir.path().join(format!("{ID}.oms"));
		write_canary_journal(&path);
		let expected = Journal::scan(&path).expect("scan").len();
		let (journal, manifest) = members(&export_session(&path).expect("export"));
		assert_eq!(journal.lines().count(), expected);
		for line in journal.lines() {
			serde_json::from_str::<Value>(line).expect("every line is JSON");
		}
		assert_eq!(manifest["format"], "omp-anonymized-session");
		assert_eq!(manifest["tool_version"], env!("CARGO_PKG_VERSION"));
		assert_eq!(manifest["note"], REVIEW_NOTE);
		// The manifest names the size class of the count, never the count.
		assert_eq!(manifest["entries_at_most"].as_u64(), Some(expected.next_power_of_two() as u64));
	}

	#[test]
	fn no_canary_survives_in_any_member() {
		let dir = tempdir().expect("dir");
		let path = dir.path().join(format!("{ID}.oms"));
		let ids = write_canary_journal(&path);
		let zip = export_session(&path).expect("export");
		let mut archive = Archive::from_bytes(&zip).expect("zip");
		let blob = blob();
		let mut needles = vec![
			"CANARY",
			"alice",
			"Users",
			"work",
			"payroll",
			"secret",
			"2026-12-03",
			"timestamp_ms",
			blob.as_str(),
		];
		needles.extend(ids.iter().map(String::as_str));
		for member in [JOURNAL_MEMBER, MANIFEST_MEMBER] {
			let text = String::from_utf8(archive.read(member).expect("member")).expect("UTF-8");
			for needle in &needles {
				assert!(!text.contains(needle), "{needle} survived in {member}:\n{text}");
			}
		}
	}

	#[test]
	fn the_source_session_is_left_byte_for_byte_unchanged() {
		let dir = tempdir().expect("dir");
		let path = dir.path().join(format!("{ID}.oms"));
		write_canary_journal(&path);
		let bytes = fs::read(&path).expect("read");
		let before = listing(dir.path());
		export_session(&path).expect("export");
		export_session(&path).expect("export again");
		assert_eq!(fs::read(&path).expect("read"), bytes);
		assert_eq!(listing(dir.path()), before, "no file was created, truncated or touched");
	}

	#[test]
	fn a_session_held_by_a_writer_still_exports() {
		let dir = tempdir().expect("dir");
		let path = dir.path().join(format!("{ID}.oms"));
		write_canary_journal(&path);
		let expected = Journal::scan(&path).expect("scan").len();
		let (writer, _entries) = Journal::open(&path).expect("writer");
		assert!(Journal::is_live(&path).expect("probe"), "the writer holds the journal");
		let bytes = fs::read(&path).expect("read");
		let zip = export_session(&path).expect("live export");
		assert_eq!(members(&zip).0.lines().count(), expected);
		assert_eq!(fs::read(&path).expect("read"), bytes);
		drop(writer);
	}

	#[test]
	fn resolves_an_id_a_prefix_a_path_and_the_newest_session() {
		let dir = tempdir().expect("dir");
		let older = dir.path().join(format!("{ID}.oms"));
		let newer = dir.path().join(format!("{OTHER}.oms"));
		write_canary_journal(&older);
		write_canary_journal(&newer);
		stamp(&older, 1_000);
		stamp(&newer, 2_000);
		let older = fs::canonicalize(older).expect("canonical");
		let newer = fs::canonicalize(newer).expect("canonical");
		assert_eq!(resolve_session(dir.path(), Some(ID)).expect("id"), older);
		assert_eq!(resolve_session(dir.path(), Some(&ID[..8])).expect("prefix"), older);
		let by_file_name = format!("{ID}.oms");
		assert_eq!(resolve_session(dir.path(), Some(by_file_name.as_str())).expect("path"), older);
		assert_eq!(resolve_session(dir.path(), None).expect("newest"), newer);
	}

	#[test]
	fn the_default_session_is_the_newest_the_index_lists() {
		let dir = tempdir().expect("dir");
		let top = dir.path().join(format!("{ID}.oms"));
		let nested_dir = dir.path().join("project");
		fs::create_dir(&nested_dir).expect("nested dir");
		let nested = nested_dir.join(format!("{OTHER}.oms"));
		let junk = dir.path().join("not-a-session.oms");
		write_canary_journal(&top);
		write_canary_journal(&nested);
		fs::write(&junk, b"not a journal").expect("junk");
		stamp(&top, 1_000);
		stamp(&nested, 2_000);
		stamp(&junk, 3_000);
		let nested = fs::canonicalize(nested).expect("canonical");
		assert_eq!(resolve_session(dir.path(), None).expect("newest"), nested);
	}

	#[test]
	fn refuses_outside_paths_transcripts_blank_selectors_and_a_missing_directory() {
		let root = tempdir().expect("root");
		let sessions = root.path().join("sessions");
		let outside = root.path().join("outside");
		fs::create_dir_all(&sessions).expect("sessions");
		fs::create_dir_all(&outside).expect("outside");
		write_canary_journal(&outside.join(format!("{ID}.oms")));
		fs::write(sessions.join("old.jsonl"), b"{}\n").expect("transcript");
		let escape = format!("../outside/{ID}.oms");
		let error = resolve_session(&sessions, Some(escape.as_str())).expect_err("outside");
		assert!(
			matches!(error, ExportError::Source(ConsultError::OutsideSessions { .. })),
			"{error:?}"
		);
		let error = resolve_session(&sessions, Some("old.jsonl")).expect_err("transcript");
		assert!(
			matches!(error, ExportError::Source(ConsultError::ForeignTranscript { .. })),
			"{error:?}"
		);
		let error = resolve_session(&sessions, Some("  ")).expect_err("blank");
		assert!(matches!(error, ExportError::Source(ConsultError::EmptySelector)), "{error:?}");
		let error = resolve_session(&sessions, None).expect_err("no journal");
		assert!(matches!(error, ExportError::NoSession { .. }), "{error:?}");
		let error = resolve_session(&root.path().join("missing"), None).expect_err("no directory");
		assert!(matches!(error, ExportError::NoSession { .. }), "{error:?}");
	}
}
