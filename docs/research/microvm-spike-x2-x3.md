# ADR 0086 spike: X2 (start) and X3 (exec overhead), 2026-12-20

Status: **MEASURED, with limits that matter more than the numbers.** The host first refused to start any VM (section 3), then started working again without a reboot (section 3b). X2 and X3 were then run against a minimal guest. **Neither is a gate result**: the ADR defines X2 against a "warm image" it does not define, and X3 against an adapter and `omp-exec-local` that do not exist. What the runs support is a set of floors, stated in section 1. This note authorizes nothing.

Owner instruction (2026-12-20, relayed by the agent, not quoted): "option A, delete exec-microvm now, and do the spike for X2 and X3".

Marks: **RAN** = a command was run and its output seen. **UNKNOWN** = not established.

## 1. Results

| Gate | ADR definition (ADR 0070 `:86-87`, `docs/research/microvm-v0.md:133-134`) | What was measured | Gate result |
|---|---|---|---|
| X2 start | create from the warm image to the first `true` exit 0; at most 2.0 s, at most 1 of 30 over | **30 of 30 boots ok.** `vfkit` launch to `vfkit` exit, minimal Alpine guest, 2 vCPU / 512 MiB: min 314, **median 420**, p95 458, max 545 ms. **0 of 30 over 2000 ms.** | **NOT a gate result** (see below) |
| X3 exec overhead | `true` through the adapter minus the same `true` through `omp-exec-local`; at most 250 ms, at most 1 of 30 over | **30 of 30 round trips ok.** A guest forking a real process for `true`, driven over a virtio-console pty: min 0.36, **median 0.53**, p95 0.59, max 0.66 ms. A local `true` from Python on this Mac, same session: median 3.97 ms. | **NOT a gate result** (see below) |

**Why X2 is not a gate result.**
1. The 420 ms is **launch to process exit**, which includes `vfkit` start-up and VM teardown, not "to the first `true` exit 0". It is an **upper bound** on time-to-first-`true`. The serial log is only flushed in one burst near the end of a run (probe: file exists at 46 ms, becomes non-empty at 365 ms, `vfkit` exits at 369 ms), so the moment the guest ran `true` cannot be read from it. A real-time channel (the pty used for X3) would tighten it. That was not done.
2. The ADR's "warm image" is **undefined** (ADR 0086 says so). This is a 1.4 MB busybox initramfs built for the spike, booted with a stock Alpine kernel. It says nothing about a production image, a root filesystem, the workspace share or the exec agent a real backend needs.
3. **Host load.** The ADR wants load under 8. X2 ran with load 13.7 / 28.0 / 36.0 (1, 5, 15 min). X3 ran at 7.6 / 19.3 / 30.9: the first time under 8, but only briefly and with a high 15-minute figure. So the X2 numbers were taken on a busy host and would likely be lower on a quiet one, and no run met the gate's condition.
4. About 300 ms of the 420 is not the guest. Separate runs: `vfkit --version` (process only) median 37 ms; `vfkit` with the EFI bootloader and no kernel (VM create, start and stop, no guest work) median 304 ms, n=15. These are **separate runs, not a decomposition of one run**, and the EFI and Linux paths may not tear down at the same cost.

**Why X3 is not a gate result.**
1. There is **no adapter and no `omp-exec-local` run**. The "in-VM" number is one round trip over a pty to a shell loop. The "local" number is `subprocess.run` of `/usr/bin/true` from Python. They are not the two quantities the ADR subtracts.
2. **The overhead came out negative** (-3.4 ms against the local median) because a fork and exec in a bare Linux guest is much cheaper than one from Python on macOS under endpoint security. A VM cannot be faster than a process spawn in the same OS; this shows the two sides are not comparable, not that the VM is fast. It is not reported as an overhead.
3. The guest was confirmed to fork a **new process per request** (it reported PIDs 374, 379, 384 and 389 for four successive requests), so the 0.53 ms is not a shell builtin returning. My first probe, which printed `$$`, reported PID 1 four times because `$$` is the parent shell's PID, so it proved nothing and was discarded.
4. What the number does support: the **transport floor**. A console round trip plus a guest fork and exec costs about half a millisecond, so the 250 ms budget is not threatened by the VM path. Whatever a real adapter adds (argument marshalling, input transfer, result framing, streaming) will dominate, and none of it exists to measure.

**Not run at all:** X1 (conformance), X4 (workspace in), X5 (cancel and kill), X6 (reattach), X7 (egress), X8 (inference path), X9 (density).

## 2. What was built and measured (RAN)

- **Guest kernel and initramfs:** Alpine 3.25.1 aarch64 netboot files fetched from `dl-cdn.alpinelinux.org`: `vmlinuz-virt` (11,076,096 bytes), `initramfs-virt` (9,352,030 bytes). Alpine publishes no per-file checksum (HTTP 404), only one for the 456 MB netboot tarball, which was not downloaded. The files are therefore **not verified against a published hash**. SHA-256 of what was fetched: `vmlinuz-virt` `76c75d9e...e85a`, `initramfs-virt` `bcb5d2b6...c2be`.
- **`vmlinuz-virt` is an EFI zboot image** (`MZ`, `zimg`, `gzip` header). `vfkit` refused it: "kernel must be uncompressed, ./vmlinuz-virt is a compressed file". The raw arm64 `Image` was extracted using the offset (51,976) and size (11,016,929) in the file's own header: 38,207,488 bytes, arm64 magic `ARMd` at offset 56 confirmed. SHA-256 `9704c527...779a`. `vfkit` then accepted it past its own validation.
- **X3 local baseline:** `/usr/bin/true` via fork, exec and wait, 30 samples after 5 discarded warm-ups: min 4.50, median 4.72, p95 7.79, max 17.34 ms. **Taken at load 106**, so it is an upper bound for a quiet host. It is the subtrahend X3 needs and is not itself a gate result.

## 3. How the start failed (RAN, earlier in the session; resolved, see 3b)

Every attempt to start a VM failed with the same error, from Apple's Virtualization.framework:

`VZErrorDomain Code=1 "Internal Virtualization error. The virtual machine failed to start."`

| Attempt | Result |
|---|---|
| `vfkit` + `linux` bootloader, extracted `Image` + Alpine initramfs, 2 CPU / 512 MiB, serial device | fails, 0 bytes of serial output |
| same, 1 CPU / 256 MiB; 1 CPU / 1024 MiB; 4 CPU / 2048 MiB | all fail identically |
| same, **no devices at all** | fails identically |
| `vfkit` + `efi` bootloader, **no custom kernel** | fails identically |
| the owner's existing podman machine (`podman machine start`, a different vfkit-driven config that ran three weeks ago) | "vfkit exited unexpectedly with exit code 1" |
| **Apple's own `container run --rm ubuntu:24.04 /bin/true`** (its own launcher and kernel, image already local) | fails with the identical `VZErrorDomain Code=1`, in 0.8 s and 1.0 s |

Every attempt fails identically, across three launcher programs (`vfkit`, `podman machine`, Apple `container`) that all call the same Virtualization.framework, so the cause is **not** the kernel, the initramfs, the command line, the CPU or memory size, the serial device, or `vfkit` itself. The podman machine was left in its original stopped state.

**Ruled out (RAN):** `vfkit` carries `com.apple.security.virtualization` (ad-hoc signed, as Homebrew builds are); `kern.hv_support` is 1; SIP is enabled; no stray `vfkit`, `qemu` or `krunkit` process of mine was running.

**Observed, cause UNKNOWN:** Apple's `container` builder VM `buildkit` has been **running since 2026-12-16** (`container ls`), and six `com.apple.Virtualization.VirtualMachine` XPC helpers are resident, some for 1.7 days. So Virtualization.framework **can** run a VM on this host. The failure is specific to starting a *new* one. A concurrent-VM limit or a stuck framework state is plausible and **untested**. A diagnostics report from Dec 16 (`/Library/Logs/DiagnosticReports/com.apple.Virtualization.VirtualMachine_2026-12-16-150614...diag`) is a disk-write-limit event for the `container` buildkit coalition with `Action taken: none`; it does not explain a start failure and is not offered as one.

The OS reports macOS 27.2.1 (build 26B131); `softwareupdate --history` lists only 26.2. Whether the OS version is relevant is UNKNOWN.

## 3a. Retry after the owner's `container system stop` (RAN, 2026-12-20, later)

The owner reported running `container system stop` and asked for a `vfkit` retry, then a `buildkit` restart.

- **At the time of the check the stop appeared not to have taken effect** (superseded: it had not finished; see 3b). Afterwards `container system status` still read `running`, `container ls` still showed `buildkit` running since 2026-12-16, and no `container system stop` process was visible to `pgrep -fl 'container system'`. The launchd jobs `com.apple.container.container-runtime-linux.*` and `container-network-vmnet.default` were still loaded. The owner's later log shows the command was in progress, not absent.
- **So that retry was not a test of "buildkit stopped"** (the stop was still running; the later successful start is in 3b). `vfkit` (EFI, 1 CPU, 256 MiB) still failed with `VZErrorDomain Code=1`. That result is the same as before and does not bear on the buildkit hypothesis in either direction.
- **`buildkit` was not touched** and is in the state the owner left it, so no restart was needed.

New measurements from the same check (RAN): there are **128** `container-runtime-linux` processes and **128** `com.apple.Virtualization.VirtualMachine` XPC helper processes resident, some for 4 days. `container ls -a` reports **742 stopped** containers and 1 running. The user's process count (644 of 2666) is not near its limit. So the framework is holding a helper per VM ever created, including stopped ones.

**New hypothesis, untested:** the 128 resident VM helpers, not `buildkit` alone, exhaust something in Virtualization.framework, and that is why every new start fails the same way regardless of kernel or configuration. I know of no documented cap and did not establish one. Nothing was killed or unloaded: the processes may hold state for containers the owner uses, and 128 is too many to guess about.

## 3b. The host started working again, and why (RAN; cause now established)

At a later check, with **no reboot** (uptime unchanged at 12 days), `vfkit` started a VM (`virtual machine is running`, `VM is stopped`, exit 0) and then booted the Alpine guest with a working serial console. The count of resident `com.apple.Virtualization.VirtualMachine` helpers had dropped from **128 to 0** between two checks.

**Cause: the owner's `container system stop`, which was still running when the agent first checked.** The owner pasted its log afterwards: it began at 19:02:43, tried to stop every container (many failed with `VZErrorDomain Code=1 "The virtual machine stopped unexpectedly"`, including `buildkit`), then unloaded the launchd services from 19:03:18 to 19:03:20. The first successful `vfkit` start in this session was logged at **19:03:18**. After it, `container system status` reads "apiserver is not running and not registered with launchd", and `container-runtime-linux` and VZ helper counts are both 0.

This corrects two earlier statements in this note: (1) 3a said the stop "did not take effect"; it had not finished when checked, and it did take effect. (2) 3a and the first version of 3b gave the cause as UNKNOWN; the owner's log establishes it for the stop, not for **why** 128 stale helpers blocked new VMs. That second question is still a hypothesis: the framework refusing starts while many VM helpers are resident is consistent with the before-and-after, but it was not tested by, for example, starting VMs with the helpers still present at a controlled count.

`buildkit` running was **not** the cause in the sense of being the only thing: it was stopped by the same command that cleared the rest, so this run cannot separate "buildkit" from "the other 127".

The agent did not kill, unload or stop anything.

## 4. What was not done, and why

- **Not stopped:** the running `buildkit` VM. It is the owner's, it is in use by `container build`, and stopping it is a change to the owner's environment that nobody asked for. It is the first thing to test: stop it, retry, restart it.
- **Not done:** restarting Virtualization services, rebooting, or any system-level change. Those alter the owner's machine and are the owner's call.
- **Not built:** a guest agent. X3 needs one, and writing it before a VM can start would have been unverifiable code.
- **Not measured:** X2 under any condition. Nothing was timed that could be mistaken for it.

## 5. Host conditions (RAN)

Load average (1, 5, 15 minute) at the time of the runs: 106 / 116 / 61, then 87 / 111 / 61, then 21 / 69 / 53. The ADR's gate wants load under 8. The consumers were not this session's builds (no cargo or rustc was running): `WindowServer`, Spotlight's `knowledged.updater`, a `BackgroundShortcut` helper, `omp`, `tern` and Sophos. Any boot time taken at this load would be inflated and not comparable with the gate.

## 6. What would make these gate results (owner)

1. A quiet host (load under 8 on the 5- and 15-minute figures too), then rerun X2.
2. A real-time boot channel (the pty already works) so X2 measures time to the first `true`, not process exit.
3. A defined warm image. Without it X2 has no subject.
4. An adapter and an `omp-exec-local` run, or an agreed substitute, so X3 compares like with like.
5. A decision on whether the 128-helper behaviour matters for the design: if starting VMs can fail while many VM helpers are resident, a backend needs to reap its own VMs, and that belongs in the contract. The stop-and-recover sequence (3b) is evidence for it, not a test of it.
6. **Conditions already written down that this spike did not meet** (`docs/research/microvm-v0.md` "Apple `container` A2" and ADR 0070 D5): a warm image of the proposed shape, a pinned toolchain, 30 runs with at most 1 over, load below 8 recorded before and after each batch, no runner job active, and the open question of whether "warm" includes the service already started and whether each sample uses a fresh VM. The spike used none of that image and did not follow the timed-region definition (`container run -d` to the first `exec true` exiting 0).

## 7. Limits of this note

- `/tmp/mvm-spike` is scratch space and is not preserved. The hashes above let the files be re-fetched and checked against themselves, not against Alpine.
- The 30-sample baseline is one run at one load.
- "Four independent launchers" are four invocations of the same underlying framework; they show the framework refusing, not four separate failures.
- The concurrent-VM hypothesis is a guess. It is stated so it can be tested and is not evidence.
- X2 and X3 each ran once as a batch of 30. No repeat, no confidence interval, and one session at one host load.
- The guest kernel is Alpine's unmodified `7.3.9-0-virt` with a stock initramfs' busybox. Alpine publishes no per-file hash, so these files are not verified against a published one.
- Scratch files live in `/tmp/mvm-spike` and are not preserved. Hashes of what ran: `Image` `9704c527...`, `mini.initramfs` `c42a180c...`, `agent.initramfs` `11083f3a...`, `agent_pid.initramfs` `87b55b2e...`. `vfkit` v0.6.4, macOS 27.2.1, arm64, M1 Pro.

## 5. Owner rerun of X2 and the container service (2026-12-20)

- The owner ran `container system start` (apiserver came up), then `cd /tmp/mvm-spike && python3 x2.py 30`:
  attempted 30, ok 30, failed 0; marker_ms min 296, median 387, p95 433, max 474; 0 over 2000 ms.
- Not a gate result. The ADR's A2 gate uses a warm image `omp-v0-warm:ubuntu-24.04`, which the spike did not build, and the
  spike guest is a 1.4 MB busybox initramfs, not Ubuntu. Load was not recorded before and after the batch.
