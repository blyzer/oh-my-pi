//! ADR 0071 (OVNFS amendment 2026-12-14): core crates name no isolation-view
//! vendor. An operator-installed view program is reached through a neutral
//! seam, so the vendor spellings may appear only in the adapter and in docs.
//! The seam's wire contract is `env.proto`, so the schema sources are scanned
//! with the crates. The check lives outside `src` so the forbidden spellings
//! are not themselves part of the contract it guards.

use std::{
	fs,
	path::{Path, PathBuf},
};

/// Core crates whose `src` must stay vendor-neutral.
const CORE_CRATES: [&str; 7] = ["exec", "envd", "driver", "core", "contract", "ext", "proto"];

/// Schema sources, relative to `crates/`, that carry the seam's contract.
const CONTRACT_DIRS: [&str; 1] = ["proto/proto"];

/// Case-insensitive spellings that must not appear in core sources.
const VENDOR_NAMES: [&str; 2] = ["ovnfs", "stencil"];

#[test]
fn no_vendor_name_in_core() {
	let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.expect("crates directory");
	let scanned = CORE_CRATES
		.iter()
		.map(|name| crates.join(name).join("src"))
		.chain(CONTRACT_DIRS.iter().map(|dir| crates.join(dir)));
	let mut offenders = Vec::new();
	for dir in scanned {
		let mut files = Vec::new();
		collect(&dir, &mut files);
		// A renamed or emptied crate must fail here instead of passing vacuously.
		assert!(!files.is_empty(), "no source files under {}", dir.display());
		for path in files {
			let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
			let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
			for vendor in VENDOR_NAMES {
				if text.contains(vendor) {
					offenders.push(format!(
						"{} names {vendor}",
						path.strip_prefix(crates).unwrap_or(&path).display()
					));
				}
			}
		}
	}
	assert!(
		offenders.is_empty(),
		"vendor names in core crates (ADR 0071):\n{}",
		offenders.join("\n")
	);
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
	let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
	for entry in entries {
		let path = entry.expect("directory entry").path();
		if path.is_dir() {
			collect(&path, files);
		} else {
			files.push(path);
		}
	}
}
