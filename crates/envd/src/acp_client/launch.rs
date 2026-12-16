//! Launch-program controls for a delegated CLI (ADR 0043; owner decisions Q10
//! and Q15, 2026-11-16). The ACP executor and the Codex executor both take this
//! approval before they spawn.
//!
//! The operator names a program once, in an archive-only convar. This module
//! turns that name into one approved file:
//!
//! 1. A program that is an interpreter or a shell is refused. An ACP agent is a
//!    standalone program; an interpreter would run whatever script or flag it
//!    is handed, so a digest of it pins nothing the operator meant to approve.
//! 2. A bare name is resolved against `$PATH` exactly once, to a canonical
//!    absolute path. The child is spawned from that path and never from the
//!    name, so a later `$PATH` change cannot redirect it.
//! 3. The file is hashed with [`Hash32`] at approval and hashed again just
//!    before every spawn. A different digest refuses the launch. `approve`
//!    adopts the digest it computes (the ACP profiles); `approve_pinned` never
//!    does: it compares the first hash with the operator's digest, and Codex
//!    takes only that form (ADR 0043 Q18).
//!
//! What this does not cover, so it is not mistaken for more:
//! - The digest and the exec are two steps. A file swapped between them is not
//!   caught.
//! - Only the named file is pinned. The interpreter a `#!` line names and any
//!   library or data file the agent loads are not.
//! - The interpreter refusal is by file name, so a renamed copy of an
//!   interpreter is not recognised.

use std::{
	ffi::OsStr,
	fs::{self, File},
	io,
	path::{Path, PathBuf},
};

use omp_contract::delegated::LaunchRefusal;
use omp_core::Hash32;

/// Program basenames that are interpreters, shells or trampolines that run
/// another program. Compared after [`is_interpreter`] lowercases the name and
/// drops a `.exe` suffix and any trailing version digits and dots, so
/// `python3.12` and `node20` match `python` and `node`.
const INTERPRETERS: &[&str] = &[
	"sh",
	"ash",
	"bash",
	"dash",
	"ksh",
	"zsh",
	"csh",
	"tcsh",
	"fish",
	"busybox",
	"env",
	"xargs",
	"python",
	"pypy",
	"node",
	"nodejs",
	"bun",
	"deno",
	"ruby",
	"perl",
	"php",
	"lua",
	"luajit",
	"osascript",
	"pwsh",
	"powershell",
	"cmd",
];

/// Why a launch program was not approved or no longer verifies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchFault {
	/// The program does not resolve to an existing executable file.
	Missing,
	/// A launch control refused the program.
	Refused(LaunchRefusal),
}

/// The program an operator approved: one canonical file and its digest.
#[derive(Debug)]
pub struct ApprovedProgram {
	path:   PathBuf,
	digest: Hash32,
}

impl ApprovedProgram {
	/// Approves `program`, resolving a bare name against the process `$PATH`.
	///
	/// Synchronous on purpose: it runs once when the operator's convars are
	/// read, not on the turn path.
	///
	/// # Errors
	/// [`LaunchFault::Refused`] for an interpreter or an unreadable file;
	/// [`LaunchFault::Missing`] when nothing executable matches.
	pub fn approve(program: &OsStr) -> Result<Self, LaunchFault> {
		Self::approve_in(program, std::env::var_os("PATH").as_deref())
	}

	/// Approves `program` only when the file it resolves to has the sha256
	/// `expected`, which the operator supplied. Nothing the host computes is
	/// adopted as the pin: a file with any other digest, such as a program
	/// placed earlier on `$PATH`, is refused with
	/// [`LaunchRefusal::DigestMismatch`] before anything is spawned.
	///
	/// # Errors
	/// As [`Self::approve`], plus [`LaunchFault::Refused`] with
	/// [`LaunchRefusal::DigestMismatch`] when the digest differs.
	pub fn approve_pinned(program: &OsStr, expected: Hash32) -> Result<Self, LaunchFault> {
		Self::approve_pinned_in(program, expected, std::env::var_os("PATH").as_deref())
	}

	/// [`Self::approve_pinned`] against an explicit search path instead of
	/// `$PATH`.
	///
	/// # Errors
	/// As [`Self::approve_pinned`].
	pub fn approve_pinned_in(
		program: &OsStr,
		expected: Hash32,
		search_path: Option<&OsStr>,
	) -> Result<Self, LaunchFault> {
		let approved = Self::approve_in(program, search_path)?;
		if approved.digest == expected {
			Ok(approved)
		} else {
			Err(LaunchFault::Refused(LaunchRefusal::DigestMismatch {
				expected,
				actual: approved.digest,
			}))
		}
	}

	/// Hashes the file again and compares it with the digest taken at approval.
	///
	/// # Errors
	/// [`LaunchFault::Refused`] with [`LaunchRefusal::DigestChanged`] when the
	/// bytes differ; [`LaunchFault::Missing`] when the file is gone.
	pub async fn verify(&self) -> Result<(), LaunchFault> {
		let path = self.path.clone();
		let expected = *self.digest.as_bytes();
		let joined = tokio::task::spawn_blocking(move || -> Result<(), LaunchFault> {
			let actual = digest_of(&path)?;
			if *actual.as_bytes() == expected {
				Ok(())
			} else {
				Err(LaunchFault::Refused(LaunchRefusal::DigestChanged))
			}
		})
		.await;
		match joined {
			Ok(result) => result,
			Err(_) => Err(LaunchFault::Refused(LaunchRefusal::Unreadable)),
		}
	}

	/// The canonical absolute path the child is spawned from.
	#[must_use]
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// The digest taken at approval.
	#[must_use]
	pub const fn digest(&self) -> &Hash32 {
		&self.digest
	}

	/// [`Self::approve`] against an explicit search path instead of `$PATH`.
	fn approve_in(program: &OsStr, search_path: Option<&OsStr>) -> Result<Self, LaunchFault> {
		if is_interpreter(program) {
			return Err(LaunchFault::Refused(LaunchRefusal::Interpreter));
		}
		let resolved = resolve(program, search_path).ok_or(LaunchFault::Missing)?;
		let path = fs::canonicalize(&resolved).map_err(fault_of)?;
		// A symlink named like an agent can still point at a shell.
		if is_interpreter(path.as_os_str()) {
			return Err(LaunchFault::Refused(LaunchRefusal::Interpreter));
		}
		let digest = digest_of(&path)?;
		Ok(Self { path, digest })
	}
}

/// Whether the final path component names an interpreter (see
/// [`INTERPRETERS`]).
fn is_interpreter(program: &OsStr) -> bool {
	let Some(name) = Path::new(program).file_name().and_then(OsStr::to_str) else {
		return false;
	};
	let lower = name.to_ascii_lowercase();
	let base = lower.strip_suffix(".exe").unwrap_or(&lower);
	let base = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
	INTERPRETERS.contains(&base)
}

/// The file `program` names: a path as given, or the first executable match for
/// a bare name in an absolute `search_path` directory. Relative and empty
/// entries are skipped so the current directory is never searched.
fn resolve(program: &OsStr, search_path: Option<&OsStr>) -> Option<PathBuf> {
	let named = Path::new(program);
	if named.components().count() > 1 {
		return is_executable_file(named).then(|| named.to_path_buf());
	}
	std::env::split_paths(search_path?)
		.filter(|dir| dir.is_absolute())
		.map(|dir| dir.join(named))
		.find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
	fs::metadata(path).is_ok_and(|meta| meta.is_file() && has_execute_bit(&meta))
}

#[cfg(unix)]
fn has_execute_bit(meta: &fs::Metadata) -> bool {
	use std::os::unix::fs::PermissionsExt;
	meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
const fn has_execute_bit(_meta: &fs::Metadata) -> bool {
	true
}

fn digest_of(path: &Path) -> Result<Hash32, LaunchFault> {
	let mut file = File::open(path).map_err(fault_of)?;
	let mut hasher = Hash32::hasher();
	io::copy(&mut file, &mut hasher).map_err(fault_of)?;
	Ok(hasher.finalize())
}

fn fault_of(error: io::Error) -> LaunchFault {
	if error.kind() == io::ErrorKind::NotFound {
		LaunchFault::Missing
	} else {
		LaunchFault::Refused(LaunchRefusal::Unreadable)
	}
}

#[cfg(all(test, unix))]
mod gate_tests {
	use std::{ffi::OsStr, fs};

	use omp_contract::delegated::{
		DelegatedExecutor, DelegatedPolicy, ExecutionMode, ExecutorError, LaunchRefusal,
		SessionRequest, UnknownAuth,
	};

	use super::*;
	use crate::acp_client::AcpExecutor;

	fn request(dir: &Path) -> SessionRequest {
		SessionRequest {
			mode:         ExecutionMode::CliManaged,
			workdir:      dir.to_path_buf(),
			policy:       DelegatedPolicy::STRICTEST,
			resume:       None,
			unknown_auth: UnknownAuth::Proceed,
		}
	}

	/// Opens a session through the real `open`, returning the refusal it gave,
	/// if any. The fake agent never speaks ACP, so a successful spawn still
	/// ends in a handshake error; only the refusal is asserted here.
	async fn refusal_of(executor: &AcpExecutor, dir: &Path) -> Option<ExecutorError> {
		let session_request = request(dir);
		executor.open(&session_request).await.err()
	}

	#[tokio::test]
	async fn an_interpreter_is_refused_at_open_and_never_spawned() {
		let dir = tempfile::tempdir().expect("dir");
		let executor = AcpExecutor::new("/bin/sh", ["-c", "exit 0"])
			.with_launch(ApprovedProgram::approve(OsStr::new("/bin/sh")));
		let error = refusal_of(&executor, dir.path()).await.expect("refused");
		assert!(
			matches!(error, ExecutorError::LaunchRefused { reason: LaunchRefusal::Interpreter, .. }),
			"{error:?}"
		);
	}

	#[tokio::test]
	async fn a_binary_swapped_after_approval_is_refused_before_it_runs() {
		let dir = tempfile::tempdir().expect("dir");
		let agent = dir.path().join("omp-fake-agent");
		let marker = dir.path().join("ran");
		let script = |tag: &str| format!("#!/bin/sh\necho {tag} >> '{}'\nexit 0\n", marker.display());
		fs::write(&agent, script("approved")).expect("write");
		fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
			.expect("chmod");
		let approved = ApprovedProgram::approve(agent.as_os_str()).expect("approved");
		let executor =
			AcpExecutor::new(agent.clone(), std::iter::empty::<&str>()).with_launch(Ok(approved));

		// The untouched file runs: the marker proves the spawn happened.
		let _ = refusal_of(&executor, dir.path()).await;
		assert!(marker.exists(), "the approved binary should have run");

		// Swap the bytes; the re-check must refuse before any spawn.
		fs::write(&agent, script("swapped")).expect("rewrite");
		fs::remove_file(&marker).expect("clear marker");
		let error = refusal_of(&executor, dir.path()).await.expect("refused");
		assert!(
			matches!(error, ExecutorError::LaunchRefused { reason: LaunchRefusal::DigestChanged, .. }),
			"{error:?}"
		);
		assert!(!marker.exists(), "a swapped binary must not run");
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::os::unix::fs::{PermissionsExt, symlink};

	use super::*;

	fn write_executable(path: &Path, body: &str) {
		fs::write(path, body).expect("write");
		fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
	}

	const fn refused(reason: LaunchRefusal) -> LaunchFault {
		LaunchFault::Refused(reason)
	}

	#[test]
	fn an_interpreter_is_refused_as_the_program() {
		for name in
			["sh", "/bin/bash", "python3.12", "node20", "env", "/usr/bin/env", "Perl", "pwsh.exe"]
		{
			let result = ApprovedProgram::approve_in(OsStr::new(name), None);
			assert_eq!(result.err(), Some(refused(LaunchRefusal::Interpreter)), "{name}");
		}
	}

	#[test]
	fn a_symlink_that_points_at_an_interpreter_is_refused() {
		let dir = tempfile::tempdir().expect("dir");
		let shell = dir.path().join("sh");
		write_executable(
			&shell,
			"#!/bin/sh
exit 0
",
		);
		let agent = dir.path().join("agent");
		symlink(&shell, &agent).expect("symlink");
		let result = ApprovedProgram::approve_in(agent.as_os_str(), None);
		assert_eq!(result.err(), Some(refused(LaunchRefusal::Interpreter)));
	}

	#[test]
	fn a_program_that_is_not_an_interpreter_is_approved_with_its_digest() {
		let dir = tempfile::tempdir().expect("dir");
		let body = "#!/bin/sh\nexit 0\n";
		let file = dir.path().join("omp-fake-agent");
		write_executable(&file, body);
		let approved = ApprovedProgram::approve_in(file.as_os_str(), None).expect("approved");
		assert_eq!(approved.path(), fs::canonicalize(&file).expect("canonical"));
		assert_eq!(approved.digest(), &Hash32::sum(body));
	}

	#[test]
	fn a_bare_name_resolves_once_to_a_canonical_absolute_path() {
		let dir = tempfile::tempdir().expect("dir");
		let file = dir.path().join("omp-fake-agent");
		write_executable(&file, "#!/bin/sh\nexit 0\n");
		let approved =
			ApprovedProgram::approve_in(OsStr::new("omp-fake-agent"), Some(dir.path().as_os_str()))
				.expect("approved");
		assert!(approved.path().is_absolute());
		assert_eq!(approved.path(), fs::canonicalize(&file).expect("canonical"));
	}

	#[test]
	fn the_search_path_never_reaches_the_current_directory() {
		for search in ["", ".", "relative/dir"] {
			let result =
				ApprovedProgram::approve_in(OsStr::new("omp-fake-agent"), Some(OsStr::new(search)));
			assert_eq!(result.err(), Some(LaunchFault::Missing), "{search:?}");
		}
	}

	#[tokio::test]
	async fn a_swapped_binary_fails_the_digest_recheck() {
		let dir = tempfile::tempdir().expect("dir");
		let file = dir.path().join("omp-fake-agent");
		write_executable(&file, "#!/bin/sh\nexit 0\n");
		let approved = ApprovedProgram::approve_in(file.as_os_str(), None).expect("approved");
		assert_eq!(approved.verify().await, Ok(()));
		write_executable(&file, "#!/bin/sh\necho swapped\n");
		assert_eq!(approved.verify().await, Err(LaunchFault::Refused(LaunchRefusal::DigestChanged)));
	}

	#[tokio::test]
	async fn a_removed_binary_fails_the_recheck_as_missing() {
		let dir = tempfile::tempdir().expect("dir");
		let file = dir.path().join("omp-fake-agent");
		write_executable(&file, "#!/bin/sh\nexit 0\n");
		let approved = ApprovedProgram::approve_in(file.as_os_str(), None).expect("approved");
		fs::remove_file(&file).expect("remove");
		assert_eq!(approved.verify().await, Err(LaunchFault::Missing));
	}
}
