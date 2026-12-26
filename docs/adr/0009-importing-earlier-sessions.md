# 0009. Foreign sessions are converted once into native journals

Status: accepted
Date: 2026-09-03
Area: state
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. Commits `afc70c6cb4` (import
surface), `d3d7c61fc4` (journal-based kernel), `7bdbaa932a` (broadened import)

## Context

Users arrive with history from other agents. A session in omp is a `.oms` journal that replays into
one tree (0005). Reading a foreign transcript in place would give the engine a second history
dialect to fold, resume, and keep correct for as long as the foreign format changes. That this
drove the design is inferred; no document states it.

## Decision

- Import is a one-way conversion into a new native journal. After it, the session is an ordinary
  `.oms` session and the engine NEVER reads the source again. There is no export back.
- The supported sources are Claude Code and Codex JSON-line transcripts (`ForeignFormat`). The
  converter lives in the app adapter (`crates/app/src/session_import/`) and writes through
  `Session`, so imported history uses the same fold as live history.
- The exact source bytes MUST be stored as a content-addressed blob (0008) and referenced from
  `<meta>` with format, source path, source id, working directory, timestamps, record count, and
  malformed-row count. What conversion drops stays recoverable.
- Records with no native equivalent are kept as tagged nodes carrying the raw foreign record.
- A picker import MUST accept only a `.jsonl` file under that source's transcript directory
  (`CLAUDE_CONFIG_DIR` or `~/.claude`; `~/.codex`), build into a hidden sibling file, and rename
  into place. An empty or failed conversion leaves no resumable partial journal.

Entry points: `omp --from-claude`, `omp --from-codex`, and the chat host's foreign-session picker.

## Consequences

- Rewind, fork, resume, and rendering need no knowledge of foreign formats.
- A source format change breaks import only, never stored sessions.
- Cost accepted: conversion is lossy in the tree (retained bytes are not replayed), an imported
  session does not follow later turns made in the source tool, and the raw copy takes disk space.

## Status in omp

**Partial.** `crates/app/src/session_import.rs` and `session_import/convert.rs` implement both
converters; `HostCommand::ForeignSessionImport` in `crates/app/src/chat_control.rs` and
`session_import::prepare` in `chat_cmd.rs` call them.

Gaps:

- The staging rename is in `import_selected` only. The `--from-claude` / `--from-codex` path
  (`prepare`) calls `import_file` straight into the final destination and does not remove it on
  error or on an empty result, so it can leave a partial journal.
- The Claude converter skips records marked `isSidechain` or `isMeta`, so "every representable
  message" in the `import_file` doc comment does not include subagent sidechains.
- There is no importer for omp v1 or pi sessions in `ForeignFormat`. Users of `main` cannot carry
  sessions over (0003).

## References

- `crates/app/src/session_import.rs`, `crates/app/src/session_import/convert.rs`
- 0005 (one tree from one journal), 0006 (lifecycle operations that imports inherit), 0008 (source
  bytes and attachments), 0003 (conversion instead of a compat dialect), 0063 (session lifecycle
  over RPC)
