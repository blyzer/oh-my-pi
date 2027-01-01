//! The programs that an ordinary agent session can start outside omp's sandbox.
//!
//! The sandbox holds what the session's `bash` runs. MCP, language and debug
//! servers, direnv, the browser, Obsidian and git's credential helpers are
//! programs of the user that omp starts beside it, without a sandbox. A session
//! under `omp_tools::roster::SelectedRoster::confined` starts none of them; the
//! record of any other session names them.
//!
//! That record also names the extension hosts, which the caller of [`programs`]
//! adds because it is the one that loads extensions. They run in a sandbox of
//! their own, whose limits are the grants of the extension and not those of the
//! session.

use std::path::Path;

use omp_con::Ctx;
use omp_core::{Str, dirs::DataDirError, sf};

use crate::{
	ActiveContentInputs,
	docserver::{
		dap_adapter::{DapAdapterRegistry, builtin_adapters, resolve_adapter_command},
		dap_config::{discover_dap_sources, load_dap_config},
		lsp_config::{discover_lsp_sources, load_lsp_config},
	},
	exec_settings::{DirenvMode, ShellSettings},
	lsp_settings::LspSettings,
	mcp::{McpConfigPaths, load_resolved_config, settings::McpSettings},
};

/// Names what a session in `root` can start outside the sandbox: every
/// configured MCP server, and each other helper whose program is installed.
///
/// A configuration that does not load counts as all of its kind, so a broken
/// file never makes the list look shorter than it is.
pub fn programs(
	root: &Path,
	con: &Ctx,
	content: &ActiveContentInputs,
) -> Result<Vec<Str>, DataDirError> {
	let user_root = omp_core::dirs::user_config_root()?;
	let trust = content.workspace_trust;
	let mut programs = Vec::new();

	let paths = McpConfigPaths::new(&user_root, root)
		.with_agent_plugin_roots(content.agent_plugin_roots.clone())
		.with_claude_plugins(content.claude_plugins.clone())
		.with_command_approvals(content.command_approvals.clone());
	match load_resolved_config(paths, McpSettings::from_con(con, trust).project_config) {
		Ok(config) => {
			programs.extend(config.servers.keys().map(|name| sf!("MCP server {name}")));
		},
		Err(_) => programs.push(Str::new_static("MCP servers")),
	}

	let lsp = LspSettings::from_con(con);
	let project_bins = lsp.project_binaries.then_some(root);
	let installed = |command: &str| resolve_adapter_command(command, project_bins).is_some();
	if lsp.enabled {
		let config =
			discover_lsp_sources(Some(&user_root), root, trust, Vec::new(), &content.claude_plugins)
				.and_then(|found| load_lsp_config(&found.sources));
		match config {
			Ok(config) => programs.extend(
				config
					.servers
					.values()
					.filter(|server| !server.disabled.value && installed(&server.command.value))
					.map(|server| sf!("language server {}", server.name)),
			),
			Err(_) => programs.push(Str::new_static("language servers")),
		}
	}

	let adapters =
		discover_dap_sources(Some(&user_root), root, trust, Vec::new(), &content.claude_plugins)
			.and_then(|found| load_dap_config(builtin_adapters(), &found.sources));
	match adapters {
		Ok(adapters) => programs.extend(
			adapters
				.values()
				.filter(|adapter| installed(&adapter.command.value))
				.map(|adapter| sf!("debug adapter {}", adapter.name)),
		),
		Err(_) => programs.push(Str::new_static("debug adapters")),
	}
	if DapAdapterRegistry::with_builtins()
		.discover_js_debug_from_env(root)
		.is_some()
	{
		programs.push(Str::new_static("debug adapter js-debug"));
	}

	if ShellSettings::from_con(con).direnv != DirenvMode::Off
		&& root
			.ancestors()
			.any(|directory| directory.join(".envrc").is_file())
		&& resolve_adapter_command("direnv", None).is_some()
	{
		programs.push(Str::new_static("direnv"));
	}
	#[cfg(feature = "cap-browser")]
	if crate::browser_daemon::BrowserSettings::from_con(con).enabled {
		programs.push(Str::new_static("browser"));
	}
	if omp_tools::settings::SV_VAULT_ENABLED.get(con) {
		programs.push(Str::new_static("obsidian"));
	}
	if has_credential_helper(root) {
		programs.push(Str::new_static("git credential helpers"));
	}
	Ok(programs)
}

/// Whether git asks a credential helper for some host in `root`. The forge
/// tools and `issue://` and `pr://` reads look up a login that way.
fn has_credential_helper(root: &Path) -> bool {
	let args = ["config", "--get-regexp", r"^credential\.(.*\.)?helper$"].map(str::to_owned);
	match omp_vcs::git::run_sync(root, &args) {
		// `key value` on each line; an entry without a value only resets the
		// ones before it.
		Ok(output) if output.exit_code == 0 => output.stdout.lines().any(|line| {
			line
				.split_once(' ')
				.is_some_and(|(_, value)| !value.trim().is_empty())
		}),
		// 1 is git's answer for no match. Any other code is a configuration that
		// does not load.
		Ok(output) => output.exit_code != 1,
		// Without git nothing asks a helper.
		Err(_) => false,
	}
}
