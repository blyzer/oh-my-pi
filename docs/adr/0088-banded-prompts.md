# 0088. Prompts are compiled templates assembled in stability bands

Status: accepted
Date: 2026-12-26
Area: inference
Provenance: `AGENTS.md` owner rule ("Locked Deviations from pi": Prompts), with history from
`c8dc273e4f` (first `SlotClass` bands), `824a6bff87` (`omp-scribe`), `d98ed242f5` (current
assembler) and `737602b743` (volatile band moved out of the system prefix)

## Context

Providers cache a prompt prefix, so one volatile byte early in a request (a working directory, a
todo count) invalidates everything after it. When code builds prompts by concatenating strings, that
placement is accidental and every feature that appends text can regress it.

0004 already makes prompts projections of the session tree, and 0024 records that volatile turn
facts sit outside the system prefix. This record states the rule those two depend on: where each
piece of prompt text may go.

## Decision

- Prompt text MUST live in static template files rendered by `omp-scribe`, never in code.
- Rendering MUST be pure: no clock, environment or randomness. Registered helpers MUST be
  deterministic.
- Every contribution MUST belong to a named slot (`SlotId`) with a stability class (`SlotClass`):

  | Class | Changes when |
  |---|---|
  | `Frozen` | never within the process |
  | `Stable` | an explicit, journaled configuration event |
  | `Dynamic` | a compaction or reset boundary |
  | `Volatile` | any turn |

- `Frozen`, `Stable` and `Dynamic` form the system prefix, in that order. `Volatile` MUST NOT enter
  the prefix; it follows the conversation as synthetic user messages.
- A source that renders different bytes for the same session tree MUST be rejected.
- Harness notices use one structured channel, not a tag format per feature.

## Consequences

- A new fact needs a slot and a class before the model can see it.
- Per-class digests make it possible to attribute a cache break to a class of change.
- Prohibited: prompt strings assembled in Rust, and extensions that rewrite the provider message
  array to inject prompt text. Bounded thread projection by stable item id is a separate surface.
- Cost accepted: the volatile text is sent again on every request, below the cached bytes.

## Status in omp

Status: Partially implemented.

In place:

- `crates/scribe` is the engine; the templates are under `crates/agent/prompts/`.
- `CanonicalPromptSource` (`crates/agent/src/prompt/mod.rs`) builds the four bands from the DOM.
  `Kernel::project_request` (`crates/agent/src/loop.rs`) puts the first three before the thread and
  the `Volatile` items after it.
- Determinism is covered by a test (`canonical_source_is_deterministic_for_one_dom`).

Gaps:

- `SlotAssembler` (`crates/agent/src/prompt/slots.rs`), with its registrations, patches and
  double-render check, has no user outside that module in a name search of `crates/*/src`.
  Production assembles the bands by hand, so a nondeterministic source is not rejected at run time.
- Extension prompt slots are declared and can be pulled (`crates/envd/src/exthost/dispatch.rs`,
  `crates/envd/src/worker.rs`), but no caller of `extension_prompt_provider` was found. They do not
  reach the assembled prompt.
- `system_items` drops the band digests; `crates/driver/src/delegated_prompt.rs` is the reader that
  keeps them. The Anthropic codec places cache markers by position
  (`budget_cache_breakpoints`, `crates/ai/src/codec/anthropic.rs`), not by class, although
  `docs/py/08-context.md` says the inference layer places them at class transitions. That document
  also calls the third class `EPOCHAL`.
- Text outside the bands still reaches the prefix: `project_request` appends the mode prompt after
  the system items, and 0024 records Director messages prepended at index 0.
- `crates/scribe/README.md` describes prompt canonicalization; no call to `canonicalize_prompt` was
  found outside `crates/scribe`.

Unverified:

- Cache hit rates. By reading the codec, one of Anthropic's four markers can land on the trailing
  volatile notice, which changes each turn. The effect was not measured.
- The single notices channel rule was not audited. `system/status.md` wraps its text in
  `<system-notice>`.
- Only the Anthropic codec's marker placement was read.

## Verify

```sh
rg -n "fn canonical_source_is_deterministic_for_one_dom" crates/agent/src/prompt/mod.rs
rg -n "fn project_request" crates/agent/src/loop.rs
```

**Expected:** the determinism test and `project_request` are present. This proves the banded source has a determinism test. It does not prove `SlotAssembler` is unused: `p5_prefix_stability` and `prompt_golden` construct one. It does not prove extension slots never reach a prompt.

## References

- 0004 (prompts derive from the tree), 0024 (stable roster and prefix), 0036 (Python extensions),
  0038 (stream rules)
- `AGENTS.md` "Locked Deviations from pi"; `docs/py/08-context.md`; `docs/py/17-scribe.md`
- `crates/agent/src/prompt/`, `crates/contract/src/slots.rs`, `crates/scribe/README.md`
