#![cfg(unix)]

//! Reproduces the first P1 of the PR #720 review: the delegated backend sends
//! `exec_buildbuddy/start` as a top-level `InvokeTool`, and the server cannot
//! route it.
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
//! Two more tests cover what comes before and after that call. The extension
//! mounts its five `exec` leaves when the Environment opens, and the shell's
//! `dyn` builtin resolves them but cannot run one: the leaf's path never
//! reaches the extension (draft ADR 0081, "What S1 found"). Turn that last
//! test around when a route that dispatches a mounted worker leaf exists.
//!
//! It runs where a user extension's host has a sandbox backend (Seatbelt on
//! macOS, Bubblewrap on Linux), fails where that backend is unavailable, and
//! skips on other hosts.

use std::{
	fs,
	path::{Path, PathBuf},
	time::Duration,
};

use omp_core::{EnvPath, Str};
use omp_e2e::{
	Context as _, Result, error,
	support::{InProcessEnvHarness, OperatorHome, Scratch, runs_user_extension_hosts, within},
};
use omp_env::ExecEvent;
use omp_proto::env::v1::{ExecRequest, InvokeDevice, InvokeTool, OpenSessionRequest, Script};
use url::Url;

const EXTENSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const EXTENSION_ID: &str = "omp.buildbuddy";
const STEP_LIMIT: Duration = Duration::from_secs(60);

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
///
/// The operator home is returned with the harness and must outlive it: the
/// extension is linked from there, and removing the directory makes the host's
/// link watcher try a hot reload that fails and takes the extension down.
async fn admitted_harness() -> Result<Option<(OperatorHome, InProcessEnvHarness)>> {
	admit_package("buildbuddy", EXTENSION_ID).await
}

/// [`admitted_harness`] for any first-party package under `extensions/`.
async fn admit_package(
	package: &str,
	id: &str,
) -> Result<Option<(OperatorHome, InProcessEnvHarness)>> {
	if !runs_user_extension_hosts("P9 delegated route")? {
		return Ok(None);
	}
	let operator = OperatorHome::new()?;
	let scratch = Scratch::new()?;
	let project = scratch.project().to_path_buf();
	let root: PathBuf = operator.extension_root().join(id);
	copy_tree(&Path::new(EXTENSIONS).join(package), &root)?;
	// The shipped manifest is admitted as it is: `operator.admit` fails if native
	// admission rejects it, which is how this test would notice the `[requires]`
	// table (removed by `a9578811a7`) coming back.
	let admission = operator.admit(&project, id)?;
	let harness =
		InProcessEnvHarness::spawn_with_admitted_extension(scratch, &admission.extension).await?;
	Ok(Some((operator, harness)))
}

#[tokio::test]
async fn a_top_level_invoke_of_an_exec_leaf_is_not_found_today() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
		return Ok(());
	};
	let registry = harness.server().registry();

	// The leaves are device leaves, not tool identities. The parent `exec` is a
	// tool identity now that the extension loads (its handler only refuses), so
	// it is not part of this finding.
	for name in [
		"exec_buildbuddy/describe",
		"exec_buildbuddy/start",
		"exec_buildbuddy/poll",
		"exec_buildbuddy/get_log",
	] {
		assert!(
			registry.live_identity(name).is_none(),
			"`{name}` is a live tool identity, so the finding no longer holds and this test must be \
			 turned around"
		);
	}

	// The call `DelegatedBackend::call_device` makes, for every operation it uses.
	for leaf in [
		"exec_buildbuddy/describe",
		"exec_buildbuddy/start",
		"exec_buildbuddy/poll",
		"exec_buildbuddy/get_log",
	] {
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

/// The shipped extension mounts its five `exec` leaves when the Environment
/// opens.
///
/// This was red for four reasons stacked on each other, each hiding the next:
/// the dynamic parent `exec` was published as a tool with no availability row,
/// so the registry drifted from the manifest and the host was contained at
/// FREEZE; `seal_hooks` looked the manifest's hook row up upper-cased while the
/// registry and the first-party manifests spell it lower-case; the
/// `extension_activate` handler took one parameter where the host passes two;
/// and the host answered the mount with a catalog row the SDK rejects (a trust
/// tier where a device tier belongs, and no provenance generation). Draft ADR
/// 0081 first read this as "nothing activates the extension", which was wrong.
#[tokio::test]
async fn the_shipped_extension_mounts_its_exec_leaves() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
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
	// `--help` resolves the leaf and prints its schema without running it.
	for leaf in ["describe", "start", "poll", "get_log", "cancel"] {
		let command = format!("dyn exec_buildbuddy/{leaf} --help");
		let mut output = String::new();
		let mut found = false;
		for _ in 0..40 {
			output = shell(&harness, &session, &command).await?;
			if !output.contains("unknown MCP device") {
				found = true;
				break;
			}
			tokio::time::sleep(Duration::from_millis(250)).await;
		}
		if !found {
			return Err(error(format!("`{command}` never found the leaf; last output: {output}")));
		}
	}
	Ok(())
}

/// A shell `dyn` call runs a mounted worker leaf in the extension, not the
/// parent's refusing handler. `exec_buildbuddy/describe` answers from static
/// data and sends nothing over the network.
///
/// This was red because `WorkerDeviceInvoker` opened the worker call by the
/// parent's name and revision alone: `ExtHostToolCall` had no leaf path, so
/// the call reached the parent's tool handler, which refuses ("is a dynamic
/// device parent").
#[tokio::test]
async fn a_shell_dyn_call_runs_the_mounted_exec_leaf() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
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
	let mut output = String::new();
	for _ in 0..40 {
		output = shell(&harness, &session, "dyn exec_buildbuddy/describe").await?;
		if !output.contains("unknown MCP device") {
			break;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	assert!(
		output.contains("\"backend\"") && output.contains("buildbuddy"),
		"`dyn exec_buildbuddy/describe` did not reach the extension's leaf handler (it answers with \
		 `\"backend\": \"buildbuddy\"`); got: {output}"
	);
	Ok(())
}

/// Opens a session on `harness` and runs `command` in it, retrying while the
/// leaf it names is not mounted yet (the hook mounts leaves while the
/// Environment opens, so a short window is allowed). Returns the last output.
async fn dyn_when_mounted(harness: &InProcessEnvHarness, command: &str) -> Result<String> {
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
	let mut output = String::new();
	for _ in 0..40 {
		output = shell(harness, &session, command).await?;
		if !output.contains("unknown MCP device") {
			break;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	Ok(output)
}

/// The `ci` and `forge` first-party extensions load beside the native `ci` and
/// `forge` tools, mount every leaf they declare under their own root
/// (`ci_host`, `forge_host`), and a leaf called with no arguments reaches the
/// real handler, which refuses the missing argument by name. That needs no
/// network and no provider.
///
/// They used to declare their parent as `ci` and `forge`, the names of the
/// native tools, and production registry assembly rejects a second tool of the
/// same name, which stopped the whole Environment from opening
/// (`duplicate production tool name`).
#[tokio::test]
async fn the_ci_and_forge_extensions_mount_and_run_their_leaves() -> Result<()> {
	let cases: [(&str, &str, &str, &[&str], &str, &str); 2] = [
		(
			"ci",
			"omp.ci",
			"ci_host",
			&["capabilities", "status", "log_stream"],
			"dyn ci_host/status",
			"args.run must be an object",
		),
		(
			"forge",
			"omp.forge",
			"forge_host",
			&[
				"repo_view",
				"change_request_view",
				"issue_view",
				"change_request_diff",
				"list_comments",
				"change_request_create",
				"issue_create",
				"search_change_requests",
				"search_issues",
				"change_request_checkout",
				"change_request_push",
			],
			"dyn forge_host/repo_view",
			"args.repo must be an object",
		),
	];
	for (package, id, root, leaves, probe, refusal) in cases {
		let Some((_operator, harness)) = admit_package(package, id).await? else {
			return Ok(());
		};
		// No arguments: every one of these handlers validates its arguments before
		// it does anything else, so the call refuses by name and sends nothing. The
		// parent root is itself a device, so `--help` would not tell a mounted leaf
		// from a missing one.
		for leaf in leaves {
			let command = format!("dyn {root}/{leaf}");
			let output = dyn_when_mounted(&harness, &command).await?;
			if output.contains("unknown MCP device")
				|| output.contains("ambiguous host device")
				|| !output.contains("Python callback failed")
			{
				return Err(error(format!(
					"`{command}` did not reach the extension's handler; got: {output}"
				)));
			}
		}
		let output = dyn_when_mounted(&harness, probe).await?;
		if !output.contains(refusal) {
			return Err(error(format!(
				"`{probe}` did not reach the extension's handler (expected it to refuse with \
				 `{refusal}`); got: {output}"
			)));
		}
	}
	Ok(())
}

/// Calls `path` through the `InvokeDevice` frame, retrying while the leaf is
/// not mounted yet (the hook mounts leaves while the Environment opens).
/// Returns the last answer.
async fn invoke_device_when_mounted(
	harness: &InProcessEnvHarness,
	path: &str,
	args: &str,
) -> Result<Result<omp_proto::env::v1::DeviceResult, omp_env::ClientError>> {
	let mut answer = None;
	for attempt in 0..40 {
		let request = InvokeDevice {
			invocation_id: format!("p9-device-{}-{attempt}", path.replace('/', "-")),
			path: path.to_owned(),
			rev: "buildbuddy.1".to_owned(),
			deadline_ms: 0,
			args: bytes::Bytes::from(args.to_owned()),
			..InvokeDevice::default()
		};
		let outcome =
			within("invoke device", STEP_LIMIT, harness.client().invoke_device(request)).await?;
		let mounted = !matches!(&outcome, Err(error) if format!("{error:?}").contains("NotFound"));
		answer = Some(outcome);
		if mounted {
			break;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	answer.ok_or_else(|| error("the device was never called"))
}

/// A client reaches a mounted exec leaf through the `InvokeDevice` frame. The
/// call is accepted and reaches the extension's handler:
/// `exec_buildbuddy/describe` answers from static data with `"backend":
/// "buildbuddy"` and sends nothing over the network.
///
/// Until this frame existed, `InvokeTool { name: "exec_buildbuddy/describe" }`
/// was `NotFound`, because leaves are device leaves and not tool identities
/// (ADR 0081, option B).
#[tokio::test]
async fn an_invoke_device_frame_runs_the_exec_leaf() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
		return Ok(());
	};
	let result = invoke_device_when_mounted(&harness, "exec_buildbuddy/describe", "{}")
		.await?
		.context("InvokeDevice exec_buildbuddy/describe")?;
	let text = String::from_utf8_lossy(&result.result_json).into_owned();
	assert!(
		text.contains("\"backend\"") && text.contains("buildbuddy"),
		"`InvokeDevice exec_buildbuddy/describe` did not reach the extension's leaf handler (it \
		 answers with `\"backend\": \"buildbuddy\"`); got: {text}"
	);
	Ok(())
}

/// The frame is fail closed: a client may invoke only the device roots the
/// server lists (`exec`), and a root off the list is refused before the path is
/// looked up, so a refusal does not say whether the leaf exists.
#[tokio::test]
async fn an_invoke_device_frame_refuses_a_root_that_is_not_listed() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
		return Ok(());
	};
	for path in ["eval/anything", "ci_host/status", "nothing/at_all"] {
		let request = InvokeDevice {
			invocation_id: format!("p9-device-refused-{}", path.replace('/', "-")),
			path: path.to_owned(),
			rev: "buildbuddy.1".to_owned(),
			deadline_ms: 0,
			args: bytes::Bytes::from_static(b"{}"),
			..InvokeDevice::default()
		};
		let outcome =
			within("invoke device", STEP_LIMIT, harness.client().invoke_device(request)).await?;
		let text = format!("{outcome:?}");
		assert!(
			text.contains("PermissionDenied"),
			"`InvokeDevice {{ path: {path:?} }}` was expected to be PermissionDenied, got {text}"
		);
	}
	Ok(())
}

/// A grant narrowed with `deny_devices` cannot invoke a device, even one the
/// server lists and that is mounted. The flag only narrows authority, as
/// `deny_pty` does.
#[tokio::test]
async fn a_client_with_a_devices_denied_grant_cannot_invoke_a_device() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
		return Ok(());
	};
	// Wait until the leaf is mounted, so the refusal below cannot be a miss.
	invoke_device_when_mounted(&harness, "exec_buildbuddy/describe", "{}")
		.await?
		.context("InvokeDevice exec_buildbuddy/describe before the grant is narrowed")?;
	let denied = harness
		.client()
		.with_invocation_grant(omp_env::InvocationGrant::unrestricted().deny_devices());
	let request = InvokeDevice {
		invocation_id: "p9-device-denied".to_owned(),
		path: "exec_buildbuddy/describe".to_owned(),
		rev: "buildbuddy.1".to_owned(),
		args: bytes::Bytes::from_static(b"{}"),
		..InvokeDevice::default()
	};
	let outcome = within("invoke device", STEP_LIMIT, denied.invoke_device(request)).await?;
	let text = format!("{outcome:?}");
	assert!(
		text.contains("PermissionDenied") && text.contains("denied by the authenticated"),
		"a devices-denied grant was expected to be PermissionDenied, got {text}"
	);
	Ok(())
}

/// Arguments that are not JSON are refused before the leaf is touched.
#[tokio::test]
async fn an_invoke_device_frame_refuses_arguments_that_are_not_json() -> Result<()> {
	let Some((_operator, harness)) = admitted_harness().await? else {
		return Ok(());
	};
	invoke_device_when_mounted(&harness, "exec_buildbuddy/describe", "{}")
		.await?
		.context("InvokeDevice exec_buildbuddy/describe before the bad call")?;
	let request = InvokeDevice {
		invocation_id: "p9-device-bad-args".to_owned(),
		path: "exec_buildbuddy/describe".to_owned(),
		rev: "buildbuddy.1".to_owned(),
		args: bytes::Bytes::from_static(b"{not json"),
		..InvokeDevice::default()
	};
	let outcome =
		within("invoke device", STEP_LIMIT, harness.client().invoke_device(request)).await?;
	let text = format!("{outcome:?}");
	assert!(
		text.contains("InvalidArgument"),
		"arguments that are not JSON were expected to be InvalidArgument, got {text}"
	);
	Ok(())
}
