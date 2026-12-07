//! Shared bounded codec machinery for standalone JSON search APIs.

use bytes::{Bytes, BytesMut};
use omp_catalog::OperationKind;
use omp_core::{Str, parse_rfc3339, sf};
use serde_json::{Value, json};
use url::Url;

use crate::{
	answer::{AnswerBody, SearchResult, SearchResults},
	auth::AuthScheme,
	body::BodySource,
	call::{OperationCall, SearchRequest},
	codec::{
		Codec, DecodeContext, Decoder, DecoderState, EncodeContext, EncodedRequest, RawEvent,
		RequestHeader, RequestMethod, SizeBounds,
	},
	error::{Error, ErrorDetail, ErrorKind, ErrorPhase, RetryAction},
	receipt::{ExecutionReceipt, ReasonId, Usage, UsageSource},
	transport::{Frame, FramingProtocol},
};

pub const MAX_REQUEST_BYTES: u64 = 64 * 1024;
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// Most Hacker News results one search returns.
const HACKER_NEWS_MAX_RESULTS: u32 = 30;
/// Algolia `tags` OR syntax, so one request returns stories and comments.
const HACKER_NEWS_TAGS: &str = "(story,comment)";
/// Discussion page every Hacker News result links to.
const HACKER_NEWS_ITEM_URL: &str = "https://news.ycombinator.com/item?id=";
/// Longest Hacker News snippet, in characters.
const HACKER_NEWS_SNIPPET_CHARS: usize = 600;
/// Most results Keenable returns for one search.
const KEENABLE_MAX_RESULTS: u32 = 50;
/// Application name the keyless Keenable endpoint requires.
const KEENABLE_APP_TITLE: &str = "omp";

#[derive(Clone, Copy, Debug)]
pub enum JsonSearchStyle {
	Firecrawl,
	Brave,
	Jina,
	Tinyfish,
	Searxng,
	/// Hacker News Search (Algolia): stories and comments, no credential.
	HackerNews,
	/// Keenable: `/v1/search` with a key, `/v1/search/public` without one.
	Keenable,
}

#[derive(Clone, Copy, Debug)]
pub struct JsonSearchCodec {
	pub style: JsonSearchStyle,
}

impl Codec for JsonSearchCodec {
	fn encode(
		&self,
		context: &EncodeContext<'_>,
		operation: &OperationCall,
	) -> Result<EncodedRequest, Error> {
		let OperationCall::Search(request) = operation else {
			return Err(encoding_error("json_search_operation_required"));
		};
		let keyed = !matches!(context.auth_scheme, None | Some(AuthScheme::None));
		encode_with(self.style, context.route.endpoint.base_url.as_str(), keyed, request)
	}

	fn decoder(&self, context: &DecodeContext<'_>) -> Result<DecoderState, Error> {
		let OperationCall::Search(request) = context.operation_call else {
			return Err(encoding_error("json_search_decode_context_invalid"));
		};
		if context.operation != OperationKind::Search || context.framing != FramingProtocol::Raw {
			return Err(encoding_error("json_search_decode_context_invalid"));
		}
		Ok(Box::new(JsonSearchDecoder {
			style:    self.style,
			limit:    request.max_results,
			buffer:   BytesMut::new(),
			finished: false,
		}))
	}
}

pub fn encode(
	style: JsonSearchStyle,
	base: &str,
	request: &SearchRequest,
) -> Result<EncodedRequest, Error> {
	encode_with(style, base, false, request)
}

/// Encodes one search. `keyed` reports a resolved credential; only Keenable's
/// endpoint depends on it.
fn encode_with(
	style: JsonSearchStyle,
	base: &str,
	keyed: bool,
	request: &SearchRequest,
) -> Result<EncodedRequest, Error> {
	if request.query.trim().is_empty() || !(1..=100).contains(&request.max_results) {
		return Err(encoding_error("json_search_request_invalid"));
	}
	let mut url = Url::parse(base).map_err(|_| encoding_error("json_search_base_url_invalid"))?;
	if url.cannot_be_a_base()
		|| url.fragment().is_some()
		|| url.username() != ""
		|| url.password().is_some()
	{
		return Err(encoding_error("json_search_base_url_invalid"));
	}
	let (method, body, suffix) = match style {
		JsonSearchStyle::Firecrawl => (
			RequestMethod::Post,
			Some(
				json!({"query": request.query.as_str(), "limit": request.max_results, "sources": [{"type":"web"}]}),
			),
			"/search",
		),
		JsonSearchStyle::Brave => (RequestMethod::Get, None, "/res/v1/web/search"),
		JsonSearchStyle::Jina => (RequestMethod::Get, None, ""),
		JsonSearchStyle::Tinyfish => (RequestMethod::Get, None, ""),
		JsonSearchStyle::Searxng => (RequestMethod::Get, None, "/search"),
		JsonSearchStyle::HackerNews => (RequestMethod::Get, None, "/api/v1/search"),
		JsonSearchStyle::Keenable => (
			RequestMethod::Post,
			Some(json!({
				"query": request.query.as_str(),
				"max_results": request.max_results.min(KEENABLE_MAX_RESULTS),
			})),
			if keyed {
				"/v1/search"
			} else {
				"/v1/search/public"
			},
		),
	};
	let mut path = url.path().trim_end_matches('/').to_owned();
	path.push_str(suffix);
	url.set_path(&path);
	let count = request.max_results.to_string();
	match style {
		JsonSearchStyle::Brave | JsonSearchStyle::Searxng => {
			let mut pairs = url.query_pairs_mut();
			pairs.clear().append_pair("q", request.query.as_str());
			if matches!(style, JsonSearchStyle::Searxng) {
				pairs.append_pair("format", "json");
			} else {
				pairs.append_pair("count", &count);
			}
			if let Some(locale) = request.locale.as_deref() {
				pairs.append_pair("language", locale);
			}
		},
		JsonSearchStyle::Jina => {
			let mut path = url.path().trim_end_matches('/').to_owned();
			path.push('/');
			path.push_str(request.query.as_str());
			url.set_path(&path);
			url.query_pairs_mut().append_pair("count", &count);
		},
		JsonSearchStyle::Tinyfish => {
			let mut pairs = url.query_pairs_mut();
			pairs
				.clear()
				.append_pair("query", request.query.as_str())
				.append_pair("num_results", &count);
			if let Some(locale) = request.locale.as_deref() {
				pairs.append_pair("language", locale);
			}
			if !request.include_domains.is_empty() {
				pairs.append_pair(
					"include_domains",
					&request
						.include_domains
						.iter()
						.map(Str::as_str)
						.collect::<Vec<_>>()
						.join(","),
				);
			}
			if !request.exclude_domains.is_empty() {
				pairs.append_pair(
					"exclude_domains",
					&request
						.exclude_domains
						.iter()
						.map(Str::as_str)
						.collect::<Vec<_>>()
						.join(","),
				);
			}
		},
		JsonSearchStyle::HackerNews => {
			// Twice the result count, so each kind can fill its share of the
			// slots from the one request.
			let hits = request
				.max_results
				.min(HACKER_NEWS_MAX_RESULTS)
				.saturating_mul(2)
				.to_string();
			url.query_pairs_mut()
				.clear()
				.append_pair("query", request.query.as_str())
				.append_pair("tags", HACKER_NEWS_TAGS)
				.append_pair("hitsPerPage", &hits);
		},
		JsonSearchStyle::Firecrawl | JsonSearchStyle::Keenable => {},
	}
	let bytes = body.map_or_else(Vec::new, |value| serde_json::to_vec(&value).unwrap_or_default());
	if bytes.len() as u64 > MAX_REQUEST_BYTES {
		return Err(encoding_error("json_search_request_too_large"));
	}
	let mut headers =
		vec![RequestHeader { name: sf!("accept"), value: sf!("application/json") }, RequestHeader {
			name:  sf!("content-type"),
			value: sf!("application/json"),
		}];
	if matches!(style, JsonSearchStyle::Keenable) && !keyed {
		headers.push(RequestHeader {
			name:  sf!("x-keenable-title"),
			value: Str::new_static(KEENABLE_APP_TITLE),
		});
	}
	Ok(EncodedRequest::new(
		OperationKind::Search,
		method,
		Str::new(url.as_str()),
		headers.into_boxed_slice(),
		BodySource::Bytes(Bytes::from(bytes)),
		FramingProtocol::Raw,
		SizeBounds {
			request_body: MAX_REQUEST_BYTES,
			frame:        MAX_RESPONSE_BYTES,
			response:     MAX_RESPONSE_BYTES,
		},
	))
}

struct JsonSearchDecoder {
	style:    JsonSearchStyle,
	/// Requested result count; only the Hacker News merge applies it.
	limit:    u32,
	buffer:   BytesMut,
	finished: bool,
}

impl Decoder for JsonSearchDecoder {
	fn push(&mut self, frame: Frame, _emit: &mut dyn FnMut(RawEvent)) -> Result<(), Error> {
		if self.finished {
			return Ok(());
		}
		let Frame::Raw(bytes) = frame else {
			return Err(protocol_error("json_search_unexpected_frame"));
		};
		if self.buffer.len().saturating_add(bytes.len()) > MAX_RESPONSE_BYTES as usize {
			self.finished = true;
			self.buffer.clear();
			return Err(protocol_error("json_search_response_too_large"));
		}
		self.buffer.extend_from_slice(&bytes);
		Ok(())
	}

	fn finish(&mut self, emit: &mut dyn FnMut(RawEvent)) -> Result<(), Error> {
		if self.finished {
			return Ok(());
		}
		self.finished = true;
		let value: Value = serde_json::from_slice(&self.buffer)
			.map_err(|_| protocol_error("json_search_response_malformed"))?;
		if value.get("error").is_some() || value.get("success") == Some(&Value::Bool(false)) {
			emit(RawEvent::Failure(provider_error()));
			return Ok(());
		}
		let items = result_items(self.style, &value)
			.ok_or_else(|| protocol_error("json_search_results_missing"))?;
		let results: Vec<SearchResult> = if matches!(self.style, JsonSearchStyle::HackerNews) {
			hacker_news_results(items, self.limit)
		} else {
			items.iter().filter_map(project_item).collect()
		};
		let results = results
			.into_iter()
			.enumerate()
			.map(|(index, mut result)| {
				result.rank = u32::try_from(index + 1).unwrap_or(u32::MAX);
				result
			})
			.collect();
		emit(RawEvent::Answer(AnswerBody::Search(SearchResults {
			results,
			answer: string(&value, &["answer"]).map(Str::new),
			usage: Usage { search_calls: 1, source: UsageSource::Measured, ..Usage::default() },
			metadata: Default::default(),
		})));
		Ok(())
	}
}

fn project_item(item: &Value) -> Option<SearchResult> {
	let url = string(item, &["url", "link", "href"])?;
	let title = string(item, &["title", "name"]).unwrap_or(url);
	let snippet = string(item, &["description", "snippet", "content", "markdown"]);
	Some(SearchResult {
		rank:         0,
		url:          Str::new(url),
		title:        Str::new(title),
		snippet:      snippet.map(Str::new),
		score:        number(item, &["score"]),
		published_at: None,
		author:       string(item, &["author"]).map(Str::new),
	})
}

fn result_items(style: JsonSearchStyle, value: &Value) -> Option<&[Value]> {
	let direct = |key| value.get(key).and_then(Value::as_array).map(Vec::as_slice);
	match style {
		JsonSearchStyle::Firecrawl => direct("results").or_else(|| direct("data")).or_else(|| {
			value
				.pointer("/data/web")
				.and_then(Value::as_array)
				.map(Vec::as_slice)
		}),
		JsonSearchStyle::Brave => value
			.pointer("/web/results")
			.and_then(Value::as_array)
			.map(Vec::as_slice),
		JsonSearchStyle::Jina => value
			.as_array()
			.map(Vec::as_slice)
			.or_else(|| direct("data"))
			.or_else(|| direct("results")),
		JsonSearchStyle::Tinyfish | JsonSearchStyle::Searxng => {
			direct("results").or_else(|| direct("data"))
		},
		JsonSearchStyle::HackerNews => direct("hits"),
		JsonSearchStyle::Keenable => direct("results"),
	}
}

/// Kind of one Hacker News hit, read from its Algolia `_tags`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HackerNewsKind {
	Story,
	Comment,
}

/// Projects Algolia hits into results. Stories lead and take half the slots,
/// comments take the rest, and either kind backfills the other's shortfall.
/// Each kind keeps Algolia's relevance order, an item id appears once, polls
/// and hits without a numeric id are skipped, and at most `limit` results
/// (capped at [`HACKER_NEWS_MAX_RESULTS`]) are returned.
fn hacker_news_results(hits: &[Value], limit: u32) -> Vec<SearchResult> {
	let limit = usize::try_from(limit.min(HACKER_NEWS_MAX_RESULTS)).unwrap_or(0);
	let mut seen = Vec::new();
	let mut stories = Vec::new();
	let mut comments = Vec::new();
	for hit in hits {
		let Some(kind) = hacker_news_kind(hit) else {
			continue;
		};
		let Some(id) =
			string(hit, &["objectID"]).filter(|id| id.bytes().all(|byte| byte.is_ascii_digit()))
		else {
			continue;
		};
		if seen.contains(&id) {
			continue;
		}
		seen.push(id);
		let result = hacker_news_result(hit, id, kind);
		match kind {
			HackerNewsKind::Story => stories.push(result),
			HackerNewsKind::Comment => comments.push(result),
		}
	}
	let story_slots = limit.div_ceil(2).max(limit.saturating_sub(comments.len()));
	stories.truncate(story_slots);
	comments.truncate(limit.saturating_sub(stories.len()));
	stories.append(&mut comments);
	stories
}

fn hacker_news_kind(hit: &Value) -> Option<HackerNewsKind> {
	let tags = hit.get("_tags").and_then(Value::as_array)?;
	let tagged = |tag: &str| tags.iter().any(|value| value.as_str() == Some(tag));
	if tagged("comment") {
		Some(HackerNewsKind::Comment)
	} else if tagged("story") {
		Some(HackerNewsKind::Story)
	} else {
		None
	}
}

/// One hit as a result linking its discussion page, so `read` renders the
/// thread and the result stays on `news.ycombinator.com`.
fn hacker_news_result(hit: &Value, id: &str, kind: HackerNewsKind) -> SearchResult {
	let url = format!("{HACKER_NEWS_ITEM_URL}{id}");
	let author = string(hit, &["author"]);
	let (title, snippet) = match kind {
		HackerNewsKind::Story => {
			let title = string(hit, &["title"]).unwrap_or(url.as_str()).to_owned();
			let points = hit.get("points").and_then(Value::as_u64).unwrap_or(0);
			let replies = hit.get("num_comments").and_then(Value::as_u64).unwrap_or(0);
			let mut snippet = format!("{points} points, {replies} comments");
			if let Some(author) = author {
				snippet.push_str(", by ");
				snippet.push_str(author);
			}
			let link = string(hit, &["url"]).map(str::to_owned);
			let text = string(hit, &["story_text"]).map(hacker_news_text);
			for part in [link, text]
				.into_iter()
				.flatten()
				.filter(|part| !part.is_empty())
			{
				snippet.push_str(" \u{2014} ");
				snippet.push_str(&part);
			}
			(title, Some(snippet))
		},
		HackerNewsKind::Comment => {
			let by =
				author.map_or_else(|| "Comment".to_owned(), |author| format!("Comment by {author}"));
			let title = match string(hit, &["story_title"]) {
				Some(story) => format!("{by} on: {story}"),
				None => by,
			};
			let snippet = string(hit, &["comment_text"])
				.map(hacker_news_text)
				.filter(|text| !text.is_empty());
			(title, snippet)
		},
	};
	SearchResult {
		rank:         0,
		url:          Str::new(url),
		title:        Str::new(title),
		snippet:      snippet.map(|text| Str::new(bounded_snippet(text))),
		score:        None,
		published_at: string(hit, &["created_at"]).and_then(parse_rfc3339),
		author:       author.map(Str::new),
	}
}

/// Single-line text from a Hacker News HTML body: tags become spaces, the
/// entities HN emits are decoded, and whitespace collapses.
fn hacker_news_text(html: &str) -> String {
	let mut stripped = String::with_capacity(html.len());
	let mut in_tag = false;
	for ch in html.chars() {
		match ch {
			'<' => {
				in_tag = true;
				stripped.push(' ');
			},
			'>' if in_tag => in_tag = false,
			_ if !in_tag => stripped.push(ch),
			_ => {},
		}
	}
	let decoded = stripped
		.replace("&#x27;", "'")
		.replace("&#39;", "'")
		.replace("&quot;", "\"")
		.replace("&#x2F;", "/")
		.replace("&gt;", ">")
		.replace("&lt;", "<")
		.replace("&amp;", "&");
	decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bounded_snippet(mut text: String) -> String {
	if let Some((index, _)) = text.char_indices().nth(HACKER_NEWS_SNIPPET_CHARS) {
		text.truncate(index);
		text.push('\u{2026}');
	}
	text
}

fn string<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
	keys
		.iter()
		.find_map(|key| value.get(*key).and_then(Value::as_str))
		.filter(|value| !value.trim().is_empty())
}
fn number(value: &Value, keys: &[&str]) -> Option<f32> {
	keys
		.iter()
		.find_map(|key| value.get(*key).and_then(Value::as_f64))
		.filter(|value| value.is_finite())
		.map(|value| value as f32)
}
fn encoding_error(reason: &'static str) -> Error {
	Error::new(
		ErrorKind::InvalidRequest,
		ErrorPhase::Encoding,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
	.detail(ErrorDetail::protocol(ReasonId(sf!(reason))))
}
fn protocol_error(reason: &'static str) -> Error {
	Error::new(
		ErrorKind::ProviderContractMismatch,
		ErrorPhase::Streaming,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
	.detail(ErrorDetail::protocol(ReasonId(sf!(reason))))
}
fn provider_error() -> Error {
	Error::new(
		ErrorKind::Protocol,
		ErrorPhase::Streaming,
		RetryAction::ReselectRoute,
		ExecutionReceipt::default(),
	)
	.code(sf!("search_provider_error"))
	.detail(ErrorDetail::provider(sf!("Search provider rejected the request")))
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, UNIX_EPOCH};

	use super::*;

	const HACKER_NEWS_HITS: &[u8] = br#"{"hits":[
		{"objectID":"101","_tags":["story","author_pg","story_101"],"title":"First story","url":"https://example.com/first","author":"pg","points":120,"num_comments":45,"created_at":"1970-01-01T00:00:01Z"},
		{"objectID":"201","_tags":["comment","author_dang","story_101"],"comment_text":"<p>It&#x27;s &quot;fast&quot; &amp; small</p><p>Second   line</p>","author":"dang","story_title":"First story"},
		{"objectID":"102","_tags":["story","author_tptacek","story_102"],"title":"Ask HN: Second","story_text":"Text <i>body</i>","author":"tptacek","points":7,"num_comments":2},
		{"objectID":"101","_tags":["story","story_101"],"title":"Duplicate of the first"},
		{"objectID":"301","_tags":["poll","story_301"],"title":"A poll"},
		{"objectID":"javascript:alert(1)","_tags":["story"],"title":"Bad id"},
		{"objectID":"202","_tags":["comment","story_102"],"comment_text":"no author"},
		{"objectID":"103","_tags":["story","story_103"],"title":"Third story"},
		{"objectID":"203","_tags":["comment","story_103"],"comment_text":"third comment","author":"a"}
	],"nbHits":9}"#;

	fn request(max_results: u32) -> SearchRequest {
		SearchRequest::new(sf!("rust async"), max_results)
	}

	fn decode(style: JsonSearchStyle, limit: u32, fixture: &[u8], chunk: usize) -> Vec<RawEvent> {
		let mut decoder =
			JsonSearchDecoder { style, limit, buffer: BytesMut::new(), finished: false };
		let mut events = Vec::new();
		for part in fixture.chunks(chunk) {
			decoder
				.push(Frame::Raw(Bytes::copy_from_slice(part)), &mut |event| events.push(event))
				.expect("response fragment");
		}
		assert!(events.is_empty());
		decoder
			.finish(&mut |event| events.push(event))
			.expect("response");
		events
	}

	fn results(events: &[RawEvent]) -> &[SearchResult] {
		let [RawEvent::Answer(AnswerBody::Search(answer))] = events else {
			panic!("one typed search answer expected");
		};
		&answer.results
	}

	fn urls(results: &[SearchResult]) -> Vec<&str> {
		results.iter().map(|result| result.url.as_str()).collect()
	}

	#[test]
	fn hacker_news_request_is_one_get_for_stories_and_comments() {
		let encoded = encode(JsonSearchStyle::HackerNews, "https://hn.algolia.com", &request(10))
			.expect("request");
		assert_eq!(encoded.method, RequestMethod::Get);
		assert_eq!(
			encoded.uri.as_str(),
			"https://hn.algolia.com/api/v1/search?query=rust+async&tags=%28story%2Ccomment%29&hitsPerPage=20",
		);
		let BodySource::Bytes(body) = &encoded.body else {
			panic!("byte body expected");
		};
		assert!(body.is_empty());

		let bounded = encode(JsonSearchStyle::HackerNews, "https://hn.algolia.com/", &request(100))
			.expect("request");
		assert!(bounded.uri.as_str().ends_with("&hitsPerPage=60"), "{}", bounded.uri);
		assert!(encode(JsonSearchStyle::HackerNews, "https://hn.algolia.com", &request(0)).is_err());
	}

	#[test]
	fn hacker_news_stories_lead_and_comments_take_the_rest() {
		let events = decode(JsonSearchStyle::HackerNews, 4, HACKER_NEWS_HITS, 11);
		let answer = results(&events);
		assert_eq!(urls(answer), [
			"https://news.ycombinator.com/item?id=101",
			"https://news.ycombinator.com/item?id=102",
			"https://news.ycombinator.com/item?id=201",
			"https://news.ycombinator.com/item?id=202",
		]);
		assert_eq!(answer.iter().map(|result| result.rank).collect::<Vec<_>>(), [1, 2, 3, 4]);
		assert_eq!(
			answer
				.iter()
				.map(|result| result.title.as_str())
				.collect::<Vec<_>>(),
			["First story", "Ask HN: Second", "Comment by dang on: First story", "Comment"],
		);
		assert_eq!(
			answer[0].snippet.as_deref(),
			Some("120 points, 45 comments, by pg \u{2014} https://example.com/first"),
		);
		assert_eq!(
			answer[1].snippet.as_deref(),
			Some("7 points, 2 comments, by tptacek \u{2014} Text body"),
		);
		assert_eq!(answer[2].snippet.as_deref(), Some("It's \"fast\" & small Second line"));
		assert_eq!(answer[3].snippet.as_deref(), Some("no author"));
		assert_eq!(answer[0].author.as_deref(), Some("pg"));
		assert_eq!(answer[3].author, None);
		assert_eq!(answer[0].published_at, Some(UNIX_EPOCH + Duration::from_secs(1)));
		assert_eq!(answer[1].published_at, None);
	}

	#[test]
	fn hacker_news_merge_is_deterministic_and_backfills_the_shorter_kind() {
		let first = decode(JsonSearchStyle::HackerNews, 10, HACKER_NEWS_HITS, 7);
		let second = decode(JsonSearchStyle::HackerNews, 10, HACKER_NEWS_HITS, 64);
		assert_eq!(urls(results(&first)), urls(results(&second)));
		assert_eq!(urls(results(&first)), [
			"https://news.ycombinator.com/item?id=101",
			"https://news.ycombinator.com/item?id=102",
			"https://news.ycombinator.com/item?id=103",
			"https://news.ycombinator.com/item?id=201",
			"https://news.ycombinator.com/item?id=202",
			"https://news.ycombinator.com/item?id=203",
		]);
		let one = decode(JsonSearchStyle::HackerNews, 1, HACKER_NEWS_HITS, 64);
		assert_eq!(urls(results(&one)), ["https://news.ycombinator.com/item?id=101"]);
	}

	#[test]
	fn hacker_news_results_and_snippets_are_bounded() {
		let hits = (1..=40)
			.map(|id| format!(r#"{{"objectID":"{id}","_tags":["story"],"title":"Story {id}"}}"#))
			.collect::<Vec<_>>()
			.join(",");
		let fixture = format!(r#"{{"hits":[{hits}]}}"#);
		let events = decode(JsonSearchStyle::HackerNews, 100, fixture.as_bytes(), 256);
		let answer = results(&events);
		assert_eq!(answer.len(), 30);
		assert_eq!(answer.last().map(|result| result.rank), Some(30));

		let long = "a".repeat(2_000);
		let fixture =
			format!(r#"{{"hits":[{{"objectID":"9","_tags":["comment"],"comment_text":"{long}"}}]}}"#);
		let events = decode(JsonSearchStyle::HackerNews, 5, fixture.as_bytes(), 256);
		let snippet = results(&events)[0].snippet.as_deref().expect("snippet");
		assert_eq!(snippet.chars().count(), HACKER_NEWS_SNIPPET_CHARS + 1);
		assert!(snippet.ends_with('\u{2026}'));
	}

	#[test]
	fn hacker_news_response_without_hits_fails_bounded() {
		let mut decoder = JsonSearchDecoder {
			style:    JsonSearchStyle::HackerNews,
			limit:    10,
			buffer:   BytesMut::new(),
			finished: false,
		};
		decoder
			.push(Frame::Raw(Bytes::from_static(br#"{"nbHits":0}"#)), &mut |_| {})
			.expect("bounded fragment");
		let error = decoder.finish(&mut |_| {}).expect_err("hits missing");
		assert!(matches!(
			error.detail_ref(),
			Some(ErrorDetail::Protocol { reason }) if reason.0.as_str() == "json_search_results_missing"
		));
	}

	#[test]
	fn keenable_results_decode_through_the_shared_projection() {
		let fixture = br#"{"results":[
			{"title":"Keenable","url":"https://k.example/a","snippet":"first","published_at":"2025-01-01"},
			{"title":"No URL"}
		]}"#;
		let events = decode(JsonSearchStyle::Keenable, 10, fixture, 9);
		let answer = results(&events);
		assert_eq!(urls(answer), ["https://k.example/a"]);
		assert_eq!(answer[0].title.as_str(), "Keenable");
		assert_eq!(answer[0].snippet.as_deref(), Some("first"));
	}
}
