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

use crate::error::EnvdError;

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
