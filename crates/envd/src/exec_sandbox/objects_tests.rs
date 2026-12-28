use std::{fs::File, os::unix::fs::PermissionsExt as _};

use super::*;

fn tree() -> (tempfile::TempDir, PathBuf) {
	let tree = tempfile::tempdir().expect("tree");
	let base = fs::canonicalize(tree.path()).expect("canonical tree");
	for directory in ["denied", "work", "away"] {
		fs::create_dir(base.join(directory)).expect("directory");
	}
	fs::write(base.join("denied/key"), "secret").expect("file");
	(tree, base)
}

fn registry(base: &Path, wait: Duration) -> Arc<Registry> {
	let rules = Rules {
		read:    vec![base.join("denied")],
		write:   Vec::new(),
		by_user: Vec::new(),
		search:  vec![base.join("work")],
	};
	Arc::new(Registry::new(rules, wait))
}

fn link(base: &Path, name: &str) {
	fs::hard_link(base.join("denied/key"), base.join(name)).expect("another name");
}

fn paths(base: &Path, names: &Names) -> Vec<String> {
	let paths = names.aliases.iter().map(|alias| {
		let path = alias.path.strip_prefix(base).expect("in the tree");
		path.to_str().expect("UTF-8").to_owned()
	});
	paths.collect()
}

/// Only names outside the rules are searched for and found, each once.
#[test]
fn finds_the_names_no_rule_covers() {
	let tree = tempfile::tempdir().expect("tree");
	let base = fs::canonicalize(tree.path()).expect("canonical tree");
	for directory in ["git/objects/ab", "git/hooks", "work/deep", "away"] {
		fs::create_dir_all(base.join(directory)).expect("directories");
	}
	for file in ["git/HEAD", "git/objects/ab/cd", "git/hooks/x", "git/hooks/y", "key", "work/own"] {
		fs::write(base.join(file), "content").expect("file");
	}
	for (file, name) in [
		("git/objects/ab/cd", "work/object"),
		("git/hooks/x", "work/deep/hook"),
		("git/hooks/x", "away/hook"),
		("git/hooks/y", "git/hooks/z"),
		("key", "work/key"),
		("work/own", "work/own-too"),
	] {
		fs::hard_link(base.join(file), base.join(name)).expect("another name");
	}
	std::os::unix::fs::symlink(base.join("away"), base.join("work/link")).expect("link");
	let names = names(
		&[base.join("key")],
		// The same place twice, as the rules have it.
		&[base.join("git"), base.join("git/hooks")],
		&[],
		&[&base.join("work"), &base.join("work/deep")],
	);
	let mut found = names
		.aliases
		.iter()
		.map(|alias| {
			let path = alias.path.strip_prefix(&base).expect("in the tree");
			(path.to_path_buf(), alias.denied.read, alias.denied.write)
		})
		.collect::<Vec<_>>();
	found.sort();
	assert_eq!(found, [
		(PathBuf::from("work/deep/hook"), false, true),
		(PathBuf::from("work/key"), true, false),
	]);
	// The one that is away is said to be missing, and nothing else is.
	let hook = base.join("git/hooks/x");
	assert_eq!(
		names.note.as_deref(),
		Some(&*format!("{NOTE} 1 other name of {} not found", hook.display()))
	);
}

/// Another name tells whose rule denies its file. One of the user counts, also
/// beside one of omp's own.
#[test]
fn a_name_tells_whose_rule_it_follows() {
	let tree = tempfile::tempdir().expect("tree");
	let base = fs::canonicalize(tree.path()).expect("canonical tree");
	for directory in ["git", "work"] {
		fs::create_dir(base.join(directory)).expect("directory");
	}
	for file in ["git/own", "git/both"] {
		fs::write(base.join(file), "content").expect("file");
	}
	for (file, name) in [("git/own", "work/own"), ("git/both", "key"), ("key", "work/both")] {
		fs::hard_link(base.join(file), base.join(name)).expect("another name");
	}
	let key = base.join("key");
	let names = names(&[], &[base.join("git"), key.clone()], &[key], &[&base.join("work")]);
	let mut found = names
		.aliases
		.iter()
		.map(|alias| (alias.path.clone(), alias.denied.by_user))
		.collect::<Vec<_>>();
	found.sort();
	assert_eq!(found, [(base.join("work/both"), true), (base.join("work/own"), false)]);
}

/// A name that was added since is noticed by the time of the change, however
/// soon it came; an older file costs no second look.
#[test]
fn a_new_name_makes_the_index_stale() {
	let tree = tempfile::tempdir().expect("tree");
	let path = |name: &str| tree.path().join(name);
	fs::create_dir(path("denied")).expect("directory");
	fs::write(path("plain"), "").expect("file");
	std::thread::sleep(CLOCK_LAG * 2);
	let linked = Linked::find(&[path("denied")], &[], &[]);
	let metadata = || {
		File::open(path("plain"))
			.and_then(|file| file.metadata())
			.expect("status")
	};
	assert!(linked.knows(&metadata()));
	fs::hard_link(path("plain"), path("denied/name")).expect("another name");
	assert!(!linked.knows(&metadata()));
}

/// Names that come, move and go between two commands are noticed, also those of
/// a file that is denied only since then. Without a change nothing is searched.
#[test]
fn names_follow_every_change() {
	let (_tree, base) = tree();
	std::thread::sleep(CLOCK_LAG * 2);
	let registry = registry(&base, LONGEST_WAIT);
	let none = registry.names();
	assert!(none.aliases.is_empty() && none.note.is_none());
	assert!(none.are_current());
	assert!(!registry.state.lock().is_stale());

	link(&base, "work/one");
	assert!(!none.are_current());
	assert_eq!(paths(&base, &registry.names()), ["work/one"]);

	fs::rename(base.join("work/one"), base.join("work/two")).expect("rename");
	assert_eq!(paths(&base, &registry.names()), ["work/two"]);

	// A directory above a name that moves changes nothing about the file.
	fs::create_dir(base.join("work/a")).expect("directory");
	fs::rename(base.join("work/two"), base.join("work/a/two")).expect("rename");
	assert_eq!(paths(&base, &registry.names()), ["work/a/two"]);
	fs::rename(base.join("work/a"), base.join("work/b")).expect("rename");
	assert_eq!(paths(&base, &registry.names()), ["work/b/two"]);

	fs::write(base.join("work/new"), "secret").expect("file");
	fs::hard_link(base.join("work/new"), base.join("denied/new")).expect("another name");
	assert_eq!(paths(&base, &registry.names()), ["work/b/two", "work/new"]);

	fs::remove_file(base.join("work/b/two")).expect("remove");
	fs::remove_file(base.join("work/new")).expect("remove");
	let none = registry.names();
	assert!(none.aliases.is_empty() && none.note.is_none());
}

/// A name outside the searched places is counted in the note, which changes
/// with the number. A change elsewhere in a denied place searches no more.
#[test]
fn a_name_that_is_not_found_is_said() {
	let (_tree, base) = tree();
	link(&base, "away/one");
	let registry = registry(&base, LONGEST_WAIT);
	let key = base.join("denied/key");
	let note = |count: &str| Some(format!("{NOTE} {count} of {} not found", key.display()));
	let first = registry.names();
	assert_eq!(first.note.map(|text| text.to_string()), note("1 other name"));
	link(&base, "away/two");
	let second = registry.names();
	assert_eq!(second.note.as_ref().map(ToString::to_string), note("2 other names"));

	fs::write(base.join("denied/plain"), "").expect("file");
	assert!(second.are_current());
}

/// A directory that cannot be read may hold a name, so it is named.
#[test]
fn an_unreadable_directory_is_said() {
	let (_tree, base) = tree();
	for (closed, linked) in [("work/closed", true), ("denied/closed", false)] {
		let path = base.join(closed);
		fs::create_dir(&path).expect("directory");
		if linked {
			link(&base, "work/closed/key");
		}
		fs::set_permissions(&path, fs::Permissions::from_mode(0)).expect("mode");
		let readable = fs::read_dir(&path).is_ok();
		let names = registry(&base, LONGEST_WAIT).names();
		fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("mode");
		if linked {
			fs::remove_file(path.join("key")).expect("remove");
		}
		if readable {
			// The superuser reads everything.
			return;
		}
		let note = names.note.expect("a note");
		let told = format!("{} cannot be searched", path.display());
		assert!(note.contains(&*told), "{note}");
		assert_eq!(note.contains("1 other name of"), linked, "{note}");
	}
}

/// Beyond the limit a name gets no rule, and the note says how many.
#[test]
fn names_beyond_the_limit_are_said() {
	let (_tree, base) = tree();
	for name in 0..MOST_ALIASES + 7 {
		link(&base, &format!("work/{name}"));
	}
	let names = registry(&base, LONGEST_WAIT).names();
	assert_eq!(names.aliases.len(), MOST_ALIASES);
	let note = names.note.expect("a note");
	let key = base.join("denied/key");
	let told = format!("7 other names of {} not covered, the limit is reached", key.display());
	assert!(note.contains(&*told), "{note}");
}

/// Nobody waits longer than the limit. That is said, the search goes on, and
/// what it finds counts as soon as it is done.
#[test]
fn a_long_search_goes_on_and_is_said() {
	let (_tree, base) = tree();
	link(&base, "work/one");
	std::thread::sleep(CLOCK_LAG * 2);
	let registry = registry(&base, Duration::ZERO);
	// The search cannot end before the lock is free, so the wait is over first.
	let early = {
		let mut state = registry.state.lock();
		state.started = Some(Instant::now());
		state.give_up(Duration::ZERO);
		drop(state);
		registry.names()
	};
	let note = early.note.clone().expect("a note");
	assert!(note.contains("goes on"), "{note}");
	assert!(early.aliases.is_empty() && early.are_current());
	registry.search();
	assert!(!early.are_current());
	let names = registry.names();
	assert_eq!(paths(&base, &names), ["work/one"]);
	assert_eq!(names.note, None);
}

/// A scope that holds another name of a protected file is told.
#[test]
fn a_name_under_a_scope_is_told() {
	let (_tree, base) = tree();
	link(&base, "work/one");
	let denied = [base.join("denied")];
	assert!(names_under(&denied, &base.join("work")).held);
	assert!(!names_under(&denied, &base.join("away")).held);
}

/// Not only who began a search waits for it.
#[test]
fn every_caller_waits_for_a_running_search() {
	let (_tree, base) = tree();
	link(&base, "work/one");
	let registry = registry(&base, Duration::from_secs(20));
	registry.state.lock().started = Some(Instant::now());
	std::thread::scope(|scope| {
		let callers = [(); 3].map(|()| scope.spawn(|| registry.names()));
		std::thread::sleep(Duration::from_millis(200));
		assert!(callers.iter().all(|caller| !caller.is_finished()));
		registry.search();
		for caller in callers {
			let names = caller.join().expect("names");
			assert_eq!(paths(&base, &names), ["work/one"]);
			assert_eq!(names.note, None);
		}
	});
}

/// Who comes later waits no longer than the first: the time counts from the
/// start of the search.
#[test]
fn the_wait_counts_from_the_start_of_the_search() {
	let (_tree, base) = tree();
	let registry = registry(&base, Duration::from_secs(20));
	registry.state.lock().started = Instant::now().checked_sub(Duration::from_secs(20));
	let start = Instant::now();
	let note = registry.names().note.expect("a note");
	assert!(note.contains("goes on"), "{note}");
	assert!(start.elapsed() < Duration::from_secs(10));
}

/// The content of a denied file stays denied under its other names when the
/// denied name is replaced, as an editor does, or removed.
#[test]
fn names_outlive_the_denied_one() {
	for replaced in [true, false] {
		let (_tree, base) = tree();
		link(&base, "work/one");
		link(&base, "work/two");
		let registry = registry(&base, LONGEST_WAIT);
		let before = registry.names();
		assert_eq!(paths(&base, &before), ["work/one", "work/two"]);
		let key = base.join("denied/key");
		if replaced {
			fs::write(base.join("denied/new"), "new").expect("file");
			fs::rename(base.join("denied/new"), &key).expect("replaced");
		} else {
			fs::remove_file(&key).expect("removed");
		}
		let names = registry.names();
		assert_eq!(paths(&base, &names), ["work/one", "work/two"], "replaced: {replaced}");
		assert!(names.aliases.iter().all(|alias| alias.denied.read));
		let note = names.note.clone().expect("a note");
		let one = base.join("work/one");
		let told = format!("{} stays denied: it is what {}", one.display(), key.display());
		assert!(note.contains(&*told), "{note}");

		// One is left, and it is renamed. Then nothing of the file is left.
		fs::remove_file(&one).expect("removed");
		fs::rename(base.join("work/two"), base.join("work/three")).expect("renamed");
		let names = registry.names();
		assert_eq!(paths(&base, &names), ["work/three"], "replaced: {replaced}");
		let status = |name: &str| fs::metadata(base.join(name)).expect("status");
		assert!(
			names
				.formerly_denied(&status("work/three"))
				.is_some_and(|denied| denied.read)
		);
		fs::write(base.join("work/plain"), "").expect("file");
		assert_eq!(names.formerly_denied(&status("work/plain")), None);
		fs::remove_file(base.join("work/three")).expect("removed");
		assert!(registry.names().aliases.is_empty());
	}
}

/// What the check before an approval does not look at is told.
#[test]
fn a_scope_that_is_not_searched_whole_is_told() {
	let (_tree, base) = tree();
	link(&base, "away/one");
	let denied = [base.join("denied")];
	let late = names_under_within(&denied, &base.join("work"), Duration::ZERO);
	let missed = late.missed.expect("a note");
	assert!(late.held && missed.contains("takes longer"), "{missed}");

	let closed = base.join("work/closed");
	fs::create_dir(&closed).expect("directory");
	fs::set_permissions(&closed, fs::Permissions::from_mode(0)).expect("mode");
	let readable = fs::read_dir(&closed).is_ok();
	let under = names_under(&denied, &base.join("work"));
	fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).expect("mode");
	if !readable {
		let missed = under.missed.expect("a note");
		assert!(!under.held && missed.contains(&*closed.display().to_string()), "{missed}");
	}
}

/// The objects of a repository are not looked at one by one, nor are those of
/// its large files; a directory that only has such a name is.
#[test]
fn object_stores_are_told() {
	let (_tree, base) = tree();
	for directory in ["git/objects", "git/lfs/objects", "plain/objects", "plain/lfs/objects"] {
		fs::create_dir_all(base.join(directory)).expect("directories");
	}
	fs::write(base.join("git/HEAD"), "").expect("file");
	for (directory, store) in [
		("git/objects", true),
		("git/lfs/objects", true),
		("git/lfs", false),
		("plain/objects", false),
		("plain/lfs/objects", false),
	] {
		assert_eq!(is_object_store(&base.join(directory)), store, "{directory}");
	}
}

/// What the search costs, printed for a report and not judged:
/// `--run-ignored only --no-capture`.
#[test]
#[ignore = "a measurement"]
fn measure_the_search() {
	const FILES: usize = 100_000;
	let tree = tempfile::tempdir().expect("tree");
	let base = fs::canonicalize(tree.path()).expect("canonical tree");
	for (root, files) in [("git", 2_000), ("work", FILES)] {
		for file in 0..files {
			let directory = base.join(root).join((file / 100).to_string());
			if file % 100 == 0 {
				fs::create_dir_all(&directory).expect("directory");
			}
			fs::write(directory.join(file.to_string()), "").expect("file");
		}
	}
	std::thread::sleep(CLOCK_LAG * 2);
	let rules = [base.join("git")];
	let work = base.join("work");
	let time = |what: &str| {
		let start = Instant::now();
		let names = names(&[], &rules, &[], &[&work]);
		println!("M {what}: {} found in {:?}", names.aliases.len(), start.elapsed());
		let start = Instant::now();
		for _ in 0..100 {
			assert!(names.are_current());
		}
		println!("M the look before a command: {:?}", start.elapsed() / 100);
	};
	time("2,000 denied files, none linked");
	fs::hard_link(base.join("git/0/0"), base.join("elsewhere")).expect("another name");
	time("the same, one name not found in 100,000 files");
	let start = Instant::now();
	let status = fs::metadata(base.join("git/0/0")).expect("status");
	let linked = Linked::find(&[], &rules, &[]);
	println!("M the index: {:?}", start.elapsed());
	let start = Instant::now();
	for _ in 0..FILES {
		std::hint::black_box((linked.knows(&status), linked.denied(&status).is_some()));
	}
	println!("M {FILES} questions to it: {:?}", start.elapsed());
}
