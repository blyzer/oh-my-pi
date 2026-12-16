//! Shared composition of remote execution requests and REAPI backends.
//!
//! Operator configuration determines the destination and credentials. Input
//! capture stays local; callers authorize the destination before connecting.

use std::{
	collections::BTreeMap, env, fs, future::Future, io, path::Path, str::FromStr, sync::Arc,
	time::Duration,
};

use bytes::Bytes;
use omp_adw::{ApprovalScope, NetworkScope, Posture, WriteScope};
use omp_ai::auth::command::CommandCredentialResolver;
use omp_con::Ctx;
use omp_core::{Hash32, SecretString, Str};
use omp_env::{BlobDownloadEvent, EnvClient};
use omp_envd::CommandCredentialExecutorFactory as _;
use omp_exec::{
	BackendId, BuildCommand, BuildSystemAdapter, CachePolicy, CargoJust, Digest, EnvEntry,
	ExecutionError, ExecutionRequest, InputSet, Platform, ReattachHandle, RecoverError, Recovered,
	RecoveryKey, RepoPins, capture_entries,
};
use omp_exec_reapi::{
	ExecuteConfig, ReapiBackend, Toolchain,
	cas::{BlobSource, InputSource},
	endpoint::Endpoint,
	profile::{ArchSpelling, Credential, Profile},
	tree::InputFile,
};
use omp_observability::attrs::omp_exec as exec_attrs;
use omp_proto::{
	blob::v1::{GetRequest, StatRequest},
	env::v1::CaptureInputsRequest,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::{
	bridges::CommandCredentials,
	cfg::CfgFiles,
	delegated_backend::{DelegateParent, DelegatedBackend, DelegatedRun},
	workspace_trust::evaluate_workspace,
};

mod recovery;

pub use recovery::{
	DeviceLookupError, DeviceOperationLookup, RecoveryPlacement, SV_EXEC_RECOVERY_OPERATION,
};

omp_con::var! {
	/// Remote REAPI address. Empty disables remote execution.
	pub static SV_EXEC_REMOTE_ENDPOINT = sv_exec_remote_endpoint: Str {
		default: Str::default(), flags: archive,
	};
	/// Remote action-cache policy: `off`, `read`, or `read-write`.
	pub static SV_EXEC_REMOTE_CACHE = sv_exec_remote_cache: Str {
		default: Str::new_static("off"), flags: archive,
	};
	/// Operator-chosen REAPI profile name. Behaviour comes from the profile
	/// convars below, not from this name.
	pub static SV_EXEC_REMOTE_PROFILE = sv_exec_remote_profile: Str {
		default: Str::new_static("reapi"), flags: archive,
	};
	/// Metadata header that carries the remote credential. Empty means none.
	pub static SV_EXEC_REMOTE_CREDENTIAL_HEADER = sv_exec_remote_credential_header: Str {
		default: Str::default(), flags: archive,
	};
	/// Architecture property spelling: `reapi` (`ISA`/`x86-64`) or `short`
	/// (`Arch`/`amd64`).
	pub static SV_EXEC_REMOTE_ARCH_SPELLING = sv_exec_remote_arch_spelling: Str {
		default: Str::new_static("reapi"), flags: archive,
	};
	/// Fixed platform properties on every action: comma-separated `k=v` pairs.
	/// Empty means none. Keys and values are trimmed; empty keys are refused.
	pub static SV_EXEC_REMOTE_FIXED_PROPERTIES = sv_exec_remote_fixed_properties: Str {
		default: Str::default(), flags: archive,
	};
	/// When true, refuse non-`off` action-cache policy. Use for profiles where
	/// runner recycling would make an action-cache hit an unsafe substitute for
	/// a full execution result.
	pub static SV_EXEC_REMOTE_REFUSE_ACTION_CACHE = sv_exec_remote_refuse_action_cache: bool {
		default: false, flags: archive,
	};
	/// Command credential source, prefixed with `!`; never the key itself.
	pub static SV_EXEC_REMOTE_CREDENTIAL = sv_exec_remote_credential: Str {
		default: Str::default(), flags: archive,
	};
	/// Digest-pinned remote image for the repository's Cargo/just toolchain.
	pub static SV_EXEC_REMOTE_IMAGE = sv_exec_remote_image: Str {
		default: Str::default(), flags: archive,
	};
	/// Extra operator-approved upload deny patterns, comma separated.
	pub static SV_EXEC_UPLOAD_EXCLUDE = sv_exec_upload_exclude: Str {
		default: Str::default(), flags: archive,
	};
	/// Paths exempted by the operator from upload denial, comma separated.
	pub static SV_EXEC_UPLOAD_ALLOW = sv_exec_upload_allow: Str {
		default: Str::default(), flags: archive,
	};
	/// Whether the operator records ADR 0047 condition C1 (credential containment, gate G3) as
	/// accepted. Every remote composition (`credential`, `connect`, `connect_config`,
	/// `ResumeConnection::open`) and the `remote_build` tool refuse while this is false, whatever
	/// `sv_exec_policy`, `--exec-policy` or `sv_exec_agent_runs` select. Project cfg cannot set
	/// it: only `PROJECT`-flagged convars are settable from a repository's `.omp` overlay.
	pub static SV_EXEC_ACCEPTED = sv_exec_accepted: bool {
		default: false, flags: archive,
	};
}

/// Enforced by the Linux runner profile: the remote action cannot write the
/// local workspace and networking is off.
pub const REMOTE_POSTURE: Posture = Posture {
	write:    WriteScope::ReadOnly,
	network:  NetworkScope::Disabled,
	approval: ApprovalScope::Yolo,
};
/// An error while composing or running remote execution.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
	/// The endpoint or image is not configured.
	#[error("remote execution is not configured with an endpoint and digest-pinned image")]
	MissingConfiguration,
	/// Remote composition was refused because C1 is not recorded as accepted.
	#[error(
		"remote execution refused: ADR 0047 condition C1 (credential containment, gate G3) is not \
		 recorded as accepted; set sv_exec_accepted = true in the user config only after that \
		 record is accepted"
	)]
	NotAccepted,
	/// The environment credential is missing or empty.
	#[error("remote credential environment variable is missing or empty")]
	EnvironmentCredential,
	/// The credential source has an unsupported form.
	#[error("remote credential must be an env:NAME or !command source")]
	CredentialSource,
	/// A profile that sends an operator credential was connected without one.
	#[error("this remote profile needs an operator credential and none was resolved")]
	MissingCredential,
	/// The credential command failed.
	#[error("operator remote credential command failed")]
	Credential(#[source] omp_ai::auth::command::CommandCredentialError),
	/// The operator's remote image is not a digest-pinned reference.
	#[error("remote image is not a digest-pinned reference")]
	Image(#[source] omp_exec::ImageDigestError),
	/// The build command could not be planned.
	#[error("CargoJust could not plan this command")]
	Plan(#[source] omp_exec::PlanError),
	/// The endpoint is invalid or insecure.
	#[error("remote endpoint is not secure")]
	Endpoint(#[source] omp_exec_reapi::endpoint::EndpointError),
	/// The environment could not capture inputs.
	#[error("project Environment input capture failed")]
	Capture(#[source] omp_env::ClientError),
	/// A tracked input was refused by an upload rule.
	#[error("tracked input was refused: {path} matched {rule}")]
	InputRefused {
		/// The refused path.
		path: Str,
		/// The rule that refused the path.
		rule: Str,
	},
	/// The environment capture manifest is invalid.
	#[error("invalid environment capture manifest")]
	Manifest,
	/// The remote execution failed.
	#[error("remote action failed: {0}")]
	Execute(#[source] ExecutionError),
	/// The remote action failed before acceptance; the error may permit local
	/// fallback (ADR 0040 Part C.3).
	#[error("remote action failed before acceptance: {0}")]
	PreAcceptanceFailed(#[source] ExecutionError),
	/// The environment could not materialize an artifact.
	#[error("remote artifact could not be materialized into the Environment blob store")]
	Materialize(#[source] omp_env::ClientError),
	/// `sv_exec_remote_arch_spelling` is not `reapi` or `short`.
	#[error("remote arch spelling must be reapi or short")]
	InvalidArchSpelling,
	/// `sv_exec_remote_fixed_properties` is not comma-separated `k=v` pairs.
	#[error("remote fixed properties must be comma-separated k=v pairs")]
	InvalidFixedProperties,
	/// Action-cache mode `read` or `read-write` is refused when
	/// `sv_exec_remote_refuse_action_cache` is set.
	#[error(
		"cache policy read or read-write is not allowed when sv_exec_remote_refuse_action_cache is \
		 set"
	)]
	CachePolicyConflict,
	/// A reattach handle names the delegated backend, which declares no resume.
	#[error("the reattach handle names delegated backend {backend}, which declares no resume")]
	DelegatedHandle {
		/// The delegated backend the handle names.
		backend: BackendId,
	},
	/// A reattach handle names a backend generic execution does not compose.
	#[error("the reattach handle names backend {backend}, which generic execution does not compose")]
	UnknownBackend {
		/// The backend the handle names.
		backend: BackendId,
	},
	/// The project state directory could not be prepared.
	#[error("project state directory could not be prepared")]
	StateDirectory(#[source] io::Error),
	/// The project Environment could not be opened.
	#[error("project Environment could not be opened")]
	Environment(#[source] omp_envd::EnvdError),
	/// `sv_exec_recovery_operation` is not `METHOD /path`.
	#[error("sv_exec_recovery_operation must be an uppercase method and an absolute path")]
	InvalidRecoveryOperation,
}

pub(crate) fn config_list(value: impl AsRef<str>) -> Vec<String> {
	value
		.as_ref()
		.split(",")
		.map(|part| part.trim())
		.filter(|part| !part.is_empty())
		.map(|part| part.to_string())
		.collect()
}

/// Reads captured inputs from the project environment.
#[derive(Clone)]
pub struct EnvironmentInputs(EnvClient);

impl EnvironmentInputs {
	/// Shares the native capture reader without creating a remote backend.
	pub(crate) fn new(environment: EnvClient) -> Self {
		Self(environment)
	}

	/// Verified capture paths and blob lengths, using the execution manifest
	/// reader.
	pub(crate) async fn captured_files(&self, manifest: Digest) -> io::Result<Vec<(String, u64)>> {
		Ok(self
			.files(manifest)
			.await?
			.into_iter()
			.map(|file| (file.path, file.digest.size))
			.collect())
	}

	pub(crate) async fn bytes(&self, digest: Digest) -> io::Result<Bytes> {
		let download = self
			.0
			.blob_get(GetRequest {
				hash:   Bytes::copy_from_slice(digest.hash.as_bytes()),
				offset: 0,
				length: 0,
			})
			.await
			.map_err(io::Error::other)?;
		let mut output = Vec::new();
		download
			.write_verified(digest.hash, digest.size, digest.size, &mut output)
			.await
			.map_err(io::Error::other)?;
		Ok(Bytes::from(output))
	}
}

impl BlobSource for EnvironmentInputs {
	fn read(&self, digest: Digest) -> impl Future<Output = io::Result<Bytes>> + Send + '_ {
		self.bytes(digest)
	}

	fn read_range(
		&self,
		digest: Digest,
		offset: u64,
		len: u64,
	) -> impl Future<Output = io::Result<Bytes>> + Send + '_ {
		async move {
			if offset > digest.size || len > digest.size - offset {
				return Err(io::Error::new(io::ErrorKind::InvalidInput, "blob range exceeds size"));
			}
			let mut download = self
				.0
				.blob_get(GetRequest {
					hash: Bytes::copy_from_slice(digest.hash.as_bytes()),
					offset,
					length: len,
				})
				.await
				.map_err(io::Error::other)?;
			let mut output = Vec::with_capacity(len.min(64 * 1024) as usize);
			let mut completed = false;
			while let Some(event) = download.next_event().await.map_err(io::Error::other)? {
				match event {
					BlobDownloadEvent::Chunk(chunk) => {
						if !chunk.hash.is_empty() && chunk.hash.as_ref() != digest.hash.as_bytes()
							|| chunk.size.is_some_and(|size| size != digest.size)
							|| output.len().saturating_add(chunk.data.len()) as u64 > len
						{
							return Err(io::Error::new(
								io::ErrorKind::InvalidData,
								"blob range metadata mismatch",
							));
						}
						output.extend_from_slice(&chunk.data);
					},
					BlobDownloadEvent::Complete(_) => {
						completed = true;
						break;
					},
				}
			}
			if !completed || output.len() as u64 != len {
				return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "blob range incomplete"));
			}
			Ok(Bytes::from(output))
		}
	}
}

impl InputSource for EnvironmentInputs {
	fn files(
		&self,
		manifest: Digest,
	) -> impl Future<Output = io::Result<Vec<InputFile>>> + Send + '_ {
		async move {
			let bytes = self.bytes(manifest).await?;
			let mut files = Vec::new();
			for entry in capture_entries(&bytes)? {
				let stat = self
					.0
					.blob_stat(StatRequest { hash: Bytes::copy_from_slice(entry.hash.as_bytes()) })
					.await
					.map_err(io::Error::other)?;
				if !stat.present {
					return Err(io::Error::new(io::ErrorKind::NotFound, "capture blob missing"));
				}
				files.push(InputFile {
					path:       entry.path,
					digest:     Digest::new(entry.hash, stat.size),
					executable: entry.executable,
				});
			}
			Ok(files)
		}
	}
}

/// A non-secret destination suitable for persisting with an execution handle.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DestinationIdentity {
	/// The backend identifier used in execution handles.
	pub backend:  BackendId,
	/// The normalized transport URL, including scheme, host and port.
	pub endpoint: Str,
	/// The REAPI instance name.
	pub instance: Str,
}

/// A snapshot of operator-controlled execution configuration.
pub struct ExecutionSettings {
	/// The raw endpoint URL text from the operator setting.
	endpoint_text:       Str,
	/// The parsed endpoint.
	endpoint:            Endpoint,
	/// The container image reference.
	image:               Str,
	/// The credential source (environment variable or command).
	credential_source:   Str,
	/// The REAPI profile name.
	profile:             Str,
	/// The cache policy name.
	cache:               Str,
	/// The credential header name.
	credential_header:   Str,
	/// The architecture spelling.
	arch_spelling:       Str,
	/// Comma-separated fixed platform properties.
	fixed_properties:    Str,
	/// Whether to refuse GitHub Actions caching.
	refuse_action_cache: bool,
	/// Glob patterns for files to exclude from upload.
	deny_globs:          Str,
	/// Paths explicitly allowed for upload.
	allow_paths:         Str,
	/// Whether `sv_exec_accepted` recorded C1 when this snapshot was taken.
	accepted:            bool,
}

/// A planned request with locally captured inputs and its repository pins.
pub struct PreparedExecution {
	/// The request to submit after destination approval.
	pub request: ExecutionRequest,
	/// The toolchain pins used to plan and configure the backend.
	pub pins:    RepoPins,
}

const BACKEND_NAME: &str = "remote";
/// The backend id a delegated backend's handles carry. It is distinct from
/// [`BACKEND_NAME`] so `omp jobs attach` can tell a delegated handle from a
/// REAPI one: a delegated handle is refused, and a stored REAPI handle still
/// resumes.
const DELEGATED_BACKEND_NAME: &str = "remote-delegated";
const INSTANCE: &str = "";

/// A backend connected to either REAPI or a delegated extension.
///
/// The profile name from [`SV_EXEC_REMOTE_PROFILE`] determines which variant
/// is created. When it is the family of an admitted extension's `exec` parent
/// ([`DelegateParent`]), the delegated backend using that extension's device
/// operations is used. Otherwise the REAPI backend is used.
pub enum ComposedBackend {
	/// Standard REAPI gRPC backend.
	Reapi(ReapiBackend<EnvironmentInputs>),
	/// Delegated backend using extension device operations.
	Delegated(DelegatedBackend),
}

/// A run produced by ComposedBackend.
pub enum ComposedRun {
	Reapi(omp_exec_reapi::ReapiRun<EnvironmentInputs>),
	Delegated(DelegatedRun),
}

impl Clone for ComposedBackend {
	fn clone(&self) -> Self {
		match self {
			Self::Reapi(b) => Self::Reapi(b.clone()),
			Self::Delegated(b) => Self::Delegated(b.clone()),
		}
	}
}

impl ComposedBackend {
	/// Returns the inner REAPI backend, or an error if this is a delegated
	/// backend.
	///
	/// Used by ADW remote phase which needs CAS blob downloads (REAPI-only
	/// feature).
	pub fn into_reapi(self) -> Result<ReapiBackend<EnvironmentInputs>, RemoteError> {
		match self {
			Self::Reapi(b) => Ok(b),
			Self::Delegated(_) => Err(RemoteError::MissingConfiguration),
		}
	}
}

impl omp_exec::ExecutionBackend for ComposedBackend {
	type Run = ComposedRun;

	fn id(&self) -> &BackendId<str> {
		use omp_exec::ExecutionBackend as _;
		match self {
			Self::Reapi(b) => b.id(),
			Self::Delegated(b) => b.id(),
		}
	}

	fn capabilities(&self) -> &omp_exec::BackendCapabilities {
		use omp_exec::ExecutionBackend as _;
		match self {
			Self::Reapi(b) => b.capabilities(),
			Self::Delegated(b) => b.capabilities(),
		}
	}

	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		use omp_exec::ExecutionBackend as _;
		let backend = self.clone();
		async move {
			match backend {
				ComposedBackend::Reapi(b) => b.start(request).await.map(ComposedRun::Reapi),
				ComposedBackend::Delegated(b) => b.start(request).await.map(ComposedRun::Delegated),
			}
		}
	}

	fn reattach(
		&self,
		handle: ReattachHandle,
		context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		use omp_exec::ExecutionBackend as _;
		let backend = self.clone();
		async move {
			match backend {
				ComposedBackend::Reapi(b) => b.reattach(handle, context).await.map(ComposedRun::Reapi),
				ComposedBackend::Delegated(b) => b
					.reattach(handle, context)
					.await
					.map(ComposedRun::Delegated),
			}
		}
	}

	fn recovery_key(
		&self,
		request: &ExecutionRequest,
	) -> impl Future<Output = Result<Option<RecoveryKey>, ExecutionError>> + Send + '_ {
		let backend = self.clone();
		let request = request.clone();
		async move {
			match backend {
				Self::Reapi(b) => b.recovery_key(&request).await,
				// A delegated backend has no lookup and keeps the trait default: no key.
				Self::Delegated(b) => b.recovery_key(&request).await,
			}
		}
	}

	fn recover(
		&self,
		key: RecoveryKey,
		context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Recovered<Self::Run>, RecoverError>> + Send + '_ {
		let backend = self.clone();
		async move {
			match backend {
				Self::Reapi(b) => {
					let Recovered { run, handle } = b.recover(key, context).await?;
					Ok(Recovered { run: ComposedRun::Reapi(run), handle })
				},
				// The delegated default refuses with `RecoverError::Unavailable`.
				Self::Delegated(b) => {
					let Recovered { run, handle } = b.recover(key, context).await?;
					Ok(Recovered { run: ComposedRun::Delegated(run), handle })
				},
			}
		}
	}
}

type BoxFut<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl omp_exec::ExecutionRun for ComposedRun {
	fn next_event(&mut self) -> BoxFut<'_, Option<omp_exec::ExecutionEvent>> {
		use omp_exec::ExecutionRun as _;
		match self {
			Self::Reapi(r) => Box::pin(async move { r.next_event().await }),
			Self::Delegated(r) => Box::pin(async move { r.next_event().await }),
		}
	}

	fn cancel(&self) -> BoxFut<'_, omp_exec::CancelOutcome> {
		use omp_exec::ExecutionRun as _;
		match self {
			Self::Reapi(r) => Box::pin(async move { r.cancel().await }),
			Self::Delegated(r) => Box::pin(async move { r.cancel().await }),
		}
	}

	fn detach(self) -> ReattachHandle {
		use omp_exec::ExecutionRun as _;
		match self {
			Self::Reapi(r) => r.detach(),
			Self::Delegated(r) => r.detach(),
		}
	}
}

/// Parses comma-separated `k=v` platform properties into a deterministic map.
fn parse_fixed_properties(value: &str) -> Result<BTreeMap<Str, Str>, RemoteError> {
	let mut fixed = BTreeMap::new();
	for part in value.split(',') {
		let part = part.trim();
		if part.is_empty() {
			continue;
		}
		let Some((key, value)) = part.split_once('=') else {
			return Err(RemoteError::InvalidFixedProperties);
		};
		let key = key.trim();
		let value = value.trim();
		if key.is_empty() {
			return Err(RemoteError::InvalidFixedProperties);
		}
		fixed.insert(Str::new(key), Str::new(value));
	}
	Ok(fixed)
}

fn profile_from_operator_data(
	name: Str,
	credential_header: &str,
	arch_spelling: &str,
	fixed_properties: &str,
	cache_name: &str,
	refuse_action_cache: bool,
) -> Result<(Profile, CachePolicy), RemoteError> {
	let arch =
		ArchSpelling::from_str(arch_spelling).map_err(|_| RemoteError::InvalidArchSpelling)?;
	let credential_header = if credential_header.is_empty() {
		None
	} else {
		Some(Str::new(credential_header))
	};
	let profile = Profile {
		name,
		credential_header,
		arch,
		image_property: Str::new_static("container-image"),
		fixed: parse_fixed_properties(fixed_properties)?,
	};
	let cache = cache_name.parse().unwrap_or_default();
	if refuse_action_cache && cache != CachePolicy::Off {
		return Err(RemoteError::CachePolicyConflict);
	}
	Ok((profile, cache))
}

impl ExecutionSettings {
	/// Reads and validates operator settings for REAPI execution.
	///
	/// # Errors
	///
	/// Returns an error for invalid settings.
	pub fn generic(ctx: &Ctx) -> Result<Self, RemoteError> {
		Self::snapshot(ctx)
	}

	pub(crate) fn for_adw(ctx: &Ctx) -> Result<Self, RemoteError> {
		Self::snapshot(ctx)
	}

	fn snapshot(ctx: &Ctx) -> Result<Self, RemoteError> {
		let endpoint_text = SV_EXEC_REMOTE_ENDPOINT.get(ctx);
		let image = SV_EXEC_REMOTE_IMAGE.get(ctx);
		if endpoint_text.is_empty() || image.is_empty() || !image.contains("@sha256:") {
			return Err(RemoteError::MissingConfiguration);
		}
		let endpoint = Endpoint::parse(&endpoint_text).map_err(RemoteError::Endpoint)?;
		omp_exec::ImageDigest::from_reference(image.as_str()).map_err(RemoteError::Image)?;
		Ok(Self {
			endpoint_text,
			endpoint,
			image,
			credential_source: SV_EXEC_REMOTE_CREDENTIAL.get(ctx),
			profile: SV_EXEC_REMOTE_PROFILE.get(ctx),
			cache: SV_EXEC_REMOTE_CACHE.get(ctx),
			credential_header: SV_EXEC_REMOTE_CREDENTIAL_HEADER.get(ctx),
			arch_spelling: SV_EXEC_REMOTE_ARCH_SPELLING.get(ctx),
			fixed_properties: SV_EXEC_REMOTE_FIXED_PROPERTIES.get(ctx),
			refuse_action_cache: SV_EXEC_REMOTE_REFUSE_ACTION_CACHE.get(ctx),
			deny_globs: SV_EXEC_UPLOAD_EXCLUDE.get(ctx),
			allow_paths: SV_EXEC_UPLOAD_ALLOW.get(ctx),
			accepted: SV_EXEC_ACCEPTED.get(ctx),
		})
	}

	/// Refuses remote composition unless ADR 0047 condition C1 is recorded as
	/// accepted.
	///
	/// # Errors
	///
	/// Returns [`RemoteError::NotAccepted`] while `sv_exec_accepted` was false
	/// at snapshot time.
	pub fn require_accepted(&self) -> Result<(), RemoteError> {
		if self.accepted {
			Ok(())
		} else {
			Err(RemoteError::NotAccepted)
		}
	}

	/// Builds the REAPI profile and validated cache policy from this snapshot.
	pub(crate) fn resolved_profile(&self) -> Result<(Profile, CachePolicy), RemoteError> {
		profile_from_operator_data(
			self.profile.clone(),
			&self.credential_header,
			&self.arch_spelling,
			&self.fixed_properties,
			&self.cache,
			self.refuse_action_cache,
		)
	}

	#[allow(dead_code)]
	pub(crate) fn profile_name(&self) -> &str {
		&self.profile
	}

	/// Whether this destination is served by an operator-held credential the
	/// host resolves and passes on. A delegated profile is not: its extension
	/// names the provider and the host places the header at egress (ADR 0075),
	/// so resolving `sv_exec_remote_credential` for it would read a secret only
	/// to drop it.
	#[must_use]
	pub fn needs_operator_credential(&self, parents: &[DelegateParent]) -> bool {
		self.delegate(parents).is_none()
	}

	/// The admitted delegate this destination's profile selects: the `exec`
	/// parent in `parents` whose family is the profile name. `None` selects
	/// REAPI.
	#[must_use]
	pub fn delegate<'a>(&self, parents: &'a [DelegateParent]) -> Option<&'a DelegateParent> {
		parents
			.iter()
			.find(|parent| parent.family() == self.profile_name())
	}

	#[allow(dead_code)]
	pub(crate) fn cache_name(&self) -> &str {
		&self.cache
	}

	pub(crate) fn refuse_action_cache(&self) -> bool {
		self.refuse_action_cache
	}

	#[allow(dead_code)]
	pub(crate) fn endpoint_text(&self) -> &str {
		&self.endpoint_text
	}

	/// Returns the destination identity without credentials or action inputs.
	pub fn destination_identity(&self) -> DestinationIdentity {
		DestinationIdentity {
			backend:  BackendId::new_static(BACKEND_NAME),
			endpoint: Str::from(self.endpoint.transport_url()),
			instance: Str::new_static(INSTANCE),
		}
	}

	/// Returns the validated endpoint host: the subject a network approval for
	/// this destination names.
	pub fn endpoint_host(&self) -> &str {
		self.endpoint.host()
	}

	/// Resolves the configured operator credential without connecting to REAPI.
	///
	/// # Errors
	///
	/// Returns an error when the credential source or command fails.
	pub async fn credential(
		&self,
		environment: &EnvClient,
		root: &Path,
		cancel: &CancellationToken,
	) -> Result<Credential, RemoteError> {
		self.require_accepted()?;
		if let Some(credential) = self.environment_credential()? {
			return Ok(credential);
		}
		let command = self
			.credential_source
			.strip_prefix("!")
			.ok_or(RemoteError::CredentialSource)?;
		let executor = CommandCredentials.make(environment.clone(), root);
		let secret = CommandCredentialResolver::new(executor, Duration::from_secs(1))
			.resolve(&command, cancel.clone())
			.await
			.map_err(RemoteError::Credential)?;
		Ok(Credential::new(secret))
	}

	fn environment_credential(&self) -> Result<Option<Credential>, RemoteError> {
		if let Some(name) = self.credential_source.strip_prefix("env:") {
			let value = env::var(name)
				.ok()
				.filter(|value| !value.trim().is_empty())
				.ok_or(RemoteError::EnvironmentCredential)?;
			Ok(Some(Credential::new(SecretString::from(value))))
		} else if self.credential_source.starts_with('!') {
			Ok(None)
		} else {
			Err(RemoteError::CredentialSource)
		}
	}

	/// Plans the command and captures its inputs without contacting the
	/// destination.
	///
	/// # Errors
	///
	/// Returns an error when planning or environment capture fails.
	pub async fn prepare(
		&self,
		environment: &EnvClient,
		command: &BuildCommand,
	) -> Result<PreparedExecution, RemoteError> {
		let image =
			omp_exec::ImageDigest::from_reference(self.image.as_str()).map_err(RemoteError::Image)?;
		let pins = RepoPins::for_image(image);
		let plan = CargoJust::default()
			.plan(command, &pins)
			.map_err(RemoteError::Plan)?;
		let mut request = plan.requests.first().ok_or(RemoteError::Manifest)?.clone();
		if !request.argv.is_empty() {
			let mut argv = request.argv.to_vec();
			argv[0] = Str::new_static("/usr/local/bin/just");
			request.argv = Arc::from(argv);
		}
		let capture = environment
			.capture_inputs(CaptureInputsRequest {
				include_untracked: true,
				deny_globs: config_list(&self.deny_globs),
				allow_paths: config_list(&self.allow_paths),
				wire_revision: omp_proto::SCHEMA_REV,
				..Default::default()
			})
			.instrument(tracing::info_span!("omp.exec.capture"))
			.await
			.map_err(RemoteError::Capture)?;
		tracing::info!(
			{ exec_attrs::INPUT_FILES } = capture.files,
			{ exec_attrs::INPUT_BYTES } = capture.bytes,
			"capture complete"
		);
		if let Some(refused) = capture.refused.first() {
			return Err(RemoteError::InputRefused {
				path: Str::new(&refused.path),
				rule: Str::new(&refused.rule),
			});
		}
		let hash: [u8; 32] = capture
			.manifest_hash
			.as_ref()
			.try_into()
			.map_err(|_| RemoteError::Manifest)?;
		request.inputs = Some(InputSet {
			manifest: Digest::new(Hash32::new(hash), capture.manifest_size),
			files:    capture.files,
			bytes:    capture.bytes,
			excluded: omp_exec::ExclusionCounts {
				rules:    Arc::from([]),
				symlinks: capture.excluded_symlinks,
			},
		});
		Ok(PreparedExecution { request, pins })
	}

	/// Builds the backend configuration for the validated destination.
	pub(crate) fn config(
		&self,
		pins: &RepoPins,
		profile: Profile,
		cache: CachePolicy,
		credential: Credential,
	) -> ExecuteConfig {
		let mut config = resume_config(profile, cache, credential);
		config.toolchains =
			BTreeMap::from([(CargoJust::toolchain(pins).to_string().into(), Toolchain {
				image: Some(self.image.clone()),
				env:   Arc::from([EnvEntry {
					name:  Str::new_static("PATH"),
					value: Str::new_static("/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin"),
				}]),
			})]);
		config
	}

	/// Connects the generic backend after the caller authorizes the destination.
	///
	/// `parents` are the admitted extensions' `exec` parents. The one whose
	/// family is the profile name serves the run through its device operations.
	///
	/// # Errors
	///
	/// Returns a typed profile, transport, authentication, or capability error.
	pub async fn connect(
		&self,
		environment: EnvClient,
		pins: &RepoPins,
		credential: Option<Credential>,
		parents: &[DelegateParent],
	) -> Result<ComposedBackend, RemoteError> {
		self.require_accepted()?;
		if let Some(parent) = self.delegate(parents) {
			// The credential is not handed on: the extension's HTTP requests name
			// the provider and the host places the header at egress (ADR 0075 S4).
			let backend = DelegatedBackend::new(
				environment,
				BackendId::new_static(DELEGATED_BACKEND_NAME),
				parent,
			);
			return Ok(ComposedBackend::Delegated(backend));
		}
		let credential = credential.ok_or(RemoteError::MissingCredential)?;
		let (profile, cache) = self.resolved_profile()?;
		self
			.connect_config(environment, self.config(pins, profile, cache, credential))
			.await
	}

	pub(crate) async fn connect_config(
		&self,
		environment: EnvClient,
		config: ExecuteConfig,
	) -> Result<ComposedBackend, RemoteError> {
		self.require_accepted()?;
		let backend =
			ReapiBackend::connect(self.endpoint.clone(), config, EnvironmentInputs(environment))
				.await
				.map_err(RemoteError::Execute)?;
		Ok(ComposedBackend::Reapi(backend))
	}
}

/// The configuration of a backend that only resumes accepted work.
///
/// A resume plans and uploads nothing, so it maps no toolchain to an image.
fn resume_config(profile: Profile, cache: CachePolicy, credential: Credential) -> ExecuteConfig {
	ExecuteConfig {
		id: BackendId::new_static(BACKEND_NAME),
		instance: Str::new_static(INSTANCE),
		profile,
		credential: Some(credential),
		platform: Platform::LINUX_X86_64,
		enforced: REMOTE_POSTURE,
		cache,
		platform_properties: BTreeMap::new(),
		toolchains: BTreeMap::new(),
	}
}

/// Input source for a resume, which never uploads a new request.
#[derive(Clone)]
pub struct ResumeInputs;

impl BlobSource for ResumeInputs {
	fn read(&self, _digest: Digest) -> impl Future<Output = io::Result<Bytes>> + Send + '_ {
		std::future::ready(Err(io::Error::other("resume has no input blobs")))
	}

	fn read_range(
		&self,
		_digest: Digest,
		_offset: u64,
		_len: u64,
	) -> impl Future<Output = io::Result<Bytes>> + Send + '_ {
		std::future::ready(Err(io::Error::other("resume has no input blobs")))
	}
}

impl InputSource for ResumeInputs {
	fn files(
		&self,
		_manifest: Digest,
	) -> impl Future<Output = io::Result<Vec<InputFile>>> + Send + '_ {
		std::future::ready(Err(io::Error::other("resume has no input manifest")))
	}
}

/// A backend connected to resume work the operator's destination accepted.
///
/// A command credential retains its project Environment until the run ends.
pub struct ResumeConnection {
	backend:     ReapiBackend<ResumeInputs>,
	environment: Option<omp_envd::ProjectEnvironment>,
}

impl ResumeConnection {
	/// Connects the backend `handle` names at the configured destination.
	///
	/// Call it only after the job's journaled destination matched
	/// [`ExecutionSettings::destination_identity`]: this is the first contact
	/// with the destination. Command credentials resolve in the project
	/// Environment at `root`, under the workspace trust stored in `data_dir`.
	/// Environment credentials do not start a project Environment. A daemon
	/// spawned for a command credential uses a two-second idle timeout.
	///
	/// # Errors
	///
	/// Refuses a handle that names another backend before anything starts, and
	/// returns the profile, Environment, credential, or connection failure.
	///
	/// Refuses with [`RemoteError::NotAccepted`] first, before the handle is
	/// examined or any credential is resolved.
	pub async fn open(
		settings: &ExecutionSettings,
		handle: &ReattachHandle,
		ctx: Arc<Ctx>,
		root: &Path,
		data_dir: &Path,
		cancel: &CancellationToken,
	) -> Result<Self, RemoteError> {
		Self::connect_to(settings, &handle.backend, ctx, root, data_dir, cancel, Vec::new()).await
	}

	/// Connects the backend `named` at the configured destination, attaching
	/// `extensions` to the project Environment when any are given. With none, an
	/// environment credential starts no Environment.
	async fn connect_to(
		settings: &ExecutionSettings,
		named: &BackendId,
		ctx: Arc<Ctx>,
		root: &Path,
		data_dir: &Path,
		cancel: &CancellationToken,
		extensions: Vec<omp_envd::worker::ExtHostSpec>,
	) -> Result<Self, RemoteError> {
		settings.require_accepted()?;
		if named.as_str() == DELEGATED_BACKEND_NAME {
			return Err(RemoteError::DelegatedHandle { backend: named.clone() });
		}
		if named.as_str() != BACKEND_NAME {
			return Err(RemoteError::UnknownBackend { backend: named.clone() });
		}
		let (profile, cache) = settings.resolved_profile()?;
		let (credential, environment) = match settings.environment_credential()? {
			Some(credential) if extensions.is_empty() => (credential, None),
			held => {
				let state_dir = omp_env::project_state::directory(data_dir, root)
					.map_err(RemoteError::StateDirectory)?;
				fs::create_dir_all(&state_dir).map_err(RemoteError::StateDirectory)?;
				// No kernel is composed here, so the workspace's own stored decision
				// applies, failing closed when none was made.
				let workspace_trust = evaluate_workspace(data_dir, root).trust();
				let environment =
					omp_envd::ProjectEnvironment::attach(root, &state_dir, omp_envd::AttachOptions {
						py_eval:            false,
						approval_mode:      None,
						trusted_extensions: extensions,
						contributed_values: Vec::new(),
						con:                ctx,
						bridges:            omp_envd::RegistryBridges {
							content: omp_envd::ActiveContentInputs {
								workspace_trust,
								..omp_envd::ActiveContentInputs::default()
							},
							..omp_envd::RegistryBridges::default()
						},
						spawn_idle_timeout: Some(2),
						spawn_policy:       CfgFiles::new(Some(root))
							.ok()
							.and_then(|files| files.daemon_policy(workspace_trust).ok()),
					})
					.await
					.map_err(RemoteError::Environment)?;
				let credential = match held {
					Some(credential) => credential,
					None => {
						settings
							.credential(environment.client(), root, cancel)
							.await?
					},
				};
				(credential, Some(environment))
			},
		};
		let backend = ReapiBackend::connect(
			settings.endpoint.clone(),
			resume_config(profile, cache, credential),
			ResumeInputs,
		)
		.await
		.map_err(RemoteError::Execute)?;
		Ok(Self { backend, environment })
	}

	/// The connected backend.
	#[must_use]
	pub const fn backend(&self) -> &ReapiBackend<ResumeInputs> {
		&self.backend
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A configured endpoint and image with ADR 0047 C1 left unrecorded: the
	/// default, `sv_exec_accepted = false`.
	fn unaccepted_context(endpoint: &str) -> Ctx {
		let ctx = Ctx::new();
		SV_EXEC_REMOTE_ENDPOINT
			.set(&ctx, Str::new(endpoint))
			.unwrap();
		SV_EXEC_REMOTE_IMAGE
			.set(
				&ctx,
				Str::new_static(
					"image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
				),
			)
			.unwrap();
		ctx
	}

	/// [`unaccepted_context`] with the C1 acceptance marker set.
	fn context(endpoint: &str) -> Ctx {
		let ctx = unaccepted_context(endpoint);
		SV_EXEC_ACCEPTED.set(&ctx, true).unwrap();
		ctx
	}

	fn identity(endpoint: &str) -> DestinationIdentity {
		ExecutionSettings::generic(&context(endpoint))
			.unwrap()
			.destination_identity()
	}

	fn pins() -> RepoPins {
		RepoPins::for_image(
			omp_exec::ImageDigest::parse(
				"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			)
			.expect("digest"),
		)
	}

	#[test]
	fn unset_profile_convars_equal_the_portable_reapi_profile() {
		let ctx = context("grpcs://example.com");
		SV_EXEC_REMOTE_PROFILE
			.set(&ctx, Str::new_static("reapi"))
			.unwrap();
		SV_EXEC_REMOTE_CACHE
			.set(&ctx, Str::new_static("READ"))
			.unwrap();
		let (profile, cache) = ExecutionSettings::generic(&ctx)
			.unwrap()
			.resolved_profile()
			.unwrap();
		assert_eq!(profile, Profile::reapi());
		assert_eq!(cache, CachePolicy::Read);
	}

	#[test]
	fn operator_convars_reproduce_the_former_buildbuddy_profile_fields() {
		let ctx = context("grpcs://example.com");
		SV_EXEC_REMOTE_PROFILE
			.set(&ctx, Str::new_static("operator"))
			.unwrap();
		SV_EXEC_REMOTE_CREDENTIAL_HEADER
			.set(&ctx, Str::new_static("x-buildbuddy-api-key"))
			.unwrap();
		SV_EXEC_REMOTE_ARCH_SPELLING
			.set(&ctx, Str::new_static("short"))
			.unwrap();
		SV_EXEC_REMOTE_FIXED_PROPERTIES
			.set(&ctx, Str::new_static("workload-isolation-type=oci"))
			.unwrap();
		SV_EXEC_REMOTE_REFUSE_ACTION_CACHE.set(&ctx, true).unwrap();
		SV_EXEC_REMOTE_CACHE
			.set(&ctx, Str::new_static("off"))
			.unwrap();
		let (profile, cache) = ExecutionSettings::generic(&ctx)
			.unwrap()
			.resolved_profile()
			.unwrap();
		assert_eq!(profile.name.as_str(), "operator");
		assert_eq!(profile.credential_header.as_deref(), Some("x-buildbuddy-api-key"));
		assert_eq!(profile.arch, ArchSpelling::Short);
		assert_eq!(profile.image_property.as_str(), "container-image");
		assert_eq!(
			profile
				.fixed
				.get("workload-isolation-type")
				.map(Str::as_str),
			Some("oci")
		);
		assert_eq!(cache, CachePolicy::Off);
	}

	#[test]
	fn refuse_action_cache_rejects_non_off_cache_policy() {
		let ctx = context("grpcs://example.com");
		SV_EXEC_REMOTE_REFUSE_ACTION_CACHE.set(&ctx, true).unwrap();
		SV_EXEC_REMOTE_CACHE
			.set(&ctx, Str::new_static("read"))
			.unwrap();
		let err = ExecutionSettings::generic(&ctx)
			.unwrap()
			.resolved_profile()
			.unwrap_err();
		assert!(matches!(err, RemoteError::CachePolicyConflict), "got {err:?}");
	}

	#[test]
	fn fixed_properties_parse_comma_separated_pairs() {
		let fixed = parse_fixed_properties(" a=1 , b=two,c=3 ").unwrap();
		assert_eq!(fixed.get("a").map(Str::as_str), Some("1"));
		assert_eq!(fixed.get("b").map(Str::as_str), Some("two"));
		assert_eq!(fixed.get("c").map(Str::as_str), Some("3"));
		assert!(matches!(
			parse_fixed_properties("no-equals"),
			Err(RemoteError::InvalidFixedProperties)
		));
		assert!(matches!(
			parse_fixed_properties("=empty-key"),
			Err(RemoteError::InvalidFixedProperties)
		));
	}

	#[test]
	fn config_carries_the_validated_destination_and_pinned_toolchain() {
		let settings = ExecutionSettings::generic(&context("grpcs://example.com")).unwrap();
		let pins = pins();
		let config =
			settings.config(&pins, Profile::reapi(), CachePolicy::ReadWrite, Credential::new("token"));
		assert_eq!(config.id.as_str(), "remote");
		assert_eq!(config.instance.as_str(), "");
		assert_eq!(config.instance, settings.destination_identity().instance);
		assert_eq!(config.profile, Profile::reapi());
		assert_eq!(config.credential.as_ref().map(Credential::expose), Some("token"));
		assert_eq!(config.platform, Platform::LINUX_X86_64);
		assert_eq!(config.enforced, REMOTE_POSTURE);
		assert_eq!(config.cache, CachePolicy::ReadWrite);
		assert!(config.platform_properties.is_empty());
		assert_eq!(config.toolchains.len(), 1);
		let toolchain = &config.toolchains[CargoJust::toolchain(&pins).to_string().as_str()];
		assert_eq!(
			toolchain.image.as_deref(),
			Some("image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
		);
		assert_eq!(&*toolchain.env, [EnvEntry {
			name:  Str::new_static("PATH"),
			value: Str::new_static("/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin"),
		}]);
	}

	#[test]
	fn a_remote_image_without_a_sha256_digest_is_refused_when_settings_are_built() {
		let ctx = context("grpcs://example.com");
		SV_EXEC_REMOTE_IMAGE
			.set(&ctx, Str::new_static("image@sha256:abc"))
			.unwrap();
		assert!(matches!(ExecutionSettings::generic(&ctx), Err(RemoteError::Image(_))));
	}

	#[test]
	fn destination_identity_is_stable_and_distinguishes_endpoints() {
		let first = identity("grpcs://example.com");
		let same = identity("grpcs://example.com");
		let equivalent = identity("grpcs://example.com:443");
		let other = identity("grpcs://other.example.com");
		assert_eq!(first, same);
		assert_eq!(first, equivalent);
		assert_ne!(first, other);
		assert_ne!(identity("grpcs://example.com:8443"), identity("grpcs://example.com"));
		assert_ne!(identity("grpc://127.0.0.1:8980"), identity("grpcs://127.0.0.1:8980"));
		assert_eq!(first.backend.as_str(), "remote");
		assert_eq!(first.instance.as_str(), "");
		let json = serde_json::to_string(&first).unwrap();
		assert_eq!(serde_json::from_str::<DestinationIdentity>(&json).unwrap(), first);
	}

	#[test]
	fn resume_config_names_the_destination_and_pins_no_toolchain() {
		let settings = ExecutionSettings::generic(&context("grpcs://example.com")).unwrap();
		let config = resume_config(Profile::reapi(), CachePolicy::Read, Credential::new("token"));
		assert_eq!(config.id, settings.destination_identity().backend);
		assert_eq!(config.instance, settings.destination_identity().instance);
		assert_eq!(config.profile, Profile::reapi());
		assert_eq!(config.credential.as_ref().map(Credential::expose), Some("token"));
		assert_eq!(config.platform, Platform::LINUX_X86_64);
		assert_eq!(config.enforced, REMOTE_POSTURE);
		assert_eq!(config.cache, CachePolicy::Read);
		assert!(config.platform_properties.is_empty());
		assert!(config.toolchains.is_empty());
	}

	#[tokio::test]
	async fn resume_refuses_a_delegated_handle_with_a_typed_error() {
		let settings = ExecutionSettings::generic(&context("grpcs://example.com")).unwrap();
		let handle = ReattachHandle::new(
			BackendId::new_static(DELEGATED_BACKEND_NAME),
			Str::new_static("operations/1"),
			omp_exec::ExecutionId::new_static("exec-1"),
		);
		let missing = Path::new("/nonexistent/omp-resume");
		let opened = ResumeConnection::open(
			&settings,
			&handle,
			Arc::new(Ctx::new()),
			missing,
			missing,
			&CancellationToken::new(),
		)
		.await;
		assert!(matches!(
			&opened,
			Err(RemoteError::DelegatedHandle { backend }) if backend.as_str() == DELEGATED_BACKEND_NAME
		));
	}

	#[tokio::test]
	async fn resume_refuses_a_handle_for_another_backend_before_opening_anything() {
		let settings = ExecutionSettings::generic(&context("grpcs://example.com")).unwrap();
		let handle = ReattachHandle::new(
			BackendId::new_static("other"),
			Str::new_static("operations/1"),
			omp_exec::ExecutionId::new_static("exec-1"),
		);
		let missing = Path::new("/nonexistent/omp-resume");
		let opened = ResumeConnection::open(
			&settings,
			&handle,
			Arc::new(Ctx::new()),
			missing,
			missing,
			&CancellationToken::new(),
		)
		.await;
		assert!(
			matches!(&opened, Err(RemoteError::UnknownBackend { backend }) if backend.as_str() == "other")
		);
	}

	#[tokio::test]
	async fn resume_environment_credential_does_not_start_project_environment() {
		let temp = tempfile::tempdir().unwrap();
		let data_dir = temp.path().join("uncreated-data");
		let mut settings = ExecutionSettings::generic(&context("grpc://127.0.0.1:1")).unwrap();
		settings.credential_source = Str::new_static("env:PATH");
		let handle = ReattachHandle::new(
			BackendId::new_static("remote"),
			Str::new_static("operations/1"),
			omp_exec::ExecutionId::new_static("exec-1"),
		);
		let opened = tokio::time::timeout(
			Duration::from_secs(5),
			ResumeConnection::open(
				&settings,
				&handle,
				Arc::new(Ctx::new()),
				temp.path(),
				&data_dir,
				&CancellationToken::new(),
			),
		)
		.await
		.expect("connection attempt is bounded");
		assert!(opened.is_err());
		assert!(!data_dir.exists(), "environment credential must not start an environment");
		settings.credential_source = Str::new_static("!printf token");
		assert!(settings.environment_credential().unwrap().is_none());
	}

	#[test]
	fn only_a_profile_an_admitted_parent_names_skips_the_operator_credential() {
		let ctx = context("grpcs://example.com");
		let admitted = [DelegateParent::new("acme", 1)];
		for (profile, parents, needed) in [
			("reapi", &admitted[..], true),
			("operator", &admitted[..], true),
			("acme", &admitted[..], false),
			("acme", &[][..], true),
		] {
			SV_EXEC_REMOTE_PROFILE.set(&ctx, Str::new(profile)).unwrap();
			let settings = ExecutionSettings::generic(&ctx).unwrap();
			assert_eq!(
				settings.needs_operator_credential(parents),
				needed,
				"profile {profile}: the host resolves sv_exec_remote_credential only when it sends it"
			);
		}
	}

	/// The shipped `buildbuddy` extension is still selected by the profile name
	/// operators set, and its device calls carry the revision core used to
	/// spell. Both now come from its manifest key, not from core.
	#[test]
	fn the_shipped_delegate_extension_keeps_its_profile_and_revision() {
		use crate::discovery::native::{
			NativeAdmissionOptions, NativeLoadMode, admit_native_extensions,
		};

		let root =
			std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/buildbuddy");
		let tree = tempfile::tempdir().expect("tree");
		let admitted = admit_native_extensions(tree.path(), tree.path(), NativeAdmissionOptions {
			explicit_roots:    std::slice::from_ref(&root),
			mode:              NativeLoadMode::ExplicitOnly,
			include_workspace: false,
			setting_overrides: &[],
			disabled:          &[],
		})
		.expect("the shipped extension is admitted");
		let specs = admitted
			.into_iter()
			.map(|extension| extension.spec)
			.collect::<Vec<_>>();
		let parents = DelegateParent::declared_by(&specs);
		let ctx = context("grpcs://example.com");
		SV_EXEC_REMOTE_PROFILE
			.set(&ctx, Str::new_static("buildbuddy"))
			.unwrap();
		let settings = ExecutionSettings::generic(&ctx).unwrap();
		let parent = settings
			.delegate(&parents)
			.expect("the operator's profile selects the shipped delegate");
		assert_eq!(parent.revision().as_str(), "buildbuddy.1");
		assert!(!settings.needs_operator_credential(&parents));
	}

	#[test]
	fn c1_defaults_to_unaccepted_and_the_snapshot_fixes_the_answer() {
		let ctx = unaccepted_context("grpcs://example.com");
		assert!(!SV_EXEC_ACCEPTED.get(&ctx));
		let before = ExecutionSettings::generic(&ctx).unwrap();
		assert!(matches!(before.require_accepted(), Err(RemoteError::NotAccepted)));
		SV_EXEC_ACCEPTED.set(&ctx, true).unwrap();
		// A snapshot taken while C1 was open stays refused; a later one is accepted.
		assert!(matches!(before.require_accepted(), Err(RemoteError::NotAccepted)));
		assert!(
			ExecutionSettings::generic(&ctx)
				.unwrap()
				.require_accepted()
				.is_ok()
		);
	}

	#[test]
	fn the_refusal_names_the_unmet_gate() {
		let message = RemoteError::NotAccepted.to_string();
		assert!(message.contains("ADR 0047"), "{message}");
		assert!(message.contains("C1"), "{message}");
		assert!(message.contains("G3"), "{message}");
		assert!(message.contains("sv_exec_accepted"), "{message}");
	}

	#[tokio::test]
	async fn resume_refuses_every_handle_until_c1_is_accepted() {
		let missing = Path::new("/nonexistent/omp-resume");
		let handle = |backend: &'static str| {
			ReattachHandle::new(
				BackendId::new_static(backend),
				Str::new_static("operations/1"),
				omp_exec::ExecutionId::new_static("exec-1"),
			)
		};
		let refused = ExecutionSettings::generic(&unaccepted_context("grpcs://example.com")).unwrap();
		// Even a handle for this backend is refused, before a credential is resolved
		// or an Environment started: nothing under `missing` is touched.
		for backend in [BACKEND_NAME, "other"] {
			let opened = ResumeConnection::open(
				&refused,
				&handle(backend),
				Arc::new(Ctx::new()),
				missing,
				missing,
				&CancellationToken::new(),
			)
			.await;
			assert!(matches!(&opened, Err(RemoteError::NotAccepted)), "{backend}");
		}
		// With C1 recorded the gate steps aside and the existing checks run.
		let accepted = ExecutionSettings::generic(&context("grpcs://example.com")).unwrap();
		let opened = ResumeConnection::open(
			&accepted,
			&handle("other"),
			Arc::new(Ctx::new()),
			missing,
			missing,
			&CancellationToken::new(),
		)
		.await;
		assert!(matches!(&opened, Err(RemoteError::UnknownBackend { .. })));
	}
}
