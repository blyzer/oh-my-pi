//! The embedded descriptor set is the whole first-party contract and is
//! reproducible from the sources (ADR 0083 S1).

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

#[test]
fn descriptor_set_is_deterministic() {
	let (root, mut protos) = sources();
	protos.push(PathBuf::from("google/protobuf/struct.proto"));
	let first = protox::compile(&protos, [&root])
		.expect("sources compile")
		.encode_to_vec();
	let second = protox::compile(&protos, [&root])
		.expect("sources compile")
		.encode_to_vec();
	assert_eq!(first, second, "two compilations differ");
	assert_eq!(first, FILE_DESCRIPTOR_SET, "the embedded set is not what the sources compile to");
}
