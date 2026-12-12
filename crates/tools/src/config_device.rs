//! Read-only `config` device over the settings registry (ADR 0058 C1).
//!
//! Reads go through a default-deny allowlist, [`ALLOWED`], kept in this file.
//! `get` with no argument lists the namespaces of allowlisted settings; a
//! namespace lists its allowlisted settings; an allowlisted setting name
//! returns its value, type, default, source and description. A name that is
//! not on the allowlist fails with [`Fault::Unknown`], the same fault a name
//! that is not a setting gets, so a reply never shows whether a name exists.
//! Names containing `credential`, `secret`, `token`, `key`, `password` or
//! `header` still read as `<redacted>`, except the exact names in
//! [`NAME_BARRIER_EXEMPT`] while they hold a bool, and every rendered text
//! passes the caller's redactor. The device writes nothing.

use std::{collections::BTreeMap, fmt::Write as _, sync::Arc};

use async_stream::stream;
use futures::Stream;
use omp_con::{Ctx, Origin, Value, ValueKind, VarView};
use omp_core::{Str, sf};
use omp_tool::{
	Abort, ArgIssue, ArgIssueKind, CommitError, Constraint, Effects, Ev, IncomingParams, ParamError,
	Part, PromptCaps, Rev, Tool, ToolSpec, ToolTerminal,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The default-deny allowlist of settings the device reads.
///
/// Growth is by reviewed PR, one name at a time; each member is justified in
/// ADR 0058 D2. Every member is a plain enum, bool or short preset string, and
/// none names an endpoint, URL, environment entry, header, credential, command
/// prefix or extension-declared variable.
pub const ALLOWED: &[&str] = &[
	"ai_default_thinking",
	"cl_display_show_token_usage",
	"cl_display_show_turn_time",
	"cl_status_line_preset",
];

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
	/// The name is not an allowlisted setting or namespace. Also returned for a
	/// setting that exists but is not allowlisted, so the reply does not reveal
	/// whether the name exists.
	#[error("unknown console name `{name}`")]
	Unknown {
		/// The name as written.
		name: Str,
	},
	/// An allowlisted setting whose value or origin could not be read.
	#[error("setting `{name}` could not be read")]
	Unreadable {
		/// The setting name.
		name: Str,
	},
}

/// The `config` device.
pub struct ConfigDevice {
	spec:   ToolSpec,
	ctx:    Arc<Ctx>,
	redact: fn(&str) -> String,
}

/// The device's stable name, as `dyn` and the device catalog spell it.
pub const NAME: &str = "config";

/// Creates the `config` device over `ctx`. `redact` scrubs every rendered text.
pub fn tool(ctx: Arc<Ctx>, redact: fn(&str) -> String) -> ConfigDevice {
	ConfigDevice {
		spec: ToolSpec {
			name:            sf!("config"),
			rev:             Rev { family: Default::default(), n: 1 },
			description:     sf!(
				"Read-only view of the settings. Lists namespaces (name prefix before the first \
				 underscore), a namespace's settings, or one setting's value, type, default, source \
				 and description. Only allowlisted settings read; any other name fails as unknown."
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

	/// Listed but never invoked from Eval or through `InvokeTool` (ADR 0058
	/// C1 P1-5, owner option A).
	const LIST_ONLY: bool = true;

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

/// Renders the listing for `name`, or the namespaces when it is `None`, over
/// the [`ALLOWED`] allowlist.
pub fn render(ctx: &Ctx, name: Option<&str>, redact: fn(&str) -> String) -> Result<String, Fault> {
	render_with(ctx, ALLOWED, name, redact)
}

/// [`render`] over an explicit allowlist. Production reads use [`render`]; the
/// allowlist argument lets a test put a seeded value behind a name the
/// production allowlist does not contain.
pub fn render_with(
	ctx: &Ctx,
	allowed: &[&str],
	name: Option<&str>,
	redact: fn(&str) -> String,
) -> Result<String, Fault> {
	let listed = || ctx.vars().filter(|var| allowed.contains(&var.name));
	let Some(name) = name else {
		let mut namespaces: BTreeMap<&str, usize> = BTreeMap::new();
		for var in listed() {
			*namespaces.entry(namespace(var.name)).or_default() += 1;
		}
		let mut out = String::from("namespaces (name prefix before the first underscore):\n");
		for (namespace, count) in namespaces {
			let _ = writeln!(out, "  {namespace} ({count})");
		}
		return Ok(out);
	};
	if let Some(var) = listed().find(|var| var.name == name) {
		return setting_report(ctx, &var, redact);
	}
	let mut out = format!("settings in {name}:\n");
	let mut members = 0_usize;
	for var in listed().filter(|var| namespace(var.name) == name) {
		members += 1;
		let _ = writeln!(out, "  {}", var.name);
	}
	if members == 0 {
		return Err(Fault::Unknown { name: Str::new(name) });
	}
	Ok(out)
}

fn setting_report(
	ctx: &Ctx,
	var: &VarView<'_>,
	redact: fn(&str) -> String,
) -> Result<String, Fault> {
	let unreadable = || Fault::Unreadable { name: Str::new(var.name) };
	let value = ctx.value(var.name).map_err(|_| unreadable())?;
	let origin = ctx.value_origin(var.name).map_err(|_| unreadable())?;
	let kind: &'static str = var.ty.kind.into();
	let description = if is_sensitive(var.name, var.ty.kind) {
		REDACTED.to_owned()
	} else {
		redact(var.desc)
	};
	Ok(format!(
		"name: {}\ntype: {}\nvalue: {}\ndefault: {}\nsource: {}\ndescription: {}\n",
		var.name,
		kind,
		shown(var.name, &value, redact),
		shown(var.name, &var.default(), redact),
		origin_label(origin),
		description,
	))
}

/// The namespace of a setting: the name prefix before the first underscore.
fn namespace(name: &str) -> &str {
	name.split_once('_').map_or(name, |(prefix, _)| prefix)
}

/// The text a value is replaced with when it may not leave the device.
const REDACTED: &str = "<redacted>";

/// Exact names exempt from the name barrier while they are declared `bool`.
///
/// Owner decision 2026-12-12: `cl_display_show_token_usage` holds a boolean, so
/// the `token` in its name does not make its value a credential. Exact match
/// only: a near-miss name, or the same name declared with another kind, still
/// redacts.
pub const NAME_BARRIER_EXEMPT: &[&str] = &["cl_display_show_token_usage"];

/// Credential-like names; their values and descriptions never leave the device.
/// This is the second barrier behind the allowlist: an allowlisted name still
/// reads redacted when it carries one of these words.
///
/// The match ignores ASCII case even though `Ctx` folds registered names to
/// lowercase. That is deliberate: this barrier must not depend on how `omp-con`
/// folds names, so a name that reaches the device another way still redacts.
/// The exemption in [`NAME_BARRIER_EXEMPT`] applies only to a bool.
fn is_sensitive(name: &str, kind: ValueKind) -> bool {
	if matches!(kind, ValueKind::Bool) && NAME_BARRIER_EXEMPT.contains(&name) {
		return false;
	}
	const MARKERS: [&str; 6] = ["credential", "secret", "token", "key", "password", "header"];
	MARKERS
		.iter()
		.any(|marker| contains_ignore_ascii_case(name, marker))
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
	haystack
		.as_bytes()
		.windows(needle.len())
		.any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Whether a value of this kind may be shown at all. Exhaustive on purpose: a
/// new kind does not compile until it is classified, so it cannot reach a
/// reply unreviewed.
const fn kind_shown(kind: ValueKind) -> bool {
	match kind {
		ValueKind::Bool
		| ValueKind::Int
		| ValueKind::Float
		| ValueKind::Str
		| ValueKind::Duration
		| ValueKind::Enum => true,
		ValueKind::List | ValueKind::Kv => false,
	}
}

fn shown(name: &str, value: &Value, redact: fn(&str) -> String) -> String {
	if is_sensitive(name, value.kind()) || !kind_shown(value.kind()) {
		return REDACTED.to_owned();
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

	use omp_con::{Ctx, DynamicVarSpec, Kv, SetSource, Value, VarFlags};
	use omp_core::{Str, sf};

	use super::{Fault, render, render_with};

	const SECRET: &str = "hunter2-do-not-print";
	/// Token-shaped: a GitHub personal access token prefix and 36 characters.
	const TOKEN: &str = concat!("gh", "p_", "abcdefghijklmnopqrstuvwxyz", "0123456789");

	fn no_redact(text: &str) -> String {
		text.to_owned()
	}

	/// Stands in for the production redactor: masks the seeded token only.
	fn mask(text: &str) -> String {
		text.replace(TOKEN, "<masked>")
	}

	fn bool_var(ctx: &Ctx, name: &str) {
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new(name),
			desc:    sf!("Show per-turn token usage on assistant messages."),
			ty:      <bool as omp_con::ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::Bool(false),
			meta:    Arc::from([]),
		})
		.expect("register bool test variable");
	}

	fn str_var(ctx: &Ctx, name: &str, default: &str) {
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new(name),
			desc:    sf!("test variable"),
			ty:      <Str as omp_con::ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::Str(Str::new(default)),
			meta:    Arc::from([]),
		})
		.expect("register string test variable");
	}

	#[test]
	fn unlisted_names_are_refused_like_missing_ones() {
		let ctx = Ctx::new();
		for name in ["sv_exec_remote_endpoint", "sv_config_device_enabled", "no_such_setting"] {
			assert_eq!(
				render(&ctx, Some(name), no_redact),
				Err(Fault::Unknown { name: Str::new(name) }),
				"{name}"
			);
		}
	}

	#[test]
	fn namespaces_list_only_allowlisted_settings() {
		let ctx = Ctx::new();
		let namespaces = render(&ctx, None, no_redact).expect("list namespaces");
		assert!(!namespaces.contains("  sv ("), "namespaces: {namespaces}");
		assert_eq!(render(&ctx, Some("sv"), no_redact), Err(Fault::Unknown { name: Str::new("sv") }));
	}

	#[test]
	fn an_allowlisted_setting_reads_type_default_source_and_description() {
		let ctx = Ctx::new();
		str_var(&ctx, "sv_test_preset", "default");
		let report = render_with(&ctx, &["sv_test_preset"], Some("sv_test_preset"), no_redact)
			.expect("read allowlisted setting");
		assert!(report.contains("type: str"), "report: {report}");
		assert!(report.contains("source: default"), "report: {report}");
		assert!(report.contains("description: test variable"), "report: {report}");
	}

	#[test]
	fn a_name_outside_the_allowlist_is_refused_even_when_registered() {
		let ctx = Ctx::new();
		str_var(&ctx, "sv_test_preset", "default");
		assert_eq!(
			render_with(&ctx, &["sv_other"], Some("sv_test_preset"), no_redact),
			Err(Fault::Unknown { name: Str::new("sv_test_preset") })
		);
	}

	#[test]
	fn name_match_is_exact_and_case_sensitive() {
		let ctx = Ctx::new();
		str_var(&ctx, "sv_test_preset", "default");
		assert_eq!(
			render_with(&ctx, &["sv_test_preset"], Some("SV_TEST_PRESET"), no_redact),
			Err(Fault::Unknown { name: Str::new("SV_TEST_PRESET") })
		);
	}

	#[test]
	fn every_sensitive_marker_reads_redacted_even_when_allowlisted() {
		let names = [
			"sv_api_credential",
			"sv_api_secret",
			"sv_api_token",
			"sv_api_key",
			"sv_api_password",
			"sv_api_header",
			"sv_mixed_token",
		];
		let ctx = Ctx::new();
		for name in names {
			str_var(&ctx, name, SECRET);
		}
		for name in names {
			let report = render_with(&ctx, &names, Some(name), mask).expect("read");
			assert!(!report.contains(SECRET), "leaked through {name}: {report}");
			assert!(report.contains("value: <redacted>"), "{name}: {report}");
			assert!(report.contains("default: <redacted>"), "{name}: {report}");
		}
	}

	#[test]
	fn list_and_kv_values_read_redacted() {
		let ctx = Ctx::new();
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new("sv_test_list"),
			desc:    sf!("test list"),
			ty:      <Vec<Str> as omp_con::ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::List(vec![Value::Str(Str::new(SECRET))]),
			meta:    Arc::from([]),
		})
		.expect("register list test variable");
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new("sv_test_kv"),
			desc:    sf!("test kv"),
			ty:      <Kv as omp_con::ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::Kv(Kv(vec![(Str::new("k"), Value::Str(Str::new(SECRET)))])),
			meta:    Arc::from([]),
		})
		.expect("register kv test variable");
		let allowed = ["sv_test_list", "sv_test_kv"];
		for name in allowed {
			let report = render_with(&ctx, &allowed, Some(name), no_redact).expect("read");
			assert!(!report.contains(SECRET), "leaked through {name}: {report}");
			assert!(report.contains("value: <redacted>"), "{name}: {report}");
		}
	}

	#[test]
	fn the_redactor_is_applied_to_an_allowlisted_value() {
		let ctx = Ctx::new();
		str_var(&ctx, "sv_test_preset", TOKEN);
		let report =
			render_with(&ctx, &["sv_test_preset"], Some("sv_test_preset"), mask).expect("read");
		assert!(!report.contains(TOKEN), "report: {report}");
		assert!(report.contains("<masked>"), "report: {report}");
	}

	#[test]
	fn a_sensitive_name_does_not_leak_through_its_description() {
		let ctx = Ctx::new();
		ctx.register_dynamic_var(DynamicVarSpec {
			name:    Str::new("sv_test_token"),
			desc:    Str::new(SECRET),
			ty:      <Str as omp_con::ConType>::SPEC,
			flags:   VarFlags::NONE,
			default: Value::Str(Str::new(SECRET)),
			meta:    Arc::from([]),
		})
		.expect("register token test variable");
		let report =
			render_with(&ctx, &["sv_test_token"], Some("sv_test_token"), no_redact).expect("read");
		assert!(!report.contains(SECRET), "report: {report}");
	}

	#[test]
	fn the_exempt_bool_reads_its_value_type_default_and_description() {
		let ctx = Ctx::new();
		bool_var(&ctx, "cl_display_show_token_usage");
		ctx.set_value("cl_display_show_token_usage", Value::Bool(true), SetSource::Code)
			.expect("set exempt bool");
		let report = render_with(
			&ctx,
			&["cl_display_show_token_usage"],
			Some("cl_display_show_token_usage"),
			no_redact,
		)
		.expect("read exempt bool");
		assert!(report.contains("type: bool"), "report: {report}");
		assert!(report.contains("value: true"), "report: {report}");
		assert!(report.contains("default: false"), "report: {report}");
		assert!(report.contains("description: Show per-turn token usage"), "report: {report}");
	}

	#[test]
	fn the_exemption_is_exact_and_bool_only() {
		let near = Ctx::new();
		bool_var(&near, "sv_token_flag");
		near
			.set_value("sv_token_flag", Value::Bool(true), SetSource::Code)
			.expect("set near-miss bool");
		let report = render_with(&near, &["sv_token_flag"], Some("sv_token_flag"), no_redact)
			.expect("read near-miss");
		assert!(report.contains("value: <redacted>"), "report: {report}");

		let typed = Ctx::new();
		str_var(&typed, "cl_display_show_token_usage", SECRET);
		let report = render_with(
			&typed,
			&["cl_display_show_token_usage"],
			Some("cl_display_show_token_usage"),
			no_redact,
		)
		.expect("read same name as str");
		assert!(!report.contains(SECRET), "report: {report}");
		assert!(report.contains("value: <redacted>"), "report: {report}");
	}
}
