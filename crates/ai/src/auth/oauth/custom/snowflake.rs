//! Snowflake Cortex sign-in (ADR 0059 S5): Snowflake OAuth for local
//! applications over PKCE. The loopback redirect is the catalog row's
//! `redirect_uri` (port 54551). When the listener cannot bind, the flow
//! degrades to a pasted callback URL. Refresh goes to the account's token
//! endpoint.
//!
//! The account host comes from `OMP_SNOWFLAKE_ACCOUNT` (ADR 0059 D2). Without
//! it the sign-in refuses before any request, so the provider stays dormant.

use std::sync::Arc;

use futures::{
	FutureExt,
	future::{BoxFuture, Either},
};
use omp_catalog::provider::OAuthExchangeKind;
use omp_core::{SecretString, Str};

use crate::{
	auth::{
		AccountBinding, LoginDriver, OAuthClientSpec, OAuthClock, OAuthCustomDispatchError,
		OAuthCustomDispatcher, OAuthCustomHandler, OAuthCustomSpec, OAuthEngine, OAuthError,
		OAuthHttpClient, OAuthPkceSpec, OAuthRefreshFuture, OAuthTokenSet, PkceCompletion,
	},
	provider::snowflake::SnowflakeAccountConfig,
};

const REDIRECT_PARAMETER: &str = "redirect_uri";
struct SnowflakeHandler {
	http:    Arc<dyn OAuthHttpClient>,
	clock:   Arc<dyn OAuthClock>,
	account: Option<SnowflakeAccountConfig>,
}

impl SnowflakeHandler {
	async fn run(
		&self,
		spec: &OAuthCustomSpec,
		driver: &LoginDriver,
	) -> Result<OAuthTokenSet, OAuthError> {
		let account = self
			.account
			.as_ref()
			.ok_or(OAuthError::AccountNotConfigured)?;
		let pkce = pkce_spec(spec, account)?;
		let engine = OAuthEngine::new(self.http.as_ref(), self.clock.as_ref());
		let mut pending = engine.begin_pkce(&pkce, driver).await?;
		let input = engine.receive_pkce_input(&mut pending, driver).await?;
		let mut tokens = engine.complete_pkce(&pkce, pending, input).await?;
		// The grant belongs to the account it was exchanged against (ADR 0059 S5).
		tokens.set_account_binding(Str::from(account.account_url().to_owned()));
		Ok(tokens)
	}
}

/// The client spec with the account's own token endpoint, never the catalog
/// placeholder.
fn account_client(spec: &OAuthCustomSpec, account: &SnowflakeAccountConfig) -> OAuthClientSpec {
	let mut client = spec.client.clone();
	client.token_url = Str::new(format!("{}/oauth/token-request", account.account_url()));
	client
}

fn pkce_spec(
	spec: &OAuthCustomSpec,
	account: &SnowflakeAccountConfig,
) -> Result<OAuthPkceSpec, OAuthError> {
	let redirect_uri = spec
		.parameters
		.iter()
		.find(|parameter| parameter.name == REDIRECT_PARAMETER)
		.map(|parameter| parameter.value.clone())
		.filter(|value| !value.is_empty())
		.ok_or(OAuthError::InvalidUrl)?;
	let authorize_params = spec
		.parameters
		.iter()
		.filter(|parameter| parameter.name != REDIRECT_PARAMETER)
		.cloned()
		.collect();
	Ok(OAuthPkceSpec {
		client: account_client(spec, account),
		authorize_url: Str::new(format!("{}/oauth/authorize", account.account_url())),
		redirect_uri,
		completion: PkceCompletion::CallbackUrl,
		authorize_params,
	})
}

impl OAuthCustomHandler for SnowflakeHandler {
	fn exchange_kind(&self) -> OAuthExchangeKind {
		OAuthExchangeKind::SnowflakeOauth
	}

	fn exchange<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		driver: &'a LoginDriver,
	) -> BoxFuture<'a, Result<OAuthTokenSet, OAuthError>> {
		async move { self.run(spec, driver).await }.boxed()
	}

	/// A refresh with no recorded account is refused: nothing is sent (ADR 0059
	/// S5).
	fn refresh<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		refresh_token: SecretString,
	) -> OAuthRefreshFuture<'a> {
		self.refresh_bound(spec, refresh_token, AccountBinding::Unbound)
	}

	fn refresh_bound<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		refresh_token: SecretString,
		binding: AccountBinding,
	) -> OAuthRefreshFuture<'a> {
		Either::Right(
			async move {
				let account = self
					.account
					.as_ref()
					.ok_or(OAuthError::AccountNotConfigured)?;
				// The refresh token leaves only for the account it was issued for (ADR 0059
				// S5).
				match &binding {
					AccountBinding::Unbound => return Err(OAuthError::AccountBindingMissing),
					AccountBinding::Origin(origin) if origin.as_str() != account.account_url() => {
						return Err(OAuthError::AccountBindingMismatch);
					},
					AccountBinding::Origin(_) => {},
				}
				let mut tokens = OAuthEngine::new(self.http.as_ref(), self.clock.as_ref())
					.refresh(&account_client(spec, account), refresh_token)
					.await?;
				tokens.set_account_binding(Str::from(account.account_url().to_owned()));
				Ok(tokens)
			}
			.boxed(),
		)
	}
}

pub(super) fn register(
	dispatcher: &mut OAuthCustomDispatcher,
	http: Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
	account: Option<SnowflakeAccountConfig>,
) -> Result<(), OAuthCustomDispatchError> {
	register_with_account(dispatcher, http, clock, account)
}
fn register_with_account(
	dispatcher: &mut OAuthCustomDispatcher,
	http: Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
	account: Option<SnowflakeAccountConfig>,
) -> Result<(), OAuthCustomDispatchError> {
	dispatcher.register(Arc::new(SnowflakeHandler { http, clock, account }))
}

#[cfg(test)]
mod tests {
	use std::{
		collections::VecDeque,
		net::{Ipv4Addr, TcpListener as StdTcpListener},
	};

	use http::{HeaderMap, Method, header::CONTENT_TYPE};
	use omp_catalog::provider::PrincipalResolution;
	use omp_core::ExposeSecret;
	use parking_lot::Mutex;
	use sha2::{Digest as _, Sha256};
	use tokio::{
		io::{AsyncReadExt as _, AsyncWriteExt as _},
		net::TcpStream,
	};
	use url::Url;

	use super::*;
	use crate::{
		answer::{AuthEvent, AuthResponse, AuthSession},
		auth::{
			HeaderPlacement, KeyPlacement, OAuthHttpRequest, OAuthHttpResponse, OAuthParameter,
			OAuthRefreshSpec, OAuthTransportError, default_login_channels,
		},
		call::AuthInput,
		id::LoginSessionId,
	};

	/// The loopback port Snowflake registers for local applications.
	const CALLBACK_PORT: u16 = 54551;
	const ACCOUNT: &str = "myorg-myaccount";
	const ACCOUNT_ORIGIN: &str = "https://myorg-myaccount.snowflakecomputing.com";

	struct RecordedRequest {
		method:  Method,
		url:     Url,
		headers: HeaderMap,
		body:    Option<SecretString>,
	}

	struct ScriptedHttp {
		responses: Mutex<VecDeque<OAuthHttpResponse>>,
		requests:  Mutex<Vec<RecordedRequest>>,
	}

	impl ScriptedHttp {
		fn new(responses: Vec<OAuthHttpResponse>) -> Self {
			Self { responses: Mutex::new(responses.into()), requests: Mutex::new(Vec::new()) }
		}
	}

	impl OAuthHttpClient for ScriptedHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (method, url, headers, body) = request.into_parts();
			self
				.requests
				.lock()
				.push(RecordedRequest { method, url, headers, body });
			let response = self
				.responses
				.lock()
				.pop_front()
				.expect("scripted token response");
			async move { Ok(response) }.boxed()
		}
	}

	struct FixedClock;

	impl OAuthClock for FixedClock {
		fn now(&self) -> std::time::SystemTime {
			std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000)
		}

		fn sleep(&self, _duration: std::time::Duration) -> BoxFuture<'_, ()> {
			async {}.boxed()
		}
	}

	fn account() -> SnowflakeAccountConfig {
		SnowflakeAccountConfig::new(ACCOUNT).expect("valid account")
	}

	fn token_response(access: &str, refresh: Option<&str>) -> OAuthHttpResponse {
		let refresh = refresh
			.map(|value| format!(",\"refresh_token\":\"{value}\""))
			.unwrap_or_default();
		OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    SecretString::from(format!(
				"{{\"access_token\":\"{access}\"{refresh},\"token_type\":\"Bearer\",\"expires_in\":\
				 3600}}"
			)),
		}
	}

	/// The catalog row: placeholder endpoints, and the redirect as a parameter.
	fn spec(redirect_uri: &str) -> OAuthCustomSpec {
		OAuthCustomSpec {
			client:        OAuthClientSpec {
				sources:      Vec::new(),
				client_id:    "LOCAL_APPLICATION".into(),
				refresh:      OAuthRefreshSpec::TokenEndpoint,
				token_url:    "https://snowflake-account.invalid/oauth/token-request".into(),
				scopes:       vec!["refresh_token".into()],
				audience:     None,
				token_params: Vec::new(),
				placement:    KeyPlacement::Header(HeaderPlacement::bearer()),
			},
			authorize_url: "https://snowflake-account.invalid/oauth/authorize".into(),
			exchange:      OAuthExchangeKind::SnowflakeOauth,
			parameters:    vec![OAuthParameter {
				name:  REDIRECT_PARAMETER.into(),
				value: redirect_uri.into(),
			}],
			polling:       None,
		}
	}

	fn dispatcher(
		http: Arc<ScriptedHttp>,
		account: Option<SnowflakeAccountConfig>,
	) -> OAuthCustomDispatcher {
		let mut dispatcher = OAuthCustomDispatcher::new();
		register_with_account(&mut dispatcher, http, Arc::new(FixedClock), account)
			.expect("register");
		dispatcher
	}

	fn form(body: Option<&SecretString>) -> Vec<(String, String)> {
		let body = body.expect("form body").expose_secret();
		url::form_urlencoded::parse(body.as_bytes())
			.into_owned()
			.collect()
	}

	async fn authorization_url(session: &AuthSession) -> Url {
		let AuthEvent::OpenUrl { url, .. } = session
			.events
			.recv_async()
			.await
			.expect("authorization URL")
			.expect("authorization event")
		else {
			panic!("authorization URL expected")
		};
		Url::parse(&url).expect("authorization URL parses")
	}

	fn state_of(url: &Url) -> String {
		url.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state parameter")
			.1
			.into_owned()
	}

	async fn raw_callback(port: u16, target: &str) -> String {
		let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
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

	#[tokio::test]
	async fn loopback_callback_on_port_54551_exchanges_pkce_and_is_refreshable() {
		let http = Arc::new(ScriptedHttp::new(vec![token_response("access-s", Some("refresh-s"))]));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let spec = spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/"));
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-loopback"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let url = authorization_url(&session).await;
			let state = state_of(&url);
			if port_is_free(CALLBACK_PORT) {
				let response =
					raw_callback(CALLBACK_PORT, &format!("/?code=browser-code&state={state}")).await;
				assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
			} else {
				// Another process holds 54551: the flow degrades to the pasted callback.
				paste_callback(&session, CALLBACK_PORT, &state, "browser-code").await;
			}
			url
		};
		let (tokens, url) = tokio::join!(exchange, interaction);
		let tokens = tokens.expect("loopback exchange");
		assert!(tokens.is_refreshable());
		assert!(
			url.as_str()
				.starts_with(&format!("{ACCOUNT_ORIGIN}/oauth/authorize?"))
		);

		let requests = http.requests.lock();
		assert_eq!(requests.len(), 1);
		assert_eq!(requests[0].method, Method::POST);
		assert_eq!(requests[0].url.as_str(), format!("{ACCOUNT_ORIGIN}/oauth/token-request"));
		assert_eq!(
			requests[0].headers.get(CONTENT_TYPE).expect("content type"),
			"application/x-www-form-urlencoded"
		);
		let form = form(requests[0].body.as_ref());
		assert!(form.contains(&("grant_type".to_owned(), "authorization_code".to_owned())));
		assert!(form.contains(&("client_id".to_owned(), "LOCAL_APPLICATION".to_owned())));
		assert!(form.contains(&("code".to_owned(), "browser-code".to_owned())));
		assert!(
			form.contains(&("redirect_uri".to_owned(), format!("http://127.0.0.1:{CALLBACK_PORT}/")))
		);
		assert!(form.iter().any(|(name, _)| name == "code_verifier"));
	}

	#[tokio::test]
	async fn refresh_posts_the_refresh_grant_to_the_account_token_endpoint() {
		let http = Arc::new(ScriptedHttp::new(vec![token_response("access-2", Some("refresh-2"))]));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let refreshed = dispatcher
			.refresh_bound(
				&spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/")),
				SecretString::from("refresh-1".to_owned()),
				crate::auth::AccountBinding::Origin(Str::from(ACCOUNT_ORIGIN.to_owned())),
			)
			.await
			.expect("refresh");
		assert!(refreshed.is_refreshable());

		let requests = http.requests.lock();
		assert_eq!(requests.len(), 1);
		assert_eq!(requests[0].url.as_str(), format!("{ACCOUNT_ORIGIN}/oauth/token-request"));
		let form = form(requests[0].body.as_ref());
		assert!(form.contains(&("grant_type".to_owned(), "refresh_token".to_owned())));
		assert!(form.contains(&("refresh_token".to_owned(), "refresh-1".to_owned())));
		assert!(form.contains(&("client_id".to_owned(), "LOCAL_APPLICATION".to_owned())));
	}

	#[tokio::test]
	async fn pasted_callback_url_completes_when_the_loopback_listener_cannot_bind() {
		// Holding the port makes the loopback bind fail, so the flow degrades to paste.
		let holder = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
		let port = holder.local_addr().expect("local address").port();
		let http = Arc::new(ScriptedHttp::new(vec![token_response("access-p", Some("refresh-p"))]));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let spec = spec(&format!("http://127.0.0.1:{port}/"));
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-paste"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let state = state_of(&authorization_url(&session).await);
			session
				.responses
				.send_async(AuthResponse {
					session: session.id.clone(),
					input:   AuthInput::CallbackUrl(SecretString::from(format!(
						"http://127.0.0.1:{port}/?code=pasted-code&state={state}"
					))),
				})
				.await
				.expect("paste response");
		};
		let (tokens, ()) = tokio::join!(exchange, interaction);
		assert!(tokens.expect("paste exchange").is_refreshable());
		assert_eq!(http.requests.lock().len(), 1);
		drop(holder);
	}

	#[tokio::test]
	async fn pasted_callback_with_a_foreign_state_is_refused_before_any_request() {
		let holder = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
		let port = holder.local_addr().expect("local address").port();
		let http = Arc::new(ScriptedHttp::new(Vec::new()));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let spec = spec(&format!("http://127.0.0.1:{port}/"));
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-state"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let _ = authorization_url(&session).await;
			session
				.responses
				.send_async(AuthResponse {
					session: session.id.clone(),
					input:   AuthInput::CallbackUrl(SecretString::from(format!(
						"http://127.0.0.1:{port}/?code=x&state=foreign"
					))),
				})
				.await
				.expect("paste response");
		};
		let (result, ()) = tokio::join!(exchange, interaction);
		assert!(matches!(result, Err(OAuthCustomDispatchError::Protocol(OAuthError::StateMismatch))));
		assert!(http.requests.lock().is_empty());
		drop(holder);
	}

	/// Reports whether the loopback port can be bound right now.
	fn port_is_free(port: u16) -> bool {
		StdTcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
	}

	/// Answers the authorization prompt by pasting the callback URL.
	async fn paste_callback(session: &AuthSession, port: u16, state: &str, code: &str) {
		session
			.responses
			.send_async(AuthResponse {
				session: session.id.clone(),
				input:   AuthInput::CallbackUrl(SecretString::from(format!(
					"http://127.0.0.1:{port}/?code={code}&state={state}"
				))),
			})
			.await
			.expect("paste response");
	}

	/// One complete sign-in through the paste fallback, with the port held so
	/// the loopback cannot bind.
	async fn paste_sign_in(
		http: Arc<ScriptedHttp>,
		account: Option<SnowflakeAccountConfig>,
		session_id: &'static str,
	) -> Result<OAuthTokenSet, OAuthCustomDispatchError> {
		let holder = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
		let port = holder.local_addr().expect("local address").port();
		let dispatcher = dispatcher(http, account);
		let spec = spec(&format!("http://127.0.0.1:{port}/"));
		let (session, driver, _) = default_login_channels(LoginSessionId::from(session_id));
		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let state = state_of(&authorization_url(&session).await);
			paste_callback(&session, port, &state, "pasted-code").await;
		};
		let (tokens, ()) = tokio::join!(exchange, interaction);
		drop(holder);
		tokens
	}

	/// RFC 4648 base64url without padding, written out so the test does not
	/// reuse the code under test.
	fn base64_url_no_pad(bytes: &[u8]) -> String {
		const ALPHABET: &[u8; 64] =
			b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
		let mut out = String::new();
		for chunk in bytes.chunks(3) {
			let word = (u32::from(chunk[0]) << 16)
				| (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
				| u32::from(*chunk.get(2).unwrap_or(&0));
			for index in 0..=chunk.len() {
				out.push(char::from(ALPHABET[((word >> (18 - 6 * index)) & 63) as usize]));
			}
		}
		out
	}

	#[tokio::test]
	async fn authorization_request_carries_pkce_s256_scope_and_client_id() {
		let http = Arc::new(ScriptedHttp::new(vec![token_response("access-k", Some("refresh-k"))]));
		let holder = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
		let port = holder.local_addr().expect("local address").port();
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let spec = spec(&format!("http://127.0.0.1:{port}/"));
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-pkce"));
		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let url = authorization_url(&session).await;
			paste_callback(&session, port, &state_of(&url), "pkce-code").await;
			url
		};
		let (tokens, url) = tokio::join!(exchange, interaction);
		tokens.expect("exchange");
		drop(holder);
		let query: std::collections::HashMap<String, String> =
			url.query_pairs().into_owned().collect();
		assert_eq!(query.get("client_id").map(String::as_str), Some("LOCAL_APPLICATION"));
		assert_eq!(query.get("scope").map(String::as_str), Some("refresh_token"));
		assert_eq!(query.get("code_challenge_method").map(String::as_str), Some("S256"));
		let requests = http.requests.lock();
		let form = form(requests[0].body.as_ref());
		let verifier = form
			.iter()
			.find(|(name, _)| name == "code_verifier")
			.map(|(_, value)| value.as_str())
			.expect("code_verifier in the token request");
		let challenge = base64_url_no_pad(&Sha256::digest(verifier.as_bytes()));
		assert_eq!(query.get("code_challenge").map(String::as_str), Some(challenge.as_str()));
	}

	#[tokio::test]
	async fn sign_in_binds_the_token_set_to_the_validated_account() {
		let http = Arc::new(ScriptedHttp::new(vec![token_response("access-b", Some("refresh-b"))]));
		let tokens = paste_sign_in(http.clone(), Some(account()), "snowflake-bind")
			.await
			.expect("sign-in");
		assert_eq!(
			tokens.account_binding(),
			&crate::auth::AccountBinding::Origin(Str::from(ACCOUNT_ORIGIN.to_owned()))
		);
		let principal = tokens
			.resolve_principal(&PrincipalResolution::BoundAccount, http.as_ref())
			.await
			.expect("principal");
		assert_eq!(principal.as_str(), "myorg-myaccount.snowflakecomputing.com");
	}

	#[tokio::test]
	async fn two_snowflake_accounts_resolve_to_distinct_principals() {
		let http = Arc::new(ScriptedHttp::new(vec![
			token_response("access-1", Some("refresh-1")),
			token_response("access-2", Some("refresh-2")),
		]));
		let first = paste_sign_in(http.clone(), Some(account()), "snowflake-one")
			.await
			.expect("first sign-in");
		let other = SnowflakeAccountConfig::new("otherorg-otheraccount").expect("valid account");
		let second = paste_sign_in(http.clone(), Some(other), "snowflake-two")
			.await
			.expect("second sign-in");
		let first = first
			.resolve_principal(&PrincipalResolution::BoundAccount, http.as_ref())
			.await
			.expect("first principal");
		let second = second
			.resolve_principal(&PrincipalResolution::BoundAccount, http.as_ref())
			.await
			.expect("second principal");
		assert_ne!(first.as_str(), second.as_str());
	}

	#[tokio::test]
	async fn refresh_with_a_different_env_account_sends_no_request() {
		let http = Arc::new(ScriptedHttp::new(Vec::new()));
		let other = SnowflakeAccountConfig::new("otherorg-otheraccount").expect("valid account");
		let dispatcher = dispatcher(http.clone(), Some(other));
		let refused = dispatcher
			.refresh_bound(
				&spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/")),
				SecretString::from("refresh-old".to_owned()),
				crate::auth::AccountBinding::Origin(Str::from(ACCOUNT_ORIGIN.to_owned())),
			)
			.await;
		assert!(matches!(refused, Err(OAuthError::AccountBindingMismatch)), "{refused:?}");
		assert!(
			http.requests.lock().is_empty(),
			"a refresh token must not leave for another account"
		);
	}

	#[tokio::test]
	async fn refresh_of_a_credential_without_an_account_binding_sends_no_request() {
		let http = Arc::new(ScriptedHttp::new(Vec::new()));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let refused = dispatcher
			.refresh_bound(
				&spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/")),
				SecretString::from("refresh-legacy".to_owned()),
				crate::auth::AccountBinding::Unbound,
			)
			.await;
		assert!(matches!(refused, Err(OAuthError::AccountBindingMissing)), "{refused:?}");
		assert!(http.requests.lock().is_empty());
	}

	#[tokio::test]
	async fn refresh_rejected_when_snowflake_revokes_the_grant_is_terminal() {
		let http = Arc::new(ScriptedHttp::new(vec![OAuthHttpResponse {
			status:  400,
			headers: HeaderMap::new(),
			body:    SecretString::from("{\"error\":\"invalid_grant\"}".to_owned()),
		}]));
		let dispatcher = dispatcher(http.clone(), Some(account()));
		let refused = dispatcher
			.refresh_bound(
				&spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/")),
				SecretString::from("refresh-revoked".to_owned()),
				crate::auth::AccountBinding::Origin(Str::from(ACCOUNT_ORIGIN.to_owned())),
			)
			.await;
		assert!(matches!(refused, Err(OAuthError::RefreshRejected { .. })), "{refused:?}");
		assert_eq!(http.requests.lock().len(), 1);
	}

	#[tokio::test]
	async fn without_an_account_the_sign_in_refuses_before_any_request() {
		let http = Arc::new(ScriptedHttp::new(Vec::new()));
		let dispatcher = dispatcher(http.clone(), None);
		let spec = spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/"));
		let (_session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-dormant"));

		assert!(matches!(
			dispatcher.exchange(&spec, &driver).await,
			Err(OAuthCustomDispatchError::Protocol(OAuthError::AccountNotConfigured))
		));
		assert!(matches!(
			dispatcher
				.refresh(&spec, SecretString::from("refresh".to_owned()))
				.await,
			Err(OAuthError::AccountNotConfigured)
		));
		assert!(http.requests.lock().is_empty());
	}
}
