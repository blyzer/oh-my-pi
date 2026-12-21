//! G3 rows that are not proved by this file.
//!
//! N5 is proved in `omp-envd`
//! (`project_daemon_env_drops_a_parent_api_key_and_keeps_the_profile`).
//! N4's delegated reply path is proved in `omp-driver`
//! (`remote_logs_containing_the_credential_are_redacted_before_feedback`).
//! N7 and N8 have real tests in `p9_credential_placement.rs`.
//! LP1 to LP4 need a BuildBuddy runner key and are skipped.

#[test]
#[ignore = "N4 host-held key redaction needs a runner key; the echoed-reply path is in omp-driver"]
fn remote_logs_containing_the_credential_are_redacted_before_feedback() {}

#[test]
#[ignore = "proved in omp-envd child_env, not by an empty e2e body"]
fn envd_daemon_does_not_inherit_the_drivers_environment() {}

#[test]
#[ignore = "proved in p9_credential_placement; this body checked nothing"]
fn disabled_stored_account_refuses_the_next_placed_request() {}

#[test]
#[ignore = "proved in p9_credential_placement; this body checked nothing"]
fn revoked_grant_takes_effect_at_next_admission() {}

#[test]
#[ignore = "documented non-defect; proved in p9_credential_placement"]
fn revoked_grant_stops_placement_in_a_live_session() {}
