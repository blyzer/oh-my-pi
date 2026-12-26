# 0060. RPC parity with omp v1 is chosen per command and proven black-box

Status: proposed
Date: 2026-12-26
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1 table:
`packages/coding-agent/src/modes/rpc/wire/commands.ts` on `main` (`af39403e89`); omp2 dispatcher:
`crates/app/src/rpc_mode.rs`

## Context

Hosts drive omp through newline-delimited JSON on stdio. The v1 command table on `main` names 78
commands. The 42 it had on 2026-09-04 all have a match arm in omp2's dispatcher; 35 added to v1
afterwards do not, and fall through to `unknown_command`. The remaining one, `resume`, is also
newer and matches in name only.

A matching name is not matching behaviour:

- `resume` was added to v1 on 2026-11-21 (`82e8e939a7`) and means "continue the agent". omp2's
  `resume` clears the pause gate.
- `get_login_providers` answers an empty list; `login` and `set_host_uri_schemes` answer
  `unsupported`.
- `set_steering_mode` stores a string in the RPC runtime although `ai_steering_mode` exists in
  `crates/agent/src/vars.rs`.
- `get_subagent_messages` always returns `entries: []`.

Several missing capabilities exist in omp2 but live in the interactive controller
(`crates/app/src/chat_control.rs`), which `rpc_mode.rs` does not use.

## Decision

1. v1 is a source of candidates, not a specification. A command is ported only if it makes sense
   under omp2's session tree (0005), command stream (0022) and controller/actor split (0007).
2. A ported command MUST call the same controller operation as the terminal UI (0004, 0056).
   Operations held by the interactive controller move to a layer both adapters use. `rpc_mode.rs`
   NEVER re-implements one.
3. A reused v1 name keeps v1's meaning or is not used. Where omp2 differs in shape, the difference
   is documented.
4. A shared black-box conformance suite speaks only NDJSON to a spawned process and runs against
   both v1 and omp2. Each command has cases for success, refusal while busy and invalid input.
   Deliberate divergences are listed in the suite, not skipped silently.

| v1 command | Record | Recommendation |
| --- | --- | --- |
| `remove_queued_message`, `promote_queued_message` | 0061 | adapt (address by id) |
| `abort_and_restore_queue`, `abort_and_deliver_queue` | 0061 | adopt |
| `get_entries`, `get_tree` | 0062 | adapt (projection of the journal) |
| `navigate_tree`, `fork` | 0062 | adopt, without summarization |
| `set_label`, `abort_branch_summary` | 0062 | defer |
| `open_session` | 0063 | adapt |
| `clear_context`, `get_session_lease` | 0063 | adopt |
| `cancel_subagent`, `steer_subagent` | 0064 | adopt |
| `btw`, `btw_cancel` | 0065 | adopt |
| `get_btw_history` | 0065 | defer |
| `live_start`, `live_stop`, `live_mute` | 0066 | defer |
| `live_connect`, `dictation_start`, `dictation_stop` | 0066 | defer |
| `goal`, `get_available_thinking_levels` | 0067 | adopt |
| `get_model_picker` | 0067 | adapt |
| `set_slow_mode`, `set_cache_warming` | 0067 | defer |
| `set_event_filter` | 0068 | adopt |
| `set_ask_dialog` | 0068 | defer |
| `predict_word`, `predict_word_feedback` | 0068 | decline |
| `get_logout_accounts`, `logout` | 0069 | adapt |

## Consequences

- Hosts written for v1 do not run unchanged; the suite states exactly where they break.
- Lifting operations out of the interactive controller is work before most commands can land.
- The suite needs a deterministic provider that both binaries can reach.

## Status in omp

**Not implemented.** No parity suite exists. `crates/app/tests/rpc_spine.rs` tests omp2's RPC
transport over a scripted kernel only; none of the 35 commands has a match arm.

## References

- `git show main:docs/rpc.md`; `crates/app/src/rpc_mode.rs`
- 0004 (one composition), 0007 (stdio actor is a peer), 0022 (remote control on the command
  stream), 0047 (verification through a protocol), 0050 (embedding protocols), 0057 (acceptance
  proofs); 0061–0069 decide the individual commands
