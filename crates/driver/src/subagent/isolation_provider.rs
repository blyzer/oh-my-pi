//! ADR 0007 OV2: which isolation provider a subagent view is requested from.
//!
//! The opt-in setting is `sv_task_isolation_provider`. Unset, the create
//! request names no provider and the environment serves the built-in clone
//! view. Set, it names a provider id and the environment either serves it or
//! refuses; the refusal reaches the caller as
//! [`SpawnError::IsolationProviderUnavailable`], never as a silent built-in
//! view.

use omp_core::Str;
use omp_env::ClientError;
use omp_proto::env::v1::{CreateWorktree, ProtocolErrorCode};

use super::spawn::SpawnError;

/// The create request for subagent `id`, naming `provider` when the opt-in
/// setting selected one.
pub(crate) fn create_request(id: &Str, provider: Option<&str>) -> CreateWorktree {
	CreateWorktree {
		name:      format!("subagent-{id}"),
		base:      None,
		paths:     Vec::new(),
		owner_pid: std::process::id(),
		provider:  provider.map(str::to_owned),
		props:     None,
	}
}

/// Classifies a failed create. When a provider was requested and the
/// environment answered `Unsupported`, the provider is unavailable; any other
/// failure stays an environment failure.
pub(crate) fn classify_create_failure(provider: Option<&str>, error: ClientError) -> SpawnError {
	match (provider, error) {
		(Some(provider), ClientError::Protocol(refusal))
			if refusal.code == ProtocolErrorCode::Unsupported as i32 =>
		{
			SpawnError::IsolationProviderUnavailable {
				provider: Str::from(provider),
				reason:   Str::new(refusal.message),
			}
		},
		(_, error) => SpawnError::Environment(error),
	}
}

#[cfg(test)]
mod tests {
	use omp_proto::env::v1::ProtocolError;

	use super::*;

	fn refusal(code: ProtocolErrorCode) -> ClientError {
		ClientError::Protocol(ProtocolError {
			code:    code as i32,
			message: "isolation provider \"alt-view\" is not available".to_owned(),
			props:   None,
		})
	}

	#[test]
	fn the_default_request_selects_the_builtin_view() {
		let request = create_request(&Str::from("child"), None);
		assert_eq!(request.provider, None, "no opt-in names no provider");
		assert_eq!(request.name, "subagent-child");
	}

	#[test]
	fn an_opted_in_request_names_the_provider() {
		let request = create_request(&Str::from("child"), Some("alt-view"));
		assert_eq!(request.provider.as_deref(), Some("alt-view"));
	}

	#[test]
	fn an_absent_provider_is_a_typed_refusal_not_a_fallback() {
		let error =
			classify_create_failure(Some("alt-view"), refusal(ProtocolErrorCode::Unsupported));
		match error {
			SpawnError::IsolationProviderUnavailable { provider, reason } => {
				assert_eq!(provider.as_str(), "alt-view");
				assert!(reason.as_str().contains("not available"), "{reason}");
			},
			other => panic!("an absent provider must be a typed refusal, got {other:?}"),
		}
	}

	#[test]
	fn a_failure_without_an_opt_in_stays_an_environment_failure() {
		let error = classify_create_failure(None, refusal(ProtocolErrorCode::Unsupported));
		assert!(matches!(error, SpawnError::Environment(_)), "{error:?}");
		let other = classify_create_failure(Some("alt-view"), refusal(ProtocolErrorCode::Internal));
		assert!(matches!(other, SpawnError::Environment(_)), "{other:?}");
	}
}
