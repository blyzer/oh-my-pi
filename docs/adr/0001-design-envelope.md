# 0001. Four operating modes are the architecture tests

Status: accepted
Date: 2026-09-02
Area: foundations

## Context

A harness that only ever runs as one local interactive TUI drifts into a specific shape: the
controller lives inside the TUI, state lives in closures, extensions execute in the engine
process, and a human is assumed to be present to recover from an unbounded call. omp v1 and pi both
took that shape. Every later feature (remote clients, subagents, autonomous jobs, spectators) then
had to be bolted on against those assumptions.

Four products were chosen as the envelope every subsystem must survive. They are not personas; they
vary the dimensions that separate a harness from a chat loop:

| Test | Local or remote | Interactive or autonomous | Trust boundary | Concurrency |
| --- | --- | --- | --- | --- |
| Multiplexed workspace | local | interactive | mostly trusted | many agents, one workspace |
| Remote driver | remote | interactive | split host/client | one or many agents |
| Spectator | remote view | observational | untrusted presentation input | many viewers |
| Factorio (software factory) | remote or fleet | autonomous | hostile repository and tool input | many jobs |

## Decision

Every subsystem design MUST be checked against all four modes before it is accepted. A design that
only satisfies the first is rejected.

Five consequences follow and bind the rest of the records:

1. **One authoritative session.** Rewind, fork, resume, replication, and inspection MUST derive
   from the same journaled state (0003, 0004).
2. **A trusted control plane.** Policy and session ownership stay on the host; sandboxes receive
   only bounded execution requests (0006).
3. **Bounded work.** Tool calls, subagents, and background jobs are cancellable streams with
   central limits and observability (0009, 0010, 0011).
4. **Explicit compatibility.** Model and provider quirks are structured knowledge, not branches
   scattered through call sites (0017).
5. **Views are projections.** The TUI, web client, remote client, and subagent inspector render
   the same state; none becomes an additional authority (0005).

## Consequences

- Any feature proposal MUST state how it behaves under the Spectator (untrusted presentation input)
  and Factorio (hostile tool input, no human) rows. "Works locally" is not an acceptance criterion.
- Later subsystems — the session DOM, convars, Directors, the sandbox stub, the component renderer —
  are each justified by one of the five consequences, not introduced for their own sake.
- Cost accepted: local-only shortcuts (in-process extensions, unbounded tool output, controller
  state in the UI) are prohibited even when they would be faster to ship.

## Status in omp

**Status: Partially implemented.** The four-mode rule is a design gate with no code of its own; the architecture meets the multiplexed-workspace and spectator modes, the remote-driver and factory modes only in part. (Verified 2026-10-04 against `omp2` at `083b38fe7d`.)

- Multiplexed workspace: journal-first composition in `crates/driver/src/headless/kernel.rs` (`compose_kernel`); joined-system proofs `crates/e2e/tests/p1_doc_race.rs` through `p10_lift_idempotence.rs`.
- Spectator: `crates/collab` plus `crates/driver/src/collab/{session,observer,admission,registry}.rs`; `crates/e2e/tests/p11_collab_spectator.rs` proves convergence and no viewer mutation through the in-process `omp_collab::test_relay`. The production relay is the hosted one; no relay server ships in the tree.
- Remote driver: `omp rpc` / `omp acp` over stdio, plus a local owner socket (`omp.session.v1`, `crates/proto/proto/omp/session/v1/session.proto`) with read-only `omp attach --observe`, also over an SSH forward (`omp attach --via`, `crates/app/src/attach_cmd.rs`). The daemon has a TLS listener for the gateway (`omp_rpc::Acceptor`), but no network session-control: the `SessionControl` service it registers is a stub (0039 phases R3b and R4 open). Amended 2026-12-06.
- Factory: no `crates/fleet`. ADW journals its run and resumes from the journal. `RunRecord` has seven variants, `Start`, `Dispatch`, `Settle`, `Uncertain`, `Halt`, `Done` and `Review` (`crates/journal/src/runlog.rs:241-256`). `omp adw run` writes `Start` through `RunLog::create` (`crates/app/src/adw_cmd.rs:168`, `crates/journal/src/runlog.rs:398-414`), and the driver appends `Dispatch`, `Settle`, `Uncertain`, `Halt` and `Done` in `crates/driver/src/adw/mod.rs` (for example `:266`, `:436`, `:478`, `:544-550`). `resume` is `crates/driver/src/adw/resume.rs:143`, reached by `omp adw resume` (`crates/app/src/adw_cmd.rs:40`). `crates/adw/src/lib.rs` itself leaves durability to the caller. Read 2026-12-16 at `73f19cff4c`; not run. The 0039 inventory row (`docs/adr/0039-remote-control-and-factory-modes.md:37`, "Transitions are **not journaled**, and there is **no resume**") is stale against the code above. It is outside this record and is left to a 0039 edit.
- **Unverified:** the prior note cited `PLAN.md` for a final P7 rerun. `PLAN.md` is gitignored (`.gitignore:46`, `/*PLAN.md`) and absent from a clean clone, so no rerun result is recorded in a tracked file. Treat that claim as unverified until a rerun is recorded here or in a tracked document. The P7 proofs themselves are in the tree (`crates/e2e/tests/p7_tsp.rs`, `p7_tui.rs`).

Audit 2026-12-26 (by reading code, not run): `omp_rpc::server_tls` no longer exists. `crates/app/src/daemon.rs` registers `SessionControlServer` on both the local (`:529-541`) and TCP (`:587-600`) listeners over `DaemonSessionAuthority` (`:91`), which lists no sessions and answers every other call with an error. This also outdates the 2026-12-16 amendment's statement that the listener does not serve `omp.session.v1`; the remote-driver mode stays unmet.

## References

- The Harness Playbook, "The design envelope"
- `AGENTS.md` — Architecture, Locked Deviations from pi
- 0002 for the complexity-ownership rule that these constraints enforce

## Amendment (2026-12-16)

The Remote driver bullet in `Status in omp` is stale on TLS. `omp_rpc::server_tls` no longer exists. The TLS 1.3 acceptor is `omp_rpc::Acceptor` (`crates/rpc/src/tls.rs:74`). The daemon loads it (`crates/app/src/daemon.rs:143`) and `omp auth-gateway serve --tls-cert --tls-key` serves it (`crates/app/src/auth_gateway_cmd.rs:154-165`). A non-loopback bind without TLS is refused (`crates/app/src/daemon.rs:130`, `ListenerPolicy::for_bind`).

That listener routes only the gateway, forward-proxy, inference, blob and auth services (`crates/app/src/daemon.rs:539-548`). It does not serve `omp.session.v1`. `omp attach` still reaches the owner socket locally or over an SSH forward (`crates/app/src/attach_cmd.rs`). The remote-driver mode therefore stays unmet for lack of a network session-control listener (0039 R3b), not for lack of any TLS listener. The Factory bullet is unchanged: there is still no `crates/fleet`. ADR 0039 carries the matching amendment of 2026-12-16.
