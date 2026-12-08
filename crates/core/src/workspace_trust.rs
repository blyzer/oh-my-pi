//! Workspace trust level and the project-layout names it gates.
//!
//! The level lives here, not in `omp-ext`, so `omp-ssh` can read it without
//! depending on the extension crate. `omp-ext` re-exports both items.

use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

/// The project's own configuration directory.
pub const PROJECT_DIR: &str = ".omp";

/// SSH host aliases: `<project>/.omp/hosts.toml` and the user's
/// `<config root>/hosts.toml`.
pub const HOSTS_FILE: &str = "hosts.toml";

/// Whether a workspace's project-sourced inputs load with the operator's
/// authority.
///
/// The host supplies this from `evaluate`; it is never a convar, so a
/// project cannot raise its own trust.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Display,
	EnumString,
	Eq,
	Hash,
	IntoStaticStr,
	PartialEq,
	Serialize,
	Deserialize,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum WorkspaceTrust {
	/// Project-sourced inputs are withheld (fail closed).
	#[default]
	Untrusted,
	/// Project-sourced inputs load with the operator's authority.
	Trusted,
}
