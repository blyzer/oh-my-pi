# Knowledge base — semantic memory

Offline map of **where symbols live** and **which domain owns which semantics**.

Only this guide, [`semantics.md`](semantics.md) (hand-written) and the narrative [`../knowledge-base.md`](../knowledge-base.md) are checked in. The Tier 0 and Tier 1 files the generators write are local rebuild products and are gitignored. A checked-in copy went stale with nothing to say so: the last Tier 0 files were committed on 2026-11-10 and the last Tier 1 files on 2026-11-13, neither recorded the commit it was built from, and nothing in CI or `just lint` read them. Each generator now writes a `provenance` block (`revision`, `dirty`, `generated_at`) into its summary file, so a local copy can be checked against `git rev-parse HEAD`.

## What to use for which question

| Question | Use | How you know it is current |
| --- | --- | --- |
| Where is this symbol; who calls, references or implements it? | [`omp kb query`](#query-the-code-index) | The answer carries `stale`, `revision` and `fingerprint` |
| Exact definition or references right now | Tier 3, live LSP (the `lsp` tool, an IDE) | Always |
| Which crate owns this domain? | [`semantics.md`](semantics.md) | Hand-written: check it against the crate |
| A quick name → path:line map with no index build | Tier 0 or Tier 1 generator | `provenance.revision` in its summary file |

## Query the code index

`omp kb` works on one repository (`--repo`, default `.`). Its derived cache lives in that worktree's git directory, never in the source tree (`crates/kb`).

| Command | What it does |
| --- | --- |
| `omp kb update` | Builds the index and publishes it atomically; prints `revision` and `fingerprint` as JSON. |
| `omp kb query <symbol>` | Answers from the stored index with no analysis. A symbol matches by exact name or by full symbol id. |
| `omp kb query <symbol> --live` | Rebuilds the index in memory, then answers; `stale` is `false` by construction. |
| `omp kb refresh <paths...>` | Marks the index as needing a refresh and prints `{"scheduled":true}`. Paths must be inside the repository. The next `query` reports `stale: true` until `omp kb update` runs. |

A `query` answer has `source` (`indexed` or `live`), `stale`, `revision`, `fingerprint`, `query`, `miss` (`true` when nothing matched) and `results`. Each result lists `definitions`, `references`, `implementations`, `callers` and `callees` with locations.

**Freshness.** `stale` is `true` when the stored index no longer matches the worktree: a refresh is pending, the commit differs, or the content hash of any indexed file differs. Treat a `stale: true` answer as a hint to run `omp kb update`, not as a fact about the current tree.

**Failure.** The index fails closed: a missing index (`run omp-kb update first`), a digest mismatch or an unknown version is an error, not an empty answer. `update` also errors, and publishes nothing, when HEAD or an indexed file changes while it runs, or when the build finds no definitions at all.

**Producers.** `update` runs the `rust-analyzer`, `scip-typescript` and `scip-python` producers (override the program with `RUST_ANALYZER`, `OMP_KB_SCIP_TYPESCRIPT` or `OMP_KB_SCIP_PYTHON`). A producer whose binary is absent is skipped, and files no producer covered are indexed from tree-sitter syntax only. The Rust producer is `rust-analyzer scip`, the same kind of run as Tier 2 below, so expect a cold `update` to cost about what `gen-scip.sh` does.

**Not verified here.** How accurate `callers` and `references` are on this workspace, on SCIP versus the syntactic fallback; and what an `update` costs on it. A result has no field that marks a caller as test code or production code.

## Generated tiers (local only)

| Tier | Command | What you get | What you don't |
| --- | --- | --- | --- |
| **0 · Text** | `python3 scripts/knowledge-base/gen-symbols.py` | Fast column-0 `pub` API surface → `lookup.json`, `summary.json`, `by-crate/*.jsonl` | Nested, `pub(crate)` and impl methods |
| **1 · AST outline** | `python3 scripts/knowledge-base/gen-ast-symbols.py` | Per-file rust-analyzer structure: structs, traits, **impl methods**, private items, qualified names → `ast-lookup.json.gz`, `ast-summary.json` | Cross-file references, trait-impl resolution across crates |
| **2 · SCIP** | `scripts/knowledge-base/gen-scip.sh` | Workspace semantic graph (defs + refs + external symbols) → `index.scip` | Slow; needs clean analysis (this repo's Cranelift/pyo3 graph can fail hard) |
| **3 · Live LSP** | IDE / agent `lsp` tools | Exact definition/refs/impls right now | Not a stored artifact |

All files these write under `docs/knowledge-base/` are gitignored. Read `provenance.revision` in `summary.json` or `ast-summary.json` before trusting one: if it differs from `git rev-parse HEAD`, regenerate.

```sh
# Tier 1: regenerate (~15–20s), then look a symbol up
python3 scripts/knowledge-base/gen-ast-symbols.py
python3 -c 'import gzip,json; idx=json.load(gzip.open("docs/knowledge-base/ast-lookup.json.gz")); print(idx["Kernel::run_turn"]); print(idx["compose_kernel"])'

# Is the local copy current?
python3 -c 'import json; print(json.load(open("docs/knowledge-base/ast-summary.json"))["provenance"])'; git rev-parse HEAD

# Full outline including fields/variants
OMP_KB_AST_FULL=1 OMP_KB_AST_KEEP_JSONL=1 python3 scripts/knowledge-base/gen-ast-symbols.py

# Heavy SCIP (optional; may take tens of minutes / fail on unclean analysis)
scripts/knowledge-base/gen-scip.sh
```

## Limits (honest)

- Tier 1 uses rust-analyzer's **per-file** `symbols` outline — parent-qualified paths like `Kernel::run_turn` work; generics are stripped for lookup aliases (`Kernel<C>::run_turn` also answers to `Kernel::run_turn`).
- Tier 1 is **not** type-aware: it will not tell you every `impl Trait for T` across the crate graph. That is `omp kb`, Tier 2 (SCIP) or Tier 3 (LSP).
- Name collisions remain multi-hit lists; disambiguate with `crate` / `qual` / `path`.
- A symbol map says a symbol exists and where. It does not say that an ADR is built, that a path is reached in production, or that a behavior works.
