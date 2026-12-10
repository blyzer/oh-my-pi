//! The device root a first-party delegate mounts its `exec` leaves under (ADR
//! 0081, owner decision 2026-12-10).
//!
//! A delegate's parent is the tool `exec_<family>@<family>.<rev>`, so the root
//! its leaves live under is `exec_<family>`: `exec_buildbuddy/start`,
//! `exec_e2b/start`. Every delegate has a root of its own, as `ci_host` and
//! `forge_host` do, so two delegates loaded together claim two names instead of
//! one. The retired shared root `exec` is no delegate root.

/// The prefix every delegate's device root carries.
pub const DELEGATE_ROOT_PREFIX: &str = "exec_";

/// The device root of a delegate of `family`: `exec_<family>`.
#[must_use]
pub fn delegate_root(family: &str) -> String {
	format!("{DELEGATE_ROOT_PREFIX}{family}")
}

/// Whether `root` is a delegate root: the prefix followed by a non-empty
/// family.
#[must_use]
pub fn is_delegate_root(root: &str) -> bool {
	root
		.strip_prefix(DELEGATE_ROOT_PREFIX)
		.is_some_and(|family| !family.is_empty())
}
