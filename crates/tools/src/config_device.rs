//! Read-only `config` device over the settings registry (ADR 0058 C1).
//!
//! `get` with no argument lists the namespaces. Settings are grouped by the
//! name prefix before the first underscore (`sv_`, `cl_`, `ai_`, ...); a
//! namespace name lists its settings; a setting name returns its value, type,
//! default, source and description. A name containing `credential`,
//! `secret`, `token`, `key`, `password` or `header` reads as `<redacted>`,
//! and every other rendered text also passes the caller's redactor. Any name
//! that is neither a setting nor a namespace fails with [`Fault::Unknown`].
//! The device writes nothing.

use std::{collections::BTreeMap, fmt::Write as _, sync::Arc};

use async_stream::stream;
use futures::Stream;
use omp_con::{Ctx, Origin, Value, VarView};
use omp_core::{Str, sf};
use omp_tool::{
	Abort, ArgIssue, ArgIssueKind, CommitError, Constraint, Effects, Ev, IncomingParams, ParamError,
	Part, PromptCaps, Rev, Tool, ToolSpec, ToolTerminal,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Arguments accepted by `config@1`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
	/// A namespace or a setting name. Omitted lists the namespaces.
	#[serde(default)]
	pub name: Option<Str>,
}

/// Rendered settings text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Payload {
	/// The listing or setting report.
	pub text: Str,
}

/// Read-only device has no progress updates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Update {}

/// A typed read failure.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, thiserror::Error)]
pub enum Fault {
	/// The name is neither a setting nor a namespace.
	#[error("unknown console name `{name}`")]
	Unknown {
		/// The name as written.
		name: Str,
	},
}

/// The `config` device.
pub struct ConfigDevice {
	spec:   ToolSpec,
	ctx:    Arc<Ctx>,
	redact: fn(&str) -> String,
}

/// Creates the `config` device over `ctx`. `redact` scrubs every rendered text.
pub fn tool(ctx: Arc<Ctx>, redact: fn(&str) -> String) -> ConfigDevice {
	ConfigDevice {
		spec: ToolSpec {
			name:            sf!("config"),
			rev:             Rev { family: Default::default(), n: 1 },
			description:     sf!(
				"Read-only view of the settings. Lists namespaces (name prefix before the first \
				 underscore), a namespace's settings, or one setting's value, type, default, source \
				 and description. Credential-like values are redacted; unknown names fail."
			),
			schema:          omp_tool::schema::<Params>(),
			constraint:      Constraint::Schema {
				priority:       100,
				on_unsupported: omp_tool::Fallback::Unspecified,
			},
			effects:         Effects::unknown(),
			confinement:     omp_tool::Confinement::Host,
			projection_code: omp_tool::native_projection_code(
				env!("CARGO_PKG_NAME"),
				env!("CARGO_PKG_VERSION"),
				include_bytes!("config_device.rs"),
			)
			.into(),
		},
		ctx,
		redact,
	}
}

impl Tool for ConfigDevice {
	type Fault = Fault;
	type Params = Params;
	type Payload = Payload;
	type Update = Update;

	fn spec(&self) -> &ToolSpec {
		&self.spec
	}

	fn call<'c>(
		&'c self,
		mut incoming: IncomingParams<'c>,
	) -> impl Stream<Item = Ev<Update, Payload, Fault>> + Send + 'c {
		stream! {
			let params = match incoming.whole::<Params>().await {
				Ok(value) => value,
				Err(error) => { yield param_event(error); return; }
			};
			let result = render(&self.ctx, params.name.as_ref().map(Str::as_str), self.redact)
				.map(|text| Payload { text: Str::new(text) });
			if let Err(error) = incoming.interruptable().committed().await { yield commit_event(error); return; }
			yield Ev::Done(ToolTerminal::Done { result, useless: false });
		}
	}

	fn prompt(&self, view: Result<&Payload, &Fault>, _: &PromptCaps) -> Vec<Part> {
		vec![Part::Text {
			text: match view {
				Ok(payload) => payload.text.clone(),
				Err(fault) => Str::new(fault.to_string()),
			},
		}]
	}
}

/// Renders the listing for `name`, or the namespaces when it is `None`.
pub(crate) fn render(
	ctx: &Ctx,
	name: Option<&str>,
	redact: fn(&str) -> String,
) -> Result<String, Fault> {
	let vars: Vec<VarView<'_>> = ctx.vars().collect();
	let Some(name) = name else {
		let mut namespaces: BTreeMap<&str, usize> = BTreeMap::new();
		for var in &vars {
			*namespaces.entry(namespace(var.name)).or_default() += 1;
		}
		let mut out = String::from("namespaces (name prefix before the first underscore):\n");
		for (namespace, count) in namespaces {
			let _ = writeln!(out, "  {namespace} ({count})");
		}
		return Ok(out);
	};
	if let Some(var) = vars.iter().find(|var| var.name == name) {
		return Ok(setting_report(ctx, var, redact));
	}
	let members: Vec<&VarView<'_>> = vars
		.iter()
		.filter(|var| namespace(var.name) == name)
		.collect();
	if members.is_empty() {
		return Err(Fault::Unknown { name: Str::new(name) });
	}
	let mut out = format!("settings in {name}:\n");
	for var in members {
		let _ = writeln!(out, "  {}", var.name);
	}
	Ok(out)
}

fn setting_report(ctx: &Ctx, var: &VarView<'_>, redact: fn(&str) -> String) -> String {
	let value = ctx
		.value(var.name)
		.map_or_else(|_| "unavailable".to_owned(), |value| shown(var.name, &value, redact));
	let default = shown(var.name, &var.default(), redact);
	let source = ctx.value_origin(var.name).map_or("unknown", origin_label);
	let description = redact(var.desc);
	format!(
		"name: {}\ntype: {}\nvalue: {}\ndefault: {}\nsource: {}\ndescription: {}\n",
		var.name,
		format!("{:?}", var.ty.kind).to_lowercase(),
		value,
		default,
		source,
		description,
	)
}

/// The namespace of a setting: the name prefix before the first underscore.
fn namespace(name: &str) -> &str {
	name.split_once('_').map_or(name, |(prefix, _)| prefix)
}

/// Credential-like names; their values never leave the device.
fn is_sensitive(name: &str) -> bool {
	const MARKERS: [&str; 6] = ["credential", "secret", "token", "key", "password", "header"];
	let lower = name.to_ascii_lowercase();
	MARKERS.iter().any(|marker| lower.contains(marker))
}

fn shown(name: &str, value: &Value, redact: fn(&str) -> String) -> String {
	if is_sensitive(name) {
		return "<redacted>".to_owned();
	}
	redact(&value.to_string())
}

fn origin_label(origin: Origin) -> &'static str {
	match origin {
		Origin::Default => "default",
		Origin::Archive => "archive",
		Origin::Project => "project",
		Origin::Inherited => "inherited",
		Origin::Class => "class",
		Origin::Session => "session",
		Origin::Script(_) => "script",
		Origin::Engagement(_) => "engagement",
		Origin::Host => "host",
	}
}

fn param_event(error: ParamError) -> Ev<Update, Payload, Fault> {
	match error {
		ParamError::Args(issue) => Ev::Args(*issue),
		ParamError::Interrupted(interrupt) => {
			Ev::Aborted(Abort::Interrupted { reason: interrupt.reason })
		},
		ParamError::Protocol { violation: message } => Ev::Args(protocol_issue(message)),
	}
}

fn commit_event(error: CommitError) -> Ev<Update, Payload, Fault> {
	match error {
		CommitError::Aborted => Ev::Aborted(Abort::InputDropped),
		CommitError::Interrupted(interrupt) => {
			Ev::Aborted(Abort::Interrupted { reason: interrupt.reason })
		},
		CommitError::Protocol { violation: message } => Ev::Args(protocol_issue(message)),
	}
}

fn protocol_issue(message: Str) -> ArgIssue {
	ArgIssue {
		path:     Vec::new(),
		expected: sf!("one committed JSON argument object"),
		kind:     ArgIssueKind::Protocol,
		example:  Some(sf!(r#"{{"name":"sv_config_device_enabled"}}"#)),
		found:    Some(message),
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use omp_con::{Ctx, DynamicVarSpec, Value, VarFlags};
	use omp_core::{Str, sf};

	use super::{Fault, render};

	const SECRET: &str = "hunter2-do-not-print";

	fn no_redact(text: &str) -> String {
		text.to_owned()
	}

	fn ctx_with_credentials() -> Arc<Ctx> {
		let ctx = Arc::new(Ctx::new());
		for name in
			["sv_exec_remote_credential", "sv_exec_remote_credential_header", "sv_test_api_token"]
		{
			ctx.register_dynamic_var(DynamicVarSpec {
				name:    Str::new(name),
				desc:    sf!("test credential"),
				ty:      <Str as omp_con::ConType>::SPEC,
				flags:   VarFlags::NONE,
				default: Value::Str(Str::new(SECRET)),
				meta:    Arc::from([]),
			})
			.expect("register credential test variable");
		}
		ctx
	}

	#[test]
	fn lists_namespaces_and_a_namespaces_settings() {
		let ctx = Ctx::new();
		let namespaces = render(&ctx, None, no_redact).expect("list namespaces");
		assert!(namespaces.contains("  sv ("), "namespaces: {namespaces}");
		let settings = render(&ctx, Some("sv"), no_redact).expect("list sv settings");
		assert!(settings.contains("sv_config_device_enabled"), "settings: {settings}");
	}

	#[test]
	fn reads_one_setting_with_its_default_source_and_description() {
		let ctx = Ctx::new();
		let report = render(&ctx, Some("sv_config_device_enabled"), no_redact).expect("read setting");
		assert!(report.contains("value: false"), "report: {report}");
		assert!(report.contains("default: false"), "report: {report}");
		assert!(report.contains("source: default"), "report: {report}");
	}

	#[test]
	fn unknown_name_fails_with_the_typed_fault() {
		let ctx = Ctx::new();
		assert_eq!(
			render(&ctx, Some("no_such_setting"), no_redact),
			Err(Fault::Unknown { name: Str::new("no_such_setting") })
		);
	}

	#[test]
	fn seeded_credential_never_appears_in_any_read() {
		let ctx = ctx_with_credentials();
		let listing = render(&ctx, None, no_redact).expect("list namespaces");
		assert!(!listing.contains(SECRET));
		for name in
			["sv_exec_remote_credential", "sv_exec_remote_credential_header", "sv_test_api_token"]
		{
			let report = render(&ctx, Some(name), no_redact).expect("read credential");
			assert!(!report.contains(SECRET), "leaked through {name}: {report}");
			assert!(report.contains("<redacted>"), "not redacted: {report}");
		}
		let sv = render(&ctx, Some("sv"), no_redact).expect("list sv");
		assert!(!sv.contains(SECRET));
	}

	#[test]
	fn remote_credential_and_header_read_as_redacted() {
		let ctx = ctx_with_credentials();
		for name in ["sv_exec_remote_credential", "sv_exec_remote_credential_header"] {
			let report = render(&ctx, Some(name), no_redact).expect("read");
			assert!(report.contains("value: <redacted>"), "{name}: {report}");
			assert!(report.contains("default: <redacted>"), "{name}: {report}");
		}
	}
}
