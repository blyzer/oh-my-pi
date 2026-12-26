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

Under height pressure a block that changes in place (tool cards, thinking, local commands)
contracts through one geometry: `full card (h ≥ 3) → compact card (h = 2) → quiet pulse row
(h = 1)`. Append-only assistant text is outside this geometry: its stable rows keep streaming into
*S* under pressure. A finished block is not hidden on finalization. It stays on screen at its
settled height while there is room, and contracts and retires only under row pressure; the host
then retires the maximal contiguous finalized prefix into *S* in creation order (owner answers Q1
and Q2, 2026-12-07). The geometry is the cell-paint path only (see Live TSP surfaces). There is one
presentation model: no retained inline transcript frame, no inferred stable-row
boundary, no height watermarks, no width epochs or scrollback reflow, no rewind by rewriting
scrollback, no user-selectable resize scrollback mode. Export, replay, and history inspection read
the canonical journal (0003), not a second presentation-side transcript.

### Live TSP surfaces (amendment, accepted 2026-12-07)

The owner accepted this amendment on 2026-12-07 (answer Q4), scoped to the cell-paint path. It was
drafted in `docs/research/adr0034-tsp-amendment-draft.md` and is re-pinned here to this ADR's
current sections. ADR 0041 carries the matching note. Blocks rendered on a live TSP surface (ADR
0041) follow these rules:

1. Scope. Cell-paint rendering keeps every rule in Decision and Specification. The viewport
   geometry cutover above applies to cell paint only: a live Tern surface reflows its own nodes.
2. Exactly-once moves to the surface. Each block is added once, settled once, and replayed from
   the surface's own snapshot. omp keeps the logical history ledger (Specification, layer 2) but
   does not own physical rows on a live surface.
3. No resize policy applies on a live surface. Tern reflows TSP nodes. Cell paint runs Preserve
   (Resize above).
4. Switching. A switch between cell paint and a live surface in the same session first erases
   the painted viewport (ADR 0041 v1 already does this).
5. Spec first. The live surface gets its own layer (add, settle, replay) in `ElasticSlots.tla`,
   model-checked with TLC before any live-surface code is written. Until that layer lands, this
   section is the target and no code is written against it.

Mutable and append-only modes are unchanged by this amendment.

### Specification

The protocol is modeled in TLA+ (`ElasticSlots.tla`, "Elastic Speculative Slots") as three layers
related by invariants: semantic block state (phase/mode/want/final/emitted per block), the logical
history ledger (width-independent, exactly-once), and physical native rows (width-rendered,
source-tagged). Any change to commit, finalization, truncation, or resize behavior MUST be made in
the spec and model-checked first; a counterexample trace is the review artifact. No fuzzer.

## Consequences

- Streaming and resize become policy choices with names instead of folklore; a report that "the
  transcript is broken" is answered by pointing at which invariant the request would violate.
- Rewind cannot erase retired rows; it journals a finalized rewind marker and continues.
- Committed rows do not reflow on resize; only active and pending content re-renders.
- A stalled head block delays later finalized output; the fix is timeout/cancellation, never
  premature commit.
- Prohibited: writing above the viewport, inferring durable output from scene geometry, any
  second transcript store, graphics as durable native-history content (commit a cell/text
  fallback).
- Cost accepted: a formal model to maintain, and a UI that visibly refuses to do the impossible
  thing users ask for.

## Status in omp

**Status: Partially implemented.** Elastic slots, delivery transactions and the TLA+ artifacts exist; the viewport-geometry cutover is done for cell paint (see the audit line below) and the one resize behaviour is now fixed to Preserve. (Verified 2026-12-07 against `omp2` at `dc3cbc7b90`.)

- Protocol: `crates/tui/src/slots.rs` (block states, `Mode::{Mutable, AppendOnly}`, `ResizePolicy::{Preserve, Append, Rebuild}`); chat projection `crates/chat/src/transcript.rs`; laws in `crates/tui/tests/{elastic_props,seal_rebuild}.rs`.
- Specification: `docs/adr/0034/ElasticSlots.tla` (+ PlusCal and `.cfg`). The copy in `elastic/proof` is older and differs; it is not a mirror.
- Resize (owner decision Q3, 2026-12-07): the single behaviour is Preserve, hard-wired in `crates/chat/src/host.rs`. A width change no longer erases terminal scrollback and old rows keep their old wrap; the old default `Rebuild` did erase it. The `cl_resize_policy` convar is deleted (2026-12-17, `feat/adr0034-delete-resize-policy`); there is no resize setting. The release gate was met by the 2026-12-16 release (tag `omp-macos-a9aaacbcbabd18761707c7a766edccd4d7bfbcda`), which contains `68bc49bf4f` (the hard-wiring, #915) with the convar still registered and inert. An archived `cl_resize_policy` line in a config is skipped as an unknown name with the startup warning, like any removed convar (`a_cfg_naming_the_removed_resize_policy_still_loads`, `crates/app/tests/it/config.rs`). `resize_tests` in `host.rs` assert the name is unregistered and that a width change never erases scrollback. `crates/e2e/tests/p7_tui.rs` asserts the raw PTY capture has no `ESC[3J` after a width change. A partly delivered block is resumed at the new width without a history reset (`Slots::resize`, `resume_at_new_width`, `8bc3d619f2`).
- Viewport geometry (cell paint only, per the owner answers below): `Projection::contract_to` calls `allocate_geometry` (`crates/chat/src/transcript.rs:799-819`), reached from `crates/chat/src/host.rs:5390` and `:6567` (`5aaf575fb5`). The live-surface layer is in `ElasticSlots.tla` (`MaxSurfaceEpochs`, `1f58efd4da`), with configurations `ElasticSlotsLive.cfg` and `ElasticSlotsLiveResize.cfg`. The rewind marker is not modelled (owner decision, Q6).
- TLC runs in CI: the `tla_model` job (`.github/workflows/ci.yml`) runs `scripts/check-tla-models.sh`, which builds TLC from a pinned upstream commit. It is not a required check yet, so the 'model-check first' rule is gated informationally only. Amended 2026-12-07.

Audit 2026-12-26 (by reading code, not run): corrected the sentences above on viewport geometry, the live-surface model, the `elastic/proof` copy and the width-change history reset. The 2026-12-16 amendment below ("Built, not cut over", "Remaining gap") is superseded on all three of its gaps. Whether the label should move to Implemented was not decided here.

## Owner answers (2026-12-07)

Answers to the open questions in `/tmp/adr0034-finish-plan.md` section 4. The owner approved each
recommendation. The text above already reflects Q1 to Q4; Q5 and Q6 change no ADR text.

- Q1 (finished block): a finished block stays while there is room and contracts/retires only under row pressure; eager hide-on-finalize is not adopted.
- Q2 (compact/pulse scope): compact and pulse apply only to blocks that change in place (tool cards, thinking, local commands); append-only assistant text keeps its stable-row path.
- Q3 (resize): Preserve is the one resize behaviour, hardwired; `cl_resize_policy` stays registered but inert for one release, is removed from prefs, then deleted (code change is a separate task, not this one). Done 2026-12-17: the release gate was met by the 2026-12-16 release (tag `omp-macos-a9aaacbcbabd18761707c7a766edccd4d7bfbcda` contains `68bc49bf4f`), and the convar and its plumbing are deleted.
- Q4 (TSP amendment): the amendment in "Live TSP surfaces" is accepted, scoped to the cell-paint path, and written in both this ADR and ADR 0041.
- Q5 (`tla_model` as required check): yes, after S0 (PR #908) lands and one week stays green. Record only; the repository setting is changed by the parent, not in this change.
- Q6 (rewind marker): implement a one-row journaled rewind marker, as a separate PR (plan S8). Built on `feat/adr0034-rewind-marker` (2026-12-15, head 9e7eceb944, merged into omp2 by its landing commit). The interactive in-place rewind (`crates/app/src/chat_control.rs`) calls `omp_chat::project::journal_rewind_marker`, which journals one `Notice` patch (kind `rewind`) at the end of the last retained turn. It is an ordinary session-journal patch, so it replays on reopen; the projection renders it as one finalized `BlockKind::Rewind` row. The earlier observer-local marker in `transcript.rs` was removed because it did not survive reopen. Fork/branch (`chat_control.rs`, `rpc_mode.rs`) and the agent's own checkpoint and tool-tail rewinds (`dispatch.rs`, `loop.rs`) write no marker. Proof: `omp-chat` host test `rewind_marker_is_a_journaled_row_that_replays_after_the_rewind` (`crates/chat/tests/host.rs`). The numbered text of criterion 26 is not in this repository; the S8 plan that held it is gone, so the check above is against this ADR's own Q6 and Consequences wording and is unverified against the original numbering. The TLA+ model does not cover the marker yet. Owner decision 2026-12-15: the marker is an ordinary finalized Mutable notice built from Create, Admit and FinalizeActive, so it is not a change to commit, finalization, truncation or resize behaviour and needs no ElasticSlots.tla change; criterion 26 is checked against this Q6 wording.

## References

- The Harness Playbook, "The interface": "The transcript is a protocol", "Specify the impossible
  part"; Appendix B "Elastic Speculative Slots" (paper and `ElasticSlots.tla`)
- Lamport, TLA+ (lamport.azurewebsites.net/tla)
- `crates/tui/src/slots.rs`, `crates/chat/src/transcript.rs` (the retained
  transcript projection), `crates/tui/src/renderer.rs`, `crates/tui/README.md`. The former
  `crates/chat/src/blocks.rs` and `crates/chat/src/scene.rs` no longer exist.
- 0003 (the journal is the canonical record the transcript projects), 0005 (views are
  projections), 0033 (how the protocol is exercised on a real PTY), 0030

## Amendment (2026-12-16): spec configurations, geometry, and call sites

- Specification: `ElasticSlots.tla`, with `ElasticSlotsPlusCal.tla` and the `ElasticSlots.cfg`, `ElasticSlotsBridges.cfg` and `ElasticSlotsGeometry.cfg` configurations. Since 2026-12-07 the spec models viewport geometry (S1, #909): `GeoOf` (`docs/adr/0034/ElasticSlots.tla:137`) reads a painted height as hidden (0), pulse (1), compact (2) or full (3 and up).
- Built, not cut over: `crates/tui/src/slots.rs` has `Geometry`, `geometry_for` (line 92) and `Slots::geometry` (S2, #916). No production code calls them. `Slots::geometry` is called only from `crates/tui/tests/elastic_props.rs`, and `render_compact` (`crates/chat/src/cards/mod.rs`) only from `crates/chat/tests/card_geometry.rs:62`.
- Remaining gap: viewport-geometry cutover not done; no live-surface layer in `ElasticSlots.tla`; rewind marker (Q6) not built.
