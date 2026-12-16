//! Vendor-neutral recovery vocabulary for an execution whose submission outcome
//! is unknown (ADR 0040, window 4).
//!
//! A [`RecoveryKey`] is journaled with the request, before the submission
//! marker and before any `Execute`. It names the work well enough for a backend
//! to look the accepted operation up again, and is deliberately separate from
//! the [`ReattachHandle`] that names an operation the backend already
//! accepted: a key is never a handle. It carries no credential.

use omp_core::Str;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

use crate::{
	backend::CachePolicy,
	digest::Digest,
	error::{ExecutionError, ForeignError},
	handle::ReattachHandle,
	ids::{BackendId, ExecutionId},
};

/// Version of the recovery key stored in the session journal.
///
/// An unknown value fails to decode, so a journal written by a newer build is
/// refused rather than guessed at.
#[derive(
	Debug,
	Clone,
	Copy,
	PartialEq,
	Eq,
	Hash,
	Display,
	EnumString,
	IntoStaticStr,
	Serialize,
	Deserialize,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum RecoverySchema {
	/// The first journaled key shape.
	V1,
}

/// Backend-neutral identity of work that may have been accepted by a backend.
///
/// Binds the backend, the invocation identity sent on `Execute`, the full
/// action digest, the instance, and the cache policy in force at submission.
/// It holds no credential. Decoding fails closed on an unknown schema, an
/// unknown field, or a missing field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryKey {
	/// Key schema version.
	pub schema:   RecoverySchema,
	/// Backend that was asked to run the work.
	pub backend:  BackendId,
	/// Execution identity the caller minted; the invocation id sent on
	/// `Execute`.
	pub id:       ExecutionId,
	/// Full digest (hash and size) of the action that was submitted.
	pub action:   Digest,
	/// Backend instance the work was submitted to.
	pub instance: Str,
	/// Action-cache policy in force at submission.
	pub cache:    CachePolicy,
}

impl RecoveryKey {
	/// Creates a key with the current schema.
	#[must_use]
	pub const fn new(
		backend: BackendId,
		id: ExecutionId,
		action: Digest,
		instance: Str,
		cache: CachePolicy,
	) -> Self {
		Self { schema: RecoverySchema::V1, backend, id, action, instance, cache }
	}
}

/// Why a backend could not recover an accepted operation from a key.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
	/// The backend has no way to look an accepted operation up.
	#[error("backend cannot look up an accepted execution")]
	Unavailable,
	/// The key names another backend.
	#[error("recovery key names another backend")]
	KeyMismatch {
		/// The backend asked to recover.
		expected: BackendId,
		/// The backend the key names.
		found:    BackendId,
	},
	/// The lookup found no operation for the key.
	#[error("no accepted execution matches the recovery key")]
	NotFound,
	/// More than one distinct operation matches the key.
	#[error("recovery key matches more than one execution")]
	Ambiguous {
		/// Number of distinct operations that matched.
		candidates: usize,
	},
	/// The lookup failed; retrying is safe.
	#[error("execution lookup failed")]
	Lookup(#[source] ForeignError),
	/// An operation was found but watching it could not be opened.
	#[error("recovered execution could not be watched")]
	Watch(#[source] ExecutionError),
}

/// A run recovered from a key, with the handle of the operation it watches.
#[derive(Debug)]
pub struct Recovered<R> {
	/// The run watching the discovered operation.
	pub run:    R,
	/// Handle of the discovered accepted operation.
	pub handle: ReattachHandle,
}

#[cfg(test)]
mod tests {
	use std::{
		future::Future,
		pin::pin,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
		task::{Context, Poll, Waker},
		time::Duration,
	};

	use omp_adw::{ApprovalScope, NetworkScope, Posture, Requirement, WriteScope};
	use omp_core::Hash32;
	use serde_json::{Value, json};

	use super::*;
	use crate::{
		BackendCapabilities, CacheSupport, CancelOutcome, CancelSupport, Eligibility,
		ExecutionBackend, ExecutionEvent, ExecutionRequest, ExecutionRun, Intent, OutputSpec,
		Platform, PlatformRequirement, ReattachContext, ResourceRequirements, ResumeSupport,
		ToolchainId, platform::NeedSet,
	};

	fn key() -> RecoveryKey {
		RecoveryKey::new(
			BackendId::new_static("remote"),
			ExecutionId::new_static("run-1"),
			Digest::new(Hash32::new([7; 32]), 42),
			Str::new_static("main"),
			CachePolicy::Off,
		)
	}

	const FIELDS: [&str; 6] = ["schema", "backend", "id", "action", "instance", "cache"];

	fn key_json() -> Value {
		serde_json::to_value(key()).expect("a recovery key encodes")
	}

	fn decodes(value: Value) -> bool {
		serde_json::from_value::<RecoveryKey>(value).is_ok()
	}

	#[test]
	fn recovery_key_round_trips_through_json() {
		for cache in [CachePolicy::Off, CachePolicy::Read, CachePolicy::ReadWrite] {
			let original = RecoveryKey { cache, ..key() };
			let text = serde_json::to_string(&original).expect("a recovery key encodes");
			let decoded: RecoveryKey = serde_json::from_str(&text).expect("a recovery key decodes");
			assert_eq!(decoded, original, "{text}");
		}
		let value = key_json();
		assert_eq!(value["schema"], "v1");
		assert_eq!(value["cache"], "off");
		assert_eq!(serde_json::to_value(CachePolicy::ReadWrite).expect("encodes"), "read-write");
		assert_eq!(key().schema, RecoverySchema::V1);
	}

	#[test]
	fn an_unknown_schema_fails_to_decode() {
		let mut value = key_json();
		value["schema"] = json!("v2");
		assert!(!decodes(value));
	}

	#[test]
	fn an_unknown_field_fails_to_decode() {
		let mut value = key_json();
		value["extra"] = json!(1);
		assert!(!decodes(value));
	}

	#[test]
	fn a_missing_field_fails_to_decode() {
		for field in FIELDS {
			let mut value = key_json();
			value
				.as_object_mut()
				.expect("a key is an object")
				.remove(field);
			assert!(!decodes(value), "decoded without {field}");
		}
	}

	#[test]
	fn a_malformed_field_fails_to_decode() {
		let mut value = key_json();
		value["cache"] = json!("bogus");
		assert!(!decodes(value));
		let mut value = key_json();
		value["action"] = json!("not-a-digest");
		assert!(!decodes(value));
	}

	#[test]
	fn a_recovery_key_serializes_no_credential() {
		// Exhaustive on purpose: adding a field breaks this test and forces a
		// credential review of the new field.
		let RecoveryKey { schema: _, backend: _, id: _, action: _, instance: _, cache: _ } = key();

		let value = key_json();
		let mut names: Vec<&str> = value
			.as_object()
			.expect("a key is an object")
			.keys()
			.map(String::as_str)
			.collect();
		names.sort_unstable();
		let mut expected = FIELDS;
		expected.sort_unstable();
		assert_eq!(names, expected);

		let text = serde_json::to_string(&key())
			.expect("a recovery key encodes")
			.to_lowercase();
		for word in [
			"token",
			"secret",
			"password",
			"passwd",
			"credential",
			"authorization",
			"bearer",
			"api-key",
			"api_key",
			"apikey",
			"x-buildbuddy",
		] {
			assert!(!text.contains(word), "{word} in {text}");
		}
	}

	#[test]
	fn a_recovery_key_is_never_a_reattach_handle() {
		let handle = ReattachHandle::new(
			BackendId::new_static("remote"),
			Str::new_static("operations/42"),
			ExecutionId::new_static("run-1"),
		);
		let handle_json = serde_json::to_value(&handle).expect("a handle encodes");
		assert!(!decodes(handle_json), "a handle decoded as a key");
		assert!(
			serde_json::from_value::<ReattachHandle>(key_json()).is_err(),
			"a key decoded as a handle"
		);
	}

	#[derive(Clone)]
	struct Plain {
		id:           BackendId,
		capabilities: BackendCapabilities,
		starts:       Arc<AtomicUsize>,
	}

	struct NeverRun;

	impl ExecutionRun for NeverRun {
		async fn next_event(&mut self) -> Option<ExecutionEvent> {
			None
		}

		async fn cancel(&self) -> CancelOutcome {
			CancelOutcome::Unsupported
		}

		fn detach(self) -> ReattachHandle {
			ReattachHandle::new(
				BackendId::new_static("plain"),
				Str::new_static("operations/0"),
				ExecutionId::new_static("run-1"),
			)
		}
	}

	impl ExecutionBackend for Plain {
		type Run = NeverRun;

		fn id(&self) -> &BackendId<str> {
			&self.id
		}

		fn capabilities(&self) -> &BackendCapabilities {
			&self.capabilities
		}

		async fn start(&self, _request: ExecutionRequest) -> Result<NeverRun, ExecutionError> {
			self.starts.fetch_add(1, Ordering::SeqCst);
			Ok(NeverRun)
		}

		async fn reattach(
			&self,
			_handle: ReattachHandle,
			_context: ReattachContext,
		) -> Result<NeverRun, ExecutionError> {
			Err(ExecutionError::ResumeUnsupported { backend: self.id.clone() })
		}
	}

	fn plain() -> Plain {
		Plain {
			id:           BackendId::new_static("plain"),
			capabilities: BackendCapabilities {
				platforms:      Arc::new([Platform::LINUX_X86_64]),
				needs:          NeedSet::new(),
				max_timeout:    None,
				action_cache:   CacheSupport::None,
				cancel:         CancelSupport::None,
				resume:         ResumeSupport::Reattach,
				max_blob_bytes: None,
				warm_caches:    false,
				enforced:       Posture {
					write:    WriteScope::WorkspaceWrite,
					network:  NetworkScope::Unrestricted,
					approval: ApprovalScope::Yolo,
				},
			},
			starts:       Arc::new(AtomicUsize::new(0)),
		}
	}

	fn request() -> ExecutionRequest {
		ExecutionRequest {
			id:          ExecutionId::new_static("run-1"),
			intent:      Intent::Test,
			argv:        Arc::new([Str::new_static("just"), Str::new_static("test-pkg")]),
			cwd:         Str::empty(),
			env:         Arc::new([]),
			inputs:      None,
			outputs:     OutputSpec::Logs,
			toolchain:   ToolchainId::new_static("rust:test"),
			caches:      Arc::new([]),
			platform:    PlatformRequirement {
				os:            Platform::LINUX_X86_64.os,
				arch:          Platform::LINUX_X86_64.arch,
				needs_network: true,
				needs:         NeedSet::new(),
			},
			requirement: Requirement::default(),
			resources:   ResourceRequirements::default(),
			eligibility: Eligibility::RemotePreferred,
			timeout:     Duration::from_secs(60),
		}
	}

	/// Polls a future that must already be ready; the defaulted methods are.
	fn ready_output<F: Future>(future: F) -> F::Output {
		let mut future = pin!(future);
		let mut context = Context::from_waker(Waker::noop());
		match future.as_mut().poll(&mut context) {
			Poll::Ready(output) => output,
			Poll::Pending => panic!("a defaulted recovery method must be ready immediately"),
		}
	}

	#[test]
	fn a_backend_without_recovery_issues_no_key() {
		let backend = plain();
		assert!(matches!(ready_output(backend.recovery_key(&request())), Ok(None)));
		assert_eq!(backend.starts.load(Ordering::SeqCst), 0, "recovery_key must never start");
	}

	#[test]
	fn a_backend_without_recovery_cannot_look_up_and_never_starts() {
		let backend = plain();
		let context = ReattachContext {
			outputs:            OutputSpec::Logs,
			remaining_deadline: Duration::from_secs(1),
		};
		let outcome = ready_output(backend.recover(key(), context));
		assert!(matches!(outcome, Err(RecoverError::Unavailable)), "{:?}", outcome.err());
		assert_eq!(backend.starts.load(Ordering::SeqCst), 0, "recover must never start");
	}
}
