//! Opt-in provider request log for authentication evidence (ADR 0074 S0).
//!
//! Off unless [`enable`] installs a sink. Each dispatched HTTP request and each
//! response handshake appends one JSON line. Credential values never reach the
//! file: a header that carries one keeps its name and, for the `Authorization`
//! family, its scheme word, so `Authorization: Bearer` (OAuth) stays
//! distinguishable from `x-api-key` (API key). Query strings and URL user
//! information are dropped, and every value that remains passes the credential
//! redactor that guards the provider capture ring.

use std::{
	fs::{File, OpenOptions},
	io::{self, Write as _},
	path::{Path, PathBuf},
	sync::OnceLock,
	time::{SystemTime, UNIX_EPOCH},
};

use http::{HeaderMap, HeaderName, HeaderValue, Request, Uri};
use omp_core::Str;
use omp_secrets::{builtins::credential_rules, redact::SecretRedactor};
use parking_lot::Mutex;
use serde::Serialize;

use crate::codec::TransportRequest;

/// Marker substituted for credential material.
const REDACTED: &str = "[redacted]";
/// Headers whose first word names the authentication scheme.
const SCHEME_HEADERS: [&str; 2] = ["authorization", "proxy-authorization"];
/// Scheme words that carry no secret and may stay visible.
const KNOWN_SCHEMES: [&str; 5] = ["bearer", "basic", "digest", "token", "aws4-hmac-sha256"];
/// Header-name fragments that mark a value as credential-bearing.
const SENSITIVE_NAME_PARTS: [&str; 8] =
	["key", "token", "secret", "cookie", "signature", "credential", "password", "auth"];

/// Process-wide sink; absent unless a caller opted in.
static REQUEST_LOG: OnceLock<RequestLog> = OnceLock::new();

/// Failure installing the provider request log.
#[derive(Debug, thiserror::Error)]
pub enum RequestLogError {
	/// The log file could not be opened for appending.
	#[error("cannot open the provider request log {}", path.display())]
	Open {
		/// Requested log location.
		path:   PathBuf,
		/// Underlying filesystem failure.
		#[source]
		source: io::Error,
	},
	/// A provider request log is already installed in this process.
	#[error("a provider request log is already enabled in this process")]
	AlreadyEnabled,
}

/// Installs the process-wide request log, appending JSON Lines to `path`.
///
/// The file is created with owner-only permissions on Unix and is never
/// truncated.
pub fn enable(path: &Path) -> Result<(), RequestLogError> {
	if REQUEST_LOG.get().is_some() {
		return Err(RequestLogError::AlreadyEnabled);
	}
	let file = open_append(path)
		.map_err(|source| RequestLogError::Open { path: path.to_path_buf(), source })?;
	REQUEST_LOG
		.set(RequestLog::new(file))
		.map_err(|_| RequestLogError::AlreadyEnabled)
}

/// Records one dispatched request when a log is installed.
pub(crate) fn log_request<B>(transport: &TransportRequest, request: &Request<B>) {
	let Some(log) = REQUEST_LOG.get() else {
		return;
	};
	log.record_request(&RequestFacts {
		provider:    transport.attempt.provider.as_str(),
		model:       transport.attempt.model.as_ref().map(|model| model.as_str()),
		method:      request.method().as_str(),
		uri:         request.uri(),
		auth_scheme: transport
			.credentials
			.as_ref()
			.map(|credentials| <&'static str>::from(credentials.scheme())),
		headers:     request.headers(),
	});
}

/// Records one response handshake when a log is installed.
pub(crate) fn log_response(
	transport: &TransportRequest,
	status: u16,
	content_type: Option<&str>,
	request_id: Option<&str>,
) {
	let Some(log) = REQUEST_LOG.get() else {
		return;
	};
	log.record_response(&ResponseFacts {
		provider: transport.attempt.provider.as_str(),
		model: transport.attempt.model.as_ref().map(|model| model.as_str()),
		status,
		content_type,
		request_id,
	});
}

fn open_append(path: &Path) -> io::Result<File> {
	let mut options = OpenOptions::new();
	options.create(true).append(true);
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	options.open(path)
}

/// Request facts offered to the log before redaction.
struct RequestFacts<'a> {
	provider:    &'a str,
	model:       Option<&'a str>,
	method:      &'a str,
	uri:         &'a Uri,
	auth_scheme: Option<&'static str>,
	headers:     &'a HeaderMap,
}

/// Response facts offered to the log before redaction.
struct ResponseFacts<'a> {
	provider:     &'a str,
	model:        Option<&'a str>,
	status:       u16,
	content_type: Option<&'a str>,
	request_id:   Option<&'a str>,
}

#[derive(Serialize)]
struct LoggedHeader {
	name:  Str,
	value: Str,
}

#[derive(Serialize)]
struct RequestRecord<'a> {
	event:       &'static str,
	seq:         u64,
	unix_ms:     u64,
	provider:    &'a str,
	model:       Option<&'a str>,
	method:      &'a str,
	url:         Str,
	auth_scheme: Option<&'static str>,
	headers:     Vec<LoggedHeader>,
}

#[derive(Serialize)]
struct ResponseRecord<'a> {
	event:        &'static str,
	seq:          u64,
	unix_ms:      u64,
	provider:     &'a str,
	model:        Option<&'a str>,
	status:       u16,
	content_type: Option<Str>,
	request_id:   Option<&'a str>,
}

struct State {
	file:     File,
	redactor: Option<SecretRedactor>,
	next_seq: u64,
}

/// Append-only JSON Lines sink with its own credential redactor.
struct RequestLog {
	state: Mutex<State>,
}

impl RequestLog {
	fn new(file: File) -> Self {
		let redactor = credential_rules().ok().map(SecretRedactor::new);
		Self { state: Mutex::new(State { file, redactor, next_seq: 0 }) }
	}

	fn record_request(&self, facts: &RequestFacts<'_>) {
		let mut state = self.state.lock();
		let State { file, redactor, next_seq } = &mut *state;
		*next_seq = next_seq.saturating_add(1);
		let record = RequestRecord {
			event:       "request",
			seq:         *next_seq,
			unix_ms:     unix_millis(),
			provider:    facts.provider,
			model:       facts.model,
			method:      facts.method,
			url:         logged_url(facts.uri, redactor.as_mut()),
			auth_scheme: facts.auth_scheme,
			headers:     logged_headers(facts.headers, redactor.as_mut()),
		};
		write_line(file, &record);
	}

	fn record_response(&self, facts: &ResponseFacts<'_>) {
		let mut state = self.state.lock();
		let State { file, redactor, next_seq } = &mut *state;
		*next_seq = next_seq.saturating_add(1);
		let record = ResponseRecord {
			event:        "response",
			seq:          *next_seq,
			unix_ms:      unix_millis(),
			provider:     facts.provider,
			model:        facts.model,
			status:       facts.status,
			content_type: facts
				.content_type
				.map(|value| logged_text(value, redactor.as_mut())),
			request_id:   facts.request_id,
		};
		write_line(file, &record);
	}
}

fn unix_millis() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

fn write_line(file: &mut File, record: &impl Serialize) {
	let Ok(mut line) = serde_json::to_vec(record) else {
		tracing::warn!(target: "omp_ai::request_log", "provider request log record did not serialize");
		return;
	};
	line.push(b'\n');
	if let Err(error) = file.write_all(&line) {
		tracing::warn!(target: "omp_ai::request_log", kind = ?error.kind(), "provider request log write failed");
	}
}

/// Passes `text` through the credential redactor; without one, nothing is
/// trusted to stay visible.
fn logged_text(text: &str, redactor: Option<&mut SecretRedactor>) -> Str {
	redactor.map_or_else(|| Str::new(REDACTED), |redactor| Str::new(redactor.redact(text)))
}

/// Scheme and host only: query strings and user information can carry
/// credentials, so they are dropped.
fn logged_url(uri: &Uri, redactor: Option<&mut SecretRedactor>) -> Str {
	let scheme = uri.scheme_str().unwrap_or("https");
	let host = uri.host().unwrap_or_default();
	let path = uri.path();
	let url = match uri.port_u16() {
		Some(port) => format!("{scheme}://{host}:{port}{path}"),
		None => format!("{scheme}://{host}{path}"),
	};
	redactor.map_or_else(|| Str::new(&url), |redactor| Str::new(redactor.redact(&url)))
}

/// Every header in name order, with credential values removed.
fn logged_headers(
	headers: &HeaderMap,
	mut redactor: Option<&mut SecretRedactor>,
) -> Vec<LoggedHeader> {
	let mut logged = headers
		.iter()
		.map(|(name, value)| LoggedHeader {
			name:  Str::new(name.as_str()),
			value: logged_value(name, value, redactor.as_deref_mut()),
		})
		.collect::<Vec<_>>();
	logged.sort_by(|left, right| left.name.as_str().cmp(right.name.as_str()));
	logged
}

fn logged_value(
	name: &HeaderName,
	value: &HeaderValue,
	redactor: Option<&mut SecretRedactor>,
) -> Str {
	let Ok(text) = value.to_str() else {
		return Str::new(REDACTED);
	};
	let name = name.as_str();
	if SCHEME_HEADERS.contains(&name) {
		return scheme_only(text);
	}
	if value.is_sensitive() || SENSITIVE_NAME_PARTS.iter().any(|part| name.contains(*part)) {
		return Str::new(REDACTED);
	}
	logged_text(text, redactor)
}

/// Keeps a known scheme word and hides everything after it. A value whose first
/// word is not a known scheme may itself be the secret, so it is hidden whole.
fn scheme_only(value: &str) -> Str {
	let value = value.trim();
	let scheme = value.split_whitespace().next().unwrap_or_default();
	let known = KNOWN_SCHEMES
		.iter()
		.any(|known| known.eq_ignore_ascii_case(scheme));
	if known && value.len() > scheme.len() {
		Str::new(format!("{scheme} {REDACTED}"))
	} else {
		Str::new(REDACTED)
	}
}

#[cfg(test)]
mod tests {
	use http::header;
	use serde_json::Value;

	use super::*;
	use crate::auth::AuthScheme;

	const OAUTH_TOKEN: &str = "test-oauth-token-value";
	const API_KEY: &str = "test-api-key-value";

	fn header_value<'a>(headers: &'a [LoggedHeader], name: &str) -> Option<&'a str> {
		headers
			.iter()
			.find(|header| header.name.as_str() == name)
			.map(|header| header.value.as_str())
	}

	fn redactor() -> Option<SecretRedactor> {
		credential_rules().ok().map(SecretRedactor::new)
	}

	#[test]
	fn oauth_bearer_keeps_its_scheme_word_and_hides_the_token() {
		let mut headers = HeaderMap::new();
		headers.insert(
			header::AUTHORIZATION,
			HeaderValue::from_str(&format!("Bearer {OAUTH_TOKEN}")).expect("header value"),
		);
		let logged = logged_headers(&headers, redactor().as_mut());
		assert_eq!(header_value(&logged, "authorization"), Some("Bearer [redacted]"));
		assert!(
			!serde_json::to_string(&logged)
				.expect("serializes")
				.contains(OAUTH_TOKEN)
		);
	}

	#[test]
	fn api_key_header_keeps_its_name_and_hides_the_value() {
		let mut headers = HeaderMap::new();
		headers.insert("x-api-key", HeaderValue::from_static(API_KEY));
		let logged = logged_headers(&headers, redactor().as_mut());
		assert_eq!(header_value(&logged, "x-api-key"), Some("[redacted]"));
		assert!(header_value(&logged, "authorization").is_none());
		assert!(
			!serde_json::to_string(&logged)
				.expect("serializes")
				.contains(API_KEY)
		);
	}

	#[test]
	fn a_sensitive_flagged_value_is_hidden_under_any_header_name() {
		let mut headers = HeaderMap::new();
		let mut value = HeaderValue::from_static("opaque-material");
		value.set_sensitive(true);
		headers.insert("x-custom", value);
		let logged = logged_headers(&headers, redactor().as_mut());
		assert_eq!(header_value(&logged, "x-custom"), Some("[redacted]"));
	}

	#[test]
	fn an_unknown_scheme_word_hides_the_whole_authorization_value() {
		for raw in [API_KEY, "Mystery abcdef", "Bearer", ""] {
			let mut headers = HeaderMap::new();
			headers.insert(header::AUTHORIZATION, HeaderValue::from_str(raw).expect("header value"));
			let logged = logged_headers(&headers, redactor().as_mut());
			assert_eq!(header_value(&logged, "authorization"), Some("[redacted]"), "{raw:?}");
		}
	}

	#[test]
	fn a_token_shaped_value_under_an_ordinary_name_is_caught_by_the_redactor() {
		let leaked = format!("ghp_{}", "a".repeat(36));
		let mut headers = HeaderMap::new();
		headers.insert("x-forwarded-note", HeaderValue::from_str(&leaked).expect("header value"));
		let logged = logged_headers(&headers, redactor().as_mut());
		assert!(
			!serde_json::to_string(&logged)
				.expect("serializes")
				.contains(&leaked)
		);
	}

	#[test]
	fn auth_scheme_labels_distinguish_oauth_from_api_key() {
		assert_eq!(<&str>::from(AuthScheme::OAuth), "oauth");
		assert_eq!(<&str>::from(AuthScheme::ApiKey), "api-key");
		assert_eq!(<&str>::from(AuthScheme::AwsSigV4), "aws-sigv4");
	}

	#[test]
	fn ordinary_headers_stay_visible_and_names_are_sorted() {
		let mut headers = HeaderMap::new();
		headers.insert("anthropic-beta", HeaderValue::from_static("advisor-tool-2026-03-01"));
		headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
		headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
		let logged = logged_headers(&headers, redactor().as_mut());
		assert_eq!(header_value(&logged, "anthropic-beta"), Some("advisor-tool-2026-03-01"));
		assert_eq!(header_value(&logged, "content-type"), Some("application/json"));
		let names = logged
			.iter()
			.map(|header| header.name.as_str())
			.collect::<Vec<_>>();
		assert_eq!(names, ["anthropic-beta", "anthropic-version", "content-type"]);
	}

	#[test]
	fn the_url_drops_user_information_and_the_query() {
		let uri: Uri = "https://user:pw@api.example.test:8443/v1/messages?key=QUERYSECRET"
			.parse()
			.expect("uri");
		let url = logged_url(&uri, redactor().as_mut());
		assert_eq!(url.as_str(), "https://api.example.test:8443/v1/messages");
	}

	#[test]
	fn records_append_as_json_lines_without_credentials() {
		let directory = tempfile::tempdir().expect("temp dir");
		let path = directory.path().join("requests.jsonl");
		let log = RequestLog::new(open_append(&path).expect("log opens"));
		let uri: Uri = "https://api.anthropic.com/v1/messages"
			.parse()
			.expect("uri");
		let mut headers = HeaderMap::new();
		headers.insert(
			header::AUTHORIZATION,
			HeaderValue::from_str(&format!("Bearer {OAUTH_TOKEN}")).expect("header value"),
		);
		headers.insert("anthropic-beta", HeaderValue::from_static("advisor-tool-2026-03-01"));
		log.record_request(&RequestFacts {
			provider:    "anthropic",
			model:       Some("anthropic/claude-sonnet-5-5"),
			method:      "POST",
			uri:         &uri,
			auth_scheme: Some("oauth"),
			headers:     &headers,
		});
		log.record_response(&ResponseFacts {
			provider:     "anthropic",
			model:        Some("anthropic/claude-sonnet-5-5"),
			status:       200,
			content_type: Some("text/event-stream"),
			request_id:   Some("req_011"),
		});
		let text = std::fs::read_to_string(&path).expect("log reads");
		assert!(!text.contains(OAUTH_TOKEN), "{text}");
		let lines = text
			.lines()
			.map(|line| serde_json::from_str::<Value>(line).expect("each line is JSON"))
			.collect::<Vec<_>>();
		assert_eq!(lines.len(), 2);
		assert_eq!(lines[0]["event"], "request");
		assert_eq!(lines[0]["seq"], 1);
		assert_eq!(lines[0]["auth_scheme"], "oauth");
		assert_eq!(lines[0]["url"], "https://api.anthropic.com/v1/messages");
		assert_eq!(lines[1]["event"], "response");
		assert_eq!(lines[1]["seq"], 2);
		assert_eq!(lines[1]["status"], 200);
		assert_eq!(lines[1]["request_id"], "req_011");
	}

	#[cfg(unix)]
	#[test]
	fn the_log_file_is_owner_only() {
		use std::os::unix::fs::PermissionsExt as _;

		let directory = tempfile::tempdir().expect("temp dir");
		let path = directory.path().join("requests.jsonl");
		drop(open_append(&path).expect("log opens"));
		let mode = std::fs::metadata(&path)
			.expect("metadata")
			.permissions()
			.mode();
		assert_eq!(mode & 0o777, 0o600);
	}
}
