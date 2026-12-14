//! ADR 0050 write contract, approval consumption. A declared scheme's write is
//! judged by its owner's declaration before approval: an effect-free
//! declaration is judged read tier, a write refuses when its declaration
//! changed between judgment and execution, and an undeclared or fetching target
//! keeps the write tool's declared maximum.

use std::sync::{
	Arc,
	atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use omp_contract::posture::ApprovalTier;
use omp_core::Str;
use omp_envd::{
	HostResourceResult, HostResources, SchemeClaim, SchemeGeneration, WRITE_DECLARATION_CHANGED,
	WRITE_NOT_ENABLED, tool_url::scheme_generation::SchemeTestWriter,
};
use omp_tool::{Effects, InvocationPins};

fn claim(name: &str, writable: bool, fetch: bool, credentials: bool) -> SchemeClaim {
	SchemeClaim {
		scheme: Str::new(name),
		description: None,
		writable,
		subagent_writable: false,
		max_write_bytes: None,
		immutable: false,
		fetch,
		credentials,
	}
}

/// Counts the writes that reach the handler.
#[derive(Default)]
struct CountingWriter {
	calls: AtomicUsize,
}

#[async_trait]
impl SchemeTestWriter for CountingWriter {
	async fn write(
		&self,
		_scheme: &str,
		_url: &str,
		_content: &str,
	) -> Result<serde_json::Value, Str> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		Ok(serde_json::json!({"notes": ["stored"]}))
	}
}

/// A generation that folds `acme.widgets` with `claims`, bound to a counting
/// handler.
fn folded(claims: Vec<SchemeClaim>) -> (SchemeGeneration, Arc<CountingWriter>) {
	let generation = SchemeGeneration::new();
	generation
		.replace_owner("acme.widgets", None, claims)
		.expect("the claims fold");
	let writer = Arc::new(CountingWriter::default());
	generation.bind_test_writer(writer.clone());
	(generation, writer)
}

/// Judges a write to `url` inside `pins`, as the dispatcher judges a call
/// before it is approved.
fn judge(pins: &Arc<InvocationPins>, generation: &SchemeGeneration, url: &str) -> Option<Effects> {
	InvocationPins::judge(Some(pins), || HostResources::write_effects(generation, url))
}

/// Runs a write to `url` inside `pins`, as the dispatcher runs an approved
/// call.
async fn execute(
	pins: &Arc<InvocationPins>,
	generation: &SchemeGeneration,
	url: &str,
) -> Result<HostResourceResult, Str> {
	InvocationPins::scope(
		Some(Arc::clone(pins)),
		HostResources::resolve_write(generation, url, String::from("body")),
	)
	.await
}

#[test]
fn a_plain_writable_declaration_is_judged_read_tier() {
	let (generation, _writer) = folded(vec![claim("plain", true, false, false)]);
	let judged = HostResources::write_effects(&generation, "plain://id")
		.expect("a plain writable declaration narrows the write");
	assert_eq!(judged, Effects::empty());
	assert_eq!(ApprovalTier::from_effects(&judged), ApprovalTier::Read);
}

#[test]
fn a_fetching_credentialed_unwritable_or_undeclared_write_keeps_the_maximum() {
	let (generation, _writer) = folded(vec![
		claim("fetcher", true, true, false),
		claim("keeper", true, false, true),
		claim("reader", false, false, false),
	]);
	for url in ["fetcher://id", "keeper://id", "reader://id", "nowhere://id"] {
		assert_eq!(HostResources::write_effects(&generation, url), None, "{url}");
	}
}

#[tokio::test]
async fn a_write_is_refused_when_its_declaration_changed_after_judgment() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "plain://id"), Some(Effects::empty()));
	// The owner reloads the same scheme with a different byte bound.
	let mut reloaded = claim("plain", true, false, false);
	reloaded.max_write_bytes = Some(16);
	generation
		.replace_owner("acme.widgets", None, vec![reloaded])
		.expect("the reload folds");
	let refused = execute(&pins, &generation, "plain://id")
		.await
		.expect_err("a changed declaration refuses the write");
	assert_eq!(refused.as_str(), WRITE_DECLARATION_CHANGED);
	assert_eq!(writer.calls.load(Ordering::SeqCst), 0, "a refused write never reaches the handler");
}

#[tokio::test]
async fn a_write_is_refused_when_another_owner_now_claims_its_scheme() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "plain://id"), Some(Effects::empty()));
	generation.clear_owner("acme.widgets");
	generation
		.replace_owner("other.ext", None, vec![claim("plain", true, false, false)])
		.expect("the other owner claims the freed scheme");
	let refused = execute(&pins, &generation, "plain://id")
		.await
		.expect_err("a different owner is a different declaration");
	assert_eq!(refused.as_str(), WRITE_DECLARATION_CHANGED);
	assert_eq!(writer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_write_runs_when_its_own_declaration_is_unchanged() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "plain://id"), Some(Effects::empty()));
	// Another scheme of the same owner changes; this scheme's declaration does not.
	generation
		.replace_owner("acme.widgets", None, vec![
			claim("plain", true, false, false),
			claim("other", true, false, false),
		])
		.expect("the reload folds");
	execute(&pins, &generation, "plain://id")
		.await
		.expect("the judged declaration still holds");
	assert_eq!(writer.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_rejudged_call_keeps_the_declaration_it_was_first_judged_with() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "plain://id"), Some(Effects::empty()));
	let mut reloaded = claim("plain", true, false, false);
	reloaded.max_write_bytes = Some(16);
	generation
		.replace_owner("acme.widgets", None, vec![reloaded])
		.expect("the reload folds");
	// A later judgment of the same call reads the current declaration, but the
	// write still answers to the first one.
	assert_eq!(judge(&pins, &generation, "plain://id"), Some(Effects::empty()));
	let refused = execute(&pins, &generation, "plain://id")
		.await
		.expect_err("the first judgment governs the write");
	assert_eq!(refused.as_str(), WRITE_DECLARATION_CHANGED);
	assert_eq!(writer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_undeclared_write_refuses_a_declaration_that_appeared_after_judgment() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "late://id"), None);
	generation
		.replace_owner("acme.widgets", None, vec![
			claim("plain", true, false, false),
			claim("late", true, false, false),
		])
		.expect("the reload folds");
	let refused = execute(&pins, &generation, "late://id")
		.await
		.expect_err("the maximum judged for an undeclared scheme does not admit a later declaration");
	assert_eq!(refused.as_str(), WRITE_DECLARATION_CHANGED);
	assert_eq!(writer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_undeclared_write_that_stays_undeclared_keeps_the_not_enabled_refusal() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	let pins = Arc::new(InvocationPins::default());
	assert_eq!(judge(&pins, &generation, "late://id"), None);
	let refused = execute(&pins, &generation, "late://id")
		.await
		.expect_err("an undeclared scheme is not writable");
	assert_eq!(refused.as_str(), WRITE_NOT_ENABLED);
	assert_eq!(writer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_write_no_dispatcher_judged_resolves_against_the_live_declaration() {
	let (generation, writer) = folded(vec![claim("plain", true, false, false)]);
	HostResources::resolve_write(&generation, "plain://id", String::from("body"))
		.await
		.expect("an unjudged write resolves live");
	assert_eq!(writer.calls.load(Ordering::SeqCst), 1);
}
