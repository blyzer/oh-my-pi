//! ADR 0053 Slice B and D4 end to end: a real ADW run, each model phase a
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
use omp_journal::{
	failure::FEEDBACK_NOT_KEPT,
	runlog::{
		IndependenceCause, IndependenceReason, IndependenceValue, PhaseSettle, RunLog, RunRecord,
		RunStart, SettleStatus,
	},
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
prompt = "Judge the change."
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
		capabilities:        Vec::new(),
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

/// Runs `FLOW` with `review_answer` as the Review's scripted answer. Returns
/// the run's exit code, its settles and the text of the run journal.
async fn run_flow(review_answer: &'static str) -> (u8, Vec<PhaseSettle>, String) {
	let workspace = Workspace::new();
	let scratch = tempfile::tempdir().expect("gateway scratch");
	let gateway = Gateway::start(scratch.path()).await;
	write(&workspace.project.join(".omp/workflows/flow.toml"), FLOW);
	let definition = definition::load(&workspace.project, "flow").expect("definition");
	assert_eq!(definition.workflow().phases().len(), 3);

	// Script the producers' answers, then the Review's.
	gateway.answer("The change adds a retry.");
	gateway.answer("The change adds a retry and a test.");
	gateway.answer(review_answer);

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

	// Every prompt reached the scripted model: a phase that never ran would
	// leave a script unconsumed and a call uncounted.
	assert_eq!(gateway.fake.take_calls().len(), 3, "every model phase reached the gateway");

	let raw = fs::read_to_string(&journal).expect("run journal text");
	(exit.code, settles(&journal), raw)
}

/// A Review that reaches its own verdict carries an independence record, the
/// producer does not, and the record is never `independent`.
#[tokio::test]
async fn a_review_that_reaches_its_verdict_records_independence_in_the_journal() {
	let (code, settled, raw) =
		run_flow(r#"{"decision":"accept","feedback":"","criteria":[],"confidence":0.9}"#).await;
	assert_eq!(code, 0, "an accepted run exits 0: {settled:?}");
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
	// The parsed verdict is on the settle (ADR 0053 D4-G9); a producer has none.
	assert_eq!(review.reason, None);
	assert_eq!(review.criteria, Some(Vec::new()));
	assert_eq!(review.confidence, Some(900));
	assert_eq!(review.probability, None);
	assert_eq!(build.criteria, None, "a producing phase has no verdict");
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
	assert!(raw.contains("unresolved_identity"), "the finding is written to the journal: {raw}");
	assert!(raw.contains("explicit_model"), "the cause is written to the journal");
	assert!(!raw.contains("\"independent\":true"), "no settle claims independence");
}

/// ADR 0053 D4-G2 and D4-G11: an answer that is not the verdict object rejects
/// the Review. The host writes the reason code and its own diagnostic to the
/// journal, and the answer itself never reaches the journal.
#[tokio::test]
async fn a_review_answer_that_is_not_a_verdict_settles_rejected_without_the_answer() {
	let (code, settled, raw) = run_flow("ACCEPT the change is correct. REVIEWER-PROSE").await;
	assert_ne!(code, 0, "a rejected Review does not finish the run: {settled:?}");
	let review = settled
		.iter()
		.find(|s| s.phase == "review")
		.expect("review settle");

	assert_eq!(review.status, SettleStatus::Rejected);
	assert_eq!(review.verdict.as_deref(), Some("reject"));
	assert_eq!(review.reason.as_deref(), Some("verdict-unparseable"));
	assert_eq!(review.criteria, None, "no verdict was parsed");
	assert!(!review.feedback.is_empty(), "the host names the failed rule");
	assert!(!raw.contains("REVIEWER-PROSE"), "the raw answer must not be journalled: {raw}");
	assert!(raw.contains("\"reason\":\"verdict-unparseable\""), "{raw}");
}

/// ADR 0053 D4-G9: a Review's own `reject` settles through the driver with the
/// judge's criteria and both scores, but without the judge's words. The host
/// did not write the rejection, so the settle has no reason code.
#[tokio::test]
async fn a_rejected_review_settle_carries_the_judges_criteria_and_scores() {
	let (code, settled, raw) = run_flow(
		r#"{"decision":"reject","feedback":"c2 is unmet: no test covers the retry.",
		    "criteria":[{"id":"c1","met":true,"evidence":["gate:unit-tests"]},
		                {"id":"c2","met":false,"evidence":[]}],
		    "confidence":0.8,"probability":0.25}"#,
	)
	.await;
	assert_ne!(code, 0, "a rejected Review does not finish the run: {settled:?}");
	let review = settled
		.iter()
		.find(|s| s.phase == "review")
		.expect("review settle");

	assert_eq!(review.status, SettleStatus::Rejected);
	assert_eq!(review.verdict.as_deref(), Some("reject"));
	assert_eq!(review.reason, None, "a judge's own reject is not a host rejection");
	// The words of the judge are not in the journal (ADR 0053 D6-G13 item 11).
	// This host has no key, so the text is not kept and the settle says so.
	assert_eq!(review.feedback, FEEDBACK_NOT_KEPT);
	assert!(!review.texts.is_empty(), "the settle names the texts that were not kept");
	for text in ["no test covers", "gate:unit-tests"] {
		assert!(!raw.contains(text), "`{text}` in {raw}");
	}
	let criteria = review.criteria.as_deref().expect("criteria");
	let kept: Vec<_> = criteria
		.iter()
		.map(|entry| (entry.met, entry.evidence.len()))
		.collect();
	assert_eq!(kept, [(true, 1), (false, 0)], "the values stay");
	assert_eq!(review.confidence, Some(800));
	assert_eq!(review.probability, Some(250));

	// The scores are in the file itself, not only in what the reader rebuilds.
	assert!(raw.contains("\"confidence\":800"), "{raw}");
	assert!(raw.contains("\"probability\":250"), "{raw}");
}

/// An un-trusted workspace refuses model phases' kernels the way production
/// does, so the host the test builds runs under the same trust the harness
/// grants.
fn evaluate_workspace_trusted(workspace: &Workspace) -> TrustDecision {
	workspace.grant();
	evaluate_workspace(&workspace.data, &workspace.project)
}
