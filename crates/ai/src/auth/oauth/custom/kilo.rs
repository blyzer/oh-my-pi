//! Kilo device sign-in: Kilo's own device-authorisation API (not RFC 8628).
//! A code is requested, the user approves it in the browser, and the code is
//! polled until Kilo returns a gateway token, which is stored as the bearer
//! key.

use std::{sync::Arc, time::Duration};

use futures::{
	FutureExt as _,
	future::{BoxFuture, Either},
};
use http::{HeaderMap, HeaderValue, Method, header::CONTENT_TYPE};
use omp_catalog::provider::OAuthExchangeKind;
use omp_core::{ExposeSecret as _, SecretString, Str};
use serde::Deserialize;

use super::{
	super::{
		OAuthClock, OAuthCustomDispatchError, OAuthCustomDispatcher, OAuthCustomHandler, OAuthError,
		OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse, OAuthProviderCode, OAuthTokenSet,
		parse_http_url, provider_error,
	},
	openrouter::token_set,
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
	dispatcher.register(Arc::new(KiloHandler { http, clock }))
}

struct KiloHandler {
	http:  Arc<dyn OAuthHttpClient>,
	clock: Arc<dyn OAuthClock>,
}

const DEFAULT_MAX_POLLS: u16 = 200;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_MAX_INTERVAL: Duration = Duration::from_secs(30);
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

impl OAuthCustomHandler for KiloHandler {
	fn exchange_kind(&self) -> OAuthExchangeKind {
		OAuthExchangeKind::KiloDeviceToken
	}

	fn exchange<'a>(
		&'a self,
		spec: &'a OAuthCustomSpec,
		driver: &'a LoginDriver,
	) -> BoxFuture<'a, Result<OAuthTokenSet, OAuthError>> {
		async move {
			let device = self.start(spec).await?;
			driver.check_cancelled()?;
			driver
				.emit(AuthEvent::ShowDeviceCode {
					code:             SecretString::from(device.user_code.as_str()),
					verification_url: Str::new(device.verification_url.as_str()),
				})
				.await?;
			driver
				.emit(AuthEvent::OpenUrl {
					url:    Str::new(device.verification_url.as_str()),
					launch: None,
				})
				.await?;
			let token = self.poll(spec, &device, driver).await?;
			Ok(token_set(token))
		}
		.boxed()
	}
}

impl KiloHandler {
	async fn start(&self, spec: &OAuthCustomSpec) -> Result<Device, OAuthError> {
		let codes_url = parse_http_url(&spec.client.token_url)?;
		let response = self
			.http
			.execute(OAuthHttpRequest::new(Method::POST, codes_url.as_str(), json_headers(), None)?)
			.await?;
		if !(200..300).contains(&response.status) {
			return Err(provider_error(response.status, &response.body, false));
		}
		let started: StartResponse<'_> = serde_json::from_str(response.body.expose_secret())
			.map_err(|_| OAuthError::MalformedResponse)?;
		let user_code = started
			.code
			.as_deref()
			.map(str::trim)
			.filter(|code| !code.is_empty())
			.ok_or(OAuthError::MalformedResponse)?;
		let verification_url = started
			.verification_url
			.as_deref()
			.ok_or(OAuthError::MalformedResponse)
			.and_then(parse_http_url)?;
		let expires_in = started
			.expires_in
			.filter(|seconds| *seconds > 0)
			.ok_or(OAuthError::MalformedResponse)?;
		let expires_at = self
			.clock
			.now()
			.checked_add(Duration::from_secs(expires_in))
			.ok_or(OAuthError::InvalidExpiry)?;
		let mut poll_url = codes_url;
		poll_url
			.path_segments_mut()
			.map_err(|()| OAuthError::InvalidUrl)?
			.pop_if_empty()
			.push(user_code);
		Ok(Device { user_code: user_code.to_owned(), verification_url, poll_url, expires_at })
	}

	async fn poll(
		&self,
		spec: &OAuthCustomSpec,
		device: &Device,
		driver: &LoginDriver,
	) -> Result<SecretString, OAuthError> {
		let (max_polls, mut interval, max_interval) = spec.polling.map_or(
			(DEFAULT_MAX_POLLS, DEFAULT_INTERVAL, DEFAULT_MAX_INTERVAL),
			|polling| {
				(
					polling.max_polls.unwrap_or(DEFAULT_MAX_POLLS),
					polling.default_interval,
					polling.max_interval,
				)
			},
		);
		let mut polls = 0_u16;
		while polls < max_polls {
			if polls > 0 {
				let sleep = self.clock.sleep(interval).fuse();
				let cancelled = driver.wait_cancelled().fuse();
				futures::pin_mut!(sleep, cancelled);
				if matches!(futures::future::select(sleep, cancelled).await, Either::Right(_)) {
					return Err(OAuthError::Cancelled);
				}
			}
			driver.check_cancelled()?;
			if self.clock.now() >= device.expires_at {
				return Err(OAuthError::PollingExhausted { polls });
			}
			polls = polls.saturating_add(1);
			let request =
				OAuthHttpRequest::new(Method::GET, device.poll_url.as_str(), HeaderMap::new(), None)?;
			match classify(&self.http.execute(request).await?) {
				Poll::Pending => {},
				Poll::SlowDown => {
					interval = interval
						.saturating_add(SLOW_DOWN_STEP)
						.min(max_interval.max(interval));
				},
				Poll::Done(token) => return Ok(token),
				Poll::Terminal(error) => return Err(error),
			}
		}
		Err(OAuthError::PollingExhausted { polls })
	}
}

struct Device {
	user_code:        String,
	verification_url: url::Url,
	poll_url:         url::Url,
	expires_at:       std::time::SystemTime,
}

enum Poll {
	Pending,
	SlowDown,
	Done(SecretString),
	Terminal(OAuthError),
}

const fn expired() -> OAuthError {
	OAuthError::Provider {
		status:    410,
		code:      OAuthProviderCode::ExpiredToken,
		retryable: false,
	}
}

/// Maps Kilo's poll answers: 202 pending, 403 denied, 410 expired, and a 200
/// status body. A 429 is treated as an RFC 8628 `slow_down`.
fn classify(response: &OAuthHttpResponse) -> Poll {
	match response.status {
		202 => return Poll::Pending,
		403 => return Poll::Terminal(OAuthError::AuthorizationDenied),
		410 => return Poll::Terminal(expired()),
		429 => return Poll::SlowDown,
		200..=299 => {},
		status => return Poll::Terminal(provider_error(status, &response.body, false)),
	}
	let Ok(answer) = serde_json::from_str::<PollResponse<'_>>(response.body.expose_secret()) else {
		return Poll::Terminal(OAuthError::MalformedResponse);
	};
	match answer.status.as_deref() {
		Some("approved") => answer
			.token
			.as_deref()
			.map(str::trim)
			.filter(|token| !token.is_empty())
			.map_or(Poll::Terminal(OAuthError::MalformedResponse), |token| {
				Poll::Done(SecretString::from(token))
			}),
		Some("denied") => Poll::Terminal(OAuthError::AuthorizationDenied),
		Some("expired") => Poll::Terminal(expired()),
		// Kilo keeps polling on any other answer, including `pending`.
		_ => Poll::Pending,
	}
}

fn json_headers() -> HeaderMap {
	let mut headers = HeaderMap::new();
	headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
	headers
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartResponse<'a> {
	#[serde(borrow)]
	code:             Option<std::borrow::Cow<'a, str>>,
	#[serde(borrow)]
	verification_url: Option<std::borrow::Cow<'a, str>>,
	expires_in:       Option<u64>,
}

#[derive(Deserialize)]
struct PollResponse<'a> {
	#[serde(borrow)]
	status: Option<std::borrow::Cow<'a, str>>,
	#[serde(borrow)]
	token:  Option<std::borrow::Cow<'a, str>>,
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

	use super::{
		super::super::{OAuthHttpRequest, OAuthHttpResponse, OAuthProviderCode, OAuthTransportError},
		*,
	};
	use crate::{
		auth::{
			CredentialSourceSpec, OAuthClientSpec, OAuthPollingSpec, OAuthRefreshSpec,
			login::default_login_channels, spec::HeaderPlacement,
		},
		id::LoginSessionId,
	};

	const CODES: &str = "https://kilo.example/api/device-auth/codes";
	const POLL: &str = "https://kilo.example/api/device-auth/codes/ABCD-1234";

	struct ScriptedHttp {
		steps:    Mutex<VecDeque<(u16, String)>>,
		requests: Mutex<Vec<(Method, String)>>,
	}

	impl OAuthHttpClient for ScriptedHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (method, url, ..) = request.into_parts();
			self.requests.lock().push((method, url.to_string()));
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

	/// A clock whose time advances by exactly the requested sleeps.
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

	fn spec(polling: Option<OAuthPollingSpec>) -> OAuthCustomSpec {
		OAuthCustomSpec {
			client: OAuthClientSpec {
				sources:      vec![CredentialSourceSpec::Interactive],
				client_id:    "".into(),
				refresh:      OAuthRefreshSpec::Unsupported,
				token_url:    CODES.into(),
				scopes:       Vec::new(),
				audience:     None,
				token_params: Vec::new(),
				placement:    HeaderPlacement::bearer().into(),
			},
			authorize_url: "https://kilo.example/device-auth".into(),
			exchange: OAuthExchangeKind::KiloDeviceToken,
			parameters: Vec::new(),
			polling,
		}
	}

	fn started(expires_in: u64) -> (u16, String) {
		(
			200,
			format!(
				r#"{{"code":"ABCD-1234","verificationUrl":"https://app.kilo.example/device-auth?code=ABCD-1234","expiresIn":{expires_in}}}"#
			),
		)
	}

	fn pending() -> (u16, String) {
		(202, "{}".into())
	}

	fn approved() -> (u16, String) {
		(200, r#"{"status":"approved","token":"kilo-token"}"#.into())
	}

	async fn run(
		polling: Option<OAuthPollingSpec>,
		steps: Vec<(u16, String)>,
	) -> (Result<OAuthTokenSet, OAuthError>, Vec<(Method, String)>, Vec<Duration>) {
		let http = Arc::new(ScriptedHttp {
			steps:    Mutex::new(steps.into()),
			requests: Mutex::new(Vec::new()),
		});
		let clock = Arc::new(TestClock { sleeps: Mutex::new(Vec::new()) });
		let handler = KiloHandler { http: http.clone(), clock: clock.clone() };
		let (_session, driver, _events) = default_login_channels(LoginSessionId::from("kilo"));
		let result = handler.exchange(&spec(polling), &driver).await;
		let requests = http.requests.lock().clone();
		let sleeps = clock.sleeps.lock().clone();
		(result, requests, sleeps)
	}

	fn urls(requests: &[(Method, String)]) -> Vec<&str> {
		requests.iter().map(|(_, url)| url.as_str()).collect()
	}

	#[tokio::test]
	async fn pending_poll_keeps_polling_and_the_approved_token_is_stored_plain() {
		let (result, requests, sleeps) = run(None, vec![started(600), pending(), approved()]).await;
		let tokens = result.expect("sign-in completes");
		assert_eq!(tokens.access_token.expose_secret(), "kilo-token");
		assert!(tokens.refresh_token.is_none());
		assert_eq!(tokens.expires_in(), None);
		assert_eq!(urls(&requests), vec![CODES, POLL, POLL]);
		assert_eq!(requests[0].0, Method::POST);
		assert_eq!(requests[1].0, Method::GET);
		assert_eq!(sleeps, vec![Duration::from_secs(5)]);
	}

	#[tokio::test]
	async fn pending_status_in_a_200_body_also_keeps_polling() {
		let pending_body = (200, r#"{"status":"pending"}"#.to_owned());
		let (result, requests, _) = run(None, vec![started(600), pending_body, approved()]).await;
		assert_eq!(
			result
				.expect("sign-in completes")
				.access_token
				.expose_secret(),
			"kilo-token"
		);
		assert_eq!(urls(&requests), vec![CODES, POLL, POLL]);
	}

	#[tokio::test]
	async fn throttled_poll_slows_down_by_five_seconds_within_the_catalog_cap() {
		let polling = OAuthPollingSpec {
			max_polls:        None,
			default_interval: Duration::from_secs(5),
			max_interval:     Duration::from_secs(12),
		};
		let throttled = || (429, "{}".to_owned());
		let (result, _, sleeps) =
			run(Some(polling), vec![started(600), throttled(), throttled(), approved()]).await;
		assert_eq!(
			result
				.expect("sign-in completes")
				.access_token
				.expose_secret(),
			"kilo-token"
		);
		assert_eq!(sleeps, vec![Duration::from_secs(10), Duration::from_secs(12)]);
	}

	#[tokio::test]
	async fn denied_poll_fails_typed_without_further_requests() {
		for denial in [(403, "{}".to_owned()), (200, r#"{"status":"denied"}"#.to_owned())] {
			let (result, requests, _) = run(None, vec![started(600), denial]).await;
			assert_eq!(result.expect_err("denied"), OAuthError::AuthorizationDenied);
			assert_eq!(urls(&requests), vec![CODES, POLL]);
		}
	}

	#[tokio::test]
	async fn expired_code_fails_typed() {
		for expiry in [(410, "{}".to_owned()), (200, r#"{"status":"expired"}"#.to_owned())] {
			let (result, ..) = run(None, vec![started(600), expiry]).await;
			assert_eq!(result.expect_err("expired"), OAuthError::Provider {
				status:    410,
				code:      OAuthProviderCode::ExpiredToken,
				retryable: false,
			});
		}
	}

	#[tokio::test]
	async fn polling_stops_at_the_device_code_expiry() {
		let (result, requests, _) = run(None, vec![started(7), pending(), pending()]).await;
		assert_eq!(result.expect_err("expired"), OAuthError::PollingExhausted { polls: 2 });
		assert_eq!(urls(&requests), vec![CODES, POLL, POLL]);
	}

	#[tokio::test]
	async fn too_many_pending_requests_at_start_is_a_typed_provider_error() {
		let (result, requests, _) = run(None, vec![(429, "{}".to_owned())]).await;
		assert!(matches!(result.expect_err("throttled"), OAuthError::Provider {
			status: 429,
			retryable: true,
			..
		}));
		assert_eq!(urls(&requests), vec![CODES]);
	}

	#[tokio::test]
	async fn incomplete_device_authorisation_is_malformed() {
		for body in [
			r#"{"verificationUrl":"https://app.kilo.example/d","expiresIn":600}"#,
			r#"{"code":"ABCD-1234","expiresIn":600}"#,
			r#"{"code":"ABCD-1234","verificationUrl":"https://app.kilo.example/d","expiresIn":0}"#,
		] {
			let (result, requests, _) = run(None, vec![(200, body.to_owned())]).await;
			assert_eq!(result.expect_err("malformed"), OAuthError::MalformedResponse);
			assert_eq!(urls(&requests), vec![CODES]);
		}
	}

	#[tokio::test]
	async fn approval_without_a_token_is_malformed() {
		let approved_empty = (200, r#"{"status":"approved","token":" "}"#.to_owned());
		let (result, ..) = run(None, vec![started(600), approved_empty]).await;
		assert_eq!(result.expect_err("malformed"), OAuthError::MalformedResponse);
	}

	#[tokio::test]
	async fn the_user_code_is_escaped_as_one_path_segment() {
		let start = (
			200,
			r#"{"code":"AB CD/1","verificationUrl":"https://app.kilo.example/d","expiresIn":600}"#
				.to_owned(),
		);
		let (result, requests, _) = run(None, vec![start, approved()]).await;
		result.expect("sign-in completes");
		assert_eq!(urls(&requests), vec![
			CODES,
			"https://kilo.example/api/device-auth/codes/AB%20CD%2F1"
		]);
	}

	#[tokio::test]
	async fn polling_stops_with_a_typed_error_after_two_hundred_polls() {
		let mut steps = vec![started(3_600)];
		steps.extend(std::iter::repeat_with(pending).take(200));
		let (result, requests, sleeps) = run(None, steps).await;
		assert_eq!(result.expect_err("capped"), OAuthError::PollingExhausted { polls: 200 });
		assert_eq!(requests.len(), 201);
		assert_eq!(sleeps.len(), 199);
	}

	#[tokio::test]
	async fn repeated_throttling_never_waits_longer_than_thirty_seconds() {
		let throttled = || (429, "{}".to_owned());
		let mut steps = vec![started(600)];
		steps.extend(std::iter::repeat_with(throttled).take(6));
		steps.push(approved());
		let (result, _, sleeps) = run(None, steps).await;
		result.expect("sign-in completes");
		assert_eq!(sleeps, [10, 15, 20, 25, 30, 30].map(Duration::from_secs));
	}

	#[tokio::test]
	async fn cancellation_interrupts_the_wait_between_polls() {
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
			steps:    Mutex::new(vec![started(600), pending()].into()),
			requests: Mutex::new(Vec::new()),
		});
		let handler = KiloHandler { http: http.clone(), clock: Arc::new(BlockingClock) };
		let (_session, driver, cancellation) =
			default_login_channels(LoginSessionId::from("kilo-cancel"));
		let task_spec = spec(None);
		let task = tokio::spawn(async move { handler.exchange(&task_spec, &driver).await });
		while http.requests.lock().len() < 2 {
			tokio::task::yield_now().await;
		}
		cancellation.cancel();
		let result = tokio::time::timeout(Duration::from_secs(5), task)
			.await
			.expect("cancellation must end the blocked wait")
			.expect("join");
		assert_eq!(result.expect_err("cancelled"), OAuthError::Cancelled);
		assert_eq!(urls(&http.requests.lock()), vec![CODES, POLL]);
	}
}
