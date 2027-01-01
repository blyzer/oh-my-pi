# 0095. One primitive per concern

Status: accepted
Date: 2026-12-26
Area: foundations
Provenance: owner rule in `AGENTS.md` ("Conventions", "Composition/errors/state", "Locked Deviations from pi": Runtime, Feature graphs); the `Cargo.toml` `[workspace.dependencies]` comment; commits `9726ff8d3d` (`Hash32`), `0232f2b4e8` (foldhash), `886f8807c9` (hashing strategy).

## Context

Much of this workspace is written by agents (0035). Each contributor can pick a slightly different hasher, Unicode library, channel or executor. Each choice is locally reasonable; together they give duplicate dependencies and behavior that differs by call site. 0035 already rules on error types and enum tables; this record covers the other shared primitives.

## Decision

1. Dependency versions MUST live in the root `[workspace.dependencies]`. Members use `workspace = true` and never pin a version. A member MAY add features.
2. Content and cryptographic digests MUST use `omp_core::Hash32` (SHA-256). Discretionary in-memory maps, cache keys and fingerprints MUST use `omp_core::{FastHashMap, FastHashSet, FastState, fast_hash64}` (foldhash), which promises no persistence or collision resistance.
3. Another hash algorithm is allowed only where an external format fixes it: protocol and archive digests, checksum builtins, pi/Bun behavioral compatibility (wyhash, hashline `xxh32`) and the extension dual-hash schema (0097).
4. All Unicode, width, grapheme, normalization and ANSI/VT work MUST go through `xutf`. Utility crates for those jobs are prohibited.
5. Locks MUST be `parking_lot`; queues MUST be `flume`; priority lifecycle signals use `tokio::watch`. Time and base64 use `jiff` and `omp_core` encoding.
6. Async work MUST run on tokio and data-parallel CPU work on rayon. Custom executor crates are prohibited.
7. Local audio and ML MUST use candle. Where C or C++ runtimes may run is decided by 0080 (out of process, or through a native OS framework seam).
8. A crate that enables a feature whose code it never imports is a defect.

## Consequences

- One place to change an algorithm, and one behavior for width or hashing across surfaces.
- One runtime to reason about for cancellation and shutdown (0011).
- `clippy.toml` makes part of rule 5 mechanical. The rest depends on review.
- Cost: external contracts keep a second primitive, so "two hashers" limits discretionary use, not the dependency count. A model with no candle implementation must be ported or run out of process.

## Status in omp

Status: Partially implemented

- `crates/core/src/hash32.rs`, `crates/core/src/fasthash.rs`, root `Cargo.toml`, `clippy.toml` (`std::sync::Mutex`, tokio `mpsc`, `block_in_place`, base64, chrono).
- No member manifest was found listing `unicode-*` or `strip-ansi-escapes`. The `unicode-width`, `unicode-segmentation` and `unicode-normalization` packages are still in `Cargo.lock`, so they arrive transitively.
- `blake3` is declared by `omp-app`, `omp-ext` and `omp-shell-builtins`; `xxhash-rust` by `omp-edit`.

Gaps:

- Two members pin versions: `crates/serve/Cargo.toml` (`getrandom = "0.2"`) and `crates/storage/Cargo.toml` (`tempfile = "3"`, also in the workspace table).
- `clippy.toml` bans neither `std::sync::mpsc` nor `crossbeam` channels, so rule 5 is not fully mechanical. The `std::sync::mpsc` uses read were test code.
- `crates/gui/src/gpu.rs` drives futures with `pollster::block_on`.
- The `Cargo.toml` comment says members never select dependency features; `AGENTS.md` says extra features are fine, and `crates/app/Cargo.toml` selects them.
- `just lint-locked-maps` only warns, and no call to it was found in `.github/workflows/ci.yml`.

Unverified: nothing was built. `Cargo.lock` was not traced to show which features reach a default build (rule 8).

## Verify

```sh
rg -n "pub struct Hash32" crates/core/src/hash32.rs
rg -n "fn fast_hash64_is_deterministic_and_spreads" crates/core/src/fasthash.rs
rg -n 'getrandom = "0.2"' crates/serve/Cargo.toml
```

**Expected:** `Hash32` and the foldhash determinism test exist, and `omp-serve` still pins `getrandom`. This does not prove every member uses workspace versions, and it does not run `just lint-locked-maps`.

## References

- `AGENTS.md`, `Cargo.toml`, `clippy.toml`, `justfile`
- 0002 (one owner per hard problem), 0011 (cancellation), 0035 (language choice, errors and enum tables), 0080 (local inference placement), 0097 (dual-hash exception)
