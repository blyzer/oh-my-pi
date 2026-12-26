# 0066. Voice over RPC waits until the audio owner is one shared service

Status: proposed
Date: 2026-12-26
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `16f5b95417`, `e4daabb366`,
`313505603d`

## Context

v1 exposes two voice features. Live voice: `live_start`, `live_stop`, `live_mute {muted?}` use the
server machine's microphone and speakers and delegate work into the session; `live_connect
{sdpOffer}` returns an SDP answer so audio runs on the caller's WebRTC peer. Dictation:
`dictation_start {captureId}` and `dictation_stop` return draft text without submitting a prompt.
The two are mutually exclusive, and each has its own frames.

omp2 already has `/live` (a native WebRTC peer and sideband in `crates/app/src/chat_voice.rs` and
`crates/ai/src/realtime`), with `LiveControl` start, stop, mute toggle and reconnect, and
push-to-talk dictation behind the `local-stt` feature. `AudioCoordinator` arbitrates audio. All of
it is driven from the interactive controller, and live delegation returns through the chat
mailbox.

## Decision

1. None of the six commands is adopted yet. The precondition is a controller-level voice service
   that the terminal UI and RPC both drive (0004, 0056); RPC NEVER builds a second audio stack.
2. When adopted, `live_connect` comes first: the audio belongs to the host's peer, which suits a
   remote or embedded client. It needs signaling that accepts a caller's SDP offer.
3. `live_start`, `live_stop` and `live_mute` follow. `live_mute` sets an explicit state as well as
   toggling.
4. Dictation returns text only, never submits, and excludes live voice.
5. Credentials stay in the server process (0033); a host receives an SDP answer, never a token.

## Consequences

- Hosts that need voice stay on v1 until the service exists.
- `live_connect` widens where realtime audio can originate and needs its own review of what a
  caller's offer may request.

## Status in omp

**Not implemented** over RPC. Terminal live voice and push-to-talk exist. Accepting a
caller-supplied offer is not exposed, although the signaling request is already built from an
offer string (`crates/ai/src/realtime/transport.rs`).

## References

- `crates/app/src/chat_voice.rs`, `crates/app/src/audio_coordinator.rs`,
  `crates/chat/src/overlays/live.rs`, `crates/ai/src/realtime/live.rs`
- 0007 (actors never own audio or credentials), 0019 (local ML dependencies), 0033, 0052 (local
  voice), 0060 (parity policy)
