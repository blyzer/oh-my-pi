//! Every name on the `config` device's allowlist is a declared setting with a
//! plain value kind and no credential marker (ADR 0058 D2). This test binary
//! links every declaration, so the lookup sees the production registry.

use omp_con::{Ctx, SetSource, Value, ValueKind, VarFlags};
use omp_tools::config_device::{ALLOWED, NAME_BARRIER_EXEMPT, WRITE_ALLOWED};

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
			!MARKERS.iter().any(|marker| name.contains(marker)) || NAME_BARRIER_EXEMPT.contains(name),
			"{name} carries a credential marker and is not exempt"
		);
	}
}

#[test]
fn cl_tools_expanded_is_the_only_write_allowlist_member_and_is_model_writable() {
	assert_eq!(WRITE_ALLOWED, ["cl_tools_expanded"]);
	assert!(!ALLOWED.contains(&"cl_tools_expanded"));
	let ctx = Ctx::new();
	let var = ctx
		.vars()
		.find(|var| var.name == "cl_tools_expanded")
		.expect("production cl_tools_expanded declaration is linked");
	assert_eq!(var.ty.kind, ValueKind::Bool);
	assert_eq!(var.default(), Value::Bool(false));
	assert!(
		var.flags
			.contains(VarFlags::SESSION.with(VarFlags::MODEL_WRITABLE))
	);
	assert!(!var.flags.contains(VarFlags::ARCHIVE));
}

#[test]
fn the_exempt_token_usage_bool_reads_its_value_through_the_production_device() {
	fn plain(text: &str) -> String {
		text.to_owned()
	}
	let ctx = Ctx::new();
	ctx.set_value("cl_display_show_token_usage", Value::Bool(true), SetSource::Code)
		.expect("set exempt bool");
	let report = omp_tools::config_device::render(&ctx, Some("cl_display_show_token_usage"), plain)
		.expect("read the exempt bool through the production allowlist");
	assert!(report.contains("value: true"), "report: {report}");
	assert!(report.contains("type: bool"), "report: {report}");
}

#[test]
fn no_allowlisted_name_is_in_the_endpoint_credential_or_command_namespace() {
	// Endpoints, URLs, environment, headers, credentials and command prefixes
	// are all `sv_` settings. The initial members are `ai_` and `cl_` only.
	for name in ALLOWED {
		assert!(!name.starts_with("sv_"), "{name} is in the sv_ namespace");
	}
}
