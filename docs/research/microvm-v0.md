# MicroVM V0 spike: gate results (ADR 0070 D5 and D6)

Status: partial record. X0 and a host probe (H0) ran. X1 to X9 and the baselines are NOT RUN, with reasons below. No gate result ratifies a proposed number; the bounds stay proposals for the owner (ADR 0070 O9). No spend, no repo source left the machine, no third-party sandbox was used, and nothing was installed system-wide.

Date: 2026-12-10. Trigger: P (owner, Q2; ADR 0070 Amendment 2026-12-10). Companion note: `docs/research/e2b-microvm-vibemon-eval.md`.

Repo base: `origin/omp2` at `2f12974cdc`, worktree branch `docs/adr0070-v0-reopen-start`. Decisions are in commit `5199de5de5`.

Vibemon pin: `stencil-hq/vibemon` `main` = `748458de7633d6eb829ab774b2553e15db8bf90e` (committed 2026-11-29T00:41:10Z). `main` is identical to the pin. v0.4.1 is 20 commits behind it.

Host: this Mac, Envers-MacBook-Pro.local; macOS 27.2.1 (Darwin 27.2.0); arm64 (Apple silicon); 10 CPUs; 16 GiB; `kern.hv_support` = 1. There is no Linux/KVM host on this Mac (owner decision Q8); a free GitHub-hosted `ubuntu-latest` runner provides one for x86_64 (see K0). Since 2026-12-11 V0's first adapter is Apple `container` on this Mac (ADR 0070 Amendment, 2026-12-11), so the Linux/KVM host is needed only for the later Vibemon/E2B and other KVM adapters. The Apple `container` pass lines are proposed in the section before "What V0 still needs" and are not ratified.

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

## K0 Linux/KVM host probe on a GitHub-hosted runner (2026-12-11; not an X gate)

Purpose: check whether a free GitHub-hosted Linux runner can serve as V0's Linux/KVM host, instead of an owner-supplied machine. The repository is public, so standard runner minutes cost nothing. Nothing from Vibemon ran.

Method: workflow `.github/workflows/kvm-probe.yml` on the throwaway branch `probe/kvm-github-runner` (commit `3351e7f27c`, push-triggered on that branch only, not for merge), run `48729240602`. Two runners: `ubuntu-latest` (x86_64) and `ubuntu-24.04-arm`. Steps: host facts; a udev rule giving the runner user `/dev/kvm`; the `KVM_GET_API_VERSION` and `KVM_CREATE_VM` ioctls from Python; then QEMU with `-accel kvm` only (no TCG fallback) booting the runner's own kernel with no root disk.

Results (job logs of run `48729240602`):

- `ubuntu-latest`: kernel `7.0.0-1018-aws`, x86_64, 4 CPUs, 15.7 GiB, `vmx` flag present. `/dev/kvm` exists (`root:kvm 0660`; `0666` after the udev rule). `KVM_GET_API_VERSION` = 12, `KVM_CREATE_VM` returned a descriptor. The guest kernel printed `Hypervisor detected: KVM` and `Booting paravirtualized kernel on KVM`, then reached the expected no-root panic at 0.95 s guest time; the whole QEMU run took about 1 s.
- `ubuntu-24.04-arm`: kernel `7.0.0-1020-azure`, aarch64, no `/dev/kvm`. The job failed at the udev step, as expected.

K0 verdict: PASS for x86_64 only. A free `ubuntu-latest` runner gives a working `/dev/kvm` and boots a KVM guest. It does not show that Vibemon runs there: X1 to X9 were not run. Limits: one run, not 30; ephemeral host (6 h job cap, no state kept between jobs); 4 CPUs and about 16 GiB; the host kernel and image change when GitHub updates the runner image, so a run records the image version. No aarch64 Linux/KVM host is available this way.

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

## Apple `container` adapter: proposed pass lines (2026-12-11; not ratified, nothing run)

Owner decision of 2026-12-11 (ADR 0070 Amendment, 2026-12-11): V0's first adapter is Apple `container` on this Mac (Apple silicon M1 Pro, macOS 27.2.1). The user installs it; omp does not bundle it (ADR 0070 D3). The gates below are proposals for the owner to ratify under ADR 0070 O9. No number is claimed until each gate runs with the D5 method (30 repeats where repeated; a latency bound passes when at most 1 of 30 runs exceeds it; a pass-or-fail gate passes with 0 failures in 30).

Known before any run: the Apple `container` README (read 2026-11-13, `docs/research/platform-sandbox-ci.md:60`) says it needs a Mac with Apple silicon and macOS 26 or later. This Mac meets that line on the README's word; the install and version are not verified.

Gates that apply to any adapter keep their D5 numbers as proposals. Gates that depend on the Vibemon/E2B client or gateway are not restated here: X0, X1 (the `vmon.ts` reference adapter), X2 (the E2B resume basis), X3 (the E2B client) and X8 (the Vibemon gateway route, O10) wait for the later adapter.

| Gate | What runs for Apple `container` | Proposed bound | Basis | Status |
|---|---|---|---|---|
| A0 install and health | `container` installed by the user; version and macOS build recorded in this note; the CLI's own status command run and its output saved | installed and version pinned; macOS at or above the README's line | README read, not run | NOT RUN |
| A1 conformance | the minimum contract of ADR 0052's guide (create, exec, stream, cancel, status, reattach, teardown, artifact transfer), each through the adapter, against the mock backend's contract tests | 0 failures in 30 | D5 X1 method; test list to be written before the run | NOT RUN |
| A2 start | create from the warm image to the first `true` exit 0 | at most 2.0 s, at most 1 of 30 over | D5 X2 value; the warm image for Apple `container` (contents stated in the note) is not yet defined | NOT RUN |
| A3 exec overhead | exec through the adapter minus `true` run locally on the same host | at most 250 ms, at most 1 of 30 over | D5 X3 value; baseline is the local exec on this Mac | NOT RUN |
| A4 workspace in | copy of this repository's non-ignored manifest into the guest, against B0c | at most 2 times B0c | D5 X4; whether Apple `container` shares a directory or must copy is not verified | NOT RUN (B0c first) |
| A5 cancel and kill | cancel to process exit; kill of the guest | at most 5 s and at most 10 s | D5 X5 | NOT RUN |
| A6 reattach | detach, then reattach by a stored handle | 0 lost or duplicated results | D5 X6 | NOT RUN |
| A7 egress | network blocked: a TCP connect to a public IP and a DNS lookup of a public name both fail; a scoped allow is declared unsupported unless the CLI's own controls are shown to enforce it | 0 failures and 0 mismatches; an unsupported control is declared, not claimed | D5 X7; the CLI's network controls are UNVERIFIED | NOT RUN |
| A8 inference path | a guest turn against a host-side endpoint with a canary credential kept off the guest; the route recorded | 0 matches; route recorded | D5 X8 rewritten for a route not through Vibemon; the route is not yet defined | NOT RUN (route undefined) |
| A9 density | 8 sandboxes of 2 vCPU and 1 GiB each on a 16 GiB host, 10 rounds | 0 failures; idle memory per sandbox recorded | D5 X9 | NOT RUN; this Mac is also a CI runner |
| B0r, B0c | `create_worktree` on this repository's manifest, reflink path (B0r) and forced copy path (B0c) | measured first on this host | D5 baselines | NOT RUN |

Conditions for any run on this Mac (D5, unchanged): the Mac is not the CI Mac while a CI job is running; no oh-my-pi runner job is active; load below 8. Build and download steps need owner approval first.

## Apple `container` adapter: first measurements (2026-12-11; one run, not ratified)

Host: this M1 Pro Mac (macOS 27.2, arm64), no `/dev/kvm`. Apple `container` CLI `1.4.1` (build release, commit 9a8917c), already installed at `/usr/local/bin/container`; the newer `1.7.1` installer needs an admin password and was not installed. Image `ubuntu:24.04` (docker.io/library/ubuntu:24.04, arm64). Nothing was run against the repository; the guest ran only `uname`, `/proc/meminfo` and `nproc`.

| Measurement | Result | Pass line |
|---|---|---|
| `container system start` | 3 s | A0 (health; version and status recorded here) |
| Image pull, `ubuntu:24.04` (183.9 MB) | 6 s | none proposed |
| `container run -d --cpus 2 --memory 1G` | 2 s | A2 (start; not comparable yet: no warm image defined, one sample) |
| First `container exec` | under 1 s | A3 related only (no local exec baseline run; not a pass) |
| Guest kernel | Linux 6.18.35 aarch64 | none (identity note only) |
| Guest `MemTotal` | 1,127,948 kB | none (identity note only) |
| Guest `nproc` with `--cpus 2` | 3 (unexplained) | none; a CPU-cap question for A9 |
| Guest `/dev/kvm` | absent | expected (Q7; no nested virtualization) |
| 4 VMs started in parallel | 4 s total | A9 related only (4 not 8 sandboxes, not 10 rounds) |
| Host RSS per idle VM (`Virtualization.VirtualMachine` + `container-runtime-linux`) | about 190–205 MB + about 21 MB; one process showed 14 MB | A9 (idle memory per sandbox recorded); open question why one VM showed 14 MB |

Limits of this run: one sample per measurement, no repeated runs, no network-control check (A7), no inference route (A8), and RSS measures touched pages, not the 1 GB guest allocation. Cleanup: all four test containers removed; `container system stop` run; the service is not running.

## Apple `container` A2: why the earlier "2 of 30 over 2000 ms" is not a gate result (2026-12-20)

An earlier session sampled the start of `ubuntu:24.04` through the `container` CLI and saw 2 of 30 over 2000 ms, one at 2125 ms. That is not an A2 result, for three reasons that can be checked in this note:
1. A2 is defined against a warm image, and the warm image is not defined (the A2 row above, and "What V0 still needs", item 1). The sample used the plain `ubuntu:24.04` image.
2. The run conditions were not met. D5 requires load below 8 and no runner job. On 2026-12-20 the load average was 36 at the start, then 10 to 23 over the next hours, driven mainly by the Sophos endpoint scan extension (230 percent CPU at its peak). Both GitHub Actions runner services were idle. A start-time bound measured under that load will intermittently exceed 2 s for reasons unrelated to the backend.
3. The pass line is a proposal the owner has not ratified (O9).

So A2 is NOT RUN, not failed. A2 was not re-run on 2026-12-20, because the load never held below 8.

**Proposed warm image for A2 (a proposal; not decided).** The guest that the Linux CI job uses is `ubuntu-24.04` (`.github/workflows/ci.yml`), and D5 names that as the basis. Proposal: build one local image `omp-v0-warm:ubuntu-24.04` `FROM ubuntu:24.04` that already contains `/bin/true` and `bash` (so the timed command needs no install and no network), pull it once, then run `container run` against it for every sample so image pull and layer unpack are out of the timed region. Time from the `container run -d` call to the first `container exec ... true` that exits 0, per the A2 row. Run 30 times. Pass is at most 1 of 30 over 2.0 s. Record the load average before and after each batch.

What this proposal does not settle: whether "warm" should also mean the container service is already started (the earlier run counted `container system start` at 3 s separately), and whether each sample uses a fresh container or restarts one. Both change the number. They are for the owner under O9.

## What V0 still needs

1. For Apple `container`: the owner ratifies or changes the pass lines above (O9); the owner approves installing Apple `container` (a user-installed tool) and the version to pin; the warm image and the A8 route are defined.
2. A quiet window on this Mac for A2 to A9, B0r and B0c (no runner job, load below 8).
3. For the later Vibemon/E2B and other KVM adapters: a Linux/KVM host (`/dev/kvm`) running the same Vibemon commit (D5; Q8). K0 shows a free `ubuntu-latest` runner can be that host for x86_64, so no owner-supplied machine is needed for it; the X1 to X9 workflow there is still to be written and run. These are not needed for Apple `container`.
4. A Vibemon Linux/KVM run reported at the pin (the compat page says it has not run), or an owner decision to accept the pin without it. This is the open half of X0, and it belongs to the later adapter.
5. The E2B SDK approved and installed in the scratch area for the Vibemon adapter's calls (another agent builds the adapter, Q5). Later adapter.
6. The Vibemon host-gateway implementation located, for X8 (UNVERIFIED). Later adapter.
7. An owner decision on whether D4's "new record with slices" is needed before a V0 result is used.
8. Owner ratification of the X1 to X9 and A1 to A9 numbers (O9). They are proposals until then.

## Reproduce

- X0: the `gh api` and `git` commands above; raw outputs `x0-*.json`, `x0-compat-grep.txt`.
- H0: `/tmp/vibemon-v0/h0/probe.c`; build `clang -framework Hypervisor`; `codesign --sign - [--entitlements /tmp/vibemon-v0/src/hvf.entitlements]`; log `h0-hvf-probe.log`.
- Ledger check (step 1): `python3 scripts/check-adr-bookkeeping.py --base origin/omp2 --merge-base` (exit 0); `python3 scripts/check-adr-seals.py` (exit 0; log `seals-step1.txt`).
