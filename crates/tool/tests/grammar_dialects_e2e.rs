//! ADR 0021 end to end: every grammar dialect (Lark, Regex, Ebnf) from a
//! registered tool, through [`Registry::advertise`] route lowering, into the
//! real provider codecs' wire bytes. No network: every codec encodes offline.
//!
//! The unit tests in `contracts.rs` pin lowering and the codec tests pin
//! one codec each; this proves the two halves compose per dialect, and that a
//! dialect a transport only supports natively is refused or degraded as the
//! ADR documents instead of being skipped.
use std::sync::Arc;

use bytes::Bytes;
use futures::Stream;
use omp_ai::{
	Adjustment, ChatRequest, ContentPart, Message, OperationCall, RequestId, Role, ToolDefinition,
	ToolGrammarSyntax, ToolInputConstraint,
	body::BodySource,
	codec::{
		Codec, EncodeContext, EncodedRequest,
		anthropic::AnthropicCodec,
		gemini::GeminiCodec,
		ollama::OllamaCodec,
		openai_chat::{OpenAiChatAdapterOptions, OpenAiChatCodec, OpenAiChatProfile, OpenAiOptions},
		openai_responses::OpenAiResponsesCodec,
	},
	error::{Error, ErrorKind},
};
use omp_catalog::{
	Catalog, GrammarBits, PolicyModel, RouteDef, WireModelId, WireTarget,
	capability::ToolFeatureBits, policy::WirePolicy,
};
use omp_core::{Str, sf};
use omp_tool::{
	Claims, Confinement, Constraint, Effects, Ev, Fallback, GrammarSyntax, IncomingParams,
	LoweringCaps, Part, Precedence, Presentation, PromptCaps, Registry, RegistryError, Rev, Tool,
	ToolSpec,
};
use serde_json::{Value, json};

const TOOL: &str = "match_input";
const FALLBACK_SCHEMA: &[u8] = br#"{"type":"object","properties":{"input":{"type":"string"}}}"#;

static BASELINE_POLICY: WirePolicy = WirePolicy::baseline();

/// One dialect of the ADR: its registry spelling, its provider-neutral
/// spelling, the catalog bit a route sets when it enforces it, and a valid
/// definition.
struct Dialect {
	name:       &'static str,
	registry:   GrammarSyntax,
	canonical:  ToolGrammarSyntax,
	bit:        GrammarBits,
	definition: &'static str,
}

const DIALECTS: [Dialect; 3] = [
	Dialect {
		name:       "lark",
		registry:   GrammarSyntax::Lark,
		canonical:  ToolGrammarSyntax::Lark,
		bit:        GrammarBits::LARK,
		definition: "start: WORD\n%import common.WORD",
	},
	Dialect {
		name:       "regex",
		registry:   GrammarSyntax::Regex,
		canonical:  ToolGrammarSyntax::Regex,
		bit:        GrammarBits::REGEX,
		definition: "^(yes|no)$",
	},
	Dialect {
		name:       "ebnf",
		registry:   GrammarSyntax::Ebnf,
		canonical:  ToolGrammarSyntax::Ebnf,
		bit:        GrammarBits::EBNF,
		definition: r#"root = "yes" | "no";"#,
	},
];

/// What a transport does with a grammar tool that reaches its codec as a
/// native declaration (ADR 0021 status row, codec emission).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
	/// The grammar rides the wire in the provider's own form.
	Native,
	/// The non-strict fallback schema ships; no grammar and no strict claim.
	Fallback,
	/// A typed capability error before the wire.
	Refused,
}

struct Transport {
	name:     &'static str,
	/// Catalog codec id whose embedded route anchors the encode context.
	codec_id: &'static str,
	/// Catalog provider the route must belong to, when the codec's policy
	/// depends on it.
	provider: Option<&'static str>,
	codec:    Box<dyn Codec>,
	outcome:  Outcome,
}

fn transports() -> Vec<Transport> {
	vec![
		Transport {
			name:     "openai-responses",
			codec_id: "openai-responses",
			provider: Some("openai"),
			codec:    Box::new(OpenAiResponsesCodec::default()),
			outcome:  Outcome::Native,
		},
		Transport {
			name:     "openai-chat",
			codec_id: "openai-chat",
			provider: None,
			codec:    Box::new(OpenAiChatCodec::new(
				OpenAiChatProfile::default(),
				Some(OpenAiChatAdapterOptions::OpenAi(OpenAiOptions::default())),
			)),
			outcome:  Outcome::Fallback,
		},
		Transport {
			name:     "anthropic",
			codec_id: "anthropic",
			provider: Some("anthropic"),
			codec:    Box::new(AnthropicCodec::direct()),
			outcome:  Outcome::Fallback,
		},
		Transport {
			name:     "ollama",
			codec_id: "ollama",
			provider: None,
			codec:    Box::new(OllamaCodec),
			outcome:  Outcome::Refused,
		},
		Transport {
			name:     "gemini",
			codec_id: "google-genai",
			provider: None,
			codec:    Box::new(GeminiCodec::generative_language(None)),
			outcome:  Outcome::Refused,
		},
	]
}

/// A tool whose whole input is one freeform string, constrained by a grammar.
struct GrammarTool {
	spec: ToolSpec,
}

impl GrammarTool {
	fn new(dialect: &Dialect, on_unsupported: Fallback) -> Self {
		Self {
			spec: ToolSpec {
				name:            sf!("{TOOL}"),
				rev:             Rev { family: sf!("fake"), n: 1 },
				description:     sf!("grammar constrained"),
				schema:          Bytes::from_static(FALLBACK_SCHEMA),
				constraint:      Constraint::Grammar {
					syntax: dialect.registry,
					definition: Str::new(dialect.definition),
					priority: 7,
					on_unsupported,
				},
				effects:         Effects::empty(),
				confinement:     Confinement::Host,
				projection_code: [0; 32],
			},
		}
	}
}

impl Tool for GrammarTool {
	type Fault = Value;
	type Params = Value;
	type Payload = Value;
	type Update = Value;

	fn spec(&self) -> &ToolSpec {
		&self.spec
	}

	fn call<'c>(
		&'c self,
		_params: IncomingParams<'c>,
	) -> impl Stream<Item = Ev<Self::Update, Self::Payload, Self::Fault>> + Send + 'c {
		futures::stream::empty()
	}

	fn prompt(&self, _view: Result<&Self::Payload, &Self::Fault>, _caps: &PromptCaps) -> Vec<Part> {
		Vec::new()
	}
}

fn registry(dialect: &Dialect, on_unsupported: Fallback) -> Registry {
	let mut registry = Registry::new();
	registry
		.register(GrammarTool::new(dialect, on_unsupported), Presentation::Slot, Claims {
			precedence: Precedence::CORE,
			claimant:   Str::new("omp/tests"),
			replaces:   None,
		})
		.expect("grammar tool registers");
	registry
}

/// The embedded-catalog route a transport runs on, with the lowering
/// capabilities derived from its model exactly as the headless kernel derives
/// route facts.
struct RouteFixture {
	route:        &'static RouteDef,
	target:       WireTarget,
	policy_model: Option<PolicyModel>,
	policy:       &'static WirePolicy,
	caps:         LoweringCaps,
}

fn route_fixture(transport: &Transport) -> RouteFixture {
	let catalog = Catalog::embedded();
	// The route is taken from a model that declares it, so the model facts
	// (policy, wire model, capabilities) belong to the same route.
	let (model, route) = catalog
		.models()
		.iter()
		.find_map(|model| {
			model
				.routes
				.iter()
				.filter_map(|id| catalog.route(id))
				.find(|route| {
					route.codec.as_str() == transport.codec_id
						&& transport
							.provider
							.is_none_or(|provider| route.provider.as_str() == provider)
				})
				.map(|route| (model, route))
		})
		.unwrap_or_else(|| panic!("embedded catalog has a {} route", transport.name));
	let chat = model.capabilities.chat.as_ref();
	let tools = chat.and_then(|chat| chat.tools.constraints());
	let wire_model = model
		.wire_ids
		.iter()
		.find(|(id, _)| id == &route.id)
		.map_or_else(|| WireModelId::new("fixture-model"), |(_, wire)| wire.clone());
	RouteFixture {
		route,
		policy_model: Some(PolicyModel::from(model)),
		target: WireTarget {
			route: route.id.clone(),
			codec: route.codec.clone(),
			endpoint: route.endpoint.clone(),
			wire_model,
		},
		policy: catalog
			.wire_policy(&model.wire_policy)
			.unwrap_or(&BASELINE_POLICY),
		caps: LoweringCaps {
			strict_schema:  tools
				.is_some_and(|tools| tools.features.contains(ToolFeatureBits::STRICT_SCHEMA)),
			grammar:        chat
				.and_then(|chat| chat.grammar.constraints())
				.copied()
				.unwrap_or_default(),
			maximum_tools:  tools.and_then(|tools| tools.maximum_tools),
			maximum_strict: None,
		},
	}
}

/// What the serve gateway's chat entry asks of the registry: every dialect
/// is offered natively and the provider codec decides (`chat_request`).
const GATEWAY_CAPS: LoweringCaps = LoweringCaps {
	strict_schema:  true,
	grammar:        GrammarBits::ALL,
	maximum_tools:  None,
	maximum_strict: None,
};

fn encode(
	transport: &Transport,
	fixture: &RouteFixture,
	tools: Vec<ToolDefinition>,
) -> Result<EncodedRequest, Error> {
	let request_id = RequestId::new("adr0021-grammar-e2e");
	let context = EncodeContext {
		request_id: &request_id,
		route: fixture.route,
		target: Some(&fixture.target),
		policy_model: fixture.policy_model.as_ref(),
		policy: fixture.policy,
		..EncodeContext::default()
	};
	let request = ChatRequest {
		messages:          Arc::from([Message {
			role:    Role::User,
			content: Arc::from([ContentPart::Text { text: Str::new("match"), proof: None }]),
			name:    None,
		}]),
		tools:             Arc::from(tools),
		hosted_tools:      Arc::from([]),
		tool_choice:       Default::default(),
		output:            Default::default(),
		reasoning:         Default::default(),
		verbosity:         Default::default(),
		cache_retention:   Default::default(),
		cache_limit:       Default::default(),
		cache_scope:       Default::default(),
		service_tier:      Default::default(),
		sampling:          Default::default(),
		max_output_tokens: None,
		top_logprobs:      None,
		safety:            Arc::from([]),
		negotiation:       Default::default(),
		forced_call:       None,
	};
	transport
		.codec
		.encode(&context, &OperationCall::Chat(Arc::new(request)))
}

fn wire(encoded: &EncodedRequest) -> Value {
	let BodySource::Bytes(body) = &encoded.body else {
		panic!("the chat body is buffered JSON");
	};
	serde_json::from_slice(body).expect("the wire body is JSON")
}

/// The definition exactly as it appears inside JSON text.
fn json_text(definition: &str) -> String {
	let quoted = serde_json::to_string(definition).expect("string serializes");
	quoted[1..quoted.len() - 1].to_owned()
}

fn lowered_tools(registry: &Registry, caps: LoweringCaps) -> Vec<omp_tool::LoweredTool> {
	registry
		.advertise(caps)
		.expect("the tool lowers for the route")
}

/// The serve gateway offers every dialect natively; each codec then does what
/// the ADR documents for it. This is the matrix the status row summarizes.
#[test]
fn every_dialect_reaches_each_codec_with_its_documented_outcome() {
	for dialect in &DIALECTS {
		let registry = registry(dialect, Fallback::Unspecified);
		let lowered = lowered_tools(&registry, GATEWAY_CAPS);
		assert_eq!(lowered.len(), 1, "{}", dialect.name);
		assert!(
			lowered[0].adjustments.is_empty(),
			"{}: nothing is dropped at the gateway",
			dialect.name
		);
		let ToolInputConstraint::Grammar { grammar, fallback } = &lowered[0].definition.input else {
			panic!("{}: the gateway keeps the grammar declaration native", dialect.name);
		};
		assert_eq!(grammar.syntax, dialect.canonical, "{}", dialect.name);
		assert_eq!(grammar.definition.as_str(), dialect.definition, "{}", dialect.name);
		let fallback = fallback.as_value().clone();
		for transport in transports() {
			let label = format!("{} on {}", dialect.name, transport.name);
			let fixture = route_fixture(&transport);
			let result = encode(&transport, &fixture, vec![lowered[0].definition.clone()]);
			match transport.outcome {
				Outcome::Refused => {
					let error = result
						.err()
						.unwrap_or_else(|| panic!("{label}: must be refused"));
					assert_eq!(error.kind, ErrorKind::CapabilityMismatch, "{label}");
				},
				Outcome::Native => {
					let body = wire(&result.unwrap_or_else(|error| panic!("{label}: {error:?}")));
					assert_eq!(body["tools"][0]["type"], json!("custom"), "{label}");
					assert_eq!(body["tools"][0]["name"], json!(TOOL), "{label}");
					assert_eq!(
						body["tools"][0]["format"],
						json!({"type": "grammar", "syntax": dialect.name, "definition": dialect.definition}),
						"{label}: the exact syntax and definition ride the wire"
					);
				},
				Outcome::Fallback => {
					let body = wire(&result.unwrap_or_else(|error| panic!("{label}: {error:?}")));
					let schema = match transport.name {
						"openai-chat" => &body["tools"][0]["function"]["parameters"],
						"anthropic" => &body["tools"][0]["input_schema"],
						other => panic!("no fallback pointer for {other}"),
					};
					assert_eq!(schema, &fallback, "{label}: the fallback schema ships verbatim");
					assert!(
						body["tools"][0].get("strict").is_none_or(Value::is_null)
							&& body["tools"][0]["function"]
								.get("strict")
								.is_none_or(Value::is_null),
						"{label}: a fallback never claims strict decoding"
					);
					assert!(
						!body.to_string().contains(&json_text(dialect.definition)),
						"{label}: the grammar text must not reach a transport with no grammar form"
					);
				},
			}
		}
	}
}

/// Routes resolved from the embedded catalog: whichever dialects a route
/// enforces stay native, every other dialect degrades to the plain schema with
/// a typed receipt, and the codec then encodes what lowering produced.
#[test]
fn catalog_routes_enforce_or_degrade_each_dialect_and_every_codec_agrees() {
	for dialect in &DIALECTS {
		let registry = registry(dialect, Fallback::Unspecified);
		for transport in transports() {
			let label = format!("{} on {}", dialect.name, transport.name);
			let fixture = route_fixture(&transport);
			let lowered = lowered_tools(&registry, fixture.caps);
			assert_eq!(lowered.len(), 1, "{label}");
			let native = lowered[0].definition.input.grammar().is_some();
			assert_eq!(
				native,
				fixture.caps.grammar.contains(dialect.bit),
				"{label}: a dialect stays native exactly when the route enforces it"
			);
			if !native {
				assert!(
					matches!(
						lowered[0].adjustments.as_slice(),
						[Adjustment::Dropped { reason, .. }] if reason.0 == "catalog.grammar-unsupported"
					),
					"{label}: the drop is receipted: {:?}",
					lowered[0].adjustments
				);
			}
			let result = encode(&transport, &fixture, vec![lowered[0].definition.clone()]);
			match (native, transport.outcome) {
				(true, Outcome::Refused) => {
					let error = result
						.err()
						.unwrap_or_else(|| panic!("{label}: must be refused"));
					assert_eq!(error.kind, ErrorKind::CapabilityMismatch, "{label}");
				},
				(true, Outcome::Native) => {
					let body = wire(&result.unwrap_or_else(|error| panic!("{label}: {error:?}")));
					assert_eq!(body["tools"][0]["format"]["syntax"], json!(dialect.name), "{label}");
				},
				(true, Outcome::Fallback) | (false, _) => {
					let body = wire(&result.unwrap_or_else(|error| panic!("{label}: {error:?}")));
					assert!(
						!body.to_string().contains(&json_text(dialect.definition)),
						"{label}: no grammar text reaches the wire here"
					);
				},
			}
		}
	}
}

/// `on_unsupported = Error` turns the silent drop into a refusal naming the
/// dialect, for every dialect, on a route that enforces only the other two.
#[test]
fn a_route_that_lacks_one_dialect_refuses_it_when_the_tool_cannot_degrade() {
	for dialect in &DIALECTS {
		let others = DIALECTS
			.iter()
			.filter(|other| other.name != dialect.name)
			.fold(GrammarBits::empty(), |all, other| all | other.bit);
		let caps = LoweringCaps { grammar: others, ..GATEWAY_CAPS };
		let degrading = registry(dialect, Fallback::Unspecified);
		assert!(degrading.advertise(caps).is_ok(), "{}: unspecified degrades", dialect.name);
		let refusing = registry(dialect, Fallback::Error);
		match refusing.advertise(caps).err() {
			Some(RegistryError::UnsupportedConstraint { feature, .. }) => {
				assert_eq!(feature, dialect.name, "{}: the refusal names the dialect", dialect.name);
			},
			other => {
				panic!("{}: expected an unsupported-constraint refusal, got {other:?}", dialect.name)
			},
		}
	}
}
