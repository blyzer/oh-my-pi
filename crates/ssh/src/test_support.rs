//! In-process SSH host for tests.
//!
//! It accepts any publickey login and serves `direct-streamlocal@openssh.com`
//! channels by connecting to the Unix socket each channel names. Keys are
//! derived from fixed seeds at run time, so the repository stores no private
//! key material.

use std::{error::Error, future::Future, net::SocketAddr, path::Path, sync::Arc};

use omp_core::Str;
use russh::{
	Channel,
	keys::{
		HashAlg, PrivateKey, PublicKey,
		ssh_key::{
			LineEnding,
			private::{Ed25519Keypair, KeypairData},
		},
	},
	server::{self, Auth, ChannelOpenHandle, Msg, Session},
};
use tokio::{
	io::copy_bidirectional,
	net::{TcpListener, UnixStream},
	task::JoinHandle,
};

use crate::{AuthPolicy, HostConfig, HostStore, SshService};

/// The alias [`fixture_service`] registers its host under.
pub const FIXTURE_ALIAS: &str = "fixture";

const FIXTURE_USER: &str = "test";
const SERVER_SEED: [u8; 32] = [0x5a; 32];
const CLIENT_SEED: [u8; 32] = [0xa5; 32];

type BoxError = Box<dyn Error + Send + Sync>;

fn seeded_key(seed: [u8; 32]) -> Result<PrivateKey, BoxError> {
	let pair = Ed25519Keypair::from_seed(&seed);
	Ok(PrivateKey::new(KeypairData::from(pair), "omp-ssh-test")?)
}

/// The fixture host key's SHA-256 fingerprint, in the form
/// `HostConfig::host_key` pins.
///
/// # Errors
/// Returns an error when the fixture key cannot be built.
pub fn host_fingerprint() -> Result<String, BoxError> {
	Ok(seeded_key(SERVER_SEED)?
		.public_key()
		.fingerprint(HashAlg::Sha256)
		.to_string())
}

/// Accepts every publickey and forwards stream-local channels to their sockets.
#[derive(Clone, Copy, Debug, Default)]
pub struct Forwarder;

impl server::Handler for Forwarder {
	type Error = russh::Error;

	fn auth_publickey(
		&mut self,
		_user: &str,
		_public_key: &PublicKey,
	) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
		std::future::ready(Ok(Auth::Accept))
	}

	async fn channel_open_direct_streamlocal(
		&mut self,
		channel: Channel<Msg>,
		socket_path: &str,
		reply: ChannelOpenHandle,
		_session: &mut Session,
	) -> Result<(), Self::Error> {
		let path = socket_path.to_owned();
		reply.accept().await;
		tokio::spawn(async move {
			let mut stream = channel.into_stream();
			if let Ok(mut upstream) = UnixStream::connect(&path).await {
				let _ = copy_bidirectional(&mut upstream, &mut stream).await;
			}
		});
		Ok(())
	}
}

/// A running in-process host. Dropping it stops the accept loop.
pub struct Served {
	/// Loopback address the host listens on.
	pub addr: SocketAddr,
	task:     JoinHandle<()>,
}

impl Drop for Served {
	fn drop(&mut self) {
		self.task.abort();
	}
}

/// Binds an ephemeral loopback port and serves forwarding SSH on it.
///
/// # Errors
/// Returns an error when the port cannot be bound or the host key cannot be
/// built.
pub async fn spawn() -> Result<Served, BoxError> {
	let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
	let addr = listener.local_addr()?;
	let mut config = server::Config::default();
	config.keys.push(seeded_key(SERVER_SEED)?);
	let config = Arc::new(config);
	let task = tokio::spawn(async move {
		while let Ok((stream, _)) = listener.accept().await {
			let config = Arc::clone(&config);
			tokio::spawn(async move {
				if let Ok(running) = server::run_stream(config, stream, Forwarder).await {
					let _ = running.await;
				}
			});
		}
	});
	Ok(Served { addr, task })
}

/// A service whose [`FIXTURE_ALIAS`] reaches `addr` as the fixture user.
///
/// The host is pinned to the fixture host key. The client key is written to
/// `dir` with owner-only permissions, because the configured-host authority
/// refuses keys that others can read.
///
/// # Errors
/// Returns an error when the key file cannot be written.
pub fn fixture_service(addr: SocketAddr, dir: &Path) -> Result<SshService, BoxError> {
	use std::os::unix::fs::PermissionsExt as _;

	let pem = seeded_key(CLIENT_SEED)?.to_openssh(LineEnding::LF)?;
	let key_path = dir.join("client_key");
	std::fs::write(&key_path, pem.as_bytes())?;
	std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;

	let store = HostStore::default();
	store
		.hosts
		.write()
		.insert(Str::new(FIXTURE_ALIAS), HostConfig {
			address:      Str::new("127.0.0.1"),
			port:         addr.port(),
			user:         Str::new(FIXTURE_USER),
			host_key:     Str::new(host_fingerprint()?.as_str()),
			auth:         AuthPolicy::Key { path: key_path },
			timeout_secs: 10,
		});
	Ok(SshService::new(store))
}
