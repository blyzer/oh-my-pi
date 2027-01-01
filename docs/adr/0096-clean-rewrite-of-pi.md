# 0096. A clean rewrite of pi: port behavior, not shape

Status: accepted
Date: 2026-12-26
Area: foundations
Provenance: owner rules in `AGENTS.md` ("Conventions", "Porting (from pi)", "Locked Deviations from pi") and `crates/core/src/dirs.rs`; commits `9c85c97b6a`, `7ec2f67917`, `c50bcce848`.

## Context

This tree is a Rust rewrite of `pi` (0035). A port that treats the source as a specification of shape carries over compensations for the old runtime (throttles, GC workarounds, UTF-16 defenses) and old names that then need aliases forever. The project is pre-release, so nothing yet depends on old names inside this tree.

## Decision

1. Porting MUST reproduce observable behavior, not TypeScript structure. Read the pi implementation in detail first, copy its tests, drop TS-shaped compensations and reimplement where the shape is wrong. Where pi is weak, the port exceeds it.
2. The "Locked Deviations from pi" list in `AGENTS.md` is normative. "pi does X" is NEVER an argument against a listed deviation. This record does not copy the list; the records that reason about its items hold the reasoning.
3. Clean cutovers only. Compatibility shims, old names and deprecated aliases are PROHIBITED; every caller is updated and obsolete exports and tests are removed in the same change.
4. Environment variables are `OMP_*`, never `PI_*`. Ported code strips upstream variables, context objects and branding. The only reader of `PI_*` is the v1 importer (0093).
5. User configuration lives in `~/.o2`, overridden by `OMP_CONFIG_DIR`, with named profiles under `profiles/`. The single source is `omp_core::dirs::config_dir` (`CONFIG_DIR_NAME = ".o2"`). Configuration NEVER lives under the data directory, `~/.omp` or XDG config.
6. Data, state and cache are separate roots: `OMP_DATA_DIR`, `OMP_STATE_DIR`, `OMP_CACHE_DIR`, else the XDG variable plus `omp`, else the XDG home default plus `omp`.
7. A hash or wire format fixed by pi compatibility is behavior, not an alias. `AGENTS.md` lists those exceptions (see 0095).

## Consequences

- v2 keeps its configuration apart from v1's `~/.omp`. Data, state and cache under XDG can still coincide with a relocated v1 (0093, rule 10).
- v1 users get nothing picked up by old name. Carrying anything over needs an explicit importer that reads the old form once.
- v1 properties worth keeping are rebuilt natively, without reopening a deviation (0046).
- Cost: every rename is a whole-tree change, and parity is proven per behavior instead of inherited.

## Status in omp

Status: Partially implemented

- `crates/core/src/dirs.rs` implements the roots, the `.o2` default and profile name checks.
- `crates/driver/src/v1_import/locate.rs` reads `PI_CONFIG_DIR`, `PI_CODING_AGENT_DIR` and `PI_PROFILE`.
- `crates/driver/src/prompt_input.rs` has a test that user prompts are not read from `~/.omp`.
- Convars declare the v1 keys they take over as `legacy.path` metadata, which the importer's settings step converts (`crates/driver/src/v1_import/settings.rs`). It is conversion input, not a live alias.
- `native_directories` in `dirs.rs` implements the order in rule 6.

Open points:

- The project directory is still `.omp` (`PROJECT_DIR` in `crates/core/src/workspace_trust.rs`; used by `crates/driver/src/cfg.rs`). The `AGENTS.md` rule speaks only of user configuration.
- `crates/app/src/ext_cli/mod.rs` keeps a `legacy_manifest` branch for releases without features, capabilities or declarations. Whether it is a shim banned by rule 3 is not stated.
- `AGENTS.md` cites `.plan/parity-regression-audit.md` as the full deviation ledger and `PLAN.md` as the authoritative plan. Both are gitignored and absent from a clean clone.

Unverified: no whole-tree audit for leftover shims or aliases was done, and no `PI_*` use outside `crates/*/src` was searched for.

## Verify

```sh
rg -n 'CONFIG_DIR_NAME: &str = ".o2"' crates/core/src/dirs.rs
rg -n 'PROJECT_DIR: &str = ".omp"' crates/core/src/workspace_trust.rs
```

**Expected:** user config defaults to `.o2`, and the project directory is still `.omp`. This does not prove `PI_*` is unread outside the v1 importer, and it does not audit leftover shims.

## References

- `AGENTS.md`, `PHILOSOPHY.md` ("Clean cutover, always"), `crates/core/src/dirs.rs`
- 0001 and 0002 (envelope and ownership), 0035 and 0036 (stack), 0046 (v1 properties), 0093 (import), 0095 (shared primitives)
