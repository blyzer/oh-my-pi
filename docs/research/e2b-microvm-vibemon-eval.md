# E2B, MicroVM and Vibemon as execution backends for ADR 0052 P2 to P5 and ADR 0051 P3
Scope: ADR 0052 P2 to P5 and ADR 0051 P3 (owner roadmap, `docs/adr/TASKS.md:232-239`): what each phase needs from an execution backend, compared against E2B, MicroVM and Vibemon.
Status: research note. Nothing here is implemented or authorized. Section 6 records the owner's decisions of 2026-12-10 (Q2 to Q9); section 2.4 records the Vibemon licence reading. The ADR and ledger amendments that carry the decisions are in the same change. No code or setting was changed. No account was created, no money was spent, no E2B sandbox was started and no SDK was installed. V0 gate results are in `docs/research/microvm-v0.md`. TASKS.md line numbers in the decisions and amendments refer to `origin/omp2` at `2f12974cdc`, where P3 is line 238; the question text keeps its original citations.
Date: 2026-12-10
omp2 pin: `origin/omp2` at `9d0de5374a`. Every repo file cited below was read at `9d0de5374a` and is unchanged between that commit and the baseline. Citations are `path:line`.
OMP1 pin: `upstream/main` at `8113bb7815` (2026-12-02), read offline from the local `upstream` remote (`can1357/oh-my-pi`). Paths carry the `upstream:` prefix.
External pins: Vibemon `stencil-hq/vibemon` `main` at `748458de7633d6eb829ab774b2553e15db8bf90e` (2026-11-29), shallow clone read on 2026-12-10; paths carry the `vibemon:` prefix. The E2B documentation pages and the READMEs of `e2b-dev/infra`, `superradcompany/microsandbox`, `smol-machines/smolvm` and `CelestoAI/SmolVM` were fetched on 2026-12-10 and are not commit-pinned. Source URLs are listed at the end under keys such as [E2] and [V2].
Evidence keys:
- **OBSERVED**: read in this repo, in the OMP1 tree, in the pinned Vibemon checkout, or fetched from a named URL on 2026-12-10.
- **INFERENCE**: the author's reasoning from observed facts. Every fit verdict, rating and estimate is an inference.
- **UNVERIFIED**: no source read or run confirmed it, or the claim rests on the absence of a hit.

## 0. Scope, how the request was read, and what is not new
- **The phases.** ADR 0052 itself defines only P0 (`docs/adr/0052-one-executor-contract.md:28`) and P2 (`:14`). The P-numbers are the owner roadmap of 2026-11-12 recorded in `docs/adr/TASKS.md:232-239`: P2 router, assignment layer and native OMP2 as an executor (`TASKS.md:236`); P3 concurrent ADW driver, isolated workspaces and integration conflict detection (`:237`, ADR 0007 amendment at `docs/adr/0007-subagent-filesystem-isolation.md:75-86` and ADR 0051); P4 independent verdicts and native verification (`:238`, ADR 0053 and ADR 0039 Part D); P5 factory API over `omp-rpc` and `omp-sdk`, "not designed beyond ADR 0039 Part A" (`:239`).
- **"ADR 0051 P3" is the same roadmap P3.** ADR 0051 has no section called P3. It defers concurrency to roadmap P3 (`docs/adr/0051-durable-resumable-adw-runs.md:59`, `:68`, `:103`). It gets its own lens in section 2.2 because its need (durable recovery of concurrently dispatched effects) differs from ADR 0007's (isolation).
- **"MicroVM" is read as the generic `MicroVmBackend` category** of the ADR 0052 guide (`0052:40-67`, `TASKS.md:242`) with the two later candidates the guide names, SmolVM and Microsandbox (`0052:40-52` diagram), not as one product. This reading is UNVERIFIED; see Q1.
- **Not redone here.** ADR 0070 D5 proposed the V0 spike gates X0 to X9 (`docs/adr/0070-platform-sandbox-ci.md:80-95`). O9 and O10 were answered on 2026-12-03 with the recommendation accepted (`0070:153-154`). O9's recommendation concerns how a VM-backed view is requested (keep the view, put any VM beneath an environment target); whether the D5 numbers were ratified as written is not clear from the text read, so it is UNVERIFIED. O10 lets the adapter use a Vibemon-specific call if X8 cannot pass otherwise. V0 runs only after a reopen trigger (`0070:67`, D4: S, H or I). Vibemon and E2B facts read on 2026-11-14 are in `docs/research/platform-sandbox-ci.md:180-190`.
- **What this note adds.** (a) What each phase needs from a backend (section 2.2). (b) A refresh of the E2B and Vibemon facts at 2026-12-10, and a check of the 2026-11-14 figures (section 2.3). (c) The OMP1 side beyond `vmon.ts` that ADR 0052 lists as unread (`0052:13`, `TASKS.md:243`), read only in part (section 2.3 and section 7).

## 1. Study
An execution backend runs one unit of work away from the caller's process and returns events and a result. OMP2 has local, SSH and REAPI backends. The owner roadmap wants a VM-grade backend for isolated parallel workspaces (P3), leased fleet workers (P5) and a stronger boundary for checks (P4). OMP1 already drives Vibemon microVMs for Terminal-Bench trials (`upstream:packages/metaharness/src/tb/vmon.ts`) and runs its CI on Vibemon. E2B is the hosted sandbox service whose API Vibemon implements; the E2B SDKs work against Vibemon unmodified per its README ([V1], `README.md:7-12`).

## 2. Inventory
### 2.1 What omp2 has today (OBSERVED unless marked)
- `ExecutionBackend` has `id`, `capabilities`, `start` and `reattach`; `ExecutionRun` has `next_event`, `cancel` and `detach`; dropping an undetached run cancels it (`crates/exec/src/backend.rs:139-177`). The trait is `Clone` and its methods return `impl Future`, so it is not dyn-compatible (INFERENCE from the signatures).
- `BackendCapabilities` declares `platforms`, `needs`, `max_timeout`, `action_cache`, `cancel`, `resume`, `max_blob_bytes`, `warm_caches` and `enforced: Posture` (`backend.rs:47-70`). There is no field for checkpoint, fork, pause, status or artifact transfer. What `Posture` covers was not read (UNVERIFIED).
- `ExecutionRequest` is "one unit of execution: a whole command over a captured working tree" with `argv`, `cwd`, `env` and `inputs` (`crates/exec/src/request.rs:152-175`), so a guest command is expressible; the captured input set is the workspace.
- `ExecutionEvent` is `Queued`, `Uploading`, `Accepted` (handle), `Executing`, `Output` and `Settled`; `Output` is documented "local backends only" (`crates/exec/src/result.rs:175-215`). Live output from a remote VM is outside today's contract.
- Backends: `LocalBackend` (`crates/exec-local/src/lib.rs:65`), `SshBackend` (`crates/exec-ssh/src/lib.rs:60`), `ReapiBackend` (`crates/exec-reapi/src/execute.rs:311`), plus `DelegatedBackend` (`crates/driver/src/delegated_backend.rs:215`) and `ComposedBackend` (`crates/driver/src/exec_composer.rs:457`). No Vibemon or E2B adapter exists (`TASKS.md:243`).
- ADW offloads `just` recipes through exec only, per `0070:174` (it cites `crates/driver/src/adw/remote.rs:83-90`; not re-read here). A whole phase in a VM is not expressible through exec today.
- No hook for an extension to register an execution backend was found in `crates/ext` or `crates/envd/src`. UNVERIFIED (absence). ADR 0052 D8 assumes the extension point exists (`0052:34`).

### 2.2 What each phase needs from an execution backend
Needs, with their basis:

| ID | Need | Basis |
| --- | --- | --- |
| N1 | Lifecycle: create, exec, stream, cancel, status, reattach, teardown | `0052:58` (minimum production contract); `backend.rs:139-177` |
| N2 | Artifact transfer in and out: file, directory, read file | `0052:56-58` (gap list); `upstream:.../vmon.ts:253-305` |
| N3 | Arbitrary guest command with cwd, env and timeout | `request.rs:152-175`; `vmon.ts:239-250` |
| N4 | Isolated workspace; never a writable mount of the real tree; changes return as a patch OMP applies | `0052:61`; `0007:79-80` |
| N5 | Many concurrent sandboxes | `0007:81`; X9 at `0070:93` |
| N6 | Durable identity: VM id journaled before dispatch; reattach after a coordinator restart; a lost VM settles as `EffectsUnknown` | `0052:63`; `0051:30`, `:32`; `0039:366-390` |
| N7 | Confinement advertised, then verified, including network egress | `0052:36` (D9); `backend.rs:47` (`enforced`); X7 at `0070:91` |
| N8 | Inference reaches the host or coordinator gateway with no credential in the guest | `0039:149-151` (K2); `0039:443` (B8); `vmon.ts:308-315`; X8 at `0070:92` |
| N9 | RPC stdio transport to an OMP running in the guest | `0052:34` (D8 item 2); `vmon.ts:317-329` |
| N10 | VM-time cost and quota accounting | `0039:443` (B8); `0052:67` |
| N11 | Optional, declared and never assumed: checkpoint, restore, fork, pause and resume; a backend without it is refused for that assignment | `0052:20` (D2), `:58` |
| N12 | Frozen, reproducible environment and evidence capture (exit status, output, digests) for checks | `0053:19`, `:23`, `:31`; `TASKS.md:238` |
| N13 | Host requirements, CI coverage and vendor health | `0052:67`; X0 at `0070:84` |

Needs by phase (R required, O optional, - not needed; INFERENCE from the sources above):

| Phase | N1 | N2 | N3 | N4 | N5 | N6 | N7 | N8 | N9 | N10 | N11 | N12 | N13 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P2 router and assignment | - | - | - | - | - | - | R | - | - | - | O | - | - |
| P3 isolation lens (ADR 0007) | R | R | R | R | R | R | R | - | O | O | O | - | R |
| P3 durability lens (ADR 0051) | R | O | O | O | R | R | O | - | - | O | O | - | - |
| P4 verdicts and native checks | R | R | R | R | O | O | R | - | - | - | - | R | R |
| P5 factory API and fleet | R | R | R | R | R | R | R | R | R | R | O | - | R |

Per-phase notes:
- **P2.** The router needs a declared capability set it can match exactly and refuse on (`0052:18` D1, `:20` D2) and a record of which sandbox it relied on (`0052:36` D9, `:83`). The P2 acceptance test runs the same workload on native OMP2 and on one delegated ACP agent with no workflow edit (`0052:88`); it involves no sandbox backend. P2 does not wait on E2B, MicroVM or Vibemon (INFERENCE).
- **P3, isolation lens.** ADR 0007 already ships a copy-on-write workspace per subagent with per-file reflink and a copy fallback (`0007:89`). The amendment wants each concurrent phase in its own workspace, a base manifest digest per view so a patch applies only to a generation it can be checked against, and conflicts reported, not resolved (`0007:79-81`). A VM is an alternative isolation backend beneath that view (`0007:83` and O9 at `0070:153`); the local view is the baseline it must beat. ADR 0070 X4 and I1 to I3 encode that comparison (`0070:88`, `:97-100`).
- **P3, durability lens (ADR 0051).** A `dispatch` entry is committed before the phase starts (`0051:30`). A phase with a `dispatch` and no `settle` is uncertain, never accepted and never silently retried (`0051:32`). A declared effect needs a reconciler that answers `Happened`, `NotHappened` or `Unknown` (`0051:99`). For a VM this means create-with-a-caller-chosen-key, so a retry cannot launch a second VM, and a way to ask "does this VM exist and what is it doing". When phases run concurrently a settle names its dispatch in `by` (`0051:103`); that is driver work and does not depend on the vendor.
- **P4.** Required checks are deterministic gates no model can overrule (`0053:19`). A judge has read-only authority and cannot write (`0053:23`). The executor reports evidence and ADW decides (`0053:31`, `0052:24`). Native verification already has its own path: `TASKS.md:238` records S1 to S3, an opt-in frozen-source provider (S4) and a Linux Bubblewrap proof, with macOS admission requiring scoped native execution enforcement before PASS. A Linux guest on an Apple-silicon Mac is not macOS (`0070:44`), so a MicroVM cannot supply that macOS enforcement (INFERENCE; Q7).
- **P5.** K2 puts kernel, envd and sandbox on the worker with inference through the coordinator's gateway (`0039:149-151`). Workers dial out (`0039:395`), hold a lease `{worker_id, lease_gen, deadline}` (`:366`), renew by heartbeat against coordinator-monotonic TTLs (`:383`), and a result or renewal with a stale `lease_gen` is refused (`:387`). An expired lease requeues the item at the same attempt with a new `lease_gen` (`:390`). INFERENCE: a worker VM that is paused past its TTL cannot heartbeat; when resumed its result is refused. Pause and resume are therefore compatible with leases but give no benefit unless the TTL exceeds the pause (Q9). A worker needs outbound reach to the coordinator, so "network blocked" cannot be the posture; it must be an allowlist to the coordinator and gateway (N7 and N8).

### 2.3 Candidates: what was read on 2026-12-10
**OMP1 side (OBSERVED; read, not run).**
- `upstream:packages/metaharness/src/tb/vmon.ts` (349 lines, read in full) wraps one persistent Vibemon microVM per trial (`TrialVm`, `:179`). It imports the **Vibemon SDK** `@stencil-hq/vibemon` (`:4`; `upstream:packages/metaharness/package.json:41`, `^0.3.2`), not the E2B SDK. Create: image, cpus, memory, disk, timeout, arch, `allow_host_gateway: true`, `block_network: false`, command `sleep infinity` (`:201-223`); poll until running (`:66-78`); `exec` through `sh -c` with env, workdir and timeout, base64 results (`:239-250`); `copyTo` streams into `cat >` (`:253-266`); `copyDirectory` streams a gzip tar into `tar xzf` (`:269-277`); `readFile` uses `cat` with exit 44 for "missing" (`:298-305`); `startGateway` calls `sandbox.hostGateway(localUrl)` (`:308-314`); `rpcTransport` adapts a streaming exec to the OMP RPC client (`:114-175`, `:317-329`); `rm` closes the gateway, then removes, then stop-and-remove as fallback (`:333-348`). The client request deadline is 3 hours (`:12`: `3 * 60 * 60` seconds).
- `git grep` for pause, resume, fork, snapshot, template and checkpoint in `upstream:packages/metaharness/src` returns no hit. OMP1 trials prove create, exec, stream, copy, gateway and remove. They do not exercise N11, so OMP1 gives no precedent for the optional capabilities.
- `upstream:packages/metaharness/src/tb/trial.ts` boots the VM (`:105`), starts the gateway (`:119`), builds the RPC transport (`:130`) and copies the tests directory (`:210`). Only grep hits and an excerpt of it were read. `runner.ts` (1799 lines), `agent.ts`, `cli.ts` and `compaction/trial.ts` (which has its own `startGatewayTunnel`, `:256`, `:651`) were not read beyond grep hits.
- OMP1 also runs CI on Vibemon (`upstream:infra/docs/01-vmon-runners.md`, `02-omp-ci-template.md`): one sandbox per queued job with a just-in-time runner, killed when the job ends; sizes from `vmon-small` (2 vCPU, 4 GiB) to `vmon-xlarge` (16 vCPU, 32 GiB). The warm `omp-ci` template is built with the **E2B Python SDK** (`upstream:infra/vmon/omp_ci_template.py:3`, `:258`, `:311`, `:317`; `e2b>=2.20.3,<3`, `Template.build`) with `E2B_API_URL` pointed at the Vibemon API, and jobs fork the snapshot (`runs-on: vmon-large/from=omp-ci`, built at 8 vCPU and 16384 MB). This is OMP1-side evidence that the E2B SDK's template build and snapshot-fork work against Vibemon in production CI. I did not run it.

**E2B (docs fetched 2026-12-10).** The 2026-11-14 facts still hold, and two items are new.
- Pause and resume timings are confirmed on the persistence page: "Pausing a sandbox takes approximately **4 seconds per 1 GiB of RAM**" and "Resuming a sandbox takes approximately **1 second**" ([E2] `:540-541`, under "Pause and resume performance"). ADR 0070 X2 cites the 1 s resume figure correctly (`docs/adr/0070-platform-sandbox-ci.md:86`). Both are vendor-stated for E2B Cloud; no run measured them, and X2 and X3 still need a measurement on Vibemon. The only start figure found besides that is a vendor claim that a template snapshot loads "in ~80ms" ([E11], `how-it-works.md:25-28`), also unmeasured.
- E2B documents forking (one call; the original is paused and resumed and active connections drop, [E3] `:9-12`, `:29`), one-to-many snapshots (templates need envd v0.5.0 or later, [E4] `:16`), auto-resume, a filesystem-only pause mode, and paused retention (a paused sandbox is kept indefinitely unless a retention of 1 hour to 100 years is set, [E2] `:13`, `:367-375`; SDK methods need `e2b` 2.67.0 or later).

**Vibemon (pinned checkout).**
- The pin is readable now (`748458de`, 2026-11-29); the 2026-11-14 note could not read one (`platform-sandbox-ci.md:182`). MIT, created 2026-06-26, 146 stars, latest release v0.4.1 (2026-10-28), last push 2026-11-29 (GitHub API). The contributors API lists `can1357` with 506 contributions and two others with one each. `can1357` also owns the OMP1 upstream repo (the `upstream` remote). This is a fact about concentration and relatedness, relevant to the lock-in concern in X0 (`0070:84`).
- `vibemon:docs/src/reference/e2b-compat.md:23` still says "x86_64 image boot-smoked under QEMU only; Linux/KVM end-to-end not yet run". `docs/src/develop/cluster-verification.md:40-55` describes a Linux/KVM-in-Lima rerun procedure (a template build takes "about 6½ minutes under nested KVM", `:54`). Whether that procedure has been run and recorded was not verified. Last macOS/HVF run on 2026-10-12: Python 1444 passed, 8 failed, 34 skipped; JS 1006 passed, 2 failed, 36 skipped, then 1007 passed, 1 failed after a fix (`e2b-compat.md:156-161`).
- Create-with-key, connect-resumes and pause, fork and snapshot are routed (`e2b-compat.md:24`, `:46` `Idempotency-Key`, `:58`); cross-node resume needs an S3-compatible object store ([V1] `README.md:67-70`). Egress: a Linux transparent proxy with Host/SNI domain match; on macOS domains are admitted only on TCP 80 and 443 (`e2b-compat.md:143`). Guest kernel: the cloud-hypervisor kernel lacks nf_tables and Docker; the vmon kernel is the node default (`e2b-compat.md:23`).
- The **host gateway** is Vibemon-specific: `vmon.ts` uses it (`:201-224`, `:308-315`) and `vibemon:CHANGELOG.md:241-242` records `--allow-host-gateway` and the `HostGateway` API, but the README and the compat page do not list it. A grep of the pinned tree for host-gateway spellings returned only those two changelog lines; where it is implemented was not located (UNVERIFIED).

**Generic MicroVM runtimes (READMEs only; everything not listed is UNVERIFIED).**
- **Microsandbox** (`superradcompany/microsandbox`, Apache-2.0, last push 2026-12-10): local-first microVM runtime; fork and snapshot of live sandboxes ([M1] `:51`); Linux with KVM, macOS Apple silicon, Windows with WHP (`:127-129`); TypeScript, Python and Go SDKs (`:105-119`); `msb` CLI for sandboxes, snapshots, images and volumes (`:137`).
- **smolvm** (`smol-machines/smolvm`, Apache-2.0, last push 2026-12-10): "branchable microVMs" ([M2] `:21`); sub-second boot (`:47`); a Smolfile declares image, resources, ports, mounts and network policy (`:57`); in-process SDKs for Node, Python and Go with no daemon (`:64-70`); macOS, Linux, Windows (`:28-32`).
- **CelestoAI/SmolVM** ([M3], Apache-2.0 badge `:9`): Python 3.11 or later, QEMU on macOS (`:45`), about 500 ms start (`:20`), a usage-telemetry notice (`:77`). The GitHub API answered "Moved Permanently" for this path, so the repository has moved; the new location was not followed.
- "SmolVM" matches at least two projects (answered 2026-12-10 under Q1: the one meant is smol-machines/smolvm). ADR 0052 cites a SmolVM coding-agent example that mounts the host project read/write (`0052:61`, owner report, unchecked); which project that is was not determined (Q1).
- Streaming exec, cancel, reattach, egress enforcement, host gateway, artifact transfer and concurrency are UNVERIFIED for all three.

### 2.4 Vibemon licensing (read 2026-12-10 at `748458de`)
Read from the pinned checkout: `LICENSE`, `LICENSE-APACHE`, `THIRD-PARTY-NOTICES.txt` (7,620 lines), `README.md:158-161`, `spec/e2b/SOURCES.md`, `templates/SOURCES.md`, `about.toml`, `deny.toml`, and `docs/src/get-started/installation.md:23`. This states what the files say. It is not legal advice.
- **MIT:** first-party runtime and internal code, `Copyright (c) 2026 Stencil Labs, Inc.` (`LICENSE`).
- **MIT OR Apache-2.0:** the protocol, the generated API types and the Python, TypeScript and Go SDKs (`THIRD-PARTY-NOTICES.txt`, LICENSE SCOPE). `LICENSE-APACHE` is the full Apache-2.0 text.
- **Apache-2.0:** the E2B-derived specs, templates and provisioning scripts. Files under `spec/e2b/` are byte-for-byte copies of upstream `e2b-dev` repositories (`spec/e2b/SOURCES.md`), and E2B's copyright line there is FoundryLabs, Inc.
- **Rust dependencies** (`THIRD-PARTY-NOTICES.txt`, RUST DEPENDENCY LICENSES, generated by cargo-about). By my tally of that section, which I did not check against `Cargo.lock`: MIT 342 entries, Apache-2.0 27, Unicode-3.0 19, BSD-3-Clause 5, ISC 3, CDLA-Permissive-2.0 1 (`webpki-roots`) and zlib 1 (`foldhash`). No GPL, LGPL, MPL or AGPL crate appears. `deny.toml` allows only permissive licences and denies the rest. `vm-memory` is Apache-2.0 OR BSD-3-Clause (`vendor/vm-memory-0.17.1/Cargo.toml:27`); the notice takes the Apache-2.0 branch, as `about.toml` directs.
- **Native and vendored:** the libslirp Rust wrappers are MIT (vendored). The native libslirp library is BSD-3-Clause, supplied by the host and not bundled in release archives (notice, NATIVE AND VENDORED COMPONENTS). Its upstream licence text was not read.
- **Shipped UI and docs:** `@xterm/*`, React and scheduler are MIT. The mdBook runtime and default theme under `docs/book` are MPL-2.0, a file-level copyleft that reaches only those files.
- **Guest payloads, not host dependencies:** the guest kernels (built from Cloud Hypervisor's Linux tree, and the pinned test kernels) and BusyBox 1.35.0 are GPL-2.0-only. The Alpine minirootfs is a package aggregate, the Ubuntu images are package-specific, and EDK2/OVMF is BSD-2-Clause-Patent (EXTERNAL GUEST-ASSET PROVENANCE).

Implications (a reading of the licence texts):
1. **HTTP-only adapter.** An adapter that sends requests to an E2B-compatible endpoint, or calls the E2B SDK over the network, copies no Vibemon source. The MIT and Apache-2.0 notice duties attach to copies of the software, so such an adapter triggers neither.
2. **Vendored E2B specs.** If the adapter copies E2B spec files, it keeps their Apache-2.0 text and copyright, and takes them from the upstream `e2b-dev` repositories that `spec/e2b/SOURCES.md` names.
3. **Embedding or shipping Vibemon.** Shipping the `vmon` binary requires its MIT and Apache-2.0 notices; the release tarball already carries LICENSE, LICENSE-APACHE and THIRD-PARTY-NOTICES.txt. Shipping `vmon-assets-<arch>.tar.gz` also ships GPL-2.0 kernel and BusyBox payloads, which carry their own GPL-2.0 obligations. Neither is needed by an HTTP-only adapter.
4. **omp.** The omp repository is MIT (`LICENSE`, `Copyright (c) 2026 Stencil Labs, Inc.`). MIT and Apache-2.0 code can be adopted with notices kept. The GPL-2.0 and MPL-2.0 items do not enter omp through an HTTP API.
5. **Not checked.** The licence of the `e2b` SDK package itself (the notice covers only Vibemon's own SDK dependencies); Vibemon's contributor terms; trademark use of "E2B" and "Vibemon"; patent terms beyond the Apache-2.0 grant that the SDKs may carry.

## 3. Class
- **P2: b.** Not needed from a backend. The router needs a capability vocabulary and a mock backend, not a vendor.
- **P3 and P5: d.** Propose an E2B-API adapter behind `ExecutionBackend`, with vendor-specific calls (the Vibemon host gateway) behind a declared capability. A straight port of `vmon.ts` (class c) would bind omp2 to the Vibemon SDK; ADR 0070 O10 already allows a Vibemon-specific call only behind the adapter (`0070:154`).
- **P4: a for macOS, d for Linux-side checks only.** Native checks exist (`TASKS.md:238`); a MicroVM does not replace them and may only add a Linux boundary (Q7).

## 4. Research
### 4.1 Comparison against the needs
Ratings are INFERENCE from the cited facts. "Other" means Microsandbox, smolvm and CelestoAI/SmolVM together; most cells are UNVERIFIED because only READMEs were read.

| Need | E2B Cloud | E2B self-hosted (e2b-dev/infra) | Vibemon | Other MicroVM |
| --- | --- | --- | --- | --- |
| N1 lifecycle | Yes: create, connect, kill, set timeout, info ([E1] `:70`, `:133`); commands run, background, kill ([E7] `:7-8`). Command reattach after client loss: UNVERIFIED | Same API; orchestrator does create, pause, resume, kill, checkpoint ([E13] `:93`) | Yes: create, list, kill, timeout, connect, pause, fork, snapshot; envd process Start, Connect, SendInput, SendSignal ([V2] `:46-60`; [V2b]) | UNVERIFIED (CLIs and SDKs exist) |
| N2 artifacts | Yes: streamed single and multi-file write ([E8] `:36-51`); directory copy by tar over exec, as `vmon.ts:269-277` does | Same | Yes: envd filesystem service, upload and download ([V2b]); OMP1 uses exec streams | UNVERIFIED |
| N3 guest command | Yes | Yes | Yes (`vmon.ts:239-250`) | UNVERIFIED |
| N4 isolation | Own VM per sandbox ([E1] `:7`). No host mount seen in the pages read (absence). Source code leaves the host (INFERENCE) | One Firecracker VM per sandbox ([E13] `:45`); source stays in your infra | Own VM per CoW fork ([V1] `:10-12`). Host mounts: UNVERIFIED | smolvm Smolfile has mounts ([M2] `:57`); Microsandbox has volumes ([M1] `:137`); a writable host mount is refused by `0052:61` |
| N5 concurrency | Hobby 10, Pro 100 to 1,100 ([E5] `:23`) | Bounded by node capacity: UNVERIFIED | Team limits ([V2] `:88-89`); density unmeasured (X9) | UNVERIFIED |
| N6 identity, reattach | Sandbox id; `connect` resumes; paused kept until killed ([E2] `:13`, `:53-57`, `:89`). Idempotent create page is in the docs index, not read. Streams drop on pause and fork ([E3] `:29`); no single connection is guaranteed ([E6] `:14`) | Same | `Idempotency-Key` on create ([V2] `:46`); `connect` resumes ([V2] `:58`); process `Connect` reattach untested (X6) | Microsandbox saves and restores state ([M1] `:51`); rest UNVERIFIED |
| N7 egress | `allowInternetAccess`, `allowOut`, `denyOut` with IP, CIDR, domain ([E9] `:17-60`); no static egress IP ([E10] `:15`) | Per-sandbox nftables with SNI and Host domain lists ([E13] `:45`) | Linux proxy with domain match; macOS domains on TCP 80 and 443 only ([V2] `:143`); Linux e2e not run (`:23`). Enforcement: X7 not run | smolvm declares network policy ([M2] `:57`); enforcement UNVERIFIED |
| N8 inference path | No host-gateway concept in the pages read. Path would be guest egress to a reachable gateway URL under an allowlist with a lease token (INFERENCE). Optional SOCKS5 egress proxy ([E10] `:7-21`) | Same as Cloud | Host gateway exists but is Vibemon-specific, outside the E2B API (`vmon.ts:201-224`, `:308-315`; `CHANGELOG.md:241-242`) | UNVERIFIED |
| N9 RPC stdio | Feasible: background command with `stdin: true`, `onStdout`, `streamInput`; input stream closes after 60 s unless timeout 0; keepalive 50 s ([E6] `:14`, `:41-64`, `:100`) | Same | OMP1 proves it through the Vibemon SDK (`vmon.ts:114-175`, `:317-329`); through the E2B process service X1 and X6 are unrun | UNVERIFIED |
| N10 cost | Per second while running; stops on pause, kill or timeout; monthly spend limit; Pro base $150 per month ([E5] `:17`, `:79`, `:143`, `:156`). Per-second rates are in a calculator not read: UNVERIFIED | Infra cost; no meter | Self-hosted; no meter seen; admin team limits ([V2] `:88`) | Local; no meter |
| N11 optional | Yes: pause and resume of filesystem and memory, snapshot, fork ([E2], [E3], [E4]). Fork pauses the original and drops connections | Same runtime | Yes: pause, snapshot, restore, CoW fork ([V2] `:24`); cross-node resume needs S3 ([V1] `:67-70`). OMP1 trial code does not use them | Microsandbox fork and snapshot ([M1] `:51`); smolvm branch ([M2] `:21`) |
| N12 frozen env, evidence | Template kernel fixed at build ([E11] `:50-52`). Template identity by tag; digest identity UNVERIFIED | Same | Template tags; OMP1 rolls back by moving the `default` tag (`upstream:infra/docs/02-omp-ci-template.md` section 3), a tag not a digest (INFERENCE) | UNVERIFIED |
| N13 host, health | Account, key and spend needed. Hobby 1 h runtime and 10 concurrent; Pro 24 h ([E5] `:22-23`) | Apache-2.0, Go; needs Linux with KVM; Terraform for GCP, AWS and Azure; a single-host Embed ([E13] `:12`, `:33`, `:66-74`, `:108`) | MIT; Linux/KVM, macOS 15 or later/HVF (Linux guests), Windows/WHP VMM only (`platform-sandbox-ci.md:184`). Newest commit 11 days old. Single author. Linux/KVM e2e "not yet run" (`e2b-compat.md:23`) | Apache-2.0; active (last push 2026-12-10 for two of them) |

X0 (`0070:84`) asks for a commit at most 90 days old and a Linux/KVM suite reported as run. At 2026-12-10 the age part holds (11 days); the suite part does not hold on the compat page and is unverified from the rerun procedure.

### 4.2 Fit by phase (INFERENCE)
| Phase | E2B Cloud | E2B self-hosted | Vibemon | Other MicroVM |
| --- | --- | --- | --- | --- |
| P2 | Not needed | Not needed | Not needed | Not needed |
| P3 | Blocked on Q3 (source leaves the host) and Q4 (spend); API fits | Partial: needs a Linux KVM host and operating a cluster | Best candidate on features: fork from a warm template, no kernel boot; Linux guests only; N8 is Vibemon-specific; Linux/KVM unverified | UNVERIFIED; later adapters per `0052:65` |
| P4 | Partial at best (Linux boundary, N7 unverified) | Same | Same; macOS egress limits (`e2b-compat.md:143`) | UNVERIFIED |
| P5 | Partial: N8 needs a public or tunnelled gateway; no static egress IP | Partial | Partial: host gateway fits K2 only through the Vibemon-specific call | UNVERIFIED |

### 4.3 Options
| Option | Pros | Cons |
| --- | --- | --- |
| A. One E2B-API adapter behind `ExecutionBackend`, endpoint-agnostic; Vibemon first endpoint; Vibemon-only calls behind a declared capability | Matches `0052:65` step 3 and O10; OMP1 already uses the E2B SDK against Vibemon for templates; no spend; later endpoints (E2B Cloud, self-hosted E2B) cost no new adapter | Inherits Vibemon's maturity risk; the adapter still needs a contract that does not exist yet (gaps in section 5) |
| B. Port `vmon.ts` as a Vibemon-SDK adapter | Closest to a working reference | Binds to one single-author project and its SDK; class c |
| C. E2B Cloud only | No infra to run; documented limits and billing | Needs an account and spend (stop condition in `AGENTS.md`: credentials, keys, money); repo source leaves the host; no host gateway |
| D. Other MicroVM runtimes first (Microsandbox, smolvm) | Active, Apache-2.0, cross-platform, fork and snapshot claimed | Almost everything UNVERIFIED; `0052:65` puts them after the first adapter |
| E. No VM backend | P2 needs none; the local copy-on-write view and native checks exist (`0007:89`, `TASKS.md:238`) | Leaves P5 leased-worker isolation and a stronger P3 boundary unbuilt |

**Chosen (proposal for the owner): A, gated.**
1. P2 proceeds with no vendor decision. Do not hold it for this evaluation.
2. For P3 and P5, take the E2B API as the adapter interface and Vibemon as the first endpoint to evaluate. Do not run the V0 spike until a reopen trigger fires (`0070:67`); ask whether P3 or P5 is that trigger (Q2). **Decided 2026-12-10 (Q2): P3 and P5 are reopen triggers and the spike starts; see section 6.**
3. Do the spend-free steps now (section 5, items 1 to 3). They fix the contract gaps with a mock backend and need no vendor.
4. Treat E2B Cloud as a possible second endpoint, not the first, until Q3 and Q4 are answered.
5. Treat the Vibemon health gate X0 as the first thing the spike measures; its Linux/KVM half is the main open risk.

## 5. Next
- ADR: no new ADR from this note. Candidate amendments once the owner answers: the "Not yet specified" list in ADR 0052 (`0052:81-83`) and the D4 trigger in ADR 0070. The next free ADR number was not checked.
- Contract gaps surfaced for `0052:81-83`: (1) `ExecutionEvent::Output` is local-only (`result.rs:175-215`) while N9 needs live streaming from a VM; (2) no status query without an event stream; (3) `BackendCapabilities` has no checkpoint, fork or pause flag (`backend.rs:47-70`); (4) no artifact-transfer API, and `ExecutionRequest` carries a captured working tree (`request.rs:152-175`); (5) no extension registration hook for a backend was found and the trait is not dyn-compatible, so a Python or TypeScript adapter needs an in-tree bridge like `DelegatedBackend` (`delegated_backend.rs:215`); (6) create-with-key must be part of the contract to satisfy safeguard 3 (`0052:63`); (7) ADW offloads `just` recipes only (`0070:174`).
- Slices (defer detail to `omp-slice-plan`): (1) read the rest of the OMP1 metaharness (`runner.ts`, `agent.ts`, `cli.ts`) and map `TrialVm` to `start` and `reattach` (`0052:65` step 1); (2) a mock MicroVM backend in `omp-exec` tests that exposes gaps 1 to 6; (3) the V0 spike gates X0 to X9, only after a trigger and on hosts the owner supplies (`0070:80`).

## 6. Open questions for the owner
Each has a recommendation. Q1 was answered by the owner on 2026-12-10 and is recorded in the merged change that answers ADR 0052 Q1. Q2 to Q9 were decided by the owner on 2026-12-10; each decision is in bold after its question, and the question text is unchanged.
- **Q1. Which "MicroVM" and which "SmolVM"?** ANSWERED by owner 2026-12-10: MicroVM means Firecracker-style microVMs (the technology E2B uses); SmolVM is `smol-machines/smolvm`, recorded in ADR 0052 ("Names", line 42). Sources: `smol-machines/smolvm` README and `e2b-dev/infra` README, fetched 2026-12-10. Is MicroVM the generic `MicroVmBackend` category of ADR 0052, and is the SmolVM in `0052:61` `CelestoAI/SmolVM` or `smol-machines/smolvm`? Recommendation: generic category; name the project in the ADR.
- **Q2. Is P3 or P5 a V0 reopen trigger?** ADR 0070 D4 lets V0 run only on trigger S, H or I (`0070:67`). Recommendation: decide explicitly; until then no spike. **DECIDED by the owner 2026-12-10: YES.** P3 and P5 are V0 reopen triggers (trigger P, added to ADR 0070 D4 by its Amendment of 2026-12-10), and the V0 spike starts now. Results: `docs/research/microvm-v0.md`.
- **Q3. May repo source leave the machine for a third-party sandbox?** Needed before E2B Cloud is a P3 or P4 option. Recommendation: no, until stated otherwise. **DECIDED by the owner 2026-12-10: NO.** Repo source may not leave the machine for a third-party sandbox, so E2B Cloud is not a P3 or P4 option.
- **Q4. Spend.** E2B Pro has a $150 per month base and the Hobby tier a one-time $100 credit ([E5] `:17-18`). Recommendation: no spend; Vibemon on owner-supplied hosts only. **DECIDED by the owner 2026-12-10: no spend** (the recommendation): Vibemon on owner-supplied hosts only.
- **Q5. Adapter language and placement.** ADR 0036 makes extensions Python-only; the E2B SDK has a Python client; `vmon.ts` uses a TypeScript SDK; no registration hook was found. Recommendation: Python adapter over the E2B API with an in-tree bridge, after a hook decision. **DECIDED by the owner 2026-12-10: build the Python adapter over the E2B API.** Another agent builds it; it is not part of the V0 spike or of the change that records this decision. The recommendation's qualifiers (an in-tree bridge, after a hook decision) were not restated by the owner and stay open (`0052:81-83`, ADR 0070 O11).
- **Q6. Is the Vibemon coupling acceptable?** One author, also the owner of the OMP1 upstream; Linux/KVM unverified; ADR 0070 X0 already names lock-in risk. Recommendation: accept only behind the E2B-API adapter with X0 measured first. **DECIDED by the owner 2026-12-10: YES, acceptable only behind the E2B-API adapter, with X0 measured first.** X0 is the first gate of the V0 spike; see `docs/research/microvm-v0.md`.
- **Q7. Can a MicroVM count as scoped native execution enforcement for P4 macOS admission (`TASKS.md:238`)?** Recommendation: no, a Linux guest is not macOS. **DECIDED by the owner 2026-12-10: NO.** A MicroVM cannot count as scoped native execution enforcement for P4 macOS admission (a Linux guest is not macOS); it may add a Linux-side boundary only.
- **Q8. Who runs X1 to X9, and on which hosts?** `0070:80` says hosts the owner supplies; this note had none. **DECIDED by the owner 2026-12-10:** the hosts are this Mac (Apple silicon, HVF) and agent-run experiments. There is no Linux/KVM host, and that gap is recorded: `0070:80` asks for one Linux host with `/dev/kvm` and one Apple-silicon Mac running the same Vibemon commit, so the V0 spike cannot complete on this Mac alone (ADR 0070 Amendment; `docs/research/microvm-v0.md`). **Amended 2026-12-11:** V0's first adapter is Apple `container` on this Mac, which needs no Linux/KVM host; the Linux/KVM half stays a later adapter (ADR 0070 Amendment, 2026-12-11).
- **Q9. Pause for leased workers.** Accept that a worker resumed after its lease expired has its result refused (`0039:387-390`), or require the lease TTL to exceed any pause? Recommendation: do not use pause for leased workers in v1. **DECIDED by the owner 2026-12-10: do not use pause for leased workers in v1.** Pause is not used for leased workers in v1. The stale-`lease_gen` refusal of `0039:387-390` stands unchanged; ADR 0039 Amendment (2026-12-10) records this.

## 7. Limits of this note
- Read-only research. Nothing was run against E2B, Vibemon or any MicroVM; no sandbox, account, key or SDK. Public docs, GitHub pages and the GitHub API were read without authentication. A shallow clone of `stencil-hq/vibemon` was made under `/tmp`, outside this repo.
- E2B per-second rates, the E2B idempotent-create page, command reattach, the sandbox list and connect pages, Volumes and the per-endpoint API rate limits were not read. The Vibemon docs were read through the README, the compat page, the cluster-verification page and greps, not in full. `e2b-dev/infra` and the three other READMEs are not commit-pinned.
- OMP1 `runner.ts`, `agent.ts`, `cli.ts` and most of `trial.ts` were not read, so `TASKS.md:243` remains open in part.
- 2026-12-10: the section 6 decisions and section 2.4 were recorded after the read above. The V0 gates (X0 and the host probe H0) ran afterwards; results are in `docs/research/microvm-v0.md`, not in this note.

## Sources
- [E1] https://docs.e2b.dev/sandbox.md
- [E2] https://docs.e2b.dev/sandbox/persistence.md
- [E3] https://docs.e2b.dev/sandbox/fork.md
- [E4] https://docs.e2b.dev/sandbox/snapshots.md
- [E5] https://docs.e2b.dev/billing.md
- [E6] https://docs.e2b.dev/commands/streaming.md
- [E7] https://docs.e2b.dev/commands/background.md
- [E8] https://docs.e2b.dev/filesystem/upload.md
- [E9] https://docs.e2b.dev/network/internet-access.md
- [E10] https://docs.e2b.dev/network/byop.md
- [E11] https://docs.e2b.dev/template/how-it-works.md
- [E13] https://github.com/e2b-dev/infra (README, main, unpinned)
- [V1] https://github.com/stencil-hq/vibemon at 748458de7633d6eb829ab774b2553e15db8bf90e, `README.md`
- [V2] same pin, `docs/src/reference/e2b-compat.md`; [V2b] the same page's filesystem and process rows (`:46-60` and the surrounding table); `CHANGELOG.md`; `docs/src/develop/cluster-verification.md`
- [M1] https://github.com/superradcompany/microsandbox (README, default branch, unpinned)
- [M2] https://github.com/smol-machines/smolvm (README, default branch, unpinned)
- [M3] https://github.com/CelestoAI/SmolVM (README, default branch, unpinned)
