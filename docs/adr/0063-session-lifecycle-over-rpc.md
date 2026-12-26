# 0063. A host binds, clears and probes sessions over RPC

Status: proposed
Date: 2026-12-26
Area: state
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `1459332dc8`, `cee0ace9bb`,
`1b2627eb82`

## Context

v1 serves hosts that pre-spawn processes and key conversations by their own ids:

- `open_session {sessionDir?, sessionId?, provider?, modelId?}` continues the named or newest
  session, or starts one.
- `clear_context` does what `/clear` does: same id, title and file; returns `droppedCount`.
- `get_session_lease {sessionIds}` returns `held` and `unknown` without taking ownership.

omp2 already has:

- `SessionHome::create(path)` and `open(path)`; RPC `new_session` and `switch_session`, the latter
  by path only. A session's id is its journal file stem.
- `/clear`: `ChatControl::reset_context` journals a compaction with method `clear` and an empty
  summary and returns the dropped count.
- One exclusive advisory lock per journal (`<file>.lock`, `WriterLock` in
  `crates/journal/src/lib.rs`), which is what "a running process owns this session" means.

## Decision

1. `clear_context` calls the `/clear` operation, moved out of the interactive controller (0060).
   It fails with `session_busy` during a turn and fires the same session-reset hook.
2. `get_session_lease` probes each journal's writer lock and releases it at once. It MUST NOT open
   the journal: opening truncates an uncommitted tail. Unprobeable ids are `unknown`.
3. `open_session` resolves in the project's sessions directory, continues or creates, and is a
   no-op when that session is already active. A host-chosen id names the journal file and MUST be
   validated as a single path component.
4. A saved model that cannot be restored fails the command and keeps the current session; history
   is never sent to a different model without explicit `provider` and `modelId`.
5. Arbitrary `sessionDir` values are accepted only once omp2's per-project state layout (0017
   owns the effects) says where such sessions may live.

## Consequences

- Session ids chosen by v1 hosts are UUIDs, omp2's are generated names; both must be accepted.
- A lease probe is advisory: the answer can be stale as soon as it is returned.
- Clearing stays reversible by rewinding past the boundary, because nothing is deleted (inferred
  from the compaction being one more journal entry).

## Status in omp

**Partial.** Create, open, switch, `/clear` and the writer lock exist. None of the three commands
is served, `new_session` over RPC takes no id, and the model-restore rule was not verified in
omp2.

## References

- `crates/driver/src/headless/kernel.rs`, `crates/app/src/chat_control.rs`,
  `crates/app/src/rpc_mode.rs`, `crates/journal/src/lib.rs`
- 0005 (journal is the authority), 0006 (lifecycle derives from it), 0009 (importing earlier
  sessions), 0060 (parity policy), 0062 (moving within a session)
