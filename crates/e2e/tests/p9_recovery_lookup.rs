#![cfg(unix)]

//! P9: a window-4 recovery reaches the operator's delegate extension through
//! one read-only lookup and nothing wider (ADR 0040, window 4).
//!
//! A job whose `Execute` outcome is unknown holds a journaled `RecoveryKey` and
//! no handle. `omp jobs attach` finds its operation again with one request:
//! `ResumeConnection::open_recovery` composes the operator's admitted
//! BuildBuddy extension with its credential grants narrowed to the request
//! `sv_exec_recovery_operation` names, and the REAPI backend's `recover` calls
//! the extension's `exec_buildbuddy/lookup` leaf through `InvokeDevice`.
//!
//! Real here: the shipped `extensions/buildbuddy` package, installed under the
//! operator's user extension root and admitted by the production driver from
//! `HOME`; the operator's credential grant, written by `omp ext grant`; the
//! workspace trust grant; `open_recovery`, its Environment, the sandboxed
//! extension host, `InvokeDevice` admission and egress placement; the job
//! board, its journal and the REAPI backend. Stubbed: BuildBuddy's HTTPS API (a
//! loopback TLS server that the host's placement client trusts) and the REAPI
//! server (an in-process gRPC fake). The test's copy of the package points its
//! `profile.ENDPOINT` and its `env.net` scope at the stub, because the
//! sandboxed host never sees `SV_EXEC_REMOTE_ENDPOINT`; nothing else in the
//! package changes.
//!
//! The job is produced the way `remote_build` produces one: the backend issues
//! the key, `JobBoard::start_execution` journals it with the submission marker,
//! and the fake's `Execute` never delivers its first operation. The session is
//! then dropped as a crash. The consumer reopens the journal and resumes the
//! way `jobs_cmd::attach` does: `prepare_reattach` refuses the job as
//! unaccepted, then `prepare_recovery`, `open_recovery`, `recover_execution`
//! and `wait`.
//!
//! A test binary cannot spawn the detached owner daemon (`current_exe envd` is
//! the test harness), so every Environment here is the embedded fallback
//! `ProjectEnvironment::attach` composes. The isolation test therefore compares
//! two Environments in one process, not two sessions of one daemon.
//!
//! It runs where a user extension's host has a sandbox backend (Seatbelt on
//! macOS, Bubblewrap on Linux), fails where that backend is unavailable, and
//! skips on other hosts.

use std::{
	fs,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use bytes::Bytes;
use omp_adw::Requirement;
use omp_agent::{
	ApprovalBook, ApprovalDecision, ApprovalScope, ApprovalSource, ApprovalSpec,
	AuthorizedExecution, ExecutionSubmission, JobBoard, JobRecord, jobs::ExecutionReattachError,
};
use omp_ai::{
	auth::{CredentialError, CredentialFuture, CredentialLease, CredentialNeed, LeaseMeta},
	id::{AccountId, PrincipalId},
};
use omp_catalog::ProviderId;
use omp_con::{Ctx, Kv, Origin, Value as ConValue};
use omp_core::{SecretString, Str, sf};
use omp_driver::{
	exec_composer::{
		ExecutionSettings, PreparedExecution, RecoveryPlacement, ResumeConnection, SV_EXEC_ACCEPTED,
		SV_EXEC_RECOVERY_OPERATION, SV_EXEC_REMOTE_CREDENTIAL, SV_EXEC_REMOTE_ENDPOINT,
		SV_EXEC_REMOTE_IMAGE,
	},
	placement_credentials::{PlacementAccounts, bind_placement_with_client},
};
use omp_e2e::{
	Context as _, Result, error,
	support::{
		InProcessEnvHarness, OperatorHome, Scratch, install_omp_binary_env, omp_binary,
		runs_user_extension_hosts, within,
	},
};
use omp_env::EnvClient;
use omp_envd::forge_url::CredentialAuthority;
use omp_exec::{
	BuildCommand, ExecutionBackend as _, ExecutionId, ExecutionState, Intent, Platform,
	RecoverError, RecoveryKey,
};
use omp_exec_reapi::proto::{
	build::bazel::remote::execution::v2 as wire,
	google::{bytestream, longrunning},
};
use omp_ext::{
	trust::{GrantDuration, GrantsFile, grants_path},
	workspace_trust::{
		CanonicalHome, TrustChannel, TrustDecision, WorkspaceTrust, WorkspaceTrustGrant,
		inventory::{InventoryBudget, inventory},
	},
};
use omp_proto::env::v1::{DeviceResult, InvokeDevice};
use omp_session::{ComponentRegistry, Session};
use parking_lot::Mutex;
use prost::Message as _;
use prost_types::Any;
use serde_json::{Value, json};
use tokio::{
	io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
	net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_stream::wrappers::TcpListenerStream;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status, transport::Server};

const EXTENSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const EXTENSION_ID: &str = "omp.buildbuddy";
const PROVIDER: &str = "buildbuddy";
/// The operator's stored BuildBuddy key, which only the host ever holds.
const KEY: &str = "bb-p9-recovery-key-5d1c0a9e7f3b2486";
/// The environment variable the REAPI credential source names.
const REAPI_KEY_VAR: &str = "OMP_P9_RECOVERY_REAPI_KEY";
/// The one request the operator lets recovery carry the key on.
const RECOVERY_OPERATION: &str = "POST /rpc/BuildBuddyService/GetExecution";
const GET_EXECUTION: &str = "/rpc/BuildBuddyService/GetExecution";
const RUN: &str = "/api/v1/Run";
/// What the operator grants the extension for ordinary delegated runs: the Run
/// API and the BuildBuddy service.
const FULL_GRANT: [&str; 2] = ["POST /api/v1/", "POST /rpc/BuildBuddyService/"];
const START: &str = "exec_buildbuddy/start";
const LOOKUP: &str = "exec_buildbuddy/lookup";
/// The invocation id the stub's Run API answers with.
const RUN_INVOCATION: &str = "p9-run-from-stub";
/// The text `BuildBuddyNotGranted` carries: egress refused to place the key, so
/// the extension sent nothing.
const NOT_GRANTED: &str = "did not place the buildbuddy credential";
const STEP_LIMIT: Duration = Duration::from_secs(60);

/// Distinct ids for every `InvokeDevice` this process sends.
static INVOCATIONS: AtomicUsize = AtomicUsize::new(0);

// ---- The loopback BuildBuddy
// -------------------------------------------------

/// The loopback TLS seam: a self-signed certificate for `127.0.0.1`, trusted
/// by the client the host places requests with and used by the stub.
struct Tls {
	acceptor: TlsAcceptor,
	client:   omp_http::Client,
}

fn tls() -> Result<Tls> {
	omp_http::install_tls_provider();
	let rcgen::CertifiedKey { cert, key_pair } =
		rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])
			.map_err(|source| error(format!("certificate: {source}")))?;
	let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key_pair.serialize_der());
	let config = rustls::ServerConfig::builder()
		.with_no_client_auth()
		.with_single_cert(vec![cert.der().clone()], key.into())
		.map_err(|source| error(format!("server config: {source}")))?;
	let root = reqwest::Certificate::from_pem(cert.pem().as_bytes())
		.map_err(|source| error(format!("root certificate: {source}")))?;
	let client = omp_http::client_builder()
		.redirect(reqwest::redirect::Policy::none())
		.no_proxy()
		.add_root_certificate(root)
		.build()
		.map_err(|source| error(format!("client: {source}")))?;
	Ok(Tls { acceptor: TlsAcceptor::from(Arc::new(config)), client: client.into() })
}

/// How the stub answers `GetExecution`.
#[derive(Clone, Copy, Debug)]
enum Lookup {
	/// One execution of the requested action.
	One,
	/// Two distinct executions of the requested action.
	Two,
	/// None: `{}`, protojson's empty list.
	Nothing,
	/// HTTP 500.
	Fails,
}

/// The stand-in for BuildBuddy's HTTPS API. It records every connection and
/// request and never echoes a request header.
struct BuildBuddy {
	port:        u16,
	connections: Arc<AtomicUsize>,
	requests:    Arc<Mutex<Vec<String>>>,
}

impl BuildBuddy {
	fn origin(&self) -> String {
		format!("https://127.0.0.1:{}", self.port)
	}

	fn connections(&self) -> usize {
		self.connections.load(Ordering::SeqCst)
	}

	fn requests(&self) -> Vec<String> {
		self.requests.lock().clone()
	}

	/// The requests that arrived as `POST <path>`.
	fn posts_to(&self, path: &str) -> Vec<String> {
		let line = format!("POST {path} ");
		self
			.requests()
			.into_iter()
			.filter(|request| first_line(request).starts_with(&line))
			.collect()
	}
}

fn first_line(request: &str) -> &str {
	request.lines().next().unwrap_or_default()
}

/// Whether the request carries the catalog's BuildBuddy header with the key.
fn carries_the_key(request: &str) -> bool {
	request
		.to_ascii_lowercase()
		.contains(&format!("x-buildbuddy-api-key: {KEY}"))
}

/// The request's body, read as JSON.
fn body_of(request: &str) -> Option<Value> {
	let (_, body) = request.split_once("\r\n\r\n")?;
	serde_json::from_str(body).ok()
}

/// The operation name the stub reports for its `n`th execution of `hash`.
fn operation_name(n: usize, hash: &str) -> String {
	format!("p9-recovery/{n}/{hash}/142")
}

fn http(status: u16, body: &str) -> String {
	let reason = match status {
		200 => "OK",
		404 => "Not Found",
		_ => "Internal Server Error",
	};
	format!(
		"HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: \
		 {}\r\nConnection: close\r\n\r\n{body}",
		body.len()
	)
}

/// The stub's reply: the Run API accepts, `GetExecution` answers as `lookup`
/// says for the action the request names, and anything else is not found.
fn answer(lookup: Lookup, request: &str) -> String {
	let line = first_line(request);
	if line.starts_with(&format!("POST {RUN} ")) {
		return http(200, &json!({ "invocationId": RUN_INVOCATION }).to_string());
	}
	if !line.starts_with(&format!("POST {GET_EXECUTION} ")) {
		return http(404, "{}");
	}
	let hash = body_of(request)
		.and_then(|body| {
			body["executionLookup"]["actionDigestHash"]
				.as_str()
				.map(str::to_owned)
		})
		.unwrap_or_default();
	let execution = |n: usize| {
		json!({
			"executionId": operation_name(n, &hash),
			"actionDigest": { "hash": hash, "sizeBytes": "142" },
		})
	};
	match lookup {
		Lookup::One => http(200, &json!({ "execution": [execution(1)] }).to_string()),
		Lookup::Two => http(200, &json!({ "execution": [execution(1), execution(2)] }).to_string()),
		Lookup::Nothing => http(200, "{}"),
		Lookup::Fails => http(500, r#"{"error":"stub failure"}"#),
	}
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> String {
	let mut data = Vec::new();
	let mut chunk = [0_u8; 1024];
	loop {
		let read = stream.read(&mut chunk).await.unwrap_or(0);
		if read == 0 {
			break;
		}
		data.extend_from_slice(&chunk[..read]);
		if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
			let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
			let want = head
				.lines()
				.find_map(|line| {
					line
						.strip_prefix("content-length: ")?
						.trim()
						.parse::<usize>()
						.ok()
				})
				.unwrap_or(0);
			if data.len() >= end + 4 + want {
				break;
			}
		}
	}
	String::from_utf8_lossy(&data).into_owned()
}

async fn buildbuddy(tls: &Tls, lookup: Lookup) -> Result<BuildBuddy> {
	let listener = TcpListener::bind(("127.0.0.1", 0))
		.await
		.context("binding the stub BuildBuddy")?;
	let port = listener
		.local_addr()
		.context("the stub BuildBuddy address")?
		.port();
	let connections = Arc::new(AtomicUsize::new(0));
	let requests = Arc::new(Mutex::new(Vec::new()));
	let (acceptor, count, log) =
		(tls.acceptor.clone(), Arc::clone(&connections), Arc::clone(&requests));
	tokio::spawn(async move {
		while let Ok((tcp, _)) = listener.accept().await {
			count.fetch_add(1, Ordering::SeqCst);
			let (acceptor, log) = (acceptor.clone(), Arc::clone(&log));
			tokio::spawn(async move {
				let Ok(mut stream) = acceptor.accept(tcp).await else {
					return;
				};
				let request = read_request(&mut stream).await;
				let reply = answer(lookup, &request);
				log.lock().push(request);
				let _ = stream.write_all(reply.as_bytes()).await;
				let _ = stream.shutdown().await;
			});
		}
	});
	Ok(BuildBuddy { port, connections, requests })
}

/// The operator's stored BuildBuddy account, counting every read.
#[derive(Default)]
struct StoredAccounts {
	reads: AtomicUsize,
}

impl PlacementAccounts for StoredAccounts {
	fn accounts(&self, _provider: &ProviderId) -> Vec<(AccountId, bool)> {
		self.reads.fetch_add(1, Ordering::SeqCst);
		vec![(AccountId::from(sf!("buildbuddy:owner")), true)]
	}
}

/// The credential store behind the lease source: it leases the key for the
/// account it is asked for and counts every lease.
#[derive(Default)]
struct StoredKeys {
	leases: AtomicUsize,
}

impl StoredKeys {
	fn leases(&self) -> usize {
		self.leases.load(Ordering::SeqCst)
	}
}

impl CredentialAuthority for StoredKeys {
	fn provider_lease(
		&self,
		need: CredentialNeed,
	) -> CredentialFuture<'_, std::result::Result<CredentialLease, CredentialError>> {
		self.leases.fetch_add(1, Ordering::SeqCst);
		let account = need
			.account
			.unwrap_or_else(|| AccountId::from(sf!("buildbuddy:owner")));
		futures::future::Either::Left(futures::future::ready(Ok(CredentialLease::api_key(
			LeaseMeta {
				account,
				principal: PrincipalId::from("e2e"),
				generation: 1,
				expires_at: None,
			},
			SecretString::from(KEY.to_owned()),
		))))
	}
}

// ---- The fake REAPI server
// ---------------------------------------------------

/// What the fake REAPI server saw.
#[derive(Clone, Default)]
struct Reapi {
	/// How many `Execute` calls arrived.
	executions: Arc<AtomicUsize>,
	/// The operation each `WaitExecution` named, in order.
	waits:      Arc<Mutex<Vec<String>>>,
}

impl Reapi {
	fn executions(&self) -> usize {
		self.executions.load(Ordering::SeqCst)
	}

	fn waits(&self) -> Vec<String> {
		self.waits.lock().clone()
	}
}

type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

#[tonic::async_trait]
impl wire::execution_server::Execution for Reapi {
	/// Counts the call and never delivers its first operation, so the
	/// submission outcome stays unknown and no handle is ever journaled.
	async fn execute(
		&self,
		_request: Request<wire::ExecuteRequest>,
	) -> Result<Response<ExecStream>, Status> {
		self.executions.fetch_add(1, Ordering::SeqCst);
		let never: ExecStream =
			Box::pin(tokio_stream::pending::<Result<longrunning::Operation, Status>>());
		Ok(Response::new(never))
	}

	/// Settles the named operation at once.
	async fn wait_execution(
		&self,
		request: Request<wire::WaitExecutionRequest>,
	) -> Result<Response<ExecStream>, Status> {
		let name = request.into_inner().name;
		self.waits.lock().push(name.clone());
		let done: ExecStream = Box::pin(tokio_stream::iter([Ok(done_operation(&name))]));
		Ok(Response::new(done))
	}
}

#[tonic::async_trait]
impl wire::capabilities_server::Capabilities for Reapi {
	async fn get_capabilities(
		&self,
		_request: Request<wire::GetCapabilitiesRequest>,
	) -> Result<Response<wire::ServerCapabilities>, Status> {
		Ok(Response::new(server_capabilities()))
	}
}

#[tonic::async_trait]
impl wire::content_addressable_storage_server::ContentAddressableStorage for Reapi {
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
			.map(|blob| wire::batch_update_blobs_response::Response {
				digest: blob.digest,
				status: None,
			})
			.collect();
		Ok(Response::new(wire::BatchUpdateBlobsResponse { responses }))
	}
}

#[tonic::async_trait]
impl bytestream::byte_stream_server::ByteStream for Reapi {
	async fn write(
		&self,
		mut request: Request<tonic::Streaming<bytestream::WriteRequest>>,
	) -> Result<Response<bytestream::WriteResponse>, Status> {
		while request.get_mut().message().await?.is_some() {}
		Ok(Response::new(bytestream::WriteResponse { committed_size: 0 }))
	}
}

#[tonic::async_trait]
impl longrunning::operations_server::Operations for Reapi {
	async fn cancel_operation(
		&self,
		_request: Request<longrunning::CancelOperationRequest>,
	) -> Result<Response<()>, Status> {
		Ok(Response::new(()))
	}
}

fn done_operation(name: &str) -> longrunning::Operation {
	let response = wire::ExecuteResponse {
		result: Some(wire::ActionResult { exit_code: 0, ..Default::default() }),
		..Default::default()
	};
	longrunning::Operation {
		name: name.to_owned(),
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
async fn serve_reapi(reapi: Reapi) -> Result<u16> {
	let listener = TcpListener::bind(("127.0.0.1", 0))
		.await
		.context("binding the fake REAPI server")?;
	let port = listener
		.local_addr()
		.context("the fake REAPI address")?
		.port();
	tokio::spawn(
		Server::builder()
			.add_service(wire::execution_server::ExecutionServer::new(reapi.clone()))
			.add_service(wire::capabilities_server::CapabilitiesServer::new(reapi.clone()))
			.add_service(
				wire::content_addressable_storage_server::ContentAddressableStorageServer::new(
					reapi.clone(),
				),
			)
			.add_service(bytestream::byte_stream_server::ByteStreamServer::new(reapi.clone()))
			.add_service(longrunning::operations_server::OperationsServer::new(reapi))
			.serve_with_incoming(TcpListenerStream::new(listener)),
	);
	Ok(port)
}

// ---- The project, the operator and the producer
// ------------------------------

/// Runs git in `root` and fails on a nonzero exit.
fn run_git(root: &Path, args: &[&str]) -> std::io::Result<()> {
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

/// The project as a git repository with one commit holding the toolchain pins
/// the planner reads. Input capture refuses an uncommitted tree.
fn write_project(scratch: &Scratch) -> std::io::Result<()> {
	scratch.write("rust-toolchain.toml", "[toolchain]\nchannel = \"nightly-2026-08-08\"\n")?;
	scratch.write(".github/workflows/ci.yml", "steps:\n      tool: nextest@0.9.146\n")?;
	scratch.write("crates/py/scripts/fetch-python.sh", "TAG=20260807\nVER=3.14.1\n")?;
	let root = scratch.project();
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

/// Operator settings for one REAPI destination, with the REAPI key read from
/// the environment.
fn settings(endpoint: &str) -> Result<ExecutionSettings> {
	let ctx = Ctx::new();
	SV_EXEC_REMOTE_ENDPOINT
		.set(&ctx, Str::new(endpoint))
		.map_err(|source| error(format!("sv_exec_remote_endpoint: {source:?}")))?;
	SV_EXEC_REMOTE_IMAGE
		.set(
			&ctx,
			Str::new_static(
				"image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			),
		)
		.map_err(|source| error(format!("sv_exec_remote_image: {source:?}")))?;
	SV_EXEC_REMOTE_CREDENTIAL
		.set(&ctx, Str::new(format!("env:{REAPI_KEY_VAR}")))
		.map_err(|source| error(format!("sv_exec_remote_credential: {source:?}")))?;
	SV_EXEC_ACCEPTED
		.set(&ctx, true)
		.map_err(|source| error(format!("sv_exec_accepted: {source:?}")))?;
	ExecutionSettings::generic(&ctx)
		.map_err(|source| error(format!("operator settings: {source:?}")))
}

/// The action the producer asks for: one package's tests through the pinned
/// `just`.
fn command() -> BuildCommand {
	BuildCommand {
		id:          ExecutionId::new_static("p9-recovery-lookup"),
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

/// Journals one approved network prompt for `subject` and returns its id: the
/// approval `remote_build` mints its proof from.
fn approved_ticket(session: &mut Session, subject: &str) -> Result<Str> {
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

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
	fs::create_dir_all(to).context("creating a destination directory")?;
	for entry in fs::read_dir(from).context("reading a source directory")? {
		let entry = entry.context("reading a directory entry")?;
		let name = entry.file_name();
		if name == "__pycache__" || name == "tests" {
			continue;
		}
		let target = to.join(&name);
		if entry.file_type().context("reading a file type")?.is_dir() {
			copy_tree(&entry.path(), &target)?;
		} else {
			fs::copy(entry.path(), &target).context("copying a file")?;
		}
	}
	Ok(())
}

/// Replaces the one occurrence of `from` in the file at `path`. Fails when the
/// shipped package no longer holds it exactly once, so a drift in the package
/// stops the proof instead of silently aiming it elsewhere.
fn replace_once(path: &Path, from: &str, to: &str) -> Result<()> {
	let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
	if text.matches(from).count() != 1 {
		return Err(error(format!(
			"{} no longer holds `{from}` exactly once; update this proof",
			path.display()
		)));
	}
	fs::write(path, text.replacen(from, to, 1))
		.with_context(|| format!("writing {}", path.display()))
}

/// Installs a copy of the shipped `extensions/buildbuddy` package under the
/// operator's user extension root, with its endpoint and its `env.net` scope
/// aimed at the stub on `port`.
fn install_package(operator: &OperatorHome, port: u16) -> Result<()> {
	let root = operator.extension_root().join(EXTENSION_ID);
	copy_tree(&Path::new(EXTENSIONS).join("buildbuddy"), &root)?;
	replace_once(
		&root.join("src/omp_buildbuddy/profile.py"),
		r#"ENDPOINT: str = "grpcs://app.buildbuddy.io""#,
		&format!(r#"ENDPOINT: str = "grpcs://127.0.0.1:{port}""#),
	)?;
	replace_once(
		&root.join("omp.toml"),
		r#""env.net" = ["app.buildbuddy.io:443"]"#,
		&format!(r#""env.net" = ["127.0.0.1:{port}"]"#),
	)
}

/// Persists the exact workspace grant an operator's confirmation produces for
/// `root`, in the grant file under the operator's data directory.
fn trust_workspace(operator: &OperatorHome, root: &Path) -> Result<()> {
	let inputs = inventory(root, operator.data_dir(), &InventoryBudget::default())
		.map_err(|source| error(format!("the workspace inputs: {source:?}")))?;
	let grant = WorkspaceTrustGrant::exact(
		root,
		*inputs.digest(),
		TrustChannel::Cli,
		GrantDuration::Persistent,
	)
	.map_err(|source| error(format!("the exact workspace grant: {source:?}")))?;
	let written = GrantsFile::persist_workspace_trust(
		&grants_path(operator.data_dir()),
		grant,
		&TrustDecision::Untrusted,
		&CanonicalHome::resolve(Some(operator.home())),
	)
	.map_err(|source| error(format!("persisting the workspace trust: {source:?}")))?;
	if written.is_ok() {
		Ok(())
	} else {
		Err(error(format!("the workspace grant was not accepted: {written:?}")))
	}
}

/// The control context `jobs attach` composes recovery under: the operator's
/// recovery operation when `configured`, and an operator rule that allows the
/// pinned `start` leaf when `allow_start`.
fn attach_ctx(configured: bool, allow_start: bool) -> Result<Arc<Ctx>> {
	let ctx = Ctx::new();
	if configured {
		SV_EXEC_RECOVERY_OPERATION
			.set(&ctx, Str::new_static(RECOVERY_OPERATION))
			.map_err(|source| error(format!("sv_exec_recovery_operation: {source:?}")))?;
	}
	if allow_start {
		ctx.set(
			"sv_tools_approval",
			ConValue::Kv(Kv(vec![(Str::new_static(START), ConValue::Str(Str::new_static("allow")))])),
			Origin::Host,
		)
		.map_err(|source| error(format!("sv_tools_approval: {source:?}")))?;
	}
	Ok(Arc::new(ctx))
}

/// The arguments `DeviceOperationLookup` sends for `key`.
fn lookup_args(key: &RecoveryKey) -> Value {
	json!({
		"invocation_id": key.id.as_str(),
		"action_digest_hash": key.action.hash.to_hex().as_str(),
		"action_digest_size": key.action.size,
		"instance": key.instance.as_str(),
	})
}

fn start_args() -> Value {
	json!({ "steps": [{ "run": "true" }] })
}

/// Calls `path` through the `InvokeDevice` frame on `client`, retrying while
/// the leaf is not mounted yet (the extension mounts its leaves when it
/// activates). Returns the last answer.
async fn invoke(
	client: &EnvClient,
	path: &str,
	args: &Value,
) -> Result<std::result::Result<DeviceResult, omp_env::ClientError>> {
	let mut answer = None;
	for _ in 0..40 {
		let request = InvokeDevice {
			invocation_id: format!(
				"p9-recovery-{}-{}",
				path.replace('/', "-"),
				INVOCATIONS.fetch_add(1, Ordering::SeqCst)
			),
			path: path.to_owned(),
			rev: "buildbuddy.1".to_owned(),
			deadline_ms: 0,
			args: Bytes::from(serde_json::to_vec(args)?),
			..InvokeDevice::default()
		};
		let outcome = within("invoke device", STEP_LIMIT, client.invoke_device(request)).await?;
		let mounted = !matches!(&outcome, Err(error) if format!("{error:?}").contains("NotFound"));
		answer = Some(outcome);
		if mounted {
			break;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	answer.ok_or_else(|| error("the device was never called"))
}

/// The hex action hash `key` names.
fn action_hash(key: &RecoveryKey) -> String {
	key.action.hash.to_hex().as_str().to_owned()
}

/// A job a crashed session left: journaled with its recovery key and its
/// submission marker, and no handle, because `Execute` never answered.
struct Crashed {
	job_id: String,
	key:    RecoveryKey,
}

/// What one recovery attempt did, observed around `recover_execution`.
struct Attempt {
	/// What `recover_execution` returned.
	outcome:           std::result::Result<JobRecord, ExecutionReattachError>,
	/// The job once its recovered run settled; `None` when nothing was
	/// recovered.
	settled:           Option<JobRecord>,
	/// The journal after `prepare_recovery`, before the backend was composed.
	journal_before:    Vec<u8>,
	/// The journal after the attempt (and the settlement, if any).
	journal_after:     Vec<u8>,
	/// `Execute` calls the fake had seen before the attempt.
	executions_before: usize,
	/// `Execute` calls the fake had seen after the attempt.
	executions_after:  usize,
	/// Whether `open_recovery` composed an Environment.
	composed:          bool,
	/// Whether `prepare_recovery` still accepts the job afterwards.
	recoverable_after: bool,
	/// The job's journaled execution state afterwards.
	state_after:       Option<ExecutionState>,
}

impl Attempt {
	/// Asserts what every refused recovery must leave: the journal byte for
	/// byte, the job unaccepted and attachable, and no second `Execute`.
	fn assert_unchanged(&self) {
		assert!(self.settled.is_none(), "a refused recovery settled the job");
		assert!(
			self.journal_after == self.journal_before,
			"a refused recovery changed the journal ({} bytes before, {} after)",
			self.journal_before.len(),
			self.journal_after.len()
		);
		assert!(self.recoverable_after, "the job can no longer be recovered");
		assert_eq!(self.state_after, Some(ExecutionState::SubmissionUnknown));
		assert_eq!(
			self.executions_after, self.executions_before,
			"a refused recovery executed the action"
		);
	}
}

/// One operator with the BuildBuddy extension installed and granted, one
/// project, and the two stub services.
struct Rig {
	tls:          Tls,
	stub:         BuildBuddy,
	reapi:        Reapi,
	settings:     ExecutionSettings,
	producer:     InProcessEnvHarness,
	root:         PathBuf,
	accounts:     Arc<StoredAccounts>,
	keys:         Arc<StoredKeys>,
	journal:      PathBuf,
	_journal_dir: tempfile::TempDir,
	// Declared last, so it is removed after every Environment above: the
	// extension is linked from it.
	operator:     OperatorHome,
	// A second project root for the full-grant session, with its own grant.
	second_root:  PathBuf,
	_second:      Scratch,
}

impl Rig {
	/// Installs the shipped package for an operator, grants it the operator's
	/// full BuildBuddy grant, trusts the workspace when `trusted`, and points
	/// `HOME` at the operator. `None` where a user extension's host cannot run.
	async fn new(lookup: Lookup, trusted: bool) -> Result<Option<Self>> {
		if !runs_user_extension_hosts("P9 recovery lookup")? {
			return Ok(None);
		}
		install_omp_binary_env().context("exposing the worker-capable host")?;
		let operator = OperatorHome::new()?;
		let tls = tls()?;
		let stub = buildbuddy(&tls, lookup).await?;
		install_package(&operator, stub.port)?;
		let scratch = Scratch::new()?;
		write_project(&scratch).context("writing the project")?;
		let root = scratch
			.project()
			.canonicalize()
			.context("the canonical project root")?;
		operator
			.grant_credential(&root, EXTENSION_ID, PROVIDER, &[&stub.origin()], &FULL_GRANT)
			.await
			.context("granting the credential through omp ext grant")?;
		if trusted {
			trust_workspace(&operator, &root)?;
		}
		// The full-grant session of the isolation test lives on its own project root:
		// the workspace authority lock is per canonical root, so two embedded
		// Environments cannot share one.
		let second = Scratch::new()?;
		write_project(&second).context("writing the second project")?;
		let second_root = second
			.project()
			.canonicalize()
			.context("the second canonical project root")?;
		operator
			.grant_credential(&second_root, EXTENSION_ID, PROVIDER, &[&stub.origin()], &FULL_GRANT)
			.await
			.context("granting the credential on the second root")?;
		if trusted {
			trust_workspace(&operator, &second_root)?;
		}
		let reapi = Reapi::default();
		let port = serve_reapi(reapi.clone()).await?;
		// SAFETY: nextest runs each test in its own process, and the variable is
		// set before anything reads it.
		unsafe { std::env::set_var(REAPI_KEY_VAR, "p9-recovery-reapi-key") };
		let settings = settings(&format!("grpc://127.0.0.1:{port}"))?;
		let producer = InProcessEnvHarness::spawn(scratch).await?;
		// `open_recovery` admits the operator's user layer from `HOME`, and the
		// workspace's trust is evaluated against it.
		// SAFETY: nextest runs each test in its own process, and the producer's
		// Environment, which read the real `HOME`, is already open.
		unsafe { std::env::set_var("HOME", operator.home()) };
		let journal_dir = tempfile::tempdir().context("the journal directory")?;
		let journal = journal_dir.path().join("recovery.oms");
		Ok(Some(Self {
			tls,
			stub,
			reapi,
			settings,
			producer,
			root,
			accounts: Arc::new(StoredAccounts::default()),
			keys: Arc::new(StoredKeys::default()),
			journal,
			_journal_dir: journal_dir,
			second_root,
			_second: second,
			operator,
		}))
	}

	/// Starts an approved job the way `remote_build` does, with the key the
	/// backend issued, waits until the fake received its `Execute`, and drops
	/// the session and the board as a crash.
	async fn crash_a_submission(&self) -> Result<Crashed> {
		let client = self.producer.client();
		let PreparedExecution { request, pins } = self
			.settings
			.prepare(client, &command())
			.await
			.map_err(|source| error(format!("planning the request: {source:?}")))?;
		let job_id = request.id.as_inner().to_string();
		let mut session = Session::create(&self.journal, ComponentRegistry::standard())
			.map_err(|source| error(format!("creating the session: {source:?}")))?;
		let board = JobBoard::new();
		let host = self.settings.endpoint_host().to_owned();
		let ticket = approved_ticket(&mut session, &host)?;
		let destination = serde_json::to_string(&self.settings.destination_identity())?;
		let authorized = AuthorizedExecution::from_session(
			&session,
			ticket.as_str(),
			"network",
			&host,
			Str::new(destination),
		)
		.map_err(|source| error(format!("minting the approval proof: {source:?}")))?;
		let credential = self
			.settings
			.credential(client, &self.root, &CancellationToken::new())
			.await
			.map_err(|source| error(format!("resolving the REAPI credential: {source:?}")))?;
		let composed = self
			.settings
			.connect(client.clone(), &pins, Some(credential), &[])
			.await
			.map_err(|source| error(format!("connecting the REAPI backend: {source:?}")))?;
		let key = composed
			.recovery_key(&request)
			.await
			.map_err(|source| error(format!("issuing the recovery key: {source:?}")))?
			.context("the REAPI backend issued no recovery key")?;
		board
			.start_execution(&mut session, authorized, composed, ExecutionSubmission {
				owner: omp_agent::ExecutionOwner::Session(Str::new_static("Main")),
				identity: Str::new_static(r#"{"recipe":"test-pkg","package":"omp-exec"}"#),
				request,
				recovery: Some(key.clone()),
			})
			.map_err(|source| error(format!("starting the execution job: {source:?}")))?;
		within("the fake REAPI server receiving Execute", STEP_LIMIT, async {
			while self.reapi.executions() == 0 {
				tokio::time::sleep(Duration::from_millis(20)).await;
			}
		})
		.await?;
		// The crash: the session goes away with its submission outstanding.
		drop(board);
		drop(session);
		Ok(Crashed { job_id, key })
	}

	/// Reopens the journal the crashed session left and settles its orphaned
	/// job, as `jobs attach` does before it resumes anything.
	fn reopen(&self) -> Result<(Session, JobBoard)> {
		let mut session = Session::open(&self.journal, ComponentRegistry::standard())
			.map_err(|source| error(format!("reopening the journal: {source:?}")))?;
		let board = JobBoard::new();
		board.rebuild(&session);
		board
			.poll(&mut session)
			.map_err(|source| error(format!("settling the orphaned job: {source:?}")))?;
		Ok((session, board))
	}

	/// `ResumeConnection::open_recovery` for `key` under `ctx`, with the
	/// operator's stored key placed through the stub-trusting client, as
	/// `jobs attach` passes it.
	async fn open_recovery(&self, key: &RecoveryKey, ctx: Arc<Ctx>) -> Result<ResumeConnection> {
		let placement = RecoveryPlacement::new(self.accounts.clone(), self.keys.clone())
			.with_client(self.tls.client.clone())
			.with_host_executable(omp_binary().context("resolving the worker-capable host")?);
		within(
			"open_recovery",
			STEP_LIMIT,
			ResumeConnection::open_recovery(
				&self.settings,
				key,
				ctx,
				&self.root,
				self.operator.data_dir(),
				&CancellationToken::new(),
				Some(&placement),
			),
		)
		.await?
		.map_err(|source| error(format!("opening the recovery connection: {source:?}")))
	}

	/// The project state directory an Environment composed for recovery would
	/// live in.
	fn state_dir(&self) -> Result<PathBuf> {
		omp_env::project_state::directory(self.operator.data_dir(), &self.root)
			.context("the project state directory")
	}

	/// Resumes the crashed job the way `jobs attach` does, under `ctx`.
	async fn attempt(
		&self,
		session: &mut Session,
		board: &JobBoard,
		crashed: &Crashed,
		ctx: Arc<Ctx>,
	) -> Result<Attempt> {
		let destination = self.settings.destination_identity();
		match board.prepare_reattach(session, &crashed.job_id, &destination) {
			Err(ExecutionReattachError::NotAccepted { .. }) => {},
			other => {
				return Err(error(format!(
					"the crashed job should be refused as unaccepted, got {other:?}"
				)));
			},
		}
		let recovery = board
			.prepare_recovery(session, &crashed.job_id, &destination)
			.map_err(|source| error(format!("preparing the recovery: {source:?}")))?;
		if *recovery.key() != crashed.key {
			return Err(error("the journal holds another recovery key than the producer issued"));
		}
		let journal_before = fs::read(&self.journal).context("reading the journal")?;
		let executions_before = self.reapi.executions();
		let connection = self.open_recovery(&crashed.key, ctx).await?;
		let composed = connection.environment().is_some();
		let outcome = within(
			"recover_execution",
			STEP_LIMIT,
			board.recover_execution(session, recovery, connection.backend().clone()),
		)
		.await?;
		let settled = match &outcome {
			Ok(record) => {
				let ids = [record.id.clone()];
				within(
					"the recovered job settling",
					STEP_LIMIT,
					board.wait(session, Some(ids.as_slice())),
				)
				.await?
				.map_err(|source| error(format!("settling the recovered job: {source:?}")))?
			},
			Err(_) => None,
		};
		let journal_after = fs::read(&self.journal).context("reading the journal")?;
		let recoverable_after = board
			.prepare_recovery(session, &crashed.job_id, &destination)
			.is_ok();
		let state_after = board
			.list()
			.iter()
			.find(|record| record.id.as_str() == crashed.job_id)
			.and_then(|record| record.execution_state);
		drop(connection);
		Ok(Attempt {
			outcome,
			settled,
			journal_before,
			journal_after,
			executions_before,
			executions_after: self.reapi.executions(),
			composed,
			recoverable_after,
			state_after,
		})
	}

	/// A second Environment for the same project holding the extension as the
	/// operator admitted it for ordinary delegated runs (the full grant), with
	/// the same stored key placed through the same client.
	async fn full_session(
		&self,
		ctx: Arc<Ctx>,
	) -> Result<(omp_envd::ProjectEnvironment, tempfile::TempDir)> {
		let admission = self.operator.admit(&self.second_root, EXTENSION_ID)?;
		let mut spec = admission.extension.spec;
		spec.host_executable = Some(omp_binary().context("resolving the worker-capable host")?);
		let state = tempfile::tempdir().context("the full session's state directory")?;
		let environment = within(
			"attaching the full-grant session",
			STEP_LIMIT,
			omp_envd::ProjectEnvironment::attach(
				&self.second_root,
				state.path(),
				omp_envd::AttachOptions {
					py_eval:            false,
					approval_mode:      None,
					trusted_extensions: vec![spec],
					contributed_values: Vec::new(),
					con:                ctx,
					bridges:            omp_envd::RegistryBridges {
						content: omp_envd::ActiveContentInputs {
							workspace_trust: WorkspaceTrust::Trusted,
							..omp_envd::ActiveContentInputs::default()
						},
						..omp_envd::RegistryBridges::default()
					},
					spawn_idle_timeout: Some(2),
					spawn_policy:       None,
				},
			),
		)
		.await?
		.map_err(|source| error(format!("attaching the full-grant session: {source:?}")))?;
		bind_placement_with_client(
			&environment.placement_authority(),
			state.path(),
			self.accounts.clone(),
			self.keys.clone(),
			Some(self.tls.client.clone()),
		);
		Ok((environment, state))
	}

	/// The operator's credential grants for the extension as admission reads
	/// them now.
	fn admitted_grants(&self, root: &Path) -> Result<String> {
		let admission = self.operator.admit(root, EXTENSION_ID)?;
		Ok(format!("{:?}", admission.extension.spec.credential_grants))
	}
}

// ---- Test 3: admission on a resume-shaped attach
// -----------------------------

/// The composition `open_recovery` builds for `jobs attach` has no approval
/// route and no operator rule, so the pinned `exec_buildbuddy/start` is refused
/// at admission and its body never runs: the stub sees nothing. The `lookup`
/// leaf is admitted, sends exactly one `GetExecution`, and the host places the
/// operator's key on it. The positive control for the refusal is the next
/// test, where an operator rule lets the same `start` run.
#[tokio::test]
async fn a_recovery_composition_refuses_start_and_admits_only_the_lookup() -> Result<()> {
	let Some(rig) = Rig::new(Lookup::One, true).await? else {
		return Ok(());
	};
	let crashed = rig.crash_a_submission().await?;
	let connection = rig
		.open_recovery(&crashed.key, attach_ctx(true, false)?)
		.await?;
	let environment = connection.environment().context(
		"open_recovery composed no Environment for a trusted workspace and one granted extension",
	)?;
	eprintln!("recovery composition fallback notice: {:?}", environment.fallback_notice);
	let client = environment.client();

	let started = invoke(client, START, &start_args()).await?;
	let refusal = format!("{started:?}");
	eprintln!("start on the recovery composition: {refusal}");
	assert!(started.is_err(), "`start` ran on the recovery composition: {refusal}");
	assert!(
		refusal.contains("requires an unavailable approval route"),
		"`start` was refused for another reason than the missing approval route: {refusal}"
	);
	assert_eq!(rig.stub.connections(), 0, "the stub was contacted while `start` was refused");
	assert_eq!(rig.keys.leases(), 0, "a key was leased for the refused `start`");

	let looked_up = invoke(client, LOOKUP, &lookup_args(&crashed.key))
		.await?
		.map_err(|source| error(format!("`lookup` was refused: {source:?}")))?;
	let reply: Value = serde_json::from_slice(&looked_up.result_json)?;
	let hash = action_hash(&crashed.key);
	assert_eq!(
		reply,
		json!({ "executions": [{
			"execution_id": operation_name(1, &hash),
			"invocation_id": crashed.key.id.as_str(),
			"action_digest_hash": hash,
		}] }),
		"the lookup leaf did not report the stub's one execution"
	);
	let seen = rig.stub.requests();
	assert_eq!(seen.len(), 1, "exactly one request reaches the stub: {seen:?}");
	assert!(
		first_line(&seen[0]).starts_with(&format!("POST {GET_EXECUTION} ")),
		"{}",
		first_line(&seen[0])
	);
	assert!(carries_the_key(&seen[0]), "the key was not placed on the lookup: {}", seen[0]);
	assert_eq!(rig.stub.connections(), 1);
	assert_eq!(rig.keys.leases(), 1, "the lookup leased the key once");
	assert!(
		!String::from_utf8_lossy(&looked_up.result_json).contains(KEY),
		"the key came back to the caller"
	);
	Ok(())
}

/// With an operator rule that allows `exec_buildbuddy/start`, the same leaf on
/// the recovery composition is admitted and its body runs, but egress refuses
/// `POST /api/v1/Run` for lack of a grant: the extension reports it was not
/// granted, no connection is opened and no key is leased. Control: a session
/// holding the operator's un-narrowed grant reaches the Run API with the key.
#[tokio::test]
async fn an_operator_allowed_start_runs_but_egress_refuses_the_run_api() -> Result<()> {
	let Some(rig) = Rig::new(Lookup::One, true).await? else {
		return Ok(());
	};
	let crashed = rig.crash_a_submission().await?;
	let connection = rig
		.open_recovery(&crashed.key, attach_ctx(true, true)?)
		.await?;
	let environment = connection
		.environment()
		.context("open_recovery composed no Environment")?;
	let started = invoke(environment.client(), START, &start_args()).await?;
	let text = format!("{started:?}");
	eprintln!("operator-allowed start on the recovery composition: {text}");
	assert!(
		text.contains(NOT_GRANTED),
		"`start` should run and be refused at egress for lack of a grant: {text}"
	);
	assert!(rig.stub.posts_to(RUN).is_empty(), "the Run API received a request");
	assert_eq!(rig.stub.connections(), 0, "a connection was opened for the refused request");
	assert_eq!(rig.keys.leases(), 0, "a key was leased for the refused request");
	drop(connection);

	let (full, _state) = rig.full_session(attach_ctx(false, true)?).await?;
	let ran = invoke(full.client(), START, &start_args())
		.await?
		.map_err(|source| error(format!("the full-grant session's `start` failed: {source:?}")))?;
	let reply: Value = serde_json::from_slice(&ran.result_json)?;
	assert_eq!(reply["operation"], RUN_INVOCATION, "the full-grant `start` did not run: {reply}");
	let runs = rig.stub.posts_to(RUN);
	assert_eq!(runs.len(), 1, "the full grant reaches the Run API once");
	assert!(carries_the_key(&runs[0]), "the key was not placed on the Run API: {}", runs[0]);
	Ok(())
}

// ---- Test 4: end to end through `jobs attach`'s resume
// -----------------------

/// Exactly one matching execution: recovery sends one `GetExecution` with the
/// key's invocation id and action hash and the placed key, never `Execute`s
/// and never reaches the Run API, watches the operation the stub named, and
/// the job settles.
#[tokio::test]
async fn recovery_finds_the_one_matching_execution_without_executing() -> Result<()> {
	let Some(rig) = Rig::new(Lookup::One, true).await? else {
		return Ok(());
	};
	let crashed = rig.crash_a_submission().await?;
	let (mut session, board) = rig.reopen()?;
	let attempt = rig
		.attempt(&mut session, &board, &crashed, attach_ctx(true, false)?)
		.await?;
	let record = attempt
		.outcome
		.as_ref()
		.map_err(|source| error(format!("the recovery failed: {source:?}")))?;
	assert_eq!(record.id.as_str(), crashed.job_id);
	assert!(attempt.composed, "open_recovery composed no Environment");
	let settled = attempt
		.settled
		.as_ref()
		.context("the recovered job left the session before it settled")?;
	assert_eq!(settled.status.as_str(), "completed", "the recovered job did not complete");

	let hash = action_hash(&crashed.key);
	let lookups = rig.stub.posts_to(GET_EXECUTION);
	assert_eq!(lookups.len(), 1, "recovery sends exactly one GetExecution");
	assert!(carries_the_key(&lookups[0]), "the key was not placed on the lookup");
	assert_eq!(
		body_of(&lookups[0]),
		Some(json!({ "executionLookup": {
			"invocationId": crashed.key.id.as_str(),
			"actionDigestHash": hash,
		} })),
		"the lookup named another invocation or action"
	);
	assert!(rig.stub.posts_to(RUN).is_empty(), "the Run API received a request");
	assert_eq!(rig.stub.requests().len(), 1, "the stub received more than the lookup");
	assert_eq!(attempt.executions_before, 1, "the producer's one Execute");
	assert_eq!(attempt.executions_after, 1, "recovery executed the action again");
	assert_eq!(
		rig.reapi.waits(),
		vec![operation_name(1, &hash)],
		"recovery watched another operation"
	);
	Ok(())
}

/// Resumes a crashed job under `lookup`, with the recovery operation set when
/// `configured`. `None` where a user extension's host cannot run.
async fn refused(lookup: Lookup, configured: bool) -> Result<Option<(Rig, Attempt)>> {
	let Some(rig) = Rig::new(lookup, true).await? else {
		return Ok(None);
	};
	let crashed = rig.crash_a_submission().await?;
	let (mut session, board) = rig.reopen()?;
	let attempt = rig
		.attempt(&mut session, &board, &crashed, attach_ctx(configured, false)?)
		.await?;
	Ok(Some((rig, attempt)))
}

/// The lookup reached the stub once, with the key, and nothing else did.
fn assert_one_lookup(rig: &Rig) {
	let lookups = rig.stub.posts_to(GET_EXECUTION);
	assert_eq!(lookups.len(), 1, "recovery sends exactly one GetExecution");
	assert!(carries_the_key(&lookups[0]), "the key was not placed on the lookup");
	assert_eq!(rig.stub.requests().len(), 1, "the stub received more than the lookup");
	assert!(rig.stub.posts_to(RUN).is_empty(), "the Run API received a request");
	assert!(rig.reapi.waits().is_empty(), "a refused recovery watched an operation");
}

/// No matching execution: `NotFound`, the journal unchanged and the job still
/// attachable.
#[tokio::test]
async fn recovery_with_no_match_leaves_the_job_attachable() -> Result<()> {
	let Some((rig, attempt)) = refused(Lookup::Nothing, true).await? else {
		return Ok(());
	};
	assert!(
		matches!(attempt.outcome, Err(ExecutionReattachError::Recover(RecoverError::NotFound))),
		"{:?}",
		attempt.outcome
	);
	attempt.assert_unchanged();
	assert_one_lookup(&rig);
	Ok(())
}

/// Two matching executions: `Ambiguous`, nothing chosen, the journal unchanged
/// and the job still attachable.
#[tokio::test]
async fn recovery_with_two_matches_leaves_the_job_attachable() -> Result<()> {
	let Some((rig, attempt)) = refused(Lookup::Two, true).await? else {
		return Ok(());
	};
	assert!(
		matches!(
			attempt.outcome,
			Err(ExecutionReattachError::Recover(RecoverError::Ambiguous { candidates: 2 }))
		),
		"{:?}",
		attempt.outcome
	);
	attempt.assert_unchanged();
	assert_one_lookup(&rig);
	Ok(())
}

/// An HTTP 500 from BuildBuddy: a lookup error, never read as "not found"; the
/// journal unchanged and the job still attachable.
#[tokio::test]
async fn recovery_after_a_server_error_leaves_the_job_attachable() -> Result<()> {
	let Some((rig, attempt)) = refused(Lookup::Fails, true).await? else {
		return Ok(());
	};
	assert!(
		matches!(attempt.outcome, Err(ExecutionReattachError::Recover(RecoverError::Lookup(_)))),
		"{:?}",
		attempt.outcome
	);
	attempt.assert_unchanged();
	assert_one_lookup(&rig);
	Ok(())
}

/// The setting unset: `Unavailable`, with no Environment and so no extension
/// host, no account read and no key leased, though a placement was offered,
/// and nothing sent to the stub. The journal is unchanged and the job still
/// attachable.
#[tokio::test]
async fn recovery_without_the_setting_composes_nothing() -> Result<()> {
	let Some((rig, attempt)) = refused(Lookup::One, false).await? else {
		return Ok(());
	};
	assert!(
		matches!(attempt.outcome, Err(ExecutionReattachError::Recover(RecoverError::Unavailable))),
		"{:?}",
		attempt.outcome
	);
	attempt.assert_unchanged();
	assert!(!attempt.composed, "an Environment was composed with the setting unset");
	assert!(
		!rig.state_dir()?.exists(),
		"a project state directory was created, so an Environment was started"
	);
	assert_eq!(rig.accounts.reads.load(Ordering::SeqCst), 0, "the stored accounts were read");
	assert_eq!(rig.keys.leases(), 0, "a key was leased");
	assert!(
		!rig
			.operator
			.data_dir()
			.join("placement-audit.jsonl")
			.exists(),
		"a placement was audited"
	);
	assert_eq!(rig.stub.connections(), 0, "the stub was contacted");
	assert!(rig.reapi.waits().is_empty());
	Ok(())
}

// ---- Test 5: isolation from a full-grant session
// -----------------------------

/// While a second session of the same extension holds the operator's full
/// grant against the same stub, the narrowed recovery composition cannot place
/// on the Run API and the full session still can, before and after; the
/// narrowed composition still places its one lookup. Narrowing one does not
/// change the other's grants, live or as admission reads them again.
///
/// Both sessions are embedded Environments in this process (see the module
/// documentation), not two sessions of one owner daemon.
#[tokio::test]
async fn narrowing_a_recovery_composition_leaves_a_full_grant_session_untouched() -> Result<()> {
	let Some(rig) = Rig::new(Lookup::One, true).await? else {
		return Ok(());
	};
	let crashed = rig.crash_a_submission().await?;
	let granted = rig.admitted_grants(&rig.root)?;
	let full_granted = rig.admitted_grants(&rig.second_root)?;
	let (full, _state) = rig.full_session(attach_ctx(false, true)?).await?;
	let connection = rig
		.open_recovery(&crashed.key, attach_ctx(true, true)?)
		.await?;
	let narrowed = connection
		.environment()
		.context("open_recovery composed no Environment")?
		.client();

	let ran = invoke(full.client(), START, &start_args())
		.await?
		.map_err(|source| error(format!("the full-grant `start` failed: {source:?}")))?;
	assert_eq!(serde_json::from_slice::<Value>(&ran.result_json)?["operation"], RUN_INVOCATION);
	assert_eq!(rig.stub.posts_to(RUN).len(), 1, "the full grant reaches the Run API");

	let refused = format!("{:?}", invoke(narrowed, START, &start_args()).await?);
	assert!(
		refused.contains(NOT_GRANTED),
		"the narrowed `start` was not refused at egress: {refused}"
	);
	assert_eq!(rig.stub.posts_to(RUN).len(), 1, "the narrowed composition reached the Run API");

	invoke(narrowed, LOOKUP, &lookup_args(&crashed.key))
		.await?
		.map_err(|source| error(format!("the narrowed `lookup` failed: {source:?}")))?;
	assert_eq!(rig.stub.posts_to(GET_EXECUTION).len(), 1, "the narrowed lookup was not sent");

	let again = invoke(full.client(), START, &start_args())
		.await?
		.map_err(|source| error(format!("the full-grant `start` failed afterwards: {source:?}")))?;
	assert_eq!(serde_json::from_slice::<Value>(&again.result_json)?["operation"], RUN_INVOCATION);
	assert_eq!(rig.stub.posts_to(RUN).len(), 2, "the full grant no longer reaches the Run API");
	invoke(full.client(), LOOKUP, &lookup_args(&crashed.key))
		.await?
		.map_err(|source| error(format!("the full-grant `lookup` failed: {source:?}")))?;
	assert_eq!(rig.stub.posts_to(GET_EXECUTION).len(), 2);

	let requests = rig.stub.requests();
	assert_eq!(requests.len(), 4, "{requests:?}");
	assert!(
		requests.iter().all(|request| carries_the_key(request)),
		"a request went out without the key"
	);
	assert_eq!(
		rig.admitted_grants(&rig.root)?,
		granted,
		"narrowing changed the operator's admitted grants"
	);
	assert_eq!(
		rig.admitted_grants(&rig.second_root)?,
		full_granted,
		"narrowing changed the full-grant session's admitted grants"
	);
	Ok(())
}

// ---- Test 6: untrusted workspace
// ---------------------------------------------

/// With the recovery operation set but the workspace not trusted,
/// `open_recovery` composes no extension (no Environment, so no extension
/// host) and `recover` reports `Unavailable`: nothing reaches the stub, no key
/// is leased, the journal is unchanged and the job stays attachable. Control:
/// trusting the workspace is the only change, and the same attach then
/// recovers the job.
#[tokio::test]
async fn an_untrusted_workspace_composes_no_lookup_until_it_is_trusted() -> Result<()> {
	let Some(rig) = Rig::new(Lookup::One, false).await? else {
		return Ok(());
	};
	let crashed = rig.crash_a_submission().await?;
	let (mut session, board) = rig.reopen()?;
	let untrusted = rig
		.attempt(&mut session, &board, &crashed, attach_ctx(true, false)?)
		.await?;
	assert!(
		matches!(untrusted.outcome, Err(ExecutionReattachError::Recover(RecoverError::Unavailable))),
		"{:?}",
		untrusted.outcome
	);
	untrusted.assert_unchanged();
	assert!(!untrusted.composed, "an Environment was composed for an untrusted workspace");
	assert!(
		!rig.state_dir()?.exists(),
		"a project state directory was created, so an Environment was started"
	);
	assert_eq!(rig.stub.connections(), 0, "the stub was contacted");
	assert_eq!(rig.keys.leases(), 0, "a key was leased");

	trust_workspace(&rig.operator, &rig.root)?;
	let trusted = rig
		.attempt(&mut session, &board, &crashed, attach_ctx(true, false)?)
		.await?;
	trusted
		.outcome
		.as_ref()
		.map_err(|source| error(format!("the trusted recovery failed: {source:?}")))?;
	let settled = trusted
		.settled
		.as_ref()
		.context("the recovered job left the session before it settled")?;
	assert_eq!(settled.status.as_str(), "completed");
	assert_eq!(rig.stub.posts_to(GET_EXECUTION).len(), 1);
	assert_eq!(trusted.executions_after, 1, "recovery executed the action again");
	Ok(())
}
