//! ADR 0050 S2 exit: fold refuses built-ins and unclaimed registrations;
//! declared reads return the handler body; collisions name both owners;
//! built-in `pr://` remains outside the declared-scheme generation.

use std::sync::Arc;

use async_trait::async_trait;
use omp_core::Str;
use omp_envd::{
	CallerDepth, HostResourceResult, HostResources, SchemeClaim, SchemeFoldError, SchemeGeneration,
	SubagentWriteRefused, WRITE_NOT_ENABLED, admit_write_caller,
	tool_url::scheme_generation::SchemeTestReader,
};
use omp_py::{
	Engine,
	pyo3::{ffi::c_str, types::PyDict},
};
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
	let write = HostResources::resolve_write(&generation, "widget://id", String::from("x"))
		.await
		.expect_err("writes refused in S2");
	assert_eq!(write.as_str(), WRITE_NOT_ENABLED);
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
