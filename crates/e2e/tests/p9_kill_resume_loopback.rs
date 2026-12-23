#![cfg(unix)]
//! ADR 0040 Gap 2 and ADR 0085 O8, without spend: kill-and-resume through
//! `omp jobs attach` against a loopback REAPI server that counts `Execute`.
//!
//! `p9_kill_resume_live` showed a real killed `omp chat` resuming through
//! `omp jobs attach`, but it does not count backend starts and it kills only
//! after the backend's acceptance is journaled. These proofs run the same real
//! chat against the same scripted gateway (no live model), with an in-process
//! REAPI server that counts every `Execute` and delivers its first operation,
//! the acceptance, only once a gate is open:
//!
//! - (A) The gate is open. The chat is killed with `SIGKILL` after the journal holds the
//!   accepted handle (ADR 0040 window 5). `omp jobs attach` exits 0, and the
//!   server saw exactly one `Execute` across the kill and the attach.
//! - (B) The gate stays shut, so `Execute` reached the backend and its outcome
//!   never came back (ADR 0040 window 4). The chat is killed with the
//!   submission marker and the recovery key journaled and no handle.
//! - (C) The gate opens only while one inference call is held in flight. The
//!   backend delivers the acceptance, but the loop polls the job board only
//!   between inference calls, so the journal never records it (ADR 0085 O8,
//!   finding 2). The chat is killed in that state.
//!
//! (B) and (C) leave the same journal, so `omp jobs attach` does the same in
//! both and one helper asserts it. They differ only in what the backend holds:
//! nothing it answered in (B), an accepted running operation in (C).
//!
//! What attach does there: its first run settles the orphaned job
//! `submission-unknown` (the one journal entry it adds), finds no handle, and
//! takes `recover_unaccepted`. No recovery operation is configured here, so the
//! backend has no lookup and attach exits 1 with the typed refusal
//! `RecoverError::Unavailable`. It never calls `Execute` and never watches an
//! operation. A second attach refuses the same way and leaves the journal byte
//! for byte as the first left it.
//!
//! Recovery by lookup is not exercised here. It needs the operator's delegate
//! extension, a stored credential grant, and a vendor HTTPS endpoint the
//! production placement client trusts; a real `omp jobs attach` process has no
//! seam to trust a loopback certificate. That path is covered in process only,
//! by `p9_recovery_lookup`.
//!
//! Nothing here leaves the machine: the chat's config is a scratch file under
//! `OMP_CONFIG_DIR`, and the only destination is `grpc://127.0.0.1:<port>`.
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
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	task::{Context, Poll},
	thread,
	time::{Duration, Instant},
};

use bytes::Bytes;
use flume::{Receiver, Sender};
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
use omp_core::{dirs::CONFIG_DIR_NAME, sf};
use omp_e2e::{
	Result, error,
	support::{OwnedProcess, install_omp_binary_env, omp_binary},
};
use omp_exec_reapi::proto::{
	build::bazel::remote::execution::v2 as wire,
	google::{bytestream, longrunning},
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
use parking_lot::Mutex;
use prost::Message as _;
use prost_types::Any;
use serde_json::{Value, json};
use tokio::time;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};
use tower::Service;

/// A digest-pinned image reference the settings accept. Nothing pulls it.
const IMAGE: &str = "image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const RECIPE: &str = "check-pkg";
const PACKAGE: &str = "omp-driver";
/// The scratch project's `justfile`. The loopback never runs it; it is part of
/// the uploaded tree, as in `p9_kill_resume_live`.
const REMOTE_JUSTFILE: &str = "check-pkg pkg:\n    echo loopback-remote-ok {{ pkg }}\n";
/// The environment variable the scratch config's credential source names.
const KEY_VAR: &str = "OMP_P9_LOOPBACK_REAPI_KEY";
/// Not a secret: the loopback ignores it.
const KEY: &str = "p9-loopback-reapi-key";
/// The operation name the loopback reports for the one execution it accepts.
const OPERATION: &str = "operations/p9-loopback";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the chat may take to journal the job and issue its later calls.
const JOB_LIMIT: Duration = Duration::from_secs(120);
/// How long the journal may take to record an accepted execution, and the
/// loopback to deliver one.
const ACCEPT_LIMIT: Duration = Duration::from_secs(60);
/// How long one `omp jobs attach` may run before it is killed as a tree.
const ATTACH_LIMIT: Duration = Duration::from_secs(60);
/// How long (C) watches the journal after the acceptance was delivered. An
/// idle loop journals an acceptance within tens of milliseconds, so three
/// seconds of silence means the held call is what keeps it out.
const OBSERVATION: Duration = Duration::from_secs(3);
const POLL_PACE: Duration = Duration::from_millis(200);
const GATE_PACE: Duration = Duration::from_millis(20);
/// The approval overlay's title, and its allow-once key (`approval_frame`,
/// crates/chat/src/host.rs: `y` approves; `route_approval_key` lowercases it).
const APPROVAL_TITLE: &str = "Allow a remote build on";
const APPROVE_KEY: &str = "y";

/// Journal property keys, as the `.oms` JSON ops spell them. Keys are matched
/// with their quotes, so text that merely mentions a name does not count.
const HANDLE_KEY: &[u8] = b"\"custom:reattach_handle\"";
const MARKER_KEY: &[u8] = b"\"custom:submission_started\"";
const RECOVERY_KEY: &[u8] = b"\"custom:recovery_key\"";
const ACCEPTED_STATE: &[u8] = b"\"custom:execution_state\",\"accepted\"";
const SUBMISSION_UNKNOWN_STATE: &[u8] = b"\"custom:execution_state\",\"submission-unknown\"";

// ---- The loopback REAPI server
// -----------------------------------------------

/// An in-process REAPI server on a loopback port, with what it saw.
///
/// `execute` counts the call, then withholds its answer until the gate is
/// open; once open it answers one `done=false` operation, which is the
/// acceptance. `wait_execution` records the operation it was asked for and
/// holds until the test finishes the job, then answers `done=true`, exit 0.
#[derive(Clone)]
struct Loopback {
	/// How many `Execute` calls arrived.
	executions: Arc<AtomicUsize>,
	/// While false, `Execute` is withheld.
	gate:       Arc<AtomicBool>,
	/// How many first operations were delivered.
	delivered:  Arc<AtomicUsize>,
	/// The operation each `WaitExecution` named, in order.
	waits:      Arc<Mutex<Vec<String>>>,
	/// While false, an accepted job is still running and `WaitExecution` holds.
	finished:   Arc<AtomicBool>,
}

impl Loopback {
	fn new(deliver: bool) -> Self {
		Self {
			executions: Arc::new(AtomicUsize::new(0)),
			gate:       Arc::new(AtomicBool::new(deliver)),
			delivered:  Arc::new(AtomicUsize::new(0)),
			waits:      Arc::new(Mutex::new(Vec::new())),
			finished:   Arc::new(AtomicBool::new(false)),
		}
	}

	fn executions(&self) -> usize {
		self.executions.load(Ordering::SeqCst)
	}

	fn delivered(&self) -> usize {
		self.delivered.load(Ordering::SeqCst)
	}

	fn waits(&self) -> Vec<String> {
		self.waits.lock().clone()
	}

	/// Lets the withheld `Execute` deliver its first operation.
	fn open_gate(&self) {
		self.gate.store(true, Ordering::Release);
	}

	/// Finishes the accepted job, so the next `WaitExecution` answers `done`.
	fn finish(&self) {
		self.finished.store(true, Ordering::Release);
	}
}

type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

fn operation(done: bool) -> longrunning::Operation {
	let response = wire::ExecuteResponse {
		result: Some(wire::ActionResult { exit_code: 0, ..Default::default() }),
		..Default::default()
	};
	longrunning::Operation {
		name: OPERATION.to_owned(),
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
impl wire::execution_server::Execution for Loopback {
	async fn execute(
		&self,
		_req: Request<wire::ExecuteRequest>,
	) -> std::result::Result<Response<ExecStream>, Status> {
		// Counted on arrival: the request reached the backend, whatever the caller
		// learns of it afterwards.
		self.executions.fetch_add(1, Ordering::SeqCst);
		while !self.gate.load(Ordering::Acquire) {
			time::sleep(GATE_PACE).await;
		}
		self.delivered.fetch_add(1, Ordering::SeqCst);
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(operation(false))]))))
	}

	async fn wait_execution(
		&self,
		req: Request<wire::WaitExecutionRequest>,
	) -> std::result::Result<Response<ExecStream>, Status> {
		self.waits.lock().push(req.into_inner().name);
		// A running job: hold the watch open until the test finishes it, so the
		// chat is killed mid-flight and attach is what sees the job settle.
		while !self.finished.load(Ordering::Acquire) {
			time::sleep(Duration::from_millis(50)).await;
		}
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(operation(true))]))))
	}
}

#[tonic::async_trait]
impl wire::capabilities_server::Capabilities for Loopback {
	async fn get_capabilities(
		&self,
		_req: Request<wire::GetCapabilitiesRequest>,
	) -> std::result::Result<Response<wire::ServerCapabilities>, Status> {
		Ok(Response::new(server_caps()))
	}
}

#[tonic::async_trait]
impl wire::content_addressable_storage_server::ContentAddressableStorage for Loopback {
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
impl bytestream::byte_stream_server::ByteStream for Loopback {
	async fn write(
		&self,
		mut req: Request<tonic::Streaming<bytestream::WriteRequest>>,
	) -> std::result::Result<Response<bytestream::WriteResponse>, Status> {
		while req.get_mut().message().await?.is_some() {}
		Ok(Response::new(bytestream::WriteResponse { committed_size: 0 }))
	}
}

#[tonic::async_trait]
impl longrunning::operations_server::Operations for Loopback {
	async fn cancel_operation(
		&self,
		_req: Request<longrunning::CancelOperationRequest>,
	) -> std::result::Result<Response<()>, Status> {
		Ok(Response::new(()))
	}
}

/// Boots the loopback on a random port and returns its `grpc://` endpoint. The
/// chat and attach dial it over plaintext, which the endpoint rules allow for
/// `127.0.0.1`.
async fn start_loopback(deliver: bool) -> (String, Loopback) {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
		.await
		.expect("bind loopback REAPI");
	let addr = listener.local_addr().expect("loopback REAPI address");
	let loopback = Loopback::new(deliver);
	tokio::spawn(
		Server::builder()
			.add_service(wire::execution_server::ExecutionServer::new(loopback.clone()))
			.add_service(wire::capabilities_server::CapabilitiesServer::new(loopback.clone()))
			.add_service(
				wire::content_addressable_storage_server::ContentAddressableStorageServer::new(
					loopback.clone(),
				),
			)
			.add_service(bytestream::byte_stream_server::ByteStreamServer::new(loopback.clone()))
			.add_service(longrunning::operations_server::OperationsServer::new(loopback.clone()))
			.serve_with_incoming(TcpListenerStream::new(listener)),
	);
	(format!("grpc://{addr}"), loopback)
}

// ---- The journal, read as bytes
// ----------------------------------------------

/// Whether `haystack` contains `needle` as a contiguous byte run.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
	haystack
		.windows(needle.len())
		.any(|window| window == needle)
}

/// Index of the first occurrence of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	haystack
		.windows(needle.len())
		.position(|window| window == needle)
}

/// The backend operation name the journal recorded for an accepted handle, or
/// `None` while the state is not `accepted`, the handle is absent, or its
/// operation is empty (`p9_kill_resume_live`'s check). The handle is a JSON
/// string inside a JSON op, so its quotes are backslash-escaped on disk.
fn accepted_operation(bytes: &[u8]) -> Option<String> {
	if !contains(bytes, ACCEPTED_STATE) {
		return None;
	}
	let at = find(bytes, HANDLE_KEY)?;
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

/// Whether the journal holds a submitted execution no backend is known to have
/// accepted: the submission marker and the recovery key, and no handle. That is
/// what `recoverable` requires of a job once its orphan is settled
/// (crates/agent/src/jobs.rs).
fn submitted_unaccepted(bytes: &[u8]) -> bool {
	contains(bytes, MARKER_KEY) && contains(bytes, RECOVERY_KEY) && !contains(bytes, HANDLE_KEY)
}

/// The words of `text` joined by single spaces, without the decoration a
/// rendered report adds: line wraps, gutter glyphs and bare punctuation. A
/// sentence the report wrapped can then be matched whole.
fn words(text: &str) -> String {
	text
		.split(|character: char| !character.is_ascii_graphic())
		.filter(|word| {
			word
				.chars()
				.any(|character| character.is_ascii_alphanumeric())
		})
		.collect::<Vec<_>>()
		.join(" ")
}

#[cfg(test)]
mod journal_checks {
	use super::{OPERATION, accepted_operation, submitted_unaccepted, words};

	const MARKER: &str = r#"["set",28,"custom:submission_started",true]"#;
	const KEY: &str = r#""custom:recovery_key","{\"schema\":\"V1\"}""#;

	/// The op that records an accepted handle for `OPERATION`, as a real run
	/// writes it.
	fn accepted() -> String {
		format!(
			r#"["set",28,"custom:execution_state","accepted"],["set",28,"custom:reattach_handle","{{\"operation\":\"{OPERATION}\",\"id\":\"x\"}}"]"#
		)
	}

	#[test]
	fn a_marker_and_a_key_without_a_handle_are_unaccepted() {
		assert!(submitted_unaccepted(format!("{KEY},{MARKER}").as_bytes()));
	}

	#[test]
	fn a_handle_is_never_unaccepted() {
		let journal = format!("{KEY},{MARKER},{}", accepted());
		assert!(!submitted_unaccepted(journal.as_bytes()));
		assert_eq!(accepted_operation(journal.as_bytes()).as_deref(), Some(OPERATION));
	}

	#[test]
	fn a_missing_marker_or_key_is_not_a_submission() {
		assert!(!submitted_unaccepted(KEY.as_bytes()));
		assert!(!submitted_unaccepted(MARKER.as_bytes()));
	}

	#[test]
	fn a_name_mentioned_in_text_is_not_a_property() {
		let journal = format!(r#"{KEY},{MARKER},"text":"no reattach_handle yet""#);
		assert!(submitted_unaccepted(journal.as_bytes()));
	}

	#[test]
	fn a_wrapped_report_reads_as_one_sentence() {
		let report = "  \u{d7} execution job J could not be recovered: backend cannot\n  \u{2502} \
		              look up an accepted execution\n";
		assert_eq!(
			words(report),
			"execution job J could not be recovered: backend cannot look up an accepted execution"
		);
	}
}

// ---- The project, the config and the gateway
// ---------------------------------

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
/// the planner reads and a one-recipe `justfile`. Input capture refuses a tree
/// that is not a repository, and an uncommitted one.
fn write_project(root: &Path) -> Result<()> {
	write_file(root, "rust-toolchain.toml", "[toolchain]\nchannel = \"nightly-2026-08-08\"\n")?;
	write_file(root, ".github/workflows/ci.yml", "steps:\n      tool: nextest@0.9.146\n")?;
	write_file(root, "crates/py/scripts/fetch-python.sh", "TAG=20260807\nVER=3.14.1\n")?;
	write_file(root, "justfile", REMOTE_JUSTFILE)?;
	run_git(root, &["init", "-q", "-b", "main"])?;
	run_git(root, &["add", "-A"])?;
	run_git(root, &[
		"-c",
		"user.name=p9",
		"-c",
		"user.email=p9@example.invalid",
		"commit",
		"-q",
		"-m",
		"baseline",
	])
}

/// The scratch config: one REAPI destination (the default `reapi` profile, so
/// no extension is involved) with agent runs enabled.
/// `sv_exec_recovery_operation` is left unset on purpose: with it empty `omp
/// jobs attach` composes no lookup, so an unaccepted job is refused without
/// contacting any vendor API.
fn scratch_config(endpoint: &str) -> String {
	let mut text = String::new();
	text.push_str("cl_startup_check_update 0\n");
	text.push_str("sv_exec_accepted true\n");
	text.push_str("sv_exec_agent_runs true\n");
	let _ = writeln!(text, "sv_exec_remote_credential \"env:{KEY_VAR}\"");
	text.push_str("sv_exec_remote_credential_header x-p9-loopback-key\n");
	let _ = writeln!(text, "sv_exec_remote_endpoint \"{endpoint}\"");
	let _ = writeln!(text, "sv_exec_remote_image \"{IMAGE}\"");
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

/// Wraps the fake provider. The first call carrying the job id reports the id
/// and is answered with the next scripted turn. The call after it signals
/// `final_call`; it is then answered, ending the turn so the loop idles, or,
/// when `hold` is set, never answered, so that inference call stays in flight
/// until the chat is killed.
#[derive(Clone)]
struct JobRoute {
	fake:       FakeProvider,
	job:        Sender<String>,
	/// Set once the call carrying the job id has been answered.
	seen:       Arc<AtomicBool>,
	/// Fires when the call after the job id arrives.
	final_call: Sender<()>,
	/// Whether that call is held in flight instead of answered.
	hold:       bool,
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
		let hold = self.hold;
		Box::pin(async move {
			if seen.load(Ordering::Acquire) {
				// A later call (the job id stays in the history).
				final_call
					.send_async(())
					.await
					.expect("final-call observer remains open");
				if hold {
					// Never answered: the loop sits in this one inference call, where it
					// does not poll the job board.
					std::future::pending::<()>().await;
				}
			} else if let Some(job) = job {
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

/// The first turn asks for one remote build.
fn remote_build_script() -> FakeScript {
	let arguments = json!({ "recipe": RECIPE, "package": PACKAGE });
	let call = ToolCall {
		id:        ToolCallId::from("p9-loopback-remote-build"),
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

/// The turn that answers the `remote_build` result: one harmless `read`, which
/// needs no approval and makes the loop issue a further request.
fn read_script() -> FakeScript {
	let arguments = json!({ "path": "rust-toolchain.toml" });
	let call = ToolCall {
		id:        ToolCallId::from("p9-loopback-read"),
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

/// The reply to the call after the job id: text only, which ends the turn, so
/// the loop idles in `await_settlement`, where an acceptance wakes it.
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
					description:     sf!("P9 loopback gateway executor declaration"),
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

/// Starts the scripted gateway: a real daemon whose one chat route is
/// `JobRoute`, every other route unavailable. Returns the handle, the job-id
/// channel, the final-call channel and the model key.
async fn start_gateway(
	scratch: &Path,
	socket: &Path,
	hold: bool,
) -> (DaemonHandle, Receiver<String>, Receiver<()>, String) {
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
	// makes a further request, call 3 signals `final_call` and is answered with
	// the finishing reply unless it is held.
	fake.extend([remote_build_script(), read_script(), finishing_script()]);
	let (job_tx, jobs) = flume::bounded(4);
	let (final_tx, final_call) = flume::bounded(1);
	let route_service = RouteProviderService::new(JobRoute {
		fake,
		job: job_tx,
		seen: Arc::new(AtomicBool::new(false)),
		final_call: final_tx,
		hold,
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
					ReasonId(sf!("p9-loopback-scripted-route-only")),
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

// ---- The chat's terminal and debug socket
// ------------------------------------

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
		.name("p9-loopback-pty-drain".into())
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
/// debug `keys` op, the path the approval flow is written against.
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

// ---- One run: a real chat, killed, then attached
// -----------------------------

/// Where one run's files live, all under one scratch directory.
struct Layout {
	binary:   PathBuf,
	project:  PathBuf,
	home:     PathBuf,
	sessions: PathBuf,
	session:  PathBuf,
	gateway:  PathBuf,
	debug:    PathBuf,
}

/// The scratch home both `omp` processes run under, so the real `~/.o2` is
/// never read or written, and the credential variable the scratch config
/// names.
fn scratch_env(command: &mut tokio::process::Command, home: &Path) {
	command
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("NO_COLOR", "1")
		.env(KEY_VAR, KEY);
}

/// Launches the real chat: tool roster enabled (no `--no-tools`), the debug
/// socket set so the approval prompt can be read and answered, and the scratch
/// config.
fn spawn_chat(layout: &Layout, model: &str, terminal: &Terminal) -> OwnedProcess {
	let mut command = tokio::process::Command::new(&layout.binary);
	command
		.arg("chat")
		.arg("--no-ext")
		.arg("--model")
		.arg(model)
		.arg("--project")
		.arg(&layout.project)
		.arg("--gateway")
		.arg(&layout.gateway)
		.arg("--session-dir")
		.arg(&layout.sessions)
		.arg("--envd-idle-timeout")
		.arg("2")
		.arg("--session")
		.arg(&layout.session)
		.current_dir(&layout.project)
		.env("TERM", "xterm-256color")
		.env("OMP_TTY", &terminal.device)
		.env("OMP_TUI_DEBUG", &layout.debug);
	scratch_env(&mut command, &layout.home);
	OwnedProcess::spawn(command).expect("spawn real OMP chat")
}

/// What one `omp jobs attach` did.
struct Attach {
	code:   Option<i32>,
	stdout: String,
	stderr: String,
}

impl Attach {
	/// Prints the exit code and both streams, so a run's log records exactly
	/// what attach did.
	fn record(&self, label: &str) {
		println!(
			"LOOPBACK {label}: omp jobs attach exit {:?}\n--- stdout\n{}\n--- stderr\n{}\n---",
			self.code, self.stdout, self.stderr
		);
	}
}

/// A real chat that journaled one `remote_build` job and issued the inference
/// call after it, with everything it depends on. Fields drop in order: the
/// chat's process group first, the scratch directory last.
struct Run {
	chat:        OwnedProcess,
	job:         String,
	loopback:    Loopback,
	layout:      Layout,
	_jobs:       Receiver<String>,
	_final_call: Receiver<()>,
	_terminal:   Terminal,
	_gateway:    DaemonHandle,
	_temporary:  tempfile::TempDir,
}

impl Run {
	/// The session journal's current bytes.
	fn journal(&self) -> Result<Vec<u8>> {
		fs::read(&self.layout.session)
			.map_err(|source| error(format!("reading the session journal: {source}")))
	}

	/// Whether the loopback received the job's `Execute` and the journal holds
	/// the job as submitted with no accepted handle.
	fn execute_outstanding(&self) -> bool {
		self.loopback.executions() >= 1
			&& self
				.journal()
				.is_ok_and(|bytes| submitted_unaccepted(&bytes))
	}

	/// SIGKILLs the chat's process group and waits for the chat to exit, as a
	/// crash does: nothing gets to journal or detach.
	async fn kill(&mut self) -> Result<()> {
		let group = self
			.chat
			.process_group()
			.ok_or_else(|| error("the chat has no process group to kill"))?;
		println!("LOOPBACK journaled job {}; SIGKILL process group {group}", self.job);
		killpg(Pid::from_raw(group), Signal::SIGKILL)
			.map_err(|source| error(format!("SIGKILL the chat's process group: {source}")))?;
		self
			.chat
			.wait(Duration::from_secs(10))
			.await
			.map_err(|source| error(format!("the killed chat did not exit: {source}")))?;
		Ok(())
	}

	/// Runs `omp jobs --journal <oms> attach <job>` to completion: the
	/// production resume path, in the project directory and under the same
	/// scratch home as the chat. Killed as a tree at `ATTACH_LIMIT`.
	async fn attach(&self) -> Result<Attach> {
		let mut command = tokio::process::Command::new(&self.layout.binary);
		command
			.arg("jobs")
			.arg("--journal")
			.arg(&self.layout.session)
			.arg("attach")
			.arg(&self.job)
			.current_dir(&self.layout.project);
		scratch_env(&mut command, &self.layout.home);
		let output = OwnedProcess::output(command, ATTACH_LIMIT)
			.await
			.map_err(|source| error(format!("running omp jobs attach: {source}")))?;
		Ok(Attach {
			code:   output.status.code(),
			stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
			stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
		})
	}
}

/// Waits until `ready` holds, polling at `POLL_PACE`. Fails naming `what` at
/// `limit`, never hangs.
async fn until(what: &str, limit: Duration, mut ready: impl FnMut() -> bool) -> Result<()> {
	let deadline = Instant::now() + limit;
	loop {
		if ready() {
			return Ok(());
		}
		if Instant::now() >= deadline {
			return Err(error(format!("timed out waiting for {what}")));
		}
		time::sleep(POLL_PACE).await;
	}
}

/// Starts the loopback (delivering acceptance at once when `deliver`), the
/// scripted gateway (holding the call after the job id when `hold`) and a real
/// chat; answers the approval prompt with allow-once; and returns once the
/// gateway has reported the journaled job id and received the call after it.
/// At that point the loop is either idle (the call was answered and the turn
/// ended) or inside that one held inference call.
async fn launch(deliver: bool, hold: bool) -> Result<Run> {
	install_omp_binary_env()
		.map_err(|source| error(format!("install real OMP binary: {source}")))?;
	let binary =
		omp_binary().map_err(|source| error(format!("locate real OMP binary: {source}")))?;
	let temporary =
		tempfile::tempdir().map_err(|source| error(format!("scratch directory: {source}")))?;
	let root = temporary.path().to_path_buf();
	let sessions = root.join("sessions");
	let layout = Layout {
		binary,
		project: root.join("project"),
		home: root.join("home"),
		session: sessions.join("loopback.oms"),
		sessions,
		gateway: root.join("gateway.sock"),
		debug: root.join("debug.sock"),
	};
	for dir in [&layout.project, &layout.home.join(CONFIG_DIR_NAME), &layout.sessions] {
		fs::create_dir_all(dir)
			.map_err(|source| error(format!("creating {}: {source}", dir.display())))?;
	}
	let (endpoint, loopback) = start_loopback(deliver).await;
	fs::write(layout.home.join(CONFIG_DIR_NAME).join("config.cfg"), scratch_config(&endpoint))
		.map_err(|source| error(format!("writing the scratch config: {source}")))?;
	write_project(&layout.project)?;
	trust_workspace(&layout.project, &layout.home);

	let (gateway, jobs, final_call, model) = start_gateway(&root, &layout.gateway, hold).await;
	let terminal = open_terminal();
	let chat = spawn_chat(&layout, &model, &terminal);

	// Answer the approval prompt (allow once), then wait for the gateway to report
	// the journaled job id on the call that carries the remote_build result, and
	// for the call after it.
	start_turn(&layout.debug).await?;
	approve_remote_build(&layout.debug).await?;
	let job = time::timeout(JOB_LIMIT, jobs.recv_async())
		.await
		.map_err(|_| error("the chat never returned a remote_build job id"))?
		.map_err(|_| error("the job observer closed"))?;
	time::timeout(JOB_LIMIT, final_call.recv_async())
		.await
		.map_err(|_| error("the loop never issued the request after the job id"))?
		.map_err(|_| error("the final-call observer closed"))?;
	Ok(Run {
		chat,
		job,
		loopback,
		layout,
		_jobs: jobs,
		_final_call: final_call,
		_terminal: terminal,
		_gateway: gateway,
		_temporary: temporary,
	})
}

/// The sentence `omp jobs attach` ends with when the backend has no lookup:
/// `recover_unaccepted`'s report (`crates/app/src/jobs_cmd.rs`) around
/// `RecoverError::Unavailable` (`crates/exec/src/recovery.rs`).
fn refusal(job: &str) -> String {
	format!(
		"execution job {job} could not be recovered: backend cannot look up an accepted execution; \
		 the job is unchanged and can be attached again, and nothing was started"
	)
}

/// Asserts `attach` exited 1 with the typed recovery refusal and began no
/// watch.
fn assert_refused(attach: &Attach, refusal: &str) {
	assert_eq!(attach.code, Some(1), "a refused attach exits 1; stderr:\n{}", attach.stderr);
	assert!(
		words(&attach.stderr).contains(refusal),
		"attach did not end with the typed recovery refusal; stderr:\n{}",
		attach.stderr
	);
	assert!(
		!attach.stdout.contains("watching execution job"),
		"a refused attach began a watch; stdout:\n{}",
		attach.stdout
	);
}

/// Kills `run`'s chat, whose journal must hold the submitted job with no
/// accepted handle (`unjournaled` says what it means if it does not), then
/// attaches twice.
///
/// The first attach settles the orphaned job `submission-unknown`, which is
/// the one journal entry it adds, and refuses. The second refuses the same way
/// and leaves the journal byte for byte. Across the kill and both attaches the
/// loopback saw one `Execute`, and no attach watched an operation.
async fn refused_without_resubmission(mut run: Run, label: &str, unjournaled: &str) -> Result<()> {
	assert_eq!(run.loopback.executions(), 1, "the chat started the backend other than once");
	run.kill().await?;
	let killed = run.journal()?;
	assert!(submitted_unaccepted(&killed), "{unjournaled}");
	let watched = run.loopback.waits();
	let refusal = refusal(&run.job);

	let first = run.attach().await?;
	first.record(&format!("{label}, first attach"));
	assert_refused(&first, &refusal);
	assert_eq!(run.loopback.executions(), 1, "omp jobs attach resubmitted the execution");
	let settled = run.journal()?;
	assert!(!contains(&settled, HANDLE_KEY), "a refused attach journaled a handle");
	assert!(
		contains(&settled, MARKER_KEY) && contains(&settled, RECOVERY_KEY),
		"the submission marker or the recovery key left the journal"
	);
	assert!(
		contains(&settled, SUBMISSION_UNKNOWN_STATE),
		"attach did not settle the orphaned job submission-unknown"
	);

	let second = run.attach().await?;
	second.record(&format!("{label}, second attach"));
	assert_refused(&second, &refusal);
	let after = run.journal()?;
	assert!(
		after == settled,
		"a refused attach changed the journal ({} bytes before, {} after)",
		settled.len(),
		after.len()
	);
	assert_eq!(run.loopback.executions(), 1, "omp jobs attach resubmitted the execution");
	assert_eq!(run.loopback.waits(), watched, "a refused attach watched an operation");
	Ok(())
}

// ---- The proofs
// --------------------------------------------------------------

/// (A) Backend start count. The chat is killed after the acceptance is
/// journaled; `omp jobs attach` exits 0 having watched the journaled operation,
/// and the loopback saw exactly one `Execute` across the kill and the attach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_after_acceptance_resumes_with_exactly_one_execute() -> Result<()> {
	let mut run = launch(true, false).await?;
	// Gate on the journal, not on the loopback: `Execute` is answered before the
	// handle is journaled, and a kill in between is case (C), not this one.
	until("the journal to record an accepted handle", ACCEPT_LIMIT, || {
		run.journal()
			.is_ok_and(|bytes| accepted_operation(&bytes).is_some())
	})
	.await?;
	assert_eq!(run.loopback.executions(), 1, "the chat started the backend other than once");
	run.kill().await?;
	let killed = run.journal()?;
	assert_eq!(
		accepted_operation(&killed).as_deref(),
		Some(OPERATION),
		"the journal names another operation than the loopback accepted"
	);
	let watched = run.loopback.waits().len();

	// The chat is dead; let the backend finish the job it was running, so the
	// attach that follows is what observes it settle.
	run.loopback.finish();
	let attach = run.attach().await?;
	attach.record("(A) after acceptance");
	assert_eq!(attach.code, Some(0), "attach did not settle the job; stderr:\n{}", attach.stderr);
	assert!(
		attach
			.stdout
			.contains(&format!("execution job {}: completed", run.job)),
		"attach did not report the same job completed; stdout:\n{}",
		attach.stdout
	);
	assert_eq!(run.loopback.executions(), 1, "omp jobs attach started the backend a second time");
	let waits = run.loopback.waits();
	assert!(waits.len() > watched, "attach did not watch the accepted operation");
	assert!(
		waits.iter().all(|name| name == OPERATION),
		"a watch named another operation than the accepted one: {waits:?}"
	);
	Ok(())
}

/// (B) Kill before acceptance (ADR 0040 window 4). The loopback withholds its
/// first operation, so the journal holds the submission marker and the recovery
/// key and never a handle. `omp jobs attach` refuses with the typed recovery
/// refusal, the loopback saw exactly one `Execute`, and a refused attach leaves
/// the journal unchanged. Recovery by lookup is covered in process by
/// `p9_recovery_lookup`, not here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_before_acceptance_is_refused_without_a_second_execute() -> Result<()> {
	let run = launch(false, false).await?;
	until("the loopback to receive Execute for the journaled job", JOB_LIMIT, || {
		run.execute_outstanding()
	})
	.await?;
	refused_without_resubmission(
		run,
		"(B) before acceptance",
		"the journal holds a handle although the loopback withheld its first operation",
	)
	.await
}

/// (C) Kill while one inference call is held in flight (ADR 0085 O8, finding
/// 2). The loopback delivers the acceptance only once that call is in flight;
/// the loop polls the job board only between inference calls, so the journal
/// still holds no handle `OBSERVATION` later, when the chat is killed. Attach
/// then does exactly what it does in (B): the journal is the same, although
/// here the backend holds an accepted, running operation the journal cannot
/// name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_during_a_held_inference_call_is_refused_without_a_second_execute() -> Result<()> {
	let run = launch(false, true).await?;
	until("the loopback to receive Execute for the journaled job", JOB_LIMIT, || {
		run.execute_outstanding()
	})
	.await?;
	// `launch` returned with the call after the job id in flight and held. Only
	// now does the backend accept.
	run.loopback.open_gate();
	until("the loopback to deliver the acceptance", ACCEPT_LIMIT, || run.loopback.delivered() >= 1)
		.await?;
	time::sleep(OBSERVATION).await;
	refused_without_resubmission(
		run,
		"(C) held inference call",
		"the journal recorded the acceptance while an inference call was in flight: the loop now \
		 journals mid-call, so this kill is case (A) and ADR 0085 O8 finding 2 no longer holds",
	)
	.await
}
