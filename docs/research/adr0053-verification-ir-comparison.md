# ADR 0053 VerificationIR: options comparison

Scope: what ADR 0053 means by `VerificationIR`, and the options for how it relates to the verification types that already exist. Research only. This note changes no ADR text, no `STATUS.md` row, and no code. ADR 0053 stays `proposed`.
omp2 pin: `origin/omp2@9d0de5374a` (fetched 2026-12-10). Branch `docs/adr0053-verification-ir`, worktree `/private/tmp/omp-adr0053-verification-ir`.
Upstream pin: none.

Paths are repo-relative and cite the pinned tree. Claims that rest on a missing grep hit, or on code that was read but not run, are marked **UNVERIFIED**.

## 1. Study

ADR 0053 makes acceptance depend on evidence read by an independent judge (D1, D4: `docs/adr/0053-independent-verdicts.md:18-27`). Its `VerificationIR` section says what the owner decided and what is still open (`docs/adr/0053-independent-verdicts.md:70-81`):

- On 2026-12-03 the owner accepted option C of `docs/research/oq-17-ir-comparison.md`. `VerificationIR` becomes a real type, and ADR 0053 is where it is defined (`docs/adr/0053-independent-verdicts.md:72`).
- It is not `CodeQueryResult`. That type describes code relations, not test or CI results (`docs/adr/0053-independent-verdicts.md:72`; `docs/adr/0079-shared-code-index-and-query-result.md:24`).
- It must unify three sources that share no shape today: `omp-ci` `Pipeline`/`Job`, `forge::Check`, and the `green-loop` cache (`docs/adr/0053-independent-verdicts.md:74-77`). The judge is its consumer.
- **Open:** the driver already has its own types for required-check results and retained evidence (`CheckOutcome`, `CheckDisposition`, `GateVerdict`, `EvidenceRecord`). "Whether `VerificationIR` sits above those or replaces them is not decided here" (`docs/adr/0053-independent-verdicts.md:79`).
- No field list, wire form, or slices exist. The S1 to S4 slices under Status are the native-check slices, not `VerificationIR` slices (`docs/adr/0053-independent-verdicts.md:81`).

Where the owner's wording comes from: the owner's sketch separates review from verification ("un test puede pasar y un humano todavia decir...", `docs/parked/2026-10-06-p14-p16-architecture-notes.md:1188-1196`). It draws `VerificationIR` as compile, tests, proof and runtime evidence (`...:1215-1218`), feeding the same decision as `ReviewIR` (`...:1213-1230`). The comparison note recommends a real type for it because three sources have "no common shape" (`docs/research/oq-17-ir-comparison.md:30`).

The open item is tracked in `docs/adr/TASKS.md:252`, `docs/adr/STATUS.md:80`, and as closeout item D16 / 0053-G4 (`docs/research/adr-partials-closeout-plan.md:124,328`). D16 is classed doc-only: a field list and its relation to the driver types.

## 2. Inventory

| Source | Shape | Carries `required`? | Retained evidence? | Cite |
| --- | --- | --- | --- | --- |
| `omp-ci` `Pipeline`/`Job` | `CiStatus`: Queued, Running, Success, Failure, Canceled, Skipped, Manual. `Job`: id, name, status, web_url. `Pipeline`: provider, id, name, status, web_url, revision, jobs. | no | no (URL only) | `crates/ci/src/status.rs:29`; `crates/ci/src/run.rs:88,118`; size caps `run.rs:99,135` |
| `forge::Check` | `CheckState`: Pending, Success, Failure, Error, Neutral. `Check`: name, state, required, web_url. Only `Success` satisfies a required check. | yes | no (URL only) | `crates/forge/src/check.rs:31,51,58`; size cap `check.rs:69` |
| `green-loop` | A rebuildable cache under `omp.state_dir()/green-loop/`. Session rewind does not restore it. Its truth is a cache, not a record. | n/a | no | `extensions/green-loop/README.md:17-20` |
| Driver native checks | `CheckOutcome` (Passed, Failed, Inconclusive(reason)); `CheckObservation` (id, scope, optional evidence hash, outcome); `CheckDisposition`; `CheckAssessment`; `GateVerdict` (Pass, Fail, Inconclusive); `GateAssessment`; `VerificationPolicy` with `evaluate`. | yes (`CheckRequirement`, `CheckAssessment.required`) | yes | `crates/driver/src/verification/policy.rs:24,56,72,85,102,113,124,168,219` |
| Driver retained evidence | `EvidenceRecord` (scope, check, configuration, applicability, provenance, outcome, snapshot, manifest, artifacts, closure); `EvidenceProvenance`; `EvidencePublication` (journal entry plus receipt digest). | n/a | yes, in the session CAS | `crates/driver/src/verification/evidence.rs:53,117,144` |

What the existing driver types promise, and what the other three sources cannot give:

- The reducer "does not inspect those bytes or verify a tool's coverage. Adapters must emit `Inconclusive` when provenance, integrity or completion cannot be established" (`crates/driver/src/verification/policy.rs:67-70`). `InconclusiveReason` already names `MissingEvidence`, `NotRun`, `Cancelled`, `Incomplete` and a host-provenance failure (`policy.rs:33-48`).
- A passing `CheckOutcome` is host-established. `ci` and `forge` results are provider-reported and carry no content hash, so they cannot be `Passed` under those rules without a host admission step.
- `CheckOutcome` has no "still running" or "skipped" state. `CiStatus` and `CheckState` have both (`status.rs:29-44`; `check.rs:31-41`).

The consumer today:

- `judge_with_verification` takes `&[CheckObservation]` and `Option<&VerificationPolicy>`, so the only gate input it knows is the driver's (`crates/driver/src/adw/production.rs:974-980`; call site `:742-748`). Review phases keep the first-word parse (`:981-984`).
- The driver has no dependency on `omp-ci` or `omp-forge`: no match in `crates/driver/Cargo.toml`, and no `omp_ci`/`omp_forge`/`CiStatus`/`CheckState` reference under `crates/driver` (`git grep`, 2026-12-10). **UNVERIFIED** beyond that grep: an adapter living in another crate was not searched for.
- The private `Verdict` struct is `#[allow(dead_code)]` and has `decision`, `feedback`, `independent` only (`production.rs:954-964`). ADR 0053 D4 asks for a `criteria` list too (`docs/adr/0053-independent-verdicts.md:27`).

Shape constraints on the CI and forge types: `Job`, `Pipeline` and `Check` have compile-time size caps (`run.rs:99,135`; `check.rs:69`), and `crates/envd/src/forge_adapter/` and the GitHub and GitLab extensions map onto `CiStatus`/`CheckState` (`extensions/github/src/omp_github/ci_mapping.py`, `extensions/gitlab/src/omp_gitlab/ci_mapping.py`). Whether their wire form is a public contract was not checked: **UNVERIFIED**.

## 3. Class

**d.** The owner already chose a real type (class c/d decision in `oq-17-ir-comparison.md:22-33`), and there is no upstream capability to port. What is open is a shape that fits omp2's existing S1 to S3 types, which ADR 0053 itself lists as implemented (`docs/adr/0053-independent-verdicts.md:102-116`).

## 4. Research

### Criteria

| Id | Criterion | Why it applies |
| --- | --- | --- |
| K1 | One result shape for the judge across native, CI and forge sources | The stated purpose (`0053:72-77`) |
| K2 | Keeps the trust line: a provider-reported result never counts as a host-established PASS without admission | `policy.rs:67-70`; `evidence.rs` retention rules |
| K3 | Leaves shipped S1 to S4 and their tests alone | `0053:102-124`; tests in `crates/driver/tests/it/verification_*.rs` |
| K4 | Additive-only for existing types and wire shapes | Repo constraint for research slices; size caps and extension mappings above |
| K5 | Treats the `green-loop` cache as a cache, not a record | `green-loop/README.md:17-20` |
| K6 | Keeps review apart from verification | `docs/adr/0082-review-session-and-findings.md:63,75` |
| K7 | Cuts into one-PR slices, first slice doc-only | Closeout item D16 (`adr-partials-closeout-plan.md:124`) |

### Options

| Option | What it is | Pros | Cons |
| --- | --- | --- | --- |
| **0. No new type** | OQ-17 option A: keep three ad hoc shapes. | Zero change. | Owner excluded it on 2026-12-03 (`0053:72`). Listed as the baseline only. |
| **A. Above** | `VerificationIR` is a read projection over all four sources, driver types included. The judge reads only it. | One input for the judge. No change to existing types. | A fourth shape. Must carry a reported/established marker or it blurs the trust line. Judge gets no benefit until every adapter exists. |
| **B. Beneath** | `VerificationIR` is the provider-neutral *reported* result: id, required, state, source, locator, optional evidence reference. `ci`, `forge` and `green-loop` adapters emit it. A host admission step maps an item to a `CheckObservation`, `Inconclusive` unless admitted. Driver types stay the *established* half and the only gate input. | Matches the reducer's own adapter rule. No change to S1 to S4. Uses `forge::Check`, which already has `required`, as the first adapter. Reported-vs-established stays visible. | The judge sees two inputs (gate assessment plus reported context). Needs an admission rule for what a provider result may become. |
| **C. Replace** | `VerificationIR` supersedes `CheckOutcome`, `CheckDisposition`, `GateVerdict` and `EvidenceRecord`; the reducer moves onto it. | One vocabulary. | Rewrites shipped, tested S1 to S4. One type must hold both host-established and provider-reported results. Not additive. Largest slice. |

### Comparison

`+` meets, `~` partly, `-` does not.

| Criterion | 0 | A | B | C |
| --- | --- | --- | --- | --- |
| K1 one judge shape | - | + | ~ | + |
| K2 trust line | + (nothing crosses) | ~ | + | - |
| K3 S1 to S4 untouched | + | + | + | - |
| K4 additive-only | + | + | + | - |
| K5 cache is a cache | - | ~ | ~ | ~ |
| K6 review apart | + | + | + | + |
| K7 slice size | + | ~ | + | - |

**Chosen (recommendation, not an acceptance): B, "beneath".** The driver types are the established half of the picture, and the reducer states that anything it cannot establish must be `Inconclusive` (`policy.rs:67-70`). `ci` and `forge` results are reported, not established, so they need their own shape and an explicit admission step. A and C both put the two halves in one type. C also breaks K3 and K4. A is the fallback if the owner wants the judge to have one input only.

The ADR's own framing ("above or replaces", `0053:79`) leaves out B. That is the main reason this note is a question for the owner and not a settled answer.

Sketch of slices, detail deferred to `omp-slice-plan`:

1. Doc-only: field list, mapping table from `CiStatus`/`CheckState`/`CheckObservation`, and the admission rule (closeout D16).
2. Type plus the `forge::Check` adapter.
3. `omp-ci` adapter.
4. Judge input wiring.
5. `green-loop`, only if the owner wants cache results reported at all.

## 5. Next

- ADR: no new number. The owner's answers amend the `VerificationIR` section of ADR 0053. This note does not change its status.
- Owner questions, also in the PR body:
  - **Q1.** Does `VerificationIR` sit above the driver types, beneath them (the reported shape that feeds driver admission), or replace them? Recommendation: beneath.
  - **Q2.** May a provider-reported CI or forge result ever count toward a required PASS in the driver, or only inform the judge? Today the answer is the second (`policy.rs:67-70`). A yes changes the recommendation, because B would then need a defined admission path.

## Observations outside this scope (not fixed here)

- `docs/adr/0053-independent-verdicts.md:105` cites `crates/driver/tests/verification_policy.rs`. The file is `crates/driver/tests/it/verification_policy.rs`.
- `docs/adr/STATUS.md:80` says the `Verdict` struct's `independent` field is persisted in journal settle entries. That is true of the field's path: `PhaseResult.independent` (`crates/driver/src/adw/mod.rs:47`) is written into `PhaseSettle` (`crates/driver/src/adw/mod.rs:466`). But on every judge path in `crates/driver/src/adw/production.rs`, `PhaseResult.independent` is `None` (`:995`, `:1008`, `:1025`, `:1041`, `:1053`), and the private `Verdict` struct it mentions is `#[allow(dead_code)]` (`:954`). A search of `crates/driver` for `independent: Some(` and `independent = true` found no setter (`git grep`, pin `9d0de5374a`). So ADR 0053 D2 (independence computed by OMP) is not computed on this path today. **Searched:** `crates/driver` only; other crates were not searched.

## Limits

- Read at the pin. No build or test run; the note is doc-only.
- The structured two-pass review that `AGENTS.md` describes for owner questions (several viewpoints, then fresh-context reviewers) was not run. The recommendation is the author's, not a reviewed verdict.
- `oq-17-ir-comparison.md` is in Spanish. Its content is paraphrased here.
- No subagents were used. Direct reads answered every question.
