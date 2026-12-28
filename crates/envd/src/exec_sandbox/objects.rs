//! Denied files told by device and inode.
//!
//! A rule names a path, and a file can have several. Most have one: then no
//! other name leads to it, and nothing here costs more than a look at the link
//! count. The other names of a denied file are searched for, and get a rule of
//! their own in the kernel policy of commands ([`Registry`]). What the shell
//! opens itself is told by the file that was opened ([`Linked`]).
//!
//! This does not cover hard links fully. An external program still uses a
//! denied file through a name outside the places that are searched, through one
//! that is made while the program runs, and through what a search missed. Every
//! search that missed something says so in the log and in [`Names::note`].

use std::{
	fs, io,
	os::unix::fs::MetadataExt as _,
	path::{Path, PathBuf},
	sync::{Arc, LazyLock},
	thread,
	time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use omp_core::{FastHashMap, Str, StrMut, sf};
use parking_lot::{Condvar, Mutex};

/// Device and inode.
type Id = (u64, u64);

/// How many other names get a rule in the kernel policy. Each is a mount under
/// Bubblewrap, and the cost for every program grows faster than their number:
/// 9 ms with none, 47 ms with 256, 143 ms with 512.
const MOST_ALIASES: usize = 256;

/// How long the paths of these names may be together. They go into the command
/// line of the launcher, several times each, which holds 1 MiB on macOS and
/// 2 MiB on Linux with the environment and the command's own arguments.
const MOST_ALIAS_BYTES: usize = 128 * 1024;

/// How many denied files and directories are looked at before each command. A
/// look costs about a microsecond on Linux and a few on macOS.
const MOST_WATCHED: usize = 20_000;

/// How long a command waits for a search. The search goes on after that.
const LONGEST_WAIT: Duration = Duration::from_secs(2);

/// How far the clock of a file system may lag behind the clock: it advances
/// with the timer interrupt.
const CLOCK_LAG: Duration = Duration::from_millis(100);

/// What the rules refuse for a file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Denied {
	pub(super) read:  bool,
	pub(super) write: bool,
}

/// Another name of a denied file, which no rule covers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Alias {
	pub(super) path:   PathBuf,
	pub(super) denied: Denied,
	id:                Id,
}

impl Alias {
	fn stands(&self) -> bool {
		fs::symlink_metadata(&self.path).is_ok_and(|file| id(&file) == self.id)
	}
}

struct Object {
	/// A name that a rule covers.
	path:    PathBuf,
	links:   Links,
	denied:  Denied,
	/// The names that lie under no rule.
	unknown: u64,
}

/// The state of a file that tells whether its names changed.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Links {
	id:      Id,
	number:  u64,
	/// A renamed name changes this and not the number.
	changed: (i64, i64),
}

impl Links {
	fn of(file: &fs::Metadata) -> Self {
		Self { id: id(file), number: file.nlink(), changed: (file.ctime(), file.ctime_nsec()) }
	}
}

/// The denied files that have several names, as of one moment.
pub(super) struct Linked {
	taken:       SystemTime,
	objects:     FastHashMap<Id, Object>,
	files:       Vec<(PathBuf, Links)>,
	/// Each with the time of its last change, or `None` when that is too close
	/// to [`Self::taken`] to tell a later one.
	directories: Vec<(PathBuf, Option<SystemTime>)>,
	missing:     Vec<PathBuf>,
	unreadable:  Vec<PathBuf>,
	/// Where [`MOST_WATCHED`] was reached.
	crowded:     Option<PathBuf>,
}

impl Linked {
	/// Looks through everything the rules deny.
	pub(super) fn find(read_denied: &[PathBuf], write_denied: &[PathBuf]) -> Self {
		let mut found = Self {
			taken:       SystemTime::now(),
			objects:     FastHashMap::default(),
			files:       Vec::new(),
			directories: Vec::new(),
			missing:     Vec::new(),
			unreadable:  Vec::new(),
			crowded:     None,
		};
		let under = |path: &Path, rules: &[PathBuf]| rules.iter().any(|rule| path.starts_with(rule));
		let skip = |directory: &Path| is_object_store(directory) && !under(directory, read_denied);
		for root in outermost(read_denied.iter().chain(write_denied)) {
			walk(root, &skip, &mut |entry| {
				found.add(entry, |path| Denied {
					read:  under(path, read_denied),
					write: under(path, write_denied),
				});
				true
			});
		}
		found
	}

	fn add(&mut self, entry: Entry<'_>, denied: impl Fn(&Path) -> Denied) {
		let crowded = self.files.len() + self.directories.len() >= MOST_WATCHED;
		match entry {
			Entry::File(path, file) => {
				if crowded {
					self.crowded.get_or_insert_with(|| path.to_path_buf());
				} else {
					self.files.push((path.to_path_buf(), Links::of(file)));
				}
				if file.nlink() < 2 {
					return;
				}
				let object = self.objects.entry(id(file)).or_insert_with(|| Object {
					path:    path.to_path_buf(),
					links:   Links::of(file),
					denied:  Denied::default(),
					unknown: file.nlink(),
				});
				let denied = denied(path);
				object.denied.read |= denied.read;
				object.denied.write |= denied.write;
				object.unknown = object.unknown.saturating_sub(1);
			},
			Entry::Directory(path) => {
				if crowded {
					self.crowded.get_or_insert_with(|| path.to_path_buf());
				} else {
					let modified = modified(path).filter(|time| {
						time
							.checked_add(CLOCK_LAG)
							.is_some_and(|time| time < self.taken)
					});
					self.directories.push((path.to_path_buf(), modified));
				}
			},
			Entry::Missing(path) => self.missing.push(path.to_path_buf()),
			Entry::Unreadable(path) => self.unreadable.push(path.to_path_buf()),
		}
	}

	/// Whether `file` has the names it had when this was found: a new or a lost
	/// one changes its status.
	pub(super) fn knows(&self, file: &fs::Metadata) -> bool {
		let (Ok(seconds), Ok(nanoseconds)) =
			(u64::try_from(file.ctime()), u32::try_from(file.ctime_nsec()))
		else {
			return false;
		};
		UNIX_EPOCH
			.checked_add(Duration::new(seconds, nanoseconds) + CLOCK_LAG)
			.is_some_and(|changed| changed < self.taken)
	}

	pub(super) fn denied(&self, file: &fs::Metadata) -> Option<Denied> {
		self.objects.get(&id(file)).map(|object| object.denied)
	}

	/// Names the files that have names no rule covers.
	fn wanted_note(&self) -> Option<Str> {
		let mut wanted = Missing::default();
		for object in self.objects.values().filter(|object| object.unknown > 0) {
			wanted.add(&object.path, object.unknown);
		}
		let mut said = Vec::new();
		wanted.say(&mut said, "not found yet");
		(!said.is_empty()).then(|| join(&said))
	}

	/// Whether a denied file got or lost a name, or a file was added to a denied
	/// place, since this was found.
	fn is_stale(&self) -> bool {
		self.files.iter().any(|(path, links)| {
			fs::symlink_metadata(path).map_or(links.number > 1, |file| {
				let now = Links::of(&file);
				// A file with one name is written, and replaced, all the time.
				(now.number > 1 || links.number > 1) && now != *links
			})
		}) || self
			.directories
			.iter()
			.any(|(path, time)| time.is_none() || modified(path) != *time)
			|| self
				.missing
				.iter()
				.any(|path| fs::symlink_metadata(path).is_ok())
	}
}

/// What a policy denies, and where other names of that are searched for.
#[derive(Clone, Eq, PartialEq)]
struct Rules {
	read:   Vec<PathBuf>,
	write:  Vec<PathBuf>,
	search: Vec<PathBuf>,
}

/// The other names of what one set of rules denies, kept up to date for all
/// policies with these rules.
pub(super) struct Registry {
	rules: Rules,
	wait:  Duration,
	state: Mutex<State>,
	done:  Condvar,
}

#[derive(Default)]
struct State {
	index:      Option<Linked>,
	found:      Found,
	/// The files whose names a running search looks for.
	wanted:     Option<Str>,
	/// The found names that get a rule.
	aliases:    Arc<[Alias]>,
	note:       Option<Str>,
	searching:  bool,
	/// Counts the changes of the names and of the note.
	generation: u64,
}

/// What a search through the workspace found, and for which files.
#[derive(Clone, Default)]
struct Found {
	/// The linked files with the number of their unknown names.
	wanted:     Vec<(Links, u64)>,
	aliases:    Vec<Alias>,
	unreadable: Vec<PathBuf>,
}

/// The other names that are known at one moment.
#[derive(Clone)]
pub(super) struct Names {
	registry:           Arc<Registry>,
	generation:         u64,
	pub(super) aliases: Arc<[Alias]>,
	/// What the search missed, for the user and the model.
	pub(super) note:    Option<Str>,
}

impl Names {
	/// Whether nothing changed since; looks at the denied files, and searches
	/// when one got or lost a name.
	pub(super) fn are_current(&self) -> bool {
		self.registry.names().generation == self.generation
	}
}

/// The other names of what `read` and `write` deny, as far as they lie under
/// `search`. Waits up to [`LONGEST_WAIT`] for a search.
pub(super) fn names(read: &[PathBuf], write: &[PathBuf], search: &[&Path]) -> Names {
	/// The rules of a few projects, the last used one at the end.
	static SHARED: LazyLock<Mutex<Vec<Arc<Registry>>>> = LazyLock::new(Mutex::default);
	const KEPT: usize = 8;

	let rules = Rules {
		read:   read.to_vec(),
		write:  write.to_vec(),
		search: search.iter().map(|path| path.to_path_buf()).collect(),
	};
	let registry = {
		let mut shared = SHARED.lock();
		let known = shared.iter().position(|registry| registry.rules == rules);
		let registry = known.map_or_else(
			|| Arc::new(Registry::new(rules, LONGEST_WAIT)),
			|index| shared.remove(index),
		);
		if shared.len() >= KEPT {
			shared.remove(0);
		}
		shared.push(Arc::clone(&registry));
		registry
	};
	registry.names()
}

/// Whether a name of what `denied` covers lies under `scope`, outside these
/// rules. Also `true` when that cannot be told in [`LONGEST_WAIT`].
pub(super) fn has_name_under(denied: &[PathBuf], scope: &Path) -> bool {
	let index = Linked::find(&[], denied);
	if index.objects.values().all(|object| object.unknown == 0) {
		return false;
	}
	let Ok(scope) = fs::canonicalize(scope) else {
		return false;
	};
	let end = Instant::now() + LONGEST_WAIT;
	let ruled = |path: &Path| denied.iter().any(|rule| path.starts_with(rule));
	let mut found = false;
	walk(&scope, &ruled, &mut |entry| {
		found = match entry {
			Entry::File(path, file) => {
				file.nlink() > 1 && index.denied(file).is_some() && !ruled(path)
			},
			Entry::Directory(_) if Instant::now() > end => {
				tracing::warn!(
					"sandbox: no approval is offered for {}: the search for other names of protected \
					 files in it takes longer than {LONGEST_WAIT:?}",
					scope.display()
				);
				true
			},
			_ => false,
		};
		!found
	});
	found
}

impl Registry {
	fn new(rules: Rules, wait: Duration) -> Self {
		Self { rules, wait, state: Mutex::default(), done: Condvar::new() }
	}

	fn names(self: &Arc<Self>) -> Names {
		let mut state = self.state.lock();
		if !state.searching && state.is_stale() {
			state.searching = true;
			let registry = Arc::clone(self);
			let started = thread::Builder::new()
				.name("denied-names".to_owned())
				.spawn(move || registry.search());
			if started.is_err() {
				drop(state);
				self.search();
				state = self.state.lock();
			}
			let end = Instant::now() + self.wait;
			while state.searching && !self.done.wait_until(&mut state, end).timed_out() {}
			if state.searching {
				state.give_up(self.wait);
			}
		}
		Names {
			registry:   Arc::clone(self),
			generation: state.generation,
			aliases:    Arc::clone(&state.aliases),
			note:       state.note.clone(),
		}
	}

	fn search(&self) {
		let index = Linked::find(&self.rules.read, &self.rules.write);
		let known = {
			let mut state = self.state.lock();
			state.wanted = index.wanted_note();
			state.found.clone()
		};
		let mut missed = Missed::default();
		let found = self.find_aliases(&index, known, &mut missed);
		missed.unreadable.extend(index.unreadable.iter().cloned());
		let mut aliases = found.aliases.clone();
		aliases.sort_by(|one, other| {
			// What must not be read goes first.
			(!one.denied.read, &one.path).cmp(&(!other.denied.read, &other.path))
		});
		let mut bytes = 0;
		let covered = aliases
			.iter()
			.take(MOST_ALIASES)
			.take_while(|alias| {
				bytes += alias.path.as_os_str().len();
				bytes <= MOST_ALIAS_BYTES
			})
			.count();
		for alias in aliases.drain(covered..) {
			if let Some(object) = index.objects.get(&alias.id) {
				missed.beyond.add(&object.path, 1);
			}
		}
		missed.crowded.clone_from(&index.crowded);

		let mut state = self.state.lock();
		if *state.aliases != *aliases {
			state.aliases = aliases.into();
			state.generation += 1;
		}
		state.tell(missed.note());
		state.found = found;
		state.wanted = None;
		state.index = Some(index);
		state.searching = false;
		self.done.notify_all();
	}

	/// Searches for the names that no rule covers.
	fn find_aliases(&self, index: &Linked, known: Found, missed: &mut Missed) -> Found {
		let mut unknown = FastHashMap::default();
		let mut wanted = Vec::new();
		for (id, object) in &index.objects {
			if object.unknown > 0 {
				unknown.insert(*id, object.unknown);
				wanted.push((object.links, object.unknown));
			}
		}
		wanted.sort_by_key(|(links, _)| links.id);
		// Without a change to these files a search finds what the last one did.
		let mut found = if wanted == known.wanted && known.aliases.iter().all(Alias::stands) {
			known
		} else {
			self.walk_for(wanted, &index.objects)
		};
		for alias in &mut found.aliases {
			if let Some(object) = index.objects.get(&alias.id) {
				alias.denied = object.denied;
			}
			if let Some(names) = unknown.get_mut(&alias.id) {
				*names = names.saturating_sub(1);
			}
		}
		for (id, names) in unknown {
			if names > 0
				&& let Some(object) = index.objects.get(&id)
			{
				missed.not_found.add(&object.path, names);
			}
		}
		missed.unreadable.extend(found.unreadable.iter().cloned());
		found
	}

	/// Walks the searched places until every name of the files in `wanted` is
	/// found.
	fn walk_for(&self, wanted: Vec<(Links, u64)>, objects: &FastHashMap<Id, Object>) -> Found {
		let mut left = wanted.iter().map(|(_, names)| names).sum::<u64>();
		let mut found = Found { wanted, ..Found::default() };
		if left == 0 {
			return found;
		}
		let ruled = |path: &Path| {
			[&self.rules.read, &self.rules.write]
				.iter()
				.any(|rules| rules.iter().any(|rule| path.starts_with(rule)))
		};
		let search = self
			.rules
			.search
			.iter()
			.filter_map(|root| fs::canonicalize(root).ok())
			.collect::<Vec<_>>();
		for root in outermost(&search) {
			walk(root, &ruled, &mut |entry| {
				match entry {
					Entry::File(path, file) if file.nlink() > 1 && !ruled(path) => {
						let id = id(file);
						if let Some(object) = objects.get(&id).filter(|object| object.unknown > 0) {
							found.aliases.push(Alias {
								path: path.to_path_buf(),
								denied: object.denied,
								id,
							});
							left = left.saturating_sub(1);
						}
					},
					Entry::Unreadable(path) => found.unreadable.push(path.to_path_buf()),
					_ => {},
				}
				left > 0
			});
			if left == 0 {
				// Every name is known, so what was not read hides none.
				found.unreadable.clear();
				break;
			}
		}
		found
	}
}

impl State {
	fn is_stale(&self) -> bool {
		self.index.as_ref().is_none_or(Linked::is_stale) || !self.aliases.iter().all(Alias::stands)
	}

	/// Says that nobody waits for the running search any more.
	fn give_up(&mut self, waited: Duration) {
		let wanted = self
			.wanted
			.clone()
			.unwrap_or_else(|| Str::new_static("not known yet which files have some"));
		self.tell(Some(sf!(
			"{NOTE} {wanted}; the search takes longer than {waited:?} and goes on in the background"
		)));
	}

	/// Changes what is said about the names, and logs it once.
	fn tell(&mut self, note: Option<Str>) {
		if self.note == note {
			return;
		}
		if let Some(note) = &note {
			tracing::warn!("{note}");
		}
		self.note = note;
		self.generation += 1;
	}
}

/// How every note starts.
const NOTE: &str =
	"sandbox: external programs can still use denied files through other names (hard links):";

/// How many files a note names of each kind.
const NAMED: usize = 3;

/// Files with the number of names that were missed.
#[derive(Default)]
struct Missing(Vec<(PathBuf, u64)>);

impl Missing {
	fn add(&mut self, path: &Path, names: u64) {
		match self.0.iter_mut().find(|(known, _)| known == path) {
			Some((_, number)) => *number += names,
			None => self.0.push((path.to_path_buf(), names)),
		}
	}

	fn say(&mut self, said: &mut Vec<Str>, what: &str) {
		self.0.sort();
		for (path, number) in self.0.iter().take(NAMED) {
			let names = if *number == 1 { "name" } else { "names" };
			said.push(sf!("{number} other {names} of {} {what}", path.display()));
		}
		if let Some(more) = self.0.get(NAMED..).filter(|more| !more.is_empty()) {
			let names = more.iter().map(|(_, number)| number).sum::<u64>();
			said.push(sf!("{names} other names of {} more files {what}", more.len()));
		}
	}
}

/// What a search did not cover.
#[derive(Default)]
struct Missed {
	not_found:  Missing,
	beyond:     Missing,
	unreadable: Vec<PathBuf>,
	crowded:    Option<PathBuf>,
}

impl Missed {
	fn note(mut self) -> Option<Str> {
		let mut said = Vec::new();
		self.not_found.say(&mut said, "not found");
		self
			.beyond
			.say(&mut said, "not covered, the limit is reached");
		self.unreadable.sort();
		self.unreadable.dedup();
		for path in self.unreadable.iter().take(NAMED) {
			said.push(sf!("{} cannot be searched", path.display()));
		}
		if let Some(more) = self
			.unreadable
			.len()
			.checked_sub(NAMED)
			.filter(|more| *more > 0)
		{
			said.push(sf!("{more} more directories cannot be searched"));
		}
		if let Some(path) = &self.crowded {
			said.push(sf!(
				"more than {MOST_WATCHED} denied files, so new names of {} and what follows it are \
				 not noticed",
				path.display()
			));
		}
		if said.is_empty() {
			return None;
		}
		Some(sf!("{NOTE} {}", join(&said)))
	}
}

fn join(said: &[Str]) -> Str {
	let mut text = StrMut::new("");
	for (index, part) in said.iter().enumerate() {
		if index > 0 {
			text.push_str("; ");
		}
		text.push_str(part);
	}
	text.freeze()
}

fn id(file: &fs::Metadata) -> Id {
	(file.dev(), file.ino())
}

fn modified(path: &Path) -> Option<SystemTime> {
	fs::symlink_metadata(path)
		.and_then(|entry| entry.modified())
		.ok()
}

/// The paths of `roots` that lie in no other.
fn outermost<'a>(roots: impl IntoIterator<Item = &'a PathBuf>) -> Vec<&'a Path> {
	let mut sorted = roots.into_iter().map(PathBuf::as_path).collect::<Vec<_>>();
	sorted.sort_unstable();
	// Paths sort by component, so what lies in one follows it.
	sorted.dedup_by(|path, above| path.starts_with(*above));
	sorted
}

/// Whether `directory` holds the objects of a git repository. `git clone` links
/// these between repositories, thousands at a time, and each is named by the
/// hash of its content. A rule against writes covers them by name only.
fn is_object_store(directory: &Path) -> bool {
	directory.ends_with("objects") && directory.with_file_name("HEAD").is_file()
}

/// What [`walk`] comes across.
enum Entry<'a> {
	File(&'a Path, &'a fs::Metadata),
	Directory(&'a Path),
	/// The root, when nothing is there.
	Missing(&'a Path),
	Unreadable(&'a Path),
}

/// Visits `root` and what is below it until `visit` returns `false`. Follows no
/// link and enters no directory `skip` holds for.
fn walk(root: &Path, skip: &dyn Fn(&Path) -> bool, visit: &mut dyn FnMut(Entry<'_>) -> bool) {
	let gone = |error: &io::Error| {
		matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
	};
	match fs::symlink_metadata(root) {
		Ok(start) if start.is_dir() => {},
		Ok(start) => {
			if start.is_file() {
				visit(Entry::File(root, &start));
			}
			return;
		},
		Err(error) if gone(&error) => {
			visit(Entry::Missing(root));
			return;
		},
		Err(_) => {
			visit(Entry::Unreadable(root));
			return;
		},
	}
	let mut directories = vec![root.to_path_buf()];
	while let Some(directory) = directories.pop() {
		// Before it is read, so that a later change is seen.
		if !visit(Entry::Directory(&directory)) {
			return;
		}
		let entries = match fs::read_dir(&directory) {
			Ok(entries) => entries,
			Err(error) => {
				if !gone(&error) && !visit(Entry::Unreadable(&directory)) {
					return;
				}
				continue;
			},
		};
		for entry in entries {
			let status = entry.and_then(|entry| {
				let kind = entry.file_type()?;
				let file = kind.is_file().then(|| entry.metadata()).transpose()?;
				Ok((entry.path(), kind, file))
			});
			let go_on = match status {
				Ok((path, kind, _)) if kind.is_dir() => {
					if !skip(&path) {
						directories.push(path);
					}
					true
				},
				Ok((path, _, Some(file))) => visit(Entry::File(&path, &file)),
				Ok(_) => true,
				Err(error) => gone(&error) || visit(Entry::Unreadable(&directory)),
			};
			if !go_on {
				return;
			}
		}
	}
}

#[cfg(test)]
#[path = "objects_tests.rs"]
mod tests;
