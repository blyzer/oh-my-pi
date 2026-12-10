#![cfg(unix)]

//! ADR 0052 / ADR 0081 routing gate: with BOTH first-party delegates loaded,
//! an `exec` request selected by profile reaches its own backend and never the
//! other one.
//!
//! `omp.buildbuddy` and `omp.e2b` each declare the same `exec` device root
//! (`kind = "soft"`, `failure = "fail-closed"`), one under the family
//! `buildbuddy` and one under `e2b`. The host selects the delegate by exact
//! family match against `sv_exec_remote_profile`
//! (`ExecutionSettings::delegate`). The device call itself carries only
//! `exec/<op>` and the parent revision, so the resolver has to pick the claim
//! that owns the leaf. This test proves what the resolver does with two
//! claimants, rather than assuming it.
//!
//! The probe is `exec/describe`: static data, no network, and a marker that
//! names its backend (`"backend": "e2b"` or `"backend": "buildbuddy"`). Each
//! case asserts the marker of the backend it expects, and that the other
//! backend's marker is absent from the answer.
//!
//! Cases, as the PR #965 gate defines them:
//! - (a) profile `e2b` reaches the E2B delegate, never BuildBuddy.
//! - (b) profile `buildbuddy` reaches the BuildBuddy delegate, never E2B.
//! - (c) both load orders, for both profiles.
//! - (d) no profile set (the default `reapi`): documented, not invented. The
//!   profile names no admitted parent, so the host builds no delegate and takes
//!   the REAPI path. This probe still sends the device call and records which
//!   backend answers, so the device surface's behaviour without a profile is
//!   visible rather than assumed.
//!
//! The probe matches what `DelegatedBackend::call_device` sends: the path
//! `exec/describe`, the parent revision, a 30 s deadline and JSON arguments.
//! The profile never travels on the wire. The host picks the parent, and the
//! server routes the `exec` root to the registry's winning claim, so case (a)
//! and (b) pass only if that winner is the backend the profile selects.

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
	Context as _, Result, error,
	support::{InProcessEnvHarness, OperatorHome, Scratch, runs_user_extension_hosts, within},
};
use omp_proto::env::v1::InvokeDevice;

const EXTENSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const BUILDBUDDY: (&str, &str) = ("buildbuddy", "omp.buildbuddy");
const E2B: (&str, &str) = ("e2b", "omp.e2b");
const STEP_LIMIT: Duration = Duration::from_secs(60);
const SETTLE_ATTEMPTS: usize = 40;
const SETTLE_PAUSE: Duration = Duration::from_millis(250);

/// The backend a device answer names, read from its top-level `backend` key.
const BUILDBUDDY_MARKER: &str = "\"backend\": \"buildbuddy\"";
const E2B_MARKER: &str = "\"backend\": \"e2b\"";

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
		.set(&ctx, Str::new_static("image@sha256:abc"))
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

/// Calls `exec/describe` through the `InvokeDevice` frame, retrying while the
/// leaf is not mounted yet (both hooks mount while the Environment opens).
async fn describe(harness: &InProcessEnvHarness, rev: &str, tag: &str) -> Result<String> {
	let mut last = String::new();
	for attempt in 0..SETTLE_ATTEMPTS {
		let request = InvokeDevice {
			invocation_id: format!("p9-routing-{tag}-{attempt}"),
			path: "exec/describe".to_owned(),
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
					return Err(error(format!("exec/describe refused: {last}")));
				}
			},
		}
		tokio::time::sleep(SETTLE_PAUSE).await;
	}
	Err(error(format!("exec/describe never mounted; last answer: {last}")))
}

/// The claim the registry holds for the shared `exec` root, as
/// `"<claimant> rev=<family>.<n> shadowed=[...]"`. Evidence only: it names
/// which extension the resolver picked, so a wrong winner is visible in the
/// report.
fn exec_claim(harness: &InProcessEnvHarness) -> String {
	let registry = harness.server().registry();
	match registry.claim("exec") {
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
		None => "no claim for `exec`".to_owned(),
	}
}

/// Asserts that `answer` names `expected` and not the other backend.
fn assert_routed_to(answer: &str, expected: &str, other: &str, case: &str) -> Result<()> {
	if !answer.contains(expected) {
		return Err(error(format!("{case}: expected `{expected}` in the answer; got: {answer}")));
	}
	if answer.contains(other) {
		return Err(error(format!("{case}: the other backend answered: {answer}")));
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
	let answer = describe(&harness, "e2b.1", "a").await?;
	let claim = exec_claim(&harness);
	assert_routed_to(&answer, E2B_MARKER, BUILDBUDDY_MARKER, &format!("case a [{claim}]"))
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
	let answer = describe(&harness, "buildbuddy.1", "b").await?;
	let claim = exec_claim(&harness);
	assert_routed_to(&answer, BUILDBUDDY_MARKER, E2B_MARKER, &format!("case b [{claim}]"))
}

#[tokio::test]
async fn case_c_both_load_orders_route_each_profile_to_its_own_backend() -> Result<()> {
	for order in [[BUILDBUDDY, E2B], [E2B, BUILDBUDDY]] {
		for (profile, marker, other) in
			[("e2b", E2B_MARKER, BUILDBUDDY_MARKER), ("buildbuddy", BUILDBUDDY_MARKER, E2B_MARKER)]
		{
			let Some((_operator, admitted, harness)) = admit_both(order).await? else {
				return Ok(());
			};
			let case = format!("case c (load order {:?}, profile {profile})", order.map(|o| o.1));
			let delegate = selected_delegate(&admitted, Some(profile))?
				.ok_or_else(|| error(format!("{case}: no delegate selected")))?;
			assert_eq!(delegate.family(), profile, "{case}: wrong parent selected");
			let answer =
				describe(&harness, delegate.revision().as_str(), &format!("c-{profile}")).await?;
			assert_routed_to(&answer, marker, other, &case)?;
		}
	}
	Ok(())
}

/// Documents case (d). With no profile set the host uses the default `reapi`,
/// which no admitted parent names, so `delegate` is `None` and the REAPI path
/// takes the call. The device surface is still reachable for `exec/describe`
/// and is recorded here so a change in either answer is visible.
#[tokio::test]
async fn case_d_no_profile_selects_reapi_and_the_device_surface_is_recorded() -> Result<()> {
	let Some((_operator, admitted, harness)) = admit_both([BUILDBUDDY, E2B]).await? else {
		return Ok(());
	};
	let delegate = selected_delegate(&admitted, None)?;
	assert!(
		delegate.is_none(),
		"with no profile set the default `reapi` must select no delegate, got {delegate:?}"
	);
	let answer = describe(&harness, "", "d").await?;
	let claim = exec_claim(&harness);
	let names_e2b = answer.contains(E2B_MARKER);
	let names_buildbuddy = answer.contains(BUILDBUDDY_MARKER);
	// The device surface has no profile to consult, so its answer is whichever
	// claimant the resolver picked. It must name exactly one backend, and that
	// backend must be the claim the registry holds.
	if names_e2b == names_buildbuddy {
		return Err(error(format!("case d [{claim}]: expected exactly one backend, got: {answer}")));
	}
	let winner = if names_e2b { "e2b" } else { "buildbuddy" };
	let winning_claimant = claim.split(" rev=").next().unwrap_or_default();
	if !winning_claimant.contains(winner) {
		return Err(error(format!(
			"case d: the answer came from `{winner}` but the claim is {claim}"
		)));
	}
	Ok(())
}
