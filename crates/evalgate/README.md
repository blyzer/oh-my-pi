# omp-evalgate

Held-out evaluation gate for `/ratchet` (ADR 0061): it decides whether one change
to a prompt or configuration surface is kept.

A flow freezes a train/test split of its cases, stratified by tag and reproducible
from a recorded seed. Each round, the gate compares the candidate's per-case means
with the best round's, case by case, against a 95% half-width from the Student-t
table. A change is kept only when the target improves outside noise on train and on
test and no guardrail regresses. Otherwise it is reverted, or rerun when the
evidence is incomplete. Reverts in a row count toward a plateau that ends the
climb, as does an optional cap on rounds.

## Structural philosophy

The crate is pure: no I/O, no clock, no randomness of its own. The caller supplies
the split seed, the rows and their priced cost; the gate returns a decision and the
next state, and refuses without changing anything. One copy of the rules serves both
consumers, the host bridge handler (driver side) and the Director (`omp-agent`),
which cannot depend on each other.

Authority stays with the host. Flow state, approvals and recorded rounds live in
host-owned storage outside the workspace (ADR 0061 slice R1); the model reaches the
gate only through a bridged operation (slice R2) and has no write path to the state.
The approval digests (`files_digest`, `plan_digest`) are pure functions here: the caller reads
the files and passes the bytes in. The host store that reads them is `crates/driver/src/evalgate_store.rs`.

The rules port OMPv1 `packages/coding-agent/src/ratchet/ratchet.ts` at
`c308970263`. Floating-point operations keep upstream order, and `tests/golden/`
holds vectors produced by running the upstream functions (`generate.ts`), compared
bit for bit.
