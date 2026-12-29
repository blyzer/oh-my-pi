use std::fs;

use omp_core::{Hash32, Str};

use super::{ExternalProgram, WorkflowText, store_is_outside};
use crate::{
	trust::{GrantsFile, grants_path},
	workspace_trust::TrustChannel,
};

fn text() -> WorkflowText {
	WorkflowText {
		workspace:       "/work/app".into(),
		workflow:        Str::new_static("ship"),
		workflow_digest: Str::new_static("digest-one"),
	}
}

fn agent() -> ExternalProgram {
	ExternalProgram {
		executor:       Str::new_static("agy"),
		program:        "/usr/bin/agy".into(),
		program_digest: Hash32::sum(b"one"),
	}
}

/// The answer survives the file, and holds for exactly what the user saw.
#[test]
fn an_authorization_holds_for_one_text_and_one_program() {
	let data = tempfile::tempdir().expect("data");
	let path = grants_path(data.path());
	GrantsFile::persist_external_agents(&path, &text(), vec![agent()], TrustChannel::Cli)
		.expect("persist");
	let grants = GrantsFile::read(&path).expect("read");
	assert!(grants.authorizes_external(&text(), &agent()));
	for other in [
		WorkflowText { workspace: "/work/other".into(), ..text() },
		WorkflowText { workflow: Str::new_static("deploy"), ..text() },
		WorkflowText { workflow_digest: Str::new_static("digest-two"), ..text() },
	] {
		assert!(!grants.authorizes_external(&other, &agent()), "{other:?}");
	}
	for other in [
		ExternalProgram { executor: Str::new_static("codex"), ..agent() },
		ExternalProgram { program: "/tmp/agy".into(), ..agent() },
		ExternalProgram { program_digest: Hash32::sum(b"two"), ..agent() },
	] {
		assert!(!grants.authorizes_external(&text(), &other), "{other:?}");
	}
}

/// A new answer replaces the earlier one for the same workflow only, and a
/// revocation removes what it names.
#[test]
fn a_new_answer_and_a_revocation_touch_only_what_they_name() {
	let data = tempfile::tempdir().expect("data");
	let path = grants_path(data.path());
	let deploy = WorkflowText { workflow: Str::new_static("deploy"), ..text() };
	let elsewhere = WorkflowText { workspace: "/work/other".into(), ..text() };
	let edited = WorkflowText { workflow_digest: Str::new_static("digest-two"), ..text() };
	for text in [&text(), &deploy, &elsewhere, &edited] {
		GrantsFile::persist_external_agents(&path, text, vec![agent()], TrustChannel::Cli)
			.expect("persist");
	}
	let held = |text: &WorkflowText| {
		GrantsFile::read(&path)
			.expect("read")
			.authorizes_external(text, &agent())
	};
	assert!(!held(&text()), "the earlier answer is gone");
	assert!(held(&edited) && held(&deploy) && held(&elsewhere));

	let work = text().workspace;
	assert_eq!(GrantsFile::revoke_external_agents(&path, &work, Some("ship")).expect("revoke"), 1);
	assert!(!held(&edited) && held(&deploy) && held(&elsewhere));
	assert_eq!(GrantsFile::revoke_external_agents(&path, &work, None).expect("revoke"), 1);
	assert!(!held(&deploy) && held(&elsewhere));
}

/// A store that the project could have written authorizes nothing, also when a
/// link leads there.
#[test]
fn a_store_inside_the_project_does_not_count() {
	let scratch = tempfile::tempdir().expect("scratch");
	let root = scratch.path().canonicalize().expect("canonical");
	let project = root.join("project");
	let inside = project.join("data");
	let outside = root.join("data");
	fs::create_dir_all(inside.join("ext")).expect("inside");
	fs::create_dir_all(&outside).expect("outside");
	assert!(store_is_outside(&outside, &project));
	assert!(!store_is_outside(&inside, &project));
	#[cfg(unix)]
	{
		let planted = inside.join("ext/grants.toml");
		fs::write(&planted, "").expect("planted");
		let store = grants_path(&outside);
		fs::create_dir_all(store.parent().expect("parent")).expect("store");
		std::os::unix::fs::symlink(&planted, &store).expect("link");
		assert!(!store_is_outside(&outside, &project));
	}
}
