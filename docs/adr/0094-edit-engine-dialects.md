# 0094. One edit engine speaks several versioned dialects

Status: accepted
Date: 2026-12-26
Area: tools
Provenance: reconstructed from code and history (`5c35e7bc9c`, `a3fccb6150`); `PHILOSOPHY.md` ("The two bets") states the force; the write path rule is an `AGENTS.md` owner rule ("Locked Deviations from pi").

## Context

`PHILOSOPHY.md` argues that the same model lands or fails depending on the edit format, so one syntax does not suit every model. A separate tool per syntax would grow the permanent roster (0024). An unversioned syntax change would make recorded calls unreadable (0026).

## Decision

1. There is one `edit` tool. Its syntax is a registered revision (`family.n`), never a mutable mode flag. The selectable revisions are `hl.1`, `rep.2`, `patch.2`, `apply_patch.1` and `sloppy.1`. `rep.1` and `patch.1` are historical and MUST NOT be selectable.
2. Parsing, matching, preview and staging for the five modes (hashline, replace, patch, apply_patch, sloppy) MUST live in `omp-edit`, pure over `FileSource` and `EditStore`. The host owns persisted bytes.
3. Writes go through the envd document authority (versioned compare-and-swap, exact three-way rebase, typed conflict ranges). This is an `AGENTS.md` rule and applies to every dialect.
4. The revision is selected in this order, first match wins: embedder pin; strict-edit mode (`OMP_STRICT_EDIT_MODE`, forces `hl.1`); the catalog model rule; `OMP_EDIT_DIALECT`; the `sv_tools_edit_dialect` convar; `hl.1`.
5. Model preference MUST be catalog data (`edit-revision` in KDL, 0017), never a model-name branch.
6. A recorded call from another revision is shown to the model only through an explicit `lift` (0026).
7. Model-facing edit errors stay byte-identical to the TypeScript implementation, because models are trained on those messages (`crates/edit/README.md`).

## Consequences

- A new syntax is a new revision in one engine, sharing matching and diff rendering.
- Concurrency and conflict rules do not vary by dialect.
- Argument repair and grammar ownership stay where 0020 and 0021 put them.
- Cost: five parsers, their prompts (`crates/edit/prompts`) and parity fixtures (`crates/edit/tests`) to maintain.
- Approved rule 8 preserves the existing warned, line-anchored fallback for unresolved hashline insert-after and paste-after operations. It does not resolve a block span.
- The lowered edit targets the supplied anchor, not a syntax boundary. Expanding this exception requires review of approved rule 8.

## Status in omp

Status: Partially implemented

- `crates/edit/src/modes/` holds the five modes.
- `crates/tools/src/edit.rs` registers the revisions and `resolve_edit_revision` implements the order in rule 4.
- `crates/envd/src/tools/registry.rs` and `tools/roster_host.rs` read the two environment variables, the model rule and the setting.
- `crates/catalog/compat/providers/aiand.kdl` and `aimlapi.kdl` select `sloppy.1`.
- `sv_tools_edit_dialect` is declared in `crates/tool-settings/src/lib.rs`.
- Approved rule 8 describes existing hashline behavior in `resolve_block_edits` (`crates/edit/src/modes/hashline/block.rs:130-174`). Its `native_block_resolver` calls `omp_ast::block_range_at`.
- `unresolved_insert_after_block_lowers_and_warns` in `crates/edit/tests/hashline_apply.rs:308` checks insertion lowering with a warning. This test was read, not run for this amendment.
- Within the lowering branch in `block.rs`, `STRUCTURAL_CLOSER_RE` selects warning text, not the target. It also has five uses in `hashline/apply.rs:528-905`; this amendment makes no claim about those uses.

Gaps:

- The model rule is the `default` role's catalog `edit_revision`, read by `configured_model_edit_revision` (`crates/envd/src/tools/registry.rs:1066`) when the environment is composed. The Re-audit (2027-01-01) accepts that lookup. It is not an open implementation gap. A change to the model serving the turn requires the proposed amendment below to be accepted first.
- Both production callers leave the cascade's `strict` flag false, so an unknown or historical value in `OMP_EDIT_DIALECT` or the convar falls through silently.
- The only history lift found in `crates/tools/src/edit.rs` is `rep.1`/`rep.2` to `hl.1` (`lift_replace_to_hashline`).
- `crates/edit/README.md` describes a `Session` and `EditWriter` that drive preview and apply; no use of them outside `omp-edit` was found by search.
- Doc comments in `crates/tools/src/edit.rs` call the setting `edit.revision`, which is not the convar name.

Unverified: no tests were run; the byte-identity of error messages (rule 7) and the document-authority path (rule 3) were not traced for each dialect.

For approved rule 8, real-world fallback frequency was not measured. Block-resolution and lowering behavior in replace, patch, apply_patch and sloppy were not audited.

## Verify

```sh
rg -n "pub fn resolve_edit_revision" crates/tools/src/edit.rs
rg -n "pub fn engine_for" crates/edit/src/modes/mod.rs
rg -n "native_block_resolver|STRUCTURAL_CLOSER_RE|Cursor::AfterAnchor" crates/edit/src/modes/hashline/block.rs
rg -n "fn unresolved_insert_after_block_lowers_and_warns" crates/edit/tests/hashline_apply.rs
```

**Expected:** the revision cascade and the single mode-engine constructor are present. This does not prove the dialect follows the model serving the turn, and it does not prove model-facing errors are byte-identical to v1.

The added searches locate the hashline resolver, closer check, line-anchor cursors and existing insertion-lowering test. They do not run that test or prove branch ordering, warning delivery, resolver exclusivity or behavior in other dialects. They close no residual gaps.

## Re-audit (2027-01-01)

Anchoring, dialect selection and the one-engine rule are already this record, with the authority rule in 0091. `resolve_edit_revision` and `engine_for` are still the construction points. Rule 4's catalog model rule is the `default` role's `edit_revision`, read by `configured_model_edit_revision`. That satisfies the written rule. It is not amended to require the model serving the turn.

## Settlement (2027-01-01)

EGM pass on `22a595d0b6`, recorded in `docs/research/egm-0091-0092-0094-2027-01-01.md`. Rule 4 stands as written. The `default` role catalog lookup is accepted. Rule 3's "fuzzy" wording was a quote of the old `AGENTS.md` line and now says exact, matching 0091.

## Amendment (2027-01-02): approved rule 8 — hashline block resolution

Rules 1–7 and the 2027-01-01 settlement remain unchanged. This amendment was approved on 2027-01-02.

### Notes from hybrid ADR review (2027-01-02)

- 0100 (Edit Anchoring) and 0103 (Edit Composition) restated constraints already recorded in rules 2 and 3. Source: closed PR #1019 / `origin/docs/omp2-adr-gaps-clean`. No new Decision text added.
- 0102 (Edit Errors): weaker requirement than rule 7; left as note (unverified in 0094).
- 0104 (Tree-sitter): new content (intentional lowering fallback); recorded here as approved rule 8.

### Approved rule 8

Tree-sitter through `omp_ast::block_range_at` is the primary resolver for hashline block spans. Language selection follows the file path, not only Rust.

When `native_block_resolver` returns no span, `InsertAfter` or `PasteAfter` MAY lower to an `Insert` or gap `Paste` at `Cursor::AfterAnchor`. A diagnostic warning MUST accompany that lowering.

This exception runs before `Unresolved` is consulted, in both preview and apply. Other unresolved block operations MUST be dropped under `Unresolved::Drop` or return an error under `Unresolved::Throw`.

## Proposed amendment — not accepted: serving-model edit revision

The 2027-01-01 settlement stands. This text is not a Decision.

If the owner later accepts this amendment, replace rule 4's "the catalog model rule" step with: the catalog `edit-revision` of the model serving the current turn, looked up when the edit tool is invoked, not the `default` role's model frozen at composition. Until that acceptance, `configured_model_edit_revision` stays the composition-time default-role lookup.

## References

- `PHILOSOPHY.md`, "The two bets"; `AGENTS.md`, "Locked Deviations from pi"
- `crates/edit/README.md`, `crates/tools/src/edit.rs`, `crates/envd/src/tools/registry.rs`
- 0017, 0020, 0021, 0024, 0026, 0037 (editor-supplied document base)
