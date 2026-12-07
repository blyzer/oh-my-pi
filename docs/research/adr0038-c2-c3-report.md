# ADR 0038 C2/C3 and owner decision A: tool-argument stream matching (report)

Branch: `feat/adr0038-c2-c3`. Code HEAD for the final evidence: `a4a9158460`. Later commits touch docs only.

## Correction of earlier evidence

An earlier version of this report, and the PR body of #881 at `d654d6d806`, labelled several runs as BuildBuddy. They were not. `just remote-plain-test <pkg>` runs `cargo nextest` on the machine that invokes it; it does not go through the remote wrapper. So the earlier `omp-agent` result (382 passed) and the earlier RED (exit 101, E0433) ran locally. Only `just remote clippy` and `just remote fmt-check-rust` ran on BuildBuddy, at `3471a3d57a`. Every result below is labelled by how it ran.

## Owner decision A (2026-12-06)

Tools that declare an authored-text projection are not streamed. Their authored text is matched once at `call_ready`, over the projection, as before. Other tools match incrementally before `call_ready`. The projection for `edit`, `write` and `apply_patch` is unchanged.

## Commits (in order, base `a8a081e99c`)

- `409a9a4a84` test(agent): pin tool-argument stream matching (RED tests; the implementer's Step 1 RED)
- `e4be616d05` test(agent): collect decoder chunks per string (test collection shape)
- `6c5e49d35d` feat(agent): match tool-argument strings before call_ready (decoder and wiring together)
- `837f23207c` fix(agent): accept unicode escape completing a surrogate pair
- `9c158f4fd1` fix(agent): allow unicode escape after pending high surrogate
- `91e295a77e` refactor(agent): tidy tool-argument decoder for clippy
- `b6913cb13c` refactor(agent): simplify tool-argument decoder helpers
- `3471a3d57a` style(agent): drop needless raw-string hashes in test
- `76517189cc` docs(agent): record ADR 0038 C2/C3 evidence (earlier report)
- `d654d6d806` docs(adr): record 0038 tool-argument matching before call_ready (earlier ledger)
- `392748ae96` test(agent): pin projected tools to call_ready matching (option A RED)
- `a4a9158460` feat(agent): stream only tools without an authored-text projection (option A GREEN)
- this report and the ledger corrections: a docs commit after `a4a9158460`

## RED evidence

- BuildBuddy, `just remote remote-plain-test omp-agent` at `392748ae96` (clean worktree `/private/tmp/omp-0038-red`, scratch branch `scratch/0038-red-392748`): `Summary 388 tests run: 387 passed, 1 failed, 0 skipped`; `FAIL omp-agent::stream_watch projected_tools_are_matched_at_call_ready_and_plain_tools_stream`; `EXIT=100`. Log `/tmp/0038-red-remote.log`.
- The failing assertion (local run, same test body) was `left: ["read", "edit"]`, `right: ["read"]`: the loop offered the projected tool's raw fragments.
- Local run (not BuildBuddy), `omp-tool` at `392748ae96`: `112 passed`. The registry test `stream_projection_is_the_declared_one` passes.

## GREEN evidence (BuildBuddy, code HEAD `a4a9158460`, all via `just remote`)

| Gate | Command | Result | Log |
|---|---|---|---|
| Agent tests | `just remote remote-plain-test omp-agent` | exit 0, `388 tests run: 388 passed, 0 skipped` (runner markers present) | `/tmp/0038c-agent.log` |
| Tool tests | `just remote remote-plain-test omp-tool` | exit 0, `112 tests run: 112 passed, 0 skipped` | `/tmp/0038c-tool.log` |
| Tools tests | `just remote remote-plain-test omp-tools` | exit 0, `858 tests run: 858 passed, 0 skipped` (`edit`, `write`, `apply_patch` live here) | `/tmp/0038c-tools.log` |
| Format | `just remote fmt-check-rust` | exit 0 | `/tmp/0038c-fmt.log` |
| Clippy | `just remote clippy` | exit 0, 0 error-level lines; warnings present in the workspace, none on a line this branch changes (see below) | `/tmp/0038c-clippy.log` |

Before the final fmt run, rustfmt reported four diffs in files this branch changed (`loop.rs` struct alignment, `stream_watch.rs` import wrapping and a signature, `contract/src/director.rs` doc wrapping). They were fixed in `a4a9158460` and the fmt gate then exited 0.

Clippy check: the warning locations in the log (ANSI codes stripped) were intersected with the added and changed lines of `git diff origin/omp2...HEAD`. The intersection is empty across 14 changed files.

Test-set note: the local and remote `omp-agent` runs did not list the same tests. The remote run is the authority. Every test that passed locally also passed remotely. The remote run adds four `jobs` tests (for example `execution_failed_cancellation_append_retries_with_one_settlement`) that the local run did not list. I did not establish why.

## What the change does now

- Owner decision A: the four built-in tool types that implement `stream_match_text` (`EditTool`, `WriteTool`, `FreeformEditTool`, `ReplaceTool`) declare `PROJECTS_STREAM_MATCH_TEXT`. The loop does not offer their raw argument fragments to stream observers. Their authored text is matched only at `call_ready`, over the projection, as before.
- The registry answers the declaration (`Registry::projects_stream_match_text`), and the bridge forwards it. `stream_match_text` on the registry returns `None` for a tool that does not declare the projection, even if it overrides the method.
- Other tools: argument strings are matched incrementally before `call_ready` by `StreamingJsonStrings`, as in the earlier commits. A poisoned decoder emits nothing, and `call_ready` runs as before.
- The named unit test `tool_argument_pattern_interrupts_before_call_ready` now uses `bash`, which declares no projection.
- `StreamSource::ToolArgs` documentation (`crates/contract/src/director.rs`) states that projected tools are not offered as argument fragments.

## Remaining gaps

- The decision text's description of tool arguments is not amended. Whether it should be is an owner question.
- Projected tools are not streamed. A pattern inside `edit`, `write` or `apply_patch` arguments can interrupt only at `call_ready`, not as it streams. This is the cost of option A. Option B (projection-aware streaming) is a larger follow-up.
- Path-gated rules are checked only at `call_ready`, not mid-stream.
- `call_ready` still rescans every argument value, so non-projected arguments are scanned twice when no interrupt fires.
- Not run: the full workspace test suite. The unit test `tool_argument_pattern_interrupts_before_call_ready` was re-pointed at `bash` in `392748ae96`; it is green in the BuildBuddy `omp-agent` run at `a4a9158460`.
- The two implementation decisions listed in the ADR status remain open and were not reassessed.
