use std::{
	env, fs,
	path::{Path, PathBuf},
	time::Duration,
};

use omp_core::self_protect;
use tokio::time::{self, error::Elapsed};

/// How long the portal may take to identify omp. It answers without asking the
/// user, so only its start by the message bus takes time; this is the time the
/// bus itself allows for that. A shorter limit would turn one slow start into
/// a session without input, because the caller keeps the error.
const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(25);

/// Runs the first `calls` to the portal while it may inspect this process.
///
/// The portal identifies its caller through `/proc/<pid>` at the first call,
/// which reads the interface version, and remembers it for the connection. So
/// `calls` covers connecting and `CreateSession`; the later calls wait for the
/// user and must stay outside. Dropping `calls` at the timeout closes the
/// process again.
pub(super) async fn identified<T>(calls: impl Future<Output = T>) -> Result<T, Elapsed> {
	time::timeout(IDENTIFY_TIMEOUT, async {
		let _window = self_protect::allow_inspection();
		calls.await
	})
	.await
}

/// File name of the `RemoteDesktop` restore token that pre-#7884 builds wrote
/// (world-readable) during read-only `computer` calls. Nothing reads it after
/// #7884 dropped the restore-token path.
const ORPHANED_REMOTE_DESKTOP_TOKEN: &str = "remote-desktop-token";

/// Resolves the `omp` state directory (`$XDG_STATE_HOME/omp` or
/// `~/.local/state/omp`) that holds portal tokens.
fn omp_state_dir() -> Option<PathBuf> {
	let base = env::var_os("XDG_STATE_HOME")
		.map(PathBuf::from)
		.or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
	Some(base.join("omp"))
}

fn remove_token_in(dir: &Path) {
	let _ = fs::remove_file(dir.join(ORPHANED_REMOTE_DESKTOP_TOKEN));
}

/// Best-effort removal of the orphaned `RemoteDesktop` restore token left
/// behind by pre-#7884 builds. Runs on Wayland backend construction; a missing
/// file is success, so it is safe to call on every session.
pub(super) fn remove_orphaned_remote_desktop_token() {
	if let Some(dir) = omp_state_dir() {
		remove_token_in(&dir);
	}
}

#[cfg(feature = "wayland-pipewire")]
fn token_path(name: &str) -> Option<PathBuf> {
	Some(omp_state_dir()?.join(name))
}

#[cfg(feature = "wayland-pipewire")]
pub(super) fn read_token(name: &str) -> Option<String> {
	fs::read_to_string(token_path(name)?)
		.ok()
		.map(|token| token.trim().to_string())
		.filter(|token| !token.is_empty())
}

#[cfg(feature = "wayland-pipewire")]
pub(super) fn store_token(name: &str, token: Option<&str>) {
	let (Some(path), Some(token)) = (token_path(name), token) else {
		return;
	};
	let Some(parent) = path.parent() else {
		return;
	};
	if fs::create_dir_all(parent).is_ok() {
		let _ = fs::write(path, token);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The orphaned RemoteDesktop token written by pre-#7884 builds must be
	/// removed, and a second removal on the now-missing file must stay a no-op.
	#[test]
	fn removes_orphaned_remote_desktop_token() {
		let dir = env::temp_dir().join(format!("omp-token-test-{}", std::process::id()));
		fs::create_dir_all(&dir).expect("create token test dir");
		let token = dir.join(ORPHANED_REMOTE_DESKTOP_TOKEN);
		fs::write(&token, "cafef00d").expect("plant orphaned token");
		remove_token_in(&dir);
		assert!(!token.exists(), "orphaned token must be removed");
		remove_token_in(&dir);
		let _ = fs::remove_dir_all(&dir);
	}
}
