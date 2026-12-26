# 0059. MIT first-party, fail-closed dependencies, notices in the binary

Status: accepted
Date: 2026-08-20
Area: stack
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; contribution terms are stated in `CONTRIBUTING.md`.
Commits `9c85c97b6a` (`LICENSE`), `4a05f35950` (policy and notices)

## Context

The product ships as one binary that statically links Rust dependencies and an embedded CPython
(0054). Attribution must travel with that binary, a new dependency must not widen the licence set
unnoticed, and some in-tree material has no documented licence at all.

## Decision

1. First-party code is MIT, copyright Stencil Labs, Inc.; contributions are submitted under MIT
   with no CLA.
2. Dependencies MUST pass `deny.toml`: a permissive allowlist, unused allowances denied, unknown
   registries and git sources denied (one git source is allowed).
3. Copyleft and unusual licences MUST be per package and version (MPL-2.0 for `bitmaps`, `im`,
   `option-ext`, `sized-chunks`; WTFPL for `terminfo`), mirrored in `about.toml`.
4. Material without an established licence MUST be listed as excluded from the MIT grant, with a
   machine-readable provenance inventory.
5. `LICENSE` and `THIRD-PARTY-NOTICES.txt` MUST ship with the product: compiled into `omp` and
   printed by `omp --license`, and copied into npm packages.
6. Crates that adapt upstream code carry a `NOTICE`.

## Consequences

- A new licence fails the build until someone reviews it.
- Cost accepted: exceptions are version-pinned and need upkeep; the notices file is large and
  committed.

## Status in omp

**Partial.**

- Implemented: `just license-check` (`cargo deny --locked check licenses sources`) in CI;
  `crates/app/src/cli.rs`; `scripts/gen-npm-packages.py`.
- Gap: CI installs `cargo-about` but never runs it, and no recipe or script renders
  `scripts/rust-third-party-notices.hbs`. Nothing checks the committed notices against
  `Cargo.lock`. A spot check found `aead`, `ashpd`, and `aes 0.9.2` in the lock and not in the
  notices (not a full regeneration).
- Gap: `license-check` does not run cargo-deny `advisories` or `bans`.
- Open rights review: 90 provider logos (`crates/tui/assets/login`) are excluded from MIT yet
  embedded into the binary by `crates/tui/build.rs`. The 21 Cursor/Devin schemas under
  `fixtures/llm-oracle/vendor-schemas` are likewise excluded, and `crates/ai/build.rs` reads them.

## References

- 0019 (runtime and local ML dependencies this policy gates), 0054 (embedded CPython notices,
  `crates/py/THIRD-PARTY-NOTICES.txt`), 0053 (Rust dependency graph), 0057 (CI gate),
  0055 (separate: trust in third-party extensions, not their licences)
- `LICENSE`, `deny.toml`, `about.toml`, `THIRD-PARTY-NOTICES.txt`, `CONTRIBUTING.md`
