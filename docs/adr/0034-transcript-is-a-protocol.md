# 0034. Blocks, exactly-once history, append-only scrollback; TLA+-checked

Status: accepted
Date: 2026-09-02
Area: interface

## Context

The transcript is the part of a TUI that users file issues about, and the perfect version they
expect (every component fully up to date at every location, dynamically mutated, in native
scrollback) is impossible: a terminal has no addressable area below the viewport, and rows pushed
into native scrollback cannot be rewritten. Attempts to clear and rewrite scrollback produce
exactly the behavior users complain about. omp v1 reached a stable transcript only by writing a
fuzzer against its ad hoc commit logic.

The post separates three things that get conflated into "the transcript":

- mutable presentation in the viewport,
- width-independent logical history,
- irreversible native terminal rows.

## Decision

### Blocks

The canonical transcript is a list of blocks. A block produces rows and moves through
`active → finalized → committed`. While active, block *i* shows a current snapshot *W_i*; on
finalization it freezes to an immutable *F_i*. Two modes:

- **Mutable** (spinners, progress): a new snapshot may replace the previous one wholesale.
  Snapshots are speculative and NEVER become history; only *F_i* does.
- **Append-only** (streaming text): every snapshot is a prefix of the next and the last is a prefix
  of *F_i*, so a stable prefix MAY begin committing while the block still streams.

### Terminal and logical history

A terminal at width *W*, height *H* has a viewport *V* (*H* rows) and native scrollback *S*
(unbounded, append-only). *S* is NEVER rewritten; this is an invariant, not a preference.
Wrapping *wrap_W* maps logical rows to physical rows and depends on width.

Logical history *L* is kept in unwrapped rows and is width-independent. With *c* the last committed
block and *j = c+1*:

    L = F_1 · F_2 ⋯ F_c · W_j[1..e_j]

where *e_j* is the number of rows of the streaming head already let through (*e_j = 0* unless block
*j* is append-only and mid-stream). Five properties MUST hold:

1. committed finals occur in *L* exactly once, consecutively, in block order;
2. mutable speculative snapshots never enter *L*;
3. an append-only head may enter *L* row by row while streaming;
4. finalization writes nothing;
5. commitment appends only the rows of *F_j* not yet emitted.

### Resize

Resize changes nothing logical: every *W_i*, every *F_i*, and *c* survive. Only wrapping and
viewport allocation are recomputed. Rows already in *S* cannot be rewritten, so resize has exactly one behaviour
for them: **Preserve**. A width change repaints the viewport and leaves terminal scrollback alone;
rows already in *S* keep the wrap they were written with. Owner decision, 2026-12-07. It is hard-wired and
not user-selectable: no width epoch, no scrollback reflow, no erase of scrollback. `Append`
(append a re-rendered history, possibly duplicating physical rows) and `Rebuild` (start a new
physical epoch and replay history into it) stay in `ResizePolicy` as specification and test
vocabulary only; no host selects them. One narrow path still rewrites rows: a block finalized
while only part of its rows were committed is repaired in place when the width changes (see
Status).

### Viewport geometry (cutover plan)

Under height pressure every active block contracts through one geometry:
`full card (h ≥ 3) → compact card (h = 2) → quiet pulse row (h = 1)`, and on finalization
`pulse (h = 1) → hidden finalized block (h = 0)`. Finalized-but-waiting blocks consume zero
viewport rows; the host retires the maximal contiguous finalized prefix into *S* in creation order.
There is one presentation model: no retained inline transcript frame, no inferred stable-row
boundary, no height watermarks, no width epochs or scrollback reflow, no rewind by rewriting
scrollback, no user-selectable resize scrollback mode. Export, replay, and history inspection read
the canonical journal (0003), not a second presentation-side transcript.

### Specification

The protocol is modeled in TLA+ (`ElasticSlots.tla`, "Elastic Speculative Slots") as three layers
related by invariants: semantic block state (phase/mode/want/final/emitted per block), the logical
history ledger (width-independent, exactly-once), and physical native rows (width-rendered,
source-tagged). Any change to commit, finalization, truncation, or resize behavior MUST be made in
the spec and model-checked first; a counterexample trace is the review artifact. No fuzzer.

## Consequences

- Streaming and resize become policy choices with names instead of folklore; a report that "the
  transcript is broken" is answered by pointing at which invariant the request would violate.
- Rewind cannot erase retired rows; it emits a finalized rewind marker and continues.
- Committed rows do not reflow on resize; only active and pending content re-renders.
- A stalled head block delays later finalized output; the fix is timeout/cancellation, never
  premature commit.
- Prohibited: writing above the viewport, inferring durable output from scene geometry, any
  second transcript store, graphics as durable native-history content (commit a cell/text
  fallback).
- Cost accepted: a formal model to maintain, and a UI that visibly refuses to do the impossible
  thing users ask for.

## Status in omp

**Status: Partially implemented.** Elastic slots, delivery transactions and the TLA+ artifacts exist; the viewport-geometry cutover is not done and the one resize behaviour is now fixed to Preserve. (Verified 2026-10-04 against `omp2` at `083b38fe7d`.)

- Protocol: `crates/tui/src/slots.rs` (block states, `Mode::{Mutable, AppendOnly}`, `ResizePolicy::{Preserve, Append, Rebuild}`); chat projection `crates/chat/src/transcript.rs`; laws in `crates/tui/tests/{elastic_props,seal_rebuild}.rs`.
- Specification: `docs/adr/0034/ElasticSlots.tla` (+ PlusCal and `.cfg`), mirrored in `elastic/proof`.
- Resize (owner decision Q3, 2026-12-07): the single behaviour is Preserve, hard-wired in `crates/chat/src/host.rs`. A width change no longer erases terminal scrollback and old rows keep their old wrap; the old default `Rebuild` did erase it. `cl_resize_policy` (`crates/chat/src/settings.rs`) stays registered for one release so archived configs load, but nothing reads it and it has left the settings UI; an archived `append` or `rebuild` is ignored (`resize_policy_tests` in `host.rs`). The next release deletes it. `crates/e2e/tests/p7_tui.rs` asserts the raw PTY capture has no `ESC[3J` after a width change. Still open: a finalized block whose rows were only partly committed is repaired in place on a width change (`Slots::resize`, `begin_repair`), which does write a history reset; this is the committed-band rewrite named under the invariant above and is not covered by the Preserve decision.
- Not done: the 'Viewport geometry (cutover plan)' (full card to compact card to pulse row to hidden). Owner decision: execute the cutover or revise the ADR.
- TLC runs in CI: the `tla_model` job (`.github/workflows/ci.yml`) runs `scripts/check-tla-models.sh`, which builds TLC from a pinned upstream commit. It is not a required check yet, so the 'model-check first' rule is gated informationally only. Amended 2026-12-07.

## References

- The Harness Playbook, "The interface": "The transcript is a protocol", "Specify the impossible
  part"; Appendix B "Elastic Speculative Slots" (paper and `ElasticSlots.tla`)
- Lamport, TLA+ (lamport.azurewebsites.net/tla)
- `crates/tui/src/slots.rs`, `crates/chat/src/transcript.rs` (the retained
  transcript projection), `crates/tui/src/renderer.rs`, `crates/tui/README.md`. The former
  `crates/chat/src/blocks.rs` and `crates/chat/src/scene.rs` no longer exist; `PLAN.md` is a
  local-only, gitignored file
- 0003 (the journal is the canonical record the transcript projects), 0005 (views are
  projections), 0033 (how the protocol is exercised on a real PTY), 0030
