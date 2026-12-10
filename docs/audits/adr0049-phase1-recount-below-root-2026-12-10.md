# ADR 0049 Phase 1 recount, root not counted (2026-12-10)

Evidence for the Phase 1 count under the convention of record: the crate's own node is the root, and the count is the distinct packages below it (root line skipped). The owner decided this convention on 2026-12-10. The root-included log is [adr0049-phase1-recount-2026-12-10.md](adr0049-phase1-recount-2026-12-10.md) (363, 357, 293, 194, 192, 262, 255 reproduce the ADR's root-included figures).

## Command

For each row, at the commit named, in a detached checkout:

```
cargo tree -p <crate> -e normal,build --target <triple> --locked --offline --prefix depth --format '{p}' > raw.txt
python3 docs/audits/adr0049-recount/count.py raw.txt <crate>
```

`count.py` prints `distinct_packages_incl_root` (the root-included figure) and `below_root` (the figure of record). Use `below_root`.

## Runner

Host: macOS 27.2.1 (build 26B131), arm64, local scratch worktrees. Cargo 1.99.0-nightly (c79e8f894 2026-08-04), pinned by `rust-toolchain.toml` to `nightly-2026-08-08`. No compile: `cargo tree` reads metadata only (`--locked --offline`).

## Counts (below the root; root-included in parentheses)

| Set | Target | Commit | Count of record | Root-included |
|---|---|---|---:|---:|
| baseline (before J) `omp-exec-ssh` | x86_64-unknown-linux-gnu | `6b19998751` | 362 | 363 |
| baseline `omp-exec-ssh` | aarch64-apple-darwin | `6b19998751` | 356 | 357 |
| baseline `omp-exec-local` | x86_64-unknown-linux-gnu | `6b19998751` | 261 | 262 |
| baseline `omp-exec-local` | aarch64-apple-darwin | `6b19998751` | 254 | 255 |
| landed `omp-exec-ssh` | x86_64-unknown-linux-gnu | `49ae1f1dd5` | 292 | 293 |
| landed `omp-exec-ssh` | aarch64-apple-darwin | `49ae1f1dd5` | 291 | 292 |
| landed `omp-exec-local` | x86_64-unknown-linux-gnu | `49ae1f1dd5` | 193 | 194 |
| landed `omp-exec-local` | aarch64-apple-darwin | `49ae1f1dd5` | 191 | 192 |

Each figure is exactly one lower than its root-included figure, as the ADR text predicted. The landed Linux `omp-exec-ssh` count is 292, margin 8 under the 300 budget. The exit holds on both readings.

## Raw output hashes

Raw `cargo tree` output lives outside the repository (`/tmp/adr0049-recompute-<commit>-<crate>-<triple>.txt`). The sha256 of each file:

05c5747938116ca72b1aa14717a0c8c9934ed9496398b81b3cbe25f974294086  adr0049-recompute-49ae1f1dd5-omp-exec-local-aarch64-apple-darwin.txt  lines=    4486
8d9806a14c1479b9026f146248a2456a66584128071e144d082f9093a46ba3fc  adr0049-recompute-49ae1f1dd5-omp-exec-local-x86_64-unknown-linux-gnu.txt  lines=    4622
05c5747938116ca72b1aa14717a0c8c9934ed9496398b81b3cbe25f974294086  adr0049-recompute-49ae1f1dd5-omp-exec-ssh-aarch64-apple-darwin.txt  lines=    4486
8d9806a14c1479b9026f146248a2456a66584128071e144d082f9093a46ba3fc  adr0049-recompute-49ae1f1dd5-omp-exec-ssh-x86_64-unknown-linux-gnu.txt  lines=    4622
d28282a969ff45e6404512d0613f4063b7d86996cc8188c5c00bc3082c59a2df  adr0049-recompute-6b19998751-omp-exec-local-aarch64-apple-darwin.txt  lines=    4490
fc409124a875aac2f0c9324503420e91c806a3e3ca6eb9a9aab497fd52def55f  adr0049-recompute-6b19998751-omp-exec-local-x86_64-unknown-linux-gnu.txt  lines=    4626
d28282a969ff45e6404512d0613f4063b7d86996cc8188c5c00bc3082c59a2df  adr0049-recompute-6b19998751-omp-exec-ssh-aarch64-apple-darwin.txt  lines=    4490
fc409124a875aac2f0c9324503420e91c806a3e3ca6eb9a9aab497fd52def55f  adr0049-recompute-6b19998751-omp-exec-ssh-x86_64-unknown-linux-gnu.txt  lines=    4626
