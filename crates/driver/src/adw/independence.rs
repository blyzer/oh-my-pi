//! Independence of a judge from its producer (ADR 0053 C-1 and C-2, Slice B).
//!
//! The function here is pure: it takes the two resolved routes and returns a
//! finding. It can say a verdict is not independent or that independence is
//! unknown. It cannot say a verdict is independent, because
//! [`IndependenceValue`] has no such variant and the judge's context is not
//! yet shown to be fresh.
use omp_catalog::classify::{ClassificationInput, ClassificationPhase, classify};
use omp_journal::runlog::{
	IndependenceCause, IndependenceReason, IndependenceRecord, IndependenceValue,
};

/// A model route as the host dispatched it: the resolved provider and model id.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route<'a> {
	/// The provider the route resolved to.
	pub provider: &'a str,
	/// The model id the route dispatched.
	pub model:    &'a str,
}

/// What the host knows about the producer of the output a judge reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Producer<'a> {
	/// A native phase whose resolved route the host recorded.
	Route(Route<'a>),
	/// A delegated executor, or a phase with no recorded route. The route is
	/// not a model, so no identity can be compared (ADR 0053 C-2).
	Unreported,
}

/// Judges the independence of `judge` from `producer`.
///
/// `cause` is carried onto the record unchanged: an explicit `--model` forces
/// one route for every phase (ADR 0053 C-2).
pub fn assess(
	producer: Producer<'_>,
	judge: Route<'_>,
	cause: Option<IndependenceCause>,
) -> IndependenceRecord {
	let unknown = |reason| IndependenceRecord { value: IndependenceValue::Unknown, reason, cause };
	let Producer::Route(producer) = producer else {
		return unknown(IndependenceReason::UnresolvedIdentity);
	};
	let (Some(producer), Some(judge)) = (identity(producer), identity(judge)) else {
		return unknown(IndependenceReason::UnresolvedIdentity);
	};
	if producer == judge {
		return IndependenceRecord {
			value: IndependenceValue::NotIndependent,
			reason: IndependenceReason::SameModel,
			cause,
		};
	}
	if producer.same_triple(&judge) {
		// The taxonomy gives `gpt-5.5` and `gpt-5.5-mini` one class, family and
		// revision. Equal triples with different logical models are not shown to
		// be the same model, so this stays unknown rather than not independent.
		return unknown(IndependenceReason::UnresolvedIdentity);
	}
	// Two different resolved models. Without a shown-fresh judge context this
	// is still not independent (ADR 0053 C-1, O2c).
	unknown(IndependenceReason::ContextUnverified)
}

/// The classified identity of a route: the catalog's triple plus the logical
/// model it collapsed to, so a model and its `-mini` sibling stay apart.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Identity {
	class:    omp_catalog::ClassId,
	family:   omp_catalog::FamilyId,
	revision: Option<omp_core::SemVer>,
	logical:  String,
}
impl Identity {
	/// Whether the class, family and revision match, whatever the logical model.
	fn same_triple(&self, other: &Self) -> bool {
		self.class == other.class && self.family == other.family && self.revision == other.revision
	}
}
/// The classified identity of a route, or `None` when it cannot be proved.
///
/// A catalog model key is `provider/model`, so the host splits it at the first
/// `/` and passes both halves. A model id that still contains a `/` is a
/// vendor namespace hosted by a gateway (`aiand/deepseek-ai/...`). The
/// taxonomy exposes no lookup that says whether that prefix is a declared
/// alias, and the classifier ignores it, so such an id is not provably
/// resolved here (ADR 0053 Slice B amendment, item 5).
fn identity(route: Route<'_>) -> Option<Identity> {
	let provider = route.provider.trim();
	let model = route.model.trim();
	if provider.is_empty() || model.is_empty() || model.contains('/') {
		return None;
	}
	let classified = classify(ClassificationInput {
		phase: ClassificationPhase::DiscoveryNormalizer,
		provider,
		model,
		observed_at_ms: None,
	});
	Some(Identity {
		family:   classified.family?,
		class:    classified.class,
		revision: classified.revision,
		logical:  classified.logical_model.as_str().to_ascii_lowercase(),
	})
}
/// Splits a catalog model key (`provider/model`) into its two halves.
///
/// The first segment is the provider. Anything else, including a key with no
/// `/`, has no provider and so no identity.
#[must_use]
pub fn split_catalog_key(key: &str) -> Option<Route<'_>> {
	let (provider, model) = key.trim().split_once('/')?;
	Some(Route { provider, model })
}
#[cfg(test)]
mod tests {
	use super::*;
	fn route<'a>(provider: &'a str, model: &'a str) -> Route<'a> {
		Route { provider, model }
	}
	fn assess_routes(producer: Route<'_>, judge: Route<'_>) -> IndependenceRecord {
		assess(Producer::Route(producer), judge, None)
	}
	/// One model for every role: the judge is the producer.
	#[test]
	fn the_same_model_is_not_independent() {
		let record = assess_routes(
			route("anthropic", "claude-opus-4-5"),
			route("anthropic", "claude-opus-4-5"),
		);
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.reason, IndependenceReason::SameModel);
		assert_eq!(record.cause, None);
	}
	/// Case and surrounding space do not make a different model.
	#[test]
	fn the_same_model_spelled_differently_is_still_the_same_model() {
		let record = assess_routes(
			route("anthropic", "claude-opus-4-5"),
			route("anthropic", "  Claude-Opus-4-5 "),
		);
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.reason, IndependenceReason::SameModel);
	}
	/// ADR 0053 acceptance test 3, never-`true`: two different models are
	/// `unknown` with `context-unverified`, because the judge's context is not
	/// shown to be fresh.
	#[test]
	fn two_different_models_are_unknown_never_independent() {
		let record = assess_routes(route("anthropic", "claude-opus-4-5"), route("openai", "gpt-5"));
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::ContextUnverified);
	}
	/// The taxonomy gives `gpt-5` and `gpt-5-mini` the same class, family and
	/// revision, so the classified triple alone would call two different
	/// models the same. The logical model must also match.
	#[test]
	fn equal_classified_identity_with_different_raw_ids_is_not_called_the_same_model() {
		let record = assess_routes(route("openai", "gpt-5"), route("openai", "gpt-5-mini"));
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	/// An id the taxonomy cannot place has no identity.
	#[test]
	fn an_unclassified_model_is_unresolved() {
		for pair in [
			(route("openai", "unknown-thing-9"), route("anthropic", "claude-opus-4-5")),
			(route("anthropic", "claude-opus-4-5"), route("openai", "unknown-thing-9")),
			(route("openai", "unknown-thing-9"), route("openai", "unknown-thing-9")),
		] {
			let record = assess_routes(pair.0, pair.1);
			assert_eq!(record.value, IndependenceValue::Unknown, "{pair:?}");
			assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity, "{pair:?}");
		}
	}
	/// `classify_id` strips any prefix, so `anthropic/claude-opus-4-5` would
	/// otherwise look identical to the bare id. A prefixed id is not provably
	/// declared, so it is unknown even when it names the same model.
	#[test]
	fn a_prefixed_model_id_is_unresolved_even_when_it_names_the_same_model() {
		let record = assess_routes(
			route("openrouter", "anthropic/claude-opus-4-5"),
			route("anthropic", "claude-opus-4-5"),
		);
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	#[test]
	fn an_empty_model_id_is_unresolved() {
		let record = assess_routes(route("anthropic", ""), route("anthropic", "claude-opus-4-5"));
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	/// ADR 0053 C-2: a delegated executor's route is not a model, so an
	/// unreported producer is unknown.
	#[test]
	fn an_unreported_producer_is_unknown() {
		let record = assess(Producer::Unreported, route("anthropic", "claude-opus-4-5"), None);
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	/// ADR 0053 C-2: an explicit `--model` with a shared route records
	/// `not_independent` with the cause, and the cause survives an unknown too.
	#[test]
	fn the_explicit_model_cause_is_carried_onto_every_record() {
		let cause = Some(IndependenceCause::ExplicitModel);
		let same = assess(
			Producer::Route(route("anthropic", "claude-opus-4-5")),
			route("anthropic", "claude-opus-4-5"),
			cause,
		);
		assert_eq!(same.value, IndependenceValue::NotIndependent);
		assert_eq!(same.cause, cause);
		let unknown = assess(Producer::Unreported, route("anthropic", "claude-opus-4-5"), cause);
		assert_eq!(unknown.cause, cause);
	}
	/// The guarantee Slice B exists to give: over every combination of these
	/// routes, no finding is independent. `IndependenceValue` has no such
	/// variant, so this also pins that the match below stays exhaustive.
	#[test]
	fn no_combination_of_routes_is_ever_independent() {
		let models = [
			"claude-opus-4-5",
			"claude-sonnet-4-5",
			"gpt-5",
			"gpt-5-mini",
			"gemini-2.5-pro",
			"unknown-thing-9",
			"anthropic/claude-opus-4-5",
			"",
		];
		for producer in models {
			for judge in models {
				for cause in [None, Some(IndependenceCause::ExplicitModel)] {
					let record =
						assess(Producer::Route(route("openai", producer)), route("openai", judge), cause);
					match record.value {
						IndependenceValue::NotIndependent | IndependenceValue::Unknown => {},
					}
				}
			}
		}
	}
	/// `@judge` and `@slow` both resolve to `openai-codex/gpt-5.5` in the
	/// embedded catalog, so a review on `@judge` after a producer on `@slow`
	/// is the same model. This is the shape the host passes after splitting
	/// the catalog key.
	#[test]
	fn the_judge_and_slow_roles_resolving_to_one_catalog_model_are_not_independent() {
		let judge = split_catalog_key("openai-codex/gpt-5.5").expect("catalog key");
		let slow = split_catalog_key("openai-codex/gpt-5.5").expect("catalog key");
		let record = assess_routes(slow, judge);
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.reason, IndependenceReason::SameModel);
	}
	/// The same logical model reached through two providers is one model.
	#[test]
	fn the_same_model_through_two_providers_is_not_independent() {
		let record = assess_routes(
			split_catalog_key("openai/gpt-5").expect("key"),
			split_catalog_key("openai-codex/gpt-5").expect("key"),
		);
		assert_eq!(record.value, IndependenceValue::NotIndependent);
		assert_eq!(record.reason, IndependenceReason::SameModel);
	}
	/// A gateway-hosted vendor namespace (`@smol` resolves to one) is not
	/// provably resolved, so it is unknown and never claims a match.
	#[test]
	fn a_gateway_hosted_vendor_namespace_is_unresolved() {
		let hosted = split_catalog_key("aiand/deepseek-ai/deepseek-v4-flash").expect("key");
		assert_eq!(hosted.model, "deepseek-ai/deepseek-v4-flash");
		let record = assess_routes(hosted, hosted);
		assert_eq!(record.value, IndependenceValue::Unknown);
		assert_eq!(record.reason, IndependenceReason::UnresolvedIdentity);
	}
	#[test]
	fn a_catalog_key_splits_at_the_first_slash_and_a_bare_id_has_no_provider() {
		assert_eq!(
			split_catalog_key("anthropic/claude-opus-4-5"),
			Some(Route { provider: "anthropic", model: "claude-opus-4-5" })
		);
		assert_eq!(split_catalog_key("  openai/gpt-5 "), Some(route("openai", "gpt-5")));
		assert_eq!(split_catalog_key("gpt-5"), None);
	}
}
