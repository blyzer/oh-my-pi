//! Symlinks and leaf directories in the isolated view (ADR 0073 D3 to D5, S2).
//!
//! The snapshot walk feeds a [ViewCollector]. It reads each link's target once,
//! when the walk visits the link, and replay uses that target and nothing else:
//! a link re-pointed after the walk keeps its walked target.
//! [ViewCollector::finish] classifies the links lexically, without touching the
//! file system, so a dangling link classifies like any other, and yields a
//! [ViewPlan].
//!
//! Nothing here follows a link. A link is never canonicalized, cloned, hashed
//! or given a mode, and no directory mode is stored or applied (D5). Windows
//! keeps today's view (D9): the collector records nothing there.

use std::{
	collections::{BTreeSet, HashMap},
	fmt, fs, io,
	path::{Component, Path},
};

use omp_walker::FileType;
use tokio_util::sync::CancellationToken;

use super::{ISOLATION_OWNER_FILE, WorkspaceError, WorkspaceOperationError, checked_join};

/// Longest chain of links, each naming the next as its final component, that a
/// view still recreates (ADR 0073 D3). A longer chain, or a cycle, is omitted.
const MAX_LINK_CHAIN: usize = 32;
/// Upper bound on the steps spent classifying one link, so names that alias
/// many links cannot make classification explode.
const CLASSIFY_STEP_BUDGET: usize = 4096;

/// Why a link is left out of the view (ADR 0073 D3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Omission {
	/// The target is absolute, even when it points into the source root: in the
	/// view it would alias the parent's tree.
	Absolute,
	/// The target resolves above the root.
	EscapesRoot,
	/// The target passes through another link, ends at a link that is omitted or
	/// escapes, or starts a chain longer than [MAX_LINK_CHAIN].
	ViaSymlink,
	/// The target is not UTF-8, contains NUL, or is empty.
	Unrepresentable,
}

impl fmt::Display for Omission {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::Absolute => "absolute",
			Self::EscapesRoot => "escapes-root",
			Self::ViaSymlink => "via-symlink",
			Self::Unrepresentable => "unrepresentable",
		})
	}
}

/// A link the walk visited, with the target read at that moment.
struct WalkedLink {
	path:     String,
	/// `None` when the target is not valid UTF-8.
	target:   Option<String>,
	selected: bool,
}

/// Collects what the snapshot walk visits for one isolated view.
#[derive(Default)]
pub(super) struct ViewCollector {
	/// Selected directories, in walk order.
	directories: Vec<String>,
	/// Parent of every visited entry. A visited entry beneath a directory, even
	/// a link that is then omitted, means the directory is not a leaf (D5).
	occupied:    BTreeSet<String>,
	links:       Vec<WalkedLink>,
}

impl ViewCollector {
	/// Records one walked entry. `selected` is false for entries outside the
	/// requested path prefixes: they never enter the view, but they still count
	/// as occupying their parent.
	pub(super) fn visit(
		&mut self,
		file_type: FileType,
		relative: &str,
		absolute: &Path,
		selected: bool,
	) -> io::Result<()> {
		if !cfg!(unix) || relative.is_empty() || relative == ISOLATION_OWNER_FILE {
			return Ok(());
		}
		if let Some((parent, _)) = relative.rsplit_once('/') {
			self.occupied.insert(parent.to_owned());
		}
		match file_type {
			FileType::File => {},
			FileType::Dir => {
				if selected {
					self.directories.push(relative.to_owned());
				}
			},
			FileType::Symlink => {
				let target = fs::read_link(absolute)?.into_os_string().into_string().ok();
				self
					.links
					.push(WalkedLink { path: relative.to_owned(), target, selected });
			},
		}
		Ok(())
	}

	/// Classifies every selected link and keeps the directories that are leaves.
	pub(super) fn finish(self) -> ViewPlan {
		let occupied = self.occupied;
		let directories: Vec<String> = self
			.directories
			.into_iter()
			.filter(|directory| !occupied.contains(directory))
			.collect();
		let index = LinkIndex::new(&self.links);
		let mut links = Vec::new();
		let mut omitted = Vec::new();
		for (at, link) in self.links.iter().enumerate() {
			if !link.selected {
				continue;
			}
			let mut budget = CLASSIFY_STEP_BUDGET;
			match index.check(at, 0, &mut budget) {
				Ok(target) => {
					links.push(PlannedLink { path: link.path.clone(), target: target.to_owned() })
				},
				Err(reason) => omitted.push(OmittedLink { path: link.path.clone(), reason }),
			}
		}
		ViewPlan { directories, links, omitted }
	}
}

/// Every link the walk saw, indexed so that a path prefix finds the links it
/// may name.
///
/// Names are matched after folding case, so a view on a case-folding volume
/// cannot be steered through a link by spelling. Without normalization tables
/// the fold is conservative: ASCII names compare ignoring ASCII case, and a
/// name with any non-ASCII character may alias any name. Matching too much only
/// omits more links (D3).
struct LinkIndex<'a> {
	links:      &'a [WalkedLink],
	components: Vec<Vec<&'a str>>,
	/// Links whose path is all ASCII, keyed by the lower-cased path.
	ascii:      HashMap<String, Vec<usize>>,
	/// Links with a non-ASCII character anywhere in their path.
	wide:       Vec<usize>,
}

impl<'a> LinkIndex<'a> {
	fn new(links: &'a [WalkedLink]) -> Self {
		let mut components = Vec::with_capacity(links.len());
		let mut ascii: HashMap<String, Vec<usize>> = HashMap::new();
		let mut wide = Vec::new();
		for (at, link) in links.iter().enumerate() {
			components.push(link.path.split('/').collect::<Vec<&str>>());
			if link.path.is_ascii() {
				ascii
					.entry(link.path.to_ascii_lowercase())
					.or_default()
					.push(at);
			} else {
				wide.push(at);
			}
		}
		Self { links, components, ascii, wide }
	}

	/// Links that a path prefix from the root may name.
	fn matches(&self, prefix: &[&str]) -> Vec<usize> {
		if prefix.iter().all(|name| name.is_ascii()) {
			let key = prefix.join("/").to_ascii_lowercase();
			let mut hits = self.ascii.get(&key).cloned().unwrap_or_default();
			hits.extend(
				self
					.wide
					.iter()
					.copied()
					.filter(|&at| self.aliases(at, prefix)),
			);
			hits
		} else {
			(0..self.links.len())
				.filter(|&at| self.aliases(at, prefix))
				.collect()
		}
	}

	fn aliases(&self, at: usize, prefix: &[&str]) -> bool {
		self.components.get(at).is_some_and(|components| {
			components.len() == prefix.len()
				&& components
					.iter()
					.zip(prefix)
					.all(|(left, right)| names_may_alias(left, right))
		})
	}

	/// Classifies link `at` and returns its validated target.
	///
	/// The target is scanned lexically from the link's parent directory, left to
	/// right (ADR 0073 D3). A prefix that is a link before the last component
	/// makes the target `via-symlink`; `..` above the root makes it
	/// `escapes-root`; a final component that is a link must itself be a
	/// recreated link, within [MAX_LINK_CHAIN].
	fn check(&self, at: usize, depth: usize, budget: &mut usize) -> Result<&'a str, Omission> {
		let links: &'a [WalkedLink] = self.links;
		let link = links.get(at).ok_or(Omission::Unrepresentable)?;
		let target: &'a str = link
			.target
			.as_deref()
			.filter(|target| !target.is_empty() && !target.contains('\0'))
			.ok_or(Omission::Unrepresentable)?;
		let target_path = Path::new(target);
		if target_path.is_absolute() {
			return Err(Omission::Absolute);
		}
		let mut prefix: Vec<&'a str> = self
			.components
			.get(at)
			.and_then(|components| components.split_last())
			.map(|(_, parent)| parent.to_vec())
			.unwrap_or_default();
		let mut components = target_path.components().peekable();
		while let Some(component) = components.next() {
			let last = components.peek().is_none();
			match component {
				Component::CurDir => {},
				Component::ParentDir => {
					if prefix.pop().is_none() {
						return Err(Omission::EscapesRoot);
					}
				},
				Component::Normal(name) => {
					prefix.push(name.to_str().ok_or(Omission::Unrepresentable)?);
					let hits = self.matches(&prefix);
					if hits.is_empty() {
						continue;
					}
					if !last || depth >= MAX_LINK_CHAIN {
						return Err(Omission::ViaSymlink);
					}
					for hit in hits {
						*budget = budget.checked_sub(1).ok_or(Omission::ViaSymlink)?;
						self
							.check(hit, depth + 1, budget)
							.map_err(|_| Omission::ViaSymlink)?;
					}
				},
				Component::RootDir | Component::Prefix(_) => return Err(Omission::Absolute),
			}
		}
		Ok(target)
	}
}

fn names_may_alias(left: &str, right: &str) -> bool {
	left.eq_ignore_ascii_case(right) || !left.is_ascii() || !right.is_ascii()
}

struct PlannedLink {
	path:   String,
	target: String,
}

/// A selected link the view leaves out, and why.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct OmittedLink {
	pub(super) path:   String,
	pub(super) reason: Omission,
}

/// What one walk adds to a view: the leaf directories and the links to
/// recreate, plus the links left out.
pub(super) struct ViewPlan {
	directories: Vec<String>,
	links:       Vec<PlannedLink>,
	omitted:     Vec<OmittedLink>,
}

impl ViewPlan {
	/// Logs every omitted link with its path and reason. Omission is never an
	/// error; the wire report is ADR 0073 O4.
	pub(super) fn report_omissions(&self) {
		for link in &self.omitted {
			tracing::warn!(
				path = %link.path,
				reason = %link.reason,
				"omitting symlink from the isolated view"
			);
		}
	}

	/// Makes the leaf directories with the default mode, as parents are made
	/// today (ADR 0073 D5). Call before files.
	pub(super) fn create_directories(
		&self,
		view: &Path,
		cancel: &CancellationToken,
	) -> Result<(), WorkspaceOperationError> {
		for directory in &self.directories {
			if cancel.is_cancelled() {
				return Err(WorkspaceError::Cancelled.into());
			}
			fs::create_dir_all(checked_join(view, directory)?)?;
		}
		Ok(())
	}

	/// Recreates the links with their walked targets. Call after files, so every
	/// real ancestor exists. Each ancestor of a link is checked with `lstat` and
	/// must be a real directory inside the view; a missing one is made. Nothing
	/// is canonicalized or given a mode (D4).
	pub(super) fn create_links(
		&self,
		view: &Path,
		cancel: &CancellationToken,
	) -> Result<(), WorkspaceOperationError> {
		for link in &self.links {
			if cancel.is_cancelled() {
				return Err(WorkspaceError::Cancelled.into());
			}
			let destination = checked_join(view, &link.path)?;
			if let Some(parent) = destination.parent() {
				ensure_real_ancestors(view, parent)?;
			}
			make_link(&link.target, &destination)?;
		}
		Ok(())
	}

	/// The outcome of one link: its walked target when recreated, or the reason
	/// it is omitted.
	#[cfg(test)]
	fn outcome(&self, path: &str) -> Option<Result<&str, Omission>> {
		if let Some(link) = self.links.iter().find(|link| link.path == path) {
			return Some(Ok(link.target.as_str()));
		}
		self
			.omitted
			.iter()
			.find(|link| link.path == path)
			.map(|link| Err(link.reason))
	}

	#[cfg(test)]
	fn directories(&self) -> &[String] {
		&self.directories
	}
}

fn make_link(target: &str, destination: &Path) -> io::Result<()> {
	#[cfg(unix)]
	{
		std::os::unix::fs::symlink(target, destination)
	}
	#[cfg(not(unix))]
	{
		let _ = (target, destination);
		Err(io::Error::from(io::ErrorKind::Unsupported))
	}
}

/// Makes each missing ancestor of `parent`, one component at a time, and
/// rejects any ancestor that is not a real directory inside the view.
fn ensure_real_ancestors(view: &Path, parent: &Path) -> Result<(), WorkspaceOperationError> {
	let relative = parent
		.strip_prefix(view)
		.map_err(|_| WorkspaceOperationError::OutsideRoot)?;
	let mut current = view.to_path_buf();
	for component in relative.components() {
		current.push(component);
		match fs::symlink_metadata(&current) {
			Ok(metadata) if metadata.is_dir() => {},
			Ok(_) => return Err(WorkspaceOperationError::OutsideRoot),
			Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&current)?,
			Err(error) => return Err(error.into()),
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::{fs, path::Path};

	use omp_proto::env::v1::CreateWorktree;
	use omp_walker::FileType;
	use tokio_util::sync::CancellationToken;

	use super::{MAX_LINK_CHAIN, Omission, ViewCollector, ViewPlan, WalkedLink};
	use crate::{
		blobs::BlobHost,
		docs::DocumentHost,
		docserver::{
			Environment, ServerConfig,
			connection::{ConnectionConfig, serve_connection},
		},
		workspace::{WorkspaceHost, WorkspaceOperations},
	};

	async fn operations() -> (tempfile::TempDir, tempfile::TempDir, WorkspaceOperations) {
		let root = tempfile::TempDir::new().expect("workspace");
		let state = tempfile::TempDir::new().expect("state");
		let config = ServerConfig::new(root.path()).expect("document config");
		let environment = Environment::new(config).expect("document authority");
		let (client, server) = tokio::io::duplex(256 * 1024);
		tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
		let documents = DocumentHost::connect(client).await.expect("document host");
		let workspace = WorkspaceHost::open(root.path()).expect("workspace host");
		let blobs = BlobHost::open(state.path().join("blobs")).expect("blob host");
		let operations =
			WorkspaceOperations::open(workspace, documents, blobs, state.path().join("worktrees"))
				.expect("workspace operations");
		(root, state, operations)
	}

	/// ADR 0073 D4: a link re-pointed between the snapshot walk and replay keeps
	/// the target the walk read.
	#[cfg(unix)]
	#[tokio::test]
	async fn a_link_re_pointed_after_the_walk_keeps_its_walked_target() {
		use std::os::unix::fs::symlink;

		let (root, _state, operations) = operations().await;
		fs::create_dir(root.path().join("src")).expect("src directory");
		fs::write(root.path().join("src/a.txt"), b"a\n").expect("a.txt");
		fs::write(root.path().join("src/b.txt"), b"b\n").expect("b.txt");
		let link = root.path().join("link");
		symlink("src/a.txt", &link).expect("link");

		let request = CreateWorktree { name: "seam".to_owned(), ..Default::default() };
		let created = operations
			.create_worktree_after_walk(&request, &CancellationToken::new(), || {
				fs::remove_file(&link).expect("remove link");
				symlink("src/b.txt", &link).expect("re-point link");
			})
			.expect("create worktree");
		let view = url::Url::parse(&created.root_uri)
			.expect("worktree root URI")
			.to_file_path()
			.expect("worktree file URI");
		assert_eq!(fs::read_link(view.join("link")).expect("view link"), Path::new("src/a.txt"));
	}

	fn plan(links: &[(&str, Option<&str>)]) -> ViewPlan {
		let mut collector = ViewCollector::default();
		for (path, target) in links {
			collector.links.push(WalkedLink {
				path:     (*path).to_owned(),
				target:   target.map(str::to_owned),
				selected: true,
			});
		}
		collector.finish()
	}

	#[test]
	fn in_root_targets_are_kept_including_dangling_ones() {
		let plan = plan(&[
			("link", Some("src/a.txt")),
			("dangle", Some("src/missing.txt")),
			("dir/up", Some("../dir/x")),
		]);
		assert_eq!(plan.outcome("link"), Some(Ok("src/a.txt")));
		assert_eq!(plan.outcome("dangle"), Some(Ok("src/missing.txt")));
		assert_eq!(plan.outcome("dir/up"), Some(Ok("../dir/x")));
	}

	#[test]
	fn absolute_targets_are_omitted_even_inside_the_root() {
		let plan = plan(&[("abs", Some("/etc/passwd")), ("inside", Some("/tmp/root/src/a.txt"))]);
		assert_eq!(plan.outcome("abs"), Some(Err(Omission::Absolute)));
		assert_eq!(plan.outcome("inside"), Some(Err(Omission::Absolute)));
	}

	#[test]
	fn targets_above_the_root_are_omitted() {
		let plan = plan(&[("up", Some("../outside")), ("deep/up", Some("../../x"))]);
		assert_eq!(plan.outcome("up"), Some(Err(Omission::EscapesRoot)));
		assert_eq!(plan.outcome("deep/up"), Some(Err(Omission::EscapesRoot)));
	}

	#[test]
	fn a_link_as_an_intermediate_component_is_via_symlink() {
		let plan = plan(&[("dir", Some("src")), ("via", Some("dir/a.txt"))]);
		assert_eq!(plan.outcome("dir"), Some(Ok("src")));
		assert_eq!(plan.outcome("via"), Some(Err(Omission::ViaSymlink)));
	}

	#[test]
	fn a_final_component_that_is_omitted_or_escapes_is_via_symlink() {
		let plan = plan(&[
			("bad", Some("/abs")),
			("chain", Some("bad")),
			("escape", Some("../x")),
			("hop", Some("escape")),
		]);
		assert_eq!(plan.outcome("chain"), Some(Err(Omission::ViaSymlink)));
		assert_eq!(plan.outcome("hop"), Some(Err(Omission::ViaSymlink)));
	}

	#[test]
	fn short_chains_are_kept_and_long_chains_or_cycles_are_omitted() {
		let short = plan(&[("a", Some("b")), ("b", Some("c")), ("c", Some("file"))]);
		assert_eq!(short.outcome("a"), Some(Ok("b")));

		let mut chain = Vec::new();
		for at in 0..=MAX_LINK_CHAIN + 2 {
			let name = format!("c{at}");
			let next = format!("c{}", at + 1);
			chain.push((name, next));
		}
		let links: Vec<(&str, Option<&str>)> = chain
			.iter()
			.map(|(name, next)| (name.as_str(), Some(next.as_str())))
			.collect();
		let long = plan(&links);
		assert_eq!(long.outcome("c0"), Some(Err(Omission::ViaSymlink)));

		let cycle = plan_cycle();
		assert_eq!(cycle.outcome("loop"), Some(Err(Omission::ViaSymlink)));
	}

	fn plan_cycle() -> ViewPlan {
		plan(&[("loop", Some("loop"))])
	}

	#[test]
	fn names_are_matched_without_regard_to_ascii_case() {
		let plan = plan(&[("Dir", Some("src")), ("via", Some("dir/a.txt"))]);
		assert_eq!(plan.outcome("via"), Some(Err(Omission::ViaSymlink)));
	}

	#[test]
	fn targets_that_cannot_be_represented_are_unrepresentable() {
		let plan = plan(&[("none", None), ("empty", Some("")), ("nul", Some("a\0b"))]);
		assert_eq!(plan.outcome("none"), Some(Err(Omission::Unrepresentable)));
		assert_eq!(plan.outcome("empty"), Some(Err(Omission::Unrepresentable)));
		assert_eq!(plan.outcome("nul"), Some(Err(Omission::Unrepresentable)));
	}

	#[cfg(unix)]
	#[test]
	fn a_leaf_directory_is_kept_and_an_occupied_one_is_not() {
		let mut collector = ViewCollector::default();
		collector
			.visit(FileType::Dir, "empty", Path::new("/unused"), true)
			.expect("leaf");
		collector
			.visit(FileType::Dir, "d", Path::new("/unused"), true)
			.expect("parent");
		collector
			.visit(FileType::File, "d/f.txt", Path::new("/unused"), true)
			.expect("file");
		let plan = collector.finish();
		assert_eq!(plan.directories(), ["empty".to_owned()]);
	}

	#[cfg(unix)]
	#[test]
	fn a_directory_holding_only_an_omitted_link_is_not_a_leaf() {
		use std::os::unix::fs::symlink;

		let tree = tempfile::tempdir().expect("tree");
		let link = tree.path().join("link");
		symlink("/abs/target", &link).expect("link");

		let mut collector = ViewCollector::default();
		collector
			.visit(FileType::Dir, "d", Path::new("/unused"), true)
			.expect("dir");
		collector
			.visit(FileType::Symlink, "d/l", &link, true)
			.expect("link entry");
		let plan = collector.finish();
		assert!(plan.directories().is_empty());
		assert_eq!(plan.outcome("d/l"), Some(Err(Omission::Absolute)));
	}
}
