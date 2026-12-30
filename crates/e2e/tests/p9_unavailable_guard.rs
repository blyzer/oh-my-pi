//! P9: the environment authority refuses what an extension guards while its
//! host is gone, and stops refusing when it is back.

#![cfg(unix)]

use std::{fs, time::Duration};

use omp_agent::{LifecycleHookError, LifecycleHooks};
use omp_core::{Str, sf};
use omp_e2e::{
	Context as _, Result,
	support::{InProcessEnvHarness, PythonExtension, Scratch, within},
};
use omp_proto::toolhost::v1::HookEventId;
use serde_json::json;

const STEP: Duration = Duration::from_secs(60);

/// Lets every agent start. It loads only while `broken` is absent.
static GUARD: PythonExtension = PythonExtension::new(
	"p9_guard",
	r#"
import os
import omp

if os.path.exists(os.path.join(os.path.dirname(__file__), "broken")):
    raise RuntimeError("no policy file")

@omp.hook("subagent_spawn", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    return omp.Allow()
"#,
	&[],
)
.declaring_guards(&["subagent_spawn/review"]);

/// The refusal of an agent start, or nothing when it may start.
async fn refusal(harness: &InProcessEnvHarness) -> Result<Option<Str>> {
	let hooks = LifecycleHooks::new(harness.server().admission_gate());
	let spec = json!({ "task": "look around", "agent": "task" });
	match within(
		"the agent guard",
		STEP,
		hooks.gate(HookEventId::HookEventSubagentSpawn, spec),
	)
	.await?
	{
		Ok(_) => Ok(None),
		Err(LifecycleHookError::Denied { reason, .. }) => Ok(Some(reason)),
		Err(error) => Ok(Some(sf!("not a refusal: {error}"))),
	}
}

fn assert_names_the_way_out(refusal: Option<Str>, cause: &str) {
	let refusal = refusal.unwrap_or_default();
	for part in ["subagent_spawn/review", "p9_guard", cause, "cl_disabled_extensions [p9_guard]"] {
		assert!(refusal.contains(part), "the refusal does not hold {part:?}: {refusal:?}");
	}
}

#[tokio::test]
async fn a_quarantined_guard_refuses_what_it_covers() -> Result<()> {
	let harness = InProcessEnvHarness::spawn_with_extension(Scratch::new()?, &GUARD).await?;
	assert_eq!(refusal(&harness).await?, None, "control: the running guard lets it start");

	harness.server().quarantine_extensions(&[sf!("other")]).await;
	assert_eq!(refusal(&harness).await?, None, "control: another extension was quarantined");

	harness.server().quarantine_extensions(&[sf!("p9_guard")]).await;
	assert_names_the_way_out(refusal(&harness).await?, "quarantined");
	harness.shutdown().await;
	Ok(())
}

#[tokio::test]
async fn a_guard_that_cannot_be_reloaded_refuses_what_it_covers() -> Result<()> {
	let harness = InProcessEnvHarness::spawn_with_extension(Scratch::new()?, &GUARD).await?;
	harness
		.server()
		.reload_extension("p9_guard")
		.await
		.context("a reload of a good guard")?;
	assert_eq!(refusal(&harness).await?, None, "control: the reloaded guard lets it start");

	fs::write(harness.project().join("broken"), "").context("breaking the guard")?;
	let reloaded = harness.server().reload_extension("p9_guard").await;
	assert!(reloaded.is_err(), "the guard loaded again");
	assert_names_the_way_out(refusal(&harness).await?, "it could not be reloaded");
	harness.shutdown().await;
	Ok(())
}
