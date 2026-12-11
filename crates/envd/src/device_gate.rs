//! The calling session's standing for session-scoped devices (ADR 0058 C1,
//! P0-1).
//!
//! An environment daemon is shared by sessions with different settings, so it
//! must not decide a session's device exposure from its own context. A client
//! carries its session's answer on the wire (`OpenSessionRequest.device_gate`),
//! and a composition that owns one session reads it from that session's own
//! context. A shell's `dyn` exposes a device only when the gate the shell was
//! opened under admits it, and an absent gate admits nothing (fail closed).

use omp_con::Ctx;
use omp_proto::env::v1::SessionDeviceGate;

/// Which session-scoped devices one shell's `dyn` may reach.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DeviceGate {
	/// The read-only `config` device: the session's convar is on and it is the
	/// top-level session.
	config: bool,
}

impl DeviceGate {
	/// Admits no session-scoped device.
	pub(crate) const CLOSED: Self = Self { config: false };

	/// Reads the gate a client sent. An absent gate is closed, so a client that
	/// predates the field reaches no session-scoped device.
	pub(crate) fn from_wire(gate: Option<&SessionDeviceGate>) -> Self {
		gate.map_or(Self::CLOSED, |gate| Self {
			config: gate.config_device_enabled && gate.recursion_depth == 0,
		})
	}

	/// Whether a shell opened under this gate may reach the device `name`.
	pub(crate) fn admits(self, name: &str) -> bool {
		name != omp_tools::config_device::NAME || self.config
	}

	/// One byte that changes whenever the admitted set changes, for keys that
	/// describe the listing a shell sees.
	pub(crate) const fn fingerprint(self) -> u8 {
		self.config as u8
	}
}

/// The gate `con` describes for the session that owns it: what its own shells
/// carry, and what its composition mounts its `config` device under.
#[must_use]
pub fn session_device_gate(con: &Ctx) -> SessionDeviceGate {
	SessionDeviceGate {
		config_device_enabled: omp_tools::settings::SV_CONFIG_DEVICE_ENABLED.get(con),
		recursion_depth:       omp_contract::vars::SV_TASK_RECURSION_DEPTH.get(con),
		props:                 Default::default(),
	}
}

#[cfg(test)]
mod tests {
	use super::{DeviceGate, SessionDeviceGate};

	fn gate(enabled: bool, depth: u32) -> SessionDeviceGate {
		SessionDeviceGate {
			config_device_enabled: enabled,
			recursion_depth:       depth,
			props:                 Default::default(),
		}
	}

	#[test]
	fn only_the_top_level_session_with_the_convar_admits_config() {
		assert!(DeviceGate::from_wire(Some(&gate(true, 0))).admits("config"));
		assert!(!DeviceGate::from_wire(Some(&gate(false, 0))).admits("config"));
		assert!(!DeviceGate::from_wire(Some(&gate(true, 1))).admits("config"));
		assert!(!DeviceGate::from_wire(None).admits("config"));
	}

	#[test]
	fn every_other_device_is_unaffected_by_the_gate() {
		assert!(DeviceGate::CLOSED.admits("eval"));
		assert!(DeviceGate::CLOSED.admits("reflect"));
	}

	#[test]
	fn an_absent_gate_is_closed() {
		assert_eq!(DeviceGate::from_wire(None), DeviceGate::CLOSED);
	}
}
