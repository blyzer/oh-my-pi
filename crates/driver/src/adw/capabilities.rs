//! One approval, before the first phase, for everything that a workflow's
//! phases need beyond the user's sandbox settings.
//!
//! A phase declares its [`omp_adw::Needs`] in the workflow file. [`Preflight`]
//! turns them into real directories and endpoints, shows all of them with the
//! rest of the workflow, and records one answer
//! ([`omp_ext::workflow_capability`]). There is no answer for a part of a
//! workflow. Without a terminal nobody is asked: the run stops with a refusal
//! for each phase that lacks a grant.
//!
//! The grant is checked again before a phase starts. By then an earlier phase
//! may have moved a directory, or the user may have taken the grant back.

use std::{
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
};

use omp_adw::{Phase, Requirement, ToolCache, WriteScope};
use omp_core::{Str, StrMut, sf};
use omp_envd::exec_settings::{
	SV_SANDBOX_WRITABLE_ROOTS, SandboxGrant, canonical_protected_location, protected_write_paths,
	refuse_protected_write,
};
use omp_exec::{MissingCapability, Refusal};
use omp_ext::{
	claude_plugin::ClaudeCodeHome,
	external_agent::WorkflowText,
	trust::{GrantPersistenceError, GrantsFile, GrantsFileError, grants_path},
	workflow_capability::PhaseCapabilities,
	workspace_trust::{CanonicalHome, TrustChannel},
};
use omp_journal::runlog::{CapabilityRefusal, GrantedPhase};

use super::{
	PhaseSpec, RefusedCommand, WorkflowDefinition,
	git_hold::{GitPlace, GitPlaceError},
};
use crate::discovery::protected::{
	ProtectedLocationError, check_not_group_or_other_writable, check_protected_location,
	exec_writable_roots,
};

/// Directories whose entries a later omp or git command runs or obeys,
/// wherever they lie.
const CONTROL_DIRECTORIES: [&str; 3] = [".git", ".omp", ".agents"];

/// Where the system keeps devices, processes and the sockets of its services,
/// among them those of container engines.
const SYSTEM_DIRECTORIES: [&str; 5] = ["/dev", "/proc", "/sys", "/run", "/var/run"];

/// How much of a model phase's prompt the preflight shows.
const SHOWN_PROMPT_CHARS: usize = 160;

/// How many repositories in one granted directory the preflight names.
const SHOWN_REPOSITORIES: usize = 10;

/// How many entries of a granted directory the preflight looks at.
const SEARCHED_ENTRIES: usize = 500_000;

/// One phase that may not run, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PhaseRefusal {
	/// The phase.
	pub phase:   Str,
	/// What it lacks.
	pub refused: RefusedCommand,
}

/// Why a workflow did not get what its phases need.
#[derive(Debug, thiserror::Error)]
pub enum CapabilityError {
	/// These phases ask for something that nobody granted, or that cannot be
	/// granted. No phase ran.
	#[error("the workflow did not start{}", list(.refusals))]
	Refused {
		/// Every such phase, in workflow order.
		refusals: Vec<PhaseRefusal>,
	},
	/// The user did not agree.
	#[error("nothing was granted, so the workflow did not start")]
	Declined,
	/// The grant file could not be read.
	#[error("the grant file could not be read")]
	Read(#[from] GrantsFileError),
	/// The answer could not be recorded, so it does not count.
	#[error("the answer could not be recorded, so the workflow did not start")]
	Persist(#[from] GrantPersistenceError),
	/// The recorded answer is not in the grant file.
	#[error("the recorded answer could not be read back, so the workflow did not start")]
	NotRecorded,
	/// The terminal failed.
	#[error("the question could not be shown")]
	Terminal(#[source] io::Error),
}

fn list(refusals: &[PhaseRefusal]) -> String {
	let mut text = String::new();
	for PhaseRefusal { phase, refused } in refusals {
		let _ = write!(text, "\nphase `{}`: {}", shown(phase, usize::MAX), refused.text);
	}
	text
}

/// Why the user cannot be asked for one declared directory.
#[derive(Debug, thiserror::Error)]
enum DirectoryError {
	#[error("it does not exist; create the directory first")]
	Missing,
	#[error("it cannot be resolved ({source})")]
	Unresolved {
		#[source]
		source: io::Error,
	},
	#[error("it is not a directory")]
	NotDirectory,
	#[error("its path is not valid UTF-8")]
	NotUtf8,
	#[error("{rule}; no workflow can be granted it")]
	Never { rule: &'static str },
	#[error(transparent)]
	Git(#[from] GitPlaceError),
	#[error(
		"it leads to {}, outside the project, but the phase requires write = \"workspace-write\"",
		canonical.display()
	)]
	OutsideProject { canonical: PathBuf },
}

/// What one project may never grant, and where its answers are kept.
#[derive(Debug)]
pub struct Places {
	root:     PathBuf,
	data_dir: PathBuf,
	home:     CanonicalHome,
	/// Directories of omp and of the system. Neither they nor what holds one of
	/// them can be granted.
	owned:    Vec<PathBuf>,
	/// The project's git directories outside of it. Only a commit writes there.
	git:      Vec<PathBuf>,
	/// Where commands can write under the user's settings.
	writable: Vec<PathBuf>,
	/// The user's own tool caches, which no phase writes.
	shared:   Vec<(ToolCache, PathBuf)>,
}

impl Places {
	/// Collects the places for the project at the canonical path `root`.
	#[must_use]
	pub fn new(root: &Path, data_dir: &Path, ctx: &omp_con::Ctx) -> Self {
		let mut owned = vec![data_dir.to_path_buf()];
		owned.extend(omp_core::dirs::data_dir(None).ok());
		owned.extend(ClaudeCodeHome::detect().map(|claude| claude.config_dir().to_path_buf()));
		if let Some(home) = omp_core::dirs::home_dir() {
			let native = omp_core::dirs::native_directories(&home);
			owned.extend([native.data, native.state, native.cache]);
			owned.push(omp_core::dirs::config_dir(&home));
			owned.extend(protected_write_paths(data_dir, &home));
			owned.extend([".omp", ".agents", ".claude"].map(|name| home.join(name)));
		}
		owned.extend(SYSTEM_DIRECTORIES.map(PathBuf::from));
		let canonical = |paths: Vec<PathBuf>| {
			paths
				.into_iter()
				.map(|path| canonical_protected_location(&path).unwrap_or(path))
				.collect()
		};
		let configured = SV_SANDBOX_WRITABLE_ROOTS
			.get(ctx)
			.iter()
			.map(|root| PathBuf::from(root.as_str()))
			.collect::<Vec<_>>();
		let home = omp_core::dirs::home_dir().unwrap_or_default();
		let moved = [
			(ToolCache::Cargo, "CARGO_HOME"),
			(ToolCache::Npm, "npm_config_cache"),
			(ToolCache::Npm, "NPM_CONFIG_CACHE"),
		]
		.into_iter()
		.filter_map(|(tool, name)| Some((tool, PathBuf::from(std::env::var_os(name)?))));
		let shared = [(ToolCache::Cargo, home.join(".cargo")), (ToolCache::Npm, home.join(".npm"))]
			.into_iter()
			.chain(moved)
			.filter(|(_, path)| path.is_absolute())
			.map(|(tool, path)| (tool, canonical_protected_location(&path).unwrap_or(path)))
			.collect();
		Self {
			shared,
			root: root.to_path_buf(),
			data_dir: data_dir.to_path_buf(),
			home: CanonicalHome::current(),
			owned: canonical(owned),
			git: canonical(git_directories(root)),
			writable: exec_writable_roots(root, &configured),
		}
	}

	/// Why the canonical directory `path` can never be granted; `None` when the
	/// user may grant it.
	fn never(&self, path: &Path) -> Option<&'static str> {
		if path.parent().is_none() {
			return Some("it is the root of the file system");
		}
		if self.home.subtree_too_broad(path) {
			return Some("it is your home directory, or holds it");
		}
		if path != self.root && self.root.starts_with(path) {
			return Some("it holds the project with its protected directories");
		}
		if path.components().any(|part| {
			let part = part.as_os_str();
			CONTROL_DIRECTORIES
				.iter()
				.any(|name| part.eq_ignore_ascii_case(name))
		}) {
			return Some("it lies in a directory that git or omp takes instructions from");
		}
		if [&self.owned, &self.git]
			.into_iter()
			.any(|owned| overlaps(owned, path))
		{
			return Some("it belongs to omp, git or the system, or holds something that does");
		}
		if self
			.shared
			.iter()
			.any(|(_, shared)| overlaps(std::slice::from_ref(shared), path))
		{
			return Some(
				"your own builds run what lies in the cache of cargo or npm there; use needs.cache",
			);
		}
		None
	}

	/// Finds the git directory that a phase with `needs.git` commits in.
	fn resolve_git(&self, requires: Requirement) -> Result<PathBuf, DirectoryError> {
		let place = GitPlace::of(&self.root)?;
		for path in [&place.directory, &place.common] {
			if path.to_str().is_none() {
				return Err(DirectoryError::NotUtf8);
			}
			// `.git` can be a file that names any directory.
			if self.home.subtree_too_broad(path) || overlaps(&self.owned, path) {
				return Err(DirectoryError::Never {
					rule: "its git directory belongs to something else",
				});
			}
			if requires.write == Some(WriteScope::WorkspaceWrite) && !path.starts_with(&self.root) {
				return Err(DirectoryError::OutsideProject { canonical: path.clone() });
			}
		}
		Ok(place.directory)
	}

	/// Resolves one declared directory to the one that the user is asked about.
	fn resolve(&self, declared: &str, requires: Requirement) -> Result<PathBuf, DirectoryError> {
		let path = self.root.join(declared);
		let canonical = fs::canonicalize(&path).map_err(|source| {
			if source.kind() == io::ErrorKind::NotFound {
				DirectoryError::Missing
			} else {
				DirectoryError::Unresolved { source }
			}
		})?;
		if !canonical.is_dir() {
			return Err(DirectoryError::NotDirectory);
		}
		if canonical.to_str().is_none() {
			return Err(DirectoryError::NotUtf8);
		}
		if let Some(rule) = self.never(&canonical) {
			return Err(DirectoryError::Never { rule });
		}
		if requires.write == Some(WriteScope::WorkspaceWrite) && !canonical.starts_with(&self.root) {
			return Err(DirectoryError::OutsideProject { canonical });
		}
		Ok(canonical)
	}

	/// Refuses a grant file that a command could have written: one inside the
	/// project, a temporary directory or another writable root, behind a link,
	/// or open to other users. Moving the data directory there forges nothing.
	///
	/// # Errors
	///
	/// [`ProtectedLocationError`] names what is wrong with the place.
	pub fn check_store(&self) -> Result<(), ProtectedLocationError> {
		let store = self.data_dir.join("ext");
		check_not_group_or_other_writable(&store)?;
		for location in [store, grants_path(&self.data_dir)] {
			check_protected_location(&location, &self.writable)?;
		}
		Ok(())
	}

	/// Whether the user granted `text` exactly `phases`, in a place that counts.
	fn holds(
		&self,
		text: &WorkflowText,
		phases: &[PhaseCapabilities],
	) -> Result<bool, GrantsFileError> {
		Ok(self.check_store().is_ok()
			&& GrantsFile::read(&grants_path(&self.data_dir))?.grants_capabilities(text, phases))
	}

	/// Whether `held`, one phase of the granted `phases`, may start now.
	///
	/// # Errors
	///
	/// [`GrantsFileError`] when the grant file cannot be read.
	pub fn admits(
		&self,
		text: &WorkflowText,
		phases: &[PhaseCapabilities],
		held: &PhaseCapabilities,
	) -> Result<Option<RefusedCommand>, GrantsFileError> {
		if !self.holds(text, phases)? {
			return Ok(Some(lacking(text, held, "the user's grant for it is gone")));
		}
		let moved = held.write.iter().find(|path| {
			fs::canonicalize(path).ok().as_ref() != Some(path) || self.never(path).is_some()
		});
		if let Some(path) = moved {
			let reason = sf!("{} is not the directory that was granted any more", path.display());
			return Ok(Some(lacking(text, held, &reason)));
		}
		Ok(held.git.as_ref().and_then(|git| {
			let now = self.resolve_git(Requirement::default());
			(now.ok().as_ref() != Some(git))
				.then(|| lacking(text, held, "the project has another git directory now"))
		}))
	}

	/// The line of the workflow file that would declare what `refusal` missed,
	/// or `None` when no declaration opens it.
	#[must_use]
	pub fn key(&self, refusal: &Refusal) -> Option<Str> {
		match &refusal.missing {
			MissingCapability::Write { path } | MissingCapability::Remove { path } => {
				self.write_key(Path::new(path.as_str()))
			},
			MissingCapability::Network { host, port, .. } => {
				let endpoint = sf!("{host}:{port}").parse::<omp_adw::Endpoint>().ok()?;
				Some(if endpoint.port() == 443 {
					sf!("needs.network = [\"{}\"]", endpoint.host())
				} else {
					sf!("needs.network = [\"{endpoint}\"]")
				})
			},
			MissingCapability::Read { .. }
			| MissingCapability::Sandbox { .. }
			| MissingCapability::Unidentified => None,
		}
	}

	/// As [`Self::key`], for a refused write to `path`.
	#[must_use]
	pub fn write_key(&self, path: &Path) -> Option<Str> {
		if !path.is_absolute() {
			return None;
		}
		let directory = path
			.ancestors()
			.skip(1)
			.find_map(|directory| fs::canonicalize(directory).ok())?;
		// What lies in a protected directory of the project stays closed also
		// when the directory above it is granted.
		let target = directory.join(path.file_name()?);
		if GitPlace::of(&self.root).is_ok_and(|git| git.commits_to(&target))
			&& self.resolve_git(Requirement::default()).is_ok()
		{
			return Some(Str::new_static("needs.git = true"));
		}
		if let Some((tool, _)) = self
			.shared
			.iter()
			.find(|(_, shared)| target.starts_with(shared))
		{
			return Some(sf!("needs.cache = [\"{tool}\"]"));
		}
		if self.never(&directory).is_some() || self.never(&target).is_some() {
			return None;
		}
		let directory = toml::Value::String(directory.to_str()?.to_owned());
		Some(sf!("needs.write = [{directory}]"))
	}
}

/// The lines of the question about repositories in the granted directory
/// `path`. Git runs programs that their settings and hooks name, so a phase
/// that can write there decides what the user's next git command runs. The
/// sandbox closes only the `.git` of `path` itself.
fn nested_repositories(path: &Path) -> String {
	let mut found = Vec::new();
	let mut open = vec![path.to_path_buf()];
	let mut left = SEARCHED_ENTRIES;
	'search: while let Some(directory) = open.pop() {
		let bare = ["HEAD", "objects", "refs"]
			.iter()
			.all(|name| directory.join(name).exists());
		if bare || (directory != path && fs::symlink_metadata(directory.join(".git")).is_ok()) {
			found.push(directory.clone());
		}
		if bare {
			continue;
		}
		for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
			if left == 0 {
				break 'search;
			}
			left -= 1;
			if entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != ".git" {
				open.push(entry.path());
			}
		}
	}
	found.sort();
	let mut lines = String::new();
	for repository in found.iter().take(SHOWN_REPOSITORIES) {
		let _ = writeln!(
			lines,
			"      and so change what git runs for you in the repository {}",
			shown(&repository.to_string_lossy(), usize::MAX)
		);
	}
	if found.len() > SHOWN_REPOSITORIES {
		let more = found.len() - SHOWN_REPOSITORIES;
		let _ = writeln!(lines, "      and in {more} more repositories there");
	}
	if left == 0 {
		lines
			.push_str("      there can be more repositories: the directory is too large to search\n");
	}
	lines
}

/// Whether `path` lies in one of the `owned` places or holds one.
fn overlaps(owned: &[PathBuf], path: &Path) -> bool {
	owned.iter().any(|owned| owned.starts_with(path)) || refuse_protected_write(path, owned).is_err()
}

/// The real git directories of a project whose `.git` is a file, as in a linked
/// worktree or a submodule.
pub(super) fn git_directories(root: &Path) -> Vec<PathBuf> {
	let link = root.join(".git");
	let Some(target) = fs::read_to_string(&link)
		.ok()
		.and_then(|text| Some(root.join(text.lines().next()?.strip_prefix("gitdir: ")?.trim())))
	else {
		return Vec::new();
	};
	let common = fs::read_to_string(target.join("commondir"))
		.ok()
		.map(|text| target.join(text.trim()));
	common.into_iter().chain([target]).collect()
}

/// The question that comes before the first phase of one workflow.
#[derive(Clone, Copy, Debug)]
pub struct Preflight<'a> {
	/// The workflow as it was loaded; nothing is read from its file again.
	pub definition: &'a WorkflowDefinition,
	/// Where the project lies and what it may never grant.
	pub places:     &'a Places,
}

impl Preflight<'_> {
	/// The workflow as a grant names it.
	#[must_use]
	pub fn text(&self) -> WorkflowText {
		self.definition.text_in(&self.places.root)
	}

	/// What each phase that needs something would get.
	///
	/// # Errors
	///
	/// A refusal for each phase that asks for something nobody can grant.
	pub fn resolve(&self) -> Result<Vec<PhaseCapabilities>, Vec<PhaseRefusal>> {
		let mut resolved = Vec::new();
		let mut refusals = Vec::new();
		for phase in self.definition.workflow().phases() {
			let needs = self.definition.needs(&phase.name);
			if needs.is_empty() {
				continue;
			}
			let mut capabilities =
				PhaseCapabilities { phase: Str::new(phase.name.as_str()), ..Default::default() };
			let mut problems = StrMut::new("");
			for declared in &needs.write {
				match self.places.resolve(declared, phase.requires) {
					Ok(path) if capabilities.write.contains(&path) => {},
					Ok(path) => capabilities.write.push(path),
					Err(error) => {
						let declared = shown(declared, usize::MAX);
						// lintx-allow: error-format the refusal is shown as text
						problems.push_str(&sf!("\n  needs.write `{declared}`: {error}"));
					},
				}
			}
			for endpoint in &needs.network {
				let endpoint = sf!("{endpoint}");
				if !capabilities.network.contains(&endpoint) {
					capabilities.network.push(endpoint);
				}
			}
			for tool in &needs.cache {
				let tool = Str::new_static(tool.into());
				if !capabilities.cache.contains(&tool) {
					capabilities.cache.push(tool);
				}
			}
			if needs.git {
				match self.places.resolve_git(phase.requires) {
					Ok(path) => capabilities.git = Some(path),
					Err(error) => {
						// lintx-allow: error-format the refusal is shown as text
						problems.push_str(&sf!("\n  needs.git: {error}"));
					},
				}
			}
			if problems.is_empty() {
				resolved.push(capabilities);
			} else {
				refusals.push(PhaseRefusal {
					phase:   capabilities.phase,
					refused: RefusedCommand {
						refusal:  CapabilityRefusal {
							capability:  Str::new_static("workflow-grant"),
							target:      None,
							enforced_by: Str::new_static("host"),
							key:         None,
						},
						text:     sf!("it needs something that cannot be granted{}", problems.freeze()),
						guidance: None,
					},
				});
			}
		}
		if refusals.is_empty() {
			Ok(resolved)
		} else {
			Err(refusals)
		}
	}

	/// Gets the user's answer for the whole workflow: the stored one, or else a
	/// new one from `ask`, which shows the text and says whether the user
	/// agreed. Pass `None` where no person sits at a terminal.
	///
	/// # Errors
	///
	/// [`CapabilityError`]. In each case no phase may run.
	pub fn authorize(
		&self,
		ask: Option<impl FnOnce(&str) -> io::Result<bool>>,
	) -> Result<Vec<PhaseCapabilities>, CapabilityError> {
		let phases = self
			.resolve()
			.map_err(|refusals| CapabilityError::Refused { refusals })?;
		if phases.is_empty() {
			return Ok(phases);
		}
		let text = self.text();
		self.keeps_grants(&text, &phases)?;
		if self.places.holds(&text, &phases)? {
			return Ok(phases);
		}
		let Some(ask) = ask else {
			return Err(refused(&text, &phases, "you have not granted it for this workflow text"));
		};
		if !ask(&self.question(&phases)).map_err(CapabilityError::Terminal)? {
			return Err(CapabilityError::Declined);
		}
		let path = grants_path(&self.places.data_dir);
		GrantsFile::persist_capabilities(&path, &text, phases.clone(), TrustChannel::Interactive)?;
		// The file, not the answer, is what every later check reads.
		self.keeps_grants(&text, &phases)?;
		if self.places.holds(&text, &phases)? {
			Ok(phases)
		} else {
			Err(CapabilityError::NotRecorded)
		}
	}

	/// Refuses all of `phases` when a grant would not be safe where it is kept.
	fn keeps_grants(
		&self,
		text: &WorkflowText,
		phases: &[PhaseCapabilities],
	) -> Result<(), CapabilityError> {
		self.places.check_store().map_err(|error| {
			// lintx-allow: error-format the refusal is shown as text
			let reason = sf!("omp cannot keep your grant safe where it stores them ({error})");
			refused(text, phases, &reason)
		})
	}

	/// Why `phase` may not start under `held`, what the run was granted.
	///
	/// # Errors
	///
	/// [`GrantsFileError`] when the grant file cannot be read.
	pub fn check(
		&self,
		phase: &Phase,
		held: &[PhaseCapabilities],
	) -> Result<Option<RefusedCommand>, GrantsFileError> {
		if self.definition.needs(&phase.name).is_empty() {
			return Ok(None);
		}
		let text = self.text();
		let asked = match self.resolve() {
			Ok(asked) => asked,
			Err(refusals) => return Ok(refusals.into_iter().next().map(|first| first.refused)),
		};
		let of_phase = asked
			.iter()
			.find(|capabilities| capabilities.phase.as_str() == phase.name.as_str());
		let Some(of_phase) = of_phase else {
			return Ok(None);
		};
		if asked != held {
			return Ok(Some(lacking(&text, of_phase, "this run was not granted it")));
		}
		self.places.admits(&text, held, of_phase)
	}

	/// What the user is asked, with every phase of the workflow.
	fn question(&self, granted: &[PhaseCapabilities]) -> String {
		let text = self.text();
		let mut question = format!(
			"Workflow `{}` in {} needs more than your sandbox settings allow.\n",
			shown(&text.workflow, usize::MAX),
			shown(&text.workspace.to_string_lossy(), usize::MAX),
		);
		for phase in self.definition.workflow().phases() {
			let _ = writeln!(
				question,
				"  phase `{}` ({}): {}",
				shown(phase.name.as_str(), usize::MAX),
				phase.kind,
				self.runs(phase)
			);
			let held = granted
				.iter()
				.find(|capabilities| capabilities.phase.as_str() == phase.name.as_str());
			match held {
				Some(held) => {
					for path in &held.write {
						let name = shown(&path.to_string_lossy(), usize::MAX);
						let _ = writeln!(question, "    may write in {name}");
						question.push_str(&nested_repositories(path));
					}
					for endpoint in &held.network {
						let _ = writeln!(question, "    may connect to {endpoint}");
					}
					for tool in &held.cache {
						let _ =
							writeln!(question, "    may keep a cache for {tool}, for this project alone");
					}
					if let Some(git) = &held.git {
						let _ = writeln!(
							question,
							"    may commit in {}: omp adds its new commits, branches and tags, and no \
							 hooks 							 or settings",
							shown(&git.to_string_lossy(), usize::MAX)
						);
					}
				},
				None => question.push_str("    needs nothing\n"),
			}
			let requires = requirement(phase.requires);
			if !requires.is_empty() {
				let _ = writeln!(question, "    requires {requires}");
			}
		}
		let _ = write!(
			question,
			"  text {}\nOne answer covers the whole workflow, this run and later ones, until its \
			 file changes. It says what a phase may reach, not what the phase does there: a script \
			 that a command calls is not part of the text and can change.\n",
			text.workflow_digest
		);
		question
	}

	/// What a phase runs, on one line.
	fn runs(&self, phase: &Phase) -> Str {
		match self.definition.spec(&phase.name) {
			Some(PhaseSpec::Command { binary, args, cwd }) => {
				let mut line = StrMut::new("");
				line.push_str(&crate::refusal::shell_word(&shown(binary, usize::MAX)));
				for arg in args {
					line.push_str(" ");
					line.push_str(&crate::refusal::shell_word(&shown(arg, usize::MAX)));
				}
				if let Some(cwd) = cwd {
					line.push_str(&sf!(" (in {})", shown(cwd, usize::MAX)));
				}
				line.freeze()
			},
			Some(PhaseSpec::Prompt { text, executor, .. }) => {
				let runner = executor.as_deref().map_or_else(
					|| Str::new_static("a model"),
					|id| sf!("the external agent {}", shown(id, usize::MAX)),
				);
				sf!("{runner} told \"{}\"", shown(text, SHOWN_PROMPT_CHARS))
			},
			Some(PhaseSpec::Verification(_)) => Str::new_static("omp's own checks"),
			None => Str::new_static("nothing"),
		}
	}
}

fn requirement(requires: Requirement) -> String {
	let write = requires.write.map(|scope| format!("write = {scope}"));
	let network = requires.network.map(|scope| format!("network = {scope}"));
	let approval = requires.approval.map(|scope| format!("approval = {scope}"));
	[write, network, approval]
		.into_iter()
		.flatten()
		.collect::<Vec<_>>()
		.join(", ")
}

fn refused(text: &WorkflowText, phases: &[PhaseCapabilities], reason: &str) -> CapabilityError {
	CapabilityError::Refused {
		refusals: phases
			.iter()
			.map(|held| PhaseRefusal {
				phase:   held.phase.clone(),
				refused: lacking(text, held, reason),
			})
			.collect(),
	}
}

/// The refusal of a phase that needs `asked` and does not have it.
fn lacking(text: &WorkflowText, asked: &PhaseCapabilities, reason: &str) -> RefusedCommand {
	let mut target = asked
		.write
		.iter()
		.map(|path| format!("write {}", shown(&path.to_string_lossy(), usize::MAX)))
		.chain(
			asked
				.network
				.iter()
				.map(|endpoint| format!("network {endpoint}")),
		)
		.chain(asked.cache.iter().map(|tool| format!("cache {tool}")))
		.chain(
			asked
				.git
				.iter()
				.map(|path| format!("git {}", shown(&path.to_string_lossy(), usize::MAX))),
		)
		.collect::<Vec<_>>()
		.join(", ");
	if target.is_empty() {
		target.push_str("nothing");
	}
	RefusedCommand {
		text:     sf!(
			"it needs {target}, but {reason}.\nTo be asked, start the workflow in a terminal: omp \
			 adw run {} --project {}",
			crate::refusal::shell_word(&text.workflow),
			crate::refusal::shell_word(&text.workspace.to_string_lossy()),
		),
		refusal:  CapabilityRefusal {
			capability:  Str::new_static("workflow-grant"),
			target:      Some(Str::from(target)),
			enforced_by: Str::new_static("host"),
			key:         None,
		},
		guidance: None,
	}
}

/// The granted `phases` as the start record of a run keeps them.
#[must_use]
pub fn recorded(phases: &[PhaseCapabilities]) -> Vec<GrantedPhase> {
	phases
		.iter()
		.map(|held| GrantedPhase {
			phase:   held.phase.clone(),
			write:   held
				.write
				.iter()
				.map(|path| Str::from(path.to_string_lossy()))
				.collect(),
			network: held.network.clone(),
			cache:   held.cache.clone(),
			git:     held
				.git
				.as_ref()
				.map(|path| Str::from(path.to_string_lossy())),
		})
		.collect()
}

/// The reverse of [`recorded`]. A record alone grants nothing: the grant file
/// must hold the same.
#[must_use]
pub fn from_record(phases: &[GrantedPhase]) -> Vec<PhaseCapabilities> {
	phases
		.iter()
		.map(|held| PhaseCapabilities {
			phase:   held.phase.clone(),
			write:   held
				.write
				.iter()
				.map(|path| PathBuf::from(path.as_str()))
				.collect(),
			network: held.network.clone(),
			git:     held.git.as_deref().map(PathBuf::from),
			cache:   held.cache.clone(),
		})
		.collect()
}

/// The directory in `caches` of each tool that `held` names.
#[must_use]
pub fn cache_directories(held: &PhaseCapabilities, caches: &Path) -> Vec<(ToolCache, PathBuf)> {
	held
		.cache
		.iter()
		.filter_map(|name| name.parse::<ToolCache>().ok())
		.map(|tool| (tool, caches.join(tool.to_string())))
		.collect()
}

/// The grant of one phase as its sandbox takes it.
///
/// `private` is the git directory of a phase that may commit. The project's own
/// stays closed. The tool caches of the project lie in `caches`, see
/// [`cache_directories`].
#[must_use]
pub fn sandbox_grant(
	held: &PhaseCapabilities,
	private: Option<&Path>,
	caches: &Path,
) -> SandboxGrant {
	let caches = cache_directories(held, caches);
	SandboxGrant {
		env:       caches
			.iter()
			.flat_map(|(tool, path)| {
				let path = Str::from(path.to_string_lossy());
				tool
					.variables()
					.iter()
					.map(move |name| (Str::new_static(name), path.clone()))
			})
			.chain(private.map(|path| (Str::new_static("GIT_DIR"), Str::from(path.to_string_lossy()))))
			.collect(),
		write:     held
			.write
			.iter()
			.cloned()
			.chain(caches.iter().map(|(_, path)| path.clone()))
			.chain(private.map(Path::to_path_buf))
			.collect(),
		read_deny: private
			.into_iter()
			.flat_map(|path| {
				let parent = path.parent().expect("private phase directory");
				[parent.join("left"), parent.join("checked")]
			})
			.collect(),
		network:   held
			.network
			.iter()
			.filter_map(|endpoint| endpoint.parse::<omp_adw::Endpoint>().ok())
			.map(|endpoint| (endpoint.host().clone(), endpoint.port()))
			.collect(),
	}
}

/// `text` from the project without line breaks, terminal controls and invisible
/// characters, and no longer than `limit` characters. The question must show
/// what will run, not what a file wants the user to see.
fn shown(text: &str, limit: usize) -> Str {
	let mut shown = String::new();
	for (count, char) in text.chars().enumerate() {
		if count == limit {
			shown.push('…');
			break;
		}
		match char {
			'\'' | '"' | '\\' => shown.push(char),
			_ => shown.extend(char.escape_debug()),
		}
	}
	Str::from(shown)
}

#[cfg(test)]
#[path = "capabilities_tests.rs"]
mod tests;
