//! Effect reconcilers and the run-start refusal (ADR 0051 D5, R1).
//!
//! A phase that declares an external effect (a push, a pull request, a merge)
//! carries an idempotency key per attempt. Recovery asks the system that owns
//! the effect whether it happened, through a reconciler registered under the
//! effect's name. A run whose definition declares an effect with no registered
//! reconciler is refused before it starts, so no run reaches recovery with an
//! effect nobody can reconcile.

use std::{future::Future, pin::Pin, sync::Arc};

use omp_core::{FastHashMap, Str};
use omp_journal::idempotency::IdempotencyKey;
use thiserror::Error;

/// An opaque reference to the record the owning system keeps for an effect, for
/// example a pull-request URL. It is evidence only: ADW decides the phase from
/// it and its gates (ADR 0053), never because the effect happened (R1).
pub type EvidenceRef = Str;

/// What a reconciler found for one effect of one attempt.
#[derive(Clone, Debug, PartialEq, Eq, strum::IntoStaticStr)]
pub enum Reconciliation {
	/// The owning system has the effect; the reference is its evidence.
	#[strum(serialize = "happened")]
	Happened(EvidenceRef),
	/// The owning system has no such effect.
	#[strum(serialize = "not happened")]
	NotHappened,
	/// The reconciler cannot decide. Recovery treats this as needing a human.
	#[strum(serialize = "unknown")]
	Unknown,
}

/// The attempt a reconciler is asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectContext {
	/// The run id (a ULID).
	pub run:     Str,
	/// The phase name.
	pub phase:   Str,
	/// The 1-based attempt ordinal.
	pub attempt: u32,
	/// The effect name, for example `pr.create`.
	pub effect:  Str,
}

/// A boxed future, so a reconciler can be held by name in a registry.
pub type Reconciling<'a> = Pin<Box<dyn Future<Output = Reconciliation> + Send + 'a>>;

/// Asks the system that owns one effect whether the effect happened.
pub trait Reconciler: Send + Sync {
	/// Looks up the effect identified by `key` in the owning system.
	fn reconcile<'a>(
		&'a self,
		key: &'a IdempotencyKey,
		context: &'a EffectContext,
	) -> Reconciling<'a>;
}

/// Reconcilers keyed by effect name. The host owns the registry.
#[derive(Clone, Default)]
pub struct ReconcilerRegistry {
	reconcilers: FastHashMap<Str, Arc<dyn Reconciler>>,
}

impl ReconcilerRegistry {
	/// Registers the reconciler for `effect`, replacing any earlier one.
	pub fn register(&mut self, effect: &str, reconciler: Arc<dyn Reconciler>) {
		self.reconcilers.insert(Str::new(effect), reconciler);
	}

	/// The reconciler for `effect`, when one is registered.
	#[must_use]
	pub fn get(&self, effect: &str) -> Option<&Arc<dyn Reconciler>> {
		self.reconcilers.get(&Str::new(effect))
	}
}

/// A declared effect that no reconciler serves, so the run refuses to start.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("effect `{effect}` has no registered reconciler; the run refuses to start (ADR 0051 R1)")]
pub struct MissingReconciler {
	/// The first missing effect, in name order.
	pub effect: Str,
}

/// Refuses a run unless every declared effect has a registered reconciler.
///
/// Reports the first missing effect in name order, so the message is stable.
///
/// # Errors
///
/// [`MissingReconciler`] naming the first declared effect with no reconciler.
pub fn check_declared(
	declared: &[Str],
	registry: &ReconcilerRegistry,
) -> Result<(), MissingReconciler> {
	let mut missing: Vec<&Str> = declared
		.iter()
		.filter(|effect| registry.get(effect.as_str()).is_none())
		.collect();
	missing.sort_by(|a, b| a.as_str().cmp(b.as_str()));
	match missing.first() {
		Some(effect) => Err(MissingReconciler { effect: (*effect).clone() }),
		None => Ok(()),
	}
}

/// How the reconciled effects of one attempt settle its recovery (ADR 0051 R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectSettlement {
	/// The attempt declared no effect; there is nothing to reconcile.
	NoEffects,
	/// Every effect happened. ADW settles the phase from this evidence and its
	/// gates, never by accepting it because the effect happened.
	Happened(Vec<EvidenceRef>),
	/// No effect happened, so the attempt is safe to record as not happened.
	NotHappened,
	/// Mixed results, or any unknown: a human decides.
	NeedsHuman,
}

/// Decides the settlement of one attempt from its effects' reconciliations.
///
/// Settles only when every effect happened or every effect did not. Any unknown
/// result, and any mix of the two, needs a human.
#[must_use]
pub fn settle_effects(results: &[Reconciliation]) -> EffectSettlement {
	if results.is_empty() {
		return EffectSettlement::NoEffects;
	}
	if results
		.iter()
		.any(|result| matches!(result, Reconciliation::Unknown))
	{
		return EffectSettlement::NeedsHuman;
	}
	let evidence: Vec<EvidenceRef> = results
		.iter()
		.filter_map(|result| match result {
			Reconciliation::Happened(reference) => Some(reference.clone()),
			_ => None,
		})
		.collect();
	if evidence.len() == results.len() {
		EffectSettlement::Happened(evidence)
	} else if evidence.is_empty() {
		EffectSettlement::NotHappened
	} else {
		EffectSettlement::NeedsHuman
	}
}

#[cfg(test)]
mod tests {
	use std::future::ready;

	use omp_journal::runlog::EffectKey;

	use super::*;

	/// Answers with the key and attempt it was asked about, so a test can see
	/// that the registry hands the right identity through the boxed future.
	struct Echo;

	impl Reconciler for Echo {
		fn reconcile<'a>(
			&'a self,
			key: &'a IdempotencyKey,
			context: &'a EffectContext,
		) -> Reconciling<'a> {
			let evidence = Str::from(format!("{}#{}", key.as_str(), context.attempt));
			Box::pin(ready(Reconciliation::Happened(evidence)))
		}
	}

	fn names(text: &[&str]) -> Vec<Str> {
		text.iter().map(|name| Str::new(name)).collect()
	}

	#[test]
	fn a_run_with_no_declared_effect_starts_with_an_empty_registry() {
		assert!(check_declared(&[], &ReconcilerRegistry::default()).is_ok());
	}

	#[test]
	fn a_run_refuses_to_start_when_a_declared_effect_has_no_reconciler() {
		let error =
			check_declared(&names(&["pr.create", "git.push"]), &ReconcilerRegistry::default())
				.expect_err("nothing is registered");
		assert_eq!(error.effect.as_str(), "git.push", "the first missing effect in name order");
	}

	#[test]
	fn a_run_starts_when_every_declared_effect_has_a_reconciler() {
		let mut registry = ReconcilerRegistry::default();
		registry.register("git.push", Arc::new(Echo));
		registry.register("pr.create", Arc::new(Echo));
		assert!(check_declared(&names(&["pr.create", "git.push"]), &registry).is_ok());
	}

	#[test]
	fn settlement_follows_the_all_or_none_rule() {
		let happened = Reconciliation::Happened(Str::new_static("https://example/pr/1"));
		assert_eq!(settle_effects(&[]), EffectSettlement::NoEffects);
		assert_eq!(
			settle_effects(&[happened.clone(), happened.clone()]),
			EffectSettlement::Happened(vec![
				Str::new_static("https://example/pr/1"),
				Str::new_static("https://example/pr/1"),
			])
		);
		assert_eq!(
			settle_effects(&[Reconciliation::NotHappened, Reconciliation::NotHappened]),
			EffectSettlement::NotHappened
		);
		assert_eq!(
			settle_effects(&[happened.clone(), Reconciliation::NotHappened]),
			EffectSettlement::NeedsHuman,
			"a mix of happened and not happened needs a human"
		);
		assert_eq!(
			settle_effects(&[happened, Reconciliation::Unknown]),
			EffectSettlement::NeedsHuman,
			"an unknown result needs a human"
		);
	}

	#[tokio::test]
	async fn a_registered_reconciler_receives_the_key_and_the_attempt() {
		let key = EffectKey::derive("01RUN", "build", 3, "pr.create");
		let mut registry = ReconcilerRegistry::default();
		registry.register("pr.create", Arc::new(Echo));
		let reconciler = registry.get("pr.create").expect("registered");
		let context = EffectContext {
			run:     Str::new_static("01RUN"),
			phase:   Str::new_static("build"),
			attempt: 3,
			effect:  Str::new_static("pr.create"),
		};
		let result = reconciler.reconcile(&key.key, &context).await;
		assert_eq!(result, Reconciliation::Happened(Str::from(format!("{}#3", key.key.as_str()))));
	}
}
