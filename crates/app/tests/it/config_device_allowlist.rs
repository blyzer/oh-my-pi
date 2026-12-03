//! Every name on the `config` device's allowlist is a declared setting with a
//! plain value kind and no credential marker (ADR 0058 D2). This test binary
//! links every declaration, so the lookup sees the production registry.

use omp_con::{Ctx, ValueKind};
use omp_tools::config_device::ALLOWED;

const MARKERS: [&str; 6] = ["credential", "secret", "token", "key", "password", "header"];

#[test]
fn every_allowlisted_name_is_a_declared_plain_setting() {
	let ctx = Ctx::new();
	for name in ALLOWED {
		let var = ctx
			.vars()
			.find(|var| var.name == *name)
			.unwrap_or_else(|| panic!("{name} is not a declared setting"));
		assert!(
			matches!(
				var.ty.kind,
				ValueKind::Bool
					| ValueKind::Int
					| ValueKind::Float
					| ValueKind::Str
					| ValueKind::Duration
					| ValueKind::Enum
			),
			"{name} has kind {:?}",
			var.ty.kind
		);
		assert!(
			!MARKERS.iter().any(|marker| name.contains(marker)),
			"{name} carries a credential marker"
		);
	}
}

#[test]
fn no_allowlisted_name_is_in_the_endpoint_credential_or_command_namespace() {
	// Endpoints, URLs, environment, headers, credentials and command prefixes
	// are all `sv_` settings. The initial members are `ai_` and `cl_` only.
	for name in ALLOWED {
		assert!(!name.starts_with("sv_"), "{name} is in the sv_ namespace");
	}
}
