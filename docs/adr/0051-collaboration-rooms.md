# 0051. Collaboration rooms replicate a host-owned session over an encrypted relay

Status: accepted
Date: 2026-08-22
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code, history, and `crates/collab/README.md`; no owner record.
Commits `c3558be884`, `04cae57794`, `138708e810`.

## Context

Watching or steering another person's session needs a path between machines, usually through a
server neither side should have to trust with the content. It must also not give the remote side a
second copy of authority over tools, files, or history (0001, the Spectator and Remote driver
rows).

## Decision

- Exactly one process, the host, owns the authoritative session. Guests render a replica; they
  never read host journal files and never execute host effects.
- Frames are sealed with AES-256-GCM under a per-room key (`crates/collab/crypto.rs`). Browser join
  links keep credentials in the URL fragment.
- The wire is revision 3 JSON inside a four-byte relay envelope; only that revision is accepted
  (`PROTOCOL_REVISION`). Room links, envelope, and frame grammar match the browser client
  `collab-web`; native agent inspection adds detached DOM snapshot and event frames.
- Writing requires a write token. A link without it is read-only and its mutations are rejected by
  the host (`crates/collab/host.rs`).
- An admitted guest prompt enters the host's single agent mailbox; its effects use the same
  environment grants and durable approval route as a local prompt
  (`crates/driver/src/collab/remote_admission.rs`).
- `omp-collab` owns protocol, crypto, and transport and MUST NOT depend on application or UI code.
- The default relay is `wss://my.omp.sh`; a different relay URL can be given.

## Consequences

- The relay forwards sealed frames; because the key travels with the link and not through the relay,
  it cannot read content (inferred from the design).
- Anyone holding a full link can prompt the host's agent. Link handling is the access control.
- Prohibited: guest-side tool execution or a guest-authoritative fork of the shared session.
- Cost accepted: a second replication format beside the session DOM events, and compatibility with a
  client that lives outside this tree.

## Status in omp

**Partial.**

- `crates/collab/` (codec, crypto, host, link, relay, replication, presence; unit tests inline).
- `crates/driver/src/collab/` owns host and guest sessions; chat offers
  `/collab [start|view|status|stop] [relay]`, `/join <link>`, `/leave`
  (`crates/chat/src/commands/misc.rs`).
- No relay server was found in this tree, and `collab-web` is not in it, so browser compatibility
  was not verified for this record.
- `JoinArgs` ("Standalone collaboration guest options") is declared in `crates/app/src/cli.rs` but
  referenced nowhere: there is no standalone `omp join` command.

## References

- 0001 (Spectator and Remote driver modes), 0005 and 0006 (replication derives from the tree)
- 0007 (controller owns state; guests are projections), 0050 (other remote surfaces)
- `crates/collab/README.md`
