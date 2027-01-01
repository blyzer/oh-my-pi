# 0097. Extensions are locked, signed, and admitted by operator grant

Status: accepted
Date: 2026-12-26
Area: control-plane
Provenance: reconstructed from code and history (`7daefc7fd3`, `caea1609c7`). `AGENTS.md` names only the registry/trust dual-hash schema; no owner record states the rest.

## Context

An extension is Python that runs beside the agent (0036). It asks for capabilities and may claim tool names. Installing one raises separate questions: which bytes, from which publisher, approved by whom, and still considered safe. The forces are inferred from the code.

## Decision

1. `omp-ext` MUST stay a pure domain: data transformations over declared configuration and durable on-disk state, with no process, connection or CLI.
2. A resolution MUST be locked in `omp.lock` (`LOCK_VERSION = 2`): exact versions and per-target wheels with BLAKE3 (`b3:`) and SHA-256 (`sha256:`) digests. A reader rejects a newer format, a runtime other than CPython 3.14 free-threaded, an index strategy other than `first-index`, malformed digests and `link` sources. Direct-URL requirements are refused.
3. The registry is an Ed25519-signed JSON index snapshot, valid only inside its window, with extensions uniquely sorted by id.
4. Each artifact carries a publisher Ed25519 signature over `blake3 || sha256 || capability_digest`. Downloaded wheels MUST match the signed size and digests, come from `https://` or `file://`, and are capped at 256 MiB.
5. Publisher keys are pinned on first use. A changed key is rejected unless the old key signed the rotation or the operator accepts it through `omp ext trust`.
6. A grant is operator-originated and bound to extension id, publisher, layer, workspace scope, capability digest, tier and ship level. The most specific workspace grant wins; a broader grant MUST NOT cover a change. Only persistent grants are written to disk.
7. An unsigned local extension has a path identity instead of a publisher, and its grant digest MUST also bind the manifest and the code tree.
8. Revocations are a second signed snapshot. Stale data warns, and rejects in strict offline mode, which also requires a snapshot.
9. A release that shadows a bundled capability MUST match an explicit user claim.

Which capability names need a grant, and how scopes narrow them, is decided by 0076; credential host placement by 0075.

## Consequences

- A committed lock reproduces the same bytes elsewhere; changed capabilities ask again.
- Cost: publisher and index keys must be managed, signed snapshots expire, and the two-hash schema keeps BLAKE3 alive (0095).

## Status in omp

Status: Partially implemented

- `crates/ext/src/{lock,trust,index,resolver,upgrade}.rs` implement the formats and checks.
- `crates/app/src/ext_cli/mod.rs` verifies signatures, size, digests, key pins and revocation at install.
- `crates/driver/src/discovery/native.rs` loads local path extensions as `sandboxed` and calls `grant_covers` with `path_grant_digest` for CONTROL, workspace DATA and credential grants.
- `crates/driver/src/ext_updates.rs` and `crates/envd/src/server/session.rs` verify signed indexes and revocations when checking for updates.

Gaps:

- `validate_shadow_consent` in `crates/ext/src/index.rs` has no caller, so rule 9 is not enforced by it.
- No load of registry-installed extensions from `omp.lock` was found in `crates/driver` or `crates/envd` (only update checks read it), so load-time re-checking of signatures and revocations is not shown.
- `trust::capability_digest` hashes with `Hash32` (SHA-256) but labels the result `b3:`.
- No publisher-signing or index-building tool was found outside test code, and no default index signing key was found.

Unverified: nothing was run; rules 3 and 8 were read only in `crates/ext` and the install path, not for every caller.

## Verify

```sh
rg -n "pub const LOCK_VERSION: u32 = 2" crates/ext/src/lock.rs
rg -n "pub fn validate_shadow_consent" crates/ext/src/index.rs
rg -l "validate_shadow_consent" crates --glob '*.rs'
```

**Expected:** the lock version is 2, the consent function exists, and the only hit is `crates/ext/src/index.rs`. This proves it has no other Rust caller in `crates/`. It does not prove signatures are re-checked when a locked extension is loaded.

## References

- `crates/ext/README.md`, `crates/ext/src/trust.rs`, `crates/ext/src/index.rs`, `crates/ext/src/lock.rs`
- 0006 (policy on the trusted host), 0036, 0050 (URL-scheme claims), 0075, 0076, 0095
