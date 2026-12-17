use std::{
	collections::HashMap,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	task::{Context, Poll},
	time::{Duration, SystemTime},
};

use futures::future::BoxFuture;
use omp_ai::{
	answer::{Answer, AnswerBody, ChatStream, ResponseMeta},
	call::{Call, OperationCall},
	error::{Error, ErrorKind, ErrorPhase, RetryAction},
	layer::{
		LayerCall,
		stack::{RouteComposer, RouteProviderService, RouteStackFactory},
	},
	registry::RouteUnavailable,
};
use omp_catalog::{OperationKind, provider::RouteDef, snapshot::Catalog};
use omp_core::sf;
use parking_lot::Mutex;
use tower::Service;

#[derive(Clone, Default)]
pub struct RouteProbe {
	pub readiness_polls: Arc<AtomicUsize>,
	pub calls:           Arc<AtomicUsize>,
	pub called_routes:   Arc<Mutex<Vec<omp_catalog::RouteId>>>,
	/// Routes that answer every call with a failure of the stored kind. The flag
	/// lets the dispatcher fall back to another planned route.
	failing:             Arc<Mutex<HashMap<omp_catalog::RouteId, (ErrorKind, bool)>>>,
	/// Routes that hold every call for the stored time before answering.
	delays:              Arc<Mutex<HashMap<omp_catalog::RouteId, Duration>>>,
}

impl RouteProbe {
	/// Makes `route` fail every later call with `kind`, committing no output.
	pub fn fail_route(&self, route: &omp_catalog::RouteId, kind: ErrorKind) {
		self.failing.lock().insert(route.clone(), (kind, false));
	}

	/// Makes `route` reject every later call with `kind` before sending
	/// anything, so the dispatcher may fall back to another planned route.
	pub fn reject_route(&self, route: &omp_catalog::RouteId, kind: ErrorKind) {
		self.failing.lock().insert(route.clone(), (kind, true));
	}

	/// Makes `route` take `delay` before every later answer or failure.
	pub fn delay_route(&self, route: &omp_catalog::RouteId, delay: Duration) {
		self.delays.lock().insert(route.clone(), delay);
	}
}

impl RouteComposer for RouteProbe {
	fn compose(
		&self,
		_catalog: &Catalog,
		route: &RouteDef,
	) -> Result<RouteProviderService, RouteUnavailable> {
		Ok(RouteProviderService::new(CountingRoute {
			provider: route.provider.clone(),
			route:    route.id.clone(),
			probe:    self.clone(),
		}))
	}
}

impl RouteStackFactory for RouteProbe {
	fn build(
		&self,
		catalog: &Catalog,
		route: &RouteDef,
	) -> Result<RouteProviderService, RouteUnavailable> {
		self.compose(catalog, route)
	}
}

#[derive(Clone)]
struct CountingRoute {
	provider: omp_catalog::ProviderId,
	route:    omp_catalog::RouteId,
	probe:    RouteProbe,
}

impl Service<LayerCall<Call>> for CountingRoute {
	type Error = Error;
	type Future = BoxFuture<'static, Result<Answer, Error>>;
	type Response = Answer;

	fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		self.probe.readiness_polls.fetch_add(1, Ordering::SeqCst);
		Poll::Ready(Ok(()))
	}

	fn call(&mut self, request: LayerCall<Call>) -> Self::Future {
		self.probe.calls.fetch_add(1, Ordering::SeqCst);
		self.probe.called_routes.lock().push(self.route.clone());
		let LayerCall { payload: call, context } = request;
		if !matches!(&call.operation, OperationCall::Chat(_)) {
			unreachable!("route probe is constructed only for the chat planning test");
		}
		let delay = self.probe.delays.lock().get(&self.route).copied();
		let failure = self.probe.failing.lock().get(&self.route).copied();
		let provider = self.provider.clone();
		let route = self.route.clone();
		Box::pin(async move {
			if let Some(delay) = delay {
				tokio::time::sleep(delay).await;
			}
			if let Some((kind, reselect)) = failure {
				let (phase, action) = if reselect {
					(ErrorPhase::Admission, RetryAction::ReselectRoute)
				} else {
					(ErrorPhase::Connecting, RetryAction::Never)
				};
				return Err(Error::new(kind, phase, action, context.receipt()));
			}
			let meta = ResponseMeta {
				request_id: call.id,
				provider,
				route,
				model: call.execution.as_ref().and_then(|plan| plan.model.clone()),
				provider_request_id: Some(sf!("route-probe")),
				created_at: SystemTime::UNIX_EPOCH,
			};
			let body = AnswerBody::Chat(ChatStream::ordinary(Box::pin(futures::stream::empty())));
			Ok(Answer { meta, receipt: context.receipt(), body })
		})
	}
}

pub const fn supports_chat(model: &omp_catalog::ModelSpec) -> bool {
	model
		.capabilities
		.operations
		.contains_kind(OperationKind::Chat)
}
