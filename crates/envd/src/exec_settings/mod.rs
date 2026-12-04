//! Runtime-owned settings projections for environment execution.

mod async_jobs;
mod sandbox;
mod shell;

pub use async_jobs::AsyncJobSettings;
pub(crate) use sandbox::{
	EnvironmentInheritance, ReadMode, SandboxSettings, UnscopedWrites, is_credential_store_path,
	protected_spelling, valid_domain_name,
};
pub use sandbox::{
	ExecSandboxMode, NetworkConfinement, ProtectedWriteError, SV_SANDBOX_MODE,
	SV_SANDBOX_NETWORK_MODE, SV_SANDBOX_WRITABLE_ROOTS, SandboxNetworkMode,
	canonical_protected_location, credential_store_paths, host_protected_write_paths,
	network_confinement, protected_write_paths, refuse_protected_write,
};
pub(crate) use shell::{DirenvMode, ShellSettings};
