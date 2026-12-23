# ADR 0053 VerificationIR slice 1: readiness review round 6 (2026-12-23)
Reviewed: the round 5 fix diff (`ROUND5_FIXES.diff`), at commit `557db85199`. Draft reviewed, sha256 `427cb5f806f4d1251192c7ad5533cfdfc16e2c93a1712f5843f21a33cedfd491`. Draft after this round's fixes: sha256 `0e765ac487303760f77c3cc7f7ff87e6d92c574810e8aa62cda815299a28a08b`.
## What ran
Two fresh-context reviewers with no conversation history, scoped to the last diff. Served identities were not observed by the host, so no pass is labelled independent (O2a, O3b).
| Reviewer | Requested model | Verdict | Could slice 3 be built from this text alone? |
|---|---|---|---|
| `egm-implementation-readiness` | `anthropic/claude-opus-5-5` | READY-AFTER-FIXES (1 blocking) | Almost: two choices left (the `cap-ci` feature, the batch-ban test) |
| `egm-design` (adversarial) | `anthropic/claude-fable-5-2` | READY-AFTER-FIXES (1 blocking) | not asked |
The readiness reviewer checked all 10 items in `ROUND5.md` against the draft and found each PRESENT.
## Findings and dispositions
All applied. Each was checked against the repository first (the `omp-ci` dependents come from `cargo tree -i omp-ci`; the struct and test lines from the file).
1. **The `cap-ci` feature choice had no default** (readiness, blocking). Default: an unconditional dependency; slice 3 adds a feature only if it measures a cost.
2. **VIR-O12's "as `web_url` does" was ambiguous** (design, blocking). The decoder normalises only `web_url` (`lib.rs:104`); the four identity fields are normalised by the slice 3 adapter only, so a decoded empty `id` stays `Some("")`. Stated, with the crate doc comment (`lib.rs:67-70`).
3. VIR-O12's consequence was understated: an empty `Pipeline.id` leaves every job of that pipeline without a key. Stated.
4. Three places contradicted the VIR-O12 default (`revision` as reported, jobs told apart by `id`, the crate comment). Qualified.
5. **Rule 2's guard did not cover the transitive path** (both). `omp-ci` is a direct dependency of `omp-envd`, `omp-tools` and `omp-ci-delegated`, and `omp-driver` depends on the first two. Slice 3 now also tests that those crates do not re-export `ReportedCheck`. The `CiStatus` and `CheckState` half has no guard until slice 4, and the text says so.
6. Rule 1 is now labelled a contract; rule 7 names derived values.
7. The batch-ban test is named (no non-test code decodes more than one item in a call); the first batch-decoding slice defines the decoder.
8. Stale cites (`lib.rs:70,181-193`, `:187-193`, `:73-100`) and stale round labels in the status line and section 9.
## Gate status
**Not satisfied for the final text, and not claimed.** Rounds 4, 5 and 6 each returned READY-AFTER-FIXES from two or three reviewers, and every blocking finding was applied. The blocking findings shrank from structural (round 4: dependency direction, decoder, O6) to defaults (rounds 5 and 6: VIR-O12, the `cap-ci` feature). The round 6 fixes are defaults, cites and wording, and no reviewer has re-read them. No pass is labelled independent, and all reviewers are Claude models.
This record does not release slices 3 to 5. The owner decides whether rounds 4 to 6 satisfy the Implementation gate, or asks for a further pass over `ROUND6_FIXES.diff`.
