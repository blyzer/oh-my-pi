//! In-process route runtime evidence producer (ADR 0077 Decision 1, PRV-01).
//!
//! One [`RouteEvidenceObserver`] belongs to one published
//! [`Registry`](crate::registry::Registry). The registry's dispatch path folds
//! every finished route attempt into it, and the
//! [`Router`](crate::router::Router) reads the result as
//! [`RuntimeRouteEvidence`] when it ranks candidates.
//!
//! The state is deterministic and memory-only. It is scoped to the registry's
//! generation: a rebuilt registry starts with an empty observer, so evidence
//! never outlives the catalog and route stacks it describes. Nothing is
//! persisted, and no account identity is stored; evidence is keyed by
//! [`RouteId`] alone.
//!
//! The observer only degrades or favors a route in ranking. It never reports
//! [`RouteHealth::Unavailable`], which rejects a candidate; that state belongs
//! to the circuit breaker of ADR 0077 Decision 3 (PRV-03), deferred until its
//! benchmark sets a failure rate and window.

use std::{
	collections::{HashMap, VecDeque},
	sync::Arc,
	time::{Duration, Instant},
};

use dashmap::DashMap;

use crate::{
	catalog::RouteId,
	error::ErrorKind,
	plan::{CapabilityAvailability, RouteHealth, RuntimeRouteEvidence},
};

/// Weight of the smoothed latency against one new sample, as `previous : new`.
const LATENCY_PREVIOUS_WEIGHT: u128 = 3;
/// Weight of one new latency sample against the smoothed latency.
const LATENCY_SAMPLE_WEIGHT: u128 = 1;

/// Fixed constants of the observer's state machine.
///
/// The defaults are provisional. The failure rate and window that justify any
/// stronger measure are set by the OQ-11 benchmark (ADR 0077, owner question
/// O2), not by this record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteEvidencePolicy {
	/// Route-attributable failures inside [`Self::window`] that degrade a route;
	/// zero behaves as one.
	pub degrade_after: u32,
	/// Trailing interval in which failures are counted.
	pub window:        Duration,
	/// How long an observation keeps ranking its route before it expires and the
	/// route is ranked as if it had never been observed.
	pub decay:         Duration,
}

impl Default for RouteEvidencePolicy {
	fn default() -> Self {
		Self {
			degrade_after: 3,
			window:        Duration::from_secs(60),
			decay:         Duration::from_secs(300),
		}
	}
}

/// How one finished route attempt ended, reduced to what route ranking may use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptClass {
	/// The route returned an answer.
	Succeeded,
	/// The route or its provider endpoint failed.
	RouteFault,
	/// The provider refused the attempt because the account reached a usage or
	/// billing limit, so the failure is account-scoped rather than route-scoped.
	UsageLimited,
	/// The failure belongs to the account, the request, the caller or the model
	/// output, so it says nothing about the route.
	Unattributed,
}

impl AttemptClass {
	/// Classifies a failed attempt from its structured failure category.
	///
	/// Rate, quota and payment failures are account-scoped usage limits and
	/// belong to the account pool (PRV-02); counting them here would route
	/// around a provider's usage limits (ADR 0077 Decision 4). Credential and
	/// other request, caller and model-output failures say nothing about the
	/// route either. `ResourceExhausted` is what HTTP 5xx and provider overload
	/// responses map to. A deadline is not attributed because the caller's
	/// budget, not the route, may have run out.
	pub const fn from_error_kind(kind: ErrorKind) -> Self {
		match kind {
			ErrorKind::Dns
			| ErrorKind::Tls
			| ErrorKind::Connectivity
			| ErrorKind::Protocol
			| ErrorKind::StreamCorruption
			| ErrorKind::ProviderContractMismatch
			| ErrorKind::ResourceExhausted => Self::RouteFault,
			ErrorKind::RateLimited | ErrorKind::QuotaExhausted | ErrorKind::PaymentRequired => {
				Self::UsageLimited
			},
			ErrorKind::Cancelled
			| ErrorKind::DeadlineExceeded
			| ErrorKind::BudgetExhausted
			| ErrorKind::PolicyBufferExceeded
			| ErrorKind::Authentication
			| ErrorKind::CredentialStorageUnavailable
			| ErrorKind::Authorization
			| ErrorKind::AccountDisabled
			| ErrorKind::InvalidRequest
			| ErrorKind::TargetNotFound
			| ErrorKind::CapabilityUnknown
			| ErrorKind::CodecMismatch
			| ErrorKind::RouteUnavailable
			| ErrorKind::StalePlan
			| ErrorKind::ReplayRequired
			| ErrorKind::StagingRequired
			| ErrorKind::CapabilityMismatch
			| ErrorKind::ContextOverflow
			| ErrorKind::PayloadRejected
			| ErrorKind::ContentFilter
			| ErrorKind::SafetyRefusal
			| ErrorKind::MalformedModelOutput
			| ErrorKind::StructuredOutputFailure
			| ErrorKind::ToolNonCompliance
			| ErrorKind::RepeatedReasoning
			| ErrorKind::RepeatedToolCall
			| ErrorKind::EmptyCompletion
			| ErrorKind::EmptyOutput
			| ErrorKind::SessionExpired
			| ErrorKind::SessionConflict
			| ErrorKind::LocalModelUnavailable
			| ErrorKind::NativeRequestRejected
			| ErrorKind::InternalInvariant => Self::Unattributed,
		}
	}
}

/// One finished route attempt, free of payloads, credentials and account
/// identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttemptObservation {
	/// Route that served the attempt.
	pub route:       RouteId,
	/// How the attempt ended.
	pub class:       AttemptClass,
	/// Time from dispatching the route service until it returned an answer or a
	/// failure.
	pub handshake:   Duration,
	/// Time from dispatch to the first decoded frame, when the receipt carries
	/// one.
	pub first_chunk: Option<Duration>,
}

impl AttemptObservation {
	/// Time until the route first produced usable output: the later of the
	/// handshake and the first chunk.
	pub fn time_to_output(&self) -> Duration {
		self
			.first_chunk
			.map_or(self.handshake, |chunk| chunk.max(self.handshake))
	}
}

/// Deterministic per-route fold of finished attempts for one registry
/// generation.
///
/// Clones share one state.
#[derive(Clone, Debug)]
pub struct RouteEvidenceObserver {
	inner: Arc<ObserverState>,
}

#[derive(Debug)]
struct ObserverState {
	generation: u64,
	policy:     RouteEvidencePolicy,
	routes:     DashMap<RouteId, RouteState>,
}

impl RouteEvidenceObserver {
	/// Creates an empty observer for one registry generation.
	pub fn new(generation: u64, policy: RouteEvidencePolicy) -> Self {
		Self { inner: Arc::new(ObserverState { generation, policy, routes: DashMap::new() }) }
	}

	/// Returns the registry generation this observer describes.
	pub fn generation(&self) -> u64 {
		self.inner.generation
	}

	/// Returns the constants this observer folds with.
	pub fn policy(&self) -> RouteEvidencePolicy {
		self.inner.policy
	}

	/// Folds one finished attempt observed at `now`.
	///
	/// Usage-limited and unattributed failures leave no route trace.
	pub fn record(&self, observation: &AttemptObservation, now: Instant) {
		if matches!(observation.class, AttemptClass::UsageLimited | AttemptClass::Unattributed) {
			return;
		}
		self
			.inner
			.routes
			.entry(observation.route.clone())
			.or_default()
			.fold(observation, now, self.inner.policy);
	}

	/// Returns the evidence for one route at `now`, or `None` when the route has
	/// no live observation and must rank as unobserved.
	pub fn route_evidence(&self, route: &RouteId, now: Instant) -> Option<RuntimeRouteEvidence> {
		let state = self.inner.routes.get(route)?;
		state.evidence(route, self.inner.generation, now)
	}

	/// Returns the evidence of every route with a live observation at `now`.
	pub fn evidence(&self, now: Instant) -> HashMap<RouteId, RuntimeRouteEvidence> {
		self
			.inner
			.routes
			.iter()
			.filter_map(|entry| {
				entry
					.value()
					.evidence(entry.key(), self.inner.generation, now)
					.map(|evidence| (entry.key().clone(), evidence))
			})
			.collect()
	}
}

/// Mutable fold state of one route.
#[derive(Debug, Default)]
struct RouteState {
	/// Route-attributable failures still inside the counting window.
	failures:       VecDeque<Instant>,
	/// The route ranks as degraded until this instant.
	degraded_until: Option<Instant>,
	/// The route ranks as healthy until this instant.
	healthy_until:  Option<Instant>,
	/// Smoothed time to first output of successful attempts.
	latency:        Option<Duration>,
}

impl RouteState {
	fn fold(&mut self, observation: &AttemptObservation, now: Instant, policy: RouteEvidencePolicy) {
		match observation.class {
			AttemptClass::Succeeded => {
				self.healthy_until = Some(later(self.healthy_until, deadline(now, policy.decay)));
				let sample = observation.time_to_output();
				self.latency = Some(
					self
						.latency
						.map_or(sample, |previous| smooth_latency(previous, sample)),
				);
			},
			AttemptClass::RouteFault => {
				while self
					.failures
					.front()
					.is_some_and(|oldest| now.saturating_duration_since(*oldest) >= policy.window)
				{
					self.failures.pop_front();
				}
				self.failures.push_back(now);
				let degraded = self.degraded_until.is_some_and(|until| now < until);
				if degraded || self.failures.len() >= policy.degrade_after.max(1) as usize {
					// A failure while degraded extends the hold-down. The counter
					// restarts so the route needs fresh failures after it restores.
					self.degraded_until = Some(later(self.degraded_until, deadline(now, policy.decay)));
					self.failures.clear();
				}
			},
			AttemptClass::UsageLimited | AttemptClass::Unattributed => {},
		}
	}

	fn evidence(
		&self,
		route: &RouteId,
		generation: u64,
		now: Instant,
	) -> Option<RuntimeRouteEvidence> {
		let health = if self.degraded_until.is_some_and(|until| now < until) {
			RouteHealth::Degraded
		} else if self.healthy_until.is_some_and(|until| now < until) {
			RouteHealth::Healthy
		} else {
			return None;
		};
		Some(RuntimeRouteEvidence {
			route: route.clone(),
			generation,
			health,
			quota_millionths: 0,
			latency: self.latency.unwrap_or(Duration::MAX),
			affinity: false,
			operation: CapabilityAvailability::Native,
			capabilities: Arc::from([]),
		})
	}
}

fn deadline(now: Instant, span: Duration) -> Instant {
	now.checked_add(span).unwrap_or(now)
}

fn later(current: Option<Instant>, candidate: Instant) -> Instant {
	current.map_or(candidate, |current| current.max(candidate))
}

fn smooth_latency(previous: Duration, sample: Duration) -> Duration {
	let nanos = (previous.as_nanos() * LATENCY_PREVIOUS_WEIGHT
		+ sample.as_nanos() * LATENCY_SAMPLE_WEIGHT)
		/ (LATENCY_PREVIOUS_WEIGHT + LATENCY_SAMPLE_WEIGHT);
	Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
	use super::*;

	const GENERATION: u64 = 7;

	fn observer() -> RouteEvidenceObserver {
		RouteEvidenceObserver::new(GENERATION, RouteEvidencePolicy::default())
	}

	fn route(name: &str) -> RouteId {
		RouteId::from(name)
	}

	fn observation(route: &RouteId, class: AttemptClass, millis: u64) -> AttemptObservation {
		AttemptObservation {
			route: route.clone(),
			class,
			handshake: Duration::from_millis(millis),
			first_chunk: None,
		}
	}

	fn fail(observer: &RouteEvidenceObserver, route: &RouteId, at: Instant) {
		observer.record(&observation(route, AttemptClass::RouteFault, 5), at);
	}

	fn health(
		observer: &RouteEvidenceObserver,
		route: &RouteId,
		at: Instant,
	) -> Option<RouteHealth> {
		observer
			.route_evidence(route, at)
			.map(|evidence| evidence.health)
	}

	#[test]
	fn unobserved_route_has_no_evidence() {
		let observer = observer();
		let now = Instant::now();
		assert_eq!(observer.route_evidence(&route("a"), now), None);
		assert!(observer.evidence(now).is_empty());
	}

	#[test]
	fn failures_below_the_threshold_leave_the_route_unranked() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let threshold = observer.policy().degrade_after;
		for step in 0..threshold - 1 {
			fail(&observer, &a, base + Duration::from_secs(u64::from(step)));
		}
		assert_eq!(health(&observer, &a, base + Duration::from_secs(10)), None);
	}

	#[test]
	fn threshold_failures_inside_the_window_degrade_the_route() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		for step in 0..observer.policy().degrade_after {
			fail(&observer, &a, base + Duration::from_secs(u64::from(step)));
		}
		let evidence = observer
			.route_evidence(&a, base + Duration::from_secs(5))
			.expect("degraded route keeps evidence");
		assert_eq!(evidence.health, RouteHealth::Degraded);
		assert_eq!(evidence.generation, GENERATION);
		assert_eq!(evidence.route, a);
		assert_eq!(evidence.latency, Duration::MAX, "no success, so no latency");
		assert_eq!(evidence.quota_millionths, 0);
		assert!(!evidence.affinity);
	}

	#[test]
	fn failures_spread_beyond_the_window_never_accumulate() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let window = observer.policy().window;
		for step in 0..10_u32 {
			fail(&observer, &a, base + window * step);
		}
		assert_eq!(health(&observer, &a, base + window * 10), None);
	}

	#[test]
	fn a_failure_exactly_one_window_old_no_longer_counts() {
		let observer = RouteEvidenceObserver::new(GENERATION, RouteEvidencePolicy {
			degrade_after: 2,
			window:        Duration::from_secs(10),
			decay:         Duration::from_secs(100),
		});
		let a = route("a");
		let base = Instant::now();
		fail(&observer, &a, base);
		fail(&observer, &a, base + Duration::from_secs(10));
		assert_eq!(health(&observer, &a, base + Duration::from_secs(11)), None);
		fail(&observer, &a, base + Duration::from_secs(19));
		assert_eq!(
			health(&observer, &a, base + Duration::from_secs(20)),
			Some(RouteHealth::Degraded),
			"two failures nine seconds apart are inside the window"
		);
	}

	#[test]
	fn a_degraded_route_is_eligible_again_after_the_decay_interval() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let decay = observer.policy().decay;
		for _ in 0..observer.policy().degrade_after {
			fail(&observer, &a, base);
		}
		let just_before = (base + decay)
			.checked_sub(Duration::from_nanos(1))
			.expect("decay deadline");
		assert_eq!(health(&observer, &a, just_before), Some(RouteHealth::Degraded));
		assert_eq!(health(&observer, &a, base + decay), None);
	}

	#[test]
	fn a_failure_while_degraded_extends_the_hold_down() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let decay = observer.policy().decay;
		for _ in 0..observer.policy().degrade_after {
			fail(&observer, &a, base);
		}
		let later = base + decay / 2;
		fail(&observer, &a, later);
		assert_eq!(
			health(&observer, &a, base + decay),
			Some(RouteHealth::Degraded),
			"one more failure restarts the hold-down"
		);
		assert_eq!(health(&observer, &a, later + decay), None);
	}

	#[test]
	fn a_restored_route_needs_fresh_failures_to_degrade_again() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let policy = observer.policy();
		for _ in 0..policy.degrade_after {
			fail(&observer, &a, base);
		}
		let restored = base + policy.decay;
		fail(&observer, &a, restored);
		assert_eq!(health(&observer, &a, restored), None, "one failure is below the threshold");
	}

	#[test]
	fn a_success_does_not_lift_a_hold_down_but_outlives_it_as_healthy() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		let policy = observer.policy();
		for _ in 0..policy.degrade_after {
			fail(&observer, &a, base);
		}
		let success_at = base + Duration::from_secs(1);
		observer.record(&observation(&a, AttemptClass::Succeeded, 40), success_at);
		assert_eq!(health(&observer, &a, success_at), Some(RouteHealth::Degraded));
		let restored = base + policy.decay;
		assert_eq!(health(&observer, &a, restored), Some(RouteHealth::Healthy));
		assert_eq!(health(&observer, &a, success_at + policy.decay), None);
	}

	#[test]
	fn success_reports_smoothed_latency_and_expires_after_the_decay_interval() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		observer.record(&observation(&a, AttemptClass::Succeeded, 100), base);
		observer.record(&observation(&a, AttemptClass::Succeeded, 200), base);
		let evidence = observer
			.route_evidence(&a, base)
			.expect("a success is live evidence");
		assert_eq!(evidence.health, RouteHealth::Healthy);
		assert_eq!(evidence.latency, Duration::from_millis(125), "(3 * 100ms + 200ms) / 4");
		assert_eq!(health(&observer, &a, base + observer.policy().decay), None);
	}

	#[test]
	fn the_first_chunk_replaces_the_handshake_when_it_is_later() {
		let a = route("a");
		let mut streamed = observation(&a, AttemptClass::Succeeded, 30);
		streamed.first_chunk = Some(Duration::from_millis(90));
		assert_eq!(streamed.time_to_output(), Duration::from_millis(90));
		streamed.first_chunk = Some(Duration::from_millis(10));
		assert_eq!(streamed.time_to_output(), Duration::from_millis(30));
		streamed.first_chunk = None;
		assert_eq!(streamed.time_to_output(), Duration::from_millis(30));
	}

	#[test]
	fn failures_do_not_move_the_latency_of_a_route_that_also_succeeded() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		observer.record(&observation(&a, AttemptClass::Succeeded, 80), base);
		for _ in 0..observer.policy().degrade_after {
			observer.record(&observation(&a, AttemptClass::RouteFault, 9_000), base);
		}
		let evidence = observer.route_evidence(&a, base).expect("degraded");
		assert_eq!(evidence.health, RouteHealth::Degraded);
		assert_eq!(evidence.latency, Duration::from_millis(80));
	}

	#[test]
	fn usage_limited_failures_leave_no_trace() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		for _ in 0..10 * observer.policy().degrade_after {
			observer.record(&observation(&a, AttemptClass::UsageLimited, 1), base);
		}
		assert!(observer.evidence(base).is_empty());
	}

	#[test]
	fn unattributed_failures_leave_no_trace() {
		let observer = observer();
		let a = route("a");
		let base = Instant::now();
		for _ in 0..10 * observer.policy().degrade_after {
			observer.record(&observation(&a, AttemptClass::Unattributed, 1), base);
		}
		assert!(observer.evidence(base).is_empty());
	}

	#[test]
	fn error_kinds_classify_route_faults_apart_from_account_request_and_caller_failures() {
		for kind in [
			ErrorKind::Dns,
			ErrorKind::Tls,
			ErrorKind::Connectivity,
			ErrorKind::Protocol,
			ErrorKind::StreamCorruption,
			ErrorKind::ProviderContractMismatch,
			ErrorKind::ResourceExhausted,
		] {
			assert_eq!(AttemptClass::from_error_kind(kind), AttemptClass::RouteFault, "{kind:?}");
		}
		for kind in [ErrorKind::RateLimited, ErrorKind::QuotaExhausted, ErrorKind::PaymentRequired] {
			assert_eq!(AttemptClass::from_error_kind(kind), AttemptClass::UsageLimited, "{kind:?}");
		}
		for kind in [
			ErrorKind::Authentication,
			ErrorKind::Authorization,
			ErrorKind::AccountDisabled,
			ErrorKind::InvalidRequest,
			ErrorKind::ContextOverflow,
			ErrorKind::Cancelled,
			ErrorKind::DeadlineExceeded,
			ErrorKind::BudgetExhausted,
			ErrorKind::EmptyCompletion,
			ErrorKind::SafetyRefusal,
		] {
			assert_eq!(AttemptClass::from_error_kind(kind), AttemptClass::Unattributed, "{kind:?}");
		}
	}

	#[test]
	fn routes_fold_independently_and_clones_share_state() {
		let observer = observer();
		let shared = observer.clone();
		let (a, b) = (route("a"), route("b"));
		let base = Instant::now();
		for _ in 0..observer.policy().degrade_after {
			fail(&shared, &a, base);
		}
		shared.record(&observation(&b, AttemptClass::Succeeded, 10), base);
		let evidence = observer.evidence(base);
		assert_eq!(evidence.len(), 2);
		assert_eq!(evidence[&a].health, RouteHealth::Degraded);
		assert_eq!(evidence[&b].health, RouteHealth::Healthy);
	}

	#[test]
	fn separate_observers_never_share_evidence_across_generations() {
		let first = RouteEvidenceObserver::new(1, RouteEvidencePolicy::default());
		let second = RouteEvidenceObserver::new(2, RouteEvidencePolicy::default());
		let a = route("a");
		let base = Instant::now();
		for _ in 0..first.policy().degrade_after {
			fail(&first, &a, base);
		}
		assert_eq!(
			first
				.route_evidence(&a, base)
				.map(|evidence| evidence.generation),
			Some(1)
		);
		assert_eq!(second.route_evidence(&a, base), None);
		assert_eq!(second.generation(), 2);
	}

	#[test]
	fn a_zero_threshold_behaves_as_one() {
		let observer = RouteEvidenceObserver::new(GENERATION, RouteEvidencePolicy {
			degrade_after: 0,
			..RouteEvidencePolicy::default()
		});
		let a = route("a");
		let base = Instant::now();
		fail(&observer, &a, base);
		assert_eq!(health(&observer, &a, base), Some(RouteHealth::Degraded));
	}
}
