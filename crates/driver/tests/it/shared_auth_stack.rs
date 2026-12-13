//! Proves an in-process child's production stack reuses its parent's
//! authentication objects and published catalog (ADR 0078 S2): the child runs
//! no model-discovery refresh of its own, and it holds the parent's credential
//! authority rather than opening one of its own.

use std::sync::Arc;

use omp_driver::registry::{
	InferenceSessionOverrides, production_inference_for_child, production_inference_for_session,
};

#[tokio::test]
async fn child_stack_reuses_the_parent_catalog_and_authentication_objects() {
	let data = tempfile::tempdir().expect("data dir");
	let parent = production_inference_for_session(
		data.path(),
		Arc::new(omp_tool::Registry::default()),
		None,
		InferenceSessionOverrides::default(),
	)
	.await
	.expect("parent stack");
	assert!(parent.discovery.is_some(), "the parent refreshes model discovery");

	let shared = parent.shared.clone();
	let child = production_inference_for_child(
		&shared,
		Arc::new(omp_tool::Registry::default()),
		None,
		&omp_con::Ctx::new(),
	)
	.expect("child stack");

	assert!(child.discovery.is_none(), "a child runs no discovery refresh of its own");
	assert_eq!(child.catalog().routes().len(), parent.catalog().routes().len());
	assert!(
		Arc::ptr_eq(&child.credential_authority, &parent.credential_authority),
		"the child holds the parent's credential authority"
	);
}
