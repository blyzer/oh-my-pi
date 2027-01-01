//! Typed `ChatGPT` Codex Responses Lite, WebSocket, continuation, and
//! discovery shapes.

use omp_core::{Str, sf};
use serde::{Deserialize, Serialize};

use super::{
	Codec, DecodeContext, Decoder, DecoderState, EncodeContext, EncodedRequest, RawEvent,
	RequestHeader, RequestMethod, SizeBounds,
	openai_responses::{
		OpenAiResponsesCodec, OpenAiResponsesDecoder, OpenAiResponsesOptions, ResponsesInputContent,
		ResponsesInputItem, ResponsesInputItemKind, ResponsesMetadata, ResponsesMetadataValue,
		ResponsesNamedToolKind, ResponsesOutputItem, ResponsesOutputItemKind, ResponsesReasoning,
		ResponsesRequest, ResponsesRole, ResponsesStreamEvent, ResponsesStreamEventKind,
		ResponsesStreamOptions, ResponsesTool, ResponsesToolChoice, ResponsesToolChoiceMode,
		ResponsesToolKind, hosted_image_body,
	},
};
use crate::{
	call::{AccountRoutingContext as CallAccountRoutingContext, OperationCall},
	catalog::{
		CodexTransportPreference, ModelCapabilities as CatalogModelCapabilities, OperationBits,
		OperationKind, ProviderId, RouteId,
	},
	error::Error,
	transport::Frame,
};

/// Codex Desktop protocol version shared by chat, discovery, and live voice.
pub const CODEX_CLIENT_VERSION: &str = "0.144.1";
const CODEX_ORIGINATOR: &str = "omp";
const CODEX_DISCOVERY_SOURCE: &str = "openai_codex_models";
const CODEX_RESIDENCY_HEADER: &str = "x-openai-internal-codex-residency";

/// Codex wire transport selected for one attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexWireTransport {
	/// HTTP POST with SSE response framing.
	Http,
	/// Reused WebSocket carrying `response.create` frames.
	WebSocket,
}

/// Stable session and turn identity supplied outside the codec.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodexRequestIdentity {
	/// Stable conversation identity.
	pub session_id: Str,
	/// Stable turn identity; retries reuse it.
	pub turn_id:    Str,
	/// Optional account identity that contains no bearer bytes.
	pub account_id: Option<Str>,
	/// Optional originator label.
	pub originator: Option<Str>,
}

/// Typed Codex request options.
#[derive(Clone, Debug, Default)]
pub struct OpenAiCodexOptions {
	/// Route-selected Responses Lite mode.
	pub responses_lite:       bool,
	/// Selected HTTP or WebSocket transport.
	pub transport:            Option<CodexWireTransport>,
	/// Stable request identity.
	pub identity:             Option<CodexRequestIdentity>,
	/// Opaque caller-owned turn metadata with typed JSON scalar values.
	pub turn_metadata:        ResponsesMetadata,
	/// Deliver concurrent reasoning summaries using Codex's sequential-cutoff
	/// contract.
	pub concurrent_summaries: bool,
	/// Base Responses options.
	pub responses:            OpenAiResponsesOptions,
}

/// Responses Lite transformation failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CodexRequestError {
	/// A forced tool does not exist in the request.
	UnknownForcedTool,
	/// Continuation is not a strict append of the authoritative prior request
	/// and output.
	StaleContinuation,
	/// A native item required for replay lacks a stable identity.
	MissingItemIdentity,
}

fn apply_all_turns_context_policy(request: &mut ResponsesRequest, supported: bool) {
	if !supported
		&& let Some(reasoning) = request.reasoning.as_mut()
		&& reasoning.context.as_deref() == Some("all_turns")
	{
		reasoning.context = None;
	}
}

/// Applies the Codex full Responses contract and optional Responses Lite
/// rewrite.
pub fn transform_codex_request(
	request: &mut ResponsesRequest,
	responses_lite: bool,
	concurrent_summaries: bool,
) -> Result<(), CodexRequestError> {
	request.store = false;
	request.stream = true;
	if !request
		.include
		.iter()
		.any(|value| value == "reasoning.encrypted_content")
	{
		request.include.push(sf!("reasoning.encrypted_content"));
	}
	if let Some(reasoning) = request.reasoning.as_mut()
		&& reasoning.effort.is_some()
		&& reasoning.summary.is_none()
	{
		reasoning.summary = Some(Some(sf!("auto")));
	}
	if concurrent_summaries {
		request.stream_options = Some(ResponsesStreamOptions {
			include_obfuscation:        None,
			reasoning_summary_delivery: Some(sf!("sequential_cutoff")),
		});
	}
	if !responses_lite {
		return Ok(());
	}

	request.temperature = None;
	request.top_p = None;
	request.presence_penalty = None;
	request.frequency_penalty = None;
	request.max_output_tokens = None;
	request.parallel_tool_calls = Some(false);
	request.prompt_cache_retention = None;
	if let Some(reasoning) = request.reasoning.as_mut() {
		reasoning.context = Some(sf!("all_turns"));
	} else {
		request.reasoning = Some(ResponsesReasoning {
			effort:  None,
			summary: None,
			mode:    None,
			context: Some(sf!("all_turns")),
		});
	}
	for item in &mut request.input {
		if item.kind != Some(ResponsesInputItemKind::ComputerCall) {
			item.id = None;
		}
		if let Some(parts) = item.content.parts_mut() {
			for content in parts {
				content.detail = None;
			}
		}
	}
	request
		.input
		.retain(|item| item.kind != Some(ResponsesInputItemKind::ItemReference));

	let instructions = request.instructions.take();
	let selected = match request.tool_choice.as_ref() {
		Some(ResponsesToolChoice::Named(choice)) => Some((choice.kind, choice.name.clone())),
		_ => None,
	};
	let mut additional_tools = Vec::new();
	if let Some((kind, name)) = selected {
		additional_tools.extend(
			request
				.tools
				.iter()
				.filter(|tool| tool_matches_choice(tool, kind, name.as_ref()))
				.cloned(),
		);
		if additional_tools.is_empty()
			&& matches!(
				kind,
				ResponsesNamedToolKind::Function
					| ResponsesNamedToolKind::Custom
					| ResponsesNamedToolKind::Computer
			) {
			return Err(CodexRequestError::UnknownForcedTool);
		}
	} else {
		additional_tools.extend(
			request
				.tools
				.iter()
				.filter(|tool| {
					matches!(
						tool.kind,
						ResponsesToolKind::Function
							| ResponsesToolKind::Custom
							| ResponsesToolKind::Computer
					)
				})
				.cloned(),
		);
	}
	request.tools.clear();
	request.additional_tools.clear();
	if !additional_tools.is_empty() {
		request.input.insert(0, ResponsesInputItem {
			kind: Some(ResponsesInputItemKind::AdditionalTools),
			id: None,
			role: Some(ResponsesRole::Developer),
			content: ResponsesInputContent::default(),
			name: None,
			call_id: None,
			arguments: None,
			input: None,
			output: None,
			summary: Vec::new(),
			encrypted_content: None,
			actions: Vec::new(),
			pending_safety_checks: Vec::new(),
			acknowledged_safety_checks: Vec::new(),
			status: None,
			tools: additional_tools,
			cache_control: None,
			metadata: ResponsesMetadata::new(),
		});
	}
	if let Some(instructions) = instructions {
		let position = usize::from(
			!request.input.is_empty()
				&& request.input[0].kind == Some(ResponsesInputItemKind::AdditionalTools),
		);
		let mut message = ResponsesInputItem::message(ResponsesRole::Developer, vec![
			super::openai_responses::ResponsesContent::input_text(instructions),
		]);
		message.kind = Some(ResponsesInputItemKind::Message);
		request.input.insert(position, message);
	}
	request.tool_choice = Some(match request.tool_choice.take() {
		Some(ResponsesToolChoice::Mode(
			mode @ (ResponsesToolChoiceMode::None | ResponsesToolChoiceMode::Required),
		)) => ResponsesToolChoice::Mode(mode),
		Some(ResponsesToolChoice::Named(choice))
			if matches!(
				choice.kind,
				ResponsesNamedToolKind::Function
					| ResponsesNamedToolKind::Custom
					| ResponsesNamedToolKind::Computer
			) =>
		{
			ResponsesToolChoice::Mode(ResponsesToolChoiceMode::Required)
		},
		_ => ResponsesToolChoice::Mode(ResponsesToolChoiceMode::Auto),
	});
	Ok(())
}

fn tool_matches_choice(
	tool: &ResponsesTool,
	kind: ResponsesNamedToolKind,
	name: Option<&Str>,
) -> bool {
	match kind {
		ResponsesNamedToolKind::Function => {
			tool.kind == ResponsesToolKind::Function && tool.name.as_ref() == name
		},
		ResponsesNamedToolKind::Custom => {
			tool.kind == ResponsesToolKind::Custom && tool.name.as_ref() == name
		},
		ResponsesNamedToolKind::Computer => tool.kind == ResponsesToolKind::Computer,
		ResponsesNamedToolKind::WebSearch => tool.kind == ResponsesToolKind::WebSearch,
		ResponsesNamedToolKind::FileSearch => tool.kind == ResponsesToolKind::FileSearch,
		ResponsesNamedToolKind::CodeInterpreter => tool.kind == ResponsesToolKind::CodeInterpreter,
	}
}

/// Applies stable Codex identity and WebSocket-mirrored session metadata.
pub fn apply_codex_client_metadata(
	request: &mut ResponsesRequest,
	identity: &CodexRequestIdentity,
	transport: CodexWireTransport,
	responses_lite: bool,
	turn_state: Option<&str>,
	turn_metadata: &ResponsesMetadata,
) {
	let mut metadata = turn_metadata.clone();
	metadata.insert(sf!("session_id"), ResponsesMetadataValue::String(identity.session_id.clone()));
	metadata.insert(sf!("turn_id"), ResponsesMetadataValue::String(identity.turn_id.clone()));
	metadata.insert(sf!("responses_lite"), ResponsesMetadataValue::Bool(responses_lite));
	if let Some(account) = &identity.account_id {
		metadata.insert(sf!("account_id"), ResponsesMetadataValue::String(account.clone()));
	}
	if let Some(originator) = &identity.originator {
		metadata.insert(sf!("originator"), ResponsesMetadataValue::String(originator.clone()));
	}
	if transport == CodexWireTransport::WebSocket {
		metadata.insert(sf!("transport"), ResponsesMetadataValue::String(sf!("websocket")));
		if let Some(state) = turn_state {
			metadata.insert(sf!("turn_state"), ResponsesMetadataValue::String(Str::new(state)));
		}
	}
	request.client_metadata = Some(metadata);
}
/// Adds a region-pinned workspace's residency to Codex request headers
/// without replacing a caller-supplied value.
pub fn apply_codex_residency_header(
	headers: &mut Vec<RequestHeader>,
	account: Option<&CallAccountRoutingContext>,
) {
	if headers
		.iter()
		.any(|header| header.name.eq_ignore_ascii_case(CODEX_RESIDENCY_HEADER))
	{
		return;
	}
	let Some(residency) = account.and_then(|account| account.region.as_ref()) else {
		return;
	};
	headers.push(RequestHeader {
		name:  Str::new_static(CODEX_RESIDENCY_HEADER),
		value: Str::new(residency.as_str()),
	});
}

/// Resolves a configured endpoint to `/codex/responses` without duplicating the
/// suffix.
pub fn resolve_codex_responses_url(base_url: &str) -> Str {
	let base = base_url.trim_end_matches('/');
	if base.ends_with("/codex/responses") {
		Str::new(base)
	} else if base.ends_with("/codex") {
		sf!("{base}/responses")
	} else {
		sf!("{base}/codex/responses")
	}
}

/// Converts a Codex HTTP endpoint to a WebSocket endpoint.
pub fn codex_websocket_url(url: &str) -> Result<Str, CodexWebSocketProtocolError> {
	if let Some(rest) = url.strip_prefix("https://") {
		Ok(sf!("wss://{rest}"))
	} else if let Some(rest) = url.strip_prefix("http://") {
		Ok(sf!("ws://{rest}"))
	} else if url.starts_with("wss://") || url.starts_with("ws://") {
		Ok(Str::new(url))
	} else {
		Err(CodexWebSocketProtocolError::InvalidEndpoint)
	}
}

/// WebSocket request discriminator.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CodexResponseCreateKind {
	/// Create a response.
	#[serde(rename = "response.create")]
	ResponseCreate,
}

/// Typed Codex WebSocket request frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodexResponseCreate {
	/// Frame discriminator.
	#[serde(rename = "type")]
	pub kind:    CodexResponseCreateKind,
	/// Flattened typed Responses request.
	#[serde(flatten)]
	pub request: ResponsesRequest,
}

/// Protocol violation that makes continued socket reuse unsafe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexWebSocketProtocolError {
	/// Endpoint had no HTTP or WebSocket scheme.
	InvalidEndpoint,
	/// A second response was interleaved into the active request.
	InterleavedResponse,
	/// Sequence numbers regressed or repeated.
	RegressingSequence,
	/// Continuation was not a strict input append.
	StaleContinuation,
}

/// Result of routing one inbound WebSocket frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexFrameDisposition {
	/// Ignore a stale, pre-handshake, or post-terminal frame.
	Drop,
	/// Accept a correlated nonterminal frame.
	Accept,
	/// Accept the one authoritative terminal frame.
	Terminal,
}

/// Per-request WebSocket frame correlator.
#[derive(Clone, Debug, Default)]
pub struct CodexFrameRouter {
	active_response_id: Option<Str>,
	last_sequence:      Option<u64>,
	terminal:           bool,
}

impl CodexFrameRouter {
	/// Routes a typed Responses frame while enforcing response and sequence
	/// correlation.
	pub fn route(
		&mut self,
		event: &ResponsesStreamEvent,
	) -> Result<CodexFrameDisposition, CodexWebSocketProtocolError> {
		if self.terminal {
			return Ok(CodexFrameDisposition::Drop);
		}
		let response_id = event
			.response
			.as_ref()
			.and_then(|response| response.id.as_ref());
		if self.active_response_id.is_none() {
			if event.kind != ResponsesStreamEventKind::Created {
				return Ok(CodexFrameDisposition::Drop);
			}
			let Some(response_id) = response_id else {
				return Ok(CodexFrameDisposition::Drop);
			};
			self.active_response_id = Some(response_id.clone());
		} else if let Some(response_id) = response_id
			&& self.active_response_id.as_ref() != Some(response_id)
		{
			return Err(CodexWebSocketProtocolError::InterleavedResponse);
		}
		if let Some(sequence) = event.sequence_number {
			if self
				.last_sequence
				.is_some_and(|previous| sequence <= previous)
			{
				return Err(CodexWebSocketProtocolError::RegressingSequence);
			}
			self.last_sequence = Some(sequence);
		}
		if is_terminal(event.kind) {
			self.terminal = true;
			Ok(CodexFrameDisposition::Terminal)
		} else {
			Ok(CodexFrameDisposition::Accept)
		}
	}

	/// Borrows the active response identity.
	pub fn active_response_id(&self) -> Option<&str> {
		self.active_response_id.as_deref()
	}
}

const fn is_terminal(kind: ResponsesStreamEventKind) -> bool {
	matches!(
		kind,
		ResponsesStreamEventKind::Completed
			| ResponsesStreamEventKind::Incomplete
			| ResponsesStreamEventKind::Done
			| ResponsesStreamEventKind::Failed
			| ResponsesStreamEventKind::Cancelled
			| ResponsesStreamEventKind::Error
	)
}

/// Successful continuation state retained after an authoritative terminal
/// response.
#[derive(Clone, Debug)]
pub struct CodexContinuationState {
	request:        ResponsesRequest,
	response_id:    Str,
	response_items: Vec<ResponsesOutputItem>,
}

impl CodexContinuationState {
	/// Captures authoritative successful state.
	pub const fn new(
		request: ResponsesRequest,
		response_id: Str,
		response_items: Vec<ResponsesOutputItem>,
	) -> Self {
		Self { request, response_id, response_items }
	}

	/// Builds a strict delta-only `response.create` frame. The per-turn service
	/// tier does not break an otherwise identical continuation chain.
	pub fn continuation_frame(
		&self,
		current: &ResponsesRequest,
	) -> Result<CodexResponseCreate, CodexRequestError> {
		let previous_len = self.request.input.len();
		let replayed_len = self.response_items.len();
		let mut previous_shape = self.request.clone();
		previous_shape.input.clear();
		previous_shape.client_metadata = None;
		previous_shape.service_tier = None;
		let mut current_shape = current.clone();
		current_shape.input.clear();
		current_shape.client_metadata = None;
		current_shape.service_tier = None;
		if current_shape != previous_shape
			|| current.input.len() <= previous_len.saturating_add(replayed_len)
		{
			return Err(CodexRequestError::StaleContinuation);
		}
		if current.input[..previous_len] != self.request.input[..] {
			return Err(CodexRequestError::StaleContinuation);
		}
		for (position, output) in self.response_items.iter().enumerate() {
			let Some(current_item) = current.input.get(previous_len + position) else {
				return Err(CodexRequestError::StaleContinuation);
			};
			if !output_matches_replay(output, current_item) {
				return Err(CodexRequestError::StaleContinuation);
			}
		}
		let mut request = current.clone();
		request.input = current.input[previous_len + replayed_len..].to_vec();
		request.previous_response_id = Some(self.response_id.clone());
		Ok(CodexResponseCreate { kind: CodexResponseCreateKind::ResponseCreate, request })
	}
}

fn output_matches_replay(output: &ResponsesOutputItem, input: &ResponsesInputItem) -> bool {
	match output.kind {
		ResponsesOutputItemKind::FunctionCall => {
			input.kind == Some(ResponsesInputItemKind::FunctionCall)
				&& input.call_id == output.call_id
				&& input.name == output.name
				&& input.arguments == output.arguments
		},
		ResponsesOutputItemKind::CustomToolCall => {
			input.kind == Some(ResponsesInputItemKind::CustomToolCall)
				&& input.call_id == output.call_id
				&& input.name == output.name
				&& input.input == output.input
		},
		ResponsesOutputItemKind::ComputerCall => {
			input.kind == Some(ResponsesInputItemKind::ComputerCall)
				&& input.call_id == output.call_id
				&& input.actions == output.actions
		},
		_ => false,
	}
}

/// Produces a full-context HTTP fallback body by removing WebSocket-only
/// continuation state.
pub fn codex_http_fallback_body(full_request: &ResponsesRequest) -> ResponsesRequest {
	let mut request = full_request.clone();
	request.previous_response_id = None;
	request
}

/// WebSocket failure class used only to report replay/fallback evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexWebSocketFailure {
	/// Caller cancellation.
	Cancelled,
	/// Socket cannot be reused and HTTP fallback may be considered.
	ConnectionFatal,
	/// Retryable empty transport attempt.
	RetryableTransport,
	/// Retryable provider signal that must not silently switch transport.
	RetryableProvider,
	/// Nonretryable provider failure.
	Provider,
}

/// Delivery facts required by the outer retry layer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CodexReplaySafety {
	/// Ordinary output was delivered.
	pub committed:           bool,
	/// A tool call was delivered to the consumer.
	pub delivered_tool_call: bool,
	/// An authoritative terminal event was delivered.
	pub terminal:            bool,
	/// Request body evidence permits a fresh replay.
	pub replayable_body:     bool,
}

/// Evidence-only fallback recommendation; this module never performs retry or
/// I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexFallbackEvidence {
	/// Outer policy may reconnect WebSocket within its explicit budget.
	ReconnectWebSocket,
	/// Outer policy may replay the authoritative full body over HTTP.
	ReplayOverHttp,
	/// Surface the original failure.
	Surface,
	/// Surface cancellation.
	Cancelled,
}

/// Classifies fallback evidence without performing retry.
pub const fn classify_codex_fallback(
	failure: CodexWebSocketFailure,
	safety: CodexReplaySafety,
	retries: u32,
	retry_budget: u32,
) -> CodexFallbackEvidence {
	if matches!(failure, CodexWebSocketFailure::Cancelled) {
		return CodexFallbackEvidence::Cancelled;
	}
	if safety.committed || safety.delivered_tool_call || safety.terminal || !safety.replayable_body {
		return CodexFallbackEvidence::Surface;
	}
	match failure {
		CodexWebSocketFailure::ConnectionFatal => CodexFallbackEvidence::ReplayOverHttp,
		CodexWebSocketFailure::RetryableTransport if retries < retry_budget => {
			CodexFallbackEvidence::ReconnectWebSocket
		},
		CodexWebSocketFailure::RetryableTransport => CodexFallbackEvidence::ReplayOverHttp,
		CodexWebSocketFailure::RetryableProvider | CodexWebSocketFailure::Provider => {
			CodexFallbackEvidence::Surface
		},
		CodexWebSocketFailure::Cancelled => CodexFallbackEvidence::Cancelled,
	}
}

/// Codex codec combining Responses lowering with Lite and WebSocket shaping.
#[derive(Clone, Debug, Default)]
pub struct OpenAiCodexCodec {
	responses: OpenAiResponsesCodec,
	options:   OpenAiCodexOptions,
}

impl OpenAiCodexCodec {
	/// Constructs a typed Codex codec.
	pub fn new(options: OpenAiCodexOptions) -> Self {
		Self { responses: OpenAiResponsesCodec::new(options.responses.clone()), options }
	}

	/// Borrows the underlying Responses codec.
	pub const fn responses(&self) -> &OpenAiResponsesCodec {
		&self.responses
	}

	/// Constructs a fresh shared Responses event decoder.
	pub fn responses_decoder(&self) -> OpenAiResponsesDecoder {
		OpenAiResponsesDecoder::default()
	}

	/// Borrows typed Codex options.
	pub const fn options(&self) -> &OpenAiCodexOptions {
		&self.options
	}
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CodexModelsPayload {
	Rows(Vec<CodexModelRow>),
	Envelope(CodexModelsEnvelope),
}

#[derive(Deserialize)]
struct CodexModelsEnvelope {
	#[serde(default)]
	models: Option<Box<CodexModelsPayload>>,
	#[serde(default)]
	data:   Option<Box<CodexModelsPayload>>,
	#[serde(default)]
	result: Option<Box<CodexModelsPayload>>,
	#[serde(default)]
	items:  Option<Box<CodexModelsPayload>>,
}

impl CodexModelsPayload {
	fn into_rows(self) -> Option<Vec<CodexModelRow>> {
		match self {
			Self::Rows(rows) => Some(rows),
			Self::Envelope(envelope) => {
				[envelope.data, envelope.models, envelope.result, envelope.items]
					.into_iter()
					.flatten()
					.find_map(|payload| payload.into_rows())
			},
		}
	}
}

#[derive(Deserialize)]
struct CodexModelRow {
	#[serde(default)]
	slug: Option<Str>,
	#[serde(default)]
	id: Option<Str>,
	#[serde(default)]
	display_name: Option<Str>,
	#[serde(default)]
	visibility: Option<Str>,
	#[serde(default)]
	context_window: Option<u64>,
	#[serde(default)]
	default_reasoning_level: Option<Str>,
	#[serde(default)]
	supported_reasoning_levels: Vec<Str>,
	#[serde(default)]
	input_modalities: Vec<Str>,
}

struct CodexModelsDecoder {
	provider: ProviderId,
	route:    RouteId,
	done:     bool,
}

impl CodexModelsDecoder {
	fn protocol_error(&self, code: &'static str) -> Error {
		use crate::{
			error::{Error, ErrorKind, ErrorPhase, RetryAction},
			receipt::ExecutionReceipt,
		};
		Error::new(
			ErrorKind::Protocol,
			ErrorPhase::Discovery,
			RetryAction::Never,
			ExecutionReceipt::default(),
		)
		.provider(self.provider.clone())
		.route(self.route.clone())
		.code(Str::new(code))
	}

	fn capabilities(row: &CodexModelRow) -> CatalogModelCapabilities {
		use crate::catalog::{
			Availability, ChatCapabilities, ModalityBits, ModelCapabilities, OperationBits,
			OperationKind, ReasoningCapabilities, ReasoningEffort, ReasoningFeatureBits,
		};
		let mut efforts = Vec::new();
		for level in row
			.default_reasoning_level
			.iter()
			.chain(row.supported_reasoning_levels.iter())
		{
			let effort = match level.as_str() {
				"none" | "off" => Some(ReasoningEffort::Off),
				"minimal" => Some(ReasoningEffort::Minimal),
				"low" => Some(ReasoningEffort::Low),
				"medium" => Some(ReasoningEffort::Medium),
				"high" => Some(ReasoningEffort::High),
				"xhigh" => Some(ReasoningEffort::Xhigh),
				"max" => Some(ReasoningEffort::Max),
				_ => None,
			};
			if let Some(effort) = effort
				&& !efforts.contains(&effort)
			{
				efforts.push(effort);
			}
		}
		let reasoning_observed = row
			.default_reasoning_level
			.as_deref()
			.is_some_and(|level| !matches!(level, "none" | "off"))
			|| !row.supported_reasoning_levels.is_empty();
		let modalities = row
			.input_modalities
			.iter()
			.fold(ModalityBits::empty(), |bits, modality| {
				bits
					| match modality.as_str() {
						"text" => ModalityBits::TEXT,
						"image" => ModalityBits::IMAGE,
						"audio" => ModalityBits::AUDIO,
						"video" => ModalityBits::VIDEO,
						"document" | "pdf" => ModalityBits::DOCUMENT,
						_ => ModalityBits::empty(),
					}
			});
		ModelCapabilities {
			operations:    OperationBits::for_kind(OperationKind::Chat),
			chat:          Some(ChatCapabilities {
				roles:             Availability::Unknown,
				mid_session_roles: Availability::Unknown,
				tools:             Availability::Unknown,
				structured_output: Availability::Unknown,
				grammar:           Availability::Unknown,
				text_verbosity:    Availability::Unknown,
				reasoning:         if reasoning_observed {
					Availability::Native(ReasoningCapabilities {
						features:              ReasoningFeatureBits::EFFORT,
						efforts:               efforts.into_boxed_slice(),
						minimum_budget_tokens: None,
						maximum_budget_tokens: None,
					})
				} else {
					Availability::Unknown
				},
				input_modalities:  if modalities.bits() == 0 {
					Availability::Unknown
				} else {
					Availability::Native(modalities)
				},
				hosted_tools:      Availability::Unknown,
				image_input:       Availability::Unknown,
				prompt_caching:    Availability::Unknown,
				service_tiers:     Availability::Unknown,
				sampling:          Availability::Unknown,
				safety:            Availability::Unknown,
				determinism:       Availability::Unknown,
				server_state:      Availability::Unknown,
				logprobs:          Availability::Unknown,
			}),
			embeddings:    None,
			image:         None,
			video:         None,
			speech:        None,
			transcription: None,
			realtime:      None,
			search:        None,
			tokenization:  None,
		}
	}
}

impl Decoder for CodexModelsDecoder {
	fn push(&mut self, frame: Frame, emit: &mut dyn FnMut(RawEvent)) -> Result<(), Error> {
		use crate::catalog::{DiscoveredModel, ModelAvailability, ModelLimits, WireModelId};
		if self.done {
			return Ok(());
		}
		let Frame::Raw(payload) = frame else {
			return Err(self.protocol_error("codex_discovery_wrong_framing"));
		};
		let payload: CodexModelsPayload = serde_json::from_slice(&payload)
			.map_err(|_| self.protocol_error("codex_discovery_invalid_json"))?;
		let raw_rows = payload
			.into_rows()
			.ok_or_else(|| self.protocol_error("codex_discovery_missing_models"))?;
		let mut rows = Vec::new();
		for raw in raw_rows {
			if raw
				.visibility
				.as_deref()
				.is_some_and(|visibility| matches!(visibility, "hide" | "hidden"))
			{
				continue;
			}
			let Some(wire_model) = raw
				.slug
				.clone()
				.or_else(|| raw.id.clone())
				.filter(|id| !id.is_empty())
			else {
				continue;
			};
			let context_window = raw.context_window.unwrap_or(272_000);
			let declared_operations = OperationBits::for_kind(OperationKind::Chat)
				| omp_catalog::model_operation_overrides("openai-codex", wire_model.as_str());
			rows.push(DiscoveredModel {
				provider: self.provider.clone(),
				route: self.route.clone(),
				wire_model: WireModelId::from(wire_model.clone()),
				aliases: Box::new([]),
				display_name: raw
					.display_name
					.clone()
					.filter(|name| !name.is_empty())
					.or(Some(wire_model)),
				declared_class: None,
				declared_operations,
				declared_capabilities: Some(Self::capabilities(&raw)),
				declared_limits: Some(ModelLimits {
					context_window:        Some(context_window),
					maximum_input_tokens:  None,
					maximum_output_tokens: Some(context_window.min(128_000)),
					maximum_batch:         None,
				}),
				declared_pricing: Box::new([]),
				extended_context_mode: None,
				availability: Some(ModelAvailability::Available),
				source: Str::new(CODEX_DISCOVERY_SOURCE),
				observed_at_ms: None,
				updated_at_ms: None,
				deprecated: None,
			});
		}
		rows.sort_by(|left, right| left.wire_model.cmp(&right.wire_model));
		emit(RawEvent::DiscoveredModels { rows, next_cursor: None });
		self.done = true;
		Ok(())
	}

	fn finish(&mut self, _emit: &mut dyn FnMut(RawEvent)) -> Result<(), Error> {
		if self.done {
			Ok(())
		} else {
			Err(self.protocol_error("codex_discovery_response_missing"))
		}
	}
}

impl Codec for OpenAiCodexCodec {
	fn encode(
		&self,
		context: &EncodeContext<'_>,
		operation: &OperationCall,
	) -> Result<EncodedRequest, Error> {
		use bytes::Bytes;

		use crate::{
			body::BodySource,
			error::{Error, ErrorKind, ErrorPhase, RetryAction},
			receipt::ExecutionReceipt,
			transport::FramingProtocol,
		};
		let fail = |code: &'static str| {
			Error::new(
				ErrorKind::InvalidRequest,
				ErrorPhase::Encoding,
				RetryAction::Never,
				ExecutionReceipt::default(),
			)
			.code(Str::new(code))
		};
		if let OperationCall::DiscoverModels(request) = operation {
			if request.cursor.is_some() {
				return Err(fail("codex_discovery_cursor_unsupported"));
			}
			let base = context
				.route
				.endpoint
				.base_url
				.as_str()
				.trim_end_matches('/');
			let uri = sf!("{base}/codex/models?client_version={CODEX_CLIENT_VERSION}");
			let mut headers = vec![
				super::RequestHeader { name: sf!("accept"), value: sf!("application/json") },
				super::RequestHeader {
					name:  sf!("openai-beta"),
					value: sf!("responses=experimental"),
				},
				super::RequestHeader { name: sf!("originator"), value: Str::new(CODEX_ORIGINATOR) },
				super::RequestHeader { name: sf!("version"), value: Str::new(CODEX_CLIENT_VERSION) },
			];
			let account_id = context
				.account
				.and_then(|account| account.account.as_ref())
				.map(|account| Str::new(account.as_str()))
				.or_else(|| {
					self
						.options
						.identity
						.as_ref()
						.and_then(|identity| identity.account_id.clone())
				});
			if let Some(account_id) = account_id {
				headers.push(RequestHeader { name: sf!("chatgpt-account-id"), value: account_id });
			}
			apply_codex_residency_header(&mut headers, context.account);
			return Ok(EncodedRequest {
				operation: OperationKind::DiscoverModels,
				method: RequestMethod::Get,
				uri,
				headers: headers.into_boxed_slice(),
				body: BodySource::Bytes(Bytes::new()),
				framing: FramingProtocol::Raw,
				bounds: SizeBounds {
					request_body: 0,
					frame:        16 * 1024 * 1024,
					response:     256 * 1024 * 1024,
				},
				sealed_body: None,
				adjustments: Vec::new(),
				prompt_cache: None,
			});
		}
		if let OperationCall::GenerateImage(request) = operation {
			let target = context
				.target
				.ok_or_else(|| fail("missing_codex_image_wire_target"))?;
			let endpoint = resolve_codex_responses_url(target.endpoint.base_url.as_str());
			let mut headers = vec![
				super::RequestHeader { name: sf!("content-type"), value: sf!("application/json") },
				super::RequestHeader { name: sf!("accept"), value: sf!("text/event-stream") },
			];
			let account_id = context
				.account
				.and_then(|account| account.account.as_ref())
				.map(|account| Str::new(account.as_str()))
				.or_else(|| {
					self
						.options
						.identity
						.as_ref()
						.and_then(|identity| identity.account_id.clone())
				});
			if let Some(account_id) = account_id {
				headers.push(RequestHeader { name: sf!("chatgpt-account-id"), value: account_id });
			}
			apply_codex_residency_header(&mut headers, context.account);
			return Ok(EncodedRequest {
				operation:    OperationKind::GenerateImage,
				method:       RequestMethod::Post,
				uri:          endpoint,
				headers:      headers.into_boxed_slice(),
				body:         BodySource::Bytes(hosted_image_body(context, request)?),
				framing:      FramingProtocol::Sse,
				bounds:       SizeBounds {
					request_body: 64 * 1024 * 1024,
					frame:        16 * 1024 * 1024,
					response:     256 * 1024 * 1024,
				},
				sealed_body:  None,
				adjustments:  Vec::new(),
				prompt_cache: None,
			});
		}
		let OperationCall::Chat(chat) = operation else {
			return Err(fail("codex_chat_only"));
		};
		let target = context
			.target
			.ok_or_else(|| fail("missing_codex_wire_target"))?;
		// ADR 0084 R2, R5: the shared limit rejects a required retention the
		// limit forbids and lowers preferred long retention under a short
		// ceiling.
		let limited = super::limit_prompt_cache(chat, context.route)?;
		let encoded = self
			.responses
			.encode_chat(context, &limited)
			.map_err(|_| fail("codex_responses_encoding"))?;
		if !encoded.adjustments.is_empty() {
			return Err(fail("codex_adjustment_requires_planning"));
		}
		let mut request = encoded.request;
		// ADR 0084 R5: the ceiling's record is made here, not by the Responses
		// lowering, so the guard above never refuses a request the ceiling
		// lowered. A long adapter retention is taken out of the request and the
		// provider default `in_memory` applies.
		let ceiling = if self.options.responses.prompt_cache_retention.is_none() {
			super::retention_ceiling_substitution(chat, &limited, "24h", "in_memory")
		} else {
			let blocked = request
				.prompt_cache_retention
				.as_deref()
				.and_then(|retention| {
					super::adapter_retention_ceiling_substitution(&limited, retention, "in_memory")
				});
			if blocked.is_some() {
				request.prompt_cache_retention = None;
			}
			blocked
		};
		let responses_lite = context
			.route
			.use_responses_lite
			.unwrap_or(self.options.responses_lite);
		transform_codex_request(&mut request, responses_lite, self.options.concurrent_summaries)
			.map_err(|_| fail("invalid_codex_responses_lite_request"))?;
		if !responses_lite {
			apply_all_turns_context_policy(
				&mut request,
				context.policy.reasoning.supports_all_turns_context == Some(true),
			);
		}
		let transport = self
			.options
			.transport
			.unwrap_or(match context.route.codex_transport {
				CodexTransportPreference::WebsocketPreferred => CodexWireTransport::WebSocket,
				CodexTransportPreference::HttpOnly => CodexWireTransport::Http,
			});
		// Codec options pin an identity for hosts that own the session; a bare
		// call still names its session through the call affinity, with the
		// request id as the retry-stable turn.
		let affinity_identity =
			context
				.affinity
				.provider_session
				.clone()
				.map(|session_id| CodexRequestIdentity {
					session_id,
					turn_id: Str::new(context.request_id.as_str()),
					account_id: None,
					originator: Some(Str::new(CODEX_ORIGINATOR)),
				});
		if let Some(identity) = self
			.options
			.identity
			.as_ref()
			.or(affinity_identity.as_ref())
		{
			apply_codex_client_metadata(
				&mut request,
				identity,
				transport,
				responses_lite,
				None,
				&self.options.turn_metadata,
			);
		}
		// ADR 0084 R7: read from the request as it is sent, after the Codex
		// transforms. Codex sends no prompt-cache session header.
		let prompt_cache = super::openai_responses::cache_report(&request, false);
		let endpoint = resolve_codex_responses_url(target.endpoint.base_url.as_str());
		let (uri, body, framing, accept, method) = match transport {
			CodexWireTransport::Http => (
				endpoint,
				serde_json::to_vec(&request).map(Bytes::from),
				FramingProtocol::Sse,
				"text/event-stream",
				RequestMethod::Post,
			),
			CodexWireTransport::WebSocket => (
				codex_websocket_url(&endpoint).map_err(|_| fail("invalid_codex_websocket_endpoint"))?,
				serde_json::to_vec(&CodexResponseCreate {
					kind: CodexResponseCreateKind::ResponseCreate,
					request,
				})
				.map(Bytes::from),
				FramingProtocol::WebSocket,
				"application/json",
				RequestMethod::Get,
			),
		};
		let body = body.map_err(|_| fail("codex_request_serialization"))?;
		let mut headers = vec![
			super::RequestHeader { name: sf!("content-type"), value: sf!("application/json") },
			super::RequestHeader { name: sf!("accept"), value: Str::new(accept) },
		];
		apply_codex_residency_header(&mut headers, context.account);
		Ok(EncodedRequest {
			operation: OperationKind::Chat,
			method,
			uri,
			headers: headers.into_boxed_slice(),
			body: BodySource::Bytes(body),
			framing,
			bounds: SizeBounds {
				request_body: 64 * 1024 * 1024,
				frame:        16 * 1024 * 1024,
				response:     256 * 1024 * 1024,
			},
			sealed_body: None,
			adjustments: {
				let mut adjustments: Vec<crate::receipt::Adjustment> = ceiling.into_iter().collect();
				if limited.cache_limit == crate::call::CacheLimit::Off {
					adjustments.extend(std::iter::repeat_n(
						super::cache_omission(super::CACHE_POLICY_DISABLED),
						super::explicit_cache_points(&limited),
					));
				}
				adjustments
			},
			prompt_cache: Some(prompt_cache),
		})
	}

	fn decoder(&self, context: &DecodeContext<'_>) -> Result<DecoderState, Error> {
		context.debug_assert_valid();
		if context.operation == OperationKind::DiscoverModels {
			if !matches!(context.operation_call, crate::call::OperationCall::DiscoverModels(_)) {
				return Err(
					CodexModelsDecoder {
						provider: context.provider.clone(),
						route:    context.route.clone(),
						done:     false,
					}
					.protocol_error("codex_discovery_operation_mismatch"),
				);
			}
			return Ok(Box::new(CodexModelsDecoder {
				provider: context.provider.clone(),
				route:    context.route.clone(),
				done:     false,
			}));
		}
		<OpenAiResponsesCodec as Codec>::decoder(&self.responses, context)
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use omp_core::Str;
	use serde::Deserialize;

	use super::{
		CodexContinuationState, CodexFallbackEvidence, CodexFrameDisposition, CodexFrameRouter,
		CodexModelsDecoder, CodexReplaySafety, CodexResponseCreate, CodexWebSocketFailure,
		CodexWebSocketProtocolError, CodexWireTransport, OpenAiCodexCodec, OpenAiCodexOptions,
		apply_all_turns_context_policy,
		apply_codex_residency_header as super_apply_codex_residency_header, classify_codex_fallback,
		transform_codex_request,
	};
	use crate::{
		body::BodySource,
		call::{
			AccountRoutingContext, CacheLimit, CacheRetention, ChatRequest, OperationCall, Setting,
		},
		codec::{
			Codec as _, EncodeContext, EncodedRequest, RequestHeader,
			openai_responses::{
				OpenAiResponsesOptions, ResponsesOutputItem, ResponsesRequest, ResponsesStreamEvent,
			},
		},
		error::{Error, ErrorDetail, ErrorKind},
		id::{RegionId, RequestId},
		receipt::{Adjustment, FeatureId},
	};

	#[test]
	fn discovered_codex_hosted_image_models_retain_image_generation() {
		for model in ["gpt-5.5", "o3", "o3-pro"] {
			assert!(
				omp_catalog::model_operation_overrides("openai-codex", model)
					.contains_kind(omp_catalog::OperationKind::GenerateImage)
			);
		}
		assert!(
			!omp_catalog::model_operation_overrides("openai-codex", "codex-mini-latest")
				.contains_kind(omp_catalog::OperationKind::GenerateImage)
		);
	}

	#[test]
	fn responses_lite_fixture_is_an_exact_typed_rewrite() {
		let mut request: ResponsesRequest = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/request.responses_lite.json"
		))
		.expect("typed request fixture");
		let expected: ResponsesRequest = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/expect.responses_lite.json"
		))
		.expect("typed expected fixture");
		transform_codex_request(&mut request, true, false).expect("Responses Lite rewrite");
		assert_eq!(request, expected);
	}
	#[test]
	fn supports_all_turns_reasoning_context_matches_pi_request_shape() {
		let mut request: ResponsesRequest = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/request.responses_lite.json"
		))
		.expect("typed request fixture");
		transform_codex_request(&mut request, true, false).expect("Responses Lite rewrite");
		let reasoning = request.reasoning.as_mut().expect("reasoning fixture");
		reasoning.context = Some(Str::new_static("all_turns"));
		apply_all_turns_context_policy(&mut request, false);
		assert_eq!(
			request
				.reasoning
				.as_ref()
				.and_then(|value| value.context.as_deref()),
			None
		);
		request
			.reasoning
			.as_mut()
			.expect("reasoning fixture")
			.context = Some(Str::new_static("all_turns"));
		apply_all_turns_context_policy(&mut request, true);
		assert_eq!(
			request
				.reasoning
				.as_ref()
				.and_then(|value| value.context.as_deref()),
			Some("all_turns")
		);
	}

	/// A chat request with no messages and every control unset but the
	/// prompt-cache retention and limit.
	fn cache_chat_request(retention: Setting<CacheRetention>, limit: CacheLimit) -> ChatRequest {
		ChatRequest {
			messages:          Arc::from([]),
			tools:             Arc::from([]),
			hosted_tools:      Arc::from([]),
			tool_choice:       Setting::Unset,
			output:            Setting::Unset,
			reasoning:         Setting::Unset,
			verbosity:         Setting::Unset,
			cache_retention:   retention,
			cache_limit:       limit,
			cache_scope:       Default::default(),
			service_tier:      Setting::Unset,
			sampling:          Default::default(),
			max_output_tokens: None,
			top_logprobs:      None,
			safety:            Arc::from([]),
			negotiation:       Default::default(),
			forced_call:       None,
		}
	}

	/// Encodes `request` through [`OpenAiCodexCodec`] over HTTP on a route whose
	/// model supports long retention. `adapter` is the adapter retention option
	/// and `responses_lite` the route's Responses Lite mode.
	fn encode_codex_chat(
		request: ChatRequest,
		adapter: Option<&'static str>,
		responses_lite: bool,
	) -> Result<EncodedRequest, Error> {
		let mut route = EncodeContext::default().route.clone();
		route.endpoint.base_url = Str::new_static("https://chatgpt.com/backend-api");
		route.use_responses_lite = Some(responses_lite);
		let target = omp_catalog::WireTarget {
			route:      omp_catalog::RouteId::from("openai-codex"),
			codec:      omp_catalog::CodecId::from("openai-codex"),
			endpoint:   route.endpoint.clone(),
			wire_model: omp_catalog::WireModelId::new("model"),
		};
		let mut policy = omp_catalog::WirePolicy::baseline();
		policy.cache.supports_long_retention = Some(true);
		let request_id = RequestId::new("codex-cache-limit");
		let context = EncodeContext {
			request_id: &request_id,
			route: &route,
			target: Some(&target),
			policy: &policy,
			..EncodeContext::default()
		};
		OpenAiCodexCodec::new(OpenAiCodexOptions {
			transport: Some(CodexWireTransport::Http),
			responses: OpenAiResponsesOptions {
				prompt_cache_retention: adapter.map(Str::new_static),
				..OpenAiResponsesOptions::default()
			},
			..OpenAiCodexOptions::default()
		})
		.encode(&context, &OperationCall::Chat(Arc::new(request)))
	}

	/// The JSON body of an encoded Codex chat request.
	fn codex_body(encoded: &EncodedRequest) -> &[u8] {
		let BodySource::Bytes(body) = &encoded.body else {
			panic!("inline Codex request")
		};
		body
	}

	/// The `prompt_cache_retention` an encoded Codex chat request sends.
	fn sent_retention(encoded: &EncodedRequest) -> Option<String> {
		let body: serde_json::Value =
			serde_json::from_slice(codex_body(encoded)).expect("Codex body is JSON");
		body
			.get("prompt_cache_retention")
			.map(|value| value.as_str().expect("retention is a string").to_owned())
	}

	/// The record of `24h` retention the short ceiling replaced with the
	/// provider default.
	fn ceiling_record() -> Adjustment {
		Adjustment::Substituted {
			feature: FeatureId::new_static("chat.prompt_cache"),
			from:    Str::new_static("24h"),
			to:      Str::new_static("in_memory"),
		}
	}

	/// ADR 0084 M3: Codex strips explicit markers under Off, including the
	/// route flag, and records one `prompt_cache.policy_disabled` per marker.
	#[test]
	fn codex_off_strips_explicit_markers_and_records() {
		use crate::{
			call::{CacheRetention, ContentPart, Message},
			receipt::FeatureId,
		};

		let encode = |limit: CacheLimit, disable_prompt_caching: bool| {
			let mut request = cache_chat_request(Setting::Unset, limit);
			request.messages = Arc::from([
				Message {
					role:    crate::call::Role::User,
					content: Arc::from([
						ContentPart::Text { text: Str::new_static("one"), proof: None },
						ContentPart::CachePoint(CacheRetention::Short),
					]),
					name:    None,
				},
				Message {
					role:    crate::call::Role::User,
					content: Arc::from([
						ContentPart::Text { text: Str::new_static("two"), proof: None },
						ContentPart::CachePoint(CacheRetention::Short),
					]),
					name:    None,
				},
			]);
			let mut route = EncodeContext::default().route.clone();
			route.endpoint.base_url = Str::new_static("https://chatgpt.com/backend-api");
			route.capability_limits.disable_prompt_caching = disable_prompt_caching;
			let target = omp_catalog::WireTarget {
				route:      omp_catalog::RouteId::from("openai-codex"),
				codec:      omp_catalog::CodecId::from("openai-codex"),
				endpoint:   route.endpoint.clone(),
				wire_model: omp_catalog::WireModelId::new("model"),
			};
			let policy = omp_catalog::WirePolicy::baseline();
			let request_id = RequestId::new("codex-explicit-off");
			let context = EncodeContext {
				request_id: &request_id,
				route: &route,
				target: Some(&target),
				policy: &policy,
				..EncodeContext::default()
			};
			OpenAiCodexCodec::new(OpenAiCodexOptions {
				transport: Some(CodexWireTransport::Http),
				..OpenAiCodexOptions::default()
			})
			.encode(&context, &OperationCall::Chat(Arc::new(request)))
			.expect("Codex encodes")
		};
		let policy_disabled = Adjustment::Dropped {
			feature: FeatureId::new_static("chat.prompt_cache"),
			reason:  crate::receipt::ReasonId::new_static("prompt_cache.policy_disabled"),
		};
		let off = encode(CacheLimit::Off, false);
		let off_body = String::from_utf8(codex_body(&off).to_vec()).expect("utf-8");
		assert!(!off_body.contains("cache_control"), "{off_body}");
		assert_eq!(off.adjustments, vec![policy_disabled.clone(); 2]);
		let flagged = encode(CacheLimit::Unlimited, true);
		assert!(
			!String::from_utf8(codex_body(&flagged).to_vec())
				.expect("utf-8")
				.contains("cache_control")
		);
		assert_eq!(flagged.adjustments, vec![policy_disabled; 2]);
		let short = encode(CacheLimit::Short, false);
		assert!(
			String::from_utf8(codex_body(&short).to_vec())
				.expect("utf-8")
				.contains("cache_control")
		);
	}

	/// ADR 0084 R2, R5: Codex rejects, before sending, a required retention the
	/// limit forbids: long under a short ceiling and any retention under Off,
	/// with the typed reason. Responses Lite makes no difference.
	#[test]
	fn codex_required_retention_the_limit_forbids_is_rejected() {
		let rejection = |retention: CacheRetention, limit: CacheLimit, responses_lite: bool| {
			let request = cache_chat_request(Setting::Require(retention), limit);
			let Err(error) = encode_codex_chat(request, None, responses_lite) else {
				panic!("{retention:?} is rejected under {limit:?}");
			};
			assert_eq!(error.kind, ErrorKind::CapabilityMismatch, "{retention:?} under {limit:?}");
			let Some(ErrorDetail::Capability { feature, reason }) = error.detail_ref() else {
				panic!("the rejection carries a capability detail");
			};
			assert_eq!(feature.as_str(), "chat.prompt_cache");
			reason.0.as_str().to_owned()
		};
		for responses_lite in [false, true] {
			assert_eq!(
				rejection(CacheRetention::Long, CacheLimit::Short, responses_lite),
				"prompt_cache.retention_ceiling"
			);
			for retention in [CacheRetention::Session, CacheRetention::Short, CacheRetention::Long] {
				assert_eq!(rejection(retention, CacheLimit::Off, responses_lite), "prompt_cache.off");
			}
		}

		// Without a limit, and within the ceiling, the requirement is sent.
		let open = encode_codex_chat(
			cache_chat_request(Setting::Require(CacheRetention::Long), CacheLimit::Unlimited),
			None,
			false,
		)
		.expect("sent without a ceiling");
		assert_eq!(sent_retention(&open).as_deref(), Some("24h"));
		encode_codex_chat(
			cache_chat_request(Setting::Require(CacheRetention::Short), CacheLimit::Short),
			None,
			false,
		)
		.expect("short retention is within the ceiling");
	}

	/// ADR 0084 R5: under a short ceiling preferred long retention is not sent,
	/// so the provider default `in_memory` applies, and the ceiling's
	/// substitution is recorded. Without the ceiling `24h` is sent.
	#[test]
	fn codex_short_ceiling_lowers_preferred_long_retention() {
		let prefer_long =
			|limit: CacheLimit| cache_chat_request(Setting::Prefer(CacheRetention::Long), limit);
		let open = encode_codex_chat(prefer_long(CacheLimit::Unlimited), None, false)
			.expect("sent without a ceiling");
		assert_eq!(sent_retention(&open).as_deref(), Some("24h"));
		assert!(open.adjustments.is_empty(), "no ceiling, nothing lowered");

		let lowered = encode_codex_chat(prefer_long(CacheLimit::Short), None, false)
			.expect("a preference is lowered, not rejected");
		assert_eq!(sent_retention(&lowered), None);
		assert_eq!(lowered.adjustments, [ceiling_record()]);
	}

	/// ADR 0084 R5: the short ceiling blocks a long adapter retention too. `24h`
	/// is not sent and the substitution is recorded, with request retention
	/// unset or preferred long. A short adapter value, and any value without a
	/// ceiling, is sent unchanged.
	#[test]
	fn codex_short_ceiling_blocks_long_adapter_retention() {
		for prefer_long in [false, true] {
			let request = |limit: CacheLimit| {
				let retention = if prefer_long {
					Setting::Prefer(CacheRetention::Long)
				} else {
					Setting::Unset
				};
				cache_chat_request(retention, limit)
			};
			let blocked = encode_codex_chat(request(CacheLimit::Short), Some("24h"), false)
				.expect("adapter retention is lowered, not rejected");
			assert_eq!(sent_retention(&blocked), None, "long retention: {prefer_long}");
			assert_eq!(blocked.adjustments, [ceiling_record()], "long retention: {prefer_long}");

			let open = encode_codex_chat(request(CacheLimit::Unlimited), Some("24h"), false)
				.expect("sent without a ceiling");
			assert_eq!(sent_retention(&open).as_deref(), Some("24h"), "long retention: {prefer_long}");
			assert!(open.adjustments.is_empty(), "no ceiling, nothing lowered");
		}

		let short = encode_codex_chat(
			cache_chat_request(Setting::Unset, CacheLimit::Short),
			Some("in_memory"),
			false,
		)
		.expect("a short adapter value is within the ceiling");
		assert_eq!(sent_retention(&short).as_deref(), Some("in_memory"));
		assert!(short.adjustments.is_empty());
	}

	/// Codex makes the ceiling's record itself. Whatever the Responses lowering
	/// adjusts is still refused, with or without a ceiling.
	#[test]
	fn codex_still_refuses_responses_adjustments() {
		for limit in [CacheLimit::Unlimited, CacheLimit::Short] {
			let mut request = cache_chat_request(Setting::Prefer(CacheRetention::Long), limit);
			request.sampling.top_k = Some(40);
			let Err(error) = encode_codex_chat(request, None, false) else {
				panic!("a dropped field is refused under {limit:?}");
			};
			assert_eq!(error.code.as_deref(), Some("codex_adjustment_requires_planning"), "{limit:?}");
		}
	}

	/// Responses Lite never sends retention, so the ceiling changes nothing on
	/// the wire there: the body is the same with and without it. What the
	/// ceiling overrode is still recorded.
	#[test]
	fn codex_responses_lite_body_is_the_same_under_a_ceiling() {
		for (prefer_long, adapter) in [(true, None), (false, Some("24h")), (true, Some("24h"))] {
			let request = |limit: CacheLimit| {
				let retention = if prefer_long {
					Setting::Prefer(CacheRetention::Long)
				} else {
					Setting::Unset
				};
				cache_chat_request(retention, limit)
			};
			let open = encode_codex_chat(request(CacheLimit::Unlimited), adapter, true)
				.expect("sent without a ceiling");
			let ceiling = encode_codex_chat(request(CacheLimit::Short), adapter, true)
				.expect("sent under a ceiling");
			assert_eq!(sent_retention(&open), None, "{prefer_long} {adapter:?}");
			assert_eq!(codex_body(&ceiling), codex_body(&open), "{prefer_long} {adapter:?}");
			assert!(open.adjustments.is_empty(), "{prefer_long} {adapter:?}");
			assert_eq!(ceiling.adjustments, [ceiling_record()], "{prefer_long} {adapter:?}");
		}
	}

	/// With no cache limit or retention configured the Codex body is, byte for
	/// byte, what the codec sent before it applied the limit, in both modes.
	#[test]
	fn codex_body_without_a_cache_limit_is_unchanged() {
		const FULL: &str = r#"{"model":"model","input":[],"stream":true,"store":false,"include":["reasoning.encrypted_content"]}"#;
		const LITE: &str = r#"{"model":"model","input":[],"stream":true,"store":false,"include":["reasoning.encrypted_content"],"tool_choice":"auto","parallel_tool_calls":false,"reasoning":{"context":"all_turns"}}"#;
		for (responses_lite, expected) in [(false, FULL), (true, LITE)] {
			let encoded = encode_codex_chat(
				cache_chat_request(Setting::Unset, CacheLimit::default()),
				None,
				responses_lite,
			)
			.expect("a request with no cache control encodes");
			let body = str::from_utf8(codex_body(&encoded)).expect("Codex body is UTF-8");
			assert_eq!(body, expected, "Responses Lite: {responses_lite}");
			assert!(encoded.adjustments.is_empty(), "Responses Lite: {responses_lite}");
		}
	}

	#[test]
	fn residency_header_is_applied_only_for_claimed_regions() {
		let account = AccountRoutingContext {
			region: Some(RegionId::new("us")),
			..AccountRoutingContext::default()
		};
		let mut headers = Vec::new();
		super_apply_codex_residency_header(&mut headers, Some(&account));
		assert_eq!(headers, vec![RequestHeader {
			name:  Str::new_static("x-openai-internal-codex-residency"),
			value: Str::new_static("us"),
		}],);

		let mut configured = vec![RequestHeader {
			name:  Str::new_static("X-OpenAI-Internal-Codex-Residency"),
			value: Str::new_static("eu"),
		}];
		super_apply_codex_residency_header(&mut configured, Some(&account));
		assert_eq!(configured[0].value.as_str(), "eu");

		let mut absent = Vec::new();
		super_apply_codex_residency_header(&mut absent, Some(&AccountRoutingContext::default()));
		assert!(absent.is_empty());
	}

	#[test]
	fn websocket_continuation_fixture_sends_only_strict_delta() {
		#[derive(Deserialize)]
		struct Fixture {
			previous_request:        ResponsesRequest,
			previous_response_id:    Str,
			previous_response_items: Vec<ResponsesOutputItem>,
			current_request:         ResponsesRequest,
			expected_frame:          CodexResponseCreate,
		}
		let fixture: Fixture = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/websocket.continuation.json"
		))
		.expect("continuation fixture");
		let state = CodexContinuationState::new(
			fixture.previous_request,
			fixture.previous_response_id,
			fixture.previous_response_items,
		);
		assert_eq!(
			state
				.continuation_frame(&fixture.current_request)
				.expect("strict delta"),
			fixture.expected_frame
		);
	}

	#[test]
	fn websocket_continuation_survives_service_tier_changes() {
		#[derive(Deserialize)]
		struct Fixture {
			previous_request:        ResponsesRequest,
			previous_response_id:    Str,
			previous_response_items: Vec<ResponsesOutputItem>,
			current_request:         ResponsesRequest,
		}
		let mut fixture: Fixture = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/websocket.continuation.json"
		))
		.expect("continuation fixture");
		fixture.previous_request.service_tier = Some(Str::new("default"));
		fixture.current_request.service_tier = Some(Str::new("priority"));
		let state = CodexContinuationState::new(
			fixture.previous_request,
			fixture.previous_response_id.clone(),
			fixture.previous_response_items,
		);
		let frame = state
			.continuation_frame(&fixture.current_request)
			.expect("service tier is a per-turn nonsemantic option");
		assert_eq!(frame.request.previous_response_id, Some(fixture.previous_response_id));
		assert_eq!(frame.request.service_tier.as_deref(), Some("priority"));
		assert!(frame.request.input.len() < fixture.current_request.input.len());
	}

	#[test]
	fn websocket_router_replays_interleaved_fixture_once() {
		let frames: Vec<ResponsesStreamEvent> = serde_json::from_str(include_str!(
			"../../../../fixtures/llm-oracle/openai/codex/websocket.interleaved.json"
		))
		.expect("interleaved fixture");
		let expected = [
			CodexFrameDisposition::Drop,
			CodexFrameDisposition::Accept,
			CodexFrameDisposition::Accept,
			CodexFrameDisposition::Accept,
			CodexFrameDisposition::Accept,
			CodexFrameDisposition::Accept,
			CodexFrameDisposition::Terminal,
			CodexFrameDisposition::Drop,
		];
		let mut router = CodexFrameRouter::default();
		let actual = frames
			.iter()
			.map(|frame| router.route(frame).expect("correlated frame"))
			.collect::<Vec<_>>();
		assert_eq!(actual, expected);
		assert_eq!(router.active_response_id(), Some("resp_new"));
	}

	#[test]
	fn active_foreign_response_is_typed_interleaving_failure() {
		let frames: Vec<ResponsesStreamEvent> = serde_json::from_str(
			r#"[{"type":"response.created","response":{"id":"resp_a"}},{"type":"response.completed","response":{"id":"resp_b"}}]"#,
		).expect("typed frames");
		let mut router = CodexFrameRouter::default();
		assert_eq!(router.route(&frames[0]), Ok(CodexFrameDisposition::Accept));
		assert_eq!(router.route(&frames[1]), Err(CodexWebSocketProtocolError::InterleavedResponse));
	}

	#[test]
	fn fallback_classification_never_performs_post_commit_replay() {
		let safe = CodexReplaySafety { replayable_body: true, ..CodexReplaySafety::default() };
		assert_eq!(
			classify_codex_fallback(CodexWebSocketFailure::RetryableTransport, safe, 0, 5),
			CodexFallbackEvidence::ReconnectWebSocket,
		);
		assert_eq!(
			classify_codex_fallback(CodexWebSocketFailure::RetryableTransport, safe, 5, 5),
			CodexFallbackEvidence::ReplayOverHttp,
		);
		let committed = CodexReplaySafety {
			committed: true,
			replayable_body: true,
			..CodexReplaySafety::default()
		};
		assert_eq!(
			classify_codex_fallback(CodexWebSocketFailure::ConnectionFatal, committed, 0, 5),
			CodexFallbackEvidence::Surface,
		);
	}

	#[test]
	fn codex_discovery_decodes_typed_recursive_envelope_without_name_inference() {
		use bytes::Bytes;

		use crate::{
			catalog::{OperationKind, ProviderId, RouteId},
			codec::{Decoder as _, RawEvent},
			transport::Frame,
		};
		let mut decoder = CodexModelsDecoder {
			provider: ProviderId::from("openai-codex"),
			route:    RouteId::from("openai-codex"),
			done:     false,
		};
		let mut output = None;
		decoder
			.push(
				Frame::Raw(Bytes::from_static(
					br#"{"data":{"models":[
				{"slug":"gpt-5.2-codex","display_name":"GPT-5.2 Codex","visibility":"visible",
				 "context_window":400000,"default_reasoning_level":"medium",
				 "input_modalities":["text","image"]},
				{"slug":"hidden-model","visibility":"hidden"},
				{"id":"opaque-model","supported_reasoning_levels":["low","high"]}
			]}}"#,
				)),
				&mut |event| output = Some(event),
			)
			.expect("typed Codex discovery response");
		let Some(RawEvent::DiscoveredModels { rows, next_cursor: None }) = output else {
			panic!("expected discovered rows");
		};
		assert_eq!(rows.len(), 2);
		assert_eq!(rows[0].wire_model.as_str(), "gpt-5.2-codex");
		assert_eq!(rows[0].display_name.as_deref(), Some("GPT-5.2 Codex"));
		assert_eq!(
			rows[0]
				.declared_limits
				.expect("native limits")
				.context_window,
			Some(400_000)
		);
		assert!(
			rows[0]
				.declared_operations
				.contains_kind(OperationKind::Chat)
		);
		assert_eq!(rows[1].wire_model.as_str(), "opaque-model");
		assert!(rows[1].declared_class.is_none());
	}
}
