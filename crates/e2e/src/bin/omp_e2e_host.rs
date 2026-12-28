#![recursion_limit = "256"]

//! The omp executable of the cross-crate acceptance proofs. Cargo builds it
//! with the proofs, and it runs exactly what the `omp` binary runs.

use std::process::ExitCode;

fn main() -> ExitCode {
	omp_app::entry::main()
}
