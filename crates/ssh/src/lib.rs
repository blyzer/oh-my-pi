//! Native Rust SSH/SFTP sessions and configured-host authority.

use std::{
	collections::BTreeMap,
	fs::{self, OpenOptions},
	future::Future,
	io,
	io::Write as _,
	net::SocketAddr,
	path::{Path, PathBuf},
	process::id,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use flume::Receiver;
use omp_core::{
	CowBytes, Str,
	project_file::{self, Containment, ProjectFileError, containment_root},
};
use omp_ext::workspace_trust::{
	WorkspaceTrust,
	inventory::{HOSTS_FILE, PROJECT_DIR},
};
use parking_lot::RwLock;
use russh::{
	client, keys,
	keys::{HashAlg, PrivateKeyWithHashAlg, agent::client::AgentClient, load_secret_key},
};
use russh_sftp::{
	client::{SftpSession, error},
	protocol::OpenFlags,
};
use serde::{Deserialize, Serialize};
use tokio::{
	io::{AsyncReadExt as _, AsyncWriteExt as _, copy_bidirectional},
	net::TcpListener,
	task::{JoinError, JoinHandle, JoinSet},
	time,
};
use tokio_util::sync::CancellationToken;
use toml::{de, ser};

const DEFAULT_READ_LIMIT: usize = 8 * 1024 * 1024;
const DEFAULT_WRITE_LIMIT: usize = 8 * 1024 * 1024;
const DEFAULT_LIST_LIMIT: usize = 1_000;
const DEFAULT_EXEC_LIMIT: usize = 1024 * 1024;
const MAX_TIMEOUT_SECS: u64 = 120;
const INTERACTIVE_MESSAGE_LIMIT: usize = 64 * 1024;
const INTERACTIVE_CHANNEL_CAPACITY: usize = 16;
const FORWARD_ERROR_CAPACITY: usize = 8;
const MAX_FORWARD_CONNECTIONS: usize = 16;

#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod test_support;

/// A configured native SSH host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
	/// DNS name or numeric address.
	pub address:      Str,
	/// SSH port.
	#[serde(default = "default_port")]
	pub port:         u16,
	/// Remote account name.
	pub user:         Str,
	/// SHA-256 host-key fingerprint, including the `SHA256:` prefix.
	pub host_key:     Str,
	/// Authentication policy.
	pub auth:         AuthPolicy,
	/// Per-operation timeout in seconds.
	#[serde(default = "default_timeout")]
	pub timeout_secs: u64,
}

impl HostConfig {
	/// A host on the default port with the default operation timeout.
	#[must_use]
	pub const fn new(address: Str, user: Str, host_key: Str, auth: AuthPolicy) -> Self {
		Self { address, port: default_port(), user, host_key, auth, timeout_secs: default_timeout() }
	}
}

const fn default_port() -> u16 {
	22
}
const fn default_timeout() -> u64 {
	30
}

/// Explicit SSH authentication policy. Passwords are intentionally unsupported.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthPolicy {
	/// Use identities from the native SSH agent protocol.
	Agent,
	/// Load one unencrypted private key after checking its filesystem
	/// permissions.
	Key {
		/// Filesystem path passed to the key loader after rejecting unsafe
		/// permissions.
		path: PathBuf,
	},
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostFile {
	#[serde(default)]
	hosts: BTreeMap<Str, HostConfig>,
}

/// The two `hosts.toml` files one process reads and mutates.
///
/// User configuration lives under `~/.o2`
/// ([`omp_core::dirs::user_config_root`], profile-aware) and never under the
/// data or state directory; project declarations live in
/// `<project>/.omp/hosts.toml` and, in a trusted workspace only, add aliases
/// the user has not declared ([`HostStore::load_layered`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostPaths {
	/// User-owned `<config root>/hosts.toml`.
	pub user:    PathBuf,
	/// Project-owned `<project>/.omp/hosts.toml`.
	pub project: PathBuf,
	/// The repository root the project file must resolve inside: a symlink
	/// out of it is refused rather than read.
	pub root:    PathBuf,
}

impl HostPaths {
	/// Resolves both files from the user configuration root and the project
	/// root.
	#[must_use]
	pub fn new(user_config_root: &Path, project_root: &Path) -> Self {
		Self {
			user:    user_config_root.join(HOSTS_FILE),
			project: project_root.join(PROJECT_DIR).join(HOSTS_FILE),
			root:    containment_root(project_root).to_path_buf(),
		}
	}
}

/// Immutable configured-host store, reloadable by its owner.
#[derive(Clone, Debug, Default)]
pub struct HostStore {
	hosts:    Arc<RwLock<BTreeMap<Str, HostConfig>>>,
	paths:    Option<Arc<HostPaths>>,
	/// The workspace trust a layered store reads the project file under.
	trust:    WorkspaceTrust,
	/// The directory a scoped project writer's file must stay inside: writes
	/// refuse a symlinked target or a parent that resolves outside it.
	confined: Option<Arc<Path>>,
}

impl HostStore {
	/// Loads the effective host authority: every user host, plus, in a
	/// workspace of `trust` [`WorkspaceTrust::Trusted`], every project host
	/// whose alias the user has not declared. An untrusted workspace's
	/// `hosts.toml` is not read, and a project alias never shadows a user
	/// one. The result is read-only; scoped writers load one file with
	/// [`HostStore::load`].
	pub fn load_layered(paths: &HostPaths, trust: WorkspaceTrust) -> Result<Self, SshError> {
		Ok(Self {
			hosts: Arc::new(RwLock::new(load_effective_hosts(paths, trust)?)),
			paths: Some(Arc::new(paths.clone())),
			trust,
			confined: None,
		})
	}

	/// Loads one `hosts.toml` for a scoped writer. A missing file produces an
	/// empty store.
	///
	/// [`Containment::Within`] is the project scope: the read refuses a file
	/// that resolves outside the root, and [`HostStore::upsert`] and
	/// [`HostStore::remove`] refuse to write through a symlinked target or
	/// parent. [`Containment::Unconfined`] is the user scope, whose owner may
	/// symlink the file anywhere.
	pub fn load(path: &Path, containment: Containment<'_>) -> Result<Self, SshError> {
		Ok(Self {
			hosts:    Arc::new(RwLock::new(parse_hosts(path, containment)?)),
			paths:    None,
			trust:    WorkspaceTrust::Untrusted,
			confined: match containment {
				Containment::Within(root) => Some(Arc::from(root)),
				Containment::Unconfined => None,
			},
		})
	}

	/// Atomically refreshes a layered store from both `hosts.toml` files.
	///
	/// A missing file is empty, and a malformed one leaves the previously
	/// published snapshot intact.
	pub fn refresh(&self) -> Result<(), SshError> {
		let Some(paths) = &self.paths else {
			return Ok(());
		};
		let hosts = load_effective_hosts(paths, self.trust)?;
		*self.hosts.write() = hosts;
		Ok(())
	}

	/// Returns a configured host without permitting URI-provided connection
	/// overrides.
	pub fn get(&self, alias: &str) -> Result<HostConfig, SshError> {
		self.refresh()?;
		self
			.hosts
			.read()
			.get(alias)
			.cloned()
			.ok_or_else(|| SshError::UnknownHost { alias: Str::new(alias) })
	}

	/// Returns configured aliases in deterministic order.
	pub fn aliases(&self) -> Vec<Str> {
		if let Err(error) = self.refresh() {
			tracing::warn!(%error, "failed to refresh configured SSH hosts");
		}
		self.hosts.read().keys().cloned().collect()
	}

	/// Atomically inserts or replaces one validated host in this scoped store.
	pub fn upsert(&self, path: &Path, alias: Str, host: HostConfig) -> Result<(), SshError> {
		validate_alias(alias.as_str())?;
		validate_host(&host)?;
		let mut hosts = self.hosts.write();
		hosts.insert(alias, host);
		persist_hosts(path, &hosts, self.confined.as_deref())
	}

	/// Atomically removes one host from this scoped store.
	pub fn remove(&self, path: &Path, alias: &str) -> Result<bool, SshError> {
		validate_alias(alias)?;
		let mut hosts = self.hosts.write();
		let removed = hosts.remove(alias).is_some();
		if removed {
			persist_hosts(path, &hosts, self.confined.as_deref())?;
		}
		Ok(removed)
	}
}

/// Largest `hosts.toml` read: an alias table, never a document.
const HOSTS_FILE_LIMIT: u64 = 256 * 1024;

/// The user hosts, plus the project hosts of a trusted workspace whose
/// aliases the user has not declared.
///
/// A project alias the user also declares is ignored (the user's wins) with
/// a warning. A project `hosts.toml` the contained reader refuses (outside
/// the repository, not a regular file, oversize) is skipped with a warning:
/// it can only add hosts, so dropping it fails closed.
fn load_effective_hosts(
	paths: &HostPaths,
	trust: WorkspaceTrust,
) -> Result<BTreeMap<Str, HostConfig>, SshError> {
	let mut hosts = parse_hosts(&paths.user, Containment::Unconfined)?;
	if trust == WorkspaceTrust::Untrusted {
		return Ok(hosts);
	}
	match parse_hosts(&paths.project, Containment::Within(&paths.root)) {
		Ok(project) => {
			for (alias, host) in project {
				match hosts.entry(alias) {
					std::collections::btree_map::Entry::Occupied(existing) => {
						tracing::warn!(
							alias = %existing.key(),
							path = %paths.project.display(),
							"project SSH host ignored: a user host has the same alias"
						);
					},
					std::collections::btree_map::Entry::Vacant(slot) => {
						slot.insert(host);
					},
				}
			}
		},
		Err(SshError::File(error @ ProjectFileError::Refused { .. })) => {
			tracing::warn!(
				path = %error.path().display(),
				reason = error.refusal().map_or("unreadable", <&str>::from),
				"project SSH host file skipped"
			);
		},
		Err(error) => return Err(error),
	}
	Ok(hosts)
}

fn parse_hosts(
	path: &Path,
	containment: Containment<'_>,
) -> Result<BTreeMap<Str, HostConfig>, SshError> {
	let Some(body) = project_file::read_text(path, containment, HOSTS_FILE_LIMIT)? else {
		return Ok(BTreeMap::new());
	};
	let parsed: HostFile = toml::from_str(&body).map_err(|source| SshError::ConfigParse {
		path:   path.to_path_buf(),
		source: Box::new(source),
	})?;
	for (alias, host) in &parsed.hosts {
		validate_alias(alias)?;
		validate_host(host)?;
	}
	Ok(parsed.hosts)
}

fn persist_hosts(
	path: &Path,
	hosts: &BTreeMap<Str, HostConfig>,
	confined: Option<&Path>,
) -> Result<(), SshError> {
	if let Some(root) = confined {
		project_file::check_write_target(path, root)?;
	}
	let body = toml::to_string_pretty(&HostFile { hosts: hosts.clone() })
		.map_err(|source| SshError::ConfigEncode { path: path.to_path_buf(), source })?;
	atomic_replace(path, &body)
		.map_err(|source| SshError::ConfigWrite { path: path.to_path_buf(), source })
}

static ATOMIC_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn atomic_replace(path: &Path, content: &str) -> io::Result<()> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)?;
	}
	let sequence = ATOMIC_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
	let name = path
		.file_name()
		.and_then(|name| name.to_str())
		.unwrap_or("state");
	let temporary = path.with_file_name(format!(".{name}.{}.{}.tmp", id(), sequence));
	let mut options = OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt as _;
		options.mode(0o600);
	}
	let mut file = options.open(&temporary)?;
	let result = (|| {
		file.write_all(content.as_bytes())?;
		file.sync_all()?;
		drop(file);
		replace_atomic_path(&temporary, path)?;
		#[cfg(unix)]
		if let Some(parent) = path.parent() {
			fs::File::open(parent)?.sync_all()?;
		}
		Ok(())
	})();
	if result.is_err() {
		let _ = fs::remove_file(&temporary);
	}
	result
}

fn replace_atomic_path(temporary: &Path, path: &Path) -> io::Result<()> {
	match fs::rename(temporary, path) {
		Ok(()) => Ok(()),
		#[cfg(windows)]
		Err(original) if original.raw_os_error() == Some(5) => {
			let backup = path.with_extension(format!("{}.bak", id()));
			match fs::rename(path, &backup) {
				Ok(()) => {},
				Err(error) if error.kind() == io::ErrorKind::NotFound => {
					return fs::rename(temporary, path);
				},
				Err(_) => return Err(original),
			}
			if let Err(error) = fs::rename(temporary, path) {
				let _ = fs::rename(&backup, path);
				return Err(error);
			}
			let _ = fs::remove_file(backup);
			Ok(())
		},
		Err(error) => Err(error),
	}
}

/// Checks one host the way loading and [`HostStore::upsert`] do.
///
/// # Errors
///
/// Returns [`SshError::InvalidAlias`] or [`SshError::InvalidHostConfig`].
pub fn validate_configured_host(alias: &str, host: &HostConfig) -> Result<(), SshError> {
	validate_alias(alias)?;
	validate_host(host)
}

/// The `SHA256:` fingerprint an OpenSSH `known_hosts` file pins for `host` on
/// `port`, hashed entries included.
///
/// Several recorded keys resolve to the type the native client negotiates
/// first: Ed25519, then ECDSA, then RSA. `None` when the file or the host is
/// absent.
///
/// # Errors
///
/// Returns [`SshError::KnownHosts`] when the file cannot be read or holds a
/// matching entry whose key cannot be decoded.
pub fn known_host_fingerprint(
	known_hosts: &Path,
	host: &str,
	port: u16,
) -> Result<Option<Str>, SshError> {
	let keys =
		keys::known_hosts::known_host_keys_path(host, port, known_hosts).map_err(|source| {
			SshError::KnownHosts { path: known_hosts.to_path_buf(), source: Box::new(source) }
		})?;
	let rank = |key: &keys::PublicKey| match key.algorithm() {
		keys::Algorithm::Ed25519 => 0,
		keys::Algorithm::Ecdsa { .. } => 1,
		keys::Algorithm::Rsa { .. } => 2,
		_ => 3,
	};
	Ok(keys
		.iter()
		.map(|(_, key)| key)
		.min_by_key(|key| rank(key))
		.map(|key| Str::new(key.fingerprint(HashAlg::Sha256).to_string())))
}

fn validate_alias(alias: &str) -> Result<(), SshError> {
	if alias.is_empty()
		|| alias.len() > 128
		|| !alias
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
	{
		return Err(SshError::InvalidAlias { alias: Str::new(alias) });
	}
	Ok(())
}

fn validate_host(host: &HostConfig) -> Result<(), SshError> {
	if host.address.is_empty()
		|| host.user.is_empty()
		|| host.port == 0
		|| !host.host_key.starts_with("SHA256:")
	{
		return Err(SshError::InvalidHostConfig);
	}
	Ok(())
}

/// Capabilities observed for a configured host and retained in the service
/// cache.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HostCapabilities {
	/// Whether an SFTP subsystem has been initialized successfully.
	pub sftp: bool,
	/// Whether execution succeeded or probing inferred support from SFTP
	/// initialization.
	pub exec: bool,
}

/// A projection of one SFTP directory entry returned by a bounded listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteEntry {
	/// UTF-8 entry name returned by the SFTP directory listing.
	pub name:      Str,
	/// Whether the SFTP attributes identify this entry as a directory.
	pub directory: bool,
	/// SFTP-reported length in bytes, or zero when the server omits it.
	pub size:      u64,
}

/// Projection of SFTP attributes for one remote path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoteMetadata {
	/// Whether the SFTP attributes identify the remote object as a directory.
	pub directory: bool,
	/// SFTP-reported length in bytes, or zero when the server omits it.
	pub size:      u64,
}

/// Projection of collected SSH exec-channel output and status messages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecOutput {
	/// Raw stdout bytes, bounded independently by the execution byte limit.
	pub stdout:      CowBytes<'static>,
	/// Raw stderr bytes, bounded independently by the execution byte limit.
	pub stderr:      CowBytes<'static>,
	/// Status sent by the SSH server, or `None` when the channel closed without
	/// one.
	pub exit_status: Option<u32>,
}
#[derive(Debug)]
enum InteractiveInput {
	Data(CowBytes<'static>),
	Eof,
}

/// One bounded event emitted by an interactive SSH command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InteractiveEvent {
	/// Bytes written by the remote command to stdout.
	Stdout(CowBytes<'static>),
	/// Bytes written by the remote command to stderr.
	Stderr(CowBytes<'static>),
	/// Exit status reported by the remote command.
	ExitStatus(u32),
}

/// Bounded bidirectional channel for one interactive SSH command.
#[derive(Debug)]
pub struct InteractiveChannel {
	input:  flume::Sender<InteractiveInput>,
	events: Receiver<Result<InteractiveEvent, SshError>>,
}

impl InteractiveChannel {
	/// Sends one bounded stdin chunk to the remote command.
	pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
		if bytes.len() > INTERACTIVE_MESSAGE_LIMIT {
			return Err(SshError::Limit { limit: INTERACTIVE_MESSAGE_LIMIT });
		}
		self
			.input
			.send_async(InteractiveInput::Data(CowBytes::from(bytes.to_vec())))
			.await
			.map_err(|_| SshError::InteractiveClosed)
	}

	/// Closes the remote command's stdin while retaining its output stream.
	pub async fn eof(&self) -> Result<(), SshError> {
		self
			.input
			.send_async(InteractiveInput::Eof)
			.await
			.map_err(|_| SshError::InteractiveClosed)
	}

	/// Receives the next stdout, stderr, or exit-status event.
	pub async fn next_event(&self) -> Result<Option<InteractiveEvent>, SshError> {
		match self.events.recv_async().await {
			Ok(event) => event.map(Some),
			Err(_) => Ok(None),
		}
	}
}

/// Active loopback listener forwarding accepted connections through SSH.
#[derive(Debug)]
pub struct LocalForward {
	local_addr: SocketAddr,
	errors:     Receiver<SshError>,
	shutdown:   CancellationToken,
	task:       Option<JoinHandle<()>>,
}

impl LocalForward {
	/// Returns the bound loopback address.
	pub const fn local_addr(&self) -> SocketAddr {
		self.local_addr
	}

	/// Receives the next forwarding failure, if the listener is still active.
	pub async fn next_error(&self) -> Option<SshError> {
		self.errors.recv_async().await.ok()
	}

	/// Stops the listener and every active forwarded connection.
	pub async fn close(mut self) -> Result<(), SshError> {
		self.shutdown.cancel();
		if let Some(task) = self.task.take() {
			task.await?;
		}
		Ok(())
	}
}

impl Drop for LocalForward {
	fn drop(&mut self) {
		self.shutdown.cancel();
	}
}

/// Active owner-only Unix socket forwarding accepted connections to a remote
/// stream-local socket over `direct-streamlocal@openssh.com`.
#[cfg(unix)]
#[derive(Debug)]
pub struct LocalStreamForward {
	path:     PathBuf,
	errors:   Receiver<SshError>,
	shutdown: CancellationToken,
	task:     Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl LocalStreamForward {
	/// Returns the local socket path this listener owns.
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// Receives the next forwarding failure, if the listener is still active.
	pub async fn next_error(&self) -> Option<SshError> {
		self.errors.recv_async().await.ok()
	}

	/// Stops the listener and every active forwarded connection; the local
	/// socket file is removed by the listener task.
	pub async fn close(mut self) -> Result<(), SshError> {
		self.shutdown.cancel();
		if let Some(task) = self.task.take() {
			task.await?;
		}
		Ok(())
	}
}

#[cfg(unix)]
impl Drop for LocalStreamForward {
	fn drop(&mut self) {
		self.shutdown.cancel();
	}
}

#[derive(Clone, Debug)]
struct ClientHandler {
	expected: Str,
}

impl client::Handler for ClientHandler {
	type Error = russh::Error;

	fn check_server_key(
		&mut self,
		key: &russh::keys::PublicKeyOrCertificate,
	) -> impl Future<Output = Result<bool, Self::Error>> + Send {
		let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
		std::future::ready(Ok(fingerprint == self.expected.as_str()))
	}
}

/// Native SSH/SFTP service with a configured-host authority and capability
/// cache.
#[derive(Clone, Debug)]
pub struct SshService {
	hosts:        HostStore,
	capabilities: Arc<RwLock<BTreeMap<Str, HostCapabilities>>>,
}

impl SshService {
	/// Creates a service backed by the supplied configured-host authority and an
	/// empty capability cache.
	pub fn new(hosts: HostStore) -> Self {
		Self { hosts, capabilities: Arc::new(RwLock::new(BTreeMap::new())) }
	}

	/// Returns configured host aliases in deterministic lexical order.
	pub fn aliases(&self) -> Vec<Str> {
		self.hosts.aliases()
	}

	/// Returns capability flags recorded by SFTP initialization, execution, or
	/// probing.
	pub fn cached_capabilities(&self, alias: &str) -> Option<HostCapabilities> {
		self.capabilities.read().get(alias).copied()
	}

	async fn with_deadline<T>(
		&self,
		alias: &str,
		operation: impl Future<Output = Result<T, SshError>>,
	) -> Result<T, SshError> {
		let host = self.hosts.get(alias)?;
		let timeout = Duration::from_secs(host.timeout_secs.clamp(1, MAX_TIMEOUT_SECS));
		let deadline = time::Instant::now() + timeout;
		match time::timeout_at(deadline, operation).await {
			Ok(result) => result,
			Err(_) => Err(SshError::Timeout),
		}
	}

	#[tracing::instrument(
		name = "ssh_connect",
		level = "debug",
		skip_all,
		fields(alias = %alias, host = tracing::field::Empty, port = tracing::field::Empty),
	)]
	async fn connect(&self, alias: &str) -> Result<client::Handle<ClientHandler>, SshError> {
		let host = self.hosts.get(alias)?;
		tracing::Span::current().record("host", host.address.as_str());
		tracing::Span::current().record("port", host.port);
		let connect = client::connect(
			Arc::new(client::Config::default()),
			(host.address.as_str(), host.port),
			ClientHandler { expected: host.host_key.clone() },
		);
		let mut session = connect.await?;
		let authenticated = match &host.auth {
			AuthPolicy::Key { path } => {
				check_key_permissions(path)?;
				let key = load_secret_key(path, None).map_err(|source| SshError::Key {
					path:   path.clone(),
					source: Box::new(source),
				})?;
				let hash = session.best_supported_rsa_hash().await?.flatten();
				session
					.authenticate_publickey(
						host.user.as_str(),
						PrivateKeyWithHashAlg::new(Arc::new(key), hash),
					)
					.await?
					.success()
			},
			AuthPolicy::Agent => authenticate_agent(&mut session, host.user.as_str()).await?,
		};
		if !authenticated {
			return Err(SshError::Authentication { alias: Str::new(alias) });
		}
		Ok(session)
	}

	async fn sftp(&self, alias: &str) -> Result<SftpSession, SshError> {
		let session = self.connect(alias).await?;
		let channel = session.channel_open_session().await?;
		channel.request_subsystem(true, "sftp").await?;
		let sftp = SftpSession::new(channel.into_stream()).await?;
		self
			.capabilities
			.write()
			.entry(Str::new(alias))
			.or_default()
			.sftp = true;
		Ok(sftp)
	}

	/// Initializes SFTP, then marks both SFTP and exec available without running
	/// a probe command.
	#[tracing::instrument(name = "ssh_probe", level = "debug", skip_all, fields(alias = %alias))]
	pub async fn probe(&self, alias: &str) -> Result<HostCapabilities, SshError> {
		self
			.with_deadline(alias, async {
				let _ = self.sftp(alias).await?;
				let mut caps = self.cached_capabilities(alias).unwrap_or_default();
				caps.exec = true;
				self.capabilities.write().insert(Str::new(alias), caps);
				Ok(caps)
			})
			.await
	}

	/// Reads a non-directory SFTP path without shell escaping or path rewriting.
	///
	/// The effective bound is the smaller of `max_bytes` and 8 MiB; metadata
	/// known to exceed it, or a stream that crosses it, returns
	/// [`SshError::Limit`].
	#[tracing::instrument(name = "ssh_read", level = "debug", skip_all, fields(alias = %alias, path = %path, max_bytes = max_bytes))]
	pub async fn read(
		&self,
		alias: &str,
		path: &str,
		max_bytes: usize,
	) -> Result<CowBytes<'static>, SshError> {
		self
			.with_deadline(alias, async {
				let limit = max_bytes.min(DEFAULT_READ_LIMIT);
				let sftp = self.sftp(alias).await?;
				let metadata = sftp.metadata(path).await?;
				if metadata.file_type().is_dir() {
					return Err(SshError::IsDirectory);
				}
				if metadata.size.unwrap_or(0) > limit as u64 {
					return Err(SshError::Limit { limit });
				}
				let file = sftp.open(path).await?;
				let mut bytes =
					Vec::with_capacity(metadata.size.unwrap_or(0).min(limit as u64) as usize);
				file
					.take((limit + 1) as u64)
					.read_to_end(&mut bytes)
					.await?;
				if bytes.len() > limit {
					return Err(SshError::Limit { limit });
				}
				Ok(CowBytes::from(bytes))
			})
			.await
	}

	/// Creates or truncates an SFTP path and writes at most 8 MiB of bytes to
	/// it.
	///
	/// The UTF-8 `path` is passed directly to SFTP, and completion includes a
	/// server sync and channel shutdown.
	#[tracing::instrument(
		name = "ssh_write",
		level = "debug",
		skip_all,
		fields(alias = %alias, path = %path, bytes = bytes.len()),
	)]
	pub async fn write(&self, alias: &str, path: &str, bytes: &[u8]) -> Result<(), SshError> {
		if bytes.len() > DEFAULT_WRITE_LIMIT {
			return Err(SshError::Limit { limit: DEFAULT_WRITE_LIMIT });
		}
		self
			.with_deadline(alias, async {
				let sftp = self.sftp(alias).await?;
				let mut file = sftp
					.open_with_flags(path, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
					.await?;
				file.write_all(bytes).await?;
				file.sync_all().await?;
				file.shutdown().await?;
				Ok(())
			})
			.await
	}

	/// Projects SFTP attributes for `path` into directory status and byte
	/// length.
	///
	/// The UTF-8 path is passed directly to SFTP; an omitted server length is
	/// reported as zero.
	#[tracing::instrument(name = "ssh_stat", level = "debug", skip_all, fields(alias = %alias, path = %path))]
	pub async fn stat(&self, alias: &str, path: &str) -> Result<RemoteMetadata, SshError> {
		self
			.with_deadline(alias, async {
				let metadata = self.sftp(alias).await?.metadata(path).await?;
				Ok(RemoteMetadata {
					directory: metadata.file_type().is_dir(),
					size:      metadata.size.unwrap_or(0),
				})
			})
			.await
	}

	/// Lists an SFTP directory in entry-name order, without rewriting its UTF-8
	/// path.
	///
	/// At most the smaller of `max_entries` and 1,000 entries are returned; the
	/// boolean result reports whether additional entries were discarded.
	#[tracing::instrument(name = "ssh_list", level = "debug", skip_all, fields(alias = %alias, path = %path, max_entries = max_entries))]
	pub async fn list(
		&self,
		alias: &str,
		path: &str,
		max_entries: usize,
	) -> Result<(Vec<RemoteEntry>, bool), SshError> {
		self
			.with_deadline(alias, async {
				let limit = max_entries.min(DEFAULT_LIST_LIMIT);
				let mut entries = self
					.sftp(alias)
					.await?
					.read_dir(path)
					.await?
					.collect::<Vec<_>>();
				entries.sort_by_key(|entry| entry.file_name());
				let truncated = entries.len() > limit;
				entries.truncate(limit);
				Ok((
					entries
						.into_iter()
						.map(|entry| RemoteEntry {
							name:      Str::new(entry.file_name()),
							directory: entry.metadata().file_type().is_dir(),
							size:      entry.metadata().size.unwrap_or(0),
						})
						.collect(),
					truncated,
				))
			})
			.await
	}

	/// Opens a bounded bidirectional channel to one remote command.
	#[tracing::instrument(name = "ssh_interactive_open", level = "debug", skip_all, fields(alias = %alias))]
	pub async fn open_interactive(
		&self,
		alias: &str,
		command: &str,
	) -> Result<InteractiveChannel, SshError> {
		if command.as_bytes().contains(&0) {
			return Err(SshError::InvalidCommand);
		}
		self
			.with_deadline(alias, async {
				let session = self.connect(alias).await?;
				let channel = session.channel_open_session().await?;
				channel.exec(true, command.as_bytes()).await?;
				let (interactive, inputs, events) = interactive_channel_pair();
				tokio::spawn(run_interactive_channel(channel, inputs, events));
				Ok(interactive)
			})
			.await
	}

	/// Binds a loopback listener and forwards accepted TCP connections through
	/// the configured SSH host.
	#[tracing::instrument(
		name = "ssh_local_forward",
		level = "debug",
		skip_all,
		fields(alias = %alias, local_port = local_port, remote_host = %remote_host, remote_port = remote_port),
	)]
	pub async fn local_forward(
		&self,
		alias: &str,
		local_port: u16,
		remote_host: &str,
		remote_port: u16,
	) -> Result<LocalForward, SshError> {
		if remote_host.is_empty() || remote_port == 0 {
			return Err(SshError::InvalidForwardTarget);
		}
		self
			.with_deadline(alias, async {
				let session = Arc::new(self.connect(alias).await?);
				let listener = TcpListener::bind(("127.0.0.1", local_port)).await?;
				let local_addr = listener.local_addr()?;
				let shutdown = CancellationToken::new();
				let (error_tx, errors) = flume::bounded(FORWARD_ERROR_CAPACITY);
				let task = tokio::spawn(run_local_forward(
					listener,
					session,
					Str::new(remote_host),
					remote_port,
					shutdown.clone(),
					error_tx,
				));
				Ok(LocalForward { local_addr, errors, shutdown, task: Some(task) })
			})
			.await
	}

	/// Binds an owner-only local Unix socket and forwards each accepted
	/// connection to `remote_socket` on the configured SSH host.
	///
	/// The local path must not exist and is never replaced. The server must
	/// permit stream-local forwarding; a refusal surfaces as an SSH error on the
	/// affected connection.
	#[cfg(unix)]
	#[tracing::instrument(
		name = "ssh_streamlocal_forward",
		level = "debug",
		skip_all,
		fields(alias = %alias, local_socket = %local_socket.display(), remote_socket = %remote_socket),
	)]
	pub async fn local_streamlocal_forward(
		&self,
		alias: &str,
		local_socket: &Path,
		remote_socket: &str,
	) -> Result<LocalStreamForward, SshError> {
		if remote_socket.is_empty() {
			return Err(SshError::InvalidForwardTarget);
		}
		self
			.with_deadline(alias, async {
				let session = Arc::new(self.connect(alias).await?);
				let listener = bind_owner_socket(local_socket)?;
				let shutdown = CancellationToken::new();
				let (error_tx, errors) = flume::bounded(FORWARD_ERROR_CAPACITY);
				let task = tokio::spawn(run_streamlocal_forward(
					listener,
					session,
					Str::new(remote_socket),
					local_socket.to_owned(),
					shutdown.clone(),
					error_tx,
				));
				Ok(LocalStreamForward {
					path: local_socket.to_owned(),
					errors,
					shutdown,
					task: Some(task),
				})
			})
			.await
	}

	/// Executes a non-interactive remote command and collects its raw channel
	/// output.
	///
	/// NUL-containing commands are rejected. Stdout and stderr are each bounded
	/// independently by the smaller of `max_bytes` and 1 MiB.
	#[tracing::instrument(name = "ssh_exec", level = "debug", skip_all, fields(alias = %alias, max_bytes = max_bytes))]
	pub async fn exec(
		&self,
		alias: &str,
		command: &str,
		max_bytes: usize,
	) -> Result<ExecOutput, SshError> {
		if command.as_bytes().contains(&0) {
			return Err(SshError::InvalidCommand);
		}
		self
			.with_deadline(alias, async {
				let limit = max_bytes.min(DEFAULT_EXEC_LIMIT);
				let session = self.connect(alias).await?;
				let mut channel = session.channel_open_session().await?;
				channel.exec(true, command.as_bytes()).await?;
				let mut stdout = Vec::new();
				let mut stderr = Vec::new();
				let mut status = None;
				while let Some(message) = channel.wait().await {
					match message {
						russh::ChannelMsg::Data { data } => append_bounded(&mut stdout, &data, limit)?,
						russh::ChannelMsg::ExtendedData { data, .. } => {
							append_bounded(&mut stderr, &data, limit)?;
						},
						russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
						_ => {},
					}
				}
				self
					.capabilities
					.write()
					.entry(Str::new(alias))
					.or_default()
					.exec = true;
				Ok(ExecOutput {
					stdout:      CowBytes::from(stdout),
					stderr:      CowBytes::from(stderr),
					exit_status: status,
				})
			})
			.await
	}
}

fn interactive_channel_pair() -> (
	InteractiveChannel,
	Receiver<InteractiveInput>,
	flume::Sender<Result<InteractiveEvent, SshError>>,
) {
	let (input, inputs) = flume::bounded(INTERACTIVE_CHANNEL_CAPACITY);
	let (events, output) = flume::bounded(INTERACTIVE_CHANNEL_CAPACITY);
	(InteractiveChannel { input, events: output }, inputs, events)
}

async fn run_interactive_channel(
	mut channel: russh::Channel<client::Msg>,
	inputs: Receiver<InteractiveInput>,
	events: flume::Sender<Result<InteractiveEvent, SshError>>,
) {
	let result: Result<(), russh::Error> = async {
		loop {
			tokio::select! {
				input = inputs.recv_async() => match input {
					Ok(InteractiveInput::Data(data)) => channel.data_bytes(data).await?,
					Ok(InteractiveInput::Eof) => channel.eof().await?,
					Err(_) => return Ok(()),
				},
				message = channel.wait() => {
					let Some(message) = message else {
						return Ok(());
					};
					let event = match message {
						russh::ChannelMsg::Data { data } => {
							Some(InteractiveEvent::Stdout(CowBytes::from(data.to_vec())))
						},
						russh::ChannelMsg::ExtendedData { data, .. } => {
							Some(InteractiveEvent::Stderr(CowBytes::from(data.to_vec())))
						},
						russh::ChannelMsg::ExitStatus { exit_status } => {
							Some(InteractiveEvent::ExitStatus(exit_status))
						},
						_ => None,
					};
					if let Some(event) = event
						&& events.send_async(Ok(event)).await.is_err()
					{
						return Ok(());
					}
				},
			}
		}
	}
	.await;
	if let Err(error) = result {
		let _ = events.send_async(Err(SshError::Ssh(error))).await;
	}
}

async fn run_local_forward(
	listener: TcpListener,
	session: Arc<client::Handle<ClientHandler>>,
	remote_host: Str,
	remote_port: u16,
	shutdown: CancellationToken,
	errors: flume::Sender<SshError>,
) {
	let mut connections = JoinSet::new();
	loop {
		tokio::select! {
			() = shutdown.cancelled() => break,
			completed = connections.join_next(), if !connections.is_empty() => {
				match completed {
					Some(Ok(Err(error))) => report_forward_error(&errors, error),
					Some(Err(error)) => report_forward_error(&errors, SshError::Join(error)),
					Some(Ok(Ok(()))) | None => {},
				}
			},
			accepted = listener.accept() => {
				let (mut socket, peer) = match accepted {
					Ok(accepted) => accepted,
					Err(error) => {
						report_forward_error(&errors, SshError::Io(error));
						break;
					},
				};
				if connections.len() >= MAX_FORWARD_CONNECTIONS {
					report_forward_error(
						&errors,
						SshError::ForwardCapacity { limit: MAX_FORWARD_CONNECTIONS },
					);
					continue;
				}
				let channel = match session
					.channel_open_direct_tcpip(
						remote_host.as_str(),
						u32::from(remote_port),
						peer.ip().to_string(),
						u32::from(peer.port()),
					)
					.await
				{
					Ok(channel) => channel,
					Err(error) => {
						report_forward_error(&errors, SshError::Ssh(error));
						continue;
					},
				};
				connections.spawn(async move {
					let mut stream = channel.into_stream();
					copy_bidirectional(&mut socket, &mut stream).await?;
					Ok::<_, SshError>(())
				});
			},
		}
	}
	connections.abort_all();
	while connections.join_next().await.is_some() {}
}

#[cfg(unix)]
fn bind_owner_socket(path: &Path) -> Result<tokio::net::UnixListener, SshError> {
	use std::os::unix::fs::PermissionsExt as _;
	if fs::symlink_metadata(path).is_ok() {
		return Err(SshError::Io(io::Error::new(
			io::ErrorKind::AlreadyExists,
			"local socket path is occupied",
		)));
	}
	let listener = tokio::net::UnixListener::bind(path)?;
	fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
	Ok(listener)
}

#[cfg(unix)]
async fn run_streamlocal_forward(
	listener: tokio::net::UnixListener,
	session: Arc<client::Handle<ClientHandler>>,
	remote_socket: Str,
	path: PathBuf,
	shutdown: CancellationToken,
	errors: flume::Sender<SshError>,
) {
	let mut connections = JoinSet::new();
	loop {
		tokio::select! {
			() = shutdown.cancelled() => break,
			completed = connections.join_next(), if !connections.is_empty() => {
				match completed {
					Some(Ok(Err(error))) => report_forward_error(&errors, error),
					Some(Err(error)) => report_forward_error(&errors, SshError::Join(error)),
					Some(Ok(Ok(()))) | None => {},
				}
			},
			accepted = listener.accept() => {
				let (mut socket, _) = match accepted {
					Ok(accepted) => accepted,
					Err(error) => {
						report_forward_error(&errors, SshError::Io(error));
						break;
					},
				};
				if connections.len() >= MAX_FORWARD_CONNECTIONS {
					report_forward_error(
						&errors,
						SshError::ForwardCapacity { limit: MAX_FORWARD_CONNECTIONS },
					);
					continue;
				}
				let channel = match session
					.channel_open_direct_streamlocal(remote_socket.as_str())
					.await
				{
					Ok(channel) => channel,
					Err(error) => {
						report_forward_error(&errors, SshError::Ssh(error));
						continue;
					},
				};
				connections.spawn(async move {
					let mut stream = channel.into_stream();
					copy_bidirectional(&mut socket, &mut stream).await?;
					Ok::<_, SshError>(())
				});
			},
		}
	}
	connections.abort_all();
	while connections.join_next().await.is_some() {}
	let _ = tokio::fs::remove_file(&path).await;
}

fn report_forward_error(errors: &flume::Sender<SshError>, error: SshError) {
	let _ = errors.try_send(error);
}

fn append_bounded(target: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Result<(), SshError> {
	if target.len().saturating_add(bytes.len()) > limit {
		return Err(SshError::Limit { limit });
	}
	target.extend_from_slice(bytes);
	Ok(())
}

#[cfg(unix)]
fn check_key_permissions(path: &Path) -> Result<(), SshError> {
	use std::os::unix::fs::MetadataExt as _;
	let metadata = fs::metadata(path)
		.map_err(|source| SshError::ConfigIo { path: path.to_path_buf(), source })?;
	if metadata.mode() & 0o077 != 0 {
		return Err(SshError::UnsafeKeyPermissions { path: path.to_path_buf() });
	}
	Ok(())
}
#[cfg(not(unix))]
fn check_key_permissions(path: &Path) -> Result<(), SshError> {
	if !path.is_file() {
		return Err(SshError::UnsafeKeyPermissions { path: path.to_path_buf() });
	}
	Ok(())
}

#[cfg(unix)]
async fn authenticate_agent(
	session: &mut client::Handle<ClientHandler>,
	user: &str,
) -> Result<bool, SshError> {
	let mut agent = AgentClient::connect_env().await?;
	for identity in agent.request_identities().await? {
		let key = identity.public_key().into_owned();
		if session
			.authenticate_publickey_with(user, key, None, &mut agent)
			.await?
			.success()
		{
			return Ok(true);
		}
	}
	Ok(false)
}
#[cfg(not(unix))]
async fn authenticate_agent(
	_session: &mut client::Handle<ClientHandler>,
	_user: &str,
) -> Result<bool, SshError> {
	Err(SshError::AgentUnavailable)
}

/// Native SSH operation failure.
#[derive(Debug, thiserror::Error)]
pub enum SshError {
	/// A host configuration file was refused by the contained reader or could
	/// not be read.
	#[error(transparent)]
	File(#[from] ProjectFileError),
	/// Reading host configuration or private-key metadata failed.
	#[error("cannot read SSH host configuration {path}")]
	ConfigIo {
		/// Configuration or private-key path that could not be inspected.
		path:   PathBuf,
		/// Underlying filesystem failure.
		#[source]
		source: io::Error,
	},
	/// TOML host configuration could not be decoded.
	#[error("invalid SSH host configuration {path}")]
	ConfigParse {
		/// Configuration file containing invalid TOML or fields.
		path:   PathBuf,
		/// TOML decoder failure. Boxed: the foreign decoder error alone is
		/// about 100 bytes and would make every `SshError` that size.
		#[source]
		source: Box<de::Error>,
	},
	/// The in-memory host map could not be serialized as TOML.
	#[error("cannot encode SSH host configuration {path}")]
	ConfigEncode {
		/// Destination configuration path associated with the serialization
		/// attempt.
		path:   PathBuf,
		/// TOML encoder failure.
		#[source]
		source: ser::Error,
	},
	/// Atomically replacing the persisted host configuration failed.
	#[error("cannot atomically write SSH host configuration {path}")]
	ConfigWrite {
		/// Configuration path that could not be replaced.
		path:   PathBuf,
		/// Atomic filesystem failure.
		#[source]
		source: io::Error,
	},
	/// A host alias was empty, exceeded 128 bytes, or contained a disallowed
	/// ASCII character.
	#[error("invalid configured SSH alias {alias}")]
	InvalidAlias {
		/// Rejected alias supplied by the caller or configuration.
		alias: Str,
	},
	/// A host lacked an address, user, nonzero port, or `SHA256:` host-key
	/// fingerprint.
	#[error("configured SSH host is missing an address, user, port, or SHA-256 host key")]
	InvalidHostConfig,
	/// No configured host matched the requested alias.
	#[error("SSH host {alias} is not configured")]
	UnknownHost {
		/// Alias absent from the configured-host authority.
		alias: Str,
	},
	/// A private key failed the platform filesystem-safety check.
	#[error("private key {path} has unsafe permissions")]
	UnsafeKeyPermissions {
		/// Path with Unix group/other access bits, or a non-file path on other
		/// platforms.
		path: PathBuf,
	},
	/// An OpenSSH `known_hosts` file could not be read or decoded.
	#[error("cannot read known hosts {path}")]
	KnownHosts {
		/// The `known_hosts` file.
		path:   PathBuf,
		/// Read or key decoding failure.
		/// Boxed: the foreign key error is several times the size of every
		/// other `SshError` payload.
		#[source]
		source: Box<keys::Error>,
	},
	/// Loading or decoding a configured private key failed.
	#[error("cannot load private key {path}")]
	Key {
		/// Configured private-key path passed to the key loader.
		path:   PathBuf,
		/// Key loading or decoding failure.
		/// Boxed: the foreign key error is several times the size of every
		/// other `SshError` payload.
		#[source]
		source: Box<keys::Error>,
	},
	/// The configured key or every available agent identity was rejected by the
	/// host.
	#[error("SSH authentication failed for configured host {alias}")]
	Authentication {
		/// Configured host whose authentication attempts were rejected.
		alias: Str,
	},
	/// A complete SSH operation exceeded the host timeout, clamped to 1–120
	/// seconds.
	#[error("SSH operation timed out")]
	Timeout,
	/// A bounded file-read request targeted a directory.
	#[error("remote path is a directory")]
	IsDirectory,
	/// A file read, write, command stream, or interactive input exceeded its
	/// byte bound.
	#[error("remote operation exceeded its {limit}-byte/item bound")]
	Limit {
		/// Maximum permitted bytes for the failing operation.
		limit: usize,
	},
	/// A command was rejected locally because its byte representation contained
	/// NUL.
	#[error("remote command contains a NUL byte")]
	InvalidCommand,
	/// Interactive input could not be delivered because the command task had
	/// closed.
	#[error("interactive SSH command channel is closed")]
	InteractiveClosed,
	/// A forwarding target had an empty host name or zero port.
	#[error("SSH local-forward target is invalid")]
	InvalidForwardTarget,
	/// A loopback forwarding listener already had the maximum 16 active
	/// connections.
	#[error("SSH local-forward connection limit {limit} was reached")]
	ForwardCapacity {
		/// Maximum number of simultaneous forwarded connections.
		limit: usize,
	},
	/// SSH-agent authentication was requested on a platform without native agent
	/// support.
	#[error("native SSH agent authentication is unavailable on this platform")]
	AgentUnavailable,
	/// The underlying SSH transport or channel operation failed.
	#[error(transparent)]
	Ssh(#[from] russh::Error),
	/// The underlying SFTP protocol or subsystem operation failed.
	#[error(transparent)]
	Sftp(#[from] error::Error),
	/// Local socket or asynchronous stream I/O failed.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// Connecting to or querying the native SSH agent failed.
	#[error(transparent)]
	Agent(#[from] keys::Error),
	/// The SSH agent could not complete a public-key authentication exchange.
	#[error(transparent)]
	AgentAuth(#[from] russh::AgentAuthError),
	/// A spawned forwarding task panicked or was cancelled unexpectedly.
	#[error(transparent)]
	Join(#[from] JoinError),
}
#[cfg(test)]
mod tests {
	use omp_core::{project_file::Refusal, sf};

	use super::*;

	#[tokio::test]
	async fn interactive_channel_carries_bounded_input_and_output() {
		let (channel, inputs, events) = interactive_channel_pair();
		channel
			.write(b"pasted-code\n")
			.await
			.expect("send interactive input");
		let InteractiveInput::Data(input) = inputs.recv_async().await.expect("receive input") else {
			panic!("expected interactive data");
		};
		assert_eq!(input.as_ref(), b"pasted-code\n");

		events
			.send_async(Ok(InteractiveEvent::Stdout(CowBytes::from_static(b"Credentials saved\n"))))
			.await
			.expect("send interactive output");
		assert_eq!(
			channel.next_event().await.expect("receive output"),
			Some(InteractiveEvent::Stdout(CowBytes::from_static(b"Credentials saved\n")))
		);

		let oversized = vec![0_u8; INTERACTIVE_MESSAGE_LIMIT + 1];
		assert!(matches!(
			channel.write(&oversized).await,
			Err(SshError::Limit { limit: INTERACTIVE_MESSAGE_LIMIT })
		));
	}

	#[tokio::test]
	async fn operation_deadline_is_single_and_absolute() {
		let store = HostStore::default();
		store
			.hosts
			.write()
			.insert(Str::new("deadline"), HostConfig {
				address:      sf!("localhost"),
				port:         22,
				user:         sf!("test"),
				host_key:     sf!("SHA256:test"),
				auth:         AuthPolicy::Agent,
				timeout_secs: 1,
			});
		let service = SshService::new(store);
		let started = time::Instant::now();
		let result = service
			.with_deadline("deadline", async {
				time::sleep(Duration::from_secs(5)).await;
				Ok::<_, SshError>(())
			})
			.await;
		assert!(matches!(result, Err(SshError::Timeout)));
		assert!(started.elapsed() < Duration::from_secs(3));
	}

	#[test]
	fn layered_store_reads_user_config_root_and_trusted_project_hosts_only_add() {
		let temp = tempfile::tempdir().expect("tempdir");
		let user_root = temp.path().join("o2");
		let project_root = temp.path().join("project");
		fs::create_dir_all(&user_root).expect("user root");
		fs::create_dir_all(project_root.join(".omp")).expect("project root");
		let paths = HostPaths::new(&user_root, &project_root);
		assert_eq!(paths.user, user_root.join("hosts.toml"));
		assert_eq!(paths.project, project_root.join(".omp/hosts.toml"));

		let host = |user: &str| HostConfig {
			address:      sf!("localhost"),
			port:         22,
			user:         Str::new(user),
			host_key:     sf!("SHA256:test"),
			auth:         AuthPolicy::Agent,
			timeout_secs: 30,
		};
		HostStore::default()
			.upsert(&paths.user, sf!("shared"), host("from-user"))
			.expect("write user host");
		let user_store =
			HostStore::load(&paths.user, Containment::Unconfined).expect("load user store");
		user_store
			.upsert(&paths.user, sf!("user-only"), host("user-only"))
			.expect("write second user host");
		HostStore::default()
			.upsert(&paths.project, sf!("shared"), host("from-project"))
			.expect("write project host");
		HostStore::load(&paths.project, Containment::Within(&paths.root))
			.expect("project writer")
			.upsert(&paths.project, sf!("project-only"), host("project-only"))
			.expect("write project-only host");

		// An untrusted workspace's hosts.toml is not read: its alias does not
		// resolve.
		let untrusted =
			HostStore::load_layered(&paths, WorkspaceTrust::Untrusted).expect("untrusted load");
		assert_eq!(untrusted.aliases(), vec![sf!("shared"), sf!("user-only")]);
		assert!(matches!(untrusted.get("project-only"), Err(SshError::UnknownHost { .. })));
		assert_eq!(untrusted.get("shared").expect("shared").user, "from-user");

		// A trusted one adds new aliases but never shadows a user alias.
		let layered = HostStore::load_layered(&paths, WorkspaceTrust::Trusted).expect("layered load");
		assert_eq!(layered.aliases(), vec![sf!("project-only"), sf!("shared"), sf!("user-only")]);
		assert_eq!(layered.get("shared").expect("shared").user, "from-user");
		assert_eq!(layered.get("project-only").expect("project-only").user, "project-only");
		assert_eq!(layered.get("user-only").expect("user-only").user, "user-only");
		assert!(matches!(layered.get("absent"), Err(SshError::UnknownHost { .. })));

		// v1 `ssh.json` files are never read live; `omp config import-v1`
		// converts them into `hosts.toml`.
		let v1 = r#"{"hosts":{"v1":{"host":"example.test","username":"v1","hostKey":"SHA256:v1"}}}"#;
		for source in
			[user_root.join("ssh.json"), project_root.join("ssh.json"), project_root.join(".ssh.json")]
		{
			fs::write(source, v1).expect("write v1 host file");
		}
		assert_eq!(layered.aliases(), vec![sf!("project-only"), sf!("shared"), sf!("user-only")]);
		assert!(matches!(layered.get("v1"), Err(SshError::UnknownHost { .. })));

		let project_store = HostStore::load(&paths.project, Containment::Within(&paths.root))
			.expect("reload project writer");
		project_store
			.upsert(&paths.project, sf!("refreshed"), host("new"))
			.expect("write refreshed host");
		assert_eq!(layered.get("refreshed").expect("refreshed").user, "new");

		let missing = HostPaths::new(&temp.path().join("nope"), &temp.path().join("nope"));
		assert!(
			HostStore::load_layered(&missing, WorkspaceTrust::Trusted)
				.expect("missing files are empty")
				.aliases()
				.is_empty()
		);
	}

	/// A trusted repository's `hosts.toml` is still untrusted input: a symlink
	/// out of the repository, a FIFO, or an oversize file is skipped (user
	/// hosts still load) instead of being read, and a symlink inside the
	/// repository loads.
	#[cfg(unix)]
	#[test]
	fn project_hosts_file_must_be_contained_regular_and_bounded() {
		use std::{os::unix::fs::symlink, process::Command, sync::mpsc, thread};

		let temp = tempfile::tempdir().expect("tempdir");
		let user_root = temp.path().join("o2");
		let project_root = temp.path().join("project");
		fs::create_dir_all(&user_root).expect("user root");
		fs::create_dir_all(project_root.join(".omp")).expect("project root");
		fs::create_dir_all(project_root.join(".git")).expect("repository marker");
		let paths = HostPaths::new(&user_root, &project_root);
		let host = |user: &str| HostConfig {
			address:      sf!("localhost"),
			port:         22,
			user:         Str::new(user),
			host_key:     sf!("SHA256:test"),
			auth:         AuthPolicy::Agent,
			timeout_secs: 30,
		};
		let write = |path: &Path, alias: &str| {
			HostStore::default()
				.upsert(path, Str::new(alias), host(alias))
				.expect("write host file");
		};
		write(&paths.user, "user-host");
		let outside = temp.path().join("outside.toml");
		write(&outside, "leaked");
		let layered = |paths: &HostPaths| {
			HostStore::load_layered(paths, WorkspaceTrust::Trusted)
				.expect("a refused project file never fails the load")
				.aliases()
		};

		symlink(&outside, &paths.project).expect("outside link");
		assert_eq!(layered(&paths), vec![sf!("user-host")], "an outside symlink is not read");
		fs::remove_file(&paths.project).expect("remove link");

		write(&project_root.join("shared.toml"), "inside");
		symlink("../shared.toml", &paths.project).expect("inside link");
		assert_eq!(layered(&paths), vec![sf!("inside"), sf!("user-host")]);
		fs::remove_file(&paths.project).expect("remove link");

		fs::write(&paths.project, vec![b'#'; usize::try_from(HOSTS_FILE_LIMIT).unwrap() + 1])
			.expect("oversize file");
		assert_eq!(layered(&paths), vec![sf!("user-host")], "an oversize file is not read");
		fs::remove_file(&paths.project).expect("remove file");

		assert!(
			Command::new("mkfifo")
				.arg(&paths.project)
				.status()
				.expect("mkfifo")
				.success()
		);
		let (sender, receiver) = mpsc::channel();
		thread::spawn(move || {
			let _ = sender.send(layered(&paths));
		});
		let aliases = receiver
			.recv_timeout(Duration::from_secs(10))
			.expect("a FIFO must be refused, not read");
		assert_eq!(aliases, vec![sf!("user-host")]);
	}

	/// A project writer never writes through a `.omp` (or `hosts.toml`)
	/// that links outside the repository, while the user scope may.
	#[cfg(unix)]
	#[test]
	fn project_host_writer_refuses_symlinked_parent_or_target() {
		use std::os::unix::fs::symlink;

		let temp = tempfile::tempdir().expect("tempdir");
		let project_root = temp.path().join("project");
		let outside = temp.path().join("outside");
		fs::create_dir_all(project_root.join(".git")).expect("repository marker");
		fs::create_dir_all(&outside).expect("outside directory");
		symlink(&outside, project_root.join(".omp")).expect("outside .omp link");
		let paths = HostPaths::new(&temp.path().join("o2"), &project_root);
		let host = HostConfig {
			address:      sf!("localhost"),
			port:         22,
			user:         sf!("user"),
			host_key:     sf!("SHA256:test"),
			auth:         AuthPolicy::Agent,
			timeout_secs: 30,
		};
		let refusal = |error: SshError| match error {
			SshError::File(error) => error.refusal(),
			other => panic!("expected a refused project file, got {other:?}"),
		};

		let store = HostStore::load(&paths.project, Containment::Within(&paths.root))
			.expect("an absent file loads empty");
		let error = store
			.upsert(&paths.project, sf!("build"), host.clone())
			.expect_err("a symlinked parent is refused");
		assert_eq!(refusal(error), Some(Refusal::OutsideRoot));
		assert!(
			fs::read_dir(&outside)
				.expect("outside listing")
				.next()
				.is_none(),
			"nothing was written outside the repository"
		);

		// A target link that stays inside the repository still reads, but the
		// writer replaces nothing through it.
		fs::remove_file(project_root.join(".omp")).expect("remove .omp link");
		fs::create_dir(project_root.join(".omp")).expect("real .omp");
		let shared = project_root.join("shared.toml");
		fs::write(&shared, "").expect("shared host file");
		symlink("../shared.toml", &paths.project).expect("target link");
		let store = HostStore::load(&paths.project, Containment::Within(&paths.root))
			.expect("an inside link reads");
		let error = store
			.upsert(&paths.project, sf!("build"), host.clone())
			.expect_err("a symlinked target is refused");
		assert_eq!(refusal(error), Some(Refusal::Symlink));
		assert_eq!(fs::read_to_string(&shared).expect("shared"), "");

		// The user's own file may live behind a link.
		let user_root = temp.path().join("o2");
		symlink(&outside, &user_root).expect("user root link");
		HostStore::load(&paths.user, Containment::Unconfined)
			.expect("user store")
			.upsert(&paths.user, sf!("build"), host)
			.expect("a user file is written through its owner's link");
		assert!(outside.join("hosts.toml").is_file());
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn streamlocal_forward_round_trips_through_the_ssh_host() {
		use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
		let scratch = tempfile::tempdir().expect("scratch directory");
		let remote = scratch.path().join("remote.sock");
		let upstream = tokio::net::UnixListener::bind(&remote).expect("remote socket");
		let echo = tokio::spawn(async move {
			let (peer, _) = upstream.accept().await.expect("accept");
			let (mut reader, mut writer) = tokio::io::split(peer);
			let _ = tokio::io::copy(&mut reader, &mut writer).await;
		});
		let host = crate::test_support::spawn()
			.await
			.expect("in-process ssh host");
		let service =
			crate::test_support::fixture_service(host.addr, scratch.path()).expect("fixture service");
		let local = scratch.path().join("local.sock");
		let forward = service
			.local_streamlocal_forward(
				crate::test_support::FIXTURE_ALIAS,
				&local,
				remote.to_str().expect("utf-8 path"),
			)
			.await
			.expect("streamlocal forward");
		let mut stream = tokio::net::UnixStream::connect(forward.path())
			.await
			.expect("local socket");
		stream
			.write_all(b"ping")
			.await
			.expect("write through the forward");
		let mut echoed = [0_u8; 4];
		stream.read_exact(&mut echoed).await.expect("read the echo");
		assert_eq!(&echoed, b"ping");
		drop(stream);
		forward.close().await.expect("forward closes");
		echo.abort();
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn local_streamlocal_forward_rejects_invalid_target_without_binding() {
		let scratch = tempfile::tempdir().expect("scratch directory");
		let socket = scratch.path().join("forward.sock");
		let service = SshService::new(HostStore::default());
		assert!(matches!(
			service
				.local_streamlocal_forward("missing", &socket, "")
				.await,
			Err(SshError::InvalidForwardTarget)
		));
		assert!(!socket.exists(), "an invalid target binds no local socket");
	}

	#[tokio::test]
	async fn local_forward_rejects_invalid_target_without_connecting() {
		let service = SshService::new(HostStore::default());
		assert!(matches!(
			service.local_forward("missing", 0, "", 0).await,
			Err(SshError::InvalidForwardTarget)
		));
	}
}
