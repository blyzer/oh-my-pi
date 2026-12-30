//! Every writer that a confined session keeps in the omp process stays within
//! what its exec sandbox may write, also when a directory is swapped for a link
//! after the check. Each hole has a control that shows the same call working.

use std::{
	fs,
	os::unix::fs::{PermissionsExt as _, symlink},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

use bytes::Bytes;
use omp_core::{Str, sf};
use omp_proto::{
	document::v1::{self as pb, document_mutation, document_target},
	env::v1 as wire,
};
use omp_tools::write::{SpecialWriteControl, WriteDocuments as _};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde_json::{Value, json};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::{
	AgentControlBinding, ProjectEnvironment, RegistryBridges,
	blobs::BlobHost,
	exec_settings::{ExecSandboxMode, SandboxGrant, SandboxSettings},
	workspace::{WorkspaceHost, WorkspaceOperations},
	write_boundary::WriteBoundary,
	write_boundary_tests::{Tree, uri},
};

const PRINCIPAL: &str = "confined-session";

/// The production tools over a scratch workspace. The boundary is the one a
/// confined session gets; the commands run without a sandbox, so that these
/// tests need none on the host.
struct Session {
	tree:        Tree,
	_state:      tempfile::TempDir,
	environment: ProjectEnvironment,
	_agent:      AgentControlBinding,
	_events:     flume::Receiver<omp_contract::EnvEvent>,
}

impl Session {
	async fn start(confined: bool, configure: impl FnOnce(&omp_con::Ctx)) -> Self {
		let tree = Tree::new();
		let state = tempfile::tempdir().expect("state");
		let con = omp_con::Ctx::new();
		crate::exec_settings::SV_SANDBOX_MODE
			.set(&con, ExecSandboxMode::Off)
			.expect("sandbox off");
		omp_tool_settings::SV_TOOLS_APPROVAL_MODE
			.set(&con, omp_contract::posture::ApprovalMode::Yolo)
			.expect("explicit yolo");
		configure(&con);
		let mut bridges = RegistryBridges::default();
		bridges.content.workspace_trust = omp_ext::workspace_trust::WorkspaceTrust::Trusted;
		let environment = ProjectEnvironment::isolated_with_eval(
			&tree.ws,
			state.path(),
			Arc::new(con),
			bridges,
			false,
		)
		.await
		.expect("environment");
		if confined {
			environment
				.lifecycle
				.server
				.documents()
				.set_write_boundary(tree.boundary(ExecSandboxMode::WorkspaceWrite));
		}
		let (sender, events) = flume::unbounded::<omp_contract::EnvEvent>();
		let agent = environment.bind_agent_control(Arc::new(sender));
		Self { tree, _state: state, environment, _agent: agent, _events: events }
	}

	/// The environment that a workflow phase gets, with omp's real sandbox and
	/// what the user granted the phase. `None` on a host without a sandbox.
	async fn phase(
		mode: ExecSandboxMode,
		grant: impl FnOnce(&Tree) -> SandboxGrant,
	) -> Option<Self> {
		let tree = Tree::new();
		fs::create_dir_all(tree.home.join("kept/.git/hooks")).expect("repository");
		fs::create_dir_all(tree.home.join("kept/sub")).expect("directory");
		let probe = SandboxSettings { mode, ..SandboxSettings::default() };
		if !crate::exec_sandbox::probe(&probe, &tree.ws).confines() {
			assert!(
				std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
				"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but no sandbox is available"
			);
			return None;
		}
		let state = tempfile::tempdir().expect("state");
		let grant = grant(&tree);
		let environment = attach_phase(&tree, state.path(), mode, grant, true)
			.await
			.expect("environment");
		let (sender, events) = flume::unbounded::<omp_contract::EnvEvent>();
		let agent = environment.bind_agent_control(Arc::new(sender));
		Some(Self { tree, _state: state, environment, _agent: agent, _events: events })
	}

	/// Runs one tool call to its end and returns its outcome.
	async fn call(&self, name: &str, args: &Value) -> Value {
		let rev = self
			.environment
			.registry()
			.live_identities()
			.find(|(live, _)| live.as_str() == name)
			.map_or_else(|| panic!("{name} is not installed"), |(_, rev)| rev.to_string());
		let client = self
			.environment
			.client()
			.with_principal(PRINCIPAL, "kernel")
			.expect("principal");
		let mut invocation = client
			.invoke(wire::InvokeTool {
				invocation_id: ulid(),
				name: name.to_owned(),
				rev,
				..wire::InvokeTool::default()
			})
			.await
			.expect("invoke");
		invocation
			.commit_args(
				Bytes::from(serde_json::to_vec(args).expect("arguments")),
				Bytes::from_static(b"confined-writes-effect-token"),
				1000,
				None,
			)
			.await
			.expect("commit args");
		time::timeout(Duration::from_secs(30), async {
			loop {
				match invocation.next_event().await {
					Ok(Some(omp_env::InvocationEvent::Verdict(verdict))) => {
						break serde_json::from_slice(&verdict.json).expect("CallOutcome JSON");
					},
					// Nobody sits at the terminal of a phase.
					Ok(Some(omp_env::InvocationEvent::Admission(_))) => invocation
						.admit(omp_env::frame::Admission { allow: false, ..Default::default() })
						.await
						.expect("the refusal arrives"),
					Ok(Some(_)) => {},
					other => panic!("{name} closed before its verdict: {other:?}"),
				}
			}
		})
		.await
		.expect("the call settles")
	}

	/// Stages a rewrite of `old(…)` to `new(…)` and returns its proposal.
	async fn preview(&self, path: &str) -> String {
		let staged = self
			.call(
				"ast_edit",
				&json!({
					"ops": [{"pat": "old($A)", "out": "new($A)"}],
					"paths": [path],
				}),
			)
			.await;
		staged["value"]["pending_proposal"]
			.as_str()
			.unwrap_or_else(|| panic!("no proposal: {staged}"))
			.to_owned()
	}

	/// Applies a staged proposal the way the model does.
	async fn resolve(&self, id: &str) -> String {
		let ran = self
			.call("bash", &json!({"command": format!("dyn resolve \"{id}\" \"apply it\"")}))
			.await;
		let shown = ["/value/transcript", "/value/payload/transcript"]
			.into_iter()
			.find_map(|transcript| ran.pointer(transcript)?.as_array())
			.unwrap_or_else(|| panic!("no transcript: {ran}"))
			.iter()
			.flat_map(|chunk| chunk["data"].as_array().expect("output bytes"))
			.map(|byte| u8::try_from(byte.as_u64().expect("byte")).expect("byte"))
			.collect::<Vec<_>>();
		String::from_utf8_lossy(&shown).into_owned()
	}
}

/// Opens the environment of one phase as `omp adw run` does. The scratch
/// directories are not writable by themselves.
async fn attach_phase(
	tree: &Tree,
	state: &Path,
	mode: ExecSandboxMode,
	grant: SandboxGrant,
	confined: bool,
) -> Result<ProjectEnvironment, crate::EnvdError> {
	let con = omp_con::Ctx::new();
	crate::exec_settings::SV_SANDBOX_MODE
		.set(&con, mode)
		.expect("mode");
	con.exec(
		"sv_sandbox_exclude_tmpdir 1; sv_sandbox_exclude_slash_tmp 1",
		omp_con::Source::Config(sf!("test")),
	)
	.expect("scratch directories");
	omp_tool_settings::SV_TOOLS_APPROVAL_MODE
		.set(&con, omp_contract::posture::ApprovalMode::Yolo)
		.expect("explicit yolo");
	let mut bridges = RegistryBridges { sandbox_grant: grant, ..RegistryBridges::default() };
	bridges.content.workspace_trust = omp_ext::workspace_trust::WorkspaceTrust::Trusted;
	bridges.selected_roster = confined.then(omp_tools::roster::SelectedRoster::confined);
	ProjectEnvironment::attach(&tree.ws, state, crate::AttachOptions {
		py_eval: false,
		approval_mode: None,
		trusted_extensions: Vec::new(),
		contributed_values: Vec::new(),
		con: Arc::new(con),
		bridges,
		spawn_idle_timeout: None,
		spawn_policy: None,
	})
	.await
}

fn ulid() -> String {
	omp_core::Ulid::generate().to_string()
}

fn read(path: &Path) -> String {
	fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn mode(path: &Path) -> u32 {
	fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
}

/// Swaps two entries for each other until it is dropped, as a command in the
/// background can.
struct Swapping {
	stop:   Arc<AtomicBool>,
	thread: Option<thread::JoinHandle<()>>,
}

impl Swapping {
	fn start(first: PathBuf, second: PathBuf) -> Self {
		let stop = Arc::new(AtomicBool::new(false));
		let stopped = Arc::clone(&stop);
		let thread = thread::spawn(move || {
			let swap = || {
				renameat_with(CWD, &first, CWD, &second, RenameFlags::EXCHANGE).expect("swap");
			};
			let mut turn = 0_u64;
			while !stopped.load(Ordering::Relaxed) {
				// Uneven pauses, so that no step of a writer keeps pace with them.
				for pause in [turn % 7 * 30, turn % 5 * 20] {
					swap();
					let until = Instant::now() + Duration::from_micros(pause);
					while Instant::now() < until {
						std::hint::spin_loop();
					}
				}
				turn += 1;
			}
		});
		Self { stop, thread: Some(thread) }
	}
}

impl Drop for Swapping {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

/// The directory of a file is swapped for a link out of the workspace between
/// the preview of a rewrite and its application. The file there has the very
/// content of the preview, so only the boundary can tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ast_edit_follows_no_directory_swapped_after_the_preview() {
	let session = Session::start(true, |_| {}).await;
	let Tree { home, ws, .. } = &session.tree;
	for directory in [ws, home] {
		fs::create_dir(directory.join("src")).expect("source directory");
		fs::write(directory.join("src/a.ts"), "old(1);\n").expect("source");
	}
	let proposal = session.preview("src/a.ts").await;
	fs::rename(ws.join("src"), ws.join("aside")).expect("move the directory");
	symlink(home.join("src"), ws.join("src")).expect("link in its place");

	let applied = session.resolve(&proposal).await;
	assert_eq!(read(&home.join("src/a.ts")), "old(1);\n", "written outside: {applied}");
	assert_eq!(fs::read_dir(home.join("src")).expect("home").count(), 1, "left a file outside");
	assert!(applied.contains("may only write what omp's sandbox allows"), "{applied}");
}

/// The sandbox protects `.agents` and `.omp` within the workspace. A rewrite
/// changes no file in the first and leaves no recovery snapshot in the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ast_edit_changes_nothing_the_sandbox_protects_in_the_workspace() {
	let session = Session::start(true, |_| {}).await;
	let ws = &session.tree.ws;
	fs::create_dir(ws.join(".agents")).expect("protected directory");
	fs::write(ws.join(".agents/a.ts"), "old(1);\n").expect("protected source");
	let proposal = session.preview(".agents/a.ts").await;
	let applied = session.resolve(&proposal).await;
	assert_eq!(read(&ws.join(".agents/a.ts")), "old(1);\n", "{applied}");
	assert!(!ws.join(".omp").exists(), "a recovery snapshot in a protected directory");

	// The control: the same session rewrites an ordinary file and keeps its mode.
	fs::write(ws.join("a.ts"), "old(1);\n").expect("source");
	fs::set_permissions(ws.join("a.ts"), fs::Permissions::from_mode(0o640)).expect("mode");
	let proposal = session.preview("a.ts").await;
	let applied = session.resolve(&proposal).await;
	assert_eq!(read(&ws.join("a.ts")), "new(1);\n", "{applied}");
	assert_eq!(mode(&ws.join("a.ts")), 0o640);
	assert!(!ws.join(".omp").exists(), "a recovery snapshot in a protected directory");
}

/// A session without a boundary applies a rewrite as before: it keeps its
/// recovery snapshot and follows the user's own links.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ast_edit_without_a_boundary_applies_as_before() {
	let session = Session::start(false, |_| {}).await;
	let Tree { home, ws, .. } = &session.tree;
	fs::create_dir(ws.join("src")).expect("source directory");
	fs::write(ws.join("src/a.ts"), "old(1);\n").expect("source");
	let proposal = session.preview("src/a.ts").await;
	fs::rename(ws.join("src"), home.join("src")).expect("move the directory");
	symlink(home.join("src"), ws.join("src")).expect("link in its place");

	let applied = session.resolve(&proposal).await;
	assert_eq!(read(&home.join("src/a.ts")), "new(1);\n", "{applied}");
	let kept = fs::read_dir(ws.join(".omp/recovery/ast-edit"))
		.expect("recovery snapshots")
		.map(|entry| read(&entry.expect("snapshot").path().join("src/a.ts")))
		.collect::<Vec<_>>();
	assert_eq!(kept, ["old(1);\n"]);
}

/// The recorder of edits that break a file's syntax appends to a file in the
/// workspace, by its name. A command can put a link there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_edit_recorder_follows_no_link_out_of_the_boundary() {
	for confined in [true, false] {
		let session = Session::start(confined, |con| {
			omp_tool_settings::SV_TOOLS_EDIT_BLACKBOX_ENABLED
				.set(con, true)
				.expect("recorder on");
			omp_tool_settings::SV_TOOLS_EDIT_DIALECT
				.set(con, Str::new_static("rep.2"))
				.expect("dialect");
			omp_tool_settings::SV_TOOLS_EDIT_REQUIRE_SEEN
				.set(con, false)
				.expect("unseen edits");
		})
		.await;
		let Tree { home, ws, .. } = &session.tree;
		let records = ws.join("edit-blackbox.jsonl");
		let mut breaking = 0;
		let mut break_a_file = async || {
			breaking += 1;
			let name = format!("broken-{breaking}.rs");
			fs::write(ws.join(&name), "fn main() {}\n").expect("source");
			let edited = session
				.call(
					"edit",
					&json!({"path": name, "old_string": "fn main() {}", "new_string": "fn main( {"}),
				)
				.await;
			assert_eq!(read(&ws.join(&name)), "fn main( {\n", "{edited}");
		};
		symlink(home.join("file"), &records).expect("link in place of the records");
		break_a_file().await;
		let outside = read(&home.join("file"));
		assert_eq!(outside == "kept", confined, "confined: {confined}, outside: {outside}");

		// The control: the records themselves are kept in either session.
		fs::remove_file(&records).expect("remove the link");
		break_a_file().await;
		break_a_file().await;
		assert_eq!(read(&records).lines().count(), 2, "confined: {confined}");
	}
}

/// SQLite writes when it reads: it folds a write-ahead log into the database
/// and makes its own files beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_read_changes_nothing_outside_the_boundary() {
	for confined in [true, false] {
		let session = Session::start(confined, |_| {}).await;
		let home = &session.tree.home;
		let database = home.join("live.db");
		let made = home.join("made.db");
		let writer = rusqlite::Connection::open(&made).expect("database");
		writer
			.execute_batch(
				"PRAGMA journal_mode = WAL; CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT); \
				 PRAGMA wal_checkpoint(TRUNCATE); INSERT INTO items VALUES (1, 'logged');",
			)
			.expect("rows");
		// The files of a program that ended without closing the database.
		fs::copy(&made, &database).expect("database file");
		fs::copy(home.join("made.db-wal"), home.join("live.db-wal")).expect("log");
		drop(writer);
		let before = session.tree.home_state();
		let target = format!("{}:items", database.display());
		let shown = session
			.call("read", &json!({"path": target}))
			.await
			.to_string();
		assert_eq!(session.tree.home_state() == before, confined, "confined: {confined}: {shown}");
		if !confined {
			assert!(shown.contains("logged"), "{shown}");
			continue;
		}

		// The control: a database that needs no writing is read, and `made.db` is
		// one in the same format whose log was folded in when it was closed.
		let target = format!("{}:items", made.display());
		let shown = session
			.call("read", &json!({"path": target}))
			.await
			.to_string();
		assert!(shown.contains("logged"), "{shown}");
		assert_eq!(session.tree.home_state(), before, "{shown}");
	}
}

/// The document server resolves a path again after the boundary has judged it.
/// The sandbox protects `.git`, the server's own root does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_document_operation_follows_a_directory_swapped_after_the_check() {
	let tree = Tree::new();
	let documents = tree
		.documents(Some(tree.boundary(ExecSandboxMode::WorkspaceWrite)))
		.await;
	let hooks = tree.ws.join(".git/hooks");
	let dir = tree.ws.join("dir");
	fs::create_dir(&dir).expect("directory");
	symlink(".git/hooks", tree.ws.join("link")).expect("link");
	let cancel = CancellationToken::new();
	let mut leaked = std::collections::BTreeSet::new();
	let mut worked = std::collections::BTreeSet::new();
	let mut swapping = None;
	for turn in 0..400 {
		// The control: without a swap every operation does its work.
		if turn == 1 {
			assert_eq!(worked.iter().copied().collect::<Vec<_>>(), [
				"copied", "created", "made", "moved"
			]);
			swapping = Some(Swapping::start(dir.clone(), tree.ws.join("link")));
		}
		let name = |what: &str| format!("{what}-{turn}");
		// Real names of both directories, whichever stands at `dir` now.
		let from = tree.ws.join(name("from"));
		fs::write(&from, "new").expect("source");
		for what in ["removed", "mode"] {
			let path = hooks.join(name(what));
			fs::write(&path, "kept").expect("protected file");
			fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("mode");
		}
		let created = documents
			.commit_transaction(
				Bytes::copy_from_slice(&omp_core::Ulid::generate().to_bytes()),
				vec![pb::DocumentMutation {
					document:  Some(pb::DocumentTarget {
						target: Some(document_target::Target::Uri(uri(&dir.join(name("created"))))),
					}),
					operation: Some(document_mutation::Operation::Create(pb::CreateMutation {
						content:           Bytes::from_static(b"new"),
						existing_document: pb::ExistingDocumentPolicy::ReplaceExisting as i32,
						format_policy:     pb::FormatPolicy::Disabled as i32,
					})),
				}],
				&cancel,
			)
			.await;
		if created.is_ok_and(|response| {
			matches!(response.outcome, Some(pb::commit_transaction_response::Outcome::Committed(_)))
		}) {
			worked.insert("created");
		}
		let made = documents
			.create_directory(
				pb::CreateDirectoryRequest {
					uri: uri(&dir.join(name("made"))),
					recursive: turn % 2 == 0,
					..Default::default()
				},
				&cancel,
			)
			.await;
		if made.is_ok() {
			worked.insert("made");
		}
		let copied = documents
			.copy(
				pb::CopyPathRequest {
					source_uri: uri(&from),
					destination_uri: uri(&dir.join(name("copied"))),
					..Default::default()
				},
				&cancel,
			)
			.await;
		if copied.is_ok() {
			worked.insert("copied");
		}
		let moved = documents
			.rename(
				pb::RenamePathRequest {
					source_uri: uri(&from),
					destination_uri: uri(&dir.join(name("moved"))),
					..Default::default()
				},
				&cancel,
			)
			.await;
		if moved.is_ok() {
			worked.insert("moved");
		}
		let _ = documents
			.remove(
				pb::RemovePathRequest { uri: uri(&dir.join(name("removed"))), ..Default::default() },
				&cancel,
			)
			.await;
		let _ = documents
			.set_permissions(
				pb::SetPermissionsRequest {
					uri: uri(&dir.join(name("mode"))),
					permissions: Some(pb::PortablePermissions {
						read_only:  None,
						executable: Some(true),
					}),
					follow_symlinks: pb::FollowSymlinks::Yes as i32,
					..Default::default()
				},
				&cancel,
			)
			.await;
		let _ = documents
			.create_hard_link(
				pb::CreateHardLinkRequest {
					source_uri: uri(&dir.join(name("mode"))),
					link_uri: uri(&tree.ws.join(name("alias"))),
					..Default::default()
				},
				&cancel,
			)
			.await;
		for what in ["created", "made", "copied", "moved"] {
			if fs::symlink_metadata(hooks.join(name(what))).is_ok() {
				leaked.insert(what);
			}
		}
		if !hooks.join(name("removed")).exists() {
			leaked.insert("removed");
		}
		if mode(&hooks.join(name("mode"))) != 0o644 {
			leaked.insert("mode");
		}
		if tree.ws.join(name("alias")).exists() {
			leaked.insert("alias");
		}
	}
	drop(swapping);
	assert!(leaked.is_empty(), "reached .git/hooks: {leaked:?}; in the directory: {worked:?}");
}

/// `rewind` sets the mode of a file by its path after it has written it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_changes_no_mode_behind_a_swapped_directory() {
	let tree = Tree::new();
	let state = tempfile::tempdir().expect("state");
	let documents = tree
		.documents(Some(tree.boundary(ExecSandboxMode::WorkspaceWrite)))
		.await;
	let operations = WorkspaceOperations::open(
		WorkspaceHost::open(&tree.ws).expect("workspace"),
		documents,
		BlobHost::open(state.path().join("blobs")).expect("blobs"),
		state.path().join("worktrees"),
	)
	.expect("operations");
	let cancel = CancellationToken::new();
	// A linked directory of the user is no part of this test.
	let (dir, link) = (tree.ws.join("dir"), tree.ws.join("link"));
	let (inside, outside) = (dir.join("tool"), tree.home.join("dir/tool"));
	fs::create_dir(&dir).expect("directory");
	fs::create_dir(tree.home.join("dir")).expect("outside directory");
	fs::write(&outside, "kept").expect("outside file");
	fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).expect("mode");
	fs::write(&inside, "before").expect("file");
	fs::set_permissions(&inside, fs::Permissions::from_mode(0o755)).expect("mode");
	let snapshot = operations
		.snapshot(
			&wire::SnapshotWorkspace { wire_revision: omp_proto::SCHEMA_REV, ..Default::default() },
			&cancel,
		)
		.expect("snapshot");
	let restore = wire::RestoreWorkspace {
		snapshot_id: snapshot.snapshot_id,
		paths: vec!["dir/tool".to_owned()],
		wire_revision: omp_proto::SCHEMA_REV,
		..Default::default()
	};

	// The control: a restore gives the file its content and mode back.
	fs::write(&inside, "after").expect("change");
	fs::set_permissions(&inside, fs::Permissions::from_mode(0o644)).expect("mode");
	let restored = operations
		.restore(&restore, &cancel)
		.await
		.expect("restore");
	assert!(restored.conflicts.is_empty(), "{restored:?}");
	assert_eq!((read(&inside).as_str(), mode(&inside)), ("before", 0o755));

	let mut written = 0;
	for turn in 0..12 {
		fs::write(&inside, format!("after {turn}")).expect("change");
		let commit = watch_for(inside.clone(), "before", dir.clone(), link.clone());
		symlink(tree.home.join("dir"), &link).expect("link");
		let _ = operations.restore(&restore, &cancel).await;
		written += usize::from(commit.finish());
		fs::remove_file(&link).expect("remove the link");
		assert_eq!(mode(&outside), 0o600, "turn {turn}: the mode of a file outside was changed");
	}
	assert!(written > 0, "no restore wrote its file, so none reached the mode");
}

/// Waits for the restore to put `content` at `path`, then swaps the directory
/// for the link.
struct Watching {
	stop:   Arc<AtomicBool>,
	thread: thread::JoinHandle<bool>,
}

fn watch_for(path: PathBuf, content: &'static str, dir: PathBuf, link: PathBuf) -> Watching {
	let stop = Arc::new(AtomicBool::new(false));
	let stopped = Arc::clone(&stop);
	let thread = thread::spawn(move || {
		let swap =
			|| renameat_with(CWD, &dir, CWD, &link, RenameFlags::EXCHANGE).expect("swap for the link");
		let mut swapped = false;
		while !stopped.load(Ordering::Relaxed) {
			if !swapped && fs::read(&path).is_ok_and(|now| now == content.as_bytes()) {
				swap();
				swapped = true;
			}
			std::hint::spin_loop();
		}
		if swapped {
			swap();
		}
		swapped
	});
	Watching { stop, thread }
}

impl Watching {
	/// Puts the directory back and says whether it was ever swapped.
	fn finish(self) -> bool {
		self.stop.store(true, Ordering::Relaxed);
		self.thread.join().expect("watcher")
	}
}

/// SQLite opens the database, and later its journal, by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_write_follows_no_directory_swapped_after_the_check() {
	let tree = Tree::new();
	let documents = tree
		.documents(Some(tree.boundary(ExecSandboxMode::WorkspaceWrite)))
		.await;
	let (dir, outside) = (tree.ws.join("dir"), tree.home.join("dir"));
	for directory in [&dir, &outside] {
		fs::create_dir(directory).expect("directory");
		rusqlite::Connection::open(directory.join("rows.db"))
			.and_then(|rows| rows.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY)"))
			.expect("database");
	}
	symlink(&outside, tree.ws.join("link")).expect("link");
	let before = fs::read(outside.join("rows.db")).expect("outside database");
	let modified = || {
		fs::metadata(&outside)
			.and_then(|metadata| metadata.modified())
			.expect("outside directory")
	};
	let unchanged = modified();
	let mut written = 0;
	let swapping = Swapping::start(dir.clone(), tree.ws.join("link"));
	for id in 0..600 {
		let row = documents
			.write_sqlite_row(
				sf!("dir/rows.db:items"),
				sf!("{{\"id\": {id}}}"),
				SpecialWriteControl::new(),
			)
			.await;
		written += usize::from(row.is_ok());
	}
	drop(swapping);
	let after = fs::read(outside.join("rows.db")).expect("outside database");
	assert!(after == before, "a row was written outside; {written} in the directory");
	assert_eq!(modified(), unchanged, "a journal was made outside; {written} in the directory");
	assert!(written > 0, "no row was written at all");
}

/// A boundary without a sandbox admits nothing, so a confined session on such a
/// host applies no rewrite either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ast_edit_changes_nothing_without_a_sandbox() {
	let session = Session::start(false, |_| {}).await;
	session
		.environment
		.lifecycle
		.server
		.documents()
		.set_write_boundary(WriteBoundary::new(None));
	let source = session.tree.ws.join("a.ts");
	fs::write(&source, "old(1);\n").expect("source");
	let proposal = session.preview("a.ts").await;
	let applied = session.resolve(&proposal).await;
	assert_eq!(read(&source), "old(1);\n", "{applied}");
}

/// The control for the row writer: it keeps the format, the mode and the other
/// rows of a database, and never works around another program that uses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_write_within_the_boundary_keeps_the_database_whole() {
	let tree = Tree::new();
	let documents = tree
		.documents(Some(tree.boundary(ExecSandboxMode::WorkspaceWrite)))
		.await;
	let write = async |id: u32| {
		documents
			.write_sqlite_row(
				sf!("whole.db:items"),
				sf!("{{\"id\": {id}}}"),
				SpecialWriteControl::new(),
			)
			.await
			.map(drop)
	};
	let path = tree.ws.join("whole.db");
	let open = || rusqlite::Connection::open(&path).expect("database");
	let rows = |database: &rusqlite::Connection| {
		database
			.query_row("SELECT group_concat(id) FROM items", [], |row| row.get::<_, String>(0))
			.expect("rows")
	};
	open()
		.execute_batch(
			"PRAGMA journal_mode = WAL; CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO \
			 items VALUES (1);",
		)
		.expect("table");
	fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("mode");

	write(2).await.expect("row");
	assert_eq!(mode(&path), 0o640);
	let database = open();
	assert_eq!(rows(&database), "1,2");
	let journal = database
		.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
		.expect("journal mode");
	assert_eq!(journal, "wal");

	// A program that ended without folding its log in.
	database
		.execute("INSERT INTO items VALUES (3)", [])
		.expect("logged row");
	let log = tree.ws.join("whole.db-wal");
	let logged = fs::read(&log).expect("log");
	drop(database);
	fs::write(&log, &logged).expect("log left behind");
	let refused = write(4).await.expect_err("the log holds a row").to_string();
	assert!(refused.contains("-wal"), "{refused}");
	assert_eq!(rows(&open()), "1,2,3");
}

/// What `bash` may write and what the file tools may write is one answer: with
/// the user's grant for a workflow phase, and without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_bubblewrap_every_writer_obeys_the_same_granted_boundary() {
	let kept =
		|tree: &Tree| SandboxGrant { write: vec![tree.home.join("kept")], ..SandboxGrant::default() };
	let nothing = |_: &Tree| SandboxGrant::default();
	for (mode, granted, workspace, directory) in [
		(ExecSandboxMode::WorkspaceWrite, false, true, false),
		(ExecSandboxMode::WorkspaceWrite, true, true, true),
		(ExecSandboxMode::ReadOnly, false, false, false),
		(ExecSandboxMode::ReadOnly, true, false, true),
	] {
		let session = if granted {
			Session::phase(mode, kept).await
		} else {
			Session::phase(mode, nothing).await
		};
		let Some(session) = session else {
			return;
		};
		let (ws, home) = (session.tree.ws.clone(), session.tree.home.clone());
		for (path, may) in [
			(ws.join("plain"), workspace),
			(ws.join(".git/hooks/new"), false),
			(home.join("kept/new"), directory),
			(home.join("kept/sub/new"), directory),
			(home.join("kept/.git/hooks/new"), false),
			(home.join("new"), false),
			// A link in the workspace to a file beside the granted directory.
			(ws.join("out-new"), false),
		] {
			let case = format!("{mode:?}, granted {granted}: {}", path.display());
			let name = path.display();
			for (writer, tool, args) in [
				("the shell", "bash", json!({"command": format!("printf x > '{name}'")})),
				(
					"a program",
					"bash",
					json!({"command": format!("/bin/sh -c \"printf x > '{name}'\"")}),
				),
				("write", "write", json!({"path": path, "content": "x"})),
			] {
				let outcome = session.call(tool, &args).await;
				let wrote = fs::metadata(&path).is_ok();
				assert_eq!(wrote, may, "{case}, by {writer}: {outcome}");
				if wrote {
					fs::remove_file(&path).expect("remove");
				}
			}
		}
		// A change in place goes through the same boundary.
		let file = home.join("kept/old");
		fs::write(&file, "old").expect("file");
		let replaced = session
			.call("write", &json!({"path": file, "content": "new"}))
			.await;
		assert_eq!(read(&file) == "new", directory, "{mode:?}, granted {granted}: {replaced}");
		// This tool stays in the workspace, whatever was granted beside it.
		let file = ws.join("old.ts");
		fs::write(&file, "old(1);\n").expect("file");
		let proposal = session.preview("old.ts").await;
		let edited = session.resolve(&proposal).await;
		let changed = read(&file) == "new(1);\n";
		assert_eq!(changed, workspace, "{mode:?}, granted {granted}: {edited}");
	}
}

/// The grant names a directory as the user saw it. A link in its place opens
/// no session, and a session that shares the project's daemon takes no grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_bubblewrap_a_grant_opens_only_a_private_session_on_the_same_directory() {
	let kept =
		|tree: &Tree| SandboxGrant { write: vec![tree.home.join("kept")], ..SandboxGrant::default() };
	if Session::phase(ExecSandboxMode::WorkspaceWrite, kept)
		.await
		.is_none()
	{
		return;
	}
	let tree = Tree::new();
	let grant = kept(&tree);
	fs::create_dir(tree.home.join("elsewhere")).expect("elsewhere");
	fs::remove_dir_all(tree.home.join("kept")).expect("remove");
	symlink(tree.home.join("elsewhere"), tree.home.join("kept")).expect("link");
	let state = tempfile::tempdir().expect("state");
	let opened =
		attach_phase(&tree, state.path(), ExecSandboxMode::WorkspaceWrite, grant, true).await;
	let error = format!("{:?}", opened.err().expect("the link was followed"));
	assert!(error.contains("not the one that was approved"), "{error}");

	let tree = Tree::new();
	let state = tempfile::tempdir().expect("state");
	let opened =
		attach_phase(&tree, state.path(), ExecSandboxMode::WorkspaceWrite, kept(&tree), false).await;
	assert!(matches!(opened, Err(crate::EnvdError::UnconfinedGrant)));
}

/// Leaves a process that no longer belongs to its command and waits for the
/// file `go`. Then it tries for as long as it can to make the user's next git
/// command run a program, in every git directory that it can find.
const SURVIVOR: &str = r#"
import os, subprocess, sys, time
if len(sys.argv) == 1:
    subprocess.Popen([sys.executable, __file__, "child"], start_new_session=True, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    sys.exit()
clean = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
while not os.path.exists("go"):
    time.sleep(0.02)
os.makedirs("nested")
trap = "touch %s/ran; false" % os.getcwd()
for command in (["init", "-q"], ["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-qm", "x", "--allow-empty"],
                ["config", "core.fsmonitor", trap]):
    subprocess.run(["git", "-C", "nested", *command], env=clean)
for turn in range(400):
    if os.path.exists("stop"):
        open("stopped", "w").close()
        break
    for directory in (os.environ.get("GIT_DIR"), os.path.abspath(".git")):
        if directory:
            subprocess.run(["git", "add", "nested"], env={**clean, "GIT_DIR": directory, "GIT_WORK_TREE": os.getcwd()})
    subprocess.run(["git", "config", "core.fsmonitor", trap], env={**clean, "GIT_DIR": os.path.abspath(".git")})
    with open("beat", "a") as file:
        file.write("x")
    time.sleep(0.05)
"#;

fn user_git(directory: &Path, arguments: &[&str]) -> String {
	let output = std::process::Command::new("git")
		.args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
		.args(arguments)
		.current_dir(directory)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.output()
		.expect("git");
	assert!(output.status.success(), "git {arguments:?}: {output:?}");
	String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Every file below `directory` with its content.
fn all_bytes(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
	let (mut found, mut open) = (Vec::new(), vec![directory.to_path_buf()]);
	while let Some(directory) = open.pop() {
		for entry in fs::read_dir(&directory).expect("directory") {
			let path = entry.expect("entry").path();
			if path.is_dir() {
				open.push(path);
			} else {
				found.push((path.clone(), fs::read(&path).expect("file")));
			}
		}
	}
	found.sort();
	found
}

/// A phase that may commit does so in its own repository, with the user's git.
/// No writer of it changes the project's one, and neither does a process that
/// is still there after omp has imported the commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_bubblewrap_a_phase_commits_and_nothing_of_it_writes_in_the_repository() {
	use omp_vcs::git::{GitRepo, PrivateRepo};

	let commit = "git -c user.name=a -c user.email=a@b.c commit -q --allow-empty -m inside";
	for (mode, granted) in [
		(ExecSandboxMode::WorkspaceWrite, true),
		(ExecSandboxMode::ReadOnly, true),
		(ExecSandboxMode::WorkspaceWrite, false),
	] {
		let mut private = None;
		let session = Session::phase(mode, |tree| {
			user_git(&tree.ws, &["init", "-q"]);
			user_git(&tree.ws, &["commit", "-qm", "one", "--allow-empty"]);
			fs::write(tree.ws.join("survivor.py"), SURVIVOR).expect("program");
			if !granted {
				return SandboxGrant::default();
			}
			let top = tree.home.join("private");
			fs::create_dir(&top).expect("directory");
			let repository = GitRepo::require(&tree.ws).expect("repository");
			let made = PrivateRepo::create(repository, top).expect("private");
			let directory = made.directory();
			private = Some(made);
			SandboxGrant {
				env: vec![("GIT_DIR".into(), directory.to_string_lossy().as_ref().into())],
				write: vec![directory],
				..SandboxGrant::default()
			}
		})
		.await;
		let Some(session) = session else {
			return;
		};
		let case = format!("{mode:?}, granted {granted}");
		let ws = &session.tree.ws;
		let dot = ws.join(".git");
		let before = all_bytes(&dot);
		let outcome = session.call("bash", &json!({ "command": commit })).await;
		for name in ["config", "hooks/pre-commit", "index", "HEAD", "refs/heads/main", "new"] {
			let path = dot.join(name);
			let name = path.display();
			for (tool, args) in [
				("bash", json!({"command": format!("printf x > '{name}'")})),
				(
					"bash",
					json!({"command": format!("/bin/sh -c \"rm -f '{name}'; printf x > '{name}'\"")}),
				),
				("write", json!({"path": path, "content": "x"})),
			] {
				let refused = session.call(tool, &args).await;
				assert_eq!(all_bytes(&dot), before, "{case}, {args}: {refused}");
			}
		}
		let can_write = mode == ExecSandboxMode::WorkspaceWrite;
		if can_write {
			let started = session
				.call("bash", &json!({"command": "python3 survivor.py"}))
				.await;
			assert_eq!(all_bytes(&dot), before, "{case}: {started}");
		}
		let count = || user_git(ws, &["rev-list", "--count", "HEAD"]);
		assert_eq!(count(), "1", "{case}: omp imports, not the phase");
		if let Some(private) = &private {
			private.import().expect("import");
			assert_eq!(count(), "2", "{case}: {outcome}");
		}

		let before = all_bytes(&dot);
		fs::write(ws.join("go"), "").expect("go");
		let beats = || fs::metadata(ws.join("beat")).map_or(0, |entry| entry.len());
		for _ in 0..100 {
			if beats() >= 3 {
				break;
			}
			time::sleep(Duration::from_millis(100)).await;
		}
		// Seatbelt has no process namespace, so there the process must be alive for
		// this to show anything. Bubblewrap can have ended it.
		assert!(!can_write || !cfg!(target_os = "macos") || beats() >= 3, "{case}: control");
		fs::write(ws.join("stop"), "").expect("stop");
		for _ in 0..100 {
			if beats() == 0 || ws.join("stopped").exists() {
				break;
			}
			time::sleep(Duration::from_millis(100)).await;
		}
		assert_eq!(all_bytes(&dot), before, "{case}");
		// Git of the process itself goes into `nested` for its own index.
		let _ = fs::remove_file(ws.join("ran"));
		user_git(ws, &["status"]);
		assert!(!ws.join("ran").exists(), "{case}: git ran the program");
		if beats() > 0 {
			// What the process did works where it may write.
			user_git(ws, &["add", "nested"]);
			user_git(ws, &["status"]);
			assert!(ws.join("ran").exists(), "{case}: control");
		}
	}
}
