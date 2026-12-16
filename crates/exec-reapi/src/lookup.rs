//! Vendor-neutral lookup of an operation a backend already accepted (ADR 0040,
//! window 4).
//!
//! When a caller lost the answer to `Execute`, it holds only a
//! [`RecoveryKey`](omp_exec::RecoveryKey): the invocation identity it sent and
//! the digest of the action it submitted. An [`OperationLookup`] is the
//! service-specific way to turn that pair back into operation names. Nothing
//! here names a vendor: the composing crate supplies the implementation, and
//! this crate decides which candidate, if any, is the operation to watch.
//!
//! A lookup is read-only. It never starts work, and it reports what the
//! service says; the selection rule that rejects a doubtful answer lives in the
//! backend's [`recover`](omp_exec::ExecutionBackend::recover), not in the
//! implementation.

use std::{collections::BTreeSet, future::Future, pin::Pin, sync::Arc};

use omp_core::Str;
use omp_exec::{Digest, ExecutionId, ForeignError, RecoverError, RecoveryKey};

/// What a lookup is asked to find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupQuery {
	/// REAPI instance name the action was submitted to.
	pub instance:      Str,
	/// The invocation identity sent as `tool_invocation_id` on `Execute`.
	pub invocation_id: ExecutionId,
	/// Full digest (hash and size) of the action that was submitted.
	pub action:        Digest,
}

/// One operation a service reports for a [`LookupQuery`].
///
/// The identity fields are optional because a service may omit them. A
/// candidate that lacks either one can never be selected: the backend will not
/// guess which invocation or action an anonymous operation belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionCandidate {
	/// The operation name `WaitExecution` takes.
	pub operation:     String,
	/// The invocation id the service recorded for the operation.
	pub invocation_id: Option<String>,
	/// Lowercase hexadecimal SHA-256 of the action the service recorded.
	pub action_hash:   Option<String>,
}

/// A lookup that could not answer; retrying is safe.
#[derive(Debug, thiserror::Error)]
#[error("execution lookup failed")]
pub struct LookupError {
	#[source]
	source: ForeignError,
}

impl LookupError {
	/// Wraps the failure a lookup implementation met.
	pub fn new<E>(error: E) -> Self
	where
		E: std::error::Error + Send + Sync + 'static,
	{
		Self { source: Arc::new(error) }
	}
}

/// A second lookup was offered to a backend that already has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an operation lookup is already installed")]
pub struct LookupAlreadySet;

/// The future an [`OperationLookup`] returns.
pub type LookupFuture<'a> =
	Pin<Box<dyn Future<Output = Result<Vec<ExecutionCandidate>, LookupError>> + Send + 'a>>;

/// A service-specific way to list the operations recorded for an invocation.
pub trait OperationLookup: Send + Sync + 'static {
	/// Lists every operation the service recorded for `query`.
	///
	/// Return what the service reports, including candidates that do not
	/// match: the backend filters. An empty list means the service knows of
	/// none, and is not an error.
	///
	/// # Errors
	///
	/// [`LookupError`] when the service could not be asked or its answer could
	/// not be read.
	fn candidates<'a>(&'a self, query: &'a LookupQuery) -> LookupFuture<'a>;
}

/// The longest operation name `recover` will hand to `WaitExecution`, in bytes.
const MAX_OPERATION_NAME_BYTES: usize = 1024;

/// Whether `name` is plausibly an operation name: not empty, not oversized and
/// free of control characters, so a hostile answer cannot reach the wire.
fn plausible_operation_name(name: &str) -> bool {
	!name.is_empty() && name.len() <= MAX_OPERATION_NAME_BYTES && !name.chars().any(char::is_control)
}

/// Picks the one operation `candidates` identify for `key`.
///
/// A candidate matches only when it reports the key's invocation id and the
/// lowercase hexadecimal hash of the key's action, both exactly, and its
/// operation name is plausible. A candidate that omits either identity field
/// never matches. The same operation listed twice counts once; two different
/// matching operations are ambiguous and none is chosen.
///
/// # Errors
///
/// [`RecoverError::NotFound`] when nothing matches and
/// [`RecoverError::Ambiguous`] when more than one distinct operation does.
pub(crate) fn select_operation(
	key: &RecoveryKey,
	candidates: &[ExecutionCandidate],
) -> Result<Str, RecoverError> {
	let hash = key.action.hash.to_hex();
	let names: BTreeSet<&str> = candidates
		.iter()
		.filter(|candidate| {
			candidate.invocation_id.as_deref() == Some(key.id.as_str())
				&& candidate.action_hash.as_deref() == Some(hash.as_str())
				&& plausible_operation_name(&candidate.operation)
		})
		.map(|candidate| candidate.operation.as_str())
		.collect();
	let names: Vec<&str> = names.into_iter().collect();
	match names.as_slice() {
		[] => Err(RecoverError::NotFound),
		[name] => Ok(Str::new(*name)),
		many => Err(RecoverError::Ambiguous { candidates: many.len() }),
	}
}
