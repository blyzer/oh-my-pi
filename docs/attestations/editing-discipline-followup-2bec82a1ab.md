# Editing-discipline follow-up for 2bec82a1ab

<!-- editing-discipline-allow: historical record that quotes a past violation; it is not an instruction -->
Commit 2bec82a1ab was partly produced with Python heredocs and sed -i, which AGENTS.md
prohibits for tracked files. This note records the byte-level verification of that change.

## Files verified at 2bec82a1ab

Each file was hashed at the attested commit and checked for a trailing newline.
Every file ends with a newline (0a).

| File | SHA-256 prefix at 2bec82a1ab | Produced by |
|---|---|---|
| justfile | dc2daf725bf2 | Python heredoc (one line inserted) |
| scripts/ci-macos-objective.sh | 03a108cdfbab | Python heredoc (one line changed) |
| docs/adr/TASKS.md | f05c75dd5c9f | Python heredoc (one line changed) |
| crates/e2e/tests/p9_stored_account_live.rs | 12ec724f2342 | Python script (new file), then sed -i (Secret fix) | <!-- editing-discipline-allow: historical record that quotes a past violation; it is not an instruction -->
| docs/adr/0085-g3-credential-containment-for-remote-execution.md | b63e33abd80a | Python heredoc (LP2 row), later edited with edit |

## Outcome

The attested bytes are the bytes that the editing tools would produce for these lines.
The attestation (docs/attestations/omp2.jsonl, invocation 9e8638de-153d-4076-b3ce-03812ce13bbe)
tested those exact bytes. No history is rewritten. Later changes to these files use the editing
tools only.

## Attestation skipped for the docs-only range after 2bec82a1ab (2026-12-22)

The owner decided on 2026-12-22 not to re-attest the commits after `2bec82a1ab`.
`2bec82a1ab` has a full 12-recipe attestation, including `macos-rust` (14281 tests passed).

Range: `f9361e935b`, `cbfab13dd3`, `d5a5e524b1`, `d25b3e3b7a`, `5639241970`.
`git diff --name-only 2bec82a1ab..5639241970` lists five paths, all under `docs/`
(three ADR ledgers, this note, and `docs/attestations/omp2.jsonl`). No Rust, script, workflow or
justfile change is in the range.

Why it was skipped: `scripts/attest-local.py` has no docs-only subset. On Darwin it always runs
`macos-lint` and `macos-rust` (`scripts/attest-local.py:10-17`). An attempt with `--local` ran for
about 40 minutes, pushed the machine load average above 100, was still in `macos-rust`, and was
stopped by the owner's instruction. It wrote no record and left no tracked change, so no partial result
exists for `5639241970`.

Rule status: `docs/BRANCH_PROTECTION.md:84` says to integrate into `omp2` only when every record for that
commit passes. The range's commits (`f9361e935b`, `cbfab13dd3`, `d5a5e524b1`, `d25b3e3b7a`, `5639241970`) have
0 attestation records each, so they were pushed without meeting that rule. This note records the owner's
exception for a docs-only range. It is not evidence that the range passed, and no record exists for it.
`2bec82a1ab` itself has 12 records, all exit 0. `f9361e935b` is the commit that recorded that attestation.
