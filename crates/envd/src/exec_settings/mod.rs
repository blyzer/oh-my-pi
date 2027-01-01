//! Runtime-owned settings projections for environment execution.

mod async_jobs;
mod sandbox;
mod shell;

pub use async_jobs::AsyncJobSettings;
pub use sandbox::{
	EVALGATE_STORE_DIR, ExecSandboxMode, NetworkConfinement, OWNER_RUN_DIR, ProtectedWriteError,
	SV_SANDBOX_MODE, SV_SANDBOX_NETWORK_MODE, SV_SANDBOX_WRITABLE_ROOTS, SandboxGrant,
	SandboxNetworkMode, canonical_protected_location, credential_store_paths,
	host_protected_write_paths, network_confinement, protected_write_paths, refuse_protected_move,
	refuse_protected_write,
};
pub(crate) use sandbox::{
	EnvironmentInheritance, ReadMode, SandboxSettings, UnscopedWrites, is_read_protected_path,
	is_runs_dir, protected_spelling, valid_domain_name,
};
pub(crate) use shell::{DirenvMode, ShellSettings};
