# ADR 0077 O2: circuit-breaker benchmark blocked on a missing router seam

Scope: the owner answered ADR 0077 O2 (what failure rate and window justify a circuit breaker as a `RouteHealth` state) with "run the benchmark" on 2026-12-03. This note records what was checked before building it, why it was not built, and what OQ-02 must add first.
omp2 pin: `omp2@666dce2412` (`origin/omp2` fetched 2026-12-03). ADR 0077 text was written against `85d219ae7f`; every claim below was re-read at the pin.
Upstream pin: none.

**Result: no benchmark was run, no number was measured, and no threshold is recommended.** The router has no seam that lets a test drive health transitions from attempt outcomes and time. Building one is the work OQ-02 approves (section 4), so it is not invented here.

## 1. Study

Question, from [ADR 0077](../adr/0077-route-runtime-evidence-producers.md) O2: "Set the failure rate and window that justify a breaker (OQ-11)." Decision 3 of that ADR says a breaker "is implemented only if the benchmark in that card shows repeated failures above an agreed rate". The card is PRV-03 in [deliverable 5](gateway-capabilities/05-provider-integration-recommendations.md); its plan in [deliverable 13](gateway-capabilities/13-performance-and-benchmark-plan.md) is "count how often consecutive calls hit the same failing route", from session journals or a replay.

Numbering mismatch, left as found: in [deliverable 20](gateway-capabilities/20-open-questions.md) OQ-11 is "What overhead is acceptable (cold start, RSS, per-agent memory, TTFT)?". The breaker threshold has no row of its own there; OQ-02 covers approving "a circuit-breaker health state". The ADR's "(OQ-11)" reference points at the wrong row. The owner may renumber; this note does not.

Requested benchmark, no provider calls and no money: a scripted fake provider with injectable failure rates, latencies and rate-limit headers; failure rates 5, 20 and 50 percent; outage lengths 10, 30 and 120 seconds; windows 10, 30 and 60 seconds; measure wasted attempts, added latency to the user, time to recover after the outage ends, and false trips on a healthy route with noisy 429s, with and without a breaker.

## 2. Inventory

What exists (read at the pin):

- **Health type.** `RouteHealth` is a plain `Copy` enum with four variants, `Healthy`, `Unknown`, `Degraded`, `Unavailable`, and no timestamp or counter (`crates/ai/src/plan.rs:388`). `RuntimeRouteEvidence` carries it with quota, smoothed latency and affinity (`plan.rs:401`).
- **Router reads evidence.** `Router` holds `runtime: Arc<HashMap<RouteId, RuntimeRouteEvidence>>` (`crates/ai/src/router.rs:148-153`). A route with no entry gets default evidence with `RouteHealth::Unknown` and `Duration::MAX` latency (`router.rs:349-369`). Evidence from another registry generation is rejected (`router.rs:376`). `Unavailable` rejects the candidate with `runtime-route-unavailable` (`router.rs:379`, `:815`). Ranking uses `health_rank` after model rank and affinity (`router.rs:1277-1342`).
- **Static injection.** `Router::with_runtime_evidence(self, map)` is a consuming builder that replaces the map (`router.rs:166`). Its one caller anywhere in `crates` is the conformance test `crates/ai/tests/conformance.rs:1176-1202`, which sets one route `Healthy` and another `Degraded` once and checks which route the plan selects.
- **Scripted fake provider.** `FakeProvider` serves a FIFO queue of `FakeScript` values; a script is an exact answer, an exact `Error`, or a cancellation (`crates/ai/src/provider/fake.rs:48-130`, `:222-240`). Failure order is therefore fully deterministic.
- **Cassette transport.** Recorded attempts expose a handshake `status` and sanitized public `headers` (`crates/ai/src/transport/cassette.rs:88-91`), so a replayed 429 can carry its handshake.
- **Account rate state.** `AccountPool::observe_rate` and `observe_quota` (`crates/ai/src/account/pool.rs:750`, `:769`) take `RateObservation { limit, remaining, reset_at, retry_at, observed_at }` (`account/rate.rs:35`).
- **Retry-After parsing.** `parse_retry_after` is called by the HTTP transport to set the delay of an in-attempt retry (`crates/ai/src/transport/http.rs:1234`).

What does not exist (grep over `crates`; **UNVERIFIED** in the sense that a grep miss is not a proof of absence, but the hits below were read):

- **No breaker.** A case-insensitive search for `circuit`, `breaker`, `half_open` and `half-open` in `crates/ai` has no hit. The only `circuit` hit in `crates` is a manual-reconnect comment in `crates/chat/src/overlays/services.rs:870`, an MCP concern.
- **No production producer of evidence.** `with_runtime_evidence` has no production caller. Production builds `Router::new(...)` with no evidence at `crates/app/src/cli.rs:3950`, `crates/app/src/daemon.rs:505`, `crates/driver/src/registry.rs:943` and `:959`, `crates/serve/src/auth.rs:306` and others. The three non-router `RouteHealth::Healthy` literals (`layer/answer.rs:708`, `layer/operation.rs:520`, `session/mod.rs:1381`) sit beside test-module imports and are fixtures (**UNVERIFIED**: not each read in context).
- **No outcome-to-evidence path.** The only response sink is `ProviderResponseObserver` (`codec/mod.rs:1109`), a session hook sink for extension hooks; nothing in `crates/ai` writes route evidence from it. `observe_provider_telemetry` (`layer/mod.rs:452`) writes only the current receipt's timings. `ProviderTelemetryEvent` has two variants, `ModelLatency` and `SafetyAssessment` (`codec/mod.rs:666`); it has no rate-limit or `Retry-After` variant, which is narrower than ADR 0077 decision 2 reads.
- **No caller for the 429 recorders.** `AccountPool::record_rate_429` and `record_quota_429` (`pool.rs:788`, `:806`) have no caller in `crates`, tests included. `observe_rate` and `observe_quota` are called by them and by `crates/ai/tests/account.rs`.
- **No mutable evidence handle.** No `Mutex`, `RwLock` or atomic wraps the router's evidence map; a changed map means a new `Router`.
- **No routing clock.** The only clock trait in `crates/ai/src` is `OAuthClock` (`auth/oauth.rs:78`).
- **No benches directory.** `git ls-files` shows no `benches/`. `crates/app/src/bench_cmd.rs` is a model benchmark command over the real registry; it sends provider requests and costs money, so it is the wrong home for this.

## 3. Class

**d. Blocked on a missing seam; a measurement over the current code is not possible.**

A test today can set a static health value and check the ranking, which the conformance test already does. It cannot make the health change because attempts failed, cannot make it change because time passed, and cannot read it back from an observer, because none of those three exists. The breaker is exactly that logic: counters over a window, an open timer, a half-open probe. Running the requested "with a breaker" arm means writing it. Writing it inside the benchmark would produce numbers for a policy the router does not host, built on retry and fallback assumptions of my own; that is a new seam, and the instruction was to stop instead.

Two further facts the benchmark design has to respect:

- `Unavailable` is a hard reject at plan time (`router.rs:379`). It rejects that candidate with a route-contract error (`router.rs:815`); what happens when it is the only candidate was not traced (**UNVERIFIED**). A probe admitted to an open route therefore needs a rule that `RouteHealth` does not have, so "open, half-open probe, closed" needs a defined way to admit one attempt to an open route. `RouteHealth` has no variant or field for that.
- Retries today are per codec on the same route (for example the Anthropic transient-failure retry in `codec/anthropic.rs`), and fallbacks are the "ordered exact fallback routes authorized during planning" in `ExecutionPlan.fallbacks`. The "without a breaker" arm is whatever those do; it is measurable only through the client once the seam below exists.

## 4. What OQ-02 must add first

In dependency order. Each is the smallest piece the benchmark needs; none is built here.

1. **A mutable evidence handle the router reads at plan time.** Replace the construction-time `Arc<HashMap>` with a shared handle that an observer writes and `Router::plan` reads, still keyed by route and still tagged with the registry generation so the existing stale-generation rejection (`router.rs:376`) keeps working.
2. **An attempt-outcome observer (PRV-01).** One in-process observer that folds each finished attempt (route, `ErrorKind` class, handshake time, first-chunk time, status) into that handle. The attempt layer already records attempts in the receipt (`layer/mod.rs`, `merge_receipt`); that is the candidate attach point (**UNVERIFIED**: not traced end to end).
3. **A clock the observer and the health state take as input.** Windows, open timers and decay need virtual time so a 120-second outage costs no wall time. `OAuthClock` is the only precedent in the crate.
4. **Health state with a timer and a probe path.** `RouteHealth` is a stateless `Copy` enum. Open-until, half-open probe admission and the `Unavailable` hard reject (above) need a representation and a rule for the single-route case.
5. **A failure classification decision.** Whether `ErrorKind::RateLimited` (`error.rs:56`) counts toward a trip. This is what the "false trips on a healthy route with noisy 429s" metric exists to settle, so the observer must make it explicit instead of implicit.
6. **Fake-provider knobs.** `FakeScript` has no latency, handshake status or header field. The benchmark needs failures by schedule or by a seeded rate, per-script latency on the virtual clock, and a 429 with `Retry-After`. The cassette already carries status and headers; `FakeScript` does not.
7. **A rate-limit variant for the response observer (PRV-02).** `ProviderTelemetryEvent` needs a way to carry limit, remaining, reset and `Retry-After` from the codec to `observe_rate` and `observe_quota`, and something has to call them.

## 5. Benchmark design, fixed before any run

Registered now so the matrix cannot be tuned to a result later. Not run.

- **Where it lives.** An integration test file in `crates/ai/tests/`, next to `conformance.rs` and `account.rs`, on virtual time, no sleeps, no network, run on BuildBuddy with `just remote remote-plain-test omp-ai` (crate `omp-ai`, from `crates/ai/Cargo.toml`; recipe at `justfile:156`). A pass counts only with a `Summary [..] N tests run: N passed` line. It prints the result table; the table is committed in this note.
- **Matrix.** Failure rate 5, 20, 50 percent; outage length 10, 30, 120 seconds; window 10, 30, 60 seconds. That is 27 cells, each run with no breaker and with the breaker. Failure rate is the share of attempts that fail inside the outage; outside it the route is healthy.
- **Traffic, an assumption.** Steady arrivals at a fixed rate, one primary route and one authorized fallback route, both scripted. The arrival rate is not an owner figure. PRV-03's own plan takes real figures from session journals; if the owner supplies a journal count, replace the assumption before the run.
- **Metrics.**
  - Wasted attempts: attempts sent to the failing route per outage, divided by user calls, minus the attempts a perfect oracle would send.
  - Added latency: user-visible latency over the oracle, p50 and p95, including the time spent on failed attempts and backoff.
  - Time to recover: from the end of the outage to the first call planned on the primary route again.
  - False trips: breaker openings per simulated hour on a healthy route that returns isolated and bursty 429s at 1, 5 and 10 percent, with `RateLimited` counted and not counted.
- **Rule for the owner to confirm before the run.** A threshold is recommended only for the smallest failure rate and window at which, in all three outage lengths, the breaker cuts wasted attempts against the no-breaker arm and records zero false trips in the noisy-429 cell. The size of "cuts" is the owner's to set; this note does not pick it.

## 6. Money and runs

No provider call, no BuildBuddy run and no compile happened. The change is documentation only. The bookkeeping check, `python3 scripts/check-adr-bookkeeping.py`, is Python and runs locally. Nothing here would cost money.

## 7. Next

- ADR: no new number. ADR 0077 gets a `## Status in omp` section and a new Status line; its `STATUS.md` row follows.
- O2 stays open. The owner's answer ("run the benchmark") cannot be carried out until items 1 to 4 and 6 of section 4 exist. O1 (OQ-02, wire the evidence feed) is answered yes, and those items are its first slice.
- Suggested order for `omp-slice-plan`: first the evidence handle, observer, clock and fake-provider knobs, with a test that shows a health transition from scripted failures; then this benchmark as its own slice; the breaker only after the table exists.
- Cheaper evidence that needs no seam, if the owner wants a number sooner: count consecutive same-route failures in existing session journals, as PRV-03's plan says. That measures how often the situation occurs, not what a breaker would save.
