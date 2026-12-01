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
		LoginDriver, OAuthClientSpec, OAuthClock, OAuthCustomDispatchError, OAuthCustomDispatcher,
		OAuthCustomHandler, OAuthCustomSpec, OAuthEngine, OAuthError, OAuthHttpClient, OAuthPkceSpec,
		OAuthRefreshFuture, OAuthTokenSet, PkceCompletion,
	},
	provider::snowflake::SnowflakeAccountConfig,
};

const REDIRECT_PARAMETER: &str = "redirect_uri";
const ACCOUNT_ENV: &str = "OMP_SNOWFLAKE_ACCOUNT";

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
		engine.complete_pkce(&pkce, pending, input).await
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

	fn refresh<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		refresh_token: SecretString,
	) -> OAuthRefreshFuture<'a> {
		Either::Right(
			async move {
				let account = self
					.account
					.as_ref()
					.ok_or(OAuthError::AccountNotConfigured)?;
				OAuthEngine::new(self.http.as_ref(), self.clock.as_ref())
					.refresh(&account_client(spec, account), refresh_token)
					.await
			}
			.boxed(),
		)
	}
}

pub(super) fn register(
	dispatcher: &mut OAuthCustomDispatcher,
	http: Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
) -> Result<(), OAuthCustomDispatchError> {
	register_with_account(dispatcher, http, clock, account_from_env())
}

/// An invalid value is refused at startup by the driver; here it leaves the
/// sign-in dormant.
fn account_from_env() -> Option<SnowflakeAccountConfig> {
	std::env::var(ACCOUNT_ENV)
		.ok()
		.and_then(|value| SnowflakeAccountConfig::new(&value).ok())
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
	use omp_core::ExposeSecret;
	use parking_lot::Mutex;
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
			let response =
				raw_callback(CALLBACK_PORT, &format!("/?code=browser-code&state={state}")).await;
			assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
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
			.refresh(
				&spec(&format!("http://127.0.0.1:{CALLBACK_PORT}/")),
				SecretString::from("refresh-1".to_owned()),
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
