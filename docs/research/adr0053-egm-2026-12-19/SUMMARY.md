# ADR 0053 Slice B: EGM pass, 2026-12-19

Provisional. Recorded by the coordinating agent under the AGENTS.md "Autonomous runs" delegation. Not an owner decision. The 0053 STATUS row is unchanged.

Source revision reviewed: `omp2` `1d6fa157e2`. Slice A is an ancestor (`0de158c04a`).
Reviewers: two fresh-context reviewers, each `anthropic/claude-haiku-5-5` at high effort, no conversation history. The served identity was not observed by the host, so neither is labelled independent.

| Reviewer | Report | Verdict |
|---|---|---|
| zoom-out | `zoom_out_report.md` | READY-TO-ACCEPT-AFTER-FIXES |
| implementation readiness | `implementation_readiness_report.md` | READY-TO-ACCEPT-AFTER-FIXES |

## Agreement

- Slice B is the right next slice, and no code should start yet. As written it cannot be built in one PR with no open decision.
- Both found the same gap: C-1 and C-2 fix the identity rule but not the record's shape, where it is computed, or how a route becomes an identity. The readiness reviewer lists nine gaps (G1 to G9). `judge` and `judge_with_verification` receive no route or model information, and there is no taxonomy digest.
- Neither found a gap that needs an owner decision. The readiness reviewer proposes a doc-only ADR amendment (its section 5), with defaults: `IndependenceRecord` in `omp-journal`, `true` unrepresentable, `None` for gate-only and producing phases.
- Nothing reads `independent` today. Until a `require_independent` policy exists, Slice B is audit data only.

## Where they differ

The zoom-out reviewer would cut Slice B down ("B-lite") and delete most of the gated list: VerificationIR slices 1 to 5, the D7 recipe, and two of the three D6 digests. The readiness reviewer takes the gated list as given. Reversing VerificationIR Q2 needs an owner decision, so this split is not settled here.

## Not done

- No ADR text was changed, and no code. Applying the section 5 amendment is the next step and needs the owner's say, because ADR 0053 is owner-accepted.
- The stray `omp-verification` and `omp-context` crates from `d9a9d5105b` are unresolved. `omp-context` has a bool-only `IndependenceRecord` that cannot carry `unknown`.
