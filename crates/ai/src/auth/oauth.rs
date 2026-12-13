//! Generic OAuth PKCE, device, paste, and refresh protocol engines.

mod callback;
mod custom;
pub(crate) mod devin_windsurf;

use std::{
	fmt,
	future::Future,
	str,
	sync::Arc,
	time::{Duration, SystemTime},
};

use futures::{
	FutureExt,
	future::{BoxFuture, Either, Ready, ready, select},
};
use http::{
	HeaderMap, HeaderValue, Method,
	header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
};
use omp_catalog::{
	ProviderId,
	provider::{OAuthExchangeKind, PrincipalResolution},
};
use omp_core::{ExposeSecret, SecretBox, SecretString, Str, base64_url, sf};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use tokio::time;
use url::Url;
use zeroize::Zeroizing;

use super::{
	lease::{AuthRejection, AuthRejectionKind, CredentialLease, LeaseMeta},
	login::{LoginChannelError, LoginDriver},
	spec::{
		OAuthClientSpec, OAuthCustomSpec, OAuthDeviceSpec, OAuthParameter, OAuthPasteSpec,
		OAuthPkceSpec, OAuthRefreshSpec, PkceCompletion,
	},
	store::{CredentialOrigin, CredentialStore, OAuthCredentialWrite, StoreError},
};
use crate::{
	account::{
		CredentialFreshness, PersistentRefreshLease, RefreshCoordinator, RefreshError,
		RefreshOperationError, RefreshOutcome, RefreshRequest, RefreshedCredential,
		TerminalRefreshCode,
	},
	answer::{AuthEvent, AuthPrompt, AuthPromptKind},
	call::AuthInput,
	codec::{
		ProviderHookError, ProviderRefreshHookRequest, ProviderRefreshReason, ProviderResponseHooks,
	},
	id::{AccountId, PrincipalId, ProjectId},
};

const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const CODEX_AUTH_CLAIM: &str = "https://api.openai.com/auth";
const CODEX_DATA_RESIDENCY_CLAIM: &str = "chatgpt_data_residency";
const CODEX_COMPUTE_RESIDENCY_CLAIM: &str = "chatgpt_compute_residency";

pub use omp_oauth::{
	OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse, OAuthTransportError, SystemOAuthHttpClient,
};

/// Production wall clock and bounded asynchronous sleeper for OAuth polling.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemOAuthClock;

impl OAuthClock for SystemOAuthClock {
	fn now(&self) -> SystemTime {
		SystemTime::now()
	}

	fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
		async move { time::sleep(duration).await }.boxed()
	}
}

/// Injectable clock and bounded sleeping used by device polling.
pub trait OAuthClock: Send + Sync {
	/// Current wall clock used for expiry calculations.
	fn now(&self) -> SystemTime;
	/// Sleeps for one server-bounded polling interval.
	fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()>;
}

/// Injectable cryptographic entropy used by PKCE and state generation.
pub trait OAuthEntropy: Send + Sync {
	/// Fills the destination with cryptographically secure bytes.
	fn fill(&self, destination: &mut [u8]) -> Result<(), OAuthError>;
}

/// Operating-system cryptographic entropy source.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemEntropySource;

impl OAuthEntropy for SystemEntropySource {
	fn fill(&self, destination: &mut [u8]) -> Result<(), OAuthError> {
		SystemRandom::new()
			.fill(destination)
			.map_err(|_| OAuthError::Entropy)
	}
}

/// One typed custom OAuth exchange implementation.
pub trait OAuthCustomHandler: Send + Sync {
	/// Exact catalog engine discriminator handled by this implementation.
	fn exchange_kind(&self) -> OAuthExchangeKind;

	/// Runs the typed exchange over the bounded login channel.
	fn exchange<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		driver: &'a LoginDriver,
	) -> BoxFuture<'a, Result<OAuthTokenSet, OAuthError>>;

	/// Refreshes a token for protocols whose renewal wire shape is custom.
	///
	/// Protocols without renewal answer `RefreshUnsupported` without
	/// allocating; a real refresh boxes one cold network round trip.
	fn refresh<'a>(
		&'a self,
		_spec: &'a OAuthCustomSpec,
		_refresh_token: SecretString,
	) -> OAuthRefreshFuture<'a> {
		Either::Left(ready(Err(OAuthError::RefreshUnsupported)))
	}

	/// Refreshes a grant with its recorded account binding (ADR 0059 S5). The
	/// default ignores the binding, so only account-bound protocols see it.
	fn refresh_bound<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		refresh_token: SecretString,
		_binding: AccountBinding,
	) -> OAuthRefreshFuture<'a> {
		self.refresh(spec, refresh_token)
	}
}

/// Future returned by [`OAuthCustomHandler::refresh`].
pub type OAuthRefreshFuture<'a> = Either<
	Ready<Result<OAuthTokenSet, OAuthError>>,
	BoxFuture<'a, Result<OAuthTokenSet, OAuthError>>,
>;

/// Registry dispatching custom OAuth strictly by catalog exchange enum.
#[derive(Default)]
pub struct OAuthCustomDispatcher {
	handlers: Vec<Arc<dyn OAuthCustomHandler>>,
}

impl OAuthCustomDispatcher {
	/// Constructs an empty dispatcher.
	pub const fn new() -> Self {
		Self { handlers: Vec::new() }
	}

	/// Constructs the complete built-in custom exchange registry.
	pub fn builtin(
		http: Arc<dyn OAuthHttpClient>,
		clock: Arc<dyn OAuthClock>,
	) -> Result<Self, OAuthCustomDispatchError> {
		Self::builtin_with_snowflake(http, clock, None)
	}

	/// Constructs the built-in registry with the Snowflake account the driver
	/// validated once from `OMP_SNOWFLAKE_ACCOUNT` (ADR 0059 S5).
	pub fn builtin_with_snowflake(
		http: Arc<dyn OAuthHttpClient>,
		clock: Arc<dyn OAuthClock>,
		snowflake_account: Option<crate::provider::snowflake::SnowflakeAccountConfig>,
	) -> Result<Self, OAuthCustomDispatchError> {
		let mut dispatcher = Self::new();
		custom::register_all(&mut dispatcher, snowflake_account, http, clock)?;
		Ok(dispatcher)
	}

	/// Registers one handler, rejecting duplicate typed discriminators.
	pub fn register(
		&mut self,
		handler: Arc<dyn OAuthCustomHandler>,
	) -> Result<(), OAuthCustomDispatchError> {
		let kind = handler.exchange_kind();
		if self
			.handlers
			.iter()
			.any(|candidate| candidate.exchange_kind() == kind)
		{
			return Err(OAuthCustomDispatchError::Duplicate(kind));
		}
		self.handlers.push(handler);
		Ok(())
	}

	/// Dispatches exactly the catalog-selected exchange or fails planning
	/// safely.
	pub async fn exchange(
		&self,
		spec: &OAuthCustomSpec,
		driver: &LoginDriver,
	) -> Result<OAuthTokenSet, OAuthCustomDispatchError> {
		let handler = self
			.handlers
			.iter()
			.find(|handler| handler.exchange_kind() == spec.exchange)
			.ok_or(OAuthCustomDispatchError::Unavailable(spec.exchange))?;
		handler
			.exchange(spec, driver)
			.await
			.map_err(OAuthCustomDispatchError::Protocol)
	}

	pub(crate) async fn refresh(
		&self,
		spec: &OAuthCustomSpec,
		refresh_token: SecretString,
	) -> Result<OAuthTokenSet, OAuthError> {
		let handler = self
			.handlers
			.iter()
			.find(|handler| handler.exchange_kind() == spec.exchange)
			.ok_or(OAuthError::RefreshUnsupported)?;
		handler.refresh(spec, refresh_token).await
	}

	pub(crate) async fn refresh_bound(
		&self,
		spec: &OAuthCustomSpec,
		refresh_token: SecretString,
		binding: AccountBinding,
	) -> Result<OAuthTokenSet, OAuthError> {
		let handler = self
			.handlers
			.iter()
			.find(|handler| handler.exchange_kind() == spec.exchange)
			.ok_or(OAuthError::RefreshUnsupported)?;
		handler.refresh_bound(spec, refresh_token, binding).await
	}
}

impl fmt::Debug for OAuthCustomDispatcher {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("OAuthCustomDispatcher")
			.field(
				"exchange_kinds",
				&self
					.handlers
					.iter()
					.map(|handler| handler.exchange_kind())
					.collect::<Vec<_>>(),
			)
			.finish()
	}
}

/// Typed custom OAuth dispatch failure.
#[derive(Debug, thiserror::Error)]
pub enum OAuthCustomDispatchError {
	/// A handler for the exact catalog exchange was already registered.
	#[error("duplicate custom OAuth exchange handler for {0}")]
	Duplicate(OAuthExchangeKind),
	/// No handler constructs the exact advertised exchange.
	#[error("custom OAuth exchange handler is unavailable for {0}")]
	Unavailable(OAuthExchangeKind),
	/// The selected exchange failed with secret-free protocol evidence.
	#[error(transparent)]
	Protocol(#[from] OAuthError),
}

/// Data-driven OAuth protocol engine.
pub struct OAuthEngine<'a, C: ?Sized, K: ?Sized, R = SystemEntropySource> {
	http:    &'a C,
	clock:   &'a K,
	entropy: R,
}

impl<'a, C, K> OAuthEngine<'a, C, K, SystemEntropySource>
where
	C: ?Sized,
	K: ?Sized,
{
	/// Constructs an engine using operating-system cryptographic entropy.
	pub const fn new(http: &'a C, clock: &'a K) -> Self {
		Self { http, clock, entropy: SystemEntropySource }
	}
}

impl<'a, C, K, R> OAuthEngine<'a, C, K, R>
where
	C: OAuthHttpClient + ?Sized,
	K: OAuthClock + ?Sized,
	R: OAuthEntropy,
{
	/// Constructs an engine with deterministic injectable entropy.
	pub const fn with_entropy(http: &'a C, clock: &'a K, entropy: R) -> Self {
		Self { http, clock, entropy }
	}

	/// Starts a PKCE flow and emits browser/prompt events.
	pub async fn begin_pkce(
		&self,
		spec: &OAuthPkceSpec,
		driver: &LoginDriver,
	) -> Result<PkcePending, OAuthError> {
		let material = omp_oauth::generate_pkce(|bytes| self.entropy.fill(bytes))?;
		let (verifier, challenge, state) = material.into_parts();
		let mut url = parse_http_url(&spec.authorize_url)?;
		{
			let mut query = url.query_pairs_mut();
			query
				.append_pair("response_type", "code")
				.append_pair("client_id", &spec.client.client_id)
				.append_pair("redirect_uri", &spec.redirect_uri)
				.append_pair("code_challenge", challenge.as_str())
				.append_pair("code_challenge_method", "S256")
				.append_pair("state", &state);
			if !spec.client.scopes.is_empty() {
				let scope = spec
					.client
					.scopes
					.iter()
					.map(Str::as_str)
					.collect::<Vec<_>>()
					.join(" ");
				query.append_pair("scope", &scope);
			}
			if let Some(audience) = &spec.client.audience {
				query.append_pair("audience", audience);
			}
			for parameter in &spec.authorize_params {
				query.append_pair(&parameter.name, &parameter.value);
			}
		}
		let callback_server = match spec.completion {
			PkceCompletion::CallbackUrl | PkceCompletion::PasteCallbackUrl => {
				start_callback_server(&spec.redirect_uri, &state).await
			},
			PkceCompletion::PasteCode => None,
		};
		let authorization_url = Str::new(url.as_str());
		if let Some(server) = &callback_server {
			server.arm(authorization_url.clone());
		}
		let launch = callback_server
			.as_ref()
			.map(callback::CallbackServer::launch_url);
		driver
			.emit(AuthEvent::OpenUrl { url: authorization_url, launch })
			.await?;
		let (id, message, input) = match spec.completion {
			PkceCompletion::CallbackUrl if callback_server.is_some() => (
				"oauth-callback",
				"Complete authorization in the opened browser",
				AuthPromptKind::Confirmation,
			),
			PkceCompletion::CallbackUrl => (
				"oauth-callback-url",
				"Paste the complete authorization callback URL",
				AuthPromptKind::AuthorizationCode,
			),
			PkceCompletion::PasteCallbackUrl => (
				"oauth-callback-url",
				"Paste the complete authorization callback URL",
				AuthPromptKind::AuthorizationCode,
			),
			PkceCompletion::PasteCode => {
				("oauth-code", "Paste the authorization code", AuthPromptKind::AuthorizationCode)
			},
		};
		driver
			.emit(AuthEvent::Prompt(AuthPrompt {
				id: Str::new(id),
				message: Str::new(message),
				input,
			}))
			.await?;
		Ok(PkcePending {
			verifier,
			state,
			redirect_uri: spec.redirect_uri.clone(),
			completion: spec.completion,
			callback_server,
		})
	}

	/// Waits for either the loopback redirect or typed manual PKCE input.
	pub async fn receive_pkce_input(
		&self,
		pending: &mut PkcePending,
		driver: &LoginDriver,
	) -> Result<AuthInput, OAuthError> {
		receive_callback_input(driver, pending.callback_server.take()).await
	}

	/// Completes a PKCE exchange from typed login input.
	pub async fn complete_pkce(
		&self,
		spec: &OAuthPkceSpec,
		pending: PkcePending,
		input: AuthInput,
	) -> Result<OAuthTokenSet, OAuthError> {
		let code = match (pending.completion, input) {
			(PkceCompletion::PasteCode, AuthInput::AuthorizationCode(code)) => code,
			(
				PkceCompletion::CallbackUrl | PkceCompletion::PasteCallbackUrl,
				AuthInput::CallbackUrl(callback) | AuthInput::AuthorizationCode(callback),
			) => callback_code(&callback, &pending.state)?,
			(_, AuthInput::Cancel) => return Err(OAuthError::Cancelled),
			_ => return Err(OAuthError::UnexpectedInput),
		};
		let fields = vec![
			("grant_type", FormValue::Public("authorization_code")),
			("client_id", FormValue::Public(&spec.client.client_id)),
			("code", FormValue::Secret(code.expose_secret())),
			("redirect_uri", FormValue::Public(&pending.redirect_uri)),
			("code_verifier", FormValue::Secret(pending.verifier.expose_secret())),
		];
		self.exchange(&spec.client, fields, None).await
	}

	/// Starts device authorization and emits its typed device-code timeline.
	pub async fn begin_device(
		&self,
		spec: &OAuthDeviceSpec,
		driver: &LoginDriver,
	) -> Result<DevicePending, OAuthError> {
		let scope = (!spec.client.scopes.is_empty()).then(|| {
			spec
				.client
				.scopes
				.iter()
				.map(Str::as_str)
				.collect::<Vec<_>>()
				.join(" ")
		});
		let mut fields = Vec::with_capacity(usize::from(scope.is_some()) + 1);
		fields.push(("client_id", FormValue::Public(&spec.client.client_id)));
		if let Some(scope) = &scope {
			fields.push(("scope", FormValue::Public(scope)));
		}
		let response = self
			.http
			.execute(form_request(&spec.device_authorization_url, &fields, &spec.client.token_params)?)
			.await?;
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, false));
		}
		let parsed: DeviceAuthorizationResponse = decode(&response.body)?;
		let device_code = parsed.device_code.ok_or(OAuthError::MalformedResponse)?;
		let user_code = parsed.user_code.ok_or(OAuthError::MalformedResponse)?;
		let verification_url = parsed
			.verification_uri
			.or(parsed.verification_url)
			.ok_or(OAuthError::MalformedResponse)?;
		parse_http_url(&verification_url)?;
		driver
			.emit(AuthEvent::ShowDeviceCode {
				code:             SecretString::from(user_code),
				verification_url: verification_url.into(),
			})
			.await?;
		if let Some(complete) = parsed.verification_uri_complete {
			parse_http_url(&complete)?;
			driver
				.emit(AuthEvent::OpenUrl { url: complete.into(), launch: None })
				.await?;
		}
		let interval =
			Duration::from_secs(parsed.interval.unwrap_or(spec.default_interval.as_secs()));
		let interval = interval.max(spec.default_interval).min(spec.max_interval);
		let expires_in = Duration::from_secs(parsed.expires_in.unwrap_or(600));
		let expires_at = self
			.clock
			.now()
			.checked_add(expires_in)
			.ok_or(OAuthError::InvalidExpiry)?;
		Ok(DevicePending {
			device_code: SecretString::from(device_code),
			interval,
			expires_at,
			polls: 0,
			max_polls: None,
		})
	}

	/// Polls a device grant with catalog bounds, server slow-down, and
	/// cancellation.
	pub async fn poll_device(
		&self,
		spec: &OAuthDeviceSpec,
		mut pending: DevicePending,
		driver: &LoginDriver,
	) -> Result<OAuthTokenSet, OAuthError> {
		loop {
			driver.check_cancelled()?;
			match driver.try_receive()? {
				None | Some(AuthInput::DeviceConfirmed) => {},
				Some(_) => return Err(OAuthError::UnexpectedInput),
			}
			let now = self.clock.now();
			if now >= pending.expires_at {
				return Err(OAuthError::PollingExhausted { polls: pending.polls });
			}
			if pending
				.max_polls
				.is_some_and(|max_polls| pending.polls >= max_polls)
			{
				return Err(OAuthError::PollingExhausted { polls: pending.polls });
			}
			driver.emit(AuthEvent::Waiting).await?;
			let remaining = pending
				.expires_at
				.duration_since(now)
				.map_err(|_| OAuthError::PollingExhausted { polls: pending.polls })?;
			let sleep = self.clock.sleep(pending.interval.min(remaining)).fuse();
			let cancelled = driver.wait_cancelled().fuse();
			futures::pin_mut!(sleep, cancelled);
			if matches!(select(sleep, cancelled).await, Either::Right(_)) {
				return Err(OAuthError::Cancelled);
			}
			driver.check_cancelled()?;
			if self.clock.now() >= pending.expires_at {
				return Err(OAuthError::PollingExhausted { polls: pending.polls });
			}
			pending.polls = pending.polls.saturating_add(1);
			let fields = vec![
				("grant_type", FormValue::Public(DEVICE_GRANT)),
				("device_code", FormValue::Secret(pending.device_code.expose_secret())),
				("client_id", FormValue::Public(&spec.client.client_id)),
			];
			let response = self
				.http
				.execute(form_request(&spec.client.token_url, &fields, &spec.client.token_params)?)
				.await?;
			if (200..300).contains(&response.status) {
				return token_response(response, None);
			}
			match provider_code(&response.body) {
				OAuthProviderCode::AuthorizationPending => {},
				OAuthProviderCode::SlowDown => {
					pending.interval = pending
						.interval
						.saturating_add(Duration::from_secs(5))
						.min(spec.max_interval);
				},
				_ => return Err(provider_error(response.status, &response.body, false)),
			}
		}
	}

	/// Starts a browser-assisted paste flow.
	pub async fn begin_paste(
		&self,
		spec: &OAuthPasteSpec,
		driver: &LoginDriver,
	) -> Result<(), OAuthError> {
		parse_http_url(&spec.authorization_url)?;
		driver
			.emit(AuthEvent::OpenUrl { url: spec.authorization_url.clone(), launch: None })
			.await?;
		driver
			.emit(AuthEvent::Prompt(AuthPrompt {
				id:      sf!("oauth-paste-code"),
				message: spec.prompt.clone(),
				input:   AuthPromptKind::AuthorizationCode,
			}))
			.await?;
		Ok(())
	}

	/// Exchanges a pasted authorization code using standard OAuth form fields.
	pub async fn complete_paste(
		&self,
		spec: &OAuthPasteSpec,
		input: AuthInput,
	) -> Result<OAuthTokenSet, OAuthError> {
		let AuthInput::AuthorizationCode(code) = input else {
			return if matches!(input, AuthInput::Cancel) {
				Err(OAuthError::Cancelled)
			} else {
				Err(OAuthError::UnexpectedInput)
			};
		};
		let fields = vec![
			("grant_type", FormValue::Public("authorization_code")),
			("client_id", FormValue::Public(&spec.client.client_id)),
			("code", FormValue::Secret(code.expose_secret())),
		];
		self.exchange(&spec.client, fields, None).await
	}

	/// Refreshes an access token while preserving refresh-token continuity.
	pub async fn refresh(
		&self,
		client: &OAuthClientSpec,
		refresh_token: SecretString,
	) -> Result<OAuthTokenSet, OAuthError> {
		let (url, parameters) = match &client.refresh {
			OAuthRefreshSpec::Unsupported => return Err(OAuthError::RefreshUnsupported),
			OAuthRefreshSpec::TokenEndpoint => (&client.token_url, client.token_params.as_slice()),
			OAuthRefreshSpec::Endpoint { url, parameters } => (url, parameters.as_slice()),
		};
		let fields = vec![
			("grant_type", FormValue::Public("refresh_token")),
			("client_id", FormValue::Public(&client.client_id)),
			("refresh_token", FormValue::Secret(refresh_token.expose_secret())),
		];
		let response = self
			.http
			.execute(form_request(url, &fields, parameters)?)
			.await?;
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, true));
		}
		token_response(response, Some(refresh_token))
	}

	async fn exchange(
		&self,
		client: &OAuthClientSpec,
		fields: Vec<(&str, FormValue<'_>)>,
		fallback_refresh: Option<SecretString>,
	) -> Result<OAuthTokenSet, OAuthError> {
		let response = self
			.http
			.execute(form_request(&client.token_url, &fields, &client.token_params)?)
			.await?;
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, fallback_refresh.is_some()));
		}
		token_response(response, fallback_refresh)
	}
}

/// Pending state for one PKCE login; formatting is always redacted.
pub struct PkcePending {
	verifier:        SecretString,
	state:           Str,
	redirect_uri:    Str,
	completion:      PkceCompletion,
	callback_server: Option<callback::CallbackServer>,
}

impl<C, K, R> OAuthEngine<'_, C, K, R>
where
	C: OAuthHttpClient + ?Sized,
	K: OAuthClock + ?Sized,
	R: OAuthEntropy,
{
	/// Persists a successful interactive OAuth result as one opaque credential
	/// bundle.
	pub fn persist_login(
		&self,
		store: &CredentialStore,
		tokens: OAuthTokenSet,
		meta: &LeaseMeta,
		origin: CredentialOrigin,
		issued_at: SystemTime,
	) -> Result<CredentialFreshness, OAuthCredentialManagerError> {
		let expires_at = tokens
			.expires_in()
			.and_then(|duration| issued_at.checked_add(duration));
		let bundle = tokens.into_stored_bundle().encode()?;
		let now_ms = unix_millis(issued_at)?;
		let expires_at_ms = expires_at.map(unix_millis).transpose()?;
		let stored = store.put_oauth_bundle(OAuthCredentialWrite {
			account_id: &meta.account,
			principal_id: &meta.principal,
			bundle: &bundle,
			expires_at_ms,
			origin,
			now_ms,
			expected_generation: None,
		})?;
		Ok(CredentialFreshness {
			generation: stored.generation,
			issued_at: Some(issued_at),
			expires_at,
			observed_at: issued_at,
		})
	}

	/// Loads a persisted OAuth access token as an opaque request lease.
	pub fn lease_persisted(
		&self,
		store: &CredentialStore,
		account: &AccountId<str>,
		now: SystemTime,
	) -> Result<CredentialLease, OAuthCredentialManagerError> {
		let stored = store.load_oauth_bundle(account)?;
		let bundle = StoredOAuthBundle::decode(&stored.bundle)?;
		let expires_at = stored
			.metadata
			.expires_at_ms
			.map(system_time_from_millis)
			.transpose()?;
		if expires_at.is_some_and(|expires_at| expires_at <= now) {
			return Err(OAuthCredentialManagerError::Expired);
		}
		let meta = LeaseMeta {
			account: stored.metadata.account_id,
			principal: stored.metadata.principal_id,
			generation: stored.metadata.generation,
			expires_at,
		};
		let account_binding = bundle.account_binding().clone();
		Ok(CredentialLease::bearer(meta, bundle.access_token).with_oauth_grant(account_binding))
	}

	/// Refreshes and fenced-persists one rejected standard OAuth generation
	/// through the shared process/cross-process coordinator.
	pub async fn refresh_persisted(
		&self,
		coordinator: &RefreshCoordinator,
		store: Arc<CredentialStore>,
		client: OAuthClientSpec,
		request: RefreshRequest,
		origin: CredentialOrigin,
	) -> Result<RefreshOutcome, OAuthCredentialManagerError> {
		let engine = self;
		self
			.refresh_persisted_with(
				coordinator,
				store,
				request,
				origin,
				move |refresh_token, _binding| {
					let client = client.clone();
					async move { engine.refresh(&client, refresh_token).await }
				},
			)
			.await
	}

	/// Refreshes and fenced-persists one rejected custom OAuth generation.
	pub(crate) async fn refresh_custom_persisted(
		&self,
		coordinator: &RefreshCoordinator,
		store: Arc<CredentialStore>,
		custom: Arc<OAuthCustomDispatcher>,
		spec: OAuthCustomSpec,
		request: RefreshRequest,
		origin: CredentialOrigin,
	) -> Result<RefreshOutcome, OAuthCredentialManagerError> {
		self
			.refresh_persisted_with(
				coordinator,
				store,
				request,
				origin,
				move |refresh_token, binding| {
					let custom = custom.clone();
					let spec = spec.clone();
					async move { custom.refresh_bound(&spec, refresh_token, binding).await }
				},
			)
			.await
	}

	/// Refreshes and fenced-persists one rejected generation through an
	/// extension `provider_refresh` callback.
	pub(crate) async fn refresh_extension_persisted(
		&self,
		coordinator: &RefreshCoordinator,
		store: Arc<CredentialStore>,
		hooks: ProviderResponseHooks,
		provider: ProviderId,
		identity: Option<Str>,
		request: RefreshRequest,
		reason: ProviderRefreshReason,
		origin: CredentialOrigin,
	) -> Result<RefreshOutcome, OAuthCredentialManagerError> {
		let account = request.account.clone();
		let principal = request.principal.clone();
		let rejected_generation = request.rejected.generation;
		let requested_at = request.requested_at;
		let expires_at_ms = request.rejected.expires_at.map(unix_millis).transpose()?;
		coordinator
			.refresh(store.clone(), request, move |refresh_lease| {
				let store = store.clone();
				async move {
					let stored = store
						.load_oauth_bundle(&account)
						.map_err(refresh_store_operation)?;
					if stored.metadata.generation != rejected_generation {
						return Err(RefreshOperationError {
							code:     sf!("generation-changed"),
							summary:  sf!("credential generation changed before refresh"),
							terminal: None,
						});
					}
					if stored.metadata.principal_id != principal {
						return Err(RefreshOperationError {
							code:     sf!("principal-changed"),
							summary:  sf!("credential principal changed before refresh"),
							terminal: None,
						});
					}
					let bundle =
						StoredOAuthBundle::decode(&stored.bundle).map_err(refresh_oauth_operation)?;
					let refresh_token = bundle.into_refresh().map_err(refresh_oauth_operation)?;
					// ADR 0078 S4: commit the dispatch boundary before the hook runs.
					store
						.commit_refresh_dispatch(&refresh_lease, rejected_generation, requested_at)
						.map_err(refresh_store_operation)?;
					let refreshed = hooks
						.provider_refresh(ProviderRefreshHookRequest {
							provider,
							identity,
							refresh_token: refresh_token.clone(),
							expires_at_ms,
							props: serde_json::Map::new(),
							reason,
						})
						.await
						.map_err(provider_refresh_operation)?;
					if !matches!(refreshed.kind.as_str(), "oauth" | "bearer") {
						return Err(RefreshOperationError {
							code:     sf!("provider-refresh-kind"),
							summary:  sf!("extension refresh returned an incompatible credential kind"),
							terminal: None,
						});
					}
					let refresh_token = refreshed.refresh_token.unwrap_or(refresh_token);
					let expires_at = refreshed
						.expires_at_ms
						.map(system_time_from_millis)
						.transpose()
						.map_err(refresh_manager_operation)?;
					let expires_in =
						expires_at.and_then(|expires_at| expires_at.duration_since(requested_at).ok());
					let bundle = StoredOAuthBundle {
						access_token: refreshed.secret,
						refresh_token: Some(refresh_token),
						token_type: sf!("Bearer"),
						expires_in,
						account_binding: AccountBinding::Unbound,
					}
					.encode()
					.map_err(refresh_oauth_operation)?;
					let write = OAuthCredentialWrite {
						account_id: &account,
						principal_id: &principal,
						bundle: &bundle,
						expires_at_ms: refreshed.expires_at_ms,
						origin,
						now_ms: unix_millis(requested_at).map_err(refresh_manager_operation)?,
						expected_generation: Some(rejected_generation),
					};
					let metadata = store
						.put_oauth_bundle_under_refresh_lease(write, &refresh_lease, requested_at)
						.map_err(refresh_store_operation)?;
					Ok(RefreshedCredential {
						account:   metadata.account_id,
						principal: metadata.principal_id,
						freshness: CredentialFreshness {
							generation: metadata.generation,
							issued_at: Some(requested_at),
							expires_at,
							observed_at: requested_at,
						},
					})
				}
			})
			.await
			.map_err(|error| OAuthCredentialManagerError::Refresh(Box::new(error)))
	}

	async fn refresh_persisted_with<F, Fut>(
		&self,
		coordinator: &RefreshCoordinator,
		store: Arc<CredentialStore>,
		request: RefreshRequest,
		origin: CredentialOrigin,
		mut refresh: F,
	) -> Result<RefreshOutcome, OAuthCredentialManagerError>
	where
		F: FnMut(SecretString, AccountBinding) -> Fut + Send,
		Fut: Future<Output = Result<OAuthTokenSet, OAuthError>> + Send,
	{
		let account = request.account.clone();
		let principal = request.principal.clone();
		let rejected_generation = request.rejected.generation;
		let requested_at = request.requested_at;
		coordinator
			.refresh(store.clone(), request, move |refresh_lease| {
				let store = store.clone();
				async move {
					let stored = store
						.load_oauth_bundle(&account)
						.map_err(refresh_store_operation)?;
					if stored.metadata.generation != rejected_generation {
						return Err(RefreshOperationError {
							code:     sf!("generation-changed"),
							summary:  sf!("credential generation changed before refresh"),
							terminal: None,
						});
					}
					if stored.metadata.principal_id != principal {
						return Err(RefreshOperationError {
							code:     sf!("principal-changed"),
							summary:  sf!("credential principal changed before refresh"),
							terminal: None,
						});
					}
					let bundle =
						StoredOAuthBundle::decode(&stored.bundle).map_err(refresh_oauth_operation)?;
					let account_binding = bundle.account_binding().clone();
					let refresh_token = bundle.into_refresh().map_err(refresh_oauth_operation)?;
					let tokens = dispatch_refresh(
						&store,
						&refresh_lease,
						rejected_generation,
						requested_at,
						|| refresh(refresh_token.clone(), account_binding.clone()),
					)
					.await?;
					let expires_at = tokens
						.expires_in()
						.and_then(|duration| requested_at.checked_add(duration));
					let bundle = tokens
						.into_stored_bundle()
						.encode()
						.map_err(refresh_oauth_operation)?;
					let write = OAuthCredentialWrite {
						account_id: &account,
						principal_id: &principal,
						bundle: &bundle,
						expires_at_ms: expires_at
							.map(unix_millis)
							.transpose()
							.map_err(refresh_manager_operation)?,
						origin,
						now_ms: unix_millis(requested_at).map_err(refresh_manager_operation)?,
						expected_generation: Some(rejected_generation),
					};
					let metadata = store
						.put_oauth_bundle_under_refresh_lease(write, &refresh_lease, requested_at)
						.map_err(refresh_store_operation)?;
					Ok(RefreshedCredential {
						account:   metadata.account_id,
						principal: metadata.principal_id,
						freshness: CredentialFreshness {
							generation: metadata.generation,
							issued_at: Some(requested_at),
							expires_at,
							observed_at: requested_at,
						},
					})
				}
			})
			.await
			.map_err(|error| OAuthCredentialManagerError::Refresh(Box::new(error)))
	}
}

impl fmt::Debug for PkcePending {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("PkcePending")
			.field("verifier", &"[REDACTED]")
			.field("state", &"[REDACTED]")
			.field("redirect_uri", &self.redirect_uri)
			.field("completion", &self.completion)
			.finish()
	}
}

/// Pending state for bounded device-code polling; formatting is redacted.
pub struct DevicePending {
	device_code: SecretString,
	interval:    Duration,
	expires_at:  SystemTime,
	polls:       u16,
	/// Token-poll cap set by a custom flow; `None` leaves only the expiry.
	max_polls:   Option<u16>,
}

impl DevicePending {
	/// Stops polling after `max_polls` token polls, and at `latest` when that
	/// comes before the provider-issued expiry.
	pub(crate) fn bounded(mut self, max_polls: u16, latest: SystemTime) -> Self {
		self.max_polls = Some(max_polls);
		self.expires_at = self.expires_at.min(latest);
		self
	}
}

impl fmt::Debug for DevicePending {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("DevicePending")
			.field("device_code", &"[REDACTED]")
			.field("interval", &self.interval)
			.field("expires_at", &self.expires_at)
			.field("polls", &self.polls)
			.field("max_polls", &self.max_polls)
			.finish()
	}
}

/// Secret-bearing OAuth result with no plaintext accessor or serialization.
pub struct OAuthTokenSet {
	access_token:      SecretString,
	refresh_token:     Option<SecretString>,
	token_type:        Str,
	expires_in:        Option<Duration>,
	identity_response: SecretString,
	project:           Option<ProjectId>,
	account_binding:   AccountBinding,
}

impl OAuthTokenSet {
	/// Returns whether the response contains a renewable grant.
	pub const fn is_refreshable(&self) -> bool {
		self.refresh_token.is_some()
	}

	/// Returns the non-secret token type evidence.
	pub fn token_type(&self) -> &str {
		&self.token_type
	}

	/// Returns the relative lifetime reported by the token endpoint.
	pub const fn expires_in(&self) -> Option<Duration> {
		self.expires_in
	}

	/// Borrows non-secret project routing discovered during login.
	pub(crate) fn project(&self) -> Option<&ProjectId<str>> {
		self.project.as_deref()
	}

	/// Attaches non-secret project routing discovered by a custom login flow.
	pub(crate) fn set_project(&mut self, project: ProjectId) {
		self.project = Some(project);
	}

	/// Returns where this grant was issued.
	pub(crate) fn account_binding(&self) -> &AccountBinding {
		&self.account_binding
	}

	/// Binds this grant to the validated Snowflake account origin (ADR 0059 S5).
	pub(crate) fn set_account_binding(&mut self, origin: Str) {
		self.account_binding = AccountBinding::Origin(origin);
	}

	/// Returns the normalized workspace residency carried by a Codex access
	/// token.
	///
	/// The data-residency claim is authoritative. Compute residency is used
	/// only when data residency is absent or invalid.
	pub fn codex_residency(&self) -> Option<Str> {
		codex_residency(self.access_token.expose_secret())
	}

	/// Resolves the authenticated principal using only the catalog-selected
	/// rule.
	pub async fn resolve_principal<C: OAuthHttpClient>(
		&self,
		resolution: &PrincipalResolution,
		http: &C,
	) -> Result<PrincipalId, OAuthError> {
		let value = match resolution {
			PrincipalResolution::StaticLabel { label } => label.clone(),
			PrincipalResolution::BoundAccount => match &self.account_binding {
				AccountBinding::Origin(origin) => url::Url::parse(origin.as_str())
					.ok()
					.and_then(|url| url.host_str().map(|host| Str::from(host.to_owned())))
					.ok_or(OAuthError::PrincipalUnresolved)?,
				AccountBinding::Unbound => return Err(OAuthError::AccountBindingMissing),
			},
			PrincipalResolution::TokenResponseField { pointer } => {
				json_string_at(self.identity_response.expose_secret(), pointer)?
			},
			PrincipalResolution::IdTokenClaim { claim } => {
				let id_token = json_string_at(self.identity_response.expose_secret(), "/id_token")?;
				jwt_claim(&id_token, slice::from_ref(claim))?
			},
			PrincipalResolution::AccessTokenClaims { claims } => {
				jwt_claim(self.access_token.expose_secret(), claims)?
			},
			PrincipalResolution::UserinfoEndpoint { url, field } => {
				let mut headers = HeaderMap::new();
				let mut authorization = Zeroizing::new(String::with_capacity(
					self.token_type.len() + self.access_token.expose_secret().len() + 1,
				));
				authorization.push_str(&self.token_type);
				authorization.push(' ');
				authorization.push_str(self.access_token.expose_secret());
				let mut header = HeaderValue::from_str(&authorization)
					.map_err(|_| OAuthError::PrincipalUnresolved)?;
				header.set_sensitive(true);
				headers.insert(AUTHORIZATION, header);
				let response = http
					.execute(OAuthHttpRequest::new(Method::GET, url, headers, None)?)
					.await?;
				if !(200..300).contains(&response.status) {
					return Err(OAuthError::PrincipalUnresolved);
				}
				json_object_string(response.body.expose_secret(), field)?
			},
		};
		if value.is_empty() {
			return Err(OAuthError::PrincipalUnresolved);
		}
		Ok(PrincipalId::from(value))
	}

	/// Converts a non-renewable access token into an ephemeral opaque lease.
	///
	/// Interactive logins normally persist through
	/// [`OAuthEngine::persist_login`].
	pub fn into_ephemeral_lease(
		self,
		mut meta: LeaseMeta,
		issued_at: SystemTime,
	) -> Result<CredentialLease, OAuthError> {
		if self.refresh_token.is_some() {
			return Err(OAuthError::RenewableCredentialRequiresPersistence);
		}
		if meta.expires_at.is_none() {
			meta.expires_at = self
				.expires_in
				.and_then(|duration| issued_at.checked_add(duration));
		}
		let grant = self.account_binding.clone();
		Ok(CredentialLease::bearer(meta, self.access_token).with_oauth_grant(grant))
	}

	/// Moves an OAuth result into the opaque persistence bundle.
	pub(crate) fn into_stored_bundle(self) -> StoredOAuthBundle {
		StoredOAuthBundle {
			access_token:    self.access_token,
			refresh_token:   self.refresh_token,
			token_type:      self.token_type,
			expires_in:      self.expires_in,
			account_binding: self.account_binding,
		}
	}
}

/// Where a stored OAuth grant was issued (ADR 0059 S5). `Unbound` is every
/// bundle written before account binding, including every non-Snowflake
/// provider; `Origin` names the Snowflake account origin the grant belongs to.
#[derive(Clone, Eq, PartialEq)]
pub(crate) enum AccountBinding {
	/// No recorded account.
	Unbound,
	/// The validated `https://<account>.snowflakecomputing.com` origin.
	Origin(Str),
}

/// The origin is an account host, not a credential, but it is never printed:
/// a log line should say that a grant is bound, not to which tenant.
impl std::fmt::Debug for AccountBinding {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Unbound => formatter.write_str("AccountBinding::Unbound"),
			Self::Origin(_) => formatter.write_str("AccountBinding::Origin([ACCOUNT])"),
		}
	}
}

/// Move-only OAuth material owned inside the auth boundary.
pub(crate) struct StoredOAuthBundle {
	access_token:    SecretString,
	refresh_token:   Option<SecretString>,
	token_type:      Str,
	expires_in:      Option<Duration>,
	account_binding: AccountBinding,
}

impl StoredOAuthBundle {
	/// Encodes the bundle into an opaque zeroizing store payload.
	pub(crate) fn encode(&self) -> Result<SecretBox<Vec<u8>>, OAuthError> {
		let access = self.access_token.expose_secret().as_bytes();
		let refresh = self
			.refresh_token
			.as_ref()
			.map_or(&[][..], |token| token.expose_secret().as_bytes());
		let token_type = self.token_type.as_bytes();
		let mut encoded =
			Zeroizing::new(Vec::with_capacity(24 + access.len() + refresh.len() + token_type.len()));
		encoded.extend_from_slice(if matches!(self.account_binding, AccountBinding::Origin(_)) {
			b"ORCB2"
		} else {
			b"ORCB1"
		});
		encode_field(&mut encoded, access)?;
		encode_field(&mut encoded, refresh)?;
		encode_field(&mut encoded, token_type)?;
		encoded.extend_from_slice(
			&self
				.expires_in
				.map_or(u64::MAX, |value| value.as_secs())
				.to_be_bytes(),
		);
		if let AccountBinding::Origin(origin) = &self.account_binding {
			encode_field(&mut encoded, origin.as_bytes())?;
		}
		Ok(SecretBox::new(Box::new(mem::take(&mut *encoded))))
	}

	/// Decodes an authenticated store payload without exposing token text.
	pub(crate) fn decode(encoded: &SecretBox<Vec<u8>>) -> Result<Self, OAuthError> {
		let mut input = encoded.expose_secret().as_slice();
		let bound = input.starts_with(b"ORCB2");
		if !bound && !input.starts_with(b"ORCB1") {
			return Err(OAuthError::MalformedRenewableCredential);
		}
		input = &input[5..];
		let access = Zeroizing::new(decode_field(&mut input)?);
		let refresh = Zeroizing::new(decode_field(&mut input)?);
		let token_type = Zeroizing::new(decode_field(&mut input)?);
		if input.len() < 8 || (!bound && input.len() != 8) {
			return Err(OAuthError::MalformedRenewableCredential);
		}
		let (expiry, rest) = input.split_at(8);
		let expires = u64::from_be_bytes(
			expiry
				.try_into()
				.map_err(|_| OAuthError::MalformedRenewableCredential)?,
		);
		let account_binding = if bound {
			let mut rest = rest;
			let origin = decode_field(&mut rest)?;
			if !rest.is_empty() {
				return Err(OAuthError::MalformedRenewableCredential);
			}
			let origin =
				String::from_utf8(origin).map_err(|_| OAuthError::MalformedRenewableCredential)?;
			AccountBinding::Origin(Str::from(origin))
		} else {
			AccountBinding::Unbound
		};
		let access = String::from_utf8(access.to_vec())
			.map_err(|_| OAuthError::MalformedRenewableCredential)?;
		let refresh = String::from_utf8(refresh.to_vec())
			.map_err(|_| OAuthError::MalformedRenewableCredential)?;
		let token_type = String::from_utf8(token_type.to_vec())
			.map_err(|_| OAuthError::MalformedRenewableCredential)?;
		if access.is_empty() || token_type.is_empty() {
			return Err(OAuthError::MalformedRenewableCredential);
		}
		Ok(Self {
			access_token: SecretString::from(access),
			refresh_token: (!refresh.is_empty()).then(|| SecretString::from(refresh)),
			token_type: token_type.into(),
			expires_in: (expires != u64::MAX).then(|| Duration::from_secs(expires)),
			account_binding,
		})
	}

	pub(crate) fn account_binding(&self) -> &AccountBinding {
		&self.account_binding
	}

	pub(crate) fn into_refresh(self) -> Result<SecretString, OAuthError> {
		self.refresh_token.ok_or(OAuthError::RefreshUnsupported)
	}
}
pub(crate) fn encode_imported_bundle(
	access_token: SecretString,
	refresh_token: SecretString,
	expires_in: Duration,
) -> Result<SecretBox<Vec<u8>>, OAuthError> {
	if access_token.expose_secret().is_empty() || refresh_token.expose_secret().is_empty() {
		return Err(OAuthError::MalformedRenewableCredential);
	}
	StoredOAuthBundle {
		access_token,
		refresh_token: Some(refresh_token),
		token_type: sf!("Bearer"),
		expires_in: Some(expires_in),
		account_binding: AccountBinding::Unbound,
	}
	.encode()
}

impl fmt::Debug for StoredOAuthBundle {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("StoredOAuthBundle([REDACTED])")
	}
}

fn encode_field(output: &mut Vec<u8>, value: &[u8]) -> Result<(), OAuthError> {
	let length = u32::try_from(value.len()).map_err(|_| OAuthError::MalformedRenewableCredential)?;
	output.extend_from_slice(&length.to_be_bytes());
	output.extend_from_slice(value);
	Ok(())
}

fn decode_field(input: &mut &[u8]) -> Result<Vec<u8>, OAuthError> {
	let length_bytes: [u8; 4] = input
		.get(..4)
		.ok_or(OAuthError::MalformedRenewableCredential)?
		.try_into()
		.map_err(|_| OAuthError::MalformedRenewableCredential)?;
	let length = usize::try_from(u32::from_be_bytes(length_bytes))
		.map_err(|_| OAuthError::MalformedRenewableCredential)?;
	let value = input
		.get(4..4 + length)
		.ok_or(OAuthError::MalformedRenewableCredential)?;
	*input = &input[4 + length..];
	Ok(value.to_vec())
}

impl fmt::Debug for OAuthTokenSet {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("OAuthTokenSet([REDACTED])")
	}
}

#[allow(
	missing_docs,
	reason = "strum generates the public string-conversion method in this private module"
)]
mod oauth_provider_code {
	use strum::IntoStaticStr;

	/// Closed, sanitized OAuth provider error vocabulary.
	#[derive(Clone, Copy, Debug, Eq, IntoStaticStr, PartialEq)]
	#[strum(serialize_all = "snake_case", const_into_str)]
	pub enum OAuthProviderCode {
		/// Device authorization remains pending.
		AuthorizationPending,
		/// Device polling must slow down.
		SlowDown,
		/// Authorization was declined by the resource owner.
		AccessDenied,
		/// Device or authorization grant expired.
		ExpiredToken,
		/// Refresh or authorization grant is invalid/revoked.
		InvalidGrant,
		/// Public client declaration is invalid.
		InvalidClient,
		/// Request shape is invalid.
		InvalidRequest,
		/// Requested scope is invalid.
		InvalidScope,
		/// Provider failed transiently.
		ServerError,
		/// Provider is temporarily unavailable.
		TemporarilyUnavailable,
		/// Provider returned an unknown code; raw text is deliberately discarded.
		Unknown,
	}
}

use std::{mem, slice};

#[doc(inline)]
pub use oauth_provider_code::OAuthProviderCode;
use url::form_urlencoded;

use super::{lease::CredentialError, store::StoredOAuthCredential};

impl OAuthProviderCode {
	/// Stable machine-readable string representation of this error code.
	pub const fn as_str(&self) -> &'static str {
		(*self).into_str()
	}
}

/// OAuth engine failure with typed, secret-free evidence.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OAuthError {
	/// Catalog endpoint is not a valid absolute HTTP(S) URL.
	#[error("OAuth endpoint URL is invalid")]
	InvalidUrl,
	/// Authorization callback state does not match the pending flow.
	#[error("OAuth authorization state did not match")]
	StateMismatch,
	/// Authorization callback omits a code or has an invalid shape.
	#[error("OAuth authorization callback is malformed")]
	MalformedCallback,
	/// The authorization server returned a trusted denial callback.
	#[error("OAuth authorization was denied")]
	AuthorizationDenied,
	/// A bound callback listener stopped before delivering a result.
	#[error("OAuth callback listener became unavailable")]
	CallbackUnavailable,
	/// Token or device response has an invalid typed shape.
	#[error("OAuth response is malformed")]
	MalformedResponse,
	/// Cloud Code Assist rejected a project discovery or provisioning request.
	#[error("OAuth project provisioning was rejected with HTTP status {status}")]
	ProvisioningRejected {
		/// Exact HTTP status returned by the control plane.
		status: u16,
	},
	/// The authenticated account is explicitly ineligible for the free tier.
	#[error("OAuth account is ineligible for Cloud Code Assist free-tier provisioning")]
	ProvisioningIneligible,
	/// A Cloud Code Assist onboarding operation completed with an error.
	#[error("OAuth project provisioning operation failed with code {code:?}")]
	ProvisioningFailed {
		/// Structured operation error code, when supplied.
		code: Option<i64>,
	},
	/// The single onboarding deadline elapsed.
	#[error("OAuth project provisioning timed out")]
	ProvisioningTimeout,
	/// The account needs an explicit Google Cloud project that neither the
	/// control plane nor the environment supplied.
	#[error("OAuth account requires a Google Cloud project; set OMP_GOOGLE_CLOUD_PROJECT")]
	ProjectRequired,
	/// HTTP transport failed without retaining source text.
	#[error(transparent)]
	Transport(#[from] OAuthTransportError),

	/// Provider returned sanitized protocol evidence.
	#[error("OAuth provider rejected the request")]
	Provider {
		/// HTTP status supplied by the provider.
		status:    u16,
		/// Sanitized provider protocol code.
		code:      OAuthProviderCode,
		/// Whether the provider identified the rejection as retryable.
		retryable: bool,
	},
	/// Refresh grant rejection must reach credential-source rejection policy.
	/// `terminal` is the typed provider answer that disables the account, if
	/// any.
	#[error("OAuth refresh grant was rejected")]
	RefreshRejected {
		/// Sanitized rejection evidence.
		rejection: AuthRejection,
		/// Terminal provider answer (ADR 0078 Decision 3), if the provider gave
		/// one.
		terminal:  Option<TerminalRefreshCode>,
	},
	/// Catalog explicitly declares that this flow cannot refresh.
	#[error("OAuth flow does not support refresh")]
	RefreshUnsupported,
	/// Caller supplied input for a different login step.
	#[error("OAuth login received unexpected input")]
	UnexpectedInput,
	/// Login was cancelled.
	#[error("OAuth login was cancelled")]
	Cancelled,
	/// The OAuth provider account is not configured; no request is sent (ADR
	/// 0059 D2).
	#[error("OAuth provider account is not configured")]
	AccountNotConfigured,
	/// The stored Snowflake credential records no account; nothing was sent.
	/// Sign in again (ADR 0059 S5).
	#[error("OAuth credential is not bound to an account; sign in again")]
	AccountBindingMissing,
	/// The credential was issued for another account than OMP_SNOWFLAKE_ACCOUNT
	/// names; nothing was sent.
	#[error(
		"OAuth credential belongs to a different account than OMP_SNOWFLAKE_ACCOUNT; sign in again"
	)]
	AccountBindingMismatch,
	/// Device polling reached its expiry or poll-count bound.
	#[error("OAuth device code expired")]
	PollingExhausted {
		/// Number of token endpoint polls performed.
		polls: u16,
	},
	/// Cryptographic random generation failed.
	#[error("OAuth cryptographic entropy is unavailable")]
	Entropy,
	/// A token expiry cannot be represented.
	#[error("OAuth token expiry is invalid")]
	InvalidExpiry,
	/// Renewable token was routed to the ephemeral lease path.
	#[error("renewable OAuth credential requires encrypted persistence")]
	RenewableCredentialRequiresPersistence,
	/// Stored OAuth bundle had an invalid internal shape.
	#[error("stored OAuth credential is malformed")]
	MalformedRenewableCredential,
	/// Catalog-selected identity evidence was absent or invalid.
	#[error("OAuth principal identity could not be resolved")]
	PrincipalUnresolved,
	/// Login event/input channel failed.
	#[error(transparent)]
	Login(LoginChannelError),
}

impl From<omp_oauth::OAuthRequestError> for OAuthError {
	fn from(_: omp_oauth::OAuthRequestError) -> Self {
		Self::InvalidUrl
	}
}

impl From<LoginChannelError> for OAuthError {
	fn from(error: LoginChannelError) -> Self {
		match error {
			LoginChannelError::Cancelled => Self::Cancelled,
			error => Self::Login(error),
		}
	}
}
/// Converts a stored opaque OAuth bundle into a lease without exposing its
/// encoding or token material to the store-backed credential source.
pub(crate) fn lease_stored_bundle(
	stored: StoredOAuthCredential,
	valid_after: SystemTime,
) -> Result<CredentialLease, CredentialError> {
	let bundle =
		StoredOAuthBundle::decode(&stored.bundle).map_err(|_| CredentialError::SourceFailure)?;
	let expires_at = stored
		.metadata
		.expires_at_ms
		.map(system_time_from_millis)
		.transpose()
		.map_err(|_| CredentialError::SourceFailure)?;
	if expires_at.is_some_and(|expires_at| expires_at <= valid_after) {
		return Err(CredentialError::Expired);
	}
	let meta = LeaseMeta {
		account: stored.metadata.account_id,
		principal: stored.metadata.principal_id,
		generation: stored.metadata.generation,
		expires_at,
	};
	let grant = bundle.account_binding().clone();
	Ok(CredentialLease::bearer(meta, bundle.access_token).with_oauth_grant(grant))
}

/// Writes one renewable test grant straight into the store, so route tests can
/// lease it through the production source.
#[cfg(test)]
pub(crate) fn persist_test_grant(
	store: &CredentialStore,
	account: &AccountId<str>,
	principal: &PrincipalId<str>,
	access_token: &str,
	binding: AccountBinding,
) {
	let bundle = StoredOAuthBundle {
		access_token:    SecretString::from(access_token.to_owned()),
		refresh_token:   Some(SecretString::from("refresh-marker".to_owned())),
		token_type:      "Bearer".into(),
		expires_in:      None,
		account_binding: binding,
	}
	.encode()
	.expect("encode test bundle");
	store
		.put_oauth_bundle(OAuthCredentialWrite {
			account_id:          account,
			principal_id:        principal,
			bundle:              &bundle,
			expires_at_ms:       None,
			origin:              CredentialOrigin::Persistent,
			now_ms:              1,
			expected_generation: None,
		})
		.expect("store test grant");
}

/// Whether a stored OAuth grant predates account binding (ADR 0059 S5). Such a
/// grant is refused on every use, so sign-in retires the account holding it.
pub(crate) fn stored_grant_is_unbound(store: &CredentialStore, account: &AccountId<str>) -> bool {
	store
		.load_oauth_bundle(account)
		.ok()
		.and_then(|stored| StoredOAuthBundle::decode(&stored.bundle).ok())
		.is_some_and(|bundle| bundle.account_binding() == &AccountBinding::Unbound)
}

/// OAuth persistence/refresh failure with secret-free evidence.
#[derive(Debug, thiserror::Error)]
pub enum OAuthCredentialManagerError {
	/// OAuth protocol or bundle processing failed.
	#[error(transparent)]
	OAuth(Box<OAuthError>),
	/// Encrypted credential store failed.
	#[error(transparent)]
	Store(Box<StoreError>),
	/// Shared refresh coordination failed.
	#[error(transparent)]
	Refresh(Box<RefreshError>),
	/// Persisted access token is expired and requires coordinated refresh.
	#[error("persisted OAuth access token is expired")]
	Expired,
	/// Wall-clock timestamp cannot be represented as Unix milliseconds.
	#[error("OAuth credential timestamp is invalid")]
	InvalidTime,
}

impl From<OAuthError> for OAuthCredentialManagerError {
	fn from(error: OAuthError) -> Self {
		Self::OAuth(Box::new(error))
	}
}

impl From<StoreError> for OAuthCredentialManagerError {
	fn from(error: StoreError) -> Self {
		Self::Store(Box::new(error))
	}
}

fn unix_millis(time: SystemTime) -> Result<u64, OAuthCredentialManagerError> {
	let millis = time
		.duration_since(SystemTime::UNIX_EPOCH)
		.map_err(|_| OAuthCredentialManagerError::InvalidTime)?
		.as_millis();
	u64::try_from(millis).map_err(|_| OAuthCredentialManagerError::InvalidTime)
}

fn system_time_from_millis(millis: u64) -> Result<SystemTime, OAuthCredentialManagerError> {
	SystemTime::UNIX_EPOCH
		.checked_add(Duration::from_millis(millis))
		.ok_or(OAuthCredentialManagerError::InvalidTime)
}

fn refresh_store_operation(_: StoreError) -> RefreshOperationError {
	RefreshOperationError {
		code:     sf!("credential-store"),
		summary:  sf!("encrypted credential persistence failed"),
		terminal: None,
	}
}

fn refresh_oauth_operation(error: OAuthError) -> RefreshOperationError {
	let terminal = match &error {
		OAuthError::RefreshRejected { terminal, .. } => *terminal,
		_ => None,
	};
	let code = match error {
		OAuthError::RefreshRejected { .. } => "refresh-rejected",
		OAuthError::Cancelled => "cancelled",
		OAuthError::Transport(_) => "transport",
		_ => "oauth-protocol",
	};
	RefreshOperationError {
		code: Str::new(code),
		summary: sf!("OAuth credential refresh failed"),
		terminal,
	}
}

/// Redispatch attempts for one refresh when each earlier one is proven unsent
/// (ADR 0078 S4).
const REFRESH_DISPATCH_ATTEMPTS: usize = 3;
/// Waits before the second and third dispatch (ADR 0078 S4).
const REFRESH_DISPATCH_BACKOFF: [Duration; REFRESH_DISPATCH_ATTEMPTS - 1] =
	[Duration::from_millis(250), Duration::from_secs(1)];

/// One refresh dispatch under the S4 boundary (ADR 0078 S4). Commits the
/// `dispatching` marker before each exchange. When the exchange's ledger proves
/// that no request byte left, returns the marker to `reserved` and dispatches
/// again after a bounded wait, up to [`REFRESH_DISPATCH_ATTEMPTS`]. Any other
/// failure keeps the marker and returns the operation error.
async fn dispatch_refresh<F, Fut>(
	store: &CredentialStore,
	refresh_lease: &PersistentRefreshLease,
	rejected_generation: u64,
	requested_at: SystemTime,
	mut exchange: F,
) -> Result<OAuthTokenSet, RefreshOperationError>
where
	F: FnMut() -> Fut,
	Fut: Future<Output = Result<OAuthTokenSet, OAuthError>>,
{
	for attempt in 1..=REFRESH_DISPATCH_ATTEMPTS {
		store
			.commit_refresh_dispatch(refresh_lease, rejected_generation, requested_at)
			.map_err(refresh_store_operation)?;
		let ledger = omp_oauth::DispatchLedger::new();
		match ledger.scope(exchange()).await {
			Ok(tokens) => return Ok(tokens),
			Err(error) => {
				if !ledger.proven_unsent() {
					return Err(refresh_oauth_operation(error));
				}
				store
					.return_refresh_dispatch_to_reserved(refresh_lease, rejected_generation)
					.map_err(refresh_store_operation)?;
				if attempt == REFRESH_DISPATCH_ATTEMPTS {
					return Err(refresh_oauth_operation(error));
				}
				time::sleep(REFRESH_DISPATCH_BACKOFF[attempt - 1]).await;
			},
		}
	}
	unreachable!("the final dispatch attempt returns")
}

/// Maps an extension refresh callback failure; only a terminal answer the
/// callback reported carries a code (ADR 0078 Decision 3).
fn provider_refresh_operation(error: ProviderHookError) -> RefreshOperationError {
	let terminal = match error {
		ProviderHookError::TerminalRefresh(code) => Some(code),
		_ => None,
	};
	RefreshOperationError {
		code: sf!("provider-refresh-hook"),
		summary: sf!("extension credential refresh failed"),
		terminal,
	}
}

fn refresh_manager_operation(_: OAuthCredentialManagerError) -> RefreshOperationError {
	RefreshOperationError {
		code:     sf!("credential-time"),
		summary:  sf!("OAuth credential timestamp is invalid"),
		terminal: None,
	}
}

#[derive(Deserialize)]
struct DeviceAuthorizationResponse {
	device_code:               Option<String>,
	user_code:                 Option<String>,
	verification_uri:          Option<String>,
	verification_url:          Option<String>,
	verification_uri_complete: Option<String>,
	expires_in:                Option<u64>,
	interval:                  Option<u64>,
}

#[derive(Deserialize)]
struct TokenResponse {
	access_token:  Option<String>,
	refresh_token: Option<String>,
	token_type:    Option<String>,
	expires_in:    Option<u64>,
	error:         Option<String>,
}

fn token_response(
	response: OAuthHttpResponse,
	fallback_refresh: Option<SecretString>,
) -> Result<OAuthTokenSet, OAuthError> {
	let parsed: TokenResponse = decode(&response.body)?;
	if parsed.error.is_some() {
		return Err(provider_error(response.status, &response.body, fallback_refresh.is_some()));
	}
	let access_token = parsed
		.access_token
		.filter(|value| !value.is_empty())
		.ok_or(OAuthError::MalformedResponse)?;
	Ok(OAuthTokenSet {
		access_token:      SecretString::from(access_token),
		refresh_token:     parsed
			.refresh_token
			.map(SecretString::from)
			.or(fallback_refresh),
		token_type:        parsed
			.token_type
			.unwrap_or_else(|| "Bearer".to_owned())
			.into(),
		expires_in:        parsed.expires_in.map(Duration::from_secs),
		identity_response: response.body,
		project:           None,
		account_binding:   crate::auth::AccountBinding::Unbound,
	})
}

fn json_string_at(document: &str, pointer: &str) -> Result<Str, OAuthError> {
	if !pointer.starts_with('/') {
		return Err(OAuthError::PrincipalUnresolved);
	}
	let value: serde_json::Value =
		serde_json::from_str(document).map_err(|_| OAuthError::PrincipalUnresolved)?;
	value
		.pointer(pointer)
		.and_then(serde_json::Value::as_str)
		.filter(|value| !value.is_empty())
		.map(Str::new)
		.ok_or(OAuthError::PrincipalUnresolved)
}

fn json_object_string(document: &str, field: &str) -> Result<Str, OAuthError> {
	if field.is_empty() {
		return Err(OAuthError::PrincipalUnresolved);
	}
	let value: serde_json::Value =
		serde_json::from_str(document).map_err(|_| OAuthError::PrincipalUnresolved)?;
	value
		.as_object()
		.and_then(|object| object.get(field))
		.and_then(serde_json::Value::as_str)
		.filter(|value| !value.is_empty())
		.map(Str::new)
		.ok_or(OAuthError::PrincipalUnresolved)
}

/// Reads the first catalog-selected stable principal claim from a JWT.
/// Importers use the same evidence ordering as native OAuth login, without
/// network access.
pub fn jwt_claim(token: &str, claims: &[Str]) -> Result<Str, OAuthError> {
	let payload = token
		.split('.')
		.nth(1)
		.ok_or(OAuthError::PrincipalUnresolved)?;
	let decoded = Zeroizing::new(
		base64_url::decode_raw(payload.as_bytes())
			.into_vec()
			.map_err(|_| OAuthError::PrincipalUnresolved)?,
	);
	let document = str::from_utf8(&decoded).map_err(|_| OAuthError::PrincipalUnresolved)?;
	for claim in claims {
		let value = if claim.starts_with('/') {
			json_string_at(document, claim)
		} else {
			json_object_string(document, claim)
		};
		if let Ok(value) = value {
			return Ok(value);
		}
	}
	Err(OAuthError::PrincipalUnresolved)
}
pub(super) fn codex_residency(token: &str) -> Option<Str> {
	let mut segments = token.split('.');
	segments.next()?;
	let payload = segments.next()?;
	segments.next()?;
	if segments.next().is_some() {
		return None;
	}
	let decoded = Zeroizing::new(base64_url::decode_raw(payload.as_bytes()).into_vec().ok()?);
	let document: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
	let auth = document.get(CODEX_AUTH_CLAIM)?.as_object()?;
	[CODEX_DATA_RESIDENCY_CLAIM, CODEX_COMPUTE_RESIDENCY_CLAIM]
		.into_iter()
		.filter_map(|claim| auth.get(claim)?.as_str())
		.map(str::trim)
		.find(|residency| !residency.is_empty())
		.map(Str::new)
}

fn provider_error(status: u16, body: &SecretString, refresh: bool) -> OAuthError {
	let code = provider_code(body);
	let retryable = matches!(status, 408 | 425 | 429 | 500..=599)
		|| matches!(code, OAuthProviderCode::ServerError | OAuthProviderCode::TemporarilyUnavailable);
	if refresh
		&& matches!(
			code,
			OAuthProviderCode::InvalidGrant
				| OAuthProviderCode::InvalidClient
				| OAuthProviderCode::AccessDenied
		) {
		return OAuthError::RefreshRejected {
			rejection: AuthRejection {
				kind:        AuthRejectionKind::RefreshRejected,
				status:      Some(status),
				code:        Some(sf!(code.as_str())),
				refreshable: false,
			},
			terminal:  match code {
				OAuthProviderCode::InvalidGrant => Some(TerminalRefreshCode::InvalidGrant),
				_ => None,
			},
		};
	}
	OAuthError::Provider { status, code, retryable }
}

fn provider_code(body: &SecretString) -> OAuthProviderCode {
	let Ok(parsed) = serde_json::from_str::<TokenResponse>(body.expose_secret()) else {
		return OAuthProviderCode::Unknown;
	};
	match parsed.error.as_deref() {
		Some("authorization_pending") => OAuthProviderCode::AuthorizationPending,
		Some("slow_down") => OAuthProviderCode::SlowDown,
		Some("access_denied" | "authorization_declined") => OAuthProviderCode::AccessDenied,
		Some("expired_token") => OAuthProviderCode::ExpiredToken,
		Some("invalid_grant" | "bad_verification_code") => OAuthProviderCode::InvalidGrant,
		Some("invalid_client") => OAuthProviderCode::InvalidClient,
		Some("invalid_request") => OAuthProviderCode::InvalidRequest,
		Some("invalid_scope") => OAuthProviderCode::InvalidScope,
		Some("server_error") => OAuthProviderCode::ServerError,
		Some("temporarily_unavailable") => OAuthProviderCode::TemporarilyUnavailable,
		_ => OAuthProviderCode::Unknown,
	}
}

async fn start_callback_server(
	redirect_uri: &str,
	expected_state: &str,
) -> Option<callback::CallbackServer> {
	callback::CallbackServer::bind(redirect_uri, expected_state)
		.await
		.ok()
		.flatten()
}

async fn receive_callback_input(
	driver: &LoginDriver,
	server: Option<callback::CallbackServer>,
) -> Result<AuthInput, OAuthError> {
	callback::receive_callback(driver, server).await
}

fn callback_code(
	callback: &SecretString,
	expected_state: &str,
) -> Result<SecretString, OAuthError> {
	let callback = callback.expose_secret();
	if !(callback.starts_with("http://") || callback.starts_with("https://")) {
		return Err(OAuthError::MalformedCallback);
	}
	let query = callback
		.split_once('?')
		.map(|(_, query)| query.split('#').next().unwrap_or_default())
		.ok_or(OAuthError::MalformedCallback)?;
	let mut state_seen = false;
	let mut code = None;
	for field in query.split('&').filter(|field| !field.is_empty()) {
		let (name, value) = field.split_once('=').unwrap_or((field, ""));
		let name = decode_form_component(name)?;
		if name.as_str() == "state" {
			if state_seen {
				return Err(OAuthError::MalformedCallback);
			}
			state_seen = true;
			let state = decode_form_component(value)?;
			if state.as_str() != expected_state {
				return Err(OAuthError::StateMismatch);
			}
		} else if name.as_str() == "code" {
			if code.is_some() {
				return Err(OAuthError::MalformedCallback);
			}
			let mut decoded = decode_form_component(value)?;
			if decoded.is_empty() {
				return Err(OAuthError::MalformedCallback);
			}
			code = Some(SecretString::from(mem::take(&mut *decoded)));
		}
	}
	if !state_seen && !expected_state.is_empty() {
		return Err(OAuthError::MalformedCallback);
	}
	code.ok_or(OAuthError::MalformedCallback)
}

fn decode_form_component(value: &str) -> Result<Zeroizing<String>, OAuthError> {
	let bytes = value.as_bytes();
	let mut decoded = Zeroizing::new(Vec::with_capacity(bytes.len()));
	let mut index = 0;
	while index < bytes.len() {
		match bytes[index] {
			b'+' => {
				decoded.push(b' ');
				index += 1;
			},
			b'%' if index + 2 < bytes.len() => {
				let high = hex_nibble(bytes[index + 1]).ok_or(OAuthError::MalformedCallback)?;
				let low = hex_nibble(bytes[index + 2]).ok_or(OAuthError::MalformedCallback)?;
				decoded.push((high << 4) | low);
				index += 3;
			},
			b'%' => return Err(OAuthError::MalformedCallback),
			byte => {
				decoded.push(byte);
				index += 1;
			},
		}
	}
	let decoded =
		String::from_utf8(mem::take(&mut *decoded)).map_err(|_| OAuthError::MalformedCallback)?;
	Ok(Zeroizing::new(decoded))
}

const fn hex_nibble(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

fn form_request(
	url: &str,
	fields: &[(&str, FormValue<'_>)],
	extra: &[OAuthParameter],
) -> Result<OAuthHttpRequest, OAuthError> {
	let url = parse_http_url(url)?;
	let mut serializer = form_urlencoded::Serializer::new(String::new());
	for (name, value) in fields {
		serializer.append_pair(name, value.expose());
	}
	for parameter in extra {
		serializer.append_pair(&parameter.name, &parameter.value);
	}
	let body = SecretString::from(serializer.finish());
	let mut headers = HeaderMap::new();
	headers.insert(CONTENT_TYPE, HeaderValue::from_static(FORM_CONTENT_TYPE));
	headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
	OAuthHttpRequest::new(Method::POST, url.as_str(), headers, Some(body)).map_err(Into::into)
}

enum FormValue<'a> {
	Public(&'a str),
	Secret(&'a str),
}

impl FormValue<'_> {
	const fn expose(&self) -> &str {
		match self {
			Self::Public(value) | Self::Secret(value) => value,
		}
	}
}

fn parse_http_url(value: &str) -> Result<Url, OAuthError> {
	let parsed = Url::parse(value).map_err(|_| OAuthError::InvalidUrl)?;
	if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() {
		Ok(parsed)
	} else {
		Err(OAuthError::InvalidUrl)
	}
}

fn decode<T: for<'de> Deserialize<'de>>(body: &SecretString) -> Result<T, OAuthError> {
	serde_json::from_str(body.expose_secret()).map_err(|_| OAuthError::MalformedResponse)
}

#[cfg(test)]
mod tests {
	use std::{collections::VecDeque, net, net::TcpListener, sync::Arc};

	use futures::FutureExt;
	use parking_lot::Mutex;
	use tempfile::tempdir;
	use tokio::{
		io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
		net::TcpStream,
	};

	use super::*;
	use crate::{
		account::{CredentialFreshness, RefreshCoordinator, RefreshPolicy, RefreshRequest},
		answer::{AuthPrompt, AuthResponse, AuthSession as AnswerAuthSession},
		auth::{
			CredentialOrigin, CredentialSourceSpec, CredentialStore, HeadlessKeySource, KeyId,
			OAuthRefreshSpec, login::default_login_channels, spec::HeaderPlacement,
		},
		id::{LoginSessionId, PrincipalId},
	};

	#[test]
	fn provider_codes_keep_wire_spelling() {
		assert_eq!(OAuthProviderCode::AuthorizationPending.as_str(), "authorization_pending");
		assert_eq!(OAuthProviderCode::TemporarilyUnavailable.as_str(), "temporarily_unavailable");
	}
	#[test]
	fn codex_residency_claim_prefers_data_then_falls_back_to_compute() {
		let token = |claims: &str| {
			let payload =
				base64_url::encode_raw(format!(r#"{{"{CODEX_AUTH_CLAIM}":{claims}}}"#).as_bytes())
					.into_string();
			format!("header.{payload}.signature")
		};
		assert_eq!(
			codex_residency(&token(
				r#"{"chatgpt_data_residency":" eu ","chatgpt_compute_residency":"us"}"#,
			))
			.as_deref(),
			Some("eu"),
		);
		assert_eq!(
			codex_residency(&token(
				r#"{"chatgpt_data_residency":" ","chatgpt_compute_residency":" us "}"#,
			))
			.as_deref(),
			Some("us"),
		);
		assert_eq!(
			codex_residency(&token(
				r#"{"chatgpt_data_residency":42,"chatgpt_compute_residency":"eu"}"#,
			))
			.as_deref(),
			Some("eu"),
		);
		assert_eq!(codex_residency(&token(r#"{"chatgpt_data_residency":42}"#)), None,);
		assert_eq!(codex_residency(&token(r"{}")), None);
		assert_eq!(
			codex_residency(&format!("{}.extra", token(r#"{"chatgpt_data_residency":"us"}"#))),
			None,
		);
		assert_eq!(codex_residency("opaque-access-token"), None);
	}

	struct FixedEntropy;
	impl OAuthEntropy for FixedEntropy {
		fn fill(&self, destination: &mut [u8]) -> Result<(), OAuthError> {
			for (index, byte) in destination.iter_mut().enumerate() {
				*byte = index as u8;
			}
			Ok(())
		}
	}

	struct TestClock(SystemTime);
	impl OAuthClock for TestClock {
		fn now(&self) -> SystemTime {
			self.0
		}

		fn sleep(&self, _: Duration) -> BoxFuture<'_, ()> {
			async {}.boxed()
		}
	}
	struct AdvancingClock(Mutex<SystemTime>);
	impl OAuthClock for AdvancingClock {
		fn now(&self) -> SystemTime {
			*self.0.lock()
		}

		fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
			let mut now = self.0.lock();
			*now = now.checked_add(duration).expect("representable test time");
			async {}.boxed()
		}
	}

	struct TestHttp(Mutex<VecDeque<OAuthHttpResponse>>);
	impl OAuthHttpClient for TestHttp {
		fn execute(
			&self,
			_: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			async move { Ok(self.0.lock().pop_front().expect("fixture response")) }.boxed()
		}
	}
	struct RecordingHttp {
		response: Mutex<Option<OAuthHttpResponse>>,
		body:     Mutex<Option<String>>,
	}

	impl OAuthHttpClient for RecordingHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (_, _, _, body) = request.into_parts();
			*self.body.lock() = body.map(|body| body.expose_secret().to_owned());
			let response = self.response.lock().take().expect("fixture response");
			async move { Ok(response) }.boxed()
		}
	}

	fn client() -> OAuthClientSpec {
		OAuthClientSpec {
			sources:      vec![CredentialSourceSpec::Interactive],
			client_id:    "client".into(),
			refresh:      OAuthRefreshSpec::TokenEndpoint,
			token_url:    "https://auth.example/token".into(),
			scopes:       vec!["openid".into(), "profile".into()],
			audience:     None,
			token_params: Vec::new(),
			placement:    HeaderPlacement::bearer().into(),
		}
	}

	fn available_redirect_uri() -> (u16, Str) {
		let listener = TcpListener::bind((net::Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
		let port = listener.local_addr().expect("local address").port();
		drop(listener);
		(port, sf!("http://127.0.0.1:{port}/callback"))
	}

	async fn raw_callback(port: u16, target: &str) -> String {
		let mut stream = TcpStream::connect((net::Ipv4Addr::LOCALHOST, port))
			.await
			.expect("connect callback");
		let request =
			format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
		stream
			.write_all(request.as_bytes())
			.await
			.expect("write callback");
		let mut response = Vec::new();
		stream
			.read_to_end(&mut response)
			.await
			.expect("read callback response");
		String::from_utf8(response).expect("UTF-8 callback response")
	}

	fn token_http() -> TestHttp {
		TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    SecretString::from(
				r#"{"access_token":"access","refresh_token":"refresh","expires_in":3600}"#.to_owned(),
			),
		}])))
	}

	async fn pkce_timeline(session: &AnswerAuthSession) -> (Url, AuthPrompt) {
		let AuthEvent::OpenUrl { url, .. } = session
			.events
			.recv_async()
			.await
			.expect("URL event")
			.expect("valid URL event")
		else {
			panic!("expected authorization URL");
		};
		let AuthEvent::Prompt(prompt) = session
			.events
			.recv_async()
			.await
			.expect("prompt event")
			.expect("valid prompt event")
		else {
			panic!("expected authorization prompt");
		};
		(Url::parse(&url).expect("authorization URL"), prompt)
	}

	fn callback_spec(redirect_uri: Str, completion: PkceCompletion) -> OAuthPkceSpec {
		OAuthPkceSpec {
			client: client(),
			authorize_url: "https://auth.example/authorize".into(),
			redirect_uri,
			completion,
			authorize_params: Vec::new(),
		}
	}

	#[tokio::test]
	async fn device_authorization_sends_declared_scopes() {
		let http = RecordingHttp {
			response: Mutex::new(Some(OAuthHttpResponse {
				status:  200,
				headers: HeaderMap::new(),
				body:    SecretString::from(
					r#"{"device_code":"device","user_code":"CODE","verification_uri":"https://auth.example/verify","expires_in":600}"#.to_owned(),
				),
			})),
			body:     Mutex::new(None),
		};
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let (_session, driver, _) = default_login_channels(LoginSessionId::from("device-scopes"));
		let spec = OAuthDeviceSpec {
			client:                   client(),
			device_authorization_url: "https://auth.example/device".into(),
			default_interval:         Duration::from_secs(1),
			max_interval:             Duration::from_secs(5),
		};
		engine
			.begin_device(&spec, &driver)
			.await
			.expect("device authorization");
		assert_eq!(http.body.lock().as_deref(), Some("client_id=client&scope=openid+profile"));
	}

	#[tokio::test]
	async fn pkce_timeline_validates_callback_state_and_redacts_pending_state() {
		let http = TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    SecretString::from(
				r#"{"access_token":"access","refresh_token":"refresh","expires_in":3600}"#.to_owned(),
			),
		}])));
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = OAuthPkceSpec {
			client:           client(),
			authorize_url:    "https://auth.example/authorize".into(),
			redirect_uri:     "http://127.0.0.1:1455/callback".into(),
			completion:       PkceCompletion::PasteCallbackUrl,
			authorize_params: Vec::new(),
		};
		let (session, driver, _) = default_login_channels(LoginSessionId::from("login"));
		let pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let first = session
			.events
			.recv_async()
			.await
			.expect("event")
			.expect("ok");
		let AuthEvent::OpenUrl { url, .. } = first else {
			panic!("open URL")
		};
		let state = Url::parse(&url)
			.expect("url")
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		assert!(!format!("{pending:?}").contains(&state));
		let callback = format!("http://127.0.0.1:1455/callback?code=code&state={state}");
		let tokens = engine
			.complete_pkce(&spec, pending, AuthInput::CallbackUrl(SecretString::from(callback)))
			.await
			.expect("tokens");
		assert!(tokens.is_refreshable());
		assert!(!format!("{tokens:?}").contains("access"));
	}

	#[tokio::test]
	async fn loopback_callback_completes_pkce_without_manual_input() {
		let (port, redirect_uri) = available_redirect_uri();
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri, PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-callback"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, prompt) = pkce_timeline(&session).await;
		assert_eq!(prompt.input, AuthPromptKind::Confirmation);
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		let target = format!("/callback?code=browser-code&state={state}");
		let receive = engine.receive_pkce_input(&mut pending, &driver);
		let browser = raw_callback(port, &target);
		let (input, response) = futures::join!(receive, browser);
		assert!(response.starts_with("HTTP/1.1 200 OK"));
		assert!(response.contains("Authentication Successful"));
		assert!(response.contains("message.textContent = \"You have successfully logged in.\";"));
		assert!(response.contains("window.close();"));
		assert!(response.contains("closeButton.remove();"));
		assert!(response.contains("Please close this tab manually."));
		assert!(response.contains("}, 300);"));
		let tokens = engine
			.complete_pkce(&spec, pending, input.expect("browser input"))
			.await
			.expect("token exchange");
		assert!(tokens.is_refreshable());
	}

	#[tokio::test]
	async fn wrong_callback_state_is_rejected_without_stopping_listener() {
		let (port, redirect_uri) = available_redirect_uri();
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri, PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-state"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, _) = pkce_timeline(&session).await;
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		let receive = engine.receive_pkce_input(&mut pending, &driver);
		let browser = async {
			let rejected = raw_callback(port, "/callback?code=forged&state=wrong").await;
			assert!(rejected.starts_with("HTTP/1.1 500 Internal Server Error"));
			assert!(rejected.contains("State mismatch - possible CSRF attack"));
			raw_callback(port, &format!("/callback?code=valid&state={state}")).await
		};
		let (input, accepted) = futures::join!(receive, browser);
		assert!(accepted.starts_with("HTTP/1.1 200 OK"));
		engine
			.complete_pkce(&spec, pending, input.expect("valid callback"))
			.await
			.expect("token exchange");
	}

	#[tokio::test]
	async fn trusted_error_callback_stops_with_typed_denial() {
		let (port, redirect_uri) = available_redirect_uri();
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri, PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-denied"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, _) = pkce_timeline(&session).await;
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		let target =
			format!("/callback?error=access_denied&error_description=User+denied&state={state}");
		let receive = engine.receive_pkce_input(&mut pending, &driver);
		let browser = raw_callback(port, &target);
		let (result, response) = futures::join!(receive, browser);
		assert_eq!(result.expect_err("authorization denial"), OAuthError::AuthorizationDenied);
		assert!(response.starts_with("HTTP/1.1 500 Internal Server Error"));
		assert!(response.contains("Authorization failed: User denied"));
	}

	#[tokio::test]
	async fn callback_bind_conflict_degrades_to_paste_prompt() {
		let listener = TcpListener::bind((net::Ipv4Addr::LOCALHOST, 0)).expect("occupy port");
		let port = listener.local_addr().expect("local address").port();
		let redirect_uri = sf!("http://127.0.0.1:{port}/callback");
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri.clone(), PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-conflict"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, prompt) = pkce_timeline(&session).await;
		assert_eq!(prompt.id, "oauth-callback-url");
		assert_eq!(prompt.input, AuthPromptKind::AuthorizationCode);
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		session
			.responses
			.send_async(AuthResponse {
				session: session.id.clone(),
				input:   AuthInput::AuthorizationCode(SecretString::from(format!(
					"{redirect_uri}?code=pasted&state={state}"
				))),
			})
			.await
			.expect("manual callback");
		let input = engine
			.receive_pkce_input(&mut pending, &driver)
			.await
			.expect("paste input");
		drop(listener);
		engine
			.complete_pkce(&spec, pending, input)
			.await
			.expect("token exchange");
	}

	#[tokio::test]
	async fn a_confirmation_keeps_waiting_for_the_browser_callback() {
		let (port, redirect_uri) = available_redirect_uri();
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri, PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-confirm"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, prompt) = pkce_timeline(&session).await;
		assert_eq!(prompt.input, AuthPromptKind::Confirmation);
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		session
			.responses
			.send_async(AuthResponse {
				session: session.id.clone(),
				input:   AuthInput::DeviceConfirmed,
			})
			.await
			.expect("confirmation");
		let target = format!("/callback?code=browser-code&state={state}");
		let receive = engine.receive_pkce_input(&mut pending, &driver);
		let browser = async {
			// The confirmation is queued first; the callback arrives after it.
			tokio::task::yield_now().await;
			raw_callback(port, &target).await
		};
		let (input, response) = futures::join!(receive, browser);
		assert!(response.starts_with("HTTP/1.1 200 OK"));
		let input = input.expect("a confirmation does not end the wait for the callback");
		assert!(matches!(input, AuthInput::CallbackUrl(_)));
		engine
			.complete_pkce(&spec, pending, input)
			.await
			.expect("token exchange");
	}

	#[tokio::test]
	async fn manual_paste_wins_while_callback_server_is_waiting() {
		let (_port, redirect_uri) = available_redirect_uri();
		let http = token_http();
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let spec = callback_spec(redirect_uri.clone(), PkceCompletion::CallbackUrl);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("loopback-manual"));
		let mut pending = engine.begin_pkce(&spec, &driver).await.expect("begin");
		let (authorization_url, prompt) = pkce_timeline(&session).await;
		assert_eq!(prompt.input, AuthPromptKind::Confirmation);
		let state = authorization_url
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state")
			.1
			.into_owned();
		session
			.responses
			.send_async(AuthResponse {
				session: session.id.clone(),
				input:   AuthInput::AuthorizationCode(SecretString::from(format!(
					"{redirect_uri}?code=manual&state={state}"
				))),
			})
			.await
			.expect("manual callback");
		let input = engine
			.receive_pkce_input(&mut pending, &driver)
			.await
			.expect("manual input");
		engine
			.complete_pkce(&spec, pending, input)
			.await
			.expect("token exchange");
	}

	#[tokio::test]
	async fn refresh_rejection_returns_typed_evidence_without_provider_text() {
		let http = TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status:  400,
			headers: HeaderMap::new(),
			body:    SecretString::from(
				r#"{"error":"invalid_grant","error_description":"leaked-secret"}"#.to_owned(),
			),
		}])));
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let error = engine
			.refresh(&client(), SecretString::from("refresh-secret".to_owned()))
			.await
			.expect_err("rejected");
		let OAuthError::RefreshRejected { rejection: evidence, .. } = error else {
			panic!("evidence")
		};
		assert_eq!(evidence.code.as_deref(), Some("invalid_grant"));
		assert!(!format!("{evidence:?}").contains("leaked-secret"));
	}
	#[tokio::test]
	async fn custom_oauth_dispatch_is_typed_and_fails_closed_when_unregistered() {
		let spec = OAuthCustomSpec {
			client:        client(),
			authorize_url: "https://auth.example/custom".into(),
			exchange:      OAuthExchangeKind::ApiKeyPaste,
			parameters:    Vec::new(),
			polling:       None,
		};
		let (_, driver, _) = default_login_channels(LoginSessionId::from("custom"));
		let error = OAuthCustomDispatcher::new()
			.exchange(&spec, &driver)
			.await
			.expect_err("missing handler");
		assert!(matches!(
			error,
			OAuthCustomDispatchError::Unavailable(OAuthExchangeKind::ApiKeyPaste)
		));
	}

	#[test]
	fn stored_bundle_round_trips_opaque_bytes_and_redacts_debug() {
		let access = "access-secret-marker";
		let refresh = "refresh-secret-marker";
		let tokens = OAuthTokenSet {
			access_token:      SecretString::from(access.to_owned()),
			refresh_token:     Some(SecretString::from(refresh.to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(3600)),
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let bundle = tokens.into_stored_bundle();
		let encoded = bundle.encode().expect("encode");
		assert!(!format!("{bundle:?} {encoded:?}").contains(access));
		assert!(!format!("{bundle:?} {encoded:?}").contains(refresh));
		let decoded = StoredOAuthBundle::decode(&encoded).expect("decode");
		let debug = format!("{decoded:?}");
		assert!(!debug.contains(access));
		assert!(!debug.contains(refresh));
	}
	#[test]
	fn stored_bundle_preserves_nonrenewable_access_tokens() {
		let tokens = OAuthTokenSet {
			access_token:      SecretString::from("access".to_owned()),
			refresh_token:     None,
			token_type:        "Bearer".into(),
			expires_in:        None,
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let encoded = tokens.into_stored_bundle().encode().expect("encode");
		let decoded = StoredOAuthBundle::decode(&encoded).expect("decode");
		assert!(matches!(decoded.into_refresh(), Err(OAuthError::RefreshUnsupported)));
	}

	#[test]
	fn renewable_token_cannot_enter_ephemeral_lease_path() {
		let tokens = OAuthTokenSet {
			access_token:      SecretString::from("access".to_owned()),
			refresh_token:     Some(SecretString::from("refresh".to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        None,
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let meta = LeaseMeta {
			account:    AccountId::from("account"),
			principal:  PrincipalId::from("principal"),
			generation: 0,
			expires_at: None,
		};
		assert!(matches!(
			tokens.into_ephemeral_lease(meta, SystemTime::UNIX_EPOCH),
			Err(OAuthError::RenewableCredentialRequiresPersistence)
		));
	}

	#[test]
	fn access_only_login_persists_and_leases() {
		let directory = tempdir().expect("temporary directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-access-only-key"), [0x7b; 32]));
		let store = CredentialStore::open(directory.path().join("credentials.sqlite"), keys)
			.expect("credential store");
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("access-only-account"),
			principal:  PrincipalId::from("access-only-principal"),
			generation: 0,
			expires_at: None,
		};
		let tokens = OAuthTokenSet {
			access_token:      SecretString::from("access-only-marker".to_owned()),
			refresh_token:     None,
			token_type:        "Bearer".into(),
			expires_in:        None,
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let http = TestHttp(Mutex::new(VecDeque::new()));
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);

		let freshness = engine
			.persist_login(&store, tokens, &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist access-only login");
		assert_eq!(freshness.generation, 1);
		engine
			.lease_persisted(&store, &meta.account, issued_at)
			.expect("lease access-only login");
	}

	#[tokio::test]
	async fn persisted_login_refreshes_once_and_increments_generation() {
		let directory = tempdir().expect("temporary directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-test-key"), [0x5a; 32]));
		let store = Arc::new(
			CredentialStore::open(directory.path().join("credentials.sqlite"), keys)
				.expect("credential store"),
		);
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("renewable-account"),
			principal:  PrincipalId::from("renewable-principal"),
			generation: 0,
			expires_at: None,
		};
		let initial = OAuthTokenSet {
			access_token:      SecretString::from("old-access-marker".to_owned()),
			refresh_token:     Some(SecretString::from("refresh-marker".to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(1)),
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let http = TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status: 200,
			headers: HeaderMap::new(),
			body: SecretString::from(
				r#"{"access_token":"new-access-marker","refresh_token":"new-refresh-marker","expires_in":3600}"#
					.to_owned(),
			),
		}])));
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, initial, &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		assert_eq!(freshness.generation, 1);
		assert!(matches!(
			engine.lease_persisted(&store, &meta.account, issued_at + Duration::from_secs(2)),
			Err(OAuthCredentialManagerError::Expired)
		));
		let coordinator = RefreshCoordinator::new("oauth-test-owner", RefreshPolicy::default())
			.expect("coordinator");
		let requested_at = issued_at + Duration::from_secs(2);
		let outcome = engine
			.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				RefreshRequest {
					account: meta.account.clone(),
					principal: meta.principal.clone(),
					rejected: CredentialFreshness {
						generation:  1,
						issued_at:   Some(issued_at),
						expires_at:  freshness.expires_at,
						observed_at: requested_at,
					},
					requested_at,
				},
				CredentialOrigin::Persistent,
			)
			.await
			.expect("refresh");
		assert_eq!(outcome.result.freshness.generation, 2);
		let lease = engine
			.lease_persisted(&store, &meta.account, requested_at)
			.expect("renewed lease");
		let debug = format!("{lease:?} {outcome:?} {store:?}");
		for marker in ["refresh-marker", "new-refresh-marker", "new-access-marker"] {
			assert!(!debug.contains(marker));
		}
	}

	#[tokio::test]
	async fn refresh_after_a_sent_grant_reports_outcome_unknown_without_resending() {
		let directory = tempdir().expect("temporary directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-unknown-key"), [0x6b; 32]));
		let store = Arc::new(
			CredentialStore::open_with(
				directory.path().join("credentials.sqlite"),
				keys,
				crate::auth::StoreOptions { refresh_send_marker: true },
			)
			.expect("credential store"),
		);
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("unknown-account"),
			principal:  PrincipalId::from("unknown-principal"),
			generation: 0,
			expires_at: None,
		};
		let initial = OAuthTokenSet {
			access_token:      SecretString::from("old-access".to_owned()),
			refresh_token:     Some(SecretString::from("refresh-once".to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(1)),
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		// One answer for the first send, which fails retryably. TestHttp panics
		// on an empty queue, so a second send would fail this test.
		let http = TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status:  503,
			headers: HeaderMap::new(),
			body:    SecretString::from(r#"{"error":"temporarily_unavailable"}"#.to_owned()),
		}])));
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, initial, &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		let coordinator = RefreshCoordinator::new("oauth-unknown-owner", RefreshPolicy::default())
			.expect("coordinator");
		let requested_at = issued_at + Duration::from_secs(2);
		let request = || RefreshRequest {
			account: meta.account.clone(),
			principal: meta.principal.clone(),
			rejected: CredentialFreshness {
				generation:  freshness.generation,
				issued_at:   Some(issued_at),
				expires_at:  freshness.expires_at,
				observed_at: requested_at,
			},
			requested_at,
		};
		assert!(
			engine
				.refresh_persisted(
					&coordinator,
					store.clone(),
					client(),
					request(),
					CredentialOrigin::Persistent,
				)
				.await
				.is_err()
		);
		let second = engine
			.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				request(),
				CredentialOrigin::Persistent,
			)
			.await;
		assert!(matches!(
			 second,
			 Err(OAuthCredentialManagerError::Refresh(error))
				  if matches!(
						error.kind,
						crate::account::RefreshErrorKind::OutcomeUnknown { generation: 1 }
				  )
		));
	}

	#[tokio::test]
	async fn flag_off_refresh_writes_no_marker_and_sends_again() {
		let directory = tempdir().expect("temporary directory");
		let path = directory.path().join("credentials.sqlite");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-flag-off-key"), [0x2d; 32]));
		// Default options: the send marker is off (ADR 0078 S4).
		let store = Arc::new(CredentialStore::open(&path, keys).expect("credential store"));
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("flag-off-account"),
			principal:  PrincipalId::from("flag-off-principal"),
			generation: 0,
			expires_at: None,
		};
		let initial = OAuthTokenSet {
			access_token:      SecretString::from("old-access".to_owned()),
			refresh_token:     Some(SecretString::from("refresh-once".to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(1)),
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		// Two retryable answers. The second refresh must reach the transport again:
		// with no marker, nothing refuses it, and an unconsumed answer fails the test.
		let retryable = || OAuthHttpResponse {
			status:  503,
			headers: HeaderMap::new(),
			body:    SecretString::from(r#"{"error":"temporarily_unavailable"}"#.to_owned()),
		};
		let http = TestHttp(Mutex::new(VecDeque::from([retryable(), retryable()])));
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, initial, &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		let coordinator = RefreshCoordinator::new("oauth-flag-off-owner", RefreshPolicy::default())
			.expect("coordinator");
		let requested_at = issued_at + Duration::from_secs(2);
		let request = || RefreshRequest {
			account: meta.account.clone(),
			principal: meta.principal.clone(),
			rejected: CredentialFreshness {
				generation:  freshness.generation,
				issued_at:   Some(issued_at),
				expires_at:  freshness.expires_at,
				observed_at: requested_at,
			},
			requested_at,
		};
		let first = engine
			.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				request(),
				CredentialOrigin::Persistent,
			)
			.await;
		assert!(first.is_err(), "the first answer is a retryable failure");
		let second = engine
			.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				request(),
				CredentialOrigin::Persistent,
			)
			.await;
		assert!(
			matches!(
				&second,
				Err(OAuthCredentialManagerError::Refresh(error))
					if !matches!(error.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
			),
			"a flag-off store must not refuse the second refresh as outcome unknown"
		);
		assert!(http.0.lock().is_empty(), "the second refresh reached the transport");
		let tables: u64 = rusqlite::Connection::open(&path)
			.expect("inspect store")
			.query_row(
				"SELECT COUNT(*) FROM sqlite_master WHERE name = 'refresh_send_markers'",
				[],
				|row| row.get(0),
			)
			.expect("table count");
		assert_eq!(tables, 0, "a flag-off refresh creates no marker table");
	}

	/// One scripted exchange. `Unsent` fails the way a refused connection does
	/// and records the proof inside the exchange's own poll, under the ledger
	/// scope. `Silent` fails and records nothing; `Started` records that an
	/// exchange began and fails without proof.
	#[derive(Clone, Copy)]
	enum Exchange {
		Unsent,
		Silent,
		Started,
		Token,
	}

	struct ScriptedDispatch {
		script:     Mutex<VecDeque<Exchange>>,
		dispatches: Mutex<u32>,
	}

	impl ScriptedDispatch {
		fn new(script: Vec<Exchange>) -> Self {
			Self { script: Mutex::new(script.into()), dispatches: Mutex::new(0) }
		}

		fn dispatches(&self) -> u32 {
			*self.dispatches.lock()
		}
	}

	impl OAuthHttpClient for ScriptedDispatch {
		fn execute(
			&self,
			_request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			*self.dispatches.lock() += 1;
			let step = self.script.lock().pop_front().unwrap_or(Exchange::Silent);
			async move {
				match step {
					Exchange::Unsent => {
						omp_oauth::note_exchange_started();
						omp_oauth::note_exchange_unsent();
						Err(OAuthTransportError)
					},
					Exchange::Silent => Err(OAuthTransportError),
					Exchange::Started => {
						omp_oauth::note_exchange_started();
						Err(OAuthTransportError)
					},
					Exchange::Token => Ok(OAuthHttpResponse {
						status:  200,
						headers: HeaderMap::new(),
						body:    SecretString::from(
							r#"{"access_token":"access-2","refresh_token":"refresh-2","expires_in":3600}"#
								.to_owned(),
						),
					}),
				}
			}
			.boxed()
		}
	}

	/// A flag-on store holding one persisted login, and the refresh request that
	/// rejects its generation.
	fn dispatch_fixture(
		account: &'static str,
		key: [u8; 32],
	) -> (tempfile::TempDir, Arc<CredentialStore>, LeaseMeta, CredentialFreshness, SystemTime) {
		let directory = tempdir().expect("temporary directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new(account), key));
		let store = Arc::new(
			CredentialStore::open_with(
				directory.path().join("credentials.sqlite"),
				keys,
				crate::auth::StoreOptions { refresh_send_marker: true },
			)
			.expect("credential store"),
		);
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from(account),
			principal:  PrincipalId::from("dispatch-principal"),
			generation: 0,
			expires_at: None,
		};
		let initial = sentinel_tokens();
		let persist_http = CountingHttp::scripted(Vec::new());
		let persist_clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&persist_http, &persist_clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, initial, &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		(directory, store, meta, freshness, issued_at)
	}

	fn dispatch_coordinator(owner: &str) -> RefreshCoordinator {
		RefreshCoordinator::new(owner, RefreshPolicy::default()).expect("coordinator")
	}

	#[tokio::test(start_paused = true)]
	async fn a_dispatch_proven_unsent_is_redispatched_after_backoff_until_it_succeeds() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("dispatch-retry-account", [0x4d; 32]);
		let http = ScriptedDispatch::new(vec![Exchange::Unsent, Exchange::Unsent, Exchange::Token]);
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let requested_at = issued_at + Duration::from_secs(2);
		let started = tokio::time::Instant::now();
		let outcome = engine
			.refresh_persisted(
				&dispatch_coordinator("dispatch-retry-owner"),
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect("the third dispatch succeeds");
		assert_eq!(http.dispatches(), 3, "two proven-unsent dispatches are retried");
		assert!(
			started.elapsed() >= Duration::from_millis(1250),
			"the waits are 250 ms before the second dispatch and 1 s before the third"
		);
		assert_eq!(outcome.result.freshness.generation, freshness.generation + 1);
		assert!(!store.refresh_blocked(&meta.account).expect("blocked read"));
	}

	#[tokio::test(start_paused = true)]
	async fn exhausted_unsent_dispatches_return_the_marker_to_reserved_and_do_not_block() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("dispatch-exhausted-account", [0x4e; 32]);
		let requested_at = issued_at + Duration::from_secs(2);
		let unsent =
			ScriptedDispatch::new(vec![Exchange::Unsent, Exchange::Unsent, Exchange::Unsent]);
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&unsent, &clock, FixedEntropy);
		let error = engine
			.refresh_persisted(
				&dispatch_coordinator("dispatch-exhausted-owner"),
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect_err("three proven-unsent dispatches fail");
		assert_eq!(unsent.dispatches(), 3);
		assert!(
			matches!(
				&error,
				OAuthCredentialManagerError::Refresh(refresh)
					if !matches!(refresh.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
			),
			"{error:?}"
		);
		assert!(
			!store.refresh_blocked(&meta.account).expect("blocked read"),
			"a reserved marker never blocks"
		);
		// The next refresh starts over and may now succeed.
		let next = ScriptedDispatch::new(vec![Exchange::Token]);
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&next, &clock, FixedEntropy);
		let outcome = engine
			.refresh_persisted(
				&dispatch_coordinator("dispatch-exhausted-owner"),
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect("the next refresh dispatches");
		assert_eq!(next.dispatches(), 1);
		assert_eq!(outcome.result.freshness.generation, freshness.generation + 1);
	}

	#[tokio::test]
	async fn a_failure_the_ledger_cannot_prove_is_dispatched_once_and_keeps_the_marker() {
		for (account, key, exchange) in [
			("unproven-silent-account", [0x4f; 32], Exchange::Silent),
			("unproven-started-account", [0x50; 32], Exchange::Started),
		] {
			let (_directory, store, meta, freshness, issued_at) = dispatch_fixture(account, key);
			let requested_at = issued_at + Duration::from_secs(2);
			let http = ScriptedDispatch::new(vec![exchange]);
			let clock = TestClock(issued_at);
			let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
			let error = engine
				.refresh_persisted(
					&dispatch_coordinator("unproven-owner"),
					store.clone(),
					client(),
					sentinel_request(&meta, issued_at, &freshness, requested_at),
					CredentialOrigin::Persistent,
				)
				.await
				.expect_err("the exchange fails");
			assert_eq!(http.dispatches(), 1, "{account}: an unproven failure is not retried");
			assert!(
				matches!(
					&error,
					OAuthCredentialManagerError::Refresh(refresh)
						if !matches!(refresh.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
				),
				"{account}: {error:?}"
			);
			assert!(
				store.refresh_blocked(&meta.account).expect("blocked read"),
				"{account}: the dispatching marker stays"
			);
			// The next attempt is refused as outcome unknown and sends nothing.
			let refused = ScriptedDispatch::new(vec![Exchange::Token]);
			let clock = TestClock(issued_at);
			let engine = OAuthEngine::with_entropy(&refused, &clock, FixedEntropy);
			let again = engine
				.refresh_persisted(
					&dispatch_coordinator("unproven-owner"),
					store.clone(),
					client(),
					sentinel_request(&meta, issued_at, &freshness, requested_at),
					CredentialOrigin::Persistent,
				)
				.await
				.expect_err("the dispatching marker refuses the send");
			assert_eq!(refused.dispatches(), 0, "{account}: the refusal sent nothing");
			assert!(
				matches!(
					&again,
					OAuthCredentialManagerError::Refresh(refresh)
						if matches!(refresh.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
				),
				"{account}: {again:?}"
			);
		}
	}

	/// A refresh that fails cleanly releases its lease, but the marker it wrote
	/// stays: the grant may have left. The failure is a 503, which no ledger can
	/// prove unsent. A peer then sends nothing; both counts are taken in the
	/// stub where requests arrive.
	#[tokio::test]
	async fn marker_survives_clean_failed_release() {
		let (directory, store, meta, freshness, issued_at) =
			dispatch_fixture("clean-release-account", [0x72; 32]);
		let path = directory.path().join("credentials.sqlite");
		let requested_at = issued_at + Duration::from_secs(2);
		let endpoint = CountingHttp::scripted(vec![Ok(OAuthHttpResponse {
			status:  503,
			headers: HeaderMap::new(),
			body:    SecretString::from(r#"{"error":"temporarily_unavailable"}"#.to_owned()),
		})]);
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&endpoint, &clock, FixedEntropy);
		let failed = engine
			.refresh_persisted(
				&dispatch_coordinator("failing-owner"),
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect_err("the 503 fails the refresh");
		assert!(
			matches!(
				&failed,
				OAuthCredentialManagerError::Refresh(refresh)
					if !matches!(refresh.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
			),
			"{failed:?}"
		);
		assert_eq!(endpoint.count(), 1, "the endpoint saw the grant once");
		let inspect = rusqlite::Connection::open(&path).expect("inspect store");
		let leases: u64 = inspect
			.query_row(
				"SELECT COUNT(*) FROM leases WHERE account_id = ?1",
				[meta.account.as_str()],
				|row| row.get(0),
			)
			.expect("lease rows");
		assert_eq!(leases, 0, "the failed refresh released its lease");
		let state: String = inspect
			.query_row(
				"SELECT state FROM refresh_send_markers WHERE account_id = ?1",
				[meta.account.as_str()],
				|row| row.get(0),
			)
			.expect("the marker row");
		assert_eq!(state, "dispatching", "the clean release leaves the marker");
		assert!(store.refresh_blocked(&meta.account).expect("blocked read"));
		// A peer finds no lease to wait for, is refused, and sends nothing.
		let peer_endpoint = CountingHttp::scripted(vec![Ok(OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    SecretString::from(
				r#"{"access_token":"access-2","refresh_token":"refresh-2","expires_in":3600}"#
					.to_owned(),
			),
		})]);
		let peer_clock = TestClock(issued_at);
		let peer_engine = OAuthEngine::with_entropy(&peer_endpoint, &peer_clock, FixedEntropy);
		let refused = peer_engine
			.refresh_persisted(
				&dispatch_coordinator("surviving-peer"),
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect_err("the marker refuses the peer");
		assert_eq!(peer_endpoint.count(), 0, "the peer sent nothing");
		assert!(
			matches!(
				&refused,
				OAuthCredentialManagerError::Refresh(refresh)
					if matches!(refresh.kind, crate::account::RefreshErrorKind::OutcomeUnknown { .. })
			),
			"{refused:?}"
		);
	}

	/// How the token endpoint treats one request.
	#[derive(Clone, Copy)]
	enum Provider {
		/// The connection stalls before any byte of the request reaches the
		/// endpoint.
		StallBeforeDelivery,
		/// The endpoint receives the request and consumes the token, then the
		/// connection stalls before the answer returns.
		StallAfterDelivery,
		/// The endpoint consumes the token and answers with a fresh token set.
		Grant,
		/// As `Grant`, after a pause that keeps the exchange in flight.
		SlowGrant(Duration),
	}

	/// A token endpoint with single-use rotating refresh tokens. Every count is
	/// taken where a request is handled, never in the code under test.
	struct RotatingProvider {
		script:  Mutex<VecDeque<Provider>>,
		state:   Mutex<ProviderState>,
		stalled: tokio::sync::Notify,
	}

	#[derive(Default)]
	struct ProviderState {
		/// Requests the transport handed over, whether or not any byte arrived.
		attempts:  u32,
		/// Refresh tokens that reached the endpoint, in order.
		presented: Vec<String>,
		/// Fresh token sets answered.
		grants:    u32,
	}

	impl RotatingProvider {
		fn scripted(script: Vec<Provider>) -> Self {
			Self {
				script:  Mutex::new(script.into()),
				state:   Mutex::new(ProviderState::default()),
				stalled: tokio::sync::Notify::new(),
			}
		}

		fn attempts(&self) -> u32 {
			self.state.lock().attempts
		}

		fn presented(&self) -> Vec<String> {
			self.state.lock().presented.clone()
		}

		fn grants(&self) -> u32 {
			self.state.lock().grants
		}

		/// Presentations of a refresh token the endpoint had already consumed.
		fn reuses(&self) -> usize {
			let state = self.state.lock();
			let distinct: std::collections::HashSet<&String> = state.presented.iter().collect();
			state.presented.len() - distinct.len()
		}

		/// Records a token reaching the endpoint; true when it was consumed
		/// before.
		fn receive(&self, token: String) -> bool {
			let mut state = self.state.lock();
			let reused = state.presented.contains(&token);
			state.presented.push(token);
			reused
		}

		fn respond(&self, token: String) -> OAuthHttpResponse {
			if self.receive(token) {
				return OAuthHttpResponse {
					status:  400,
					headers: HeaderMap::new(),
					body:    SecretString::from(r#"{"error":"invalid_grant"}"#.to_owned()),
				};
			}
			let mut state = self.state.lock();
			state.grants += 1;
			let n = state.grants;
			OAuthHttpResponse {
				status:  200,
				headers: HeaderMap::new(),
				body:    SecretString::from(format!(
					r#"{{"access_token":"access-{n}","refresh_token":"refresh-{n}","expires_in":3600}}"#
				)),
			}
		}

		/// Handles one request that presents `token`.
		async fn answer(&self, token: String) -> Result<OAuthHttpResponse, OAuthTransportError> {
			self.state.lock().attempts += 1;
			let step = self.script.lock().pop_front();
			match step {
				Some(Provider::StallBeforeDelivery) => {
					self.stalled.notify_one();
					std::future::pending().await
				},
				Some(Provider::StallAfterDelivery) => {
					self.receive(token);
					self.stalled.notify_one();
					std::future::pending().await
				},
				Some(Provider::Grant) => Ok(self.respond(token)),
				Some(Provider::SlowGrant(pause)) => {
					tokio::time::sleep(pause).await;
					Ok(self.respond(token))
				},
				// Past the script the endpoint receives the token and fails.
				None => {
					self.receive(token);
					Err(OAuthTransportError)
				},
			}
		}
	}

	/// The refresh token a token request presents.
	fn presented_refresh_token(body: &str) -> String {
		body
			.split('&')
			.find_map(|field| field.strip_prefix("refresh_token="))
			.unwrap_or_default()
			.to_owned()
	}

	impl OAuthHttpClient for RotatingProvider {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (_, _, _, body) = request.into_parts();
			let token = presented_refresh_token(
				&body
					.map(|body| body.expose_secret().to_owned())
					.unwrap_or_default(),
			);
			async move { self.answer(token).await }.boxed()
		}
	}

	/// One process's refresh of the fixture account.
	async fn refresh_as<C: OAuthHttpClient>(
		http: &C,
		owner: &str,
		store: &Arc<CredentialStore>,
		meta: &LeaseMeta,
		freshness: &CredentialFreshness,
		issued_at: SystemTime,
		requested_at: SystemTime,
	) -> Result<crate::account::RefreshOutcome, OAuthCredentialManagerError> {
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(http, &clock, FixedEntropy);
		engine
			.refresh_persisted(
				&dispatch_coordinator(owner),
				store.clone(),
				client(),
				sentinel_request(meta, issued_at, freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
	}

	/// Runs `work` until the endpoint stalls it, then drops it: the process died
	/// at that instant. Nothing it wrote is undone and its lease is not
	/// released.
	async fn crash_at_stall<T>(provider: &RotatingProvider, work: impl Future<Output = T>) {
		let mut work = std::pin::pin!(work);
		tokio::select! {
			_ = &mut work => panic!("the refresh finished before the endpoint stalled it"),
			() = provider.stalled.notified() => {},
		}
	}

	/// The stored generation named by an unknown-outcome refusal.
	fn unknown_outcome_generation(
		result: Result<crate::account::RefreshOutcome, OAuthCredentialManagerError>,
	) -> u64 {
		match result {
			Err(OAuthCredentialManagerError::Refresh(error)) => match error.kind {
				crate::account::RefreshErrorKind::OutcomeUnknown { generation } => generation,
				other => panic!("expected an unknown outcome, got {other:?}"),
			},
			other => panic!("expected an unknown outcome, got {other:?}"),
		}
	}

	/// Crash point 1a (ADR 0078 S4): the leader took the lease and wrote
	/// `reserved`, then died before committing `dispatching`. Nothing reached a
	/// transport, so the stored token is unspent and a peer refreshes exactly
	/// once.
	#[tokio::test]
	async fn crash_before_dispatch_peer_refreshes_once_after_lease_expiry() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("crash-before-dispatch-account", [0x61; 32]);
		let crashed_at = issued_at + Duration::from_secs(2);
		let leader = store
			.try_acquire_refresh_lease(
				&meta.account,
				"crashed-leader",
				crashed_at,
				Duration::from_secs(30),
				freshness.generation,
			)
			.expect("the leader's lease");
		assert!(
			matches!(leader, crate::auth::store::RefreshAcquireOutcome::Acquired(_)),
			"the leader holds the lease"
		);
		assert!(
			!store.refresh_blocked(&meta.account).expect("blocked read"),
			"reserved never blocks"
		);
		let provider = RotatingProvider::scripted(vec![Provider::Grant]);
		let outcome = refresh_as(
			&provider,
			"surviving-peer",
			&store,
			&meta,
			&freshness,
			issued_at,
			crashed_at + Duration::from_secs(31),
		)
		.await
		.expect("the peer refreshes once the lease has lapsed");
		assert_eq!(outcome.result.freshness.generation, freshness.generation + 1);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "one grant, for the stored token");
		assert_eq!((provider.attempts(), provider.grants(), provider.reuses()), (1, 1, 0));
		assert!(!store.refresh_blocked(&meta.account).expect("blocked read"));
	}

	/// Crash point 1b: the leader committed `dispatching` and handed its request
	/// to the transport, then died before a byte reached the endpoint. Dispatch
	/// cannot be ruled out, so the marker refuses a peer and the endpoint sees
	/// nothing.
	#[tokio::test]
	async fn crash_after_dispatch_commit_before_send_refuses_with_unknown_outcome() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("crash-after-commit-account", [0x62; 32]);
		let requested_at = issued_at + Duration::from_secs(2);
		let provider = RotatingProvider::scripted(vec![Provider::StallBeforeDelivery]);
		crash_at_stall(
			&provider,
			refresh_as(
				&provider,
				"crashed-leader",
				&store,
				&meta,
				&freshness,
				issued_at,
				requested_at,
			),
		)
		.await;
		assert_eq!(provider.attempts(), 1, "the leader's request reached the transport");
		assert!(provider.presented().is_empty(), "no byte reached the endpoint");
		assert!(store.refresh_blocked(&meta.account).expect("blocked read"), "dispatching blocks");
		let refused = refresh_as(
			&provider,
			"surviving-peer",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at + Duration::from_secs(31),
		)
		.await;
		assert_eq!(unknown_outcome_generation(refused), freshness.generation);
		assert_eq!(provider.attempts(), 1, "the refused peer sent nothing");
		assert!(provider.presented().is_empty());
	}

	/// Crash point 2: the endpoint consumed the token and the leader died before
	/// it stored the answer. The stored token is spent, so no later attempt may
	/// present it again, and each one reports the unknown outcome.
	#[tokio::test]
	async fn crash_after_send_before_write_sends_no_second_grant_and_reports_unknown_outcome() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("crash-after-send-account", [0x63; 32]);
		let requested_at = issued_at + Duration::from_secs(2);
		let provider = RotatingProvider::scripted(vec![Provider::StallAfterDelivery]);
		crash_at_stall(
			&provider,
			refresh_as(
				&provider,
				"crashed-leader",
				&store,
				&meta,
				&freshness,
				issued_at,
				requested_at,
			),
		)
		.await;
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "the endpoint consumed the token");
		for attempt in 1..=3_u64 {
			let refused = refresh_as(
				&provider,
				"surviving-peer",
				&store,
				&meta,
				&freshness,
				issued_at,
				requested_at + Duration::from_secs(30 + attempt),
			)
			.await;
			assert_eq!(unknown_outcome_generation(refused), freshness.generation, "attempt {attempt}");
		}
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "one grant across every attempt");
		assert_eq!((provider.attempts(), provider.reuses()), (1, 0));
		assert!(store.refresh_blocked(&meta.account).expect("blocked read"));
	}

	/// Crash point 3: the new generation is stored and the leader died before it
	/// released its lease. The lease it left is taken again for the dead owner,
	/// as the crash leaves it. A peer inside the window adopts the stored
	/// generation; a peer after expiry stops at the generation check. Neither
	/// sends.
	#[tokio::test]
	async fn crash_after_write_before_release_peer_adopts_new_generation_without_a_grant() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("crash-after-write-account", [0x64; 32]);
		let requested_at = issued_at + Duration::from_secs(2);
		let provider = RotatingProvider::scripted(vec![Provider::Grant]);
		let stored_generation = freshness.generation + 1;
		let leader = refresh_as(
			&provider,
			"crashed-leader",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at,
		)
		.await
		.expect("the leader refreshes");
		assert_eq!(leader.result.freshness.generation, stored_generation);
		let dead_lease = store
			.try_acquire_refresh_lease(
				&meta.account,
				"crashed-leader",
				requested_at,
				Duration::from_secs(30),
				freshness.generation,
			)
			.expect("the dead owner's lease");
		assert!(matches!(dead_lease, crate::auth::store::RefreshAcquireOutcome::Acquired(_)));
		assert!(!store.refresh_blocked(&meta.account).expect("blocked read"));
		let adopted = refresh_as(
			&provider,
			"peer-in-window",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at + Duration::from_secs(5),
		)
		.await
		.expect("the peer adopts the stored generation");
		assert_eq!(adopted.result.freshness.generation, stored_generation);
		let late = refresh_as(
			&provider,
			"peer-after-expiry",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at + Duration::from_secs(31),
		)
		.await;
		assert!(
			matches!(
				&late,
				Err(OAuthCredentialManagerError::Refresh(error))
					if matches!(&error.kind, crate::account::RefreshErrorKind::Operation(operation)
						if operation.code.as_str() == "generation-changed")
			),
			"{late:?}"
		);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "the leader's grant is the only one");
		assert_eq!((provider.attempts(), provider.reuses()), (1, 0));
		let stored = store
			.metadata(&meta.account)
			.expect("metadata read")
			.expect("the account exists");
		assert_eq!(stored.generation, stored_generation);
	}

	/// The lease lapses while the grant is outstanding. The lease was taken at
	/// the simulated instant `requested_at`, and the first renewal reads the
	/// real clock, so it finds the row lapsed and reports `LeaseLost`: the
	/// state a holder that stalled past its TTL meets. The grant may already
	/// have left, so the marker stays and the next attempt is refused.
	#[tokio::test(start_paused = true)]
	async fn lease_lost_after_send_leaves_marker() {
		let (_directory, store, meta, freshness, issued_at) =
			dispatch_fixture("lease-lost-account", [0x65; 32]);
		let requested_at = issued_at + Duration::from_secs(2);
		let provider = RotatingProvider::scripted(vec![Provider::StallAfterDelivery]);
		let lost = refresh_as(
			&provider,
			"stalled-leader",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at,
		)
		.await;
		assert!(
			matches!(
				&lost,
				Err(OAuthCredentialManagerError::Refresh(error))
					if matches!(error.kind, crate::account::RefreshErrorKind::LeaseLost)
			),
			"{lost:?}"
		);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "the grant had been sent");
		assert!(store.refresh_blocked(&meta.account).expect("blocked read"), "the marker stays");
		let refused = refresh_as(
			&provider,
			"surviving-peer",
			&store,
			&meta,
			&freshness,
			issued_at,
			requested_at + Duration::from_secs(31),
		)
		.await;
		assert_eq!(unknown_outcome_generation(refused), freshness.generation);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "no second grant");
		assert_eq!(provider.attempts(), 1);
	}

	const TWO_PROCESS_ACCOUNT: &str = "two-process-account";
	const TWO_PROCESS_KEY: [u8; 32] = [0x77; 32];

	/// The client side of the loopback token endpoint: the request body goes out
	/// as one line, and the answer comes back as `<status> <body>` on one line.
	struct LoopbackProvider {
		port: u16,
	}

	impl OAuthHttpClient for LoopbackProvider {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (_, _, _, body) = request.into_parts();
			let body = body
				.map(|body| body.expose_secret().to_owned())
				.unwrap_or_default();
			async move {
				let mut stream = TcpStream::connect(("127.0.0.1", self.port))
					.await
					.map_err(|_| OAuthTransportError)?;
				stream
					.write_all(format!("{body}\n").as_bytes())
					.await
					.map_err(|_| OAuthTransportError)?;
				let mut answer = String::new();
				BufReader::new(stream)
					.read_line(&mut answer)
					.await
					.map_err(|_| OAuthTransportError)?;
				let (status, body) = answer
					.trim_end()
					.split_once(' ')
					.ok_or(OAuthTransportError)?;
				Ok(OAuthHttpResponse {
					status:  status.parse().map_err(|_| OAuthTransportError)?,
					headers: HeaderMap::new(),
					body:    SecretString::from(body.to_owned()),
				})
			}
			.boxed()
		}
	}

	/// Serves `provider` on `listener`. Each connection carries one request line
	/// and gets one answer line; an answer the script stalls keeps its
	/// connection open.
	fn serve_loopback(
		provider: Arc<RotatingProvider>,
		listener: tokio::net::TcpListener,
	) -> tokio::task::JoinHandle<()> {
		tokio::spawn(async move {
			while let Ok((stream, _)) = listener.accept().await {
				let provider = Arc::clone(&provider);
				tokio::spawn(async move {
					let (read, mut write) = stream.into_split();
					let mut line = String::new();
					if BufReader::new(read).read_line(&mut line).await.is_err() {
						return;
					}
					if let Ok(response) = provider
						.answer(presented_refresh_token(line.trim_end()))
						.await
					{
						let answer = format!("{} {}\n", response.status, response.body.expose_secret());
						let _ = write.write_all(answer.as_bytes()).await;
					}
				});
			}
		})
	}

	/// What one child process of a two-process test is asked to do. The child is
	/// this test binary, started again to run one test; it reads these values
	/// from the environment.
	struct ChildPlan {
		test:         String,
		db:           std::path::PathBuf,
		port:         u16,
		issued_at:    SystemTime,
		generation:   u64,
		expires_at:   SystemTime,
		requested_at: SystemTime,
		start_at:     SystemTime,
	}

	/// A child process, killed when its guard drops so a failed test leaves
	/// none.
	struct ChildGuard(std::process::Child);

	impl Drop for ChildGuard {
		fn drop(&mut self) {
			let _ = self.0.kill();
			let _ = self.0.wait();
		}
	}

	fn millis_text(time: SystemTime) -> String {
		time
			.duration_since(SystemTime::UNIX_EPOCH)
			.expect("after the epoch")
			.as_millis()
			.to_string()
	}

	impl ChildPlan {
		fn spawn(&self, out: &std::path::Path) -> ChildGuard {
			let child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
				.args([self.test.as_str(), "--exact", "--nocapture", "--test-threads=1"])
				.env("OMP_S4_OUT", out)
				.env("OMP_S4_DB", &self.db)
				.env("OMP_S4_PORT", self.port.to_string())
				.env("OMP_S4_GENERATION", self.generation.to_string())
				.env("OMP_S4_ISSUED_MS", millis_text(self.issued_at))
				.env("OMP_S4_EXPIRES_MS", millis_text(self.expires_at))
				.env("OMP_S4_REQUESTED_MS", millis_text(self.requested_at))
				.env("OMP_S4_START_MS", millis_text(self.start_at))
				.stdin(std::process::Stdio::null())
				.spawn()
				.expect("start the child process");
			ChildGuard(child)
		}
	}

	/// The libtest name of the test `test` in this module.
	fn two_process_test_name(test: &str) -> String {
		let module = module_path!();
		let relative = module.split_once("::").map_or(module, |(_, rest)| rest);
		format!("{relative}::{test}")
	}

	async fn wait_for_child(child: &mut ChildGuard) -> std::process::ExitStatus {
		let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
		loop {
			if let Some(status) = child.0.try_wait().expect("poll the child process") {
				return status;
			}
			assert!(tokio::time::Instant::now() < deadline, "a child process did not exit in time");
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	}

	/// Child side of the two-process tests. Without `OMP_S4_OUT` it returns at
	/// once, so the parent test runs as usual. With it, the process refreshes
	/// the shared account, writes how it ended and exits.
	async fn run_as_two_process_child() {
		let Some(out) = std::env::var_os("OMP_S4_OUT") else {
			return;
		};
		let var = |name: &str| {
			std::env::var(name).unwrap_or_else(|_| panic!("{name} is set by the parent test"))
		};
		let instant = |name: &str| {
			let millis: u64 = var(name)
				.parse()
				.unwrap_or_else(|_| panic!("{name} is a number"));
			SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
		};
		let issued_at = instant("OMP_S4_ISSUED_MS");
		let requested_at = instant("OMP_S4_REQUESTED_MS");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new(TWO_PROCESS_ACCOUNT), TWO_PROCESS_KEY));
		let store = Arc::new(
			CredentialStore::open_with(
				std::path::PathBuf::from(var("OMP_S4_DB")),
				keys,
				crate::auth::StoreOptions { refresh_send_marker: true },
			)
			.expect("the child opens the shared store"),
		);
		let meta = LeaseMeta {
			account:    AccountId::from(TWO_PROCESS_ACCOUNT),
			principal:  PrincipalId::from("dispatch-principal"),
			generation: 0,
			expires_at: None,
		};
		let freshness = CredentialFreshness {
			generation:  var("OMP_S4_GENERATION")
				.parse()
				.expect("the generation is a number"),
			issued_at:   Some(issued_at),
			expires_at:  Some(instant("OMP_S4_EXPIRES_MS")),
			observed_at: issued_at,
		};
		if let Ok(wait) = instant("OMP_S4_START_MS").duration_since(SystemTime::now()) {
			tokio::time::sleep(wait).await;
		}
		let provider =
			LoopbackProvider { port: var("OMP_S4_PORT").parse().expect("the port is a number") };
		let owner = format!("process-{}", std::process::id());
		let outcome =
			refresh_as(&provider, &owner, &store, &meta, &freshness, issued_at, requested_at).await;
		let line = match outcome {
			Ok(outcome) if outcome.result.freshness.issued_at.is_some() => {
				format!("refreshed:{}", outcome.result.freshness.generation)
			},
			Ok(outcome) => format!("adopted:{}", outcome.result.freshness.generation),
			Err(OAuthCredentialManagerError::Refresh(error)) => match error.kind {
				crate::account::RefreshErrorKind::OutcomeUnknown { generation } => {
					format!("unknown:{generation}")
				},
				crate::account::RefreshErrorKind::Operation(operation)
					if operation.code.as_str() == "generation-changed" =>
				{
					"adopted-late".to_owned()
				},
				other => format!("error:{other:?}"),
			},
			Err(other) => format!("error:{other:?}"),
		};
		std::fs::write(out, line).expect("the child writes how it ended");
		std::process::exit(0);
	}

	/// Two OS processes contend on one `credentials.db` for one expired account.
	/// The endpoint, in this process, sees exactly one grant for the stored
	/// token.
	#[tokio::test]
	async fn two_processes_contending_on_one_credentials_db_send_one_grant() {
		run_as_two_process_child().await;
		let (directory, store, meta, freshness, issued_at) =
			dispatch_fixture(TWO_PROCESS_ACCOUNT, TWO_PROCESS_KEY);
		// The grant stays in flight for 1.5 s, so the second process always arrives
		// while the first holds the lease.
		let provider = Arc::new(RotatingProvider::scripted(vec![Provider::SlowGrant(
			Duration::from_millis(1500),
		)]));
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
			.await
			.expect("a loopback listener");
		let port = listener.local_addr().expect("the listener address").port();
		let _server = serve_loopback(Arc::clone(&provider), listener);
		let start_at = SystemTime::now() + Duration::from_secs(2);
		let plan = ChildPlan {
			test: two_process_test_name(
				"two_processes_contending_on_one_credentials_db_send_one_grant",
			),
			db: directory.path().join("credentials.sqlite"),
			port,
			issued_at,
			generation: freshness.generation,
			expires_at: freshness.expires_at.expect("the login expires"),
			requested_at: start_at,
			start_at,
		};
		let outputs = [directory.path().join("first.result"), directory.path().join("second.result")];
		let mut children: Vec<ChildGuard> = outputs.iter().map(|out| plan.spawn(out)).collect();
		for child in &mut children {
			assert!(wait_for_child(child).await.success(), "a child process failed");
		}
		let results: Vec<String> = outputs
			.iter()
			.map(|out| std::fs::read_to_string(out).expect("a finished child wrote its result"))
			.collect();
		assert_eq!(
			results
				.iter()
				.filter(|result| result.starts_with("refreshed:"))
				.count(),
			1,
			"exactly one process refreshed: {results:?}"
		);
		assert!(
			results
				.iter()
				.all(|result| result.starts_with("refreshed:") || result.starts_with("adopted")),
			"the other process adopted the stored generation: {results:?}"
		);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "one grant, for the stored token");
		assert_eq!((provider.attempts(), provider.grants(), provider.reuses()), (1, 1, 0));
		let stored = store
			.metadata(&meta.account)
			.expect("metadata read")
			.expect("the account exists");
		assert_eq!(stored.generation, freshness.generation + 1);
		assert!(!store.refresh_blocked(&meta.account).expect("blocked read"));
	}

	/// A real process is killed with SIGKILL after its grant reached the
	/// endpoint and before it stored the answer. A second process, once the
	/// first one's lease has lapsed, is refused, and the endpoint sees no
	/// second grant.
	#[tokio::test]
	async fn a_process_killed_after_its_grant_leaves_the_next_process_refused() {
		run_as_two_process_child().await;
		let (directory, store, meta, freshness, issued_at) =
			dispatch_fixture(TWO_PROCESS_ACCOUNT, TWO_PROCESS_KEY);
		let provider = Arc::new(RotatingProvider::scripted(vec![Provider::StallAfterDelivery]));
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
			.await
			.expect("a loopback listener");
		let port = listener.local_addr().expect("the listener address").port();
		let _server = serve_loopback(Arc::clone(&provider), listener);
		let plan = |requested_at: SystemTime| ChildPlan {
			test: two_process_test_name(
				"a_process_killed_after_its_grant_leaves_the_next_process_refused",
			),
			db: directory.path().join("credentials.sqlite"),
			port,
			issued_at,
			generation: freshness.generation,
			expires_at: freshness.expires_at.expect("the login expires"),
			requested_at,
			start_at: SystemTime::now(),
		};
		let now = SystemTime::now();
		let first_out = directory.path().join("first.result");
		let mut first = plan(now).spawn(&first_out);
		tokio::time::timeout(Duration::from_secs(60), provider.stalled.notified())
			.await
			.expect("the first process's grant reaches the endpoint");
		first.0.kill().expect("kill the first process");
		assert!(!wait_for_child(&mut first).await.success(), "the first process was killed");
		assert!(!first_out.exists(), "the killed process wrote nothing");
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "the grant reached the endpoint");
		// The second process asks once the first one's 30 s lease has lapsed.
		let second_out = directory.path().join("second.result");
		let mut second = plan(now + Duration::from_secs(31)).spawn(&second_out);
		assert!(wait_for_child(&mut second).await.success(), "the second process failed");
		assert_eq!(
			std::fs::read_to_string(&second_out).expect("the second process wrote its result"),
			format!("unknown:{}", freshness.generation)
		);
		assert_eq!(provider.presented(), [REFRESH_SENTINEL], "no second grant");
		assert_eq!((provider.attempts(), provider.reuses()), (1, 0));
		assert!(store.refresh_blocked(&meta.account).expect("blocked read"));
	}

	const REFRESH_SENTINEL: &str = "REFRESH-TOKEN-SENTINEL-7f3a";
	const ACCESS_SENTINEL: &str = "ACCESS-TOKEN-SENTINEL-9c1d";
	const MARKER_COLUMNS: [&str; 7] =
		["account_id", "generation", "owner", "epoch", "written_at_ms", "state", "dispatched_at_ms"];

	struct SeenRequest {
		url:  String,
		body: String,
	}

	/// Scripted OAuth transport that counts every request where it arrives.
	struct CountingHttp {
		script:   Mutex<VecDeque<Result<OAuthHttpResponse, OAuthTransportError>>>,
		requests: Mutex<Vec<SeenRequest>>,
	}

	impl CountingHttp {
		fn scripted(script: Vec<Result<OAuthHttpResponse, OAuthTransportError>>) -> Self {
			Self { script: Mutex::new(script.into()), requests: Mutex::new(Vec::new()) }
		}

		fn count(&self) -> usize {
			self.requests.lock().len()
		}
	}

	impl OAuthHttpClient for CountingHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (_, url, _, body) = request.into_parts();
			self.requests.lock().push(SeenRequest {
				url:  url.to_string(),
				body: body
					.map(|body| body.expose_secret().to_owned())
					.unwrap_or_default(),
			});
			// A send with no scripted answer is still counted, then it fails.
			let answer = self
				.script
				.lock()
				.pop_front()
				.unwrap_or(Err(OAuthTransportError));
			async move { answer }.boxed()
		}
	}

	/// Records every tracing span and event field as text.
	struct CapturedTracing {
		text: Arc<Mutex<String>>,
		next: std::sync::atomic::AtomicU64,
	}

	struct TextVisitor<'a>(&'a mut String);

	impl tracing::field::Visit for TextVisitor<'_> {
		fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
			use std::fmt::Write as _;
			let _ = write!(self.0, "{}={value:?} ", field.name());
		}
	}

	impl tracing::Subscriber for CapturedTracing {
		fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
			true
		}

		fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
			let mut text = self.text.lock();
			attributes.record(&mut TextVisitor(&mut text));
			tracing::span::Id::from_u64(self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
		}

		fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
			let mut text = self.text.lock();
			values.record(&mut TextVisitor(&mut text));
		}

		fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

		fn event(&self, event: &tracing::Event<'_>) {
			use std::fmt::Write as _;
			let mut text = self.text.lock();
			let _ = write!(text, "{} {} ", event.metadata().target(), event.metadata().name());
			event.record(&mut TextVisitor(&mut text));
		}

		fn enter(&self, _: &tracing::span::Id) {}

		fn exit(&self, _: &tracing::span::Id) {}
	}

	/// Captures tracing for the current thread until the guard drops. The
	/// runtime of a `#[tokio::test]` is single-threaded, so this covers the
	/// whole operation under test.
	fn capture_tracing() -> (Arc<Mutex<String>>, tracing::subscriber::DefaultGuard) {
		let text = Arc::new(Mutex::new(String::new()));
		let guard = tracing::subscriber::set_default(CapturedTracing {
			text: Arc::clone(&text),
			next: std::sync::atomic::AtomicU64::new(1),
		});
		// A probe proves the capture is live, so an empty capture means silence.
		tracing::info!("capture probe");
		assert!(text.lock().contains("capture probe"), "tracing capture is not live");
		(text, guard)
	}

	/// Every spelling of a sentinel a marker could hold: the value, its ends,
	/// its SHA-256 digest raw and in hex, and a digest prefix.
	fn sentinel_needles() -> Vec<(String, Vec<u8>)> {
		use sha2::Digest as _;
		let mut needles = Vec::new();
		for sentinel in [REFRESH_SENTINEL, ACCESS_SENTINEL] {
			let bytes = sentinel.as_bytes();
			let digest = sha2::Sha256::digest(bytes);
			let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
			needles.push((format!("{sentinel}"), bytes.to_vec()));
			needles.push((format!("first 8 bytes of {sentinel}"), bytes[..8].to_vec()));
			needles.push((format!("last 8 bytes of {sentinel}"), bytes[bytes.len() - 8..].to_vec()));
			needles.push((format!("raw SHA-256 of {sentinel}"), digest.to_vec()));
			needles.push((format!("raw SHA-256 prefix of {sentinel}"), digest[..8].to_vec()));
			needles.push((format!("hex SHA-256 of {sentinel}"), hex.to_lowercase().into_bytes()));
			needles
				.push((format!("upper hex SHA-256 of {sentinel}"), hex.to_uppercase().into_bytes()));
		}
		needles
	}

	fn assert_free_of_sentinels(label: &str, haystack: &[u8]) {
		for (name, needle) in sentinel_needles() {
			assert!(
				!haystack
					.windows(needle.len())
					.any(|window| window == needle.as_slice()),
				"{label} contains {name}"
			);
		}
	}

	/// Every row of `refresh_send_markers`, read from the file, one byte string
	/// per column. The column list is pinned, so a column added later fails
	/// here instead of escaping the scan.
	fn marker_table_cells(path: &std::path::Path) -> Vec<Vec<Vec<u8>>> {
		use rusqlite::types::ValueRef;
		let connection = rusqlite::Connection::open(path).expect("inspect store");
		let mut statement = connection
			.prepare("SELECT * FROM refresh_send_markers")
			.expect("prepare marker scan");
		let columns: Vec<String> = statement
			.column_names()
			.into_iter()
			.map(str::to_owned)
			.collect();
		assert_eq!(columns, MARKER_COLUMNS, "the marker table changed; review it for token material");
		statement
			.query_map([], |row| {
				(0..columns.len())
					.map(|index| {
						Ok(match row.get_ref(index)? {
							ValueRef::Null => Vec::new(),
							ValueRef::Integer(value) => value.to_string().into_bytes(),
							ValueRef::Real(value) => value.to_string().into_bytes(),
							ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.to_vec(),
						})
					})
					.collect::<rusqlite::Result<Vec<_>>>()
			})
			.expect("marker scan")
			.collect::<rusqlite::Result<Vec<_>>>()
			.expect("marker rows")
	}

	fn sentinel_tokens() -> OAuthTokenSet {
		OAuthTokenSet {
			access_token:      SecretString::from(ACCESS_SENTINEL.to_owned()),
			refresh_token:     Some(SecretString::from(REFRESH_SENTINEL.to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(1)),
			identity_response: SecretString::from("{}".to_owned()),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		}
	}

	fn sentinel_request(
		meta: &LeaseMeta,
		issued_at: SystemTime,
		freshness: &CredentialFreshness,
		requested_at: SystemTime,
	) -> RefreshRequest {
		RefreshRequest {
			account: meta.account.clone(),
			principal: meta.principal.clone(),
			rejected: CredentialFreshness {
				generation:  freshness.generation,
				issued_at:   Some(issued_at),
				expires_at:  freshness.expires_at,
				observed_at: requested_at,
			},
			requested_at,
		}
	}

	#[tokio::test]
	async fn refresh_marker_holds_no_token_material() {
		let (traced, _tracing) = capture_tracing();
		let directory = tempdir().expect("temporary directory");
		let path = directory.path().join("credentials.sqlite");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-sentinel-key"), [0x5c; 32]));
		let store = Arc::new(
			CredentialStore::open_with(path.clone(), keys, crate::auth::StoreOptions {
				refresh_send_marker: true,
			})
			.expect("credential store"),
		);
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("sentinel-account"),
			principal:  PrincipalId::from("sentinel-principal"),
			generation: 0,
			expires_at: None,
		};
		// The one send is ambiguous: the stub has the request, the caller gets a
		// transport failure. A second send would be counted and fail the test.
		let http = CountingHttp::scripted(vec![Err(OAuthTransportError)]);
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, sentinel_tokens(), &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		let coordinator = RefreshCoordinator::new("oauth-sentinel-owner", RefreshPolicy::default())
			.expect("coordinator");
		let requested_at = issued_at + Duration::from_secs(2);
		let attempt = || {
			engine.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
		};
		let first = attempt().await.expect_err("the ambiguous send fails");
		// The grant left through the stub exactly once, and it is the only place
		// the stored refresh token was sent.
		assert_eq!(http.count(), 1, "first attempt");
		{
			let seen = http.requests.lock();
			assert_eq!(seen[0].url, "https://auth.example/token");
			assert!(seen[0].body.contains(REFRESH_SENTINEL), "the grant carries the stored token");
			assert!(!seen[0].body.contains(ACCESS_SENTINEL), "a refresh grant has no access token");
		}
		let rows = marker_table_cells(&path);
		assert_eq!(rows.len(), 1, "the sent grant leaves one marker");
		let second = attempt().await.expect_err("the marker refuses the retry");
		assert!(
			matches!(
				&second,
				OAuthCredentialManagerError::Refresh(error)
					if matches!(
						error.kind,
						crate::account::RefreshErrorKind::OutcomeUnknown { generation }
							if generation == freshness.generation
					)
			),
			"{second:?}"
		);
		assert_eq!(http.count(), 1, "no request after the marker is in place");
		for (row, cells) in marker_table_cells(&path).iter().enumerate() {
			for (column, cell) in cells.iter().enumerate() {
				assert_free_of_sentinels(
					&format!("marker row {row} column {}", MARKER_COLUMNS[column]),
					cell,
				);
			}
		}
		for (label, text) in [
			("first error Display", format!("{first}")),
			("first error Debug", format!("{first:?}")),
			("second error Display", format!("{second}")),
			("second error Debug", format!("{second:?}")),
			("tracing output", traced.lock().clone()),
		] {
			assert_free_of_sentinels(label, text.as_bytes());
		}
	}

	#[tokio::test]
	async fn marker_refusal_sends_no_authenticated_request() {
		let (traced, _tracing) = capture_tracing();
		let directory = tempdir().expect("temporary directory");
		let path = directory.path().join("credentials.sqlite");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("oauth-refusal-key"), [0x3e; 32]));
		let store = Arc::new(
			CredentialStore::open_with(path.clone(), keys, crate::auth::StoreOptions {
				refresh_send_marker: true,
			})
			.expect("credential store"),
		);
		let issued_at = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
		let meta = LeaseMeta {
			account:    AccountId::from("refusal-account"),
			principal:  PrincipalId::from("refusal-principal"),
			generation: 0,
			expires_at: None,
		};
		// Nothing is scripted: every request the stub sees is counted and fails.
		let http = CountingHttp::scripted(Vec::new());
		let clock = TestClock(issued_at);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let freshness = engine
			.persist_login(&store, sentinel_tokens(), &meta, CredentialOrigin::Persistent, issued_at)
			.expect("persist login");
		// A peer process took the refresh lease, sent its grant and crashed. The
		// lease has lapsed by the time this process asks, and the marker remains.
		let peer = match store
			.try_acquire_refresh_lease(
				&meta.account,
				"crashed-peer-owner",
				issued_at + Duration::from_secs(1),
				Duration::from_secs(30),
				freshness.generation,
			)
			.expect("crashed peer lease")
		{
			crate::auth::store::RefreshAcquireOutcome::Acquired(lease) => lease,
			other => panic!("the peer acquires the lease: {other:?}"),
		};
		// The peer committed the dispatch boundary before its grant left.
		store
			.mark_refresh_dispatching(&peer, freshness.generation, issued_at + Duration::from_secs(1))
			.expect("peer dispatch commit");
		let before = marker_table_cells(&path);
		assert_eq!(before.len(), 1, "the peer's acquisition wrote the marker");
		assert_eq!(before[0][2], b"crashed-peer-owner");
		let coordinator = RefreshCoordinator::new("oauth-refusal-owner", RefreshPolicy::default())
			.expect("coordinator");
		let requested_at = issued_at + Duration::from_secs(120);
		let error = engine
			.refresh_persisted(
				&coordinator,
				store.clone(),
				client(),
				sentinel_request(&meta, issued_at, &freshness, requested_at),
				CredentialOrigin::Persistent,
			)
			.await
			.expect_err("an unresolved marker refuses the acquisition");
		assert!(
			matches!(
				&error,
				OAuthCredentialManagerError::Refresh(refusal)
					if matches!(
						refusal.kind,
						crate::account::RefreshErrorKind::OutcomeUnknown { generation }
							if generation == freshness.generation
					)
			),
			"{error:?}"
		);
		// Counted at the stub: no request of any kind, so none with credentials.
		assert_eq!(http.count(), 0, "the refusal sent a request");
		assert_eq!(marker_table_cells(&path), before, "the refusal changed the marker");
		for (label, text) in [
			("refusal Display", format!("{error}")),
			("refusal Debug", format!("{error:?}")),
			("tracing output", traced.lock().clone()),
		] {
			assert_free_of_sentinels(label, text.as_bytes());
		}
	}

	#[tokio::test]
	async fn principal_resolution_uses_only_catalog_selected_evidence() {
		let claim = "https://api.example/account";
		let claims = format!(
			r#"{{"{claim}":"claim-principal","https://api.openai.com/auth":{{"chatgpt_account_id":"nested-principal"}}}}"#
		);
		let payload = base64_url::encode_raw(claims.as_bytes()).into_string();
		let identity = format!(
			r#"{{"profile":{{"id":"response-principal"}},"id_token":"e30.{payload}.signature"}}"#,
		);
		let access_payload = base64_url::encode_raw(br#"{"sub":"access-principal"}"#).into_string();
		let tokens = OAuthTokenSet {
			access_token:      SecretString::from(format!("e30.{access_payload}.signature")),
			refresh_token:     Some(SecretString::from("refresh-secret".to_owned())),
			token_type:        "Bearer".into(),
			expires_in:        Some(Duration::from_secs(3600)),
			identity_response: SecretString::from(identity),
			project:           None,
			account_binding:   crate::auth::AccountBinding::Unbound,
		};
		let http = TestHttp(Mutex::new(VecDeque::from([OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    SecretString::from(r#"{"subject":"userinfo-principal"}"#.to_owned()),
		}])));
		assert_eq!(
			tokens
				.resolve_principal(
					&PrincipalResolution::TokenResponseField { pointer: "/profile/id".into() },
					&http,
				)
				.await
				.expect("token response principal")
				.as_str(),
			"response-principal",
		);
		assert_eq!(
			tokens
				.resolve_principal(&PrincipalResolution::IdTokenClaim { claim: claim.into() }, &http,)
				.await
				.expect("ID token principal")
				.as_str(),
			"claim-principal",
		);
		assert_eq!(
			tokens
				.resolve_principal(
					&PrincipalResolution::IdTokenClaim {
						claim: "/https:~1~1api.openai.com~1auth/chatgpt_account_id".into(),
					},
					&http,
				)
				.await
				.expect("nested ID token principal")
				.as_str(),
			"nested-principal",
		);
		assert_eq!(
			tokens
				.resolve_principal(
					&PrincipalResolution::AccessTokenClaims {
						claims: Box::new(["user_id".into(), "sub".into()]),
					},
					&http,
				)
				.await
				.expect("access token principal")
				.as_str(),
			"access-principal",
		);
		assert_eq!(
			tokens
				.resolve_principal(
					&PrincipalResolution::StaticLabel { label: "configured-principal".into() },
					&http,
				)
				.await
				.expect("static principal")
				.as_str(),
			"configured-principal",
		);
		assert_eq!(
			tokens
				.resolve_principal(
					&PrincipalResolution::UserinfoEndpoint {
						url:   "https://auth.example/userinfo".into(),
						field: "subject".into(),
					},
					&http,
				)
				.await
				.expect("userinfo principal")
				.as_str(),
			"userinfo-principal",
		);
		assert!(!format!("{tokens:?}").contains("access-secret"));
	}

	#[tokio::test]
	async fn device_code_expiry_clamps_sleep_and_is_authoritative_without_poll_cap() {
		let http = TestHttp(Mutex::new(VecDeque::new()));
		let clock = AdvancingClock(Mutex::new(SystemTime::UNIX_EPOCH));
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let (_events, driver, _cancellation) =
			default_login_channels(LoginSessionId::from("device-expiry"));
		let spec = OAuthDeviceSpec {
			client:                   client(),
			device_authorization_url: "https://auth.example/device".into(),
			default_interval:         Duration::from_secs(5),
			max_interval:             Duration::from_secs(10),
		};
		let pending = DevicePending {
			device_code: SecretString::from("device-secret"),
			interval:    Duration::from_secs(5),
			expires_at:  SystemTime::UNIX_EPOCH + Duration::from_secs(3),
			polls:       0,
			max_polls:   None,
		};
		assert!(matches!(
			engine.poll_device(&spec, pending, &driver).await,
			Err(OAuthError::PollingExhausted { polls: 0 })
		));
		assert_eq!(clock.now(), SystemTime::UNIX_EPOCH + Duration::from_secs(3));
	}

	#[tokio::test]
	async fn cancelled_device_poll_never_sends_a_request() {
		let http = TestHttp(Mutex::new(VecDeque::new()));
		let clock = TestClock(SystemTime::UNIX_EPOCH);
		let engine = OAuthEngine::with_entropy(&http, &clock, FixedEntropy);
		let (_, driver, cancellation) = default_login_channels(LoginSessionId::from("device"));
		cancellation.cancel();
		let spec = OAuthDeviceSpec {
			client:                   client(),
			device_authorization_url: "https://auth.example/device".into(),
			default_interval:         Duration::from_secs(1),
			max_interval:             Duration::from_secs(5),
		};
		let pending = DevicePending {
			device_code: SecretString::from("device-secret".to_owned()),
			interval:    Duration::from_secs(1),
			expires_at:  SystemTime::UNIX_EPOCH + Duration::from_secs(30),
			polls:       0,
			max_polls:   None,
		};
		assert!(matches!(
			engine.poll_device(&spec, pending, &driver).await,
			Err(OAuthError::Cancelled)
		));
	}
}

#[cfg(test)]
mod account_binding_tests {
	use omp_core::ExposeSecret as _;

	use super::*;

	fn push_field(output: &mut Vec<u8>, value: &[u8]) {
		output.extend_from_slice(&(value.len() as u32).to_be_bytes());
		output.extend_from_slice(value);
	}

	#[test]
	fn bundle_written_before_account_binding_decodes_unbound_and_reencodes_byte_for_byte() {
		// An ORCB1 bundle as every provider wrote it before S5. Non-Snowflake bundles
		// keep this format.
		let mut bytes = b"ORCB1".to_vec();
		push_field(&mut bytes, b"access-1");
		push_field(&mut bytes, b"refresh-1");
		push_field(&mut bytes, b"Bearer");
		bytes.extend_from_slice(&3600u64.to_be_bytes());
		let stored = SecretBox::new(Box::new(bytes.clone()));
		let bundle = StoredOAuthBundle::decode(&stored).expect("ORCB1 decodes");
		assert_eq!(bundle.account_binding(), &AccountBinding::Unbound);
		let reencoded = bundle.encode().expect("encodes");
		assert_eq!(reencoded.expose_secret(), &bytes);
	}

	#[test]
	fn account_bound_bundle_round_trips_its_origin_as_orcb2() {
		let origin = sf!("https://myorg-myaccount.snowflakecomputing.com");
		let bundle = StoredOAuthBundle {
			access_token:    SecretString::from("access-2".to_owned()),
			refresh_token:   Some(SecretString::from("refresh-2".to_owned())),
			token_type:      sf!("Bearer"),
			expires_in:      None,
			account_binding: AccountBinding::Origin(origin.clone()),
		};
		let encoded = bundle.encode().expect("encodes");
		assert!(encoded.expose_secret().starts_with(b"ORCB2"));
		let decoded = StoredOAuthBundle::decode(&encoded).expect("decodes");
		assert_eq!(decoded.account_binding(), &AccountBinding::Origin(origin));
	}
}
