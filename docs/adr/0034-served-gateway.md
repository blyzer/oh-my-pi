# 0034. The served gateway is a gRPC projection of the engine, not a second one

Status: accepted
Date: 2026-08-08
Area: inference
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; `omp-serve` and `AGENTS.md` state the rule;
`9c85c97b6a` (gateway protocol), `10b7c00765` (`omp-serve` crate)

## Context

Other processes and machines need inference, login state and blobs without holding provider
credentials or reimplementing routing. A service layer that grows its own logic becomes a second
production stack with its own authorities, which `AGENTS.md` forbids.

## Decision

- `omp-serve` MUST only validate, convert, manage stream lifecycle and map gRPC status. Canonical
  behavior stays in the inference, catalog, tool and storage crates.
- Long-lived state MUST be injected from daemon-owned registries and stores.
- A local endpoint is an owner-only Unix socket or named pipe. A TCP listener MUST require a bearer
  token; without one the daemon refuses to start (`UnauthenticatedTcp`).
- The forward proxy MUST accept only the closed native request vocabulary, never a caller-chosen
  credential sink, and MUST NOT return upstream credential headers.
- Raw credential reveal MUST require server-inserted identity and provider scope.

## Consequences

- One daemon assembly serves three commands: `omp serve` and `omp auth-broker serve` (local), and
  `omp auth-gateway serve` (TCP, default `127.0.0.1:4000`).
- Clients negotiate with `Gateway.Hello` on schema revision and capability strings.
- A TCP bearer token covers every registered service, including credential mutations on `Auth`.
  It is an administrative credential, not an inference-only one.
- Cost accepted: protobuf conversion code (`crates/serve/src/inference.rs` is the bulk of the crate).

## Status in omp

**Partial.** `crates/app/src/daemon.rs` registers `Gateway`, `ForwardProxy`, `Inference`, `Blob` and
`Auth`, with a reloadable bearer interceptor on all five over TCP. Projections are
`crates/serve/src/{inference,auth,blob}.rs`; the forward proxy is `crates/app/src/gateway_rpc.rs`,
which tests that its response has no header surface. Blob uploads are capped at 64 MiB.

Gaps and drift:

- `RevealCredential` needs an `AuthenticatedRevealContext`; only tests construct one, so the daemon
  always denies it.
- `docs/architecture/processes.md` says gRPC health is provided by `crates/rpc/src/health.rs`; the
  daemon's service list does not add it.
- `Hello` advertises `auth`, `inference.native`, `gateway.forward`, while the comment in
  `gateway.proto` lists ids such as `inference.turn` and `blob.v1`.
- The local broker listener checks no token, although `omp auth-broker token` prints one.

## References

- `docs/architecture/processes.md`; `AGENTS.md`, "Architecture"
- 0026 (the provider infrastructure being projected), 0033 (credentials; broker is not gateway),
  0050 (embedding protocols: stdio NDJSON, distinct from this gRPC surface), 0008 (blob store),
  0004 (one production composition, which constrains this layer)
- `crates/serve/README.md`, `crates/proto/proto/omp/gateway/v1/gateway.proto`
