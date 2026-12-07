//! Keenable Search API codec, shared by the keyed and keyless catalog rows.
//!
//! The `keenable` row leases an API key, which the auth layer places in
//! `X-API-Key`, and searches `/v1/search`. The keyless `keenable-public` row
//! searches the per-IP rate-limited `/v1/search/public` (ADR 0055 D5).
use super::search_json::{JsonSearchCodec, JsonSearchStyle};
use crate::{
	call::OperationCall,
	codec::{Codec, DecodeContext, DecoderState, EncodeContext, EncodedRequest},
	error::Error,
};
/// Stable Keenable codec identifier.
pub const CODEC_ID: &str = "search-keenable";
/// Keenable standalone web-search codec.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeenableSearchCodec;
impl KeenableSearchCodec {
	/// Creates the codec.
	pub const fn new() -> Self {
		Self
	}

	/// Returns its stable identifier.
	pub const fn id(self) -> &'static str {
		CODEC_ID
	}
}
impl Codec for KeenableSearchCodec {
	fn encode(
		&self,
		context: &EncodeContext<'_>,
		operation: &OperationCall,
	) -> Result<EncodedRequest, Error> {
		JsonSearchCodec { style: JsonSearchStyle::Keenable }.encode(context, operation)
	}

	fn decoder(&self, context: &DecodeContext<'_>) -> Result<DecoderState, Error> {
		JsonSearchCodec { style: JsonSearchStyle::Keenable }.decoder(context)
	}
}

#[cfg(test)]
mod tests {
	use omp_catalog::{
		AuthSpec, AuthSpecKind, Catalog, CredentialSourceSpec as CatalogSource, RouteDef,
	};
	use omp_core::{Str, sf};
	use serde_json::{Value, json};

	use super::*;
	use crate::{
		auth::{AuthScheme, spec::CredentialSourceSpec},
		body::BodySource,
		call::SearchRequest,
		codec::RequestMethod,
	};

	fn route(provider: &str) -> &'static RouteDef {
		Catalog::embedded()
			.routes()
			.iter()
			.find(|route| route.provider.as_str() == provider)
			.unwrap_or_else(|| panic!("embedded {provider} route"))
	}

	fn auth(route: &RouteDef) -> &'static AuthSpec {
		Catalog::embedded()
			.auth_specs()
			.iter()
			.find(|spec| spec.id == route.auth)
			.expect("route authentication")
	}

	fn encode(provider: &str, auth_scheme: Option<AuthScheme>) -> EncodedRequest {
		let route = route(provider);
		assert_eq!(route.codec.as_str(), CODEC_ID);
		let context = EncodeContext { auth_scheme, route, ..EncodeContext::default() };
		KeenableSearchCodec::new()
			.encode(
				&context,
				&OperationCall::Search(std::sync::Arc::new(SearchRequest::new(
					sf!("rust sans-io"),
					70,
				))),
			)
			.expect("Keenable request")
	}

	fn body(request: &EncodedRequest) -> Value {
		let BodySource::Bytes(bytes) = &request.body else {
			panic!("byte body expected");
		};
		serde_json::from_slice(bytes).expect("JSON body")
	}

	fn title_header(request: &EncodedRequest) -> Option<&str> {
		request
			.headers
			.iter()
			.find(|header| {
				header
					.name
					.as_str()
					.eq_ignore_ascii_case("x-keenable-title")
			})
			.map(|header| header.value.as_str())
	}

	#[test]
	fn a_key_posts_to_the_keyed_path_and_the_catalog_sends_it_in_x_api_key() {
		let request = encode("keenable", Some(AuthScheme::ApiKey));
		assert_eq!(request.method, RequestMethod::Post);
		assert_eq!(request.uri.as_str(), "https://api.keenable.ai/v1/search");
		assert_eq!(body(&request), json!({"query": "rust sans-io", "max_results": 50}));
		assert_eq!(title_header(&request), None);

		let auth = auth(route("keenable"));
		assert_eq!(auth.kind, AuthSpecKind::ApiKey);
		assert!(
			auth
				.header_name
				.as_ref()
				.is_some_and(|name| name.as_str().eq_ignore_ascii_case("X-API-Key")),
			"{:?}",
			auth.header_name,
		);
		assert_eq!(auth.prefix, None);
		assert!(auth.credential_sources.iter().any(|source| matches!(
			source,
			CatalogSource::Environment { ordered_names }
				if ordered_names.first().map(Str::as_str) == Some("OMP_KEENABLE_API_KEY")
		)));
	}

	#[test]
	fn no_key_posts_to_the_public_path_with_an_omp_title() {
		let request = encode("keenable-public", None);
		assert_eq!(request.method, RequestMethod::Post);
		assert_eq!(request.uri.as_str(), "https://api.keenable.ai/v1/search/public");
		assert_eq!(body(&request), json!({"query": "rust sans-io", "max_results": 50}));
		assert_eq!(title_header(&request), Some("omp"));

		let auth = auth(route("keenable-public"));
		assert_eq!(auth.kind, AuthSpecKind::None);
		assert_eq!(auth.header_name, None);

		// A lease that resolved no credential never reaches the keyed path.
		let unkeyed = encode("keenable", Some(AuthScheme::None));
		assert_eq!(unkeyed.uri.as_str(), "https://api.keenable.ai/v1/search/public");
	}

	/// ADR 0055 S7: `CredentialSourceSpec` serde casing. The runtime spec is
	/// internally tagged by `type` in kebab case with `variables`; the
	/// catalog's own spec is snake case, externally tagged, with
	/// `ordered_names`.
	#[test]
	fn credential_source_serde_casing_is_confirmed() {
		let source =
			CredentialSourceSpec::Environment { variables: vec![sf!("OMP_KEENABLE_API_KEY")] };
		let value = serde_json::to_value(&source).expect("serialize runtime source");
		assert_eq!(value, json!({"type": "environment", "variables": ["OMP_KEENABLE_API_KEY"]}));
		assert_eq!(
			serde_json::from_value::<CredentialSourceSpec>(value).expect("deserialize runtime source"),
			source,
		);

		let catalog =
			CatalogSource::Environment { ordered_names: Box::new([sf!("OMP_KEENABLE_API_KEY")]) };
		assert_eq!(
			serde_json::to_value(&catalog).expect("serialize catalog source"),
			json!({"environment": {"ordered_names": ["OMP_KEENABLE_API_KEY"]}}),
		);
	}
}
