#![cfg(unix)]

//! ADR 0052 / ADR 0081 routing gate: with BOTH first-party delegates loaded,
//! an `exec` request selected by profile reaches its own backend and never the
//! other one.
//!
//! Each delegate mounts its leaves under its own family root (ADR 0081, owner
//! decision 2026-12-10): `omp.buildbuddy` under `exec_buildbuddy`, `omp.e2b`
//! under `exec_e2b`. The host selects the delegate by exact family match
//! against `sv_exec_remote_profile` (`ExecutionSettings::delegate`), and the
//! delegate's leaf path comes from its parent (`DelegateParent::leaf_path`). So
//! the profile decides which root a call names, and each root has exactly one
//! claimant.
//!
//! The probe is `describe`: static data, no network, and a marker that names
//! its backend (`"backend": "e2b"` or `"backend": "buildbuddy"`). Each case
//! asserts the marker of the backend it expects, and that the other backend's
//! marker is absent from the answer.
//!
//! Cases, as the PR #965 gate defines them:
//! - (a) profile `e2b` reaches the E2B delegate, never BuildBuddy.
//! - (b) profile `buildbuddy` reaches the BuildBuddy delegate, never E2B.
//! - (c) both load orders, for both profiles.
//! - (d) no profile set (the default `reapi`): documented, not invented. The
//!   host builds no delegate and takes the REAPI path. The device surface has
//!   no profile to consult: each family root answers for its own backend, and
//!   the retired shared root `exec` is refused.

use std::{fs, path::Path, time::Duration};

use omp_core::Str;
use omp_driver::{
	delegated_backend::DelegateParent,
	discovery::native::AdmittedNativeExtension,
	exec_composer::{
		ExecutionSettings, SV_EXEC_REMOTE_ENDPOINT, SV_EXEC_REMOTE_IMAGE, SV_EXEC_REMOTE_PROFILE,
	},
};
use omp_e2e::{
	Result, error,
	support::{InProcessEnvHarness, OperatorHome, Scratch, runs_user_extension_hosts, within},
};
use omp_proto::env::v1::InvokeDevice;

const EXTENSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const BUILDBUDDY: (&str, &str) = ("buildbuddy", "omp.buildbuddy");
const E2B: (&str, &str) = ("e2b", "omp.e2b");
const STEP_LIMIT: Duration = Duration::from_secs(60);
const SETTLE_ATTEMPTS: usize = 40;
const SETTLE_PAUSE: Duration = Duration::from_millis(250);

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
	fs::create_dir_all(to)
		.map_err(|source| error(format!("creating {}: {source}", to.display())))?;
	for entry in
		fs::read_dir(from).map_err(|source| error(format!("reading {}: {source}", from.display())))?
	{
		let entry = entry.map_err(|source| error(format!("reading an entry: {source}")))?;
		let name = entry.file_name();
		if name == "__pycache__" || name == "tests" {
			continue;
		}
		let target = to.join(&name);
		let file_type = entry
			.file_type()
			.map_err(|source| error(format!("reading a file type: {source}")))?;
		if file_type.is_dir() {
			copy_tree(&entry.path(), &target)?;
		} else {
			fs::copy(entry.path(), &target)
				.map_err(|source| error(format!("copying {}: {source}", entry.path().display())))?;
		}
	}
	Ok(())
}

/// Admits both first-party packages in ONE production admission pass over one
/// operator home, the way a real operator home loads them. `None` where a user
/// extension's host cannot run here.
async fn admit_both(
	order: [(&str, &str); 2],
) -> Result<Option<(OperatorHome, Vec<AdmittedNativeExtension>, InProcessEnvHarness)>> {
	if !runs_user_extension_hosts("P9 exec profile routing")? {
		return Ok(None);
	}
	let operator = OperatorHome::new()?;
	let scratch = Scratch::new()?;
	let project = scratch.project().to_path_buf();
	for (package, id) in order {
		copy_tree(&Path::new(EXTENSIONS).join(package), &operator.extension_root().join(id))?;
	}
	let ids = order.map(|(_, id)| id);
	let admitted = operator.admit_all(&project, &ids)?;
	let harness = InProcessEnvHarness::spawn_with_admitted_extensions(scratch, &admitted).await?;
	Ok(Some((operator, admitted, harness)))
}

/// Sets `sv_exec_remote_profile` to `profile` and reads the delegate it selects
/// from the parents the admitted extensions declare. The profile is the only
/// input that differs between cases.
fn selected_delegate(
	admitted: &[AdmittedNativeExtension],
	profile: Option<&str>,
) -> Result<Option<DelegateParent>> {
	let specs = admitted
		.iter()
		.map(|extension| extension.spec.clone())
		.collect::<Vec<_>>();
	let parents = DelegateParent::declared_by(&specs);
	let ctx = omp_con::Ctx::new();
	SV_EXEC_REMOTE_ENDPOINT
		.set(&ctx, Str::new_static("grpcs://example.com"))
		.map_err(|source| error(format!("setting the endpoint: {source:?}")))?;
	SV_EXEC_REMOTE_IMAGE
		.set(
			&ctx,
			Str::new_static(
				"image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			),
		)
		.map_err(|source| error(format!("setting the image: {source:?}")))?;
	if let Some(profile) = profile {
		SV_EXEC_REMOTE_PROFILE
			.set(&ctx, Str::new(profile))
			.map_err(|source| error(format!("setting the profile: {source:?}")))?;
	}
	let settings = ExecutionSettings::generic(&ctx)
		.map_err(|source| error(format!("resolving execution settings: {source:?}")))?;
	Ok(settings.delegate(&parents).cloned())
}

/// Calls one leaf through `InvokeDevice` and returns its answer, retrying while
/// the leaf is not mounted yet (both hooks mount while the Environment opens).
async fn describe(
	harness: &InProcessEnvHarness,
	path: &str,
	rev: &str,
	tag: &str,
) -> Result<String> {
	let mut last = String::new();
	for attempt in 0..SETTLE_ATTEMPTS {
		let request = InvokeDevice {
			invocation_id: format!("p9-routing-{tag}-{attempt}"),
			path: path.to_owned(),
			rev: rev.to_owned(),
			deadline_ms: 30_000,
			args: bytes::Bytes::from_static(b"{}"),
			..InvokeDevice::default()
		};
		let outcome =
			within("invoke device", STEP_LIMIT, harness.client().invoke_device(request)).await?;
		match outcome {
			Ok(result) => {
				last = String::from_utf8_lossy(&result.result_json).into_owned();
				return Ok(last);
			},
			Err(failure) => {
				last = format!("{failure:?}");
				if !last.contains("NotFound") {
					return Err(error(format!("{path} refused: {last}")));
				}
			},
		}
		tokio::time::sleep(SETTLE_PAUSE).await;
	}
	Err(error(format!("{path} never mounted; last answer: {last}")))
}

/// Calls one path once and returns the server's refusal, so a path the client
/// may not reach shows its reason. An answer here is a failure of the case.
async fn refusal_of(harness: &InProcessEnvHarness, path: &str, rev: &str) -> Result<String> {
	let request = InvokeDevice {
		invocation_id: format!("p9-routing-refusal-{}", path.replace('/', "-")),
		path: path.to_owned(),
		rev: rev.to_owned(),
		deadline_ms: 30_000,
		args: bytes::Bytes::from_static(b"{}"),
		..InvokeDevice::default()
	};
	let outcome =
		within("invoke device", STEP_LIMIT, harness.client().invoke_device(request)).await?;
	match outcome {
		Ok(result) => Err(error(format!(
			"{path} answered instead of being refused: {}",
			String::from_utf8_lossy(&result.result_json)
		))),
		Err(failure) => Ok(format!("{failure:?}")),
	}
}

/// The claim the registry holds for one device root, as
/// `"winner=<claimant> rev=<family>.<n> shadowed=[...]"`. Evidence only: it
/// names the extension the resolver picked, so a wrong winner is visible.
fn exec_claim(harness: &InProcessEnvHarness, root: &str) -> String {
	let registry = harness.server().registry();
	match registry.claim(root) {
		Some(claim) => {
			let shadowed = claim
				.shadowed
				.iter()
				.map(|shadow| format!("{}@{}.{}", shadow.claimant, shadow.rev.family, shadow.rev.n))
				.collect::<Vec<_>>()
				.join(", ");
			format!(
				"winner={} rev={}.{} shadowed=[{}]",
				claim.claimant, claim.rev.family, claim.rev.n, shadowed
			)
		},
		None => format!("no claim for `{root}`"),
	}
}

/// The backend a device answer names: its top-level `backend` key. The frame
/// carries compact JSON, so the key is read as JSON and not matched as text.
fn backend_of(answer: &str) -> Result<String> {
	let value: serde_json::Value = serde_json::from_str(answer)
		.map_err(|source| error(format!("the answer is not JSON ({source}): {answer}")))?;
	value
		.get("backend")
		.and_then(serde_json::Value::as_str)
		.map(str::to_owned)
		.ok_or_else(|| error(format!("the answer names no backend: {answer}")))
}

/// Asserts that `answer` names exactly `expected` as its backend.
fn assert_routed_to(answer: &str, expected: &str, case: &str) -> Result<()> {
	let backend = backend_of(answer)?;
	if backend != expected {
		return Err(error(format!(
			"{case}: expected backend `{expected}`, got `{backend}`: {answer}"
		)));
	}
	Ok(())
}

#[tokio::test]
async fn case_a_profile_e2b_reaches_only_the_e2b_delegate() -> Result<()> {
	let Some((_operator, admitted, harness)) = admit_both([BUILDBUDDY, E2B]).await? else {
		return Ok(());
	};
	let delegate = selected_delegate(&admitted, Some("e2b"))?
		.ok_or_else(|| error("profile `e2b` selected no admitted delegate"))?;
	assert_eq!(delegate.family(), "e2b", "profile `e2b` must select the e2b parent");
	assert_eq!(delegate.revision().as_str(), "e2b.1");
	let path = delegate.leaf_path("describe");
	assert_eq!(path, "exec_e2b/describe");
	let answer = describe(&harness, &path, delegate.revision().as_str(), "a").await?;
	let claim = exec_claim(&harness, "exec_e2b");
	assert_routed_to(&answer, "e2b", &format!("case a [{claim}]"))
}

#[tokio::test]
async fn case_b_profile_buildbuddy_reaches_only_the_buildbuddy_delegate() -> Result<()> {
	let Some((_operator, admitted, harness)) = admit_both([BUILDBUDDY, E2B]).await? else {
		return Ok(());
	};
	let delegate = selected_delegate(&admitted, Some("buildbuddy"))?
		.ok_or_else(|| error("profile `buildbuddy` selected no admitted delegate"))?;
	assert_eq!(delegate.family(), "buildbuddy", "profile `buildbuddy` must select that parent");
	assert_eq!(delegate.revision().as_str(), "buildbuddy.1");
	let path = delegate.leaf_path("describe");
	assert_eq!(path, "exec_buildbuddy/describe");
	let answer = describe(&harness, &path, delegate.revision().as_str(), "b").await?;
	let claim = exec_claim(&harness, "exec_buildbuddy");
	assert_routed_to(&answer, "buildbuddy", &format!("case b [{claim}]"))
}

#[tokio::test]
async fn case_c_both_load_orders_route_each_profile_to_its_own_backend() -> Result<()> {
	for order in [[BUILDBUDDY, E2B], [E2B, BUILDBUDDY]] {
		for (profile, backend) in [("e2b", "e2b"), ("buildbuddy", "buildbuddy")] {
			let Some((_operator, admitted, harness)) = admit_both(order).await? else {
				return Ok(());
			};
			let case = format!("case c (load order {:?}, profile {profile})", order.map(|o| o.1));
			let delegate = selected_delegate(&admitted, Some(profile))?
				.ok_or_else(|| error(format!("{case}: no delegate selected")))?;
			assert_eq!(delegate.family(), profile, "{case}: wrong parent selected");
			let path = delegate.leaf_path("describe");
			let answer =
				describe(&harness, &path, delegate.revision().as_str(), &format!("c-{profile}"))
					.await?;
			assert_routed_to(&answer, backend, &case)?;
		}
	}
	Ok(())
}

/// Documents case (d). With no profile set the host uses the default `reapi`,
/// which no admitted parent names, so `delegate` is `None` and the REAPI path
/// takes the call. The device surface has no profile, so it is addressed by
/// root: each family root answers for its own backend, and the retired shared
/// root `exec` is refused by the client allow-list.
#[tokio::test]
async fn case_d_no_profile_selects_reapi_and_each_root_answers_for_itself() -> Result<()> {
	let Some((_operator, admitted, harness)) = admit_both([BUILDBUDDY, E2B]).await? else {
		return Ok(());
	};
	let delegate = selected_delegate(&admitted, None)?;
	assert!(
		delegate.is_none(),
		"with no profile set the default `reapi` must select no delegate, got {delegate:?}"
	);
	let buildbuddy = describe(&harness, "exec_buildbuddy/describe", "buildbuddy.1", "d-bb").await?;
	assert_routed_to(&buildbuddy, "buildbuddy", "case d (exec_buildbuddy root)")?;
	let e2b = describe(&harness, "exec_e2b/describe", "e2b.1", "d-e2b").await?;
	assert_routed_to(&e2b, "e2b", "case d (exec_e2b root)")?;
	let retired = refusal_of(&harness, "exec/describe", "buildbuddy.1").await?;
	assert!(
		retired.contains("the device root is not invocable by a client"),
		"the retired shared `exec` root must be refused: {retired}"
	);
	let buildbuddy_claim = exec_claim(&harness, "exec_buildbuddy");
	assert!(
		buildbuddy_claim.starts_with("winner=omp.buildbuddy "),
		"exec_buildbuddy must be claimed by omp.buildbuddy: {buildbuddy_claim}"
	);
	let e2b_claim = exec_claim(&harness, "exec_e2b");
	assert!(
		e2b_claim.starts_with("winner=omp.e2b "),
		"exec_e2b must be claimed by omp.e2b: {e2b_claim}"
	);
	Ok(())
}
