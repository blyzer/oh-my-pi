//! Mounts the read-only `config` device for the session that composes it (ADR
//! 0058 C1).
//!
//! The device mounts only when `dyn` is installed, the composition supplied a
//! settings context, and the composing session's own gate admits it:
//! `sv_config_device_enabled` on and `sv_task_recursion_depth` 0. A shared
//! environment daemon supplies no session gate, so it mounts nothing whatever
//! its own settings say. Registration adds a device, not a roster row, so it is
//! reached through `dyn` alone, and each shell's `dyn` applies the gate it was
//! opened under as well.

use std::sync::Arc;

use omp_con::Ctx;
use omp_core::sf;
use omp_proto::env::v1::SessionDeviceGate;
use omp_tool::{Claims, Precedence, Presentation, Registry, RegistryError};

use crate::device_gate::DeviceGate;

pub(super) fn mount_config_device(
	registry: &mut Registry,
	context: Option<&Arc<Ctx>>,
	dyn_installed: bool,
	gate: Option<&SessionDeviceGate>,
) -> Result<(), RegistryError> {
	let Some(context) = context else {
		return Ok(());
	};
	if !dyn_installed || !DeviceGate::from_wire(gate).admits(omp_tools::config_device::NAME) {
		return Ok(());
	}
	registry.register(
		omp_tools::config_device::tool(Arc::clone(context), redact_for_device),
		Presentation::Device,
		Claims { precedence: Precedence::ENHANCEMENT, claimant: sf!("omp/core"), replaces: None },
	)?;
	Ok(())
}

fn redact_for_device(text: &str) -> String {
	omp_observability::redact::redact_sensitive_credentials(text)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use omp_con::{ConType, Ctx, DynamicVarSpec, Value, VarFlags};
	use omp_core::{Str, sf};
	use omp_proto::env::v1::SessionDeviceGate;
	use omp_tool::Registry;

	use super::mount_config_device;

	fn mounted(registry: &Registry) -> bool {
		registry
			.devices()
			.any(|device| device.name.as_str() == omp_tools::config_device::NAME)
	}

	/// The gate a session sends: its convar and its recursion depth.
	fn gate(config_device_enabled: bool, recursion_depth: u32) -> SessionDeviceGate {
		SessionDeviceGate { config_device_enabled, recursion_depth, props: Default::default() }
	}

	/// Mounts under `gate` into a fresh registry with `dyn` installed and a
	/// settings context, and reports whether the device registered.
	fn mounts_under(gate: Option<&SessionDeviceGate>) -> bool {
		let ctx = Arc::new(Ctx::new());
		let mut registry = Registry::new();
		mount_config_device(&mut registry, Some(&ctx), true, gate).expect("mount");
		mounted(&registry)
	}

	#[test]
	fn a_gate_with_the_convar_off_mounts_nothing() {
		assert!(!mounts_under(Some(&gate(false, 0))));
	}

	#[test]
	fn a_top_level_gate_with_the_convar_on_mounts_the_device() {
		assert!(mounts_under(Some(&gate(true, 0))));
	}

	#[test]
	fn a_subagent_gate_mounts_nothing() {
		assert!(!mounts_under(Some(&gate(true, 1))));
	}

	#[test]
	fn an_absent_gate_mounts_nothing() {
		assert!(!mounts_under(None));
	}

	/// A shared daemon composes with no session gate, so its own convar, even
	/// when on, never mounts the device.
	#[test]
	fn a_daemon_context_alone_mounts_nothing() {
		let ctx = Arc::new(Ctx::new());
		omp_tools::settings::SV_CONFIG_DEVICE_ENABLED
			.set(&ctx, true)
			.expect("set convar");
		let mut registry = Registry::new();
		mount_config_device(&mut registry, Some(&ctx), true, None).expect("mount");
		assert!(!mounted(&registry));
	}

	#[test]
	fn without_dyn_or_context_nothing_mounts() {
		let ctx = Arc::new(Ctx::new());
		let on = gate(true, 0);
		let mut registry = Registry::new();
		mount_config_device(&mut registry, Some(&ctx), false, Some(&on)).expect("mount");
		mount_config_device(&mut registry, None, true, Some(&on)).expect("mount");
		assert!(!mounted(&registry));
	}

	#[test]
	fn the_mounted_config_device_is_list_only() {
		let ctx = context(true, 0);
		let mut registry = Registry::new();
		let context = Arc::clone(&ctx);
		mount_config_device(&mut registry, Some(&context), true, &ctx).expect("mount");
		assert!(registry.list_only("config").expect("config presentation"));
	}

	#[test]
	fn a_script_cannot_enable_the_convar() {
		let ctx = Arc::new(Ctx::new());
		omp_tools::settings::SV_CONFIG_DEVICE_ENABLED
			.set(&ctx, false)
			.expect("set convar");
		let refused =
			ctx.set_value("sv_config_device_enabled", Value::Bool(true), omp_con::SetSource::Script);
		assert!(refused.is_err(), "a script write was accepted");
		assert!(!omp_tools::settings::SV_CONFIG_DEVICE_ENABLED.get(&ctx));
	}

	#[test]
	fn the_production_redactor_masks_a_token_behind_an_allowed_name() {
		let token = concat!("gh", "p_", "abcdefghijklmnopqrstuvwxyz", "0123456789");
		let ctx = Arc::new(Ctx::new());
		omp_tools::settings::SV_CONFIG_DEVICE_ENABLED
			.set(&ctx, true)
			.expect("set convar");
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new("sv_test_preset"),
			desc:    sf!("test preset"),
			ty:      <Str as ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::Str(Str::new(token)),
			meta:    Arc::from([]),
		})
		.expect("register preset test variable");
		let report = omp_tools::config_device::render_with(
			&ctx,
			&["sv_test_preset"],
			Some("sv_test_preset"),
			super::redact_for_device,
		)
		.expect("read allowed name");
		assert!(!report.contains("abcdefghijklmnopqrstuvwxyz0123456789"), "report: {report}");
	}

	#[test]
	fn the_production_allowlist_refuses_a_real_setting() {
		let ctx = Arc::new(Ctx::new());
		omp_tools::settings::SV_CONFIG_DEVICE_ENABLED
			.set(&ctx, true)
			.expect("set convar");
		assert_eq!(
			omp_tools::config_device::render(
				&ctx,
				Some("sv_config_device_enabled"),
				super::redact_for_device,
			),
			Err(omp_tools::config_device::Fault::Unknown {
				name: Str::new("sv_config_device_enabled"),
			})
		);
	}
}
