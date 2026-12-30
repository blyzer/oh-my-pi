//! Every place in the omp process that changes a file by its path is known
//! here, with why a confined session cannot use it to get past its write
//! boundary ([`crate::write_boundary`]).
//!
//! The exec sandbox holds the programs of a session and no code of omp itself.
//! So a tool that writes with `std::fs` is held by nothing, and no other test
//! would notice. `omp_tools::roster::stays_in_sandbox` makes a new tool family
//! answer whether the sandbox bounds it; this makes its author look at how.

use std::{collections::BTreeMap, fs, path::Path};

/// What changes a file, a directory or a database by a path. Handles that were
/// opened before (`Dir` of `cap-std`, `openat`) are not in the list: there the
/// question is how the handle was opened.
const WRITES: &[&str] = &[
	"fs::write(",
	"fs::rename(",
	"fs::create_dir(",
	"fs::create_dir_all(",
	"fs::remove_file(",
	"fs::remove_dir(",
	"fs::remove_dir_all(",
	"fs::copy(",
	"fs::hard_link(",
	"fs::set_permissions(",
	"fs::symlink(",
	"File::create(",
	"File::create_new(",
	"File::options(",
	"OpenOptions::new(",
	"DirBuilder::new(",
	"process_files::copy(",
	"atomic::commit",
	"replace_file_atomically(",
	"atomic_replace(",
	".persist(",
	"Connection::open(",
	"Connection::open_with_flags(",
];

/// These ask the session's boundary first, and write by a path only where there
/// is none. Before you add a place here, write a test beside
/// `confined_writes_tests` that swaps a directory above the file for a link.
const ASKS_THE_BOUNDARY: &[(&str, usize)] = &[
	("envd/src/docserver/fs.rs", 2),
	("envd/src/media_devices.rs", 3),
	("envd/src/tool_document.rs", 6),
	("envd/src/tool_read_sources.rs", 6),
	("envd/src/workspace/operations.rs", 27),
	("tools/src/ast_edit.rs", 12),
	("tools/src/edit/observer.rs", 2),
	("tools/src/read/sqlite.rs", 2),
];

/// These write omp's own files, below its state directory or in a new directory
/// for temporary files, under names that no tool call chooses. The sandbox
/// keeps every command out of them, so no command can put a link in their way.
const OWN_FILES: &[(&str, usize)] = &[
	("envd/src/blobs.rs", 6),
	("envd/src/exec.rs", 1),
	// A fixture of its tests.
	("envd/src/exec_sandbox.rs", 5),
	("envd/src/host_info.rs", 1),
	("envd/src/presence.rs", 4),
	("envd/src/process_log.rs", 14),
	("envd/src/process_store.rs", 10),
	("envd/src/recovery.rs", 2),
	("envd/src/resource_materializer.rs", 15),
	("envd/src/sandbox_proxy.rs", 1),
	("envd/src/schedules.rs", 2),
	("envd/src/server/session.rs", 11),
	("envd/src/tool_ast_grep.rs", 5),
	("envd/src/tool_url/local.rs", 6),
	// Reads a document in memory.
	("tools/src/read/markit/xls.rs", 1),
];

/// No confined session runs these: the tool is not in its roster
/// (`stays_in_sandbox`), it refuses extensions, MCP, language and debug
/// servers, and it is never a daemon.
const NOT_CONFINED: &[(&str, usize)] = &[
	("envd/src/browser_relay.rs", 2),
	("envd/src/docserver/daemon.rs", 6),
	("envd/src/docserver/dap_protocol.rs", 1),
	("envd/src/docserver/dap_session.rs", 2),
	("envd/src/eval/process.rs", 3),
	("envd/src/ext_git.rs", 7),
	("envd/src/exthost/backends.rs", 6),
	("envd/src/forge_worktree.rs", 4),
	// In `.git`, which is closed to every session, before the first process of a
	// workflow phase and after its last. The phase itself cannot call it.
	("envd/src/git_access.rs", 7),
	("envd/src/managed_skills.rs", 11),
	("envd/src/mcp/config/config_store.rs", 8),
	("envd/src/mcp/smithery.rs", 6),
	("envd/src/media_tts.rs", 1),
	("envd/src/placement.rs", 2),
	// Tests.
	("envd/src/plan_writes.rs", 8),
	("envd/src/security_scan.rs", 4),
	("envd/src/security_scan/store.rs", 5),
	("envd/src/server/identity.rs", 2),
	("envd/src/server/runtime.rs", 3),
	("envd/src/site.rs", 13),
	("envd/src/vault.rs", 4),
	("envd/src/verification.rs", 9),
	("envd/src/windows.rs", 1),
	("envd/src/worker_process.rs", 2),
];

/// The lines of `source` before its tests, without comments.
fn code(source: &str) -> Vec<&str> {
	let lines = source.lines().collect::<Vec<_>>();
	let tests = lines.iter().enumerate().position(|(index, line)| {
		line.starts_with("#[cfg(")
			&& line.contains("test")
			&& lines[index + 1..]
				.iter()
				.find(|line| !line.starts_with("#["))
				.is_some_and(|line| line.contains("mod ") && line.ends_with('{'))
	});
	lines[..tests.unwrap_or(lines.len())]
		.iter()
		.copied()
		.filter(|line| !line.trim_start().starts_with("//"))
		.collect()
}

fn count(source: &str) -> usize {
	code(source)
		.iter()
		.map(|line| {
			WRITES
				.iter()
				.map(|write| line.matches(write).count())
				.sum::<usize>()
		})
		.sum()
}

fn collect(crates: &Path, directory: &Path, found: &mut BTreeMap<String, usize>) {
	for entry in fs::read_dir(directory).expect("source directory") {
		let path = entry.expect("source entry").path();
		let name = path.file_name().expect("name").to_string_lossy();
		if path.is_dir() {
			if name != "tests" {
				collect(crates, &path, found);
			}
		} else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
			let writes = count(&fs::read_to_string(&path).expect("source"));
			if writes != 0 {
				let name = path.strip_prefix(crates).expect("below the crates");
				found.insert(name.to_string_lossy().replace('\\', "/"), writes);
			}
		}
	}
}

#[test]
fn every_write_by_path_is_accounted_for() {
	let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.expect("crates directory");
	let mut found = BTreeMap::new();
	for source in ["tools/src", "envd/src"] {
		collect(crates, &crates.join(source), &mut found);
	}
	let known = [ASKS_THE_BOUNDARY, OWN_FILES, NOT_CONFINED]
		.concat()
		.into_iter()
		.map(|(name, writes)| (name.to_owned(), writes))
		.collect::<BTreeMap<_, _>>();
	let changed = found
		.iter()
		.filter(|(name, writes)| known.get(*name) != Some(writes))
		.map(|(name, writes)| format!("{name}: {writes}, known: {:?}", known.get(name)))
		.chain(
			known
				.keys()
				.filter(|name| !found.contains_key(*name))
				.map(|name| format!("{name}: none any more")),
		)
		.collect::<Vec<_>>();
	assert!(
		changed.is_empty(),
		"the places that write by a path changed. Can a confined session reach the new one? Then it \
		 must ask `WriteBoundary` (a tool: `DirectWrites`). Then update the list it belongs to:\n{}",
		changed.join("\n")
	);
}

/// The document server judges what it opened, in one place. A change that opens
/// its directory another way would go by a path again.
#[test]
fn the_document_server_opens_what_it_changes_in_one_place() {
	let source = include_str!("docserver/fs.rs");
	let opens = code(source)
		.into_iter()
		.filter(|line| line.contains("self.open_parent("))
		.count();
	assert_eq!(opens, 2, "only `stable_read` and `open_write_parent` call `open_parent`");
}

/// The control: the count sees a write, and neither a comment nor a test.
#[test]
fn a_new_write_is_counted() {
	let source = "fn save() {\n\tfs::write(path, text);\n\t// fs::write(path, \
	              text);\n}\n#[cfg(test)]\nmod tests {\n\tfs::write(path, text);\n}\n";
	assert_eq!(count(source), 1);
	assert_eq!(count(&format!("fn other() {{ fs::rename(a, b); }}\n{source}")), 2);
}
