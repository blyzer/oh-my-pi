# Measurement: remote build caches and remote execution for the Rust workspace

This document asks what a remote cache can do for the Cargo workspace without changing the build
tool, and what changing to Bazel would add. It records one measurement per arm. It changes nothing
and recommends no configuration. Companion to [`sccache-mac-measurement.md`](sccache-mac-measurement.md),
which measured a local sccache disk cache on the self-hosted macOS runner.

| | |
|---|---|
| **Date** | 2026-12-02 |
| **Questions** | 1. Can BuildBuddy's cache serve Cargo? 2. What does Bazel with BuildBuddy's remote cache give? 3. What does BuildBuddy remote execution add? 4. What does the remote cache that `ci.yml` already configures (sccache on the GitHub Actions backend) give? |
| **Tooling** | Bazel 9.2.0 (bazelisk 1.26.0), `rules_rust` with `crate_universe`, pinned nightly `2026-08-08`; sccache 0.20.1 through `mozilla-actions/sccache-action@fc920bf0`; Cargo as the repository builds today |
| **Hosts** | BuildBuddy Linux x86_64 runners for Bazel and Cargo (the seeded snapshot); GitHub-hosted `ubuntu-24.04` (4 vCPU, 15 GB) for sccache |
| **Experiment commits** | `0f61c3f25d` (Bazel: remote cache and remote execution), `0e149120de` (sccache on GitHub Actions), `b2831bdf1b` (local-disk sccache trial). Their branches `exp/bazel-spike`, `exp/sccache-gha-trial` and `exp/cache-trial` were deleted after this measurement. |
| **Repetitions** | One per stage. Differences of a few seconds are not conclusions. |

## Method

**Arm 0, protocol probe.** From a developer laptop, `PUT` then `GET` of a small blob under `/ac/<hex>`,
a `/cas/<hex>` whose hash differs from its content, and an sccache-style `a/b/c/<hex>` path, with the
API key, against each BuildBuddy host. Nothing was stored: every `PUT` failed.

**Arm 1, Bazel with BuildBuddy's remote cache, local execution.** `BUILD.bazel` files for the 46
first-party crates in `omp-envd`'s closure are generated from `cargo metadata` by `scripts/gen-bazel.py`.
Third-party crates come from `crate_universe`. Targets: `omp-shell` (5 first-party and 309 third-party
crates, no embedded Python) and `omp-envd` (1158 crates, embedded CPython through `pyo3`). Cargo ran the
same edit on the same runner type for comparison: `cargo test -p omp-envd --no-run`.

**Arm 2, BuildBuddy remote execution.** `omp-shell` with `--remote_executor=grpcs://remote.buildbuddy.io`
and worker image `docker://gcr.io/flame-public/rbe-ubuntu24-04:2026-10-26.1`, 64 jobs. Each arm used its
own `--remote_instance_name`, so "cold" means a cache namespace nothing had written to. Every arm started
from `bazel clean --expunge`. The control built the same target with local execution (8 jobs) on the same
runner (Ubuntu 24.04, 11 CPUs). Stages: cold, then `bazel clean` and rebuild from the remote cache, then
two one-line edits to `crates/shell/src/lib.rs`. `omp-envd` was attempted last.

**Arm 3, sccache on the GitHub Actions backend, Cargo unchanged.** `cargo build -p omp-shell --locked`,
`RUSTC_WRAPPER=sccache`, `SCCACHE_GHA_ENABLED=true`, `CARGO_INCREMENTAL=0`.
- Phase one (run 46808882735): control without a wrapper, cold; then sccache with an empty remote cache;
  then `cargo clean` and sccache again on the same runner.
- Phase two (run 46811946915): a fresh runner, then a one-line edit in `omp-shell`, then the same kind of
  edit without a wrapper.

**What each arm used besides its remote cache.**
- Bazel arms (1 and 2): BuildBuddy's remote cache (action cache and CAS over gRPC) and, in arm 2, its
  workers. No sccache, no `--disk_cache`, no rustc incremental compilation. Bazel's own incrementality is
  per action: an edit re-runs the changed crate and its dependents (one compile action for `omp-shell`,
  three sandboxed actions for `omp-envd`).
- Cargo, the comparison in arm 1: the repository's defaults, `profile.dev` `incremental = false`, no
  sccache. The script did not set `CARGO_INCREMENTAL`; the runner's environment was not checked for it.
  Cargo also rebuilds per crate, so both sides recompile a whole crate after an edit.
- sccache arm (3): `CARGO_INCREMENTAL=0` set explicitly.
- **Cargo with `CARGO_INCREMENTAL=1` was not measured in this document.**

## Results

**Arm 0, protocol probe.**

| Host | `PUT /ac/<hex>` | `GET /ac/<hex>` | Other |
|---|---|---|---|
| `remote.buildbuddy.io` | 404 | 404 | `PUT` to `/cas/<hex>` and to an sccache-style path: 404. `GET` without a key: 404. |
| `app.buildbuddy.io` | 404 | 404 | |
| `cache.buildbuddy.io` | no connection | no connection | DNS resolves; the connection never completes. |
| `events.buildbuddy.io` | no connection | no connection | |

**Arm 1, Bazel with the remote cache, seconds.** Cargo on the same runner type in the last column.

| Target and stage | Bazel | Cargo |
|---|---|---|
| `omp-shell` cold, 1301 actions | 158 | |
| `omp-shell` after `bazel clean`, 906 remote cache hits | 4 | |
| `omp-shell` one-line edit, twice | 11, 9 | 9, 8 |
| `omp-envd` library, 3686 actions, 2718 remote hits | 139 (not cold) | |
| `omp-envd` unit-test binary | 148 | 383 (first build of that run; state of the target dir unknown) |
| `omp-envd` after `bazel clean`, 3707 actions, 2739 remote hits | 16 | |
| `omp-envd` one-line edit in `omp-shell-builtins`, twice | 170, 156 | 152, 176 |
| `omp-envd` unit tests | 10 s, 2 of them fail | not run |

**Arm 2, remote execution, `omp-shell`, seconds.**

| Stage | Time | Processes |
|---|---|---|
| L1 local execution, cold namespace (control) | 167 | 1301: 395 internal, 906 sandboxed locally. Critical path 130 s. |
| R1 remote execution, cold namespace | 158 | 1301: 395 internal, 906 remote. Critical path 155 s. |
| R2 after `bazel clean`, same namespace | 6 | 906 remote cache hits |
| R3 one-line edit | 8 | 1 remote action |
| R4 second edit | 9 | 1 remote action |
| `omp-envd`, cold namespace | failed after 249 s | 2718 remote actions ran, then `//crates/py:build_script` panicked: `PYO3_CONFIG_FILE (got None)` |

**Arm 3, sccache on the GitHub Actions backend, `omp-shell`, 252 crates compiled, 322 sccache compilations.**

| Stage | Seconds | Hits / misses | Write errors |
|---|---|---|---|
| A0 control, no wrapper, cold | 108 | | |
| B0 sccache, remote cache empty | 152 | 0 / 322 | 11 |
| B1 `cargo clean`, same runner | 33 | 311 / 11 (96.6%) | 0 |
| C0 fresh runner, run 46810408374 | 25 | 322 / 0 (100%) | 0 |
| C0 fresh runner, run 46811946915 | 44 | 290 / 32 (90.1%) | 0 |
| C1 one-line edit in `omp-shell`, sccache | 8 | 0 / 1 | 0 |
| C2 the same kind of edit, no wrapper | 6 | | |

**Existing CI, one sample.** The macOS `lint_macos` worker of run 46798123323, which sets
`SCCACHE_GHA_ENABLED`, printed 1314 compilations executed, 0 hits, 1314 misses, 30 write errors and 601
non-cacheable calls on the `ghac` backend. Of the five worker logs read (three `lint_macos`, two `rust`),
only this one printed statistics.

## Reading

**[M] Measured here.**
1. **BuildBuddy's cache cannot back sccache over HTTP.** No host accepted a `PUT` with the key, and a
   `GET` without it also returned 404. The Bazel remote cache worked over gRPC, which sccache does not speak. [I] sccache's
   key layout would not match the Bazel cache's digest paths in any case; this was not tested.
2. **With Bazel, a build is recovered from BuildBuddy's cache in 4 to 16 s** (`omp-shell` 4 s,
   `omp-envd` tests 16 s), after `bazel clean`. The cache was filled by the cold build just before
   (`omp-shell`) or by earlier runs of the same target (`omp-envd`).
3. **The edit loop is no faster than non-incremental Cargo.** `omp-shell`: 8 to 11 s on both. `omp-envd`:
   156 to 170 s against 152 to 176 s. The comparison favors Cargo: its workspace crates use Cranelift and
   Bazel's toolchain did not. Neither side used rustc incremental compilation, so this says nothing about
   Cargo with `CARGO_INCREMENTAL=1`.
4. **Remote execution did not shorten a cold `omp-shell` build:** 158 s against 167 s locally, within
   what one repetition can show. Its critical path was longer (155 s against 130 s). [I] Per-action
   latency (uploading inputs, queueing on a worker) lengthens a long dependency chain; not measured.
5. **`omp-envd` cannot run remotely as configured.** The `omp-py` build script reads the vendored CPython
   through `PYO3_CONFIG_FILE`, a path on the runner. The workers do not have it. Remote execution would
   need the 652 MB tree declared as action inputs.
6. **sccache on the GitHub Actions backend works with Cargo unchanged.** A fresh runner built `omp-shell`
   in 25 to 44 s against 108 s without it.
7. **Filling the cache costs more than not caching:** 152 s against 108 s, about +41%, with 11 writes
   failing. The 11 failed writes match the 11 misses of the next stage. [I] They are the same
   compilations; not checked.
8. **Two identical fresh-runner runs differed:** 100% and 90.1% hits, 25 s and 44 s. The cause is unknown.
9. **An edit with sccache cost 8 s against 6 s without it,** one crate, one repetition.
10. **The only CI sample with statistics shows no benefit:** 0 hits in 1314. It is one run and may be a
    cold cache; it was not diagnosed.

**Not concluded.**
11. **Whether PR runs read what `omp2` pushes wrote.** GitHub scopes its caches by ref; this was not tested.
12. **Why 32 compilations missed in the second fresh-runner run,** or why 11 writes failed in the first.
13. **The cold time of `omp-envd` under Bazel.** The measured runs reused a cache filled earlier.
14. **The two failing `omp-envd` tests under Bazel.** Both read packaged documentation
    (`tool_search`, `tool_url::docs`); a missing data dependency is likely and was not checked.
15. **Cargo with incremental compilation.** The local-disk sccache trial (`b2831bdf1b`) also ran Cargo with
    `CARGO_INCREMENTAL=1`. Its numbers were not retained and are not cited here, so this lever is not
    compared against Bazel or sccache.

## Corrections made while measuring

- A first remote-execution run was discarded. The runner snapshot restores a Bazel output base built under
  another cache namespace. The control stage then started warm (1291 action cache hits) and logged
  `Lost inputs no longer available remotely`, and the `omp-envd` stage failed with the same error. The
  edit stages also changed `omp-shell-builtins`, which `omp-shell` does not depend on, so they built
  nothing. The numbers above come from the rerun, which expunges the output base before each arm.
- The first sccache phase two had the same wrong edit target (0 crates compiled). It was rerun.

## What it took to build this workspace with Bazel

A generator wrote one `BUILD.bazel` per first-party crate from `cargo metadata`. Third-party crates came
from `crate_universe` (`all_crate_deps()` and `aliases()`). The workspace was pinned to `rules_rust` 0.71.3,
the nightly `2026-08-08` that `rust-toolchain.toml` pins, and `x86_64-unknown-linux-gnu` only. The
`.bazelrc` held four settings: `--incompatible_strict_action_env`, `CARGO_BAZEL_ISOLATED=0` with a long
fetch timeout, the nightly channel, and human-readable errors.

Five repository-specific fixes were needed before `omp-envd` built and its tests linked:

1. **Renamed dependencies.** `omp-ast` renames six `tree-sitter-*` crates. Hand-written labels failed;
   `all_crate_deps()` with `aliases()` resolves them.
2. **`protox` in `omp-ai`.** It is a dev-dependency and a build-dependency at once, and `crate_universe`
   leaves it out of the build-script dependencies. It was added by hand.
3. **`omp-py-link` finds `crates/py` by walking up from the consumer.** In the sandbox that tree was
   absent. `omp-tools`, `omp-app` and `omp-e2e` needed `Cargo.toml`, `link/**` and `scripts/**` of
   `crates/py` as data.
4. **Files read from outside the crate.** `fixtures/` and `docs/` for five crates (`omp-ai`,
   `omp-catalog`, `omp-tools`, `omp-envd`, `omp-py`), and `crates/tools/url-vocab.json`, which `omp-py`
   reads and a `glob` cannot reach across a package boundary.
5. **Linking the unit-test binary.** The crate features had to be passed to the `rust_test`, and the
   native libraries that `PYTHON.json` lists (bz2, ffi, ncurses, X11, openssl and others) had to go in one
   linker group after libpython. Without the group, each run removed one family of undefined symbols and
   exposed the next.

**[M]** The library built on the fifth remote run and the test binary linked on the sixth run of the test
stage; each earlier run failed on one of the items above.

**Not attempted:** macOS targets, the `omp` binary and `omp-app`, the e2e crates, any test other than
`omp-envd`'s unit tests, and the packaged-documentation data the two failing tests appear to need.

## What this does and does not settle

- **Start-up on a clean machine:** Bazel and sccache-on-GitHub both recover a build from a remote cache
  in seconds to tens of seconds. sccache needs no change of build tool.
- **Daily edit loop:** none of the arms beat Cargo's.
- **Remote execution:** no gain on the one target that could run; the embedded CPython blocks the
  workspace's largest targets.
- **Not settled:** how much of this appears in CI, since the configured cache showed no hits in the only
  sample; and the cold cost of the `omp-envd` closure under Bazel.

## Reproduction

- The scripts (`scripts/gen-bazel.py`, `trial-bazel.sh`, `trial-bazel2.sh`, `trial-bazel-rbe.sh`,
  `trial-sccache-gha.sh`, `trial-cache.sh`) and the generated `BUILD.bazel` files existed only on the
  deleted branches and are not in `omp2`. The commits named above may stay fetchable by SHA for a while;
  do not rely on it. The author kept a copy of the scripts outside the repository.
- The Bazel runs needed a BuildBuddy key in the Keychain service named by `OMP_REMOTE_KEYCHAIN_SERVICE`.
  The BuildBuddy invocation IDs were not captured.
- The sccache runs were triggered by pushes to the experiment branch; a commit message containing `phase2`
  selected phase two. Their logs are in the Actions tab: 46808882735, 46810408374, 46811946915.
