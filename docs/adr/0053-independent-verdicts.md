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
- **Override disposition (2026-12-25).** The points on the override mechanism that wait for the owner are listed under "For the owner (override)" at the end of the section "Provisional answers: override mechanism (council, 2026-12-25)". The answers in that section are provisional council answers given in the owner's absence, not owner decisions. The points the owner is told are in the list "Consequences the owner should know" in that section. One fresh-context OV-9 readiness review has run (one reviewer, not a council), and the text has had no second review since.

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

- **D4 type and parser (2026-12-24).** The owner released D4 from the C-5 gate on 2026-12-24 (instruction in session, relayed by the agent, not quoted). `Verdict`, `Decision`, `CriterionVerdict` and `parse_verdict` are in `crates/review/src/verdict.rs`, with `From<&ReviewVerdict>`. The parser enforces D4-G1, D4-G2, D4-G10, R1 and R3. Its errors hold only host-chosen values and are at most 128 bytes, so no judge text reaches a diagnostic. The dead `VerdictDecision` and `Verdict` types were removed from `crates/driver/src/adw/production.rs` (D4-G5). Known limits: a non-finite score rejects as not one JSON object, and `From<&ReviewVerdict>` does not re-check its input.
- **Duplicate keys (D4-G2 rule added 2026-12-24, `e70b1d799a`).** A repeated key in the verdict object or in any criterion object rejects the verdict. Before this, a repeated key was last-wins, so `{"decision":"reject",…,"decision":"accept"}` parsed as accept. This is the same class of silent malformed verdict that R3 closed for unknown keys. An escaped spelling of a key counts as the same key. Tests: `duplicate_top_level_key_rejects_even_when_last_value_accepts`, `duplicate_criterion_key_rejects`, `duplicate_key_diagnostics_hold_no_judge_text`.
- **Driver switch (D4-G11, `419d9103b6`).** A Review phase now asks for the D4 JSON verdict and settles from `parse_verdict`, in one change with no first-word fallback (`crates/driver/src/adw/verdict.rs`). `accept` settles accepted; `reject` settles rejected with the judge's feedback; `needs_human` settles rejected with verdict string `needs-human` (line 266, D4-G1); a parse failure settles rejected with reason `verdict-unparseable` and a host diagnostic; a host-refused accept settles rejected with reason `accept-not-counted` (RF-2). The raw answer never reaches the settle, the journal or the feedback. A judge accept that names a criterion on a phase that declares none is refused (D4-G6), and the prompt tells the judge `criteria` must be `[]`.
- **Settle fields (RF-1, RF-5; released by the owner on 2026-12-24).** `adw.phase.settle@1` gains optional `reason`, `criteria`, `confidence` and `probability` (scores per thousand). They are skipped when absent, so older settles replay and serialize to the same bytes; no kind version bump, following the precedent of `independence` (D6-G7). `SettleReason` holds the seven RF-5 codes; only `verdict-unparseable` and `accept-not-counted` are written today. `resolved` is `false` and `digest` absent for every evidence reference, because every reference form resolves against the gated D6 evidence bundle. The journal cannot yet tell "not attempted" from "failed to resolve"; D6 must say how.
- **Behaviour change.** Review answers, from native and delegated judges alike, must now be the JSON object. A workflow prompt that tells the judge "Answer ACCEPT first" conflicts with the appended instruction, and a judge that wraps its JSON in a code fence rejects the phase. Producing phases and `accept_on_claim` are unchanged.
- **Open items from the code review of 2026-12-24.** (1) Resolved by RF-5a (2026-12-24). RF-5 said `verdict-unparseable` feedback holds the failed rule name from a list of nine. The code wrote the error's fixed sentence instead, under a `lintx-allow: error-format` marker. The parser has 18 error variants, some with no name in that list (for example an invalid criterion id or a duplicate key), so the mapping needed an ADR decision. RF-5a names eleven rules, `VerdictParseError::rule` maps every variant to one, and the feedback is the rule name only; the marker is gone. (2) Resolved 2026-12-24: `a_rejected_review_settle_carries_the_judges_criteria_and_scores` (`adw_independence.rs`) covers a rejected settle with criteria and a non-null `probability`, and `a_recovered_settle_keeps_the_gates_reason_criteria_and_scores` (`recover_tests.rs`) covers `recover.rs`. (3) Resolved 2026-12-24: `a_review_brief_ends_with_the_verdict_instruction` (`production.rs` tests). Three `large_futures` warnings in `crates/driver/tests/it/workspace_trust_gates/adw_independence.rs` come from awaiting the existing `run_with_log` future three more times; boxing is prohibited (`AGENTS.md`), so they stay until that future type shrinks.
- **Override disposition (OV-1 to OV-9, drafted 2026-12-25).** Not built. The settle field `operator_override` and the `basis` value `override` do not exist in `crates/journal/src/runlog.rs`, and `crates/driver/src/adw/verdict.rs` never writes them. RF-10 option A and the gated D6 bundle hold the work (OV-9).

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

## D4 to D7 gap closure (2026-12-24)

This section was appended to this record on 2026-12-24. It does not edit earlier lines. Where earlier text is superseded, this section says how that line is read.

**Update 2026-12-24.** Text fixes 1 to 11 of the re-review, and the council rulings of 2026-12-24, were applied to this section in place. In this section `CR-D1` to `CR-D4` and `CR-R1` to `CR-R7` name those rulings, so they do not collide with D1 to D8. Each changed paragraph names its fix or ruling. The rulings are provisional, and the owner can overturn them. Nothing was built or tested. Code cites added by this update were read at `933ee80425`. Lines 494 and later moved with this update. A later section that cites such a line cites the file as it stood before the update. The ids (D5-G9 and so on) are the stable reference.

**Update 2026-12-24, readiness findings.** Council rulings RF-1 to RF-9 and RF-11 to RF-13 were applied to this section in place. `RF-1` to `RF-13` name the 13 findings of "Readiness review of the text fixes (2026-12-24)". RF-10 is reserved for the owner and is not decided here. Each added or changed paragraph names its ruling, and a line after each added paragraph names the test the ruling gives. The rulings are provisional, and the owner can overturn them. Nothing was built or tested. The record of the rulings, with dissent, is "Council decisions of 2026-12-24 on the re-review findings" at the end of this file. Code cites in the RF text were checked against the files at `d5a9793da7`. Lines 494 and later moved again with this update.

### Method and limits

One agent drafted the gap list and the closing text. The agent is a Claude model. It found 44 gaps: 26 read from recorded decisions and code, and 18 forks. The rerun gap lists were not in this record. Lines 450 to 454 hold counts only, so those gaps were derived and labelled `derived`.

The council was three fresh-context EGM members: a design critic, a skeptical architect, and an implementation-readiness reviewer. All three ran on `anthropic/claude-opus-5-5`. The route is Anthropic. They are not independent of each other or of the drafter (O2a, O3b).

The council voted on the 18 forks. Seventeen are unanimous for the draft option. D5-G9 is 2 to 1 for an implicit judge turn, against the draft. That vote is the decision.

These fork decisions are council decisions under the 2026-12-14 owner delegation. The owner may override each one. The determined items are a reading of recorded decisions. They are not new owner decisions. Nothing in this section was built or tested. Code cites were read at `7584ce81dc`.

### Council decisions

| Id | Question | Decision | Vote | Amendment |
|---|---|---|---|---|
| D6-G2 | What the context digest covers | A, a host-built list | 3-0 | none; one suggestion parked |
| D6-G5 | Who collects the evidence | A, the host | 3-0 | no hybrid promise (2) |
| D6-G6 | A digest that cannot be computed | A, the phase rejects | 3-0 | none |
| D6-G10 | Whether the judge sees the claim | A, no | 3-0 | none |
| D5-G1 | Acceptance TOML layout | B, a `[phase.acceptance]` table | 3-0 | none |
| D5-G2 | Verified-input form | A, one phase-level flag | 3-0 | a passing gate needs one check (1) |
| D5-G3 | OD-2 approval store | A, a grant-file row | 3-0 | none |
| D5-G9 | Who evaluates producer criteria | B, an implicit judge turn | 2-1 | applied below |
| D4-G3 | `Verdict` against `ReviewVerdict` | A, a new flat type | 3-0 | none |
| D4-G6 | When an `accept` counts | A, strict | 3-0 | none |
| D4-G8 | Form of `criteria[].evidence` | B, bundle references | 3-0 | check ids; `file:` rule (2) |
| D4-G9 | How the verdict is journalled | B, integer scores | 3-0 | none |
| D4-G11 | Judge output channel | A, JSON in the answer | 3-0 | none |
| D7-G1 | What a recipe is | A, one file, one settle | 3-0 | usable as the D5-G9 turn (1) |
| D7-G2 | How reviewers merge | C, synthesizer plus a host floor | 3-0 | none |
| D7-G3 | The review loop | A, ADW retry only | 3-0 | none |
| D7-G7 | The shipped persona set | A, three personas | 3-0 | `evidence` does not use the claim (2) |
| D7-G9 | Where recipes load from | A, a driver-side file loader | 3-0 | operator root only (2) |

### D6

**D6-G1.** The evidence digest is the SHA-256 of the canonical bytes of the attempt's `EvidenceBundle`, as 64 lowercase hex characters. Canonical bytes are the serde_json encoding of the tagged tuple. Fields keep declaration order. Every list in the bundle is sorted. Cite: ADR 0051 line 26, and `Hash32::sum` is SHA-256 (`crates/core/src/hash32.rs:46-49`).

```
evidence_digest = hex(sha256(json(("omp.adw.evidence-bundle.v1", EvidenceBundle))))
```

**D6-G2.** The context digest hashes a host-built record of the judge turn's inputs. The host builds it before `run_child`, from values it already holds. It works for a delegated judge. It records what the host composed, not what the provider received.

```
context_digest = hex(sha256(json(("omp.adw.judge-context.v1", JudgeContext))))
JudgeContext { assignment: Hash32, criteria: [{id, text}], evidence_digest: Str,
               persona: Option<Hash32>, system_prompt: Hash32,
               tools: [Str], reported: [Str],
               reviewer_verdicts: [{id, decision, verdict: Option<Hash32>}] }
```

`tools` and `reported` are sorted. `criteria` and `reviewer_verdicts` keep declaration order (RF-5). `reviewer_verdicts` is empty except for the synthesizer, whose context includes each reviewer's decision and the hash of its parsed verdict (D7-G2, RF-12). The system prompt and the tool roster are entries, so the digest covers D2's list (line 23) and the persona digest (line 256).

**RF-12, reviewer verdicts are hashed (amends D6-G2 and D7-G1).** A `reviewer_verdicts` entry becomes `{id, decision, verdict: Option<Hash32>}`. `verdict` is the SHA-256 of the canonical bytes of the reviewer's parsed `Verdict`:

```
verdict = sha256(json(("omp.adw.reviewer-verdict.v1", Verdict)))
```

The host renders the synthesizer's input from that parsed value only, never from the raw answer. It marks each reviewer's feedback and evidence as untrusted reviewer output. A reviewer listed as `unparseable` has no `verdict` and passes no text: the synthesizer sees only its id and `unparseable`. `Verdict` gains `Serialize`. The derive is additive. The parser's input does not change.

Test (RF-12): `context_digest_changes_when_reviewer_feedback_changes`. Two reviewer verdicts that differ only in `feedback` give different context digests. An unparseable reviewer adds no text to the synthesizer turn.

**D6-G3.** A judge context is fresh when the host creates a new session, composes the turn only from the `JudgeContext` inputs, and records the context digest. No input is read from a producer session. Freshness is established by construction and pinned by acceptance test 2. The digest records it. A delegated judge stays `unknown` with reason `context-unverified`, because the host cannot see that executor's context. Cite: C-1 line 244 and test 2 (line 141).

**D6-G4.** `EvidenceBundle` takes its fields from line 31 and its types from the driver (`crates/driver/src/verification/evidence.rs:105-148`). Two members required check ids, so `gate:<check id>` can resolve (D4-G8). RF-11 (after D4-G8) adds `files`. RF-5 (after D6-G7) fixes `version` at `1`.

```rust
pub struct EvidenceBundle {              // serde snake_case, deny_unknown_fields
    pub version: u32, pub phase: Str, pub attempt: u32,
    pub gate:      Option<GateSummary>,  // None: no policy in force
    pub diff:      Option<BlobRef>,      // {hash, size}; None: no work tree, never a failed diff (RF-4)
    pub artifacts: Vec<ArtifactRef>,     // {name, hash, size}, sorted by name
    pub claim:     BlobRef,              // the executor's final answer bytes
    pub files:     Vec<FileRef>,         // {path, hash, size}, sorted by path (RF-11)
}
pub struct GateSummary { pub verdict: GateVerdict, pub checks: Vec<GateCheck> }
pub struct GateCheck   { pub id: Str, pub receipt: Hash32 } // checks sorted by id
```

**Fix 1.** `GateVerdict` gains `Serialize` and `Deserialize`. It has no serde derive today (`crates/driver/src/verification/policy.rs:112-113`). The derive carries no rename, as on `InconclusiveReason` and `CheckOutcome` in the same file (`:32`, `:55`), so `verdict` encodes as `"Pass"`, `"Fail"` or `"Inconclusive"`. This is the smaller change: the file already imports serde (`:6`). A string field would need a new mapping, and the one that exists folds `Fail` and `Inconclusive` into `reject` (`crates/driver/src/adw/production.rs:793-795`).

**Fix 2.** `checks` lists only the declared checks whose disposition is `Passed` or `Failed`. Only those carry retained evidence (`policy.rs:85-97`). An observation's evidence is `Option<Hash32>` (`policy.rs:78`), and a check without it is `Inconclusive` (`policy.rs:265-267`). Such a check is not listed, so `receipt` stays a plain `Hash32` and no type changes. `verdict` still reports the result over every required check. A `gate:<check id>` reference to an unlisted check does not resolve (D4-G8).

**Fix 3, artifacts.** No code fills `artifacts`. A remote code phase materializes its result artifacts (`crates/driver/src/adw/remote.rs:93-112`), but no decision says those are the bundle's artifacts, and the artifact-collection contract is still gated (line 269). Until that contract is written, `artifacts` is the empty list, and an `artifact:<name>` reference does not resolve (D4-G8). The contract is listed under Still open.

**D6-G5.** The host collects the bundle after the phase ends. It takes the diff against `RunStart.workspace_head` (`crates/journal/src/runlog.rs:102-103`), the gate receipts from the evidence path (`evidence.rs:385-400`), and the executor's answer as the claim. One collector serves native and delegated executors. CI run ids stay with `ReportedCheck` (D6-G9). Two members dropped the hybrid promise. A later decision may add executor-supplied artifacts. This closure does not.

**Fix 3, diff.** The diff is run-cumulative. It compares the work tree at collection with `RunStart.workspace_head`, which the host reads once at run start (`crates/app/src/adw_cmd.rs:165-167`, `:182`). The journal records no head for a phase or an attempt. The diff therefore covers every phase that ran before collection, and a prompt that shows it says so. The bytes are the UTF-8 text of one git-format patch from `omp_vcs::Repo::diff_text` (`crates/vcs/src/lib.rs:142`). The options are: `base` is `workspace_head`, no `head`, no path filter, the default three context lines, and `binary = true` (`crates/vcs/src/types.rs:151-165`). That call compares the base tree with the index and the work tree (`crates/vcs/src/git/diff.rs:334-361`). A binary change is in the bytes as a `GIT binary patch` block. `diff` is the `BlobRef` of those bytes, and it is `None` when `workspace_head` is absent. RF-4 below rules on a failed diff and on untracked files.

**RF-4, diff errors and untracked files (amends D6-G4, D6-G5 fix 3 and D6-G6).** The host builds a bundle for every producing phase. If the diff call fails, the bundle cannot be built. A jj workspace is one such case: `omp_vcs` refuses a base diff there (`crates/vcs/src/lib.rs:260-261`). `diff` is `None` only when `workspace_head` is absent. It is never `None` for a work tree whose diff failed. When the bundle cannot be built, a phase that needs a judge settles `Rejected` with reason `evidence-uncomputable` and detail `diff` (D6-G6). A phase that needs no judge settles as before, and its settle has no `evidence_digest`. Untracked files enter the bundle through `files` (RF-11). The host lists them with `Repo::status_porcelain` and `UntrackedMode::All` (`crates/vcs/src/lib.rs:134`, `crates/vcs/src/types.rs:169-183`). Ignored files are not listed. The `diff` bytes stay the tracked-file patch of D6-G5. The judge prompt names each untracked path. Still open: a base diff for jj, and a per-phase base.

Tests (RF-4): `jj_workspace_rejects_judged_phase_as_evidence_uncomputable`; `untracked_file_enters_bundle_files_and_evidence_digest`.

**Fix 4.** An explicit `Review` phase builds no bundle of its own, because its final answer is the verdict and not a claim. It judges the phases it consumes. That is the set from which Slice B item 3 (line 289) reads the producer selector: the Review's selected inputs (`crates/driver/src/adw/production.rs:380-383`), each at the version the Review consumed. For each one, the judged bundle is the bundle of the producer attempt that settled that version, and the judged gate summary is the `gate` in that bundle. With one consumed producer, the `evidence_digest` in the Review's `JudgeContext` and on the Review's settle is that bundle's digest. This adds one case to D6-G11: a `Review` settle carries the digest it judged. A consumed producer whose settle has no `evidence_digest` leaves the digest uncomputable, and D6-G6 rejects. The Review's own required gates still run first (Slice A, line 284, and D7-G4). Open: `JudgeContext` holds one `evidence_digest`, and no code or decision says how the bundles of several consumed producers combine. The code combines only their independence findings, by the worst one (`production.rs:372-417`).

**D6-G6.** If the host cannot build the bundle or a digest for a phase that needs a judge, the phase settles `Rejected` with reason `evidence-uncomputable` (RF-4, RF-5). No judge turn runs. Cite: Slice A, lines 140 and 275. An absent field means not applicable. It is never a placeholder (line 278).

**D6-G7.** D6 governs the settle fields. ADR 0051 D3 names only the evidence digest and defers to this record. The fields below are additive on `adw.phase.settle@1`, optional, and skipped when absent. An older settle still replays. Exception (OV-4; provisional, C4): a settle that carries `operator_override` is journalled as `adw.phase.settle@2`, and no other settle is. Cite: line 284. Because D5-G9 is B, `judge` is written on the producing phase's settle when that phase had a judge turn. `JudgeRecord` holds the judge of record only: the built-in judge, or a recipe's synthesizer (D7-G2, fix 11).

```rust
pub evidence_digest: Option<Str>,         // 64 lowercase hex
pub evidence_blob:   Option<BlobRef>,       // {hash, size}: the hash equals evidence_digest, and the reference names the stored bundle, so that blob collection roots it (OV-9; provisional, C1, round 4, rows 7 and 15)
pub judge:           Option<JudgeRecord>, // absent when no judge turn ran (RF-3)
pub basis:           Option<Str>,         // "judge", "override", "gate" or "claim"; Accepted only (D5-G2, RF-6, OV-6)
pub reason:          Option<Str>,         // host rejection code; absent otherwise (RF-5)
pub operator_override: Option<Box<OverrideRecord>>, // present only when basis is "override" (OV-4)
pub struct JudgeRecord { pub executor: Str, pub route: Option<Str>, pub context_digest: Str }
```

**RF-5, fixed values.**

- `PhaseSettle` and `PhaseResult` gain `reason: Option<Str>`. It is additive and skipped when absent (line 284). The host sets it on every rejection it writes itself. A judge's own `reject` or `needs_human` leaves it absent. Gate rejections keep the verification report feedback (`production.rs:787-791`) and leave it absent.
- Settle reason codes:

| Code | Rule | `feedback` holds |
|---|---|---|
| `evidence-uncomputable` | D6-G6, RF-4 | `bundle`, `diff`, `evidence-digest` or `context-digest` |
| `unverified` | D5-G8, RF-6 | empty |
| `independence-required` | D5-G6, D5-G7 | `unavailable`, `false`, `unknown` or `absent` |
| `verdict-unparseable` | D4-G2 | the failed rule name (see RF-5a) |
| `accept-not-counted` | RF-2 | the criterion diagnostic |
| `reviewer-floor` | RF-9 | the blocking reviewer ids and decisions |
| `judge-excluded` | RF-13 | empty |

- Run-level reasons, not settle reasons: `unverified-input: <phase>` (RF-6) and `recipe-invalid: <rule>` (RF-8).
- D4-G2 rule names: `not-one-object`, `missing-field`, `wrong-type`, `unknown-decision`, `empty-feedback`, `score-out-of-range`, `empty-criterion-id`, `duplicate-criterion-id`, `unknown-key`. RF-5a (after this list) amends the list to eleven names and says how the variants of the parser's typed error map to them. The host maps the variant to the name. The parser's input does not change.
- `EvidenceBundle.version` is `1`. The `files` list of RF-11 is part of version 1. A bundle with another version does not parse.
- `JudgeContext.criteria` is in the order of the phase's `criteria` list. Ids are unique (D5-G1).
- `JudgeContext.reviewer_verdicts` is in the order of the recipe's `reviewer` list, not in completion order.
- A reviewer whose answer is missing or fails D4-G2 is listed with `decision = "unparseable"`. The other decision strings are `accept`, `reject` and `needs_human` (D4-G1).

RF-5 amends D6-G1, D6-G2, D6-G4, D6-G6, D6-G7, D4-G2 and D7-G2. Tests (RF-5): `host_rejection_reasons_use_fixed_codes_in_reason_field`; `judge_context_orders_criteria_and_reviewers_by_declaration`; `unparseable_reviewer_listed_as_unparseable`; `evidence_bundle_and_judge_context_digest_golden_vectors`. The last one also closes the non-blocking "D6 digest golden vectors" item of the readiness review.

**RF-5a (2026-12-24, amends RF-5 and D4-G2; EGM council under the owner's delegation).** D4-G2 has eleven rule names: `not-one-object`, `missing-field`, `wrong-type`, `unknown-decision`, `empty-feedback`, `score-out-of-range`, `empty-criterion-id`, `invalid-criterion-id`, `duplicate-criterion-id`, `unknown-key` and `duplicate-key`. A criterion entry that is not an object fails `wrong-type`. A repeated key fails `duplicate-key`, also when D4-G3 does not list the key. A criterion id that is not empty and does not match `[a-z0-9-]+` fails `invalid-criterion-id`. The host maps each `VerdictParseError` variant to one name by an exhaustive match. A new variant does not compile until it has a name. The `verdict-unparseable` feedback is the rule name only: no key, no criterion index, no parser sentence. This closes the diagnostic's size bound and fields, which D4-G2 left open (CR-R3).

**D6-G8.** The judge's identity is the executor that ran the judge turn (`native` or a delegated executor id) and the dispatched route (`provider/model`). It is labelled dispatched. The served model is not recorded until the host has an input for it. Cite: O2a line 52 and Slice B items 1 and 4 (lines 278, 281). A delegated judge has no route, so `route` is absent.

**D6-G9.** `EvidenceBundle` sits above the driver types and replaces none of them. `gate.checks[].receipt` is an `EvidencePublication.identity`. `gate.verdict` is the reducer's `GateVerdict`. A `ReportedCheck` is never in `gate` and never in the evidence digest. Reported items shown to the judge enter the context digest as the labelled `reported` list. The carrier of that label stays a slice 4 decision. Cite: VerificationIR Q1, line 106, and admission rules 2 to 4 (lines 127 to 129).

**D6-G10.** The claim is hashed into the bundle and never shown to the judge. The judge prompt names consumed phases and versions only. This holds for the implicit judge turn and for every recipe reviewer. Cite: D2 line 23.

**D6-G11.** `judge` is present when a judge turn ran (RF-3). Under D5-G9 that phase may be a `Review` phase or a producing phase that declared criteria. `evidence_digest` is present whenever the host built a bundle. Acceptance test 5 applies to settles that have a judge. Line 279 is read as this rule. A producing phase keeps the judge fields absent only when no judge turn ran (RF-3).

**RF-3 (amends D6-G11 and the D6-G7 comment).** The sentence "`judge` is absent for a `Code` phase, a claim-accepted phase with no criteria, and a gate-only rejection" is replaced. `judge` is present when a judge turn ran, including when its answer did not parse. It is absent when no judge turn ran: a producing phase with no criteria, a phase accepted on an honored claim alone (`basis` `claim`; an override settle had a judge turn and carries `judge`, OV-4), a phase rejected by a gate before the turn (D7-G4), a phase rejected because the bundle or a digest could not be computed (D6-G6), and a phase whose judge was excluded (RF-13). The phase kind does not decide it. A `Code` phase that declares criteria gets a judge turn (D5-G9) and its settle carries `judge`. When the answer did not parse, `criteria`, `confidence` and `probability` are absent (D4-G9).

Test (RF-3): `code_phase_with_criteria_records_judge_on_settle`, with a second case where the judge answer is unparseable and `judge` is still present.

**D6-G12.** The stale cites and the Slice B landing are listed under Cite corrections. The legacy `independent` field is still always `None`.

### D5

**D5-G1.** New acceptance keys sit in a `[phase.acceptance]` table. `accept_on_claim` stays a flat key, so existing files and the digest golden vector stay valid. A criterion id is unique in the phase and matches `[a-z0-9-]+`. (CR-R1: KEEP.) The table has two more optional keys: `verified_inputs` (D5-G2) and `recipe` (CR-D4, D7-G1).

```toml
[[phase]]
name = "implement"
[phase.acceptance]
required_gates = ["unit-tests"]
require_independent = true
criteria = [{ id = "c1", text = "Every new public item has a doc comment." }]
```

**D5-G2.** An input is verified when its producer settled `Accepted` with `basis` `gate` or `judge`. `claim` and `override` are not verified (OV-6). `basis` is recorded on the producer's settle, which is where a judge Accept lands under D5-G9. The key is `verified_inputs = true` in `[phase.acceptance]`. It covers every input of the phase. It cannot be named `requires`, because that key is the posture requirement (`crates/driver/src/adw/definition.rs:401-402`). One member added a limit: `basis` is `gate` only when at least one admitted required check passed. A policy that passes with no check does not verify an input. RF-6 (after D5-G8) fixes the `basis` order and what the host does with an unverified input.

**D5-G3.** The OD-2 store is its own table, `[[adw_claim_approval]]`, in the operator grant file `<data>/ext/grants.toml` (`crates/ext/src/trust.rs:40-43`). It is never an extension grant (CR-D2). It reuses that file's loader and lock (`GrantsFile::read`, `trust.rs:496`, and the locked read-modify-write, `trust.rs:574-579`). It does not take the file's location as proof of trust. The writer is a new `omp adw approve <workflow>` (CR-R4: KEEP). That command is the approval path line 267 names. The approver is the operator (line 230). Amended 2026-12-25 (OV-2): per-case override approvals are a second table, `[[adw_override_approval]]`, in their own file, `<data>/adw/override-approvals.toml`, with their own lock (provisional, round 4, row 10, Fix B). Every rule below for `[[adw_claim_approval]]` applies to it, and the canonical path of that file is checked at write and at read like the store path. The writer refuses the rows that OV-2 and OV-3 name.

```toml
[[adw_claim_approval]]
workspace = "/abs/project"
workflow = "ship"
definition_digest = "<64 hex, no prefix>"
approver = "<operator principal>"
granted_at = "<timestamp>"
```

Rules for the table (CR-D2, fix 5):

- `definition_digest` is the bare hex of `WorkflowDefinition::digest()` (`crates/driver/src/adw/definition.rs:227`). It has no `sha256:` prefix. A row matches a run only when the canonical workspace root, the workflow name and this digest are all equal to the run's.
- `approver` is the authenticated operator principal. A caller-supplied string does not count. The grant file's existing `granted_by` is a channel, not a person (`crates/ext/src/workspace_trust.rs:66-75`). No text defines how the principal is authenticated. That is open, and the approval writer waits on it (Order of work).
- The canonical store path and its existing ancestors must be outside the workspace and every project-writable path. Symlinks are resolved first, and a configured data root counts (`OMP_DATA_DIR`, `crates/core/src/dirs.rs:244-248`). The check runs when the store is written and when it is read. A store inside the workspace is rejected, not moved.

**RF-10, reserved for the owner.** The council did not decide finding 10, that the approval store is forgeable. D5-G3 above is unchanged. Until the owner answers RF-10, an OD-2 approval is not honored. A phase that relies on `accept_on_claim` then has no honored claim, and D5-G8 governs it. This hold is not an answer to RF-10. It is not a council ruling, and it does not choose among the RF-10 options. It was written on the instruction for this update. Its reason is finding 10: a producer that runs as the operator's OS user can write the approval table, and `approver` is a plain string. The owner's question and options A to D are in "Council decisions of 2026-12-24 on the re-review findings" at the end of this file.

**D5-G4.** The definition digest is `WorkflowDefinition::digest()`, the SHA-256 of the workflow file text as bare hex (`definition.rs:227`, fix 5), journalled as `RunStart.workflow_digest`. The host loads the definition once, before the first dispatch, and a resume refuses a changed definition before any phase runs. Any edit voids the approval. Scope in O1 option B is the tuple of canonical workspace root, workflow name, and definition digest. Persona and recipe files are outside this digest. Cite: `definition.rs:98-102` and `resume.rs:167`.

**D5-G5.** `accept_on_claim` is a per-phase key in `.omp/workflows/<name>.toml`. "The workflow says so" (D5) and "the project file may declare it" (OD-2) both mean that key. One approval covers every such phase in that file, and no other revision of it. An honored claim accepts a phase on its own (`basis` `claim`) only when that phase declares no criteria and no required gates (D5-G8, CR-D3). On a phase that declares criteria, an OD-2 approval has no effect on the judge's decision. An override comes only from a per-case approval for one attempt (OV-2), a separate table in its own file that needs no `accept_on_claim` (PROVISIONAL (owner holds), O3). Revised 2026-12-25 after the owner overturned D3. Cite: `definition.rs:37-40` and line 221.

**D5-G6.** Until D6 defines the context digest and an independent value is added, no verdict can be recorded as independent. Every Accept under `require_independent` rejects, including the implicit judge turn. A workflow that declares the key still loads, and each rejection names this reason. Cite: test 8 (line 147) and `runlog.rs:188-199`.

**D5-G7.** `require_independent` is satisfied only by a recorded value of independent. `false`, `unknown`, and an absent record all reject. Cite: O2b line 53 and test 8 (line 147). On the implicit judge turn the producer is the phase itself, so the host always computes a record.

**D5-G8.** Line 29 is read as follows. A producing phase with no criteria, no passing gate, and no honored `accept_on_claim` settles `Rejected`. `Unverified` is the reason, not a state. No `SettleStatus` variant is added. A judge Accept on the phase's declared criteria counts as verification. Two members required both sentences. Cite for the rejection: O1 line 48 and test 6 (line 145). Amended 2026-12-25 (OV-6): a judge `reject` or `needs_human` that an approval overrode is not verification. That phase settles `Accepted` with `basis` `override`. The override accepts it, not the claim.

**RF-6, `basis` and unverified inputs (amends D5-G2, D5-G8 and D6-G7; amended 2026-12-25 by OV-6).** `basis` is written only on an `Accepted` settle. It is the first of these that applies:

1. `judge`: a judge `accept` counted (D4-G6, RF-9).
2. `override`: a per-case approval overrode the judge's `reject` or `needs_human` (OV-1 to OV-6).
3. `gate`: the mandatory gates passed (D5-G10), and at least one admitted required check passed.
4. `claim`: an honored `accept_on_claim` on a phase with no criteria and no required gates (CR-D3).

In D5-G8, a passing gate is item 3. `override` comes before `gate`, so a phase whose gates passed and whose judge rejection was overridden still has `basis` `override` and is not verified (OV-6). A policy that passes with no admitted check is not a passing gate. A producing phase with no criteria, no honored claim, and only such a policy settles `Rejected` with reason `unverified`.

An input is unverified when its producer's settle has `basis` `claim` or `override`, or has no `basis`. A settle written before `basis` existed has none. Before the host dispatches a phase with `verified_inputs = true`, it checks every selected input. If one is unverified, the host dispatches nothing for that phase. It halts the run with reason `unverified-input: <producer phase>`, on the halt path the engine uses when no phase can proceed (`crates/driver/src/adw/mod.rs:574-578`). The phase gets no settle and spends no attempt.

Tests (RF-6): `basis_precedence_is_judge_then_override_then_gate_then_claim` (renamed 2026-12-25 from `basis_precedence_is_judge_then_gate_then_claim`, OV-6); `zero_check_policy_is_not_a_passing_gate`; `verified_inputs_halts_before_dispatch_on_unverified_input`. The last one also closes the non-blocking D5-G2 test item of the readiness review.

**CR-D3, an honored claim (rewritten 2026-12-25; the owner overturned the council ruling, "Owner decision of 2026-12-25 on D3").** A producing phase is accepted on its completion claim alone, with `basis` `claim`, only when it declares no criteria and no required gates, the workflow sets `accept_on_claim`, and OD-2 honors it (D5-G3). When the phase declares required gates and no criteria, the gates decide (D5-G10), and a claim adds nothing. When the phase declares criteria, the judge turn always runs (D5-G9). A judge `accept` that the host counts settles with `basis` `judge`. A judge `reject` or `needs_human` is discretionary: when it ended the run, a per-case approval for that attempt overrides it, and the phase settles `Accepted` with `basis` `override`, `verdict` `override` and an `operator_override` record (OV-1 to OV-9). Every other rejection stands: a mandatory gate that did not pass (OD-2), and every rejection the host wrote with an RF-5 reason code. Both the claim and the judge's record stay on the settle: the claim in the bundle (D6-G4, D6-G10), the judge's criteria, scores and feedback unchanged (RF-1). An override never makes evidence verified (OV-6). Until RF-10 is answered with option C or D, no approval is honored, so no override is exercised and the judge's decision stands (OV-9).

**Fix 7, test 6.** Acceptance test 6 (line 145) names only the gate and the claim. It predates D5-G9. It is read with D5-G9 and D5-G2: a producing phase with no passing gate, no judge Accept on its declared criteria, and no honored `accept_on_claim` is rejected, and a rejected phase satisfies no dependency. A phase accepted with `basis` `gate` or `judge` satisfies a dependency that requires verified input. A phase accepted with `basis` `claim` does not. Line 145 is not edited. The test is written to this reading. Amended 2026-12-25 (OV-6): a phase with criteria whose judge `reject` or `needs_human` was overridden has no judge Accept and has an override. The override accepts it, and its `basis` is `override`. Like `claim`, `override` does not satisfy a dependency that requires verified input.

**D5-G9.** The host dispatches a judge turn after a producing phase that declares criteria, inside the same attempt, in a new session. It dispatches that turn when the required gates passed, or when no policy is in force and the phase declares no `required_gates` (D5-G10, fix 6). The judge is the built-in structured judge, or the recipe that `[phase.acceptance].recipe` names (CR-D4, D7-G1), so a phase with criteria is always judged. The phase's settle carries the producer's outcome and the judge's verdict. When criteria exist, `accept_on_claim` never skips this turn. The judge's `reject` or `needs_human` stands unless a per-case approval overrides it under OV-1 to OV-9. An override does not skip the turn, waive a gate or change the judge's record (revised 2026-12-25: the owner overturned CR-D3; CR-R2 still holds for the turn itself). With no criteria there is no judge turn, and D5-G8 governs. The host enforces D8: it does not reuse the producer's session, and it does not assign as the judge the producer's delegated executor or the delegated executor of a dependency. RF-13 (after CR-D1) fixes the exclusion key, the input closure and the rejection. An explicit `Review` phase stays valid. It settles its own verdict. It does not stand in for this turn. Vote: 2 to 1. Amended 2026-12-25 (round 4, row 13, provisional, 3 to 0): the judge turn runs with a read-only posture, and a test proves it (`judge_turn_cannot_write_the_work_tree`), because a judge that writes changes the tree that `evidence_digest` describes and makes the A5 check of OV-1 refuse every override. `phase_posture` ignores the phase kind today (`crates/driver/src/adw/production.rs:680-691`), so a `Review` runs with the host's posture. Opus adds that D5 lists the judge's tool roster, and Sonnet allows re-running A5 after the judge turn as the alternative.

**CR-D1, `native` judging `native`.** A `native` judge may judge a `native` producer. `native` names an executor kind, not an independent actor. The judge runs as its own invocation, in a new session with no producer conversation, with read-only authority. D8 stays in force: the producer's executor and the delegated executors of dependencies stay excluded (RF-13 wording; the ruling said "the dependency executors"), and a new session does not admit an excluded executor. Acceptance test 10 (line 149) is read with this rule: for the kind `native`, the test passes when the judge's invocation and session are not the producer's. RF-13 below names the `native` dependency case. Model independence is checked on its own under C-1: an unknown or same-model result counts under OD-3 unless the phase set `require_independent`.

**RF-13, the D8 exclusion key (amends D8 and CR-D1).** D8 compares executor identities. A delegated executor's identity is its executor id. A `native` executor's identity is its session. The model route is not part of the key: a shared route is an independence finding under C-1 and OD-3, not an exclusion. For a judged phase, the excluded set is its producer and the assigned executor of every phase in its input closure: its selected inputs, their inputs, and so on. A delegated judge whose id is in the set is excluded. A `native` judge is excluded only when its session is in the set. A new session never is. So a `native` judge may judge work whose producer or dependency ran `native`, in a new session. CR-D1 now names the dependency case. The host checks before dispatch. It does not replace an excluded judge with another executor. The phase settles `Rejected` with reason `judge-excluded`. The rule applies to the implicit judge turn, to each recipe participant (D7-G8), and to an explicit `Review` phase. Acceptance test 10 (line 149) is read with this rule and covers the dependency case. In CR-D1 and council D1, "the dependency executors" reads "the delegated executors of dependencies" (D5-G9).

D8 itself (line 35) is not edited. It is read with this rule.

Test (RF-13): `d8_exclusion_keys_on_delegated_id_and_native_session`. A delegated judge equal to a transitive dependency's executor rejects with `judge-excluded`. A `native` judge in a new session judges a `native` producer with a `native` dependency. The same route as the producer is admitted and recorded as not independent.

**CR-D4, judge route.** The judge's route is the first of these that is set: the authoritative `--model`, the recipe participant's `route`, `@judge`, `@slow`. The built-in judge has no recipe route. The independence policy applies to every participant (D7-G8).

**D5-G10.** A mandatory verification gate is every required check of the verification policy in force. A phase's `required_gates` add to that set and never remove from it. With a policy, a failed, inconclusive, or unevaluable gate rejects before any judge turn. Cite: D1 line 19 and line 230. This reading does not name a security-gate source. That source is open (PROVISIONAL (owner holds): the council did not agree, and OV-1 item 4 states both readings). Fix 6: a `required_gates` entry is unevaluable, and so rejects, in two cases: no policy is in force, or the entry names an id that the policy in force does not declare. Ids match exactly, with no normalization (`crates/driver/src/verification/policy.rs:25-26`).

**D5-G11.** Lines 12 and 248 cite `production.rs:341-353`. The selector is at `:364-370` and `:419-431`. The `--model` check runs after the definition loads and before the first dispatch, on start and on resume (CR-R5: KEEP). If the model is explicit and any phase declares `require_independent`, the run fails and dispatches nothing. Cite: C-2 line 250 and test 9 (line 148). The check needs the D5-G1 key first (line 284).

### D4

**D4-G1.** `decision` is `accept`, `reject`, or `needs_human`. The key `feedback` is required on every decision, and its value is a string (fix 8). It may be empty only when the decision is `accept`. On a non-accept it is the next attempt's correction. `needs_human` settles as a rejection until a Run state exists. Its settle string is `needs-human`. The wire form is one JSON object, validated field by field, as `parse_review_verdict` does. Cite: D1 line 20 and C-5 line 266. The field set is D4-G3.

**D4-G2.** An answer is unparseable, and rejects, when it is not exactly one JSON object, a required field is missing or has the wrong type, `decision` is not one of the three values, `feedback` is empty on a non-accept, `confidence` or `probability` is outside 0 to 1 or non-finite, a criterion id is empty or repeated, or the object or a criterion entry has a key that D4-G3 does not list (CR-R3: REVERSED). The rejection feedback is a bounded diagnostic that the host writes. It names the failed rule. It does not echo the raw answer, which is untrusted judge output (line 265). RF-5a fixes the eleven rule names and makes the feedback the rule name only. RF-5 (after D6-G7) names the settle reason `verdict-unparseable`. Cite: line 27 and test 4 (line 143).

**D4-G3.** `Verdict` is a new flat type in `omp-review`. `ReviewVerdict` is unchanged. A conversion maps `correct` to `accept` and any other value to `reject`, and maps `explanation` to `feedback`. Line 269 is read as that conversion, not as new fields on `ReviewVerdict`. The C-1 record is not in this wire form (D4-G7).

```json
{"decision":"reject","feedback":"c2 is unmet: no test covers the error path.",
 "criteria":[{"id":"c1","met":true,"evidence":["gate:unit-tests"]},
             {"id":"c2","met":false,"evidence":[]}],
 "confidence":0.8,"probability":null}
```

**Fix 8.** The Rust form follows. `decision`, `feedback` and `criteria` are required keys. `confidence` and `probability` are optional: an absent key and `null` both give `None`, so the `"probability":null` above is valid. In a criterion entry, `id`, `met` and `evidence` are all required. No other key is allowed at either level (CR-R3). The conversion from `ReviewVerdict` gives an empty `criteria`, carries `confidence` over, and leaves `probability` as `None`.

```rust
// omp-review; derives Clone, Debug, PartialEq, as ReviewVerdict does (lib.rs:107);
// RF-12 adds Serialize
pub struct Verdict {
    pub decision:    Decision,              // "accept" | "reject" | "needs_human"
    pub feedback:    Str,                   // empty only on accept (D4-G1)
    pub criteria:    Vec<CriterionVerdict>, // may be empty (D4-G6)
    pub confidence:  Option<f64>,           // finite, 0 to 1 (D4-G10)
    pub probability: Option<f64>,           // finite, 0 to 1 (D4-G10)
}
pub enum Decision { Accept, Reject, NeedsHuman }
pub struct CriterionVerdict { pub id: Str, pub met: bool, pub evidence: Vec<Str> }
```

**D4-G4.** Lines 91 and 171 cite `lib.rs:82-110`. The range is `:87-115`. Line 269 cites `lib.rs:101-110`. The range is `:106-115`. `FindingDetails` is `:87-104`. `ReviewVerdict` is `:106-115`. `parse_review_verdict` is `:165-173`.

**D4-G5.** The dead `VerdictDecision` and `Verdict` (`production.rs:976-999`) are removed in the D4 slice. They are not the D4 type: they have no criteria, and `independent: bool` can hold `true`, which Slice B forbids. Cite: line 278. The line 171 cite `production.rs:880-889` is now `phase_prompt`.

**D4-G6.** The host counts an `accept` only when every declared criterion id appears once, with `met: true` and non-empty evidence, and every evidence reference resolves. An unknown id rejects. A phase that declares no criteria accepts with an empty list. Gates still come first (line 20). Cite: line 27. RF-1 (after D4-G8) defines a satisfied criterion. RF-2 below defines the settle when this check fails.

**RF-2, host refusal of an accept (amends D4-G6 and D4-G9).** When the judge returns `accept` and the D4-G6 check fails, the phase settles `Rejected`. The settle `verdict` is `reject`. `verdict` holds the decision the host settled, as the gate path writes it today (`production.rs:793-795`). The settle `reason` is `accept-not-counted` (RF-5). The judge's answer stays on the settle: `criteria` keeps its `met` values (RF-1), and the judge record and scores are written (D6-G7, D4-G9). The `feedback` is written by the host. It lists each declared criterion id that failed, with one cause: `missing`, `unmet`, `no-evidence` or `unresolved`. It gives the number of unknown ids and does not echo them. It does not echo the judge's feedback or any evidence string. Its size bound is the CR-R3 bound. This `feedback` is the next attempt's correction (D4-G1).

Test (RF-2): `host_refuses_accept_with_unsatisfied_criteria_and_writes_diagnostic`. It has cases for a missing id, `met: false`, empty evidence, an unresolved reference and an unknown id. Each settles `Rejected`, with `verdict` `reject`, `reason` `accept-not-counted`, and a feedback that contains no judge text.

**D4-G7.** The judge does not report its own independence. The host computes the C-1 record and stores it beside the verdict, on the phase result and on the settle entry. Line 269 is read as that settled record, not as a field the judge emits. This section amends that reading of line 269. One member required the amendment. The field set stays Slice B's until a canonical taxonomy serialization exists. The line 245 fields return then. Cite: D2 line 23 and lines 278, 279, and 286. This reading rests on the provisional Slice B amendment (line 275).

**D4-G8.** `evidence` is a list of references into the bundle. The host resolves each one. An unresolved reference makes the criterion not satisfied (RF-1). Two members required the check ids in D6-G4, and a rule for `file:`.

- `gate:<check id>` resolves against `GateSummary.checks`. Only a check with a receipt is listed (D6-G4, fix 2).
- `artifact:<name>` resolves against `artifacts`. That list is empty until the artifact-collection contract exists, so this form does not resolve yet (D6-G4, fix 3).
- `diff` resolves when `diff` is present.
- `file:<path>:<line>` resolves against the `files` list of the bundle (RF-11, which refines CR-R6: REVISE). RF-11 below gives the rule. It replaces the earlier rule of this bullet, which resolved against the live tree, took the digest at resolution, and kept it out of the evidence digest. The settle stores the reference with the matched digest (D4-G9). A reference that does not resolve leaves the criterion not satisfied (RF-1).

**RF-1, `met` source (amends D4-G8 and D4-G9).** The `met` stored on the settle is the value the judge returned. The host does not change it. The host records its own result for each reference. `EvidenceRef` gains `resolved: bool`. A criterion is satisfied when `met` is true, `evidence` is not empty, and every reference has `resolved: true`. In D4-G8, "makes the criterion unmet" reads "makes the criterion not satisfied". D4-G6 counts satisfied criteria. The parser does not resolve references. The host resolves them after the parse.

```rust
pub struct EvidenceRef { pub reference: Str, pub resolved: bool, pub digest: Option<Str> }
// digest: a `file:` reference that resolved (RF-11); absent otherwise
```

Test (RF-1): `criterion_record_keeps_judge_met_and_host_resolution`. A judge returns `met: true` with one unresolved reference. The settle stores `met: true` and `resolved: false`, and the accept does not count.

**RF-11, `file:` binds to the bundle (amends D4-G8 and D6-G4; refines CR-R6).** The host captures file digests when it builds the bundle, not when it resolves a reference. `EvidenceBundle` gains one member:

```rust
pub files: Vec<FileRef>, // {path, hash, size}, sorted by path
```

`files` lists every path that the diff adds or changes, and every untracked file that is not ignored (RF-4). A path is relative to the workspace root and uses `/`. A deleted path is not listed. `hash` is the SHA-256 of the bytes the host read at collection. `files` is inside the evidence digest. A `file:<path>:<line>` reference resolves only when all of these hold: the canonical path is inside the canonical workspace root; it equals the `path` of a `files` entry; the file's bytes now have that entry's `hash`; and the line is in range. Every other `file:` reference does not resolve, including a file the diff does not touch. `EvidenceRef.digest` copies the matched `hash`. This replaces the D4-G8 rule that the digest is taken at resolution and kept out of the evidence digest. Residual risk: a write and its revert, both between collection and resolution, are not detected. Only producer write isolation closes that (RF-10).

RF-11 does not say where `files` sits among the bundle's fields, and field order is part of the canonical bytes (D6-G1). The D6-G4 block puts it last. The golden vector of RF-5 pins the order.

Test (RF-11): `file_reference_resolves_only_against_bundle_files`. A changed file resolves. A file edited after collection does not. An unchanged file does not. A symlink out of the root does not. An untracked file resolves.

**D4-G9.** The settle entry embeds `criteria`. It does not repeat the decision (fix 9): the existing `verdict: Option<Str>` is the decision string (`crates/journal/src/runlog.rs:299-304`) and stays the only one. It holds the decision the host settled (RF-2). `confidence` and `probability` are integers per thousand, so `PhaseSettle` and `PhaseResult` keep `Eq`. The fields are additive and skipped when absent (line 284). Cite: line 39. The shape:

```rust
// additive on PhaseSettle (runlog.rs:290-331), beside the D6-G7 fields; each is
// #[serde(default, skip_serializing_if = "Option::is_none")]
pub criteria:    Option<Vec<CriterionRecord>>, // absent when no verdict was parsed
pub confidence:  Option<u16>,                  // per thousand, 0 to 1000
pub probability: Option<u16>,                  // per thousand, 0 to 1000
pub struct CriterionRecord { pub id: Str, pub met: bool, pub evidence: Vec<EvidenceRef> }
pub struct EvidenceRef { pub reference: Str, pub resolved: bool, pub digest: Option<Str> } // RF-1
// digest: a `file:` reference that resolved (RF-11); absent otherwise
```

`met` is the value the judge returned (RF-1). A score is the value times 1000, rounded to the nearest integer. `PhaseResult` (`crates/driver/src/adw/mod.rs:43-58`) gains the same three fields. Both also gain `reason` (RF-5).

**D4-G10.** `confidence` and `probability` are optional, finite, and within 0 to 1. Neither changes acceptance. `decision` alone governs. Core defines no threshold. An adapter that turns a score into a decision does so before it returns the `Verdict`. Cite: line 74 and line 269.

**D4-G11.** There is no first-word fallback. After the D4 slice, an answer without the JSON object is unparseable and rejects. Cite: lines 27 and 143. The judge writes one JSON object in its final answer. The host parses that answer. The same channel serves an explicit `Review` phase, the implicit judge turn, and a delegated judge. Fix 10: `phase_prompt` changes in the D4 slice. Its `Review` suffix asks today for `ACCEPT` or `REJECT` on the first line (`crates/driver/src/adw/production.rs:912-917`). It becomes the instruction to answer with the one JSON object of D4-G3. The same instruction ends the prompt of the implicit judge turn and of each recipe participant.

### D7

**D7-G1.** A recipe is a file the host expands into one judge step of a phase attempt. The step is several sessions, one for each reviewer and one for the synthesizer, and it settles once (fix 11). The council table and D5-G9 call this step the judge turn. A phase names a recipe with the optional key `[phase.acceptance].recipe` (CR-D4). Without the key, the step is one built-in structured judge. One member required that this step also be the D5-G9 judge turn. The same file may be named by an explicit `Review` phase. Each reviewer returns a `Verdict`. The synthesizer receives the criteria and those verdicts, not transcripts. The host renders them from the parsed values only and marks them untrusted (RF-12). Paths have one explicit base, the recipes root of D7-G9 (CR-R7: REVISE). The `recipe` key holds a recipe name, not a path (RF-8). Every `persona` path is relative to the root the recipe was read from (RF-7). After canonicalization, with symlinks resolved, each path must still be inside the root, or the load rejects. The council required one base and did not name it. This text names the recipes root. With RF-7 that is the root the recipe was read from. `route` is optional. An omitted route follows the CR-D4 order (D5-G9).

```toml
name = "review-loop"
version = 1
reviewer = [{ id = "criteria", persona = "personas/criteria.md", route = "@judge" }]
synthesizer = { persona = "personas/synthesizer.md" }
```

**RF-8, recipe file rules (amends D7-G1).** A recipe file is TOML. An unknown key rejects at every level, as in CR-R3.

- `name`: required. It matches `[a-z0-9-]+` and equals the file name without `.toml`.
- `version`: required integer. It must be `1`.
- `reviewer`: required list with at least one entry. Each entry has `id` (required, matches `[a-z0-9-]+`, unique in the file), `persona` (required, a relative path) and `route` (optional).
- `synthesizer`: required table. `persona` and `route` are optional. With no `persona`, the synthesizer gets the built-in judge instruction, and its `JudgeContext.persona` is absent. The shipped recipe sets no synthesizer persona, so the shipped set stays three personas (D7-G7).
- `[phase.acceptance].recipe` holds a recipe name, not a path. It matches `[a-z0-9-]+`. The host reads `<root>/<name>.toml` from the RF-7 roots. A phase other than `Review` that names a recipe and declares no criteria fails to load, because it has no judge turn (D5-G9).
- The host loads every named recipe and every persona when the definition loads, before the first dispatch, on start and on resume. This is the D5-G11 point. A failure fails the run before any dispatch, with reason `recipe-invalid: <rule>`. The host keeps the bytes it read and uses them for the whole process. The persona digest (D7-G6) is the digest of those bytes.

Application note: the example above sets a synthesizer persona. RF-8 allows that in a recipe file, but the shipped recipe sets none. The example was not changed.

Test (RF-8): `recipe_file_rules_reject_at_definition_load`. It has one case each for a bad name, a name that differs from the file, `version = 2`, an empty `reviewer` list, a duplicate reviewer id, an unknown key, a missing synthesizer table, a path outside the root, and a recipe on a phase with no criteria.

**D7-G2.** The synthesizer is the judge of record. ADW settles its `Verdict`. The reviewers' verdicts are inputs in its context digest. The host applies a floor, which RF-9 below defines. One judge of record keeps D6's identity, route, and digests on one settle, including the producing phase's settle. Fix 11: `JudgeRecord` holds the synthesizer's executor, route and context digest. Of the reviewers it holds only their decisions and the hashes of their parsed verdicts, inside that digest (RF-12). Where each reviewer's executor and route are recorded is open.

**RF-9, the floor covers `needs_human` (amends D7-G2).** The synthesizer's `accept` counts only when every reviewer returned a parsed `accept`. A reviewer `reject`, `needs_human` or `unparseable` blocks it. A blocked accept settles `Rejected` with reason `reviewer-floor`. Its `verdict` is `needs-human` when any reviewer returned `needs_human`, and `reject` otherwise. Its `feedback` lists each blocking reviewer id and its decision. It does not echo reviewer feedback. The floor runs before the D4-G6 check. A synthesizer `reject` or `needs_human` stands as returned. It also cannot be overridden when any reviewer returned `needs_human` or `unparseable` (OV-1 item 2; provisional, round 4, row 5, split 2 to 1).

Test (RF-9): `reviewer_floor_blocks_accept_on_reject_needs_human_or_unparseable`. It also closes the non-blocking D7-G2 floor test item of the readiness review.

**D7-G3.** A recipe has no internal loop. One pass runs per phase attempt. A reject returns to the producer through `on_reject` and the attempt budget. An unparseable reviewer or synthesizer answer counts as a reject (lines 27 and 143). A host stop settles the phase `Failed` (`runlog.rs:182-183`).

**D7-G4.** D7 is read as naming the gate-first rule of D1. The host evaluates required gates before it dispatches any judge turn, including the implicit turn and the recipe's reviewers. A failed, inconclusive, or unevaluable gate rejects the phase. No reviewer output is read. Cite: lines 19, 20, and 140, and Slice A line 284.

**D7-G5.** Line 33 is read as follows. An operator may replace the personas and the recipe from the operator layer, or from an extension root outside the workspace. A project path cannot supply them. A path a producer can write cannot supply them. One member required the workspace limit. Cite: C-3 line 255.

**D7-G6.** The persona digest is the SHA-256 of the persona file bytes. It is the `persona` entry of the judge context (D6-G2). The recipe ships after the D6 digests. A recipe verdict settled before then records `unknown` with reason `context-unverified`. Cite: C-3 line 256 and C-1 line 244.

**D7-G7.** The four names in line 33 are EGM's personas and are not the shipped set. Cite: C-3 line 253 and O3a line 57. The shipped set is three original personas. Two members required the `evidence` wording, because the judge never sees the claim (D6-G10).

- `criteria`: each declared criterion against its evidence references.
- `evidence`: the gate output and the diff support each criterion. It does not use the claim.
- `scope`: the diff does no more and no less than the assignment.

**D7-G8.** Every reviewer and the synthesizer is its own judge session (fix 11): a new session, no producer conversation, no other reviewer's conversation, the read-only tool allowlist, and D8's exclusion. The verdict's independence is the worst finding over all of them against each producer the turn judges. Any not-independent finding wins, otherwise any unknown finding wins. Two reviewers on the same model are not labelled independent of each other. Cite: D2 line 23, O3b line 58, and C-1 line 246. D8's exclusion is read with CR-D1 and RF-13 (D5-G9): a `native` reviewer or synthesizer may judge a `native` producer, in its own invocation and a new session. The independence policy applies to every participant (CR-D4).

**D7-G9.** The loader reads `<config_dir>/adw/recipes/` (`crates/core/src/dirs.rs:91-100`). RF-7 below adds the operator-installed extension roots as a second kind of root, which is not built until its resolution is traced. Fix 11: `OMP_CONFIG_DIR` can place `config_dir` inside the workspace (`dirs.rs:95-100`), which would break D7-G5. The loader therefore applies the CR-D2 containment rule to the recipes root on every load: the canonical root and its existing ancestors must be outside the workspace and every project-writable path, with symlinks resolved. A root that fails the check is rejected and loads nothing. The same rule covers persona files, which sit under that root (D7-G1). Two members stopped the extension directory: it is added when its resolution is traced, and only if that root is outside the workspace (D7-G5). The host reads the bytes, which the persona digest needs.

**RF-7, the shipped recipe's load path (amends D7-G9).** The loader has two kinds of root, read in this order: `<config_dir>/adw/recipes/`, then the `adw/recipes/` directory of each operator-installed extension. An operator-installed extension is one listed in the operator install records, `<data>/ext/installed.toml` (`crates/ext/src/config.rs:1092`). The workspace-side records and roots are never read: `.omp/extensions` and `.omp/installed.toml` (`config.rs:1097-1099`). Each root takes the D7-G9 containment check on every load. When a recipe name is found in more than one root, the first root wins, so an operator recipe replaces a shipped one (D7-G5). Persona paths resolve against the root the recipe was read from. Not traced: how an install record names its extension's root directory. Until that is read and cited, the extension root is not built, the shipped recipe cannot load, and D7 stays NOT-READY. The config-dir loader and operator-written recipes do not wait for it.

Cite corrected on application: the council text gives `config.rs:1093` for the operator install records. The line is `:1092` at `d5a9793da7`.

Test (RF-7): `recipe_loader_reads_operator_roots_only_and_operator_recipe_wins`. It also covers the non-blocking D7-G9 containment test item of the readiness review.

### Gate text

**X-G1.** Line 288 is read as follows. The readiness review settles the C-5 gated list in this record: D4 `Verdict`, D5 acceptance TOML and its OD-2, OD-3, and C-2 enforcement, the D6 digests, and the D7 recipe. `VerificationIR` slice 2 was built under the 2026-12-20 waiver. Slices 3 to 5 were released on 2026-12-23. Cite: lines 303, 308, 314, and 319. Line 110 and the end of line 204 carry the same superseded wording. Line 156 is a dated council ruling and stays as written.

### Cite corrections

Read at `7584ce81dc`.

- Line 12 and line 248: `production.rs:341-353` is now delegated-journal code. The selector is `production.rs:364-370` and `:419-431`.
- Line 23: `runlog.rs:174-177` is now `:247-250`. `mod.rs:46-48` is now `:53-55`.
- Line 91 and line 171: `lib.rs:82-110` is now `:87-115`.
- Line 171: `runlog.rs:201-204` is now `:247-250`. `mod.rs:52-54` is now `:53-55`. `production.rs:880-889` is now `phase_prompt`. The dead verdict types are at `production.rs:976-999`.
- Line 269: `lib.rs:101-110` is now `:106-115`.
- Slice B landed in `633f40a2f7`. `IndependenceRecord` is at `runlog.rs:185-228`. The settle field is at `:251-255`. `review_independence` is at `production.rs:372-417` and `:851-862`. Line 157 still says Slice B is next. It is read as dated.

### Still open

- The source of a mandatory security gate. Lines 49 and 230 name one. D5-G10 does not define it. One member objected. This section invents no source.
- Closed 2026-12-24: a check id is `CheckRequirement.id` (`crates/driver/src/verification/policy.rs:26`), the same value as `EvidenceRecord.check` (`crates/driver/src/verification/evidence.rs:123`).
- The approval store (CR-D2). The containment check is now a rule (D5-G3). Two facts are still missing: how the operator principal is authenticated, and which paths other than the workspace root count as project-writable. No code or text gives either. RF-10 puts the first fact with the owner. Until the owner answers, an OD-2 approval is not honored (the RF-10 note after D5-G3).
- The diff (fix 3). No ADW code takes one. `omp_vcs` can render it (D6-G5). Three facts are missing. Untracked files: the base-to-worktree patch leaves them out (`crates/vcs/src/git/diff.rs:438`), so a new file that the producer did not add to the index is not in the digest, and no decision says how to include it. jj: a jj workspace refuses a base diff (`crates/vcs/src/lib.rs:256-264`), and no decision says whether `diff` is then absent or the phase rejects. Per-phase base: the journal has one head for a run, so the diff cannot be cut to one phase. Closed in part 2026-12-24 by RF-4: untracked files enter the bundle through `files`, and a failed diff, including the jj refusal, makes the bundle uncomputable. Still open: a base diff for jj, and a per-phase base.
- How an installed extension's directory resolves. D7-G9 ships without it. RF-7 names the operator install records as the source. How a record names its extension's root directory is not traced, so the extension root is not built and D7 stays NOT-READY.
- The ADR 0051 amendment note that D6-G7 calls for. Only lines 23 to 28 of that record were read.
- The ADR 0052 D3 note. One member called that decision a provisional sketch. The note is not written.
- A suggestion on D6-G2, not adopted: one member asked to add a hash of the host-rendered turn input as a `JudgeContext` entry.
- D4-G7 rests on the Slice B amendment, which line 275 records as provisional. The owner may overturn it.
- Closed provisionally 2026-12-24 by CR-D1: a `native` judge may judge a `native` producer (D5-G9). The owner can overturn it.
- The artifact-collection contract (line 269, fix 3). Until it exists, `artifacts` is empty.
- The evidence digest of an explicit `Review` that consumes several producers (fix 4).
- The size bound and the fields of the parse diagnostic (CR-R3).
- Where a recipe reviewer's executor and route are recorded (fix 11). The council section lists this as participant provenance and does not rule on it.
- Writes between the judge's read of a file and the host's capture of its digest (D4-G8). The council section lists producer write isolation and does not rule on it. Narrowed 2026-12-24 by RF-11: the host captures the digest when it builds the bundle. A write and its revert, both between collection and resolution, are still not detected. Only producer write isolation closes that (RF-10).
- Whether an approved claim may beat declared criteria (CR-D3). Line 221 says "honored". The council ruled that it may not, and the owner can decide otherwise. Answered by the owner on 2026-12-25: it may, as an override of a discretionary judge `reject` or `needs_human`, never of a gate or a host rejection (OV-1 to OV-9).
- RF-10, with the owner: what the operator principal is, and whether an OD-2 approval is honored before producer write isolation exists.
- An upper bound on the number of reviewers in a recipe (RF-8). None is set.
- A base diff for jj in `omp_vcs` (RF-4). Until it exists, no phase with criteria can be accepted in a jj workspace.
- Named tests for D4-G6 accept counting beyond RF-2, for D4-G9 replay, and for D5-G10. The council named none.

### Order of work

1. D6 first: the bundle, the check ids, both digests, and the settle fields (D6-G1, D6-G2, D6-G4, D6-G5, D6-G7).
2. Then the D6 rules that use them: freshness, the uncomputable-digest rejection, identity, reported items, and the hidden claim.
3. Then D4 (fix 7): the `Verdict` type, the strict parser, the evidence references, and the settle fields. The type and the parser depend on nothing above, and the re-review names them the smallest slice. D4-G8 waits on D6-G4.
4. Then D5: the TOML table, the approval table, and the definition digest. The approval writer waits on the operator-principal contract (Still open, RF-10).
5. Then the implicit judge turn and the acceptance rules (D5-G2, D5-G6, D5-G8, D5-G9). The turn needs the D4 `Verdict` and the criteria rules. D5-G6 waits on the D6 digests.
6. Then D7: the operator-root loader and the recipe, usable as the implicit judge turn. D7-G6 waits on D6-G2. The extension root waits on the RF-7 trace.
7. Cite corrections and the line 288 reading land with this text. They change no code.
8. The open security-gate source blocks no slice above. It stays undefined until a later decision.
## Re-review of D4 to D7 after the gap closure (2026-12-24)

The owner asked for one Claude re-review after the gap closure. This section records it. It changes no decision and releases nothing.

- **Reviewer:** one fresh-context run of the `egm-implementation-readiness` agent, dispatched on `anthropic/claude-opus-5-5`. It is an Anthropic-route review and is not independent of the drafter or of the council (O2a, O3b).
- **Read:** ADR lines 1-71, 112-160, 216-300, 387-493 and the gap-closure section in full, at `910b10f43f`. Not read: lines 72-111, 161-215 and 301-386, ADR 0051 and ADR 0052. No build and no test ran.
- **Line numbers** in this section are the reviewer's, read on the file as it stood after the gap-closure section was appended.

### Verdicts

| Decision | Verdict | Blocking | Of which need a decision |
|---|---|---|---|
| D6 | READY-AFTER-FIXES | 4 | 0 |
| D5 | NOT-READY | 6 | 3 |
| D4 | READY-AFTER-FIXES | 3 | 0 |
| D7 | NOT-READY | 3 | 2 (one is shared with D5) |

On 2026-12-23 D5 and D6 were NOT-READY in every run. D6 and D4 now need text fixes only. D5 and D7 still need decisions.

### Decisions still needed

Update 2026-12-24: the council ruled provisionally on all four points. See "Council decisions of 2026-12-24 on the four open points and the seven drafter rules".

1. **D8 and the `native` executor (D5, D7; line 724).** May a `native` judge judge a `native` producer? D5-G9 and acceptance test 10 need the answer, and D7-G8 applies the same rule.
2. **The approval store (D5; line 717).** C-5 requires the OD-2 approval store to sit outside every project-writable path and to name the approver. Neither is settled.
3. **An honored claim with criteria (D5; line 625).** The section says `accept_on_claim` does not skip the judge turn. It does not say what happens when OD-2 honors the claim, the phase declares criteria, and the judge rejects.
4. **The recipe key (D7; lines 669-676).** No key names a recipe, and the text does not say whether the implicit judge turn uses one by default.

### Text fixes

Update 2026-12-24: text fixes 1-11 applied. The changes are in the gap-closure section, together with the council rulings of 2026-12-24. Fully applied: 1, 2, 5, 6, 7, 8, 9 and 10. Applied with an open item: 3 (the diff bytes and scope are defined; untracked files, a jj workspace, a per-phase base and the artifact contract are open), 4 (defined for one consumed producer; several are open), and 11 (the root containment and the judge-step wording are applied; where reviewer routes are recorded is open). The open items are under "Still open" in that section. Lines 494 and later moved with this update, so the line numbers below and in the council section are as the file stood before it. The list below is kept as the reviewer wrote it. This update releases nothing: the gate stays closed until a fresh readiness review.

D6:

1. `GateVerdict` has no serde derive (`crates/driver/src/verification/policy.rs:112-113`), so the bundle cannot be JSON-encoded as written. Add the derive, or encode the verdict as a string.
2. `receipt: Hash32` cannot be empty, but an observation's evidence is `Option<Hash32>` (`policy.rs:76`). Make the receipt optional, or list only checks that have one.
3. The diff bytes are not defined: which command, untracked files, binary files. The diff also covers the whole run since `workspace_head` (`crates/journal/src/runlog.rs:102-103`), not one phase. Nothing fills `artifacts`, yet an evidence reference resolves against it.
4. The text does not say whose bundle and gate an explicit `Review` phase judges. Reuse Slice B item 3 (line 280).

D5:

5. The approval row shows `"sha256:<64 hex>"`, but the definition digest is bare hex (`crates/driver/src/adw/definition.rs:227`).
6. The text does not say what `required_gates` means with no policy in force, or when it names an undeclared id. Treat both as unevaluable, which rejects.
7. The order of work puts the implicit judge turn before D4, but that turn needs `Verdict` and the criteria rules. Acceptance test 6 (line 145) also contradicts the D5-G8 reading.

D4:

8. `Verdict` has no Rust field list, only the JSON example. It is unclear whether `feedback` is required on `accept` and whether `probability: null` is allowed.
9. "Embeds `decision`" duplicates the existing `verdict` field (`runlog.rs:236-240`), and no settle shape is given.
10. `phase_prompt` still asks for `ACCEPT` or `REJECT` (`crates/driver/src/adw/production.rs:912-917`). The text should say it changes to the JSON instruction.

D7:

11. `OMP_CONFIG_DIR` can point inside the workspace (`crates/core/src/dirs.rs:96-100`), which breaks D7-G5. The text says "one judge turn" over several sessions, while `JudgeRecord` holds one route.

### Rules the drafter added

No recorded decision, council vote or code fact supports these. Each needs a decision or removal before it binds:

- the criterion id pattern `[a-z0-9-]+`;
  - 2026-12-24: now KEEP (council R1).
- `accept_on_claim` does not skip the judge turn (the council table says only "applied below");
  - 2026-12-24: now REVISE (council R2). It holds when criteria exist. With no criteria, D5 line 29 governs.
  - 2026-12-25: superseded in part by the owner's D3 decision. A claim still never skips the judge turn when criteria exist. A per-case approval for the attempt may override the judge's `reject` or `needs_human` (OV-1 to OV-9).
- unknown keys in a verdict are ignored, and the rejection feedback is the failed rule followed by the raw answer;
  - 2026-12-24: now REVERSED (council R3). An unknown key rejects with a bounded diagnostic, and the raw answer is not echoed.
- the command name `omp adw approve`;
  - 2026-12-24: now KEEP (council R4).
- the `--model` check also runs on resume, which extends C-2;
  - 2026-12-24: now KEEP (council R5).
- a `file:` reference resolves against the live work tree, outside the evidence digest;
  - 2026-12-24: now REVISE (council R6). The reference binds to a captured digest. The gap-closure text resolves against the live tree and binds the digest.
- recipe paths are relative to the recipe file, and `route` is optional.
  - 2026-12-24: now REVISE (council R7). One explicit base, the recipes root, with containment after canonicalization. An omitted route follows the council D4 order.

The reviewer also found that the D6-G11 text rewrites Slice B item 2 (line 279) without saying so, and that item is itself provisional.

### What the reviewer confirmed

- The 2-to-1 decision D5-G9 is applied consistently in D6-G7, D6-G11, D5-G2, D5-G6, D5-G7, D7-G1 and D7-G2. It fits D1, C-1 and C-5.
- One "Still open" item closes from code: a check id is `CheckRequirement.id` (`policy.rs:26`), the same value as `EvidenceRecord.check` (`crates/driver/src/verification/evidence.rs:122`).
- The smallest slice a developer could start: the D4 type and parser in `crates/review/src/lib.rs` (`Verdict`, the parse rules D4-G1, D4-G2 and D4-G10, the conversion from `ReviewVerdict`, and removal of the dead types at `production.rs:976-999`), after text fix 8.

### Gate

Unchanged. The C-5 gated list is not released: the Implementation gate needs the readiness review to settle D4 to D7, and two of the four are NOT-READY. The next step is to decide the four points above (the owner, or the council under the 2026-12-14 delegation), apply the text fixes, and review again.

## Council decisions of 2026-12-24 on the four open points and the seven drafter rules

The owner told the agent on 2026-12-24 to use EGM for the ADR 0053 decisions. These are provisional council rulings under that delegation. They are not owner answers, and the owner can overturn them. They settle the four points in "Decisions still needed" and the seven rules in "Rules the drafter added". They do not apply the eleven text fixes.

### Method and limits

- First pass: two fresh-context reviewers on `openai-codex/gpt-6.1-sol`, a design critic and an implementation-readiness reviewer. Each answered all four points and all seven rules. They split on D2, D3 and R3.
- Tie-break: three fresh-context reviewers on `anthropic/claude-sonnet-5-5`: a design critic, an implementation-readiness reviewer and a zoom-out reviewer. Each read six short excerpts of this ADR and chose A or B on D2, D3 and R3.
- Limits: the tie-break readers' first batched reads came back truncated. Two re-read the excerpts one by one. The design critic recovered some lines from a search index of its own tool output. No tie-break reader saw the `grants.toml` source, so the D2 reuse ruling is inference. Nothing was built or tested.

### The four points

- **D1: ALLOW (both first-pass reviewers agree).** A `native` judge may judge a `native` producer. `native` names an executor kind, not an independent actor. The judge needs a distinct invocation and a fresh session, with no producer conversation in its context, and read-only authority. D8 stays in force: the producer and the dependency executors stay excluded, and a fresh session does not remove an excluded executor. Model independence is checked on its own under C-1. An unknown or same-model result counts under OD-3 unless the phase opted in to `require_independent`.
- **D2: reuse the grants loader with its own approval table (tie-break 2 to 1; first pass split).** The readiness and zoom-out reviewers chose reuse. The design critic chose a separate operator-config file, because reuse mixes extension grants with operator approvals. Contract of the ruling:
  - The approval is a distinct table, never an extension grant. It reuses the loader and locking of `<data>/ext/grants.toml`, not its location as proof of trust.
  - The canonical store path and its existing ancestors must be outside the workspace and every project-writable path. This includes symlink aliases and a configured data root. The check runs when the store is written and when it is read. A workspace-contained store is rejected, not moved.
  - Each approval records the authenticated operator principal and binds the canonical workspace, the workflow and the exact definition digest (OD-2, line 230). A caller-supplied `granted_by` string does not count.
  - `OMP_CONFIG_DIR` can resolve inside the workspace (`crates/core/src/dirs.rs:95-100`). The same containment rule applies to recipe and persona roots.
  - Open: no text defines how the operator principal is authenticated. First owning file: `crates/ext/src/trust.rs`.
- **D3: the judge prevails (tie-break 3 to 0).** D5 (line 29) accepts a phase on its completion claim only when the phase declares no criteria and no required gates and the workflow says `accept_on_claim`. When criteria exist, the judge decides, and a judge rejection stands. Mandatory gates run before judgment and are never waived (OD-2, line 230). The claim and the judge rejection are both recorded. Open: OD-2 line 221 says an approved claim is "honored". If the owner wants an approved claim to beat declared criteria, that needs a new owner decision. First owning file: `crates/driver/src/adw/production.rs`. Superseded in part on 2026-12-25 by the owner's D3 decision: a per-case approval for the attempt may override a judge `reject` or `needs_human` on declared criteria (OV-1 to OV-9). The rest of this ruling holds: the claim-only rule, and mandatory gates that are never waived.
- **D4: optional recipe key, judgment always runs (both first-pass reviewers agree).** `[phase.acceptance].recipe` is optional. When it is absent, one built-in structured judge runs, so judgment is never omitted. Route order: the authoritative `--model`, then the recipe participant's route, then `@judge`, then `@slow`. The independence policy applies to every participant. First owning file: `crates/driver/src/adw/definition.rs`.

### The seven rules

- **R1, criterion id `[a-z0-9-]+`: KEEP.** Test: `criterion_ids_reject_empty_invalid_and_duplicate_values`.
- **R2, a claim does not skip the judge turn: REVISE.** The rule holds when criteria exist (D3). With no criteria, D5 line 29 governs. Test: `approved_claim_cannot_override_criterion_rejection`. The no-criteria case is left to the text fix pass. Superseded in part by the owner on 2026-12-25 (D3): the turn still runs, but a per-case approval for the attempt may override the judge's `reject` or `needs_human` (OV-1 to OV-9). The test is replaced by `claim_approval_row_does_not_override_a_rejection` and `override_settle_records_the_disposition_and_the_audit_fields`.
- **R3, unknown verdict keys: REVERSED (tie-break 3 to 0).** An unknown key rejects the verdict with a bounded diagnostic. The raw answer is not echoed back as feedback, because it is untrusted judge output (line 265). This reverses the drafter rule that ignored unknown keys and echoed the raw answer. Test: `unknown_verdict_fields_reject_without_raw_echo`. Open: the diagnostic size bound and fields.
- **R4, `omp adw approve`: KEEP.** Test: `adw_approve_binds_operator_workspace_and_definition`.
- **R5, `--model` check on resume: KEEP.** Test: `resume_explicit_model_rejects_required_independence_before_dispatch`.
- **R6, `file:` reference against the live work tree: REVISE.** A reference must be bound to a captured digest, so a change after capture cannot alter the judged evidence. The two first-pass reviewers worded this differently: one resolves against captured artifacts, the other resolves against the live tree and binds the digest. The text fix pass picks the wording. Test: `file_reference_rejects_post_capture_changes_and_root_escape`.
- **R7, recipe-relative paths and optional route: REVISE.** One explicit base, and containment after canonicalization. An omitted route uses the D4 default. Test: `recipe_paths_reject_symlink_escape_and_routes_follow_precedence`.

### What this does not change

- D5 and D7 stay NOT-READY. The first-pass readiness reviewer rated the whole ADR NOT READY. Its blockers mostly repeat the eleven text fixes above. It adds the missing authentication contract for the operator principal, producer write isolation, and participant provenance when one synthesizer record covers several judges.
- The Implementation gate is unchanged. The C-5 gated list is not released.
- The smallest buildable slice is unchanged: the `Verdict` type and strict parser in `crates/review/src/lib.rs`, after text fix 8. The R3 ruling now fixes how that parser treats unknown keys.
- Update 2026-12-24: the eleven text fixes are applied with these rulings (see "Update 2026-12-24: text fixes 1-11 applied" in the re-review section). Next: a fresh readiness review.

## Readiness review of the text fixes (2026-12-24)

Two fresh-context reviewers on `anthropic/claude-sonnet-5-5`, an implementation-readiness reviewer and a design critic, read lines 16-36 and 494-919 as exact snapshots after the eleven text fixes and the council rulings were applied. Lines 37-493 were not in scope. Nothing was built or run. Full reports were saved outside the repository.

### Verdicts

| Decision | Readiness reviewer | Notes |
|---|---|---|
| D4 | READY-AFTER-FIXES; the type and parser are READY | Host override of a judge `accept` is undefined (B1, B2). |
| D5 | READY-AFTER-FIXES, except the approval store | The store waits on operator authentication and producer write isolation. |
| D6 | READY-AFTER-FIXES | One leftover contradiction (B3), three undefined behaviours. |
| D7 | NOT-READY | The shipped recipe has no load path, and the synthesizer persona is undefined. |

Both reviewers say the C-5 gate stays closed. Both confirm all eleven fixes are applied or recorded as open items, and no text still says unknown verdict keys are ignored or echoed.

### Blocking findings

1. **`met` source (D4-G8 against D4-G9).** It is not stated whether the stored `met` is the judge's value or the host-resolved value.
2. **Host override of an accept (D4-G6, D4-G8).** The settle `verdict`, the `feedback` and the next-attempt correction are not defined.
3. **D6-G11 against D5-G9.** "`judge` is absent for a `Code` phase" predates D5-G9. A `Code` phase with criteria gets a judge turn.
4. **Diff errors (D6-G5).** It is not stated what happens when a jj workspace refuses a base diff, and untracked files are missing from the digest.
5. **Unstated values.** The exact reason strings, `EvidenceBundle.version`, the order of `JudgeContext.criteria` and `reviewer_verdicts`, and how an unparseable reviewer is listed.
6. **`basis` precedence**, and the D5-G2 outcome for an unverified input.
7. **The shipped recipe cannot load (D7-G9).** Recipes load only from `<config_dir>/adw/recipes/`, and the first-party recipe ships as an extension.
8. **Recipe file rules.** No synthesizer persona, no rules for reviewer ids, an empty reviewer list, unknown keys, `version`, `name` or what the `recipe` key holds, and no stated validation time.
9. **The D7-G2 floor misses `needs_human`.**
10. **Approval store forgeable (design critic, most important risk).** A producer running as the operator's OS user can write the approval table, and `approver` is a plain string. Until producer write isolation and an authenticated principal exist, an OD-2 approval must not be honored.
11. **`file:` digest timing (design critic).** The digest is taken at resolution, after the bundle hash, so a write between the hash and the judge's read goes undetected. The design critic proposes resolving against a tree snapshot taken when the bundle is built.
12. **Reviewer feedback to the synthesizer is unhashed untrusted text (design critic).** The context digest covers only `{id, decision}`.
13. **D8 identity key for `native` (design critic).** The exclusion key (kind, session, model route) and the native-dependency case are not defined. Test 10 covers only the producer.

Update 2026-12-24: findings 1-9 and 11-13 decided by the council; finding 10 is with the owner (see the council section at the end).

Non-blocking: CR-D1 and council D1 should use the D5-G9 wording "delegated executor". Several behaviours have no named test: D6 digest golden vectors, D4-G6 accept counting, D4-G9 replay, D5-G2, D5-G10, the D7-G2 floor, and the D7-G9 containment check.

### First slice a developer can start now

The D4 `Verdict`, `Decision` and `CriterionVerdict` types and the strict parser in `crates/review/src/lib.rs`: parse rules D4-G1, D4-G2 and D4-G10, the conversion from `ReviewVerdict` (D4-G3), and removal of the dead types at `production.rs:976-999` (D4-G5). The parser returns a typed error that names the failed rule, so the open R3 size bound affects only rendering. The `phase_prompt` change (D4-G11) lands with the switch to the host-side parser, not before.

### Gate

Unchanged. Next: decide findings 1 to 13 (the council under the delegation, or the owner for finding 10's trust model), apply them, and review again. The D4 type and parser slice can start without waiting.

## Council decisions of 2026-12-24 on the re-review findings

These are provisional council rulings on the 13 findings of "Readiness review of the text fixes (2026-12-24)". `RF-1` to `RF-13` name those findings in order. The ids do not collide with D1 to D8, CR-D1 to CR-D4 or CR-R1 to CR-R7. The council decided RF-1 to RF-9 and RF-11 to RF-13. It reserved RF-10 for the owner. The rulings are applied in place in "D4 to D7 gap closure (2026-12-24)", where each added or changed paragraph names its ruling.

### Method and limits

- The council was the EGM synthesizer, under the owner's 2026-12-14 delegation. The council document says the delegation was renewed on 2026-12-24. The rulings are provisional. They are not owner answers, and the owner may overturn each one.
- Agent spawning was disabled in the council session, so no fresh-context reviewer ran. One synthesizer reasoned through three personas: design (D), implementation readiness (R) and zoom-out (Z). The three positions are one model's reasoning. They are not independent of each other, of the drafter, or of the earlier councils (O2a, O3b). "Dissent" below is a persona's position that the ruling did not take.
- The council read snapshots of this file at `d5a9793da7`: lines 16-36 and 494-960. It did not read lines 1-15 and 37-493, ADR 0006, ADR 0051, ADR 0052, the extension install-record schema, or the `omp-review` crate. It checked code facts with short reads. Nothing was built or run.
- No recorded owner decision (OD-1 to OD-6) and no earlier council ruling is reversed. RF-11 refines CR-R6. RF-13 makes CR-D1 explicit for the dependency case. RF-2 reads the settle `verdict` field as the code already writes it.
- No ruling changes the input of the D4 parser (D4-G1, D4-G2, D4-G10). RF-5 needs one typed-error variant for each D4-G2 rule. RF-12 adds `Serialize` to `Verdict`. Both are additive.
- One agent applied the rulings on 2026-12-24. It applied the paste-ready text of each ruling as written, with these changes: indented code became fenced code; one cite was corrected (RF-7, `config.rs:1092`); and `files` was put last in `EvidenceBundle`, because RF-11 names no position. It also changed the older sentences that a ruling replaces, and each such change names its ruling. The code cites in the applied text were checked against the files at `d5a9793da7`. Nothing was built or tested.

### Rulings

- **RF-1, `met` source.** The stored `met` is the judge's value, and the host never rewrites it. The host records its own result for each reference in a new `resolved` field, and "satisfied" is the host's derived result. Amends D4-G8 and D4-G9. Test: `criterion_record_keeps_judge_met_and_host_resolution`. Dissent: R would also store a derived `satisfied: bool`. Not taken, because it can drift from the facts it derives from.
- **RF-2, host refusal of a judge `accept`.** The phase settles `Rejected`. The settle `verdict` is `reject`, the reason is `accept-not-counted`, and the feedback is a host diagnostic that echoes no judge text. Amends D4-G6 and D4-G9. Test: `host_refuses_accept_with_unsatisfied_criteria_and_writes_diagnostic`. Dissent: D preferred `verdict` `accept` with status `Rejected`. Not taken, because the code already writes `verdict` as the settled decision, and a reader that maps `verdict` to an outcome would misread it. Revised 2026-12-25 for the owner's D3 decision: `accept-not-counted` is a host rejection with an RF-5 code (`crates/driver/src/adw/verdict.rs:84`). It is a rule the host enforces, not the judge's own `reject`, so it is not discretionary. No override applies to it (OV-1 item 3). An override applies only to the judge's own `reject` or `needs_human`. Its settle carries `verdict` `override`, never `accept` (OV-4), for the reason this ruling gives for not writing `accept` on a rejection.
- **RF-3, D6-G11 against D5-G9.** `judge` is present when a judge turn ran, including when its answer did not parse. The phase kind does not decide it, and a `Code` phase with criteria is judged. Amends D6-G11 and the D6-G7 comment. Test: `code_phase_with_criteria_records_judge_on_settle`. Dissent: none on the first part. Z notes that the unparseable case widens the finding. D and R keep it, because the alternative is a rejection with no recorded judge.
- **RF-4, diff errors and untracked files.** A diff that fails makes the bundle uncomputable, and a judged phase then rejects with `evidence-uncomputable`. A jj workspace is one such case. Untracked files enter the bundle through `files`. Amends D6-G4, D6-G5 fix 3 and D6-G6. Tests: `jj_workspace_rejects_judged_phase_as_evidence_uncomputable` and `untracked_file_enters_bundle_files_and_evidence_digest`. Dissent: Z says that in a jj workspace no phase with criteria can be accepted until `omp_vcs` has a jj base diff, and that this should be a tracked follow-up. D and R accept the loss. D asked whether untracked files should be added to the patch bytes. Not taken, because that needs a new `omp_vcs` diff mode and `files` already binds their content.
- **RF-5, unstated values.** Host rejection reasons go in a new additive settle field `reason`, with a closed table of codes. `EvidenceBundle.version` is `1`. `JudgeContext.criteria` and `reviewer_verdicts` keep declaration order. An unparseable reviewer is listed as `unparseable`. Amends D6-G1, D6-G2, D6-G4, D6-G6, D6-G7, D4-G2 and D7-G2. Tests: `host_rejection_reasons_use_fixed_codes_in_reason_field`, `judge_context_orders_criteria_and_reviewers_by_declaration`, `unparseable_reviewer_listed_as_unparseable` and `evidence_bundle_and_judge_context_digest_golden_vectors`. Dissent: R preferred codes as a prefix of `feedback`, to avoid a new settle field. Not taken, because a judge can write the same prefix. Z notes that the table is closed: a new host rejection needs a new code by amendment.
- **RF-6, `basis` precedence and an unverified input.** `basis` is written only on `Accepted`, in the order judge, gate, claim. A policy that passes with no admitted check is not a passing gate. A phase with an unverified input is not dispatched, and the run halts. Amends D5-G2, D5-G8 and D6-G7. Tests: `basis_precedence_is_judge_then_gate_then_claim`, `zero_check_policy_is_not_a_passing_gate` and `verified_inputs_halts_before_dispatch_on_unverified_input`. Dissent: D would reject the consumer, so the `on_reject` route can send work back to a producer. Not taken, because a retry does not change the producer's basis. Z notes that the zero-check rule rejects some workflows that pass today, and accepts it. Amended 2026-12-25 (OV-6): the order is judge, override, gate, claim, and `override` is not verified. The first test is renamed `basis_precedence_is_judge_then_override_then_gate_then_claim`.
- **RF-7, the shipped recipe cannot load.** The operator-installed extension root is a second loader root, after `<config_dir>/adw/recipes/`. The workspace-side extension roots are never read. How an install record names its extension's root directory is not traced, so the extension root is not built and D7 stays NOT-READY. Amends D7-G9. Test: `recipe_loader_reads_operator_roots_only_and_operator_recipe_wins`. Dissent: Z wants the shipped recipe usable now, and proposes that the docs tell the operator to copy it into `<config_dir>/adw/recipes/`. D and R accept that as an operator workaround, not as the load path. D notes that `adw/recipes/` inside an extension is a new convention [TUNE].
- **RF-8, recipe file rules.** A strict schema, checked when the definition loads. The synthesizer persona is optional and defaults to the built-in judge instruction. `recipe` holds a name, not a path. Amends D7-G1. Test: `recipe_file_rules_reject_at_definition_load`. Dissent: D wants a required synthesizer persona, so the merge rule is visible data. Not taken, because the shipped set is three personas (D7-G7). Z wants an upper bound on reviewers for cost. None is set, and it is open.
- **RF-9, the floor misses `needs_human`.** Only a unanimous reviewer `accept` lets the synthesizer's `accept` count. A blocked accept settles with the most severe reviewer outcome. The floor runs before the D4-G6 check. Amends D7-G2. Test: `reviewer_floor_blocks_accept_on_reject_needs_human_or_unparseable`. Dissent: none. R notes that `needs-human` still settles as a rejection until a Run state exists (D4-G1).
- **RF-10, the approval store is forgeable.** Not decided. It is a question for the owner (below). It amends nothing: D5-G3 is unchanged. Test: none until the owner decides.
- **RF-11, `file:` digest timing.** The host captures file digests when it builds the bundle, inside the evidence digest, for the files the diff adds or changes and for untracked files. Amends D4-G8 and D6-G4, and refines CR-R6. Test: `file_reference_resolves_only_against_bundle_files`. Dissent: Z notes that a judge can no longer cite an unchanged file, for example an existing test, and accepts the loss. D wanted a full-tree snapshot. Not taken, because the `Repo` facade has no call that reads a file at a revision.
- **RF-12, reviewer feedback to the synthesizer is unhashed.** The hash of each reviewer's parsed verdict enters the synthesizer's context digest. The synthesizer's input is rendered only from the parsed value and is labelled untrusted. Amends D6-G2 and D7-G1. Test: `context_digest_changes_when_reviewer_feedback_changes`. Dissent: R notes that `f64` scores make the canonical bytes depend on serde_json's float output, and accepts it because the golden vector of RF-5 pins it.
- **RF-13, the D8 identity key for `native`.** A delegated executor is keyed by its id, and a `native` executor by its session. The model route is not part of the key. The excluded set is the producer and the executors of the transitive input closure. An excluded judge is not replaced, and the phase rejects with `judge-excluded`. Amends D8 and CR-D1, and reads acceptance test 10. Test: `d8_exclusion_keys_on_delegated_id_and_native_session`. Dissent: Z and R prefer direct inputs only, because the transitive closure may exclude often in long pipelines. D says an upstream delegated executor has a stake in its downstream work being accepted. The ruling fails closed and keeps the transitive closure. The owner can narrow it.

Non-blocking items of the readiness review: RF-13 handles the "delegated executor" wording. Tests are now named for the D6 digest golden vectors (RF-5), D5-G2 (RF-6), the D7-G2 floor (RF-9) and the D7-G9 containment check (RF-7). Still without a named test: D4-G6 accept counting beyond RF-2, D4-G9 replay, and D5-G10.

### RF-10, a question for the owner

Finding 10: a producer that runs as the operator's OS user can write the approval table, and `approver` is a plain string. The council did not decide it. The owner must choose two things:

1. **What the operator principal is.** Choices: the OS user account; an operator key the producer cannot read (for example in the OS keychain, unlocked by interactive presence); or another credential.
2. **Whether an OD-2 approval is honored before producer write isolation exists.**

The options this gives, copied from the council document:

| Option | What it means | Cost |
|---|---|---|
| A. Do not honor approvals yet | The reader ignores `[[adw_claim_approval]]` until producer write isolation and an authenticated principal exist. A phase that relies on `accept_on_claim` settles `unverified` (D5-G8). | OD-2 has no effect for now. The design critic proposed this. |
| B. OS-user trust | The principal is the OS user that runs `omp adw approve` in an interactive terminal. Approvals are honored now. Any process that runs as that user, including a producer, can still write a row. The ADR records this as an accepted risk. | Cheapest. "Authenticated" means only the OS account. |
| C. Signed approvals | `omp adw approve` signs each row with an operator key the producer cannot read. The reader checks the signature. | Needs a key storage and signing design. No signing code was checked for this ruling. |
| D. Isolation first | Producers run under an identity or sandbox that cannot write `<data>`. File permissions then protect the store, and the principal is the OS user. | Depends on sandbox work. It must fit the locked sandbox ADR 0006, which this ruling did not read. |

Until the owner answers, an OD-2 approval is not honored (the RF-10 note after D5-G3). That hold is not a choice of option A, and it ends with the owner's answer. The council document says only that the approval writer waits on the operator-principal contract (D5-G3, Order of work item 4), and that this is the current text, not a ruling. The hold on honoring an approval was added on the instruction for this update. D5-G3 is unchanged.

Synthesizer note, not a decision: D, R and Z all rated option B as unsafe without an explicit risk acceptance, because CR-D2 and D5-G3 already say a caller-supplied string does not count.

### Gate

Gate: unchanged except that the owner released D4 from the C-5 gate on 2026-12-24, and the D6 settle fields of RF-1 and RF-5 on the same day.

## Owner decisions of 2026-12-24 on RF-10 and the D6 settle fields

- **RF-10: option A (owner, 2026-12-24, answered in a form, relayed by the agent).** OD-2 claim approvals are not honored. A phase that relies on `accept_on_claim` approval settles `unverified` once D5-G8 is built. Approval honoring must not be built until an authenticated operator principal and producer write isolation exist (option C or D), or the owner explicitly accepts option B. No approval store exists in the code today, so behaviour does not change.
- **D6 release, RF-1 and RF-5 only (owner, 2026-12-24).** The settle `reason` field with its code table, and the per-criterion record with the judge's `met` and the host's `resolved`, are released for the D4 driver switch. The rest of D6 (the evidence bundle, digests, RF-11 file digests) stays gated.

- The release of D4 is recorded here as the instruction for this update gave it. The council document does not record it. It says only that the D4 type and parser slice continues.
- The rest of the C-5 gated list is not released. D7 stays NOT-READY (RF-7). The D5 approval store waits on RF-10.
- Next: the owner's answer on RF-10, then a fresh readiness review.

## Owner decision of 2026-12-25 on D3

Owner answers given in a form on 2026-12-25, relayed by the agent; the quoted notes are the owner's own words.

- **D3 overturned: an approved claim may override a discretionary judge rejection.** This reverses the council's 3-to-0 tie-break ruling of 2026-12-24 (CR-D3, RF-2 where it applies to claims). Owner note: "Operator approval may override discretionary judge rejection, but cannot bypass mandatory gates or convert failed or unverified evidence into verified evidence. Record overrides as distinct, auditable dispositions with their scope, justification, and evidence."
- **What binds now:**
  - A mandatory verification or security gate that did not pass always rejects (OD-2, line 230). An override never makes evidence verified.
  - An override is its own disposition, separate from a judge accept and from claim-only acceptance. It records its scope, its justification and the evidence it rests on. The settle shape for it is not yet written (it belongs with RF-5's reason codes and D6).
- **What it does not change today:** RF-10 option A still holds, so no OD-2 approval is honored until an authenticated principal and producer write isolation exist. This decision governs what an approval does once approvals are honored.
- **Text to revise:** CR-D3, D5-G5, D5-G9, RF-2 and the R2 note still say the judge prevails. They are superseded by this section and are to be rewritten in the next text pass, with a named test for the override disposition. Done on 2026-12-25 in the text pass that added "Override disposition (draft, 2026-12-25)" below. The same pass marked the council D3 ruling as superseded in part and amended D5-G3, D5-G8 and Fix 7.

## Override disposition (draft, 2026-12-25)

Drafted on 2026-12-25 to carry out "Owner decision of 2026-12-25 on D3", and revised the same day for "Owner answers of 2026-12-25 on the override narrowings" and for the council's provisional answers ("Provisional answers: override mechanism"), including round 4, which this text follows row by row. It is not an owner ruling, and one fresh-context reviewer read the round 6 text for OV-9 readiness (round 6: a single reviewer of the same model family as the drafter, not a council; READY-AFTER-FIXES, text only; see "What the readiness review changed"). It authorizes no code: RF-10 option A holds, and the D6 evidence bundle is gated (OV-9). It extends CR-D3, D5-G3, D5-G5, D5-G8, D5-G9, Fix 7, RF-2, RF-5 and RF-6 as their rewritten text says. The owner's decision is the one on council point D3 (line 1163). It is not decision D3 of this ADR, the `@judge` role.
Labels in OV-1 to OV-9 and the tests. "Provisional" marks a council answer that the owner may overturn. "PROVISIONAL (owner holds)" marks one of the four points that stay with the owner (`accept_on_claim`, RF-10 option B, the contents behind the evidence, the security-gate source): the rule is written for the council majority, and the other reading is stated in the same place. Nothing marked either way is an owner decision.

Round numbers in the rule text: "O1 to O5" is Round 1 of "Provisional answers", "C1 to C8" is Round 2, "round 6, council choice N" is Round 3, Choice N (the second council, held in the sixth review round), "round 4, row N" is Round 4, row N (the third council), and "round 8" is the pass that wrote rows 1 to 20 into the rules.

The owner's words "discretionary judge rejection" are read as a `reject` or a `needs_human` that the judge of record decided on the declared criteria (owner, 2026-12-25: OV-8 reversed). A rule the host enforces is not discretionary: a mandatory gate (D5-G10, OD-2), and every rejection that carries an RF-5 reason code.

**OV-1, when an override applies.** ADR 0053 specifies an override only for a terminal rejection, through a halt and a resume (provisional, O1; confirmed in round 4, row 1, 3 to 0, with the cost that only the last attempt can be overridden). The override is never a second settle written while the run is in flight, because replay refuses one (`SettleWithoutDispatch`, `crates/adw/src/replay.rs:128-130`). It never edits or removes the `Rejected` settle. A rejected attempt is eligible when all of items 1 to 7 hold. The override applies when item 8 holds as well.

1. The phase declares criteria, so the judge turn ran (D5-G9), and its answer parsed (D4-G2). An explicit `Review` phase is not eligible, whatever its settle carries: it gets no halt, and the writer refuses a row for it (provisional, round 4, row 4, split 2 to 1: Opus and Fable for this text, Sonnet for its own rule; the owner is told, and the two rules that were not taken are in the alternatives table).
2. The judge of record decided `reject` or `needs_human` on this attempt. For a recipe that is the synthesizer (D7-G2), and the phase is not eligible when any reviewer of the recipe returned `needs_human` or `unparseable`, whatever the synthesizer decided (provisional, round 4, row 5, split 2 to 1: Opus and Sonnet; Fable would let it be eligible when every blocking reviewer returned a parsed `reject` or `needs_human`, which widens the rule and is the owner's at the D7 reading). The seats do not say whether a reviewer's parsed `reject` under a synthesizer `reject` is eligible: OPEN, to be answered when D7 is read. `OverrideRecord` records every reviewer decision and the writer shows them before it reads the justification (3 to 0); the shape of that record is decided with D7. D7 is NOT-READY, so the recipe case is read again when D7 is.
3. The host wrote no RF-5 reason code for the attempt. This excludes `evidence-uncomputable`, `unverified`, `independence-required`, `verdict-unparseable`, `accept-not-counted` (RF-2), `reviewer-floor` and `judge-excluded`.
4. The attempt's bundle records the gate result (D6-G4): either `gate` is `Some` with `verdict` `Pass`, or `gate` is `None` and the phase declares no `required_gates` (D5-G9, D5-G10). The host never runs a gate again for an override. PROVISIONAL (owner holds), the security-gate source: D5-G10 says that source is open, and the council did not agree. Opus: until D5 names it, a gate not known to be non-security counts as mandatory, so this item fails closed. Fable: the verification policy in force is the only source, a mandatory security gate is a required check of that policy, and with no policy in force and no `required_gates` this item passes with `gate` `None`, which the writer states in plain words before it reads the justification. Sonnet: not resolvable by the seat. The item is written for what both readings share: every required check of the policy in force and every `required_gates` entry is mandatory. OV-9 holds the path until the owner or the D5 reading names the source.
5. The host built the evidence bundle and both digests (D6-G1, D6-G2), so `evidence_digest` and `judge` are on the settle. D6 also stored the bundle's canonical bytes where resume can load them, and the settle names that blob in its `evidence_blob` field, a `BlobRef { hash, size }` whose hash equals `evidence_digest` (OV-9; provisional, C1, 3 to 0 after the round 4 re-vote in row 7; the field type is round 4, row 15, 3 to 0).
6. The phase does not set `require_independent` (OV-7).
7. The rejection is terminal: `on_reject` routed it to a halt of the run (`on_reject = halt`, the last attempt of `retry`, or `correct` with no upstream phase or an upstream phase with no attempt left). A rejection that `on_reject` retried or corrected is not eligible. Neither is an attempt that any record follows other than the pause's own `RunHalt` and `Review` records: a dispatch, an invalidation or a rewind makes it ineligible.
8. A per-case approval for this attempt is honored (OV-2, OV-9), and its `rejected_settle_digest` equals the digest of this attempt's `Rejected` settle as journalled. That digest is the proof that the row is later than the rejection. `granted_at` is recorded and is not trusted.

PROVISIONAL (owner holds), `accept_on_claim`: no item requires `accept_on_claim`, an OD-2 approval, or a completion claim of its own. This is the council majority (round 4: no flag, 3 to 0; the non-empty completion claim, "option A" below, is not added, 2 to 1, Opus for it). The owner decides both points ("For the owner (override)" item 1). Every bundle holds a `claim` (D6-G4), so item 5 implies one. The other readings, so that reversing is one rule: (a) if the owner wants the flag, OV-1 gains an item that requires the phase to set `accept_on_claim` and, for the OD-2 reading, an honored `[[adw_claim_approval]]` row for the phase (D5-G3); OV-5 and D5-G5 follow, and OV-2 stays; (b) if the owner wants the claim to be a real condition, OV-1 gains, as item 7, "The producer made its completion claim: the bundle's `claim` names a blob whose `size` is greater than 0 (D6-G4, D6-G10). An empty final answer is no claim.", items 7 and 8 become 8 and 9, item 5 and the fourth bullet of "Where each item is decided" gain ", and the bundle's `claim` has a `size` greater than 0", and the test `override_is_possible_only_when_items_1_to_6_hold` is renamed `override_is_possible_only_when_items_1_to_7_hold`.

At the settle step, if any of items 1 to 7 fails, the judge's decision stands as it does today, and no reason code is written for the refusal. At resume, a failed check is a refusal named by the resume bullets below: the host appends nothing and the run keeps waiting.

*Where each item is decided.* At both settle sites the host decides items 1 to 6 from the `PhaseResult` that becomes the settle: `judge` present, `reason` absent, `verdict` `reject` or `needs-human`, `evidence_digest` and `evidence_blob` present, and the bundle just stored. Item 6 and the explicit-Review exclusion of item 1 come from the phase spec. Item 7 comes from the engine's `Outcome::Halted` for that `reject` (`crates/driver/src/adw/mod.rs:544`, `crates/driver/src/adw/recover.rs:283`). This is the same predicate that the writer and resume use, minus the bundle re-load and A5. It is sound only once D6 writes `judge`, which OV-9 already requires. A gate rejection also settles `verdict` `reject` with no `reason` (`crates/driver/src/adw/production.rs:1059`, `1081`, `1102`), and before D6 the settled fields do not tell it from a judge rejection. One function decides items 1 to 7 and appends the halt; `drive`, `settle_attempt` and the crash repair all call it, from the recorded fields, with no second copy of the checks (provisional, round 6, council choice 5). After the settle, the writer and the host at resume decide items 1 to 3 and 5 from the recorded settle (the first three bullets and the presence of `evidence_digest` and `evidence_blob`), item 6 and the `Review` exclusion of item 1 from the phase spec of the definition whose digest the journal records (D5-G4), item 4 from the bundle's `gate` (after the load and digest check of the fourth bullet), and item 7 by the scratch replay of the resume bullets. The settle sites decide item 4 from the bundle they just stored. The writer loads and digest-checks the bundle (OV-3 prints its gate results) and does not recompute A5. The host repeats the load, the gate check and A5 at resume (the last three bullets): they are checks of the override decision, not of the pause. Nothing is decided from memory:

- `judge` is present (D6-G11);
- `reason` is absent;
- `verdict` is `reject` or `needs-human`;
- the host loads the attempt's bundle from the blob store of OV-9 by the blob that the settle names, by reading its bytes once. `evidence_blob` is a `BlobRef { hash, size }` (round 4, row 15), so the size is known and no `BlobStore::open_range` probe is needed (`crates/journal/src/blob.rs:637` would have been the probe for a bare `blob:sha256:` reference, which records no size). The host hashes the bytes in memory and parses the same buffer, and `evidence_blob.hash` must equal `evidence_digest`. `BlobStore::verify` (`blob.rs:679`) reads the file and `get` (`blob.rs:616-623`) reads it again and checks the length only, so calling them in turn would leave a gap between check and use. The bundle's SHA-256 equals `evidence_digest` (D6-G1). A missing or different bundle gives no override;
- the bundle's `gate` shows what item 4 requires (`gate` is `Some` with `verdict` `Pass`, or `gate` is `None` and the phase declares no `required_gates`). The host runs no gate and no executor again;
- the host computes `diff` and `files` from the work tree again, and both equal the bundle's. A difference means the workspace moved since the judgement (A5), and there is no override. The judge turn runs with a read-only posture (D5-G9; provisional, round 4, row 13, 3 to 0), so it does not move the tree. Until that is built, a judge turn that writes makes this check refuse every override of that phase, which fails closed.

The writer loads and digest-checks the bundle, checks items 1 to 7 and the tail pair, and does not recompute A5; resume repeats the bundle, gate and A5 checks (readiness review P3-11). For a phase with criteria, a gate rejection has no `judge` record, because D5-G10 rejects before the judge turn. That reason does not hold for an explicit `Review` phase: its judge turn is its own session, which is over when its gate is read (`crates/driver/src/adw/production.rs:1033-1037`). A `Review` is not eligible (item 1), so this rule does not depend on it. Whether D6 writes `judge` on a gate-rejected `Review` is open (RF-3, line 655, and council question 5). So once D6 exists the recorded fields tell a gate rejection from a judge rejection for a phase with criteria. Before D6 is built they cannot, and OV-9 holds this rule.

*The pause (provisional, O1 and C5).* When items 1 to 7 hold for a settle and approvals are honored (OV-9), the host appends the `Rejected` settle exactly as it does today. Then it appends `RunHalt` with the reason `awaiting-override: <phase> attempt <n>` (provisional spelling; Sonnet wrote `awaiting-override: <phase> attempt <n>`, Opus `override-pending: <phase> attempt <n>`, Fable named no string), and it does not append `RunDone`. In every other case the last record of the run is the one the host writes today. A halted run is resumable (ADR 0051 R6, `crates/journal/src/runlog.rs:346-348`).

The host appends the halt in the settle step, at both places that append a terminal `Rejected` settle: `drive` (`crates/driver/src/adw/mod.rs`, `run.reject` at `:542`, the `Outcome::Halted` check at `:544`) and the recovery of an interrupted attempt (`settle_attempt`, `crates/driver/src/adw/recover.rs:251-296`, called at `:115`). That site is reachable only when a host's `settle_recovered` returns a judged result; the trait default returns `None` (`mod.rs:188-196`) and no production host overrides it, so its test needs a test host (advisor, P3-4). It appends the halt before the loop's cancellation check (`mod.rs:431`) and returns at once. At the recovery site, `resume_with` returns the halted exit right after the halt and does not call `drive` (`crates/driver/src/adw/recover.rs:137-139`), which would run the cancellation check and then append `RunDone { accepted: false }` for the halted engine (`mod.rs:596-598`). The next loop turn would otherwise append `cancelled` or `RunDone`. The early return still carries the attempt's `PhaseRecord` (`mod.rs:560-570`). The reason names the rejected phase and its attempt, never the phase in `Outcome::Halted`, which for `correct` is the exhausted upstream (`crates/adw/src/run.rs:432`). A run with no log pauses nothing. While approvals are honored (OV-9), a resume whose journal ends in a `Rejected` settle that meets items 1 to 7 from the records, and that a scratch engine, replayed from the records first and then discarded, shows `on_reject` routed to a halt, appends this halt first and then continues as for a tail pair, so a crash between the two appends does not end the case. Crash repair, the writer's refusal and the pause use items 1 to 7 only, so a work tree that moved before the repairing resume does not stop the halt; the same moved work tree with the halt present only refuses the override and keeps waiting. Crash repair ignores `Review` records after the `Rejected` settle, as the tail pair does (readiness review P2-3). A recovered settle is decided by the host's own gates and carries no `judge` or `evidence_blob` today, so items 1 and 5 refuse it: the pause fails closed until a host's `settle_recovered` supplies both (provisional, round 6, council choice 5). The two `PhaseSettle` literals (`mod.rs:519-536`, `recover.rs:259-275`) are to be built by one constructor when D6 adds its fields, so that a field added at one site only cannot make a recovered settle differ from a driven one (Fable's condition).

*The resume (provisional, O1, C2 and C7).* The tail pair is a journal whose last record, not counting `RunRecord::Review` records, is a `RunHalt`, and whose record before that, again not counting `Review` records, is a `Rejected` settle. The host takes the phase and the attempt from that settle, and requires the halt's reason to equal the string the host would write for that settle; it does not parse the reason. Resume reads the tail before it builds the engine.

- No tail pair: no override. A journal that ends in `RunDone`, or in a halt whose reason differs from the string the host would write for the preceding `Rejected` settle, or in a halt whose preceding record is not a `Rejected` settle, cannot be overridden. The writer refuses a row for it and names the record that ended the case. No override is written after `RunDone`.
- Tail pair and no matching row (OV-2) (C7, 3 to 0): the host appends nothing. The journal is unchanged and the run keeps waiting. The run ends with `RunStatus::Halted` and exit code 1, and prints a line that contains `Halted: awaiting-override: <phase> attempt <n>` (the CLI line is ``Workflow `<w>` Halted: <reason>.``, `crates/app/src/adw_cmd.rs:133-140`), one line that names the approve command and one line that names the decline command. A plain resume never ends the case.
- Tail pair and a matching row that cannot be used, because more than one row matches or a check fails: the host appends nothing, the run keeps waiting, and `RunExit.reason` is `override refused for <phase> attempt <n>: <first failed check>` (wording provisional). Checks run, and are named, in this order: `rows` (more than one row matches), `digest`, `items` (with the failed item number), `not-terminal`, `bundle-missing`, `bundle-digest`, `gate`, `workspace-moved`, `replay`. The seats differ on this sub-point (Opus: append `RunDone { accepted: false }`; Fable: append nothing; Sonnet silent). The text follows Fable, as the smallest rule that a touched file or a second row cannot use to end the case (provisional, round 4, row 14, 3 to 0: Opus changed its view, because the decline command below gives the operator a way to end the case on purpose, and a touched file or a second row must not end it by accident).
- Tail pair and exactly one matching row: the host recomputes `rejected_settle_digest` from the journal, checks items 1 to 7 from the records and the stored bundle, and recomputes `diff` and `files` from the work tree. If every check passes, the host appends one override settle (OV-4) for the same phase and attempt, builds the engine by replay with the fold of OV-4, and continues the run. Item 7 is checked by replaying the records up to and including the `Rejected` settle into a scratch engine, which is then discarded. The engine must be halted, so that its next step is `Step::Done { accepted: false }`. Otherwise the check `not-terminal` fails.
- Approvals not honored (OV-9): the host appends nothing, and the run keeps waiting. An override settle that the journal already holds is not affected: replay folds it (OV-4, check 3; provisional, round 4, row 17).

A run that waits has no `RunDone`. Nothing ends it except an override or the decline command (provisional, round 4, row 3, 3 to 0 for the command before the honoring path is released). The decline command is spelled `omp adw decline <run> <phase> <attempt>` (provisional spelling: Opus's; the seats did not fix one). It opens the run log under the journal lock, requires a tail pair for that phase and attempt, and appends `RunDone { accepted: false }`, which is the outcome that the run has today without this path. It needs no approval row and no principal, because it only lets the judge's decision stand (Fable). It never appends an override. It is refused, and writes nothing, when the journal has no tail pair for that attempt, when the run already has `RunDone`, and once an override settle exists for the attempt (Opus). Resume and the decline command both take the journal lock, so the second one finds the first one's record and refuses. There is no expiry: a clock would enter replay and end a case with no human act (Opus and Fable; Sonnet is silent). The run ends as a run that ends in `RunDone { accepted: false }` ends today.

The host decides the tail pair, the row match, the digest and items 1 to 7 only from the records that `RunLog::open` returned under the journal lock (`crates/driver/src/adw/resume.rs:182`), never from the unlocked `RunLog::read` (`:153`). That read serves only the `RunStart` lookup, the `RunDone` shortcut, and the display of `ResumeOutcome::Finished`, including `overridden`. The decision and the append sit in `resume_with`, before the replay (`recover.rs:108`), with the same `RunLog` held from `open` until the append. The host first replays the journal with the override settle in memory, and appends it only if that replay succeeds. No new journal primitive is added (C2, 3 to 0). Otherwise a resume that crashed after its append, followed by a second resume that read the journal earlier, would write a second override settle, and replay would then fail for good. The lock is advisory and per file (`crates/journal/src/lib.rs:62`); against a writer that ignores it only the isolation of OV-9 helps.

**OV-2, scope (provisional, O2 and O4).** A per-case override approval is one row of its own table, written by the operator after the rejection exists, in its own file, `<data>/adw/override-approvals.toml`, with the D5-G3 rules, its own lock and the same path checks, and a loader of its own (provisional, round 4, row 10, 3 to 0, Fix B; it reverses the placement that round 1 chose 3 to 0, so the owner is told). It is not a list under `[[adw_claim_approval]]`, and it is not in `<data>/ext/grants.toml`. That table keeps claim-only coverage (CR-D3) and holds no `override` list. No released build writes the new file, so no earlier build can drop a row of it (Opus, Fable).

```toml
[[adw_override_approval]]
workspace = "/abs/project"
workflow = "ship"
definition_digest = "<64 hex, no prefix>"
run = "<run id>"
phase = "implement"
attempt = 2
rejected_settle_digest = "<64 hex>"
approver = "<operator principal>"
granted_at = "<timestamp>"
justification = "<operator text>"
```

- The attempt key is (run, phase, attempt), as `PhaseSettle` and `EffectKey::derive` use it (`crates/driver/src/adw/mod.rs:397`). The run id is a ULID from `RunStart`. A settled attempt's ordinal is never reused (`crates/adw/src/run.rs:360`, `407`). The writer copies `workspace`, `workflow` and `definition_digest` from `RunStart`. The host requires them to equal the journal, so a row for another workspace, another workflow or an edited definition does not apply (D5-G4).
- A row covers that one attempt and nothing else. It covers no other attempt, phase, run or workflow revision. A phase that runs again after its override gets a new attempt, and the row does not cover it. No row can cover a rejection that does not exist yet, so there are no standing approvals.
- `rejected_settle_digest` is `hex(sha256(id ‖ 0x0A ‖ data))`. `id` is the ASCII `Display` of `EntryId` (26 Crockford characters; `crates/journal/src/entry.rs:13`). `data` is the UTF-8 bytes of `Entry.data` as `Journal::open_with` returns it (`entry.rs:70-83`): no `data: ` prefix, which the frame writer adds (`crates/journal/src/sse.rs:164`), and no trailing line feed. The kind is not hashed. The writer computes it from the journal. It has no option to take a digest from the operator. The host recomputes it at resume. The entry id is assigned at append, so no one can know the value before the settle exists, and a row prepared before the rejection does not match. A golden vector pins the layout (provisional; the layout is Fable's. Opus hashed the stored payload alone and Sonnet named no layout).
- Every D5-G3 rule for `[[adw_claim_approval]]` ("Rules for the table", lines 689-691) also applies to `[[adw_override_approval]]`: `approver` is the authenticated operator principal, and a caller-supplied string does not count; the canonical store path is outside the workspace and every project-writable path, checked at write and at read; the RF-10 hold applies. The approver is never a principal that an executor of the run can act as. That includes the producer of the overridden phase and the executor of any of its dependencies (D8 applied to the approver). The principals an executor can act as are the set that the RF-10 answer defines. While that set is undefined, no approver passes (fail closed). Until the RF-10 design records, on each dispatch, the identity that the executor ran under, an executor counts as able to act as every principal, so no approver passes. Recording the executor identity on `PhaseDispatch` is part of the RF-10 answer, and its kind revision is decided with it; C4 does not cover the dispatch kind (readiness review P2-6). The host takes that identity from the dispatch record, never from its configuration at resume. The writer and the host never compare `approver` with `PhaseDispatch.executor`, which is an executor id such as `native` or `codex`, not a principal (provisional, C6, 3 to 0; the identity record is Fable's condition).
- Every `GrantsFile` writer keeps tables it does not know (Fix A; provisional, round 4, row 10: it stays, for the other tables of the grants file). `GrantsFile` (`crates/ext/src/trust.rs:169-186`) is a typed serde struct with no `deny_unknown_fields` and no catch-all field, `GrantsFile::read` checks no version (`:496-511`), and every writer goes through `locked` (`:574-583`), which reads the file into the typed struct, mutates it and rewrites it field by field. A build that does not know a table therefore drops every row of it the next time it writes any grant. Extension trust, workspace trust and plugin-command approvals all write this file, and every omp version on the machine shares it. `GrantsFile` gains `#[serde(flatten)] other: toml::Table`, and `write` writes it back. This ships in a release before any build honors approvals. Fable says it is still needed for `[[adw_claim_approval]]`; Opus and Sonnet did not say. It no longer protects override rows, which are not in this file, so OV-4 replay check 3 does not depend on it. The derives of `GrantsFile` (`Eq` among them, `trust.rs:168`) may need to change for the new field (implementer note, not checked). Readiness review P1-1, Fix A.
- Scope never covers a mandatory gate, a rejection with a reason code, a `require_independent` phase, or how a consumer treats the phase as an input (OV-6).
- The writer (`omp adw approve`, D5-G3, in an override mode; the command spelling is not specified here) reads the run's journal. It refuses a row for an attempt with no recorded judge rejection, for one that OV-1 items 1 to 7 exclude, for one that already has a row, for a run whose journal has no tail pair, and for a journal whose canonical path is outside `<data>/adw/runs`. The host repeats items 1 to 7 at resume, and refuses a journal outside that directory when it reads (as D5-G3 checks the store, at write and at read). A row matches an attempt when `workspace`, `workflow`, `definition_digest`, `run`, `phase` and `attempt` equal the journal's, whatever its `rejected_settle_digest`. With more than one match there is no override: the host appends nothing and the run keeps waiting (OV-1).
- Once the override settle exists, the row is spent. It matches no other attempt. The row is kept until the run has `RunDone`, because every replay of a journal without `RunDone` requires it (OV-4). After `RunDone` the settle alone is the record. A revoke command removes an unspent row: `omp adw approve --revoke <run> <phase> <attempt>` (provisional spelling; round 4, row 18, 3 to 0), under the lock of the override-approvals file. It is refused once the override settle exists for the attempt. It is not a precondition of the build (Fable). A second matching row, or a wrong row, is removed with it, and the writer refuses a second row.
- Criterion-level scope is not offered. The criteria are fixed by the digest, and no need for it is recorded.
- The table name, the key, the digest layout, the one-row-per-attempt refusal and the writer's read of the journal are provisional (O2; O4 as amended by round 4, row 10). None is built until OV-9 is met.

**OV-3, justification.** The writer prints the attempt's `feedback`, `verdict`, criteria and gate results, then reads the justification interactively. It refuses a non-interactive call. This shows that the writer held the settle. It does not prove that a person read it, and the ADR does not claim that. The justification is the operator's own text, written once in the row. It is not empty after trimming, it is at most 1000 bytes of UTF-8, and it has no control characters. "After trimming" means `str::trim`, and the row stores the untrimmed text. A "control character" is a Unicode `Cc` character (`char::is_control`), so a line feed and a tab are refused. The writer refuses any other value, and the host treats such a row as absent. It never holds judge or producer text. The settle copies it verbatim, so the audit does not depend on the row staying in the store.

**OV-4, the settle record and the run mark (amends D6-G7, RF-5 and the `RunDone` record).** The settle that records an override is a second settle of the same phase and attempt. It is appended after the `Rejected` settle and the `awaiting-override` halt (OV-1), on resume. It has:

- `status` `Accepted`;
- `verdict` `override`. The host settled the phase by override, not by a judge accept, so the value is never `accept` (RF-2's reason). The two `verdict` doc comments are amended to list `override` (`crates/journal/src/runlog.rs:299`, `crates/driver/src/adw/mod.rs:51`);
- `basis` `override` (OV-6);
- `reason` absent. RF-5 codes name host rejections, and the closed table gains no code for an acceptance;
- `feedback` holding the judge's feedback verbatim: the rejection that the override set aside. The `PhaseSettle.feedback` doc comment says "empty otherwise" (`crates/journal/src/runlog.rs:297`) and is amended to say that an override settle holds the set-aside rejection;
- `criteria`, `confidence` and `probability` copied byte for byte from the `Rejected` settle, with `met` unchanged (RF-1);
- `independent` and `independence` copied byte for byte from the `Rejected` settle (D2);
- `judge`, `evidence_digest` and `evidence_blob` present, with the values of the `Rejected` settle (OV-1 item 5, OV-9); `evidence_blob` is a `BlobRef { hash, size }` (round 4, row 15);
- the new field `operator_override`:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub operator_override: Option<Box<OverrideRecord>>, // present only when basis is "override"; boxed so RunRecord stays within the 288-byte assertion (runlog.rs:361); serde encodes it the same way. UNVERIFIED: the box keeps this field at 8 bytes, but D6's unboxed `evidence_digest`, `evidence_blob`, `judge` and `basis` also grow `PhaseSettle`, so the assertion is to be re-measured when D6 lands

pub struct OverrideRecord {
    pub overridden:             Str, // the judge of record's decision: "reject" or "needs-human"
    pub scope:                  OverrideScope,
    pub approver:               Str, // the authenticated operator principal (RF-10)
    pub granted_at:             Str, // from the row
    pub rejected_settle_digest: Str, // 64 lowercase hex, from the row (OV-2)
    pub approval_digest:        Str, // 64 lowercase hex, SHA-256 of the row's canonical bytes
    pub justification:          Str, // OV-3, verbatim
}
pub struct OverrideScope {
    pub workspace: Str, pub workflow: Str, pub definition_digest: Str,
    pub run: Str, pub phase: Str, pub attempt: u32,
}
```

`approval_digest = hex(sha256(json(("omp.adw.override-approval.v1", Row))))`, the tagged tuple of D6-G1 and RF-12. `Row` is a struct with the ten fields of the TOML block in OV-2, in that order. Every field is a JSON string except `attempt`, which is a `u32`. `granted_at` is stored and hashed as a string, not a TOML datetime, and the writer refuses a TOML datetime value. A golden vector pins this encoding, as RF-5 does for the other digests. The evidence an override rests on is the settle's `evidence_digest` (the bundle holds the gate verdict with a receipt hash per check, and the hash of the claim, D6-G4 and D6-G10), the `judge` record with its context digest, the judge's `criteria`, `approval_digest` and `rejected_settle_digest`. The host writes no override settle when any of them is absent; the judge's decision stands. After `RunDone` the audit does not depend on the row staying in the store. Retention (PROVISIONAL, round 6, council choice 2): a bundle that a settle names is kept as long as the run journal holds that settle. The bundle is a manifest of hashes: `diff` and `claim` are `BlobRef { hash, size }`, `files` are hashes, and each gate check holds a receipt hash (D6-G4). Collection roots only what journal entries name and never reads inside a blob (`crates/journal/src/gc.rs:419-469`), so the claim, diff and receipt contents are not roots, and they are removed 5 minutes after they are written (`DEFAULT_GC_GRACE`, `crates/journal/src/blob.rs:264`), long before any operator approves. Without a further rule, "the override's evidence on record" therefore means the gate verdict per check id plus the hashes of the claim, the diff and the files, not their contents. PROVISIONAL (owner holds), the contents behind the evidence: the council majority (round 4, "For the owner (override)" item 3, 2 to 1: Opus and Fable for, Sonnet against) is that "evidence" in the owner's note means the contents, for an attempt that waits for an override and not for every judged settle. The rule written for that majority: for an attempt whose rejection ends in the `awaiting-override` halt, the claim, diff and gate-receipt blobs that its bundle names are kept as long as the run journal holds the settle that names the bundle, and an attempt that does not pause keeps nothing beyond the bundle. The mechanism is NOT specified, because no seat verified one. Opus: root those blobs from the record written after routing (the halt), which needs the halt written inside the 5-minute grace, or collection skipping the blobs of an open run, and the halt carries only a reason string today (round 4, row 8 adds no `halt@2`). Fable: the halt names the blobs, with a re-put before the append as OV-9 does for the bundle; or every judged settle roots them, which is simple and is a storage cost. D6 decides, and the rule is not buildable until it does and the owner has answered. The other reading, which is the text before this rule: the bundle's hashes are the evidence (Sonnet, and Opus before round 4). `operator_override` is optional and skipped when absent, so settles without an override stay at kind revision 1 and serialize to the same bytes (D6-G7). A settle that carries it is journalled as `adw.phase.settle@2`, and `RunRecord::decode` ties the field to the revision: a settle has `operator_override` if and only if its revision is 2 (provisional, C4, 3 to 0; D6-G7 chose no kind bump for the fields it added, which an older build can drop without harm, and an override is not such a field). `recover.rs` carries it like the other settle fields. `RunRecord::encode` (`runlog.rs:390-400`) writes revision 2 exactly when `operator_override` is present, and `RunRecord::decode` (`runlog.rs:409-437`) refuses a mismatch in both directions: today `encode` writes revision 1 for every record (`runlog.rs:400`) and `decode` reads only the kind name, so both halves are new code (provisional, round 6, council choice 4). A revision-2 settle whose `status` is not `Accepted`, whose `basis` is not `override` or whose `verdict` is not `override` fails to decode (readiness review P3-6).

*Replay (provisional, O1 and C3; a required change).* `records_to_replay_events` (`crates/driver/src/adw/mod.rs:318`) and `resume_with` (`crates/driver/src/adw/recover.rs:86-94`) take each record's `EntryId` and stored `data` line with it, because replay recomputes `rejected_settle_digest`. The fold turns a rejected-then-overridden pair into one accepted event. It does so only when all of these hold: the later settle has `operator_override` and kind revision 2; the earlier settle is `Rejected`, for the same phase and attempt; only `Halt` and `Review` records lie between the two. The pair is found by the `operator_override` field and never by the text of the halt reason. The engine then sees one dispatch and one accept.

At every replay of a journal that has no `RunDone`, the host also checks these three things. Otherwise the pair is not folded, and replay fails with `SettleWithoutDispatch`.

1. `operator_override.rejected_settle_digest` equals the digest of the preceding `Rejected` settle entry (OV-2).
2. `scope.run`, `scope.workflow`, `scope.definition_digest` and `scope.workspace` equal `RunStart.run`, `RunStart.workflow`, `RunStart.workflow_digest` and `RunStart.workspace_root`, and `scope.phase` and `scope.attempt` equal the pair's.
3. The override-approvals file (`<data>/adw/override-approvals.toml`, OV-2) holds an `[[adw_override_approval]]` row for the attempt whose canonical-bytes digest equals `approval_digest`. The host passes this lookup into `resume_with`, and the fold receives only the pairs that passed checks 1 to 3. It is a row lookup and not a D5-G3 honoring: a row whose digest matches is accepted even while approvals are not honored, because the override was honored when it was written (provisional, round 4, row 17, 3 to 0, option 1: the replay of one journal must not change with a policy setting). A row that was deleted or rotated fails replay. That is fail-closed, and it can strand a run, so the row is kept until the run has `RunDone` (OV-2; round 4, row 9, 3 to 0). Fable's condition that the error of a stranded run names the missing row and its `approval_digest`, and Sonnet's amendment that the settle record the row's digest so that replay needs no live row, are one seat each and are not adopted (row 9). A fourth check, that the settle's copied fields equal the `Rejected` settle's, is not added (provisional, round 4, row 19, split 2 to 1: Opus for it, Fable and Sonnet against; the test `override_settle_records_the_disposition_and_the_audit_fields` covers the copied fields).

Checks 1 and 2 bind the override settle to the rejection it names. They do not authenticate it: anyone who can append to the journal can read the entry id and the stored line and compute the same digest, and the same writer can append a plain `Accepted` settle with no override at all (the journal links entries by id only, and replay takes an acceptance from the `status` of the settle). Check 3 needs an input that a producer cannot write only while the override-approvals file is isolated. Only the write isolation of OV-9 (the run journal directory, the per-run bundle store and the override-approvals file, all under `<data>/adw`) keeps a forged acceptance out; a signature over the override settle would not (PROVISIONAL, C3, 3 to 0). The host writes or folds an override only for a journal whose canonical path is inside `<data>/adw/runs`, checked at write and at read.

*Run mark (provisional, O5).* `RunDone` gains `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub overridden: Vec<OverriddenAttempt>`, with `pub struct OverriddenAttempt { pub phase: Str, pub attempt: u32 }`. There is one entry for each override settle, in journal order. The host builds the list from the settles in the journal when it writes `RunDone`, not from process memory, so a resumed run also lists the overrides written before the resume. The list includes an override whose acceptance a later rewind invalidated, and a phase overridden twice has two entries. Records without an override replay and serialize to today's bytes. `accepted` keeps its meaning: every phase's last settle is `Accepted`, on any `basis`. Its doc comment says so. `RunExit` and `ResumeOutcome::Finished` carry the same list, and the run summary shown to the operator prints it. A `RunDone` with a non-empty `overridden` is journalled as `adw.run.done@2`, and decode ties `overridden` to the revision the same way (provisional, C4; round 4, row 8, 3 to 0: Fable keeps that a `RunDone` with a mark always shares its journal with an override settle that an older build already refuses, so `adw.run.done@2` is redundant and harmless, and he does not press it). No `adw.run.halt@2` is added: the halt of OV-1 keeps revision 1 and carries its reason string (round 4, row 8; Opus and Sonnet against). `RunDone` loses `Copy` (`crates/journal/src/runlog.rs:352`), and the `RunRecord` size assertion (`runlog.rs:361`) must still pass. A run that halts and never reaches `RunDone` has no run mark. Only the phase settle shows its override. `RunExit` for an overridden run has code 0 and status `Accepted`, and its summary lists each override with the approver and never says that every phase was accepted. A run that waits for an override has code 1 and status `Halted` (OV-1, C8). The status `Halted` for a waiting run is provisional for the first build (round 4, row 6, 3 to 0). Fable's own `RunStatus` variant is the recorded minority, and Opus would revisit it if callers script on exit codes.

**OV-5, how it differs from a judge accept and from claim-only acceptance.**

| | Judge accept | Override | Claim-only |
|---|---|---|---|
| Phase declares criteria | yes | yes | no |
| Required gates | any, all passed | any, all passed | none |
| Judge turn | ran, parsed | ran, parsed | none |
| Judge decision | `accept`, counted (D4-G6) | `reject` or `needs_human` | none |
| Settled after a `Rejected` settle of the same attempt | no | yes, after a halt (OV-1) | no |
| `status` | `Accepted` | `Accepted` | `Accepted` |
| `verdict` | `accept` | `override` | `accept` with `criteria` absent, as the claim path writes today (`production.rs:1127`) |
| `basis` | `judge` | `override` | `claim` |
| `judge`, `evidence_digest` | present | present, required | `judge` absent (RF-3) |
| `operator_override` | absent | present | absent |
| `feedback` | empty | the judge's feedback | empty |
| Completion claim | not required | no item of its own: every bundle holds one (D6-G4; PROVISIONAL (owner holds), OV-1 after item 8) | required |
| Phase sets `accept_on_claim` | not required | not required (PROVISIONAL (owner holds), O3; OV-1 after item 8) | required |
| Approval needed | no | a per-case `[[adw_override_approval]]` row for the attempt, in its own file, with a justification (OV-2) | the OD-2 digest row (`[[adw_claim_approval]]`) |
| Listed in `RunDone.overridden` | no | yes | no |
| Verified input (D5-G2) | yes | no | no |

**OV-6, `basis` precedence and verification (amends RF-6, D5-G2 and D6-G7).** The `basis` order is judge, override, gate, claim. `judge` and `override` exclude each other, because one needs a counted accept and the other a `reject` or `needs_human`. `override` comes before `gate`, so a gate pass never relabels an overridden phase as verified. `judge` and `gate` are verified. `override`, `claim` and an absent `basis` are not. A consumer with `verified_inputs = true` halts before dispatch with `unverified-input: <producer phase>` (RF-6). An override never changes `met`, `resolved`, a gate result or the bundle.

**OV-7, `require_independent`.** A phase that sets `require_independent` asks for an independent accept, and an override is not one. The host writes no override on such a phase, the halt of OV-1 is not written, and the judge's decision stands. D5-G6 and D5-G7 are unchanged. The owner kept this rule (2026-12-25). An `independence-required` rejection is already excluded by its code (OV-1 item 3).

**OV-8, `needs-human` (owner, 2026-12-25: reversed).** An override may apply to a judge's `needs_human` decision as it may to a `reject`, under OV-1. `operator_override.overridden` is then `needs-human`. A `needs-human` settle that carries an RF-5 code has no override. That includes `reviewer-floor` (RF-9), which the host writes when a reviewer's decision blocked a synthesizer `accept`, with `verdict` `needs-human` when a reviewer returned `needs_human` (line 854). A recipe phase whose reviewer returned `needs_human` or `unparseable` is also outside, when the synthesizer decided `reject` as well (OV-1 item 2; provisional, round 4, row 5, split 2 to 1). Mandatory gates and failed or unverified evidence stay outside every override (OD-2, the owner's decision on council point D3). Until the `NeedsHuman` Run state (line 275) exists, `needs_human` settles `Rejected` (D4-G1), and OV-1 applies through the halt. Once that state exists, a judge `needs_human` on an eligible attempt pauses there, the operator's per-case approval is the only way the pause ends in `Accepted`, and it settles as an override under OV-1 to OV-4. No other human answer accepts the phase. The second half of this rule is provisional (round 4, row 2, 3 to 0): the drafter's text stands, and the principle is confirmed, that a human answer that turns `needs_human` into `Accepted` without a new judge decision is an override and meets OV-1 to OV-4 and OV-9. The mechanism is open and belongs to the record that defines the state: where the pause sits relative to `on_reject` and the terminal-only rule, and whether the human may answer the judge's question and have the judge decide again, which ends in a judge accept with `basis` `judge` and is not an override.

**OV-9, RF-10 option A.** An override is exercised only through an honored per-case approval. Under option A no approval is honored, so the host writes no `RunHalt` with `awaiting-override`, no `basis` `override`, no `operator_override` and no `RunDone.overridden`. A rejected phase settles `Rejected`, and the run ends with the `RunDone` that it ends with today. A journal that already holds an `awaiting-override` halt, read while approvals are not honored, is not overridden: resume appends nothing, and the run keeps waiting (OV-1). PROVISIONAL (owner holds), RF-10 option B: option B does not release per-case overrides. The council majority (round 4, 3 to 0) is that a producer that runs as the operator can write a row for its own rejected attempt, which turns operator approval into producer self-approval. Only the owner can accept option B for overrides, naming that risk; only then would this rule change. A journal that already holds an override settle is replayed while approvals are not honored (OV-4, check 3), and a waiting run can be closed with the decline command (OV-1). The override path is built only after all of these:

- RF-10 is answered with option D, or with option C together with a write-isolation design that meets the write-isolation condition below. Option C alone does not release the path, because it records no executor identity per dispatch and gives signatures, not isolation. Option B does not release per-case overrides, because under option B a producer can write a row for its own rejected attempt. Only an owner decision that names this risk can change this (PROVISIONAL (owner holds), RF-10 option B);
- D5 releases the store (D5-G3) with the override-approvals file of OV-2, criteria (D5-G1) and the read-only judge turn (D5-G9; provisional, round 4, row 13, 3 to 0);
- a release of `GrantsFile` that keeps tables it does not know has shipped (OV-2, Fix A; provisional, round 4, row 10), so that no build still in use drops a row of another table of the grants file on an unrelated grant write. It does not protect override rows, which live in their own file; it stays a precondition because the override path ships with D5-G3 honoring, and the claim rows live in the grants file;
- D6 releases the evidence bundle and digests;
- D6 writes the canonical bytes of every bundle that a judged settle names (D6-G1) to a per-run blob store, so that the blob's address is `evidence_digest`. The put, or a re-put, which refreshes the modification time (`blob.rs:401-407`), comes immediately before the settle append, so that a judge turn longer than the 5-minute grace cannot leave the blob unrooted. The claim and diff blobs that the bundle names are not needed to decide an override (item 4 reads `gate`; A5 compares hashes) and are not roots (PROVISIONAL (owner holds): the contents behind the evidence, OV-4). The bytes are exactly the D6-G1 canonical tagged-tuple JSON, with no re-encoding. The settle names the blob in a shape that blob collection keeps as a root (`evidence_blob`, a `BlobRef { hash, size }`: provisional, round 4, row 15, 3 to 0, council question 3; `crates/journal/src/gc.rs:430-440` roots an object that has a `hash` and a `size` or `byte_len`, `:419-469` also roots `{h, n}` objects and `artifact://sha256/` and `blob:sha256:` strings (`:456`), and a bare 64-hex `evidence_digest` is not a root). An unreferenced blob is removed 5 minutes after it is written (`DEFAULT_GC_GRACE`, `crates/journal/src/blob.rs:264`). The store is outside every session blob namespace, so session collection (`crates/app/src/gc_cmd.rs:93-100`) never sweeps it. The per-run store is a `BlobStore` rooted at `<data>/adw/runs/<run id>.blobs/`, so the run-journal isolation boundary covers it (PROVISIONAL DRAFTER CHOICE; the path is the readiness review's proposal, and any named path inside the isolated directory will do). It is collected only by a pass that holds the run journal's lock or reads the journal with `runlog::vocabulary()`. No pass runs until D6 names the command. A bundle that a settle names is kept as long as the run journal holds that settle (PROVISIONAL, round 6, council choice 2; OV-4 states what the bundle does and does not keep). The contents behind the bundle's hashes (claim, diff, gate receipts) are not roots, and collection never reads inside a blob, so they are removed 5 minutes after they are written. None of this is wired today: ADW code has no `BlobStore`, and `journal_blob_roots` (`gc.rs:395-469`) reads journals with the builtin vocabulary, in which the run kinds are not registered, so a run journal given to it fails closed with `JournalError::NewerRevision` (`crates/journal/src/lib.rs:466`). The wiring is a required change: every collection pass over the per-run store reads that run's journal with `runlog::vocabulary()` (`Journal::scan_with`, `crates/journal/src/lib.rs:213-220`) and takes it as the root source (provisional, C1, 3 to 0 after the round 4 re-vote, row 7, and the journal route of row 16, 3 to 0, with no retention pin; Fable withdrew his minority of putting the exact bytes in the `Rejected` settle, see the alternatives table);
- write isolation, as a condition of its own, covers the run journal directory (`<data>/adw/runs`), the per-run bundle store and the override-approvals file (`<data>/adw/override-approvals.toml`), so that one tree, `<data>/adw`, names what option D protects (Fable; provisional, round 4, rows 10 and 11). RF-10 option C signs rows and gives no isolation, so it does not meet this condition; option D does (provisional, C3, 3 to 0);
- D5-G10 names the security-gate source, so that OV-1 item 4 covers every security gate (D5-G10 says that source is open; PROVISIONAL (owner holds), the council did not agree, and OV-1 item 4 states both readings);
- the halt at both settle sites, the resume order, the replay fold and its three checks (check 3 as a lookup that the host passes in), the `RunDone` list, the kind registration of OV-1 and OV-4, the decline command and the revoke command (OV-1, OV-2), the override-approvals file with its writer and loader (OV-2), and the shared disposition function with its display sites (OV-4, code-change list) are built, each with its test;
- a readiness review by a fresh-context reviewer has read OV-1 to OV-9 as they stood in round 6 (the round 8 rewrite is covered by the second readiness review, recorded under "The second readiness review (after round 8)"; round 6: one reviewer in a fresh context, of the same model family as the drafter, not a council; READY-AFTER-FIXES, text only; it does not release the build). Its isolation record: the isolation of the run journal directory, the bundle store and the override-approvals file is not enforced today, and no design for enforcing it exists. Run journals live at `<data>/adw/runs/<run>.oms` (`crates/app/src/adw_cmd.rs:159`) and the override-approvals file of OV-2 is to sit at `<data>/adw/override-approvals.toml` beside them (the grants store at `<data>/ext/grants.toml`, `crates/ext/src/trust.rs:40-43`, is where the drafts before round 4 placed it), and any process that runs as the operator's OS user can write both (RF-10 finding 10). `envd` has a `deny_write` sandbox path list (`crates/envd/src/policy.rs:389`, empty by default at `:412`) that could be part of option D, but it would not cover delegated executors that run outside `envd` (the reviewer's reading; not every executor launch was traced). Resume accepts any journal path (`RunRef::Journal`, `crates/driver/src/adw/resume.rs:30`), which is why the journal-path checks of OV-2 are needed. The isolation half of this condition stays unmet until RF-10 is answered (readiness review P2-6). The final text still needs a fresh-context pass by reviewers that saw no draft, and Opus adds a review by a model from another provider (provisional, round 4, row 12, 3 to 0 on the pass). The three round 4 seats are the same seats as before and are not that pass.

**For the owner to confirm (OV).** The owner's answers of 2026-12-25 settle OV-7, OV-8, the per-case flow and the run mark. The mechanism is the council's provisional answer (section "Provisional answers: override mechanism"). The points that no one has answered are listed under "Still open (override)" at the end of that section.

Tests (OV). "Journal" means the records that the run log holds after the call. "Refuses" means the writer exits with an error that names the rule and writes no row.

OV-1, eligibility:
- `override_is_possible_only_when_items_1_to_6_hold`: for each of items 1 to 6 failing, the journal ends `Rejected` settle then `RunDone { accepted: false }`, with no `RunHalt`. One case for each `SettleReason` variant, from an exhaustive match, so a new code does not compile until its case exists. A gate rejection of a phase whose producer finished is one case (no judge turn ran): its settle has no `judge` and the journal ends in `RunDone`. This test covers items 1 to 6; item 7 is covered by `retried_attempt_is_not_eligible` and `rewound_attempt_is_not_eligible`. The live `reviewer-floor` case, and the no-halt half of `needs_human_with_a_reviewer_floor_code_is_never_overridden`, wait for D7. Until then both are checked at the writer and at resume from a recorded settle.
- `review_phase_rejection_is_never_eligible`: a terminal `reject` of an explicit `Review` phase, with one consumed producer and with several, gets no halt whatever its settle carries (the journal ends `Rejected` settle then `RunDone`), and the writer refuses a row for it. provisional, round 4, row 4 (split 2 to 1); the owner is told.
- `item_4_reads_the_bundle_gate_summary`: a bundle with `gate` `Some` and `verdict` `Pass` passes item 4. `Fail` and `Inconclusive` give no override. `gate` `None` passes only when the phase declares no `required_gates`.
- `retried_attempt_is_not_eligible`: with `on_reject = retry` and an attempt left, attempt 1 is rejected and attempt 2 is dispatched. A row for attempt 1 is refused, and the writer names the dispatch record. With the row in the store, the host ignores it.
- `rewound_attempt_is_not_eligible`: a `correct` rewind invalidates the phase after its rejection. A row for the earlier attempt is refused and ignored, as in the previous case.
- `run_that_reached_run_done_cannot_be_overridden`: for a journal that ends in `RunDone`, and for one that ends in a `RunHalt` with another reason, the writer refuses and the host writes nothing.
- `override_applies_in_a_workflow_that_never_set_accept_on_claim`: PROVISIONAL (owner holds), `accept_on_claim`. A workflow with no `accept_on_claim` and a judged phase without `require_independent`, whose terminal rejection meets items 1 to 7, ends in the `awaiting-override` halt and can be overridden. If the owner chooses the flag reading, this test is replaced by one that expects no halt without the flag.

OV-1, the pause:
- `terminal_eligible_rejection_ends_in_an_awaiting_override_halt`: with approvals honored, the journal ends `Rejected` settle then `RunHalt` with the reason `awaiting-override: <phase> attempt <n>`, and has no `RunDone`. `RunExit` reports a halted run, exit code 1. One case per route of OV-1 item 7: on_reject = halt; retry with the last attempt rejected; correct with no upstream phase; correct with an upstream phase that has no attempt left.
- `recovered_terminal_rejection_ends_in_an_awaiting_override_halt`: an interrupted attempt that recovery settles as a terminal `Rejected` settle ends the same way, at the second settle site (`settle_attempt`), using a test host whose `settle_recovered` returns a judged result. A recovered settle that carries no `judge` or `evidence_blob` gets no halt, and the journal ends in `RunDone` (council choice 5).
- `cancel_during_the_terminal_settle_keeps_the_pause`: the cancel is requested after the settle append, at `Failpoint::AfterSettleAppend` (`mod.rs:537`), using a failpoint that cancels instead of crashing. The journal ends with the `Rejected` settle and then the `awaiting-override` halt, not a `cancelled` halt, and has no `RunDone`. A second case cancels before the check at `mod.rs:511`: the journal ends in a `cancelled` halt with no settle, and resume recovers the attempt as today.
- `crash_between_terminal_settle_and_halt_keeps_the_pause`: a crash at `Failpoint::AfterSettleAppend` (`mod.rs:537`, `recover.rs:276`) after the `Rejected` settle is appended and before the halt is appended. Resume appends the `awaiting-override` halt, and the case can still be overridden. A second case changes the work tree before the repairing resume: the halt is still appended, and the later override is refused for `workspace-moved` and keeps waiting. A third case ends the journal in an eligible `Rejected` settle with no halt while approvals are not honored: resume appends no halt.
- `crash_repair_after_a_non_terminal_rejection_writes_no_halt`: a crash after the `Rejected` settle of an attempt that `on_reject = retry` routed to a retry. Resume writes no halt and dispatches attempt 2.
- `correct_with_exhausted_upstream_halts_naming_the_rejected_phase`: with `on_reject = correct` and an upstream phase with no attempt left, the halt reason names the rejected phase and its attempt, not the upstream phase, and the override applies to the rejected phase.

OV-1, the resume:
- `resume_with_one_matching_row_appends_one_override_settle_and_continues`: the journal gains one `Accepted` settle (`basis` `override`) after the halt, the run dispatches the next phase, and the `Rejected` settle is byte-identical to before. A `Review` record between the settle and the halt, or after the halt, does not break the tail pair.
- `resume_without_a_row_appends_nothing`: the journal is byte-identical to before the resume. The run exits 1 with status `Halted`, prints a line that contains `Halted: awaiting-override: <phase> attempt <n>` (the CLI line is ``Workflow `<w>` Halted: <reason>.``, `crates/app/src/adw_cmd.rs:133-140`), one line that names the approve command and one line that names the decline command, and a second resume gives the same result.
- `changed_workspace_since_the_judgement_gives_no_override`: a row on file and a workspace that moved since the judgement: the journal is unchanged, the run keeps waiting, and `RunExit.reason` is `override refused for <phase> attempt <n>: <first failed check>`. A second case has the stored bundle missing, and a third has it altered so that its SHA-256 differs from `evidence_digest`: the same result. In every case no gate and no executor runs, and the failed check is named. Further cases: two rows name rows, a foreign digest names digest, a failing item names items, a failing gate summary names gate. A case that fails both digest and workspace-moved names digest (the fixed order of OV-1).
- `crashed_or_concurrent_resume_never_writes_a_second_override_settle`: a resume crashes right after the override append (at `Failpoint::AfterOverrideAppend`), and a second resume that read the journal before that append runs next. The journal holds exactly one override settle and replays.
- `tail_pair_after_a_non_terminal_rejection_is_refused`: a journal whose tail is a `Rejected` settle that `on_reject = retry` routed to a retry, followed by a `RunHalt` with the string that the host would write: resume appends nothing, and `RunExit.reason` names `not-terminal`.
- `resume_whose_in_memory_replay_fails_appends_nothing`: a row on file and a journal for which the in-memory replay with the override settle fails: the journal is byte-identical to before, and `RunExit.reason` names `replay`.
- `bundle_a_settle_names_survives_collection_while_the_journal_holds_the_settle`: after `RunDone` and a collection pass past the grace, the bundle that a settle's `evidence_blob` names is still readable and its SHA-256 equals `evidence_digest`. The claim blob that the bundle names is gone after the grace (its contents are not promised).
- `bundle_survives_blob_collection_while_the_run_waits`: a run halts at `awaiting-override`, a collection pass that takes the run journal as a root source runs after the default grace has passed, and resume with a matching row still loads the bundle and writes the override settle.
- `bundle_put_is_refreshed_before_the_settle_append`: a judge turn that outlasts the collection grace, then a collection pass before the settle append, does not remove the bundle, because the put or re-put comes immediately before the append (OV-9).
- `decline_command_closes_a_waiting_run_as_rejected`: for a waiting run (a tail pair), the decline command appends exactly one `RunDone { accepted: false }` and nothing else, needs no approval row, and the run then reports what a run that ends in `RunDone { accepted: false }` reports today. A matching row that is on file afterwards gives no override, because the journal ends in `RunDone` (provisional, round 4, row 3).
- `decline_command_refuses_a_case_that_is_not_waiting`: the journal is byte-identical to before, and the command names the refusal, for a journal that has `RunDone`, a journal with no tail pair for that phase and attempt, another phase or attempt, and an attempt that already has an override settle. After a decline, a resume with a matching row refuses for the same reason, and after an override the decline command refuses.
- `contents_behind_the_evidence_survive_while_the_run_waits`: PROVISIONAL (owner holds), deferred until the owner answers and D6 names the mechanism (OV-4). After the `awaiting-override` halt and a collection pass past the grace, the claim, diff and gate-receipt blobs that the bundle names are still readable and hash to the values in the bundle, for as long as the run journal holds the settle that names the bundle. For a judged attempt that did not pause, those blobs are gone after the grace.

OV-2, scope:
- `override_row_covers_exactly_one_attempt`: a change to the run, the phase, the attempt, the workspace, the workflow or the definition digest gives no override.
- `approval_prepared_before_the_rejection_does_not_match`: a row whose `rejected_settle_digest` was computed from another settle, including a settle with identical payload at another entry id, gives no override.
- `two_rows_for_one_attempt_give_no_override`: the host appends nothing and does not choose, also when only one of the two carries the right `rejected_settle_digest` (a row matches on the six scope fields), and `RunExit.reason` says that more than one row matches. The writer refuses the second row.
- `claim_approval_row_does_not_override_a_rejection`: an OD-2 `[[adw_claim_approval]]` row, with no override row, gives no override (replaces the R2 test).
- `override_row_store_obeys_the_d5_g3_rules`: a store path inside the workspace, and an approver that is not an authenticated operator principal, are refused at write and ignored at read.
- `approver_the_run_can_act_as_is_refused`: a row whose approver is in the set of principals that an executor of the run can act as, including the producer of the phase and the executor of one of its dependencies, is refused at write and ignored at read. While the set is undefined, no approver passes. The identity comes from the dispatch record and not from the configuration at resume, and the comparison does not use `PhaseDispatch.executor`.
- `override_refused_for_a_journal_outside_the_runs_directory`: a run journal whose canonical path is outside `<data>/adw/runs` (resume takes any path) gets no row from the writer, and the host neither writes nor folds an override for it.
- `phase_that_re_runs_after_its_override_is_judged_afresh`: with `on_reject = halt` and attempts left on the overridden phase, after an override a downstream `correct` sends the phase back. The new attempt is dispatched and judged, the spent row does not cover it, and `RunDone.overridden` keeps the first entry.
- `grants_file_keeps_tables_it_does_not_know`: an extension grant write through `GrantsFile::locked` leaves an `[[adw_claim_approval]]` row and a table that this build does not define byte-equal in their fields (Fix A; provisional, round 4, row 10).
- `override_rows_live_in_their_own_file`: the writer puts an `[[adw_override_approval]]` row in `<data>/adw/override-approvals.toml` and none in `<data>/ext/grants.toml`, an extension grant write leaves the override-approvals file byte-identical, and a row placed in `grants.toml` gives no override (provisional, round 4, row 10).
- `revoke_removes_an_unspent_row_and_is_refused_after_the_override_settle`: the revoke command removes the row for one attempt and leaves other rows, and the host then finds no row; for an attempt that has an override settle it refuses and the row stays (provisional, round 4, row 18).

OV-3, justification:
- `override_justification_is_shown_the_feedback_first_and_validated`: the writer prints `feedback`, `verdict`, criteria and gate results before it prompts. It refuses a non-interactive call. Empty, over-long and control-character values are refused (a line feed and a tab count as control characters, and the row keeps the untrimmed text), and the host treats such a row as absent.

OV-4, record, replay, run mark and display:
- `override_settle_records_the_disposition_and_the_audit_fields`: the settle has `status` `Accepted`, `verdict` and `basis` `override`, no `reason`, the judge's feedback, criteria and `met` unchanged, `judge`, `evidence_digest` and `evidence_blob`, `independent` and `independence` as the judge's. Every field that the settle copies from the `Rejected` settle (`feedback`, `criteria`, `confidence`, `probability`, `independent`, `independence`, `judge`, `evidence_digest` and `evidence_blob`) is byte-equal to it (round 4, row 19). `operator_override.justification` equals the row's text byte for byte. `approval_digest` and `rejected_settle_digest` equal the golden vectors (tagged tuple with a string `granted_at`; id, line feed and `Entry.data` without the `data: ` prefix), and `approval_digest` can be recomputed from the settle. A missing digest or judge record gives no override.
- `override_records_use_the_next_kind_revision`: the override settle's kind is `adw.phase.settle@2`, a `RunDone` with a non-empty `overridden` is `adw.run.done@2`, and every other record, the `awaiting-override` halt included, keeps revision 1 (round 4, row 8). A revision-1 settle that carries `operator_override`, a revision-2 settle without it, a revision-1 `RunDone` with a non-empty `overridden` and a revision-2 `RunDone` without it, and a revision-2 settle whose `status` is not `Accepted`, whose `basis` is not `override` or whose `verdict` is not `override`, each fail to decode. `RunRecord::encode` writes revision 2 exactly when `operator_override` is present on a settle or `overridden` is non-empty on a `RunDone`, and revision 1 otherwise.
- `replay_folds_a_rejected_then_overridden_pair_into_one_acceptance`: `records_to_replay_events` returns one dispatch and one accepted settle for the pair. The engine reaches the next phase. A resumed run reports the phase as accepted, from the last settle.
- `a_second_settle_that_is_not_an_override_pair_still_fails_replay`: a second settle without `operator_override`, one for another attempt, and one with a record other than `Halt` or `Review` between the two, each fail with `SettleWithoutDispatch`.
- `override_settle_with_a_wrong_digest_or_scope_fails_replay`: an override settle whose `rejected_settle_digest` differs from the preceding `Rejected` settle's digest, or whose `scope.run`, `scope.workflow`, `scope.definition_digest`, `scope.workspace`, `scope.phase` or `scope.attempt` differs from the journal's, fails replay with `SettleWithoutDispatch`.
- `replay_of_an_override_settle_needs_its_approval_row`: an override settle whose `approval_digest` matches no row in the override-approvals file fails replay while the journal has no `RunDone`. After `RunDone` the journal is reported without a replay.
- `override_settle_replays_after_honoring_is_withdrawn`: a journal with an override settle and its row on file replays while approvals are not honored (option A restored), and the run continues or reports `Finished`. With the row deleted the same journal still fails replay (provisional, round 4, row 17).
- `run_done_lists_overridden_attempts_from_the_journal`: `RunDone`, `RunExit` and `ResumeOutcome::Finished` list `{ phase, attempt }` for each override settle in journal order, including one written before a resume. `accepted` is unchanged.
- `waiting_run_exits_1_and_overridden_run_exits_0_listing_the_overrides`: the output of `run` and `resume` for a waiting run contains `Halted: awaiting-override: ...` with exit code 1, and `adw://` shows the run as `halted: awaiting-override: ...` (`crates/envd/src/tool_url/adw.rs:340`, `:352`). For an overridden run it is exit code 0, one line for each override with the phase, the attempt and the approver, and no sentence that every phase was accepted. A `Review` record after the halt shows "in progress" in the resolver (accepted, round 4, row 20).
- `shared_disposition_function_marks_override_settle_and_run_done`: the function in `omp_journal::runlog` returns "overridden" for a settle that has `operator_override` and for a `RunDone` with a non-empty `overridden`, from those fields only, never from the `verdict` text or a halt reason.
- `adw_detail_marks_an_overridden_attempt`: the `adw://` detail line for the attempt reads `rejected, overridden by <approver>: <set-aside feedback>` and never a bare `accepted` (`adw.rs:401-403`, `:436-443`).
- `adw_result_line_lists_the_overrides`: for an overridden run the `adw://` result line lists `RunDone.overridden` and not "Done: every phase was accepted." (`adw.rs:350`).
- `adw_listing_marks_an_overridden_run`: the run listing (`outcome()`, `adw.rs:336-345`) marks an overridden run and does not print a bare `done`.
- `re_resume_of_an_overridden_run_lists_the_overrides`: resuming a journal that already ends in `RunDone` with a non-empty `overridden` (`crates/driver/src/adw/recover.rs:97-103`, `resume.rs:158-164`) returns a `RunExit` and a `ResumeOutcome::Finished` that list the overrides, and the CLI prints no "accepted every phase" (`adw_cmd.rs:132`, `:315`).
- `records_without_an_override_serialize_and_replay_unchanged`: settles and `RunDone` without an override serialize to today's bytes, and a recovered override settle keeps its record.

OV-5 and OV-6:
- `override_is_a_distinct_disposition_from_judge_accept_and_claim`: the three paths give `basis` `judge`, `override` and `claim`. A judge accept with an override row on file settles `judge` and is not listed.
- `overridden_phase_is_not_a_verified_input`: a consumer with `verified_inputs = true` halts with `unverified-input: <phase>`. The RF-6 test `basis_precedence_is_judge_then_override_then_gate_then_claim` stays, with a case where the gates passed with an admitted check and `basis` is still `override`.

OV-7 and OV-8:
- `override_refused_under_require_independent`: the journal ends `Rejected` settle then `RunDone`, with no halt, and the writer refuses.
- `needs_human_is_overridden_like_a_reject`: a `needs_human` on an eligible terminal attempt halts as in OV-1, and the override settle has `overridden` `needs-human`.
- `needs_human_with_a_reviewer_floor_code_is_never_overridden`: a settle with `verdict` `needs-human` and `reason` `reviewer-floor` gets no halt, and the writer refuses. The case is built from a recorded settle and needs no recipe.

OV-9:
- `no_override_while_approvals_are_not_honored`: with option A and a valid row on file, the journal ends `Rejected` settle then `RunDone`, with no halt, no override and no `overridden`. A journal that holds an `awaiting-override` halt is left unchanged by a resume, and the run keeps waiting.
- `option_b_does_not_release_per_case_overrides`: PROVISIONAL (owner holds), RF-10 option B; under the OS-user principal (option B), a valid row gives no override and no `awaiting-override` halt is written.
- `collection_roots_the_evidence_blob_of_a_run_journal`: blob collection given a run journal returns roots and does not fail with `NewerRevision`, and it keeps the blob that `evidence_blob` names while it removes an unreferenced blob after the grace.

D5-G9, the judge turn (round 4, row 13):
- `judge_turn_cannot_write_the_work_tree`: a judge turn that tries to write the work tree is refused, and the settle's `diff` and `files` equal the producer's. Until that is built, a judge turn that writes makes the A5 check refuse the override (OV-1).

Deferred until D7 is READY: `override_applies_to_the_synthesizer_decision_of_a_recipe` (OV-1 item 2), `reviewer_needs_human_blocks_an_override_of_a_synthesizer_reject` (a recipe whose reviewer returned `needs_human` or `unparseable` gets no halt and no row, whatever the synthesizer decided; provisional, round 4, row 5, split 2 to 1) and `override_record_lists_every_reviewer_decision` (the writer shows them and the record holds them). Deferred until the `NeedsHuman` Run state exists: the pause of OV-8 under that state. Deferred until the owner or D5 names the security-gate source: the OV-1 item 4 test for a gate of that source (PROVISIONAL (owner holds)). Deferred until the owner answers and D6 names the mechanism: `contents_behind_the_evidence_survive_while_the_run_waits`.

### Alternatives considered (override)

| Alternative | Why not |
|---|---|
| A new `SettleStatus::Overridden` | D5-G8 adds no status variant. Every match on status and every dependency check would change. `Accepted` with `basis` `override` keeps the dependency meaning and carries the difference. |
| An RF-5 code such as `operator-override` | `reason` names host rejections and is absent on an accepted settle. A mixed table would make "reason present" stop meaning "the host rejected". |
| A separate event after a `Rejected` settle, while `on_reject` can still route | The `Rejected` settle would route `on_reject` first, and recovery would see two outcomes for one attempt. The override settle is therefore written only after the route has ended in its terminal halt (OV-1), so recovery sees one routed outcome and then one acceptance. It is never available for a rejection that `on_reject` retried or corrected. |
| `verdict` `accept` | The gate and claim paths already write `accept` with no judge record (`production.rs:1041` and `1127`), so the value would not tell an override from them. The owner ruled that the override is a separate disposition. |
| `verdict` `reject` with status `Accepted` | It is the reader-mapping fault RF-2 avoided. The judge's decision is kept in `operator_override.overridden`. |
| A standing approval | The operator would write the justification before any rejection exists and would not have read the feedback. The owner ruled it out on 2026-12-25. |
| An override that counts as verified | The owner's note forbids it. |
| Replacing the `Rejected` settle, or reopening `RunDone` | The journal is append-only and a `Done` record is final (`crates/journal/src/runlog.rs:440-447` and `:592-595`). A replacement would also destroy the digest that proves the order. |
| A pause at every eligible rejection | It would stop retries and corrections while an approval that usually never comes is awaited. The pause is only at the rejection that ends the run (provisional, O1). |
| A resume with no row that appends `RunDone { accepted: false }` | Opus's first view. An early or scripted resume, a second row or a touched file would end the case for good. All three seats later chose to append nothing (C7). |
| The bundle's exact bytes in the `Rejected` settle | Fable's minority view (C1); he withdrew it in round 4, row 7, so C1 is 3 to 0. It needs no store and no retention rule, but the `Rejected` settle is appended before the engine routes the rejection, so it would need a route prediction or the bytes on every eligible rejection; a settle near the 1 MiB cap is parsed by every reader; and an attempt over the cap cannot be overridden. |
| Rebuilding the bundle at resume | The gates cannot run again, and the claim bytes are gone after the process exits. |
| An eligible explicit `Review` phase (Fable: the `Review`'s own gates passed and exactly one producer was consumed; Sonnet: exactly one consumed producer, item 4 resting on `judge` being present) | Round 4, row 4, 2 to 1 against. A `Review` settle needs a second A5 path (Opus), and a `Review` runs with the host's write posture today. Widening later is one rule and strands nothing, while narrowing later would strand waiting runs (Fable), so Fable's rule is the one to take when an author asks. |
| A waiting run that ends by expiry | A clock would enter replay and end a case with no human act (round 4, row 3). |
| No decline command | A run with no end record holds its work tree and shows `Halted` for ever, and the usual case is that no operator overrides. All three seats require the command before the path is released (round 4, row 3). |
| Override rows in the grants file, protected by Fix A alone | Fix A protects only builds that contain it, and a released build that rewrites the grants file drops a table it does not know (Opus, Fable, Sonnet). Round 4, row 10, 3 to 0 for a separate file. It reverses a 3 to 0 vote of round 1, so the owner is told. |
| `adw.run.halt@2` | Round 4, row 8: Opus and Sonnet against, because it adds a third kind for the same fact. The halt keeps revision 1 and carries its reason string. |
| `RunDone` at revision 1 (Fable) | Round 4, row 8, 3 to 0 for `adw.run.done@2`. Fable calls the revision redundant and harmless and does not press it. An older reader must refuse an override journal (Sonnet). |
| An own `RunStatus` variant for a waiting run (Fable) | Round 4, row 6: kept as the minority. `Halted` with exit code 1 stays for the first build. Opus and Sonnet would revisit it if callers script on exit codes. |
| Replay check 3 that fails when approvals are no longer honored | Round 4, row 17, 3 to 0: the replay of one journal must not change with a policy setting, and the override was honored when it was written. |
| The override settle records the row's digest so that replay needs no live row (Sonnet) | Not adopted (round 4, row 9). ADR 0053 already records `approval_digest`, and a digest alone does not authenticate (C3). |

### What the review changed (2026-12-25)

A judge and a reviewer, each in a fresh context, read the draft. The judge found that the design carries out the owner decision. The reviewer found that the text was not ready. Both hold: the design did not change, and the text did. Each finding was checked against the source before it was applied. This is not the readiness review that OV-9 requires.

- **Council D3 ruling.** It still said the judge prevails, with no note. Confirmed: the pass had not touched it. It is marked superseded in part.
- **D5-G3, D5-G8 and Fix 7.** None named `override`. Confirmed. Each has a dated amendment.
- **RF-2 ruling.** Its reason said an override would make evidence verified, which OV-6 denies. Confirmed. The reason now names the RF-5 code (`crates/driver/src/adw/verdict.rs:84`).
- **OV-5.** The table said a claim-only settle has no `verdict`. The code writes `accept` on the gate and claim paths (`crates/driver/src/adw/production.rs:1041` and `1127`). The table and the alternatives row are corrected.
- **OV-1.** The settled fields cannot tell a judge `reject` from a gate rejection. Confirmed (`production.rs:1059`, `1081` and `1102`). OV-1 now says the host decides from the parsed decision.
- **OV-4.** The `verdict` doc comments and the hashed row fields were not stated. Confirmed (`crates/journal/src/runlog.rs:297-304`, `crates/driver/src/adw/mod.rs:51`). Both are stated.
- **Tests.** Eight behaviours had no named test, and the `approval_digest` check compared the digest with itself. Confirmed. Six tests are added, one is listed as deferred, and two are widened.
- **OV-7.** It was not marked as the drafter's choice. Confirmed. It is marked, and the points for the owner follow OV-9.
- **Line cites.** "line 230" and "line 283" in the new text did not point at OD-2 and D6-G7. Confirmed. The new text cites the rule ids. Older cites in this record have the same fault and are not changed here.

## Owner answers of 2026-12-25 on the override narrowings

Owner answers given in a form on 2026-12-25, relayed by the agent. Each item had been through the EGM council, a judge, a reviewer and the advisor, which left it to the owner.

- **OV-7 kept.** No override applies to a phase that sets `require_independent`. The judge's `reject` stands there.
- **OV-8 reversed.** An override may apply to a judge's `needs-human` decision, like any other discretionary rejection. Mandatory gates and failed or unverified evidence stay outside every override (OD-2, the owner's D3 decision).
- **No standing approvals.** The operator approves each override after the rejection exists and after reading its feedback. The approval names the rejected attempt it overrides. An approval written before the rejection does not count. OV-1 to OV-5, the alternatives table and their tests are to be revised to this per-case flow.
- **Run-level mark added.** The run's final record (`RunDone`) lists the phases settled by an override, so the run result shows it and the audit is not only on the phase settle.
- **Next:** revise OV-1 to OV-9 and their tests for the per-case flow, the `needs-human` change and the run-level field, then a readiness review. RF-10 option A still holds: no override can be exercised until approvals are honored.

## Provisional answers: override mechanism (council, 2026-12-25)

The questions that the draft left open after "Owner answers of 2026-12-25 on the override narrowings" were put to the delegated council (three seats: Opus, Fable, Sonnet) in the owner's absence, in four rounds (round 4, below, answered the items that the draft had put to the owner and the council questions that were still open). A judge and a reviewer read the draft in each round (sections "What the first-revision reviews changed" and following). These are provisional answers. They are not owner rulings. The owner may overturn any of them. The STATUS row is marked "not owner-reviewed". The reviews that read the draft were self-reviews in one context (the judge's reports do not say), so the fresh-context pass that AGENTS.md calls for has not run. OV-1 to OV-9 are written so that a different answer changes one rule, not the design. Nothing here authorizes code: RF-10 option A holds (OV-9).

Round 1 (the mechanism):

| Q | Answer (provisional) | Vote |
|---|---|---|
| O1 | A rejection that would end the run (OV-1 item 7) and meets OV-1 items 1 to 6 (the council's wording) ends the journal with `RunHalt` reason `awaiting-override: <phase> attempt <n>` (provisional spelling; Sonnet wrote `awaiting-override: <phase> attempt <n>`, Opus `override-pending: <phase> attempt <n>`, Fable named no string), not `RunDone { accepted: false }`. On resume, an honored matching row makes the host append one override settle after the `Rejected` settle. Replay folds the pair into one acceptance. Only a terminal rejection is eligible. A run that reached `RunDone` stays ended. With no matching row the host appends nothing and the run keeps waiting (round 2, C7). | 3 to 0 on the halt, the resume with a row and the fold |
| O2 | The attempt is named by (run, phase, attempt ordinal). `rejected_settle_digest` proves the order. | 3 to 0 |
| O3 | No OD-2 claim-approval row is needed (3 to 0). The completion claim is kept (2 to 1: Opus and Fable keep it, Sonnet drops it). `accept_on_claim` is dropped (2 to 1: Fable and Sonnet drop it, Opus keeps it). Split: see "Still open". The kept claim changes nothing in practice, because every bundle holds a `claim` (D6-G4); OV-1 therefore has no item for it. | 3-0, 2-1, 2-1 |
| O4 | A separate table `[[adw_override_approval]]` in the D5-G3 file. `rejected_settle_digest` is SHA-256 over the journal entry id and the stored payload line (Fable's layout; Opus hashed the stored payload alone and Sonnet named no layout), computed by the writer from the journal. The writer shows the feedback and criteria before it takes the justification. The host recomputes the digest at resume (placement superseded: round 4, row 10, its own file). | 3 to 0 on the table, the digest as the proof of order, the writer computing it, the feedback display and the host's recheck. The byte layout is Fable's |
| O5 | `RunDone` gains `overridden`, a list of `{ phase, attempt }` in settle order, skipped when empty. `accepted` is unchanged. `RunDone` loses `Copy`. | 3 to 0 |

Round 2 (the drafter choices that the second-round reviews exposed; the council's letters C1 to C8):

| Q | Answer (provisional) | Vote |
|---|---|---|
| C1 | Where the bundle is stored. A store for the bundle, not the bytes in the settle. The bundle's bytes are exactly the D6-G1 canonical tagged-tuple JSON, so the content address equals `evidence_digest`. The store is per run and outside session blob collection, and the bundle is kept while the run journal holds the settle that names it (round 6, council choice 2). The settle carries a reference that blob collection roots (`blob:sha256:<64 hex>` or `{h, n}`). ADW does not use the blob store today, and `journal_blob_roots` fails closed on a run journal, so the wiring is a required change (OV-9). | **Split, 2 to 1.** Opus and Sonnet: a blob store written before the settle, with the D6-G1 bytes and retention at least until `RunDone` (the common ground). Opus alone: a per-run store outside session collection, kept until `RunDone`. Sonnet alone: a GC-rooted reference, or a retention pin released at `RunDone`. The per-run store with a rooted reference is the drafter's merge of the two. Fable (minority): put the exact canonical bytes in the `Rejected` settle that pauses, as one optional string field, and in no other settle. No blob store, no retention rule, nothing more to isolate. Over the 1 MiB inline cap (`crates/journal/src/sse.rs:19`) the host writes the settle without it and does not pause |
| C2 | Resume decides and appends under the journal lock, from the records that `RunLog::open` returned. It replays the override settle in memory before it appends. No new journal primitive. | 3 to 0 |
| C3 | Replay checks are tied to the approval row (OV-4, check 3), and write isolation of the run journal directory, the per-run bundle store and the grants store is a condition of its own in OV-9. RF-10 option C gives signatures, not isolation. An override is refused for a journal outside `<data>/adw/runs`. A digest check alone does not authenticate (Fable's correction). | 3 to 0, with Fable's three corrections |
| C4 | `adw.phase.settle@2` for a settle that carries `operator_override`, and a settle has the field if and only if its revision is 2. `adw.run.done@2` for a `RunDone` with a non-empty `overridden`. No `adw.run.halt@2`. | Settle 3 to 0. `RunDone`: 2 to 1 (Fable: redundant, because a marked `RunDone` always shares its journal with an override settle). Halt: one vote only (Sonnet), so not adopted |
| C5 | The halt is appended in the settle step, before the cancellation check, at both places that append a terminal `Rejected` settle (`drive` and the recovery's `settle_attempt`), and the step returns at once. Resume appends the halt if a crash lost it. | 3 to 0 |
| C6 | The approver set is the one that the RF-10 answer defines (the vote said "option C or D"; the readiness review, P2-6, found that option C records no executor identity per dispatch). While it is undefined no approver passes (fail closed). The check never uses `PhaseDispatch.executor`. | 3 to 0 |
| C7 | With no matching row the host appends nothing and the run keeps waiting. This reverses the earlier text, which followed Opus's first view. | 3 to 0 (Opus changed its view) |
| C8 | A waiting run exits 1 with status `Halted` and prints the reason. An overridden run exits 0 and lists the overrides, and its summary never says that every phase was accepted. | 3 to 0: a waiting run exits 1 and prints the reason; an overridden run exits 0 and lists its overrides. 2 to 1 on status `Halted` (Fable: its own `RunStatus` variant, exit code 1 as today). The summary never saying "accepted every phase" is Fable's wording; Opus keeps the accept line and adds one line per override before it; Sonnet is silent (provisional) |

Round 3 (cited in the rules as "round 6"; the drafter choices of the advisor's ruling, put to a second council of three seats: Opus, Fable, Sonnet; provisional; the readiness review of the same day is one reviewer, not a council):

| Q | Answer (provisional) | Vote |
|---|---|---|
| Choice 1: explicit `Review` phase with one consumed producer | An explicit `Review` phase is not eligible (OV-1 item 1). This is the smallest rule that fails closed: the judge's decision stands as it does today. | **Three-way split.** Opus: not eligible (a `Review` verdict is its own final answer and runs with the host's write posture, so eligibility needs a second A5 path). Fable: eligible only when the `Review`'s own gates passed (D6 writes `judge` on a `Review` settle only when the host read the verdict, which is after its own gates passed). Sonnet: accept as written (eligible with one consumed producer, item 4 resting on `judge`). Two of three seats change the rule and the text takes the narrowest change. It narrows the owner's rule: until D5 builds the criteria judge turn no judged phase that exists today can be overridden (`crates/driver/src/adw/production.rs:951-955`). Flagged for the owner |
| Choice 2: retention | One rule: a bundle that a settle names is kept as long as the run journal holds that settle. The bundle is a hash manifest, and the claim, diff and gate-receipt contents are not promised | Opus: accept with one change (one rule, and record what the bundle holds). Fable: change what is kept (keep the blobs that the bundle names). Sonnet: accept, with no deletion rule for other attempts. Two of three on the one rule. Whether the contents are kept is an owner question (Fable wanted them kept) |
| Choice 3: the `adw://` display | Accept the settle mark and the run result line. Add the run listing site and the re-resume early return. Decide every mark from `operator_override` and `RunDone.overridden` through one shared disposition function, with a test per site. A waiting run needs only a test assertion | Opus: accept the first two, a waiting run as an assertion. Fable: accept with the listing site and marks from structured fields, and one tail-pair function (not adopted; council question 10). Sonnet: accept, plus `outcome()` and the early return at `recover.rs:97-103`, one shared function |
| Choice 4: `adw.phase.settle@2` | Accept. `encode` and `decode` both enforce `operator_override` present if and only if the revision is 2. D6-G7 says that no other settle is `@2` | 3 to 0 |
| Choice 5: the pause at the recovery site | Accept. It is decided from the recorded fields, by the same function as the crash repair | 3 to 0 |

Why O1 is shaped this way. The journal is append-only and a `Done` record is final (`crates/journal/src/runlog.rs:440-447` and `:592-595`), so an approval can neither replace a settle nor reopen an ended run. A wait at every eligible rejection would stop `on_reject` from retrying while an approval that usually never comes is awaited. A halt at the point where the run would end anyway reuses the resumable `RunHalt` (ADR 0051 R6) and adds no Run state. The objection to "a separate event after a `Rejected` settle" (alternatives table) does not apply, because by then `on_reject` has run to its end.

What this changes in the code, as ADR 0053 specifies it. None of it exists (OV-9):
- The loop is to append `RunHalt` instead of `RunDone { accepted: false }` at an eligible terminal rejection, only while approvals are honored, at both places that append a terminal `Rejected` settle, and returns at once (C5); at the recovery site `resume_with` returns without calling `drive` (C5).
- Resume reads the journal tail before it builds the engine, decides under the journal lock, and appends the override settle first, or appends nothing (C2, C7).
- `records_to_replay_events` (`crates/driver/src/adw/mod.rs:314-329`) folds a rejected-then-overridden pair into one accepted event (OV-4). Today replay refuses a second settle for one attempt with `SettleWithoutDispatch` (`crates/adw/src/replay.rs:128-130`), and `Run::accept` needs a running phase, so the fold is a required change with its own test, not a free property. The `Rejected` settle is never edited or removed.
- `records_to_replay_events` (`crates/driver/src/adw/mod.rs:318`) and `resume_with` (`crates/driver/src/adw/recover.rs:86-94`) take each record's `EntryId` and stored `data` line with it, because OV-4's replay check recomputes `rejected_settle_digest` at every replay.
- `RunDone` is to carry `overridden`, and to lose `Copy`.
- `runlog::vocabulary()` (`crates/journal/src/runlog.rs:55-76`) also registers `adw.phase.settle@2` and `adw.run.done@2`, because a journal accepts a kind only by name and revision (`crates/journal/src/kind.rs:172-175`). `RunRecord::encode` (`runlog.rs:390-400`) is to write revision 2 for a settle with `operator_override` and for a `RunDone` with a non-empty `overridden`. `RunRecord::decode` (`runlog.rs:409-437`) is to refuse `operator_override` on a revision-1 settle, a non-empty `overridden` on a revision-1 `RunDone`, a revision-2 record without them, and a revision-2 settle whose `status`, `basis` or `verdict` is not the override's. Both halves are new code: `encode` writes revision 1 for every record (`runlog.rs:400`) and `decode` reads only the kind name (provisional, C4; round 6, council choice 4).
- `RunLog::open` and `RunLog::read` also return each record's `EntryId` and stored `data` line, so the writer and resume can compute `rejected_settle_digest`. Today they return only decoded `RunRecord`s (`crates/journal/src/runlog.rs:552-567`).
- `drive` receives the replayed records, so `RunDone.overridden` also lists overrides written before the resume.
- A resume that finds no usable row sets `RunExit.reason` and prints it (OV-1, C8). Today `drive` has no reason to give on this path (`crates/driver/src/adw/mod.rs:596-598`: a replayed rejection reaches `Step::Done { accepted: false }` with `halt_reason` `None`, which is set only in the settle step at `:544-558`). The wording is provisional.
- `adw_cmd.rs` prints `Halted: <reason>` for a waiting run today (`crates/app/src/adw_cmd.rs:133-140`). It gains one line that names the approve command, one line for each override with the approver, and no longer says "accepted every phase" for an overridden run (`:132`). `resume` prints only `Resumed workflow ...` and turns a nonzero code into one error (`adw_cmd.rs:211-215`, `:226-232`); it gains the same reason and approve-command lines. `exit_summary` says "accepted every phase" for any accepted run (`:313-325`) and lists the overrides instead. The `Finished` lines (`:216-221`, `:306-309`) list `RunDone.overridden`.
- The read-only `adw://` resolver (`crates/envd/src/tool_url/adw.rs`) and the CLI decide every mark from `operator_override` and `RunDone.overridden`, never from the `verdict` string or the halt text, through one shared disposition function in `omp_journal::runlog` that gives the disposition of a settle and of a `RunDone` (provisional, round 6, council choice 3). The sites: (1) the detail attempt line keeps the last settle of an attempt (`adw.rs:401-403`) and prints it as `accepted: <feedback>` (`:436-443`), so an override settle would read as a judge accept with the set-aside rejection as its feedback; it is to print `rejected, overridden by <approver>: <set-aside feedback>`; (2) `result_line` prints "Done: every phase was accepted." for any accepted `RunDone` (`:348-350`); it is to list `RunDone.overridden` instead; (3) the run listing `outcome()` prints `done` for an accepted `RunDone` (`:336-338`); it is to mark an overridden run; (4) the re-resume early return (`crates/driver/src/adw/recover.rs:97-103`) returns `RunStatus::Accepted` with no records and no reason, and `resume.rs:158-164` returns `ResumeOutcome::Finished` from the `RunDone` alone, so `adw_cmd.rs:132` and `:315` print "accepted every phase" the second time an overridden run is resumed; both are to carry `RunDone.overridden`. A waiting run already shows correctly (`adw.rs:340`, `:352`); a test assertion covers it, and no new code.
- The `RunStatus::Accepted` doc comment (`crates/driver/src/adw/mod.rs:119`, "Every phase was accepted.") and the `RunDone.accepted` doc comment are to say that an overridden run is `Accepted` and lists its overrides (advisor, P3-5).
- D6 writes the canonical bytes of each judged settle's bundle to a per-run blob store before the settle, and the settle names the blob (`evidence_blob`, a `BlobRef { hash, size }`; round 4, row 15). Every collection pass over that store reads the run journal with `runlog::vocabulary()` and takes it as the root source (OV-9; provisional, C1).
- A failpoint after the override settle is appended (`Failpoint::AfterOverrideAppend`), for the crash test of the resume.
- One function decides items 1 to 7 and appends the halt; `drive`, `settle_attempt` and the crash repair call it, from the recorded fields, and the two `PhaseSettle` literals (`mod.rs:519-536`, `recover.rs:259-275`) are built by one constructor (OV-1; provisional, round 6, council choice 5).
- `GrantsFile` keeps tables it does not know (`#[serde(flatten)] other: toml::Table`), in a release that ships before any build honors approvals (OV-2, readiness review P1-1, Fix A). Override rows are not in that file (round 4, row 10), and the table the flatten protects is `[[adw_claim_approval]]` and any table that a newer build adds.
- The override-approvals file `<data>/adw/override-approvals.toml`, with its loader, its own lock, the D5-G3 path checks and the writer `omp adw approve` in override mode (OV-2; provisional, round 4, row 10). Override rows are not written to `grants.toml`.
- The decline command `omp adw decline <run> <phase> <attempt>` and the revoke command `omp adw approve --revoke <run> <phase> <attempt>` (OV-1, OV-2; provisional, round 4, rows 3 and 18), each with its test.
- Replay check 3 is a row lookup that the host passes into `resume_with`, so that `records_to_replay_events` stays a pure function over the records (OV-4; provisional, round 4, row 17).
- The judge turn runs with a read-only posture (D5-G9; provisional, round 4, row 13).

Consequences the owner should know:
- While approvals are honored, a run whose last rejection is eligible ends `halted`, not `rejected`, until someone resumes it with a row. A caller that reads a missing `RunDone` as "not finished" sees these runs as unfinished.
- Resume with no matching row changes nothing, so a resume that is too early or scripted cannot end the case. The cost is that a waiting run nobody overrides never reaches `RunDone`. Round 4 requires a command that declines a waiting case, so once it exists the operator can close the case as rejected (row 3). Retention, collection and dashboards must treat it as open, and a caller that waits for `RunDone` keeps waiting. An older build that resumes the same journal appends `RunDone { accepted: false }` and ends the case (it replays the reject and the engine halts).
- Attempt 1 of 3 cannot be overridden while retries remain. A workflow that wants the human decision early sets `on_reject = halt`.
- One attempt now has two settles. Every reader that maps settles to attempt outcomes takes the last one.
- A binary built before this change refuses every journal that holds an override: the override settle is journalled as `adw.phase.settle@2`, and a `RunDone` with a non-empty `overridden` as `adw.run.done@2`, so an older build stops on the kind, as ADR 0082 accepts for review kinds ("Older builds refuse", `docs/adr/0082-review-session-and-findings.md:228`). On a journal that ends in an `awaiting-override` halt, an older build ends the run with `RunDone { accepted: false }`, and the case cannot be overridden after that.
- A deleted or rotated approval row strands a waiting run, because replay requires it until `RunDone` (OV-4).
- An unrelated grant write by a build that does not keep unknown tables deletes the override rows and strands every overridden run that has no `RunDone`, so the release that keeps them ships before approvals are honored (OV-2, readiness review P1-1).
- With O3 as voted, once approvals are honored every terminal judge rejection of a judged phase without `require_independent`, in every workflow, ends in an `awaiting-override` halt and has no `RunDone` until it is overridden. Nothing closes it as rejected until the decline command of round 4 (row 3) exists.
- A waiting run has the same `RunStatus` (`Halted`) and exit code (1) as a rejected run has today. Only the reason line and the missing `RunDone` tell them apart.
- Round 4, explicit `Review` phases (split, 2 to 1): ADR 0053 specifies that a `Review` settle is not eligible. Until D5 builds the criteria judge turn, no phase that exists in the code can be overridden, and a workflow that judges with an explicit `Review` can never have an override unless its author moves to criteria (row 4). AGENTS.md says to stop at a split, so the owner is told.
- Round 4, D7 (split, 2 to 1): `reviewer-floor` stays outside overrides, also when a synthesizer `reject` rests on that reviewer input. Fable's wider rule, for the D7 reading, is the owner's (row 5).
- Round 4, where override rows live: Fix B puts them in their own file and reverses the placement that round 1 chose 3 to 0 (row 10). A council reversed a council, and the owner may prefer the first placement.
- Round 4, isolation: OV-9's isolation condition is unmet and no design for it exists. Fable asks the owner whether to start the option D design now (row 11).
- Round 4, review of the final text: the fresh-context pass by reviewers that saw no draft has not run. The three seats are the same seats as before, and Fable says of itself that it is not fresh (row 12).

Round 4 (the items that the draft had put to the owner, and the council questions that were still unanswered, put to a third council of three seats: Opus, Fable, Sonnet; provisional). The seats are the same three as before. Each wrote its position on its own, and none is a fresh-context pass over the final text (Fable says so of itself).

Where the owner has already answered, ADR 0053 records the owner's words and the council did not re-decide them: OV-7 kept, OV-8 reversed, "No standing approvals" (section "Owner answers of 2026-12-25 on the override narrowings"), and RF-10 option A (owner, 2026-12-24). Four points stay with the owner and are not answered here: see "For the owner (override)". For those four, the council's majority is a recommendation. Every row below is a provisional council answer, not the owner's, and the owner may overturn it.

| Row | Item | Answer (provisional) | Vote |
|---|---|---|---|
| 1 | The terminal-only rule (O1) | Confirmed. Only a rejection that ends the run is eligible. Cost: only the last attempt can be overridden, so a workflow whose `on_reject` retries cannot have attempt 1 overridden while retries remain. | 3 to 0 (Opus accept, Fable confirm, Sonnet accept) |
| 2 | OV-8 after the `NeedsHuman` Run state exists | The drafter's text stands as provisional: the operator's per-case approval is the only way that pause ends in `Accepted`. The principle is confirmed: a human answer that turns `needs_human` into `Accepted` without a new judge decision is an override and meets OV-1 to OV-4 and OV-9. The mechanism is open and belongs to the record that defines the state: where the pause sits relative to `on_reject` and the terminal-only rule, and whether the human may answer the judge's question and have the judge decide again (that ends in a judge accept with `basis` `judge`, which is not an override). | 3 to 0 |
| 3 | A waiting run | A command that declines a waiting case, appending `RunDone { accepted: false }`, is required before the honoring path is released. No expiry: a clock would enter replay. The spelling is not fixed. Single-seat details: Opus names `omp adw decline <run> <phase> <attempt>` under the D5-G3 lock, refused once an override settle exists; Fable says it needs no approval and no principal, because it only lets the judge's decision stand, and works on the tail pair only. | 3 to 0 for the command before release (the earlier round had said "later"; all three seats changed). No expiry: Opus and Fable say it, Sonnet is silent |
| 4 | Explicit `Review` phases (OV-1 item 1; council question 5) | The text stands: a `Review` settle is not eligible. Alternatives, recorded: Fable's rule (eligible when the `Review`'s own gates passed and exactly one producer was consumed), to take when an author asks; Sonnet's rule (eligible with exactly one consumed producer, item 4 resting on `judge` being present). Cost, in the seats' words: until D5 builds the criteria judge turn no phase in the code can be overridden, and a workflow that judges with an explicit `Review` can never have an override unless its author moves to criteria. | 2 to 1 (Opus and Fable for the text, Sonnet for its own rule). SPLIT: the owner is told |
| 5 | D7 recipes, `reviewer-floor` | `reviewer-floor` stays outside overrides, also when a synthesizer `reject` rests on that reviewer input: a reviewer input that triggers it (a reviewer `needs_human` included) makes the phase not overridable whatever the synthesizer decided. `OverrideRecord` records every reviewer decision and the writer shows them. D7 is NOT-READY, so this applies when D7 is read again. Fable's alternative for that reading: inside when every blocking reviewer returned a parsed `reject` or `needs_human`; a floor from an `unparseable` reviewer stays outside. Fable says it widens the rule and so is the owner's. | Outside: 2 to 1 (Opus, Sonnet; Fable for his alternative). Record and show every reviewer decision: 3 to 0. SPLIT: the owner is told |
| 6 | `Halted` for a waiting run (C8) | Stays for the first build: a waiting run has `RunStatus` `Halted` and exit code 1, as a rejected run has. Fable's own `RunStatus` variant is the recorded minority; Fable adds that without the variant `awaiting-override:` should be fixed as a stable prefix of the reason. Opus would reconsider the variant if callers script on exit codes. Sonnet calls it better long term and not release-blocking. | 3 to 0 to keep it for the first build; the variant is Fable's minority |
| 7 | C1, where the bundle is stored (re-vote) | A per-run blob store, as in C1. Fable withdrew his minority after checking the advisor's source fact: the settle is appended before the engine routes the rejection (`crates/driver/src/adw/mod.rs:518-536`, then `:542` and `:544`), so "the `Rejected` settle that pauses" is not known when it is written. Putting the bytes in the settle needs route prediction, or the bytes on every eligible rejection under the 1 MiB cap (`crates/journal/src/sse.rs:19`). The wiring stays a required change: collection does not read run journals today. | 3 to 0 (it was 2 to 1) |
| 8 | Kind revisions | `adw.phase.settle@2` and `adw.run.done@2` stay. No `adw.run.halt@2`. | Settle and `run.done@2`: 3 to 0 (Fable keeps that `run.done@2` is redundant and harmless, and does not press it). `halt@2`: Opus and Sonnet against (Sonnet withdrew its own earlier minority); Fable did not vote on it |
| 9 | Replay needs the approval row until `RunDone` (C3) | Accepted as the cost of replay check 3: a deleted or rotated row strands the run. Single-seat additions, not adopted: Fable's condition that the error of a stranded run names the missing row and its `approval_digest`; Sonnet's amendment that the override settle record the digest of the row it used, so that replay needs no live row. ADR 0053 already records `approval_digest` in `OperatorOverride`, and C3 ties the replay check to the row because a digest alone does not authenticate. | Accept: 3 to 0. Each addition: one seat |
| 10 | Where override rows live (council question 7; readiness review P1-1, Fix B) | Fix B: override rows in their own file, `<data>/adw/override-approvals.toml`, with the D5-G3 rules, its own lock and the same path checks. It holds by construction against every released build, because none writes that file. Fix A (every `GrantsFile` writer keeps unknown tables) stays too: Fable says it is still needed for `[[adw_claim_approval]]`; Opus and Sonnet did not say. This reverses the table placement that O4 chose 3 to 0. | 3 to 0. Low confidence: Sonnet (medium; it did not read the O4 ruling). The owner is told, because it reverses an earlier vote |
| 11 | Isolation is unmet (OV-9) | Agreed: unmet and blocking, and the same question as RF-10. Opus: option D protects the journal and the bundle store as well, option C protects only the grant rows. Fable: ask the owner whether to start the option D design now. | 3 to 0 on unmet. Route: Opus D (C optional), Fable D or C with an isolation design |
| 12 | The readiness review is one reviewer | Agreed. Before any build the final text gets a fresh-context pass by reviewers that saw no draft (Fable). Opus adds a review by a model from another provider. | 3 to 0 on the pass; the other-provider condition is Opus's alone |
| 13 | The judge turn and A5 (Still open item 8) | A named acceptance item of D5-G9: the judge turn runs with a read-only posture, with a test. Until then the effect stays fail-closed (A5 refuses with `workspace-moved`). Opus adds that D5 lists the judge's tool roster. Sonnet allows the alternative of re-running A5 after the judge turn. Fable and Sonnet checked that `phase_posture` ignores the phase kind (`crates/driver/src/adw/production.rs:680-691`). | 3 to 0 |
| 14 | Council question 1: a matching row that cannot be used | Append nothing, keep waiting, and the reason names the failed check. Opus changed its earlier view (`RunDone { accepted: false }`), because the decline command of row 3 gives the operator a way to end the case. Sonnet: it works only with that command. | 3 to 0 |
| 15 | Council question 3: the reference that the settle carries | A `BlobRef { hash, size }` field in place of the string `evidence_blob`. `crates/journal/src/gc.rs:430-440` roots it, it records the size, and it needs no `open_range` probe. It changes the D6-G7 shape. | 3 to 0 |
| 16 | Council question 4: how collection keeps the bundle | The journal route: every collection pass reads the run journal with `runlog::vocabulary()`. No retention pin, so there is one retention state. | 3 to 0 |
| 17 | Council question 6: replay check 3 | Option 1: the host passes the row lookup into `resume_with`, and check 3 also holds after honoring is withdrawn, because the override was honored when it was written. A test replays an override settle after honoring is withdrawn. | 3 to 0 |
| 18 | Council question 8: a revoke command | Yes: `omp adw approve --revoke <run> <phase> <attempt>`, under the D5-G3 lock (the lock of the file that holds the rows, if row 10 stands), refused once the override settle exists. It is not a precondition of the build (Fable). | 3 to 0 |
| 19 | Council question 9: a fourth replay check | Not added. Fable: a test on the code that builds the override settle covers the copied fields. Sonnet: it did not verify that checks 1 and 2 cover the nine copied fields, and says to add the check if they do not. Opus would add it. | 2 to 1 (Opus for). SPLIT. Low confidence: Sonnet |
| 20 | Council question 10: one tail-pair function | Not adopted. The test assertion stays. Fable calls it a choice for the slice's author. | 3 to 0 |

Changed votes, recorded so that nobody reads a round 1 view as current: Opus on `accept_on_claim` (it wanted the flag in round 1; it now drops it), on council question 1, and on the contents behind the evidence (it is now for keeping them); Fable on C1 (withdrawn), on where override rows live (now Fix B) and on the tail-pair function (no longer pressed); Sonnet on `adw.run.halt@2` (withdrawn).

Where these answers are written (round 8). The rule text now follows rows 1 to 20: OV-1 (items 1, 2, 4 and 5, the paragraph after item 8, the resume bullets and the decline command), OV-2 (the file, Fix A, the revoke command), OV-4 (the retention and contents rule, check 3, the kinds, the status), OV-5, OV-8, OV-9, the tests block, the alternatives table, the code-change list, D5-G3, D5-G5, D5-G9, D5-G10, D6-G7 and RF-9. Each carries its row and is labelled provisional. The four points that stay with the owner are marked `PROVISIONAL (owner holds)` in place, with both readings: `accept_on_claim` (OV-1 after item 8, OV-5, D5-G5), RF-10 option B (OV-9), the contents behind the evidence (OV-4) and the security-gate source (OV-1 item 4, OV-9, D5-G10). Open inside the written text: whether a reviewer's parsed `reject` under a synthesizer `reject` blocks an override (OV-1 item 2), the mechanism for keeping the evidence contents (OV-4), and the spelling of the decline and revoke commands.

### What the first-revision reviews changed (2026-12-25)

A judge and a reviewer read the first per-case revision of OV-1 to OV-9 (not committed) against the owner's recorded decisions and the source. The reviewer recorded that it was a self-review in one context, not an independent review. The judge's report does not say whether it ran in a fresh context. The judge found it faithful with six text faults. The reviewer found it not ready: the per-case override had no reachable state in the journal. Each finding was checked against the file or the source before it was applied.

- The override was written as a second settle for an attempt that on_reject had already routed. Replay refuses that. The council's halt-and-resume answer (O1) and the replay fold (OV-4) replace it.
- The decision source of OV-1 could not be read when an approval arrives later. Items 1 to 7 are now decided from the recorded settle and bundle after the settle (OV-1).
- The D5-G3 trust rules did not reach the new table, and a producer could approve its own rejection under RF-10 option B. OV-2 carries the rules over, and OV-9 does not release the path under option B.
- The `needs-human` override had no rule once a `NeedsHuman` Run state exists. OV-8 has one, as the drafter's text.
- OV-4 had dropped reviewed text (the `verdict` and `feedback` doc comments, the evidence list). It is restored.
- Several drafter's choices were stated as rules. The council answered the five that were open (O1 to O5). The rest are marked provisional where they stand.
- The cross-reference list missed lines 706, 718, 720, 1040, 1251 and 1261, and the tests missed five states. Both are fixed.

### What the second-round reviews changed (2026-12-25)

A reviewer and a judge read the revision again. The reviewer recorded that it was a self-review in one context, not an independent review. The judge's report does not say whether it ran in a fresh context. The reviewer found it not ready, on one point of substance. The judge accepted it with fixes to what the text discloses. Each finding was checked against the file or the source before it was applied. This is still not the readiness review that OV-9 requires.

- The evidence bundle was never stored, so resume had nothing to read for items 4 and 5. OV-1 now decides from a stored bundle, and OV-9 waits for D6 to store it (round 3, C1).
- A crashed or concurrent resume could append a second override settle and leave the journal unreplayable. OV-1 decides under the journal lock only and replays before it appends (C2).
- The text claimed that an older binary stops on a journal that holds the pair. It does not. The override records now use a new kind revision, and the text says what an older binary does (C4).
- The fold trusted the journal, so anyone who could append to it could forge an override. Replay now binds each override to its rejection by digest and scope. That check is not authentication: only write isolation, which OV-9 now requires, keeps a forged override out (C3).
- A cancel or a crash between the `Rejected` settle and the halt lost the case, and for `correct` the halt could name the wrong phase. OV-1 fixes the order and the phase named (C5).
- The text hid two splits. The resume with no matching row followed Opus against Fable (round 3 reversed it, C7). The digest layout is Fable's. Both are now stated.
- Smaller faults: the size of `OverrideRecord`, the list of code changes, five tests, the definition of a matching row, and cites and pointers.

### What the third-round review changed (2026-12-25)

A reviewer read the revision a third time. It recorded that it was a self-review in one context, not an independent review and not the readiness review that OV-9 requires. It found the revision not ready: one finding of substance, two of weight and ten of text. Each finding was checked against the file or the source before it was applied. The council then answered the drafter choices (round 2 of the council table).

- The storage rule named a store that deletes the bundle after 5 minutes, because the settle held only a bare digest, which blob collection does not root, and nothing in ADW uses the blob store. OV-9 now states the root, the per-run store, the retention and the wiring that is missing.
- The replay check was presented as a defence against a forger, and it is not: the digest uses public values. OV-4 now says that the check binds and does not authenticate, adds the missing scope fields, ties replay to the approval row, and makes write isolation a condition of its own.
- The completion claim item could never fail, because every bundle holds a claim. OV-1 no longer has an item for it, and the owner is told.
- The kind-revision change list named a no-op and left out the registration and the encoder. OV-4 now ties the field to the revision in both directions.
- The crash repair at resume ignored OV-9, the tail pair and the fold ignored `Review` records, replay lacked the entry ids it needs, one cite was off by three lines, a failed check and a missing row shared one message, two tests were missing, and four sentences of this record were wrong or loose.

### What the fourth-round review changed (2026-12-25)

A reviewer and a judge read the revision a fourth time. The reviewer recorded that it was a self-review in one context, not an independent review and not the readiness review that OV-9 requires. The judge's report does not say whether it ran in a fresh context. The reviewer found no P0 or P1. The text edits below are all of them; no rule, vote or landing range changed.

- The wiring of the evidence store was left open between two routes, which made the rooted reference pointless. OV-9 now states one route (collection reads the run journal with `runlog::vocabulary()`) and says the bundle in fact stays while that journal exists. The other route that Sonnet's seat named is council question 4.
- The recovery site returned into a call that appends `RunDone`. OV-1 now says that `resume_with` returns the halted exit without calling `drive`, and a test covers it.
- Smaller faults: one sentence of the second-round record, the field list of OV-4, the size that a `blob:sha256:` reference lacks, the error name that blob collection gives, a test with no rule behind it (deleted), two display sites, two cites, one cross-reference, one blank line in the coverage sentence, and the instructions for reversing the claim rule.
- Records of this document: the round-1 reviewer is no longer called fresh-context, the exit-code and C1 vote cells say who voted for what, and the status row puts "not owner-reviewed" in its status column.

### What the advisor's ruling changed (2026-12-25)

An advisor read the revision a fifth time and ruled on the council splits. The advisor recorded that this was a self-review in one context, not the fresh-context pass that AGENTS.md lines 905-906 require and not the readiness review of OV-9. It found no P0 or P1 and four P2. Each finding was checked against the file or the source before it was applied.

- A display site was missing: the read-only `adw://` resolver would show an overridden attempt as `accepted: <feedback>` with no mark, and would print "Done: every phase was accepted." for an overridden run. It is now in the change list, with a test.
- D6-G7 says its fields are additive on revision 1, and `operator_override` is one of them. A row now records the exception for line 609.
- Whether an explicit `Review` phase can be overridden was not stated. OV-1 item 1 then said: yes with one consumed producer, no with several (PROVISIONAL DRAFTER CHOICE, council question 5). Round 6 supersedes this: an explicit `Review` phase is not eligible (council choice 1).
- The owner asked for the override's evidence to be on record, but the bundle was promised only until `RunDone`. The bundle of an overridden attempt was then kept as long as the run journal exists (PROVISIONAL DRAFTER CHOICE, council question 2). Round 6 supersedes this with one rule: a bundle that a settle names is kept as long as the run journal holds that settle (council choice 2).
- Smaller faults: the tail pair read structured data out of the halt's free text, the bundle put could fall outside the 5-minute grace, the recovery site is reachable only with a test host, a doc comment, the posture fact about the judge's write tools, and the crash repair's scratch engine.
- Rulings on the splits: the `accept_on_claim` drop goes to the owner as a question and the majority text is carried meanwhile; the OD-2 row drop and the completion claim are ratified; C1 is ratified as provisional (the settle is appended before the engine routes the rejection, so Fable's option needs route prediction, and the 1 MiB cap); `adw.run.done@2` and `Halted` are ratified.

### What the readiness review changed (2026-12-25)

One reviewer, in a fresh context, ran the OV-9 readiness review of OV-1 to OV-9. It is the same model family as the drafter and two of the council seats, so it does not depend on the drafting conversation but is not model-independent, and it is one reviewer, not a council. It found the design coherent, with no contradiction that sends it back to the council, and ruled READY-AFTER-FIXES (text). It does not release the build: the OV-9 preconditions are unmet and RF-10 option A holds. A second council (three seats) then answered five drafter choices (see "Provisional answers", round 3). Nothing here is an owner ruling.

- Data loss: any grant write by a build that does not know `[[adw_override_approval]]` drops its rows, and replay then fails for good. OV-2 now requires every `GrantsFile` writer to keep unknown tables, in a release before approvals are honored (Fix A). A separate file (Fix B) is council question 7.
- Where each item is decided: the halt is decided from the `PhaseResult`, not from a `Decision` that neither settle site can see. Item 7 is checked by a scratch replay on the tail-pair path. Crash repair and the pause use items 1 to 7 only, so a moved work tree does not end the case.
- Byte layouts: `approval_digest` is a tagged tuple over the ten fields of the row, and `rejected_settle_digest` is the entry id, a line feed and `Entry.data` without the frame prefix.
- The RF-10 contradiction (option C released the path in one bullet and did not in another) is resolved: option D, or option C with a write-isolation design.
- Item 4 reads the bundle's gate summary. The per-run store has a path and a collection owner. The cancel test has an injection point. A refusal names its failed check in a fixed order. The CLI text, the control-character definition, the copy sources of the override settle, the gap between `verify` and `get`, and several stale cites are corrected.
- Council choices: a `Review` phase is not eligible (three-way split, flagged for the owner); one retention rule (the contents behind the bundle's hashes are not promised, an owner question); the display sites (run listing, re-resume early return, one shared disposition function, a test per site); `adw.phase.settle@2` with `encode` and `decode` both enforced; the recovery-site pause decided by the same function as the crash repair.
- Sent to the council, not decided: where replay check 3 reads its input and what happens when approvals stop being honored (question 6); a separate override-approvals file (question 7); a revoke command (question 8); a fourth replay check (question 9); one tail-pair function for the resolver (question 10).
- The isolation record is in OV-9: isolation of the run journal directory, the bundle store and the grants store is not enforced, and no design for enforcing it exists.

### Still open (override)

Round 4 answered most of these provisionally ("Provisional answers", round 4). Four points stay with the owner: items 1, 4 and 5 below, and the contents behind the evidence (item 3 of "For the owner (override)"). The item numbers are kept so that earlier references hold. An item that says "answered" carries a council answer, not the owner's.

1. **O3: what a per-case override needs besides the approval row.** Advisor ruling: the dropping of `accept_on_claim` (2 to 1) goes to the owner, because it sets which phases an operator may override; the majority text is carried meanwhile. The completion-claim split (2 to 1) is ratified and is not an owner question, because it adds no rule. The 3 to 0 drop of the OD-2 row is ratified as provisional text, and the owner is shown it. The seats agreed that no OD-2 row is needed (3 to 0). They split on the other two. The council majority is in the text: the completion claim is kept (Opus and Fable; Sonnet would drop it) and `accept_on_claim` is dropped (Fable and Sonnet; Opus would keep it). As the first two revisions wrote it, keeping the claim changed nothing, because `claim` is not optional in the bundle (D6-G4). The text therefore carries no item for it (option B below). Effect of the majority reading: every judged phase without `require_independent` may be overridden, also in a workflow whose author never set `accept_on_claim`. The 3 to 0 vote to drop the OD-2 row is not a split, but it is also not the owner's: the heading the agent wrote for the owner's D3 answer says "an approved claim may override", while the owner's own quoted note says "Operator approval may override discretionary judge rejection"; the judge of the first draft read that as requiring the OD-2 claim approval (Judge F2). The owner decides both points. Reversing is one rule: OV-1 gains an item that requires `accept_on_claim`, the completion claim and an honored OD-2 claim approval for the phase (D5-G3). OV-5 and D5-G5 follow; OV-2 stays. Any override is recorded, listed in `RunDone` and never verified (OV-6). If the owner wants the claim to be a real condition, replace the sentence "No item requires ... a completion claim of its own" by this item (option A): "The producer made its completion claim: the bundle's `claim` names a blob whose `size` is greater than 0 (D6-G4, D6-G10). An empty final answer is no claim." insert it as item 7 and renumber items 7 and 8 to 8 and 9; append to item 5 and to the fourth bullet of "Where each item is decided": ", and the bundle's `claim` has a `size` greater than 0"; rename the test to `override_is_possible_only_when_items_1_to_7_hold`. **Round 4 (stays with the owner; the council majority is a recommendation, not an answer):** no `accept_on_claim` flag is needed, 3 to 0; the non-empty completion claim (option A) is not added, 2 to 1 (Opus for it, Fable and Sonnet against) ("For the owner (override)" item 1).
2. **C1: where the bundle is stored.** Advisor ruling: ratified as provisional; the owner is told, not asked, and sees the store when D6 is released. The council split 2 to 1. The advisor adds a source fact against Fable's view: the `Rejected` settle is appended before the engine routes the rejection (`mod.rs:518-536` then `:542`; `recover.rs:259-275` then `:280`), so "the `Rejected` settle that pauses" is not known when the settle is written. Putting the bytes in it needs a new route prediction in the engine, or the bytes on every eligible rejection, and the 1 MiB cap (`crates/journal/src/sse.rs:19`) would make a large bundle impossible to override. The text follows Opus and Sonnet: a per-run blob store, named by the settle, kept while the run journal holds the settle that names it (round 6, council choice 2), with wiring that does not exist today. Fable's minority view: the exact canonical bytes go in the `Rejected` settle that pauses, as one optional string field, with no store. It needs no retention rule and no second directory to isolate. Its cost: a settle near the 1 MiB inline cap that every reader parses, and an attempt whose bundle is over the cap cannot be overridden. If D6 later keeps every bundle for audit, the store exists anyway and the field duplicates it. **Answered provisionally, round 4 (row 7):** the store, 3 to 0. Fable withdrew his minority after checking the source fact above.
3. **The `NeedsHuman` Run state.** OV-8's rule for the time after that state exists is the drafter's text. The council did not answer it. **Answered provisionally, round 4 (row 2):** the drafter's text stands, the principle is confirmed and the mechanism stays open, 3 to 0.
4. **RF-10 option B.** OV-9 does not let option B release per-case overrides, because a producer running as the operator can write a row for its own rejected attempt. That is the review's rule. The owner may accept option B explicitly, naming this risk. **Round 4 (stays with the owner; recommendation):** option A stays and option B is not accepted for overrides, 3 to 0 ("For the owner (override)" item 2).
5. **The security-gate source.** D5-G10 says that source is open. OV-9 waits for it. The owner or the D5 reading must name it. **Round 4 (stays open; no majority):** Opus says the D5 reading names it and that until then a gate not known to be non-security counts as mandatory; Fable says the verification policy in force is the only source; Sonnet could not resolve it ("For the owner (override)" item 4).
6. **D7 recipes.** The end-to-end recipe case waits for D7 (OV-1 item 2). When D7 is read again, the writer must show every reviewer decision, `OverrideRecord` must record any reviewer `needs_human`, and the owner rules whether `reviewer-floor` stays outside overrides when a synthesizer `reject` on the same reviewer input is inside. Today a reviewer `needs_human` with a synthesizer `reject` is overridable, and the same reviewer answer with a synthesizer `accept` is not (RF-9, line 854). **Answered provisionally, round 4 (row 5):** `reviewer-floor` stays outside overrides, 2 to 1 (split), and every reviewer decision is recorded and shown, 3 to 0.
7. **Waiting runs, their display, and the kind-revision minorities** (advisor: `RunDone@2` and `Halted` ratified; the owner is told that a waiting run and a rejected run share a status and exit code) (Fable: `RunDone` stays at revision 1; Sonnet: `adw.run.halt@2`; Fable: own `RunStatus` variant). A waiting run has no end. No command that declines a waiting case (appending `RunDone { accepted: false }`) is specified; all three seats said that belongs to a later decision. A waiting run exits 1 with `Halted`; Fable's minority view gives it its own `RunStatus` variant, and a strict flag for a caller that must accept only judge decisions is a later option. An overridden run exits 0 and lists its overrides (C8). Minority views on the kind revisions: Fable would leave `RunDone` at revision 1, and Sonnet would add `adw.run.halt@2`. **Answered provisionally, round 4:** a decline command is required before the honoring path is released, 3 to 0 (row 3); `Halted` stays for the first build, 3 to 0, with Fable's variant as the minority (row 6); `adw.phase.settle@2` and `adw.run.done@2` stay and `adw.run.halt@2` is not added (row 8).
8. **The judge turn and A5.** The comparison of `diff` and `files` at resume assumes that nothing writes to the work tree between the bundle's collection and the halt. A judge turn with write tools would break that assumption. ADR 0053 does not address it. `phase_posture` does not depend on the phase kind (`crates/driver/src/adw/production.rs:680-691`), so a `Review` phase gets the host's write posture, not a read-only one. The effect is fail-closed (the A5 check refuses the override). The judge's tool roster was not checked. **Answered provisionally, round 4 (row 13):** an acceptance item of D5-G9, 3 to 0.
9. **Drafter choices put to the council.** The choices under "Questions for the council (override)" are PROVISIONAL DRAFTER CHOICES. A second council answered questions 2 and 5 in round 6 (provisional; "Provisional answers", round 3). **Answered provisionally, round 4:** questions 1, 3, 4, 5, 6, 7, 8, 9 and 10 (rows 14, 15, 16, 4, 17, 10, 18, 19 and 20).

### Questions for the council (override)

Each item is a PROVISIONAL DRAFTER CHOICE made in the third-round text or the advisor's ruling. The second council answered questions 2 and 5 in round 6 (provisional). Questions 6 to 10 come from the readiness review and the second council. The third council answered the rest in round 4; each item below ends with its answer.

1. **A matching row that cannot be used.** More than one row matches, or a check fails (digest, scope, workspace moved, bundle missing). Choice: the host appends nothing, the run keeps waiting, and the reason names the failed check. The seats differ: Opus would append `RunDone { accepted: false }` (the operator acted, so the judge's decision stands), Fable would append nothing (a touched file or a second row must not end the case), and Sonnet is silent. Alternative: Opus's rule. **Answered provisionally, round 4 (row 14):** append nothing, keep waiting, and the reason names the failed check, 3 to 0 (Opus changed its view).
2. **Retention of the bundle.** Answered provisionally by the second council (round 3, choice 2): a bundle that a settle names is kept as long as the run journal holds that settle. The earlier text said that "the gate results, the claim and the diff exist only in the bundle". That was wrong: D6-G4 holds `diff` and `claim` as `BlobRef { hash, size }`, `files` as hashes and each gate check as a receipt hash, and collection never reads inside a blob. What is left open is for the owner: the owner's note (ADR line 1167) asks for an override to be recorded with "their scope, justification, and evidence". Does that mean the contents (claim, diff, gate receipts)? Keeping them would mean rooting those blobs from every judged settle. **Round 4:** the third council did not vote on retention itself. The contents point stays with the owner ("For the owner (override)" item 3, 2 to 1 for yes).
3. **The reference that the settle carries.** Choice: a new optional settle field `evidence_blob`, the string `blob:sha256:<evidence_digest>`, which blob collection roots (`crates/journal/src/gc.rs:419-469`); one line in the D6-G7 block after `evidence_digest`. Alternative: a `{h, n}` object that also records the size, or a `BlobRef` field (`{hash, size}`), which is rooted (`gc.rs:430-440`), records the size and needs no `open_range` probe (readiness review P3-4). **Answered provisionally, round 4 (row 15):** the `BlobRef { hash, size }` field, 3 to 0.
4. **How collection keeps the bundle (C1 wiring).** The recorded C1 outcome says the settle carries a rooting reference, and that reference does nothing unless collection reads the run journal. The text therefore states that route (every pass reads the run journal with `runlog::vocabulary()`, OV-9). Sonnet's seat named it and one other route ("GC scanning run journals with `vocabulary()`, or a separate retention pin released at `RunDone`") and decided between them nowhere. Opus's seat names a retention rule ("until the run's journal holds `RunDone`") and no route. Choice: the first route. Alternative: the retention pin, which makes `evidence_blob` unnecessary and releases the bundle at `RunDone`. Under the one retention rule of question 2 the pin would have to keep a bundle while the run journal holds the settle that names it, which the journal route does without a pin (Opus: the pin adds a second retention state). **Answered provisionally, round 4 (row 16):** the journal route, no pin, 3 to 0.
5. **Explicit `Review` phases (OV-1 item 1).** The second council split three ways. Opus: not eligible. Fable: eligible only when the `Review`'s own gates passed, with D6 writing `judge` on a `Review` settle only when the host read the verdict, which happens after its own gates passed (a gate-rejected `Review` has its session over before its gate is read, `production.rs:1033-1037`, so RF-3, line 655, would have to say so; test `review_rejected_by_its_own_gate_has_no_judge_and_no_override`, with the kill between the settle and `RunDone`). Sonnet: eligible with one consumed producer, item 4 resting on `judge` being present. Two of three seats change the rule, so the text takes the smallest fail-closed rule: a `Review` settle is not eligible (PROVISIONAL, round 6). Alternative (Fable's): eligible with exactly one consumed producer and the added `judge` rule. Cost of the chosen rule: until D5 builds the criteria judge turn (`production.rs:951-955`), no judged phase that exists today can be overridden. D5-G9 says an explicit `Review` "does not stand in for" that turn (line 722). The narrowing is for the owner. **Round 4 (row 4):** the text stands (not eligible), 2 to 1 (Sonnet for its own rule). Split: the owner is told.
6. **Replay check 3: its input, and what happens when honoring is withdrawn (readiness review P2-7).** `records_to_replay_events` is a pure public function over `&[RunRecord]` (`crates/driver/src/adw/mod.rs:318`) that tests call (`:1052`, `:1485`, `:1613`), so check 3, which reads the grants store, has no stated input. The text also does not say what happens when an override settle exists and approvals stop being honored (for example when the owner returns to option A): failing check 3 strands the run, and passing it contradicts "no approval is honored". Option 1 (the review's text): "Checks 1 to 3 run in `resume_with` before the fold. The fold function receives the pairs that passed. Check 3 reads the grants store as a row lookup that the host passes in. It is not a D5-G3 honoring: a row whose digest matches is accepted even while approvals are not honored, because the override was honored when it was written." Option 2: fail closed and write down the stranding. Not decided. Whichever is chosen, a test of an override settle replayed after honoring is withdrawn is added. **Answered provisionally, round 4 (row 17):** option 1, 3 to 0, with the named test.
7. **Where override rows live (readiness review P1-1, Fix B).** Fix A (every `GrantsFile` writer keeps unknown tables) is in OV-2. Fix B moves the table out of the D5-G3 file that O4 chose 3 to 0: override rows in their own file, `<data>/adw/override-approvals.toml`, with the D5-G3 rules, its own lock and the same path checks. Released binaries never write that file. Not decided; also told to the owner. **Answered provisionally, round 4 (row 10):** Fix B, 3 to 0, and Fix A stays too. It reverses the placement of round 1, so the owner is told.
8. **A revoke command (readiness review P3-12).** Two matching rows deadlock the case, and the writer refuses a second row. The text states that removal is a manual edit of the grants file. The alternative is `omp adw approve --revoke <run> <phase> <attempt>` under the D5-G3 lock, refused once the override settle exists. **Answered provisionally, round 4 (row 18):** yes, 3 to 0.
9. **A fourth replay check (readiness review P3-5, optional).** The fields that the override settle copies byte for byte from the `Rejected` settle (`feedback`, `criteria`, `confidence`, `probability`, `independent`, `independence`, `judge`, `evidence_digest`, `evidence_blob`) equal that settle's. Not added. **Answered provisionally, round 4 (row 19):** not added, 2 to 1 (Opus for it). Split.
10. **One tail-pair function for the resolver (Fable, choice 3).** `outcome()` and `result_line()` read `records.last()` (`adw.rs:337`, `:349`), so a `Review` record after the halt shows `in progress` (`:344`, `:357`), while OV-1's tail pair skips `Review` records. Fable would put one tail-pair function in `omp_journal::runlog` for resume and the resolver. Opus and Sonnet and the text carry a test assertion only. Not adopted. **Answered provisionally, round 4 (row 20):** not adopted, 3 to 0.

### The second readiness review (after round 8)
One reviewer, in a fresh context, read the text after round 8 (the rule text rewritten to follow round 4 rows 1 to 20). It is the same model family as the drafter and the council seats (Anthropic), so it is not the review by a model from another provider that round 4, row 12, asks for, and it is one reviewer, not a council. It found the text READY-AFTER-FIXES (text only): no P0, no P1, four P2 and ten P3. It found no recorded answer that the rule text contradicts or omits, found the four owner-held points marked in place (three more places lacked the mark and now have it), and found no false claim about the code. It does not release the build.

Applied (verbatim fixes): the account of which item is decided from the settle, the phase spec or the bundle, and that the writer loads and digest-checks the bundle (P2-1); the check list in OV-1 and the failed-check test (P2-2); the stale "this revision" wording (P2-3) and this record; the round-number note and the Round 3 label (P2-4); one test case per route of item 7 and the put-refresh test (P3-1 a and b); the owner-held marks (P3-2); three of the four stale source cites (P3-3); the stale "still unanswered" sentence (P3-4); the superseded O4 placement (P3-5); the resolver consequence of round 4, row 20, in a test (P3-7); the Fix A rationale (P3-10).

Not applied, because each adds a rule or a choice that nobody made; they are put to the council:
- A recipe phase is not eligible until D7 is READY, and `OverrideRecord` records recipe reviewer decisions only after D7 (P3-6; a fail-closed rule that the recorded answers leave open).
- The writer refuses a `granted_at` that is a TOML datetime, and the host ignores such a row (P3-1 c).
- A spent row is never removed by the host; only the revoke command removes an unspent row (P3-8).
- An override settle that would exceed the journal data cap (1 MiB, `crates/journal/src/sse.rs:19`) is a failed check named `settle-too-large`, and the run keeps waiting (P3-9; it needs a size choice).
- One cite, `runlog.rs:102-103`, occurs at two places and needs a decision on which to move (P3-3).

The fixes above were applied after the review and have not been read again by a reviewer.

### For the owner (override)

ADR 0053 specifies four points that stay with the owner. The third council voted on each (round 4 of "Provisional answers"). For three of them its majority is a recommendation and not an answer, because the council's own seats said that a council vote should not settle them (RF-10 option B, `accept_on_claim`, the contents behind the evidence). For the fourth there is no majority. Everything else that the draft had put to the owner now carries a provisional council answer in round 4, and what the owner should know about those answers is in "Consequences the owner should know". Nothing below is an owner decision, and nothing here authorizes code: RF-10 option A holds.

**The owner decides:**

1. **`accept_on_claim` (O3).** The owner's words already recorded: "No standing approvals. The operator approves each override after the rejection exists and after reading its feedback" (section "Owner answers of 2026-12-25 on the override narrowings"), and, in the D3 note, "Operator approval may override discretionary judge rejection, but cannot bypass mandatory gates or convert failed or unverified evidence into verified evidence." The question that is left is narrow: must the workflow author set `accept_on_claim` before an operator may override? The text says no: any judged phase without `require_independent` may be overridden, also in a workflow whose author never set the flag. Council majority, as a recommendation: no flag is needed, 3 to 0 (Opus wanted it in round 1 and changed). Reasons from the seats: claim-only acceptance applies to a phase with no criteria (CR-D3) and an override applies only to a phase with criteria (OV-1 item 1), so the flag and the override never meet on one phase; requiring the flag brings back the standing claim approval of OD-2; the author already has an opt-out in `require_independent` (OV-7). Cost: an author cannot forbid overrides except by demanding an independent judge. If the owner wants opt-in, Opus and Fable say a field of its own is cleaner than `accept_on_claim` (Opus: `overridable = false`, one OV-1 item and one test). Two sub-points: (a) the council dropped the OD-2 claim-approval row, 3 to 0. Opus and Fable read "No standing approvals" as already refusing it; Sonnet reaches the same answer from the D3 note. ADR 0053 does not record the owner as ruling on that row by name, so the owner confirms. (b) A non-empty completion claim as an OV-1 item (the earlier option A) is not added, 2 to 1 (Opus for it: an empty final answer is where an operator should not wave a rejection through; Fable and Sonnet against: Sonnet says every bundle holds a claim and an empty one is the operator's call, Fable says A5 binds the diff, not the final answer). Reversing either is one rule, and nothing is built while RF-10 option A holds.
2. **RF-10 option A or B.** The owner's words already recorded: "Approval honoring must not be built until an authenticated operator principal and producer write isolation exist (option C or D), or the owner explicitly accepts option B" (owner, 2026-12-24). Option A holds and no override is written. Council majority, as a recommendation: option A stays and option B is not accepted for overrides, 3 to 0, because a producer that runs as the operator can write a row for its own rejected attempt, which turns operator approval into producer self-approval. Route to honoring: Opus says option D, then optionally C (D also protects the journal and the bundle store, C only the grant rows); Fable says D, or C with an isolation design. Fable asks whether to start the option D design now (`crates/envd/src/policy.rs:389` has a `deny_write` list that could be part of it, and executors that run outside `envd` are untraced). Only the owner can accept option B, naming this risk.
3. **The contents behind the evidence.** The owner's word: "Record overrides as distinct, auditable dispositions with their scope, justification, and evidence." The bundle that a settle names is kept as long as the run journal holds that settle, but it holds hashes: the claim, the diff and the gate-receipt contents are removed 5 minutes after they are written (round 3, choice 2). Does "evidence" mean the contents? Council majority, as a recommendation: yes, for an attempt that waits for an override and not for every judged settle, 2 to 1 (Opus and Fable for; Sonnet: hashes are enough, ask the owner anyway). SPLIT. Opus changed from its earlier "no". Reason from the seats: a hash of a diff that was removed lets an auditor confirm equality with something nobody has, and after the override the work tree moves on, so the contents then exist nowhere. No seat verified the mechanism. Opus: root the claim, diff and receipt blobs from the record written after routing (the `awaiting-override` halt), and either write that halt within the 5-minute grace or let collection skip the blobs of an open run. Fable: the halt names the blobs, with a re-put before the append as OV-9 does for the bundle; or every judged settle roots them, which is simple and is the storage cost that Sonnet and the earlier Opus refused.
4. **The security-gate source (D5-G10).** D5-G10 says the source is open. OV-9 waits for it, and OV-1 item 4 cannot cover every security gate until it is named. No majority. Opus: the D5 reading names it, and until then OV-1 item 4 fails closed, so a gate not known to be non-security counts as mandatory. Fable: the verification policy in force is the only source, a mandatory security gate is a required check of that policy; with no policy and no `required_gates`, item 4 passes with `gate` `None`, so the writer should say that in plain words before it reads the justification, and the owner confirms that this reading matches the phrase "verification or security gate". Sonnet: not resolvable by the seat. The owner or the D5 reading names the source.
