//! Alibaba Coding Plan credential shaping and interactive login.
//!
//! The Coding Plan is a different product from the `QwenCloud` Token Plan
//! (`alibaba_token_plan.rs`): its own provider id, DashScope coding endpoints,
//! and no console cookie or quota reporting. The login keeps the same shape:
//! pick a region (or a custom proxy URL), paste a key, validate it, store it.

use std::{
	collections::BTreeSet,
	fmt,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{Instant, SystemTime},
};

use futures::{
	FutureExt as _,
	future::{BoxFuture, Either, ready},
};
use http::{
	HeaderMap, HeaderValue, Method,
	header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
};
use omp_catalog::{AuthSpecId, ProviderId, provider::AuthSpecKind, snapshot::Catalog};
use omp_core::{ExposeSecret as _, SecretBox, SecretString, Str};
use serde::{Deserialize, Serialize};

use super::{
	AuthLoginEngine, CredentialOrigin, CredentialStore, CredentialWrite, KeyError, LoginDriver,
	OAuthHttpClient, OAuthHttpRequest, StoreError, default_login_channels,
	shape::{ProviderShapeFuture, ShapedCredential},
};
use crate::{
	account::{AccountPool, AccountRecord},
	answer::{AccountState, AccountSummary, AuthEvent, AuthPrompt, AuthPromptKind, AuthSession},
	call::{AccountRoutingContext, AuthInput, AuthMethod, LoginRequest},
	error::{Error, ErrorDetail, ErrorKind, ErrorPhase, RetryAction},
	id::{AccountId, LoginSessionId, PrincipalId},
	receipt::ExecutionReceipt,
};

/// International Alibaba Coding Plan OpenAI-compatible API base URL.
pub const ALIBABA_CODING_PLAN_BASE_URL: &str = "https://coding-intl.dashscope.aliyuncs.com/v1";
/// China Alibaba Coding Plan OpenAI-compatible API base URL.
pub const ALIBABA_CODING_PLAN_CN_BASE_URL: &str = "https://coding.dashscope.aliyuncs.com/v1";

const PROVIDER: &str = "alibaba-coding-plan";
/// Principal label of the generic API-key engine. Signing in under the same
/// account identity replaces a key that engine stored, instead of leaving a
/// second account for the same provider.
const PRINCIPAL: &str = "api-key";
const INTERNATIONAL_AUTH_URL: &str = "https://modelstudio.console.alibabacloud.com/";
const CHINA_AUTH_URL: &str = "https://bailian.console.aliyun.com/?tab=model#/api-key";
const REGION_PROMPT: &str = "Select Alibaba Coding Plan endpoint: 1=International (default), \
                             2=China, 3=Custom — enter 1, 2, or 3";
const CUSTOM_URL_PROMPT: &str = "Enter custom base URL, for example https://your-proxy.example/v1";
const API_KEY_PROMPT: &str = "Paste your Alibaba Coding Plan API key";
/// Smallest chat request that proves a key and endpoint work together. The
/// official hosts serve no model list a key can read, so they are probed with
/// one completion of one token.
const VALIDATION_BODY: &str = r#"{"model":"qwen3.5-plus","messages":[{"role":"user","content":"ping"}],"max_tokens":1,"temperature":0}"#;

static LOGIN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Parsed Alibaba Coding Plan credential material.
#[derive(Clone)]
pub struct AlibabaCodingPlanCredential {
	/// Coding Plan API key.
	pub token:    SecretString,
	/// Optional region-specific or proxy OpenAI-compatible API base URL.
	pub base_url: Option<Str>,
}

impl fmt::Debug for AlibabaCodingPlanCredential {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("AlibabaCodingPlanCredential")
			.field("token", &"[REDACTED]")
			.field("base_url", &self.base_url)
			.finish()
	}
}

#[derive(Deserialize)]
struct CredentialEnvelope<'a> {
	token:    &'a str,
	#[serde(rename = "baseUrl", default)]
	base_url: Option<&'a str>,
}

#[derive(Serialize)]
struct SerializableEnvelope<'a> {
	token:    &'a str,
	#[serde(rename = "baseUrl")]
	base_url: &'a str,
}

/// Parses either a bare Coding Plan API key or its JSON credential envelope.
pub fn parse_alibaba_coding_plan_credential(raw: &str) -> Option<AlibabaCodingPlanCredential> {
	let raw = raw.trim();
	if raw.is_empty() {
		return None;
	}
	if !raw.starts_with('{') {
		return valid_token(raw).then(|| AlibabaCodingPlanCredential {
			token:    SecretString::from(raw.to_owned()),
			base_url: None,
		});
	}
	let envelope: CredentialEnvelope<'_> = serde_json::from_str(raw).ok()?;
	let token = envelope.token.trim();
	if !valid_token(token) {
		return None;
	}
	Some(AlibabaCodingPlanCredential {
		token:    SecretString::from(token.to_owned()),
		base_url: nonempty(envelope.base_url),
	})
}

/// Serializes Coding Plan material, using a bare key when the endpoint is the
/// catalog default and no base URL needs to travel with it.
pub fn serialize_alibaba_coding_plan_credential(
	token: &str,
	base_url: Option<&str>,
) -> SecretString {
	let Some(base_url) = base_url.map(str::trim).filter(|value| !value.is_empty()) else {
		return SecretString::from(token.to_owned());
	};
	SecretString::from(
		serde_json::to_string(&SerializableEnvelope { token, base_url })
			.expect("credential envelope serialization is infallible"),
	)
}

fn nonempty(value: Option<&str>) -> Option<Str> {
	value
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map(Str::new)
}

/// A key is one run of visible ASCII: it travels in an `Authorization` header.
fn valid_token(token: &str) -> bool {
	!token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Credential shaper that unwraps the stored envelope before provider
/// authentication and routes the request to the stored base URL.
#[derive(Clone, Debug)]
pub struct AlibabaCodingPlanShaper {
	provider: ProviderId,
}

impl AlibabaCodingPlanShaper {
	/// Constructs the Alibaba Coding Plan credential shaper.
	pub fn new() -> Self {
		Self { provider: ProviderId::from(PROVIDER) }
	}

	/// Provider whose credentials this shaper rewrites.
	pub fn provider(&self) -> &ProviderId<str> {
		&self.provider
	}

	/// Replaces an Alibaba Coding Plan credential envelope with its key and,
	/// when it differs from the route's endpoint, its base URL.
	pub fn shape<'a>(
		&'a self,
		raw: &'a SecretString,
		route_base_url: &'a str,
		_deadline: Option<Instant>,
	) -> ProviderShapeFuture<'a> {
		let exposed = raw.expose_secret();
		let shaped = if exposed.trim().starts_with('{') {
			parse_alibaba_coding_plan_credential(exposed).map(
				|AlibabaCodingPlanCredential { token, base_url }| ShapedCredential {
					secret:            Some(token),
					endpoint_override: base_url.filter(|base_url| base_url.as_str() != route_base_url),
				},
			)
		} else {
			None
		};
		Either::Left(ready(shaped))
	}
}

impl Default for AlibabaCodingPlanShaper {
	fn default() -> Self {
		Self::new()
	}
}

/// Typed Alibaba Coding Plan interactive-login failure.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AlibabaCodingPlanLoginError {
	/// Option 3 was selected without a custom URL.
	#[error("Custom URL is required for option 3")]
	CustomUrlRequired,
	/// A required API key was omitted.
	#[error("Alibaba Coding Plan API key is required")]
	ApiKeyRequired,
	/// The API key holds whitespace or a control character.
	#[error("Alibaba Coding Plan API key must not contain whitespace or control characters")]
	InvalidApiKey,
	/// An input used the wrong login response form.
	#[error("invalid Alibaba Coding Plan login response")]
	InvalidResponse,
	/// The API-key validation request could not be constructed or sent.
	#[error("Alibaba Coding Plan API key validation failed")]
	ValidationTransport,
	/// The provider rejected the API key.
	#[error("Alibaba Coding Plan API key validation failed with HTTP {0}")]
	ValidationStatus(u16),
	/// The configured OS credential facility cannot encrypt persistent state.
	#[error("Alibaba Coding Plan credential storage is unavailable")]
	CredentialStorageUnavailable,
	/// Persistent credential or account state could not be updated.
	#[error("Alibaba Coding Plan credential storage failed")]
	Store,
	/// The requested provider or authentication spec does not match this engine.
	#[error("Alibaba Coding Plan authentication is unavailable")]
	Unavailable,
}

/// Interactive login engine for Alibaba Coding Plan credentials.
#[derive(Clone)]
pub struct AlibabaCodingPlanLoginEngine {
	catalog:  Arc<Catalog>,
	store:    Arc<CredentialStore>,
	accounts: AccountPool,
	http:     Arc<dyn OAuthHttpClient>,
	provider: ProviderId,
}

impl AlibabaCodingPlanLoginEngine {
	/// Constructs a persistent provider-scoped Coding Plan login engine.
	pub fn new(
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
		http: Arc<dyn OAuthHttpClient>,
	) -> Self {
		Self { catalog, store, accounts, http, provider: ProviderId::from(PROVIDER) }
	}
}

impl AuthLoginEngine for AlibabaCodingPlanLoginEngine {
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
		let catalog = Arc::clone(&self.catalog);
		let store = Arc::clone(&self.store);
		let accounts = self.accounts.clone();
		let http = Arc::clone(&self.http);
		let expected_provider = self.provider.clone();
		async move {
			if request.provider != expected_provider
				|| catalog
					.auth_spec(&spec)
					.is_none_or(|auth| auth.kind != AuthSpecKind::Bearer)
			{
				return Err(login_error(AlibabaCodingPlanLoginError::Unavailable));
			}
			let provider = catalog
				.provider(&request.provider)
				.ok_or_else(|| login_error(AlibabaCodingPlanLoginError::Unavailable))?;
			let routes = provider.routes.iter().cloned().collect();
			let provider_id = request.provider;
			let id = LoginSessionId::from(format!(
				"alibaba-coding-plan-{}",
				LOGIN_SEQUENCE.fetch_add(1, Ordering::Relaxed)
			));
			let (session, driver, _) = default_login_channels(id);
			tokio::spawn(async move {
				let result = run_login(driver, provider_id, routes, store, accounts, http).await;
				if let Err(error) = result {
					let _ = error.0.emit_error(login_error(error.1)).await;
				}
			});
			Ok(session)
		}
		.boxed()
	}
}

async fn run_login(
	driver: LoginDriver,
	provider_id: ProviderId,
	routes: BTreeSet<omp_catalog::RouteId>,
	store: Arc<CredentialStore>,
	accounts: AccountPool,
	http: Arc<dyn OAuthHttpClient>,
) -> Result<(), (LoginDriver, AlibabaCodingPlanLoginError)> {
	match run_login_inner(&driver, provider_id, routes, store, accounts, http).await {
		Ok(()) => Ok(()),
		Err(error) => Err((driver, error)),
	}
}

/// Official endpoint and console page for a region menu choice, or `None` when
/// the choice is a custom proxy URL. Anything but `2` and `3` is the
/// international default, as in the Token Plan menu.
/// Whether a base URL is one of the official Coding Plan hosts, whichever
/// region the user chose. Those hosts take the one-token chat probe, not the
/// model list, which they do not expose.
fn is_official_base(base_url: &str) -> bool {
	matches!(base_url, ALIBABA_CODING_PLAN_BASE_URL | ALIBABA_CODING_PLAN_CN_BASE_URL)
}

fn official_endpoint(choice: &str) -> Option<(&'static str, &'static str)> {
	match choice.trim() {
		"3" => None,
		"2" => Some((ALIBABA_CODING_PLAN_CN_BASE_URL, CHINA_AUTH_URL)),
		_ => Some((ALIBABA_CODING_PLAN_BASE_URL, INTERNATIONAL_AUTH_URL)),
	}
}

async fn run_login_inner(
	driver: &LoginDriver,
	provider_id: ProviderId,
	routes: BTreeSet<omp_catalog::RouteId>,
	store: Arc<CredentialStore>,
	accounts: AccountPool,
	http: Arc<dyn OAuthHttpClient>,
) -> Result<(), AlibabaCodingPlanLoginError> {
	emit_prompt(driver, "region", REGION_PROMPT, AuthPromptKind::PlainText).await?;
	let region = receive_text(driver, AuthPromptKind::PlainText).await?;
	let (base_url, auth_url, official) = match official_endpoint(&region) {
		Some((base_url, auth_url)) => (Str::new(base_url), auth_url, true),
		None => {
			emit_prompt(driver, "custom-url", CUSTOM_URL_PROMPT, AuthPromptKind::PlainText).await?;
			let custom = receive_text(driver, AuthPromptKind::PlainText).await?;
			let custom = custom.trim().trim_end_matches('/');
			if custom.is_empty() {
				return Err(AlibabaCodingPlanLoginError::CustomUrlRequired);
			}
			let official = is_official_base(custom);
			let auth_url = match custom {
				ALIBABA_CODING_PLAN_CN_BASE_URL => CHINA_AUTH_URL,
				_ => INTERNATIONAL_AUTH_URL,
			};
			(Str::new(custom), auth_url, official)
		},
	};
	driver
		.emit(AuthEvent::OpenUrl { url: Str::new(auth_url), launch: None })
		.await
		.map_err(|_| AlibabaCodingPlanLoginError::InvalidResponse)?;
	emit_prompt(driver, "api-key", API_KEY_PROMPT, AuthPromptKind::ApiKey).await?;
	let token = receive_text(driver, AuthPromptKind::ApiKey).await?;
	let token = token.trim();
	if token.is_empty() {
		return Err(AlibabaCodingPlanLoginError::ApiKeyRequired);
	}
	if !valid_token(token) {
		return Err(AlibabaCodingPlanLoginError::InvalidApiKey);
	}
	validate_token(http.as_ref(), base_url.as_str(), token, official).await?;

	let base_url_override =
		(base_url.as_str() != ALIBABA_CODING_PLAN_BASE_URL).then_some(base_url.as_str());
	let serialized = serialize_alibaba_coding_plan_credential(token, base_url_override);
	let principal = PrincipalId::from(PRINCIPAL);
	let account = AccountId::from(format!("{provider_id}:{PRINCIPAL}"));
	let bytes = SecretBox::new(Box::new(serialized.expose_secret().as_bytes().to_vec()));
	let metadata = store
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
	accounts
		.upsert(AccountRecord {
			account: account.clone(),
			principal: principal.clone(),
			provider: provider_id.clone(),
			routes,
			enabled: true,
			credential_generation: metadata.generation,
			routing: AccountRoutingContext::default(),
		})
		.map_err(|_| AlibabaCodingPlanLoginError::Store)?;
	driver
		.emit(AuthEvent::Complete(AccountSummary {
			account,
			provider: provider_id,
			principal: Some(principal),
			label: Some(Str::new(PROVIDER)),
			state: AccountState::Active,
		}))
		.await
		.map_err(|_| AlibabaCodingPlanLoginError::InvalidResponse)
}

async fn emit_prompt(
	driver: &LoginDriver,
	id: &'static str,
	message: &'static str,
	input: AuthPromptKind,
) -> Result<(), AlibabaCodingPlanLoginError> {
	driver
		.emit(AuthEvent::Prompt(AuthPrompt { id: Str::new(id), message: Str::new(message), input }))
		.await
		.map_err(|_| AlibabaCodingPlanLoginError::InvalidResponse)
}

async fn receive_text(
	driver: &LoginDriver,
	expected: AuthPromptKind,
) -> Result<String, AlibabaCodingPlanLoginError> {
	match (
		expected,
		driver
			.receive()
			.await
			.map_err(|_| AlibabaCodingPlanLoginError::InvalidResponse)?,
	) {
		(AuthPromptKind::ApiKey, AuthInput::ApiKey(value)) => Ok(value.expose_secret().to_owned()),
		(AuthPromptKind::PlainText, AuthInput::PlainText(value)) => Ok(value.to_string()),
		_ => Err(AlibabaCodingPlanLoginError::InvalidResponse),
	}
}

/// Checks the key against the endpoint it will be stored for: one completion
/// for an official host, the model list for a custom proxy.
async fn validate_token(
	http: &dyn OAuthHttpClient,
	base_url: &str,
	token: &str,
	official: bool,
) -> Result<(), AlibabaCodingPlanLoginError> {
	let mut headers = HeaderMap::new();
	let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
		.map_err(|_| AlibabaCodingPlanLoginError::ValidationTransport)?;
	authorization.set_sensitive(true);
	headers.insert(AUTHORIZATION, authorization);
	let request = if official {
		headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
		headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
		OAuthHttpRequest::new(
			Method::POST,
			&format!("{base_url}/chat/completions"),
			headers,
			Some(SecretString::from(VALIDATION_BODY.to_owned())),
		)
	} else {
		OAuthHttpRequest::new(Method::GET, &format!("{base_url}/models"), headers, None)
	}
	.map_err(|_| AlibabaCodingPlanLoginError::ValidationTransport)?;
	let response = http
		.execute(request)
		.await
		.map_err(|_| AlibabaCodingPlanLoginError::ValidationTransport)?;
	if !(200..300).contains(&response.status) {
		return Err(AlibabaCodingPlanLoginError::ValidationStatus(response.status));
	}
	Ok(())
}

fn unix_millis(now: SystemTime) -> Result<u64, AlibabaCodingPlanLoginError> {
	now.duration_since(SystemTime::UNIX_EPOCH)
		.map_err(|_| AlibabaCodingPlanLoginError::Store)?
		.as_millis()
		.try_into()
		.map_err(|_| AlibabaCodingPlanLoginError::Store)
}

fn credential_store_error(error: StoreError) -> AlibabaCodingPlanLoginError {
	if matches!(error, StoreError::Key(KeyError::Unavailable | KeyError::OsCredential)) {
		AlibabaCodingPlanLoginError::CredentialStorageUnavailable
	} else {
		AlibabaCodingPlanLoginError::Store
	}
}

fn login_error(error: AlibabaCodingPlanLoginError) -> Error {
	let message = Str::new(error.to_string());
	Error::new(
		match error {
			AlibabaCodingPlanLoginError::ValidationStatus(_)
			| AlibabaCodingPlanLoginError::ValidationTransport
			| AlibabaCodingPlanLoginError::ApiKeyRequired
			| AlibabaCodingPlanLoginError::InvalidApiKey => ErrorKind::Authentication,
			AlibabaCodingPlanLoginError::CredentialStorageUnavailable => {
				ErrorKind::CredentialStorageUnavailable
			},
			AlibabaCodingPlanLoginError::Store => ErrorKind::InternalInvariant,
			_ => ErrorKind::InvalidRequest,
		},
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
	.code(message.clone())
	.detail(ErrorDetail::provider(message))
}

#[cfg(test)]
mod tests {
	use std::{env, fs, path::PathBuf, time::Duration};

	use futures::future::Either;
	use omp_core::SecretString;
	use parking_lot::Mutex;
	use tokio::time;

	use super::{
		super::{
			CredentialNeed, CredentialSource, HeadlessKeySource, KeyId, OAuthHttpResponse,
			OAuthTransportError, StoredCredentialSource,
		},
		*,
	};
	use crate::answer::AuthResponse;

	/// What one fixture request carried.
	#[derive(Clone, Debug, Eq, PartialEq)]
	struct Recorded {
		method:        Method,
		url:           String,
		authorization: String,
		content_type:  Option<String>,
		body:          Option<String>,
	}

	/// Answers every request with one status and records it. No network.
	struct FixtureHttp {
		status:   u16,
		requests: Mutex<Vec<Recorded>>,
	}

	impl OAuthHttpClient for FixtureHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (method, url, headers, body) = request.into_parts();
			let text = |name: http::HeaderName| {
				headers
					.get(name)
					.and_then(|value| value.to_str().ok())
					.map(str::to_owned)
			};
			self.requests.lock().push(Recorded {
				method,
				url: url.to_string(),
				authorization: text(AUTHORIZATION).unwrap_or_default(),
				content_type: text(CONTENT_TYPE),
				body: body.map(|body| body.expose_secret().to_owned()),
			});
			let status = self.status;
			async move {
				Ok(OAuthHttpResponse {
					status,
					headers: HeaderMap::new(),
					body: SecretString::from(String::new()),
				})
			}
			.boxed()
		}
	}

	async fn next_event(session: &AuthSession) -> AuthEvent {
		time::timeout(Duration::from_secs(1), session.events.recv_async())
			.await
			.expect("login event timeout")
			.expect("login event channel")
			.expect("successful login event")
	}

	async fn respond(session: &AuthSession, input: AuthInput) {
		session
			.responses
			.send_async(AuthResponse { session: session.id.clone(), input })
			.await
			.expect("login response");
	}

	fn test_store(label: &str) -> (Arc<CredentialStore>, PathBuf) {
		let suffix = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.expect("current timestamp")
			.as_nanos();
		let path = env::temp_dir()
			.join(format!("omp-alibaba-coding-plan-{label}-{}-{suffix}.sqlite", std::process::id()));
		let store = CredentialStore::open(
			&path,
			Arc::new(HeadlessKeySource::new(KeyId::new(format!("alibaba-coding-{label}")), [7; 32])),
		)
		.expect("test credential store");
		(Arc::new(store), path)
	}

	/// One scripted sign-in: the menu choice, the optional custom URL, the key,
	/// and the status every validation request is answered with.
	struct Script<'a> {
		status:     u16,
		region:     &'a str,
		custom_url: Option<&'a str>,
		key:        &'a str,
	}

	struct Run {
		result:   Result<(), AlibabaCodingPlanLoginError>,
		open_url: Option<String>,
		requests: Vec<Recorded>,
		store:    Arc<CredentialStore>,
		path:     PathBuf,
	}

	impl Drop for Run {
		fn drop(&mut self) {
			let _ = fs::remove_file(&self.path);
		}
	}

	/// Drives `run_login_inner` through the prompts a real session would show.
	async fn drive(label: &str, script: Script<'_>) -> Run {
		let (store, path) = test_store(label);
		drive_with(store, path, label, script).await
	}

	async fn drive_with(
		store: Arc<CredentialStore>,
		path: PathBuf,
		label: &str,
		script: Script<'_>,
	) -> Run {
		let http =
			Arc::new(FixtureHttp { status: script.status, requests: Mutex::new(Vec::new()) });
		let (session, driver, _) =
			default_login_channels(LoginSessionId::from(format!("test-{label}")));
		let task_store = Arc::clone(&store);
		let task_http: Arc<dyn OAuthHttpClient> = http.clone();
		let task = tokio::spawn(async move {
			run_login_inner(
				&driver,
				ProviderId::from(PROVIDER),
				BTreeSet::new(),
				task_store,
				AccountPool::new(),
				task_http,
			)
			.await
		});
		let mut open_url = None;
		let AuthEvent::Prompt(prompt) = next_event(&session).await else {
			panic!("region prompt");
		};
		assert_eq!(prompt.message, REGION_PROMPT);
		assert_eq!(prompt.input, AuthPromptKind::PlainText);
		respond(&session, AuthInput::PlainText(Str::new(script.region))).await;
		let custom_blank = script.region.trim() == "3"
			&& script
				.custom_url
				.is_none_or(|custom| custom.trim().trim_end_matches('/').is_empty());
		if script.region.trim() == "3" {
			let AuthEvent::Prompt(prompt) = next_event(&session).await else {
				panic!("custom URL prompt");
			};
			assert_eq!(prompt.message, CUSTOM_URL_PROMPT);
			assert_eq!(prompt.input, AuthPromptKind::PlainText);
			respond(&session, AuthInput::PlainText(Str::new(script.custom_url.unwrap_or_default())))
				.await;
		}
		let completed = if custom_blank {
			false
		} else {
			let AuthEvent::OpenUrl { url, launch: None } = next_event(&session).await else {
				panic!("authorization URL");
			};
			open_url = Some(url.to_string());
			let AuthEvent::Prompt(prompt) = next_event(&session).await else {
				panic!("API key prompt");
			};
			assert_eq!(prompt.message, API_KEY_PROMPT);
			assert_eq!(prompt.input, AuthPromptKind::ApiKey);
			respond(&session, AuthInput::ApiKey(SecretString::from(script.key.to_owned()))).await;
			// A finished sign-in ends with `Complete`; a refused one drops its
			// driver, which closes the event channel.
			match time::timeout(Duration::from_secs(1), session.events.recv_async()).await {
				Ok(Ok(Ok(AuthEvent::Complete(_)))) => true,
				Ok(Ok(Ok(_))) => panic!("unexpected login event after the API key"),
				_ => false,
			}
		};
		let result = time::timeout(Duration::from_secs(1), task)
			.await
			.expect("login task timeout")
			.expect("login task");
		assert_eq!(completed, result.is_ok(), "Complete is emitted exactly when the login succeeds");
		let requests = http.requests.lock().clone();
		Run { result, open_url, requests, store, path }
	}

	/// The key stored for the provider's sign-in account, if there is one.
	async fn stored_secret(store: &Arc<CredentialStore>) -> Option<String> {
		let source = StoredCredentialSource::new(Arc::clone(store));
		let lease = CredentialSource::lease(&source, CredentialNeed {
			spec:        AuthSpecId::from("test"),
			account:     Some(AccountId::from(format!("{PROVIDER}:{PRINCIPAL}"))),
			principal:   None,
			valid_after: SystemTime::UNIX_EPOCH,
			credential:  Default::default(),
		})
		.await
		.ok()?;
		assert_eq!(lease.kind(), super::super::CredentialKind::Bearer);
		Some(
			lease
				.scalar_secret()
				.expect("scalar credential")
				.expose_secret()
				.to_owned(),
		)
	}

	fn probe(base_url: &str) -> Recorded {
		Recorded {
			method:        Method::POST,
			url:           format!("{base_url}/chat/completions"),
			authorization: "Bearer sk-sp-test".to_owned(),
			content_type:  Some("application/json".to_owned()),
			body:          Some(VALIDATION_BODY.to_owned()),
		}
	}

	fn model_list(base_url: &str) -> Recorded {
		Recorded {
			method:        Method::GET,
			url:           format!("{base_url}/models"),
			authorization: "Bearer sk-sp-test".to_owned(),
			content_type:  None,
			body:          None,
		}
	}

	fn ok(region: &'static str, custom_url: Option<&'static str>) -> Script<'static> {
		Script { status: 200, region, custom_url, key: "sk-sp-test" }
	}

	#[test]
	fn region_choice_maps_to_the_official_endpoint_and_console_page() {
		assert_eq!(
			official_endpoint("1"),
			Some((ALIBABA_CODING_PLAN_BASE_URL, INTERNATIONAL_AUTH_URL))
		);
		assert_eq!(official_endpoint(" 2 "), Some((ALIBABA_CODING_PLAN_CN_BASE_URL, CHINA_AUTH_URL)));
		assert_eq!(official_endpoint("3"), None);
		for choice in ["", "4", "china", "international"] {
			assert_eq!(
				official_endpoint(choice),
				Some((ALIBABA_CODING_PLAN_BASE_URL, INTERNATIONAL_AUTH_URL)),
				"{choice:?} falls back to international"
			);
		}
	}

	#[test]
	fn international_base_url_is_the_catalog_route_endpoint() {
		let catalog = Catalog::embedded();
		let provider = catalog
			.provider(ProviderId::from_ref(PROVIDER))
			.expect("Alibaba Coding Plan provider");
		let route = provider
			.routes
			.iter()
			.find_map(|route| catalog.route(route))
			.expect("Alibaba Coding Plan route");
		assert_eq!(route.endpoint.base_url.as_str(), ALIBABA_CODING_PLAN_BASE_URL);
		let spec = catalog
			.auth_spec(
				provider
					.auth
					.first()
					.expect("Alibaba Coding Plan auth spec id"),
			)
			.expect("Alibaba Coding Plan auth spec");
		assert_eq!(spec.kind, AuthSpecKind::Bearer);
	}

	#[test]
	fn engine_supports_only_its_provider() {
		let (store, path) = test_store("supports");
		let http: Arc<dyn OAuthHttpClient> =
			Arc::new(FixtureHttp { status: 200, requests: Mutex::new(Vec::new()) });
		let engine = AlibabaCodingPlanLoginEngine::new(
			Arc::new(Catalog::embedded().clone()),
			store,
			AccountPool::new(),
			http,
		);
		assert_eq!(engine.method(), AuthMethod::ApiKey);
		assert!(engine.supports(ProviderId::from_ref("alibaba-coding-plan")));
		assert!(!engine.supports(ProviderId::from_ref("alibaba-token-plan")));
		assert!(!engine.supports(ProviderId::from_ref("openai")));
		let _ = fs::remove_file(path);
	}

	#[test]
	fn unavailable_credential_key_has_distinct_login_error() {
		assert_eq!(
			credential_store_error(StoreError::Key(KeyError::Unavailable)),
			AlibabaCodingPlanLoginError::CredentialStorageUnavailable
		);
	}

	#[test]
	fn parse_rejects_malformed_json_and_non_token_material() {
		assert!(parse_alibaba_coding_plan_credential("{oops").is_none());
		assert!(parse_alibaba_coding_plan_credential(r#"{"token":"two words"}"#).is_none());
		assert!(
			parse_alibaba_coding_plan_credential(r#"{"baseUrl":"https://x.example/v1"}"#).is_none()
		);
		assert!(parse_alibaba_coding_plan_credential("").is_none());
		assert!(parse_alibaba_coding_plan_credential("has space").is_none());
	}

	#[test]
	fn serialization_round_trips_and_preserves_wire_field_names() {
		let serialized = serialize_alibaba_coding_plan_credential(
			"sk-sp-test",
			Some(ALIBABA_CODING_PLAN_CN_BASE_URL),
		);
		assert_eq!(
			serialized.expose_secret(),
			format!(r#"{{"token":"sk-sp-test","baseUrl":"{ALIBABA_CODING_PLAN_CN_BASE_URL}"}}"#)
		);
		let parsed =
			parse_alibaba_coding_plan_credential(serialized.expose_secret()).expect("credential");
		assert_eq!(parsed.token.expose_secret(), "sk-sp-test");
		assert_eq!(parsed.base_url.as_deref(), Some(ALIBABA_CODING_PLAN_CN_BASE_URL));
		let debug = format!("{parsed:?}");
		assert!(!debug.contains("sk-sp-test"));
		assert!(debug.contains("[REDACTED]"));
		assert_eq!(
			serialize_alibaba_coding_plan_credential("sk-sp-test", None).expose_secret(),
			"sk-sp-test"
		);
		assert_eq!(
			serialize_alibaba_coding_plan_credential("sk-sp-test", Some("  ")).expose_secret(),
			"sk-sp-test"
		);
	}

	#[tokio::test]
	async fn shaper_unwraps_the_envelope_and_routes_to_its_base_url() {
		let raw = serialize_alibaba_coding_plan_credential(
			"sk-sp-test",
			Some(ALIBABA_CODING_PLAN_CN_BASE_URL),
		);
		let shaper = AlibabaCodingPlanShaper::new();
		assert_eq!(shaper.provider().as_str(), "alibaba-coding-plan");
		let future = shaper.shape(&raw, ALIBABA_CODING_PLAN_BASE_URL, None);
		assert!(matches!(&future, Either::Left(_)));
		let shaped = future.await.expect("envelope rewrite");
		assert_eq!(
			shaped
				.secret
				.as_ref()
				.expect("replacement key")
				.expose_secret(),
			"sk-sp-test"
		);
		assert_eq!(shaped.endpoint_override.as_deref(), Some(ALIBABA_CODING_PLAN_CN_BASE_URL));
	}

	#[tokio::test]
	async fn shaper_ignores_an_endpoint_the_route_already_has_and_bare_keys() {
		let raw = SecretString::from(format!(
			r#"{{"token":"sk-sp-test","baseUrl":"{ALIBABA_CODING_PLAN_BASE_URL}"}}"#
		));
		let shaper = AlibabaCodingPlanShaper::new();
		let shaped = shaper
			.shape(&raw, ALIBABA_CODING_PLAN_BASE_URL, None)
			.await
			.expect("envelope rewrite");
		assert_eq!(shaped.secret.as_ref().expect("key").expose_secret(), "sk-sp-test");
		assert_eq!(shaped.endpoint_override, None);
		let bare = SecretString::from("sk-sp-test".to_owned());
		let future = shaper.shape(&bare, ALIBABA_CODING_PLAN_BASE_URL, None);
		assert!(matches!(&future, Either::Left(_)));
		assert!(future.await.is_none());
	}

	#[tokio::test]
	async fn international_login_probes_one_completion_and_stores_a_bare_key() {
		let run = drive("international", ok("1", None)).await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(run.open_url.as_deref(), Some(INTERNATIONAL_AUTH_URL));
		assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_BASE_URL)]);
		assert_eq!(stored_secret(&run.store).await.as_deref(), Some("sk-sp-test"));
	}

	#[tokio::test]
	async fn blank_and_unrecognised_region_choices_sign_in_to_international() {
		for (index, choice) in ["", " ", "4", "china"].into_iter().enumerate() {
			let run = drive(&format!("fallback-{index}"), ok(choice, None)).await;
			assert_eq!(run.result, Ok(()), "{choice:?}");
			assert_eq!(run.open_url.as_deref(), Some(INTERNATIONAL_AUTH_URL), "{choice:?}");
			assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_BASE_URL)], "{choice:?}");
			assert_eq!(stored_secret(&run.store).await.as_deref(), Some("sk-sp-test"), "{choice:?}");
		}
	}

	#[tokio::test]
	async fn china_login_probes_the_china_endpoint_and_stores_its_base_url() {
		let run = drive("china", ok("2", None)).await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(run.open_url.as_deref(), Some(CHINA_AUTH_URL));
		assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_CN_BASE_URL)]);
		assert_eq!(
			stored_secret(&run.store).await,
			Some(format!(r#"{{"token":"sk-sp-test","baseUrl":"{ALIBABA_CODING_PLAN_CN_BASE_URL}"}}"#))
		);
	}

	#[tokio::test]
	async fn custom_region_lists_models_and_strips_trailing_slashes() {
		let run = drive("custom", ok("3", Some(" https://proxy.example/v1// "))).await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(run.open_url.as_deref(), Some(INTERNATIONAL_AUTH_URL));
		assert_eq!(run.requests, vec![model_list("https://proxy.example/v1")]);
		assert_eq!(
			stored_secret(&run.store).await.as_deref(),
			Some(r#"{"token":"sk-sp-test","baseUrl":"https://proxy.example/v1"}"#)
		);
	}

	#[tokio::test]
	async fn custom_url_equal_to_the_default_endpoint_stores_a_bare_key() {
		let run =
			drive("custom-default", ok("3", Some("https://coding-intl.dashscope.aliyuncs.com/v1/")))
				.await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_BASE_URL)]);
		assert_eq!(stored_secret(&run.store).await.as_deref(), Some("sk-sp-test"));
	}

	#[tokio::test]
	async fn custom_url_equal_to_the_china_endpoint_probes_completion_on_china_auth() {
		let run = drive("custom-cn", ok("3", Some(ALIBABA_CODING_PLAN_CN_BASE_URL))).await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(run.open_url.as_deref(), Some(CHINA_AUTH_URL));
		assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_CN_BASE_URL)]);
		assert_eq!(
			stored_secret(&run.store).await.as_deref(),
			Some(format!(r#"{{"token":"sk-sp-test","baseUrl":"{ALIBABA_CODING_PLAN_CN_BASE_URL}"}}"#))
				.as_deref()
		);
	}

	#[tokio::test]
	async fn custom_region_without_a_url_is_refused_before_any_request() {
		for (index, custom) in [None, Some(""), Some(" / ")].into_iter().enumerate() {
			let run = drive(&format!("no-url-{index}"), ok("3", custom)).await;
			assert_eq!(run.result, Err(AlibabaCodingPlanLoginError::CustomUrlRequired));
			assert!(run.requests.is_empty());
			assert_eq!(stored_secret(&run.store).await, None);
		}
	}

	#[tokio::test]
	async fn unusable_api_keys_are_refused_before_any_request() {
		let blank = drive("blank-key", Script { key: "  ", ..ok("1", None) }).await;
		assert_eq!(blank.result, Err(AlibabaCodingPlanLoginError::ApiKeyRequired));
		assert!(blank.requests.is_empty());
		assert_eq!(stored_secret(&blank.store).await, None);
		for (index, key) in ["sk sp", "sk-sp\ntest"].into_iter().enumerate() {
			let run = drive(&format!("bad-key-{index}"), Script { key, ..ok("1", None) }).await;
			assert_eq!(run.result, Err(AlibabaCodingPlanLoginError::InvalidApiKey), "{key:?}");
			assert!(run.requests.is_empty(), "{key:?}");
			assert_eq!(stored_secret(&run.store).await, None, "{key:?}");
		}
	}

	#[tokio::test]
	async fn a_rejected_key_is_not_stored() {
		for (index, status) in [401_u16, 403, 500].into_iter().enumerate() {
			let run = drive(&format!("rejected-{index}"), Script { status, ..ok("2", None) }).await;
			assert_eq!(run.result, Err(AlibabaCodingPlanLoginError::ValidationStatus(status)));
			assert_eq!(run.requests, vec![probe(ALIBABA_CODING_PLAN_CN_BASE_URL)]);
			assert_eq!(stored_secret(&run.store).await, None, "HTTP {status}");
		}
	}

	#[tokio::test]
	async fn sign_in_replaces_a_key_the_generic_engine_stored() {
		let (store, path) = test_store("replace");
		let account = AccountId::from(format!("{PROVIDER}:{PRINCIPAL}"));
		let principal = PrincipalId::from(PRINCIPAL);
		let old = SecretBox::new(Box::new(b"sk-sp-old".to_vec()));
		store
			.put(CredentialWrite {
				account_id:          &account,
				principal_id:        &principal,
				kind:                "bearer",
				secret:              &old,
				expires_at_ms:       None,
				origin:              CredentialOrigin::Persistent,
				now_ms:              unix_millis(SystemTime::now()).expect("clock"),
				expected_generation: None,
			})
			.expect("key stored by the generic engine");
		assert_eq!(stored_secret(&store).await.as_deref(), Some("sk-sp-old"));
		let run = drive_with(store, path, "replace", ok("1", None)).await;
		assert_eq!(run.result, Ok(()));
		assert_eq!(stored_secret(&run.store).await.as_deref(), Some("sk-sp-test"));
	}
}
