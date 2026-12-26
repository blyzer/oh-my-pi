# 0032. Prompts are compiled templates assembled in stability bands

Status: accepted
Date: 2026-08-20
Area: inference
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Locked Deviations from pi": Prompts); `c8dc273e4f` (first
`SlotClass` bands), `824a6bff87` (`omp-scribe`), `d98ed242f5` (current assembler)

## Context

Providers cache a prompt prefix. One volatile byte early in the prompt (a date, a working
directory, a mount list) invalidates everything after it. Prompts built from string concatenation in
code make that placement accidental, and every feature that appends text is a chance to regress it.

## Decision

- Prompt text MUST live in static template files rendered by `omp-scribe`, not in code.
- Rendering MUST be pure: no clock, environment or randomness. Helpers MUST be deterministic.
- Every contribution MUST go into a named slot (`SlotId`) with a declared stability class:

  | Class | Changes when |
  |---|---|
  | `Frozen` | never within the process |
  | `Stable` | an explicit, journaled configuration event |
  | `Dynamic` | a compaction or reset boundary |
  | `Volatile` | any turn |

- Bands MUST be emitted in that order. Volatile facts (date, cwd, mounts) NEVER appear in a stable
  prefix.
- A source that renders different bytes for the same session tree MUST be rejected.
- Harness notices use one structured channel, not ad-hoc per-feature XML tag formats.

## Consequences

- Each band has its own digest, so a cache break can be attributed to a class of change.
- The prompt is a projection of the session tree (0005, 0006), so replay reproduces it.
- Cost accepted: a new fact needs a slot and a class before it can be shown to the model.
- Prohibited: prompt strings assembled in Rust, and extensions rewriting the provider message array.

## Status in omp

**Partial.** `crates/scribe` is the engine; templates are in `crates/agent/prompts/`.
`CanonicalPromptSource` (`crates/agent/src/prompt/mod.rs`) renders the four bands from the DOM and is
the production source (`crates/driver/src/headless/kernel.rs`); `system/status.md`, which holds
date, cwd and mounts, goes in the volatile band. Tests are in `crates/agent/tests/prompt_golden.rs`.

Gaps:

- `SlotAssembler` (slot registrations, `SlotPatch`, the double-render `VolatileSource` check) in
  `prompt/slots.rs` is called only from tests. Production hand-assembles the bands, and its
  determinism is covered by tests, not checked at run time.
- Extension prompt slots are parsed and can be pulled (`crates/envd/src/exthost/dispatch.rs`,
  `worker.rs`), but no caller of `extension_prompt_provider` was found, so they do not reach the
  assembled prompt.
- The production path drops the band digests (`system_items`), and no consumer in `crates/ai` places
  cache breakpoints by band, although `docs/py/08-context.md` says the inference layer does.
- `crates/scribe/README.md` says system prompts are canonicalized before hashing;
  `CanonicalPromptSource` never calls `canonicalize_prompt`.
- The single notices channel rule was not audited for this record.

## References

- `docs/py/08-context.md` (slots and prefix stability), `docs/py/17-scribe.md`
- 0005 and 0006 (the tree the prompt derives from), 0035 and 0036 (stable tool roster protects the
  same prefix), 0024 (intents, so providers choose cache mechanics), 0055 (extension trust)
- `crates/scribe/README.md`, `crates/agent/src/prompt/`
