# 0010. Durable memory is opt-in, project-banked SQLite with rebuildable indexes

Status: accepted
Date: 2026-08-22
Area: state
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history (`crates/memory/README.md`); no owner record.
Commits `f4fe669bee` (multiprocess-safe store and embedding worker), `9ec63f4687` (schema migration)

## Context

A journal (0005) records one session. Facts worth keeping across sessions need a store that
outlives them, that several omp processes can write at once, and that does not leak one project's
facts into another. Retrieval indexes change with models and algorithms, so they cannot be the data.

## Decision

- Memory is off by default (`MemoryBackend::Off`). Off opens no files, performs no effects, and
  advertises no capability or tool. The one other backend is Mnemopi.
- Durable SQLite rows and retention cursors are authoritative. FTS, vector, graph, and recall-cache
  state are derived, generation-fenced projections that MUST be rebuildable without changing
  memory identity. A stale index is ignored, not trusted.
- Bank identity comes only from roots the environment supplies: the canonical primary repository
  root, else the workspace root. Memory NEVER probes Git itself.
- Scoping is `global`, `per-project` (default), or `per-project-tagged` (write project, recall
  project then shared). Legacy banks are adopted only when every row names the exact same root.
- Automatic hooks (first-turn recall, retention) belong to the top-level session only, so
  subagents do not duplicate them.
- Embedding runs in an isolated worker with deadlines; recall works lexically without vectors.

Memory is a cross-session knowledge store, not session state. What the model saw of it must reach
the session through the journal like any other input (0005).

## Consequences

- A session works identically with memory off; no lifecycle operation depends on the bank.
- Indexes can be replaced or dropped without migration of the facts.
- Rewind and fork do not undo a memory write. This follows from the store being outside the
  journal and is a deliberate limit on 0006.
- Cost accepted: a second durable store with its own schema, migration, and locking.

## Status in omp

**Partial.** `crates/memory` implements banks, recall, retention, and the store. `omp-envd` starts
the runtime (`crates/envd/src/memory.rs`), registers `retain`, `recall`, `reflect`, and memory-edit
tools and the `memory://` resolver when the backend is on, and the app's `/memory` operations use it.

Not wired (no caller found outside `crates/memory` and the `omp-envd` wrapper):

- first-turn recall and automatic retention (`recall_first_turn`, `retain_settled`,
  `shutdown_flush`);
- memory in the model prompt: `prompt_snapshot` is called only by `/memory` view, and `omp-driver`
  does not use `omp-memory` beyond its embedding feature flag;
- fact extraction: nothing drains `pending_extractions`;
- `reflect`: no caller of `ReflectionBridgeHost::bind`, so it returns "host is unavailable".

Placement does not match the scoping model. The runtime receives the per-project state directory,
so without `db_path` banks sit under `<data>/projects/<hash of project root>/memory/mnemopi/`.
The shared bank is therefore per project directory, and linked worktrees, which hash to different
directories, do not share a database although `BankScopeInput` says they get the same identity.

## References

- `crates/memory/README.md`, `crates/memory/src/{bank,runtime,session,store}.rs`
- 0005 (session state stays in the journal), 0006 (what lifecycle operations do not cover), 0017
  (the host owns the store), 0019 (local embedding dependencies), 0031 (auxiliary model lanes),
  0038 (`memory://`)
