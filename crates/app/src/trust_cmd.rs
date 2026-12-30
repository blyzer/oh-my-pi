//! Operator workspace-trust commands over the local grant file.

use std::{
	io::{self, IsTerminal as _, Write},
	path::Path,
};

use miette::{IntoDiagnostic as _, Result};
use omp_agent::delegated::ExecutorId;
use omp_core::Str;
use omp_driver::{
	adw::definition, delegated_host::ExecutorRegistry, workspace_trust::evaluate_workspace,
};
use omp_ext::{
	external_agent::store_is_outside,
	trust::{GrantDuration, GrantScope, GrantsFile, grants_path},
	workspace_trust::{
		CanonicalHome, TrustChannel, TrustDecision, WorkspaceTrustGrant, evaluate,
		inventory::{InventoryBudget, inventory},
	},
};

use crate::{
	adw_cmd::open_host,
	cli::TrustArgs,
	evidence_cmd::{WARNING, destination, outside_data_dir, text_kind},
	process_ctx_with,
};

/// Records, revokes, denies, or inspects workspace trust.
///
/// # Errors
///
/// Returns inventory, subtree refusal, grant persistence, and output failures.
pub fn run(args: &TrustArgs) -> Result<()> {
	let data = omp_core::dirs::data_dir(None).into_diagnostic()?;
	run_with(args, &data, &CanonicalHome::current(), &mut io::stdout().lock())
}

fn run_with(
	args: &TrustArgs,
	data: &Path,
	home: &CanonicalHome,
	out: &mut impl Write,
) -> Result<()> {
	let path = grants_path(data);
	if args.revoke {
		// The rows of a workspace that is gone keep the path they were given.
		let workspace = args
			.path
			.canonicalize()
			.unwrap_or_else(|_| args.path.clone());
		if let Some(workflow) = &args.evidence_export {
			let rows = GrantsFile::revoke_evidence_exports(&path, &workspace, Some(workflow.as_str()))
				.into_diagnostic()?;
			writeln!(
				out,
				"Revoked {rows} export authorization(s) of workflow `{workflow}` in {}. The next \
				 export is refused. What was exported before cannot be called back.",
				workspace.display()
			)
			.into_diagnostic()?;
			return Ok(());
		}
		let agents = GrantsFile::revoke_external_agents(&path, &workspace, args.external.as_deref())
			.into_diagnostic()?;
		let capabilities = if args.external.is_none() {
			GrantsFile::revoke_capabilities(&path, &workspace, None).into_diagnostic()?
		} else {
			0
		};
		let exports = if args.external.is_none() {
			GrantsFile::revoke_evidence_exports(&path, &workspace, None).into_diagnostic()?
		} else {
			0
		};
		if let Some(workflow) = &args.external {
			writeln!(
				out,
				"Revoked {agents} external agent(s) of workflow `{workflow}` in {}.",
				workspace.display()
			)
			.into_diagnostic()?;
			return Ok(());
		}
		// Remove the subtree first so an exact revoke cannot leave a deny
		// solely because of the subtree being removed here.
		let subtree = GrantsFile::revoke_workspace_trust(
			&path,
			&args.path,
			GrantScope::Subtree,
			TrustChannel::Cli,
		)
		.into_diagnostic()?;
		let exact = GrantsFile::revoke_workspace_trust(
			&path,
			&args.path,
			GrantScope::Exact,
			TrustChannel::Cli,
		)
		.into_diagnostic()?;
		writeln!(
			out,
			"Revoked {}: {} trust rows removed.",
			args.path.display(),
			subtree + exact + agents + capabilities + exports
		)
		.into_diagnostic()?;
		return Ok(());
	}
	let workspace = args.path.canonicalize().into_diagnostic()?;
	if let Some(workflow) = &args.external {
		if !store_is_outside(data, &workspace) {
			return Err(miette::miette!(
				"{} lies inside the project, so nothing in it can authorize an external agent",
				path.display()
			));
		}
		return authorize_external(&path, &workspace, workflow, out);
	}
	if let Some(workflow) = &args.evidence_export {
		return authorize_export(args, data, &workspace, workflow, out);
	}
	if args.show {
		let decision = evaluate_workspace(data, &workspace);
		writeln!(out, "Workspace {}: {}", workspace.display(), decision.kind()).into_diagnostic()?;
		match decision {
			TrustDecision::Trusted { duration } => writeln!(out, "Digest match: yes ({duration})"),
			TrustDecision::DigestChanged { granted, current } => {
				writeln!(out, "Digest match: no\nGranted: {granted}\nCurrent: {current}")
			},
			TrustDecision::PinUnderSubtree { root, duration } => writeln!(
				out,
				"Covering subtree: {} ({duration}); confirmation required",
				root.display()
			),
			TrustDecision::Denied | TrustDecision::Untrusted => Ok(()),
		}
		.into_diagnostic()?;
		show_external(&path, &workspace, out)?;
		show_capabilities(&path, &workspace, out)?;
		show_exports(&path, &workspace, out)?;
		return Ok(());
	}
	if args.subtree {
		let grant = WorkspaceTrustGrant::subtree(
			&workspace,
			home,
			TrustChannel::Cli,
			GrantDuration::Persistent,
		)
		.into_diagnostic()?;
		GrantsFile::persist_workspace_subtree(&path, grant)
			.into_diagnostic()?
			.into_diagnostic()?;
		writeln!(
			out,
			"Granted subtree {}: each workspace still requires a digest-bound confirmation.",
			workspace.display()
		)
		.into_diagnostic()?;
		return Ok(());
	}
	if args.deny {
		let grant =
			WorkspaceTrustGrant::deny(&workspace, TrustChannel::Cli, GrantDuration::Persistent)
				.into_diagnostic()?;
		GrantsFile::persist_workspace_deny(&path, grant)
			.into_diagnostic()?
			.into_diagnostic()?;
		writeln!(out, "Denied workspace {}.", workspace.display()).into_diagnostic()?;
		return Ok(());
	}
	let inputs = inventory(&workspace, data, &InventoryBudget::default()).into_diagnostic()?;
	let grants = GrantsFile::read(&path).into_diagnostic()?;
	let answered = evaluate(&grants.workspace_trust, &workspace, inputs.digest(), home);
	let grant = if let TrustDecision::PinUnderSubtree { root, .. } = &answered {
		WorkspaceTrustGrant::pin(
			&workspace,
			*inputs.digest(),
			root,
			TrustChannel::Cli,
			GrantDuration::Persistent,
		)
	} else {
		WorkspaceTrustGrant::exact(
			&workspace,
			*inputs.digest(),
			TrustChannel::Cli,
			GrantDuration::Persistent,
		)
	}
	.into_diagnostic()?;
	GrantsFile::persist_workspace_trust(&path, grant, &answered, home)
		.into_diagnostic()?
		.into_diagnostic()?;
	writeln!(
		out,
		"Trusted workspace {}: {} ({} present inputs).",
		workspace.display(),
		inputs.digest(),
		inputs.present().count()
	)
	.into_diagnostic()?;
	Ok(())
}

/// Asks the user whether `workflow` may start its external agents, and records
/// the answer. Only a terminal can answer: a run, a script or a tool call has
/// none, and the sandbox keeps a command from writing the grant file.
fn authorize_external(
	path: &Path,
	workspace: &Path,
	workflow: &str,
	out: &mut impl Write,
) -> Result<()> {
	let definition = definition::load(workspace, workflow).into_diagnostic()?;
	let ctx = process_ctx_with(workspace, omp_con::Ctx::builder())?;
	let registry = ExecutorRegistry::from_ctx(&ctx);
	let mut agents = Vec::new();
	writeln!(out, "Workflow `{workflow}` in {}", workspace.display()).into_diagnostic()?;
	for phase in definition.workflow().phases() {
		let Some(executor) = definition
			.spec(&phase.name)
			.and_then(|spec| spec.external_agent())
		else {
			continue;
		};
		let agent = registry
			.external_program(&ExecutorId::new(executor.as_str()))
			.into_diagnostic()?;
		writeln!(
			out,
			"  phase `{}` starts `{executor}`: {} ({})",
			phase.name.as_str(),
			agent.program.display(),
			agent.program_digest
		)
		.into_diagnostic()?;
		if !agents.contains(&agent) {
			agents.push(agent);
		}
	}
	if agents.is_empty() {
		return Err(miette::miette!("workflow `{workflow}` starts no external agent"));
	}
	let text = definition.text_in(workspace);
	writeln!(
		out,
		"  text {}\nomp does not confine these programs and has not verified the sandbox they \
		 claim. They can read, change and send whatever your user account can.",
		text.workflow_digest
	)
	.into_diagnostic()?;
	if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
		return Err(miette::miette!("this needs your own answer: run the command in a terminal"));
	}
	write!(out, "Type yes to let this workflow start them: ").into_diagnostic()?;
	out.flush().into_diagnostic()?;
	let mut answer = String::new();
	io::stdin().read_line(&mut answer).into_diagnostic()?;
	if answer.trim() != "yes" {
		return Err(miette::miette!("nothing was authorized"));
	}
	let count = agents.len();
	GrantsFile::persist_external_agents(path, &text, agents, TrustChannel::Cli).into_diagnostic()?;
	writeln!(out, "Authorized {count} external agent(s) for workflow `{workflow}`.")
		.into_diagnostic()?;
	Ok(())
}

/// Asks the user whether runs of `workflow` may export raw evidence where there
/// is no terminal, and records the answer.
fn authorize_export(
	args: &TrustArgs,
	data: &Path,
	workspace: &Path,
	workflow: &str,
	out: &mut impl Write,
) -> Result<()> {
	let path = grants_path(data);
	if !store_is_outside(data, workspace) {
		return Err(miette::miette!(
			"{} lies inside the project, so nothing in it can authorize an export",
			path.display()
		));
	}
	if args.kinds.is_empty() {
		return Err(miette::miette!(
			"name each kind of text that may leave with --kind: feedback, detail, reference or \
			 criterion_id"
		));
	}
	if let Some(unknown) = args.kinds.iter().find(|kind| text_kind(kind).is_none()) {
		return Err(miette::miette!("`{}` is no kind of text", unknown.escape_debug()));
	}
	let output = (args.to != Path::new("-")).then_some(args.to.as_path());
	let to = destination(output).into_diagnostic()?;
	if let Some(file) = output {
		outside_data_dir(file, &omp_envd::tool_url::runs_dir(data))?;
	}
	let definition = definition::load(workspace, workflow).into_diagnostic()?;
	let model = args
		.model
		.clone()
		.unwrap_or_else(|| Str::new_static("default"));
	let host = open_host(workspace, data.to_path_buf(), model, args.model.is_some())?;
	let host = match args.exec_policy {
		Some(policy) => host.with_exec_policy(policy),
		None => host,
	};
	let binding = host.export_binding(&definition).into_diagnostic()?;
	writeln!(
		out,
		"Workflow `{}` in {}\n  text {}\n  model {}{}\n  execution policy {}\n  kinds {}\n  \
		 destination {to}",
		workflow.escape_debug(),
		workspace.display(),
		binding.text.workflow_digest,
		binding.model.escape_debug(),
		if binding.model_explicit {
			" (named)"
		} else {
			""
		},
		binding.exec_policy,
		args.kinds.join(", "),
	)
	.into_diagnostic()?;
	for program in binding
		.dependencies
		.iter()
		.flat_map(|known| &known.programs)
	{
		writeln!(
			out,
			"  external agent `{}`: {} ({})",
			program.executor.escape_debug(),
			program.program.display(),
			program.program_digest
		)
		.into_diagnostic()?;
	}
	writeln!(
		out,
		"Runs with these values may then give raw feedback and output away without asking you, when \
		 they are started with --export-evidence. A program that a check starts is not covered: it \
		 can change without a new question.\n{WARNING}"
	)
	.into_diagnostic()?;
	if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
		return Err(miette::miette!("this needs your own answer: run the command in a terminal"));
	}
	write!(out, "Type yes to allow it: ").into_diagnostic()?;
	out.flush().into_diagnostic()?;
	let mut answer = String::new();
	io::stdin().read_line(&mut answer).into_diagnostic()?;
	if answer.trim() != "yes" {
		return Err(miette::miette!("nothing was authorized"));
	}
	GrantsFile::persist_evidence_export(&path, binding, args.kinds.clone(), to, TrustChannel::Cli)
		.into_diagnostic()?;
	writeln!(out, "Allowed. `omp trust --revoke --evidence-export {workflow}` takes it back.")
		.into_diagnostic()
}

/// Lists the exports of raw evidence that the user allowed in `workspace`.
fn show_exports(path: &Path, workspace: &Path, out: &mut impl Write) -> Result<()> {
	let grants = GrantsFile::read(path).into_diagnostic()?;
	for row in &grants.evidence_exports {
		if row.text.workspace != workspace {
			continue;
		}
		let current = definition::load(workspace, &row.text.workflow)
			.is_ok_and(|definition| definition.text_in(workspace) == row.text);
		writeln!(
			out,
			"Workflow `{}` may export raw evidence without a terminal{}: {} to {}, granted {}",
			row.text.workflow.escape_debug(),
			if current {
				""
			} else {
				" (no longer: its text has changed since)"
			},
			row.kinds.join(", "),
			row.destination,
			row.granted_at
		)
		.into_diagnostic()?;
	}
	Ok(())
}

/// Lists the external agents that the user authorized in `workspace`.
fn show_external(path: &Path, workspace: &Path, out: &mut impl Write) -> Result<()> {
	let grants = GrantsFile::read(path).into_diagnostic()?;
	for row in &grants.external_agents {
		if row.text.workspace != workspace {
			continue;
		}
		let current = definition::load(workspace, &row.text.workflow)
			.is_ok_and(|definition| definition.text_in(workspace) == row.text);
		writeln!(
			out,
			"External agent `{}` for workflow `{}`{}: {} ({}), granted {}",
			row.agent.executor,
			row.text.workflow,
			if current {
				""
			} else {
				" (its text has changed since)"
			},
			row.agent.program.display(),
			row.agent.program_digest,
			row.granted_at
		)
		.into_diagnostic()?;
	}
	Ok(())
}

/// Lists what the user granted the phases of workflows in `workspace`.
fn show_capabilities(path: &Path, workspace: &Path, out: &mut impl Write) -> Result<()> {
	let grants = GrantsFile::read(path).into_diagnostic()?;
	for row in &grants.workflow_grants {
		if row.text.workspace != workspace {
			continue;
		}
		let current = definition::load(workspace, &row.text.workflow)
			.is_ok_and(|definition| definition.text_in(workspace) == row.text);
		writeln!(
			out,
			"Workflow `{}` has a grant{}, given {}:",
			row.text.workflow.escape_debug(),
			if current {
				""
			} else {
				" that no longer counts (its text has changed since)"
			},
			row.granted_at
		)
		.into_diagnostic()?;
		for held in &row.phases {
			let phase = held.phase.escape_debug();
			for path in &held.write {
				writeln!(out, "  phase `{phase}` may write in {}", path.display()).into_diagnostic()?;
			}
			for endpoint in &held.network {
				writeln!(out, "  phase `{phase}` may connect to {endpoint}").into_diagnostic()?;
			}
			for tool in &held.cache {
				writeln!(out, "  phase `{phase}` may keep a cache for {tool}").into_diagnostic()?;
			}
			if let Some(path) = &held.git {
				writeln!(out, "  phase `{phase}` may commit in {}", path.display())
					.into_diagnostic()?;
			}
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::{env, fs, path::PathBuf};

	use omp_ext::workspace_trust::{TrustBinding, WorkspaceTrustError};

	use super::*;

	struct Workspace {
		_scratch: tempfile::TempDir,
		data:     PathBuf,
		home:     CanonicalHome,
		project:  PathBuf,
	}

	impl Workspace {
		fn new() -> Self {
			let scratch = tempfile::tempdir().unwrap();
			let root = scratch.path().canonicalize().unwrap();
			let project = root.join("team/project");
			let home = root.join("home");
			let data = root.join("data");
			fs::create_dir_all(project.join(".omp")).unwrap();
			fs::create_dir(&home).unwrap();
			fs::write(
				project.join(".omp/mcp.json"),
				r#"{"mcpServers":{"local":{"command":"trust-test-server"}}}"#,
			)
			.unwrap();
			// SAFETY: nextest isolates tests by process; no concurrent environment readers.
			unsafe {
				env::set_var("HOME", &home);
				env::set_var("OMP_CONFIG_DIR", root.join("config"));
				env::set_var("OMP_DATA_DIR", &data);
				env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
			}
			Self { _scratch: scratch, data, home: CanonicalHome::resolve(Some(&home)), project }
		}

		fn args(&self) -> TrustArgs {
			TrustArgs {
				path:            self.project.clone(),
				subtree:         false,
				revoke:          false,
				deny:            false,
				show:            false,
				external:        None,
				evidence_export: None,
				kinds:           Vec::new(),
				to:              PathBuf::from("-"),
				model:           None,
				exec_policy:     None,
			}
		}

		fn command(&self, args: &TrustArgs) -> String {
			let mut out = Vec::new();
			run_with(args, &self.data, &self.home, &mut out).unwrap();
			String::from_utf8(out).unwrap()
		}
	}

	#[test]
	fn exact_grant_binds_digest_and_show_is_read_only() {
		let w = Workspace::new();
		assert!(w.command(&w.args()).contains("sha256:"));
		let before = fs::read(grants_path(&w.data)).unwrap();
		let mut show = w.args();
		show.show = true;
		assert!(w.command(&show).contains("Digest match: yes (persistent)"));
		assert_eq!(before, fs::read(grants_path(&w.data)).unwrap());
		fs::write(w.project.join(".omp/mcp.json"), "{}").unwrap();
		let report = w.command(&show);
		assert!(report.contains("digest_changed"));
		assert!(report.contains("Digest match: no\nGranted: sha256:"));
		assert_eq!(before, fs::read(grants_path(&w.data)).unwrap());
	}

	/// Only the person at a terminal can allow a raw export, and only outside
	/// the reach of the project.
	#[test]
	fn an_export_is_allowed_only_at_a_terminal_and_outside_the_project() {
		let w = Workspace::new();
		let workflows = w
			.project
			.join(omp_ext::workspace_trust::inventory::WORKFLOWS_DIR);
		fs::create_dir_all(&workflows).unwrap();
		fs::write(
			workflows.join("ship.toml"),
			"[[phase]]\nname = \"build\"\nkind = \"agent\"\nprompt = \"b\"\n",
		)
		.unwrap();
		let ask = |data: &Path, kinds: &[&'static str]| {
			let mut args = w.args();
			args.evidence_export = Some(Str::new_static("ship"));
			args.kinds = kinds.iter().copied().map(Str::new_static).collect();
			let mut out = Vec::new();
			let error = run_with(&args, data, &w.home, &mut out).expect_err("nobody answered");
			assert!(!grants_path(data).exists(), "nothing is recorded");
			(error.to_string(), String::from_utf8(out).unwrap())
		};
		let (error, shown) = ask(&w.data, &["feedback"]);
		assert!(error.contains("run the command in a terminal"), "{error}");
		for part in ["kinds feedback", "destination output", "is not covered", WARNING] {
			assert!(shown.contains(part), "{part} in {shown}");
		}
		assert!(ask(&w.data, &[]).0.contains("--kind"));
		assert!(ask(&w.data, &["everything"]).0.contains("no kind of text"));
		let inside = w.project.join("data");
		fs::create_dir(&inside).unwrap();
		assert!(ask(&inside, &["feedback"]).0.contains("inside the project"));
	}

	#[test]
	fn show_untrusted_creates_no_grant_file() {
		let w = Workspace::new();
		let mut args = w.args();
		args.show = true;
		assert!(w.command(&args).contains("untrusted"));
		assert!(!grants_path(&w.data).exists());
	}

	#[test]
	fn revoke_withholds_and_deny_is_replaced_only_by_explicit_trust() {
		let w = Workspace::new();
		w.command(&w.args());
		let mut revoke = w.args();
		revoke.revoke = true;
		assert!(w.command(&revoke).contains("1 trust rows removed"));
		assert_eq!(evaluate_workspace(&w.data, &w.project), TrustDecision::Untrusted);
		let mut deny = w.args();
		deny.deny = true;
		w.command(&deny);
		assert_eq!(evaluate_workspace(&w.data, &w.project), TrustDecision::Denied);
		w.command(&w.args());
		assert_eq!(evaluate_workspace(&w.data, &w.project), TrustDecision::Trusted {
			duration: GrantDuration::Persistent,
		});
	}

	#[test]
	fn subtree_child_requires_pin_and_revoke_cannot_fall_back_to_parent() {
		let w = Workspace::new();
		let mut subtree = w.args();
		subtree.path = w.project.parent().unwrap().to_path_buf();
		subtree.subtree = true;
		w.command(&subtree);
		assert!(matches!(
			evaluate_workspace(&w.data, &w.project),
			TrustDecision::PinUnderSubtree { .. }
		));
		let mut show = w.args();
		show.show = true;
		assert!(w.command(&show).contains("Covering subtree:"));
		w.command(&w.args());
		let rows = GrantsFile::read(&grants_path(&w.data))
			.unwrap()
			.workspace_trust;
		assert!(
			rows
				.iter()
				.any(|row| matches!(row.binding, TrustBinding::Pin { .. }))
		);
		let mut revoke = w.args();
		revoke.revoke = true;
		w.command(&revoke);
		assert_eq!(evaluate_workspace(&w.data, &w.project), TrustDecision::Denied);
		subtree.subtree = false;
		subtree.revoke = true;
		w.command(&subtree);
		assert_eq!(
			GrantsFile::read(&grants_path(&w.data))
				.unwrap()
				.workspace_trust
				.len(),
			1
		);
	}

	#[test]
	fn subtree_home_and_root_refusal_are_typed_and_write_nothing() {
		let w = Workspace::new();
		let CanonicalHome::Resolved(home) = &w.home else {
			panic!("resolved home")
		};
		for path in [home.as_path(), Path::new("/")] {
			let mut args = w.args();
			args.path = path.to_path_buf();
			args.subtree = true;
			let error = run_with(&args, &w.data, &w.home, &mut Vec::new()).unwrap_err();
			// `into_diagnostic` erases the type; the typed variant is pinned in `omp-ext`.
			let refusal = WorkspaceTrustError::SubtreeTooBroad { root: path.to_path_buf() };
			assert_eq!(error.to_string(), refusal.to_string());
			assert!(!grants_path(&w.data).exists());
		}
	}
}
