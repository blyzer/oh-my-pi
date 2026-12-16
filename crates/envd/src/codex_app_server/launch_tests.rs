//! The Codex launch gate (ADR 0043 Q18): the approval the ACP executor takes,
//! applied to `codex` with the operator-pinned digest. An unapproved program,
//! an interpreter, a file that is not the one the operator pinned, and a file
//! whose digest changed after approval are each refused before anything is
//! spawned.
//!
//! Unix only: the fake CLI is a `sh` script that records each run.

use std::{
	env,
	ffi::OsStr,
	fs,
	os::unix::fs::PermissionsExt,
	path::{Path, PathBuf},
};

use omp_contract::delegated::{
	CliVersion, DelegatedExecutor, DelegatedPolicy, ExecutionMode, ExecutorError, LaunchRefusal,
	SessionRequest, UnknownAuth,
};
use omp_core::Hash32;

use super::executor::CodexExecutor;
use crate::acp_client::ApprovedProgram;

/// A fake `codex` at `dir/codex`. Each run appends `tag` to `dir/ran`, and
/// `--version` answers like a supported release.
fn write_fake(dir: &Path, tag: &str) -> PathBuf {
	let path = dir.join("codex");
	fs::write(&path, script(dir, tag)).expect("write the fake codex");
	fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
	path
}

fn script(dir: &Path, tag: &str) -> String {
	format!("#!/bin/sh\necho {tag} >> '{}'\necho 'codex-cli 0.160.0'\n", dir.join("ran").display())
}

fn ran(dir: &Path) -> bool {
	dir.join("ran").exists()
}

fn request(dir: &Path) -> SessionRequest {
	SessionRequest {
		mode:         ExecutionMode::CliManaged,
		workdir:      dir.to_path_buf(),
		policy:       DelegatedPolicy::STRICTEST,
		resume:       None,
		unknown_auth: UnknownAuth::Proceed,
	}
}

/// The reason a launch was refused; a success or any other error fails the
/// test.
fn refused<T>(result: Result<T, ExecutorError>) -> LaunchRefusal {
	match result {
		Err(ExecutorError::LaunchRefused { reason, .. }) => reason,
		Err(other) => panic!("expected a launch refusal, got {other:?}"),
		Ok(_) => panic!("expected a launch refusal, got a success"),
	}
}

#[tokio::test]
async fn an_unapproved_program_is_refused_before_any_spawn() {
	let dir = tempfile::tempdir().expect("dir");
	write_fake(dir.path(), "spawned");
	let exec = CodexExecutor::new();

	assert_eq!(refused(exec.probe().await), LaunchRefusal::Unapproved);
	let req = request(dir.path());
	assert_eq!(refused(exec.open(&req).await.map(|_| ())), LaunchRefusal::Unapproved);
	assert!(!ran(dir.path()), "an unapproved program must not run");
}

#[tokio::test]
async fn a_digest_change_after_approval_is_refused_before_any_spawn() {
	let dir = tempfile::tempdir().expect("dir");
	let path = write_fake(dir.path(), "approved");
	let approved = ApprovedProgram::approve(path.as_os_str()).expect("the fake is approvable");
	let exec = CodexExecutor::new().with_launch(Ok(approved));
	// Swap the bytes after approval: the digest is taken again before the spawn.
	fs::write(&path, script(dir.path(), "swapped")).expect("rewrite");

	assert_eq!(refused(exec.probe().await), LaunchRefusal::DigestChanged);
	assert!(!ran(dir.path()), "a swapped program must not run");
}

#[tokio::test]
async fn a_pinned_program_changed_after_approval_is_refused_before_any_spawn() {
	let dir = tempfile::tempdir().expect("dir");
	let path = write_fake(dir.path(), "pinned");
	let pin = Hash32::sum(fs::read(&path).expect("read fake"));
	let exec =
		CodexExecutor::new().with_launch(ApprovedProgram::approve_pinned(path.as_os_str(), pin));
	// The pin matched at approval; the bytes are swapped before the spawn.
	fs::write(&path, script(dir.path(), "swapped")).expect("rewrite");

	assert_eq!(refused(exec.probe().await), LaunchRefusal::DigestChanged);
	assert!(!ran(dir.path()), "a swapped pinned program must not run");
}

#[tokio::test]
async fn an_approved_program_is_spawned_and_probed() {
	let dir = tempfile::tempdir().expect("dir");
	let path = write_fake(dir.path(), "spawned");
	let approved = ApprovedProgram::approve(path.as_os_str()).expect("the fake is approvable");
	let exec = CodexExecutor::new().with_launch(Ok(approved));

	let report = exec.probe().await.expect("an approved program probes");
	assert_eq!(report.version, CliVersion::new(0, 160, 0));
	assert!(ran(dir.path()), "the approved program is the one that runs");
}

#[tokio::test]
async fn an_interpreter_named_as_codex_is_refused_before_any_spawn() {
	let exec = CodexExecutor::new().with_launch(ApprovedProgram::approve(OsStr::new("/bin/sh")));
	assert_eq!(refused(exec.probe().await), LaunchRefusal::Interpreter);
}

#[tokio::test]
async fn a_program_that_does_not_resolve_is_missing_not_refused() {
	let exec = CodexExecutor::new()
		.with_launch(ApprovedProgram::approve(OsStr::new("/nonexistent/omp-codex-launch-test")));
	assert!(matches!(exec.probe().await.err(), Some(ExecutorError::ExecutableMissing { .. })));
}

#[tokio::test]
async fn a_wrong_pinned_digest_is_refused_before_any_spawn() {
	let dir = tempfile::tempdir().expect("dir");
	let path = write_fake(dir.path(), "spawned");
	let actual_digest = Hash32::sum(fs::read(&path).expect("read fake"));
	let wrong_digest = Hash32::new([0xabu8; 32]);
	let exec = CodexExecutor::new()
		.with_launch(ApprovedProgram::approve_pinned(path.as_os_str(), wrong_digest));

	let err = exec
		.probe()
		.await
		.expect_err("wrong digest must be refused");
	let message = err.to_string();
	assert!(
		matches!(
			err,
			ExecutorError::LaunchRefused {
				reason: LaunchRefusal::DigestMismatch { expected, actual },
				..
			} if expected == wrong_digest && actual == actual_digest
		),
		"{err:?}"
	);
	let expected_prefix = &wrong_digest.to_string()[..12];
	let actual_prefix = &actual_digest.to_string()[..12];
	assert!(message.contains(expected_prefix), "missing expected prefix in `{message}`");
	assert!(message.contains(actual_prefix), "missing actual prefix in `{message}`");
	let req = request(dir.path());
	assert!(matches!(
		exec.open(&req).await.map(|_| ()),
		Err(ExecutorError::LaunchRefused { reason: LaunchRefusal::DigestMismatch { .. }, .. })
	));
	assert!(!ran(dir.path()), "a program with wrong pinned digest must not run");
}

#[tokio::test]
async fn a_correct_pinned_digest_is_approved_and_probed() {
	let dir = tempfile::tempdir().expect("dir");
	let path = write_fake(dir.path(), "spawned");
	let expected_digest = Hash32::sum(fs::read(&path).expect("read fake"));
	let approved = ApprovedProgram::approve_pinned(path.as_os_str(), expected_digest)
		.expect("matching digest approves");
	let exec = CodexExecutor::new().with_launch(Ok(approved));

	let report = exec.probe().await.expect("a pinned program probes");
	assert_eq!(report.version, CliVersion::new(0, 160, 0));
	assert!(ran(dir.path()), "the pinned program is the one that runs");
}

#[tokio::test]
async fn a_shadowed_binary_earlier_on_path_is_refused_before_any_spawn() {
	let shadow_dir = tempfile::tempdir().expect("shadow dir");
	let real_dir = tempfile::tempdir().expect("real dir");
	let shadow_path = write_fake(shadow_dir.path(), "shadow");
	let real_path = write_fake(real_dir.path(), "real");
	let shadow_digest = Hash32::sum(fs::read(&shadow_path).expect("read shadow"));
	let real_digest = Hash32::sum(fs::read(&real_path).expect("read real"));
	assert_ne!(shadow_digest, real_digest);

	let search_path = env::join_paths([shadow_dir.path(), real_dir.path()]).expect("join paths");
	let exec = CodexExecutor::new().with_launch(ApprovedProgram::approve_pinned_in(
		OsStr::new("codex"),
		real_digest,
		Some(search_path.as_os_str()),
	));

	let err = exec
		.probe()
		.await
		.expect_err("shadowed codex must be refused");
	let message = err.to_string();
	assert!(
		matches!(
			err,
			ExecutorError::LaunchRefused {
				reason: LaunchRefusal::DigestMismatch { expected, actual },
				..
			} if expected == real_digest && actual == shadow_digest
		),
		"{err:?}"
	);
	assert!(message.contains(&real_digest.to_string()[..12]), "missing expected prefix: {message}");
	assert!(message.contains(&shadow_digest.to_string()[..12]), "missing actual prefix: {message}");
	assert!(!ran(shadow_dir.path()), "shadow binary must not run");
	assert!(!ran(real_dir.path()), "real binary must not run");
}
