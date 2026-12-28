//! P6: a real OMP process killed during a streamed turn can lose only its
//! unfinished suffix, and the CLI resumes the durable prefix.

#![cfg(unix)]

use std::{
	fs,
	future::Future,
	io::{BufRead as _, BufReader, Write as _},
	os::{fd, unix::net::UnixStream},
	path::{Path, PathBuf},
	pin::Pin,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	task::{Context, Poll},
	thread,
	time::{Duration, Instant},
};

use flume::{Receiver, Sender};
use futures::StreamExt as _;
use nix::{
	errno::Errno,
	fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
	pty::{Winsize, openpty},
	sys::signal,
	unistd::{Pid, ttyname},
};
use omp_ai::{
	Answer, Error as InferenceError, Registry,
	answer::{AnswerBody, ChatStream},
	call::Call,
	event::{BlockKind, ChatEvent, Completion, FinishReason, WorkflowResponse},
	layer::{LayerCall, stack::RouteProviderService},
	provider::fake::{FakeProvider, FakeScript},
	receipt::{ExecutionReceipt, ReasonId, Usage},
	registry::RouteUnavailable,
	session::ConversationSessionPlanner,
};
use omp_app::{
	daemon::{DaemonConfig, DaemonHandle},
	endpoint::LocalEndpoint,
};
use omp_catalog::{
	ManagementCapabilities, OperationBits, OperationKind,
	snapshot::{Catalog, SnapshotProvenance},
};
use omp_core::{Str, sf};
use omp_e2e::support::{
	OwnedProcess, create_session, install_omp_binary_env, omp_binary, reopen_session, within,
};
use omp_env::project_state;
use omp_envd::process_identity::ProcessIdentity;
use omp_tool::Registry as ToolRegistry;
use serde_json::{Value, json};
use tokio::{net, process::Command, time};
use tower::Service;

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Observation deadline for the chats' project daemon to idle-exit once no
/// chat is connected. The chats set a 2 s idle timeout; the rest is margin.
const DAEMON_EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const PREFIX: &str = "durable streamed prefix";
const LOST_SUFFIX: &str = " suffix that must not appear";
/// Isolated user configuration that keeps both chats off the network: the
/// startup update check would fetch the official release manifest and post
/// its notice into the host at a timing the proof does not control. It must
/// be `config.cfg`, which loads before the check is scheduled; launch overlays
/// (`OMP_CONFIG_FILES`) apply too late to stop the request. The config loads
/// leniently, so the proof also asserts the check never ran.
const HERMETIC_CONFIG: &str = "cl_startup_check_update 0\n";

#[derive(Clone)]
struct CrashRoute {
	fake:     FakeProvider,
	streamed: Sender<()>,
	release:  Receiver<()>,
}

impl Service<LayerCall<Call>> for CrashRoute {
	type Error = InferenceError;
	type Future = Pin<Box<dyn Future<Output = Result<Answer, InferenceError>> + Send>>;
	type Response = Answer;

	fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		<FakeProvider as Service<Call>>::poll_ready(&mut self.fake, context)
	}

	fn call(&mut self, request: LayerCall<Call>) -> Self::Future {
		let response = <FakeProvider as Service<Call>>::call(&mut self.fake, request.payload);
		let streamed = self.streamed.clone();
		let release = self.release.clone();
		Box::pin(async move {
			let Answer { meta, receipt, body } = response.await?;
			let body = match body {
				AnswerBody::Chat(mut chat) => {
					let events = async_stream::stream! {
						let mut pause_after_prefix = true;
						while let Some(event) = chat.next().await {
							let pause = pause_after_prefix
								&& matches!(&event, Ok(ChatEvent::TextDelta { text, .. }) if text.as_str() == PREFIX);
							yield event;
							if pause {
								pause_after_prefix = false;
								streamed.send_async(()).await.expect("crash observer remains open");
								release.recv_async().await.expect("crash gate remains open");
							}
						}
					};
					AnswerBody::Chat(ChatStream::ordinary(Box::pin(events)))
				},
				body => body,
			};
			Ok(Answer { meta, receipt, body })
		})
	}
}

struct CrashGateway {
	_handle:    DaemonHandle,
	model:      String,
	streamed:   Receiver<()>,
	release:    Sender<()>,
	_responses: Receiver<WorkflowResponse>,
}

impl CrashGateway {
	async fn start(scratch: &Path, socket: &Path) -> Self {
		let mut compiled = Catalog::embedded().compiled().clone();
		for provider in &mut compiled.providers {
			provider.management = ManagementCapabilities {
				operations:        OperationBits::empty(),
				multiple_accounts: false,
				refresh:           false,
				principal_quota:   false,
			};
		}
		let artifacts = Catalog::encode(compiled, SnapshotProvenance { source_digest: [0; 32] })
			.expect("catalog snapshot");
		let catalog = Arc::new(Catalog::decode(&artifacts.postcard).expect("catalog decode"));
		let model = catalog
			.models()
			.iter()
			.find(|candidate| {
				candidate
					.capabilities
					.operations
					.contains_kind(OperationKind::Chat)
			})
			.expect("chat model");
		let model_key = model.key.as_str().to_owned();
		let route_id = model.routes.first().expect("chat route").clone();
		let route = catalog.route(&route_id).expect("selected route");
		let fake = FakeProvider::new(route.provider.clone(), route_id.clone());
		fake.extend([FakeScript::chat(vec![
			Ok(ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text }),
			Ok(ChatEvent::TextDelta { index: 0, text: Str::new_static(PREFIX) }),
			Ok(ChatEvent::TextDelta { index: 0, text: Str::new_static(LOST_SUFFIX) }),
			Ok(ChatEvent::Completed(Completion {
				reason:  FinishReason::Stop,
				blocks:  1,
				usage:   Usage::default(),
				receipt: ExecutionReceipt::default().into(),
			})),
		])]);
		let (streamed_tx, streamed) = flume::bounded(1);
		let (release, release_rx) = flume::bounded(1);
		let route_service =
			RouteProviderService::new(CrashRoute { fake, streamed: streamed_tx, release: release_rx });
		let mut builder = Registry::builder(Arc::clone(&catalog));
		for candidate in catalog.routes() {
			builder = if candidate.id == route_id {
				builder
					.register_route(candidate.id.clone(), route_service.clone())
					.expect("crash route registers")
			} else {
				builder
					.register_unavailable(RouteUnavailable::new(
						candidate.id.clone(),
						ReasonId(sf!("p6-scripted-route-only")),
						None,
					))
					.expect("unavailable route registers")
			};
		}
		let sessions = ConversationSessionPlanner::open(scratch.join("gateway-sessions.db"), catalog)
			.expect("conversation store opens");
		let (responses, incoming) = flume::bounded(8);
		let handle = time::timeout(
			READY_TIMEOUT,
			DaemonHandle::start_for_test(
				DaemonConfig::local(LocalEndpoint::from(socket.to_path_buf()))
					.with_data_dir(scratch.join("gateway-state")),
				builder.build().expect("inference registry"),
				sessions,
				Arc::new(ToolRegistry::new()),
				responses,
			),
		)
		.await
		.expect("gateway startup timed out")
		.expect("scripted gateway starts");
		Self { _handle: handle, model: model_key, streamed, release, _responses: incoming }
	}
}

/// PTY a chat renders into, with its master drained continuously.
///
/// Nothing in P6 reads the rendered output, but the host needs a consumer: an
/// unread PTY fills, the renderer blocks in `write()`, and the single-threaded
/// host stops painting, answering debug queries, and handling input. The
/// drainer discards bytes without interpreting them.
///
/// Both ends are close-on-exec. The chat reopens the slave by path through
/// `OMP_TTY`, so it needs neither descriptor; an inherited master would keep
/// the terminal from hanging up after this test lets go of it.
struct ChatTerminal {
	master:  fd::OwnedFd,
	slave:   fd::OwnedFd,
	device:  PathBuf,
	stop:    Arc<AtomicBool>,
	drainer: Option<thread::JoinHandle<Result<(), Errno>>>,
}

impl ChatTerminal {
	fn open() -> Self {
		let window = Winsize { ws_row: 40, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
		let pty = openpty(Some(&window), None).expect("open chat PTY");
		for descriptor in [&pty.master, &pty.slave] {
			fcntl(descriptor, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
				.expect("close-on-exec chat PTY descriptor");
		}
		let device = ttyname(&pty.slave).expect("PTY slave path");
		fcntl(&pty.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).expect("nonblocking PTY master");
		// `try_clone` duplicates with `F_DUPFD_CLOEXEC`.
		let reader = pty.master.try_clone().expect("clone PTY master");
		let stop = Arc::new(AtomicBool::new(false));
		let stopped = stop.clone();
		let drainer = thread::Builder::new()
			.name("p6-pty-drain".into())
			.spawn(move || {
				let mut sink = [0_u8; 16 * 1024];
				while !stopped.load(Ordering::Acquire) {
					match nix::unistd::read(&reader, &mut sink) {
						Ok(0) | Err(Errno::EAGAIN) => thread::sleep(Duration::from_millis(5)),
						Ok(_) | Err(Errno::EINTR) => {},
						Err(Errno::EIO) => return Ok(()),
						Err(error) => return Err(error),
					}
				}
				Ok(())
			})
			.expect("spawn PTY drainer");
		Self { master: pty.master, slave: pty.slave, device, stop, drainer: Some(drainer) }
	}
}

impl Drop for ChatTerminal {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Release);
		let Some(drainer) = self.drainer.take() else {
			return;
		};
		let outcome = drainer.join();
		if !thread::panicking() {
			outcome
				.expect("PTY drainer thread")
				.expect("PTY drainer reads the master");
		}
	}
}

struct ChatProcess {
	// Declared first so the owned process group is killed before the terminal
	// stops draining.
	process:   OwnedProcess,
	_terminal: ChatTerminal,
}

fn spawn_chat(
	binary: &Path,
	project: &Path,
	home: &Path,
	gateway: &Path,
	model: &str,
	sessions: &Path,
	session: &Path,
	debug: &Path,
	resume: bool,
) -> ChatProcess {
	let terminal = ChatTerminal::open();
	let mut command = Command::new(binary);
	command
		.arg("chat")
		.arg("--no-ext")
		.arg("--no-tools")
		.arg("--model")
		.arg(model)
		.arg("--project")
		.arg(project)
		.arg("--gateway")
		.arg(gateway)
		.arg("--session-dir")
		.arg(sessions)
		.arg("--envd-idle-timeout")
		.arg("2");
	if resume {
		command.arg("-c");
	} else {
		command
			.arg("--session")
			.arg(session)
			.arg("stream until killed");
	}
	command
		.current_dir(project)
		.env("TERM", "xterm-256color")
		.env("NO_COLOR", "1")
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join("config"))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("OMP_TTY", &terminal.device)
		.env("OMP_TUI_DEBUG", debug)
		// The test identifies the daemon by `/proc/<pid>/exe`, which a protected
		// omp process refuses. The daemon gets this from the chat.
		.env("OMP_ALLOW_DEBUGGER", "1");
	let process = OwnedProcess::spawn(command).expect("spawn real OMP chat");
	ChatProcess { process, _terminal: terminal }
}

fn debug_request(path: &Path, request: &Value) -> Result<Value, String> {
	let stream = UnixStream::connect(path).map_err(|error| error.to_string())?;
	stream
		.set_read_timeout(Some(IO_TIMEOUT))
		.map_err(|error| error.to_string())?;
	stream
		.set_write_timeout(Some(IO_TIMEOUT))
		.map_err(|error| error.to_string())?;
	let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
	serde_json::to_writer(&mut writer, request).map_err(|error| error.to_string())?;
	writer.write_all(b"\n").map_err(|error| error.to_string())?;
	writer.flush().map_err(|error| error.to_string())?;
	let mut line = String::new();
	BufReader::new(stream)
		.read_line(&mut line)
		.map_err(|error| error.to_string())?;
	let response: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
	if response.get("ok").and_then(Value::as_bool) == Some(true) {
		Ok(response)
	} else {
		Err(format!("debug request failed: {response}"))
	}
}

fn wait_for_resumed_frame(path: &Path) -> String {
	let deadline = Instant::now() + READY_TIMEOUT;
	let mut problem;
	loop {
		match debug_request(path, &json!({ "op": "frame" })) {
			Ok(response) => {
				let frame = response
					.get("lines")
					.and_then(Value::as_array)
					.into_iter()
					.flatten()
					.filter_map(Value::as_str)
					.collect::<Vec<_>>()
					.join("\n");
				if frame.contains("stream until killed") && frame.contains(PREFIX) {
					return frame;
				}
				problem = format!("resumed frame did not contain durable blocks:\n{frame}");
			},
			Err(error) => problem = error,
		}
		assert!(Instant::now() < deadline, "resumed chat never became ready: {problem}");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Identifies the project daemon serving `chat` by the process listening on
/// its owner socket.
///
/// The chat starts that daemon detached, in its own process group, and
/// neither the chat nor this harness reaps it, so it cannot hold an
/// `OwnedProcess` lease. The proof pins its start generation instead, which
/// a reused PID cannot match.
async fn project_daemon(
	binary: &Path,
	home: &Path,
	project: &Path,
	chat: &OwnedProcess,
) -> ProcessIdentity {
	let state = project_state::directory(&home.join("data"), project).expect("project state");
	let deadline = Instant::now() + READY_TIMEOUT;
	let mut problem;
	let pid = loop {
		// The owner socket's name is keyed by the daemon executable's build and
		// by the sandbox and approval policy it enforces, which this test
		// binary does not compute; it shares the document socket's prefix.
		// That prefix hashes the canonical state directory, so it is only
		// final once the chat has created the directory.
		let documents = project_state::document_socket(&state);
		let directory = documents.parent().expect("socket directory");
		let prefix = documents
			.file_name()
			.and_then(|name| name.to_str())
			.and_then(|name| name.strip_suffix("doc.sock"))
			.expect("document socket name");
		let owners = fs::read_dir(directory)
			.expect("list socket directory")
			.filter_map(|entry| entry.ok()?.file_name().into_string().ok())
			.filter(|name| name.starts_with(prefix) && name.ends_with("-env.sock"))
			.collect::<Vec<_>>();
		match owners.as_slice() {
			[owner] => match net::UnixStream::connect(directory.join(owner)).await {
				Ok(stream) => {
					break stream
						.peer_cred()
						.expect("owner socket peer credentials")
						.pid()
						.expect("the platform reports the listener's PID");
				},
				Err(error) => problem = format!("{owner}: {error}"),
			},
			owners => problem = format!("owner sockets for this project: {owners:?}"),
		}
		assert!(
			Instant::now() < deadline,
			"the chat's project daemon never listened: {problem}\nchat's own account of why it did \
			 not join one:\n{}",
			fallback_reason(home)
		);
		time::sleep(Duration::from_millis(20)).await;
	};
	let pid = u32::try_from(pid).expect("positive daemon PID");
	assert_ne!(Some(pid), chat.id(), "the chat served its own owner socket");
	let daemon = ProcessIdentity::capture(pid).expect("identify the live project daemon");
	assert_eq!(
		daemon.executable,
		fs::canonicalize(binary).expect("canonical OMP binary"),
		"the owner socket is not served by an OMP project daemon"
	);
	daemon
}

/// Polls until every daemon in `daemons` has exited, failing at
/// [`DAEMON_EXIT_TIMEOUT`]. Only a confirmed absence counts as exited; a
/// process the OS cannot inspect is reported, not assumed gone.
async fn wait_for_daemon_exit(daemons: &[ProcessIdentity]) {
	let deadline = Instant::now() + DAEMON_EXIT_TIMEOUT;
	loop {
		let remaining = daemons
			.iter()
			.map(|daemon| (daemon.pid, daemon.verify()))
			.filter(|(_, alive)| !matches!(alive, Ok(false)))
			.collect::<Vec<_>>();
		if remaining.is_empty() {
			return;
		}
		assert!(
			Instant::now() < deadline,
			"project daemons still running {DAEMON_EXIT_TIMEOUT:?} after the last chat exited: \
			 {remaining:?}"
		);
		time::sleep(Duration::from_millis(50)).await;
	}
}
/// Why the chat did not join a project daemon, in the chat's own words.
///
/// A chat that cannot spawn or attach to its project daemon runs an embedded
/// environment and records `project daemon unavailable (<cause>)` in its log
/// under `<home>/state/logs`; nothing is painted. Without this, a failed
/// owner-socket wait names no cause. Says so when no such line exists, so
/// "no line" is never read as "no fallback".
fn fallback_reason(home: &Path) -> String {
	const FALLBACK: &str = "project daemon unavailable";
	let directory = home.join("state").join("logs");
	let Ok(entries) = fs::read_dir(&directory) else {
		return format!("(no chat log directory at {})", directory.display());
	};
	let lines = entries
		.filter_map(|entry| fs::read_to_string(entry.ok()?.path()).ok())
		.flat_map(|text| {
			text
				.lines()
				.filter(|line| line.contains(FALLBACK))
				.map(str::to_owned)
				.collect::<Vec<_>>()
		})
		.collect::<Vec<_>>();
	if lines.is_empty() {
		format!("(no `{FALLBACK}` line in the chat logs under {})", directory.display())
	} else {
		lines.join("\n")
	}
}

#[test]
fn p6_chat_terminal_is_not_inherited_and_its_drainer_stops() {
	let terminal = ChatTerminal::open();
	for (end, descriptor) in [("master", &terminal.master), ("slave", &terminal.slave)] {
		let flags = fcntl(descriptor, FcntlArg::F_GETFD).expect("PTY descriptor flags");
		assert!(
			FdFlag::from_bits_truncate(flags).contains(FdFlag::FD_CLOEXEC),
			"chat PTY {end} would be inherited by the spawned chat"
		);
	}
	// Dropping stops and joins the drainer; a failed read panics here.
	drop(terminal);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p6_killed_real_streaming_omp_resumes_durable_prefix_through_cli() {
	install_omp_binary_env().expect("install real OMP binary");
	let scratch = tempfile::tempdir().expect("P6 scratch");
	let project = scratch.path().join("project");
	let home = scratch.path().join("home");
	let sessions = scratch.path().join("sessions");
	fs::create_dir_all(&project).expect("project directory");
	fs::create_dir_all(&home).expect("isolated home");
	fs::create_dir_all(home.join("config")).expect("isolated config directory");
	fs::write(home.join("config/config.cfg"), HERMETIC_CONFIG).expect("hermetic config");
	fs::create_dir_all(&sessions).expect("session directory");
	let project = fs::canonicalize(project).expect("canonical project");
	let session = sessions.join("crash.oms");
	let gateway_socket = scratch.path().join("gateway.sock");
	let first_debug = scratch.path().join("first-debug.sock");
	let resume_debug = scratch.path().join("resume-debug.sock");
	let gateway = CrashGateway::start(scratch.path(), &gateway_socket).await;
	let binary = omp_binary().expect("locate real OMP binary");

	let mut crashed = spawn_chat(
		&binary,
		&project,
		&home,
		&gateway_socket,
		&gateway.model,
		&sessions,
		&session,
		&first_debug,
		false,
	);
	within("provider prefix reaches OMP", READY_TIMEOUT, gateway.streamed.recv_async())
		.await
		.expect("prefix timeout")
		.expect("prefix gate remains open");
	within("stream prefix reaches journal", Duration::from_secs(3), async {
		loop {
			if fs::read_to_string(&session).is_ok_and(|journal| journal.contains(PREFIX)) {
				break;
			}
			time::sleep(Duration::from_millis(5)).await;
		}
	})
	.await
	.expect("journal prefix timeout");
	let mut daemons = vec![project_daemon(&binary, &home, &project, &crashed.process).await];
	let group = crashed.process.process_group().expect("OMP process group");
	signal::killpg(Pid::from_raw(group), Some(signal::Signal::SIGKILL))
		.expect("crash OMP process group");
	let status = crashed
		.process
		.wait(Duration::from_secs(3))
		.await
		.expect("reap crashed OMP");
	use std::os::unix::process::ExitStatusExt as _;
	assert_eq!(status.signal(), Some(libc::SIGKILL), "OMP was not killed by SIGKILL");
	gateway
		.release
		.send(())
		.expect("release crashed provider call");

	let journal = fs::read_to_string(&session).expect("crashed journal remains readable");
	assert!(journal.contains("stream until killed"), "committed user block was lost");
	assert!(journal.contains(PREFIX), "committed streamed prefix was lost");
	assert!(!journal.contains(LOST_SUFFIX), "unseen provider suffix was invented");
	assert!(!journal.contains("event: msg.assistant.end@1"));
	assert!(!journal.contains("event: turn.receipt@1"));

	let mut resumed = spawn_chat(
		&binary,
		&project,
		&home,
		&gateway_socket,
		&gateway.model,
		&sessions,
		&session,
		&resume_debug,
		true,
	);
	let frame = wait_for_resumed_frame(&resume_debug);
	assert!(!frame.contains(LOST_SUFFIX), "resumed host displayed an uncommitted suffix\n{frame}");
	let daemon = project_daemon(&binary, &home, &project, &resumed.process).await;
	if !daemons.contains(&daemon) {
		daemons.push(daemon);
	}
	debug_request(&resume_debug, &json!({ "op": "keys", "keys": "ctrl+c ctrl+c" }))
		.expect("quit resumed chat through its real input path");
	let status = resumed
		.process
		.wait(READY_TIMEOUT)
		.await
		.expect("resumed OMP exits");
	assert!(status.success(), "resumed OMP did not exit cleanly: {status}");
	// With no chat connected, the daemons the chats started must idle-exit
	// on their own; nothing in this harness would ever stop them.
	wait_for_daemon_exit(&daemons).await;
	// The checker creates its cache directory before any request.
	assert!(!home.join("cache/updates").exists(), "a P6 chat ran the startup update check");
}

#[test]
fn p6_resume_preserves_open_stream_prefix_without_inventing_completion() {
	let temp = tempfile::tempdir().expect("P6 scratch");
	let path = temp.path().join("open-stream.oms");
	let mut live = create_session(&path).expect("session");
	live.begin_turn().expect("turn");
	live.user("resume", Vec::new()).expect("user");
	live
		.assistant_start("model", "provider", "route")
		.expect("assistant");
	let assistant = live
		.dom()
		.select("body turn assistant")
		.expect("selector")
		.next()
		.expect("assistant handle");
	let sid = live
		.stream_open(assistant, omp_dom::PropKey::from(omp_dom::PropId::Text))
		.expect("stream");
	live.stream_append(sid, "visible").expect("append");
	let expected = live.dom().snapshot();
	drop(live);
	let replay = reopen_session(&path).expect("resume");
	assert_eq!(replay.dom().snapshot(), expected);
	let journal = fs::read_to_string(path).expect("journal");
	assert!(!journal.contains("event: msg.assistant.end@1"));
	assert!(!journal.contains("event: turn.receipt@1"));
}

/// ADR 0038: a crash around the redirect transaction. The journal is
/// append-only, so a crash is a prefix of it.
mod redirect_crash {
	use std::{fs, path::Path, sync::Arc};

	use omp_agent::{
		DirectorStack, DispatchPolicy, Kernel, RunControl, StaticPrompt, TurnInput,
		directors::stream_rules::FAMILY,
	};
	use omp_con::Ctx;
	use omp_core::Str;
	use omp_e2e::support::{
		ScriptedInference, create_session, guard_directors, journal_entries, reopen_session,
		text_response,
	};
	use omp_journal::blob::BlobStore;
	use omp_session::Session;
	use omp_tool::Registry;

	const REDIRECT_LABEL: &str = "director.stream-interrupt";

	fn kernel(inference: ScriptedInference, directory: &Path) -> Kernel<ScriptedInference> {
		Kernel::new(
			inference,
			Arc::new(Registry::new()),
			DispatchPolicy::new(BlobStore::open(directory.join("blobs")).expect("blob store")),
			StaticPrompt(Str::new_static("P6")),
		)
		.with_director_registry(guard_directors())
		.with_con_context(Arc::new(Ctx::new()))
	}

	const fn turn(text: &'static str) -> TurnInput {
		TurnInput { text: Str::new_static(text), attachments: Vec::new() }
	}

	/// How many requests a second turn makes when its first response matches
	/// the rule: 2 when the rule fires and redirects, 1 when it stays quiet.
	#[expect(
		clippy::future_not_send,
		reason = "the helper holds a Session, whose boxed Send-only stream is not Sync"
	)]
	async fn second_turn_requests(session: &mut Session, directory: &Path) -> usize {
		let (inference, requests) =
			ScriptedInference::new([text_response("danger again"), text_response("clean again")]);
		kernel(inference, directory)
			.run_turn(session, turn("second"), RunControl::default())
			.await
			.expect("the second turn completes");
		requests.lock().len()
	}

	/// The journal text cut just before the redirect transaction's entry.
	fn before_the_redirect(path: &Path) -> String {
		let entries = journal_entries(path);
		let redirect = entries
			.iter()
			.find(|entry| {
				entry
					.label
					.as_ref()
					.is_some_and(|label| label.as_str() == REDIRECT_LABEL)
			})
			.expect("the live run journaled one redirect transaction");
		let text = fs::read_to_string(path).expect("journal text");
		let at = text
			.find(&format!("\nid: {}\n", redirect.id))
			.expect("the redirect entry is in the journal text");
		let start = text[..at].rfind("event: ").expect("entry start");
		text[..start].to_owned()
	}

	#[tokio::test]
	async fn p6_crash_around_a_redirect_resumes_unmarked_before_it_and_identically_after_it() {
		let directory = tempfile::tempdir().expect("P6 scratch");
		let live = directory.path().join("live.oms");
		let (inference, requests) = ScriptedInference::new([
			text_response("a danger answer"),
			text_response("a clean answer"),
		]);
		let mut session = create_session(&live).expect("session");
		DirectorStack::from_dom(session.dom(), &guard_directors())
			.engage_registered(&mut session, FAMILY)
			.expect("the director engages");
		kernel(inference, directory.path())
			.run_turn(&mut session, turn("first"), RunControl::default())
			.await
			.expect("the redirected turn completes");
		assert_eq!(requests.lock().len(), 2, "the match redirects within the turn");
		let expected = session.dom().snapshot();
		drop(session);

		// A crash after the transaction replays byte-identically, and the
		// journaled mark keeps the rule quiet.
		let mut after = reopen_session(&live).expect("resume after the redirect");
		assert_eq!(after.dom().snapshot(), expected);
		assert_eq!(second_turn_requests(&mut after, directory.path()).await, 1);

		// A crash before it leaves the settled response but no injection, no
		// interrupt mark and no fired rule: the rule can still fire.
		let crashed = directory.path().join("crashed.oms");
		fs::write(&crashed, before_the_redirect(&live)).expect("write the crashed prefix");
		let mut before = reopen_session(&crashed).expect("resume before the redirect");
		for selector in ["body turn developer", "body turn assistant[interrupt=stream-rules]"] {
			assert_eq!(
				before.dom().select(selector).expect("selector").count(),
				0,
				"`{selector}` is part of the redirect transaction"
			);
		}
		assert_eq!(second_turn_requests(&mut before, directory.path()).await, 2);
	}
}
