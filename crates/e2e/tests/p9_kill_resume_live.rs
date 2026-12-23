#![cfg(unix)]
//! ADR 0085 O8 live: kill-and-resume through the production REAPI attach path.
//!
//! A real OMP chat, with the tool roster enabled, runs one `remote_build`
//! scripted through a gateway (no live model). The test answers the approval
//! prompt with `y` (allow once) over the chat's debug socket. `remote_build`
//! returns the journaled job id to the model as its tool result; the gateway
//! reads the id off the next inference call and reports it, then answers a
//! later call with a turn-ending reply so the chat's loop idles instead of
//! sitting in a held call (the job board is polled only between inference
//! calls). The backend accepts late; that wakes the idle loop, which journals
//! the accepted handle. The test waits for that journal entry, then SIGKILLs
//! the chat's process group and resumes with `omp jobs --journal <oms> attach
//! <id>`, the production `ResumeConnection` path. The key must not
//! appear in anything the run wrote. The real `~/.o2/config.cfg` is never read
//! or written: the chat's config is a scratch file under `OMP_CONFIG_DIR`.
//!
//! It spends `BuildBuddy` runner time, so it is `#[ignore]`d and runs only with
//! `LIVE_DELEGATED_TESTS=1`, under the owner's USD 5 cap (ADR 0085 Q5).
use std::{
	fmt::Write as _,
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

use bytes::Bytes;
use flume::Sender;
use nix::{
	errno::Errno,
	fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
	pty::{Winsize, openpty},
	sys::signal::{Signal, killpg},
	unistd::{Pid, ttyname},
};
use omp_ai::{
	Answer, BlockKind, Error as InferenceError, Registry,
	call::{Call, ContentPart, OpaqueJson, OperationCall, ToolResultContent},
	event::{ChatEvent, Completion, FinishReason, ToolCall},
	id::ToolCallId,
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
use omp_core::{Hash32, dirs::CONFIG_DIR_NAME, sf};
use omp_driver::discovery::native::user_extension_root;
use omp_e2e::{
	Result, error,
	support::{OwnedProcess, install_omp_binary_env, omp_binary},
};
use omp_exec_reapi::{
	digest as reapi_digest,
	proto::{
		build::bazel::remote::execution::v2 as wire,
		google::{bytestream, longrunning},
	},
};
use omp_ext::{
	trust::{GrantDuration, GrantsFile, grants_path},
	workspace_trust::{
		CanonicalHome, TrustChannel, TrustDecision, WorkspaceTrustGrant,
		inventory::{InventoryBudget, inventory},
	},
};
use omp_tool::{
	Claims, Constraint, Effects, Precedence, Presentation, Registry as ToolRegistry, Rev, ToolSpec,
};
use prost::Message as _;
use prost_types::Any;
use serde_json::{Value, json};
use tokio::time;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};
use tower::Service;

const ENDPOINT: &str = "grpcs://app.buildbuddy.io";
const IMAGE: &str = "docker://ghcr.io/blyzer/omp-reapi@sha256:\
                     d6efe137f6c2cfc425585185263c2850ec00b929fe4e9e3aabc24a8b10a9e7e5";
const RECIPE: &str = "check-pkg";
/// The scratch project's `justfile`: the one recipe the remote job runs. It
/// holds the job in flight for twenty seconds, long enough for the test to kill
/// the chat mid-flight, then succeeds.
const REMOTE_JUSTFILE: &str = "check-pkg pkg:\n    sleep 20\n    echo o8-remote-ok {{ pkg }}\n";
const PACKAGE: &str = "omp-driver";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the chat may take to reach the approval prompt and journal the job.
const JOB_LIMIT: Duration = Duration::from_secs(180);
const POLL_PACE: Duration = Duration::from_millis(200);
/// How long the journal may take to record an accepted execution before the
/// test fails.
const ACCEPT_LIMIT: Duration = Duration::from_secs(120);
/// How late the local fake backend accepts the job, after the chat's later
/// calls.
const ACCEPT_DELAY: Duration = Duration::from_secs(5);
/// The approval overlay's title, and its allow-once key (`approval_frame`,
/// crates/chat/src/host.rs: `y` approves; `route_approval_key` lowercases it).
const APPROVAL_TITLE: &str = "Allow a remote build on";
const APPROVE_KEY: &str = "y";

/// Persists the same exact workspace grant a user confirmation produces. A
/// tool-enabled chat in an untrusted project waits on that decision and never
/// reaches the model.
fn trust_workspace(project: &Path, home: &Path) {
	let data_dir = home.join("data");
	let inputs =
		inventory(project, &data_dir, &InventoryBudget::default()).expect("workspace inputs");
	let grant = WorkspaceTrustGrant::exact(
		project,
		*inputs.digest(),
		TrustChannel::Cli,
		GrantDuration::Persistent,
	)
	.expect("exact workspace grant");
	let written = GrantsFile::persist_workspace_trust(
		&grants_path(&data_dir),
		grant,
		&TrustDecision::Untrusted,
		&CanonicalHome::resolve(Some(home)),
	)
	.expect("persist workspace trust");
	assert!(written.is_ok(), "the new workspace grant is accepted");
}

/// An in-process REAPI server on a loopback port (adapted from p13). The first
/// `execute` answers `done=false`, so the backend has ACCEPTED a running job
/// before the kill; `wait_execution` answers `done=true` with exit 0, which is
/// what `omp jobs attach` sees when it reconnects. The chat and attach dial it
/// over plaintext `grpc://127.0.0.1:<port>`, which the endpoint rules allow.
#[derive(Clone)]
struct FakeReapi {
	/// Fires each time `execute` is answered: the backend has accepted the job.
	accepted: Sender<()>,
	/// Set by the test once the chat is dead. Until then the job is still
	/// running, so `wait_execution` holds; afterwards it answers `done`.
	finished: Arc<AtomicBool>,
}

type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

fn blob_digest(bytes: &[u8]) -> omp_exec::Digest {
	omp_exec::Digest::new(Hash32::sum(bytes), bytes.len() as u64)
}

fn make_operation(done: bool) -> longrunning::Operation {
	let response = wire::ExecuteResponse {
		result: Some(wire::ActionResult {
			exit_code: 0,
			stdout_digest: Some(reapi_digest::to_wire(blob_digest(b"out"))),
			stderr_digest: Some(reapi_digest::to_wire(blob_digest(b"err"))),
			..Default::default()
		}),
		..Default::default()
	};
	longrunning::Operation {
		name: "operations/o8-test".to_owned(),
		done,
		result: done.then(|| {
			longrunning::operation::Result::Response(Any {
				type_url: "type.googleapis.com/build.bazel.remote.execution.v2.ExecuteResponse"
					.to_owned(),
				value:    response.encode_to_vec(),
			})
		}),
		..Default::default()
	}
}

fn server_caps() -> wire::ServerCapabilities {
	wire::ServerCapabilities {
		cache_capabilities: Some(wire::CacheCapabilities {
			digest_functions: vec![1],
			action_cache_update_capabilities: Some(wire::ActionCacheUpdateCapabilities {
				update_enabled: false,
			}),
			..Default::default()
		}),
		execution_capabilities: Some(wire::ExecutionCapabilities {
			digest_function: 1,
			exec_enabled: true,
			..Default::default()
		}),
		..Default::default()
	}
}

#[tonic::async_trait]
impl wire::execution_server::Execution for FakeReapi {
	async fn execute(
		&self,
		_req: Request<wire::ExecuteRequest>,
	) -> std::result::Result<Response<ExecStream>, Status> {
		// Acceptance arrives late, after the chat has issued its later calls: the job
		// board is polled only between inference calls, so the loop must idle (not sit
		// in a held call) for the acceptance to be journaled.
		time::sleep(ACCEPT_DELAY).await;
		let _ = self.accepted.try_send(());
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(make_operation(false))]))))
	}

	async fn wait_execution(
		&self,
		_req: Request<wire::WaitExecutionRequest>,
	) -> std::result::Result<Response<ExecStream>, Status> {
		// A running job: hold the watch open until the test releases it, so the
		// chat is killed mid-flight and attach is what sees the job finish.
		while !self.finished.load(Ordering::Acquire) {
			time::sleep(Duration::from_millis(50)).await;
		}
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(make_operation(true))]))))
	}
}

#[tonic::async_trait]
impl wire::capabilities_server::Capabilities for FakeReapi {
	async fn get_capabilities(
		&self,
		_req: Request<wire::GetCapabilitiesRequest>,
	) -> std::result::Result<Response<wire::ServerCapabilities>, Status> {
		Ok(Response::new(server_caps()))
	}
}

#[tonic::async_trait]
impl wire::content_addressable_storage_server::ContentAddressableStorage for FakeReapi {
	async fn find_missing_blobs(
		&self,
		req: Request<wire::FindMissingBlobsRequest>,
	) -> std::result::Result<Response<wire::FindMissingBlobsResponse>, Status> {
		Ok(Response::new(wire::FindMissingBlobsResponse {
			missing_blob_digests: req.into_inner().blob_digests,
		}))
	}

	async fn batch_update_blobs(
		&self,
		req: Request<wire::BatchUpdateBlobsRequest>,
	) -> std::result::Result<Response<wire::BatchUpdateBlobsResponse>, Status> {
		let responses = req
			.into_inner()
			.requests
			.into_iter()
			.map(|r| wire::batch_update_blobs_response::Response { digest: r.digest, status: None })
			.collect();
		Ok(Response::new(wire::BatchUpdateBlobsResponse { responses }))
	}
}

#[tonic::async_trait]
impl bytestream::byte_stream_server::ByteStream for FakeReapi {
	async fn write(
		&self,
		mut req: Request<tonic::Streaming<bytestream::WriteRequest>>,
	) -> std::result::Result<Response<bytestream::WriteResponse>, Status> {
		while req.get_mut().message().await?.is_some() {}
		Ok(Response::new(bytestream::WriteResponse { committed_size: 0 }))
	}
}

#[tonic::async_trait]
impl longrunning::operations_server::Operations for FakeReapi {
	async fn cancel_operation(
		&self,
		_req: Request<longrunning::CancelOperationRequest>,
	) -> std::result::Result<Response<()>, Status> {
		Ok(Response::new(()))
	}
}

/// Boots the fake on a random loopback port and returns its `grpc://` endpoint.
async fn start_fake_reapi() -> (String, flume::Receiver<()>, Arc<AtomicBool>) {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
		.await
		.expect("bind fake REAPI");
	let addr = listener.local_addr().expect("fake REAPI address");
	let (accepted_tx, accepted) = flume::bounded(8);
	let finished = Arc::new(AtomicBool::new(false));
	let fake = FakeReapi { accepted: accepted_tx, finished: Arc::clone(&finished) };
	tokio::spawn(
		Server::builder()
			.add_service(wire::execution_server::ExecutionServer::new(fake.clone()))
			.add_service(wire::capabilities_server::CapabilitiesServer::new(fake.clone()))
			.add_service(
				wire::content_addressable_storage_server::ContentAddressableStorageServer::new(
					fake.clone(),
				),
			)
			.add_service(bytestream::byte_stream_server::ByteStreamServer::new(fake.clone()))
			.add_service(longrunning::operations_server::OperationsServer::new(fake))
			.serve_with_incoming(TcpListenerStream::new(listener)),
	);
	(format!("grpc://{addr}"), accepted, finished)
}

/// Runs git in `root` and fails on a nonzero exit.
fn run_git(root: &Path, args: &[&str]) -> Result<()> {
	let status = std::process::Command::new("git")
		.args(args)
		.current_dir(root)
		.status()
		.map_err(|source| error(format!("running git {args:?}: {source}")))?;
	if status.success() {
		Ok(())
	} else {
		Err(error(format!("git {args:?} exited with {status}")))
	}
}

/// Copies the shipped `extensions/buildbuddy` package, unchanged, under the
/// user extension root for `home`. Unchanged means its real endpoint and its
/// `env.net` scope stay as shipped, so the lookup reaches `BuildBuddy` itself.
/// That lookup is the only thing that can find a job whose acceptance was not
/// journaled.
fn install_buildbuddy_extension(home: &Path) -> Result<()> {
	let root = user_extension_root(home)
		.map_err(|source| error(format!("resolving the user extension root: {source}")))?
		.join("buildbuddy");
	let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/buildbuddy");
	copy_dir(&shipped, &root)
}

/// Waits until the session journal holds an accepted execution: the record's
/// `execution_state` is `Accepted` and its `reattach_handle` is set. Those are
/// the two conditions `resumable` requires (crates/agent/src/jobs.rs). A kill
/// before both are journaled leaves attach with `NotAccepted`, so the test must
/// not kill earlier. Polls the raw bytes: the journal is binary. Fails at
/// `ACCEPT_LIMIT`, never hangs.
async fn wait_for_accepted_handle(session: &Path) -> Result<()> {
	let deadline = Instant::now() + ACCEPT_LIMIT;
	loop {
		if let Ok(bytes) = fs::read(session)
			&& accepted_handle_recorded(&bytes)
		{
			return Ok(());
		}
		if Instant::now() >= deadline {
			return Err(error("the journal never recorded an accepted execution"));
		}
		time::sleep(POLL_PACE).await;
	}
}

/// Whether the journal holds an accepted, recoverable handle. `resumable` needs
/// `execution_state` set to `accepted` (strum kebab-case,
/// crates/exec/src/result.rs) and `reattach_handle` present (jobs.rs:2278). The
/// journal is JSON ops and the handle is itself a JSON string, so its quotes
/// are backslash-escaped on disk: `\"operation\":\"operations/...\"`. An empty
/// operation is the unrecoverable case.
fn accepted_handle_recorded(bytes: &[u8]) -> bool {
	accepted_operation(bytes).is_some()
}

/// The backend operation name the journal recorded for the accepted handle, or
/// `None` while the state is not `accepted`, the handle is absent, or its
/// operation is empty. The name is what the run's evidence cites.
fn accepted_operation(bytes: &[u8]) -> Option<String> {
	if !contains(bytes, b"\"custom:execution_state\",\"accepted\"") {
		return None;
	}
	let at = find(bytes, b"\"custom:reattach_handle\"")?;
	const KEY: &[u8] = b"\\\"operation\\\":\\\"";
	let tail = &bytes[at..];
	let start = find(tail, KEY)? + KEY.len();
	// The value ends at the backslash that escapes its closing quote.
	let len = tail[start..].iter().position(|byte| *byte == b'\\')?;
	if len == 0 {
		return None;
	}
	String::from_utf8(tail[start..start + len].to_vec()).ok()
}

/// Index of the first occurrence of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	haystack
		.windows(needle.len())
		.position(|window| window == needle)
}

#[cfg(test)]
mod accepted_handle_check {
	use super::{accepted_handle_recorded, accepted_operation};

	/// A journal line shaped like the one a real local run wrote for the job
	/// record: the state, the schema and backend, then the handle as an escaped
	/// JSON string. `handle` is the already-escaped JSON text of the handle.
	fn journal(state: &str, handle: &str) -> Vec<u8> {
		format!(
			r#"data: {{"ops":[["set",28,"custom:execution_state","{state}"],["set",28,"custom:reattach_schema","v1"],["set",28,"custom:backend","remote"],["set",28,"custom:reattach_handle","{handle}"]]}}"#
		)
		.into_bytes()
	}

	/// The escaped handle a real accepted run recorded, for the given operation.
	fn handle(operation: &str) -> String {
		format!(
			r#"{{\"schema\":\"V1\",\"backend\":\"remote\",\"operation\":\"{operation}\",\"id\":\"x\"}}"#
		)
	}

	#[test]
	fn a_recorded_operation_is_accepted() {
		assert!(accepted_handle_recorded(&journal("accepted", &handle("operations/abc123"))));
	}

	#[test]
	fn the_recorded_operation_name_is_returned() {
		assert_eq!(
			accepted_operation(&journal("accepted", &handle("operations/abc123"))).as_deref(),
			Some("operations/abc123"),
		);
	}

	#[test]
	fn an_empty_operation_is_refused() {
		assert!(!accepted_handle_recorded(&journal("accepted", &handle(""))));
	}

	#[test]
	fn a_handle_while_still_requested_is_refused() {
		// The real failure journal held state `requested`; a handle alone must not
		// pass.
		assert!(!accepted_handle_recorded(&journal("requested", &handle("operations/abc"))));
	}

	#[test]
	fn an_accepted_state_without_a_handle_op_is_refused() {
		let bytes = br#"data: {"ops":[["set",28,"custom:execution_state","accepted"]]}"#.to_vec();
		assert!(!accepted_handle_recorded(&bytes));
	}

	#[test]
	fn a_handle_without_an_operation_key_is_refused() {
		assert!(!accepted_handle_recorded(&journal("accepted", "{}")));
	}
}

/// Whether `haystack` contains `needle` as a contiguous byte run.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
	haystack
		.windows(needle.len())
		.any(|window| window == needle)
}

/// Recursively copies the directory tree at `from` to `to`.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
	fs::create_dir_all(to)
		.map_err(|source| error(format!("creating {}: {source}", to.display())))?;
	for entry in
		fs::read_dir(from).map_err(|source| error(format!("reading {}: {source}", from.display())))?
	{
		let entry = entry
			.map_err(|source| error(format!("reading an entry of {}: {source}", from.display())))?;
		let kind = entry
			.file_type()
			.map_err(|source| error(format!("inspecting {}: {source}", entry.path().display())))?;
		let target = to.join(entry.file_name());
		if kind.is_dir() {
			copy_dir(&entry.path(), &target)?;
		} else if kind.is_file() {
			fs::copy(entry.path(), &target)
				.map_err(|source| error(format!("copying {}: {source}", entry.path().display())))?;
		}
	}
	Ok(())
}

/// Writes `text` to `relative` under `root`, creating parent directories.
fn write_file(root: &Path, relative: &str, text: &str) -> Result<()> {
	let path = root.join(relative);
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)
			.map_err(|source| error(format!("creating {}: {source}", parent.display())))?;
	}
	fs::write(&path, text).map_err(|source| error(format!("writing {}: {source}", path.display())))
}

/// The project as a git repository with one commit holding the toolchain pins
/// the planner reads (copied from `p9_recovery_lookup`) and a one-recipe
/// `justfile`. Input capture refuses a tree that is not a repository, and an
/// uncommitted one.
///
/// The runner executes `just check-pkg <package>` against this uploaded tree,
/// so it needs a `check-pkg` recipe to run. The recipe is a short sleep, not a
/// real `cargo check`: the job stays in flight while the test kills the chat,
/// it is deterministic, and it costs seconds of runner time.
fn write_project(root: &Path) -> Result<()> {
	write_file(root, "rust-toolchain.toml", "[toolchain]\nchannel = \"nightly-2026-08-08\"\n")?;
	write_file(root, ".github/workflows/ci.yml", "steps:\n      tool: nextest@0.9.146\n")?;
	write_file(root, "crates/py/scripts/fetch-python.sh", "TAG=20260807\nVER=3.14.1\n")?;
	write_file(root, "justfile", REMOTE_JUSTFILE)?;
	run_git(root, &["init", "-q", "-b", "main"])?;
	run_git(root, &["add", "-A"])?;
	run_git(root, &[
		"-c",
		"user.name=o8",
		"-c",
		"user.email=o8@example.invalid",
		"commit",
		"-q",
		"-m",
		"baseline",
	])
}

/// The scratch config: the full `sv_exec_remote_*` set plus this run's flags.
/// The credential names an env var read at run time, so the key never reaches
/// disk.
fn scratch_config(endpoint: &str) -> String {
	let mut text = String::new();
	text.push_str("cl_startup_check_update 0\n");
	text.push_str("sv_exec_accepted true\n");
	text.push_str("sv_exec_agent_runs true\n");
	text.push_str("sv_exec_remote_arch_spelling short\n");
	text.push_str("sv_exec_remote_credential \"env:OMP_O8_REAPI_KEY\"\n");
	text.push_str("sv_exec_remote_credential_header x-buildbuddy-api-key\n");
	// The operator-only recovery request (ADR 0040, `sv_exec_recovery_operation`).
	// Empty means `omp jobs attach` never performs the lookup, so a kill before
	// acceptance fails with "cannot look up an accepted execution" without asking
	// the backend.
	text.push_str("sv_exec_recovery_operation \"POST /rpc/BuildBuddyService/GetExecution\"\n");
	let _ = writeln!(text, "sv_exec_remote_endpoint \"{endpoint}\"");
	text.push_str("sv_exec_remote_fixed_properties workload-isolation-type=oci\n");
	let _ = writeln!(text, "sv_exec_remote_image \"{IMAGE}\"");
	text.push_str("sv_exec_remote_profile buildbuddy\n");
	text
}

/// Reads the job id out of a successful `remote_build` tool result in `call`.
/// `remote_build` answers `Payload { job, destination }` after journaling the
/// job, so a call carrying the id proves the job is durable.
fn job_in_call(call: &Call) -> Option<String> {
	let OperationCall::Chat(chat) = &call.operation else {
		return None;
	};
	for message in chat.messages.iter() {
		for part in message.content.iter() {
			let ContentPart::ToolResult { is_error: false, content, .. } = part else {
				continue;
			};
			for item in content.iter() {
				let value: Option<Value> = match item {
					ToolResultContent::Text(text) => serde_json::from_str(text.as_str()).ok(),
					ToolResultContent::Json(OpaqueJson(value)) => Some((**value).clone()),
					_ => None,
				};
				if let Some(job) = value
					.as_ref()
					.and_then(|v| v.get("job"))
					.and_then(Value::as_str)
				{
					return Some(job.to_owned());
				}
			}
		}
	}
	None
}

/// Wraps the fake provider. On the call carrying the job id it reports the id,
/// then holds that reply, so the chat is mid-turn when the test kills it.
#[derive(Clone)]
struct JobRoute {
	fake:       FakeProvider,
	job:        Sender<String>,
	/// Set once the call carrying the job id has been answered; the call after
	/// it is the final one, which is answered with a turn-ending reply.
	seen:       Arc<AtomicBool>,
	/// Fires when the final call arrives: the loop has gone round once more.
	final_call: Sender<()>,
}

impl Service<LayerCall<Call>> for JobRoute {
	type Error = InferenceError;
	type Future = Pin<Box<dyn Future<Output = std::result::Result<Answer, InferenceError>> + Send>>;
	type Response = Answer;

	fn poll_ready(
		&mut self,
		context: &mut Context<'_>,
	) -> Poll<std::result::Result<(), Self::Error>> {
		<FakeProvider as Service<Call>>::poll_ready(&mut self.fake, context)
	}

	fn call(&mut self, request: LayerCall<Call>) -> Self::Future {
		let job = job_in_call(&request.payload);
		let response = <FakeProvider as Service<Call>>::call(&mut self.fake, request.payload);
		let sender = self.job.clone();
		let seen = Arc::clone(&self.seen);
		let final_call = self.final_call.clone();
		Box::pin(async move {
			let already_seen = seen.load(Ordering::Acquire);
			if already_seen {
				// Any later call (the job id stays in the history). The job board is polled
				// only between inference calls (the poll sites in loop.rs), never during
				// one, so this call is answered with a turn-ending reply:
				// the loop then idles in `await_settlement`, and the late acceptance wakes it
				// to journal the handle before the test kills the chat.
				final_call
					.send_async(())
					.await
					.expect("final-call observer remains open");
			} else if let Some(job) = job {
				// The first call carrying the job id: report it, then answer with the
				// next scripted turn so the loop runs another iteration.
				seen.store(true, Ordering::Release);
				sender
					.send_async(job)
					.await
					.expect("job observer remains open");
			}
			response.await
		})
	}
}

/// The first turn asks for one remote build. Its tool result is answered by the
/// next call, which `read_script` answers normally.
fn remote_build_script() -> FakeScript {
	let arguments = json!({ "recipe": RECIPE, "package": PACKAGE });
	let call = ToolCall {
		id:        ToolCallId::from("o8-remote-build"),
		name:      sf!("remote_build"),
		arguments: OpaqueJson::new(arguments.clone()),
	};
	FakeScript::chat(vec![
		Ok(ChatEvent::ToolCallStarted { index: 0, id: call.id.clone(), name: call.name.clone() }),
		Ok(ChatEvent::ToolArgumentsDelta {
			index: 0,
			bytes: Bytes::from(serde_json::to_vec(&arguments).expect("tool args encode")),
		}),
		Ok(ChatEvent::ToolCallReady { index: 0, call }),
		Ok(ChatEvent::Completed(Completion {
			reason:  FinishReason::ToolCalls,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		})),
	])
}

/// The gateway's tool registry. A tool-enabled chat declares its roster in
/// every turn-open frame, and a gateway that lacks any declared name refuses
/// the turn (`gateway_turn_open_failed`), so every name the chat may offer is
/// registered here as a worker declaration, `remote_build` included (p7's
/// list).
fn gateway_tools() -> ToolRegistry {
	let mut tools = ToolRegistry::new();
	for name in [
		"checkpoint",
		"rewind",
		"ask",
		"ast_edit",
		"ast_grep",
		"bash",
		"debug",
		"edit",
		"eval",
		"glob",
		"grep",
		"hub",
		"lsp",
		"task",
		"think",
		"todo",
		"web_search",
		"write",
		"read",
		"remote_build",
	] {
		tools
			.register_worker(
				ToolSpec {
					name:            sf!(name),
					rev:             Rev {
						family: if name == "edit" {
							sf!("hl")
						} else {
							omp_core::Str::default()
						},
						n:      1,
					},
					description:     sf!("O8 gateway executor declaration"),
					schema:          Bytes::from_static(br#"{"type":"object"}"#),
					constraint:      Constraint::None,
					effects:         Effects::empty(),
					confinement:     omp_tool::Confinement::Host,
					projection_code: [0; 32],
				},
				Presentation::Device,
				Claims {
					precedence: Precedence::DEFAULT,
					claimant:   sf!("test/worker"),
					replaces:   None,
				},
			)
			.expect("gateway tool registers");
	}
	tools
}

/// The turn that answers the `remote_build` result: one harmless `read`, which
/// needs no approval and makes the loop issue a further request.
fn read_script() -> FakeScript {
	let arguments = json!({ "path": "rust-toolchain.toml" });
	let call = ToolCall {
		id:        ToolCallId::from("o8-read"),
		name:      sf!("read"),
		arguments: OpaqueJson::new(arguments.clone()),
	};
	FakeScript::chat(vec![
		Ok(ChatEvent::ToolCallStarted { index: 0, id: call.id.clone(), name: call.name.clone() }),
		Ok(ChatEvent::ToolArgumentsDelta {
			index: 0,
			bytes: Bytes::from(serde_json::to_vec(&arguments).expect("tool args encode")),
		}),
		Ok(ChatEvent::ToolCallReady { index: 0, call }),
		Ok(ChatEvent::Completed(Completion {
			reason:  FinishReason::ToolCalls,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		})),
	])
}

/// The turn that answers the final call: a text-only reply that ends the turn,
/// so the loop idles in `await_settlement` and the acceptance can wake it to
/// journal.
fn finishing_script() -> FakeScript {
	FakeScript::chat(vec![
		Ok(ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text }),
		Ok(ChatEvent::TextDelta {
			index: 0,
			text:  sf!("Build submitted; waiting for it to settle."),
		}),
		Ok(ChatEvent::Completed(Completion {
			reason:  FinishReason::Stop,
			blocks:  1,
			usage:   Usage::default(),
			receipt: ExecutionReceipt::default().into(),
		})),
	])
}

/// Starts the scripted gateway: a real daemon whose one chat route is
/// `JobRoute`, every other route unavailable. Returns the handle and the job-id
/// channel.
async fn start_gateway(
	scratch: &Path,
	socket: &Path,
) -> (DaemonHandle, flume::Receiver<String>, flume::Receiver<()>, String) {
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
	// One script per call: call 1 starts the build, call 2 carries the job id and
	// makes a further request, call 3 is the final call that signals `final_call`.
	// The finishing reply answers call 3 so the turn ends after the signal.
	fake.extend([remote_build_script(), read_script(), finishing_script()]);
	let (job_tx, jobs) = flume::bounded(4);
	let (final_tx, final_call) = flume::bounded(1);
	let route_service = RouteProviderService::new(JobRoute {
		fake,
		job: job_tx,
		seen: Arc::new(AtomicBool::new(false)),
		final_call: final_tx,
	});
	let mut builder = Registry::builder(Arc::clone(&catalog));
	for candidate in catalog.routes() {
		builder = if candidate.id == route_id {
			builder
				.register_route(candidate.id.clone(), route_service.clone())
				.expect("job route registers")
		} else {
			builder
				.register_unavailable(RouteUnavailable::new(
					candidate.id.clone(),
					ReasonId(sf!("o8-scripted-route-only")),
					None,
				))
				.expect("unavailable route registers")
		};
	}
	let sessions = ConversationSessionPlanner::open(scratch.join("gateway-sessions.db"), catalog)
		.expect("conversation store opens");
	let (responses, _incoming) = flume::bounded(8);
	let handle = time::timeout(
		READY_TIMEOUT,
		DaemonHandle::start_for_test(
			DaemonConfig::local(LocalEndpoint::from(socket.to_path_buf()))
				.with_data_dir(scratch.join("gateway-state")),
			builder.build().expect("inference registry"),
			sessions,
			Arc::new(gateway_tools()),
			responses,
		),
	)
	.await
	.expect("gateway startup timed out")
	.expect("scripted gateway starts");
	(handle, jobs, final_call, model_key)
}

/// A PTY the chat renders into, with its master drained continuously. An unread
/// PTY fills, the renderer blocks in `write()`, and the single-threaded host
/// stops answering debug queries. Both ends are close-on-exec: the chat reopens
/// the slave by path through `OMP_TTY`, so it needs neither descriptor.
struct Terminal {
	_master: fd::OwnedFd,
	_slave:  fd::OwnedFd,
	device:  PathBuf,
	stop:    Arc<AtomicBool>,
	drainer: Option<thread::JoinHandle<std::result::Result<(), Errno>>>,
}

fn open_terminal() -> Terminal {
	let window = Winsize { ws_row: 40, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
	let pty = openpty(Some(&window), None).expect("open chat PTY");
	for descriptor in [&pty.master, &pty.slave] {
		fcntl(descriptor, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
			.expect("close-on-exec chat PTY descriptor");
	}
	let device = ttyname(&pty.slave).expect("PTY slave path");
	fcntl(&pty.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).expect("nonblocking PTY master");
	let reader = pty.master.try_clone().expect("clone PTY master");
	let stop = Arc::new(AtomicBool::new(false));
	let stopped = stop.clone();
	let drainer = thread::Builder::new()
		.name("o8-pty-drain".into())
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
	Terminal { _master: pty.master, _slave: pty.slave, device, stop, drainer: Some(drainer) }
}

impl Drop for Terminal {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Release);
		if let Some(drainer) = self.drainer.take() {
			let _ = drainer.join();
		}
	}
}

/// One request/response on the chat's debug socket (p6/p7 shape).
fn debug_request(path: &Path, request: &Value) -> std::result::Result<Value, String> {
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

/// The chat's current screen as text, from the debug `text` op (p7's read), or
/// the debug error that stopped the read.
fn screen_text(debug: &Path) -> std::result::Result<String, String> {
	let reply = debug_request(debug, &json!({ "op": "text" }))?;
	Ok(reply
		.get("lines")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(Value::as_str)
		.collect::<Vec<_>>()
		.join("\n"))
}

/// Waits for the chat shell to be ready, then types the prompt through the
/// debug `keys` op. Passing the prompt on argv would also work, but p7 types
/// it, and the typed form is the path the approval flow is written against.
async fn start_turn(debug: &Path) -> Result<()> {
	let deadline = Instant::now() + READY_TIMEOUT;
	loop {
		if let Ok(text) = screen_text(debug)
			&& text.contains("Welcome back!")
			&& text.contains("Ask anything")
		{
			debug_request(debug, &json!({ "op": "keys", "keys": "'run one remote build' enter" }))
				.map_err(|problem| error(format!("typing the prompt: {problem}")))?;
			return Ok(());
		}
		if Instant::now() >= deadline {
			let screen = screen_text(debug).unwrap_or_else(|problem| problem);
			return Err(error(format!("the chat shell never became ready; screen:\n{screen}")));
		}
		time::sleep(POLL_PACE).await;
	}
}

/// Waits until the chat's frame shows the remote-build approval, then answers
/// it with the allow-once key over the debug socket.
async fn approve_remote_build(debug: &Path) -> Result<()> {
	let deadline = Instant::now() + READY_TIMEOUT;
	loop {
		let text = screen_text(debug).unwrap_or_default();
		if text.contains(APPROVAL_TITLE) {
			debug_request(debug, &json!({ "op": "keys", "keys": APPROVE_KEY }))
				.map_err(|problem| error(format!("approving the remote build: {problem}")))?;
			return Ok(());
		}
		if Instant::now() >= deadline {
			return Err(error(format!("no approval prompt appeared:\n{text}")));
		}
		time::sleep(POLL_PACE).await;
	}
}

/// Launches the real chat: tool roster enabled (no `--no-tools`), the debug
/// socket set so the approval prompt can be read and answered, and the scratch
/// config.
fn spawn_chat(
	binary: &Path,
	project: &Path,
	home: &Path,
	gateway: &Path,
	model: &str,
	sessions: &Path,
	session: &Path,
	debug: &Path,
	key: &str,
	terminal: &Terminal,
) -> OwnedProcess {
	let mut command = tokio::process::Command::new(binary);
	command
		.arg("chat")
		.arg("--no-ext")
		.arg("--model")
		.arg(model)
		.arg("--project")
		.arg(project)
		.arg("--gateway")
		.arg(gateway)
		.arg("--session-dir")
		.arg(sessions)
		.arg("--envd-idle-timeout")
		.arg("2")
		.arg("--session")
		.arg(session)
		.current_dir(project)
		.env("TERM", "xterm-256color")
		.env("NO_COLOR", "1")
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("OMP_TTY", &terminal.device)
		.env("OMP_TUI_DEBUG", debug)
		.env("OMP_O8_REAPI_KEY", key);
	OwnedProcess::spawn(command).expect("spawn real OMP chat")
}

fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
	let mut out = Vec::new();
	for entry in
		fs::read_dir(dir).map_err(|source| error(format!("reading {}: {source}", dir.display())))?
	{
		let path = entry
			.map_err(|source| error(format!("reading an entry: {source}")))?
			.path();
		// `symlink_metadata`, so a link is judged as itself and never followed out of
		// the scratch tree. Sockets, fifos and devices are not readable files.
		let kind = fs::symlink_metadata(&path)
			.map_err(|source| error(format!("inspecting {}: {source}", path.display())))?
			.file_type();
		if kind.is_dir() {
			out.extend(walk(&path)?);
		} else if kind.is_file() {
			out.push(path);
		}
	}
	Ok(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: spends BuildBuddy runner time; run with `LIVE_DELEGATED_TESTS=1 \
            BUILDBUDDY_API_KEY=... cargo test -p omp-e2e --test p9_kill_resume_live -- --ignored`"]
async fn kill_and_resume_settles_the_same_job_through_omp_jobs_attach() -> Result<()> {
	if std::env::var("LIVE_DELEGATED_TESTS").as_deref() != Ok("1") {
		return Err(error("set LIVE_DELEGATED_TESTS=1: this test spends BuildBuddy runner time"));
	}
	// The same BuildBuddy key the other live proofs read. It reaches the children
	// under `OMP_O8_REAPI_KEY`, the name the scratch config's credential names.
	let key = std::env::var("BUILDBUDDY_API_KEY")
		.ok()
		.filter(|key| !key.is_empty())
		.ok_or_else(|| error("BUILDBUDDY_API_KEY is not set"))?;
	install_omp_binary_env()
		.map_err(|source| error(format!("install real OMP binary: {source}")))?;
	let binary =
		omp_binary().map_err(|source| error(format!("locate real OMP binary: {source}")))?;

	let temporary =
		tempfile::tempdir().map_err(|source| error(format!("scratch directory: {source}")))?;
	let root: PathBuf = temporary.path().to_path_buf();
	let project = root.as_path().join("project");
	let home = root.as_path().join("home");
	let sessions = root.as_path().join("sessions");
	for dir in [&project, &home.join(CONFIG_DIR_NAME), &sessions] {
		fs::create_dir_all(dir)
			.map_err(|source| error(format!("creating {}: {source}", dir.display())))?;
	}
	// `OMP_O8_LOCAL=1`: no-spend pass against an in-process REAPI server. It sets
	// the endpoint the scratch config reads; the live run leaves it unset.
	let mut accepted: Option<flume::Receiver<()>> = None;
	let mut finish_job: Option<Arc<AtomicBool>> = None;
	// `OMP_O8_LOCAL=1` is the no-spend pass: it points the scratch config at an
	// in-process REAPI server. The live run uses BuildBuddy.
	let endpoint = if std::env::var("OMP_O8_LOCAL").is_ok() {
		let (endpoint, seen, finished) = start_fake_reapi().await;
		accepted = Some(seen);
		finish_job = Some(finished);
		endpoint
	} else {
		ENDPOINT.to_owned()
	};
	fs::write(home.join(CONFIG_DIR_NAME).join("config.cfg"), scratch_config(&endpoint))
		.map_err(|source| error(format!("writing the scratch config: {source}")))?;
	// The shipped lookup extension, so `compose_lookup` finds one delegate
	// candidate.
	install_buildbuddy_extension(&home)?;
	write_project(&project)?;
	trust_workspace(&project, &home);
	let session = sessions.join("o8.oms");
	let gateway_socket = root.as_path().join("gateway.sock");
	let debug_socket = root.as_path().join("debug.sock");

	let (_gateway, jobs, final_call, model) = start_gateway(root.as_path(), &gateway_socket).await;
	let terminal = open_terminal();
	let mut first = spawn_chat(
		&binary,
		&project,
		&home,
		&gateway_socket,
		&model,
		&sessions,
		&session,
		&debug_socket,
		&key,
		&terminal,
	);

	// Answer the approval prompt (allow once), then wait for the gateway to report
	// the journaled job id on the call that carries the remote_build result.
	start_turn(&debug_socket).await?;
	approve_remote_build(&debug_socket).await?;
	let job = time::timeout(JOB_LIMIT, jobs.recv_async())
		.await
		.map_err(|_| error("the chat never returned a remote_build job id"))?
		.map_err(|_| error("the job observer closed"))?;
	// The job is journaled when the tool result returns, but the backend's
	// acceptance is written by a task that runs after it, so a kill on the job id
	// alone can land before acceptance (attach would then need the vendor lookup).
	// Locally the fake REAPI reports when it answered `execute`; against a live
	// endpoint there is no such signal, so a bounded settle stands in for it.
	// The held call proves the loop went round once more after the job id, which is
	// where the job board is polled and the accepted handle journaled.
	time::timeout(JOB_LIMIT, final_call.recv_async())
		.await
		.map_err(|_| error("the loop never issued the request after the job id"))?
		.map_err(|_| error("the final-call observer closed"))?;
	// Both paths gate on the journal, not on the fake's `execute` call: `execute`
	// fires when the request is received, before the handle is journaled, so gating
	// on it lets the kill land on a `requested` job.
	match accepted.as_ref() {
		Some(seen) => {
			time::timeout(JOB_LIMIT, seen.recv_async())
				.await
				.map_err(|_| error("the fake REAPI never received the job"))?
				.map_err(|_| error("the request observer closed"))?;
			wait_for_accepted_handle(&session).await?;
		},
		None => wait_for_accepted_handle(&session).await?,
	}
	let group = first
		.process_group()
		.ok_or_else(|| error("the chat has no process group to kill"))?;
	let operation = fs::read(&session)
		.ok()
		.and_then(|bytes| accepted_operation(&bytes))
		.unwrap_or_else(|| "unrecorded".to_owned());
	println!(
		"LIVE journaled job {job} (backend operation {operation}); SIGKILL process group {group}"
	);
	killpg(Pid::from_raw(group), Signal::SIGKILL)
		.map_err(|source| error(format!("SIGKILL the chat's process group: {source}")))?;
	first
		.wait(Duration::from_secs(10))
		.await
		.map_err(|source| error(format!("the killed chat did not exit: {source}")))?;

	// The chat is dead; let the (fake) backend finish the job it was running, so
	// the attach that follows is what observes it settle.
	if let Some(finished) = finish_job.as_ref() {
		finished.store(true, Ordering::Release);
	}
	// Resume through the production attach path. omp jobs attach re-resolves the
	// credential and calls ResumeConnection::open; if the backend had not accepted
	// the job before the kill it takes recover_unaccepted (jobs_cmd.rs:162).
	let attach = tokio::process::Command::new(&binary)
		.arg("jobs")
		.arg("--journal")
		.arg(&session)
		.arg("attach")
		.arg(&job)
		.current_dir(&project)
		.env("HOME", &home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("OMP_O8_REAPI_KEY", &key)
		.output()
		.await
		.map_err(|source| error(format!("running omp jobs attach: {source}")))?;
	let attach_out = format!(
		"{}{}",
		String::from_utf8_lossy(&attach.stdout),
		String::from_utf8_lossy(&attach.stderr)
	);
	println!("LIVE omp jobs attach exit {:?}", attach.status.code());
	if !attach.status.success() {
		return Err(error(format!("omp jobs attach did not settle the job: {attach_out}")));
	}
	assert!(attach_out.contains(&job), "the attach output must name the same job id {job}");

	// The key must not leak into anything the run wrote.
	let needle = key.as_bytes();
	let mut scanned = 0_usize;
	for path in walk(root.as_path())? {
		// Bytes, not text: the .oms journal and the sqlite stores are not UTF-8.
		let bytes = fs::read(&path).map_err(|source| {
			error(format!("reading {} for the key scan: {source}", path.display()))
		})?;
		assert!(
			!bytes.windows(needle.len()).any(|window| window == needle),
			"the key appeared in {}",
			path.display()
		);
		scanned += 1;
	}
	assert!(scanned > 0, "the key scan found no files to check");
	println!("LIVE O8 kill-and-resume settled job {job}");
	Ok(())
}
