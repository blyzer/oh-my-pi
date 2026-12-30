//! The user's grants of what the phases of one workflow may reach.
//!
//! A workflow phase can declare that it needs more than the user's sandbox
//! settings allow. A [`WorkflowCapabilityGrant`] is the user's answer for the
//! whole workflow, one `[[workflow_capability]]` row of
//! `<data>/ext/grants.toml`. It holds for one project and one text of the
//! workflow file; any edit needs a new answer.
//!
//! `omp adw run` writes the row after the user has answered at a terminal. As
//! for an external agent ([`crate::external_agent`]), nothing else creates one,
//! and omp's sandbox keeps commands and extensions from writing the file.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use omp_core::Str;
use serde::{Deserialize, Serialize};

use crate::{
	external_agent::WorkflowText,
	trust::{GrantPersistenceError, GrantsFile},
	workspace_trust::TrustChannel,
};

/// What one phase may reach beyond the user's sandbox settings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseCapabilities {
	/// The phase's name.
	pub phase:   Str,
	/// Canonical directories that it may write in.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub write:   Vec<PathBuf>,
	/// Endpoints that it may connect to, as `host:port`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub network: Vec<Str>,
	/// The canonical git directory that it may commit in.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub git:     Option<PathBuf>,
	/// Tools whose cache of this project it may write.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub cache:   Vec<Str>,
}

/// One `[[workflow_capability]]` row of the local grant file.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowCapabilityGrant {
	/// The workflow that the answer holds for.
	#[serde(flatten)]
	pub text:       WorkflowText,
	/// RFC 3339 timestamp.
	pub granted_at: Str,
	/// Operator channel that recorded the row.
	pub granted_by: TrustChannel,
	/// Every phase that needs something, and what it got.
	#[serde(rename = "phase")]
	pub phases:     Vec<PhaseCapabilities>,
}

impl GrantsFile {
	/// Whether the user granted `text` exactly `phases`. A row that holds more
	/// or less than what is asked for is an answer to another question.
	#[must_use]
	pub fn grants_capabilities(&self, text: &WorkflowText, phases: &[PhaseCapabilities]) -> bool {
		self
			.workflow_grants
			.iter()
			.any(|row| row.text == *text && row.phases == phases)
	}

	/// Records the user's answer for all phases of `text`, in place of an
	/// earlier answer for the same workflow of the same project.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn persist_capabilities(
		path: &Path,
		text: &WorkflowText,
		phases: Vec<PhaseCapabilities>,
		granted_by: TrustChannel,
	) -> Result<(), GrantPersistenceError> {
		let granted_at = Str::from(Timestamp::now().to_string());
		Self::update(path, |grants| {
			grants.workflow_grants.retain(|row| {
				row.text.workspace != text.workspace || row.text.workflow != text.workflow
			});
			grants.workflow_grants.push(WorkflowCapabilityGrant {
				text: text.clone(),
				granted_at,
				granted_by,
				phases,
			});
		})
	}

	/// Removes the grants of `workspace`, only those of `workflow` when one is
	/// named. Returns how many rows were removed.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn revoke_capabilities(
		path: &Path,
		workspace: &Path,
		workflow: Option<&str>,
	) -> Result<usize, GrantPersistenceError> {
		Self::update(path, |grants| {
			let before = grants.workflow_grants.len();
			grants.workflow_grants.retain(|row| {
				row.text.workspace != workspace
					|| workflow.is_some_and(|name| row.text.workflow.as_str() != name)
			});
			before - grants.workflow_grants.len()
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::trust::grants_path;

	fn text() -> WorkflowText {
		WorkflowText {
			workspace:       "/work/app".into(),
			workflow:        Str::new_static("release"),
			workflow_digest: Str::new_static("digest-one"),
		}
	}

	fn phases() -> Vec<PhaseCapabilities> {
		vec![
			PhaseCapabilities {
				phase:   Str::new_static("build"),
				write:   vec!["/work/dist".into()],
				network: Vec::new(),
				git:     None,
				cache:   Vec::new(),
			},
			PhaseCapabilities {
				phase:   Str::new_static("publish"),
				write:   Vec::new(),
				network: vec![Str::new_static("registry.npmjs.org:443")],
				git:     None,
				cache:   Vec::new(),
			},
		]
	}

	/// The answer survives the file, and holds for exactly what the user saw.
	#[test]
	fn a_grant_holds_for_one_text_and_exactly_its_phases() {
		let data = tempfile::tempdir().expect("data");
		let path = grants_path(data.path());
		GrantsFile::persist_capabilities(&path, &text(), phases(), TrustChannel::Interactive)
			.expect("persist");
		let grants = GrantsFile::read(&path).expect("read");
		assert!(grants.grants_capabilities(&text(), &phases()));

		for other in [
			WorkflowText { workspace: "/work/other".into(), ..text() },
			WorkflowText { workflow: Str::new_static("deploy"), ..text() },
			WorkflowText { workflow_digest: Str::new_static("digest-two"), ..text() },
		] {
			assert!(!grants.grants_capabilities(&other, &phases()), "{other:?}");
		}
		let mut wider = phases();
		wider[0].write.push("/work".into());
		let mut elsewhere = phases();
		elsewhere[1].network = vec![Str::new_static("registry.npmjs.org:80")];
		for other in [wider, elsewhere, phases()[..1].to_vec(), Vec::new()] {
			assert!(!grants.grants_capabilities(&text(), &other), "{other:?}");
		}
	}

	/// A new answer replaces the earlier one for the same workflow only, and a
	/// revocation removes what it names.
	#[test]
	fn a_new_answer_and_a_revocation_touch_only_what_they_name() {
		let data = tempfile::tempdir().expect("data");
		let path = grants_path(data.path());
		let deploy = WorkflowText { workflow: Str::new_static("deploy"), ..text() };
		let elsewhere = WorkflowText { workspace: "/work/other".into(), ..text() };
		let edited = WorkflowText { workflow_digest: Str::new_static("digest-two"), ..text() };
		for text in [&text(), &deploy, &elsewhere, &edited] {
			GrantsFile::persist_capabilities(&path, text, phases(), TrustChannel::Interactive)
				.expect("persist");
		}
		let held = |text: &WorkflowText| {
			GrantsFile::read(&path)
				.expect("read")
				.grants_capabilities(text, &phases())
		};
		assert!(!held(&text()), "the earlier answer is gone");
		assert!(held(&edited) && held(&deploy) && held(&elsewhere));
		let work = text().workspace;
		assert_eq!(
			GrantsFile::revoke_capabilities(&path, &work, Some("release")).expect("revoke"),
			1
		);
		assert!(!held(&edited) && held(&deploy) && held(&elsewhere));
		assert_eq!(GrantsFile::revoke_capabilities(&path, &work, None).expect("revoke"), 1);
		assert!(!held(&deploy) && held(&elsewhere));
	}
}
