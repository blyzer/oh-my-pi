//! Operator approval of the commands plugins launch.
//!
//! The MCP, language-server, and debug-adapter seams of the environment
//! host, and the plugin hook host ([`crate::plugin_hooks`]), each refuse a
//! plugin launch the operator has not approved
//! ([`omp_ext::claude_plugin::ClaudePlugin::admit_launch`],
//! [`CommandApprovals::admit`]). This module is the composition's view of that
//! gate: [`blocked_launches`] reports every refusal of a session's plugins up
//! front, so a launching host can name each plugin and command instead of the
//! servers and hooks silently missing; [`resolve_command_sets`] lists what
//! one plugin identity launches; and [`approve_commands`] (over
//! [`approve_launch`]) records approvals in the `omp-ext` trust domain's
//! local grant file, which the next session reads. `omp ext trust
//! --approve-command(s)` and the in-chat `/plugins approve` both approve
//! through [`approve_commands`]: one admission, one writer.
//!
//! Two kinds of plugin own launches, each under its approval identity
//! ([`PluginId`]): an installed Claude-layout plugin (its registry id,
//! `name@marketplace`, and recorded version) launches MCP servers, language
//! servers, debug adapters, and hooks; an Agent Plugins 1.0 package launches
//! the stdio MCP servers its `mcp.json` declares, under its registry id when
//! it was installed from a marketplace, else (found in a plugin directory or
//! passed with `--plugin-dir`) under its manifest `name`, at its manifest
//! `version`.

use std::{
	fmt::Write as _,
	io,
	path::{Path, PathBuf},
};

use omp_core::{
	Hash32, Str,
	dirs::{DataDirError, user_config_root},
};
use omp_envd::{
	mcp::{AgentPluginOrigin, AgentPluginRoot, McpConfigPaths, McpSettings},
	plugin_commands::AgentPluginLaunches,
};
use omp_ext::{
	claude_hooks::HookFailurePolicy,
	claude_plugin::{ClaudeCodeHome, ClaudePlugin, ClaudePlugins, PluginLayout},
	plugin_command::{
		CommandApprovals, PluginCommandBlocked, PluginId, PluginLaunch, plugin_command_digest,
		plugin_command_digest_without_terms,
	},
	trust::{
		GrantPersistenceError, GrantsFile, GrantsFileError, HookApproval, PluginCommandGrant,
		grants_path,
	},
	workspace_trust::WorkspaceTrust,
};

/// Every command `plugin` declares, as the launching seams resolve and gate
/// it: stdio MCP servers, language servers, debug adapters, then hooks.
#[must_use]
pub fn plugin_launches(plugin: &ClaudePlugin) -> Vec<PluginLaunch> {
	let mut launches = omp_envd::plugin_commands::plugin_launches(plugin);
	launches.extend(plugin.hook_launches().map(|(_, launch)| launch));
	launches
}

/// The Agent Plugins package roots a session passes to MCP discovery.
///
/// Beside the plugin directories discovery scans: every
/// `--extension`/`--plugin-dir` root that is an Agent Plugins package
/// ([`AgentPluginOrigin::Explicit`]), then every installed plugin in that
/// layout at its registry scope ([`AgentPluginOrigin::Installed`]). Only a
/// project install is project-scoped; an explicit root or a user install
/// loads whatever the workspace trust or `sv_mcp_enable_project_config`.
#[must_use]
pub fn agent_plugin_roots(
	native_roots: &[PathBuf],
	plugins: &ClaudePlugins,
) -> Vec<AgentPluginRoot> {
	native_roots
		.iter()
		.filter(|root| crate::discovery::skills::is_agent_plugin_root(root))
		.map(|root| AgentPluginRoot::explicit(root.clone()))
		.chain(
			plugins
				.plugins
				.iter()
				.filter(|plugin| plugin.layout == PluginLayout::AgentPlugins)
				.map(|plugin| AgentPluginRoot {
					root:   plugin.root.clone(),
					origin: AgentPluginOrigin::Installed {
						id:    plugin.id.clone(),
						scope: plugin.scope,
					},
				}),
		)
		.collect()
}

/// The MCP discovery inputs deciding which Agent Plugins packages a session
/// in `project_root` loads, and which of their launches are approved.
///
/// Those are the user configuration root's plugin directories, the
/// project's, the explicit [`agent_plugin_roots`], and the approvals
/// `plugins` read.
///
/// # Errors
///
/// No home directory locates the user configuration root.
pub fn agent_plugin_paths(
	project_root: &Path,
	native_roots: &[PathBuf],
	plugins: &ClaudePlugins,
) -> Result<McpConfigPaths, DataDirError> {
	Ok(McpConfigPaths::new(&user_config_root()?, project_root)
		.with_agent_plugin_roots(agent_plugin_roots(native_roots, plugins))
		.with_command_approvals(plugins.command_approvals.clone()))
}

/// Every launch a session loads that the operator has not approved.
///
/// None of them runs: each installed plugin's servers and hooks, then the
/// stdio MCP servers of each Agent Plugins package `agent_plugins`
/// discovers, as a session under the MCP discovery policy `mcp` loads them.
///
/// What MCP discovery skips under `mcp` is not reported: with project
/// configuration disabled, neither the project's Agent Plugins packages nor
/// the MCP servers of a plugin installed for the project load
/// ([`omp_envd::plugin_commands::loaded_plugin_launches`]), whatever their
/// approval.
#[must_use]
pub fn blocked_launches(
	plugins: &ClaudePlugins,
	agent_plugins: &McpConfigPaths,
	mcp: &McpSettings,
) -> Vec<PluginCommandBlocked> {
	let mut blocked = plugins
		.plugins
		.iter()
		.flat_map(|plugin| {
			omp_envd::plugin_commands::loaded_plugin_launches(plugin, mcp)
				.into_iter()
				.chain(plugin.hook_launches().map(|(_, launch)| launch))
				.filter_map(|launch| plugin.admit_launch(launch).err())
		})
		.collect::<Vec<_>>();
	blocked.extend(omp_envd::plugin_commands::blocked_agent_plugin_launches(agent_plugins, mcp));
	blocked
}

/// Every command one plugin identity launches, with the version its
/// approvals bind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginCommandSet {
	/// Approval identity: a marketplace install's `name@marketplace`, or a
	/// local Agent Plugins package's manifest name.
	pub plugin:   PluginId,
	/// Version the approval digests bind.
	pub version:  Str,
	/// Where the plugin lives.
	pub root:     PathBuf,
	/// Declared launches, as the seams gate them.
	pub launches: Vec<PluginLaunch>,
}

impl PluginCommandSet {
	/// The approval key of `launch`.
	#[must_use]
	pub fn command_digest(&self, launch: &PluginLaunch) -> Hash32 {
		plugin_command_digest(&self.plugin, &self.version, launch)
	}
}

impl From<AgentPluginLaunches> for PluginCommandSet {
	fn from(package: AgentPluginLaunches) -> Self {
		let AgentPluginLaunches { plugin, version, root, launches, kind: _ } = package;
		Self { plugin, version, root, launches }
	}
}

/// What `omp ext trust <id>` approves: the installed Claude-layout plugin
/// `id`, and every Agent Plugins package `agent_plugins` discovers under the
/// identity `id` (a marketplace install `name@marketplace`, a local package
/// its manifest name).
#[must_use]
pub fn command_sets(
	id: &PluginId<str>,
	plugins: &ClaudePlugins,
	agent_plugins: &McpConfigPaths,
) -> Vec<PluginCommandSet> {
	let mut sets = plugins
		.plugins
		.iter()
		.find(|plugin| plugin.id == *id)
		.filter(|plugin| plugin.claude_components().is_some())
		.map(|plugin| PluginCommandSet {
			plugin:   plugin.id.clone(),
			version:  plugin.version.clone(),
			root:     plugin.root.clone(),
			launches: plugin_launches(plugin),
		})
		.into_iter()
		.collect::<Vec<_>>();
	sets.extend(
		omp_envd::plugin_commands::agent_plugin_launches(agent_plugins)
			.into_iter()
			.filter(|package| package.plugin == *id)
			.map(PluginCommandSet::from),
	);
	sets
}

/// Every command the plugin identity `id` launches as a session in
/// `project`, with the Agent Plugins roots `plugin_dirs` the invocation
/// names, resolves it ([`command_sets`]) under the workspace's `trust`, with
/// the operator's current approvals.
///
/// This is the one resolution `omp ext trust` and the in-chat
/// `/plugins approve` approve from.
///
/// # Errors
///
/// No home directory locates the user configuration root.
pub fn resolve_command_sets(
	data_dir: &Path,
	project: &Path,
	plugin_dirs: &[PathBuf],
	id: &PluginId<str>,
	trust: WorkspaceTrust,
) -> Result<(Vec<PluginCommandSet>, CommandApprovals), DataDirError> {
	let plugins =
		ClaudePlugins::resolve(data_dir, project, ClaudeCodeHome::detect().as_ref(), trust);
	let agent_plugins = agent_plugin_paths(project, plugin_dirs, &plugins)?;
	let sets = command_sets(id, &plugins, &agent_plugins);
	Ok((sets, plugins.command_approvals))
}

/// Every launch a session in `project`, with the Agent Plugins roots
/// `plugin_dirs`, under the MCP policy `mcp` and the workspace's `trust`,
/// would not start ([`blocked_launches`]), resolved fresh from the
/// registries and the grant file.
///
/// # Errors
///
/// No home directory locates the user configuration root.
pub fn session_blocked_launches(
	data_dir: &Path,
	project: &Path,
	plugin_dirs: &[PathBuf],
	mcp: &McpSettings,
	trust: WorkspaceTrust,
) -> Result<Vec<PluginCommandBlocked>, DataDirError> {
	let plugins =
		ClaudePlugins::resolve(data_dir, project, ClaudeCodeHome::detect().as_ref(), trust);
	let agent_plugins = agent_plugin_paths(project, plugin_dirs, &plugins)?;
	Ok(blocked_launches(&plugins, &agent_plugins, mcp))
}

/// Which of a plugin's commands one approval request covers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandSelection<'a> {
	/// Every command the plugin currently launches (`--approve-commands`,
	/// `/plugins approve <plugin> all`).
	All,
	/// The commands with these digests, as a blocked notice names them
	/// (`--approve-command`, `/plugins approve <plugin> <digest>`).
	Digests(&'a [Hash32]),
}

impl CommandSelection<'_> {
	/// Whether it covers `launch` of `set`.
	fn covers(self, set: &PluginCommandSet, launch: &PluginLaunch) -> bool {
		match self {
			Self::All => true,
			Self::Digests(digests) => digests.contains(&set.command_digest(launch)),
		}
	}
}

/// What one approval request recorded.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ApprovedCommands {
	/// Launches now approved, with the identity each was approved under.
	pub approved:   Vec<(PluginId, PluginLaunch)>,
	/// Selected launches naming a plugin file that cannot be read: never
	/// approved ([`PluginLaunch::files`]).
	pub unreadable: Vec<(PluginId, PluginLaunch)>,
}

/// Why an approval request recorded nothing.
#[derive(Debug, thiserror::Error)]
pub enum ApproveCommandsError {
	/// Nothing this project loads carries the identity.
	#[error(
		"{plugin} is neither an installed, enabled plugin nor an Agent Plugins package this project \
		 loads"
	)]
	UnknownPlugin {
		/// The requested identity.
		plugin: PluginId,
	},
	/// A requested digest names none of the plugin's current commands.
	#[error("{plugin} declares no command with digest {digest}")]
	UnknownDigest {
		/// The requested identity.
		plugin: PluginId,
		/// The digest no command carries.
		digest: Hash32,
	},
	/// The approval would replace or weaken hooks that must run, and the
	/// operator did not confirm it.
	#[error(
		"nothing changed: this approval would replace, or let fail open, approved hooks that must \
		 run: {}; run `omp ext trust {plugin} --approve-commands` (or `--approve-command <digest>`) \
		 in a terminal and answer `y`",
		guard_names(guards)
	)]
	LiftsGuards {
		/// The requested identity.
		plugin: PluginId,
		/// The hooks it would lift.
		guards: Vec<HookApproval>,
	},
	/// The grant file could not be updated.
	#[error("the plugin command approval cannot be recorded")]
	Persist(#[from] GrantPersistenceError),
}

/// Records the operator's approval of `plugin`'s `selection` among `sets`
/// ([`resolve_command_sets`]) in the grant file under `data_dir`.
///
/// The single approval writer behind `omp ext trust --approve-command(s)`
/// and the in-chat `/plugins approve`: every requested digest must name a
/// current command (else nothing is recorded), each selected launch is
/// persisted through [`approve_launch`] under the digest the launching seams
/// check, and a launch naming a plugin file that cannot be read is reported
/// and never approved. `granted_by` records the approving channel.
///
/// # Errors
///
/// [`ApproveCommandsError`]: `sets` is empty, a digest names no command, the
/// approval would lift a mandatory hook, or the grant file cannot be written.
pub fn approve_commands(
	data_dir: &Path,
	sets: &[PluginCommandSet],
	plugin: &PluginId<str>,
	selection: CommandSelection<'_>,
	granted_by: Str,
) -> Result<ApprovedCommands, ApproveCommandsError> {
	approve_commands_as(data_dir, sets, plugin, selection, granted_by, None, &[])
}

/// [`approve_commands`], the failure of every selected hook doing
/// `on_failure` instead of what the plugin declares. Only an operator channel
/// may pass [`HookFailurePolicy::Continue`], and `confirmed`: the digests of
/// the mandatory hooks ([`lifted_guards`]) the operator agreed, at a terminal,
/// to replace or weaken.
///
/// # Errors
///
/// As [`approve_commands`].
pub fn approve_commands_as(
	data_dir: &Path,
	sets: &[PluginCommandSet],
	plugin: &PluginId<str>,
	selection: CommandSelection<'_>,
	granted_by: Str,
	on_failure: Option<HookFailurePolicy>,
	confirmed: &[Hash32],
) -> Result<ApprovedCommands, ApproveCommandsError> {
	if sets.is_empty() {
		return Err(ApproveCommandsError::UnknownPlugin { plugin: plugin.to_owned() });
	}
	if let CommandSelection::Digests(digests) = selection
		&& let Some(digest) = digests.iter().find(|digest| {
			!sets.iter().any(|set| {
				set.launches
					.iter()
					.any(|launch| set.command_digest(launch) == **digest)
			})
		}) {
		return Err(ApproveCommandsError::UnknownDigest {
			plugin: plugin.to_owned(),
			digest: *digest,
		});
	}
	let mut guards =
		lifted_guards(data_dir, sets, selection, on_failure).map_err(GrantPersistenceError::Read)?;
	guards.retain(|guard| !confirmed.contains(&guard.digest));
	if !guards.is_empty() {
		return Err(ApproveCommandsError::LiftsGuards { plugin: plugin.to_owned(), guards });
	}
	let mut outcome = ApprovedCommands::default();
	for set in sets {
		let selected = set
			.launches
			.iter()
			.filter(|launch| selection.covers(set, launch));
		for launch in selected {
			// A launch naming a plugin file that cannot be read cannot be
			// approved: its contents are part of the approval.
			if launch.files.unreadable().is_some() {
				outcome
					.unreadable
					.push((set.plugin.clone(), launch.clone()));
				continue;
			}
			let granted_by = granted_by.clone();
			approve_launch_as(data_dir, &set.plugin, &set.version, launch, granted_by, on_failure)?;
			outcome.approved.push((set.plugin.clone(), launch.clone()));
		}
		if outcome
			.approved
			.iter()
			.any(|(_, launch)| launch.hook.is_some())
		{
			supersede_hooks(data_dir, set, confirmed)?;
		}
	}
	Ok(outcome)
}

/// The operator's plugin command approvals in the grant file under
/// `data_dir`; none when it cannot be read, so every plugin launch stays
/// blocked (fail closed).
#[must_use]
pub fn command_approvals(data_dir: &Path) -> CommandApprovals {
	let path = grants_path(data_dir);
	GrantsFile::read(&path).map_or_else(
		|error| {
			tracing::warn!(
				error = &error as &(dyn std::error::Error + 'static),
				path = %path.display(),
				"plugin command approvals cannot be read; plugin commands do not run"
			);
			CommandApprovals::default()
		},
		|grants| grants.command_approvals(),
	)
}

/// Persists the operator's approval of `launch` for the plugin identity
/// `plugin` at `version` in the grant file under `data_dir`.
///
/// `granted_by` records the approving channel. A later session admits the
/// launch until the plugin's version or the launch's command, arguments,
/// environment, working directory, (for a hook) trigger, failure policy or
/// timeout, or the contents of a plugin file it names change. A launch naming
/// a plugin file that cannot be read is never admitted, approved or not.
pub fn approve_launch(
	data_dir: &Path,
	plugin: &PluginId,
	version: &Str,
	launch: &PluginLaunch,
	granted_by: Str,
) -> Result<(), GrantPersistenceError> {
	approve_launch_as(data_dir, plugin, version, launch, granted_by, None)
}

/// [`approve_launch`], the failure of a hook doing `on_failure` instead of
/// what the plugin declares.
fn approve_launch_as(
	data_dir: &Path,
	plugin: &PluginId,
	version: &Str,
	launch: &PluginLaunch,
	granted_by: Str,
	on_failure: Option<HookFailurePolicy>,
) -> Result<(), GrantPersistenceError> {
	let path = grants_path(data_dir);
	let grant = PluginCommandGrant::approve(plugin, version, launch, granted_by);
	match HookApproval::of(plugin, version, launch, on_failure) {
		Some(hook) => {
			let earlier = plugin_command_digest_without_terms(plugin, version, launch);
			GrantsFile::persist_plugin_hook(&path, grant, hook, earlier)
		},
		None => GrantsFile::persist_plugin_command(&path, grant),
	}
	.map(drop)
}

/// `set`'s current hooks that carry terms, as an approval records them.
fn current_hooks(set: &PluginCommandSet) -> Vec<HookApproval> {
	set.launches
		.iter()
		.filter_map(|launch| HookApproval::of(&set.plugin, &set.version, launch, None))
		.collect()
}

/// Whether the approved hook `old`, which the plugin no longer declares, is
/// replaced by its `current` hooks: those of the same trigger, else (the
/// matcher changed) every hook that guards tool calls, once each of them is
/// `approved`. Until then an update cannot trade one approved guard for an
/// unapproved one, and a guard with no counterpart stays required until it is
/// withdrawn.
fn is_replaced(
	old: &HookApproval,
	current: &[HookApproval],
	approved: impl Fn(&Hash32) -> bool,
) -> bool {
	if current.iter().any(|hook| hook.digest == old.digest) {
		return false;
	}
	let peers = || current.iter().filter(|hook| hook.project == old.project);
	let same_trigger = peers().any(|hook| hook.trigger == old.trigger);
	let mut heirs = peers()
		.filter(|hook| {
			if same_trigger {
				hook.trigger == old.trigger
			} else {
				old.guards_tool_calls() && hook.guards_tool_calls()
			}
		})
		.peekable();
	heirs.peek().is_some() && heirs.all(|hook| approved(&hook.digest))
}

/// The mandatory hooks that approving `selection` among `sets` would replace
/// or let fail open. [`approve_commands_as`] refuses unless the operator
/// confirmed each of them.
///
/// # Errors
///
/// The grant file cannot be read.
pub fn lifted_guards(
	data_dir: &Path,
	sets: &[PluginCommandSet],
	selection: CommandSelection<'_>,
	on_failure: Option<HookFailurePolicy>,
) -> Result<Vec<HookApproval>, GrantsFileError> {
	let grants = GrantsFile::read(&grants_path(data_dir))?;
	let approvals = grants.command_approvals();
	let mut lifted = Vec::new();
	for set in sets {
		let selected = set
			.launches
			.iter()
			.filter(|launch| launch.files.unreadable().is_none() && selection.covers(set, launch))
			.filter_map(|launch| {
				let hook = HookApproval::of(&set.plugin, &set.version, launch, on_failure)?;
				Some((launch, hook))
			})
			.collect::<Vec<_>>();
		if selected.is_empty() {
			continue;
		}
		let current = current_hooks(set);
		let approved = |digest: &Hash32| {
			selected.iter().any(|(_, hook)| hook.digest == *digest)
				|| approvals.approves(&set.plugin, digest)
		};
		lifted.extend(
			grants
				.plugin_hooks
				.iter()
				.filter(|old| old.plugin == set.plugin && old.is_mandatory())
				.filter(|old| {
					selected
						.iter()
						.any(|(_, hook)| hook.digest == old.digest && !hook.is_mandatory())
						|| is_replaced(old, &current, approved)
				})
				.cloned(),
		);
		// An approval from before hook terms has no row yet, but its hook
		// blocks all the same.
		lifted.extend(selected.iter().filter_map(|(launch, hook)| {
			let unbound = !approvals.approves(&set.plugin, &hook.digest)
				&& approvals.approves_launch(&set.plugin, &set.version, launch);
			let block = Some(HookFailurePolicy::Block);
			HookApproval::of(&set.plugin, &set.version, launch, block)
				.filter(|earlier| unbound && earlier.is_mandatory() && !hook.is_mandatory())
		}));
	}
	Ok(lifted)
}

/// `guards` for a sentence: each trigger with its digest.
#[must_use]
pub fn guard_names(guards: &[HookApproval]) -> String {
	let mut names = String::new();
	for HookApproval { trigger, digest, .. } in guards {
		if !names.is_empty() {
			names.push_str(", ");
		}
		let _ = write!(names, "`{trigger}` (digest {digest})");
	}
	names
}

/// Drops the earlier approvals that `set`'s current hooks replace
/// ([`is_replaced`]); a mandatory one only when it is among `confirmed`.
fn supersede_hooks(
	data_dir: &Path,
	set: &PluginCommandSet,
	confirmed: &[Hash32],
) -> Result<(), GrantPersistenceError> {
	let current = current_hooks(set);
	GrantsFile::update(&grants_path(data_dir), |grants| {
		let approvals = grants.command_approvals();
		let replaced = grants
			.plugin_hooks
			.iter()
			.filter(|old| old.plugin == set.plugin)
			.filter(|old| !old.is_mandatory() || confirmed.contains(&old.digest))
			.filter(|old| is_replaced(old, &current, |digest| approvals.approves(&set.plugin, digest)))
			.map(|old| old.digest)
			.collect::<Vec<_>>();
		for digest in replaced {
			grants.revoke_plugin_commands(&set.plugin, Some(&digest));
		}
	})
}

/// Withdraws the operator's approval of the command with `digest`, present or
/// missing: it no longer runs, and a mandatory hook is no longer required.
/// `sets` finds an approval from before hook terms were bound. Returns how
/// many approvals were dropped.
///
/// # Errors
///
/// The grant file cannot be written.
pub fn withdraw_command(
	data_dir: &Path,
	sets: &[PluginCommandSet],
	plugin: &PluginId<str>,
	digest: &Hash32,
) -> Result<usize, GrantPersistenceError> {
	let earlier = sets
		.iter()
		.flat_map(|set| set.launches.iter().map(move |launch| (set, launch)))
		.filter(|(set, launch)| set.command_digest(launch) == *digest)
		.filter_map(|(set, launch)| {
			plugin_command_digest_without_terms(&set.plugin, &set.version, launch)
		})
		.collect::<Vec<_>>();
	let mut dropped = 0;
	GrantsFile::update(&grants_path(data_dir), |grants| {
		dropped = std::iter::once(digest)
			.chain(&earlier)
			.map(|digest| grants.revoke_plugin_commands(plugin, Some(digest)))
			.sum();
	})?;
	Ok(dropped)
}

/// Hooks approved before failure policies existed, which now block.
///
/// Its message is what the operator reads once; [`Self::record`] then binds
/// each approval to the terms the message named.
#[derive(Debug, thiserror::Error)]
#[error(
	"plugin hooks that fail now block: when an approved PreToolUse hook cannot start, crashes, times \
	 out, prints invalid output or exits with a code other than 0 or 2, the tool call is refused \
	 (before, it ran). The usual causes are exit 1 from an error in the script and exit 127 from a \
	 program that is not installed, such as `jq`: install it, or correct the script so that it exits \
	 0 to allow a call and 2 to refuse it. This changes {}. Approvals stay valid and now also cover the timeout shown. If a hook is only advisory, let calls \
	 go ahead with `omp ext trust <plugin> --approve-command <digest> --on-failure continue`; to turn \
	 it off, use `omp ext trust <plugin> --revoke-command <digest>`; then `/restart`",
	self.names()
)]
pub struct HookMigration {
	hooks: Vec<(PluginId, Str, PluginLaunch, Hash32)>,
}

impl HookMigration {
	/// The hooks of `plugins` that only an approval without terms admits;
	/// `None` when there are none.
	#[must_use]
	pub fn pending(plugins: &ClaudePlugins) -> Option<Self> {
		let hooks = plugins
			.plugins
			.iter()
			.flat_map(|plugin| {
				plugin
					.hook_launches()
					.filter(|(_, launch)| launch.files.unreadable().is_none())
					.filter(|(_, launch)| plugin.approved_without_terms(launch))
					.map(|(_, launch)| {
						let digest = plugin.command_digest(&launch);
						(plugin.id.clone(), plugin.version.clone(), launch, digest)
					})
			})
			.collect::<Vec<_>>();
		(!hooks.is_empty()).then_some(Self { hooks })
	}

	/// Binds each approval to its hook's current terms, failing closed
	/// whatever the plugin declares, so the message is not shown again. Call
	/// it only after the operator saw the message.
	///
	/// # Errors
	///
	/// The grant file cannot be written.
	pub fn record(&self, data_dir: &Path) -> Result<(), GrantPersistenceError> {
		for (plugin, version, launch, _) in &self.hooks {
			approve_launch_as(
				data_dir,
				plugin,
				version,
				launch,
				Str::new_static("migrated"),
				Some(HookFailurePolicy::Block),
			)?;
		}
		Ok(())
	}

	/// Writes the message to `out` as a `warning:` line, then records it: how a
	/// launch without a chat tells the operator. When either fails, the
	/// message is shown again by the next launch; the hooks block regardless.
	pub fn announce(&self, data_dir: &Path, out: &mut impl io::Write) {
		if let Err(error) = writeln!(out, "warning: {self}").and_then(|()| out.flush()) {
			tracing::warn!(
				error = &error as &(dyn std::error::Error + 'static),
				"the notice about blocking plugin hooks could not be written"
			);
			return;
		}
		self.record_or_log(data_dir);
	}

	/// [`Self::record`], a failure only logged.
	pub fn record_or_log(&self, data_dir: &Path) {
		if let Err(error) = self.record(data_dir) {
			tracing::warn!(
				error = &error as &(dyn std::error::Error + 'static),
				"plugin hook approvals keep their earlier form; the notice is shown again"
			);
		}
	}

	fn names(&self) -> String {
		let mut names = String::new();
		for (plugin, _, launch, digest) in &self.hooks {
			if !names.is_empty() {
				names.push_str(", ");
			}
			let _ = write!(names, "plugin `{plugin}` hook `{}` (", launch.server);
			if let Some(terms) = &launch.hook {
				let _ = write!(names, "timeout {:?}, ", terms.timeout);
			}
			let _ = write!(names, "digest {digest})");
		}
		names
	}
}
