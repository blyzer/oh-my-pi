//! Drift guard for ADR 0085 D4, "One hop per path" (evidence row N6).
//!
//! Every composition site of a remote backend lives in
//! `crates/driver/src/exec_composer.rs`, and each site that opens a connection
//! runs `require_accepted` first (ADR 0047 C1). A third path, such as an SSH
//! backend composed in the app crate, would reach a destination without the
//! marker. It fails here, so the ADR, its evidence table and this list move
//! together.
//!
//! The scan reads production sources only. Full-line comments, inline
//! `#[cfg(test)] mod name { .. }` blocks, external test modules' declarations,
//! `tests/` directories and `tests.rs` / `*_tests.rs` files are skipped; code
//! after an inline test module is still scanned. The crates that define the
//! scanned types are not scanned. Precedent:
//! `crates/ai/tests/adr0023_wiring_drift.rs`.

use std::{
	fs,
	path::{Path, PathBuf},
};

/// The only production file that may compose a remote backend, relative to
/// `crates/`.
const COMPOSER: &str = "driver/src/exec_composer.rs";
/// Constructs that open a connection to a remote destination.
const CONNECTING: &[&str] = &["ReapiBackend::connect(", "DelegatedBackend::new(", "SshBackend"];
/// The literal that assembles a backend configuration. It connects to nothing.
const CONFIG_LITERAL: &str = "ExecuteConfig {";
/// The one function that may build that literal.
const CONFIG_BUILDER: &str = "resume_config";
/// The crates that define the scanned types; their own sources name them
/// without composing anything.
const DEFINING_CRATES: &[&str] = &["exec-reapi", "exec-ssh"];

/// One mention of a composition construct in production code.
#[derive(Debug, PartialEq, Eq)]
struct Site {
	/// The file, relative to `crates/`, with `/` separators.
	file:     String,
	/// The 1-based line.
	line:     usize,
	/// Which construct this is.
	pattern:  &'static str,
	/// The function whose body holds the site.
	function: Option<String>,
	/// Whether `require_accepted(` appears in that function before the site.
	guarded:  bool,
}

/// The net count of opening minus closing braces on `line`.
fn braces(line: &str) -> isize {
	let opens = isize::try_from(line.matches('{').count()).unwrap_or(0);
	let closes = isize::try_from(line.matches('}').count()).unwrap_or(0);
	opens - closes
}

/// The production lines of `text`, with their 1-based numbers.
fn production_lines(text: &str) -> Vec<(usize, &str)> {
	let mut lines = Vec::new();
	// Brace depth inside an inline test module; zero outside one.
	let mut depth: isize = 0;
	let mut after_cfg_test = false;
	for (index, line) in text.lines().enumerate() {
		if depth > 0 {
			depth += braces(line);
			continue;
		}
		let trimmed = line.trim();
		if trimmed == "#[cfg(test)]" {
			after_cfg_test = true;
			continue;
		}
		let test_module = std::mem::take(&mut after_cfg_test) && trimmed.starts_with("mod ");
		if test_module && trimmed.ends_with('{') {
			depth = braces(line);
			continue;
		}
		if test_module && trimmed.ends_with(';') {
			continue;
		}
		if !trimmed.starts_with("//") {
			lines.push((index + 1, line));
		}
	}
	lines
}

/// The name of the function `line` declares, if it declares one.
fn function_name(line: &str) -> Option<&str> {
	let rest = line.trim_start();
	let index = rest.find("fn ")?;
	let (before, after) = rest.split_at(index);
	let declares = before.split_whitespace().all(|word| {
		matches!(word, "pub" | "pub(crate)" | "pub(super)" | "const" | "async" | "unsafe")
	});
	if !declares {
		return None;
	}
	after["fn ".len()..].split(['(', '<']).next()
}

/// Whether `line` builds an `ExecuteConfig`, rather than naming its type in a
/// return type, a struct, or an impl.
fn builds_config(line: &str) -> bool {
	let Some(index) = line.find(CONFIG_LITERAL) else {
		return false;
	};
	let before = line[..index].trim_end();
	!["->", "struct", "impl", "for"]
		.iter()
		.any(|word| before.ends_with(word))
}

/// Every composition site in the production code of `text`, in a file named
/// `file` relative to `crates/`.
fn scan(file: &str, text: &str) -> Vec<Site> {
	let lines = production_lines(text);
	let mut sites = Vec::new();
	for (position, &(number, line)) in lines.iter().enumerate() {
		let mut patterns: Vec<&'static str> = CONNECTING
			.iter()
			.copied()
			.filter(|pattern| line.contains(*pattern))
			.collect();
		if builds_config(line) {
			patterns.push(CONFIG_LITERAL);
		}
		for pattern in patterns {
			let start = lines[..=position]
				.iter()
				.rposition(|&(_, earlier)| function_name(earlier).is_some());
			let guarded = start.is_some_and(|start| {
				lines[start..position]
					.iter()
					.any(|&(_, earlier)| earlier.contains("require_accepted("))
			});
			sites.push(Site {
				file: file.to_owned(),
				line: number,
				pattern,
				function: start
					.and_then(|start| function_name(lines[start].1))
					.map(str::to_owned),
				guarded,
			});
		}
	}
	sites
}

/// What ADR 0085 D4 forbids about `sites`, one line each.
fn violations(sites: &[Site]) -> Vec<String> {
	let mut found = Vec::new();
	for site in sites {
		let at = format!("{}:{}: {}", site.file, site.line, site.pattern);
		if site.file != COMPOSER {
			found.push(format!("{at} is outside {COMPOSER}"));
		} else if site.pattern == CONFIG_LITERAL {
			if site.function.as_deref() != Some(CONFIG_BUILDER) {
				found.push(format!("{at} is built outside {CONFIG_BUILDER}"));
			}
		} else if !site.guarded {
			found.push(format!("{at} is not preceded by require_accepted in its function"));
		}
	}
	found
}

/// The Rust sources under `dir`, skipping test directories and test files.
fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
	for entry in fs::read_dir(dir).unwrap() {
		let path = entry.unwrap().path();
		let name = path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default();
		if path.is_dir() && name != "target" && name != "tests" {
			rust_sources(&path, out);
		} else if path.extension().is_some_and(|extension| extension == "rs")
			&& name != "tests.rs"
			&& !name.ends_with("_tests.rs")
		{
			out.push(path);
		}
	}
}

/// Every composition site in the production sources of the workspace.
fn production_sites() -> Vec<Site> {
	let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
	let mut sites = Vec::new();
	for entry in fs::read_dir(&crates).unwrap() {
		let krate = entry.unwrap().path();
		let defines = krate
			.file_name()
			.is_some_and(|name| DEFINING_CRATES.iter().any(|defining| name == *defining));
		let source = krate.join("src");
		if defines || !source.is_dir() {
			continue;
		}
		let mut files = Vec::new();
		rust_sources(&source, &mut files);
		for path in files {
			let text = fs::read_to_string(&path)
				.unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
			let relative = path
				.strip_prefix(&crates)
				.unwrap_or(&path)
				.to_string_lossy()
				.replace('\\', "/");
			sites.extend(scan(&relative, &text));
		}
	}
	sites
}

#[test]
fn composition_sites_stay_in_exec_composer_behind_require_accepted() {
	let sites = production_sites();
	// The guard must still see the composer's own sites, or it proves nothing.
	for pattern in ["ReapiBackend::connect(", "DelegatedBackend::new(", CONFIG_LITERAL] {
		assert!(
			sites
				.iter()
				.any(|site| site.file == COMPOSER && site.pattern == pattern),
			"the scan found no `{pattern}` in {COMPOSER}; the scan or the composer moved"
		);
	}
	let found = violations(&sites);
	assert!(
		found.is_empty(),
		"ADR 0085 D4 says every composition site lives in {COMPOSER} behind require_accepted. Move \
		 the site, or amend the ADR, evidence row N6 and this guard together:\n{}",
		found.join("\n")
	);
}

#[test]
fn the_scan_reports_what_it_forbids_and_skips_what_it_must() {
	let text = [
		"/// ReapiBackend::connect( named in a doc comment",
		"fn guarded() {",
		"\trequire_accepted()?;",
		"\tReapiBackend::connect(endpoint, config, inputs);",
		"}",
		"fn open() -> ExecuteConfig {",
		"\tDelegatedBackend::new(client, id, parent)",
		"}",
		"fn build() {",
		"\tlet config = ExecuteConfig { id };",
		"}",
		"#[cfg(test)]",
		"mod tests {",
		"\tfn composes() { SshBackend::new(config); }",
		"}",
		"#[cfg(test)]",
		"mod fixtures;",
		"fn late() {",
		"\tSshBackend::new(config);",
		"}",
	]
	.join("\n");

	// The doc comment, the return type, both test declarations are not sites;
	// the site after the inline test module is.
	let sites = scan(COMPOSER, &text);
	let seen = sites
		.iter()
		.map(|site| (site.line, site.pattern, site.function.as_deref(), site.guarded))
		.collect::<Vec<_>>();
	assert_eq!(seen, [
		(4, "ReapiBackend::connect(", Some("guarded"), true),
		(7, "DelegatedBackend::new(", Some("open"), false),
		(10, CONFIG_LITERAL, Some("build"), false),
		(19, "SshBackend", Some("late"), false),
	]);

	let found = violations(&sites);
	assert_eq!(found.len(), 3, "{found:?}");
	assert!(found[0].contains("is not preceded by require_accepted"), "{found:?}");
	assert!(found[1].contains(&format!("is built outside {CONFIG_BUILDER}")), "{found:?}");
	assert!(found[2].contains("is not preceded by require_accepted"), "{found:?}");

	let elsewhere =
		violations(&scan("app/src/lib.rs", "fn dial() {\n\tSshBackend::new(config);\n}"));
	assert_eq!(elsewhere.len(), 1, "{elsewhere:?}");
	assert!(elsewhere[0].contains(&format!("is outside {COMPOSER}")), "{elsewhere:?}");
}
