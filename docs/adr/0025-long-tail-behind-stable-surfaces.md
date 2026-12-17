# 0025. `dyn` and code surfaces carry the long tail

Status: accepted
Date: 2026-09-02
Area: tools

## Context

0024 fixes the permanent roster and forbids mid-session changes. That leaves every other
capability — MCP servers, extension tools, image generation, database access, browser and desktop
automation — needing a way to be discovered and invoked without touching the grammar.

The post observed two shapes of long-tail API:

- **Bounded operation sets** (a GitHub server with `list_prs`, `create_pr`, …): each operation has
  a JSON schema already; what is missing is a stable way to find and call it.
- **Open-ended operation sets** (a browser, a desktop): the operations compose — navigate, wait,
  evaluate, assert — and a schema per operation would either explode or force one round-trip per
  step against a persistent session.

Both already have a home in the fixed roster: `Bash` and `Eval` are permanent, and they are
composition surfaces.

## Decision

### `dyn`: a discovery protocol inside the shell

`dyn` is a builtin of the in-process shell (0028), not a real CLI, and is also exposed as a Python
function in `Eval` (0036). It is the only discovery mechanism for non-roster tools.

```sh
dyn                                          # list the live catalog
dyn --q github                               # search it
dyn github/list_prs --state open | jq '.[] | .title'
cat query.sql | dyn database/query - --params limit=5
dyn image_gen "blueprint of a frog" > result.json
dyn github/create_pr --help                  # usage synthesized from the JSON schema
```

- `--help` MUST be synthesized from the device's JSON schema (positionals, `--flag/--no-flag`,
  repeatable options, dotted nested keys, `-j/--json` for raw arguments). No hand-written CLI
  definitions.
- Large inputs MUST accept a literal, `@file`, and `-` (stdin) uniformly.
- Output is ordinary text on stdout so it composes with `jq`, redirection, and pipes.
- Image-returning devices emit the same sixel/kitty passthrough the TUI uses; the `Bash` tool
  parses that passthrough out of the output and attaches the images, so remote images (e.g. over
  ssh) render without a special tool.
- The catalog is live: absent devices MUST NOT be advertised or guessed; empty searches are
  retried with different terms.

### Code surfaces for one-API open-ended sets

When many operations belong to one API with session state, expose one stable schema whose payload
is code: Browser keeps `open` / `run` / `close` and runs JavaScript against a persistent tab;
Computer exposes `desktop`, `wait`, and `assert` in a persistent session. Several operations
compose inside one call.

### The rule

**Bounded operation set → schema (reached via `dyn`). Open-ended operation set → code or command
surface.** Neither MUST change the permanent roster after discovery.

## Consequences

- Any MCP server or extension can be mounted at session start or later without a cache
  invalidation; the model discovers it through the shell it already uses.
- Extension authors ship a schema and get a CLI, `--help`, stdin/file handling, and image
  rendering for free — no per-tool ergonomics work (0002).
- Prohibited: exposing a device as a permanent tool "for convenience"; hand-authored CLI parsers
  beside the schema; discovery mechanisms that mutate the roster.
- Cost accepted: hosts that cannot run the in-process shell need a fallback (`tool_only`
  flattening), which reintroduces roster slots for those hosts only.

## Status in omp

**Status: Partially implemented.** `dyn` and the Browser and Computer code surfaces carry the long tail; the Eval binding is discovery-only (list, search, help). The binding has no call operation; non-list devices remain callable from Eval through the ordinary native call path (owner ruling A, 2026-12-11). Bash consumes kitty image passthrough; the shell passthrough is kitty-only (amended 2026-12-06). (Verified 2026-10-04 against `omp2` at `083b38fe7d`.)

- `dyn`: `crates/shell-builtins/src/dyn.rs` (list, `--q` search, schema-synthesized `--help`, literal/`@file`/`-` inputs); live catalog from `crates/envd/src/mcp/config/discovery.rs` (foreign declarations) and `crates/envd/src/mcp/config/mod.rs` (precedence) and `crates/envd/src/mcp/manager.rs`.
- Devices behind it: `image_gen@4`, `tts@4` (`crates/envd/src/{media_devices,media_tts}.rs`), `security_scan@2`, `report_issue@1`; code surfaces `browser@3` (`crates/tools/src/browser.rs`, `crates/envd/src/browser_daemon.rs`) and `computer` (`crates/tools/src/computer.rs`).
- Eval `dyn` is bound as discovery only: `dyn.list()`, `dyn.search(query)` and `dyn.help(name)` in the Eval prelude (`crates/envd/src/eval/python_prelude.py`), served by the reserved `__dyn__` bridge from the bound session registry (`crates/envd/src/eval/bridge.rs`, `SessionBridgeHost::call_dyn`). The binding has no call operation. List-only devices (the config device, ADR 0058 C1 P1-5) are listed and described, and the Eval bridge refuses to invoke them. The `dyn` capability is advertised only with a bound registry. `crates/py/python/omp/` is the declarative extension API with no bridge access, so the binding lives in the Eval prelude.
- Eval call scope (owner ruling, option A, 2026-12-11): only list-only devices are refused from Eval. Every other device (`image_gen@4`, `tts@4`, `security_scan@2`, `browser@3`, `report_issue@1`) stays callable from Eval through the ordinary native call path, exactly as before this binding. The binding adds discovery and changes no call permission.
- Config device visibility from Eval (verified 2026-12-11): `dyn.list()` lists the `config` device exactly when the composing session mounted it, and not otherwise. `mount_config_device` (`crates/envd/src/tools/config_mount.rs`) mounts it only when `dyn` is installed, a settings context exists, and the session's `DeviceGate` admits it (`sv_config_device_enabled` on, recursion depth 0). `crates/envd/src/tools/registry.rs` binds that same registry to the Eval host, and installs that same gate on the session's own tool shells. So a session whose gate hides `config` from its shells has no `config` entry in Eval, and a session whose gate admits it lists it there, as list-only: described by `dyn.help`, refused on invocation. The Eval bridge holds no gate of its own and applies none per call; it inherits the mount-time gate. Test: `dyn_lists_the_config_device_only_where_the_session_gate_mounts_it` in `crates/envd/src/eval/bridge.rs`. Not covered: a shell that another client opens on a shared daemon under its own wire gate filters by that gate; Eval is unaffected by it.
- Bash consumes the passthrough: `crates/tools/src/shell.rs` (`extract_transcript_images`, `image_passthrough_ranges`) attaches kitty images out of Bash output, and a Bash test feeds it an encoded passthrough: the fake runner's `"graphics"` branch builds it (`crates/tools/tests/it/shell.rs:177-179`) and `shell_extracts_split_graphics_as_full_typed_attachments` (`:532`) asserts one `image/png` attachment and the stripped transcript. Source read, not run: the test at `:179` awaits a run by the orchestrator (`just test-pkg omp-tools`). Gap: `crates/shell-builtins/src/graphics.rs` emits kitty graphics only (no sixel); the TUI renders sixel separately (`crates/tui/src/sixel.rs`). Amended 2026-12-06.
- `tool_only` flattening is built (read 2026-12-16 at `73f19cff4c`; not run). `flatten_slots` (`crates/tools/src/device.rs:95-107`) maps device paths to `/`-free slots and returns `FlattenCollision` (`:84-93`) when two owners share one, so a collision fails closed. `dyn_enabled` is false under `ToolsPolicy::ToolOnly` (`:110-112`). `crates/envd/src/tools/registry.rs:1214-1227` flattens worker registrations under that policy and maps a collision to `WorkerDeclarationFault::SlotCollision` (`crates/envd/src/server/error.rs:317-319`, built at `registry.rs:2858`); in `crates/tools/src/roster.rs`, `LongTail` devices present as roster slots under that policy (`:930-936`) and claim the core set (`:945-951`). Unit test: `tool_only_flattening_refuses_collisions_and_dyn` (`device.rs:725`). So the "cost accepted" fallback in Consequences exists: hosts without the shell get roster slots for long-tail devices, and no other host does.

### Implementation notes (carried over)

Primary implementation: `crates/shell-builtins/src/dyn.rs`. `dyn` lists, documents,
validates, and calls long-tail devices. `crates/envd/src/mcp/config/discovery.rs` and `config/mod.rs` compose native,
Claude, Agent Plugins, Codex, Gemini, OpenCode, Cursor, Windsurf, VS Code, and standalone MCP
sources with deterministic provider/scope precedence; reload re-runs discovery without changing
the permanent model-facing roster. The `image_gen@4` device in
`crates/envd/src/media_devices.rs` is mounted only through this surface and implements a
structured generation/edit schema, configured/active/automatic provider ordering, bounded image
inputs and outputs, typed provider-attempt updates and faults, cancellation, a three-minute
deadline, content-addressed retention, and optional atomic workspace output. The `tts@4` device in
`crates/envd/src/{media_devices,media_tts}.rs` likewise performs real local/xAI/DeepInfra synthesis
with typed progress, cancellation, timeout, artifact retention, and atomic workspace output.
The `security_scan@2` device in `crates/tools/src/security_scan.rs` and
`crates/envd/src/security_scan{.rs,/}` provides durable local and cloud scan lineage, exact
credential selection, recursive public-export redaction, validated evidence, bounded cloud
responses, cancellable operations, SARIF interchange, and isolated remediation worktrees through
the generated `dyn` schema. MCP mounts in `crates/envd/src/mcp/manager.rs` publish generation-fenced
live tool/resource/prompt diffs into the same `dyn` catalog, recover failed startup and disconnected
servers through bounded shared reconnects, persist and invalidate config-keyed tool definitions,
buffer startup notifications, and expose setting-gated URI-debounced resource updates. MCP text
results retain their Markdown presentation semantic while the shell writes identical source bytes
for composition. The `browser@3` code surface in `crates/tools/src/browser.rs`,
`crates/envd/src/browser_daemon.rs`, and `crates/webview/src/{automation.rs,remote/chromium.rs}`
implements session-owned named tabs, owned launch and non-owning CDP/relay attachment, a lifted
JavaScript helper vocabulary, bounded waits/navigation/actions/extraction, CAS-backed screenshots
and downloads, run-scoped request interception cleanup, and forcibly closable run surfaces.
Gap: the shell passthrough is kitty-only. The Eval binding is list/search/help only; it proves the discovery surface, not a call path. Eval inherits the gate at mount time rather than applying one per call (see the config device bullet above); non-list-only devices stay callable from Eval by owner ruling.

## References

- The Harness Playbook, "The tool surface" — "Put the long tail behind stable surfaces"
- 0024 (why the roster is fixed), 0028 (the interpreter `dyn` lives in), 0036 (Eval/Python)
- `crates/shell-builtins/src/dyn.rs`, `crates/shell-builtins/src/host.rs`
- `crates/envd/src/devices_host.rs`, `crates/envd/src/mcp/manager.rs`
- `crates/tools/src/device.rs`, `crates/tool/src/registry.rs`
