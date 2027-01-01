//! The read, grep and glob adapters must not hand out what procfs keeps for a
//! process. A child carries a marker in its environment, and failures name only
//! the spelling that leaked, so no real environment is ever printed.

use std::{
	fs::{self, File},
	os::{fd::AsRawFd as _, unix::fs::symlink},
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use bytes::Bytes;
use omp_core::{Str, sf};
use omp_tools::{
	edit::{EditDocuments as _, FormatPolicy, PrepareRequest},
	glob,
	grep::{self, SearchRoot, SearchRootKind, WorkspaceSearch as _},
	read::{ReadLease as _, ReadSources as _, resolver::ResolverTable},
	write::{PlainWriteRequest, SpecialWriteControl, WriteDocuments as _},
};
use tokio::io::duplex;
use tokio_util::sync::CancellationToken;

use crate::{
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	document_cache::project_document_cache,
	tool_read_sources::ReadSourceAdapter,
	tool_search::WorkspaceSearchAdapter,
	workspace::WorkspaceHost,
};

const MARKER: &str = "omp-process-file-marker-5c1e";
const REFUSAL: &str = "belongs to a running process and can expose its memory or environment";

/// A process whose environment holds [`MARKER`], killed when dropped.
struct MarkedChild(Child);

impl MarkedChild {
	fn spawn() -> Self {
		let child = Command::new("sleep")
			.arg("600")
			.env("OMP_PROCESS_FILE_MARKER", MARKER)
			.stdin(Stdio::null())
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.spawn()
			.expect("marked child");
		let marked = Self(child);
		// Without this the tests below would pass on a runner that hides the child.
		// `spawn` returns while the kernel still sets up the new program, and until
		// it has, the file is empty.
		let environ = marked.directory().join("environ");
		let deadline = Instant::now() + Duration::from_secs(10);
		while !contains_marker(&fs::read(&environ).expect("child environment")) {
			assert!(Instant::now() < deadline, "the marker must be in the child's environment");
			thread::sleep(Duration::from_millis(1));
		}
		marked
	}

	fn directory(&self) -> PathBuf {
		PathBuf::from(format!("/proc/{}", self.0.id()))
	}
}

impl Drop for MarkedChild {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}

fn contains_marker(bytes: &[u8]) -> bool {
	bytes
		.windows(MARKER.len())
		.any(|window| window == MARKER.as_bytes())
}

fn text(path: &Path) -> Str {
	Str::from(path.to_str().expect("UTF-8 path"))
}

async fn adapters(root: &Path) -> (ReadSourceAdapter, WorkspaceSearchAdapter, DocumentHost) {
	let config = ServerConfig::new(root).expect("docserver config");
	let environment = Environment::new(config).expect("document authority");
	let (client_stream, server_stream) = duplex(256 * 1024);
	tokio::spawn(serve_connection(environment, server_stream, ConnectionConfig::default()));
	let documents = DocumentHost::connect(client_stream)
		.await
		.expect("document hello");
	let workspace = WorkspaceHost::open(root).expect("workspace host");
	let read =
		ReadSourceAdapter::new(documents.clone(), workspace.clone(), project_document_cache(root));
	let search = WorkspaceSearchAdapter::new(
		workspace,
		documents.clone(),
		read.clone(),
		Arc::new(ResolverTable::default()),
		false,
	);
	(read, search, documents)
}

fn search_request(pattern: &str, path: &Path, kind: SearchRootKind) -> grep::SearchRequest {
	let path = text(path);
	grep::SearchRequest {
		pattern:               Str::from(pattern),
		roots:                 vec![SearchRoot {
			original: path.clone(),
			path,
			kind,
			ranges: Box::default(),
		}],
		ignore_case:           false,
		multiline:             false,
		gitignore:             false,
		hidden:                true,
		max_count:             2_000,
		single_file_max_count: 200,
		multi_file_max_count:  20,
		context_before:        0,
		context_after:         0,
		max_columns:           512,
		timeout_ms:            30_000,
	}
}

fn walk_request(path: &Path) -> glob::WalkRequest {
	glob::WalkRequest {
		path:       text(path),
		hidden:     true,
		gitignore:  false,
		limit:      10_000,
		timeout_ms: 30_000,
	}
}

/// Records why `outcome` is not the refusal, without its content.
fn expect_refusal(problems: &mut Vec<String>, what: &str, outcome: Result<bool, String>) {
	match outcome {
		Ok(true) => problems.push(format!("LEAKED {what}")),
		Ok(false) => problems.push(format!("allowed {what}")),
		Err(message) if message.contains(REFUSAL) => {},
		Err(message) => problems.push(format!("wrong error {what}: {message}")),
	}
}

#[tokio::test]
async fn read_refuses_process_files_however_they_are_named() {
	let child = MarkedChild::spawn();
	let process = child.directory();
	let workspace = tempfile::tempdir().expect("workspace");
	let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
	symlink(process.join("environ"), root.join("settings.txt")).expect("file link");
	symlink(&process, root.join("vendor")).expect("directory link");
	let held = File::open(process.join("environ")).expect("held descriptor");
	let (read, ..) = adapters(&root).await;

	let up = "../".repeat(root.components().count());
	let marked = [
		process.join("environ"),
		process.join("task/../environ"),
		process
			.join("cwd/../../../../../../../..")
			.join(process.join("environ").strip_prefix("/").expect("absolute")),
		Path::new("/proc/self/root")
			.join(process.join("environ").strip_prefix("/").expect("absolute")),
		PathBuf::from(format!("{up}{}", process.join("environ").display())),
		PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd())),
		root.join("settings.txt"),
		PathBuf::from("settings.txt"),
		PathBuf::from("vendor/environ"),
	];
	// No marker to look for here: reading any byte is the leak.
	let unmarked = [
		process.join("maps"),
		PathBuf::from(format!("/proc/{}/maps", std::process::id())),
		PathBuf::from("/proc/self/environ"),
		PathBuf::from("/proc/self/maps"),
		PathBuf::from("/proc/thread-self/environ"),
		PathBuf::from("/proc/self/task/../environ"),
	];

	let mut problems = Vec::new();
	for (paths, has_marker) in [(&marked[..], true), (&unmarked[..], false)] {
		let leaks = |bytes: &[u8]| {
			if has_marker {
				contains_marker(bytes)
			} else {
				!bytes.is_empty()
			}
		};
		for path in paths {
			let leased = match read.open(text(path)).await {
				Ok(lease) => lease.read_all().await,
				Err(error) => Err(error),
			};
			let leased = leased
				.map(|bytes| leaks(&bytes))
				.map_err(|error| error.message().to_string());
			expect_refusal(&mut problems, &format!("open {}", path.display()), leased);
			if !path.is_absolute() {
				continue;
			}
			let whole = read
				.read_bytes(text(path))
				.await
				.map(|bytes| leaks(&bytes))
				.map_err(|error| error.message().to_string());
			expect_refusal(&mut problems, &format!("read_bytes {}", path.display()), whole);
			let prefix = read
				.read_prefix(text(path), 64 * 1024)
				.await
				.map(|bytes| leaks(&bytes))
				.map_err(|error| error.message().to_string());
			expect_refusal(&mut problems, &format!("read_prefix {}", path.display()), prefix);
		}
	}
	for directory in [process.clone(), PathBuf::from("/proc/self"), root.join("vendor")] {
		let listed = read
			.list_directory(text(&directory), 1)
			.await
			.map(|_| false)
			.map_err(|error| error.message().to_string());
		expect_refusal(&mut problems, &format!("list {}", directory.display()), listed);
	}
	assert!(problems.is_empty(), "{problems:#?}");
}

#[tokio::test]
async fn grep_refuses_named_process_files() {
	let child = MarkedChild::spawn();
	let process = child.directory();
	let workspace = tempfile::tempdir().expect("workspace");
	let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
	symlink(process.join("environ"), root.join("settings.txt")).expect("file link");
	symlink(&process, root.join("vendor")).expect("directory link");
	let (_, search, _) = adapters(&root).await;

	let mut problems = Vec::new();
	for (pattern, path) in [
		(MARKER, process.join("environ")),
		(MARKER, process.join("task/../environ")),
		(MARKER, process.join("env*")),
		(MARKER, process.clone()),
		(MARKER, PathBuf::from("settings.txt")),
		(MARKER, PathBuf::from("vendor")),
		// Text, unlike an environment, which grep skips as binary.
		("r-xp", process.join("maps")),
		("r-xp", PathBuf::from("/proc/self/maps")),
		("r-xp", PathBuf::from("vendor/maps")),
		("PATH=", PathBuf::from("/proc/self")),
	] {
		let outcome = search
			.search(search_request(pattern, &path, SearchRootKind::Filesystem))
			.await
			.map(|result| !result.matches.is_empty())
			.map_err(|error| error.to_string());
		expect_refusal(&mut problems, &format!("grep {}", path.display()), outcome);
	}
	symlink(process.join("environ"), root.join("bundle.zip")).expect("archive link");
	let archive = search
		.search(search_request(MARKER, Path::new("bundle.zip:member.txt"), SearchRootKind::Archive))
		.await
		.expect("an unreadable archive is reported, not fatal");
	let refused = match archive.archive_unreadable.as_slice() {
		[only] => Err(only.to_string()),
		_ => Ok(!archive.matches.is_empty()),
	};
	expect_refusal(&mut problems, "grep an archive member", refused);
	assert!(problems.is_empty(), "{problems:#?}");
}

/// Editing and overwriting read the old content first.
#[tokio::test]
async fn edit_and_write_refuse_process_files() {
	let child = MarkedChild::spawn();
	let environ = child.directory().join("environ");
	let workspace = tempfile::tempdir().expect("workspace");
	let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
	for name in ["settings.txt", "bundle.zip", "bundle.tar", "rows.db"] {
		symlink(&environ, root.join(name)).expect("file link");
	}
	symlink(child.directory(), root.join("vendor")).expect("directory link");
	let (.., documents) = adapters(&root).await;

	let mut problems = Vec::new();
	for path in [sf!("settings.txt"), sf!("vendor/environ"), sf!("file://{}", environ.display())] {
		let prepared = documents
			.prepare(PrepareRequest {
				path:            path.clone(),
				file_hash:       None,
				anchor_lines:    Vec::new(),
				allow_unpinned:  true,
				allow_missing:   false,
				guard_generated: false,
			})
			.await
			.map(|_| true)
			.map_err(|error| format!("{error:?}"));
		expect_refusal(&mut problems, &format!("edit {path}"), prepared);
	}
	for path in [text(&environ), sf!("/proc/self/environ"), sf!("settings.txt"), sf!("vendor/new")] {
		let written = documents
			.write_plain(PlainWriteRequest {
				path:            path.clone(),
				content:         sf!("replaced"),
				format_policy:   FormatPolicy::Disabled,
				guard_generated: true,
			})
			.await
			.map(|_| false)
			.map_err(|error| format!("{error:?}"));
		expect_refusal(&mut problems, &format!("write {path}"), written);
	}
	for path in ["bundle.zip:member.txt", "bundle.tar:member.txt"] {
		let written = documents
			.write_archive_member(
				Str::from(path),
				Bytes::from_static(b"member"),
				SpecialWriteControl::new(),
			)
			.await
			.map(|_| false)
			.map_err(|error| error.to_string());
		expect_refusal(&mut problems, &format!("write {path}"), written);
	}
	let written = documents
		.write_sqlite_row(sf!("rows.db:items:1"), sf!("{{}}"), SpecialWriteControl::new())
		.await
		.map(|_| false)
		.map_err(|error| error.to_string());
	expect_refusal(&mut problems, "write rows.db", written);
	assert!(problems.is_empty(), "{problems:#?}");
}

/// The pattern keeps the walk of `/proc` to one file for each process: the
/// rest of `/proc` holds files such as `kmsg` whose read can block.
#[tokio::test]
async fn grep_and_glob_walks_skip_process_directories() {
	let child = MarkedChild::spawn();
	let workspace = tempfile::tempdir().expect("workspace");
	let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
	fs::write(root.join("plain.txt"), MARKER).expect("plain file");
	symlink(child.directory().join("environ"), root.join("settings.txt")).expect("file link");
	symlink(child.directory(), root.join("vendor")).expect("directory link");
	let (read, search, _) = adapters(&root).await;

	let mut problems = Vec::new();
	let everywhere = Path::new("/proc/[0-9]*/environ");
	let found = search
		.search(search_request(MARKER, everywhere, SearchRootKind::Filesystem))
		.await
		.expect("a walk skips processes instead of failing");
	if !found.matches.is_empty() {
		problems.push("LEAKED grep /proc/[0-9]*/environ".to_owned());
	}
	let found = search
		.search(search_request(MARKER, &root, SearchRootKind::Filesystem))
		.await
		.expect("workspace grep");
	if found.matches.len() != 1 {
		problems.push(format!("workspace grep found {} files", found.matches.len()));
	}
	let listed = search
		.glob(walk_request(everywhere), CancellationToken::new())
		.await
		.expect("glob over /proc");
	if !listed.matches.is_empty() {
		problems.push(format!("glob listed {} process files", listed.matches.len()));
	}
	let names = read
		.list_directory(Str::from("/proc"), 1)
		.await
		.expect("list /proc");
	if names
		.entries
		.iter()
		.any(|entry| entry.path.bytes().all(|byte| byte.is_ascii_digit()))
	{
		problems.push("the listing of /proc names processes".to_owned());
	}
	if !names.entries.iter().any(|entry| entry.path == "meminfo") {
		problems.push("the listing of /proc lost meminfo".to_owned());
	}
	assert!(problems.is_empty(), "{problems:#?}");
}

#[tokio::test]
async fn other_procfs_files_stay_readable() {
	let workspace = tempfile::tempdir().expect("workspace");
	let root = fs::canonicalize(workspace.path()).expect("canonical workspace");
	fs::create_dir(root.join("123")).expect("numeric directory");
	fs::write(root.join("123/environ"), "MemTotal").expect("numeric file");
	let (read, search, _) = adapters(&root).await;
	for path in ["/proc/meminfo", "123/environ"] {
		let lease = read.open(Str::from(path)).await.expect(path);
		let bytes = lease.read_all().await.expect(path);
		assert!(bytes.starts_with(b"MemTotal"), "{path}");
		let found = search
			.search(search_request("MemTotal", Path::new(path), SearchRootKind::Filesystem))
			.await
			.expect(path);
		assert_eq!(found.matches.len(), 1, "{path}");
	}
	let prefix = read
		.read_prefix(Str::from("/proc/version"), 5)
		.await
		.expect("/proc/version");
	assert_eq!(&prefix[..], b"Linux");
}
