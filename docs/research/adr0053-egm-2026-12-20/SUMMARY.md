# ADR 0053 VerificationIR slice 1: bounded review record
Date: 2026-12-20. Checked against `c2ebfb06ed` (docs and code read, nothing built or run).
Draft after folding: `docs/research/adr0053-verification-ir-slice1-draft.md`, sha256 `350d1d180b051fcfa78799c5ee0dc08d763cb6b545fa8042adf050de178afebf`.

## What this is, and is not
A bounded three-reviewer pass over the slice 1 draft, run to find defects before the ADR's full readiness review. It is **not** that review. All three reviewers were `claude-haiku-5-5` (scout); none is labelled independent. The author checked the two strongest findings against `policy.rs` before applying them.
Budget: 3 agents, no retries, about USD 0.06 reported by the job lines. No other spend.

## Verdicts
| Reviewer | Angle | Verdict | Blocking |
|---|---|---|---|
| ReviewSourceFidelity | every table row against source | READY-AFTER-FIXES | 1 |
| ReviewAdversarial | break the admission rule | NOT READY | 7 claimed, 2 verified by the author |
| ReviewImplementReady | can slice 2 be built from the text | cannot build in one PR | 4 (O4, crate name, scope source, join key) |

## Findings applied
- **Size claim false (fidelity, blocking).** The draft said `ReportedState` is smaller than both source enums; it has 6 variants and `CheckState` has 5. Reworded in section 3.
- **B1, verified.** An observation for an undeclared id makes `evaluate` return `Err(UnknownObservation)` (`crates/driver/src/verification/policy.rs:225-227`). The old guarantee "a reported item cannot change a GateVerdict" was false. Section 5 now requires the admission step to filter by declared id before constructing an observation.
- **B2, verified.** A repeated id returns `Err(DuplicateObservation)` (`policy.rs:228-230`) and would drop a real Pass. Same fix.
- **B3, applied.** Section 5 rule 3 forbids setting `evidence` from provider bytes, since the reducer would then admit a reported success as `Passed` (`policy.rs:262-270`).
- **B7, applied.** Section 6: an unknown state rejects the item, not the batch.
- Non-blocking: `omp_forge::Check` path; "nothing is invented" reworded.

## Findings not applied, recorded as open questions
- **O7 scope source, O8 join key** (implementation readiness): need an owner or design decision.
- **O9 green-loop in the type, O10 `Cancelled` versus `EffectsUnknown`** (adversarial).
- **B4 (zero-job pipelines, job-only rows lose pipeline status):** already open as O6. The reviewer treats it as blocking; the owner chose job-only rows (O3), so I did not reverse that.
- **B5 (`ScopeMismatch` unreachable) and B6 (no `green_loop` row):** B5 is covered by O7. B6 is resolved by stating green-loop is never admitted (section 5 rule 7).

## Limits
- The adversarial reviewer could not read `REVIEW_BRIEF.md` and inferred its task from the prompt. Only B1 and B2 were independently verified; B3 to B7 are taken from the reviewer plus a reading of `policy.rs`, not re-derived by test.
- Same-family reviewers, so correlated blind spots are likely. The ADR's full fresh-context review is still required before slices 2 to 5.
- The draft is still a proposal. Only Q1, Q2, the C-4 baseline and O1 to O3 are owner decisions.
