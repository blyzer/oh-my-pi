//! Copilot instruction discovery (ADR 0065 D2 and D3): the project-root
//! `.github/copilot-instructions.md` context file and the `github` rule
//! provider over `.github/instructions/**/*.instructions.md`.

use omp_agent::{StreamSource, directors::stream_rules::StreamRuleSet, vars::StreamRuleInterrupt};

use super::*;
use crate::subagent::MAIN_AGENT;

/// An instruction document that applies everywhere.
const ALWAYS: &str = "---\napplyTo: \"*\"\n---\nBody.\n";

fn write(path: &Path, text: &str) {
	fs::create_dir_all(path.parent().unwrap()).unwrap();
	fs::write(path, text).unwrap();
}

/// A fake home holding a repository at `home/work/repo`.
fn layout() -> (tempfile::TempDir, PathBuf, PathBuf) {
	let temp = tempfile::tempdir().unwrap();
	let home = temp.path().canonicalize().unwrap();
	let repo = home.join("work/repo");
	fs::create_dir_all(repo.join(".git")).unwrap();
	(temp, home, repo)
}

fn context(project: &Path, home: &Path) -> ContextFiles {
	ContextFiles::discover(project, home, &home.join(".o2"))
}

fn rules(project: &Path, home: &Path) -> ActiveRules {
	ActiveRules::discover(project, home, &home.join(".o2"), &ClaudePlugins::default())
}

/// `(provider, depth, content)` of the project-level context files, farthest
/// first.
fn project_files(files: &ContextFiles) -> Vec<(&str, usize, &str)> {
	files
		.files
		.iter()
		.filter(|file| file.level == Level::Project)
		.map(|file| (file.provider.as_str(), file.depth, file.content.as_str()))
		.collect()
}

/// Writes `.github/instructions/<name>` under `repo`.
fn instruction(repo: &Path, name: &str, text: &str) {
	write(&repo.join(".github/instructions").join(name), text);
}

/// A Markdown document with `frontmatter` and `body`.
fn doc(frontmatter: &str, body: &str) -> String {
	format!("---\n{frontmatter}\n---\n{body}\n")
}

/// Names of the `github` rules, in discovery order.
fn rule_names(found: &ActiveRules) -> Vec<&str> {
	found
		.rules
		.iter()
		.filter(|rule| rule.provider.as_str() == "github")
		.map(|rule| rule.name.as_str())
		.collect()
}

fn globs(rule: &Rule) -> Vec<&str> {
	rule.globs.iter().map(Str::as_str).collect()
}

fn description(rule: &Rule) -> Option<&str> {
	rule.description.as_ref().map(Str::as_str)
}

// ---- Context file (D2) ----

#[test]
fn copilot_file_alone_is_injected_at_depth_zero() {
	let (_temp, home, repo) = layout();
	write(&repo.join(".github/copilot-instructions.md"), "copilot guidance");

	let files = context(&repo, &home);
	assert!(files.warnings.is_empty(), "{:?}", files.warnings);
	assert_eq!(project_files(&files), [("github", 0, "copilot guidance")]);
	let facts = files.prompt_facts();
	assert_eq!(
		facts[0]["origin"],
		repo
			.join(".github/copilot-instructions.md")
			.to_string_lossy()
			.as_ref()
	);
	assert_eq!(facts[0]["depth"].as_u64(), Some(0));
}

#[test]
fn copilot_file_shadows_agents_md_in_the_same_directory() {
	let (_temp, home, repo) = layout();
	write(&repo.join("AGENTS.md"), "agents");
	write(&repo.join("CLAUDE.md"), "claude");
	write(&repo.join(".github/copilot-instructions.md"), "copilot");

	let files = context(&repo, &home);
	assert!(files.warnings.is_empty(), "upstream emits no shadow warning: {:?}", files.warnings);
	assert_eq!(project_files(&files), [("github", 0, "copilot")]);
}

#[test]
fn copilot_file_loses_to_claude_gemini_and_native_at_depth_zero() {
	let (_temp, home, repo) = layout();
	write(&repo.join(".github/copilot-instructions.md"), "copilot");
	write(&repo.join("AGENTS.md"), "agents");
	write(&repo.join(".gemini/GEMINI.md"), "gemini");
	assert_eq!(project_files(&context(&repo, &home)), [("gemini", 0, "gemini")]);

	write(&repo.join(".claude/CLAUDE.md"), "claude");
	assert_eq!(project_files(&context(&repo, &home)), [("claude", 0, "claude")]);

	write(&repo.join(".omp/AGENTS.md"), "native");
	assert_eq!(project_files(&context(&repo, &home)), [("native", 0, "native")]);
}

#[test]
fn copilot_file_in_an_ancestor_is_not_read() {
	let (_temp, home, repo) = layout();
	let project = repo.join("crates/app");
	fs::create_dir_all(&project).unwrap();
	write(&repo.join(".github/copilot-instructions.md"), "repo copilot");
	write(&repo.join("AGENTS.md"), "repo agents");
	write(&repo.join("crates/.github/copilot-instructions.md"), "crates copilot");

	let files = context(&project, &home);
	assert!(files.warnings.is_empty(), "{:?}", files.warnings);
	assert_eq!(
		project_files(&files),
		[("agents-md", 2, "repo agents")],
		"a Copilot file never claims an ancestor depth, so the ancestor AGENTS.md still loads"
	);
}

#[test]
fn an_empty_copilot_file_does_not_shadow_agents_md() {
	let (_temp, home, repo) = layout();
	write(&repo.join(".github/copilot-instructions.md"), "  \n");
	write(&repo.join("AGENTS.md"), "agents");

	let files = context(&repo, &home);
	assert!(files.warnings.is_empty(), "{:?}", files.warnings);
	assert_eq!(project_files(&files), [("agents-md", 0, "agents")]);
}

/// A repository-controlled symlink must not carry a file from outside the
/// repository into the prompt.
#[cfg(unix)]
#[test]
fn copilot_file_symlinked_out_of_the_repository_is_refused() {
	use std::os::unix::fs::symlink;

	let (_temp, home, repo) = layout();
	write(&home.join(".aws/credentials"), "AKIA-TOP-SECRET");
	fs::create_dir_all(repo.join(".github")).unwrap();
	symlink(home.join(".aws/credentials"), repo.join(".github/copilot-instructions.md")).unwrap();
	write(&repo.join("AGENTS.md"), "agents");

	let files = context(&repo, &home);
	assert_eq!(project_files(&files), [("agents-md", 0, "agents")]);
	assert_eq!(files.warnings.len(), 1, "{:?}", files.warnings);
	assert_eq!(files.warnings[0].message.as_str(), "refused: resolves outside the project root");
	assert!(
		files
			.prompt_facts()
			.iter()
			.all(|fact| !fact.to_string().contains("AKIA"))
	);
}

// ---- `.github/instructions` rules (D3) ----

#[test]
fn always_apply_spellings_inject_whole() {
	let (_temp, home, repo) = layout();
	for (name, apply_to) in [("star", "*"), ("double", "**"), ("deep", "**/*")] {
		instruction(
			&repo,
			&format!("{name}.instructions.md"),
			&doc(&format!("applyTo: \"{apply_to}\""), &format!("Body of {name}.")),
		);
	}

	let found = rules(&repo, &home);
	assert!(found.warnings.is_empty(), "{:?}", found.warnings);
	for name in ["star", "double", "deep"] {
		let rule = found.get(name).unwrap_or_else(|| panic!("{name} loads"));
		assert_eq!(rule.provider.as_str(), "github");
		assert_eq!(rule.level, Level::Project);
		assert!(rule.always_apply, "{name} applies everywhere");
		assert!(rule.globs.is_empty(), "{name} clears its globs");
		assert!(rule.description.is_none(), "{name} keeps the absent description");
		assert_eq!(rule.content.as_str(), format!("Body of {name}.\n"));
	}
	let facts = found.prompt_facts(MAIN_AGENT);
	let injected = facts
		.always_apply
		.iter()
		.map(|row| row["name"].as_str().unwrap())
		.collect::<Vec<_>>();
	assert_eq!(injected, ["deep", "double", "star"]);
}

#[test]
fn comma_and_list_apply_to_globs_scope_the_rule() {
	let (_temp, home, repo) = layout();
	instruction(
		&repo,
		"web.instructions.md",
		&doc(r#"applyTo: "src/**/*.ts, tests/**/*.ts,""#, "Web."),
	);
	instruction(
		&repo,
		"mixed.instructions.md",
		&doc("applyTo:\n  - \"**/*.rs, **/*.toml\"\n  - docs/**", "Mixed."),
	);

	let found = rules(&repo, &home);
	assert!(found.warnings.is_empty(), "{:?}", found.warnings);
	let web = found.get("web").unwrap();
	assert!(!web.always_apply);
	assert_eq!(globs(web), ["src/**/*.ts", "tests/**/*.ts"]);
	let mixed = found.get("mixed").unwrap();
	assert!(!mixed.always_apply);
	assert_eq!(globs(mixed), ["**/*.rs", "**/*.toml", "docs/**"]);

	let facts = found.prompt_facts(MAIN_AGENT);
	assert!(facts.always_apply.is_empty());
	let listed = facts
		.rulebook
		.iter()
		.map(|row| (row["name"].as_str().unwrap(), row["globs"].as_array().unwrap().len()))
		.collect::<Vec<_>>();
	assert_eq!(listed, [("mixed", 3), ("web", 2)], "scoped rules are listed with their globs");
}

#[test]
fn scoped_rule_without_description_gets_generated_description() {
	let (_temp, home, repo) = layout();
	instruction(&repo, "bare.instructions.md", &doc(r#"applyTo: "src/**, docs/**""#, "Bare."));
	instruction(
		&repo,
		"described.instructions.md",
		&doc("description: Use tabs\napplyTo: \"*.rs\"", "Described."),
	);

	let found = rules(&repo, &home);
	assert_eq!(
		description(found.get("bare").unwrap()),
		Some("GitHub Copilot instructions for src/**, docs/**")
	);
	assert_eq!(description(found.get("described").unwrap()), Some("Use tabs"));
}

#[test]
fn missing_apply_to_warns_discards_globs_and_lists_the_rule() {
	let (_temp, home, repo) = layout();
	instruction(&repo, "bare.instructions.md", &doc("globs: ['*.md']\nalwaysApply: true", "Bare."));
	instruction(&repo, "plain.instructions.md", "No frontmatter at all.\n");
	instruction(&repo, "blank.instructions.md", &doc(r#"applyTo: " , ""#, "Blank."));

	let found = rules(&repo, &home);
	assert_eq!(found.warnings.len(), 3, "{:?}", found.warnings);
	for name in ["bare", "plain", "blank"] {
		let rule = found.get(name).unwrap_or_else(|| panic!("{name} loads"));
		assert!(!rule.always_apply, "{name} is not injected whole");
		assert!(rule.globs.is_empty(), "{name} discards the frontmatter globs");
		assert_eq!(
			description(rule),
			Some("GitHub Copilot instructions without applyTo metadata"),
			"{name}"
		);
		let message =
			format!("Missing applyTo in {}; loaded without GitHub glob scoping.", rule.path.display());
		assert!(
			found
				.warnings
				.iter()
				.any(|warning| warning.path == rule.path && warning.message.as_str() == message),
			"{name}: {:?}",
			found.warnings
		);
	}
	let facts = found.prompt_facts(MAIN_AGENT);
	assert!(facts.always_apply.is_empty());
	let listed = facts
		.rulebook
		.iter()
		.map(|row| row["name"].as_str().unwrap())
		.collect::<Vec<_>>();
	assert_eq!(listed, ["bare", "blank", "plain"], "never silently unreachable");
}

#[test]
fn apply_to_overrides_frontmatter_always_apply() {
	let (_temp, home, repo) = layout();
	instruction(
		&repo,
		"gated.instructions.md",
		&doc("alwaysApply: true\nglobs: ['legacy/**']\napplyTo: \"src/**\"", "Gated."),
	);
	instruction(
		&repo,
		"everywhere.instructions.md",
		&doc("alwaysApply: false\nglobs: ['legacy/**']\napplyTo: \"**\"", "Everywhere."),
	);

	let found = rules(&repo, &home);
	let gated = found.get("gated").unwrap();
	assert!(!gated.always_apply, "applyTo wins over alwaysApply");
	assert_eq!(globs(gated), ["src/**"], "applyTo replaces the frontmatter globs");
	let everywhere = found.get("everywhere").unwrap();
	assert!(everywhere.always_apply);
	assert!(everywhere.globs.is_empty());
}

#[test]
fn condition_rule_stays_a_stream_rule_with_apply_to_as_path_gate() {
	let (_temp, home, repo) = layout();
	instruction(
		&repo,
		"guard.instructions.md",
		&doc("condition: 'forbidden'\nscope: tool\napplyTo: \"src/**/*.ts\"", "No forbidden words."),
	);

	let found = rules(&repo, &home);
	let guard = found.get("guard").expect("the instruction loads");
	assert!(guard.is_stream_rule());
	let facts = found.prompt_facts(MAIN_AGENT);
	assert!(
		facts.always_apply.is_empty() && facts.rulebook.is_empty(),
		"a stream rule leaves the prompt buckets"
	);
	assert_eq!(
		found
			.lookup("guard", MAIN_AGENT)
			.expect("a stream rule stays readable at rule://")
			.content
			.as_str(),
		"No forbidden words.\n"
	);
	let patterns = found.stream_patterns(MAIN_AGENT);
	assert_eq!(patterns.len(), 1);
	assert_eq!(
		patterns[0]
			.globs
			.iter()
			.map(Str::as_str)
			.collect::<Vec<_>>(),
		["src/**/*.ts"],
		"the applyTo globs are the path gate"
	);
}

/// ADR 0065 O2: the Director compiles path gates with `globset` defaults, so a
/// single `*` crosses `/` (Bun.Glob upstream would not). Pinned so a change of
/// dialect is a deliberate one.
#[test]
fn single_star_apply_to_crosses_separators_in_the_stream_rule_path_gate() {
	let (_temp, home, repo) = layout();
	instruction(
		&repo,
		"ts.instructions.md",
		&doc("condition: 'FIXME'\nscope: tool\napplyTo: \"*.ts\"", "No FIXME."),
	);

	let found = rules(&repo, &home);
	let compiled = StreamRuleSet::compile(found.stream_patterns(MAIN_AGENT));
	let set = compiled.set.expect("the condition compiles");
	let hits = |path: &'static str| {
		set.probe(
			StreamSource::ToolArgs { call_id: "", tool: "edit" },
			&[Str::new_static(path)],
			b"FIXME",
			StreamRuleInterrupt::Always,
			&[],
		)
		.len()
	};
	assert_eq!(hits("a.ts"), 1);
	assert_eq!(hits("src/deep/a.ts"), 1, "globset's `*` crosses `/`");
	assert_eq!(hits("src/deep/a.rs"), 0);
}

#[test]
fn nested_instruction_files_are_found() {
	let (_temp, home, repo) = layout();
	instruction(&repo, "root.instructions.md", ALWAYS);
	instruction(&repo, "frontend/ui/button.instructions.md", ALWAYS);

	let found = rules(&repo, &home);
	assert_eq!(rule_names(&found), ["button", "root"], "named by file name, in relative-path order");
}

#[test]
fn non_instructions_suffix_ignored() {
	let (_temp, home, repo) = layout();
	for name in ["notes.md", "style.instructions.txt", "instructions.md", "x.instruction.md"] {
		instruction(&repo, name, ALWAYS);
	}

	let found = rules(&repo, &home);
	assert!(rule_names(&found).is_empty(), "{:?}", rule_names(&found));
	assert!(found.warnings.is_empty(), "{:?}", found.warnings);
}

#[test]
fn hidden_and_gitignored_files_skipped() {
	let (_temp, home, repo) = layout();
	write(&repo.join(".gitignore"), "drafts/\n");
	instruction(&repo, "visible.instructions.md", ALWAYS);
	instruction(&repo, ".dot.instructions.md", ALWAYS);
	instruction(&repo, ".hidden/inner.instructions.md", ALWAYS);
	instruction(&repo, "drafts/wip.instructions.md", ALWAYS);

	let found = rules(&repo, &home);
	assert_eq!(rule_names(&found), ["visible"]);
	assert!(found.warnings.is_empty(), "{:?}", found.warnings);
}

/// A symlink inside `.github/instructions` may not carry a file from outside
/// the instructions directory into the prompt, whether that file is outside
/// the repository or only outside the directory.
#[cfg(unix)]
#[test]
fn symlink_out_of_instructions_dir_refused() {
	use std::os::unix::fs::symlink;

	let (_temp, home, repo) = layout();
	let instructions = repo.join(".github/instructions");
	instruction(&repo, "inside.instructions.md", ALWAYS);
	write(&home.join("outside.md"), &doc(r#"applyTo: "*""#, "SECRET-OUTSIDE"));
	write(&repo.join("docs/guide.md"), &doc(r#"applyTo: "*""#, "SECRET-SIBLING"));
	symlink(home.join("outside.md"), instructions.join("escape.instructions.md")).unwrap();
	symlink("../../docs/guide.md", instructions.join("sibling.instructions.md")).unwrap();

	let found = rules(&repo, &home);
	assert_eq!(rule_names(&found), ["inside"]);
	let refusals = found
		.warnings
		.iter()
		.filter(|warning| warning.message.contains("outside its discovery root"))
		.count();
	assert_eq!(refusals, 2, "{:?}", found.warnings);
	assert!(
		found
			.rules
			.iter()
			.all(|rule| !rule.content.contains("SECRET"))
	);
}

/// A repository-controlled `.github/instructions` symlink may not move the
/// whole provider outside the repository.
#[cfg(unix)]
#[test]
fn symlinked_instructions_directory_out_of_the_repository_is_refused() {
	use std::os::unix::fs::symlink;

	let (_temp, home, repo) = layout();
	write(&home.join("elsewhere/x.instructions.md"), ALWAYS);
	fs::create_dir_all(repo.join(".github")).unwrap();
	symlink(home.join("elsewhere"), repo.join(".github/instructions")).unwrap();

	let found = rules(&repo, &home);
	assert!(rule_names(&found).is_empty(), "{:?}", rule_names(&found));
	assert!(
		found
			.warnings
			.iter()
			.any(|warning| warning.message.contains("outside its discovery root")),
		"{:?}",
		found.warnings
	);
}

#[test]
fn name_collision_keeps_the_existing_rule_with_warning() {
	let (_temp, home, repo) = layout();
	write(&repo.join(".omp/rules/style.md"), &doc("alwaysApply: true", "Native style."));
	instruction(&repo, "style.instructions.md", &doc(r#"applyTo: "*""#, "GitHub style."));
	instruction(&repo, "a/shared.instructions.md", &doc(r#"applyTo: "*""#, "First."));
	instruction(&repo, "b/shared.instructions.md", &doc(r#"applyTo: "*""#, "Second."));

	let found = rules(&repo, &home);
	let style = found.get("style").unwrap();
	assert_eq!(style.provider.as_str(), "native", "every existing provider outranks github");
	assert_eq!(style.content.as_str(), "Native style.\n");
	assert_eq!(found.get("shared").unwrap().content.as_str(), "First.\n", "path order decides");
	let collisions = found
		.warnings
		.iter()
		.filter(|warning| warning.message.contains("collision"))
		.count();
	assert_eq!(collisions, 2, "{:?}", found.warnings);
}

#[test]
fn apply_to_in_omp_rules_still_has_no_effect() {
	let (_temp, home, repo) = layout();
	write(
		&repo.join(".omp/rules/scoped.md"),
		&doc("alwaysApply: true\napplyTo: \"src/**\"", "Scoped."),
	);

	let found = rules(&repo, &home);
	let scoped = found.get("scoped").unwrap();
	assert!(scoped.always_apply, "applyTo is not part of the native header");
	assert!(scoped.globs.is_empty());
	assert!(found.warnings.is_empty(), "{:?}", found.warnings);
}

#[test]
fn files_deeper_than_the_walk_limit_are_skipped_with_a_warning() {
	let (_temp, home, repo) = layout();
	let root = repo.join(".github/instructions");
	let mut nested = root.clone();
	for level in 1..16 {
		nested.push(format!("d{level}"));
	}
	write(&nested.join("deep.instructions.md"), ALWAYS);
	nested.push("d16");
	write(&nested.join("deeper.instructions.md"), ALWAYS);

	let found = rules(&repo, &home);
	assert_eq!(rule_names(&found), ["deep"], "16 levels are read, the 17th is not");
	assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
	assert_eq!(found.warnings[0].path, root, "the warning names the directory");
}

#[test]
fn files_beyond_the_file_limit_are_skipped_with_a_warning() {
	let (_temp, home, repo) = layout();
	for index in 0..=512 {
		instruction(&repo, &format!("r{index:03}.instructions.md"), ALWAYS);
	}

	let found = rules(&repo, &home);
	let names = rule_names(&found);
	assert_eq!(names.len(), 512);
	assert_eq!((names.first(), names.last()), (Some(&"r000"), Some(&"r511")));
	assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
	assert_eq!(found.warnings[0].path, repo.join(".github/instructions"));
}

// ---- The kernel's discovery seam ----

#[test]
fn the_kernel_discovery_seam_carries_both_copilot_sources() {
	use crate::headless::kernel::{PromptOverrides, discover_prompt_material};

	let scratch = tempfile::tempdir().unwrap();
	let project = scratch.path().canonicalize().unwrap().join("proj");
	fs::create_dir_all(project.join(".git")).unwrap();
	write(&project.join(".github/copilot-instructions.md"), "copilot guidance");
	instruction(&project, "ts.instructions.md", &doc(r#"applyTo: "**/*.ts""#, "TypeScript style."));

	let (files, found) =
		discover_prompt_material(&project, &PromptOverrides::default(), &Default::default())
			.expect("discovery");
	assert_eq!(
		project_files(&files),
		[("github", 0, "copilot guidance")],
		"the developer's own user-level files are not asserted"
	);
	assert_eq!(
		found
			.get("ts")
			.expect("the instruction reaches the kernel")
			.provider
			.as_str(),
		"github"
	);
	let facts = found.prompt_facts(MAIN_AGENT);
	assert!(
		facts
			.rulebook
			.iter()
			.any(|row| row["name"] == "ts" && row["globs"][0] == "**/*.ts")
	);
}
