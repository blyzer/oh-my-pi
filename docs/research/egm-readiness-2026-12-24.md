# EGM implementation-readiness check of seven planned slices (2026-12-24)

The owner asked for an Elephant-Goldfish (EGM) check of the slices that the council named as "next" on 2026-12-16. This note records what the reviewers found. It changes no decision.

## Method and limits

- **Reviewers:** seven runs of the `egm-implementation-readiness` agent, one per slice, each in a fresh context.
- **Route:** every run was dispatched on `anthropic/claude-opus-5-5`. All seven are Anthropic-route reviews. They are not independent of each other or of the authoring model.
- **Personas:** only the implementation-readiness persona ran. This is not a full council round.
- **Tree:** `7584ce81dc` on `lp2-stored-account` (the same commit as `origin/omp2` that day). The reviewers read files and ran read-only git commands. No build and no test ran.
- **Question:** could a developer start the slice today from the written text, with every prerequisite met in the tree?
- **Verdict words:** READY, READY-AFTER-FIXES (text fixes only, no missing decision), NOT-READY (a decision, a prerequisite or an owner answer is missing).
- **What the coordinator checked afterwards:** the commits the reviewers named for the ledger corrections below are ancestors of `7584ce81dc`, and the files they named exist. The other `path:line` cites are the reviewers' and were not re-read.
- **Brief delivery fault:** the shared brief (the question, the read-only rule and the answer format) did not reach every reviewer. Three of the seven said so (0058 X1, 0066 S1, 0070 B0). One recovered the brief from the session archive, and two used their own section headings. The slice text in each reviewer's own task did arrive. No reviewer changed a file: the working tree was checked after the runs.
- Two reviewers (0066 S1, 0070 B0) gave their verdict word only when asked a second time.

## Results

| Slice | Verdict | Blocking | First step |
|---|---|---|---|
| ADR 0064 S2, Director without the judge | READY-AFTER-FIXES | none; 4 text fixes | `thinking_efforts` on `RouteFacts` and `bind_holders` in `crates/contract/src/director.rs` |
| ADR 0039 Q10b-S1, effect records in the run journal | READY-AFTER-FIXES | none; 2 text fixes | `adw.effect.intent@1` and a `RunRecord` variant in `crates/journal/src/runlog.rs` |
| ADR 0066 S1, newest job output line in `/hub` | READY-AFTER-FIXES | none; 2 text fixes. O5 blocks the merge, not the start | `cl_hub_job_output` and `EnvClient::tail_output` |
| ADR 0057 P2, `/modelpreset` | NOT-READY | 3 gaps in the text | `cl_modelpreset_enabled` and a pure argument parser |
| ADR 0058 X1, the `out` extension | NOT-READY | 1 decision; 2 text fixes | `extensions/out/omp.toml` |
| ADR 0070 B0, baselines | NOT-READY | 2 decisions; no timing tool; host load too high | none until the decisions are made |
| ADR 0039 Q10a-S1, `git.push` and `pr.create` reconcilers | NOT-READY | 1 prerequisite: Q10b-S1 | after Q10b-S1 |

Order for ADR 0039: Q10b-S1 first, then Q10a-S1. Q10a-S2, Q10a-S3, Q10a-S6 and Q10b-S4 do not wait for either.

## ADR 0064 S2

No decision is missing. S1 is in the tree (`96e882797e`), and the owner answers S2 uses (O2, O3, O5) are recorded. Text fixes:

1. ADR line 157 names `crates/driver/tests/subagent_cfg.rs`. The file is `crates/driver/tests/it/subagent_cfg.rs`.
2. Cited lines have moved: the compaction engage is at `crates/agent/src/loop.rs:1449-1454`, the Rebuild block at `loop.rs:1658-1667`, `convar_reasoning` at `crates/driver/src/headless/kernel.rs:584`, `apply_binds` at `crates/contract/src/director.rs:937`.
3. Two acceptance tests (`user_write_below_bind_is_fallback_only_before_first_judgment`, `state_effort_written_only_by_a_judge_answer`) need a judge answer, and S2 has no judge. Seed `state/effort` by a patch, or move the tests to S3.
4. D6 step 2 says `status=queued`. The code marks queued items by `Status` (`crates/agent/src/steering.rs:296`) and by `Kind` (`steering.rs:363`). Name the one the Director checks.

Size: about 9 to 11 files in 3 crates.

## ADR 0039 Q10b (S1 to S4)

S1 can start after two text fixes:

1. The kind names are only in the research note, which calls them proposals (`adw.effect.intent@1`, `adw.effect.result@1`). Write them into the ledger row.
2. The payload fields have no Rust types. Several string fields could break the 288-byte `RunRecord` limit (`crates/journal/src/runlog.rs:286`).

Also list every exhaustive match the new variants touch (`crates/envd/src/tool_url/adw.rs:408`, `crates/driver/src/adw/mod.rs:999` and `:1552`), not only `records_to_replay_events`.

- S2 is blocked: it needs the S1 records and a registered reconciler.
- S3 is blocked: Q10a-S1 is open, and the `perform` signature (sync or async, boxed futures) is not decided.
- S4 is not blocked: it changes ADR text only.

## ADR 0066 S1

No decision is missing for the start. O5 (does a foreground `bash` call ever become a job that S1 can show) must be answered by a P3 case before S1 merges. The existing P3 test uses a stand-in tool, not a real `bash` call through envd. Text fixes:

1. The ADR's Verify line (203) omits `just e2e-core`, the only recipe that runs the P3 case.
2. Two cites have moved: the kernel deadline is at `kernel.rs:1411`, and the cancel arms are at `crates/envd/src/server/connection.rs:919-926`.

Risk the reviewer named: cancelling a `ProcessAttach` does not release its stream slot (O6, `connection.rs:919-922`). Size: four crates, one PR.

## ADR 0057 P2

Three gaps in the text:

1. "Picker rows" (ADR line 114) is not defined: which picker, where the rows go, what choosing one does. No acceptance test covers it.
2. "List shows the active preset" needs a definition of active. No variable records the active preset.
3. D2 says switch goes through the picker's own write path. It does not: `write_role` also moves the Ctrl+P cycle entry (`crates/chat/src/host.rs:4016-4040`), and `apply_preset` writes through the console only (`crates/catalog/src/presets.rs:229-262`). After a switch the cycle would be stale.

Smaller points: delete has no P1 function; save overwrites a preset of the same name without a warning (`presets.rs:196-197`).

## ADR 0058 X1

The core work X1 needs is in the tree (the caller gate, the 64 KiB write bound, the refusal text, the Python registration). One decision is missing: how the extension shows the reply to the user. D1 points to `notify` (a toast) and `message_renderer` (how a message kind is drawn). The reviewer found no public Python call that puts a custom message into the conversation; that search covered public function names only. Text fixes:

1. The test "before S2 the write fails closed" cannot run, because ADR 0050 S2 has merged. Test the disabled or not-loaded case instead.
2. "Disabled by default" does not say how `out.enabled` works, or whether turning it on needs a reload.

## ADR 0070 B0

B0 is three baselines, none measured: B0r (`create_worktree` on the clone path), B0c (the same on the copy path), and the time `omp-exec-local` takes to run `true`. Trigger P fired on 2026-12-10. Missing:

1. How B0c forces the copy path. No setting exists; the code copies only when the clone fails with `ENOTSUP` or `EXDEV` (`crates/envd/src/workspace/operations.rs:2388-2396`). The reviewer proposed a state root on a volume that cannot clone. That proposal is not tested.
2. The build profile and the repeat count for baselines.

There is also no timing program, and the host load average was about 17 against the rule of below 8. The results file `docs/research/microvm-v0.md` has no row for the local `true` time, and its "What V0 still needs" list still names ratifications that were given on 2026-12-12 and 2026-12-16.

## ADR 0039 Q10a (S1 to S6)

S1 cannot start: its reconcilers need the intended-SHA record from Q10b-S1. A reconciler today receives the run, phase, attempt and effect only (`crates/driver/src/adw/reconcile.rs:34-43`).

- S2 (payload-aware gate) is not blocked. `PushRequest` needs a head-SHA field, added in S2.
- S3 (grant type and journal entries) is not blocked by S1. Its crate is not named.
- S4 (core-side redemption) is blocked: it needs S3, S1 and ADR 0075 S6, and two questions are open (how the PR-create credential is delivered; the first push of a new branch, which has no change-request number).
- S5 (close ambient credential paths) is blocked: it needs S4.
- S6 (`ForgeOp` merge, comment, close) is not blocked.

## Ledger corrections the check found

Each commit below is an ancestor of `7584ce81dc`.

- ADR 0057 P1 is merged (PR #861, `6d615567b9`). `TASKS.md` said "not merged".
- ADR 0057 P3 is merged (`b83d4de2d9`, #901). `TASKS.md`, `STATUS.md` and the ADR said it was built locally.
- ADR 0057 A2 and A3 are merged (`da7619b131`, #905). `STATUS.md` and the ADR said they were not started.
- The ADR 0051 reconciler registry and the run-start refusal exist (`2334050704`, #949; `crates/driver/src/adw/reconcile.rs`). The Q10a-S1 row listed them as work to do. Production registers no reconciler (`crates/app/src/adw_cmd.rs:83`).
- Resume already classifies an uncertain effect through the registry (`crates/driver/src/adw/recover.rs`). It halts every time because `resume_from_log` passes an empty `Recovery` (`crates/driver/src/adw/mod.rs:295`). The Q10b-S2 row said "unconditional".
