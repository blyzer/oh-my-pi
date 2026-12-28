//! The file mode creation mask of the process.

use std::sync::LazyLock;

/// The umask this process started with.
///
/// It belongs to all threads, and the system call that tells it also changes
/// it, so it is asked for once and nothing in the shell sets it. Linux tells it
/// in `/proc` without a change. macOS has no such place: there the call sets
/// the strictest mask for an instant, so that a file another thread creates
/// meanwhile is closed to others and never open to more.
#[must_use]
pub fn process_umask() -> u32 {
	static UMASK: LazyLock<u32> = LazyLock::new(read);
	*UMASK
}

#[cfg(unix)]
fn read() -> u32 {
	#[cfg(any(target_os = "linux", target_os = "android"))]
	if let Some(mask) = std::fs::read_to_string("/proc/self/status")
		.ok()
		.as_deref()
		.and_then(|status| status.lines().find_map(|line| line.strip_prefix("Umask:")))
		.and_then(|mask| u32::from_str_radix(mask.trim(), 8).ok())
	{
		return mask;
	}
	use nix::sys::stat::{Mode, umask};

	let mask = umask(Mode::from_bits_truncate(0o077));
	umask(mask);
	u32::from(mask.bits())
}

#[cfg(not(unix))]
const fn read() -> u32 {
	0o022
}
