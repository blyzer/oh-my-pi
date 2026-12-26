# 0003. A clean rewrite of pi: port behavior, not shape

Status: accepted
Date: 2026-08-14
Area: foundations
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Porting (from pi)", "Locked Deviations from pi") and
`crates/core/src/dirs.rs`; commits `9c85c97b6a` (no shims, `OMP_*`), `7ec2f67917` (port behavior),
`c50bcce848` (config directory)

## Context

This tree is an all-Rust rewrite of `pi` and of omp v1, which is TypeScript and lives on `main`. A
rewrite that treats the source as a specification of *shape* carries over compensations for the old
runtime (throttles, GC workarounds, UTF-16 defenses) and old names that then need aliases forever.
The repository is pre-release, so nothing yet depends on the old names inside this tree.

## Decision

- Porting MUST reproduce observable behavior, not TypeScript structure. Read pi's implementation
  in detail first, copy its tests, drop TS-shaped compensations, and reimplement where the shape is
  wrong. Where pi is weak, the port exceeds it.
- The "Locked Deviations from pi" list in `AGENTS.md` is normative. "pi does X" is NEVER an
  argument against a listed deviation; regressing to pi shape is a defect. The list covers embedded
  CPython only (0054), the in-process shell (0039), edits through the document authority (0018),
  the fixed tool roster (0035), providers as data (0025), banded prompts (0032), regimes in the
  control plane (0023), tokio and rayon only, candle for local ML (0019), and lean feature graphs.
- Clean cutovers only. Compat shims, old names, and deprecated aliases are PROHIBITED; every caller
  is updated and obsolete exports and tests are removed in the same change.
- Environment variables are `OMP_*`, never `PI_*`. Ported code strips upstream variables, context
  objects, and branding instead of aliasing them.
- User configuration lives in `~/.o2`, overridden by `OMP_CONFIG_DIR`. The single source is
  `omp_core::dirs::config_dir` (`CONFIG_DIR_NAME = ".o2"`, pinned by test). Configuration NEVER
  lives under the data directory, `~/.omp`, or XDG config.
- Data, state, and cache are separate roots: `OMP_DATA_DIR`, `OMP_STATE_DIR`, `OMP_CACHE_DIR`,
  else the XDG variable, else the XDG home default.

Where a hash or wire format is externally fixed by pi compatibility (secrets wyhash, hashline xxh32
tags, MCP name shortening), `AGENTS.md` lists it as an explicit exception. That is behavior, not an
alias.

## Consequences

- omp2 can run next to omp v1 without sharing a configuration directory. That this motivated `.o2`
  is inferred; the code only records that the owner pinned it.
- Users of v1 do not get their files picked up by name. Anything carried over needs an explicit
  importer or migration (0009), which reads the old form once and does not keep it alive.
- Cost accepted: every rename is a whole-tree change, and parity has to be proven per behavior
  (0057, 0060) instead of being inherited.

## Status in omp

**Partial.** `crates/core/src/dirs.rs` implements the roots and the `.o2` default. No `"PI_…"`
string literal appears under `crates/*/src`.

Gaps and exceptions:

- `crates/driver/src/prompt_input.rs` still discovers `SYSTEM.md`, `APPEND_SYSTEM.md`, and
  `TITLE_SYSTEM.md` under `~/.omp` and `<project>/.omp`, which contradicts the `~/.omp` rule.
- The project overlay directory is still `.omp` (`CfgFiles::new` in `crates/driver/src/cfg.rs`).
  The `AGENTS.md` rule speaks of user configuration and does not say what the project name should be.
- Migration and compatibility code exists: `legacy.path` metadata on convars and the `~/.omp` move
  in `crates/app/src/config_cmd.rs`; legacy memory-bank adoption (0010); a legacy browser artifact
  form in `crates/tools/src/browser.rs`. No record says which of these fall under the shim ban.
- `AGENTS.md` cites `.plan/parity-regression-audit.md` as the full deviation ledger and `PLAN.md`
  as the authoritative plan. Neither was committed (`.gitignore` excludes `/.plan/` and
  `/*PLAN.md`); `docs/PLAN.md` is a partial reconstruction, not the original.

## References

- `AGENTS.md` "Conventions", "Porting (from pi)", "Locked Deviations from pi"
- 0001 and 0002 (the envelope and ownership rules the rewrite is built around), 0053 and 0054 (the
  stack), 0018, 0019, 0025, 0032, 0035, 0039 (individual deviations), 0009 (explicit import),
  0057 (how behavior is proven), 0060 (RPC parity gaps with v1)
