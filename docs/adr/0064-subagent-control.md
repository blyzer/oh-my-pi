# 0064. A host supervises subagents through the job primitive

Status: proposed
Date: 2026-12-26
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `2cf7aa4bd2`, `375b47db98`

## Context

omp v1 adds `cancel_subagent {subagentId}`, which hard-kills one subagent without aborting the
parent turn and answers `cancelled: false` when it is not running, and `steer_subagent
{subagentId, message}`, which sends a message to a running subagent as its user. v1 records it in
the child's transcript.

omp2 already has both operations:

- Subagents are jobs; RPC `get_subagents` lists them from `JobBoard` by `job.id`.
- The agent hub's kill (`ChatControl::supervise_agent`, `AgentOp::Kill`) calls
  `JobBoard::terminate`; the `hub` tool's cancel does the same.
- `AgentOp::Send` looks the child up in the live session registry and sends `Up::Steer`, which the
  child journals into its own tree. For a finished agent it revives it.

The read side is weak. RPC `get_subagent_messages` accepts any `sessionFile` path, returns
`entries: []`, ignores `fromByte` apart from echoing it, and uses `Session::open`, which takes the
writer lock and truncates a torn tail; a running child already holds that lock, so the read is
likely to fail (inferred, not tested).

## Decision

1. `cancel_subagent` calls `JobBoard::terminate` on the listed job. It is idempotent: unknown or
   finished ids answer `cancelled: false`.
2. `steer_subagent` sends `Up::Steer` to the registered child and answers once accepted, not once
   the turn ends. A child that is not running is an error. RPC does not revive implicitly.
3. Both commands share one supervision function with the hub and the `hub` tool (0056).
4. Before these ship, `get_subagent_messages` MUST read with a non-locking journal scan and only
   accept files registered to this session's subagents.

## Consequences

- A host gets the hub's two controls with the same ids it already receives.
- v1 expands slash commands and templates in steered text; omp2's steer delivers text as is
  (inferred: `Up::Steer` carries only text and attachments). This is a documented divergence.
- Nested subagents are reachable only if they appear on this session's job board; v1 reaches any
  depth. Not verified in omp2.

## Status in omp

**Partial.** Listing, transcript summary and subscription frames exist over RPC; kill and send
exist in the interactive controller and the `hub` tool. Neither command is served.

## References

- `crates/app/src/chat_control.rs`, `crates/app/src/rpc_mode.rs`, `crates/agent/src/jobs.rs`,
  `crates/driver/src/subagent/hub.rs`
- 0012 (child isolation), 0015 (one job primitive), 0016 (cancellation is a guarantee), 0007
  (inspecting a child is the same actor contract), 0060 (parity policy)
