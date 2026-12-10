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

## 3. Timings: not measured

Phase 0 method (ADR 0045, "Build-weight baseline"): `cargo build --timings --bin omp --locked` cold and incremental, on a Linux x86_64 host.

Remote mechanism present: `just remote <recipe>` → `scripts/remote-verify.sh` → BuildBuddy runner (`scripts/remote-verify-runner.sh`, Linux x86_64 only; `docs/audits/remote-verification-trial.md` line 62 says macOS is unavailable on the free tier).

Why no timings were run:
- No recipe runs `cargo build --timings --bin omp` per feature set. `build`/`build-release` (`justfile:339-374`) take no feature arguments.
- `measure-test-build` (`justfile:676`, `scripts/measure-test-build.sh`) runs `nextest --no-run --timings` on named packages. It does not build the `omp` binary, record binary size, or take feature flags.
- No macOS runner. Cold builds are about 250-290 s on 4 vCPU (Phase 0), so an improvised paid remote build was not run.

## 4. Conclusion

The package counts show the default `local` adds nothing; heavy features cost 51-72 packages each and are already opt-in. Owner decision (2026-12-10): ACCEPT D3.7 as "keep heavy local features (`local-stt`, `local-tts`, `local-embedding`, `local-applefm`) opt-in". The decision rests on the package counts above. Timings were not measured when it was made; they are added by a remote recipe in the same PR (section 5 once run). If they argue against opt-in, that is an owner question and the acceptance is not changed here.

## Owner question left open

Answered 2026-12-10 (owner): D3.7 is accepted as "keep heavy local features opt-in", and a `just remote` recipe for per-feature `omp` timings and binary size is to be added and run once. No question is left open unless the measured timings argue against opt-in.
