//! The embedded descriptor set is the whole first-party contract and is
//! reproducible from the sources (ADR 0083 S1). `just proto-regen` rewrites the
//! committed file; `descriptor_set_is_deterministic` fails and names that
//! command when the sources and the committed set drift apart.

use std::{
	fs,
	path::{Path, PathBuf},
};

use omp_proto::{FILE_DESCRIPTOR_SET, prost::Message as _};
use prost_types::FileDescriptorSet;

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
	for entry in fs::read_dir(dir).expect("proto directory is readable") {
		let path = entry.expect("directory entry is readable").path();
		if path.is_dir() {
			collect(&path, out);
		} else if path.extension().is_some_and(|ext| ext == "proto") {
			out.push(path);
		}
	}
}

fn sources() -> (PathBuf, Vec<PathBuf>) {
	let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("proto");
	let mut protos = Vec::new();
	collect(&root, &mut protos);
	protos.sort();
	(root, protos)
}

#[test]
fn descriptor_set_lists_all_19_files_and_6_services() {
	let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("embedded set decodes");
	let (root, protos) = sources();
	let mut expected: Vec<String> = protos
		.iter()
		.map(|path| {
			path
				.strip_prefix(&root)
				.expect("source is under proto/")
				.to_string_lossy()
				.replace('\\', "/")
		})
		.collect();
	expected.sort();
	let mut files: Vec<String> = set
		.file
		.iter()
		.filter_map(|file| file.name.clone())
		.filter(|name| name.starts_with("omp/"))
		.collect();
	files.sort();
	assert_eq!(files, expected);
	assert_eq!(files.len(), 19);

	let mut services: Vec<String> = set
		.file
		.iter()
		.flat_map(|file| {
			let package = file.package.clone().unwrap_or_default();
			file.service.iter().filter_map(move |service| {
				service
					.name
					.as_ref()
					.map(|name| format!("{package}.{name}"))
			})
		})
		.collect();
	services.sort();
	assert_eq!(services.len(), 6, "{services:?}");
	for name in ["Auth", "Blob", "ForwardProxy", "Gateway", "Inference", "SessionControl"] {
		assert!(
			services
				.iter()
				.any(|service| service.rsplit('.').next() == Some(name)),
			"missing service {name} in {services:?}"
		);
	}
}

/// Compiles the first-party sources and `struct.proto`, which `src/lib.rs`
/// includes, into the descriptor set the bindings must come from.
fn compile() -> Vec<u8> {
	let (root, mut protos) = sources();
	protos.push(PathBuf::from("google/protobuf/struct.proto"));
	protox::compile(&protos, [&root])
		.expect("sources compile")
		.encode_to_vec()
}

#[test]
fn descriptor_set_is_deterministic() {
	let first = compile();
	assert_eq!(first, compile(), "two compilations differ");
	assert!(
		first.as_slice() == FILE_DESCRIPTOR_SET,
		"crates/proto/omp_descriptor_set.bin is stale: the .proto sources under crates/proto/proto \
		 no longer compile to it. Run `just proto-regen` and commit the result."
	);
}

/// Rewrites `omp_descriptor_set.bin` from the sources. Only `just proto-regen`
/// runs it, and then re-checks the result with
/// `descriptor_set_is_deterministic`.
#[test]
#[ignore = "rewrites omp_descriptor_set.bin; run it with `just proto-regen`"]
fn regenerate_descriptor_set() {
	let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("omp_descriptor_set.bin");
	fs::write(path, compile()).expect("the descriptor set is writable");
}
