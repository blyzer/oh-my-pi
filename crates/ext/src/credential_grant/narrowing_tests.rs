//! Narrowing a credential grant set to one operation (ADR 0040, window 4).
//!
//! A resume connection that only looks an accepted execution up must be able to
//! place the operator's key on that one request and on nothing else.

use super::*;

const GET_EXECUTION: (&str, &str) = ("POST", "/rpc/BuildBuddyService/GetExecution");

fn operation(method: &str, path: &str) -> CredentialOperation {
	CredentialOperation::new(method, path).expect("operation")
}

fn grant(operations: &[(&str, &str)]) -> CredentialGrant {
	CredentialGrant {
		id:                sf!("omp.buildbuddy"),
		publisher:         sf!("path:/ext/buildbuddy"),
		layer:             Layer::Client,
		capability_digest: sf!("digest-1"),
		provider:          Str::new("buildbuddy"),
		origins:           vec![
			CredentialOrigin::new("https", "app.buildbuddy.io", None).expect("origin"),
		],
		operations:        operations
			.iter()
			.map(|(method, path)| operation(method, path))
			.collect(),
		granted_at:        sf!("2026-11-26T00:00:00Z"),
		granted_by:        sf!("test"),
	}
}

fn target() -> CredentialOperation {
	operation(GET_EXECUTION.0, GET_EXECUTION.1)
}

fn url(path: &str) -> Url {
	Url::parse(&format!("https://app.buildbuddy.io{path}")).expect("url")
}

#[test]
fn a_run_api_grant_and_a_service_grant_narrow_to_exactly_the_one_operation() {
	let grants =
		CredentialGrants::new([grant(&[("POST", "/api/v1/"), ("POST", "/rpc/BuildBuddyService/")])]);
	let narrowed = grants.narrowed_to(&target());
	assert_eq!(narrowed.rows().len(), 1);
	assert_eq!(narrowed.rows()[0].operations, vec![target()]);
	// Everything but the operations is held exactly as before.
	let held = &grants.rows()[0];
	let kept = &narrowed.rows()[0];
	assert_eq!(
		(&kept.id, &kept.publisher, &kept.layer, &kept.capability_digest, &kept.provider),
		(&held.id, &held.publisher, &held.layer, &held.capability_digest, &held.provider)
	);
	assert_eq!(kept.origins, held.origins);
	assert_eq!(kept.validate(), Ok(()));
}

#[test]
fn only_the_rows_that_already_cover_the_operation_survive() {
	let grants = CredentialGrants::new([
		grant(&[("POST", "/api/v1/")]),
		grant(&[("POST", "/rpc/BuildBuddyService/")]),
	]);
	let narrowed = grants.narrowed_to(&target());
	assert_eq!(narrowed.rows().len(), 1, "the Run API row covers nothing asked for");
	assert_eq!(narrowed.rows()[0].operations, vec![target()]);
}

#[test]
fn a_grant_that_does_not_cover_the_operation_yields_no_rows() {
	for operations in [
		vec![("POST", "/api/v1/Run")],
		vec![("GET", "/rpc/BuildBuddyService/")],
		vec![("POST", "/rpc/Other/")],
		// Deeper than the operation: it covers less than the operation, so it never
		// stands in for it.
		vec![("POST", "/rpc/BuildBuddyService/GetExecution/extra")],
		// A sibling method whose name merely starts with the operation's.
		vec![("POST", "/rpc/BuildBuddyService/GetExecutionStats")],
	] {
		let narrowed = CredentialGrants::new([grant(&operations)]).narrowed_to(&target());
		assert!(narrowed.is_empty(), "{operations:?} must not narrow to the operation");
	}
	assert!(
		CredentialGrants::default()
			.narrowed_to(&target())
			.is_empty()
	);
}

#[test]
fn narrowing_never_widens_a_grant() {
	let exact = CredentialGrants::new([grant(&[GET_EXECUTION])]);
	// A broader target than the one held is not covered by it.
	let broader = operation("POST", "/rpc/BuildBuddyService/");
	assert!(exact.narrowed_to(&broader).is_empty());
	// Narrowing twice, or to what is already held, changes nothing further.
	let once = exact.narrowed_to(&target());
	assert_eq!(once, exact);
	assert_eq!(once.narrowed_to(&target()), once);
}

#[test]
fn the_narrowed_set_places_the_key_on_the_operation_and_on_nothing_else() {
	let grants =
		CredentialGrants::new([grant(&[("POST", "/api/v1/"), ("POST", "/rpc/BuildBuddyService/")])]);
	// Before narrowing the Run API is reachable; that is what narrowing removes.
	assert!(
		grants
			.authorize("buildbuddy", "POST", &url("/api/v1/Run"))
			.is_ok()
	);
	let narrowed = grants.narrowed_to(&target());
	assert!(
		narrowed
			.authorize("buildbuddy", "POST", &url("/rpc/BuildBuddyService/GetExecution"))
			.is_ok()
	);
	for (method, path) in [
		("POST", "/api/v1/Run"),
		("POST", "/rpc/BuildBuddyService/Other"),
		("POST", "/rpc/BuildBuddyService/"),
		("GET", "/rpc/BuildBuddyService/GetExecution"),
	] {
		assert_eq!(
			narrowed
				.authorize("buildbuddy", method, &url(path))
				.map(|_| ()),
			Err(CredentialRefusal::OperationNotGranted),
			"{method} {path}"
		);
	}
	assert_eq!(
		narrowed
			.authorize(
				"buildbuddy",
				"POST",
				&Url::parse("https://evil.example/rpc/BuildBuddyService/GetExecution").expect("url")
			)
			.map(|_| ()),
		Err(CredentialRefusal::OriginNotGranted)
	);
}
