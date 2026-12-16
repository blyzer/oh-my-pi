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
//! Scope of N3: this file observes the REAPI uploads, the delegate frame, the
//! request as formatted, and the reattach handle as serialized. The journal,
//! the approval record, tracing and the feedback a model receives need the
//! session rig and are not observed here.

use std::{
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use omp_adw::Requirement;
use omp_con::Ctx;
use omp_core::Str;
use omp_driver::{
	delegated_backend::{DelegateParent, DelegatedBackend},
	exec_composer::{
		ExecutionSettings, PreparedExecution, SV_EXEC_ACCEPTED, SV_EXEC_REMOTE_CREDENTIAL,
		SV_EXEC_REMOTE_ENDPOINT, SV_EXEC_REMOTE_IMAGE,
	},
};
use omp_e2e::{
	Context as _, error,
	support::{InProcessEnvHarness, Scratch},
};
use omp_env::EnvClient;
use omp_exec::{
	BackendId, BuildCommand, ExecutionBackend, ExecutionId, ExecutionRun, Intent, Platform,
};
use omp_exec_reapi::proto::{
	build::bazel::remote::execution::v2 as wire,
	google::{bytestream, longrunning},
};
use omp_proto::env::v1::client_frame;
use prost::Message as _;
use prost_types::Any;
use tokio_stream::wrappers::TcpListenerStream;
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
	let ctx = Ctx::new();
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
}

#[derive(Clone)]
struct Fake {
	recorder: Recorder,
}

type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

#[tonic::async_trait]
impl wire::execution_server::Execution for Fake {
	async fn execute(
		&self,
		_request: Request<wire::ExecuteRequest>,
	) -> Result<Response<ExecStream>, Status> {
		self.recorder.executions.fetch_add(1, Ordering::SeqCst);
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(done_operation())]))))
	}

	async fn wait_execution(
		&self,
		_request: Request<wire::WaitExecutionRequest>,
	) -> Result<Response<ExecStream>, Status> {
		Ok(Response::new(Box::pin(tokio_stream::iter([Ok(done_operation())]))))
	}
}

#[tonic::async_trait]
impl wire::capabilities_server::Capabilities for Fake {
	async fn get_capabilities(
		&self,
		_request: Request<wire::GetCapabilitiesRequest>,
	) -> Result<Response<wire::ServerCapabilities>, Status> {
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
	let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
		.await
		.context("binding the fake REAPI server")?;
	let port = listener
		.local_addr()
		.context("the fake REAPI address")?
		.port();
	let fake = Fake { recorder };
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
