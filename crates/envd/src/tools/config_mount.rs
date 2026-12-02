//! Mounts the read-only `config` device for the top-level session (ADR 0058
//! C1).
//!
//! The device mounts only when `dyn` is installed, `sv_config_device_enabled`
//! is on, `sv_task_recursion_depth` is 0 and the composition supplied a
//! settings context. It registers as a device only, so it adds no roster row
//! and is reached through `dyn` alone.

use std::sync::Arc;

use omp_con::Ctx;
use omp_core::sf;
use omp_tool::{Claims, Precedence, Presentation, Registry};

use crate::server::EnvdError;

pub(super) fn mount_config_device(
	registry: &mut Registry,
	context: Option<&Arc<Ctx>>,
	dyn_installed: bool,
	con: &Ctx,
) -> Result<(), EnvdError> {
	let Some(context) = context else {
		return Ok(());
	};
	if !dyn_installed || !omp_tools::settings::SV_CONFIG_DEVICE_ENABLED.get(con) || !top_level(con) {
		return Ok(());
	}
	registry.register(
		omp_tools::config_device::tool(Arc::clone(context), redact_for_device),
		Presentation::Device,
		Claims { precedence: Precedence::CORE, claimant: sf!("omp/core"), replaces: None },
	)?;
	Ok(())
}

/// Depth 0 is the top-level session; an unreadable depth fails closed.
fn top_level(con: &Ctx) -> bool {
	con.get_typed::<u32>("sv_task_recursion_depth")
		.is_ok_and(|depth| depth == 0)
}

fn redact_for_device(text: &str) -> String {
	omp_observability::redact::redact_sensitive_credentials(text)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use omp_con::{ConType, Ctx, DynamicVarSpec, Value, VarFlags};
	use omp_core::{Str, sf};
	use omp_tool::Registry;

	use super::mount_config_device;

	fn mounted(registry: &Registry) -> bool {
		registry
			.devices()
			.any(|device| device.name.as_str() == "config")
	}

	/// A context with the convar on and the recursion depth set to `depth`.
	/// The depth variable is declared by the driver; the test declares its
	/// type here so the mount's depth read is exercised.
	fn context(enabled: bool, depth: i64) -> Arc<Ctx> {
		let ctx = Arc::new(Ctx::new());
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new("sv_task_recursion_depth"),
			desc:    sf!("test depth"),
			ty:      <u32 as ConType>::SPEC,
			flags:   VarFlags::empty(),
			default: Value::Int(depth),
			meta:    Arc::from([]),
		})
		.expect("register depth test variable");
		omp_tools::settings::SV_CONFIG_DEVICE_ENABLED
			.set(&ctx, enabled)
			.expect("set convar");
		ctx
	}

	#[test]
	fn convar_off_mounts_nothing() {
		let ctx = context(false, 0);
		let mut registry = Registry::new();
		let context = Arc::clone(&ctx);
		mount_config_device(&mut registry, Some(&context), true, &ctx).expect("mount");
		assert!(!mounted(&registry));
	}

	#[test]
	fn convar_on_top_level_mounts_the_device() {
		let ctx = context(true, 0);
		let mut registry = Registry::new();
		let context = Arc::clone(&ctx);
		mount_config_device(&mut registry, Some(&context), true, &ctx).expect("mount");
		assert!(mounted(&registry));
	}

	#[test]
	fn subagent_depth_mounts_nothing() {
		let ctx = context(true, 1);
		let mut registry = Registry::new();
		let context = Arc::clone(&ctx);
		mount_config_device(&mut registry, Some(&context), true, &ctx).expect("mount");
		assert!(!mounted(&registry));
	}

	#[test]
	fn without_dyn_or_context_nothing_mounts() {
		let ctx = context(true, 0);
		let mut registry = Registry::new();
		let context = Arc::clone(&ctx);
		mount_config_device(&mut registry, Some(&context), false, &ctx).expect("mount");
		mount_config_device(&mut registry, None, true, &ctx).expect("mount");
		assert!(!mounted(&registry));
	}
}
