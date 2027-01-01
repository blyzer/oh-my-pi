//! Property tests of the path denials and the protected paths.
//!
//! Each case builds a real directory tree and a policy over it, then asks for
//! entries under other names than the rules use: other case, other Unicode
//! normalization, symlinks, `.`, `..`, extra slashes, missing names. What the
//! answer must be comes from an oracle that calls nothing of the policy. It
//! walks the path one `lstat` at a time, knows an entry by device and inode,
//! and asks the volume itself whether two missing names would be one entry. So
//! the same properties hold on a volume that folds names (APFS) and on one that
//! does not.
//!
//! A failure prints the seed and the command that replays it, and saves the
//! case in `crates/envd/proptest-regressions/exec_sandbox/path_property_tests.
//! txt`. Commit that file with the fix. `PROPTEST_CASES` raises the number of
//! cases.

use std::{
	cell::RefCell,
	collections::VecDeque,
	env,
	ffi::{OsStr, OsString},
	fmt::Debug,
	fs, io, iter,
	ops::RangeInclusive,
	os::unix::{
		ffi::OsStrExt as _,
		fs::{MetadataExt as _, symlink},
	},
	path::{Path, PathBuf},
};

use omp_core::{FastHashMap, Str};
use proptest::{
	collection::vec,
	prelude::*,
	sample::{Index, select},
	strategy::ValueTree as _,
	test_runner::{Config, RngSeed, TestCaseResult, TestRunner},
};
use tempfile::TempDir;
use xutf::ToUnicodeNormalized as _;

use super::{
	ApprovedPathAccess, CARVE_OUTS, FilePolicy, NetworkMode, WriteMode, policy_parts,
	policy_parts_with_approved_scope,
};
use crate::exec_settings::{ExecSandboxMode, ReadMode, SandboxSettings};

/// Cases of each property unless `PROPTEST_CASES` says otherwise.
const CASES: u32 = 320;

/// The writable root. Mixed case, so that it has other spellings.
const WORK: &str = "Work";
/// A directory beside the writable root.
const AWAY: &str = "Away";

/// Few names, so that entries, links, rules and requests meet often. Most have
/// a case or normalization variant that a simple comparison misses.
const NAMES: [&str; 12] = [
	".git",
	".omp",
	"hooks",
	"caf\u{e9}",
	"stra\u{df}e",
	"\u{130}zmir",
	"kilo",
	"\u{3bb}\u{3cc}\u{3b3}\u{3bf}\u{3c2}",
	"\u{fb01}le",
	"\u{1e69}\u{1fb3}",
	"aa",
	"bb",
];

type Names = Vec<String>;

// ---------------------------------------------------------------------------
// Cases

/// Another way to write a name.
#[derive(Clone, Copy, Debug)]
enum Spelling {
	Same,
	Upper,
	Lower,
	/// Upper case where the bit of the position is set.
	Mixed(u8),
	Composed,
	Decomposed,
	DecomposedUpper,
	/// Letters that only full case folding equates, and the dotless `i`, which
	/// it does not.
	Odd,
	/// A different name that starts like this one, as `.gitignore` does `.git`.
	Longer,
	/// A different name that this one starts with.
	Shorter,
}

impl Spelling {
	fn apply(self, name: &str) -> String {
		match self {
			Self::Same => name.to_owned(),
			Self::Upper => name.to_uppercase(),
			Self::Lower => name.to_lowercase(),
			Self::Mixed(bits) => {
				let mut mixed = String::new();
				for (at, letter) in name.chars().enumerate() {
					if (bits >> (at % 8)) & 1 == 1 {
						mixed.extend(letter.to_uppercase());
					} else {
						mixed.extend(letter.to_lowercase());
					}
				}
				mixed
			},
			Self::Composed => name.to_nfc(),
			Self::Decomposed => name.to_nfd(),
			Self::DecomposedUpper => name.to_uppercase().to_nfd(),
			Self::Odd => name
				.replace('k', "\u{212a}")
				.replace("fi", "\u{fb01}")
				.replace('\u{df}', "SS")
				.replace('s', "\u{17f}")
				.replace('\u{3c2}', "\u{3c3}")
				.replace('i', "\u{131}"),
			Self::Longer => format!("{name}ignore"),
			Self::Shorter => {
				let mut short = name.to_owned();
				short.pop();
				if matches!(short.as_str(), "" | "." | "..") {
					name.to_owned()
				} else {
					short
				}
			},
		}
	}
}

fn spelling() -> impl Strategy<Value = Spelling> {
	prop_oneof![
		10 => Just(Spelling::Same),
		2 => Just(Spelling::Upper),
		1 => Just(Spelling::Lower),
		2 => any::<u8>().prop_map(Spelling::Mixed),
		1 => Just(Spelling::Composed),
		2 => Just(Spelling::Decomposed),
		1 => Just(Spelling::DecomposedUpper),
		2 => Just(Spelling::Odd),
		1 => Just(Spelling::Longer),
		1 => Just(Spelling::Shorter),
	]
}

/// A way to a place of the tree: from a planned entry some directories up, then
/// down by names that may be missing.
#[derive(Clone, Debug)]
struct Route {
	from:       Index,
	ups:        usize,
	tail:       Vec<&'static str>,
	/// Applied to the names in turn.
	spellings:  Vec<Spelling>,
	/// Whether the top directory is respelled as well.
	spell_root: bool,
}

impl Route {
	fn names(&self, places: &[Names]) -> Names {
		let mut names = self.from.get(places).clone();
		names.extend(iter::repeat_n("..".to_owned(), self.ups));
		names.extend(self.tail.iter().map(|name| (*name).to_owned()));
		for (at, (name, spelling)) in names
			.iter_mut()
			.zip(self.spellings.iter().cycle())
			.enumerate()
		{
			if name != ".." && (at > 0 || self.spell_root) {
				*name = spelling.apply(name);
			}
		}
		names
	}
}

fn route(ups: RangeInclusive<usize>, tail: RangeInclusive<usize>) -> impl Strategy<Value = Route> {
	(
		any::<Index>(),
		// Most ways up end outside the interesting part of the tree.
		prop_oneof![3 => Just(*ups.start()), 1 => ups],
		vec(select(NAMES.to_vec()), tail),
		vec(spelling(), 0..=4),
		proptest::bool::weighted(0.1),
	)
		.prop_map(|(from, ups, tail, spellings, spell_root)| Route {
			from,
			ups,
			tail,
			spellings,
			spell_root,
		})
}

#[derive(Clone, Debug)]
enum Kind {
	Directory,
	File,
	/// Links are made to entries that come later or never as well, so there are
	/// chains, loops and dangling links.
	Link {
		to:       Route,
		absolute: bool,
	},
}

#[derive(Clone, Debug)]
struct Node {
	parent:   Index,
	name:     &'static str,
	spelling: Spelling,
	kind:     Kind,
}

fn node() -> impl Strategy<Value = Node> {
	let kind = prop_oneof![
		4 => Just(Kind::Directory),
		2 => Just(Kind::File),
		4 => (route(0..=1, 0..=1), any::<bool>())
			.prop_map(|(to, absolute)| Kind::Link { to, absolute }),
	];
	(any::<Index>(), select(NAMES.to_vec()), spelling(), kind)
		.prop_map(|(parent, name, spelling, kind)| Node { parent, name, spelling, kind })
}

/// What stands before a name of a request and changes nothing, unless the name
/// is a link: `link/../link` leaves the directory the link leads to.
#[derive(Clone, Copy, Debug)]
enum Noise {
	None,
	Slash,
	Dot,
	Detour,
}

#[derive(Clone, Debug)]
struct Request {
	route:          Route,
	noise:          Vec<Noise>,
	trailing:       &'static str,
	/// Through `/System/Volumes/Data`, where macOS shows the same directories.
	by_data_volume: bool,
}

impl Request {
	fn path(&self, base: &Path, data_volume: Option<&Path>, places: &[Names]) -> PathBuf {
		let base = data_volume.filter(|_| self.by_data_volume).unwrap_or(base);
		let mut path = base.to_str().expect("the tree has a UTF-8 path").to_owned();
		let mut noise = self.noise.iter().cycle();
		for name in self.route.names(places) {
			path.push('/');
			match noise.next().unwrap_or(&Noise::None) {
				Noise::None => {},
				Noise::Slash => path.push('/'),
				Noise::Dot => path.push_str("./"),
				Noise::Detour if name == ".." => {},
				Noise::Detour => {
					path.push_str(&name);
					path.push_str("/../");
				},
			}
			path.push_str(&name);
		}
		path.push_str(self.trailing);
		PathBuf::from(path)
	}
}

fn request() -> impl Strategy<Value = Request> {
	let noise = prop_oneof![
		6 => Just(Noise::None),
		1 => Just(Noise::Slash),
		1 => Just(Noise::Dot),
		1 => Just(Noise::Detour),
	];
	(
		route(0..=2, 0..=3),
		vec(noise, 0..=4),
		prop_oneof![6 => Just(""), 1 => select(vec!["/", "//", "/."])],
		proptest::bool::weighted(0.1),
	)
		.prop_map(|(route, noise, trailing, by_data_volume)| Request {
			route,
			noise,
			trailing,
			by_data_volume,
		})
}

/// One tree, the rules over it and the requests.
#[derive(Clone, Debug)]
struct Case {
	repository: bool,
	nodes:      Vec<Node>,
	read_deny:  Vec<Route>,
	write_deny: Vec<Route>,
	protected:  Vec<Route>,
	/// Creates what a rule names and does not exist after the policy is built,
	/// under another spelling.
	later:      Option<(Index, Spelling)>,
	requests:   Vec<Request>,
}

fn case() -> impl Strategy<Value = Case> {
	(
		any::<bool>(),
		vec(node(), 0..=14),
		vec(route(0..=0, 0..=2), 0..=2),
		vec(route(0..=0, 0..=2), 0..=1),
		vec(route(0..=0, 0..=2), 0..=1),
		proptest::option::of((any::<Index>(), spelling())),
		vec(request(), 1..=16),
	)
		.prop_map(|(repository, nodes, read_deny, write_deny, protected, later, requests)| Case {
			repository,
			nodes,
			read_deny,
			write_deny,
			protected,
			later,
			requests,
		})
}

// ---------------------------------------------------------------------------
// Oracle

/// Device and inode.
type Id = (u64, u64);

fn id(path: &Path) -> Option<Id> {
	fs::symlink_metadata(path)
		.ok()
		.map(|entry| (entry.dev(), entry.ino()))
}

/// An entry: the names that lead to it and, for each that exists, its identity.
#[derive(Clone, Debug, Default)]
struct Entry {
	names: Vec<OsString>,
	ids:   Vec<Option<Id>>,
}

impl Entry {
	fn push(&mut self, name: &OsStr, id: Option<Id>) {
		self.names.push(name.to_os_string());
		self.ids.push(id);
	}

	fn pop(&mut self) {
		self.names.pop();
		self.ids.pop();
	}

	fn exists(&self) -> bool {
		self.ids.last().is_none_or(Option::is_some)
	}

	fn missing(&self) -> usize {
		self.ids.iter().filter(|id| id.is_none()).count()
	}

	/// This entry as seen from the directory `base`, if it lies there.
	fn below(&self, base: Id) -> Option<Self> {
		let at = self.ids.iter().position(|id| *id == Some(base))? + 1;
		Some(Self { names: self.names[at..].to_vec(), ids: self.ids[at..].to_vec() })
	}

	/// Whether `other` is this entry or lies under it. Entries that exist are
	/// told apart by identity, others by `same` names in one directory.
	fn covers(&self, other: &Self, same: impl Fn(&OsStr, &OsStr) -> bool) -> bool {
		self.names.len() <= other.names.len()
			&& (0..self.names.len()).all(|at| match (self.ids[at], other.ids[at]) {
				(Some(one), Some(other)) => one == other,
				_ => same(&self.names[at], &other.names[at]),
			})
	}
}

/// Why a path leads nowhere.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Nowhere {
	/// More links than any kernel follows.
	Loop,
	/// It leaves a missing entry by `..`, or enters a file.
	Broken,
}

/// Where the kernel gets on a path.
#[derive(Debug)]
struct Walk {
	/// The entry it opens, or creates when it is missing.
	end:    Entry,
	/// The physical path of `end`, in the names used on the way.
	path:   PathBuf,
	/// Every entry on the way.
	passed: Vec<Entry>,
	/// The links among them.
	links:  Vec<Entry>,
}

fn split(path: &OsStr) -> impl DoubleEndedIterator<Item = OsString> {
	path
		.as_bytes()
		.split(|byte| *byte == b'/')
		.filter(|name| !name.is_empty())
		.map(|name| OsStr::from_bytes(name).to_os_string())
}

/// Walks the absolute `path` as `open(2)` and `mkdir -p` do.
fn walk(path: &Path) -> Result<Walk, Nowhere> {
	let mut pending = split(path.as_os_str()).collect::<VecDeque<_>>();
	let mut end = Entry::default();
	let mut at = PathBuf::from("/");
	let mut in_directory = true;
	let mut passed = Vec::new();
	let mut links = Vec::new();
	while let Some(name) = pending.pop_front() {
		let missing = !end.exists();
		if name == "." || name == ".." {
			if missing || !in_directory {
				return Err(Nowhere::Broken);
			}
			if name == ".." {
				end.pop();
				at.pop();
			}
			continue;
		}
		if !missing && !in_directory {
			return Err(Nowhere::Broken);
		}
		at.push(&name);
		let entry = if missing {
			None
		} else {
			match fs::symlink_metadata(&at) {
				Ok(entry) => Some(entry),
				Err(error) if error.kind() == io::ErrorKind::NotFound => None,
				Err(_) => return Err(Nowhere::Broken),
			}
		};
		end.push(&name, entry.as_ref().map(|entry| (entry.dev(), entry.ino())));
		passed.push(end.clone());
		if entry.as_ref().is_some_and(fs::Metadata::is_symlink) {
			links.push(end.clone());
			if links.len() > 30 {
				return Err(Nowhere::Loop);
			}
			let target = fs::read_link(&at).expect("a link has a target");
			end.pop();
			at.pop();
			if target.is_absolute() {
				end = Entry::default();
				at = PathBuf::from("/");
			}
			for name in split(target.as_os_str()).rev() {
				pending.push_front(name);
			}
		} else {
			in_directory = entry.is_none_or(|entry| entry.is_dir());
		}
	}
	Ok(Walk { end, path: at, passed, links })
}

/// The link `path` itself names, with its physical path. `rm`, `mv` and `ln`
/// remove or replace that entry and not the one it leads to. With a slash after
/// it the name stands for what the link leads to:
/// `the_oracle_agrees_with_the_kernel` shows that no call changes the link
/// then.
fn named_link(path: &Path) -> Option<(Entry, PathBuf)> {
	let bytes = path.as_os_str().as_bytes();
	let start = bytes.iter().rposition(|byte| *byte == b'/')? + 1;
	let name = OsStr::from_bytes(&bytes[start..]);
	if name.is_empty() || name == "." || name == ".." {
		return None;
	}
	let parent = walk(Path::new(OsStr::from_bytes(&bytes[..start]))).ok()?;
	let link = parent.path.join(name);
	fs::symlink_metadata(&link)
		.is_ok_and(|entry| entry.is_symlink())
		.then(|| {
			let mut entry = parent.end;
			entry.push(name, id(&link));
			(entry, link)
		})
}

/// The entries a spelling names step by step: no link is followed at the end of
/// a step, and `..` takes back the name before it.
fn spelled(path: &Path) -> Entry {
	let mut entry = Entry::default();
	let mut at = PathBuf::from("/");
	for name in split(path.as_os_str()) {
		if name == ".." {
			at.pop();
			entry.pop();
		} else if name != "." {
			at.push(&name);
			entry.push(&name, id(&at));
		}
	}
	entry
}

/// The volume the trees lie on, asked what it takes for one name.
struct Volume {
	probe: TempDir,
	known: RefCell<FastHashMap<(OsString, OsString), bool>>,
}

impl Volume {
	fn new() -> Self {
		Self { probe: tempfile::tempdir().expect("probe directory"), known: RefCell::default() }
	}

	/// Whether `one` and `other` name one entry of a directory.
	fn same(&self, one: &OsStr, other: &OsStr) -> bool {
		if one == other {
			return true;
		}
		*self
			.known
			.borrow_mut()
			.entry((one.to_os_string(), other.to_os_string()))
			.or_insert_with(|| {
				let file = self.probe.path().join(one);
				fs::write(&file, "").expect("probe file");
				let found = self.probe.path().join(other).symlink_metadata().is_ok();
				fs::remove_file(&file).expect("remove the probe file");
				found
			})
	}

	/// [`Self::same`], or the one case in which a denial errs on the closed
	/// side: where nothing exists yet, macOS and Windows match names that
	/// differ only in case or normalization even on a volume that keeps them
	/// apart, and take the dotless `i` for `i`. Linux does so in a directory
	/// that folds case.
	fn same_or_closed(&self, one: &OsStr, other: &OsStr) -> bool {
		self.same(one, other)
			|| ((cfg!(any(target_os = "macos", windows)) || self.same("a".as_ref(), "A".as_ref()))
				&& letters(one) == letters(other))
	}
}

/// The letters of a name without case, normalization and dots of `i`.
fn letters(name: &OsStr) -> String {
	name
		.to_str()
		.expect("a generated name")
		.to_nfd()
		.to_uppercase()
		.to_lowercase()
		.replace('\u{3c2}', "\u{3c3}")
		.to_nfd()
}

/// A denied location: as it is spelled, and where it leads.
struct Rule {
	path:    PathBuf,
	spelled: Entry,
	end:     Entry,
}

/// A tree on disk with its policy, rules and requests.
struct World {
	_tree:       TempDir,
	base:        PathBuf,
	base_id:     Id,
	read_rules:  Vec<Rule>,
	write_rules: Vec<Rule>,
	settings:    SandboxSettings,
	policy:      FilePolicy,
	requests:    Vec<PathBuf>,
}

impl World {
	fn build(case: &Case) -> Self {
		let tree = tempfile::tempdir().expect("tree");
		let base = fs::canonicalize(tree.path()).expect("canonical tree");
		let base_id = id(&base).expect("tree identity");
		let work = base.join(WORK);
		fs::create_dir(&work).expect("writable root");
		fs::create_dir(base.join(AWAY)).expect("other directory");

		let repository = vec![WORK.to_owned(), ".git".to_owned()];
		let mut folders = vec![vec![WORK.to_owned()], vec![AWAY.to_owned()]];
		if case.repository {
			fs::create_dir(work.join(".git")).expect("repository");
			folders.push(repository.clone());
		}
		let mut places = vec![folders[0].clone(), folders[1].clone(), repository];
		let mut planned = Vec::new();
		for node in &case.nodes {
			let mut names = node.parent.get(&folders).clone();
			names.push(node.spelling.apply(node.name));
			if places.contains(&names) && (case.repository || names != places[2]) {
				continue;
			}
			if matches!(node.kind, Kind::Directory) {
				folders.push(names.clone());
			}
			places.push(names.clone());
			planned.push((names, &node.kind));
		}
		let mut links = Vec::new();
		for (names, kind) in planned {
			if matches!(kind, Kind::Link { .. }) {
				links.push(names.clone());
			}
			let path = base.join(names.join("/"));
			// A name the volume takes for one that exists stays what it is.
			let _taken = match kind {
				Kind::Directory => fs::create_dir(path),
				Kind::File => fs::File::create_new(path).map(drop),
				Kind::Link { to, absolute } => {
					let target = to.names(&places).join("/");
					if *absolute {
						symlink(base.join(target), path)
					} else {
						symlink("../".repeat(names.len() - 1) + &target, path)
					}
				},
			};
		}

		// A location that cannot be resolved makes the whole policy fail, which is
		// tested elsewhere. A location that contains the writable root is no
		// ordinary rule either.
		let ordinary = |path: &Path| {
			walk(path)
				.ok()
				.and_then(|walk| walk.end.below(base_id))
				.is_some_and(|end| !end.names.is_empty())
		};
		let carve_outs = CARVE_OUTS.map(|name| work.join(name));
		// One link can lead through another, so look again after each removal.
		while let Some(path) = carve_outs.iter().find(|path| !ordinary(path)) {
			fs::remove_file(path).expect("remove a link that is no ordinary rule");
		}
		let located = |routes: &[Route]| {
			routes
				.iter()
				.map(|route| route.names(&places))
				.filter(|names| ordinary(&base.join(names.join("/"))))
				.collect::<Vec<_>>()
		};
		let read_deny = located(&case.read_deny);
		let write_deny = located(&case.write_deny);
		let protected = located(&case.protected);
		let paths = |rules: &[Names]| {
			rules
				.iter()
				.map(|names| base.join(names.join("/")))
				.collect::<Vec<_>>()
		};
		let strings = |rules: &[Names]| {
			paths(rules)
				.iter()
				.map(|path| Str::from(path.to_str().expect("a UTF-8 path")))
				.collect::<Vec<_>>()
		};
		let settings = SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			read_mode: ReadMode::Host,
			read_deny: strings(&read_deny),
			write_deny: strings(&write_deny),
			protected_write_paths: paths(&protected),
			exclude_tmpdir: true,
			exclude_slash_tmp: true,
			..SandboxSettings::default()
		};
		let policy = policy_parts(&settings, &work, WriteMode::Scoped, None, None)
			.expect("policy")
			.file_policy;

		let read_paths = paths(&read_deny);
		let mut write_paths = paths(&write_deny);
		write_paths.extend(paths(&protected));
		write_paths.extend(carve_outs);
		if let Some((rule, spelling)) = &case.later {
			let rules = read_paths.iter().chain(&write_paths).collect::<Vec<_>>();
			create_missing(rule.get(&rules), *spelling);
		}
		let rules = |paths: Vec<PathBuf>| {
			paths
				.into_iter()
				.map(|path| Rule {
					spelled: spelled(&path).below(base_id).expect("a rule in the tree"),
					end: walk(&path)
						.expect("a rule that leads somewhere")
						.end
						.below(base_id)
						.expect("a rule that stays in the tree"),
					path,
				})
				.collect::<Vec<_>>()
		};

		// Rules and links are asked for more often than any other entry.
		let mut wanted = places;
		for _ in 0..3 {
			wanted.extend_from_slice(&links);
			for rules in [&read_deny, &write_deny, &protected] {
				wanted.extend_from_slice(rules);
			}
		}
		let data_volume =
			Path::new("/System/Volumes/Data").join(base.strip_prefix("/").expect("an absolute path"));
		let data_volume = (id(&data_volume) == Some(base_id)).then_some(data_volume);
		let requests = case
			.requests
			.iter()
			.map(|request| request.path(&base, data_volume.as_deref(), &wanted))
			.collect();
		Self {
			read_rules: rules(read_paths),
			write_rules: rules(write_paths),
			settings,
			policy,
			requests,
			base_id,
			base,
			_tree: tree,
		}
	}

	/// Names, for a failure, the rules and the tree that a case comes to.
	fn describe(&self, request: &Path) -> String {
		// Combining marks and other letters that do not show are written out.
		fn shown(path: &Path) -> String {
			path.to_string_lossy().escape_debug().to_string()
		}
		fn links(directory: &Path, found: &mut Vec<String>) {
			for entry in fs::read_dir(directory).expect("list").flatten() {
				let path = entry.path();
				match fs::read_link(&path) {
					Ok(target) => found.push(format!("{} -> {}", shown(&path), shown(&target))),
					Err(_) if path.is_dir() => {
						found.push(format!("{}/", shown(&path)));
						links(&path, found);
					},
					Err(_) => found.push(shown(&path)),
				}
			}
		}
		let mut entries = Vec::new();
		links(&self.base, &mut entries);
		entries.sort();
		let paths = |rules: &[Rule]| {
			rules
				.iter()
				.map(|rule| shown(&rule.path))
				.collect::<Vec<_>>()
				.join("\n  ")
		};
		format!(
			"request\n  {}\nread rules\n  {}\nwrite rules\n  {}\ntree\n  {}",
			shown(request),
			paths(&self.read_rules),
			paths(&self.write_rules),
			entries.join("\n  ")
		)
	}

	/// The path of `end` in the names stored on disk, read from the directories.
	fn stored(&self, end: &Entry) -> PathBuf {
		let mut path = self.base.clone();
		for (name, wanted) in end.names.iter().zip(&end.ids) {
			let stored = wanted.map(|wanted| {
				fs::read_dir(&path)
					.expect("list a directory")
					.map(|entry| entry.expect("directory entry").file_name())
					.find(|name| id(&path.join(name)) == Some(wanted))
					.expect("an entry of its directory")
			});
			path.push(stored.as_deref().unwrap_or(name));
		}
		path
	}

	/// Whether `path` is spelled exactly as something in the writable root.
	fn spelled_in_work(&self, path: &Path) -> bool {
		path.starts_with(self.base.join(WORK))
	}

	/// What the oracle knows of `request`, or `None` when no entry can be opened
	/// or created there.
	fn judge(&self, request: &Path, volume: &Volume) -> Option<Judgement> {
		let walk = walk(request).ok()?;
		let named = named_link(request);
		let below = |entry: &Entry| entry.below(self.base_id);
		let end = below(&walk.end);
		let same = |one: &OsStr, other: &OsStr| volume.same(one, other);
		let closed = |one: &OsStr, other: &OsStr| volume.same_or_closed(one, other);

		let inside = |rules: &[Rule], entry: &Option<Entry>| {
			entry.as_ref().is_some_and(|entry| {
				rules
					.iter()
					.any(|rule| rule.spelled.covers(entry, same) || rule.end.covers(entry, same))
			})
		};
		let perhaps_inside = |rules: &[Rule], entry: &Option<Entry>| {
			entry.as_ref().is_some_and(|entry| {
				rules
					.iter()
					.any(|rule| rule.spelled.covers(entry, closed) || rule.end.covers(entry, closed))
			})
		};
		let perhaps_above = |rules: &[Rule], entry: &Option<Entry>| {
			entry.as_ref().is_some_and(|entry| {
				rules
					.iter()
					.any(|rule| entry.covers(&rule.spelled, closed) || entry.covers(&rule.end, closed))
			})
		};

		let near_write_rule = |entry: &Option<Entry>| {
			perhaps_inside(&self.write_rules, entry) || perhaps_above(&self.write_rules, entry)
		};
		let collapsed = below(&spelled(request));
		let named_entry = named.as_ref().and_then(|(entry, _)| below(entry));
		let read_end_denied = inside(&self.read_rules, &end);
		Some(Judgement {
			read_denied: read_end_denied
				|| walk
					.links
					.iter()
					.any(|link| inside(&self.read_rules, &below(link))),
			read_near_rule: perhaps_inside(&self.read_rules, &collapsed)
				|| walk
					.passed
					.iter()
					.any(|entry| perhaps_inside(&self.read_rules, &below(entry))),
			read_end_denied,
			write_denied: inside(&self.write_rules, &end) || inside(&self.write_rules, &named_entry),
			write_near_rule: near_write_rule(&end) || near_write_rule(&named_entry),
			writable: self.spelled_in_work(&walk.path)
				&& named
					.as_ref()
					.is_none_or(|(_, path)| self.spelled_in_work(path)),
			names_link: named.is_some(),
			follows_link: !walk.links.is_empty(),
			missing: walk.end.missing(),
			end,
		})
	}
}

/// Creates the missing end of `rule` under another spelling.
fn create_missing(rule: &Path, spelling: Spelling) {
	let walk = walk(rule).expect("a rule that leads somewhere");
	let mut path = PathBuf::from("/");
	for (name, id) in walk.end.names.iter().zip(&walk.end.ids) {
		if id.is_some() {
			path.push(name);
		} else {
			path.push(spelling.apply(name.to_str().expect("a generated name")));
		}
	}
	if !walk.end.exists() {
		// On a volume that keeps names apart this can be another entry that exists.
		let _taken = fs::create_dir_all(path);
	}
}

#[derive(Debug)]
struct Judgement {
	/// Seen from the tree; `None` outside it.
	end:             Option<Entry>,
	missing:         usize,
	follows_link:    bool,
	names_link:      bool,
	/// The entry, or a link on the way to it, is a read-denied one.
	read_denied:     bool,
	read_end_denied: bool,
	/// A refusal is right or at least documented: the way there passes a denied
	/// directory, the spelling without its `..` lies in one, or
	/// [`Volume::same_or_closed`].
	read_near_rule:  bool,
	/// The entry, or the link the path itself names, is a protected one.
	write_denied:    bool,
	/// As `read_near_rule`; a directory above a protected entry counts too.
	write_near_rule: bool,
	/// The entry, and the link the path names, are spelled under the writable
	/// root.
	writable:        bool,
}

// ---------------------------------------------------------------------------
// Harness

/// Runs `property` over `strategy`. The report of a failure holds the seed and
/// the command that replays the run.
///
/// In proptest 1.11 the seed alone decides every case. `TestRunner::new` seeds
/// its generator from `Config::rng_seed`; the loop draws one seed per case from
/// it, and the generator is put back after the saved cases have run, so a
/// `proptest-regressions` file does not shift them.
/// `the_printed_seed_replays_the_failing_case` shows it.
fn attempt<S>(
	mut config: Config,
	name: &str,
	strategy: &S,
	property: impl Fn(S::Value) -> TestCaseResult,
) -> Result<(), String>
where
	S: Strategy,
	S::Value: Debug,
{
	let seed = match config.rng_seed {
		RngSeed::Fixed(seed) => seed,
		RngSeed::Random => rand::random(),
	};
	config.rng_seed = RngSeed::Fixed(seed);
	let cases = config.cases;
	let mut runner = TestRunner::new(config);
	runner.run(strategy, property).map_err(|error| {
		format!(
			"{error}\n{runner}\nTo replay this run (seed {seed}):\n  PROPTEST_RNG_SEED={seed} \
			 PROPTEST_CASES={cases} cargo nextest run -p omp-envd --lib -E \
			 'test(=exec_sandbox::path_property_tests::{name})'\nThe failing case is saved in \
			 crates/envd/proptest-regressions/exec_sandbox/path_property_tests.txt and runs first \
			 from now on; commit it with the fix."
		)
	})
}

/// [`attempt`] with the settings of the environment, for the test `name`.
fn check<S>(name: &'static str, strategy: &S, property: impl Fn(S::Value) -> TestCaseResult)
where
	S: Strategy,
	S::Value: Debug,
{
	// The default configuration holds what the `PROPTEST_*` variables say.
	let mut config =
		Config { source_file: Some(file!()), test_name: Some(name), ..Config::default() };
	if env::var_os("PROPTEST_CASES").is_none() {
		config.cases = CASES;
	}
	if let Err(report) = attempt(config, name, strategy, property) {
		panic!("{report}");
	}
}

/// Runs `property` for each request that can open or create an entry.
fn check_requests(
	name: &'static str,
	property: impl Fn(&World, &Path, &Judgement) -> TestCaseResult,
) {
	let volume = Volume::new();
	check(name, &case(), |case| check_case(&case, &volume, &property));
}

/// Runs `property` for each request of one case.
fn check_case(
	case: &Case,
	volume: &Volume,
	property: impl Fn(&World, &Path, &Judgement) -> TestCaseResult,
) -> TestCaseResult {
	let world = World::build(case);
	for request in &world.requests {
		// A builtin that changes an entry asks once more without the slashes.
		let trimmed = trimmed(request);
		for request in iter::once(request).chain((trimmed != *request).then_some(&trimmed)) {
			if let Some(judgement) = world.judge(request, volume) {
				property(&world, request, &judgement)?;
			}
		}
	}
	Ok(())
}

/// An index that picks `position` from a list of `length` entries.
fn index_of(position: usize, length: usize) -> Index {
	let mut runner = TestRunner::deterministic();
	iter::repeat_with(|| {
		any::<Index>()
			.new_tree(&mut runner)
			.expect("an index")
			.current()
	})
	.find(|index| index.index(length) == position)
	.expect("the iterator has no end")
}

/// `path` without the slashes at its end.
fn trimmed(path: &Path) -> PathBuf {
	let bytes = path.as_os_str().as_bytes();
	let end = bytes
		.iter()
		.rposition(|byte| *byte != b'/')
		.map_or(0, |at| at + 1);
	PathBuf::from(OsStr::from_bytes(&bytes[..end]))
}

// ---------------------------------------------------------------------------
// Properties

/// What the file system would open, create, remove or replace inside a denied
/// or protected location is refused, however the request is spelled.
#[test]
fn a_denied_entry_is_refused_under_every_spelling() {
	check_requests("a_denied_entry_is_refused_under_every_spelling", |world, request, judged| {
		if judged.read_denied {
			prop_assert!(
				world.policy.check_read(request).is_err(),
				"a denied entry is readable\n{}",
				world.describe(request)
			);
		}
		if judged.write_denied {
			prop_assert!(
				world.policy.check_write(request).is_err(),
				"a protected entry is writable\n{}",
				world.describe(request)
			);
		}
		Ok(())
	});
}

/// A rule refuses nothing but its own location, save for what
/// [`Judgement::read_near_rule`] and [`Judgement::write_near_rule`] name.
#[test]
fn an_entry_outside_every_rule_is_not_refused() {
	check_requests("an_entry_outside_every_rule_is_not_refused", |world, request, judged| {
		if !judged.read_denied && !judged.read_near_rule {
			let answer = world.policy.check_read(request);
			prop_assert!(
				answer.is_ok(),
				"a read outside every rule: {answer:?}\n{}",
				world.describe(request)
			);
		}
		if judged.writable && !judged.write_near_rule {
			let answer = world.policy.check_write(request);
			prop_assert!(
				answer.is_ok(),
				"a write outside every rule: {answer:?}\n{}",
				world.describe(request)
			);
		}
		Ok(())
	});
}

/// An admitted write lies in the writable root itself, and is spelled so once
/// its links are followed. Another spelling of the root admits nothing.
#[test]
fn another_spelling_never_widens_a_writable_root() {
	check_requests("another_spelling_never_widens_a_writable_root", |world, request, judged| {
		if world.policy.check_write(request).is_ok() {
			prop_assert!(
				judged.writable,
				"a write is admitted outside the root as spelled\n{}",
				world.describe(request)
			);
			let work = id(&world.base.join(WORK));
			prop_assert!(
				judged
					.end
					.as_ref()
					.is_some_and(|end| end.ids.first() == Some(&work)),
				"a write is admitted outside the root\n{}",
				world.describe(request)
			);
		}
		Ok(())
	});
}

/// A path gets the answer of the entry it leads to, spelled as on disk. Left
/// out is what is refused for the way it takes and not for where it ends.
#[test]
fn a_path_and_its_stored_spelling_get_one_answer() {
	check_requests("a_path_and_its_stored_spelling_get_one_answer", |world, request, judged| {
		let Some(end) = &judged.end else {
			return Ok(());
		};
		let stored = world.stored(end);
		if judged.read_end_denied || !(judged.read_denied || judged.read_near_rule) {
			prop_assert_eq!(
				world.policy.check_read(request).is_ok(),
				world.policy.check_read(&stored).is_ok(),
				"reads of the request and of {:?} differ\n{}",
				&stored,
				world.describe(request)
			);
		}
		if judged.writable && !judged.names_link {
			prop_assert_eq!(
				world.policy.check_write(request).is_ok(),
				world.policy.check_write(&stored).is_ok(),
				"writes to the request and to {:?} differ\n{}",
				&stored,
				world.describe(request)
			);
		}
		Ok(())
	});
}

/// The approval of a refused link admits what its prompt names and nothing
/// else: each entry that only the rerun may change is one of those.
#[test]
fn an_approved_link_admits_only_the_entries_it_names() {
	check_requests("an_approved_link_admits_only_the_entries_it_names", |world, request, _| {
		let Err(denied) = world.policy.check_write(request) else {
			return Ok(());
		};
		let Ok(scope) = world
			.policy
			.approval(&denied.path, ApprovedPathAccess::Write)
		else {
			return Ok(());
		};
		if scope.link.is_none() {
			return Ok(());
		}
		let rerun = policy_parts_with_approved_scope(
			&world.settings,
			&world.base.join(WORK),
			WriteMode::Scoped,
			NetworkMode::Disabled,
			None,
			None,
			Some(&scope),
		)
		.expect("policy of the rerun")
		.file_policy;
		let label = scope.label();
		prop_assert!(
			rerun.check_write(&denied.path).is_ok(),
			"{label} is of no use\n{}",
			world.describe(request)
		);
		let mut others = world.requests.clone();
		for entry in scope.entries() {
			prop_assert!(label.contains(&entry.display().to_string()), "{label} hides {entry:?}");
			others.push(entry.join("below"));
			others.push(entry.with_file_name("beside"));
		}
		for other in &others {
			if world.policy.check_write(other).is_ok() || rerun.check_write(other).is_err() {
				continue;
			}
			// The policy collapses `missing/..`, where the kernel finds nothing.
			let Ok(Walk { path: end, .. }) = walk(other) else {
				continue;
			};
			let link = named_link(other).map(|(_, link)| link);
			for changed in iter::once(end).chain(link) {
				prop_assert!(
					scope.entries().any(|entry| entry == changed)
						|| world.policy.write_admitted_at(&changed),
					"{label} admits {changed:?} by {other:?}\n{}",
					world.describe(request)
				);
			}
		}
		Ok(())
	});
}

// ---------------------------------------------------------------------------
// The tests of the tests

/// The oracle walks a path to the entry that the kernel opens or creates.
#[test]
fn the_oracle_agrees_with_the_kernel() {
	check("the_oracle_agrees_with_the_kernel", &case(), |case| {
		let world = World::build(&case);
		for request in &world.requests {
			let found = fs::metadata(request);
			let slash = request.as_os_str().as_bytes().ends_with(b"/");
			match walk(request) {
				Err(Nowhere::Loop) => {},
				Err(Nowhere::Broken) => {
					prop_assert!(found.is_err(), "the kernel opens it\n{}", world.describe(request));
				},
				// The kernel wants a directory before a slash; the policy does not care.
				Ok(walk) if slash && !walk.path.is_dir() => {},
				Ok(walk) if walk.end.exists() => {
					let found = found.ok().map(|entry| (entry.dev(), entry.ino()));
					// The root has no name, so the walk holds no identity of it.
					let expected = walk
						.end
						.ids
						.last()
						.map_or_else(|| id(Path::new("/")), |id| *id);
					prop_assert_eq!(found, expected, "{}", world.describe(request));
				},
				Ok(walk) => {
					prop_assert!(found.is_err(), "it exists\n{}", world.describe(request));
					if walk.end.below(world.base_id).is_none() {
						continue;
					}
					let created = fs::OpenOptions::new()
						.write(true)
						.create(true)
						.truncate(false)
						.open(request);
					if walk.end.missing() == 1 {
						let created = created.and_then(|file| file.metadata());
						let created = created.ok().map(|entry| (entry.dev(), entry.ino()));
						prop_assert!(created.is_some(), "not created\n{}", world.describe(request));
						prop_assert_eq!(created, id(&walk.path), "{}", world.describe(request));
						fs::remove_file(&walk.path).expect("remove the created file");
					} else {
						prop_assert!(created.is_err(), "created\n{}", world.describe(request));
					}
				},
			}
		}
		// Last, because this changes the tree: with a slash or `/.` after its name
		// a link stays, whatever is done.
		for request in &world.requests {
			let Some((_, link)) = named_link(&trimmed(request)) else {
				continue;
			};
			let target = fs::read_link(&link).expect("a link has a target");
			for end in ["/", "/."] {
				let mut behind = link.clone().into_os_string();
				behind.push(end);
				let behind = PathBuf::from(behind);
				let spare = world.base.join("spare");
				fs::write(&spare, "").expect("spare file");
				let _refused = fs::remove_file(&behind);
				let _refused = fs::rename(&spare, &behind);
				let _refused = fs::hard_link(&spare, &behind);
				let _refused = symlink(&spare, &behind);
				prop_assert!(
					fs::read_link(&link).is_ok_and(|now| now == target),
					"{behind:?} changed the link\n{}",
					world.describe(request)
				);
			}
		}
		Ok(())
	});
}

/// Hard links. Every rule names a path, so two things hold for a denied file:
///
/// - By its own name it is refused for reading or writing, whichever the rule
///   denies, however many names it has. `ln` and `cp -l` ask for both on their
///   source, so no new name can be made from it.
/// - Another name that exists already is judged by itself and admitted. That is
///   the known gap `hard_link_tests` describes; it is only counted here, so
///   that closing it fails this test and not a case by chance.
///
/// The oracle knows the file by device and inode and the rule by the names the
/// volume takes for one.
#[test]
fn a_denied_file_gets_no_other_name() {
	let name = "a_denied_file_gets_no_other_name";
	let volume = Volume::new();
	let reached = RefCell::new(FastHashMap::<&str, usize>::default());
	let count =
		|kind, seen: bool| *reached.borrow_mut().entry(kind).or_default() += usize::from(seen);
	check(name, &(case(), vec((any::<Index>(), spelling()), 1..=4)), |(case, picks)| {
		let world = World::build(&case);
		let work = world.base.join(WORK);
		// Where each rule leads, before a file is put in the way of another rule.
		let end = |rule: &Rule| walk(&rule.path).expect("a rule that leads somewhere").path;
		let rules = world
			.read_rules
			.iter()
			.map(|rule| (end(rule), true))
			.chain(world.write_rules.iter().map(|rule| (end(rule), false)))
			.collect::<Vec<_>>();
		let below = |path: &Path, end: &Path| {
			let (path, end) = (split(path.as_os_str()), split(end.as_os_str()));
			let (path, end) = (path.collect::<Vec<_>>(), end.collect::<Vec<_>>());
			end.len() <= path.len()
				&& end
					.iter()
					.zip(&path)
					.all(|(one, other)| volume.same(one, other))
		};
		for (at, (pick, spelling)) in picks.iter().enumerate() {
			let (end, reads) = pick.get(&rules);
			let reads = *reads;
			// A file at the denied location, or in it when that is a directory.
			let file = if end.is_dir() {
				end.join("held")
			} else {
				end.clone()
			};
			let parent = file.parent().expect("a directory");
			if fs::create_dir_all(parent).is_err() || (!file.exists() && fs::write(&file, "").is_err())
			{
				continue;
			}
			let alias = work.join(format!("alias-{at}"));
			fs::hard_link(&file, &alias).expect("another name, made from outside");
			prop_assert_eq!(id(&file), id(&alias), "two names of one file");

			let own = file
				.file_name()
				.and_then(OsStr::to_str)
				.expect("a UTF-8 name");
			let respelled = file.with_file_name(spelling.apply(own));
			for file in [&file, &respelled] {
				if !below(file, end) || id(file) != id(&alias) {
					continue;
				}
				let admitted = if reads {
					world.policy.check_read(file).is_ok()
				} else {
					world.policy.check_write(file).is_ok()
				};
				prop_assert!(!admitted, "a denied file is open to `ln`\n{}", world.describe(file));
				count("a read-denied file with two names", reads);
				count("a write-denied file with two names", !reads);
			}
			if rules.iter().all(|(end, _)| !below(&alias, end)) {
				count("another name that is read", reads && world.policy.check_read(&alias).is_ok());
				count(
					"another name that is written",
					!reads && world.policy.check_write(&alias).is_ok(),
				);
			}
		}
		Ok(())
	});
	let reached = reached.into_inner();
	println!("{reached:#?}");
	assert!(reached.values().all(|count| *count > 0), "never reached: {reached:?}");
}

/// A rename takes nothing out of a rule that goes by name. The entry a request
/// names is really renamed when the policy admits it, and the oracle, which
/// knows the denied entries by device and inode, looks for them under the new
/// name. The other way round, what may be written and carries none may move.
#[test]
fn a_rename_carries_no_denied_entry() {
	/// The places of the case below: the two top directories, `.git`, the
	/// directory and its file.
	const PLACES: usize = 5;
	/// A request to rename a directory of the writable root that holds a file.
	/// `deny` adds a rule for that file.
	fn directory_with_a_file(deny: impl FnOnce(&mut Case, Route)) -> Case {
		let below_work = |tail| Route {
			from: index_of(0, PLACES),
			ups: 0,
			tail,
			spellings: Vec::new(),
			spell_root: false,
		};
		let node = |parent, name, kind| Node { parent, name, spelling: Spelling::Same, kind };
		let mut case = Case {
			repository: false,
			nodes:      vec![
				node(index_of(0, 2), "kilo", Kind::Directory),
				node(index_of(2, 3), "hooks", Kind::File),
			],
			read_deny:  Vec::new(),
			write_deny: Vec::new(),
			protected:  Vec::new(),
			later:      None,
			requests:   vec![Request {
				route:          below_work(vec!["kilo"]),
				noise:          Vec::new(),
				trailing:       "",
				by_data_volume: false,
			}],
		};
		deny(&mut case, below_work(vec!["kilo", "hooks"]));
		case
	}
	fn below(path: &Path, found: &mut Vec<Id>) {
		found.extend(id(path));
		if fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir()) {
			for entry in fs::read_dir(path).expect("list") {
				below(&entry.expect("entry").path(), found);
			}
		}
	}
	fn denied(rules: &[Rule]) -> Vec<Id> {
		let mut found = Vec::new();
		for rule in rules {
			// A file put in the way of a rule leaves it without an end.
			if let Ok(end) = walk(&rule.path) {
				below(&end.path, &mut found);
			}
		}
		found
	}
	let reached = RefCell::new(FastHashMap::<&str, usize>::default());
	let count =
		|kind, seen: bool| *reached.borrow_mut().entry(kind).or_default() += usize::from(seen);
	let property = |world: &World, request: &Path, _: &Judgement| {
		let entry = match named_link(request) {
			Some((_, link)) => link,
			None => match walk(request) {
				Ok(walk) if walk.end.exists() => walk.path,
				_ => return Ok(()),
			},
		};
		if !entry.starts_with(&world.base) || entry == world.base {
			return Ok(());
		}
		let mut carried = Vec::new();
		below(&entry, &mut carried);
		let carries = |denied: Vec<Id>| denied.iter().any(|id| carried.contains(id));
		// A rule that names a link finds nothing without it. The rule can spell the
		// way to the link in another case, so the link too is known by its identity.
		let by_link = world.read_rules.iter().any(|rule| {
			named_link(&rule.path)
				.and_then(|(link, _)| link.ids.last().copied().flatten())
				.is_some_and(|id| carried.contains(&id))
		});
		let unreadable = by_link || carries(denied(&world.read_rules));
		let protected = carries(denied(&world.write_rules));
		let writable = world.policy.check_write(request).is_ok();
		let movable = writable && world.policy.check_move(request).is_ok();
		prop_assert!(
			!(movable && (unreadable || protected)),
			"a rename takes a denied entry along\n{}",
			world.describe(request)
		);
		prop_assert!(
			!writable || movable || unreadable,
			"a rename that carries no denied entry is refused\n{}",
			world.describe(request)
		);
		if movable {
			let moved = world.base.join(WORK).join("moved");
			// The writable root itself is not moved into itself.
			if fs::rename(&entry, &moved).is_ok() {
				let mut arrived = Vec::new();
				below(&moved, &mut arrived);
				fs::rename(&moved, &entry).expect("move it back");
				prop_assert_eq!(arrived, carried, "the rename moved something else");
				count("a rename that is admitted", true);
			}
		}
		count("a writable entry that must not be read", writable && unreadable);
		count("a protected entry", protected);
		Ok(())
	};
	// The random cases can miss a kind, so each has a fixed case that must reach
	// it.
	let volume = Volume::new();
	for (kind, case) in [
		("a rename that is admitted", directory_with_a_file(|_, _| {})),
		(
			"a writable entry that must not be read",
			directory_with_a_file(|case, file| case.read_deny.push(file)),
		),
		("a protected entry", directory_with_a_file(|case, file| case.write_deny.push(file))),
	] {
		let before = reached.borrow().get(kind).copied().unwrap_or_default();
		check_case(&case, &volume, &property).unwrap_or_else(|error| panic!("{kind}: {error}"));
		assert_eq!(reached.borrow()[kind], before + 1, "the fixed case for {kind}");
	}
	check_requests("a_rename_carries_no_denied_entry", property);
	let reached = reached.into_inner();
	println!("{reached:#?}");
	assert!(
		reached.len() == 3 && reached.values().all(|count| *count > 0),
		"never reached: {reached:?}"
	);
}

/// The properties are not empty: the cases reach each kind of request that they
/// judge. The seed is fixed, so this cannot fail by chance.
#[test]
fn the_cases_reach_every_kind_of_request() {
	let volume = Volume::new();
	let folds = volume.same(OsStr::new("a"), OsStr::new("A"));
	let counts = RefCell::new(FastHashMap::<&str, usize>::default());
	let config = Config {
		cases: CASES,
		failure_persistence: None,
		rng_seed: RngSeed::Fixed(1),
		..Config::default()
	};
	attempt(config, "the_cases_reach_every_kind_of_request", &case(), |case| {
		let world = World::build(&case);
		for request in &world.requests {
			let Some(judged) = world.judge(request, &volume) else {
				continue;
			};
			let literal = |rules: &[Rule]| rules.iter().any(|rule| request.starts_with(&rule.path));
			let read_respelled = judged.read_end_denied && !literal(&world.read_rules);
			let write_respelled = judged.write_denied && !literal(&world.write_rules);
			let names = spelled(request)
				.below(world.base_id)
				.map_or_else(Vec::new, |entry| entry.names);
			let write_by_letters = judged.write_denied
				&& !judged.follows_link
				&& !world.write_rules.iter().any(|rule| {
					names.starts_with(&rule.spelled.names) || names.starts_with(&rule.end.names)
				});
			for (kind, reached) in [
				("a read denied under another spelling", read_respelled),
				("a read denied through a link", read_respelled && judged.follows_link),
				("a denied read of a missing entry", judged.read_denied && judged.missing > 0),
				("a denied read below a missing entry", judged.read_denied && judged.missing > 1),
				("a write denied under another spelling", write_respelled),
				("a write denied through a link", write_respelled && judged.follows_link),
				("a denied write to a missing entry", judged.write_denied && judged.missing > 0),
				("a denied write to a link", judged.write_denied && judged.names_link),
				("an admitted read", !judged.read_denied && !judged.read_near_rule),
				("an admitted write", judged.writable && !judged.write_near_rule),
				(
					"a denial by case or normalization alone",
					// Only a volume that folds names has these.
					!folds || write_by_letters,
				),
			] {
				*counts.borrow_mut().entry(kind).or_default() += usize::from(reached);
			}
		}
		Ok(())
	})
	.expect("counting fails no case");
	let counts = counts.into_inner();
	println!("{counts:#?}");
	let rare = counts
		.iter()
		.filter(|(_, count)| **count < 5)
		.collect::<Vec<_>>();
	assert!(rare.is_empty(), "hardly reached: {rare:?}");
}

/// The seed in the report of a failure, read as proptest reads the variable,
/// runs the same cases again up to the same failure and the same shrunk case.
#[test]
fn the_printed_seed_replays_the_failing_case() {
	let run = |seed| {
		let tried = RefCell::new(Vec::new());
		let config =
			Config { cases: 200, failure_persistence: None, rng_seed: seed, ..Config::default() };
		let report = attempt(config, "any", &case(), |case| {
			tried.borrow_mut().push(format!("{case:?}"));
			prop_assert!(case.nodes.len() < 12, "many nodes");
			Ok(())
		})
		.expect_err("some case has many nodes");
		(report, tried.into_inner())
	};
	let first = run(RngSeed::Random);
	let printed = first
		.0
		.split_once("PROPTEST_RNG_SEED=")
		.and_then(|(_, rest)| rest.split_once(' '))
		.expect("the report holds the variable")
		.0;
	let seed = printed
		.parse::<RngSeed>()
		.expect("proptest accepts the seed");
	assert_eq!(run(seed), first);
	let RngSeed::Fixed(seed) = seed else {
		panic!("the printed seed is a number");
	};
	assert_ne!(run(RngSeed::Fixed(seed ^ 1)).1[0], first.1[0], "the seed decides the cases");
}
