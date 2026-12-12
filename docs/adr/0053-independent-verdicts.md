# 0053. Acceptance is decided from evidence by an independent verdict

Status: proposed
Date: 2026-11-12
Area: runtime

## Context

- OMP1 has independent review (owner, 2026-11-12). In upstream can1357/oh-my-pi it is a bundled `/review` command (`packages/coding-agent/src/extensibility/custom-commands/bundled/review/`: it resolves a PR, MR or local diff into a review target and builds the prompt) that runs the reviewer agent, whose structured result is the shape OMP2's `reviewer` agent already returns: `overall_correctness`, `explanation`, `confidence` and a list of findings with priority, confidence, file path and lines. OMP1's advisor is a separate module (`packages/coding-agent/src/advisor/`) of which OMP2's Director is the port. Only the file listing and the command entry point were read, not the review prompts. OMP2 has two pieces and no joined path: the Advisor Director and ADW's `Review` phase kind.
- The Advisor Director (`crates/agent/src/directors/advisor.rs`) pairs the session with the `@advisor` role model, reads the primary transcript as incremental session updates and speaks only through the `advise` tool, at candidate yields and optionally mid-turn. Its notes are advice (`nit`, `concern`, `blocker`); it accepts or rejects nothing. It exists inside one session, not inside an ADW run.
- ADW's `Review` phase is "a model turn that judges another phase's output" (`crates/adw/src/workflow.rs`, `PhaseKind`). Its verdict is the first word of the answer: `ACCEPT`, else a rejection carrying the text (`crates/driver/src/adw/production.rs`, `judge`).
- That review is not independent. Every model phase, including review, uses one selector (`model_phase_selector`: explicit `--model`, then `ai_model`, then `@smol`), so the reviewer is the producer's model. There is no judge role in the catalog's role selectors, and the reviewer is not required to see less than the producer saw.
- A producing model phase (`Agent`) is accepted on any answer: `judge` returns `accepted: true` for every model phase except `Review`. `Code` phases are decided by exit status. So a completion claim is the acceptance condition for every `Agent` phase, and a failed required check cannot override it unless a `Code` phase happens to run that check.
- The Elephant-Goldfish Model (EGM, github.com/google/elephant-goldfish-model) is a published pattern for this: an Elephant holds context and drafts; Goldfish reviewers run in a fresh context with no conversation history, each with one persona, and a synthesizer merges their reports. EGM's own rule is that "a review in the same context is not a Goldfish review". Its personas (zoom-out, comprehension, design critic, implementation readiness) are prompt files; running them took one reviewer subagent each in this session. Evidence of use is in the session that wrote this record (Open questions, below).

## Decision

**D1. Three roles with different authority.**
- **Gate** (deterministic): CI checks, tests, linters and any other required command. A failed required check rejects the phase. No model can overrule it.
- **Judge** (independent model verdict): reads the evidence and decides `Accept`, `Reject(feedback)` or `NeedsHuman`. Its `Accept` counts only when every gate passed.
- **Advisor** (existing): advice only. It never accepts, rejects or blocks a phase. A `blocker` note may raise a `NeedsHuman` request but is not a verdict.

**D2. Independence is a property OMP checks.** A judge runs in a fresh context that contains the assignment, the acceptance criteria, the artifacts (diff, test and check output, CI run ids) and nothing of the producer's conversation. It runs on a model route different from the producer's when one is configured, and with read-only authority (it can read the workspace and run the declared checks; it cannot write). When the configuration cannot supply a different route, the verdict is recorded as `independent: false` rather than hidden. (Not yet implemented: no `independent` field exists on `origin/omp2`.)

**D3. A new `@judge` role.** The catalog gains a `judge` role selector beside `advisor`, `smol`, `slow` and the rest. An unset `@judge` falls back to the `@slow` role. Independence is to be computed, not assumed: the verdict records `independent: true` only when the resolved route differs from the producer's route and the identity rule in O2a is met, otherwise `independent: false`. Not yet computed on `origin/omp2` (see O2c).

**D4. A structured verdict replaces the first-word parse.** The judge returns `Verdict { decision, feedback, criteria: [{id, met, evidence}] }`. An unparseable answer stays a rejection ("a reviewer that did not say ACCEPT has not accepted", kept from `judge`). The criteria list ties each acceptance criterion to the evidence for it.

**D5. A phase declares acceptance.** A phase can list acceptance criteria and required gates. A producing phase that declares none is accepted on its completion claim only when the workflow says so explicitly (`accept_on_claim`); otherwise it is `Unverified` and cannot satisfy a dependent phase that requires verified input. This is a behavior change; the owner ratified it as shipped on 2026-12-10 (O1, Open questions).

**D6. Executors report evidence, never verdicts.** An `EvidenceBundle` holds gate results, diff and artifact digests and the executor's own claim. ADW alone decides acceptance from it (ADR 0052 D4). The judge's identity, model route, context digest and the evidence digest are written into the `adw.phase.settle` entry (ADR 0051 D3), so provenance answers who accepted which work on what evidence.

**D7. The EGM pattern is a first-party review recipe, not core.** A review-loop recipe ships as a workflow extension: parallel fresh-context reviewers (zoom-out, comprehension, critic, readiness), a synthesizer, and the gate-first rule above. Core owns the role, the verdict contract and the independence checks; the personas and the loop are data an extension supplies, and a user may replace them.

**D8. Judges do not judge themselves.** The executor or model route that produced a phase is excluded from judging it, and a judge cannot be the assigned executor of a dependency of the work it judges.

## Consequences

- Acceptance becomes inspectable: criteria, evidence and the verdict's independence are on record.
- Cost rises: a judge turn per verified phase. D5 lets cheap phases stay claim-accepted by explicit choice.
- A workflow author must declare criteria for anything that matters. That is deliberate.

## Open questions for the owner

O1 to O3 were answered by the owner on 2026-12-10. The questions are kept as asked; each answer follows it. The sources are [`docs/research/adr0053-o8-omp-v1-research.md`](../research/adr0053-o8-omp-v1-research.md) (O1 to O3) and [`docs/research/adr0053-verification-ir-comparison.md`](../research/adr0053-verification-ir-comparison.md) (VerificationIR Q1, Q2). This record stays `proposed`; recording these answers does not accept it, and acceptance is the owner's alone.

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

These answers are PROVISIONAL. The owner decided them on 2026-12-12 after a structured review, and the owner can overturn them.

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
- Q4: the critic found that the two tests ADR 0040 D1 requires before acceptance do not exist (`grep` finds neither; checked by the author), and that a crash after the Accepted commit can yield a duplicate remote run.
- The comprehension reviewer found Q2, Q3 and Q4 not decidable from the text alone.
- A fourth reviewer (implementation readiness) ran on these ADRs and found factual errors in the first drafts of 0051 and 0052, now corrected: the journal is raw SSE framing and not JSON Lines, and its kind set is closed on encode and open; the delegated `Feature` variants are not the names first used; `omp adw list` already exists for workflow definitions; one citation of ADR 0039 was wrong. That is the case for running a readiness review before a record is circulated.

So the author's recommendation was revised in every one of the four. That is the case for D2 (independence is checked, not assumed). Limits: the first two reviewers read their persona files partially because large tool output was truncated; the critic's file:line claims were spot-checked, not all verified; `implementation_readiness` was run on the ADR set, not on the questions.

## Not yet specified (readiness review, 2026-11-12)

Undefined: the field types, wire form and parse rule of `Verdict` (a starting point is the `reviewer` agent's result: `overall_correctness`, `explanation`, `confidence`, findings with priority, confidence, file and line range, which OMP2 already produces and OMP1's `/review` command consumes); a `Run` state for `NeedsHuman`; the TOML schema for acceptance criteria, required gates, criterion ids and `accept_on_claim`; how a dependent phase declares it requires verified input (`Run` has no such concept); the mechanism that makes a judge read-only; the definition of "context digest"; the contract for collecting artifacts (diff, check output, CI run ids); a migration for existing workflows if the recommended default (O1) is adopted; and tests for D8 and for "the advisor never accepts". This record is a proposal, not implementation-ready.

## VerificationIR (owner answer 2026-12-03, OQ-17)

On 2026-12-03 the owner accepted option C of [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md) (ADR 0079, O1). `VerificationIR` becomes a real type, and this record is where it is defined. `CodeQueryResult` (ADR 0079) does not stand in for it: that type describes code relations, not test or CI results. The judge (D1, D4) is its consumer. This section changes none of D1 to D8.

What it must unify. Three sources report whether checks passed, and no two share a shape (read on `origin/omp2` on 2026-12-03):
- `omp-ci`: `Pipeline` (`provider`, `id`, `name`, `status`, `web_url`, `revision`, `jobs`) and `Job` (`id`, `name`, `status`, `web_url`); status is `CiStatus` (`Queued`, `Running`, `Success`, `Failure`, `Canceled`, `Skipped`, `Manual`). `crates/ci/src/run.rs:88,118`, `crates/ci/src/status.rs:29`.
- `forge::Check`: `name`, `state`, `required`, `web_url`; state is `CheckState` (`Pending`, `Success`, `Failure`, `Error`, `Neutral`), a different enum from `CiStatus`. `crates/forge/src/check.rs:31,58`.
- The `green-loop` extension's cache: the path and run watermarks live under `omp.state_dir()/green-loop/` as a rebuildable cache, and session rewind does not restore them. Its truth is a cache, not a record. `extensions/green-loop/README.md:17-20`.

One thing the comparison did not list: the driver already has its own types for required-check results and retained evidence (`CheckOutcome`, `CheckDisposition`, `GateVerdict` in `crates/driver/src/verification/policy.rs:56,85,113`; `EvidenceRecord` in `crates/driver/src/verification/evidence.rs:117`; the S1 to S3 work under Status in omp). Whether `VerificationIR` sits above those or replaces them was left open here and is answered below (owner decision 2026-12-10, Q1): it sits beneath them.

Slices are not defined yet. The S1 to S4 under Status in omp are the native-check slices of this record; they are not slices of `VerificationIR`. No field list, wire form or implementation order is set here. They need the same readiness review as the "Not yet specified" list above before code, and this record is still `proposed`.

**Owner decision 2026-12-10 (VerificationIR Q1): beneath the driver types.** `VerificationIR` is the provider-neutral shape of a *reported* check result: the shape that feeds driver admission (option B of the comparison note). `omp-ci`, `forge::Check` and the `green-loop` cache are its adapters. A host admission step maps a reported item to a `CheckObservation`, or to `Inconclusive` unless admitted. `CheckOutcome`, `CheckDisposition`, `GateVerdict` and `EvidenceRecord` stay the *established* half and the only gate input. The type is additive: it changes none of the S1 to S4 types or tests. It is not above the driver types and does not replace them.

**Owner decision 2026-12-10 (VerificationIR Q2): no, keep today's behaviour.** A provider-reported CI or forge result informs the judge and never counts toward a required PASS in the driver, because the reducer does not inspect result bytes or verify a tool's coverage (the `CheckObservation` contract, `crates/driver/src/verification/policy.rs:65-70`: an adapter that cannot establish provenance must emit `Inconclusive`; no code in `crates/driver/src/verification/` names a provider, CI or forge source, so the rule is a contract, not a check). This is revisitable. A change needs a defined admission path first; without one, a reported result cannot become a host-established PASS.

**Still open, not decided:** the field list, the wire form, the mapping table from `CiStatus` and `CheckState`, the admission rule, and the slices (closeout item D16). These need the same readiness review as the "Not yet specified" list before code.

## Acceptance tests

1. A failed required gate rejects a phase even when the judge says `Accept`.
2. A judge never receives the producer transcript (assert on the judge's input).
3. With no `@judge` configured, the verdict carries `independent: false`.
4. An unparseable judge answer rejects.
5. The `settle` entry names judge route, context digest and evidence digest.
6. A claim-only producing phase is `Unverified` under the recommended default and does not satisfy a verified-input dependency.

## Status in omp

Status: Partially implemented.

- `ProductionAdwHost::model_phase_selector_for` in
  `crates/driver/src/adw/production.rs` already selects `@judge` for an implicit
  review model; an explicit operator model remains authoritative. This existing
  selector does not prove route diversity or context independence.
- The Advisor Director and `Review` phase's first-word verdict are implemented.
  Producing native Agent phases are still accepted on their completion claim.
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
- `VerificationIR` (owner answer 2026-12-03, section above): not started. No type exists; the three sources it must unify are as listed there. Owner decision 2026-12-10: it sits beneath the driver types (Q1), and a provider-reported CI or forge result informs the judge but never counts toward a required PASS (Q2, revisitable; a change needs a defined admission path). Field list, wire form, admission rule and slices remain undefined.

## References

ADR 0051; ADR 0052; ADR 0079 (`CodeQueryResult` and the OQ-17 combination); ADR 0082 (`ReviewIR`, proposed); ADR 0039 (advisor transcript redaction notes); `crates/agent/src/directors/advisor.rs`; `crates/driver/src/adw/production.rs`; EGM, github.com/google/elephant-goldfish-model.
