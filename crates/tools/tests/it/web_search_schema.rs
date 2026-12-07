//! ADR 0055 D7: the model-facing `web_search@2` schema stays byte-identical
//! while Hacker News and Keenable are reachable only through settings.

use std::{future::Future, str::FromStr as _, sync::Arc};

use omp_proto::inference::v1 as pb;
use omp_tool::Tool as _;
use omp_tools::web_search::{self, BackendError, Provider, SearchBackend};

const SNAPSHOT: &str = include_str!("../fixtures/web_search_v2_schema.json");

struct NoBackend;

impl SearchBackend for NoBackend {
	fn search(
		&self,
		_: pb::SearchRequest,
	) -> impl Future<Output = Result<pb::SearchResponse, BackendError>> + Send + '_ {
		std::future::ready(Ok(pb::SearchResponse::default()))
	}
}

#[test]
fn web_search_v2_schema_is_byte_identical_to_its_snapshot() {
	let tool = web_search::tool(Arc::new(NoBackend));
	let spec = tool.spec();
	assert_eq!(spec.name.as_str(), "web_search");
	assert_eq!(spec.rev.n, 2);
	let schema = std::str::from_utf8(&spec.schema).expect("UTF-8 schema");
	assert_eq!(
		schema,
		SNAPSHOT.trim_end(),
		"web_search@2 schema changed; ADR 0026 makes that a revision cutover"
	);
}

#[test]
fn settings_only_backends_are_not_tool_providers() {
	for id in ["hackernews", "keenable", "keenable-public"] {
		assert!(Provider::from_str(id).is_err(), "{id}");
		assert!(
			serde_json::from_value::<Provider>(serde_json::Value::String(id.to_owned())).is_err(),
			"{id}"
		);
	}
}
