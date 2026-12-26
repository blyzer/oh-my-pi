# 0055. Extensions are locked, signed, and admitted by operator grant

Status: accepted
Date: 2026-08-20
Area: control-plane
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record (`AGENTS.md` only names the
registry/trust dual-hash schema). Commits `7daefc7fd3` (lock, resolver, trust), `caea1609c7`
(signed index)

## Context

An extension ships Python that runs beside the agent (0054), and may ask for capabilities and claim
tool names. Installing one therefore raises four separate questions: which bytes, from which
publisher, approved by whom, and still considered safe. The forces are inferred from the code; no
document states why this design was chosen.

## Decision

1. `omp-ext` MUST stay a pure domain: data transformations over declared configuration and durable
   on-disk state. It owns no process, connection, or CLI; hosts and the CLI sit above it.
2. A resolution MUST be locked in `omp.lock` (`LOCK_VERSION = 2`): exact versions, per-target
   wheels, and BLAKE3 (`b3:`) plus SHA-256 (`sha256:`) digests. A reader MUST reject a newer format,
   another layer, a runtime other than CPython `==3.14.*` / `cp314t`, an index strategy other than
   `first-index`, malformed digests, and `link` sources.
3. The registry is a signed JSON index snapshot (`INDEX_VERSION = 1`). Its Ed25519 signature covers
   every field but itself; it MUST be inside its validity window, and extensions MUST be uniquely
   sorted by id.
4. Each artifact carries a publisher Ed25519 signature over `blake3 || sha256 || capability_digest`.
   Downloaded wheel bytes MUST match the signed size and both digests; URLs are `https://` or
   `file://`, capped at 256 MiB.
5. Publisher keys are pinned on first use. A changed key MUST be rejected unless the old key signed
   the rotation; `omp ext trust --key` is the one operator override.
6. Admission requires an operator grant bound to extension id, publisher key, layer, workspace
   scope, capability digest, trust tier (`Sandboxed` or `Trusted`), and ship level. The most specific
   workspace grant wins; a broader grant MUST NOT paper over a change. Session-only grants are never
   persisted.
7. Revocations are a second signed snapshot. Stale data warns in ordinary offline mode and rejects
   in strict offline mode, which also requires a snapshot to exist.
8. A release that shadows a bundled capability MUST match an explicit user-configured claim; being
   in the index never changes precedence.
9. Failures use the closed `ExtensionCode` vocabulary, each with a stable exit class.

## Consequences

- A committed lock reproduces the same bytes on another machine; changed capabilities re-prompt.
- Prohibited: unpinned git sources, direct-URL requirements, native code in vendored trees.
- Cost accepted: publisher and index keys must be managed, signed snapshots expire and need
  refresh, and the two-hash schema keeps BLAKE3 alive against the hashing rule (0056).

## Status in omp

**Partial.**

- Implemented: `crates/ext/src/{lock,trust,index,resolver,upgrade,doctor}.rs`; verification wired in
  `crates/app/src/ext_cli/mod.rs` and `crates/app/src/update_cmd.rs`; signed index and revocation
  refresh in `crates/envd/src/server.rs` and `crates/driver/src/ext_updates.rs`.
- Gap: `grant_covers` and `revocation_for` are called only from `crates/app/src/ext_cli/`. No call
  was found in `crates/envd` or `crates/driver`, so load-time re-enforcement is not shown.
- Gap: no default index URL or index key, and no publisher-side signing or index-building tool, was
  found in `crates/ext` or `crates/app`.
- Drift: `trust::capability_digest` hashes with `Hash32` (SHA-256) but labels the result `b3:`,
  while `config::manifest_capability_digest` uses real BLAKE3 under the same prefix.

## References

- 0054 (Python extension runtime this gates), 0017 (environment daemon materializes sites),
  0011 (policy stays on the trusted side), 0042 (the other third-party code path)
- 0033 (secrets are not extension settings), 0056 (hash exceptions), 0059 (dependency licensing)
- `crates/ext/README.md`, `crates/ext/src/trust.rs`, `crates/ext/src/index.rs`,
  `crates/ext/src/lock.rs`
