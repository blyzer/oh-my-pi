# ADR 0053 VerificationIR, slice 1 (doc-only): scope draft

Status: DRAFT. Owner answers O1 to O3 and provisional answers for O4, O7, O8 and the crate name recorded 2026-12-20 (section 7); STATUS stays "not owner-reviewed". Still not an acceptance: the fresh-context readiness review has not run. This note does not amend ADR 0053 and changes no code.
Source of the scope: ADR 0053 section "VerificationIR (owner answer 2026-12-03, OQ-17)", owner decisions Q1 and Q2 (2026-12-10), council decision C-4, TASKS.md line 280.
Read on the working tree at the time of writing; no build or test was run.

## 1. What slice 1 is, and is not

Slice 1 is text. It fixes four things the ADR lists as "still open": the field list, the wire form, the mapping table, and the admission rule. It lands in ADR 0053 after a fresh-context readiness review. It does not add a type, an adapter or a test. Slices 2 to 5 wait for that review (C-4).

Already decided, and not reopened here:
- Q1: `VerificationIR` sits beneath the driver types. It is the provider-neutral shape of a *reported* check result. `CheckOutcome`, `CheckDisposition`, `GateVerdict` and `EvidenceRecord` stay the established half and the only gate input.
- Q2: a provider-reported CI or forge result informs the judge and never counts toward a required PASS. Revisitable only with a defined admission path.
- C-4 baseline: every reported item maps to `Inconclusive`; the `green-loop` cache always maps to `Inconclusive`; results shown to the judge are labelled unestablished.
- `VerificationIR` does not gate D1 to D8, and it is additive: it changes none of the S1 to S4 types or tests.

## 2. Field list (proposed)

One `ReportedCheck` per reported item. Every field is taken from a field one of the three sources already carries, except two authored here: `source` (a constant per adapter) and the `ReportedState` values in section 3.

| Field | Meaning | `omp-ci` source | `omp_forge::Check` source | `green-loop` source |
|---|---|---|---|---|
| `source` | which adapter reported it (`ci`, `forge`, `green_loop`) | constant | constant | constant |
| `provider` | provider that owns the item | `Pipeline.provider` | absent | absent |
| `id` | opaque provider id | `Pipeline.id` or `Job.id` | absent (name only) | absent |
| `name` | name as reported; matched exactly, never normalised | `Pipeline.name` or `Job.name` (may be empty) | `Check.name` | test command or path set |
| `state` | reported state, see section 3 | `CiStatus` | `CheckState` | cache entry |
| `required` | whether the reporter marks it a gate | absent | `Check.required` | absent |
| `revision` | revision the item ran against | `Pipeline.revision` | absent | absent |
| `web_url` | browser URL | `web_url` (empty means none) | `Check.web_url` | absent |

Two source facts the table makes visible and the draft keeps honest:
- `forge::Check` has no id and no revision, so it cannot be tied to a revision by itself. That is the reason it can never become established without a host step (section 5).
- `omp-ci` reports `Pipeline` and `Job` as two levels. Decided (O3): one `ReportedCheck` per `Job`, carrying the pipeline `id`, `provider` and `revision`. No pipeline row. A pipeline with zero jobs is open question O6.

`ReportedCheck` carries no `evidence`, no `scope` and no outcome. Those belong to `CheckObservation`; a reported item has none of them, which is the point of the layer.

## 3. Reported status and mapping table

`ReportedState` is a closed set of six states that both source enums collapse onto. It is not smaller than `CheckState` (five variants); it is the union of what the two enums can say, with `Queued`, `Running` and `Manual` merged into `pending`.

| `ReportedState` | `CiStatus` | `CheckState` |
|---|---|---|
| `pending` | `Queued`, `Running`, `Manual` | `Pending` |
| `reported_success` | `Success` | `Success` |
| `reported_failure` | `Failure` | `Failure` |
| `errored` | (none) | `Error` |
| `not_applicable` | `Skipped` | `Neutral` |
| `cancelled` | `Canceled` | (none) |

Notes on the choices, each checkable against source:
- `Manual` is non-terminal in `CiStatus::is_terminal` (it waits for `PlayManual`), so it folds into `pending`.
- `reported_success` and `reported_failure` carry the word *reported* on purpose. `CheckOutcome::Passed` is defined as host-established; a reported success is not.
- `Neutral` maps to `not_applicable` and still blocks when required, matching `CheckState::satisfies_required` (only `Success` satisfies).
- `CiStatus` has no error state and `CheckState` has no cancelled state. The empty cells are real, not omissions.

## 4. From reported state to `CheckObservation` (baseline)

`CheckObservation` is `{ id, scope, evidence, outcome }`. Under the C-4 baseline every reported item yields an `Inconclusive` observation, and the table gives the reason:

| `ReportedState` | `CheckOutcome` | `InconclusiveReason` |
|---|---|---|
| `pending` | `Inconclusive` | `Incomplete` |
| `reported_success` | `Inconclusive` | `Untrusted` |
| `reported_failure` | `Inconclusive` | `Untrusted` |
| `errored` | `Inconclusive` | `Incomplete` |
| `not_applicable` | `Inconclusive` | `Neutral` |
| `cancelled` | `Inconclusive` | `Cancelled` |
| `green_loop` (any state) | `Inconclusive` | `Untrusted` |

Why `Untrusted` for a reported success or failure: the reducer contract says an adapter that cannot establish provenance must emit `Inconclusive`, and `Untrusted` is the variant for "the host could not establish evidence provenance or integrity". A reported failure maps to `Inconclusive`, not `Failed`, because `Failed` means the host confirmed the violation. This is the conservative reading of Q2; see open question O2.

## 5. Admission rule

1. A `ReportedCheck` is never a `CheckObservation`. A host admission step is the only path from one to the other.
2. **The step must filter before it constructs.** `VerificationPolicy::evaluate` returns `Err(UnknownObservation)` for an observation whose id is not a declared check (`crates/driver/src/verification/policy.rs:225-227`) and `Err(DuplicateObservation)` for a repeated id (`:228-230`). An error aborts the whole evaluation. A reported CI job with an arbitrary name must therefore never become an observation for an undeclared id, and must never share an id with an observation the host already produced. The step emits a `CheckObservation` only when its id exactly matches a declared `CheckRequirement.id` that has no host-produced observation. Every other reported item stays a `ReportedCheck` and goes to the judge only.
3. For a matched id, the baseline emits `CheckOutcome::Inconclusive(reason)` per section 4, with `evidence: None`. It never emits `Passed` or `Failed`, and never sets `evidence` from provider bytes: an evidence digest identifies bytes, not producer trust (`policy.rs:65-70`), so a digest over provider output would let a reported success reach `Passed` through the reducer's own rules (`policy.rs:262-270`).
4. The guarantee is therefore: a reported item cannot change a `GateVerdict`, and cannot make `evaluate` return `Err`. Both halves are required; the first alone was false in the previous draft.
5. Items shown to the judge carry the label *unestablished*. The judge may weigh them; the gate may not.
6. A path that lets a reported result count toward a required PASS reverses Q2. It needs an owner decision recorded in ADR 0053 and a defined admission path first. This draft defines none.
7. The `green-loop` cache is always `Inconclusive`. Its truth is a rebuildable cache that session rewind does not restore (`extensions/green-loop/README.md`); slice 5 is deferred, not removed. It has no `ReportedState` row and none is proposed: it is never admitted, so section 3 does not need to map it (open question O9 asks whether it should appear in the type at all).
## 6. Wire form

Proposed, to be settled in readiness review rather than here: a serde struct with snake_case field and variant names, matching how `CiStatus` and `CheckState` already serialise (`serde(rename_all = "snake_case")`). Unknown `state` values reject the single item, not the batch: one provider adding a new enum variant must not discard every other reported check. The rejected item is surfaced to the judge as an adapter error, never mapped to a default state. Absent optional fields are omitted. No version field in slice 1; whether one is needed is open question O4.

## 7. Owner answers and provisional answers

Decided by the owner on 2026-12-20 (answers to this draft's O1 to O3):
- **O1 (placement): a new small crate** that `omp-ci`, `omp-forge` and `omp-driver` all depend on. `ci` and `forge` stay free of a driver dependency, and the neutral type sits below the driver types, as Q1 requires.
- **O2 (reported failure): stays `Inconclusive` and non-blocking.** Q2 applied literally. Section 4's `reported_failure` row stands.
- **O3 (omp-ci rows): one row per `Job` only.** Each `Job` row carries the pipeline `id`, `provider` and `revision`.

**Provisional answers, 2026-12-20.** The owner delegated O4, O7, O8 and the crate name to a structured review. Three reviewers read this draft and the source (`egm-implementation-readiness`, `egm-zoom-out`, `egm-design`); the `egm-design` report was cut off in transit and is NOT counted below. All three run on the same model family, so their blind spots are likely correlated. The owner may overturn any of these; build so the work survives a different answer.
- **Crate name: `omp-reported-checks`** (`crates/reported-checks`). It matches the `ReportedCheck` type and does not claim authority, which `verification`, `verify` and `verdict` would. The implementation-readiness reviewer preferred `omp-check` and noted it fits the short-noun style; the zoom-out reviewer argued it is easily confused with `forge::Check`. Chosen: `omp-reported-checks`. The unrelated stub `crates/verification` (`omp-verification`, 140 lines, no dependents found) is deleted in slice 2, not renamed.
- **O8 (join): do not build one in slice 2.** A missing observation is already `Inconclusive(MissingResult)` (`crates/driver/src/verification/policy.rs:256-258`), and every admitted reported item is `Inconclusive` too, so admission never changes a `GateVerdict`. The join is the only place a reported item can do harm: a wrong name-to-id match yields `UnknownObservation` or `DuplicateObservation`, and either aborts the whole evaluation (`policy.rs:225-230`). Judge-only display needs no join. If admission is ever built, it belongs in `omp-driver`, not in the new crate, which sits below the driver types and cannot name `CheckObservation`. If a later slice does build one, the default is exact id match only.
- **O7 (scope): do not put `scope` on `ReportedCheck`.** `scope` exists only to construct a `CheckObservation`, so it follows O8. Keep `revision` as the provider reported it.
- **O4 (version): no in-struct version field.** If the type is ever journaled, version it by payload name like `adw.phase.settle@1` (`crates/journal/src/runlog.rs`). Slice 2 keeps the type in memory, so nothing is durable yet. Unknown `state` values reject the one item (section 6), which covers additive growth.

Dissent worth keeping: the 2026-12-19 zoom-out report recommends deleting `VerificationIR` slices 1 to 5 and C-4 from ADR 0053, because every reported item is `Inconclusive` and its only consumer, the D4 judge, is unbuilt. The owner's O1 answer chose a crate anyway, so this draft proceeds, but that argument has not been answered, only overruled.

Still open:
- **O5. `required`** is only reported by `forge`. Whether the judge is shown it, or only the policy's own `CheckRequirement.required` counts.
- **O6. A pipeline with no jobs** yields no row under job-only rows. Acceptable, or emit one row?
- **O9. green-loop in the type.** It is never admitted; whether it appears in `ReportedCheck` at all.
- **O10. `cancelled` mapping.** `Cancelled` versus `EffectsUnknown` for a cancelled CI job. Non-blocking.

## 8. Verification plan for slice 1 (doc-only)

- Every row in sections 2 to 4 is checkable against the cited source line; the readiness review should spot-check each source cell.
- Fresh-context readiness review per the ADR 0053 Implementation gate (multi-viewpoint pass, then fresh-context reviewers), before any slice 2 work.
- No code, no test, no change to S1 to S4 types.

## 9. Limits of this draft

- Source was read on the working tree; types and line numbers can have moved since the ADR text was written. The adversarial reviewer could not see the staged `REVIEW_BRIEF.md` and inferred its task from the prompt; its findings were checked against `policy.rs` by the author before being applied.
- The table in section 3 is the author's proposal, not an owner decision. Only Q1, Q2 and the C-4 baseline are decided.
- A bounded three-reviewer pass ran on 2026-12-20 (source fidelity, adversarial, implementation readiness), all by `claude-haiku-5-5`. It is not the ADR's full readiness review, and none of the reviewers is labelled independent. Its findings are folded into sections 3, 5 and 6 and questions O7 to O10. The full fresh-context readiness review has not been run on this revision.
- Not read: `crates/review`, the judge's actual input code, and the `green-loop` source beyond its README.
