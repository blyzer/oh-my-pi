# ADR 0049 D3.7: `local` default, correction and feature-cost check (2026-12-10)

Base: `origin/omp2` `2334050704`. Branch `docs/adr0049-d37-local-default`. Host: Darwin arm64 (host resolution, `aarch64-apple-darwin`). Raw outputs are kept outside the repo in `/tmp/adr0049/`. No build or test was run; only read-only `cargo tree --locked --offline`.

## 1. The claim checked

ADR 0049 line 29 said: "`candle` adds 29 crates through `omp-ai`, enabled by `app`'s `default = ["local"]`" (`crates/app/Cargo.toml`).

| Fact | Where | Result |
|---|---|---|
| omp-ai `local` is an empty marker | `crates/ai/Cargo.toml:18` | `local = []` |
| candle is pulled only by `local-stt` and `local-tts` | `crates/ai/Cargo.toml:23-35` | `dep:candle-core`, `dep:candle-nn`, `dep:candle-transformers` |
| app default includes `local` | `crates/app/Cargo.toml:25-35` | `default = ["local", "cap-ssh", ...]`; `local = ["omp-driver/local", "omp-ai/local"]` |
| `local` gates one module in omp-ai | `crates/ai/src/lib.rs:25` | `#[cfg(feature = "local")] pub mod local;` (also `crates/ai/tests/local_runtime.rs`) |
| candle absent from the default tree | `cargo tree --config 'resolver.feature-unification="selected"' --locked --offline -p omp-app -i candle-core -e normal,build` | `did not match any packages` |
| ADR commit already had this default | `git show f360e50b2f:crates/app/Cargo.toml`, `git show f360e50b2f:crates/ai/Cargo.toml` | app `default = ["local"]`; omp-ai `local = []` |

The 29 figure was not reproduced. No measurement or commit message in the repo records it, and `docs/adr/0045-envd-responsibility-boundaries.md` has no candle row (`grep -n candle` finds none). Lock-file walk (`/tmp/adr0049_lock.py`, lock-level, no target or feature filter): `candle-core`, `candle-nn`, `candle-transformers` reach 221 packages including roots; 47 are reachable only through them. That is a different measure, not 29.

## 2. What `local` enables in the default build

Package counts: `cargo tree --config 'resolver.feature-unification="selected"' --locked --offline -p omp-app [--no-default-features] [-F <feature>] -e normal,build --prefix none | sort -u | wc -l`

| Build | Distinct packages | Delta vs `--no-default-features` (1313) |
|---|---|---|
| `--no-default-features` | 1313 | 0 |
| `--no-default-features -F local` | 1313 (`comm` shows zero new packages) | 0 |
| `--no-default-features -F local-applefm` | 1313 | 0 |
| `--no-default-features -F local-embedding` | 1364 | +51 (includes fastembed) |
| `--no-default-features -F local-tts` | 1380 | +67 |
| `--no-default-features -F local-stt` | 1385 | +72 (includes candle, tokenizers) |
| default | 1352 | +39 |
| `-F local-all` | 1442 | +129 |

The default-vs-no-default delta of +39 is from `cap-*` features (`omp-ci`, `omp-forge`, `omp-desktop`, `omp-webview`, `xcap`, objc2 crates). `local` contributes none of it. `candle`, `fastembed` and `tokenizers` appear in `default` 0 times (`grep -c`), in `local-stt` 7 times.

Resolution is the host's (Darwin arm64). Phase 0 (ADR 0045) used a Linux target, so its counts do not compare directly.

## 3. Timings: measured in section 5

Phase 0 method (ADR 0045, "Build-weight baseline"): `cargo build --timings --bin omp --locked` cold and incremental, on a Linux x86_64 host.

Remote mechanism present: `just remote <recipe>` → `scripts/remote-verify.sh` → BuildBuddy runner (`scripts/remote-verify-runner.sh`, Linux x86_64 only; `docs/audits/remote-verification-trial.md` line 62 says macOS is unavailable on the free tier).

Why no timings existed at the decision (this PR adds `just remote measure-feature-builds`; results in section 5):
- No recipe runs `cargo build --timings --bin omp` per feature set. `build`/`build-release` (`justfile:339-374`) take no feature arguments.
- `measure-test-build` (`justfile:676`, `scripts/measure-test-build.sh`) runs `nextest --no-run --timings` on named packages. It does not build the `omp` binary, record binary size, or take feature flags.
- No macOS runner. Cold builds are about 250-290 s on 4 vCPU (Phase 0), so an improvised paid remote build was not run.

## 4. Conclusion

The package counts show the default `local` adds nothing; heavy features cost 51-72 packages each and are already opt-in. Owner decision (2026-12-10): ACCEPT D3.7 as "keep heavy local features (`local-stt`, `local-tts`, `local-embedding`, `local-applefm`) opt-in". The decision rests on the package counts above. Timings were not measured when it was made; they are measured in section 5. If they argue against opt-in, that is an owner question and the acceptance is not changed here.

## Owner question left open

Answered 2026-12-10 (owner): D3.7 is accepted as "keep heavy local features opt-in". The recipe was added and run once (section 5). Two questions remain for the owner:
1. `--features local-all` does not build on Linux (`objc2` is Apple-only). The heavy features are therefore not timed. Fix the gating, or redefine the set?
2. Fund a follow-up run for a Linux-buildable heavy set (`local-stt,local-tts,local-embedding`, without `local-applefm`)?

The measured numbers do not argue against keep-opt-in (section 5).

## 5. Measured timings and binary size (2026-12-10, Linux remote runner)

Command: `OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial just remote measure-feature-builds` (Keychain service `buildbuddy-omp2-trial`, the repo's documented override). Job `just-remote-28`; BuildBuddy invocation `09767040-ce3e-4c29-a4a6-e180b8cb9212`; host log kept outside the repo, not committed.

Recipe: commit `fdc68ab1eb` on `feat/adr0049-d37-accept-timings` (`scripts/measure-feature-builds.sh`). Tree measured: runner checkout `origin/omp2` `b76123b818` plus this branch's diff, applied by `bb remote` as one patch (`git apply`, 7 files, all clean).

Runner: BuildBuddy `flame-public/rbe-ubuntu24-04`, linux/amd64, `nproc` 11, `CARGO_BUILD_JOBS=4`, rustc `1.99.0-nightly (1a98b1e13 2026-08-07)`, cargo `1.99.0-nightly (c79e8f894 2026-08-04)`. Each command: `cargo build --timings --locked -p omp-app --bin omp` (dev profile).

Cold = fresh `CARGO_TARGET_DIR` per feature set (no compiled artifacts reused; the runner's crate registry was warm). Incremental = one appended line in `crates/app/src/lib.rs`, restored afterwards, rebuilt in the same target dir.

| Feature set | Cold wall (s) | cargo `Finished` (cold) | `omp` binary (bytes) | Incremental wall (s) |
|---|---|---|---|---|
| default | 398 | 6m 37s | 997,186,344 | 37 (cargo 36.95 s) |
| `--no-default-features` | 384 | 6m 23s | 997,113,192 | 40 (cargo 39.91 s) |
| `--features local-all` | FAILED after 50 s (rc 101) | n/a | n/a | not run |

`local-all` failure: `error: \`objc2\` only works on Apple platforms` (`objc2` 0.6.5, `compile_error!`). The dependency path from `local-all` to `objc2` was not isolated (`cargo tree -i objc2 -F local-all` on the runner would show it; not run). The app's own `objc2` dependency is in a macOS-only table (`crates/app/Cargo.toml:142`).

Difference default minus no-default: +14 s cold, +73,152 bytes (+0.007 %). Default adds the `cap-*` features as well as `local`; `local` alone adds 0 packages (section 2), so this delta is not a `local` measurement.

Limitations (stated, not fixed in this run):
- One run per set. No repeat, so no noise estimate. Timing differences of seconds are not significant.
- The run log's `commit=` line prints the base (`b76123b`), not the branch head. The measured tree is base plus the branch diff, as above.
- The cargo timing HTML files were deleted with each per-set target dir and not retrieved; the path printed is on the runner. The recorded total is cargo's `Finished` line.
- Heavy features (`local-stt`, `local-tts`, `local-embedding`) were not built, so D3.7's question is not measured.
- macOS was not measured (no macOS runner; see `remote-verification-trial.md`).
- ADR 0045 Phase 0 measured a cold `omp` build at 282.2 s on a 4-vCPU host (same nightly date). This runner's default cold build is 398 s. Different hosts, so the figures are not compared.

Conclusion: the two measured sets do not argue against keep-opt-in. They also do not time the heavy features, which is what D3.7 concerns, so the acceptance stands. The `local-all` build failure is a separate finding for the owner (question 1 above).
