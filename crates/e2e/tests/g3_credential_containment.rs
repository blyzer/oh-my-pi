//! ADR 0085 G3-S1 and G3-S2 containment proofs: evidence rows N1, N2 and N3.
//!
//! A canary credential is set in the process environment under a name only one
//! test uses, and resolved through an `env:NAME` source (the weaker source, ADR
//! 0085 D6.5). The request is planned by the production `prepare` over a real
//! environment harness, then sent down both paths:
//!
//! - path A, a REAPI backend against an in-process fake server that records
//!   every byte the client uploads. The gRPC metadata carries the key by design
//!   (D4), so it is not a recorded sink;
//! - path B, a delegated backend whose device frame is read from an in-process
//!   channel, so the arguments the extension receives are observed as sent.
//!
//! Scope of N3: the first test observes the REAPI uploads, the delegate frame,
//! the request as formatted, and the reattach handle as serialized. The
//! approval record and the feedback a model receives in a turn need the session
//! rig and are not observed there.
//!
//! The attach tests cover N1 and N3 on the `omp jobs attach` path. They run the
//! producer through a real `JobBoard` against the same fake REAPI server, which
//! accepts the action and holds it open. The first session is dropped as a
//! crash, and the second reopens the journal and resumes the job the way
//! `jobs_cmd::attach` does: `prepare_reattach`, `ResumeConnection::open` on the
//! journaled handle with the operator's `env:` credential source,
//! `reattach_execution` and `wait`. The operator names a gRPC metadata header
//! for the credential, so the tests see it reach the server there (D4) and
//! nowhere else: not in a request body, an upload, the journal, a file the run
//! wrote, an omp tracing event, or error and job text. REAPI placement writes
//! no `placement-audit.jsonl` (that is Path B), so the file scan finds none and
//! would flag one holding the canary.

use std::{
	fmt::Write as _,
	fs,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicU64, AtomicUsize, Ordering},
	},
	time::Duration,
};

use omp_adw::Requirement;
use omp_agent::{
	ApprovalBook, ApprovalDecision, ApprovalScope, ApprovalSource, ApprovalSpec,
	AuthorizedExecution, ExecutionSubmission, JobBoard,
};
use omp_con::Ctx;
use omp_core::Str;
use omp_driver::{
	delegated_backend::{DelegateParent, DelegatedBackend},
	exec_composer::{
		ExecutionSettings, PreparedExecution, ResumeConnection, SV_EXEC_ACCEPTED,
		SV_EXEC_REMOTE_CREDENTIAL, SV_EXEC_REMOTE_CREDENTIAL_HEADER, SV_EXEC_REMOTE_ENDPOINT,
		SV_EXEC_REMOTE_IMAGE,
	},
};
use omp_e2e::{
	Context as _, error,
	support::{InProcessEnvHarness, Scratch},
};
use omp_env::EnvClient;
use omp_exec::{
	BackendId, BuildCommand, ExecutionBackend, ExecutionId, ExecutionRun, ExecutionState, Intent,
	Platform,
};
use omp_exec_reapi::proto::{
	build::bazel::remote::execution::v2 as wire,
	google::{bytestream, longrunning},
};
use omp_proto::env::v1::client_frame;
use omp_session::{ComponentRegistry, Session};
use prost::Message as _;
use prost_types::Any;
use tokio_stream::{StreamExt as _, wrappers::TcpListenerStream};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status, transport::Server};

/// Sets the canary in the process environment under `name` and returns it. The
/// name is read by one test only.
fn canary(name: &str) -> String {
	let value = format!("g3-canary-{}-4f9d2b7e61a08c3f", name.to_ascii_lowercase());
	// SAFETY: `name` is unique to one test, and it is set before the run reads it.
	unsafe { std::env::set_var(name, &value) };
	value
}

/// Whether `haystack` contains the non-empty `needle`.
fn contains(haystack: &[u8], needle: &str) -> bool {
	haystack
		.windows(needle.len())
		.any(|window| window == needle.as_bytes())
}

/// The toolchain pins `prepare` reads from the project root.
/// Runs git in the given directory and fails on a nonzero exit.
fn run_git(root: &std::path::Path, args: &[&str]) -> std::io::Result<()> {
	let status = std::process::Command::new("git")
		.args(args)
		.current_dir(root)
		.status()?;
	if status.success() {
		Ok(())
	} else {
		Err(std::io::Error::other(format!("git {args:?} exited with {status}")))
	}
}

/// The project as a git repository with one commit. Input capture reads the
/// repository, and an uncommitted tree is refused as not a repository.
fn write_project(scratch: &Scratch) -> std::io::Result<()> {
	write_files(scratch)?;
	let root = scratch.project();
	run_git(root, &["init", "-q", "-b", "main"])?;
	run_git(root, &["add", "-A"])?;
	run_git(root, &[
		"-c",
		"user.name=g3",
		"-c",
		"user.email=g3@example.invalid",
		"commit",
		"-q",
		"-m",
		"baseline",
	])?;
	Ok(())
}

/// The toolchain pins the planner reads from the project root.
fn write_files(scratch: &Scratch) -> std::io::Result<()> {
	scratch.write("rust-toolchain.toml", "[toolchain]\nchannel = \"nightly-2026-08-08\"\n")?;
	scratch.write(".github/workflows/ci.yml", "steps:\n      tool: nextest@0.9.146\n")?;
	scratch.write("crates/py/scripts/fetch-python.sh", "TAG=20260807\nVER=3.14.1\n")?;
	Ok(())
}

/// Operator settings for one REAPI destination, with the key read from
/// `source`.
fn settings(endpoint: &str, source: &str) -> omp_e2e::Result<ExecutionSettings> {
	settings_with_header(endpoint, source, None)
}

/// [settings], with the operator naming `header` as the gRPC metadata key the
/// credential travels in (D4).
fn settings_with_header(
	endpoint: &str,
	source: &str,
	header: Option<&'static str>,
) -> omp_e2e::Result<ExecutionSettings> {
	let ctx = Ctx::new();
	if let Some(header) = header {
		SV_EXEC_REMOTE_CREDENTIAL_HEADER
			.set(&ctx, Str::new_static(header))
			.expect("sv_exec_remote_credential_header");
	}
	SV_EXEC_REMOTE_ENDPOINT
		.set(&ctx, Str::new(endpoint))
		.expect("sv_exec_remote_endpoint");
	SV_EXEC_REMOTE_IMAGE
		.set(
			&ctx,
			Str::new_static(
				"image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			),
		)
		.expect("sv_exec_remote_image");
	SV_EXEC_REMOTE_CREDENTIAL
		.set(&ctx, Str::new(source))
		.expect("sv_exec_remote_credential");
	SV_EXEC_ACCEPTED.set(&ctx, true).expect("sv_exec_accepted");
	ExecutionSettings::generic(&ctx)
		.map_err(|source| error(format!("operator settings: {source:?}")))
}

/// The action the run asks for: one package's tests through the pinned `just`.
fn command() -> BuildCommand {
	BuildCommand {
		id:          ExecutionId::new_static("g3-containment"),
		argv:        ["just", "test-pkg", "omp-exec"]
			.into_iter()
			.map(Str::new_static)
			.collect(),
		cwd:         None,
		intent:      Intent::Other,
		requirement: Requirement::default(),
		target:      Platform::LINUX_X86_64,
		host:        Platform::LINUX_X86_64,
	}
}

/// Every byte the REAPI client uploads, and how many actions it executed.
#[derive(Clone, Default)]
struct Recorder {
	uploaded:   Arc<parking_lot::Mutex<Vec<u8>>>,
	executions: Arc<AtomicUsize>,
	received:   Arc<parking_lot::Mutex<Vec<Received>>>,
}

/// One request message the fake server received, and the credential header it
/// carried.
#[derive(Clone)]
struct Received {
	/// The RPC it arrived on.
	rpc:    &'static str,
	/// The message, encoded.
	body:   Vec<u8>,
	/// The value of the credential header, when the request had one.
	header: Option<String>,
}

impl Recorder {
	/// Records one request message and the credential header it carried.
	fn note<T: prost::Message>(&self, rpc: &'static str, request: &Request<T>) {
		let header = request
			.metadata()
			.get(KEY_HEADER)
			.and_then(|value| value.to_str().ok())
			.map(str::to_owned);
		self
			.received
			.lock()
			.push(Received { rpc, body: request.get_ref().encode_to_vec(), header });
	}
}

#[derive(Clone)]
struct Fake {
	recorder: Recorder,
	/// Whether `Execute` accepts the action and never settles it.
	hold:     bool,
}

type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

#[tonic::async_trait]
impl wire::execution_server::Execution for Fake {
	async fn execute(
		&self,
		request: Request<wire::ExecuteRequest>,
	) -> Result<Response<ExecStream>, Status> {
		self.recorder.executions.fetch_add(1, Ordering::SeqCst);
		self.recorder.note("Execute", &request);
		let stream: ExecStream = if self.hold {
			Box::pin(
				tokio_stream::iter([Ok::<longrunning::Operation, Status>(running_operation())])
					.chain(tokio_stream::pending::<Result<longrunning::Operation, Status>>()),
			)
		} else {
			Box::pin(tokio_stream::iter([Ok::<longrunning::Operation, Status>(done_operation())]))
		};
		Ok(Response::new(stream))
	}

	async fn wait_execution(
		&self,
		request: Request<wire::WaitExecutionRequest>,
	) -> Result<Response<ExecStream>, Status> {
		self.recorder.note("WaitExecution", &request);
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(done_operation())]))))
	}
}

#[tonic::async_trait]
impl wire::capabilities_server::Capabilities for Fake {
	async fn get_capabilities(
		&self,
		request: Request<wire::GetCapabilitiesRequest>,
	) -> Result<Response<wire::ServerCapabilities>, Status> {
		self.recorder.note("GetCapabilities", &request);
		Ok(Response::new(server_capabilities()))
	}
}

#[tonic::async_trait]
impl wire::content_addressable_storage_server::ContentAddressableStorage for Fake {
	async fn find_missing_blobs(
		&self,
		request: Request<wire::FindMissingBlobsRequest>,
	) -> Result<Response<wire::FindMissingBlobsResponse>, Status> {
		Ok(Response::new(wire::FindMissingBlobsResponse {
			missing_blob_digests: request.into_inner().blob_digests,
		}))
	}

	async fn batch_update_blobs(
		&self,
		request: Request<wire::BatchUpdateBlobsRequest>,
	) -> Result<Response<wire::BatchUpdateBlobsResponse>, Status> {
		let responses = request
			.into_inner()
			.requests
			.into_iter()
			.map(|blob| {
				self.recorder.uploaded.lock().extend_from_slice(&blob.data);
				wire::batch_update_blobs_response::Response { digest: blob.digest, status: None }
			})
			.collect();
		Ok(Response::new(wire::BatchUpdateBlobsResponse { responses }))
	}
}

#[tonic::async_trait]
impl bytestream::byte_stream_server::ByteStream for Fake {
	async fn write(
		&self,
		mut request: Request<tonic::Streaming<bytestream::WriteRequest>>,
	) -> Result<Response<bytestream::WriteResponse>, Status> {
		while let Some(message) = request.get_mut().message().await? {
			self
				.recorder
				.uploaded
				.lock()
				.extend_from_slice(&message.data);
		}
		Ok(Response::new(bytestream::WriteResponse { committed_size: 0 }))
	}
}

#[tonic::async_trait]
impl longrunning::operations_server::Operations for Fake {
	async fn cancel_operation(
		&self,
		_request: Request<longrunning::CancelOperationRequest>,
	) -> Result<Response<()>, Status> {
		Ok(Response::new(()))
	}
}

/// The operation of an accepted action that has not settled.
fn running_operation() -> longrunning::Operation {
	longrunning::Operation {
		name: "operations/g3-containment".to_owned(),
		done: false,
		..Default::default()
	}
}

fn done_operation() -> longrunning::Operation {
	let response = wire::ExecuteResponse {
		result: Some(wire::ActionResult { exit_code: 0, ..Default::default() }),
		..Default::default()
	};
	longrunning::Operation {
		name: "operations/g3-containment".to_owned(),
		done: true,
		result: Some(longrunning::operation::Result::Response(Any {
			type_url: "type.googleapis.com/build.bazel.remote.execution.v2.ExecuteResponse".to_owned(),
			value:    response.encode_to_vec(),
		})),
		..Default::default()
	}
}

fn server_capabilities() -> wire::ServerCapabilities {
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

/// Starts the fake REAPI server on a loopback port and returns the port.
async fn serve(recorder: Recorder) -> omp_e2e::Result<u16> {
	serve_with(recorder, false).await
}

/// [serve], where `hold` makes `Execute` accept the action and never settle it,
/// so the run stays reattachable.
async fn serve_with(recorder: Recorder, hold: bool) -> omp_e2e::Result<u16> {
	let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
		.await
		.context("binding the fake REAPI server")?;
	let port = listener
		.local_addr()
		.context("the fake REAPI address")?
		.port();
	let fake = Fake { recorder, hold };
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
	Ok(port)
}

/// What one full run put on each sink the canary must stay out of.
struct Observed {
	/// Every byte the REAPI client uploaded.
	uploaded:      Vec<u8>,
	/// How many actions the REAPI server executed.
	executions:    usize,
	/// The device operation path the delegate was called on.
	device_path:   String,
	/// The arguments the delegate was called with.
	device_args:   Vec<u8>,
	/// The action environment's variable names.
	env_names:     Vec<String>,
	/// The action environment's variable values.
	env_values:    Vec<String>,
	/// The request, formatted.
	request_debug: String,
	/// The reattach handle, serialized.
	handle_json:   String,
}

/// Plans one request with the production `prepare`, sends it down both paths
/// and reads every sink back. `credential_var` is the environment variable the
/// operator's credential source names.
async fn full_run(credential_var: &str) -> omp_e2e::Result<Observed> {
	let scratch = Scratch::new()?;
	write_project(&scratch).context("writing the toolchain pins")?;
	let root = scratch.project().to_path_buf();
	let recorder = Recorder::default();
	let port = serve(recorder.clone()).await?;
	let settings = settings(&format!("grpc://127.0.0.1:{port}"), &format!("env:{credential_var}"))?;
	let harness = InProcessEnvHarness::spawn(scratch).await?;
	let PreparedExecution { request, pins } =
		settings
			.prepare(harness.client(), &command())
			.await
			.map_err(|source| error(format!("planning the request: {source:?}")))?;
	let env_names = request
		.env
		.iter()
		.map(|entry| entry.name.to_string())
		.collect();
	let env_values = request
		.env
		.iter()
		.map(|entry| entry.value.to_string())
		.collect();
	let request_debug = format!("{request:?}");

	// Path A: the REAPI backend. Only its gRPC metadata carries the key.
	let credential = settings
		.credential(harness.client(), &root, &CancellationToken::new())
		.await
		.map_err(|source| error(format!("resolving the credential: {source:?}")))?;
	let composed = settings
		.connect(harness.client().clone(), &pins, Some(credential), &[])
		.await
		.map_err(|source| error(format!("connecting the REAPI backend: {source:?}")))?;
	let run = composed
		.start(request.clone())
		.await
		.map_err(|source| error(format!("starting the REAPI action: {source:?}")))?;
	let handle_json = serde_json::to_string(&run.detach())
		.map_err(|source| error(format!("serializing the reattach handle: {source:?}")))?;
	let uploaded = recorder.uploaded.lock().clone();
	let executions = recorder.executions.load(Ordering::SeqCst);

	// Path B: the delegate. Its device frame is read before any reply, so the
	// arguments are observed as sent; dropping the transport then ends the call.
	let (client, transport) = EnvClient::in_process(0);
	let parent = DelegateParent::new(Str::new_static("buildbuddy"), 1);
	let delegate = DelegatedBackend::new(client, BackendId::new_static("remote-delegated"), &parent);
	let started = tokio::spawn(async move { delegate.start(request).await.is_ok() });
	let frame = tokio::time::timeout(Duration::from_secs(10), transport.recv())
		.await
		.context("waiting for the delegate's device frame")?
		.map_err(|source| error(format!("reading the device frame: {source:?}")))?;
	let Some(client_frame::Body::InvokeDevice(invoke)) = frame.body else {
		return Err(error("the delegate sent a frame other than InvokeDevice"));
	};
	let device_path = invoke.path.clone();
	let device_args = invoke.args.to_vec();
	drop(transport);
	let _ = tokio::time::timeout(Duration::from_secs(10), started).await;

	Ok(Observed {
		uploaded,
		executions,
		device_path,
		device_args,
		env_names,
		env_values,
		request_debug,
		handle_json,
	})
}

/// ADR 0085 N1 (D4, D5): neither path puts the canary in the action or in the
/// delegate's start arguments.
#[tokio::test]
async fn remote_action_and_start_args_carry_no_canary_credential() -> omp_e2e::Result<()> {
	let name = "OMP_G3_N1_CREDENTIAL";
	let value = canary(name);
	let observed = full_run(name).await?;
	// Non-vacuous: both paths really ran before the sinks are read.
	assert_eq!(observed.executions, 1, "the REAPI action never reached the server");
	assert!(!observed.uploaded.is_empty(), "nothing was uploaded for the REAPI action");
	assert_eq!(observed.device_path, "exec_buildbuddy/start", "the delegate was called elsewhere");
	assert!(contains(&observed.device_args, "\"steps\""), "the delegate start carried no steps");
	assert!(!contains(&observed.uploaded, &value), "the canary is in an uploaded action blob");
	assert!(!contains(&observed.device_args, &value), "the canary is in the delegate start args");
	Ok(())
}

/// ADR 0085 N2 (D5): the action environment is an allowlist the adapter builds,
/// never the driver's environment. The canary sits in a `*_TOKEN` variable of
/// the process, and none of it reaches the action.
#[tokio::test]
async fn action_env_is_an_allowlist_not_the_drivers_environment() -> omp_e2e::Result<()> {
	let name = "G3_N2_BUILD_TOKEN";
	let value = canary(name);
	assert_eq!(
		std::env::var(name).ok().as_deref(),
		Some(value.as_str()),
		"the canary is not in the process environment"
	);
	let observed = full_run(name).await?;
	const ALLOWED: [&str; 2] = ["PATH", "CARGO_TARGET_DIR"];
	for entry in &observed.env_names {
		assert!(
			ALLOWED.contains(&entry.as_str()),
			"the action environment carries {entry}, which is not on the allowlist"
		);
	}
	assert!(
		!observed
			.env_names
			.iter()
			.any(|entry| entry.ends_with("_TOKEN")),
		"a *_TOKEN variable reached the action environment"
	);
	assert!(
		!observed
			.env_values
			.iter()
			.any(|entry| entry.contains(&value)),
		"the canary is a value of the action environment"
	);
	Ok(())
}

/// ADR 0085 N3 (D3): the canary is in no sink of a full run. The sinks observed
/// here are the REAPI uploads, the delegate frame, the request as formatted and
/// the reattach handle as serialized; see the module docs for what is not.
#[tokio::test]
async fn canary_credential_is_absent_from_every_sink_over_a_full_run() -> omp_e2e::Result<()> {
	let name = "OMP_G3_N3_CREDENTIAL";
	let value = canary(name);
	let observed = full_run(name).await?;
	assert_eq!(observed.executions, 1, "the REAPI action never reached the server");
	assert_eq!(observed.device_path, "exec_buildbuddy/start", "the delegate was called elsewhere");
	let sinks = [
		("the REAPI uploads", observed.uploaded.as_slice()),
		("the delegate start args", observed.device_args.as_slice()),
	];
	for (sink, bytes) in sinks {
		assert!(!contains(bytes, &value), "the canary is in {sink}");
	}
	assert!(!observed.request_debug.contains(&value), "the canary is in the request's Debug text");
	assert!(!observed.handle_json.contains(&value), "the canary is in the reattach handle");
	assert!(
		!observed
			.env_values
			.iter()
			.any(|entry| entry.contains(&value)),
		"the canary is in the action environment"
	);
	Ok(())
}

/// The gRPC metadata key the attach tests name for the credential, so it
/// travels where D4 puts it and the tests can see where else it goes.
const KEY_HEADER: &str = "x-omp-g3-key";

/// Every event and span of an omp crate that the test thread emits, with its
/// fields, so a credential in a log line is bytes the test can search.
#[derive(Clone, Default)]
struct LogCapture {
	text: Arc<parking_lot::Mutex<String>>,
	next: Arc<AtomicU64>,
}

/// Appends each field of an event or span as " name=value".
struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
	fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
		let _ = write!(self.0, " {}={value:?}", field.name());
	}
}

impl tracing::Subscriber for LogCapture {
	fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
		metadata.target().starts_with("omp")
	}

	fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
		let mut text = self.text.lock();
		let _ = write!(text, "span {}", attributes.metadata().name());
		attributes.record(&mut Fields(&mut *text));
		text.push('\n');
		tracing::span::Id::from_u64(self.next.fetch_add(1, Ordering::Relaxed) + 1)
	}

	fn record(&self, _span: &tracing::span::Id, values: &tracing::span::Record<'_>) {
		let mut text = self.text.lock();
		text.push_str("span record");
		values.record(&mut Fields(&mut *text));
		text.push('\n');
	}

	fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

	fn event(&self, event: &tracing::Event<'_>) {
		let mut text = self.text.lock();
		let _ = write!(text, "{} {}:", event.metadata().level(), event.metadata().target());
		event.record(&mut Fields(&mut *text));
		text.push('\n');
	}

	fn enter(&self, _span: &tracing::span::Id) {}

	fn exit(&self, _span: &tracing::span::Id) {}
}

/// Journals one approved network prompt for `subject` and returns its id: the
/// approval `remote_build` mints its proof from.
fn approved_ticket(session: &mut Session, subject: &str) -> omp_e2e::Result<Str> {
	let book = ApprovalBook::new();
	let spec = ApprovalSpec {
		title:         Str::new_static("Run a recipe remotely"),
		body:          Str::new_static(
			"The recipe uploads the working tree to the REAPI destination.",
		),
		subject:       Str::new(subject),
		kind:          Str::new_static("network"),
		scopes:        vec![Str::new_static("once")],
		default:       None,
		route:         Str::new_static("user"),
		approver:      None,
		timeout_ms:    0,
		unreachable:   Str::new_static("deny"),
		require_human: false,
		pattern:       None,
		evidence:      Vec::new(),
	};
	let ticket = book
		.open(session, spec)
		.map_err(|source| error(format!("opening the approval prompt: {source:?}")))?
		.ticket_id;
	book
		.decide(session, ticket.as_str(), ApprovalDecision {
			approved:   true,
			scope:      ApprovalScope::Once,
			source:     ApprovalSource::User,
			decided_by: None,
			reason:     None,
			audited:    true,
		})
		.map_err(|source| error(format!("answering the approval prompt: {source:?}")))?;
	Ok(ticket)
}

/// Appends every regular file under `dir`, with its path, to `into`. A missing
/// directory holds no files.
fn collect_files(dir: &Path, into: &mut Vec<(PathBuf, Vec<u8>)>) -> std::io::Result<()> {
	let entries = match fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
		Err(source) => return Err(source),
	};
	for entry in entries {
		let entry = entry?;
		let kind = entry.file_type()?;
		let path = entry.path();
		if kind.is_dir() {
			collect_files(&path, into)?;
		} else if kind.is_file() {
			match fs::read(&path) {
				Ok(bytes) => into.push((path, bytes)),
				Err(source) if source.kind() == std::io::ErrorKind::NotFound => {},
				Err(source) => return Err(source),
			}
		}
	}
	Ok(())
}

/// What a reattach over a crashed session's journaled handle put on each sink
/// the canary must stay out of.
struct Attached {
	/// Every request message the REAPI server received, in order.
	received:         Vec<Received>,
	/// How many bytes had been uploaded when the run was accepted.
	uploaded_before:  usize,
	/// Every byte the REAPI client uploaded, through the attach.
	uploaded:         Vec<u8>,
	/// How many actions the REAPI server executed.
	executions:       usize,
	/// The session journal, read after the resumed job settled.
	journal:          Vec<u8>,
	/// Every file under the journal, data and scratch directories.
	written:          Vec<(PathBuf, Vec<u8>)>,
	/// Whether the attach created its data directory.
	data_dir_created: bool,
	/// The tracing events and spans of the omp crates.
	logs:             String,
	/// The error and job text the attach path returned or journaled.
	feedback:         Vec<String>,
	/// The reattach handle as journaled and reopened.
	handle:           String,
	/// How the resumed job settled.
	status:           String,
}

/// Runs the producer through a real job board, drops it as a crash, then
/// resumes the job the way `jobs_cmd::attach` does. `credential_var` is the
/// environment variable the operator's credential source names.
async fn attach_run(credential_var: &str) -> omp_e2e::Result<Attached> {
	let logs = LogCapture::default();
	let _logging = tracing::subscriber::set_default(logs.clone());
	let scratch = Scratch::new()?;
	write_project(&scratch).context("writing the toolchain pins")?;
	let root = scratch.project().to_path_buf();
	let scratch_root = scratch.root().to_path_buf();
	let recorder = Recorder::default();
	let port = serve_with(recorder.clone(), true).await?;
	let source = format!("env:{credential_var}");
	let settings =
		settings_with_header(&format!("grpc://127.0.0.1:{port}"), &source, Some(KEY_HEADER))?;
	let harness = InProcessEnvHarness::spawn(scratch).await?;
	let journal_dir = tempfile::tempdir().context("the journal directory")?;
	let data_root = tempfile::tempdir().context("the data directory root")?;
	let journal = journal_dir.path().join("attach.oms");
	let data_dir = data_root.path().join("uncreated-data");

	// The producer: an approved job started on the real composed backend. The
	// server accepts the action and holds it, so the job is journaled accepted.
	let PreparedExecution { request, pins } =
		settings
			.prepare(harness.client(), &command())
			.await
			.map_err(|source| error(format!("planning the request: {source:?}")))?;
	let job_id = request.id.as_inner().to_string();
	let mut session = Session::create(&journal, ComponentRegistry::standard())
		.map_err(|source| error(format!("creating the session: {source:?}")))?;
	let board = JobBoard::new();
	let host = settings.endpoint_host().to_owned();
	let ticket = approved_ticket(&mut session, &host)?;
	let destination = serde_json::to_string(&settings.destination_identity())
		.map_err(|source| error(format!("serializing the destination: {source:?}")))?;
	let authorized = AuthorizedExecution::from_session(
		&session,
		ticket.as_str(),
		"network",
		&host,
		Str::new(destination),
	)
	.map_err(|source| error(format!("minting the approval proof: {source:?}")))?;
	let credential = settings
		.credential(harness.client(), &root, &CancellationToken::new())
		.await
		.map_err(|source| error(format!("resolving the credential: {source:?}")))?;
	let composed = settings
		.connect(harness.client().clone(), &pins, Some(credential), &[])
		.await
		.map_err(|source| error(format!("connecting the REAPI backend: {source:?}")))?;
	let started = board
		.start_execution(&mut session, authorized, composed, ExecutionSubmission {
			owner: omp_agent::ExecutionOwner::Session(Str::new_static("Main")),
			identity: Str::new_static(r#"{"recipe":"test-pkg","package":"omp-exec"}"#),
			request,
			recovery: None,
		})
		.map_err(|source| error(format!("starting the execution job: {source:?}")))?;
	tokio::time::timeout(Duration::from_secs(20), async {
		loop {
			board
				.poll(&mut session)
				.map_err(|source| error(format!("polling the job board: {source:?}")))?;
			let accepted = board.list().iter().any(|record| {
				record.id.as_str() == job_id && record.execution_state == Some(ExecutionState::Accepted)
			});
			if accepted {
				return Ok::<(), omp_e2e::Error>(());
			}
			tokio::time::sleep(Duration::from_millis(20)).await;
		}
	})
	.await
	.context("waiting for the server to accept the action")??;
	let uploaded_before = recorder.uploaded.lock().len();
	drop(board);
	drop(session);

	// The consumer: attach on the journal the dead session left, with the
	// arguments `jobs_cmd::attach` passes.
	let mut session = Session::open(&journal, ComponentRegistry::standard())
		.map_err(|source| error(format!("reopening the journal: {source:?}")))?;
	let board = JobBoard::new();
	board.rebuild(&session);
	let orphaned = board
		.poll(&mut session)
		.map_err(|source| error(format!("settling the orphaned job: {source:?}")))?;
	let resume = board
		.prepare_reattach(&session, &job_id, &settings.destination_identity())
		.map_err(|source| error(format!("preparing the reattach: {source:?}")))?;
	let handle = resume.handle().clone();
	let handle_text = serde_json::to_string(&handle)
		.map_err(|source| error(format!("serializing the reattach handle: {source:?}")))?;
	let ctx = Arc::new(Ctx::new());
	let connection = ResumeConnection::open(
		&settings,
		&handle,
		Arc::clone(&ctx),
		&root,
		&data_dir,
		&CancellationToken::new(),
	)
	.await
	.map_err(|source| error(format!("reopening the reattach handle: {source:?}")))?;
	let resumed = board
		.reattach_execution(&mut session, resume, connection.backend().clone())
		.await
		.map_err(|source| error(format!("reattaching the job: {source:?}")))?;
	let ids = [resumed.id.clone()];
	let settled =
		tokio::time::timeout(Duration::from_secs(20), board.wait(&mut session, Some(ids.as_slice())))
			.await
			.context("waiting for the resumed job to settle")?
			.map_err(|source| error(format!("settling the resumed job: {source:?}")))?
			.ok_or_else(|| error("the resumed job left the session before it settled"))?;
	let mut feedback = vec![
		format!("{started:?}"),
		format!("{orphaned:?}"),
		format!("{resumed:?}"),
		format!("{settled:?}"),
	];

	// A reattach the destination refuses: the error text is returned feedback.
	let dead = settings_with_header("grpc://127.0.0.1:1", &source, Some(KEY_HEADER))?;
	let attempt = tokio::time::timeout(
		Duration::from_secs(10),
		ResumeConnection::open(
			&dead,
			&handle,
			Arc::clone(&ctx),
			&root,
			&data_dir,
			&CancellationToken::new(),
		),
	)
	.await
	.context("the closed-port attach is bounded")?;
	let Err(refused) = attempt else {
		return Err(error("a reattach to a closed port connected"));
	};
	feedback.push(refused.to_string());
	feedback.push(format!("{refused:?}"));

	let journal_bytes = fs::read(&journal).context("reading the journal")?;
	let mut written = Vec::new();
	for dir in [journal_dir.path(), data_root.path(), scratch_root.as_path()] {
		collect_files(dir, &mut written).context("scanning the files the run wrote")?;
	}
	let uploaded = recorder.uploaded.lock().clone();
	let received = recorder.received.lock().clone();
	let logs = logs.text.lock().clone();
	Ok(Attached {
		received,
		uploaded_before,
		uploaded,
		executions: recorder.executions.load(Ordering::SeqCst),
		journal: journal_bytes,
		written,
		data_dir_created: data_dir.exists(),
		logs,
		feedback,
		handle: handle_text,
		status: settled.status.to_string(),
	})
}

/// ADR 0085 N1 on the attach path (D4, D5): resuming the journaled job
/// executes and uploads nothing, and the reattach request names only the
/// operation, never the credential, which the operator's header carries.
#[tokio::test]
async fn remote_attach_requests_carry_no_canary_credential() -> omp_e2e::Result<()> {
	let name = "OMP_G3_N1_ATTACH_CREDENTIAL";
	let value = canary(name);
	let attached = attach_run(name).await?;
	// Non-vacuous: the run was accepted, crashed, resumed and settled.
	assert_eq!(attached.status, "completed", "the resumed job did not complete");
	assert_eq!(attached.executions, 1, "the attach executed another action");
	assert!(attached.uploaded_before > 0, "nothing was uploaded for the first run");
	assert_eq!(attached.uploaded.len(), attached.uploaded_before, "the attach uploaded more bytes");
	let waits: Vec<&Received> = attached
		.received
		.iter()
		.filter(|received| received.rpc == "WaitExecution")
		.collect();
	assert!(!waits.is_empty(), "the attach never reached WaitExecution");
	for wait in waits {
		let request = wire::WaitExecutionRequest::decode(wait.body.as_slice())
			.map_err(|source| error(format!("decoding the reattach request: {source:?}")))?;
		assert_eq!(request.name, "operations/g3-containment", "the reattach named another operation");
		// The key is in the metadata by design (D4), which shows the attach
		// resolved the canary source; it is not in the message.
		assert_eq!(
			wait.header.as_deref(),
			Some(value.as_str()),
			"the attach did not authenticate with the canary source"
		);
	}
	for received in &attached.received {
		assert!(
			!contains(&received.body, &value),
			"the canary is in a {} request message",
			received.rpc
		);
	}
	assert!(!contains(&attached.uploaded, &value), "the canary is in an uploaded blob");
	Ok(())
}

/// ADR 0085 N3 on the attach path (D3): after the producer crashed and the
/// journaled handle was reopened through `ResumeConnection::open`, the canary
/// is in no sink: not the journal, the handle, a file the run wrote (a
/// `placement-audit.jsonl` among them), the omp tracing events, or the error
/// and job text the attach returned.
#[tokio::test]
async fn canary_credential_is_absent_from_every_sink_over_a_reattach() -> omp_e2e::Result<()> {
	let name = "OMP_G3_N3_ATTACH_CREDENTIAL";
	let value = canary(name);
	let attached = attach_run(name).await?;
	// Non-vacuous: every sink holds something, and the attach used the canary.
	assert_eq!(attached.status, "completed", "the resumed job did not complete");
	assert!(
		contains(&attached.journal, "operations/g3-containment"),
		"the journal does not hold the reattach handle"
	);
	assert!(!attached.logs.is_empty(), "no omp tracing event was captured");
	assert!(
		attached.feedback.len() >= 6,
		"the attach returned too little job and error text to search"
	);
	assert!(
		attached
			.received
			.iter()
			.any(|received| received.rpc == "WaitExecution"
				&& received.header.as_deref() == Some(value.as_str())),
		"the reattach request never carried the canary credential"
	);
	assert!(!attached.data_dir_created, "an environment credential created the data directory");
	assert!(!contains(&attached.journal, &value), "the canary is in the journal");
	assert!(!attached.handle.contains(&value), "the canary is in the reattach handle");
	for (path, bytes) in &attached.written {
		assert!(!contains(bytes, &value), "the canary is in {}", path.display());
	}
	assert!(!attached.logs.contains(&value), "the canary is in the tracing capture");
	for text in &attached.feedback {
		assert!(!text.contains(&value), "the canary is in returned job or error text: {text}");
	}
	Ok(())
}
