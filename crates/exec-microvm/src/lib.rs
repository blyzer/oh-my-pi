//! MicroVM backend for OMP2 execution.
//! Implements ADR 0086: MicroVM execution backend with gates X1-X9.

pub mod execution_backend;
pub use execution_backend::MicroVMBackend;
