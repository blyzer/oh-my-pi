# 0050. Embedding surfaces are thin actors over one session: RPC, ACP, print, SDK

Status: accepted
Date: 2026-08-20
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code, history, and `crates/app/README.md` ("App parses, presents,
and reports; driver composes"). Commits `914739cfc4` (RPC), `afc70c6cb4` (ACP), `1974b9798f`
(print), `8f5e1ef9d6` (SDK).

## Context

Scripts, editors, and host programs drive the agent without the TUI. omp v1 already exposed a
newline-delimited JSON RPC mode (`git show main:docs/rpc.md`). A surface that assembles its own
agent loop or keeps its own message history becomes a second authority (0001, 0007).

## Decision

- Every embedding surface MUST be an actor over the same journal-first kernel and session DOM that
  chat uses. It translates a wire format; it does not compose a competing agent.
- **RPC** (`omp rpc`, `omp rpc-ui`): newline-delimited JSON on stdin/stdout. It is not gRPC and not
  JSON-RPC 2.0. A `ReadyFrame` precedes requests; v1 is the default.
  - One physical line is at most 1 MiB. v1 shrinks oversize frames and can emit an overflow frame.
  - v2, selected with `negotiate_protocol`, splits a logical frame into `rpc_chunk` lines of
    256 KiB of payload, reassembled up to 64 MiB (`crates/rpc/src/framing.rs`).
  - Hosts can register their own tools and URI schemes.
- **ACP** (`omp acp`): NDJSON, protocol version 1, `initialize` first. It covers session
  new/load/resume/list/fork/close, prompt, cancel, mode and config options, and permission requests.
- **Print** (`omp print`): single shot. Text mode writes only the final response to stdout; JSON
  mode writes an NDJSON lifecycle that closes with `turn_end` and `agent_end` even on failure.
- **SDK** (`omp-sdk`): `Sdk::create` / `Sdk::open` pair a caller-composed `Kernel` with a
  `Session`; `submit` runs a turn and `subscribe` returns a snapshot plus events. The facade MUST
  NOT duplicate production composition, settings, or routing.
- Protocol stdout carries protocol bytes only.

## Consequences

- A session started over one surface is the same journaled session on every other (0005).
- Each new capability needs explicit wire work per surface; parity is not automatic (0060).
- Cost accepted: two stdio dialects (RPC and ACP) with separate dispatch code.

## Status in omp

**Partial.**

- `crates/app/src/{rpc_mode.rs,acp_mode.rs,print_mode.rs}`; types, framing, and a child-process
  client in `crates/rpc/src/{protocol.rs,framing.rs,client.rs}`; Python client in
  `crates/py/python/omp_rpc/`.
- Tests: `crates/app/tests/{rpc_spine.rs,acp_spine.rs}`.
- `omp-sdk` has its own test but no consumer: `omp-app` depends on it without using it.
- ACP gaps: client `mcpServers` are not read although MCP capabilities are advertised (0042);
  audio content blocks become `[audio omitted]`; `omp-envd` has `bind_acp_documents` /
  `bind_acp_exec` for editor-owned files and terminals, but nothing outside `omp-envd` calls them.
- **Doc drift:** `crates/rpc/README.md`, the `omp rpc` help text in `crates/app/src/cli.rs`, and a
  field comment in `crates/rpc/src/protocol.rs` say Content-Length framing. The wire is NDJSON, as
  `docs/architecture/processes.md` says. `ContentLengthDecoder` still exists in `framing.rs`, with
  no user outside `crates/rpc`.
- RPC command parity with v1 is tracked in 0060.

## References

- 0001 (remote driver mode), 0005, 0007 (surfaces are projections, not authorities)
- 0004 (one production composition), 0042 (MCP), 0060 to 0069 (RPC parity and additions)
- `docs/architecture/processes.md` (IPC boundary table)
