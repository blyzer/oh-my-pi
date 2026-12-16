//! REAPI action construction, CAS upload, execution streaming and cancellation.
//!
//! The backend is generic over the caller-owned blob authority. It never opens
//! a path or keeps a second blob store: capture and reads are delegated to
//! [`crate::cas::InputSource`].

use std::{
	collections::BTreeMap,
	io,
	sync::{Arc, OnceLock},
	time::Duration,
};

use bytes::{Bytes, BytesMut};
use omp_adw::Posture;
use omp_core::{Hash32, Str};
use omp_exec::{
	Artifact, BackendCapabilities, BackendId, CachePolicy, CancelOutcome, EnvEntry,
	ExecutionBackend, ExecutionError, ExecutionEvent, ExecutionRequest, ExecutionResult,
	ExecutionRun, InputSet, Logs, Outcome, OutputSpec, Platform, ReattachHandle, RecoverError,
	Recovered, RecoveryKey, ResumeSupport, Timing, TransferCounts,
};
use omp_observability::attrs::omp_exec as exec_attrs;
use parking_lot::Mutex;
use prost::Message as _;
use prost_types::Duration as WireDuration;
use tonic::{Code, Request, Status, metadata::MetadataValue, transport::Channel};
use tracing::Instrument as _;

use crate::{
	capabilities::{self, Capabilities},
	cas::{self, InputSource},
	digest::{self, DigestError},
	endpoint::Endpoint,
	lookup::{self, LookupAlreadySet, LookupQuery, OperationLookup},
	profile::{Credential, Profile},
	proto::{
		build::bazel::remote::execution::v2 as wire,
		google::{bytestream, longrunning},
	},
	status::{self, Phase},
	tree::{self, InputFile},
};

/// A toolchain image and the environment it contributes to an action.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Toolchain {
	/// Digest-pinned image reference, if the service profile requires one.
	pub image: Option<Str>,
	/// Image-provided environment variables.
	pub env:   Arc<[EnvEntry]>,
}

/// Configuration for a [`ReapiBackend`].
#[derive(Debug, Clone)]
pub struct Config {
	/// Operator identity for this backend.
	pub id:                  BackendId,
	/// REAPI instance name.
	pub instance:            Str,
	/// Service profile (portable REAPI or another profile expressed as data).
	pub profile:             Profile,
	/// Credential written only to the profile's metadata header.
	pub credential:          Option<Credential>,
	/// Platform offered by this backend.
	pub platform:            Platform,
	/// Enforced posture offered by this backend.
	pub enforced:            Posture,
	/// Action-cache policy.
	pub cache:               CachePolicy,
	/// Extra action platform properties.
	pub platform_properties: BTreeMap<Str, Str>,
	/// Toolchain mapping supplied by the composing layer.
	pub toolchains:          BTreeMap<Str, Toolchain>,
}

/// A connected generic REAPI backend.
#[derive(Clone)]
pub struct ReapiBackend<S> {
	inner: Arc<BackendInner<S>>,
}

struct BackendInner<S> {
	source:              S,
	profile:             Profile,
	credential:          Option<Credential>,
	instance:            Str,
	clients:             Clients,
	caps:                Capabilities,
	backend_caps:        BackendCapabilities,
	cache:               CachePolicy,
	platform_properties: BTreeMap<Str, Str>,
	toolchains:          BTreeMap<Str, Toolchain>,
	id:                  BackendId,
	lookup:              OnceLock<Arc<dyn OperationLookup>>,
	issued:              Mutex<BTreeMap<omp_exec::ExecutionId, omp_exec::Digest>>,
}

#[derive(Clone)]
struct Clients {
	cas:          wire::content_addressable_storage_client::ContentAddressableStorageClient<Channel>,
	capabilities: wire::capabilities_client::CapabilitiesClient<Channel>,
	byte_stream:  bytestream::byte_stream_client::ByteStreamClient<Channel>,
	execution:    wire::execution_client::ExecutionClient<Channel>,
	operations:   longrunning::operations_client::OperationsClient<Channel>,
}

/// An error while establishing a transport connection.
#[derive(Debug, thiserror::Error)]
enum ConnectError {
	/// Tonic rejected the endpoint or failed to connect.
	#[error("REAPI transport connection failed")]
	Transport(#[source] tonic::transport::Error),
}

/// An error in a local request or a malformed remote response.
#[derive(Debug, thiserror::Error)]
enum DecodeError {
	/// A protobuf `Any` could not be decoded.
	#[error("REAPI response protobuf is malformed")]
	Proto(#[source] prost::DecodeError),
	/// The response omitted a required action result.
	#[error("REAPI completed operation omitted its action result")]
	MissingResult,
	/// The request had no captured inputs.
	#[error("REAPI execution request has no captured input set")]
	MissingInputs,
	/// Metadata could not be encoded as a gRPC value.
	#[error("REAPI credential metadata is invalid")]
	Metadata(#[source] tonic::metadata::errors::InvalidMetadataValue),
}

/// The inputs of a request no longer produce the action its recovery key names.
#[derive(Debug, thiserror::Error)]
#[error("request inputs changed after its recovery key was issued")]
struct InputsChanged {
	/// Digest of the action the issued key names.
	issued:  omp_exec::Digest,
	/// Digest of the action the inputs produce now.
	rebuilt: omp_exec::Digest,
}

fn inputs_changed(issued: omp_exec::Digest, rebuilt: omp_exec::Digest) -> ExecutionError {
	ExecutionError::InputCapture { source: Arc::new(InputsChanged { issued, rebuilt }) }
}

fn foreign<E: std::error::Error + Send + Sync + 'static>(
	error: E,
) -> Arc<dyn std::error::Error + Send + Sync> {
	Arc::new(error)
}

fn config_error<E: std::error::Error + Send + Sync + 'static>(error: E) -> ExecutionError {
	ExecutionError::Config { source: foreign(error) }
}

fn transport<E: std::error::Error + Send + Sync + 'static>(error: E) -> ExecutionError {
	ExecutionError::Transport { source: foreign(error) }
}

impl<S> ReapiBackend<S>
where
	S: InputSource,
{
	/// Connects to an endpoint and loads the server's REAPI capabilities.
	///
	/// # Errors
	///
	/// Returns a typed transport, configuration, authentication, or capability
	/// error when the endpoint cannot serve this backend.
	pub async fn connect(
		endpoint: Endpoint,
		config: Config,
		source: S,
	) -> Result<Self, ExecutionError> {
		let mut builder = tonic::transport::Endpoint::from_shared(endpoint.transport_url())
			.map_err(config_error)?
			.connect_timeout(Duration::from_secs(30));
		if endpoint.scheme() == crate::endpoint::Scheme::Tls {
			builder = builder
				.tls_config(tonic::transport::ClientTlsConfig::new().with_webpki_roots())
				.map_err(config_error)?;
		}
		let channel = builder
			.connect()
			.await
			.map_err(ConnectError::Transport)
			.map_err(transport)?;
		let clients = Clients {
			cas:
				wire::content_addressable_storage_client::ContentAddressableStorageClient::new(
					channel.clone(),
				),
			capabilities: wire::capabilities_client::CapabilitiesClient::new(channel.clone()),
			byte_stream:  bytestream::byte_stream_client::ByteStreamClient::new(channel.clone()),
			execution:    wire::execution_client::ExecutionClient::new(channel.clone()),
			operations:   longrunning::operations_client::OperationsClient::new(channel),
		};
		let reply = clients_capabilities(&clients, &config).await?;
		let caps = capabilities::interpret(&reply).map_err(config_error)?;
		let backend_caps = BackendCapabilities {
			platforms:      Arc::new([config.platform]),
			needs:          omp_exec::NeedSet::new(),
			max_timeout:    None,
			action_cache:   caps.action_cache,
			cancel:         caps.cancel,
			max_blob_bytes: caps.max_blob_bytes,
			resume:         ResumeSupport::Reattach,
			warm_caches:    false,
			enforced:       config.enforced,
		};
		Ok(Self {
			inner: Arc::new(BackendInner {
				source,
				profile: config.profile,
				credential: config.credential,
				instance: config.instance,
				clients,
				caps,
				backend_caps,
				cache: config.cache,
				platform_properties: config.platform_properties,
				toolchains: config.toolchains,
				id: config.id,
				lookup: OnceLock::new(),
				issued: Mutex::new(BTreeMap::new()),
			}),
		})
	}

	/// Creates a connected backend from an already-open channel. This is useful
	/// for tests and for callers that own channel construction and TLS policy.
	///
	/// The caller supplies capabilities obtained from `GetCapabilities`.
	pub fn from_channel(channel: Channel, config: Config, caps: Capabilities, source: S) -> Self {
		let clients = Clients {
			cas:
				wire::content_addressable_storage_client::ContentAddressableStorageClient::new(
					channel.clone(),
				),
			capabilities: wire::capabilities_client::CapabilitiesClient::new(channel.clone()),
			byte_stream:  bytestream::byte_stream_client::ByteStreamClient::new(channel.clone()),
			execution:    wire::execution_client::ExecutionClient::new(channel.clone()),
			operations:   longrunning::operations_client::OperationsClient::new(channel),
		};
		let backend_caps = BackendCapabilities {
			platforms:      Arc::new([config.platform]),
			needs:          omp_exec::NeedSet::new(),
			max_timeout:    None,
			action_cache:   caps.action_cache,
			cancel:         caps.cancel,
			resume:         ResumeSupport::Reattach,
			max_blob_bytes: caps.max_blob_bytes,
			warm_caches:    false,
			enforced:       config.enforced,
		};
		Self {
			inner: Arc::new(BackendInner {
				source,
				profile: config.profile,
				credential: config.credential,
				instance: config.instance,
				clients,
				caps,
				backend_caps,
				cache: config.cache,
				platform_properties: config.platform_properties,
				toolchains: config.toolchains,
				id: config.id,
				lookup: OnceLock::new(),
				issued: Mutex::new(BTreeMap::new()),
			}),
		}
	}

	/// Installs the lookup [`ExecutionBackend::recover`] asks to find an
	/// accepted operation again.
	///
	/// Set once, and visible to every clone of this backend: the lookup is
	/// part of the backend's identity, not of one handle to it. Without one,
	/// `recover` fails with [`RecoverError::Unavailable`]. The recovery key is
	/// issued either way: it does not depend on a lookup, so a process that only
	/// starts work can still journal it for a later process that recovers.
	///
	/// # Errors
	///
	/// [`LookupAlreadySet`] when a lookup is already installed; the existing
	/// one is kept.
	pub fn with_lookup(&self, lookup: Arc<dyn OperationLookup>) -> Result<(), LookupAlreadySet> {
		self.inner.lookup.set(lookup).map_err(|_| LookupAlreadySet)
	}

	/// Returns the server capabilities loaded at connection time.
	pub fn reapi_capabilities(&self) -> &Capabilities {
		&self.inner.caps
	}
}

async fn clients_capabilities(
	clients: &Clients,
	config: &Config,
) -> Result<wire::ServerCapabilities, ExecutionError> {
	let request = with_metadata(
		Request::new(wire::GetCapabilitiesRequest { instance_name: config.instance.to_string() }),
		&config.profile,
		config.credential.as_ref(),
	)?;
	let mut client = clients.capabilities.clone();
	client
		.get_capabilities(request)
		.await
		.map(|reply| reply.into_inner())
		.map_err(|error| {
			status::classify(error, Phase::FindMissing, &config.id, Duration::from_secs(30), None)
		})
}

fn add_request_metadata<T>(request: &mut Request<T>, id: &omp_exec::ExecutionId) {
	let metadata = wire::RequestMetadata {
		tool_details: Some(wire::ToolDetails {
			tool_name:    "omp".to_owned(),
			tool_version: env!("CARGO_PKG_VERSION").to_owned(),
		}),
		tool_invocation_id: id.to_string(),
		..Default::default()
	};
	let mut bytes = Vec::new();
	if metadata.encode(&mut bytes).is_ok() {
		if let Ok(value) = tonic::metadata::MetadataValue::try_from(bytes) {
			request
				.metadata_mut()
				.insert_bin("build.bazel.remote.execution.v2.requestmetadata-bin", value);
		}
	}
}

fn with_metadata<T>(
	mut request: Request<T>,
	profile: &Profile,
	credential: Option<&Credential>,
) -> Result<Request<T>, ExecutionError> {
	if let (Some(header), Some(credential)) = (&profile.credential_header, credential) {
		let key = tonic::metadata::MetadataKey::from_bytes(header.as_bytes())
			.map_err(|_| config_error(DecodeError::MissingResult))?;
		let mut value = MetadataValue::try_from(credential.expose())
			.map_err(DecodeError::Metadata)
			.map_err(config_error)?;
		value.set_sensitive(true);
		request.metadata_mut().insert(key, value);
	}
	Ok(request)
}

impl<S> ExecutionBackend for ReapiBackend<S>
where
	S: InputSource,
{
	type Run = ReapiRun<S>;

	fn id(&self) -> &BackendId<str> {
		&self.inner.id
	}

	fn capabilities(&self) -> &BackendCapabilities {
		&self.inner.backend_caps
	}

	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		let this = self.clone();
		async move { this.start_request(request).await }
	}

	fn reattach(
		&self,
		handle: ReattachHandle,
		context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		let this = self.clone();
		async move { this.reattach_request(handle, context).await }
	}

	fn recovery_key(
		&self,
		request: &ExecutionRequest,
	) -> impl Future<Output = Result<Option<RecoveryKey>, ExecutionError>> + Send + '_ {
		let this = self.clone();
		let request = request.clone();
		async move { this.issue_recovery_key(request).await }
	}

	fn recover(
		&self,
		key: RecoveryKey,
		context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Recovered<Self::Run>, RecoverError>> + Send + '_ {
		let this = self.clone();
		async move { this.recover_request(key, context).await }
	}
}

impl<S> ReapiBackend<S>
where
	S: InputSource,
{
	/// Downloads one verified REAPI blob from the backend CAS.
	///
	/// The returned bytes are verified against both the declared length and
	/// SHA-256 digest before they escape the backend.
	pub async fn download_blob(&self, digest: omp_exec::Digest) -> Result<Bytes, ExecutionError> {
		let resource = cas::read_resource(
			self.inner.instance.as_str(),
			&digest.hash.to_hex().to_string(),
			digest.size,
			cas::Compression::Identity,
		);
		let request = with_metadata(
			Request::new(bytestream::ReadRequest {
				resource_name: resource,
				read_offset:   0,
				read_limit:    0,
			}),
			&self.inner.profile,
			self.inner.credential.as_ref(),
		)?;
		let mut client = self.inner.clients.byte_stream.clone();
		let mut stream = client
			.read(request)
			.await
			.map_err(|error| {
				status::classify(
					error,
					Phase::Download,
					&self.inner.id,
					Duration::from_secs(30),
					Some(digest),
				)
			})?
			.into_inner();
		let capacity = usize::try_from(digest.size.min(8 * 1024 * 1024)).unwrap_or(8 * 1024 * 1024);
		let mut bytes = BytesMut::with_capacity(capacity);
		while let Some(response) = stream.message().await.map_err(|error| {
			status::classify(
				error,
				Phase::Download,
				&self.inner.id,
				Duration::from_secs(30),
				Some(digest),
			)
		})? {
			bytes.extend_from_slice(&response.data);
			if bytes.len() as u64 > digest.size {
				return Err(ExecutionError::OutputRetrieval {
					source: Arc::new(io::Error::new(
						io::ErrorKind::InvalidData,
						"REAPI blob exceeded digest size",
					)),
				});
			}
		}
		let bytes = bytes.freeze();
		if bytes.len() as u64 != digest.size || Hash32::sum(&bytes) != digest.hash {
			return Err(ExecutionError::OutputRetrieval {
				source: Arc::new(io::Error::new(
					io::ErrorKind::InvalidData,
					"REAPI blob digest mismatch",
				)),
			});
		}
		Ok(bytes)
	}

	/// Issues the recovery key for `request`: the action digest it will run as,
	/// computed without contacting the backend.
	///
	/// The key does not depend on whether a lookup is installed: the digest is
	/// a function of the request and this backend's configuration alone, and the
	/// caller journals the key before it can know which process will recover.
	/// The digest is remembered per execution id so that
	/// [`Self::start_request`] can refuse inputs that changed since.
	async fn issue_recovery_key(
		&self,
		request: ExecutionRequest,
	) -> Result<Option<RecoveryKey>, ExecutionError> {
		let action = self.build_action(&request).await?;
		self.remember_issued(&request.id, action.digest)?;
		Ok(Some(RecoveryKey::new(
			self.inner.id.clone(),
			request.id,
			action.digest,
			self.inner.instance.clone(),
			self.inner.cache,
		)))
	}

	/// Remembers the digest issued for `id`; a different digest for an id that
	/// already has one is refused, since the journal may hold the first key.
	fn remember_issued(
		&self,
		id: &omp_exec::ExecutionId,
		digest: omp_exec::Digest,
	) -> Result<(), ExecutionError> {
		let mut issued = self.inner.issued.lock();
		match issued.get(id).copied() {
			Some(first) if first != digest => Err(inputs_changed(first, digest)),
			Some(_) => Ok(()),
			None => {
				issued.insert(id.clone(), digest);
				Ok(())
			},
		}
	}

	/// Refuses a start whose rebuilt action differs from the one a recovery
	/// key was issued for; a request without an issued key is not compared.
	fn check_issued(
		&self,
		id: &omp_exec::ExecutionId,
		rebuilt: omp_exec::Digest,
	) -> Result<(), ExecutionError> {
		let issued = self.inner.issued.lock().get(id).copied();
		match issued {
			Some(issued) if issued != rebuilt => Err(inputs_changed(issued, rebuilt)),
			_ => Ok(()),
		}
	}

	/// Finds the operation `key` was submitted as and watches it. Read-only:
	/// it never calls `Execute`, never reads the action cache and uploads
	/// nothing.
	///
	/// An instance mismatch is reported as [`RecoverError::KeyMismatch`], whose
	/// fields name backends only, so both ids are this backend's.
	async fn recover_request(
		&self,
		key: RecoveryKey,
		context: omp_exec::ReattachContext,
	) -> Result<Recovered<ReapiRun<S>>, RecoverError> {
		if key.backend != self.inner.id || key.instance != self.inner.instance {
			return Err(RecoverError::KeyMismatch {
				expected: self.inner.id.clone(),
				found:    key.backend,
			});
		}
		let Some(lookup) = self.inner.lookup.get() else {
			return Err(RecoverError::Unavailable);
		};
		let query = LookupQuery {
			instance:      key.instance.clone(),
			invocation_id: key.id.clone(),
			action:        key.action,
		};
		let candidates = lookup
			.candidates(&query)
			.await
			.map_err(|error| RecoverError::Lookup(Arc::new(error)))?;
		let operation = lookup::select_operation(&key, &candidates)?;
		let handle = ReattachHandle::new(self.inner.id.clone(), operation, key.id);
		let run = self
			.open_wait(handle.clone(), context)
			.await
			.map_err(RecoverError::Watch)?;
		Ok(Recovered { run, handle })
	}

	async fn start_request(&self, request: ExecutionRequest) -> Result<ReapiRun<S>, ExecutionError> {
		let prepared = self.build_action(&request).await?;
		let action_digest = prepared.digest;
		self.check_issued(&request.id, action_digest)?;
		self.upload_action(prepared).await?;
		let action_timeout = request.timeout;
		let outputs = request.outputs.clone();
		let request_id = request.id.clone();
		let request_wire = wire::ExecuteRequest {
			instance_name: self.inner.instance.to_string(),
			skip_cache_lookup: self.inner.cache == CachePolicy::Off,
			action_digest: Some(digest::to_wire(action_digest)),
			..Default::default()
		};
		let request = with_metadata(
			Request::new(request_wire),
			&self.inner.profile,
			self.inner.credential.as_ref(),
		)?;
		let mut request = request;
		add_request_metadata(&mut request, &request_id);
		let mut execution = self.inner.clients.execution.clone();
		let started = tokio::time::Instant::now();
		let stream = execution.execute(request).await.map_err(|error| {
			status::classify(
				error,
				Phase::Execute,
				&self.inner.id,
				action_timeout,
				Some(action_digest),
			)
		})?;
		self.inner.issued.lock().remove(&request_id);
		Ok(ReapiRun::new(
			self.clone(),
			stream.into_inner(),
			request_id,
			outputs,
			action_timeout,
			started,
		))
	}

	async fn reattach_request(
		&self,
		handle: ReattachHandle,
		context: omp_exec::ReattachContext,
	) -> Result<ReapiRun<S>, ExecutionError> {
		let unknown = ExecutionError::EffectsUnknown { handle: handle.clone() };
		self.open_wait(handle, context).await.map_err(|_| unknown)
	}

	/// Opens `WaitExecution` for the operation `handle` names and returns a run
	/// watching it. The error is the classified cause; the caller decides what
	/// it means for the work.
	async fn open_wait(
		&self,
		handle: ReattachHandle,
		context: omp_exec::ReattachContext,
	) -> Result<ReapiRun<S>, ExecutionError> {
		let started = tokio::time::Instant::now();
		let request_wire = wire::WaitExecutionRequest { name: handle.operation.to_string() };
		let request = with_metadata(
			Request::new(request_wire),
			&self.inner.profile,
			self.inner.credential.as_ref(),
		)?;
		let mut execution = self.inner.clients.execution.clone();
		let remaining = context
			.remaining_deadline
			.saturating_sub(started.elapsed())
			.max(REATTACH_RPC_FLOOR);
		let stream = tokio::time::timeout(remaining, execution.wait_execution(request))
			.await
			.map_err(|_| ExecutionError::TimedOut { limit: remaining })?
			.map_err(|error| {
				status::classify(error, Phase::Execute, &self.inner.id, remaining, None)
			})?;
		let mut run = ReapiRun::new(
			self.clone(),
			stream.into_inner(),
			handle.id.clone(),
			context.outputs,
			context.remaining_deadline,
			started,
		);
		*run.operation.lock() = Some(handle.operation.clone());
		run.state = RunState::Accepted { handle };
		Ok(run)
	}

	/// Builds the action `request` runs as, without contacting the backend.
	///
	/// Only the input source is read; nothing is uploaded and no REAPI call is
	/// made, so the digest returned is the digest [`Self::upload_action`] and
	/// `Execute` use for the same request and inputs.
	async fn build_action(
		&self,
		request: &ExecutionRequest,
	) -> Result<PreparedAction, ExecutionError> {
		let InputSet { manifest, .. } = request
			.inputs
			.as_ref()
			.ok_or_else(|| config_error(DecodeError::MissingInputs))?;
		let files = self
			.inner
			.source
			.files(*manifest)
			.await
			.map_err(|error| ExecutionError::InputCapture { source: foreign(error) })?;
		let tree = tree::build(&files).map_err(config_error)?;
		let toolchain = self.inner.toolchains.get(request.toolchain.as_str());
		let mut env = request.env.iter().cloned().collect::<Vec<_>>();
		if let Some(toolchain) = toolchain {
			env.extend(toolchain.env.iter().cloned());
		}
		let command = wire::Command {
			arguments: request.argv.iter().map(ToString::to_string).collect(),
			environment_variables: env
				.into_iter()
				.map(|entry| wire::command::EnvironmentVariable {
					name:  entry.name.to_string(),
					value: entry.value.to_string(),
				})
				.collect(),
			output_paths: output_paths(&request.outputs),
			working_directory: request.cwd.to_string(),
			..Default::default()
		};
		let command_bytes = command.encode_to_vec();
		let command_digest = blob_digest(&command_bytes);
		let mut platform_properties = self
			.inner
			.profile
			.platform_properties(request.platform.platform(), &self.inner.platform_properties);
		if let Some(toolchain) = toolchain.and_then(|toolchain| toolchain.image.as_ref()) {
			platform_properties.push((self.inner.profile.image_property.clone(), toolchain.clone()));
			platform_properties.sort_by(|left, right| left.0.cmp(&right.0));
		}
		let platform = wire::Platform {
			properties: platform_properties
				.into_iter()
				.map(|(name, value)| wire::platform::Property {
					name:  name.to_string(),
					value: value.to_string(),
				})
				.collect(),
		};
		let action = wire::Action {
			command_digest: Some(digest::to_wire(command_digest)),
			input_root_digest: Some(digest::to_wire(tree.root)),
			timeout: Some(timeout(request.timeout)),
			do_not_cache: matches!(self.inner.cache, CachePolicy::Off | CachePolicy::Read),
			platform: Some(platform),
			..Default::default()
		};
		let action_bytes = action.encode_to_vec();
		let action_digest = blob_digest(&action_bytes);
		let mut blobs = Vec::with_capacity(tree.directories.len() + 2);
		for (digest, directory) in tree.directories {
			blobs.push((digest, Bytes::from(directory.encode_to_vec())));
		}
		blobs.push((command_digest, Bytes::from(command_bytes)));
		blobs.push((action_digest, Bytes::from(action_bytes)));
		Ok(PreparedAction { digest: action_digest, files, blobs })
	}

	/// Uploads the blobs of a built action that the CAS is missing.
	async fn upload_action(&self, prepared: PreparedAction) -> Result<(), ExecutionError> {
		let PreparedAction { files, blobs, .. } = prepared;
		let stats = self
			.upload(&files, blobs)
			.instrument(tracing::info_span!("omp.exec.upload"))
			.await?;
		tracing::info!(
			{ exec_attrs::CAS_HITS } = stats.cas_hits,
			{ exec_attrs::CAS_MISSES } = stats.cas_misses,
			{ exec_attrs::UPLOAD_BLOBS } = stats.blobs,
			{ exec_attrs::UPLOAD_BYTES } = stats.bytes,
			"upload complete"
		);
		Ok(())
	}

	async fn upload(
		&self,
		files: &[InputFile],
		mut generated: Vec<(omp_exec::Digest, Bytes)>,
	) -> Result<UploadStats, ExecutionError> {
		for file in files {
			if !generated.iter().any(|(digest, _)| digest == &file.digest) {
				generated.push((
					file.digest,
					self
						.inner
						.source
						.read(file.digest)
						.await
						.map_err(|_| ExecutionError::Cas {
							op:     omp_exec::CasOp::Upload,
							digest: file.digest,
						})?,
				));
			}
		}
		let digests: Vec<_> = generated.iter().map(|(digest, _)| *digest).collect();
		let request = with_metadata(
			Request::new(wire::FindMissingBlobsRequest {
				instance_name:   self.inner.instance.to_string(),
				blob_digests:    digests.iter().copied().map(digest::to_wire).collect(),
				digest_function: wire::digest_function::Value::Sha256 as i32,
			}),
			&self.inner.profile,
			self.inner.credential.as_ref(),
		)?;
		let mut client = self.inner.clients.cas.clone();
		let missing = client
			.find_missing_blobs(request)
			.await
			.map_err(|error| {
				status::classify(
					error,
					Phase::FindMissing,
					&self.inner.id,
					Duration::from_secs(30),
					None,
				)
			})?
			.into_inner()
			.missing_blob_digests;
		let missing = missing
			.iter()
			.map(digest::from_wire)
			.collect::<Result<Vec<_>, DigestError>>()
			.map_err(config_error)?;
		let total = digests.len() as u32;
		let misses = missing.len() as u32;
		let hits = total.saturating_sub(misses);
		let missing_bytes: u64 = missing.iter().map(|d| d.size).sum();
		let plan = cas::plan_upload(&missing, &self.inner.caps);
		for batch in plan.batches {
			let requests = batch
				.iter()
				.map(|digest| {
					let data = generated
						.iter()
						.find(|(candidate, _)| candidate == digest)
						.map_or_else(Bytes::new, |(_, data)| data.clone());
					wire::batch_update_blobs_request::Request {
						digest: Some(digest::to_wire(*digest)),
						data,
						compressor: wire::compressor::Value::Identity as i32,
					}
				})
				.collect();
			let request = with_metadata(
				Request::new(wire::BatchUpdateBlobsRequest {
					instance_name: self.inner.instance.to_string(),
					requests,
					digest_function: wire::digest_function::Value::Sha256 as i32,
				}),
				&self.inner.profile,
				self.inner.credential.as_ref(),
			)?;
			let reply = client
				.batch_update_blobs(request)
				.await
				.map_err(|error| {
					status::classify(error, Phase::Upload, &self.inner.id, Duration::from_secs(30), None)
				})?
				.into_inner();
			for response in reply.responses {
				if let Some(status) = response.status.filter(|status| status.code != 0) {
					return Err(status::classify(
						wire_status(status, self.inner.credential.as_ref()),
						Phase::Upload,
						&self.inner.id,
						Duration::from_secs(30),
						response
							.digest
							.and_then(|digest| digest::from_wire(&digest).ok()),
					));
				}
			}
		}
		for digest in plan.streamed {
			self.stream_blob(digest).await?;
		}
		Ok(UploadStats {
			cas_hits:   hits,
			cas_misses: misses,
			blobs:      misses,
			bytes:      missing_bytes,
		})
	}

	async fn stream_blob(&self, digest: omp_exec::Digest) -> Result<(), ExecutionError> {
		let source = self.inner.source.clone();
		use rand::RngExt as _;
		let upload_id = format!("{:032x}", rand::rng().random::<u128>());
		let resource = cas::write_resource(
			self.inner.instance.as_str(),
			&upload_id,
			&digest.hash.to_hex().to_string(),
			digest.size,
			cas::Compression::Identity,
		);
		let read_error = Arc::new(Mutex::new(None));
		let stream_error = read_error.clone();
		let stream = async_stream::stream! {
			let mut offset = 0_u64;
			while offset < digest.size {
				let len = (digest.size - offset).min(1024 * 1024);
				let data = match source.read_range(digest, offset, len).await { Ok(data) => data, Err(error) => { *stream_error.lock() = Some(error); return } };
				offset = offset.saturating_add(data.len() as u64);
				yield bytestream::WriteRequest { resource_name: resource.clone(), write_offset: offset as i64 - data.len() as i64, finish_write: offset >= digest.size, data };
			}
		};
		let request =
			with_metadata(Request::new(stream), &self.inner.profile, self.inner.credential.as_ref())?;
		let mut client = self.inner.clients.byte_stream.clone();
		let response = client.write(request).await.map_err(|error| {
			status::classify(
				error,
				Phase::Upload,
				&self.inner.id,
				Duration::from_secs(30),
				Some(digest),
			)
		})?;
		if let Some(error) = read_error.lock().take() {
			return Err(ExecutionError::Infrastructure { source: Arc::new(error) });
		}
		if response.into_inner().committed_size != digest.size as i64 {
			return Err(ExecutionError::Infrastructure {
				source: Arc::new(io::Error::new(
					io::ErrorKind::InvalidData,
					"REAPI CAS committed size mismatch",
				)),
			});
		}
		Ok(())
	}
}

/// An action built from a request, not yet uploaded.
///
/// Holds everything [`ReapiBackend::upload_action`] needs, so the digest is
/// known, and can be compared with an issued recovery key, before anything
/// leaves the process.
struct PreparedAction {
	/// Digest of the REAPI action the request runs as.
	digest: omp_exec::Digest,
	/// The input files the action's tree names.
	files:  Vec<InputFile>,
	/// Every generated blob the action needs: directories, command, action.
	blobs:  Vec<(omp_exec::Digest, Bytes)>,
}

/// Statistics produced by a single [`ReapiBackend::upload`] call.
struct UploadStats {
	cas_hits:   u32,
	cas_misses: u32,
	blobs:      u32,
	bytes:      u64,
}

fn blob_digest(bytes: &[u8]) -> omp_exec::Digest {
	omp_exec::Digest::new(omp_core::Hash32::sum(bytes), bytes.len() as u64)
}

fn timeout(duration: Duration) -> WireDuration {
	WireDuration {
		seconds: duration.as_secs().try_into().unwrap_or(i64::MAX),
		nanos:   duration.subsec_nanos() as i32,
	}
}

fn output_paths(outputs: &omp_exec::OutputSpec) -> Vec<String> {
	match outputs {
		omp_exec::OutputSpec::Artifacts { paths } => paths.iter().map(ToString::to_string).collect(),
		omp_exec::OutputSpec::All => vec![".".to_owned()],
		omp_exec::OutputSpec::Metadata | omp_exec::OutputSpec::Logs => Vec::new(),
	}
}

/// Returns the millisecond delta between two optional prost Timestamps, or
/// `None` if either is absent or the delta is negative.
fn timestamp_delta_ms(
	start: Option<&prost_types::Timestamp>,
	end: Option<&prost_types::Timestamp>,
) -> Option<i64> {
	let (s, e) = (start?, end?);
	let delta_s = e.seconds - s.seconds;
	let delta_ns = i64::from(e.nanos) - i64::from(s.nanos);
	let ms = delta_s * 1_000 + delta_ns / 1_000_000;
	if ms >= 0 { Some(ms) } else { None }
}

/// Emits a tracing event capturing the per-phase breakdown from
/// [`wire::ExecutedActionMetadata`] when present.  The event rides in the
/// currently-active span (the `omp.exec.execute` span from `remote.rs`).
fn emit_action_metadata(meta: &wire::ExecutedActionMetadata) {
	tracing::info!(
		{ exec_attrs::WORKER } = %meta.worker,
		{ exec_attrs::WORKER_QUEUE_MS } = timestamp_delta_ms(
			meta.queued_timestamp.as_ref(),
			meta.worker_start_timestamp.as_ref(),
		),
		{ exec_attrs::WORKER_WALL_MS } = timestamp_delta_ms(
			meta.worker_start_timestamp.as_ref(),
			meta.worker_completed_timestamp.as_ref(),
		),
		{ exec_attrs::WORKER_INPUT_FETCH_MS } = timestamp_delta_ms(
			meta.input_fetch_start_timestamp.as_ref(),
			meta.input_fetch_completed_timestamp.as_ref(),
		),
		{ exec_attrs::WORKER_EXEC_MS } = timestamp_delta_ms(
			meta.execution_start_timestamp.as_ref(),
			meta.execution_completed_timestamp.as_ref(),
		),
		{ exec_attrs::WORKER_OUTPUT_UPLOAD_MS } = timestamp_delta_ms(
			meta.output_upload_start_timestamp.as_ref(),
			meta.output_upload_completed_timestamp.as_ref(),
		),
		"worker metadata",
	);
}

/// Floor for the initial `WaitExecution` RPC on reattach.
///
/// A caller may reattach with a zero or already-expired deadline, for example
/// after the process was down past the action timeout. The server may still
/// hold a finished operation, so one bounded attempt to reach it beats
/// declaring the effects unknown without asking.
const REATTACH_RPC_FLOOR: Duration = Duration::from_secs(1);

/// Extra time to keep watching past the action timeout.
///
/// The server applies the action timeout to execution only. Queueing before
/// it and teardown and output upload after it delay the terminal
/// `DEADLINE_EXCEEDED` operation. Watching for the timeout plus this grace
/// lets that operation settle as a typed `TimedOut` instead of
/// `EffectsUnknown`. The first read after reattach is bounded by the deadline
/// plus this grace, so it also serves as the first-read floor.
const WATCH_GRACE: Duration = Duration::from_secs(30);

const _: () = assert!(WATCH_GRACE.as_nanos() >= REATTACH_RPC_FLOOR.as_nanos());

enum RunState {
	Waiting,
	Accepted { handle: ReattachHandle },
	Settled,
}

/// A live REAPI execution stream.
pub struct ReapiRun<S> {
	backend:          ReapiBackend<S>,
	stream:           tonic::Streaming<longrunning::Operation>,
	id:               omp_exec::ExecutionId,
	outputs:          OutputSpec,
	operation:        Arc<Mutex<Option<Str>>>,
	reconnected:      bool,
	state:            RunState,
	pending_terminal: Option<longrunning::Operation>,
	timeout:          Duration,
	watch_grace:      Duration,
	started:          tokio::time::Instant,
}

impl<S> ReapiRun<S>
where
	S: InputSource,
{
	fn new(
		backend: ReapiBackend<S>,
		stream: tonic::Streaming<longrunning::Operation>,
		id: omp_exec::ExecutionId,
		outputs: OutputSpec,
		timeout: Duration,
		started: tokio::time::Instant,
	) -> Self {
		Self {
			backend,
			stream,
			id,
			outputs,
			operation: Arc::new(Mutex::new(None)),
			reconnected: false,
			state: RunState::Waiting,
			pending_terminal: None,
			timeout,
			watch_grace: WATCH_GRACE,
			started,
		}
	}

	fn observation_error(&self, error: impl FnOnce() -> ExecutionError) -> ExecutionError {
		match &self.state {
			RunState::Accepted { handle, .. } => {
				ExecutionError::EffectsUnknown { handle: handle.clone() }
			},
			RunState::Waiting | RunState::Settled => error(),
		}
	}

	async fn next(&mut self) -> Option<ExecutionEvent> {
		loop {
			let operation = match self.stream.message().await {
				Ok(Some(operation)) => operation,
				Ok(None) if !self.reconnected && self.operation.lock().is_some() => {
					if let Err(error) = self.wait_again().await {
						return Some(ExecutionEvent::Settled(Err(self.observation_error(|| error))));
					}
					continue;
				},
				Ok(None) => {
					let error = self.observation_error(|| {
						transport(Status::unavailable("REAPI execution stream ended"))
					});
					return Some(ExecutionEvent::Settled(Err(error)));
				},
				Err(error)
					if !self.reconnected
						&& self.operation.lock().is_some()
						&& error.code() == Code::Unavailable =>
				{
					if let Err(error) = self.wait_again().await {
						return Some(ExecutionEvent::Settled(Err(self.observation_error(|| error))));
					}
					continue;
				},
				Err(error) => {
					let error = self.observation_error(|| {
						status::classify(
							error,
							Phase::Execute,
							&self.backend.inner.id,
							self.timeout,
							None,
						)
					});
					return Some(ExecutionEvent::Settled(Err(error)));
				},
			};
			if operation.name.is_empty() {
				let error = self.observation_error(|| config_error(DecodeError::MissingResult));
				return Some(ExecutionEvent::Settled(Err(error)));
			}
			if matches!(&self.state, RunState::Waiting) {
				let handle = ReattachHandle::new(
					self.backend.inner.id.clone(),
					Str::new(&operation.name),
					self.id.clone(),
				);
				*self.operation.lock() = Some(handle.operation.clone());
				self.pending_terminal = if operation.done {
					Some(operation)
				} else {
					None
				};
				self.state = RunState::Accepted { handle: handle.clone() };
				return Some(ExecutionEvent::Accepted { handle });
			}
			if let RunState::Accepted { handle, .. } = &self.state {
				if operation.name != handle.operation.as_str() {
					let error = self.observation_error(|| config_error(DecodeError::MissingResult));
					return Some(ExecutionEvent::Settled(Err(error)));
				}
			}
			if !operation.done {
				return Some(stage_event(&operation));
			}
			return Some(self.settle(operation).await);
		}
	}

	async fn wait_again(&mut self) -> Result<(), ExecutionError> {
		self.reconnected = true;
		let Some(name) = self.operation.lock().clone() else {
			return Err(transport(Status::unavailable("REAPI operation name was lost")));
		};
		let request = with_metadata(
			Request::new(wire::WaitExecutionRequest { name: name.to_string() }),
			&self.backend.inner.profile,
			self.backend.inner.credential.as_ref(),
		)?;
		let mut client = self.backend.inner.clients.execution.clone();
		self.stream = client
			.wait_execution(request)
			.await
			.map_err(|error| {
				status::classify(
					error,
					Phase::Execute,
					&self.backend.inner.id,
					Duration::from_secs(30),
					None,
				)
			})?
			.into_inner();
		Ok(())
	}

	async fn settle(&self, operation: longrunning::Operation) -> ExecutionEvent {
		let Some(result_wire) = operation.result else {
			return ExecutionEvent::Settled(Err(
				self.observation_error(|| config_error(DecodeError::MissingResult)),
			));
		};
		let response = match result_wire {
			longrunning::operation::Result::Error(error) => {
				return ExecutionEvent::Settled(Err(status::classify(
					wire_status(error, self.backend.inner.credential.as_ref()),
					Phase::Execute,
					&self.backend.inner.id,
					self.timeout,
					None,
				)));
			},
			longrunning::operation::Result::Response(response) => response,
		};
		let result = match wire::ExecuteResponse::decode(response.value.as_ref()) {
			Ok(result) => result,
			Err(error) => {
				return ExecutionEvent::Settled(Err(
					self.observation_error(|| config_error(DecodeError::Proto(error))),
				));
			},
		};
		if let Some(status) = result.status.filter(|status| status.code != 0) {
			return ExecutionEvent::Settled(Err(status::classify(
				wire_status(status, self.backend.inner.credential.as_ref()),
				Phase::Execute,
				&self.backend.inner.id,
				self.timeout,
				None,
			)));
		}
		let Some(action) = result.result else {
			return ExecutionEvent::Settled(Err(
				self.observation_error(|| config_error(DecodeError::MissingResult)),
			));
		};
		if let Some(meta) = action.execution_metadata.as_ref() {
			emit_action_metadata(meta);
		}
		let logs = if matches!(&self.outputs, OutputSpec::Logs | OutputSpec::All) {
			match (action.stdout_digest.as_ref(), action.stderr_digest.as_ref()) {
				(Some(stdout), Some(stderr)) => {
					match (digest::from_wire(stdout), digest::from_wire(stderr)) {
						(Ok(stdout), Ok(stderr)) => Some(Logs { stdout, stderr }),
						(Err(error), _) | (_, Err(error)) => {
							return ExecutionEvent::Settled(Err(
								self.observation_error(|| config_error(error)),
							));
						},
					}
				},
				_ => None,
			}
		} else {
			None
		};
		let (artifacts, output_digests) = {
			let mut arts: Vec<Artifact> = Vec::new();
			let mut digests: std::collections::BTreeMap<omp_core::Str, omp_exec::Digest> =
				std::collections::BTreeMap::new();
			for file in action.output_files {
				let include = match &self.outputs {
					OutputSpec::Artifacts { paths } => {
						paths.iter().any(|path| path.as_str() == file.path)
					},
					OutputSpec::All => true,
					OutputSpec::Metadata | OutputSpec::Logs => false,
				};
				if include {
					if let Some(d) = file.digest.as_ref().and_then(|d| digest::from_wire(d).ok()) {
						let path = omp_core::Str::new(&file.path);
						digests.insert(path.clone(), d);
						arts.push(Artifact {
							path,
							blob: d,
							executable: file.is_executable,
							fetched: false,
						});
					}
				}
			}
			(Arc::from(arts), digests)
		};
		ExecutionEvent::Settled(Ok(ExecutionResult {
			id: self.id.clone(),
			backend: self.backend.inner.id.clone(),
			outcome: Outcome::Exited { code: action.exit_code },
			logs,
			artifacts,
			output_digests,
			timing: Timing::default(),
			transfer: TransferCounts::default(),
			cache_hit: result.cached_result,
			fallback: None,
		}))
	}
}

impl<S> ExecutionRun for ReapiRun<S>
where
	S: InputSource,
{
	fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_ {
		async move {
			if matches!(&self.state, RunState::Settled) {
				return None;
			}
			let event = if let Some(operation) = self.pending_terminal.take() {
				Some(self.settle(operation).await)
			} else {
				let remaining =
					(self.timeout + self.watch_grace).saturating_sub(self.started.elapsed());
				match tokio::time::timeout(remaining, self.next()).await {
					Ok(event) => event,
					Err(_) => {
						let error = ExecutionError::TimedOut { limit: self.timeout };
						Some(ExecutionEvent::Settled(Err(self.observation_error(|| error))))
					},
				}
			};
			if matches!(&event, Some(ExecutionEvent::Settled(_))) {
				self.state = RunState::Settled;
			}
			event
		}
	}

	fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_ {
		let backend = self.backend.clone();
		let operation = self.operation.clone();
		async move {
			let Some(name) = operation.lock().clone() else {
				return CancelOutcome::Unsupported;
			};
			let request = match with_metadata(
				Request::new(longrunning::CancelOperationRequest { name: name.to_string() }),
				&backend.inner.profile,
				backend.inner.credential.as_ref(),
			) {
				Ok(request) => request,
				Err(_) => return CancelOutcome::Failed,
			};
			let mut client = backend.inner.clients.operations.clone();
			match client.cancel_operation(request).await {
				Ok(_) => CancelOutcome::Requested,
				Err(error) if error.code() == Code::Unimplemented => CancelOutcome::Unsupported,
				Err(_) => CancelOutcome::Failed,
			}
		}
	}

	fn detach(self) -> ReattachHandle {
		ReattachHandle::new(
			self.backend.inner.id.clone(),
			self.operation.lock().clone().unwrap_or_default(),
			self.id.clone(),
		)
	}
}

fn stage_event(operation: &longrunning::Operation) -> ExecutionEvent {
	let stage = operation
		.metadata
		.as_ref()
		.and_then(|metadata| wire::ExecuteOperationMetadata::decode(metadata.value.as_ref()).ok())
		.map(|metadata| metadata.stage);
	match stage {
		Some(value) if value == wire::execution_stage::Value::Executing as i32 => {
			ExecutionEvent::Executing
		},
		_ => ExecutionEvent::Queued,
	}
}

fn wire_status(
	status: crate::proto::google::rpc::Status,
	credential: Option<&Credential>,
) -> Status {
	let mut message = status.message;
	if let Some(credential) = credential {
		if !credential.expose().is_empty() {
			message = message.replace(credential.expose(), "[REDACTED]");
		}
	}
	Status::new(Code::from_i32(status.code), message)
}

#[cfg(test)]
mod tests {
	use std::{
		collections::{BTreeMap, HashMap, VecDeque},
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
	};

	use bytes::Bytes;
	use futures::StreamExt;
	use omp_adw::{ApprovalScope, NetworkScope, Posture, WriteScope};
	use omp_core::{Hash32, SecretString, Str};
	use omp_exec::{
		CacheSupport, ExclusionCounts, ExecutionId, InputSet, NeedSet, OutputSpec,
		PlatformRequirement, RecoverError, Recovered, RecoveryKey, ResourceRequirements,
	};
	use tokio::sync::Mutex as AsyncMutex;
	use tokio_stream::wrappers::TcpListenerStream;
	use tonic::{Response, transport::Server};

	use super::*;
	use crate::{
		cas::BlobSource,
		lookup::{ExecutionCandidate, LookupError, LookupFuture, LookupQuery},
		proto::build::bazel::remote::execution::v2 as wire,
	};

	#[derive(Clone)]
	struct Source {
		files:      Arc<Vec<InputFile>>,
		blobs:      Arc<HashMap<omp_exec::Digest, Bytes>>,
		/// Served instead of `files` from the second `files` call on, to model
		/// a working tree that changed between two captures.
		drift:      Option<Arc<Vec<InputFile>>>,
		file_calls: Arc<AtomicUsize>,
	}

	impl BlobSource for Source {
		async fn read(&self, digest: omp_exec::Digest) -> std::io::Result<Bytes> {
			self
				.blobs
				.get(&digest)
				.cloned()
				.ok_or_else(|| std::io::Error::other("missing test blob"))
		}

		async fn read_range(
			&self,
			digest: omp_exec::Digest,
			offset: u64,
			len: u64,
		) -> std::io::Result<Bytes> {
			let bytes = self.read(digest).await?;
			let start = usize::try_from(offset)
				.unwrap_or(usize::MAX)
				.min(bytes.len());
			let end = start
				.saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
				.min(bytes.len());
			Ok(bytes.slice(start..end))
		}
	}

	impl InputSource for Source {
		async fn files(&self, _manifest: omp_exec::Digest) -> std::io::Result<Vec<InputFile>> {
			let call = self.file_calls.fetch_add(1, Ordering::SeqCst);
			match &self.drift {
				Some(drift) if call > 0 => Ok(drift.as_ref().clone()),
				_ => Ok(self.files.as_ref().clone()),
			}
		}
	}

	#[derive(Clone, Default)]
	struct Fake {
		uploaded:           Arc<AsyncMutex<Vec<omp_exec::Digest>>>,
		cancelled:          Arc<AsyncMutex<bool>>,
		reconnect:          bool,
		nonzero:            bool,
		fault:              Option<Code>,
		hold_execute:       bool,
		execute_tail:       Option<Tail>,
		wait_behavior:      WaitBehavior,
		wait_calls:         Arc<AtomicUsize>,
		/// `Execute` calls received, including ones that were then faulted.
		execute_calls:      Arc<AtomicUsize>,
		/// `FindMissingBlobs` calls received: the first step of every upload.
		find_missing_calls: Arc<AtomicUsize>,
		/// Action digest of every `Execute` request.
		executed:           Arc<AsyncMutex<Vec<wire::Digest>>>,
		/// Operation name of every `WaitExecution` request.
		waited:             Arc<AsyncMutex<Vec<String>>>,
		/// `Execute` accepts the action, then ends its stream with no operation.
		execute_empty:      bool,
	}

	#[derive(Clone, Copy, Default)]
	enum WaitBehavior {
		#[default]
		Complete,
		Empty,
		Pending,
		RpcPending,
		Malformed,
		BackendFailure,
		StreamError(Code),
		/// The `WaitExecution` call itself fails; no stream opens.
		OpenError(Code),
	}

	/// What the fake `Execute` stream yields after its first operation.
	#[derive(Clone, Copy)]
	enum Tail {
		Renamed,
		Error(Code),
		DeadlineAfter(Duration),
	}

	/// The wire stream the fake `Execution` service yields.
	type ExecStream = tonic::codegen::BoxStream<longrunning::Operation>;

	#[tonic::async_trait]
	impl wire::execution_server::Execution for Fake {
		async fn execute(
			&self,
			request: Request<wire::ExecuteRequest>,
		) -> Result<Response<ExecStream>, Status> {
			self.execute_calls.fetch_add(1, Ordering::SeqCst);
			if let Some(digest) = request.into_inner().action_digest {
				self.executed.lock().await.push(digest);
			}
			if let Some(code) = self.fault {
				return Err(Status::new(code, "injected REAPI fault"));
			}
			if self.execute_empty {
				return Ok(Response::new(Box::pin(futures::stream::empty())));
			}
			let first =
				futures::stream::iter([Ok(operation(self.reconnect.then_some(false), self.nonzero))]);
			let stream: ExecStream = match self.execute_tail {
				None => Box::pin(first),
				Some(Tail::Renamed) => {
					let mut renamed = operation(Some(true), self.nonzero);
					renamed.name = "operations/other".to_owned();
					Box::pin(first.chain(futures::stream::iter([Ok(renamed)])))
				},
				Some(Tail::Error(code)) => Box::pin(
					first
						.chain(futures::stream::iter([Err(Status::new(code, "injected stream fault"))])),
				),
				Some(Tail::DeadlineAfter(delay)) => {
					let mut expired = operation(Some(true), false);
					expired.result =
						Some(longrunning::operation::Result::Error(crate::proto::google::rpc::Status {
							code:    Code::DeadlineExceeded as i32,
							message: "action timed out".to_owned(),
							details: Vec::new(),
						}));
					Box::pin(first.chain(futures::stream::once(async move {
						tokio::time::sleep(delay).await;
						Ok(expired)
					})))
				},
			};
			if self.hold_execute {
				Ok(Response::new(Box::pin(stream.chain(futures::stream::pending()))))
			} else {
				Ok(Response::new(stream))
			}
		}

		async fn wait_execution(
			&self,
			request: Request<wire::WaitExecutionRequest>,
		) -> Result<Response<ExecStream>, Status> {
			self.wait_calls.fetch_add(1, Ordering::SeqCst);
			self.waited.lock().await.push(request.into_inner().name);
			match self.wait_behavior {
				WaitBehavior::OpenError(code) => Err(Status::new(code, "injected open fault")),
				WaitBehavior::Empty => Ok(Response::new(Box::pin(futures::stream::empty()))),
				WaitBehavior::Pending => Ok(Response::new(Box::pin(futures::stream::pending()))),
				WaitBehavior::RpcPending => std::future::pending().await,
				WaitBehavior::StreamError(code) => Ok(Response::new(Box::pin(futures::stream::iter(
					[Err(Status::new(code, "injected stream fault"))],
				)))),
				behavior => {
					let mut operation = operation(Some(true), self.nonzero);
					match behavior {
						WaitBehavior::Malformed => {
							operation.result =
								Some(longrunning::operation::Result::Response(prost_types::Any {
									type_url: String::new(),
									value:    vec![0xff],
								}));
						},
						WaitBehavior::BackendFailure => {
							operation.result = Some(longrunning::operation::Result::Error(
								crate::proto::google::rpc::Status {
									code:    Code::ResourceExhausted as i32,
									message: "no capacity".to_owned(),
									details: Vec::new(),
								},
							));
						},
						_ => {},
					}
					Ok(Response::new(Box::pin(futures::stream::iter([Ok(operation)]))))
				},
			}
		}
	}

	#[tonic::async_trait]
	impl wire::capabilities_server::Capabilities for Fake {
		async fn get_capabilities(
			&self,
			_request: Request<wire::GetCapabilitiesRequest>,
		) -> Result<Response<wire::ServerCapabilities>, Status> {
			Ok(Response::new(server_capabilities()))
		}
	}

	#[tonic::async_trait]
	impl wire::content_addressable_storage_server::ContentAddressableStorage for Fake {
		async fn find_missing_blobs(
			&self,
			request: Request<wire::FindMissingBlobsRequest>,
		) -> Result<Response<wire::FindMissingBlobsResponse>, Status> {
			self.find_missing_calls.fetch_add(1, Ordering::SeqCst);
			let missing = request.into_inner().blob_digests;
			Ok(Response::new(wire::FindMissingBlobsResponse { missing_blob_digests: missing }))
		}

		async fn batch_update_blobs(
			&self,
			request: Request<wire::BatchUpdateBlobsRequest>,
		) -> Result<Response<wire::BatchUpdateBlobsResponse>, Status> {
			let mut uploaded = self.uploaded.lock().await;
			let responses = request
				.into_inner()
				.requests
				.into_iter()
				.map(|request| {
					if let Some(digest) = request
						.digest
						.as_ref()
						.and_then(|digest| digest::from_wire(digest).ok())
					{
						uploaded.push(digest);
					}
					wire::batch_update_blobs_response::Response { digest: request.digest, status: None }
				})
				.collect();
			Ok(Response::new(wire::BatchUpdateBlobsResponse { responses }))
		}
	}

	#[tonic::async_trait]
	impl bytestream::byte_stream_server::ByteStream for Fake {
		async fn write(
			&self,
			mut request: Request<tonic::Streaming<bytestream::WriteRequest>>,
		) -> Result<Response<bytestream::WriteResponse>, Status> {
			while request.get_mut().message().await?.is_some() {}
			Ok(Response::new(bytestream::WriteResponse { committed_size: 0 }))
		}
	}

	#[tonic::async_trait]
	impl longrunning::operations_server::Operations for Fake {
		async fn cancel_operation(
			&self,
			_request: Request<longrunning::CancelOperationRequest>,
		) -> Result<Response<()>, Status> {
			*self.cancelled.lock().await = true;
			Ok(Response::new(()))
		}
	}

	fn operation(done: Option<bool>, nonzero: bool) -> longrunning::Operation {
		let done = done.unwrap_or(true);
		let response = wire::ExecuteResponse {
			result: Some(wire::ActionResult {
				exit_code: if nonzero { 7 } else { 0 },
				stdout_digest: Some(digest::to_wire(blob_digest(b"out"))),
				stderr_digest: Some(digest::to_wire(blob_digest(b"err"))),
				output_files: vec![
					wire::OutputFile {
						path: "out/result.txt".to_owned(),
						digest: Some(digest::to_wire(blob_digest(b"artifact"))),
						..Default::default()
					},
					wire::OutputFile {
						path: "out/unrequested.txt".to_owned(),
						digest: Some(digest::to_wire(blob_digest(b"other"))),
						..Default::default()
					},
				],
				..Default::default()
			}),
			..Default::default()
		};
		longrunning::Operation {
			name: "operations/test".to_owned(),
			done,
			result: done.then(|| {
				longrunning::operation::Result::Response(prost_types::Any {
					type_url: "type.googleapis.com/build.bazel.remote.execution.v2.ExecuteResponse"
						.to_owned(),
					value:    response.encode_to_vec(),
				})
			}),
			..Default::default()
		}
	}

	fn blob_digest(bytes: &[u8]) -> omp_exec::Digest {
		omp_exec::Digest::new(Hash32::sum(bytes), bytes.len() as u64)
	}

	fn server_capabilities() -> wire::ServerCapabilities {
		wire::ServerCapabilities {
			cache_capabilities: Some(wire::CacheCapabilities {
				digest_functions: vec![1],
				action_cache_update_capabilities: Some(wire::ActionCacheUpdateCapabilities {
					update_enabled: false,
				}),
				..Default::default()
			}),
			execution_capabilities: Some(wire::ExecutionCapabilities {
				digest_function: 1,
				exec_enabled: true,
				..Default::default()
			}),
			..Default::default()
		}
	}

	async fn backend(fake: Fake, source: Source) -> ReapiBackend<Source> {
		backend_with(fake, source, CachePolicy::Off, "").await
	}

	async fn backend_with(
		fake: Fake,
		source: Source,
		cache: CachePolicy,
		instance: &'static str,
	) -> ReapiBackend<Source> {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		tokio::spawn(
			Server::builder()
				.add_service(wire::execution_server::ExecutionServer::new(fake.clone()))
				.add_service(wire::capabilities_server::CapabilitiesServer::new(fake.clone()))
				.add_service(
					wire::content_addressable_storage_server::ContentAddressableStorageServer::new(
						fake.clone(),
					),
				)
				.add_service(bytestream::byte_stream_server::ByteStreamServer::new(fake.clone()))
				.add_service(longrunning::operations_server::OperationsServer::new(fake))
				.serve_with_incoming(TcpListenerStream::new(listener)),
		);
		let channel = tonic::transport::Endpoint::from_shared(format!("http://{address}"))
			.unwrap()
			.connect()
			.await
			.unwrap();
		let config = Config {
			id: BackendId::new_static("reapi"),
			instance: Str::new_static(instance),
			profile: Profile::reapi(),
			credential: None,
			platform: Platform::LINUX_X86_64,
			enforced: Posture {
				write:    WriteScope::ReadOnly,
				network:  NetworkScope::Unrestricted,
				approval: ApprovalScope::Yolo,
			},
			cache,
			platform_properties: BTreeMap::new(),
			toolchains: BTreeMap::new(),
		};
		ReapiBackend::from_channel(
			channel,
			config,
			capabilities::interpret(&server_capabilities()).unwrap(),
			source,
		)
	}

	fn request(file: InputFile, id: &'static str) -> ExecutionRequest {
		ExecutionRequest {
			id:          ExecutionId::new_static(id),
			intent:      omp_exec::Intent::Test,
			argv:        Arc::new([Str::new_static("true")]),
			cwd:         Str::empty(),
			env:         Arc::new([]),
			inputs:      Some(InputSet {
				manifest: blob_digest(b"manifest"),
				files:    1,
				bytes:    file.digest.size,
				excluded: ExclusionCounts { rules: Arc::new([]), symlinks: 0 },
			}),
			outputs:     OutputSpec::Logs,
			toolchain:   omp_exec::ToolchainId::new_static("test"),
			caches:      Arc::new([]),
			platform:    PlatformRequirement {
				os:            Platform::LINUX_X86_64.os,
				arch:          Platform::LINUX_X86_64.arch,
				needs_network: false,
				needs:         NeedSet::new(),
			},
			requirement: Default::default(),
			resources:   ResourceRequirements::default(),
			eligibility: omp_exec::Eligibility::RemotePreferred,
			timeout:     Duration::from_secs(30),
		}
	}

	fn source() -> (Source, InputFile) {
		let digest = blob_digest(b"file");
		let file = InputFile { path: "file.txt".to_owned(), digest, executable: false };
		(
			Source {
				files:      Arc::new(vec![file.clone()]),
				blobs:      Arc::new(HashMap::from([
					(digest, Bytes::from_static(b"file")),
					(blob_digest(b"other-file"), Bytes::from_static(b"other-file")),
				])),
				drift:      None,
				file_calls: Arc::default(),
			},
			file,
		)
	}

	async fn settle(mut run: ReapiRun<Source>) -> ExecutionResult {
		while let Some(event) = run.next_event().await {
			if let ExecutionEvent::Settled(result) = event {
				return result.unwrap();
			}
		}
		panic!("run ended without settlement")
	}

	fn test_handle(id: &'static str) -> ReattachHandle {
		ReattachHandle::new(
			BackendId::new_static("reapi"),
			Str::new_static("operations/test"),
			ExecutionId::new_static(id),
		)
	}

	fn accepted(event: Option<ExecutionEvent>) -> ReattachHandle {
		match event {
			Some(ExecutionEvent::Accepted { handle }) => handle,
			other => panic!("expected acceptance, got {other:?}"),
		}
	}

	fn assert_effects_unknown(event: Option<ExecutionEvent>, expected: &ReattachHandle) {
		assert!(matches!(event, Some(ExecutionEvent::Settled(Err(
			ExecutionError::EffectsUnknown { handle }
		))) if &handle == expected));
	}

	#[tokio::test]
	async fn first_done_operation_settles_without_wait_execution() {
		let (source, file) = source();
		let fake = Fake { hold_execute: true, ..Default::default() };
		let wait_calls = fake.wait_calls.clone();
		let mut run = backend(fake, source)
			.await
			.start(request(file, "first-done"))
			.await
			.unwrap();
		assert_eq!(accepted(run.next_event().await), test_handle("first-done"));
		let event = tokio::time::timeout(Duration::from_secs(2), run.next_event())
			.await
			.expect("terminal operation was not delivered");
		let Some(ExecutionEvent::Settled(Ok(result))) = event else {
			panic!("expected terminal success")
		};
		assert_eq!(result.outcome, Outcome::Exited { code: 0 });
		assert!(run.next_event().await.is_none());
		assert_eq!(wait_calls.load(Ordering::SeqCst), 0);
	}

	#[tokio::test]
	async fn lost_stream_after_acceptance_preserves_handle() {
		let (source, file) = source();
		let fake = Fake { reconnect: true, wait_behavior: WaitBehavior::Empty, ..Default::default() };
		let wait_calls = fake.wait_calls.clone();
		let mut run = backend(fake, source)
			.await
			.start(request(file, "lost"))
			.await
			.unwrap();
		let handle = accepted(run.next_event().await);
		assert_eq!(handle, test_handle("lost"));
		assert_effects_unknown(run.next_event().await, &handle);
		assert_eq!(wait_calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn accepted_read_uses_remaining_deadline() {
		let (source, file) = source();
		let fake = Fake { reconnect: true, hold_execute: true, ..Default::default() };
		let mut request = request(file, "deadline");
		request.timeout = Duration::from_millis(900);
		let mut run = backend(fake, source).await.start(request).await.unwrap();
		run.watch_grace = Duration::from_millis(100);
		let handle = accepted(run.next_event().await);
		tokio::time::sleep(Duration::from_millis(600)).await;
		let event = tokio::time::timeout(Duration::from_millis(650), run.next_event())
			.await
			.expect("deadline restarted after acceptance");
		assert_effects_unknown(event, &handle);
	}

	#[tokio::test]
	async fn server_timeout_inside_grace_is_typed_timeout() {
		let (source, file) = source();
		let fake = Fake {
			reconnect: true,
			execute_tail: Some(Tail::DeadlineAfter(Duration::from_millis(300))),
			..Default::default()
		};
		let mut request = request(file, "grace");
		request.timeout = Duration::from_millis(100);
		let mut run = backend(fake, source).await.start(request).await.unwrap();
		accepted(run.next_event().await);
		let event = tokio::time::timeout(Duration::from_secs(5), run.next_event())
			.await
			.expect("server timeout was not delivered");
		assert!(
			matches!(
				event,
				Some(ExecutionEvent::Settled(Err(ExecutionError::TimedOut { limit })))
					if limit == Duration::from_millis(100)
			),
			"got {event:?}"
		);
	}

	#[tokio::test]
	async fn operation_name_gate_preserves_the_accepted_handle() {
		let cases = [
			(Tail::Renamed, WaitBehavior::Complete, 0),
			(Tail::Error(Code::Internal), WaitBehavior::Complete, 0),
			(Tail::Error(Code::Unavailable), WaitBehavior::StreamError(Code::Unavailable), 1),
		];
		for (tail, wait_behavior, waits) in cases {
			let (source, file) = source();
			let fake =
				Fake { reconnect: true, execute_tail: Some(tail), wait_behavior, ..Default::default() };
			let wait_calls = fake.wait_calls.clone();
			let mut run = backend(fake, source)
				.await
				.start(request(file, "gate"))
				.await
				.unwrap();
			let handle = accepted(run.next_event().await);
			assert_eq!(handle, test_handle("gate"));
			assert_effects_unknown(run.next_event().await, &handle);
			assert_eq!(wait_calls.load(Ordering::SeqCst), waits);
		}
	}

	#[tokio::test]
	async fn reattach_with_zero_deadline_settles_done_operation() {
		let (source, _) = source();
		let context = omp_exec::ReattachContext {
			outputs:            OutputSpec::Metadata,
			remaining_deadline: Duration::ZERO,
		};
		let mut run = backend(Fake::default(), source)
			.await
			.reattach(test_handle("expired"), context)
			.await
			.unwrap();
		let Some(ExecutionEvent::Settled(Ok(result))) = run.next_event().await else {
			panic!("a done operation must settle despite an expired deadline");
		};
		assert_eq!(result.outcome, Outcome::Exited { code: 0 });
	}

	#[tokio::test]
	async fn reattach_preserves_requested_artifact_paths() {
		let (source, _) = source();
		let fake = Fake::default();
		let wait_calls = fake.wait_calls.clone();
		let handle = test_handle("artifact");
		let context = omp_exec::ReattachContext {
			outputs:            OutputSpec::Artifacts {
				paths: Arc::from([Str::new_static("out/result.txt")]),
			},
			remaining_deadline: Duration::from_secs(2),
		};
		let mut run = backend(fake, source)
			.await
			.reattach(handle, context)
			.await
			.unwrap();
		let Some(ExecutionEvent::Settled(Ok(result))) = run.next_event().await else {
			panic!("reattachment must settle without another acceptance");
		};
		assert!(result.logs.is_none());
		assert_eq!(result.artifacts.len(), 1);
		assert_eq!(result.artifacts[0].path.as_str(), "out/result.txt");
		assert_eq!(result.artifacts[0].blob, blob_digest(b"artifact"));
		assert_eq!(
			result
				.output_digests
				.get(&Str::new_static("out/result.txt")),
			Some(&blob_digest(b"artifact"))
		);
		assert_eq!(wait_calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn reattach_deadline_bounds_stream_and_initial_wait_rpc() {
		for wait_behavior in [WaitBehavior::Pending, WaitBehavior::RpcPending] {
			let (source, _) = source();
			let handle = test_handle("reattach-deadline");
			let context = omp_exec::ReattachContext {
				outputs:            OutputSpec::Metadata,
				remaining_deadline: Duration::from_millis(200),
			};
			let backend = backend(Fake { wait_behavior, ..Default::default() }, source).await;
			let response =
				tokio::time::timeout(Duration::from_secs(2), backend.reattach(handle.clone(), context))
					.await
					.expect("reattach RPC ignored its deadline");
			match response {
				Err(ExecutionError::EffectsUnknown { handle: actual }) => assert_eq!(actual, handle),
				Ok(mut run) => {
					run.watch_grace = Duration::ZERO;
					assert_effects_unknown(run.next_event().await, &handle);
				},
				Err(error) => panic!("unexpected reattach error: {error:?}"),
			}
		}
	}

	#[tokio::test]
	async fn malformed_terminal_is_unknown_but_backend_failure_is_typed() {
		for wait_behavior in [WaitBehavior::Malformed, WaitBehavior::BackendFailure] {
			let (source, _) = source();
			let handle = test_handle("typed-result");
			let context = omp_exec::ReattachContext {
				outputs:            OutputSpec::Metadata,
				remaining_deadline: Duration::from_secs(2),
			};
			let mut run = backend(Fake { wait_behavior, ..Default::default() }, source)
				.await
				.reattach(handle.clone(), context)
				.await
				.unwrap();
			let event = run.next_event().await;
			match wait_behavior {
				WaitBehavior::Malformed => assert_effects_unknown(event, &handle),
				WaitBehavior::BackendFailure => assert!(matches!(
					event,
					Some(ExecutionEvent::Settled(Err(ExecutionError::Capacity { .. })))
				)),
				_ => unreachable!(),
			}
		}
	}

	#[tokio::test]
	async fn success_and_nonzero_exit_are_domain_outcomes() {
		let (source, file) = source();
		let run = backend(
			Fake {
				uploaded: Arc::new(AsyncMutex::new(Vec::new())),
				cancelled: Arc::new(AsyncMutex::new(false)),
				reconnect: false,
				nonzero: false,
				fault: None,
				..Default::default()
			},
			source.clone(),
		)
		.await
		.start(request(file.clone(), "ok"))
		.await
		.unwrap();
		assert_eq!(settle(run).await.outcome, Outcome::Exited { code: 0 });
		let run = backend(
			Fake {
				uploaded: Arc::new(AsyncMutex::new(Vec::new())),
				cancelled: Arc::new(AsyncMutex::new(false)),
				reconnect: false,
				nonzero: true,
				fault: None,
				..Default::default()
			},
			source,
		)
		.await
		.start(request(file, "bad"))
		.await
		.unwrap();
		assert_eq!(settle(run).await.outcome, Outcome::Exited { code: 7 });
	}

	#[tokio::test]
	async fn missing_blobs_are_uploaded_before_execute() {
		let (source, file) = source();
		let uploaded = Arc::new(AsyncMutex::new(Vec::new()));
		let run = backend(
			Fake {
				uploaded: uploaded.clone(),
				cancelled: Arc::new(AsyncMutex::new(false)),
				reconnect: false,
				nonzero: false,
				fault: None,
				..Default::default()
			},
			source,
		)
		.await
		.start(request(file, "upload"))
		.await
		.unwrap();
		let _ = settle(run).await;
		assert!(!uploaded.lock().await.is_empty());
	}

	#[tokio::test]
	async fn a_dropped_execute_stream_reattaches_with_wait_execution() {
		let (source, file) = source();
		let run = backend(
			Fake {
				uploaded: Arc::new(AsyncMutex::new(Vec::new())),
				cancelled: Arc::new(AsyncMutex::new(false)),
				reconnect: true,
				nonzero: false,
				fault: None,
				..Default::default()
			},
			source,
		)
		.await
		.start(request(file, "wait"))
		.await
		.unwrap();
		assert_eq!(settle(run).await.outcome, Outcome::Exited { code: 0 });
	}

	#[tokio::test]
	async fn cancellation_calls_cancel_operation() {
		let (source, file) = source();
		let cancelled = Arc::new(AsyncMutex::new(false));
		let mut run = backend(
			Fake {
				uploaded: Arc::new(AsyncMutex::new(Vec::new())),
				cancelled: cancelled.clone(),
				reconnect: true,
				nonzero: false,
				fault: None,
				..Default::default()
			},
			source,
		)
		.await
		.start(request(file, "cancel"))
		.await
		.unwrap();
		assert!(matches!(run.next_event().await, Some(ExecutionEvent::Accepted { .. })));
		assert_eq!(run.cancel().await, CancelOutcome::Requested);
		assert!(*cancelled.lock().await);
	}

	/// A lookup that answers from a queue and records every query it is asked.
	#[derive(Clone, Default)]
	struct FakeLookup {
		answers: Arc<Mutex<VecDeque<LookupAnswer>>>,
		queries: Arc<Mutex<Vec<LookupQuery>>>,
	}

	/// One queued answer of a [`FakeLookup`].
	type LookupAnswer = Result<Vec<ExecutionCandidate>, LookupError>;

	impl FakeLookup {
		fn answering(candidates: Vec<ExecutionCandidate>) -> Self {
			let lookup = Self::default();
			lookup.push(Ok(candidates));
			lookup
		}

		fn push(&self, answer: Result<Vec<ExecutionCandidate>, LookupError>) {
			self.answers.lock().push_back(answer);
		}

		fn queries(&self) -> Vec<LookupQuery> {
			self.queries.lock().clone()
		}

		fn calls(&self) -> usize {
			self.queries.lock().len()
		}
	}

	impl OperationLookup for FakeLookup {
		fn candidates<'a>(&'a self, query: &'a LookupQuery) -> LookupFuture<'a> {
			self.queries.lock().push(query.clone());
			let answer = self
				.answers
				.lock()
				.pop_front()
				.unwrap_or_else(|| Ok(Vec::new()));
			Box::pin(std::future::ready(answer))
		}
	}

	fn action() -> omp_exec::Digest {
		blob_digest(b"action")
	}

	fn key(id: &'static str, action: omp_exec::Digest) -> RecoveryKey {
		RecoveryKey::new(
			BackendId::new_static("reapi"),
			ExecutionId::new_static(id),
			action,
			Str::empty(),
			CachePolicy::Off,
		)
	}

	fn candidate(operation: &str, id: &str, action: omp_exec::Digest) -> ExecutionCandidate {
		ExecutionCandidate {
			operation:     operation.to_owned(),
			invocation_id: Some(id.to_owned()),
			action_hash:   Some(action.hash.to_hex().as_str().to_owned()),
		}
	}

	fn recover_context() -> omp_exec::ReattachContext {
		omp_exec::ReattachContext {
			outputs:            OutputSpec::Metadata,
			remaining_deadline: Duration::from_secs(30),
		}
	}

	fn changed_file() -> InputFile {
		InputFile {
			path:       "other.txt".to_owned(),
			digest:     blob_digest(b"other-file"),
			executable: false,
		}
	}

	/// A backend with `lookup` installed, over its own server that shares
	/// `fake`'s counters.
	async fn recovering(fake: &Fake, source: &Source, lookup: &FakeLookup) -> ReapiBackend<Source> {
		let backend = backend(fake.clone(), source.clone()).await;
		backend
			.with_lookup(Arc::new(lookup.clone()))
			.expect("a fresh backend has no lookup yet");
		backend
	}

	async fn expect_recovered(
		backend: &ReapiBackend<Source>,
		key: RecoveryKey,
	) -> Recovered<ReapiRun<Source>> {
		match backend.recover(key, recover_context()).await {
			Ok(recovered) => recovered,
			Err(error) => panic!("recovery failed: {error:?}"),
		}
	}

	async fn expect_refused(backend: &ReapiBackend<Source>, key: RecoveryKey) -> RecoverError {
		match backend.recover(key, recover_context()).await {
			Ok(recovered) => panic!("recovery must be refused, got {:?}", recovered.handle),
			Err(error) => error,
		}
	}

	/// No `Execute`, `FindMissingBlobs`, upload or `WaitExecution` reached the
	/// fake.
	async fn assert_quiet(fake: &Fake) {
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 0, "Execute");
		assert_eq!(fake.find_missing_calls.load(Ordering::SeqCst), 0, "FindMissingBlobs");
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 0, "WaitExecution");
		assert!(fake.uploaded.lock().await.is_empty(), "uploads");
	}

	fn inputs_changed(error: &ExecutionError) -> &InputsChanged {
		let ExecutionError::InputCapture { source } = error else {
			panic!("expected an input capture failure, got {error:?}");
		};
		source
			.downcast_ref::<InputsChanged>()
			.expect("the cause is the typed guard error")
	}

	#[tokio::test]
	async fn a_lookup_is_set_once_and_every_clone_sees_it() {
		let (source, _) = source();
		let fake = Fake::default();
		let lookup = FakeLookup::answering(vec![candidate("operations/test", "set-once", action())]);
		let original = backend(fake, source).await;
		original
			.with_lookup(Arc::new(lookup.clone()))
			.expect("the first lookup installs");
		let clone = original.clone();
		let second = FakeLookup::default();
		assert_eq!(clone.with_lookup(Arc::new(second.clone())), Err(LookupAlreadySet));
		let recovered = expect_recovered(&clone, key("set-once", action())).await;
		assert_eq!(recovered.handle, test_handle("set-once"));
		assert_eq!((lookup.calls(), second.calls()), (1, 0));
	}

	#[tokio::test]
	async fn recovery_key_binds_the_request_and_touches_no_service() {
		let (source, file) = source();
		let fake = Fake::default();
		let lookup = FakeLookup::default();
		let backend =
			backend_with(fake.clone(), source, CachePolicy::ReadWrite, "projects/p/instances/i").await;
		backend.with_lookup(Arc::new(lookup.clone())).unwrap();
		let request = request(file, "key-binds");
		let key = backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("a backend with a lookup issues a key");
		assert_eq!(key.backend, BackendId::new_static("reapi"));
		assert_eq!(key.id, request.id);
		assert_eq!(key.instance, Str::new_static("projects/p/instances/i"));
		assert_eq!(key.cache, CachePolicy::ReadWrite);
		assert_eq!(backend.recovery_key(&request).await.unwrap(), Some(key));
		assert_quiet(&fake).await;
		assert_eq!(lookup.calls(), 0);
	}

	#[tokio::test]
	async fn the_issued_key_names_the_digest_start_sends_to_execute() {
		let (source, file) = source();
		let fake = Fake::default();
		let backend = recovering(&fake, &source, &FakeLookup::default()).await;
		let request = request(file, "key-digest");
		let key = backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("a key");
		backend.start(request).await.unwrap();
		assert_eq!(*fake.executed.lock().await, vec![digest::to_wire(key.action)]);
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn a_backend_without_a_lookup_still_issues_a_key() {
		let (source, file) = source();
		let fake = Fake::default();
		let backend = backend(fake.clone(), source).await;
		let request = request(file, "no-lookup");
		let key = backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("the key is issued without a lookup");
		assert_eq!(key.id, request.id);
		// Installing the lookup afterwards changes nothing the key binds.
		backend
			.with_lookup(Arc::new(FakeLookup::default()))
			.unwrap();
		assert_eq!(backend.recovery_key(&request).await.unwrap(), Some(key));
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn start_refuses_inputs_that_changed_after_the_key() {
		let (mut source, file) = source();
		source.drift = Some(Arc::new(vec![file.clone(), changed_file()]));
		let fake = Fake::default();
		let backend = recovering(&fake, &source, &FakeLookup::default()).await;
		let request = request(file, "drift");
		let key = backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("a key");
		let Err(error) = backend.start(request).await else {
			panic!("changed inputs must be refused");
		};
		let mismatch = inputs_changed(&error);
		assert_eq!(mismatch.issued, key.action);
		assert_ne!(mismatch.rebuilt, key.action);
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn a_request_without_an_issued_key_starts_unguarded() {
		let (mut source, file) = source();
		source.drift = Some(Arc::new(vec![file.clone(), changed_file()]));
		let fake = Fake::default();
		let backend = recovering(&fake, &source, &FakeLookup::default()).await;
		backend
			.recovery_key(&request(file.clone(), "keyed"))
			.await
			.unwrap()
			.expect("a key");
		// `files` drifts from here on; another execution id has no key, so
		// nothing is compared and the request starts as it always did.
		backend.start(request(file, "unkeyed")).await.unwrap();
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn a_second_key_for_changed_inputs_is_refused() {
		let (mut source, file) = source();
		source.drift = Some(Arc::new(vec![file.clone(), changed_file()]));
		let fake = Fake::default();
		let backend = recovering(&fake, &source, &FakeLookup::default()).await;
		let request = request(file, "reissue");
		backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("the first key");
		let Err(error) = backend.recovery_key(&request).await else {
			panic!("a second key for different inputs must be refused");
		};
		inputs_changed(&error);
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn the_guard_is_released_once_execute_is_accepted() {
		let (source, file) = source();
		let fake = Fake::default();
		let backend = recovering(&fake, &source, &FakeLookup::default()).await;
		let request = request(file, "release");
		backend
			.recovery_key(&request)
			.await
			.unwrap()
			.expect("a key");
		assert_eq!(backend.inner.issued.lock().len(), 1);
		backend.start(request).await.unwrap();
		assert!(backend.inner.issued.lock().is_empty());
	}

	#[tokio::test]
	async fn recover_watches_the_operation_a_lookup_names() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::answering(vec![candidate("operations/test", "rec-c", action)]);
		let backend = recovering(&fake, &source, &lookup).await;
		let recovered = expect_recovered(&backend, key("rec-c", action)).await;
		assert_eq!(recovered.handle, test_handle("rec-c"));
		assert_eq!(*fake.waited.lock().await, vec!["operations/test".to_owned()]);
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 1);
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 0);
		assert_eq!(fake.find_missing_calls.load(Ordering::SeqCst), 0);
		assert!(fake.uploaded.lock().await.is_empty());
		assert_eq!(lookup.queries(), vec![LookupQuery {
			instance: Str::empty(),
			invocation_id: ExecutionId::new_static("rec-c"),
			action,
		}]);
		let result = settle(recovered.run).await;
		assert_eq!(result.outcome, Outcome::Exited { code: 0 });
	}

	#[tokio::test]
	async fn a_start_that_lost_its_stream_recovers_without_a_second_execute() {
		let (source, file) = source();
		let fake = Fake { execute_empty: true, ..Default::default() };
		let lookup = FakeLookup::default();
		let first = recovering(&fake, &source, &lookup).await;
		let request = request(file, "w4");
		let key = first.recovery_key(&request).await.unwrap().expect("a key");
		let mut run = first.start(request).await.unwrap();
		assert!(matches!(
			run.next_event().await,
			Some(ExecutionEvent::Settled(Err(ExecutionError::Transport { .. })))
		));
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 1);
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 0);
		drop(run);
		drop(first);

		lookup.push(Ok(vec![candidate("operations/test", "w4", key.action)]));
		let second = recovering(&fake, &source, &lookup).await;
		let recovered = expect_recovered(&second, key).await;
		assert_eq!(recovered.handle, test_handle("w4"));
		assert_eq!(*fake.waited.lock().await, vec!["operations/test".to_owned()]);
		let result = settle(recovered.run).await;
		assert_eq!(result.outcome, Outcome::Exited { code: 0 });
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 1, "recovery submitted again");
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn recover_is_unavailable_without_a_lookup() {
		let (source, _) = source();
		let fake = Fake::default();
		let backend = backend(fake.clone(), source).await;
		let error = expect_refused(&backend, key("no-lookup", action())).await;
		assert!(matches!(error, RecoverError::Unavailable), "{error:?}");
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn a_failing_lookup_is_a_retryable_error_with_no_watch_and_no_execute() {
		let (source, _) = source();
		let fake = Fake::default();
		let lookup = FakeLookup::default();
		lookup.push(Err(LookupError::new(io::Error::other("lookup unreachable"))));
		let backend = recovering(&fake, &source, &lookup).await;
		let error = expect_refused(&backend, key("lookup-down", action())).await;
		assert!(matches!(error, RecoverError::Lookup(_)), "{error:?}");
		assert_eq!(lookup.calls(), 1);
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn two_distinct_matching_operations_are_ambiguous() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::answering(vec![
			candidate("operations/a", "ambiguous", action),
			candidate("operations/b", "ambiguous", action),
		]);
		let backend = recovering(&fake, &source, &lookup).await;
		let error = expect_refused(&backend, key("ambiguous", action)).await;
		assert!(matches!(error, RecoverError::Ambiguous { candidates: 2 }), "{error:?}");
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn the_same_operation_listed_twice_is_one_operation() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::answering(vec![
			candidate("operations/a", "twice", action),
			candidate("operations/a", "twice", action),
		]);
		let backend = recovering(&fake, &source, &lookup).await;
		let recovered = expect_recovered(&backend, key("twice", action)).await;
		assert_eq!(recovered.handle.operation.as_str(), "operations/a");
		assert_eq!(*fake.waited.lock().await, vec!["operations/a".to_owned()]);
	}

	#[tokio::test]
	async fn candidates_for_other_work_are_ignored() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::answering(vec![
			candidate("operations/other-invocation", "someone-else", action),
			candidate("operations/other-action", "mine", blob_digest(b"another-action")),
			candidate("operations/mine", "mine", action),
		]);
		let backend = recovering(&fake, &source, &lookup).await;
		let recovered = expect_recovered(&backend, key("mine", action)).await;
		assert_eq!(recovered.handle.operation.as_str(), "operations/mine");
		assert_eq!(*fake.waited.lock().await, vec!["operations/mine".to_owned()]);
	}

	#[tokio::test]
	async fn a_candidate_missing_an_identity_field_never_matches() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let whole = candidate("operations/test", "partial", action);
		let cases = [
			ExecutionCandidate { invocation_id: None, ..whole.clone() },
			ExecutionCandidate { action_hash: None, ..whole.clone() },
			ExecutionCandidate { invocation_id: None, action_hash: None, ..whole.clone() },
			ExecutionCandidate {
				action_hash: Some(action.hash.to_hex().as_str().to_uppercase()),
				..whole.clone()
			},
		];
		let lookup = FakeLookup::default();
		let backend = recovering(&fake, &source, &lookup).await;
		for case in cases {
			lookup.push(Ok(vec![case.clone()]));
			let error = expect_refused(&backend, key("partial", action)).await;
			assert!(matches!(error, RecoverError::NotFound), "{case:?} -> {error:?}");
		}
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn hostile_operation_names_never_match() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::default();
		let backend = recovering(&fake, &source, &lookup).await;
		let too_long = "a".repeat(1025);
		for name in [
			"",
			too_long.as_str(),
			"operations/a\nb",
			"operations/a\tb",
			"operations/a\0b",
			"operations/a\u{7f}b",
			"operations/a\u{85}b",
		] {
			lookup.push(Ok(vec![candidate(name, "hostile", action)]));
			let error = expect_refused(&backend, key("hostile", action)).await;
			assert!(matches!(error, RecoverError::NotFound), "{name:?} -> {error:?}");
		}
		assert_quiet(&fake).await;

		// A refused name is not a second operation: it cannot make a valid
		// candidate ambiguous.
		lookup.push(Ok(vec![
			candidate("operations/test", "hostile", action),
			candidate("operations/bad\nname", "hostile", action),
		]));
		let recovered = expect_recovered(&backend, key("hostile", action)).await;
		assert_eq!(recovered.handle.operation.as_str(), "operations/test");

		// The longest permitted name is 1024 bytes.
		let longest = format!("operations/{}", "a".repeat(1024 - "operations/".len()));
		assert_eq!(longest.len(), 1024);
		lookup.push(Ok(vec![candidate(&longest, "hostile", action)]));
		let recovered = expect_recovered(&backend, key("hostile", action)).await;
		assert_eq!(recovered.handle.operation.as_str(), longest);
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 2);
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 0);
	}

	#[tokio::test]
	async fn a_key_for_another_backend_or_instance_is_refused_before_any_lookup() {
		let (source, _) = source();
		let fake = Fake::default();
		let action = action();
		let lookup = FakeLookup::answering(vec![candidate("operations/test", "foreign", action)]);
		let backend = recovering(&fake, &source, &lookup).await;

		let other_backend =
			RecoveryKey { backend: BackendId::new_static("other"), ..key("foreign", action) };
		match expect_refused(&backend, other_backend).await {
			RecoverError::KeyMismatch { expected, found } => {
				assert_eq!(expected, BackendId::new_static("reapi"));
				assert_eq!(found, BackendId::new_static("other"));
			},
			error => panic!("expected a key mismatch, got {error:?}"),
		}

		let other_instance =
			RecoveryKey { instance: Str::new_static("elsewhere"), ..key("foreign", action) };
		let error = expect_refused(&backend, other_instance).await;
		assert!(matches!(error, RecoverError::KeyMismatch { .. }), "{error:?}");

		assert_eq!(lookup.calls(), 0);
		assert_quiet(&fake).await;
	}

	#[tokio::test]
	async fn a_failed_watch_open_is_a_watch_error_not_effects_unknown() {
		let (source, _) = source();
		let fake =
			Fake { wait_behavior: WaitBehavior::OpenError(Code::Unavailable), ..Default::default() };
		let action = action();
		let lookup = FakeLookup::answering(vec![candidate("operations/test", "watch", action)]);
		let backend = recovering(&fake, &source, &lookup).await;
		let error = expect_refused(&backend, key("watch", action)).await;
		assert!(matches!(error, RecoverError::Watch(ExecutionError::Transport { .. })), "{error:?}");
		assert_eq!(fake.wait_calls.load(Ordering::SeqCst), 1);
		assert_eq!(fake.execute_calls.load(Ordering::SeqCst), 0);
		assert_eq!(fake.find_missing_calls.load(Ordering::SeqCst), 0);
	}

	#[test]
	fn credential_redaction_survives_server_error_conversion() {
		let credential = Credential::new(SecretString::from("secret-token"));
		let status = wire_status(
			crate::proto::google::rpc::Status {
				code:    16,
				message: "secret-token rejected".to_owned(),
				details: Vec::new(),
			},
			Some(&credential),
		);
		assert!(!status.message().contains("secret-token"));
		assert!(!format!("{credential:?}").contains("secret-token"));
	}

	#[tokio::test]
	async fn an_injected_grpc_fault_is_a_typed_error() {
		let (source, file) = source();
		let result = backend(
			Fake {
				uploaded: Arc::new(AsyncMutex::new(Vec::new())),
				cancelled: Arc::new(AsyncMutex::new(false)),
				reconnect: false,
				nonzero: false,
				fault: Some(Code::ResourceExhausted),
				..Default::default()
			},
			source,
		)
		.await
		.start(request(file, "fault"))
		.await;
		assert!(matches!(result, Err(ExecutionError::Capacity { .. })));
	}
}
