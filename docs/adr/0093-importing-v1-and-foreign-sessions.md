# 0093. Earlier installs and foreign sessions are copied once into native form

Status: accepted
Date: 2026-12-26
Area: state
Provenance: reconstructed from code and history. The numbered "owner decisions" below are cited in comments under `crates/driver/src/v1_import/`; no record in `docs/adr/` holds their original text.

## Context

Users arrive with an omp v1 (TypeScript) install, and with transcripts from omp v1, Claude Code and Codex. A session here is a `.oms` journal that replays into one tree (0003). Reading a foreign format live would give the engine a second history and configuration dialect to keep correct for as long as that format changes. That this drove the design is inferred.

## Decision

Numbers in parentheses are the owner decision numbers the code cites.

1. Import is one-way conversion into native form. The engine NEVER reads v1 data as live state, and nothing is exported back.
2. Imports only copy (#2). Nothing under a v1 root is written, moved or deleted.
3. The first run imports automatically (#1): every v1 profile into the same-named v2 profile, the v1 default into the v2 default (#8). `omp config import-v1` runs the same steps and offers a dry run. A data directory other than the process default imports nothing.
4. Each step is idempotent through a per-profile marker. A set marker is final, even if v1 data changes later. The sessions step is the exception: the imported journals are its record.
5. Sessions convert when picked (`/resume @v1`); bulk conversion happens only on `--sessions` (#4). A transcript changed since its import converts into a new journal and leaves the earlier one.
6. Claude Code and Codex transcripts convert through the same converter and the same "already imported" index as v1.
7. A converted journal MUST record its provenance and keep the exact source bytes as a content-addressed blob (0009).
8. Conversion MUST publish atomically: write a hidden sibling file, then rename.
9. What has no v2 equivalent is reported, never dropped silently. Unmapped v1 settings are also written as comments in `config.cfg`, with secrets redacted (#6).
10. A v1 XDG root that v2 shares is reported and never acted on (#9).
11. v1's secret placeholder key becomes v2's unless v2 already has one (#10), so placeholders in imported sessions still resolve.
12. v1 custom agents become class cfgs and agent-scoped rules (#11, option A), layered as in 0013. v1 slash-command Markdown files become prompt templates (#12). The Claude-format marketplace registry, installed plugins and cache carry over (#14).
13. An importer is the one place the old names may be read: `PI_*` variables and v1 paths are read by the v1 locator only (see 0096).

## Consequences

- Rewind, fork, resume and rendering need no knowledge of foreign formats.
- A source format change breaks import only, never stored sessions.
- A marker means a file that appears in v1 afterwards is not picked up.
- Costs: conversion is lossy in the tree (the retained bytes are not replayed), raw copies take disk space, and each new v1 data class needs its own step.

## Status in omp

Status: Partially implemented

- `crates/driver/src/v1_import/mod.rs` has `plan`, `run`, `first_run`; `step.rs` registers the steps and markers; `first_run` is called from `crates/driver/src/registry.rs`; `crates/app/src/config_cmd.rs` implements `omp config import-v1`.
- `crates/driver/src/v1_import/sessions.rs` handles listing, placement, subagent journals, artifacts and pins.
- `crates/app/src/session_import.rs` and `session_import/convert.rs` convert `Claude`, `Codex` and `Omp1` (`ForeignFormat`) and store the source bytes and provenance.

Gaps:

- `session_import::prepare`, the `--from-claude` / `--from-codex` path, calls `import_file` straight into the final destination and does not remove it on error or on an empty result. Rule 8 holds for the picker (`import_picked`) but not here.
- `import_claude` skips records marked `isSidechain` or `isMeta`, so Claude subagent sidechains are not imported.
- No importer for `pi` sessions was found in `ForeignFormat`.
- Decisions #3, #5, #7 and #13 are cited nowhere in the files searched (`crates/driver/src/v1_import/`, `crates/app/src/`), so their content is unknown.

Unverified: no build, test or import was run for this record.

## Verify

```sh
rg -n "pub fn first_run" crates/driver/src/v1_import/mod.rs
rg -n "pub enum ForeignFormat" crates/app/src/session_import.rs
```

**Expected:** first-run import and the foreign-format enum are present. This does not prove the Claude/Codex path publishes atomically, and it does not prove a pi-session importer is absent.

## References

- `crates/driver/src/v1_import/{mod,step,sessions,settings,agents,locate}.rs`, `crates/app/src/session_import.rs`, `crates/driver/README.md`
- 0003 (one tree from one journal), 0009 (artifacts), 0012 and 0013 (convars and cfg layering), 0096 (clean cutover)
