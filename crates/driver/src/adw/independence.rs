//! Independence of a judge from its producer (ADR 0053 C-1 and C-2, Slice B).
//!
//! The function here is pure: it takes the two resolved routes and returns a
//! finding. It can say a verdict is not independent or that independence is
//! unknown. It cannot say a verdict is independent, because
//! [`IndependenceValue`] has no such variant and the judge's context is not
//! yet shown to be fresh.
use omp_catalog::{Taxonomy, taxonomy};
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
	assess_with(taxonomy(), producer, judge, cause)
}

/// [`assess`] against an explicit taxonomy, so tests need not depend on the
/// bundled one.
pub fn assess_with(
	taxonomy: &Taxonomy,
	producer: Producer<'_>,
	judge: Route<'_>,
	cause: Option<IndependenceCause>,
) -> IndependenceRecord {
	let unknown = |reason| IndependenceRecord { value: IndependenceValue::Unknown, reason, cause };
	let Producer::Route(producer) = producer else {
		return unknown(IndependenceReason::UnresolvedIdentity);
	};
	let (Some(producer_id), Some(judge_id)) =
		(identity(taxonomy, producer), identity(taxonomy, judge))
	else {
		return unknown(IndependenceReason::UnresolvedIdentity);
	};
	if producer_id == judge_id && same_after_normalizing(producer.model, judge.model) {
		return IndependenceRecord {
			value: IndependenceValue::NotIndependent,
			reason: IndependenceReason::SameModel,
			cause,
		};
	}
	if producer_id == judge_id {
		// Equal classified identity but the raw ids differ and neither carries a
		// revision: weak evidence, so it does not count as the same model.
		return unknown(IndependenceReason::UnresolvedIdentity);
	}
	// Two different resolved models. Without a shown-fresh judge context this
	// is still not independent (ADR 0053 C-1, O2c).
	unknown(IndependenceReason::ContextUnverified)
}

/// The classified identity of a route, or `None` when it cannot be proved.
///
/// `Taxonomy::classify_id` strips any prefix itself, and the taxonomy exposes
/// no lookup for a declared gateway alias, so a model id with a `/` prefix is
/// not provably declared and has no identity here (ADR 0053 Slice B
/// amendment, item 5).
fn identity(
	taxonomy: &Taxonomy,
	route: Route<'_>,
) -> Option<(omp_catalog::ClassId, omp_catalog::FamilyId, Option<omp_core::SemVer>)> {
	let model = route.model.trim();
	if model.is_empty() || model.contains('/') {
		return None;
	}
	let (class, family, revision) = taxonomy.classify_id(model).ok()?;
	let family = family?;
	Some((class, family, revision))
}

/// Whether two raw ids are the same after lowercasing and trimming.
fn same_after_normalizing(left: &str, right: &str) -> bool {
	left.trim().eq_ignore_ascii_case(right.trim())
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
	/// models the same. The raw ids must also match.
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
			(route("x", "unknown-thing-9"), route("anthropic", "claude-opus-4-5")),
			(route("anthropic", "claude-opus-4-5"), route("x", "unknown-thing-9")),
			(route("x", "unknown-thing-9"), route("x", "unknown-thing-9")),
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
					let record = assess(Producer::Route(route("p", producer)), route("j", judge), cause);
					match record.value {
						IndependenceValue::NotIndependent | IndependenceValue::Unknown => {},
					}
				}
			}
		}
	}
}
