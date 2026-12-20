# ADR 0086 MicroVM launcher: design draft

Status: DRAFT (2026-12-20). **Owner decisions of 2026-12-20, relayed by the agent from the owner's instruction, not quoted:** option A (one VM per execution) is chosen; `crates/exec-microvm` is deleted now; a spike measures X2 and X3 only. Everything else here is still a proposal. This draft authorizes the spike and nothing beyond it. Written at the owner's request to settle step 1 of ADR 0086's order of work: how a VM's lifecycle maps onto `start` and `reattach`.

Marks: **READ** = read in this tree today. **RAN** = a command was run today and its output seen. **UNKNOWN** = not checked, or not checkable here. Nothing in this draft is measured against a VM, because no VM has been started.

## 1. Where things stand (corrects earlier records)

1. **`crates/exec-microvm` does not implement the real contract. (READ)** It defines its own stand-in types: an empty `ExecutionRequest`, `ExecutionEvent`, `Intent` and `Platform`, and a tuple `ExecutionId(String)` (`execution_backend.rs:9-30`). It also defines **its own trait named `ExecutionBackend`** with `execute` and `status` (`execution_backend.rs:437`), a lookalike of `omp_exec::ExecutionBackend` that shares only the name. Its `[dependencies]` are `omp-core` and `strum` only, so it never depends on `omp-exec` and never sees the real `ExecutionRequest` (`crates/exec/src/request.rs:157`). Nothing in the workspace depends on it. Its only mentions of `omp-exec` are in its README and `Cargo.toml` description.
2. **Its lifecycle methods report success without doing the work. (READ, `execution_backend.rs:391`, `404-419`, `422-428`)**
   - `reattach(id)` looks `id` up in an in-memory `HashMap`, sets `status = Running` and returns it. It never checks that any VM or process exists, so it cannot detect a dead VM, which is exactly the failure gate X6 is there to catch.
   - `cancel(id)` and `kill(id)` are `// TODO: Measure cancel time and check X5` and return `Ok(())` after a map lookup. They cancel and kill nothing.
   - On the default `Scaffold` adapter the run returns `"MicroVM scaffold; no guest launched"` with `exit_code: 0`: a successful result for work that never ran.
3. **Its "gates" are threshold checks, not measurements. (READ)** `GateX2::check_start_time(duration)` and the others take a duration someone else measured and compare it with a constant. Nothing starts a VM, so X1 to X9 have not run (`docs/research/microvm-v0.md` agrees: NOT RUN).
4. **`isobox.rs` starts a host process, not a VM. (READ)** It runs the `isobox` CLI through `Command::new` (`isobox.rs:97`). IsoBox is a Seatbelt / gVisor / AppContainer sandbox that the file itself calls "not a Firecracker MicroVM". It is opt-in and is not what ADR 0086 asks for.
5. **The earlier commit's test claim is also false. (READ)** The message of `d9a9d5105b` says "6 G3 containment tests (all pass)" and `FINAL_COMPLETION_SUMMARY.md` names `crates/exec-microvm/tests/g3_containment.rs`. That directory and file do not exist. The one e2e file the commit did add, `crates/e2e/tests/g3_missing_containment.rs`, is five `#[ignore]`d empty bodies whose own ignore messages say the body "checked nothing".
6. **ADR 0086's own text is already corrected (2026-12-20)** and calls the crate a prototype outside the production stack. The earlier `docs/STATUS.md` claim of "Complete" was false and is corrected (`8995a71b1e`).

Consequence: slice (2) of the ADR's order of work, "a mock MicroVM backend in `omp-exec` tests", has not been done. The prototype is not a head start, and parts of it are unsafe to build on: a `reattach` that returns `Running` for a dead VM, and a scaffold run that exits 0, would both pass a naive test. A real backend is new code against `omp-exec`. The prototype's stand-in types, lookalike trait and fake lifecycle should be deleted when that starts, not extended.

## 2. The contract a launcher must satisfy (READ, `crates/exec/src/backend.rs`)

- `ExecutionBackend::start(ExecutionRequest) -> Run`, `reattach(ReattachHandle, ReattachContext) -> Run`, `recovery_key(&request) -> Option<RecoveryKey>` (computed **before** `start`, from the request alone, journaled by the caller) and `recover(RecoveryKey, ctx) -> Recovered<Run>` (read-only; never starts work).
- `ExecutionRun::next_event`, `cancel() -> CancelOutcome` (`BestEffort` or `Confirmed`), `detach(self) -> ReattachHandle`. Dropping an undetached run cancels it.
- `ReattachHandle { schema, backend, operation: Str, id: ExecutionId }`. `operation` is **opaque to `omp-exec`**: anything VM-specific must fit in that one string.
- `BackendCapabilities` carries `platforms`, `needs`, `max_timeout`, `action_cache`, `cancel`, `resume`, `warm_caches`, `enforced` (posture). There is no field for checkpoint, fork or pause. ADR 0086 lists where such flags live as OPEN, and this draft does not close it (section 8).

`recovery_key` and `recover` are not in ADR 0086's text. They are the contract's answer to safeguard 3 ("written to the journal before the effect is dispatched") and the design uses them (section 4).

## 3. Lifecycle mapping: one VM per execution, not one per trial

OMP1's `TrialVm` (upstream `vmon.ts:179`, as read by `docs/research/e2b-microvm-vibemon-eval.md:71`; **the upstream file is not in this tree and I did not read it**) wraps **one persistent VM per trial** and runs many commands in it (`sleep infinity` as the entrypoint, then `exec` through `sh -c`). `ExecutionBackend` is shaped differently: one `ExecutionRequest` is one command with one result.

Proposed mapping, for the owner to choose between:

| | A. One VM per execution (recommended) | B. One VM per lease, many executions |
|---|---|---|
| `start` | boot, run argv, settle, tear down | boot once on first use, then `exec` into it |
| Isolation between executions | strong: nothing survives | weak: files, processes and caches leak across executions |
| Fits ADR 0007 workspace isolation | yes | needs a reset step it would have to prove |
| Cost | boot time on every execution (X2 gate: at most 2.0 s, UNKNOWN until measured) | amortised |
| `reattach` meaning | the VM and its process are still alive | the VM is alive, the process may not be |
| Needs a lease concept the contract lacks | no | yes: the contract has none |

Recommendation: **A**. **Decided by the owner, 2026-12-20.** It needs nothing the contract lacks, and the contract's "fresh state per execution" assumption stays true. B is where `TrialVm` points, but B needs a lease and a reset story that no ADR specifies, and slice (5) of the ADR says isolation comes before any write access to a real tree. If boot time fails the X2 gate, a warm pool of **pre-booted, never-used** VMs is a speed-up that keeps A's isolation. That is a measurement-driven follow-up and not part of this draft.

## 4. Recovery: what is journaled, and what `reattach` can promise

Safeguard 3 of the ADR: VM identity, checkpoint reference and execution id are journaled before the effect is dispatched.

- `recovery_key` is computed from the request alone, before `start`. For a VM backend it can be a digest of `(backend id, execution id, argv, cwd, env, image id)`. It must not contain a VM id, because the VM does not exist yet.
- `start` then boots the VM and returns a `Run` whose `detach()` gives `ReattachHandle.operation`. Proposed `operation` (a single opaque string, e.g. `vm:<host-local-id>:<pid>:<start-ns>`) names the VM **and** the host process that owns it.
- `reattach` succeeds only if that host process is still alive and still the same one (pid plus start time). If the launcher process (`vfkit`) died, the VM is gone with it: the guest cannot outlive its hypervisor process. In that case the answer is `EffectsUnknown` (the contract's outcome for a lost run), **never a relaunch**.
- `recover(key)` is the path for a restart where only the key was journaled: look for an operation matching the key, resume watching it, and start nothing.

Honest limit: with one VM per execution and a process-bound hypervisor, a **host reboot or a crash of the launcher always loses the run**. Reattach is real only across a restart of the OMP coordinator while `vfkit` keeps running. Whether that case is common enough to matter is a product question, and it is also what ADR 0085 O8 would test for the remote backend. X6 (reattach, 0 lost or duplicated results) can only be measured, not assumed.

## 5. Launcher: what runs the VM

Installed here (**RAN**, macOS 27.2.1, arm64, 10 CPUs, 16 GiB, Hypervisor.framework support reported as 1):

| Launcher | State on this host | Notes |
|---|---|---|
| `vfkit` v0.6.4 | **runs** (`--version` and `--help` work) | Go, Apple Virtualization.framework. Flags seen: `--cpus`, `--memory`, `--kernel`, `--initrd`, `--kernel-cmdline`, `--bootloader`, `--device`, `--cloud-init`, `--pidfile`, `--restful-uri`, `--nested`. |
| `krunkit` | **broken** (checked earlier in the session; not re-checked): `dyld: Library not loaded: libepoxy.0.dylib` (via `libkrun-efi` 1.16.0) | Not usable until `libepoxy` is installed. An earlier statement that this machine could boot VMs "with `krunkit`" was wrong; only `vfkit` was verified. |
| `qemu-system-aarch64` | present, **not exercised** | UNKNOWN whether it can use the Hypervisor.framework accelerator here. |

**A spike guest now exists (RAN, 2026-12-20), not a production one.** No bootable guest was present at first. The spike used Alpine's unmodified virt kernel (extracted from its EFI zboot wrapper) and a 1.4 MB busybox initramfs; `vfkit` booted it and a console agent ran `true`. Choosing and building the real guest (root filesystem, exec agent, workspace share) is still undecided and is not part of the spike. In the 420 ms X2 figure, about 300 ms was VM create and teardown with no guest work (a separate run with no kernel), so a lighter guest would not change the order of magnitude.

Proposed launcher stance: **`vfkit` for the macOS adapter, behind the `ExecutionBackend` trait, declared per adapter** (ADR 0086 Amendment 2026-12-11: "the host is declared per adapter"). A Linux KVM adapter (Firecracker or Cloud Hypervisor) is a second adapter. ADR 0086 says a second adapter is built "only if it exposes a gap". `vfkit` is a Go binary, so it is an operator-installed dependency, the same posture as the `isobox` adapter.

## 6. Host to guest: the part with no precedent

How argv, env and the workspace get in, and stdout, stderr, exit code and outputs get out:

- **Control channel: virtio-vsock.** **RAN:** `vfkit --device virtio-vsock,port=1024,socketURL=/tmp/x.sock,listen` is accepted as a device type (an invented type, `nosuchdevice`, is rejected with "unknown device type"), and `virtio-fs,sharedDir=...,mountTag=...` and `virtio-blk,path=...` likewise. The probe used a deliberately missing kernel path, so each run failed at `open /nonexistent` before booting: it shows the three device **names and option keys parse**, and shows nothing about whether they **work**. **UNKNOWN:** vsock throughput and latency, virtiofs read-only enforcement, and whether `socketURL` plus `listen` is the direction this design needs (host listening vs guest listening). A small guest agent listens on a vsock port and speaks a request/response protocol. A network port is the alternative and widens the guest's attack surface.
- **Workspace in:** a read-only virtiofs share of a **staged copy** of the inputs (ADR 0007 / safeguard 1: never mount the main tree read-write). The `InputSet` is on the request (`inputs: Option<InputSet>`). The X4 gate (workspace in at most 2 times B0c) measures exactly this.
- **Outputs out:** the agent returns the declared `OutputSpec` paths over vsock. The host, not the guest, decides what reaches the working tree, through the verification gate (ADR 0053).
- **Streaming:** the agent frames stdout and stderr and the launcher turns frames into `ExecutionEvent`s, so `next_event` is a real stream and not a poll of a file (the E2B adapter had to poll files because its SDK could not stream).

This section is the most speculative. It is a sketch to be proven by a spike, not a design the evidence supports.

## 7. Safeguards, restated for this launcher

1. **Isolation.** Guest sees a staged read-only share, writes to a scratch disk that is deleted with the VM. No host mount is read-write. Egress is off by default and measured by X7.
2. **Authority.** The host owns job status, budget and acceptance. A VM's exit code is a report, as a CI status is (ADR 0053): it is never a `CheckObservation` and cannot settle acceptance.
3. **Recovery.** Section 4.

## 8. What this draft does not decide (needs the owner)

1. ~~A or B~~ **Decided: A** (owner, 2026-12-20).
2. **Guest image:** who builds the minimal Linux guest, and what goes in it. Blocks every gate.
3. **Capability flags** for optional checkpoint, fork and pause: ADR 0086's own open item. A launcher that only boots and runs does not need them.
4. ~~Whether to start with a spike~~ **Decided: yes, X2 and X3 only** (owner, 2026-12-20). **Result: measured, not a gate result.** X2 median 420 ms (launch to exit, upper bound, 30 of 30, busy host); X3 round trip median 0.53 ms (transport floor only, no adapter). See `docs/research/microvm-spike-x2-x3.md` for what the numbers do not show. The spike is not a backend: that boots `vfkit` with a stock kernel and measures only X2 (start) and X3 (exec overhead) through a hand-written guest agent, before any `ExecutionBackend` code. That is the cheapest way to learn whether 2.0 s is reachable, and it is the order the ADR already implies. A spike is not authorized by this draft.
5. **Host requirement:** macOS arm64 and `vfkit` only for now, with Linux/KVM deferred. ADR 0086 X0 currently FAILS on the Linux/KVM suite (`docs/research/microvm-v0.md:21`).
6. ~~The prototype crate~~ **Decided: deleted now** (owner, 2026-12-20). Reason it was deleted: Its stand-in types, lookalike `ExecutionBackend` trait, success-without-work `reattach`, `cancel`, `kill` and scaffold run, and its threshold checks are not evidence for any gate, and some would mislead a test. Nothing depends on it.

## 9. Limits of this draft

- No VM was started. Every timing in the ADR (2.0 s start, 250 ms exec overhead, 5 s cancel, 10 s kill) is untested here.
- The upstream `TrialVm` source was not read; section 3 relies on the repo's own research note's account of it.
- vfkit's `virtio-vsock`, `virtio-fs` and `virtio-blk` device names parse (section 6), but no VM was booted, so none of them is shown to work. The option set beyond the keys I tried was not read. Sections 5 and 6 may be wrong in detail.
- `qemu-system-aarch64` was not exercised.
- The 63 compiler warnings in `omp-exec-microvm` were not examined.
