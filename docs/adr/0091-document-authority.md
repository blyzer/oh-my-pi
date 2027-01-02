# 0091. Documents have one authority: revisioned mutations and conflict-typed rebase

Status: accepted
Date: 2026-12-26
Area: runtime
Provenance: `AGENTS.md` owner rule ("Locked Deviations from pi") and `PHILOSOPHY.md` (lesson 4);
`9c85c97b6a` (first import), `de7a1c71a9` (document server in `omp-envd`)

## Context

`PHILOSOPHY.md` puts the force as "agents don't read files, they check out documents". Parallel
agents, language servers, the user's editor and subprocesses change the same files. A tool that
reads from disk, computes new text and writes it back silently discards whatever landed in between.

0037 decides how an ACP editor buffer enters this authority, and 0045 keeps the authority inside
`omp-envd`. This record states the contract they both rely on.

## Decision

- File edits MUST go through the document authority hosted by `omp-envd`, never through a tool's
  own disk read and write.
- A mutation MUST name the base revision it was computed against and a `StalePolicy`: `Fail`,
  `RebaseNonOverlapping`, or `ForceReplace` (explicit destructive replacement, only with proposed
  content).
- Rebase is three-way over base, head and proposal. It maps an edited range only through bytes that
  are unchanged and occur once in both base and head. It NEVER guesses.
- A range that cannot be mapped MUST surface as a typed conflict carrying ranges in base
  coordinates, never as a partial or best-effort write.
- Tolerance for what the model wrote belongs to the edit engine. The authority's rebase stays
  exact.

## Consequences

- Two writers editing disjoint, unambiguous regions both succeed, and the commit reports `rebased`.
- Overlapping or ambiguous edits fail and the caller reads again.
- Cost accepted: every edit needs a revision and a round trip over `omp.document.v1`. The Myers
  diff has a 50 ms deadline and then degrades to a coarser valid diff.
- Writers outside the authority, including shell commands, are not compare-and-swapped.

## Status in omp

Status: Partially implemented.

- `crates/envd/src/docserver/` implements the authority: `transaction.rs` (stale policies),
  `rebase.rs` (`rebase_edits`, `rebase_content`), `watch.rs`. The wire contract is
  `crates/proto/proto/omp/document/v1/document.proto`.
- The edit tools submit `RebaseNonOverlapping` (`crates/tools/src/edit.rs`, `edit/replace.rs`,
  `edit/apply_patch.rs`). The LSP paths in `crates/envd/src/tool_lsp.rs` use `Fail`.
- Tests: `crates/e2e/tests/p1_doc_race.rs` and the rebase tests in `transaction.rs`.

Gaps:

- `DocumentHost::commit_files` (`crates/envd/src/write_boundary.rs:302`) commits `ast_edit` through `commit_transaction` when a write boundary exists, and returns `AuthorityWrite::Unsupported` when it does not. That no-boundary disk path remains the settled non-authority writer. It is not reopened here.
- `AGENTS.md` and `PHILOSOPHY.md` now say exact, matching `rebase_edits`. The earlier "fuzzy" wording was the drift.

Traced writers:

- Traced 2027-01-02: in-workspace `write_plain` already calls `commit_transaction`. Outside-workspace plain writes stay on disk (ADR 0072; test `plain_write_resolution_accepts_absolute_and_parent_relative_targets`). Worktree file apply goes through `apply_restore_plan`. Subagent writes use the same tools, gated by `subagent_writable`; no separate apply-back writer was found. Extracted docx/pptx media now commits through `commit_transaction` as creates.
- Verified 2027-01-02: `document_media_commit_publishes_files_and_rewrites_placeholders` and `extracted_media_commits_through_the_document_server` passed on [BuildBuddy](https://app.buildbuddy.io/invocation/04257491-9b69-4d53-9256-c1bd91b11dee): 2 tests run, 2 passed. Other authority paths were not exercised by this focused run.

## Verify

```sh
rg -n "pub fn rebase_edits" crates/envd/src/docserver/rebase.rs
rg -n "StalePolicy::RebaseNonOverlapping" crates/tools/src/edit.rs
rg -n "fn validate_revisions" crates/tools/src/ast_edit.rs
```

**Expected:** rebase is implemented in envd, the edit tool submits `RebaseNonOverlapping`, and `ast_edit` has its own revision check. This does not run `p1_doc_race`, and it does not prove `ast_edit` is the only writer outside the authority.

## Re-audit (2027-01-01)

The typed-rebase contract is already this record. `DocumentHost` now commits `ast_edit` bytes through the authority. A writer that does not implement `commit_file` still uses its own disk path.

## Notes from hybrid ADR review (2027-01-02)

- 0101 (Edit Conflict) restated the typed rebase policy already present in this record. Source: closed PR #1019 / `origin/docs/omp2-adr-gaps-clean`. No new Decision text added.

## Settlement (2027-01-01)

EGM pass on `22a595d0b6`, recorded in `docs/research/egm-0091-0092-0094-2027-01-01.md`. Five personas, one model family, so not an independent multi-model review. The Elephant checked the cited symbols.

- Exact stands. `AGENTS.md` and `PHILOSOPHY.md` now say exact. The rebase code is not made fuzzy.
- `ast_edit` is not an accepted exception. When its writer implements `commit_files`, including `DocumentHost`, every prepared rewrite goes in one `commit_transaction`. A partial commit is rolled back to the previous bytes before the error is returned. A non-authority writer still uses the disk path. No live document-server commit was run for this change.

## References

- 0006 (policy on the host), 0007 (subagent filesystem isolation), 0028 (in-process shell),
  0037 (ACP editor base), 0045 (envd boundaries)
- `PHILOSOPHY.md`, "The eight lessons"; `AGENTS.md` "Locked Deviations from pi"
- `crates/envd/src/docserver/`
