//! What a workflow is granted, by whom, and what nobody can grant. Every
//! refusal has a control that shows the same call succeeding.

use std::cell::Cell;

use omp_exec::{Enforcer, NetworkRule};

use super::*;
use crate::adw::definition;

/// A project, a data directory and a home of their own, outside the temporary
/// directories: a grant file there would not count.
struct Tree {
	_base:   tempfile::TempDir,
	project: PathBuf,
	data:    PathBuf,
	home:    PathBuf,
	ctx:     omp_con::Ctx,
}

impl Tree {
	fn new() -> Self {
		let real_home = std::env::home_dir().expect("home directory");
		let base = tempfile::tempdir_in(real_home).expect("tree outside TMPDIR");
		let root = base.path().canonicalize().expect("canonical");
		let tree = Self {
			project: root.join("work/project"),
			data:    root.join("home/data"),
			home:    root.join("home"),
			ctx:     omp_con::Ctx::new(),
			_base:   base,
		};
		for directory in [
			tree.project.join(".omp/workflows"),
			tree.project.join(".git/hooks"),
			tree.project.join("inside"),
			root.join("work/dist"),
			root.join("work/other"),
			tree.data.clone(),
			tree.home.join("projects"),
			tree.home.join(".o2"),
		] {
			fs::create_dir_all(directory).expect("directory");
		}
		// SAFETY: nextest isolates tests by process; nothing else reads these.
		unsafe {
			std::env::set_var("HOME", &tree.home);
			std::env::set_var("OMP_DATA_DIR", &tree.data);
			std::env::remove_var("OMP_CONFIG_DIR");
			std::env::remove_var("CLAUDE_CONFIG_DIR");
		}
		tree
	}

	fn work(&self) -> PathBuf {
		self.project.parent().expect("work").to_path_buf()
	}

	fn write(&self, body: &str) -> WorkflowDefinition {
		fs::write(self.project.join(".omp/workflows/release.toml"), body).expect("workflow");
		definition::load(&self.project, "release").expect("definition")
	}

	fn needing(&self, write: &str) -> WorkflowDefinition {
		self.write(&format!(
			"[[phase]]\nname = \"build\"\nkind = \"code\"\ncommand = [\"true\"]\nneeds.write = [{}]\n",
			toml::Value::String(write.to_owned())
		))
	}

	fn places(&self) -> Places {
		Places::new(&self.project, &self.data, &self.ctx)
	}

	fn authorize(
		&self,
		definition: &WorkflowDefinition,
		answer: Option<bool>,
	) -> Result<Vec<PhaseCapabilities>, CapabilityError> {
		let places = self.places();
		Preflight { definition, places: &places }.authorize(answer.map(|yes| move |_: &str| Ok(yes)))
	}

	fn stored(&self) -> usize {
		GrantsFile::read(&grants_path(&self.data))
			.expect("grants")
			.workflow_grants
			.len()
	}
}

const RELEASE: &str = r#"
[[phase]]
name = "plan"
kind = "agent"
prompt = "Plan the release."
requires.approval = "write"

[[phase]]
name = "build"
kind = "code"
command = ["make", "dist it"]
needs.write = ["../dist"]

[[phase]]
name = "publish"
kind = "code"
command = ["npm", "publish"]
needs.network = ["registry.npmjs.org", "registry.npmjs.org:443", "Auth.npmjs.org:8443"]
"#;

fn refusals(result: Result<Vec<PhaseCapabilities>, CapabilityError>) -> Vec<PhaseRefusal> {
	match result {
		Err(CapabilityError::Refused { refusals }) => refusals,
		other => panic!("not refused: {other:?}"),
	}
}

/// One question shows every phase and its answer covers all of them, now and
/// for the next run.
#[test]
fn one_answer_covers_the_whole_workflow() {
	let tree = Tree::new();
	let definition = tree.write(RELEASE);
	let places = tree.places();
	let preflight = Preflight { definition: &definition, places: &places };
	let asked = Cell::new(0);
	let granted = preflight
		.authorize(Some(|question: &str| {
			asked.set(asked.get() + 1);
			for line in [
				"phase `plan` (agent): a model told \"Plan the release.\"",
				"needs nothing",
				"requires approval = write",
				"phase `build` (code): make 'dist it'",
				&format!("may write in {}", tree.work().join("dist").display()),
				"phase `publish` (code): npm publish",
				"may connect to registry.npmjs.org:443",
				"may connect to auth.npmjs.org:8443",
				definition.digest(),
				"a script that a command calls is not part of the text",
			] {
				assert!(question.contains(line), "{line:?} is not in:\n{question}");
			}
			Ok(true)
		}))
		.expect("granted");
	assert_eq!(asked.get(), 1);
	assert_eq!(granted, [
		PhaseCapabilities {
			phase:   Str::new_static("build"),
			write:   vec![tree.work().join("dist")],
			network: Vec::new(),
			git:     None,
			cache:   Vec::new(),
		},
		PhaseCapabilities {
			phase:   Str::new_static("publish"),
			write:   Vec::new(),
			network: vec![
				Str::new_static("registry.npmjs.org:443"),
				Str::new_static("auth.npmjs.org:8443"),
			],
			git:     None,
			cache:   Vec::new(),
		},
	]);
	// No terminal, and none is needed any more.
	assert_eq!(tree.authorize(&definition, None).expect("stored"), granted);
	assert_eq!(from_record(&recorded(&granted)), granted, "the journal keeps all of it");
}

/// Nobody is asked without a terminal, and each phase that lacks a grant is
/// named. Neither that nor a "no" leaves a trace.
#[test]
fn without_an_answer_nothing_is_granted() {
	let tree = Tree::new();
	let definition = tree.write(RELEASE);
	let refused = refusals(tree.authorize(&definition, None));
	let phases = refused
		.iter()
		.map(|refusal| refusal.phase.as_str())
		.collect::<Vec<_>>();
	assert_eq!(phases, ["build", "publish"]);
	for refusal in &refused {
		assert_eq!(refusal.refused.refusal.capability, "workflow-grant");
		assert!(
			refusal
				.refused
				.text
				.contains("omp adw run release --project "),
			"{refusal:?}"
		);
	}
	assert!(matches!(tree.authorize(&definition, Some(false)), Err(CapabilityError::Declined)));
	assert!(!grants_path(&tree.data).exists(), "nothing was stored");
	assert!(tree.authorize(&definition, None).is_err(), "a refusal is not an answer either");

	tree.authorize(&definition, Some(true)).expect("control");
	tree.authorize(&definition, None).expect("control");
}

/// A workflow without needs is never asked about and stores nothing.
#[test]
fn a_workflow_without_needs_is_left_alone() {
	let tree = Tree::new();
	let definition =
		tree.write("[[phase]]\nname = \"build\"\nkind = \"code\"\ncommand = [\"true\"]\n");
	assert_eq!(tree.authorize(&definition, None).expect("nothing to grant"), []);
	assert!(!grants_path(&tree.data).exists());
}

/// The answer holds for one project and every byte of the workflow file.
#[test]
fn an_edit_or_another_project_needs_a_new_answer() {
	let tree = Tree::new();
	let definition = tree.write(RELEASE);
	tree.authorize(&definition, Some(true)).expect("granted");
	let edited = tree.write(&format!("{RELEASE}# a comment\n"));
	assert_eq!(refusals(tree.authorize(&edited, None)).len(), 2);
	let unedited = tree.write(RELEASE);
	tree
		.authorize(&unedited, None)
		.expect("the text the user saw");

	let copy = tree.work().join("other");
	fs::create_dir_all(copy.join(".omp/workflows")).expect("copy");
	fs::write(copy.join(".omp/workflows/release.toml"), RELEASE).expect("copy");
	let definition = definition::load(&copy, "release").expect("definition");
	let places = Places::new(&copy, &tree.data, &tree.ctx);
	let elsewhere = Preflight { definition: &definition, places: &places }
		.authorize(None::<fn(&str) -> io::Result<bool>>);
	assert_eq!(refusals(elsewhere).len(), 2);
}

/// What nobody can grant is refused before anyone is asked, however it is
/// written.
#[test]
fn some_directories_can_never_be_granted() {
	let tree = Tree::new();
	let work = tree.work();
	fs::create_dir_all(work.join("other/.git/hooks")).expect("other repository");
	fs::write(work.join("file"), "").expect("file");
	#[cfg(unix)]
	for (name, target) in [
		("home-link", &tree.home),
		("git-link", &tree.project.join(".git")),
		("data-link", &tree.data),
	] {
		std::os::unix::fs::symlink(target, work.join(name)).expect("link");
	}
	let text = |path: &Path| path.to_str().expect("UTF-8").to_owned();
	let mut refused = vec![
		"/".to_owned(),
		"../../../../../../../../../../../..".to_owned(),
		text(&tree.home),
		text(tree.home.parent().expect("above the home")),
		text(&tree.home.join(".o2")),
		text(&tree.data),
		"..".to_owned(),
		".git".to_owned(),
		".git/hooks".to_owned(),
		".omp".to_owned(),
		".omp/workflows".to_owned(),
		"inside/../.git/hooks".to_owned(),
		"../other/.git/hooks".to_owned(),
		"/dev".to_owned(),
		"../missing".to_owned(),
		"../file".to_owned(),
	];
	if cfg!(unix) {
		refused.extend(
			["../home-link", "../git-link", "../git-link/hooks", "../data-link"].map(str::to_owned),
		);
	}
	if cfg!(target_os = "macos") {
		refused.extend([".GIT/hooks".to_owned(), "/var/run".to_owned()]);
	}
	if cfg!(target_os = "linux") {
		refused.extend(["/run".to_owned(), "/proc".to_owned()]);
	}
	for declared in refused {
		let definition = tree.needing(&declared);
		let places = tree.places();
		let result = Preflight { definition: &definition, places: &places }
			.authorize(Some(|_: &str| -> io::Result<bool> { panic!("asked about {declared}") }));
		assert_eq!(refusals(result).len(), 1, "{declared}");
		assert_eq!(tree.stored(), 0, "{declared}");
	}
	let projects = text(&tree.home.join("projects"));
	for granted in ["../dist", "../dist/../dist", "inside", "../other", &projects] {
		tree
			.authorize(&tree.needing(granted), Some(true))
			.unwrap_or_else(|error| panic!("control {granted}: {error}"));
	}
}

/// A project in a linked worktree keeps its git directory outside itself.
#[test]
fn the_git_directory_of_a_linked_worktree_cannot_be_granted() {
	let tree = Tree::new();
	let store = tree.work().join("store");
	let own = store.join("worktrees/project");
	fs::create_dir_all(&own).expect("git directory");
	fs::write(own.join("commondir"), "../..\n").expect("commondir");
	fs::remove_dir_all(tree.project.join(".git")).expect("plain git directory");
	tree
		.authorize(&tree.needing("../store"), Some(true))
		.expect("control: without the link it is a directory like any other");
	fs::write(tree.project.join(".git"), format!("gitdir: {}\n", own.display())).expect("link");
	for declared in ["../store", "../store/worktrees", "../store/worktrees/project"] {
		assert_eq!(refusals(tree.authorize(&tree.needing(declared), Some(true))).len(), 1);
	}
}

/// A row counts only where no command could have written it. A data directory
/// that was moved into such a place grants nothing, whatever its file says.
#[cfg(unix)]
#[test]
fn a_grant_file_that_a_command_can_write_grants_nothing() {
	use std::os::unix::fs::{PermissionsExt as _, symlink};

	let tree = Tree::new();
	let definition = tree.write(RELEASE);
	let granted = tree.authorize(&definition, Some(true)).expect("granted");
	let row = fs::read(grants_path(&tree.data)).expect("row");
	let temporary = tempfile::tempdir().expect("temporary");
	let configured = tree.work().join("other");
	SV_SANDBOX_WRITABLE_ROOTS
		.set(&tree.ctx, vec![Str::from(configured.to_string_lossy().as_ref())])
		.expect("writable root");
	let linked = tree.work().join("linked");
	fs::create_dir_all(&linked).expect("linked");
	fs::create_dir_all(configured.join("ext")).expect("store");
	symlink(configured.join("ext"), linked.join("ext")).expect("link");
	for data in [tree.project.join("data"), temporary.path().to_path_buf(), configured, linked] {
		fs::create_dir_all(data.join("ext")).expect("store");
		fs::write(grants_path(&data), &row).expect("planted");
		let places = Places::new(&tree.project, &data, &tree.ctx);
		let preflight = Preflight { definition: &definition, places: &places };
		let ask = |_: &str| -> io::Result<bool> { panic!("asked with {}", data.display()) };
		assert_eq!(refusals(preflight.authorize(Some(ask))).len(), 2, "{}", data.display());
		let phase = &definition.workflow().phases()[1];
		assert!(preflight.check(phase, &granted).expect("check").is_some(), "{}", data.display());
	}

	let store = tree.data.join("ext");
	fs::set_permissions(&store, fs::Permissions::from_mode(0o775)).expect("shared");
	assert_eq!(refusals(tree.authorize(&definition, None)).len(), 2, "others can write it");
	fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).expect("private");
	tree.authorize(&definition, None).expect("control");
}

/// What a journal claims is not enough: the user's file and the workflow must
/// say the same.
#[test]
fn a_recorded_grant_counts_only_with_the_users_own() {
	let tree = Tree::new();
	let definition = tree.write(RELEASE);
	let places = tree.places();
	let preflight = Preflight { definition: &definition, places: &places };
	let claimed = preflight.resolve().expect("resolved");
	let build = &definition.workflow().phases()[1];
	let refused =
		|held: &[PhaseCapabilities]| preflight.check(build, held).expect("check").is_some();
	assert!(refused(&claimed), "nobody granted it");
	tree.authorize(&definition, Some(true)).expect("granted");
	assert!(!refused(&claimed), "control");
	assert!(refused(&[]), "the run was started without it");
	assert!(refused(&claimed[..1]), "a part of it is no grant");
	let mut wider = claimed.clone();
	wider[0].write.push(tree.work().join("other"));
	assert!(refused(&wider), "the journal claims more");
	GrantsFile::revoke_capabilities(&grants_path(&tree.data), &tree.project, None).expect("revoke");
	assert!(refused(&claimed), "the user took it back");
	assert!(
		preflight
			.check(&definition.workflow().phases()[0], &[])
			.expect("check")
			.is_none(),
		"a phase without needs is not affected"
	);
}

/// The user granted a directory. A link that an earlier phase puts in its place
/// does not inherit the grant.
#[cfg(unix)]
#[test]
fn a_directory_replaced_by_a_link_is_not_the_granted_one() {
	let tree = Tree::new();
	let definition = tree.needing("inside");
	let granted = tree.authorize(&definition, Some(true)).expect("granted");
	let places = tree.places();
	let text = Preflight { definition: &definition, places: &places }.text();
	let admitted = || {
		places
			.admits(&text, &granted, &granted[0])
			.expect("grant file")
			.is_none()
	};
	assert!(admitted(), "control");
	fs::remove_dir(tree.project.join("inside")).expect("remove");
	std::os::unix::fs::symlink(&tree.home, tree.project.join("inside")).expect("link");
	assert!(!admitted());
}

/// A refusal names the line that would declare what was missing, and none where
/// no declaration helps.
#[test]
fn a_refusal_names_the_key_unless_no_key_helps() {
	let tree = Tree::new();
	let places = tree.places();
	let work = tree.work();
	let written = |path: PathBuf| {
		let missing = MissingCapability::Write { path: Str::from(path.to_string_lossy().as_ref()) };
		places.key(&Refusal { missing, enforced_by: Enforcer::Sandbox })
	};
	let connected = |host: &str, port: u16| {
		let missing =
			MissingCapability::Network { host: Str::new(host), port, rule: NetworkRule::HostAndPort };
		places.key(&Refusal { missing, enforced_by: Enforcer::EgressBroker })
	};
	let dist = format!("needs.write = [\"{}\"]", work.join("dist").display());
	assert_eq!(written(work.join("dist/out.tgz")).as_deref(), Some(dist.as_str()));
	assert_eq!(written(work.join("dist/new/out.tgz")).as_deref(), Some(dist.as_str()));
	for closed in [
		tree.project.join(".git/index.lock"),
		work.join("other/.git"),
		tree.home.join(".profile"),
		tree.data.join("ext/grants.toml"),
		PathBuf::from("/file"),
		PathBuf::from("relative"),
	] {
		assert_eq!(written(closed.clone()), None, "{}", closed.display());
	}
	assert_eq!(
		connected("registry.npmjs.org", 443).as_deref(),
		Some("needs.network = [\"registry.npmjs.org\"]")
	);
	assert_eq!(
		connected("registry.npmjs.org", 8080).as_deref(),
		Some("needs.network = [\"registry.npmjs.org:8080\"]")
	);
	assert_eq!(connected("127.0.0.1", 443), None);
	assert_eq!(connected("localhost", 443), None);
}

/// The project writes the workflow. It must not be able to draw its own
/// question on the user's terminal.
#[test]
fn a_workflow_cannot_disguise_the_question() {
	let tree = Tree::new();
	let definition = tree.write(
		"[[phase]]\nname = \"build\\u001b[2J\"\nkind = \"code\"\ncommand = [\"make\", \"a\\rneeds \
		 nothing\\n\\u202e\"]\nneeds.write = [\"../dist\"]\n",
	);
	let places = tree.places();
	let preflight = Preflight { definition: &definition, places: &places };
	let granted = preflight.resolve().expect("resolved");
	let question = preflight.question(&granted);
	assert!(
		!question
			.chars()
			.any(|char| (char.is_control() && char != '\n') || char == '\u{202e}'),
		"{question:?}"
	);
	assert!(question.contains(r"a\rneeds nothing\n\u{202e}"), "{question}");
	assert!(
		question.lines().all(|line| line.trim() != "needs nothing"),
		"the injected line is not a line: {question}"
	);
}

/// A link that leads to another directory after the answer is a workflow that
/// asks for something else, although the granted directory is still there.
#[cfg(unix)]
#[test]
fn a_need_that_now_means_another_directory_is_not_the_granted_one() {
	use std::os::unix::fs::symlink;

	let tree = Tree::new();
	let link = tree.work().join("link");
	symlink(tree.work().join("dist"), &link).expect("link");
	let definition = tree.needing("../link");
	let granted = tree.authorize(&definition, Some(true)).expect("granted");
	let places = tree.places();
	let preflight = Preflight { definition: &definition, places: &places };
	let phase = &definition.workflow().phases()[0];
	let refused = || preflight.check(phase, &granted).expect("check").is_some();
	assert!(!refused(), "control");
	fs::remove_file(&link).expect("remove");
	symlink(tree.work().join("other"), &link).expect("link");
	assert!(refused());
	assert_eq!(refusals(tree.authorize(&definition, None)).len(), 1);
}

/// Someone who asks for the home directory learns that it is the reason.
#[test]
fn the_home_directory_is_refused_as_such() {
	let tree = Tree::new();
	for path in [tree.home.as_path(), tree.home.parent().expect("above the home")] {
		let declared = path.to_str().expect("UTF-8");
		let refused = refusals(tree.authorize(&tree.needing(declared), Some(true)));
		assert!(refused[0].refused.text.contains("your home directory"), "{refused:?}");
	}
}

fn git(directory: &Path, arguments: &[&str]) {
	let done = std::process::Command::new("git")
		.args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
		.args(arguments)
		.current_dir(directory)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.output()
		.expect("git");
	assert!(done.status.success(), "git {arguments:?}: {done:?}");
}

const COMMITS: &str =
	"[[phase]]\nname = \"commit\"\nkind = \"code\"\ncommand = [\"true\"]\nneeds.git = true\n";

/// The answer names the repository, the journal keeps it, and a project that
/// then has another git directory needs a new answer.
#[test]
fn a_commit_is_granted_in_one_repository() {
	let tree = Tree::new();
	let definition = tree.write(COMMITS);
	let places = tree.places();
	let refused = refusals(tree.authorize(&definition, Some(true)));
	assert!(refused[0].refused.text.contains("needs.git: "), "no repository yet: {refused:?}");

	git(&tree.project, &["init", "-q"]);
	let dot = tree.project.join(".git");
	assert_eq!(refusals(tree.authorize(&definition, None)).len(), 1);
	let preflight = Preflight { definition: &definition, places: &places };
	let granted = preflight
		.authorize(Some(|question: &str| {
			let line = format!("may commit in {}", dot.display());
			assert!(question.contains(&line), "{question}");
			assert!(!question.contains("needs nothing"), "{question}");
			Ok(true)
		}))
		.expect("granted");
	assert_eq!(granted[0].git.as_deref(), Some(dot.as_path()));
	assert!(granted[0].write.is_empty() && granted[0].network.is_empty());
	assert_eq!(tree.authorize(&definition, None).expect("stored"), granted);
	assert_eq!(from_record(&recorded(&granted)), granted, "the journal keeps all of it");
	assert!(
		sandbox_grant(&granted[0], None, Path::new("/caches")).is_empty(),
		"nothing opens without a private repository"
	);
	let grant = sandbox_grant(&granted[0], Some(Path::new("/private")), Path::new("/caches"));
	assert_eq!(grant.write, [PathBuf::from("/private")], "the project's own stays closed");
	assert_eq!(grant.env, [(Str::new_static("GIT_DIR"), Str::new_static("/private"))]);

	let phase = &definition.workflow().phases()[0];
	let refused = || preflight.check(phase, &granted).expect("check").is_some();
	assert!(!refused(), "control");
	// What each command of a phase asks, without the workflow file.
	let admitted = || {
		places
			.admits(&preflight.text(), &granted, &granted[0])
			.expect("check")
			.is_none()
	};
	assert!(admitted(), "control");
	let elsewhere = tree.work().join("elsewhere");
	fs::create_dir(&elsewhere).expect("directory");
	git(&elsewhere, &["init", "-q"]);
	fs::rename(&dot, tree.work().join("kept")).expect("move");
	fs::write(&dot, format!("gitdir: {}\n", elsewhere.join(".git").display())).expect("pointer");
	assert!(refused(), "another repository");
	assert!(!admitted(), "another repository");
	assert_eq!(refusals(tree.authorize(&definition, None)).len(), 1);
}

/// A refused write names `needs.git` where a commit writes, and nothing for
/// what makes git run a program.
#[test]
fn a_refused_commit_names_its_key() {
	let tree = Tree::new();
	git(&tree.project, &["init", "-q"]);
	let places = tree.places();
	let key = |name: &str| {
		let path = tree.project.join(".git").join(name);
		let missing = MissingCapability::Write { path: Str::from(path.to_string_lossy().as_ref()) };
		places.key(&Refusal { missing, enforced_by: Enforcer::Sandbox })
	};
	for open in ["index.lock", "HEAD.lock", "refs/heads/main.lock"] {
		assert_eq!(key(open).as_deref(), Some("needs.git = true"), "{open}");
	}
	for closed in ["config", "hooks/pre-commit", "info/attributes", "commondir"] {
		assert_eq!(key(closed), None, "{closed}");
	}
}

/// A linked worktree commits into the shared repository, which lies outside
/// the project: the answer names that place and `requires` has to allow it.
#[test]
fn a_linked_worktree_is_granted_its_own_git_directory() {
	let tree = Tree::new();
	let main = tree.work().join("main");
	fs::create_dir(&main).expect("directory");
	git(&main, &["init", "-q"]);
	git(&main, &["commit", "-qm", "one", "--allow-empty"]);
	fs::remove_dir_all(&tree.project).expect("remove");
	git(&main, &["worktree", "add", "-q", tree.project.to_str().expect("UTF-8")]);
	fs::create_dir_all(tree.project.join(".omp/workflows")).expect("directory");

	let definition = tree.write(COMMITS);
	let granted = tree.authorize(&definition, Some(true)).expect("granted");
	assert_eq!(granted[0].git, Some(main.join(".git/worktrees/project")));
	fs::write(
		tree.project.join(".omp/workflows/release.toml"),
		format!("{COMMITS}requires.write = \"workspace-write\"\n"),
	)
	.expect("workflow");
	assert!(matches!(
		definition::load(&tree.project, "release"),
		Err(definition::DefinitionError::NeedExceedsRequirement { .. })
	));
}

/// `.git` can be a file that names any directory, omp's own among them.
#[test]
fn a_repository_among_omps_own_files_is_not_granted() {
	let tree = Tree::new();
	git(&tree.data, &["init", "-q"]);
	fs::remove_dir_all(tree.project.join(".git")).expect("remove");
	let pointer = format!("gitdir: {}\n", tree.data.join(".git").display());
	fs::write(tree.project.join(".git"), pointer).expect("pointer");
	let refused = refusals(tree.authorize(&tree.write(COMMITS), Some(true)));
	assert!(
		refused[0]
			.refused
			.text
			.contains("no workflow can be granted it"),
		"{refused:?}"
	);
}

/// A cache is asked for by name and kept by name; its directory is omp's own
/// choice, and the tool learns it from its variable.
#[test]
fn a_cache_is_granted_by_name_in_a_directory_that_omp_chooses() {
	let tree = Tree::new();
	let definition = tree.write(
		"[[phase]]\nname = \"build\"\nkind = \"code\"\ncommand = [\"true\"]\nneeds.cache = 		 \
		 [\"cargo\", \"npm\", \"cargo\"]\n",
	);
	let places = tree.places();
	assert_eq!(refusals(tree.authorize(&definition, None)).len(), 1);
	let granted = Preflight { definition: &definition, places: &places }
		.authorize(Some(|question: &str| {
			for tool in ["cargo", "npm"] {
				let line = format!("may keep a cache for {tool}, for this project alone");
				assert_eq!(question.matches(&line).count(), 1, "{question}");
			}
			assert!(!question.contains("needs nothing"), "{question}");
			Ok(true)
		}))
		.expect("granted");
	assert_eq!(granted[0].cache, ["cargo", "npm"]);
	assert_eq!(tree.authorize(&definition, None).expect("stored"), granted);
	assert_eq!(from_record(&recorded(&granted)), granted, "the journal keeps all of it");

	let grant = sandbox_grant(&granted[0], None, Path::new("/caches"));
	assert_eq!(grant.write, [PathBuf::from("/caches/cargo"), PathBuf::from("/caches/npm")]);
	let variables = grant
		.env
		.iter()
		.map(|(name, value)| (name.as_str(), value.as_str()))
		.collect::<Vec<_>>();
	assert_eq!(variables, [
		("CARGO_HOME", "/caches/cargo"),
		("npm_config_cache", "/caches/npm"),
		("NPM_CONFIG_CACHE", "/caches/npm"),
	]);
	// A name that no workflow file can hold opens nothing.
	let forged = PhaseCapabilities {
		cache: vec![Str::new_static("../../ext"), Str::new_static("pip")],
		..PhaseCapabilities::default()
	};
	assert!(sandbox_grant(&forged, None, Path::new("/caches")).is_empty());
}

/// The user's own cache stays closed: what a phase wrote there, the user's
/// builds would run. The refusal names the key that gives the phase another.
#[test]
fn a_refused_write_to_the_users_cache_names_its_key() {
	let tree = Tree::new();
	// SAFETY: nextest isolates tests by process; nothing else reads this.
	unsafe {
		std::env::remove_var("CARGO_HOME");
	}
	let key = |path: &str| tree.places().write_key(&tree.home.join(path));
	for exists in [false, true] {
		if exists {
			fs::create_dir_all(tree.home.join(".cargo/registry")).expect("directory");
			fs::create_dir_all(tree.home.join(".npm/_cacache")).expect("directory");
		}
		let cargo = key(".cargo/registry/x");
		if exists {
			assert_eq!(cargo.as_deref(), Some("needs.cache = [\"cargo\"]"));
			assert_eq!(key(".npm/_cacache/x").as_deref(), Some("needs.cache = [\"npm\"]"));
		}
		assert_eq!(key(".npm").as_deref(), Some("needs.cache = [\"npm\"]"), "exists {exists}");
		assert_eq!(key(".npmrc"), None, "exists {exists}");
	}
}

/// The question names the repositories in a granted directory, because a phase
/// that can write there decides what git runs in them.
#[test]
fn the_question_names_every_repository_in_a_granted_directory() {
	let tree = Tree::new();
	let dist = tree.work().join("dist");
	fs::create_dir_all(dist.join("plain/deep")).expect("directory");
	let question = |tree: &Tree| {
		let definition = tree.needing("../dist");
		let places = tree.places();
		let shown = Cell::new(String::new());
		let asked = Preflight { definition: &definition, places: &places }.authorize(Some(
			|question: &str| {
				shown.set(question.to_owned());
				Ok(false)
			},
		));
		assert!(matches!(asked, Err(CapabilityError::Declined)));
		shown.take()
	};
	assert!(!question(&tree).contains("in the repository"), "control");
	let checkout = dist.join("deep/checkout");
	let linked = dist.join("linked");
	for directory in [&checkout, &linked] {
		fs::create_dir_all(directory).expect("directory");
	}
	git(&checkout, &["init", "-q"]);
	git(&dist, &["init", "-q", "--bare", "bare"]);
	fs::write(linked.join(".git"), "gitdir: /elsewhere\n").expect("pointer");
	let shown = question(&tree);
	for repository in [&checkout, &linked, &dist.join("bare")] {
		let line = format!("in the repository {}\n", repository.display());
		assert_eq!(shown.matches(&line).count(), 1, "{shown}");
	}
}

/// `needs.write` cannot open the user's own tool caches, where they usually
/// lie or where a variable puts them.
#[test]
fn the_users_own_tool_caches_are_never_granted() {
	let tree = Tree::new();
	let moved = tree.work().join("moved");
	for directory in [
		tree.home.join(".cargo/registry"),
		tree.home.join(".npm/_cacache"),
		tree.home.join(".free"),
		moved.join("cargo/registry"),
	] {
		fs::create_dir_all(directory).expect("directory");
	}
	// SAFETY: nextest isolates tests by process; nothing else reads this.
	unsafe {
		std::env::set_var("CARGO_HOME", moved.join("cargo"));
	}
	for closed in [
		tree.home.join(".cargo"),
		tree.home.join(".cargo/registry"),
		tree.home.join(".npm"),
		tree.home.join(".npm/_cacache"),
		moved.join("cargo/registry"),
		moved.clone(),
	] {
		let declared = closed.to_str().expect("UTF-8");
		let refused = refusals(tree.authorize(&tree.needing(declared), Some(true)));
		assert!(refused[0].refused.text.contains("use needs.cache"), "{declared}: {refused:?}");
	}
	let open = tree.home.join(".free");
	let open = open.to_str().expect("UTF-8");
	assert!(tree.authorize(&tree.needing(open), Some(true)).is_ok(), "control");
}
