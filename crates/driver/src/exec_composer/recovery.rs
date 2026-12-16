//! The resume connection that may look an accepted execution up again (ADR
//! 0040, window 4).
//!
//! A job whose submission outcome is unknown holds a [`RecoveryKey`] and no
//! handle. Finding its operation again needs one read-only request to the
//! service that accepted it. That request is made by the delegate extension the
//! operator already admitted, through the `lookup` leaf under its
//! `exec_<family>` device root, and this module composes exactly that and
//! nothing wider:
//!
//! * The operator names the one request recovery may carry the credential on
//!   ([`SV_EXEC_RECOVERY_OPERATION`], `METHOD /path`). It is operator-only and
//!   never settable from a project, and core names no vendor: the value is
//!   data. Empty, nothing is composed and `recover` reports `Unavailable`.
//! * The extension is composed through normal admission, from the operator's
//!   user layer only, and only when the workspace is trusted. Its credential
//!   grants are narrowed by intersection ([`CredentialGrants::narrowed_to`]),
//!   so the credential can be placed on that one request and on no other,
//!   whatever else the operator granted the extension for ordinary delegated
//!   runs.
//! * [`DeviceOperationLookup`] calls only `exec_<family>/lookup` through
//!   `InvokeDevice`. No approval route is bound to the connection, so a leaf
//!   the host pins to a prompt (`start`) is refused rather than asked.
//!
//! Neither path can start work: the REAPI backend's `recover` never calls
//! `Execute`, the lookup leaf cannot reach the Run API, and egress refuses the
//! Run API for lack of a grant.

use std::{
	path::PathBuf,
	sync::atomic::{AtomicU64, Ordering},
};

use omp_envd::{
	exec_settings::{SV_SANDBOX_MODE, SV_SANDBOX_WRITABLE_ROOTS},
	worker::ExtHostSpec,
};
use omp_exec_reapi::lookup::{
	ExecutionCandidate, LookupError, LookupFuture, LookupQuery, OperationLookup,
};
use omp_ext::{credential_grant::CredentialOperation, workspace_trust::WorkspaceTrust};
use serde_json::{Value, json};

use super::*;
use crate::{
	discovery::{
		CL_DISABLED_EXTENSIONS,
		native::{
			NativeAdmissionOptions, NativeControlGrantOptions, NativeLoadMode, SandboxProbe,
			admit_native_extensions_contained_with_control,
		},
	},
	placement_credentials::{PlacementAccounts, bind_placement_with_client},
};

omp_con::var! {
	/// The one request recovery may place the operator's remote credential on,
	/// written `METHOD /path`, for example
	/// `POST /rpc/BuildBuddyService/GetExecution`. Empty composes no lookup, and a
	/// job whose submission outcome is unknown stays that way. Operator-only: a
	/// repository's `.omp` overlay cannot set it, because only `PROJECT`-flagged
	/// convars are settable from one.
	pub static SV_EXEC_RECOVERY_OPERATION = sv_exec_recovery_operation: Str {
		default: Str::default(), flags: archive,
	};
}

/// The most executions one lookup answer may list before it is refused whole.
const MAX_LOOKUP_ROWS: usize = 256;

/// The longest a single lookup may take, in milliseconds.
const LOOKUP_DEADLINE_MS: u64 = 30_000;

/// Counter for the invocation ids of lookup calls.
static LOOKUP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Where a recovery lookup leases the operator's stored key (ADR 0075).
///
/// The Environment host places the key on the extension's granted request at
/// egress. The extension never holds it.
#[derive(Clone)]
pub struct RecoveryPlacement {
	accounts:        Arc<dyn PlacementAccounts>,
	credentials:     Arc<dyn omp_envd::forge_url::CredentialAuthority>,
	client:          Option<omp_http::Client>,
	host_executable: Option<PathBuf>,
}

impl RecoveryPlacement {
	/// Reads stored accounts from `accounts` and leases through `credentials`.
	#[must_use]
	pub fn new(
		accounts: Arc<dyn PlacementAccounts>,
		credentials: Arc<dyn omp_envd::forge_url::CredentialAuthority>,
	) -> Self {
		Self { accounts, credentials, client: None, host_executable: None }
	}

	/// Sends placed requests through `client` instead of the host's own.
	#[must_use]
	pub fn with_client(mut self, client: omp_http::Client) -> Self {
		self.client = Some(client);
		self
	}

	/// Runs the composed extension's host from `executable` instead of the
	/// current executable.
	///
	/// A test process is not the `omp` binary that hosts extension workers, so
	/// it names one. Production leaves this unset.
	#[must_use]
	pub fn with_host_executable(mut self, executable: PathBuf) -> Self {
		self.host_executable = Some(executable);
		self
	}

	fn bind(&self, slot: &omp_envd::placement::PlacementAuthority, data_dir: &Path) {
		bind_placement_with_client(
			slot,
			data_dir,
			Arc::clone(&self.accounts),
			Arc::clone(&self.credentials),
			self.client.clone(),
		);
	}
}

/// Why a lookup call produced no usable answer. Retrying is safe.
#[derive(Debug, thiserror::Error)]
pub enum DeviceLookupError {
	/// The device call failed.
	#[error("lookup device call failed")]
	Transport(#[source] omp_env::ClientError),
	/// The leaf answered, but not in the contract's shape.
	#[error("lookup device reply is malformed")]
	Malformed,
	/// The leaf listed more executions than recovery will weigh.
	#[error("lookup device listed more executions than recovery will weigh")]
	TooMany,
}

/// Lists the operations a delegate extension's `exec_<family>/lookup` leaf
/// reports for an invocation and action digest.
///
/// It names no vendor and sends nothing but the identity the key holds. It
/// reports what the leaf says, including rows that do not match: the REAPI
/// backend selects among them.
pub struct DeviceOperationLookup {
	client: EnvClient,
	parent: DelegateParent,
}

impl DeviceOperationLookup {
	/// A lookup that calls `parent`'s `lookup` leaf through `client`.
	#[must_use]
	pub const fn new(client: EnvClient, parent: DelegateParent) -> Self {
		Self { client, parent }
	}

	async fn list(&self, query: &LookupQuery) -> Result<Vec<ExecutionCandidate>, DeviceLookupError> {
		let path = self.parent.leaf_path("lookup");
		let seq = LOOKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
		let args = json!({
			"invocation_id": query.invocation_id.as_str(),
			"action_digest_hash": query.action.hash.to_hex().as_str(),
			"action_digest_size": query.action.size,
			"instance": query.instance.as_str(),
		});
		let request = omp_env::frame::InvokeDevice {
			invocation_id: format!("recovery-{path}-{seq}"),
			path,
			rev: self.parent.revision().to_string(),
			deadline_ms: LOOKUP_DEADLINE_MS,
			args: Bytes::from(serde_json::to_vec(&args).map_err(|_| DeviceLookupError::Malformed)?),
			..Default::default()
		};
		let result = self
			.client
			.invoke_device(request)
			.await
			.map_err(DeviceLookupError::Transport)?;
		parse_candidates(&result.result_json)
	}
}

impl OperationLookup for DeviceOperationLookup {
	fn candidates<'a>(&'a self, query: &'a LookupQuery) -> LookupFuture<'a> {
		Box::pin(async move { self.list(query).await.map_err(LookupError::new) })
	}
}

/// Reads the `lookup` leaf's reply: `{"executions": [{execution_id,
/// invocation_id?, action_digest_hash?}]}`.
///
/// An answer that is not that shape, or that lists more rows than recovery
/// weighs, is refused whole and never read as "nothing found".
fn parse_candidates(reply: &[u8]) -> Result<Vec<ExecutionCandidate>, DeviceLookupError> {
	let value: Value = serde_json::from_slice(reply).map_err(|_| DeviceLookupError::Malformed)?;
	let rows = value
		.get("executions")
		.and_then(Value::as_array)
		.ok_or(DeviceLookupError::Malformed)?;
	if rows.len() > MAX_LOOKUP_ROWS {
		return Err(DeviceLookupError::TooMany);
	}
	rows
		.iter()
		.map(|row| -> Result<ExecutionCandidate, DeviceLookupError> {
			let text = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_owned);
			Ok(ExecutionCandidate {
				operation:     text("execution_id").ok_or(DeviceLookupError::Malformed)?,
				invocation_id: text("invocation_id"),
				action_hash:   text("action_digest_hash"),
			})
		})
		.collect()
}

/// The request the operator allowed recovery to carry the credential on.
///
/// `Ok(None)` when the setting is empty.
///
/// # Errors
///
/// [`RemoteError::InvalidRecoveryOperation`] for a value that is not
/// `METHOD /path` with an uppercase method and a plain absolute path.
pub(crate) fn recovery_operation(ctx: &Ctx) -> Result<Option<CredentialOperation>, RemoteError> {
	let setting = SV_EXEC_RECOVERY_OPERATION.get(ctx);
	let value = setting.as_str().trim();
	if value.is_empty() {
		return Ok(None);
	}
	let (method, path) = value
		.split_once(char::is_whitespace)
		.ok_or(RemoteError::InvalidRecoveryOperation)?;
	CredentialOperation::new(method.trim(), path.trim())
		.map(Some)
		.map_err(|_| RemoteError::InvalidRecoveryOperation)
}

/// One extension composed for a lookup: its spec with grants narrowed to the
/// recovery operation, and the delegate parent whose `lookup` leaf is called.
struct LookupComposition {
	spec:   ExtHostSpec,
	parent: DelegateParent,
}

/// Keeps the specs that declare exactly one delegate parent and still hold a
/// grant after narrowing to `operation`, with their CONTROL grants dropped.
fn narrow_candidates(
	specs: impl IntoIterator<Item = ExtHostSpec>,
	operation: &CredentialOperation,
) -> Vec<LookupComposition> {
	specs
		.into_iter()
		.filter_map(|mut spec| {
			let declared = DelegateParent::declared_by(std::slice::from_ref(&spec));
			let [parent] = &*declared else {
				return None;
			};
			let parent = parent.clone();
			spec.credential_grants = spec.credential_grants.narrowed_to(operation);
			if spec.credential_grants.is_empty() {
				return None;
			}
			// A lookup needs no CONTROL: whatever the operator granted for ordinary runs
			// stays out of this composition.
			spec.control_grants.clear();
			Some(LookupComposition { spec, parent })
		})
		.collect()
}

/// Composes the one admitted extension whose grants cover `operation`, or
/// nothing.
///
/// Nothing when the workspace is not trusted, when no user extension declares a
/// delegate and holds a covering grant, or when more than one does: recovery
/// then reports `Unavailable` and the job stays attachable. This never fails
/// the connection, so an unmet condition cannot be mistaken for "not found".
fn compose_lookup(
	ctx: &Ctx,
	root: &Path,
	data_dir: &Path,
	operation: &CredentialOperation,
) -> Option<LookupComposition> {
	if evaluate_workspace(data_dir, root).trust() != WorkspaceTrust::Trusted {
		tracing::warn!("recovery lookup not composed: the workspace is not trusted");
		return None;
	}
	let Some(home) = omp_core::dirs::home_dir() else {
		tracing::warn!("recovery lookup not composed: the home directory is unknown");
		return None;
	};
	let writable_roots = SV_SANDBOX_WRITABLE_ROOTS
		.get(ctx)
		.into_iter()
		.map(|path| PathBuf::from(path.as_str()))
		.collect::<Vec<_>>();
	let probe = || omp_envd::admission::probe_sandbox(ctx, root).confines();
	let control = NativeControlGrantOptions {
		data_dir,
		sandbox_mode: SV_SANDBOX_MODE.get(ctx),
		writable_roots: &writable_roots,
		sandbox_available: SandboxProbe::lazy(&probe),
	};
	let disabled = CL_DISABLED_EXTENSIONS.get(ctx);
	// Only the operator's user layer: no workspace root and no explicit root.
	let report = admit_native_extensions_contained_with_control(
		root,
		&home,
		NativeAdmissionOptions {
			explicit_roots:    &[],
			mode:              NativeLoadMode::Merge,
			include_workspace: false,
			setting_overrides: &[],
			disabled:          &disabled,
		},
		&control,
	);
	for error in &report.errors {
		tracing::debug!(%error, "a user extension was not admitted for the recovery lookup");
	}
	let mut composed = narrow_candidates(
		report
			.extensions
			.into_iter()
			.map(|extension| extension.spec),
		operation,
	);
	match composed.len() {
		1 => composed.pop(),
		0 => {
			tracing::warn!(
				"recovery lookup not composed: no admitted delegate extension holds a credential \
				 grant covering the recovery operation"
			);
			None
		},
		count => {
			tracing::warn!(
				count,
				"recovery lookup not composed: more than one admitted delegate extension holds a \
				 covering credential grant"
			);
			None
		},
	}
}

impl ResumeConnection {
	/// Connects the backend `key` names at the configured destination, able to
	/// look the accepted operation up again when the operator configured that.
	///
	/// Call it only after the job's journaled destination matched
	/// [`ExecutionSettings::destination_identity`]. When
	/// [`SV_EXEC_RECOVERY_OPERATION`] is set, the workspace is trusted, a
	/// `placement` is given, and exactly one admitted delegate extension holds a
	/// grant covering the operation, that extension is composed with its grants
	/// narrowed to the operation and the backend gets a
	/// [`DeviceOperationLookup`] over it. Otherwise nothing extra is composed
	/// and the backend's `recover` reports `Unavailable`.
	///
	/// # Errors
	///
	/// Refuses a key that names another backend before anything starts, refuses
	/// when remote execution is not accepted, rejects a malformed recovery
	/// operation, and returns the profile, Environment, credential, or
	/// connection failure.
	pub async fn open_recovery(
		settings: &ExecutionSettings,
		key: &RecoveryKey,
		ctx: Arc<Ctx>,
		root: &Path,
		data_dir: &Path,
		cancel: &CancellationToken,
		placement: Option<&RecoveryPlacement>,
	) -> Result<Self, RemoteError> {
		settings.require_accepted()?;
		let composed = match (recovery_operation(&ctx)?, placement) {
			(Some(operation), Some(placement)) => compose_lookup(&ctx, root, data_dir, &operation)
				.map(|mut composed| {
					composed
						.spec
						.host_executable
						.clone_from(&placement.host_executable);
					(composed, placement)
				}),
			_ => None,
		};
		let extensions: Vec<ExtHostSpec> = composed
			.iter()
			.map(|(composed, _)| composed.spec.clone())
			.collect();
		let connection =
			Self::connect_to(settings, &key.backend, ctx, root, data_dir, cancel, extensions).await?;
		if let (Some((composed, placement)), Some(environment)) =
			(composed, connection.environment.as_ref())
		{
			placement.bind(&environment.placement_authority(), data_dir);
			let lookup = DeviceOperationLookup::new(environment.client().clone(), composed.parent);
			if connection.backend.with_lookup(Arc::new(lookup)).is_err() {
				tracing::debug!("the resume backend already had an operation lookup");
			}
		}
		Ok(connection)
	}

	/// The project Environment composed for a recovery lookup, if any.
	///
	/// `None` when nothing was composed: the setting is empty, the workspace is
	/// untrusted, or no single extension holds a covering grant. Acceptance
	/// tests use it to prove that no extension host was started.
	#[must_use]
	pub const fn environment(&self) -> Option<&omp_envd::ProjectEnvironment> {
		self.environment.as_ref()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_recovery_operation_is_empty_unless_the_operator_sets_it() {
		let ctx = Ctx::new();
		assert!(SV_EXEC_RECOVERY_OPERATION.get(&ctx).is_empty());
		assert_eq!(recovery_operation(&ctx).unwrap(), None);
		SV_EXEC_RECOVERY_OPERATION
			.set(&ctx, Str::new_static("   "))
			.unwrap();
		assert_eq!(recovery_operation(&ctx).unwrap(), None, "blank is unset");
	}

	#[test]
	fn the_recovery_operation_parses_a_method_and_an_absolute_path() {
		let ctx = Ctx::new();
		SV_EXEC_RECOVERY_OPERATION
			.set(&ctx, Str::new_static("POST /rpc/BuildBuddyService/GetExecution"))
			.unwrap();
		let operation = recovery_operation(&ctx).unwrap().expect("set");
		assert_eq!(operation.method.as_str(), "POST");
		assert_eq!(operation.path_prefix.as_str(), "/rpc/BuildBuddyService/GetExecution");
		SV_EXEC_RECOVERY_OPERATION
			.set(&ctx, Str::new_static("  POST   /rpc/x  "))
			.unwrap();
		assert_eq!(
			recovery_operation(&ctx)
				.unwrap()
				.expect("set")
				.path_prefix
				.as_str(),
			"/rpc/x",
			"surrounding whitespace is trimmed"
		);
	}

	#[test]
	fn a_malformed_recovery_operation_is_refused_not_ignored() {
		for value in [
			"POST",
			"/rpc/x",
			"post /rpc/x",
			"* /rpc/x",
			"POST rpc/x",
			"POST /rpc/*",
			"POST /rpc/../api",
			"POST /rpc/x?y=1",
			"POST /rpc/x%2fy",
		] {
			let ctx = Ctx::new();
			SV_EXEC_RECOVERY_OPERATION
				.set(&ctx, Str::new(value))
				.unwrap();
			assert!(
				matches!(recovery_operation(&ctx), Err(RemoteError::InvalidRecoveryOperation)),
				"{value:?}"
			);
		}
	}

	#[test]
	fn the_lookup_reply_is_read_as_candidates() {
		let reply = br#"{"executions":[
			{"execution_id":"op/1","invocation_id":"inv","action_digest_hash":"ab"},
			{"execution_id":"op/2"}
		]}"#;
		let rows = parse_candidates(reply).expect("well formed");
		assert_eq!(rows.len(), 2);
		assert_eq!(rows[0].operation, "op/1");
		assert_eq!(rows[0].invocation_id.as_deref(), Some("inv"));
		assert_eq!(rows[0].action_hash.as_deref(), Some("ab"));
		assert_eq!(rows[1].invocation_id, None, "an identity the leaf omitted stays omitted");
		assert_eq!(parse_candidates(br#"{"executions":[]}"#).unwrap(), Vec::new());
	}

	#[test]
	fn a_lookup_reply_out_of_shape_is_refused_whole() {
		for reply in [
			&b""[..],
			b"null",
			b"[]",
			br#"{}"#,
			br#"{"executions":{}}"#,
			br#"{"executions":[{"invocation_id":"inv"}]}"#,
			br#"{"executions":[{"execution_id":7}]}"#,
			br#"{"executions":[1]}"#,
		] {
			assert!(
				matches!(parse_candidates(reply), Err(DeviceLookupError::Malformed)),
				"{}",
				String::from_utf8_lossy(reply)
			);
		}
		let row = r#"{"execution_id":"op"}"#;
		let many = format!(r#"{{"executions":[{}]}}"#, vec![row; MAX_LOOKUP_ROWS + 1].join(","));
		assert!(matches!(parse_candidates(many.as_bytes()), Err(DeviceLookupError::TooMany)));
	}

	#[test]
	fn an_untrusted_workspace_composes_no_lookup() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path().join("project");
		std::fs::create_dir_all(&root).unwrap();
		let operation =
			CredentialOperation::new("POST", "/rpc/BuildBuddyService/GetExecution").unwrap();
		// No trust decision was ever made for this workspace, which fails closed.
		assert!(compose_lookup(&Ctx::new(), &root, &temp.path().join("data"), &operation).is_none());
		assert!(!temp.path().join("data").exists(), "nothing was prepared on the way");
	}
}
