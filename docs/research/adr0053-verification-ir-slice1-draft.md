# ADR 0053 VerificationIR, slice 1 (doc-only): scope draft

Status: DRAFT, owner-decided on the crate name and the C-4 narrowing (2026-12-20), revised after review rounds 4 to 6 of 2026-12-23 (`docs/research/adr0053-egm-2026-12-20/ROUND4.md`, `ROUND5.md`, `ROUND6.md`). Slice 2 was built from an earlier revision under the owner waiver of 2026-12-20; slices 3 to 5 stay behind the gate. Owner answers VIR-O1 to VIR-O3 and provisional answers for VIR-O4, VIR-O7, VIR-O8 and the crate name recorded 2026-12-20 (section 7); STATUS stays "not owner-reviewed". Still not an acceptance: no fresh-context review has read this revision (ROUND6.md states the gate status). This note does not amend ADR 0053 and changes no code.
Source of the scope: ADR 0053 section "VerificationIR (owner answer 2026-12-03, OQ-17)", owner decisions Q1 and Q2 (2026-12-10), council decision C-4, the `docs/adr/TASKS.md` row "ADR 0053 `VerificationIR` slice 1".
Read on the working tree at the time of writing; no build or test was run.

## 1. What slice 1 is, and is not

Slice 1 is text. It fixes four things the ADR lists as "still open": the field list, the wire form, the mapping table, and the admission rule. It lands in ADR 0053 after a fresh-context readiness review. It does not add a type, an adapter or a test. Slices 3 to 5 wait for that review (C-4); slice 2 was built before it under the owner waiver of 2026-12-20 (ADR 0053, "Owner waiver of the VerificationIR slice 1 readiness review").

Already decided, and not reopened here:
- Q1: `VerificationIR` sits beneath the driver types. It is the provider-neutral shape of a *reported* check result. `CheckOutcome`, `CheckDisposition`, `GateVerdict` and `EvidenceRecord` stay the established half and the only gate input.
- Q2: a provider-reported CI or forge result informs the judge and never counts toward a required PASS. Revisitable only with a defined admission path.
- C-4 baseline: every reported item maps to `Inconclusive`; the `green-loop` cache always maps to `Inconclusive`; results shown to the judge are labelled unestablished.
- `VerificationIR` does not gate D1 to D8, and it is additive: it changes none of the S1 to S4 types or tests.

## 2. Field list (proposed)

One `ReportedCheck` per reported item. Every field is taken from a field one of the three sources already carries, except two authored here: `source` (a constant per adapter, `ci` or `forge` only: the `green-loop` cache is not in the slice 2 type, see VIR-O9 below) and the `ReportedState` values in section 3.

| Field | Meaning | `omp-ci` source | `omp_forge::Check` source |
|---|---|---|---|
| `source` | which adapter reported it: `ci` or `forge` | constant | constant |
| `provider` | provider that owns the item | `Pipeline.provider` | absent |
| `id` | opaque provider id of this item | `Job.id` | absent (name only) |
| `pipeline_id` | the pipeline a job belongs to; with `provider` and `id` it rebuilds a `RunRef` (`crates/ci/src/run.rs:24-30`) | `Pipeline.id` | absent |
| `name` | name as reported; never normalised | `Job.name` (may be empty) | `Check.name` |
| `state` | reported state, see section 3 | `CiStatus` | `CheckState` |
| `required` | the flag as `forge::Check` carries it; the host decides which checks are required, not the reporter (`crates/forge/src/check.rs:3-5,47-48`) | absent | `Check.required` |
| `revision` | revision the item ran against | `Pipeline.revision` | absent |
| `web_url` | browser URL | `Job.web_url` (empty means none) | `Check.web_url` |

Two source facts the table makes visible and the draft keeps honest:
- `forge::Check` has no id and no revision, so it cannot be tied to a revision by itself. That is one reason a reported item cannot be treated as established (section 5): nothing ties it to the host's input closure. `ForgeChecks.target` can be `CheckTarget::Commit { id }` (`crates/forge/src/check.rs:88-108`), which would supply a revision, but `From<&Check>` sees one `Check` and cannot carry it; two forge checks on different targets are therefore indistinguishable in the type (open question VIR-O11).
- `omp-ci` reports `Pipeline` and `Job` as two levels. Decided (VIR-O3): one `ReportedCheck` per `Job`, carrying `pipeline_id`, `provider` and `revision`. Two jobs with an empty `name` in one pipeline are told apart by `id` when it is non-empty (VIR-O12), never by `name`. No pipeline row. A pipeline with zero jobs is open question VIR-O6, with a provisional default for slice 3: no row, and the pipeline's own status is not carried.

`ReportedCheck` carries no `evidence`, no `scope` and no outcome. Those belong to `CheckObservation`; a reported item has none of them, which is the point of the layer. A `ReportedCheck` for a `Job` whose pipeline has failed but whose own status is `Skipped` still reports `skipped_or_neutral`; the pipeline status is not shown on the row (open question VIR-O6 covers whether it should be).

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

**Departure from ADR 0053 C-4. Owner accepted it on 2026-12-20 (section 7).** C-4 (`docs/adr/0053-independent-verdicts.md:229-234`) says slice 1 contains a mapping table "from `CiStatus` and `CheckState` to a reported status and from there to `CheckObservation`". This draft supplies the first half (section 3) and deliberately not the second, because the second half cannot be written without inventing a scope or admitting duplicate ids (above). That is a narrowing of what C-4 asked for, not a completion of it. The owner accepted it. Per the ADR's own rule, any departure from a reviewed text still needs a new fresh-context pass over the diff, and that pass has not run, so the accepted narrowing is not yet a reviewed one.

## 5. Admission rule

1. A `ReportedCheck` is never a `CheckObservation`; this is a contract, since `CheckObservation` has public fields (rule 2). A host admission step is the only sanctioned path from one to the other, and **slice 2 builds none** (section 4).
2. A reported item cannot change a `GateVerdict` and cannot make `evaluate` return `Err`, because the type is not an input to `evaluate`. In slice 2 this holds by construction: no crate depends on `omp-reported-checks`, and the crate builds no admission step. From slice 3 it is a contract, not a check. `omp-ci` then depends on the crate, and `omp-driver` reaches `omp-ci` transitively (`cargo tree -p omp-driver`), so the dependency boundary no longer excludes it; and `CheckObservation` has public fields (`crates/driver/src/verification/policy.rs:71-81`), so a literal can be built from any value. The contract covers any value derived from `ReportedCheck`, `CiStatus` or `CheckState`, not only `ReportedCheck`. Slice 3 must add a manifest guard that `omp-driver` has no direct dependency on the crate, and a test that `omp-envd`, `omp-tools` and `omp-ci-delegated`, the direct dependents of `omp-ci` (`cargo tree -i omp-ci`), do not re-export `ReportedCheck`. The `CiStatus` and `CheckState` half of the contract has no guard until slice 4, because `omp-driver` already reaches `omp-ci` and `omp-forge` today. Slice 4, which makes the dependency direct, must replace the guards with a source test that no function in `omp-driver` converts those types into a `CheckObservation` or `CheckOutcome`. An earlier draft claimed an id filter held this; that was false (section 4, reason 2).
3. A reported item never sets `evidence` from provider bytes. An evidence digest identifies bytes, not producer trust (`policy.rs:65-70`), so a digest over provider output would let a reported success reach `Passed` through the reducer's own rules (`policy.rs:262-270`).
4. Items shown to the judge carry the label *unestablished*. The judge may weigh them; the gate may not. The carrier of the label (a wrapper type, or a rendering the judge input cannot omit) is a slice 4 decision; the label must not be optional at the judge input, and slice 4 must add a test on the judge input that a `ReportedCheck` cannot reach it without the label (a bare `ReportedCheck` serialises unlabelled).
5. A path that lets a reported result count toward a required PASS reverses Q2. It needs an owner decision recorded in ADR 0053 and a defined admission path first. This draft defines none.
6. The `green-loop` cache is never admitted. Its truth is a rebuildable cache that session rewind does not restore (`extensions/green-loop/README.md`); slice 5 is deferred, not removed. It is not in the slice 2 type at all (provisional answer to VIR-O9, section 7), so section 3 has no row for it.
7. A reported result submitted as a host-admitted result is outside what this record can detect. `EvidenceSubmission` takes a caller-supplied `outcome` and a free-text `provenance.provider` that is only checked for blank (`crates/driver/src/verification/evidence.rs:55,337`), and `evidence_observation` (`evidence.rs:595`) builds the observation from the host's own policy scope, so a CI `Success` submitted under any provider name would reach `GateVerdict::Pass` without touching `ReportedCheck`. This is a contract, as Q2 is (ADR 0053, Q2 paragraph: "a contract, not a check"). Today it is pinned by the shape of the callers: the only non-test callers of `publish_evidence` are `crates/driver/src/verification/runner.rs:570,694`, with provider `omp-native-package-checks` (`runner.rs:616-620`). A slice that adds another caller must state in its own text what makes the outcome host-established. The contract covers any `CheckOutcome` derived from a `ReportedCheck`, `CiStatus` or `CheckState`, as rule 2 does.

## 6. Slice 2 type shape and wire form

Provisional design defaults for the slice 2 author, taken from the source types the fields come from. They are proposals the owner may overturn.

**Rust shape.**
- `ReportedCheck { source: ReportedSource, provider: Option<Str>, id: Option<Str>, pipeline_id: Option<Str>, name: Str, state: ReportedState, required: Option<bool>, revision: Option<Str>, web_url: Option<Str> }`.
- `provider` is `Option<Str>`, not `Option<CiProvider>`: `CiProvider` is defined in `omp-ci` (`crates/ci/src/provider.rs:19`), and the slice 2 crate does not depend on `omp-ci`. In slice 3 the `omp-ci` adapter lives in `omp-ci`, which depends on the new crate, and converts `CiProvider` to its string form (`CiProvider.id`, `crates/ci/src/provider.rs:19-22`). (A first version of this section named `CiProvider` and would not have compiled against a crate depending on `omp-core` and `omp-forge` only; round 3 follow-up caught it.)
- Optionality follows the source: `omp_forge::Check` has no `provider`, `id`, `pipeline_id` or `revision`, so those are `Option`; `omp-ci` has no `required`, so `required` is `Option<bool>`. `web_url`: `omp-ci` uses an empty `Str` for none and `forge` uses `Option<Str>`; the adapters and the decoder normalise both to `Option<Str>` and treat an empty string as `None`; a value built directly through the public fields is not checked.
- `ReportedSource` is `ci` or `forge`. No `green_loop` variant (VIR-O9).
- `ReportedState` is the six states of section 3. The `forge::Check` adapter is a total `match` over `CheckState`, which is an exhaustive enum (`crates/forge/src/check.rs:31`), so the adapter cannot meet an unknown state; a decoder can (section 6, "Unknown `state` on decode").
- The slice 2 crate depends on `omp-core`, `omp-forge` and `serde`. The forge adapter lives in the crate, so the dependency runs from the crate to `omp-forge`, and `omp-forge` cannot also depend on it. `omp-ci` depends on the crate from slice 3 (its adapter lives in `omp-ci`) and `omp-driver` from slice 4 (judge wiring); nothing in the driver uses the crate before then. This departs from the literal text of owner answer VIR-O1 (a crate all three depend on): `omp-ci` and `omp-driver` depend on the crate, and the forge adapter is inside it. The owner accepted that slice 2 scope on 2026-12-20 (ADR 0053, owner waiver section; relayed by the agent, not quoted), so the departure is labelled as the C-4 narrowing is, and the owner may overturn it.

**Wire form.** Slice 2 derives `Serialize` and `Deserialize` and decodes one item at a time (`crates/reported-checks/src/lib.rs:70,181-193`); it has no batch decoder and no journalled form. The wire form is: serde, snake_case field and variant names (`ReportedState` has its own vocabulary: `Cancelled` is `cancelled` here and `CiStatus::Canceled` is `canceled`, so a decoder of provider words must not assume the names are equal; `serde(rename_all = "snake_case")`), absent optional fields omitted on write and accepted on read (`serde(default)`), and **`deny_unknown_fields`**, the convention of the neighbouring verification records (`crates/driver/src/verification/evidence.rs:52`). Unknown-field rejection means adding a field is a breaking change, which is acceptable because version is carried by payload name (VIR-O4).

**Unknown `state` on decode.** The rule that one provider adding a variant must reject the single item and not the batch belongs to the first slice that decodes a batch. Slice 2 already rejects an unknown state on a single item (`lib.rs:187-193`). Until a batch decoder exists, no code may decode more than one `ReportedCheck` in a single call (a `Vec`, a slice, or a stream): one unknown state, unknown source or unknown field would fail the whole batch, which is the case this rule forbids. This is a contract: `ReportedCheck: Deserialize` is public, so nothing but review stops it; slice 3 adds a test that no non-test code decodes more than one `ReportedCheck` in a call. The first slice that decodes a batch must define the batch decoder and its error type.
**Slice 3 adapter (provisional, round 4).** `provider`, `pipeline_id` and `revision` live on `Pipeline`, not on `Job` (`crates/ci/src/run.rs:88-132`), so the adapter is a function over `&Pipeline` that yields one `ReportedCheck` per `Job` (VIR-O3), and it lives in `omp-ci`. `provider` is `CiProvider.id`. It returns an iterator of `ReportedCheck`; its name and visibility are the slice 3 author's. The pipeline's own `name`, `status` and `web_url` are not carried. Because `omp-ci` then depends on a crate that depends on `omp-forge`, builds with the `cap-ci` feature also compile `omp-forge` (round 5, `crates/tools/Cargo.toml`, `crates/envd/Cargo.toml`); default: an unconditional dependency, accepting that `cap-ci` builds compile `omp-forge`; slice 3 adds an `omp-ci` feature only if it measures a cost. The `CiStatus` conversion is a total `match` with no `_` arm, as the forge adapter is, so a new `CiStatus` variant fails to compile. The type does not forbid `id: None` on a `ci` item or `provider: Some("")` (`lib.rs:73-100`); the default for an empty identity is open question VIR-O12.

## 7. Owner answers and provisional answers

Decided by the owner on 2026-12-20 (answers to this draft's VIR-O1 to VIR-O3):
- **VIR-O1 (placement): a new small crate** that `omp-ci`, `omp-forge` and `omp-driver` all depend on. `ci` and `forge` stay free of a driver dependency, and the neutral type sits below the driver types, as Q1 requires. Round 4 note, not an owner decision: section 6 states the dependency direction as built.
- **VIR-O2 (reported failure): stays `Inconclusive` and non-blocking.** Q2 applied literally. Section 3's `reported_failure` row stands.
- **VIR-O3 (omp-ci rows): one row per `Job` only.** Each `Job` row carries `pipeline_id`, `provider` and `revision`.
- **Crate name: `omp-reported-checks`** (`crates/reported-checks`), decided by the owner on 2026-12-20. It replaces the provisional choice below, which had split the reviewers against `omp-check`.
- **C-4 narrowing accepted** by the owner on 2026-12-20: slice 1 supplies the mapping from `CiStatus` and `CheckState` to a reported status (section 3) and does not supply the mapping from there to `CheckObservation`; slice 2 builds no admission step. This is the owner ruling the departure note in section 4 asked for.

**Provisional answers, 2026-12-20.** The owner delegated VIR-O4, VIR-O7, VIR-O8 and the crate name to a structured review. Three reviewers read this draft and the source (`egm-implementation-readiness`, `egm-zoom-out`, `egm-design`); the `egm-design` report was cut off in transit and is NOT counted below. All three run on the same model family, so their blind spots are likely correlated. The owner may overturn any of these; build so the work survives a different answer.
- **Crate name (provisional, superseded by the owner decision above): `omp-reported-checks`** (`crates/reported-checks`). It matched the `ReportedCheck` type and does not claim authority, which `verification`, `verify` and `verdict` would. The implementation-readiness reviewer preferred `omp-check` and noted it fits the short-noun style; the zoom-out reviewer argued it is easily confused with `forge::Check`. Chosen: `omp-reported-checks`. The stub `crates/verification` (`omp-verification`, 140 lines, no dependents found when written; the crate is gone at HEAD, so the cited lines match only the earlier commit `d9a9d5105b`) is a conflicting definition, not an unrelated one: it declares `pub struct VerificationIR` and its `finalize` sets `verified` from `checks.values().all(..)`, which is `true` for zero checks (`crates/verification/src/lib.rs:13-18,34-36`). It was deleted in slice 2, not renamed. `Cargo.lock` lists `omp-verification`, so the lockfile changes with it.
- **VIR-O8 (join): do not build one in slice 2.** A missing observation is already `Inconclusive(MissingResult)` (`crates/driver/src/verification/policy.rs:256-258`), and every admitted reported item is `Inconclusive` too, so admission never changes a `GateVerdict`. The join is the only place a reported item can do harm: a wrong name-to-id match yields `UnknownObservation` or `DuplicateObservation`, and either aborts the whole evaluation (`policy.rs:225-230`). Judge-only display needs no join. If admission is ever built, it belongs in `omp-driver`, not in the new crate, which sits below the driver types and cannot name `CheckObservation`. If a later slice does build one, the default is exact id match only.
- **VIR-O7 (scope): do not put `scope` on `ReportedCheck`, and build no admission in slice 2.** `scope` exists only to construct a `CheckObservation`. The round 2 adversarial review showed an admission step cannot be built without inventing a scope (section 4). Keep `revision` as the provider reported it, except that the slice 3 adapter turns an empty one into `None` (VIR-O12).
- **VIR-O4 (version): no in-struct version field.** If the type is ever journaled, version it by payload name like `adw.phase.settle@1` (`crates/journal/src/runlog.rs`). Slice 2 journals nothing, so nothing is durable yet. Unknown *fields* follow the neighbouring records and use `deny_unknown_fields` (`crates/driver/src/verification/evidence.rs:52`), so adding a field is a breaking change carried by the payload name (section 6). Unknown `state` values are a decoder concern for the first slice that decodes a batch (section 6).

Dissent worth keeping: the 2026-12-19 zoom-out report recommends deleting `VerificationIR` slices 1 to 5 and C-4 from ADR 0053, because every reported item is `Inconclusive` and its only consumer, the D4 judge, is unbuilt. The owner's VIR-O1 answer chose a crate anyway, so this draft proceeds, but that argument has not been answered, only overruled.

Further provisional answers, from the round 3 reviews (2026-12-20), same standing as the others above:
- **VIR-O9 (green-loop in the type): not in slice 2.** Slice 5 is deferred, and the cache is never admitted. Leave the `green_loop` source variant out and add it with slice 5 if the owner wants it.
- **VIR-O5 (`required`): the type carries `required: Option<bool>` as `forge::Check` carries it (the host sets it), and nothing in slice 2 reads it.** Only the policy's own `CheckRequirement.required` ever counts toward a verdict. Whether the judge is shown the reported flag is a slice 4 question.
- **Unknown-field rule: `deny_unknown_fields`** (section 6).

Still open:
- **VIR-O6. A pipeline with no jobs** yields no row under job-only rows. It blocked slice 3 until defaulted. Provisional default (round 4): no row, and the pipeline's own status is not carried, so a failed pipeline with zero jobs never reaches the judge. The pipeline's status is dropped for every pipeline (`crates/ci/src/run.rs:118-133`), so a failed pipeline whose jobs all report success reaches the judge as all `reported_success`. The gate takes no reported input (Q2), so it is unaffected; slice 4 decides a per-pipeline carrier. Acceptable, or emit one row? It also covers whether the pipeline's own status is shown on a job row.
- **VIR-O10. `cancelled` mapping.** `Cancelled` versus `EffectsUnknown` for a cancelled CI job. Concerns admission, which slice 2 does not build, so it does not block slice 2.
- **VIR-O11. Forge target.** `ForgeChecks.target` (a change request or a commit) is not carried, so forge items on different targets are indistinguishable (section 2). Carry it, or state that a batch is one target?
- **VIR-O12. Empty identity on a `ci` item.** The type allows `id: None` and `provider: Some("")`. Provisional default (round 5): an empty `Job.id`, `Pipeline.id`, `CiProvider.id` or `Pipeline.revision` becomes `None` in the slice 3 adapter only, and the adapter does not reject the pipeline. The decoder normalises only `web_url` (`lib.rs:104`), so a decoded `"id":""` stays `Some("")` and is unequal to the adapter's `None`; slice 3 may add the same normalisation on decode if it needs the round trip to agree. Consequence: two jobs with an empty id in one pipeline cannot be told apart by id, and the claim in section 2 that jobs are told apart by `id` holds only for non-empty ids; every item is non-gating (Q2), so the cost is display ambiguity. An empty `Pipeline.id` gives `pipeline_id: None` on every job of that pipeline, so the jobs of two such pipelines merge into one unkeyed list, a `RunRef` cannot be rebuilt (section 2), and the per-pipeline carrier of VIR-O6 would have no key; the gate is unaffected, the judge's weighing is not. Reject at the adapter instead, or in the type?

## 8. Verification plan for slice 1 (doc-only)

- Every row in sections 2 to 4 is checkable against the cited source line; the readiness review should spot-check each source cell.
- Fresh-context readiness review per the ADR 0053 Implementation gate (multi-viewpoint pass, then fresh-context reviewers), before slices 3 to 5 (slice 2 was built under the owner waiver).
- No code, no test, no change to S1 to S4 types.

## 9. Limits of this draft

- Source was read on the working tree; types and line numbers can have moved since the ADR text was written. The adversarial reviewer could not see the staged `REVIEW_BRIEF.md` and inferred its task from the prompt; its findings were checked against `policy.rs` by the author before being applied.
- The table in section 3 is the author's proposal, not an owner decision. Only Q1, Q2 and the C-4 baseline are decided.
- A bounded three-reviewer pass ran on 2026-12-20 (source fidelity, adversarial, implementation readiness), all by `claude-haiku-5-5`. It is not the ADR's full readiness review, and none of the reviewers is labelled independent. Its findings are folded into sections 3, 5 and 6 and questions VIR-O7 to VIR-O10. A round 3 pass (`egm-comprehension` on `anthropic/claude-sonnet-5-5`, `egm-implementation-readiness` on `anthropic/claude-opus-5-5`) and a round 4 pass (ROUND4.md) followed; served identities were not observed by the host, so none is labelled independent. The round 6 fixes (defaults, cites, wording) were not re-read by any reviewer; ROUND6.md states the gate status.
- Not read: `crates/review`, the judge's actual input code, and the `green-loop` source beyond its README.
