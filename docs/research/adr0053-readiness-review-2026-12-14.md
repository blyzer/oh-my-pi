# ADR 0053 readiness review (EGM council), 2026-12-14

Target: `docs/adr/0053-independent-verdicts.md` at commit `3f490154ea` (worktree `/private/tmp/adr0053-decisions`, branch `feat/adr0053-owner-decisions`, base `b4e35a3004`). Ledger rows were also read at `omp2` tip `32fbe1ee84`. The review was read-only: nothing in either repository was edited, and no build or test ran. Unless a line says otherwise, `ADR:N` means line N of the ADR at `3f490154ea`.

## 0. Review record (OD-4 and O3b provenance)

- **Source revision reviewed:** ADR blob at `3f490154ea`, sha256 `36e766867faea916d4df839f2ccd0b797d0a5f685c9d94042a082a8c12192a22`. Owning source was read at the same revision. Between `b4e35a3004` and `omp2` `32fbe1ee84`, no cited file under `crates/catalog`, `crates/driver` or `crates/journal` changed. The seven files that did change in those crates are `crates/catalog/src/snapshot.rs`, `crates/driver/src/evalgate_host.rs`, `crates/driver/src/evalgate_store.rs`, `crates/driver/src/headless/ask.rs`, `crates/driver/src/headless/kernel.rs`, `crates/driver/src/headless/mod.rs` and `crates/driver/src/lib.rs`.
- **Inputs read:**
  - the ADR;
  - the question sheet `/private/tmp/adr-scoping/adr0053-owner-questions.md` (its sha256 `9832e0c2...b6bfd` matches the pin at ADR:171);
  - the prior review `/private/tmp/adr-scoping/review-unlanded-2026-12-14.md` (commit 3 section);
  - `docs/adr/STATUS.md:80`;
  - `docs/adr/TASKS.md`, both on the branch and on `omp2` `32fbe1ee84`;
  - `docs/research/adr0053-o8-omp-v1-research.md` and `docs/research/adr0053-verification-ir-comparison.md`;
  - the source files cited below.
- **Drafter and synthesizer (the Elephant):** a Claude (Anthropic) model running in a session with no access to the ADR's authoring conversation. The host's served route was not visible from inside the session.
- **Fresh-context pass (Goldfish):** three reviewers, each in a new completion with no conversation history. The persona prompts are original text written for this review; no EGM persona text was used (O3a). Each reviewer received the same packet:
  - the numbered ADR at `3f490154ea`;
  - sheet excerpts (lines 7-24, 68-80, 118-226);
  - 15 source facts the drafter had verified (F1-F15, Appendix C);
  - the drafter's draft verdict and decisions.

  Lenses and routes:
  - **Newcomer reader:** requested route `@free`. The approved roster entry is `kilo-free/nvidia/nemotron-3-ultra-550b-a55b:free`, and the model reported itself as "Nemotron 3 Ultra".
  - **Adversarial critic** and **implementation readiness:** requested tier `slow`. The roster entry is `anthropic/claude-fable-5-2`, and the model reported itself as "Claude".
- **Multi-viewpoint pass:** one reviewer on route `@free` gave six labelled viewpoints (facts, risks, benefits, intuition, alternatives, process).
- **Independence (O2a, O3b):** no pass is labelled independent.
  - The `@free` reviewers differ from the drafter in provider and model family, but only by self-report. The host did not observe the served identities, and under O2a an unresolved identity counts as unknown.
  - The `slow` reviewers share the drafter's provider; whether they share its model is unknown.
  - Whether the drafter's model matches the ADR author's is also unknown.
- **Limits:**
  - The reviewers had no file access. They judged source claims only through facts F1-F15. The drafter checked every finding that cites source against the source.
  - The pass status of the two ADR 0040 tests was not checked.
  - That the owner actually gave the answers of 2026-12-12 or 2026-12-14 cannot be verified from the repository.
- **Results:** two reviewers returned `NOT-READY` (newcomer, multi-viewpoint) and two returned `READY-TO-ACCEPT-AFTER-FIXES` (critic, readiness). None found the record acceptable as written. Appendix A gives the disposition of every finding, and Appendix B has the raw outputs.

## 1. Verdict: NOT-READY at `3f490154ea`

Every blocking gap is a text change; no code is needed. If the parent applies section 3 verbatim, in one commit rebased onto `omp2`, the record becomes **READY-TO-ACCEPT, accepted with conditions**. The decision D1-D8 is then accepted, and implementation is limited to the allow-list in the new Implementation gate.

**Reading of the ruling (to confirm).** The 2026-12-14 ruling keeps the ADR `proposed` 'until an EGM readiness review is recorded', and OD-1 answers `accept`. Section 3.1 reads these together as: the owner's acceptance takes effect once this review is recorded and section 3 is applied. If the owner meant a further decision after the review, the status stays `proposed` and the owner decides; the council should not set it.

The review covers the section 3 text. If the applied commit departs from it, the departure needs a new fresh-context pass over the diff before the status line changes (O3b: record the source revision that was reviewed).

### Blocking gaps

- **B1. The record holds contradictory independence rules.**
  - O2b (ADR:53) says an `independent: false` Accept counts only when "the selected policy explicitly permits non-independent review ... Until enforcement exists, keep the current rejection." OD-3 (ADR:175) says the same Accept counts and is recorded, unless the phase opts in to `require_independent`. These are opposite defaults.
  - D8 (ADR:35) excludes "the executor or model route that produced a phase" from judging it. D2 (ADR:23) and OD-3 both allow a same-route judge whose verdict is recorded as `independent: false`.
  - Acceptance test 3 (ADR:116) expects `independent: false` when `@judge` is unset. D3 (ADR:25) makes an unset `@judge` fall back to `@slow` (`crates/catalog/src/selection.rs:465`, test `:1228-1243`), which can differ from the producer.
- **B2. The standing of the 2026-12-12 answers is undefined.**
  - ADR:49, 52-54 and 57-58 present them as "Answered 2026-12-12 (owner)". ADR:61-63 calls the same answers "PROVISIONAL".
  - They entered the repository inside commit `dbd9264b6a`, a squash of PR #994 titled "fix(auth): disable an account only on a terminal refresh answer (ADR 0078 S3)".
  - OD-2, OD-3 and OD-4 re-answer three of them. B1 cannot be resolved until the record says which answer governs.
- **B3. Context, Decision and Status in omp contain factual errors when checked against source.**
  - ADR:12 says there is "no judge role" and that every phase uses one selector. In fact the catalog lists `judge` at `crates/catalog/src/selection.rs:177`, with the fallback at `:465`. A `Review` phase uses `@judge` unless `--model` is set (`crates/driver/src/adw/production.rs:341-353`). The ADR's own ADR:125-128 already says this.
  - ADR:13 concludes that a producing phase is accepted on any answer. The `judge` branch that accepts every non-`Review` phase (`production.rs:904-912`) is not reached by any production path: `judge_delegated` (`:936-947`) is called only from tests (`:1582-1588`), and Prompt phases settle through `judge_with_verification` (`:735-757`), which rejects an unverified phase (`:1054-1062`). ADR:13 therefore describes code that no longer governs production.
  - ADR:23 says "(Not yet implemented: no `independent` field exists on `origin/omp2`.)" The field exists at `crates/journal/src/runlog.rs:174-177` and `crates/driver/src/adw/mod.rs:46-48`, and every construction site sets it to `None`.
  - ADR:130 says "Producing native Agent phases are still accepted on their completion claim." That is false per `production.rs:1041-1062`.
  - ADR:91 says OMP1's `/review` "consumes" the reviewer shape, and ADR:9 says the `/review` reviewer returns that shape. `docs/research/adr0053-o8-omp-v1-research.md:60` refutes the consumption claim: the shape has no consumer except UI rows, and the bundled reviewer does not set `structured`, so the shape is not guaranteed.
  - ADR:91 does not mention that the reviewer result types now live in `omp-review` (`crates/review/src/lib.rs:78-98`, `parse_review_verdict` at `:136`; ADR 0082 S1, PR #992).
  - ADR:83 says the two ADR 0040 tests do not exist. Both exist: `crates/agent/tests/jobs.rs:2793` (`execution_no_node_no_start_on_restart`) and `:2814` (`execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start`). This is dated evidence, so annotate the line rather than rewrite it.
  - ADR:14 points to "Open questions" for the EGM evidence, which is actually at ADR:76-87.
  - `docs/adr/STATUS.md:80` claims a "`Verdict` struct with `independent` field persisted in journal settle entries". The struct is `#[allow(dead_code)]` and unused (`production.rs:962-973`), and the journal field is always `None`.
  - Status in omp leaves out two gaps against the decision:
    - **D1 (gates before judges):** a `Review` phase returns its first-word verdict without consulting the verification policy (`production.rs:990-993`), although the doc comment at `:981-982` says it does. So D1 and acceptance test 1 are unmet.
    - **O1 option B (no claim-acceptance past a mandatory gate):** if `VerificationPolicy::evaluate` returns an error (any `PolicyError` variant at `crates/driver/src/verification/policy.rs:135-150`, such as a duplicate or undeclared observation), control falls through to claim acceptance (`production.rs:997-998`, `:1044-1052`). That waives a declared mandatory gate, which O1 option B forbids (ADR:49). An inconclusive result, by contrast, rejects (`:1020-1036`).
- **B4. The authority statements and ledgers drift from the decisions.**
  - ADR:45 says acceptance "is the owner's alone". `omp2` `docs/adr/TASKS.md:43` (`32fbe1ee84`) records the 2026-12-14 ruling that the council (EGM) decides owner-gated items. The branch, based on `b4e35a3004`, still has the old text at `TASKS.md:43-44`, so the parent must rebase onto `omp2` first.
  - The notes column of `STATUS.md:80` still lists accept_on_claim authority, the identity rule, the `independent: false` Accept, `--model`, persona vendoring and the AGENTS.md rule as open follow-ups.
  - TASKS (`:256-261` on the branch, `:260-266` on `omp2`) still lists 0053 O1, O2 and O3 as OPEN and says "acceptance is owner-only".
- **B5. Two numbering schemes collide.** ADR:171 says the OD numbers avoid collisions, but ADR:173 ("required by Q7") and ADR:180 (Q3, Q5, Q6, Q8, Q9) use the external sheet's numbers. In the ADR itself, Q1-Q4 already name other things (ADR:78-84), and so do the VerificationIR Q1 and Q2 (ADR:106-108). "Q3" therefore means two different things inside the one file.
- **B6. The council decisions and the gate are missing.**
  - The five items handed to the council (ADR:180) have no recorded decisions.
  - The record has no `Implementation gate` section, which the repository's ADR shape requires (see `omp-adr`) and which an "accepted with conditions" status needs.
  - ADR:91 still ends "This record is a proposal, not implementation-ready."
- **B7. OD-4 applies to this ADR and is not met.** OD-4 (ADR:176) requires both recorded passes, with provenance (reviewer identity, source revision, findings, disposition), before an ADR that contains owner questions is accepted. ADR 0053 contains owner questions, and no such record exists at ADR:169-180. This review supplies the record, but it must be written into the ADR.
- **B8. The acceptance tests are inconsistent or missing.**
  - Test 3 (ADR:116) contradicts D3; see B1.
  - Test 5 (ADR:118) depends on the context digest, which is undefined.
  - Test 6 (ADR:119) names an `Unverified` state and "the recommended default". The shipped behaviour is a rejection (ADR:48; `production.rs:1054-1062`).
  - No tests exist for OD-2, OD-3, D8, or "the advisor never accepts", although ADR:91 lists the last two as missing.

### Non-blocking (fix in the same change where the text is supplied below; otherwise follow-ups)

- **N1.** OD-2 is compatible with O1 option B and should be recorded as its mechanism. The operator is the named approver, and the approved definition digest binds the workflow revision and scope (`crates/driver/src/adw/definition.rs:227`).
- **N2.** The 0053-G5 ids disagree. `docs/research/adr-partials-closeout-plan.md:329` defines G5 as the Verdict wire form, NeedsHuman and acceptance TOML. TASKS (branch `:257`) uses G5 for `accept_on_claim` authority.
- **N3.** OD-5 and OD-6 are recorded only in ADR 0053. `docs/design/acp-extension-profiles.md`, ADR 0040 and their TASKS rows have not been updated.
- **N4.** `AGENTS.md:850-852` still says "when installed" at both `3f490154ea` and `32fbe1ee84`. The owner's main checkout has an uncommitted `AGENTS.md` edit, which ADR:59 leaves for the owner to apply.
- **N5.** The pinned question sheet and this review both live under `/private/tmp`, which is not durable. Commit copies under `docs/research/` (section 3.10).
- **N6.** The dead `Verdict` struct (`production.rs:962-973`) should be replaced by the D4 type when that type is built.
- **N7.** Name clash: in OMP1, the `judge` role selects a calibrated decision model for typed answers, not acceptance (`docs/research/adr0053-o8-omp-v1-research.md:64`). The D3 text should say so.

## 2. Council decisions on the five open items

The sheet's item numbers map to council decisions as follows: sheet Q3 -> C-1, Q5 -> C-2, Q6 -> C-3, Q8 -> C-4, Q9 -> C-5. Binding inputs:

- O2 (ADR:51): independent means a different model; a different provider is recorded but not required.
- O2a: the identity rule (ADR:52).
- O2c: an explicit `--model` does not establish independence (ADR:54).
- O3 and O3a: EGM is a development aid only; write original personas (ADR:56-57).
- VerificationIR Q1 and Q2 (ADR:106-108).
- OD-2 to OD-4.

### C-1 (sheet Q3): the identity rule for "different"

**Decision: the logical-model rule (R2), keyed on classified identity and limited by O2a.**

The canonical identity of a route is the triple (class, family, revision). It is computed by `Taxonomy::classify_id` (`crates/catalog/src/taxonomy.rs:818`) on the route's model id, after two steps:

1. `Taxonomy::identity_override` (`:601`) applies exact identity corrections.
2. `Taxonomy::collapse` (`:675`) removes declared thinking, effort and lane suffixes.

A gateway prefix is normalized only when the taxonomy declares that alias. No other prefix is ever stripped.

Comparing the producer and judge identities gives one of three results:

- **Different model:** both resolve to a triple with a family, and the triples differ.
- **Same model:** the triples are equal.
- **Unknown:** any of the following holds:
  - either side fails to classify, or classification is ambiguous;
  - the classified triple has no family;
  - a multi-segment or gateway id has no declared alias;
  - a served model, where the route reports one, disagrees with the dispatched one. omp2 records `served_model` on observability events (`crates/observability/src/firehose.rs:276`), but no code compares it with the dispatched id today; OMP1's `detectServedModelMismatch` (`docs/research/adr0053-o8-omp-v1-research.md:63`) is not in omp2.

`independent` is `true` only for a different model whose judge context is shown to be fresh (D2): the context digest must be defined and acceptance test 2 must pass. Until both hold, no verdict records `true`. A different-model result records `unknown` with the reason `context-unverified`, as O2c requires.

Each verdict also records:

- both routes and both triples;
- `family_differs` and `provider_differs`;
- the rule id `0053-C1/1`;
- the digest of the taxonomy in use.

`unknown` behaves as `false` in every policy decision and is never displayed as independent. A legacy `None` means "not computed".

**Rationale.** The owner already fixed the meaning (a different model, with provider recorded) and the constraints: different ids alone prove nothing, and an unresolved identity is unknown (ADR:51-52). Comparing collapsed strings can fail open: `collapse` (`taxonomy.rs:675-700`) removes suffixes and does not strip a route prefix. The taxonomy does hold gateway routing data (`taxonomy.rs:496-514`, `:2145-2149`, `:2425-2443`) that this review did not analyse for identity, so whether `openrouter/anthropic/x` and `anthropic/x` compare as the same model is unverified. The triple rule fails closed either way. Three reviewers raised the case; the claim rests on this check. Comparing classified triples fails closed instead. It reuses the existing functions (O8:63 records that OMP1 uses the same class, family and revision key), and it treats a new revision as a different model, which matches "a different model". The sheet's fallback to exact-string comparison for unclassifiable ids is dropped, because it contradicts O2a. Recording the rule id and the taxonomy digest lets a stricter rule be applied to old records later, and protects them from recomputation after an `identity_override` expires.

**Options considered:**

- R1, exact route-string inequality: rejected; gateway and effort-suffix variants of one model would count as independent.
- R2, logical-model string after collapse, with exact-string fallback (the sheet's choice): rejected; it fails open on undeclared gateway prefixes and contradicts O2a.
- **R2 on classified identity: chosen.**
- R3, different family: rejected; stricter than the owner's "different model".
- R4, different provider: excluded by O2.

### C-2 (sheet Q5): may an explicit `--model` run claim independence?

**Decision: option 1.**

- `--model` stays authoritative for every model phase. This is the existing behaviour, pinned by `production.rs:341-353`, by tests at `production.rs:1715-1719` and `crates/app/tests/it/adw_cfg.rs:45-49`, and by `TASKS` (branch `:242`).
- The flag never establishes independence (O2c). Independence is computed by C-1 from the resolved producer and judge routes, and the recorded reason comes from that comparison, not from the flag being present.
  - When both phases share the `--model` route, the record is `false` with reason `same-model`, and the cause `explicit-model` is noted.
  - When a delegated producer's identity is not reported, the record is `unknown`.
- Under OD-3, such an Accept counts unless the phase declares `require_independent`. `omp adw run --model` must fail before the first phase when any phase declares `require_independent`.
- A separate `--judge-model` flag (option 3) remains a possible later addition.

**Rationale.** Option 1 keeps the operator override that tests and the ledger already pin, and it removes today's silent `None`. O2c already rules out letting the flag create a claim. A preflight failure can be tested, which a vague "warn" cannot, and it stops an author's `require_independent` from being defeated by a command-line flag halfway through a run. A delegated producer, such as an ACP agent under ADR 0052, can run on a different model from the `--model` judge, so independence must be computed rather than assumed `false`.

**Options considered:**

- **1, keep `--model` total and record the computed value: chosen.**
- 2, apply `--model` to producers only: rejected; it changes a pinned override.
- 3, add a `--judge-model` flag: deferred as an additive change.

### C-3 (sheet Q6): may the D7 recipe vendor EGM persona text?

**Decision: option 2, under O3a.**

- The D7 recipe ships original OMP personas for code acceptance, built around criteria and evidence. It contains no verbatim copy or close paraphrase of EGM text.
- EGM stays a development aid. `.claude/skills/NOTICE` and `.claude/skills/EGM-PROVENANCE.md` are unchanged.
- Persona and recipe files define the judge, so the runtime loads them only from the extension or the operator layer, never from a project path the producer can write.
- A project-layer override needs a later recorded decision that extends OD-2's digest approval to a digest of the whole recipe. OD-2's digest today covers only the workflow TOML (`crates/driver/src/adw/definition.rs:227`).
- The persona digest is part of the judge context digest (D6).

**Rationale.**

- O3a already says "write original OMP personas".
- EGM's personas review documents, not code or test evidence (sheet:178, citing O8). D4 needs criteria tied to evidence.
- Verbatim vendoring would add NOTICE and provenance upkeep for text that does not fit the task.
- O8:61 shows that OMP1 let a project file replace the reviewer, which is a path for the producer to write its own judge. The loading rule closes that path without inventing a new trust store.

**Options considered:**

- 1, vendor the text verbatim: rejected (licence upkeep, poor fit, against O3a).
- **2, original personas: chosen.**
- 3, EGM structure as inspiration with fresh text: equivalent in effect; the D7 text may credit the pattern.

### C-4 (sheet Q8): VerificationIR field list, wire form, mapping table, admission rule and slices

**Decision: adopt the five-slice order in `docs/research/adr0053-verification-ir-comparison.md:92-98`.**

Slice 1 is doc-only and is written into this ADR. It defines:

- the field list and the wire form;
- the mapping table: `CiStatus` (`crates/ci/src/status.rs:29`) and `CheckState` (`crates/forge/src/check.rs:58`) map to a reported-status enum, and that enum maps to `CheckObservation`;
- the admission rule.

Baseline admission rule:

- Every reported item maps to `Inconclusive`.
- The `green-loop` cache is always `Inconclusive`, because it is a rebuildable cache (ADR:100).
- Reported results shown to the judge are labelled "reported, not established".

Any admission path that would let a reported result count toward a required PASS reverses VerificationIR Q2 (ADR:108). That reversal needs an explicit owner decision recorded in this ADR; the council does not reopen an owner answer.

Slice order and scope:

- Slices 2-5 begin only after slice 1 passes a fresh-context readiness review.
- Slice 5, the `green-loop` adapter, is deferred, not removed, because owner Q1 names it as an adapter (ADR:106).
- VerificationIR is additive and sits beneath the driver types, so it does not gate acceptance of D1-D8.

Slice 1 may start from this non-normative sketch:

- **Fields:** `source_kind` (ci, forge or cache), `provider`, `run_or_check_id`, `name`, `revision`, `reported_status`, raw `provider_status`, `required` (forge only), `web_url`, `observed_at`, and `reporter` (adapter id and version).
- **`reported_status` values:** pending (`Queued`, `Running`, `Pending`), success, failure, error, cancelled, skipped, neutral, manual.

**Rationale.** The owner fixed the type's position and the no-PASS rule. What remains is type design, which a doc-only first slice settles cheaply and exposes to review before any adapter code exists. Defining the full type now would skip the readiness review the ADR already requires (ADR:104, ADR:110). Waiting for the judge to exist first leaves the judge without its input type.

**Options considered:**

- **Five slices, doc-only first: chosen.**
- Define the full type in this change: rejected; no review of the fields would happen.
- Defer until the judge exists: rejected; slice 4 is the judge's input.
- Fold into ADR 0082 `ReviewIR`: rejected; ADR 0082 keeps review apart from verification, and on 2026-12-03 the owner placed VerificationIR in 0053 (ADR:95).

### C-5 (sheet Q9): the rest of "Not yet specified"

**Decision: a hybrid. Settle four items now, and gate the rest behind one doc-only readiness review.**

Settled now:

- **(a) Judge authority.**
  - The judge's read-only status is a tool allowlist enforced by the tool grant (read-tier tools only), never a line of prose (O8:62).
  - The judge does not run checks. Gates run on the host or EnvD gate path (S4), and the judge receives their results. This amends D2's phrase "run the declared checks".
  - Workspace content is untrusted data. "Fresh context" means no producer conversation, not a workspace free of producer-written files; this is a known limit.
- **(b) `NeedsHuman` until a Run state exists.**
  - A judge's `NeedsHuman` settles exactly like `Reject(feedback)`, so the existing correction and retry path applies.
  - An Advisor `blocker` is recorded and surfaced but never changes a phase outcome (D1).
- **(c) Migration.**
  - The O1 migration item is closed, because O1 ratified behaviour that was already shipped (ADR:48).
  - It is replaced by an OD-2 migration. Once OD-2 is enforced, existing `accept_on_claim = true` workflows without an approved digest start to reject. That change ships with an operator-visible diagnostic and an approval path.
- **(d) Acceptance tests.** The list is rewritten in section 3.6.

Gated until one doc-only readiness review has settled each in this ADR:

- the `Verdict` field types, wire form and parse rule. These build on `omp_review::ReviewVerdict` (`crates/review/src/lib.rs:78-98`) and add `decision`, `criteria [{id, met, evidence}]`, the C-1 independence record, and an optional probability and confidence for decision-model judges;
- the acceptance TOML: criteria, criterion ids, required gates, `require_independent`, and `accept_on_claim` approval;
- the OD-2 approval store, which must sit outside project-writable paths and name the approver;
- how a dependent phase declares that it requires verified input;
- the context digest and the evidence digest;
- the artifact-collection contract;
- a `NeedsHuman` Run state;
- capturing and freezing the workflow definition digest before the first phase runs.

**Rationale.** OD-1 is `accept`, and nothing is blocked by accepting the decision while these definitions are written. Items (a) to (d) carry the trust rules that reviewers found unsafe to leave open:

- a judge that runs producer-written code;
- an Advisor whose `blocker`, if mapped to rejection, would act as a veto;
- a silent rejection wave once OD-2 is enforced;
- tests that contradict D3.

The rest are type definitions, which one review settles more coherently than scattered slice plans would.

**Options considered:**

- 1, one review settles everything before acceptance (the sheet's choice): rejected; OD-1 chose to accept, and waiting buys nothing.
- 2, settle each item in its own slice: rejected; trust rules would be decided slice by slice.
- 3, split into a follow-up ADR: rejected; the owner placed these items here.
- **4, hybrid: chosen.**

## 3. Text for the parent to apply to the ADR and ledgers

Apply 3.1-3.12 in one commit on a branch rebased onto `omp2` (`32fbe1ee84` or later). Line numbers refer to `3f490154ea`. Text in quote blocks is to be inserted verbatim, without the leading `> `.

### 3.1 Status line (ADR:3), replace with

> Status: accepted by the owner on 2026-12-14 (OD-1), with conditions: effective once the EGM readiness review below was recorded (OD-4); council decisions C-1 to C-5 apply; implementation is limited to "Implementation gate".

### 3.2 Context corrections (dated evidence is annotated, not rewritten)

At the end of ADR:9, append:

> (Checked 2026-12-14 against `docs/research/adr0053-o8-omp-v1-research.md:60`: in OMP1 that shape has no consumer except UI rows, and the bundled reviewer does not request structured output.)

At the end of ADR:12, append:

> Since then (checked at 3f490154ea): the catalog has a `judge` role (`crates/catalog/src/selection.rs:177`) that falls back to `@slow` when unset (`:465`, test `:1228-1243`), and a `Review` phase runs on `@judge` unless an explicit `--model` is given (`crates/driver/src/adw/production.rs:341-353`). Nothing compares the judge's route with the producer's.

At the end of ADR:13, append:

> Since then: producing Prompt phases settle through `judge_with_verification` (`production.rs:735-757`, `983-1062`), which rejects a phase with no passing gate unless it declares `accept_on_claim` (O1, shipped). The `judge` branch that accepts every non-`Review` phase (`:904-912`) is not reached by a production path; `judge_delegated` (`:936-947`) is called only from tests.

In ADR:14, replace "Evidence of use is in the session that wrote this record (Open questions, below)." with:

> Evidence of use is in "Evidence from using EGM on the owner questions", below.

At the end of ADR:83, append:

> (Dated 2026-11-12. Both tests now exist: `crates/agent/tests/jobs.rs:2793` and `:2814`; whether they pass is the OD-6 verification step for ADR 0040.)

### 3.3 Decision amendments

In ADR:23 (D2), replace "(it can read the workspace and run the declared checks; it cannot write)" with:

> (it can read the workspace and the results of the declared gates, which the host runs; it runs no process and cannot write; C-5)

Also in ADR:23, replace "(Not yet implemented: no `independent` field exists on `origin/omp2`.)" with:

> (Partly implemented: an `independent: Option<bool>` field exists in the journal settle entry and the ADW phase result (`crates/journal/src/runlog.rs:174-177`, `crates/driver/src/adw/mod.rs:46-48`); every path sets it to `None` and nothing computes it. C-1 defines the computation.)

In ADR:25 (D3), replace "the identity rule in O2a is met" with "the identity rule in O2a, as defined by council decision C-1, is met". At the end of D3, append:

> `@judge` here selects the acceptance judge; it is not OMP1's `judge` role, which selects a calibrated decision model for typed answers (`docs/research/adr0053-o8-omp-v1-research.md:64`).

At the end of ADR:35 (D8), append:

> The producing executor never judges its own phase. A judge on the producer's model route is allowed where D2 records it (no different route available); owner answer OD-3 governs that case: its verdict is never `independent`, it counts and is recorded, and a phase that declares `require_independent` rejects it.

### 3.4 Open questions: authority sentence (ADR:45)

Replace "This record stays `proposed`; recording these answers does not accept it, and acceptance is the owner's alone." with:

> This record stayed `proposed` until owner answer OD-1 and the readiness review recorded below. Under the owner ruling of 2026-12-14 (`docs/adr/TASKS.md`, decision matrix), the council (EGM) decides owner-gated items; its decisions are in "Council decisions 2026-12-14".

### 3.5 Provisional answers intro (ADR:63)

Replace ADR:63 with:

> These answers were provisional when recorded on 2026-12-12. Owner answer OD-4 (2026-12-14) confirmed them, so they are no longer provisional. The `AGENTS.md` wording still takes effect only when the owner applies it: at `omp2` `32fbe1ee84`, `AGENTS.md:850-852` still reads "when installed".

### 3.6 Acceptance tests (ADR:112-119), replace the list with

> 1. A failed, inconclusive or unevaluable required gate rejects a phase of every kind, including `Review`, even when the judge says `Accept`.
> 2. A judge never receives the producer transcript (assert on the judge's input).
> 3. When the producer and judge resolve to the same canonical identity (C-1), for example one model configured for every role, the verdict records `independent: false` with reason `same-model`; when either identity is unresolved it records `unknown` with reason `unresolved-identity`; neither is displayed as independent.
> 4. An unparseable judge answer rejects.
> 5. Once the digests are defined (Implementation gate), the `settle` entry names the judge route, the context digest and the evidence digest.
> 6. A producing phase with no passing gate and no honored `accept_on_claim` is rejected (O1, shipped) and does not satisfy a dependency that requires verified input.
> 7. `accept_on_claim` is honored only when the operator approved the definition digest (OD-2); any change to the definition voids it; it never accepts a phase whose mandatory gate failed, was inconclusive or could not be evaluated.
> 8. With `require_independent`, an Accept whose independence is `false` or `unknown` rejects (OD-3); without it, the Accept counts and the record carries the independence value and reason.
> 9. `omp adw run --model` fails before the first phase when any phase declares `require_independent` (C-2).
> 10. The producing executor never judges its own phase, and a judge is never the assigned executor of a dependency of the phase it judges (D8).
> 11. The Advisor never accepts or rejects: an Advisor `blocker` note is recorded and never changes a phase outcome (D1, C-5).

### 3.7 Status in omp (ADR:129-130), replace the bullet with

> - The Advisor Director and the `Review` phase's first-word verdict are implemented. Producing native Prompt phases settle through `judge_with_verification` (`crates/driver/src/adw/production.rs:735-757`, `983-1062`): a passing policy accepts, a failing or inconclusive one rejects, `accept_on_claim` accepts on the claim, and otherwise the phase is rejected as unverified (O1, shipped).
> - Gaps against this record:
>   - **D1, gates first:** a `Review` phase returns its first-word verdict without consulting the verification policy (`production.rs:990-993`; the doc comment at `:981-982` says otherwise).
>   - **O1 option B:** a `VerificationPolicy::evaluate` error (`crates/driver/src/verification/policy.rs:135-150`) falls through to claim acceptance (`production.rs:997-998`, `1044-1052`).
>   - **C-1:** the `independent` field (`crates/journal/src/runlog.rs:174-177`, `crates/driver/src/adw/mod.rs:46-48`) is always `None`.
>   - **D4:** the `Verdict` struct at `production.rs:962-973` is dead code. The reviewer result types live in `omp-review` (`crates/review/src/lib.rs:78-98`, ADR 0082 S1).

In ADR:91, replace "which OMP2 already produces and OMP1's `/review` command consumes" with "which OMP2 already produces (now `crates/review/src/lib.rs:78-98`); OMP1's `/review` does not consume it (`docs/research/adr0053-o8-omp-v1-research.md:60`)". Replace the last sentence of ADR:91 ("This record is a proposal, not implementation-ready.") with:

> Council decision C-5 (2026-12-14) settles the judge's authority, the interim `NeedsHuman` rule, the migration item and the acceptance tests; the remaining items are gated by "Implementation gate". The decision is accepted; the record is not implementation-ready beyond that gate.

### 3.8 Owner decisions 2026-12-14 (ADR:169-180)

In ADR:173, replace "(required by Q7 before acceptance of an ADR with owner questions)" with "(required by OD-4 before acceptance of an ADR with owner questions)", and append:

> The review was recorded on 2026-12-14 ("Readiness review record", below); with it and the council decisions applied, the owner's `accept` takes effect with the conditions in "Implementation gate".

Replace ADR:180 with:

> Sheet numbering, used only in this section: sheet Q1, Q2, Q4, Q7, Q10 and Q11 are OD-1 to OD-6 above; sheet Q3, Q5, Q6, Q8 and Q9 went to the council and are decided as C-1 to C-5 in "Council decisions 2026-12-14". Q1 to Q4 in "Evidence from using EGM" and Q1 and Q2 under `VerificationIR` keep their own meanings.
>
> Standing of the earlier answers. The answers marked "Answered 2026-12-12 (owner)" above and the "Provisional answers" section entered the repository in commit `dbd9264b6a` (PR #994, an auth change). The council treats them as owner answers that OD-2 to OD-4 refine or supersede:
> - OD-2 implements O1 option B. The operator is the named approver, and the approved definition digest binds the workflow revision and scope. Claim-acceptance never waives a mandatory verification or security gate that did not pass.
> - OD-3 supersedes O2b's default and its "keep the current rejection" clause. O2b's rule that a non-independent Accept never satisfies a requirement for an independent verdict survives as `require_independent`. Treating `unknown` independence as not independent follows from O2a and O2b.
> - OD-4 confirms O3b and the three six-thinking-hats changes.
> - O2a, O2c and O3a stand; C-1, C-2 and C-3 apply them.

### 3.9 New sections, inserted after "Owner decisions 2026-12-14"

> ## Council decisions 2026-12-14
>
> Decided by the council (EGM) under the owner ruling of 2026-12-14. Evidence and the options considered: the readiness review named in "Readiness review record".
>
> - **C-1 Identity rule for "different" (sheet Q3).**
>   - The canonical identity of a route is (class, family, revision) from `Taxonomy::classify_id` (`crates/catalog/src/taxonomy.rs:818`), applied after `Taxonomy::identity_override` (`:601`) and `Taxonomy::collapse` (`:675`).
>   - A gateway prefix is normalized only where the taxonomy declares the alias; no other prefix is stripped.
>   - Producer and judge are different models when both identities resolve with a family and the triples differ, and the same model when the triples are equal.
>   - Independence is `unknown` when classification fails or is ambiguous, when a family is missing, when an id carries an undeclared gateway prefix, or when a provider-reported served model disagrees with the dispatched one.
>   - `independent: true` additionally requires a verified fresh judge context (D2: the context digest is defined and acceptance test 2 passes). Until then a different-model result records `unknown` with reason `context-unverified`.
>   - Each verdict records both routes and both triples, `family_differs`, `provider_differs`, the rule id `0053-C1/1` and the digest of the taxonomy in use.
>   - `unknown` acts as `false` in every policy decision and is never displayed as independent. A legacy `None` means not computed.
> - **C-2 Explicit `--model` (sheet Q5).**
>   - `--model` stays authoritative for every model phase (`crates/driver/src/adw/production.rs:341-353`) and never establishes independence (O2c).
>   - Independence is computed by C-1, and its reason comes from the comparison: a shared route records `false` with reason `same-model` and cause `explicit-model`; an unreported delegated producer records `unknown`.
>   - `omp adw run --model` fails before the first phase when any phase declares `require_independent`.
>   - A separate judge-route flag may be added later.
> - **C-3 Personas (sheet Q6).**
>   - The D7 recipe ships original OMP code-acceptance personas built around criteria and evidence, with no verbatim copy or close paraphrase of EGM text (O3a).
>   - EGM stays a development aid, and the existing notices are unchanged.
>   - Persona and recipe files load only from the extension or the operator layer, never from a producer-writable project path. A project override needs a later decision that extends OD-2's digest approval to a recipe digest.
>   - The persona digest is part of the judge context digest.
> - **C-4 `VerificationIR` (sheet Q8).**
>   - Five slices, in the order of `docs/research/adr0053-verification-ir-comparison.md:92-98`.
>   - Slice 1 is doc-only and lands in this record: the field list, wire form, mapping table from `CiStatus` and `CheckState` to a reported status and from there to `CheckObservation`, and the admission rule.
>   - Baseline admission: every reported item maps to `Inconclusive`, the `green-loop` cache always maps to `Inconclusive`, and reported results shown to the judge are labelled unestablished. A path that lets a reported result count toward a required PASS reverses VerificationIR Q2 and needs an owner decision recorded here.
>   - Slices 2 to 5 wait for slice 1's fresh-context readiness review. Slice 5 (`green-loop`) is deferred, not removed.
>   - `VerificationIR` does not gate D1 to D8.
> - **C-5 Remaining "Not yet specified" items (sheet Q9).**
>   - Settled now:
>     - **Judge authority:** read-only is a tool allowlist enforced by the tool grant. The judge runs no process: gates run on the host or EnvD gate path and the judge reads their results. Workspace content is untrusted data, and fresh context means no producer conversation, not a producer-free workspace.
>     - **`NeedsHuman`:** until a Run state exists, a judge's `NeedsHuman` settles exactly as `Reject(feedback)`. An Advisor `blocker` is recorded and surfaced and never changes an outcome.
>     - **Migration:** the O1 migration item is closed (O1 ratified shipped behaviour). It is replaced by an OD-2 migration: once OD-2 is enforced, unapproved `accept_on_claim = true` workflows reject, with an operator-visible diagnostic and approval path.
>     - **Tests:** the acceptance tests above.
>   - Gated by "Implementation gate": the `Verdict` types, wire form and parse rule (built on `omp_review::ReviewVerdict`, `crates/review/src/lib.rs:78-98`, adding decision, criteria, the C-1 record, and optional probability and confidence); the acceptance TOML (criteria, criterion ids, required gates, `require_independent`, `accept_on_claim` approval); the OD-2 approval store (outside project-writable paths, naming the approver); the verified-input dependency; the context and evidence digests; the artifact-collection contract; the `NeedsHuman` Run state; and freezing the definition digest before the first phase.
>
> ## Implementation gate
>
> Accepted with conditions. Without a further decision, only these slices may start:
>
> - **Slice A, gates first.** A `Review` phase consults the verification policy before its first-word verdict. A failed, inconclusive or unevaluable required gate rejects every phase kind. A `VerificationPolicy::evaluate` error never falls through to claim acceptance. Correct the doc comment at `production.rs:981-982`. Pin with acceptance test 1 and an error-path test.
> - **Slice B, independence record.** Compute and record independence per C-1 and C-2, emitting only `false` or `unknown` (never `true`) until the context digest is defined and acceptance test 2 passes. Pin with acceptance test 3.
>
> Everything else waits for one doc-only, fresh-context readiness review that settles the C-5 gated list and `VerificationIR` slice 1 in this record: D4 `Verdict`, D5 acceptance TOML and its OD-2, OD-3 and C-2 enforcement, the D6 digests, the D7 recipe, and `VerificationIR` slices 2 to 5. Reversing `VerificationIR` Q2 needs an owner decision.
>
> ## Readiness review record (OD-4), 2026-12-14
>
> - **Reviewed:** this record at `3f490154ea` (sha256 `36e766867faea916d4df839f2ccd0b797d0a5f685c9d94042a082a8c12192a22`), with its ledger rows at `omp2` `32fbe1ee84`, the owner question sheet (sha256 `9832e0c2cadb864d39a14758b1bbac1f3113f80a7d9cc17b64b5ea38001b6bfd`) and the owning source.
> - **Fresh-context pass:** three reviewers with no conversation history, using original OMP persona text: newcomer reader (requested route `@free`, roster `kilo-free/nvidia/nemotron-3-ultra-550b-a55b:free`), adversarial critic and implementation readiness (requested tier `slow`, roster `anthropic/claude-fable-5-2`).
> - **Multi-viewpoint pass:** one reviewer giving six labelled viewpoints (route `@free`).
> - **Drafter and synthesizer:** a Claude model in a session without the authoring conversation.
> - **Independence (O2a, O3b):** served identities were not observed by the host, so no pass is labelled independent.
> - **Findings:** 8 blocking gaps (B1 to B8, all text) and 7 non-blocking items, all applied or recorded as follow-ups by this change. Every reviewer finding is dispositioned in the review report. Two reviewers returned not-ready and two returned ready-after-fixes; none found the record acceptable as written.
> - **Report:** `docs/research/adr0053-readiness-review-2026-12-14.md`.
> - **Condition:** this change applies the report's section 3 verbatim. Any departure needs a new fresh-context pass over the diff.

### 3.10 Research copies (same commit)

Copy `/private/tmp/adr-scoping/adr0053-readiness.md` to `docs/research/adr0053-readiness-review-2026-12-14.md`, and `/private/tmp/adr-scoping/adr0053-owner-questions.md` to `docs/research/adr0053-owner-questions-2026-12-11.md`. Then, in ADR:171, replace the `/private/tmp/...` path with the repository path and keep the sha256.

### 3.11 `docs/adr/STATUS.md:80`: replace the last three cells (Status | Gap or divergence | Owner decision)

Status:

> Accepted with conditions 2026-12-14 (owner answer OD-1 after the recorded EGM readiness review; council decisions C-1 to C-5; implementation limited to the ADR's Implementation gate). Partially implemented: `@judge` selection for implicit Review; Advisor and first-word Review; unverified-by-default for producing Prompt phases (`judge_with_verification`); S1–S3 input and evidence infrastructure; PR #658 adds an opt-in Bubblewrap A1/C1 Code gate with a Linux joined proof. The `independent` journal field exists and is always `None`; the `Verdict` struct is unused.

Gap or divergence:

> Review phases do not consult required gates (D1); a policy evaluation error falls through to claim acceptance (O1 option B); independence is not computed (C-1). Not built: `Verdict`, acceptance TOML and `require_independent`, the OD-2 approval store, the context and evidence digests, the `NeedsHuman` Run state, the D7 recipe and `VerificationIR` (C-4, slice 1 first). Exact S4 scope and validation are in the S4 research note.

Owner decision: keep the current cell and append:

> ; 2026-12-14: OD-1 accept (effective after the recorded readiness review), OD-2 `accept_on_claim` honored only for an operator-approved definition digest, OD-3 an `independent: false` Accept counts and is recorded (`require_independent` rejects it), OD-4 recorded review passes required before accepting an ADR with owner questions; council (EGM) C-1 to C-5

### 3.12 `docs/adr/TASKS.md` (`omp2` `32fbe1ee84` numbering)

Replace `:260-263` (the DECIDED 2026-12-10 bullet and its three OPEN sub-bullets) with the existing DECIDED 2026-12-10 line, its parenthetical changed to "(superseded by the 2026-12-14 acceptance below)", followed by:

> - **DECIDED 2026-12-14** ADR 0053 accepted with conditions: owner answer OD-1 after the recorded EGM readiness review; OD-2 `accept_on_claim` honored only for an operator-approved definition digest; OD-3 an `independent: false` Accept counts and is recorded, and `require_independent` rejects it; OD-4 recorded multi-viewpoint and fresh-context passes are required before accepting an ADR with owner questions, with stop-and-ask; council C-1 identity rule, C-2 `--model`, C-3 original personas, C-4 `VerificationIR` slice order, C-5 the "Not yet specified" split.
>   - **OPEN** Slice A: `Review` phases consult required gates; a policy evaluation error never falls through to claim acceptance.
>   - **OPEN** Slice B: compute and record independence (`false` or `unknown` only until the context digest exists).
>   - **BLOCKED** D4, D5, D6 and D7 code and `VerificationIR` slices 2 to 5: on one doc-only readiness review of the C-5 gated list and `VerificationIR` slice 1.
>   - **OPEN** follow-ups: the owner applies the OD-4 `AGENTS.md` wording; carry OD-5 into `docs/design/acp-extension-profiles.md` and OD-6 into ADR 0040 and its TASKS row (the two tests exist at `crates/agent/tests/jobs.rs:2793` and `:2814`); fix the 0053-G5 id in `docs/research/adr-partials-closeout-plan.md:329`.

Replace `:264` (`VerificationIR` OPEN) with:

> - **OPEN** ADR 0053 `VerificationIR` slice 1 (doc-only, C-4): field list, wire form, mapping table and admission rule, under a fresh-context readiness review; slices 2 to 5 follow.

In `:265`, replace "ADRs 0052 and 0053 are proposals, not implementation-ready" with:

> ADR 0052 is a proposal, not implementation-ready; ADR 0053 is accepted with conditions and gated by its Implementation gate

## Appendix A: disposition of reviewer findings

Key: NC = newcomer, CR = critic, BU = implementation readiness, HA = multi-viewpoint. The number is the reviewer's finding number.

| Finding | Disposition | Where |
|---|---|---|
| CR1 D8 contradicts OD-3 and D2 | Adopted; source-checked (ADR:23, 35, 175) | B1, 3.3 |
| NC2, BU9 O2b contradicts OD-3 | Adopted, with BU9's wording | B1, 3.8 |
| CR2, BU2, NC5 gateway prefixes fail open; comparison key not fixed | Adopted: classified triple, undeclared prefix gives `unknown`. NC5's alternative (treat a prefixed id as a different model) rejected: it fails open against O2a | C-1 |
| CR3, BU1 `true` needs the undefined context digest | Adopted: `true` withheld until the digest exists and test 2 passes | C-1, gate Slice B |
| CR4 unknown passes silently; pin the taxonomy | Adopted | C-1 |
| CR5, BU7, NC7 judge-defining files are producer-writable; OD-2's digest covers only the TOML | Adopted: personas from the extension or operator layer only; definition digest frozen before the first phase; approval store outside the project. Whether `@judge` or taxonomy overrides can be set by the project was not verified, so it is left to the gated review | C-3, C-5 |
| CR6, BU6 a judge running checks defeats read-only; workspace notes | Adopted: the host runs gates; workspace content is untrusted; D2 wording amended | C-5(a), 3.3 |
| CR7, BU5 `NeedsHuman` mapped to rejection gives the Advisor a veto | Adopted: only a judge's `NeedsHuman` rejects | C-5(b) |
| CR8 migration not closed | Adopted: replaced by the OD-2 migration | C-5(c) |
| CR9, NC8 Review skips gates | Adopted as a blocker and Slice A | B3, gate |
| BU3 claim-acceptance waives an inconclusive gate | Adopted in corrected form after a source check. `Inconclusive` rejects (`production.rs:1020-1036`); the waiver happens on an `evaluate` error (`policy.rs:135-150`, `production.rs:997-998`, `1044-1052`) | B3, test 7, Slice A |
| CR10, BU4 provenance: 2026-12-12 standing, sheet outside repo, reviewer models, re-review of the fixed text | Adopted | B2, N5, section 0, 3.9 condition, 3.10 |
| CR11, BU12, NC6 C-2 warning is untestable; derive the reason from routes | Adopted: preflight failure | C-2, test 9 |
| CR11, BU11 C-4: green-loop always inconclusive; label reported results; include `CheckObservation`; Q2 reversal needs the owner; slice 5 deferred, not removed | Adopted | C-4 |
| BU1 the gate contradicts itself; write an allow-list | Adopted | Implementation gate |
| BU8 tests 3, 5 and 6 | Adopted as a blocker | B8, 3.6 |
| BU10 annotate ADR:83; ADR:13 only its conclusion is refuted; ADR:14 pointer; ADR:125-128 vs ADR:12; do not import sheet line numbers | Adopted; `judge` at `production.rs:904-912` confirmed | B3, 3.2 |
| NC1, NC3, NC9, HA2-HA4 factual errors, ledger drift, numbering | Adopted (same as the drafter's) | B3-B5 |
| NC4 undefined terms; add a Definitions section | Partly adopted: C-1 defines identity, rule id and reasons; "delegated producer" means an ADR 0052 executor (`production.rs:742-745`); the digests stay in the gated doc-only review instead of being defined now | C-1, C-5 |
| NC10, HA6 dead `Verdict` struct; provenance | Adopted | N6, 3.7, 3.8 |
| NC11, HA6 `@judge` name clash; align with ADR 0082 / review types | Adopted | N7, 3.3, C-5 |
| NC12 test 3 | Adopted | B8 |
| HA1 record the review before acceptance | Adopted | B7, 3.9 |
| HA5 gate 0053 acceptance on the `AGENTS.md` commit and on the ADR 0040 tests passing | Rejected. The ADR 0040 tests belong to OD-6 for ADR 0040, not to this record. OD-4 binds by owner answer whatever `AGENTS.md` says, and the `AGENTS.md` edit is the owner's (ADR:59). Kept as follow-ups | N3, N4 |
| HA alternatives: accept now and record later | Rejected: OD-4 requires the record before acceptance | B7 |

## Appendix B: raw reviewer outputs (unedited)

### Newcomer reader (requested route `@free`)

REVIEWER: newcomer reader (Rust/code review background, zero project history)

## Findings

### 1. blocking — ADR:12, ADR:23, ADR:130, ADR:9/91, ADR:83, STATUS.md:80 — Factual errors vs verified source
- ADR:12 claims "no judge role in the catalog's role selectors" — F1 shows `judge` listed at `selection.rs:177` with fallback to `@slow` at `:465`.
- ADR:23 claims "no `independent` field exists on `origin/omp2`" — F3 shows it exists in `runlog.rs:174-177` and `mod.rs:46-48` (always `None`).
- ADR:130 claims "Producing native Agent phases are still accepted on their completion claim" — F4 shows `judge_with_verification` rejects unverified phases by default unless `accept_on_claim`.
- ADR:9 and ADR:91 claim OMP1's `/review` consumes the reviewer result shape — F12 refutes: "only UI rows use it".
- ADR:83 claims two ADR 0040 tests "do not exist" — F11 shows both exist at `jobs.rs:2793,2814`.
- STATUS.md:80 claims "Verdict struct with independent field persisted in journal settle entries" — F5 shows the `Verdict` struct is `#[allow(dead_code)]` and unused.
**Change:** Correct every line above to match F1-F13 before acceptance.

### 2. blocking — ADR:53 (O2b) vs ADR:175 (OD-3) — Direct contradiction on `independent:false` Accept semantics
- O2b (2026-12-12): "counts only when... policy explicitly permits non-independent review... Until enforcement exists, keep the current rejection."
- OD-3 (2026-12-14): "counts-recorded: it counts and is recorded; a phase may opt in to `require_independent`, which turns it into a rejection."
**Change:** ADR must record OD-3 as the governing answer (later date) and strike O2b's "keep current rejection" clause. Drafter's G1 resolution is correct: OD-3 supersedes; surviving O2b clauses = gate-first (D1) + "never satisfies a requirement for an independent verdict".

### 3. blocking — ADR:45, ADR:173, TASKS.md:260-266 (F8) — Authority/ledger drift
- ADR:45: "acceptance is the owner's alone" — superseded by OD-1 (revert to proposed until EGM readiness review) and TASKS.md:43 (council decides owner-gated items).
- TASKS.md:260-266 still lists O1/O2/O3 as OPEN and "acceptance is owner-only" despite OD-1..OD-6.
**Change:** Update ADR:45 to reflect OD-1 ruling. Update TASKS.md in same commit or record follow-up.

### 4. blocking — ADR:91, C-1, C-5 — Undefined terms required to implement
Cannot apply without asking:
- "context digest" (D6, C-1, C-3) — not defined anywhere.
- "evidence digest" / "judge-input digest" (D6, C-1) — not defined.
- "canonical resolved model identities" resolution algorithm — F2 shows selector but not full resolution; `identity_override` (F10) is "exact identity corrections, provider-scoped, with expiry" but not how it composes with `collapse`.
- "gateway aliases the taxonomy declares" — F10: `collapse` handles "DECLARED thinking/effort suffixes and declared effort-lane suffixes (no gateway-prefix normalization seen)". C-1 assumes taxonomy declares gateway aliases; it does not.
- "classify_id" family/class semantics — F10 returns `(class, Option<family>, Option<revision>)` but "class" and family list are undocumented.
- "delegated producer" (C-2) — undefined.
- "rule id and version" (C-1) — undefined.
- "definition digest" (OD-2, C-3) — ADR:79 says workflow file hashed at `definition.rs:227`; should be explicit.
**Change:** Add a "Definitions" section to ADR with precise specs for every term above, or reference the exact source files+lines that define them.

### 5. major — C-1 identity rule — Taxonomy gap on gateway prefixes
C-1: "normalize only gateway aliases the taxonomy declares" — but F10 confirms taxonomy does NOT normalize gateway prefixes. Upstream v1 does (O8:63). Either taxonomy must be extended, or the rule must say "gateway prefixes are compared as-is after suffix collapse".
**Change:** Explicitly state: gateway prefix is part of the logical model id unless a provider-specific alias table is added to taxonomy; for now, `openrouter/anthropic/claude-sonnet-5-5` ≠ `anthropic/claude-sonnet-5-5`.

### 6. major — C-2 — "warn up front" unspecified
"the run should warn up front" when `--model` forces `independent:false` — no location (CLI? log? settle entry?).
**Change:** Specify: emit a structured warning in the `adw.phase.settle` entry and to stderr at Review phase start.

### 7. major — C-3 — Producer-writable constraint new, not in ADR
"persona and recipe files... must not be producer-writable at run time: load them from the extension or operator layer, or from the project only under OD-2's operator-approved digest" — ADR:79 says "The agent running a phase can write project files". This constraint must be enforced by the loader, not prose.
**Change:** Add to D7: "Persona/recipe files are loaded from the extension or operator layer; project-layer files are accepted only when the workflow definition digest matches an operator-approved digest (OD-2)."

### 8. major — C-5 gate-first on Review — Behavior change not in ADR
F4: Review phases "return the first-word judge() immediately WITHOUT consulting the verification policy". C-5(d) requires "gate-first on Review" acceptance test. This is a behavior change (D1/D20) not reflected in ADR text.
**Change:** Update ADR D1/D20 to state gates are checked before judge verdict for ALL phases including Review, and update Status in omp accordingly.

### 9. minor — Numbering collision (G4)
ADR uses Q1-Q4 (lines 78-84), VerificationIR Q1/Q2 (106-108), and external sheet Q1-Q11. OD-1..OD-6 map to sheet Q1,Q2,Q4,Q7,Q10,Q11. Council items are sheet Q3,Q5,Q6,Q8,Q9.
**Change:** In ADR, rename council items to C-1..C-5 with sheet mapping table once; remove "required by Q7" (line 173) → "required by OD-4".

### 10. minor — Dead code and provenance (F5, F9)
- `Verdict` struct dead code (F5) — should be removed or implemented.
- 2026-12-12 answers landed via unrelated PR #994 (F9) — record provenance in ADR.

### 11. minor — `@judge` name clash with OMP1 (F12)
OMP1's `judge` role means "calibrated decision model for typed answers, not acceptance". ADR D3/D4 should note this distinction to avoid confusion.

### 12. minor — Acceptance test 3 vs D3
Test 3: "With no `@judge` configured, the verdict carries `independent: false`." D3: unset `@judge` falls back to `@slow`, which MAY differ from producer. Test should say "when producer and judge resolve to same route, `independent:false`".

---

## OVERALL: NOT-READY
The ADR contains multiple factual errors vs current code (F1-F13), a direct contradiction between O2b and OD-3 on a core semantic, undefined terms required to implement C-1/C-5, and ledger drift in STATUS.md/TASKS.md. All blocking gaps are text-only fixes, but they must be applied before the record can be accepted.

### Adversarial critic (requested route `slow`)

REVIEWER: adversarial design critic

1. **Blocking — ADR:35 (D8) vs ADR:175 (OD-3) and C-2.** D8 says the producing route "is excluded from judging". OD-3 and C-2 let a same-route judge's Accept count. The draft's G1 reconciles O2b but not D8, so the accepted text would contradict itself. Change: state that OD-3 (later) governs, so D8 means "same route is never `independent`, and is rejected under `require_independent`". Fix acceptance test 3 the same way.

2. **Blocking — C-1 fails open on gateway aliases.** F10 found no gateway-prefix normalization in `collapse`. Under C-1, `openrouter/anthropic/claude-sonnet-5-5` and `anthropic/claude-sonnet-5-5` both resolve, differ, and yield `independent: true`. O2a (ADR:52) says different ids alone prove nothing. Change: `true` requires both sides to classify and their (class, family, revision) to differ regardless of provider. An undeclared gateway or multi-segment id is unknown. I cannot verify that a "served model id" exists anywhere in source.

3. **Blocking — C-1 depends on an undefined term.** `independent: true` needs the judge-input digest, but C-5 gates "context digest" as unspecified (ADR:91). A digest also shows what the input was, not that the transcript was absent. Change: per O2c (ADR:54), nothing records `true` until the digest is defined and acceptance test 2 exists. Until then record `None` with reason `not-computed`.

4. **Major — unknown independence passes silently.** The draft treats unknown as not-independent only under `require_independent`. Everything is `None` today (F3). Change: unknown behaves as `false` everywhere, always carries a reason, and is never displayed as independent. Pin the taxonomy version, because `identity_override` expires (F10) and old verdicts would otherwise be recomputed differently.

5. **Major — C-3 guards only personas.** The producer can write project files (sheet:79), and OMP1 let a project file replace the reviewer (F12). Criteria, required gates, `require_independent`, gate scripts and possibly the `@judge` selector or taxonomy overrides are also editable; I cannot verify whether the last two are project-settable. Change: bind everything that defines or weakens judging to the digest captured before the producer runs. Keep OD-2's approval store outside project-writable paths, or the producer can self-approve. Record the digest in `settle`.

6. **Major — ADR:23 and C-5(a): the tool allowlist does not deliver D2.** The judge "can read the workspace", so the producer can leave notes or a transcript dump there, which defeats fresh context. It "can run the declared checks", which executes producer-written code under judge authority. Change: only the host or EnvD gate runs checks (S4) and the judge reads results. Treat workspace content as untrusted data and record this as a known limit.

7. **Major — C-5(c) gives the Advisor a veto.** D1 (ADR:21) lets a `blocker` note raise `NeedsHuman`. Mapping every `NeedsHuman` to rejection contradicts "never accepts, rejects or blocks". Change: only a judge's `NeedsHuman` becomes a rejection. An advisor `blocker` is recorded only, until the run state exists.

8. **Major — C-5(b): migration is not closed.** OD-2 approval is unenforced (ADR:49). Once enforced, every existing `accept_on_claim = true` workflow without an approved digest starts rejecting. Change: keep the migration item, scoped to OD-2 and `require_independent`.

9. **Major — F4 is filed as non-blocking.** Review phases skip the verification policy, so D1 and acceptance test 1 are false in code, and the doc comment says otherwise. Change: make it a named item in the Implementation gate and in Status in omp.

10. **Major — provenance (G6, F9, ADR:171).**
    - The 2026-12-12 answers are labelled both "Answered (owner)" and "PROVISIONAL" (ADR:63), and arrived through an unrelated PR. G1 depends on them. Change: state their standing.
    - The binding question sheet lives in `/private/tmp`. Change: commit it.
    - The OD-4 record must name each reviewer's model. Under O3b (ADR:58), a pass by the drafter's own model is not labelled independent. I cannot verify my own route relative to the drafter's.

11. **Minor — C-2 and C-4.**
    - C-2: derive the reason from compared routes, not from the flag's presence. Fail at plan time when `require_independent` meets a shared route.
    - C-4: the `green-loop` cache is rebuildable local state (ADR:100), so it must always be `Inconclusive`. Reported results shown to the judge must be labelled unestablished.

The draft's supersession of O2b by OD-3, and its removal of the sheet's exact-string fallback, are correct.

OVERALL: READY-TO-ACCEPT-AFTER-FIXES — the ADR is not ready at 3f490154ea, but every blocker is fixable in text (findings 1–3 plus the draft's G1–G6), provided acceptance is explicitly "decision accepted, implementation gated".

### Implementation readiness (requested route `slow`)

REVIEWER: implementation readiness

The draft's G2 citations match the ADR lines they name (ADR:12, 13, 23, 9/91, 83, 130 against F1–F4, F11, F12). I agree the ADR is not acceptable as it stands at 3f490154ea.

1. **Blocking — Implementation gate (G5, C-5).** The gate contradicts itself. C-5(d) adds tests for OD-2 and OD-3 and C-2 relies on `require_independent`, yet these need the acceptance TOML the gate forbids. C-1's `independent: true` needs the judge-input digest, which is the gated D6 context digest. **Change:** write an allow-list.
   - Slice A: Review phases consult the verification policy (F4, :990-993), fix the doc comment at :981-982, and add acceptance test 1.
   - Slice B: compute `independent` as false or unknown only; `true` is not emitted until the context digest is defined.
   - Everything else waits for the doc-only review; say whether `require_independent` is exempt.

2. **Blocking — C-1.** The first slice cannot be written yet.
   - F10 found no gateway-alias normalization, so `openrouter/anthropic/x` against `anthropic/x` would compare as different. O2a forbids that ("different ids alone do not prove", ADR:52).
   - The comparison key is not fixed: C-1 compares `collapse` output but tests resolution with `classify_id`.
   - `Option<bool>` (F3) has no reason, rule-id, family or provider fields, and `None` already means "not computed".
   - **Change:** fix the key as (class, family, revision). A route with no declared alias entry is unknown. Specify the journal fields and a tri-state that separates legacy `None` from unknown. Name where the "served id" and snapshot aliases come from, or drop them.

3. **Blocking — OD-2 note contradicts O1-B.** The draft says OD-2 "never waives a failed gate". O1-B says it must not waive mandatory verification or security gates (ADR:49). In F4, a non-Pass, non-Fail policy result plus `accept_on_claim` accepts, so a mandatory gate that never ran is waived. The operator-approval store is also undefined, and it must sit outside the project because the producer can write project files (sheet:79). **Change:** restate O1-B verbatim, add "mandatory gate not Pass ⇒ no claim-accept" to the tests, and gate OD-2 code on a specified approval store.

4. **Blocking — G6 and O3b.** The recorded pass must name the revision reviewed (3f490154ea, not the fixed text). It must not be labelled independent if reviewer and drafter are the same model (ADR:58). **Change:** record each reviewer's model identity, mark "fresh-context: yes; independent: only if the model differs", and re-run or diff-review the fixed text.

5. **Major — C-5(c) contradicts D1.** D1 lets an Advisor `blocker` raise `NeedsHuman` but says the Advisor never rejects (ADR:21). Settling every `NeedsHuman` as a rejection makes the Advisor reject. **Change:** an Advisor-raised `NeedsHuman` is recorded only; a judge-raised one settles as a rejection, and the text must say whether that is terminal or retried.

6. **Major — C-5(a) against D2.** D2 has the judge "run the declared checks" (ADR:23). That is process execution, which a read-only allowlist cannot grant. **Change:** the host runs the gates (S4 confinement) and the judge receives their output; enumerate the allowlist.

7. **Major — C-3.** OD-2's digest covers only the workflow TOML (`definition.rs:227`, sheet:79), so "under OD-2's digest" does not cover persona files. This also extends an owner trust rule to a new object. **Change:** define a recipe closure digest, or restrict loading to the extension or operator layer until the owner extends OD-2.

8. **Major — acceptance tests (ADR:116, 118, 119).** Treat these as blocking text fixes, not the non-blocking note the draft gives test 3.
   - Test 3 contradicts D3 and F1.
   - Test 5 needs the gated context digest.
   - Test 6 names an `Unverified` state and a verified-input dependency; the shipped behaviour is rejection (ADR:48, sheet:78).

9. **Minor — G1.** OD-3 governing as the later answer is correct. State that it also supersedes O2b's "keep the current rejection" clause. Label "unknown ⇒ not independent under `require_independent`" as derived from O2a and O2b.

10. **Minor — G2 additions.**
    - ADR:83 is dated evidence; annotate it rather than rewrite it.
    - ADR:13's sentence about the `judge` function is unverified; only its conclusion is refuted by F4.
    - ADR:14 points to "Open questions" for evidence that sits at ADR:76-87.
    - ADR:125-128 already contradicts ADR:12.
    - The sheet's ADR line numbers are stale (it cites `ADR:91,93` for 106 and 108), so do not import them.

11. **Minor — C-4.**
    - The mapping table drops `CheckObservation` (F13).
    - A change to Q2 needs an owner decision, not just "its own recorded decision" (ADR:108).
    - Owner Q1 names `green-loop` as an adapter (ADR:106), so say that slice 5's optionality defers it rather than removes it.

12. **Minor — C-2.** "Should warn" is untestable. **Change:** fail at preflight when `--model` is set and any phase has `require_independent`.

OVERALL: READY-TO-ACCEPT-AFTER-FIXES — the decision content is sound and no draft item overturns an owner answer outright, but the text at 3f490154ea needs findings 1–4 fixed before I could tell what to build first.

### Multi-viewpoint (six viewpoints) (requested route `@free`)

REVIEWER: multi-viewpoint council review for ADR 0053 acceptance

### 1. FACTS
- **Known**: ADR 0053 is `proposed` (reverted by owner 2026-12-14 per OD-1 until EGM readiness review). Five council items (C-1..C-5) are open; owner decisions OD-1..OD-6 and O1-O3, VerificationIR Q1/Q2 are binding. OD-4 requires a recorded fresh-context pass with provenance before any ADR containing owner questions (this one has O1-O3) can be accepted. The drafter's verdict identifies six blocking gaps (G1-G6), with G6 being OD-4's direct applicability. Source facts F1-F15 confirm multiple ADR assertions are stale or incorrect (G2), STATUS.md/TASKS.md contradict the record (G3), and numbering collisions exist (G4).
- **Unknown**: Whether the two ADR 0040 Step 2 tests (F11) actually pass on the remote runner (OD-6 prerequisite). Whether the uncommitted AGENTS.md edit (F7) will be committed as-is. Whether `VerificationIR` slice 1 readiness review will reopen VerificationIR Q2.

### 2. RISKS
- **Blocking**: Accepting without recording this council's provenance (reviewer identity, source revision, findings, disposition) violates OD-4's explicit gate. The ADR would be accepted in procedural breach.
- **Major**: G2 factual errors (no judge role, Agent phases not claim-accepted, `independent` field exists, `/review` doesn't consume reviewer shape, 0040 tests exist) mislead implementers and future readers. G3 ledger drift (STATUS.md/TASKS.md showing answered items as OPEN) erodes trust in project metadata.
- **Minor**: Numbering collision (G4) between ADR-internal Q1-Q4 and external sheet Q1-Q11 causes ambiguity in cross-references. Dead `Verdict` struct (F5) and acceptance test 3 conflict with D3 (unset `@judge` falls back to `@slow`, which may differ from producer) are implementation traps.

### 3. BENEFITS
- Accepting with the drafter's fixes and council decisions C-1..C-5 resolves all technical ambiguities: identity rule (C-1), `--model` non-independence (C-2), original personas (C-3), VerificationIR slice plan (C-4), and a gated path for remaining unspecified items (C-5). OD-2/OD-3 refinements are captured. The ADR becomes a coherent, implementable specification with clear ownership of each open item.

### 4. INTUITION
The ADR is substantively ready—the technical decisions are sound and align with later owner answers—but procedurally blocked by OD-4. The council's work *is* the required fresh-context pass; accepting before recording its provenance in the ADR would make the acceptance itself non-compliant.

### 5. ALTERNATIVES
- **Accept now, record provenance in follow-up commit**: Violates OD-4's "required before acceptance" wording.
- **Split ADR**: Move C-1..C-5 to a follow-up ADR; accept 0053 with only D1-D8. Leaves identity rule, `--model`, personas, VerificationIR, and unspecified items unresolved in the accepted record—defeats the purpose of the readiness review.
- **Conditional acceptance with immediate amendment**: Accept "with conditions" contingent on a same-day docs commit adding council provenance. Still technically accepts before provenance exists.

### 6. PROCESS
Next step: **Council records its decisions C-1..C-5 in the ADR text** (adding a "Council decisions 2026-12-14" section with provenance: reviewer identity, source revision 3f490154ea, findings per this review, disposition). Owner then applies the AGENTS.md edit (F7), verifies ADR 0040 tests pass remotely (OD-6), and flips status to `accepted`. Owner of next step: **EGM council (this body) to produce the provenance record; owner to gate final status change**.

---

### NUMBERED FINDINGS

1. **blocking**, ADR lines 169-178 (OD-1..OD-6) & G6: OD-4 requires fresh-context pass provenance recorded *before* acceptance of ADRs with owner questions. This council review satisfies the pass but its provenance is not yet in the ADR. **Change**: Add a "Council decisions 2026-12-14" section recording C-1..C-5 with reviewer identity, source revision 3f490154ea, findings (this review), and disposition.

2. **blocking**, ADR lines 12, 13, 23, 83, 91, 130 (G2): Multiple assertions contradict verified source facts (F1-F3, F11, F12). **Change**: Correct: line 12→catalog has `judge` role (F1); line 13→Agent phases are *not* accepted on claim (F4); line 23→`independent` field exists (F3); line 83→0040 tests exist (F11); line 9/91→`/review` does not consume reviewer result (F12); line 130→producing phases rejected by default per O1 ratified (F4).

3. **major**, STATUS.md:80, TASKS.md:260-266 (G3): Ledger lists answered items (O1-O3, identity rule, independent:false Accept, `--model`, personas, AGENTS.md rule) as OPEN and "acceptance is owner-only" (superseded by OD-1 ruling). **Change**: Update STATUS.md notes column and TASKS.md to reflect OD-1..OD-6 and council items C-1..C-5 as the current open set.

4. **major**, ADR lines 173, 180 (G4): Numbering collision between external sheet Q3/Q5/Q6/Q8/Q9 and ADR-internal Q1-Q4 / VerificationIR Q1/Q2. **Change**: Add a mapping table once; refer to council decisions as C-1..C-5 and owner decisions as OD-1..OD-6 throughout.

5. **minor**, ADR line 91, acceptance test 3 (G5, F1/F2/F3): "Not yet specified" ends with "not implementation-ready"; test 3 (`independent: false` with no `@judge`) conflicts with D3 (unset `@judge` falls back to `@slow`, which may differ from producer). **Change**: Update test 3 to "With `@judge` resolving to same route as producer, verdict carries `independent: false`". Add Implementation gate: "Council decisions C-1..C-5 recorded; fresh-context provenance recorded; AGENTS.md edit committed; ADR 0040 tests verified".

6. **minor**, ADR lines 959-973 (F5), line 106 (VerificationIR Q1), F12: Dead `Verdict` struct in production.rs; VerificationIR sits beneath driver types; `@judge` name clashes with OMP1's calibrated decision model role. **Change**: Note dead code in Status in omp; add non-goal note that `@judge` is for acceptance verdicts, not calibrated decisions; align `Verdict` wire form with ADR 0082 / `crates/tools/src/review.rs` to allow probability+confidence.

---

OVERALL: NOT-READY — OD-4 requires the fresh-context review provenance to be recorded in the ADR before status change to `accepted`; this council's decisions (C-1..C-5) and their provenance must be added to the ADR text first, then the owner may accept.

## Appendix C: facts given to the reviewers

The drafter verified each fact at `3f490154ea`.

- F1 Catalog has a `judge` role: crates/catalog/src/selection.rs:177 lists "advisor","judge"; :465 maps judge to the slow selection; test :1228-1243 'unset judge role falls back to the slow selection'.
- F2 crates/driver/src/adw/production.rs:341-353 model_phase_selector_for: a Review phase uses "@judge" unless an explicit --model was given (model_override); explicit --model stays authoritative for every phase.
- F3 An `independent: Option<bool>` field exists: crates/journal/src/runlog.rs:174-177 and crates/driver/src/adw/mod.rs:46-48. Every construction site sets None (production.rs:449-1385, mod.rs:684-1498); nothing sets Some.
- F4 production.rs:735-757: Prompt (producing) phases settle via judge_with_verification. :983-1062: for Review phases it returns the first-word judge() immediately (:990-993) WITHOUT consulting the verification policy; for other phases: policy Pass accepts, Fail rejects; else accept_on_claim accepts with independent None; else reject with 'Unverified phases are rejected by default (ADR 0053 O1)'. The doc comment at :981-982 claims Review 'also consults verification evidence if present'; the code does not.
- F5 production.rs:962-973 '#[allow(dead_code)] struct Verdict { decision, feedback, independent: bool }' is unused. VerdictDecision has a NeedsHuman variant (:959). crates/driver/src/adw/reconcile.rs:118 has an unrelated EffectSettlement::NeedsHuman.
- F6 docs/adr/STATUS.md:80 (row for 0053) claims 'Re-verified 2026-11-22: ... Verdict struct with independent field persisted in journal settle entries', and its notes column still lists O1-O3 follow-ups (accept_on_claim authority, identity rule, independent:false Accept, --model, persona vendoring, AGENTS.md rule) as open.
- F7 AGENTS.md:850-852 at 3f490154ea and at omp2 32fbe1ee84 still reads '(for example the Elephant-Goldfish Model, when installed)'. The owner's main checkout has an uncommitted AGENTS.md edit.
- F8 omp2 docs/adr/TASKS.md (32fbe1ee84):43: 'Owner ruling 2026-12-14: the council (EGM) also decides owner-gated items ... [the sentence that council authority did not override an owner-acceptance gate] is superseded'. :260-266 still list 0053 O1/O2/O3 as OPEN and say 'acceptance is owner-only'.
- F9 ADR lines 49, 52-54, 57-59, 61-70 (the 2026-12-12 answers and 'Provisional answers') entered the repo in commit dbd9264b6a, a squash of PR #994 titled 'fix(auth): disable an account only on a terminal refresh answer (ADR 0078 S3)'.
- F10 crates/catalog/src/taxonomy.rs:601 identity_override (exact identity corrections, provider-scoped, with expiry); :665-675 collapse(provider, model) collapses DECLARED thinking/effort suffixes and declared effort-lane suffixes (no gateway-prefix normalization seen in the lines read); :818 classify_id -> (class, Option<family>, Option<revision>), Err on equally ranked cross-family matches.
- F11 The two ADR 0040 Step 2 tests exist: crates/agent/tests/jobs.rs:2793 execution_no_node_no_start_on_restart and :2814 execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start. ADR 0053 line 83 still says they do not exist. Whether they pass was not checked.
- F12 docs/research/adr0053-o8-omp-v1-research.md:60: OMP1's /review does not consume the reviewer result shape (only UI rows use it) - ADR line 91 says it does, and ADR line 9 says the reviewer returns that shape; the bundled reviewer does not set `structured`, so the shape is not guaranteed. :61: OMP1 lets a project .omp/agents/*.md replace the reviewer, a producer-writable path to the judge. :62: read-only is enforced as a tool allowlist. :64: OMP1's `judge` role means a calibrated decision model for typed answers, not acceptance (name clash).
- F13 docs/research/adr0053-verification-ir-comparison.md:92-98: five slices: (1) doc-only field list, mapping table from CiStatus/CheckState/CheckObservation, admission rule; (2) type + forge::Check adapter; (3) omp-ci adapter; (4) judge input wiring; (5) green-loop only if wanted.
- F14 The external question sheet's sha256 matches the ADR's pin. Its header says 'Nothing here is decided'. Sheet numbering: Q1=OD-1, Q2=OD-2, Q4=OD-3, Q7=OD-4, Q10=OD-5, Q11=OD-6; Q3, Q5, Q6, Q8, Q9 are open for the council.
- F15 .claude/skills/NOTICE and .claude/skills/EGM-PROVENANCE.md exist. crates/tools/src/review.rs exists. ADR 0082 (ReviewIR) is proposed.
