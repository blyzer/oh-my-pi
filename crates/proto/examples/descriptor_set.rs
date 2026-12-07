//! Writes the embedded descriptor set to the path given as the only argument.
//!
//! `scripts/gen-python-client.py` reads that file (ADR 0083 S2).

use std::{env, fs, process::ExitCode};

fn main() -> ExitCode {
	let Some(path) = env::args_os().nth(1) else {
		eprintln!("usage: descriptor_set <output path>");
		return ExitCode::from(2);
	};
	match fs::write(&path, omp_proto::FILE_DESCRIPTOR_SET) {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			eprintln!("cannot write {}: {error}", path.to_string_lossy());
			ExitCode::FAILURE
		},
	}
}
