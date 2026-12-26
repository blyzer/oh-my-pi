//! Runtime-backed inference retry, fallback, sampling, admission, and timeout
//! settings.

#![allow(missing_docs, reason = "strum IntoStaticStr emits undocumented inherent methods")]

use std::{collections::BTreeMap, sync, sync::LazyLock, time::Duration};

use omp_catalog::{
	ModelKey, ProviderId,
	settings::{CacheRetentionSetting, FallbackChains},
};
use omp_con::{Ctx, Kv, Value};
use omp_core::Str;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use strum::{Display, EnumString, IntoStaticStr, VariantNames};

use crate::{
	Call,
	call::{
		CacheLimit, CacheRetention, CacheScopeLevel, CacheTtlLiteral, ChatRequest, OperationCall,
		Setting, TextVerbosity,
	},
	layer::retry::RetryBackoff,
	receipt::ExecutionBudget,
};

/// Behavior after a fallback route succeeds.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Display,
	EnumString,
	Eq,
	IntoStaticStr,
	PartialEq,
	Serialize,
	VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive, const_into_str)]
pub enum FallbackRevertPolicy {
	/// Retry the primary after its suppression window expires.
	#[default]
	CooldownExpiry,
	/// Keep the fallback until the caller explicitly changes selection.
	Never,
}

/// Policy when every metered account is inside the configured usage reserve.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Display,
	EnumString,
	Eq,
	IntoStaticStr,
	PartialEq,
	Serialize,
	VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive, const_into_str)]
pub enum UsageReservePolicy {
	/// Interactive callers confirm; unattended callers use fallback.
	#[default]
	Confirm,
	/// Automatically use an eligible fallback.
	Auto,
	/// Refuse to spend the reserve and do not fall back.
	FailClosed,
}

/// Replay-safe retry and explicitly authorized fallback policy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RetrySettings {
	/// Enables transport and model fallback recovery.
	pub enabled:              bool,
	/// Maximum retries after the first attempt.
	pub max_retries:          u32,
	/// First exponential retry ceiling in milliseconds.
	pub base_delay_ms:        u64,
	/// Largest accepted retry delay in milliseconds; `0` disables the cap.
	pub max_delay_ms:         u64,
	/// Enables model fallback candidates.
	pub model_fallback:       bool,
	/// Enables quota-aware preflight fallback.
	pub usage_aware_fallback: bool,
	/// Remaining quota percentage held in reserve.
	pub usage_reserve_pct:    u8,
	/// Action when every account is inside the reserve.
	pub usage_reserve_policy: UsageReservePolicy,
	/// Exact model/provider fallback chains.
	pub fallback_chains:      FallbackChains,
	/// Primary reversion behavior after fallback.
	pub fallback_revert:      FallbackRevertPolicy,
	/// Enables the explicit Anthropic server-side safety fallback header.
	pub server_side_fallback: bool,
}

impl Default for RetrySettings {
	fn default() -> Self {
		Self {
			enabled:              true,
			max_retries:          10,
			base_delay_ms:        500,
			max_delay_ms:         300_000,
			model_fallback:       true,
			usage_aware_fallback: false,
			usage_reserve_pct:    10,
			usage_reserve_policy: UsageReservePolicy::Confirm,
			fallback_chains:      BTreeMap::new(),
			fallback_revert:      FallbackRevertPolicy::CooldownExpiry,
			server_side_fallback: false,
		}
	}
}

static ACTIVE_FALLBACKS: LazyLock<Mutex<BTreeMap<ModelKey, ModelKey>>> =
	LazyLock::new(Default::default);

pub(crate) fn record_fallback(primary: &ModelKey<str>, fallback: &ModelKey<str>) {
	ACTIVE_FALLBACKS
		.lock()
		.insert(primary.to_owned(), fallback.to_owned());
}

pub(crate) fn active_fallback(primary: &ModelKey<str>) -> Option<ModelKey> {
	ACTIVE_FALLBACKS.lock().get(primary).cloned()
}

impl RetrySettings {
	/// Returns the total attempt bound installed on calls that retain defaults.
	pub const fn max_attempts(&self) -> u32 {
		if self.enabled {
			self.max_retries.saturating_add(1)
		} else {
			1
		}
	}

	/// Returns the retry middleware policy.
	pub const fn backoff(&self) -> RetryBackoff {
		RetryBackoff {
			base:    Duration::from_millis(self.base_delay_ms),
			maximum: Duration::from_millis(self.max_delay_ms),
		}
	}

	/// Applies retry defaults without weakening tighter caller limits.
	pub fn apply_budget(&self, budget: &mut ExecutionBudget) {
		let configured = self.max_attempts();
		budget.max_attempts = if budget.max_attempts == ExecutionBudget::default().max_attempts {
			configured
		} else {
			budget.max_attempts.min(configured).max(1)
		};
	}

	/// Resolves the configured chain for an exact model, then its provider
	/// wildcard.
	pub fn fallback_selectors<'a>(
		&'a self,
		model: &ModelKey<str>,
		provider: Option<&ProviderId<str>>,
	) -> impl Iterator<Item = &'a Str> + 'a {
		let exact = self
			.fallback_chains
			.get(model.as_str())
			.into_iter()
			.flatten();
		let wildcard = provider
			.and_then(|provider| {
				self
					.fallback_chains
					.get(&Str::from(format!("{provider}/*")))
			})
			.into_iter()
			.flatten();
		exact.chain(wildcard)
	}

	/// Expands the configured chain and then the chain owned by its last
	/// reachable fallback.
	///
	/// The walk is bounded by the caller's remaining attempt budget and keeps
	/// the first occurrence of each model. This makes a fallback that is itself
	/// a chain key reachable without allowing cyclic chains to grow forever.
	pub fn fallback_walk(
		&self,
		primary: &ModelKey<str>,
		primary_provider: Option<&ProviderId<str>>,
		max_fallbacks: usize,
		mut provider_for: impl FnMut(&ModelKey<str>) -> Option<ProviderId>,
	) -> Vec<ModelKey> {
		let mut selected = Vec::new();
		let mut current = primary.to_owned();
		let mut provider = primary_provider.map(ToOwned::to_owned);
		while selected.len() < max_fallbacks {
			let remaining = max_fallbacks - selected.len();
			let next = self
				.fallback_selectors(&current, provider.as_deref())
				.map(|selector| ModelKey::from(selector.clone()))
				.filter(|candidate| candidate != primary && !selected.contains(candidate))
				.filter_map(|candidate| provider_for(&candidate).map(|provider| (candidate, provider)))
				.take(remaining)
				.collect::<Vec<_>>();
			let Some((last, last_provider)) = next.last().cloned() else {
				break;
			};
			selected.extend(next.into_iter().map(|(candidate, _)| candidate));
			current = last;
			provider = Some(last_provider);
		}
		selected
	}
}

impl RetrySettings {
	/// Projects retry and fallback policy from the control plane.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			enabled:              AI_RETRY_ENABLED.get(ctx),
			max_retries:          AI_RETRY_MAX_RETRIES.get(ctx),
			base_delay_ms:        u64::from(AI_RETRY_BASE_DELAY_MS.get(ctx)),
			max_delay_ms:         u64::from(AI_RETRY_MAX_DELAY_MS.get(ctx)),
			model_fallback:       AI_RETRY_MODEL_FALLBACK.get(ctx),
			usage_aware_fallback: AI_RETRY_USAGE_AWARE_FALLBACK.get(ctx),
			usage_reserve_pct:    AI_RETRY_USAGE_RESERVE_PCT.get(ctx),
			usage_reserve_policy: AI_RETRY_USAGE_RESERVE_POLICY.get(ctx),
			fallback_chains:      deserialize_table(AI_RETRY_FALLBACK_CHAINS.get(ctx)),
			fallback_revert:      AI_RETRY_FALLBACK_REVERT.get(ctx),
			server_side_fallback: AI_RETRY_SERVER_SIDE_FALLBACK.get(ctx),
		}
	}

	/// Reports whether all cross-variable retry invariants hold.
	#[must_use]
	pub fn validate(&self) -> bool {
		let chains_valid = self.fallback_chains.iter().all(|(key, values)| {
			!key.is_empty()
				&& !values.is_empty()
				&& values.iter().enumerate().all(|(index, value)| {
					!value.is_empty() && values[..index].iter().all(|prior| prior != value)
				})
		});
		self.max_retries <= 100
			&& (self.max_delay_ms == 0 || self.base_delay_ms <= self.max_delay_ms)
			&& self.max_delay_ms <= 3_600_000
			&& self.usage_reserve_pct <= 100
			&& chains_valid
	}
}

/// Defaults for chat sampling and output shaping.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct SamplingSettings {
	/// Temperature; negative preserves the provider default.
	pub temperature:        f32,
	/// Nucleus cutoff; negative preserves the provider default.
	pub top_p:              f32,
	/// Top-k bound; negative preserves the provider default.
	pub top_k:              i32,
	/// Minimum probability cutoff; negative preserves the provider default.
	pub min_p:              f32,
	/// Presence penalty; negative preserves the provider default.
	pub presence_penalty:   f32,
	/// Frequency penalty; negative preserves the provider default.
	pub frequency_penalty:  f32,
	/// Repetition penalty; negative preserves the provider default.
	pub repetition_penalty: f32,
	/// Default response verbosity.
	pub verbosity:          TextVerbositySetting,
}

impl Default for SamplingSettings {
	fn default() -> Self {
		Self {
			temperature:        -1.0,
			top_p:              -1.0,
			top_k:              -1,
			min_p:              -1.0,
			presence_penalty:   -1.0,
			frequency_penalty:  -1.0,
			repetition_penalty: -1.0,
			verbosity:          TextVerbositySetting::Medium,
		}
	}
}

/// Configured default response verbosity.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Display,
	EnumString,
	Eq,
	IntoStaticStr,
	PartialEq,
	Serialize,
	VariantNames,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", ascii_case_insensitive, const_into_str)]
pub enum TextVerbositySetting {
	/// Concise output.
	Low,
	/// Balanced output.
	#[default]
	Medium,
	/// Detailed output.
	High,
}

/// Session value of prompt-cache retention (ADR 0084 R1).
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Display,
	EnumString,
	Eq,
	IntoStaticStr,
	PartialEq,
	Serialize,
	VariantNames,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", ascii_case_insensitive, const_into_str)]
pub enum CacheRetentionSessionSetting {
	/// Use the model, provider or global value.
	#[default]
	Inherit,
	/// Preserve request intent and catalog defaults.
	Auto,
	/// Disable prompt caching.
	None,
	/// Request short retention.
	Short,
	/// Request long retention.
	Long,
}

impl CacheRetentionSessionSetting {
	/// The value this session sets, or `None` for [`Self::Inherit`].
	#[must_use]
	pub const fn value(self) -> Option<CacheRetentionSetting> {
		match self {
			Self::Inherit => None,
			Self::Auto => Some(CacheRetentionSetting::Auto),
			Self::None => Some(CacheRetentionSetting::None),
			Self::Short => Some(CacheRetentionSetting::Short),
			Self::Long => Some(CacheRetentionSetting::Long),
		}
	}
}

omp_con::con_enum!(FallbackRevertPolicy);
omp_con::con_enum!(UsageReservePolicy);
omp_con::con_enum!(TextVerbositySetting);
omp_con::con_enum!(CacheRetentionSessionSetting);

/// A provider or model key's prompt-cache value (ADR 0084 R1, R3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheScopedValue {
	/// `auto`, `none`, `short` or `long`.
	Setting(CacheRetentionSetting),
	/// A TTL literal.
	Literal(CacheTtlLiteral),
}

impl CacheScopedValue {
	/// Parses a setting value: a TTL literal, or `auto`, `none`, `short` or
	/// `long`.
	#[must_use]
	pub fn parse(value: &str) -> Option<Self> {
		CacheTtlLiteral::parse(value)
			.map(Self::Literal)
			.or_else(|| value.parse().ok().map(Self::Setting))
	}
}

/// Route identity the pass after routing looks provider and model keys up by.
#[derive(Clone, Copy, Debug)]
pub struct CacheRoute<'a> {
	/// Selected provider; its `provider/*` key applies.
	pub provider: &'a ProviderId<str>,
	/// Selected model; its exact key applies.
	pub model:    Option<&'a ModelKey<str>>,
}

/// Prompt-cache retention scopes (ADR 0084 R1).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheScopeSettings {
	/// Values keyed by `provider/model-id` (model) or `provider/*` (provider).
	pub scoped:  BTreeMap<Str, CacheScopedValue>,
	/// Session value. Only the pass before routing reads it; the pass after
	/// routing takes it from the request's
	/// [`CacheScope`](crate::call::CacheScope).
	pub session: CacheRetentionSessionSetting,
	/// Retention ceilings keyed by `*`, `provider/*` or `provider/model-id`
	/// (ADR 0084 R5). Only the pass after routing reads them.
	pub ceiling: BTreeMap<Str, CacheLimit>,
}

impl CacheScopeSettings {
	/// Projects the scoped and session values from the control plane.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			scoped:  try_deserialize_table::<BTreeMap<Str, Str>>(AI_CACHE_RETENTION_SCOPED.get(ctx))
				.unwrap_or_default()
				.into_iter()
				.filter_map(|(key, value)| Some((key, CacheScopedValue::parse(&value)?)))
				.collect(),
			session: AI_CACHE_RETENTION_SESSION.get(ctx),
			ceiling: try_deserialize_table::<BTreeMap<Str, Str>>(AI_CACHE_RETENTION_CEILING.get(ctx))
				.unwrap_or_default()
				.into_iter()
				.filter_map(|(key, value)| Some((key, parse_cache_ceiling(&value)?)))
				.collect(),
		}
	}

	/// The ceiling on `route`: the most restrictive of the `*` entry, the
	/// route's `provider/*` entry and its exact model entry (ADR 0084 R5).
	/// Without a route only `*` matches; without a matching entry nothing is
	/// limited.
	fn ceiling_for(&self, route: Option<CacheRoute<'_>>) -> CacheLimit {
		let provider = route.map(|route| format!("{}/*", route.provider.as_str()));
		let model = route.and_then(|route| route.model);
		[Some("*"), provider.as_deref(), model.map(|model| model.as_str())]
			.into_iter()
			.flatten()
			.filter_map(|key| self.ceiling.get(key).copied())
			.min()
			.unwrap_or(CacheLimit::Unlimited)
	}

	/// The model key's value, else the provider key's: an exact model key beats
	/// `provider/*`.
	fn route_value(&self, route: CacheRoute<'_>) -> Option<(CacheScopeLevel, CacheScopedValue)> {
		route
			.model
			.and_then(|model| self.scoped.get(model.as_str()))
			.map(|value| (CacheScopeLevel::Model, *value))
			.or_else(|| {
				self
					.scoped
					.get(format!("{}/*", route.provider.as_str()).as_str())
					.map(|value| (CacheScopeLevel::Provider, *value))
			})
	}
}

/// Which settings pass applies prompt-cache values (ADR 0084 R1).
#[derive(Clone, Copy, Debug)]
enum CachePass<'a> {
	/// Before routing: the live session and global values only.
	BeforeRouting,
	/// After routing: the session value carried on the request, then the model,
	/// provider and global values of the snapshot.
	AfterRouting(Option<CacheRoute<'a>>),
}

impl SamplingSettings {
	/// Installs defaults on a chat request while preserving every
	/// caller-explicit value.
	pub fn apply(
		&self,
		request: &mut ChatRequest,
		top_k: bool,
		penalties: bool,
		extended: bool,
		verbosity: bool,
	) {
		request.sampling.temperature = request
			.sampling
			.temperature
			.or_else(|| nonnegative(self.temperature));
		request.sampling.top_p = request.sampling.top_p.or_else(|| nonnegative(self.top_p));
		if top_k {
			request.sampling.top_k = request
				.sampling
				.top_k
				.or_else(|| u32::try_from(self.top_k).ok());
		}
		if extended {
			request.sampling.min_p = request.sampling.min_p.or_else(|| nonnegative(self.min_p));
			request.sampling.repetition_penalty = request
				.sampling
				.repetition_penalty
				.or_else(|| nonnegative(self.repetition_penalty));
		}
		if penalties {
			request.sampling.presence_penalty = request
				.sampling
				.presence_penalty
				.or_else(|| nonnegative(self.presence_penalty));
			request.sampling.frequency_penalty = request
				.sampling
				.frequency_penalty
				.or_else(|| nonnegative(self.frequency_penalty));
		}
		if verbosity && matches!(request.verbosity, Setting::Unset) {
			request.verbosity = Setting::Prefer(match self.verbosity {
				TextVerbositySetting::Low => TextVerbosity::Low,
				TextVerbositySetting::Medium => TextVerbosity::Medium,
				TextVerbositySetting::High => TextVerbosity::High,
			});
		}
	}
}

impl SamplingSettings {
	/// Projects sampling defaults from the control plane.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			temperature:        AI_SAMPLING_TEMPERATURE.get(ctx),
			top_p:              AI_SAMPLING_TOP_P.get(ctx),
			top_k:              AI_SAMPLING_TOP_K.get(ctx),
			min_p:              AI_SAMPLING_MIN_P.get(ctx),
			presence_penalty:   AI_SAMPLING_PRESENCE_PENALTY.get(ctx),
			frequency_penalty:  AI_SAMPLING_FREQUENCY_PENALTY.get(ctx),
			repetition_penalty: AI_SAMPLING_REPETITION_PENALTY.get(ctx),
			verbosity:          AI_SAMPLING_VERBOSITY.get(ctx),
		}
	}

	/// Reports whether all cross-variable sampling invariants hold.
	#[must_use]
	pub fn validate(&self) -> bool {
		let probability = |value: f32| value == -1.0 || (0.0..=1.0).contains(&value);
		let finite =
			[self.temperature, self.presence_penalty, self.frequency_penalty, self.repetition_penalty]
				.into_iter()
				.all(f32::is_finite);
		finite
			&& self.temperature >= -1.0
			&& probability(self.top_p)
			&& probability(self.min_p)
			&& self.top_k >= -1
	}
}

/// Provider admission and request timeout policy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ProviderRuntimeSettings {
	/// Maximum concurrent requests keyed by provider id; absent or zero is
	/// unlimited.
	pub max_in_flight:            BTreeMap<Str, usize>,
	/// Maximum queued callers per provider before backpressure fails fast.
	pub max_queued:               usize,
	/// Per-transport-attempt timeout in seconds.
	pub timeout_seconds:          u64,
	/// Overall logical-call timeout in seconds; zero leaves caller deadlines
	/// authoritative.
	pub call_timeout_seconds:     u64,
	/// Bedrock guardrail policy keyed by provider id.
	pub bedrock_guardrails:       BTreeMap<Str, crate::codec::bedrock::BedrockGuardrail>,
	/// Bedrock invocation-log attribution tags keyed by provider id.
	pub bedrock_request_metadata: BTreeMap<Str, BTreeMap<Str, Str>>,
}

impl Default for ProviderRuntimeSettings {
	fn default() -> Self {
		Self {
			max_in_flight:            BTreeMap::new(),
			max_queued:               64,
			timeout_seconds:          300,
			call_timeout_seconds:     0,
			bedrock_guardrails:       BTreeMap::new(),
			bedrock_request_metadata: BTreeMap::new(),
		}
	}
}

impl ProviderRuntimeSettings {
	/// Resolves a provider concurrency limit; zero and absent entries are
	/// unlimited.
	pub fn in_flight_limit(&self, provider: &ProviderId<str>) -> Option<usize> {
		self
			.max_in_flight
			.get(provider.as_str())
			.copied()
			.filter(|limit| *limit > 0)
	}

	/// Applies the configured logical timeout without weakening a tighter caller
	/// timeout.
	pub fn apply_budget(&self, budget: &mut ExecutionBudget) {
		if self.call_timeout_seconds == 0 {
			return;
		}
		let configured = Duration::from_secs(self.call_timeout_seconds);
		budget.max_elapsed = Some(
			budget
				.max_elapsed
				.map_or(configured, |current| current.min(configured)),
		);
	}
}

impl ProviderRuntimeSettings {
	/// Projects provider admission and timeout policy from the control plane.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			max_in_flight:            deserialize_table(AI_PROVIDER_MAX_IN_FLIGHT.get(ctx)),
			max_queued:               AI_PROVIDER_MAX_QUEUED.get(ctx) as usize,
			timeout_seconds:          u64::from(AI_PROVIDER_TIMEOUT_SECONDS.get(ctx)),
			call_timeout_seconds:     u64::from(AI_PROVIDER_CALL_TIMEOUT_SECONDS.get(ctx)),
			bedrock_guardrails:       deserialize_table(AI_PROVIDER_BEDROCK_GUARDRAILS.get(ctx)),
			bedrock_request_metadata: deserialize_table(AI_PROVIDER_BEDROCK_REQUEST_METADATA.get(ctx)),
		}
	}

	/// Reports whether all cross-variable provider runtime invariants hold.
	#[must_use]
	pub fn validate(&self) -> bool {
		self.max_queued <= 100_000
			&& self.timeout_seconds > 0
			&& self.timeout_seconds <= 3_600
			&& self.call_timeout_seconds <= 86_400
			&& self
				.max_in_flight
				.iter()
				.all(|(provider, limit)| !provider.is_empty() && *limit <= 100_000)
			&& self.bedrock_guardrails.iter().all(|(provider, guardrail)| {
				!provider.trim().is_empty()
					&& !guardrail.identifier.trim().is_empty()
					&& !guardrail.version.trim().is_empty()
			}) && self
			.bedrock_request_metadata
			.keys()
			.all(|provider| !provider.trim().is_empty())
	}
}

/// Immutable projection installed into constructed inference services.
#[derive(Clone, Debug, Default)]
pub struct InferenceSettings {
	/// Retry and fallback policy.
	pub retry:                     RetrySettings,
	/// Chat sampling defaults.
	pub sampling:                  SamplingSettings,
	/// Provider admission and timeout policy.
	pub providers:                 ProviderRuntimeSettings,
	/// Catalog/model policy.
	pub model:                     omp_catalog::settings::ModelSettings,
	/// Whether context-overflow plans may promote to a larger compatible model.
	pub context_promotion_enabled: bool,
	/// Prompt-cache retention scopes.
	pub cache:                     CacheScopeSettings,
}

impl InferenceSettings {
	/// Projects the complete inference policy from the control plane.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			retry:                     RetrySettings::from_con(ctx),
			sampling:                  SamplingSettings::from_con(ctx),
			providers:                 ProviderRuntimeSettings::from_con(ctx),
			model:                     omp_catalog::settings::ModelSettings::from_con(ctx),
			context_promotion_enabled: crate::settings::AI_CONTEXT_PROMOTION_ENABLED.get(ctx),
			cache:                     CacheScopeSettings::from_con(ctx),
		}
	}

	/// Applies budget projections before side-effect-free planning.
	pub fn apply_planning_call(&self, call: &mut Call) {
		self.retry.apply_budget(&mut call.budget);
		self.providers.apply_budget(&mut call.budget);
	}

	/// Applies live control-plane defaults to one chat request before routing,
	/// preserving every caller-explicit semantic intent.
	///
	/// `tier_family` and `codec` are compiled catalog facts: the model record's
	/// `service-tier-family` and the route's wire codec. Passing
	/// [`ProviderFamily::Other`] and `None` applies only route-independent
	/// settings; callers that know the codec pass both so codec-specific
	/// controls and service-tier policy are projected without provider- or
	/// model-name branching.
	///
	/// Prompt-cache retention comes from the session value of these settings,
	/// else the global one, and the request records which (ADR 0084 R1).
	/// Provider and model keys apply only after routing
	/// ([`Self::apply_routed_chat_request`]).
	pub fn apply_chat_request(
		&self,
		chat: &mut ChatRequest,
		tier_family: omp_catalog::ProviderFamily,
		codec: Option<&str>,
	) {
		self.apply_chat(chat, tier_family, codec, CachePass::BeforeRouting);
	}

	/// Applies the snapshot's defaults to one chat request after routing, as
	/// [`Self::apply_chat_request`] does before it.
	///
	/// Prompt-cache retention resolves again unless it is caller intent: the
	/// session value the request carries from the pass before routing, then the
	/// `route`'s model key, its provider key and the global value (ADR 0084 R1).
	/// These values change only the TTL class or the limit, never the route.
	pub fn apply_routed_chat_request(
		&self,
		chat: &mut ChatRequest,
		tier_family: omp_catalog::ProviderFamily,
		codec: Option<&str>,
		route: Option<CacheRoute<'_>>,
	) {
		self.apply_chat(chat, tier_family, codec, CachePass::AfterRouting(route));
	}

	fn apply_chat(
		&self,
		chat: &mut ChatRequest,
		tier_family: omp_catalog::ProviderFamily,
		codec: Option<&str>,
		pass: CachePass<'_>,
	) {
		let openai_chat = codec == Some("openai-chat");
		let openai_responses = codec == Some("openai-responses");
		let top_k = openai_chat || matches!(codec, Some("anthropic" | "gemini" | "ollama" | "devin"));
		let penalties = openai_chat || openai_responses;
		self
			.sampling
			.apply(chat, top_k, penalties, openai_chat, openai_responses);
		self.apply_cache(chat, codec, pass);
		if matches!(chat.service_tier, Setting::Unset)
			&& let Some(tier) =
				self
					.model
					.service_tier(tier_family, omp_catalog::TierAudience::Session, None)
		{
			chat.service_tier = Setting::Prefer(tier);
		}
	}

	/// Applies request-level projections after the immutable plan is selected.
	pub fn apply_call(&self, call: &mut Call) {
		let execution = call.execution.as_ref();
		let tier_family = execution
			.and_then(|execution| execution.policy_model.as_deref())
			.map(|model| model.service_tier_family)
			.unwrap_or_default();
		let codec = execution.map(|execution| execution.codec.as_str());
		let route = execution.map(|execution| CacheRoute {
			provider: &execution.provider,
			model:    execution.model.as_deref(),
		});
		if let OperationCall::Chat(chat) = &mut call.operation {
			self.apply_routed_chat_request(sync::Arc::make_mut(chat), tier_family, codec, route);
		}
	}

	/// Resolves prompt-cache retention and limit (ADR 0084 R1, R2, R3, R5).
	///
	/// Order, highest first: caller intent, the session value unless `inherit`,
	/// the model key, the provider key, `ai_cache_retention`, then `auto`. The
	/// session and global values the pass before routing read ride the request
	/// to the pass after routing; the model and provider keys come from this
	/// snapshot. A
	/// resolved `none` is a limit, not a retention request, so it adds no
	/// routing requirement.
	///
	/// The limit is the lower of that off switch and the route's ceiling (ADR
	/// 0084 R5), which only the pass after routing reads, from this snapshot.
	/// It applies outside the `Unset` guard, so caller intent cannot bypass it,
	/// and it leaves the retention value alone: the codec enforces the limit
	/// and records what it changed. A limit the caller set is never raised.
	fn apply_cache(&self, chat: &mut ChatRequest, codec: Option<&str>, pass: CachePass<'_>) {
		let (route, ceiling) = match pass {
			CachePass::BeforeRouting => {
				chat.cache_scope.session = self.cache.session.value();
				chat.cache_scope.global = Some(self.model.cache_retention);
				(None, CacheLimit::Unlimited)
			},
			CachePass::AfterRouting(route) => (route, self.cache.ceiling_for(route)),
		};
		let global = chat
			.cache_scope
			.global
			.unwrap_or(self.model.cache_retention);
		let (level, value) = chat
			.cache_scope
			.session
			.map(|session| (CacheScopeLevel::Session, CacheScopedValue::Setting(session)))
			.or_else(|| route.and_then(|route| self.cache.route_value(route)))
			.unwrap_or((CacheScopeLevel::Global, CacheScopedValue::Setting(global)));
		if let Some(caller) = chat.cache_scope.lowered_from.take() {
			chat.cache_limit = caller;
		}
		let limit = if value == CacheScopedValue::Setting(CacheRetentionSetting::None) {
			CacheLimit::Off
		} else {
			ceiling
		};
		if limit < chat.cache_limit {
			chat.cache_scope.lowered_from = Some(chat.cache_limit);
			chat.cache_limit = limit;
		}
		if chat.cache_scope.source.is_none() && !matches!(chat.cache_retention, Setting::Unset) {
			return;
		}
		chat.cache_retention = match value {
			CacheScopedValue::Setting(CacheRetentionSetting::Auto)
				if matches!(codec, Some("anthropic" | "bedrock-converse")) =>
			{
				Setting::Prefer(CacheRetention::Short)
			},
			CacheScopedValue::Setting(CacheRetentionSetting::Auto | CacheRetentionSetting::None) => {
				Setting::Unset
			},
			CacheScopedValue::Setting(CacheRetentionSetting::Short) => {
				Setting::Prefer(CacheRetention::Short)
			},
			CacheScopedValue::Setting(CacheRetentionSetting::Long) => {
				Setting::Prefer(CacheRetention::Long)
			},
			CacheScopedValue::Literal(literal) => Setting::Prefer(literal.class()),
		};
		chat.cache_scope.source = Some(level);
		chat.cache_scope.ttl = match value {
			CacheScopedValue::Literal(literal) => Some(literal),
			CacheScopedValue::Setting(_) => None,
		};
	}
}

fn nonnegative(value: f32) -> Option<f32> {
	(value >= 0.0).then_some(value)
}

fn json_to_con(value: serde_json::Value) -> Option<Value> {
	match value {
		serde_json::Value::Null => None,
		serde_json::Value::Bool(value) => Some(Value::Bool(value)),
		serde_json::Value::Number(value) => value
			.as_i64()
			.map(Value::Int)
			.or_else(|| value.as_f64().map(Value::Float)),
		serde_json::Value::String(value) => Some(Value::Str(Str::from(value))),
		serde_json::Value::Array(values) => values
			.into_iter()
			.map(json_to_con)
			.collect::<Option<Vec<_>>>()
			.map(Value::List),
		serde_json::Value::Object(values) => values
			.into_iter()
			.map(|(key, value)| Some((Str::from(key), json_to_con(value)?)))
			.collect::<Option<Vec<_>>>()
			.map(|values| Value::Kv(Kv(values))),
	}
}

fn con_to_json(value: Value) -> serde_json::Value {
	match value {
		Value::Bool(value) => serde_json::Value::Bool(value),
		Value::Int(value) => serde_json::Value::Number(value.into()),
		Value::Float(value) => serde_json::Number::from_f64(value)
			.map_or(serde_json::Value::Null, serde_json::Value::Number),
		Value::Str(value) | Value::Enum(value) => serde_json::Value::String(value.into()),
		Value::Duration(value) => serde_json::Value::String(value.to_string()),
		Value::List(values) => {
			serde_json::Value::Array(values.into_iter().map(con_to_json).collect())
		},
		Value::Kv(values) => serde_json::Value::Object(
			values
				.0
				.into_iter()
				.map(|(key, value)| (key.into(), con_to_json(value)))
				.collect(),
		),
	}
}

fn serialize_table<T: Serialize>(value: &T) -> Kv {
	match json_to_con(serde_json::to_value(value).expect("settings table serializes")) {
		Some(Value::Kv(value)) => value,
		_ => panic!("settings table must serialize as an object"),
	}
}

fn try_deserialize_table<T: DeserializeOwned>(value: Kv) -> Option<T> {
	serde_json::from_value(con_to_json(Value::Kv(value))).ok()
}

fn deserialize_table<T: DeserializeOwned>(value: Kv) -> T {
	try_deserialize_table(value).expect("convar table was validated before commit")
}

const fn invalid(reason: &'static str) -> Result<(), Str> {
	Err(Str::new_static(reason))
}

fn validate_retry_chains(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let Some(chains) = try_deserialize_table::<FallbackChains>(value.clone()) else {
		return invalid("fallback chains must map selectors to non-empty selector lists");
	};
	if chains.iter().all(|(key, values)| {
		!key.is_empty()
			&& !values.is_empty()
			&& values.iter().enumerate().all(|(index, value)| {
				!value.is_empty() && values[..index].iter().all(|prior| prior != value)
			})
	}) {
		Ok(())
	} else {
		invalid("fallback chains must map selectors to non-empty unique selector lists")
	}
}

/// Whether `key` is an exact `provider/model-id` key or a `provider/*` key
/// (ADR 0084 R1). Role keys, a bare `*` and any other wildcard are refused.
fn is_cache_scope_key(key: &str) -> bool {
	key.split_once('/').is_some_and(|(provider, model)| {
		!provider.is_empty()
			&& !provider.contains('*')
			&& !model.is_empty()
			&& (model == "*" || !model.contains('*'))
	})
}

fn validate_cache_retention_scoped(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let valid = try_deserialize_table::<BTreeMap<Str, Str>>(value.clone()).is_some_and(|table| {
		table
			.iter()
			.all(|(key, value)| is_cache_scope_key(key) && CacheScopedValue::parse(value).is_some())
	});
	if valid {
		Ok(())
	} else {
		invalid(
			"cache retention keys must be provider/model-id or provider/*, and values auto, none, \
			 short, long, 5m, 30m, in_memory, 1h, 12h or 24h",
		)
	}
}

/// Parses one `ai_cache_retention_ceiling` value (ADR 0084 R5): `none` is
/// [`CacheLimit::Off`], `short` is [`CacheLimit::Short`], and `long`, the
/// highest class, limits nothing.
fn parse_cache_ceiling(value: &str) -> Option<CacheLimit> {
	match value.parse().ok()? {
		CacheRetentionSetting::None => Some(CacheLimit::Off),
		CacheRetentionSetting::Short => Some(CacheLimit::Short),
		CacheRetentionSetting::Long => Some(CacheLimit::Unlimited),
		CacheRetentionSetting::Auto => None,
	}
}

fn validate_cache_retention_ceiling(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let valid = try_deserialize_table::<BTreeMap<Str, Str>>(value.clone()).is_some_and(|table| {
		table.iter().all(|(key, value)| {
			(key.as_str() == "*" || is_cache_scope_key(key)) && parse_cache_ceiling(value).is_some()
		})
	});
	if valid {
		Ok(())
	} else {
		invalid(
			"cache retention ceiling keys must be *, provider/* or provider/model-id, and values \
			 none, short or long",
		)
	}
}

fn validate_max_in_flight(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let Some(limits) = try_deserialize_table::<BTreeMap<Str, usize>>(value.clone()) else {
		return invalid("provider limits must map provider names to integers");
	};
	if limits
		.iter()
		.all(|(provider, limit)| !provider.is_empty() && *limit <= 100_000)
	{
		Ok(())
	} else {
		invalid("provider limits require non-empty names and values at most 100000")
	}
}

fn validate_bedrock_guardrails(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let Some(guardrails) = try_deserialize_table::<
		BTreeMap<Str, crate::codec::bedrock::BedrockGuardrail>,
	>(value.clone()) else {
		return invalid("Bedrock guardrails must be keyed configuration blocks");
	};
	if guardrails.iter().all(|(provider, guardrail)| {
		!provider.trim().is_empty()
			&& !guardrail.identifier.trim().is_empty()
			&& !guardrail.version.trim().is_empty()
	}) {
		Ok(())
	} else {
		invalid("Bedrock guardrails require non-empty provider, identifier, and version")
	}
}

fn validate_bedrock_request_metadata(_: &Ctx, value: &Kv) -> Result<(), Str> {
	let Some(metadata) = try_deserialize_table::<BTreeMap<Str, BTreeMap<Str, Str>>>(value.clone())
	else {
		return invalid("Bedrock request metadata must map provider names to string tag maps");
	};
	if metadata.keys().all(|provider| !provider.trim().is_empty()) {
		Ok(())
	} else {
		invalid("Bedrock request metadata requires non-empty provider names")
	}
}

const fn validate_finite(_: &Ctx, value: &f32) -> Result<(), Str> {
	if value.is_finite() {
		Ok(())
	} else {
		invalid("sampling value must be finite")
	}
}

fn validate_retry_base(ctx: &Ctx, value: &u32) -> Result<(), Str> {
	let maximum = AI_RETRY_MAX_DELAY_MS.get(ctx);
	if maximum == 0 || *value <= maximum {
		Ok(())
	} else {
		invalid("base retry delay must not exceed the maximum retry delay")
	}
}

fn validate_retry_max(ctx: &Ctx, value: &u32) -> Result<(), Str> {
	if *value == 0 || AI_RETRY_BASE_DELAY_MS.get(ctx) <= *value {
		Ok(())
	} else {
		invalid("maximum retry delay must be zero or at least the base retry delay")
	}
}

omp_con::var! {
	/// Maximum stream-watch redirects allowed within one assistant turn.
	pub static AI_STREAM_REDIRECT_CAP = ai_stream_redirect_cap: u32 {
		default: 3,
		min: 0,
		max: 100,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Stream Rules",
			"ui.label": "Stream Redirect Limit",
		},
	};
	/// Enables transport and model fallback recovery.
	pub static AI_RETRY_ENABLED = ai_retry_enabled: bool {
		default: true,
		flags: archive,
		meta: {
			"legacy.path": "retry.enabled",
		},
	};
	/// Maximum retry attempts on API errors
	pub static AI_RETRY_MAX_RETRIES = ai_retry_max_retries: u32 {
		default: 10,
		min: 0,
		max: 100,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Retry Attempts",
			"ui.option.1": "1 retry",
			"ui.option.2": "2 retries",
			"ui.option.3": "3 retries",
			"ui.option.5": "5 retries",
			"ui.option.10": "10 retries",
			"legacy.path": "retry.maxRetries",
		},
	};
	/// First exponential retry ceiling in milliseconds.
	pub static AI_RETRY_BASE_DELAY_MS = ai_retry_base_delay_ms: u32 {
		default: 500,
		min: 0,
		max: 3_600_000,
		validate: validate_retry_base,
		flags: archive,
		meta: {
			"legacy.path": "retry.baseDelayMs",
		},
	};
	/// Maximum wait between retries, in ms. When the provider asks us to wait longer than this and no credential or model fallback succeeds, the request fails fast instead of sleeping (e.g. 3-hour Anthropic rate-limit windows). 0 disables the ceiling — to let the session auto-resume through provider-stated quota resets.
	pub static AI_RETRY_MAX_DELAY_MS = ai_retry_max_delay_ms: u32 {
		default: 300_000,
		min: 0,
		max: 3_600_000,
		validate: validate_retry_max,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Max Retry Delay",
			"ui.unit": "ms",
			"legacy.path": "retry.maxDelayMs",
		},
	};
	/// Allow retry recovery to switch to configured fallback models
	pub static AI_RETRY_MODEL_FALLBACK = ai_retry_model_fallback: bool {
		default: true,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Retry Model Fallback",
			"legacy.path": "retry.modelFallback",
		},
	};
	/// Use reliable coding-plan quota reports to prefer same-provider accounts, then configured fallback models, before a hard usage limit. Ordinary configured API keys are excluded.
	pub static AI_RETRY_USAGE_AWARE_FALLBACK = ai_retry_usage_aware_fallback: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Usage-Aware Fallback",
			"legacy.path": "retry.usageAwareFallback",
		},
	};
	/// Treat a coding-plan model as near its limit below this remaining percentage. Unknown or unmapped usage keeps the primary model.
	pub static AI_RETRY_USAGE_RESERVE_PCT = ai_retry_usage_reserve_pct: u8 {
		default: 10,
		min: 0,
		max: 100,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Reserve Margin",
			"ui.unit": "percent",
			"ui.when": "ai_retry_usage_aware_fallback=true",
			"ui.option.5": "5%",
			"ui.option.5.desc": "Act only when nearly exhausted",
			"ui.option.10": "10%",
			"ui.option.10.desc": "Balanced safety margin",
			"ui.option.15": "15%",
			"ui.option.15.desc": "Conservative",
			"ui.option.20": "20%",
			"ui.option.20.desc": "Early protection",
			"ui.option.25": "25%",
			"ui.option.25.desc": "Very conservative",
			"legacy.path": "retry.usageReservePct",
		},
	};
	/// What to do when every same-provider coding-plan account is inside the reserve margin.
	pub static AI_RETRY_USAGE_RESERVE_POLICY = ai_retry_usage_reserve_policy: UsageReservePolicy {
		default: UsageReservePolicy::Confirm,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Reserve Policy",
			"ui.when": "ai_retry_usage_aware_fallback=true",
			"ui.option.confirm": "Confirm interactively",
			"ui.option.confirm.desc": "Keep interactive sessions on the primary until confirmed; background agents auto-fallback",
			"ui.option.auto": "Auto-fallback",
			"ui.option.auto.desc": "Always select the next eligible configured fallback",
			"ui.option.fail-closed": "Fail closed",
			"ui.option.fail-closed.desc": "Do not spend reserve quota or select a fallback",
			"legacy.path": "retry.usageReservePolicy",
		},
	};
	/// JSON object mapping model roles, model selectors ("provider/model-id"), or provider wildcards ("provider/*") to ordered fallback selectors, e.g. {"default":["openai/gpt-4o-mini"],"google-antigravity/*":["google/*","google-vertex/*"]}. Model-oriented keys apply whenever that model/provider is active, regardless of role; a "provider/*" entry keeps the failing model's id and swaps the provider. An id-prefixed wildcard ("openrouter/google/*") re-prefixes the failing model's bare id (google-antigravity/gemini-x -> openrouter/google/gemini-x) and, used as a key, matches only that provider's ids under the prefix.
	pub static AI_RETRY_FALLBACK_CHAINS = ai_retry_fallback_chains: Kv {
		default: serialize_table(&FallbackChains::new()),
		validate: validate_retry_chains,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Retry Fallback Chains",
			"legacy.path": "retry.fallbackChains",
		},
	};
	/// When to return to the primary model after a fallback
	pub static AI_RETRY_FALLBACK_REVERT = ai_retry_fallback_revert: FallbackRevertPolicy {
		default: FallbackRevertPolicy::CooldownExpiry,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Fallback Revert Policy",
			"ui.option.cooldown-expiry": "Cooldown expiry",
			"ui.option.cooldown-expiry.desc": "Return to the primary model after its suppression window ends",
			"ui.option.never": "Never",
			"ui.option.never.desc": "Stay on the fallback model until manually changed",
			"legacy.path": "retry.fallbackRevertPolicy",
		},
	};
	/// When a Claude Fable 5 / Mythos 5 request is blocked by Anthropic's safety classifier, retry it on Claude Opus 4.8 server-side (Anthropic `server-side-fallback-2026-06-01` beta). Opt-in — leaving this off preserves the pre-fallback behavior for every request.
	pub static AI_RETRY_SERVER_SIDE_FALLBACK = ai_retry_server_side_fallback: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Retry & Fallback",
			"ui.label": "Anthropic Server-Side Fallback (Fable 5)",
			"legacy.path": "providers.anthropic.serverSideFallback",
		},
	};
	/// Sampling temperature (0 = deterministic, 1 = creative, -1 = provider default)
	pub static AI_SAMPLING_TEMPERATURE = ai_sampling_temperature: f32 {
		default: -1.0,
		min: -1.0,
		validate: validate_finite,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Temperature",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.0": "0",
			"ui.option.0.desc": "Deterministic",
			"ui.option.0.2": "0.2",
			"ui.option.0.2.desc": "Focused",
			"ui.option.0.5": "0.5",
			"ui.option.0.5.desc": "Balanced",
			"ui.option.0.7": "0.7",
			"ui.option.0.7.desc": "Creative",
			"ui.option.1": "1",
			"ui.option.1.desc": "Maximum variety",
			"legacy.path": "temperature",
		},
	};
	/// Nucleus sampling cutoff (0-1, -1 = provider default)
	pub static AI_SAMPLING_TOP_P = ai_sampling_top_p: f32 {
		default: -1.0,
		min: -1.0,
		max: 1.0,
		validate: validate_finite,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Top P",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.0.1": "0.1",
			"ui.option.0.1.desc": "Very focused",
			"ui.option.0.3": "0.3",
			"ui.option.0.3.desc": "Focused",
			"ui.option.0.5": "0.5",
			"ui.option.0.5.desc": "Balanced",
			"ui.option.0.9": "0.9",
			"ui.option.0.9.desc": "Broad",
			"ui.option.1": "1",
			"ui.option.1.desc": "No nucleus filtering",
			"legacy.path": "topP",
		},
	};
	/// Sample from top-K tokens (-1 = provider default)
	pub static AI_SAMPLING_TOP_K = ai_sampling_top_k: i32 {
		default: -1,
		min: -1,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Top K",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.1": "1",
			"ui.option.1.desc": "Greedy top token",
			"ui.option.20": "20",
			"ui.option.20.desc": "Focused",
			"ui.option.40": "40",
			"ui.option.40.desc": "Balanced",
			"ui.option.100": "100",
			"ui.option.100.desc": "Broad",
			"legacy.path": "topK",
		},
	};
	/// Minimum probability threshold (0-1, -1 = provider default)
	pub static AI_SAMPLING_MIN_P = ai_sampling_min_p: f32 {
		default: -1.0,
		min: -1.0,
		max: 1.0,
		validate: validate_finite,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Min P",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.0.01": "0.01",
			"ui.option.0.01.desc": "Very permissive",
			"ui.option.0.05": "0.05",
			"ui.option.0.05.desc": "Balanced",
			"ui.option.0.1": "0.1",
			"ui.option.0.1.desc": "Strict",
			"legacy.path": "minP",
		},
	};
	/// Penalty for introducing already-present tokens (-1 = provider default)
	pub static AI_SAMPLING_PRESENCE_PENALTY = ai_sampling_presence_penalty: f32 {
		default: -1.0,
		validate: validate_finite,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Presence Penalty",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.0": "0",
			"ui.option.0.desc": "No penalty",
			"ui.option.0.5": "0.5",
			"ui.option.0.5.desc": "Mild novelty",
			"ui.option.1": "1",
			"ui.option.1.desc": "Encourage novelty",
			"ui.option.2": "2",
			"ui.option.2.desc": "Strong novelty",
			"legacy.path": "presencePenalty",
		},
	};
	/// Default frequency penalty; negative preserves provider default.
	pub static AI_SAMPLING_FREQUENCY_PENALTY = ai_sampling_frequency_penalty: f32 {
		default: -1.0,
		validate: validate_finite,
		flags: archive,
	};
	/// Penalty for repeated tokens (-1 = provider default)
	pub static AI_SAMPLING_REPETITION_PENALTY = ai_sampling_repetition_penalty: f32 {
		default: -1.0,
		validate: validate_finite,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Repetition Penalty",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use provider default",
			"ui.option.0.8": "0.8",
			"ui.option.0.8.desc": "Allow repetition",
			"ui.option.1": "1",
			"ui.option.1.desc": "No penalty",
			"ui.option.1.1": "1.1",
			"ui.option.1.1.desc": "Mild penalty",
			"ui.option.1.2": "1.2",
			"ui.option.1.2.desc": "Balanced",
			"ui.option.1.5": "1.5",
			"ui.option.1.5.desc": "Strong penalty",
			"legacy.path": "repetitionPenalty",
		},
	};
	/// OpenAI Responses and Codex response verbosity (low, medium, or high)
	pub static AI_SAMPLING_VERBOSITY = ai_sampling_verbosity: TextVerbositySetting {
		default: TextVerbositySetting::Medium,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Sampling",
			"ui.label": "Text Verbosity",
			"ui.option.low": "Low",
			"ui.option.low.desc": "Prefer concise responses",
			"ui.option.medium": "Medium",
			"ui.option.medium.desc": "Balance brevity and detail (default)",
			"ui.option.high": "High",
			"ui.option.high.desc": "Prefer detailed responses",
			"legacy.path": "textVerbosity",
		},
	};
	/// Maximum concurrent LLM requests per provider id (for example "openai" or "anthropic"), shared across local OMP processes with this config root. Omitted providers are unlimited.
	pub static AI_PROVIDER_MAX_IN_FLIGHT = ai_provider_max_in_flight: Kv {
		default: serialize_table(&BTreeMap::<Str, usize>::new()),
		validate: validate_max_in_flight,
		flags: archive,
		meta: {
			"ui.tab": "providers",
			"ui.group": "Services",
			"ui.label": "Max In-Flight Requests",
			"ui.widget": "provider-limits",
			"legacy.path": "providers.maxInFlightRequests",
		},
	};
	/// Maximum queued callers per provider before backpressure fails fast.
	pub static AI_PROVIDER_MAX_QUEUED = ai_provider_max_queued: u32 {
		default: 64,
		min: 0,
		max: 100_000,
		flags: archive,
	};
	/// Per-transport-attempt timeout in seconds.
	pub static AI_PROVIDER_TIMEOUT_SECONDS = ai_provider_timeout_seconds: u32 {
		default: 300,
		min: 1,
		max: 3_600,
		flags: archive,
	};
	/// Overall logical-call timeout in seconds; zero preserves caller deadlines.
	pub static AI_PROVIDER_CALL_TIMEOUT_SECONDS = ai_provider_call_timeout_seconds: u32 {
		default: 0,
		min: 0,
		max: 86_400,
		flags: archive,
	};
	/// Bedrock guardrail policy keyed by provider id.
	pub static AI_PROVIDER_BEDROCK_GUARDRAILS = ai_provider_bedrock_guardrails: Kv {
		default: serialize_table(&BTreeMap::<Str, crate::codec::bedrock::BedrockGuardrail>::new()),
		validate: validate_bedrock_guardrails,
		flags: archive,
	};
	/// Bedrock invocation-log attribution tags keyed by provider id.
	pub static AI_PROVIDER_BEDROCK_REQUEST_METADATA = ai_provider_bedrock_request_metadata: Kv {
		default: serialize_table(&BTreeMap::<Str, BTreeMap<Str, Str>>::new()),
		validate: validate_bedrock_request_metadata,
		flags: archive,
	};
}

omp_con::var! {
	/// Pair a second model (assigned to the 'advisor' role) that passively reviews each turn and injects notes.
	pub static AI_ADVISOR_ENABLED = ai_advisor_enabled: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Advisor",
			"ui.label": "Enable Advisor",
			"legacy.path": "advisor.enabled",
		},
	};
	/// Start on the active model, then switch to a fast/cheap model (default the 'smol' role) at the first edit/write after the plan nudge's todo list exists — the strong model plans, commits the todos, and starts the implementation before handing off. Overridable per session with --prewalk / --no-prewalk.
	pub static AI_PREWALK_ENABLED = ai_prewalk_enabled: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Prewalk",
			"ui.label": "Enable Prewalk",
			"legacy.path": "prewalk.enabled",
		},
	};
	/// Pause the main agent for up to 30 seconds if the advisor falls behind by this many turns. Off disables catch-up delays.
	pub static AI_ADVISOR_SYNC_BACKLOG = ai_advisor_sync_backlog: Str {
		default: Str::new_static("off"),
		suggest: ["off", "1", "3", "5"],
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Advisor",
			"ui.label": "Advisor Sync Backlog",
			"ui.when": "ai_advisor_enabled=true",
			"ui.option.off": "off",
			"ui.option.1": "1",
			"ui.option.3": "3",
			"ui.option.5": "5",
			"legacy.path": "advisor.syncBacklog",
		},
	};
	/// After an advisor concern or blocker interrupts, route further concerns/blockers non-interruptingly for this many primary turns.
	pub static AI_ADVISOR_IMMUNE_TURNS = ai_advisor_immune_turns: i64 {
		default: 3,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Advisor",
			"ui.label": "Advisor Immune Turns",
			"ui.when": "ai_advisor_enabled=true",
			"ui.option.0": "0 turns",
			"ui.option.0.desc": "Allow every concern/blocker to interrupt.",
			"ui.option.1": "1 turn",
			"ui.option.2": "2 turns",
			"ui.option.3": "3 turns",
			"ui.option.3.desc": "Default.",
			"ui.option.4": "4 turns",
			"ui.option.5": "5 turns",
			"legacy.path": "advisor.immuneTurns",
		},
	};
	/// Private scratchpad; not shown to user. Disables supported GPT, Claude, and Gemini reasoning
	pub static AI_EXTERNAL_THINKING = ai_external_thinking: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "model",
			"ui.group": "Thinking",
			"ui.label": "External Thinking",
			"ui.warning": "At your own risk: providers have flagged this request shape as abuse, up to account-level enforcement",
			"legacy.path": "externalThinking",
		},
	};
	/// Promote to a larger-context model on context overflow instead of compacting
	pub static AI_CONTEXT_PROMOTION_ENABLED = ai_context_promotion_enabled: bool {
		default: false,
		flags: archive,
		meta: {
			"ui.tab": "context",
			"ui.group": "General",
			"ui.label": "Auto-Promote Context",
			"legacy.path": "contextPromotion.enabled",
		},
	};
	/// Automatically compact context when it gets too large
	pub static AI_COMPACTION_ENABLED = ai_compaction_enabled: bool {
		default: true,
		flags: archive,
		meta: {
			"ui.tab": "context",
			"ui.group": "Compaction",
			"ui.label": "Auto-Compact",
			"legacy.path": "compaction.enabled",
		},
	};
	/// Check thresholds at safe mid-turn tool-loop boundaries before the next provider request
	pub static AI_COMPACTION_MID_TURN_ENABLED = ai_compaction_mid_turn_enabled: bool {
		default: true,
		flags: archive,
		meta: {
			"ui.tab": "context",
			"ui.group": "Compaction",
			"ui.label": "Mid-Turn Compaction",
			"legacy.path": "compaction.midTurnEnabled",
		},
	};
	/// Fixed token limit for context maintenance; overrides percentage if set
	pub static AI_COMPACTION_THRESHOLD_TOKENS = ai_compaction_threshold_tokens: i64 {
		default: -1,
		flags: archive,
		meta: {
			"ui.tab": "context",
			"ui.group": "Compaction",
			"ui.label": "Compaction Token Limit",
			"ui.option.-1": "Default",
			"ui.option.-1.desc": "Use percentage-based threshold",
			"ui.option.25000": "25K tokens",
			"ui.option.25000.desc": "1/8 of a 200K window",
			"ui.option.50000": "50K tokens",
			"ui.option.50000.desc": "1/4 of a 200K window",
			"ui.option.100000": "100K tokens",
			"ui.option.100000.desc": "1/2 of a 200K window",
			"ui.option.150000": "150K tokens",
			"ui.option.150000.desc": "3/4 of a 200K window",
			"ui.option.200000": "200K tokens",
			"ui.option.200000.desc": "Full standard context window",
			"ui.option.300000": "300K tokens",
			"ui.option.300000.desc": "Large context window",
			"ui.option.500000": "500K tokens",
			"ui.option.500000.desc": "Very large context window",
			"legacy.path": "compaction.thresholdTokens",
		},
	};
	/// Legacy token reserve used when no explicit compaction threshold is configured.
	pub static AI_COMPACTION_RESERVE_TOKENS = ai_compaction_reserve_tokens: f64 {
		default: -1.0,
		flags: archive,
		meta: {
			"legacy.path": "compaction.reserveTokens",
		},
	};
	/// Recent-token tail preserved when context is compacted.
	pub static AI_COMPACTION_KEEP_RECENT_TOKENS = ai_compaction_keep_recent_tokens: i64 {
		default: 20000,
		flags: archive,
		meta: {
			"legacy.path": "compaction.keepRecentTokens",
		},
	};
}

omp_con::var! {
	/// Optional SQLite DB path. Defaults to the agent memories directory.
	pub static AI_MNEMOPI_DB_PATH = ai_mnemopi_db_path: Str {
		default: Str::new_static(""),
		flags: archive,
		meta: {
			"ui.tab": "memory",
			"ui.group": "Mnemopi",
			"ui.label": "Mnemopi DB Path",
			"ui.when": "ai_memory_backend=mnemopi",
			"legacy.path": "mnemopi.dbPath",
		},
	};
}

omp_con::var! {
	/// Prioritized providers for image generation; unlisted providers follow the active session provider and the built-in order
	pub static AI_PROVIDERS_IMAGE_ORDER = ai_providers_image_order: Vec<Str> {
		default: Vec::new(),
		suggest: ["openai", "openai-codex", "antigravity", "xai", "gemini", "openrouter", "deepinfra"],
		flags: archive,
		meta: {
			"ui.tab": "providers",
			"ui.group": "Services",
			"ui.label": "Image Provider Order",
			"ui.ordered": "true",
			"ui.option.openai": "OpenAI",
			"ui.option.openai.desc": "OPENAI_API_KEY (gpt-image-2) or active GPT model; falls back to a connected Codex subscription",
			"ui.option.openai-codex": "OpenAI Codex (ChatGPT)",
			"ui.option.openai-codex.desc": "Uses a connected Codex / ChatGPT subscription — no OPENAI_API_KEY needed",
			"ui.option.antigravity": "Antigravity",
			"ui.option.antigravity.desc": "Requires google-antigravity OAuth",
			"ui.option.xai": "xAI Grok Imagine",
			"ui.option.xai.desc": "Requires xAI Grok OAuth or XAI_API_KEY",
			"ui.option.gemini": "Gemini",
			"ui.option.gemini.desc": "Requires GEMINI_API_KEY",
			"ui.option.openrouter": "OpenRouter",
			"ui.option.openrouter.desc": "Requires OPENROUTER_API_KEY",
			"ui.option.deepinfra": "DeepInfra",
			"ui.option.deepinfra.desc": "Requires DEEPINFRA_API_KEY",
			"legacy.path": "providers.imageOrder",
		},
	};
	/// Prompt-cache retention for one provider ("provider/*") or one model ("provider/model-id"), as a JSON object, e.g. {"anthropic/*":"short","anthropic/claude-opus-4-5":"1h"}. Values are auto, none, short, long, or a TTL literal (5m, 30m, in_memory, 1h, 12h, 24h); a route that does not accept a literal sends the value of its class and records the substitution. A model key beats a provider key, the session value beats both, and both beat ai_cache_retention. Applied after routing, so it never changes the route.
	pub static AI_CACHE_RETENTION_SCOPED = ai_cache_retention_scoped: Kv {
		default: serialize_table(&BTreeMap::<Str, Str>::new()),
		validate: validate_cache_retention_scoped,
		flags: archive,
		meta: {
			"ui.tab": "providers",
			"ui.group": "Protocol",
			"ui.label": "Prompt Cache Retention per Provider or Model",
		},
	};
	/// Upper bound on prompt-cache retention, as a JSON object keyed by "*" (every route), "provider/*" or "provider/model-id", e.g. {"*":"short","openai/*":"none"}. Values are none (no automatic cache field is sent), short (no long TTL: preferred long retention is sent as the short value and recorded, required long retention is rejected before sending) or long (no limit). The most restrictive matching entry wins, and no scope or caller intent can raise retention above it. Empty by default; never settable from project cfg. Applied after routing, so it never changes the route.
	pub static AI_CACHE_RETENTION_CEILING = ai_cache_retention_ceiling: Kv {
		default: serialize_table(&BTreeMap::<Str, Str>::new()),
		validate: validate_cache_retention_ceiling,
		flags: archive,
		meta: {
			"ui.tab": "providers",
			"ui.group": "Protocol",
			"ui.label": "Prompt Cache Retention Ceiling",
		},
	};
	/// Prompt-cache retention for this session; inherit uses the model, provider or global value. Session-scoped: journaled with the session and restored on resume, never archived to config, and unreachable from project cfg.
	pub static AI_CACHE_RETENTION_SESSION = ai_cache_retention_session: CacheRetentionSessionSetting {
		default: CacheRetentionSessionSetting::Inherit,
		flags: session,
	};
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn zero_max_retry_delay_is_a_valid_uncapped_sentinel() {
		let settings =
			RetrySettings { base_delay_ms: 500, max_delay_ms: 0, ..RetrySettings::default() };
		assert!(settings.validate());
		assert_eq!(settings.backoff().maximum, Duration::ZERO);
	}
	#[test]
	fn planning_projects_retry_budget_onto_the_real_call_once() {
		let mut call = Call::new(
			crate::call::CallMeta {
				id:             crate::id::RequestId::from("settings-budget"),
				target:         crate::call::Target::ProviderService(ProviderId::from("provider")),
				deadline:       None,
				budget:         ExecutionBudget::default(),
				session:        None,
				debug_session:  None,
				response_hooks: Default::default(),
				chain:          std::sync::Arc::from([]),
			},
			OperationCall::Auth(sync::Arc::new(crate::call::AuthRequest::ListAccounts {
				provider: None,
			})),
		);
		let settings = InferenceSettings::default();
		settings.apply_planning_call(&mut call);
		assert_eq!(call.budget.max_attempts, settings.retry.max_attempts());
		let planned_budget = call.budget.clone();
		settings.apply_call(&mut call);
		assert_eq!(call.budget, planned_budget, "late request projection cannot mutate budget");
	}

	#[test]
	fn from_con_projects_typed_overrides() {
		let ctx = Ctx::new();
		AI_RETRY_MAX_RETRIES.set(&ctx, 3).expect("set retry limit");
		AI_SAMPLING_VERBOSITY
			.set(&ctx, TextVerbositySetting::High)
			.expect("set verbosity");
		let metadata = BTreeMap::from([(
			Str::new_static("amazon-bedrock"),
			BTreeMap::from([(Str::new_static("team"), Str::new_static("growth"))]),
		)]);
		AI_PROVIDER_BEDROCK_REQUEST_METADATA
			.set(&ctx, serialize_table(&metadata))
			.expect("set Bedrock request metadata");
		crate::settings::AI_CONTEXT_PROMOTION_ENABLED
			.set(&ctx, true)
			.expect("enable context promotion");
		let settings = InferenceSettings::from_con(&ctx);
		assert_eq!(settings.retry.max_retries, 3);
		assert!(settings.context_promotion_enabled);
		assert_eq!(settings.sampling.verbosity, TextVerbositySetting::High);
		assert_eq!(settings.providers.bedrock_request_metadata, metadata);
		assert!(settings.retry.validate());
		assert!(settings.sampling.validate());
		assert!(settings.providers.validate());
	}

	fn empty_chat() -> ChatRequest {
		ChatRequest {
			messages:          sync::Arc::from([]),
			tools:             sync::Arc::from([]),
			hosted_tools:      sync::Arc::from([]),
			tool_choice:       Setting::Unset,
			output:            Setting::Unset,
			reasoning:         Setting::Unset,
			verbosity:         Setting::Unset,
			cache_retention:   Setting::Unset,
			cache_limit:       CacheLimit::Unlimited,
			cache_scope:       crate::call::CacheScope::default(),
			service_tier:      Setting::Unset,
			sampling:          crate::call::Sampling::default(),
			max_output_tokens: None,
			top_logprobs:      None,
			safety:            sync::Arc::from([]),
			negotiation:       crate::call::NegotiationPolicy::default(),
			forced_call:       None,
		}
	}

	/// ADR 0084 R2: `none` sets the limit and requests no retention, before
	/// routing (no codec) and after it, and also over explicit caller intent.
	#[test]
	fn cache_none_sets_limit_off_and_leaves_retention_unset() {
		let mut settings = InferenceSettings::default();
		settings.model.cache_retention = CacheRetentionSetting::None;
		for codec in [None, Some("anthropic"), Some("bedrock-converse"), Some("openai-responses")] {
			let mut chat = empty_chat();
			settings.apply_chat_request(&mut chat, omp_catalog::ProviderFamily::Other, codec);
			assert_eq!(chat.cache_limit, CacheLimit::Off, "codec {codec:?}");
			assert!(matches!(chat.cache_retention, Setting::Unset), "codec {codec:?}");
		}
		let mut explicit = empty_chat();
		explicit.cache_retention = Setting::Prefer(CacheRetention::Short);
		settings.apply_chat_request(
			&mut explicit,
			omp_catalog::ProviderFamily::Other,
			Some("anthropic"),
		);
		assert_eq!(explicit.cache_limit, CacheLimit::Off);
		assert!(matches!(explicit.cache_retention, Setting::Prefer(CacheRetention::Short)));

		settings.model.cache_retention = CacheRetentionSetting::Auto;
		let mut auto = empty_chat();
		settings.apply_chat_request(&mut auto, omp_catalog::ProviderFamily::Other, Some("anthropic"));
		assert_eq!(auto.cache_limit, CacheLimit::Unlimited);
		assert!(matches!(auto.cache_retention, Setting::Prefer(CacheRetention::Short)));
	}

	fn scoped_kv(entries: &[(&'static str, &'static str)]) -> Kv {
		serialize_table(
			&entries
				.iter()
				.map(|(key, value)| (Str::new_static(key), Str::new_static(value)))
				.collect::<BTreeMap<_, _>>(),
		)
	}

	/// Settings projected from a console holding these cache values.
	fn cache_settings(
		global: CacheRetentionSetting,
		session: CacheRetentionSessionSetting,
		scoped: &[(&'static str, &'static str)],
	) -> InferenceSettings {
		cache_settings_under(&[], global, session, scoped)
	}

	/// [`cache_settings`] with these `ai_cache_retention_ceiling` entries.
	fn cache_settings_under(
		ceiling: &[(&'static str, &'static str)],
		global: CacheRetentionSetting,
		session: CacheRetentionSessionSetting,
		scoped: &[(&'static str, &'static str)],
	) -> InferenceSettings {
		let ctx = Ctx::new();
		omp_catalog::settings::AI_CACHE_RETENTION
			.set(&ctx, global)
			.expect("global value");
		AI_CACHE_RETENTION_SESSION
			.set(&ctx, session)
			.expect("session value");
		AI_CACHE_RETENTION_SCOPED
			.set(&ctx, scoped_kv(scoped))
			.expect("scoped values");
		AI_CACHE_RETENTION_CEILING
			.set(&ctx, scoped_kv(ceiling))
			.expect("ceiling values");
		InferenceSettings::from_con(&ctx)
	}

	/// Runs the pass before routing, then the pass after routing on an
	/// Anthropic-codec route of the `anthropic` provider serving `model`.
	fn routed_chat(settings: &InferenceSettings, chat: ChatRequest, model: &str) -> ChatRequest {
		routed_chat_on(settings, chat, "anthropic", model)
	}

	/// Runs the pass before routing, then the pass after routing on an
	/// Anthropic-codec route of `provider` serving `model`.
	fn routed_chat_on(
		settings: &InferenceSettings,
		mut chat: ChatRequest,
		provider: &str,
		model: &str,
	) -> ChatRequest {
		settings.apply_chat_request(&mut chat, omp_catalog::ProviderFamily::Other, None);
		let provider = ProviderId::from(provider);
		let model = ModelKey::from(model);
		settings.apply_routed_chat_request(
			&mut chat,
			omp_catalog::ProviderFamily::Other,
			Some("anthropic"),
			Some(CacheRoute { provider: &provider, model: Some(&*model) }),
		);
		chat
	}

	/// ADR 0084 R1: session, then model, then provider, then global.
	#[test]
	fn cache_scope_precedence_is_session_then_model_then_provider_then_global() {
		let keys = [("anthropic/claude-cache", "1h"), ("anthropic/*", "none")];
		let session = routed_chat(
			&cache_settings(CacheRetentionSetting::Short, CacheRetentionSessionSetting::Long, &keys),
			empty_chat(),
			"anthropic/claude-cache",
		);
		assert!(matches!(session.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(session.cache_scope.source, Some(CacheScopeLevel::Session));
		assert_eq!(session.cache_scope.ttl, None);
		assert_eq!(session.cache_limit, CacheLimit::Unlimited);

		let inherit =
			cache_settings(CacheRetentionSetting::Short, CacheRetentionSessionSetting::Inherit, &keys);
		let model = routed_chat(&inherit, empty_chat(), "anthropic/claude-cache");
		assert!(matches!(model.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(model.cache_scope.source, Some(CacheScopeLevel::Model));
		assert_eq!(model.cache_scope.ttl, Some(CacheTtlLiteral::OneHour));
		assert_eq!(model.cache_limit, CacheLimit::Unlimited);

		let provider = routed_chat(&inherit, empty_chat(), "anthropic/claude-other");
		assert!(matches!(provider.cache_retention, Setting::Unset));
		assert_eq!(provider.cache_scope.source, Some(CacheScopeLevel::Provider));
		assert_eq!(provider.cache_limit, CacheLimit::Off);

		let global = routed_chat(
			&cache_settings(CacheRetentionSetting::Short, CacheRetentionSessionSetting::Inherit, &[(
				"openai/*", "none",
			)]),
			empty_chat(),
			"anthropic/claude-cache",
		);
		assert!(matches!(global.cache_retention, Setting::Prefer(CacheRetention::Short)));
		assert_eq!(global.cache_scope.source, Some(CacheScopeLevel::Global));
		assert_eq!(global.cache_limit, CacheLimit::Unlimited);
	}

	/// ADR 0084 R1: `inherit` falls through to the next scope; `auto` is a
	/// value and does not.
	#[test]
	fn cache_session_scope_inherit_falls_through() {
		let inherit = routed_chat(
			&cache_settings(CacheRetentionSetting::Long, CacheRetentionSessionSetting::Inherit, &[]),
			empty_chat(),
			"anthropic/claude-cache",
		);
		assert!(matches!(inherit.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(inherit.cache_scope.source, Some(CacheScopeLevel::Global));
		assert_eq!(inherit.cache_scope.session, None);

		let auto = routed_chat(
			&cache_settings(CacheRetentionSetting::Long, CacheRetentionSessionSetting::Auto, &[]),
			empty_chat(),
			"anthropic/claude-cache",
		);
		assert!(matches!(auto.cache_retention, Setting::Prefer(CacheRetention::Short)));
		assert_eq!(auto.cache_scope.source, Some(CacheScopeLevel::Session));
	}

	/// ADR 0084 R1: explicit caller intent beats every scope, and a resolved
	/// `none` still sets the limit over it.
	#[test]
	fn cache_caller_intent_beats_every_scope() {
		let settings =
			cache_settings(CacheRetentionSetting::Long, CacheRetentionSessionSetting::Inherit, &[
				("anthropic/claude-cache", "12h"),
				("anthropic/*", "long"),
			]);
		let mut explicit = empty_chat();
		explicit.cache_retention = Setting::Require(CacheRetention::Short);
		let explicit = routed_chat(&settings, explicit, "anthropic/claude-cache");
		assert!(matches!(explicit.cache_retention, Setting::Require(CacheRetention::Short)));
		assert_eq!(explicit.cache_scope.source, None);
		assert_eq!(explicit.cache_scope.ttl, None);
		assert_eq!(explicit.cache_limit, CacheLimit::Unlimited);

		let session = cache_settings(
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Long,
			&[("anthropic/*", "long")],
		);
		let mut preferred = empty_chat();
		preferred.cache_retention = Setting::Prefer(CacheRetention::Request);
		let preferred = routed_chat(&session, preferred, "anthropic/claude-cache");
		assert!(matches!(preferred.cache_retention, Setting::Prefer(CacheRetention::Request)));

		let off = cache_settings(
			CacheRetentionSetting::Long,
			CacheRetentionSessionSetting::Inherit,
			&[("anthropic/claude-cache", "none")],
		);
		let mut limited = empty_chat();
		limited.cache_retention = Setting::Prefer(CacheRetention::Long);
		let limited = routed_chat(&off, limited, "anthropic/claude-cache");
		assert!(matches!(limited.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(limited.cache_limit, CacheLimit::Off);
	}

	/// ADR 0084 R1: no new cache variable has the `project` flag; the scoped
	/// one is archived and the session one is session-only.
	#[test]
	fn cache_scoped_settings_are_not_project_settable() {
		let ctx = Ctx::new();
		let flags = |name: &str| {
			ctx.vars()
				.find(|var| var.name == name)
				.expect("the convar is registered")
				.flags
		};
		let scoped = flags("ai_cache_retention_scoped");
		assert!(scoped.contains(omp_con::VarFlags::ARCHIVE));
		assert!(!scoped.contains(omp_con::VarFlags::PROJECT));
		let session = flags("ai_cache_retention_session");
		assert!(session.contains(omp_con::VarFlags::SESSION));
		assert!(!session.contains(omp_con::VarFlags::ARCHIVE));
		assert!(!session.contains(omp_con::VarFlags::PROJECT));
		let ceiling = flags("ai_cache_retention_ceiling");
		assert!(ceiling.contains(omp_con::VarFlags::ARCHIVE));
		assert!(!ceiling.contains(omp_con::VarFlags::PROJECT));
		assert!(!ceiling.contains(omp_con::VarFlags::SESSION));
	}

	/// ADR 0084 R1: an exact `provider/model-id` key beats `provider/*`.
	#[test]
	fn cache_exact_model_key_beats_provider_wildcard() {
		let settings =
			cache_settings(CacheRetentionSetting::Auto, CacheRetentionSessionSetting::Inherit, &[
				("anthropic/*", "short"),
				("anthropic/claude-cache", "long"),
				("openai/*", "none"),
			]);
		let exact = routed_chat(&settings, empty_chat(), "anthropic/claude-cache");
		assert!(matches!(exact.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(exact.cache_scope.source, Some(CacheScopeLevel::Model));
		let wildcard = routed_chat(&settings, empty_chat(), "anthropic/claude-other");
		assert!(matches!(wildcard.cache_retention, Setting::Prefer(CacheRetention::Short)));
		assert_eq!(wildcard.cache_scope.source, Some(CacheScopeLevel::Provider));
		assert_eq!(wildcard.cache_limit, CacheLimit::Unlimited);
	}

	/// ADR 0084 R1: keys are an exact `provider/model-id` or `provider/*`; role
	/// keys, a bare `*` and other wildcards are refused, and so are values
	/// outside the class and literal sets.
	#[test]
	fn cache_scoped_key_rejects_role_key_and_bare_wildcard() {
		let ctx = Ctx::new();
		for key in
			["default", "@plan", "*", "*/claude", "anthropic/", "/claude", "openrouter/google/*"]
		{
			assert!(
				AI_CACHE_RETENTION_SCOPED
					.set(&ctx, scoped_kv(&[(key, "short")]))
					.is_err(),
				"key {key:?} is refused"
			);
		}
		for value in ["forever", "6h", "inherit", ""] {
			assert!(
				AI_CACHE_RETENTION_SCOPED
					.set(&ctx, scoped_kv(&[("anthropic/*", value)]))
					.is_err(),
				"value {value:?} is refused"
			);
		}
		AI_CACHE_RETENTION_SCOPED
			.set(
				&ctx,
				scoped_kv(&[
					("anthropic/*", "auto"),
					("openai/*", "none"),
					("anthropic/claude-a", "short"),
					("anthropic/claude-b", "long"),
					("anthropic/claude-c", "5m"),
					("anthropic/claude-d", "30m"),
					("openai/gpt-a", "in_memory"),
					("openai/gpt-b", "1h"),
					("openai/gpt-c", "12h"),
					("openai/gpt-d", "24h"),
					("huggingface/deepseek-ai/DeepSeek-V4-Pro", "short"),
				]),
			)
			.expect("valid keys and values are accepted");
		assert_eq!(InferenceSettings::from_con(&ctx).cache.scoped.len(), 11);
	}

	/// ADR 0084 R10 row 20: the pass before routing sees only the global
	/// `short`; the pass after routing applies the model key's `long`.
	#[test]
	fn cache_model_key_long_beats_global_short_after_routing() {
		let settings = cache_settings(
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Inherit,
			&[("anthropic/claude-cache", "long")],
		);
		let mut chat = empty_chat();
		settings.apply_chat_request(&mut chat, omp_catalog::ProviderFamily::Other, None);
		assert!(matches!(chat.cache_retention, Setting::Prefer(CacheRetention::Short)));
		assert_eq!(chat.cache_scope.source, Some(CacheScopeLevel::Global));
		let routed = routed_chat(&settings, chat, "anthropic/claude-cache");
		assert!(matches!(routed.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(routed.cache_scope.source, Some(CacheScopeLevel::Model));
	}

	/// ADR 0084 R1: `*` is a valid key only in `ai_cache_retention_ceiling`,
	/// next to `provider/*` and `provider/model-id`. Its values are `none`,
	/// `short` and `long`; it is empty by default.
	#[test]
	fn cache_ceiling_key_accepts_bare_wildcard() {
		let ctx = Ctx::new();
		assert!(InferenceSettings::from_con(&ctx).cache.ceiling.is_empty());
		AI_CACHE_RETENTION_CEILING
			.set(
				&ctx,
				scoped_kv(&[
					("*", "short"),
					("anthropic/*", "none"),
					("anthropic/claude-a", "long"),
					("huggingface/deepseek-ai/DeepSeek-V4-Pro", "short"),
				]),
			)
			.expect("the bare wildcard, provider and model keys are accepted");
		assert_eq!(
			InferenceSettings::from_con(&ctx).cache.ceiling,
			BTreeMap::from([
				(Str::new_static("*"), CacheLimit::Short),
				(Str::new_static("anthropic/*"), CacheLimit::Off),
				(Str::new_static("anthropic/claude-a"), CacheLimit::Unlimited),
				(Str::new_static("huggingface/deepseek-ai/DeepSeek-V4-Pro"), CacheLimit::Short),
			])
		);
		assert!(
			AI_CACHE_RETENTION_SCOPED
				.set(&ctx, scoped_kv(&[("*", "short")]))
				.is_err(),
			"the scoped variable still refuses the bare wildcard"
		);
		for key in
			["default", "@plan", "**", "*/claude", "anthropic/", "/claude", "openrouter/google/*"]
		{
			assert!(
				AI_CACHE_RETENTION_CEILING
					.set(&ctx, scoped_kv(&[(key, "short")]))
					.is_err(),
				"key {key:?} is refused"
			);
		}
		for value in ["auto", "inherit", "5m", "1h", "24h", "forever", ""] {
			assert!(
				AI_CACHE_RETENTION_CEILING
					.set(&ctx, scoped_kv(&[("*", value)]))
					.is_err(),
				"value {value:?} is refused"
			);
		}
	}

	/// ADR 0084 R1 and R5: the ceiling binds values from the session and model
	/// scopes. Settings lower `cache_limit` and keep the resolved retention, so
	/// the codec can send the short value and record the substitution. Only the
	/// pass after routing reads the ceiling.
	#[test]
	fn cache_ceiling_clamps_session_and_model_scopes() {
		let short: &[(&'static str, &'static str)] = &[("*", "short")];
		let session = cache_settings_under(
			short,
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Long,
			&[],
		);
		let mut before = empty_chat();
		session.apply_chat_request(&mut before, omp_catalog::ProviderFamily::Other, None);
		assert_eq!(before.cache_limit, CacheLimit::Unlimited, "the pass before routing reads none");
		let clamped = routed_chat(&session, empty_chat(), "anthropic/claude-cache");
		assert!(matches!(clamped.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(clamped.cache_scope.source, Some(CacheScopeLevel::Session));
		assert_eq!(clamped.cache_limit, CacheLimit::Short);

		let model = cache_settings_under(
			short,
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Inherit,
			&[("anthropic/claude-cache", "1h")],
		);
		let clamped = routed_chat(&model, empty_chat(), "anthropic/claude-cache");
		assert!(matches!(clamped.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(clamped.cache_scope.source, Some(CacheScopeLevel::Model));
		assert_eq!(clamped.cache_scope.ttl, Some(CacheTtlLiteral::OneHour));
		assert_eq!(clamped.cache_limit, CacheLimit::Short);

		let off = cache_settings_under(
			&[("anthropic/claude-cache", "none")],
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Long,
			&[("anthropic/claude-cache", "long")],
		);
		let stopped = routed_chat(&off, empty_chat(), "anthropic/claude-cache");
		assert!(matches!(stopped.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(stopped.cache_limit, CacheLimit::Off);
		let other = routed_chat(&off, empty_chat(), "anthropic/claude-other");
		assert!(matches!(other.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(other.cache_limit, CacheLimit::Unlimited, "no entry matches this model");

		let open = cache_settings(
			CacheRetentionSetting::Short,
			CacheRetentionSessionSetting::Long,
			&[("anthropic/claude-cache", "long")],
		);
		let unbound = routed_chat(&open, empty_chat(), "anthropic/claude-cache");
		assert_eq!(unbound.cache_limit, CacheLimit::Unlimited, "an empty ceiling enforces nothing");
	}

	/// ADR 0084 R5: of the `*`, `provider/*` and exact model entries that
	/// match the route, the most restrictive wins; an exact key does not beat a
	/// wildcard. The limit is the lower of the ceiling and the off switch.
	#[test]
	fn cache_ceiling_most_restrictive_entry_wins() {
		let limit = |ceiling: &[(&'static str, &'static str)], provider: &str, model: &str| {
			let settings = cache_settings_under(
				ceiling,
				CacheRetentionSetting::Long,
				CacheRetentionSessionSetting::Inherit,
				&[],
			);
			routed_chat_on(&settings, empty_chat(), provider, model).cache_limit
		};
		let exact_long: &[(&'static str, &'static str)] =
			&[("*", "long"), ("anthropic/*", "short"), ("anthropic/claude-cache", "long")];
		assert_eq!(limit(exact_long, "anthropic", "anthropic/claude-cache"), CacheLimit::Short);
		assert_eq!(limit(exact_long, "openai", "openai/gpt-cache"), CacheLimit::Unlimited);
		let wildcard_none: &[(&'static str, &'static str)] =
			&[("*", "none"), ("anthropic/*", "short"), ("anthropic/claude-cache", "long")];
		assert_eq!(limit(wildcard_none, "anthropic", "anthropic/claude-cache"), CacheLimit::Off);
		let provider_none: &[(&'static str, &'static str)] =
			&[("*", "short"), ("anthropic/*", "none")];
		assert_eq!(limit(provider_none, "anthropic", "anthropic/claude-cache"), CacheLimit::Off);
		assert_eq!(limit(provider_none, "openai", "openai/gpt-cache"), CacheLimit::Short);
		let model_short: &[(&'static str, &'static str)] =
			&[("*", "long"), ("anthropic/claude-cache", "short")];
		assert_eq!(limit(model_short, "anthropic", "anthropic/claude-cache"), CacheLimit::Short);
		assert_eq!(limit(model_short, "anthropic", "anthropic/claude-other"), CacheLimit::Unlimited);

		let switched_off = cache_settings_under(
			&[("*", "short")],
			CacheRetentionSetting::None,
			CacheRetentionSessionSetting::Inherit,
			&[],
		);
		assert_eq!(
			routed_chat(&switched_off, empty_chat(), "anthropic/claude-cache").cache_limit,
			CacheLimit::Off,
			"the off switch is lower than a short ceiling"
		);
	}

	/// ADR 0084 R1 and R5: the limit is computed outside the `Unset` guard, so
	/// explicit caller intent keeps its value and still gets the limit; the
	/// codec then rejects or substitutes. A limit the caller set is never
	/// raised, and a later pass restores it before computing the limit again.
	#[test]
	fn cache_limit_and_ceiling_apply_over_caller_intent() {
		let short = cache_settings_under(
			&[("*", "short")],
			CacheRetentionSetting::Auto,
			CacheRetentionSessionSetting::Inherit,
			&[],
		);
		let mut required = empty_chat();
		required.cache_retention = Setting::Require(CacheRetention::Long);
		let required = routed_chat(&short, required, "anthropic/claude-cache");
		assert!(matches!(required.cache_retention, Setting::Require(CacheRetention::Long)));
		assert_eq!(required.cache_scope.source, None);
		assert_eq!(required.cache_limit, CacheLimit::Short);
		let mut preferred = empty_chat();
		preferred.cache_retention = Setting::Prefer(CacheRetention::Long);
		let preferred = routed_chat(&short, preferred, "anthropic/claude-cache");
		assert!(matches!(preferred.cache_retention, Setting::Prefer(CacheRetention::Long)));
		assert_eq!(preferred.cache_scope.source, None);
		assert_eq!(preferred.cache_limit, CacheLimit::Short);

		let none = cache_settings_under(
			&[("anthropic/*", "none")],
			CacheRetentionSetting::Long,
			CacheRetentionSessionSetting::Inherit,
			&[],
		);
		let mut required = empty_chat();
		required.cache_retention = Setting::Require(CacheRetention::Short);
		let required = routed_chat(&none, required, "anthropic/claude-cache");
		assert!(matches!(required.cache_retention, Setting::Require(CacheRetention::Short)));
		assert_eq!(required.cache_limit, CacheLimit::Off);

		let mut caller_off = empty_chat();
		caller_off.cache_limit = CacheLimit::Off;
		let caller_off = routed_chat(&short, caller_off, "anthropic/claude-cache");
		assert_eq!(caller_off.cache_limit, CacheLimit::Off, "a short ceiling never raises Off");
		assert_eq!(caller_off.cache_scope.lowered_from, None);

		// The global `none` lowers the caller's Short to Off before routing. The
		// model key replaces `none` after routing, so the caller's Short returns
		// and is not raised to Unlimited.
		let restored = cache_settings_under(
			&[("*", "long")],
			CacheRetentionSetting::None,
			CacheRetentionSessionSetting::Inherit,
			&[("anthropic/claude-cache", "long")],
		);
		let mut caller_short = empty_chat();
		caller_short.cache_limit = CacheLimit::Short;
		let mut before = caller_short.clone();
		restored.apply_chat_request(&mut before, omp_catalog::ProviderFamily::Other, None);
		assert_eq!(before.cache_limit, CacheLimit::Off);
		assert_eq!(before.cache_scope.lowered_from, Some(CacheLimit::Short));
		let after = routed_chat(&restored, caller_short, "anthropic/claude-cache");
		assert_eq!(after.cache_limit, CacheLimit::Short);
		assert_eq!(after.cache_scope.lowered_from, None);
	}

	#[test]
	fn fallback_walk_reaches_chain_owned_by_last_fallback_within_budget() {
		let settings = RetrySettings {
			fallback_chains: BTreeMap::from([
				(Str::new_static("provider/a"), vec![Str::new_static("provider/b")]),
				(Str::new_static("provider/b"), vec![Str::new_static("provider/c")]),
			]),
			..RetrySettings::default()
		};
		let walked = settings.fallback_walk(
			ModelKey::from_ref("provider/a"),
			Some(ProviderId::from_ref("provider")),
			2,
			|model| {
				matches!(model.as_str(), "provider/a" | "provider/b" | "provider/c")
					.then(|| ProviderId::from("provider"))
			},
		);
		assert_eq!(walked, [ModelKey::from("provider/b"), ModelKey::from("provider/c"),]);
	}

	#[test]
	fn fallback_walk_deduplicates_cycles_and_obeys_attempt_bound() {
		let settings = RetrySettings {
			fallback_chains: BTreeMap::from([
				(Str::new_static("provider/a"), vec![Str::new_static("provider/b")]),
				(Str::new_static("provider/b"), vec![Str::new_static("provider/a")]),
			]),
			..RetrySettings::default()
		};
		assert_eq!(
			settings.fallback_walk(
				ModelKey::from_ref("provider/a"),
				Some(ProviderId::from_ref("provider")),
				10,
				|_| Some(ProviderId::from("provider")),
			),
			[ModelKey::from("provider/b")]
		);
	}
}
