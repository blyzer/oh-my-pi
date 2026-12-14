//! ADR 0078 S2 follow-ups: what sixteen in-process children open with the
//! shared-auth convar on and off, and what the two cost in wall time.
//!
//! Each child takes the arm `compose_kernel` takes: the published stack when
//! `gate_inherited_auth` keeps it, otherwise its own session stack. Driving
//! `compose_kernel` itself needs the environment daemon and the tool roster, so
//! this file mirrors its arm selection over the same two constructors. The gate
//! is pinned by `shared_auth_gate_tests` in `headless/kernel.rs`.

use std::{
	path::Path,
	sync::Arc,
	time::{Duration, Instant},
};

use omp_con::{Ctx, SetSource, Value};
use tokio::task::JoinSet;

use super::{
	InferenceSessionOverrides, SharedAuth,
	open_probe::{self, Kind},
	production_inference_for_child, production_inference_for_session,
};
use crate::{
	headless::kernel::{gate_inherited_auth, may_share_auth},
	subagent::settings::SV_TASK_SHARED_AUTH_STACK,
};

const CHILDREN: usize = 16;
const CONVAR: &str = "sv_task_shared_auth_stack";

/// Store opens and discovery refreshes one scenario performed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Opens {
	credential_store: usize,
	account_state:    usize,
	discovery:        usize,
}

impl Opens {
	fn under(data: &Path) -> Self {
		Self {
			credential_store: open_probe::count(Kind::CredentialStore, data),
			account_state:    open_probe::count(Kind::AccountState, data),
			discovery:        open_probe::count(Kind::Discovery, data),
		}
	}

	fn since(self, before: Self) -> Self {
		Self {
			credential_store: self.credential_store - before.credential_store,
			account_state:    self.account_state - before.account_state,
			discovery:        self.discovery - before.discovery,
		}
	}

	fn plus(self, other: Self) -> Self {
		Self {
			credential_store: self.credential_store + other.credential_store,
			account_state:    self.account_state + other.account_state,
			discovery:        self.discovery + other.discovery,
		}
	}

	fn line(self) -> String {
		format!("{}/{}/{}", self.credential_store, self.account_state, self.discovery)
	}
}

/// The same count of every kind of open.
const fn each(n: usize) -> Opens {
	Opens { credential_store: n, account_state: n, discovery: n }
}

fn context(shared_on: bool) -> Ctx {
	let ctx = Ctx::new();
	ctx.set_value(CONVAR, Value::Bool(shared_on), SetSource::Code)
		.expect("shared-auth convar");
	ctx
}

fn session(ctx: Arc<Ctx>) -> InferenceSessionOverrides {
	InferenceSessionOverrides { con: Some(ctx), ..InferenceSessionOverrides::default() }
}

fn registry() -> Arc<omp_tool::Registry> {
	Arc::new(omp_tool::Registry::default())
}

/// One child's composition, arm for arm as `compose_kernel` selects it.
async fn compose_child(
	data: &Path,
	project: &Path,
	published: Option<SharedAuth>,
	shared_on: bool,
) {
	let ctx = Arc::new(context(shared_on));
	let convar = SV_TASK_SHARED_AUTH_STACK.get(&ctx);
	match gate_inherited_auth(published, convar, false) {
		Some(shared) => {
			production_inference_for_child(&shared, registry(), Some(project), ctx.as_ref())
				.expect("child stack");
		},
		None => {
			production_inference_for_session(data, registry(), Some(project), session(ctx))
				.await
				.expect("own session stack");
		},
	}
}

/// One scenario: the parent composes the production stack, publishes it when
/// the convar shares, and sixteen children then compose concurrently.
struct Scenario {
	elapsed:  Duration,
	parent:   Opens,
	children: Opens,
}

async fn scenario(shared_on: bool) -> Scenario {
	let data = tempfile::tempdir().expect("data directory");
	let project = tempfile::tempdir().expect("project directory");
	let started = Instant::now();
	let parent = production_inference_for_session(
		data.path(),
		registry(),
		Some(project.path()),
		session(Arc::new(context(shared_on))),
	)
	.await
	.expect("parent stack");
	let published = may_share_auth(shared_on, false).then(|| parent.shared.clone());
	let parent_opens = Opens::under(data.path());

	let mut children = JoinSet::new();
	for _ in 0..CHILDREN {
		let (data, project) = (data.path().to_path_buf(), project.path().to_path_buf());
		let published = published.clone();
		children.spawn(async move { compose_child(&data, &project, published, shared_on).await });
	}
	while let Some(joined) = children.join_next().await {
		joined.expect("child composed");
	}
	let elapsed = started.elapsed();
	let children_opens = Opens::under(data.path()).since(parent_opens);
	Scenario { elapsed, parent: parent_opens, children: children_opens }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixteen_children_share_one_credential_store_and_one_discovery_refresh() {
	let shared = scenario(true).await;
	assert_eq!(shared.parent, each(1), "the parent opens its one stack");
	assert_eq!(shared.children, each(0), "sixteen children over the shared stack open nothing");

	let own = scenario(false).await;
	assert_eq!(own.parent, each(1), "the parent opens its one stack");
	assert_eq!(own.children, each(CHILDREN), "with the convar off, every child opens its own");
}

/// ADR 0078 S2 benchmark: wall time and opens for sixteen children with the
/// convar on and off. One warm-up round, then three measured rounds,
/// alternating which mode runs first. Prints one table; timings are not
/// asserted.
///
/// Run with:
/// cargo nextest run --cargo-profile ci -p omp-driver --lib --run-ignored
/// ignored-only \     --no-capture
/// shared_auth_open_tests::bench_sixteen_children
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark; run explicitly with --run-ignored ignored-only --no-capture"]
async fn bench_sixteen_children_shared_auth_on_vs_off() {
	const MEASURED: usize = 3;
	let mut times: [Vec<Duration>; 2] = [Vec::new(), Vec::new()];
	let mut last: [Option<Scenario>; 2] = [None, None];
	for round in 0..=MEASURED {
		let order = if round % 2 == 0 {
			[true, false]
		} else {
			[false, true]
		};
		for shared_on in order {
			let run = scenario(shared_on).await;
			let slot = usize::from(!shared_on);
			if round > 0 {
				times[slot].push(run.elapsed);
			}
			last[slot] = Some(run);
		}
	}

	let ms = |d: Duration| d.as_secs_f64() * 1e3;
	eprintln!(
		"ADR 0078 S2 benchmark: {CHILDREN} children, {MEASURED} measured rounds after one warm-up"
	);
	eprintln!(
		"{:<5} {:>10} {:>10} {:>10}  {:>15} {:>15} {:>15}",
		"mode", "median_ms", "min_ms", "max_ms", "opens total", "parent opens", "child opens"
	);
	eprintln!(
		"{:<5} {:>10} {:>10} {:>10}  {:>15} {:>15} {:>15}",
		"", "", "", "", "cs/as/disc", "cs/as/disc", "cs/as/disc"
	);
	for (slot, label) in [(0, "on"), (1, "off")] {
		let mut sorted = times[slot].clone();
		sorted.sort();
		let run = last[slot].as_ref().expect("measured round");
		eprintln!(
			"{label:<5} {:>10.1} {:>10.1} {:>10.1}  {:>15} {:>15} {:>15}",
			ms(sorted[sorted.len() / 2]),
			ms(sorted[0]),
			ms(sorted[sorted.len() - 1]),
			run.parent.plus(run.children).line(),
			run.parent.line(),
			run.children.line(),
		);
	}

	let on = last[0].as_ref().expect("measured round");
	let off = last[1].as_ref().expect("measured round");
	assert_eq!(on.children, each(0));
	assert_eq!(off.children, each(CHILDREN));
}
