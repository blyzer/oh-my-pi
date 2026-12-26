# 0017. The environment host owns effects; clients only ask

Status: accepted
Date: 2026-08-14
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Architecture": `omp-env` owns no host resources, host
changes go to `omp-envd`); commits `768749cf01` (environment daemon and worker supervision),
`d77d4b6995` (typed client), `a3a1e8d985` (environment transport)

## Context

Files, processes, document leases, and language servers are shared by every session open on a
project. If each agent process owned them, two sessions could edit the same file from different
revisions, and policy would have to be enforced in every client. A process that dies with its
terminal also takes the project's long-lived state with it. These forces are inferred from the
design; the code states the ownership rule, not its history.

## Decision

- `omp-envd` is the only environment host. Filesystem and document access, process execution,
  workspace search, blob storage, tool dispatch, admission policy, and extension-host supervision
  MUST live there.
- `omp-env` is the typed client and framing boundary. It MUST NOT open workspace files, execute
  processes, own document leases, supervise Python, or implement tools.
- The protocol is `env/v1` frames (`crates/proto/proto/omp/env/v1/env.proto`). `InvokeTool` and
  `ArgText` may prepare work; effects wait for `ArgsCommitted`.
- One detached daemon (`omp envd`) serves each project and executable generation. Its environment
  socket is keyed by build; the document socket is build-stable, so one document authority exists
  per project.
- Tools carry a locus (`ToolLocus`). Environment-locus tools execute in the daemon. Session-locus
  tools, MCP, client-layer extension hosts, presenters, and agent controls stay in the attaching
  process, in a session host that is also `omp-envd` code, behind the same `EnvClient`.
- An in-process transport is an optimization of this boundary, NEVER permission for a second host.
  If the daemon cannot be spawned or reached, `attach` falls back to an embedded host and MUST say
  so (`fallback_notice`).
- Capabilities that need inference, application content, or regime state enter the host through
  `RegistryBridges`; `omp-envd` does not import presentation policy.

## Consequences

- Policy, leases, and kill boundaries have one place to be correct. A sandboxed or remote
  placement changes the transport, not the caller.
- Prohibited: a client or presentation crate performing tool effects directly; a tool that acts
  before its arguments are committed.
- Cost accepted: protocol, correlation, and daemon lifecycle (presence leases, idle retirement,
  stale-build draining). The embedded fallback loses shared document lifetime.

## Status in omp

**Implemented**, with exceptions. `ProjectEnvironment::attach` (`crates/envd/src/lib.rs`) joins or
spawns the daemon, or composes the embedded host; `EnvServer` (`crates/envd/src/server.rs`) provides
`open_project` and `open_session_host`; `omp-env` has no host dependency.

- `crates/driver/src/cleanse/production.rs` spawns checker processes with `tokio::process::Command`
  itself, outside the environment host.
- The session host also builds its own MCP manager and memory runtime (0042, 0010), so "the daemon
  owns it" does not hold for everything in `omp-envd`. `crates/envd/README.md` places memory effects
  in the daemon and MCP in the attaching process; `docs/architecture/processes.md` draws MCP under
  the envd process without that distinction.
- `docs/architecture/agent-loop.md` describes files that no longer exist
  (`crates/agent/src/journal.rs`, `crates/driver/src/chat.rs`) and an `omp_storage` transcript.
  Do not use it as evidence for the current boundary.

## References

- `crates/envd/README.md`, `crates/env/README.md`, `docs/architecture/processes.md`
- 0004 (the driver composes above this boundary), 0011 (policy on the trusted host), 0012 (isolated
  views), 0013 (streamed call and commit), 0016 (kill boundary), 0018 (document authority), 0039
  (in-process shell), 0042 (MCP ownership), 0043 (desktop and browser control), 0055 (extension
  trust)
