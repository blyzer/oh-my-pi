# ADR 0043 live handshakes: report

Branch `docs/adr0043-live-handshakes` (from `origin/omp2` at `a8a081e99c`). Evidence only: no profile was enabled, and no crate, script or ledger was edited. Transcripts and the findings table are in [`docs/research/acp-handshakes/`](acp-handshakes/README.md#live-handshakes-2026-12-06).

## Verdict per CLI

| CLI | ACP in own `--help` | Result |
|---|---|---|
| `agy` 1.5.25 | yes: `agy acp` | **Recorded in full.** Connects signed in, completes a turn (`ok`, `end_turn`), asks permission once before a shell write and honours the rejection (`probe.txt` not created), and `session/cancel` ends a running turn with `cancelled`. Signed out it fails at `session/new` with `-32000 Authentication required` and no `data`, which the executor's `is_missing_login` does not match (read from code, not executed). |
| `junie` 26.11.3 (4171.6) | yes: `--acp=true` | **Recorded in part.** `initialize` and `session/new` succeed signed in. Both prompts tried (the step 1 permission prompt and the step 2 short turn) failed with `-32002 No models are currently available for submission`, `data.reason` `model_not_available`, so the gate run was not made and cancel and permission behaviour are unknown. With an isolated HOME the launcher exits 1 before replying, which says nothing about the agent. |
| `cursor-agent` 2026.11.22-e9042b2 | no | **Not run.** No ACP mode in its help. Note written, bridge question open. |
| `claude` 2.1.337 | no | **Not run.** Same. |
| `codex` codex-cli 0.173.0 | no | **Not run.** Same. |

## Commands run and exit codes

Exit codes are the shell's where I captured them. Where output was piped to `tail` the probe's own code was not captured, and I say so.

| Command | Exit |
|---|---|
| `python3 scripts/acp-probe.py --help` | printed usage; code not captured |
| `<bin> --help` for `agy`, `junie`, `claude`, `codex`, `cursor-agent` | 0 each |
| `agy --version`, `junie --version`, `claude --version`, `codex --version`, `cursor-agent --version` | printed a version each; codes not captured |
| probe, `agy acp`, isolated HOME, connect-only (`agy-no-credential`) | not captured; the probe exits 0 when `initialize` returns a result, so 0 |
| probe, `agy acp`, `--inherit-login`, connect-only plus permission prompt (`agy-signed-in`) | not captured; 0 by the same rule |
| probe, `junie --acp=true`, isolated HOME, connect-only (`junie-no-credential`) | not captured; no `initialize` reply, so 1 by the same rule |
| probe, `junie --acp=true`, `--inherit-login`, connect-only plus permission prompt (`junie-signed-in`) | not captured; 0 by the same rule |
| probe, `agy acp`, `--inherit-login --connect-only` (`agy-connect-only`) | 0 |
| probe, `agy acp`, `--inherit-login`, prompt `Reply with the single word ok. Do not use any tools.` (`agy-short-turn`) | 0 |
| probe, `agy acp`, `--inherit-login`, `--permission-prompt` shell write, `--check-file probe.txt`, `--cancel-after 2.5` (`agy-permission-cancel`) | 0 |
| probe, `junie --acp=true`, `--inherit-login --connect-only` (`junie-connect-only`) | 0 |
| probe, `junie --acp=true`, `--inherit-login`, the short-turn prompt (`junie-short-turn`) | 0 |
| `git push` of `HEAD` to branch `docs/adr0043-live-handshakes` on `origin`, once per commit | 0 (the agy, junie and first note pushes were checked directly; the later three were confirmed by `git ls-remote` showing each new SHA) |

The signed-in runs used `--inherit-login`, so each vendor process used the operator's own login and wrote its own session history and logs under the real HOME. `TMPDIR=/tmp` was set for the step 2 probes so the throwaway working directories were under `/tmp`. The step 1 probes used the default temporary directory.

Model turns: `agy` took four prompts in all (step 1 permission turn, step 2 short turn, step 2 permission turn, and a long prompt cancelled at 2.5 s; about 18.2k input tokens each for the first three). That is more than the "one short turn and one gate run" step 2 allows, because the step 1 turn was authorised separately and the gate run includes its own cancelled prompt. `junie` made two prompt attempts, both refused before any model ran.

## Redaction

Every transcript was scanned before commit for: emails, bearer tokens, JWTs, `sk-`, `xai-`, `ghp_`, `gho_` and similar keys, hex runs of 32 or more characters, base64-like runs of 32 or more characters, account/org/user id fields, `/Users/<name>` paths and the local name. The scan printed only counts, file names and line numbers. The scanner was written after the step 1 transcripts existed, so the one email in `junie-signed-in.md` had been replaced by hand first (1 match, replaced with `<email>`).

| File | Matches before redaction | After |
|---|---|---|
| `junie-signed-in.md` | 1 email (replaced by hand before the scanner existed); 1 base64-like run on line 36, which was a log file path, not a secret (the scanner now skips path-shaped runs) | 0 |
| `junie-short-turn.md` | 1 email and 2 local-name hits, all on line 30 | 0 |
| `agy-no-credential.md`, `agy-signed-in.md`, `agy-connect-only.md`, `agy-short-turn.md`, `agy-permission-cancel.md` | 0 | 0 |
| `junie-no-credential.md`, `junie-connect-only.md` | 0 | 0 |
| `cursor-agent-no-native-acp.md`, `claude-no-native-acp.md`, `codex-no-native-acp.md` | 0 | 0 |
| `README.md` | 0 | 0 |

A final scan of the 12 transcripts and notes returned 0 matches in total. The scan helper lives outside the repository.

## What did not run, and why

- **`junie` gate run** (permission rejection, cancel at 2.5 s): stopped at the first model-availability error, as the assignment says. The same error appeared in both prompt attempts.
- **`cursor-agent`, `claude`, `codex` probes**: no ACP mode in their `--help`. No bridge or package was installed.
- **Isolated (signed-out) short turn and gate runs** for `agy` and `junie`: not requested, and no model turn is possible without a login.
- **`dsh`, `devin`, `grok`**: not re-run. Their versions were not checked, since checking would need commands outside the authorised list.
- **Native-bridge evaluation**: left as an owner question per CLI.

## Open questions for the owner

1. Bridges for `claude` and `codex` (for example Zed's adapters, named from general knowledge and unverified here) and `cursor-agent` (no adapter identified): evaluate, or record as not ACP-native?
2. `junie`: retry once the account has a model available, and with `node` on the probe's `PATH` (a `SessionStart` hook failed with exit 127 under the cleared `PATH`)? That is the only way to get its cancel and permission behaviour.
3. Should the `agy` signed-out error (`-32000 Authentication required`, no `data`) become a per-binary missing-login rule? The code comment says other shapes stay ordinary failures until one is decided.

## Commits

| SHA | Subject |
|---|---|
| `4c1cc4b58c` | docs(acp): record agy and junie handshakes |
| `8d88f0cb0b` | docs(acp): record agy connect-only, short-turn and gate handshakes |
| `816f2e2e95` | docs(acp): record junie connect-only and short-turn handshake |
| `27658ace5e` | docs(acp): note cursor-agent has no native ACP mode in --help |
| `08da7a47b1` | docs(acp): note claude has no native ACP mode in --help |
| `9ee7deb6fb` | docs(acp): note codex has no native ACP mode in --help |

The first commit covers both `agy` and `junie` step 1 transcripts together, at the coordinator's instruction, instead of one commit per CLI. The README and this report are in the final commit.
