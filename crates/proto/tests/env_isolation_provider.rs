//! ADR 0007 and ADR 0071 (OV1): the isolation-provider contract lives in
//! `env.proto`. A worktree names the provider that backs its view in an
//! optional `provider` field, so an absent value selects the built-in view and
//! no field number is reused (ADR 0048).

use omp_proto::{FILE_DESCRIPTOR_SET, prost::Message as _};
use prost_types::{FileDescriptorSet, field_descriptor_proto::Type};

#[test]
fn create_worktree_names_its_isolation_provider_in_an_optional_field() {
	let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("embedded set decodes");
	let env = set
		.file
		.iter()
		.find(|file| file.name.as_deref() == Some("omp/env/v1/env.proto"))
		.expect("env.proto is in the embedded set");
	let message = env
		.message_type
		.iter()
		.find(|message| message.name.as_deref() == Some("CreateWorktree"))
		.expect("CreateWorktree is in env.proto");
	let field = message
		.field
		.iter()
		.find(|field| field.name.as_deref() == Some("provider"))
		.expect("CreateWorktree carries the provider id");
	assert_eq!(field.number, Some(5), "the provider id takes the next free number");
	assert_eq!(field.r#type, Some(Type::String as i32));
	assert_eq!(
		field.proto3_optional,
		Some(true),
		"absence selects the built-in view, so presence must be tracked"
	);
}
