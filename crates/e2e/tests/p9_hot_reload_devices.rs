#![cfg(unix)]

//! ADR 0075 S6 item (1): a hot reload keeps an extension's dynamic device
//! mounted and its operator credential grant on the DATA connection.
//!
//! The production path end to end, as in `p9_credential_placement`: the
//! operator's grant is written with `omp ext grant`, admission turns it into
//! the extension's `credential_grants`, and an in-process Environment runs the
//! extension host under its sandbox. The extension mounts one dynamic device
//! leaf when the Environment opens (`extension_activate`).
//!
//! The proof runs in order:
//! 1. before any reload, the device answers and a placed request reaches the
//!    loopback endpoint with the key (a positive control: the check after the
//!    reload means nothing without it);
//! 2. `EnvServer::reload_extension` replaces the extension host with a new
//!    generation;
//! 3. after the reload the device is mounted again, and the same request is
//!    placed from the new host's DATA connection, with the key the operator
//!    granted and never in the extension's hands.
//!
//! Skips on hosts without a user-extension sandbox (Seatbelt on macOS,
//! Bubblewrap on Linux); fails where that backend is unavailable.

use std::{
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use omp_ai::{
	auth::{CredentialError, CredentialLease, LeaseMeta},
	id::{AccountId, PrincipalId},
};
use omp_catalog::{AuthSpecId, ProviderId};
use omp_core::{EnvPath, SecretString, Str, sf};
use omp_e2e::{
	Context as _, Result, error,
	support::{InProcessEnvHarness, OperatorHome, Scratch, runs_user_extension_hosts, within},
};
use omp_env::{EnvClient, ExecEvent, InvocationEvent};
use omp_envd::placement::{JsonlPlacementAudit, PlacementBinding, PlacementCredentials};
use omp_proto::env::v1::{ExecRequest, InvokeTool, OpenSessionRequest, Script};
use omp_tool::CallOutcome;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
	io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
	net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, rustls};
use url::Url;

const EXTENSION: &str = "reloadproof";
const KEY: &str = "bb-e2e-key-0123456789abcdef";
const STEP_LIMIT: Duration = Duration::from_secs(60);

const SOURCE: &str = r#"
import os

import omp
from omp.devices import Effects, FetchEffects, MountSpec

URL = "__URL__"
KEY = "__KEY__"
PROBE = omp.devices.parent("probe_host", family="probe", rev=1, place="host")


async def ping(**_args):
    return {"answer": "pong"}


@omp.hook("extension_activate")
async def mount_probe(_event: omp.ExtensionActivateEvent, _ctx: omp.Context) -> None:
    await PROBE.mount_many(
        MountSpec(
            subpath="ping",
            body=ping,
            schema={"type": "object", "additionalProperties": True},
            summary="Answers pong from the extension",
        )
    )


@omp.tool("place", rev=1, effects=Effects(fetch=FetchEffects(credentials=True)))
async def place():
    try:
        response = await omp.env.http_post(
            URL, body=b"payload", credential="buildbuddy", redirects=0
        )
    except omp.env.PlacementUnavailable as refused:
        return {"parts": [], "details": {"outcome": "refused", "reason": str(refused)}}
    return {
        "parts": [],
        "details": {
            "outcome": "sent",
            "status": response.status,
            "body": response.body.decode(),
            "key_in_headers": KEY in repr(dict(response.headers)),
            "key_in_environment": any(KEY in value for value in os.environ.values()),
        },
    }
"#;

fn manifest() -> String {
	format!(
		r#"id = "{EXTENSION}"
version = "0.1.0"
omp_api = 1
entry = "{EXTENSION}"
capabilities = ["env.net"]

[[declarations]]
id = "place"
kind = "soft"
module = "{EXTENSION}"
key = "place@{EXTENSION}.1"
trigger = "lazy"
api = 1
failure = "fault"

[[declarations]]
id = "probe_host"
kind = "soft"
module = "{EXTENSION}"
key = "probe_host@{EXTENSION}.1"
trigger = "lazy"
api = 1
failure = "fail-closed"

[[declarations]]
id = "mount_probe"
kind = "hook"
module = "{EXTENSION}"
key = "extension_activate/observe"
trigger = "lazy"
api = 1
failure = "fail-open"
"#
	)
}

/// The loopback TLS seam: a self-signed certificate for `127.0.0.1`, trusted
/// by the client the host places requests with and used by the fake endpoint.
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

struct Endpoint {
	port:     u16,
	accepted: Arc<AtomicUsize>,
	requests: Arc<Mutex<Vec<String>>>,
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

/// A fake authenticated endpoint that answers `accepted` and never echoes a
/// request header, as an endpoint must not for a grant to be given (D10).
async fn endpoint(tls: &Tls) -> Result<Endpoint> {
	let listener = TcpListener::bind(("127.0.0.1", 0))
		.await
		.context("bind endpoint")?;
	let port = listener.local_addr().context("endpoint address")?.port();
	let accepted = Arc::new(AtomicUsize::new(0));
	let requests = Arc::new(Mutex::new(Vec::new()));
	let (acceptor, count, log) =
		(tls.acceptor.clone(), Arc::clone(&accepted), Arc::clone(&requests));
	tokio::spawn(async move {
		while let Ok((tcp, _)) = listener.accept().await {
			count.fetch_add(1, Ordering::SeqCst);
			let (acceptor, log) = (acceptor.clone(), Arc::clone(&log));
			tokio::spawn(async move {
				let Ok(mut stream) = acceptor.accept(tcp).await else {
					return;
				};
				let request = read_request(&mut stream).await;
				log.lock().push(request);
				let body = "accepted";
				let response = format!(
					"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
					body.len()
				);
				let _ = stream.write_all(response.as_bytes()).await;
				let _ = stream.shutdown().await;
			});
		}
	});
	Ok(Endpoint { port, accepted, requests })
}

/// The host's stored key for `buildbuddy`, standing in for the credential
/// store: the extension never receives it.
struct StoredKey;

#[async_trait]
impl PlacementCredentials for StoredKey {
	async fn lease(
		&self,
		_provider: &ProviderId,
		_spec: &AuthSpecId,
	) -> Result<CredentialLease, CredentialError> {
		Ok(CredentialLease::api_key(
			LeaseMeta {
				account:    AccountId::from(sf!("buildbuddy:e2e")),
				principal:  PrincipalId::from("e2e"),
				generation: 1,
				expires_at: None,
			},
			SecretString::from(KEY.to_owned()),
		))
	}
}

fn find_outcome(value: &Value) -> Option<Value> {
	match value {
		Value::Object(map) if map.contains_key("outcome") => Some(value.clone()),
		Value::Object(map) => map.values().find_map(find_outcome),
		Value::Array(items) => items.iter().find_map(find_outcome),
		Value::String(text) => serde_json::from_str::<Value>(text)
			.ok()
			.and_then(|parsed| find_outcome(&parsed)),
		_ => None,
	}
}

/// Runs the `place` tool under `invocation_id` and returns its outcome.
async fn place_request(client: &EnvClient, invocation_id: &str) -> Result<Value> {
	let mut invocation = within(
		"open extension invocation",
		STEP_LIMIT,
		client.invoke(InvokeTool {
			invocation_id: invocation_id.to_owned(),
			name: "place".to_owned(),
			rev: format!("{EXTENSION}.1"),
			..InvokeTool::default()
		}),
	)
	.await??;
	match within("extension acceptance", STEP_LIMIT, invocation.next_event()).await?? {
		Some(InvocationEvent::Accepted(_)) => {},
		other => return Err(error(format!("expected extension acceptance, got {other:?}"))),
	}
	within(
		"commit extension arguments",
		STEP_LIMIT,
		invocation.commit_args(
			Bytes::from(serde_json::to_vec(&json!({}))?),
			Bytes::from(format!("{invocation_id}-token")),
			1000,
			None,
		),
	)
	.await??;
	let payload = loop {
		match within("extension verdict", STEP_LIMIT, invocation.next_event()).await?? {
			Some(InvocationEvent::Verdict(verdict)) => {
				let outcome: CallOutcome<Value, Value> = serde_json::from_slice(&verdict.json)?;
				match outcome {
					CallOutcome::Ok(value) => break value,
					other => return Err(error(format!("extension tool returned {other:?}"))),
				}
			},
			Some(InvocationEvent::Update(_)) => {},
			Some(other) => return Err(error(format!("unexpected extension event {other:?}"))),
			None => return Err(error("extension invocation closed before its verdict")),
		}
	};
	find_outcome(&payload)
		.with_context(|| format!("the extension tool answered {payload} without an outcome"))
}

/// Opens a shell session on the harness project.
async fn open_shell(harness: &InProcessEnvHarness) -> Result<Bytes> {
	let uri = Url::from_directory_path(harness.project())
		.map(String::from)
		.map_err(|()| error("the project path is not an absolute directory"))?;
	let cwd = EnvPath::new(Str::from(uri)).context("typed project cwd")?;
	let session = within(
		"session open",
		STEP_LIMIT,
		harness
			.client()
			.open_session(&cwd, OpenSessionRequest::default()),
	)
	.await??
	.session;
	Ok(session)
}

/// Runs one shell command in `session` and returns its output.
async fn shell(harness: &InProcessEnvHarness, session: &Bytes, text: &str) -> Result<String> {
	let request = ExecRequest {
		session: session.clone(),
		source: Some(Script { text: text.to_owned(), ..Script::default() }),
		..ExecRequest::default()
	};
	let mut run = within("command start", STEP_LIMIT, harness.client().exec(request)).await??;
	let output = within("command exit", STEP_LIMIT, async {
		let mut output = Vec::new();
		loop {
			match run.next_event().await? {
				Some(ExecEvent::Output(frame)) => output.extend_from_slice(&frame.data),
				Some(ExecEvent::Exit(_)) => return Ok::<_, omp_e2e::Error>(output),
				Some(_) => {},
				None => return Err(error("the command stream ended before its exit")),
			}
		}
	})
	.await??;
	Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Calls the mounted leaf until it answers, allowing a short mount window.
/// Returns the last output.
async fn ping_when_mounted(harness: &InProcessEnvHarness, session: &Bytes) -> Result<String> {
	let mut output = String::new();
	for _ in 0..40 {
		output = shell(harness, session, "dyn probe_host/ping").await?;
		if output.contains("pong") {
			break;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	Ok(output)
}

/// A hot reload keeps the dynamic device mounted and the operator grant on the
/// DATA connection: the placed request still carries the key from the new host
/// generation, and the key never reaches the extension.
#[tokio::test]
async fn a_hot_reload_keeps_the_dynamic_device_and_the_data_grant() -> Result<()> {
	if !runs_user_extension_hosts("P9 hot reload with dynamic devices")? {
		return Ok(());
	}
	let operator = OperatorHome::new()?;
	let scratch = Scratch::new()?;
	let tls = tls()?;
	let fake = endpoint(&tls).await?;
	let source = SOURCE
		.replace("__URL__", &format!("https://127.0.0.1:{}/run", fake.port))
		.replace("__KEY__", KEY);
	operator.install_extension(EXTENSION, &manifest(), &source)?;

	operator
		.grant_credential(
			scratch.project(),
			EXTENSION,
			"buildbuddy",
			&[&format!("https://127.0.0.1:{}", fake.port)],
			&["POST /run"],
		)
		.await
		.context("granting the credential through omp ext grant")?;

	let admission = operator.admit(scratch.project(), EXTENSION)?;
	assert!(
		admission.sandbox.confines(),
		"the sandbox probe passed, so admission must see a confining sandbox: {:?}",
		admission.sandbox
	);
	assert_eq!(
		admission.extension.spec.credential_grants.providers(),
		vec![sf!("buildbuddy")],
		"admission must turn the operator's record into the extension's credential grant"
	);

	let audit_path = operator.home().join("hot-reload-audit.jsonl");
	let harness =
		InProcessEnvHarness::spawn_with_admitted_extension(scratch, &admission.extension).await?;
	harness
		.server()
		.placement_authority()
		.bind(PlacementBinding {
			credentials: Arc::new(StoredKey),
			audit:       Arc::new(JsonlPlacementAudit::new(audit_path.clone())),
			client:      Some(tls.client.clone()),
		})
		.map_err(|_| error("the placement authority was already bound"))?;

	// Before the reload: the device is mounted and the grant places the key.
	let session = open_shell(&harness).await?;
	let before = ping_when_mounted(&harness, &session).await?;
	assert!(
		before.contains("pong"),
		"the dynamic device was not mounted before the reload: {before}"
	);
	let first = place_request(harness.client(), "p9-reload-place-before").await?;
	assert_eq!(first["outcome"], "sent", "the request before the reload was refused: {first}");
	assert_eq!(fake.accepted.load(Ordering::SeqCst), 1);

	// The reload: a new host generation replaces the extension host.
	let generation = within("hot reload", STEP_LIMIT, harness.server().reload_extension(EXTENSION))
		.await?
		.map_err(|reason| error(format!("the hot reload failed: {reason:?}")))?;
	assert!(generation >= 2, "the reload did not start a new host generation: {generation}");

	// After the reload: the device answers again and the grant still places the
	// key, from the new host's DATA connection.
	let session = open_shell(&harness).await?;
	let after = ping_when_mounted(&harness, &session).await?;
	assert!(
		after.contains("pong"),
		"the dynamic device did not come back after the reload: {after}"
	);
	let second = place_request(harness.client(), "p9-reload-place-after").await?;
	assert_eq!(second["outcome"], "sent", "the request after the reload was refused: {second}");
	assert_eq!(second["status"], 200);
	assert_eq!(second["body"], "accepted");
	assert_eq!(second["key_in_headers"], false, "the key came back in a response header");
	assert_eq!(second["key_in_environment"], false, "the key is in the extension's environment");
	assert!(!second.to_string().contains(KEY), "the extension's return value holds the key");
	assert_eq!(fake.accepted.load(Ordering::SeqCst), 2, "the endpoint did not receive the request");
	let seen = fake.requests.lock().clone();
	assert_eq!(seen.len(), 2);
	assert!(
		seen[1]
			.to_ascii_lowercase()
			.contains(&format!("x-buildbuddy-api-key: {KEY}")),
		"the placed header did not arrive after the reload: {}",
		seen[1]
	);
	let audit = std::fs::read_to_string(&audit_path).context("reading the placement audit")?;
	assert!(!audit.contains(KEY), "the audit file holds the key: {audit}");
	Ok(())
}
