//! ADR 0053 D6-G13 item 11: no file tool of an agent reads an evidence store, a
//! retention record or a run journal, however it is named.

use std::{fs, os::unix::fs::symlink, path::Path, sync::Arc, time::Duration};

use omp_core::{Str, sf};
use omp_tools::{
	ast_grep::{AstSearchResolver as _, ResolveRequest},
	edit::{EditDocuments as _, PrepareRequest},
	glob,
	grep::{self, SearchRoot, SearchRootKind, WorkspaceSearch as _},
	read::{ReadLease as _, ReadSources as _, resolver::ResolverTable},
};
use tempfile::TempDir;
use tokio::io::duplex;
use tokio_util::sync::CancellationToken;

use crate::{
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	document_cache::project_document_cache,
	tool_ast_grep::AstSearchAuthority,
	tool_read_sources::ReadSourceAdapter,
	tool_search::WorkspaceSearchAdapter,
	workspace::WorkspaceHost,
};

const MARKER: &str = "omp-evidence-marker-93af";
const REFUSAL: &str = "which only omp itself reads";
const RUNS: &str = "data/adw/runs";

/// A workspace that holds the whole data directory, as when omp runs in the
/// home directory: every spelling and every walk can reach the runs.
struct Fixture {
	_directory: TempDir,
	root:       std::path::PathBuf,
	read:       ReadSourceAdapter,
	search:     WorkspaceSearchAdapter,
	structure:  AstSearchAuthority,
	documents:  DocumentHost,
}

impl Fixture {
	async fn new(protected: bool) -> Self {
		let directory = tempfile::tempdir().expect("directory");
		let root = fs::canonicalize(directory.path()).expect("canonical root");
		let runs = root.join(RUNS);
		fs::create_dir_all(runs.join("01RUN.blobs/blobs")).expect("store");
		let line = format!("fn marker() {{ \"{MARKER}\"; }}\n");
		for file in ["01RUN.blobs/blobs/sealed.rs", "01RUN.retention", "01RUN.oms"] {
			fs::write(runs.join(file), &line).expect("record");
		}
		fs::write(root.join("data/adw/beside.rs"), &line).expect("neighbour");
		symlink(&runs, root.join("alias")).expect("directory link");
		symlink(runs.join("01RUN.oms"), root.join("notes.txt")).expect("file link");

		let environment =
			Environment::new(ServerConfig::new(&root).expect("config")).expect("document authority");
		let (client, server) = duplex(256 * 1024);
		tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
		let documents = DocumentHost::connect(client).await.expect("documents");
		if protected {
			documents.extend_protected_writes(&crate::exec_settings::protected_write_paths(
				&root.join("data"),
				&root.join("home"),
			));
		}
		let workspace = WorkspaceHost::open(&root).expect("workspace");
		let read = ReadSourceAdapter::new(
			documents.clone(),
			workspace.clone(),
			project_document_cache(&root),
		);
		let resolvers = Arc::new(ResolverTable::default());
		let search = WorkspaceSearchAdapter::new(
			workspace.clone(),
			documents.clone(),
			read.clone(),
			Arc::clone(&resolvers),
			false,
		);
		let state = root.join("state");
		let structure = AstSearchAuthority::new(workspace, read.clone(), resolvers, false, &state);
		Self { _directory: directory, root, read, search, structure, documents }
	}

	/// The names of a run's files: absolute, relative, with `..` and by links.
	fn files(&self) -> Vec<Str> {
		let absolute = self.root.join(RUNS);
		[
			absolute.join("01RUN.blobs/blobs/sealed.rs"),
			absolute.join("01RUN.retention"),
			absolute.join("01RUN.oms"),
			Path::new(RUNS).join("01RUN.oms"),
			Path::new("data/../data/adw/runs/01RUN.oms").to_path_buf(),
			"alias/01RUN.oms".into(),
			"notes.txt".into(),
		]
		.iter()
		.map(|path| Str::from(path.to_str().expect("UTF-8")))
		.collect()
	}

	async fn grep(&self, path: &str) -> Result<Vec<Str>, String> {
		let path = Str::new(path);
		let request = grep::SearchRequest {
			pattern:               Str::new_static(MARKER),
			roots:                 vec![SearchRoot {
				original: path.clone(),
				path,
				kind: SearchRootKind::Filesystem,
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
		};
		let found = self.search.search(request).await;
		found
			.map(|result| result.matches.into_iter().map(|found| found.path).collect())
			.map_err(|error| error.to_string())
	}

	async fn glob(&self, path: &str) -> Result<Vec<Str>, String> {
		let request = glob::WalkRequest {
			path:       Str::new(path),
			hidden:     true,
			gitignore:  false,
			limit:      10_000,
			timeout_ms: 30_000,
		};
		let found = self.search.glob(request, CancellationToken::new()).await;
		found
			.map(|result| result.matches.into_iter().map(|found| found.path).collect())
			.map_err(|error| error.to_string())
	}

	async fn structure(&self, path: &str) -> Result<Vec<Str>, String> {
		let request = ResolveRequest {
			roots:              vec![Str::new(path)],
			glob:               None,
			maximum_files:      100,
			maximum_file_bytes: 1024 * 1024,
			timeout:            Duration::from_secs(30),
		};
		let found = self.structure.resolve(request).await;
		found
			.map(|files| files.into_iter().map(|file| file.display_path).collect())
			.map_err(|error| error.to_string())
	}

	async fn edit(&self, path: &str) -> Result<(), String> {
		let request = PrepareRequest {
			path:            Str::new(path),
			file_hash:       None,
			anchor_lines:    Vec::new(),
			allow_unpinned:  true,
			allow_missing:   false,
			guard_generated: false,
		};
		let prepared = self.documents.prepare(request).await;
		prepared.map(drop).map_err(|error| format!("{error:?}"))
	}
}

fn refused<T: std::fmt::Debug>(what: &str, outcome: Result<T, String>) {
	match outcome {
		Err(message) if message.contains(REFUSAL) => {},
		other => panic!("{what} was not refused: {other:?}"),
	}
}

#[tokio::test]
async fn no_file_tool_reads_the_records_of_a_run() {
	let fixture = Fixture::new(true).await;
	for path in fixture.files() {
		let stat = fixture.read.stat(path.clone()).await;
		refused(&sf!("stat {path}"), stat.map(drop).map_err(|error| error.message().to_string()));
		let opened = fixture.read.open(path.clone()).await;
		refused(
			&sf!("open {path}"),
			opened
				.map(drop)
				.map_err(|error| error.message().to_string()),
		);
		if Path::new(path.as_str()).is_absolute() {
			let whole = fixture.read.read_bytes(path.clone()).await;
			refused(&sf!("read {path}"), whole.map_err(|error| error.message().to_string()));
			let prefix = fixture.read.read_prefix(path.clone(), 64).await;
			refused(&sf!("prefix {path}"), prefix.map_err(|error| error.message().to_string()));
		}
		refused(&sf!("grep {path}"), fixture.grep(&path).await);
		refused(&sf!("glob {path}"), fixture.glob(&path).await);
		if !Path::new(path.as_str()).is_absolute() {
			refused(&sf!("edit {path}"), fixture.edit(&path).await);
		}
		let structure = fixture.structure(&path).await;
		assert!(structure.is_err(), "ast_grep {path}: {structure:?}");
	}
	for path in ["data/adw/runs", "alias", "data/adw/runs/*", "data/adw/runs/01RUN.*"] {
		refused(&sf!("grep {path}"), fixture.grep(path).await);
		refused(&sf!("glob {path}"), fixture.glob(path).await);
	}
	let runs = Str::from(fixture.root.join(RUNS).to_str().expect("UTF-8"));
	let listed = fixture.read.list_directory(runs, 3).await;
	refused(
		"list",
		listed
			.map(drop)
			.map_err(|error| error.message().to_string()),
	);

	// The control: a file beside the runs, with the same content.
	let beside = "data/adw/beside.rs";
	let lease = fixture
		.read
		.open(Str::new_static(beside))
		.await
		.expect("open");
	let bytes = lease.read_all().await.expect("read");
	assert!(String::from_utf8_lossy(&bytes).contains(MARKER));
	assert_eq!(fixture.grep(beside).await.expect("grep"), [beside]);
	assert_eq!(fixture.glob(beside).await.expect("glob"), [beside]);
	assert_eq!(fixture.structure(beside).await.expect("ast_grep"), [beside]);
	fixture.edit(beside).await.expect("edit");
}

/// A walk from above does not fail: it goes on without the runs.
#[tokio::test]
async fn a_walk_from_above_leaves_the_runs_out() {
	for protected in [true, false] {
		let fixture = Fixture::new(protected).await;
		let mut found = Vec::new();
		for path in [".", "data", "data/**/*"] {
			found.push(("grep", fixture.grep(path).await.expect("grep")));
			found.push(("glob", fixture.glob(path).await.expect("glob")));
		}
		found.push(("ast_grep", fixture.structure("data").await.expect("ast_grep")));
		let root = Str::from(fixture.root.to_str().expect("UTF-8"));
		let listed = fixture.read.list_directory(root, 9).await.expect("list");
		found.push(("list", listed.entries.into_iter().map(|entry| entry.path).collect()));
		for (tool, paths) in &found {
			assert!(paths.iter().any(|path| path.ends_with("beside.rs")), "{tool}: {paths:?}");
			// The second round is the control: without the rule each walk finds
			// them.
			let reached = paths.iter().any(|path| path.contains("adw/runs/01RUN"));
			assert_eq!(reached, !protected, "{tool}: {paths:?}");
		}
	}
}
