//! Mistral Vibe browser sign-in: a PKCE-bound console process that the user
//! approves in the browser, polled until it yields an exchange token that is
//! traded for a plain Mistral API key.

use std::{borrow::Cow, sync::Arc, time::Duration};

use futures::{
	FutureExt as _,
	future::{BoxFuture, Either},
};
use http::{HeaderMap, HeaderValue, Method, header::CONTENT_TYPE};
use omp_catalog::provider::OAuthExchangeKind;
use omp_core::{ExposeSecret as _, SecretString, Str};
use serde::{Deserialize, Serialize};

use super::{
	super::{
		OAuthClock, OAuthCustomDispatchError, OAuthCustomDispatcher, OAuthCustomHandler,
		OAuthEntropy, OAuthError, OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse,
		OAuthProviderCode, OAuthTokenSet, SystemEntropySource, parse_http_url, provider_error,
	},
	openrouter::{generate_pkce, secret_json, token_set},
};
use crate::{
	answer::AuthEvent,
	auth::{LoginDriver, OAuthCustomSpec},
};

pub(super) fn register(
	dispatcher: &mut OAuthCustomDispatcher,
	http: Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
) -> Result<(), OAuthCustomDispatchError> {
	dispatcher.register(Arc::new(MistralVibeHandler {
		http,
		clock,
		entropy: Arc::new(SystemEntropySource),
	}))
}

struct MistralVibeHandler {
	http:    Arc<dyn OAuthHttpClient>,
	clock:   Arc<dyn OAuthClock>,
	entropy: Arc<dyn OAuthEntropy>,
}

const API_PATH: &str = "/api";
const WORKSPACE_DENIED_ERROR_CODE: i64 = 9004;
const DEFAULT_MAX_POLLS: u16 = 200;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(3);
const DEFAULT_MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
const MAX_CONSECUTIVE_FAILURES: u8 = 3;

impl OAuthCustomHandler for MistralVibeHandler {
	fn exchange_kind(&self) -> OAuthExchangeKind {
		OAuthExchangeKind::MistralVibeApiKey
	}

	fn exchange<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		driver: &'a LoginDriver,
	) -> BoxFuture<'a, Result<OAuthTokenSet, OAuthError>> {
		async move {
			let (verifier, challenge) = generate_pkce(&*self.entropy)?;
			let sign_in = self.start(spec, challenge.as_str()).await?;
			driver.check_cancelled()?;
			driver
				.emit(AuthEvent::OpenUrl {
					url:    Str::new(sign_in.sign_in_url.as_str()),
					launch: None,
				})
				.await?;
			let exchange_token = self.poll(spec, &sign_in, driver).await?;
			driver.check_cancelled()?;
			let key = self
				.mint(spec, &sign_in, &exchange_token, &verifier)
				.await?;
			Ok(token_set(key))
		}
		.boxed()
	}
}

impl MistralVibeHandler {
	async fn start(&self, spec: &OAuthCustomSpec, challenge: &str) -> Result<SignIn, OAuthError> {
		let origin = parse_http_url(&spec.client.token_url)?;
		let body = secret_json(&StartRequest {
			code_challenge:        challenge,
			code_challenge_method: "S256",
		})?;
		let response = self
			.http
			.execute(OAuthHttpRequest::new(
				Method::POST,
				&spec.client.token_url,
				json_headers(),
				Some(body),
			)?)
			.await?;
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, false));
		}
		let started: StartResponse<'_> = serde_json::from_str(response.body.expose_secret())
			.map_err(|_| OAuthError::MalformedResponse)?;
		let process_id = started.process_id.trim();
		if process_id.is_empty() {
			return Err(OAuthError::MalformedResponse);
		}
		Ok(SignIn {
			process_id:  process_id.to_owned(),
			sign_in_url: console_url(&started.sign_in_url, &origin, "")?,
			poll_url:    console_url(&started.poll_url, &origin, API_PATH)?,
		})
	}

	async fn poll(
		&self,
		spec: &OAuthCustomSpec,
		sign_in: &SignIn,
		driver: &LoginDriver,
	) -> Result<SecretString, OAuthError> {
		let (max_polls, interval, max_retry_after) = spec.polling.map_or(
			(DEFAULT_MAX_POLLS, DEFAULT_INTERVAL, DEFAULT_MAX_RETRY_AFTER),
			|polling| {
				(
					polling.max_polls.unwrap_or(DEFAULT_MAX_POLLS),
					polling.default_interval,
					polling.max_interval,
				)
			},
		);
		let mut failures = 0_u8;
		let mut wait = Duration::ZERO;
		for _ in 0..max_polls {
			if !wait.is_zero() {
				let sleep = self.clock.sleep(wait).fuse();
				let cancelled = driver.wait_cancelled().fuse();
				futures::pin_mut!(sleep, cancelled);
				if matches!(futures::future::select(sleep, cancelled).await, Either::Right(_)) {
					return Err(OAuthError::Cancelled);
				}
			}
			driver.check_cancelled()?;
			wait = interval;
			let request =
				OAuthHttpRequest::new(Method::GET, sign_in.poll_url.as_str(), HeaderMap::new(), None)?;
			let outcome = match self.http.execute(request).await {
				Ok(response) => classify(&response, interval, max_retry_after),
				Err(error) => Poll::Failed(error.into()),
			};
			match outcome {
				Poll::Pending => failures = 0,
				Poll::Throttled(delay) => {
					failures = 0;
					wait = delay;
				},
				Poll::Failed(error) => {
					failures = failures.saturating_add(1);
					if failures >= MAX_CONSECUTIVE_FAILURES {
						return Err(error);
					}
				},
				Poll::Done(token) => return Ok(token),
				Poll::Terminal(error) => return Err(error),
			}
		}
		Err(OAuthError::PollingExhausted { polls: max_polls })
	}

	async fn mint(
		&self,
		spec: &OAuthCustomSpec,
		sign_in: &SignIn,
		exchange_token: &SecretString,
		verifier: &SecretString,
	) -> Result<SecretString, OAuthError> {
		let mut url = parse_http_url(&spec.client.token_url)?;
		url.path_segments_mut()
			.map_err(|()| OAuthError::InvalidUrl)?
			.pop_if_empty()
			.push(&sign_in.process_id)
			.push("exchange");
		let body = secret_json(&ExchangeRequest {
			exchange_token: exchange_token.expose_secret(),
			code_verifier:  verifier.expose_secret(),
		})?;
		let response = self
			.http
			.execute(OAuthHttpRequest::new(Method::POST, url.as_str(), json_headers(), Some(body))?)
			.await?;
		if response.status == 403
			&& serde_json::from_str::<ExchangeRefusal>(response.body.expose_secret())
				.is_ok_and(|refusal| refusal.error_code == Some(WORKSPACE_DENIED_ERROR_CODE))
		{
			return Err(OAuthError::Provider {
				status:    403,
				code:      OAuthProviderCode::AccessDenied,
				retryable: false,
			});
		}
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, false));
		}
		let minted: ExchangeResponse<'_> = serde_json::from_str(response.body.expose_secret())
			.map_err(|_| OAuthError::MalformedResponse)?;
		let key = minted
			.api_key
			.as_deref()
			.map(str::trim)
			.filter(|key| !key.is_empty())
			.ok_or(OAuthError::MalformedResponse)?;
		Ok(SecretString::from(key))
	}
}

enum Poll {
	Pending,
	Throttled(Duration),
	Failed(OAuthError),
	Done(SecretString),
	Terminal(OAuthError),
}

fn expired() -> OAuthError {
	OAuthError::Provider {
		status:    410,
		code:      OAuthProviderCode::ExpiredToken,
		retryable: false,
	}
}

fn classify(response: &OAuthHttpResponse, interval: Duration, max_retry_after: Duration) -> Poll {
	match response.status {
		410 => return Poll::Terminal(expired()),
		429 => return Poll::Throttled(retry_after(&response.headers, interval, max_retry_after)),
		200..=299 => {},
		status => return Poll::Failed(provider_error(status, &response.body, false)),
	}
	let Ok(answer) = serde_json::from_str::<PollResponse<'_>>(response.body.expose_secret()) else {
		return Poll::Failed(OAuthError::MalformedResponse);
	};
	match answer.status.as_ref() {
		"pending" => Poll::Pending,
		"completed" => answer
			.exchange_token
			.as_deref()
			.map(str::trim)
			.filter(|token| !token.is_empty())
			.map_or(Poll::Terminal(OAuthError::MalformedResponse), |token| {
				Poll::Done(SecretString::from(token))
			}),
		"expired" => Poll::Terminal(expired()),
		"denied" => Poll::Terminal(OAuthError::AuthorizationDenied),
		// The console's own failure report; its free-text `message` is deliberately not carried.
		"error" => Poll::Terminal(OAuthError::Provider {
			status:    response.status,
			code:      OAuthProviderCode::ServerError,
			retryable: false,
		}),
		_ => Poll::Terminal(OAuthError::MalformedResponse),
	}
}

/// The throttled wait: the console's `Retry-After`, floored at the normal
/// cadence and capped so one large value cannot outlive the approval.
fn retry_after(headers: &HeaderMap, floor: Duration, cap: Duration) -> Duration {
	let seconds = |name: http::HeaderName| {
		headers
			.get(name)
			.and_then(|value| value.to_str().ok())
			.and_then(|value| value.trim().parse::<u64>().ok())
	};
	let advised = seconds(http::HeaderName::from_static("retry-after-ms"))
		.map(Duration::from_millis)
		.or_else(|| seconds(http::header::RETRY_AFTER).map(Duration::from_secs));
	advised.map_or(floor, |advised| advised.clamp(floor, cap.max(floor)))
}

/// Accepts only console URLs on the sign-in origin at or below `base_path`
/// (segment-aware: `/api` does not admit `/api-evil`).
fn console_url(value: &str, origin: &url::Url, base_path: &str) -> Result<url::Url, OAuthError> {
	let url = parse_http_url(value)?;
	let path = url.path();
	let below = path == base_path
		|| path
			.strip_prefix(base_path)
			.is_some_and(|rest| rest.starts_with('/'));
	if url.origin() == origin.origin() && below {
		Ok(url)
	} else {
		Err(OAuthError::InvalidUrl)
	}
}

fn json_headers() -> HeaderMap {
	let mut headers = HeaderMap::new();
	headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
	headers
}

struct SignIn {
	process_id:  String,
	sign_in_url: url::Url,
	poll_url:    url::Url,
}

#[derive(Serialize)]
struct StartRequest<'a> {
	code_challenge:        &'a str,
	code_challenge_method: &'static str,
}

#[derive(Deserialize)]
struct StartResponse<'a> {
	#[serde(borrow)]
	process_id:  Cow<'a, str>,
	#[serde(borrow)]
	sign_in_url: Cow<'a, str>,
	#[serde(borrow)]
	poll_url:    Cow<'a, str>,
}

#[derive(Deserialize)]
struct PollResponse<'a> {
	#[serde(borrow)]
	status:         Cow<'a, str>,
	#[serde(borrow)]
	exchange_token: Option<Cow<'a, str>>,
}

#[derive(Serialize)]
struct ExchangeRequest<'a> {
	exchange_token: &'a str,
	code_verifier:  &'a str,
}

#[derive(Deserialize)]
struct ExchangeResponse<'a> {
	#[serde(borrow)]
	api_key: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct ExchangeRefusal {
	error_code: Option<i64>,
}

#[cfg(test)]
mod tests {
	use std::{collections::VecDeque, time::SystemTime};

	use omp_core::base64_url;
	use parking_lot::Mutex;
	use serde_json::Value;
	use sha2::{Digest as _, Sha256};

	use super::{
		super::super::{OAuthHttpResponse, OAuthTransportError},
		*,
	};
	use crate::{
		auth::{
			CredentialSourceSpec, OAuthClientSpec, OAuthRefreshSpec, login::default_login_channels,
			spec::HeaderPlacement,
		},
		id::LoginSessionId,
	};

	const SIGN_IN: &str = "https://console.example/api/vibe/sign-in";
	const BROWSER: &str = "https://console.example/codestral/cli/authenticate?process_id=proc-1";
	const POLL: &str = "https://console.example/api/vibe/sign-in/proc-1";
	const EXCHANGE: &str = "https://console.example/api/vibe/sign-in/proc-1/exchange";

	enum Step {
		Json(u16, String),
		Throttled(u16, &'static str, &'static str),
		Transport,
	}

	struct ScriptedHttp {
		steps:    Mutex<VecDeque<Step>>,
		requests: Mutex<Vec<(Method, String, Option<String>)>>,
	}

	impl ScriptedHttp {
		fn new(steps: Vec<Step>) -> Arc<Self> {
			Arc::new(Self { steps: Mutex::new(steps.into()), requests: Mutex::new(Vec::new()) })
		}

		fn urls(&self) -> Vec<String> {
			self
				.requests
				.lock()
				.iter()
				.map(|(_, url, _)| url.clone())
				.collect()
		}

		fn body_of(&self, url: &str) -> Value {
			let requests = self.requests.lock();
			let body = requests
				.iter()
				.find(|(_, candidate, _)| candidate == url)
				.and_then(|(_, _, body)| body.clone())
				.expect("request body");
			serde_json::from_str(&body).expect("JSON body")
		}
	}

	impl OAuthHttpClient for ScriptedHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (method, url, _, body) = request.into_parts();
			self.requests.lock().push((
				method,
				url.to_string(),
				body.map(|body| body.expose_secret().to_owned()),
			));
			let step = self.steps.lock().pop_front().expect("scripted response");
			async move {
				match step {
					Step::Json(status, body) => Ok(OAuthHttpResponse {
						status,
						headers: HeaderMap::new(),
						body: SecretString::from(body),
					}),
					Step::Throttled(status, header, value) => {
						let mut headers = HeaderMap::new();
						headers.insert(header, HeaderValue::from_static(value));
						Ok(OAuthHttpResponse {
							status,
							headers,
							body: SecretString::from("{}".to_owned()),
						})
					},
					Step::Transport => Err(OAuthTransportError),
				}
			}
			.boxed()
		}
	}

	struct TestClock {
		sleeps: Mutex<Vec<Duration>>,
	}

	impl OAuthClock for TestClock {
		fn now(&self) -> SystemTime {
			SystemTime::UNIX_EPOCH
		}

		fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
			self.sleeps.lock().push(duration);
			async {}.boxed()
		}
	}

	struct FixedEntropy;

	impl OAuthEntropy for FixedEntropy {
		fn fill(&self, destination: &mut [u8]) -> Result<(), OAuthError> {
			for (index, byte) in destination.iter_mut().enumerate() {
				*byte = u8::try_from(index % 251).expect("fixture fits in one byte");
			}
			Ok(())
		}
	}

	fn spec() -> OAuthCustomSpec {
		OAuthCustomSpec {
			client:        OAuthClientSpec {
				sources:      vec![CredentialSourceSpec::Interactive],
				client_id:    "".into(),
				refresh:      OAuthRefreshSpec::Unsupported,
				token_url:    SIGN_IN.into(),
				scopes:       Vec::new(),
				audience:     None,
				token_params: Vec::new(),
				placement:    HeaderPlacement::bearer().into(),
			},
			authorize_url: "https://console.example/codestral/cli/authenticate".into(),
			exchange:      OAuthExchangeKind::MistralVibeApiKey,
			parameters:    Vec::new(),
			polling:       None,
		}
	}

	fn started() -> Step {
		Step::Json(
			200,
			format!(
				r#"{{"process_id":"proc-1","sign_in_url":"{BROWSER}","poll_url":"{POLL}","expires_at":"2099-01-01T00:00:00Z"}}"#
			),
		)
	}

	fn pending() -> Step {
		Step::Json(200, r#"{"status":"pending"}"#.into())
	}

	fn completed() -> Step {
		Step::Json(200, r#"{"status":"completed","exchange_token":"xt-1"}"#.into())
	}

	fn minted() -> Step {
		Step::Json(200, r#"{"api_key":"vibe-key"}"#.into())
	}

	async fn run(
		steps: Vec<Step>,
	) -> (Result<OAuthTokenSet, OAuthError>, Arc<ScriptedHttp>, Arc<TestClock>) {
		run_with(spec(), steps).await
	}

	async fn run_with(
		spec: OAuthCustomSpec,
		steps: Vec<Step>,
	) -> (Result<OAuthTokenSet, OAuthError>, Arc<ScriptedHttp>, Arc<TestClock>) {
		let http = ScriptedHttp::new(steps);
		let clock = Arc::new(TestClock { sleeps: Mutex::new(Vec::new()) });
		let handler = MistralVibeHandler {
			http:    http.clone(),
			clock:   clock.clone(),
			entropy: Arc::new(FixedEntropy),
		};
		let (_session, driver, _events) = default_login_channels(LoginSessionId::from("vibe"));
		let result = handler.exchange(&spec, &driver).await;
		(result, http, clock)
	}

	#[tokio::test]
	async fn pending_poll_keeps_polling_and_the_minted_key_is_stored_plain() {
		let (result, http, clock) = run(vec![started(), pending(), completed(), minted()]).await;
		let tokens = result.expect("sign-in completes");
		assert_eq!(tokens.access_token.expose_secret(), "vibe-key");
		assert!(tokens.refresh_token.is_none());
		assert_eq!(tokens.expires_in(), None);
		assert_eq!(http.urls(), vec![SIGN_IN, POLL, POLL, EXCHANGE]);
		assert_eq!(*clock.sleeps.lock(), vec![Duration::from_secs(3)]);
	}

	#[tokio::test]
	async fn exchange_binds_the_verifier_to_the_challenge_sent_at_start() {
		let (result, http, _) = run(vec![started(), completed(), minted()]).await;
		result.expect("sign-in completes");
		let start = http.body_of(SIGN_IN);
		let exchange = http.body_of(EXCHANGE);
		assert_eq!(start["code_challenge_method"], "S256");
		assert_eq!(exchange["exchange_token"], "xt-1");
		let verifier = exchange["code_verifier"].as_str().expect("verifier");
		let digest = base64_url::encode_raw(&Sha256::digest(verifier.as_bytes())).into_string();
		assert_eq!(start["code_challenge"], digest);
	}

	#[tokio::test]
	async fn throttled_poll_backs_off_to_retry_after_within_bounds_and_does_not_fail() {
		let (result, _, clock) = run(vec![
			started(),
			Step::Throttled(429, "retry-after-ms", "50"),
			Step::Throttled(429, "retry-after", "600"),
			Step::Throttled(429, "retry-after", "7"),
			pending(),
			completed(),
			minted(),
		])
		.await;
		assert_eq!(
			result
				.expect("sign-in survives throttling")
				.access_token
				.expose_secret(),
			"vibe-key"
		);
		assert_eq!(*clock.sleeps.lock(), vec![
			Duration::from_secs(3),
			Duration::from_secs(30),
			Duration::from_secs(7),
			Duration::from_secs(3)
		]);
	}

	#[tokio::test]
	async fn expired_poll_fails_typed_without_exchanging() {
		let (result, http, _) = run(vec![started(), Step::Json(410, String::new())]).await;
		assert_eq!(result.expect_err("expired"), OAuthError::Provider {
			status:    410,
			code:      OAuthProviderCode::ExpiredToken,
			retryable: false,
		});
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn denied_poll_fails_typed_without_exchanging() {
		let (result, http, _) =
			run(vec![started(), Step::Json(200, r#"{"status":"denied"}"#.into())]).await;
		assert_eq!(result.expect_err("denied"), OAuthError::AuthorizationDenied);
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn three_consecutive_poll_failures_give_up_but_two_are_ridden_out() {
		let (recovered, ..) =
			run(vec![started(), Step::Transport, Step::Json(503, "{}".into()), completed(), minted()])
				.await;
		recovered.expect("two transient failures are tolerated");

		let (exhausted, http, _) = run(vec![
			started(),
			Step::Json(503, "{}".into()),
			Step::Transport,
			Step::Json(503, "{}".into()),
		])
		.await;
		assert!(matches!(exhausted.expect_err("gives up"), OAuthError::Provider { status: 503, .. }));
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn workspace_refusal_at_exchange_is_a_typed_denial() {
		let (result, ..) =
			run(vec![started(), completed(), Step::Json(403, r#"{"error_code":9004}"#.into())]).await;
		assert_eq!(result.expect_err("workspace refused"), OAuthError::Provider {
			status:    403,
			code:      OAuthProviderCode::AccessDenied,
			retryable: false,
		});
	}

	#[tokio::test]
	async fn failed_exchange_stores_no_key_even_when_the_body_carries_one() {
		let (result, ..) =
			run(vec![started(), completed(), Step::Json(500, r#"{"api_key":"leak"}"#.into())]).await;
		assert!(matches!(result.expect_err("failed exchange"), OAuthError::Provider {
			status: 500,
			..
		}));
	}

	#[tokio::test]
	async fn poll_url_on_a_foreign_origin_is_refused_even_under_the_api_path() {
		let foreign = Step::Json(
			200,
			format!(
				r#"{{"process_id":"proc-1","sign_in_url":"{BROWSER}","poll_url":"https://evil.example/api/vibe/sign-in/proc-1"}}"#
			),
		);
		let (result, http, _) = run(vec![foreign]).await;
		assert_eq!(result.expect_err("foreign poll URL"), OAuthError::InvalidUrl);
		assert_eq!(http.urls(), vec![SIGN_IN]);
	}

	#[tokio::test]
	async fn escaped_json_strings_in_the_start_response_are_accepted() {
		let escaped = Step::Json(
			200,
			r#"{"process_id":"proc-1","sign_in_url":"https:\/\/console.example\/codestral\/cli\/authenticate?process_id=proc-1","poll_url":"https:\/\/console.example\/api\/vibe\/sign-in\/proc-1"}"#
				.into(),
		);
		let (result, http, _) = run(vec![escaped, completed(), minted()]).await;
		assert_eq!(
			result
				.expect("escaped sign-in")
				.access_token
				.expose_secret(),
			"vibe-key"
		);
		assert_eq!(http.urls(), vec![SIGN_IN, POLL, EXCHANGE]);
	}

	#[tokio::test]
	async fn console_reported_error_is_a_typed_failure_not_a_malformed_response() {
		let (result, http, _) = run(vec![
			started(),
			Step::Json(200, r#"{"status":"error","message":"sign-in failed"}"#.into()),
		])
		.await;
		assert_eq!(result.expect_err("console error"), OAuthError::Provider {
			status:    200,
			code:      OAuthProviderCode::ServerError,
			retryable: false,
		});
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn expired_status_in_the_body_fails_like_an_http_410() {
		let (result, http, _) =
			run(vec![started(), Step::Json(200, r#"{"status":"expired"}"#.into())]).await;
		assert_eq!(result.expect_err("expired"), OAuthError::Provider {
			status:    410,
			code:      OAuthProviderCode::ExpiredToken,
			retryable: false,
		});
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn unknown_status_and_completion_without_a_token_are_malformed() {
		let (unknown, ..) =
			run(vec![started(), Step::Json(200, r#"{"status":"teleported"}"#.into())]).await;
		assert_eq!(unknown.expect_err("unknown status"), OAuthError::MalformedResponse);

		let (tokenless, http, _) =
			run(vec![started(), Step::Json(200, r#"{"status":"completed"}"#.into())]).await;
		assert_eq!(tokenless.expect_err("no exchange token"), OAuthError::MalformedResponse);
		assert!(!http.urls().iter().any(|url| url == EXCHANGE));
	}

	#[tokio::test]
	async fn polling_stops_at_the_catalog_bound_with_a_typed_error() {
		let mut bounded = spec();
		bounded.polling = Some(crate::auth::OAuthPollingSpec {
			max_polls:        Some(2),
			default_interval: Duration::from_secs(2),
			max_interval:     Duration::from_secs(9),
		});
		let (result, http, clock) = run_with(bounded, vec![started(), pending(), pending()]).await;
		assert_eq!(result.expect_err("bound"), OAuthError::PollingExhausted { polls: 2 });
		assert_eq!(http.urls(), vec![SIGN_IN, POLL, POLL]);
		assert_eq!(*clock.sleeps.lock(), vec![Duration::from_secs(2)]);
	}

	#[tokio::test]
	async fn negative_or_non_numeric_retry_after_falls_back_to_the_normal_cadence() {
		let (result, _, clock) = run(vec![
			started(),
			Step::Throttled(429, "retry-after", "-5"),
			Step::Throttled(429, "retry-after", "soon"),
			completed(),
			minted(),
		])
		.await;
		result.expect("sign-in survives odd Retry-After");
		assert_eq!(*clock.sleeps.lock(), vec![Duration::from_secs(3), Duration::from_secs(3)]);
	}

	#[tokio::test]
	async fn cancellation_interrupts_the_poll_sleep() {
		struct BlockingClock;
		impl OAuthClock for BlockingClock {
			fn now(&self) -> SystemTime {
				SystemTime::UNIX_EPOCH
			}

			fn sleep(&self, _: Duration) -> BoxFuture<'_, ()> {
				futures::future::pending().boxed()
			}
		}

		let http = ScriptedHttp::new(vec![started(), pending()]);
		let handler = MistralVibeHandler {
			http:    http.clone(),
			clock:   Arc::new(BlockingClock),
			entropy: Arc::new(FixedEntropy),
		};
		let (_session, driver, cancellation) =
			default_login_channels(LoginSessionId::from("vibe-cancel"));
		let task_spec = spec();
		let task = tokio::spawn(async move { handler.exchange(&task_spec, &driver).await });
		while http.urls().len() < 2 {
			tokio::task::yield_now().await;
		}
		cancellation.cancel();
		let result = tokio::time::timeout(Duration::from_secs(5), task)
			.await
			.expect("cancellation must end the blocked sleep")
			.expect("join");
		assert_eq!(result.expect_err("cancelled"), OAuthError::Cancelled);
		assert_eq!(http.urls(), vec![SIGN_IN, POLL]);
	}

	#[tokio::test]
	async fn urls_off_the_console_origin_are_refused_before_polling() {
		let foreign = Step::Json(
			200,
			format!(
				r#"{{"process_id":"proc-1","sign_in_url":"https://evil.example/authenticate","poll_url":"{POLL}"}}"#
			),
		);
		let (result, http, _) = run(vec![foreign]).await;
		assert_eq!(result.expect_err("foreign URL"), OAuthError::InvalidUrl);
		assert_eq!(http.urls(), vec![SIGN_IN]);

		let prefix = Step::Json(
			200,
			format!(
				r#"{{"process_id":"proc-1","sign_in_url":"{BROWSER}","poll_url":"https://console.example/api-evil/x"}}"#
			),
		);
		let (result, http, _) = run(vec![prefix]).await;
		assert_eq!(result.expect_err("prefix-only path"), OAuthError::InvalidUrl);
		assert_eq!(http.urls(), vec![SIGN_IN]);
	}
}
