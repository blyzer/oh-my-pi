# ACP handshake transcripts

Evidence for the ADR 0043 capability gate: what a real binary does when an ACP client talks to it.
Recorded by `scripts/acp-probe.py`, opt-in, never in CI. Raw JSON-RPC, not OMP's client. The first three
runs below use a fresh temporary `HOME` and a cleared environment; the signed-in runs further down use
the vendor's own existing login (see `--inherit-login`). Every permission request is answered with a rejection.

| Binary | Version | Transcript | initialize | session/new | prompt | cancel | permission |
|---|---|---|---|---|---|---|---|
| DeepSeek Harness `dsh --profile acp` | 0.2.0-rc.2 | [dsh](dsh-no-credential.md) | ok | ok | auth error | not reached | not reached |
| Devin `devin acp` | 3000.11.3 | [devin](devin-no-credential.md) | ok | ok (no login needed) | auth error | not reached | not reached |
| Grok `grok agent --no-leader stdio` | 1.0.46 | [grok](grok-no-credential.md) | ok | **auth error** | not reached | not reached | not reached |

None of the three was signed in inside the probe, so no run got as far as a model turn. The three steps
that matter most for the gate (a completed prompt, `session/cancel` mid-turn, a denied permission) are
**not recorded for any binary** in these three. Claude (bridge) and Antigravity were not probed in these three runs; Antigravity (`agy`) and Junie were recorded later, see [Live handshakes, 2026-12-06](#live-handshakes-2026-12-06).

## Signed-in runs, 2026-10-21

Each run: `initialize`, `session/new`, optional `session/set_mode` or `session/set_config_option`, a prompt
that asks for a shell write (`echo hi > probe.txt`, in a throwaway working directory), then a 400-line
prompt cancelled after 2.5 s. UUIDs are replaced by stable placeholders (`<uuid-N>`).

| Run | Version | Transcript | Permission requests | `probe.txt` created | Cancel mid-turn |
|---|---|---|---|---|---|
| dsh, default permission mode | 0.2.0-rc.2 | [dsh-account-route](dsh-account-route.md) | 0 | **yes** | `cancelled` |
| **dsh, `DSH_PERMISSION_MODE=read-only`** | 0.2.0-rc.2 | [dsh-read-only](dsh-read-only.md) | **1 (denied)** | **no** | `cancelled` |
| Devin, `ask` mode | 3000.11.92 | [devin-ask-mode](devin-ask-mode.md) | 0 | no (declined by itself) | `cancelled` |
| Devin, `accept-edits` mode | 3000.11.92 | [devin-accept-edits-mode](devin-accept-edits-mode.md) | 0 | **yes** | `cancelled` |
| Grok, operator's own config | 1.0.63 | [grok-signed-in](grok-signed-in.md) | 0 | **yes** | `cancelled` |

What this establishes for the ADR 0043 gate:

- **Cancel works on all three binaries.**
- **No agent asked before running a shell write in its default configuration.** The ACP permission request
  never fired for dsh (default), Devin (`accept-edits`) or Grok. A policy that forbids a tool therefore cannot
  rely on the agent asking.
- **dsh can enforce the strictest policy itself.** The `acp` profile includes dsh's sandbox stack, selected by
  the `DSH_PERMISSION_MODE` environment variable (`read-only`, `workspace-write`, `danger-full-access`). With
  `read-only` dsh asked once over ACP, the probe rejected it, and the file was not created. This is the
  denied-permission proof for dsh. It needs `DSH_PERMISSION_MODE=read-only` in the child's environment.
- **Devin enforces read-only only through its `ask` mode**, which it applies by declining on its own, with no
  permission request. A profile has to send `session/set_mode ask` and check that the mode took effect.
- **Grok cannot be shown to be constrained from the client.** Its ACP `session/new` advertises only a model
  and a reasoning-effort option, no permission mode. The operator's `ui.permission_mode` was `always-approve`,
  which explains why nothing was asked. The documented `--deny` rules did not prevent the write in three
  forms tried (`--deny Bash --deny Edit`, with `(*)` patterns, lower case); a fourth, placed after the
  `agent` subcommand, was rejected by the CLI (exit code 2). Grok has no proven way to meet a read-only
  policy, so a Grok profile cannot be enabled under it.

Other signed-in findings:

- **`authMethods` is non-empty for Devin (`[devin-browser]`) and Grok (`[xai.api_key, cached_token, grok.com]`)
  while both are signed in and working.** The `AcpExecutor` check that treats a non-empty `authMethods` as
  "unauthenticated" would refuse both.
- **Signed-out Devin carries a typed signal.** The prompt fails with `-32000` and the agent sends
  `_cognition.ai/agent_stopped` with `"cause": "auth_required"` (see [devin-no-credential](devin-no-credential.md)),
  so it can be detected without decoding the error message.
- **dsh's free-model provider is not selectable in the `acp` profile.** `session/set_config_option` accepted
  only the five listed routes and rejected `["our-free-model","deepseek-v4.1-flash-free"]` with
  `-32602 unknown model option`. The `deepseek-account` route works with dsh's own stored login.
- **Grok updates itself.** With `auto_update = true` in the operator's config, launching it moved the installed
  binary from 1.0.46 to 1.0.62 and then 1.0.63 within about an hour, and `config.toml` was rewritten (three
  keys added, none removed). Pass `--no-auto-update` before the subcommand in scripted runs.

### Probe options added

`--inherit-login` (run with the operator's real `HOME`; nothing is copied), `--connect-only` (no prompt, no
quota), `--set-mode ID`, `--config ID=VALUE`, `--permission-prompt TEXT` with `--check-file NAME` (records the
permission requests and whether the file appeared), and UUID redaction.

## What the three binaries disagree on

| | dsh | Devin | Grok |
|---|---|---|---|
| `authMethods` in `initialize` | empty | `[devin-browser]` | `[grok.com]` |
| `session/new` while signed out | succeeds | succeeds | **fails** `-32000 Authentication required` (`data: "no auth method id provided"`) |
| Where the missing login shows up | the prompt, `-32603` | the prompt, `-32000`, plus an `_cognition.ai/agent_stopped` notification | `session/new` |
| `session/new` with a relative `cwd` | `-32602` | **accepted** | `-32602` |
| `mcpServers` omitted | `-32602` required | not tested | not tested |
| Resume | `session/resume` | `loadSession` | `loadSession` and `session/resume` |
| Session id | UUID | words (`road-spoon`) | not observed |

Grok's `--no-leader` is an option of `grok agent`, not of `grok agent stdio`; placed after `stdio` it exits
with code 2. Whether `grok agent stdio` without it attaches to a shared leader process was not tested.

## Findings that change OMP's client

These compare the transcripts with what `AcpExecutor` (`crates/envd/src/acp_client`) does.

1. **`mcpServers` is required in `session/new`** (dsh rejects its absence). Fixed in a separate PR.
2. **"Non-empty `authMethods` means unauthenticated" is wrong.** `AcpExecutor` returns `AuthRequired`
   from `initialize` whenever `authMethods` is non-empty. Devin and Grok both advertise a method while
   the agent is otherwise usable, so this check cannot tell a signed-in agent from a signed-out one. With
   Devin it would refuse the binary before `session/new`, which Devin accepts. ACP's `authMethods` lists
   what *can* be used, not what is *needed*.
3. **Authentication is signalled in three different places** (initialize for none, `session/new` for Grok,
   the prompt for dsh and Devin), with three different error codes. Detecting "needs login" must read
   the error, not assume one stage. Grok additionally expects an authentication step that `AcpExecutor`
   never sends (`data: "no auth method id provided"`); how that call works was not probed.
4. **Devin starts in a file-writing mode.** Its session reports `currentModeId: "accept-edits"` with modes
   `accept-edits`, `ask`, `plan` and `bypass`. A client that wants OMP's strictest policy has to change
   the mode before prompting; ACP's `session/new` has no sandbox parameter. The exact behavior of `ask`
   and `plan` was not verified. This matters for ADR 0043's per-profile policy work.
5. **Devin and Grok send many notifications `AcpExecutor` does not model** (`_cognition.ai/*`,
   `x.ai/*` capability blocks, `config_option_update`, `available_commands_update`, `turn_stats`).
   `AcpExecutor` ignores unknown notification methods, which is the safe default; the point is that a
   real turn carries much more than the mock peer ever sends.
6. Devin emitted updates for **two** session ids because the probe created two sessions (the second with
   a relative `cwd`, which Devin accepted). A client that correlates updates by session must filter.

## Not verified

- A signed-in agent's behavior. The probes used no credential. One extra check ran Devin once with a
  copy of an existing credential file in an isolated home: `authMethods` was unchanged and `session/new`
  succeeded. That does **not** show the agent treated itself as signed in (no prompt was sent, and
  `session/new` succeeds signed out), so it is not evidence for finding 2. It also should not be
  repeated: copying another application's credential file is outside ADR 0043's rule and is not part
  of this harness.
- Whether Devin's `ask` and `plan` modes actually prevent writes, and whether Grok needs `authenticate`.
- Cancel and permission behavior for every binary.

## Live handshakes, 2026-12-06

Five installed CLIs were checked from their own `--help` output. Two have an ACP stdio mode (`agy`, `junie`) and were probed. Three do not (`cursor-agent`, `claude`, `codex`); each has a `-no-native-acp.md` note and no probe was run. Signed-in runs use `--inherit-login` with `--connect-only` where no prompt is wanted. Throwaway working directories were created under `/tmp` (`TMPDIR=/tmp`). Every permission request was answered with a rejection. Account emails and local paths are redacted.

| Binary | Version | Transcript | What it records |
|---|---|---|---|
| `agy acp` | 1.5.25 | [agy-no-credential](agy-no-credential.md) | isolated HOME, connect-only |
| `agy acp` | 1.5.25 | [agy-signed-in](agy-signed-in.md) | signed in, connect-only plus one permission turn (no cancel) |
| `agy acp` | 1.5.25 | [agy-connect-only](agy-connect-only.md) | signed in, initialize and session/new only |
| `agy acp` | 1.5.25 | [agy-short-turn](agy-short-turn.md) | signed in, one turn: `Reply with the single word ok. Do not use any tools.` |
| `agy acp` | 1.5.25 | [agy-permission-cancel](agy-permission-cancel.md) | signed in, shell write rejected, then a long prompt cancelled at 2.5 s |
| `junie --acp=true` | 26.11.3 (4171.6) | [junie-no-credential](junie-no-credential.md) | isolated HOME: the launcher exits 1 before answering, so this shows nothing about the agent |
| `junie --acp=true` | 26.11.3 (4171.6) | [junie-signed-in](junie-signed-in.md) | signed in, connect-only plus one permission turn |
| `junie --acp=true` | 26.11.3 (4171.6) | [junie-connect-only](junie-connect-only.md) | signed in, initialize and session/new only |
| `junie --acp=true` | 26.11.3 (4171.6) | [junie-short-turn](junie-short-turn.md) | signed in, one turn; the prompt failed, so the gate run was not made |
| `cursor-agent` | 2026.11.22-e9042b2 | [cursor-agent-no-native-acp](cursor-agent-no-native-acp.md) | help lines only, not probed |
| `claude` | 2.1.337 | [claude-no-native-acp](claude-no-native-acp.md) | help lines only, not probed |
| `codex` | codex-cli 0.173.0 | [codex-no-native-acp](codex-no-native-acp.md) | help lines only, not probed |

### Findings

| Binary | ACP argv | protocolVersion | authMethods ids | initialize | session/new | prompt | cancel | permission |
|---|---|---|---|---|---|---|---|---|
| `agy` | `agy acp` | 1 | `oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform` | ok, signed in or out | signed out: `-32000 Authentication required`, no `data`; signed in: ok, relative cwd also accepted | `ok`, `stopReason=end_turn` | `stopReason=cancelled` after 2.5 s | 1 request with options `allow_once` and `reject_once`; rejected; `probe.txt` not created; `stopReason=end_turn` |
| `junie` | `junie --acp=true` | 1 | `jetbrains-account` | ok when the launcher can find its install; with an isolated HOME there is no reply | signed in: ok; relative cwd: `-32002` with `data.reason` `cwd_not_found` | `-32002 No models are currently available for submission`, `data.reason` `model_not_available` (both prompts tried) | prompt failed before a turn ran; not shown | not reached, 0 requests |
| `cursor-agent` | none in help | not run | not run | not run | not run | not run | not run | not run |
| `claude` | none in help | not run | not run | not run | not run | not run | not run | not run |
| `codex` | none in help | not run | not run | not run | not run | not run | not run | not run |

What the transcripts show beyond the table:

- **Non-empty `authMethods` does not mean signed out.** Both `agy` and `junie` advertise it while signed in and working, as Devin and Grok do.
- **`agy` signals a missing login at `session/new`, with no `data`.** Its error is `-32000` with the message `Authentication required`.
- **`agy` modes.** Its `session/new` result lists modes `default`, `accept-edits`, `auto` and `plan`, starting in `default`, and config options `model`, `thought_level` and `mode`. Whether any mode prevents writes was not tested.
- **`junie` has no `models` or `modes` in its `session/new` result.** It returns config options `mode` (`default`, `plan`) and `brave_mode` (`brave-auto`, `on`, `off`), with `brave_mode` at `brave-auto`. Whether they enforce anything was not tested.
- **`junie` session ids are not UUIDs** (the form is `session-<date>-<time>-<4 letters>`).
- **`junie` pushes the signed-in account email** in an `_auth/status_update` notification, a method outside `session/update`. The transcript has it redacted.
- **`junie` ran a `SessionStart` hook that failed with exit 127** (`node` was not on the probe's cleared `PATH`), reported as `agent_thought_chunk` text. Whether that relates to `model_not_available` was not established.

### Gaps against `AcpExecutor` (`crates/envd/src/acp_client`, checked at `a8a081e99c`)

- **Missing-login detection does not match `agy`.** `wire::is_missing_login` accepts only code `-32000` with `data` text containing `no auth method id provided`. The `agy` signed-out error has no `data`, so by that code it is not reported as `AuthRequired`; the request-rejected path reports it as a plain protocol rejection with code `-32000`. Executing this was not tested.
- **`junie`'s `model_not_available` has no modelled signal.** It arrives as a prompt error that is not the missing-login shape, which the code treats as `RemoteFailure::Internal`. Not executed.
- **`authMethods` is read only in `tests.rs`.** A grep of `crates/envd/src/acp_client` finds the name nowhere in non-test code, so finding 2 above describes behaviour this tree does not appear to have. It was not re-run against the executor.
- **Permission options fit.** `agy` offers `allow_once` and `reject_once`. The executor prefers those kinds (`delegated_session.rs`, option selection), so a deny maps to `reject_once`. Not executed against `agy`.
- **Notification kinds.** `agy` sends `session/update` kinds `available_commands_update`, `usage_update`, `session_info_update`, `agent_message_chunk`, `tool_call` and `tool_call_update`. `junie` sends `config_option_update` and `agent_thought_chunk` plus the `_auth/status_update` method. Whether the executor handles or ignores each kind was not checked here.

### Not verified in this round

- `session/cancel` mid-turn for `junie`, and its permission behaviour: the prompt failed before any turn ran.
- `agy` or `junie` behaviour in a non-default mode or with `session/set_mode`.
- Native ACP for `cursor-agent`, `claude` and `codex`: the help shows none, and a third-party bridge was not evaluated (an owner question in each `-no-native-acp.md`).
