# ADR 0086 spike: X2 (start) and X3 (exec overhead), 2026-12-20

Status: **BLOCKED. No X2 or X3 number exists.** No VM could be started on this host. This note records what was built, what was measured instead, exactly how the start failed, and what is still unknown. It authorizes nothing.

Owner instruction (2026-12-20, relayed by the agent, not quoted): "option A, delete exec-microvm now, and do the spike for X2 and X3". The spike is the third part.

Marks: **RAN** = a command was run and its output seen. **UNKNOWN** = not established.

## 1. Result

| Gate | Definition (ADR 0070 `:86-87`, `docs/research/microvm-v0.md:133-134`) | Result |
|---|---|---|
| X2 start | create from the warm image to the first `true` exit 0; at most 2.0 s, at most 1 of 30 over | **NOT MEASURED.** No VM started. |
| X3 exec overhead | `true` through the adapter minus the same `true` run locally on the same host; at most 250 ms, at most 1 of 30 over | **NOT MEASURED.** The local half exists (below); the in-VM half does not. |

Even if a VM had started, three things would have limited what the number meant: the host was not quiet (load 20 to 106 against the ADR's threshold of 8, see section 5), the "warm image" is not defined by ADR 0086, and no guest agent exists to run `true` in the guest. The spike could have shown at most whether 2.0 s is reachable for a minimal Alpine guest under load. It could not have passed or failed the gate.

## 2. What was built and measured (RAN)

- **Guest kernel and initramfs:** Alpine 3.25.1 aarch64 netboot files fetched from `dl-cdn.alpinelinux.org`: `vmlinuz-virt` (11,076,096 bytes), `initramfs-virt` (9,352,030 bytes). Alpine publishes no per-file checksum (HTTP 404), only one for the 456 MB netboot tarball, which was not downloaded. The files are therefore **not verified against a published hash**. SHA-256 of what was fetched: `vmlinuz-virt` `76c75d9e...e85a`, `initramfs-virt` `bcb5d2b6...c2be`.
- **`vmlinuz-virt` is an EFI zboot image** (`MZ`, `zimg`, `gzip` header). `vfkit` refused it: "kernel must be uncompressed, ./vmlinuz-virt is a compressed file". The raw arm64 `Image` was extracted using the offset (51,976) and size (11,016,929) in the file's own header: 38,207,488 bytes, arm64 magic `ARMd` at offset 56 confirmed. SHA-256 `9704c527...779a`. `vfkit` then accepted it past its own validation.
- **X3 local baseline:** `/usr/bin/true` via fork, exec and wait, 30 samples after 5 discarded warm-ups: min 4.50, median 4.72, p95 7.79, max 17.34 ms. **Taken at load 106**, so it is an upper bound for a quiet host. It is the subtrahend X3 needs and is not itself a gate result.

## 3. How the start failed (RAN)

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

- **The stop did not take effect.** Afterwards `container system status` still read `running`, `container ls` still showed `buildkit` running since 2026-12-16, and no `container system stop` process was in flight. The launchd jobs `com.apple.container.container-runtime-linux.*` and `container-network-vmnet.default` were still loaded. Why the stop had no effect is UNKNOWN.
- **So the retry was not a test of "buildkit stopped".** `vfkit` (EFI, 1 CPU, 256 MiB) still failed with `VZErrorDomain Code=1`. That result is the same as before and does not bear on the buildkit hypothesis in either direction.
- **`buildkit` was not touched** and is in the state the owner left it, so no restart was needed.

New measurements from the same check (RAN): there are **128** `container-runtime-linux` processes and **128** `com.apple.Virtualization.VirtualMachine` XPC helper processes resident, some for 4 days. `container ls -a` reports **742 stopped** containers and 1 running. The user's process count (644 of 2666) is not near its limit. So the framework is holding a helper per VM ever created, including stopped ones.

**New hypothesis, untested:** the 128 resident VM helpers, not `buildkit` alone, exhaust something in Virtualization.framework, and that is why every new start fails the same way regardless of kernel or configuration. I know of no documented cap and did not establish one. Nothing was killed or unloaded: the processes may hold state for containers the owner uses, and 128 is too many to guess about.

## 4. What was not done, and why

- **Not stopped:** the running `buildkit` VM. It is the owner's, it is in use by `container build`, and stopping it is a change to the owner's environment that nobody asked for. It is the first thing to test: stop it, retry, restart it.
- **Not done:** restarting Virtualization services, rebooting, or any system-level change. Those alter the owner's machine and are the owner's call.
- **Not built:** a guest agent. X3 needs one, and writing it before a VM can start would have been unverifiable code.
- **Not measured:** X2 under any condition. Nothing was timed that could be mistaken for it.

## 5. Host conditions (RAN)

Load average (1, 5, 15 minute) at the time of the runs: 106 / 116 / 61, then 87 / 111 / 61, then 21 / 69 / 53. The ADR's gate wants load under 8. The consumers were not this session's builds (no cargo or rustc was running): `WindowServer`, Spotlight's `knowledged.updater`, a `BackgroundShortcut` helper, `omp`, `tern` and Sophos. Any boot time taken at this load would be inflated and not comparable with the gate.

## 6. To unblock (owner)

1. **`container system stop` did not take effect** (section 3a), so stopping `buildkit` is still untested. The test that now has a number behind it is clearing the stale VM helpers: `container system stop` completing properly, or `container rm` of the 742 stopped containers, then a retry. Both change the owner's environment and are the owner's call. Do not delete containers whose state matters.
2. A reboot clears all 128 helpers at once and is the cheapest complete test of both hypotheses. This is the owner's call.
3. A quiet host (load under 8) before any timing is recorded.
4. Then the spike resumes from section 2: the kernel and initramfs are in `/tmp/mvm-spike` (not committed; re-fetch with the hashes above). The remaining work is the guest agent and the timing harness.

## 7. Limits of this note

- `/tmp/mvm-spike` is scratch space and is not preserved. The hashes above let the files be re-fetched and checked against themselves, not against Alpine.
- The 30-sample baseline is one run at one load.
- "Four independent launchers" are four invocations of the same underlying framework; they show the framework refusing, not four separate failures.
- The concurrent-VM hypothesis is a guess. It is stated so it can be tested and is not evidence.
