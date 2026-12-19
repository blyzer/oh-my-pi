
//! Utility functions for the serve crate.
use std::time::{SystemTime, UNIX_EPOCH};

/// Get current time in milliseconds since UNIX_EPOCH.
pub fn now_ms() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.expect("system time should not go backwards")
		.as_millis() as u64
}
