# 0053. Acceptance is decided from evidence by an independent verdict

Status: accepted by the owner on 2026-12-14 (OD-1), with conditions: effective once the EGM readiness review below was recorded (OD-4); council decisions C-1 to C-5 apply; implementation is limited to "Implementation gate".
Date: 2026-11-12
Area: runtime

## Context

- OMP1 has independent review (owner, 2026-11-12). In upstream can1357/oh-my-pi it is a bundled `/review` command (`packages/coding-agent/src/extensibility/custom-commands/bundled/review/`: it resolves a PR, MR or local diff into a review target and builds the prompt) that runs the reviewer agent, whose structured result is the shape OMP2's `reviewer` agent already returns: `overall_correctness`, `explanation`, `confidence` and a list of findings with priority, confidence, file path and lines. OMP1's advisor is a separate module (`packages/coding-agent/src/advisor/`) of which OMP2's Director is the port. Only the file listing and the command entry point were read, not the review prompts. OMP2 has two pieces and no joined path: the Advisor Director and ADW's `Review` phase kind. (Checked 2026-12-14 against `docs/research/adr0053-o8-omp-v1-research.md:60`: in OMP1 that shape has no consumer except UI rows, and the bundled reviewer does not request structured output.)
- The Advisor Director (`crates/agent/src/directors/advisor.rs`) pairs the session with the `@advisor` role model, reads the primary transcript as incremental session updates and speaks only through the `advise` tool, at candidate yields and optionally mid-turn. Its notes are advice (`nit`, `concern`, `blocker`); it accepts or rejects nothing. It exists inside one session, not inside an ADW run.
- ADW's `Review` phase is "a model turn that judges another phase's output" (`crates/adw/src/workflow.rs`, `PhaseKind`). Its verdict is the first word of the answer: `ACCEPT`, else a rejection carrying the text (`crates/driver/src/adw/production.rs`, `judge`).
- That review is not independent. Every model phase, including review, uses one selector (`model_phase_selector`: explicit `--model`, then `ai_model`, then `@smol`), so the reviewer is the producer's model. There is no judge role in the catalog's role selectors, and the reviewer is not required to see less than the producer saw. Since then (checked at 3f490154ea): the catalog has a `judge` role (`crates/catalog/src/selection.rs:177`) that falls back to `@slow` when unset (`:465`, test `:1228-1243`), and a `Review` phase runs on `@judge` unless an explicit `--model` is given (`crates/driver/src/adw/production.rs:341-353`). Nothing compares the judge's route with the producer's.
- A producing model phase (`Agent`) is accepted on any answer: `judge` returns `accepted: true` for every model phase except `Review`. `Code` phases are decided by exit status. So a completion claim is the acceptance condition for every `Agent` phase, and a failed required check cannot override it unless a `Code` phase happens to run that check. Since then: producing Prompt phases settle through `judge_with_verification` (`production.rs:735-757`, `983-1062`), which rejects a phase with no passing gate unless it declares `accept_on_claim` (O1, shipped). The `judge` branch that accepts every non-`Review` phase (`:904-912`) is not reached by a production path; `judge_delegated` (`:936-947`) is called only from tests.
- The Elephant-Goldfish Model (EGM, github.com/google/elephant-goldfish-model) is a published pattern for this: an Elephant holds context and drafts; Goldfish reviewers run in a fresh context with no conversation history, each with one persona, and a synthesizer merges their reports. EGM's own rule is that "a review in the same context is not a Goldfish review". Its personas (zoom-out, comprehension, design critic, implementation readiness) are prompt files; running them took one reviewer subagent each in this session. Evidence of use is in "Evidence from using EGM on the owner questions", below.

## Decision

**D1. Three roles with different authority.**
- **Gate** (deterministic): CI checks, tests, linters and any other required command. A failed required check rejects the phase. No model can overrule it.
- **Judge** (independent model verdict): reads the evidence and decides `Accept`, `Reject(feedback)` or `NeedsHuman`. Its `Accept` counts only when every gate passed.
- **Advisor** (existing): advice only. It never accepts, rejects or blocks a phase. A `blocker` note may raise a `NeedsHuman` request but is not a verdict.

**D2. Independence is a property OMP checks.** A judge runs in a fresh context that contains the assignment, the acceptance criteria, the artifacts (diff, test and check output, CI run ids) and nothing of the producer's conversation. It runs on a model route different from the producer's when one is configured, and with read-only authority (it can read the workspace and the results of the declared gates, which the host runs; it runs no process and cannot write; C-5). When the configuration cannot supply a different route, the verdict is recorded as `independent: false` rather than hidden. (Partly implemented: an `independent: Option<bool>` field exists in the journal settle entry and the ADW phase result (`crates/journal/src/runlog.rs:174-177`, `crates/driver/src/adw/mod.rs:46-48`); every path sets it to `None` and nothing computes it. C-1 defines the computation.)

**D3. A new `@judge` role.** The catalog gains a `judge` role selector beside `advisor`, `smol`, `slow` and the rest. An unset `@judge` falls back to the `@slow` role. Independence is to be computed, not assumed: the verdict records `independent: true` only when the resolved route differs from the producer's route and the identity rule in O2a, as defined by council decision C-1, is met, otherwise `independent: false`. Not yet computed on `origin/omp2` (see O2c). `@judge` here selects the acceptance judge; it is not OMP1's `judge` role, which selects a calibrated decision model for typed answers (`docs/research/adr0053-o8-omp-v1-research.md:64`).

**D4. A structured verdict replaces the first-word parse.** The judge returns `Verdict { decision, feedback, criteria: [{id, met, evidence}] }`. An unparseable answer stays a rejection ("a reviewer that did not say ACCEPT has not accepted", kept from `judge`). The criteria list ties each acceptance criterion to the evidence for it.

**D5. A phase declares acceptance.** A phase can list acceptance criteria and required gates. A producing phase that declares none is accepted on its completion claim only when the workflow says so explicitly (`accept_on_claim`); otherwise it is `Unverified` and cannot satisfy a dependent phase that requires verified input. This is a behavior change; the owner ratified it as shipped on 2026-12-10 (O1, Open questions).

**D6. Executors report evidence, never verdicts.** An `EvidenceBundle` holds gate results, diff and artifact digests and the executor's own claim. ADW alone decides acceptance from it (ADR 0052 D4). The judge's identity, model route, context digest and the evidence digest are written into the `adw.phase.settle` entry (ADR 0051 D3), so provenance answers who accepted which work on what evidence.

**D7. The EGM pattern is a first-party review recipe, not core.** A review-loop recipe ships as a workflow extension: parallel fresh-context reviewers (zoom-out, comprehension, critic, readiness), a synthesizer, and the gate-first rule above. Core owns the role, the verdict contract and the independence checks; the personas and the loop are data an extension supplies, and a user may replace them.

**D8. Judges do not judge themselves.** The executor that produced a phase is excluded from judging it, and a judge cannot be the assigned executor of a dependency of the work it judges. The producing executor never judges its own phase. A judge on the producer's model route is allowed where D2 records it (no different route available); owner answer OD-3 governs that case: its verdict is never `independent`, it counts and is recorded, and a phase that declares `require_independent` rejects it.

## Consequences

- Acceptance becomes inspectable: criteria, evidence and the verdict's independence are on record.
- Cost rises: a judge turn per verified phase. D5 lets cheap phases stay claim-accepted by explicit choice.
- A workflow author must declare criteria for anything that matters. That is deliberate.

## Open questions for the owner

O1 to O3 were answered by the owner on 2026-12-10. The questions are kept as asked; each answer follows it. The sources are [`docs/research/adr0053-o8-omp-v1-research.md`](../research/adr0053-o8-omp-v1-research.md) (O1 to O3) and [`docs/research/adr0053-verification-ir-comparison.md`](../research/adr0053-verification-ir-comparison.md) (VerificationIR Q1, Q2). This record stayed `proposed` until owner answer OD-1 and the readiness review recorded below. Under the owner ruling of 2026-12-14 (`docs/adr/TASKS.md`, decision matrix), the council (EGM) decides owner-gated items; its decisions are in "Council decisions 2026-12-14".

- **O1.** D5 default: unverified-by-default (recommended) or keep claim-acceptance by default and opt in to verification? The recommended default changes today's behavior.
  - **Owner decision 2026-12-10: ratify unverified-by-default as shipped** (option A of section 1 of the O8 research note). A phase with no acceptance criteria is rejected unless the gate passes or the workflow says `accept_on_claim`. The research note records that ADW prompt phases already behave this way and that `accept_on_claim` defaults to false, so this ratifies the runtime and changes no code. The Context and Status in omp lines of this record that say producing Agent phases are accepted on their completion claim predate that behaviour; correcting them is a separate follow-up and is not part of this decision.
  - **Answered 2026-12-12 (owner), O1 option B:** the workflow author declares `accept_on_claim` AND a named authorized owner approves it, bound to the workflow revision and scope. It must not waive mandatory verification or security gates. Not yet enforced: no code checks the approver today (`crates/driver/src/adw/definition.rs:40`, `crates/driver/src/adw/production.rs:1033-1035`).
- **O2.** Is a model on the same provider but a different model "independent"? Recommendation: independent means a different model; a different provider is better and is recorded, not required.
  - **Owner decision 2026-12-10: accept as written.** Independent means a different model; a different provider is better and is recorded, not required.
  - **Answered 2026-12-12 (owner), O2a (identity rule):** determine model diversity from canonical resolved model identities; normalize only documented gateway aliases; do not strip arbitrary prefixes; different ids alone do not prove independent review; record reviewer execution and context provenance; unresolved identity is unknown.
  - **Answered 2026-12-12 (owner), O2b (`independent: false` Accept):** answer C. An Accept with `independent: false` counts only when every mandatory gate passed AND the selected policy explicitly permits non-independent review. It can never satisfy a requirement for an independent verdict. Until enforcement exists, keep the current rejection.
  - **Answered 2026-12-12 (owner), O2c (explicit `--model`):** answer A. An explicit `--model` flag does not establish independence. Compute independence from resolved execution provenance and policy; do not claim independence while that computation is unavailable.
- **O3.** EGM as a dependency: install the plugin as an expert for design questions (owner-authorized), but ship the review loop as OMP's own recipe so core never depends on it.
  - **Owner decision 2026-12-10: accept as written.** EGM is a development expert aid. The shipped review loop is OMP's own recipe (D7). Core and runtime never depend on EGM.
  - **Answered 2026-12-12 (owner), O3a:** write original OMP personas. Do not copy or closely paraphrase EGM persona text. Preserve existing notices for previously vendored EGM material; the existing notices (`.claude/skills/NOTICE`, `.claude/skills/EGM-PROVENANCE.md`) are not changed by this answer.
  - **Answered 2026-12-12 (owner), O3b:** answer C. A recorded second review pass is required, without requiring a particular optional tool. The fresh-context pass is REQUIRED; the named tool (the Elephant-Goldfish Model) is an example only. Record reviewer identity, source revision, findings and disposition. A repeated pass by the same model must not be labelled independent. The multi-viewpoint pass is not changed by this answer.
  - **Reconciliation with AGENTS.md (pending the owner's approval of the AGENTS.md edit; no review-requirement code exists until then):** the "Structured review" bullet of `AGENTS.md` (around lines 847-856 on `origin/omp2`) says "(for example the Elephant-Goldfish Model, when installed)". Proposed wording, NOT applied here: replace that parenthetical with "(for example the Elephant-Goldfish Model; any reviewer that meets the provenance rule below satisfies it)", and add: "Record for each pass: reviewer identity, the source revision reviewed, findings, and disposition. A repeated pass by the same model is not labelled independent." `AGENTS.md` has the owner's uncommitted edit in the main checkout, so the owner applies this.

## Provisional answers

These answers were provisional when recorded on 2026-12-12. Owner answer OD-4 (2026-12-14) confirmed them, so they are no longer provisional. The `AGENTS.md` wording still takes effect only when the owner applies it: at `omp2` `32fbe1ee84`, `AGENTS.md:850-852` still reads "when installed".

- **O3b, review requirement.** The fresh-context review pass is required, and the Elephant-Goldfish Model is an example of a reviewer, not a requirement. The multi-viewpoint pass is unchanged. Reason: the current `AGENTS.md` wording ("when installed") lets the pass be skipped silently.
- **Reconciliation wording for `AGENTS.md`.** Replace "(for example the Elephant-Goldfish Model, when installed)" with "(for example the Elephant-Goldfish Model; any reviewer that meets the provenance rule below satisfies it)", and add "Record for each pass: reviewer identity, the source revision reviewed, findings, and disposition. A repeated pass by the same model is not labelled independent." It takes effect in `AGENTS.md` only after the owner applies the edit in their own checkout. Until then no review-requirement code exists and the current `AGENTS.md` text stands.
- **Six-thinking-hats review (2026-12-12): adopt, with three changes.**
  1. Define the provenance rule inline in `AGENTS.md` instead of pointing at "the rule below".
  2. State that fresh context means no conversation history.
  3. When no fresh-context reviewer is available, stop and ask the owner rather than skip the pass.

## Related upstream request: decision models as judges (can1357/oh-my-pi issue 18621)

Owner-supplied 2026-11-12; the issue was read, the linked Artificial Analysis Decision Index page and the open provider PRs were not. The issue asks OMP1 for native adapters for "decision" models that return calibrated probabilities (Artificial Analysis Decision Index v2, November 2026) instead of free chat text, and says a chat fallback strips those probabilities. A maintainer triaged it as an enhancement, noted some models are already native on upstream main (OpenAI Decisions API and Cloudflare decision models, per the upstream changelog), and said each provider needs its own pull request, so the bundled issue was closed as wontfix. Relevance here: the judge role (D3) and `Verdict` (D4) should not assume a chat model. A judge route may be a decision model whose answer is a calibrated choice, boolean or score, so `Verdict` should be able to carry a probability and a confidence next to the decision. The session tooling already exposes calibrated answers (`judge` with choice, bool and score types), which is a precedent for the shape. This is a design input for D4 and for the ADR 0052 router, not a commitment; each vendor adapter is its own extension and its own pull request, as the maintainer asked.

## Evidence from using EGM on the owner questions

On 2026-11-12 four owner decisions (the `agent_settled` hook revision, the `omp-exec-ssh` closure measure, ACP Q18, ADR 0040 gap follow-ups) were put to three fresh-context reviewers running EGM persona files: zoom-out, comprehension and design critic. The author had recommended Q1 option A, Q2 A plus C, Q3 accept with conditions and Q4 accept Gaps 1, 3 and 4. What the reviews changed:

- Q1: the critic found the premise "no wire change" is false: Python subscribers already put revision 2 on the wire and envd refuses a mismatched event revision (`crates/envd/src/tools/hooks.rs:942-950`, checked by the author). It further claims a Python `agent_settled` hook can never `Continue` today because the mismatch fails open (the author confirmed `gate_domain` starts from `DomainReturn::fail_open()`, `crates/contract/src/hooks.rs:1554-1560`; the rest of the chain was not traced).
- Q2: the critic showed that `.cargo/config.toml` sets `feature-unification = "workspace"` (checked by the author), so 363 is what the repository builds, and called the narrower 273 a goalpost move. The author's A plus C became C only.
- Q3: all three reviewers moved from "accept" to "defer"; the critic listed concrete attacks a profile can mount through argv, environment and unverifiable sandbox claims.
- Q4: the critic found that the two tests ADR 0040 D1 requires before acceptance do not exist (`grep` finds neither; checked by the author), and that a crash after the Accepted commit can yield a duplicate remote run. (Dated 2026-11-12. Both tests now exist: `crates/agent/tests/jobs.rs:2793` and `:2825`; `docs/adr/TASKS.md` records them passing at `72dae41ea5`, and accepting ADR 0040 is the OD-6 step.)
- The comprehension reviewer found Q2, Q3 and Q4 not decidable from the text alone.
- A fourth reviewer (implementation readiness) ran on these ADRs and found factual errors in the first drafts of 0051 and 0052, now corrected: the journal is raw SSE framing and not JSON Lines, and its kind set is closed on encode and open; the delegated `Feature` variants are not the names first used; `omp adw list` already exists for workflow definitions; one citation of ADR 0039 was wrong. That is the case for running a readiness review before a record is circulated.

So the author's recommendation was revised in every one of the four. That is the case for D2 (independence is checked, not assumed). Limits: the first two reviewers read their persona files partially because large tool output was truncated; the critic's file:line claims were spot-checked, not all verified; `implementation_readiness` was run on the ADR set, not on the questions.

## Not yet specified (readiness review, 2026-11-12)

Undefined: the field types, wire form and parse rule of `Verdict` (a starting point is the `reviewer` agent's result: `overall_correctness`, `explanation`, `confidence`, findings with priority, confidence, file and line range, which OMP2 already produces (now `crates/review/src/lib.rs:82-110`); OMP1's `/review` does not consume it (`docs/research/adr0053-o8-omp-v1-research.md:60`)); a `Run` state for `NeedsHuman`; the TOML schema for acceptance criteria, required gates, criterion ids and `accept_on_claim`; how a dependent phase declares it requires verified input (`Run` has no such concept); the mechanism that makes a judge read-only; the definition of "context digest"; the contract for collecting artifacts (diff, check output, CI run ids); a migration for existing workflows if the recommended default (O1) is adopted; and tests for D8 and for "the advisor never accepts". Council decision C-5 (2026-12-14) settles the judge's authority, the interim `NeedsHuman` rule, the migration item and the acceptance tests; the remaining items are gated by "Implementation gate". The decision is accepted; the record is not implementation-ready beyond that gate.

## VerificationIR (owner answer 2026-12-03, OQ-17)

On 2026-12-03 the owner accepted option C of [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md) (ADR 0079, O1). `VerificationIR` becomes a real type, and this record is where it is defined. `CodeQueryResult` (ADR 0079) does not stand in for it: that type describes code relations, not test or CI results. The judge (D1, D4) is its consumer. This section changes none of D1 to D8.

What it must unify. Three sources report whether checks passed, and no two share a shape (read on `origin/omp2` on 2026-12-03):
- `omp-ci`: `Pipeline` (`provider`, `id`, `name`, `status`, `web_url`, `revision`, `jobs`) and `Job` (`id`, `name`, `status`, `web_url`); status is `CiStatus` (`Queued`, `Running`, `Success`, `Failure`, `Canceled`, `Skipped`, `Manual`). `crates/ci/src/run.rs:88,118`, `crates/ci/src/status.rs:29`.
- `forge::Check`: `name`, `state`, `required`, `web_url`; state is `CheckState` (`Pending`, `Success`, `Failure`, `Error`, `Neutral`), a different enum from `CiStatus`. `crates/forge/src/check.rs:31,58`.
- The `green-loop` extension's cache: the path and run watermarks live under `omp.state_dir()/green-loop/` as a rebuildable cache, and session rewind does not restore them. Its truth is a cache, not a record. `extensions/green-loop/README.md:17-20`.

One thing the comparison did not list: the driver already has its own types for required-check results and retained evidence (`CheckOutcome`, `CheckDisposition`, `GateVerdict` in `crates/driver/src/verification/policy.rs:56,85,113`; `EvidenceRecord` in `crates/driver/src/verification/evidence.rs:117`; the S1 to S3 work under Status in omp). Whether `VerificationIR` sits above those or replaces them was left open here and is answered below (owner decision 2026-12-10, Q1): it sits beneath them.

The slice order is fixed by council decision C-4. The S1 to S4 under Status in omp are the native-check slices of this record; they are not slices of `VerificationIR`. No field list or wire form is set here; "VerificationIR slice 1 text" below sets them, provisionally. They need the same readiness review as the "Not yet specified" list above before code.

**Owner decision 2026-12-10 (VerificationIR Q1): beneath the driver types.** `VerificationIR` is the provider-neutral shape of a *reported* check result: the shape that feeds driver admission (option B of the comparison note). `omp-ci`, `forge::Check` and the `green-loop` cache are its adapters. A host admission step maps a reported item to a `CheckObservation`, or to `Inconclusive` unless admitted. `CheckOutcome`, `CheckDisposition`, `GateVerdict` and `EvidenceRecord` stay the *established* half and the only gate input. The type is additive: it changes none of the S1 to S4 types or tests. It is not above the driver types and does not replace them.

**Owner decision 2026-12-10 (VerificationIR Q2): no, keep today's behaviour.** A provider-reported CI or forge result informs the judge and never counts toward a required PASS in the driver, because the reducer does not inspect result bytes or verify a tool's coverage (the `CheckObservation` contract, `crates/driver/src/verification/policy.rs:65-70`: an adapter that cannot establish provenance must emit `Inconclusive`; no code in `crates/driver/src/verification/` names a provider, CI or forge source, so the rule is a contract, not a check). This is revisitable. A change needs a defined admission path first; without one, a reported result cannot become a host-established PASS. **Reversed by the owner on 2026-12-20** (as instructed in this session, not quoted): provider-reported CI and forge results may count toward a required PASS. The admission path that the reversal requires is drafted in "VerificationIR Q2 reversal and admission path (draft)"; it is not reviewed and is not in force.

**Provisional, not decided by the owner:** the field list, the wire form, the mapping table from `CiStatus` and `CheckState`, the admission rule, and the slice 1 text (closeout item D16; the slice order is fixed by C-4) are written in "VerificationIR slice 1 text" below after review rounds 4 to 6. The Implementation gate is not claimed satisfied; slices 3 to 5 stay blocked.

## VerificationIR slice 1 text (2026-12-23, provisional)
**Status.** Provisional text. The owner decided only Q1, Q2, the C-4 baseline, the draft's VIR-O1 to VIR-O3 and the crate name (2026-12-20). The draft, `docs/research/adr0053-verification-ir-slice1-draft.md`, holds the reasoning and every open question. It was reviewed in rounds 4 to 6 on 2026-12-23 (`docs/research/adr0053-egm-2026-12-20/ROUND4.md`, `ROUND5.md`, `ROUND6.md`): each returned READY-AFTER-FIXES, every blocking finding was applied, the round 6 fixes were not re-read, and no pass is labelled independent (O2a, O3b). **The owner accepted rounds 4 to 6 as the Implementation gate on 2026-12-23, and slices 3 to 5 are released ("Owner acceptance of the slice 1 review, 2026-12-23"). The text stays provisional.**
**Field list.** One `ReportedCheck` per reported item, in `crates/reported-checks` (slice 2): `source` (`ci` or `forge`), `provider: Option<Str>`, `id: Option<Str>`, `pipeline_id: Option<Str>`, `name: Str`, `state: ReportedState`, `required: Option<bool>`, `revision: Option<Str>`, `web_url: Option<Str>`. `omp-ci` supplies one item per `Job`, with `provider`, `pipeline_id` and `revision` taken from its `Pipeline`. `forge::Check` supplies `name`, `state`, `required` and `web_url` only. The type carries no `evidence`, no `scope` and no outcome. `required` is the host-set flag as `forge::Check` carries it, and nothing reads it.
**Mapping table, to a reported state.**
| `ReportedState` | `CiStatus` | `CheckState` |
|---|---|---|
| `pending` | `Queued`, `Running`, `Manual` | `Pending` |
| `reported_success` | `Success` | `Success` |
| `reported_failure` | `Failure` | `Failure` |
| `errored` | (none) | `Error` |
| `skipped_or_neutral` | `Skipped` | `Neutral` |
| `cancelled` | `Canceled` | (none) |
The mapping from a reported state to a `CheckObservation` is **not supplied** (C-4 narrowing, owner 2026-12-20): a scope would have to be invented, and admission can abort the whole evaluation on a duplicate declared id (`crates/driver/src/verification/policy.rs:228-230`).
**Admission rule.**
1. A `ReportedCheck` is never a `CheckObservation`. This is a contract, because `CheckObservation` has public fields.
2. A reported item cannot change a `GateVerdict`. In slice 2 this holds by construction, since no crate depends on `omp-reported-checks`. From slice 3 it is a contract that covers any value derived from `ReportedCheck`, `CiStatus` or `CheckState`: `omp-driver` reaches `omp-ci` through `omp-envd` and `omp-tools`. Slice 3 adds a manifest guard and a no-re-export test; slice 4 replaces them with a source test.
3. A reported item never sets `evidence` from provider bytes.
4. Items shown to the judge are labelled *unestablished*. The judge may weigh them; the gate may not. The carrier of the label is a slice 4 decision, and slice 4 adds a test that a `ReportedCheck` cannot reach the judge input without it.
5. A path that lets a reported result count toward a required PASS reverses Q2 and needs an owner decision recorded here first.
6. The `green-loop` cache is never admitted. It is not in the type; slice 5 is deferred, not removed.
7. A reported result submitted as a host-admitted result through `EvidenceSubmission` is outside what this record can detect. It is a contract, pinned today by the callers of `publish_evidence` (`crates/driver/src/verification/runner.rs:570,694`).
**Wire form.** serde with snake_case names, absent optional fields omitted on write and accepted on read, and `deny_unknown_fields`. `ReportedState` has its own vocabulary (`cancelled` here, `canceled` in `CiStatus`). Slice 2 decodes one item at a time and has no batch decoder and no journalled form. No code may decode more than one `ReportedCheck` in a call (a contract; slice 3 adds a test). The first slice that decodes a batch defines the batch decoder and its error type, and must reject the single unknown item, not the batch. A journalled form would be versioned by payload name, as `adw.phase.settle@1` is.
**Slice 3 adapter (provisional).** A function over `&Pipeline`, in `omp-ci`, that yields one `ReportedCheck` per `Job`. `provider` is `CiProvider.id`. The pipeline's own name, status and URL are not carried. The `CiStatus` conversion is a total `match` with no `_` arm. `omp-ci` depends on the crate unconditionally, so `cap-ci` builds also compile `omp-forge`.
**Dependency direction.** The crate depends on `omp-core`, `omp-forge` and `serde`, and the forge adapter is inside it. `omp-ci` (slice 3) and `omp-driver` (slice 4) depend on the crate. This departs from the literal text of the draft's VIR-O1 (`omp-forge` depends on the crate). It was accepted with the slice 2 scope in the owner waiver below, which was relayed by the agent and not quoted.
**Provisional answers.** No in-struct version field (VIR-O4). `required: Option<bool>` (VIR-O5). A pipeline with no jobs yields no row, and the pipeline's status is dropped, so a failed pipeline whose jobs all pass reaches the judge as all `reported_success` (VIR-O6). No `scope` on `ReportedCheck` (VIR-O7). No join in slice 2 (VIR-O8). No `green_loop` source (VIR-O9). An empty identity field becomes `None` in the slice 3 adapter only (VIR-O12). **Open:** the `cancelled` mapping to an inconclusive reason (VIR-O10), and whether the forge target is carried (VIR-O11).
**This section supersedes, where they conflict:** the sentence "No field list or wire form is set here" above; the Q1 sentence that a host admission step maps a reported item to a `CheckObservation` and that `green-loop` is an adapter (no step is built and the cache is outside the type); C-4's mapping "to `CheckObservation`" and "the `green-loop` cache always maps to `Inconclusive`" (nothing is mapped) and its "Slices 2 to 5 wait" (slice 2 was built under the waiver); the waiver section's "first decoding slice" (now the first slice that decodes a batch) and "`omp-core` and `omp-forge` only" (it also has `serde`); and the slice 2 status's "8 unit tests" and "Not built: any decoder" (the crate has 11 tests and decodes one item).
## Acceptance tests

1. A failed, inconclusive or unevaluable required gate rejects a phase of every kind, including `Review`, even when the judge says `Accept`.
2. A judge never receives the producer transcript (assert on the judge's input).
3. When the producer and judge resolve to the same canonical identity (C-1), for example one model configured for every role, the verdict records `independent: false` with reason `same-model`; when either identity is unresolved it records `unknown` with reason `unresolved-identity`; neither is displayed as independent.
4. An unparseable judge answer rejects.
5. Once the digests are defined (Implementation gate), the `settle` entry names the judge route, the context digest and the evidence digest.
6. A producing phase with no passing gate and no honored `accept_on_claim` is rejected (O1, shipped) and does not satisfy a dependency that requires verified input.
7. `accept_on_claim` is honored only when the operator approved the definition digest (OD-2); any change to the definition voids it; it never accepts a phase whose mandatory gate failed, was inconclusive or could not be evaluated.
8. With `require_independent`, an Accept whose independence is `false` or `unknown` rejects (OD-3); without it, the Accept counts and the record carries the independence value and reason.
9. `omp adw run --model` fails before the first phase when any phase declares `require_independent` (C-2).
10. The producing executor never judges its own phase, and a judge is never the assigned executor of a dependency of the phase it judges (D8).
11. The Advisor never accepts or rejects: an Advisor `blocker` note is recorded and never changes a phase outcome (D1, C-5).

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation)

Source: the council's conditional-decisions review of 2026-12-16, read against the docs only; the code was not re-checked. At the time of that review, nothing here was built.

- **Deferred:** the C-5 gated list (D4 to D7 and VerificationIR 2 to 5). The gate allows only slices A and B for now.
- Next slice: Slice B (independence record).

## Status in omp

Status: Partially implemented.

- `ProductionAdwHost::model_phase_selector_for` in
  `crates/driver/src/adw/production.rs` already selects `@judge` for an implicit
  review model; an explicit operator model remains authoritative. This existing
  selector does not prove route diversity or context independence.
- The Advisor Director and the `Review` phase's first-word verdict are implemented. Producing native Prompt phases settle through `judge_with_verification` (`crates/driver/src/adw/production.rs:735-757`, `983-1062`): a passing policy accepts, a failing or inconclusive one rejects, `accept_on_claim` accepts on the claim, and otherwise the phase is rejected as unverified (O1, shipped).
- Slice A landed in `0de158c04a`: `judge_with_verification` evaluates a policy before every phase verdict (`crates/driver/src/adw/production.rs:904-1004`); failed, inconclusive, missing or unevaluable required gates reject, including on policy evaluation errors without falling through to `accept_on_claim` (`production.rs:915-973`). A passing gate still leaves Review to its first-word verdict; without a policy Review retains that verdict (`production.rs:975-978`). Typed error reasons are mapped at `production.rs:1095`.
- Slice A tests (`crates/driver/src/adw/production.rs`): `a_failed_required_gate_rejects_every_phase_kind_even_when_the_judge_accepts` (:1366), `an_inconclusive_required_gate_rejects_every_phase_kind_even_when_the_judge_accepts` (:1381), `an_unevaluable_gate_rejects_every_phase_kind_and_never_falls_through_to_claim_acceptance` (:1403), and `a_passing_gate_leaves_a_review_to_its_first_word_verdict` (:1449). Reported verification: omp-driver 1072/1072, invocation `d33395dd-857d-484f-8b34-e2cef71e5f78`; lintx-ratchet `a4ef6f28-5d76-4ec3-92db-5b7a668bff2d`.
- `VerificationIR` slice 2 (2026-12-20, under the owner waiver recorded below): the crate `omp-reported-checks` (`crates/reported-checks`) holds `ReportedCheck`, `ReportedSource` (`ci`, `forge`) and `ReportedState`, and the `From<&omp_forge::Check>` adapter. 8 unit tests pass and each of three behaviours was mutation-checked (the Neutral mapping, `deny_unknown_fields`, the empty `web_url`). It depends on `omp-core` and `omp-forge` only and builds no admission step: no `ReportedCheck` becomes a `CheckObservation` and nothing can change a `GateVerdict` (C-4 narrowing, owner-accepted). The stub `omp-verification` crate (from `d9a9d5105b`, unused) is deleted. **Not built:** the `omp-ci` adapter (slice 3), judge input wiring (slice 4), `green-loop` (slice 5, deferred), any decoder for the wire form and its unknown-state rule, and any journalled form. The readiness review for this slice was waived, not run.
- Remaining gaps: **C-1:** the `independent` field (`crates/journal/src/runlog.rs:201-204`, `crates/driver/src/adw/mod.rs:52-54`) is always `None`. **D4:** the `Verdict` struct at `production.rs:880-889` is dead code. The reviewer result types live in `omp-review` (`crates/review/src/lib.rs:82-110`, ADR 0082 S1).
- `crates/driver/src/verification/policy.rs` now provides the S1 pure native
  required-check inventory and PASS/FAIL/INCONCLUSIVE reducer. It checks supplied
  scope/evidence identities and retains every declared result. Its public contract
  tests are in `crates/driver/tests/verification_policy.rs`.
- S2 adds native CAS source capture and canonical applicability keys in
  `crates/driver/src/verification/snapshot.rs`. Supplemental dependency,
  toolchain, environment and test identities are trusted host admissions;
  unknown categories refuse capture. Matching captures detect observed drift,
  not atomicity against external writers.
- S3 adds the driver-owned evidence adapter in
  `crates/driver/src/verification/evidence.rs`: native source/evidence bytes are
  imported into the existing session CAS, with their complete retention closure
  journaled through keyed session patches. Reads validate consumed bytes, selected
  ancestry and exact snapshot/action applicability. This establishes retained
  evidence integrity, not result truth or producer trust.
- S4 connects a narrow deterministic package-check provider through explicit
  ADW `Code` verification configuration. Captured-input materialization and
  isolated process authority remain EnvD-owned; the driver validates observed
  inventories and uses S1–S3 evidence for PASS-only acceptance. Confinement and
  trusted-host input admission are required, with no unconfined fallback. See
  [S4 implementation and validation](../research/omp2-hybrid-verification/16-native-checks-s4.md)
  for the exact profile and pending/executed proof; source wiring alone is not
  proof that a live gate passed.
- Not yet implemented: general automatic supplemental-input closure, semantic
  result truth, structured independent verdict, acceptance criteria and
  Issue-to-PR recipe. S4 does not change existing Agent or Review acceptance
  defaults or complete D1–D5. Native command completion does not establish test
  merit or requirement correctness.
- Unverified: OMP1 review prompts and aggregation, current live reviewer route
  independence, and the interaction of `ai_advisor_*` settings with judge routing.
  Slice build/test observations are recorded in the verification research's
  implementation notes; source presence alone is not runtime proof.
- `VerificationIR` (owner answer 2026-12-03, section above): slice 2 landed (see above); slices 3 to 5 released by the owner's 2026-12-23 acceptance and not started. The 2026-12-23 readiness reviews of D4 to D7 were NOT-READY (see "C-5 readiness review of D4 to D7"); the Q2 reversal is recorded with a draft admission path pending review. Of the types, only the slice 2 `ReportedCheck` set exists; the three sources it must unify are as listed there. Owner decision 2026-12-10: it sits beneath the driver types (Q1), and a provider-reported CI or forge result informs the judge but never counts toward a required PASS (Q2, revisitable; a change needs a defined admission path). The slice 1 text (field list, wire form, mapping table, admission rule) was landed provisionally on 2026-12-23 ("VerificationIR slice 1 text" above); slices 3 to 5 stay blocked on the owner; the slice order is fixed by C-4.

**Readiness review, 2026-12-23 (Anthropic routes, not independent).** D5 and D6 are NOT-READY in all four runs. D4 and D7 are READY-AFTER-FIXES in some runs and NOT-READY in others; the D7 re-run on the repaired brief (Opus route) is READY-AFTER-FIXES with three blocking gaps. The C-5 gated list is not released. On 2026-12-23 the owner set the reviewer route for D4 to D7 to Claude and set aside the Grok, OpenAI and NVIDIA reviewers for now; none of the three ran. See the `C-5 readiness review` sections, the D7 re-run section and the reviewer route section at the end of this file.

## Amendment (2026-12-16): cited test path moved

- The public contract tests cited in "Status in omp" (`crates/driver/tests/verification_policy.rs`) are now `crates/driver/tests/it/verification_policy.rs` on `origin/omp2` `8460d432b4`. The status label is unchanged.

## References

ADR 0051; ADR 0052; ADR 0079 (`CodeQueryResult` and the OQ-17 combination); ADR 0082 (`ReviewIR`, proposed); ADR 0039 (advisor transcript redaction notes); `crates/agent/src/directors/advisor.rs`; `crates/driver/src/adw/production.rs`; EGM, github.com/google/elephant-goldfish-model.

## Owner decisions 2026-12-14

Owner answers, recorded verbatim. Numbered OD-1 to OD-6 here so they do not collide with Q1 to Q4 used earlier in this ADR. The question sheet they answer is kept at `docs/research/adr0053-owner-questions-2026-12-11.md` (sha256 `9832e0c2cadb864d39a14758b1bbac1f3113f80a7d9cc17b64b5ea38001b6bfd`); the answers below are the authority.

- **OD-1 Accept ADR 0053 itself.** Owner answer: `accept`. Recorded status at the time: **not accepted.** The owner ruled on 2026-12-14 to revert to proposed until an EGM readiness review is recorded (required by OD-4 before acceptance of an ADR with owner questions). The review was recorded on 2026-12-14 ("Readiness review record", below); with it and the council decisions applied, the owner's `accept` takes effect with the conditions in "Implementation gate".
- **OD-2 Who may declare `accept_on_claim` (D16 / 0053-G5).** Owner answer: `project-approved`: the project file may declare it, honored only for a definition digest the operator approved.
- **OD-3 Does an `independent: false` Accept count as accepted.** Owner answer: `counts-recorded`: it counts and is recorded; a phase may opt in to `require_independent`, which turns it into a rejection.
- **OD-4 Is the AGENTS.md "when installed" rule required evidence.** Owner answer: `required`: required before an ADR that contains owner questions is accepted, with the stop-and-ask fallback.
- **OD-5 ACP Q18: may extension data replace the operator table for launch arguments.** Owner answer: `defer`: until the five prerequisites in TASKS exist.
- **OD-6 ADR 0040 D1, Gaps 1, 3, 4.** Owner answer: `verify-then-accept`. ADR 0040 is not accepted by this record; the two Gap 3 tests are verified first.

Sheet numbering, used only in this section: sheet Q1, Q2, Q4, Q7, Q10 and Q11 are OD-1 to OD-6 above; sheet Q3, Q5, Q6, Q8 and Q9 went to the council and are decided as C-1 to C-5 in "Council decisions 2026-12-14". Q1 to Q4 in "Evidence from using EGM" and Q1 and Q2 under `VerificationIR` keep their own meanings.

Standing of the earlier answers. The answers marked "Answered 2026-12-12 (owner)" above and the "Provisional answers" section entered the repository in commit `dbd9264b6a` (PR #994, an auth change). The council treats them as owner answers that OD-2 to OD-4 refine or supersede:
- OD-2 implements O1 option B. The operator is the named approver, and the approved definition digest binds the workflow revision and scope. Claim-acceptance never waives a mandatory verification or security gate that did not pass.
- OD-3 supersedes O2b's default and its "keep the current rejection" clause. O2b's rule that a non-independent Accept never satisfies a requirement for an independent verdict survives as `require_independent`. Treating `unknown` independence as not independent follows from O2a and O2b.
- OD-4 confirms O3b and the three six-thinking-hats changes.
- O2a, O2c and O3a stand; C-1, C-2 and C-3 apply them.

## Council decisions 2026-12-14

Decided by the council (EGM) under the owner ruling of 2026-12-14. Evidence and the options considered: the readiness review named in "Readiness review record".

- **C-1 Identity rule for "different" (sheet Q3).**
  - The canonical identity of a route is (class, family, revision) from `Taxonomy::classify_id` (`crates/catalog/src/taxonomy.rs:818`), applied after `Taxonomy::identity_override` (`:601`) and `Taxonomy::collapse` (`:675`).
  - A gateway prefix is normalized only where the taxonomy declares the alias; no other prefix is stripped.
  - Producer and judge are different models when both identities resolve with a family and the triples differ, and the same model when the triples are equal.
  - Independence is `unknown` when classification fails or is ambiguous, when a family is missing, when an id carries an undeclared gateway prefix, or when a provider-reported served model disagrees with the dispatched one.
  - `independent: true` additionally requires a verified fresh judge context (D2: the context digest is defined and acceptance test 2 passes). Until then a different-model result records `unknown` with reason `context-unverified`.
  - Each verdict records both routes and both triples, `family_differs`, `provider_differs`, the rule id `0053-C1/1` and the digest of the taxonomy in use.
  - `unknown` acts as `false` in every policy decision and is never displayed as independent. A legacy `None` means not computed.
- **C-2 Explicit `--model` (sheet Q5).**
  - `--model` stays authoritative for every model phase (`crates/driver/src/adw/production.rs:341-353`) and never establishes independence (O2c).
  - Independence is computed by C-1, and its reason comes from the comparison: a shared route records `false` with reason `same-model` and cause `explicit-model`; an unreported delegated producer records `unknown`.
  - `omp adw run --model` fails before the first phase when any phase declares `require_independent`.
  - A separate judge-route flag may be added later.
- **C-3 Personas (sheet Q6).**
  - The D7 recipe ships original OMP code-acceptance personas built around criteria and evidence, with no verbatim copy or close paraphrase of EGM text (O3a).
  - EGM stays a development aid, and the existing notices are unchanged.
  - Persona and recipe files load only from the extension or the operator layer, never from a producer-writable project path. A project override needs a later decision that extends OD-2's digest approval to a recipe digest.
  - The persona digest is part of the judge context digest.
- **C-4 `VerificationIR` (sheet Q8).**
  - Five slices, in the order of `docs/research/adr0053-verification-ir-comparison.md:92-98`.
  - Slice 1 is doc-only and lands in this record: the field list, wire form, mapping table from `CiStatus` and `CheckState` to a reported status and from there to `CheckObservation`, and the admission rule.
  - Baseline admission: every reported item maps to `Inconclusive`, the `green-loop` cache always maps to `Inconclusive`, and reported results shown to the judge are labelled unestablished. A path that lets a reported result count toward a required PASS reverses VerificationIR Q2 and needs an owner decision recorded here.
  - Slices 2 to 5 wait for slice 1's fresh-context readiness review. Slice 5 (`green-loop`) is deferred, not removed. (Slice 2 was built under the owner waiver of 2026-12-20; the review then ran as rounds 4 to 6 on 2026-12-23. See "VerificationIR slice 1 text". The owner accepted it on 2026-12-23: see "Owner acceptance of the slice 1 review, 2026-12-23".)
  - `VerificationIR` does not gate D1 to D8.
- **C-5 Remaining "Not yet specified" items (sheet Q9).**
  - Settled now:
    - **Judge authority:** read-only is a tool allowlist enforced by the tool grant. The judge runs no process: gates run on the host or EnvD gate path and the judge reads their results. Workspace content is untrusted data, and fresh context means no producer conversation, not a producer-free workspace.
    - **`NeedsHuman`:** until a Run state exists, a judge's `NeedsHuman` settles exactly as `Reject(feedback)`. An Advisor `blocker` is recorded and surfaced and never changes an outcome.
    - **Migration:** the O1 migration item is closed (O1 ratified shipped behaviour). It is replaced by an OD-2 migration: once OD-2 is enforced, unapproved `accept_on_claim = true` workflows reject, with an operator-visible diagnostic and approval path.
    - **Tests:** the acceptance tests above.
  - Gated by "Implementation gate": the `Verdict` types, wire form and parse rule (built on `omp_review::ReviewVerdict`, `crates/review/src/lib.rs:101-110`, adding decision, criteria, the C-1 record, and optional probability and confidence); the acceptance TOML (criteria, criterion ids, required gates, `require_independent`, `accept_on_claim` approval); the OD-2 approval store (outside project-writable paths, naming the approver); the verified-input dependency; the context and evidence digests; the artifact-collection contract; the `NeedsHuman` Run state; and freezing the definition digest before the first phase.

## Implementation gate

Accepted with conditions. Without a further decision, only these slices may start:

- **Slice A, gates first.** A `Review` phase consults the verification policy before its first-word verdict. A failed, inconclusive or unevaluable required gate rejects every phase kind. A `VerificationPolicy::evaluate` error never falls through to claim acceptance. Correct the doc comment at `production.rs:981-982`. Pin with acceptance test 1 and an error-path test.
- **Slice B, independence record.** Compute and record independence per C-1 and C-2, emitting only `false` or `unknown` (never `true`) until the context digest is defined and acceptance test 2 passes. Pin with acceptance test 3.
  - **Slice B amendment (2026-12-19, provisional).** Recorded by the coordinating agent under the 2026-12-14 owner delegation, from two fresh-context passes on `omp2` `1d6fa157e2` (`docs/research/adr0053-egm-2026-12-19/`). Both reviewers were `claude-haiku-5-5`; neither is labelled independent. These are defaults that make the slice buildable; the owner may overturn any of them. G-numbers refer to the readiness report.
    1. **Record (G1, G9).** A new `IndependenceRecord` in `omp-journal`: `value` (`false` or `unknown`; `true` is not representable in the type), `reason` (`same-model`, `unresolved-identity`, `context-unverified`), an optional `cause` (`explicit-model`), and the rule id `0053-C1/1`. The routes, triples, `family_differs`, `provider_differs` and the taxonomy digest are not in Slice B: no canonical taxonomy serialization exists, and the record must not claim evidence it cannot reproduce.
    2. **Where and which phases (G2).** The host computes the record when it settles a phase and merges it into `PhaseResult`. A `Review` phase that reaches the judge's first-word verdict records a value. Gate-only rejections (a failed, inconclusive or unevaluable required gate) and producing phases keep `None`, meaning not applicable.
    3. **Producer route (G3).** The host records the resolved selector of each phase it runs. A `Review` reads the selector of the phase whose output it judges (D8). A producer run through a delegated executor, or one with no recorded selector, records `unknown` with reason `unresolved-identity`.
    4. **Selector to route (G4).** The dispatched, resolved route is used (the resolution `selection.rs` already performs for `@judge`). The served-model check is deferred: it needs an input that does not exist, and skipping it can only lower confidence, so the record stays within `false` or `unknown`.
    5. **Comparison (G5).** The taxonomy exposes no lookup that says whether a prefix is a declared gateway alias (checked 2026-12-19: no such function in `crates/catalog/src/taxonomy.rs`). Slice B therefore treats any model id that contains a `/` prefix as not provably declared and records `unknown`, because `classify_id` strips any prefix itself and would otherwise hide the difference. A real alias lookup is a follow-up. A class of `unknown`, an `Err(AmbiguousClass)` and a missing family all give `unknown` with reason `unresolved-identity`. Equal class and family with both revisions `None` gives `false` with reason `same-model` only when the two raw ids also match after normalization; otherwise `unknown`. Two different resolved models give `unknown` with reason `context-unverified`, never `true`.
    6. **Wire (G6).** The change is additive on `adw.phase.settle@1`, skipped when absent. A settle written before this change must still replay.
    7. **Out of scope (G7).** Acceptance test 9 (`omp adw run --model` failing before the first phase when a phase declares `require_independent`) is not in Slice B: `require_independent` does not exist. An explicit `--model` with a shared route records `false`, reason `same-model`, cause `explicit-model`.
    8. **Tests (G8).** The fixture matrix is the six cases in the readiness report section 4. Test 3's "neither is displayed as independent" is asserted on the record, since no surface reads the field.
    9. **Digest.** Dropped from Slice B (see 1). The C-1 "digest of the taxonomy in use" returns when a canonical serialization is defined.

Everything else waits for one doc-only, fresh-context readiness review that settles the C-5 gated list and `VerificationIR` slice 1 in this record: D4 `Verdict`, D5 acceptance TOML and its OD-2, OD-3 and C-2 enforcement, the D6 digests, the D7 recipe, and `VerificationIR` slices 2 to 5. Reversing `VerificationIR` Q2 needs an owner decision.

## Readiness review record (OD-4), 2026-12-14

- **Reviewed:** this record at `3f490154ea` (sha256 `36e766867faea916d4df839f2ccd0b797d0a5f685c9d94042a082a8c12192a22`), with its ledger rows at `omp2` `32fbe1ee84`, the owner question sheet (sha256 `9832e0c2cadb864d39a14758b1bbac1f3113f80a7d9cc17b64b5ea38001b6bfd`) and the owning source.
- **Fresh-context pass:** three reviewers with no conversation history, using original OMP persona text: newcomer reader (requested route `@free`, roster `kilo-free/nvidia/nemotron-3-ultra-550b-a55b:free`), adversarial critic and implementation readiness (requested tier `slow`, roster `anthropic/claude-fable-5-2`).
- **Multi-viewpoint pass:** one reviewer giving six labelled viewpoints (route `@free`).
- **Drafter and synthesizer:** a Claude model in a session without the authoring conversation.
- **Independence (O2a, O3b):** served identities were not observed by the host, so no pass is labelled independent.
- **Findings:** 8 blocking gaps (B1 to B8, all text) and 7 non-blocking items, all applied or recorded as follow-ups by this change. Every reviewer finding is dispositioned in the review report. Two reviewers returned not-ready and two returned ready-after-fixes; none found the record acceptable as written.
- **Report:** `docs/research/adr0053-readiness-review-2026-12-14.md`.
- **Condition:** this change applies the report's section 3 verbatim. Any departure needs a new fresh-context pass over the diff.

## Owner waiver of the VerificationIR slice 1 readiness review, 2026-12-20

- **Decision (owner, 2026-12-20, relayed by the agent from the owner's instruction, not quoted):** waive the fresh-context readiness review that the Implementation gate requires before `VerificationIR` slices 2 to 5, and start slice 2.
- **What this waives.** The doc-only review of `docs/research/adr0053-verification-ir-slice1-draft.md` in its current form. That draft has had three review rounds (`docs/research/adr0053-egm-2026-12-20/`, rounds 1 to 3). The text after the round 3 fixes was never itself reviewed.
- **What it does not change.**
  - No review took place and none is claimed. The three rounds were all Claude models, served identities were not observed by the host, and no pass is labelled independent (O2a, O3b).
  - The instruction mentioned Grok. No Grok or xAI account exists in `omp auth list`, so no Grok review ran. If a Grok review is wanted later it needs that account first.
  - Slices 3 to 5, D4, D5, D6 and D7 stay behind the gate. Only slice 2 is released.
- **Slice 2 scope, exactly as the draft decides it:** the crate `omp-reported-checks` at `crates/reported-checks` with `ReportedCheck`, `ReportedSource` (`ci`, `forge`) and `ReportedState`; the `omp_forge::Check` adapter; deletion of `crates/verification`. It depends on `omp-core` and `omp-forge` only. It builds no admission step (C-4 narrowing, owner-accepted 2026-12-20) and does not touch `CheckObservation`, the policy, or any `GateVerdict`.
- **Residual risk the waiver accepts.** The provisional answers (`deny_unknown_fields`, the unknown-state rule moved to the first decoding slice, `green_loop` out of the type, `provider` as `Option<Str>`) are the author's, not reviewed. A slice 2 reviewer should check them against the code in the PR.

## Owner acceptance of the slice 1 review, 2026-12-23

- **Decision (owner, 2026-12-23, given as "accept" in the owner's message):** accept rounds 4 to 6 as the Implementation gate for VerificationIR slice 1. The owner did not ask for another pass.
- **What the acceptance covers.** The slice 1 text in "VerificationIR slice 1 text" as it stands after the round 6 fixes (draft sha256 `0e765ac487303760f77c3cc7f7ff87e6d92c574810e8aa62cda815299a28a08b`). No reviewer re-read the round 6 fixes.
- **What it does not change.**
  - No review is labelled independent. All rounds were Claude models, served identities were not observed by the host, and O2a and O3b still hold (`ROUND4.md`, `ROUND5.md`, `ROUND6.md`).
  - The provisional answers in "VerificationIR slice 1 text" (VIR-O6, VIR-O10, VIR-O11, VIR-O12) remain provisional. A slice 3 reviewer checks them against the code.
- **Released by this decision.** VerificationIR slices 3 to 5. D4, D5, D6 and D7 stay behind their own gates in this record.
- **Verification.** The earlier landing of the slice 1 text (`19953fae26`) was attested locally as `be5009e9f9bb`, 12 of 12 recipes passed. The envd budget change (`9a09680c96`) was attested locally as `9b21c740f1cf`, 12 of 12 recipes passed. The commit that records this section is attested the same way before it is pushed, and its record is appended to `docs/attestations/omp2.jsonl`.

## VerificationIR Q2 reversal and admission path (draft, pending fresh-context review)

- **Decision (owner, 2026-12-20, as instructed in this session, not quoted):** reverse VerificationIR Q2. Provider-reported CI and forge results may count toward a required PASS, through a defined admission path. This reverses the 2026-12-10 answer above and satisfies its rule 5.
- **Status of this section.** A draft. It has not had a fresh-context review, no reviewer has seen it, and no code implements it. The 2026-12-10 rule stays in force in the code until this path is reviewed and accepted: no reported result can count toward a PASS.
- **Amendment to the admission rules (review finding 2).** Rules 1, 2 and 6 are amended for items admitted under A1 to A8, and no other item may map. Rules 1 and 2 otherwise stand.
- **Why a path is needed.** Today the reducer does not inspect result bytes, and no adapter can establish provenance. A reported result can therefore count toward a PASS only after the host has admitted it under the rules below.

### A1. Accepted states

Only a reported **success** may support a PASS. The host maps each state as follows; the mapping table in "VerificationIR slice 1 text" still applies for the `CiStatus` and `CheckState` sources.

| Reported state | Effect on a required check |
|---|---|
| `success` | Supports PASS, if rules 2 to 5 hold |
| `failure`, `error` | Blocks the gate (FAIL) |
| `pending`, `queued`, `running`, `manual` | Inconclusive; the gate does not wait |
| `skipped_or_neutral`, `cancelled` | Inconclusive; never a PASS |
| unknown state | Inconclusive |

### A2. Trusted sources

- `ReportedCheck` has private fields and is constructible only by the `omp-ci` fetch adapter. Admission accepts no other construction path, and an item without that construction is Inconclusive (review finding 1).
- Results submitted through `EvidenceSubmission` (`crates/driver/src/verification/runner.rs:570,694`) are never admitted.
- Only results that the host fetched itself, through an operator-configured provider integration, can be admitted. The provider identity comes from host configuration, never from the report.
- The `provider` string inside a report is data. It never grants trust.
- Agent-supplied result files and the `EvidenceSubmission` path (`crates/driver/src/verification/runner.rs`) are never a trusted source.
- For forge checks, the `required` flag is host-set as `forge::Check` carries it. The admission path must still match required checks by the acceptance definition (rule 3), not by that flag alone.

### A3. Required-check matching

- The acceptance definition names each required check by `source`, `provider` and exact `name`. Matching is exact string equality. There is no prefix, substring, glob or case folding.
- The required-check list comes only from operator configuration. A diff that touches CI definitions makes the check Inconclusive (review finding 3).
- Every required check names a pipeline. The judged revision is host-resolved. Compare full-length lowercase ids; an abbreviated id never matches (review finding 5).
- Exactly one reported item must match each required check. Zero matches is Inconclusive (missing). Two or more is Inconclusive (duplicate; rule 4).
- Where the definition names a pipeline, the item's `pipeline_id` must equal it. Otherwise the match is Inconclusive.

### A4. Pending, unknown and duplicate results

- Pending, queued, running and manual items are Inconclusive. The gate evaluates once and never waits for a later state.
- A duplicate match is Inconclusive for that check, whatever the states. It is never resolved by first-wins, last-wins or by taking the best state.
- A re-run never replaces an attempt until VIR-O14 is decided. Until then, two attempts of one check are a duplicate (Inconclusive).
- Today a duplicate declared id aborts the whole evaluation (`crates/driver/src/verification/policy.rs:228-230`). The admission path must turn a duplicate into Inconclusive for that one check only. This is a behaviour change, and it must be reviewed before it is built.

### A5. Binding to the judged revision

- A reported item's `revision` must equal the judged revision exactly, as a full commit id. A missing, empty or different revision is Inconclusive.
- A pipeline-level revision counts only if it equals the judged revision by the same rule.
- An admitted PASS records the source, provider, item id, revision and fetch time. The verdict labels it host-reported, so a reader can tell it apart from a driver-run check.

### A6. What the path does not establish

- A provider PASS shows that the provider ran the named check on the judged revision. It does not show that the check covers the claim being judged. Coverage is still unverified, and the verdict must say so.
- A required PASS, whatever its source, says only that the named check passed on the judged revision. Coverage is unverified, and the verdict must say so (review finding 4). A pipeline that failed overall can reach the judge as all `reported_success`, because its status is dropped (VIR-O6); the verdict must state this.
- The path does not set `evidence` from provider bytes (slice 1 rule 3). The unestablished label on items shown to the judge (slice 1 rule 4) stays.

### A7. Open questions for the review

- VIR-O13: who writes the acceptance definition's required-check list, and whether a change to it needs its own owner decision.
- VIR-O14: whether a re-run is ever admissible, and how the provider's attempt number is trusted.
- VIR-O15: whether forge `required` may ever be the only basis for a required check.

### A8. Next step

A fresh-context review of this section, in the same form as the slice 1 rounds, with served models recorded and no pass labelled independent unless it is. No slice implements this path until that review is recorded here and the owner accepts the result.

## C-5 readiness review of D4 to D7, 2026-12-23

- **Reviewers.** Four fresh-context reviews, each run as `egm-implementation-readiness` on `anthropic/claude-sonnet-5-5`, one per item. The served model identity was not observed by the host. No review is labelled independent (O2a, O3b).
- **Scope.** Each reviewer read only this ADR. No code was changed. Code facts were not checked by the reviewers (they reported that from the ADR text), so their line numbers come from grep output and may be off by a few lines.

| Item | Verdict | Buildable from text alone? |
|---|---|---|
| D4 `Verdict` | NOT-READY | No |
| D5 acceptance TOML, OD-2, OD-3, C-2 enforcement | NOT-READY (OD-3 and C-2 close to buildable) | No |
| D6 digests | NOT-READY | No |
| D7 recipe | NOT-READY | No |

- **Blocking gaps, as reported.**
  - D4: the field types, wire form and parse rule are undefined (line 91); "unparseable" has no rule list; the shape differs between the D4 text and the C-5 bullet; two code citations disagree (`lib.rs:82-110` against `101-110`); the dead `Verdict` at `production.rs:880-889` is not dispositioned.
  - D5: no acceptance TOML schema or key names; no declaration form for the verified-input dependency; no location, format or writer for the OD-2 approval store; the definition digest is not defined; approver identity is not specified; the level at which `accept_on_claim` is declared is ambiguous. OD-3 means no `require_independent` Accept can pass until `true` is representable, which the text does not say.
  - D6: no bytes, order or algorithm for the evidence and context digests; no field list or wire form for `EvidenceBundle`; the context digest is undefined; no rule for a digest that cannot be computed; D6 and ADR 0051 D3 disagree on the `adw.phase.settle` fields.
  - D7: the "gate-first rule above" is not stated above D7 (its only text is Slice A, below); the loop has no round bound, stop rule or failure rule; there is no synthesizer merge rule or independence requirement; the extension and persona format is undefined; "a user may replace them" conflicts with C-3's operator-layer-only rule.
- **Q2 admission-path review.** A review of the draft section above was launched on the same model. Its verdict was NEEDS-FIXES, with two blocking findings and three non-blocking ones (A forged result could reach a PASS through the EvidenceSubmission path; the draft contradicted rules 1 and 2 without amending them; an agent-editable CI definition; the PASS wording; re-run identity; abbreviated ids). The findings were applied to the Q2 draft in the working tree (sections A1 to A8). The draft is not re-reviewed after these fixes, so it stays pending a fresh-context review.
- **Effect.** D4, D5, D6 and D7 remain behind the Implementation gate. The C-5 gated list is not released by this review. Slices 3 to 5 remain released under the 2026-12-23 owner acceptance, as recorded above.



## C-5 readiness review of D4 to D7, Anthropic route, 2026-12-23

- **Route:** `anthropic/claude-fable-5-2` (approved as the `slow` role in `~/.omp/agent/config.yml`), agent `egm-implementation-readiness`, effort `med`, job `ReadinessAnthropicFable`. Brief `/tmp/round3/reviewer-brief-anthropic.md` (sha256 prefix `8cface511396`), the NVIDIA brief with one host route line added.
- **Served identity:** not observed by the reviewer; the route is host-assigned. This is a Claude reviewer, so it is **not independent** of the four Claude reviews recorded above.
- **Scope:** ADR lines 1 to 386 only. The reviewer states "Lines 385 to end: not seen." (its numbering at review time; now line 387) It read those lines through indexed search, not a sequential read, so its "absent" findings rest on targeted searches; it lists lines 253 to 254 as unread.

| Item | Verdict | Blocking gaps | Buildable from text alone? |
|---|---|---|---|
| D4 | READY-AFTER-FIXES | 2 | no |
| D5 | NOT-READY | 4 | no |
| D6 | NOT-READY | 2 | no |
| D7 | READY-AFTER-FIXES | 2 | no |

- **Blocking gaps (reviewer's line citations):**
  - D4, L27, L91, L269, L20: field types, wire form and parse rule are absent; the two field lists disagree.
  - D5, L35, L250, L276, L284: `require_independent` cannot be satisfied; `unknown` is not stated to reject.
  - D6, L31, L91, L283, L296: `EvidenceBundle` field types, artifact-collection contract and settle field names are absent; "judge's identity" is not observable.
  - D7, L33: no extension manifest format and no merge rule for parallel reviewer verdicts. L288 says this review settles slices 2 to 5, which contradicts L303 and L308.
- **Effect:** the C-5 gated list is **not released** by this review. Slices 3 to 5 remain under the 2026-12-23 owner acceptance, as recorded above.

- **Other providers, same brief:**
  - Grok (`xai-oauth`): **BLOCKED.** No `xai-oauth` model is in `modelRoles`; the config names them only as retry fallbacks and agent overrides. No substitution.
  - OpenAI (`openai-codex`): **BLOCKED.** Same reason; `openai-codex` models appear only as fallbacks and agent overrides.
  - NVIDIA (`nvidia/nvidia/nemotron-3-ultra-550b-a55b`): superseded by the owner on 2026-12-23; not launched.

- **Grok and OpenAI, reason restated (2026-12-23):** not launched. The owner's brief says to report a provider blocked when its model is not approved in `modelRoles`. `xai-oauth/grok-4.7` appears only in the retry fallback chains (config.yml lines 147, 192). `openai-codex/gpt-6.1-terra` appears only as the `sdd-implementer` agent override (line 36). Neither is a role, and neither is in the operator-approved model list for the launcher's `model` field. Stored OAuth alone does not approve a route, so no substitute was run. Both reviews remain open until an owner-approved role names them.

## C-5 readiness review of D4 to D7, Anthropic routes (rerun), 2026-12-23

- **Labelled: Anthropic routes, NOT independent.** All three reviewers are Claude models, so they are not independent of each other or of the Claude reviews above. Put on Anthropic by owner steer while Grok and OpenAI are blocked and NVIDIA is parked. Served identity not observed; each route is host-assigned.
- **Agent:** `egm-implementation-readiness`, effort requested `med`. One run's task header reported `:high` (see below).
- **Runs:**
  - `ReadinessAnthropicOpus`: `anthropic/claude-opus-5-5`, brief `/tmp/round3/reviewer-brief-anthropic-opus.md`.
  - `ReadinessAnthropicSonnet`: `anthropic/claude-sonnet-5-5`, brief `/tmp/round3/reviewer-brief-anthropic-sonnet.md`.
  - `ReadinessAnthropicFableRerun`: `anthropic/claude-fable-5-2`, second run on that route, brief `/tmp/round3/reviewer-brief-anthropic-fable2.md`. Its task header reported `anthropic/claude-fable-5-2:high`, not `med`.
- **Briefs:** each differs from `/tmp/round3/reviewer-brief-anthropic.md` only in the route line (line 4). Each is 41 lines.
- **Scope and exposures (reviewers' own statements):**
  - Opus and Fable read ADR line 204, which is inside the allowed range and states the 2026-12-23 D4 to D7 reviews were NOT-READY. Both read it before writing their verdicts, so this exposure weakens independence.
  - Sonnet did not read lines 1-17, 36-45, 53-88, 92-108, 150-213, 225-232 or 288-384 (headings only). Its absent-findings rest on less coverage.
  - No run read ADR lines 387 to the end.

| Run | D4 | D5 | D6 | D7 |
|---|---|---|---|---|
| Opus (claude-opus-5-5) | READY-AFTER-FIXES (3) | NOT-READY (4) | NOT-READY (2) | NOT-READY (2) |
| Sonnet (claude-sonnet-5-5) | READY-AFTER-FIXES (2) | NOT-READY (3) | NOT-READY (2) | READY-AFTER-FIXES (2) |
| Fable rerun (claude-fable-5-2) | NOT-READY (3) | NOT-READY (3) | NOT-READY (2) | NOT-READY (2) |

- **Agreement:** all three runs say D5 and D6 are NOT-READY. They disagree on D4 (two READY-AFTER-FIXES, one NOT-READY) and on D7 (one READY-AFTER-FIXES, two NOT-READY).
- **Effect:** no decision is taken from these runs. The C-5 gated list remains unreleased.
- **Provenance:** the outputs were clipped in transit. The tables above were recovered from the indexed transcripts (sources sfqb for Opus, sfqc for Sonnet, sfqe for Fable). They are not verbatim.

## Caveat: D7 quote in the reviewer briefs was damaged (2026-12-23 repair)

- The brief `D7` quote was truncated in all five briefs (`/tmp/round3/reviewer-brief-anthropic.md` and its opus, sonnet and fable2 copies, and `/tmp/round3/reviewer-brief-nvidia.md`). The damaged block ended `...ships as a wo`, a literal `…` line, and `ntext digest.`.
- Consequence for the runs above: the Anthropic runs (Opus, Sonnet and Fable rerun, and the earlier Anthropic run) reviewed D7 from ADR line 33, not from the brief text. Their D7 verdicts therefore rest on ADR line 33, which is the intended quote. The NVIDIA run also had the damaged brief, and it never ran.
- Repair: the D7 block in each brief was replaced with the verbatim ADR line 33. The damaged originals are kept as `*.damaged` next to each brief. The runs above are not repeated.
- Section placement: the rerun section starts at line 436, not 409. Line 409 is the earlier Anthropic-route section.

## D7 re-run on the repaired brief, Anthropic route (Opus), 2026-12-23

- **Labelled: Anthropic route, NOT independent.** Claude (Anthropic). Served identity not observed. Host route `anthropic/claude-opus-5-5`; effort requested `med`.
- **Agent and brief:** `egm-implementation-readiness`, job `D7RerunOpus`. Brief `/tmp/round3/reviewer-brief-anthropic-d7rerun.md`: the repaired `reviewer-brief-anthropic.md` with only its route line changed to Opus.
- **Verdict: D7 READY-AFTER-FIXES, 3 blocking gaps.**
  1. The recipe has no data format. L33 and L253–256 never say what a recipe or persona file holds: reviewer list, routing, prompt fields, synthesizer input and output, stop rule.
  2. Several reviewers, one verdict slot (L27 for D4, L31 for D6, L33 for D7). D4 defines one `Verdict` per judge, and the ADR does not say which reviewer is the judge that ADW settles. The phase result shape at `crates/driver/src/adw/mod.rs:52-54` fits a single judge.
  3. The persona digest depends on an undefined context digest (L256, L276). D7 provenance cannot close until D6 defines that digest.
- **Coverage:** the reviewer read ADR L19–34 and L246–294 and grepped headings within lines 1–386. It did not read all of 1–386 and saw nothing from line 387 to the end.
- **Scope:** D7 only. The other items were not re-run here; their verdicts are in the sections above.

## Line numbers re-based, 2026-12-23

- The status paragraph added at line 206 moved every later line of this file down by two.
- The line citations in the readiness sections above now use the current numbering: each cited line at or after the old line 206 is two higher. Citations below line 206 did not change.
- The reviewer briefs and the reviewers' own outputs use the earlier numbering. A quoted reviewer statement keeps its original number.
- Commit `159667e701` says "line-407 section heading" in its message. That heading is at line 409.

## Reviewer route for D4 to D7, owner decision 2026-12-23

- **Decision (owner, 2026-12-23, relayed by the agent from the owner's instruction, not quoted):** the D4 to D7 readiness reviewer runs on Claude. The Grok, OpenAI and NVIDIA reviewers are set aside for now.
- **Earlier entries:** the Grok and OpenAI `BLOCKED` entries and the NVIDIA entry in "C-5 readiness review of D4 to D7, Anthropic route, 2026-12-23" record the state before this decision. They no longer wait on the owner. None of the three reviewers ran.
- **Host setting:** on 2026-12-23 the `review` role in the owner's `~/.omp/agent/config.yml` changed from `nvidia/nvidia/nemotron-3-ultra-550b-a55b` to `anthropic/claude-opus-5-5`. This is a machine-local setting, not repo state.
- **No new review ran.** The reviews on this route are the Claude runs already recorded above: Fable, Opus, Sonnet, the Fable rerun, and the D7 re-run on the repaired brief (Opus).
- **Independence:** unchanged. Every recorded reviewer is a Claude model, so the verdicts stay labelled not independent.
- **Gate:** unchanged. The C-5 gated list is not released. The recorded D4 to D7 gaps are still open.
