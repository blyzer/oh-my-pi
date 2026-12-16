//! The Codex launch gate (ADR 0043 Q18): the approval the ACP executor takes,
//! applied to `codex`. An unapproved program, an interpreter, and a file whose
//! digest changed after approval are each refused before anything is spawned.
//!
//! Unix only: the fake CLI is a `sh` script that records each run.

use std::{
	ffi::OsStr,
	fs,
	os::unix::fs::PermissionsExt,
	path::{Path, PathBuf},
};

use omp_contract::delegated::{
	CliVersion, DelegatedExecutor, DelegatedPolicy, ExecutionMode, ExecutorError, LaunchRefusal,
	SessionRequest, UnknownAuth,
};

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
