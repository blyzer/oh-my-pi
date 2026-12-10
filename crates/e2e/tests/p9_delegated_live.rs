#![cfg(unix)]

//! P9 live: the delegated execution backend runs one real `BuildBuddy` job
//! through the production route (ADR 0081, S3).
//!
//! Everything but the network is production code. The real
//! `extensions/buildbuddy` package is installed as a user extension, the
//! operator's credential grant is written by the shipped `omp ext grant`, the
//! driver admits the extension, and `DelegatedBackend` calls
//! `exec_buildbuddy/start`, `exec_buildbuddy/poll` and
//! `exec_buildbuddy/get_log` through the `InvokeDevice` frame. The only
//! stand-in is the credential store: the host-held key is the
//! `BUILDBUDDY_API_KEY` variable, leased to the placement authority, so the
//! host places the header at egress and the extension never holds the key
//! (ADR 0075).
//!
//! It spends `BuildBuddy` runner time, so it is `#[ignore]`d and runs only when
//! `LIVE_DELEGATED_TESTS=1`. `just remote-live-delegated` runs it on a
//! `BuildBuddy` Linux runner (Bubblewrap). One run submits one `echo` step.
//!
//! The test never prints the key and fails if the key appears in the run's
//! log or in the placement audit.

use std::{
	fs,
	path::{Path, PathBuf},
	sync::Arc,
	time::{Duration, Instant},
};

use async_trait::async_trait;
use omp_ai::{
	auth::{CredentialError, CredentialLease, LeaseMeta},
	id::{AccountId, PrincipalId},
};
use omp_catalog::{AuthSpecId, ProviderId};
use omp_core::{SecretString, Str, sf};
use omp_driver::delegated_backend::{DelegateParent, DelegatedBackend};
use omp_e2e::{
	Context as _, Result, error,
	support::{
		AllowAdmission, InProcessEnvHarness, OperatorHome, Scratch, runs_user_extension_hosts, within,
	},
};
use omp_env::EnvClient;
use omp_envd::placement::{JsonlPlacementAudit, PlacementBinding, PlacementCredentials};
use omp_exec::{
	BackendId, CancelOutcome, Eligibility, ExecutionBackend, ExecutionEvent, ExecutionId,
	ExecutionRequest, ExecutionRun, Intent, NeedSet, OutputSpec, Platform, PlatformRequirement,
	ReattachContext, ResourceRequirements, ToolchainId,
};
use omp_proto::env::v1 as pb;
use parking_lot::Mutex;

const EXTENSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const EXTENSION_ID: &str = "omp.buildbuddy";
const ORIGIN: &str = "https://app.buildbuddy.io";
const STEP_LIMIT: Duration = Duration::from_secs(60);
/// The whole run, after which the test cancels and fails.
const RUN_LIMIT: Duration = Duration::from_secs(240);
const POLL_PACE: Duration = Duration::from_secs(3);
const MAX_APPROVALS: usize = 4;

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

/// The host's stored key for `buildbuddy`, standing in for the credential
/// store: the extension never receives it.
struct HostKey {
	key: String,
}

#[async_trait]
impl PlacementCredentials for HostKey {
	async fn lease(
		&self,
		_provider: &ProviderId,
		_spec: &AuthSpecId,
	) -> Result<CredentialLease, CredentialError> {
		Ok(CredentialLease::api_key(
			LeaseMeta {
				account:    AccountId::from(sf!("buildbuddy:live")),
				principal:  PrincipalId::from("live"),
				generation: 1,
				expires_at: None,
			},
			SecretString::from(self.key.clone()),
		))
	}
}

fn decision(approved: bool) -> pb::ApprovalDecision {
	pb::ApprovalDecision {
		approved,
		scope: "once".to_owned(),
		source: "user".to_owned(),
		..pb::ApprovalDecision::default()
	}
}

fn request() -> ExecutionRequest {
	ExecutionRequest {
		id:          ExecutionId::new_static("adr0081-s3-live"),
		intent:      Intent::Test,
		argv:        Arc::new([Str::new_static("echo"), Str::new_static("omp-adr0081-s3-live-ok")]),
		cwd:         Str::empty(),
		env:         Arc::new([]),
		inputs:      None,
		outputs:     OutputSpec::Logs,
		toolchain:   ToolchainId::new_static("live"),
		caches:      Arc::new([]),
		platform:    PlatformRequirement {
			os:            Platform::LINUX_X86_64.os,
			arch:          Platform::LINUX_X86_64.arch,
			needs_network: false,
			needs:         NeedSet::new(),
		},
		requirement: Default::default(),
		resources:   ResourceRequirements::default(),
		eligibility: Eligibility::RemotePreferred,
		timeout:     Duration::from_secs(120),
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: spends BuildBuddy runner time; run with `just remote-live-delegated`"]
async fn delegated_backend_runs_one_real_buildbuddy_job() -> Result<()> {
	if std::env::var("LIVE_DELEGATED_TESTS").as_deref() != Ok("1") {
		return Err(error("set LIVE_DELEGATED_TESTS=1: this test spends BuildBuddy runner time"));
	}
	let key = std::env::var("BUILDBUDDY_API_KEY")
		.ok()
		.filter(|key| !key.is_empty())
		.context("BUILDBUDDY_API_KEY is not set")?;
	if !runs_user_extension_hosts("P9 delegated live")? {
		return Err(error("a user extension's host cannot run here, so there is no live proof"));
	}

	// The shipped extension, admitted under the operator's real grant.
	let operator = OperatorHome::new()?;
	let scratch = Scratch::new()?;
	let project = scratch.project().to_path_buf();
	let root: PathBuf = operator.extension_root().join(EXTENSION_ID);
	copy_tree(&Path::new(EXTENSIONS).join("buildbuddy"), &root)?;
	operator
		.grant_credential(&project, EXTENSION_ID, "buildbuddy", &[ORIGIN], &[
			"POST /api/v1/Run",
			"POST /api/v1/GetInvocation",
			"POST /api/v1/GetLog",
		])
		.await
		.context("granting the credential through omp ext grant")?;
	let admission = operator.admit(&project, EXTENSION_ID)?;
	assert_eq!(
		admission.extension.spec.credential_grants.providers(),
		vec![sf!("buildbuddy")],
		"admission must turn the operator's record into the extension's credential grant"
	);
	let harness =
		InProcessEnvHarness::spawn_with_admitted_extension(scratch, &admission.extension).await?;
	let audit_path = operator.home().join("placement-audit.jsonl");
	harness
		.server()
		.placement_authority()
		.bind(PlacementBinding {
			credentials: Arc::new(HostKey { key: key.clone() }),
			audit:       Arc::new(JsonlPlacementAudit::new(audit_path.clone())),
			client:      None,
		})
		.map_err(|_| error("the placement authority was already bound"))?;

	// A client that advertises the approval relay: `exec_buildbuddy/start` prompts
	// in every mode, and the owner authorised this one run.
	let server = Arc::clone(harness.server());
	let (client, transport) = EnvClient::in_process(64);
	client.set_admitter(AllowAdmission);
	let serving = tokio::spawn(Box::pin(async move { server.serve_in_process(transport).await }));
	client
		.hello(pb::ClientHello {
			client: "delegated-live".to_owned(),
			schema_rev: omp_proto::SCHEMA_REV,
			capabilities: vec![omp_env::APPROVAL_RELAY_CAPABILITY.to_owned()],
			..pb::ClientHello::default()
		})
		.await
		.map_err(|source| error(format!("relay hello: {source}")))?;
	let asked: Arc<Mutex<Vec<String>>> = Arc::default();
	let relay = {
		let (queries, answerer, asked) = (client.approval_queries(), client.clone(), asked.clone());
		tokio::spawn(async move {
			while let Ok(event) = queries.recv_async().await {
				if let omp_env::ApprovalQueryEvent::Requested { request_id, query } = event {
					let approve = {
						let mut list = asked.lock();
						let approve = list.len() < MAX_APPROVALS;
						list.push(format!("{query:?}").chars().take(240).collect());
						approve
					};
					let _ = answerer
						.answer_approval(request_id, query.query_id, decision(approve))
						.await;
				}
			}
		})
	};

	// 1. `exec_buildbuddy/describe`: static data, no network.
	let describe = within(
		"exec_buildbuddy/describe",
		STEP_LIMIT,
		client.invoke_device(pb::InvokeDevice {
			invocation_id: "live-describe".to_owned(),
			path: "exec_buildbuddy/describe".to_owned(),
			rev: "buildbuddy.1".to_owned(),
			deadline_ms: 30_000,
			args: bytes::Bytes::from_static(b"{}"),
			..pb::InvokeDevice::default()
		}),
	)
	.await?
	.map_err(|source| error(format!("exec_buildbuddy/describe failed: {source}")))?;
	println!("LIVE describe: {}", String::from_utf8_lossy(&describe.result_json));

	// 2. The backend: start, then poll and get_log until it settles.
	let parent = DelegateParent::new("buildbuddy", 1);
	let backend =
		DelegatedBackend::new(client.clone(), BackendId::new_static("remote-delegated"), &parent);
	let started = Instant::now();
	let run = within("exec_buildbuddy/start", STEP_LIMIT, backend.start(request()))
		.await?
		.map_err(|source| error(format!("exec_buildbuddy/start failed: {source}")))?;
	let handle = run.detach();
	let invocation = handle.operation.to_string();
	println!("LIVE invocation: {invocation}");
	println!("LIVE invocation link: {ORIGIN}/invocation/{invocation}");
	let mut run = backend
		.reattach(handle, ReattachContext {
			outputs:            OutputSpec::Logs,
			remaining_deadline: RUN_LIMIT,
		})
		.await
		.map_err(|source| error(format!("reattach to the started run failed: {source}")))?;

	let mut log = String::new();
	let mut events = 0_u32;
	let mut settled = None;
	while started.elapsed() < RUN_LIMIT {
		let event = within("poll", STEP_LIMIT, run.next_event()).await?;
		events += 1;
		match event {
			Some(ExecutionEvent::Settled(result)) => {
				settled = Some(result);
				break;
			},
			Some(ExecutionEvent::Output(frame)) => {
				log.push_str(&String::from_utf8_lossy(&frame.bytes));
			},
			Some(_) => {},
			None => break,
		}
		tokio::time::sleep(POLL_PACE).await;
	}
	let elapsed = started.elapsed();
	// `exec_buildbuddy/cancel` through the route, before the relay stops. The
	// extension has no REST cancel, so it replies `unsupported`, which the driver
	// maps to `CancelOutcome::Unsupported`.
	let cancel = run.cancel().await;
	println!(
		"LIVE exec_buildbuddy/cancel: {cancel:?} (settled before cancel: {})",
		settled.is_some()
	);
	relay.abort();
	serving.abort();

	println!("LIVE elapsed: {elapsed:?} over {events} poll events");
	println!("LIVE approvals asked: {:#?}", asked.lock());
	println!("LIVE log ({} bytes):\n{log}", log.len());
	println!("LIVE settled: {settled:?}");
	let audit = fs::read_to_string(&audit_path).unwrap_or_default();
	println!("LIVE placement audit rows: {}", audit.lines().count());

	// The key never reaches the extension, the log or the audit.
	assert!(!log.contains(&key), "the run's log holds the key");
	assert!(!audit.contains(&key), "the placement audit holds the key");
	assert!(audit.contains("credential_placed"), "no placement was audited: {audit}");
	assert!(
		asked
			.lock()
			.iter()
			.any(|line| line.contains("exec_buildbuddy/start")),
		"exec_buildbuddy/start did not ask before it ran"
	);
	// The job's own stdout reached the log: `get_log` read the real reply (ADR 0081
	// S3 fix).
	assert!(log.contains("omp-adr0081-s3-live-ok"), "the run's log lacks the echo line: {log:?}");
	assert_eq!(
		cancel,
		CancelOutcome::Unsupported,
		"exec_buildbuddy/cancel must reach the extension and map its reply"
	);
	let result = settled
		.ok_or_else(|| error(format!("the run did not settle within {RUN_LIMIT:?}")))?
		.map_err(|source| error(format!("the run settled with an error: {source}")))?;
	assert!(result.outcome.is_success(), "the job did not succeed: {:?}", result.outcome);
	Ok(())
}
