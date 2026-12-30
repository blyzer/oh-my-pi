//! The user's authorization to export the raw evidence of a run where no
//! person sits at a terminal.
//!
//! A raw text of a judge or a program is not checked for secrets, and omp can
//! neither limit nor delete it once it has left. So a run without a terminal
//! exports none, unless the user has let exactly this workflow do it before.
//! An [`EvidenceExportGrant`] is that answer, one `[[evidence_export]]` row of
//! `<data>/ext/grants.toml`.
//!
//! `omp trust --evidence-export` writes the row after the user has answered at
//! a terminal. As for an external agent ([`crate::external_agent`]), nothing
//! else creates one. Every value of the row must be equal to that of the run:
//! a missing, added or changed one gives no export.

use std::path::Path;

use jiff::Timestamp;
use omp_core::{Hash32, Str};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
	external_agent::{ExternalProgram, WorkflowText},
	trust::{GrantPersistenceError, GrantsFile},
	workspace_trust::TrustChannel,
};

/// What besides the workflow text decides what a run does or how it is judged.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExportDependencies {
	/// Digest of omp's rules for its own checks, when the workflow uses them.
	pub verification_policy: Option<Hash32>,
	/// The programs of its external agents.
	pub programs:            Vec<ExternalProgram>,
}

/// The effective definition of one run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportBinding {
	/// The project, the workflow and its text.
	pub text:           WorkflowText,
	/// The model of its phases.
	pub model:          Str,
	/// Whether the model was named for the run.
	pub model_explicit: bool,
	/// Where its commands run.
	pub exec_policy:    Str,
	/// `None` when they are not on record for the run.
	pub dependencies:   Option<ExportDependencies>,
}

/// One `[[evidence_export]]` row of the local grant file.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EvidenceExportGrant {
	/// The workflow that the answer holds for.
	#[serde(flatten)]
	pub text:                WorkflowText,
	/// The model.
	pub model:               Str,
	/// Whether the model was named on the command line.
	pub model_explicit:      bool,
	/// The execution policy.
	pub exec_policy:         Str,
	/// Digest of omp's rules for its own checks.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub verification_policy: Option<Hash32>,
	/// The kinds of text that may leave.
	pub kinds:               Vec<Str>,
	/// Where they may go.
	pub destination:         Str,
	/// RFC 3339 timestamp.
	pub granted_at:          Str,
	/// Operator channel that recorded the row.
	pub granted_by:          TrustChannel,
	/// The programs of its external agents.
	#[serde(rename = "program", default, skip_serializing_if = "Vec::is_empty")]
	pub programs:            Vec<ExternalProgram>,
}

/// Why nothing may be exported without a person. It names a value and never a
/// text.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ExportRefusal {
	/// The user gave no authorization for the workflow.
	#[error("you have not authorized it with `omp trust --evidence-export`")]
	NoRow,
	/// A bound value differs.
	// lintx-allow: error-str-payload named identifying fact; rendered once here
	#[error("the {0} is not the one that you authorized")]
	Changed(&'static str),
	/// A bound value cannot be compared.
	// lintx-allow: error-str-payload named identifying fact; rendered once here
	#[error("the {0} is not on record for this run")]
	NotOnRecord(&'static str),
}

const POLICY: &str = "verification policy";
const PROGRAMS: &str = "program of an external agent";

impl EvidenceExportGrant {
	/// Compares every bound value.
	fn check(&self, run: &ExportBinding, destination: &str) -> Result<(), ExportRefusal> {
		if self.text != run.text {
			return Err(ExportRefusal::Changed("text of the workflow"));
		}
		if self.model != run.model || self.model_explicit != run.model_explicit {
			return Err(ExportRefusal::Changed("model"));
		}
		if self.exec_policy != run.exec_policy {
			return Err(ExportRefusal::Changed("execution policy"));
		}
		if self.destination.as_str() != destination {
			return Err(ExportRefusal::Changed("destination"));
		}
		let Some(current) = &run.dependencies else {
			// The same text has the same kinds of phases, so a row without a
			// dependency says that the run had none.
			return if self.verification_policy.is_some() {
				Err(ExportRefusal::NotOnRecord(POLICY))
			} else if self.programs.is_empty() {
				Ok(())
			} else {
				Err(ExportRefusal::NotOnRecord(PROGRAMS))
			};
		};
		if self.verification_policy != current.verification_policy {
			return Err(ExportRefusal::Changed(POLICY));
		}
		if self.programs != current.programs {
			return Err(ExportRefusal::Changed(PROGRAMS));
		}
		Ok(())
	}

	/// Digest of the row, by which an export names what authorized it.
	#[must_use]
	pub fn digest(&self) -> Hash32 {
		Hash32::sum(serde_json::to_vec(self).unwrap_or_default())
	}
}

impl GrantsFile {
	/// The row that lets `run` export to `destination`.
	///
	/// # Errors
	///
	/// [`ExportRefusal`] with the first value that differs.
	pub fn evidence_export(
		&self,
		run: &ExportBinding,
		destination: &str,
	) -> Result<&EvidenceExportGrant, ExportRefusal> {
		let row = self
			.evidence_exports
			.iter()
			.find(|row| {
				row.text.workspace == run.text.workspace && row.text.workflow == run.text.workflow
			})
			.ok_or(ExportRefusal::NoRow)?;
		row.check(run, destination).map(|()| row)
	}

	/// Records the user's answer in place of an earlier one for the same
	/// workflow of the same project.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn persist_evidence_export(
		path: &Path,
		run: ExportBinding,
		kinds: Vec<Str>,
		destination: Str,
		granted_by: TrustChannel,
	) -> Result<(), GrantPersistenceError> {
		let granted_at = Str::from(Timestamp::now().to_string());
		let ExportDependencies { verification_policy, programs } =
			run.dependencies.unwrap_or_default();
		Self::update(path, |grants| {
			grants.evidence_exports.retain(|row| {
				row.text.workspace != run.text.workspace || row.text.workflow != run.text.workflow
			});
			grants.evidence_exports.push(EvidenceExportGrant {
				text: run.text,
				model: run.model,
				model_explicit: run.model_explicit,
				exec_policy: run.exec_policy,
				verification_policy,
				kinds,
				destination,
				granted_at,
				granted_by,
				programs,
			});
		})
	}

	/// Removes the authorizations of `workspace`, only those of `workflow` when
	/// one is named. Returns how many rows were removed.
	///
	/// # Errors
	///
	/// [`GrantPersistenceError`] as [`Self::update`].
	pub fn revoke_evidence_exports(
		path: &Path,
		workspace: &Path,
		workflow: Option<&str>,
	) -> Result<usize, GrantPersistenceError> {
		Self::update(path, |grants| {
			let before = grants.evidence_exports.len();
			grants.evidence_exports.retain(|row| {
				row.text.workspace != workspace
					|| workflow.is_some_and(|name| row.text.workflow.as_str() != name)
			});
			before - grants.evidence_exports.len()
		})
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;

	fn run() -> ExportBinding {
		ExportBinding {
			text:           WorkflowText {
				workspace:       PathBuf::from("/project"),
				workflow:        Str::new_static("ship"),
				workflow_digest: Str::new_static("text"),
			},
			model:          Str::new_static("default"),
			model_explicit: false,
			exec_policy:    Str::new_static("local-only"),
			dependencies:   Some(ExportDependencies {
				verification_policy: Some(Hash32::sum(b"rules")),
				programs:            vec![ExternalProgram {
					executor:       Str::new_static("codex"),
					program:        PathBuf::from("/bin/codex"),
					program_digest: Hash32::sum(b"program"),
				}],
			}),
		}
	}

	/// ADR 0053 D6-G13 item 11: any difference refuses and is named.
	#[test]
	fn every_bound_value_must_be_equal() {
		let dir = tempfile::tempdir().expect("dir");
		let path = dir.path().join("grants.toml");
		let asked = |run: &ExportBinding, to: &str| {
			let grants = GrantsFile::read(&path).expect("grants");
			grants.evidence_export(run, to).map(|row| row.kinds.clone())
		};
		assert_eq!(asked(&run(), "output"), Err(ExportRefusal::NoRow));
		let kinds = vec![Str::new_static("feedback")];
		GrantsFile::persist_evidence_export(
			&path,
			run(),
			kinds.clone(),
			Str::new_static("output"),
			TrustChannel::Cli,
		)
		.expect("persist");
		for _ in 0..2 {
			assert_eq!(asked(&run(), "output"), Ok(kinds.clone()), "control: it works again");
		}

		let changed = |change: fn(&mut ExportBinding)| {
			let mut run = run();
			change(&mut run);
			asked(&run, "output").expect_err("a difference refuses")
		};
		for (change, refusal) in [
			(
				(|run| run.text.workflow_digest = Str::new_static("other")) as fn(&mut ExportBinding),
				ExportRefusal::Changed("text of the workflow"),
			),
			(|run| run.text.workspace = PathBuf::from("/other"), ExportRefusal::NoRow),
			(|run| run.model = Str::new_static("other"), ExportRefusal::Changed("model")),
			(|run| run.model_explicit = true, ExportRefusal::Changed("model")),
			(
				|run| run.exec_policy = Str::new_static("remote-only"),
				ExportRefusal::Changed("execution policy"),
			),
			(
				|run| {
					run.dependencies
						.as_mut()
						.expect("known")
						.verification_policy = Some(Hash32::sum(b"new"));
				},
				ExportRefusal::Changed(POLICY),
			),
			(
				|run| {
					run.dependencies.as_mut().expect("known").programs[0].program_digest =
						Hash32::sum(b"new");
				},
				ExportRefusal::Changed(PROGRAMS),
			),
			(
				|run| {
					let programs = &mut run.dependencies.as_mut().expect("known").programs;
					programs.push(programs[0].clone());
				},
				ExportRefusal::Changed(PROGRAMS),
			),
			(|run| run.dependencies = None, ExportRefusal::NotOnRecord(POLICY)),
		] {
			assert_eq!(changed(change), refusal);
		}
		assert_eq!(asked(&run(), "file /tmp/x"), Err(ExportRefusal::Changed("destination")));

		let revoked = GrantsFile::revoke_evidence_exports(&path, Path::new("/project"), Some("ship"));
		assert_eq!(revoked.expect("revoke"), 1);
		assert_eq!(asked(&run(), "output"), Err(ExportRefusal::NoRow));
	}
}
