# 0067. Goal and model controls over RPC go through Directors and convars

Status: proposed
Date: 2026-12-26
Area: control-plane
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `a82a6882ac`, `db8f939f3e`,
`4189e22bea`, `23923afabe`, `86025a8587`

## Context

v1 adds `goal {op, objective?, token_budget?}` with the lifecycle of `/goal`; `set_slow_mode`,
which selects a cheaper slow tier (session-scoped on OpenAI and Google, a persisted setting on
Anthropic); `set_cache_warming {mode}`, a session override; `get_available_thinking_levels`; and
`get_model_picker {query?, limit?}`, the TUI picker's ranked rows.

omp2 already has:

- `/goal` on a Goal Director with set, pause, resume, drop and budget, a hidden `goal` tool, and
  idle continuation in the interactive controller. `cl_goal_continuation_modes` defaults to
  `interactive`.
- `ai_thinking` as a convar; RPC `set_thinking_level` writes it. Its suggested values are a fixed
  list; routes clamp what they cannot honor (0025).
- A terminal `ModelPicker`, and RPC `get_available_models`, `set_model`, `cycle_model`.
- A `service_tier` request setting in `crates/ai`, with no user toggle like `/slow` found.
- No cache warming was found anywhere in `crates`.

## Decision

1. `goal` over RPC drives the same Director operations as `/goal` (0023). Continuation without a
   user runs only when `cl_goal_continuation_modes` includes `rpc`.
2. `get_available_thinking_levels` returns `off` plus the live model's catalog efforts, from
   compiled model knowledge, never from the convar's fixed suggestions.
3. `get_model_picker` returns rows from the same ranking function as the terminal picker, extracted
   from the overlay. No ranking is written in `rpc_mode.rs`.
4. `set_slow_mode` is deferred until omp2 decides the feature; it then becomes a convar, and the
   RPC command only sets it (0020).
5. `set_cache_warming` is deferred for the same reason: there is nothing to override.

## Consequences

- Modes keep one owner; a host and a keybinding change the same state.
- v1 hosts calling the two deferred commands get `unknown_command` and must tolerate it.

## Status in omp

**Partial.** Goal mode, thinking level and model selection exist. None of the five commands is
served. Goal continuation lives only in the interactive controller, so it cannot run over RPC.

## References

- `crates/chat/src/commands/directors.rs`, `crates/app/src/chat_control.rs`,
  `crates/agent/src/vars.rs`, `crates/chat/src/settings.rs`, `crates/chat/src/overlays/mod.rs`
- 0020 (convars), 0022 (command stream), 0023 (Directors), 0025 (model knowledge), 0026, 0060
