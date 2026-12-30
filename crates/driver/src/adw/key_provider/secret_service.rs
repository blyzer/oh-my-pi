//! The Linux Secret Service (`org.freedesktop.secrets`), as GNOME Keyring and
//! `KWallet` serve it on the D-Bus session bus of the user.
//!
//! It never opens a prompt. A run can be unattended, and a locked keyring that
//! nobody unlocks would stop it, so locked counts as refused.

use std::{collections::HashMap, thread, time::Duration};

use zbus::{
	blocking::{Connection, Proxy, connection::Builder},
	zvariant::{OwnedObjectPath, OwnedValue, Value},
};
use zeroize::Zeroizing;

use super::{SERVICE, Vault, VaultError};

const DESTINATION: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
/// The path that stands for "none" in this protocol.
const NONE: &str = "/";
/// A service that does not answer must not hold up a run.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Session, parameters, value and content type.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

pub struct SecretService;

impl Vault for SecretService {
	fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
		with_session(|session| session.read(name))
	}

	fn write(&self, name: &str, secret: &[u8]) -> Result<(), VaultError> {
		with_session(|session| session.write(name, secret))
	}
}

struct Session {
	connection: Connection,
	path:       OwnedObjectPath,
}

/// Runs `work` in a session of its own. The blocking D-Bus client drives a
/// runtime, which a thread of another runtime may not do, so a new thread
/// carries it.
fn with_session<T: Send>(
	work: impl FnOnce(&Session) -> Result<T, VaultError> + Send,
) -> Result<T, VaultError> {
	thread::scope(|scope| {
		scope
			.spawn(|| work(&Session::open().map_err(|_| VaultError::Unavailable)?))
			.join()
			.unwrap_or(Err(VaultError::Refused))
	})
}

impl Session {
	fn open() -> zbus::Result<Self> {
		let connection = Builder::session()?.method_timeout(TIMEOUT).build()?;
		// "plain": the secret crosses only the session bus, a local socket that
		// belongs to this user.
		let (_, path): (OwnedValue, OwnedObjectPath) =
			proxy(&connection, ROOT, "org.freedesktop.Secret.Service")?
				.call("OpenSession", &("plain", Value::from("")))?;
		Ok(Self { connection, path })
	}

	fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
		let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
			self.call(ROOT, "org.freedesktop.Secret.Service", "SearchItems", &(attributes(name),))?;
		let Some(item) = unlocked.first() else {
			return if locked.is_empty() {
				Ok(None)
			} else {
				Err(VaultError::Refused)
			};
		};
		let (_, _, value, _): Secret =
			self.call(item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(&self.path,))?;
		Ok(Some(Zeroizing::new(value)))
	}

	fn write(&self, name: &str, secret: &[u8]) -> Result<(), VaultError> {
		let collection: OwnedObjectPath =
			self.call(ROOT, "org.freedesktop.Secret.Service", "ReadAlias", &("default",))?;
		if collection.as_str() == NONE {
			return Err(VaultError::Unavailable);
		}
		let properties = HashMap::from([
			("org.freedesktop.Secret.Item.Label", Value::from(format!("omp evidence {name}"))),
			("org.freedesktop.Secret.Item.Attributes", Value::from(attributes(name))),
		]);
		let value = (&self.path, [0_u8; 0].as_slice(), secret, "application/octet-stream");
		let (item, _prompt): (OwnedObjectPath, OwnedObjectPath) = self.call(
			collection.as_str(),
			"org.freedesktop.Secret.Collection",
			"CreateItem",
			&(properties, value, true),
		)?;
		// Without an item the service wants a prompt first: it is locked.
		if item.as_str() == NONE {
			Err(VaultError::Refused)
		} else {
			Ok(())
		}
	}

	fn call<B, R>(
		&self,
		path: &str,
		interface: &str,
		method: &str,
		body: &B,
	) -> Result<R, VaultError>
	where
		B: serde::Serialize + zbus::zvariant::DynamicType,
		R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
	{
		proxy(&self.connection, path, interface)
			.and_then(|proxy| proxy.call(method, body))
			.map_err(|_| VaultError::Refused)
	}
}

fn proxy<'a>(
	connection: &Connection,
	path: &'a str,
	interface: &'a str,
) -> zbus::Result<Proxy<'a>> {
	Proxy::new(connection, DESTINATION, path, interface)
}

fn attributes(name: &str) -> HashMap<&str, &str> {
	HashMap::from([("service", SERVICE), ("entry", name)])
}
