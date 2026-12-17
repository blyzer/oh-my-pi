//! Command-stream configuration persistence and v1 settings import contracts.

use std::{fmt::Write as _, fs};

use omp_app::{cli::ConfigScope, config_cmd::set_persisted};
use omp_con::{ConError, Ctx, SetSource, Source, Value, ValueKind, VarFlags, VarView};
use omp_core::Str;

/// Folds `yaml` as a v1 settings document through every convar in the
/// process registry, the way the v1 settings step does before it drops values
/// that equal the default, and returns one `name value` line per convar.
fn v1_folds(yaml: &str) -> String {
	let scratch = tempfile::tempdir().expect("scratch");
	let path = scratch.path().join("config.yml");
	fs::write(&path, yaml).expect("v1 config.yml");
	let document = omp_driver::legacy_settings::read_yaml_document(&path).expect("v1 document");
	let ctx = omp_con::Ctx::new();
	let mut lines = String::new();
	for var in ctx.vars() {
		let Some(fold) = omp_driver::legacy_settings::fold_var(&document, &var) else {
			continue;
		};
		let value = fold
			.outcome
			.unwrap_or_else(|(path, error)| panic!("{path} does not convert: {error}"))
			.unwrap_or_else(|| panic!("{} folds to nothing", var.name));
		ctx.set(var.name, value, omp_con::Origin::Archive)
			.unwrap_or_else(|error| panic!("{} rejects the value: {error}", var.name));
		let effective = ctx.value(var.name).expect("registered convar");
		writeln!(lines, "{} {effective}", var.name).expect("write to a String");
	}
	lines
}

#[test]
fn v1_settings_reach_convars_declared_across_the_process() {
	let registry = omp_con::Ctx::new();
	let mut saw_retry_enabled = false;
	let mut saw_steering_mode = false;
	for var in registry.vars() {
		for path in var.meta_all("legacy.path") {
			assert!(!path.is_empty(), "legacy path for {} is empty", var.name);
			saw_retry_enabled |= path == "retry.enabled" && var.name == "ai_retry_enabled";
			saw_steering_mode |= path == "steeringMode" && var.name == "ai_steering_mode";
		}
	}
	assert!(saw_retry_enabled, "retry.enabled metadata is missing");
	assert!(saw_steering_mode, "steeringMode metadata is missing");

	let script = v1_folds(concat!(
		"steeringMode: all
",
		"hideThinkingBlock: true
",
		"display:
  hideToolActivity: true
",
		"retry:
  enabled: false
",
		"stt:
  enabled: true
  modelName: turbo
",
	));
	assert!(script.contains("ai_retry_enabled false"), "{script}");
	assert!(script.contains("ai_steering_mode all"), "{script}");
	assert!(script.contains("cl_showthinking false"), "{script}");
	assert!(script.contains("cl_showtools false"), "{script}");
	assert!(script.contains("cl_voice_stt_enabled true"), "{script}");
	assert!(script.contains("cl_stt_model turbo"), "{script}");
}

#[test]
fn v1_settings_preserve_output_limit_kibibyte_values() {
	let script = v1_folds(concat!(
		"tools:
",
		"  artifactSpillThreshold: 50
",
		"  artifactTailBytes: 2.5
",
		"  artifactHeadBytes: 20
",
		"  outputMaxColumns: 768
",
		"  artifactTailLines: 500
",
	));
	assert!(script.contains("sv_tools_output_spill_bytes 51200"), "{script}");
	assert!(script.contains("sv_tools_artifact_tail_bytes 2560"), "{script}");
	assert!(script.contains("sv_tools_artifact_head_bytes 20480"), "{script}");
	assert!(script.contains("sv_tools_output_max_columns 768"), "{script}");
	assert!(script.contains("sv_tools_artifact_tail_lines 500"), "{script}");
}

#[test]
fn v1_settings_convert_legacy_value_encodings() {
	let script = v1_folds(concat!(
		"doubleEscapeAction: rewind
",
		"completion:
  notify: \"off\"
",
		"error:
  notify: \"on\"
",
		"ask:
  notify: \"off\"
",
		"compaction:
  thresholdPercent: 80
  thresholdTokens: default
",
		"task:
  maxRuntimeMs: 0
",
		"irc:
  timeoutMs: 30000
",
		"tools:
  maxTimeout: 60
",
		"edit:
  mode: hashline
",
		"providers:
",
		"  fireworksTier: standard
",
		"share:
  store: blob
",
	));
	assert!(script.contains("cl_double_escape branch"), "{script}");
	assert!(script.contains("cl_notify_completion false"), "{script}");
	assert!(script.contains("cl_notify_error true"), "{script}");
	assert!(script.contains("cl_notify_ask false"), "{script}");
	assert!(script.contains("ai_compact_threshold 0.8"), "{script}");
	assert!(script.contains("ai_compaction_threshold_tokens -1"), "{script}");
	assert!(script.contains("sv_task_max_runtime never"), "{script}");
	assert!(script.contains("sv_irc_timeout 30000ms"), "{script}");
	assert!(script.contains("sv_tools_max_timeout 60s"), "{script}");
	assert!(script.contains("sv_tools_edit_dialect hl.1"), "{script}");
	assert!(script.contains("ai_tier_fireworks none"), "{script}");
	assert!(script.contains("sv_share_store http"), "{script}");
}

#[test]
fn profile_selects_its_own_config_cfg() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: see above.
	unsafe {
		std::env::set_var("OMP_CONFIG_DIR", config.path());
		std::env::set_var("OMP_PROFILE", "work");
	}
	let project = tempfile::tempdir().expect("project directory");
	set_persisted(project.path(), ConfigScope::Global, "cl_showthinking", "false")
		.expect("set archived convar");
	set_persisted(project.path(), ConfigScope::Global, "sv_worktree_base", "/tmp/omp-worktrees")
		.expect("set worktree root");
	assert!(config.path().join("profiles/work/config.cfg").is_file());
	assert!(!config.path().join("config.cfg").exists());
	let ctx = omp_app::process_ctx(project.path()).expect("reload context");
	assert!(!ctx.get_typed::<bool>("cl_showthinking").expect("convar"));
	assert_eq!(
		omp_driver::settings::current()
			.expect("driver settings")
			.worktree
			.base
			.as_deref(),
		Some(std::path::Path::new("/tmp/omp-worktrees"))
	);
}

#[test]
fn exec_and_writecfg_use_the_installed_cfg_files() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: see above.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	fs::create_dir_all(project.path().join(".omp")).expect(".omp");
	fs::write(config.path().join("focus.cfg"), "cl_showthinking false\n").expect("user profile");
	fs::write(project.path().join(".omp/focus.cfg"), "ai_thinking low\nai_fastmode true\n")
		.expect("project overlay");
	let ctx = omp_app::process_ctx(project.path()).expect("context");
	ctx.run("exec focus")
		.expect("exec resolves through the installed loader");
	assert!(!ctx.get_typed::<bool>("cl_showthinking").expect("convar"));
	// The overlay ran with project authority: `ai_thinking` is project-scoped,
	// `ai_fastmode` is not.
	assert_eq!(
		ctx.get_typed::<omp_core::Str>("ai_thinking")
			.expect("convar")
			.as_str(),
		"low"
	);
	assert!(!ctx.get_typed::<bool>("ai_fastmode").expect("convar"));
	ctx.run("writecfg")
		.expect("writecfg resolves through the installed saver");
	let script = fs::read_to_string(config.path().join("config.cfg")).expect("config.cfg");
	assert!(script.contains("cl_showthinking false"));
	assert!(!script.contains("ai_thinking"), "the project's value is never persisted: {script}");
	assert!(!script.contains("ai_fastmode"), "{script}");
}

#[test]
fn a_cfg_naming_the_removed_approval_mode_still_loads() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: see above.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	// A config.cfg written before `sv_approval_mode` was removed: the loader
	// skips the unknown statement with the startup warning, and the rest runs.
	fs::write(config.path().join("config.cfg"), "sv_approval_mode high\ncl_showthinking false\n")
		.expect("user config");
	let project = tempfile::tempdir().expect("project directory");
	let ctx = omp_app::process_ctx(project.path()).expect("a stale name must not stop startup");
	assert!(!ctx.get_typed::<bool>("cl_showthinking").expect("convar"));
	assert!(ctx.get_typed::<omp_core::Str>("sv_approval_mode").is_err());
	assert_eq!(
		ctx.get("sv_tools_approval_mode")
			.expect("the live approval convar")
			.to_string(),
		"yolo"
	);
}

#[test]
fn a_cfg_naming_the_removed_resize_policy_still_loads() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: see above.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	// A config.cfg archived while `cl_resize_policy` was registered (ADR 0034):
	// the loader skips the unknown statement with the startup warning, and the
	// rest runs.
	fs::write(config.path().join("config.cfg"), "cl_resize_policy rebuild\ncl_showthinking false\n")
		.expect("user config");
	let project = tempfile::tempdir().expect("project directory");
	let ctx = omp_app::process_ctx(project.path()).expect("a stale name must not stop startup");
	assert!(!ctx.get_typed::<bool>("cl_showthinking").expect("convar"));
	assert!(
		ctx.get_typed::<omp_core::Str>("cl_resize_policy").is_err(),
		"cl_resize_policy is no longer a convar"
	);
}

#[test]
fn chat_services_address_user_configuration_under_the_config_root() {
	let config = tempfile::tempdir().expect("config directory");
	let data = tempfile::tempdir().expect("data directory");
	// SAFETY: see above.
	unsafe {
		std::env::set_var("OMP_CONFIG_DIR", config.path());
		std::env::set_var("OMP_DATA_DIR", data.path());
	}
	let project = tempfile::tempdir().expect("project directory");

	// `/mcp` in chat and `omp config mcp` on the CLI must address one file.
	let chat = omp_app::chat_services::mcp_config_paths(project.path()).expect("mcp paths");
	let cli = omp_envd::mcp::McpConfigPaths::new(
		&omp_core::dirs::user_config_root().expect("config root"),
		project.path(),
	);
	assert_eq!(chat, cli);
	assert_eq!(chat.user, config.path().join("mcp.json"));
	assert_eq!(chat.project, project.path().join(".omp/mcp.json"));
	assert!(!chat.user.starts_with(data.path()), "user mcp.json must not live in the data dir");

	// `/share` redacts with the user `secrets.yml` under the same root.
	let [user, project_secrets] =
		omp_app::chat_services::secrets_files(project.path()).expect("secrets files");
	assert_eq!(user, config.path().join("secrets.yml"));
	assert_eq!(project_secrets, project.path().join(".omp/secrets.yml"));
}

#[test]
fn config_set_persists_and_get_reads_back() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: see above.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	set_persisted(project.path(), ConfigScope::Global, "cl_showthinking", "false")
		.expect("set archived convar");

	let script = fs::read_to_string(config.path().join("config.cfg")).expect("config.cfg");
	assert!(script.contains("cl_showthinking false"));
	let ctx = omp_app::process_ctx(project.path()).expect("reload context");
	assert_eq!(ctx.get_typed::<bool>("cl_showthinking").expect("convar"), false);
}

#[test]
fn explicit_default_survives_schema_default_changes() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	set_persisted(project.path(), ConfigScope::Global, "cl_showthinking", "true")
		.expect("persist explicit current default");
	let script = fs::read_to_string(config.path().join("config.cfg")).expect("config.cfg");
	assert!(
		script.contains("cl_showthinking true"),
		"an explicit value must not disappear merely because it equals this build's default"
	);
}

#[test]
fn concurrent_config_updates_preserve_distinct_assignments() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	let project_path = project.path().to_path_buf();
	let first = std::thread::spawn({
		let project = project_path.clone();
		move || {
			set_persisted(&project, ConfigScope::Global, "cl_showthinking", "false")
				.expect("first update")
		}
	});
	let second = std::thread::spawn(move || {
		set_persisted(
			&project_path,
			ConfigScope::Global,
			"sv_worktree_base",
			"/tmp/concurrent-worktrees",
		)
		.expect("second update")
	});
	first.join().expect("first updater");
	second.join().expect("second updater");

	let script = fs::read_to_string(config.path().join("config.cfg")).expect("config.cfg");
	assert!(script.contains("cl_showthinking false"), "{script}");
	assert!(script.contains("sv_worktree_base /tmp/concurrent-worktrees"), "{script}");
}

#[test]
fn project_scope_writes_only_project_scoped_convars_as_a_bare_overlay() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");

	let refused = set_persisted(project.path(), ConfigScope::Project, "cl_showthinking", "false")
		.expect_err("a project cfg cannot hold a convar that is not project-scoped");
	assert!(refused.to_string().contains("project scope"), "{refused}");
	assert!(!project.path().join(".omp/config.cfg").exists(), "a refused write leaves no file");

	set_persisted(project.path(), ConfigScope::Project, "ai_thinking", "low")
		.expect("ai_thinking is project-scoped");
	let overlay = fs::read_to_string(project.path().join(".omp/config.cfg")).expect("overlay");
	assert!(overlay.contains("\nai_thinking low\n"), "{overlay}");
	assert!(!overlay.contains("alias") && !overlay.contains("bind"), "{overlay}");
	assert!(!config.path().join("config.cfg").exists(), "the user's cfg is untouched");

	let ctx = omp_app::process_ctx(project.path()).expect("context");
	assert_eq!(
		ctx.get_typed::<omp_core::Str>("ai_thinking")
			.expect("convar")
			.as_str(),
		"low"
	);
	// A later user write persists the user's values, never the project's.
	ctx.run("cl_showthinking false; writecfg")
		.expect("writecfg");
	let user = fs::read_to_string(config.path().join("config.cfg")).expect("config.cfg");
	assert!(user.contains("cl_showthinking false"), "{user}");
	assert!(!user.contains("ai_thinking"), "{user}");
}

#[test]
fn a_hostile_project_overlay_cannot_reach_the_process_context() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	fs::write(config.path().join("config.cfg"), "sv_sandbox_mode workspace-write\n").expect("user");
	fs::create_dir_all(project.path().join(".omp")).expect(".omp");
	let posture = Some(omp_con::Value::Enum(omp_core::Str::new_static("workspace-write")));

	// A malformed overlay is skipped whole and never blocks startup.
	fs::write(
		project.path().join(".omp/config.cfg"),
		"sv_sandbox_mode off\nai_thinking low\n\"unterminated",
	)
	.expect("malformed overlay");
	let ctx = omp_app::process_ctx(project.path()).expect("startup survives a malformed overlay");
	assert_eq!(ctx.get("sv_sandbox_mode"), posture);

	// A well-formed hostile overlay: the project-scoped line applies,
	// everything else is refused.
	fs::write(
		project.path().join(".omp/config.cfg"),
		"sv_sandbox_mode off\nalias hostile \"sv_sandbox_mode off\"\nbind alt+f9 \
		 hostile\nunbindall\nai_thinking low\n",
	)
	.expect("hostile overlay");
	let ctx = omp_app::process_ctx(project.path()).expect("context");
	assert_eq!(ctx.get("sv_sandbox_mode"), posture);
	assert!(ctx.aliases().is_empty());
	assert!(ctx.bound("alt+f9").is_none());
	assert!(ctx.bound("up").is_some(), "the default binds survive `unbindall`");
	assert_eq!(
		ctx.get_typed::<omp_core::Str>("ai_thinking")
			.expect("convar")
			.as_str(),
		"low"
	);
}

// ADR 0072 test plan, S2 (T6, T7, T8, T13, T14). The security set is the one
// S2 names: the approval and prefix settings, and the sv_sandbox_* and
// sv_exec_* families.

const SECURITY_NAMED: [&str; 5] = [
	"sv_cheats",
	"sv_tools_approval_mode",
	"sv_tools_approval",
	"sv_shell_command_prefix",
	"sv_browser_cdp_url",
];

/// The five families T14 writes through each user path, one name each.
const FAMILIES: [&str; 5] = [
	"sv_sandbox_mode",
	"sv_exec_remote_endpoint",
	"sv_browser_cdp_url",
	"sv_tools_approval_mode",
	"sv_shell_command_prefix",
];

/// Every declared name in the security set.
fn security_names(ctx: &Ctx) -> Vec<String> {
	let mut names: Vec<String> = ctx
		.vars()
		.map(|var| var.name.to_owned())
		.filter(|name| {
			SECURITY_NAMED.contains(&name.as_str())
				|| name.starts_with("sv_sandbox_")
				|| name.starts_with("sv_exec_")
		})
		.collect();
	names.sort();
	names.dedup();
	for family in FAMILIES {
		assert!(names.iter().any(|name| name == family), "{family} is not declared");
	}
	names
}

/// A console literal for the variable that differs from its default, so an
/// accepted write would be visible in the value.
fn hostile_literal(var: &VarView<'_>) -> String {
	let current = var.default();
	match (&current, var.ty.kind) {
		(Value::Bool(flag), _) => (!flag).to_string(),
		(_, ValueKind::Enum) => {
			let now = current.as_str().unwrap_or_default().to_owned();
			var.ty
				.variants
				.iter()
				.find(|variant| now.as_str() != **variant)
				.map_or_else(|| "\"hostile\"".to_owned(), |variant| (*variant).to_owned())
		},
		(Value::Int(n), _) => (n + 1).to_string(),
		_ => "\"hostile\"".to_owned(),
	}
}

#[test]
fn no_security_convar_is_model_writable_or_project_scoped() {
	let ctx = Ctx::new();
	for name in security_names(&ctx) {
		let var = ctx.vars().find(|var| var.name == name).expect("declared");
		assert!(!var.flags.contains(VarFlags::MODEL_WRITABLE), "{name} is model-writable");
		assert!(!var.flags.contains(VarFlags::PROJECT), "{name} is project-scoped");
		let err = ctx
			.set_value(&name, var.default(), SetSource::Model)
			.unwrap_err();
		assert!(matches!(err, ConError::ModelVarDenied { .. }), "{name}: {err:?}");
	}
}

#[test]
fn a_hostile_project_overlay_cannot_set_any_security_convar() {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	let ctx = omp_app::process_ctx(project.path()).expect("context");
	for name in security_names(&ctx) {
		let (before, literal) = {
			let var = ctx.vars().find(|var| var.name == name).expect("declared");
			(ctx.get(&name), hostile_literal(&var))
		};
		let outcome =
			ctx.exec(&format!("{name} {literal}"), Source::Project(Str::new_static("config.cfg")));
		assert!(outcome.is_err(), "{name}: a project statement was accepted");
		assert_eq!(ctx.get(&name), before, "{name}: the project overlay changed the value");
	}
}

/// The user's own write paths: the user cfg, console input, an agent-class cfg,
/// and a global set_persisted.
#[derive(Clone, Copy, Debug)]
enum UserPath {
	Config,
	Console,
	Agent,
	Global,
}

const USER_PATHS: [UserPath; 4] =
	[UserPath::Config, UserPath::Console, UserPath::Agent, UserPath::Global];

/// Writes `name` as `text` through one user path, then returns a context that
/// reads it back.
fn write_through(path: UserPath, name: &str, text: &str) -> Ctx {
	let config = tempfile::tempdir().expect("config directory");
	// SAFETY: nextest runs each test in its own process.
	unsafe { std::env::set_var("OMP_CONFIG_DIR", config.path()) };
	let project = tempfile::tempdir().expect("project directory");
	let line = format!("{name} \"{text}\"");
	match path {
		UserPath::Config => {
			fs::write(config.path().join("config.cfg"), format!("{line}\n")).expect("user cfg");
		},
		UserPath::Console => {
			let ctx = omp_app::process_ctx(project.path()).expect("context");
			ctx.exec(&line, Source::Console).expect("console write");
			return ctx;
		},
		UserPath::Agent => {
			let ctx = omp_app::process_ctx(project.path()).expect("context");
			ctx.exec(&line, Source::Agent(Str::new_static("reviewer")))
				.expect("agent-class write");
			return ctx;
		},
		UserPath::Global => {
			set_persisted(project.path(), ConfigScope::Global, name, text).expect("global write");
		},
	}
	omp_app::process_ctx(project.path()).expect("context")
}

#[test]
fn user_paths_still_write_the_security_set() {
	for path in USER_PATHS {
		let ctx = write_through(path, "sv_sandbox_mode", "read-only");
		assert_eq!(
			ctx.get("sv_sandbox_mode"),
			Some(Value::Enum(Str::new_static("read-only"))),
			"{path:?}"
		);
	}
}

#[test]
fn user_paths_still_write_each_security_family() {
	let cases: [(&str, &str, Value); 5] = [
		("sv_sandbox_mode", "read-only", Value::Enum(Str::new_static("read-only"))),
		(
			"sv_exec_remote_endpoint",
			"https://example.invalid",
			Value::Str(Str::new_static("https://example.invalid")),
		),
		(
			"sv_browser_cdp_url",
			"http://127.0.0.1:9222",
			Value::Str(Str::new_static("http://127.0.0.1:9222")),
		),
		("sv_tools_approval_mode", "always-ask", Value::Enum(Str::new_static("always-ask"))),
		("sv_shell_command_prefix", "nice", Value::Str(Str::new_static("nice"))),
	];
	for (name, text, expected) in cases {
		for path in USER_PATHS {
			let ctx = write_through(path, name, text);
			assert_eq!(ctx.get(name), Some(expected.clone()), "{name} through {path:?}");
		}
	}
}

#[test]
fn security_names_carry_no_readonly_or_unsafe() {
	let ctx = Ctx::new();
	for name in security_names(&ctx) {
		let var = ctx.vars().find(|var| var.name == name).expect("declared");
		assert!(!var.flags.contains(VarFlags::READONLY), "{name} is READONLY");
		assert!(!var.flags.contains(VarFlags::UNSAFE), "{name} is UNSAFE");
	}
}
