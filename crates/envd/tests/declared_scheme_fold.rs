//! ADR 0050 S2 exit: fold refuses built-ins and unclaimed registrations;
//! declared reads return the handler body; collisions name both owners;
//! built-in `pr://` remains outside the declared-scheme generation.

use std::sync::Arc;

use async_trait::async_trait;
use omp_core::Str;
use omp_envd::{
	CallerDepth, HostResourceResult, HostResources, SchemeClaim, SchemeFoldError, SchemeGeneration,
	SubagentWriteRefused, WRITE_NOT_ENABLED, admit_write_caller,
	tool_url::scheme_generation::{SchemeTestReader, SchemeTestWriter},
};
use omp_py::{
	Engine,
	pyo3::{ffi::c_str, types::PyDict},
};
use omp_tool::Effects;
use omp_tools::read::resolver::Scheme;

fn claim(name: &str) -> SchemeClaim {
	SchemeClaim {
		subagent_writable: false,
		scheme:            Str::new(name),
		description:       None,
		writable:          false,
		max_write_bytes:   None,
		immutable:         false,
		fetch:             false,
		credentials:       false,
	}
}

struct FixedReader {
	body: String,
}

#[async_trait]
impl SchemeTestReader for FixedReader {
	async fn read(&self, _scheme: &str, _url: &str) -> Result<HostResourceResult, Str> {
		Ok(HostResourceResult { content: Some(self.body.clone()), notes: Vec::new() })
	}
}

/// Counts the calls that reach the write handler and replies with one note.
#[derive(Default)]
struct CountingWriter {
	calls: std::sync::atomic::AtomicUsize,
}

impl CountingWriter {
	fn calls(&self) -> usize {
		self.calls.load(std::sync::atomic::Ordering::SeqCst)
	}
}

#[async_trait]
impl SchemeTestWriter for CountingWriter {
	async fn write(
		&self,
		_scheme: &str,
		_url: &str,
		_content: &str,
	) -> Result<serde_json::Value, Str> {
		self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
		Ok(serde_json::json!({"notes": ["stored"]}))
	}
}

#[test]
fn declared_scheme_fold_refuses_builtin_and_unclaimed() {
	let generation = SchemeGeneration::new();
	for spelling in ["https", "pr", "HTTPS", "Pr"] {
		let error = generation
			.replace_owner("acme.widgets", None, vec![claim(spelling)])
			.expect_err(spelling);
		assert!(matches!(error, SchemeFoldError::Builtin { .. }), "{spelling}: {error:?}");
	}
	assert!(generation.snapshot().is_empty());
	assert!(SchemeGeneration::is_builtin_wire_name("pr"));
	assert!(!matches!(Scheme::parse("pr"), Scheme::Unknown));

	let engine = Engine::builder().init().expect("embedded Python boots");
	engine
		.attach(|py| {
			let globals = PyDict::new(py);
			py.run(
				c_str!(
					r#"
import omp.schemes as schemes

schemes.configure_claims([{"name": "widget", "immutable": True}])
schemes.register("widget")
error = None
try:
    schemes.register("gadget")
except schemes.UnclaimedSchemeError as raised:
    error = raised
assert error is not None, "unclaimed register must be refused"
assert "gadget" in str(error)
assert schemes.declared()[-1].name == "widget"
schemes.configure_claims(None)
"#
				),
				Some(&globals),
				None,
			)
		})
		.expect("unclaimed register refuse");
}

#[tokio::test]
async fn declared_scheme_read_returns_handler_body() {
	let generation = SchemeGeneration::new();
	generation
		.replace_owner("acme.widgets", None, vec![claim("widget")])
		.expect("fold widget");
	generation.bind_test_reader(Arc::new(FixedReader { body: String::from("widget body") }));
	let read = HostResources::resolve_read(&generation, "widget://id")
		.await
		.expect("read");
	assert_eq!(read.content.as_deref(), Some("widget body"));
	generation
		.replace_owner("acme.widgets", None, vec![SchemeClaim {
			writable: true,
			max_write_bytes: Some(8),
			..claim("widget")
		}])
		.expect("fold a bounded writable widget");
	let writer = Arc::new(CountingWriter::default());
	generation.bind_test_writer(writer.clone());
	let reply = HostResources::resolve_write(&generation, "widget://id", String::from("x"))
		.await
		.expect("a within-bound write reaches the handler, which replies");
	assert_eq!(reply.notes, vec![String::from("stored")]);
	assert_eq!(writer.calls(), 1);
	let over = HostResources::resolve_write(&generation, "widget://id", "x".repeat(9))
		.await
		.expect_err("a body over the bound is refused before dispatch");
	assert!(over.as_str().contains("exceeds"), "{}", over.as_str());
	assert_eq!(writer.calls(), 1, "the over-bound body never reached the handler");
}

#[tokio::test]
async fn declared_scheme_write_refuses_fetch_and_credentials_before_dispatch() {
	let generation = SchemeGeneration::new();
	generation
		.replace_owner("acme.widgets", None, vec![
			SchemeClaim { writable: true, fetch: true, ..claim("fetcher") },
			SchemeClaim { writable: true, credentials: true, ..claim("keeper") },
		])
		.expect("fold a fetching and a credentialed writable scheme");
	let writer = Arc::new(CountingWriter::default());
	generation.bind_test_writer(writer.clone());
	for url in ["fetcher://id", "keeper://id"] {
		let refused = HostResources::resolve_write(&generation, url, String::from("x"))
			.await
			.expect_err(url);
		assert!(
			refused.as_str().contains("declares fetch or credentials"),
			"{url}: {}",
			refused.as_str()
		);
		assert_eq!(HostResources::write_effects(&generation, url), Effects::unknown(), "{url}");
	}
	assert_eq!(writer.calls(), 0, "a refused write never reaches the handler");
}

#[test]
fn declared_write_effects_are_empty_only_for_plain_writable_schemes() {
	let generation = SchemeGeneration::new();
	generation
		.replace_owner("acme.widgets", None, vec![
			SchemeClaim { writable: true, ..claim("plain") },
			claim("reader"),
			SchemeClaim { writable: true, fetch: true, ..claim("fetcher") },
		])
		.expect("fold");
	assert_eq!(HostResources::write_effects(&generation, "plain://id"), Effects::empty());
	assert_eq!(HostResources::write_effects(&generation, "reader://id"), Effects::unknown());
	assert_eq!(HostResources::write_effects(&generation, "fetcher://id"), Effects::unknown());
	assert_eq!(HostResources::write_effects(&generation, "nowhere://id"), Effects::unknown());
}

#[test]
fn python_write_handler_dispatches_and_refuses_non_writable() {
	let engine = Engine::builder().init().expect("embedded Python boots");
	engine
		.attach(|py| {
			let globals = PyDict::new(py);
			py.run(
				c_str!(
					r#"
import omp.schemes as schemes

seen = []

def handler(url, content):
    seen.append((url, content))
    return {"notes": ["stored"]}

schemes.configure_claims([{"name": "sink"}, {"name": "reader"}])
schemes.register(schemes.Declaration("sink", writable=True), write=handler)
reply = schemes.dispatch_write(scheme="SINK", url="sink://a", content="body")
assert reply == {"notes": ["stored"]}, reply
assert seen == [("sink://a", "body")], seen
refusal = None
try:
    schemes.register("reader", write=handler)
except schemes.SchemeError as raised:
    refusal = raised
assert refusal is not None, "a write handler on a non-writable declaration is refused"
schemes.configure_claims(None)
"#
				),
				Some(&globals),
				None,
			)
		})
		.expect("python write dispatch");
}

#[test]
fn second_extension_claim_collision_names_both_owners() {
	let generation = SchemeGeneration::new();
	generation
		.replace_owner("acme.widgets", None, vec![claim("widget")])
		.expect("first");
	let error = generation
		.replace_owner("other.ext", None, vec![claim("widget")])
		.expect_err("collision");
	assert_eq!(error, SchemeFoldError::Collision {
		scheme:   Str::new_static("widget"),
		existing: Str::new_static("acme.widgets"),
		claimant: Str::new_static("other.ext"),
	});
	let message = error.to_string();
	assert!(message.contains("acme.widgets"), "{message}");
	assert!(message.contains("other.ext"), "{message}");
}

#[test]
fn subagent_gate_follows_the_manifest_declaration() {
	let generation = SchemeGeneration::new();
	let mut open = claim("widget");
	open.subagent_writable = true;
	generation
		.replace_owner("acme.widgets", None, vec![open, claim("gadget")])
		.expect("fold widget and gadget");
	assert!(generation.subagent_writable("widget://id"));
	assert!(!generation.subagent_writable("gadget://id"));
	let broker: &dyn HostResources = &generation;
	let gate = |url: &str, caller: CallerDepth| admit_write_caller(Some(broker), url, caller);
	// Depth zero passes for both schemes.
	assert!(gate("widget://id", CallerDepth::Known(0)).is_ok());
	assert!(gate("gadget://id", CallerDepth::Known(0)).is_ok());
	// A subagent passes only a scheme that declares subagent_writable.
	assert!(gate("widget://id", CallerDepth::Known(1)).is_ok());
	assert_eq!(
		gate("gadget://id", CallerDepth::Known(1)),
		Err(SubagentWriteRefused::Subagent { uri: Str::new("gadget://id"), depth: 1 })
	);
	// A nested subagent (depth 2) is refused the same way.
	assert_eq!(
		gate("gadget://id", CallerDepth::Known(2)),
		Err(SubagentWriteRefused::Subagent { uri: Str::new("gadget://id"), depth: 2 })
	);
	// A depth-unknown caller is refused for an undeclared scheme, at any depth
	// position.
	assert_eq!(
		gate("gadget://id", CallerDepth::Unannounced),
		Err(SubagentWriteRefused::DepthUnannounced { uri: Str::new("gadget://id") })
	);
	assert!(gate("widget://id", CallerDepth::Unannounced).is_ok());
	// With no broker nothing is declared: depth zero passes, a subagent is refused.
	assert!(admit_write_caller(None, "gadget://id", CallerDepth::Known(0)).is_ok());
	assert!(admit_write_caller(None, "gadget://id", CallerDepth::Known(1)).is_err());
	// The gate lets a subagent through to the declared write, which still ends at
	// the not-enabled text.
	let runtime = tokio::runtime::Builder::new_current_thread()
		.build()
		.expect("runtime");
	runtime.block_on(async {
		let write = HostResources::resolve_write(&generation, "widget://id", String::from("x"))
			.await
			.expect_err("writes are not enabled yet");
		assert_eq!(write.as_str(), WRITE_NOT_ENABLED);
	});
}

#[test]
fn pr_scheme_stays_builtin_dense_and_refused_at_fold() {
	assert!(!matches!(Scheme::parse("pr"), Scheme::Unknown));
	assert!(SchemeGeneration::is_builtin_wire_name("pr"));
	let generation = SchemeGeneration::new();
	let error = generation
		.replace_owner("forge.adapter", None, vec![claim("pr")])
		.expect_err("pr is dense, not declared");
	assert!(matches!(error, SchemeFoldError::Builtin { .. }), "{error:?}");
	assert!(generation.snapshot().is_empty());
}
