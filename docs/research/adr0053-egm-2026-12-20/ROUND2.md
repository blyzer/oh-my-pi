# ADR 0053 VerificationIR slice 1: readiness review round 2 (2026-12-20)
Draft reviewed: `docs/research/adr0053-verification-ir-slice1-draft.md` at sha256 `e25ddc2a4ebd9fc4b340fee3103cbb70f7c78628daa59599e6e3e74fc9915a9d`, `omp2` `2bbed119eb`.
Draft after this round's fixes: sha256 `1346b883b9b3905844a93a62ac6b6d1cce6b202c3938398045dadf996d57a8ed`.

## What ran
Two reviewers on distinct models, each with no conversation history, reading the brief `REVIEW_BRIEF_ROUND2.md`. A third (implementation readiness on `gemini-3.1-pro-preview`) was **not run**: the model was unavailable at preflight, and no other model was substituted. Its mechanical half was done by hand (no dependency cycle among `omp-core`, `omp-ci`, `omp-forge`, `omp-driver`; `omp-verification` has no dependents outside its own crate; `Cargo.lock` lists it).

| Reviewer | Model | Result |
|---|---|---|
| R2Newcomer (`egm-comprehension`) | `kilo-free/nvidia/nemotron-3-ultra-550b-a55b:free` | FAILED before any work: `400 DEGRADED function cannot be invoked` after 22 s. No findings. This is not an approval. |
| R2Adversarial (`egm-design`) | `anthropic/claude-fable-5-2` | READY-AFTER-FIXES, 3 blocking, 5 non-blocking, 2 unverified claims. 9 m 34 s. |

Served model identity was not observed by the host, so neither pass is labelled independent.

## Blocking gaps, all checked against source before applying
1. **Two reported items on one declared id abort `evaluate`.** A forge `Check{name:"test"}` and an omp-ci `Job{name:"test"}` both match one declared id and give `Err(DuplicateObservation)` (`crates/driver/src/verification/policy.rs:228-230`). Round 1's filter did not cover this. Fixed by building no admission step in slice 2 (section 4, section 5 rule 2).
2. **An admitted observation has no source for `scope`.** `disposition` compares scope before outcome (`policy.rs:259-261`), so section 4's reasons were unreachable; copying the policy's scope would falsely assert the provider ran on the host's input closure. Fixed by the same change. This corrects round 1's claim that dropping `scope` from the type was enough.
3. **One `id` field cannot carry both job and pipeline id.** `RunRef` needs both (`crates/ci/src/run.rs:24-30`). Fixed: `id` is `Job.id`, new `pipeline_id`.

## Non-blocking, applied
`not_applicable` renamed `skipped_or_neutral`; the contradictory `green_loop` row removed; the stub called a conflicting definition (its `finalize` is `true` for zero checks, `crates/verification/src/lib.rs:34-36`); the unknown-field rule stated as open.

## Departure to rule on
The fix narrows ADR 0053 C-4, which asked slice 1 for a table "from there to `CheckObservation`". Section 4 now supplies only the first half. The ADR says any departure needs a new fresh-context pass over the diff; that pass has **not** run.

## Verdict on the ADR gate
Not satisfied. One of three planned reviewers produced findings, both reviewers are of unobserved identity, and the fixes depart from C-4 and are unreviewed. Slices 2 to 5 stay blocked.
