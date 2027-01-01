//! The user's authorizations for external agents that omp does not confine.
//!
//! A workflow phase may name an external agent: a program with its own loop,
//! login and sandbox. omp cannot check what that sandbox enforces, so a run
//! refuses such a phase unless the user has let this workflow start this
//! program. An [`ExternalAgentGrant`] is that answer, one `[[external_agent]]`
//! row of `<data>/ext/grants.toml`.
//!
//! `omp trust --external` writes the row after the user has answered at a
//! terminal. No setting, project file, extension manifest or tool creates one,
//! and omp's sandbox keeps commands from writing the file. The row holds for
//! one program (its canonical path and its bytes) and one workflow (its project
//! and the bytes of its file); any other program or text needs a new answer.

use std::{
	fs,
	path::{Path, PathBuf},
};

use jiff::Timestamp;
use omp_core::{Hash32, Str};
use serde::{Deserialize, Serialize};

use crate::{
	trust::{GrantPersistenceError, GrantsFile, grants_path},
	workspace_trust::TrustChannel,
};

/// One text of one workflow in one project.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowText {
	/// Canonical project root.
	pub workspace:       PathBuf,
	/// The workflow's name.
	pub workflow:        Str,
	/// Digest of the workflow file, as the run journal records it.
	pub workflow_digest: Str,
}

/// The program behind an external agent's name.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalProgram {
	/// The executor id that a phase names.
	pub executor:       Str,
	/// Canonical path of the program.
	pub program:        PathBuf,
	/// Digest of the program file.
	pub program_digest: Hash32,
}

/// One `[[external_agent]]` row of the local grant file.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalAgentGrant {
	/// The workflow that may start the agent.
	#[serde(flatten)]
	pub text:       WorkflowText,
	/// The agent it may start.
	#[serde(flatten)]
	pub agent:      ExternalProgram,
	/// RFC 3339 timestamp.
	pub granted_at: Str,
	/// Operator channel that recorded the row.
	pub granted_by: TrustChannel,
}

/// Whether the grant file under `data_dir` is out of the project's hands. A
/// store inside the project could have been written with it, so it authorizes
/// nothing there.
#[must_use]
pub fn store_is_outside(data_dir: &Path, workspace: &Path) -> bool {
	[grants_path(data_dir), data_dir.to_path_buf()]
		.iter()
		.filter_map(|path| fs::canonicalize(path).ok())
		.all(|path| !path.starts_with(workspace))
}

impl GrantsFile {
	/// Whether the user lets `text` start `agent`. Every field must be equal.
	#[must_use]
	pub fn authorizes_external(&self, text: &WorkflowText, agent: &ExternalProgram) -> bool {
		self
			.external_agents
			.iter()
			.any(|row| row.text == *text && row.agent == *agent)
	}

	/// Records the user's answer for every external agent of `text`, in place of
	/// earlier answers for the same workflow of the same project.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn persist_external_agents(
		path: &Path,
		text: &WorkflowText,
		agents: Vec<ExternalProgram>,
		granted_by: TrustChannel,
	) -> Result<(), GrantPersistenceError> {
		let granted_at = Str::from(Timestamp::now().to_string());
		Self::update(path, |grants| {
			grants.external_agents.retain(|row| {
				row.text.workspace != text.workspace || row.text.workflow != text.workflow
			});
			grants
				.external_agents
				.extend(agents.into_iter().map(|agent| ExternalAgentGrant {
					text: text.clone(),
					agent,
					granted_at: granted_at.clone(),
					granted_by,
				}));
		})
	}

	/// Removes the authorizations of `workspace`, only those of `workflow` when
	/// one is named. Returns how many rows were removed.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn revoke_external_agents(
		path: &Path,
		workspace: &Path,
		workflow: Option<&str>,
	) -> Result<usize, GrantPersistenceError> {
		Self::update(path, |grants| {
			let before = grants.external_agents.len();
			grants.external_agents.retain(|row| {
				row.text.workspace != workspace
					|| workflow.is_some_and(|name| row.text.workflow.as_str() != name)
			});
			before - grants.external_agents.len()
		})
	}
}

#[cfg(test)]
#[path = "external_agent_tests.rs"]
mod tests;
