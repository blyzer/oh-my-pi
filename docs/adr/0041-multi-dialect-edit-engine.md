# 0041. One edit engine speaks several versioned dialects

Status: accepted
Date: 2026-08-22
Area: tools
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; `PHILOSOPHY.md` (bet 1, lesson 8) states the
forces; `9c85c97b6a` (hashline), `5c35e7bc9c` (foreign dialects), `a3fccb6150` (registered
dialects), `de7a1c71a9` (`omp-edit`)

## Context

`PHILOSOPHY.md` argues that the same model lands or flails depending on the edit format, so no one
syntax suits every model. Separate tools per syntax would grow the roster (0035), and unversioned
syntax changes would make old transcripts unreadable.

## Decision

- There is one `edit` tool. Its syntax is a registered revision (`family.n`), never a mutable mode
  flag: `hl.1`, `rep.2`, `patch.2`, `apply_patch.1`, `sloppy.1`. `rep.1` and `patch.1` are
  historical and MUST NOT be selectable.
- Parsing, matching, preview and staging for all five modes (hashline, replace, patch,
  apply_patch, sloppy) MUST live in `omp-edit`, pure over `FileSource` and `EditStore`. Persisted
  bytes belong to the host.
- Selection order: embedder pin, strict mode (`OMP_STRICT_EDIT_MODE`, forces `hl.1`), catalog
  model rule, `OMP_EDIT_DIALECT`, the `sv_tools_edit_dialect` setting, then `hl.1`.
- Model preference is catalog data (`edit-revision` in KDL), never a model-name branch (0025).
- Recorded calls from an older revision are lifted into the current one (0037).
- Model-facing edit errors stay byte-identical to the TypeScript implementation, because models are
  trained on those messages (`crates/edit/README.md`).

## Consequences

- A new syntax is a new revision in one engine, sharing matching, path policy and diff rendering.
- Commit goes through the document authority (0018), so concurrency rules do not vary by dialect.
- Cost accepted: five parsers, their prompts and grammars (`crates/edit/prompts`), and parity
  fixtures to maintain.

## Status in omp

**Partial.** `crates/edit/src/modes/` implements the five modes, with tests in
`crates/edit/tests/`. Registration and the cascade are in `crates/tools/src/edit.rs`;
`crates/envd/src/tools.rs` resolves the revision and builds the selected tool. Provider catalogs
such as `crates/catalog/compat/providers/aiand.kdl` select `sloppy.1`.

Gaps:

- The model rule is read from the `default` role's model when environment declarations are built
  (`configured_model_edit_revision`), against the embedded catalog. It is not derived per model
  actually serving a turn.
- `omp_edit::Session` and `EditWriter`, the orchestration the README describes, have no caller
  outside `omp-edit` and its tests; `crates/tools` drives the mode engines itself.
- Doc comments in `crates/tools/src/edit.rs` call the setting `edit.revision`; the convar is
  `sv_tools_edit_dialect` (`crates/envd/src/tool_settings.rs`).

## References

- `PHILOSOPHY.md`, "The two bets" and lesson 8
- 0035 (one roster slot), 0037 (versioned tools and `lift`), 0028 and 0029 (argument repair and
  grammars), 0018 (commit path, which constrains every dialect), 0025 (catalog data)
- `crates/edit/README.md`, `crates/tools/src/edit.rs`
