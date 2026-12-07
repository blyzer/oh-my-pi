# ADR 0034 amendment: live TSP surfaces (PROPOSED DRAFT)

Status: proposed draft. NOT applied to docs/adr/0034-transcript-is-a-protocol.md. Owner acceptance is required. The Specification rule in ADR 0034 requires the spec model to be checked before this is accepted or any code changes.
Date: 2026-12-06. Pin: origin/omp2 a8a081e99c. Authored by the ADR 0075 and 0034 closeout slice.

Why this exists: docs/adr/0041-*.md Consequences say "Needs an amendment of 0034 when phase 1 lands". docs/adr/TASKS.md:327 records that 0034 does not mention TSP surfaces. Phase 4 of ADR 0041 is owned by agent Adr0041Phase4 and is not covered here.

## Context

ADR 0034 defines the transcript as blocks with active, finalized and committed states, in mutable and append-only modes. It has no TSP surface. Under ADR 0041 a terminal host (Tern) receives TSP nodes and reflows them itself. 0041 Consequences say that under a live surface the committed rows and the resize policy do not apply.

## Proposed decision (for owner acceptance)

1. Scope. This amendment covers blocks rendered on a live TSP surface only. Cell-paint rendering keeps every rule in ADR 0034 Decision and Specification unchanged.
2. Exactly-once moves to the surface. Each block is added once, settled once, and replayed from the surface's own snapshot. omp keeps the logical history ledger (Specification layer 2) but does not own physical rows on a live surface.
3. Resize policy does not apply on a live surface. Tern reflows TSP nodes. The convar cl_resize_policy (ADR 0034 Status in omp; crates/chat/src/settings.rs) keeps its meaning for cell paint only.
4. Switching. A switch between cell paint and a live surface in the same session first erases the painted viewport. ADR 0041 v1 already does this.
5. Spec first. The live surface needs its own layer (add, settle, replay) in ElasticSlots.tla, model-checked before acceptance. This draft does not write that model and does not claim it exists.

Non-goals: the viewport geometry cutover plan (ADR 0034 Decision, Viewport geometry) is unchanged. Mutable and append-only modes are unchanged.

## Open items before acceptance

- Confirm that ADR 0041 phase 1 has landed. Not verified here.
- The live-surface layer is not in ElasticSlots.tla. Writing it and running TLC is required. The tla_model CI job runs TLC but is not a required check (ci.yml).
- The risk recorded in ADR 0041 Consequences (a third presenter can drift from the other two unless overlay, approval and composer state stay in Presenter) applies here too.

## Evidence (cited, re-read in this slice)

- docs/adr/0034-transcript-is-a-protocol.md:22-34 (Decision, Blocks), :74-81 (Specification), :96-104 (Status in omp), :105 (References).
- docs/adr/0041-*.md Consequences, bullet 0034: "Needs an amendment of 0034 when phase 1 lands".
- docs/adr/TASKS.md:327: the 0034 amendment is open.
