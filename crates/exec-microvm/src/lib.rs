//! MicroVM backend for OMP2 execution.
//!
//! The default backend is an in-process scaffold. IsoBox is opt-in: the operator
//! installs the `isobox` CLI and sets `OMP_MICROVM_ADAPTER=isobox`. It is not a
//! crate dependency and it is not a Firecracker MicroVM.

pub mod execution_backend;
pub mod isobox;

pub use execution_backend::MicroVMBackend;
pub use isobox::{IsoBoxPlan, IsoBoxProfile, SandboxAdapter};
