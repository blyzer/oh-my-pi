//! Per-class RPC policy enforcement for the gateway listeners.
//!
//! ADR 0039 Q6a splits the gateway surface into an inference plane (safe for
//! per-client tokens) and an operator plane (credential administration,
//! session control). [`crate::policy::authorize`] is the single decision
//! function; this module adapts it to a Tower service boundary where the full
//! gRPC path is available before a handler runs.
//!
//! Caller identity comes from the transport, never from wire fields:
//!
//! - a [`ClientContext`] resolved from the bearer token maps its
//!   [`ClientClass`] onto [`Caller`];
//! - owner UDS requests receive a server-created owner context;
//! - TLS TCP downgrades operator identities to inference authority.
//!
//! The transport is fixed when the listener is built, so it is a parameter
//! rather than something sniffed from the connection.

use std::{
	future::{Ready, ready},
	sync::Arc,
	task::{Context, Poll},
};

use futures::future::Either;
use http::{Request, Response};
use omp_rpc::policy::{Caller, RpcAuthorizationError, Transport, authorize};
use tonic::{Status, body::Body};
use tower::{Layer, Service};

use crate::identity::{ClientClass, ClientContext, PrincipalTable};

/// Returns the caller a resolved client context represents.
fn caller_of(context: &ClientContext) -> Caller {
	match context.class() {
		ClientClass::Operator => Caller::Owner,
		ClientClass::Inference => Caller::Inference,
	}
}

/// Builds the class-policy adapter for tests and generated-service boundaries.
///
/// The returned closure runs after authentication interceptors, so a
/// [`ClientContext`] is present whenever the principal table resolved one.
/// Requests the policy refuses answer `permission_denied`; paths the policy
/// does not classify answer `unimplemented`, failing closed.
pub fn class_policy(
	transport: Transport,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone {
	move |request| {
		let caller = request
			.extensions()
			.get::<ClientContext>()
			.map(caller_of)
			.unwrap_or(if transport == Transport::OwnerUds {
				Caller::Owner
			} else {
				Caller::Inference
			});
		match authorize(caller, transport, request.uri().path()) {
			Ok(_) => Ok(request),
			Err(RpcAuthorizationError::Denied) => {
				tracing::warn!(
					rpc.path = request.uri().path(),
					caller = ?caller,
					transport = ?transport,
					"gateway RPC denied by class policy"
				);
				Err(Status::permission_denied("RPC denied by the class policy"))
			},
			Err(RpcAuthorizationError::Unclassified) => {
				tracing::warn!(
					rpc.path = request.uri().path(),
					"gateway RPC is not classified by the class policy"
				);
				Err(Status::unimplemented("RPC is not classified"))
			},
		}
	}
}

/// Tower layer that authenticates a gateway request, inserts its principal,
/// and applies the per-method policy before tonic dispatches the RPC.
#[derive(Clone)]
pub struct GatewayPolicyLayer {
	transport:  Transport,
	principals: Option<Arc<PrincipalTable>>,
}

impl GatewayPolicyLayer {
	/// Creates a policy layer for one fixed listener transport. Owner UDS
	/// listeners pass `None`; TCP listeners pass their digest-keyed table.
	#[must_use]
	pub fn new(transport: Transport, principals: Option<Arc<PrincipalTable>>) -> Self {
		Self { transport, principals }
	}
}

impl<S> Layer<S> for GatewayPolicyLayer {
	type Service = GatewayPolicyService<S>;

	fn layer(&self, inner: S) -> Self::Service {
		GatewayPolicyService { inner, transport: self.transport, principals: self.principals.clone() }
	}
}

/// Request-path authorization wrapper. The gRPC path is available here, but
/// not in tonic's generated-service interceptor.
#[derive(Clone)]
pub struct GatewayPolicyService<S> {
	inner:      S,
	transport:  Transport,
	principals: Option<Arc<PrincipalTable>>,
}

impl<S, B> Service<Request<B>> for GatewayPolicyService<S>
where
	S: Service<Request<B>, Response = Response<Body>>,
{
	type Error = S::Error;
	type Future = Either<S::Future, Ready<Result<Self::Response, Self::Error>>>;
	type Response = Response<Body>;

	fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		self.inner.poll_ready(context)
	}

	fn call(&mut self, mut request: Request<B>) -> Self::Future {
		let context = match &self.principals {
			Some(principals) => {
				let token = request
					.headers()
					.get(http::header::AUTHORIZATION)
					.and_then(|value| value.to_str().ok())
					.and_then(|value| value.strip_prefix("Bearer "));
				let Some(token) = token else {
					return Either::Right(ready(Ok(Status::unauthenticated(
						"valid gateway bearer token required",
					)
					.into_http())));
				};
				let Some(context) = principals.resolve(token) else {
					tracing::warn!("gateway authentication denied");
					return Either::Right(ready(Ok(Status::unauthenticated(
						"valid gateway bearer token required",
					)
					.into_http())));
				};
				if self.transport == Transport::TlsTcp {
					context.inference_only()
				} else {
					context
				}
			},
			None if self.transport == Transport::OwnerUds => ClientContext::owner_local(),
			None => {
				tracing::error!(transport = ?self.transport, "gateway policy has no principal table");
				return Either::Right(ready(Ok(Status::unauthenticated(
					"gateway principal table is unavailable",
				)
				.into_http())));
			},
		};
		let caller = caller_of(&context);
		match authorize(caller, self.transport, request.uri().path()) {
			Ok(_) => {
				request.extensions_mut().insert(context);
				Either::Left(self.inner.call(request))
			},
			Err(RpcAuthorizationError::Denied) => {
				tracing::warn!(
					rpc.path = request.uri().path(),
					client_id = context.client_id().as_str(),
					caller = ?caller,
					transport = ?self.transport,
					"gateway RPC denied by class policy"
				);
				Either::Right(ready(Ok(
					Status::permission_denied("RPC denied by the class policy").into_http()
				)))
			},
			Err(RpcAuthorizationError::Unclassified) => {
				tracing::warn!(
					rpc.path = request.uri().path(),
					"gateway RPC is not classified by the class policy"
				);
				Either::Right(ready(Ok(Status::unimplemented("RPC is not classified").into_http())))
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{
		convert::Infallible,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
	};

	use omp_core::{Hash32, SecretString};
	use omp_rpc::policy::Transport;
	use tower::{Layer, ServiceExt};

	use super::{GatewayPolicyLayer, class_policy};
	use crate::identity::{ClientClass, ClientContext, ClientGrants, PrincipalTable};

	fn context(class: ClientClass) -> ClientContext {
		ClientContext::new_for_test("client", class, ClientGrants::default())
	}

	fn request(path: &str) -> http::Request<()> {
		let mut request = http::Request::new(());
		*request.uri_mut() = format!("http://localhost{path}").parse().unwrap();
		request
	}

	#[test]
	fn owner_context_reaches_operator_surface_on_owner_transport() {
		let mut policy = class_policy(Transport::OwnerUds);
		let mut req = request("/omp.auth.v1.Auth/ListCredentials");
		req.extensions_mut().insert(context(ClientClass::Operator));
		assert!(policy(req).is_ok());
	}

	#[test]
	fn inference_context_cannot_reach_operator_surface() {
		let mut policy = class_policy(Transport::OwnerUds);
		let mut req = request("/omp.auth.v1.Auth/DeleteCredential");
		req.extensions_mut().insert(context(ClientClass::Inference));
		let status = policy(req).expect_err("operator RPC must be denied");
		assert_eq!(status.code(), tonic::Code::PermissionDenied);
	}

	#[test]
	fn inference_context_reaches_inference_surface() {
		let mut policy = class_policy(Transport::LoopbackTcp);
		let mut req = request("/omp.inference.v1.Inference/Generate");
		req.extensions_mut().insert(context(ClientClass::Inference));
		assert!(policy(req).is_ok());
	}

	#[test]
	fn reveal_is_denied_on_tcp_even_for_owner() {
		for transport in [Transport::LoopbackTcp, Transport::TlsTcp] {
			let mut policy = class_policy(transport);
			let mut req = request("/omp.auth.v1.Auth/RevealCredential");
			req.extensions_mut().insert(context(ClientClass::Operator));
			let status = policy(req).expect_err("reveal must stay off TCP");
			assert_eq!(status.code(), tonic::Code::PermissionDenied);
		}
	}

	#[test]
	fn owner_is_denied_everything_on_tls_tcp() {
		let mut policy = class_policy(Transport::TlsTcp);
		let mut req = request("/omp.inference.v1.Inference/Generate");
		req.extensions_mut().insert(context(ClientClass::Operator));
		assert!(policy(req).is_err());
	}

	#[test]
	fn unclassified_path_fails_closed() {
		let mut policy = class_policy(Transport::OwnerUds);
		let status =
			policy(request("/no.such.Service/Method")).expect_err("unclassified path must fail");
		assert_eq!(status.code(), tonic::Code::Unimplemented);
	}

	#[test]
	fn missing_context_is_owner_on_the_owner_socket() {
		let mut policy = class_policy(Transport::OwnerUds);
		assert!(policy(request("/omp.session.v1.SessionControl/List")).is_ok());
	}

	#[test]
	fn principal_table_resolves_legacy_token_to_operator() {
		let table = PrincipalTable::legacy(&SecretString::from("legacy-token"));
		let context = table
			.resolve("legacy-token")
			.expect("legacy token resolves");
		assert_eq!(context.class(), ClientClass::Operator);
		assert!(table.resolve("wrong-token").is_none());
	}

	#[tokio::test]
	async fn inference_bearer_cannot_reach_auth_administration_through_service_layer() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let clients_path = directory.path().join("clients.json");
		let digest = Hash32::sum(b"inference-token").to_hex();
		std::fs::write(
			&clients_path,
			format!(
				r#"{{"clients":[{{"client_id":"worker-1","token_sha256":"{}","class":"inference"}}]}}"#,
				digest.as_str()
			),
		)
		.expect("write clients table");
		let table = Arc::new(PrincipalTable::empty());
		table.load_file(&clients_path).expect("load clients table");
		let called = Arc::new(AtomicUsize::new(0));
		let called_service = Arc::clone(&called);
		let service = tower::service_fn(move |request: http::Request<tonic::body::Body>| {
			let called = Arc::clone(&called_service);
			async move {
				assert!(request.extensions().get::<ClientContext>().is_some());
				called.fetch_add(1, Ordering::SeqCst);
				Ok::<_, Infallible>(http::Response::new(tonic::body::Body::empty()))
			}
		});
		let service = GatewayPolicyLayer::new(Transport::LoopbackTcp, Some(table)).layer(service);
		let request = http::Request::builder()
			.uri("http://localhost/omp.auth.v1.Auth/DeleteCredential")
			.header("authorization", "Bearer inference-token")
			.body(tonic::body::Body::empty())
			.expect("request");

		let response = service.oneshot(request).await.expect("policy response");
		assert_eq!(response.headers().get("grpc-status").unwrap(), "7");
		assert_eq!(called.load(Ordering::SeqCst), 0);
	}
}
