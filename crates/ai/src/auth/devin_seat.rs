//! Devin seat-key exchange for the sealed Devin transport.
//!
//! A non-expiring `sk-ws-` seat key is not accepted by the Devin transport as
//! it stands. Upstream trades it for a user JWT with `GetUserJwt`, then sends
//! the seat key and the JWT together in the sealed protobuf metadata. This
//! shaper performs that exchange, keeps the JWT in memory until shortly before
//! it expires, and hands the sealed body a composite secret. Session tokens and
//! every other secret pass through unchanged.

use std::{
	io::Read as _,
	sync::Arc,
	time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use flate2::read::GzDecoder;
use futures::{
	FutureExt as _,
	future::{BoxFuture, Either, ready},
};
use omp_catalog::ProviderId;
use omp_core::{ExposeSecret as _, FastHashMap, SecretString, base64_url};
use parking_lot::Mutex;
use prost::Message as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::{
	github_copilot::ShapeProbeFuture,
	shape::{ProviderShapeFuture, ShapedCredential},
};
use crate::{
	codec::devin::{SEAT_PREFIX, auth_pb, codeium_common_pb},
	transport::http::{UnaryPostError, unary_connect_post},
};

/// Seat keys this shaper exchanges: the Windsurf-issued raw form.
const SEAT_KEY_PREFIX: &str = "sk-ws-";
/// The `GetUserJwt` unary RPC on the Devin API host.
const GET_USER_JWT_PATH: &str = "/exa.auth_pb.AuthService/GetUserJwt";
/// The Devin CLI identity upstream sends with `GetUserJwt`.
const IDE_NAME: &str = "devin-cli";
const IDE_TYPE: &str = "chisel";
const IDE_VERSION: &str = "3000.12.57";
const EXTENSION_NAME: &str = "chisel";
const EXTENSION_VERSION: &str = "3000.12.57";
const LOCALE: &str = "en";
/// Upper bound for one exchange, also applied when the route sets no deadline.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
/// A cached JWT is refreshed this long before its own expiry.
const REFRESH_MARGIN: Duration = Duration::from_secs(60);
/// Largest decompressed reply a gzipped `GetUserJwt` answer may expand to.
const DECODED_REPLY_LIMIT: u64 = 64 * 1024;

/// The `os` value official Devin clients announce on this platform.
const fn platform_os() -> &'static str {
	if cfg!(target_os = "macos") {
		"darwin"
	} else if cfg!(windows) {
		"windows"
	} else {
		"linux"
	}
}

/// Failure of one seat-key exchange. The shaper turns every variant into an
/// empty sealed secret, which the sealed body refuses before any request.
#[derive(Debug, thiserror::Error)]
pub enum DevinSeatError {
	/// The exchange request could not be sent or its reply read.
	#[error("Devin GetUserJwt request failed")]
	Post(#[from] UnaryPostError),
	/// The exchange answered a non-success HTTP status.
	#[error("Devin GetUserJwt answered HTTP {status}")]
	Status {
		/// The HTTP status the exchange answered.
		status: u16,
	},
	/// The reply was neither bare nor gzipped protobuf.
	#[error("Devin GetUserJwt reply is not a GetUserJwtResponse")]
	Malformed,
	/// The reply carried no user JWT.
	#[error("Devin GetUserJwt reply carried no user JWT")]
	EmptyUserJwt,
	/// The exchange did not finish within its deadline.
	#[error("Devin GetUserJwt exchange timed out")]
	Timeout,
}

/// The bounded unary POST the seat exchange sends, behind a seam so tests run
/// without a network.
pub trait DevinUnaryClient: Send + Sync {
	/// Posts `body` to `uri` and returns the HTTP status with the reply bytes.
	fn post(&self, uri: String, body: Bytes) -> BoxFuture<'_, Result<(u16, Bytes), UnaryPostError>>;
}

/// The production unary client, over the pooled rustls transport.
#[derive(Clone, Copy, Debug, Default)]
pub struct PooledDevinUnaryClient;

impl DevinUnaryClient for PooledDevinUnaryClient {
	fn post(&self, uri: String, body: Bytes) -> BoxFuture<'_, Result<(u16, Bytes), UnaryPostError>> {
		async move { unary_connect_post(&uri, body).await }.boxed()
	}
}

/// A user JWT held in memory until shortly before its own expiry.
struct CachedUserJwt {
	user_jwt:    SecretString,
	valid_until: SystemTime,
}

/// Exchanges a Devin seat key for a user JWT and shapes the sealed credential.
pub struct DevinSeatShaper {
	provider: ProviderId,
	client:   Arc<dyn DevinUnaryClient>,
	sessions: Mutex<FastHashMap<[u8; 32], CachedUserJwt>>,
}

#[derive(Deserialize)]
struct JwtClaims {
	exp: Option<u64>,
}

impl DevinSeatShaper {
	/// Constructs a shaper that exchanges seat keys through `client`.
	pub fn new(client: Arc<dyn DevinUnaryClient>) -> Self {
		Self {
			provider: ProviderId::from("devin"),
			client,
			sessions: Mutex::new(FastHashMap::default()),
		}
	}

	/// Returns the provider this shaper rewrites.
	pub fn provider(&self) -> &ProviderId<str> {
		&self.provider
	}

	/// Shapes one credential for `route_base_url`.
	///
	/// A `sk-ws-` seat key becomes the composite sealed secret. A failed
	/// exchange becomes an empty secret, which the sealed body refuses. Every
	/// other secret passes through unchanged, without a request.
	pub fn shape<'a>(
		&'a self,
		raw: &'a SecretString,
		route_base_url: &'a str,
		deadline: Option<Instant>,
	) -> ProviderShapeFuture<'a> {
		let seat_key = raw.expose_secret();
		if !seat_key.starts_with(SEAT_KEY_PREFIX) {
			return Either::Left(ready(None));
		}
		let timeout = deadline.map_or(EXCHANGE_TIMEOUT, |deadline| {
			deadline
				.saturating_duration_since(Instant::now())
				.min(EXCHANGE_TIMEOUT)
		});
		Either::Right(ShapeProbeFuture::new(
			async move {
				let secret = match self.user_jwt(seat_key, route_base_url, timeout).await {
					Ok(user_jwt) => SecretString::from(format!(
						"{SEAT_PREFIX}{}${}",
						user_jwt.expose_secret(),
						seat_key
					)),
					Err(_) => {
						tracing::warn!("Devin seat-key exchange failed; the request is refused");
						SecretString::from(String::new())
					},
				};
				Some(ShapedCredential { secret: Some(secret), endpoint_override: None })
			}
			.boxed(),
		))
	}

	/// Returns the user JWT for `seat_key`, from memory while it is still valid.
	async fn user_jwt(
		&self,
		seat_key: &str,
		route_base_url: &str,
		timeout: Duration,
	) -> Result<SecretString, DevinSeatError> {
		let key: [u8; 32] = Sha256::digest(seat_key.as_bytes()).into();
		if let Some(cached) = self.sessions.lock().get(&key)
			&& cached.valid_until > SystemTime::now()
		{
			return Ok(cached.user_jwt.clone());
		}
		let uri = format!("{}{GET_USER_JWT_PATH}", route_base_url.trim_end_matches('/'));
		let body = Bytes::from(user_jwt_request(seat_key).encode_to_vec());
		let reply = tokio::time::timeout(timeout, self.client.post(uri, body))
			.await
			.map_err(|_| DevinSeatError::Timeout)?;
		let (status, reply) = reply?;
		if !(200..300).contains(&status) {
			return Err(DevinSeatError::Status { status });
		}
		let user_jwt = user_jwt_from_reply(&reply)?;
		if let Some(valid_until) =
			user_jwt_expiry(&user_jwt).and_then(|expiry| expiry.checked_sub(REFRESH_MARGIN))
		{
			self.sessions.lock().insert(key, CachedUserJwt {
				user_jwt: SecretString::from(user_jwt.clone()),
				valid_until,
			});
		}
		Ok(SecretString::from(user_jwt))
	}
}

/// Builds the `GetUserJwt` request for `seat_key` with upstream's identity.
fn user_jwt_request(seat_key: &str) -> auth_pb::GetUserJwtRequest {
	auth_pb::GetUserJwtRequest {
		metadata: Some(codeium_common_pb::Metadata {
			ide_name: IDE_NAME.to_owned(),
			ide_type: IDE_TYPE.to_owned(),
			ide_version: IDE_VERSION.to_owned(),
			extension_name: EXTENSION_NAME.to_owned(),
			extension_version: EXTENSION_VERSION.to_owned(),
			locale: LOCALE.to_owned(),
			os: platform_os().to_owned(),
			api_key: seat_key.to_owned(),
			..Default::default()
		}),
	}
}

/// Decodes a unary Devin reply: bare protobuf first, then gzip, as upstream
/// reads it. The gzip inflation is capped at [`DECODED_REPLY_LIMIT`].
pub(crate) fn decode_unary_reply<M: prost::Message + Default>(reply: &[u8]) -> Result<M, ()> {
	if let Ok(message) = M::decode(reply) {
		return Ok(message);
	}
	let mut inflated = Vec::new();
	GzDecoder::new(reply)
		.take(DECODED_REPLY_LIMIT + 1)
		.read_to_end(&mut inflated)
		.map_err(|_| ())?;
	if inflated.len() as u64 > DECODED_REPLY_LIMIT {
		return Err(());
	}
	M::decode(inflated.as_slice()).map_err(|_| ())
}

fn user_jwt_from_reply(reply: &[u8]) -> Result<String, DevinSeatError> {
	let response: auth_pb::GetUserJwtResponse =
		decode_unary_reply(reply).map_err(|()| DevinSeatError::Malformed)?;
	if response.user_jwt.is_empty() {
		return Err(DevinSeatError::EmptyUserJwt);
	}
	Ok(response.user_jwt)
}

/// The expiry of a JWT's `exp` claim, when it carries one.
fn user_jwt_expiry(user_jwt: &str) -> Option<SystemTime> {
	let payload = user_jwt.split('.').nth(1)?;
	let decoded = base64_url::decode_raw(payload.as_bytes()).into_vec().ok()?;
	let claims: JwtClaims = serde_json::from_slice(&decoded).ok()?;
	UNIX_EPOCH.checked_add(Duration::from_secs(claims.exp?))
}

#[cfg(test)]
mod tests {
	use std::{
		io::Write as _,
		sync::atomic::{AtomicUsize, Ordering},
	};

	use flate2::{Compression, write::GzEncoder};
	use omp_core::ExposeSecret as _;
	use prost::Message as _;

	use super::*;
	use crate::{
		auth::{AuthSpec, BearerScheme, BodyPlacement, CredentialLease, KeyPlacement, LeaseMeta},
		codec::{
			Cancellation, SealedBodyTemplate,
			devin::{DevinSealedBody, api_server_pb},
		},
		id::{AccountId, PrincipalId},
	};

	/// A unary client that answers one fixed reply and records every request.
	struct FakeUnary {
		status: u16,
		reply:  Vec<u8>,
		calls:  AtomicUsize,
		sent:   Mutex<Vec<(String, Vec<u8>)>>,
	}

	impl FakeUnary {
		fn answering(status: u16, reply: Vec<u8>) -> Arc<Self> {
			Arc::new(Self { status, reply, calls: AtomicUsize::new(0), sent: Mutex::new(Vec::new()) })
		}
	}

	impl DevinUnaryClient for FakeUnary {
		fn post(
			&self,
			uri: String,
			body: Bytes,
		) -> BoxFuture<'_, Result<(u16, Bytes), UnaryPostError>> {
			self.calls.fetch_add(1, Ordering::Relaxed);
			self.sent.lock().push((uri, body.to_vec()));
			let reply = (self.status, Bytes::from(self.reply.clone()));
			async move { Ok(reply) }.boxed()
		}
	}

	/// A user JWT whose `exp` claim is `exp`.
	fn user_jwt(exp: u64) -> String {
		let payload = base64_url::encode_raw(format!(r#"{{"exp":{exp}}}"#).as_bytes()).into_string();
		format!("eyJhbGciOiJIUzI1NiJ9.{payload}.signature")
	}

	fn reply(user_jwt: &str) -> Vec<u8> {
		auth_pb::GetUserJwtResponse {
			user_jwt:              user_jwt.to_owned(),
			custom_api_server_url: String::new(),
		}
		.encode_to_vec()
	}

	fn gzipped(bytes: &[u8]) -> Vec<u8> {
		let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
		encoder.write_all(bytes).expect("gzip input");
		encoder.finish().expect("gzip output")
	}

	async fn shape_key(shaper: &DevinSeatShaper, key: &str) -> Option<ShapedCredential> {
		let raw = SecretString::from(key.to_owned());
		shaper
			.shape(&raw, "https://server.codeium.com/", None)
			.await
	}

	#[tokio::test]
	async fn seat_key_is_exchanged_for_a_user_jwt_with_the_devin_cli_identity() {
		let jwt = user_jwt(4_102_444_800);
		let fake = FakeUnary::answering(200, reply(&jwt));
		let shaper = DevinSeatShaper::new(fake.clone());
		let shaped = shape_key(&shaper, "sk-ws-01-seat")
			.await
			.expect("a seat key is shaped");
		let sent = fake.sent.lock();
		let (uri, body) = sent.first().expect("one GetUserJwt request");
		assert_eq!(uri.as_str(), "https://server.codeium.com/exa.auth_pb.AuthService/GetUserJwt");
		let request =
			auth_pb::GetUserJwtRequest::decode(body.as_slice()).expect("bare protobuf request");
		let metadata = request.metadata.expect("metadata");
		assert_eq!(metadata.api_key, "sk-ws-01-seat");
		assert_eq!(metadata.ide_name, "devin-cli");
		assert_eq!(metadata.ide_type, "chisel");
		assert_eq!(metadata.ide_version, "3000.12.57");
		assert_eq!(metadata.extension_name, "chisel");
		assert_eq!(metadata.extension_version, "3000.12.57");
		assert_eq!(metadata.locale, "en");
		assert_eq!(
			shaped.secret.expect("secret").expose_secret(),
			format!("devin-seat${}$sk-ws-01-seat", jwt)
		);
	}

	#[tokio::test]
	async fn bare_and_gzipped_replies_yield_the_same_composite() {
		let jwt = user_jwt(4_102_444_800);
		for reply_bytes in [reply(&jwt), gzipped(&reply(&jwt))] {
			let shaper = DevinSeatShaper::new(FakeUnary::answering(200, reply_bytes));
			let shaped = shape_key(&shaper, "sk-ws-01-seat").await.expect("shaped");
			assert_eq!(
				shaped.secret.expect("secret").expose_secret(),
				format!("devin-seat${}$sk-ws-01-seat", jwt)
			);
		}
	}

	#[tokio::test]
	async fn session_tokens_and_user_jwts_pass_through_without_a_request() {
		let fake = FakeUnary::answering(200, Vec::new());
		let shaper = DevinSeatShaper::new(fake.clone());
		for key in ["devin-session-token$abc.def.ghi", "a.b.c", "gsk-ws-01-not-raw"] {
			assert!(shape_key(&shaper, key).await.is_none(), "{key} passes through");
		}
		assert_eq!(fake.calls.load(Ordering::Relaxed), 0);
	}

	#[tokio::test]
	async fn refused_or_empty_exchanges_shape_an_empty_secret() {
		for (status, reply_bytes) in [(401, Vec::new()), (200, Vec::new()), (200, reply(""))] {
			let shaper = DevinSeatShaper::new(FakeUnary::answering(status, reply_bytes));
			let shaped = shape_key(&shaper, "sk-ws-01-seat")
				.await
				.expect("a refused exchange is still shaped");
			assert_eq!(shaped.secret.expect("secret").expose_secret(), "");
		}
	}

	#[tokio::test]
	async fn a_user_jwt_is_reused_until_shortly_before_it_expires() {
		let fresh = FakeUnary::answering(200, reply(&user_jwt(4_102_444_800)));
		let shaper = DevinSeatShaper::new(fresh.clone());
		shape_key(&shaper, "sk-ws-01-seat").await.expect("first");
		shape_key(&shaper, "sk-ws-01-seat").await.expect("second");
		assert_eq!(fresh.calls.load(Ordering::Relaxed), 1, "a valid JWT is reused");

		let stale = FakeUnary::answering(200, reply(&user_jwt(1_000)));
		let shaper = DevinSeatShaper::new(stale.clone());
		shape_key(&shaper, "sk-ws-01-seat").await.expect("first");
		shape_key(&shaper, "sk-ws-01-seat").await.expect("second");
		assert_eq!(stale.calls.load(Ordering::Relaxed), 2, "an expired JWT is fetched again");
	}

	#[tokio::test]
	async fn the_composite_binds_the_seat_key_into_the_sealed_discovery_body() {
		let shaper = DevinSeatShaper::new(FakeUnary::answering(200, reply(&user_jwt(4_102_444_800))));
		let raw = SecretString::from("sk-ws-01-seat".to_owned());
		let shaped = shaper
			.shape(&raw, "https://server.codeium.com", None)
			.await
			.expect("shaped");
		let meta = LeaseMeta {
			account:    AccountId::from("devin:devin"),
			principal:  PrincipalId::from("devin"),
			generation: 1,
			expires_at: None,
		};
		let lease = CredentialLease::bearer(meta, raw).with_shape(shaped);
		let spec = AuthSpec::Bearer {
			sources:   Vec::new(),
			placement: KeyPlacement::Body(BodyPlacement::DevinMetadata),
			scheme:    BearerScheme::OAuth,
		};
		let applied = lease
			.prepare(&spec, SystemTime::now())
			.expect("the bearer prepares");
		let template =
			SealedBodyTemplate::Devin(DevinSealedBody::Discovery(Bytes::from_static(&[0x0a, 0x00])));
		let bytes = applied
			.finalize_sealed_body(template, &Cancellation::default(), 4096)
			.expect("the sealed body binds the seat composite");
		let request =
			api_server_pb::GetCliModelConfigsRequest::decode(bytes).expect("bound discovery request");
		assert_eq!(request.metadata.expect("metadata").api_key, "sk-ws-01-seat");
	}
}
