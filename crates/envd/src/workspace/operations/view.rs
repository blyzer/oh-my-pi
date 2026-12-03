//! Symlinks in the isolated view (ADR 0073 D3 to D5).
//!
//! The snapshot walk reads each link's target once, when it visits the link.
//! The target goes into the snapshot manifest and into a [WalkedLink].
//! [omitted] classifies the walked links lexically, without touching the file
//! system, so a dangling link classifies like any other. Replay recreates the
//! links that the view's base keeps, with the targets the walk read. Nothing
//! here follows a link: a link is never canonicalized, cloned, hashed or given
//! a mode.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap},
	fmt, fs, io,
	path::{Component, Path, PathBuf},
};

use cap_std::{ambient_authority, fs::Dir};
use omp_core::Str;
use tokio_util::sync::CancellationToken;

use super::{WorkspaceError, WorkspaceOperationError, checked_join};

/// Longest chain of distinct links, each naming the next as its final
/// component, that a view still recreates (ADR 0073 D3). A longer chain is
/// omitted; a cycle is recreated.
pub(super) const MAX_LINK_CHAIN: usize = 32;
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

/// A link the snapshot walk visited, with the target it read.
pub(super) struct WalkedLink {
	pub(super) path:     String,
	/// `None` when the target is not valid UTF-8.
	pub(super) target:   Option<String>,
	/// Whether the walk's path selection includes the link. An unselected link
	/// still takes part in classifying the selected ones.
	pub(super) selected: bool,
}

/// A selected link the view leaves out, and why.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct OmittedLink {
	pub(super) path:   String,
	pub(super) reason: Omission,
}

/// Reads a link's raw target during the walk. A link that vanished after the
/// walk reported it is `None`: omission is never an error (D3).
pub(super) fn read_target(link: &Path) -> io::Result<Option<Vec<u8>>> {
	match fs::read_link(link) {
		Ok(target) => Ok(Some(target.into_os_string().into_encoded_bytes())),
		Err(error) if error.kind() == io::ErrorKind::NotFound => {
			tracing::warn!(
				path = %link.display(),
				"symlink vanished after the walk reported it; leaving it out of the snapshot"
			);
			Ok(None)
		},
		Err(error) => Err(error),
	}
}

/// Classifies the walked links and returns the selected ones the view omits.
pub(super) fn omitted(links: &[WalkedLink]) -> Vec<OmittedLink> {
	let index = LinkIndex::new(links);
	links
		.iter()
		.enumerate()
		.filter(|(_, link)| link.selected)
		.filter_map(|(at, link)| {
			let mut budget = CLASSIFY_STEP_BUDGET;
			index
				.check(at, &mut budget)
				.err()
				.map(|reason| OmittedLink { path: link.path.clone(), reason })
		})
		.collect()
}

/// Logs each omitted link with its path and reason. Omission is never an error;
/// the wire report is ADR 0073 O4.
pub(super) fn report_omissions(omitted: &[OmittedLink]) {
	for link in omitted {
		tracing::warn!(
			path = %link.path,
			reason = %link.reason,
			"omitting symlink from the isolated view"
		);
	}
}

/// The paths the view omits, which its base leaves out.
pub(super) fn omitted_paths(omitted: &[OmittedLink]) -> BTreeSet<String> {
	omitted.iter().map(|link| link.path.clone()).collect()
}

/// Makes the leaf directories with the default mode, as parents are made today
/// (ADR 0073 D5). Call before the files. `root` is the capability from
/// [open_root]; every call resolves beneath it.
pub(super) fn create_directories(
	view: &Path,
	root: &Dir,
	directories: &BTreeSet<Str>,
	cancel: &CancellationToken,
) -> Result<(), WorkspaceOperationError> {
	for directory in directories {
		if cancel.is_cancelled() {
			return Err(WorkspaceError::Cancelled.into());
		}
		root.create_dir_all(beneath(view, directory.as_str())?)?;
	}
	Ok(())
}

/// Recreates the links with their walked targets (ADR 0073 D4). Call after the
/// files, so every real ancestor exists. Each ancestor of a link is checked
/// with `lstat` and must be a real directory inside the view; a missing one is
/// made. Every call goes through the capability `root`, so no component can
/// resolve outside the view. Nothing is canonicalized or given a mode.
pub(super) fn create_links(
	view: &Path,
	root: &Dir,
	links: &BTreeMap<Str, Vec<u8>>,
	cancel: &CancellationToken,
) -> Result<(), WorkspaceOperationError> {
	for (path, target) in links {
		if cancel.is_cancelled() {
			return Err(WorkspaceError::Cancelled.into());
		}
		let relative = beneath(view, path.as_str())?;
		if let Some(parent) = relative.parent() {
			ensure_real_ancestors(root, parent)?;
		}
		make_link(root, target, &relative)?;
	}
	Ok(())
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
	/// recreated link, within [MAX_LINK_CHAIN] distinct links. A final component
	/// that is a link already on the chain closes a cycle, which is recreated:
	/// nothing in it can leave the root, and the kernel reports `ELOOP` on use.
	fn check(&self, at: usize, budget: &mut usize) -> Result<&'a str, Omission> {
		self.walk(at, &mut Vec::new(), budget)
	}

	/// Classifies link `at` with `chain` holding the distinct links followed so
	/// far, `at` included once it is pushed.
	fn walk(
		&self,
		at: usize,
		chain: &mut Vec<usize>,
		budget: &mut usize,
	) -> Result<&'a str, Omission> {
		chain.push(at);
		let outcome = self.scan(at, chain, budget);
		chain.pop();
		outcome
	}

	fn scan(
		&self,
		at: usize,
		chain: &mut Vec<usize>,
		budget: &mut usize,
	) -> Result<&'a str, Omission> {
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
					if !last {
						return Err(Omission::ViaSymlink);
					}
					for hit in hits {
						// A link already on the chain is a cycle: recreated (D3).
						if chain.contains(&hit) {
							continue;
						}
						if chain.len() >= MAX_LINK_CHAIN {
							return Err(Omission::ViaSymlink);
						}
						*budget = budget.checked_sub(1).ok_or(Omission::ViaSymlink)?;
						self
							.walk(hit, chain, budget)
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

/// Opens the view root as a capability (ADR 0073 D4). Replay resolves every
/// path beneath it, so no component can be followed out of the root.
pub(super) fn open_root(view: &Path) -> io::Result<Dir> {
	Dir::open_ambient_dir(view, ambient_authority())
}

/// The path of `relative` beneath `view`, validated by [checked_join] and
/// returned relative to the view root for the capability calls.
fn beneath(view: &Path, relative: &str) -> Result<PathBuf, WorkspaceOperationError> {
	let joined = checked_join(view, relative)?;
	joined
		.strip_prefix(view)
		.map(Path::to_path_buf)
		.map_err(|_| WorkspaceOperationError::OutsideRoot)
}

fn make_link(root: &Dir, target: &[u8], relative: &Path) -> io::Result<()> {
	#[cfg(unix)]
	{
		use std::os::unix::ffi::OsStrExt;
		root.symlink(Path::new(std::ffi::OsStr::from_bytes(target)), relative)
	}
	#[cfg(not(unix))]
	{
		let _ = (root, target, relative);
		Err(io::Error::from(io::ErrorKind::Unsupported))
	}
}

/// Makes each missing ancestor of `parent` (relative to the view root), one
/// component at a time, and rejects any ancestor that is not a real directory.
fn ensure_real_ancestors(root: &Dir, parent: &Path) -> Result<(), WorkspaceOperationError> {
	let mut current = PathBuf::new();
	for component in parent.components() {
		current.push(component);
		match root.symlink_metadata(&current) {
			Ok(metadata) if metadata.is_dir() => {},
			Ok(_) => return Err(WorkspaceOperationError::OutsideRoot),
			Err(error) if error.kind() == io::ErrorKind::NotFound => root.create_dir(&current)?,
			Err(error) => return Err(error.into()),
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::{collections::BTreeMap, fs, io, path::Path};

	use omp_core::Str;
	use omp_proto::env::v1::CreateWorktree;
	use tokio_util::sync::CancellationToken;

	use super::{MAX_LINK_CHAIN, Omission, OmittedLink, WalkedLink, omitted, read_target};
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

	/// The omitted reasons of `links`, all selected, keyed by path. A link that
	/// is kept is absent from the map.
	fn reasons(links: &[(&str, Option<&str>)]) -> BTreeMap<String, Omission> {
		let walked: Vec<WalkedLink> = links
			.iter()
			.map(|(path, target)| WalkedLink {
				path:     (*path).to_owned(),
				target:   target.map(str::to_owned),
				selected: true,
			})
			.collect();
		omitted(&walked)
			.into_iter()
			.map(|link| (link.path, link.reason))
			.collect()
	}

	#[test]
	fn in_root_targets_are_kept_including_dangling_ones() {
		assert!(
			reasons(&[
				("link", Some("src/a.txt")),
				("dangle", Some("src/missing.txt")),
				("dir/up", Some("../dir/x")),
			])
			.is_empty()
		);
	}

	#[test]
	fn absolute_targets_are_omitted_even_inside_the_root() {
		let omitted = reasons(&[("abs", Some("/etc/passwd")), ("inside", Some("/tmp/root/a"))]);
		assert_eq!(omitted.get("abs"), Some(&Omission::Absolute));
		assert_eq!(omitted.get("inside"), Some(&Omission::Absolute));
	}

	#[test]
	fn targets_above_the_root_are_omitted() {
		let omitted = reasons(&[("up", Some("../outside")), ("deep/up", Some("../../x"))]);
		assert_eq!(omitted.get("up"), Some(&Omission::EscapesRoot));
		assert_eq!(omitted.get("deep/up"), Some(&Omission::EscapesRoot));
	}

	#[test]
	fn a_link_as_an_intermediate_component_is_via_symlink() {
		let omitted = reasons(&[("dir", Some("src")), ("via", Some("dir/a.txt"))]);
		assert!(!omitted.contains_key("dir"));
		assert_eq!(omitted.get("via"), Some(&Omission::ViaSymlink));
	}

	#[test]
	fn a_final_component_that_is_omitted_or_escapes_is_via_symlink() {
		let omitted = reasons(&[
			("bad", Some("/abs")),
			("chain", Some("bad")),
			("escape", Some("../x")),
			("hop", Some("escape")),
		]);
		assert_eq!(omitted.get("chain"), Some(&Omission::ViaSymlink));
		assert_eq!(omitted.get("hop"), Some(&Omission::ViaSymlink));
	}

	#[test]
	fn short_chains_are_kept_and_long_chains_are_omitted() {
		assert!(reasons(&[("a", Some("b")), ("b", Some("c")), ("c", Some("file"))]).is_empty());

		// `n` distinct links, each naming the next; the last names a file.
		let chain = |n: usize| -> Vec<(String, Option<String>)> {
			(0..n)
				.map(|at| {
					let next = if at + 1 == n {
						"file".to_owned()
					} else {
						format!("c{}", at + 1)
					};
					(format!("c{at}"), Some(next))
				})
				.collect()
		};
		let borrowed =
			|links: &[(String, Option<String>)]| -> Vec<(String, Option<String>)> { links.to_vec() };
		let exact = borrowed(&chain(MAX_LINK_CHAIN));
		let exact_links: Vec<(&str, Option<&str>)> = exact
			.iter()
			.map(|(name, next)| (name.as_str(), next.as_deref()))
			.collect();
		assert!(!reasons(&exact_links).contains_key("c0"));

		let long = chain(MAX_LINK_CHAIN + 1);
		let long_links: Vec<(&str, Option<&str>)> = long
			.iter()
			.map(|(name, next)| (name.as_str(), next.as_deref()))
			.collect();
		assert_eq!(reasons(&long_links).get("c0"), Some(&Omission::ViaSymlink));
	}

	/// ADR 0073 D3: a cycle is recreated, because nothing in it can leave the
	/// root.
	#[test]
	fn cycles_are_recreated() {
		assert!(reasons(&[("loop", Some("loop"))]).is_empty());
		assert!(reasons(&[("a", Some("b")), ("b", Some("a"))]).is_empty());
		assert!(reasons(&[("x", Some("a")), ("a", Some("b")), ("b", Some("a"))]).is_empty());
	}

	/// ADR 0073 S3 decision: a link outside the selected paths does not enter
	/// the classification of the selected ones as a kept link, but it still
	/// makes a selected link that goes through it `via-symlink`, as in S2.
	#[test]
	fn an_unselected_link_still_classifies_a_selected_one() {
		let walked = [
			WalkedLink {
				path:     "dir".to_owned(),
				target:   Some("src".to_owned()),
				selected: false,
			},
			WalkedLink {
				path:     "src/via".to_owned(),
				target:   Some("../dir/a.txt".to_owned()),
				selected: true,
			},
		];
		assert_eq!(omitted(&walked), [OmittedLink {
			path:   "src/via".to_owned(),
			reason: Omission::ViaSymlink,
		}]);
	}

	#[test]
	fn names_are_matched_without_regard_to_ascii_case() {
		let omitted = reasons(&[("Dir", Some("src")), ("via", Some("dir/a.txt"))]);
		assert_eq!(omitted.get("via"), Some(&Omission::ViaSymlink));
	}

	#[test]
	fn targets_that_cannot_be_represented_are_unrepresentable() {
		let omitted = reasons(&[("none", None), ("empty", Some("")), ("nul", Some("a\0b"))]);
		assert_eq!(omitted.get("none"), Some(&Omission::Unrepresentable));
		assert_eq!(omitted.get("empty"), Some(&Omission::Unrepresentable));
		assert_eq!(omitted.get("nul"), Some(&Omission::Unrepresentable));
	}

	/// ADR 0073 D3: a cycle that is kept in the view must also be made in it.
	#[cfg(unix)]
	#[tokio::test]
	async fn a_cycle_is_recreated_in_the_view() {
		use std::os::unix::fs::symlink;

		let (root, _state, operations) = operations().await;
		symlink("b", root.path().join("a")).expect("a");
		symlink("a", root.path().join("b")).expect("b");
		let request = CreateWorktree { name: "cycle".to_owned(), ..Default::default() };
		let created = operations
			.create_worktree_after_walk(&request, &CancellationToken::new(), || {})
			.expect("create worktree");
		let view = url::Url::parse(&created.root_uri)
			.expect("worktree root URI")
			.to_file_path()
			.expect("worktree file URI");
		assert_eq!(fs::read_link(view.join("a")).expect("a in view"), Path::new("b"));
		assert_eq!(fs::read_link(view.join("b")).expect("b in view"), Path::new("a"));
	}

	/// ADR 0073 D4: a link re-pointed between the snapshot walk and replay keeps
	/// the target the walk read, both in the view and in the view's base.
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
		let base = operations
			.load_manifest(&created.base)
			.expect("base manifest");
		assert_eq!(
			base
				.links
				.get(&Str::from("link".to_owned()))
				.map(Vec::as_slice),
			Some(b"src/a.txt".as_slice()),
		);
	}

	/// A link ancestor planted in the view is refused, and nothing is written
	/// through it outside the view.
	#[cfg(unix)]
	#[test]
	fn a_symlinked_ancestor_is_refused_and_nothing_is_written_outside_the_view() {
		use std::os::unix::fs::symlink;

		use super::WorkspaceOperationError;

		let outside = tempfile::tempdir().expect("outside");
		let view = tempfile::tempdir().expect("view");
		symlink(outside.path(), view.path().join("sub")).expect("planted link");
		let links = BTreeMap::from([(Str::from("sub/l".to_owned()), b"x".to_vec())]);
		let root = super::open_root(view.path()).expect("view root");
		let error = super::create_links(view.path(), &root, &links, &CancellationToken::new())
			.expect_err("a link ancestor is refused");
		assert!(matches!(error, WorkspaceOperationError::OutsideRoot));
		assert!(fs::symlink_metadata(outside.path().join("l")).is_err());
	}

	/// Omission is never an error (D3): a link that vanished before it was read
	/// is `None`, not a failed walk.
	#[cfg(unix)]
	#[test]
	fn a_link_that_vanished_before_it_was_read_is_omitted_not_an_error() {
		assert!(
			read_target(Path::new("/no/such/envd/link"))
				.expect("a vanished link is not an error")
				.is_none()
		);
	}

	/// Only a vanished link is omitted; any other read failure stays an error.
	#[cfg(unix)]
	#[test]
	fn a_link_read_failure_other_than_vanishing_is_an_error() {
		let tree = tempfile::tempdir().expect("tree");
		let file = tree.path().join("file");
		fs::write(&file, b"x").expect("file");
		let error = read_target(&file).expect_err("a regular file is not a link");
		assert_ne!(error.kind(), io::ErrorKind::NotFound);
	}
}
