#![cfg(unix)]

//! Reproduces the first P1 of the PR #720 review: the delegated backend sends
//! `exec/start` as a top-level `InvokeTool`, and the server cannot route it.
//!
//! `DelegatedBackend::call_device` opens `InvokeTool { name: "exec/<op>", rev:
//! "buildbuddy.1" }`. The server resolves that name against
//! `Registry::live_identity`. The BuildBuddy extension's leaves are device
//! leaves, mounted by `mount_many` into the device catalog on activation, and
//! the client protocol has no frame that invokes a mounted device leaf (device
//! calls reach `DevicesHost` as `ShellDyn`, from inside a session).
//!
//! This installs the real `extensions/buildbuddy` package as a user extension,
//! admits it through the production driver and makes that call. It pins what
//! happens today. When a route for delegated device leaves exists, this test is
//! the one to turn around: assert the call is accepted.
//!
//! A second test pins the step before routing: nothing a client can do today
//! activates the lazy `exec` surface, so no leaf is mounted for a route to find
//! (draft ADR 0081, "What S1 found"). Turn it around when an activation step
//! exists.
//!
//! It skips off macOS, where a user extension's host needs Seatbelt.

use std::{
	fs,
	path::{Path, PathBuf},
	time::Duration,
};

use omp_core::{EnvPath, Str};
use omp_e2e::{
	Context as _, Result, error,
	support::{InProcessEnvHarness, OperatorHome, Scratch, within},
};
use omp_env::ExecEvent;
use omp_proto::env::v1::{ExecRequest, InvokeTool, OpenSessionRequest, Script};
use url::Url;

const EXTENSION_SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions/buildbuddy");
const EXTENSION_ID: &str = "omp.buildbuddy";
const STEP_LIMIT: Duration = Duration::from_secs(60);

fn runs_user_extension_hosts() -> Result<bool> {
	if !cfg!(target_os = "macos") {
		eprintln!("P9 delegated route skipped: a user extension's host needs Seatbelt (macOS only)");
		return Ok(false);
	}
	if let Some(failure) = omp_sandbox::backend_status(omp_sandbox::Backend::Seatbelt).failure() {
		return Err(error(format!("P9 delegated route needs Seatbelt: {failure} ({failure:?})")));
	}
	Ok(true)
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
	fs::create_dir_all(to).context("creating a destination directory")?;
	for entry in fs::read_dir(from).context("reading a source directory")? {
		let entry = entry.context("reading a directory entry")?;
		let name = entry.file_name();
		if name == "__pycache__" || name == "tests" {
			continue;
		}
		let target = to.join(&name);
		if entry.file_type().context("reading a file type")?.is_dir() {
			copy_tree(&entry.path(), &target)?;
		} else {
			fs::copy(entry.path(), &target).context("copying a file")?;
		}
	}
	Ok(())
}

/// Admits the real `extensions/buildbuddy` package through the production
/// driver and starts an in-process Environment around it. `None` where a user
/// extension's host cannot run.
async fn admitted_harness() -> Result<Option<InProcessEnvHarness>> {
	if !runs_user_extension_hosts()? {
		return Ok(None);
	}
	let operator = OperatorHome::new()?;
	let scratch = Scratch::new()?;
	let project = scratch.project().to_path_buf();
	let root: PathBuf = operator.extension_root().join(EXTENSION_ID);
	copy_tree(Path::new(EXTENSION_SRC), &root)?;
	// The shipped manifest is admitted as it is: `operator.admit` fails if native
	// admission rejects it, which is how this test would notice the `[requires]`
	// table (removed by `a9578811a7`) coming back.
	let admission = operator.admit(&project, EXTENSION_ID)?;
	let harness =
		InProcessEnvHarness::spawn_with_admitted_extension(scratch, &admission.extension).await?;
	Ok(Some(harness))
}

#[tokio::test]
async fn a_top_level_invoke_of_an_exec_leaf_is_not_found_today() -> Result<()> {
	let Some(harness) = admitted_harness().await? else {
		return Ok(());
	};
	let registry = harness.server().registry();

	for name in ["exec", "exec/describe", "exec/start", "exec/poll", "exec/get_log"] {
		assert!(
			registry.live_identity(name).is_none(),
			"`{name}` is a live tool identity, so the finding no longer holds and this test must be \
			 turned around"
		);
	}
	let mounted = registry
		.devices()
		.map(|device| device.name.to_string())
		.collect::<Vec<_>>();
	assert!(
		!mounted.iter().any(|name| name == "exec"),
		"`exec` is mounted before anything activated the extension: {mounted:?}"
	);

	// The call `DelegatedBackend::call_device` makes, for every operation it uses.
	for leaf in ["exec/describe", "exec/start", "exec/poll", "exec/get_log"] {
		let mut invocation = within(
			"open the leaf invocation",
			STEP_LIMIT,
			harness.client().invoke(InvokeTool {
				invocation_id: format!("p9-delegated-{}", leaf.replace('/', "-")),
				name: leaf.to_owned(),
				rev: "buildbuddy.1".to_owned(),
				..InvokeTool::default()
			}),
		)
		.await?
		.with_context(|| format!("opening the {leaf} invocation"))?;
		let first = within("first event", STEP_LIMIT, invocation.next_event()).await?;
		let refusal = format!("{first:?}");
		assert!(
			refusal.contains("NotFound") && refusal.contains("not registered"),
			"`InvokeTool {{ name: {leaf:?} }}` was expected to be NotFound (the finding), got \
			 {refusal}"
		);
	}
	Ok(())
}

/// Runs one shell command in `session` and returns its output.
async fn shell(
	harness: &InProcessEnvHarness,
	session: &bytes::Bytes,
	text: &str,
) -> Result<String> {
	let request = ExecRequest {
		session: session.clone(),
		source: Some(Script { text: text.to_owned(), ..Script::default() }),
		..ExecRequest::default()
	};
	let mut run = within("command start", STEP_LIMIT, harness.client().exec(request)).await??;
	let output = within("command exit", STEP_LIMIT, async {
		let mut output = Vec::new();
		loop {
			match run.next_event().await? {
				Some(ExecEvent::Output(frame)) => output.extend_from_slice(&frame.data),
				Some(ExecEvent::Exit(_)) => return Ok::<_, omp_e2e::Error>(output),
				Some(_) => {},
				None => return Err(error("the command stream ended before its exit")),
			}
		}
	})
	.await??;
	Ok(String::from_utf8_lossy(&output).into_owned())
}

/// ADR 0081's activation question, answered by what happens today: no route a
/// client has activates BuildBuddy's lazy `exec` surface, so no leaf is ever
/// mounted for any route to find. `trigger = "lazy"` means first reach, and the
/// declared parent `exec` is not a tool identity under any revision a client
/// could name; the shell's `dyn` builtin, the one path that dispatches mounted
/// leaves, finds nothing either.
///
/// Like the test above, this pins today's behaviour. A route needs an
/// activation step as well as a dispatch step; when one exists, turn this
/// around so `dyn exec/describe` answers from the real handler
/// (`"backend": "buildbuddy"`, static data, no network).
#[tokio::test]
async fn no_client_route_activates_the_lazy_exec_surface_today() -> Result<()> {
	let Some(harness) = admitted_harness().await? else {
		return Ok(());
	};
	let uri = Url::from_directory_path(harness.project())
		.map(String::from)
		.map_err(|()| error("the project path is not an absolute directory"))?;
	let cwd = EnvPath::new(Str::from(uri)).context("typed project cwd")?;
	let session = within(
		"session open",
		STEP_LIMIT,
		harness
			.client()
			.open_session(&cwd, OpenSessionRequest::default()),
	)
	.await??
	.session;

	// The declared parent, by the two revisions a client could plausibly name.
	for (n, rev) in ["buildbuddy.1", "omp.buildbuddy.1"].into_iter().enumerate() {
		let mut invocation = within(
			"open the parent invocation",
			STEP_LIMIT,
			harness.client().invoke(InvokeTool {
				invocation_id: format!("p9-delegated-parent-{n}"),
				name: "exec".to_owned(),
				rev: rev.to_owned(),
				..InvokeTool::default()
			}),
		)
		.await??;
		let first = within("first event", STEP_LIMIT, invocation.next_event()).await?;
		let refusal = format!("{first:?}");
		assert!(
			refusal.contains("NotFound") && refusal.contains("not registered"),
			"`InvokeTool {{ name: \"exec\", rev: {rev:?} }}` was expected to be NotFound (the parent \
			 is not a tool identity), got {refusal}"
		);
	}

	// Nothing mounted a leaf as a result, and the shell cannot find one.
	let mounted = harness
		.server()
		.registry()
		.devices()
		.map(|device| device.name.to_string())
		.filter(|name| name.starts_with("exec"))
		.collect::<Vec<_>>();
	assert!(
		mounted.is_empty(),
		"an `exec` device is mounted, so something activated the extension and this test must be \
		 turned around: {mounted:?}"
	);
	let output = shell(&harness, &session, "dyn exec/describe").await?;
	assert!(
		output.contains("unknown MCP device `exec/describe`"),
		"`dyn exec/describe` was expected to find no device, got: {output}"
	);
	Ok(())
}
