//! Hacker News Search (Algolia) codec: stories and comments, no credential.
use super::search_json::{JsonSearchCodec, JsonSearchStyle};
use crate::{
	call::OperationCall,
	codec::{Codec, DecodeContext, DecoderState, EncodeContext, EncodedRequest},
	error::Error,
};
/// Stable Hacker News search codec identifier.
pub const CODEC_ID: &str = "search-hackernews";
/// Hacker News standalone web-search codec.
#[derive(Clone, Copy, Debug, Default)]
pub struct HackerNewsSearchCodec;
impl HackerNewsSearchCodec {
	/// Creates the codec.
	pub const fn new() -> Self {
		Self
	}

	/// Returns its stable identifier.
	pub const fn id(self) -> &'static str {
		CODEC_ID
	}
}
impl Codec for HackerNewsSearchCodec {
	fn encode(
		&self,
		context: &EncodeContext<'_>,
		operation: &OperationCall,
	) -> Result<EncodedRequest, Error> {
		JsonSearchCodec { style: JsonSearchStyle::HackerNews }.encode(context, operation)
	}

	fn decoder(&self, context: &DecodeContext<'_>) -> Result<DecoderState, Error> {
		JsonSearchCodec { style: JsonSearchStyle::HackerNews }.decoder(context)
	}
}
