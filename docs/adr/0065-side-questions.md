# 0065. Side questions are cancellable, and history waits for a journal shape

Status: proposed
Date: 2026-12-26
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `bd75905f28`

## Context

v1's `btw {question, recordId?, inject?}` runs one extra model turn beside the main agent without
entering its transcript, streams `btw_delta` and `btw_record` frames, keeps a per-session history
with follow-ups (`get_btw_history`), and allows one at a time; `btw_cancel` stops it. With
`inject` the answer may carry a steering prompt for the main session.

omp2 has `/btw` in the terminal UI. `session_ops::btw` (`crates/app/src/chat_services`) composes
an ephemeral kernel with no tools on the session's model, seeds it with a context string, streams
text deltas, then deletes its journal. There is no history, no follow-up topic and no `inject`.
Dropping the receiver stops delta delivery but not the turn: nothing cancels `run_turn`.

## Decision

1. `btw` and `btw_cancel` are served over RPC from the same side-question operation as `/btw`
   (0056), moved behind a controller-level service (0060).
2. The operation MUST return a handle whose cancellation stops the model request (0016). This fix
   applies to the terminal panel too.
3. One side question runs per session. It neither blocks nor is blocked by the main turn.
4. Frames carry a `recordId`; `recordId` as a follow-up and `inject` are refused until history
   exists.
5. `get_btw_history` is deferred. If history is kept it MUST be journaled in the session tree and
   excluded from the model projection (0005), not written to a side store.

## Consequences

- Hosts can offer side questions without touching the conversation or its prompt cache.
- Answers are lost on disconnect until history is decided; the ephemeral journal is removed.
- Each question composes a kernel; the cost was not measured.

## Status in omp

**Partial.** `/btw` works in the terminal UI. No RPC command, no cancellation, no history.

## References

- `crates/app/src/chat_services/session_ops.rs`, `crates/chat/src/overlays/side.rs`,
  `crates/chat/src/commands/session.rs`
- 0005 (no authority outside the tree), 0016 (cancellation), 0032 (banded prompts), 0060
  (parity policy)
