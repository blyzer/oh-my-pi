# MicroVM V0 spike: gate results (ADR 0070 D5 and D6)

Status: partial record. X0 and a host probe (H0) ran. X1 to X9 and the baselines are NOT RUN, with reasons below. No gate result ratifies a proposed number; the bounds stay proposals for the owner (ADR 0070 O9). No spend, no repo source left the machine, no third-party sandbox was used, and nothing was installed system-wide.

Date: 2026-12-10. Trigger: P (owner, Q2; ADR 0070 Amendment 2026-12-10). Companion note: `docs/research/e2b-microvm-vibemon-eval.md`.

Repo base: `origin/omp2` at `2f12974cdc`, worktree branch `docs/adr0070-v0-reopen-start`. Decisions are in commit `5199de5de5`.

Vibemon pin: `stencil-hq/vibemon` `main` = `748458de7633d6eb829ab774b2553e15db8bf90e` (committed 2026-11-29T00:41:10Z). `main` is identical to the pin. v0.4.1 is 20 commits behind it.

Host: this Mac, Envers-MacBook-Pro.local; macOS 27.2.1 (Darwin 27.2.0); arm64 (Apple silicon); 10 CPUs; 16 GiB; `kern.hv_support` = 1. There is no Linux/KVM host (owner decision Q8).

Raw logs: `/tmp/vibemon-v0/logs/` (outside the repo). The Vibemon shallow clone is `/tmp/vibemon-v0/src`; it is scratch and was not built. The H0 probe lives in `/tmp/vibemon-v0/h0`.

State when this record was written: `uptime` load 36.1 / 60.1 / 52.3 (log `uptime-step2.txt`), and a `Runner.Worker` for oh-my-pi's self-hosted runner was active (log `runner-busy-step2.txt`). D5 says the Mac must not be the CI Mac while CI runs, and heavy gates wait for the load to fall. Both conditions failed, so no build or 30-repeat gate was started.

## Summary

| Gate | Proposed bound (not ratified) | Host | Result | Section |
|---|---|---|---|---|
| X0 health | commit at most 90 days old; Linux/KVM suite reported as run | GitHub (read-only) | FAIL: age PASS (10 days); Linux/KVM suite NOT reported as run | X0 |
| H0 host probe (not an X gate) | none (HVF entitlement works for an entitled process) | this Mac | PASS | H0 |
| X1 conformance | 0 failures | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X2 start | at most 2.0 s | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X3 exec overhead | at most 250 ms | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X4 workspace in | at most 2 times B0c | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X5 cancel and kill | at most 5 s and 10 s | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X6 reattach | 0 lost or duplicated results | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X7 egress | 0 failures and 0 mismatches | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X8 inference path | 0 matches; route recorded | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| X9 density | 0 failures | Mac: NOT RUN; Linux: no host | NOT RUN | Build gate |
| B0r, B0c baselines (D5) | measured first on the same hosts | Mac: NOT RUN | NOT RUN | Staged |

## X0 health

Commands (read-only):

```
git clone --depth 1 https://github.com/stencil-hq/vibemon.git /tmp/vibemon-v0/src
git -C /tmp/vibemon-v0/src rev-parse HEAD            # 748458de7633d6eb829ab774b2553e15db8bf90e
gh api repos/stencil-hq/vibemon/commits/748458de7633d6eb829ab774b2553e15db8bf90e   # x0-commit.json
gh api repos/stencil-hq/vibemon/compare/748458de7633d6eb829ab774b2553e15db8bf90e...main                            # x0-compare-pin-main.json
gh api "repos/stencil-hq/vibemon/actions/workflows/integration.yml/runs?head_sha=748458de…&per_page=50"   # x0-integration-pin.json
gh api "repos/stencil-hq/vibemon/actions/workflows/ci.yml/runs?head_sha=748458de…&per_page=50"            # x0-ci-pin.json
gh api repos/stencil-hq/vibemon/actions/runs/46207586737/jobs                                             # x0-ci-pin-jobs.json
grep -n 'not yet run' /tmp/vibemon-v0/src/docs/src/reference/e2b-compat.md                               # x0-compat-grep.txt
```

Results:

- Age: committed 2026-11-29; 10 days old on 2026-12-10. Bound 90 days: PASS.
- Linux/KVM suite: the pin's compat page says "x86_64 image boot-smoked under QEMU only; Linux/KVM end-to-end not yet run" (`docs/src/reference/e2b-compat.md:23`). The KVM suite is `integration.yml` (`VMON_E2E=1 cargo test --tests -- --test-threads=1` on `vmon-large`). At the pin it has 11 runs: 10 cancelled (runs 290 to 302) and 1 queued (run 303). None succeeded. The one job read (run 302) started 2026-12-08T13:43Z, ended 24 hours later as cancelled, with no runner recorded; its logs were not read. The newest successful KVM integration run is on `8d90af41`, 2026-11-24, which is before the pin. Bound "Linux/KVM suite reported as run": FAIL.
- CI at the pin: run 46207586737 (push) was cancelled; its `Rust` job did not run. Its `macOS aarch64 HVF` job passed, but only build, codesign and `cargo test --no-run` (compile only, no test executed). Its `Windows x86_64 WHP` job passed.

X0 verdict: FAIL against the proposed bound. The second half of the bound is unmet at this pin. This is a statement about the bound and the evidence, not a judgment of the code.

## H0 host probe (not an X gate)

Purpose: check that an entitled process can create an HVF VM on this Mac, which any macOS run of Vibemon needs. Nothing from Vibemon ran.

Method (scratch dir `/tmp/vibemon-v0/h0`, no sudo, no kernel extension, no download): a 12-line C program calls `hv_vm_create(NULL)` and `hv_vm_destroy()`, built with the system clang and `-framework Hypervisor`. Two copies were tested: one signed ad hoc with no entitlements, one signed ad hoc with the pinned `hvf.entitlements` (`com.apple.security.hypervisor`, copied from `/tmp/vibemon-v0/src/hvf.entitlements`).

Results (log `h0-hvf-probe.log`):

- Ad hoc, no entitlement: `hv_vm_create` returned `0xfae94007`, not `HV_SUCCESS`.
- Ad hoc, with the hypervisor entitlement: `hv_vm_create` returned `0x0` (`HV_SUCCESS`); `hv_vm_destroy` returned `0x0`.

H0 verdict: PASS. This shows the entitlement path works on this Mac. It does not show that Vibemon runs here.

## Build gate: why X1 to X9 are NOT RUN

The macOS path is documented. `docs/src/get-started/installation.md:62-87` covers macOS nodes and building from source (`just release`, `just agent-musl`, `just kernel`), and CI's macOS job runs `cargo build --locked` and `just codesign` (`.github/workflows/ci.yml:88-114`). No macOS binary is released: the release assets are Linux musl tarballs (`installation.md:13`).

Building needs downloads that are not from the pinned Vibemon release. The owner's rule for this case is to stop at the gate. So the build was not started, and these are the downloads it needs:

1. Toolchain: `rust-toolchain.toml` pins `nightly-2026-09-14`. It is not installed (`rustup toolchain list` shows nightly-2026-08-08, nightly-2026-11-08 and others). Installing it downloads from rust-lang's servers.
2. Crates: 160 of the 384 registry packages in `Cargo.lock` are not in the local cargo cache (224 are), so a build fetches them from crates.io.
3. Guest kernel and guest agent: `just kernel` and `just agent-musl` build the guest kernel from the Cloud Hypervisor Linux tree. The guests for X1 to X9 need them. Not started.
4. The E2B client that D5 uses for the adapter's calls is a further install. Not installed.

Heavy work also waits: the load at 06:31 was 36 (above the ceiling of 8), and the Mac was running a CI job (D5).

Per gate:

- X1 conformance: needs a running vmon on macOS (blocked by the build) and the E2B client (blocked by the install). Linux/KVM half: no host.
- X2 start: needs the warm template. D5 builds it from the image the Linux CI job uses, so the Linux half needs a Linux host; the macOS half is blocked by the build.
- X3 exec overhead: needs the E2B client and `omp-exec-local` built on the same host; blocked.
- X4 workspace in: needs the B0c baseline first (not run); blocked.
- X5 cancel and kill: needs a running vmon; blocked.
- X6 reattach: needs a running vmon; blocked.
- X7 egress: needs a running vmon. The compat page admits only TCP 80 and 443 on macOS (research note, section 2.3), so a scoped-allow test on macOS would be declared unsupported; blocked.
- X8 inference path: needs a host-side inference endpoint and a running vmon. The Vibemon host-gateway implementation was not located (research note, section 2.3, UNVERIFIED); blocked.
- X9 density: 8 sandboxes of 2 vCPU and 1 GiB each on a 16 GiB host, 10 rounds. This Mac has 16 GiB but is also a CI runner under load; blocked. Linux half: no host.
- B0r and B0c (ADR 0070 D5): `create_worktree` on this repository's manifest, on the reflink path (B0r) and forced onto the copy path (B0c). Both need an omp build, which is heavy, so they are not started. B0r is not read in this session beyond the D5 wording.

## Staged for a quiet window (not run)

When the owner approves the downloads, and the Mac is idle (no `Runner.Worker` for oh-my-pi, load below 8):

1. Approve and install `nightly-2026-09-14`.
2. Check out `748458de` in `/tmp/vibemon-v0/build` (not the current clone, so the build tree stays clean).
3. `just release` (includes the HVF codesign), `just agent-musl`, and `just kernel --arch aarch64`. These download and are heavy; approve first.
4. Re-run X0 and record its raw log.
5. Run B0r and B0c first, then X1 to X9 with the D5 method (30 repeats for each repeated gate).

The Linux/KVM half (X1 to X9 on a Linux host at the same pin) is separate work, and it needs the owner to supply the host.

## What V0 still needs

1. A Linux/KVM host (`/dev/kvm`), owner-supplied, running the same Vibemon commit as the Mac (D5; Q8). Without it, V0 cannot complete.
2. Owner approval for the macOS build downloads (toolchain `nightly-2026-09-14`, crates.io), or a mirror the owner pre-approves.
3. A quiet window on this Mac: no oh-my-pi runner job, load below 8, for the build and the 30-repeat gates.
4. A Vibemon Linux/KVM run reported at the pin (the compat page says it has not run), or an owner decision to accept the pin without it. This is the open half of X0.
5. The E2B SDK approved and installed in the scratch area for the adapter's calls (another agent builds the adapter, Q5).
6. The Vibemon host-gateway implementation located, for X8 (UNVERIFIED).
7. An owner decision on whether D4's "new record with slices" is needed before a V0 result is used.
8. Owner ratification of the X1 to X9 numbers (O9). They are proposals until then.

## Reproduce

- X0: the `gh api` and `git` commands above; raw outputs `x0-*.json`, `x0-compat-grep.txt`.
- H0: `/tmp/vibemon-v0/h0/probe.c`; build `clang -framework Hypervisor`; `codesign --sign - [--entitlements /tmp/vibemon-v0/src/hvf.entitlements]`; log `h0-hvf-probe.log`.
- Ledger check (step 1): `python3 scripts/check-adr-bookkeeping.py --base origin/omp2 --merge-base` (exit 0); `python3 scripts/check-adr-seals.py` (exit 0; log `seals-step1.txt`).
