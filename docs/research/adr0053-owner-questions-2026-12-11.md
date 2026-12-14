# ADR 0053 open owner questions, scoped for decision

Prepared read-only for `Main`. Nothing here is decided. Line numbers are the working tree of `/Users/enverfrancisco/repositories/oh-my-pi` at `26fca7a538` (2026-12-11), which has uncommitted edits in `docs/adr/TASKS.md`, `docs/adr/STATUS.md` and `AGENTS.md`. I read, grepped and compared; I ran no build or test.

Paths: `ADR` = `docs/adr/0053-independent-verdicts.md`; `TASKS` = `docs/adr/TASKS.md`; `O8` = `docs/research/adr0053-o8-omp-v1-research.md`; `VIR` = `docs/research/adr0053-verification-ir-comparison.md`; `CLOSEOUT` = `docs/research/adr-partials-closeout-plan.md`.

## Decision table

Decider rule applied (from `Main`): **OWNER** only for (a) accepting ADR 0053 itself, an owner-acceptance gate that council authority does not override (`TASKS:43-46`), or (b) a trust/authority policy: who may let work pass without an independent check. Technical definitions are **EGM**.

| # | Question | Decider | Recommended option |
|---|---|---|---|
| Q1 | Accept ADR 0053 itself (`proposed` -> `accepted`) | OWNER (a) | B: stay `proposed` until the readiness gaps (Q8, Q9) are settled and re-reviewed |
| Q2 | Who may declare `accept_on_claim` (O1 residual, D16 / 0053-G5) | OWNER (b) | C: project file may declare it, honored only for a definition digest the operator approved; fallback B (operator layer only) |
| Q3 | Identity rule for "different" (O2 residual 1) | EGM | R2: compare the logical model after suffix and gateway-prefix collapse; record family and provider differences as separate facts |
| Q4 | Does an `independent: false` Accept count as accepted (O2 residual 2) | OWNER (b) | 2: counts, recorded, with an optional per-phase `require_independent` that turns it into a rejection |
| Q5 | May an explicit `--model` run claim independence (O2 residual 3) | EGM | 1: keep `--model` authoritative; compute the flag by the Q3 rule and record `false` with a reason instead of silently leaving it unset |
| Q6 | May the D7 review recipe vendor EGM persona text (O3 residual 1) | EGM | 2: author OMP's own code-acceptance personas; keep EGM a development aid |
| Q7 | Does the AGENTS.md "when installed" rule become required evidence before an ADR is accepted (O3 residual 2) | OWNER (b) | 2: required, scoped to ADRs that contain owner questions, with the existing stop-and-ask fallback |
| Q8 | `VerificationIR` field list, wire form, mapping table, admission rule, slices (D16) | EGM | Follow the five-slice order in `VIR:92-98`, first slice doc-only |
| Q9 | The rest of ADR `Not yet specified` (`Verdict` wire form, `NeedsHuman` run state, acceptance TOML, read-only mechanism, context digest, migration, tests) | EGM | Settle by one readiness re-review before code; owner input only via Q2 and Q4 |
| Q10 | ACP Q18: may extension data replace the operator-controlled table for launch arguments | OWNER (b) | C: defer until the five prerequisites in `TASKS:255` exist |
| Q11 | ADR 0040 D1: accept Gaps 1, 3, 4 | OWNER (acceptance gate, see note) | B: EGM first confirms the two named tests pass on the remote runner, then the owner accepts |

Decider justifications, one line each:

- **Q1 OWNER.** The ADR says acceptance "is the owner's alone" (`ADR:45`, `TASKS:260`); council authority does not override an explicit owner gate (`TASKS:43-46`).
- **Q2 OWNER.** It decides whether the agent or a project author can let a phase pass with no check at all: a trust/authority policy.
- **Q3 EGM.** The owner already fixed the meaning on 2026-12-10 ("a different model; a different provider is better and recorded, not required", `ADR:51`); choosing the function that decides "same model" is a technical definition.
- **Q4 OWNER.** It decides whether work may pass although no independent check happened: a trust/authority policy.
- **Q5 EGM.** Whether a run is independent is a computed fact once Q3 is set; what happens to an `independent: false` Accept is Q4.
- **Q6 EGM.** No authority or trust effect; a licensing and maintenance choice (Apache-2.0, NOTICE file, `O8:101`). If the owner wants licence sign-off, say so.
- **Q7 OWNER.** It decides whether an ADR may be accepted without an independent fresh-context check: a trust/authority policy over the acceptance gate.
- **Q8 EGM.** Technical type design. Exception: if the admission rule would let a provider-reported result count toward a required PASS, that reopens the owner's VerificationIR Q2 answer (`ADR:93`) and becomes OWNER.
- **Q9 EGM.** Technical definitions. Only `accept_on_claim` authority (Q2) and the `NeedsHuman` policy (Q4) need the owner.
- **Q10 OWNER.** It decides who may supply the arguments that launch a delegated agent, which bounds its sandbox: a trust/authority policy. The council's answer is not an owner decision (`docs/design/acp-extension-profiles.md:824`).
- **Q11 OWNER.** It is an explicit owner acceptance ("Does the owner accept Gaps 1, 3 and 4?", `0040:2177`). Strictly this is rule (a)'s principle applied to ADR 0040, not to 0053; reclassify if you read rule (a) literally.

## Already answered: drop these

| Question | Answer | Source |
|---|---|---|
| O1: unverified-by-default or claim-acceptance by default | Ratified unverified-by-default as shipped, 2026-12-10 | `ADR:48`, `TASKS:260` |
| O2 base: is a different model on the same provider independent | Accept as written: independent means a different model; a different provider is better and recorded, not required | `ADR:51`, `TASKS:260` |
| O3 base: EGM as a dependency | Accept as written: EGM is a development aid; core and runtime never depend on it | `ADR:54`, `TASKS:260` |
| VerificationIR Q1: above, beneath or replacing the driver types | Beneath the driver types (option B) | `ADR:91`, `TASKS:260` |
| VerificationIR Q2: may a provider-reported result count toward a required PASS | No; a change needs a defined admission path first | `ADR:93`, `TASKS:260` |
| Four decisions, Q1 (`agent_settled` revision) | Done: `AgentSettledEvent::REV` is 2, owner decision 2026-11-16 | `TASKS:199` |
| Four decisions, Q2 (`omp-exec-ssh` closure measure) | Owner decided the count convention (root crate not counted) and kept the landed Phase 1 set, 2026-12-10 | `docs/adr/0049-tiered-integration-architecture.md:270-272`, `TASKS:163` |

The closeout plan's gap ids disagree with the ADR on one point. `CLOSEOUT:329` defines 0053-G5 as "`Verdict` wire form, `NeedsHuman`, acceptance TOML unspecified", and the ADR and TASKS attribute "who may declare `accept_on_claim`" to G5 (`ADR:49`, `TASKS:246`, `TASKS:261`). Q2 fits only as part of the acceptance TOML. Fix the id when the record is next edited.

## The "four decisions" and the reviewer finding

The four are the 2026-11-12 owner decisions put to three fresh-context EGM reviewers (`ADR:63`):

| Label | Subject | Where the question lives | State |
|---|---|---|---|
| Q1 | `agent_settled` hook revision | `ADR:65`, `TASKS:253` | Answered, drop (above) |
| Q2 | `omp-exec-ssh` closure measure | `ADR:66`, `TASKS:254` | Answered, drop (above) |
| Q3 | ACP Q18 | `ADR:67`, `TASKS:255` | **Open: Q10 below** |
| Q4 | ADR 0040 gaps 1, 3, 4 | `ADR:68`, `TASKS:258` | **Open: Q11 below** |

The reviewer finding is one line, `ADR:69`: "The comprehension reviewer found Q2, Q3 and Q4 not decidable from the text alone." `TASKS:266` records it as an open item: "the question text for the four decisions above was judged not decidable from its own text for three of them (reviewer finding); rewrite with definitions before asking the owner again." The reviewer is the EGM comprehension persona (a naive reader with no institutional knowledge, agent `egm-comprehension`). I found no standalone report from it; the two lines above are the whole record. `ADR:72` adds a limit: the first two reviewers read their persona files partially and their file:line claims were spot-checked, not all verified. So of the three reviewer-flagged questions, Q2 is now answered, and Q3 and Q4 are rewritten below as Q10 and Q11.

---

## Shared terms

- **ADW**: the workflow runner behind `omp adw run`. It runs a workflow, a graph of phases, and decides after each phase whether it is accepted.
- **Phase**: one step of a workflow. Kinds that matter here: a model phase that produces work (`Prompt` in a workflow file, `Agent` in the ADR; the *producer*), a `Code` phase (a command whose exit status decides the outcome), and a `Review` phase (a model turn that judges another phase's output).
- **Producer / judge**: the model route that did a phase's work, and the model route that reviews it.
- **Route**: the resolved provider plus model id a turn runs on, after role selectors such as `@judge` are resolved.
- **`@judge`, `@slow`**: role selectors in the model catalog. An unset `@judge` falls back to `@slow` (`crates/catalog/src/selection.rs:465`; test at `:1228-1243`).
- **Gate**: a required deterministic check (tests, lints, CI). A failed required gate rejects a phase; no model can overrule it (`ADR:19`).
- **Verdict**: the judge's structured answer: `Accept`, `Reject(feedback)` or `NeedsHuman` (`ADR:20`, `ADR:27`).
- **`independent`**: a recorded boolean saying whether the judge's route differs from the producer's (`ADR:25`). Field exists at `crates/journal/src/runlog.rs:174-177` and `crates/driver/src/adw/mod.rs:46-48`. Every judge path currently sets it to `None` (`crates/driver/src/adw/production.rs:995,1008,1025,1041,1053`); nothing sets it `Some`.
- **`accept_on_claim`**: a per-phase flag in the workflow file (`crates/driver/src/adw/definition.rs:37-40`, default `false`). When true, a producing phase is accepted because its model said it finished, with no verification evidence. Today's rule (`production.rs:1033-1054`): a passing gate accepts; a failing gate rejects even with the flag; otherwise a phase without the flag is rejected as unverified (not yet a distinct `Unverified` state, `O8:25`).
- **Workflow definition**: `<project>/.omp/workflows/<name>.toml`, loaded by `definition.rs:216` (it reads only the project path) and hashed at `:227`. The agent running a phase can write project files (`O8:27`).

---

## Q1. Accept ADR 0053 itself

**Decider: OWNER.** Acceptance is the owner's alone (`ADR:45`); council authority does not override it (`TASKS:43-46`).

**Terms.** *Proposed*: the record is a design, not authority to build; *accepted*: the owner has adopted it. *Readiness review*: a fresh-context reviewer checks that a record has no undefined terms before code (`ADR:70`). Status of the code: partially implemented (`ADR:108`); `@judge` selection, the Advisor and the first-word Review exist, while `Verdict`, acceptance criteria and independence are not built.

**Options.**
- A. Accept now. Cost: the owner adopts a record that its own text calls "not implementation-ready" (`ADR:76`, `TASKS:265`); D4 and D5 cannot be built because `Verdict` and the acceptance TOML are undefined.
- B. Stay `proposed`; settle Q8 and Q9, rerun the readiness review, then ask. Cost: delay only; the shipped behavior is unaffected.
- C. Accept D1-D3 and D8 now (roles, independence, `@judge`, no self-judging) and leave D4-D7 and VerificationIR proposed. Cost: splits one record into two statuses; the ADR has no mechanism for that today.

**Recommended: B.** The two stated preconditions are unmet (`ADR:76`, `ADR:95`), and no code is blocked by waiting.

---

## Q2. Who may declare `accept_on_claim`

**Decider: OWNER.** It sets who can let a phase pass with no check (rule b).

**Terms.** `accept_on_claim`, workflow definition, producer, gate: see Shared terms. *Operator*: the person who runs OMP and owns its user-level configuration. *Operator layer*: configuration the operator owns and the agent cannot write (user config or a command-line flag), as opposed to the *project layer* (files inside the repository, which the producer can edit). *Digest approval*: the operator approves a file by its hash, and any change to the file voids the approval.

**Facts.** The flag is read only from the project file (`definition.rs:216-229`). The ADR wants opt-out to be an explicit choice by the workflow author (`ADR:29`, `ADR:41`). Not checked anywhere: whether the definition is frozen before the first phase runs (`O8:27`). `O8:61` cites a precedent in upstream OMP v1: a project's model-grant rules may only narrow what the operator allows. A claim-accepted phase records `verdict: accept` with `independent: None` (`production.rs:1037-1042`), the same as a judged accept except for the missing flag.

**Options.**
- A. Status quo: whoever can write the project workflow file. Cost: none. Consequence: the agent being judged can edit the rule that excuses it, if it edits before the definition is read.
- B. Operator layer only: `accept_on_claim = true` is honored only from the operator layer; a project file can only set `false`. Cost: medium. A new operator-layer source for workflow settings (the loader has none), plus a defined merge rule. A project that wants claim-acceptance needs operator setup.
- C. Project may declare, operator approves by digest: the flag is honored only if the operator has approved that definition's digest; otherwise it is treated as `false`. Cost: medium. An approved-digest store and one approval prompt; the digest already exists (`definition.rs:227`), and digest approval is the pattern the ACP work uses (`docs/design/acp-extension-profiles.md:951`). Keeps workflows authored in the repo.
- D. Remove the flag: a phase with no check must be a `Code` phase with a gate. Cost: breaks `ADR:41` ("cheap phases stay claim-accepted by explicit choice") and needs the migration `ADR:76` lists. Strongest, least flexible.

**Recommended: C**, fallback B if an approval store is too costly. It closes agent self-edit while keeping D5's "explicit choice". Whatever is chosen, EGM should also (1) read the definition once at run start and record its digest, and (2) mark a claim-accepted settle entry so provenance (D6, `ADR:31`) can tell it from a judged accept. Neither needs the owner.

**Sources.** `ADR:29,41,49`; `TASKS:246,261`; `O8:27,43,61,109`; `CLOSEOUT:124,329`; `definition.rs:37-40,209-229`; `production.rs:1033-1054`.

---

## Q3. The identity rule for "different"

**Decider: EGM.** The owner fixed the semantics (`ADR:51`); this chooses the equivalence function.

**Terms.** *Logical model*: the model a user would name, after removing aliasing noise. *Suffix collapse*: treating `model` and `model:high` or `model-low-fast` (thinking-effort or service-tier suffixes) as one logical model. *Gateway prefix*: a routing prefix such as `openrouter/` in front of a vendor model id. *Family*: the product line (for example all Sonnet revisions). *Provider*: the service that serves the route.

Illustration (assumed ids): producer `anthropic/claude-sonnet-5-5`; candidate judges `openrouter/anthropic/claude-sonnet-5-5` (same model via a gateway), `anthropic/claude-sonnet-5-5:high` (same model, effort suffix), `anthropic/claude-sonnet-5` (same family, other revision), `anthropic/claude-opus-5-5` (same provider, other model), `google-antigravity/gemini-3.8-flash` (other provider).

**Facts.** omp2 already has the machinery: `Taxonomy::collapse(provider, model)` (`crates/catalog/src/taxonomy.rs:675`), `Taxonomy::classify_id` returning class, family and revision (`:818`), and `identity_override` (`:601`). Nothing compares producer and judge routes today. The research note said this was not checked (`O8:63`); I confirmed only that the functions exist, not that their suffix and prefix coverage matches this need. Upstream v1 compares class, family and revision after suffix and gateway-prefix collapse and treats a bare revision bump or snapshot alias as the same model (`O8:63,73`).

**Options (the rule that sets `independent: true`).**
- R1. Exact route-string inequality. Cost: trivial. Consequence: the gateway and effort-suffix cases above count as independent when they are the same model.
- R2. Different logical model after suffix and gateway-prefix collapse (via `collapse`). Cost: small. Wires the existing function. Counts the five illustrations as: same, same, different, different, different.
- R3. Different family (via `classify_id`). Cost: small, but stricter than the owner's "different model": `claude-sonnet-5` and `claude-sonnet-5-5` would not count. An unclassifiable id gives no family, so it cannot prove difference.
- R4. Different provider. Contradicts the owner's answer (provider is "recorded, not required", `ADR:51`).

**Recommended: R2** as the rule for `independent`, plus two recorded facts, "family differs" and "provider differs", and the rule name, so a stricter rule can be applied to old records later (`O8:74,81`). An id the taxonomy cannot collapse falls back to exact-string comparison. R4 is excluded.

---

## Q4. Does an `independent: false` Accept count?

**Decider: OWNER.** It sets whether work may pass without an independent check (rule b).

**Terms.** `independent: false`: the judge's route equals the producer's, or no different route is configured (`ADR:23`, `ADR:101`). *Accept counts*: the phase is settled as accepted and the workflow moves on. `NeedsHuman`: a verdict that stops the run for a person; it is *not defined as a run state* yet (`ADR:76`). *Gate-first*: required gates are checked first and cannot be overridden by any verdict (`ADR:19-20`).

**Facts.** The ADR text is silent on this (`O8:76`). Today `independent` is never set (Shared terms), so nothing yet depends on the answer. A user who configures one model for everything gets `@judge` resolved to `@slow` (`selection.rs:465`), and their reviews are `independent: false` whenever producer and judge resolve to the same route.

**Options.**
- 1. Counts, recorded only (the ADR as written; `O8:75`). Cost: none beyond computing the flag. Consequence: single-model setups keep working; same-model review can still pass work.
- 2. Counts by default; a phase may set `require_independent = true` and then an `independent: false` Accept is rejected (or becomes `NeedsHuman`). Cost: one TOML field and one branch in the decision (`O8:81`). Consequence: authors opt in per phase for the work that matters.
- 3. Never counts: every `independent: false` Accept becomes a rejection or `NeedsHuman`. Cost: small code, large behavior change. Consequence: single-model setups can never pass a `Review` phase; the `NeedsHuman` variant also needs the undefined run state (Q9).

**Recommended: 2.** It records the truth, keeps single-model setups working, and lets the workflow author require independence where it matters. Note that option 2's choice between "rejection" and `NeedsHuman` for the opted-in case should use rejection until `NeedsHuman` is specified.

---

## Q5. May an explicit `--model` run claim independence?

**Decider: EGM.** Independence is computed from Q3; the pass/fail consequence is Q4.

**Terms.** *Explicit `--model`*: the operator passes `omp adw run --model <id>`; the ADW host then uses that route for every model phase, including `Review` (`crates/driver/src/adw/production.rs:341-353`; tests at `:1686-1689`). *Claim independence*: record `independent: true`.

**Facts.** Without `--model` a `Review` phase runs on `@judge` (`production.rs:349-351`). With it, judge and producer are the same route, so under any rule in Q3 the flag is `false`. Today it is not `false` but unset, which is the "silent" part (`ADR:52`). `TASKS:246` records "explicit operator model wins" as existing behavior.

**Options.**
- 1. Keep `--model` authoritative for every phase; compute the flag by Q3 and record `independent: false` with reason `explicit-model`. Cost: small. No claim is possible, and no longer silent.
- 2. `--model` applies to producing phases only; `Review` still uses `@judge`, so such a run can be independent. Cost: small code, but it changes the operator override that the tests and `TASKS:246` pin.
- 3. Add a separate `--judge-model` so `--model` stays total and independence is claimed only when the judge route is set apart. Cost: a new flag and docs.

**Recommended: 1.** It keeps the pinned override semantics and fixes the silence. Option 3 is a later additive step if operators ask for it.

---

## Q6. May the D7 recipe vendor EGM persona text?

**Decider: EGM.** Licensing and maintenance only (`O8:101`).

**Terms.** *EGM* (Elephant-Goldfish Model): a published review pattern (github.com/google/elephant-goldfish-model): one session holds context and drafts, fresh-context reviewers each apply one persona, a synthesizer merges the reports (`ADR:14`). *Persona text*: the prompt file defining one reviewer. *Vendor*: copy the text into OMP's tree. *D7 recipe*: OMP's own shipped review loop, delivered as a workflow extension, with personas as replaceable data (`ADR:33`).

**Facts.** EGM is Apache-2.0; seven skills, ten persona files and a NOTICE already sit under `.claude/` as development aids (`O8:87`). Its personas audit documents, not code or test evidence (`O8:93`), while D4's verdict needs criteria with evidence (`ADR:27`).

**Options.**
- 1. Vendor the text verbatim into the extension. Cost: NOTICE and provenance upkeep; the personas do not fit code acceptance.
- 2. Author OMP's own personas for code acceptance; EGM stays a development aid. Cost: write and maintain a few prompt files.
- 3. Take EGM's loop structure as inspiration, write fresh text. Cost: as option 2, with a documentation line.

**Recommended: 2** (option 3 is equivalent in effect). It also matches the owner's O3 answer that core and runtime never depend on EGM (`ADR:54`).

---

## Q7. Does the AGENTS.md "when installed" rule become required evidence before an ADR is accepted?

**Decider: OWNER.** It decides whether an ADR can be accepted without an independent fresh-context check (rule b).

**Terms.** *The rule*: the repository's working rule that owner questions get two recorded passes, a multi-viewpoint pass and a fresh-context pass. *When installed*: at HEAD the rule applies the passes only if the tools (the `six-thinking-hats` skill, EGM) are installed (`git show HEAD:AGENTS.md`, lines 850-852). *Required evidence before acceptance*: the ADR records both passes with provenance (who ran them, what they read, the verdict) before its status may become `accepted`.

**Facts.** The working tree already differs from HEAD: `AGENTS.md:878-889` now says "Both passes are required. If no fresh-context reviewer is available, stop and ask the owner; never skip the pass", and the words "when installed" are gone. That edit is uncommitted and I do not know who made it. It governs how an owner question is answered; it does not by itself say an ADR cannot be accepted without the record. The ADR's own evidence section (`ADR:61-72`) argues for it: the author's recommendation was revised in all four reviewed decisions.

**Options.**
- 1. Leave it optional (the HEAD wording). Cost: none; reviews can be skipped silently.
- 2. Required for ADRs that contain owner questions, with the existing stop-and-ask fallback; the ADR carries the provenance record. Cost: a review per such ADR (tokens and time); an unavailable reviewer blocks acceptance until the owner decides.
- 3. Required for every ADR. Cost: highest; includes ADRs with no owner question.

**Recommended: 2.** It matches the uncommitted AGENTS.md wording, applies only where there is something to decide, and cannot be skipped without the owner knowing. If the owner agrees, commit or ratify the AGENTS.md edit and add one line to the ADR acceptance checklist.

---

## Q8. VerificationIR: field list, wire form, mapping table, admission rule, slices

**Decider: EGM.** The owner decided where the type sits (beneath the driver types) and that reported results do not count toward PASS (`ADR:91,93`). Everything left is design.

**Terms.** *VerificationIR*: the provider-neutral shape of a *reported* check result, sitting beneath the established driver types. *Reported* vs *established*: reported means a CI or forge service said so; established means OMP's own driver verified source, scope and bytes. The sources to unify: `omp-ci` (`Pipeline`, `Job`, `CiStatus`), `forge::Check` (`CheckState`) and the `green-loop` cache (`ADR:83-85`). *Admission rule*: the step that maps a reported item to a driver `CheckObservation`, or to `Inconclusive` unless admitted (`ADR:91`). Driver types: `CheckOutcome`, `CheckDisposition`, `GateVerdict`, `EvidenceRecord`.

**Options.** Resolved by the comparison note (`VIR:92-98`): five slices, (1) doc-only field list, mapping table and admission rule; (2) type plus the `forge::Check` adapter; (3) the `omp-ci` adapter; (4) judge input wiring; (5) `green-loop`, only if cached results are wanted at all.

**Recommended.** Start with slice 1 under the same readiness review as `Not yet specified`. If the admission rule would let a reported result count toward a required PASS, stop and ask the owner (that reopens VerificationIR Q2).

---

## Q9. The rest of `Not yet specified`

**Decider: EGM**, except where Q2 and Q4 apply.

Items (`ADR:74-76`), each a technical definition: the `Verdict` field types, wire form and parse rule (start from the `reviewer` agent's result: `overall_correctness`, `explanation`, `confidence`, findings with priority); a run state for `NeedsHuman`; the TOML schema for acceptance criteria, required gates, criterion ids and `accept_on_claim`; how a dependent phase declares it needs verified input; the mechanism that makes a judge read-only (upstream v1 uses a tool allowlist, `O8:62`); the definition of "context digest"; the contract for collecting artifacts (diffs, check output, CI run ids); a migration for existing workflows; tests for D8 and for "the advisor never accepts".

**Recommended.** One EGM readiness review that settles all of them in the ADR text, then Q1. Read-only enforcement should be a tool allowlist, the mechanism upstream v1 and Claude Code use (`O8:62,68,81`).

---

## Q10. ACP Q18: may extension data replace the operator-controlled table for launch arguments?

**Decider: OWNER.** It decides who may define the arguments a delegated agent starts with, which bounds its sandbox (rule b). The council's unanimous answer is a recommendation, not an owner decision (`docs/design/acp-extension-profiles.md:824`).

**Terms.** *ACP profile*: a manifest row that tells OMP how to launch an external coding-agent CLI as a delegated executor: executable, arguments, environment variable names, session settings. *Operator-controlled table*: today a table in Rust, so a project or extension cannot add a flag that weakens the sandbox (`crates/driver/src/delegated_host.rs:12-14`, ADR 0043:137-138). *Digest approval*: the operator approves the manifest's hash once. *`[evidence]` block*: the manifest's own claims about the vendor CLI; core does not verify it. Q18's design moves arguments, environment names and settings into extension data gated only by digest approval (`:947`).

**Options.**
- A. Accept with three conditions (`:951`): the approval screen prints the full argument vector, environment names and every caveat and asks once with no default; in v1 only first-party extensions in the monorepo supply rows; the residual risk is written into ADR 0043. Cost: approval UX and a first-party check whose feasibility is UNVERIFIED (`U15`).
- B. Decline: keep argument vectors in Rust. Consequence: vendor strings stay in core, against the owner's direction (`:951`).
- C. Defer until core has the prerequisites listed at `TASKS:255`: an enforcement canary, an environment allowlist, a digest of every file the launch names plus `[evidence]`, refusal of an interpreter as the program, and sanitized approval text. Cost: no ACP vendor profiles until then. All three reviewers moved from "accept" to "defer" (`ADR:67`).
- D. Ship profiles only as operator-supplied files (Q13 in the ACP design): arguments come from the operator and never from extension data.

**Recommended: C.** The reviewers' attack list (`ADR:67`) is unaddressed by A's conditions alone, and C loses nothing that exists today.

---

## Q11. ADR 0040 D1: accept Gaps 1, 3 and 4

**Decider: OWNER**, after an EGM verification step (see the table note).

**Terms.** *ADR 0040*: remote build and test execution. *Gap 1*: no producer was specified for execution jobs (`0040:2076`); the agent tool `RemoteBuildTool::run` is the producer (`0040:2087`). *Gap 3*: crash-window tests, no production change (`0040:2169`). *Gap 4*: typed results, covered by existing tests (`0040:2172`). *Gap 2*: a live check that resumes a real remote backend through `omp jobs attach`; owner-gated, separate from this question, and deferred with a hard trigger (`TASKS:258`). *The two Step 2 tests*: `execution_no_node_no_start_on_restart` and `execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start`.

**Facts.** `0040:2177` recommends accepting "once those two tests exist and pass". `TASKS:258` says they do not exist; that is stale. Both exist at `crates/agent/tests/jobs.rs:2793` and `:2814`, added in commit `1d13504b56` (2026-11-22). I did not verify that they pass; the repository runs tests on remote runners only.

**Options.**
- A. Accept now, on the strength of existence. Cost: none; leaves the "pass" half of the condition unchecked.
- B. Confirm both tests pass on the remote runner, then accept. Cost: one remote run.
- C. Keep unaccepted. Consequence: stage-2 work that depends on Gap 1 (ADR 0047 condition C2) stays blocked.

**Recommended: B.** EGM runs the two tests and records the invocation id; the owner then accepts. Update `TASKS:258` to say the tests exist.

---

## Caveats

- Code references are to the working tree; the research notes pin `2f12974cdc` and cite older line numbers.
- Every option cost is my estimate from reading the code; none was measured.
- Upstream OMP v1 facts are taken from `O8`, not re-read by me.
- `TASKS.md` has uncommitted edits, so its line numbers may shift once committed.
