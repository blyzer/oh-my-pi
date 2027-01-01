#![recursion_limit = "256"]

//! Production application CLI, TUI, and command dispatch.

pub mod acp_client;
mod acp_events;
pub mod acp_mode;
pub mod adw_cmd;
pub mod anonymize_cmd;
pub mod attach_cmd;
pub mod audio_coordinator;
pub mod auth_broker_cmd;
pub mod auth_cli;
pub mod auth_gateway_cmd;
pub mod bench_cmd;
#[cfg(feature = "cap-browser")]
pub mod browser_relay_cmd;
pub mod chat_cmd;
/// Session-owning controller behind `omp chat`.
#[cfg(any(unix, windows))]
pub(crate) mod chat_control;
/// Application feeds behind the chat host's dashboards and account commands.
pub mod chat_services;
/// Push-to-talk capture and recognition for `omp chat`.
pub mod chat_voice;
pub mod cleanse_cmd;
pub mod cli;
pub mod collab_cmd;
pub mod commit_cmd;
pub mod complete_cmd;
pub mod completions;
pub mod compress_cmd;
pub mod config_cmd;
pub mod cursor_bridge;
pub mod daemon;
pub mod debug;
pub mod debug_logs;
pub mod diagnostics;
pub mod dry_balance_cmd;
pub mod endpoint;
pub mod entry;
mod evidence_cmd;
pub mod exit_diagnostics;
pub mod ext_cli;
pub mod gallery_cmd;
pub mod gateway_rpc;
pub mod gc_cmd;
pub mod git_cmd;
pub mod grievances_cmd;
#[cfg(feature = "gui")]
mod gui;
pub mod help_extra;
pub mod images_cmd;
mod infer_advisor;
pub mod jobs_cmd;
pub mod kb_cmd;
pub mod keybindings;
mod live_path;
mod live_reachability;
pub mod models_cmd;
pub(crate) mod pickers;
pub mod print_mode;
pub mod profile_alias;
pub mod progress_reporter;
pub mod ps_cmd;
pub mod render_cmd;
pub mod rpc_mode;
pub mod rules_cmd;
#[cfg(feature = "local-tts")]
pub mod say_cmd;
/// Process- and presentation-level setting convars.
pub mod settings;
/// Feature-disabled local speech command.
#[cfg(not(feature = "local-tts"))]
pub mod say_cmd {
	use crate::cli::SayArgs;

	/// Reports that local speech synthesis was excluded from this build.
	pub async fn run(_args: SayArgs) -> miette::Result<()> {
		Err(miette::miette!("local speech synthesis is not built; rerun with `--features local-tts`"))
	}
}
pub mod session_import;
#[cfg(any(unix, windows))]
mod session_runner;
pub mod setup_cmd;
pub mod share_cmd;
pub mod shell_cmd;
pub mod smoke_test;
pub mod spec;
pub mod ssh_cmd;
pub mod standalone_tool_cmd;
pub mod startup_notice;
mod startup_update;
pub mod stats_cmd;
pub mod theme_watcher;
pub mod tiny_models_cmd;
pub mod token_cmd;
pub mod tool_installer;
pub mod trust_cmd;
pub mod update_cmd;
pub mod usage_cmd;
pub mod usage_error;
pub mod voice;
pub mod welcome_facts;
pub mod worktree_cmd;

use std::path::{Path, PathBuf};

pub use miette::{IntoDiagnostic, Report, Result};

/// Renders an error cause once into user-facing text at this presentation
/// boundary (ADR 0035 / PR #411 pattern).
pub(crate) fn fault(cause: impl std::fmt::Display) -> omp_core::Str {
	omp_core::sf!("{cause}")
}

/// Renders an error `cause` prefixed by `context` once into user-facing text
/// at this presentation boundary (ADR 0035 / PR #411 pattern).
pub(crate) fn fault_in(
	context: impl std::fmt::Display,
	cause: impl std::fmt::Display,
) -> omp_core::Str {
	omp_core::sf!("{context}: {cause}")
}

/// Returns the archived command-stream configuration path for the selected
/// profile: `<config dir>/config.cfg` (`~/.o2/config.cfg` by default,
/// `~/.o2/profiles/<profile>/config.cfg` under `--profile`/`OMP_PROFILE`,
/// `OMP_CONFIG_DIR` overrides the root).
///
/// # Errors
///
/// Returns a directory error when no home directory is set or the selected
/// profile is invalid.
pub fn config_path() -> std::result::Result<PathBuf, omp_core::dirs::DataDirError> {
	Ok(omp_driver::cfg::CfgFiles::new(None)?.user_path("config"))
}

/// Builds the process control context from user and exact-project cfg files.
///
/// The default bind cfg ([`omp_driver::keybindings::DEFAULT_BINDS`]) executes
/// first, then user configuration, then `<project>/.omp/config.cfg` overlays
/// it with project authority: only `set` and `reset` of convars that carry
/// [`omp_con::VarFlags::PROJECT`], held in a layer `writecfg` never persists.
/// Every other overlay statement is reported as a warning and skipped.
pub fn process_ctx(project_root: &Path) -> Result<omp_con::Ctx> {
	process_ctx_with(project_root, omp_con::Ctx::builder())
}

/// The process console for the current working directory, as [`process_ctx`]
/// resolves it.
pub fn current_process_ctx() -> Result<omp_con::Ctx> {
	let cwd = std::env::current_dir().into_diagnostic()?;
	process_ctx(&cwd)
}

/// Opens the credential store under the process console, so that
/// `sv_auth_refresh_send_marker` governs every refresh this process sends (ADR
/// 0078 S4). Production openers go through here, not the default policy.
pub fn open_process_credential_store(
	database: impl AsRef<Path>,
) -> Result<std::sync::Arc<omp_ai::auth::CredentialStore>> {
	// The console decides the key source and the send marker, so a process
	// that cannot read its configuration fails closed here. Name the root it
	// was reading: the underlying I/O error carries no path.
	let ctx = current_process_ctx().map_err(|error| {
		let root = omp_core::dirs::user_config_root().map_or_else(
			|_| "the user config root".to_owned(),
			|root| format!("`{}`", root.display()),
		);
		error.wrap_err(format!(
			"reading the process configuration under {root} before opening the credential store"
		))
	})?;
	omp_driver::registry::open_credential_store_from_con(database, &ctx).into_diagnostic()
}

/// [`process_ctx`] over a caller-prepared builder (reply sink, user objects).
///
/// The [`omp_driver::cfg::CfgFiles`] resolver stays installed as the
/// context's loader and saver, so `exec <profile>` and `writecfg` (model
/// picker, `/settings`, `omp config set`) work for the whole process life
/// ADR 0014), reading `<user>/<name>.cfg` plus the `<project>/.omp`
/// overlay (restricted as above) and writing the user file atomically.
pub fn process_ctx_with(project_root: &Path, builder: omp_con::CtxBuilder) -> Result<omp_con::Ctx> {
	let files = omp_driver::cfg::CfgFiles::new(Some(project_root)).into_diagnostic()?;
	let saver = files.clone();
	let ctx = builder
		.loader(files.clone())
		.saver(move |name: &str, contents: &str| omp_con::CfgSaver::save(&saver, name, contents))
		.build();
	ctx.exec(
		omp_driver::keybindings::DEFAULT_BINDS,
		omp_con::Source::Config(omp_core::Str::new_static(
			omp_driver::keybindings::DEFAULT_BINDS_NAME,
		)),
	)
	.into_diagnostic()?;
	ctx.seal_bind_defaults();
	let outcome = ctx.exec_configs(&files, None).into_diagnostic()?;
	if outcome.failed > 0 {
		tracing::warn!(
			failed = outcome.failed,
			ran = outcome.ran,
			"config.cfg contained statements this build does not understand; they were skipped"
		);
	}
	if outcome.denied > 0 {
		tracing::warn!(
			denied = outcome.denied,
			project = %project_root.display(),
			"the project's .omp cfg overlay used statements project config may not run (only project-scoped \
			 convars may be set or reset); they were skipped"
		);
	}
	Ok(ctx)
}

/// Parses process arguments and runs the selected production operation.
pub async fn run() -> Result<()> {
	cli::run().await
}
