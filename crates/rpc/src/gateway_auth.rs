//! Bearer authentication shared by gateway RPC clients.

use omp_core::{ExposeSecret, SecretString};
use tonic::{Request, Status, metadata::MetadataValue, service::Interceptor, transport::Channel};

/// Adds a gateway bearer token to each RPC when one is configured.
#[derive(Clone, Debug, Default)]
pub struct GatewayBearerInterceptor {
	bearer: Option<SecretString>,
}

impl GatewayBearerInterceptor {
	/// Creates an interceptor for an optional gateway bearer token.
	#[must_use]
	pub const fn new(bearer: Option<SecretString>) -> Self {
		Self { bearer }
	}
}

impl Interceptor for GatewayBearerInterceptor {
	fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
		if let Some(bearer) = &self.bearer {
			let authorization = SecretString::from(format!("Bearer {}", bearer.expose_secret()));
			let value = MetadataValue::try_from(authorization.expose_secret())
				.map_err(|_| Status::invalid_argument("invalid gateway bearer token"))?;
			request.metadata_mut().insert("authorization", value);
		}
		Ok(request)
	}
}

/// A gateway transport and the bearer identity used for every RPC over it.
#[derive(Clone, Debug)]
pub struct GatewayConnection {
	channel:     Channel,
	interceptor: GatewayBearerInterceptor,
}

impl GatewayConnection {
	/// Creates a gateway connection with optional bearer authentication.
	#[must_use]
	pub const fn new(channel: Channel, bearer: Option<SecretString>) -> Self {
		Self { channel, interceptor: GatewayBearerInterceptor::new(bearer) }
	}

	/// Returns the underlying transport channel.
	#[must_use]
	pub fn channel(&self) -> Channel {
		self.channel.clone()
	}

	/// Returns the interceptor to apply to each generated RPC client.
	#[must_use]
	pub fn interceptor(&self) -> GatewayBearerInterceptor {
		self.interceptor.clone()
	}
}

#[cfg(test)]
mod tests {
	use omp_core::SecretString;
	use tonic::{Request, service::Interceptor};

	use super::GatewayBearerInterceptor;

	#[test]
	fn bearer_interceptor_adds_authorization_without_exposing_it_in_debug() {
		let bearer = SecretString::from("gateway-test-token");
		let mut interceptor = GatewayBearerInterceptor::new(Some(bearer));
		let request = interceptor
			.call(Request::new(()))
			.expect("valid bearer is accepted");

		assert_eq!(
			request
				.metadata()
				.get("authorization")
				.and_then(|value| value.to_str().ok()),
			Some("Bearer gateway-test-token"),
		);
		assert!(!format!("{interceptor:?}").contains("gateway-test-token"));
	}

	#[test]
	fn empty_interceptor_does_not_add_authorization() {
		let mut interceptor = GatewayBearerInterceptor::default();
		let request = interceptor
			.call(Request::new(()))
			.expect("empty auth is accepted");
		assert!(request.metadata().get("authorization").is_none());
	}
}
