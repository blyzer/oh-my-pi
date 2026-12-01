//! Snowflake Cortex sign-in (ADR 0059 S5): Snowflake OAuth for local
//! applications over PKCE on the loopback callback (port 54551), with a
//! paste-URL fallback and refresh through the account's own token endpoint.
//!
//! The account host is never a credential-bearing URL the user did not type:
//! it comes from `OMP_SNOWFLAKE_ACCOUNT` (ADR 0059 D2) and is validated
//! before any request is built. Without it the provider is dormant.

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use futures::FutureExt;
	use http::{HeaderMap, Method, header::CONTENT_TYPE};
	use omp_core::ExposeSecret;
	use parking_lot::Mutex;

	use super::super::super::*;
	use crate::{
		answer::{AuthResponse, AuthSession},
		auth::{
			HeaderPlacement, KeyPlacement, OAuthClientSpec, OAuthHttpRequest, OAuthHttpResponse,
			OAuthParameter, OAuthRefreshSpec, OAuthTransportError, default_login_channels,
		},
		id::LoginSessionId,
	};

	/// The loopback port Snowflake registers for local applications.
	const CALLBACK_PORT: u16 = 54551;
	const ACCOUNT_URL: &str = "https://myorg-myaccount.snowflakecomputing.com";

	struct RecordedRequest {
		method: Method,
		url:    url::Url,
		headers: HeaderMap,
		body:   Option<omp_core::SecretString>,
	}

	struct ScriptedHttp {
		responses: Mutex<std::collections::VecDeque<OAuthHttpResponse>>,
		requests:  Mutex<Vec<RecordedRequest>>,
	}

	impl ScriptedHttp {
		fn with(responses: Vec<OAuthHttpResponse>) -> Self {
			Self {
				responses: Mutex::new(responses.into()),
				requests:  Mutex::new(Vec::new()),
			}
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

	fn token_body(access: &str, refresh: Option<&str>) -> OAuthHttpResponse {
		let refresh = refresh
			.map(|value| format!(r#","refresh_token":"{value}""#))
			.unwrap_or_default();
		OAuthHttpResponse {
			status:  200,
			headers: HeaderMap::new(),
			body:    omp_core::SecretString::from(format!(
				r#"{{"access_token":"{access}"{refresh},"token_type":"Bearer","expires_in":3600}}"#
			)),
		}
	}

	/// The catalog row for Snowflake: no fixed host, account filled at login.
	fn spec(account_url: &str) -> OAuthCustomSpec {
		OAuthCustomSpec {
			client:        OAuthClientSpec {
				sources:      Vec::new(),
				client_id:    "LOCAL_APPLICATION".into(),
				refresh:      OAuthRefreshSpec::TokenEndpoint,
				token_url:    format!("{account_url}/oauth/token-request").into(),
				scopes:       vec!["refresh_token".into()],
				audience:     None,
				token_params: Vec::new(),
				placement:    KeyPlacement::Header(HeaderPlacement::bearer()),
			},
			authorize_url: format!("{account_url}/oauth/authorize").into(),
			exchange:      OAuthExchangeKind::SnowflakeOAuth,
			parameters:    vec![OAuthParameter {
				name:  "account_url".into(),
				value: account_url.into(),
			}],
			polling:       None,
		}
	}

	/// Reads the `state` parameter from the authorization URL the flow opened.
	async fn authorization_state(session: &AuthSession) -> String {
		let AuthEvent::OpenUrl { url, .. } = session
			.events
			.recv_async()
			.await
			.expect("authorization URL")
			.expect("authorization event")
		else {
			panic!("authorization URL expected")
		};
		url::Url::parse(&url)
			.expect("authorization URL parses")
			.query_pairs()
			.find(|(name, _)| name == "state")
			.expect("state parameter")
			.1
			.into_owned()
	}

	async fn raw_callback(port: u16, target: &str) -> String {
		use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
		let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
			.await
			.expect("connect callback");
		let request =
			format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
		stream.write_all(request.as_bytes()).await.expect("write callback");
		let mut response = Vec::new();
		stream.read_to_end(&mut response).await.expect("read callback response");
		String::from_utf8(response).expect("UTF-8 callback response")
	}

	// ---- Loopback callback on port 54551 --------------------------------------

	#[tokio::test]
	async fn loopback_callback_on_port_54551_exchanges_pkce_and_is_refreshable() {
		let http = Arc::new(ScriptedHttp::with(vec![token_body("access-s", Some("refresh-s"))]));
		let mut dispatcher = OAuthCustomDispatcher::new();
		register(&mut dispatcher, http.clone(), Arc::new(FixedClock)).expect("register");
		let spec = spec(ACCOUNT_URL);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-loopback"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let state = authorization_state(&session).await;
			let browser = raw_callback(
				CALLBACK_PORT,
				&format!("/?code=browser-code&state={state}"),
			);
			let response = browser.await;
			assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
		};
		let (tokens, ()) = tokio::join!(exchange, interaction);
		let tokens = tokens.expect("loopback exchange");
		assert!(tokens.is_refreshable());

		let requests = http.requests.lock();
		assert_eq!(requests.len(), 1);
		assert_eq!(requests[0].method, Method::POST);
		assert_eq!(
			requests[0].url.as_str(),
			"https://myorg-myaccount.snowflakecomputing.com/oauth/token-request"
		);
		assert_eq!(
			requests[0].headers.get(CONTENT_TYPE).expect("content type"),
			"application/x-www-form-urlencoded"
		);
		let body = requests[0].body.as_ref().expect("form body").expose_secret();
		let form: Vec<_> = url::form_urlencoded::parse(body.as_bytes())
			.into_owned()
			.collect();
		assert!(form.contains(&("grant_type".to_owned(), "authorization_code".to_owned())));
		assert!(form.contains(&("client_id".to_owned(), "LOCAL_APPLICATION".to_owned())));
		assert!(form.contains(&("code".to_owned(), "browser-code".to_owned())));
		assert!(form.iter().any(|(name, _)| name == "code_verifier"));
	}

	// ---- Refresh --------------------------------------------------------------

	#[tokio::test]
	async fn refresh_posts_refresh_grant_to_the_account_token_endpoint() {
		let http = Arc::new(ScriptedHttp::with(vec![token_body("access-2", Some("refresh-2"))]));
		let mut dispatcher = OAuthCustomDispatcher::new();
		register(&mut dispatcher, http.clone(), Arc::new(FixedClock)).expect("register");
		let spec = spec(ACCOUNT_URL);
		let refreshed = dispatcher
			.refresh(&spec, omp_core::SecretString::from("refresh-1".to_owned()))
			.await
			.expect("refresh");
		assert!(refreshed.is_refreshable());

		let requests = http.requests.lock();
		assert_eq!(requests.len(), 1);
		assert_eq!(
			requests[0].url.as_str(),
			"https://myorg-myaccount.snowflakecomputing.com/oauth/token-request"
		);
		let body = requests[0].body.as_ref().expect("form body").expose_secret();
		let form: Vec<_> = url::form_urlencoded::parse(body.as_bytes())
			.into_owned()
			.collect();
		assert!(form.contains(&("grant_type".to_owned(), "refresh_token".to_owned())));
		assert!(form.contains(&("refresh_token".to_owned(), "refresh-1".to_owned())));
	}

	// ---- Paste-code fallback ----------------------------------------------------

	#[tokio::test]
	async fn pasted_callback_url_completes_when_no_loopback_listener_can_bind() {
		// Hold the port so the loopback bind fails and the flow degrades to paste.
		let _holder = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, CALLBACK_PORT));
		let http = Arc::new(ScriptedHttp::with(vec![token_body("access-p", Some("refresh-p"))]));
		let mut dispatcher = OAuthCustomDispatcher::new();
		register(&mut dispatcher, http.clone(), Arc::new(FixedClock)).expect("register");
		let spec = spec(ACCOUNT_URL);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-paste"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let state = authorization_state(&session).await;
			session
				.responses
				.send_async(AuthResponse {
					session: session.id.clone(),
					input:   AuthInput::CallbackUrl(omp_core::SecretString::from(format!(
						"http://127.0.0.1:{CALLBACK_PORT}/?code=pasted-code&state={state}"
					))),
				})
				.await
				.expect("paste response");
		};
		let (tokens, ()) = tokio::join!(exchange, interaction);
		assert!(tokens.expect("paste exchange").is_refreshable());
	}

	#[tokio::test]
	async fn pasted_callback_with_a_foreign_state_is_refused_before_http() {
		let http = Arc::new(ScriptedHttp::with(Vec::new()));
		let mut dispatcher = OAuthCustomDispatcher::new();
		register(&mut dispatcher, http.clone(), Arc::new(FixedClock)).expect("register");
		let spec = spec(ACCOUNT_URL);
		let (session, driver, _) = default_login_channels(LoginSessionId::from("snowflake-state"));

		let exchange = dispatcher.exchange(&spec, &driver);
		let interaction = async {
			let _state = authorization_state(&session).await;
			session
				.responses
				.send_async(AuthResponse {
					session: session.id.clone(),
					input:   AuthInput::CallbackUrl(omp_core::SecretString::from(
						"http://127.0.0.1:54551/?code=x&state=wrong".to_owned(),
					)),
				})
				.await
				.expect("paste response");
		};
		let (result, ()) = tokio::join!(exchange, interaction);
		assert!(matches!(
			result,
			Err(OAuthCustomDispatchError::Protocol(OAuthError::StateMismatch))
		));
		assert!(http.requests.lock().is_empty());
	}

	// ---- Account validation (ADR 0059 D2) ---------------------------------------

	#[test]
	fn account_accepts_identifier_and_https_url_and_refuses_the_rest() {
		assert_eq!(
			SnowflakeAccountConfig::new("myorg-myaccount").expect("identifier").account_url(),
			"https://myorg-myaccount.snowflakecomputing.com"
		);
		assert_eq!(
			SnowflakeAccountConfig::new("https://myorg-myaccount.snowflakecomputing.com")
				.expect("https url")
				.account_url(),
			"https://myorg-myaccount.snowflakecomputing.com"
		);
		for bad in [
			"",
			"   ",
			"http://myorg-myaccount.snowflakecomputing.com",
			"myorg/myaccount",
			"myorg myaccount",
			"myorg\\myaccount",
			"https://evil.example",
			"https://myorg.snowflakecomputing.cn",
		] {
			assert!(SnowflakeAccountConfig::new(bad).is_err(), "{bad:?} must be refused");
		}
	}

	// ---- Dormancy and per-model routing -----------------------------------------

	#[test]
	fn without_an_account_the_snowflake_route_is_dormant_and_never_sends_a_placeholder() {
		let catalog = omp_catalog::Catalog::embedded();
		let route = catalog
			.routes()
			.iter()
			.find(|route| route.provider.as_str() == "snowflake")
			.expect("Snowflake catalog route");
		assert!(route.endpoint.base_url.as_str().contains("snowflake-account.invalid"));
		let error = snowflake_effective_base(route, None)
			.expect_err("unconfigured account must refuse the call");
		assert_eq!(error, "snowflake-account-not-configured");
	}

	#[test]
	fn per_model_api_routes_anthropic_and_openai_wires_under_the_account() {
		let catalog = omp_catalog::Catalog::embedded();
		let config = SnowflakeAccountConfig::new("myorg-myaccount").expect("valid");
		let anthropic = catalog
			.models()
			.iter()
			.find(|model| model.key.as_str() == "snowflake/claude-opus-5-5")
			.expect("Snowflake Claude model");
		let openai = catalog
			.models()
			.iter()
			.find(|model| model.key.as_str() == "snowflake/openai-gpt-5.1")
			.expect("Snowflake GPT model");

		let anthropic_route = catalog
			.routes()
			.iter()
			.find(|route| anthropic.routes.contains(&route.id))
			.expect("Anthropic route");
		assert_eq!(anthropic_route.codec.as_str(), "anthropic");
		assert_eq!(
			snowflake_effective_base(anthropic_route, Some(&config)).expect("anthropic base"),
			"https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex"
		);

		let openai_route = catalog
			.routes()
			.iter()
			.find(|route| openai.routes.contains(&route.id))
			.expect("OpenAI route");
		assert_eq!(openai_route.codec.as_str(), "openai-chat");
		assert_eq!(
			snowflake_effective_base(openai_route, Some(&config)).expect("openai base"),
			"https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex/v1"
		);
	}
}
