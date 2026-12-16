# ADR partials closeout plan

Scope: the 26 rows of `docs/adr/STATUS.md` marked "Partially implemented", re-verified gap by gap, classified, and sequenced into one-PR slices.
omp2 pin: `origin/omp2` at `a8a081e99c` (#879, fetched 2026-12-06; 0 commits behind). Branch `docs/adr-partials-closeout-plan`, worktree `/private/tmp/omp-adr-partials-closeout`, tree clean before this file.
Upstream pin: none.

The main checkout (`~/repositories/oh-my-pi`, local `omp2` at `17d8b6baa2`) is 20+ commits behind the pin and was not used as evidence.

## 1. Result

125 gaps across 26 ADRs. Classes (defined in section 2): IMPL = implementable now, DESIGN = design question, OWNER = owner decision, EXT = externally blocked, CLOSED = already done in code (only a ledger correction remains).

| ADR | Subject | Header status | IMPL | DESIGN | OWNER | EXT | CLOSED | First move |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0001 | Four operating modes | accepted | 0 | 0 | 2 | 0 | 1 | A1; owner via 0039 (O-1) |
| 0006 | Host policy, sandbox stub | accepted | 0 | 1 | 1 | 1 | 1 | D17 |
| 0007 | Subagent filesystem isolation | accepted | 0 | 1 | 0 | 1 | 0 | D18 |
| 0014 | Command stream, binds | accepted | 0 | 1 | 0 | 0 | 0 | D4 |
| 0021 | Constrained sampling | accepted | 1 | 1 | 0 | 1 | 0 | B1, D19 |
| 0023 | Tiny model role | accepted | 0 | 1 | 0 | 0 | 1 | D5 |
| 0025 | `dyn` and code surfaces | accepted | 0 | 2 | 0 | 0 | 1 | A1, D6 |
| 0029 | AutoQA, `report_issue` | accepted | 0 | 2 | 0 | 0 | 0 | D7 |
| 0031 | Typed markup | accepted | 1 | 2 | 0 | 0 | 1 | C10, D8 |
| 0034 | Transcript protocol | accepted | 0 | 1 | 1 | 1 | 0 | A1, D9, O-10 |
| 0035 | Rust error discipline | accepted | 1 | 1 | 0 | 0 | 1 | D10 |
| 0036 | Python extensions | accepted | 0 | 3 | 0 | 0 | 1 | A1, D11 |
| 0038 | Stream rules Director | accepted | 2 | 0 | 0 | 0 | 0 | C2, C3 |
| 0039 | Remote control, factory | proposed | 0 | 0 | 4 | 0 | 2 | O-1 |
| 0040 | Remote build and test | proposed | 0 | 3 | 3 | 4 | 1 | D1, D3, O-2 |
| 0041 | Native surfaces over TSP | accepted | 2 | 0 | 3 | 0 | 0 | C11, C12, O-5 |
| 0043 | Native provider CLIs | proposed | 0 | 0 | 4 | 4 | 0 | O-3 |
| 0045 | envd responsibility boundaries | accepted | 3 | 1 | 3 | 1 | 1 | C5, C6, B2, D2, O-4 |
| 0046 | Recover v1 extensibility | accepted | 2 | 1 | 0 | 0 | 1 | C7, C8, D13 |
| 0047 | Agent build execution | accepted, conditions C1-C4 | 1 | 0 | 4 | 1 | 1 | C13, O-2 |
| 0048 | Schema and serialization | accepted, gate open | 4 | 2 | 0 | 1 | 0 | C4, D14 |
| 0049 | Tiered integration | accepted | 2 | 2 | 1 | 0 | 1 | C7, C9, D1, D2, O-6 |
| 0052 | One executor contract | proposed | 0 | 3 | 1 | 3 | 1 | A3, D15, O-7 |
| 0053 | Independent verdicts | proposed | 0 | 3 | 3 | 0 | 0 | D16, O-8 |
| 0056 | `/seance` consult | proposed | 0 | 0 | 0 | 4 | 1 | none buildable (P1 is external) |
| 0075 | Extension credential placement | accepted, conditions | 1 | 1 | 2 | 2 | 1 | C13, D1, O-9 |
| **Total** | | | **20** | **32** | **32** | **24** | **17** | |

Reading it: 20 gaps can be built now (12 slices C2-C13, plus the seal re-runs B1 and B2). 32 need a design decision first, so their first slice is doc-only. 32 wait on 11 owner questions that can go out as one round (section 5). 24 wait on something outside the repo (section 6). 17 are already done in code and only need their ledger line corrected (A1-A3).

Start with A1 (ledger truth), C4 (test-only protocol refusals, no design needed) and send the owner round in parallel: it unlocks the most gaps and blocks nothing else.

## 2. Classification rules

A gap gets the first gate that must clear before an implementer can open the PR.

- **EXT**: a prerequisite outside the repo and outside agent control: credentials or money for a live provider or live BuildBuddy run, a vendor CLI or service, a Windows, Linux or quiet-Mac host run, a repo-admin setting, upstream source, or an owner-supplied repository.
- **OWNER**: the ADR, STATUS or TASKS names an open owner question or acceptance gate, or the ADR header still reads `proposed` and no owner answer authorizes the slice. Agents may only record a provisional answer (AGENTS.md, Autonomous runs).
- **DESIGN**: intent is clear, shape is open (API, wire, placement, wording of an ADR amendment), no owner-only gate is cited. The first slice is doc-only: a structured review recorded under "Provisional answers"; code follows.
- **IMPL**: acceptance is already fixed by an accepted ADR or an answered owner question, the work is code-only, and it is provable with `just` checks.
- **CLOSED**: the code already does it; only the ledger line is wrong.

Grades in the register: **C** = coordinator re-read the source or ran the check; **S** = scout-read source with `path:line`, not re-read by the coordinator; **L** = ledger or ADR text only. Every S row needs its cited lines re-read as step 0 of its slice. `UNVERIFIED` marks a claim resting on absence of a hit.

Coordinator overrides of scout labels:

- Seal re-runs (0021-G1, 0045-G1) are IMPL, not EXT. `just remote ...` is the normal proof host; the executing agent still asks before using credentials it does not hold.
- 0043: ACP design Q14 is decided (`docs/adr/TASKS.md:247`, 2026-11-16); scouts called it open. The live gate is Q18, whose ratification box is unticked (`docs/adr/0043-native-cli-integration.md:203-206`).
- 0052-G1: O1 was answered by RO1 on 2026-11-16 (`docs/adr/TASKS.md:247`); the ADR (`0052:78`) and STATUS row still list it open.
- 0053-G6 was EXT (an unbuilt internal dependency); it is DESIGN with a dependency on the 0045 boundary.
- 0034-G1 was OWNER; the STATUS owner column reads decided, and the ADR requires an `ElasticSlots.tla` model before code, so it is DESIGN.
- 0006-G1 stays OWNER only to record that the 2026-10-04 deferral stands unless the owner reopens it; no work follows.
- For `proposed` ADRs (0039, 0040, 0043, 0052, 0053, 0056) production slices beyond what the owner already authorized wait for acceptance; doc-only slices do not.

## 3. Ordered slices

Order: ledger truth, then seals, then code that is ready, then design questions. Slices on disjoint crates can run in parallel; one agent owns each file.

### Phase A and B: ledger truth (doc-only) and seals

Each A slice updates the ADR `## Status in omp`, the STATUS row and the TASKS line together and must pass `just check-adr-bookkeeping`; sealed rows (0021, 0035, 0045) are edited only after their re-check so seal and text agree. Run `just adr-seals` before and after.

| Slice | Gaps | Change | Exit |
| --- | --- | --- | --- |
| A1 | 0001-G3, 0025-G2, 0031-G3, 0034-G3 text, 0036-G4 | 0001: ADW journals and resumes (`crates/driver/src/adw/mod.rs:265,271`, `adw/resume.rs:153-186`), session proto and `omp attach` exist. 0025: Bash consumes kitty passthrough (`crates/tools/src/shell.rs:20,935`). 0031: `layout!` never existed (the row already says so; no edit needed). 0034: TLC runs in CI (`.github/workflows/ci.yml:293-304`), not required. 0036: conformance CI exists (`ci.yml:308-311`), home is in-repo `extensions/`. | rows match code; bookkeeping check passes; no new STALE or malformed seal |
| A2 | 0006, 0023, 0035, 0040, 0041, 0045, 0046, 0047, 0049, 0056, 0075 text | 0006: eval nested-call scope is re-applied in the bridge task (`process.rs:997`), so the gap line is stale. 0023: the in-process generator is a future option (ADR 0023:51-60). 0035: owner asked to proceed 2026-11-30 (TASKS:123-128). 0056: S0-S4 wired. 0075: all slices in tree (ADR 0075:153). 0040: Step 2 tests exist (`crates/agent/tests/jobs.rs:2793,2814`), `DelegatedBackend` is in code. 0041: TASKS.md:325 open list (send, pickers, autocomplete, prefs) is built. 0045: no `crates/envd/src/github.rs`; reconnect is PR #822. 0046: item 3 step 3 done (TASKS.md:188). 0047: TASKS.md:88 branch name; `BuildExecutionPort` is rejected, not deferred (ADR 0047:113). 0049: no `GithubService` remains. | same |
| A3 | 0039, 0052, 0053, 0075 text | 0039: `omp attach --via` exists (SSH stream-local forward, `crates/app/src/attach_cmd.rs:31-42`; tests `crates/app/tests/attach_client.rs:95`, `crates/e2e/tests/p16_observe_over_ssh.rs`), the `0039:37` inventory row ("not journaled, no resume") is stale because ADW journals and resumes, header is `proposed`; drop "UNVERIFIED TLS and fleet" (both checked: `crates/rpc/src/tls.rs:23` has no caller, no `crates/fleet`). 0052: O1 answered by RO1. 0053: scope the "accepted on claim" wording to native Agent phases (ADW prompt phases are gated, `crates/driver/src/adw/production.rs:1033-1049`). 0075: the STATUS question on `omp ext grant` credential flags is answered. | same |
| B1 | 0021-G1 | Re-run the row's re-check (`just remote remote-plain-test omp-tool`, then `omp-ai`), refresh the seal. Seal is STALE since `698f2bb784`: `crates/tool/src/registry.rs` and `crates/tool/tests/contracts.rs` changed. | `just adr-seals` reports 0021 CURRENT |

### Phase C: build now (one PR each)

| Slice | Gaps | Owning files | Acceptance (observable) | Proof | Size | Needs |
| --- | --- | --- | --- | --- | --- | --- |
| C1 | withdrawn | none | Withdrawn: 0006-G2 is closed in code. Each bridge task re-applies the captured invocation scope (`crates/envd/src/eval/process.rs:741`, `:994-997`), and `cell_nested_calls_run_in_the_invocations_write_scope` (`:2655`) asserts it. The ledger correction is in A2. | n/a | n/a | n/a |
| C2 | 0038-G2 | `crates/agent/src/directors/stream_rules.rs` | Incremental escape-aware JSON-string decoder. Property test: decoded text equals `serde_json` for random byte splits, including `\uXXXX` surrogate pairs split across fragments. | `just test-pkg omp-agent` | M | none |
| C3 | 0038-G1 | same | `Watch::fragment` feeds `ToolArgs` bytes through C2 and the DFA; a pattern inside a tool-argument string interrupts before `call_ready`. Named test; `tool_scope_and_path_gate_use_decoded_json_string_values` still passes. Non-goals: path-gate semantics. | `just test-pkg omp-agent`; real-PTY only if redirect timing is user-visible | M | C2 |
| C4 | 0048-G1, G2, G4, G5 | `crates/envd/src/server/tests/protocol.rs`, `crates/envd/src/server/runtime.rs` | Tests T1/T2 (foreign `protocol_major` refused, higher `protocol_minor` refused, lower negotiates down), DA4 (empty `workspace_id` or `server_epoch` refused by `validate_document_authority`, `runtime.rs:541`; add the check in this PR if absent), T5 (`require_ownership`, `runtime.rs:475-485`), T6 (symlinked root accepted, different canonical path refused). Non-goals: Windows T8, injectable timeout (D14). | `just test-pkg omp-envd` | M | none |
| C5 | 0045-G5 | `crates/env` | Tag the Cancel grant with the connection epoch and clear it atomically on loss; test: a grant from connection N is dropped on N+1, using the scripted connectors of `crates/env/tests/reconnect.rs`. Non-goals: Stdin class and queued-invoke drop (owner O-4). Re-slice if O-4 changes cancel semantics. | `just remote remote-plain-test omp-env` | S-M | none |
| C6 | 0045-G8 | `crates/envd/src/lib.rs` (`connect_peer`), tests | A reconnect test through the production daemon route on macOS. | `just check-pkg omp-envd`, omp-env | M | C5 |
| B2 | 0045-G1 | seal | Re-run the seal re-check at the new tip and refresh it. Seal is STALE since `240017ea20` (`crates/driver/src/headless/kernel.rs`, `crates/env/tests/reconnect.rs` changed). | `just adr-seals` CURRENT | S | C5, C6 |
| C7 | 0046-G1, 0049-G5 | `crates/contract` (`HOOK_EVENTS`), `plugin_hooks` default render arm, `docs/py/05-hooks.md`, file-count fixture | A hook event with no hand-written arm renders from `HOOK_EVENTS`; docs catalog and fixture agree (a drift test fails if they diverge). | `just test-pkg omp-contract`, `just check-extensions` | S-M | none |
| C8 | 0046-G2 | `crates/driver/src/discovery` (skills) | Skill sources become a static provider table like `rules.rs:153-177`; existing skill-discovery tests pass unchanged plus one test enumerating the table. | `just test-pkg omp-driver` | S-M | none |
| C9 | 0049-G4 | `crates/ext`, `omp ext grant` | `omp ext grant` re-issues successfully after an edit to an extension source file and records the new digest. | `just test-pkg omp-ext` | S | none |
| C10 | 0031-G4 | `crates/macros` | Read `dom.rs:290,302`; compile-fail case: a block element inside text is rejected with the existing error. Add a dev-only compile-fail harness if none exists. | `just test-pkg omp-macros` | S-M | none |
| C11 | 0041-G1 | `crates/chat/src/tsp.rs`, `crates/chat/src/host.rs` (`present_tsp`) | When hello advertises `aside`, the prefs sheet docks in the layer region; without it the cover path is unchanged. Protocol tests for both; real-PTY proof on a Tern host before STATUS moves (AGENTS.md TUI rule); the PR names the host. | `just test-pkg omp-chat` plus PTY | M | Tern host for PTY |
| C12 | 0041-G5 | `docs/adr/0034-*.md` | Dated amendment: TSP surfaces present the same blocks and do not change the protocol; 0034 row updated. Owner reviews the ADR edit. | bookkeeping check | S | none |
| C13 | 0047-G7, 0075-G6 | none (verification-only) | Run `just test-pkg` for `omp-exec` and `omp-envd` on the vendor removal and the `ExecHost` move separately (C4 of ADR 0047); run the full `omp-e2e` suite and the full-kernel credential-store test on macOS; record pass or fail in the ADRs' Status in omp. Code only if a run fails. | the named runs | S | macOS host |

Parallel tracks (disjoint ownership): agent (C2, C3), envd server tests (C4), env (C5, C6), contract and py docs (C7), driver discovery (C8), ext (C9), macros (C10), chat and tui (C11).

### Phase D: design first (each starts with doc-only step n.0: structured review, recorded as provisional)

| Slice | Gaps | Question to settle, then the code slice |
| --- | --- | --- |
| D1 | 0040-G5, 0040-G6, 0075-G4, 0049-G3 | One tool name for `exec/describe`, mounted on the envd extension route so `DelegatedBackend::describe` round-trips (`crates/driver/src/delegated_backend.rs:42`); then cancel test (`:365-387`). Unblocks 0049 Phase 4. |
| D2 | 0045-G6, 0049-G2 | Move the sandbox probe (`crates/driver/src/cleanse/production.rs:201`) behind an `omp-contract` trait implemented by envd; exit: no `omp_envd::` path in `crates/driver/src`. |
| D3 | 0040-G4 | Route ADW remote phases through `omp_exec::place` (`crates/driver/src/adw/remote.rs:83` uses its own eligibility). |
| D4 | 0014-G1 | One RPC verb that runs a console line through the local parser (`crates/app/src/rpc_mode.rs:934-952`); test bind, toggle, alias parity with a local console. |
| D5 | 0023-G2 | Which chore the `tiny` role serves next (candidate: subagent result description, `crates/tools/src/task.rs`). |
| D6 | 0025-G1, 0025-G3 | Eval `dyn(name, args)` over the same path as `crates/shell-builtins/src/dyn.rs`; narrow ADR 0025 to kitty-only or build sixel. |
| D7 | 0029-G1, 0029-G2 | Define misattribution; decide whether the consent lease (`crates/driver/src/telemetry_upload.rs:123`) is the enable gate or a convar is added. |
| D8 | 0031-G1, 0031-G2 | Grammar for runtime `{#if}` (then `{#each}`, `{@render}`) in `crates/tui/src/markup.rs`; web projection has no consumer, lowest priority. |
| D9 | 0034-G1 | Geometry full, compact, pulse, hidden: model in `ElasticSlots.tla` first; TUI change needs real-PTY proof. |
| D10 | 0035-G1, 0035-G2 | Typed-source redesign of remaining `error-str-payload` sites (baseline `tools/lintx/baselines/error-formatting.toml`); tools boundary sites carry `lintx-allow` markers (PR #954, 2026-12-10), so they do not change with envd; each PR lowers the baseline with `just lintx-ratchet-update`. Batch by enum. |
| D11 | 0036-G1, G2, G3 | Route env or `worker:<name>` placed devices to their site (rows default to host, `crates/envd/src/exthost/extensions.rs:862`); then scoped env handles and spill, in that order. |
| D12 | withdrawn | 0039-G3 is closed: `omp attach --via` exists (see A3). |
| D13 | 0046-G3 | Ledger of the remaining envd periphery, then move one non-authority module. |
| D14 | 0048-G3, 0048-G7 | Injectable handoff timeout (`runtime.rs:342,346`) then T3/T4; client-compatibility rule for gateway Hello (`crates/rpc/src/hello.rs:38`). |
| D15 | 0052-G4, G5, G6 | Settle the "Not yet specified" lists (ADR 0052:81-84), then requirement-to-policy mapping, router module, native executor capabilities. No production code while the ADR is proposed. |
| D16 | 0053-G4, G5, G6 | Doc-only: `VerificationIR` field list and relation to `CheckOutcome`, `GateVerdict`, `EvidenceRecord` (owner chose the type 2026-12-03, OQ-17); `Verdict` wire form, `NeedsHuman`, acceptance TOML; S4 macOS enforcement needs the 0045 boundary. |
| D17 | 0006-G3 | Route LSP `workspace/applyEdit` and DAP edits through `WriteScope` (path UNVERIFIED). |
| D18 | 0007-G2 | Path-overlap refusal when a second isolated child patch touches an integrated path (`crates/envd/src/workspace/operations/merge_tests.rs`). |
| D19 | 0021-G3 | Amend ADR 0021 point 4 to lowering-time (`Registry::advertise`), recorded as a dated amendment. |

Suggested order inside D: D1, D2, D3 (execution cluster, unblocks 0049), D14, D10, D11, D16, D15, D19, then the rest.

## 4. Slice dependencies

C2 before C3. C5 and C6 before B2. D1 before 0040-G6. 0036-G1 before G2 and G3. D2 is the same change as 0045-G6 and 0049-G2; C7 is the same change as 0046-G1 and 0049-G5; D1 covers 0040-G5, 0049-G3 and 0075-G4. The owner answer O-4 may change C5.

## 5. Owner round (one batch, 11 questions, 32 gaps)

| Q | Question | Unlocks |
| --- | --- | --- |
| O-1 | Accept ADR 0039; answer Q1-Q3 (daemon host), Q2 and Q12 (device auth, mandatory TLS), Q7-Q9 (ledger, `omp-fleet` shape, version skew) | 0039-G1, G2, G4, G5; 0001-G1, G2 |
| O-2 | ADR 0040 D1 and D4 (accept the producer), relief threshold (0040:1617), what counts as "C1 accepted", whether `omp jobs attach` keeps refusing and `remote_build` stays offered, reading of C2 | 0040-G1, G3, G8; 0047-G2, G3, G4, G5 |
| O-3 | Ratify design Q18 (extension-supplied argument vector); Antigravity bridge and Claude Code licence | 0043-G1, G2, G6, G7 |
| O-4 | Ratify the 2026-12-02 reconnect rules; Stdin control or data; queued-invoke drop on saturation (`docs/adr/TASKS.md:137-139`) | 0045-G2, G3, G4 |
| O-5 | ADR 0041 phase 4, per item: `flow` surface, `set_stylesheet` caller, `TERN_BLOB_DIR` (`TASKS.md:326`) | 0041-G2, G3, G4 |
| O-6 | ADR 0049 Phase 1: counting method decided 2026-12-07; landed set kept 2026-12-10 (292 on the convention of record, 293 root-included), X not reverted (PR #951, recount `docs/audits/adr0049-phase1-recount-below-root-2026-12-10.md`). Count convention decided 2026-12-10: root not counted. Candle default (D3.7): accepted 2026-12-10, keep heavy local features opt-in | 0049-G1 |
| O-7 | ADR 0052 O2: router in `omp-driver` or a new crate; accept 0052 | 0052-G2 |
| O-8 | ADR 0053 O1 (unverified by default), O2 (what counts as independent), O3 (EGM dependency) | 0053-G1, G2, G3 |
| O-9 | ADR 0075: ratify `PlacementBinding.client` hook; PR #738 questions (manifest request grammar, `url` in `omp-ext`) | 0075-G3, G5 |
| O-10 | ADR 0034: retire `CL_RESIZE_POLICY` (`crates/chat/src/settings.rs:80`) or record it as a legacy escape hatch; additive-only convar rule applies | 0034-G2 |
| O-11 | ADR 0006: reaffirm the deferral of per-call admission and nested-call hooks | 0006-G1 |

## 6. Externally blocked, by prerequisite

| Prerequisite | Gaps |
| --- | --- |
| Live provider credentials and cost | 0021-G2, 0056-G2, G3 (then G4, G5 are sequenced behind P1), 0043-G8 |
| Vendor CLIs with accounts | 0043-G3, G4, G5, 0052-G3 (Codex) |
| Live BuildBuddy run and stored account | 0040-G2, G10, 0047-G6, 0075-G7; 0040-G7 needs a remote run or Linux host |
| Quiet-host Mac measurement plus owner answer to R0 | 0040-G9 |
| Windows host | 0045-G7, 0048-G6 |
| Linux host | 0075-G2 |
| Repo-admin setting (`tla_model` required check, `.github/workflows/ci.yml:294`) | 0034-G3 |
| Vendor sandbox service (E2B or Vibemon) | 0052-G7 |
| Upstream source (`vmon.ts` in can1357/oh-my-pi) | 0052-G8 |
| Owner-supplied repository (OVNFS, `TASKS.md` OVNFS entry (ADOPTED opt-in, ADR 0071 amendment 2026-12-14)) | 0007-G1 |
| Remote, container or VM target | 0006-G4 |

## 7. Gap register

Class, grade, state at the pin, evidence, then slice or gate. IDs are `ADR-Gn`; duplicates point to the owning row.

### 0001
- 0001-G1 OWNER S: network (TLS) session attach is unwired; `omp attach` is local or over an SSH forward (`--via`, `crates/app/src/attach_cmd.rs:28-62`), the TLS acceptor `Acceptor` (`crates/rpc/src/tls.rs`) has no caller outside `crates/rpc`. Same as 0039-G2. O-1.
- 0001-G2 OWNER S: no `crates/fleet`; `docs/adr/TASKS.md:237`. Same as 0039-G5. O-1.
- 0001-G3 CLOSED C: ADW appends `RunRecord::Uncertain` and `Halt` (`crates/driver/src/adw/mod.rs:265,271`) and resumes (`adw/resume.rs:153-186`); session proto (`crates/proto/proto/omp/session/v1/session.proto:16-37`) and `omp attach` exist. A1.

### 0006
- 0006-G1 OWNER S: per-call admission and nested-call hooks deferred by decision (`docs/adr/0006-host-policy-sandbox-stub.md:98-112,158`). O-11.
- 0006-G2 CLOSED C: nested calls run in the invocation's scope. `run_cell` captures it at `process.rs:741`, and each bridge task re-applies it with `scoped(task_scope, …)` (`:994-997`). Test at `:2655`. Runtime not run. The scout's bug claim was disproved on re-read. A2.
- 0006-G3 DESIGN S: LSP `applyEdit` and DAP writers not routed through `WriteScope` (ADR 0006:160; code path UNVERIFIED). D17.
- 0006-G4 EXT S: minimized remote stub deferred to 0039 (ADR 0006:150,174).

### 0007
- 0007-G1 EXT S: only clonefile and FICLONE with copy fallback (`crates/envd/src/workspace/operations.rs`); OVNFS adopted as opt-in (ADR 0071 amendment 2026-12-14); slices OV1-OV4 in `TASKS.md` not started.
- 0007-G2 DESIGN S: P3 parallel isolated ADW workspaces and conflict detection not started (`TASKS.md:235`); needs ADR 0051 (accepted 2026-12-02). D18.

### 0014
- 0014-G1 DESIGN S: no console-line verb; `set_con` runs one assignment (`crates/app/src/rpc_mode.rs:934-952`); `ControlCommand` has none (`session.proto:163-230`). D4.

### 0021
- 0021-G1 IMPL C: seal STALE since `698f2bb784` (`just adr-seals`). A scout cited a different seal commit; the row at the pin is sealed `698f2bb784`, 2026-12-02. B1.
- 0021-G2 EXT S: no codec exercised against a live provider (ADR 0021:78).
- 0021-G3 DESIGN S: ADR point 4 says declaration-time, code refuses at `Registry::advertise` (ADR 0021:54,74). D19.

### 0023
- 0023-G1 CLOSED S: in-process generator is a future option by amendment (ADR 0023:51-60,75).
- 0023-G2 DESIGN S: only speech rewriting has a caller (ADR 0023:62-74; `crates/catalog/src/selection.rs:176,460`). D5.

### 0025
- 0025-G1 DESIGN S: no `dyn` in the Eval prelude (only a docstring, `crates/py/python/omp_rpc/client.py:1442`). D6.
- 0025-G2 CLOSED C: Bash consumes kitty passthrough (`crates/tools/src/shell.rs:20,935`). A1.
- 0025-G3 DESIGN S: sixel neither emitted nor parsed (`crates/shell-builtins/src/graphics.rs:1-11`). D6.

### 0029
- 0029-G1 DESIGN S: no misattribution filter (ADR 0029:31,47; absence UNVERIFIED beyond grep); review surface `crates/app/src/grievances_cmd.rs`. D7.
- 0029-G2 DESIGN S: no AutoQA enable gate; guidance injected when tools are enabled (`crates/driver/src/headless/kernel.rs:4207-4215`). D7.

### 0031
- 0031-G1 DESIGN S: no `{#if}`, `{#each}`, `{@render}` in runtime markup (ADR 0031:53-67; `crates/tui/src/markup.rs`). D8.
- 0031-G2 DESIGN S: no web or remote-inspector projection; no consumer. D8.
- 0031-G3 CLOSED S: `layout!` never existed (ADR 0031:34 names it). A1.
- 0031-G4 IMPL S: misplaced-child errors exist (`crates/macros/src/dom.rs:290,302`), no compile-fail harness found. C10.

### 0034
- 0034-G1 DESIGN S: no full, compact, pulse, hidden geometry (ADR 0034:63-72; UNVERIFIED beyond grep). D9.
- 0034-G2 OWNER S: `CL_RESIZE_POLICY` is user-visible (`crates/chat/src/settings.rs:80`, read at `crates/app/src/chat_cmd.rs:1242`). O-10.
- 0034-G3 EXT S: `tla_model` runs (`ci.yml:293-304`) but is not required (`:294`); ADR text saying no TLC invocation is stale (A1).

### 0035
- 0035-G1 DESIGN S: `error-str-payload` sites remain (baseline: envd 46, tools 6, exec 2, grep 3, core 1). D10.
- 0035-G2 IMPL S: six tools sites that envd constructs or matches change with envd (`TASKS.md:126`). D10, same PR as G1.
- 0035-G3 CLOSED S: owner asked to proceed 2026-11-30; exceptions stay visible (`TASKS.md:123-128`).

### 0036
- 0036-G1 DESIGN S: env and `worker:<name>` placement unproved; rows default to host (`crates/envd/src/exthost/extensions.rs:862`; UNVERIFIED absence of routing). D11.
- 0036-G2 DESIGN S: scoped env handles unproved (`crates/py/python/omp/env.py:654`). D11 after G1.
- 0036-G3 DESIGN S: spill for off-host device bodies unproved (`crates/envd/src/worker.rs:4622` covers control results only). D11 after G1.
- 0036-G4 CLOSED S: conformance CI exists (`ci.yml:308-311`). A1.

### 0038
- 0038-G1 IMPL S: `Watch::fragment` returns `Pass` for `ToolArgs` (`crates/agent/src/directors/stream_rules.rs:998-1001`), matching only at call-ready (`:939-993`). C3.
- 0038-G2 IMPL S: no incremental JSON-string decoder; `collect_json_strings` walks a parsed value (`stream_rules.rs:471-479`). C2.

### 0039 (proposed)
- 0039-G1 OWNER S: Open resume and fork unimplemented (`crates/serve/src/session.rs:894,897-907`); needs R4 and acceptance. O-1.
- 0039-G2 OWNER S: TLS listener R3b unwired (`crates/rpc/src/tls.rs:23`). O-1.
- 0039-G3 CLOSED C: `omp attach --via <ssh-alias>` is implemented over a native SSH stream-local forward (`crates/app/src/attach_cmd.rs:31-42,62`; commits `a2f0fc4d5b`, `f9071a49f5`; tests `crates/app/tests/attach_client.rs:95`, `crates/e2e/tests/p16_observe_over_ssh.rs`). The scout's "no `--via` hit" grep missed it. A3.
- 0039-G4 OWNER S: daemon sessions R4 not started (ADR 0039:766-769). O-1.
- 0039-G5 OWNER S: fleet F1-F4 not built. O-1.
- 0039-G6 CLOSED S: R2 Submit, Approve, AnswerUi served (`crates/serve/src/session.rs:410,423,437`). A3.

### 0040 (proposed)
- 0040-G1 OWNER S: Execution producer exists (`crates/driver/src/remote_build.rs:273`), off by default (D1, D4: ADR 0040:2170,2173). O-2.
- 0040-G2 EXT S: no live kill-and-resume run (`crates/agent/src/jobs.rs:1669`).
- 0040-G3 OWNER S: gate tests exist (`crates/agent/tests/jobs.rs:2793,2814`) against TASKS.md:248; acceptance needs a passing run. A2, O-2.
- 0040-G4 DESIGN S: ADW remote bypasses `place()` (`crates/driver/src/adw/remote.rs:83`). D3.
- 0040-G5 DESIGN S: `exec/describe` not mounted (`crates/driver/src/delegated_backend.rs:42`). D1.
- 0040-G6 DESIGN S: delegated cancel reports Failed while the route is absent (`delegated_backend.rs:365-387`). D1.
- 0040-G7 EXT S: three remote envd lifecycle tests fail, cause undiagnosed (`docs/audits/remote-verification-trial.md:194-200`).
- 0040-G8 OWNER S: relief threshold unset (`TASKS.md:90`). O-2.
- 0040-G9 EXT S: no valid quiet-host run (ADR 0040:1851-1852).
- 0040-G10 EXT S: warm wall time unjudgeable without a warm-state backend.
- 0040-G11 CLOSED S: vendor crates and constants gone (`crates/exec-reapi/src/profile.rs:121-129`). A2.

### 0041
- 0041-G1 IMPL S: `aside` docking absent (`crates/chat/src/tsp.rs:37-38` constants only). C11.
- 0041-G2 OWNER S: no production `flow` surface (`TASKS.md:326`). O-5.
- 0041-G3 OWNER S: `Surface::set_stylesheet` (`tsp.rs:311`) has no production caller. O-5.
- 0041-G4 OWNER S: `TERN_BLOB_DIR` unread. O-5.
- 0041-G5 IMPL S: ADR 0034 has no TSP amendment. C12.

### 0043 (proposed)
- 0043-G1 OWNER S: Antigravity profile; Q18 gate plus bridge prerequisite. O-3.
- 0043-G2 OWNER S: Claude Code profile; Q18 plus licence question. O-3.
- 0043-G3 EXT S: Codex ACP exits 1 and 2 unmet at the Phase 4 check (tip `3dba669808`).
- 0043-G4 EXT S: network isolation unverified for dsh, Devin, Grok.
- 0043-G5 EXT S: opt-in real-CLI tests (CLI-7) not started.
- 0043-G6 OWNER S: Q18 ratification box unticked (ADR 0043:203-206). O-3.
- 0043-G7 OWNER S: dsh, Devin, Grok profiles are still Rust, not extension manifests. O-3.
- 0043-G8 EXT S: Codex feasibility U2-U5 need a live server.

### 0045
- 0045-G1 IMPL C: seal STALE since `240017ea20`. B2.
- 0045-G2 OWNER S: reconnect rules need ratification (`TASKS.md:137-139`). O-4.
- 0045-G3 OWNER S: Stdin as control fails the whole route on burst (`TASKS.md:139`). O-4.
- 0045-G4 OWNER S: queued-invoke drop and Cancel behaviour on saturation (`TASKS.md:139`). O-4.
- 0045-G5 IMPL S: Cancel grant not ordered against link clear on loss. C5.
- 0045-G6 DESIGN S: driver names the envd sandbox probe (`crates/driver/src/cleanse/production.rs:201`). D2.
- 0045-G7 EXT S: Windows cfg branches unexercised.
- 0045-G8 IMPL S: no reconnect test through the `connect_peer` daemon route. C6.
- 0045-G9 CLOSED S: no `crates/envd/src/github.rs`; `forge_url.rs` and `forge_adapter/` present. A2.

### 0046
- 0046-G1 IMPL S: `HOOK_EVENTS` exists (`crates/contract/tests/hook_catalog.rs:15-210`); default-arm routing, docs, fixture open. C7.
- 0046-G2 IMPL S: skills discovery imperative; context providers already static (`crates/driver/src/discovery/rules.rs:153-177`). C8.
- 0046-G3 DESIGN S: envd periphery remainder unlisted. D13.
- 0046-G4 CLOSED S: items 1, 2, 4 landed. A2.

### 0047
- 0047-G1 CLOSED S: remote composition refuses unless `sv_exec_accepted` (`crates/driver/src/exec_composer.rs:99,621`). A2.
- 0047-G2 OWNER S: what counts as "C1 accepted" (ADR 0047:162). O-2.
- 0047-G3 OWNER S: `omp jobs attach` refusal and `remote_build` offering (`exec_composer.rs:939`). O-2.
- 0047-G4 OWNER S: C2 stage 2 `JobOwner::RemoteExecution` not started. O-2.
- 0047-G5 OWNER S: remote-by-default blocked; default `LocalOnly` (`crates/driver/src/adw/remote.rs:71`). O-2.
- 0047-G6 EXT S: warm-state backend not composed (ADR 0047:170).
- 0047-G7 IMPL S: C4 verification of vendor removal and `ExecHost` move (ADR 0047:166). C13.

### 0048
- 0048-G1 IMPL S: DA5 protocol-compat refusal untested (T1, T2; `crates/envd/src/server/tests/protocol.rs:2014` nearby). C4.
- 0048-G2 IMPL S: DA4 empty hello identity refusal unpinned (`runtime.rs:541`). C4.
- 0048-G3 DESIGN S: DA7 handoff bound not injectable (`runtime.rs:342,346`). D14.
- 0048-G4 IMPL S: DA8 `require_ownership` untested (`runtime.rs:475-485`). C4.
- 0048-G5 IMPL S: DA2 symlinked root untested (`protocol.rs:2066`). C4.
- 0048-G6 EXT S: T8 Windows parity (`runtime.rs:466-482`).
- 0048-G7 DESIGN S: gateway Hello ignores its request (`crates/rpc/src/hello.rs:38`). D14.

### 0049
- 0049-G1 OWNER L: Phase 1 recorded at 292 (root not counted; 293 root-included), under the 300 budget; owner 2026-12-10: keep the landed set, X not reverted. Measured at `49ae1f1dd5`: `omp-exec-ssh` 292, `omp-exec-local` 193 (PR #951, `docs/audits/adr0049-phase1-recount-below-root-2026-12-10.md`). Count convention decided 2026-12-10: root not counted. Candle default (D3.7): owner accepted 2026-12-10, keep heavy local features opt-in. O-6.
- 0049-G2 DESIGN S: same as 0045-G6. D2.
- 0049-G3 DESIGN S: same as 0040-G5. D1.
- 0049-G4 IMPL S: path-grant re-issue after an extension source edit untested. C9.
- 0049-G5 IMPL S: same as 0046-G1. C7.
- 0049-G6 CLOSED S: GitLab T2 and in-core github.rs removal done. A2.

### 0052 (proposed)
- 0052-G1 CLOSED C: O1 answered by RO1 (`TASKS.md:247`). A3.
- 0052-G2 OWNER S: O2 router location (ADR 0052:79). O-7.
- 0052-G3 EXT S: P0 real Codex task needs the Codex CLI and credentials.
- 0052-G4 DESIGN S: delegated phases run STRICTEST and DenyAll (`crates/driver/src/delegated_host.rs:19`). D15.
- 0052-G5 DESIGN S: no router or assignment layer (ADR 0052:81-84). D15.
- 0052-G6 DESIGN S: native `run_child` returns a string, no events. D15.
- 0052-G7 EXT S: MicroVM backend needs vendor sandbox access.
- 0052-G8 EXT S: harness-as-host needs upstream `vmon.ts`.

### 0053 (proposed)
- 0053-G1 OWNER S: O1 default for native Agent phases (ADW prompt phases already gated, `crates/driver/src/adw/production.rs:1033-1049`). O-8.
- 0053-G2 OWNER S: O2 independence (`crates/journal/src/runlog.rs:148`). O-8.
- 0053-G3 OWNER S: O3 EGM dependency. O-8.
- 0053-G4 DESIGN S: `VerificationIR` has no fields or wire form (ADR 0053:70-81; owner OQ-17, `TASKS.md:250`). D16.
- 0053-G5 DESIGN S: `Verdict` wire form, `NeedsHuman`, acceptance TOML unspecified (ADR 0053:66-69). D16.
- 0053-G6 DESIGN S: S4 macOS PASS needs EnvD-owned scoped execution enforcement. D16.

### 0056 (proposed)
- 0056-G1 CLOSED S: S0-S4 wired (`crates/journal/src/lib.rs:243`, `crates/driver/src/consult.rs`, `cl_seance_enabled` default false).
- 0056-G2 EXT S: O2 needs a live cached-token measurement.
- 0056-G3 EXT S: P1 spike needs a live provider.
- 0056-G4 EXT S: P2 estimator waits on P1.
- 0056-G5 EXT S: P3 wiring waits on P2; O4 open.

### 0075
- 0075-G1 CLOSED S: S-amend and S0-S5 in the tree (ADR 0075:153).
- 0075-G2 EXT S: D12 proof skips off macOS (`crates/e2e/tests/p9_extension_isolation.rs:27`).
- 0075-G3 OWNER S: `PlacementBinding.client` hook ratification (`TASKS.md:469`). O-9.
- 0075-G4 DESIGN S: same as 0040-G5. D1.
- 0075-G5 OWNER S: PR #738 questions. O-9.
- 0075-G6 IMPL S: full `omp-e2e` and credential-store test not run (ADR 0075:177-184). C13.
- 0075-G7 EXT S: live BuildBuddy run with a stored account.

## 8. Method, limits, spend

Commands run: `git fetch origin omp2`; `python3 scripts/check-adr-seals.py` (5 sealed rows: 1 LIVE, 3 STALE, 1 UNKNOWN; of the partial rows 0021 and 0045 STALE, 0035 LIVE); reads and greps of STATUS.md, TASKS.md, ADR headers, `process.rs`, `adw/mod.rs`, `shell.rs`. Not run: builds, tests, any `just` recipe, real-PTY, remote runners. Every verdict is a source read at the pin, not a run.

Coordinator re-verified (grade C): 0001-G3, 0006-G2 (scout claim disproved; closed), 0021-G1, 0025-G2, 0045-G1, 0052-G1, the ADR header statuses, the 0043 Q14 and 0049 "method first" rulings. Everything else is scout-reported and graded S.

Scout runs (read-only, 11 total): wave 1 (5 runs) was discarded because the shared context never reached the scouts and they read the stale main checkout at `17d8b6baa2` with their own vocabulary. Wave 2 re-ran with self-contained briefs and a canary check (`crates/ai/src/codec/search_hackernews.rs`, present only at the pin): Foundations, RemoteExec, EnvdExt, VerdictSchema delivered. The Interface track returned an empty report, so it was re-run once with `minItems` constraints (V3Interface) and delivered. Known scout defects found and corrected here: a wrong seal commit for 0021, Q14 treated as open, one externally-blocked label on a plain seal re-run, a false 0006-G2 bug (the code already re-scopes bridge tasks), and a false 0039-G3 (`omp attach --via` exists). Found on re-read in Step 2. Any S row whose claim is an absence (a grep with no hit) is UNVERIFIED until its slice re-reads it. Cost by the progress counters was roughly 1 to 2 USD in total (unaudited); durations 3 to 18 minutes per run.

What would change this plan: an owner answer in section 5 reclassifies its gaps; a failed re-read of any S row's cited lines demotes that row to UNVERIFIED.

## 9. Next

- ADR: no new ADR. Doc-only amendments are A1-A3, C12, D19 and the D-step-0 provisional answers.
- First slice to open: A1, then C4. Send the owner round (section 5) now.
