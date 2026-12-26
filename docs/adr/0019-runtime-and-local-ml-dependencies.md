# 0019. One async runtime, one CPU pool, and Rust-native local ML

Status: accepted
Date: 2026-08-08
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Locked Deviations from pi": Runtime, Feature graphs);
`9c85c97b6a` (tokio, rayon and candle in the workspace manifest), `3374e2856f` (rule text)

## Context

The harness is one binary (0053) that does concurrent I/O, CPU-bound work such as search and
rendering, and optional local audio and model inference. Each extra executor or native inference
library adds a second scheduling model or a C/C++ build graph. `AGENTS.md` also names cold
`cargo run --bin omp` build time as a gate. That these are the motives for this particular pairing
is inferred; the rule states the choice, not the comparison.

## Decision

- Async work MUST run on **tokio**; data-parallel CPU work MUST use **rayon**. Custom executor
  crates are prohibited.
- Local audio and ML MUST run on **candle**. C/C++ binding graphs (`whisper-rs`, `llama-cpp`) are
  prohibited.
- A crate that enables a feature whose code it never imports is a defect. Heavy local
  capabilities MUST sit behind Cargo features.
- Concurrency shape on top of the runtime follows `AGENTS.md`: `flume` mailboxes, `parking_lot`
  locks, `tokio::watch` plus `select!` for priority signals.

## Consequences

- One runtime to reason about for cancellation and shutdown (0016).
- A model with no candle implementation is unavailable locally until someone ports it, as was done
  for Kokoro TTS (`crates/ai/src/local/tts/kokoro`, with `NOTICE`).
- Cost accepted: the team carries model code it would otherwise link.
- Metal acceleration is enabled on the workspace candle dependencies.

## Status in omp

**Partial.** tokio and rayon are workspace dependencies; rayon is used directly by `omp-walker`,
`omp-shell-builtins` and `omp-tui`. No `whisper-rs` or `llama-cpp` package is in `Cargo.lock`, and no
custom executor crate is in `crates/`. Local STT and TTS (`local-stt`, `local-tts` in
`crates/ai/Cargo.toml`) use candle. `crates/app` enables only `local` by default.

Gaps against the rule:

- `local-embedding` uses `fastembed`, which pulls `ort` / `ort-sys` (ONNX Runtime, a C++ library
  fetched by `ort-download-binaries-rustls-tls`). `crates/ai/src/local/embedding.rs` imports it.
  This is opt-in, and it contradicts "candle, never C/C++ binding graphs".
- `tokenizers` pulls the C library Oniguruma (`onig_sys`).
- `crates/app` enables `omp-ai/realtime` unconditionally, which links statically built libopus
  (`audiopus_sys`) and `webrtc`. The app does import `omp_ai::realtime`, so this is not the
  unused-feature defect `AGENTS.md` describes, but it is a C codec in the default build.
- `local-applefm` binds Apple Foundation Models through hand-written Swift ABI assembly
  (`crates/ai/src/local/applefm/`).
- `omp-gui` uses `pollster::block_on` for GPU setup (`crates/gui/src/gpu.rs`), and `async-executor`
  is present transitively through `zbus`.

No check that enforces the runtime rule was found in `deny.toml` or `justfile`.

## References

- `AGENTS.md`, "Locked Deviations from pi"; `PHILOSOPHY.md`, "Rust, specifically"
- 0053 (Rust for the engine, extended here), 0031 (tiny local model; constrained by the candle
  rule), 0052 (local voice), 0016 (cancellation)
- `Cargo.toml`, `crates/ai/Cargo.toml`, `crates/app/Cargo.toml`
