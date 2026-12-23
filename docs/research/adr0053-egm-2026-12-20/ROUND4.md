# ADR 0053 VerificationIR slice 1: readiness review round 4 (2026-12-23)
Reviewed: the draft as committed in `c1ac113003`, sha256 `8a78cc10904d8a8d3c2542f9ab88b010d91ae30a10b21ef39a16ffb1d14bbe62`. This is the text after the round 3 fixes, which round 3 recorded as never reviewed. Brief: `REVIEW_BRIEF_ROUND4.md`. Draft after this round's fixes: sha256 `222a42e6994eef267a01a756c4d2248afea19423f1cb3af1a6957081fededc56`.
## What ran
Three fresh-context reviewers with no conversation history. Served identities were not observed by the host, so no pass is labelled independent (O2a, O3b). The task requested `anthropic/claude-opus-5-5` for the first and `anthropic/claude-sonnet-5-5` for the second; the third used the agent's own configured model.
| Reviewer | Requested model | Verdict | Could slice 3 be built from this text alone? |
|---|---|---|---|
| `egm-implementation-readiness` | `anthropic/claude-opus-5-5` | READY-AFTER-FIXES | No: crate placement of the adapter, O6, provider string |
| `egm-comprehension` | `anthropic/claude-sonnet-5-5` | READY-AFTER-FIXES | No: dependency direction, `&Pipeline` signature, O6 |
| `egm-design` (adversarial) | agent default | READY-AFTER-FIXES | No: seven items, see below |
All three returned the same verdict. Each blocking finding below was checked against the repository by the author before it was applied.
## Findings and dispositions
Applied to the draft (checked against source first):
1. **Dependency direction contradicted the built crate** (all three). The crate depends on `omp-forge` (`crates/reported-checks/Cargo.toml`), so `omp-forge` cannot depend on it. Section 6 now states the direction as built and reads owner answer O1 accordingly. That reading is recorded as not an owner decision.
2. **Slice 2 already decodes** (all three). The type derives `Deserialize` and tests decode one item (`lib.rs:69,180-190`). The draft said no wire form is exercised. Section 6 now says single-item decode exists and forbids decoding a `Vec<ReportedCheck>` until a batch rule exists.
3. **O6 blocked slice 3** (all three). A provisional default is recorded: no row, pipeline status not carried. The consequence is stated: a failed pipeline with zero jobs never reaches the judge.
4. **Slice 3 adapter had no signature** (comprehension, readiness). `provider`, `pipeline_id` and `revision` live on `Pipeline` (`crates/ci/src/run.rs:88-132`). Section 6 now gives a function over `&Pipeline` in `omp-ci`, `provider` as `CiProvider.id`, and a total `match` over `CiStatus` with no `_` arm.
5. **Rule 5.2 "holds by construction" was only true for slices 2 and 3** (design). `CheckObservation` has public fields (`policy.rs:71-81`). Reworded; slice 4 must add a test.
6. **A reported success can reach `Passed` through `EvidenceSubmission` without touching `ReportedCheck`** (design). New admission rule 7 forbids reported-source data there; slice 4 must pin it with a test.
7. **The "unestablished" label had no carrier** (design). Stated as a slice 4 decision; the label must not be optional at the judge input.
8. **`required` was described as set by the reporter** (comprehension). `forge::Check` says the host decides (`check.rs:3-5,47-48`). Draft and the crate doc comment corrected.
9. **Stale text**: slices 2 to 5 wait, "before any slice 2 work", `crates/verification` deleted first, section 4 reference, TASKS line 280, C-4 line range, reviewer attribution. All corrected.
10. **The draft's O1 to O10 collided with the ADR's own O1 to O3.** Prefixed `VIR-` throughout the draft and in the two crate doc comments that cite it.
11. `Cancelled` serialises as `cancelled` and `CiStatus::Canceled` as `canceled`; the draft no longer says the names match.
Recorded as open questions, not decided: VIR-O11 (`ForgeChecks.target` is not carried), VIR-O12 (the type allows `id: None` and an empty `provider` on a `ci` item).
Not applied:
- `ReportedSource` is not `#[non_exhaustive]` (readiness). No code outside the crate matches on it, and slice 5 is deferred. Revisit when `green_loop` is added.
- Undefined terms in the draft (S1 to S4, D1 to D8, EGM, input closure, established half) (comprehension). The ADR defines them; fix when the text lands there.
## Edits the ADR needs when slice 1 lands
The comprehension reviewer found that landing the draft would contradict ADR text it does not replace. These lines of `docs/adr/0053-independent-verdicts.md` need an explicit amendment in the same change:
- C-4 (`:231-232`): the mapping "to `CheckObservation`" and "the `green-loop` cache always maps to `Inconclusive`" are narrowed by the owner-accepted departure (2026-12-20); `green-loop` is outside the slice 2 type.
- `:104`, `:110`, `:178`: say the field list, wire form, mapping table and admission rule are undefined or open.
- `:106`: says a host admission step maps a reported item to a `CheckObservation` and names `green-loop` as an adapter.
- `:144`: says "8 unit tests" and "Not built: any decoder"; the crate has 11 tests and decodes a single item.
## Gate status
**Not satisfied for the revised text.** The fixes carry new decisions that no reviewer has read: the dependency-direction reading of O1, the O6 default, admission rule 7, the label requirement, the slice 3 adapter shape, and the batch-decode ban. ADR 0053 asks for a fresh-context pass over a departure from a reviewed text. The fix diff for that pass is `ROUND4_FIXES.diff`. Slices 3 to 5 stay blocked until it is read, or until the owner waives it.
