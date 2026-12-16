//! ADR 0040, window 4: the egress half of a recovery lookup.
//!
//! A resume connection composes the delegate extension with its credential
//! grants narrowed to the one request the operator named
//! ([`CredentialGrants::narrowed_to`]). These tests send through the real
//! egress host with such a set and count what a loopback TLS server receives:
//! the lookup request gets the placed key, and the Run API gets nothing, on the
//! first hop or after a redirect. Each refusal is checked against the same
//! request under the un-narrowed grant, so a pass here is the narrowing's doing
//! and not an accident of the stub.
use super::*;

const GET_EXECUTION: &str = "/rpc/BuildBuddyService/GetExecution";
const RUN: &str = "/api/v1/Run";

fn operation(method: &str, path: &str) -> CredentialOperation {
	CredentialOperation::new(method, path).expect("operation")
}

/// What the operator granted the extension for ordinary delegated runs: the Run
/// API and the BuildBuddy service, on the stub's one origin.
fn full_grants(port: u16) -> CredentialGrants {
	CredentialGrants::new([CredentialGrant {
		operations: vec![operation("POST", "/api/v1/"), operation("POST", "/rpc/BuildBuddyService/")],
		..grant_for(port).rows()[0].clone()
	}])
}

/// [`full_grants`] as a recovery connection composes them.
fn narrowed_grants(port: u16) -> CredentialGrants {
	full_grants(port).narrowed_to(&operation("POST", GET_EXECUTION))
}

fn first_line(request: &str) -> &str {
	request.lines().next().unwrap_or_default()
}

fn carries_the_key(request: &str) -> bool {
	request
		.to_ascii_lowercase()
		.contains(&format!("x-buildbuddy-api-key: {KEY}"))
}

#[tokio::test]
async fn the_lookup_request_is_sent_once_with_the_placed_key() {
	let fixture = fixture(true, true);
	let server = serve(&fixture.tls, |_| ok(r#"{"execution":[]}"#)).await;
	let response = fixture
		.place(&narrowed_grants(server.port), request(server.port, GET_EXECUTION))
		.await
		.expect("the lookup request is granted");
	assert_eq!(response.status, 200);
	let seen = server.requests();
	assert_eq!(seen.len(), 1, "exactly one request reaches the server");
	assert!(
		first_line(&seen[0]).starts_with("POST /rpc/BuildBuddyService/GetExecution "),
		"{}",
		first_line(&seen[0])
	);
	assert!(carries_the_key(&seen[0]), "the key was not placed: {}", seen[0]);
	assert!(seen[0].ends_with("payload"), "the body was not sent");
	// Nothing returned to the extension holds the key, and the audit row names the
	// request without it.
	assert!(!format!("{response:?}").contains(KEY));
	let rows = fixture.audit.rows.lock().clone();
	assert_eq!(rows.len(), 1);
	assert_eq!(rows[0].extension.as_str(), OWNER);
	assert_eq!(rows[0].provider.as_str(), "buildbuddy");
	assert_eq!(
		(rows[0].method.as_str(), rows[0].host.as_str(), rows[0].port, rows[0].hop),
		("POST", "127.0.0.1", server.port, 0)
	);
	assert!(!format!("{rows:?}").contains(KEY));
}

#[tokio::test]
async fn the_run_api_is_refused_with_zero_requests_under_the_narrowed_grant() {
	let fixture = fixture(true, true);
	let server = serve(&fixture.tls, |_| ok("ran")).await;
	let narrowed = narrowed_grants(server.port);
	let result = fixture.place(&narrowed, request(server.port, RUN)).await;
	assert_eq!(refusal(result), PlacementRefusal::Grant(CredentialRefusal::OperationNotGranted));
	assert_eq!(server.connections(), 0, "a connection was opened for the Run API");
	assert!(server.requests().is_empty());
	assert_eq!(fixture.credentials.calls.load(Ordering::SeqCst), 0, "the key was leased anyway");
	assert!(fixture.audit.rows.lock().is_empty(), "a refused request was recorded as placed");

	// Control: the operator's un-narrowed grant does reach the Run API, so the
	// refusal above is the narrowing and not the stub.
	let response = fixture
		.place(&full_grants(server.port), request(server.port, RUN))
		.await
		.expect("the un-narrowed grant covers the Run API");
	assert_eq!(response.status, 200);
	assert_eq!(server.connections(), 1);
	assert!(first_line(&server.requests()[0]).starts_with("POST /api/v1/Run "));
}

#[tokio::test]
async fn every_other_request_is_refused_under_the_narrowed_grant() {
	let fixture = fixture(true, true);
	let server = serve(&fixture.tls, |_| ok("ok")).await;
	let narrowed = narrowed_grants(server.port);
	for (method, path) in [
		("POST", "/rpc/BuildBuddyService/Other"),
		("POST", "/rpc/BuildBuddyService/GetExecutionStats"),
		("POST", "/rpc/BuildBuddyService/"),
		("POST", "/api/v1/GetInvocation"),
		("GET", GET_EXECUTION),
	] {
		let mut other = request(server.port, path);
		other.method = method.to_owned();
		assert_eq!(
			refusal(fixture.place(&narrowed, other).await),
			PlacementRefusal::Grant(CredentialRefusal::OperationNotGranted),
			"{method} {path}"
		);
	}
	// Another origin is refused as another origin.
	let elsewhere = serve(&fixture.tls, |_| ok("elsewhere")).await;
	assert_eq!(
		refusal(
			fixture
				.place(&narrowed, request(elsewhere.port, GET_EXECUTION))
				.await
		),
		PlacementRefusal::Grant(CredentialRefusal::OriginNotGranted)
	);
	assert_eq!(server.connections(), 0, "a refused request opened a connection");
	assert_eq!(elsewhere.connections(), 0);
	assert_eq!(fixture.credentials.calls.load(Ordering::SeqCst), 0);
	assert!(fixture.audit.rows.lock().is_empty());
}

#[tokio::test]
async fn a_redirect_from_the_lookup_to_the_run_api_is_refused_before_it_is_sent() {
	let fixture = fixture(true, true);
	for status in [307_u16, 308] {
		let port_cell = Arc::new(AtomicUsize::new(0));
		let seen_port = Arc::clone(&port_cell);
		// The lookup route answers with a redirect to the Run API on the same origin.
		// Both statuses keep the method and the body, so the hop would be a POST that
		// carries the key unless the grant refuses it.
		let server = serve(&fixture.tls, move |request| {
			if first_line(request).starts_with("POST /rpc/") {
				redirect(
					status,
					&format!("https://127.0.0.1:{}{RUN}", seen_port.load(Ordering::SeqCst)),
				)
			} else {
				ok("ran")
			}
		})
		.await;
		port_cell.store(usize::from(server.port), Ordering::SeqCst);

		let result = fixture
			.place(&narrowed_grants(server.port), request(server.port, GET_EXECUTION))
			.await;
		assert_eq!(
			refusal(result),
			PlacementRefusal::RedirectHop(CredentialRefusal::OperationNotGranted),
			"status {status}"
		);
		assert_eq!(server.connections(), 1, "status {status}: only the lookup hop is sent");
		let seen = server.requests();
		assert_eq!(seen.len(), 1);
		assert!(
			first_line(&seen[0]).starts_with("POST /rpc/BuildBuddyService/GetExecution "),
			"status {status}"
		);
		assert!(
			!seen.iter().any(|request| first_line(request).contains(RUN)),
			"status {status}: the Run API received a request"
		);

		// Control: the operator's un-narrowed grant follows the same redirect, and the
		// Run API receives the body with the key. That is what the narrowing removes.
		let followed = serve(&fixture.tls, {
			let port_cell = Arc::clone(&port_cell);
			move |request| {
				if first_line(request).starts_with("POST /rpc/") {
					redirect(
						status,
						&format!("https://127.0.0.1:{}{RUN}", port_cell.load(Ordering::SeqCst)),
					)
				} else {
					ok("ran")
				}
			}
		})
		.await;
		port_cell.store(usize::from(followed.port), Ordering::SeqCst);
		let response = fixture
			.place(&full_grants(followed.port), request(followed.port, GET_EXECUTION))
			.await
			.expect("the un-narrowed grant follows the redirect");
		assert_eq!(response.status, 200);
		let seen = followed.requests();
		assert_eq!(seen.len(), 2, "status {status}");
		assert!(first_line(&seen[1]).starts_with("POST /api/v1/Run "), "status {status}");
		assert!(carries_the_key(&seen[1]), "status {status}");
	}
}
