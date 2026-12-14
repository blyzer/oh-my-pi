# CI and build-size triage: five suggestions

Date: 2026-12-06. Inspected base: `omp2` `a8a081e99cdd004c43ad949101e8c0971d23e4c5`.
Owner instruction: triage five build-size and CI-time suggestions without building, then record the result in the repository.

Method. Every file was read with `git show origin/omp2:<path>`; the local checkout was 142 commits behind and was not used. Test-target counts come from `cargo metadata --format-version 1 --locked --offline` run on a `git archive` of `origin/omp2` outside the repository. CI numbers come from `gh run list`, `gh api .../jobs` and `gh run view --job <id> --log` (read-only) for 3 to 5 December 2026: 150 `ci.yml` runs (job data for 60) and 100 `macos-verification.yml` runs. No build was run for the triage.

## Result

| # | Suggestion | Verdict |
|---|---|---|
| 1 | Lower debug info | Drop: already in place and not overridden |
| 2 | Merge integration tests into fewer binaries | Keep to measure. Measure later; it needs a build |
| 3 | Cache only third-party dependencies, save only from omp2 | Drop: already in place; not the bottleneck |
| 4 | Split build or tests across matrix jobs | Drop: tests are too small a share; the build cannot be split |
| 5 | Free disk on hosted runners | Drop: no evidence of a disk failure or slowdown |

Ordered list to measure next: suggestion 2 only.

## What is in place

### Profiles (`Cargo.toml`, `.cargo/config.toml`)

| Profile | Setting | Where |
|---|---|---|
| `dev` | `debug=false`, `split-debuginfo="off"`, `incremental=false`, `codegen-units=256` | `Cargo.toml:472-479` |
| `dev` (config copy) | `debug=false`, `split-debuginfo="off"`, `codegen-backend="cranelift"` | `.cargo/config.toml:68-78` |
| `dev.package.*` | `opt-level=0`, `codegen-backend="llvm"` | `Cargo.toml:486-487`, `.cargo/config.toml:80-81` |
| `dev.package.blake3` | `opt-level=3` | `Cargo.toml:482-483` |
| `dev.package.{omp-ar, omp-con, omp-contract, omp-observability}`, `dev.build-override` | `codegen-backend="llvm"` | `.cargo/config.toml:84-101` |
| `dev.package.{objc2-*, pdf-inspector, mermaid-text, gix}` | `hint-mostly-unused=true` | `Cargo.toml:490-503` |
| `test` | `codegen-backend="llvm"`, the rest inherits `dev`; `test.package.sha2` has `opt-level=3` | `.cargo/config.toml:111-112`, `Cargo.toml:508-509` |
| `release` | `opt-level=2`, `debug=false`, `incremental=true`, thin LTO, `codegen-units=1`, `strip=true` | `Cargo.toml:511-518` |
| `release` (config copy) | `debug=false`, `split-debuginfo="off"` | `.cargo/config.toml:113-115` |
| `release-dev` | inherits `release`, `codegen-units=16` | `Cargo.toml:522-524` |
| `release-profiling` | `debug="line-tables-only"`, `split-debuginfo="unpacked"`, `strip="none"`; no CI job uses it | `Cargo.toml:529-533` |

Other build configuration. `.cargo/config.toml:28-35` sets the macOS rustflags (`ld64.lld` as linker, `-Z threads=8`). `[unstable]` sets `embed-metadata=false`, `profile-hint-mostly-unused`, `codegen-backend`, `checksum-freshness` and `feature-unification`; `[resolver]` unifies features at workspace level. `rust-toolchain.toml` pins `nightly-2026-08-08`. The nextest profiles (`.config/nextest.toml`) set `fail-fast=false`, `retries=0` and a 60 s x 4 slow timeout, with longer limits for `omp-e2e`; they do not touch debug info.

CI environment. `RUSTC_WRAPPER=sccache`, `CARGO_INCREMENTAL=0` and `SCCACHE_GHA_ENABLED=true` are set in `ci.yml:438-440` (`rust`), `ci.yml:485-487` (`lint_macos`) and `macos-verification.yml:34-36`. The self-hosted path blanks the wrapper (`macos-native-objective/action.yml:30`, `macos_worker_state.py:199-201`). `package-macos.yml` enables sccache only when a BuildBuddy key is present (lines 93-96) and sets `CARGO_BUILD_JOBS=4`. No workflow or script sets `CARGO_PROFILE_*`, `-g`, `-C debuginfo` or `RUSTFLAGS`; the only mention is `scripts/package_macos_evidence.py:73-75`, which records those names as evidence.

### Workflows that build or test Rust

Triggers (`ci.yml:3-15`): push to `main` and `omp2`, pull requests to `main` and `omp2`, `merge_group`, `workflow_dispatch`.

| Job (required check name) | Runner | Cargo commands |
|---|---|---|
| `rust` ("Rust workspace and acceptance proofs") | Same-repo PR, push or merge_group on omp2: hosted `ubuntu-24.04` as a controller (timeout 330). Otherwise hosted `macos-15` directly (timeout 120) (`ci.yml:431-432`) | The controller dispatches `macos-verification.yml` on the protected tag `ci-macos-worker-source-bound-v9`, which runs `scripts/ci-macos-objective.sh rust`: `nextest --profile ci -p omp-exec-ssh --run-ignored all`; `nextest --profile ci --workspace --no-run --locked`; `nextest --profile ci --workspace --exclude omp-e2e`; `cargo test --doc --workspace --exclude omp-e2e`; e2e proof groups P1-P6, P7, P9/P12 and P8 |
| `lint_macos` ("Lint workspace (macOS)") | Same controller pattern | `cargo clippy --workspace --all-targets --locked` |
| `lint_linux` ("Lint workspace (Linux)") | Hosted `ubuntu-24.04`, 70 min | `cargo clippy --workspace --all-targets --locked --keep-going`, then `just check-minimal-caps` |
| `p9_p10_linux` ("Acceptance proofs P9-P14 and tool sources (Linux)") | Hosted `ubuntu-24.04`, 60 min | `nextest --profile ci -p omp-e2e --locked` with 11 named `--test` binaries (`ci.yml:705-716`), plus `--test tool_sources` |
| `p7_linux` ("Terminal proof P7 (Linux PTY)") | Hosted `ubuntu-24.04`, 45 min | `nextest ... -p omp-e2e --test p7_tui --test p7_tsp` |
| `remote_linux` ("Remote Linux verification (BuildBuddy)") | Hosted `ubuntu-24.04` or `vars.CI_LINUX_RUNNER`; compute is remote | `scripts/remote-verify.sh remote-heavy` (recipe not read) |
| `lintx_ratchet`, `runtime_spec`, `format` | Hosted `ubuntu-24.04` (the first two can be remapped by variables) | `cargo test/run` on `tools/lintx`; `cargo -Zscript`; `cargo fmt --check` |

`macos-verification.yml` runs on `macos-15` for the hosted pool and on `["self-hosted","macOS","ARM64"]` for the self-hosted pool. The controller (`scripts/macos_fallback_controller.py`) always starts hosted and falls back to self-hosted after a 300 s queue wait or a hosted failure (lines 20-23, 248-300).

### Caches

| Cache | Key and restore | Save rule |
|---|---|---|
| `lint_linux` Cargo (`ci.yml:563-575`, `609-621`) | `~/.cargo/{registry/index,registry/cache,git/db}` plus the whole `target`. Key is the hash of `Cargo.lock`, `Cargo.toml`, `crates/*/Cargo.toml` and `rust-toolchain.toml`, plus `github.sha`, with prefix restore keys | `cache/save` only when the event is a push and there was no exact hit. The key ends in the sha, so a push always saves. Pushes only come from `main` and `omp2` |
| `p9_p10_linux` Cargo (`ci.yml:680-737`) | Same shape, key prefix `cargo-e2e-linux-`; on push it also builds the P7 binaries so the entry seeds `p7_linux` | Push only. `p7_linux` (`ci.yml:792-804`) is restore-only |
| Linux embedded Python | `python-<os>-<arch>-<hash of the py scripts>`; `lint_linux` is the only writer | Single writer |
| `source-mtimes` action | Ages the checkout against the cached commit so build scripts do not rerun | Linux only |
| Hosted macOS | `macos-build-state`: `cargo-registry-<os>-<arch>-<hash(Cargo.lock)>`, registry only; its comment says `target/` is intentionally not cached (lines 85-100). `macos-hosted-cache`: `guarded-cargo-v1-...-<hash(Cargo.lock)>` plus guarded Python (lines 19-28) | `actions/cache` default (save on miss) |
| Hosted macOS compiles | sccache with the GHA backend. `profile.dev incremental=false` exists so workspace crates are cacheable (`Cargo.toml:475-479`) | Every worker run |
| Self-hosted macOS | `target-<sha256(rust-toolchain.toml, Cargo.lock)>` under `~/Library/Caches/omp-macos-worker/<runner>` (`macos_worker_state.py:214-226`); Python keyed on its scripts | Persistent on disk; evicts stale keys first (`macos_worker_state.py:221`), then refuses further cache growth when free disk is still under `CI_MIN_FREE_GB` (default 60; lines 222-223) |
| Compliance tools | `just`, `cargo-deny`, `cargo-about` keyed on their versions | n/a |

All 100 sampled worker runs were `workflow_dispatch` on tag `ci-macos-worker-source-bound-v8` (15) or `-v9` (85), so the macOS caches are scoped to that tag, not to `omp2`.

## Measured CI facts

Sources: the runs listed under Method. Single samples are labelled; medians are over the sampled runs.

- Linux job medians: `lint_linux` 6.1 min, `p9_p10_linux` 8.0, `p7_linux` 8.8, `runtime_spec` 2.3, `format` 1.6, `lintx_ratchet` 0.5; `remote_linux` 22.3 (remote compute). No Linux job failed in the 47 sampled runs where those jobs executed.
- macOS worker runs, successful jobs:

| Objective and pool | n | Median | Range |
|---|---|---|---|
| `rust`, hosted | 6 | 80.4 min | 48.2 to 98.1 |
| `rust`, self-hosted | 9 | 35.2 min | 30.6 to 59.8 |
| `lint_macos`, hosted | 7 | 15.3 min | 12.0 to 30.1 |
| `lint_macos`, self-hosted | 9 | 4.3 min | 3.8 to 6.9 |

  44 hosted jobs were cancelled by the controller. 18 self-hosted failures were admission refusals at about 0.3 min.
- The 6 successful hosted `rust` jobs, one sample each. Setup is under 45 s per step; nearly all time is in "Run native objective".

| Run | sccache hits | `--no-run` build | nextest run |
|---|---|---|---|
| 47428152270 | 0% | 76m09s | 508 s |
| 47437539536 | 99% | 34m00s | 396 s |
| 47448767095 | 22% | 71m57s | 425 s |
| 47456477990 | 100% | 56m32s | 473 s |
| 47567717430 | 21% | 66m55s | 449 s |
| 47584640526 | 100% | 53m55s | 477 s |

  In the last run the 70.8-minute job split into the 54-minute build, nextest at 477 s over 13037 tests in 301 binaries, and e2e groups of 10 s, 121 s, 60 s and 5 s. The build is about 75% of the job; test execution is about 12 to 14 min. Even at about 100% sccache hits the build takes 54 to 57 min (the 99% run took 34), so a large share is work sccache cannot skip: linking, build scripts and cache retrieval. Hit rates across 17 sampled hosted jobs ran from 0% to 100%; six were below 25% and the cause was not determined.
- Hosted `lint_macos` clippy: 10 to 14 min at 99 to 100% hits, 23 to 28 min at 1 to 24%.
- Local `just test` (`docs/research/build-baseline.md`): cold 1277 s, of which the nextest build was 14m29s; warm no-op build about 9 s; target dir 22.8 GB after `just test`.
- Link share of the test-build tail: `docs/research/ci-test-acceleration.md:123-127, 156, 830` says Cargo logs neither link nor codegen phases and the split needs `--timings`. No `--timings` data for the test profile exists in the repository; `build-baseline.md` has timings only for the `omp` binary build.

## Test targets per crate

63 workspace members, 329 nextest binaries: 259 integration `[[test]]` targets plus 70 lib and bin unit harnesses; no benches. Only 3 of the 259 use the single-binary layout (`tests/<dir>/main.rs`); 256 are flat `tests/*.rs` files. 135 of the 329 binaries link `omp-py` or `omp-py-link` transitively (static CPython): omp-driver 30, omp-e2e 28, omp-envd 25, omp-py 25, omp-app 15, omp-chat 7, omp-tools 2, omp-roster-probe 2, omp-py-link 1. The top 5 crates hold 127 of the 259 integration targets (49%); the top 8 hold 167.

| Crate | Integration tests | Unit harnesses |
|---|---|---|
| omp-driver | 29 | 1 |
| omp-e2e | 27 | 1 |
| omp-agent | 25 | 1 |
| omp-envd | 24 | 1 |
| omp-py | 22 | 3 |
| omp-ar | 16 | 1 |
| omp-app | 12 | 3 |
| omp-edit | 12 | 1 |
| omp-core, omp-proto, omp-session | 8 each | 1 each |
| omp-sandbox | 7 | 1 |
| omp-ai, omp-chat, omp-journal | 6 each | 1 each |
| omp-shell-builtins | 5 | 2 |
| omp-con | 5 | 1 |
| omp-catalog, omp-env | 3 each | 1 each |
| omp-kb | 2 | 2 |
| omp-ci-delegated, omp-ext, omp-forge-delegated, omp-tool, omp-tui, omp-walker | 2 each | 1 each |
| 13 crates with one test each (omp-ci, omp-contract, omp-dom, omp-evalgate, omp-exec-reapi, omp-exec-ssh, omp-forge, omp-macros, omp-minimizer, omp-observability, omp-roster-probe, omp-secrets, omp-tools) | 1 each | 1 each |
| 24 crates | 0 | 1 each (omp-memory has 2) |

## Suggestion table

| # | Suggestion | Evidence | Already in place? | Would it help? | Verdict and reason |
|---|---|---|---|---|---|
| 1 | Lower debug info | `debug=false` and `split-debuginfo="off"` at `Cargo.toml:472-474`, mirrored at `.cargo/config.toml:68-70` (config outranks manifest). `test` inherits `dev`. No `CARGO_PROFILE_*`, `-g`, `-C debuginfo` or `RUSTFLAGS` override in any workflow or script. nextest profiles do not touch it | Yes, fully. The only debug-info profile is the manual `release-profiling` | No: nothing is left to lower | Drop. Already done and not overridden in CI. A user-global `~/.cargo/config.toml` on a host was not checked |
| 2 | Merge integration tests into fewer binaries | 329 binaries, 256 of them flat test files; the top 5 crates hold 49%; 135 binaries link static CPython; hosted `--no-run` takes 54 to 57 min at about 100% sccache hits against 76 min at 0%; the link share is not measured | No: 3 of 259 targets are consolidated | Plausibly: the non-cacheable remainder is large and link-heavy, and test execution is only about 12 to 14 min | Keep to measure. Needs a build (`nextest --no-run --timings`) to split link time from codegen; without one the link share cannot be determined |
| 3 | Cache only third-party deps, keyed on `Cargo.lock` and toolchain, saved only from omp2 | Linux (`ci.yml:563-575, 609-621, 680-737`) already saves only on push to `main` or `omp2` but caches the whole `target`. Hosted macOS: registry cache keyed on `Cargo.lock` (`macos-build-state:85-100`, `macos-hosted-cache:19-28`) plus sccache for compiles. Self-hosted: persistent target keyed on toolchain and lock (`macos_worker_state.py:218-225`) | Mostly: push-only save on Linux, sccache on macOS, registry keyed on `Cargo.lock` | Not on macOS (the build stays 54 to 57 min at about 100% hits). On Linux, dropping workspace artifacts would lose reuse in 6 to 9 min jobs | Drop. Already in place and the remaining time is not caching. Side note: macOS caches are written by every admitted candidate under the worker tag, not only by omp2. Stale self-hosted keys are evicted, keeping 2. |
| 4 | Split build or tests across matrix jobs | Hosted `rust`: build about 75%, tests about 12 to 14 min. Linux jobs are compile-bound (6 to 9 min). Sharding needs a full 54-min build per shard or an archive of about 300 binaries (135 CPython-static). `docs/research/ci-test-acceleration.md:368-376` reaches the same conclusion | Partly: `lint_macos` is already separate from `rust`, and the Linux e2e jobs are split | No: tests are too small a share, and the build cannot be split across jobs without an archive | Drop. It would not shorten the critical path |
| 5 | Free disk on hosted runners | Hosted jobs that build the full workspace: `macos-15` `rust` (329 binaries) and `lint_macos`, plus `lint_linux` clippy; `remote_linux` builds remotely. No "No space left", `ENOSPC` or disk annotation in 62 hosted jobs' annotations or in the 4 hosted failure logs (those end in an opaque guard `PermissionError`). No Linux failures in the sample. The controller comment at `macos_fallback_controller.py:248-253` speculates about disk; it is a comment, not evidence | No: only the self-hosted path has a disk guard (60 GB) | No evidence of failure or slowdown from disk. Hosted macOS prints no `df`, so absence of evidence is not proof | Drop. Reopen only if a hosted run shows a disk failure |

## Required checks a kept suggestion would touch

Only suggestion 2 remains. The in-repo ruleset (`.github/rulesets/omp2-protected.json`) lists 11 required contexts; the live ruleset was not queried.

- Always: "Rust workspace and acceptance proofs", "Lint workspace (Linux)" and "Lint workspace (macOS)". The clippy `--all-targets` jobs compile the same targets, so check-unit counts change.
- Only if `omp-e2e` targets are merged: "Terminal proof P7 (Linux PTY)" and "Acceptance proofs P9-P14 and tool sources (Linux)", because they select binaries by name (`ci.yml:705-719, 724, 815`; `ci-macos-objective.sh:65-85`); and "Rust format", whose check that every e2e proof is run by CI is at `ci.yml:129` (that script was not read).
- Unverified: "Remote Linux verification (BuildBuddy)" runs `just remote-heavy`, which was not read.
- Unaffected: License policy, Runtime symbol contracts, Error-formatting ratchet, Protobuf format and lint, and the rest of "Rust format".

## Suggestion 2: measure later, needs a build

Status: measure later. The measurement needs a build, and the local Mac is held by the incremental benchmark. The triage does not claim a gain.

What to measure when a build is possible: `cargo nextest run --no-run --timings` on a cold target for the omp-driver, omp-envd, omp-py and omp-app graph (those four hold 96 of the 259 integration targets and most CPython-linking binaries), to split link time from codegen; then the same command with the integration tests folded. Record target size (`du -sk`), cold seconds, and rebuild seconds after one small edit in `crates/core/src/lib.rs`, one sample each with the load average stated.

Candidate work already done, not part of the triage and not merged: branch `perf/merge-driver-integration-tests` (commit `fcb39e6550e087086b9c088e0875699355db3f6d`, no pull request) moves `crates/driver/tests/*.rs` and `support/` under `tests/it/`, the layout `omp-tools` already uses. Each of four moved files replaces `mod support;` with `use crate::support;` (each with one blank line, now placed below the imports). In `verification_native.rs` one `include_bytes!` path gains a `../`, and rustfmt reflows that two-line call to five lines. Net in moved files: +13 -10 across five files, plus the new 33-line `it/main.rs`. `rustfmt --check` exits 0 on the candidate tree. The candidate commit message says "only five lines"; that wording is wrong and was not amended because the branch is pushed. BuildBuddy evidence, one run each, on `a8a081e` before and the branch after:

| Check | Before | After |
|---|---|---|
| `cargo nextest list -p omp-driver` | 903 tests in 30 binaries (704 lib, 199 in 29 integration binaries) | 903 tests in 2 binaries (704 lib, 199 in `omp-driver::it`) |
| Test names | n/a | Identical after mapping `omp-driver::<file> <name>` to `omp-driver::it <file>::<name>`; 0 only-before, 0 only-after |
| `nextest run -p omp-driver` | 903 run, 903 passed, 0 failed, 0 skipped | 903 run, 903 passed, 0 failed, 0 skipped |
| `clippy -p omp-driver --all-targets` | 47 diagnostics in the test targets | 47 diagnostics, same set by file and message; exit 0 |

No local cold-build seconds, target size or rebuild seconds were measured for this branch, so no link-time gain is shown yet.

## Gaps

- Link versus codegen share of the test build: unmeasured (needs `--timings`).
- Why 6 of 17 sampled hosted jobs started with a low sccache hit rate: not determined.
- The 4 hosted failures end in a guard `PermissionError` whose cause is not in the logs.
- The `remote-heavy` recipe and the e2e-coverage check at `ci.yml:129` were not read.
- Hosted macOS runs print no disk telemetry.


## Measured (suggestion 2: merge integration tests into fewer binaries)

Measured on BuildBuddy with `just remote measure-test-build` (recipe in the justfile, measurement only; script `scripts/measure-test-build.sh`, per-link timer `scripts/measure-linker.sh`, summariser `scripts/measure-summarize.py`). Not measured on the Mac.

**Method.** Cold `cargo nextest run --no-run --timings --locked` of omp-driver, omp-envd, omp-py and omp-app on a fresh target dir (removed before each build). The nextest build was used (the help check found `--timings`). Every link goes through the linker shim, which times `cc` per output; cargo `--timings` alone cannot separate link from codegen. Binary counts and sizes come from `cargo nextest list`. Tests: `cargo nextest run -p omp-driver --no-fail-fast` on the same runner. Doctests were not run.

**Commits and runs.**
- Baseline: `49110c697f` (the triage report plus the measurement tooling). Invocations `92879923-35ea-4f91-8505-e5af8e7dd58b` (run 1) and `8dfa199e-48c8-4296-8b5b-5ff6f3a4389b` (run 2).
- After: `2200460143` (baseline plus the omp-driver conversion only). Invocations `53cc7812-1835-4a3e-981c-eb6f82832b83` (run 1) and `07e0270f-9dcd-407e-84e6-5f44ba3dc7dd` (run 2).
- All four exited 0. Each log shows the runner fetched the exact commit listed.

**Cache condition.** Target cold: each run deleted a 27.7 GB `omp-target` left by earlier runs on the runner (`prior_omp_target_kb` in the log), so the build started with no `target` artifacts. Warm: cargo registry (1.55 GB, identical in every run), rustup toolchain, just, nextest 0.9.146, uv and the embedded Python fetch all hit. The runner reported `Syncing existing repo`. The logs do not show whether the VM came from a snapshot.

**Prototype crate: omp-driver.** It has the most flat test files of the four (29; envd 24, py 22, app 11 plus one directory). The 29 files moved into `tests/it/` as modules of one binary, with `support/` declared once and `include_bytes!` adjusted for the new depth. Only the layout changed.

| Quantity (4 packages, cold build) | Baseline run 1 / 2 | After run 1 / 2 |
|---|---|---|
| Cold wall (s) | 567 / 570 | 489 / 485 |
| Test binaries, 4 packages | 93 | 65 |
| Test binaries, omp-driver | 30 | 2 (lib + `it`) |
| Test-binary size, 4 packages (MB) | 15,705 / 15,705 | 10,072 / 10,072 |
| Test-binary size, omp-driver (MB) | 7,018 / 7,018 | 1,385 / 1,385 |
| Summed link time, all test binaries (s) | 276 / 277 | 163 / 161 |
| Summed link time, omp-driver (s) | 110 / 114 | 8 / 8 |
| Summed rustc unit time, all units (s) | 2,069 / 2,085 | 1,865 / 1,765 |
| Summed unit time, omp-driver (s) | 248 / 256 | 116 / 107 |
| omp-driver tests run / passed | 903 / 903 | 903 / 903 |
| omp-driver test-name set (sha256 prefix) | d9d4fa49… | d9d4fa49… |

`Summed` values add across parallel jobs; they are not wall seconds. Sizes are the sum of nextest-listed binary sizes.

**Verdict.** Worth doing for the flat-file crates, on this evidence.
- Measured for omp-driver: 28 fewer test binaries; test-binary bytes down 80 %; link time down 96 % (110 s to 8 s summed); the 4-package cold wall down 82 s (14 %). Within a configuration the spread was 3–4 s, so the gap is well outside that spread. With two samples per side, though, this is a weak variance estimate.
- The 903 names are identical before and after; the prototype dropped no test.
- Estimate, not measured: converting envd, py and app the same way would cut roughly 140 s more summed link time. Scaling the driver ratio gives a wall saving on the order of 100 s (15–20 %) for these four packages. Treat that as an extrapolation.
- Not measured: the full workspace. The hosted 54–57 min figure in this report covers all 329 binaries, 135 of them linking CPython. Those were not built, so that figure is unchanged.
- Test execution time is one sample on each side (17.8 / 17.7 s before, 17.3 / 17.7 s after): no difference is visible.

**Not measured or verified.** Rebuild after an edit (dropped). Clippy with `-D warnings` (not run: `just remote clippy` runs without it; see Verification). `cargo test --doc` (not run; the conversion does not touch doctests). Other crates' conversions. The workspace test suite. Call sites: live references were updated (`docs/adr/TASKS.md` now cites `crates/driver/tests/it/...`). Historical records keep their original `--test <name>` commands (`docs/research/omp2-hybrid-verification/`, `docs/audits/`, ADR decision records); those commands no longer resolve. The binary is now `omp-driver::it`; the equivalent filter, `cargo nextest run -p omp-driver --test it <name>`, was not executed. `docs/design/acp-extension-profiles.md` cites `crates/driver/tests/delegated_profile_parity.rs`, which does not exist on `omp2` and predates this change.

**Verification of the final branch (commit `6bfb43ec73`, which adds call-site fixes and docs only over `2200460143`).**
- `just remote clippy` (workspace, `--all-targets`): exit 0, invocation `f0830322-bdf6-4973-9610-51afa05cefd9`. Baseline `just remote clippy` on `49110c697f`: exit 0, invocation `01273630-2133-4062-a6fc-44b23e0cb208`. Normalized warning multisets (message, file, with `tests/x.rs` and `tests/it/x.rs` treated as one file) are identical: 3,542 warning blocks each, 47 in driver tests, zero new and zero removed. The `unused import` and `unused variable` warnings in driver tests predate the fold.
- `just remote remote-plain-test omp-driver`: exit 0, invocation `49476b68-6462-4091-8bd8-69ac2c126c09`, `Summary [19.499s] 903 tests run: 903 passed, 0 skipped`, 0 FAIL lines. Each test is printed twice under `--status-level all`, so raw PASS lines total 1,806; the Summary is the count. `verification_policy` shows 11 tests under binary `omp-driver::it`.
- Local, no cargo: `rustfmt --check` on `crates/driver/tests/it/main.rs` passes; `scripts/check-adr-bookkeeping.py` reports nothing; `scripts/check-adr-seals.py` exits 0 with statuses identical to the `omp2`-based worktree (0021 STALE, 0035 LIVE, 0045 STALE, 0055 UNKNOWN, 0057 STALE); `scripts/check-editing-discipline.py` passes.
- Still not run: `cargo test --doc -p omp-driver`, and the filter form `cargo nextest run -p omp-driver --test it <name>`.
