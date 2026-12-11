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
1. `--features local-all` does not build on Linux (`objc2` is Apple-only). The heavy features are therefore not timed. Fix the gating, or redefine the set? **Answered 2026-12-10: redefined (section 6).**
2. Fund a follow-up run for a Linux-buildable heavy set (`local-stt,local-tts,local-embedding`, without `local-applefm`)?

The measured numbers do not argue against keep-opt-in (section 5).

## 5. Measured timings and binary size (2026-12-10, Linux remote runner)

> **Partly superseded (2026-12-10, section 6).** The `local-all` row below measured the old set (`local-applefm`, `local-stt`, `local-tts`, `local-embedding`), which is no longer `local-all`. `local-all` is now `local-embedding`; section 6 has its timing. The `commit=` line printed the base commit and cargo's timing HTML was not kept; both are fixed (section 6). The default and `--no-default-features` rows stand.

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

## 6. Re-run after the local-all redefinition (2026-12-10)

Owner decisions (2026-12-10): (a) `local-all` is redefined to the features that build on Linux; (b) the recipe is fixed; (c) it is re-run and recorded. Only `local-applefm` is excluded from measurement, because it is Apple-only.

**What changed.** `local-all` is now `["local-embedding"]` in `crates/app/Cargo.toml` and `crates/driver/Cargo.toml`. `local-applefm` stays opt-in and out of `local-all`. Why `local-stt` and `local-tts` are out: both pull `candle-core`, `candle-nn` and `candle-transformers` from the workspace with `features = ["metal"]` (root `Cargo.toml` lines 43–45). That reaches `candle-metal-kernels` and then `objc2` on Linux, and `objc2` 0.6.5 is a `compile_error!` off Apple. Read-only check: `cargo tree --locked --offline --target x86_64-unknown-linux-gnu -p omp-app --features local-stt -i objc2@0.6.5` shows the path; `--features local-all` and `--features local-embedding` show no `objc2` at all.

**Recipe fixes** (`scripts/measure-feature-builds.sh`, `justfile`, `scripts/remote-verify.sh`):
- The `MEASURE env` line prints `head=` (the measured branch head, sent by `remote-verify.sh` as `OMP_REMOTE_HEAD_COMMIT`) and `dirty=` (uncommitted paths). `runner_base=` is the runner checkout's own HEAD.
- Cargo's timing HTML: for each set that builds, the cold HTML is written into the run log as gzip+base64 lines (`MEASURE-TIMING-HTML`) and decodes back to a complete report. Failed sets keep only the summary lines (`MEASURE-TIMING`). The run log, not the runner, is the retention.
- Feature sets: default, no-default, local-embedding, local-stt, local-tts, local-all. `just measure-feature-builds [labels]` takes an optional subset.
- The package count runs after the cold build (`cargo tree --offline` needs the registry the build populates).

**Run.** Command: `OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial just remote measure-feature-builds` (one run, six sets, one cold build per set, one incremental edit per built set).
- Measured head: `597d5ab0d6` (branch `feat/adr0049-local-all-timings`: `c77ea1c14c` redefinition and recipe, `597d5ab0d6` count order). Runner base `2f12974cdc` (`origin/omp2`). `dirty=0`.
- Runner: BuildBuddy `flame-public/rbe-ubuntu24-04`, linux/amd64, nproc 11, `CARGO_BUILD_JOBS=4`, cargo `1.99.0-nightly (c79e8f894 2026-08-04)`, rustc `1.99.0-nightly (1a98b1e13 2026-08-07)`.
- Invocation: `fc364648-2f76-4bc2-a610-586152cfa704` (https://app.buildbuddy.io/invocation/fc364648-2f76-4bc2-a610-586152cfa704). Runner exit 1 after 1836 s, caused by the two expected objc2 failures; no infrastructure retry was needed.

| Feature set (`omp-app --bin omp`, dev) | Cold wall (s) | Cargo Finished | Binary (bytes) | Incr wall (s) | Distinct packages | Result |
|---|---|---|---|---|---|---|
| default | 396 | 6m 35s | 997,196,464 | 37 | 1383 | built |
| no-default (`--no-default-features`) | 390 | 6m 29s | 997,131,496 | 40 | 1312 | built |
| local-embedding | 395 | 6m 35s | 1,033,516,936 | 38 | 1434 | built |
| local-stt | 50 | n/a | n/a | n/a | 1463 | FAILED rc 101: `objc2` compile_error |
| local-tts | 52 | n/a | n/a | n/a | 1458 | FAILED rc 101: `objc2` compile_error |
| local-all (= local-embedding) | 393 | 6m 32s | 1,033,516,968 | 36 | 1434 | built |

Notes on the table:
- "Distinct packages" is `cargo tree --config 'resolver.feature-unification="selected"' --locked --offline -p omp-app <flags> -e normal,build --prefix none | sort -u | wc -l` on the Linux runner host. It is not comparable to section 2, which ran on the Darwin host.
- local-all and local-embedding are the same feature set. Their binaries differ by 32 bytes; that is unexplained build-to-build variation, not investigated.
- Single run per set: differences of a few seconds are not significant. Variation between runs was not measured.
- Retained HTML: default 54 lines, decodes to 1,137,738 bytes; no-default 54 lines, 1,137,845 bytes; local-embedding 56 lines, 1,192,947 bytes; local-all 56 lines, 1,195,026 bytes. Each decoded file contains `UNIT_DATA`.

**Other checks on the redefinition** (run on `c77ea1c14c`, the commit that changed the Cargo.toml files; the later commits `597d5ab0d6` and `d51864b240` change only scripts and docs):
- `just remote check-pkg omp-app`: exit 0, 210 s, invocation `846e9792-9a0d-416d-acbd-f741d2246162`.
- `just remote check-pkg omp-driver`: exit 0, 194 s, invocation `13921f47-5ace-4fa2-971c-b1df1f04f57a`.

**Does any measurement argue against D3.7?** No. Keep-opt-in is supported:
- Opting into `local-embedding` adds 36,320,472 bytes over default (+3.6%) and 51 distinct packages (1434 against 1383, same host). That is the cost opt-in avoids.
- Cold build wall time did not move: 395 s against 396 s for default, in one run. The measurement does not show a build-time cost for embedding; it shows a binary-size and package cost.
- `local-stt` and `local-tts` did not build on Linux before the candle `metal` change (see the owner question below). After it, `local-stt` and `local-tts` each pass on Linux separately; the two together were not run. They stay opt-in.
- Acceptance is not changed.

**Owner question: decided and done (2026-12-10, branch `chore/candle-metal-macos-only`).** Owner decision: yes, move candle's `metal` feature to macOS only. Done: the workspace entries for `candle-core`, `candle-nn` and `candle-transformers` keep their versions without `metal` (root `Cargo.toml`); `crates/ai/Cargo.toml` enables `metal` in its existing `cfg(target_os = "macos")` table. `Cargo.lock` is unchanged. Remote evidence on pushed commit `e5d153628f` (BuildBuddy invocation ids):
- Correction: `bb remote` splits `--env` values on commas, so every run below that passed `local-stt,local-tts` reached the runner as `local-stt` only. Those runs prove `local-stt` and the `metal` move. `local-tts` alone passed on the PR head (`remote-plain-test-features omp-ai local-tts`, 1322 passed, `kokoro_stft_roundtrip` PASS, `fb27ef48-faeb-4566-aa9c-06ed2472710d`). The combined set was not run. The `cargo tree` proofs are unaffected.
- Before, `origin/omp2` `ef3ba56e48`: `check-pkg-features omp-ai local-stt (passed as local-stt,local-tts)` exit 101, `objc2 only works on Apple platforms` (`a35b6b3c-1ff4-4af7-b238-a774674afd29`).
- After: a forced re-check of `omp-ai` (`local-stt` only, see the correction) compiled it (`Compiling omp-ai`, `Finished`, exit 0; `6460cc7b-4f32-44e2-bc68-d29e2a8b7d2e`). The committed recipe `check-pkg-features omp-ai` (`local-stt` only) also exited 0 (`256ad3b7-3844-4d50-a57d-c9477405eb6b`), but cargo found `omp-ai` fresh there, so it is not counted alone.
- Linux graph, read with `cargo tree` (no compile): `objc2@0.6.5` and `candle-metal-kernels` are absent for `omp-app` in the default, `local-stt,local-tts` and `local-all` sets (`59c644da-9339-4893-80c2-4555dccb9093`, `949b7c4f-a7ce-4b5c-836a-f17c8031a3f2`). The same query with `--target all` finds `objc2` through `candle-metal-kernels`, so the query can see it. candle-core, candle-nn and candle-transformers have no `metal` feature on Linux.
- macOS graph, `cargo tree --target aarch64-apple-darwin`: `metal` is on for candle-core, candle-nn and candle-transformers (`59c644da-9339-4893-80c2-4555dccb9093`).
- Guards: `check-pkg omp-ai` exit 0 (`927cd914-b190-4671-b027-f4caf7256979`); `lintx-ratchet` exit 0, `error-str-payload` 45 found against baseline 45 (`c95666d8-7d75-4be9-825e-1175bc4d02b8`); `check-minimal-caps` exit 0 (`a11d56ee-e967-4f0d-8541-f5dd764e71b9`).
- macOS compilation is verified by CI only. No local or remote macOS build was run.
`local-stt` and `local-tts` are still left out of `local-all`. Whether they join it is an owner call, not part of this change.

**Not measured.**
- `local-applefm`: Apple-only (`objc2` Apple path, no macOS runner).
- `local-stt` and `local-tts`: not timed (no timing, no incremental, no binary size). They build on Linux since the change in the owner question above.
- macOS hosts (no runner). Counts from section 2 (Darwin host) are not comparable with the Linux counts here.
- Run-to-run noise: one run per set.
