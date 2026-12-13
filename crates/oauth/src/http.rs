use std::{
	fmt,
	future::Future,
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
	time::Duration,
};

use bytes::{Bytes, BytesMut};
use futures::{FutureExt as _, future::BoxFuture};
use http::{
	HeaderMap, HeaderValue, Method, Request,
	header::{ACCEPT, CONTENT_TYPE},
};
use http_body_util::{BodyExt as _, Full};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
	client::legacy::{Client, connect::HttpConnector},
	rt::TokioExecutor,
};
use omp_core::{ExposeSecret as _, SecretString};
use rustls::crypto::ring;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;

const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";
/// Hard ceiling for a single OAuth response body.
pub const MAX_OAUTH_RESPONSE_BYTES: usize = 1024 * 1024;
/// Default end-to-end deadline for one OAuth HTTP exchange.
pub const DEFAULT_OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A secret-bearing OAuth request handed directly to an injected transport.
pub struct OAuthHttpRequest {
	method:       Method,
	url:          Url,
	headers:      HeaderMap,
	body:         Option<SecretString>,
	cancellation: CancellationToken,
}

impl OAuthHttpRequest {
	/// Creates a bounded OAuth request.
	pub fn new(
		method: Method,
		url: &str,
		headers: HeaderMap,
		body: Option<SecretString>,
	) -> Result<Self, OAuthRequestError> {
		let url = Url::parse(url).map_err(|_| OAuthRequestError::InvalidUrl)?;
		if !matches!(url.scheme(), "http" | "https")
			|| url.host().is_none()
			|| !url.username().is_empty()
			|| url.password().is_some()
			|| url.fragment().is_some()
		{
			return Err(OAuthRequestError::InvalidUrl);
		}
		Ok(Self { method, url, headers, body, cancellation: CancellationToken::new() })
	}

	/// Binds caller cancellation to this request.
	pub fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
		self.cancellation = cancellation;
		self
	}

	/// Creates a form-encoded secret POST request.
	pub fn secret_form(url: &str, body: SecretString) -> Result<Self, OAuthRequestError> {
		let mut headers = HeaderMap::new();
		headers.insert(CONTENT_TYPE, HeaderValue::from_static(FORM_CONTENT_TYPE));
		headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
		Self::new(Method::POST, url, headers, Some(body))
	}

	/// Consumes the request into transport-ready parts.
	pub fn into_parts(self) -> (Method, Url, HeaderMap, Option<SecretString>) {
		(self.method, self.url, self.headers, self.body)
	}

	fn into_transport_parts(
		self,
	) -> (Method, Url, HeaderMap, Option<SecretString>, CancellationToken) {
		(self.method, self.url, self.headers, self.body, self.cancellation)
	}
}

/// OAuth request construction failed before any I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OAuthRequestError {
	/// URL is not an absolute HTTP(S) URL.
	#[error("OAuth endpoint URL is invalid")]
	InvalidUrl,
}

/// Secret-bearing bounded OAuth response.
pub struct OAuthHttpResponse {
	/// HTTP status code.
	pub status:  u16,
	/// Response headers.
	pub headers: HeaderMap,
	/// Bounded response body.
	pub body:    SecretString,
}

/// Cold OAuth I/O boundary.
pub trait OAuthHttpClient: Send + Sync {
	/// Executes one request without exposing its secret body.
	fn execute(
		&self,
		request: OAuthHttpRequest,
	) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>>;
}

/// OAuth transport failed, was cancelled, exceeded its deadline, or exceeded
/// its bounded response ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("OAuth HTTP transport failed or was bounded")]
pub struct OAuthTransportError;

tokio::task_local! {
	static DISPATCH_LEDGER: Arc<DispatchLedger>;
}

/// What one operation's OAuth exchanges can prove about whether a request byte
/// left the process (ADR 0078 S4).
///
/// [`OAuthTransportError`] cannot say whether bytes left, so a transport that
/// can tell reports it here instead: [`SystemOAuthHttpClient`] counts every
/// exchange it starts and every one it proves never reached a connection.
/// The ledger is task-local; a transport running outside [`Self::scope`], on
/// another task, or not reporting at all records nothing, and nothing is then
/// proven.
#[derive(Debug, Default)]
pub struct DispatchLedger {
	exchanges: AtomicU32,
	unsent:    AtomicU32,
}

impl DispatchLedger {
	/// Creates an empty ledger.
	#[must_use]
	pub fn new() -> Arc<Self> {
		Arc::new(Self::default())
	}

	/// Exchanges started inside the scope.
	#[must_use]
	pub fn exchanges(&self) -> u32 {
		self.exchanges.load(Ordering::Acquire)
	}

	/// Exchanges proven to have failed before any request byte was written.
	#[must_use]
	pub fn unsent(&self) -> u32 {
		self.unsent.load(Ordering::Acquire)
	}

	/// True only when at least one exchange started and every one that started
	/// is proven unsent. An empty ledger proves nothing.
	#[must_use]
	pub fn proven_unsent(&self) -> bool {
		let unsent = self.unsent();
		let started = self.exchanges();
		started > 0 && started == unsent
	}

	/// Runs `future` with this ledger as the current task's ledger.
	pub async fn scope<F: Future>(self: &Arc<Self>, future: F) -> F::Output {
		DISPATCH_LEDGER.scope(Arc::clone(self), future).await
	}
}

/// Records that an exchange is about to be handed to the network. A no-op
/// outside a [`DispatchLedger::scope`].
pub fn note_exchange_started() {
	let _ = DISPATCH_LEDGER.try_with(|ledger| ledger.exchanges.fetch_add(1, Ordering::AcqRel));
}

/// Records that the exchange recorded by [`note_exchange_started`] failed
/// before any request byte was written. A no-op outside a scope.
pub fn note_exchange_unsent() {
	let _ = DISPATCH_LEDGER.try_with(|ledger| ledger.unsent.fetch_add(1, Ordering::AcqRel));
}

type PooledOAuthClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

/// Production rustls OAuth transport with a one-MiB response ceiling.
#[derive(Clone)]
pub struct SystemOAuthHttpClient {
	inner:   PooledOAuthClient,
	timeout: Duration,
}

impl SystemOAuthHttpClient {
	/// Constructs a pooled HTTP/1.1 and HTTP/2 client.
	pub fn new() -> Self {
		let _ = ring::default_provider().install_default();
		let connector = HttpsConnectorBuilder::new()
			.with_webpki_roots()
			.https_or_http()
			.enable_http1()
			.enable_http2()
			.build();
		Self {
			inner:   Client::builder(TokioExecutor::new()).build(connector),
			timeout: DEFAULT_OAUTH_REQUEST_TIMEOUT,
		}
	}

	/// Constructs a pooled client with one end-to-end request deadline.
	pub fn with_timeout(timeout: Duration) -> Self {
		let mut client = Self::new();
		client.timeout = timeout;
		client
	}
}

impl Default for SystemOAuthHttpClient {
	fn default() -> Self {
		Self::new()
	}
}

impl fmt::Debug for SystemOAuthHttpClient {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("SystemOAuthHttpClient(..)")
	}
}

impl OAuthHttpClient for SystemOAuthHttpClient {
	fn execute(
		&self,
		request: OAuthHttpRequest,
	) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
		let client = self.inner.clone();
		let timeout = self.timeout;
		async move {
			let (method, url, headers, body, cancellation) = request.into_transport_parts();
			let exchange = async move {
				note_exchange_started();
				let body = body.as_ref().map_or_else(Bytes::new, |body| {
					Bytes::copy_from_slice(body.expose_secret().as_bytes())
				});
				let mut outbound = Request::builder()
					.method(method)
					.uri(url.as_str())
					.body(Full::new(body))
					.map_err(|_| {
						note_exchange_unsent();
						OAuthTransportError
					})?;
				*outbound.headers_mut() = headers;
				// hyper-util raises `is_connect` only before a connection is handed to
				// the request: DNS, TCP and TLS setup failed, so no request byte was
				// written. Every other error is after that point and proves nothing.
				let response = client.request(outbound).await.map_err(|error| {
					if error.is_connect() {
						note_exchange_unsent();
					}
					OAuthTransportError
				})?;
				let status = response.status().as_u16();
				let headers = response.headers().clone();
				let mut incoming = response.into_body();
				let mut bytes = BytesMut::new();
				while let Some(frame) = incoming.frame().await {
					let frame = frame.map_err(|_| OAuthTransportError)?;
					if let Some(data) = frame.data_ref() {
						if bytes.len().saturating_add(data.len()) > MAX_OAUTH_RESPONSE_BYTES {
							return Err(OAuthTransportError);
						}
						bytes.extend_from_slice(data);
					}
				}
				let body = String::from_utf8(bytes.to_vec()).map_err(|_| OAuthTransportError)?;
				Ok(OAuthHttpResponse { status, headers, body: SecretString::from(body) })
			};
			tokio::select! {
				biased;
				() = cancellation.cancelled() => Err(OAuthTransportError),
				result = time::timeout(timeout, exchange) => {
					result.map_err(|_| OAuthTransportError)?
				},
			}
		}
		.boxed()
	}
}
#[cfg(test)]
mod tests {
	use std::time::Duration;

	use http::{HeaderMap, Method};
	use tokio::{io::AsyncWriteExt as _, net::TcpListener};
	use tokio_util::sync::CancellationToken;

	use super::{
		DispatchLedger, OAuthHttpClient, OAuthHttpRequest, OAuthTransportError, SystemOAuthHttpClient,
	};

	#[tokio::test]
	async fn system_transport_observes_caller_cancellation() {
		let cancellation = CancellationToken::new();
		cancellation.cancel();
		let client = SystemOAuthHttpClient::with_timeout(Duration::from_secs(30));
		let request =
			OAuthHttpRequest::new(Method::GET, "http://127.0.0.1:9/token", HeaderMap::new(), None)
				.expect("valid local URL")
				.with_cancellation(cancellation);
		assert!(matches!(client.execute(request).await, Err(OAuthTransportError)));
	}

	#[tokio::test]
	async fn system_transport_deadline_bounds_hung_request() {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("loopback listener");
		let address = listener.local_addr().expect("listener address");
		let server = tokio::spawn(async move {
			let (_socket, _) = listener.accept().await.expect("accepted OAuth request");
			futures::future::pending::<()>().await;
		});
		let client = SystemOAuthHttpClient::with_timeout(Duration::from_millis(10));
		let request = OAuthHttpRequest::new(
			Method::GET,
			&format!("http://{address}/token"),
			HeaderMap::new(),
			None,
		)
		.expect("valid local URL");
		assert!(matches!(client.execute(request).await, Err(OAuthTransportError)));
		server.abort();
	}

	/// A loopback address nothing listens on: connecting to it is refused.
	fn refused_address() -> std::net::SocketAddr {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback listener");
		listener.local_addr().expect("listener address")
	}

	#[tokio::test]
	async fn a_refused_connection_is_proven_unsent() {
		let address = refused_address();
		let client = SystemOAuthHttpClient::with_timeout(Duration::from_secs(10));
		let request = OAuthHttpRequest::new(
			Method::POST,
			&format!("http://{address}/token"),
			HeaderMap::new(),
			None,
		)
		.expect("valid local URL");
		let ledger = DispatchLedger::new();
		let failed = ledger.scope(client.execute(request)).await;
		assert!(matches!(failed, Err(OAuthTransportError)));
		assert_eq!(ledger.exchanges(), 1);
		assert!(ledger.proven_unsent(), "a refused connect wrote no request byte");
	}

	#[tokio::test]
	async fn a_tls_failure_before_the_request_is_proven_unsent() {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("loopback listener");
		let address = listener.local_addr().expect("listener address");
		let server = tokio::spawn(async move {
			let (mut socket, _) = listener.accept().await.expect("accepted OAuth request");
			// Not a TLS record: the handshake fails before any request is written.
			let _ = socket.write_all(b"not a tls record\r\n").await;
			let _ = socket.shutdown().await;
		});
		let client = SystemOAuthHttpClient::with_timeout(Duration::from_secs(10));
		let request = OAuthHttpRequest::new(
			Method::POST,
			&format!("https://{address}/token"),
			HeaderMap::new(),
			None,
		)
		.expect("valid local URL");
		let ledger = DispatchLedger::new();
		let failed = ledger.scope(client.execute(request)).await;
		assert!(matches!(failed, Err(OAuthTransportError)));
		assert!(ledger.proven_unsent(), "a failed TLS handshake wrote no request byte");
		server.await.expect("server task");
	}

	#[tokio::test]
	async fn an_exchange_that_reached_a_connection_is_not_proven_unsent() {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("loopback listener");
		let address = listener.local_addr().expect("listener address");
		let server = tokio::spawn(async move {
			let (socket, _) = listener.accept().await.expect("accepted OAuth request");
			drop(socket);
		});
		let client = SystemOAuthHttpClient::with_timeout(Duration::from_secs(10));
		let request = OAuthHttpRequest::new(
			Method::POST,
			&format!("http://{address}/token"),
			HeaderMap::new(),
			None,
		)
		.expect("valid local URL");
		let ledger = DispatchLedger::new();
		let failed = ledger.scope(client.execute(request)).await;
		assert!(matches!(failed, Err(OAuthTransportError)));
		assert_eq!(ledger.exchanges(), 1);
		assert!(!ledger.proven_unsent(), "a connection was made; the request may have left");
		server.await.expect("server task");
	}
}
