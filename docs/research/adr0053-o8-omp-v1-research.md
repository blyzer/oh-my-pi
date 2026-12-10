# ADR 0053 O-8: do the owner decisions make sense, and what omp v1 does

Scope: the three owner decisions bundled as O-8 (ADR 0053 O1 unverified-by-default, O2 what counts as independent, O3 EGM dependency), checked against how omp v1 and two public harnesses handle the same problem. Research only. This note changes no ADR text, no `STATUS.md` row and no code. ADR 0053 stays `proposed`. Nothing here is decided; each section ends with the exact decision the owner still has to make.
omp2 pin: `origin/omp2@2f12974cdc` (fetched 2026-12-10). Branch `docs/adr0053-o8-omp-v1-research`, worktree `/private/tmp/Adr0053OmpV1Research`.
Upstream pin: `can1357/oh-my-pi` `upstream/main@0a7b644cc724bbedf7273f5e36fa2a56642b037b` (2026-12-10). Read from a `git archive` of `packages crates docs` extracted under `/tmp` (not added to this repo). Upstream paths are relative to the pin root. Bare paths such as `prompts/`, `task/`, `session/`, `config/`, `cleanse/`, `advisor/`, `ui/`, `src/` are under `packages/coding-agent/src/`; `packages/catalog/src/...` is written in full.

Claims that rest on a missing grep hit, an unread file or a page not fully read are marked **UNVERIFIED**. Nothing was built or run.

## 0. What O-8 contains

- `docs/research/adr-partials-closeout-plan.md:146` defines O-8 as "ADR 0053 O1 (unverified by default), O2 (what counts as independent), O3 (EGM dependency)", mapped to gaps 0053-G1, G2, G3 (`:325-327`).
- The three questions are in the ADR at `docs/adr/0053-independent-verdicts.md:45-47`. The decisions they qualify are D2 (independence is checked, `:23`), D3 (`@judge`, falls back to `@slow`, `:25`), D5 (acceptance declaration, `:29`), D7 (EGM pattern as a recipe, not core, `:33`) and D8 (judges do not judge themselves, `:35`).
- The ADR itself lists "OMP1 review prompts and aggregation" as unverified (`:130-131`) and says only the file listing and the command entry point of OMP1 were read (`:9`). Section 1 to 3 below close that gap.
- The merged VerificationIR note (`docs/research/adr0053-verification-ir-comparison.md`, PR #947) pins `9d0de5374a`, used no upstream pin, and records that `PhaseResult.independent` is `None` on every judge path (its "Observations" section). This note re-checked that at `2f12974cdc`.

## 1. (a) O1: unverified-by-default

**What the ADR says.** D5: a producing phase that declares no acceptance criteria is accepted on its completion claim only if the workflow says `accept_on_claim`; otherwise it is `Unverified` and cannot satisfy a dependent phase that requires verified input (`0053:29`). O1 asks whether that is the default or only an opt-in; the recommendation is unverified-by-default and "changes today's behavior" (`:45`). The ADR text still says producing Agent phases are accepted on claim (`:13`, `:100-101`).

**What omp2 does now (`2f12974cdc`).** The recommended default is already the runtime behaviour for ADW prompt phases:
- `judge_with_verification` rejects a non-Review phase unless a verification policy returns `Pass` or the phase declares `accept_on_claim` (`crates/driver/src/adw/production.rs:1033-1054`; the call site is `:726-748`).
- `accept_on_claim` defaults to `false` (`crates/driver/src/adw/definition.rs:37-40`, `:407-408`). A passing gate accepts without it and a failing gate rejects even with it (tests `production.rs:1295-1306`).
- The old claim-accepting `judge` (`:895-903`) is now reached only for Review phases and from a test-only helper (`:926-939`).
- So the ADR's "still accepted on their completion claim" is stale for `Prompt` phases. The closeout plan already noted this (`adr-partials-closeout-plan.md:81`, "ADW prompt phases are gated, `production.rs:1033-1049`").
- It is a rejection, not an `Unverified` state. The reject text is "Unverified phases are rejected by default (ADR 0053 O1)" (`production.rs:1045-1054`). D5's "cannot satisfy a dependent phase that requires verified input" has no code, and the ADR's own "Not yet specified" list says `Run` has no such concept (`0053:68`).
- **UNVERIFIED:** what a workflow does after repeated rejections of a gate-less prompt phase (retry budget, abort). Not traced.
- **UNVERIFIED:** who may set `accept_on_claim`. Definitions are loaded from the project (`definition.rs` tests call `load(project.path(), ...)`), and project files are writable by the agent. Whether the definition is fixed before the first phase runs was not checked.
- The research note on the optimizer already says `accept_on_claim` "is not a quality/cost tuning lever" (`docs/research/native-resource-architecture/05-technology-and-meta-harness.md:125`).

**What omp v1 does.** v1 has no machine-checked "unverified" state. It is skeptical by prompt, and deterministic only where a loop was built as a gate:
- Delegation: the task tool contract says "`completed`: subagent yielded successfully; claimed artifacts unverified" (`packages/coding-agent/src/prompts/tools/task-async-contract.md:2`). Children "start blank" (`prompts/tools/task.md:32`) and, in the base prompt, subagents run no builds or tests: "the main agent verifies once all subagents land" (`prompts/system/system-prompt.md:206`). The main agent must not "yield a code change unverified" (`:254`).
- Orchestrate mode: "Verify each phase before the next ... Never advance on red"; "Subagents NEVER verify, lint, or format"; "Closing todos from subagent reports without gate verification" is listed as a failure (`prompts/system/orchestrate-notice.md:13,17,25,37`). Vibe mode: "do not take a worker's word for it" (`prompts/system/vibe-mode-active.md:25`; also `:18`).
- Host-owned gates: `omp cleanse` decides `clean`/`stalled` from a rerun of the real checkers after the workers finish, not from the workers' reports (`packages/coding-agent/src/cleanse/loop.ts:252-260`; `cleanse/index.ts:165`). `/ratchet` keeps "everything the model must not be able to argue with" in host code (`src/ratchet/ratchet.ts:1-12`) and refuses test-split traces (`:760-770`).
- Counter-example inside v1: autoresearch "adds no judge, no verdict model" (`docs/autoresearch.md:44`) and "The agent chooses the status, so a wrong status is recorded, not detected" (`:98`). v1 is therefore claim-accepting by default wherever the loop is not a gate.
- No code-level `unverified`/`NeedsHuman`/acceptance-criteria state was found in `packages/coding-agent/src` or `packages/agent/src` outside UI files (`grep -rniE '\bunverified\b|NeedsHuman|acceptance criteri'`; hits were unrelated). **UNVERIFIED** (absence of a hit, two packages only).

**Other harnesses (public docs, fetched 2026-12-10).**
- Claude Code best practices, section on verifying work: ask for evidence, because "'All tests pass' on its own tells you very little"; `/verify` has Claude build and run the app. https://code.claude.com/docs/en/best-practices (read by text extraction; line numbers not stable, quotes checked).
- Codex CLI: `/review` "reports prioritized findings without modifying your working tree" (https://developers.openai.com/codex/cli/features). Neither source describes a machine-enforced unverified state. **UNVERIFIED** for anything beyond those pages.

**Does the O1 choice make sense?** Yes in principle. Every source above treats a completion claim as a claim. omp2's default is stricter than v1's, because it is enforced by the host rather than advised in a prompt, and that matches the one v1 loop that was designed as a gate (ratchet). Two caveats from the evidence. (1) The runtime already implements the recommended answer, so O1 is now "ratify or revert", not "adopt". (2) Rejecting is not the same as the D5 `Unverified` state: a producer cannot fix a rejection that says "no verification evidence", so a gate-less workflow without `accept_on_claim` can only fail.

**Recommendation.** Ratify unverified-by-default for `Prompt` phases as shipped. Keep `Code` phases on exit status and Review on the judge. Track the `Unverified` vs `Reject` split and who may declare `accept_on_claim` under D16 (0053-G5), not in this decision.

**Owner decides.** (A) ratify the shipped default (reject unless gate `Pass` or `accept_on_claim`); (B) ratify it but require a distinct non-failing `Unverified` outcome before any further slice; (C) revert to claim-acceptance with opt-in verification. Also: may a project-level workflow file set `accept_on_claim`, or only an operator layer?

## 2. (b) O2: what counts as independent

**What the ADR says.** D2: a judge runs in a fresh context (assignment, criteria, artifacts, none of the producer's conversation), on a model route different from the producer's when one is configured, read-only, and the verdict records `independent: false` when no different route exists (`0053:23`). D3: `independent: true` only when the resolved route differs (`:25`). D8: the producer's executor or route is excluded from judging it (`:35`). O2: is a different model on the same provider independent? Recommendation: a different model is enough, a different provider is better and recorded, not required (`:46`).

**What omp2 does now.**
- `@judge` is chosen for an implicit Review phase; an explicit `--model` stays authoritative for every phase (`production.rs:341-353`). So an operator who passes `--model` gets a reviewer that is the producer's model, silently.
- `@judge` falls back to the `@slow` selection when unset (`crates/catalog/src/selection.rs:177,465`; test `:1243`).
- Independence is neither computed nor recorded: the field exists (`crates/driver/src/adw/mod.rs:46-48`, written at `:487`; `crates/journal/src/runlog.rs:174-177`) but every judge path sets `None` (`production.rs:995,1008,1025,1041,1053`), and `git grep -E 'independent: Some|independent = true|independent: true' -- crates` finds no setter at the pin. The private `Verdict` struct is `#[allow(dead_code)]` (`:954-964`).
- The mechanism that makes a judge read-only, and the definition of "context digest", are undefined in the ADR (`0053:68`).

**What omp v1 does.**
- `/review` "does not run a reviewer itself": it builds a prompt and the main session calls `task` with `agent: "reviewer"` (`docs/slash-command-internals.md:519`; `prompts/review-request.md:45`). Aggregation is whatever the main model does with the reviewers' texts.
- The reviewer is an ordinary blank-context task agent (`prompts/tools/task.md:32`) with `model: "@slow"` (`prompts/agents/reviewer.md:6`). Model precedence is override, then agent frontmatter, then the parent's active model (`docs/task-agent-discovery.md:241-245`). No check that the reviewer's route differs from the parent's was found. **UNVERIFIED** (grep for parent/primary-model comparisons in `task/`, `config/`, `session/` found only grant logic).
- Verdict not consumed: `overall_correctness` has no consumer except UI rows (`ui/tools/task/rows.ts:461-466`), and the schema applies only to structured runs; the bundled reviewer does not set `structured` (`docs/slash-command-internals.md:536`). The ADR's premise that OMP1's `/review` "consumes" this shape (`0053:68`) is not supported by the pin.
- The reviewer can be replaced by a project agent file: "nearest project `.omp/agents/*.md`" wins over the bundled one (`docs/slash-command-internals.md:538-544`). That is a producer-writable path to the judge. Compare the model grant rule, which deliberately ignores project settings: "a repository's files are writable by the agent, so they ... can only narrow the result" (`src/task/model-approval.ts:1-16`; `docs/task-agent-discovery.md:259,265-269`).
- Read-only is a tool allowlist: an agent is read-only iff all its tools are read-tier (`src/task/read-only-policy.ts:3-28`), shown as a label (`task/index.ts:178`). The bundled reviewer lists `bash` (`reviewer.md:4`), so it is not labelled read-only; its no-edit rule is prose (`:65`). The advisor is "Default read-only" by tool grant (`prompts/advisor/system.md:11`); its notes are advice that can interrupt, not verdicts (`src/advisor/advise-tool.ts:64-67,94`, interruption rules only). Whether the child session enforces the label beyond the tool list was not traced. **UNVERIFIED**.
- Reusable identity logic: `detectServedModelMismatch` compares requested and served model through `classifyModel` (class, family, revision) and treats a snapshot suffix or gateway prefix as the same model but a different family or revision as a substitution (`src/session/transcript/served-model-marker.ts`, header and function comment; `packages/catalog/src/compat/taxonomy.ts:425-461`). Sessions track the serving model (`task/executor.ts:2840-2852`). omp2 has the taxonomy data (`crates/catalog/src/taxonomy.rs:94-162`); whether it exposes an equivalent classifier was not checked. **UNVERIFIED**.
- Name clash: v1's `judge` role selects a calibrated decision model for typed choice/bool/score answers, default chain `@tiny`, `@smol`, `@default` (`src/config/model-roles.ts:90`; `config/model-resolver.ts:1456`; `docs/models.md:367`), and it is used for things like unexpected-stop detection, not acceptance (`session/unexpected-stop-classifier.ts:1-5`). ADR 0053 D3 and ADR 0060 D5 use `@judge` for a chat-model verdict falling back to `@slow`. Any v1 settings import must not map one onto the other. **UNVERIFIED** whether omp2 has such an import.
- The one host-owned verdict in v1 is ratchet: the model reads scores only and test transcripts never exist (`prompts/tools/ratchet.md:6-9`), "Judge model ≠ model under test" (`:87`). omp2 ported it as `omp-evalgate` and states the limit: the gate trusts rows the runner wrote (`docs/adr/0061-ratchet-policy.md:79`).

**Other harnesses.**
- Claude Code: `/code-review` "reviews the diff in a fresh subagent that hasn't seen your conversation"; a second session is "the easiest independent reviewer you can get"; a reviewer restricted to `tools: Read, Grep, Glob` "can't edit anything, and that limit is enforced by Claude Code rather than requested in a prompt" (https://code.claude.com/docs/en/best-practices). It does not mention a different model; **UNVERIFIED** whether it offers one.
- Codex CLI: `/review` "uses the current session model unless you set `review_model` in `config.toml`" (https://developers.openai.com/codex/cli/slash-commands). Same model by default, optional different one. Whether the review runs in a fresh context is not stated on the pages read. **UNVERIFIED**.
- EGM: "a review in the same context is not a Goldfish review" (`.claude/skills/egm-review/SKILL.md:28`; `egm-review-loop/SKILL.md:44`). The vendoring note adds that a read-only line in a prompt "is not OS/tool permission enforcement" (`.claude/skills/EGM-PROVENANCE.md:50-60`).

**Does the O2 choice make sense?** Mostly. Every source makes a fresh context the primary lever; model difference is optional (Codex) or unaddressed (Claude Code, v1). ADR 0053 is stricter and more honest than all of them: it makes freshness mandatory and records `independent` instead of assuming it. Points where the evidence says the text needs more:
1. "Different model" needs a comparison rule. v1's rule is class, family, revision after suffix collapse; a revision bump or a snapshot alias is the case that decides it.
2. A boolean hides why. Record both routes and the rule used so a stricter rule can be applied to old records later.
3. The ADR does not say whether an `independent: false` Accept still counts. As written it does (record, not block).
4. The explicit `--model` override and the `@slow` fallback both produce `false` silently today.
5. Read-only needs a tool allowlist, as in v1 and Claude Code, not prose.
6. Where the judge definition lives matters: v1 lets a project file replace the reviewer.
No source read here measures whether a different model decorrelates errors; that benefit is **UNVERIFIED** here.

**Recommendation.** Keep O2 as written (different model; different provider recorded). Add: define "different" as a different class/family/revision identity with suffix and gateway prefix collapsed; record both routes and the rule; keep `independent: false` Accept valid by default, with an optional per-phase `require_independent`; make read-only a tool allowlist; take the judge definition and route from operator layers only.

**Owner decides.** (1) The identity rule for "different model": id after suffix collapse, family, or provider. (2) Whether an `independent: false` Accept counts as accepted (ADR as written: yes, recorded), or needs `NeedsHuman`/rejection by default. (3) Whether an explicit `--model` run is allowed to claim independence (today: no, silently).

## 3. (c) O3: the EGM dependency

**What EGM is in this repo.** The Elephant-Goldfish Model, `github.com/google/elephant-goldfish-model`: an Elephant drafts, Goldfish reviewers run in a fresh context with one persona each, a synthesizer merges (`0053:14`).
- It is vendored as a development aid, not product code: seven skills under `.claude/skills/egm-*`, ten persona files under `.claude/agents/`, plus `.claude/resources`, `.claude/docs`, `.claude/TESTING.md`. Upstream commit `964a4f1ecd333961375c35cb37ed09364dab5e4e`, Apache-2.0, 59 files byte-identical, retrieved 2026-11-14 (`.claude/skills/EGM-PROVENANCE.md:1-13`).
- Vendoring "does not invoke these workflows"; no skill discovery, reviewer isolation or end-to-end run is certified for omp2 (`EGM-PROVENANCE.md:50-60`). Authority order ranks it fourth, "when explicitly invoked" (`docs/research/omp2-native-capabilities-and-composition/00-harness-and-authority.md:10`).
- The repo's working rule uses it for owner questions "when installed": a second pass by fresh-context reviewers (`AGENTS.md:847-853`).
- No runtime dependency: `git grep` for `EGM`, `Goldfish`, `elephant-goldfish` and the persona names outside `.claude/` finds nothing under `crates`, `extensions`, `tools` or any TOML (checked at the pin).

**What EGM reviews.** Documents and plans, not code or test evidence. The loop "audit[s] documents against qualitative standards and structural templates" (`.claude/skills/egm-review-loop/SKILL.md:5-11`). The personas are a document critic, a naive reader, a plan-readiness lead, a structure checker, a copy editor and a documentation-vs-code auditor (`.claude/agents/*.md` frontmatter `description`). None checks a diff against criteria with test or CI evidence, which is what D4's `criteria: [{id, met, evidence}]` verdict needs (`0053:27`). D7 names "zoom-out, comprehension, critic, readiness" as the recipe's reviewers (`:33`); that fits design and plan review, and **UNVERIFIED** whether it fits code acceptance.

**What omp v1 does.** Nothing in the pin refers to EGM (`grep -rniE 'elephant-goldfish|EGM|goldfish'` over `packages crates docs`: only a random-name word list, `packages/coding-agent/src/task/name-generator.ts:1301`, and binary or tokenizer data). EGM's own vendored docs say it installs on omp through the plugin marketplace and that its personas "register as native `task` agents" (`.claude/docs/harnesses.md:21,74,100`). That is EGM's claim; behaviour on v1 is **UNVERIFIED** here. The omp2 repo already has a review recipe that is independent of EGM: `extensions/pr-review` runs one budgeted reviewer subagent per area over a bounded diff (`extensions/pr-review/README.md:1-5`); whether it feeds ADW acceptance was not checked (**UNVERIFIED**).

**Other harnesses.** The same EGM docs list how Claude Code, Codex and others host it (`.claude/docs/harnesses.md:70-101`); Codex has no named subagents and falls back to a general-purpose agent reading the persona file (`:72,98`). Treat as EGM's description, not as tested.

**Does the O3 choice make sense?** Yes, and it is mostly already true. "Core never depends on EGM" holds today. The two halves differ: using EGM in the development process (live, `AGENTS.md:847-853`) and shipping a product review loop (D7, not built). The product loop needs host-enforced fresh context and read-only tools, which EGM's prompts cannot provide on their own (`EGM-PROVENANCE.md:50-60`), and its persona set is aimed at documents.

**Recommendation.** Accept O3 as written and say so for both halves: no runtime or core dependency; EGM stays a development process aid. Treat the product recipe as data an extension supplies (D7), with personas for code acceptance authored for evidence-based verdicts. Whether to copy EGM persona text is a licensing and maintenance choice (Apache-2.0, local NOTICE exists) and is not needed to ratify O3.

**Owner decides.** (1) Confirm no core or runtime dependency on EGM, including for the D7 recipe. (2) Whether the D7 recipe may vendor EGM persona text or must be authored separately. (3) Whether the AGENTS.md "when installed" rule stays optional or becomes required evidence before an ADR is accepted.

## 4. Summary

| Q | Evidence says | Recommendation | Owner still decides |
| --- | --- | --- | --- |
| O1 | Already the runtime default for Prompt phases; ADR text stale; reject, not a distinct `Unverified`. v1 only advises it in prompts and enforces it in cleanse and ratchet. | Ratify as shipped; track `Unverified` split under D16. | A, B or C above; who may set `accept_on_claim`. |
| O2 | Fresh context is the common lever; model difference optional elsewhere. omp2 computes nothing today. v1 has an identity comparator and a tool-allowlist read-only notion worth reusing. | Keep; add identity rule, record both routes, allowlist read-only, operator-only judge definition. | Identity rule; does `independent: false` Accept count; `--model` runs. |
| O3 | No runtime dependency exists; EGM reviews documents; not in v1 source. | Accept as written for dev process and product recipe. | No-dependency confirmation; vendoring persona text; AGENTS.md rule strength. |

## 5. Next

- ADR: no new ADR. If the owner ratifies, a separate owner-approved change updates ADR 0053 text (stale `:13`, `:101`; the `tests/verification_policy.rs` path noted in #947) and the STATUS row. This note edits neither and adds no STATUS row.

## Limits

- Read at the two pins. No build or test run; docs-only.
- v1 was read by grep and targeted reads of the pinned export. A wider search of other packages for review or verdict logic was not done; the Rust crates in the pin matched only unrelated `verdict` or `judge` words (xfs, shell, vfs).
- External docs were fetched as HTML and text-extracted on 2026-12-10; quotes were checked against that text. Only the Claude Code best-practices page and two Codex CLI pages were read.
- The structured two-pass review that `AGENTS.md` describes for owner questions (several viewpoints, then fresh-context reviewers) was not run on this note. The recommendations are the author's, not a reviewed verdict.
- No subagents were used.
