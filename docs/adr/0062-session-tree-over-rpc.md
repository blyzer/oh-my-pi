# 0062. RPC reads and moves the session tree through projections of the journal

Status: proposed
Date: 2026-12-26
Area: state
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `db8f939f3e`, `cb94bcb5eb`,
`9da6e8cc15`

## Context

v1 lets a host read history and move within it: `get_entries {since?}` returns the append history
and `leafId`; `get_tree` the raw tree; `navigate_tree` moves the leaf in the same file, optionally
summarizing the abandoned branch (`abort_branch_summary` cancels that); `fork {entryId?}` writes a
new session file; `set_label` bookmarks an entry.

omp2 already has:

- A branching journal: an entry's `prior` names its parent. `session_ops::journal_tree` reads it
  lock-free with `Journal::scan` and returns id, parent, kind, preview, `live` and `head` for the
  `/tree` panel (`crates/chat/src/overlays/tree.rs`).
- `Session::rewind`, behind `/rewind` and `/tree`.
- `/fork [entry]`: `SessionHome::fork` copies the whole journal and local files, then rewinds.
- RPC `branch`, which is the same copy-then-rewind, and `get_branch_messages`.

It has no entry bookmarks (the journal's `label` is an operation label; the tree panel omits
`Shift+L`) and no branch summarizer was found.

## Decision

1. `get_entries` and `get_tree` return the rows of the journal tree the `/tree` panel uses, with
   journal entry ids and `leafId`. Raw patches NEVER cross the RPC boundary (0007), so the payload
   is not v1's `SessionEntry` union. `since` is an entry id; an unknown one fails.
2. `navigate_tree {entryId}` is the existing rewind: same file, refused while busy, with the same
   extension hooks as `/rewind`. It returns `editorText` when the target is a user message.
3. `fork {entryId?}` is the existing fork: without an id a full copy, with one a copy rewound
   there. `branch` stays; the two MUST share one implementation (0056).
4. `summarize`, `customInstructions` and `abort_branch_summary` are refused as unsupported until
   branch summarization is decided on its own.
5. `set_label` is deferred. A bookmark must be session state visible on every branch (0005), which
   needs a new journal element, not reuse of the operation label.

## Consequences

- Hosts get a tree without a second history model.
- omp2's fork keeps the abandoned entries in the new file; v1's writes only the path to
  `entryId`. A host must not treat fork as a way to strip history.
- `Session::rewind` stages the target as the next entry's `prior`. Whether a move with no later
  entry survives reopening is not verified and needs a conformance case before adoption.

## Status in omp

**Partial.** Tree read, rewind and fork exist for the terminal UI; RPC exposes `branch` and
`get_branch_messages` only. Labels and branch summaries are not implemented.

## References

- `crates/app/src/chat_services/session_ops.rs`, `crates/session/src/session.rs`,
  `crates/session/src/rewind.rs`, `crates/driver/src/headless/kernel.rs`
- 0005 (the tree), 0006 (rewind and fork derive from it), 0007 (no patches to actors), 0056,
  0060 (parity policy), 0063 (session transitions)
