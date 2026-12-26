# 0042. The environment layer owns MCP; capabilities ride `dyn`

Status: accepted
Date: 2026-08-22
Area: tools
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Locked Deviations from pi": MCP rides `dyn`); the ownership
split is reconstructed from code and `crates/envd/README.md`. Commit `8e3f027aae`.

## Context

An MCP server is an external process or network endpoint with its own lifecycle, credentials, tool
list, resources, and prompts. Its tool list can change while a session runs. If each tool became a
wire-roster entry, every change would alter the tool schema sent to the model and invalidate the
prompt cache (`AGENTS.md`; 0035).

Several consumers need the same view of a server: dynamic invocation, URI resolution, UI, and
Python CONTROL. `crates/envd/src/mcp/mod.rs` states they observe one definition epoch without a
process-global singleton.

## Decision

- MCP connections, definitions, and calls MUST be owned by `omp-envd`: one `McpManager` per
  `EnvServer`. There is no process-global MCP registry.
- MCP tools MUST reach the model through `dyn` devices (0036), NEVER through new wire-roster slots
  or mid-session schema changes.
- Each server is projected into a device namespace with include/exclude filters, renames, doc
  overrides, precedence, and an approval tier (`crates/envd/src/mcp/device.rs`).
- Transports are `Stdio` (NDJSON child process, default), `Http` (streamable HTTP), and `Sse`
  (legacy HTTP plus SSE), per `TransportKind` in `crates/envd/src/mcp/config.rs`.
- Native files are the writable authority: `~/.o2/mcp.json`, project `.omp/mcp.json`, and a
  project-root `.mcp.json` fallback. Other tools' declarations (for example `~/.claude.json`,
  `.cursor/mcp.json`) are read-only discovery sources; a bad foreign file MUST NOT suppress others.
- Credentials go through the shared encrypted authority (`mcp/auth_authority.rs`, `mcp/oauth.rs`;
  0033).

## Consequences

- A server connecting, dropping, or changing its tools does not change the model's tool schema.
- Server processes sit behind the same environment protocol as other effects (0017), with one owner
  for reconnect, cancellation, and the process tree (0016).
- Prohibited: a second MCP client in app, chat, or driver code.
- Cost accepted: MCP tools are one indirection away from the model, which must list `dyn` to find
  them.

## Status in omp

**Implemented**, with one gap in ACP.

- `crates/envd/src/mcp/` holds the manager, transports, config store, discovery, OAuth, resources,
  prompts, and Smithery support; `crates/envd/src/devices_host.rs` bridges calls to `dyn`.
- `EnvServer::{open_local, open_project, open_session_host}` each compose an `McpManager`
  (`crates/envd/src/server.rs`). When a session joins a running daemon, MCP stays in the attaching
  process (`crates/envd/README.md`), not in the detached `omp envd` process.
- Test: `crates/envd/tests/mcp_control_resolver.rs`.
- **Gap:** ACP `initialize` advertises `mcpCapabilities` (`http`, `sse`), but
  `crates/app/src/acp_mode.rs` never reads client-supplied `mcpServers` (0050).

## References

- 0017 (environment daemon owns effects), 0035 and 0036 (fixed roster, long tail), which this
  applies to MCP
- 0033 (credentials), 0038 (`mcp://` reads), 0050 (ACP), 0054 and 0055 (Python CONTROL and trust)
- `crates/envd/src/mcp/`, `docs/architecture/processes.md`
