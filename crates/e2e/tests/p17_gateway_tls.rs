//! P17: `auth-gateway serve` with TLS (ADR 0039 Q12a-S3), run through the real
//! `omp` CLI binary.
//!
//! Real components: the production daemon started by `auth-gateway serve`, its
//! TLS 1.3 acceptor, the CLI `status` client that dials it over `https`, and
//! the refusal that runs before any state is written. Certificates are
//! generated per test with `rcgen`; the gateway and client trust material never
//! leaves scratch.

use std::{
	fs,
	net::{SocketAddr, TcpListener},
	path::PathBuf,
	time::Duration,
};

use omp_e2e::{
	Context as _, Result,
	support::{OwnedProcess, Scratch, omp_binary},
};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
use tokio::{process::Command, time};

/// Bounds one `omp` invocation, including its TLS handshake.
const CALL_LIMIT: Duration = Duration::from_secs(30);
/// Readiness polls before a gateway that never answers fails the proof.
const READY_ATTEMPTS: usize = 120;
/// Pause between readiness polls.
const POLL: Duration = Duration::from_millis(250);
/// Bearer token file the gateway writes under its data directory.
const TOKEN_FILE: &str = "auth-gateway.token";

/// A certificate authority that signs the gateway and client certificates.
struct Authority {
	cert: rcgen::Certificate,
	key:  KeyPair,
}

impl Authority {
	fn new(name: &str) -> Result<Self> {
		let mut params = CertificateParams::new(Vec::new()).context("CA parameters")?;
		params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
		params.distinguished_name.push(DnType::CommonName, name);
		let key = KeyPair::generate().context("CA key")?;
		let cert = params.self_signed(&key).context("CA certificate")?;
		Ok(Self { cert, key })
	}

	/// A leaf certificate for `names` signed by this authority, as PEM: the
	/// certificate, then its private key.
	fn issue(&self, names: Vec<String>, name: &str) -> Result<(String, String)> {
		let key = KeyPair::generate().context("leaf key")?;
		let mut params = CertificateParams::new(names).context("leaf parameters")?;
		params.distinguished_name.push(DnType::CommonName, name);
		let cert = params
			.signed_by(&key, &self.cert, &self.key)
			.context("leaf certificate")?;
		Ok((cert.pem(), key.serialize_pem()))
	}
}

/// Scratch root with the isolated home, config and data directories the `omp`
/// binary expects.
fn scratch() -> Result<Scratch> {
	let scratch = Scratch::new().context("scratch directory")?;
	for dir in ["home", "config", "data"] {
		fs::create_dir_all(scratch.root().join(dir)).context("creating an isolated directory")?;
	}
	Ok(scratch)
}

/// The gateway's data directory, which holds its bearer token.
fn data_dir(scratch: &Scratch) -> PathBuf {
	scratch.root().join("gateway")
}

/// Writes `contents` under the scratch root and returns the path as a flag
/// value.
fn file(scratch: &Scratch, name: &str, contents: &str) -> Result<String> {
	let path = scratch.write(name, contents).context("writing a fixture")?;
	Ok(path.display().to_string())
}

/// The `omp` CLI, isolated from the developer's home, config and data.
fn omp(scratch: &Scratch) -> Result<Command> {
	let mut command = Command::new(omp_binary().context("resolving the omp binary")?);
	command
		.env("HOME", scratch.root().join("home"))
		.env("OMP_CONFIG_DIR", scratch.root().join("config"))
		.env("OMP_DATA_DIR", scratch.root().join("data"));
	Ok(command)
}

/// Starts `auth-gateway serve` on `bind`; the process is killed when the
/// returned handle drops.
fn serve(scratch: &Scratch, bind: SocketAddr, flags: &[String]) -> Result<OwnedProcess> {
	let mut command = omp(scratch)?;
	command
		.args(["auth-gateway", "--data-dir"])
		.arg(data_dir(scratch))
		.args(["serve", "--bind"])
		.arg(bind.to_string())
		.args(flags);
	OwnedProcess::spawn(command).context("starting auth-gateway serve")
}

/// One `auth-gateway status` call against `bind` with the given client flags.
async fn status(
	scratch: &Scratch,
	bind: SocketAddr,
	flags: &[String],
) -> Result<std::process::Output> {
	let mut command = omp(scratch)?;
	command
		.args(["auth-gateway", "--data-dir"])
		.arg(data_dir(scratch))
		.args(["status", "--bind"])
		.arg(bind.to_string())
		.args(flags);
	OwnedProcess::output(command, CALL_LIMIT).await
}

/// Polls `status` until the gateway answers healthy, or fails after a bounded
/// number of attempts with the last error.
async fn wait_healthy(scratch: &Scratch, bind: SocketAddr, flags: &[String]) -> Result<String> {
	let mut last = String::new();
	for _ in 0..READY_ATTEMPTS {
		let output = status(scratch, bind, flags).await?;
		if output.status.success() {
			return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
		}
		last = String::from_utf8_lossy(&output.stderr).into_owned();
		time::sleep(POLL).await;
	}
	Err(format!("gateway at {bind} never became healthy: {last}").into())
}

/// A loopback address whose port was free a moment ago; the gateway binds it.
fn free_loopback() -> Result<SocketAddr> {
	let probe = TcpListener::bind("127.0.0.1:0").context("reserving a loopback port")?;
	let address = probe.local_addr().context("reserved port address")?;
	drop(probe);
	Ok(address)
}

#[tokio::test]
async fn gateway_serves_tls_to_a_client_that_trusts_its_ca_and_refuses_the_rest() -> Result<()> {
	let scratch = scratch()?;
	let authority = Authority::new("omp p17 CA")?;
	let (server_cert, server_key) =
		authority.issue(vec!["127.0.0.1".to_owned()], "omp p17 gateway")?;
	let ca_pem = authority.cert.pem();
	let serving = [
		"--tls-cert".to_owned(),
		file(&scratch, "server.pem", &server_cert)?,
		"--tls-key".to_owned(),
		file(&scratch, "server.key", &server_key)?,
	];
	let trust = ["--tls-ca".to_owned(), file(&scratch, "ca.pem", &ca_pem)?];
	let bind = free_loopback()?;
	let _gateway = serve(&scratch, bind, &serving)?;

	let healthy = wait_healthy(&scratch, bind, &trust).await?;
	assert!(healthy.contains("healthy:"), "{healthy}");

	// The listener speaks only TLS: a plaintext client cannot complete a call.
	let plaintext = status(&scratch, bind, &[]).await?;
	assert!(!plaintext.status.success(), "a plaintext client must be refused");

	// The client verifies the chain: a CA that did not sign the gateway is refused.
	let stranger = Authority::new("omp p17 stranger")?;
	let untrusted = ["--tls-ca".to_owned(), file(&scratch, "stranger.pem", &stranger.cert.pem())?];
	let refused = status(&scratch, bind, &untrusted).await?;
	assert!(
		!refused.status.success(),
		"a client that does not trust the gateway's CA must be refused"
	);
	Ok(())
}

#[tokio::test]
async fn gateway_with_client_ca_admits_only_a_client_certificate_from_that_ca() -> Result<()> {
	let scratch = scratch()?;
	let authority = Authority::new("omp p17 CA")?;
	let (server_cert, server_key) =
		authority.issue(vec!["127.0.0.1".to_owned()], "omp p17 gateway")?;
	let (client_cert, client_key) =
		authority.issue(vec!["omp-p17-client".to_owned()], "omp p17 client")?;
	let ca_path = file(&scratch, "ca.pem", &authority.cert.pem())?;
	let serving = [
		"--tls-cert".to_owned(),
		file(&scratch, "server.pem", &server_cert)?,
		"--tls-key".to_owned(),
		file(&scratch, "server.key", &server_key)?,
		"--tls-client-ca".to_owned(),
		ca_path.clone(),
	];
	let trust = ["--tls-ca".to_owned(), ca_path];
	let identity = [
		"--tls-client-cert".to_owned(),
		file(&scratch, "client.pem", &client_cert)?,
		"--tls-client-key".to_owned(),
		file(&scratch, "client.key", &client_key)?,
	];
	let bind = free_loopback()?;
	let _gateway = serve(&scratch, bind, &serving)?;

	let mut with_identity = trust.to_vec();
	with_identity.extend(identity);
	let healthy = wait_healthy(&scratch, bind, &with_identity).await?;
	assert!(healthy.contains("healthy:"), "{healthy}");

	// Mutual TLS: the same CA without a client certificate is refused.
	let anonymous = status(&scratch, bind, &trust).await?;
	assert!(
		!anonymous.status.success(),
		"a mutual-TLS gateway must refuse a client without a certificate"
	);
	Ok(())
}

#[tokio::test]
async fn non_loopback_gateway_without_tls_is_refused_before_any_state() -> Result<()> {
	let scratch = scratch()?;
	let probe = TcpListener::bind("0.0.0.0:0").context("reserving a port")?;
	let bind = probe.local_addr().context("reserved port address")?;
	drop(probe);
	let mut command = omp(&scratch)?;
	command
		.args(["auth-gateway", "--data-dir"])
		.arg(data_dir(&scratch))
		.args(["serve", "--bind"])
		.arg(bind.to_string());
	let output = OwnedProcess::output(command, CALL_LIMIT).await?;
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(!output.status.success(), "a non-loopback gateway without TLS must exit non-zero");
	assert!(stderr.contains("TLS is not configured"), "{stderr}");
	assert!(!data_dir(&scratch).join(TOKEN_FILE).exists(), "a refused serve writes no bearer token");
	TcpListener::bind(bind).context("the refused serve left its port unbound")?;
	Ok(())
}
