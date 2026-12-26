# 0023. A dedicated tiny model role handles harness chores

Status: accepted
Date: 2026-09-02
Area: inference

## Context

A harness generates a steady stream of small language tasks that have nothing to do with the user's
problem: classify this prompt's difficulty, title this session, translate this notice, judge whether
the user is getting frustrated, transcribe this microphone buffer, speak this reply. Sending each of
these to the frontier model pays frontier latency and frontier cost for a 300-token job, and does so
on every turn.

Sub-billion-parameter models (the playbook names LiquidAI's LFM2 line) answer these tasks well
enough when their output is constrained to a small ladder, and local speech models already reach
state-of-the-art quality for TTS and STT. Even a harness that only ever talks to frontier models
benefits from carrying one.

## Decision

The harness MUST route small internal chores (classification, title generation, translation,
sentiment, memory extraction, speech rewriting, and speech in and out) to a dedicated `tiny` model
role, never to the user's frontier model by default.

1. The `tiny` role resolves to a configured model. An explicit role assignment wins; with none, it
   resolves to the `commit` role and then to `smol` (`crates/catalog/src/selection.rs`). The
   default is therefore an online model chosen by routing. An in-process tiny text generator is a
   future option, not current behavior; no embedded text model ships or runs today.
2. The tiny role is NEVER a second agent. It has no tools, no session, and no place in the
   transcript. It is a bounded internal operation with a fixed output ladder and earliest-match
   parsing, never free prose that a downstream parser has to trust.
3. Local inference that does exist (speech, the opt-in Apple Foundation Models route, and any future
   embedded generator) runs in-process under the same admission, memory, cancellation, and
   idle-unload lifecycle, with verified, root-confined model artifacts.
4. A pinned local tiny model is NEVER silently promoted to a hosted one (cost leak, privacy
   incident); fallback is an explicit caller policy. The default online resolution in rule 1 is a
   configured route, not a promotion.
5. Local ML runs on Rust-native runtimes (candle); C/C++ binding graphs (whisper-rs, llama-cpp) are
   prohibited (`AGENTS.md`, Runtime).

## Consequences

- Chores routed to the `tiny` role cost no frontier tokens. With the default online resolution
  they still add one small hosted round trip each; they do not add one to the frontier model.
- Local speech works offline. Text chores work offline only with a local backend, and no
  in-process text generator exists yet.
- Cost accepted: model artifacts for local speech are downloaded and verified once; the harness
  carries a local inference runtime and its memory reservation.

## Amendment (2026-10-04)

The owner decided to bring this record in line with the code. The decision originally required an
embedded tiny model, run in-process, to handle chores by default. No in-process tiny text
generator exists: the `tiny` role resolves through normal routing to a configured model, which is
an online model by default, and the local pieces that do exist are the artifact store, the
lifecycle runtime, local speech, and an opt-in Apple Foundation Models route. The decision now
states that. The embedded generator, running a curated GGUF-class model on a Rust-native runtime,
is kept as a future option and is not a current requirement. The cost and latency motive for a
separate chore role is unchanged and is met by the role itself.

## Status in omp

**Status: Partially implemented.** The `tiny` role, verified local artifacts, the lifecycle runtime and local speech exist; the role resolves to an online model by default; no in-process tiny text generator exists, and most named chores have no caller. Two chores have one: speech rewriting and subagent description. (Verified 2026-10-05 against `omp2` at `6bfa10e313`, after the dead-code cleanup; the difficulty module was removed afterwards.)

- Role: the `tiny` role has no convar of its own (the unread `ai_tiny_selector` family was removed); it is assigned like any role and falls back to `commit`, then `smol` when unassigned (`crates/catalog/src/selection.rs`, around lines 448 and 480). Speech rewriting resolves `@tiny` through `resolve_role_selector` and calls it (`speech_rewriter` and `SpeechRewriteClient::rewrite` in `crates/driver/src/headless/kernel.rs`; `crates/ai/src/realtime/rewrite.rs`).
- Local artifacts and lifecycle: curated GGUF artifact catalog and the `ONLINE_TINY_MODEL` sentinel in `crates/ai/src/local/tiny_catalog.rs`; verified artifact store and admission/idle-unload runtime in `crates/ai/src/local/{artifact,runtime}.rs`; `omp tiny-models` installer in `crates/app/src/tiny_models_cmd.rs`.
- Local speech: candle Whisper and Parakeet STT and Kokoro TTS in `crates/ai/src/local/{stt,parakeet,tts}.rs` behind `local-stt`/`local-tts`.
- Opt-in on-device text: an Apple Foundation Models route behind `local-applefm` (`crates/ai/src/local/applefm.rs`, bound as the `local` provider's `CodecProfile::AppleFm` in `crates/ai/src/provider/builtin.rs`).
- Not present: a candle or other in-process generator for the GGUF title, memory and classifier models in `tiny_catalog.rs`.
- Chores without a caller (checked by grep, 2026-10-05): speech rewriting and subagent description (2026-12-17 amendment) are the chores with a production caller. Prompt-difficulty classification has no caller and no code: the auto-thinking `DifficultyClassifier` (`crates/ai/src/difficulty.rs`) was deleted entirely, `classify_online` first and then the memo and deterministic `fallback` path nothing called.
- Removed dead code: the whole `crates/ai/src/difficulty.rs` module (`Difficulty`, `AutoDifficulty`, `DifficultyBackend`, `DifficultySource`, `DifficultyDecision`, `DifficultyClassifier`, `sanitize_classifier_input`; no consumer anywhere in the repo); the `ModelSettings` selector fields `tiny_selector`, `memory_selector`, `auto_thinking_selector` and `unexpected_stop_selector`, with `SpecialModelPurpose`, `ModelSettings::special_selector`, `Router::special_selector`, the convars `ai_tiny_selector`, `ai_memory_selector`, `ai_auto_thinking_selector`, `ai_unexpected_stop_selector` (nothing read them; their suggestions advertised local models that no generator runs) and their v1 mappings (`providers.tinyModel`, `memoryModel`, `autoThinkingModel`, `unexpectedStopModel` now import as unmapped comments); the whole `crates/ai/src/local/title.rs` module (its two validators `is_low_signal_title_input` and `normalize_generated_title` had no caller, and everything else in the file served only them); and the stale `FastEmbed`/`llama.cpp` module doc lines in `crates/ai/src/local/mod.rs`.
- Still present and caller-less, kept deliberately: `crates/ai/src/local/message_preproc.rs` (title and chat envelope formatting) and the GGUF artifact catalog `tiny_catalog.rs`, which a future in-process generator would use; `omp tiny-models` installs from that catalog.

Audit 2026-12-26 (by reading code, not run): `describe_assignment` is called from `crates/driver/src/subagent/description.rs:54`, wired at `crates/driver/src/subagent/spawn.rs:1037`. `crates/ai/src/local/{gguf,tiny_backend}.rs` now exist, but they are placeholders: `GGUFEngine::generate` returns a formatted echo of the prompt, `TinyChoreBackend` never builds an adapter, and nothing outside `tiny_backend.rs` uses it, so "no in-process generator" still holds. The role fallback is now at `crates/catalog/src/selection.rs:579` and `:611-612`.

## References

- The Harness Playbook, "The inference" — "Use small local models for harness work"
- LiquidAI LFM2 (`huggingface.co/LiquidAI`)
- 0001, 0018
- `crates/ai/src/local/`, `crates/ai/Cargo.toml`, `AGENTS.md` (Runtime),
  `docs/py/13-inference.md`

## Amendment (2026-12-16)

Re-checked against `omp2` at `aa9c8a65d4`. The role-fallback lines cited in "Status in omp" have moved: the unassigned-role fallback to `commit`, then `smol` is at `crates/catalog/src/selection.rs:460`, and the retry when an assigned selector does not resolve is at `crates/catalog/src/selection.rs:492` (the ADR says "around lines 448 and 480"). The behavior is unchanged: `tiny` and `memory` both fall back this way, and `tiny_and_memory_follow_commit_before_smol_without_mutation` (`crates/catalog/src/selection.rs:1514`) pins it. The rest of the section still matches the code: speech rewriting is the only production caller of `@tiny` (`crates/driver/src/headless/kernel.rs:2303`, `crates/driver/src/headless/kernel.rs:2044`), `crates/ai/src/difficulty.rs` and `crates/ai/src/local/title.rs` are gone, and `crates/ai/tests/adr0023_wiring_drift.rs` guards the caller-less `message_preproc` claim. Status stays Partially implemented: no in-process tiny text generator exists.

## Amendment (2026-12-17)

Slice D5-1 of the council's 0023-D5 decision (option A: subagent description) adds the second tiny-role chore with a production caller. Once it merges, the statements in "Status in omp" and in the 2026-12-16 amendment that speech rewriting is the only production caller of `@tiny` no longer hold; the rest of "Status in omp" stands. Written against branch `feat/adr0023-d5-1b` (base `omp2` at `561ab70f81`); the line numbers below are that branch's.

- Chore: `describe_assignment` (`crates/ai/src/chores/describe.rs:35`) turns one assignment into a one-line label of at most 60 characters (`MAX_LABEL_CHARS`, `:19`). It runs through the new `ChoreBackend` contract and `ChoreError` (`crates/ai/src/chores/mod.rs:16`, `:33`). Rule 2 holds: no tools, no session, and earliest-match parsing. `parse_label` (`:62`) reads only the first non-blank line, strips list markers, headings, emphasis, code ticks and wrapping quotes, and refuses a line that is empty after stripping rather than reading further.
- Route: `run_child` takes `kernel.inference().speech_rewriter()` (`crates/driver/src/headless/kernel.rs:2329`), the same `@tiny` resolution speech rewriting uses, through `begin` (`crates/driver/src/subagent/description.rs:75`). The role's own `commit`, then `smol` fallback (`crates/catalog/src/selection.rs:460`) is the configured route under rule 1; the chore adds no hosted fallback of its own (rule 4). With no resolved production role no call is made. A gateway composition always attempts the label on `@tiny` through the gateway.
- Timing: the label starts beside the child's turn (`crates/driver/src/subagent/spawn.rs:1006`). Once the child settles, `settle` (`description.rs:86`, `spawn.rs:1050`) waits at most `PreparedChild::label_grace` (`spawn.rs:777`), one second by default (`DEFAULT_GRACE`, `description.rs:20`). A label that is late, failed or absent leaves `ChildResult::description` as `None`. The grace period is a field on the prepared child, not a user setting.
- Consumer: the task card already shows `description` and otherwise the assignment's first line (`crates/chat/src/cards/task.rs:270-276`), so every failure here is cosmetic.
- Not covered: workpool workers (`crates/driver/src/subagent/workpool_runtime.rs`) carry no assignment and get no label. A revived child (`crates/driver/src/subagent/revive.rs`) is not relabelled and its settlement still carries `description: None`; the original spawn's result keeps its label.
- Guard: `subagent_description_keeps_its_production_caller` (`crates/ai/tests/adr0023_wiring_drift.rs:92`) joins `speech_rewriting_keeps_its_production_caller` (`:74`) and fails when no caller of `describe_assignment` remains outside the chore module and test code.
- Not proven end to end: the unit tests drive `describe_assignment` and the driver's `begin`/`settle` seam with fake backends. No test runs `run_child` itself, which needs a composed kernel and an isolated worktree, or shows the label on a rendered card.

Verified 2026-12-17 on BuildBuddy with `remote-plain-test`: `omp-ai` 1430 passed and 1 skipped at `18747ac5a0`; `omp-driver` 1086 passed and 1 skipped at `0c162661b0`. The commit between them changes only `omp-ai` test code.


## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation): memory chores use the `memory` role

Memory extraction and memory reflection run on the dedicated `memory` role, a sibling chore role under rules 2 to 4 with the same `commit` → `smol` fallback. They do not run on `tiny`. In the Decision's list of `tiny` chores, "memory extraction" now reads "memory extraction (on the `memory` role)". `MemoryLlmMode::LocalMemoryModel` names an on-device generator that does not exist. Until ADR 0023's future in-process generator lands, a config that selects it is refused with a typed error at settings normalization, never resolved to a hosted model (rule 4). Finding recorded: extraction jobs are enqueued but no production `ExtractionLane` drains them.
