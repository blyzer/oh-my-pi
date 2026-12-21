//! Owner-local and bearer-authenticated TCP OMP daemon endpoints.
use std::{
	fmt::{self, Display},
	net::{AddrParseError, IpAddr, SocketAddr},
	path::{Path, PathBuf},
	str::FromStr,
	time::Duration,
};

use omp_core::{SecretString, Str};
use omp_rpc::GatewayConnection;
use tonic::{
	Code, transport,
	transport::{Channel, ClientTlsConfig},
};

/// Capability a gateway must advertise in its Hello to serve chat inference.
pub const GATEWAY_INFERENCE_CAPABILITY: &str = "inference.native";

/// Capability an off-loopback gateway must advertise so the client can refuse
/// an older server (ADR 0039 Q6a S5).
pub const GATEWAY_CLIENT_IDENTITY_CAPABILITY: &str = "gateway.client-identity.v1";

/// Client name sent in the Hello that `chat --gateway` performs.
const CHAT_CLIENT_NAME: &str = "omp-chat";

/// Longest time `chat --gateway` waits for the gateway's Hello reply.
const GATEWAY_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// RPC endpoint represented by an owner-local socket/pipe or authenticated TCP.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalEndpoint {
	/// Unix-domain socket path or Windows named-pipe name.
	Local(PathBuf),
	/// TCP listener address. Production TCP listeners require bearer auth.
	Tcp(SocketAddr),
}

impl LocalEndpoint {
	/// Creates a TCP endpoint.
	pub const fn tcp(address: SocketAddr) -> Self {
		Self::Tcp(address)
	}

	/// Borrows the operating-system endpoint path.
	///
	/// # Panics
	///
	/// Panics when called for a TCP endpoint.
	pub fn as_path(&self) -> &Path {
		match self {
			Self::Local(path) => path,
			Self::Tcp(_) => panic!("TCP endpoint has no filesystem path"),
		}
	}

	/// Returns the TCP address, if this endpoint uses TCP.
	pub const fn as_tcp_addr(&self) -> Option<SocketAddr> {
		match self {
			Self::Local(_) => None,
			Self::Tcp(address) => Some(*address),
		}
	}

	/// Dials a TCP endpoint over TLS with the client configuration `tls`. Used
	/// for a gateway on a non-loopback address, where plaintext is refused.
	pub async fn connect_tls(&self, tls: ClientTlsConfig) -> Result<Channel, EndpointConnectError> {
		match self {
			Self::Local(_) => Err(EndpointConnectError::TlsOnLocal),
			Self::Tcp(address) => transport::Endpoint::from_shared(format!("https://{address}"))
				.map_err(EndpointConnectError::Uri)?
				.tls_config(tls)
				.map_err(EndpointConnectError::Tls)?
				.connect()
				.await
				.map_err(EndpointConnectError::Tcp),
		}
	}

	/// Connects to either supported endpoint transport.
	#[tracing::instrument(
		name = "endpoint_connect",
		level = "debug",
		skip_all,
		fields(endpoint = %self)
	)]
	pub async fn connect(&self) -> Result<Channel, EndpointConnectError> {
		match self {
			Self::Local(path) => omp_rpc::uds::connect(path)
				.await
				.map_err(EndpointConnectError::Local),
			Self::Tcp(address) => transport::Endpoint::from_shared(format!("http://{address}"))
				.map_err(EndpointConnectError::Uri)?
				.connect()
				.await
				.map_err(EndpointConnectError::Tcp),
		}
	}

	/// Connects `chat --gateway` and validates the gateway's Hello before any
	/// inference call. Fails closed when the Hello is missing, the schema
	/// revisions are incompatible, or the gateway does not advertise
	/// [`GATEWAY_INFERENCE_CAPABILITY`].
	pub async fn connect_inference_gateway(
		&self,
		bearer: Option<SecretString>,
	) -> Result<GatewayConnection, GatewayHelloError> {
		self
			.connect_inference_gateway_within(GATEWAY_HELLO_TIMEOUT, bearer)
			.await
	}

	async fn connect_inference_gateway_within(
		&self,
		timeout: Duration,
		bearer: Option<SecretString>,
	) -> Result<GatewayConnection, GatewayHelloError> {
		if !gateway_plaintext_allowed(self) {
			return Err(GatewayHelloError::PlaintextNonLoopback { endpoint: self.to_string() });
		}
		let channel = self.connect().await.map_err(GatewayHelloError::Connect)?;
		let connection = GatewayConnection::new(channel, bearer);
		let hello = omp_rpc::handshake_with_interceptor(
			connection.channel(),
			CHAT_CLIENT_NAME,
			&[GATEWAY_INFERENCE_CAPABILITY],
			connection.interceptor(),
		);
		let peer = match tokio::time::timeout(timeout, hello).await {
			Err(_) => {
				return Err(GatewayHelloError::HelloTimeout { endpoint: self.to_string(), timeout });
			},
			Ok(Err(omp_rpc::Error::Rpc(status))) if status.code() == Code::Unimplemented => {
				return Err(GatewayHelloError::HelloMissing { endpoint: self.to_string() });
			},
			Ok(Err(error)) => return Err(GatewayHelloError::Handshake(error)),
			Ok(Ok(peer)) => peer,
		};
		if !peer.has(GATEWAY_INFERENCE_CAPABILITY) {
			return Err(GatewayHelloError::MissingCapability {
				capability:     GATEWAY_INFERENCE_CAPABILITY,
				server_version: peer.server_version.to_string(),
			});
		}
		Ok(connection)
	}
}

impl From<PathBuf> for LocalEndpoint {
	fn from(path: PathBuf) -> Self {
		Self::Local(path)
	}
}

impl Display for LocalEndpoint {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Local(path) => path.display().fmt(formatter),
			Self::Tcp(address) => write!(formatter, "tcp://{address}"),
		}
	}
}

/// A local endpoint could not be parsed.
#[derive(Clone, Debug, thiserror::Error)]
pub enum EndpointParseError {
	/// A filesystem endpoint was empty.
	#[error("local OMP endpoint cannot be empty")]
	Empty,
	/// A `tcp://` endpoint did not contain a valid socket address.
	#[error("OMP TCP endpoint address is invalid")]
	InvalidTcp(#[source] AddrParseError),
}

/// Connecting to a local or TCP endpoint failed.
#[derive(Debug, thiserror::Error)]
pub enum EndpointConnectError {
	/// Owner-local transport connection failed.
	#[error("could not connect to owner-local OMP endpoint")]
	Local(#[source] omp_rpc::Error),
	/// TCP endpoint URI construction failed.
	#[error("OMP TCP endpoint URI is invalid")]
	Uri(#[source] transport::Error),
	/// TCP transport connection failed.
	#[error("could not connect to OMP TCP endpoint")]
	Tcp(#[source] transport::Error),
	/// TLS configuration for the TCP endpoint is invalid.
	#[error("OMP TCP endpoint TLS configuration is invalid")]
	Tls(#[source] transport::Error),
	/// TLS was requested for a local socket endpoint, which has no TLS.
	#[error("TLS applies only to TCP OMP endpoints")]
	TlsOnLocal,
}

/// A `chat --gateway` connection was refused before any inference call.
#[derive(Debug, thiserror::Error)]
pub enum GatewayHelloError {
	/// The gateway endpoint could not be reached.
	#[error("could not connect to OMP gateway")]
	Connect(#[source] EndpointConnectError),
	/// The gateway does not implement the Hello endpoint, so its schema is
	/// unknown.
	#[error("OMP gateway {endpoint} does not implement the Hello handshake")]
	HelloMissing {
		/// Endpoint that answered without a Hello service.
		endpoint: String,
	},
	/// The gateway did not answer its Hello within the deadline.
	#[error("OMP gateway {endpoint} did not answer the Hello handshake within {timeout:?}")]
	HelloTimeout {
		/// Endpoint that stayed silent.
		endpoint: String,
		/// Deadline that elapsed.
		timeout:  Duration,
	},
	/// The Hello exchange failed, or the gateway's schema revision is
	/// incompatible.
	#[error("OMP gateway Hello handshake failed")]
	Handshake(#[source] omp_rpc::Error),
	/// A non-loopback TCP gateway was asked to connect in plaintext.
	#[error("OMP gateway {endpoint} refuses a non-loopback plaintext connection")]
	PlaintextNonLoopback {
		/// Endpoint that was not a true loopback address.
		endpoint: String,
	},
	/// The gateway identified itself without the inference capability.
	#[error("OMP gateway {server_version} does not advertise the `{capability}` capability")]
	MissingCapability {
		/// Capability the gateway must advertise.
		capability:     &'static str,
		/// Build version the gateway reported.
		server_version: String,
	},
}

/// Plaintext TCP is allowed only for a true loopback address. IPv4-mapped
/// loopback is not loopback. A Unix socket is local.
fn gateway_plaintext_allowed(endpoint: &LocalEndpoint) -> bool {
	match endpoint {
		LocalEndpoint::Local(_) => true,
		LocalEndpoint::Tcp(address) => is_true_loopback(address.ip()),
	}
}

fn is_true_loopback(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(v4) => v4.is_loopback(),
		IpAddr::V6(v6) => v6.is_loopback() && v6.to_ipv4_mapped().is_none(),
	}
}

/// An off-loopback gateway without the client-identity capability is refused.
fn older_gateway_refused_off_loopback(
	endpoint: &LocalEndpoint,
	capabilities: &[impl AsRef<str>],
) -> bool {
	!gateway_plaintext_allowed(endpoint)
		&& !capabilities
			.iter()
			.any(|capability| capability.as_ref() == GATEWAY_CLIENT_IDENTITY_CAPABILITY)
}

impl FromStr for LocalEndpoint {
	type Err = EndpointParseError;

	fn from_str(value: &str) -> Result<Self, Self::Err> {
		if value.is_empty() {
			return Err(EndpointParseError::Empty);
		}
		if let Some(address) = value.strip_prefix("tcp://") {
			return address
				.parse()
				.map(Self::Tcp)
				.map_err(EndpointParseError::InvalidTcp);
		}
		if let Some(name) = value.strip_prefix("npipe://./pipe/") {
			#[cfg(windows)]
			return Ok(Self::Local(PathBuf::from(format!(r"\\.\pipe\{name}"))));
			#[cfg(not(windows))]
			return Ok(Self::Local(PathBuf::from(name)));
		}
		Ok(Self::Local(PathBuf::from(value)))
	}
}

impl From<&Path> for LocalEndpoint {
	fn from(path: &Path) -> Self {
		Self::Local(path.to_owned())
	}
}

impl From<Str> for LocalEndpoint {
	fn from(value: Str) -> Self {
		Self::Local(PathBuf::from(value.as_str()))
	}
}

#[cfg(test)]
mod tests {
	use std::net::{IpAddr, Ipv4Addr, SocketAddr};

	use omp_core::{SecretString, Str};
	use omp_proto::gateway::v1::{
		HelloRequest, HelloResponse,
		gateway_server::{Gateway, GatewayServer},
	};
	use omp_rpc::HelloService;
	use tokio::net::TcpListener;
	use tokio_stream::wrappers::TcpListenerStream;
	use tonic::{Request, Response, Status, transport::server::Router};

	use super::{
		GATEWAY_CLIENT_IDENTITY_CAPABILITY, GatewayHelloError, LocalEndpoint,
		older_gateway_refused_off_loopback,
	};

	#[test]
	fn tcp_uri_round_trips_as_typed_endpoint() {
		let endpoint: LocalEndpoint = "tcp://127.0.0.1:4000".parse().expect("TCP endpoint");
		assert_eq!(
			endpoint.as_tcp_addr(),
			Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4000)),
		);
		assert_eq!(endpoint.to_string(), "tcp://127.0.0.1:4000");
	}

	/// Gateway whose Hello reply is fully controlled by the test.
	#[derive(Clone)]
	struct StubGateway {
		schema_rev:     u32,
		min_schema_rev: u32,
		capabilities:   Vec<String>,
	}

	#[tonic::async_trait]
	impl Gateway for StubGateway {
		async fn hello(
			&self,
			_request: Request<HelloRequest>,
		) -> Result<Response<HelloResponse>, Status> {
			Ok(Response::new(HelloResponse {
				schema_rev:     self.schema_rev,
				min_schema_rev: self.min_schema_rev,
				capabilities:   self.capabilities.clone(),
				server_version: "stub".to_owned(),
			}))
		}
	}

	/// Gateway that never answers Hello.
	#[derive(Clone)]
	struct SilentGateway;

	#[tonic::async_trait]
	impl Gateway for SilentGateway {
		async fn hello(
			&self,
			_request: Request<HelloRequest>,
		) -> Result<Response<HelloResponse>, Status> {
			std::future::pending().await
		}
	}

	async fn serve(router: Router) -> LocalEndpoint {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("bind loopback");
		let address = listener.local_addr().expect("listener address");
		tokio::spawn(router.serve_with_incoming(TcpListenerStream::new(listener)));
		LocalEndpoint::tcp(address)
	}

	fn stub(schema_rev: u32, min_schema_rev: u32, capabilities: &[&str]) -> Router {
		tonic::transport::Server::builder().add_service(GatewayServer::new(StubGateway {
			schema_rev,
			min_schema_rev,
			capabilities: capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
		}))
	}

	#[tokio::test]
	async fn gateway_with_inference_capability_is_accepted() {
		let hello =
			HelloService::new("test", vec![Str::new_static(super::GATEWAY_INFERENCE_CAPABILITY)]);
		let router = tonic::transport::Server::builder().add_service(GatewayServer::new(hello));
		let endpoint = serve(router).await;
		endpoint
			.connect_inference_gateway(None)
			.await
			.expect("a gateway advertising inference is accepted");
	}

	#[tokio::test]
	async fn non_loopback_plaintext_gateway_endpoint_is_refused_before_connect() {
		let endpoint = LocalEndpoint::tcp("8.8.8.8:443".parse().unwrap());
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("non-loopback plaintext must not connect");
		assert!(matches!(error, GatewayHelloError::PlaintextNonLoopback { .. }));
	}

	#[test]
	fn older_gateway_without_the_identity_capability_is_refused_off_loopback() {
		let remote = LocalEndpoint::tcp("8.8.8.8:443".parse().unwrap());
		let loopback = LocalEndpoint::tcp("127.0.0.1:1".parse().unwrap());
		let mapped = LocalEndpoint::tcp("[::ffff:127.0.0.1]:1".parse().unwrap());
		assert!(older_gateway_refused_off_loopback(&remote, &["inference.native"]));
		assert!(!older_gateway_refused_off_loopback(&remote, &[
			"inference.native",
			GATEWAY_CLIENT_IDENTITY_CAPABILITY
		],));
		assert!(!older_gateway_refused_off_loopback(&loopback, &["inference.native"]));
		assert!(older_gateway_refused_off_loopback(&mapped, &["inference.native"]));
	}

	#[tokio::test]
	async fn authenticated_gateway_hello_is_rejected_without_a_bearer() {
		let endpoint = serve(
			tonic::transport::Server::builder()
				.add_service(GatewayServer::new(AuthenticatedStubGateway)),
		)
		.await;
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("an authenticated gateway must reject a missing bearer");
		assert!(
			matches!(error, GatewayHelloError::Handshake(omp_rpc::Error::Rpc(status)) if status.code() == tonic::Code::Unauthenticated)
		);
	}

	#[tokio::test]
	async fn authenticated_gateway_hello_accepts_the_configured_bearer() {
		let endpoint = serve(
			tonic::transport::Server::builder()
				.add_service(GatewayServer::new(AuthenticatedStubGateway)),
		)
		.await;
		endpoint
			.connect_inference_gateway(Some(SecretString::from("gateway-test-token")))
			.await
			.expect("a matching bearer authenticates the gateway Hello");
	}

	#[derive(Clone)]
	struct AuthenticatedStubGateway;

	#[tonic::async_trait]
	impl Gateway for AuthenticatedStubGateway {
		async fn hello(
			&self,
			request: Request<HelloRequest>,
		) -> Result<Response<HelloResponse>, Status> {
			if request
				.metadata()
				.get("authorization")
				.map(|value| value.as_bytes())
				!= Some(b"Bearer gateway-test-token".as_slice())
			{
				return Err(Status::unauthenticated("valid bearer required"));
			}
			Ok(Response::new(HelloResponse {
				schema_rev:     omp_proto::SCHEMA_REV,
				min_schema_rev: 1,
				capabilities:   vec![super::GATEWAY_INFERENCE_CAPABILITY.to_owned()],
				server_version: "stub".to_owned(),
			}))
		}
	}

	#[tokio::test]
	async fn gateway_with_older_schema_revision_is_refused() {
		let endpoint = serve(stub(0, 0, &[super::GATEWAY_INFERENCE_CAPABILITY])).await;
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("an older schema revision is refused");
		assert!(matches!(error, GatewayHelloError::Handshake(omp_rpc::Error::SchemaTooOld { .. })));
	}

	#[tokio::test]
	async fn gateway_requiring_a_newer_schema_is_refused() {
		let endpoint = serve(stub(omp_proto::SCHEMA_REV, omp_proto::SCHEMA_REV + 1, &[
			super::GATEWAY_INFERENCE_CAPABILITY,
		]))
		.await;
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("a gateway minimum above this client is refused");
		assert!(matches!(
			error,
			GatewayHelloError::Handshake(omp_rpc::Error::SchemaUnsupported { .. })
		));
	}

	#[tokio::test]
	async fn gateway_with_wrong_identity_is_refused() {
		let endpoint = serve(stub(omp_proto::SCHEMA_REV, 1, &["auth", "gateway.forward"])).await;
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("a gateway without the inference capability is refused");
		assert!(matches!(
			error,
			GatewayHelloError::MissingCapability { capability, .. }
				if capability == super::GATEWAY_INFERENCE_CAPABILITY
		));
	}

	#[tokio::test]
	async fn endpoint_without_hello_service_is_refused() {
		let (_reporter, health) = tonic_health::server::health_reporter();
		let endpoint = serve(tonic::transport::Server::builder().add_service(health)).await;
		let error = endpoint
			.connect_inference_gateway(None)
			.await
			.expect_err("an endpoint without a Hello service is refused");
		assert!(matches!(error, GatewayHelloError::HelloMissing { .. }));
	}

	#[tokio::test]
	async fn silent_gateway_times_out_instead_of_hanging() {
		let endpoint =
			serve(tonic::transport::Server::builder().add_service(GatewayServer::new(SilentGateway)))
				.await;
		let error = endpoint
			.connect_inference_gateway_within(std::time::Duration::from_millis(200), None)
			.await
			.expect_err("a silent gateway is refused at the deadline");
		assert!(matches!(error, GatewayHelloError::HelloTimeout { .. }));
	}
}
