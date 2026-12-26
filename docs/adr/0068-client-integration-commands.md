# 0068. Hosts may narrow the event stream; editor prediction stays in the client

Status: proposed
Date: 2026-12-26
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `1459332dc8`, `fcfbf6fd2b`,
`f34aacca49`

## Context

v1 adds four commands for clients:

- `set_event_filter {events, messageUpdates?}` forwards only listed session event types, and can
  send `message_update` as deltas without the accumulated partial.
- `set_ask_dialog {enabled}` opts a host into the `ask` UI request for extension
  `ui.askDialog` calls. It does not affect the `ask` tool.
- `predict_word` and `predict_word_feedback` give ghost text for a host's own input box, from a
  shared prediction daemon that learns from feedback.

omp2 projects DOM events into pi-compatible frames in `rpc_mode.rs` with no filter. Its RPC UI
bridge presents the `ask` tool as `extension_ui_request`; an extension `ask_dialog` exists for the
terminal host (`crates/app/src/chat_services/extension_ui.rs`), not over RPC. Spelling and word
completion are platform calls inside the terminal editor (`crates/tui/src/spelling.rs`), and the
completion setting is labelled macOS.

## Decision

1. `set_event_filter` is adopted. It filters projected session events only; responses, host tool
   requests, UI requests and subagent frames are never filtered. `null` restores all.
2. `messageUpdates: "delta"` is adopted with it and MUST let a client rebuild the message.
3. `set_ask_dialog` is deferred until omp2 carries extension UI over RPC; the opt-in is meaningless
   before then. Extension trust rules (0055) apply when it does.
4. `predict_word` and `predict_word_feedback` are declined. Ghost text is presentation state owned
   by the actor that draws the editor (0007, 0046); a server round trip per keystroke adds a
   learned store and a daemon outside the session.

## Consequences

- A host that fails closed on unknown events can pin the set it understands.
- v1 hosts using server-side prediction lose it and use their platform's own.

## Status in omp

**Not implemented.** None of the four commands is served. The `ask` tool is presented in
`rpc-ui`; plain `rpc` installs no presenter.

## References

- `crates/app/src/rpc_mode.rs`, `crates/tui/src/spelling.rs`, `crates/chat/src/settings.rs`
- 0007 (views are projections), 0046 (presentation belongs to the renderer), 0050 (embedding
  protocols), 0055 (extension trust), 0060 (parity policy)
