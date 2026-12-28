#![recursion_limit = "256"]

//! OMP command-line entry point.

use std::process::ExitCode;

fn main() -> ExitCode {
	omp_app::entry::main()
}
