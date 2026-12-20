# ADR 0053 VerificationIR slice 1: readiness review round 3 (2026-12-20)
Reviewed: the draft as committed in `d64bcabc4d`. Draft after this round's fixes: sha256 `8a78cc10904d8a8d3c2542f9ab88b010d91ae30a10b21ef39a16ffb1d14bbe62`.

## What ran
Two fresh-context reviewers with no conversation history, both Claude models, so a shared blind spot with the author's family is possible. Served identity was not observed by the host; neither pass is labelled independent.

| Reviewer | Model | Verdict | Question: could slice 2 be built from this text alone? |
|---|---|---|---|
| R3Newcomer (`egm-comprehension`) | `anthropic/claude-sonnet-5-5` | READY-AFTER-FIXES | No |
| R3ImplReady (`egm-implementation-readiness`) | `anthropic/claude-opus-5-5` | READY-AFTER-FIXES | No, but one PR is enough |

## Findings both reviewers converged on, applied
- The unknown-field rule was left to the slice 2 author and was not in the open list (blocking in both). Decided: `deny_unknown_fields`, the convention at `crates/driver/src/verification/evidence.rs:52`.
- The per-item rejection of an unknown `state` has nothing to act on in slice 2: the adapter is a total `match` over the exhaustive `CheckState` (`crates/forge/src/check.rs:31`) and there is no batch type. Moved to the first slice that decodes the wire form.
- `green-loop` contradicted itself (column header `green-loop`, value `green_loop`, a `source` shown like a state). Left out of the slice 2 type (provisional answer to O9).
- The slice 2 crate depends on `omp-core` and `omp-forge` only; `omp-driver` arrives with judge wiring in slice 4, `omp-ci` with its adapter in slice 3.
- The slice 2 type shape is now stated with field types and optionality taken from the source types, so an implementer does not invent it.
- Non-blocking: stale "host step" removed; "blocks" no longer used in two senses.

## An error in my own fix, caught by checking it
My first version of the type shape gave `provider: Option<CiProvider>`, but `CiProvider` is defined in `omp-ci` (`crates/ci/src/provider.rs:19`) and the crate was to depend on `omp-core` and `omp-forge` only. It would not have compiled. `provider` is now `Option<Str>` and the slice 3 adapter converts it.

## Open items and whether they block slice 2
O5 (`required`): answered provisionally as `Option<bool>`, read by nothing in slice 2. O6 and O10: do not block slice 2. O4: answered provisionally.

## Gate status
**Not satisfied.** This revision has not itself been reviewed: round 3's reviewers read the text before these fixes, and the fixes include new decisions (the type shape, `deny_unknown_fields`, the dependency timing) that no reviewer has seen. The ADR asks for a fresh-context pass over a departure from a reviewed text. Slices 2 to 5 stay blocked until that pass, or until the owner waives it.
