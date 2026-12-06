# Incremental dev-profile benchmark: omp2 vs perf/incremental-dev

Status: measured on a contended host. Every timed build ran with load1 above 4, so every number is an upper bound. The result does not support merging the branch.

## Question
Does `[profile.dev] incremental = true` (branch `origin/perf/incremental-dev`, commit `86b8f2b0f2`) make edit-rebuild loops faster than `incremental = false` on `origin/omp2` (`a8a081e99c`)? The branch's own comment says incremental builds are not cacheable by sccache, so the trade-off is also a question.

## Setup
- Base: `origin/omp2` at `a8a081e99cdd004c43ad949101e8c0971d23e4c5`. Candidate: `origin/perf/incremental-dev` at `86b8f2b0f24afcb30ab348f8f035b0e86e2e4b88`. The branch changes only `Cargo.toml` `[profile.dev] incremental` from `false` to `true`.
- Each ref ran in its own detached worktree. Git-ignored `vendor/` was copied in with `cp -c -R`.
- Command for every timed build: `cargo test --workspace --no-run --locked`, toolchain `nightly-2026-08-08` (cargo 1.99.0-nightly).
- Edit sites, the same for both refs: `crates/core/src/lib.rs` (omp-core, 57 of 63 workspace members depend on it) and `crates/evalgate/src/lib.rs` (omp-evalgate, a leaf whose only workspace dependency is omp-core). Each edit appended a new `#[allow(dead_code)] fn bench_probe_<n>()`; the file was restored with `git checkout` afterwards.
- Per run, per ref: `rm -rf target`, timed cold build, leaf edit and timed build, restore, untimed resync build, core edit and timed build, restore, remove `target`. Refs alternated: base, cand, base, cand, base, cand.

## Environment evidence
- The measurement shell ran `unset CARGO_INCREMENTAL RUSTC_WRAPPER` before each build. The same shell then printed `ENVCHECK n_set=0`, so both variables were absent. The log of each of the 24 builds (18 timed, 6 untimed resync) contains that line.
- The owner's profiles export `CARGO_INCREMENTAL=1`. It was not in the measurement shell, so the `[profile.dev]` setting was what was tested.
- `cargo test --workspace --no-run --locked --unit-graph` confirmed the effective profile: 474 workspace units with `incremental=false` on base and `incremental=true` on cand. All other profile fields matched.
- `RUSTC_WRAPPER` was unset, so **sccache was not used in any build.** The sccache trade-off named by the branch comment is therefore not measured here.

## Results (timed builds, seconds, wall clock)
| case | ref | run 1 (s) | run 2 (s) | run 3 (s) | median (s) | min-max (s) |
|---|---|---|---|---|---|---|
| cold | base | 1,875.8 | 1,172.3 | 1,419.9 | 1,419.9 | 1,172.3-1,875.8 |
| cold | cand | 1,807.4 | 1,629.3 | 1,565.2 | 1,629.3 | 1,565.2-1,807.4 |
| leaf | base | 41.4 | 26.9 | 40.0 | 40.0 | 26.9-41.4 |
| leaf | cand | 53.8 | 39.8 | 56.4 | 53.8 | 39.8-56.4 |
| core | base | 1,202.9 | 827.4 | 641.8 | 827.4 | 641.8-1,202.9 |
| core | cand | 833.9 | 772.1 | 516.4 | 772.1 | 516.4-833.9 |

Crates compiled per build: cold 1053 on both refs, leaf 1 on both, core 58 on both.

### target/ size
| ref | after cold (GiB, run 1/2/3) | after edits (GiB, run 1/2/3) |
|---|---|---|
| base | 32.1 / 32.6 / 32.5 | 32.7 / 32.7 / 32.6 |
| cand | 46.8 / 46.0 / 46.8 | 58.7 / 58.6 / 58.7 |

### Host load and contention
| case | ref | load1 at start, run 1/2/3 | contended |
|---|---|---|---|
| cold | base | 23.2 / 5.8 / 7.0 | 3/3 |
| cold | cand | 27.0 / 31.8 / 26.6 | 3/3 |
| leaf | base | 12.1 / 10.5 / 7.5 | 3/3 |
| leaf | cand | 12.7 / 7.9 / 10.4 | 3/3 |
| core | base | 12.0 / 9.5 / 5.8 | 3/3 |
| core | cand | 9.9 / 6.1 / 8.0 | 3/3 |

Every timed build is flagged `contended`, because the load1 reading taken before the build was above 4 in all cases. The contention came from desktop and background processes (WindowServer, Spotlight `mds_stores`, Sophos and similar). The top CPU consumers were sampled at the start of five of the six ref-runs and stored in the `host_top` rows of `results.jsonl`. Base run 1 has no sample, because the first driver did not record one.

Wait policy: the first two base cold and leaf builds (run 1) waited 600 s under the initial threshold of load1 4. Main then changed the rule to wait only above load1 40. Under that rule, only cand run 2 cold waited, for 30 s. The policy change is visible in `results.jsonl` as `waited_s`.

## Interpretation
- **Cold build:** base median 1,420 s, cand median 1,629 s. Ranges overlap heavily (base 1,172-1,876, cand 1,565-1,807). A cold build with incremental on writes incremental state, so cand is not expected to be faster here. The measurement is within noise.
- **Leaf edit:** base median 40.0 s, cand median 53.8 s. Both recompile one crate. The incremental build is not faster here. The ranges touch at about 40 s, but the cand median is higher.
- **Core edit:** base median 827 s, cand median 772 s. Ranges overlap (base 642-1,203, cand 516-834). The median difference is about 7%. This is the case the branch targets, and it is not distinguishable from the run-to-run spread with three runs.
- **Disk:** incremental state added about 15 GiB after the cold build (base about 32.5 GiB, cand about 46.5 GiB) and about 27 GiB after the core edit (base about 32.6 GiB, cand about 58.7 GiB).

## Recommendation
Keep `omp2` as it is. Do not merge `perf/incremental-dev`.
1. On this host, the measured difference is within the run-to-run spread for the core-edit case, which is the case the branch is for. For cold and leaf builds, cand is not faster.
2. Enabling incremental roughly doubles `target/` after edits (about 58.7 GiB against 32.6 GiB) on a disk already under pressure.
3. The branch trades sccache hits for incremental reuse. This benchmark did not use sccache, so it does not weigh that trade-off. It would matter for any local build that sets `RUSTC_WRAPPER=sccache`. CI sets `CARGO_INCREMENTAL=0` explicitly, so the profile value does not reach CI builds that set it.

What would change the decision: a quiet host (load1 below 4), at least 5 runs per case, and a second measurement with `RUSTC_WRAPPER=sccache`.

## Failures and process notes
- No timed build exited non-zero. There were no aborted runs.
- The first driver process stopped silently at about 04:46, roughly an hour after it started, with no traceback. Its completed rows were kept. The driver was then restarted in resume mode. It skipped completed rows and redid the base run 1 resync and core build.
- When I checked after the stop, the first driver had already exited. I removed its stale lock directory and restored both worktrees with `git checkout` before starting the new driver.

## Raw data
`docs/research/incremental-profile-bench.results.jsonl`. One line per build, with `ref`, `sha`, `run`, `case`, `seconds`, `exit`, `crates_compiled`, `load1`, `target_kb`, `contended`, `waited_s` and `env_vars_set_in_build_shell`. The `host_top` rows hold the top CPU consumers per run. The `run_done` rows record free disk after each run.
