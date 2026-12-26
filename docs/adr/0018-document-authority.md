# 0018. Documents have one authority: revisioned leases and conflict-typed rebase

Status: accepted
Date: 2026-08-08
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Locked Deviations from pi") and `PHILOSOPHY.md` (lesson 4);
`9c85c97b6a` (first `rebase_edits`), `de7a1c71a9` (moved into `omp-envd`)

## Context

`PHILOSOPHY.md` states the force: "agents don't read files, they check out documents". Parallel
agents, language servers, the user's editor and subprocesses all change the same files. A tool that
reads from disk, computes new text and writes it back silently discards whatever landed in between.
The same file also has to be served the same way whether the project is local or behind a socket.

## Decision

- File edits MUST go through the document authority hosted by `omp-envd` (0017), never through a
  tool's own disk read and write.
- Opening a document MUST return a lease and a committed head carrying a `Revision`: a sequence
  number and a content hash. A lease identifies an open; it is not an exclusive lock.
- A mutation MUST name the base revision it was computed against and a `StalePolicy`:
  `Fail` (reject unless the base is the head), `RebaseNonOverlapping`, or `ForceReplace` (explicit
  destructive replacement, only with proposed content).
- Rebase MUST be a three-way operation over base, head and proposal that maps an edited range only
  through bytes which are unchanged **and unique** in both base and head. It NEVER guesses.
- A range that cannot be mapped MUST surface as a typed conflict carrying the ranges in base
  coordinates, never as a partial or best-effort write.
- The authority MUST NOT expose provisional rebase or formatting candidates as a document head.

## Consequences

- Two agents editing disjoint regions of one file both succeed, and the commit reports `rebased`.
- Overlapping or ambiguous edits fail and the caller has to reread.
- Fuzzy matching of what the model *wrote* is the edit engine's job (0041). The authority's rebase
  is exact, so tolerance for model error and tolerance for concurrency stay separate.
- Cost accepted: every edit needs a lease, a revision and a round trip over `omp.document.v1`. The
  diff is Myers with a 50 ms deadline and degrades to a coarser valid diff past it.
- Writers outside the authority are not compare-and-swapped; the authority can only observe them
  through file watching.

## Status in omp

**Partial.** `crates/envd/src/docserver/` implements it: `actor.rs` (store, leases),
`transaction.rs` (stale policies, multi-document commit), `rebase.rs`, `watch.rs`. The wire contract
is `crates/proto/proto/omp/document/v1/document.proto`. The edit tools submit
`RebaseNonOverlapping` (`crates/tools/src/edit.rs`, `edit/replace.rs`, `edit/apply_patch.rs`);
LSP-originated edits in `crates/envd/src/tool_lsp.rs` use `Fail`. Proof:
`crates/e2e/tests/p1_doc_race.rs` and the rebase tests in `transaction.rs`.

Gaps:

- `ast_edit` bypasses the authority: `crates/tools/src/ast_edit.rs` stages temporary files, renames
  them over the target and restores with `fs::write`, guarded by its own `validate_revisions`.
- `AGENTS.md` and `PHILOSOPHY.md` say "fuzzy 3-way rebase". The implemented rebase is not fuzzy;
  `rebase.rs` accepts only uniquely unchanged regions.

## References

- `PHILOSOPHY.md`, "The eight lessons" (The Architecture); `docs/architecture/processes.md`
- 0017 (the daemon that hosts the authority, extended here), 0012 (subagent filesystem isolation
  reduces contention before it reaches this layer), 0041 (the edit engine that submits to it),
  0002 (one owner for the complexity)
- `crates/envd/src/docserver/`, `crates/envd/src/docs.rs`
