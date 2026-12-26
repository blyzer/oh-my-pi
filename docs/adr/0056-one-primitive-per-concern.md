# 0056. One primitive per concern

Status: accepted
Date: 2026-08-26
Area: foundations
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Conventions", "Composition/errors/state") and the
`Cargo.toml` `[workspace.dependencies]` comment. Commits `cd9f5f7d81` (strum), `9726ff8d3d`
(`Hash32`), `0232f2b4e8` (foldhash), `886f8807c9` (hashing strategy)

## Context

The workspace has 46 crates under `crates/`, much of it written by agents (0053). Each can pick a
slightly different hasher, Unicode library, error shape, or enum table. Each choice is locally
reasonable; together they give duplicate dependencies and behaviour that differs by call site.

## Decision

1. Dependency versions MUST live in the root `[workspace.dependencies]`; members use
   `workspace = true` and never pin a version.
2. Content and cryptographic digests MUST use `omp_core::Hash32` (SHA-256). Discretionary in-memory
   maps, cache keys, and fingerprints MUST use `omp_core::{FastHashMap, FastHashSet, FastState,
   fast_hash64}` (foldhash), which promises no persistence or collision resistance. `AGENTS.md`
   records the benchmark behind both and says not to relitigate it.
3. Other hash algorithms are allowed only where the format fixes them: git, archive CRCs, protocol
   digests, checksum builtins, pi/Bun compatibility (wyhash, hashline `xxh32`), and the extension
   dual-hash schema (0055).
4. All Unicode, width, grapheme, normalization, and ANSI/VT work MUST go through `xutf`.
   `unicode-*`, `utf8-*`, and `strip-ansi-escapes` style crates are banned.
5. Library errors MUST be `thiserror` enums with typed `#[source]`/`#[from]` inner errors. No string
   payload variants and no stringified inner errors; render once at the app (`miette`) boundary.
6. Enum/string tables MUST derive from `strum`. The only escape is a local `macro_rules!` emitting
   both directions from one table (`vocab!` in `crates/observability/src/semconv.rs`).
7. The same rule covers concurrency and time primitives that `clippy.toml` can enforce:
   `parking_lot` locks, `flume` channels, `jiff`, and `omp_core` base64.

## Consequences

- One place to change an algorithm, and one behaviour for width or hashing across surfaces.
- `clippy.toml` makes part of this mechanical; the rest is reviewer-reject.
- Cost accepted: external contracts keep a second primitive (BLAKE3, `xxhash-rust`), so "two
  hashers" is a rule about discretionary use, not a dependency count.

## Status in omp

**Partial.**

- Implemented: `crates/core/src/hash32.rs`, `crates/core/src/fasthash.rs`, root `Cargo.toml`,
  `clippy.toml`. No crate manifest lists `unicode-*`, `rustc-hash`, `ahash`, or `fnv`. `blake3`
  appears only in `omp-app`, `omp-ext`, `omp-shell-builtins`; `xxhash-rust` only in `omp-edit`.
- Gap: string-payload error variants remain, e.g. `Apply(String)`, `Match(String)` in
  `crates/edit/src/error.rs`; `CommandNotFound(String)` in `crates/shell/src/error.rs`;
  `ExtensionError` carries stringified causes as detail text; `Owner(Str)` in
  `crates/observability/src/lib.rs` wraps formatted errors.
- Doc drift: the `Cargo.toml` comment says members never select dependency features; `AGENTS.md`
  says extra features are fine, and `crates/app/Cargo.toml` does select them.
- `lint-locked-maps` and `lintx` in `justfile` are not run by CI (0057); the former only warns.

## References

- 0002 (one owner per hard problem), 0053 (why discipline is mechanical), 0044 (parse-once text
  path that depends on `xutf`), 0008 (`Hash32` artifact addresses), 0055 (dual-hash exception)
- `AGENTS.md`, `Cargo.toml`, `clippy.toml`, `crates/core/README.md`
