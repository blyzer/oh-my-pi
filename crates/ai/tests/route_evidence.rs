//! Route runtime evidence producers (ADR 0077 Decision 1, PRV-01).
//!
//! Registry dispatch folds every finished route attempt into the registry's
//! observer, and the router ranks on what the observer has seen. Every route is
//! a fake, so no provider is contacted and no quota is consumed.

mod support;

use std::{
	collections::HashMap,
	sync::Arc,
	time::{Duration, Instant},
};

use omp_ai::{
	RequestId,
	call::{CallMeta, ChatRequest, Target},
	client::Client,
	error::ErrorKind,
	layer::stack::BuiltinConfig,
	plan::{CapabilityAvailability, ExecutionPlan, RouteHealth, RuntimeRouteEvidence},
	receipt::ExecutionBudget,
	registry::Registry,
	route_evidence::RouteEvidencePolicy,
	router::Router,
};
use omp_catalog::{Catalog, RouteId};
use support::{auth, route_factory};

fn chat_request() -> ChatRequest {
	ChatRequest {
		messages:          Arc::from([]),
		tools:             Arc::from([]),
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
	}
}

fn degrade_after(degrade_after: u32) -> RouteEvidencePolicy {
	RouteEvidencePolicy { degrade_after, ..RouteEvidencePolicy::default() }
}

/// A registry whose every route is a fake, called through one embedded-catalog
/// chat model that plans two routes for the same model.
struct Harness {
	registry:     Registry,
	probe:        route_factory::RouteProbe,
	meta:         CallMeta,
	request:      ChatRequest,
	/// The route an unobserved registry plans first.
	preferred:    RouteId,
	/// The route planned right after it for the same model.
	equivalent:   RouteId,
	_credentials: tempfile::TempDir,
}

impl Harness {
	fn new(policy: RouteEvidencePolicy) -> Self {
		let catalog = Arc::new(Catalog::embedded().clone());
		let probe = route_factory::RouteProbe::default();
		let (auth_manager, credentials) = auth::headless_manager(Arc::clone(&catalog));
		let registry = Registry::builder(Arc::clone(&catalog))
			.with_route_evidence_policy(policy)
			.with_builtins(BuiltinConfig::new(Arc::new(probe.clone())).with_auth_manager(auth_manager))
			.unwrap()
			.build()
			.unwrap();
		let router = Router::new(registry.clone(), Duration::from_secs(30));
		let request = chat_request();
		for model in catalog
			.models()
			.iter()
			.filter(|model| route_factory::supports_chat(model) && model.routes.len() > 1)
		{
			let meta = CallMeta {
				id:             RequestId::from("route-evidence"),
				target:         Target::Model(model.key.clone()),
				deadline:       None,
				budget:         ExecutionBudget::default(),
				session:        None,
				debug_session:  None,
				response_hooks: Default::default(),
				chain:          std::sync::Arc::from([]),
			};
			let Ok(planned) =
				Client::new(registry.service(), router.clone(), meta.clone()).plan(&request)
			else {
				continue;
			};
			let plan = planned.execution_plan();
			let Some(equivalent) = plan
				.fallbacks
				.iter()
				.find(|fallback| fallback.model == plan.model && fallback.route != plan.route)
			else {
				continue;
			};
			let (preferred, equivalent) = (plan.route.clone(), equivalent.route.clone());
			return Self {
				registry,
				probe,
				meta,
				request,
				preferred,
				equivalent,
				_credentials: credentials,
			};
		}
		panic!("the embedded catalog must retain a chat model with two plannable routes");
	}

	/// A production-shaped router: it reads only what the registry observed.
	fn router(&self) -> Router {
		Router::new(self.registry.clone(), Duration::from_secs(30))
	}

	/// Plans one chat call without executing it.
	fn plan(&self, router: &Router) -> ExecutionPlan {
		Client::new(self.registry.service(), router.clone(), self.meta.clone())
			.plan(&self.request)
			.expect("the chat call plans")
			.execution_plan()
			.clone()
	}

	/// Plans and executes one chat call; a failure reports its kind.
	async fn call(&self, router: &Router) -> Result<(), ErrorKind> {
		let mut client = Client::new(self.registry.service(), router.clone(), self.meta.clone());
		let planned = client.plan(&self.request).expect("the chat call plans");
		match client.execute_plan(planned).await {
			Ok(output) => {
				drop(output);
				Ok(())
			},
			Err(error) => Err(error.kind),
		}
	}
}

#[tokio::test]
async fn route_faults_degrade_the_failing_route_in_later_plans() {
	let harness = Harness::new(degrade_after(2));
	let router = harness.router();
	harness
		.probe
		.fail_route(&harness.preferred, ErrorKind::Connectivity);

	assert_eq!(harness.call(&router).await, Err(ErrorKind::Connectivity));
	assert_eq!(
		harness.plan(&router).route,
		harness.preferred,
		"one fault is below the degrade threshold"
	);

	assert_eq!(harness.call(&router).await, Err(ErrorKind::Connectivity));
	let plan = harness.plan(&router);
	assert_eq!(
		plan.route, harness.equivalent,
		"the second fault ranks the route below its equivalent"
	);
	let demoted = plan
		.fallbacks
		.iter()
		.find(|fallback| fallback.route == harness.preferred)
		.expect("a degraded route stays eligible as a fallback");
	assert_eq!(demoted.runtime_evidence.health, RouteHealth::Degraded);
	assert_eq!(demoted.runtime_evidence.generation, harness.registry.generation());
}

#[tokio::test]
async fn failures_that_say_nothing_about_the_route_leave_ranking_and_evidence_alone() {
	let harness = Harness::new(degrade_after(1));
	let router = harness.router();
	for kind in [
		ErrorKind::RateLimited,
		ErrorKind::QuotaExhausted,
		ErrorKind::PaymentRequired,
		ErrorKind::Authentication,
		ErrorKind::InvalidRequest,
	] {
		harness.probe.fail_route(&harness.preferred, kind);
		assert_eq!(harness.call(&router).await, Err(kind));
	}

	assert_eq!(harness.plan(&router).route, harness.preferred);
	assert!(
		harness
			.registry
			.route_evidence()
			.evidence(Instant::now())
			.is_empty()
	);
}

#[tokio::test]
async fn a_served_attempt_is_timed_and_ranks_its_route_healthy() {
	let harness = Harness::new(RouteEvidencePolicy::default());
	let router = harness.router();
	let delay = Duration::from_millis(40);
	harness.probe.delay_route(&harness.preferred, delay);

	assert_eq!(harness.call(&router).await, Ok(()));
	let evidence = harness
		.registry
		.route_evidence()
		.route_evidence(&harness.preferred, Instant::now())
		.expect("a served attempt is live evidence");
	assert_eq!(evidence.health, RouteHealth::Healthy);
	assert_eq!(evidence.generation, harness.registry.generation());
	assert!(
		evidence.latency >= delay,
		"latency {:?} is shorter than the route's delay",
		evidence.latency
	);
	assert!(
		evidence.latency < Duration::from_secs(5),
		"latency {:?} is not a measurement",
		evidence.latency
	);

	let plan = harness.plan(&router);
	assert_eq!(plan.route, harness.preferred);
	assert_eq!(plan.runtime_evidence.health, RouteHealth::Healthy);
	assert_eq!(plan.runtime_evidence.latency, evidence.latency, "the plan carries the observation");
}

#[tokio::test]
async fn every_attempt_of_a_fallback_chain_is_observed() {
	let harness = Harness::new(degrade_after(1));
	let router = harness.router();
	harness
		.probe
		.reject_route(&harness.preferred, ErrorKind::Connectivity);

	assert_eq!(harness.call(&router).await, Ok(()), "the equivalent route serves the call");
	let observed = harness.registry.route_evidence().evidence(Instant::now());
	assert_eq!(observed[&harness.preferred].health, RouteHealth::Degraded);
	assert_eq!(observed[&harness.equivalent].health, RouteHealth::Healthy);
}

#[tokio::test]
async fn explicit_runtime_evidence_wins_over_observed_evidence_for_the_same_route() {
	let harness = Harness::new(degrade_after(1));
	let observing = harness.router();
	harness
		.probe
		.fail_route(&harness.preferred, ErrorKind::Connectivity);
	assert_eq!(harness.call(&observing).await, Err(ErrorKind::Connectivity));
	assert_eq!(harness.plan(&observing).route, harness.equivalent);

	let pinned = RuntimeRouteEvidence {
		route:            harness.preferred.clone(),
		generation:       harness.registry.generation(),
		health:           RouteHealth::Healthy,
		quota_millionths: 0,
		latency:          Duration::ZERO,
		affinity:         false,
		operation:        CapabilityAvailability::Native,
		capabilities:     Arc::from([]),
	};
	let overriding = harness
		.router()
		.with_runtime_evidence(HashMap::from([(harness.preferred.clone(), pinned)]));
	let plan = harness.plan(&overriding);
	assert_eq!(plan.route, harness.preferred, "explicit evidence replaces the observation");
	assert_eq!(plan.runtime_evidence.health, RouteHealth::Healthy);
}
