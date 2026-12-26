# 0061. Queued input is addressable and recoverable over RPC

Status: proposed
Date: 2026-12-26
Area: control-plane
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `dddaa27aa2`, `2e95b9fdf3`,
`cc9fd489dc`, `82e8e939a7`

## Context

A host that accepts typing while the agent works needs to take input back, move it up, or send it
now. v1 offers:

- `remove_queued_message {message, queue}` and `promote_queued_message {message}`, matching by the
  queue chip's text; promotion moves a follow-up to the end of steering.
- `abort_and_restore_queue`: withdraws user-authored queued input, aborts, returns it with images.
- `abort_and_deliver_queue`: aborts a streaming run and continues it with the queued input.

omp2 already holds both queues in the tree (`crates/agent/src/steering.rs`): steering under
`<queues><steering>`, follow-ups as `<prompt kind=queued status=pending id=queued-…>` under
`<queues><prompts>`. `Up::Unqueue` removes all non-peer steering and returns the texts, without
attachments. The interactive controller has `HostCommand::Dequeue` by prompt id, and Esc and
dequeue in `crates/chat/src/host.rs` put the text back into the composer. Over RPC there is
`steer`, `follow_up` and `abort_and_prompt`; `get_state` reports `queuedMessageCount` but no items
or ids.

## Decision

1. Queued items are addressed by a stable id, never by text. `get_state` MUST list both queues with
   id, text and attachments. Follow-ups already have ids; steering nodes need one.
2. `remove_queued_message` and `promote_queued_message` take that id and report `removed` or
   `promoted: false` when the item has already been consumed.
3. Removal and promotion are journal patches made by the session's writer (0005), so replay shows
   the same queue.
4. `abort_and_restore_queue` withdraws both queues and returns text and attachments. Peer messages
   (the `hub` marker) are never returned or dropped.
5. `abort_and_deliver_queue` interrupts and continues with the queued input, answering
   `aborted: false` when nothing is streaming or queued.
6. v1's `resume` (continue the agent) MUST NOT be served by omp2's `resume`, which unpauses
   (0060). v1's meaning needs a different name or an explicit, documented divergence.

## Consequences

- Duplicate messages are no longer ambiguous; v1 hosts must send ids instead of text.
- `Up::Unqueue` must carry attachments, or a restored draft loses its images.
- Items already moved into a turn cannot be withdrawn. v1 also recovers input claimed by the live
  run but not yet recorded; omp2 has no such intermediate state to recover (inferred from
  `consume_steering`, which moves items into the turn in one patch).

## Status in omp

**Partial.** Queues, ids for follow-ups, unqueueing steering and dequeue in the terminal UI are
implemented. None of the four commands exists over RPC, there is no promotion operation, and
steering items have no id.

## References

- `crates/agent/src/steering.rs`, `crates/agent/src/dispatch.rs`, `crates/chat/src/host.rs`,
  `crates/app/src/chat_control.rs`, `crates/app/src/rpc_mode.rs`
- 0005 (queues are part of the tree), 0007 (input returns as queued items), 0016 (abort is a
  guarantee), 0060 (parity policy)
