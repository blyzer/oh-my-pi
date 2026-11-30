//! Muse Code sign-in: Meta's RFC 8628 device login (every request carries the
//! catalog's API version header), then a Muse Code API key minted with the
//! account token. Only the minted key is stored; the account token is dropped.

use std::{sync::Arc, time::Duration};

use futures::{FutureExt as _, future::BoxFuture};
use http::{
	HeaderMap, HeaderName, HeaderValue, Method,
	header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
};
use omp_catalog::provider::OAuthExchangeKind;
use omp_core::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zeroize::Zeroizing;

use super::{
	super::{
		OAuthClock, OAuthCustomDispatchError, OAuthCustomDispatcher, OAuthCustomHandler, OAuthEngine,
		OAuthError, OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse, OAuthProviderCode,
		OAuthTokenSet, OAuthTransportError, provider_error,
	},
	openrouter::token_set,
};
use crate::auth::{LoginDriver, OAuthCustomSpec, OAuthDeviceSpec};

pub(super) fn register(
	dispatcher: &mut OAuthCustomDispatcher,
	http: Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
) -> Result<(), OAuthCustomDispatchError> {
	dispatcher.register(Arc::new(MuseCodeHandler { http, clock }))
}

struct MuseCodeHandler {
	http:  Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
}

const KEY_URL: &str = "key_url";
const API_VERSION: &str = "api_version";
const API_VERSION_HEADER: HeaderName = HeaderName::from_static("x-api-version");
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_MAX_INTERVAL: Duration = Duration::from_secs(60);
const DEFAULT_MAX_POLLS: u16 = 200;
/// Longest device-code lifetime honoured, whatever `expires_in` Meta returns.
const MAX_DEVICE_LIFETIME: Duration = Duration::from_mins(15);

impl OAuthCustomHandler for MuseCodeHandler {
	fn exchange_kind(&self) -> OAuthExchangeKind {
		OAuthExchangeKind::MuseCodeApiKey
	}

	fn exchange<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		driver: &'a LoginDriver,
	) -> BoxFuture<'a, Result<OAuthTokenSet, OAuthError>> {
		async move {
			let key_url = parameter(spec, KEY_URL)?;
			let version = HeaderValue::from_str(parameter(spec, API_VERSION)?)
				.map_err(|_| OAuthError::MalformedResponse)?;
			let http = VersionedHttp { inner: self.http.clone(), version };
			let (max_polls, default_interval, max_interval) = spec.polling.map_or(
				(DEFAULT_MAX_POLLS, DEFAULT_INTERVAL, DEFAULT_MAX_INTERVAL),
				|polling| {
					(
						polling.max_polls.unwrap_or(DEFAULT_MAX_POLLS),
						polling.default_interval,
						polling.max_interval,
					)
				},
			);
			let device = OAuthDeviceSpec {
				client: spec.client.clone(),
				device_authorization_url: spec.authorize_url.clone(),
				default_interval,
				max_interval,
			};
			let engine = OAuthEngine::new(&http, &*self.clock);
			let latest = self
				.clock
				.now()
				.checked_add(MAX_DEVICE_LIFETIME)
				.ok_or(OAuthError::InvalidExpiry)?;
			let pending = engine
				.begin_device(&device, driver)
				.await?
				.bounded(max_polls, latest);
			let account = engine.poll_device(&device, pending, driver).await?;
			driver.check_cancelled()?;
			let key = mint(&http, key_url, &account.access_token).await?;
			Ok(token_set(key))
		}
		.boxed()
	}
}

/// Adds the catalog's `x-api-version` header (and a JSON `Accept`) to every
/// sign-in request, which Meta's device and key endpoints expect.
struct VersionedHttp {
	inner:   Arc<dyn OAuthHttpClient>,
	version: HeaderValue,
}

impl OAuthHttpClient for VersionedHttp {
	fn execute(
		&self,
		request: OAuthHttpRequest,
	) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
		let (method, url, mut headers, body) = request.into_parts();
		headers.insert(API_VERSION_HEADER, self.version.clone());
		headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
		match OAuthHttpRequest::new(method, url.as_str(), headers, body) {
			Ok(request) => self.inner.execute(request),
			Err(_) => async { Err(OAuthTransportError) }.boxed(),
		}
	}
}

async fn mint(
	http: &VersionedHttp,
	key_url: &str,
	access_token: &SecretString,
) -> Result<SecretString, OAuthError> {
	let mut bearer =
		Zeroizing::new(String::with_capacity("Bearer ".len() + access_token.expose_secret().len()));
	bearer.push_str("Bearer ");
	bearer.push_str(access_token.expose_secret());
	let mut authorization =
		HeaderValue::from_bytes(bearer.as_bytes()).map_err(|_| OAuthError::MalformedResponse)?;
	authorization.set_sensitive(true);
	let mut headers = HeaderMap::new();
	headers.insert(AUTHORIZATION, authorization);
	headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
	let body = SecretString::from(r#"{"onboard":true}"#);
	let response = http
		.execute(OAuthHttpRequest::new(Method::POST, key_url, headers, Some(body))?)
		.await?;
	if !(200..300).contains(&response.status) {
		return Err(provider_error(response.status, &response.body, false));
	}
	let minted: KeyResponse = serde_json::from_str(response.body.expose_secret())
		.map_err(|_| OAuthError::MalformedResponse)?;
	if minted.is_subs_active == Some(false) {
		return Err(refused(403));
	}
	if let Some(key) = minted
		.api_key
		.as_deref()
		.map(str::trim)
		.filter(|key| !key.is_empty())
	{
		return Ok(SecretString::from(key));
	}
	let action_url = [minted.action_url.as_deref(), minted.require_payment_action_url.as_deref()]
		.into_iter()
		.flatten()
		.any(|url| !url.trim().is_empty());
	if minted.require_payment == Some(true) || action_url {
		// The subscription page URL is not carried: errors stay secret- and URL-free.
		return Err(refused(402));
	}
	Err(OAuthError::MalformedResponse)
}

const fn refused(status: u16) -> OAuthError {
	OAuthError::Provider { status, code: OAuthProviderCode::AccessDenied, retryable: false }
}

fn parameter<'a>(spec: &'a OAuthCustomSpec, name: &str) -> Result<&'a str, OAuthError> {
	let mut values = spec
		.parameters
		.iter()
		.filter(|parameter| parameter.name == name);
	let value = values.next().ok_or(OAuthError::MalformedResponse)?;
	if values.next().is_some() {
		return Err(OAuthError::MalformedResponse);
	}
	Some(value.value.as_str().trim())
		.filter(|value| !value.is_empty())
		.ok_or(OAuthError::MalformedResponse)
}

#[derive(Deserialize)]
struct KeyResponse {
	api_key:                    Option<String>,
	is_subs_active:             Option<bool>,
	require_payment:            Option<bool>,
	action_url:                 Option<String>,
	require_payment_action_url: Option<String>,
}

#[cfg(test)]
mod tests {
	use std::{
		collections::VecDeque,
		time::{Duration, SystemTime},
	};

	use http::{HeaderMap, Method};
	use omp_core::{ExposeSecret as _, SecretString};
	use parking_lot::Mutex;
	use serde_json::Value;

	use super::{
		super::super::{OAuthHttpRequest, OAuthHttpResponse, OAuthProviderCode, OAuthTransportError},
		*,
	};
	use crate::{
		auth::{
			CredentialSourceSpec, OAuthClientSpec, OAuthParameter, OAuthPollingSpec, OAuthRefreshSpec,
			login::default_login_channels, spec::HeaderPlacement,
		},
		id::LoginSessionId,
	};

	const DEVICE: &str = "https://auth.meta.example/oidc/device/authorization/";
	const TOKEN: &str = "https://auth.meta.example/oidc/device/token/";
	const KEY: &str = "https://api.meta.example/muse-code/key";

	struct Recorded {
		method:  Method,
		url:     String,
		headers: HeaderMap,
		body:    Option<String>,
	}

	struct ScriptedHttp {
		steps:    Mutex<VecDeque<(u16, String)>>,
		requests: Mutex<Vec<Recorded>>,
	}

	impl OAuthHttpClient for ScriptedHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (method, url, headers, body) = request.into_parts();
			self.requests.lock().push(Recorded {
				method,
				url: url.to_string(),
				headers,
				body: body.map(|body| body.expose_secret().to_owned()),
			});
			let (status, body) = self.steps.lock().pop_front().expect("scripted response");
			async move {
				Ok(OAuthHttpResponse {
					status,
					headers: HeaderMap::new(),
					body: SecretString::from(body),
				})
			}
			.boxed()
		}
	}

	struct TestClock {
		sleeps: Mutex<Vec<Duration>>,
	}

	impl OAuthClock for TestClock {
		fn now(&self) -> SystemTime {
			SystemTime::UNIX_EPOCH + self.sleeps.lock().iter().sum::<Duration>()
		}

		fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
			self.sleeps.lock().push(duration);
			async {}.boxed()
		}
	}

	fn spec() -> OAuthCustomSpec {
		OAuthCustomSpec {
			client:        OAuthClientSpec {
				sources:      vec![CredentialSourceSpec::Interactive],
				client_id:    "1031625952748946".into(),
				refresh:      OAuthRefreshSpec::Unsupported,
				token_url:    TOKEN.into(),
				scopes:       Vec::new(),
				audience:     None,
				token_params: Vec::new(),
				placement:    HeaderPlacement::bearer().into(),
			},
			authorize_url: DEVICE.into(),
			exchange:      OAuthExchangeKind::MuseCodeApiKey,
			parameters:    vec![
				OAuthParameter { name: "key_url".into(), value: KEY.into() },
				OAuthParameter { name: "api_version".into(), value: "1.0.0".into() },
			],
			polling:       None,
		}
	}

	fn authorised() -> (u16, String) {
		(
			200,
			r#"{"device_code":"dev-1","user_code":"WXYZ-1234","verification_uri":"https://meta.example/device","interval":5,"expires_in":600}"#
				.into(),
		)
	}

	fn token_error(code: &str) -> (u16, String) {
		(400, format!(r#"{{"error":"{code}"}}"#))
	}

	fn granted() -> (u16, String) {
		(200, r#"{"access_token":"meta-access","token_type":"bearer"}"#.into())
	}

	fn minted() -> (u16, String) {
		(200, r#"{"api_key":"muse-key","is_subs_active":true,"user_id":"u-1"}"#.into())
	}

	async fn run(
		steps: Vec<(u16, String)>,
	) -> (Result<OAuthTokenSet, OAuthError>, Vec<Recorded>, Vec<Duration>) {
		run_with(None, steps).await
	}

	/// Runs the sign-in with `polling` as the catalog bounds. The login events
	/// are drained so a long poll never blocks on the bounded event channel.
	async fn run_with(
		polling: Option<OAuthPollingSpec>,
		steps: Vec<(u16, String)>,
	) -> (Result<OAuthTokenSet, OAuthError>, Vec<Recorded>, Vec<Duration>) {
		let http = Arc::new(ScriptedHttp {
			steps:    Mutex::new(steps.into()),
			requests: Mutex::new(Vec::new()),
		});
		let clock = Arc::new(TestClock { sleeps: Mutex::new(Vec::new()) });
		let handler = MuseCodeHandler { http: http.clone(), clock: clock.clone() };
		let (session, driver, _cancellation) = default_login_channels(LoginSessionId::from("muse"));
		let drain = tokio::spawn(async move { while session.events.recv_async().await.is_ok() {} });
		let spec = OAuthCustomSpec { polling, ..spec() };
		let result = handler.exchange(&spec, &driver).await;
		drain.abort();
		let requests = std::mem::take(&mut *http.requests.lock());
		let sleeps = clock.sleeps.lock().clone();
		(result, requests, sleeps)
	}

	fn urls(requests: &[Recorded]) -> Vec<&str> {
		requests
			.iter()
			.map(|request| request.url.as_str())
			.collect()
	}

	#[tokio::test]
	async fn device_login_then_key_mint_stores_only_the_plain_key() {
		let (result, requests, sleeps) =
			run(vec![authorised(), token_error("authorization_pending"), granted(), minted()]).await;
		let tokens = result.expect("sign-in completes");
		assert_eq!(tokens.access_token.expose_secret(), "muse-key");
		assert!(tokens.refresh_token.is_none());
		assert_eq!(tokens.expires_in(), None);
		assert_eq!(urls(&requests), vec![DEVICE, TOKEN, TOKEN, KEY]);
		assert_eq!(sleeps, vec![Duration::from_secs(5), Duration::from_secs(5)]);
		for request in &requests {
			assert_eq!(
				request
					.headers
					.get("x-api-version")
					.expect("version header"),
				"1.0.0"
			);
		}
		let mint = &requests[3];
		assert_eq!(mint.method, Method::POST);
		assert_eq!(
			mint
				.headers
				.get(http::header::AUTHORIZATION)
				.expect("bearer"),
			"Bearer meta-access"
		);
		let body: Value =
			serde_json::from_str(mint.body.as_deref().expect("mint body")).expect("JSON");
		assert_eq!(body, serde_json::json!({ "onboard": true }));
	}

	#[tokio::test]
	async fn slow_down_lengthens_the_poll_interval() {
		let (result, _, sleeps) =
			run(vec![authorised(), token_error("slow_down"), granted(), minted()]).await;
		assert_eq!(
			result
				.expect("sign-in completes")
				.access_token
				.expose_secret(),
			"muse-key"
		);
		assert_eq!(sleeps, vec![Duration::from_secs(5), Duration::from_secs(10)]);
	}

	#[tokio::test]
	async fn denied_or_expired_device_login_fails_typed_without_minting() {
		for (code, expected) in [
			("access_denied", OAuthProviderCode::AccessDenied),
			("expired_token", OAuthProviderCode::ExpiredToken),
		] {
			let (result, requests, _) = run(vec![authorised(), token_error(code)]).await;
			assert!(
				matches!(result.expect_err("refused"), OAuthError::Provider { status: 400, code, .. } if code == expected)
			);
			assert_eq!(urls(&requests), vec![DEVICE, TOKEN]);
		}
	}

	#[tokio::test]
	async fn polling_stops_at_the_device_code_expiry() {
		let short = (
			200,
			r#"{"device_code":"dev-1","user_code":"WXYZ-1234","verification_uri":"https://meta.example/device","interval":5,"expires_in":8}"#
				.to_owned(),
		);
		let (result, requests, _) = run(vec![short, token_error("authorization_pending")]).await;
		assert!(matches!(result.expect_err("expired"), OAuthError::PollingExhausted { .. }));
		assert_eq!(urls(&requests), vec![DEVICE, TOKEN]);
	}

	#[tokio::test]
	async fn inactive_subscription_is_refused_even_with_a_key() {
		let inactive = (200, r#"{"api_key":"muse-key","is_subs_active":false}"#.to_owned());
		let (result, ..) = run(vec![authorised(), granted(), inactive]).await;
		assert_eq!(result.expect_err("inactive"), OAuthError::Provider {
			status:    403,
			code:      OAuthProviderCode::AccessDenied,
			retryable: false,
		});
	}

	#[tokio::test]
	async fn payment_required_without_a_key_is_a_typed_refusal() {
		for body in [
			r#"{"require_payment":true}"#,
			r#"{"action_url":"https://meta.example/subscribe"}"#,
			r#"{"require_payment_action_url":"https://meta.example/subscribe"}"#,
		] {
			let (result, ..) = run(vec![authorised(), granted(), (200, body.to_owned())]).await;
			assert_eq!(result.expect_err("payment"), OAuthError::Provider {
				status:    402,
				code:      OAuthProviderCode::AccessDenied,
				retryable: false,
			});
		}
	}

	#[tokio::test]
	async fn missing_key_is_malformed_and_a_failed_mint_is_a_provider_error() {
		let (missing, ..) = run(vec![authorised(), granted(), (200, "{}".to_owned())]).await;
		assert_eq!(missing.expect_err("missing"), OAuthError::MalformedResponse);
		let throttled = (429, r#"{"api_key":"muse-key"}"#.to_owned());
		let (failed, ..) = run(vec![authorised(), granted(), throttled]).await;
		assert!(matches!(failed.expect_err("throttled"), OAuthError::Provider {
			status: 429,
			retryable: true,
			..
		}));
	}

	fn authorised_with(interval: u64, expires_in: u64) -> (u16, String) {
		(
			200,
			format!(
				r#"{{"device_code":"dev-1","user_code":"WXYZ-1234","verification_uri":"https://meta.example/device","interval":{interval},"expires_in":{expires_in}}}"#
			),
		)
	}

	#[tokio::test]
	async fn slow_down_never_pushes_the_wait_above_sixty_seconds() {
		let (result, _, sleeps) = run(vec![
			authorised_with(55, 600),
			token_error("slow_down"),
			token_error("slow_down"),
			granted(),
			minted(),
		])
		.await;
		result.expect("sign-in completes");
		assert_eq!(sleeps, [55, 60, 60].map(Duration::from_secs));

		let (result, _, sleeps) = run(vec![authorised_with(90, 600), granted(), minted()]).await;
		result.expect("sign-in completes");
		assert_eq!(sleeps, vec![Duration::from_secs(60)]);
	}

	#[tokio::test]
	async fn payment_or_access_refused_by_http_status_at_the_mint_is_a_typed_provider_error() {
		for status in [402, 403] {
			let refused = (status, r#"{"action_url":"https://meta.example/subscribe"}"#.to_owned());
			let (result, requests, _) = run(vec![authorised(), granted(), refused]).await;
			assert_eq!(result.expect_err("refused"), OAuthError::Provider {
				status,
				code: OAuthProviderCode::Unknown,
				retryable: false,
			});
			assert_eq!(urls(&requests), vec![DEVICE, TOKEN, KEY]);
		}
	}

	#[tokio::test]
	async fn cancellation_interrupts_the_wait_before_a_token_poll() {
		struct BlockingClock;
		impl OAuthClock for BlockingClock {
			fn now(&self) -> SystemTime {
				SystemTime::UNIX_EPOCH
			}

			fn sleep(&self, _: Duration) -> BoxFuture<'_, ()> {
				futures::future::pending().boxed()
			}
		}

		let http = Arc::new(ScriptedHttp {
			steps:    Mutex::new(vec![authorised()].into()),
			requests: Mutex::new(Vec::new()),
		});
		let handler = MuseCodeHandler { http: http.clone(), clock: Arc::new(BlockingClock) };
		let (session, driver, cancellation) =
			default_login_channels(LoginSessionId::from("muse-cancel"));
		let task_spec = spec();
		let task = tokio::spawn(async move { handler.exchange(&task_spec, &driver).await });
		loop {
			let event = session
				.events
				.recv_async()
				.await
				.expect("event")
				.expect("auth event");
			if matches!(event, crate::answer::AuthEvent::Waiting) {
				break;
			}
		}
		cancellation.cancel();
		let result = tokio::time::timeout(Duration::from_secs(5), task)
			.await
			.expect("cancellation must end the blocked wait")
			.expect("join");
		assert_eq!(result.expect_err("cancelled"), OAuthError::Cancelled);
		assert_eq!(urls(&http.requests.lock()), vec![DEVICE]);
	}

	fn pending_polls(count: usize) -> impl Iterator<Item = (u16, String)> {
		std::iter::repeat_with(|| token_error("authorization_pending")).take(count)
	}

	#[tokio::test]
	async fn polling_stops_with_a_typed_error_after_two_hundred_polls() {
		let fast = OAuthPollingSpec {
			max_polls:        None,
			default_interval: Duration::from_secs(1),
			max_interval:     Duration::from_secs(60),
		};
		let mut steps = vec![authorised_with(1, 600)];
		steps.extend(pending_polls(200));
		let (result, requests, _) = run_with(Some(fast), steps).await;
		assert_eq!(result.expect_err("capped"), OAuthError::PollingExhausted { polls: 200 });
		assert_eq!(requests.len(), 201);
		assert!(!urls(&requests).contains(&KEY));
	}

	#[tokio::test]
	async fn the_catalog_poll_cap_replaces_the_default() {
		let capped = OAuthPollingSpec {
			max_polls:        Some(3),
			default_interval: Duration::from_secs(5),
			max_interval:     Duration::from_secs(60),
		};
		let mut steps = vec![authorised()];
		steps.extend(pending_polls(3));
		let (result, requests, sleeps) = run_with(Some(capped), steps).await;
		assert_eq!(result.expect_err("capped"), OAuthError::PollingExhausted { polls: 3 });
		assert_eq!(urls(&requests), vec![DEVICE, TOKEN, TOKEN, TOKEN]);
		assert_eq!(sleeps.len(), 3);
	}

	#[tokio::test]
	async fn a_long_device_code_lifetime_is_clamped_to_fifteen_minutes() {
		let mut steps = vec![authorised_with(60, 86_400)];
		steps.extend(pending_polls(14));
		let (result, requests, sleeps) = run(steps).await;
		assert_eq!(result.expect_err("clamped"), OAuthError::PollingExhausted { polls: 14 });
		assert_eq!(requests.len(), 15);
		assert_eq!(sleeps.iter().sum::<Duration>(), Duration::from_mins(15));
	}
}
