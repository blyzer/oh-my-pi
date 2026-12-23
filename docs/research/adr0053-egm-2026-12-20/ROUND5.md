# ADR 0053 VerificationIR slice 1: readiness review round 5 (2026-12-23)
Reviewed: the round 4 fix diff (`ROUND4_FIXES.diff`), at commit `e962e5c5bb`. Draft reviewed, sha256 `222a42e6994eef267a01a756c4d2248afea19423f1cb3af1a6957081fededc56`. Draft after this round's fixes: sha256 `427cb5f806f4d1251192c7ad5533cfdfc16e2c93a1712f5843f21a33cedfd491`.
## What ran
Two fresh-context reviewers with no conversation history, scoped to the new decisions in the diff. Served identities were not observed by the host, so no pass is labelled independent (O2a, O3b).
| Reviewer | Requested model | Verdict | Could slice 3 be built from this text alone? |
|---|---|---|---|
| `egm-implementation-readiness` | `anthropic/claude-opus-5-5` | READY-AFTER-FIXES (1 blocking) | No: VIR-O12 had no default |
| `egm-design` (adversarial) | `anthropic/claude-fable-5-2` | READY-AFTER-FIXES (3 blocking) | not asked |
Each blocking claim was checked against the repository before it was applied.
## Findings and dispositions
Applied:
1. **VIR-O12 had no default** (readiness, blocking). Default written: an empty `Job.id`, `Pipeline.id`, `CiProvider.id` or `Pipeline.revision` becomes `None`, as `web_url` does. The consequence is stated: jobs with empty ids cannot be told apart by id.
2. **Rule 2's "by construction" was false from slice 3** (design, blocking). `omp-driver` does not depend on `omp-ci` directly, but `cargo tree -p omp-driver` lists it, so a crate `omp-ci` depends on is reachable from the driver. Rule 2 now holds by construction in slice 2 only, and is a contract from slice 3. Slice 3 must add a manifest guard; slice 4 must replace it with a source test.
3. **A third path was covered by neither test** (design, blocking). `CheckObservation` has public fields. Rules 2 and 7 now cover any value derived from `ReportedCheck`, `CiStatus` or `CheckState`.
4. **Rule 7's test could not detect the bypass** (both, blocking in design). `provenance.provider` is a free string checked only for blank (`evidence.rs:55,337`). Rule 7 is now labelled a contract, as Q2 is, and pinned by the caller shape: the only non-test callers of `publish_evidence` are `runner.rs:570,694` with provider `omp-native-package-checks` (`runner.rs:616-620`).
5. VIR-O6's consequence was understated: pipeline status is dropped, so a failed pipeline whose jobs all pass reaches the judge as all `reported_success`. Stated; slice 4 decides a per-pipeline carrier.
6. The batch-decode ban is a contract and covers any decode of more than one item, and an unknown source or field as well as an unknown state.
7. Rule 4 now requires a slice 4 test on the judge input.
8. The VIR-O1 reading is now labelled a departure from the literal text, accepted with the slice 2 scope (relayed, not quoted).
9. The adapter's return type is stated (an iterator), and the `cap-ci` feature effect (builds also compile `omp-forge`) is recorded for slice 3 to check.
10. Self-contradictions aligned: "unknown state cannot occur", "first slice that decodes the wire form", "as the provider reported it" (draft and the crate comments), and the cite `lib.rs:186-192`.
Not applied: none of the findings was rejected.
## Additional ADR lines the landing must amend
In addition to the list in `ROUND4.md`:
- `docs/adr/0053-independent-verdicts.md:144` and `:281` say the crate depends on `omp-core` and `omp-forge` only; it also has `serde`.
- `:282` says the unknown-state rule moves to the "first decoding slice"; it is now the first slice that decodes a batch.
- `:233` says "Slices 2 to 5 wait for slice 1's fresh-context readiness review"; slice 2 was built under the waiver.
## Gate status
**Not satisfied for the revised text.** Both rounds returned READY-AFTER-FIXES and every blocking finding was applied, but the round 5 fixes carry one new provisional default (VIR-O12) and widen rules 2 and 7. A final pass over `ROUND5_FIXES.diff` is the next step. Slices 3 to 5 stay blocked until it is read, or until the owner waives it.
