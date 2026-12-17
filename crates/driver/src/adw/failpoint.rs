//! Named crash points in the dispatch and settle sequence (ADR 0051 R6).
//!
//! A crash-point test stops the driver loop where a process could be killed,
//! drops the journal handle and resumes what the journal recorded. The seam is
//! an optional argument of [`super::run_with`] and [`super::resume_with`].
//! Production passes `None`, so it needs no `cfg(test)` gate and a run that
//! does not pass one cannot be affected.
use std::error::Error as StdError;

use super::Error;

/// A place in the dispatch and settle sequence where a process may die.
///
/// R6 merges the moment after the settle append with the moment before the
/// settle is applied to the in-memory run: no durable record separates them,
/// so one point names both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Failpoint {
	/// The dispatch is decided and not yet appended.
	BeforeDispatchAppend,
	/// The dispatch is appended and the host has not run.
	AfterDispatchAppend,
	/// The host finished and the settle is not yet appended.
	BeforeSettleAppend,
	/// The settle is appended and the run has not applied it.
	AfterSettleAppend,
}

/// Decides whether the process dies at a failpoint.
pub trait Failpoints: Sync {
	/// Whether the process stops at `point`.
	fn crash_at(&self, point: Failpoint) -> bool;
}

/// Stops the loop at `point` when `failpoints` says the process dies there.
pub(super) fn crash<E: StdError + 'static>(
	failpoints: Option<&dyn Failpoints>,
	point: Failpoint,
) -> Result<(), Error<E>> {
	if failpoints.is_some_and(|failpoints| failpoints.crash_at(point)) {
		Err(Error::Crashed(point))
	} else {
		Ok(())
	}
}
