# 0057. Joined-system acceptance proofs

Status: accepted
Date: 2026-08-14
Area: foundations
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Testing & QA"). Commits `119962876c` (e2e crate),
`e4635106f9` (CI workflow)

## Context

The harness's promises (concurrent edits rebase, cancel is real, a crash loses only the unfinished
tail, stable prompt bands stay cacheable) span crates. Unit tests with mocked authorities cannot
show them. `AGENTS.md` names `crates/e2e/tests` as the authoritative joined-system proofs.

## Decision

1. `omp-e2e` (non-published) MUST use the production journal, DOM fold, dispatcher, document and
   environment authorities, and terminal event path. Scripts replace only provider output.
2. Every wait MUST be bounded; every process, task, socket, and temp root MUST have an RAII owner.
3. The proofs are:

   | Proof | Claim |
   |---|---|
   | P1 | concurrent document leases keep pinned reads and rebase stale writes |
   | P2 | cancel scopes leave the journal consistent |
   | P3 | dispatcher timeout and job board share one detached-job primitive |
   | P4 | only the live tool schema is advertised; the call journals its `rev` |
   | P5 | prompt-band hashes preserve the cache prefix |
   | P6 | a killed writer loses only a torn tail |
   | P7 | real-PTY chat lifecycle and terminal restoration |
   | P8 | performance recorder; schema and arithmetic checked, timings not gating |
   | P9 | isolated worktrees and extension Director/Component registration |
   | P10 | historical tool lifts are idempotent and dispatch |

4. Tests run under `cargo nextest`; e2e tests take all CPUs (`.config/nextest.toml`) and CI uses
   no retries.
5. Performance numbers MUST NOT become a hard gate without review.
6. `just` is the source of truth for commands; `.github/workflows/ci.yml` is the merge gate.

## Consequences

- A change to a cross-crate invariant has one place that must still pass.
- Cost accepted: the suite is slow and serialized, so it runs apart from `just test`.

## Status in omp

**Partial.** All proofs exist in `crates/e2e/tests` (`p1_doc_race.rs` ... `p10_lift_idempotence.rs`,
plus `tool_sources.rs`), but CI does not run all of them.

| Check | In CI |
|---|---|
| P1-P6, P8 contract test | yes, `macos-15` arm64 |
| P7 | yes, `macos-15` and a Linux PTY job |
| P8 baseline recording | yes, `continue-on-error`, artifact uploaded |
| P9, P10, `tool_sources` | **compiled only, never run** (`just e2e` runs them) |
| `lintx`, `lint-locked-maps`, `proto-lint`, `proto-fmt-check` | no |

- CI triggers on pushes and pull requests to `main` (and manual dispatch) only.
- Doc drift: `just ci` includes P9/P10 although it claims to reproduce CI; the `e2e` recipe says
  "in CI order"; `AGENTS.md`, `.config/nextest.toml`, and CI comments speak of P1-P8.
- `AGENTS.md` also cites an authoritative `PLAN.md` that was never committed (`.gitignore`).

## References

- 0001 (modes as architecture tests), 0047 (debug protocol P7 drives), 0048 (model-checked
  transcript), 0004 (production composition under test)
- 0006 (P6), 0015 (P3), 0016 (P2), 0018 (P1), 0032 (P5), 0037 (P4, P10)
- `crates/e2e/README.md`, `justfile`, `.github/workflows/ci.yml`, `.config/nextest.toml`
