# Editing-discipline follow-up for 2bec82a1ab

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
| crates/e2e/tests/p9_stored_account_live.rs | 12ec724f2342 | Python script (new file), then sed -i (Secret fix) |
| docs/adr/0085-g3-credential-containment-for-remote-execution.md | b63e33abd80a | Python heredoc (LP2 row), later edited with edit |

## Outcome

The attested bytes are the bytes that the editing tools would produce for these lines.
The attestation (docs/attestations/omp2.jsonl, invocation 9e8638de-153d-4076-b3ce-03812ce13bbe)
tested those exact bytes. No history is rewritten. Later changes to these files use the editing
tools only.
