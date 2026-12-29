//! What a person reads, and a journal keeps, when a command was refused.
//!
//! `omp adw run` and `omp cleanse` start commands that nobody approves one by
//! one. When the sandbox or the host refuses such a command, both report the
//! same typed record and the same text.

use std::path::{Component, Path};

use omp_core::{Str, StrMut, sf};
use omp_exec::{MissingCapability, Refusal};
use omp_journal::runlog::CapabilityRefusal;

/// The refusal as a run journal keeps it.
pub fn record(refusal: &Refusal) -> CapabilityRefusal {
	let (capability, target) = match &refusal.missing {
		MissingCapability::Read { path } => ("read", Some(path.clone())),
		MissingCapability::Write { path } => ("write", Some(path.clone())),
		MissingCapability::Remove { path } => ("remove", Some(path.clone())),
		MissingCapability::Network { host, port } => ("network", Some(sf!("{host}:{port}"))),
		MissingCapability::Sandbox { cause } => ("sandbox", Some(sf!("{cause}"))),
		MissingCapability::Unidentified => ("unidentified", None),
	};
	CapabilityRefusal {
		capability: Str::new_static(capability),
		target,
		enforced_by: sf!("{}", refusal.enforced_by),
	}
}

/// The refusal of `program`, what to do about it, and the program's own output.
pub fn explain(program: &str, refusal: &Refusal, stdout: &[u8], stderr: &[u8]) -> Str {
	let mut text =
		StrMut::new(format!("`{program}` was {refusal}.\n{}\n", remedy(&refusal.missing)));
	text.push_str(&String::from_utf8_lossy(stdout));
	text.push_str(&String::from_utf8_lossy(stderr));
	text.freeze()
}

/// One step that works today.
fn remedy(missing: &MissingCapability) -> &'static str {
	match missing {
		MissingCapability::Write { path } | MissingCapability::Remove { path }
			if is_protected(Path::new(path.as_str())) =>
		{
			"No setting opens `.git`, `.omp` or `.agents` to this command; run this step yourself, \
			 outside omp."
		},
		MissingCapability::Write { .. } | MissingCapability::Remove { .. } => {
			"Let the command write inside the workspace or a temporary directory, or add the \
			 directory to sv_sandbox_writable_roots in your own config.cfg."
		},
		MissingCapability::Read { .. } => {
			"The sv_sandbox_read_* settings in your own config.cfg decide which paths a command may \
			 read."
		},
		MissingCapability::Network { .. } => {
			"This command cannot ask for approval; add the host to sv_sandbox_allow_domains in your \
			 own config.cfg."
		},
		MissingCapability::Sandbox { .. } => {
			"Make a sandbox available (on Linux, install Bubblewrap), or set sv_sandbox_mode off in \
			 your own config.cfg to run commands without one."
		},
		MissingCapability::Unidentified => {
			"The output below is all that is known: look there for the path or operation."
		},
	}
}

/// Whether `path` lies in a directory that every writable root protects.
fn is_protected(path: &Path) -> bool {
	path.components().any(|part| {
		matches!(part, Component::Normal(name) if name == ".git" || name == ".omp" || name == ".agents")
	})
}
