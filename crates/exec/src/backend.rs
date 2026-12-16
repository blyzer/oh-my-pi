//! The backend contract: what a backend offers and how a run is driven.
//!
//! The traits are never used as `dyn`: the composing crate holds one enum over
//! its concrete backends and matches on it.

use std::{future::ready, sync::Arc, time::Duration};

use omp_adw::Posture;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

use crate::{
	error::ExecutionError,
	handle::{ReattachHandle, ResumeSupport},
	ids::BackendId,
	platform::{NeedSet, Platform},
	recovery::{RecoverError, Recovered, RecoveryKey},
	request::ExecutionRequest,
	result::ExecutionEvent,
};

/// Whether a backend can answer from an action cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum CacheSupport {
	/// No action cache.
	None,
	/// Cached results can be read.
	Read,
	/// Cached results can be read and written.
	ReadWrite,
}

/// How a backend can stop accepted work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum CancelSupport {
	/// No cancel; the action timeout bounds the work.
	None,
	/// A cancel request whose effect is not confirmed.
	BestEffort,
	/// A cancel the backend confirms.
	Confirmed,
}

/// What a backend offers. `enforced` is what it enforces, never what it
/// intends (ADR 0039 B5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendCapabilities {
	/// Platforms the backend runs.
	pub platforms:    Arc<[Platform]>,
	/// Host capabilities the backend provides.
	pub needs:        NeedSet,
	/// The longest timeout the backend accepts, if bounded.
	pub max_timeout:  Option<Duration>,
	/// Action-cache support.
	pub action_cache: CacheSupport,
	/// Cancel support.
	pub cancel:       CancelSupport,
	/// Resume support for accepted executions.
	pub resume:       ResumeSupport,

	/// The largest blob the backend accepts, if bounded.
	pub max_blob_bytes: Option<u64>,
	/// Whether named caches survive between runs.
	pub warm_caches:    bool,
	/// The posture the backend enforces on a run.
	pub enforced:       Posture,
}

/// Where placement may send requests: the operator's `sv_exec_policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum FallbackPolicy {
	/// Everything local; `RemoteRequired` is unplaceable.
	#[default]
	LocalOnly,
	/// Local first; `RemoteRequired` goes remote.
	LocalPreferred,
	/// `RemotePreferred` and `RemoteRequired` go remote; the rest stays local.
	RemotePreferred,
	/// Remote only; `LocalRequired` is unplaceable.
	RemoteOnly,
}

/// Action-cache use: the operator's `sv_exec_remote_cache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CachePolicy {
	/// Never read or write the action cache.
	#[default]
	Off,
	/// Read cached results; never write.
	Read,
	/// Read and write cached results.
	ReadWrite,
}

/// The operator's execution policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ExecutionPolicy {
	/// Placement and fallback.
	pub fallback: FallbackPolicy,
	/// Action-cache use.
	pub cache:    CachePolicy,
}

/// What a cancel achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum CancelOutcome {
	/// The work stopped.
	Cancelled,
	/// The work had already settled.
	AlreadySettled,
	/// A cancel was sent; the backend did not confirm it.
	Requested,
	/// The backend cannot cancel; the action timeout bounds the work.
	Unsupported,
	/// The cancel request failed; the action timeout bounds the work.
	Failed,
}

/// Parameters needed to resume observing an accepted execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReattachContext {
	/// Outputs requested for the execution.
	pub outputs:            crate::request::OutputSpec,
	/// Time remaining before the execution deadline.
	///
	/// Zero, or a budget that expired while the caller was down, is valid.
	/// The backend still makes one bounded attempt to read the operation and
	/// settles a finished one with its real result; otherwise the run settles
	/// as `EffectsUnknown`.
	pub remaining_deadline: Duration,
}

/// One execution backend: local, remote, or over SSH.
///
/// Cheap to clone (a handle); every async method returns an unboxed future.
pub trait ExecutionBackend: Clone + Send + Sync + 'static {
	/// A run this backend started or reattached to.
	type Run: ExecutionRun;

	/// The operator-given name of this backend.
	fn id(&self) -> &BackendId<str>;

	/// What this backend offers.
	fn capabilities(&self) -> &BackendCapabilities;

	/// Starts `request`.
	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;

	/// Resumes watching a run detached with [`ExecutionRun::detach`].
	fn reattach(
		&self,
		handle: ReattachHandle,
		context: ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;

	/// The key that lets a later process find `request`'s accepted operation
	/// again, or `None` when this backend cannot look one up.
	///
	/// Computed before [`ExecutionBackend::start`], from `request` alone: it
	/// uploads nothing and never contacts the backend. The caller journals the
	/// key before it starts the run. Backends without lookup keep this default.
	fn recovery_key(
		&self,
		_request: &ExecutionRequest,
	) -> impl Future<Output = Result<Option<RecoveryKey>, ExecutionError>> + Send + '_ {
		ready(Ok(None))
	}

	/// Finds the operation a journaled `key` was submitted as and resumes
	/// watching it.
	///
	/// Read-only: it never starts work. Backends without lookup keep this
	/// default, which refuses with [`RecoverError::Unavailable`].
	fn recover(
		&self,
		_key: RecoveryKey,
		_context: ReattachContext,
	) -> impl Future<Output = Result<Recovered<Self::Run>, RecoverError>> + Send + '_ {
		ready(Err(RecoverError::Unavailable))
	}
}

/// One run in progress.
///
/// Dropping a run that was not detached cancels it. [`ExecutionRun::cancel`]
/// is the one explicit cancel path; a caller bridges its cancellation token to
/// it.
pub trait ExecutionRun: Send + 'static {
	/// The next progress event; `None` after [`ExecutionEvent::Settled`].
	fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_;

	/// Asks the backend to stop the work.
	fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_;

	/// Stops watching without cancelling and returns what
	/// [`ExecutionBackend::reattach`] needs to resume.
	fn detach(self) -> ReattachHandle;
}
