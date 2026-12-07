# ADR partials closeout: Step 2 report (partial)

Branch `docs/adr-partials-closeout-plan`, `origin/omp2` pin `a8a081e99c`, 2026-12-06. Step 2 stopped early at the run's soft request budget (90). This report says what landed and what did not.

## Landed

| Item | Result |
| --- | --- |
| Step 1 plan | Pushed earlier as `9db4c7bb1c`. |
| A1 ledger corrections | STATUS rows 0001, 0025, 0036 corrected. ADR text corrected for 0001, 0025 and 0034. 0031 needed no edit (its row already says `layout!` never existed). Every cited line was re-read first. |
| Plan correction | 0039-G3 reclassified DESIGN to CLOSED: `omp attach --via` exists. Totals are now IMPL 20, DESIGN 32, OWNER 32, EXT 24, CLOSED 17 (125). Slice D12 withdrawn. |
| Owner questions | Recorded, not decided, in `docs/research/adr-partials-closeout-decisions.md` (0047 x4, 0075 x3, 0043 x2). |

## Not done

| Item | State | Next step |
| --- | --- | --- |
| 0038 C2, C3 (incremental JSON-string decoder, `ToolArgs` fragments) | Not started. | Re-read `crates/agent/src/directors/stream_rules.rs:471-479,939-1001` first (an absence claim was wrong once). Tests first, then `just remote-test-pkg omp-agent` on BuildBuddy. `bb` is installed. |
| 0043 live handshakes | Not run. All seven CLIs exist: `/opt/homebrew/bin/agy`, `~/.local/bin/{junie,claude,codex,devin,cursor-agent}`, `~/.grok/bin/grok`. `gh` is logged in. | Use `scripts/acp-probe.py` (opt-in, raw JSON-RPC, `--inherit-login`, `--connect-only`, `--permission-prompt`, `--check-file`). Existing transcripts cover dsh, devin and grok in `docs/research/acp-handshakes/`; claude, codex, agy, junie and cursor-agent are new. Scan every transcript for tokens before committing. Profiles stay disabled. |
| 0075 diagnosis | Not started. | Read-only: D12 skips off macOS (`crates/e2e/tests/p9_extension_isolation.rs:27`); `exec/describe` NotFound (plan D1). No sandbox widening. |
| 0040 status note | Recorded in the decisions file only. | Add a one-line note to ADR 0040 `## Status in omp` if the owner wants it in the ADR. |
| Council, PR, merge | None. | No PR opened, so no merge. |

## Verification

Source reads only for the A1 claims (no tests run). Gates are listed in the final message with exit codes.
