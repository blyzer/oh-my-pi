//! Bounded `@tiny`-role chores (ADR 0023).
//!
//! A chore is one completion with no tools and no session. The caller hands a
//! [`ChoreBackend`] one instruction and one text block and parses a bounded
//! answer from the earliest match. Each chore owns its prompt and parser; this
//! module owns the backend contract and the typed failure.

pub mod describe;

use std::{error, future::Future};

use omp_core::Str;
use thiserror::Error;

/// Unboxed single-completion contract every chore runs through.
pub trait ChoreBackend {
	/// Typed inference failure.
	type Error: error::Error + Send + Sync + 'static;

	/// Runs one stable instruction against one text block and returns the raw
	/// reply.
	fn complete(
		&mut self,
		instruction: &'static str,
		text: Str,
	) -> impl Future<Output = Result<Str, Self::Error>> + Send;
}

/// Why a chore produced no usable output. The caller maps every variant to its
/// own deterministic fallback; none of them is a reason to fail the work the
/// chore decorates.
#[derive(Debug, Error)]
pub enum ChoreError<E>
where
	E: error::Error + Send + Sync + 'static,
{
	/// The backend failed.
	#[error("chore backend failed")]
	Backend {
		/// Typed backend source.
		#[source]
		source: E,
	},
	/// The backend exceeded the chore's deadline.
	#[error("chore exceeded its deadline")]
	Timeout,
	/// The input or the reply held no usable text.
	#[error("chore had no usable text")]
	Empty,
}
