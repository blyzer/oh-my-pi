# ComputeSDK Trial C1: BuildBuddy against ComputeSDK (2026-12-11)

The owner approved "ComputeSDK Trial C1" by name on 2026-12-11, under ADR 0070's second amendment of 2026-12-10. The owner also approved spend for the repeat runs. This note records the numbers that ADR 0070 item 6 asks for. It does not extend the exception and does not decide anything for P3 or P4.

## Workload and controls

- Commit `ce7e63c0c311ca026b98876729dfb2ebdbd239a5`.
- Workload: `cargo nextest run -p omp-tools --locked`, then `cargo test --doc -p omp-tools --locked`. These are the commands of the `test-pkg` recipe. The test run includes the embedded Python that `crates/py/scripts/fetch-python.sh` prepares.
- Matched on both sides:
  - 8 vCPU and 16 GB of memory;
  - `CARGO_BUILD_JOBS=4` (the remote runner's setting in `scripts/remote-verify-runner.sh`);
  - a cold `target` directory: both sides compiled 619 crates on every run.
- Not matched:
  - BuildBuddy's runner snapshot already has `just`, `nextest`, `uv` and the vendored Python cached;
  - the ComputeSDK sandbox installs all of them on every run.
  - The ComputeSDK end-to-end time therefore includes about 40 s of setup that the baseline does not pay.
- Repo content reached the sandbox by `git fetch --depth 1` of the public repository.
  - No credential, secret, CI token or E2B key was sent.
  - `COMPUTE_API_KEY` stayed on the Mac.

## Baseline first: BuildBuddy remote runner (`just remote-test-pkg omp-tools`)

| Run | Build (cargo `Finished`) | Remote command | Wall from the Mac | Tests | Invocation |
|---|---|---|---|---|---|
| 1 | 245 s | 257 s | 269 s | 858 passed | https://app.buildbuddy.io/invocation/ed104ae1-3a1c-496a-916e-294fd6481582 |
| 2 | 230 s | 245 s | 259 s | 858 passed | https://app.buildbuddy.io/invocation/87e120bf-f622-49d7-be83-9dfffca1ba06 |
| 3 | 219 s | 234 s | 250 s | 858 passed | https://app.buildbuddy.io/invocation/183216cb-89fd-4a69-ad22-3d85e1ba95d4 |
| Mean | 231 s | 245 s | 259 s | | |

## ComputeSDK, size `xlarge`, pinned to Modal (`only: ['modal']`)

Each sandbox reported 8 vCPU, 16000 MiB and uid 0.

| Run | Build (cargo `Finished`) | Build and test phase | Setup (apt, clone, toolchain, tools, Python) | Total, create to destroy |
|---|---|---|---|---|
| 3 | 119 s | 130.4 s | 42.9 s | 170.1 s |
| 4 | 115 s | 123.4 s | 28.3 s | 159.7 s |
| 5 | 113 s | 121.6 s | 28.5 s | 161.0 s |
| Mean | 116 s | 125.1 s | 33.2 s | 163.6 s |

- Every run passed 858 of 858 tests and the doctests.
- Each sandbox was destroyed in `finally`. `compute.instances.list()` returned 0 instances after each batch.

## Failed runs and router behavior

- Runs 1 and 2 were not pinned, and the router placed them on other providers:
  - run 1 ran as uid 1000 with 16174 MiB;
  - run 2 ran as uid 1001 with 16384 MiB, on Ubuntu noble.
- Both failed at `apt-get install zstd` for lack of root, before any build, and are excluded.
- Lesson: an unpinned `size` gives no consistent machine or permissions. A ComputeSDK CI job must pin a provider.

## Earlier single run (`omp-con`)

- An earlier one-run comparison on `omp-con` gave 136 s on BuildBuddy against 67.5 s on ComputeSDK.
- That run did not match build jobs: BuildBuddy used 4, the sandbox its default of 8. It is superseded by the matched runs above.

## Reading

- With machine class, build jobs, commit and crate count matched, the Modal sandbox built `omp-tools` in a mean of 116 s against BuildBuddy's 231 s, about 2.0 times faster.
- End to end, ComputeSDK took 164 s against 259 s, while also paying its own setup on every run.
- Three runs per side do not establish variance. The ranges do not overlap (113 to 119 s against 219 to 245 s).
- Before any extension past 2027-01-09, or before ComputeSDK is considered for P3 or P4, a new amendment is still required (item 6). This note is its evidence, not its approval.

## Not verified

- Cost per run: the billing page was not read.
- ComputeSDK's pricing, limits, data retention and terms.
- Why the first single run's `toolchain` phase stdout showed `cc` build-script lines; the matched runs logged that phase to a file instead.

## Deletion (ADR 0070 item 5)

- No sandboxes remain.
- The owner must confirm deletion of any account-side data by 2027-01-09. The exception closes only when that confirmation is recorded in the STATUS row.
