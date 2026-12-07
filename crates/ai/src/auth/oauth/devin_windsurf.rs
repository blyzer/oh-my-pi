//! Windsurf seat-key sign-in for the shared `devin` credential slot.
//!
//! Windsurf Enterprise seats cannot finish the Devin-native sign-in, so this
//! drives the Windsurf editor authorize page (PKCE S256 with a loopback
//! callback) and trades the returned code for the seat's raw API key, the same
//! key the Devin CLI stores. The key neither expires nor refreshes, so it is
//! stored as a non-expiring `bearer` under the same account identity the Devin
//! OAuth login writes: signing in again replaces that slot, and a stored OAuth
//! session is replaced only after the user confirms.

use std::{
	collections::BTreeSet,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{Duration, SystemTime},
};

use bytes::Bytes;
use futures::{FutureExt as _, future::BoxFuture};
use omp_catalog::{AuthSpecId, ProviderId, provider::AuthSpecKind, snapshot::Catalog};
use omp_core::{ExposeSecret as _, SecretBox, SecretString, Str, base64_url};
use prost::Message as _;
use sha2::{Digest as _, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::{
	OAuthEntropy, OAuthError, SystemEntropySource, callback_code, parse_http_url,
	receive_callback_input, start_callback_server,
};
use crate::{
	account::{AccountPool, AccountRecord},
	answer::{AccountState, AccountSummary, AuthEvent, AuthPrompt, AuthPromptKind, AuthSession},
	auth::{
		AuthLoginEngine, CredentialOrigin, CredentialStore, CredentialWrite, KeyError, LoginDriver,
		StoreError, default_login_channels,
		devin_seat::{DevinUnaryClient, decode_unary_reply},
		store::OAUTH_RENEWABLE_KIND,
	},
	call::{AccountRoutingContext, AuthInput, AuthMethod, LoginRequest},
	error::{Error, ErrorDetail, ErrorKind, ErrorPhase, RetryAction},
	id::{AccountId, LoginSessionId, PrincipalId},
	receipt::ExecutionReceipt,
};

const PROVIDER: &str = "devin";
/// Principal of the Devin OAuth login. Signing in under the same account
/// identity replaces the slot instead of leaving a second Devin account.
const PRINCIPAL: &str = "devin";
const AUTHORIZE_URL: &str = "https://windsurf.com/editor/signin";
const EXCHANGE_URL: &str = "https://server.codeium.com/exa.seat_management_pb.SeatManagementService/\
                            ExchangePKCEAuthorizationCode";
/// Loopback redirect the official Devin CLI uses for this flow.
const REDIRECT_URI: &str = "http://127.0.0.1:59654/callback";
const PKCE_VERIFIER_BYTES: usize = 64;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const CALLBACK_PROMPT: &str = "Sign in with your Windsurf (Enterprise) account in your browser. \
                               If the browser cannot reach this machine, paste the final redirect \
                               URL or authorization code here.";
const REPLACE_PROMPT: &str = "Devin already holds a signed-in OAuth session in this slot. A \
                              Windsurf seat key replaces it. Type yes to replace it, anything \
                              else cancels";

static LOGIN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// The Windsurf code-exchange request.
#[derive(Clone, PartialEq, prost::Message)]
struct ExchangeRequest {
	#[prost(string, tag = "1")]
	authorization_code: String,
	#[prost(string, tag = "2")]
	code_verifier:      String,
}

/// The Windsurf code-exchange reply. Only the key is read; the other fields
/// (name, API server URL, web app host, API URL) are skipped on decode.
#[derive(Clone, PartialEq, prost::Message)]
struct ExchangeResponse {
	#[prost(string, tag = "1")]
	api_key: String,
}

/// Typed Windsurf sign-in failure. No variant carries secret material.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DevinWindsurfLoginError {
	/// The requested provider or authentication spec does not match this engine.
	#[error("Windsurf sign-in is unavailable")]
	Unavailable,
	/// An input used the wrong login response form.
	#[error("invalid Windsurf sign-in response")]
	InvalidResponse,
	/// The user declined to replace the stored Devin OAuth session.
	#[error("Windsurf sign-in cancelled: the stored Devin OAuth session was kept")]
	Declined,
	/// The sign-in was cancelled.
	#[error("Windsurf sign-in cancelled")]
	Cancelled,
	/// The browser callback or pasted code was unusable.
	#[error("Windsurf authorization callback was invalid")]
	Callback,
	/// The system entropy source failed.
	#[error("Windsurf sign-in could not gather entropy")]
	Entropy,
	/// The code exchange could not be sent or timed out.
	#[error("Windsurf code exchange failed")]
	ExchangeTransport,
	/// The code exchange answered a non-success HTTP status.
	#[error("Windsurf code exchange failed with HTTP {0}")]
	ExchangeStatus(u16),
	/// The code exchange reply was not a protobuf message.
	#[error("Windsurf code exchange reply was malformed")]
	MalformedReply,
	/// The code exchange reply carried no API key.
	#[error("Windsurf code exchange returned no API key")]
	EmptyApiKey,
	/// The configured OS credential facility cannot encrypt persistent state.
	#[error("Devin credential storage is unavailable")]
	CredentialStorageUnavailable,
	/// Persistent credential or account state could not be updated.
	#[error("Devin credential storage failed")]
	Store,
}

impl From<OAuthError> for DevinWindsurfLoginError {
	fn from(error: OAuthError) -> Self {
		match error {
			OAuthError::Cancelled => Self::Cancelled,
			OAuthError::Entropy => Self::Entropy,
			_ => Self::Callback,
		}
	}
}

fn credential_store_error(error: StoreError) -> DevinWindsurfLoginError {
	if matches!(error, StoreError::Key(KeyError::Unavailable | KeyError::OsCredential)) {
		DevinWindsurfLoginError::CredentialStorageUnavailable
	} else {
		DevinWindsurfLoginError::Store
	}
}

fn login_error(error: DevinWindsurfLoginError) -> Error {
	let message = Str::new(error.to_string());
	Error::new(
		match error {
			DevinWindsurfLoginError::ExchangeStatus(_)
			| DevinWindsurfLoginError::ExchangeTransport
			| DevinWindsurfLoginError::MalformedReply
			| DevinWindsurfLoginError::EmptyApiKey => ErrorKind::Authentication,
			DevinWindsurfLoginError::CredentialStorageUnavailable => {
				ErrorKind::CredentialStorageUnavailable
			},
			DevinWindsurfLoginError::Store => ErrorKind::InternalInvariant,
			_ => ErrorKind::InvalidRequest,
		},
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
	.code(message.clone())
	.detail(ErrorDetail::provider(message))
}

/// Interactive Windsurf seat-key sign-in for the `devin` provider.
#[derive(Clone)]
pub struct DevinWindsurfLoginEngine {
	catalog:      Arc<Catalog>,
	store:        Arc<CredentialStore>,
	accounts:     AccountPool,
	client:       Arc<dyn DevinUnaryClient>,
	entropy:      Arc<dyn OAuthEntropy>,
	redirect_uri: Str,
	provider:     ProviderId,
}

impl DevinWindsurfLoginEngine {
	/// Constructs the provider-scoped Windsurf sign-in engine.
	pub fn new(
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
		client: Arc<dyn DevinUnaryClient>,
	) -> Self {
		Self {
			catalog,
			store,
			accounts,
			client,
			entropy: Arc::new(SystemEntropySource),
			redirect_uri: Str::new(REDIRECT_URI),
			provider: ProviderId::from(PROVIDER),
		}
	}
}

impl AuthLoginEngine for DevinWindsurfLoginEngine {
	fn method(&self) -> AuthMethod {
		AuthMethod::ApiKey
	}

	fn supports(&self, provider: &ProviderId<str>) -> bool {
		provider == &self.provider
	}

	fn begin(
		&self,
		request: LoginRequest,
		spec: AuthSpecId,
	) -> BoxFuture<'_, Result<AuthSession, Error>> {
		let engine = self.clone();
		async move {
			if request.provider != engine.provider
				|| engine
					.catalog
					.auth_spec(&spec)
					.is_none_or(|auth| auth.kind != AuthSpecKind::Bearer)
			{
				return Err(login_error(DevinWindsurfLoginError::Unavailable));
			}
			let provider = engine
				.catalog
				.provider(ProviderId::from_ref(request.provider.as_str()))
				.ok_or_else(|| login_error(DevinWindsurfLoginError::Unavailable))?;
			let routes = provider.routes.iter().cloned().collect();
			let id = LoginSessionId::from(format!(
				"devin-windsurf-{}",
				LOGIN_SEQUENCE.fetch_add(1, Ordering::Relaxed)
			));
			let (session, driver, _) = default_login_channels(id);
			tokio::spawn(async move {
				if let Err(error) = engine.run(&driver, request.provider, routes).await {
					let _ = driver.emit_error(login_error(error)).await;
				}
			});
			Ok(session)
		}
		.boxed()
	}
}

impl DevinWindsurfLoginEngine {
	async fn run(
		&self,
		driver: &LoginDriver,
		provider_id: ProviderId,
		routes: BTreeSet<omp_catalog::RouteId>,
	) -> Result<(), DevinWindsurfLoginError> {
		let principal = PrincipalId::from(PRINCIPAL);
		let account = AccountId::from(format!("{provider_id}:{PRINCIPAL}"));
		self.confirm_replacement(driver, &account).await?;

		let authorization = authorization(&*self.entropy)?;
		let url = authorize_url(&self.redirect_uri, &authorization.state, &authorization.challenge)?;
		let url = Str::new(url.as_str());
		let server = start_callback_server(&self.redirect_uri, &authorization.state).await;
		if let Some(server) = &server {
			server.arm(url.clone());
		}
		let launch = server.as_ref().map(|server| server.launch_url());
		driver
			.emit(AuthEvent::OpenUrl { url, launch })
			.await
			.map_err(|_| DevinWindsurfLoginError::InvalidResponse)?;
		driver
			.emit(AuthEvent::Prompt(AuthPrompt {
				id:      Str::new("oauth-callback-url"),
				message: Str::new(CALLBACK_PROMPT),
				input:   AuthPromptKind::AuthorizationCode,
			}))
			.await
			.map_err(|_| DevinWindsurfLoginError::InvalidResponse)?;
		let code = match receive_callback_input(driver, server).await? {
			AuthInput::CallbackUrl(callback) => callback_code(&callback, &authorization.state)?,
			AuthInput::AuthorizationCode(pasted) => pasted_code(&pasted, &authorization.state)?,
			AuthInput::Cancel => return Err(DevinWindsurfLoginError::Cancelled),
			_ => return Err(DevinWindsurfLoginError::InvalidResponse),
		};
		driver
			.check_cancelled()
			.map_err(|_| DevinWindsurfLoginError::Cancelled)?;

		let body = exchange_request(code.expose_secret(), authorization.verifier.expose_secret());
		let reply =
			tokio::time::timeout(EXCHANGE_TIMEOUT, self.client.post(EXCHANGE_URL.to_owned(), body))
				.await
				.map_err(|_| DevinWindsurfLoginError::ExchangeTransport)?
				.map_err(|_| DevinWindsurfLoginError::ExchangeTransport)?;
		let seat_key = seat_key_from_exchange(reply.0, &reply.1)?;

		let bytes = SecretBox::new(Box::new(seat_key.expose_secret().as_bytes().to_vec()));
		let metadata = self
			.store
			.put(CredentialWrite {
				account_id:          &account,
				principal_id:        &principal,
				kind:                "bearer",
				secret:              &bytes,
				expires_at_ms:       None,
				origin:              CredentialOrigin::Persistent,
				now_ms:              unix_millis(SystemTime::now())?,
				expected_generation: None,
			})
			.map_err(credential_store_error)?;
		self
			.accounts
			.upsert(AccountRecord {
				account: account.clone(),
				principal: principal.clone(),
				provider: provider_id.clone(),
				routes,
				enabled: true,
				credential_generation: metadata.generation,
				routing: AccountRoutingContext::default(),
			})
			.map_err(|_| DevinWindsurfLoginError::Store)?;
		driver
			.emit(AuthEvent::Complete(AccountSummary {
				account,
				provider: provider_id,
				principal: Some(principal),
				label: Some(Str::new(PROVIDER)),
				state: AccountState::Active,
			}))
			.await
			.map_err(|_| DevinWindsurfLoginError::InvalidResponse)
	}

	/// Asks before replacing a stored Devin OAuth session; any other slot
	/// content is replaced without a question.
	async fn confirm_replacement(
		&self,
		driver: &LoginDriver,
		account: &AccountId,
	) -> Result<(), DevinWindsurfLoginError> {
		let holds_oauth = self
			.store
			.metadata(account)
			.map_err(credential_store_error)?
			.is_some_and(|metadata| metadata.kind.as_str() == OAUTH_RENEWABLE_KIND);
		if !holds_oauth {
			return Ok(());
		}
		driver
			.emit(AuthEvent::Prompt(AuthPrompt {
				id:      Str::new("replace-oauth"),
				message: Str::new(REPLACE_PROMPT),
				input:   AuthPromptKind::PlainText,
			}))
			.await
			.map_err(|_| DevinWindsurfLoginError::InvalidResponse)?;
		match driver
			.receive()
			.await
			.map_err(|_| DevinWindsurfLoginError::InvalidResponse)?
		{
			AuthInput::PlainText(answer) if answer.trim().eq_ignore_ascii_case("yes") => Ok(()),
			AuthInput::PlainText(_) | AuthInput::Cancel => Err(DevinWindsurfLoginError::Declined),
			_ => Err(DevinWindsurfLoginError::InvalidResponse),
		}
	}
}

/// One sign-in's PKCE material and callback state.
struct Authorization {
	verifier:  SecretString,
	challenge: Str,
	state:     Str,
}

fn authorization(entropy: &dyn OAuthEntropy) -> Result<Authorization, OAuthError> {
	let mut bytes = Zeroizing::new([0_u8; PKCE_VERIFIER_BYTES]);
	entropy.fill(&mut bytes[..])?;
	let verifier = SecretString::from(base64_url::encode_raw(&bytes[..]).into_string());
	let challenge = Str::new(
		base64_url::encode_raw(&Sha256::digest(verifier.expose_secret().as_bytes())).into_string(),
	);
	Ok(Authorization { verifier, challenge, state: uuid_v4(entropy)? })
}

/// A random version-4 UUID, the state format the official client uses.
fn uuid_v4(entropy: &dyn OAuthEntropy) -> Result<Str, OAuthError> {
	let mut bytes = Zeroizing::new([0_u8; 16]);
	entropy.fill(&mut bytes[..])?;
	bytes[6] = (bytes[6] & 0x0f) | 0x40;
	bytes[8] = (bytes[8] & 0x3f) | 0x80;
	let hex = b"0123456789abcdef";
	let mut output = String::with_capacity(36);
	for (index, byte) in bytes.iter().copied().enumerate() {
		if matches!(index, 4 | 6 | 8 | 10) {
			output.push('-');
		}
		output.push(char::from(hex[usize::from(byte >> 4)]));
		output.push(char::from(hex[usize::from(byte & 0x0f)]));
	}
	Ok(Str::new(output))
}

/// The Windsurf authorize URL for one sign-in.
fn authorize_url(redirect_uri: &str, state: &str, challenge: &str) -> Result<Url, OAuthError> {
	let mut url = parse_http_url(AUTHORIZE_URL)?;
	url.query_pairs_mut()
		.append_pair("response_type", "code")
		.append_pair("redirect_uri", redirect_uri)
		.append_pair("state", state)
		.append_pair("code_challenge", challenge)
		.append_pair("code_challenge_method", "S256")
		.append_pair("prompt", "login")
		.append_pair("redirect_parameters_type", "query");
	Ok(url)
}

/// The authorization code in a pasted redirect URL or a bare pasted code.
fn pasted_code(
	pasted: &SecretString,
	expected_state: &str,
) -> Result<SecretString, DevinWindsurfLoginError> {
	let text = pasted.expose_secret().trim();
	if text.starts_with("http://") || text.starts_with("https://") {
		return Ok(callback_code(&SecretString::from(text.to_owned()), expected_state)?);
	}
	if text.is_empty() {
		return Err(DevinWindsurfLoginError::Callback);
	}
	Ok(SecretString::from(text.to_owned()))
}

/// The bare-protobuf exchange request body.
fn exchange_request(code: &str, verifier: &str) -> Bytes {
	Bytes::from(
		ExchangeRequest {
			authorization_code: code.to_owned(),
			code_verifier:      verifier.to_owned(),
		}
		.encode_to_vec(),
	)
}

/// The raw seat key in an exchange reply. The wire form is `g`-prefixed
/// (`gsk-ws-…`) while requests authenticate with the raw key, so a leading
/// `g` of a `gsk-` key is dropped and any other key is kept as is.
fn seat_key_from_exchange(
	status: u16,
	reply: &[u8],
) -> Result<SecretString, DevinWindsurfLoginError> {
	if !(200..300).contains(&status) {
		return Err(DevinWindsurfLoginError::ExchangeStatus(status));
	}
	let response = decode_unary_reply::<ExchangeResponse>(reply)
		.map_err(|_| DevinWindsurfLoginError::MalformedReply)?;
	let key = Zeroizing::new(response.api_key);
	if key.is_empty() {
		return Err(DevinWindsurfLoginError::EmptyApiKey);
	}
	let raw = match key.strip_prefix('g') {
		Some(rest) if rest.starts_with("sk-") => rest,
		_ => key.as_str(),
	};
	Ok(SecretString::from(raw.to_owned()))
}

fn unix_millis(now: SystemTime) -> Result<u64, DevinWindsurfLoginError> {
	now.duration_since(SystemTime::UNIX_EPOCH)
		.map_err(|_| DevinWindsurfLoginError::Store)?
		.as_millis()
		.try_into()
		.map_err(|_| DevinWindsurfLoginError::Store)
}

#[cfg(test)]
mod tests {
	use std::{env, fs, io::Write as _, path::PathBuf};

	use flate2::{Compression, write::GzEncoder};
	use parking_lot::Mutex;
	use tokio::time;

	use super::*;
	use crate::{
		answer::AuthResponse,
		auth::{HeadlessKeySource, KeyId, devin_seat::DevinSeatError, store::OAUTH_RENEWABLE_KIND},
		transport::http::UnaryPostError,
	};

	/// Fills entropy with a repeating counter so PKCE and state are fixed.
	struct CountingEntropy;

	impl OAuthEntropy for CountingEntropy {
		fn fill(&self, destination: &mut [u8]) -> Result<(), OAuthError> {
			for (index, byte) in destination.iter_mut().enumerate() {
				*byte = u8::try_from(index % 251).expect("counter byte");
			}
			Ok(())
		}
	}

	/// Answers every exchange with one status and body, and records each
	/// request.
	struct FixtureExchange {
		status: u16,
		reply:  Vec<u8>,
		sent:   Mutex<Vec<(String, Vec<u8>)>>,
	}

	impl FixtureExchange {
		fn answering(status: u16, reply: Vec<u8>) -> Arc<Self> {
			Arc::new(Self { status, reply, sent: Mutex::new(Vec::new()) })
		}
	}

	impl DevinUnaryClient for FixtureExchange {
		fn post(
			&self,
			uri: String,
			body: Bytes,
		) -> BoxFuture<'_, Result<(u16, Bytes), UnaryPostError>> {
			self.sent.lock().push((uri, body.to_vec()));
			let reply = (self.status, Bytes::from(self.reply.clone()));
			async move { Ok(reply) }.boxed()
		}
	}

	fn reply_with(api_key: &str) -> Vec<u8> {
		let mut bytes = Vec::new();
		// field 1 api_key, then name, API server URL, web host and API URL, which are
		// skipped.
		for (tag, value) in [
			(1_u8, api_key),
			(2, "Seat Name"),
			(3, "https://api.example"),
			(4, "app.example"),
			(5, "https://api2.example"),
		] {
			bytes.push(tag << 3 | 2);
			bytes.push(u8::try_from(value.len()).expect("short fixture"));
			bytes.extend_from_slice(value.as_bytes());
		}
		bytes
	}

	fn test_store(label: &str) -> (Arc<CredentialStore>, PathBuf) {
		let suffix = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.expect("current timestamp")
			.as_nanos();
		let path = env::temp_dir()
			.join(format!("omp-devin-windsurf-{label}-{}-{suffix}.sqlite", std::process::id()));
		let store = CredentialStore::open(
			&path,
			Arc::new(HeadlessKeySource::new(KeyId::new(format!("devin-windsurf-{label}")), [9; 32])),
		)
		.expect("test credential store");
		(Arc::new(store), path)
	}

	fn engine(
		store: Arc<CredentialStore>,
		client: Arc<dyn DevinUnaryClient>,
	) -> DevinWindsurfLoginEngine {
		let mut engine = DevinWindsurfLoginEngine::new(
			Arc::new(Catalog::embedded().clone()),
			store,
			AccountPool::new(),
			client,
		);
		engine.entropy = Arc::new(CountingEntropy);
		// A non-loopback redirect starts no listener, so tests never bind a port.
		engine.redirect_uri = Str::new("https://callback.invalid/callback");
		engine
	}

	async fn begin(engine: &DevinWindsurfLoginEngine) -> AuthSession {
		let catalog = Catalog::embedded();
		let provider = catalog
			.provider(&ProviderId::from(PROVIDER))
			.expect("bundled devin");
		let spec = provider
			.auth
			.iter()
			.find(|id| {
				catalog
					.auth_spec(id)
					.is_some_and(|auth| auth.kind == AuthSpecKind::Bearer)
			})
			.expect("devin bearer auth spec")
			.clone();
		engine
			.begin(
				LoginRequest {
					provider: ProviderId::from(PROVIDER),
					method:   Some(AuthMethod::ApiKey),
				},
				spec,
			)
			.await
			.expect("login begins")
	}

	async fn next_event(session: &AuthSession) -> Result<AuthEvent, Error> {
		time::timeout(Duration::from_secs(2), session.events.recv_async())
			.await
			.expect("login event timeout")
			.expect("login event channel")
	}

	async fn respond(session: &AuthSession, input: AuthInput) {
		session
			.responses
			.send_async(AuthResponse { session: session.id.clone(), input })
			.await
			.expect("login response");
	}

	fn query(url: &str) -> Vec<(String, String)> {
		Url::parse(url)
			.expect("authorize url")
			.query_pairs()
			.map(|(name, value)| (name.into_owned(), value.into_owned()))
			.collect()
	}

	fn param<'a>(pairs: &'a [(String, String)], name: &str) -> &'a str {
		pairs
			.iter()
			.find(|(key, _)| key == name)
			.map(|(_, value)| value.as_str())
			.unwrap_or_else(|| panic!("missing {name}"))
	}

	#[test]
	fn authorize_url_carries_the_windsurf_pkce_and_loopback_parameters() {
		let url = authorize_url(REDIRECT_URI, "state-1", "challenge-1").expect("url");
		assert_eq!(url.origin().ascii_serialization(), "https://windsurf.com");
		assert_eq!(url.path(), "/editor/signin");
		let pairs = query(url.as_str());
		assert_eq!(pairs.len(), 7);
		assert_eq!(param(&pairs, "response_type"), "code");
		assert_eq!(param(&pairs, "redirect_uri"), "http://127.0.0.1:59654/callback");
		assert_eq!(param(&pairs, "state"), "state-1");
		assert_eq!(param(&pairs, "code_challenge"), "challenge-1");
		assert_eq!(param(&pairs, "code_challenge_method"), "S256");
		assert_eq!(param(&pairs, "prompt"), "login");
		assert_eq!(param(&pairs, "redirect_parameters_type"), "query");
	}

	#[test]
	fn the_challenge_is_the_s256_of_the_verifier_and_state_is_a_v4_uuid() {
		let authorization = authorization(&CountingEntropy).expect("authorization");
		let expected =
			base64_url::encode_raw(&Sha256::digest(authorization.verifier.expose_secret().as_bytes()))
				.into_string();
		assert_eq!(authorization.challenge.as_str(), expected);
		let verifier_length = authorization.verifier.expose_secret().len();
		assert!((43..=128).contains(&verifier_length), "RFC 7636 verifier length");
		let state = authorization.state.as_str();
		assert_eq!(state.len(), 36);
		assert_eq!(state.as_bytes()[14], b'4', "version nibble");
		assert!(matches!(state.as_bytes()[19], b'8' | b'9' | b'a' | b'b'), "variant bits");
	}

	#[test]
	fn exchange_request_bytes_are_the_two_string_fields() {
		assert_eq!(exchange_request("abc", "xyz").to_vec(), [
			0x0a, 3, b'a', b'b', b'c', 0x12, 3, b'x', b'y', b'z'
		]);
		let decoded = ExchangeRequest::decode(exchange_request("the-code", "the-verifier").as_ref())
			.expect("decodes");
		assert_eq!(decoded.authorization_code, "the-code");
		assert_eq!(decoded.code_verifier, "the-verifier");
	}

	#[test]
	fn a_g_prefixed_key_is_stripped_and_a_raw_key_is_kept() {
		let stripped = seat_key_from_exchange(200, &reply_with("gsk-ws-01-seat")).expect("key");
		assert_eq!(stripped.expose_secret(), "sk-ws-01-seat");
		let raw = seat_key_from_exchange(200, &reply_with("sk-ws-01-seat")).expect("key");
		assert_eq!(raw.expose_secret(), "sk-ws-01-seat");
		let other = seat_key_from_exchange(200, &reply_with("gzzz-not-a-seat-key")).expect("key");
		assert_eq!(other.expose_secret(), "gzzz-not-a-seat-key");
		let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
		encoder
			.write_all(&reply_with("gsk-ws-01-seat"))
			.expect("gzip input");
		let gzipped = encoder.finish().expect("gzip output");
		let from_gzip = seat_key_from_exchange(200, &gzipped).expect("gzipped reply");
		assert_eq!(from_gzip.expose_secret(), "sk-ws-01-seat");
	}

	#[test]
	fn an_empty_key_a_bad_status_and_a_malformed_reply_are_errors() {
		assert_eq!(
			seat_key_from_exchange(200, &reply_with("")).expect_err("empty key"),
			DevinWindsurfLoginError::EmptyApiKey
		);
		assert_eq!(
			seat_key_from_exchange(200, &[]).expect_err("empty body"),
			DevinWindsurfLoginError::EmptyApiKey
		);
		assert_eq!(
			seat_key_from_exchange(401, &reply_with("gsk-ws-01-seat")).expect_err("status"),
			DevinWindsurfLoginError::ExchangeStatus(401)
		);
		assert_eq!(
			seat_key_from_exchange(200, &[0xff, 0xff, 0xff]).expect_err("garbage"),
			DevinWindsurfLoginError::MalformedReply
		);
		let _ = DevinSeatError::Malformed;
	}

	#[test]
	fn engine_supports_only_devin_for_the_api_key_method() {
		let (store, path) = test_store("supports");
		let engine = engine(store, FixtureExchange::answering(200, Vec::new()));
		assert_eq!(engine.method(), AuthMethod::ApiKey);
		assert!(engine.supports(ProviderId::from_ref("devin")));
		assert!(!engine.supports(ProviderId::from_ref("openai")));
		assert!(!engine.supports(ProviderId::from_ref("alibaba-coding-plan")));
		let _ = fs::remove_file(path);
	}

	#[tokio::test]
	async fn sign_in_stores_the_raw_seat_key_as_a_non_expiring_bearer_in_the_devin_slot() {
		let (store, path) = test_store("store");
		let fixture = FixtureExchange::answering(200, reply_with("gsk-ws-01-seat"));
		let engine = engine(store.clone(), fixture.clone());
		let session = begin(&engine).await;
		let AuthEvent::OpenUrl { url, launch } = next_event(&session).await.expect("open url") else {
			panic!("the first event opens the authorize url");
		};
		assert!(launch.is_none(), "the fixture redirect serves no loopback");
		let pairs = query(url.as_str());
		let state = param(&pairs, "state").to_owned();
		let challenge = param(&pairs, "code_challenge").to_owned();
		assert!(matches!(
			next_event(&session).await.expect("prompt"),
			AuthEvent::Prompt(AuthPrompt { input: AuthPromptKind::AuthorizationCode, .. })
		));
		respond(
			&session,
			AuthInput::CallbackUrl(SecretString::from(format!(
				"https://callback.invalid/callback?code=the-code&state={state}"
			))),
		)
		.await;
		let AuthEvent::Complete(summary) = next_event(&session).await.expect("complete") else {
			panic!("the sign-in completes");
		};
		assert_eq!(summary.account.as_str(), "devin:devin");
		assert_eq!(summary.provider.as_str(), "devin");

		let sent = fixture.sent.lock();
		let (uri, body) = sent.first().expect("one exchange request");
		assert_eq!(
			uri.as_str(),
			"https://server.codeium.com/exa.seat_management_pb.SeatManagementService/ExchangePKCEAuthorizationCode"
		);
		let request = ExchangeRequest::decode(body.as_slice()).expect("request decodes");
		assert_eq!(request.authorization_code, "the-code");
		let s256 =
			base64_url::encode_raw(&Sha256::digest(request.code_verifier.as_bytes())).into_string();
		assert_eq!(s256, challenge, "the verifier matches the authorize challenge");

		let stored = store
			.get(&AccountId::from("devin:devin"))
			.expect("the devin slot holds a credential");
		assert_eq!(stored.metadata.kind.as_str(), "bearer");
		assert_eq!(stored.metadata.principal_id.as_str(), "devin");
		assert_eq!(stored.metadata.expires_at_ms, None);
		assert_eq!(stored.secret.expose_secret().as_slice(), b"sk-ws-01-seat");
		let _ = fs::remove_file(path);
	}

	#[tokio::test]
	async fn a_stored_oauth_session_is_replaced_only_after_the_user_says_yes() {
		let (store, path) = test_store("replace");
		let account = AccountId::from("devin:devin");
		let principal = PrincipalId::from("devin");
		let existing = store
			.put(CredentialWrite {
				account_id:          &account,
				principal_id:        &principal,
				kind:                OAUTH_RENEWABLE_KIND,
				secret:              &SecretBox::new(Box::new(b"existing".to_vec())),
				expires_at_ms:       None,
				origin:              CredentialOrigin::Persistent,
				now_ms:              1,
				expected_generation: None,
			})
			.expect("existing oauth credential");

		let declined =
			engine(store.clone(), FixtureExchange::answering(200, reply_with("gsk-ws-01-seat")));
		let session = begin(&declined).await;
		let AuthEvent::Prompt(prompt) = next_event(&session).await.expect("confirm prompt") else {
			panic!("an OAuth slot asks before replacing");
		};
		assert_eq!(prompt.id.as_str(), "replace-oauth");
		respond(&session, AuthInput::PlainText(Str::new("no"))).await;
		let Err(error) = next_event(&session).await else {
			panic!("a declined replacement fails the login");
		};
		assert_eq!(
			error.code.as_deref(),
			Some(DevinWindsurfLoginError::Declined.to_string().as_str())
		);
		let kept = store
			.metadata(&account)
			.expect("metadata")
			.expect("slot kept");
		assert_eq!(kept.kind.as_str(), OAUTH_RENEWABLE_KIND);
		assert_eq!(kept.generation, existing.generation);

		let accepted =
			engine(store.clone(), FixtureExchange::answering(200, reply_with("gsk-ws-01-seat")));
		let session = begin(&accepted).await;
		assert!(matches!(next_event(&session).await.expect("confirm"), AuthEvent::Prompt(_)));
		respond(&session, AuthInput::PlainText(Str::new("yes"))).await;
		assert!(matches!(next_event(&session).await.expect("authorize"), AuthEvent::OpenUrl { .. }));
		let _ = fs::remove_file(path);
	}

	#[tokio::test]
	async fn an_empty_slot_signs_in_without_a_confirmation_prompt() {
		let (store, path) = test_store("empty");
		let engine = engine(store, FixtureExchange::answering(200, Vec::new()));
		let session = begin(&engine).await;
		assert!(matches!(
			next_event(&session).await.expect("first event"),
			AuthEvent::OpenUrl { .. }
		));
		let _ = fs::remove_file(path);
	}
}
