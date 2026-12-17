//! Drift guard for the wiring claims in ADR 0023 ("Status in omp").
//!
//! The ADR says speech rewriting and subagent description are the tiny-role
//! chores with a production caller, and that `message_preproc` is kept
//! deliberately caller-less. Each claim is checked against the source tree, so
//! a caller gained or lost fails here and the ADR, STATUS.md and this list move
//! together.

use std::{
	fs,
	path::{Path, PathBuf},
};

/// Module the ADR names as present and caller-less.
const UNWIRED_MODULE: &str = "message_preproc";
/// Its public items; any mention outside the module means it gained a caller.
const UNWIRED_SYMBOLS: &[&str] = &[
	"preprocess_tiny_message",
	"format_title_user_message",
	"TitleConversationTurn",
	"format_title_conversation_context",
	"is_preformatted_chat_context",
	"strip_chat_scaffolding",
];
/// The one declaration of the module; it is not a caller.
const MODULE_DECL: &str = "pub mod message_preproc;";
const THIS_FILE: &str = "adr0023_wiring_drift.rs";

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
	for entry in fs::read_dir(dir).unwrap() {
		let path = entry.unwrap().path();
		if path.is_dir() {
			if path.file_name().is_some_and(|name| name != "target") {
				rust_sources(&path, out);
			}
		} else if path.extension().is_some_and(|ext| ext == "rs") {
			out.push(path);
		}
	}
}

fn workspace_sources() -> Vec<PathBuf> {
	let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
	let mut out = Vec::new();
	rust_sources(&crates, &mut out);
	out.retain(|path| !path.ends_with(THIS_FILE) && !path.ends_with("message_preproc.rs"));
	out
}

#[test]
fn message_preproc_stays_without_a_caller() {
	let mut callers = Vec::new();
	for path in workspace_sources() {
		let Ok(text) = fs::read_to_string(&path) else {
			continue;
		};
		for (index, line) in text.lines().enumerate() {
			let mentions = line.contains(UNWIRED_MODULE)
				|| UNWIRED_SYMBOLS.iter().any(|symbol| line.contains(symbol));
			if mentions && line.trim() != MODULE_DECL {
				callers.push(format!("{}:{}: {}", path.display(), index + 1, line.trim()));
			}
		}
	}
	assert!(
		callers.is_empty(),
		"ADR 0023 lists message_preproc as caller-less, but it gained a caller; update the ADR's \
		 Status in omp, STATUS.md and UNWIRED_* here:\n{}",
		callers.join("\n")
	);
}

#[test]
fn speech_rewriting_keeps_its_production_caller() {
	let mut callers = 0;
	for path in workspace_sources() {
		let in_tests = path.components().any(|part| part.as_os_str() == "tests");
		if in_tests {
			continue;
		}
		let text = fs::read_to_string(&path).unwrap_or_default();
		callers += text.matches(".speech_rewriter()").count();
	}
	assert!(
		callers > 0,
		"ADR 0023 says speech rewriting is the only tiny-role chore with a production caller, but \
		 nothing calls .speech_rewriter() any more; update the ADR's Status in omp and STATUS.md"
	);
}

#[test]
fn subagent_description_keeps_its_production_caller() {
	let mut callers = 0;
	for path in workspace_sources() {
		// The chore's own module defines `describe_assignment`; only a caller
		// outside it, and outside test code, counts.
		let defining_or_test = path
			.components()
			.any(|part| part.as_os_str() == "tests" || part.as_os_str() == "chores");
		if defining_or_test {
			continue;
		}
		let text = fs::read_to_string(&path).unwrap_or_default();
		callers += text.matches("describe_assignment(").count();
	}
	assert!(
		callers > 0,
		"ADR 0023 says subagent description is a tiny-role chore with a production caller, but \
		 nothing calls describe_assignment( any more; update the ADR's Status in omp and STATUS.md"
	);
}
