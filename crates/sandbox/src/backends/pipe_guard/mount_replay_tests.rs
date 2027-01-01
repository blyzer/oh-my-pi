//! Property test for the rules that follow from the mounts of Bubblewrap.
//!
//! [`write_rules`] runs on generated mount lists and is compared with a model
//! that shares no code with it: the model paints every path of a small tree,
//! mount by mount, and compares paths as text.
//!
//! `PROPTEST_CASES` changes the number of cases. A failure prints the seed and
//! the command that replays it, and adds the case to
//! `proptest-regressions/backends/pipe_guard/mount_replay_tests.txt`: commit
//! it.

use std::{
	env,
	ffi::OsString,
	hash::{BuildHasher as _, RandomState},
	path::Path,
};

use proptest::{
	collection::vec,
	prelude::*,
	sample::select,
	test_runner::{RngSeed, TestCaseResult, TestRunner},
};

use super::{mounts, write_rules};

/// Every path of the model. `/a-` sorts between `/a` and `/a/b` as text, and
/// `/ab` starts with `/a` as text only.
const PATHS: [&str; 14] = [
	"/",
	"/a",
	"/a-",
	"/ab",
	"/a/b",
	"/a/b/c",
	"/a/b/c/d",
	"/a/bc",
	"/dev",
	"/dev/shm",
	"/dev/shm/x",
	"/dev/shm/x/y",
	"/dev/x",
	"/proc",
];

/// One option of Bubblewrap with its operands.
type Step = Vec<&'static str>;

/// What a path shows once every mount is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
	/// Files of the host, which may be named pipes.
	Host { writable: bool },
	/// A file system of the sandbox. `replaces` where an empty one took the
	/// place of something writable.
	Own { replaces: bool },
	/// The shared memory of the private `/dev`, which programs write.
	SharedMemory,
}

impl Shown {
	/// Whether a rule may name such a place. An empty file system gets one only
	/// in the place of something that had it.
	const fn may_have_a_rule(self) -> bool {
		matches!(
			self,
			Self::Host { writable: true } | Self::SharedMemory | Self::Own { replaces: true }
		)
	}
}

fn index(path: &str) -> usize {
	PATHS
		.iter()
		.position(|known| *known == path)
		.expect("a path of the model")
}

fn at_or_below(path: &str, place: &str) -> bool {
	place == "/"
		|| path
			.strip_prefix(place)
			.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Paints the tree, a later mount over an earlier one.
fn paint(steps: &[Step]) -> [Shown; PATHS.len()] {
	const OWN: Shown = Shown::Own { replaces: false };

	let mut tree = [OWN; PATHS.len()];
	let cover = |tree: &mut [Shown], place: &str, shown| {
		for (path, cell) in PATHS.iter().zip(tree) {
			if at_or_below(path, place) {
				*cell = shown;
			}
		}
	};
	for step in steps {
		match step[..] {
			["--bind", _, place] => cover(&mut tree, place, Shown::Host { writable: true }),
			["--ro-bind", _, place] => cover(&mut tree, place, Shown::Host { writable: false }),
			["--tmpfs", place] => {
				let replaces = tree[index(place)].may_have_a_rule();
				cover(&mut tree, place, OWN);
				tree[index(place)] = Shown::Own { replaces };
			},
			["--dev", place] => {
				cover(&mut tree, place, OWN);
				cover(&mut tree, "/dev/shm", Shown::SharedMemory);
			},
			// Not a mount, or, for the seal, one that hides nothing.
			_ => {},
		}
	}
	tree
}

fn judge(steps: &[Step]) -> TestCaseResult {
	let args = [vec!["bwrap", "--unshare-all"], steps.concat(), vec!["--", "/dev/helper"]]
		.concat()
		.into_iter()
		.map(OsString::from)
		.collect::<Vec<_>>();
	let (rules, gap) = write_rules(mounts(&args));
	let rules = rules
		.into_iter()
		.map(|rule| rule.to_str().expect("text"))
		.collect::<Vec<_>>();
	let tree = paint(steps);
	let shown = |path: &str| tree[index(path)];
	let ruled = |path: &str| rules.iter().any(|rule| at_or_below(path, rule));

	let mut open = false;
	for path in PATHS {
		match shown(path) {
			Shown::Host { writable: true } | Shown::SharedMemory => {
				prop_assert!(ruled(path), "{path} is writable and has no rule: {rules:?}");
			},
			Shown::Host { writable: false } => open |= ruled(path),
			Shown::Own { .. } => {},
		}
	}
	prop_assert_eq!(gap, open, "a rule covers read-only files of the host: {:?}", &rules);

	for (at, rule) in rules.iter().enumerate() {
		prop_assert!(
			shown(rule).may_have_a_rule(),
			"the rule for {rule} is for {:?}: {rules:?}",
			shown(rule)
		);
		prop_assert!(
			!rules
				.iter()
				.enumerate()
				.any(|(other, above)| other != at && at_or_below(rule, above)),
			"the rule for {rule} repeats another: {rules:?}"
		);
	}
	Ok(())
}

fn step() -> impl Strategy<Value = Step> {
	// The text of a link is anything, also an option of Bubblewrap.
	const TARGETS: [&str; 6] = ["b", "--", "--bind", "--ro-bind", "--tmpfs", "--dev"];

	let place = || select(&PATHS[..]);
	prop_oneof![
		4 => place().prop_map(|place| vec!["--bind", place, place]),
		4 => place().prop_map(|place| vec!["--ro-bind", place, place]),
		1 => place().prop_map(|place| vec!["--ro-bind", "/dev/empty", place]),
		2 => place().prop_map(|place| vec!["--tmpfs", place]),
		1 => place().prop_map(|place| vec!["--remount-ro", place]),
		1 => Just(vec!["--dev", "/dev"]),
		1 => (select(&TARGETS[..]), place()).prop_map(|(text, place)| vec!["--symlink", text, place]),
	]
}

/// The last mount that covers a path decides whether a rule is for it, and the
/// plan admits every read-only place that a rule covers all the same.
#[test]
fn the_last_mount_over_a_path_decides() {
	const CASES: u32 = 4096;

	let mut config = ProptestConfig { source_file: Some(file!()), ..ProptestConfig::default() };
	if env::var_os("PROPTEST_CASES").is_none() {
		config.cases = CASES;
	}
	let seed = match config.rng_seed {
		RngSeed::Fixed(seed) => seed,
		RngSeed::Random => RandomState::new().hash_one("the_last_mount_over_a_path_decides"),
	};
	config.rng_seed = RngSeed::Fixed(seed);
	let cases = config.cases;
	// Most lists start as the compiled ones do; the rest is any order.
	let lists = (any::<bool>(), vec(step(), 0..10)).prop_map(|(compiled, steps)| {
		let start = if compiled {
			vec![vec!["--ro-bind", "/", "/"], vec!["--dev", "/dev"]]
		} else {
			Vec::new()
		};
		[start, steps].concat()
	});
	if let Err(failure) = TestRunner::new(config).run(&lists, |steps| judge(&steps)) {
		panic!(
			"{failure}\nseed: {seed}\nreplay with: PROPTEST_RNG_SEED={seed} PROPTEST_CASES={cases} \
			 cargo nextest run -p omp-sandbox --locked -E \
			 'test(=backends::pipe_guard::mount_replay_tests::the_last_mount_over_a_path_decides)'"
		);
	}
}

/// The lists of `steps` after the start of every compiled one.
fn rules_after(steps: &[&str]) -> (Vec<String>, bool) {
	let args = [&["bwrap", "--ro-bind", "/", "/", "--dev", "/dev"][..], steps, &["--"]]
		.concat()
		.into_iter()
		.map(OsString::from)
		.collect::<Vec<_>>();
	let (rules, gap) = write_rules(mounts(&args));
	(
		rules
			.into_iter()
			.map(|rule: &Path| rule.display().to_string())
			.collect(),
		gap,
	)
}

#[test]
fn a_writable_place_denied_as_a_whole_gets_no_rule() {
	let denied = ["--bind", "/a", "/a", "--ro-bind", "/a", "/a"];
	assert_eq!(rules_after(&denied), (vec!["/dev/shm".into()], false));
	// An approved write in it gets its own.
	let approved = [&denied[..], &["--bind", "/a/b", "/a/b"]].concat();
	assert_eq!(rules_after(&approved), (vec!["/a/b".into(), "/dev/shm".into()], false));
}

#[test]
fn an_approved_read_in_shared_memory_is_admitted() {
	let read = ["--ro-bind", "/dev/shm/x", "/dev/shm/x"];
	assert_eq!(rules_after(&read), (vec!["/dev/shm".into()], true));
}

/// A folder that is mounted entry by entry keeps one rule: one for each entry
/// would not fit in the policy.
#[test]
fn a_writable_place_mounted_entry_by_entry_keeps_one_rule() {
	let entries = (0..2048)
		.map(|entry| format!("/a/{entry}"))
		.collect::<Vec<_>>();
	let mut steps = vec!["--bind", "/a", "/a", "--tmpfs", "/a"];
	for entry in &entries {
		steps.extend(["--bind", entry, entry]);
	}
	steps.extend(["--remount-ro", "/a"]);
	assert_eq!(rules_after(&steps), (vec!["/a".into(), "/dev/shm".into()], false));
}
