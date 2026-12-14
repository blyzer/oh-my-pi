# ADR 0061 E1: Director spike result and verdict

Date: 2026-12-14. Branch `spike/adr0061-e1-director` from `omp2` at `ca74191936`.
Decision record: [ADR 0061](../adr/0061-ratchet-policy.md), D13 and O6. Test file: `crates/agent/tests/directors/evalgate_spike.rs` (test-only, no product code).

## Verdict: NO-GO for R4 as D13 specifies it. R4 is NOT unblocked.

D13 asks whether a Director can continue a flow from a **typed journal entry written by a bridge handler**. The spike splits that question in two:

| Half | Question | Result |
|---|---|---|
| Read side | Can a Director continue while the latest typed outcome is not done, stop on done, and survive a DOM rebuild? | **Yes.** 12 of 12 spike tests pass. |
| Write side | Does a bridge handler write a typed entry into the session journal today? | **No.** `crates/driver/src/evalgate_host.rs` contains no session or DOM write. The gate result reaches the Director only as the `eval` cell's return value, which the model's code produces. |

The Director can read the entry. Nothing host-authored exists for it to read. A model that returns the right shape can imitate the host result, which the test `g3_a_cell_that_returns_the_same_shape_is_indistinguishable_from_the_op` demonstrates. Forging `done=true` ends the loop early. Forging `done=false` only spends rounds up to the cap. The gate's keep/revert record stays host-owned in either case, so the damage is an early stop, not a recorded improvement.

Under O6 ("if the spike fails, drop the Director engagement; the gate is complete without it") and D13 ("if it cannot, the continuation is dropped"), the call is to drop R4. Reopening R4 needs a new bridge-to-session write seam, which is separate work and is not costed here.

## Gate results

Remote run: BuildBuddy, `just remote remote-plain-spike omp-agent` (nextest `binary(directors)`), commit `74ac1b9c03`. Summary line: `54 tests run: 54 passed, 0 skipped`. Of these, 12 are the spike tests.

| Gate | Test(s) | Result |
|---|---|---|
| G1 continues on prose-only yield while latest outcome not done | `g1_*` (2) | pass |
| G2 stops on done, does not re-arm; newest entry wins both ways | `g2_*` (2) | pass |
| G3 malformed, foreign-flow, wrong-tool, prose entries never count; round cap bounds; idle release | `g3_*` (4) | pass |
| G3 limit: same-shape cell output is accepted | `g3_a_cell_that_returns...` | pass (documents the forgery limit) |
| G4 counters survive a DOM rebuild | `g4_*` | pass |
| G5 queues behind Goal for the Loop slot; holds while a user question is pending | `g5_*` (2) | pass |
| Authenticated settled-call shape check | `the_harness_settled_eval_call...` | pass |
| G6 host-written entry | not testable from this crate | **not tested**, see below |

## Method and limits

- The Director under test (`GateLoop`) is local to the test file and is not registered in the standard set. It mirrors `autoresearch`: the same `pending_user_input` check, the same `observe_turn` and `evaluate` shape, and the same DOM-read helpers.
- The entry is read from the settled `eval` call's `result` as `force_tool` reads its `yield` outcome. The harness builds that DOM shape; the test does not run a real eval cell.
- A real `__evalgate__` round through the bridge was not run. The bridge and host code were read, not executed in this spike.
- G6 is unmeasured. The write-side claim above rests on a grep of `evalgate_host.rs` and a read of `eval_bridge.rs` (`BridgeProgressSink` only). I did not trace every bridge path to confirm no write happens elsewhere.
- Harness bug found and fixed in the spike (not a Director defect): the round-cap test read `rounds` after `Done` had popped the Director. The check now runs before the cap turn (commit `74ac1b9c03`).

## What the spike does not decide

- Whether a bridge-to-session write seam is cheap. It has to be costed before anyone reopens R4.
- Whether the forgery limit matters to the owner. It only costs an early stop, but it means the Director cannot be a trusted source of "done".
