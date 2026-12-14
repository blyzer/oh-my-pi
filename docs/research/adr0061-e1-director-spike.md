# ADR 0061 E1: Director spike result, verdict and R4 design

Date: 2026-12-14. Branch `spike/adr0061-e1-director` from `omp2` at `ca74191936`.
Decision record: [ADR 0061](../adr/0061-ratchet-policy.md), E1 (acceptance), D13 and O6. Test file: `crates/agent/tests/directors/evalgate_spike.rs` (test-only, no product code).

## Verdict: NO-GO for R4. R4 is dropped. Ratchet ships without it.

E1 asks for a typed journal entry **written by a host-side bridge handler** that the Director can read. Its acceptance is "a passing throwaway test **or** a written reason it cannot work, and the R4 design chosen from it." The spike has both halves:

| Half | Question | Result |
|---|---|---|
| Read side | Can a Director continue while the latest typed outcome is not done, stop on done, and survive a DOM rebuild? | **Yes.** 12 of 12 spike tests pass. |
| Write side | Does a host-side bridge handler write a typed entry into the session today? | **No.** Traced below. |

The Director can read a typed entry. No host-side bridge handler writes one. The only entry the Director could see is the `eval` cell's return value, which the model's code produces. A model that returns the right shape can imitate the host result (test `g3_a_cell_that_returns_the_same_shape_is_indistinguishable_from_the_op`). Forging `done=true` ends the loop early; forging `done=false` only spends rounds up to the cap. The keep/revert record stays host-owned in either case.

## Write-side trace (why "no")

Every path a bridge handler could use to reach the session was checked:

- `ParentSessionHost` (`crates/contract/src/eval_bridge.rs:100`) has no method that writes the journal. Its methods return values to the eval child.
- `evalgate` handler, `crates/driver/src/evalgate_host.rs:286`: no `patch`, `Txn`, `mutate` or `dom` write. It returns a `Json` value to the bridge.
- Progress sink (`BridgeProgressSink`): `crates/envd/src/eval/process.rs:522` sends `BridgeTaskEvent::Progress`, which is written as `ParentFrame::BridgeProgress` to the eval child's stdin (`process.rs:827`). Nothing reaches the session.
- `WorkpoolParentHost` (`crates/driver/src/subagent/workpool_scheduler.rs:964`) holds a `SessionMutator` and does patch the session, but only for workpool job bookkeeping (`jobs::insert`, `jobs::set_estimate`, the job `Op::Set` near line 1136). It does not override `evalgate`, and nothing in the gate path calls it.

So the only session write a bridge call causes is the eval cell's own tool `result`, which the model's code produces. A host-written entry does not exist, and adding one is new seam work (a bridge-to-session write with its own typing and tests). That work is not costed here.

## R4 design chosen

Per D13 and O6 ("if the spike fails, drop the Director engagement; the gate is complete without it"):

- **No Director engagement.** R4 and its tests (`continues_while_not_done`, `stops_at_plateau`, `stops_at_round_cap`, `yields_to_queued_user_input`) are not built.
- **D13 fallback, which ships.** The `__evalgate__` op returns `done` in its result, the `evalgate` prompt mode tells the model to stop when `done` is true, and ratchet works without any continuation loop.
- **Reopen condition.** R4 can be reconsidered only after a host-side bridge-to-session write seam exists and a new spike shows the Director reads that entry.
- **What NO-GO does not rule out.** It rules out one design: a bridge handler writing into the session journal. It does not rule out a future host sidecar seam, a host-owned side channel that records typed gate results and that the Director reads without a write into the session. The write-side trace covers only the paths that exist today and does not cost a sidecar. Any such design needs its own ADR amendment and spike.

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
| G6 host-written entry | not satisfiable: no writer exists (see trace) | **no writer to test** |

## Method and limits

- The Director under test (`GateLoop`) is local to the test file and is not registered in the standard set. It mirrors `autoresearch`'s `evaluate` and its `pending_user_input` check, and uses the same DOM-read helpers. It has no `observe_turn`: it reads the latest entry inside `evaluate` and carries its counters in `state()`.
- The entry is read from a settled `eval` call's `result`, as `force_tool` reads its `yield` outcome. The harness builds that DOM shape. The spike does not run a real eval cell or a real `__evalgate__` round.
- **The entry shape is synthetic.** The spike's `gate()` helper returns `{"value":{"evalgate":{"flow","round","decision","done"}}}`. The real `__evalgate__` gate result (`crates/driver/src/evalgate_host.rs:928-937`) is `{variant, decision, reason, plateau, done, outcome}`: it has no `flow` or `round` field and no `evalgate` wrapper. The read-side passes show the reader works on this synthetic shape, not on the real result. A reopened R4 must re-derive the reader against the real result or against a new host-written entry.
- Harness bug found and fixed in the spike (not a Director defect): the round-cap test read `rounds` after `Done` had popped the Director. The check now runs before the cap turn (commit `74ac1b9c03`).
