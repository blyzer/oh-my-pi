//! A git directory of its own for a program that may commit and nothing more.
//!
//! `.git` holds the history, and also what makes git run programs. So a program
//! that omp does not trust never writes there. It gets a [`PrivateRepo`]: a
//! second git directory with its own `HEAD`, index, refs and new objects, which
//! reads the older objects from the real one. When the program is done,
//! [`PrivateRepo::import`] takes over what it committed.
//!
//! The program may still run at that time, and it can write anything into its
//! directory. Hence three steps, each in a place that it cannot write:
//!
//! 1. Copy the files that say what it committed.
//! 2. Write each new object again. That gives its true name, so an object
//!    cannot pretend to be another one.
//! 3. Judge the result against the real repository, and only then change that.
//!
//! A program that omp stops, or that outlives omp, leaves the real repository
//! as it was.

use std::{
	collections::{BTreeMap, BTreeSet, HashSet},
	fmt::Write as _,
	fs, io,
	panic::{self, AssertUnwindSafe},
	path::{Path, PathBuf},
};

use gix::{
	ObjectId,
	bstr::{BStr, BString, ByteSlice as _},
	index::entry::{Flags, Mode, Stage, Stat},
	objs::{Kind, Write as _},
	refs::{
		FullName, Target,
		transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
	},
};

use super::{
	GitRepo,
	mutate::{INDEX_WRITE, edit_references, load_index_or_empty},
};
use crate::error::Error;

/// What git leaves in a git directory while a command waits for the user.
const UNFINISHED: [&str; 7] = [
	"rebase-merge",
	"rebase-apply",
	"sequencer",
	"MERGE_HEAD",
	"CHERRY_PICK_HEAD",
	"REVERT_HEAD",
	"BISECT_LOG",
];

/// Directories below each other in one commit or in `refs`.
const DEPTH: usize = 256;

const LOG: &str = "omp: commits of a workflow phase";

/// Why a program gets no repository of its own, or why omp does not take over
/// what it committed.
#[derive(Debug, thiserror::Error)]
pub enum PrivateError {
	/// A git command is not finished.
	#[error("git has not finished `{step}`; finish or abort that first")]
	Unfinished {
		/// The file or directory that says so.
		step: &'static str,
	},
	/// Something that has no safe or no simple import.
	#[error("{what}, and omp does not import that")]
	Unsupported {
		/// What it is.
		what: &'static str,
	},
	/// A change of a ref that is more than a commit.
	#[error("`{}` {problem}", name.escape_debug())]
	Ref {
		/// The ref.
		name:    String,
		/// What is wrong with it.
		problem: &'static str,
	},
	/// A repository inside the repository. `git status` goes into it and runs
	/// what its settings name.
	#[error("`{}` is a new submodule, and git runs what the settings of a submodule name", path.escape_debug())]
	Submodule {
		/// Its path in the project.
		path: String,
	},
	/// A file name that git does not accept, such as `.git`.
	#[error("`{}` is no file name that git accepts", path.escape_debug())]
	Name {
		/// The path in the project.
		path: String,
	},
	/// An object that is not there or is not what its name says.
	#[error("the object {id} is missing or damaged")]
	Object {
		/// Its name.
		id: ObjectId,
	},
	/// The files are no repository.
	#[error("what the phase left is no repository that omp can read")]
	Unreadable,
	/// The user worked in the repository at the same time.
	#[error("{what} of the repository changed in the meantime")]
	Changed {
		/// What changed.
		what: &'static str,
	},
	/// The file system refused.
	#[error("{} cannot be used ({source})", path.display())]
	Io {
		/// The path concerned.
		path:   PathBuf,
		/// The refusal.
		#[source]
		source: io::Error,
	},
	/// The real repository refused.
	#[error("the repository cannot be read or changed ({source})")]
	Repository {
		/// The failure.
		#[from]
		source: Error,
	},
}

type Result<T, E = PrivateError> = std::result::Result<T, E>;

fn at(path: &Path) -> impl FnOnce(io::Error) -> PrivateError + '_ {
	move |source| PrivateError::Io { path: path.to_path_buf(), source }
}

fn backend(error: impl std::error::Error) -> PrivateError {
	PrivateError::Repository { source: Error::backend("git import", error) }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Head {
	Branch(String),
	Detached(ObjectId),
}

/// The files of an index, without what git only remembers about them.
type Entries = BTreeMap<BString, (ObjectId, Mode)>;

/// What an import does to the real repository, all of it checked.
struct Plan {
	/// New objects. Each comes after those that it names.
	objects: Vec<ObjectId>,
	index:   Option<gix::index::File>,
	edits:   Vec<RefEdit>,
}

/// A git directory for one program, and what the real one was before.
#[derive(Debug)]
pub struct PrivateRepo {
	repo:          GitRepo,
	top:           PathBuf,
	head:          Head,
	refs:          BTreeMap<String, ObjectId>,
	symbolic_refs: Vec<String>,
	index:         Entries,
	/// The submodules of the index and of `HEAD`.
	links:         BTreeSet<BString>,
}

impl PrivateRepo {
	/// Prepares a git directory for the checkout of `repo`, below the existing
	/// empty directory `top`. The program must be able to write in
	/// [`Self::directory`] and nowhere else below `top`.
	///
	/// # Errors
	///
	/// [`PrivateError`] when what the program would commit could not be told
	/// from what is there already.
	pub fn create(repo: GitRepo, top: PathBuf) -> Result<Self> {
		if repo.info().is_reftable {
			return Err(PrivateError::Unsupported {
				what: "the repository keeps its refs in a reftable",
			});
		}
		refuse_unfinished(&repo.info().git_dir)?;
		let real = repo.gix_fresh()?;
		let head = read_head(&repo.info().git_dir)?;
		let (refs, symbolic_refs) = direct_refs(&real)?;
		check_ref_names(refs.keys().chain(symbolic_refs.iter()).map(String::as_str))?;
		let mut private = Self {
			repo,
			top,
			head,
			refs,
			symbolic_refs,
			index: Entries::new(),
			links: BTreeSet::new(),
		};
		private.fill(&real)?;
		let opened = open(&private.directory())?;
		let index = opened
			.index_or_empty()
			.map_err(|_| PrivateError::Unreadable)?;
		private.index = entries(&index)?;
		private.links = private
			.index
			.iter()
			.filter(|(_, (_, mode))| *mode == Mode::COMMIT)
			.map(|(path, _)| path.clone())
			.collect();
		if let Some(tree) = private.head_tree(&real)? {
			collect_links(&real, tree, &BString::default(), 0, &mut private.links)?;
		}
		Ok(private)
	}

	/// The git directory for the program, its `GIT_DIR`.
	#[must_use]
	pub fn directory(&self) -> PathBuf {
		self.top.join("phase")
	}

	fn fill(&self, real: &gix::Repository) -> Result<()> {
		let info = self.repo.info();
		let directory = self.directory();
		skeleton(&directory, &info.common_dir)?;
		let write = |name: &str, text: &[u8]| {
			let path = directory.join(name);
			fs::write(&path, text).map_err(at(&path))
		};
		write("HEAD", head_text(&self.head).as_bytes())?;
		let mut refs = String::new();
		for (name, id) in &self.refs {
			let _ = writeln!(refs, "{id} {name}");
		}
		write("packed-refs", refs.as_bytes())?;
		write("config", self.settings(real).as_bytes())?;
		for (from, names) in [
			(&info.common_dir, ["info/exclude", "info/attributes", "info/grafts"]),
			(&info.git_dir, ["info/sparse-checkout", "index", "description"]),
		] {
			for name in names {
				copy(&from.join(name), &directory.join(name))?;
			}
		}
		copy_shared_index(&info.git_dir, &directory)
	}

	/// The settings of the real repository by reference, and over them what is
	/// different here.
	fn settings(&self, real: &gix::Repository) -> String {
		let info = self.repo.info();
		let settings = real.config_snapshot();
		let text = |key: &str| {
			settings
				.string(key)
				.map(|value| value.to_str_lossy().into_owned())
		};
		let mut included = vec![info.common_dir.join("config")];
		if settings
			.boolean("extensions.worktreeConfig")
			.unwrap_or(false)
		{
			included.push(info.git_dir.join("config.worktree"));
		}
		let mut config = String::from("[include]\n");
		for path in included {
			config.push_str(&setting("path", &path.to_string_lossy()));
		}
		let partial = text("extensions.partialClone");
		config.push_str(&format_settings(real, partial.as_deref()));
		// A daemon would watch this directory after it is gone.
		config.push_str("[core]\n\tbare = false\n\tfsmonitor = false\n");
		config.push_str(&setting("worktree", &self.repo.root().to_string_lossy()));
		if text("core.hooksPath").is_none() {
			let hooks = info.common_dir.join("hooks");
			config.push_str(&setting("hooksPath", &hooks.to_string_lossy()));
		}
		// `includeIf "gitdir:"` does not match here, and often says who commits.
		config.push_str("[user]\n");
		for (name, key) in [("name", "user.name"), ("email", "user.email")] {
			if let Some(value) = text(key) {
				config.push_str(&setting(name, &value));
			}
		}
		config
	}

	/// Takes over the commits, branches, new tags and staged files of the
	/// program.
	///
	/// # Errors
	///
	/// [`PrivateError`] when it left anything else, or when the user changed the
	/// same things meanwhile. The branches are then as they were.
	pub fn import(&self) -> Result<()> {
		// The library can panic on damaged files.
		let plan = panic::catch_unwind(AssertUnwindSafe(|| self.check()))
			.map_err(|_| PrivateError::Unreadable)??;
		let real = self.repo.gix_fresh()?;
		let checked = open(&self.top.join("checked"))?;
		for id in &plan.objects {
			let id = *id;
			let object = checked
				.find_object(id)
				.map_err(|_| PrivateError::Object { id })?;
			real
				.objects
				.write_buf(object.kind, &object.data)
				.map_err(|source| PrivateError::Repository {
					source: Error::backend("git import", source),
				})?;
		}
		self.publish(&real, plan)
	}

	/// Publish only while Git's index lock excludes staging, commit and
	/// checkout. Re-read everything after copying objects, not before a
	/// potentially long copy.
	fn publish(&self, real: &gix::Repository, plan: Plan) -> Result<()> {
		let mut lock = gix::lock::File::acquire_to_update_resource(
			real.index_path(),
			gix::lock::acquire::Fail::Immediately,
			None,
		)
		.map_err(backend)?;
		if read_head(&self.repo.info().git_dir)? != self.head {
			return Err(PrivateError::Changed { what: "HEAD" });
		}
		let current_index = load_index_or_empty(real)?;
		if entries(&current_index)? != self.index {
			return Err(PrivateError::Changed { what: "the index" });
		}
		let (now, symbolic) = direct_refs(real)?;
		if now != self.refs || symbolic != self.symbolic_refs {
			return Err(PrivateError::Changed { what: "a branch or tag" });
		}
		if let Some(index) = &plan.index {
			index.write_to(&mut lock, INDEX_WRITE).map_err(backend)?;
		}
		if !plan.edits.is_empty() {
			edit_references(real, "git import", plan.edits)?;
		}
		if plan.index.is_some() {
			lock.commit().map_err(backend)?;
		}
		Ok(())
	}

	fn check(&self) -> Result<Plan> {
		let common = &self.repo.info().common_dir;
		let (left, checked) = (self.top.join("left"), self.top.join("checked"));
		let real = self.repo.gix_fresh()?;
		for directory in [&left, &checked] {
			skeleton(directory, common)?;
			let path = directory.join("config");
			let text = format!("{}[core]\n\tbare = true\n", format_settings(&real, None));
			fs::write(&path, text).map_err(at(&path))?;
		}
		let path = checked.join("HEAD");
		fs::write(&path, head_text(&self.head)).map_err(at(&path))?;
		copy_snapshot::snapshot(&self.directory(), &left)?;

		let head = read_head(&left)?;
		let left = open(&left)?;
		let checked = open(&checked)?;
		let (refs, symbolic) = direct_refs(&left)?;
		check_ref_names(
			self
				.refs
				.keys()
				.chain(self.symbolic_refs.iter())
				.chain(refs.keys())
				.chain(symbolic.iter())
				.map(String::as_str),
		)?;
		if let Some(name) = symbolic
			.into_iter()
			.find(|name| !name.starts_with("refs/remotes/"))
		{
			return Err(PrivateError::Ref { name, problem: "names another ref" });
		}
		let mut store =
			Store { real: &real, left: &left, checked: &checked, objects: Vec::new() };
		let changed = self.changed_refs(&refs)?;
		for (name, id) in &changed {
			store.take_tip(name, *id)?;
		}
		if let Head::Detached(id) = head {
			store.take_tip("HEAD", id)?;
		}
		let wanted = left
			.index_or_empty()
			.map_err(|_| PrivateError::Unreadable)?;
		let wanted_entries = entries(&wanted)?;
		for (path, entry) in &wanted_entries {
			if self.index.get(path) == Some(entry) {
				continue;
			}
			check_path(path, entry.1 == Mode::SYMLINK)?;
			if entry.1 == Mode::COMMIT {
				self.check_link(path)?;
			} else if entry.1 == Mode::DIR {
				return Err(PrivateError::Unsupported { what: "the index has a new sparse directory" });
			} else {
				store.take(entry.0, Kind::Blob, 0)?;
			}
		}
		let objects = store.objects;

		// From here on only `checked` and the real repository are read.
		self.check_commits(&checked, &changed, &refs, &head)?;
		let edits = self.ref_edits(&checked, &changed, &refs, &head)?;
		if read_head(&self.repo.info().git_dir)? != self.head {
			return Err(PrivateError::Changed { what: "HEAD" });
		}
		// The transaction checks this again, but after the index is written.
		let (now, _) = direct_refs(&real)?;
		if changed
			.keys()
			.any(|name| now.get(name) != self.refs.get(name))
		{
			return Err(PrivateError::Changed { what: "a branch or tag" });
		}
		let index = if wanted_entries == self.index {
			None
		} else {
			Some(self.next_index(&real, &wanted)?)
		};
		Ok(Plan { objects, index, edits })
	}

	/// The refs with another value than before, all of a kind that omp imports.
	fn changed_refs(&self, now: &BTreeMap<String, ObjectId>) -> Result<BTreeMap<String, ObjectId>> {
		let imported = |name: &str| !name.starts_with("refs/remotes/");
		if let Some(name) = self
			.refs
			.keys()
			.find(|name| imported(name) && !now.contains_key(*name))
		{
			return Err(PrivateError::Ref { name: name.clone(), problem: "was deleted" });
		}
		let mut changed = BTreeMap::new();
		for (name, id) in now {
			if !imported(name) || self.refs.get(name) == Some(id) {
				continue;
			}
			let refuse = |problem| Err(PrivateError::Ref { name: name.clone(), problem });
			if name.starts_with("refs/tags/") {
				if self.refs.contains_key(name) {
					return refuse("is a tag that exists already");
				}
			} else if !name.starts_with("refs/heads/") {
				return refuse("is neither a branch nor a tag");
			}
			if name.split('/').any(|part| part.starts_with('-')) {
				return refuse("looks like an option to git");
			}
			changed.insert(name.clone(), *id);
		}
		Ok(changed)
	}

	/// Looks for submodules in every commit that the repository did not have,
	/// and in each that a ref or `HEAD` now names.
	fn check_commits(
		&self,
		checked: &gix::Repository,
		changed: &BTreeMap<String, ObjectId>,
		refs: &BTreeMap<String, ObjectId>,
		head: &Head,
	) -> Result<()> {
		let mut tips = BTreeSet::new();
		let at_head = match head {
			Head::Branch(name) => refs.get(name),
			Head::Detached(id) => Some(id),
		};
		for id in changed.values().chain(at_head) {
			tips.extend(commit_of(checked, *id));
		}
		let mut known = self
			.refs
			.values()
			.filter_map(|id| commit_of(checked, *id))
			.collect::<BTreeSet<_>>();
		if let Head::Detached(id) = self.head {
			known.insert(id);
		}
		let base = self.head_tree(checked)?;
		let mut seen = HashSet::new();
		let walk = checked
			.rev_walk(tips.iter().copied())
			.with_hidden(known)
			.all()
			.map_err(backend)?;
		let new = walk.map(|commit| commit.map(|commit| commit.id).map_err(backend));
		for id in tips.iter().copied().map(Ok).chain(new) {
			let id = id?;
			let tree = tree_of(checked, id)?;
			self.check_tree(checked, tree, base, &BString::default(), 0, &mut seen)?;
		}
		Ok(())
	}

	/// Checks what `tree` at `path` has and `base` has not.
	fn check_tree(
		&self,
		repo: &gix::Repository,
		tree: ObjectId,
		base: Option<ObjectId>,
		path: &BString,
		depth: usize,
		seen: &mut HashSet<(BString, ObjectId)>,
	) -> Result<()> {
		if base == Some(tree) || !seen.insert((path.clone(), tree)) {
			return Ok(());
		}
		if depth > DEPTH {
			return Err(PrivateError::Unsupported { what: "a commit nests its directories too deep" });
		}
		let before = match base {
			Some(base) => children(repo, base)?,
			None => Vec::new(),
		};
		for child in children(repo, tree)? {
			if before.contains(&child) {
				continue;
			}
			let full = below(path, child.name.as_bstr());
			check_component(child.name.as_bstr(), &full, child.mode.is_link())?;
			if child.mode.is_commit() {
				self.check_link(&full)?;
			} else if child.mode.is_tree() {
				let base = before
					.iter()
					.find(|old| old.name == child.name && old.mode.is_tree())
					.map(|old| old.id);
				self.check_tree(repo, child.id, base, &full, depth + 1, seen)?;
			}
		}
		Ok(())
	}

	fn check_link(&self, path: &BString) -> Result<()> {
		if self.links.contains(path) {
			Ok(())
		} else {
			Err(PrivateError::Submodule { path: path.to_str_lossy().into_owned() })
		}
	}

	/// The changes of refs and of `HEAD`. A branch only moves forward.
	fn ref_edits(
		&self,
		checked: &gix::Repository,
		changed: &BTreeMap<String, ObjectId>,
		refs: &BTreeMap<String, ObjectId>,
		head: &Head,
	) -> Result<Vec<RefEdit>> {
		let elsewhere = self.checked_out_elsewhere()?;
		let mut edits = Vec::new();
		for (name, id) in changed {
			if elsewhere.contains(name) {
				return Err(PrivateError::Ref {
					name:    name.clone(),
					problem: "is checked out in another worktree",
				});
			}
			let before = self.refs.get(name);
			if let Some(before) = before
				&& !leads_to(checked, *id, *before)?
			{
				return Err(PrivateError::Ref {
					name:    name.clone(),
					problem: "no longer has the commits that it had",
				});
			}
			edits.push(edit(name, before.map(|id| Target::Object(*id)), Target::Object(*id))?);
		}
		if *head == self.head {
			return Ok(edits);
		}
		let problem = match (&self.head, head) {
			(_, Head::Branch(name)) if !name.starts_with("refs/heads/") => "names no branch",
			(_, Head::Branch(name)) if !refs.contains_key(name) => "names a branch without a commit",
			(_, Head::Branch(name)) if elsewhere.contains(name) => {
				"names a branch that is checked out in another worktree"
			},
			(_, Head::Branch(_)) => "",
			(Head::Branch(_), Head::Detached(_)) => "has left its branch",
			(Head::Detached(before), Head::Detached(now)) if leads_to(checked, *now, *before)? => "",
			(Head::Detached(_), Head::Detached(_)) => "no longer has the commits that it had",
		};
		if !problem.is_empty() {
			return Err(PrivateError::Ref { name: "HEAD".to_owned(), problem });
		}
		edits.push(edit("HEAD", Some(target(&self.head)?), target(head)?)?);
		Ok(edits)
	}

	/// The branches of other checkouts. A new commit there would make their
	/// files look changed.
	fn checked_out_elsewhere(&self) -> Result<BTreeSet<String>> {
		let own = fs::canonicalize(self.repo.root()).map_err(at(self.repo.root()))?;
		Ok(self
			.repo
			.worktrees()?
			.into_iter()
			.filter(|worktree| fs::canonicalize(&worktree.path).ok().as_ref() != Some(&own))
			.filter_map(|worktree| worktree.branch)
			.map(|name| {
				if name.starts_with("refs/") {
					name
				} else {
					format!("refs/heads/{name}")
				}
			})
			.collect())
	}

	/// The index that the user gets. For a file that is as before it keeps what
	/// git remembered. For any other the program says only the content, so that
	/// it cannot make git overlook a change.
	fn next_index(
		&self,
		real: &gix::Repository,
		wanted: &gix::index::State,
	) -> Result<gix::index::File> {
		let now = load_index_or_empty(real)?;
		if entries(&now)? != self.index {
			return Err(PrivateError::Changed { what: "the index" });
		}
		let mut next = gix::index::State::new(real.object_hash());
		for entry in wanted.entries() {
			let path = entry.path(wanted);
			let before = now
				.entry_by_path(path)
				.filter(|before| (before.id, before.mode) == (entry.id, entry.mode));
			if let Some(before) = before {
				next.dangerously_push_entry(before.stat, before.id, before.flags, before.mode, path);
			} else if !entry.flags.contains(Flags::INTENT_TO_ADD) {
				next.dangerously_push_entry(
					Stat::default(),
					entry.id,
					Flags::empty(),
					entry.mode,
					path,
				);
			}
		}
		next.sort_entries();
		Ok(gix::index::File::from_state(next, real.index_path()))
	}

	/// The tree of the commit that `HEAD` had before.
	fn head_tree(&self, repo: &gix::Repository) -> Result<Option<ObjectId>> {
		let id = match &self.head {
			Head::Branch(name) => self.refs.get(name),
			Head::Detached(id) => Some(id),
		};
		id.map(|id| tree_of(repo, *id)).transpose()
	}
}

/// The objects of the program on their way into a store that it cannot write.
struct Store<'a> {
	real:    &'a gix::Repository,
	left:    &'a gix::Repository,
	checked: &'a gix::Repository,
	/// What was written to `checked`, in that order.
	objects: Vec<ObjectId>,
}

impl<'a> Store<'a> {
	fn has(&self, id: ObjectId) -> bool {
		self.real.has_object(id) || self.checked.has_object(id)
	}

	fn read(&self, id: ObjectId, kind: Kind) -> Result<gix::Object<'a>> {
		self
			.left
			.find_object(id)
			.ok()
			.filter(|object| object.kind == kind)
			.ok_or(PrivateError::Object { id })
	}

	/// Writes an object after all that it names. Its name follows from its
	/// content, so this is also the check of the content.
	fn write(&mut self, id: ObjectId, kind: Kind, data: &[u8]) -> Result<()> {
		let written = self.checked.objects.write_buf(kind, data);
		if !written.is_ok_and(|written| written == id) {
			return Err(PrivateError::Object { id });
		}
		self.objects.push(id);
		Ok(())
	}

	/// Takes what a ref names: a commit, or a tag of one.
	fn take_tip(&mut self, name: &str, id: ObjectId) -> Result<()> {
		let mut tags = Vec::new();
		let mut next = id;
		let commit = loop {
			let source = if self.has(next) {
				self.checked
			} else {
				self.left
			};
			let object = source
				.find_object(next)
				.map_err(|_| PrivateError::Object { id: next })?;
			match object.kind {
				Kind::Commit => break next,
				Kind::Tag if name.starts_with("refs/tags/") && tags.len() < DEPTH => {
					tags.push((next, object.data.clone()));
					next = object
						.into_tag()
						.target_id()
						.map_err(|_| PrivateError::Unreadable)?
						.detach();
				},
				_ => {
					return Err(PrivateError::Ref {
						name:    name.to_owned(),
						problem: "names no commit",
					});
				},
			}
		};
		self.take_commits(commit)?;
		for (id, data) in tags.into_iter().rev() {
			if !self.has(id) {
				self.write(id, Kind::Tag, &data)?;
			}
		}
		Ok(())
	}

	/// Takes a commit and all before it that the repository does not have.
	fn take_commits(&mut self, tip: ObjectId) -> Result<()> {
		let mut open = vec![(tip, false)];
		while let Some((id, parents_done)) = open.pop() {
			if self.has(id) {
				continue;
			}
			let object = self.read(id, Kind::Commit)?;
			if parents_done {
				let data = object.data.clone();
				self.write(id, Kind::Commit, &data)?;
				continue;
			}
			let commit = object.into_commit();
			let tree = commit
				.tree_id()
				.map_err(|_| PrivateError::Object { id })?
				.detach();
			open.push((id, true));
			open.extend(commit.parent_ids().map(|parent| (parent.detach(), false)));
			self.take(tree, Kind::Tree, 0)?;
		}
		Ok(())
	}

	/// Takes a file, or a directory with all in it.
	fn take(&mut self, id: ObjectId, kind: Kind, depth: usize) -> Result<()> {
		if self.has(id) {
			return Ok(());
		}
		if depth > DEPTH {
			return Err(PrivateError::Unsupported { what: "a commit nests its directories too deep" });
		}
		let data = self.read(id, kind)?.data.clone();
		if kind == Kind::Tree {
			for child in children(self.left, id)? {
				if child.mode.is_tree() {
					self.take(child.id, Kind::Tree, depth + 1)?;
				} else if !child.mode.is_commit() {
					self.take(child.id, Kind::Blob, depth + 1)?;
				}
			}
		}
		self.write(id, kind, &data)
	}
}

#[derive(Eq, PartialEq)]
struct Child {
	name: BString,
	mode: gix::objs::tree::EntryMode,
	id:   ObjectId,
}

fn children(repo: &gix::Repository, id: ObjectId) -> Result<Vec<Child>> {
	let damaged = || PrivateError::Object { id };
	let tree = repo
		.find_object(id)
		.map_err(|_| damaged())?
		.try_into_tree()
		.map_err(|_| damaged())?;
	tree
		.iter()
		.map(|entry| {
			let entry = entry.map_err(|_| damaged())?;
			Ok(Child {
				name: entry.filename().to_owned(),
				mode: entry.mode(),
				id:   entry.object_id(),
			})
		})
		.collect()
}

fn collect_links(
	repo: &gix::Repository,
	tree: ObjectId,
	path: &BString,
	depth: usize,
	links: &mut BTreeSet<BString>,
) -> Result<()> {
	if depth > DEPTH {
		return Ok(());
	}
	for child in children(repo, tree)? {
		let full = below(path, child.name.as_bstr());
		if child.mode.is_commit() {
			links.insert(full);
		} else if child.mode.is_tree() {
			collect_links(repo, child.id, &full, depth + 1, links)?;
		}
	}
	Ok(())
}

fn below(path: &BString, name: &BStr) -> BString {
	let mut full = path.clone();
	if !full.is_empty() {
		full.push(b'/');
	}
	full.extend_from_slice(name);
	full
}

fn check_path(path: &BString, link: bool) -> Result<()> {
	let mut names = path.split(|byte| *byte == b'/').peekable();
	while let Some(name) = names.next() {
		check_component(name.as_bstr(), path, link && names.peek().is_none())?;
	}
	Ok(())
}

fn check_component(name: &BStr, path: &BString, link: bool) -> Result<()> {
	use gix::validate::path::component::{Mode, Options};

	let options =
		Options { protect_windows: cfg!(windows), protect_hfs: true, protect_ntfs: true };
	gix::validate::path::component(name, link.then_some(Mode::Symlink), options)
		.map(drop)
		.map_err(|_| PrivateError::Name { path: path.to_str_lossy().into_owned() })
}

/// The commit that a ref names, directly or through tags.
fn commit_of(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
	let object = repo.find_object(id).ok()?.peel_tags_to_end().ok()?;
	(object.kind == Kind::Commit).then_some(object.id)
}

fn tree_of(repo: &gix::Repository, commit: ObjectId) -> Result<ObjectId> {
	let damaged = || PrivateError::Object { id: commit };
	let commit = repo
		.find_object(commit)
		.map_err(|_| damaged())?
		.try_into_commit()
		.map_err(|_| damaged())?;
	let tree = commit.tree_id().map_err(|_| damaged())?;
	Ok(tree.detach())
}

/// Whether `now` has `before` in its history.
fn leads_to(repo: &gix::Repository, now: ObjectId, before: ObjectId) -> Result<bool> {
	if now == before {
		return Ok(true);
	}
	match repo.merge_base(now, before) {
		Ok(base) => Ok(base.detach() == before),
		Err(gix::repository::merge_base::Error::NotFound { .. }) => Ok(false),
		Err(error) => Err(backend(error)),
	}
}

fn target(head: &Head) -> Result<Target> {
	Ok(match head {
		Head::Branch(name) => Target::Symbolic(full_name(name)?),
		Head::Detached(id) => Target::Object(*id),
	})
}

fn full_name(name: &str) -> Result<FullName> {
	FullName::try_from(name)
		.map_err(|_| PrivateError::Ref { name: name.to_owned(), problem: "is no name for a ref" })
}

fn edit(name: &str, before: Option<Target>, new: Target) -> Result<RefEdit> {
	Ok(RefEdit {
		change: Change::Update {
			log: LogChange {
				mode:                RefLog::AndReference,
				force_create_reflog: false,
				message:             LOG.into(),
			},
			expected: before.map_or(PreviousValue::MustNotExist, PreviousValue::MustExistAndMatch),
			new,
		},
		name:   full_name(name)?,
		deref:  false,
	})
}

/// The files of an index without conflicts.
fn entries(index: &gix::index::State) -> Result<Entries> {
	let mut entries = Entries::new();
	for entry in index.entries() {
		if entry.stage() != Stage::Unconflicted {
			return Err(PrivateError::Unsupported { what: "the index has conflicts" });
		}
		entries.insert(entry.path(index).to_owned(), (entry.id, entry.mode));
	}
	Ok(entries)
}

// Packed, loose and symbolic names share one filesystem namespace.
fn check_ref_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<()> {
	let mut prefixes: BTreeMap<String, (&str, bool)> = BTreeMap::new();
	for name in names {
		let mut prefix = name;
		loop {
			let is_ref = prefix == name;
			let key = super::patch::normalize_repo_path(prefix);
			if let Some(&(previous, was_ref)) = prefixes.get(&key) {
				if previous != prefix || was_ref != is_ref {
					return Err(PrivateError::Ref {
						name:    name.to_owned(),
						problem: "collides with another ref or directory after case folding or Unicode \
						          normalization",
					});
				}
			} else {
				prefixes.insert(key, (prefix, is_ref));
			}
			let Some((parent, _)) = prefix.rsplit_once('/') else {
				break;
			};
			prefix = parent;
		}
	}
	Ok(())
}

/// The refs that name an object, and the names of those that name a ref.
fn direct_refs(repo: &gix::Repository) -> Result<(BTreeMap<String, ObjectId>, Vec<String>)> {
	let (mut direct, mut symbolic) = (BTreeMap::new(), Vec::new());
	let platform = repo.references().map_err(backend)?;
	for reference in platform.all().map_err(backend)? {
		let reference = reference.map_err(|_| PrivateError::Unreadable)?;
		let Ok(name) = reference.name().as_bstr().to_str() else {
			return Err(PrivateError::Unsupported { what: "a ref has a name that is not UTF-8" });
		};
		if !name.starts_with("refs/") {
			continue;
		}
		match reference.try_id() {
			Some(id) => {
				direct.insert(name.to_owned(), id.detach());
			},
			None => symbolic.push(name.to_owned()),
		}
	}
	symbolic.sort_unstable();
	Ok((direct, symbolic))
}

/// Opens a git directory that omp wrote, with nothing from outside of it.
fn open(directory: &Path) -> Result<gix::Repository> {
	gix::open::Options::isolated()
		.open_path_as_is(true)
		.open(directory)
		.map(|repo| repo.to_thread_local())
		.map_err(|_| PrivateError::Unreadable)
}

fn read_head(directory: &Path) -> Result<Head> {
	let path = directory.join("HEAD");
	let text = fs::read_to_string(&path).map_err(at(&path))?;
	let text = text.trim_end();
	if let Some(name) = text.strip_prefix("ref:") {
		return Ok(Head::Branch(name.trim_start().to_owned()));
	}
	ObjectId::from_hex(text.as_bytes())
		.map(Head::Detached)
		.map_err(|_| PrivateError::Unreadable)
}

fn head_text(head: &Head) -> String {
	match head {
		Head::Branch(name) => format!("ref: {name}\n"),
		Head::Detached(id) => format!("{id}\n"),
	}
}

/// The settings that say how a git directory is built. Git reads them only from
/// the directory's own file.
fn format_settings(real: &gix::Repository, partial_clone: Option<&str>) -> String {
	let sha1 = real.object_hash() == gix::hash::Kind::Sha1;
	let version = u8::from(!sha1 || partial_clone.is_some());
	let mut text = format!(
		"[core]\n\trepositoryformatversion = {version}\n\tuseReplaceRefs = false\n[extensions]\n"
	);
	if !sha1 {
		text.push_str("\tobjectFormat = sha256\n");
	}
	if let Some(remote) = partial_clone {
		text.push_str(&setting("partialClone", remote));
	}
	text
}

fn setting(name: &str, value: &str) -> String {
	let value = value
		.replace('\\', "\\\\")
		.replace('"', "\\\"")
		.replace('\n', "\\n");
	format!("\t{name} = \"{value}\"\n")
}

/// The directories of a git directory that reads its older objects from
/// `common`.
fn skeleton(directory: &Path, common: &Path) -> Result<()> {
	for name in ["objects/info", "objects/pack", "refs/heads", "refs/tags", "info"] {
		let path = directory.join(name);
		fs::create_dir_all(&path).map_err(at(&path))?;
	}
	let path = directory.join("objects/info/alternates");
	let text = format!("{}\n", common.join("objects").display());
	fs::write(&path, text).map_err(at(&path))?;
	copy(&common.join("shallow"), &directory.join("shallow")).map(drop)
}

fn refuse_unfinished(directory: &Path) -> Result<()> {
	let exists = |step: &&&str| fs::symlink_metadata(directory.join(step)).is_ok();
	match UNFINISHED.iter().find(exists) {
		Some(step) => Err(PrivateError::Unfinished { step }),
		None => Ok(()),
	}
}

/// Copies from the directory of the program what says what it committed. The
/// order is that in which git reads, so that a git command that still runs
/// gives an older state and no mixture.
fn copy_left(from: &Path, to: &Path) -> Result<()> {
	refuse_unfinished(from)?;
	if list(&from.join("lfs/objects"))?.next().is_some() {
		return Err(PrivateError::Unsupported { what: "the phase stored files for Git LFS" });
	}
	if !copy(&from.join("HEAD"), &to.join("HEAD"))? {
		return Err(PrivateError::Unreadable);
	}
	copy_refs(&from.join("refs"), &to.join("refs"), 0)?;
	copy(&from.join("packed-refs"), &to.join("packed-refs"))?;
	copy(&from.join("index"), &to.join("index"))?;
	copy_shared_index(from, to)?;
	let hex = |name: &str| name.bytes().all(|byte| byte.is_ascii_hexdigit());
	for (name, path) in list(&from.join("objects"))? {
		let into = to.join("objects").join(&name);
		let pack = name == "pack";
		if !pack && (name.len() != 2 || !hex(&name)) {
			continue;
		}
		fs::create_dir_all(&into).map_err(at(&into))?;
		for (name, path) in list(&path)? {
			let wanted = if pack {
				name.starts_with("pack-") && (name.ends_with(".pack") || name.ends_with(".idx"))
			} else {
				hex(&name)
			};
			if wanted {
				copy(&path, &into.join(name))?;
			}
		}
	}
	Ok(())
}

fn copy_refs(from: &Path, to: &Path, depth: usize) -> Result<()> {
	if depth > DEPTH {
		return Err(PrivateError::Unreadable);
	}
	for (name, path) in list(from)? {
		let into = to.join(&name);
		if fs::symlink_metadata(&path).is_ok_and(|entry| entry.is_dir()) {
			fs::create_dir_all(&into).map_err(at(&into))?;
			copy_refs(&path, &into, depth + 1)?;
		} else if !name.ends_with(".lock") {
			copy(&path, &into)?;
		}
	}
	Ok(())
}

fn copy_shared_index(from: &Path, to: &Path) -> Result<()> {
	for (name, path) in list(from)? {
		if name.starts_with("sharedindex.") {
			copy(&path, &to.join(name))?;
		}
	}
	Ok(())
}

/// The entries of a real directory with a UTF-8 name. None where there is no
/// directory.
fn list(directory: &Path) -> Result<impl Iterator<Item = (String, PathBuf)> + use<>> {
	let entries = match fs::symlink_metadata(directory) {
		Ok(entry) if entry.is_dir() => Some(fs::read_dir(directory).map_err(at(directory))?),
		_ => None,
	};
	Ok(entries
		.into_iter()
		.flatten()
		.flatten()
		.filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path()))))
}

/// Copies a regular file, as long as it is now. Follows no link and waits for
/// nobody. `false` when there is no such file.
fn copy(from: &Path, to: &Path) -> Result<bool> {
	use io::Read as _;

	let mut options = fs::File::options();
	options.read(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt as _;

		options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
	}
	let file = match options.open(from) {
		Ok(file) => file,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
		Err(error) => return Err(at(from)(error)),
	};
	let entry = file.metadata().map_err(at(from))?;
	if !entry.is_file() {
		return Err(at(from)(io::Error::other("it is not a regular file")));
	}
	let mut target = fs::File::create(to).map_err(at(to))?;
	io::copy(&mut file.take(entry.len()), &mut target).map_err(at(to))?;
	Ok(true)
}

#[path = "private_copy.rs"]
mod copy_snapshot;

#[cfg(all(test, unix))]
#[path = "private_tests.rs"]
mod tests;
