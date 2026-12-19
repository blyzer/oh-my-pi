//! Gateway schema and capability negotiation.

use omp_core::{Str, str::IntoStr};
use omp_proto::gateway::v1::{
	HelloRequest, HelloResponse, gateway_client::GatewayClient, gateway_server::Gateway,
};
use tonic::{Request, Response, Status, service::Interceptor, transport::Channel};

use crate::Error;

/// Oldest protocol schema understood by this gateway implementation.
pub const MIN_SCHEMA_REV: u32 = 1;

/// Gateway Hello endpoint advertising this server's protocol surface.
#[derive(Clone, Debug)]
pub struct HelloService {
	server_version: Str,
	capabilities:   Vec<Str>,
}

impl HelloService {
	/// Create a Hello endpoint with a server version and advertised
	/// capabilities.
	pub fn new(server_version: impl IntoStr, capabilities: Vec<Str>) -> Self {
		Self { server_version: server_version.into_str(), capabilities }
	}
}

#[tonic::async_trait]
impl Gateway for HelloService {
	#[tracing::instrument(
		level = "debug",
		skip_all,
		fields(rpc.service = "gateway", rpc.method = "hello")
	)]
	async fn hello(
		&self,
		_request: Request<HelloRequest>,
	) -> Result<Response<HelloResponse>, Status> {
		Ok(Response::new(HelloResponse {
			schema_rev:     omp_proto::SCHEMA_REV,
			min_schema_rev: MIN_SCHEMA_REV,
			capabilities:   self.capabilities.iter().map(ToString::to_string).collect(),
			server_version: self.server_version.to_string(),
		}))
	}
}

/// Protocol information negotiated with a remote gateway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Peer {
	/// Schema revision implemented by the server.
	pub schema_rev:     u32,
	/// Capabilities advertised by the server.
	pub capabilities:   Vec<Str>,
	/// Human-readable server build version.
	pub server_version: Str,
}

impl Peer {
	/// Return whether the server advertised `cap`.
	pub fn has(&self, cap: &str) -> bool {
		self
			.capabilities
			.iter()
			.any(|candidate| candidate.as_str() == cap)
	}
}

/// Perform the mandatory Hello handshake and reject incompatible schema
/// revisions.
#[tracing::instrument(
	level = "debug",
	skip_all,
	fields(rpc.service = "gateway", rpc.method = "hello", client = %client, capability_count = capabilities.len())
)]
pub async fn handshake(
	channel: Channel,
	client: &str,
	capabilities: &[&str],
) -> Result<Peer, Error> {
	handshake_at(channel, client, capabilities, omp_proto::SCHEMA_REV).await
}

async fn handshake_at(
	channel: Channel,
	client: &str,
	capabilities: &[&str],
	client_rev: u32,
) -> Result<Peer, Error> {
	let request = hello_request(client, capabilities, client_rev);
	let response = GatewayClient::new(channel)
		.hello(request)
		.await?
		.into_inner();
	peer_from_response(response, client_rev)
}

/// Performs the mandatory Hello handshake through a gateway auth interceptor.
#[tracing::instrument(
	level = "debug",
	skip_all,
	fields(rpc.service = "gateway", rpc.method = "hello", client = %client, capability_count = capabilities.len())
)]
pub async fn handshake_with_interceptor<I>(
	channel: Channel,
	client: &str,
	capabilities: &[&str],
	interceptor: I,
) -> Result<Peer, Error>
where
	I: Interceptor + Clone + Send + Sync + 'static,
{
	let response = GatewayClient::with_interceptor(channel, interceptor)
		.hello(hello_request(client, capabilities, omp_proto::SCHEMA_REV))
		.await?
		.into_inner();
	peer_from_response(response, omp_proto::SCHEMA_REV)
}

fn hello_request(client: &str, capabilities: &[&str], client_rev: u32) -> HelloRequest {
	HelloRequest {
		client:       client.to_owned(),
		schema_rev:   client_rev,
		capabilities: capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
	}
}

fn peer_from_response(response: HelloResponse, client_rev: u32) -> Result<Peer, Error> {
	if response.schema_rev < client_rev {
		tracing::warn!(
			server_schema_rev = response.schema_rev,
			client_schema_rev = client_rev,
			"RPC handshake rejected an older server schema"
		);
		return Err(Error::SchemaTooOld { server: response.schema_rev, client: client_rev });
	}
	if omp_proto::SCHEMA_REV < response.min_schema_rev {
		tracing::warn!(
			server_min_schema_rev = response.min_schema_rev,
			client_schema_rev = omp_proto::SCHEMA_REV,
			"RPC handshake rejected an unsupported client schema"
		);
		return Err(Error::SchemaUnsupported {
			server_min: response.min_schema_rev,
			client:     omp_proto::SCHEMA_REV,
		});
	}

	tracing::debug!(
		server_schema_rev = response.schema_rev,
		capability_count = response.capabilities.len(),
		"RPC handshake completed"
	);
	Ok(Peer {
		schema_rev:     response.schema_rev,
		capabilities:   response
			.capabilities
			.into_iter()
			.map(IntoStr::into_str)
			.collect(),
		server_version: response.server_version.into_str(),
	})
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};

	use omp_core::{IntoStr, SecretString};
	use omp_proto::gateway::v1::gateway_server::{Gateway, GatewayServer};
	use tempfile::TempDir;
	use tonic::transport::Server;
	use tonic_health::pb::{
		HealthCheckRequest, health_check_response::ServingStatus, health_client::HealthClient,
	};

	use super::*;
	use crate::{GatewayBearerInterceptor, health_service, uds};

	async fn serve(path: &Path) {
		let incoming = uds::listen(path).await.expect("test UDS should bind");
		let (reporter, health) = health_service();
		reporter.set_serving::<GatewayServer<HelloService>>().await;
		let hello =
			HelloService::new("test-server", vec!["inference.turn".into_str(), "blob.v1".into_str()]);
		tokio::spawn(async move {
			Server::builder()
				.add_service(health)
				.add_service(GatewayServer::new(hello))
				.serve_with_incoming(incoming)
				.await
				.expect("test server should run");
		});
	}

	async fn serve_authenticated(path: &Path) {
		let incoming = uds::listen(path).await.expect("test UDS should bind");
		tokio::spawn(async move {
			Server::builder()
				.add_service(GatewayServer::new(AuthenticatedHello))
				.serve_with_incoming(incoming)
				.await
				.expect("test server should run");
		});
	}

	#[derive(Clone)]
	struct AuthenticatedHello;

	#[tonic::async_trait]
	impl Gateway for AuthenticatedHello {
		async fn hello(
			&self,
			request: Request<HelloRequest>,
		) -> Result<Response<HelloResponse>, Status> {
			if request
				.metadata()
				.get("authorization")
				.and_then(|value| value.to_str().ok())
				!= Some("Bearer gateway-test-token")
			{
				return Err(Status::unauthenticated("valid bearer required"));
			}
			Ok(Response::new(HelloResponse {
				schema_rev:     omp_proto::SCHEMA_REV,
				min_schema_rev: MIN_SCHEMA_REV,
				capabilities:   vec!["inference.native".to_owned()],
				server_version: "test-server".to_owned(),
			}))
		}
	}

	fn socket(tempdir: &TempDir) -> PathBuf {
		tempdir.path().join("rpc.sock")
	}

	#[tokio::test]
	async fn handshake_reports_server_capabilities() {
		let tempdir = tempfile::tempdir().expect("temporary directory should be created");
		let socket = socket(&tempdir);
		serve(&socket).await;
		let channel = uds::connect(&socket).await.expect("client should connect");
		let peer = handshake(channel, "test-client", &["inference.turn"])
			.await
			.expect("matching revisions should negotiate");

		assert_eq!(peer.schema_rev, omp_proto::SCHEMA_REV);
		assert_eq!(peer.server_version.as_str(), "test-server");
		assert!(peer.has("inference.turn"));
		assert!(peer.has("blob.v1"));
		assert!(!peer.has("search"));
	}

	#[tokio::test]
	async fn authenticated_handshake_sends_bearer_metadata() {
		let tempdir = tempfile::tempdir().expect("temporary directory should be created");
		let socket = socket(&tempdir);
		serve_authenticated(&socket).await;
		let channel = uds::connect(&socket).await.expect("client should connect");
		let peer = handshake_with_interceptor(
			channel.clone(),
			"test-client",
			&["inference.native"],
			GatewayBearerInterceptor::new(Some(SecretString::from("gateway-test-token"))),
		)
		.await
		.expect("the configured bearer reaches the Hello service");
		assert!(peer.has("inference.native"));

		let error = handshake_with_interceptor(
			channel,
			"test-client",
			&[],
			GatewayBearerInterceptor::default(),
		)
		.await
		.expect_err("missing bearer is rejected");
		assert!(matches!(error, Error::Rpc(status) if status.code() == tonic::Code::Unauthenticated));
	}

	#[tokio::test]
	async fn rejects_server_older_than_client() {
		let tempdir = tempfile::tempdir().expect("temporary directory should be created");
		let socket = socket(&tempdir);
		serve(&socket).await;
		let channel = uds::connect(&socket).await.expect("client should connect");
		let client_rev = omp_proto::SCHEMA_REV + 1;
		let error = handshake_at(channel, "new-client", &[], client_rev)
			.await
			.expect_err("newer client must reject this server");

		assert!(matches!(
			error,
			Error::SchemaTooOld { server, client }
				if server == omp_proto::SCHEMA_REV && client == client_rev
		));
	}

	#[tokio::test]
	async fn standard_health_check_is_serving() {
		let tempdir = tempfile::tempdir().expect("temporary directory should be created");
		let socket = socket(&tempdir);
		serve(&socket).await;
		let channel = uds::connect(&socket).await.expect("client should connect");
		let response = HealthClient::new(channel)
			.check(HealthCheckRequest { service: String::new() })
			.await
			.expect("health check should succeed")
			.into_inner();

		assert_eq!(response.status, ServingStatus::Serving as i32);
	}
}
