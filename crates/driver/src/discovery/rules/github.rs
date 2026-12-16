//! The `github` rule provider: GitHub Copilot path-scoped instructions
//! (ADR 0065 D3).
//!
//! Copilot reads `<repository>/.github/instructions/**/*.instructions.md`.
//! Each file is a rule named by its file name without the suffix. Its
//! frontmatter `applyTo` (a glob, a comma-separated string of globs, or a list
//! of either) picks one outcome:
//!
//! * `*`, `**` or `**/*` among the globs: the rule always applies and has no
//!   globs.
//! * other globs: the rule is listed in the rulebook with those globs, and a
//!   description is generated when the file has none.
//! * missing or empty: the rule is listed without globs, with a generated
//!   description and a [`Warning`].
//!
//! The frontmatter `alwaysApply` and `globs` never survive `applyTo`.
//! `applyTo` means something here only: `RuleHeader` does not carry it, so
//! `.omp/rules` and every other source keep ignoring the key. The globs are
//! advisory in the rulebook and a path gate for a rule that also has a
//! `condition`; the stream-rules Director compiles them with `globset`, whose
//! `*` crosses `/` (ADR 0065 O2).

use std::{
	fs,
	io::ErrorKind,
	path::{Path, PathBuf},
};

use omp_core::{Str, project_file::Containment};
use omp_walker::{FileType, FollowLinks, WalkOrder, WalkRequest};
use serde::Deserialize;

use super::{Level, OneOrMany, Rule, Warning, read_rule_text, rule_from_text, split_frontmatter};

/// The file-name suffix that makes a document an instruction.
const SUFFIX: &str = ".instructions.md";
/// How many directory levels below `.github/instructions` the walk reads.
const MAX_DEPTH: usize = 16;
/// How many instruction files the walk admits, in relative-path order.
const MAX_FILES: usize = 512;
/// The `applyTo` globs that mean every file.
const EVERYWHERE: [&str; 3] = ["*", "**", "**/*"];

/// The one frontmatter key only the `github` provider reads.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyToHeader {
	#[serde(default)]
	apply_to: OneOrMany,
}

/// The `applyTo` globs of `text`: every string or list item split on
/// commas, trimmed, empties dropped.
fn apply_to_globs(text: &str) -> Result<Vec<Str>, serde_yaml::Error> {
	let header = match split_frontmatter(text).0 {
		Some(header) => serde_yaml::from_str(header)?,
		None => ApplyToHeader::default(),
	};
	let items = match header.apply_to {
		OneOrMany::None => Vec::new(),
		OneOrMany::One(item) => vec![item],
		OneOrMany::Many(items) => items,
	};
	Ok(items
		.iter()
		.flat_map(|item| item.split(','))
		.map(str::trim)
		.filter(|glob| !glob.is_empty())
		.map(Str::new)
		.collect())
}

/// Maps the `applyTo` globs onto `rule`: exactly one of the three outcomes in
/// the module docs.
fn apply_outcome(rule: &mut Rule, apply_to: Vec<Str>, warnings: &mut Vec<Warning>) {
	rule.always_apply = apply_to
		.iter()
		.any(|glob| EVERYWHERE.contains(&glob.as_str()));
	if rule.always_apply {
		rule.globs.clear();
	} else if apply_to.is_empty() {
		warnings.push(Warning {
			path:    rule.path.clone(),
			message: Str::new(format!(
				"Missing applyTo in {}; loaded without GitHub glob scoping.",
				rule.path.display()
			)),
		});
		rule.globs.clear();
		if rule.description.is_none() {
			rule.description =
				Some(Str::new_static("GitHub Copilot instructions without applyTo metadata"));
		}
	} else {
		if rule.description.is_none() {
			let joined = apply_to
				.iter()
				.map(Str::as_str)
				.collect::<Vec<_>>()
				.join(", ");
			rule.description = Some(Str::new(format!("GitHub Copilot instructions for {joined}")));
		}
		rule.globs = apply_to;
	}
}

/// The warning for a rule path that resolves outside its discovery root.
fn outside_root(path: PathBuf) -> Warning {
	Warning {
		path,
		message: Str::new_static("rule declaration resolves outside its discovery root"),
	}
}

/// The canonical `dir`, when it is a directory inside the repository at
/// `repo_root`; a repository-controlled symlink may not move the provider
/// elsewhere.
fn contained_dir(dir: &Path, repo_root: &Path, warnings: &mut Vec<Warning>) -> Option<PathBuf> {
	let canonical = match fs::canonicalize(dir) {
		Ok(canonical) => canonical,
		Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
			return None;
		},
		Err(error) => {
			warnings.push(Warning {
				path:    dir.to_path_buf(),
				message: crate::fault_in("Failed to resolve rules directory", error),
			});
			return None;
		},
	};
	if !canonical.is_dir() {
		return None;
	}
	if !fs::canonicalize(repo_root).is_ok_and(|repo| canonical.starts_with(repo)) {
		warnings.push(outside_root(dir.to_path_buf()));
		return None;
	}
	Some(canonical)
}

/// `(relative path, rule name)` of every instruction file under
/// `canonical_dir`, in relative-path order and cut to the walk bounds, with
/// one warning naming `dir` for each bound that cut the walk.
///
/// Hidden entries are skipped, `.gitignore` is honoured and symlinks are not
/// followed; a symlinked file is still a candidate, and the caller refuses it
/// when it leaves the directory.
fn instruction_files(
	dir: &Path,
	canonical_dir: &Path,
	warnings: &mut Vec<Warning>,
) -> Vec<(String, Str)> {
	let outcome = match WalkRequest::new(canonical_dir)
		.hidden(false)
		.gitignore(true)
		.skip_git(true)
		.skip_node_modules(true)
		.follow_links(FollowLinks::Never)
		.order(WalkOrder::Path)
		.depth(1, MAX_DEPTH + 1)
		.collect()
	{
		Ok(outcome) => outcome,
		Err(error) => {
			warnings.push(Warning {
				path:    dir.to_path_buf(),
				message: crate::fault_in("Failed to scan rules directory", error),
			});
			return Vec::new();
		},
	};
	// The walk reads one level past the bound only to learn that it cut.
	if outcome
		.entries
		.iter()
		.any(|entry| entry.depth() > MAX_DEPTH)
	{
		warnings.push(Warning {
			path:    dir.to_path_buf(),
			message: Str::new_static(
				"instruction files nested deeper than the walk limit are skipped",
			),
		});
	}
	let mut files = outcome
		.entries
		.into_iter()
		.filter(|entry| {
			entry.depth() <= MAX_DEPTH && matches!(entry.file_type, FileType::File | FileType::Symlink)
		})
		.filter_map(|entry| {
			let name = entry
				.path
				.rsplit('/')
				.next()
				.and_then(|file| file.strip_suffix(SUFFIX))
				.filter(|name| !name.is_empty())
				.map(Str::new)?;
			Some((entry.path, name))
		})
		.collect::<Vec<_>>();
	files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
	if files.len() > MAX_FILES {
		warnings.push(Warning {
			path:    dir.to_path_buf(),
			message: Str::new_static("instruction files beyond the walk limit are skipped"),
		});
		files.truncate(MAX_FILES);
	}
	files
}

/// Builds one instruction rule from the file at `canonical`, read inside `dir`.
fn load_instruction(
	canonical: &Path,
	dir: &Path,
	name: Str,
	provider: &'static str,
	level: Level,
	warnings: &mut Vec<Warning>,
) -> Option<Rule> {
	let (canonical, text) = read_rule_text(canonical, Containment::Within(dir), warnings)?;
	let globs = match apply_to_globs(&text) {
		Ok(globs) => globs,
		Err(error) => {
			warnings.push(Warning {
				path:    canonical,
				message: crate::fault_in("failed to parse rule frontmatter", error),
			});
			return None;
		},
	};
	let mut rule = rule_from_text(canonical, &text, name, provider, level, warnings)?;
	apply_outcome(&mut rule, globs, warnings);
	Some(rule)
}

/// The rules of the `.github/instructions` tree at `dir`: each
/// `*.instructions.md` below it, in relative-path order, bounded to
/// `MAX_DEPTH` levels and `MAX_FILES` files. A directory outside the
/// repository at `repo_root`, and a file outside the directory, are refused
/// with a warning.
pub(super) fn instruction_rules(
	dir: &Path,
	repo_root: &Path,
	provider: &'static str,
	level: Level,
	warnings: &mut Vec<Warning>,
) -> Vec<Rule> {
	let Some(canonical_dir) = contained_dir(dir, repo_root, warnings) else {
		return Vec::new();
	};
	instruction_files(dir, &canonical_dir, warnings)
		.into_iter()
		.filter_map(|(relative, name)| {
			let path = canonical_dir.join(relative);
			let canonical = match fs::canonicalize(&path) {
				Ok(canonical) if canonical.starts_with(&canonical_dir) => canonical,
				Ok(_) => {
					warnings.push(outside_root(path));
					return None;
				},
				Err(error) => {
					warnings.push(Warning {
						path,
						message: crate::fault_in("Failed to resolve rule file", error),
					});
					return None;
				},
			};
			load_instruction(&canonical, &canonical_dir, name, provider, level, warnings)
		})
		.collect()
}
