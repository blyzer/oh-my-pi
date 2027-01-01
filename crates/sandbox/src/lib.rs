//! Backend-independent process confinement specifications, plans, and runtimes.
//!
//! [`SandboxSpec`] describes required capabilities without choosing an
//! implementation. [`Runner`] selects or binds a backend, compiles a pure
//! inspectable [`Plan`], and then materializes secrets and temporary resources
//! in [`PreparedSandbox`] for either caller-owned launching or [`Runner::run`].

mod accept;
mod backends;
mod capability;
mod environment;
mod error;
mod paths;
mod plan;
mod runner;
mod runtime;
mod spec;

pub use accept::{AcceptBackoff, AcceptFailure};
pub use backends::{
	landlock::{HIDDEN_CHILD_ARG, abi as landlock_abi, run_child_entry},
	pipe_guard::PipeGuard,
};

/// Lets this crate's unit-test binary act as the sandbox helper it launches.
/// The loopback probe and the scoped relay re-execute `current_exe` with the
/// hidden child argument, so the test binary must answer it before the test
/// harness parses its arguments (the same entry `tests/bubblewrap.rs` uses).
#[cfg(all(test, target_os = "linux"))]
#[used]
#[unsafe(link_section = ".init_array")]
static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == HIDDEN_CHILD_ARG)
		{
			match run_child_entry() {
				Ok(()) => std::process::exit(0),
				Err(error) => {
					eprintln!("sandbox child: {}", ErrorChain(&error));
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

/// Checks that the scoped egress relay can raise loopback in a new network
/// namespace on this host. A refusal is `SandboxError::ScopedRelayUnavailable`,
/// the setup error scoped commands get up front on such a host.
pub fn scoped_relay_loopback() -> Result<(), SandboxError> {
	backends::bubblewrap::loopback_relay_check()
}
pub use capability::{Backend, Capability, CapabilitySet, portable_capabilities};
pub use environment::{
	EnvironmentPolicy, EnvironmentSource, core_environment_names, validate_env_pattern,
};
pub use error::{
	BackendStatus, CleanupFailure, CleanupFailures, ErrorChain, ProbeFailure, ResourceKind,
	RunFailure, SandboxError, SandboxOperation, SpecViolation,
};
pub use plan::{Caveat, FilesystemVirtualizationKind, Plan};
pub use runner::{
	CommandWrapper, OutputMode, PreparedSandbox, RunOptions, RunOutput, Runner, SandboxExit,
	SandboxInput, backend_status, backend_statuses,
};
pub use spec::{
	DegradationPolicy, NetworkMode, RUNTIME_READ_ROOTS, ResourceLimits, SandboxSpec, WriteMode,
};
