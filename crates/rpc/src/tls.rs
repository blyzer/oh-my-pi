//! TLS for remote TCP gateways.
//!
//! The server side is an acceptor owned by this crate rather than tonic's
//! `ServerTlsConfig`: tonic does not expose `export_keying_material`, and the
//! device challenge (ADR 0039 A3) binds to the TLS exporter of the connection.
//! [`Acceptor::incoming`] performs the TLS 1.3 handshake and yields
//! [`TlsConn`] values whose [`TlsInfo`] reaches gRPC request extensions.

use std::{
	fmt, io,
	path::{Path, PathBuf},
	pin::Pin,
	sync::Arc,
	task::{Context, Poll},
	time::Duration,
};

use rustls::{
	RootCertStore, ServerConfig,
	crypto::ring as ring_provider,
	pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
	server::WebPkiClientVerifier,
	version::TLS13,
};
use tokio::{
	io::{AsyncRead, AsyncWrite, ReadBuf},
	net::{TcpListener, TcpStream},
	sync::{Semaphore, oneshot},
	time,
};
use tokio_stream::Stream;
use tonic::transport::{Certificate, ClientTlsConfig, Identity, server::Connected};

use crate::Error;

/// TLS exporter label of RFC 9266 `tls-exporter` channel binding.
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-Channel-Binding";

/// ALPN protocol every gateway connection negotiates.
const ALPN_H2: &[u8] = b"h2";
/// Longest a client may take to finish the TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Handshakes in flight at once; further accepts wait for a free slot.
const MAX_PENDING_HANDSHAKES: usize = 128;
/// Accepted connections buffered between the handshake tasks and the server.
const READY_BACKLOG: usize = 16;
/// Pause after a failed `accept` so a persistent error cannot spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// PEM files used by a gateway TLS server.
#[derive(Clone, Debug)]
pub struct TlsConfig {
	/// Server certificate chain in PEM format.
	pub cert:      PathBuf,
	/// Server private key in PEM format.
	pub key:       PathBuf,
	/// Optional client certificate-authority bundle; setting it enables
	/// mandatory mTLS.
	pub client_ca: Option<PathBuf>,
}

/// Build the opaque configuration error. Reasons are fixed strings so no path,
/// key material or parser diagnostic can reach a log through the error.
fn tls_error(reason: &'static str) -> Error {
	Error::Tls(reason.into())
}

async fn read_pem(path: &Path, reason: &'static str) -> Result<Vec<u8>, Error> {
	tokio::fs::read(path).await.map_err(|_| tls_error(reason))
}

/// TLS 1.3 server acceptor built once at startup from PEM material.
#[derive(Clone)]
pub struct Acceptor {
	inner: tokio_rustls::TlsAcceptor,
}

impl fmt::Debug for Acceptor {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.debug_struct("Acceptor").finish_non_exhaustive()
	}
}

impl Acceptor {
	/// Read the PEM files named by `cfg` and build the acceptor.
	///
	/// A missing, unreadable or mismatched certificate and key fail here, before
	/// any socket is bound.
	pub async fn load(cfg: &TlsConfig) -> Result<Self, Error> {
		let (cert, key) = tokio::join!(
			read_pem(&cfg.cert, "server certificate is unreadable"),
			read_pem(&cfg.key, "server private key is unreadable"),
		);
		let client_ca = match &cfg.client_ca {
			Some(path) => Some(read_pem(path, "client CA bundle is unreadable").await?),
			None => None,
		};
		Self::from_pem(&cert?, &key?, client_ca.as_deref())
	}

	/// Build the acceptor from PEM bytes.
	///
	/// Only TLS 1.3 is offered, with the ring provider named explicitly rather
	/// than read from a process-wide default. A `client_ca` makes client
	/// certificates mandatory.
	pub fn from_pem(cert: &[u8], key: &[u8], client_ca: Option<&[u8]>) -> Result<Self, Error> {
		let provider = Arc::new(ring_provider::default_provider());
		let chain = CertificateDer::pem_slice_iter(cert)
			.collect::<Result<Vec<_>, _>>()
			.map_err(|_| tls_error("server certificate is not valid PEM"))?;
		if chain.is_empty() {
			return Err(tls_error("server certificate chain is empty"));
		}
		let key = PrivateKeyDer::from_pem_slice(key)
			.map_err(|_| tls_error("server private key is not valid PEM"))?;
		let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
			.with_protocol_versions(&[&TLS13])
			.map_err(|_| tls_error("TLS 1.3 is unavailable"))?;
		let builder = match client_ca {
			Some(pem) => {
				let mut roots = RootCertStore::empty();
				for root in CertificateDer::pem_slice_iter(pem) {
					let root = root.map_err(|_| tls_error("client CA bundle is not valid PEM"))?;
					roots
						.add(root)
						.map_err(|_| tls_error("client CA certificate is unusable"))?;
				}
				if roots.is_empty() {
					return Err(tls_error("client CA bundle holds no certificate"));
				}
				let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
					.build()
					.map_err(|_| tls_error("client CA bundle is unusable"))?;
				builder.with_client_cert_verifier(verifier)
			},
			None => builder.with_no_client_auth(),
		};
		let mut config = builder
			.with_single_cert(chain, key)
			.map_err(|_| tls_error("server certificate and key do not match"))?;
		config.alpn_protocols = vec![ALPN_H2.to_vec()];
		Ok(Self { inner: Arc::new(config).into() })
	}

	/// Accept TCP connections from `listener` and complete the TLS handshake of
	/// each on its own task.
	///
	/// A stalled or failed handshake is logged at warn level and dropped; it
	/// never ends the stream and never delays another connection. Dropping the
	/// returned stream stops accepting and releases the listener.
	pub fn incoming(&self, listener: TcpListener) -> TlsIncoming {
		let (ready, connections) = flume::bounded(READY_BACKLOG);
		let (stop, mut stopped) = oneshot::channel::<()>();
		let pending = Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES));
		let acceptor = self.inner.clone();
		tokio::spawn(async move {
			loop {
				// A handshake slot is taken before accepting, so a flood of
				// half-open clients cannot queue an unbounded number of tasks.
				let permit = tokio::select! {
					_ = &mut stopped => break,
					permit = Arc::clone(&pending).acquire_owned() => match permit {
						Ok(permit) => permit,
						Err(_) => break,
					},
				};
				let accepted = tokio::select! {
					_ = &mut stopped => break,
					accepted = listener.accept() => accepted,
				};
				let tcp = match accepted {
					Ok((tcp, _)) => tcp,
					Err(error) => {
						tracing::warn!(kind = ?error.kind(), "TLS listener accept failed");
						drop(permit);
						time::sleep(ACCEPT_BACKOFF).await;
						continue;
					},
				};
				let acceptor = acceptor.clone();
				let ready = ready.clone();
				tokio::spawn(async move {
					let _permit = permit;
					match time::timeout(HANDSHAKE_TIMEOUT, handshake(&acceptor, tcp)).await {
						Ok(Ok(connection)) => {
							// The stream is gone only when the server stopped.
							let _ = ready.send_async(Ok(connection)).await;
						},
						Ok(Err(error)) => {
							tracing::warn!(kind = ?error.kind(), "TLS handshake failed");
						},
						Err(_) => tracing::warn!("TLS handshake timed out"),
					}
				});
			}
		});
		TlsIncoming { connections: connections.into_stream(), _stop: stop }
	}
}

/// Stream of connections that completed the TLS handshake. Dropping it stops
/// the accept loop that feeds it.
pub struct TlsIncoming {
	connections: flume::r#async::RecvStream<'static, Result<TlsConn, io::Error>>,
	_stop:       oneshot::Sender<()>,
}

impl Stream for TlsIncoming {
	type Item = Result<TlsConn, io::Error>;

	fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
		Pin::new(&mut self.connections).poll_next(context)
	}
}

async fn handshake(acceptor: &tokio_rustls::TlsAcceptor, tcp: TcpStream) -> io::Result<TlsConn> {
	let stream = acceptor.accept(tcp).await?;
	let connection = stream.get_ref().1;
	let exporter = connection
		.export_keying_material([0_u8; 32], EXPORTER_LABEL, Some(&[]))
		.map_err(io::Error::other)?;
	let peer_certs = connection
		.peer_certificates()
		.map(|certs| Arc::<[CertificateDer<'static>]>::from(certs.to_vec()));
	Ok(TlsConn { stream, info: TlsInfo { peer_certs, exporter } })
}

/// Per-connection TLS facts placed in gRPC request extensions.
#[derive(Clone)]
pub struct TlsInfo {
	/// Client certificate chain, when the client presented one.
	pub peer_certs: Option<Arc<[CertificateDer<'static>]>>,
	/// RFC 9266 `tls-exporter` value of this connection (32 bytes).
	pub exporter:   [u8; 32],
}

impl fmt::Debug for TlsInfo {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("TlsInfo")
			.field("peer_certs", &self.peer_certs.as_ref().map(|certs| certs.len()))
			.finish_non_exhaustive()
	}
}

/// An accepted connection after a completed TLS 1.3 handshake.
pub struct TlsConn {
	stream: tokio_rustls::server::TlsStream<TcpStream>,
	info:   TlsInfo,
}

impl Connected for TlsConn {
	type ConnectInfo = TlsInfo;

	fn connect_info(&self) -> Self::ConnectInfo {
		self.info.clone()
	}
}

impl AsyncRead for TlsConn {
	fn poll_read(
		self: Pin<&mut Self>,
		context: &mut Context<'_>,
		buffer: &mut ReadBuf<'_>,
	) -> Poll<io::Result<()>> {
		Pin::new(&mut self.get_mut().stream).poll_read(context, buffer)
	}
}

impl AsyncWrite for TlsConn {
	fn poll_write(
		self: Pin<&mut Self>,
		context: &mut Context<'_>,
		buffer: &[u8],
	) -> Poll<io::Result<usize>> {
		Pin::new(&mut self.get_mut().stream).poll_write(context, buffer)
	}

	fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.get_mut().stream).poll_flush(context)
	}

	fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.get_mut().stream).poll_shutdown(context)
	}
}

/// Load a server CA and optional client identity for a remote gateway
/// connection.
pub async fn client_tls(
	ca: &Path,
	domain: &str,
	identity: Option<(&Path, &Path)>,
) -> Result<ClientTlsConfig, Error> {
	let ca = Certificate::from_pem(tokio::fs::read(ca).await?);
	let mut tls = ClientTlsConfig::new()
		.ca_certificate(ca)
		.domain_name(domain);
	if let Some((cert, key)) = identity {
		let (cert, key) = tokio::try_join!(tokio::fs::read(cert), tokio::fs::read(key))?;
		tls = tls.identity(Identity::from_pem(cert, key));
	}
	Ok(tls)
}

#[cfg(test)]
mod tests {
	use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};

	use rcgen::{BasicConstraints, CertificateParams, CertifiedKey, DnType, IsCa, KeyPair};
	use rustls::{
		ClientConfig, RootCertStore, SupportedProtocolVersion,
		pki_types::{CertificateDer, ServerName, pem::PemObject},
		version,
	};
	use tempfile::TempDir;
	use tokio::{
		net::{TcpListener, TcpStream},
		sync::oneshot,
		time,
	};
	use tokio_rustls::TlsConnector;
	use tokio_stream::StreamExt as _;
	use tonic::transport::{Channel, Server};
	use tonic_health::pb::{HealthCheckRequest, health_client::HealthClient};

	use super::{Acceptor, EXPORTER_LABEL, TlsConfig, TlsInfo, client_tls};
	use crate::{Error, HealthReporter, health_service};

	const LIMIT: Duration = Duration::from_secs(10);

	struct Pki {
		dir:      TempDir,
		cert_pem: String,
		config:   TlsConfig,
	}

	fn write(dir: &Path, name: &str, contents: &str) -> std::path::PathBuf {
		let path = dir.join(name);
		std::fs::write(&path, contents).expect("write fixture");
		path
	}

	fn server_pair() -> (String, String) {
		let CertifiedKey { cert, key_pair } =
			rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("certificate");
		(cert.pem(), key_pair.serialize_pem())
	}

	fn pki(client_ca_pem: Option<&str>) -> Pki {
		let dir = TempDir::new().expect("tempdir");
		let (cert_pem, key_pem) = server_pair();
		let config = TlsConfig {
			cert:      write(dir.path(), "server.pem", &cert_pem),
			key:       write(dir.path(), "server.key", &key_pem),
			client_ca: client_ca_pem.map(|pem| write(dir.path(), "client-ca.pem", pem)),
		};
		Pki { dir, cert_pem, config }
	}

	struct Ca {
		cert: rcgen::Certificate,
		key:  KeyPair,
	}

	fn ca() -> Ca {
		let mut params = CertificateParams::new(Vec::new()).expect("CA params");
		params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
		params
			.distinguished_name
			.push(DnType::CommonName, "omp test client CA");
		let key = KeyPair::generate().expect("CA key");
		let cert = params.self_signed(&key).expect("CA certificate");
		Ca { cert, key }
	}

	/// A client certificate and key (PEM) issued by `ca`.
	fn client_identity(ca: &Ca) -> (String, String) {
		let key = KeyPair::generate().expect("client key");
		let mut params =
			CertificateParams::new(vec!["omp-test-client".to_owned()]).expect("client params");
		params
			.distinguished_name
			.push(DnType::CommonName, "omp test client");
		let cert = params
			.signed_by(&key, &ca.cert, &ca.key)
			.expect("client certificate");
		(cert.pem(), key.serialize_pem())
	}

	struct Running {
		addr:      SocketAddr,
		_reporter: HealthReporter,
		_stop:     oneshot::Sender<()>,
	}

	/// Serve the health service behind the TLS acceptor on a loopback port.
	async fn serve(config: &TlsConfig) -> Running {
		let acceptor = Acceptor::load(config).await.expect("acceptor");
		let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
		let addr = listener.local_addr().expect("address");
		let (reporter, health) = health_service();
		let (stop, stopped) = oneshot::channel::<()>();
		tokio::spawn(
			Server::builder()
				.add_service(health)
				.serve_with_incoming_shutdown(acceptor.incoming(listener), async {
					let _ = stopped.await;
				}),
		);
		Running { addr, _reporter: reporter, _stop: stop }
	}

	/// One health check; `Err` when connecting or the call fails.
	async fn health_check(
		addr: SocketAddr,
		tls: Option<tonic::transport::ClientTlsConfig>,
	) -> Result<(), String> {
		let scheme = if tls.is_some() { "https" } else { "http" };
		let mut endpoint = Channel::from_shared(format!("{scheme}://{addr}")).expect("uri");
		if let Some(tls) = tls {
			endpoint = endpoint.tls_config(tls).expect("client tls config");
		}
		time::timeout(LIMIT, async {
			let channel = endpoint
				.connect()
				.await
				.map_err(|error| error.to_string())?;
			HealthClient::new(channel)
				.check(HealthCheckRequest { service: String::new() })
				.await
				.map(|_| ())
				.map_err(|status| status.to_string())
		})
		.await
		.expect("health check finished in time")
	}

	fn connector(cert_pem: &str, versions: &[&'static SupportedProtocolVersion]) -> TlsConnector {
		let mut roots = RootCertStore::empty();
		for cert in CertificateDer::pem_slice_iter(cert_pem.as_bytes()) {
			roots.add(cert.expect("pem certificate")).expect("root");
		}
		let config =
			ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
				.with_protocol_versions(versions)
				.expect("client versions")
				.with_root_certificates(roots)
				.with_no_client_auth();
		TlsConnector::from(Arc::new(config))
	}

	fn server_name() -> ServerName<'static> {
		ServerName::try_from("127.0.0.1")
			.expect("server name")
			.to_owned()
	}

	fn mismatched_pki() -> Pki {
		let pki = pki(None);
		let (_, other_key) = server_pair();
		std::fs::write(&pki.config.key, other_key).expect("replace key");
		pki
	}

	#[tokio::test]
	async fn missing_key_file_fails_with_tls_error() {
		let pki = pki(None);
		std::fs::remove_file(&pki.config.key).expect("remove key");
		assert!(matches!(Acceptor::load(&pki.config).await, Err(Error::Tls(_))));
	}

	#[tokio::test]
	async fn missing_cert_file_fails_with_tls_error() {
		let pki = pki(None);
		std::fs::remove_file(&pki.config.cert).expect("remove cert");
		assert!(matches!(Acceptor::load(&pki.config).await, Err(Error::Tls(_))));
	}

	#[tokio::test]
	async fn mismatched_cert_and_key_fail_with_tls_error() {
		let pki = mismatched_pki();
		assert!(matches!(Acceptor::load(&pki.config).await, Err(Error::Tls(_))));
	}

	#[tokio::test]
	async fn tls13_client_completes_rpc_and_plaintext_client_is_refused() {
		let pki = pki(None);
		let running = serve(&pki.config).await;
		let ca = write(pki.dir.path(), "ca.pem", &pki.cert_pem);
		let tls = client_tls(&ca, "127.0.0.1", None)
			.await
			.expect("client tls");
		health_check(running.addr, Some(tls))
			.await
			.expect("TLS 1.3 RPC succeeds");
		assert!(health_check(running.addr, None).await.is_err());
	}

	#[tokio::test]
	async fn tls12_only_client_is_refused() {
		let pki = pki(None);
		let acceptor = Acceptor::load(&pki.config).await.expect("acceptor");
		let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
		let addr = listener.local_addr().expect("address");
		let _incoming = acceptor.incoming(listener);
		let tcp = TcpStream::connect(addr).await.expect("connect");
		let handshake = connector(&pki.cert_pem, &[&version::TLS12]).connect(server_name(), tcp);
		let result = time::timeout(LIMIT, handshake)
			.await
			.expect("refusal finished in time");
		assert!(result.is_err());
	}

	#[tokio::test]
	async fn client_ca_rejects_client_without_certificate() {
		let ca = ca();
		let pki = pki(Some(&ca.cert.pem()));
		let running = serve(&pki.config).await;
		let server_ca = write(pki.dir.path(), "ca.pem", &pki.cert_pem);
		let tls = client_tls(&server_ca, "127.0.0.1", None)
			.await
			.expect("client tls");
		assert!(health_check(running.addr, Some(tls)).await.is_err());
	}

	#[tokio::test]
	async fn client_ca_accepts_client_signed_by_ca() {
		let ca = ca();
		let pki = pki(Some(&ca.cert.pem()));
		let running = serve(&pki.config).await;
		let (cert_pem, key_pem) = client_identity(&ca);
		let server_ca = write(pki.dir.path(), "ca.pem", &pki.cert_pem);
		let client_cert = write(pki.dir.path(), "client.pem", &cert_pem);
		let client_key = write(pki.dir.path(), "client.key", &key_pem);
		let tls = client_tls(&server_ca, "127.0.0.1", Some((&client_cert, &client_key)))
			.await
			.expect("client tls");
		health_check(running.addr, Some(tls))
			.await
			.expect("mTLS RPC succeeds");
	}

	/// Complete one TLS 1.3 handshake; return the client's and the server's
	/// exporter values.
	async fn exporters(
		connector: &TlsConnector,
		addr: SocketAddr,
		incoming: &mut super::TlsIncoming,
	) -> ([u8; 32], TlsInfo) {
		use tonic::transport::server::Connected as _;

		let client = async {
			let tcp = TcpStream::connect(addr).await.expect("connect");
			connector
				.connect(server_name(), tcp)
				.await
				.expect("client handshake")
		};
		let (client, server) = time::timeout(LIMIT, async { tokio::join!(client, incoming.next()) })
			.await
			.expect("handshake finished in time");
		let server = server.expect("incoming open").expect("accepted connection");
		let client_value = client
			.get_ref()
			.1
			.export_keying_material([0_u8; 32], EXPORTER_LABEL, Some(&[]))
			.expect("client exporter");
		(client_value, server.connect_info())
	}

	#[tokio::test]
	async fn exporter_matches_between_client_and_server_on_one_connection() {
		let pki = pki(None);
		let acceptor = Acceptor::load(&pki.config).await.expect("acceptor");
		let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
		let addr = listener.local_addr().expect("address");
		let mut incoming = acceptor.incoming(listener);
		let connector = connector(&pki.cert_pem, &[&version::TLS13]);
		let (client, server) = exporters(&connector, addr, &mut incoming).await;
		assert_eq!(client, server.exporter);
		assert_ne!(client, [0_u8; 32]);
	}

	#[tokio::test]
	async fn exporter_differs_across_two_connections() {
		let pki = pki(None);
		let acceptor = Acceptor::load(&pki.config).await.expect("acceptor");
		let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
		let addr = listener.local_addr().expect("address");
		let mut incoming = acceptor.incoming(listener);
		let connector = connector(&pki.cert_pem, &[&version::TLS13]);
		let (first_client, first_server) = exporters(&connector, addr, &mut incoming).await;
		let (second_client, second_server) = exporters(&connector, addr, &mut incoming).await;
		assert_eq!(first_client, first_server.exporter);
		assert_eq!(second_client, second_server.exporter);
		assert_ne!(first_server.exporter, second_server.exporter);
	}
}
