//! Native `models.toml` decoding for configured catalog overlays.

use std::{
	cmp::Reverse,
	collections::{BTreeMap, BTreeSet},
	env, io,
	iter::FusedIterator,
	path::{Path, PathBuf},
	sync::Arc,
	time::SystemTime,
};

use omp_ai::{
	auth::{
		CredentialNeed, CredentialSource, CredentialStore, HeaderPlacement, StoredCredentialSource,
	},
	discovery::DiscoveryProbe,
};
use omp_catalog::{
	AccountScope, AuthSpec, AuthSpecKind, Availability, CatalogOverlay, CatalogOverlayBuilder,
	ClassId, ContextStrategy, CredentialSourceSpec, EvidenceConfidence, ModalityBits,
	ModelAvailability, ModelKey, ModelLimits, ModelOverlay, ModelPatch, ModelProvenance, ModelSpec,
	OverlaySource, OverlayStack, OverlayStore, PremiumMultiplier, Pricing, ProvenanceKind,
	ProvenanceSource, ProviderDef, ProviderId, RouteDef, RouteId, RouteOverlay, RoutePatch,
	SourceWirePolicy, ThinkingPolicy, ThinkingRouting, UnsafeTrustScope, WireModelId, WirePolicy,
	WirePolicyId, compile_wire_policy,
};
use omp_core::{Str, process_files, string_id};
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};
use toml::de;

/// Native model configuration. TOML is OMP's native serialization.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ModelsConfig {
	/// Provider definitions keyed by stable provider id.
	#[serde(default)]
	pub providers: BTreeMap<Str, ProviderConfig>,
}

/// Closed local/configured provider discovery protocols.
#[derive(
	Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq, Deserialize, Serialize,
)]
pub enum ProviderDiscoveryKind {
	/// Ollama `/api/tags` plus per-model `/api/show`.
	#[serde(rename = "ollama")]
	#[strum(serialize = "ollama")]
	Ollama,
	/// llama.cpp native `/models` and `/props`.
	#[serde(rename = "llama.cpp")]
	#[strum(serialize = "llama.cpp")]
	LlamaCpp,
	/// LM Studio native v0 metadata.
	#[serde(rename = "lm-studio")]
	#[strum(serialize = "lm-studio")]
	LmStudio,
	/// LiteLLM rich model metadata with `/v1/models` fallback.
	#[serde(rename = "litellm")]
	#[strum(serialize = "litellm")]
	LiteLlm,
	/// Generic OpenAI-compatible model list.
	#[serde(rename = "openai-models-list")]
	#[strum(serialize = "openai-models-list")]
	OpenAiModelsList,
	/// Dual Anthropic/OpenAI compatible proxy.
	#[serde(rename = "proxy")]
	#[strum(serialize = "proxy")]
	Proxy,
}

/// Typed provider discovery policy.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiscovery {
	/// Discovery wire protocol.
	#[serde(rename = "type")]
	pub kind:       ProviderDiscoveryKind,
	/// Optional complete-probe timeout.
	pub timeout_ms: Option<u64>,
	/// Whether OpenAI model-list discovery injects `/v1`.
	pub inject_v1:  Option<bool>,
}

/// Provider-level configuration facts.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
	/// Route base URL override.
	pub base_url:             Option<Str>,
	/// Provider-wide wire API selector.
	pub api:                  Option<Str>,
	/// Static request headers.
	#[serde(default)]
	pub headers:              BTreeMap<Str, Str>,
	/// Authentication mode.
	pub auth:                 Option<Str>,
	/// Provider model-discovery configuration.
	pub discovery:            Option<ProviderDiscovery>,
	/// Wire compatibility configuration.
	pub compat:               Option<toml::Value>,
	/// Whether strict tool schemas are disabled.
	pub disable_strict_tools: Option<bool>,
	/// Per-model replacement facts keyed by model id.
	#[serde(default)]
	pub model_overrides:      BTreeMap<Str, ModelConfig>,
	/// Provider model definitions keyed by model id.
	#[serde(default)]
	pub models:               BTreeMap<Str, ModelConfig>,
}

impl std::fmt::Debug for ProviderConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("ProviderConfig")
			.field("base_url", &self.base_url.as_ref().map(|_| "<configured>"))
			.field("api", &self.api)
			.field("header_names", &self.headers.keys().collect::<Vec<_>>())
			.field("auth", &self.auth)
			.field("discovery", &self.discovery)
			.field("compat", &self.compat.as_ref().map(|_| "<configured>"))
			.field("disable_strict_tools", &self.disable_strict_tools)
			.field("model_override_count", &self.model_overrides.len())
			.field("model_count", &self.models.len())
			.finish()
	}
}

/// Declarative configured header value source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeaderValueSource {
	/// Safe static public value.
	Public(Str),
	/// Environment-owned secret name.
	Environment(Str),
	/// Environment-executed secret command.
	Command(Str),
}

impl ProviderConfig {
	/// Every model entry this provider declares, `models` then
	/// `modelOverrides`, with its table name.
	pub fn configured_models(
		&self,
	) -> impl DoubleEndedIterator<Item = (&str, &ModelConfig)> + FusedIterator + Clone + '_ {
		self
			.models
			.iter()
			.chain(self.model_overrides.iter())
			.map(|(name, model)| (name.as_str(), model))
	}

	/// Whether this provider's `models.toml` table declares the model `key`
	/// names, keyed `<provider>/<id>` like every catalog model.
	pub fn declares(&self, provider: &ProviderId<str>, key: &ModelKey<str>) -> bool {
		key.scoped_model(provider)
			.is_some_and(|model| self.declares_wire(model))
	}

	/// Whether this provider's `models.toml` table declares the provider
	/// model id `wire`.
	pub fn declares_wire(&self, wire: &str) -> bool {
		self
			.configured_models()
			.any(|(name, model)| model.wire_id(name) == wire)
	}

	/// Classifies configured headers without resolving or copying secret
	/// material into the catalog.
	pub fn header_sources(&self) -> Vec<(Str, HeaderValueSource)> {
		self
			.headers
			.iter()
			.map(|(name, value)| {
				let source = if let Some(command) = value.strip_prefix("!") {
					HeaderValueSource::Command(Str::new(command.trim()))
				} else if let Some(environment) = value.strip_prefix("$") {
					HeaderValueSource::Environment(Str::new(environment))
				} else {
					HeaderValueSource::Public(value.clone())
				};
				(name.clone(), source)
			})
			.collect()
	}
}

/// Model-level configuration facts mapped one-for-one onto the catalog model
/// fields. Typed overlay lowering is intentionally done by the catalog owner.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelConfig {
	/// Explicit normalized model id.
	pub id: Option<Str>,
	/// Picker display name.
	pub name: Option<Str>,
	/// Wire API selector.
	pub api: Option<Str>,
	/// Total context-window limit.
	pub context_window: Option<u64>,
	/// Maximum generated-token limit.
	pub max_tokens: Option<u64>,
	/// Tool-use support flag.
	pub supports_tools: Option<bool>,
	/// Streaming support flag.
	pub supports_streaming: Option<bool>,
	/// Reasoning-policy declaration.
	pub reasoning: Option<toml::Value>,
	/// Accepted input modalities.
	pub input: Option<toml::Value>,
	/// Price schedule.
	pub cost: Option<toml::Value>,
	/// Model-specific compatibility configuration.
	pub compat: Option<toml::Value>,
	/// Remote compaction contract.
	pub remote_compaction: Option<toml::Value>,
	/// Premium quota multiplier, written as text (`'0.25'`) or a number.
	#[serde(default, deserialize_with = "number_or_text")]
	pub premium_multiplier: Option<Str>,
	/// Compaction model reference.
	pub compaction_model: Option<ModelReference>,
	/// Preferred edit-tool contract revision.
	pub edit_revision: Option<Str>,
	/// Context-promotion target reference.
	pub context_promotion_target: Option<ModelReference>,
}

impl ModelConfig {
	/// The provider's own id for the model this entry declares: the explicit
	/// `id`, else the entry's table name.
	pub fn wire_id<'a>(&'a self, name: &'a str) -> &'a str {
		self.id.as_deref().unwrap_or(name)
	}
}

string_id!(/// A model named by a `models.toml` fact (`compactionModel`,
	/// `contextPromotionTarget`), written as the user wrote it: usually the
	/// declaring provider's own model id, else any catalog model selector.
	///
	/// A reference resolves inside its declaring provider first
	/// ([`ModelReference::within`]), then through the catalog-wide selection
	/// every other model selector uses ([`ModelReference::across`]); one that
	/// names nothing yet stays in the declaring provider's namespace, where
	/// runtime discovery adds models.
	ModelReference);

impl ModelReference<str> {
	/// The declaring provider's model this reference names: an entry of the
	/// provider's own `models.toml` table (by table name or `id`), else a
	/// catalog model or alias under `<provider>/<reference>`.
	pub fn within(
		&self,
		provider: &ProviderId<str>,
		declared: &ProviderConfig,
		catalog: &omp_catalog::Catalog,
	) -> Option<ModelKey> {
		let reference = self.as_str();
		if let Some(wire) = declared
			.configured_models()
			.find(|(name, model)| *name == reference || model.wire_id(name) == reference)
			.map(|(name, model)| model.wire_id(name))
		{
			return Some(ModelKey::provider_scoped(provider, wire));
		}
		let scoped = ModelKey::provider_scoped(provider, reference);
		if catalog.model(&scoped).is_some() {
			return Some(scoped);
		}
		catalog
			.resolve_alias(scoped.as_str())
			.filter(|model| {
				model.routes.iter().any(|route| {
					catalog
						.route(route)
						.is_some_and(|route| route.provider.as_str() == provider.as_str())
				})
			})
			.map(|model| model.key.clone())
	}

	/// The model the catalog-wide selector resolution names: exact keys,
	/// aliases, `provider/model` pairs, and bare ids, exactly as `/model`,
	/// role selectors, and `ai_model` resolve.
	pub fn across(&self, catalog: &omp_catalog::Catalog) -> Option<ModelKey> {
		omp_catalog::select_model(
			catalog.models(),
			catalog.routes(),
			catalog.aliases(),
			&[],
			&BTreeMap::new(),
			self.as_str(),
		)
		.ok()
		.map(|selected| selected.model)
	}

	/// The key an unresolved reference keeps: the declaring provider's
	/// namespace, where a later discovery listing adds the model.
	pub fn unresolved(&self, provider: &ProviderId<str>) -> ModelKey {
		ModelKey::provider_scoped(provider, self.as_str())
	}
}

/// A scalar written either as text or as a bare number.
#[derive(Deserialize)]
#[serde(untagged)]
enum NumberOrText {
	Text(Str),
	Integer(i64),
	Float(f64),
}

fn number_or_text<'de, D>(deserializer: D) -> Result<Option<Str>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	Ok(Option::<NumberOrText>::deserialize(deserializer)?.map(|value| match value {
		NumberOrText::Text(text) => text,
		NumberOrText::Integer(number) => Str::from(number.to_string()),
		NumberOrText::Float(number) => Str::from(number.to_string()),
	}))
}

/// Decodes a native configured-model file.
pub fn load_models_config(path: &Path) -> Result<ModelsConfig, ModelsConfigError> {
	let source = process_files::read_to_string(path)?;
	let config = toml::from_str(&source)?;
	validate_discovery(&config)?;
	Ok(config)
}

/// Where the active profile's `models.toml` lives: its configuration root
/// (`~/.o2`, or `OMP_CONFIG_DIR`, profile-aware).
///
/// A `data_dir` other than the process default (a test's temporary state, an
/// explicit state directory) isolates model configuration as well: it is read
/// from that directory.
pub fn models_config_dir(data_dir: &Path) -> Result<PathBuf, ModelsConfigError> {
	if omp_core::dirs::data_dir(None).ok().as_deref() != Some(data_dir) {
		return Ok(data_dir.to_owned());
	}
	Ok(omp_core::dirs::user_config_root()?)
}

/// Loads the active profile's `models.toml`, when there is one.
///
/// Only the native file is read. Model configuration from v1 (`models.yml`)
/// or an earlier omp2 build reaches it once, through the `models` import step
/// (`omp config import-v1` and the first-run import), never from here.
pub fn load_configured_models(data_dir: &Path) -> Result<Option<ModelsConfig>, ModelsConfigError> {
	match load_models_config(&models_config_dir(data_dir)?.join("models.toml")) {
		Ok(config) => Ok(Some(config)),
		Err(ModelsConfigError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(error) => Err(error),
	}
}

/// Validates and lowers configured model facts into a secret-free immutable
/// overlay.
///
/// Omitted fields inherit bundled facts. Header and credential values remain
/// declarative in the configuration authority and are never copied into model
/// records.
pub fn lower_user_overlay(config: &ModelsConfig) -> Result<CatalogOverlay, ModelsConfigError> {
	validate_discovery(config)?;
	let source = ProvenanceSource {
		kind:           ProvenanceKind::Configured,
		origin:         "models.toml".into(),
		revision:       None,
		confidence:     EvidenceConfidence::Declared,
		observed_at_ms: None,
	};
	let mut builder = CatalogOverlayBuilder::new(source.clone());
	let catalog = omp_catalog::Catalog::embedded();
	let mut models = Vec::new();
	let mut references = Vec::new();
	let mut derived = DerivedWirePolicies::default();
	for (provider, definition) in &config.providers {
		let provider_id = ProviderId::from_ref(provider.as_str());
		let provider_compat = definition
			.compat
			.as_ref()
			.map_or_else(Vec::new, |compat| parse_compat(compat, provider, None));
		let configured_auth = definition
			.auth
			.as_deref()
			.map(|auth| configured_auth_spec(provider, auth))
			.transpose()?;
		if let Some(spec) = &configured_auth {
			builder = builder.with_auth_spec(spec.clone());
		}
		let base_provider = catalog.provider(ProviderId::from_ref(provider.as_str()));
		let configured_route = if let Some(base_provider) = base_provider {
			if !provider_compat.is_empty() {
				// A bundled provider's models and discovery defaults carry their own
				// policy ids, so the provider record is replaced and each bundled
				// model patched below.
				let mut replaced = base_provider.clone();
				derived.apply_to_provider(catalog, &mut replaced, &provider_compat);
				builder = builder.with_provider(replaced);
			}
			for route_id in &base_provider.routes {
				let Some(route) = catalog.route(route_id) else {
					continue;
				};
				let endpoint = definition
					.base_url
					.as_ref()
					.map(|base_url| omp_catalog::EndpointSpec {
						base_url:    base_url.clone(),
						region:      route.endpoint.region.clone(),
						api_version: route.endpoint.api_version.clone(),
					});
				builder = builder.with_route(RouteOverlay {
					route: route_id.clone(),
					added: None,
					patch: RoutePatch {
						endpoint,
						auth: configured_auth.as_ref().map(|spec| spec.id.clone()),
						discovery: None,
						disable_strict_tools: definition.disable_strict_tools,
						..RoutePatch::default()
					},
				});
			}
			None
		} else {
			let (template_provider, template_route) =
				configured_provider_template(catalog, definition);
			let route_id = RouteId::from(format!("{provider}-configured"));
			let mut added_provider: ProviderDef = template_provider.clone();
			added_provider.id = ProviderId::from(provider.as_str());
			added_provider.name = provider.clone();
			if let Some(auth) = &configured_auth {
				added_provider.auth = Box::new([auth.id.clone()]);
			}
			derived.apply_to_provider(catalog, &mut added_provider, &provider_compat);
			let mut added_route: RouteDef = template_route.clone();
			added_route.id = route_id.clone();
			added_route.provider = ProviderId::from(provider.as_str());
			if let Some((codec, transport)) = definition
				.api
				.as_deref()
				.or_else(|| {
					definition
						.models
						.values()
						.chain(definition.model_overrides.values())
						.find_map(|model| model.api.as_deref())
				})
				.and_then(omp_catalog::resolve_source_transport)
			{
				added_route.codec = codec;
				added_route.transport = transport;
			}
			if let Some(base_url) = &definition.base_url {
				added_route.endpoint.base_url = base_url.clone();
				if let Ok(url) = url::Url::parse(base_url)
					&& let Some(host) = url.host_str()
				{
					let mut origin = format!("{}://{host}", url.scheme());
					if let Some(port) = url.port() {
						origin.push(':');
						origin.push_str(&port.to_string());
					}
					added_route.trust_domain.origin = Str::from(origin);
					added_route.trust_domain.allow_plaintext = url.scheme() == "http";
				}
			}
			if let Some(auth) = &configured_auth {
				added_route.auth = auth.id.clone();
			}
			if definition.discovery.is_none() {
				added_route.discovery = None;
			}
			if let Some(disabled) = definition.disable_strict_tools {
				added_route.capability_limits.disable_strict_tools = disabled;
			}
			let alternate_route = definition
				.discovery
				.as_ref()
				.is_some_and(|discovery| discovery.kind == ProviderDiscoveryKind::Proxy)
				.then(|| {
					let alternate_api = if added_route.codec.as_str().contains("anthropic") {
						"openai-completions"
					} else {
						"anthropic-messages"
					};
					let (codec, transport) = omp_catalog::resolve_source_transport(alternate_api)
						.expect("built-in proxy transports exist");
					let alternate_id = RouteId::from(format!("{provider}-configured-alternate"));
					let mut alternate = added_route.clone();
					alternate.id = alternate_id.clone();
					alternate.codec = codec;
					alternate.transport = transport;
					(alternate_id, alternate)
				});
			added_provider.routes = match &alternate_route {
				Some((alternate, _)) => vec![route_id.clone(), alternate.clone()].into_boxed_slice(),
				None => Box::new([route_id.clone()]),
			};
			builder = builder
				.with_provider(added_provider)
				.with_route(RouteOverlay {
					route: route_id.clone(),
					added: Some(added_route),
					patch: RoutePatch::default(),
				});
			if let Some((alternate_id, alternate)) = alternate_route {
				builder = builder.with_route(RouteOverlay {
					route: alternate_id,
					added: Some(alternate),
					patch: RoutePatch::default(),
				});
			}
			Some(route_id)
		};
		let mut handled: BTreeSet<ModelKey> = BTreeSet::new();
		for (name, model) in definition.configured_models() {
			let wire = model.wire_id(name);
			let key = ModelKey::provider_scoped(provider_id, wire);
			let limits =
				(model.context_window.is_some() || model.max_tokens.is_some()).then_some(ModelLimits {
					context_window:        model.context_window,
					maximum_input_tokens:  None,
					maximum_output_tokens: model.max_tokens,
					maximum_batch:         None,
				});
			let mut capabilities = None;
			if model.supports_tools.is_some()
				|| model.supports_streaming.is_some()
				|| model.input.is_some()
			{
				// The provider's own record, else the same model id anywhere
				// (a proxy reselling a bundled model inherits its evidence).
				let inherited = catalog
					.model(&key)
					.or_else(|| {
						catalog.models().iter().find(|candidate| {
							candidate
								.key
								.as_str()
								.split_once('/')
								.is_some_and(|(_, id)| id == wire)
						})
					})
					.map_or_else(omp_catalog::unknown_capabilities, |candidate| {
						candidate.capabilities.clone()
					});
				let mut updated = inherited;
				updated
					.operations
					.insert_kind(omp_catalog::OperationKind::Chat);
				let chat = updated
					.chat
					.get_or_insert_with(omp_catalog::unknown_chat_capabilities);
				if let Some(supports) = model.supports_tools {
					chat.tools = if supports {
						Availability::Native(omp_catalog::ToolCapabilities {
							features:      omp_catalog::ToolFeatureBits::empty(),
							maximum_tools: None,
						})
					} else {
						Availability::Unsupported
					};
				}
				if let Some(input) = &model.input {
					chat.input_modalities =
						Availability::Native(parse_modalities(input, provider, wire)?);
				}
				capabilities = Some(updated);
			}
			let thinking = match &model.reasoning {
				None => None,
				Some(toml::Value::Boolean(false)) => Some(None),
				Some(toml::Value::Boolean(true)) => None,
				Some(value) => {
					let policy = value.clone().try_into::<ThinkingPolicy>().map_err(|_| {
						ModelsConfigError::InvalidFact {
							provider: provider.clone(),
							model:    Str::new(wire),
							field:    "reasoning",
						}
					})?;
					policy
						.validate()
						.map_err(|_| ModelsConfigError::InvalidFact {
							provider: provider.clone(),
							model:    Str::new(wire),
							field:    "reasoning",
						})?;
					Some(Some(policy.content_id()))
				},
			};
			let pricing = model
				.cost
				.as_ref()
				.map(|value| {
					value
						.clone()
						.try_into::<Pricing>()
						.map_err(|_| ModelsConfigError::InvalidFact {
							provider: provider.clone(),
							model:    Str::new(wire),
							field:    "cost",
						})
				})
				.transpose()?;
			if let Some(pricing) = &pricing {
				pricing
					.validate()
					.map_err(|_| ModelsConfigError::InvalidFact {
						provider: provider.clone(),
						model:    Str::new(wire),
						field:    "cost",
					})?;
			}
			let premium_multiplier_millionths = model
				.premium_multiplier
				.as_deref()
				.map(|value| {
					parse_multiplier(value).ok_or_else(|| ModelsConfigError::InvalidFact {
						provider: provider.clone(),
						model:    Str::new(wire),
						field:    "premiumMultiplier",
					})
				})
				.transpose()?
				.map(|value| Some(PremiumMultiplier::from_millionths(value)));
			let existing = catalog.model(&key).filter(|candidate| {
				candidate.routes.iter().any(|route_id| {
					catalog
						.route(route_id)
						.is_some_and(|route| route.provider.as_str() == provider.as_str())
				})
			});
			let added = existing.is_none().then(|| {
				configured_model_record(
					catalog,
					key.clone(),
					wire,
					model,
					definition,
					configured_route
						.clone()
						.or_else(|| base_provider.and_then(|base| base.routes.first().cloned()))
						.expect("configured provider template always has a route"),
					&source,
				)
			});
			let model_compat = model
				.compat
				.as_ref()
				.map_or_else(Vec::new, |compat| parse_compat(compat, provider, Some(wire)));
			// Provider `compat` first, then the model's own on top.
			let wire_policy = existing
				.map(|model| model.wire_policy.clone())
				.or_else(|| added.as_ref().map(|spec| spec.wire_policy.clone()))
				.and_then(|current| {
					let provided = derived.apply(catalog, &current, &provider_compat);
					let policy = derived.apply(catalog, &provided, &model_compat);
					(policy != current).then_some(policy)
				});
			handled.insert(key.clone());
			for (field, reference) in [
				(ReferenceField::CompactionModel, &model.compaction_model),
				(ReferenceField::ContextPromotionTarget, &model.context_promotion_target),
			] {
				if let Some(reference) = reference {
					references.push(PendingReference {
						model: models.len(),
						field,
						provider: provider_id,
						declared: definition,
						reference,
					});
				}
			}
			models.push(ModelOverlay {
				selector: omp_catalog::ExactSelector::new(provider.clone(), key),
				added,
				patch: ModelPatch {
					display_name: model.name.clone(),
					capabilities,
					wire_policy,
					limits,
					thinking,
					pricing,
					premium_multiplier_millionths,
					edit_revision: model.edit_revision.clone().map(Some),
					..ModelPatch::default()
				},
			});
		}
		if base_provider.is_some() && !provider_compat.is_empty() {
			for candidate in catalog.models() {
				let belongs = candidate.routes.iter().any(|route_id| {
					catalog
						.route(route_id)
						.is_some_and(|route| route.provider.as_str() == provider.as_str())
				});
				if !belongs || handled.contains(&candidate.key) {
					continue;
				}
				let policy = derived.apply(catalog, &candidate.wire_policy, &provider_compat);
				if policy != candidate.wire_policy {
					models.push(ModelOverlay {
						selector: omp_catalog::ExactSelector::new(
							provider.clone(),
							candidate.key.clone(),
						),
						added:    None,
						patch:    ModelPatch { wire_policy: Some(policy), ..ModelPatch::default() },
					});
				}
			}
		}
	}
	for policy in derived.into_policies() {
		builder = builder.with_wire_policy(policy);
	}
	// References resolve once every configured key is known: inside the
	// declaring provider first, then catalog-wide against the configured
	// catalog, which is materialized only when some reference needs it.
	let mut global = Vec::new();
	for pending in references {
		match pending
			.reference
			.within(pending.provider, pending.declared, catalog)
		{
			Some(key) => pending.apply(&mut models, key),
			None => global.push(pending),
		}
	}
	if !global.is_empty() {
		let configured = catalog
			.with_overlay_stack(
				&OverlayStack::from_layers([(
					OverlaySource::UserConfig,
					models
						.iter()
						.cloned()
						.fold(builder.clone(), CatalogOverlayBuilder::with_model)
						.build(),
				)]),
				UnsafeTrustScope::ALL,
			)
			.map_err(|source| ModelsConfigError::ReferenceCatalog { source })?;
		for pending in global {
			let key = pending
				.reference
				.across(&configured)
				.unwrap_or_else(|| pending.reference.unresolved(pending.provider));
			pending.apply(&mut models, key);
		}
	}
	Ok(models
		.into_iter()
		.fold(builder, CatalogOverlayBuilder::with_model)
		.build())
}

/// The `models.toml` facts that name another model.
#[derive(Clone, Copy)]
enum ReferenceField {
	CompactionModel,
	ContextPromotionTarget,
}

/// One model reference awaiting resolution against every configured key.
struct PendingReference<'c> {
	/// Index of the declaring model's overlay.
	model:     usize,
	field:     ReferenceField,
	provider:  &'c ProviderId<str>,
	declared:  &'c ProviderConfig,
	reference: &'c ModelReference,
}

impl PendingReference<'_> {
	fn apply(&self, models: &mut [ModelOverlay], key: ModelKey) {
		let patch = &mut models[self.model].patch;
		match self.field {
			ReferenceField::CompactionModel => patch.compaction_model = Some(Some(key)),
			ReferenceField::ContextPromotionTarget => {
				patch.context_promotion_target = Some(Some(key));
			},
		}
	}
}

pub(crate) fn validate_discovery(config: &ModelsConfig) -> Result<(), ModelsConfigError> {
	for (provider, definition) in &config.providers {
		let Some(discovery) = &definition.discovery else {
			continue;
		};
		if discovery.timeout_ms == Some(0)
			|| (discovery.inject_v1.is_some()
				&& discovery.kind != ProviderDiscoveryKind::OpenAiModelsList)
		{
			return Err(ModelsConfigError::InvalidProviderDiscovery { provider: provider.clone() });
		}
	}
	Ok(())
}

fn configured_provider_template<'a>(
	catalog: &'a omp_catalog::Catalog,
	definition: &ProviderConfig,
) -> (&'a ProviderDef, &'a RouteDef) {
	let api = definition
		.api
		.as_deref()
		.or_else(|| {
			definition
				.models
				.values()
				.chain(definition.model_overrides.values())
				.find_map(|model| model.api.as_deref())
		})
		.unwrap_or_default();
	let preferred = if api.contains("anthropic") {
		"anthropic"
	} else if api.contains("google") || api.contains("gemini") {
		"google"
	} else {
		"openai"
	};
	let provider = catalog
		.provider(ProviderId::from_ref(preferred))
		.or_else(|| catalog.providers().first())
		.expect("embedded catalog has a provider template");
	let route = provider
		.routes
		.iter()
		.find_map(|route| catalog.route(route))
		.or_else(|| catalog.routes().first())
		.expect("embedded catalog has a route template");
	(provider, route)
}

/// The understood keys of one authored `compat` table, one sparse source per
/// key.
///
/// Each key is checked on its own. v1 imports copy v1-only keys here, and a
/// refusal would stop the whole catalog from composing, so a key this build
/// does not understand, or whose value it cannot compile, is skipped and
/// reported once, here, rather than on every policy it would have touched.
fn parse_compat(
	compat: &toml::Value,
	provider: &str,
	model: Option<&str>,
) -> Vec<SourceWirePolicy> {
	let Some(table) = compat.as_table() else {
		tracing::warn!(provider, model, "ignoring `compat`: it is not a table");
		return Vec::new();
	};
	let mut sources = Vec::new();
	for (key, value) in table {
		let single = toml::Value::Table(toml::Table::from_iter([(key.clone(), value.clone())]));
		match single.try_into::<SourceWirePolicy>() {
			Ok(source) => match compile_wire_policy(WirePolicy::overrides(), &source) {
				Ok(_) => sources.push(source),
				Err(error) => {
					tracing::warn!(provider, model, key, %error, "ignoring `compat` key with an invalid value");
				},
			},
			Err(error) => {
				tracing::warn!(provider, model, key, %error, "ignoring unsupported `compat` key");
			},
		}
	}
	sources
}

/// Wire policies derived from authored `compat`, keyed by content id so equal
/// results collapse into one record. Only policies the bundled catalog does
/// not already hold are kept; the overlay carries those.
#[derive(Default)]
struct DerivedWirePolicies(BTreeMap<WirePolicyId, WirePolicy>);

impl DerivedWirePolicies {
	/// `base` with `sources` applied in order. Returns `base` unchanged when
	/// there is nothing to apply or `base` names no known policy.
	fn apply(
		&mut self,
		catalog: &omp_catalog::Catalog,
		base: &WirePolicyId,
		sources: &[SourceWirePolicy],
	) -> WirePolicyId {
		if sources.is_empty() {
			return base.clone();
		}
		let Some(mut policy) = self
			.0
			.get(base)
			.or_else(|| catalog.wire_policy(base))
			.cloned()
		else {
			return base.clone();
		};
		for source in sources {
			// `parse_compat` already compiled each source against an empty policy;
			// compilation depends only on the source, so this cannot fail.
			if let Ok(next) = compile_wire_policy(policy.clone(), source) {
				policy = next;
			}
		}
		let id = policy.content_id();
		if catalog.wire_policy(&id).is_none() {
			self.0.entry(id.clone()).or_insert(policy);
		}
		id
	}

	/// Applies `sources` to a provider's own policy and to the defaults every
	/// row discovery produces for it inherits.
	fn apply_to_provider(
		&mut self,
		catalog: &omp_catalog::Catalog,
		provider: &mut ProviderDef,
		sources: &[SourceWirePolicy],
	) {
		provider.wire_policy = self.apply(catalog, &provider.wire_policy, sources);
		if let Some(defaults) = &mut provider.discovery_defaults {
			defaults.wire_policy = self.apply(catalog, &defaults.wire_policy, sources);
			defaults.extended_wire_policy = defaults
				.extended_wire_policy
				.take()
				.map(|id| self.apply(catalog, &id, sources));
		}
	}

	fn into_policies(self) -> impl Iterator<Item = WirePolicy> {
		self.0.into_values()
	}
}
/// Chat-capable capability record with otherwise unknown evidence.
///
/// Configured `models.toml` entries are chat models by contract; without the
/// declared chat operation the router rejects every turn with
/// `catalog-operation-unsupported`.
fn configured_chat_capabilities() -> omp_catalog::ModelCapabilities {
	let mut capabilities = omp_catalog::unknown_capabilities();
	capabilities
		.operations
		.insert_kind(omp_catalog::OperationKind::Chat);
	capabilities.chat = Some(omp_catalog::unknown_chat_capabilities());
	capabilities
}
/// Synthesizes the interned authentication spec named by a configured
/// provider's `auth` mode.
///
/// `none` fits keyless or header-authenticated endpoints; `api_key`,
/// `bearer`, and `optional_bearer` read `OMP_<PROVIDER>_API_KEY` (falling
/// back to stored credentials); `basic` reads `OMP_<PROVIDER>_USERNAME` and
/// `OMP_<PROVIDER>_PASSWORD`.
///
/// Modes accept snake_case, kebab-case, and legacy camelCase spellings
/// (`apiKey`, `optional-bearer`, `API_KEY` are all `api_key`-class inputs).
fn configured_auth_spec(provider: &str, auth: &str) -> Result<AuthSpec, ModelsConfigError> {
	let mut normalized = String::with_capacity(auth.len() + 4);
	let camel = auth.chars().any(|c| c.is_ascii_lowercase());
	for c in auth.chars() {
		if c == '-' {
			normalized.push('_');
		} else if c.is_ascii_uppercase() {
			if camel && !normalized.is_empty() && !normalized.ends_with('_') {
				normalized.push('_');
			}
			normalized.push(c.to_ascii_lowercase());
		} else {
			normalized.push(c);
		}
	}
	let kind = normalized
		.parse::<AuthSpecKind>()
		.ok()
		.filter(|kind| {
			matches!(
				kind,
				AuthSpecKind::None
					| AuthSpecKind::ApiKey
					| AuthSpecKind::Bearer
					| AuthSpecKind::OptionalBearer
					| AuthSpecKind::Basic
			)
		})
		.ok_or_else(|| ModelsConfigError::InvalidAuth { provider: Str::new(provider) })?;
	let env_base: String = provider
		.chars()
		.map(|c| {
			if c.is_ascii_alphanumeric() {
				c.to_ascii_uppercase()
			} else {
				'_'
			}
		})
		.collect();
	let bearer =
		matches!(kind, AuthSpecKind::ApiKey | AuthSpecKind::Bearer | AuthSpecKind::OptionalBearer);
	let credential_sources: Box<[CredentialSourceSpec]> = match kind {
		AuthSpecKind::None => Box::new([]),
		AuthSpecKind::Basic => Box::new([CredentialSourceSpec::BasicEnvironment {
			username_names: Box::new([Str::from(format!("OMP_{env_base}_USERNAME"))]),
			password_names: Box::new([Str::from(format!("OMP_{env_base}_PASSWORD"))]),
		}]),
		_ => Box::new([
			CredentialSourceSpec::Environment {
				ordered_names: Box::new([Str::from(format!("OMP_{env_base}_API_KEY"))]),
			},
			CredentialSourceSpec::Stored,
		]),
	};
	Ok(AuthSpec {
		id: omp_catalog::AuthSpecId::from(format!("{provider}-configured-auth")),
		kind,
		header_name: bearer.then(|| Str::new_static("authorization")),
		query_parameter: None,
		prefix: bearer.then(|| Str::new_static("Bearer ")),
		sealed_body: None,
		scopes: Box::new([]),
		audience: None,
		account_scope: AccountScope::Provider,
		credential_sources,
		oauth: None,
		signing: None,
	})
}

fn configured_model_record(
	catalog: &omp_catalog::Catalog,
	key: ModelKey,
	wire: &str,
	model: &ModelConfig,
	definition: &ProviderConfig,
	route: RouteId,
	source: &ProvenanceSource,
) -> ModelSpec {
	let (template_provider, _) = configured_provider_template(catalog, definition);
	let template = catalog
		.models()
		.iter()
		.find(|candidate| candidate.routes.contains(&route))
		.or_else(|| {
			catalog.models().iter().find(|candidate| {
				candidate
					.routes
					.iter()
					.any(|route| template_provider.routes.contains(route))
			})
		})
		.or_else(|| catalog.models().first())
		.expect("embedded catalog has a model template");
	ModelSpec {
		key,
		class: ClassId::from(wire),
		display_name: model.name.clone().unwrap_or_else(|| Str::new(wire)),
		wire_ids: Box::new([(route.clone(), WireModelId::from(wire))]),
		routes: Box::new([route]),
		capabilities: configured_chat_capabilities(),
		limits: ModelLimits::default(),
		thinking: None,
		thinking_routing: ThinkingRouting::default(),
		wire_policy: template.wire_policy.clone(),
		context: ContextStrategy::Replay,
		pricing: Pricing::default(),
		catalog_metrics: Default::default(),
		availability: ModelAvailability::Available,
		provenance: ModelProvenance {
			sources:          Box::new([source.clone()]),
			updated_at_ms:    None,
			blocked_until_ms: None,
			deprecated:       false,
		},
		context_promotion_target: None,
		compaction_model: None,
		edit_revision: None,
		remote_compaction: None,
		premium_multiplier_millionths: None,
		// The template deployment speaks the wire this provider is configured for.
		service_tier_family: template.service_tier_family,
		image_frame: None,
	}
}

fn parse_modalities(
	value: &toml::Value,
	provider: &str,
	model: &str,
) -> Result<ModalityBits, ModelsConfigError> {
	let values = value
		.as_array()
		.ok_or_else(|| ModelsConfigError::InvalidFact {
			provider: Str::new(provider),
			model:    Str::new(model),
			field:    "input",
		})?;
	let mut modalities = ModalityBits::empty();
	for value in values {
		let modality = value
			.as_str()
			.ok_or_else(|| ModelsConfigError::InvalidFact {
				provider: Str::new(provider),
				model:    Str::new(model),
				field:    "input",
			})?;
		match modality {
			"text" => modalities.insert(ModalityBits::TEXT),
			"image" => modalities.insert(ModalityBits::IMAGE),
			"audio" => modalities.insert(ModalityBits::AUDIO),
			"video" => modalities.insert(ModalityBits::VIDEO),
			"document" => modalities.insert(ModalityBits::DOCUMENT),
			_ => {
				return Err(ModelsConfigError::InvalidFact {
					provider: Str::new(provider),
					model:    Str::new(model),
					field:    "input",
				});
			},
		}
	}
	Ok(modalities)
}

fn parse_multiplier(value: &str) -> Option<u64> {
	let value = value.trim();
	let (whole, fractional) = value.split_once('.').unwrap_or((value, ""));
	if whole.is_empty()
		|| fractional.len() > 6
		|| !whole.bytes().all(|byte| byte.is_ascii_digit())
		|| !fractional.bytes().all(|byte| byte.is_ascii_digit())
	{
		return None;
	}
	let whole = whole.parse::<u64>().ok()?;
	let fractional = if fractional.is_empty() {
		0
	} else {
		fractional
			.parse::<u64>()
			.ok()?
			.checked_mul(10_u64.pow(u32::try_from(6_usize.saturating_sub(fractional.len())).ok()?))?
	};
	whole
		.checked_mul(PremiumMultiplier::SCALE)?
		.checked_add(fractional)
}

/// Resolves implicit loopback and explicitly configured provider probes.
///
/// Explicit configuration replaces the implicit endpoint for the same provider.
/// Header values are resolved only here, never copied into catalog or cache
/// records.
pub fn discovery_probes(
	config: Option<&ModelsConfig>,
	catalog: &omp_catalog::Catalog,
) -> Result<Vec<omp_ai::discovery::DiscoveryProbe>, ModelsConfigError> {
	use omp_ai::discovery::{
		DiscoveryEndpointKind, DiscoveryProbe, ProxyDiscoveryRoutes,
		configured_endpoint_with_options, known_loopback_endpoints,
	};

	let mut probes = BTreeMap::<ProviderId, DiscoveryProbe>::new();
	for endpoint in known_loopback_endpoints() {
		let endpoint = environment_discovery_endpoint(endpoint)?;
		let provider = match endpoint.kind {
			DiscoveryEndpointKind::Ollama => ProviderId::from("ollama"),
			DiscoveryEndpointKind::LlamaCpp => ProviderId::from("llama.cpp"),
			DiscoveryEndpointKind::LmStudio => ProviderId::from("lm-studio"),
			DiscoveryEndpointKind::LiteLlm
			| DiscoveryEndpointKind::OpenAi
			| DiscoveryEndpointKind::Proxy => continue,
		};
		let Some(route) = catalog
			.provider(&provider)
			.and_then(|provider| provider.routes.first())
			.cloned()
		else {
			continue;
		};
		let headers = catalog_route_headers(catalog, &route);
		probes.insert(provider.clone(), DiscoveryProbe {
			provider,
			route,
			proxy_routes: None,
			headers,
			endpoint,
		});
	}
	let Some(config) = config else {
		return Ok(probes.into_values().collect());
	};
	validate_discovery(config)?;
	for (provider_name, definition) in &config.providers {
		let provider = ProviderId::from(provider_name.as_str());
		let implicit = probes.get(&provider);
		let kind = definition
			.discovery
			.as_ref()
			.map(|discovery| match discovery.kind {
				ProviderDiscoveryKind::Ollama => DiscoveryEndpointKind::Ollama,
				ProviderDiscoveryKind::LlamaCpp => DiscoveryEndpointKind::LlamaCpp,
				ProviderDiscoveryKind::LmStudio => DiscoveryEndpointKind::LmStudio,
				ProviderDiscoveryKind::LiteLlm => DiscoveryEndpointKind::LiteLlm,
				ProviderDiscoveryKind::OpenAiModelsList => DiscoveryEndpointKind::OpenAi,
				ProviderDiscoveryKind::Proxy => DiscoveryEndpointKind::Proxy,
			})
			.or_else(|| implicit.map(|probe| probe.endpoint.kind));
		let Some(kind) = kind else {
			continue;
		};
		if definition.discovery.is_none() && definition.base_url.is_none() {
			continue;
		}
		let base_url = definition
			.base_url
			.as_deref()
			.or_else(|| implicit.map(|probe| probe.endpoint.base_url.as_str()))
			.or_else(|| match kind {
				DiscoveryEndpointKind::Ollama => Some("http://127.0.0.1:11434"),
				DiscoveryEndpointKind::LlamaCpp => Some("http://127.0.0.1:8080"),
				DiscoveryEndpointKind::LmStudio => Some("http://127.0.0.1:1234"),
				DiscoveryEndpointKind::LiteLlm => Some("http://127.0.0.1:4000/v1"),
				DiscoveryEndpointKind::OpenAi | DiscoveryEndpointKind::Proxy => None,
			})
			.ok_or_else(|| ModelsConfigError::MissingDiscoveryBaseUrl {
				provider: provider_name.clone(),
			})?;
		let timeout_ms = definition
			.discovery
			.as_ref()
			.and_then(|discovery| discovery.timeout_ms);
		let inject_v1 = definition
			.discovery
			.as_ref()
			.and_then(|discovery| discovery.inject_v1);
		let endpoint = configured_endpoint_with_options(kind, base_url, timeout_ms, inject_v1)
			.map_err(|source| ModelsConfigError::DiscoveryEndpoint {
				provider: provider_name.clone(),
				source,
			})?;
		let provider_definition = catalog.provider(&provider).ok_or_else(|| {
			ModelsConfigError::DiscoveryProviderMissing { provider: provider_name.clone() }
		})?;
		let route = provider_definition.routes.first().cloned().ok_or_else(|| {
			ModelsConfigError::DiscoveryRouteMissing { provider: provider_name.clone() }
		})?;
		let proxy_routes = (kind == DiscoveryEndpointKind::Proxy).then(|| {
			let mut routes =
				ProxyDiscoveryRoutes { openai: route.clone(), anthropic: route.clone() };
			for route_id in &provider_definition.routes {
				let Some(candidate) = catalog.route(route_id) else {
					continue;
				};
				if candidate.codec.as_str().contains("anthropic") {
					routes.anthropic = route_id.clone();
				} else if candidate.codec.as_str().contains("openai") {
					routes.openai = route_id.clone();
				}
			}
			routes
		});
		let mut headers = catalog_route_headers(catalog, &route);
		headers.extend(discovery_headers(provider_name, definition)?);
		probes.insert(provider.clone(), DiscoveryProbe {
			provider,
			route,
			proxy_routes,
			headers,
			endpoint,
		});
	}
	Ok(probes.into_values().collect())
}

/// Authenticates probes with the provider's stored `/login` credential.
///
/// [`discovery_probes`] resolves only static, `$ENV`, and
/// `OMP_<PROVIDER>_API_KEY` headers, so a provider whose key lives in the
/// encrypted store probed its model list anonymously and failed. A probe
/// whose route authentication lists [`CredentialSourceSpec::Stored`] and that
/// carries no credential header yet leases the provider's most recently
/// updated stored account and applies it with the route's header placement.
/// Returns how many probes were authenticated.
pub async fn authenticate_probes_from_store(
	probes: &mut [DiscoveryProbe],
	catalog: &omp_catalog::Catalog,
	store: &Arc<CredentialStore>,
	now: SystemTime,
) -> usize {
	let Ok(mut accounts) = store.list_metadata() else {
		return 0;
	};
	accounts.sort_by_key(|account| Reverse(account.updated_at_ms));
	let source = StoredCredentialSource::new(store.clone());
	let mut authenticated = 0;
	for probe in probes {
		let Some(spec) = catalog
			.route(&probe.route)
			.and_then(|route| catalog.auth_spec(&route.auth))
		else {
			continue;
		};
		let Some(header) = spec.header_name.as_ref() else {
			continue;
		};
		if probe.headers.contains_key(header.as_str())
			|| !spec
				.credential_sources
				.iter()
				.any(|source| matches!(source, CredentialSourceSpec::Stored))
		{
			continue;
		}
		let placement = HeaderPlacement {
			name:   header.clone(),
			prefix: spec.prefix.clone().unwrap_or_default(),
		};
		let provider = probe.provider.as_str();
		for account in accounts.iter().filter(|account| {
			account
				.account_id
				.as_str()
				.strip_prefix(provider)
				.is_some_and(|rest| rest.starts_with(':'))
		}) {
			let need = CredentialNeed {
				spec:        spec.id.clone(),
				account:     Some(account.account_id.clone()),
				principal:   None,
				valid_after: now,
				credential:  Default::default(),
			};
			let Ok(lease) = source.lease(need).await else {
				continue;
			};
			if lease.apply_header(&placement, &mut probe.headers).is_ok() {
				authenticated += 1;
				break;
			}
		}
	}
	authenticated
}

/// Applies process-level runtime metadata overrides after native probes.
///
/// Ollama's `OLLAMA_CONTEXT_LENGTH` is the served context selected by its
/// Responses compatibility layer and therefore outranks `/api/show`.
pub fn apply_runtime_discovery_overrides(
	probe: &omp_ai::discovery::DiscoveryProbe,
	rows: &mut [omp_catalog::DiscoveredModel],
) {
	if probe.endpoint.kind != omp_ai::discovery::DiscoveryEndpointKind::Ollama {
		return;
	}
	let Some(context) = env::var("OLLAMA_CONTEXT_LENGTH")
		.ok()
		.and_then(|value| value.trim().parse::<u64>().ok())
		.filter(|value| *value > 0)
	else {
		return;
	};
	for row in rows {
		let limits = row.declared_limits.get_or_insert(ModelLimits {
			context_window:        None,
			maximum_input_tokens:  None,
			maximum_output_tokens: None,
			maximum_batch:         None,
		});
		limits.context_window = Some(context);
		limits.maximum_output_tokens =
			Some(limits.maximum_output_tokens.unwrap_or(32_768).min(context));
	}
}

fn environment_discovery_endpoint(
	endpoint: omp_ai::discovery::DiscoveryEndpoint,
) -> Result<omp_ai::discovery::DiscoveryEndpoint, ModelsConfigError> {
	use omp_ai::discovery::{DiscoveryEndpointKind, configured_endpoint_with_options};

	let base_url = match endpoint.kind {
		DiscoveryEndpointKind::Ollama => env::var("OLLAMA_BASE_URL")
			.ok()
			.filter(|value| !value.trim().is_empty())
			.or_else(|| {
				env::var("OLLAMA_HOST")
					.ok()
					.filter(|value| !value.trim().is_empty())
					.map(normalize_ollama_host)
			}),
		DiscoveryEndpointKind::LlamaCpp => env::var("LLAMA_CPP_BASE_URL")
			.ok()
			.filter(|value| !value.trim().is_empty()),
		DiscoveryEndpointKind::LmStudio => env::var("LM_STUDIO_BASE_URL")
			.ok()
			.filter(|value| !value.trim().is_empty()),
		DiscoveryEndpointKind::LiteLlm
		| DiscoveryEndpointKind::OpenAi
		| DiscoveryEndpointKind::Proxy => None,
	};
	let Some(base_url) = base_url else {
		return Ok(endpoint);
	};
	configured_endpoint_with_options(endpoint.kind, base_url.trim(), None, None).map_err(|source| {
		ModelsConfigError::DiscoveryEndpoint {
			provider: Str::new_static(<&'static str>::from(endpoint.kind)),
			source,
		}
	})
}

fn normalize_ollama_host(value: String) -> String {
	let value = value.trim();
	let candidate = if value.contains("://") {
		value.to_owned()
	} else if value.starts_with("//") {
		format!("http:{value}")
	} else if value.starts_with(':') {
		format!("http://127.0.0.1{value}")
	} else {
		format!("http://{value}")
	};
	let Ok(mut url) = url::Url::parse(&candidate) else {
		return candidate;
	};
	if url.scheme() == "http" && url.port().is_none() {
		let _ = url.set_port(Some(11434));
	}
	url.as_str().trim_end_matches('/').to_owned()
}

fn catalog_route_headers(catalog: &omp_catalog::Catalog, route: &RouteId<str>) -> http::HeaderMap {
	let mut headers = http::HeaderMap::new();
	let Some(route) = catalog.route(route) else {
		return headers;
	};
	let Some(auth) = catalog.auth_spec(&route.auth) else {
		return headers;
	};
	let credential = auth.credential_sources.iter().find_map(|source| {
		let CredentialSourceSpec::Environment { ordered_names } = source else {
			return None;
		};
		ordered_names.iter().find_map(|name| {
			env::var_os(name.as_str())
				.and_then(|value| value.into_string().ok())
				.filter(|value| !value.trim().is_empty())
		})
	});
	let Some(credential) = credential else {
		return headers;
	};
	let Some(header_name) = auth.header_name.as_deref() else {
		return headers;
	};
	let Ok(header_name) = http::HeaderName::from_bytes(header_name.as_bytes()) else {
		return headers;
	};
	let prefix = auth.prefix.as_deref().unwrap_or_default();
	let mut value = Vec::with_capacity(prefix.len() + credential.len());
	value.extend_from_slice(prefix.as_bytes());
	value.extend_from_slice(credential.as_bytes());
	if let Ok(value) = http::HeaderValue::from_bytes(&value) {
		headers.insert(header_name, value);
	}
	headers
}

fn discovery_headers(
	provider: &str,
	definition: &ProviderConfig,
) -> Result<http::HeaderMap, ModelsConfigError> {
	let mut headers = http::HeaderMap::new();
	for (name, source) in definition.header_sources() {
		let value = match source {
			HeaderValueSource::Public(value) => Some(value),
			HeaderValueSource::Environment(variable) => env::var_os(variable.as_str())
				.and_then(|value| value.into_string().ok())
				.map(Str::from),
			HeaderValueSource::Command(_) => None,
		};
		let Some(value) = value else {
			continue;
		};
		let name = http::HeaderName::from_bytes(name.as_bytes()).map_err(|source| {
			ModelsConfigError::DiscoveryHeaderName { provider: Str::new(provider), source }
		})?;
		let value = http::HeaderValue::from_bytes(value.as_bytes()).map_err(|source| {
			ModelsConfigError::DiscoveryHeaderValue {
				provider: Str::new(provider),
				header: Str::new(name.as_str()),
				source,
			}
		})?;
		headers.insert(name, value);
	}
	if definition
		.auth
		.as_deref()
		.is_some_and(|auth| !auth.eq_ignore_ascii_case("none"))
		&& !headers.contains_key(http::header::AUTHORIZATION)
	{
		let env_name = format!(
			"OMP_{}_API_KEY",
			provider
				.chars()
				.map(|character| {
					if character.is_ascii_alphanumeric() {
						character.to_ascii_uppercase()
					} else {
						'_'
					}
				})
				.collect::<String>()
		);
		if let Some(secret) = env::var_os(env_name).and_then(|value| value.into_string().ok()) {
			let mut value = Vec::with_capacity("Bearer ".len() + secret.len());
			value.extend_from_slice(b"Bearer ");
			value.extend_from_slice(secret.as_bytes());
			let value = http::HeaderValue::from_bytes(&value).map_err(|source| {
				ModelsConfigError::DiscoveryHeaderValue {
					provider: Str::new(provider),
					header: Str::new_static("authorization"),
					source,
				}
			})?;
			headers.insert(http::header::AUTHORIZATION, value);
		}
	}
	Ok(headers)
}

/// Publishes the complete native user-config generation atomically.
pub fn publish_user_overlay(
	store: &OverlayStore,
	config: &ModelsConfig,
) -> Result<(), ModelsConfigError> {
	store.replace(OverlaySource::UserConfig, lower_user_overlay(config)?);
	Ok(())
}
/// Native model-config decoding failures.
#[derive(Debug, thiserror::Error)]
pub enum ModelsConfigError {
	/// A configured provider/model fact is malformed or internally inconsistent.
	#[error("invalid `{field}` for configured model {provider}/{model}")]
	InvalidFact {
		/// Provider containing the invalid fact.
		provider: Str,
		/// Model containing the invalid fact.
		model:    Str,
		/// Stable field name.
		field:    &'static str,
	},
	/// A configured provider `auth` mode names no supported specification kind.
	#[error(
		"invalid `auth` for configured provider {provider}; expected one of none, api_key, bearer, \
		 optional_bearer, basic"
	)]
	InvalidAuth {
		/// Provider containing the invalid auth mode.
		provider: Str,
	},
	/// A configured provider discovery policy is invalid.
	#[error("invalid `discovery` for configured provider {provider}")]
	InvalidProviderDiscovery {
		/// Provider containing the invalid discovery policy.
		provider: Str,
	},
	/// An explicit discovery provider omitted its base URL.
	#[error("configured discovery provider {provider} requires `baseUrl`")]
	MissingDiscoveryBaseUrl {
		/// Provider missing the URL.
		provider: Str,
	},
	/// A configured discovery endpoint is invalid.
	#[error("invalid discovery endpoint for configured provider {provider}")]
	DiscoveryEndpoint {
		/// Provider containing the endpoint.
		provider: Str,
		/// Typed endpoint validation failure.
		#[source]
		source:   omp_ai::discovery::EndpointError,
	},
	/// The configured provider did not materialize in the catalog.
	#[error("configured discovery provider {provider} is missing from the catalog")]
	DiscoveryProviderMissing {
		/// Missing provider.
		provider: Str,
	},
	/// The configured provider has no route for discovered models.
	#[error("configured discovery provider {provider} has no route")]
	DiscoveryRouteMissing {
		/// Provider missing a route.
		provider: Str,
	},
	/// A configured discovery header name is invalid.
	#[error("configured discovery provider {provider} has an invalid header name")]
	DiscoveryHeaderName {
		/// Provider containing the header.
		provider: Str,
		/// Header parser failure.
		#[source]
		source:   http::header::InvalidHeaderName,
	},
	/// A configured discovery header value is invalid and has been redacted.
	#[error("configured discovery provider {provider} has an invalid value for header {header}")]
	DiscoveryHeaderValue {
		/// Provider containing the header.
		provider: Str,
		/// Non-secret header name.
		header:   Str,
		/// Header parser failure, which never contains the value.
		#[source]
		source:   http::header::InvalidHeaderValue,
	},
	/// Reading the configured source failed.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// The TOML source was malformed.
	#[error(transparent)]
	Toml(#[from] de::Error),
	/// The configured catalog that model references resolve against did not
	/// materialize.
	#[error("the configured catalog for resolving model references is invalid")]
	ReferenceCatalog {
		/// Catalog validation failure.
		#[source]
		source: omp_catalog::snapshot::SnapshotError,
	},
	/// The v2 configuration root could not be located.
	#[error(transparent)]
	ConfigRoot(#[from] omp_core::dirs::DataDirError),
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::*;

	#[test]
	fn an_explicit_state_directory_isolates_model_config() {
		let state = tempfile::tempdir().expect("directory");
		assert_eq!(models_config_dir(state.path()).expect("config dir"), state.path());
		assert!(
			load_configured_models(state.path())
				.expect("no config")
				.is_none()
		);
		fs::write(
			state.path().join("models.toml"),
			"[providers.demo]\nbaseUrl='https://example.test/v1'\n",
		)
		.expect("native config");
		// A v1 file beside it is never read.
		fs::write(state.path().join("models.yml"), "providers:\n  decoy: {}\n").expect("v1 config");
		let config = load_configured_models(state.path())
			.expect("native config")
			.expect("config");
		assert_eq!(config.providers.keys().map(Str::as_str).collect::<Vec<_>>(), ["demo"]);
	}

	#[test]
	fn representative_models_toml_decodes_and_publishes() {
		let value: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='https://example.test/v1'\nauth='apiKey'\ndisableStrictTools=true\n[providers.demo.models.fast]\ncontextWindow=128000\nmaxTokens=8192\npremiumMultiplier='0.25'\ncontextPromotionTarget='large'\n",
		).expect("decode");
		let provider = &value.providers["demo"];
		assert_eq!(provider.base_url.as_deref(), Some("https://example.test/v1"));
		let model = &provider.models["fast"];
		assert_eq!(model.context_window, Some(128000));
		assert_eq!(model.max_tokens, Some(8192));
		let store = OverlayStore::default();
		publish_user_overlay(&store, &value).expect("publish");
		assert_eq!(store.load().sources(), &[OverlaySource::UserConfig]);
	}

	#[test]
	fn unknown_provider_lowers_complete_provider_route_and_model_records() {
		let value: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='https://example.test/v1'\nauth='apiKey'\n[providers.demo.models.fast]\napi='openai-completions'\ncontextWindow=128000\n",
		)
		.expect("decode");
		let overlay = lower_user_overlay(&value).expect("overlay");
		let stack = omp_catalog::OverlayStack::from_layers([(OverlaySource::UserConfig, overlay)]);
		let catalog = omp_catalog::Catalog::embedded()
			.with_overlay_stack(&stack, omp_catalog::UnsafeTrustScope::ALL)
			.expect("materialize configured provider");
		let provider = catalog
			.provider(ProviderId::from_ref("demo"))
			.expect("provider");
		assert_eq!(provider.routes.as_ref(), &[RouteId::from("demo-configured")]);
		let route = catalog.route(&provider.routes[0]).expect("route");
		assert_eq!(route.endpoint.base_url, "https://example.test/v1");
		assert_eq!(route.provider.as_str(), "demo");
		let model = catalog
			.models()
			.iter()
			.find(|model| model.key.as_str() == "demo/fast")
			.expect("model");
		assert_eq!(model.routes.as_ref(), provider.routes.as_ref());
		assert_eq!(model.limits.context_window, Some(128_000));
	}
	#[test]
	fn configured_provider_is_chat_capable_and_speaks_its_declared_api() {
		let value: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='http://127.0.0.1:9/v1'\nauth='none'\n[providers.demo.models.fast]\napi='openai-completions'\nsupportsTools=true\n",
		)
		.expect("decode");
		let overlay = lower_user_overlay(&value).expect("overlay");
		let stack = omp_catalog::OverlayStack::from_layers([(OverlaySource::UserConfig, overlay)]);
		let catalog = omp_catalog::Catalog::embedded()
			.with_overlay_stack(&stack, omp_catalog::UnsafeTrustScope::ALL)
			.expect("materialize configured provider");
		let model = catalog
			.models()
			.iter()
			.find(|model| model.key.as_str() == "demo/fast")
			.expect("model");
		assert!(
			model
				.capabilities
				.operations
				.contains_kind(omp_catalog::OperationKind::Chat),
			"configured models must admit the chat operation"
		);
		let chat = model.capabilities.chat.as_ref().expect("chat block");
		assert!(matches!(chat.tools, Availability::Native(_)));
		let route = catalog
			.route(&RouteId::from("demo-configured"))
			.expect("route");
		assert_eq!(route.codec.as_str(), "openai-chat");
		let auth = catalog.auth_spec(&route.auth).expect("interned auth spec");
		assert_eq!(auth.kind, AuthSpecKind::None);
		assert!(auth.credential_sources.is_empty());
	}

	#[test]
	fn configured_auth_modes_normalize_and_reject_unknown_kinds() {
		for (input, kind) in [
			("none", AuthSpecKind::None),
			("apiKey", AuthSpecKind::ApiKey),
			("api-key", AuthSpecKind::ApiKey),
			("API_KEY", AuthSpecKind::ApiKey),
			("optionalBearer", AuthSpecKind::OptionalBearer),
			("basic", AuthSpecKind::Basic),
		] {
			let spec = configured_auth_spec("demo", input).expect(input);
			assert_eq!(spec.kind, kind, "{input}");
		}
		let spec = configured_auth_spec("my-provider", "bearer").expect("bearer");
		assert!(matches!(
			&spec.credential_sources[0],
			CredentialSourceSpec::Environment { ordered_names }
				if ordered_names.as_ref() == ["OMP_MY_PROVIDER_API_KEY"]
		));
		assert!(matches!(
			configured_auth_spec("demo", "oauth"),
			Err(ModelsConfigError::InvalidAuth { .. })
		));
	}

	#[test]
	fn configured_discovery_overrides_implicit_endpoint_with_typed_policy() {
		let config: ModelsConfig = toml::from_str(
			"[providers.ollama]\nbaseUrl='http://192.168.1.20:11434'\ndiscovery={type='ollama',timeoutMs=2500}\n",
		)
		.expect("decode");
		let catalog = omp_catalog::Catalog::embedded();
		let probes = discovery_probes(Some(&config), catalog).expect("discovery probes");
		let ollama = probes
			.iter()
			.find(|probe| probe.provider.as_str() == "ollama")
			.expect("Ollama probe");
		assert_eq!(ollama.endpoint.base_url, "http://192.168.1.20:11434");
		assert_eq!(ollama.endpoint.deadline(), std::time::Duration::from_millis(2500));
		assert_eq!(
			probes
				.iter()
				.filter(|probe| probe.provider.as_str() == "ollama")
				.count(),
			1
		);
	}

	#[test]
	fn proxy_discovery_materializes_both_wire_routes() {
		let config: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='https://proxy.example/v1'\nauth='apiKey'\ndiscovery={type='proxy'}\n",
		)
		.expect("decode");
		let overlay = lower_user_overlay(&config).expect("overlay");
		let catalog = omp_catalog::Catalog::embedded()
			.with_overlay_stack(
				&omp_catalog::OverlayStack::from_layers([(OverlaySource::UserConfig, overlay)]),
				omp_catalog::UnsafeTrustScope::ALL,
			)
			.expect("catalog");
		let provider = catalog
			.provider(ProviderId::from_ref("demo"))
			.expect("provider");
		assert_eq!(provider.routes.len(), 2);
		let codecs = provider
			.routes
			.iter()
			.filter_map(|route| catalog.route(route))
			.map(|route| route.codec.as_str())
			.collect::<Vec<_>>();
		assert!(codecs.iter().any(|codec| codec.contains("openai")));
		assert!(codecs.iter().any(|codec| codec.contains("anthropic")));
		let probes = discovery_probes(Some(&config), &catalog).expect("probes");
		let proxy = probes
			.iter()
			.find(|probe| probe.provider.as_str() == "demo")
			.expect("proxy");
		let routes = proxy.proxy_routes.as_ref().expect("proxy routes");
		assert_ne!(routes.openai, routes.anthropic);
	}

	#[tokio::test]
	async fn stored_login_credential_authenticates_configured_discovery_probe() {
		use omp_ai::{
			AccountId, PrincipalId,
			auth::{CredentialOrigin, CredentialWrite, HeadlessKeySource, KeyId},
		};
		use omp_core::SecretBox;

		let config: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='https://proxy.example/v1'\nauth='apiKey'\ndiscovery={type='openai-models-list'}\n\
			 [providers.keyless]\nbaseUrl='https://keyless.example/v1'\nauth='apiKey'\ndiscovery={type='openai-models-list'}\n\
			 [providers.preset]\nbaseUrl='https://preset.example/v1'\nauth='apiKey'\ndiscovery={type='openai-models-list'}\nheaders={authorization='Bearer preset-header'}\n",
		)
		.expect("decode");
		let overlay = lower_user_overlay(&config).expect("overlay");
		let catalog = omp_catalog::Catalog::embedded()
			.with_overlay_stack(
				&omp_catalog::OverlayStack::from_layers([(OverlaySource::UserConfig, overlay)]),
				omp_catalog::UnsafeTrustScope::ALL,
			)
			.expect("catalog");
		let directory = tempfile::tempdir().expect("directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("discovery-probe-key"), [0x5a; 32]));
		let store = Arc::new(
			CredentialStore::open(directory.path().join("credentials.sqlite"), keys).expect("store"),
		);
		let write = |account: &str, secret: &str, now_ms: u64| {
			store
				.put(CredentialWrite {
					account_id: AccountId::from_ref(account),
					principal_id: PrincipalId::from_ref("login"),
					kind: "api-key",
					secret: &SecretBox::new(Box::new(secret.as_bytes().to_vec())),
					expires_at_ms: None,
					origin: CredentialOrigin::Persistent,
					now_ms,
					expected_generation: None,
				})
				.expect("write credential");
		};
		// The newest login wins; a provider whose name merely starts with
		// `demo` never lends its key; `preset` keeps its explicit header.
		write("demo:old", "stale-key", 1_000);
		write("demo:work", "live-key", 2_000);
		write("demo-other:work", "foreign-key", 3_000);
		write("preset:work", "stored-key", 3_000);

		let mut probes = discovery_probes(Some(&config), &catalog).expect("probes");
		let demo = |probes: &[DiscoveryProbe]| {
			probes
				.iter()
				.find(|probe| probe.provider.as_str() == "demo")
				.is_some_and(|probe| probe.headers.contains_key(http::header::AUTHORIZATION))
		};
		assert!(!demo(&probes), "env-only resolution leaves the stored login unused");
		let authenticated =
			authenticate_probes_from_store(&mut probes, &catalog, &store, SystemTime::now()).await;
		assert_eq!(authenticated, 1);
		let authorization = |provider: &str| {
			probes
				.iter()
				.find(|probe| probe.provider.as_str() == provider)
				.expect("probe")
				.headers
				.get(http::header::AUTHORIZATION)
				.map(|value| value.to_str().expect("ascii").to_owned())
		};
		assert_eq!(authorization("demo").as_deref(), Some("Bearer live-key"));
		assert_eq!(authorization("keyless"), None);
		assert_eq!(authorization("preset").as_deref(), Some("Bearer preset-header"));
	}

	#[test]
	fn openai_v1_injection_is_rejected_for_other_discovery_protocols() {
		let config: ModelsConfig = toml::from_str(
			"[providers.demo]\nbaseUrl='http://localhost:9000'\ndiscovery={type='proxy',injectV1=false}\n",
		)
		.expect("decode");
		assert!(matches!(
			lower_user_overlay(&config),
			Err(ModelsConfigError::InvalidProviderDiscovery { .. })
		));
	}

	// ---- `compat`: authored wire-policy properties --------------------------

	/// Lowers a config written one line per element. Short lines keep rustfmt
	/// from re-wrapping a long literal and corrupting an escape in it.
	fn materialized(lines: &[&str]) -> omp_catalog::Catalog {
		let value: ModelsConfig = toml::from_str(&lines.join("\n")).expect("decode");
		let overlay = lower_user_overlay(&value).expect("overlay");
		let stack = omp_catalog::OverlayStack::from_layers([(OverlaySource::UserConfig, overlay)]);
		omp_catalog::Catalog::embedded()
			.with_overlay_stack(&stack, omp_catalog::UnsafeTrustScope::ALL)
			.expect("materialize")
	}

	/// A keyless OpenAI-compatible provider that discovers its models, followed
	/// by `extra` lines.
	fn gateway<'a>(extra: &[&'a str]) -> Vec<&'a str> {
		let mut lines = vec![
			"[providers.gw]",
			"baseUrl='http://127.0.0.1:9/v1'",
			"auth='none'",
			"[providers.gw.discovery]",
			"type='openai-models-list'",
		];
		lines.extend_from_slice(extra);
		lines
	}

	fn policy_of(
		catalog: &omp_catalog::Catalog,
		id: &omp_catalog::WirePolicyId,
	) -> omp_catalog::WirePolicy {
		catalog
			.wire_policy(id)
			.expect("every referenced wire policy is interned")
			.clone()
	}

	fn model_developer_role(catalog: &omp_catalog::Catalog, key: &str) -> Option<bool> {
		let model = catalog
			.models()
			.iter()
			.find(|model| model.key.as_str() == key)
			.expect("model");
		policy_of(catalog, &model.wire_policy)
			.role
			.supports_developer_role
	}

	/// The developer-role flag of a provider's own policy and of the discovery
	/// defaults every row discovered for it inherits.
	fn provider_developer_role(catalog: &omp_catalog::Catalog, provider: &str) -> [Option<bool>; 2] {
		let definition = catalog
			.provider(ProviderId::from_ref(provider))
			.expect("provider");
		let defaults = catalog
			.discovery_defaults(ProviderId::from_ref(provider))
			.expect("discovery defaults");
		[
			policy_of(catalog, &definition.wire_policy)
				.role
				.supports_developer_role,
			policy_of(catalog, &defaults.wire_policy)
				.role
				.supports_developer_role,
		]
	}

	/// Without `compat` a configured OpenAI-compatible provider inherits the
	/// template's `developer` role; this is the behavior `compat` exists to
	/// change.
	#[test]
	fn configured_provider_inherits_the_developer_role_without_compat() {
		let catalog =
			materialized(&gateway(&["[providers.gw.models.fast]", "api='openai-completions'"]));
		assert_ne!(model_developer_role(&catalog, "gw/fast"), Some(false));
	}

	/// Provider-level `compat` reaches the provider record, its discovery
	/// defaults (which every discovered row inherits) and its declared models.
	#[test]
	fn provider_compat_sets_the_wire_policy_of_models_and_discovered_rows() {
		let catalog = materialized(&gateway(&[
			"[providers.gw.compat]",
			"supportsDeveloperRole=false",
			"[providers.gw.models.fast]",
			"api='openai-completions'",
		]));
		assert_eq!(model_developer_role(&catalog, "gw/fast"), Some(false));
		assert_eq!(
			provider_developer_role(&catalog, "gw"),
			[Some(false), Some(false)],
			"the provider record and the defaults a discovered row inherits"
		);
	}

	/// A model's own `compat` is applied on top of the provider's.
	#[test]
	fn model_compat_is_applied_on_top_of_provider_compat() {
		let catalog = materialized(&gateway(&[
			"[providers.gw.compat]",
			"supportsDeveloperRole=false",
			"[providers.gw.models.plain]",
			"api='openai-completions'",
			"[providers.gw.models.special]",
			"api='openai-completions'",
			"[providers.gw.models.special.compat]",
			"supportsDeveloperRole=true",
		]));
		assert_eq!(model_developer_role(&catalog, "gw/plain"), Some(false));
		assert_eq!(model_developer_role(&catalog, "gw/special"), Some(true));
	}

	/// `compat` on a `modelOverrides` entry reaches the row discovery produces
	/// for that model, through the override's patch.
	#[test]
	fn model_override_compat_applies_to_the_overridden_row() {
		let catalog = materialized(&gateway(&[
			"[providers.gw.modelOverrides.\"vendor/x\"]",
			"supportsStreaming=true",
			"[providers.gw.modelOverrides.\"vendor/x\".compat]",
			"supportsDeveloperRole=false",
		]));
		assert_eq!(model_developer_role(&catalog, "gw/vendor/x"), Some(false));
	}

	/// v1 imports copy v1-only keys into `compat`. A refusal would stop the
	/// whole catalog from composing, so keys this build does not understand are
	/// skipped and the understood ones still apply.
	#[test]
	fn compat_keys_this_build_does_not_understand_are_skipped_not_fatal() {
		let catalog = materialized(&gateway(&[
			"[providers.gw.compat]",
			"supportsStore=true",
			"notARealKey='x'",
			"supportsDeveloperRole=false",
			"[providers.gw.models.fast]",
			"api='openai-completions'",
		]));
		assert_eq!(model_developer_role(&catalog, "gw/fast"), Some(false));
	}

	/// Provider-level `compat` on a bundled provider covers every bundled model
	/// of that provider and the defaults its discovered rows inherit, and
	/// nothing else.
	#[test]
	fn compat_on_a_bundled_provider_patches_only_its_models() {
		let embedded = omp_catalog::Catalog::embedded();
		let first_of = |provider: &str| {
			embedded
				.models()
				.iter()
				.find(|model| {
					model.routes.iter().any(|route| {
						embedded
							.route(route)
							.is_some_and(|route| route.provider.as_str() == provider)
					})
				})
				.expect("bundled model")
				.key
				.clone()
		};
		let inside = first_of("openai");
		let outside = first_of("anthropic");
		let flipped = !model_developer_role(embedded, inside.as_str()).unwrap_or(false);
		let setting = format!("supportsDeveloperRole={flipped}");
		let catalog = materialized(&["[providers.openai.compat]", &setting]);
		assert_eq!(model_developer_role(&catalog, inside.as_str()), Some(flipped));
		assert_eq!(
			model_developer_role(&catalog, outside.as_str()),
			model_developer_role(embedded, outside.as_str()),
			"another provider's models are untouched"
		);
		assert_eq!(provider_developer_role(&catalog, "openai"), [Some(flipped), Some(flipped)]);
	}
}
