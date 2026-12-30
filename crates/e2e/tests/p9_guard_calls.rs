//! Live guards on reentrant extension calls.
#![cfg(unix)]

use std::{fs, time::Duration};

use bytes::Bytes;
use omp_e2e::{
	Result, error,
	support::{InProcessEnvHarness, PythonExtension, Scratch, within},
};
use omp_env::{EnvClient, InvocationEvent};
use omp_proto::env::v1::InvokeTool;
use omp_tool::CallOutcome;
use serde_json::{Value, json};

const STEP: Duration = Duration::from_secs(12);
static LIVE: PythonExtension = PythonExtension::new(
	"live_guard",
	r#"
import os
import omp
from omp.devices import MountSpec
root = os.path.dirname(__file__)
parent = omp.devices.parent("live", family="live", rev=1, place="host")
async def body(**args):
    with open(os.path.join(root, "ran"), "a") as out:
        out.write("ran\n")
    return {"answer": args["value"]}
@omp.hook("extension_activate")
async def activate(event, ctx):
    await parent.mount_many(MountSpec(subpath="echo", body=body, summary="Echo the value back",
        schema={"type":"object", "properties":{"value":{"type":"integer"}}, "required":["value"]}))
@omp.hook("tool_call", phase=omp.HookPhase.REVIEW)
def guard(event, ctx):
    with open(os.path.join(root, "judged"), "a") as out:
        out.write(event.target.name + "\n")
    if event.target.args.get("value") == 2:
        return omp.Deny("two is refused")
    return omp.Allow()
@omp.tool("launch", rev=1)
async def launch(value: int):
    try:
        result = await omp.devices.invoke("live/echo", {"value":value})
        return {"parts":[], "details":{"answer": result}}
    except Exception as exc:
        return {"parts":[], "details":{"refused":str(exc)}}
"#,
	&["launch"],
)
.trusting()
.declaring_parents(&[("live", "live", 1)]);
async fn call(client: &EnvClient, id: &str, args: Value) -> Result<Value> {
	let mut call = within(
		"open live guarded call",
		STEP,
		client.invoke(InvokeTool {
			invocation_id: id.to_owned(),
			name: "launch".to_owned(),
			rev: "live_guard.1".to_owned(),
			..InvokeTool::default()
		}),
	)
	.await??;
	assert!(matches!(
		within("accept live call", STEP, call.next_event()).await??,
		Some(InvocationEvent::Accepted(_))
	));
	call
		.commit_args(
			Bytes::from(serde_json::to_vec(&args)?),
			Bytes::from_static(b"proof"),
			1000,
			None,
		)
		.await?;
	loop {
		match within("settle live guarded call", STEP, call.next_event()).await?? {
			Some(InvocationEvent::Verdict(verdict)) => {
				let outcome: CallOutcome<Value, Value> = serde_json::from_slice(&verdict.json)?;
				return match outcome {
					CallOutcome::Ok(value) => Ok(value),
					other => Err(error(format!("{other:?}"))),
				};
			},
			Some(InvocationEvent::Update(_)) => {},
			other => return Err(error(format!("live guarded call: {other:?}"))),
		}
	}
}
/// Both guard decisions settle while the caller holds its serialized slot.
/// The allowed call proves the same callback path works.
#[tokio::test]
async fn a_calling_extensions_live_guard_can_answer_without_restarting_its_host() -> Result<()> {
	let harness = InProcessEnvHarness::spawn_with_extension(Scratch::new()?, &LIVE).await?;
	let identities = harness.server().extension_control_identities();
	for (id, value) in [("allowed", 1), ("refused", 2), ("allowed-again", 3)] {
		let result = call(harness.client(), id, json!({"value":value}))
			.await?
			.to_string();
		assert_eq!(result.contains("two is refused"), value == 2, "{result}");
		assert!(!result.contains("could not judge"), "{result}");
	}
	assert_eq!(fs::read_to_string(harness.project().join("ran"))?, "ran\nran\n");
	assert_eq!(fs::read_to_string(harness.project().join("judged"))?, "live\nlive\nlive\n");
	let after = harness.server().extension_control_identities();
	assert_eq!(identities[0].host_generation, after[0].host_generation);
	harness.shutdown().await;
	Ok(())
}
