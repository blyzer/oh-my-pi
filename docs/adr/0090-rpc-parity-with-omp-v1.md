# 0090. RPC parity with omp v1 is chosen per command and proven black-box

Status: accepted
Date: 2026-12-26
Area: interface
Provenance: reconstructed from code and history; no owner record. v1 table:
`packages/coding-agent/src/modes/rpc/wire/commands.ts` on `main` (`af39403e89`); omp2 dispatcher:
`crates/app/src/rpc_mode.rs`; `2503212613` (five commands ported)

## Context

Hosts drive omp through newline-delimited JSON on stdio. On `main` the v1 table names 78 commands.
omp2's dispatcher has a match arm for 49 of those names; the other 29 answer `unknown_command`.
0069 compared a different upstream snapshot (74 commands) and left field shapes unverified.

A matching name is not matching behaviour:

- v1 `resume` continues the agent. omp2's `resume` clears the pause gate.
- `get_login_providers` answers an empty list; `login` and `set_host_uri_schemes` answer
  `unsupported`.
- `set_steering_mode` stores a string in the RPC runtime, although `ai_steering_mode` exists in
  `crates/agent/src/vars.rs`.
- `get_subagent_messages` always returns `entries: []`.

## Decision

1. v1 is a source of candidates, not a specification. A command is ported only if it makes sense
   under omp2's session tree (0003), controller/actor split (0005) and command stream (0014).
2. A ported command MUST call the same controller operation as the terminal UI. An operation held
   by the interactive controller moves to a layer both adapters use; `rpc_mode.rs` does not
   re-implement it.
3. A reused v1 name keeps v1's meaning or is not used. A different shape is documented.
4. One black-box suite speaks only NDJSON to a spawned process and runs against v1 and omp2, with
   success, busy refusal and invalid input cases per command. Divergences are listed, not skipped.
5. The six commands below are accepted as ported, with these shapes:

| command | omp2 behaviour | difference from v1 |
| --- | --- | --- |
| `get_entries` | every journal entry on every branch, with `parentId` and `leafId`; unknown `since` fails `unknown_since`; refused while busy | entries are journal kinds with `rev` and `data` |
| `get_tree` | message and compaction nodes as a flat `{ entry, children }` list; refused while busy | flat, because nested JSON overflowed a 2 MiB stack at 1 000 levels |
| `open_session` | resumes the newest journal in `sessionDir` or starts one; optional `provider` and `modelId` pair | `sessionDir` is required; `sessionId` is not read; a model that fails to apply after the switch is only logged |
| `set_event_filter` | filters session event frames by `type`; `delta` narrows `message` to `role` and drops `partial` | v1 also adds block shells that let a client rebuild the message |
| `get_available_thinking_levels` | `off` plus the live model's catalog efforts | none found by reading |
| `logout` | deletes the stored account whose id is `accountId`, via `AuthControlHandle::delete` | v1 fields were not in this repo. omp2 takes flattened `accountId` (the same id as `AccountRow.id`). Success is `{ "deleted": true }`, not the TUI sentence. No auth stack answers `unsupported`. |

## Commands with no handler

| group | v1 commands |
| --- | --- |
| queue | `remove_queued_message`, `promote_queued_message`, `abort_and_restore_queue`, `abort_and_deliver_queue` |
| session and tree | `clear_context`, `get_session_lease`, `fork`, `navigate_tree`, `abort_branch_summary`, `set_label` |
| subagents | `cancel_subagent`, `steer_subagent` |
| side questions | `btw`, `btw_cancel`, `get_btw_history` |
| voice | `live_start`, `live_connect`, `live_stop`, `live_mute`, `dictation_start`, `dictation_stop` |
| modes and models | `goal`, `get_model_picker`, `set_slow_mode`, `set_cache_warming` |
| client integration | `set_ask_dialog`, `predict_word`, `predict_word_feedback`, `get_logout_accounts` |

That is 29. This record sets the policy; it does not decide which of them are ported.

## Consequences

- Hosts written for v1 do not run unchanged, and the suite says where they break.
- Moving operations out of the interactive controller comes before most of the 29 can land.
- The suite needs a deterministic provider that both binaries can reach.

## Status in omp

Status: Partially implemented.

- The six commands above are served (`rpc_mode.rs`, `rpc_mode/history.rs`), with tests in
  `history.rs` and `crates/app/tests/it/rpc_spine.rs`. omp2 also serves its own verbs `approve`,
  `cancel`, `interrupt`, `pause`, `quit` and `shutdown`.
- No parity suite against v1 was found, and 29 commands have no handler.
- The behaviours listed under Context still differ from v1.

Unverified:

- The comparison is by command name. Field shapes of the other shared commands were not compared.
- Whether a host can rebuild a message from omp2's `delta` frames.
- `get_entries` returns `patch` entries. 0005 says private patches never cross the public RPC
  boundary; whether journal `patch` payloads fall under that rule needs the owner.
- Earlier ported-command tests were read in part. The focused logout run below does not verify those commands or deletion against a live production store.

## Verify

Verified 2027-01-02: the unsupported-stack and invalid-parameter logout spine tests passed on [BuildBuddy](https://app.buildbuddy.io/invocation/011361c8-867d-4f4e-afe5-0f2841ae424d), 2/2. The consolidated integration target is `it`, with module prefix `rpc_spine::`.

```sh
cargo nextest run -p omp-app --locked --test it rpc_spine::rpc_logout
rg -n "unknown_command" crates/app/src/rpc_mode.rs
rg -n "fn rpc_prompt_is_acknowledged_then_emits_one_terminal_agent_end" crates/app/tests/it/rpc_spine.rs
```

**Expected:** unknown commands are rejected, and the rpc spine test file exists. This does not count the 29 unhandled v1 commands, and it does not prove field shapes match v1.

## References

- 0001 (modes), 0003 (session tree), 0005 (actors), 0014 (command stream), 0069 (RPC clients),
  0083 (Python client)
- `git show main:docs/rpc.md`; `crates/app/src/rpc_mode.rs`
