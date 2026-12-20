//! ADR 0053 Slice B end to end: a real two-phase ADW run, each model phase a
//! real child kernel composed by `ProductionAdwHost` and answering from a
//! scripted gateway, with the settle records read back from the run journal on
//! disk.
//!
//! A kernel behind a gateway reports no dispatched model (`selected_model` is
//! `None` there), so this test can show that a Review is judged and recorded,
//! and that the record is never `independent`. It cannot show a
//! `not_independent` verdict from a dispatched model: that needs a production
//! stack with credentials. `production::tests` covers that comparison against
//! recorded models without a network.
use omp_driver::adw::{self, definition, production::ProductionAdwHost};
use omp_journal::runlog::{
	IndependenceCause, IndependenceReason, IndependenceValue, PhaseSettle, RunLog, RunRecord,
	RunStart, SettleStatus,
};

use super::*;

const FLOW: &str = r#"
[[phase]]
name = "build"
kind = "agent"
prompt = "Describe the change."
accept_on_claim = true

[[phase]]
name = "polish"
kind = "agent"
prompt = "Polish the change."
inputs = ["build"]
accept_on_claim = true

[[phase]]
name = "review"
kind = "review"
prompt = "Judge the change. Answer ACCEPT or REJECT first."
inputs = ["polish"]
"#;

fn start(definition: &adw::definition::WorkflowDefinition, root: &Path) -> RunStart {
	RunStart {
		run:                 Str::new_static("01JADWINDEPENDENCE00000000"),
		workflow:            Str::new_static("flow"),
		workflow_digest:     Str::from(definition.digest()),
		input_digest:        Str::default(),
		max_attempts:        1,
		model:               Str::new_static("default"),
		model_explicit:      false,
		exec_policy:         Str::new_static("local-only"),
		exec_fallback_local: false,
		workspace_trusted:   true,
		workspace_root:      Str::new(root.to_string_lossy().as_ref()),
		workspace_head:      None,
		created:             Str::new_static("2026-12-20T00:00:00Z"),
	}
}

fn settles(path: &Path) -> Vec<PhaseSettle> {
	RunLog::read(path)
		.expect("run journal reads back")
		.into_iter()
		.filter_map(|record| match record {
			RunRecord::Settle(settle) => Some(settle),
			_ => None,
		})
		.collect()
}

/// A Review that reaches its own verdict carries an independence record, the
/// producer does not, and the record is never `independent`.
#[tokio::test]
async fn a_review_that_reaches_its_verdict_records_independence_in_the_journal() {
	let workspace = Workspace::new();
	let scratch = tempfile::tempdir().expect("gateway scratch");
	let gateway = Gateway::start(scratch.path()).await;
	write(&workspace.project.join(".omp/workflows/flow.toml"), FLOW);
	let definition = definition::load(&workspace.project, "flow").expect("definition");
	assert_eq!(definition.workflow().phases().len(), 3);

	// Script the producer's answer, then the Review's verdict.
	gateway.answer("The change adds a retry.");
	gateway.answer("The change adds a retry and a test.");
	gateway.answer("ACCEPT the change is correct.");

	let host = ProductionAdwHost::open(
		workspace.project.clone(),
		workspace.data.clone(),
		gateway.model.clone(),
		true,
		Arc::clone(&workspace.con),
		evaluate_workspace_trusted(&workspace),
	)
	.expect("workflow host")
	.with_gateway(omp_rpc::GatewayConnection::new(gateway.channel.clone(), None));

	let journal = workspace.project.join("run.jsonl");
	let mut log = RunLog::create(&journal, start(&definition, &workspace.project)).expect("run log");
	let exit = adw::run_with_log(&definition, 1, &host, &CancellationToken::new(), Some(&mut log))
		.await
		.expect("the run completes");
	drop(log);
	assert_eq!(
		exit.code, 0,
		"an accepted run exits 0: status {:?}, reason {:?}, records {:?}",
		exit.status, exit.reason, exit.records
	);

	// Every prompt reached the scripted model: a phase that never ran would
	// leave a script unconsumed and a call uncounted.
	assert_eq!(gateway.fake.take_calls().len(), 3, "every model phase reached the gateway");

	let settled = settles(&journal);
	assert_eq!(settled.len(), 3, "one settle per phase: {settled:?}");
	let build = settled
		.iter()
		.find(|s| s.phase == "build")
		.expect("build settle");
	let polish = settled
		.iter()
		.find(|s| s.phase == "polish")
		.expect("polish settle");
	let review = settled
		.iter()
		.find(|s| s.phase == "review")
		.expect("review settle");

	assert_eq!(build.status, SettleStatus::Accepted);
	assert_eq!(build.independence, None, "a producer with no inputs has nothing to compare");
	// `polish` consumes `build`, so only the Review rule keeps it from a record.
	assert_eq!(polish.status, SettleStatus::Accepted);
	assert_eq!(polish.independence, None, "only a Review is judged for independence");

	assert_eq!(review.status, SettleStatus::Accepted);
	assert_eq!(review.verdict.as_deref(), Some("accept"));
	let record = review
		.independence
		.as_ref()
		.expect("a judged Review carries a record");
	// Behind a gateway no model is reported, so nothing can be compared.
	assert_eq!(record.value, IndependenceValue::Unknown);
	assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	// An explicit model forces one route for every phase (ADR 0053 C-2).
	assert_eq!(record.cause, Some(IndependenceCause::ExplicitModel));

	// The record is in the file itself, not only in what the reader rebuilds,
	// and nothing in it claims independence.
	let raw = fs::read_to_string(&journal).expect("run journal text");
	assert!(raw.contains("unresolved_identity"), "the finding is written to the journal: {raw}");
	assert!(raw.contains("explicit_model"), "the cause is written to the journal");
	assert!(!raw.contains("\"independent\":true"), "no settle claims independence");
}

/// An un-trusted workspace refuses model phases' kernels the way production
/// does, so the host the test builds runs under the same trust the harness
/// grants.
fn evaluate_workspace_trusted(workspace: &Workspace) -> TrustDecision {
	workspace.grant();
	evaluate_workspace(&workspace.data, &workspace.project)
}
