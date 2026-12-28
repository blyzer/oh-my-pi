//! Context files and rules: the standing project guidance the system prompt
//! carries (`<repo-rules>`, `<generic-rules>`, `<domain-rules>`) and serves
//! as `rule://<name>`.
//!
//! The runtime discovers two capabilities:
//!
//! * **Context files**: `AGENTS.md`, `CLAUDE.md` and friends walked up from the
//!   project root — one file per directory depth, the highest-priority provider
//!   winning a tie (`.omp/AGENTS.md`, Claude, Gemini, project-root
//!   `.github/copilot-instructions.md`, then standalone `AGENTS.md` /
//!   `CLAUDE.md`) — plus one user-level winner from native, Claude, Codex,
//!   Gemini, and OpenCode. Injected whole, farthest first so the closest file
//!   reads last.
//! * **Rules**: Markdown documents with optional frontmatter (`description`,
//!   `globs`, `alwaysApply`, `condition`, `scope`, `agents`) from `.omp/rules`,
//!   `<config root>/agent/rules`, the sticky `RULES.md`, `.agent[s]/rules`,
//!   `.cursor/rules`, `.windsurf/rules`, `.clinerules`, project-root
//!   `.github/instructions/**/*.instructions.md`, and the legacy `.cursorrules`
//!   / `.windsurfrules` files. Name conflicts resolve first-source-wins in
//!   provider order. `alwaysApply` rules are injected in full; described rules
//!   are listed by name and globs for the model to read through
//!   `rule://<name>`.
//!
//! A rule's `agents:` frontmatter (a list or comma-separated string of globs)
//! scopes it to agent classes: `*` spans any run and `?` one character, matched
//! case-insensitively against the [`AgentName`] the kernel runs as —
//! [`MAIN_AGENT`](crate::subagent::MAIN_AGENT) (`main`) for the top-level
//! session, the spawned class (`task`, `scout`, ...) for a subagent. A rule
//! without `agents:` reaches every agent; `agents: [main]` keeps a rule out of
//! every subagent, and `agents: [scout]` confines it to `scout` children.
//!
//! An entry prefixed with `!` excludes the classes its glob matches. The
//! positive entries define the admitted set (every agent when there are none)
//! and the negated entries subtract from it, so a negation always wins:
//! `agents: [!reviewer]` reaches every agent except `reviewer`, and
//! `agents: [review-*, !review-bot]` reaches every `review-*` class but
//! `review-bot`. Every spelling works — quoted (`["!reviewer"]`), bare (YAML
//! reads `!reviewer` as a tag; the parser takes it back as a negation), and
//! the comma-separated string (`agents: "!reviewer, !scout"`).
//!
//! The scope holds for every surface: an excluded rule is neither injected
//! nor listed in the prompt, and `rule://<name>` refuses it with
//! [`RuleLookupError::Excluded`] rather than serving its body. The class a
//! session runs as is journaled on the session itself
//! ([`journal_agent`](crate::subagent::journal_agent)), so resuming a child
//! session — from the main chat or with `--resume` — keeps its own scope.

use std::{
	collections::BTreeSet,
	fs,
	path::{Path, PathBuf},
	sync::Arc,
};

use omp_core::{
	CowBytes, Str,
	project_file::{self, Containment, ProjectFileError, containment_root},
};
use omp_dom::Dom;
use omp_envd::ContentResolver;
use omp_ext::claude_plugin::{ClaudePlugins, PluginScope};
use omp_session::{Session, SessionError};
use omp_tools::read::{
	Fault,
	resolver::{
		LineOffsetCache, ResourceCompletion, ResourceEntry, ResourceList, Scheme, SchemeEntry,
		fuzzy_score,
	},
	selector::ParsedSelector,
};
use parking_lot::RwLock;
use serde::Deserialize;

use crate::subagent::{AgentName, session_agent};

mod github;

#[cfg(test)]
mod copilot_tests;

/// Where a discovered document sits in the precedence ladder.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Level {
	/// Project walk-up roots.
	Project,
	/// The configuration root.
	User,
}

/// Non-fatal discovery diagnostic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Warning {
	/// Offending file or directory.
	pub path:    PathBuf,
	/// Human-readable reason.
	pub message: Str,
}

impl From<ProjectFileError> for Warning {
	/// A refused file is the static [`Refusal`](project_file::Refusal) text,
	/// never the file's content; an unreadable one keeps its I/O cause.
	fn from(error: ProjectFileError) -> Self {
		match error {
			ProjectFileError::Refused { path, reason } => {
				Self { path, message: Str::new_static(reason.into()) }
			},
			ProjectFileError::Io { path, source } => {
				Self { path, message: Str::new(format!("Failed to read project file: {source}")) }
			},
		}
	}
}

/// The most a context file, rule, or `SYSTEM.md`-class prompt file may hold
/// (1 MiB): generous for hand-written guidance, far below a runaway file.
pub const CONTEXT_FILE_LIMIT: u64 = 1024 * 1024;

/// Containment for a project file found at `file`: the repository root for
/// anything inside it. A file in an ancestor between the repository and the
/// home directory belongs to that directory, so it may only resolve within
/// its own directory.
fn project_containment<'a>(file: &'a Path, repo_root: &'a Path) -> Containment<'a> {
	if file.starts_with(repo_root) {
		Containment::Within(repo_root)
	} else {
		Containment::Within(file.parent().unwrap_or(file))
	}
}

/// One persistent-instruction file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextFile {
	/// Canonical path.
	pub path:     PathBuf,
	/// Whole file body.
	pub content:  Str,
	/// User or project level.
	pub level:    Level,
	/// Directories between the project root and the file (`0` = in the
	/// project root); `0` for user-level files.
	pub depth:    usize,
	/// Provider identity (`native`, `claude`, `agents-md`, `claude-md`).
	pub provider: Str,
}

/// The context files one session injects, user level first, then project
/// files farthest first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextFiles {
	/// Winning files in injection order.
	pub files:    Vec<ContextFile>,
	/// Unreadable files.
	pub warnings: Vec<Warning>,
}

/// A user-level context root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UserRoot {
	/// The configuration root.
	Config,
	/// The home directory.
	Home,
}

/// A user-level context candidate. The capability admits one user context
/// file, so the first present provider owns the scope.
#[derive(Clone, Copy, Debug)]
struct UserContextSource {
	provider: &'static str,
	root:     UserRoot,
	relative: &'static str,
}

/// The walk-up depths a project context candidate may claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContextDepth {
	/// The directory holding the nearest `.omp` directory only.
	NearestOmp,
	/// The active project root only.
	ProjectRoot,
	/// Every walk-up directory.
	Every,
}

/// A project context candidate. One file per depth: the first provider that
/// may claim the depth and holds content wins it.
#[derive(Clone, Copy, Debug)]
struct ProjectContextSource {
	provider: &'static str,
	relative: &'static str,
	depth:    ContextDepth,
}

/// User context candidates in provider-priority order.
const USER_CONTEXT_SOURCES: [UserContextSource; 5] = [
	UserContextSource {
		provider: "native",
		root:     UserRoot::Config,
		relative: "agent/AGENTS.md",
	},
	UserContextSource {
		provider: "claude",
		root:     UserRoot::Home,
		relative: ".claude/CLAUDE.md",
	},
	UserContextSource { provider: "codex", root: UserRoot::Home, relative: ".codex/AGENTS.md" },
	UserContextSource {
		provider: "gemini",
		root:     UserRoot::Home,
		relative: ".gemini/GEMINI.md",
	},
	UserContextSource {
		provider: "opencode",
		root:     UserRoot::Home,
		relative: ".config/opencode/AGENTS.md",
	},
];

/// Project context candidates in provider-priority order. Native context is
/// admitted from the nearest `.omp` root, Claude/Gemini only from the active
/// project root, and the standalone files walk every project depth.
const PROJECT_CONTEXT_SOURCES: [ProjectContextSource; 6] = [
	ProjectContextSource {
		provider: "native",
		relative: ".omp/AGENTS.md",
		depth:    ContextDepth::NearestOmp,
	},
	ProjectContextSource {
		provider: "claude",
		relative: ".claude/CLAUDE.md",
		depth:    ContextDepth::ProjectRoot,
	},
	ProjectContextSource {
		provider: "gemini",
		relative: ".gemini/GEMINI.md",
		depth:    ContextDepth::ProjectRoot,
	},
	ProjectContextSource {
		provider: "github",
		relative: ".github/copilot-instructions.md",
		depth:    ContextDepth::ProjectRoot,
	},
	ProjectContextSource {
		provider: "agents-md",
		relative: "AGENTS.md",
		depth:    ContextDepth::Every,
	},
	ProjectContextSource {
		provider: "claude-md",
		relative: "CLAUDE.md",
		depth:    ContextDepth::Every,
	},
];

impl ContextFiles {
	/// Discovers context files for `project_root`.
	#[must_use]
	pub fn discover(project_root: &Path, home: &Path, config_root: &Path) -> Self {
		let mut out = Self::default();
		for source in USER_CONTEXT_SOURCES {
			let path = match source.root {
				UserRoot::Config => config_root.join(source.relative),
				UserRoot::Home => home.join(source.relative),
			};
			let Some(content) = read_non_empty(&path, Containment::Unconfined, &mut out.warnings)
			else {
				continue;
			};
			out.files.push(ContextFile {
				path,
				content,
				level: Level::User,
				depth: 0,
				provider: Str::new_static(source.provider),
			});
			break;
		}
		let mut project = Vec::new();
		let repo_root = containment_root(project_root);
		let ancestors = walk_up(project_root, home);
		// `.omp/AGENTS.md` is read from the nearest `.omp/` directory only; the
		// standalone files walk every level.
		let nearest_config = ancestors.iter().position(|dir| dir.join(".omp").is_dir());
		for (depth, dir) in ancestors.iter().enumerate() {
			for source in PROJECT_CONTEXT_SOURCES {
				let admitted = match source.depth {
					ContextDepth::NearestOmp => nearest_config == Some(depth),
					ContextDepth::ProjectRoot => depth == 0,
					ContextDepth::Every => true,
				};
				if !admitted {
					continue;
				}
				let path = dir.join(source.relative);
				let containment = project_containment(&path, repo_root);
				let Some(content) = read_non_empty(&path, containment, &mut out.warnings) else {
					continue;
				};
				project.push(ContextFile {
					path,
					content,
					level: Level::Project,
					depth,
					provider: Str::new_static(source.provider),
				});
				break;
			}
		}
		project.reverse();
		out.files.extend(project);
		out
	}

	/// `{origin, content}` rows for the prompt's `<repo-rules>` block.
	#[must_use]
	pub fn prompt_facts(&self) -> Vec<serde_json::Value> {
		self
			.files
			.iter()
			.map(|file| {
				serde_json::json!({
					"origin": file.path.to_string_lossy(),
					"content": file.content.as_str(),
					"level": <&'static str>::from(file.level),
					"depth": file.depth,
				})
			})
			.collect()
	}
}

/// One rule document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
	/// Unique name: the file stem, or a provider-fixed name for whole-file
	/// rules (`RULES`, `RULES@project`, `cursorrules`, `clinerules`,
	/// `windsurfrules`, `global_rules`).
	pub name:           Str,
	/// Canonical path.
	pub path:           PathBuf,
	/// Body after the frontmatter.
	pub content:        Str,
	/// Frontmatter `description`.
	pub description:    Option<Str>,
	/// Frontmatter `globs` this rule applies to.
	pub globs:          Vec<Str>,
	/// Frontmatter `alwaysApply`: injected in full every turn.
	pub always_apply:   bool,
	/// Frontmatter `condition`: regex triggers for the stream-rules Director.
	pub condition:      Vec<Str>,
	/// Frontmatter `scope`: stream-rule scope tokens.
	pub scope:          Vec<Str>,
	/// Frontmatter `interruptMode` override for stream rules.
	pub interrupt_mode: Option<Str>,
	/// Frontmatter `agents`: lowercased agent-class globs, a `!` prefix
	/// negating one; empty admits every agent (see [`Rule::admits`]).
	pub agents:         Vec<Str>,
	/// Provider identity.
	pub provider:       Str,
	/// User or project level.
	pub level:          Level,
}

impl Rule {
	/// Whether this rule's `agents:` scope admits the agent class `agent`,
	/// case-insensitively: no positive glob, or one matching, and no `!` glob
	/// matching.
	#[must_use]
	pub fn admits(&self, agent: &AgentName<str>) -> bool {
		self.admits_lowercase(&agent.to_ascii_lowercase())
	}

	/// Whether the stream-rules Director owns this rule: at least one
	/// `condition` compiles for its streaming matcher
	/// ([`omp_agent::directors::stream_rules::condition_compiles`]). Such a
	/// rule leaves the prompt buckets and stays readable at `rule://`.
	#[must_use]
	pub fn is_stream_rule(&self) -> bool {
		self
			.condition
			.iter()
			.any(|pattern| omp_agent::directors::stream_rules::condition_compiles(pattern))
	}

	/// [`Self::admits`] for an already lowercased class.
	fn admits_lowercase(&self, agent: &str) -> bool {
		let mut positive = false;
		let mut included = false;
		for pattern in self.agents.iter().map(Str::as_str) {
			if let Some(negated) = pattern.strip_prefix('!') {
				if super::skills::glob_matches(negated.trim_start(), agent) {
					return false;
				}
			} else {
				positive = true;
				included = included || super::skills::glob_matches(pattern, agent);
			}
		}
		included || !positive
	}
}

/// Why `rule://<name>` served no rule body.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RuleLookupError {
	/// No rule admitted for the agent is named `name`.
	#[error("Unknown rule: {name}\nAvailable: {}", name_list(available))]
	Unknown {
		/// Requested rule name.
		name:      Str,
		/// Rules the agent may read, in discovery order.
		available: Box<[Str]>,
	},
	/// The rule exists, but its `agents:` frontmatter excludes the agent.
	#[error("Rule `{rule}` is excluded for agent `{agent}` by its `agents:` frontmatter")]
	Excluded {
		/// Requested rule name.
		rule:  Str,
		/// Agent class the rule excludes.
		agent: AgentName,
	},
}

/// `a, b, c`, or `none` for an empty list.
fn name_list(names: &[Str]) -> String {
	if names.is_empty() {
		return "none".to_owned();
	}
	names.iter().map(Str::as_str).collect::<Vec<_>>().join(", ")
}

/// `rule://` answers with the model-facing read diagnostic; the typed lookup
/// error renders exactly once, here.
impl From<RuleLookupError> for Fault {
	fn from(error: RuleLookupError) -> Self {
		Self::Source { message: Str::new(error.to_string()) }
	}
}

/// The rules one session admitted, in discovery order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveRules {
	/// Winning rules, name-unique.
	pub rules:    Vec<Rule>,
	/// Malformed and colliding documents.
	pub warnings: Vec<Warning>,
}

impl ActiveRules {
	/// Discovers rules for `project_root` from every provider in
	/// [`RULE_SOURCES`], in that order. A name collision keeps the earlier rule.
	#[must_use]
	pub fn discover(
		project_root: &Path,
		home: &Path,
		config_root: &Path,
		plugins: &ClaudePlugins,
	) -> Self {
		let mut out = Self::default();
		let mut names = BTreeSet::<Str>::new();
		let mut admit = |rule: Rule, warnings: &mut Vec<Warning>| {
			if names.insert(rule.name.clone()) {
				out.rules.push(rule);
			} else {
				warnings.push(Warning {
					path:    rule.path,
					message: Str::new(format!(
						"rule name collision: \"{}\" already loaded, skipping this one",
						rule.name
					)),
				});
			}
		};
		let mut warnings = Vec::new();
		let repo_root = containment_root(project_root);
		let ancestors = walk_up(project_root, home);
		let nearest_omp = ancestors
			.iter()
			.map(|dir| dir.join(".omp"))
			.find(|dir| dir.is_dir());
		let roots = RuleRoots {
			project_root,
			home,
			config_root,
			ancestors: &ancestors,
			nearest_omp: nearest_omp.as_deref(),
		};
		for source in RULE_SOURCES {
			for (target, level) in source.targets(&roots, plugins) {
				for rule in
					admit_target(&target, source.provider, level, source.shape, repo_root, &mut warnings)
				{
					admit(rule, &mut warnings);
				}
			}
		}
		out.warnings = warnings;
		out
	}

	/// The rule named `name`, when admitted.
	#[must_use]
	pub fn get(&self, name: &str) -> Option<&Rule> {
		self.rules.iter().find(|rule| rule.name.as_str() == name)
	}

	/// Rules admitted for the agent class `agent` ([`Rule::admits`]).
	pub fn for_agent<'a>(
		&'a self,
		agent: &'a AgentName<str>,
	) -> impl Iterator<Item = &'a Rule> + 'a {
		let agent = agent.to_ascii_lowercase();
		self
			.rules
			.iter()
			.filter(move |rule| rule.admits_lowercase(&agent))
	}

	/// The stream conditions `agent` admits, one
	/// [`RulePattern`](omp_agent::directors::stream_rules::RulePattern) per
	/// `condition` entry in discovery order: the exact input the stream-rules
	/// Director compiles, shared by kernel composition and `omp rules`.
	#[must_use]
	pub fn stream_patterns(
		&self,
		agent: &AgentName<str>,
	) -> Vec<omp_agent::directors::stream_rules::RulePattern> {
		self
			.for_agent(agent)
			.flat_map(|rule| {
				rule.condition.iter().map(move |pattern| {
					omp_agent::directors::stream_rules::RulePattern {
						name:           rule.name.clone(),
						body:           rule.content.clone(),
						pattern:        pattern.clone(),
						scope:          rule.scope.clone(),
						globs:          rule.globs.clone(),
						interrupt_mode: rule.interrupt_mode.clone(),
					}
				})
			})
			.collect()
	}

	/// The rule named `name` as the agent class `agent` may read it: an
	/// admitted rule, [`RuleLookupError::Excluded`] when its `agents:` scope
	/// leaves `agent` out, else [`RuleLookupError::Unknown`] listing only the
	/// rules `agent` may read.
	pub fn lookup(&self, name: &str, agent: &AgentName<str>) -> Result<&Rule, RuleLookupError> {
		match self.get(name) {
			Some(rule) if rule.admits(agent) => Ok(rule),
			Some(rule) => {
				Err(RuleLookupError::Excluded { rule: rule.name.clone(), agent: agent.to_owned() })
			},
			None => Err(RuleLookupError::Unknown {
				name:      Str::new(name),
				available: self
					.for_agent(agent)
					.map(|rule| rule.name.clone())
					.collect(),
			}),
		}
	}

	/// Prompt rows for `agent`: `always_apply_rules` are `{name, content, path}`
	/// injected whole; `rules` are the described
	/// rulebook entries `{name, description, globs, path}` the model reads on
	/// demand. A rule with neither `alwaysApply` nor a description is reachable
	/// only through `rule://`.
	#[must_use]
	pub fn prompt_facts(&self, agent: &AgentName<str>) -> RulePromptFacts {
		let mut facts = RulePromptFacts::default();
		for rule in self.for_agent(agent) {
			// Conditional documents are delivered by the stream-rules Director,
			// never as static instructions that bypass their condition.
			if rule.is_stream_rule() {
				continue;
			}
			if rule.always_apply {
				facts.always_apply.push(serde_json::json!({
					"name": rule.name.as_str(),
					"content": rule.content.as_str(),
					"path": rule.path.to_string_lossy(),
				}));
			} else if let Some(description) = &rule.description {
				facts.rulebook.push(serde_json::json!({
					"name": rule.name.as_str(),
					"description": description.as_str(),
					"globs": rule.globs.iter().map(Str::as_str).collect::<Vec<_>>(),
					"path": rule.path.to_string_lossy(),
				}));
			}
		}
		facts
	}
}

/// One kernel's discovered rules and the agent class its live session runs
/// as: the scope `rule://` and the prompt rule facts evaluate `agents:` with.
///
/// The class is not a second source of truth. It is rehydrated from the live
/// session's journal ([`session_agent`]) on every session switch through
/// [`omp_agent::SessionStateBridge::resync`], so a child session resumed from
/// the main chat reads rules as its own class.
#[derive(Debug)]
pub struct RuleScope {
	rules: Arc<ActiveRules>,
	agent: RwLock<AgentName>,
}

impl RuleScope {
	/// A scope over `rules` serving the agent class `agent`.
	#[must_use]
	pub const fn new(rules: Arc<ActiveRules>, agent: AgentName) -> Self {
		Self { rules, agent: RwLock::new(agent) }
	}

	/// The discovered rules, unfiltered.
	#[must_use]
	pub const fn rules(&self) -> &Arc<ActiveRules> {
		&self.rules
	}

	/// The agent class the live session runs as.
	#[must_use]
	pub fn agent(&self) -> AgentName {
		self.agent.read().clone()
	}

	/// Serves `agent` from now on.
	pub fn select(&self, agent: AgentName) {
		*self.agent.write() = agent;
	}

	/// The `rule://` resolver over this scope, installed through
	/// [`omp_envd::RegistryBridges::url_resolvers`]: it reads, lists, and
	/// completes only the rules the live agent class admits.
	#[must_use]
	pub fn resolver(self: &Arc<Self>) -> Arc<dyn ContentResolver> {
		Arc::new(RuleResolver { scope: Arc::clone(self), lines: LineOffsetCache::default() })
	}
}

impl omp_agent::SessionStateBridge for RuleScope {
	fn flush(&self, _session: &mut Session) -> Result<(), SessionError> {
		Ok(())
	}

	fn resync(&self, dom: &Dom) {
		self.select(session_agent(dom));
	}
}

/// The two prompt buckets of [`ActiveRules::prompt_facts`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RulePromptFacts {
	/// `<generic-rules>` bodies.
	pub always_apply: Vec<serde_json::Value>,
	/// `<domain-rules>` index rows.
	pub rulebook:     Vec<serde_json::Value>,
}

/// Project walk-up directories from `project_root` outward, closest first,
/// with this boundary: stop at the repository root (nearest `.git`), except
/// that a repository nested below the home
/// directory keeps walking up to — but never into — the home directory; a
/// project outside any repository stops at the home directory inclusive when
/// beneath it, and never reaches the filesystem root otherwise.
fn walk_up(project_root: &Path, home: &Path) -> Vec<PathBuf> {
	let repo_root = project_root
		.ancestors()
		.find(|dir| dir.join(".git").exists());
	let under_home = project_root.starts_with(home);
	let repo_is_home = repo_root == Some(home);
	let repo_under_home = repo_root.is_some_and(|root| root.starts_with(home)) && !repo_is_home;
	let scan_to_home = under_home && repo_under_home;
	let boundary = if scan_to_home {
		Some(home)
	} else {
		repo_root.or_else(|| under_home.then_some(home))
	};
	let include_boundary = match repo_root {
		None => under_home,
		Some(_) => boundary != Some(home) || repo_is_home,
	};
	let mut out = Vec::new();
	for dir in project_root.ancestors() {
		let at_boundary = Some(dir) == boundary;
		if at_boundary && !include_boundary {
			break;
		}
		if boundary.is_none() && dir.parent().is_none() {
			// No repository and not beneath home: the filesystem root itself
			// is never project context.
			break;
		}
		out.push(dir.to_path_buf());
		if at_boundary {
			break;
		}
	}
	out
}

/// Reads `path` through the contained project-file reader when it is a
/// non-empty regular file. Empty files contribute nothing and must not claim
/// the depth scope; a refused or unreadable file is skipped with a warning.
fn read_non_empty(
	path: &Path,
	containment: Containment<'_>,
	warnings: &mut Vec<Warning>,
) -> Option<Str> {
	match project_file::read_text(path, containment, CONTEXT_FILE_LIMIT) {
		Ok(Some(text)) if !text.trim().is_empty() => Some(Str::new(text)),
		Ok(_) => None,
		Err(error) => {
			warnings.push(error.into());
			None
		},
	}
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleHeader {
	description:    Option<String>,
	#[serde(default)]
	globs:          OneOrMany,
	#[serde(default)]
	always_apply:   bool,
	#[serde(default)]
	condition:      OneOrMany,
	#[serde(default)]
	scope:          OneOrMany,
	interrupt_mode: Option<String>,
	#[serde(default)]
	agents:         AgentScopes,
}

/// Frontmatter `agents`: one string (comma-separated), a list, or YAML's bare
/// `!name` spelling of a negated entry, which YAML parses as a tag on an empty
/// node rather than as text.
#[derive(Default)]
struct AgentScopes(Vec<String>);

impl<'de> Deserialize<'de> for AgentScopes {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_any(AgentScopesVisitor)
	}
}

struct AgentScopesVisitor;

impl<'de> serde::de::Visitor<'de> for AgentScopesVisitor {
	type Value = AgentScopes;

	fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str("an agent glob, a comma-separated string of them, or a list")
	}

	fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
		Ok(AgentScopes::default())
	}

	fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
		Ok(AgentScopes::default())
	}

	fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
		Ok(AgentScopes(value.split(',').map(str::to_owned).collect()))
	}

	fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
		let mut entries = Vec::with_capacity(seq.size_hint().unwrap_or(0));
		while let Some(AgentEntry(entry)) = seq.next_element()? {
			entries.push(entry);
		}
		Ok(AgentScopes(entries))
	}

	fn visit_enum<A: serde::de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
		Ok(AgentScopes(vec![negated_tag(data)?]))
	}
}

/// One `agents:` list entry: text, or a bare `!name` tag.
struct AgentEntry(String);

impl<'de> Deserialize<'de> for AgentEntry {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_any(AgentEntryVisitor)
	}
}

struct AgentEntryVisitor;

impl<'de> serde::de::Visitor<'de> for AgentEntryVisitor {
	type Value = AgentEntry;

	fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str("an agent glob")
	}

	fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
		Ok(AgentEntry(value.to_owned()))
	}

	fn visit_enum<A: serde::de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
		negated_tag(data).map(AgentEntry)
	}
}

/// `!name` from a YAML tag: a named tag on an empty node (`[!reviewer]`), or
/// the non-specific `!` tag on a plain scalar (`[! reviewer]`).
fn negated_tag<'de, A: serde::de::EnumAccess<'de>>(data: A) -> Result<String, A::Error> {
	use serde::de::VariantAccess as _;
	let (tag, variant) = data.variant::<String>()?;
	let tag = tag.strip_prefix('!').unwrap_or(&tag);
	if tag.is_empty() {
		let name = variant.newtype_variant::<String>()?;
		return Ok(format!("!{}", name.trim()));
	}
	variant.unit_variant()?;
	Ok(format!("!{tag}"))
}

/// A frontmatter field accepts one string, a comma-separated string, or a list.
#[derive(Default, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
	#[default]
	None,
	One(String),
	Many(Vec<String>),
}

impl OneOrMany {
	fn into_vec(self, split_commas: bool) -> Vec<Str> {
		let items = match self {
			Self::None => return Vec::new(),
			Self::One(value) if split_commas => value.split(',').map(str::to_owned).collect(),
			Self::One(value) => vec![value],
			Self::Many(values) => values,
		};
		items
			.iter()
			.map(|item| item.trim())
			.filter(|item| !item.is_empty())
			.map(Str::new)
			.collect()
	}
}

/// Splits `---` frontmatter from a Markdown document.
pub(crate) fn split_frontmatter(source: &str) -> (Option<&str>, &str) {
	let Some(rest) = source
		.strip_prefix("---\n")
		.or_else(|| source.strip_prefix("---\r\n"))
	else {
		return (None, source);
	};
	let Some(end) = rest.find("\n---") else {
		return (None, source);
	};
	let header = &rest[..end];
	let body = &rest[end + 4..];
	let body = body
		.strip_prefix("\r\n")
		.or_else(|| body.strip_prefix('\n'))
		.unwrap_or(body);
	(Some(header), body)
}

/// Builds a rule from a Markdown document.
fn load_rule(
	path: &Path,
	containment: Containment<'_>,
	name: Str,
	provider: &'static str,
	level: Level,
	warnings: &mut Vec<Warning>,
) -> Option<Rule> {
	let (canonical, text) = read_rule_text(path, containment, warnings)?;
	rule_from_text(canonical, &text, name, provider, level, warnings)
}

/// Reads a rule document: its canonical path and its text, refused when it
/// resolves outside `containment`, is not a regular file, or exceeds the size
/// bound.
fn read_rule_text(
	path: &Path,
	containment: Containment<'_>,
	warnings: &mut Vec<Warning>,
) -> Option<(PathBuf, String)> {
	let canonical = match fs::canonicalize(path) {
		Ok(canonical) => canonical,
		Err(error) => {
			warnings.push(Warning {
				path:    path.to_path_buf(),
				message: crate::fault_in("Failed to read rule file", error),
			});
			return None;
		},
	};
	match project_file::read_text(&canonical, containment, CONTEXT_FILE_LIMIT) {
		Ok(Some(text)) => Some((canonical, text)),
		Ok(None) => None,
		Err(error) => {
			warnings.push(error.into());
			None
		},
	}
}

/// Builds a rule from the text of the Markdown document at `canonical`.
fn rule_from_text(
	canonical: PathBuf,
	text: &str,
	name: Str,
	provider: &'static str,
	level: Level,
	warnings: &mut Vec<Warning>,
) -> Option<Rule> {
	let (header, body) = split_frontmatter(text);
	let header = match header.map(serde_yaml::from_str::<RuleHeader>) {
		None => RuleHeader::default(),
		Some(Ok(header)) => header,
		Some(Err(error)) => {
			warnings.push(Warning {
				path:    canonical,
				message: Str::new(format!("failed to parse rule frontmatter: {error}")),
			});
			return None;
		},
	};
	Some(Rule {
		name,
		path: canonical,
		content: Str::new(body),
		description: header
			.description
			.as_deref()
			.map(str::trim)
			.filter(|description| !description.is_empty())
			.map(Str::new),
		globs: header.globs.into_vec(true),
		always_apply: header.always_apply,
		condition: header.condition.into_vec(false),
		scope: header.scope.into_vec(true),
		interrupt_mode: header
			.interrupt_mode
			.as_deref()
			.map(str::trim)
			.filter(|value| !value.is_empty())
			.map(Str::new),
		agents: header
			.agents
			.0
			.iter()
			.map(|agent| agent.trim())
			.filter(|agent| !agent.is_empty())
			.map(|agent| Str::new(agent.to_ascii_lowercase()))
			.collect(),
		provider: Str::new_static(provider),
		level,
	})
}

/// Where a rule source's paths are anchored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Anchor {
	/// The configuration root.
	Config,
	/// The home directory.
	Home,
	/// The active project root.
	Project,
	/// The `.omp` directory of the nearest walk-up directory that has one.
	NearestOmp,
	/// Every walk-up directory, nearest first; each path under each.
	Ancestors,
	/// The nearest walk-up directory where the first path exists.
	NearestAncestor,
	/// Each enabled installed plugin's `rules/` directory, at its own scope.
	InstalledPlugins,
}

/// Which containment a whole-file rule must satisfy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileContainment {
	/// Any location: the user-level files the home directory owns.
	Unconfined,
	/// Inside the repository root.
	Repository,
	/// Inside the repository root, or inside the directory that holds a file
	/// outside it ([`project_containment`]).
	RepositoryOrOwnDir,
}

impl FileContainment {
	fn for_path<'a>(self, file: &'a Path, repo_root: &'a Path) -> Containment<'a> {
		match self {
			Self::Unconfined => Containment::Unconfined,
			Self::Repository => Containment::Within(repo_root),
			Self::RepositoryOrOwnDir => project_containment(file, repo_root),
		}
	}
}

/// What one rule source reads at each resolved target.
#[derive(Clone, Copy, Debug)]
enum RuleShape {
	/// The rule files directly below the directory, by extension.
	Dir { extensions: &'static [&'static str] },
	/// One whole file as one rule named `name`.
	File { name: &'static str, containment: FileContainment },
	/// A rule directory, or one whole file when the target is not a directory.
	DirOrFile {
		extensions:  &'static [&'static str],
		name:        &'static str,
		containment: FileContainment,
	},
	/// Every `*.instructions.md` below the directory, recursively and bounded:
	/// GitHub Copilot's path-scoped instructions (the `github` module).
	Instructions,
}

/// One provider's rule source: where it anchors, which paths, and what it
/// reads.
#[derive(Clone, Copy, Debug)]
struct RuleSource {
	provider: &'static str,
	anchor:   Anchor,
	paths:    &'static [&'static str],
	level:    Level,
	shape:    RuleShape,
}

/// Markdown rule files: `.md` and `.mdc`.
const MARKDOWN_RULES: &[&str] = &["md", "mdc"];
/// Cursor rule files; `.mdc` first, as Cursor lists them.
const CURSOR_RULES: &[&str] = &["mdc", "md"];

/// Rule providers in precedence order (ADR 0046 item 5). The table order is
/// the discovery order; a name collision keeps the earlier row.
const RULE_SOURCES: [RuleSource; 15] = [
	RuleSource {
		provider: "native",
		anchor:   Anchor::NearestOmp,
		paths:    &["rules"],
		level:    Level::Project,
		shape:    RuleShape::Dir { extensions: MARKDOWN_RULES },
	},
	RuleSource {
		provider: "native",
		anchor:   Anchor::Config,
		paths:    &["agent/rules"],
		level:    Level::User,
		shape:    RuleShape::Dir { extensions: MARKDOWN_RULES },
	},
	RuleSource {
		provider: "native",
		anchor:   Anchor::Config,
		paths:    &["agent/RULES.md"],
		level:    Level::User,
		shape:    RuleShape::File { name: "RULES", containment: FileContainment::Unconfined },
	},
	RuleSource {
		provider: "native",
		anchor:   Anchor::NearestOmp,
		paths:    &["RULES.md"],
		level:    Level::Project,
		shape:    RuleShape::File {
			name:        "RULES@project",
			containment: FileContainment::RepositoryOrOwnDir,
		},
	},
	RuleSource {
		provider: "agents",
		anchor:   Anchor::Ancestors,
		paths:    &[".agent/rules", ".agents/rules"],
		level:    Level::Project,
		shape:    RuleShape::Dir { extensions: MARKDOWN_RULES },
	},
	RuleSource {
		provider: "agents",
		anchor:   Anchor::Home,
		paths:    &[".agent/rules", ".agents/rules"],
		level:    Level::User,
		shape:    RuleShape::Dir { extensions: MARKDOWN_RULES },
	},
	RuleSource {
		provider: "claude-plugins",
		anchor:   Anchor::InstalledPlugins,
		paths:    &[],
		level:    Level::User,
		shape:    RuleShape::Dir { extensions: MARKDOWN_RULES },
	},
	RuleSource {
		provider: "cursor",
		anchor:   Anchor::Home,
		paths:    &[".cursor/rules"],
		level:    Level::User,
		shape:    RuleShape::Dir { extensions: CURSOR_RULES },
	},
	RuleSource {
		provider: "cursor",
		anchor:   Anchor::Project,
		paths:    &[".cursor/rules"],
		level:    Level::Project,
		shape:    RuleShape::Dir { extensions: CURSOR_RULES },
	},
	RuleSource {
		provider: "cursor",
		anchor:   Anchor::Project,
		paths:    &[".cursorrules"],
		level:    Level::Project,
		shape:    RuleShape::File {
			name:        "cursorrules",
			containment: FileContainment::Repository,
		},
	},
	RuleSource {
		provider: "windsurf",
		anchor:   Anchor::Home,
		paths:    &[".codeium/windsurf/memories/global_rules.md"],
		level:    Level::User,
		shape:    RuleShape::File {
			name:        "global_rules",
			containment: FileContainment::Unconfined,
		},
	},
	RuleSource {
		provider: "windsurf",
		anchor:   Anchor::Project,
		paths:    &[".windsurf/rules"],
		level:    Level::Project,
		shape:    RuleShape::Dir { extensions: &["md"] },
	},
	RuleSource {
		provider: "windsurf",
		anchor:   Anchor::Project,
		paths:    &[".windsurfrules"],
		level:    Level::Project,
		shape:    RuleShape::File {
			name:        "windsurfrules",
			containment: FileContainment::Repository,
		},
	},
	RuleSource {
		provider: "cline",
		anchor:   Anchor::NearestAncestor,
		paths:    &[".clinerules"],
		level:    Level::Project,
		shape:    RuleShape::DirOrFile {
			extensions:  &["md"],
			name:        "clinerules",
			containment: FileContainment::RepositoryOrOwnDir,
		},
	},
	RuleSource {
		provider: "github",
		anchor:   Anchor::Project,
		paths:    &[".github/instructions"],
		level:    Level::Project,
		shape:    RuleShape::Instructions,
	},
];

/// The directories a rule source may anchor to, resolved once per discovery.
struct RuleRoots<'a> {
	project_root: &'a Path,
	home:         &'a Path,
	config_root:  &'a Path,
	ancestors:    &'a [PathBuf],
	nearest_omp:  Option<&'a Path>,
}

impl RuleRoots<'_> {
	/// The anchor directories of `anchor`. `paths` selects the nearest
	/// ancestor that holds the first of them for [`Anchor::NearestAncestor`].
	fn anchored(&self, anchor: Anchor, paths: &[&str]) -> Vec<PathBuf> {
		match anchor {
			Anchor::Config => vec![self.config_root.to_path_buf()],
			Anchor::Home => vec![self.home.to_path_buf()],
			Anchor::Project => vec![self.project_root.to_path_buf()],
			Anchor::NearestOmp => self
				.nearest_omp
				.map(Path::to_path_buf)
				.into_iter()
				.collect(),
			Anchor::Ancestors => self.ancestors.to_vec(),
			Anchor::NearestAncestor => paths
				.first()
				.and_then(|first| self.ancestors.iter().find(|dir| dir.join(first).exists()))
				.cloned()
				.into_iter()
				.collect(),
			// Plugin directories come from the installed registry, not a path.
			Anchor::InstalledPlugins => Vec::new(),
		}
	}
}

impl RuleSource {
	/// The `(target, level)` pairs this source reads, in order: each anchor
	/// directory, then each path under it.
	fn targets(self, roots: &RuleRoots<'_>, plugins: &ClaudePlugins) -> Vec<(PathBuf, Level)> {
		if self.anchor == Anchor::InstalledPlugins {
			return installed_plugin_rule_dirs(plugins);
		}
		let mut targets = Vec::new();
		for base in roots.anchored(self.anchor, self.paths) {
			for relative in self.paths {
				targets.push((base.join(relative), self.level));
			}
		}
		targets
	}
}

/// The `rules/` directory of every enabled installed plugin, at its scope.
fn installed_plugin_rule_dirs(plugins: &ClaudePlugins) -> Vec<(PathBuf, Level)> {
	plugins
		.plugins
		.iter()
		.filter_map(|plugin| {
			let dir = plugin
				.claude_components()
				.and_then(|components| components.rules.as_deref())?;
			let level = match plugin.scope {
				PluginScope::Project => Level::Project,
				PluginScope::User => Level::User,
			};
			Some((dir.to_path_buf(), level))
		})
		.collect()
}

/// The rules one target yields: a directory's rule files, or one whole file.
fn admit_target(
	target: &Path,
	provider: &'static str,
	level: Level,
	shape: RuleShape,
	repo_root: &Path,
	warnings: &mut Vec<Warning>,
) -> Vec<Rule> {
	match shape {
		RuleShape::Dir { extensions } => rules_in_dir(target, provider, level, extensions, warnings),
		RuleShape::File { name, containment } => whole_file_rule(
			target,
			containment.for_path(target, repo_root),
			name,
			provider,
			level,
			warnings,
		)
		.into_iter()
		.collect(),
		RuleShape::DirOrFile { extensions, name, containment } => {
			if target.is_dir() {
				rules_in_dir(target, provider, level, extensions, warnings)
			} else {
				whole_file_rule(
					target,
					containment.for_path(target, repo_root),
					name,
					provider,
					level,
					warnings,
				)
				.into_iter()
				.collect()
			}
		},
		RuleShape::Instructions => {
			github::instruction_rules(target, repo_root, provider, level, warnings)
		},
	}
}

/// Rules from the files directly below `dir` with one of `extensions`, in
/// name order, without recursion.
fn rules_in_dir(
	dir: &Path,
	provider: &'static str,
	level: Level,
	extensions: &[&str],
	warnings: &mut Vec<Warning>,
) -> Vec<Rule> {
	let entries = match fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
		Err(error) => {
			warnings.push(Warning {
				path:    dir.to_path_buf(),
				message: crate::fault_in("Failed to read rules directory", error),
			});
			return Vec::new();
		},
	};
	let canonical_dir = match fs::canonicalize(dir) {
		Ok(path) => path,
		Err(error) => {
			warnings.push(Warning {
				path:    dir.to_path_buf(),
				message: crate::fault_in("Failed to resolve rules directory", error),
			});
			return Vec::new();
		},
	};
	let mut files = entries
		.filter_map(Result::ok)
		.map(|entry| entry.path())
		.filter(|path| {
			path.is_file()
				&& !path
					.file_name()
					.is_some_and(|name| name.to_string_lossy().starts_with('.'))
				&& path
					.extension()
					.and_then(|extension| extension.to_str())
					.is_some_and(|extension| extensions.contains(&extension))
		})
		.collect::<Vec<_>>();
	files.sort();
	files
		.into_iter()
		.filter_map(|path| {
			let canonical = match fs::canonicalize(&path) {
				Ok(canonical) if canonical.starts_with(&canonical_dir) => canonical,
				Ok(_) => {
					warnings.push(Warning {
						path,
						message: Str::new_static("rule declaration resolves outside its discovery root"),
					});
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
			let name = Str::new(canonical.file_stem()?.to_string_lossy());
			load_rule(&canonical, Containment::Within(&canonical_dir), name, provider, level, warnings)
		})
		.collect()
}

/// A whole file as one rule under a fixed `name`: the sticky `RULES.md`
/// always applies regardless of frontmatter, and the single-file forms
/// `.clinerules`, `global_rules.md`, and the legacy
/// `.cursorrules` / `.windsurfrules`. Those are project-wide instructions by
/// construction, so they always apply unless their frontmatter opts them into
/// the rulebook with a description.
fn whole_file_rule(
	path: &Path,
	containment: Containment<'_>,
	name: &'static str,
	provider: &'static str,
	level: Level,
	warnings: &mut Vec<Warning>,
) -> Option<Rule> {
	if !path.exists() {
		return None;
	}
	let mut rule = load_rule(path, containment, Str::new_static(name), provider, level, warnings)?;
	if rule.content.trim().is_empty() {
		return None;
	}
	let sticky = name.starts_with("RULES");
	rule.always_apply = sticky || rule.always_apply || rule.description.is_none();
	Some(rule)
}

/// `rule://<name>` reads a rule body; bare `rule://` lists every rule the
/// live agent class admits.
struct RuleResolver {
	scope: Arc<RuleScope>,
	lines: LineOffsetCache,
}

impl RuleResolver {
	fn rule(&self, name: &str) -> Result<&Rule, RuleLookupError> {
		self.scope.rules.lookup(name, &self.scope.agent())
	}

	fn index(&self) -> Vec<u8> {
		let agent = self.scope.agent();
		let mut text = String::from("# Rules\n\n");
		for rule in self.scope.rules.for_agent(&agent) {
			text.push_str("- rule://");
			text.push_str(&rule.name);
			if let Some(description) = &rule.description {
				text.push_str(": ");
				text.push_str(description);
			}
			if !rule.globs.is_empty() {
				text.push_str(" (");
				text.push_str(&rule.globs.join(", "));
				text.push(')');
			}
			text.push('\n');
		}
		text.into_bytes()
	}
}

#[async_trait::async_trait]
impl ContentResolver for RuleResolver {
	fn entry(&self) -> SchemeEntry {
		SchemeEntry::new(Scheme::Rule, true, false, "discovered project and user rules")
			.with_capabilities(true, true, true)
			.with_whole_body(true)
	}

	async fn read(
		&self,
		resource: &str,
		selector: &ParsedSelector,
	) -> Result<CowBytes<'static>, Fault> {
		if resource.is_empty() {
			return Ok(CowBytes::from(self.index()));
		}
		let rule = self.rule(resource.trim_end_matches('/'))?;
		let bytes = CowBytes::from(rule.content.as_bytes().to_vec());
		let ParsedSelector::Lines { ranges, .. } = selector else {
			return Ok(bytes);
		};
		let mut output = Vec::new();
		for range in ranges {
			let piece = self
				.lines
				.slice(resource, &bytes, *range)
				.map_err(|error| Fault::Invalid { message: crate::fault(error) })?;
			output.extend_from_slice(&piece);
		}
		Ok(CowBytes::from(output))
	}

	async fn list(
		&self,
		resource: &str,
		max_entries: usize,
		_max_bytes: usize,
	) -> Result<ResourceList, Fault> {
		if !resource.is_empty() {
			return Err(Fault::Invalid {
				message: Str::new(format!("rule://{resource} is a document and cannot be listed.")),
			});
		}
		let agent = self.scope.agent();
		let mut entries = Vec::new();
		let mut truncated = false;
		for rule in self.scope.rules.for_agent(&agent) {
			if entries.len() == max_entries {
				truncated = true;
				break;
			}
			entries.push(ResourceEntry {
				uri:       Str::new(format!("rule://{}", rule.name)),
				name:      rule.name.clone(),
				directory: false,
				size:      rule.content.len() as u64,
			});
		}
		Ok(ResourceList { entries, truncated })
	}

	async fn path(&self, resource: &str) -> Result<Option<Str>, Fault> {
		if resource.is_empty() {
			return Ok(None);
		}
		let rule = self.rule(resource.trim_end_matches('/'))?;
		Ok(Some(Str::new(format!("file://{}", rule.path.display()))))
	}

	async fn complete(
		&self,
		query: &str,
		max_results: usize,
	) -> Result<Vec<ResourceCompletion>, Fault> {
		let agent = self.scope.agent();
		let mut matches = self
			.scope
			.rules
			.for_agent(&agent)
			.filter_map(|rule| {
				fuzzy_score(query, &rule.name).map(|score| ResourceCompletion {
					value: Str::new(format!("rule://{}", rule.name)),
					description: rule.description.clone().unwrap_or_default(),
					score,
				})
			})
			.collect::<Vec<_>>();
		matches.sort_by(|left, right| {
			right
				.score
				.cmp(&left.score)
				.then_with(|| left.value.cmp(&right.value))
		});
		matches.truncate(max_results);
		Ok(matches)
	}
}

#[cfg(test)]
mod tests {
	use omp_ext::workspace_trust::WorkspaceTrust;

	use super::*;
	use crate::subagent::MAIN_AGENT;

	fn write(path: &Path, text: &str) {
		fs::create_dir_all(path.parent().unwrap()).unwrap();
		fs::write(path, text).unwrap();
	}

	/// A fake home with a repository two levels down and a project nested
	/// inside it: `home/work/repo/{.git}/crates/app`.
	fn layout() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
		let temp = tempfile::tempdir().unwrap();
		let home = temp.path().canonicalize().unwrap();
		let repo = home.join("work/repo");
		fs::create_dir_all(repo.join(".git")).unwrap();
		let project = repo.join("crates/app");
		fs::create_dir_all(&project).unwrap();
		(temp, home, repo, project)
	}

	#[test]
	fn context_files_walk_up_with_pi_precedence_and_depth_order() {
		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		write(&config_root.join("agent/AGENTS.md"), "user guidance");
		write(&project.join("AGENTS.md"), "app agents");
		write(&project.join("CLAUDE.md"), "app claude (loses the tie)");
		write(&repo.join("crates/CLAUDE.md"), "crates claude");
		write(&repo.join(".omp/AGENTS.md"), "repo native");
		write(&repo.join("AGENTS.md"), "repo standalone (shadowed by .omp)");
		write(&home.join("work/AGENTS.md"), "workspace level");
		write(&home.join("AGENTS.md"), "home copy never loads as project context");
		write(&repo.join("crates/AGENTS.md"), "   \n");

		let files = ContextFiles::discover(&project, &home, &config_root);
		assert!(files.warnings.is_empty(), "{:?}", files.warnings);
		let rows = files
			.files
			.iter()
			.map(|file| (file.provider.as_str(), file.level, file.depth, file.content.as_str()))
			.collect::<Vec<_>>();
		assert_eq!(rows, [
			("native", Level::User, 0, "user guidance"),
			("agents-md", Level::Project, 3, "workspace level"),
			("native", Level::Project, 2, "repo native"),
			("claude-md", Level::Project, 1, "crates claude"),
			("agents-md", Level::Project, 0, "app agents"),
		]);
		let facts = files.prompt_facts();
		assert_eq!(facts[4]["origin"], project.join("AGENTS.md").to_string_lossy().as_ref());
		assert_eq!(facts[4]["content"], "app agents");
	}

	#[test]
	fn context_scope_uses_foreign_provider_precedence() {
		let (_temp, home, _repo, project) = layout();
		let config_root = home.join(".o2");
		write(&home.join(".codex/AGENTS.md"), "codex user");
		write(&home.join(".gemini/GEMINI.md"), "gemini user");
		write(&project.join(".gemini/GEMINI.md"), "gemini project");
		write(&project.join("AGENTS.md"), "standalone loses");
		let files = ContextFiles::discover(&project, &home, &config_root);
		assert_eq!(
			files
				.files
				.iter()
				.map(|file| (file.provider.as_str(), file.content.as_str()))
				.collect::<Vec<_>>(),
			[("codex", "codex user"), ("gemini", "gemini project")]
		);

		write(&home.join(".claude/CLAUDE.md"), "claude user");
		write(&project.join(".claude/CLAUDE.md"), "claude project");
		let files = ContextFiles::discover(&project, &home, &config_root);
		assert_eq!(files.files[0].provider, "claude");
		assert_eq!(files.files.last().unwrap().provider, "claude");
	}

	/// Project context files are untrusted input: an outside symlink (the
	/// `AGENTS.md -> ~/.aws/credentials` leak), a FIFO, and an oversize file
	/// are each skipped with a static warning that never carries content,
	/// the others still load, and an inside symlink is accepted.
	#[cfg(unix)]
	#[test]
	fn context_files_refuse_escapes_special_files_and_oversize_without_blocking() {
		use std::{os::unix::fs::symlink, process::Command, sync::mpsc, thread, time::Duration};

		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		write(&home.join(".aws/credentials"), "AKIA-TOP-SECRET");
		symlink(home.join(".aws/credentials"), repo.join("AGENTS.md")).unwrap();
		assert!(
			Command::new("mkfifo")
				.arg(repo.join("crates/AGENTS.md"))
				.status()
				.unwrap()
				.success()
		);
		let oversize = vec![b'x'; usize::try_from(CONTEXT_FILE_LIMIT).unwrap() + 1];
		fs::create_dir_all(project.join(".claude")).unwrap();
		fs::write(project.join(".claude/CLAUDE.md"), oversize).unwrap();
		write(&repo.join("docs/guide.md"), "inside guide");
		symlink("../../docs/guide.md", project.join("AGENTS.md")).unwrap();
		write(&home.join("work/AGENTS.md"), "workspace level");

		let (sender, receiver) = mpsc::channel();
		thread::spawn(move || {
			let _ = sender.send(ContextFiles::discover(&project, &home, &config_root));
		});
		let files = receiver
			.recv_timeout(Duration::from_secs(10))
			.expect("a FIFO context file must be refused, not read");
		let contents = files
			.files
			.iter()
			.map(|file| file.content.as_str())
			.collect::<Vec<_>>();
		assert_eq!(contents, ["workspace level", "inside guide"]);
		let mut warnings = files
			.warnings
			.iter()
			.map(|warning| {
				(warning.path.file_name().unwrap().to_str().unwrap(), warning.message.as_str())
			})
			.collect::<Vec<_>>();
		warnings.sort_unstable();
		assert_eq!(warnings, [
			("AGENTS.md", "refused: not a regular file"),
			("AGENTS.md", "refused: resolves outside the project root"),
			("CLAUDE.md", "refused: larger than the size limit"),
		]);
		assert!(
			files
				.prompt_facts()
				.iter()
				.all(|fact| !fact.to_string().contains("AKIA"))
		);
	}

	/// The user's own `AGENTS.md` may link anywhere except into a process.
	#[cfg(target_os = "linux")]
	#[test]
	fn context_files_linked_to_a_process_environment_are_skipped() {
		use std::os::unix::fs::symlink;

		use crate::marked_process::MarkedProcess;

		let process = MarkedProcess::spawn();
		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		fs::create_dir_all(config_root.join("agent")).unwrap();
		symlink(process.environment(), config_root.join("agent/AGENTS.md")).unwrap();
		symlink(process.environment(), repo.join("AGENTS.md")).unwrap();
		write(&project.join("AGENTS.md"), "project level");

		let files = ContextFiles::discover(&project, &home, &config_root);

		assert_eq!(files.files.len(), 1);
		assert_eq!(files.files[0].content.as_str(), "project level");
		let warnings = files
			.warnings
			.iter()
			.map(|warning| warning.message.as_str())
			.collect::<Vec<_>>();
		assert_eq!(warnings, [
			"refused: belongs to a running process and can expose its memory or environment",
			"refused: resolves outside the project root",
		]);
	}

	/// The single-file rules (`.cursorrules`, `RULES.md`) resolve inside the
	/// repository too: an outside symlink is refused with a warning and the
	/// sibling rules still load.
	#[cfg(unix)]
	#[test]
	fn whole_file_rules_refuse_symlinks_out_of_the_repository() {
		use std::os::unix::fs::symlink;

		let (_temp, home, repo, _project) = layout();
		let config_root = home.join(".o2");
		write(&home.join(".aws/credentials"), "AKIA-TOP-SECRET");
		symlink(home.join(".aws/credentials"), repo.join(".cursorrules")).unwrap();
		write(&repo.join(".windsurfrules"), "windsurf rule");
		write(&repo.join("shared/rules.md"), "sticky inside");
		write(&repo.join(".omp/placeholder"), "");
		symlink("../shared/rules.md", repo.join(".omp/RULES.md")).unwrap();

		let discovered = ActiveRules::discover(&repo, &home, &config_root, &ClaudePlugins::default());
		assert!(discovered.get("cursorrules").is_none());
		assert_eq!(discovered.get("windsurfrules").unwrap().content.as_str(), "windsurf rule");
		assert_eq!(discovered.get("RULES@project").unwrap().content.as_str(), "sticky inside");
		assert_eq!(discovered.warnings.len(), 1, "{:?}", discovered.warnings);
		assert_eq!(
			discovered.warnings[0].message.as_str(),
			"refused: resolves outside the project root"
		);
		assert!(
			discovered
				.rules
				.iter()
				.all(|rule| !rule.content.contains("AKIA"))
		);
	}

	#[cfg(unix)]
	#[test]
	fn linked_rule_outside_provider_root_is_rejected_without_hiding_siblings() {
		use std::os::unix::fs::symlink;

		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		let rules = repo.join(".omp/rules");
		write(&rules.join("inside.md"), "---\nalwaysApply: true\n---\ninside");
		let outside = home.join("outside.md");
		write(&outside, "---\nalwaysApply: true\n---\noutside");
		symlink(&outside, rules.join("escape.md")).unwrap();

		let discovered =
			ActiveRules::discover(&project, &home, &config_root, &ClaudePlugins::default());
		assert!(discovered.get("inside").is_some());
		assert!(discovered.get("escape").is_none());
		assert!(
			discovered
				.warnings
				.iter()
				.any(|warning| warning.message.contains("outside its discovery root"))
		);
	}

	#[test]
	fn installed_plugin_rules_load_unless_the_plugin_is_disabled() {
		use omp_ext::claude_plugin::{InstallScope, InstalledPluginEntry, InstalledPluginsRegistry};

		let (_temp, home, _repo, project) = layout();
		let data = home.join("data");
		let on = data.join("plugins/cache/plugins/m___style___1");
		let off = data.join("plugins/cache/plugins/m___quiet___1");
		write(&on.join("rules/house-style.md"), "---\nalwaysApply: true\n---\nUse tabs.");
		write(&off.join("rules/hush.md"), "---\nalwaysApply: true\n---\nHush.");
		let mut registry = InstalledPluginsRegistry::default();
		for (id, path, enabled) in [("style@m", &on, true), ("quiet@m", &off, false)] {
			registry
				.plugins
				.insert(Str::new(id), vec![InstalledPluginEntry {
					scope: InstallScope::User,
					install_path: path.clone(),
					version: Str::new_static("1"),
					installed_at: Str::new_static("t"),
					last_updated: Str::new_static("t"),
					git_commit_sha: None,
					enabled,
				}]);
		}
		write(
			&data.join("plugins/installed_plugins.json"),
			&serde_json::to_string(&registry).unwrap(),
		);

		let plugins = ClaudePlugins::resolve(&data, &project, None, WorkspaceTrust::Untrusted);
		let rules = ActiveRules::discover(&project, &home, &home.join(".o2"), &plugins);
		let rule = rules.get("house-style").expect("installed plugin rule");
		assert_eq!(rule.provider, "claude-plugins");
		assert_eq!(rule.level, Level::User);
		assert!(rules.get("hush").is_none(), "a disabled plugin never loads");
	}

	#[test]
	fn walk_up_stops_at_the_repository_root_outside_home() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path().canonicalize().unwrap();
		let home = root.join("home");
		let repo = root.join("srv/repo");
		fs::create_dir_all(repo.join(".git")).unwrap();
		let project = repo.join("pkg");
		fs::create_dir_all(&project).unwrap();
		fs::create_dir_all(&home).unwrap();
		assert_eq!(walk_up(&project, &home), [project.clone(), repo.clone()]);
		// No repository, beneath home: the home directory itself is included.
		let bare = home.join("scratch");
		fs::create_dir_all(&bare).unwrap();
		assert_eq!(walk_up(&bare, &home), [bare.clone(), home.clone()]);
		// A repository rooted at home keeps the home-level file.
		fs::create_dir_all(home.join(".git")).unwrap();
		assert_eq!(walk_up(&bare, &home), [bare, home.clone()]);
	}

	#[test]
	fn rules_bucket_by_frontmatter_and_resolve_name_collisions_first_wins() {
		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		write(
			&repo.join(".omp/rules/style.md"),
			"---\ndescription: House style\nglobs: \"*.rs, *.toml\"\n---\nUse tabs.\n",
		);
		write(
			&repo.join(".omp/rules/always.mdc"),
			"---\nalwaysApply: true\n---\nNever force-push.\n",
		);
		write(&repo.join(".omp/rules/hidden.md"), "no frontmatter, only rule:// reaches this\n");
		write(
			&repo.join(".omp/rules/sub-only.md"),
			"---\ndescription: Subagents\nagents: [sub, review-*]\n---\nbody\n",
		);
		write(
			&repo.join(".omp/RULES.md"),
			"---\ndescription: ignored for sticky\n---\nSticky project rules.\n",
		);
		write(
			&config_root.join("agent/rules/style.md"),
			"---\ndescription: shadowed by project\n---\nuser\n",
		);
		write(&config_root.join("agent/RULES.md"), "User sticky.\n");
		write(
			&project.join(".cursor/rules/cursor.mdc"),
			"---\ndescription: Cursor rule\nglobs:\n  - src/**\n---\ncursor body\n",
		);
		write(&project.join(".cursorrules"), "legacy cursor rules\n");
		write(&repo.join(".clinerules"), "legacy cline rules\n");
		write(&repo.join(".omp/rules/broken.md"), "---\ndescription: [unclosed\n---\nbody\n");

		let rules = ActiveRules::discover(&project, &home, &config_root, &ClaudePlugins::default());
		let names = rules
			.rules
			.iter()
			.map(|rule| rule.name.as_str())
			.collect::<Vec<_>>();
		assert_eq!(names, [
			"always",
			"hidden",
			"style",
			"sub-only",
			"RULES",
			"RULES@project",
			"cursor",
			"cursorrules",
			"clinerules"
		]);
		let style = rules.get("style").unwrap();
		assert_eq!(style.provider, "native");
		assert_eq!(style.level, Level::Project);
		assert_eq!(style.globs, [Str::new_static("*.rs"), Str::new_static("*.toml")]);
		assert_eq!(style.content, "Use tabs.\n");
		assert!(rules.get("RULES@project").unwrap().always_apply, "sticky RULES.md always applies");
		assert!(rules.get("cursorrules").unwrap().always_apply);
		assert_eq!(rules.get("sub-only").unwrap().agents, [
			Str::new_static("sub"),
			Str::new_static("review-*")
		]);
		let messages = rules
			.warnings
			.iter()
			.map(|warning| warning.message.as_str())
			.collect::<Vec<_>>();
		assert!(messages.iter().any(|m| m.contains("collision")), "{messages:?}");
		assert!(messages.iter().any(|m| m.contains("frontmatter")), "{messages:?}");

		let facts = rules.prompt_facts(MAIN_AGENT);
		let always = facts
			.always_apply
			.iter()
			.map(|row| row["name"].as_str().unwrap())
			.collect::<Vec<_>>();
		assert_eq!(always, ["always", "RULES", "RULES@project", "cursorrules", "clinerules"]);
		let rulebook = facts
			.rulebook
			.iter()
			.map(|row| (row["name"].as_str().unwrap(), row["globs"].as_array().unwrap().len()))
			.collect::<Vec<_>>();
		assert_eq!(rulebook, [("style", 2), ("cursor", 1)], "hidden and sub-only stay out");
		let sub = rules.prompt_facts(AgentName::from_ref("review-bot"));
		assert!(sub.rulebook.iter().any(|row| row["name"] == "sub-only"));
	}

	#[test]
	fn stream_rules_leave_prompt_facts_remain_readable_and_filter_by_agent() {
		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		write(
			&repo.join(".omp/rules/guard.md"),
			"---\nalwaysApply: true\ncondition: ['forbidden', 'a(?=b)']\nscope: text\n---\nUse safe \
			 output.\n",
		);
		write(
			&repo.join(".omp/rules/reviewer.md"),
			"---\ncondition: review\nscope: text\nagents: reviewer\n---\nReview-only rule.\n",
		);
		let rules = ActiveRules::discover(&project, &home, &config_root, &ClaudePlugins::default());

		let facts = rules.prompt_facts(MAIN_AGENT);
		assert!(
			facts
				.always_apply
				.iter()
				.all(|row| row["name"].as_str() != Some("guard")),
			"a compiled condition removes the document from static prompt facts"
		);
		assert_eq!(
			rules
				.lookup("guard", MAIN_AGENT)
				.expect("conditional documents remain available at rule://")
				.content,
			"Use safe output.\n"
		);
		assert_eq!(
			rules
				.stream_patterns(MAIN_AGENT)
				.iter()
				.map(|pattern| pattern.pattern.as_str())
				.collect::<Vec<_>>(),
			["forbidden", "a(?=b)"],
			"the matcher receives every condition and reports invalid siblings"
		);
		let compiled = omp_agent::directors::stream_rules::StreamRuleSet::compile(
			rules.stream_patterns(MAIN_AGENT),
		);
		assert_eq!(
			compiled
				.set
				.expect("the valid sibling compiles")
				.patterns()
				.count(),
			1
		);
		assert!(matches!(
			compiled.warnings.as_slice(),
			[omp_agent::directors::stream_rules::StreamRuleWarning::Condition { rule, index: 1, .. }]
				if rule.as_str() == "guard"
		));
		assert!(
			rules
				.stream_patterns(MAIN_AGENT)
				.iter()
				.all(|pattern| pattern.name != "reviewer"),
			"child-only rules never reach the main kernel"
		);
		let reviewer_patterns = rules.stream_patterns(AgentName::from_ref("reviewer"));
		let mut reviewer_names = reviewer_patterns
			.iter()
			.map(|pattern| pattern.name.as_str())
			.collect::<Vec<_>>();
		reviewer_names.sort();
		reviewer_names.dedup();
		assert_eq!(
			reviewer_names,
			["guard", "reviewer"],
			"the reviewer child admits both rules; one entry per condition"
		);
	}

	#[tokio::test]
	async fn rule_url_reads_lists_and_completes() {
		let (_temp, home, repo, project) = layout();
		write(
			&repo.join(".omp/rules/style.md"),
			"---\ndescription: House style\n---\nline one\nline two\n",
		);
		let rules = Arc::new(ActiveRules::discover(
			&project,
			&home,
			&home.join(".o2"),
			&ClaudePlugins::default(),
		));
		let resolver = Arc::new(RuleScope::new(rules, MAIN_AGENT.to_owned())).resolver();
		assert_eq!(resolver.entry().scheme, Scheme::Rule);
		let body = resolver.read("style", &ParsedSelector::None).await.unwrap();
		assert_eq!(std::str::from_utf8(&body).unwrap(), "line one\nline two\n");
		let index = resolver.read("", &ParsedSelector::None).await.unwrap();
		assert!(
			std::str::from_utf8(&index)
				.unwrap()
				.contains("- rule://style: House style")
		);
		let listing = resolver.list("", 10, usize::MAX).await.unwrap();
		assert_eq!(listing.entries[0].uri, "rule://style");
		let completions = resolver.complete("sty", 5).await.unwrap();
		assert_eq!(completions[0].value, "rule://style");
		let missing = resolver
			.read("nope", &ParsedSelector::None)
			.await
			.unwrap_err();
		assert!(matches!(missing, Fault::Source { .. }));
	}

	/// A rule scoped by `agents` (raw frontmatter entries), always applied.
	fn scoped_rule(name: &'static str, agents: &[&'static str]) -> Rule {
		Rule {
			name:           Str::new_static(name),
			path:           PathBuf::from(format!("/rules/{name}.md")),
			content:        Str::new_static("body\n"),
			description:    Some(Str::new_static("scoped")),
			globs:          Vec::new(),
			always_apply:   true,
			condition:      Vec::new(),
			scope:          Vec::new(),
			interrupt_mode: None,
			agents:         agents.iter().copied().map(Str::new_static).collect(),
			provider:       Str::new_static("native"),
			level:          Level::Project,
		}
	}

	fn admitted(rules: &ActiveRules, agent: &str) -> Vec<String> {
		rules
			.for_agent(AgentName::from_ref(agent))
			.map(|rule| rule.name.to_string())
			.collect()
	}

	#[test]
	fn negated_agents_subtract_from_the_positive_set() {
		let rules = ActiveRules {
			rules:    vec![
				scoped_rule("everyone", &[]),
				scoped_rule("not-reviewer", &["!reviewer"]),
				scoped_rule("not-scout-or-task", &["!scout", "!task"]),
				scoped_rule("reviewers-but-bot", &["review*", "!review-bot"]),
				scoped_rule("negation-wins", &["main", "!main"]),
				scoped_rule("spaced", &["! scout"]),
			],
			warnings: Vec::new(),
		};
		assert_eq!(admitted(&rules, "main"), [
			"everyone",
			"not-reviewer",
			"not-scout-or-task",
			"spaced"
		]);
		assert_eq!(admitted(&rules, "reviewer"), [
			"everyone",
			"not-scout-or-task",
			"reviewers-but-bot",
			"spaced"
		]);
		assert_eq!(admitted(&rules, "Review-Bot"), [
			"everyone",
			"not-reviewer",
			"not-scout-or-task",
			"spaced"
		]);
		assert_eq!(admitted(&rules, "scout"), ["everyone", "not-reviewer"]);
		assert_eq!(admitted(&rules, "task"), ["everyone", "not-reviewer", "spaced"]);
	}

	#[test]
	fn negated_agents_parse_from_every_frontmatter_spelling() {
		let (_temp, home, repo, project) = layout();
		for (name, agents) in [
			("quoted", "[\"!Reviewer\", \"review-*\"]"),
			("comma", "\"!scout, !task\""),
			("bare-flow", "[!reviewer, main, ! scout]"),
			("bare-one", "!reviewer"),
			("bare-block", "\n  - !reviewer\n  - \"!scout\""),
		] {
			write(
				&repo.join(format!(".omp/rules/{name}.md")),
				&format!("---\nalwaysApply: true\nagents: {agents}\n---\nbody\n"),
			);
		}
		let rules =
			ActiveRules::discover(&project, &home, &home.join(".o2"), &ClaudePlugins::default());
		assert!(rules.warnings.is_empty(), "{:?}", rules.warnings);
		let agents = |name: &str| {
			rules
				.get(name)
				.unwrap()
				.agents
				.iter()
				.map(Str::as_str)
				.collect::<Vec<_>>()
		};
		assert_eq!(agents("quoted"), ["!reviewer", "review-*"]);
		assert_eq!(agents("comma"), ["!scout", "!task"]);
		assert_eq!(agents("bare-flow"), ["!reviewer", "main", "!scout"]);
		assert_eq!(agents("bare-one"), ["!reviewer"]);
		assert_eq!(agents("bare-block"), ["!reviewer", "!scout"]);

		let mine = |agent: &str| admitted(&rules, agent);
		assert_eq!(mine("review-bot"), ["bare-block", "bare-one", "comma", "quoted"]);
		assert_eq!(mine("reviewer"), ["comma"]);
		assert_eq!(mine("scout"), ["bare-one"]);
		assert_eq!(mine("main"), ["bare-block", "bare-flow", "bare-one", "comma"]);
	}

	#[tokio::test]
	async fn rule_url_refuses_rules_excluded_for_the_live_agent() {
		let rules = Arc::new(ActiveRules {
			rules:    vec![
				scoped_rule("main-only", &["main"]),
				scoped_rule("not-scout", &["!scout"]),
				scoped_rule("scout-only", &["scout"]),
			],
			warnings: Vec::new(),
		});
		let scope = Arc::new(RuleScope::new(Arc::clone(&rules), AgentName::new("scout")));
		let resolver = scope.resolver();

		assert_eq!(
			rules.lookup("main-only", AgentName::from_ref("scout")),
			Err(RuleLookupError::Excluded {
				rule:  Str::new_static("main-only"),
				agent: AgentName::new("scout"),
			})
		);
		assert_eq!(
			rules.lookup("nope", AgentName::from_ref("scout")),
			Err(RuleLookupError::Unknown {
				name:      Str::new_static("nope"),
				available: Box::new([Str::new_static("scout-only")]),
			}),
			"the unknown-rule listing names only rules the agent may read"
		);
		assert_eq!(
			rules
				.lookup("scout-only", AgentName::from_ref("scout"))
				.unwrap()
				.name,
			"scout-only"
		);

		for excluded in ["main-only", "not-scout"] {
			let fault = resolver
				.read(excluded, &ParsedSelector::None)
				.await
				.unwrap_err();
			assert_eq!(
				fault,
				Fault::from(RuleLookupError::Excluded {
					rule:  Str::new(excluded),
					agent: AgentName::new("scout"),
				})
			);
			assert!(fault.message().contains("excluded for agent `scout`"), "{fault:?}");
			assert!(resolver.path(excluded).await.is_err(), "no path leaks for {excluded}");
		}
		let body = resolver
			.read("scout-only", &ParsedSelector::None)
			.await
			.unwrap();
		assert_eq!(&body[..], b"body\n");

		let index = resolver.read("", &ParsedSelector::None).await.unwrap();
		let index = std::str::from_utf8(&index).unwrap();
		assert!(index.contains("rule://scout-only"), "{index}");
		assert!(!index.contains("main-only") && !index.contains("not-scout"), "{index}");
		let listing = resolver.list("", 10, usize::MAX).await.unwrap();
		assert_eq!(
			listing
				.entries
				.iter()
				.map(|entry| entry.uri.as_str())
				.collect::<Vec<_>>(),
			["rule://scout-only"]
		);
		let completions = resolver.complete("", 10).await.unwrap();
		assert_eq!(
			completions
				.iter()
				.map(|row| row.value.as_str())
				.collect::<Vec<_>>(),
			["rule://scout-only"],
			"autocomplete never offers an excluded rule"
		);

		// The live session switches to `main`: the scope follows it.
		scope.select(MAIN_AGENT.to_owned());
		assert!(
			resolver
				.read("main-only", &ParsedSelector::None)
				.await
				.is_ok()
		);
		assert!(
			resolver
				.read("scout-only", &ParsedSelector::None)
				.await
				.is_err()
		);
		let completions = resolver.complete("", 10).await.unwrap();
		assert_eq!(
			completions
				.iter()
				.map(|row| row.value.as_str())
				.collect::<Vec<_>>(),
			["rule://main-only", "rule://not-scout"]
		);
	}
	/// Every rule source written once, in the pinned discovery order. The
	/// provider table must reproduce this order exactly (ADR 0046 item 5).
	#[test]
	fn rule_sources_admit_in_pinned_precedence_order() {
		use omp_ext::claude_plugin::{InstallScope, InstalledPluginEntry, InstalledPluginsRegistry};

		let (_temp, home, repo, project) = layout();
		let config_root = home.join(".o2");
		write(&repo.join(".omp/rules/np.md"), "np");
		write(&config_root.join("agent/rules/nu.md"), "nu");
		write(&config_root.join("agent/RULES.md"), "sticky user");
		write(&repo.join(".omp/RULES.md"), "sticky project");
		write(&project.join(".agents/rules/ap_app.md"), "ap app");
		write(&repo.join(".agent/rules/ap_repo.md"), "ap repo");
		write(&home.join(".agent/rules/au.md"), "au");
		write(&home.join(".cursor/rules/cu.mdc"), "cu");
		write(&project.join(".cursor/rules/cp.mdc"), "cp");
		write(&project.join(".cursorrules"), "cursorrules");
		write(&home.join(".codeium/windsurf/memories/global_rules.md"), "global");
		write(&project.join(".windsurf/rules/wp.md"), "wp");
		write(&project.join(".windsurfrules"), "windsurfrules");
		write(&repo.join(".clinerules/cl.md"), "cl");

		let data = home.join("data");
		let plugin = data.join("plugins/cache/plugins/h___house___1");
		write(&plugin.join("rules/house.md"), "house");
		let mut registry = InstalledPluginsRegistry::default();
		registry
			.plugins
			.insert(Str::new("house@h"), vec![InstalledPluginEntry {
				scope:          InstallScope::User,
				install_path:   plugin,
				version:        Str::new_static("1"),
				installed_at:   Str::new_static("t"),
				last_updated:   Str::new_static("t"),
				git_commit_sha: None,
				enabled:        true,
			}]);
		write(
			&data.join("plugins/installed_plugins.json"),
			&serde_json::to_string(&registry).unwrap(),
		);

		let plugins = ClaudePlugins::resolve(&data, &project, None, WorkspaceTrust::Untrusted);
		let rules = ActiveRules::discover(&project, &home, &config_root, &plugins);
		assert!(rules.warnings.is_empty(), "{:?}", rules.warnings);
		let order = rules
			.rules
			.iter()
			.map(|rule| (rule.provider.as_str(), rule.name.as_str(), rule.level))
			.collect::<Vec<_>>();
		assert_eq!(order, [
			("native", "np", Level::Project),
			("native", "nu", Level::User),
			("native", "RULES", Level::User),
			("native", "RULES@project", Level::Project),
			("agents", "ap_app", Level::Project),
			("agents", "ap_repo", Level::Project),
			("agents", "au", Level::User),
			("claude-plugins", "house", Level::User),
			("cursor", "cu", Level::User),
			("cursor", "cp", Level::Project),
			("cursor", "cursorrules", Level::Project),
			("windsurf", "global_rules", Level::User),
			("windsurf", "wp", Level::Project),
			("windsurf", "windsurfrules", Level::Project),
			("cline", "cl", Level::Project),
		]);
	}

	/// Every subset of the user context candidates admits exactly the first
	/// present provider in priority order.
	#[test]
	fn user_context_admits_the_first_present_provider_for_every_subset() {
		const USER: [(&str, &str); 5] = [
			("native", "agent/AGENTS.md"),
			("claude", ".claude/CLAUDE.md"),
			("codex", ".codex/AGENTS.md"),
			("gemini", ".gemini/GEMINI.md"),
			("opencode", ".config/opencode/AGENTS.md"),
		];
		for mask in 0_u32..32 {
			let (_temp, home, _repo, project) = layout();
			let config_root = home.join(".o2");
			for (bit, (provider, relative)) in USER.iter().enumerate() {
				if ((mask >> bit) & 1) == 1 {
					let base = if *provider == "native" {
						&config_root
					} else {
						&home
					};
					write(&base.join(relative), &format!("{provider} user"));
				}
			}
			let expected = USER
				.iter()
				.enumerate()
				.find(|(bit, _)| ((mask >> bit) & 1) == 1)
				.map(|(_, (provider, _))| *provider);
			let files = ContextFiles::discover(&project, &home, &config_root);
			let got = files
				.files
				.iter()
				.filter(|file| file.level == Level::User)
				.map(|file| file.provider.as_str())
				.collect::<Vec<_>>();
			assert_eq!(got, expected.into_iter().collect::<Vec<_>>(), "mask {mask:05b}");
		}
	}

	/// Every subset of the project-root context candidates admits exactly the
	/// first present provider at that depth. The native row needs a `.omp`
	/// directory, which the subset creates when it includes that row.
	#[test]
	fn project_context_admits_the_first_present_provider_at_one_depth() {
		const PROJECT: [(&str, &str); 5] = [
			("native", ".omp/AGENTS.md"),
			("claude", ".claude/CLAUDE.md"),
			("gemini", ".gemini/GEMINI.md"),
			("agents-md", "AGENTS.md"),
			("claude-md", "CLAUDE.md"),
		];
		for mask in 0_u32..32 {
			let (_temp, home, _repo, project) = layout();
			let config_root = home.join(".o2");
			for (bit, (_, relative)) in PROJECT.iter().enumerate() {
				if ((mask >> bit) & 1) == 1 {
					write(&project.join(relative), "project");
				}
			}
			let expected = PROJECT
				.iter()
				.enumerate()
				.find(|(bit, _)| ((mask >> bit) & 1) == 1)
				.map(|(_, (provider, _))| *provider);
			let files = ContextFiles::discover(&project, &home, &config_root);
			let got = files
				.files
				.iter()
				.filter(|file| file.level == Level::Project)
				.map(|file| file.provider.as_str())
				.collect::<Vec<_>>();
			assert_eq!(got, expected.into_iter().collect::<Vec<_>>(), "mask {mask:05b}");
			assert!(files.files.iter().all(|file| file.depth == 0), "mask {mask:05b}");
		}
	}
}
