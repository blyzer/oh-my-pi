# Persistent vertical workers

Scope: whether an optional, native, configurable vertical-worker lifecycle (one persistent worker per vertical task that owns specification, questions, implementation and validation; human answers returned to the same worker; phase-specific model and effort; independent review; limits; compaction and recovery) can be expressed with omp2's existing agents, roles, presets, config and durable state, instead of new parallel infrastructure. Research only: no runtime implementation, no ADR, no config change.

omp2 pin: `omp2@17d8b6baa259faa67787d657cb5154d779cb9831` (local `HEAD` of the shared checkout, unchanged). Remote tip at inspection: `origin/omp2@78d3587f9e6f50ba50de7d3f1a05fdb467ad943c` (fetched into the tracking ref; the working checkout was not advanced). The single commit between them is the #869 merge; `git diff --stat 17d8b6baa2 origin/omp2 -- crates/agent crates/driver crates/con crates/catalog crates/app docs/adr docs/research` lists only `docs/adr/0076-extension-permission-middle-level.md`, `docs/adr/STATUS.md` and `docs/adr/TASKS.md`, so no inspected code path changed. Upstream pin: none. The installed `omp/19.4.2` binary (Tern-bundled, a v1 build) was used only for read-only help and path output; it is not a source pin.

## 1. Study

A long-running delegated job (for example, a multi-stage slice) needs one worker that keeps its own history, takes answers from a human and is re-entered after settlement or a restart, while each phase may need a different model and reasoning effort, and review must come from a separate agent. omp2 already has most of these pieces as separate mechanisms: a `task` child that can be revived from its own session journal, agent-class cfg files, role-keyed model selectors with an `@role` reference form, a per-spawn effort, a journal-backed ADW workflow run with resume, and a cancel tree. The open question is whether those mechanisms compose into the requested lifecycle without a new state machine.

## 2. Inventory

Every claim below cites the code at the pinned commit unless marked otherwise.

### 2.1 Resumable agent sessions (subagents)

- Revive reopens a settled child's own session file and drives one loop that accepts prompts again; the parent journal stays the only durable record of the child's status. `crates/driver/src/subagent/revive.rs:1-12` (module doc), `:48` `ReviveError`, `:116` `revive_child`.
- An idle revived loop parks after `sv_task_agent_idle_ttl`. `crates/driver/src/subagent/settings.rs:248` (`SV_TASK_AGENT_IDLE_TTL`); default `agent_idle_ttl_ms: 420_000` in `impl Default for TaskSettings` at `settings.rs:437`.
- A child whose execution unit vanished across a rewind or restart is settled with a stable diagnostic and becomes eligible for explicit revive; it is not restarted automatically. `crates/agent/src/jobs.rs:641-656` (`ORPHANED_SUBAGENT_JOB`, `ORPHANED_TOOL_JOB`, `ORPHANED_EXECUTION_JOB`, `EXECUTION_START_FAILED`). A failed start is never resubmitted (`EXECUTION_START_FAILED`).
- A revived child is rebuilt by `configure_child(parent_ctx, cfg, agent, None)`, so the per-spawn effort argument is `None` and the spawner's per-spawn effort is not replayed. `crates/driver/src/subagent/revive.rs:127`; `configure_child` at `spawn.rs:1143`. `configure_resumed_child` (`spawn.rs:1162`, doc `:1154-1161`) is the main-chat resume path, called from `crates/driver/src/headless/con_journal.rs:313`, not the revive path.
- Delegated (external CLI) executors have their own resume contract with a session id, and resume of an unknown or fresh session fails rather than starting over. `crates/agent/tests/delegated.rs:514` (`resume_of_an_unknown_session_fails_instead_of_starting_fresh`), `:527` (`resume_answered_with_a_fresh_session_fails`), `:549` (`resume_needs_the_resume_feature`). ADR 0052 is Partially implemented (`docs/adr/STATUS.md`).
- Approval decisions are journaled and replayed after a resume. `crates/agent/tests/approval_desk.rs:499-512` (`resumed_session_replays_the_decided_prompt`, asserts a `Decided` ticket after reopening the journal).
- Human messages to a running child: the `task` tool description offers `hub send`, `hub wait` and `hub cancel` by child id (`crates/tools/src/task.rs`, description block near `:100`). Steering messages are the typed `Up` enum (`Steer`, `Peer`, `Subscribe`) in `crates/agent/src/steering.rs:147`; `ApprovalDelivery` at `:129`.

### 2.2 Workflows (ADW)

- The ADW crate is a pure state machine: it performs no I/O, spawns nothing and reads no clock; execution belongs to `omp-agent`, `omp-envd` and `omp-journal`. `crates/adw/README.md:1-28`.
- A phase's declared requirement is its sandbox posture: `WriteScope` (`ReadOnly`, `WorkspaceWrite`, `Unconfined`) and network scope. `crates/adw/src/profile.rs` (`WriteScope` enum near the top). No model, effort or role field exists on a phase in this crate.
- Production selects each model phase's model in `model_phase_selector_for`: a `Review` phase uses `@judge` unless `--model` is explicit; otherwise the explicit `--model`, then inherited `ai_model`, then the `@smol` fallback. `crates/driver/src/adw/production.rs:332-338` (`model_phase_selector`, resolution-order doc), `:348-353` (`model_phase_selector_for`, `@judge` at `:350`).
- Each model phase composes a fresh kernel with `compose_kernel` and, when its selector overrides the inherited model, captures and restores the global `ai_model`: `crates/driver/src/adw/production.rs:255-268` (body of `run_child`, declared at `:254`) and `:511-529` (`RestoreModel`, whose doc says the driver runs one phase at a time, so the shared value is not contended).
- Phase kernels are `ephemeral: true`, which creates the journal in the system temporary directory, and they exclude workspace-owned extensions. `crates/driver/src/adw/production.rs:538-547` (`child_kernel_options`); `crates/driver/src/headless/kernel.rs:147-149` (`ephemeral` field doc). A phase is therefore not a resumable session; the workflow run journal is the durable record.
- Workflow resume: `crates/app/src/adw_cmd.rs:189` (`resume`, reopens a recorded run journal, `RunRef::Journal`), `:228` (`resume_recorded`). The ADW resume test name `resume_never_resubmits_and_can_cancel` (`crates/ai/src/operation/video.rs:406`) states the rule for async media jobs; the workflow path shares the no-resubmit principle through the journal.

### 2.3 Roles, presets, effort and model selection

- Model roles: the `ai_model_roles` convar is a Kv keyed by role name, with `flags: archive | project`, legacy path `modelRoles`, and validator `validate_roles`. `crates/catalog/src/settings.rs:1131-1136`; `validate_roles` at `:1056`.
- `@role` selectors: a selector beginning with `@` is a role reference. `crates/catalog/src/selection.rs:134` (`role_reference`).
- Thinking effort: `ai_thinking` is a string, default `high`, suggestions `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, with `flags: archive | session | project`. `crates/agent/src/vars.rs:145-149`. The enum behind the value is `ThinkingEffort` (`Off`, `Minimal`, `Low`, `Medium`, `High`, `XHigh`, `Max`), `crates/catalog/src/thinking.rs:36-47`. `ai_default_thinking` (archive, default `High`) is at `crates/catalog/src/settings.rs:1191`. `ai_thinking_ceiling` at `:1203`, `ai_thinking_budgets` at `:1208`.
- Task effort is a coarser enum: `TaskEffort` is `Lo | Med | Hi` (`crates/tools/src/task.rs:38-44`), set per child by `ChildRequest.effort` (`:58`) and advertised in the JSON schema as `lo`, `med` or `hi` (`:110`, `:130`). It maps to the thinking convar at spawn: `lo` to `low`, `med` to `medium`, `hi` to `high` (`crates/driver/src/subagent/spawn.rs:1199-1207`).
- The spawn route, in precedence order: the child inherits the parent's live picture (Inherited layer), then `subagent.cfg` and `<agent>.cfg` run (Class layer), then `configure_child_route` writes the requested effort into the Class layer, clamps it to the `sv_task_max_effort` ceiling, and applies a case-insensitive `sv_task_agent_model_overrides` entry for the agent name to `ai_model` in the Class layer, where it outranks every cfg. `crates/driver/src/subagent/spawn.rs:1199-1234` (`configure_child_route`, `clamp_effort` at `:1235`); the doc comment at `:1192-1198` states the override outranks every cfg. `ai_task_model` is seeded beneath the class cfg and is not consulted by the route.
- Subagent policy variables (typed in `TaskSettings`, `crates/driver/src/subagent/settings.rs:402-431`): `sv_task_max_recursion_depth` (`:106`, default 2 in `impl Default` at `:437`), `sv_task_max_concurrency` (`:123`, default 32), `sv_task_soft_request_budget` (`:166`, default 200, with a one-time notice), `sv_task_max_effort` (`:196`, default `Max`), `sv_task_agent_idle_ttl` (`:248`), `sv_task_max_runtime` (default 0, disabled), `sv_task_agent_model_overrides` (`:267`, `flags: archive`, legacy path `task.agentModelOverrides`), `sv_task_agent_prewalk` (`:275`, legacy `task.agentPrewalk`/`task.prewalk`), `sv_task_agent_advisor` (`:284`, legacy `task.agentAdvisor`).
- Agent classes are cfg files, not a separate object. `subagent.cfg` and `<agent>.cfg` are the class layer. `crates/driver/src/cfg.rs:1-12` (file layout), `crates/con/src/ctx.rs:1528-1536` (`subagent.cfg`, then `<agent>.cfg` run at spawn), `crates/con/README.md:31-37`.
- Config layers, innermost first: engagement, session, class, inherited, project, archive, registration default. `crates/con/src/layers.rs:28-31` (doc) and `:33-58` (`Origin` enum). `crates/con/README.md:11-16`.
- Config root and files: `CONFIG_DIR_NAME = ".o2"` under the home directory, overridable by `OMP_CONFIG_DIR`. `crates/core/src/dirs.rs:86-95`. The user file is `<config root>/config.cfg`; a project overlay is `<project>/.omp/<name>.cfg`. `crates/driver/src/cfg.rs:1-12`.
- Directors are behavior engagements bound by convars: `crates/agent/src/directors/mod.rs:1-25` (module list, mode prompts `plan`, `vibe`, `autoresearch`). Prewalk's director id is `fn id()` (`"prewalk"`) at `crates/agent/src/directors/prewalk.rs:68`; advisor's family is `FAMILY = "advisor"` at `advisor.rs:52`.
- Project-authority writes: a project overlay may set or reset only convars declared with the `project` flag. `crates/con/README.md` (project overlay paragraph) and `crates/driver/src/cfg.rs:13-18`. Flag summary from the declarations above: `ai_model_roles` is project-settable; `ai_thinking` is project-settable; `sv_task_agent_model_overrides` is archive only, so a repository cannot change which model a named agent uses.
- The `omp config` command in the pinned tree: `crates/app/src/cli.rs:2241` (project `.omp/config.cfg`), `:2320` (prints the current `config.cfg` script); a parse test accepts `omp config set model.roles {"default":"provider/model"}` at `:5664-5667`. This is a parser assertion, not an executed set.

### 2.4 Compaction, continuity, cancellation and recovery

- Compaction is journal-derived and automatic or manual: `crates/agent/src/directors/compaction.rs:1` (module doc), imports of `project_thread`/`project_thread_through` (`:22`), `AI_COMPACTION_*` settings (`:9-11`).
- Cancellation is a tree: session, turn, foreground mutation, read-only tool and background tool tokens. `crates/agent/src/cancel.rs:18` (`CancelTree`), `:62` (`TurnCancellation`), `:106` (foreground mutation), `:140` (read-only), `:99` (background tool).
- Revive and a new turn reconstruct the model-visible thread from the journal; the process context is not kept in memory across a restart.

### 2.5 Presets in flight (PR #861, not in production)

- PR #861 adds `crates/catalog/src/presets.rs` (518 lines), a one-line `pub mod presets;` in `crates/catalog/src/lib.rs`, an 8-line `project_value` accessor in `crates/con/src/ctx.rs`, and two-line ADR/STATUS/TASKS edits. Source: `git show origin/feat/adr0057-p1-presets:crates/catalog/src/presets.rs` (`origin/feat/adr0057-p1-presets@d6f8897e7ce6a59663a5e9d03e1b1d6493e82265`). `ai_model_presets` exists in code only on the #861 branch; at HEAD it appears only in docs: `docs/adr/0057-session-tools.md:35,40,94,132`, `docs/adr/TASKS.md:488`, `docs/research/session-tools.md:55`.
- The convar is `ai_model_presets` (`pub static AI_MODEL_PRESETS`, `flags: archive`, no `project` flag, so a repository cannot define a preset). A preset is `{roles {<role> <selector> ...} thinking <effort>}`; every leaf is a string, so a preset value cannot change type on reload. Apply validates first, writes the roles as one whole `ai_model_roles` value, then the thinking effort, then `writecfg`, and restores the captured roles if the thinking write fails. Apply does not read `ai_model_role_storage` (owner answer O3 in the PR doc comment).
- Status on the omp2 tip: ADR 0057 is "Accepted 2026-12-02" and its P1 (presets) is recorded as OPEN in `docs/adr/TASKS.md:488` at HEAD (`:496` at `origin/omp2@78d3587`) and as "not started" in `STATUS.md`. The PR changes those rows to "built on feat/adr0057-p1-presets, not merged". Proposal and PR status are not implementation; this note counts presets as not shipped.

## 3. Class

**a.** The lifecycle is already covered by existing equivalents: a resumable child (`revive_child`), agent-class configuration (`subagent.cfg`, `<agent>.cfg`, `sv_task_agent_model_overrides`), role-keyed selectors (`ai_model_roles`, `@role`), a per-spawn effort with ceiling (`ChildRequest.effort`, `sv_task_max_effort`), journal-backed approvals and orphan recovery, and a cancel tree. What is missing is ownership policy, which AGENTS.md now states (see Section 6), plus three specific gaps listed in the matrix below. None of the gaps is closed by new infrastructure in this note.

## 4. Research

The gaps are handled as options. Each option is measured against the requirement that it reuse existing role, preset and config surfaces rather than add a parallel system.

| Option | Pros | Cons |
| --- | --- | --- |
| A. Configuration only: one agent class per vertical role (`<agent>.cfg` with `ai_thinking` and any role selector), `sv_task_agent_model_overrides` for the model, one `task` spawn per vertical task, `revive` for each human answer, AGENTS policy for ownership. | Zero runtime change. Uses `revive_child`, the class layer and the existing ceiling. Model and effort are per class, so phases with different needs get different classes. | Per-spawn effort is not replayed on revive (`revive.rs:127`), so a revived child keeps the class effort only. Ownership and review are policy, not enforced. |
| B. New native vertical-worker object persisted in the parent journal (owner, phase, model, effort, answer queue, state machine). | Enforces ownership and phase state in code. | A second state machine beside `task`, `revive`, ADW and the journal. Duplicates ADW phases and the child journal. Needs a new ADR and wire/schema changes. Rejected unless A is shown insufficient. |
| C. Per-phase model and effort in ADW profiles (extend the phase with `model` and `effort`, reuse `model_phase_selector_for`). | Uses the existing workflow journal and run resume. | Phases currently share the global `ai_model` and restore it after each run (`production.rs:511-529`); parallel phases would race. Needs an ADR, a schema change and a fix to the global overwrite before it is safe to run phases concurrently. |
| D. Adopt ADR 0057 named presets (PR #861) as bundles of `ai_model_roles` and `ai_default_thinking`. | Reuses the existing roles and effort convars. Global-only by construction. | Not shipped (PR is BLOCKED, base moved). Bundles roles and one thinking value, not per-phase effort or worker ownership. |

**Chosen: A.** It needs no runtime change and uses only mechanisms already implemented. The two cons of A are documented as risks. B is rejected because it would duplicate `task`, `revive` and the journal. C and D stay candidates; C requires first removing the global `ai_model` overwrite, and D requires #861 to merge.

### Minimal design (option A, no runtime change)

1. Define one agent class per vertical role. The class cfg is `~/.o2/<agent>.cfg` (class layer, `crates/driver/src/cfg.rs:671`). Put the effort there: `ai_thinking high`. The project overlay `.omp/<agent>.cfg` may set `ai_thinking` too, since that convar is project-flagged, and cannot set `sv_task_agent_model_overrides`.
2. Pin the model per agent name in the user config, which is the only place it may be set: `sv_task_agent_model_overrides {<AgentName> provider/model}` (archive; outranks every cfg, `spawn.rs:1199-1234`).
3. Start a vertical worker with one `task` spawn that names the agent and sets `effort` for the first phase (`crates/tools/src/task.rs:50-58`). Record its child id in the coordinator's notes.
4. Each human answer goes to the same worker: `hub send` while it runs. Once it has settled, only a human operator or a collab guest can revive it and send the prompt (chat control, `crates/app/src/chat_control.rs:2000-2098`, `supervise_agent` (`:2002`) calls `revive` (`:2069`), which calls `revive_child` at `:2072`, `revive.rs:116`); the agent-facing `task` tool has no resume field (`crates/tools/src/task.rs`) and the hub offers send, wait and cancel only (`crates/driver/src/subagent/hub.rs`). Per-spawn effort is not replayed on revive, so a revived phase that needs a different effort needs a different agent class.
5. Ownership, compaction retention and independent review stay as AGENTS.md policy (`AGENTS.md` lines 830-849). Nothing enforces them.

Alternatives and risks: option B (new persisted worker object) and option C (per-phase ADW model and effort) are described in Section 4 with their prerequisites. The per-spawn effort gap and the lack of enforcement are the two risks this design carries.

## 5. Next

- ADR: not required for option A. Options C and B would need one (next free number is 0083, from `docs/adr/` listing; numbering not re-verified against open PRs).
- Slices: none proposed by this note; `omp-slice-plan` would follow an ADR decision.
- Proposed executable acceptance scenarios, for a future decision (not run here): (1) a `task` spawn with `effort: hi` on agent `X` yields `ai_thinking` `high` for that child and clamps to `sv_task_max_effort`; (2) a child settled and then revived keeps the `sv_task_agent_model_overrides` model for its name; (3) a child orphaned by a restart is reported as settled with `ORPHANED_SUBAGENT_JOB` and revives on explicit request; (4) a repository overlay cannot set `sv_task_agent_model_overrides`.

## 6. Lifecycle matrix

Status words: already implemented, configuration-only, implementation needed, unverified.

| Requirement | Status | Evidence |
| --- | --- | --- |
| One persistent worker per vertical task, reused across its steps | Already implemented (mechanism); policy added to AGENTS.md | `revive.rs:116`; AGENTS.md Persistent vertical workers |
| Human answers returned to the same worker | Running children: already implemented (`hub send`, `Up::Steer`). Settled children: operator action only (revive plus prompt via `chat_control.rs:2000-2098`, `revive` at `:2069`, `revive_child` call at `:2072`); no agent-facing resume route (`task.rs`, `hub.rs`) | `task.rs` description; `steering.rs:147`; `revive.rs:1-12` |
| Session continuity (journal) | Already implemented | `revive.rs:1-12`; `approval_desk.rs:499-512` |
| Literal preservation of the model context window | Not preserved: the thread is projected from the journal and compacted; continuity is the journal, not the window | `compaction.rs:1`; `production.rs:538-547` (ephemeral phase kernels) |
| Phase-specific model, subagent path | Configuration-only (agent class cfg plus `sv_task_agent_model_overrides`) | `spawn.rs:1199-1234`; `settings.rs:267` |
| Phase-specific model, ADW phase path | Implementation needed (only Review has its own selector, `@judge`; no per-phase model field) | `production.rs:348-353` |
| Phase-specific effort, subagent path | Already implemented per spawn (`lo`, `med` or `hi`); lost on revive | `tools/src/task.rs:38-58`; `revive.rs:127` |
| Phase-specific effort, ADW path | Implementation needed (no effort field on a phase) | `crates/adw/src/profile.rs`; `production.rs:332-353` |
| Named model and thinking bundles | Unverified in production; PR-only (ADR 0057 P1) | `presets.rs` at PR head; STATUS.md |
| Independent reviewer that is not the producer | Partially implemented: Review phase uses `@judge`; ADR 0053 is Partially implemented | `production.rs:348-353`; `STATUS.md` |
| Explicit file ownership for parallel workers | Unverified: policy in AGENTS.md; no enforcement found in the paths inspected | not exhaustively searched |
| Limits and budgets (depth, concurrency, idle TTL, request budget, runtime) | Already implemented; runtime cap disabled by default | `settings.rs:106-267, 437` |
| Interruption and cancellation | Already implemented (cancel tree, `hub cancel`) | `cancel.rs:18`; `task.rs` description |
| Crash recovery of running children | Already implemented: orphans settle; explicit revive only | `jobs.rs:641-656` |
| Compaction retains decisions, changes, evidence and remaining steps | Unverified: compaction is journal-derived, but the retained content categories were not inspected | `compaction.rs:1` |
| Config-level override of phase model in a repository | Not permitted for per-agent overrides (archive-only); roles and thinking are project-settable | `settings.rs:267`; `settings.rs:1131`; `vars.rs:145` |

Three specific gaps follow from the matrix. (i) The per-spawn effort is not replayed when a child is revived. (ii) The ADW phase model is a process-global overwrite, which is unsafe for parallel phases. (iii) Explicit file ownership has no enforcement found in the inspected paths.

## 7. Presets guide (checked against code at the pin)

The four concepts are separate. Do not conflate them.

| Concept | Mechanism at the pin | Where it is set |
| --- | --- | --- |
| Model roles | `ai_model_roles` Kv of role name to selector; `@role` references resolve through `selection.rs:134` | `config.cfg` (archive) or `<project>/.omp/config.cfg` (project) |
| Model presets | Not shipped. `ai_model_presets` (ADR 0057 P1) exists in code only on the #861 branch (`origin/feat/adr0057-p1-presets`) | Would be `config.cfg` only |
| Effort | `ai_thinking` (archive, session, project; default `high`); `ai_default_thinking`; `ai_thinking_ceiling`; task `effort` (`lo`, `med` or `hi`) | cfg, or per spawn |
| Fallback and automatic retry | `ai_retry_fallback_chains` (`crates/ai/src/settings.rs:879`), a Kv of role or selector to ordered fallback selectors; retry is separate from role choice | cfg (archive) |

Configuration location and format: a user file `config.cfg` under `~/.o2` (or `OMP_CONFIG_DIR`), and a project overlay `<project>/.omp/config.cfg` that may set or reset only project-flagged convars. The file is a cfg script of `name value` lines; a Kv value is a braced list of `key value` pairs, for example `ai_model_roles {default provider/model smol provider/small}`. The braced form is taken from production tests (`crates/app/src/chat_cmd.rs:2369-2372` runs `ai_model_roles {default easycliproxy/discovered-later}` through `Ctx::exec` with `Source::Config("config.cfg")`). Example, written in the shape the tests use and not executed here:

```
// ~/.o2/config.cfg (user authority)
ai_model_roles {default provider/model smol provider/small}
ai_default_thinking high
sv_task_agent_model_overrides {Review provider/judge-model}
```

Precedence: engagement, session, class, inherited, project, archive, default (innermost first; `crates/con/src/layers.rs:168-177`, `effective`). Merge semantics: resolution is per variable name and returns the first layer that holds a value, so a higher layer replaces the whole Kv value and does not merge keys with a lower layer (`layers.rs:168-177`, each layer is a map from name to whole `Value`, `layers.rs:130-138`). The project overlay merges with nothing: it is a separate text that runs with project authority (`crates/driver/src/cfg.rs:13-18`). Validation: each convar's validator runs on write (`validate_roles` for roles). Selection and CLI: the omp2 `omp config` verbs are `dump`, `list`, `get`, `set`, `unset`, `path`, `mcp`, `import-v1` (`crates/app/src/cli.rs:2318-2370`; `reset` is the v1 verb, not omp2), `--scope project` for the overlay, and `--profile`/`OMP_PROFILE` moves the config root to `~/.o2/profiles/<profile>` (`crates/driver/src/cfg.rs:7-9`) (`crates/app/src/cli.rs:2241`, `:2320`; `CfgFiles::save` doc in `crates/driver/src/cfg.rs`). Working checkout, origin/omp2 and PR-only: the file format and precedence above are from the pinned working checkout; `ai_model_presets` exists only at PR head `d6f8897e`.

Why the installed binary is not a validator here: `omp config --help` (v1 19.4.2) lists `list|get|set|reset|path|init-xdg`, and `omp config path` printed `/Users/enverfrancisco/.omp/agent`, which is a v1 path. `omp config get ai_model_roles` returned `Unknown setting: ai_model_roles`, so the installed binary cannot read omp2 convars. Its `config.yml` is a v1 format; the pinned tree reads `config.cfg`. Do not use the installed binary for omp2 config validation.

Offline validation available: the parser and validator tests in the pinned tree (`crates/app/src/cli.rs:5664-5667`, `crates/driver/src/cfg.rs` tests near `:612-622`, `crates/con` tests) were not run locally, because local Rust builds are forbidden. They were run on BuildBuddy: `omp-catalog` (219 passed, including the five preset tests) and `omp-con` (73 passed), see Section 7.1. Exact-head CI for #861 is still in progress.

### 7.1 Executed omp2 preset and config contracts

The follow-up validation used a clean worktree at PR #861 head `d6f8897e7ce6a59663a5e9d03e1b1d6493e82265`. No local Rust compilation or production config changes were made.

| Remote command | Result | Evidence |
| --- | --- | --- |
| `OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial just remote remote-plain-test omp-catalog` | 219 tests passed, 0 skipped; all five preset tests passed | [BuildBuddy invocation](https://app.buildbuddy.io/invocation/3196bc82-1551-4625-b8a6-8103d493d67b); `/tmp/omp-preset-guide-remote-tests.log` |
| `OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial just remote remote-plain-test omp-con` | 73 tests passed, 0 skipped | [BuildBuddy invocation](https://app.buildbuddy.io/invocation/d4d9e614-0cc4-414f-b3ab-e379d22f2659); `/tmp/omp-preset-guide-con-tests.log` |

Remote CLI proof (same PR #861 head): a temporary recipe ran `omp config` against an isolated `OMP_CONFIG_DIR` and `HOME` in a temporary directory, with no provider request and no production configuration change. It passed 12 of 12 checks: the isolated global path; a typed role map persisting and reloading; thinking persisting and reloading; a preset Kv saved and reloaded; rejection of a numeric leaf and of an unknown thinking level, each leaving the saved preset intact; refusal of a project-scope preset definition; a project role map shadowing the global map whole; clearing the project map revealing the global roles; a reload skipping an invalid appended statement while keeping the valid preset; and both unset defaults. Invocation https://app.buildbuddy.io/invocation/25d8f7d8-4c06-488b-aea7-51bab335ec1a; log `/tmp/omp-preset-cli-proof.log`. The temporary recipe was removed afterwards, and the proof worktree is clean.

The preset contracts exercised saving, config replay, applying roles and thinking, preserving `:auto`, rejecting non-string leaves, rollback after a failed thinking write, role-storage scope, and reporting shadowed roles.

The console suite exercised multiline Kv parsing, validator vetoes, config dump/reload, and layered resolution. These are executed library contracts, not proof of an interactive picker or the proposed worker lifecycle.

For a concrete tested example, `presets::tests::a_saved_preset_round_trips_through_config_and_apply` executes:

```text
ai_model_roles {default anthropic/claude-sonnet-4-5 smol "openai/gpt-5-mini:auto"}
ai_default_thinking low
```

It calls `save_preset(ctx, "fast")`, reloads the saved config through `Source::Config`, changes the current roles and thinking, and calls `apply_preset(ctx, "fast")`. Assertions check both restored roles and `low` thinking. No provider request is made.

The illustrative `provider/model` example above is syntax guidance, not a model-availability check. The `omp config` CLI sequence above was executed remotely (Remote CLI proof). The interactive picker and the `/modelpreset` and `/preset` slash commands were not executed.

### 7.2 OMP v1: two distinct slash commands

The installed v1 binary is 19.4.2. Its native model presets and the installed preset plugin must not be treated as aliases or as the omp2 convar API.

| Surface | Owner | Store and scope |
| --- | --- | --- |
| `/modelpreset` | Native OMP v1 | Named `modelPresets` entries in config; captures `modelRoles` and `defaultThinkingLevel`. Save writes global config. Apply uses `modelRoleStorage`; shadowed settings are reported. |
| `/preset` | Installed `@ahrzb/omp-model-presets` 0.12.0 | Separate `model-presets.json` under the active agent directory. Replaces a complete role map at `session` (default), `project`, or `global` scope. |
| `ai_model_presets` | omp2 PR #861 | `config.cfg` Kv convar and library save/apply API; not v1's config schema or either slash-command implementation. |

Native v1 command examples (source-verified, not executed against the user's settings):

```text
/modelpreset list
/modelpreset save work
/modelpreset switch work
/modelpreset delete work
omp --preset=work
```

Plugin command examples (source-verified, not executed against the user's settings):

```text
/preset list
/preset current
/preset new work --scope session
/preset work --scope project
/preset default --scope project
/preset delete work
```

Native same-name presets are looked up whole from the highest owning layer, not merged. Invalid role selectors or thinking values are rejected when a preset is parsed. Native names start with a letter, followed by letters, digits, `_` or `-`.

Plugin role-scope precedence is session over project over global. Its names allow lowercase letters, digits, `.`, `_` and `-`, except reserved command words. It resolves every model before applying a preset. A role edit while selected updates its definition.

`/preset default --scope ...` restores that scope's saved base roles; it is not the native `/modelpreset delete` operation. Clearing a lower scope does not override an active higher scope. The plugin does not capture a separate global `defaultThinkingLevel`; its model strings may include `:thinking-level`.

Evidence: installed plugin `package.json` (name/version), `index.js:579` (registers `preset`), and its README command, scope, storage and base-restore sections. Native source: [`model-presets.ts`](https://github.com/blyzer/oh-my-pi/blob/main/packages/coding-agent/src/config/model-presets.ts) and [`builtin-modes.ts`](https://github.com/blyzer/oh-my-pi/blob/main/packages/coding-agent/src/slash-commands/builtin-modes.ts). Installed `omp --help` confirms `--preset=<value>`. No automatic migration or shared-store compatibility between these three implementations was established.

## 8. #861 and the ADR state (as of inspection)

- #861 is OPEN, BLOCKED, base `omp2`, head `d6f8897e7ce6a59663a5e9d03e1b1d6493e82265` (`feat/adr0057-p1-presets`), title "feat(catalog): model presets convar, validator and apply (ADR 0057 P1)". `gh pr view 861` at 2026-12-04T00:28:52Z reports `updatedAt` 2026-12-03T22:53:58Z and `mergeStateStatus` BLOCKED. The coordinator owns CI and merge events; this note does not claim it is merged.
- Ancestry: `git rev-list --left-right --count origin/omp2...origin/feat/adr0057-p1-presets` gives `1 4`, so the PR is 4 commits ahead of and 1 behind `origin/omp2`, with merge base `17d8b6baa2`.
- #869 is MERGED at 2026-12-04T00:16:23Z with merge commit `78d3587f9e6f50ba50de7d3f1a05fdb467ad943c` (ADR 0076 S0 sandbox rulings, docs only, per Section 2 pin). Local `HEAD` remains `17d8b6baa2`.
- ADR states used here: 0013 Implemented; 0052 Partially implemented; 0053 Partially implemented; 0057 Accepted, P1 not merged; 0071 Withdrawn; 0082 Proposed 2026-12-03 (review session), a proposal with no implementation.

## 9. Verification

No Rust build, test or lint was run (rule from the brief). Docs-scope checks, run from the repository root:

| Command | Result |
| --- | --- |
| `git status --short` | ` M AGENTS.md` before this note was added; this note is a new file |
| `git diff --stat -- AGENTS.md` | 1 file, 26 insertions, 4 deletions |
| `python3 scripts/check-editing-discipline.py` | exit 0: `editing discipline: no patch-script recipes in repo text` (PASS) |
| `python3 scripts/check-adr-bookkeeping.py --base origin/omp2 --merge-base` | exit 0, no output (PASS; no ADR changed) |
| `python3 scripts/check-adr-seals.py` | exit 0: `5 sealed row(s): 1 LIVE, 3 STALE, 1 UNKNOWN`. Pre-existing seal states, not caused by these edits (PASS on exit code; staleness reported) |
| `git fetch origin omp2`, `git fetch origin feat/adr0057-p1-presets` | fetched; tracking ref `origin/omp2` now `78d3587f`; `origin/feat/adr0057-p1-presets` `d6f8897e` |
| `gh pr view 861 --json ...`, `gh pr view 869 --json ...` | OPEN/BLOCKED and MERGED, as in Section 8 |
| `omp config --help`, `omp config path`, `omp config get ai_model_roles` (installed v1 19.4.2) | help printed; path `/Users/enverfrancisco/.omp/agent`; `Unknown setting: ai_model_roles` (observed, not a pass for omp2) |

Not run: `cargo` (any build, test or lint), `just test`, `just lint` (its Rust steps), `check-e2e-wiring` (no e2e file changed). Preset and config parser tests: run remotely on BuildBuddy (Section 7.1). The interactive `/modelpreset` and `/preset` commands and the proposed worker lifecycle were not executed.

## 10. Changed paths

- `AGENTS.md`: lines 594-595 (Working Style qualifier), lines 816-818 (existing parallelism bullet, clarified to independent tracks) and lines 830-849 (new `### Persistent vertical workers` subsection, inserted before `### Autonomous runs`). Net +26, -4.
- `docs/research/persistent-vertical-workers.md`: this note (new).
- Refs updated (not the checkout): `origin/omp2` tracking ref to `78d3587f`; `origin/feat/adr0057-p1-presets` from the PR branch. No commit, branch change, stash, reset, restore or checkout.

## 11. Remaining risks and blockers

- Option C is unsafe for parallel phases until the ADW global `ai_model` overwrite is removed (`production.rs:511-529`).
- Per-spawn effort is lost on revive (`revive.rs:127`); the class effort applies instead.
- ADR 0057 P1 presets depend on PR #861, which is BLOCKED with a moved base.
- The installed binary is v1, so it cannot validate omp2 config. The omp2 config and preset library tests pass remotely (Section 7.1); the end-to-end `omp config` CLI sequence passes remotely (Section 7.1).
- `ai_model_roles` and `ai_thinking` are project-settable, so a repository overlay can change roles and effort. Per-agent overrides are not.
- Owner decision needed (human, via the coordinator): whether option A is enough, or whether per-phase effort on revive and phase-level ADW models justify an ADR (C).
