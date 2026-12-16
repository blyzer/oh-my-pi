//! Credential-injecting gateway administration over the canonical daemon.

use std::{
	fs, io,
	net::SocketAddr,
	path::{Path, PathBuf},
};

use miette::{IntoDiagnostic as _, WrapErr as _, miette};
use omp_proto::{
	auth::v1::{ProbeCredentialsRequest, auth_client::AuthClient},
	gateway::v1::{HelloRequest, gateway_client::GatewayClient},
};
use omp_rpc::{Acceptor, ListenerPolicy, PolicyError, TlsConfig};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Serialize;
use tonic::{
	Request,
	metadata::MetadataValue,
	transport::{Channel, ClientTlsConfig},
};
use zeroize::Zeroizing;

use crate::{
	auth_broker_cmd,
	cli::{AuthGatewayArgs, AuthGatewayCommand, GatewayClientTlsArgs},
	daemon::{DaemonConfig, DaemonHandle},
	endpoint::LocalEndpoint,
};

const TOKEN_FILE: &str = "auth-gateway.token";

/// Refusals and preflight failures of the gateway commands.
#[derive(Debug, thiserror::Error)]
pub enum AuthGatewayError {
	/// The transport policy refuses the address: a non-loopback gateway needs
	/// TLS, or its bearer token would cross the network in plaintext.
	#[error(transparent)]
	Listener(#[from] PolicyError),
	/// A TLS file named by a flag cannot be read. The path is not echoed.
	#[error("--{flag} file is unreadable")]
	TlsFileUnreadable {
		flag:   &'static str,
		#[source]
		source: std::io::Error,
	},
	/// A TLS file is readable but is not usable PEM: malformed, a certificate
	/// and key that do not match, or a client CA bundle with no certificate.
	#[error("TLS material is invalid: {0}")]
	TlsInvalid(omp_rpc::Error),
}

/// TLS material for `serve`, or `None` for plaintext on loopback.
fn serve_tls(
	cert: Option<PathBuf>,
	key: Option<PathBuf>,
	client_ca: Option<PathBuf>,
) -> miette::Result<Option<TlsConfig>> {
	match (cert, key, client_ca) {
		(Some(cert), Some(key), client_ca) => Ok(Some(TlsConfig { cert, key, client_ca })),
		(None, None, None) => Ok(None),
		_ => Err(miette!(
			"--tls-cert and --tls-key must be given together, and --tls-client-ca only with them"
		)),
	}
}

/// Reads and parses the PEM files named by `serve` before any state is
/// written: an unreadable file is named by its flag, and a malformed
/// certificate, key or client CA is refused here instead of after the bearer
/// token exists.
async fn check_tls_files(tls: Option<&TlsConfig>) -> Result<(), AuthGatewayError> {
	let Some(tls) = tls else {
		return Ok(());
	};
	let files = [
		("tls-cert", Some(&tls.cert)),
		("tls-key", Some(&tls.key)),
		("tls-client-ca", tls.client_ca.as_ref()),
	];
	for (flag, path) in files {
		if let Some(path) = path {
			fs::File::open(path)
				.map_err(|source| AuthGatewayError::TlsFileUnreadable { flag, source })?;
		}
	}
	// Parsing binds no socket, so this refuses a malformed certificate, key or CA
	// bundle while the data directory is still untouched.
	Acceptor::load(tls)
		.await
		.map_err(AuthGatewayError::TlsInvalid)?;
	Ok(())
}

/// Policy and TLS for a gateway client. Plaintext is allowed only on loopback;
/// any other address needs `--tls-ca`. Runs before the bearer token is read.
async fn client_security(
	bind: SocketAddr,
	args: &GatewayClientTlsArgs,
) -> miette::Result<Option<ClientTlsConfig>> {
	ListenerPolicy::for_dial(bind, args.tls_ca.is_some()).into_diagnostic()?;
	let Some(ca) = &args.tls_ca else {
		if args.tls_client_cert.is_some() || args.tls_client_key.is_some() {
			return Err(miette!("--tls-client-cert and --tls-client-key need --tls-ca"));
		}
		return Ok(None);
	};
	let domain = args
		.tls_domain
		.clone()
		.unwrap_or_else(|| bind.ip().to_string());
	let identity = match (&args.tls_client_cert, &args.tls_client_key) {
		(Some(cert), Some(key)) => Some((cert.as_path(), key.as_path())),
		_ => None,
	};
	let tls = omp_rpc::client_tls(ca, &domain, identity)
		.await
		.into_diagnostic()
		.wrap_err("could not load the gateway client TLS files")?;
	Ok(Some(tls))
}

/// Opens the gateway channel: plaintext on loopback, TLS when `tls` is given.
async fn connect_gateway(
	bind: SocketAddr,
	tls: Option<ClientTlsConfig>,
) -> miette::Result<Channel> {
	match tls {
		Some(tls) => LocalEndpoint::tcp(bind)
			.connect_tls(tls)
			.await
			.into_diagnostic()
			.wrap_err_with(|| format!("could not connect to https://{bind}")),
		None => LocalEndpoint::tcp(bind)
			.connect()
			.await
			.into_diagnostic()
			.wrap_err_with(|| format!("could not connect to tcp://{bind}")),
	}
}

/// The URL a gateway at `bind` answers on, for operator-facing output.
fn endpoint_url(bind: SocketAddr, tls: bool) -> String {
	let scheme = if tls { "https" } else { "http" };
	format!("{scheme}://{bind}")
}

/// Starts, rotates, and health-checks the gateway without owning credentials.
pub async fn run(args: AuthGatewayArgs) -> miette::Result<()> {
	let data_dir = omp_core::dirs::data_dir(args.data_dir).into_diagnostic()?;
	fs::create_dir_all(&data_dir).into_diagnostic()?;
	match args.command {
		AuthGatewayCommand::Serve { bind, tls_cert, tls_key, tls_client_ca } => {
			let tls = serve_tls(tls_cert, tls_key, tls_client_ca)?;
			ListenerPolicy::for_bind(bind, tls.as_ref()).into_diagnostic()?;
			check_tls_files(tls.as_ref()).await.into_diagnostic()?;
			ensure_token(&data_dir, false)?;
			let secure = tls.is_some();
			let config = DaemonConfig::tcp(bind, token_path(&data_dir));
			let config = match tls {
				Some(tls) => config.with_tls(tls),
				None => config,
			};
			let handle = DaemonHandle::start(config.with_data_dir(data_dir.clone()))
				.await
				.into_diagnostic()?;
			println!("auth-gateway listening on {}", endpoint_url(bind, secure));
			println!("bearer token: {}", token_path(&data_dir).display());
			handle.wait().await.into_diagnostic()
		},
		AuthGatewayCommand::Token { regenerate, json } => {
			let token = ensure_token(&data_dir, regenerate)?;
			let path = token_path(&data_dir);
			if json {
				#[derive(Serialize)]
				struct TokenOutput<'a> {
					token: &'a str,
					path:  &'a Path,
				}
				serde_json::to_writer(io::stdout().lock(), &TokenOutput {
					token: &token,
					path:  &path,
				})
				.into_diagnostic()?;
				println!();
			} else {
				println!("{}", token.as_str());
			}
			Ok(())
		},
		AuthGatewayCommand::Status { bind, json, tls } => {
			let client = client_security(bind, &tls).await?;
			status(&data_dir, bind, client, json).await
		},
		AuthGatewayCommand::Check { bind, strict, json, tls } => {
			let client = client_security(bind, &tls).await?;
			check(&data_dir, bind, client, strict, json).await
		},
	}
}

async fn status(
	data_dir: &Path,
	bind: SocketAddr,
	tls: Option<ClientTlsConfig>,
	json: bool,
) -> miette::Result<()> {
	let token = read_token(data_dir)?;
	let channel = connect_gateway(bind, tls).await?;
	let request = authenticated(
		HelloRequest {
			client:       "omp-auth-gateway-cli".to_owned(),
			schema_rev:   omp_proto::SCHEMA_REV,
			capabilities: vec!["auth".to_owned(), "gateway.forward".to_owned()],
		},
		&token,
	)?;
	let response = GatewayClient::new(channel)
		.hello(request)
		.await
		.into_diagnostic()?
		.into_inner();
	if response.schema_rev < omp_proto::SCHEMA_REV {
		return Err(miette!(
			"gateway schema {} is older than required {}",
			response.schema_rev,
			omp_proto::SCHEMA_REV,
		));
	}
	if json {
		serde_json::to_writer(io::stdout().lock(), &response).into_diagnostic()?;
		println!();
	} else {
		println!(
			"healthy: {} schema {} [{}]",
			response.server_version,
			response.schema_rev,
			response.capabilities.join(", "),
		);
	}
	Ok(())
}

async fn check(
	data_dir: &Path,
	bind: SocketAddr,
	tls: Option<ClientTlsConfig>,
	strict: bool,
	json: bool,
) -> miette::Result<()> {
	let token = read_token(data_dir)?;
	let channel = connect_gateway(bind, tls).await?;
	let request =
		authenticated(ProbeCredentialsRequest { provider: String::new(), strict }, &token)?;
	let response = AuthClient::new(channel)
		.probe_credentials(request)
		.await
		.into_diagnostic()?
		.into_inner();
	let failed = response
		.credentials
		.iter()
		.filter(|health| !health.healthy)
		.count();
	if json {
		serde_json::to_writer(io::stdout().lock(), &response).into_diagnostic()?;
		println!();
	} else {
		for health in &response.credentials {
			let status = if health.healthy { "ok" } else { "FAIL" };
			let http = health
				.status_code
				.map_or_else(|| "-".to_owned(), |status| status.to_string());
			println!(
				"{status:4} provider={} credential={} http={} latency={}ms error_class={}",
				health.provider, health.credential_id, http, health.latency_ms, health.error_class,
			);
		}
		println!(
			"{} healthy, {failed} failed, {} total{}",
			response.credentials.len() - failed,
			response.credentials.len(),
			if strict { " [strict]" } else { "" },
		);
	}
	if failed > 0 {
		return Err(miette!("{failed} credential probe(s) failed"));
	}
	Ok(())
}

fn authenticated<T>(message: T, token: &str) -> miette::Result<Request<T>> {
	let encoded = Zeroizing::new(format!("Bearer {token}"));
	let mut value = MetadataValue::try_from(encoded.as_str()).into_diagnostic()?;
	value.set_sensitive(true);
	let mut request = Request::new(message);
	request.metadata_mut().insert("authorization", value);
	Ok(request)
}

fn token_path(data_dir: &Path) -> PathBuf {
	data_dir.join(TOKEN_FILE)
}

fn read_token(data_dir: &Path) -> miette::Result<Zeroizing<String>> {
	let token = Zeroizing::new(fs::read_to_string(token_path(data_dir)).into_diagnostic()?);
	if token.trim().is_empty() {
		return Err(miette!("gateway bearer token file is empty"));
	}
	Ok(Zeroizing::new(token.trim().to_owned()))
}

fn ensure_token(data_dir: &Path, regenerate: bool) -> miette::Result<Zeroizing<String>> {
	let path = token_path(data_dir);
	if !regenerate && path.is_file() {
		return read_token(data_dir);
	}
	let mut bytes = Zeroizing::new([0_u8; 32]);
	SystemRandom::new()
		.fill(bytes.as_mut())
		.map_err(|_| miette!("system random source failed"))?;
	let token = Zeroizing::new(omp_core::hex::encode(&*bytes).into_string());
	auth_broker_cmd::write_owner_only(&path, token.as_bytes())?;
	Ok(token)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bearer_metadata_is_sensitive_and_does_not_debug_the_token() {
		let request = authenticated((), "gateway-secret-marker").expect("bearer request");
		let debug = format!("{:?}", request.metadata());
		assert!(!debug.contains("gateway-secret-marker"));
	}

	#[test]
	fn policy_admits_loopback_plaintext_and_any_address_with_tls() {
		let tls = TlsConfig {
			cert:      PathBuf::from("server.pem"),
			key:       PathBuf::from("server.key"),
			client_ca: None,
		};
		for bind in ["127.0.0.1:4000", "127.0.0.2:4000", "[::1]:4000"] {
			let bind: SocketAddr = bind.parse().expect("socket address");
			ListenerPolicy::for_bind(bind, None).expect("loopback plaintext is accepted");
			ListenerPolicy::for_bind(bind, Some(&tls)).expect("loopback TLS is accepted");
		}
		for bind in ["0.0.0.0:4000", "192.168.1.10:4000", "[::]:4000"] {
			let bind: SocketAddr = bind.parse().expect("socket address");
			assert_eq!(
				ListenerPolicy::for_bind(bind, None).map(|_| ()),
				Err(PolicyError::TlsRequired(bind)),
				"{bind} must need TLS"
			);
			ListenerPolicy::for_bind(bind, Some(&tls)).expect("TLS admits any address");
		}
	}

	#[tokio::test]
	async fn serve_refuses_non_loopback_before_any_listener_or_token() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let data_dir = directory.path().join("gateway");
		// Reserve a free port, release it, then prove the refused serve never bound it.
		let probe = std::net::TcpListener::bind("0.0.0.0:0").expect("probe port");
		let bind = probe.local_addr().expect("probe address");
		drop(probe);
		let args = AuthGatewayArgs {
			data_dir: Some(data_dir.clone()),
			command:  AuthGatewayCommand::Serve {
				bind,
				tls_cert: None,
				tls_key: None,
				tls_client_ca: None,
			},
		};
		let error = run(args)
			.await
			.expect_err("non-loopback serve without TLS is refused");
		let message = error.to_string();
		assert!(message.contains("TLS is not configured"), "{message}");
		assert!(!token_path(&data_dir).exists(), "a refused serve writes no bearer token");
		std::net::TcpListener::bind(bind).expect("refused serve left the port unbound");
	}

	#[tokio::test]
	async fn serve_refuses_unreadable_tls_files_before_any_token() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let data_dir = directory.path().join("gateway");
		let args = AuthGatewayArgs {
			data_dir: Some(data_dir.clone()),
			command:  AuthGatewayCommand::Serve {
				bind:          "127.0.0.1:0".parse().expect("socket address"),
				tls_cert:      Some(directory.path().join("missing.pem")),
				tls_key:       Some(directory.path().join("missing.key")),
				tls_client_ca: None,
			},
		};
		let error = run(args)
			.await
			.expect_err("a missing certificate is refused");
		let message = error.to_string();
		assert!(message.contains("--tls-cert file is unreadable"), "{message}");
		assert!(!token_path(&data_dir).exists(), "a refused serve writes no bearer token");
	}

	#[tokio::test]
	async fn serve_refuses_malformed_tls_pem_before_any_token() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let data_dir = directory.path().join("gateway");
		// Both files are readable, so only the PEM parse can refuse them.
		let cert = directory.path().join("cert.pem");
		let key = directory.path().join("key.pem");
		fs::write(&cert, "this is not a certificate\n").expect("write certificate");
		fs::write(&key, "this is not a key\n").expect("write key");
		let args = AuthGatewayArgs {
			data_dir: Some(data_dir.clone()),
			command:  AuthGatewayCommand::Serve {
				bind:          "127.0.0.1:0".parse().expect("socket address"),
				tls_cert:      Some(cert),
				tls_key:       Some(key),
				tls_client_ca: None,
			},
		};
		let error = run(args)
			.await
			.expect_err("a malformed certificate is refused");
		let message = error.to_string();
		assert!(message.contains("TLS material is invalid"), "{message}");
		assert!(!token_path(&data_dir).exists(), "a refused serve writes no bearer token");
	}

	#[tokio::test]
	async fn gateway_clients_refuse_non_loopback_without_tls_ca_before_reading_the_token() {
		let directory = tempfile::tempdir().expect("temporary directory");
		// No token file exists, so a token read would fail with another error.
		let data_dir = directory.path().join("gateway");
		let bind: SocketAddr = "0.0.0.0:4000".parse().expect("socket address");
		let status =
			AuthGatewayCommand::Status { bind, json: false, tls: GatewayClientTlsArgs::default() };
		let check = AuthGatewayCommand::Check {
			bind,
			strict: false,
			json: false,
			tls: GatewayClientTlsArgs::default(),
		};
		for command in [status, check] {
			let args = AuthGatewayArgs { data_dir: Some(data_dir.clone()), command };
			let error = run(args)
				.await
				.expect_err("a non-loopback client without TLS is refused");
			let message = error.to_string();
			assert!(message.contains("TLS is not configured"), "{message}");
		}
	}

	#[tokio::test]
	async fn gateway_clients_pass_policy_off_loopback_with_tls_ca() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let bind: SocketAddr = "192.168.1.10:4000".parse().expect("socket address");
		let tls = GatewayClientTlsArgs {
			tls_ca: Some(directory.path().join("missing-ca.pem")),
			..GatewayClientTlsArgs::default()
		};
		let Err(error) = client_security(bind, &tls).await else {
			panic!("a missing CA file is reported, not treated as a policy refusal");
		};
		let message = error.to_string();
		assert!(message.contains("could not load the gateway client TLS files"), "{message}");
	}

	#[test]
	fn banner_scheme_follows_tls() {
		let bind: SocketAddr = "127.0.0.1:4000".parse().expect("socket address");
		assert_eq!(endpoint_url(bind, false), "http://127.0.0.1:4000");
		assert_eq!(endpoint_url(bind, true), "https://127.0.0.1:4000");
	}
}
