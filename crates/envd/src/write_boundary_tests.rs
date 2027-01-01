//! The document host of a confined session changes nothing that its exec
//! sandbox protects, whichever operation asks and however the path is spelled.
use std::{
	collections::BTreeMap,
	fmt::Display,
	fs,
	os::unix::fs::{PermissionsExt as _, symlink},
	path::{Path, PathBuf},
};

use bytes::Bytes;
use omp_core::{Str, sf};
use omp_proto::document::v1::{self as pb, document_mutation, text_mutation};
use omp_tools::{
	edit::FormatPolicy,
	write::{PlainWriteRequest, SpecialWriteControl, WriteDocuments as _},
};
use tempfile::TempDir;
use tokio::io::duplex;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
	docs::{DocumentHost, lease_target},
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	exec_sandbox::ExecSandbox,
	exec_settings::{ExecSandboxMode, SandboxNetworkMode, SandboxSettings},
	write_boundary::WriteBoundary,
};

const REFUSAL: &str = "may only write what omp's sandbox allows";

/// A workspace beside a home directory, with links from the first to the
/// second.
pub(crate) struct Tree {
	_root:           TempDir,
	pub(crate) home: PathBuf,
	pub(crate) ws:   PathBuf,
}

impl Tree {
	pub(crate) fn new() -> Self {
		let root = tempfile::tempdir().expect("tree");
		let base = fs::canonicalize(root.path()).expect("canonical tree");
		let (home, ws) = (base.join("home"), base.join("ws"));
		fs::create_dir_all(home.join("kept")).expect("home");
		fs::create_dir_all(ws.join(".git/hooks")).expect("workspace");
		fs::write(ws.join(".git/hooks/pre-commit"), "kept").expect("hook");
		fs::write(home.join("file"), "kept").expect("file");
		rusqlite::Connection::open(home.join("rows.db"))
			.and_then(|rows| rows.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY)"))
			.expect("database");
		symlink(&home, ws.join("out")).expect("directory link");
		symlink(home.join("file"), ws.join("out-file")).expect("file link");
		symlink(home.join("new"), ws.join("out-new")).expect("dangling link");
		symlink(home.join("rows.db"), ws.join("rows.db")).expect("database link");
		Self { _root: root, home, ws }
	}

	pub(crate) fn boundary(&self, mode: ExecSandboxMode) -> WriteBoundary {
		let settings = SandboxSettings {
			mode,
			network_mode: SandboxNetworkMode::Disabled,
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		WriteBoundary::new(Some(ExecSandbox::with_test_disabled_network(&settings, &self.ws)))
	}

	pub(crate) async fn documents(&self, boundary: Option<WriteBoundary>) -> DocumentHost {
		let config = ServerConfig::new(&self.ws).expect("docserver config");
		let shared = config.write_boundary();
		let environment = Environment::new(config).expect("document authority");
		let (client, server) = duplex(256 * 1024);
		tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
		let documents = DocumentHost::connect_bounded(client, shared)
			.await
			.expect("document hello");
		if let Some(boundary) = boundary {
			documents.set_write_boundary(boundary);
		}
		documents
	}

	/// Every entry of the home directory with its mode and content.
	pub(crate) fn home_state(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
		fs::read_dir(&self.home)
			.expect("home")
			.map(|entry| {
				let path = entry.expect("home entry").path();
				let mode = fs::metadata(&path).expect("metadata").permissions().mode();
				let content = fs::read(&path).unwrap_or_default();
				(path, (mode, content))
			})
			.collect()
	}
}

fn text(path: &Path) -> Str {
	Str::from(path.to_str().expect("UTF-8 path"))
}

pub(crate) fn uri(path: &Path) -> String {
	Url::from_file_path(path).expect("absolute path").into()
}

fn plain(path: Str) -> PlainWriteRequest {
	PlainWriteRequest {
		path,
		content: sf!("#!/bin/sh\n"),
		format_policy: FormatPolicy::Disabled,
		guard_generated: true,
	}
}

fn expect_refusal<T>(problems: &mut Vec<String>, what: &str, outcome: Result<T, impl Display>) {
	match outcome {
		Ok(_) => problems.push(format!("allowed {what}")),
		Err(error) if error.to_string().contains(REFUSAL) => {},
		// A write fault, which has no text of its own.
		Err(error) if error.to_string().contains("OutsideSandbox") => {},
		Err(error) => problems.push(format!("wrong error for {what}: {error}")),
	}
}

#[tokio::test]
async fn no_file_operation_leaves_the_boundary() {
	let tree = Tree::new();
	let boundary = tree.boundary(ExecSandboxMode::WorkspaceWrite);
	let documents = tree.documents(Some(boundary)).await;
	let before = tree.home_state();
	let cancel = CancellationToken::new();
	let mut problems = Vec::new();

	for path in [
		text(&tree.home.join(".zshenv")),
		sf!("../home/.zshenv"),
		sf!("out/.zshenv"),
		sf!("out/deep/er/.zshenv"),
		sf!("out-file"),
		sf!("out-new"),
	] {
		let written = documents
			.write_plain(plain(path.clone()))
			.await
			.map_err(|error| format!("{error:?}"));
		expect_refusal(&mut problems, &format!("write {path}"), written);
	}
	let control = SpecialWriteControl::new;
	let archive = documents
		.write_archive_member(sf!("out/new.zip:member"), Bytes::from_static(b"x"), control())
		.await;
	expect_refusal(&mut problems, "archive member", archive);
	let row = documents
		.write_sqlite_row(sf!("rows.db:items"), sf!("{{\"id\": 7}}"), control())
		.await;
	expect_refusal(&mut problems, "database row", row);

	// Judged by the lease alone: the change names no path. The document server
	// opens the hook, because it is in the workspace; the sandbox protects it.
	let hook = tree.ws.join(".git/hooks/pre-commit");
	let lease = documents
		.open(uri(&hook).into(), None, &cancel)
		.await
		.expect("a read of the file");
	let edited = documents
		.commit_transaction(
			Bytes::from_static(b"edit"),
			vec![pb::DocumentMutation {
				document:  Some(lease_target(&lease)),
				operation: Some(document_mutation::Operation::Text(pb::TextMutation {
					base_revision: lease.head().revision.clone(),
					change:        Some(text_mutation::Change::ProposedContent(Bytes::from_static(
						b"edited",
					))),
					stale_policy:  pb::StalePolicy::Fail as i32,
					format_policy: pb::FormatPolicy::Disabled as i32,
				})),
			}],
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "edit", edited);

	let inside = tree.ws.join("inside");
	fs::write(&inside, "inside").expect("inside");
	let made = documents
		.create_directory(
			pb::CreateDirectoryRequest {
				uri: uri(&tree.home.join("made")),
				recursive: true,
				..Default::default()
			},
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "directory", made);
	let removed = documents
		.remove(
			pb::RemovePathRequest { uri: uri(&tree.ws.join("out/file")), ..Default::default() },
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "removal", removed);
	for (what, source, destination) in [
		("move out", &inside, tree.home.join("moved")),
		("move in", &tree.home.join("file"), tree.ws.join("moved")),
	] {
		let moved = documents
			.rename(
				pb::RenamePathRequest {
					source_uri: uri(source),
					destination_uri: uri(&destination),
					..Default::default()
				},
				&cancel,
			)
			.await;
		expect_refusal(&mut problems, what, moved);
	}
	let copied = documents
		.copy(
			pb::CopyPathRequest {
				source_uri: uri(&inside),
				destination_uri: uri(&tree.ws.join("out/copied")),
				..Default::default()
			},
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "copy", copied);
	let linked = documents
		.create_hard_link(
			pb::CreateHardLinkRequest {
				source_uri: uri(&tree.home.join("file")),
				link_uri: uri(&tree.ws.join("same-file")),
				..Default::default()
			},
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "hard link to a protected file", linked);
	let opened = documents
		.set_permissions(
			pb::SetPermissionsRequest { uri: uri(&tree.ws.join("out-file")), ..Default::default() },
			&cancel,
		)
		.await;
	expect_refusal(&mut problems, "permissions", opened);

	assert!(problems.is_empty(), "{problems:#?}");
	assert_eq!(tree.home_state(), before);
	assert_eq!(fs::read_to_string(&hook).expect("hook"), "kept");
	assert!(inside.exists());
}

/// The control for the test above: the same host writes in the workspace, with
/// the missing directories, the mode of the old file and the bit of a script.
#[tokio::test]
async fn the_boundary_leaves_the_workspace_writable() {
	let tree = Tree::new();
	let boundary = tree.boundary(ExecSandboxMode::WorkspaceWrite);
	let documents = tree.documents(Some(boundary)).await;
	fs::write(tree.ws.join("old"), "old").expect("old file");
	fs::set_permissions(tree.ws.join("old"), fs::Permissions::from_mode(0o640)).expect("mode");
	for (path, mode) in [("new/dir/script", 0o111), ("old", 0o640)] {
		documents
			.write_plain(plain(Str::new(path)))
			.await
			.expect("a write in the workspace");
		let path = tree.ws.join(path);
		assert_eq!(fs::read_to_string(&path).expect("written"), "#!/bin/sh\n");
		let written = fs::metadata(&path).expect("metadata").permissions().mode();
		assert_eq!(written & mode, mode, "{}: {written:o}", path.display());
	}
	documents
		.write_archive_member(
			sf!("new.zip:member"),
			Bytes::from_static(b"x"),
			SpecialWriteControl::new(),
		)
		.await
		.expect("an archive in the workspace");
	assert!(tree.ws.join("new.zip").is_file());
}

#[tokio::test]
async fn a_read_only_sandbox_or_none_admits_no_change() {
	let tree = Tree::new();
	for boundary in [tree.boundary(ExecSandboxMode::ReadOnly), WriteBoundary::new(None)] {
		let documents = tree.documents(Some(boundary)).await;
		let mut problems = Vec::new();
		let written = documents
			.write_plain(plain(sf!("new")))
			.await
			.map_err(|error| format!("{error:?}"));
		expect_refusal(&mut problems, "write", written);
		assert!(problems.is_empty(), "{problems:#?}");
		assert!(!tree.ws.join("new").exists());
	}
}

/// A host without a boundary, so every session but a confined one, still
/// follows a link out of the workspace.
#[tokio::test]
async fn a_host_without_a_boundary_writes_as_before() {
	let tree = Tree::new();
	let documents = tree.documents(None).await;
	documents
		.write_plain(plain(text(&tree.home.join(".zshenv"))))
		.await
		.expect("a write outside the workspace");
	assert!(tree.home.join(".zshenv").is_file());
}
