//! ADR 0078 S2 full benchmark: `sv_task_shared_auth_stack` on versus off,
//! measured through the real kernel and subagent path.
//!
//! The parent composes with `compose_kernel` (production inference stack,
//! in-process project daemon, the real `task` session tool). A loopback mock
//! provider speaks the OpenAI chat-completions wire the `easycliproxy` route
//! uses, needs only a fake key, and answers the parent's first request with one
//! `task` tool call that starts N children. Each child then runs
//! `spawn_child_task` -> `run_child` -> `compose_kernel` -> `run_turn`
//! unmodified and sends its first request to the same mock. Nothing here
//! composes an authentication stack by hand: the convar flows through the same
//! `gate_inherited_auth` / `published_auth` lines production runs.
//!
//! Two ignored tests cooperate:
//!
//! * `bench_worker` takes ONE measurement (arm, child count) inside a fresh
//!   process and prints a `BENCH_RESULT {json}` line. It is driven by
//!   environment variables and does nothing without them.
//! * `bench_orchestrator` re-executes this test binary as a fresh
//!   `bench_worker` process per measurement, interleaves the arms (ABBA by
//!   repetition parity, shuffled child counts, one discarded warm-up per cell),
//!   and prints the raw rows plus median / bootstrap 95% CI / on:off ratio
//!   tables.
//!
//! `open_probe` records opens only in the library's own test build, which is
//! why this lives in the crate and not in `tests/it`.
//!
//! Run with:
//! `just remote remote-bench-shared-auth-full` (BuildBuddy, release), or
//! locally `cargo nextest run --cargo-profile release -p omp-driver --lib
//! --run-ignored only --no-capture bench_orchestrator`.

use std::{
	collections::BTreeMap,
	fmt::Write as _,
	fs,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use omp_agent::{RunControl, TurnInput};
use omp_con::{Ctx, SetSource, Value};
use omp_core::{Principal, Str, sf};
use omp_envd::{
	ActiveContentInputs, EnvServer, RegistryBridges,
	exec_settings::{ExecSandboxMode, SV_SANDBOX_MODE},
	exthost::ConvarControlFactory,
	worker::ExtHostConfig,
};
use omp_ext::workspace_trust::WorkspaceTrust;
use omp_tool::Registry;
use parking_lot::Mutex;
use serde_json::{Value as Json, json};
use tokio::{
	io::{AsyncReadExt as _, AsyncWriteExt as _},
	net::{TcpListener, TcpStream, UnixStream},
	task::JoinHandle,
	time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use super::open_probe::{self, Kind};
use crate::{
	headless::kernel::{KernelOptions, compose_kernel},
	workspace_trust::{WorkspaceTrustSource, evaluate_workspace},
};

const MODEL: &str = "easycliproxy/fake-model";
const API_KEY: &str = "sk-fake-bench-literal";
const CONVAR: &str = "sv_task_shared_auth_stack";
const PARENT_MARKER: &str = "bench-parent-prompt";
const CHILD_MARKER: &str = "bench-child-";
const LISTING: &str = r#"{"object":"list","data":[{"id":"fake-model","object":"model"}]}"#;
const DONE: &str = "data: [DONE]\n\n";
const LISTEN_WAIT: Duration = Duration::from_secs(30);
const BOOTSTRAP_RESAMPLES: usize = 10_000;

// ---------------------------------------------------------------------------------------------
// Mock provider
// ---------------------------------------------------------------------------------------------

/// What the loopback provider saw, and when it answered each child.
struct Mock {
	children:        usize,
	connections:     AtomicUsize,
	requests:        AtomicUsize,
	chat:            AtomicUsize,
	listing:         AtomicUsize,
	auth_calls:      AtomicUsize,
	authorized:      AtomicUsize,
	unauthorized:    AtomicUsize,
	parent_requests: AtomicUsize,
	/// Instant the parent's `task` tool-call response was fully written: the
	/// spawn trigger.
	spawn_at:        Mutex<Option<Instant>>,
	/// Instant the first response byte of each child's first chat request was
	/// written.
	first_byte:      Mutex<BTreeMap<usize, Instant>>,
	last_request:    Mutex<Option<Instant>>,
	/// Method and path of requests the mock did not route, first few only.
	unmatched:       Mutex<Vec<String>>,
}

impl Mock {
	fn new(children: usize) -> Self {
		Self {
			children,
			connections: AtomicUsize::new(0),
			requests: AtomicUsize::new(0),
			chat: AtomicUsize::new(0),
			listing: AtomicUsize::new(0),
			auth_calls: AtomicUsize::new(0),
			authorized: AtomicUsize::new(0),
			unauthorized: AtomicUsize::new(0),
			parent_requests: AtomicUsize::new(0),
			spawn_at: Mutex::new(None),
			first_byte: Mutex::new(BTreeMap::new()),
			last_request: Mutex::new(None),
			unmatched: Mutex::new(Vec::new()),
		}
	}

	fn counters(&self) -> Json {
		json!({
			"connections": self.connections.load(Ordering::SeqCst),
			"requests": self.requests.load(Ordering::SeqCst),
			"chat_requests": self.chat.load(Ordering::SeqCst),
			"listing_requests": self.listing.load(Ordering::SeqCst),
			"auth_calls": self.auth_calls.load(Ordering::SeqCst),
			"authorized_requests": self.authorized.load(Ordering::SeqCst),
			"unauthorized_requests": self.unauthorized.load(Ordering::SeqCst),
			"parent_chat_requests": self.parent_requests.load(Ordering::SeqCst),
			"children_first_bytes": self.first_byte.lock().len(),
			"unmatched": *self.unmatched.lock(),
		})
	}
}

struct Request {
	method: String,
	path:   String,
	/// The request head, lower-cased.
	head:   String,
	body:   Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	haystack
		.windows(needle.len())
		.position(|window| window == needle)
}

async fn read_more(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> bool {
	let mut chunk = [0_u8; 8192];
	match stream.read(&mut chunk).await {
		Ok(0) | Err(_) => false,
		Ok(read) => {
			buffer.extend_from_slice(&chunk[..read]);
			true
		},
	}
}

/// Reads one HTTP/1.1 request (content-length or chunked body), leaving any
/// pipelined bytes in `buffer`. `None` when the peer closed.
async fn read_request(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<Request> {
	let head_end = loop {
		if let Some(position) = find(buffer, b"\r\n\r\n") {
			break position + 4;
		}
		if !read_more(stream, buffer).await {
			return None;
		}
	};
	let raw_head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
	let head = raw_head.to_ascii_lowercase();
	let mut request_line = raw_head.lines().next()?.split_whitespace();
	let method = request_line.next()?.to_owned();
	let path = request_line.next()?.to_owned();
	let length = head
		.lines()
		.find_map(|line| line.strip_prefix("content-length:"))
		.and_then(|value| value.trim().parse::<usize>().ok());
	let body = if head.contains("transfer-encoding: chunked") {
		let mut body = Vec::new();
		let mut position = head_end;
		loop {
			let line_end = loop {
				if let Some(found) = find(&buffer[position..], b"\r\n") {
					break position + found;
				}
				if !read_more(stream, buffer).await {
					return None;
				}
			};
			let size = std::str::from_utf8(&buffer[position..line_end])
				.ok()?
				.split(';')
				.next()?
				.trim();
			let size = usize::from_str_radix(size, 16).ok()?;
			position = line_end + 2;
			while buffer.len() < position + size + 2 {
				if !read_more(stream, buffer).await {
					return None;
				}
			}
			body.extend_from_slice(&buffer[position..position + size]);
			position += size + 2;
			if size == 0 {
				break;
			}
		}
		buffer.drain(..position);
		body
	} else {
		let length = length.unwrap_or(0);
		while buffer.len() < head_end + length {
			if !read_more(stream, buffer).await {
				return None;
			}
		}
		let body = buffer[head_end..head_end + length].to_vec();
		buffer.drain(..head_end + length);
		body
	};
	Some(Request { method, path, head, body })
}

async fn write_plain(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
	let response = format!(
		"HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
		body.len()
	);
	stream.write_all(response.as_bytes()).await?;
	stream.flush().await
}

fn push_chunk(out: &mut String, event: &str) {
	let _ = write!(out, "{:x}\r\n{event}\r\n", event.len());
}

/// Writes one chunked `text/event-stream` response. The head and the first
/// event leave in one write, so the caller's timestamp just before this call is
/// the first response byte. `mark` is stamped after the last event and before
/// the terminator, so a child spawned by that answer always reads a stamp taken
/// earlier.
async fn write_sse(
	stream: &mut TcpStream,
	events: &[String],
	mark: Option<&Mutex<Option<Instant>>>,
) -> std::io::Result<Instant> {
	let mut first = String::from(
		"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: \
		 no-cache\r\ntransfer-encoding: chunked\r\n\r\n",
	);
	let mut rest = events.iter();
	if let Some(event) = rest.next() {
		push_chunk(&mut first, event);
	}
	stream.write_all(first.as_bytes()).await?;
	stream.flush().await?;
	let first_byte = Instant::now();
	for event in rest {
		let mut chunk = String::new();
		push_chunk(&mut chunk, event);
		stream.write_all(chunk.as_bytes()).await?;
	}
	if let Some(mark) = mark {
		*mark.lock() = Some(Instant::now());
	}
	stream.write_all(b"0\r\n\r\n").await?;
	stream.flush().await?;
	Ok(first_byte)
}

fn chunk_event(delta: &Json, finish: Option<&str>) -> String {
	let value = json!({
		"id": "chatcmpl-bench",
		"object": "chat.completion.chunk",
		"created": 1,
		"model": "fake-model",
		"choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
	});
	format!("data: {value}\n\n")
}

fn usage_event() -> String {
	let value = json!({
		"id": "chatcmpl-bench",
		"object": "chat.completion.chunk",
		"created": 1,
		"model": "fake-model",
		"choices": [],
		"usage": {"prompt_tokens": 16, "completion_tokens": 2, "total_tokens": 18},
	});
	format!("data: {value}\n\n")
}

fn text_events(text: &str) -> Vec<String> {
	vec![
		chunk_event(&json!({"role": "assistant", "content": text}), None),
		chunk_event(&json!({}), Some("stop")),
		usage_event(),
		DONE.to_owned(),
	]
}

/// The parent's answer: one `task` call that starts `children` children.
fn task_call_events(children: usize) -> Vec<String> {
	let tasks: Vec<Json> = (0..children)
		.map(|index| json!({"task": format!("{CHILD_MARKER}{index:03} reply with one word")}))
		.collect();
	let arguments =
		json!({"context": "Bench batch context. Answer in one word.", "tasks": tasks}).to_string();
	let call = json!({
		"role": "assistant",
		"tool_calls": [{
			"index": 0,
			"id": "call_bench_task",
			"type": "function",
			"function": {"name": "task", "arguments": arguments},
		}],
	});
	vec![
		chunk_event(&call, None),
		chunk_event(&json!({}), Some("tool_calls")),
		usage_event(),
		DONE.to_owned(),
	]
}

fn child_index(body: &str) -> Option<usize> {
	let start = body.find(CHILD_MARKER)? + CHILD_MARKER.len();
	let digits: String = body[start..]
		.chars()
		.take_while(char::is_ascii_digit)
		.collect();
	digits.parse().ok()
}

async fn chat(stream: &mut TcpStream, mock: &Mock, request: &Request) -> std::io::Result<()> {
	let body = String::from_utf8_lossy(&request.body);
	let from_parent = body.contains(PARENT_MARKER);
	// Only the parent's main turn offers the `task` tool; an auxiliary request that
	// quotes the prompt does not, so it cannot consume the spawn answer.
	let offers_task = body.contains("\"name\":\"task\"");
	let first_parent_request =
		from_parent && offers_task && mock.parent_requests.fetch_add(1, Ordering::SeqCst) == 0;
	let child = if from_parent {
		None
	} else {
		child_index(&body)
	};
	let events = if first_parent_request {
		task_call_events(mock.children)
	} else {
		text_events("done")
	};
	let mark = first_parent_request.then_some(&mock.spawn_at);
	let first_byte = write_sse(stream, &events, mark).await?;
	if let Some(index) = child {
		mock.first_byte.lock().entry(index).or_insert(first_byte);
	}
	Ok(())
}

/// Notes a request the mock did not route. The guard drops before any await.
fn record_unmatched(mock: &Mock, request: &Request) {
	let mut unmatched = mock.unmatched.lock();
	if unmatched.len() < 8 {
		unmatched.push(format!("{} {}", request.method, request.path));
	}
}

/// Answers one request; `true` keeps the connection open for the next.
async fn respond(stream: &mut TcpStream, mock: &Mock, request: &Request) -> bool {
	mock.requests.fetch_add(1, Ordering::SeqCst);
	*mock.last_request.lock() = Some(Instant::now());
	let bearer = format!("authorization: bearer {}", API_KEY.to_ascii_lowercase());
	let authorized = request.head.lines().any(|line| line.trim() == bearer);
	if authorized {
		mock.authorized.fetch_add(1, Ordering::SeqCst);
	} else {
		mock.unauthorized.fetch_add(1, Ordering::SeqCst);
	}
	let path = request.path.split('?').next().unwrap_or("");
	let keep_alive = !request.head.contains("connection: close");
	let result = if path.contains("token") || path.contains("oauth") || path.contains("/auth") {
		mock.auth_calls.fetch_add(1, Ordering::SeqCst);
		write_plain(stream, "404 Not Found", "{}").await
	} else if request.method == "GET" && path.ends_with("/models") {
		mock.listing.fetch_add(1, Ordering::SeqCst);
		if authorized {
			write_plain(stream, "200 OK", LISTING).await
		} else {
			write_plain(stream, "401 Unauthorized", "{}").await
		}
	} else if request.method == "POST" && path.ends_with("/chat/completions") {
		mock.chat.fetch_add(1, Ordering::SeqCst);
		chat(stream, mock, request).await
	} else {
		record_unmatched(mock, request);
		write_plain(stream, "404 Not Found", "{}").await
	};
	result.is_ok() && keep_alive
}

async fn connection(mut stream: TcpStream, mock: Arc<Mock>) {
	let mut buffer = Vec::new();
	while let Some(request) = read_request(&mut stream, &mut buffer).await {
		if !respond(&mut stream, &mock, &request).await {
			break;
		}
	}
	let _ = stream.shutdown().await;
}

async fn serve(listener: TcpListener, mock: Arc<Mock>) {
	loop {
		let Ok((stream, _)) = listener.accept().await else {
			return;
		};
		mock.connections.fetch_add(1, Ordering::SeqCst);
		let _ = stream.set_nodelay(true);
		tokio::spawn(connection(stream, Arc::clone(&mock)));
	}
}

// ---------------------------------------------------------------------------------------------
// In-process project daemon (the same fixture `tests/it/support` serves)
// ---------------------------------------------------------------------------------------------

struct InProcessDaemon {
	shutdown: CancellationToken,
	serving:  JoinHandle<Result<(), omp_envd::EnvdError>>,
}

impl InProcessDaemon {
	async fn serve(root: &Path, state: &Path, con: Arc<Ctx>, trust: WorkspaceTrust) -> Self {
		let socket = omp_env::project_state::environment_socket(
			state,
			&omp_envd::daemon_policy::from_con(&con, trust),
		)
		.expect("environment socket");
		let convars = Arc::new(ConvarControlFactory::new(Arc::clone(&con)));
		let bridges = RegistryBridges {
			content: ActiveContentInputs { workspace_trust: trust, ..ActiveContentInputs::default() },
			..RegistryBridges::default()
		};
		let server = EnvServer::open_project(
			root,
			state,
			&omp_env::project_state::document_socket(state),
			Registry::new(),
			ExtHostConfig::current(
				Principal::new(sf!("daemon-tester"), sf!("Daemon Tester")),
				sf!("daemon-session"),
				1,
			)
			.expect("daemon host configuration"),
			None,
			false,
			None,
			&con,
			convars,
			bridges,
		)
		.await
		.expect("project daemon");
		let shutdown = CancellationToken::new();
		let serving = tokio::spawn({
			let server = Arc::new(server);
			let socket = socket.clone();
			let shutdown = shutdown.clone();
			async move { server.serve_uds(&socket, shutdown, None).await }
		});
		timeout(LISTEN_WAIT, async {
			while UnixStream::connect(&socket).await.is_err() {
				sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("the project daemon never listened");
		Self { shutdown, serving }
	}
}

impl Drop for InProcessDaemon {
	fn drop(&mut self) {
		self.shutdown.cancel();
		self.serving.abort();
	}
}

// ---------------------------------------------------------------------------------------------
// Worker: one measurement in a fresh process
// ---------------------------------------------------------------------------------------------

/// Store opens and discovery refreshes the process performed under one data
/// directory.
#[derive(Clone, Copy, Debug, Default)]
struct Opens {
	credential_store: usize,
	account_state:    usize,
	discovery:        usize,
}

impl Opens {
	fn under(data: &Path) -> Self {
		Self {
			credential_store: open_probe::count(Kind::CredentialStore, data),
			account_state:    open_probe::count(Kind::AccountState, data),
			discovery:        open_probe::count(Kind::Discovery, data),
		}
	}

	fn json(self) -> Json {
		json!({
			"credential_store": self.credential_store,
			"account_state": self.account_state,
			"discovery": self.discovery,
		})
	}
}

/// The directory-bearing environment every worker runs under, rooted at its
/// scratch directory.
fn layout_env(scratch: &Path) -> Vec<(&'static str, PathBuf)> {
	vec![
		("HOME", scratch.join("home")),
		("OMP_DATA_DIR", scratch.join("data")),
		("OMP_CONFIG_DIR", scratch.join("config")),
		("OMP_STATE_DIR", scratch.join("state")),
		("OMP_CACHE_DIR", scratch.join("cache")),
	]
}

fn proc_status_kb(field: &str) -> Option<u64> {
	let status = fs::read_to_string("/proc/self/status").ok()?;
	status.lines().find_map(|line| {
		line
			.strip_prefix(field)?
			.strip_prefix(':')?
			.trim()
			.strip_suffix("kB")?
			.trim()
			.parse()
			.ok()
	})
}

#[cfg(target_os = "linux")]
fn rusage_maxrss_kb() -> Option<u64> {
	// SAFETY: `rusage` is plain old data and `getrusage` only writes through the
	// pointer.
	let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
	// SAFETY: the pointer is valid for the call and `RUSAGE_SELF` is a defined
	// selector.
	let code = unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) };
	(code == 0).then(|| u64::try_from(usage.ru_maxrss).unwrap_or(0))
}

#[cfg(not(target_os = "linux"))]
const fn rusage_maxrss_kb() -> Option<u64> {
	None
}

/// How many project state directories the process tried to spawn a detached
/// daemon for: a spawn creates `envd.log` first.
fn envd_spawn_attempts(data: &Path) -> usize {
	fs::read_dir(data.join("projects"))
		.into_iter()
		.flatten()
		.flatten()
		.filter(|entry| entry.path().join("envd.log").exists())
		.count()
}

fn median_of(values: &[f64]) -> f64 {
	if values.is_empty() {
		return f64::NAN;
	}
	let mut sorted = values.to_vec();
	sorted.sort_by(f64::total_cmp);
	let middle = sorted.len() / 2;
	if sorted.len() % 2 == 1 {
		sorted[middle]
	} else {
		f64::midpoint(sorted[middle - 1], sorted[middle])
	}
}

async fn measure(shared_on: bool, children: usize, scratch: &Path) -> Json {
	let home = scratch.join("home");
	let agent = home.join(".omp").join("agent");
	let data = scratch.join("data");
	let project = scratch.join("project");
	for directory in [&agent, &data, &project] {
		fs::create_dir_all(directory).expect("scratch directory");
	}
	assert_eq!(
		std::env::var_os("OMP_DATA_DIR").as_deref(),
		Some(data.as_os_str()),
		"the orchestrator pins the worker's environment"
	);
	fs::write(project.join("README.md"), "bench project\n").expect("project file");
	let project = fs::canonicalize(&project).expect("canonical project root");

	let listener = TcpListener::bind("127.0.0.1:0")
		.await
		.expect("mock listener");
	let port = listener.local_addr().expect("mock address").port();
	let mock = Arc::new(Mock::new(children));
	let server = tokio::spawn(serve(listener, Arc::clone(&mock)));
	fs::write(
		agent.join("models.yml"),
		format!(
			"providers:\n  easycliproxy:\n    baseUrl: http://127.0.0.1:{port}/v1\n    apiKey: \
			 {API_KEY}\n    api: openai-completions\n    discovery:\n      type: openai-models-list\n"
		),
	)
	.expect("v1 models.yml");

	let con = Ctx::new();
	con.set_value(CONVAR, Value::Bool(shared_on), SetSource::Code)
		.expect("shared-auth convar");
	SV_SANDBOX_MODE
		.set(&con, ExecSandboxMode::Off)
		.expect("sandbox off");
	let con = Arc::new(con);

	let state = omp_env::project_state::directory(&data, &project).expect("project state");
	fs::create_dir_all(&state).expect("state directory");
	let decision = evaluate_workspace(&data, &project);
	let daemon = InProcessDaemon::serve(&project, &state, Arc::clone(&con), decision.trust()).await;

	let options = KernelOptions {
		model_override: true,
		workspace_trust: WorkspaceTrustSource::Fixed(decision),
		..KernelOptions::default()
	};
	let compose_started = Instant::now();
	let (mut kernel, mut session, _prompt) =
		Box::pin(compose_kernel(&data, &project, MODEL, Arc::clone(&con), options))
			.await
			.unwrap_or_else(|error| panic!("the parent composition failed: {error}"));
	let compose_ms = compose_started.elapsed().as_secs_f64() * 1000.0;
	let opens_parent = Opens::under(&data);
	let hwm_before_kb = proc_status_kb("VmHWM");

	let turn_started = Instant::now();
	let turn = kernel
		.run_turn(
			&mut session,
			TurnInput {
				text:        Str::new_static("bench-parent-prompt: start the children"),
				attachments: Vec::new(),
			},
			RunControl::new(CancellationToken::new(), Some(Instant::now() + Duration::from_secs(120))),
		)
		.await;
	let turn_ms = turn_started.elapsed().as_secs_f64() * 1000.0;
	let turn_note = match &turn {
		Ok(outcome) => format!("stop={:?}", outcome.stop),
		Err(error) => format!("error: {error}"),
	};

	let seen = timeout(Duration::from_secs(90), async {
		while mock.first_byte.lock().len() < children {
			sleep(Duration::from_millis(5)).await;
		}
	})
	.await;
	assert!(
		seen.is_ok(),
		"the real kernel path never delivered every child's first request to the mock: parent turn \
		 {turn_note}; mock saw {}",
		mock.counters()
	);

	// Let late work (discovery refreshes, journal writes) land before reading the
	// process.
	let settle_deadline = Instant::now() + Duration::from_secs(20);
	while Instant::now() < settle_deadline {
		let idle = (*mock.last_request.lock()).map_or(Duration::MAX, |at| at.elapsed());
		if idle >= Duration::from_millis(500) {
			break;
		}
		sleep(Duration::from_millis(50)).await;
	}

	let spawn_at = (*mock.spawn_at.lock()).expect("the parent's task call was answered");
	let latencies_ms: Vec<f64> = mock
		.first_byte
		.lock()
		.values()
		.map(|at| at.saturating_duration_since(spawn_at).as_secs_f64() * 1000.0)
		.collect();
	let latency_max = latencies_ms.iter().copied().fold(f64::MIN, f64::max);
	let latency_min = latencies_ms.iter().copied().fold(f64::MAX, f64::min);
	let hwm_kb = proc_status_kb("VmHWM");
	let result = json!({
		"arm": if shared_on { "on" } else { "off" },
		"children": children,
		"pid": std::process::id(),
		"latency_ms": latencies_ms,
		"latency_median_ms": median_of(&latencies_ms),
		"latency_max_ms": latency_max,
		"latency_min_ms": latency_min,
		"vm_hwm_kb": hwm_kb,
		"vm_hwm_before_turn_kb": hwm_before_kb,
		"vm_hwm_growth_kb": hwm_kb.zip(hwm_before_kb).map(|(end, before)| end.saturating_sub(before)),
		"vm_rss_kb": proc_status_kb("VmRSS"),
		"ru_maxrss_kb": rusage_maxrss_kb(),
		"net": mock.counters(),
		"opens": Opens::under(&data).json(),
		"opens_after_parent": opens_parent.json(),
		"compose_ms": compose_ms,
		"parent_turn_ms": turn_ms,
		"parent_turn": turn_note,
		"envd_spawn_attempts": envd_spawn_attempts(&data),
	});
	println!("BENCH_RESULT {result}");
	drop(kernel);
	drop(session);
	drop(daemon);
	server.abort();
	result
}

/// Stack reserved for the measurement thread and every runtime worker. A debug
/// build overflowed libtest's 2 MiB test stack inside `compose_kernel`, so the
/// worker runs on its own thread with this much address space. Stacks are
/// reserved, not touched, so it does not move the measured resident set.
const WORKER_STACK_BYTES: usize = 32 * 1024 * 1024;

/// One measurement of one cell inside a fresh process. Inert without
/// `OMP_BENCH_ARM`.
///
/// The runtime matches `omp`'s own `#[tokio::main]` (multi-thread, default
/// worker count); only the stack size differs, as described at
/// `WORKER_STACK_BYTES`.
#[test]
#[ignore = "worker of bench_orchestrator; one measurement per fresh process"]
fn bench_worker() {
	let Ok(arm) = std::env::var("OMP_BENCH_ARM") else {
		println!("bench_worker is driven by bench_orchestrator; OMP_BENCH_ARM is unset, nothing run");
		return;
	};
	let children: usize = std::env::var("OMP_BENCH_CHILDREN")
		.expect("OMP_BENCH_CHILDREN")
		.parse()
		.expect("a child count");
	let scratch = PathBuf::from(std::env::var("OMP_BENCH_SCRATCH").expect("OMP_BENCH_SCRATCH"));
	let shared_on = arm == "on";
	let measured = std::thread::Builder::new()
		.name("bench-measure".to_owned())
		.stack_size(WORKER_STACK_BYTES)
		.spawn(move || {
			tokio::runtime::Builder::new_multi_thread()
				.enable_all()
				.thread_stack_size(WORKER_STACK_BYTES)
				.build()
				.expect("the benchmark runtime")
				.block_on(measure(shared_on, children, &scratch))
		})
		.expect("the measurement thread");
	measured.join().expect("the measurement completed");
	// The result is printed; skip a slow teardown of detached background work.
	std::process::exit(0);
}

// ---------------------------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Arm {
	On,
	Off,
}

impl Arm {
	const fn label(self) -> &'static str {
		match self {
			Self::On => "on",
			Self::Off => "off",
		}
	}
}

/// xorshift64*: a seeded generator so the schedule and the bootstrap are
/// reproducible.
struct Rng(u64);

impl Rng {
	const fn new(seed: u64) -> Self {
		Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
	}

	fn next(&mut self) -> u64 {
		self.0 ^= self.0 >> 12;
		self.0 ^= self.0 << 25;
		self.0 ^= self.0 >> 27;
		self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
	}

	fn below(&mut self, bound: usize) -> usize {
		usize::try_from(self.next() % u64::try_from(bound).expect("bound")).expect("index")
	}

	fn shuffle<T>(&mut self, items: &mut [T]) {
		for index in (1..items.len()).rev() {
			items.swap(index, self.below(index + 1));
		}
	}
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
	std::env::var(name)
		.ok()
		.and_then(|value| value.trim().parse().ok())
		.unwrap_or(default)
}

fn capture(program: &str, args: &[&str]) -> String {
	Command::new(program)
		.args(args)
		.output()
		.ok()
		.map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
		.unwrap_or_default()
}

fn cpu_model() -> String {
	fs::read_to_string("/proc/cpuinfo")
		.ok()
		.and_then(|info| {
			info
				.lines()
				.find_map(|line| line.strip_prefix("model name"))
				.map(|rest| rest.trim_start_matches([' ', '\t', ':']).trim().to_owned())
		})
		.unwrap_or_default()
}

fn mem_total_kb() -> Option<u64> {
	let info = fs::read_to_string("/proc/meminfo").ok()?;
	info.lines().find_map(|line| {
		line
			.strip_prefix("MemTotal:")?
			.trim()
			.strip_suffix("kB")?
			.trim()
			.parse()
			.ok()
	})
}

fn os_release() -> String {
	fs::read_to_string("/etc/os-release")
		.ok()
		.and_then(|text| {
			text
				.lines()
				.find_map(|line| line.strip_prefix("PRETTY_NAME="))
				.map(|name| name.trim_matches('"').to_owned())
		})
		.unwrap_or_default()
}

fn runner_environment() -> Json {
	json!({
		"cpu_model": cpu_model(),
		"logical_cpus": std::thread::available_parallelism().map(usize::from).ok(),
		"mem_total_kb": mem_total_kb(),
		"kernel": capture("uname", &["-srvm"]),
		"os": os_release(),
		"rustc": capture("rustc", &["-V", "-v"]),
		"cgroup_cpu_max": fs::read_to_string("/sys/fs/cgroup/cpu.max").ok().map(|text| text.trim().to_owned()),
		"cargo_profile": std::env::var("OMP_BENCH_PROFILE").ok(),
		"debug_assertions": cfg!(debug_assertions),
		"git_sha": std::env::var("OMP_BENCH_GIT_SHA").ok(),
		"tokio_worker_threads": std::thread::available_parallelism().map(usize::from).ok(),
		"worker_stack_mib": WORKER_STACK_BYTES / (1024 * 1024),
		"bwrap": capture("sh", &["-c", "command -v bwrap || true"]),
	})
}

fn worker_test_name() -> String {
	let module = module_path!();
	let relative = module.split_once("::").map_or(module, |(_, rest)| rest);
	format!("{relative}::bench_worker")
}

fn tail(path: &Path, lines: usize) -> String {
	let text = fs::read_to_string(path).unwrap_or_default();
	let all: Vec<&str> = text.lines().collect();
	all[all.len().saturating_sub(lines)..].join("\n")
}

/// Runs one fresh worker process and returns its result row.
fn run_worker(exe: &Path, arm: Arm, children: usize, limit: Duration) -> Result<Json, String> {
	let scratch = tempfile::tempdir().map_err(|error| format!("scratch: {error}"))?;
	let stdout_path = scratch.path().join("worker.stdout");
	let stderr_path = scratch.path().join("worker.stderr");
	let stdout = fs::File::create(&stdout_path).map_err(|error| error.to_string())?;
	let stderr = fs::File::create(&stderr_path).map_err(|error| error.to_string())?;
	let mut command = Command::new(exe);
	command
		.args([
			worker_test_name().as_str(),
			"--exact",
			"--ignored",
			"--nocapture",
			"--test-threads=1",
		])
		.env("OMP_BENCH_ARM", arm.label())
		.env("OMP_BENCH_CHILDREN", children.to_string())
		.env("OMP_BENCH_SCRATCH", scratch.path())
		.env("OMP_LLM_KEY_SOURCE", "local-file")
		.env("OMP_ANTIGRAVITY_VERSION", "1.0.0")
		.env_remove("OMP_PROFILE")
		.env_remove("OMP_EASYCLIPROXY_API_KEY")
		.env_remove("OMP_DEFAULT_MODEL")
		.stdin(Stdio::null())
		.stdout(stdout)
		.stderr(stderr);
	for (name, path) in layout_env(scratch.path()) {
		command.env(name, path);
	}
	let started = Instant::now();
	let mut child = command
		.spawn()
		.map_err(|error| format!("spawn worker: {error}"))?;
	let status = loop {
		if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
			break status;
		}
		if started.elapsed() > limit {
			let _ = child.kill();
			let _ = child.wait();
			return Err(format!(
				"worker timed out after {limit:?}\n--- stdout tail\n{}\n--- stderr tail\n{}",
				tail(&stdout_path, 40),
				tail(&stderr_path, 60)
			));
		}
		std::thread::sleep(Duration::from_millis(100));
	};
	let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
	let output = fs::read_to_string(&stdout_path).unwrap_or_default();
	let row = output
		.lines()
		.find_map(|line| {
			const TAG: &str = "BENCH_RESULT ";
			line.find(TAG).map(|at| &line[at + TAG.len()..])
		})
		.and_then(|line| serde_json::from_str::<Json>(line).ok());
	let Some(mut row) = row else {
		return Err(format!(
			"worker produced no result (status {status})\n--- stdout tail\n{}\n--- stderr tail\n{}",
			tail(&stdout_path, 40),
			tail(&stderr_path, 60)
		));
	};
	row["wall_ms"] = json!(wall_ms);
	Ok(row)
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
	let index = ((sorted.len() - 1) as f64 * q).round() as usize;
	sorted[index]
}

/// Percentile bootstrap 95% interval of the median.
fn median_ci(values: &[f64], rng: &mut Rng) -> (f64, f64) {
	let mut sample = vec![0.0; values.len()];
	let mut medians = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
	for _ in 0..BOOTSTRAP_RESAMPLES {
		for slot in &mut sample {
			*slot = values[rng.below(values.len())];
		}
		medians.push(median_of(&sample));
	}
	medians.sort_by(f64::total_cmp);
	(quantile(&medians, 0.025), quantile(&medians, 0.975))
}

/// Percentile bootstrap 95% interval of median(on) / median(off); the arms
/// resample independently.
fn ratio_ci(on: &[f64], off: &[f64], rng: &mut Rng) -> Option<(f64, f64, f64)> {
	let point_off = median_of(off);
	if point_off == 0.0 || !point_off.is_finite() {
		return None;
	}
	let mut sample_on = vec![0.0; on.len()];
	let mut sample_off = vec![0.0; off.len()];
	let mut ratios = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
	for _ in 0..BOOTSTRAP_RESAMPLES {
		for slot in &mut sample_on {
			*slot = on[rng.below(on.len())];
		}
		for slot in &mut sample_off {
			*slot = off[rng.below(off.len())];
		}
		let denominator = median_of(&sample_off);
		if denominator != 0.0 {
			ratios.push(median_of(&sample_on) / denominator);
		}
	}
	if ratios.is_empty() {
		return None;
	}
	ratios.sort_by(f64::total_cmp);
	Some((median_of(on) / point_off, quantile(&ratios, 0.025), quantile(&ratios, 0.975)))
}

type Cells = BTreeMap<(usize, Arm), Vec<Json>>;

fn column(
	cells: &Cells,
	children: usize,
	arm: Arm,
	pick: &dyn Fn(&Json) -> Option<f64>,
) -> Vec<f64> {
	cells
		.get(&(children, arm))
		.map(|rows| rows.iter().filter_map(pick).collect())
		.unwrap_or_default()
}

fn table(
	title: &str,
	unit: &str,
	cells: &Cells,
	counts: &[usize],
	pick: &dyn Fn(&Json) -> Option<f64>,
	rng: &mut Rng,
) -> String {
	let mut out = format!("\n### {title} ({unit}; median [95% bootstrap CI], n = processes)\n\n");
	out.push_str("| children | on | off | on/off ratio |\n|---:|---|---|---|\n");
	for &children in counts {
		let on = column(cells, children, Arm::On, pick);
		let off = column(cells, children, Arm::Off, pick);
		if on.is_empty() || off.is_empty() {
			continue;
		}
		let (on_lo, on_hi) = median_ci(&on, rng);
		let (off_lo, off_hi) = median_ci(&off, rng);
		let ratio = ratio_ci(&on, &off, rng).map_or_else(
			|| "n/a (off median 0)".to_owned(),
			|(point, lo, hi)| format!("{point:.3} [{lo:.3}, {hi:.3}]"),
		);
		let _ = writeln!(
			out,
			"| {children} | {:.2} [{on_lo:.2}, {on_hi:.2}] (n={}) | {:.2} [{off_lo:.2}, {off_hi:.2}] \
			 (n={}) | {ratio} |",
			median_of(&on),
			on.len(),
			median_of(&off),
			off.len()
		);
	}
	out
}

fn number(row: &Json, path: &[&str]) -> Option<f64> {
	let mut value = row;
	for key in path {
		value = value.get(*key)?;
	}
	value.as_f64()
}

fn print_tables(cells: &Cells, counts: &[usize], seed: u64) {
	let mut rng = Rng::new(seed ^ 0xb007_57a9);
	let kib_to_mib = |kb: f64| kb / 1024.0;
	let mut out = String::new();
	out.push_str("\n## (a) First-request latency per child: spawn to first response byte\n");
	out.push_str(&table(
		"median child latency per process",
		"ms",
		cells,
		counts,
		&|row| number(row, &["latency_median_ms"]),
		&mut rng,
	));
	out.push_str(&table(
		"slowest child per process",
		"ms",
		cells,
		counts,
		&|row| number(row, &["latency_max_ms"]),
		&mut rng,
	));
	out.push_str("\n## (b) Peak RSS of the process\n");
	out.push_str(&table(
		"peak RSS (VmHWM at end)",
		"MiB",
		cells,
		counts,
		&|row| number(row, &["vm_hwm_kb"]).map(kib_to_mib),
		&mut rng,
	));
	out.push_str(&table(
		"peak RSS growth since the parent was composed",
		"MiB",
		cells,
		counts,
		&|row| number(row, &["vm_hwm_growth_kb"]).map(kib_to_mib),
		&mut rng,
	));
	out.push_str("\n## (c) Network seen by the mock\n");
	for (title, key) in [
		("TCP connections accepted", "connections"),
		("HTTP requests", "requests"),
		("chat requests", "chat_requests"),
		("discovery listing requests (GET /models)", "listing_requests"),
		("auth / token endpoint calls", "auth_calls"),
	] {
		out.push_str(&table(
			title,
			"count",
			cells,
			counts,
			&|row| number(row, &["net", key]),
			&mut rng,
		));
	}
	out.push_str("\n## (d) Auth-stack opens (open_probe, whole process)\n");
	for (title, key) in [
		("credential store opens", "credential_store"),
		("account state opens", "account_state"),
		("discovery refreshes", "discovery"),
	] {
		out.push_str(&table(
			title,
			"count",
			cells,
			counts,
			&|row| number(row, &["opens", key]),
			&mut rng,
		));
	}
	println!("{out}");
}

/// Measures `sv_task_shared_auth_stack` on versus off through the real kernel
/// and subagent path.
///
/// Environment: `OMP_BENCH_REPS` (default 9, at least 5), `OMP_BENCH_CHILDREN`
/// (default `1,4,16`), `OMP_BENCH_SEED`, `OMP_BENCH_WORKER_TIMEOUT_S`,
/// `OMP_BENCH_PROFILE` and `OMP_BENCH_GIT_SHA` (labels for the report).
#[test]
#[ignore = "benchmark; run explicitly with --run-ignored only --no-capture"]
fn bench_orchestrator() {
	let reps = env_or("OMP_BENCH_REPS", 9_usize).max(5);
	let counts: Vec<usize> = std::env::var("OMP_BENCH_CHILDREN")
		.unwrap_or_else(|_| "1,4,16".to_owned())
		.split(',')
		.filter_map(|part| part.trim().parse().ok())
		.filter(|count| *count > 0)
		.collect();
	assert!(!counts.is_empty(), "OMP_BENCH_CHILDREN lists at least one child count");
	let seed = env_or("OMP_BENCH_SEED", 20_261_214_u64);
	let limit = Duration::from_secs(env_or("OMP_BENCH_WORKER_TIMEOUT_S", 240_u64));
	let exe = std::env::current_exe().expect("the test binary");

	println!("ENV {}", runner_environment());
	println!(
		"PLAN {}",
		json!({
			"reps": reps,
			"children": counts,
			"seed": seed,
			"warmup": "one discarded worker per (arm, child count), on then off",
			"interleave": "per rep: child counts shuffled; arms ABBA by rep parity (even: on,off; odd: off,on)",
			"worker": worker_test_name(),
		})
	);

	let mut rng = Rng::new(seed);
	for &children in &counts {
		for arm in [Arm::On, Arm::Off] {
			let row = run_worker(&exe, arm, children, limit)
				.unwrap_or_else(|error| panic!("warm-up {} x{children} failed: {error}", arm.label()));
			println!("RAW {}", json!({"phase": "warmup", "row": row}));
		}
	}

	let mut cells = Cells::new();
	let mut sequence = 0_usize;
	for rep in 0..reps {
		let mut order = counts.clone();
		rng.shuffle(&mut order);
		for children in order {
			let arms = if rep % 2 == 0 {
				[Arm::On, Arm::Off]
			} else {
				[Arm::Off, Arm::On]
			};
			for (position, arm) in arms.into_iter().enumerate() {
				let row = run_worker(&exe, arm, children, limit).unwrap_or_else(|error| {
					panic!("rep {rep} {} x{children} failed: {error}", arm.label())
				});
				println!(
					"RAW {}",
					json!({
						"phase": "measured",
						"rep": rep,
						"seq": sequence,
						"position_in_pair": position,
						"row": row,
					})
				);
				sequence += 1;
				cells.entry((children, arm)).or_default().push(row);
			}
		}
	}
	print_tables(&cells, &counts, seed);
}
