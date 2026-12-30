//! Interactive terminal and native hosts for the journal-first agent kernel.

use std::{
	env, fs,
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use miette::{IntoDiagnostic as _, miette};
use omp_catalog::{settings::ModelSettings, snapshot::Catalog};
use omp_core::{SecretString, Str};
use omp_driver::{
	discovery::{prompts::PromptTemplates, roles},
	headless::kernel::KernelOptions,
	workspace_trust::WorkspaceTrustSource,
};
use omp_ext::{
	trust::GrantDuration,
	workspace_trust::{TrustDecision, WorkspaceTrust},
};
use zeroize::Zeroize;

use crate::cli::{ChatArgs, InvocationExtensionMode, LaunchExtensions, PromptArgs};

pub(crate) mod launch_input;
#[path = "chat_trust.rs"]
mod trust;

omp_con::var! {
	/// Model selector prewalk hands off to at the first edit (`--prewalk-into`);
	/// empty selects the `smol` role. Journaled with the session so a resumed
	/// prewalk keeps its target.
	pub static AI_PREWALK_MODEL = ai_prewalk_model: Str {
		default: Str::new_static(""),
		flags: session,
	};
}

/// Default model role for prewalk and `--plan-yolo-into`.
const SMOL_ROLE: &str = "@smol";
/// Sandbox root allow-lists `--add-dir` extends (envd `exec_settings`).
const SANDBOX_READABLE_ROOTS: &str = "sv_sandbox_readable_roots";
const SANDBOX_WRITABLE_ROOTS: &str = "sv_sandbox_writable_roots";

/// Waits for the first process-termination signal the session owner can
/// journal before teardown.
#[cfg(unix)]
pub(crate) async fn process_signal() -> std::io::Result<omp_session::ExitSignal> {
	use tokio::signal::unix::{SignalKind, signal};

	let mut interrupt = signal(SignalKind::interrupt())?;
	let mut terminate = signal(SignalKind::terminate())?;
	let mut hangup = signal(SignalKind::hangup())?;
	let mut quit = signal(SignalKind::quit())?;
	tokio::select! {
		_ = interrupt.recv() => Ok(omp_session::ExitSignal::new("SIGINT", Some(libc::SIGINT))),
		_ = terminate.recv() => Ok(omp_session::ExitSignal::new("SIGTERM", Some(libc::SIGTERM))),
		_ = hangup.recv() => Ok(omp_session::ExitSignal::new("SIGHUP", Some(libc::SIGHUP))),
		_ = quit.recv() => Ok(omp_session::ExitSignal::new("SIGQUIT", Some(libc::SIGQUIT))),
	}
}

/// Waits for the first console interrupt the session owner can journal before
/// teardown.
#[cfg(windows)]
pub(crate) async fn process_signal() -> std::io::Result<omp_session::ExitSignal> {
	tokio::signal::ctrl_c().await?;
	Ok(omp_session::ExitSignal::new("CTRL_C", None))
}

/// No process signal integration is available on this target.
#[cfg(not(any(unix, windows)))]
pub(crate) async fn process_signal() -> std::io::Result<omp_session::ExitSignal> {
	std::future::pending().await
}

/// Initial surface selected by the command boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ChatStart {
	/// Open the transcript and composer immediately.
	Session,
	/// Open the session index before the transcript.
	///
	/// The journal-first host currently resolves `--continue`/`--resume` at the
	/// controller boundary, so this selection opens that resolved session.
	SessionIndex,
	/// Open the transcript, then join a collaboration room as a guest
	/// (`omp join`).
	Join {
		/// Compact or browser collaboration link.
		link: Str,
		/// Display name shown to the room's other participants.
		name: Option<Str>,
	},
}

/// Presentation selected for the interactive project-chat session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPresentation {
	/// Render through the inline terminal host.
	Terminal,
	/// Render through the native GPU window host.
	Gui,
}

/// Lowers application launch-extension controls into the driver composition
/// contract shared by chat, print, RPC, and ACP.
pub(crate) fn driver_extension_policy(
	launch: &LaunchExtensions,
) -> omp_driver::headless::kernel::LaunchExtensionPolicy {
	omp_driver::headless::kernel::LaunchExtensionPolicy {
		native_roots:      launch.native_roots.clone(),
		native_mode:       match launch.mode {
			InvocationExtensionMode::Merge => omp_driver::headless::kernel::NativeExtensionMode::Merge,
			InvocationExtensionMode::ExplicitOnly => {
				omp_driver::headless::kernel::NativeExtensionMode::ExplicitOnly
			},
			InvocationExtensionMode::Disabled => {
				omp_driver::headless::kernel::NativeExtensionMode::Disabled
			},
		},
		include_workspace: !launch.no_workspace,
		trusted:           launch.trusted.clone(),
		contributed:       launch.contributed.clone(),
		setting_overrides: launch.settings.clone(),
	}
}

/// Resolves the prompt flags once at the command boundary; the workspace's
/// own prompt files count only under `trust` `Trusted`.
pub(crate) fn prompt_overrides(
	project: &std::path::Path,
	home: &std::path::Path,
	args: &PromptArgs,
	trust: WorkspaceTrust,
) -> miette::Result<omp_driver::headless::kernel::PromptOverrides> {
	let slots = crate::spec::resolve_prompt_slots(
		project,
		home,
		args.custom_prompt.as_deref(),
		args.append_prompt.as_deref(),
		trust,
	)?;
	Ok(omp_driver::headless::kernel::PromptOverrides {
		custom_prompt:          slots.system,
		append_prompt:          slots.append,
		personality:            args.personality.clone(),
		include_model:          args.include_model_in_prompt,
		include_workstation:    args.include_workstation,
		include_workspace_tree: args.include_workspace_tree,
		render_mermaid:         args.render_mermaid,
		include_skills:         args.skills_enabled,
		null_prompt:            args.null_prompt,
		include_context_files:  true,
		include_rules:          true,
		additional_roots:       Vec::new(),
		auto_qa_guidance:       true,
	})
}

/// Process facts a launch resolves before lowering its arguments: the data
/// directory, the operator's home, and the catalog authority. Tests supply
/// scratch directories and the embedded catalog.
#[derive(Clone)]
pub(crate) struct LaunchEnv {
	pub data_dir:        PathBuf,
	pub home:            PathBuf,
	pub catalog:         Arc<Catalog>,
	pub workspace_trust: Option<omp_ext::workspace_trust::TrustDecision>,
}

impl LaunchEnv {
	/// Resolves the production environment: the project catalog snapshot, or
	/// the embedded one when inference runs behind a gateway.
	pub(crate) fn production(project: &Path, gateway: bool) -> miette::Result<Self> {
		let data_dir = omp_core::dirs::data_dir(None).into_diagnostic()?;
		let catalog = if gateway {
			Arc::new(Catalog::embedded().clone())
		} else {
			omp_driver::registry::production_catalog(&data_dir).map_err(|source| miette!(source))?
		};
		Ok(Self {
			data_dir,
			home: env::var_os("HOME").map_or_else(|| project.to_path_buf(), PathBuf::from),
			catalog,
			workspace_trust: None,
		})
	}
}

/// The catalog an interactive session presents: the composed kernel's live
/// publication (every discovery refresh), else (behind a gateway) the launch
/// snapshot.
fn session_catalog(
	kernel: &omp_agent::Kernel<omp_driver::headless::kernel::ComposedInference>,
	launch: &Arc<Catalog>,
) -> omp_driver::registry::LiveCatalog {
	kernel
		.inference()
		.live_catalog()
		.unwrap_or_else(|| omp_driver::registry::LiveCatalog::Fixed(Arc::clone(launch)))
}

/// One `--models` roster entry: the pattern it came from, the admitted model
/// key, and the pattern's explicit thinking suffix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopedModel {
	pub pattern:  Str,
	pub key:      Str,
	pub thinking: Option<Str>,
}

/// A resolved model hand-off target (`--plan-yolo-into`, `--prewalk-into`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HandoffTarget {
	pub model:    Str,
	pub thinking: Option<Str>,
}

/// Everything the chat, print, RPC, and ACP modes derive from [`ChatArgs`]
/// before the kernel is composed.
///
/// [`Launch::prepare`] destructures every parsed field exhaustively (no
/// `..`): a flag clap accepts is lowered into a convar, a [`KernelOptions`]
/// field, or a launch fact here, or the crate does not compile.
pub(crate) struct Launch {
	pub data_dir:                PathBuf,
	pub project:                 PathBuf,
	pub ctx:                     Arc<omp_con::Ctx>,
	pub catalog:                 Arc<Catalog>,
	/// Configured model policy after `--config` overlays.
	pub settings:                ModelSettings,
	/// `settings` narrowed to the `--models` roster; identical to `settings`
	/// without the flag.
	pub scoped:                  ModelSettings,
	pub roles:                   roles::LaunchRoles,
	/// Primary model selector handed to the kernel. When the launch follows
	/// the remembered default role, [`Self::compose`] replaces this
	/// pre-discovery guess with the model composition settled on.
	pub model:                   Str,
	/// Thinking annotation of the remembered default selector.
	pub default_thinking:        Option<Str>,
	/// A remembered default model the post-discovery catalog does not list;
	/// set by [`Self::compose`], which launched on a fallback instead.
	pub missing_default:         Option<Str>,
	/// Plugin servers and hooks whose command the operator has not approved;
	/// they do not run, and each launch mode names them once.
	pub blocked_plugin_commands: Vec<omp_ext::plugin_command::PluginCommandBlocked>,
	/// Hooks approved before a failure could block; named until recorded.
	pub hook_migration:          Option<omp_driver::plugin_commands::HookMigration>,
	/// `--models` roster in flag order; the interactive cycle when non-empty.
	pub scope:                   Vec<ScopedModel>,
	/// Reasoning level applied after the session opened: `--thinking`, else the
	/// first scoped pattern's explicit suffix on a fresh session.
	pub thinking:                Option<Str>,
	/// `--plan-mode` / `--plan-yolo`: engage the plan Director at launch.
	pub plan_mode:               bool,
	/// `--plan-yolo`: the target the plan Director hands off to on approval.
	pub plan_yolo:               Option<HandoffTarget>,
	/// Armed prewalk hand-off target; `None` when prewalk is off or disarmed.
	pub prewalk:                 Option<HandoffTarget>,
	pub sessions_dir:            Option<PathBuf>,
	/// The launch reopens an existing session.
	pub resuming:                bool,
	pub ephemeral:               bool,
	pub max_time:                Option<Duration>,
	/// Ordered positional launch messages and `@file` references.
	pub prompt:                  Vec<Str>,
	/// Prompt templates (`/name` slash commands): the discovered directories
	/// unless `--no-prompt-templates`, plus every `--prompt-template` path.
	pub templates:               Arc<PromptTemplates>,
	/// Discovered skill declarations shared with the kernel and slash console.
	pub skills:                  Arc<omp_driver::discovery::skills::ActiveSkills>,
	/// The named dark-appearance theme the interactive host paints with:
	/// `cl_theme_dark` resolved against `--theme` paths and the theme
	/// directories; `None` is the stock dark palette.
	pub theme:                   Option<Arc<omp_tui::JsonTheme>>,
	/// The independently persisted named light-appearance theme. An explicit
	/// `cl_theme`/`--use-theme` override fills both fields with the same fixed
	/// named theme.
	pub light_theme:             Option<Arc<omp_tui::JsonTheme>>,
	/// Every discovered named palette, retained for `/settings` runtime choices
	/// and observer-local preview.
	pub theme_catalog:           Arc<omp_tui::ThemeCatalog>,
	pub live_sessions:           Arc<omp_driver::sessions::SessionRegistry>,
	pub options:                 KernelOptions,
}

fn read_gateway_bearer(path: &Path) -> miette::Result<SecretString> {
	let mut contents = fs::read_to_string(path).map_err(|error| {
		miette!("could not read gateway bearer token file {}: {error}", path.display())
	})?;
	let token = contents.trim().to_owned();
	contents.zeroize();
	if token.is_empty() {
		return Err(miette!("gateway bearer token file {} is empty", path.display()));
	}
	Ok(SecretString::from(token))
}

impl Launch {
	/// Lowers every parsed launch argument onto its seam. Foreign-session
	/// imports (`--from-claude`/`--from-codex`) must already have rewritten the
	/// arguments into a `--resume`.
	pub(crate) async fn prepare(
		args: ChatArgs,
		ctx: Arc<omp_con::Ctx>,
		env: LaunchEnv,
	) -> miette::Result<Self> {
		Self::prepare_with_presentation(args, ctx, env, true).await
	}

	pub(crate) async fn prepare_headless(
		args: ChatArgs,
		ctx: Arc<omp_con::Ctx>,
		env: LaunchEnv,
	) -> miette::Result<Self> {
		Self::prepare_with_presentation(args, ctx, env, false).await
	}

	async fn prepare_with_presentation(
		args: ChatArgs,
		ctx: Arc<omp_con::Ctx>,
		env: LaunchEnv,
		presentation: bool,
	) -> miette::Result<Self> {
		let approval = args.effective_approval();
		let ChatArgs {
			// Resolved into `extension_launch` at the CLI boundary
			// (`cli.rs` dispatch) before any mode runs.
			extensions: _,
			model,
			provider,
			smol,
			slow,
			plan,
			models,
			provider_session,
			project,
			gateway,
			gateway_token_file,
			resume,
			continue_session,
			fork,
			from_claude,
			from_codex,
			no_session,
			session_dir,
			thinking,
			service_tier,
			// Folded into `approval` above (`--approval-mode` outranks `--yolo`).
			approval_mode: _,
			yolo: _,
			max_time,
			tools,
			no_tools,
			no_lsp,
			no_pty,
			plan_mode,
			plan_yolo,
			plan_yolo_into,
			prewalk,
			no_prewalk,
			prewalk_into,
			config,
			add_dir,
			skills,
			skill,
			no_skills,
			prompt_template,
			no_prompt_templates,
			theme,
			use_theme,
			no_context_files,
			no_rules,
			no_title,
			trust_workspace,
			advisor,
			api_key,
			prompt_cache_key,
			py_eval,
			envd_idle_timeout,
			hide_thinking,
			external_thinking,
			extension_launch,
			prompt_settings,
			prompt,
		} = args;
		let session_dir = session_dir.or_else(|| {
			env::var_os("OMP_CODING_AGENT_SESSION_DIR")
				.filter(|value| !value.is_empty())
				.map(PathBuf::from)
		});
		let no_pty = no_pty || env::var_os("OMP_NO_PTY").is_some_and(|value| value == "1");
		if from_claude || from_codex {
			return Err(miette!(
				"foreign session imports must be resolved before launch (interactive chat only)"
			));
		}
		let LaunchEnv { data_dir, home, catalog, workspace_trust } = env;
		let project = fs::canonicalize(&project).into_diagnostic()?;
		let environment_config = env::var_os("OMP_CONFIG_FILES")
			.filter(|value| !value.is_empty())
			.map(|value| env::split_paths(&value).collect::<Vec<_>>())
			.unwrap_or_default();
		for overlay in environment_config.iter().chain(&config) {
			let script = fs::read_to_string(overlay).into_diagnostic()?;
			ctx.exec(&script, omp_con::Source::Config(Str::new(overlay.to_string_lossy())))
				.into_diagnostic()?;
		}
		let add_dir = add_dir
			.iter()
			.map(|root| fs::canonicalize(root).into_diagnostic())
			.collect::<miette::Result<Vec<_>>>()?;
		apply_launch_convars(&ctx, &LaunchConvars {
			hide_thinking,
			service_tier,
			external_thinking,
			advisor,
			prewalk: if no_prewalk {
				Some(false)
			} else if prewalk || prewalk_into.is_some() {
				Some(true)
			} else {
				None
			},
			no_lsp,
			no_skills,
			skills: skills
				.as_ref()
				.map(|list| list.0.clone())
				.unwrap_or_default(),
			skill: &skill,
			use_theme,
			no_title,
			add_dir: &add_dir,
		})
		.into_diagnostic()?;
		let config_root = omp_core::dirs::profile_config_dir(&home).into_diagnostic()?;
		// The workspace's trust decision, evaluated once for the launch and
		// handed to composition, which never evaluates it again.
		// `--trust-workspace` fixes it for this invocation only; nothing is
		// recorded, so the next launch evaluates the grant file as usual. A
		// first-run overlay answer arrives already decided.
		let workspace_trust = if trust_workspace {
			TrustDecision::Trusted { duration: GrantDuration::Session }
		} else {
			workspace_trust
				.unwrap_or_else(|| omp_driver::workspace_trust::evaluate_workspace(&data_dir, &project))
		};
		// Installed marketplace plugins: resolved once per launch and shared
		// with the kernel; this is the one place their diagnostics surface.
		let claude_plugins = Arc::new(omp_ext::claude_plugin::ClaudePlugins::resolve(
			&data_dir,
			&project,
			omp_ext::claude_plugin::ClaudeCodeHome::detect().as_ref(),
			workspace_trust.trust(),
		));
		for diagnostic in &claude_plugins.diagnostics {
			tracing::warn!(
				error = diagnostic as &(dyn std::error::Error + 'static),
				"installed plugin not fully loaded"
			);
		}
		let blocked_plugin_commands = omp_driver::plugin_commands::blocked_launches(
			&claude_plugins,
			&omp_driver::plugin_commands::agent_plugin_paths(
				&project,
				&extension_launch.native_roots,
				&claude_plugins,
			)
			.into_diagnostic()?,
			&omp_envd::mcp::McpSettings::from_con(&ctx, workspace_trust.trust()),
		);
		let hook_migration = omp_driver::plugin_commands::HookMigration::pending(&claude_plugins);
		for blocked in &blocked_plugin_commands {
			tracing::warn!(
				error = blocked as &(dyn std::error::Error + 'static),
				"plugin command not approved"
			);
		}
		let templates = PromptTemplates::discover(
			&project,
			&config_root,
			&claude_plugins,
			&prompt_template,
			!no_prompt_templates,
		);
		for warning in &templates.warnings {
			tracing::warn!(path = %warning.path.display(), "{}", warning.message);
		}
		let active_skills = Arc::new(
			omp_driver::discovery::skills::ActiveSkills::discover(&ctx, &project, &claude_plugins)
				.into_diagnostic()?,
		);
		for warning in &active_skills.warnings {
			tracing::warn!(path = %warning.path.display(), "{}", warning.message);
		}
		let (theme, light_theme, theme_catalog) = if presentation {
			resolve_theme(&ctx, &theme, &config_root, &project)?
		} else {
			(None, None, Arc::new(omp_tui::ThemeCatalog::default()))
		};

		let resuming = continue_session || resume.is_some() || fork.is_some();
		let settings = ModelSettings::from_con(&ctx).resolve_path_scopes(&project, &home);
		let roles = roles::resolve_launch_roles(
			catalog.as_ref(),
			&settings,
			smol.as_deref(),
			slow.as_deref(),
			plan.as_deref(),
		)
		.map_err(|source| miette!(source))?;
		let (scoped, scope) = match models.as_ref() {
			Some(patterns) => model_scope(catalog.as_ref(), &settings, &patterns.0),
			None => (settings.clone(), Vec::new()),
		};
		if models.is_some() && scope.is_empty() {
			return Err(miette!("--models matched no catalog model"));
		}
		let model_override = model.is_some();
		// The remembered default as the launch snapshot sees it. Runtime
		// discovery has not run yet, so without an explicit choice the kernel
		// settles the default again against the refreshed catalog
		// (`LaunchModelPolicy::RememberedDefault`) and this is only a guess.
		let remembered = match roles::resolve_launch_default(catalog.as_ref(), &settings) {
			roles::LaunchDefault::Resolved(selected) => Some(selected),
			roles::LaunchDefault::Missing { .. } | roles::LaunchDefault::Unset => None,
		};
		let default_thinking = remembered
			.as_ref()
			.and_then(|selected| selected.thinking.clone());
		let launch_model = if model.is_some() || !scope.is_empty() {
			omp_driver::headless::kernel::LaunchModelPolicy::Selected
		} else {
			omp_driver::headless::kernel::LaunchModelPolicy::RememberedDefault
		};
		let model = model
			.or_else(|| {
				// A `--models` scope pins the first scoped model
				// unless the remembered default role resolves inside it.
				let first = scope.first()?;
				let remembered = remembered.as_ref().filter(|remembered| {
					roles::model_selector_allowed(catalog.as_ref(), &scoped, remembered.model.as_str())
				});
				Some(
					remembered
						.map_or_else(|| first.key.clone(), |selected| Str::new(selected.model.as_str())),
				)
			})
			.or_else(|| {
				remembered
					.as_ref()
					.map(|selected| Str::new(selected.model.as_str()))
			})
			.or_else(|| roles::fallback_model_selector(catalog.as_ref(), &scoped))
			.ok_or_else(|| miette!("launch could not select a catalog model"))?;
		if api_key.is_some() && !model_override && models.is_none() {
			return Err(miette!("--api-key requires a model to be specified via --model or --models"));
		}
		let thinking = thinking
			.map(|level| Str::new_static(<&'static str>::from(level)))
			.or_else(|| {
				(!resuming && !model_override)
					.then(|| scope.first().and_then(|first| first.thinking.clone()))
					.flatten()
			});
		let handoff = |selector: &str| {
			roles::resolve_role_selector(catalog.as_ref(), &settings, selector).map(|selected| {
				HandoffTarget {
					model:    Str::new(selected.model.as_str()),
					thinking: selected.thinking,
				}
			})
		};
		let plan_yolo_target = plan_yolo
			.then(|| {
				let selector = plan_yolo_into.as_deref().unwrap_or(SMOL_ROLE);
				handoff(selector)
					.map_err(|source| miette!("--plan-yolo-into: {selector} did not resolve: {source}"))
			})
			.transpose()?;
		let prewalk_target = if omp_ai::settings::AI_PREWALK_ENABLED.get(&ctx)
			&& (prewalk || prewalk_into.is_some() || !resuming)
		{
			// An unresolvable prewalk target warns and disarms rather than
			// locking the operator out of the app (issue #6064).
			let selector = prewalk_into.as_deref().unwrap_or(SMOL_ROLE);
			match handoff(selector) {
				Ok(target) => Some(target),
				Err(source) => {
					tracing::warn!(selector, %source, "prewalk disabled: selector did not resolve");
					omp_ai::settings::AI_PREWALK_ENABLED
						.set(&ctx, false)
						.into_diagnostic()?;
					None
				},
			}
		} else {
			None
		};

		let gateway_bearer = gateway_token_file
			.as_deref()
			.map(read_gateway_bearer)
			.transpose()?;
		let gateway = match gateway.as_ref() {
			Some(endpoint) => {
				if endpoint.as_tcp_addr().is_some() && gateway_bearer.is_none() {
					return Err(miette!("--gateway-token-file is required for a TCP inference gateway"));
				}
				Some(
					endpoint
						.connect_inference_gateway(gateway_bearer)
						.await
						.into_diagnostic()?,
				)
			},
			None => None,
		};
		let live_sessions = Arc::new(omp_driver::sessions::SessionRegistry::new());
		let mut prompt_policy =
			prompt_overrides(&project, &home, &prompt_settings, workspace_trust.trust())?;
		prompt_policy.include_context_files = !no_context_files;
		prompt_policy.include_rules = !no_rules;
		prompt_policy.additional_roots = add_dir;
		prompt_policy.auto_qa_guidance = omp_tools::settings::SV_AUTOQA_ENABLED.get(&ctx);
		let options = KernelOptions {
			shared_auth: None,
			interactive_host: true,
			continue_session,
			session: resume.as_ref().map(|value| PathBuf::from(value.as_str())),
			fork: fork.as_ref().map(|value| PathBuf::from(value.as_str())),
			sessions_dir: session_dir.clone(),
			ephemeral: no_session,
			confined: false,
			sandbox_grant: omp_envd::exec_settings::SandboxGrant::default(),
			withheld: false,
			offline: false,
			no_tools,
			tools: tools.map(|tools| tools.0),
			no_pty,
			py_eval,
			spawn_idle_timeout: envd_idle_timeout,
			api_key: api_key.clone(),
			approval_mode: approval.map(Into::into),
			model_override,
			launch_model,
			prompt: prompt_policy,
			discovered_skills: Some(Arc::clone(&active_skills)),
			claude_plugins: Some(Arc::clone(&claude_plugins)),
			extensions: driver_extension_policy(&extension_launch),
			provider: provider
				.as_ref()
				.map(|value| omp_catalog::ProviderId::from(value.as_str()))
				.or_else(|| {
					api_key.as_ref().and_then(|_| {
						model
							.split_once('/')
							.map(|(provider, _)| omp_catalog::ProviderId::from(provider))
					})
				}),
			gateway,
			shared_gateway: None,
			sessions: Some(Arc::clone(&live_sessions)),
			session_name: None,
			parent_session: None,
			agent: None,
			tool_registry: None,
			output_schema: None,
			schema_mode: None,
			prompt_cache_key,
			provider_session,
			workspace_trust: WorkspaceTrustSource::Fixed(workspace_trust),
		};
		Ok(Self {
			data_dir,
			project,
			ctx,
			catalog,
			settings,
			scoped,
			roles,
			model,
			default_thinking,
			missing_default: None,
			blocked_plugin_commands,
			hook_migration,
			scope,
			thinking,
			plan_mode: plan_mode || plan_yolo,
			plan_yolo: plan_yolo_target,
			prewalk: prewalk_target,
			sessions_dir: session_dir,
			resuming,
			ephemeral: no_session,
			max_time: max_time.map(|duration| duration.0),
			prompt,
			templates: Arc::new(templates),
			skills: active_skills,
			theme,
			light_theme,
			theme_catalog,
			live_sessions,
			options,
		})
	}

	/// What the operator is told once at launch about installed plugins:
	/// the hooks whose failure now blocks, every command awaiting approval, then
	/// every hook on an event omp does not run. The last two do not run.
	pub(crate) fn plugin_warnings(&self) -> impl Iterator<Item = &dyn std::error::Error> + '_ {
		self
			.hook_migration
			.iter()
			.map(|migration| migration as &dyn std::error::Error)
			.chain(
				self
					.blocked_plugin_commands
					.iter()
					.map(|blocked| blocked as &dyn std::error::Error),
			)
			.chain(
				self
					.options
					.claude_plugins
					.iter()
					.flat_map(|plugins| plugins.unsupported_hook_events())
					.map(|diagnostic| diagnostic as &dyn std::error::Error),
			)
	}

	/// Binds the approvals [`Self::plugin_warnings`] named to their hooks'
	/// terms, so that notice is shown once. Call it after the operator saw it.
	pub(crate) fn hook_migration_shown(&self) {
		if let Some(migration) = &self.hook_migration {
			migration.record_or_log(&self.data_dir);
		}
	}

	/// Names the hooks whose failure now blocks on stderr, once: for a launch
	/// whose own output is a protocol (RPC, ACP) or nobody watches.
	pub(crate) fn announce_hook_migration(&self) {
		if let Some(migration) = &self.hook_migration {
			migration.announce(&self.data_dir, &mut std::io::stderr().lock());
		}
	}

	/// Said once after the launch names its blocked plugin commands: how to
	/// load a plugin from a local directory for one session instead of
	/// installing it. `None` when nothing is blocked.
	pub(crate) fn plugin_dir_hint(&self) -> Option<&'static str> {
		(!self.blocked_plugin_commands.is_empty()).then_some(PLUGIN_DIR_HINT)
	}

	/// Said last in chat after the launch names its blocked plugin commands,
	/// so it is the notice that stays visible: how many did not run and how
	/// to approve them without leaving the session (`/plugins approve`, which
	/// records the same approval `omp ext trust` would; the session loaded
	/// its plugins at launch, so they start after `/restart`). The notice row
	/// counts the warnings and hint stacked under it (`+N more (/notices)`),
	/// and `/notices` lists them. `None` when nothing is blocked.
	pub(crate) fn chat_approval_hint(&self) -> Option<String> {
		match self.blocked_plugin_commands.len() {
			0 => None,
			1 => Some(
				"1 plugin command did not run: approve it with `/plugins approve`, then `/restart`"
					.to_owned(),
			),
			count => Some(format!(
				"{count} plugin commands did not run: approve them with `/plugins approve`, then \
				 `/restart`"
			)),
		}
	}

	/// A leading `/skill:<name>` positional message expanded through the same
	/// discovered skill snapshot as the interactive console.
	pub(crate) fn initial_skill_prompt(&self) -> Option<omp_journal::data::SkillPrompt> {
		let command = self
			.prompt
			.iter()
			.find(|argument| !argument.starts_with('@'))?
			.strip_prefix("/skill:")?;
		if command.is_empty() {
			return None;
		}
		self.skills.prompt(command.as_str(), &[])
	}

	/// Expands one positional message through the invocation's prompt-template
	/// snapshot. Positional boundaries remain turn boundaries.
	pub(crate) fn expand_prompt(&self, text: &str) -> Str {
		self
			.templates
			.expand_line(text)
			.unwrap_or_else(|| Str::new(text))
	}

	/// Composes the kernel and applies the session-scoped launch overrides
	/// (`--thinking`, plan mode, prewalk target) after the journal opened, so
	/// an explicit flag outranks a resumed session's journaled values.
	///
	/// Composition refreshes runtime model discovery; the launch model it
	/// settled on (the remembered default resolved against the refreshed
	/// catalog, or the fallback that replaced a missing one) becomes
	/// [`Self::model`].
	pub(crate) async fn compose(
		&mut self,
	) -> miette::Result<(
		omp_agent::Kernel<omp_driver::headless::kernel::ComposedInference>,
		omp_session::Session,
	)> {
		let (kernel, mut session, _) = omp_driver::headless::kernel::compose_kernel(
			&self.data_dir,
			&self.project,
			self.model.as_str(),
			Arc::clone(&self.ctx),
			self.options.clone(),
		)
		.await
		.into_diagnostic()?;
		let settled = kernel.inference().launch_model();
		self.model = settled.model.clone();
		if self.options.launch_model
			== omp_driver::headless::kernel::LaunchModelPolicy::RememberedDefault
		{
			self.default_thinking.clone_from(&settled.thinking);
		}
		self.missing_default.clone_from(&settled.missing_default);
		apply_launch_session(&self.ctx, &mut session, self)?;
		Ok((kernel, session))
	}

	/// The `--models` roster as the interactive cycle: `(name, key, thinking)`
	/// rows in flag order, or the role cycle when no scope was given.
	pub(crate) fn cycle(&self) -> Vec<(Str, Str, Option<Str>)> {
		if !self.scope.is_empty() {
			return self
				.scope
				.iter()
				.map(|entry| (entry.key.clone(), entry.key.clone(), entry.thinking.clone()))
				.collect();
		}
		let key_of =
			|key: &Option<omp_catalog::ModelKey>| key.as_ref().map(|key| Str::new(key.as_str()));
		let by_role = [
			("smol", key_of(&self.roles.smol), self.roles.smol_thinking.clone()),
			("default", Some(self.model.clone()), self.default_thinking.clone()),
			("slow", key_of(&self.roles.slow), self.roles.slow_thinking.clone()),
			("plan", key_of(&self.roles.plan), self.roles.plan_thinking.clone()),
		];
		self
			.settings
			.cycle_order
			.iter()
			.filter_map(|role| {
				by_role
					.iter()
					.find(|(name, ..)| *name == role.as_str())
					.and_then(|(name, key, thinking)| {
						key.clone()
							.map(|key| (Str::new_static(name), key, thinking.clone()))
					})
			})
			.collect()
	}
}

/// Stock palette name: `cl_theme`'s default, meaning "follow the terminal".
const STOCK_THEME: &str = "default";

/// Resolves the interactive dark and light palettes from their archived
/// `cl_theme_dark` / `cl_theme_light` profile choices against `--theme` paths,
/// then `<config root>/agent/themes`, then `<project>/.omp/themes`.
/// `cl_theme` (`--use-theme`) remains an explicit fixed
/// override and therefore fills both appearance slots with the same theme.
///
/// With the stock override name, the first `--theme` file is a fixed theme; an
/// unknown named choice warns and keeps that appearance's stock palette. A
/// broken explicit path is an error: the operator asked for it.
fn resolve_theme(
	ctx: &omp_con::Ctx,
	explicit: &[PathBuf],
	config_root: &Path,
	project: &Path,
) -> miette::Result<(
	Option<Arc<omp_tui::JsonTheme>>,
	Option<Arc<omp_tui::JsonTheme>>,
	Arc<omp_tui::ThemeCatalog>,
)> {
	let override_name = omp_chat::settings::CL_THEME.get(ctx);
	let automatic = override_name.is_empty() || override_name == STOCK_THEME;
	let catalog = omp_tui::ThemeCatalog::load(explicit, &[
		config_root.join("agent/themes"),
		project.join(".omp/themes"),
	])
	.into_diagnostic()?;
	for warning in &catalog.warnings {
		tracing::warn!(path = %warning.path.display(), "{}", warning.message);
	}
	let (dark, light) = if automatic && explicit.is_empty() {
		(
			resolve_named_theme(&catalog, &omp_chat::settings::CL_THEME_DARK.get(ctx), "titanium"),
			resolve_named_theme(&catalog, &omp_chat::settings::CL_THEME_LIGHT.get(ctx), "light"),
		)
	} else {
		let selected = if automatic {
			catalog.first_explicit()
		} else {
			resolve_named_theme(&catalog, &override_name, STOCK_THEME)
				.or_else(|| catalog.first_explicit())
		};
		(selected.clone(), selected)
	};
	Ok((dark, light, Arc::new(catalog)))
}

fn resolve_named_theme(
	catalog: &omp_tui::ThemeCatalog,
	name: &str,
	stock_name: &str,
) -> Option<Arc<omp_tui::JsonTheme>> {
	match catalog.get(name) {
		Some(theme) => Some(theme),
		None => {
			if !name.is_empty() && name != STOCK_THEME && name != stock_name {
				tracing::warn!(theme = name, "theme not found; using the stock palette");
			}
			None
		},
	}
}

/// The launch's prompt templates and skills as the chat console sees them.
struct InteractivePrompts {
	templates: Arc<PromptTemplates>,
	skills:    Arc<omp_driver::discovery::skills::ActiveSkills>,
}

impl omp_chat::commands::prompts::PromptExpander for InteractivePrompts {
	fn templates(&self) -> Vec<(Str, Str)> {
		self
			.templates
			.templates
			.iter()
			.map(|template| (template.name.clone(), template.description.clone()))
			.collect()
	}

	fn expand(&self, name: &str, args: &[Str]) -> Option<Str> {
		self.templates.expand(name, args)
	}
}

impl omp_chat::commands::prompts::SkillExpander for InteractivePrompts {
	fn skills(&self) -> Vec<(Str, Str)> {
		self
			.skills
			.skills
			.iter()
			.map(|skill| (skill.name.clone(), skill.description.clone()))
			.collect()
	}

	fn expand_skill(&self, name: &str, args: &[Str]) -> Option<omp_journal::data::SkillPrompt> {
		self.skills.prompt(name, args)
	}
}

/// Console values a launch commits before the kernel composes: the
/// invocation's archive-layer overrides (ADR 0012: the convar is the live
/// setting; the kernel and every projection read it from here).
pub(crate) struct LaunchConvars<'a> {
	pub hide_thinking:     bool,
	pub service_tier:      Option<omp_catalog::settings::TierSetting>,
	pub external_thinking: bool,
	pub advisor:           bool,
	/// `Some(true)` arms prewalk, `Some(false)` disables a configured prewalk,
	/// `None` leaves `ai_prewalk_enabled` alone.
	pub prewalk:           Option<bool>,
	pub no_lsp:            bool,
	pub no_skills:         bool,
	pub skills:            Vec<Str>,
	pub skill:             &'a [PathBuf],
	pub use_theme:         Option<Str>,
	pub no_title:          bool,
	/// Canonical additional workspace roots.
	pub add_dir:           &'a [PathBuf],
}

pub(crate) fn apply_launch_convars(
	ctx: &omp_con::Ctx,
	flags: &LaunchConvars<'_>,
) -> omp_con::ConResult<()> {
	if flags.hide_thinking {
		omp_chat::settings::CL_SHOWTHINKING.set(ctx, false)?;
	}
	if let Some(tier) = flags.service_tier.clone() {
		// `--service-tier` sets the OpenAI-family session tier.
		omp_catalog::settings::AI_TIER_OPENAI.set(ctx, tier)?;
	}
	if flags.external_thinking {
		omp_ai::settings::AI_EXTERNAL_THINKING.set(ctx, true)?;
	}
	if flags.advisor {
		omp_ai::settings::AI_ADVISOR_ENABLED.set(ctx, true)?;
	}
	if let Some(enabled) = flags.prewalk {
		omp_ai::settings::AI_PREWALK_ENABLED.set(ctx, enabled)?;
	}
	if flags.no_lsp {
		omp_envd::lsp_settings::SV_LSP_ENABLED.set(ctx, false)?;
	}
	if flags.no_skills {
		omp_envd::SV_SKILLS_ENABLED.set(ctx, false)?;
	}
	if !flags.skills.is_empty() {
		omp_envd::SV_SKILLS_INCLUDE.set(ctx, flags.skills.clone())?;
	}
	if !flags.skill.is_empty() {
		let mut roots = omp_envd::SV_SKILLS_CUSTOM_DIRECTORIES.get(ctx);
		roots.extend(
			flags
				.skill
				.iter()
				.map(|root| Str::new(root.to_string_lossy())),
		);
		omp_envd::SV_SKILLS_CUSTOM_DIRECTORIES.set(ctx, roots)?;
	}
	if let Some(theme) = flags.use_theme.clone() {
		omp_chat::settings::CL_THEME.set(ctx, theme)?;
	}
	if flags.no_title {
		omp_chat::chrome::CL_TITLE_STATE.set(ctx, false)?;
	}
	if !flags.add_dir.is_empty() {
		let extra = flags
			.add_dir
			.iter()
			.map(|root| Str::new(root.to_string_lossy()))
			.collect::<Vec<_>>();
		// `sv_sandbox_*_roots` are envd-private statics; the console addresses
		// them by name.
		for name in [SANDBOX_READABLE_ROOTS, SANDBOX_WRITABLE_ROOTS] {
			let mut roots = ctx.get_typed::<Vec<Str>>(name)?;
			for root in &extra {
				if !roots.contains(root) {
					roots.push(root.clone());
				}
			}
			ctx.set_typed(name, roots)?;
		}
	}
	Ok(())
}

/// Narrows `settings` to the `--models` patterns and lists the admitted
/// models in pattern order: each pattern contributes the catalog models it
/// admits once, carrying its explicit `:effort` suffix.
pub(crate) fn model_scope(
	catalog: &Catalog,
	settings: &ModelSettings,
	patterns: &[Str],
) -> (ModelSettings, Vec<ScopedModel>) {
	use omp_catalog::settings::{PathScopedStringEntry, model_pattern_matches};
	let mut scoped = settings.clone();
	scoped.enabled_models = patterns
		.iter()
		.map(|pattern| PathScopedStringEntry::Bare(pattern.clone()))
		.collect::<Vec<_>>()
		.into();
	let mut scope = Vec::<ScopedModel>::new();
	for pattern in patterns {
		let thinking = pattern
			.rsplit_once(':')
			.filter(|(_, suffix)| suffix.parse::<omp_catalog::ThinkingEffort>().is_ok())
			.map(|(_, suffix)| Str::new(suffix));
		for model in catalog.models() {
			let key = model.key.as_str();
			if scope.iter().any(|entry| entry.key == key) {
				continue;
			}
			let Some((provider, _)) = key.split_once('/') else {
				continue;
			};
			if model_pattern_matches(pattern, provider, key)
				&& roles::model_selector_allowed(catalog, &scoped, key)
			{
				scope.push(ScopedModel {
					pattern:  pattern.clone(),
					key:      Str::new(key),
					thinking: thinking.clone(),
				});
			}
		}
	}
	(scoped, scope)
}

/// Shows one launch-time notice in the interactive host once it runs.
fn launch_notice(ctx: &omp_con::Ctx, text: String) {
	tracing::warn!("{text}");
	if let Some(mailbox) = ctx.user::<omp_chat::HostMailbox>() {
		mailbox.post(omp_chat::HostAction::Reply {
			severity: omp_con::Severity::Warn,
			text:     Str::from(text),
		});
	}
}

/// How to load a plugin from a local directory for development or one-off
/// use: `--plugin-dir` loads an Agent Plugins package (or a native extension
/// root) for one invocation, and its commands are approved like an installed
/// plugin's.
const PLUGIN_DIR_HINT: &str =
	"To load a plugin from a local directory for one session instead (development or one-off use), \
	 start omp with `--plugin-dir <path>` naming an Agent Plugins package; its commands are \
	 approved the same way (`omp ext trust <name> --plugin-dir <path> --approve-commands`)";

/// Session-scoped launch overrides, applied after the journal opened.
fn apply_launch_session(
	ctx: &omp_con::Ctx,
	session: &mut omp_session::Session,
	launch: &Launch,
) -> miette::Result<()> {
	if let Some(level) = launch.thinking.clone() {
		omp_agent::AI_THINKING.set(ctx, level).into_diagnostic()?;
	}
	if let Some(target) = &launch.prewalk {
		AI_PREWALK_MODEL
			.set(ctx, selector_with_thinking(target))
			.into_diagnostic()?;
		let configured_model = omp_agent::AI_MODEL.get(ctx);
		let current_model = if configured_model.is_empty() {
			launch.model.as_str()
		} else {
			configured_model.as_str()
		};
		let current_thinking = omp_agent::AI_THINKING.get(ctx);
		let changes_model = current_model != target.model.as_str();
		let changes_thinking = target
			.thinking
			.as_ref()
			.is_some_and(|thinking| thinking.as_str() != current_thinking.as_str());
		if (changes_model || changes_thinking)
			&& omp_agent::find_director(session.dom(), "prewalk").is_none()
		{
			let registry = omp_agent::DirectorRegistry::standard();
			let mut stack = omp_agent::DirectorStack::from_dom(session.dom(), &registry);
			stack
				.engage(
					session,
					Box::new(omp_agent::directors::prewalk::Prewalk::new(
						target.model.clone(),
						target.thinking.clone(),
					)),
				)
				.into_diagnostic()?;
		}
	}
	apply_launch_plan(session, launch.plan_mode, launch.plan_yolo.as_ref()).into_diagnostic()?;
	omp_agent::directors::advisor::apply_launch(session, ctx).into_diagnostic()?;
	Ok(())
}

fn selector_with_thinking(target: &HandoffTarget) -> Str {
	match &target.thinking {
		Some(thinking) => Str::new(format!("{}:{thinking}", target.model)),
		None => target.model.clone(),
	}
}

/// Runs one interactive durable project-chat session.
#[cfg(any(unix, windows))]
#[expect(
	clippy::future_not_send,
	reason = "interactive hosts own thread-confined terminal or window scenes"
)]
pub(crate) async fn run(
	mut args: ChatArgs,
	start: ChatStart,
	presentation: ChatPresentation,
) -> miette::Result<()> {
	let imported = args.from_claude || args.from_codex;
	if imported {
		crate::session_import::prepare(&mut args)?;
	}

	let project = fs::canonicalize(&args.project).into_diagnostic()?;
	// The host's one console mailbox: bound `cl_*` commands and reply lines
	// reach the actor through it (ADR 0014).
	let ctx = Arc::new(crate::process_ctx_with(
		&project,
		omp_chat::HostMailbox::new().attach(omp_con::Ctx::builder()),
	)?);
	// Observer-only, due-coalesced, and intentionally outside every launch
	// dependency: the first frame and first prompt never await the network.
	let _startup_update = crate::startup_update::schedule(Arc::clone(&ctx));
	let mut env = LaunchEnv::production(&project, args.gateway.is_some())?;
	if presentation == ChatPresentation::Terminal {
		env.workspace_trust = Some(trust::ask(&project, &env.data_dir, &env.home).await?);
	}
	#[cfg(unix)]
	let open_args = args.clone();
	#[cfg(unix)]
	let open_env = env.clone();

	let mut launch = Launch::prepare(args, ctx, env).await?;
	let resuming = launch.resuming || imported;
	// Prompt templates are `/name` console commands; a template named like a
	// built-in command is dropped.
	let interactive_prompts = Arc::new(InteractivePrompts {
		templates: Arc::clone(&launch.templates),
		skills:    Arc::clone(&launch.skills),
	});
	for reserved in omp_chat::commands::prompts::register(&launch.ctx, interactive_prompts.clone()) {
		tracing::warn!(template = %reserved, "prompt template shadows a built-in command; skipped");
	}
	if omp_driver::settings::SV_SKILLS_ENABLE_SKILL_COMMANDS.get(&launch.ctx) {
		for reserved in omp_chat::commands::prompts::register_skills(&launch.ctx, interactive_prompts)
		{
			tracing::warn!(command = %reserved, "skill command shadows a built-in command; skipped");
		}
	}
	let launch_inputs = launch_input::prepare(&launch, None, Vec::new())?;
	let (mut kernel, session) = launch.compose().await?;
	let Launch {
		data_dir,
		project,
		ctx,
		catalog,
		model,
		live_sessions,
		sessions_dir,
		ephemeral,
		prompt: initial_prompt,
		..
	} = &launch;
	// Unapproved plugin servers and hooks do not run; name each once, with
	// the command that approves it. Hooks on events omp does not run are
	// named once per plugin and event.
	for warning in launch.plugin_warnings() {
		launch_notice(ctx, warning.to_string());
	}
	launch.hook_migration_shown();
	if let Some(hint) = launch.plugin_dir_hint() {
		launch_notice(ctx, hint.to_owned());
	}
	if let Some(hint) = launch.chat_approval_hint() {
		launch_notice(ctx, hint);
	}
	// Composing the kernel refreshed runtime model discovery, after the
	// launch snapshot was read, and settled the remembered default against
	// it. A default that discovery still does not list launched on a
	// fallback: say so once rather than switching silently.
	if let Some(remembered) = &launch.missing_default {
		launch_notice(
			ctx,
			format!(
				"Default model {remembered} is not available (its provider did not list it); using \
				 {model} for this session"
			),
		);
	}
	let live_catalog = session_catalog(&kernel, catalog);
	let catalog = &live_catalog.load();
	// Later discovery refreshes (a `/login`, the cache TTL) publish through
	// the kernel's registry; the new roster reaches the picker as one typed
	// action on the host's console mailbox.
	let discovery = kernel
		.inference()
		.production_stack()
		.and_then(|stack| stack.discovery.clone())
		.map(|refresher| {
			let host = Arc::clone(ctx);
			let scoped = launch.scoped.clone();
			refresher.spawn(move |catalog| {
				let rows = crate::pickers::model_rows(catalog.as_ref(), &scoped);
				if let Some(mailbox) = host.user::<omp_chat::HostMailbox>() {
					mailbox.post(omp_chat::HostAction::ModelsReplaced(omp_chat::ModelRoster::new(rows)));
				}
			})
		});
	let live_auth = kernel
		.inference()
		.production_stack()
		.map(|stack| stack.auth_manager.clone());
	let ephemeral_path = ephemeral.then(|| session.journal_path().to_path_buf());
	// The host's one DOM channel: the controller relays every live session's
	// subscription onto it and publishes one `Reset` per session switch.
	let (relay_tx, dom_events) = flume::unbounded();
	let kernel_events = kernel.subscribe();
	// The interactive `ask` presenter: the tool waits on the host, which
	// answers the call identity through the controller.
	let ask_route = omp_driver::headless::AskRoute::new();
	// `/trace` reads the notifications the journal never carries.
	let trace = crate::chat_services::trace::TraceLog::record(
		kernel.subscribe(),
		&tokio::runtime::Handle::current(),
	);
	let up = kernel.mailbox();
	let (commands, command_rx) = flume::unbounded();
	let model_badge = {
		// A resumed session restores its journaled `ai_model` route; the
		// badge follows it rather than the launch default.
		let route = Some(omp_agent::AI_MODEL.get(&ctx))
			.filter(|route| !route.is_empty())
			.unwrap_or_else(|| model.clone());
		let spec = catalog
			.model(&omp_catalog::ModelKey::from(route.as_str()))
			.or_else(|| catalog.resolve_alias(route.as_str()));
		let mut badge = omp_chat::ModelBadge::from_identifier(
			spec.map_or(route.as_str(), |spec| spec.key.as_str()),
		);
		if let Some(spec) = spec {
			badge.name = spec.display_name.clone();
			badge.context_window = spec.limits.context_window;
			badge.reasoning = spec.thinking.is_some();
		}
		badge
	};
	// Picker roster and cycle for the model keybindings (alt+p/alt+m,
	// ctrl+p): facts of the composed kernel's catalog, never journaled. A
	// `--models` scope narrows the picker and becomes the cycle.
	let models = crate::pickers::model_rows(catalog.as_ref(), &launch.scoped);
	let cycle = launch.cycle();
	// Welcome-box facts: the previous sessions of this project (same
	// directory the kernel opened its journal in) and the language-server
	// roster the Environment discovers for it. Observer-local, never journaled.
	let welcome = {
		let sessions_dir = match sessions_dir.clone() {
			Some(dir) => dir,
			None => omp_env::project_state::directory(data_dir, project)
				.into_diagnostic()?
				.join("sessions"),
		};
		let recent = crate::welcome_facts::recent_sessions(&sessions_dir, session.journal_path());
		// The Environment's supervisor owns the live roster; a slow or absent
		// daemon degrades to the configuration projection rather than
		// delaying the first frame.
		let lsp = if omp_envd::lsp_settings::SV_LSP_ENABLED.get(ctx) {
			let project_binaries = omp_envd::lsp_settings::SV_LSP_PROJECT_BINARIES.get(ctx);
			let trust = kernel.inference().workspace_trust().trust();
			let live = tokio::time::timeout(
				crate::welcome_facts::LSP_STATUS_BUDGET,
				kernel.inference().environment_client().lsp_status(false),
			)
			.await;
			match live {
				Ok(Ok(status)) => crate::welcome_facts::lsp_from_status(&status),
				Ok(Err(error)) => {
					tracing::debug!(%error, "lsp roster unavailable; projecting configuration");
					crate::welcome_facts::lsp_servers(project, Some(data_dir), project_binaries, trust)
				},
				Err(_) => {
					tracing::debug!("lsp roster timed out; projecting configuration");
					crate::welcome_facts::lsp_servers(project, Some(data_dir), project_binaries, trust)
				},
			}
		} else {
			Vec::new()
		};
		omp_chat::welcome::WelcomeFacts { recent, lsp }
	};
	// Application feeds behind the dashboards and account commands: engines
	// stay here, the actor only reads rows (ADR 0005).
	let live_journal = Arc::new(parking_lot::RwLock::new(session.journal_path().to_path_buf()));
	let (mut collab_authority, collab) = omp_driver::collab::session::CollabSessionAuthority::new();
	// Rooms this chat hosts are discoverable by `omp collab list`; discovery is
	// a convenience, so a registry that cannot be prepared never blocks chat.
	match omp_driver::collab::registry::default_registry_dir() {
		Ok(dir) => {
			if let Err(error) = collab_authority.publish_to(dir) {
				tracing::warn!(%error, "collaboration host registry is unavailable");
			}
		},
		Err(error) => tracing::warn!(%error, "collaboration host registry directory is unresolved"),
	}
	let _collab_owner = omp_driver::collab::session::spawn_session_owner(collab_authority);
	let (services, mutations) = crate::session_runner::services(
		&launch,
		&kernel,
		&session,
		&collab,
		&live_journal,
		discovery,
		trace,
	)?;
	// The vocalizer synthesizes through the Environment's media bridge; the
	// mode itself (`cl_speech_mode`) is read by the host per event.
	let speech: Option<Arc<dyn omp_chat::notices::voice::SpeechSynth>> =
		Some(Arc::new(crate::voice::synth::EnvSpeechSynth::new(
			kernel.inference().environment().search_bridge(),
			Arc::clone(ctx),
			kernel.inference().speech_rewriter(),
		)));
	// Owner-local attach (`omp attach --observe`). The first omp on this
	// machine owns the socket; a later one finds it live, serves nothing, and
	// says so only in the log, because hosting is not what the user asked for.
	#[cfg(unix)]
	match omp_driver::SessionWire::from_ctx(Arc::clone(live_sessions), ctx) {
		Ok(wire) => {
			let host = Arc::new(crate::session_runner::AppOpenHost::new(
				open_env,
				open_args,
				Arc::clone(live_sessions),
			));
			let wire = wire.with_open_host(host);

			let socket_dir = data_dir.clone();
			tokio::spawn(async move {
				if let Err(error) = Arc::new(wire).serve(&socket_dir).await {
					tracing::debug!(error = %error, "session control is not hosted here");
				}
			});
		},
		Err(error) => tracing::warn!(error = %error, "session redaction table refused"),
	}
	let home = omp_driver::headless::kernel::SessionHome::new(
		data_dir,
		project,
		&omp_driver::headless::kernel::KernelOptions {
			sessions_dir: sessions_dir.clone(),
			sessions: Some(Arc::clone(live_sessions)),
			..omp_driver::headless::kernel::KernelOptions::default()
		},
		model.clone(),
		up.clone(),
		kernel.turn_activity(),
	)
	.into_diagnostic()?
	.with_facts_of(&session)
	.with_rules(Arc::clone(kernel.inference().rule_scope()))
	.with_workspace_trust(kernel.inference().workspace_trust().clone());
	let env = kernel.inference().environment_client().clone();
	// Extension `omp.ui.*` requests (dialogs, presentation facts) and dynamic
	// `ask` invocations are owned by this chat for its lifetime. Direct ask
	// slots still project from their journaled element; nested `dyn ask`
	// requests open through the same typed owner.
	let chat_ui_owner = Arc::new(crate::chat_services::extension_ui::ChatUiOwner::new(
		Arc::clone(ctx),
		ask_route.clone(),
		Some(collab.clone()),
	));
	kernel
		.inference()
		.environment()
		.bind_ask_presenter(Arc::clone(&chat_ui_owner) as Arc<dyn omp_tools::ask::AskPresenter>);
	let _extension_ui = kernel
		.inference()
		.environment()
		.bind_domain_control_factories(omp_envd::exthost::ExternalDomainControlFactories {
			ui: Some(chat_ui_owner.factory()),
			..omp_envd::exthost::ExternalDomainControlFactories::default()
		});
	let (controller, snapshot) = crate::chat_control::Controller::new(
		kernel,
		session,
		home,
		relay_tx,
		Arc::clone(ctx),
		mutations,
		Arc::clone(&services),
		collab,
		Some(live_catalog.clone()),
		env,
		Arc::clone(&live_journal),
		data_dir.clone(),
		live_auth,
		ephemeral_path.clone(),
		ask_route,
	);
	let options = omp_chat::HostOptions {
		snapshot,
		dom_events,
		kernel_events,
		commands: commands.clone(),
		up: up.clone(),
		con: Arc::clone(ctx),
		models,
		cycle,
		model: model_badge,
		resuming,
		initial_panel: (start == ChatStart::SessionIndex).then_some(omp_chat::InitialPanel::Sessions),
		project: project.clone(),
		welcome,
		services,
		ui: omp_tui::UiContext::default()
			.with_appearance_palettes(launch.theme.clone(), launch.light_theme.clone()),
		speech,
	};
	if let ChatStart::Join { link, name } = start {
		commands
			.send(omp_chat::HostCommand::Collab(omp_chat::overlays::services::CollabOp::Join {
				link,
				name,
			}))
			.into_diagnostic()?;
	}
	let skill_prompt = (!launch_inputs.has_files)
		.then(|| launch.initial_skill_prompt())
		.flatten();
	if let Some(prompt) = skill_prompt {
		commands
			.send(omp_chat::HostCommand::SkillPrompt(prompt))
			.into_diagnostic()?;
	} else if let Some(first) = launch_inputs.first {
		let command = if first.attachments.is_empty() {
			omp_chat::HostCommand::Submit(first.text)
		} else {
			omp_chat::HostCommand::SubmitWithAttachments {
				text:        first.text,
				attachments: first.attachments,
			}
		};
		commands.send(command).into_diagnostic()?;
	}
	for follow_up in launch_inputs.follow_ups {
		commands
			.send(omp_chat::HostCommand::Queue { prompt: follow_up, attachments: Vec::new() })
			.into_diagnostic()?;
	}

	let controller = controller.run(command_rx);

	#[cfg(feature = "gui")]
	if presentation == ChatPresentation::Gui {
		let controller = tokio::spawn(controller);
		// The native actor owns exactly one controller shutdown request on
		// window/debug close; awaiting it here must not emit a second quit.
		crate::gui::run(options)?;
		controller.await.into_diagnostic()??;
		if let Some(path) = ephemeral_path {
			let _ = fs::remove_file(path);
		}
		return Ok(());
	}
	#[cfg(not(feature = "gui"))]
	if presentation == ChatPresentation::Gui {
		return Err(miette!("native GUI support was not included in this build"));
	}

	let signal_commands = commands.clone();
	let signal_task = tokio::spawn(async move {
		if let Ok(signal) = process_signal().await {
			let _ = signal_commands.send(omp_chat::HostCommand::ProcessSignal(signal));
		}
	});
	let host = omp_chat::Host::new(options).run();
	tokio::pin!(host);
	tokio::pin!(controller);
	let terminal_result: miette::Result<()> = tokio::select! {
		host_result = &mut host => match host_result.into_diagnostic() {
			Ok(()) => {
				let _ = commands.send(omp_chat::HostCommand::Quit);
				controller.await
			},
			Err(error) => Err(error),
		},
		controller_result = &mut controller => {
			// Dropping the controller closes the DOM/kernel feeds. Always let
			// the host observe that edge and restore the tty before propagating
			// a typed signal status.
			let host_result = host.await.into_diagnostic();
			controller_result.and(host_result)
		},
	};
	signal_task.abort();
	if let Some(path) = ephemeral_path {
		let _ = fs::remove_file(path);
	}
	terminal_result?;
	// `/restart`: the terminal is
	// restored and the session journaled its exit, so replace the process
	// image with the launch argv resuming this session. Returns only on
	// exec failure.
	if crate::chat_services::control::take_restart_request() {
		let prompts = initial_prompt.iter().map(Str::as_str).collect::<Vec<_>>();
		let journal = live_journal.read().clone();
		let resume = (!ephemeral).then_some(journal.as_path());
		let error = crate::chat_services::control::exec_restart(&prompts, resume);
		return Err(miette!("Restart exec failed: {error}"));
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use omp_catalog::settings::TierSetting;
	use omp_core::ExposeSecret;

	use super::*;
	use crate::cli::{SelectorList, ThinkingLevel};

	fn embedded() -> Arc<Catalog> {
		Arc::new(Catalog::embedded().clone())
	}

	#[test]
	fn gateway_bearer_file_trims_newlines_and_rejects_empty_content() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("gateway.token");
		fs::write(&path, "gateway-test-token\n").unwrap();
		let bearer = read_gateway_bearer(&path).expect("token file is read");
		assert_eq!(bearer.expose_secret(), "gateway-test-token");
		assert!(!format!("{bearer:?}").contains("gateway-test-token"));

		fs::write(&path, " \n\t").unwrap();
		assert!(read_gateway_bearer(&path).is_err());
	}

	fn test_env(root: &Path) -> LaunchEnv {
		LaunchEnv {
			data_dir:        root.join("data"),
			home:            root.join("home"),
			catalog:         embedded(),
			workspace_trust: None,
		}
	}

	#[cfg(any(unix, windows))]
	fn isolate_test_home(root: &Path) {
		let home = root.join("home");
		fs::create_dir_all(&home).unwrap();
		// SAFETY: nextest runs each test in its own process.
		unsafe {
			std::env::set_var("HOME", &home);
			std::env::set_var("OMP_CONFIG_DIR", root.join("config"));
			std::env::set_var("OMP_DATA_DIR", root.join("data"));
			std::env::set_var("OMP_STATE_DIR", root.join("state"));
			std::env::set_var("OMP_CACHE_DIR", root.join("cache"));
			std::env::remove_var("OMP_PROFILE");
			std::env::remove_var("OMP_CONFIG_FILES");
		}
	}

	fn test_gateway_token_file(root: &Path) -> PathBuf {
		let path = root.join("gateway.token");
		fs::write(&path, "gateway-test-token").unwrap();
		path
	}

	#[cfg(any(unix, windows))]
	async fn fake_gateway(
		root: &Path,
		hold_open: bool,
	) -> (
		crate::endpoint::LocalEndpoint,
		Str,
		flume::Receiver<omp_ai::event::WorkflowResponse>,
		flume::Receiver<()>,
		tokio::task::JoinHandle<()>,
	) {
		use omp_ai::{
			BlockKind, ChatEvent, Completion, ExecutionReceipt, FinishReason, Registry, Usage,
			layer::{LayerCall, stack::RouteProviderService},
			provider::fake::{FakeProvider, FakeScript},
			receipt::ReasonId,
			registry::RouteUnavailable,
			session::ConversationSessionPlanner,
		};
		use omp_catalog::{
			ManagementCapabilities, OperationBits, OperationKind, snapshot::SnapshotProvenance,
		};
		use omp_proto::inference::v1::inference_server::InferenceServer;
		use tower::ServiceExt as _;

		let mut compiled = Catalog::embedded().compiled().clone();
		for provider in &mut compiled.providers {
			provider.management = ManagementCapabilities {
				operations:        OperationBits::empty(),
				multiple_accounts: false,
				refresh:           false,
				principal_quota:   false,
			};
		}
		let snapshot =
			Catalog::encode(compiled, SnapshotProvenance { source_digest: [0; 32] }).unwrap();
		let catalog = Arc::new(Catalog::decode(&snapshot.postcard).unwrap());
		let model = catalog
			.models()
			.iter()
			.find(|model| {
				model
					.capabilities
					.operations
					.contains_kind(OperationKind::Chat)
			})
			.unwrap();
		let model_key = Str::new(model.key.as_str());
		let route_id = model.routes.first().unwrap().clone();
		let route = catalog.route(&route_id).unwrap();
		let fake = FakeProvider::new(route.provider.clone(), route_id.clone());
		if hold_open {
			let (pending, _cancellation) = FakeScript::cancellable(OperationKind::Chat);
			fake.push(pending);
		} else {
			fake.push(FakeScript::chat(vec![
				Ok(ChatEvent::BlockStarted { index: 0, kind: BlockKind::Text }),
				Ok(ChatEvent::TextDelta { index: 0, text: Str::new_static("offline fixture reply") }),
				Ok(ChatEvent::Completed(Completion {
					reason:  FinishReason::Stop,
					blocks:  1,
					usage:   Usage::default(),
					receipt: ExecutionReceipt::default().into(),
				})),
			]));
		}
		let (started, request_started) = flume::bounded(1);
		let service =
			RouteProviderService::new(tower::service_fn(move |call: LayerCall<omp_ai::Call>| {
				if hold_open {
					let _ = started.send(());
				}
				fake.clone().oneshot(call.payload)
			}));
		let mut registry = Registry::builder(Arc::clone(&catalog));
		for route in catalog.routes() {
			registry = if route.id == route_id {
				registry.register_route(route.id.clone(), service.clone())
			} else {
				registry.register_unavailable(RouteUnavailable::new(
					route.id.clone(),
					ReasonId(Str::new_static("open-test-route-only")),
					None,
				))
			}
			.unwrap();
		}
		let planner =
			ConversationSessionPlanner::open(root.join("gateway-sessions.db"), catalog).unwrap();
		let (responses, incoming_responses) = flume::bounded(32);
		let rpc = omp_serve::inference::InferenceRpc::new_for_test(
			registry.build().unwrap(),
			planner,
			Arc::new(omp_tool::Registry::new()),
			responses,
		);
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let endpoint = crate::endpoint::LocalEndpoint::tcp(listener.local_addr().unwrap());
		let serving = tokio::spawn(async move {
			tonic::transport::Server::builder()
				.add_service(InferenceServer::new(rpc))
				.add_service(omp_proto::gateway::v1::gateway_server::GatewayServer::new(
					omp_rpc::HelloService::new("test", vec![Str::new_static(
						crate::endpoint::GATEWAY_INFERENCE_CAPABILITY,
					)]),
				))
				.serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
				.await
				.unwrap();
		});
		(endpoint, model_key, incoming_responses, request_started, serving)
	}

	#[cfg(any(unix, windows))]
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn open_new_registers_a_live_session() {
		use omp_driver::session_wire::OpenHost;

		let dir = tempfile::tempdir().unwrap();
		isolate_test_home(dir.path());
		let (endpoint, model, _responses, _request_started, gateway) =
			fake_gateway(dir.path(), false).await;
		let mut args = ChatArgs::default_interactive();
		args.gateway = Some(endpoint);
		args.gateway_token_file = Some(test_gateway_token_file(dir.path()));
		args.model = Some(model);
		args.no_tools = true;
		let sessions = Arc::new(omp_driver::sessions::SessionRegistry::new());
		let host =
			crate::session_runner::AppOpenHost::new(test_env(dir.path()), args, Arc::clone(&sessions));
		let id = host
			.open_new(dir.path())
			.await
			.expect("a new session opens");
		let handle = sessions
			.lookup(&id)
			.expect("the returned session is registered");
		assert_eq!(handle.project_root.as_ref(), dir.path().canonicalize().unwrap());

		let (reply, subscription) = flume::bounded(1);
		handle
			.idle_subscribe
			.expect("idle controller accepts subscribers")
			.send(reply)
			.unwrap();
		let (_, events) = tokio::time::timeout(Duration::from_secs(15), subscription.recv_async())
			.await
			.expect("the idle controller replies")
			.expect("the subscription remains live");
		host
			.commands(&id)
			.expect("the session command sender is retained")
			.send(omp_chat::HostCommand::Submit(Str::new_static("open-host-test-prompt")))
			.unwrap();
		tokio::time::timeout(Duration::from_secs(15), async {
			let mut saw_prompt = false;
			let mut saw_reply = false;
			let mut saw_stop = false;
			while !saw_prompt || !saw_reply || !saw_stop {
				let omp_dom::Event::Patch(patch) =
					events.recv_async().await.expect("the session stays live")
				else {
					continue;
				};
				for op in patch.ops {
					match op {
						omp_dom::Op::Ins { node, .. }
							if node.tag == omp_dom::KnownTag::User.into()
								&& node
									.content
									.as_ref()
									.is_some_and(|text| text.as_str() == "open-host-test-prompt") =>
						{
							saw_prompt = true;
						},
						omp_dom::Op::Set { prop, value: omp_dom::Value::Str(value), .. } => {
							saw_reply |= prop == omp_dom::PropId::Text.into()
								&& value.as_str() == "offline fixture reply";
							saw_stop |=
								prop == omp_dom::PropId::StopReason.into() && value.as_str() == "stop";
						},
						_ => {},
					}
				}
			}
		})
		.await
		.expect("the controller journals the prompt and the fixture reply");
		gateway.abort();
	}

	#[cfg(any(unix, windows))]
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn open_new_interrupts_a_live_turn() {
		use omp_driver::session_wire::OpenHost;

		let dir = tempfile::tempdir().unwrap();
		isolate_test_home(dir.path());
		let (endpoint, model, _responses, request_started, gateway) =
			fake_gateway(dir.path(), true).await;
		let mut args = ChatArgs::default_interactive();
		args.gateway = Some(endpoint);
		args.gateway_token_file = Some(test_gateway_token_file(dir.path()));
		args.model = Some(model);
		args.no_tools = true;
		let sessions = Arc::new(omp_driver::sessions::SessionRegistry::new());
		let host =
			crate::session_runner::AppOpenHost::new(test_env(dir.path()), args, Arc::clone(&sessions));
		let id = host
			.open_new(dir.path())
			.await
			.expect("a new session opens");
		let handle = sessions
			.lookup(&id)
			.expect("the returned session is registered");
		let (reply, subscription) = flume::bounded(1);
		handle
			.idle_subscribe
			.expect("idle controller accepts subscribers")
			.send(reply)
			.unwrap();
		let (_, events) = tokio::time::timeout(Duration::from_secs(15), subscription.recv_async())
			.await
			.expect("the idle controller replies")
			.expect("the subscription remains live");
		let commands = host
			.commands(&id)
			.expect("the session command sender is retained");
		commands
			.send(omp_chat::HostCommand::Submit(Str::new_static("open-host-interrupt-test-prompt")))
			.unwrap();
		tokio::time::timeout(Duration::from_secs(15), request_started.recv_async())
			.await
			.expect("the gateway receives the in-flight inference request")
			.expect("the gateway remains live");
		commands.send(omp_chat::HostCommand::Interrupt).unwrap();
		let notice = tokio::time::timeout(Duration::from_secs(15), async {
			loop {
				let omp_dom::Event::Patch(patch) =
					events.recv_async().await.expect("the session stays live")
				else {
					continue;
				};
				for op in patch.ops {
					if let omp_dom::Op::Ins { node, .. } = op
						&& node.tag == omp_dom::KnownTag::Notice.into()
						&& let Some(content) = node.content
					{
						return content;
					}
				}
			}
		})
		.await
		.expect("the interrupted turn journals a notice");
		assert_eq!(notice.as_str(), "Turn interrupted");
		gateway.abort();
	}

	#[tokio::test]
	async fn trust_workspace_is_session_only_and_next_launch_rechecks() {
		let dir = tempfile::tempdir().unwrap();
		fs::create_dir_all(dir.path().join(".omp")).unwrap();
		fs::write(dir.path().join(".omp/mcp.json"), "{}").unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		args.trust_workspace = true;
		let launch =
			Launch::prepare(args.clone(), Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
				.await
				.unwrap();
		assert_eq!(
			launch
				.options
				.workspace_trust
				.decide(&launch.data_dir, &launch.project),
			TrustDecision::Trusted { duration: GrantDuration::Session }
		);
		assert!(!omp_ext::trust::grants_path(&launch.data_dir).exists());
		args.trust_workspace = false;
		let next = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.unwrap();
		assert_eq!(
			next
				.options
				.workspace_trust
				.decide(&next.data_dir, &next.project),
			TrustDecision::Untrusted
		);
		assert!(!omp_ext::trust::grants_path(&next.data_dir).exists());
	}

	/// Every parsed `ChatArgs` field is consumed: the lowering destructures
	/// the struct exhaustively (compile-time), and this launch sets every
	/// launch-shaped flag and checks it reached its convar, `KernelOptions`
	/// field, or launch fact.
	#[tokio::test]
	async fn every_parsed_chat_arg_reaches_its_seam() {
		let dir = tempfile::tempdir().unwrap();
		let extra = dir.path().join("extra");
		fs::create_dir_all(&extra).unwrap();
		let overlay = dir.path().join("overlay.cfg");
		fs::write(&overlay, "ai_compact_threshold 0.5\n").unwrap();
		let mut args = ChatArgs::default_interactive();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.provider = Some(Str::new_static("openai"));
		args.models = Some(SelectorList(vec![Str::new_static("openai/gpt-5:low")]));
		args.provider_session = Some(Str::new_static("psid"));
		args.project = dir.path().to_path_buf();
		args.continue_session = true;
		args.session_dir = Some(dir.path().join("sessions"));
		args.thinking = Some(ThinkingLevel::High);
		args.service_tier = Some(TierSetting::Priority);
		args.yolo = true;
		args.max_time = Some(crate::cli::CliDuration(Duration::from_secs(7)));
		args.tools = Some(crate::cli::ToolNames(vec![Str::new_static("read")]));
		args.no_lsp = true;
		args.no_pty = true;
		args.plan_yolo = true;
		args.plan_yolo_into = Some(Str::new_static("openai/gpt-5:minimal"));
		args.prewalk_into = Some(Str::new_static("openai/gpt-5"));
		args.config = vec![overlay];
		args.add_dir = vec![extra.clone()];
		args.skills = Some(SelectorList(vec![Str::new_static("rust*")]));
		args.skill = vec![extra.clone()];
		fs::write(extra.join("review.md"), "---\ndescription: Review\n---\nReview $1 closely.\n")
			.unwrap();
		fs::write(extra.join("ocean.json"), r##"{"name":"Ocean","dark":{"accent":"#0000ff"}}"##)
			.unwrap();
		fs::create_dir_all(dir.path().join("home/.o2/agent/prompts")).unwrap();
		fs::write(dir.path().join("home/.o2/agent/prompts/discovered.md"), "Discovered $ARGUMENTS")
			.unwrap();
		// SAFETY: nextest isolates tests by process; no concurrent environment readers.
		unsafe {
			std::env::set_var("OMP_CONFIG_DIR", dir.path().join("home/.o2"));
		}
		args.prompt_template = vec![extra.clone()];
		args.no_prompt_templates = true;
		args.theme = vec![extra.clone()];
		args.use_theme = Some(Str::new_static("ocean"));
		args.no_context_files = true;
		args.no_rules = true;
		args.no_title = true;
		args.advisor = true;
		args.api_key = Some(omp_core::SecretString::from("k"));
		args.prompt_cache_key = Some(Str::new_static("cache"));
		args.py_eval = true;
		args.envd_idle_timeout = Some(3);
		args.hide_thinking = true;
		args.external_thinking = true;
		args.prompt = vec![Str::new_static("hello")];
		let ctx = Arc::new(omp_con::Ctx::new());
		let launch = Launch::prepare(args, Arc::clone(&ctx), test_env(dir.path()))
			.await
			.expect("launch lowers");
		let mut session = omp_session::Session::create(
			dir.path().join("launch.oms"),
			omp_session::ComponentRegistry::standard(),
		)
		.expect("launch session");
		apply_launch_session(&ctx, &mut session, &launch).expect("session launch applies");
		assert_eq!(
			session
				.dom()
				.count("directors director[family=advisor]")
				.expect("advisor selector"),
			1,
			"--advisor engages the journal-backed Director exactly once"
		);

		assert_eq!(omp_agent::AI_COMPACT_THRESHOLD.get(&ctx), 0.5, "--config overlay ran");
		assert_eq!(omp_catalog::settings::AI_TIER_OPENAI.get(&ctx), TierSetting::Priority);
		assert!(omp_ai::settings::AI_EXTERNAL_THINKING.get(&ctx));
		assert!(omp_ai::settings::AI_ADVISOR_ENABLED.get(&ctx));
		assert!(omp_ai::settings::AI_PREWALK_ENABLED.get(&ctx));
		assert!(!omp_envd::lsp_settings::SV_LSP_ENABLED.get(&ctx));
		assert!(!omp_chat::settings::CL_SHOWTHINKING.get(&ctx));
		assert!(!omp_chat::chrome::CL_TITLE_STATE.get(&ctx));
		assert_eq!(omp_chat::settings::CL_THEME.get(&ctx), "ocean");
		assert_eq!(
			launch.theme.as_ref().map(|theme| theme.name.as_str()),
			Some("Ocean"),
			"the explicit theme fills the dark appearance slot",
		);
		assert_eq!(
			launch.light_theme.as_ref().map(|theme| theme.name.as_str()),
			Some("Ocean"),
			"the explicit theme remains fixed across appearance changes",
		);
		assert_eq!(omp_envd::SV_SKILLS_INCLUDE.get(&ctx), vec![Str::new_static("rust*")]);
		let canonical = Str::new(fs::canonicalize(&extra).unwrap().to_string_lossy());
		assert!(
			omp_envd::SV_SKILLS_CUSTOM_DIRECTORIES
				.get(&ctx)
				.contains(&canonical)
				|| omp_envd::SV_SKILLS_CUSTOM_DIRECTORIES
					.get(&ctx)
					.contains(&Str::new(extra.to_string_lossy()))
		);
		for name in [SANDBOX_READABLE_ROOTS, SANDBOX_WRITABLE_ROOTS] {
			assert!(
				ctx.get_typed::<Vec<Str>>(name)
					.unwrap()
					.contains(&canonical),
				"{name}"
			);
		}

		assert_eq!(launch.model, "openai/gpt-5");
		assert_eq!(launch.scope.len(), 1);
		assert_eq!(launch.scope[0].thinking.as_deref(), Some("low"));
		assert_eq!(launch.thinking.as_deref(), Some("high"), "--thinking outranks the scope suffix");
		assert!(launch.plan_mode);
		assert_eq!(
			launch.plan_yolo,
			Some(HandoffTarget {
				model:    Str::new_static("openai/gpt-5"),
				thinking: Some(Str::new_static("minimal")),
			})
		);
		assert_eq!(launch.prewalk.as_ref().map(|target| target.model.as_str()), Some("openai/gpt-5"));
		assert!(launch.resuming);
		assert_eq!(launch.max_time, Some(Duration::from_secs(7)));
		assert_eq!(launch.prompt, vec![Str::new_static("hello")]);
		assert_eq!(launch.sessions_dir, Some(dir.path().join("sessions")));
		let templates = launch
			.templates
			.templates
			.iter()
			.map(|template| template.name.as_str())
			.collect::<Vec<_>>();
		assert_eq!(
			templates,
			["review"],
			"--prompt-template loads; --no-prompt-templates suppresses discovery"
		);
		assert_eq!(
			launch
				.templates
				.expand_line("/review src/lib.rs")
				.as_deref(),
			Some("Review src/lib.rs closely.")
		);
		let theme = launch
			.theme
			.as_ref()
			.expect("--theme file selected by cl_theme");
		assert_eq!(theme.name, "Ocean");
		assert_eq!(
			theme.for_appearance(omp_tui::Appearance::Dark).accent,
			omp_tui::Color::Rgb(0, 0, 255)
		);

		let options = &launch.options;
		assert!(options.continue_session);
		assert_eq!(options.sessions_dir, Some(dir.path().join("sessions")));
		assert_eq!(options.tools.as_deref(), Some(&[Str::new_static("read")][..]));
		assert!(options.no_pty);
		assert!(options.py_eval);
		assert_eq!(options.spawn_idle_timeout, Some(3));
		assert!(options.api_key.is_some());
		assert_eq!(options.approval_mode, Some(omp_contract::posture::ApprovalMode::Yolo));
		assert!(options.model_override);
		assert_eq!(options.provider.as_ref().map(|provider| provider.as_str()), Some("openai"));
		assert_eq!(options.prompt_cache_key.as_deref(), Some("cache"));
		assert_eq!(options.provider_session.as_deref(), Some("psid"));
		assert!(!options.prompt.include_context_files);
		assert!(!options.prompt.include_rules, "--no-rules reaches the prompt policy");
		assert_eq!(options.prompt.additional_roots, vec![fs::canonicalize(&extra).unwrap()]);
	}

	/// The launch names, once each, every unapproved plugin command and every
	/// hook on an event omp does not run; chat posts each as a notice, print
	/// mode writes each as a `warning:` line on stderr.
	#[tokio::test]
	async fn plugin_warnings_name_blocked_commands_and_unsupported_hook_events_once() {
		use omp_ext::claude_plugin::{InstallScope, InstalledPluginEntry, InstalledPluginsRegistry};

		let dir = tempfile::tempdir().unwrap();
		let env = test_env(dir.path());
		let root = dir.path().join("plugins/hooky");
		fs::create_dir_all(root.join("hooks")).unwrap();
		fs::create_dir_all(root.join(".claude-plugin")).unwrap();
		fs::write(
			root.join("hooks/hooks.json"),
			r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"end"}]}],
				"CwdChanged":[{"hooks":[{"type":"command","command":"cwd"}]}]}}"#,
		)
		.unwrap();
		fs::write(
			root.join(".claude-plugin/plugin.json"),
			r#"{"name":"hooky","hooks":{"CwdChanged":[{"hooks":[{"type":"command","command":"again"}]}]}}"#,
		)
		.unwrap();
		let mut registry = InstalledPluginsRegistry::default();
		registry
			.plugins
			.insert(Str::new_static("hooky@m"), vec![InstalledPluginEntry {
				scope:          InstallScope::User,
				install_path:   root,
				version:        Str::new_static("1.0.0"),
				installed_at:   Str::new_static("2026-01-01T00:00:00Z"),
				last_updated:   Str::new_static("2026-01-01T00:00:00Z"),
				git_commit_sha: None,
				enabled:        true,
			}]);
		fs::create_dir_all(env.data_dir.join("plugins")).unwrap();
		fs::write(
			env.data_dir.join("plugins/installed_plugins.json"),
			serde_json::to_string(&registry).unwrap(),
		)
		.unwrap();
		let project = dir.path().join("project");
		fs::create_dir_all(&project).unwrap();
		let mut args = ChatArgs::default_interactive();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.project = project;
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), env)
			.await
			.expect("launch lowers");
		// The host's own Claude Code installs may add warnings of their own.
		let warnings = launch
			.plugin_warnings()
			.map(ToString::to_string)
			.filter(|warning| warning.contains("hooky@m"))
			.collect::<Vec<_>>();
		assert_eq!(warnings.len(), 2, "{warnings:#?}");
		assert!(
			warnings[0].contains("SessionEnd") && warnings[0].contains("omp ext trust hooky@m"),
			"the mapped hook awaits approval: {}",
			warnings[0]
		);
		assert!(
			warnings[1].contains("plugin `hooky@m`")
				&& warnings[1].contains("CwdChanged")
				&& warnings[1].contains("is not supported by omp; this hook will not run"),
			"{}",
			warnings[1]
		);
		// Once, after them: how to load a plugin from a local directory.
		let hint = launch
			.plugin_dir_hint()
			.expect("a blocked command names the local-directory route");
		assert!(hint.contains("`--plugin-dir <path>`"), "{hint}");
		assert!(hint.contains("--approve-commands"), "{hint}");
		// Chat also offers approving them in place.
		let approve = launch
			.chat_approval_hint()
			.expect("chat offers in-place approval");
		// (The host's own Claude Code installs may add blocked commands.)
		assert!(approve.contains("did not run: approve"), "{approve}");
		assert!(
			approve.contains("`/plugins approve`") && approve.contains("`/restart`"),
			"{approve}"
		);
	}

	#[tokio::test]
	async fn launch_inputs_keep_positional_turns_and_context_boundaries() {
		let dir = tempfile::tempdir().unwrap();
		fs::write(dir.path().join("note.txt"), "file body").unwrap();
		let mut args = ChatArgs::default_interactive();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.project = dir.path().to_path_buf();
		args.prompt =
			vec![Str::new_static("@note.txt"), Str::new_static("first"), Str::new_static("second")];
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.expect("launch lowers");
		let inputs =
			launch_input::prepare(&launch, Some(Str::new_static("pipe body")), vec![Str::new_static(
				"third",
			)])
			.expect("launch inputs");
		let path = fs::canonicalize(dir.path().join("note.txt")).unwrap();
		assert_eq!(
			inputs.first.expect("first").text,
			Str::new(format!(
				"pipe body\n<file name=\"{}\">\nfile body\n</file>\nfirst",
				path.display()
			))
		);
		assert_eq!(inputs.follow_ups, [Str::new_static("second"), Str::new_static("third")]);
	}

	#[tokio::test]
	async fn prompt_templates_are_discovered_and_expand_the_initial_prompt() {
		let dir = tempfile::tempdir().unwrap();
		fs::create_dir_all(dir.path().join("home/.o2/agent/prompts")).unwrap();
		fs::write(dir.path().join("home/.o2/agent/prompts/fix.md"), "Fix $1 then run $2\n").unwrap();
		// SAFETY: nextest isolates tests by process; no concurrent environment readers.
		unsafe {
			std::env::set_var("OMP_CONFIG_DIR", dir.path().join("home/.o2"));
		}
		fs::create_dir_all(dir.path().join(".omp/prompts")).unwrap();
		fs::write(dir.path().join(".omp/prompts/plain.md"), "Plain body\n").unwrap();
		let mut args = ChatArgs::default_interactive();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.project = dir.path().to_path_buf();
		args.prompt = vec![Str::new_static("/fix lib.rs tests"), Str::new_static("follow-up")];
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.expect("launch lowers");
		let inputs = launch_input::prepare(&launch, None, Vec::new()).expect("launch inputs");
		assert_eq!(
			inputs.first.as_ref().map(|input| input.text.as_str()),
			Some("Fix lib.rs then run tests")
		);
		assert_eq!(inputs.follow_ups, [Str::new_static("follow-up")]);
		assert_eq!(
			launch
				.templates
				.expand_line("/plain extra words")
				.as_deref(),
			Some("Plain body\n\nextra words"),
			"unreferenced words are appended"
		);
		assert!(launch.theme.is_none(), "stock dark palette without --theme or cl_theme");
		assert!(launch.light_theme.is_none(), "stock light palette without --theme or cl_theme");

		let ctx = omp_chat::HostMailbox::new()
			.attach(omp_con::Ctx::builder())
			.build();
		let reserved = omp_chat::commands::prompts::register(
			&ctx,
			Arc::new(InteractivePrompts {
				templates: Arc::clone(&launch.templates),
				skills:    Arc::clone(&launch.skills),
			}),
		);
		assert!(reserved.is_empty(), "{reserved:?}");
		ctx.run("fix a b").unwrap();
		let posted = ctx
			.user::<omp_chat::HostMailbox>()
			.unwrap()
			.drain()
			.find_map(|action| match action {
				omp_chat::HostAction::Command(omp_chat::commands::CommandAction::Prompt { text }) => {
					Some(text)
				},
				_ => None,
			});
		assert_eq!(posted.as_deref(), Some("Fix a then run b"));
	}

	#[test]
	fn archived_dark_and_light_names_resolve_independently() {
		let dir = tempfile::tempdir().unwrap();
		let themes = dir.path().join("home/.o2/agent/themes");
		fs::create_dir_all(&themes).unwrap();
		fs::write(
			themes.join("night.json"),
			r##"{"name":"Night","dark":{"accent":"#111111"},"light":{"accent":"#121212"}}"##,
		)
		.unwrap();
		fs::write(
			themes.join("day.json"),
			r##"{"name":"Day","dark":{"accent":"#dddddd"},"light":{"accent":"#eeeeee"}}"##,
		)
		.unwrap();
		let ctx = omp_con::Ctx::new();
		omp_chat::settings::CL_THEME_DARK
			.set(&ctx, Str::new_static("night"))
			.unwrap();
		omp_chat::settings::CL_THEME_LIGHT
			.set(&ctx, Str::new_static("day"))
			.unwrap();

		let (dark, light, _) =
			resolve_theme(&ctx, &[], &dir.path().join("home/.o2"), dir.path()).unwrap();
		let mut ui = omp_tui::UiContext::default().with_appearance_palettes(dark, light);
		assert_eq!(ui.theme.accent, omp_tui::Color::Rgb(0x11, 0x11, 0x11));
		assert!(ui.apply_appearance(omp_tui::Appearance::Light));
		assert_eq!(
			ui.theme.accent,
			omp_tui::Color::Rgb(0xee, 0xee, 0xee),
			"the persisted light name selects a different palette",
		);
		assert!(ui.apply_appearance(omp_tui::Appearance::Dark));
		assert_eq!(
			ui.theme.accent,
			omp_tui::Color::Rgb(0x11, 0x11, 0x11),
			"the persisted dark name survives a terminal appearance round trip",
		);
	}

	#[tokio::test]
	async fn unknown_theme_name_keeps_the_stock_palette_and_broken_theme_file_fails() {
		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.project = dir.path().to_path_buf();
		args.use_theme = Some(Str::new_static("nope"));
		let launch =
			Launch::prepare(args.clone(), Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
				.await
				.expect("launch lowers");
		assert!(launch.theme.is_none());
		assert!(launch.light_theme.is_none());

		let broken = dir.path().join("broken.json");
		fs::write(&broken, "{").unwrap();
		args.use_theme = None;
		args.theme = vec![broken];
		let error =
			match Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path())).await {
				Ok(_) => panic!("a broken explicit theme is an error"),
				Err(error) => error,
			};
		assert!(error.to_string().contains("invalid theme"), "{error}");
	}

	#[test]
	fn no_prewalk_disables_a_configured_prewalk() {
		let ctx = omp_con::Ctx::new();
		omp_ai::settings::AI_PREWALK_ENABLED
			.set(&ctx, true)
			.unwrap();
		apply_launch_convars(&ctx, &LaunchConvars {
			hide_thinking:     false,
			service_tier:      None,
			external_thinking: false,
			advisor:           false,
			prewalk:           Some(false),
			no_lsp:            false,
			no_skills:         true,
			skills:            Vec::new(),
			skill:             &[],
			use_theme:         None,
			no_title:          false,
			add_dir:           &[],
		})
		.unwrap();
		assert!(!omp_ai::settings::AI_PREWALK_ENABLED.get(&ctx));
		assert!(!omp_envd::SV_SKILLS_ENABLED.get(&ctx));
	}

	#[test]
	fn models_scope_orders_by_pattern_and_keeps_the_thinking_suffix() {
		let catalog = embedded();
		let settings = ModelSettings::default();
		let (scoped, scope) = model_scope(catalog.as_ref(), &settings, &[
			Str::new_static("openai/gpt-5:low"),
			Str::new_static("openai/gpt-5*"),
		]);
		assert_eq!(scope[0].key, "openai/gpt-5");
		assert_eq!(scope[0].thinking.as_deref(), Some("low"));
		assert!(scope.len() > 1, "the glob admits the gpt-5 family");
		assert!(
			scope
				.iter()
				.all(|entry| entry.key.starts_with("openai/gpt-5"))
		);
		assert!(!roles::model_selector_allowed(
			catalog.as_ref(),
			&scoped,
			"anthropic/claude-sonnet-4-5"
		));
	}

	#[tokio::test]
	async fn models_scope_pins_the_first_scoped_model_and_its_thinking_without_model() {
		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		args.models = Some(SelectorList(vec![Str::new_static("openai/gpt-5:minimal")]));
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.unwrap();
		assert_eq!(launch.model, "openai/gpt-5");
		assert!(!launch.options.model_override);
		assert_eq!(launch.thinking.as_deref(), Some("minimal"));
		assert_eq!(launch.cycle(), vec![(
			Str::new_static("openai/gpt-5"),
			Str::new_static("openai/gpt-5"),
			Some(Str::new_static("minimal"))
		)]);
	}

	#[tokio::test]
	async fn launch_without_configured_default_uses_catalog_fallback() {
		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.unwrap();
		assert!(
			embedded()
				.model(&omp_catalog::ModelKey::from(launch.model.as_str()))
				.is_some(),
			"fallback must be a catalog model, got {}",
			launch.model
		);
		assert!(!launch.options.model_override);
	}

	/// A remembered default the launch snapshot does not list yet (a
	/// discovered model whose cache expired) neither fails the launch nor
	/// becomes a silent substitute: the kernel settles it after discovery.
	#[tokio::test]
	async fn a_remembered_default_missing_before_discovery_is_settled_by_the_kernel() {
		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		let ctx = Arc::new(omp_con::Ctx::new());
		ctx.exec(
			"ai_model_roles {default easycliproxy/discovered-later}",
			omp_con::Source::Config(Str::new_static("config.cfg")),
		)
		.unwrap();
		let launch = Launch::prepare(args, ctx, test_env(dir.path()))
			.await
			.unwrap();
		assert_eq!(
			launch.options.launch_model,
			omp_driver::headless::kernel::LaunchModelPolicy::RememberedDefault
		);
		assert!(
			embedded()
				.model(&omp_catalog::ModelKey::from(launch.model.as_str()))
				.is_some(),
			"the pre-discovery guess is a listed fallback, got {}",
			launch.model
		);

		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		args.model = Some(Str::new_static("openai/gpt-5"));
		let launch = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.unwrap();
		assert_eq!(
			launch.options.launch_model,
			omp_driver::headless::kernel::LaunchModelPolicy::Selected,
			"an explicit --model is final"
		);
	}

	#[tokio::test]
	async fn unresolvable_plan_yolo_target_fails_and_prewalk_target_disarms() {
		let dir = tempfile::tempdir().unwrap();
		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.plan_yolo = true;
		args.plan_yolo_into = Some(Str::new_static("nope/none"));
		let error = Launch::prepare(args, Arc::new(omp_con::Ctx::new()), test_env(dir.path()))
			.await
			.err()
			.expect("plan-yolo target must resolve");
		assert!(error.to_string().contains("--plan-yolo-into"));

		let mut args = ChatArgs::default_interactive();
		args.project = dir.path().to_path_buf();
		args.model = Some(Str::new_static("openai/gpt-5"));
		args.prewalk_into = Some(Str::new_static("nope/none"));
		let ctx = Arc::new(omp_con::Ctx::new());
		let launch = Launch::prepare(args, Arc::clone(&ctx), test_env(dir.path()))
			.await
			.unwrap();
		assert!(launch.prewalk.is_none());
		assert!(!omp_ai::settings::AI_PREWALK_ENABLED.get(&ctx), "disarmed, not armed blind");
	}

	#[test]
	fn plan_yolo_engages_the_plan_director_with_its_handoff_target() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("session.oms");
		let mut session =
			omp_session::Session::create(&path, omp_session::ComponentRegistry::standard()).unwrap();
		let target = HandoffTarget { model: Str::new_static("openai/gpt-5"), thinking: None };
		apply_launch_plan(&mut session, true, Some(&target)).unwrap();
		let dom = session.dom();
		let handle = dom
			.select("directors director[family=plan]")
			.unwrap()
			.next()
			.expect("plan engaged");
		let node = dom.get(handle).unwrap();
		assert_eq!(
			omp_agent::state_str(node, "yolo_into").as_deref(),
			Some("openai/gpt-5"),
			"the Plan director restores its hand-off target from this prop (plan.rs from_node)"
		);
		// Idempotent: a second engage keeps the single frame.
		apply_launch_plan(&mut session, true, None).unwrap();
		assert_eq!(
			session
				.dom()
				.select("directors director[family=plan]")
				.unwrap()
				.count(),
			1
		);
	}
}

/// `--plan-mode` / `--plan-yolo`: engages the plan Director before the first
/// turn; `--plan-yolo` arms its approval hand-off to `yolo`: plan,
/// auto-approve the proposal, switch to the target, and keep going.
pub(crate) fn apply_launch_plan(
	session: &mut omp_session::Session,
	plan_mode: bool,
	yolo: Option<&HandoffTarget>,
) -> Result<(), omp_agent::DirectorError> {
	if !plan_mode {
		return Ok(());
	}
	let mut plan = omp_agent::directors::plan::Plan::new(omp_chat::commands::plan::DEFAULT_PLAN);
	if let Some(target) = yolo {
		plan = plan.with_yolo(target.model.clone(), target.thinking.clone());
	}
	engage_plan(session, plan)
}

fn engage_plan(
	session: &mut omp_session::Session,
	plan: omp_agent::directors::plan::Plan,
) -> Result<(), omp_agent::DirectorError> {
	const PLAN: &str = "plan";
	let registry = omp_agent::DirectorRegistry::standard();
	let mut stack = omp_agent::DirectorStack::from_dom(session.dom(), &registry);
	if let Some((_, node)) = omp_agent::find_director(session.dom(), PLAN) {
		if omp_agent::director_status(node) == Some("paused") {
			stack.resume(session, PLAN)?;
		}
		return Ok(());
	}
	stack.engage(session, Box::new(plan)).map(drop)
}

/// Engages or resumes the plan Director, or pauses its journaled subtree
/// between turns. Approval exits it through the generic
/// Director command; a pause deliberately preserves plan and child state.
pub(crate) fn set_plan_mode(
	session: &mut omp_session::Session,
	engage: bool,
) -> Result<(), omp_agent::DirectorError> {
	const PLAN: &str = "plan";
	let registry = omp_agent::DirectorRegistry::standard();
	let mut stack = omp_agent::DirectorStack::from_dom(session.dom(), &registry);
	if engage {
		return engage_plan(
			session,
			omp_agent::directors::plan::Plan::new(omp_chat::commands::plan::DEFAULT_PLAN),
		);
	}
	stack.pause(session, PLAN)?;
	Ok(())
}

/// Guarantees a failed turn leaves a visible `<notice kind=error>` in its
/// turn: a no-op when the kernel already journaled one, otherwise the error
/// chain is appended and any open assistant is closed.
#[cfg(any(unix, windows))]
pub(crate) fn record_turn_failure(
	session: &mut omp_session::Session,
	error: &omp_agent::KernelError,
) -> Result<(), omp_session::SessionError> {
	use omp_dom::{KnownTag, NodeSpec, Op, PropId, Tag, Value};
	tracing::warn!(%error, "turn failed");
	let dom = session.dom();
	let Some(turn) = dom.children(dom.body()).last().copied() else {
		return Ok(());
	};
	let already = dom
		.children(turn)
		.last()
		.and_then(|handle| dom.get(*handle))
		.is_some_and(|node| {
			node.tag == Tag::Known(KnownTag::Notice)
				&& node.prop(&PropId::Kind.into()).and_then(Value::as_str) == Some("error")
		});
	if already {
		return Ok(());
	}
	let _ = session.assistant_end("error");
	let mut text = error.to_string();
	let mut source = std::error::Error::source(error);
	while let Some(cause) = source {
		text.push_str("\n  caused by: ");
		text.push_str(&cause.to_string());
		source = cause.source();
	}
	let Some(cause) = session.head() else {
		return Ok(());
	};
	session.patch(omp_dom::Txn {
		cause,
		label: Some(Str::new_static("chat.turn-failure")),
		ops: vec![Op::Ins {
			parent: turn,
			after:  session.dom().children(turn).last().copied(),
			node:   NodeSpec::new(KnownTag::Notice)
				.with_prop(PropId::Kind, Value::Str(Str::new_static("error")))
				.with_content(Str::new(text)),
		}],
	})?;
	Ok(())
}

/// Reports the platform limitation before touching project state.
#[cfg(not(any(unix, windows)))]
pub(crate) async fn run(
	_args: ChatArgs,
	_start: ChatStart,
	_presentation: ChatPresentation,
) -> miette::Result<()> {
	Err(miette!("interactive chat is not supported on this platform"))
}
