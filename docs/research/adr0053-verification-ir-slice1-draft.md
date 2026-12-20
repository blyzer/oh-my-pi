# ADR 0053 VerificationIR, slice 1 (doc-only): scope draft

Status: DRAFT, owner-decided on the crate name and the C-4 narrowing (2026-12-20), not yet through a full fresh-context review. Owner answers O1 to O3 and provisional answers for O4, O7, O8 and the crate name recorded 2026-12-20 (section 7); STATUS stays "not owner-reviewed". Still not an acceptance: the fresh-context readiness review has not run. This note does not amend ADR 0053 and changes no code.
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

One `ReportedCheck` per reported item. Every field is taken from a field one of the three sources already carries, except two authored here: `source` (a constant per adapter, `ci` or `forge` only: the `green-loop` cache is not in the slice 2 type, see O9 below) and the `ReportedState` values in section 3.

| Field | Meaning | `omp-ci` source | `omp_forge::Check` source |
|---|---|---|---|
| `source` | which adapter reported it: `ci` or `forge` | constant | constant |
| `provider` | provider that owns the item | `Pipeline.provider` | absent |
| `id` | opaque provider id of this item | `Job.id` | absent (name only) |
| `pipeline_id` | the pipeline a job belongs to; with `provider` and `id` it rebuilds a `RunRef` (`crates/ci/src/run.rs:24-30`) | `Pipeline.id` | absent |
| `name` | name as reported; never normalised | `Job.name` (may be empty) | `Check.name` |
| `state` | reported state, see section 3 | `CiStatus` | `CheckState` |
| `required` | whether the reporter marks it a gate | absent | `Check.required` |
| `revision` | revision the item ran against | `Pipeline.revision` | absent |
| `web_url` | browser URL | `Job.web_url` (empty means none) | `Check.web_url` |

Two source facts the table makes visible and the draft keeps honest:
- `forge::Check` has no id and no revision, so it cannot be tied to a revision by itself. That is one reason a reported item cannot be treated as established (section 5): nothing ties it to the host's input closure.
- `omp-ci` reports `Pipeline` and `Job` as two levels. Decided (O3): one `ReportedCheck` per `Job`, carrying `pipeline_id`, `provider` and `revision`. Two jobs with an empty `name` in one pipeline are told apart by `id`, never by `name`. No pipeline row. A pipeline with zero jobs is open question O6.

`ReportedCheck` carries no `evidence`, no `scope` and no outcome. Those belong to `CheckObservation`; a reported item has none of them, which is the point of the layer. A `ReportedCheck` for a `Job` whose pipeline has failed but whose own status is `Skipped` still reports `skipped_or_neutral`; the pipeline status is not shown on the row (open question O6 covers whether it should be).

## 3. Reported status and mapping table

`ReportedState` is a closed set of six states that both source enums collapse onto. It is not smaller than `CheckState` (five variants); it is the union of what the two enums can say, with `Queued`, `Running` and `Manual` merged into `pending`.

| `ReportedState` | `CiStatus` | `CheckState` |
|---|---|---|
| `pending` | `Queued`, `Running`, `Manual` | `Pending` |
| `reported_success` | `Success` | `Success` |
| `reported_failure` | `Failure` | `Failure` |
| `errored` | (none) | `Error` |
| `skipped_or_neutral` | `Skipped` | `Neutral` |
| `cancelled` | `Canceled` | (none) |

Notes on the choices, each checkable against source:
- `Manual` is non-terminal in `CiStatus::is_terminal` (it waits for `PlayManual`), so it folds into `pending`.
- `reported_success` and `reported_failure` carry the word *reported* on purpose. `CheckOutcome::Passed` is defined as host-established; a reported success is not.
- `Neutral` maps to `skipped_or_neutral` and does not satisfy a required check, matching `CheckState::satisfies_required` (only `Success` satisfies).
- `CiStatus` has no error state and `CheckState` has no cancelled state. The empty cells are real, not omissions.

## 4. Reported state and `CheckObservation`: no mapping in slice 2

Slice 2 builds **no admission step**, so no `ReportedCheck` is ever turned into a `CheckObservation`. This replaces the table the first draft carried here, for two reasons found by review and checked against `crates/driver/src/verification/policy.rs`:

1. **A scope would have to be invented.** `CheckObservation` requires a `scope` (`{inputs, policy}` digests, `policy.rs:15-20,72-80`) and `disposition` compares it before it reads the outcome (`policy.rs:259-261`). A reported item has no input or policy digest. Any scope other than the policy's own yields `ScopeMismatch` for every row, so the reasons the old table promised (`Neutral`, `Cancelled`, `Incomplete`) were unreachable. Copying the policy's scope would assert that the provider ran on the host's input closure, which nothing established.
2. **Admission can abort the whole evaluation.** `evaluate` returns `Err(DuplicateObservation)` when two observations share one declared id (`policy.rs:228-230`). Two reported items can match one declared id: a forge `Check{name:"test"}` and an omp-ci `Job{name:"test"}` both pass an exact-id filter. A filter that checked only "id not already taken by a host observation" still fails here.

Under the C-4 baseline every admitted item would be `Inconclusive`, and a required check with no observation is already `Inconclusive(MissingResult)` (`policy.rs:256-258`). So admission cannot change a `GateVerdict`; it could only change a reason string, and it is the only place a reported item can cause harm. Building none is the safe baseline.

If a later slice builds admission, it belongs in `omp-driver` (the new crate sits below the driver types and cannot name `CheckObservation`). It must then (a) match at most one reported item per declared id and refuse the rest, (b) take its scope from a source it can defend, and (c) answer which `InconclusiveReason` each state gets. Those three decisions are not made here. The reasons proposed in the first draft (`Incomplete` for pending and errored, `Untrusted` for reported success and failure, `Neutral`, `Cancelled`) are kept only as a starting point for that slice and are not a contract.

**Departure from ADR 0053 C-4. Owner accepted it on 2026-12-20 (section 7).** C-4 (`docs/adr/0053-independent-verdicts.md:226-232`) says slice 1 contains a mapping table "from `CiStatus` and `CheckState` to a reported status and from there to `CheckObservation`". This draft supplies the first half (section 3) and deliberately not the second, because the second half cannot be written without inventing a scope or admitting duplicate ids (above). That is a narrowing of what C-4 asked for, not a completion of it. The owner accepted it. Per the ADR's own rule, any departure from a reviewed text still needs a new fresh-context pass over the diff, and that pass has not run, so the accepted narrowing is not yet a reviewed one.

## 5. Admission rule

1. A `ReportedCheck` is never a `CheckObservation`. A host admission step is the only path from one to the other, and **slice 2 builds none** (section 4).
2. Consequently a reported item cannot change a `GateVerdict` and cannot make `evaluate` return `Err`, because it never reaches `evaluate`. This holds by construction, not by a filter. The earlier draft claimed it held under an id filter; that was false (section 4, reason 2).
3. A reported item never sets `evidence` from provider bytes. An evidence digest identifies bytes, not producer trust (`policy.rs:65-70`), so a digest over provider output would let a reported success reach `Passed` through the reducer's own rules (`policy.rs:262-270`).
4. Items shown to the judge carry the label *unestablished*. The judge may weigh them; the gate may not.
5. A path that lets a reported result count toward a required PASS reverses Q2. It needs an owner decision recorded in ADR 0053 and a defined admission path first. This draft defines none.
6. The `green-loop` cache is never admitted. Its truth is a rebuildable cache that session rewind does not restore (`extensions/green-loop/README.md`); slice 5 is deferred, not removed. It is not in the slice 2 type at all (provisional answer to O9, section 7), so section 3 has no row for it.
## 6. Slice 2 type shape and wire form

Provisional design defaults for the slice 2 author, taken from the source types the fields come from. They are proposals the owner may overturn.

**Rust shape.**
- `ReportedCheck { source: ReportedSource, provider: Option<Str>, id: Option<Str>, pipeline_id: Option<Str>, name: Str, state: ReportedState, required: Option<bool>, revision: Option<Str>, web_url: Option<Str> }`.
- `provider` is `Option<Str>`, not `Option<CiProvider>`: `CiProvider` is defined in `omp-ci` (`crates/ci/src/provider.rs:19`), and the slice 2 crate must not depend on `omp-ci` yet. The slice 3 `omp-ci` adapter converts `CiProvider` to its string form. (A first version of this section named `CiProvider` and would not have compiled against a crate depending on `omp-core` and `omp-forge` only; round 3 follow-up caught it.)
- Optionality follows the source: `omp_forge::Check` has no `provider`, `id`, `pipeline_id` or `revision`, so those are `Option`; `omp-ci` has no `required`, so `required` is `Option<bool>`. `web_url`: `omp-ci` uses an empty `Str` for none and `forge` uses `Option<Str>`; the type normalises both to `Option<Str>` and treats an empty string as `None`.
- `ReportedSource` is `ci` or `forge`. No `green_loop` variant (O9).
- `ReportedState` is the six states of section 3. The `forge::Check` adapter is a total `match` over `CheckState`, which is an exhaustive enum (`crates/forge/src/check.rs:31`), so an unknown state cannot occur in slice 2.
- The slice 2 crate depends on `omp-core` and `omp-forge` only. `omp-ci` arrives with its adapter in slice 3 and `omp-driver` with judge wiring in slice 4; nothing in the driver would use the crate before then. This refines owner answer O1 (a crate all three depend on) in timing, not in direction.

**Wire form.** Slice 2 keeps the type in memory, so no wire form is exercised yet. When a slice first serialises it: serde, snake_case field and variant names (matching `CiStatus` and `CheckState`, `serde(rename_all = "snake_case")`), absent optional fields omitted, and **`deny_unknown_fields`**, the convention of the neighbouring verification records (`crates/driver/src/verification/evidence.rs:52`). Unknown-field rejection means adding a field is a breaking change, which is acceptable because version is carried by payload name (O4).

**Unknown `state` on decode.** The rule that one provider adding a variant must reject the single item and not the batch belongs to the first slice that decodes the wire form, because only a decoder can meet an unknown state. That slice must define the batch decoder and its error type. It is not part of slice 2.

## 7. Owner answers and provisional answers

Decided by the owner on 2026-12-20 (answers to this draft's O1 to O3):
- **O1 (placement): a new small crate** that `omp-ci`, `omp-forge` and `omp-driver` all depend on. `ci` and `forge` stay free of a driver dependency, and the neutral type sits below the driver types, as Q1 requires.
- **O2 (reported failure): stays `Inconclusive` and non-blocking.** Q2 applied literally. Section 4's `reported_failure` row stands.
- **O3 (omp-ci rows): one row per `Job` only.** Each `Job` row carries `pipeline_id`, `provider` and `revision`.
- **Crate name: `omp-reported-checks`** (`crates/reported-checks`), decided by the owner on 2026-12-20. It replaces the provisional choice below, which had split the reviewers against `omp-check`.
- **C-4 narrowing accepted** by the owner on 2026-12-20: slice 1 supplies the mapping from `CiStatus` and `CheckState` to a reported status (section 3) and does not supply the mapping from there to `CheckObservation`; slice 2 builds no admission step. This is the owner ruling the departure note in section 4 asked for.

**Provisional answers, 2026-12-20.** The owner delegated O4, O7, O8 and the crate name to a structured review. Three reviewers read this draft and the source (`egm-implementation-readiness`, `egm-zoom-out`, `egm-design`); the `egm-design` report was cut off in transit and is NOT counted below. All three run on the same model family, so their blind spots are likely correlated. The owner may overturn any of these; build so the work survives a different answer.
- **Crate name (provisional, superseded by the owner decision above): `omp-reported-checks`** (`crates/reported-checks`). It matched the `ReportedCheck` type and does not claim authority, which `verification`, `verify` and `verdict` would. The implementation-readiness reviewer preferred `omp-check` and noted it fits the short-noun style; the zoom-out reviewer argued it is easily confused with `forge::Check`. Chosen: `omp-reported-checks`. The stub `crates/verification` (`omp-verification`, 140 lines, no dependents found) is a conflicting definition, not an unrelated one: it declares `pub struct VerificationIR` and its `finalize` sets `verified` from `checks.values().all(..)`, which is `true` for zero checks (`crates/verification/src/lib.rs:13-18,34-36`). It is deleted first in slice 2, not renamed. `Cargo.lock` lists `omp-verification`, so the lockfile changes with it.
- **O8 (join): do not build one in slice 2.** A missing observation is already `Inconclusive(MissingResult)` (`crates/driver/src/verification/policy.rs:256-258`), and every admitted reported item is `Inconclusive` too, so admission never changes a `GateVerdict`. The join is the only place a reported item can do harm: a wrong name-to-id match yields `UnknownObservation` or `DuplicateObservation`, and either aborts the whole evaluation (`policy.rs:225-230`). Judge-only display needs no join. If admission is ever built, it belongs in `omp-driver`, not in the new crate, which sits below the driver types and cannot name `CheckObservation`. If a later slice does build one, the default is exact id match only.
- **O7 (scope): do not put `scope` on `ReportedCheck`, and build no admission in slice 2.** `scope` exists only to construct a `CheckObservation`. The round 2 adversarial review showed an admission step cannot be built without inventing a scope (section 4). Keep `revision` as the provider reported it.
- **O4 (version): no in-struct version field.** If the type is ever journaled, version it by payload name like `adw.phase.settle@1` (`crates/journal/src/runlog.rs`). Slice 2 keeps the type in memory, so nothing is durable yet. Unknown *fields* follow the neighbouring records and use `deny_unknown_fields` (`crates/driver/src/verification/evidence.rs:52`), so adding a field is a breaking change carried by the payload name (section 6). Unknown `state` values are a decoder concern for the first slice that decodes the wire form (section 6).

Dissent worth keeping: the 2026-12-19 zoom-out report recommends deleting `VerificationIR` slices 1 to 5 and C-4 from ADR 0053, because every reported item is `Inconclusive` and its only consumer, the D4 judge, is unbuilt. The owner's O1 answer chose a crate anyway, so this draft proceeds, but that argument has not been answered, only overruled.

Further provisional answers, from the round 3 reviews (2026-12-20), same standing as the others above:
- **O9 (green-loop in the type): not in slice 2.** Slice 5 is deferred, and the cache is never admitted. Leave the `green_loop` source variant out and add it with slice 5 if the owner wants it.
- **O5 (`required`): the type carries `required: Option<bool>` as the provider reported it, and nothing in slice 2 reads it.** Only the policy's own `CheckRequirement.required` ever counts toward a verdict. Whether the judge is shown the reported flag is a slice 4 question.
- **Unknown-field rule: `deny_unknown_fields`** (section 6).

Still open:
- **O6. A pipeline with no jobs** yields no row under job-only rows. Does not block slice 2 (CI rows arrive in slice 3). Acceptable, or emit one row? It also covers whether the pipeline's own status is shown on a job row.
- **O10. `cancelled` mapping.** `Cancelled` versus `EffectsUnknown` for a cancelled CI job. Concerns admission, which slice 2 does not build, so it does not block slice 2.

## 8. Verification plan for slice 1 (doc-only)

- Every row in sections 2 to 4 is checkable against the cited source line; the readiness review should spot-check each source cell.
- Fresh-context readiness review per the ADR 0053 Implementation gate (multi-viewpoint pass, then fresh-context reviewers), before any slice 2 work.
- No code, no test, no change to S1 to S4 types.

## 9. Limits of this draft

- Source was read on the working tree; types and line numbers can have moved since the ADR text was written. The adversarial reviewer could not see the staged `REVIEW_BRIEF.md` and inferred its task from the prompt; its findings were checked against `policy.rs` by the author before being applied.
- The table in section 3 is the author's proposal, not an owner decision. Only Q1, Q2 and the C-4 baseline are decided.
- A bounded three-reviewer pass ran on 2026-12-20 (source fidelity, adversarial, implementation readiness), all by `claude-haiku-5-5`. It is not the ADR's full readiness review, and none of the reviewers is labelled independent. Its findings are folded into sections 3, 5 and 6 and questions O7 to O10. The full fresh-context readiness review has not been run on this revision.
- Not read: `crates/review`, the judge's actual input code, and the `green-loop` source beyond its README.
