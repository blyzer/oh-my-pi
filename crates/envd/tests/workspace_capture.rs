//! Input capture contracts (ADR 0040, Part D): git path sets, deny filter and
//! content scan before hashing, symlinks, determinism, and no published
//! generation.

use std::{fs, future::Future, path::Path, time::Duration};

use omp_envd::{
	blobs::{BlobHost, BlobId},
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
	workspace::{WorkspaceHost, WorkspaceOperationError, WorkspaceOperations, WorktreeMerge},
};
use omp_proto::env::v1::{
	CaptureInputsReply, CaptureInputsRequest, ConflictReason, ListWorkspaceSnapshots, MergeMode,
	MergeWorktree, WorkspaceConflict,
};
use omp_vcs::testing::run as git;
use tempfile::TempDir;
use tokio::{io, time};
use tokio_util::sync::CancellationToken;

const DEADLINE: Duration = Duration::from_secs(20);
const MANIFEST_MAGIC_LEN: usize = 7;

async fn within<T>(future: impl Future<Output = T>) -> T {
	time::timeout(DEADLINE, future)
		.await
		.expect("capture exceeded its deterministic deadline")
}

struct Fixture {
	root:       TempDir,
	state:      TempDir,
	blobs:      BlobHost,
	operations: WorkspaceOperations,
}

impl Fixture {
	async fn new() -> Self {
		Self::open(TempDir::new().expect("workspace"), TempDir::new().expect("state")).await
	}

	/// Opens workspace operations over an existing workspace and state
	/// directory, as a later binary opens what an earlier one left behind.
	async fn open(root: TempDir, state: TempDir) -> Self {
		let config = ServerConfig::new(root.path()).expect("document config");
		let environment = Environment::new(config).expect("document authority");
		let (client, server) = io::duplex(256 * 1024);
		tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
		let documents = within(DocumentHost::connect(client))
			.await
			.expect("document host");
		let workspace = WorkspaceHost::open(root.path()).expect("workspace host");
		let blobs = BlobHost::open(state.path().join("blobs")).expect("blob host");
		let operations = WorkspaceOperations::open(
			workspace,
			documents,
			blobs.clone(),
			state.path().join("worktrees"),
		)
		.expect("workspace operations");
		Self { root, state, blobs, operations }
	}

	/// Reopens the same workspace and state directory, as a later start does.
	async fn reopen(self) -> Self {
		Self::open(self.root, self.state).await
	}

	fn path(&self) -> &Path {
		self.root.path()
	}

	fn state_path(&self) -> &Path {
		self.state.path()
	}

	/// Captures the live workspace as a whole, the way the driver does.
	fn snapshot(&self) -> omp_proto::env::v1::WorkspaceSnapshot {
		self
			.operations
			.snapshot(
				&omp_proto::env::v1::SnapshotWorkspace {
					wire_revision: omp_proto::SCHEMA_REV,
					..Default::default()
				},
				&CancellationToken::new(),
			)
			.expect("snapshot")
	}

	/// Bytes of the manifest blob named by `hash`.
	fn blob_bytes(&self, hash: &[u8]) -> Vec<u8> {
		let size = self.blobs.stat(hash).expect("blob stat").size;
		let hash: [u8; 32] = hash.try_into().expect("32-byte manifest hash");
		self
			.blobs
			.get(BlobId { hash, size })
			.expect("manifest blob")
			.to_vec()
	}

	fn write(&self, relative: &str, body: &[u8]) {
		let path = self.path().join(relative);
		fs::create_dir_all(path.parent().expect("parent")).expect("parent directory");
		fs::write(path, body).expect("fixture file");
	}

	/// Commits `tracked.txt`, `src/lib.rs`, `gone.txt`, a force-added file that
	/// matches `.gitignore`, and the ignore file itself.
	fn commit_baseline(&self) {
		git(self.path(), &["init", "-b", "main"]);
		git(self.path(), &["config", "user.name", "Capture Test"]);
		git(self.path(), &["config", "user.email", "capture@example.invalid"]);
		self.write(".gitignore", b"ignored.txt\nignored-dir/\n");
		self.write("tracked.txt", b"tracked\n");
		self.write("src/lib.rs", b"pub fn f() {}\n");
		self.write("gone.txt", b"to be deleted\n");
		self.write("ignored.txt", b"force added\n");
		git(self.path(), &["add", "-A"]);
		git(self.path(), &["add", "-f", "ignored.txt"]);
		git(self.path(), &["commit", "-m", "baseline"]);
	}

	fn capture(&self, request: CaptureInputsRequest) -> CaptureInputsReply {
		self
			.operations
			.capture_inputs(&request, &CancellationToken::new())
			.expect("capture")
	}

	/// Paths in the captured manifest blob, in manifest order.
	fn manifest_paths(&self, reply: &CaptureInputsReply) -> Vec<String> {
		let hash: [u8; 32] = reply.manifest_hash[..]
			.try_into()
			.expect("32-byte manifest hash");
		let bytes = self
			.blobs
			.get(BlobId { hash, size: reply.manifest_size })
			.expect("manifest blob");
		let mut at = MANIFEST_MAGIC_LEN + 4;
		let mut paths = Vec::new();
		while at < bytes.len() {
			let length =
				u32::from_be_bytes(bytes[at..at + 4].try_into().expect("path length")) as usize;
			at += 4;
			paths.push(String::from_utf8(bytes[at..at + length].to_vec()).expect("utf-8 path"));
			at += length + 4 + 32;
		}
		paths
	}
}

fn request(include_untracked: bool) -> CaptureInputsRequest {
	CaptureInputsRequest {
		include_untracked,
		wire_revision: omp_proto::SCHEMA_REV,
		..Default::default()
	}
}

fn credential_body() -> Vec<u8> {
	format!("token = ghp_{}\n", "a1B2c3D4e5".repeat(4)).into_bytes()
}

fn excluded(reply: &CaptureInputsReply, rule: &str) -> u64 {
	reply
		.excluded_rules
		.iter()
		.find(|entry| entry.rule == rule)
		.map_or(0, |entry| entry.files)
}

#[tokio::test]
async fn path_set_follows_git_not_the_walker() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fs::remove_file(fixture.path().join("gone.txt")).expect("delete tracked file");
	fixture.write("tracked.txt", b"edited\n");
	fixture.write("new.txt", b"untracked\n");
	fixture.write("ignored-dir/skip.txt", b"untracked but ignored\n");
	fixture.write(".ignore", b"new.txt\n");

	let reply = fixture.capture(request(true));
	let paths = fixture.manifest_paths(&reply);
	assert_eq!(
		paths,
		[".gitignore", ".ignore", "ignored.txt", "new.txt", "src/lib.rs", "tracked.txt"],
		"tracked incl. force-added ignored file, untracked unignored, minus deleted, `.ignore` inert"
	);
	assert_eq!(reply.files, paths.len() as u64);
	assert!(reply.refused.is_empty());

	let tracked_only = fixture.capture(request(false));
	assert_eq!(fixture.manifest_paths(&tracked_only), [
		".gitignore",
		"ignored.txt",
		"src/lib.rs",
		"tracked.txt"
	]);
}

#[tokio::test]
async fn deny_globs_exclude_untracked_files_before_hashing() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write(".env", b"SECRET_VALUE=1\n");
	fixture.write("deploy/.env.production", b"SECRET_VALUE=2\n");
	fixture.write("keys/server.pem", b"not a real key\n");
	fixture.write(".ssh/config", b"Host x\n");
	fixture.write("operator.local", b"operator denied\n");
	fixture.write("kept.txt", b"fine\n");

	let reply = fixture
		.capture(CaptureInputsRequest { deny_globs: vec!["*.local".to_owned()], ..request(true) });
	let paths = fixture.manifest_paths(&reply);
	assert!(paths.contains(&"kept.txt".to_owned()));
	for denied in
		[".env", "deploy/.env.production", "keys/server.pem", ".ssh/config", "operator.local"]
	{
		assert!(!paths.contains(&denied.to_owned()), "{denied} was captured");
	}
	assert_eq!(excluded(&reply, ".env"), 1);
	assert_eq!(excluded(&reply, ".env.*"), 1);
	assert_eq!(excluded(&reply, "*.pem"), 1);
	assert_eq!(excluded(&reply, ".ssh/**"), 1);
	assert_eq!(excluded(&reply, "*.local"), 1);
	// No byte of an excluded file reached the blob store: the only blobs are
	// the kept files and the manifest.
	let denied_hash = omp_core::Hash32::sum(b"SECRET_VALUE=1\n");
	let stat = fixture
		.blobs
		.stat(denied_hash.as_bytes())
		.expect("blob stat");
	assert!(!stat.present, "a denied file was hashed into the blob store");
}

#[tokio::test]
async fn credential_shaped_body_is_excluded_and_counted() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write("notes/token.txt", &credential_body());
	fixture.write("notes/plain.txt", b"nothing to see\n");

	let reply = fixture.capture(request(true));
	let paths = fixture.manifest_paths(&reply);
	assert!(!paths.contains(&"notes/token.txt".to_owned()));
	assert!(paths.contains(&"notes/plain.txt".to_owned()));
	assert_eq!(excluded(&reply, "Credential"), 1);
	let hit = omp_core::Hash32::sum(credential_body());
	assert!(!fixture.blobs.stat(hit.as_bytes()).expect("stat").present);
}

#[tokio::test]
async fn tracked_matches_refuse_the_capture() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write(".env", b"TRACKED=1\n");
	git(fixture.path(), &["add", "-f", ".env"]);
	let reply = fixture.capture(request(true));
	assert_eq!(reply.refused.len(), 1);
	assert_eq!(reply.refused[0].path, ".env");
	assert_eq!(reply.refused[0].rule, ".env");
	assert!(reply.manifest_hash.is_empty());

	git(fixture.path(), &["rm", "-q", "--cached", ".env"]);
	fs::remove_file(fixture.path().join(".env")).expect("remove .env");
	assert!(fixture.capture(request(true)).refused.is_empty());

	// A tracked file that differs from HEAD is content-scanned.
	fixture.write("tracked.txt", &credential_body());
	let reply = fixture.capture(request(true));
	assert_eq!(reply.refused.len(), 1);
	assert_eq!(reply.refused[0].path, "tracked.txt");
	assert_eq!(reply.refused[0].rule, "Credential");

	// The operator's allow list exempts one named path.
	let allowed = fixture.capture(CaptureInputsRequest {
		allow_paths: vec!["tracked.txt".to_owned()],
		..request(true)
	});
	assert!(allowed.refused.is_empty());
	assert!(
		fixture
			.manifest_paths(&allowed)
			.contains(&"tracked.txt".to_owned())
	);
}

#[cfg(unix)]
#[tokio::test]
async fn untracked_symlinks_are_skipped_and_counted_tracked_ones_refuse() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	symlink(fixture.path().join("src"), fixture.path().join("vendor")).expect("untracked symlink");

	let reply = fixture.capture(request(true));
	assert_eq!(reply.excluded_symlinks, 1);
	assert!(
		!fixture
			.manifest_paths(&reply)
			.contains(&"vendor".to_owned())
	);
	assert!(reply.refused.is_empty());

	git(fixture.path(), &["add", "vendor"]);
	let reply = fixture.capture(request(true));
	assert_eq!(reply.refused.len(), 1);
	assert_eq!(reply.refused[0].path, "vendor");
	assert_eq!(reply.excluded_symlinks, 0);
}

/// ADR 0073 S2 (ADR 0071 O4): the isolated view keeps an empty directory and a
/// symlink that stays inside the workspace (D3 to D5). Unix only (ADR 0073 D9).
#[cfg(unix)]
#[tokio::test]
async fn isolated_view_keeps_empty_directories_and_in_root_symlinks() {
	use std::os::unix::fs::symlink;

	use omp_proto::env::v1::CreateWorktree;

	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	fs::create_dir(fixture.path().join("empty")).expect("empty directory");
	symlink("src/a.txt", fixture.path().join("link")).expect("in-root symlink");

	let created = fixture
		.operations
		.create_worktree(
			&CreateWorktree { name: "view".to_owned(), ..Default::default() },
			&CancellationToken::new(),
		)
		.expect("create worktree");
	let view = url::Url::parse(&created.root_uri)
		.expect("worktree root URI")
		.to_file_path()
		.expect("worktree file URI");

	// Holds today: regular files are cloned, so only the gap below can fail.
	assert_eq!(fs::read(view.join("src/a.txt")).expect("cloned file"), b"a\n");

	let mut missing = Vec::new();
	let is_directory = fs::symlink_metadata(view.join("empty")).is_ok_and(|meta| meta.is_dir());
	if !is_directory {
		missing.push("empty/ (directory)");
	}
	let target = fs::read_link(view.join("link")).ok();
	if target.as_deref() != Some(Path::new("src/a.txt")) {
		missing.push("link -> src/a.txt (symlink)");
	}
	assert!(
		missing.is_empty(),
		"isolated view dropped entries the live workspace has: {missing:?} (ADR 0073)"
	);
}

/// Creates an isolated view of the fixture's live workspace, holding `paths`
/// (every path when empty), and returns its record and its root.
fn create_view_of(
	operations: &WorkspaceOperations,
	name: &str,
	paths: &[&str],
) -> (omp_proto::env::v1::WorktreeInfo, std::path::PathBuf) {
	let request = omp_proto::env::v1::CreateWorktree {
		name: name.to_owned(),
		paths: paths.iter().map(|path| (*path).to_owned()).collect(),
		..Default::default()
	};
	let created = operations
		.create_worktree(&request, &CancellationToken::new())
		.expect("create worktree");
	let root = url::Url::parse(&created.root_uri)
		.expect("worktree root URI")
		.to_file_path()
		.expect("worktree file URI");
	(created, root)
}

/// Creates an isolated view of the fixture's live workspace and returns its
/// root.
fn create_view(operations: &WorkspaceOperations, name: &str) -> std::path::PathBuf {
	create_view_of(operations, name, &[]).1
}

/// Destroys the view `id`, refusing unmerged content unless `force` is set.
fn destroy(
	operations: &WorkspaceOperations,
	id: &str,
	force: bool,
) -> Result<omp_proto::env::v1::WorktreeInfo, WorkspaceOperationError> {
	operations.destroy_worktree(
		&omp_proto::env::v1::DestroyWorktree { id: id.to_owned(), force, ..Default::default() },
		&CancellationToken::new(),
	)
}

/// One entry of a snapshot manifest, as the `OMPWS3` layout names it (ADR 0073
/// D2). A file keeps its mode, a link its raw target; hashes are not compared.
#[derive(Debug, PartialEq)]
enum Decoded {
	File(String, u32),
	Directory(String),
	Link(String, String),
}

fn take_u32(bytes: &[u8], at: &mut usize) -> u32 {
	let value = u32::from_be_bytes(bytes[*at..*at + 4].try_into().expect("u32"));
	*at += 4;
	value
}

fn take_string(bytes: &[u8], at: &mut usize) -> String {
	let length = take_u32(bytes, at) as usize;
	let value = String::from_utf8(bytes[*at..*at + length].to_vec()).expect("utf-8 field");
	*at += length;
	value
}

/// Decodes an unscoped `OMPWS3` snapshot manifest, in the order it is written.
fn decode_snapshot(bytes: &[u8]) -> Vec<Decoded> {
	assert_eq!(&bytes[..MANIFEST_MAGIC_LEN], b"OMPWS3\0", "snapshot manifest magic");
	let mut at = MANIFEST_MAGIC_LEN;
	assert_eq!(take_u32(bytes, &mut at), 0, "unscoped snapshot has no prefixes");
	let mut entries = Vec::new();
	while at < bytes.len() {
		let path = take_string(bytes, &mut at);
		let kind = bytes[at];
		at += 1;
		entries.push(match kind {
			0 => {
				let mode = take_u32(bytes, &mut at);
				at += 32;
				Decoded::File(path, mode)
			},
			1 => Decoded::Directory(path),
			2 => Decoded::Link(path, take_string(bytes, &mut at)),
			other => panic!("unknown entry kind {other}"),
		});
	}
	entries
}

/// ADR 0073 S2 (D3): a dangling link whose target stays inside the root is
/// recreated with the same spelling.
#[cfg(unix)]
#[tokio::test]
async fn isolated_view_recreates_a_dangling_in_root_symlink() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	symlink("src/missing.txt", fixture.path().join("dangle")).expect("dangling link");

	let view = create_view(&fixture.operations, "dangle");
	assert_eq!(
		fs::read_link(view.join("dangle")).expect("recreated link"),
		Path::new("src/missing.txt")
	);
}

/// ADR 0073 S2 (D3): each omitted reason (absolute, escapes-root, via-symlink,
/// unrepresentable) leaves its link out of the view, and the rest of the list
/// is still replayed.
#[cfg(unix)]
#[tokio::test]
async fn isolated_view_omits_each_unsafe_link_and_keeps_the_rest() {
	use std::{
		ffi::OsStr,
		os::unix::{ffi::OsStrExt, fs::symlink},
	};

	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let root = fixture.path().to_path_buf();
	symlink(root.join("src/a.txt"), root.join("absolute")).expect("absolute link");
	symlink("../outside.txt", root.join("escapes")).expect("escaping link");
	symlink("src", root.join("dir")).expect("in-root directory link");
	symlink("dir/a.txt", root.join("via")).expect("link through a link");
	symlink(OsStr::from_bytes(b"bad\xff"), root.join("unrepresentable")).expect("non-UTF-8 link");
	symlink("src/a.txt", root.join("kept")).expect("in-root link");

	let view = create_view(&fixture.operations, "omit");
	for omitted in ["absolute", "escapes", "via", "unrepresentable"] {
		assert!(
			fs::symlink_metadata(view.join(omitted)).is_err(),
			"{omitted} must be omitted from the view (ADR 0073 D3)"
		);
	}
	assert_eq!(fs::read_link(view.join("kept")).expect("kept link"), Path::new("src/a.txt"));
	assert_eq!(fs::read_link(view.join("dir")).expect("directory link"), Path::new("src"));
}

/// ADR 0073 S2 (D5): a leaf directory whose files are all gitignored is
/// recreated empty, and its ignored files stay out.
#[cfg(unix)]
#[tokio::test]
async fn isolated_view_recreates_a_leaf_directory_holding_only_ignored_files() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write(".gitignore", b"ignored.txt\nignored-dir/\n*.skip\n");
	fixture.write("only-skip/inner.skip", b"skipped\n");

	let view = create_view(&fixture.operations, "leaf");
	assert!(fs::symlink_metadata(view.join("only-skip")).is_ok_and(|meta| meta.is_dir()));
	assert!(!view.join("only-skip/inner.skip").exists());
}

/// ADR 0073 S2 (no format change, O9): the capture manifest keeps the OMPWS2
/// layout when the tree holds a link and an empty directory. A link is counted,
/// never listed, and the manifest size follows the documented layout exactly.
#[cfg(unix)]
#[tokio::test]
async fn capture_manifest_layout_is_unchanged_by_view_links() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write("src/a.txt", b"a\n");
	fs::create_dir(fixture.path().join("empty")).expect("empty directory");
	symlink("src/a.txt", fixture.path().join("link")).expect("untracked link");

	let reply = fixture.capture(request(true));
	assert_eq!(reply.excluded_symlinks, 1);
	let paths = fixture.manifest_paths(&reply);
	assert!(paths.contains(&"src/a.txt".to_owned()));
	assert!(!paths.iter().any(|path| path == "link" || path == "empty"));
	// Magic, a zero prefix count, then per file: a length-prefixed path, a u32 mode
	// and a 32-byte hash.
	let body: usize = paths.iter().map(|path| 4 + path.len() + 4 + 32).sum();
	assert_eq!(reply.manifest_size, (MANIFEST_MAGIC_LEN + 4 + body) as u64);
}

/// The fixed tree of the S3 golden tests: a file, a leaf directory, an in-root
/// link and a gitignored file. Modes are set explicitly so the ids do not
/// depend on the umask.
#[cfg(unix)]
fn fixed_tree(fixture: &Fixture) {
	use std::os::unix::fs::{PermissionsExt, symlink};

	git(fixture.path(), &["init", "-b", "main"]);
	fixture.write(".gitignore", b"ignored.txt\n");
	fixture.write("src/a.txt", b"a\n");
	fixture.write("ignored.txt", b"ignored\n");
	for file in [".gitignore", "src/a.txt", "ignored.txt"] {
		fs::set_permissions(fixture.path().join(file), fs::Permissions::from_mode(0o644))
			.expect("file mode");
	}
	fs::create_dir(fixture.path().join("empty")).expect("leaf directory");
	symlink("src/a.txt", fixture.path().join("link")).expect("in-root link");
}

/// ADR 0073 S3 golden (D2): the snapshot id of the fixed tree changes once,
/// when `OMPWS3` records its leaf directory and its link. The id is the SHA-256
/// of the `OMPWS3` bytes: the layout of D2, a `u32` prefix count of zero, then
/// per file or directory in walk order a path, a kind byte and the payload,
/// then the links. The same bytes computed outside the code give the same id.
#[cfg(unix)]
#[tokio::test]
async fn snapshot_id_of_a_fixed_tree_changes_once_with_kinds() {
	let fixture = Fixture::new().await;
	fixed_tree(&fixture);
	let snapshot = fixture.snapshot();
	assert_eq!(snapshot.files, 2);
	assert_eq!(
		snapshot.snapshot_id,
		"a082632c042af5fd471608b1709d7a3f8d6990a692ec6661e3af5a4a635ff32d"
	);
}

/// ADR 0073 S3 (D2): the manifest of the fixed tree lists the files and the
/// leaf directory in walk order, then the link. `ignored.txt` is absent.
#[cfg(unix)]
#[tokio::test]
async fn snapshot_manifest_records_files_leaf_directories_and_links_in_layout_order() {
	let fixture = Fixture::new().await;
	fixed_tree(&fixture);
	let snapshot = fixture.snapshot();
	let entries = decode_snapshot(&fixture.blob_bytes(&snapshot.manifest_hash));
	assert_eq!(entries, [
		Decoded::File(".gitignore".to_owned(), 0o644),
		Decoded::Directory("empty".to_owned()),
		Decoded::File("src/a.txt".to_owned(), 0o644),
		Decoded::Link("link".to_owned(), "src/a.txt".to_owned()),
	]);
}

/// ADR 0073 S3 (D2): a link, and then an empty directory in its place, each
/// change the snapshot id of the same tree. Kinds are part of the content.
#[cfg(unix)]
#[tokio::test]
async fn trees_that_differ_only_in_a_link_or_an_empty_directory_have_different_ids() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.write("a.txt", b"a\n");
	let plain = fixture.snapshot().snapshot_id;
	symlink("a.txt", fixture.path().join("link")).expect("link");
	let with_link = fixture.snapshot().snapshot_id;
	fs::remove_file(fixture.path().join("link")).expect("remove link");
	fs::create_dir(fixture.path().join("empty")).expect("empty directory");
	let with_directory = fixture.snapshot().snapshot_id;
	assert_ne!(plain, with_link, "a link changes the snapshot id");
	assert_ne!(plain, with_directory, "an empty directory changes the snapshot id");
	assert_ne!(with_link, with_directory);
}

/// ADR 0073 S3 control: snapshots of an unchanged tree keep one id.
#[tokio::test]
async fn equal_trees_have_equal_snapshot_ids() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	let first = fixture.snapshot().snapshot_id;
	let second = fixture.snapshot().snapshot_id;
	assert_eq!(first, second);
}

/// ADR 0073 D2 and ADR 0040 Part D: the input capture keeps `OMPWS2` and files
/// only, and the execution decoder still reads it.
#[cfg(unix)]
#[tokio::test]
async fn capture_manifest_keeps_ompws2_and_the_execution_decoder_reads_it() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write("src/a.txt", b"a\n");
	fs::create_dir(fixture.path().join("empty")).expect("empty directory");
	symlink("src/a.txt", fixture.path().join("link")).expect("untracked link");

	let reply = fixture.capture(request(true));
	let bytes = fixture.blob_bytes(&reply.manifest_hash);
	assert!(bytes.starts_with(b"OMPWS2\0\0\0\0\0"), "the capture keeps the OMPWS2 bytes");
	let entries = omp_exec::capture_entries(&bytes).expect("the execution decoder reads it");
	let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
	assert!(paths.contains(&"src/a.txt"));
	assert!(!paths.iter().any(|path| *path == "link" || *path == "empty"));
}

/// ADR 0073 D7: a binary that writes `OMPWS3` rejects an `OMPWS2` snapshot
/// manifest with `manifest magic mismatch`. There is no legacy reader.
#[cfg(unix)]
#[tokio::test]
async fn an_ompws2_snapshot_manifest_is_rejected_with_magic_mismatch() {
	let fixture = Fixture::new().await;
	fixture.write("a.txt", b"a\n");
	let content = fixture.blobs.put(b"a\n").expect("content blob");
	let mut manifest = b"OMPWS2\0".to_vec();
	manifest.extend_from_slice(&0_u32.to_be_bytes());
	manifest.extend_from_slice(&5_u32.to_be_bytes());
	manifest.extend_from_slice(b"a.txt");
	manifest.extend_from_slice(&0o644_u32.to_be_bytes());
	manifest.extend_from_slice(&content.hash);
	let stored = fixture.blobs.put(&manifest).expect("manifest blob");
	let id: String = stored
		.hash
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect();

	// A record in the layout the binary wrote before S3: no `files` field.
	let root_uri = url::Url::from_file_path(fs::canonicalize(fixture.path()).expect("root"))
		.expect("root URI")
		.to_string();
	let record = serde_json::json!({
		"version": 1,
		"snapshot_id": id,
		"manifest_hash": stored.hash.to_vec(),
		"generation": 1,
		"label": null,
		"created_ms": 0,
		"root_uri": root_uri,
		"parent_snapshot_id": null,
		"tree_hash": id,
		"entry_count": 1,
		"bytes": 2,
		"partial": false,
	});
	fs::write(
		fixture
			.state_path()
			.join("worktrees")
			.join(".snapshots")
			.join("ompws2.json"),
		record.to_string(),
	)
	.expect("snapshot record");

	let fixture = fixture.reopen().await;
	let error = fixture
		.operations
		.restore(
			&omp_proto::env::v1::RestoreWorkspace {
				snapshot_id: id,
				dry_run: true,
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			},
			&CancellationToken::new(),
		)
		.await
		.expect_err("an OMPWS2 manifest must be refused");
	assert!(error.to_string().contains("manifest magic mismatch"), "{error}");
}

/// ADR 0073 S3 decision (D3, D4): a view of some paths replays only the links
/// under them, as S2 did. A link outside those paths stays out, even when its
/// target lies inside them, and a link that reaches a path through a link
/// outside the view stays omitted.
#[cfg(unix)]
#[tokio::test]
async fn a_view_of_some_paths_keeps_the_links_s2_omitted() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	symlink("src/a.txt", fixture.path().join("outside")).expect("link outside the paths");
	symlink("src", fixture.path().join("dir")).expect("directory link outside the paths");
	symlink("../dir/a.txt", fixture.path().join("src/via")).expect("link through that link");
	symlink("a.txt", fixture.path().join("src/kept")).expect("link inside the paths");

	let (_, view) = create_view_of(&fixture.operations, "some-paths", &["src"]);
	for omitted in ["outside", "dir", "src/via"] {
		assert!(
			fs::symlink_metadata(view.join(omitted)).is_err(),
			"{omitted} must stay out of a view of src (ADR 0073 D3, D4)"
		);
	}
	assert_eq!(fs::read_link(view.join("src/kept")).expect("kept link"), Path::new("a.txt"));
}

/// ADR 0073 S3 (item 4, D2): a non-forced destroy compares every kind, so a
/// view holding a link the child made is dirty and is refused.
#[cfg(unix)]
#[tokio::test]
async fn non_forced_destroy_refuses_a_view_holding_a_child_made_link() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "child-link", &[]);
	symlink("src/a.txt", view.join("child-link")).expect("child link");

	let error = destroy(&fixture.operations, &created.id, false)
		.expect_err("a link the child made is unmerged work");
	assert!(error.to_string().contains("unmerged changes"), "{error}");
	assert!(fs::symlink_metadata(view.join("child-link")).is_ok(), "the view is kept");
}

/// ADR 0073 S3 (item 4, D2): the same as the link test, for an empty directory
/// the child made.
#[cfg(unix)]
#[tokio::test]
async fn non_forced_destroy_refuses_a_view_holding_a_child_made_empty_directory() {
	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "child-dir", &[]);
	fs::create_dir(view.join("child-dir")).expect("child directory");

	let error = destroy(&fixture.operations, &created.id, false)
		.expect_err("an empty directory the child made is unmerged work");
	assert!(error.to_string().contains("unmerged changes"), "{error}");
	assert!(view.join("child-dir").is_dir(), "the view is kept");
}

/// ADR 0073 S3 control: an untouched view of a tree with links and leaf
/// directories is clean, so a non-forced destroy removes it.
#[cfg(unix)]
#[tokio::test]
async fn non_forced_destroy_removes_an_untouched_view_of_a_tree_with_links_and_directories() {
	use std::os::unix::fs::symlink;

	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	fs::create_dir(fixture.path().join("empty")).expect("empty directory");
	symlink("src/a.txt", fixture.path().join("link")).expect("link");

	let (created, view) = create_view_of(&fixture.operations, "untouched", &[]);
	assert!(fs::symlink_metadata(view.join("link")).is_ok_and(|meta| meta.file_type().is_symlink()));
	assert!(fs::symlink_metadata(view.join("empty")).is_ok_and(|meta| meta.is_dir()));
	destroy(&fixture.operations, &created.id, false).expect("an untouched view is clean");
	assert!(fs::symlink_metadata(&view).is_err(), "the view is removed");
}

#[tokio::test]
async fn manifest_digest_is_deterministic_and_content_sensitive() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	fixture.write("new.txt", b"untracked\n");
	let first = fixture.capture(request(true));
	let second = fixture.capture(request(true));
	assert_eq!(first.manifest_hash, second.manifest_hash);
	assert_eq!(first.manifest_size, second.manifest_size);
	assert_eq!((first.files, first.bytes), (second.files, second.bytes));

	fixture.write("new.txt", b"changed\n");
	assert_ne!(fixture.capture(request(true)).manifest_hash, first.manifest_hash);
}

#[tokio::test]
async fn capture_publishes_no_generation_or_snapshot_record() {
	let fixture = Fixture::new().await;
	fixture.commit_baseline();
	let list = ListWorkspaceSnapshots {
		limit: 10,
		wire_revision: omp_proto::SCHEMA_REV,
		..Default::default()
	};
	let before = fixture
		.operations
		.list_snapshots(&list)
		.expect("list before");
	assert!(before.snapshots.is_empty());

	fixture.capture(request(true));
	assert!(
		fixture
			.operations
			.list_snapshots(&list)
			.expect("list after capture")
			.snapshots
			.is_empty(),
		"capture published a snapshot record"
	);

	let snapshot = fixture
		.operations
		.snapshot(
			&omp_proto::env::v1::SnapshotWorkspace {
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			},
			&CancellationToken::new(),
		)
		.expect("snapshot");
	fixture.capture(request(true));
	fixture.write("later.txt", b"after\n");
	fixture.capture(request(true));
	let after = fixture
		.operations
		.list_snapshots(&list)
		.expect("list after");
	assert_eq!(after.snapshots.len(), 1);
	assert_eq!(after.snapshots[0].generation, snapshot.generation);
}

#[tokio::test]
async fn capture_requires_a_git_repository_and_the_current_wire_revision() {
	let fixture = Fixture::new().await;
	assert!(matches!(
		fixture
			.operations
			.capture_inputs(&request(true), &CancellationToken::new()),
		Err(WorkspaceOperationError::NotARepository)
	));
	fixture.commit_baseline();
	assert!(matches!(
		fixture.operations.capture_inputs(
			&CaptureInputsRequest { wire_revision: 0, ..Default::default() },
			&CancellationToken::new()
		),
		Err(WorkspaceOperationError::WireRevision)
	));
}

/// ADR 0073 S4 (D6). A tree shape at one path. A directory with a child is
/// its own shape: any entry beneath a path makes it a directory for the kind
/// compare.
#[derive(Clone, Copy, Debug)]
enum Shape {
	File,
	Directory,
	DirectoryWithChild,
	Link,
}

#[cfg(unix)]
fn place(root: &Path, relative: &str, shape: Shape) {
	use std::os::unix::fs::symlink;
	let at = root.join(relative);
	match shape {
		Shape::File => fs::write(&at, b"file\n").expect("file"),
		Shape::Directory => fs::create_dir(&at).expect("directory"),
		Shape::DirectoryWithChild => {
			fs::create_dir(&at).expect("directory");
			fs::write(at.join("child.txt"), b"child\n").expect("child file");
		},
		Shape::Link => symlink("target.txt", &at).expect("link"),
	}
}

#[cfg(unix)]
fn clear(root: &Path, relative: &str, shape: Shape) {
	let at = root.join(relative);
	match shape {
		Shape::File | Shape::Link => fs::remove_file(&at).expect("remove entry"),
		Shape::Directory => fs::remove_dir(&at).expect("remove directory"),
		Shape::DirectoryWithChild => fs::remove_dir_all(&at).expect("remove directory tree"),
	}
}

/// What a path holds: its kind, link target, directory listing or file body.
#[cfg(unix)]
fn describe(path: &Path) -> String {
	let Ok(meta) = fs::symlink_metadata(path) else {
		return "missing".to_owned();
	};
	if meta.file_type().is_symlink() {
		format!("link:{}", fs::read_link(path).expect("link target").display())
	} else if meta.is_dir() {
		let mut names: Vec<String> = fs::read_dir(path)
			.expect("directory")
			.map(|entry| {
				entry
					.expect("entry")
					.file_name()
					.to_string_lossy()
					.into_owned()
			})
			.collect();
		names.sort();
		format!("dir:{names:?}")
	} else {
		format!("file:{}", String::from_utf8_lossy(&fs::read(path).expect("file")))
	}
}

async fn merge_patch(operations: &WorkspaceOperations, id: &str) -> WorktreeMerge {
	operations
		.merge_worktree(
			&MergeWorktree { id: id.to_owned(), mode: MergeMode::Patch as i32, ..Default::default() },
			&CancellationToken::new(),
		)
		.await
		.expect("patch merge")
}

fn conflict_at<'a>(merge: &'a WorktreeMerge, path: &str) -> Option<&'a WorkspaceConflict> {
	merge
		.conflicts
		.iter()
		.find(|conflict| conflict.path == path)
}

/// The base holds `x` as `base`; the child replaces it with `child`. The
/// merge must conflict at `x` as a kind change and leave the parent's `x`
/// exactly as it was.
#[cfg(unix)]
async fn kind_change_conflicts(base: Shape, child: Shape) {
	let fixture = Fixture::new().await;
	fixture.write("keep.txt", b"keep\n");
	place(fixture.path(), "x", base);
	let name = format!("kind-{base:?}-to-{child:?}").to_lowercase();
	let (created, view) = create_view_of(&fixture.operations, &name, &[]);
	clear(&view, "x", base);
	place(&view, "x", child);
	let before = describe(&fixture.path().join("x"));
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict = conflict_at(&merge, "x")
		.unwrap_or_else(|| panic!("{base:?} -> {child:?} must conflict at x: {:?}", merge.conflicts));
	assert_eq!(conflict.reason, ConflictReason::PathChanged as i32, "{conflict:?}");
	assert_eq!(
		describe(&fixture.path().join("x")),
		before,
		"{base:?} -> {child:?} changed the parent"
	);
}

/// S4 kind-change matrix. Each test is one ordered pair of distinct kinds,
/// base to child.
#[cfg(unix)]
#[tokio::test]
async fn kind_change_file_to_directory_is_a_conflict() {
	kind_change_conflicts(Shape::File, Shape::Directory).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_file_to_directory_with_children_is_a_conflict() {
	kind_change_conflicts(Shape::File, Shape::DirectoryWithChild).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_file_to_link_is_a_conflict() {
	kind_change_conflicts(Shape::File, Shape::Link).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_directory_to_file_is_a_conflict() {
	kind_change_conflicts(Shape::Directory, Shape::File).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_directory_with_children_to_file_is_a_conflict() {
	kind_change_conflicts(Shape::DirectoryWithChild, Shape::File).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_directory_to_link_is_a_conflict() {
	kind_change_conflicts(Shape::Directory, Shape::Link).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_directory_with_children_to_link_is_a_conflict() {
	kind_change_conflicts(Shape::DirectoryWithChild, Shape::Link).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_link_to_file_is_a_conflict() {
	kind_change_conflicts(Shape::Link, Shape::File).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_link_to_directory_is_a_conflict() {
	kind_change_conflicts(Shape::Link, Shape::Directory).await;
}

#[cfg(unix)]
#[tokio::test]
async fn kind_change_link_to_directory_with_children_is_a_conflict() {
	kind_change_conflicts(Shape::Link, Shape::DirectoryWithChild).await;
}

/// S4 (D3, D6): a link the view omitted because it escapes the root is written
/// again by the child. A child-made escaping link is OutsideRoot.
#[cfg(unix)]
#[tokio::test]
async fn child_link_that_escapes_the_root_is_outside_root_at_an_omitted_path() {
	use std::os::unix::fs::symlink;
	let fixture = Fixture::new().await;
	fixture.write("keep.txt", b"keep\n");
	symlink("../outside-the-root", fixture.path().join("esc")).expect("escaping base link");
	let (created, view) = create_view_of(&fixture.operations, "escape", &[]);
	assert!(
		fs::symlink_metadata(view.join("esc")).is_err(),
		"an escaping link is omitted from the view (ADR 0073 D3)"
	);
	symlink("../outside-the-root", view.join("esc")).expect("child link");
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict = conflict_at(&merge, "esc")
		.unwrap_or_else(|| panic!("an escaping child link must conflict: {:?}", merge.conflicts));
	assert_eq!(conflict.reason, ConflictReason::OutsideRoot as i32, "{conflict:?}");
	assert_eq!(
		describe(&fixture.path().join("esc")),
		"link:../outside-the-root",
		"the parent link is unchanged"
	);
}

/// S4 (D3, D6): the child's link resolves through a link that exists only in
/// the parent. The classification reads the whole merge target, so the link is
/// OutsideRoot with the detail `via-symlink`.
#[cfg(unix)]
#[tokio::test]
async fn child_link_through_a_parent_only_link_is_outside_root_via_symlink() {
	use std::os::unix::fs::symlink;
	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "via", &[]);
	symlink("src", fixture.path().join("vendor")).expect("parent-only link");
	symlink("vendor/a.txt", view.join("l")).expect("child link through it");
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict = conflict_at(&merge, "l").unwrap_or_else(|| {
		panic!("a child link through a parent link must conflict: {:?}", merge.conflicts)
	});
	assert_eq!(conflict.reason, ConflictReason::OutsideRoot as i32, "{conflict:?}");
	assert!(
		conflict
			.detail
			.as_deref()
			.is_some_and(|detail| detail.contains("via-symlink")),
		"{conflict:?}"
	);
	assert!(
		fs::symlink_metadata(fixture.path().join("l")).is_err(),
		"nothing was written to the parent"
	);
}

/// The case-folding variant of the test above. It needs a case-folding volume,
/// so it is compiled for macOS only (APFS).
#[cfg(target_os = "macos")]
#[tokio::test]
async fn child_link_through_a_case_folded_parent_only_link_is_outside_root_via_symlink() {
	use std::os::unix::fs::symlink;
	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "folded", &[]);
	symlink("src", fixture.path().join("Vendor")).expect("parent-only link");
	symlink("vendor/a.txt", view.join("l")).expect("child link through it");
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict =
		conflict_at(&merge, "l").expect("a case-folded link through a parent link must conflict");
	assert_eq!(conflict.reason, ConflictReason::OutsideRoot as i32, "{conflict:?}");
	assert!(
		conflict
			.detail
			.as_deref()
			.is_some_and(|detail| detail.contains("via-symlink"))
	);
}

/// S4 (D6, O5): a child link whose target has `..` is not in normal form. It
/// is refused as PathChanged with the detail `unverbatim`.
#[cfg(unix)]
#[tokio::test]
async fn child_link_whose_target_has_dot_dot_is_pathchanged_unverbatim() {
	use std::os::unix::fs::symlink;
	let fixture = Fixture::new().await;
	fixture.write("src/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "dotdot", &[]);
	symlink("src/../src/a.txt", view.join("d")).expect("child link");
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict = conflict_at(&merge, "d")
		.unwrap_or_else(|| panic!("a child link with .. must conflict: {:?}", merge.conflicts));
	assert_eq!(conflict.reason, ConflictReason::PathChanged as i32, "{conflict:?}");
	assert_eq!(conflict.detail.as_deref(), Some("unverbatim"), "{conflict:?}");
	assert!(fs::symlink_metadata(fixture.path().join("d")).is_err(), "nothing was written");
}

/// S4 (D6): the child removes an empty directory the base held, and the parent
/// has since put a file in it. The rmdir cannot succeed, so the path is
/// PathChanged and the parent file survives.
#[cfg(unix)]
#[tokio::test]
async fn removing_a_directory_the_parent_filled_is_pathchanged() {
	let fixture = Fixture::new().await;
	fs::create_dir(fixture.path().join("e")).expect("base directory");
	let (created, view) = create_view_of(&fixture.operations, "rmdir", &[]);
	fs::remove_dir(view.join("e")).expect("child removes the empty directory");
	fixture.write("e/parent.txt", b"parent\n");
	let merge = within(merge_patch(&fixture.operations, &created.id)).await;
	let conflict = conflict_at(&merge, "e")
		.unwrap_or_else(|| panic!("a non-empty rmdir must conflict: {:?}", merge.conflicts));
	assert_eq!(conflict.reason, ConflictReason::PathChanged as i32, "{conflict:?}");
	assert_eq!(fs::read(fixture.path().join("e/parent.txt")).expect("parent file"), b"parent\n");
}

/// ADR 0073 D7: a merge loads its base as `OMPWS3` only. A worktree whose
/// recorded base is an `OMPWS2` manifest is refused with the magic mismatch.
#[cfg(unix)]
#[tokio::test]
async fn a_pre_s3_base_is_refused_when_the_merge_loads_it() {
	let fixture = Fixture::new().await;
	fixture.write("a.txt", b"a\n");
	let (created, _view) = create_view_of(&fixture.operations, "pre-s3", &[]);
	let content = fixture.blobs.put(b"a\n").expect("content blob");
	let mut manifest = b"OMPWS2\0".to_vec();
	manifest.extend_from_slice(&0_u32.to_be_bytes());
	manifest.extend_from_slice(&5_u32.to_be_bytes());
	manifest.extend_from_slice(b"a.txt");
	manifest.extend_from_slice(&0o644_u32.to_be_bytes());
	manifest.extend_from_slice(&content.hash);
	let stored = fixture.blobs.put(&manifest).expect("manifest blob");
	let id: String = stored
		.hash
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect();
	let record_path = fixture
		.state_path()
		.join("worktrees")
		.join(".records")
		.join(format!("{}.json", created.id));
	let mut record: serde_json::Value =
		serde_json::from_slice(&fs::read(&record_path).expect("worktree record"))
			.expect("record json");
	record["base"] = serde_json::Value::String(id);
	fs::write(&record_path, record.to_string()).expect("rewrite record base");
	let fixture = fixture.reopen().await;
	let error = fixture
		.operations
		.merge_worktree(
			&MergeWorktree {
				id: created.id.clone(),
				mode: MergeMode::Patch as i32,
				..Default::default()
			},
			&CancellationToken::new(),
		)
		.await
		.expect_err("an OMPWS2 base must be refused");
	assert!(error.to_string().contains("manifest magic mismatch"), "{error}");
}

/// ADR 0073 D6: the child deletes every file of a directory that the base holds
/// only as the parent of those files. The files are deleted, and the directory
/// stays, because the base does not record it as a directory of its own.
#[cfg(unix)]
#[tokio::test]
async fn deleting_the_files_of_a_directory_keeps_the_directory() {
	let fixture = Fixture::new().await;
	fixture.write("dir/a.txt", b"a\n");
	fixture.write("dir/b.txt", b"b\n");
	let (created, view) = create_view_of(&fixture.operations, "emptied", &[]);
	fs::remove_file(view.join("dir/a.txt")).expect("child removes a.txt");
	fs::remove_file(view.join("dir/b.txt")).expect("child removes b.txt");

	let merge = within(merge_patch(&fixture.operations, &created.id)).await;

	assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
	assert!(fs::symlink_metadata(fixture.path().join("dir/a.txt")).is_err(), "a.txt is deleted");
	assert!(fs::symlink_metadata(fixture.path().join("dir/b.txt")).is_err(), "b.txt is deleted");
	assert!(fixture.path().join("dir").is_dir(), "the emptied directory stays (ADR 0073 D6)");
}

/// ADR 0073 D6: the child removes a whole directory that the base holds only as
/// the parent of its files. The files are deleted, and the directory is not
/// removed, because the base does not record it as a directory of its own.
#[cfg(unix)]
#[tokio::test]
async fn removing_a_directory_of_files_deletes_them_and_keeps_the_directory() {
	let fixture = Fixture::new().await;
	fixture.write("dir/a.txt", b"a\n");
	let (created, view) = create_view_of(&fixture.operations, "removed", &[]);
	fs::remove_dir_all(view.join("dir")).expect("child removes the directory");

	let merge = within(merge_patch(&fixture.operations, &created.id)).await;

	assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
	assert!(fs::symlink_metadata(fixture.path().join("dir/a.txt")).is_err(), "a.txt is deleted");
	assert!(fixture.path().join("dir").is_dir(), "the directory stays (ADR 0073 D6)");
}
