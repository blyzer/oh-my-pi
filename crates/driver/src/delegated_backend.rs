//! Delegated execution backend: bridges extension device operations to the
//! `ExecutionBackend` trait.
//!
//! The adapter implements `ExecutionBackend` by delegating to extension device
//! operations via `EnvClient::invoke`. Each device operation (`describe`,
//! `start`, `poll`, `get_log`, `cancel`) is invoked as a tool call, and the
//! response is mapped to the execution contract types.
//!
//! This enables any extension that implements the delegate contract
//! (`docs/research/exec-out-of-core.md` shape C1) to serve as a production
//! execution backend.

use std::{
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use omp_core::{CowBytes, Str, sf};
use omp_env::{ClientError, EnvClient};
use omp_envd::{device_root, worker::ExtHostSpec};
use omp_exec::{
	BackendCapabilities, BackendId, CacheSupport, CancelOutcome, CancelSupport, ExecutionBackend,
	ExecutionError, ExecutionEvent, ExecutionRequest, ExecutionResult, ExecutionRun, Outcome,
	OutputFrame, Platform, ReattachHandle, ResumeSupport, Stream,
};
use serde_json::Value;

use crate::exec_composer::REMOTE_POSTURE;

/// Global counter for invocation IDs.
static INVOCATION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Leaf names of the delegate contract. A delegate mounts them under its own
/// root, `exec_<family>` (ADR 0081, owner decision 2026-12-10), so the device
/// path of `START` for the BuildBuddy delegate is `exec_buildbuddy/start`.
mod device {
	#[cfg(test)]
	pub const DESCRIBE: &str = "describe";
	pub const START: &str = "start";
	pub const POLL: &str = "poll";
	pub const GET_LOG: &str = "get_log";
	pub const CANCEL: &str = "cancel";
}

/// The `exec_<family>` device parent one admitted extension declares, read from
/// its manifest key `exec_<family>@<family>.<rev>`.
///
/// The family is the profile name that selects this delegate through
/// `sv_exec_remote_profile`, and `<family>.<rev>` is the parent revision every
/// device call carries. Both are the extension's data, so core names no vendor
/// and another vendor's extension needs no core change (ADR 0040, amendment of
/// 2026-11-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegateParent {
	family: Str,
	rev:    u16,
}

impl DelegateParent {
	/// A parent of `family` at revision `rev`.
	#[must_use]
	pub fn new(family: impl Into<Str>, rev: u16) -> Self {
		Self { family: family.into(), rev }
	}

	/// The delegate parents `extensions` declare, in their order. A parent is a
	/// delegate when its name is its own family's root, `exec_<family>`. A
	/// parent with an empty family names no profile and is left out, and a
	/// parent under any other name (including the retired shared `exec`) is not
	/// a delegate.
	#[must_use]
	pub fn declared_by(extensions: &[ExtHostSpec]) -> Arc<[Self]> {
		extensions
			.iter()
			.flat_map(|extension| extension.manifest.declarations.tools())
			.filter(|key| {
				!key.family.is_empty()
					&& key.name.as_str() == device_root::delegate_root(key.family.as_str()).as_str()
			})
			.map(|key| Self::new(key.family.clone(), key.rev))
			.collect()
	}

	/// The family, which is the profile name that selects this delegate.
	#[must_use]
	pub fn family(&self) -> &str {
		self.family.as_str()
	}

	/// The parent revision as a device call spells it: `<family>.<rev>`.
	#[must_use]
	pub fn revision(&self) -> Str {
		sf!("{}.{}", self.family, self.rev)
	}

	/// The device root the delegate's leaves live under: `exec_<family>`.
	#[must_use]
	pub fn root(&self) -> String {
		device_root::delegate_root(self.family())
	}

	/// The device path of one leaf the delegate mounts: `exec_<family>/<leaf>`.
	#[must_use]
	pub fn leaf_path(&self, leaf: &str) -> String {
		format!("{}/{leaf}", self.root())
	}
}

fn shell_quote(value: &str) -> String {
	format!("'{}'", value.replace('\'', "'\\''"))
}

/// Error from a delegated extension device call.
#[derive(Debug, thiserror::Error)]
pub enum DelegatedError {
	/// The device call failed at the transport level.
	#[error("device call failed: {0}")]
	Transport(#[source] ClientError),
	/// The device returned an error result.
	#[error("device error: {operation}: {detail}")]
	Device {
		/// The operation that failed.
		operation: &'static str,
		/// Error detail from the device.
		detail:    Str,
	},
	/// The device response was malformed.
	#[error("device response malformed: {operation}")]
	Malformed {
		/// The operation that returned malformed data.
		operation: &'static str,
	},
}

/// A connected delegated execution backend.
///
/// Cheap to clone (Arc-backed handle). The extension device path is resolved
/// once at construction.
#[derive(Clone)]
pub struct DelegatedBackend {
	inner: Arc<BackendInner>,
}

struct BackendInner {
	/// Environment client for device calls.
	client:       EnvClient,
	/// Operator-given backend identity.
	id:           BackendId,
	/// The admitted parent's revision, which every device call carries.
	revision:     Str,
	/// The admitted parent's device root, `exec_<family>`, which every leaf is
	/// under.
	root:         Str,
	/// Capabilities for this backend.
	capabilities: Arc<BackendCapabilities>,
}

/// The capabilities a delegated backend declares.
///
/// `resume` is `Unsupported`: a delegated handle names work the extension's
/// device leaf accepted, which `ResumeConnection` cannot reattach (it opens a
/// REAPI backend), so the backend makes no resume claim it cannot keep.
fn delegated_capabilities() -> BackendCapabilities {
	BackendCapabilities {
		platforms:      Arc::new([Platform::LINUX_X86_64]),
		needs:          Default::default(),
		max_timeout:    Some(Duration::from_secs(60 * 30)),
		action_cache:   CacheSupport::None,
		cancel:         CancelSupport::None,
		resume:         ResumeSupport::Unsupported,
		max_blob_bytes: None,
		warm_caches:    false,
		enforced:       REMOTE_POSTURE,
	}
}

impl DelegatedBackend {
	/// Creates a new delegated backend served by `parent`.
	///
	/// The `client` must have the extension that declares `parent` loaded and
	/// admitted. The `id` is the operator-given name used in execution handles.
	pub fn new(client: EnvClient, id: BackendId, parent: &DelegateParent) -> Self {
		Self {
			inner: Arc::new(BackendInner {
				client,
				id,
				revision: parent.revision(),
				root: Str::from(parent.root()),
				capabilities: Arc::new(delegated_capabilities()),
			}),
		}
	}

	/// Calls one device operation and returns its JSON result.
	///
	/// `operation` is a leaf (`start`) under this delegate's root, so the device
	/// path is `exec_<family>/start`. The call goes through the `InvokeDevice`
	/// frame and not `InvokeTool`, which only names tools (ADR 0081). The
	/// arguments travel in the frame and no secret is among them (ADR 0075).
	async fn call_device(
		&self,
		operation: &'static str,
		args: Value,
	) -> Result<Value, DelegatedError> {
		let seq = INVOCATION_COUNTER.fetch_add(1, Ordering::Relaxed);
		let path = format!("{}/{operation}", self.inner.root);
		let invocation_id = format!("delegated-{path}-{seq}");
		tracing::debug!(operation, invocation_id, "delegated backend invoking device");
		let request = omp_env::frame::InvokeDevice {
			invocation_id,
			path,
			rev: self.inner.revision.to_string(),
			deadline_ms: u64::try_from(Duration::from_secs(30).as_millis()).unwrap_or(u64::MAX),
			args: bytes::Bytes::from(serde_json::to_vec(&args).unwrap_or_else(|_| b"{}".to_vec())),
			..Default::default()
		};
		let result = self
			.inner
			.client
			.invoke_device(request)
			.await
			.map_err(|e| {
				tracing::error!(operation, error = %e, "delegated backend invoke_device failed");
				DelegatedError::Transport(e)
			})?;
		if result.result_json.is_empty() {
			return Err(DelegatedError::Malformed { operation });
		}
		serde_json::from_slice(&result.result_json)
			.map_err(|_| DelegatedError::Malformed { operation })
	}
}

impl ExecutionBackend for DelegatedBackend {
	type Run = DelegatedRun;

	fn id(&self) -> &BackendId<str> {
		&self.inner.id
	}

	fn capabilities(&self) -> &BackendCapabilities {
		&self.inner.capabilities
	}

	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		let backend = self.clone();
		async move { backend.start_request(request).await }
	}

	fn reattach(
		&self,
		handle: ReattachHandle,
		context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		let backend = self.clone();
		async move { backend.reattach_request(handle, context).await }
	}
}

impl DelegatedBackend {
	async fn start_request(
		&self,
		request: ExecutionRequest,
	) -> Result<DelegatedRun, ExecutionError> {
		// The Run API accepts executable steps, not one step per argv token.
		let command = request
			.argv
			.iter()
			.map(|arg| shell_quote(arg.as_str()))
			.collect::<Vec<_>>()
			.join(" ");
		let steps = [serde_json::json!({ "run": command })];

		let env_map: serde_json::Map<String, serde_json::Value> = request
			.env
			.iter()
			.map(|e| (e.name.to_string(), serde_json::json!(e.value.as_str())))
			.collect();

		// The extension never receives the API key: its HTTP requests name its
		// credential provider and the host places the header at egress (ADR 0075).
		let args = serde_json::json!({
			"steps": steps,
			"env": env_map,
		});

		tracing::info!(step_count = steps.len(), "delegated backend calling start device");

		let result = self.call_device(device::START, args).await.map_err(|e| {
			tracing::error!(error = %e, "delegated backend start device failed");
			ExecutionError::Transport { source: Arc::new(e) }
		})?;

		let operation = result
			.get("operation")
			.and_then(|v| v.as_str())
			.unwrap_or("")
			.to_string();

		if operation.is_empty() {
			// Never log the device reply: it is untrusted, unbounded and may echo request
			// data.
			tracing::error!("delegated backend start returned no operation ID");
			return Err(ExecutionError::Transport {
				source: Arc::new(DelegatedError::Malformed { operation: device::START }),
			});
		}

		tracing::info!(operation, "delegated backend start succeeded");

		Ok(DelegatedRun {
			backend:       self.clone(),
			operation:     Str::from(operation),
			id:            request.id,
			poll_cursor:   None,
			log_cursor:    None,
			pending_event: None,
			settled:       false,
		})
	}

	async fn reattach_request(
		&self,
		handle: ReattachHandle,
		_context: omp_exec::ReattachContext,
	) -> Result<DelegatedRun, ExecutionError> {
		// Reattach by creating a run that starts polling from the stored operation
		Ok(DelegatedRun {
			backend:       self.clone(),
			operation:     handle.operation,
			id:            handle.id,
			poll_cursor:   None,
			log_cursor:    None,
			pending_event: None,
			settled:       false,
		})
	}
}

/// One delegated run in progress.
pub struct DelegatedRun {
	backend:       DelegatedBackend,
	operation:     Str,
	id:            omp_exec::ExecutionId,
	poll_cursor:   Option<Str>,
	log_cursor:    Option<Str>,
	pending_event: Option<ExecutionEvent>,
	settled:       bool,
}

impl ExecutionRun for DelegatedRun {
	fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_ {
		async move {
			if let Some(event) = self.pending_event.take() {
				self.settled = matches!(event, ExecutionEvent::Settled(_));
				return Some(event);
			}
			if self.settled {
				return None;
			}
			let next = self
				.backend
				.next_event_for(
					self.operation.clone(),
					self.id.clone(),
					self.poll_cursor.clone(),
					self.log_cursor.clone(),
				)
				.await;
			self.poll_cursor = next.poll_cursor;
			self.log_cursor = next.log_cursor;
			if let Some(output) = next.output {
				self.pending_event = Some(next.event);
				return Some(ExecutionEvent::Output(output));
			}
			self.settled = matches!(next.event, ExecutionEvent::Settled(_));
			Some(next.event)
		}
	}

	fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_ {
		async move {
			let result = self
				.backend
				.call_device(
					device::CANCEL,
					serde_json::json!({ "operation": self.operation.as_str() }),
				)
				.await;

			match result {
				Ok(v) => cancel_outcome(&v),
				Err(_) => CancelOutcome::Failed,
			}
		}
	}

	fn detach(self) -> ReattachHandle {
		ReattachHandle::new(self.backend.inner.id.clone(), self.operation, self.id)
	}
}

struct DelegatedNext {
	event:       ExecutionEvent,
	output:      Option<OutputFrame>,
	poll_cursor: Option<Str>,
	log_cursor:  Option<Str>,
}

impl DelegatedBackend {
	async fn next_event_for(
		&self,
		operation: Str,
		id: omp_exec::ExecutionId,
		poll_cursor: Option<Str>,
		log_cursor: Option<Str>,
	) -> DelegatedNext {
		let mut poll_args = serde_json::json!({
			"operation": operation.as_str(),
		});
		if let Some(cursor) = poll_cursor.as_ref() {
			poll_args["cursor"] = serde_json::json!(cursor.as_str());
		}
		let poll_result = match self.call_device(device::POLL, poll_args).await {
			Ok(result) => result,
			Err(error) => {
				return DelegatedNext {
					event: ExecutionEvent::Settled(Err(ExecutionError::Transport {
						source: Arc::new(error),
					})),
					output: None,
					poll_cursor,
					log_cursor,
				};
			},
		};
		let next_poll_cursor = next_cursor(&poll_result).or(poll_cursor);
		let mut log_args = serde_json::json!({
			"operation": operation.as_str(),
		});
		if let Some(cursor) = log_cursor.as_ref() {
			log_args["cursor"] = serde_json::json!(cursor.as_str());
		}
		let (output, next_log_cursor) = match self.call_device(device::GET_LOG, log_args).await {
			Ok(result) => {
				let output = log_frame(&result);
				(output, next_cursor(&result).or(log_cursor))
			},
			Err(error) => {
				return DelegatedNext {
					event: ExecutionEvent::Settled(Err(ExecutionError::OutputRetrieval {
						source: Arc::new(error),
					})),
					output: None,
					poll_cursor: next_poll_cursor,
					log_cursor,
				};
			},
		};
		let state = poll_result
			.get("state")
			.and_then(Value::as_str)
			.unwrap_or("unknown");
		let event = match state {
			"running" => ExecutionEvent::Executing,
			"succeeded" | "failed" => {
				let exit_code = poll_result
					.get("exitCode")
					.and_then(Value::as_i64)
					.unwrap_or(if state == "succeeded" { 0 } else { 1 }) as i32;
				ExecutionEvent::Settled(Ok(ExecutionResult {
					id,
					backend: self.inner.id.clone(),
					outcome: Outcome::Exited { code: exit_code },
					logs: None,
					artifacts: Arc::new([]),
					output_digests: Default::default(),
					timing: Default::default(),
					transfer: Default::default(),
					cache_hit: false,
					fallback: None,
				}))
			},
			_ => ExecutionEvent::Queued,
		};
		DelegatedNext { event, output, poll_cursor: next_poll_cursor, log_cursor: next_log_cursor }
	}
}

/// The output of one `get_log` reply as a combined frame; none when the
/// reply holds no output.
fn redact_exact_value(text: &str, secret: &str) -> String {
	if secret.is_empty() {
		return text.to_owned();
	}
	text.replace(secret, "[redacted]")
}

fn log_frame(result: &Value) -> Option<OutputFrame> {
	let secret = result.get("credential").and_then(Value::as_str).unwrap_or("");
	result
		.get("output")
		.and_then(Value::as_str)
		.filter(|output| !output.is_empty())
		.map(|output| {
			let output = redact_exact_value(output, secret);
			OutputFrame {
				stream: Stream::Combined,
				bytes:  CowBytes::from(output.into_bytes()),
			}
		})
}

/// Maps the extension's `cancel` reply to the backend's cancel outcome.
fn cancel_outcome(reply: &Value) -> CancelOutcome {
	match reply.get("outcome").and_then(Value::as_str).unwrap_or("") {
		"unsupported" => CancelOutcome::Unsupported,
		"cancelled" => CancelOutcome::Cancelled,
		"already-settled" => CancelOutcome::AlreadySettled,
		"requested" => CancelOutcome::Requested,
		_ => CancelOutcome::Failed,
	}
}

fn next_cursor(result: &Value) -> Option<Str> {
	result
		.get("nextCursor")
		.and_then(Value::as_str)
		.filter(|cursor| !cursor.is_empty())
		.map(Str::new)
}

#[cfg(test)]
mod tests {
	use omp_core::{ArtifactDigest, Hash32, Provenance};
	use omp_envd::{
		exthost::{DeclarationSet, ExtensionManifest, ServiceManifest, ToolDeclarationKey},
		worker::HostKey,
	};

	use super::*;

	#[test]
	fn delegated_backend_declares_no_resume() {
		let capabilities = delegated_capabilities();
		assert!(matches!(capabilities.resume, ResumeSupport::Unsupported));
	}

	#[test]
	fn backend_id_is_preserved() {
		let id = BackendId::new_static("buildbuddy");
		// We can't create a real EnvClient in a unit test, but we can verify
		// the type structure compiles correctly.
		assert_eq!(id.as_str(), "buildbuddy");
	}

	#[test]
	fn device_leaf_names_are_correct() {
		assert_eq!(device::DESCRIBE, "describe");
		assert_eq!(device::START, "start");
		assert_eq!(device::POLL, "poll");
		assert_eq!(device::GET_LOG, "get_log");
		assert_eq!(device::CANCEL, "cancel");
	}

	#[test]
	fn a_delegate_mounts_its_leaves_under_its_own_family_root() {
		let parent = DelegateParent::new("buildbuddy", 1);
		assert_eq!(parent.root(), "exec_buildbuddy");
		assert_eq!(parent.leaf_path(device::START), "exec_buildbuddy/start");
		assert_eq!(parent.leaf_path(device::CANCEL), "exec_buildbuddy/cancel");
	}

	#[test]
	fn a_parent_revision_is_its_family_and_rev() {
		assert_eq!(DelegateParent::new("acme", 3).revision().as_str(), "acme.3");
	}

	#[test]
	fn only_delegate_roots_with_a_family_are_declared() {
		let tools = [
			ToolDeclarationKey::new("exec_acme", "acme", 2),
			// The retired shared root names no delegate.
			ToolDeclarationKey::new("exec", "acme", 2),
			// A family-less parent names no profile.
			ToolDeclarationKey::new("exec_", "", 1),
			// A parent whose name is not its own family's root is not a delegate.
			ToolDeclarationKey::new("exec_other", "zeta", 1),
			ToolDeclarationKey::new("ci_host", "zeta", 1),
		];
		let provenance = Provenance::new(
			sf!("path:/ext/acme"),
			sf!("test.acme"),
			sf!("local"),
			ArtifactDigest::new(Hash32::sum(b"manifest").into_bytes()),
			sf!("client"),
			sf!("sandboxed"),
			1,
		);
		let manifest = ExtensionManifest::new(
			provenance,
			sf!("acme"),
			[],
			DeclarationSet::new(tools, []),
			ServiceManifest::default(),
			[],
			[],
		);
		let spec = ExtHostSpec::new(HostKey::new("client", "sandboxed", "test.acme"), manifest);
		let declared = DelegateParent::declared_by(&[spec]);
		assert_eq!(&declared[..], &[DelegateParent::new("acme", 2)]);
	}

	#[test]
	fn cancel_reply_maps_to_the_backend_outcome() {
		let reply = |outcome: &str| serde_json::json!({ "outcome": outcome });
		assert_eq!(cancel_outcome(&reply("unsupported")), CancelOutcome::Unsupported);
		assert_eq!(cancel_outcome(&reply("cancelled")), CancelOutcome::Cancelled);
		assert_eq!(cancel_outcome(&reply("already-settled")), CancelOutcome::AlreadySettled);
		assert_eq!(cancel_outcome(&reply("requested")), CancelOutcome::Requested);
		assert_eq!(cancel_outcome(&reply("refused")), CancelOutcome::Failed);
		assert_eq!(cancel_outcome(&serde_json::json!({})), CancelOutcome::Failed);
	}

	#[test]
	fn the_extension_unsupported_cancel_reply_maps_to_unsupported() {
		// The reply the extension's REST client gives (`client.py` `cancel_run`), with
		// its reason.
		let reply = serde_json::json!({
			"outcome": "unsupported",
			"reason": "BuildBuddy REST API has no cancel endpoint; gRPC required",
		});
		assert_eq!(cancel_outcome(&reply), CancelOutcome::Unsupported);
	}

	#[test]
	fn remote_logs_containing_the_credential_are_redacted_before_feedback() {
		let secret = "bb-live-key-value";
		let frame = log_frame(&serde_json::json!({
			"output": format!("runner saw {secret}\n"),
			"credential": secret,
		}))
		.map(|frame| String::from_utf8_lossy(&frame.bytes).into_owned())
		.unwrap();
		assert!(!frame.contains(secret));
		assert!(frame.contains("[redacted]"));
	}

	#[test]
	fn log_reply_output_becomes_one_combined_frame() {

		let frame = log_frame(&serde_json::json!({
			"output": "omp-adr0081-s3-live-ok\n",
			"nextCursor": "",
		}))
		.map(|frame| (frame.stream, String::from_utf8_lossy(&frame.bytes).into_owned()));
		assert_eq!(frame, Some((Stream::Combined, "omp-adr0081-s3-live-ok\n".to_owned())));
	}

	#[test]
	fn log_reply_without_output_yields_no_frame() {
		assert!(log_frame(&serde_json::json!({ "output": "", "nextCursor": "t2" })).is_none());
		assert!(log_frame(&serde_json::json!({ "nextCursor": "" })).is_none());
	}

	#[test]
	fn next_cursor_is_read_only_when_non_empty() {
		let cursor = |result: Value| next_cursor(&result).map(|c| c.as_str().to_owned());
		assert_eq!(cursor(serde_json::json!({ "nextCursor": "t2" })), Some("t2".to_owned()));
		assert_eq!(cursor(serde_json::json!({ "nextCursor": "" })), None);
		assert_eq!(cursor(serde_json::json!({})), None);
	}

	#[test]
	fn command_step_preserves_argv_boundaries() {
		let argv = ["just", "check", "a'b"];
		let command = argv
			.into_iter()
			.map(shell_quote)
			.collect::<Vec<_>>()
			.join(" ");
		assert_eq!(command, "'just' 'check' 'a'\\''b'");
	}
}
