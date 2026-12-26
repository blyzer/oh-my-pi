# 0052. One audio boundary; local speech models are opt-in, live voice is remote

Status: accepted
Date: 2026-08-22
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` (local audio/ML via candle, never C/C++ binding graphs); the
rest is reconstructed from code and `crates/audio/README.md`. Commits `ad2fb24973` (as
`crates/voice`), `df5ef0e1e6`, `de7a1c71a9` (renamed to `crates/audio`).

## Context

Three features compete for the microphone and speaker: dictation (speech to text), spoken replies
(text to speech), and a realtime voice conversation. Without one owner they capture over each
other or speak into an open microphone.

## Decision

- `omp-audio` MUST be the only platform audio boundary: mono `f32` capture and gapless playback,
  with CoreAudio, WASAPI, or runtime-loaded PulseAudio/ALSA backends; other targets fail with a
  typed error. It holds no provider transport, inference, or WebRTC peer.
- Ownership is arbitrated by `omp-audio`'s coordinator with RAII leases: microphone exclusion, TTS
  suspension during live voice, and ducking during push-to-talk.
- Local speech recognition and synthesis run through candle, behind the `local-stt` and
  `local-tts` features, so the default build does not carry them.
- Generating a speech file is a separate environment effect: `crates/envd/src/media_tts.rs` picks
  local Kokoro or a hosted xAI or DeepInfra backend by preference.
- Live voice (`/live`) is not local: it leases the Codex OAuth credential and negotiates a WebRTC
  peer plus an authenticated sideband (`crates/ai/src/realtime/`). It delegates repository work to
  the normal backend rather than acting on its own.
- The chat actor never owns audio, credentials, transport, or controller lifecycle (0007).

## Consequences

- A new voice feature takes a lease instead of opening the device itself.
- Dictation audio is recognized on the machine; `/live` audio goes to the provider.
- Prohibited: `whisper-rs`, `llama-cpp`, or similar model bindings.
- Cost accepted: in-house device backends and per-target feature builds.

## Status in omp

**Partial** for a default build; the pieces exist behind features.

- `crates/audio/src/{audio.rs,coordinator.rs,device/,vad.rs,segmentation.rs,wav.rs}`.
- `crates/app/src/chat_voice.rs` (push-to-talk and `/live`), `audio_coordinator.rs`,
  `say_cmd.rs` (`omp say`, Kokoro, needs `local-tts`), `crates/envd/src/media_tts.rs`.
- `omp-app` default features are `["local"]`: without `--features local-stt` dictation fails with
  "speech-to-text is not built". `/live` rides the `realtime` feature of `omp-ai`, which `omp-app`
  always enables.
- Tension with the owner rule: `realtime` pulls the Opus codec through C bindings (`opus`,
  `audiopus_sys` with `static`). It is a codec, not a model runtime; the rule does not say.
- RPC has no voice or dictation commands (0066). No device was exercised for this record.

## References

- 0019 (runtime and local ML dependencies), which constrains how speech models run
- 0033 (credentials for `/live`), 0066 (voice and dictation over RPC), 0007, 0031 (other local
  model use)
