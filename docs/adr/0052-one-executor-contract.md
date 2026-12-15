# 0052. One executor contract: native OMP2, delegated agents and external harnesses

Status: proposed (decision); implementation partially implemented, see "Status in omp".
Date: 2026-11-12
Area: runtime

## Context

- The delegated boundary exists. `DelegatedExecutor` and `DelegatedSession` (`crates/contract/src/delegated/executor.rs:123,156`) open sessions, stream events, resolve permissions and interrupt. `Capabilities` names an executor, its mode, supported CLI versions, a feature set and "the exact policies this executor can enforce"; a requested policy is accepted only if listed verbatim, with no "closest stricter" fallback (`crates/contract/src/delegated/capability.rs:140-160`).
- It is not connected to normal work. `ExecutorRegistry` and `run_delegated_turn` are defined in `crates/driver/src/delegated_host.rs:131,338`; a search of `crates` finds no use of `ExecutorRegistry` outside that file and no caller of `run_delegated_turn` outside it. No scheduler, `task` dispatch or ADW phase reaches a delegated executor. Roadmap item P0 (owner, 2026-11-12) is exactly this wiring.
- ADW selects a model per phase but no executor. Every model phase uses the one selector the run resolved ("explicit `--model`, then `ai_model`, then `@smol`" per the doc comment on `model_phase_selector`, `crates/driver/src/adw/production.rs`). A phase always runs a native OMP2 child kernel (`run_child`).
- Vendor integration is already decided elsewhere: ADR 0043 (ACP client with launch profiles, amended 2026-10-20 and 2026-11-11), ADR 0049 (vendors are extensions; the Codex app-server adapter is a recorded exception) and `docs/design/acp-extension-profiles.md` (merged as PR #591), which covers the extension-declared profile manifest, A2A, MCP-server-as-agent and Agent SDK as shims. This record does not redo that. It adds the missing layer above it.
- OMP1 has a Vibemon integration at `packages/metaharness/src/tb/vmon.ts` that adapts Vibemon sandbox commands and guest processes to the OMP metaharness interface (owner-stated, 2026-11-12; read in upstream can1357/oh-my-pi, 349 lines, on 2026-11-12). It defines `TrialVm`, one persistent Vibemon microVM per Terminal-Bench trial: it boots an OCI image, runs captured commands (`exec` with timeout, env and cwd), copies files and directories in (`copyTo`, `copyDirectory`), reads a guest file (`readFile`), attaches a host gateway so the guest can reach a host-local HTTP target (`startGateway`, used for inference), builds an RPC transport that runs the agent in the guest over a streaming exec and adapts it to the OMP RPC client (`rpcTransport`), and removes the sandbox (`rm`). The rest of the metaharness (its adapters and runner) was not read. OMP2 has `omp-exec-local`, `omp-exec-ssh` and `omp-exec-reapi` plus `omp-sandbox`, and no Vibemon adapter (a search of crates, docs, extensions, scripts and the justfile finds no mention).
- Owner roadmap P2: run the same workload through two harnesses without rewriting the workflow.

## Decision

**D1. A phase does not name a vendor.** A phase declares what it needs: the capabilities (today's `Feature` variants: `Resume`, `Interrupt`, `Permissions`, `StreamingText`, `ToolEvents`, `UsageReporting`, `WorkingDirectoryInheritance`; additions such as subagents, filesystem isolation and model selection are proposed, and `FeatureSet` is a `u8` with room for one more bit, so adding them widens it, a change to the delegated contract the owner should see), the policy it requires (a `DelegatedPolicy`: sandbox, network, approval, matched verbatim), a budget and acceptance criteria. A router picks an executor that satisfies all of it.

**D2. The router refuses; it never weakens.** If no executor satisfies the required policy, the assignment is rejected or routed to another executor. It is never run with a weaker policy. This keeps the existing exact-match rule of `Capabilities`.

**D3. Assignment and outcome types (design sketch, owner's, adopted as a starting point).** A `WorkAssignment` carries work item, phase, attempt, executor, workspace reference, acceptance criteria, budget and policy. An executor is `NativeOmp` or `Delegated(ExecutorId)`. A `WorkOutcome` is `Accepted(EvidenceBundle)`, `Rejected(VerificationFailure)`, `NeedsHuman(ApprovalRequest)`, `Cancelled` or `Uncertain(RecoveryReference)`. Names are provisional; the existing `delegated` contract keeps its types and gains these as a layer, so only the `FeatureSet` widening in D1 changes an existing type.

**D4. The executor reports evidence; ADW decides.** An executor never marks its own work accepted. Acceptance is decided by ADW from deterministic checks and an independent verdict (ADR 0053).

**D5. Native OMP2 is an executor.** The existing child-kernel path (`run_child`) becomes the `NativeOmp` implementation behind the same interface, so a workflow can move a phase between native and delegated without edits.

**D6. Wire production first (P0).** Before any new vendor work: connect `ExecutorRegistry` and `run_delegated_turn` to one production path (the `task` dispatch and an ADW phase), and prove it with one real Codex task that streams, cancels, keeps its journal and enforces permissions.

**D7. Protocols are transports, not executors.** ACP (stdio) is the default transport for vendor agents, per ADR 0043. A2A, MCP-server-as-agent and Agent SDK bridges stay shims in v1, per the profile design §3. A native A2A or MCP executor is considered only when the three criteria in that design (§3.6) are met. The Codex app-server adapter stays a recorded exception with its two exits. Vendor profiles (Claude, Cursor, Devin, DeepSeek harness, Grok, Antigravity and others) are extension data under the design's `delegated-agents` manifest, not new Rust code in core.

**D8. External harness means two things, and both get an extension point.**
1. *Harness as executor:* a third-party agent harness OMP drives (D7).
2. *Harness as host:* an outside runner (a benchmark or evaluation harness, the OMP1 "metaharness") that drives OMP and supplies its sandbox. The OMP2 surface is the SDK and RPC (`omp-sdk`, `omp-rpc`, `omp-serve`) plus an execution-backend extension point (`omp-exec`). A sandbox provider such as Vibemon is an execution backend extension that maps sandbox commands and guest processes onto `omp-exec`, under ADR 0049; `vmon.ts` is its reference. Vibemon (`stencil-hq/vibemon`) is, per its README, a KVM and HVF microVM platform that speaks the E2B API, forks each sandbox copy-on-write from a template snapshot, and can pause a sandbox to disk and resume it on another node (external source, fit unverified). That makes it a candidate for the isolated-workspace and leased-worker needs of ADR 0007 and ADR 0039 as well as for evaluation hosts. A lighter option for the isolated workspace alone is `stencil-hq/ovnfs` (copy-on-write checkouts, diff and three-way apply; see the ADR 0007 amendment). From `vmon.ts` the shape of such an adapter is: a sandbox lifecycle (create, exec, copy in, read file, remove), a host gateway so the sandboxed OMP reaches inference on the host (this is the same idea as ADR 0039's K2, where the worker's kernel reaches inference through the coordinator's gateway), and an RPC stdio transport to the OMP inside it. In OMP2 these map to an `omp-exec` backend extension, the 0039 gateway, and `omp-rpc`. Reading the rest of the metaharness is still needed before fixing the interface.

**D9. Capability negotiation is advertised, then verified.** An advertised capability is not proof of confinement. The documented case: Grok's built-in sandbox may continue without enforcing the requested confinement. The router therefore treats a delegated executor's own sandbox as unverified unless OMP enforces confinement itself (for example by running the child inside `omp-sandbox`), and records which it relied on in the assignment.

**D10. Authority never escalates through delegation.** A child executor receives the parent's effective authority or less, and its budget is carved from the parent's (budgets are hierarchical across goals, workflows, subagents and external harnesses).

## Implementation guide: a MicroVM execution backend (owner-supplied recommendation, 2026-11-12)

This section records the owner's recommended direction as a guide for the harness-as-host and sandbox work in D8. **Names (owner answer, 2026-12-10).** MicroVM means Firecracker-style microVMs, the technology E2B uses. SmolVM means [smol-machines/smolvm](https://github.com/smol-machines/smolvm) (Apache-2.0; its README, fetched 2026-12-10, describes "Branchable microVMs for AI agents"). It does not mean CelestoAI/SmolVM, a different project. Verified from sources on 2026-12-10: the E2B Runtime README (`github.com/e2b-dev/infra`) describes E2B as running on "Firecracker microVMs", and the Firecracker README (`github.com/firecracker-microvm/firecracker`) describes Firecracker. Not verified: the coding-agent example that mounts the host project read/write (line 61), and the vendor facts for Microsandbox and Vibemon. The vendor facts (SmolVM, Microsandbox, Vibemon behavior) come from the owner and were not checked here, except where marked as read. It is a proposal; the open items must be settled before code.

**Shape.** One generic MicroVM capability behind the execution contract, with vendors as adapters:

```
OMP2 Factory / ADW
      v
ExecutionBackend            (crates/exec/src/backend.rs)
  +-- LocalBackend, SshBackend, ReapiBackend      (existing)
  +-- MicroVmBackend                              (proposed)
        +-- E2B/Vibemon adapter                   (implement first)
        +-- SmolVM adapter, Microsandbox adapter  (later, to test the contract)
```

**What already exists.** `ExecutionBackend` has `start` and `reattach`; `ExecutionRun` has a streamed `next_event`, `cancel` and `detach` (dropping an undetached run cancels it); `BackendCapabilities` is where optional behavior is declared (read at `crates/exec/src/backend.rs:139-175`). So creation, execution, streaming, cancellation, reattachment and teardown already have a home. Gaps to specify: **status** (a query without an event stream), **artifact transfer** in and out of the guest (the `vmon.ts` `copyTo`, `copyDirectory`, `readFile` shape), and whether `ExecutionRequest` can express an arbitrary guest command, since `crates/exec` is shaped around cargo and just recipes (`cargo_just.rs`; not checked whether the request type is general).

**Minimum production contract:** create, exec, stream, cancel, status, reattach, teardown, artifact transfer. **Optional capabilities, never assumed by every backend:** checkpoint, restore, fork, pause to disk and resume on another node. They are declared in `BackendCapabilities`; a caller that needs one asks for it, and a backend without it is refused for that assignment, not degraded (D2).

**Three safeguards (normative for this backend):**
1. **Workspace isolation.** A VM is not automatically safe to modify the main repository. The owner reports that smol-machines/smolvm's coding-agent example mounts the host project read/write, so guest edits change host files at once (unchecked here: the README fetched 2026-12-10 does not show it). Every worker receives an isolated worktree or staged workspace (ADR 0007 and its OVNFS note); its changes reach the main tree only through the verification and integration gate (ADR 0039 B12, ADR 0053). A host mount that is writable to the real tree is refused.
2. **Authority.** OMP2 owns job status, permissions, budgets and acceptance. A VM checkpoint preserves running processes; it never certifies that acceptance criteria passed (ADR 0053 D6).
3. **Recovery.** The VM identity, checkpoint reference and execution id are written to the journal before the effect is dispatched (ADR 0051 D4, D5). After a restart the coordinator reattaches (`reattach` with a `ReattachHandle`) or reconciles the worker; it never launches the same work again blindly. A VM that cannot be reattached settles as `EffectsUnknown`, the outcome the contract already defines for a lost run.

**Order of work (proposal):** (1) read the rest of the OMP1 metaharness and decide how `TrialVm`'s lifecycle maps to `start` and `reattach`; (2) a mock MicroVM backend in `omp-exec` tests to fix the contract gaps above; (3) the E2B/Vibemon adapter as an extension (Vibemon speaks the E2B API, per its README), proven on one workload; (4) a second adapter only if it exposes a gap; (5) isolation per safeguard 1 before any write access to a real tree.

**Open:** where MicroVM-specific capability flags live; how the gateway for inference (as in `startGateway`) is expressed (ADR 0039 K2); host requirements (KVM or HVF) and CI coverage; cost and quota accounting for VM time (B8).

## E2B-API adapter design (owner decision 2026-12-10)

The owner decided on 2026-12-10, on `docs/research/e2b-microvm-vibemon-eval.md` section 6: build a Python adapter over the E2B API (Q5); Vibemon is acceptable behind this adapter only (Q6); no repo source leaves the machine and nothing is spent, so no E2B Cloud (Q3, Q4); the adapter does not claim macOS-scoped native execution enforcement (Q7); it does not use pause for leased workers (Q9). This section is the design. It does not accept this ADR. Marks: OBSERVED = read in this tree at `2f12974cdc`; FETCHED = read from a public page on 2026-12-10; UNVERIFIED = neither read nor run.

**Hook: no new one.** The research note's gap 5 (no registration hook; the trait is not dyn-compatible) is answered by ADR 0081, which built the bridge. `DelegatedBackend` (`crates/driver/src/delegated_backend.rs:126`, `impl ExecutionBackend` at `:215`) drives an admitted extension's `exec_<family>` device through the `InvokeDevice` frame with five leaves: `exec_<family>/describe`, `exec_<family>/start`, `exec_<family>/poll`, `exec_<family>/get_log`, `exec_<family>/cancel` (`:41-46`, `call_device` at `:182`; owner decision 2026-12-10, per-family device roots, ADR 0081). An extension joins by declaring the soft parent tool `exec_<family>@<family>.<rev>` in `omp.toml`; `DelegateParent::declared_by` (`:73`) reads it, and the family is the profile name an operator selects with `sv_exec_remote_profile` (`crates/driver/src/exec_composer.rs:55`, connect at `:847`). `extensions/buildbuddy` is the precedent. The E2B adapter is `extensions/e2b`: a Python extension (ADR 0036), family `e2b`, `capabilities = ["env.net", "env.net.fetch"]`. It needs no Rust, no new capability type and no manifest grammar change (OBSERVED). Two preconditions this design cannot settle: the registry keys a device root by claim with an optional claimant (`crates/tool/src/registry.rs:2743`) and no test mounts two `exec` providers, so v1 admits one `exec` delegate per Environment; and extension configuration goes through extension-owned convars (`omp.convars.declare` and `get`, `crates/py/python/omp/convars.py:40`), whose gating for a device body is UNVERIFIED.

**What the host sends and reads (OBSERVED, `delegated_backend.rs:245-497`).** `exec_<family>/start` receives only `{"steps": [{"run": <shell-quoted argv>}], "env": {...}}`: no cwd, timeout, execution id or inputs; it reads `operation` from the reply. `exec_<family>/poll` is read for `state` (`running`, `succeeded`, `failed`; anything else is Queued), `exitCode` (default 0 or 1) and `nextCursor`. `exec_<family>/get_log` is read for `output` (a string, one combined frame) and `nextCursor`. `exec_<family>/cancel` is read for `outcome` (`unsupported`, `cancelled`, `already-settled`, `requested`; anything else is Failed). A raised device error becomes `ExecutionError::Transport` (`exec_<family>/start`, `exec_<family>/poll`) or `OutputRetrieval` (`exec_<family>/get_log`); the bridge never produces `Auth`, `Capacity` or `TimedOut` (`crates/exec/src/error.rs:148-170`), and `Outcome` has no timeout or kill variant on this route (`crates/exec/src/result.rs:19`). The backend declares Linux x86_64, no resume, and `REMOTE_POSTURE`: read-only workspace and network disabled (`delegated_backend.rs:146`, `exec_composer.rs:106`).

**Constraint that shapes the surface (OBSERVED).** The extension SDK offers `http_get`, `http_post` and `http_put`, each returning one buffered `HttpResponse` (`crates/py/python/omp/env.py:1762, 1822, 1846, 1879`). There is no streaming read and no DELETE, and only `http_post` accepts a placed `credential`. A long server-streaming `process.Process/Start` call would block until the command ends and could not be polled. So `exec_<family>/start` launches the command detached and the leaves poll files in the guest.

**Surface.** E2B facts FETCHED from `https://docs.e2b.dev/openapi-public.yaml` (operations and schemas named below), the API reference pages under `https://docs.e2b.dev/api-reference/`, and `https://connectrpc.com/docs/protocol`.

Leaves in the table below are `exec_e2b/<leaf>`: the E2B delegate's family root (owner decision 2026-12-10, per-family device roots; ADR 0081). The generic host paths above use `exec_<family>/<leaf>`.

| Contract need | Leaf | E2B call | Notes |
| --- | --- | --- | --- |
| create | inside `exec_e2b/start` | `POST /v2/sandboxes`, body `NewSandboxV2`: `templateID` (required), `timeout` (default 300, min 1), `allow_internet_access: false`, `autoPause: false`, `metadata`, `envVars`; optional header `Idempotency-Key`; 201 `Sandbox` with `sandboxID`, `envdAccessToken`, `domain`. Header `X-API-Key` is placed by the host. | One sandbox per execution. `timeout` = request timeout plus a short grace, capped at 30 minutes, so a leaked sandbox expires on its own. Create-with-key (research gap 6): the `Idempotency-Key` and `metadata.omp_exec_key` carry the execution key. |
| connect | not used in v1 | `POST /v2/sandboxes/{id}/connect` | Not used in v1: there is no reattach (`ResumeSupport::Unsupported`), so nothing needs a refreshed token. If the adapter ever called it, a 201 would mean a resume from pause, which is refused (no-pause rule). |
| exec | `exec_e2b/start` | envd `POST /process.Process/Start` (Connect, `Content-Type: application/connect+json`, `Connect-Protocol-Version: 1`, headers `E2b-Sandbox-Id`, `E2b-Sandbox-Port: 49983`, `X-Access-Token`); body `StartRequest` with `process {cmd, args, envs, cwd}`; each frame is a flags byte, a 4-byte big-endian length and JSON. | The host's `steps[0].run` is shell source the host already quoted (`start_request`, `delegated_backend.rs:245`). The adapter uploads it unmodified as `<dir>/run.sh` (raw `POST /files`), then starts a constant wrapper, `/bin/bash -c <WRAPPER> omp-e2b <dir>`, which runs `bash <dir>/run.sh` in the background from `<dir>/files` and writes combined output to `<dir>/log`, the run's pid to `<dir>/pid` and the exit code to `<dir>/exit`. No host text is interpolated into the Start command; `<dir>` is `<base>/<key>` with a generated key. `<base>` defaults to `/tmp/omp-exec` and is configurable. `Start` ends after `start {pid}` and `end`. The reply `operation` is `<sandboxID>.<key>`, opaque to the host. |
| stream output | `exec_e2b/poll`, `exec_e2b/get_log` | `GET /files?path=<exit>` (404 until it exists) and `GET /files?path=<log>` with a `Range` header (the operation lists `206` and `416`) | The log cursor is a decimal byte offset in `nextCursor`. If an endpoint ignores `Range` and answers 200, the adapter slices client-side and caps the log at 8 MiB with a truncation marker. Invalid UTF-8 is decoded with replacement. A nonzero exit is `state: failed` with that `exitCode`, not an error. |
| kill | `exec_e2b/cancel` | a short `Start` that SIGKILLs the process tree under `<dir>/pid`, found with `pgrep -P` (macOS has no `setsid`, and job control gives a subshell no group of its own). The sandbox is not ended on settle: its lifetime is set at creation to the operation timeout plus 120 s, so the host can still read the final log. `POST /sandboxes/{id}/timeout` with `{"timeout": 0}` is used only after a failed start | `DELETE /sandboxes/{id}` is the documented kill but the SDK has no DELETE. That timeout 0 ends the sandbox at once is UNVERIFIED; the create-time `timeout` bounds the leak either way. Returns `requested` when the signal went out, `already-settled` after an exit. |
| file put | `exec_e2b/put_file` | `POST /files?path=&username=` (multipart `file` part) | Extension leaf only. The host does not call it: `ExecutionRequest.inputs` upload is research gap 4 and stays open. 4 MiB per call in v1. |
| file get | `exec_e2b/get_file` | `GET /files?path=&username=` | Same limit and status. |
| status | `exec_e2b/poll` | as above | Answers without an event stream, which closes research gap 2 on this route. |
| describe | `exec_e2b/describe` | none | Static: backend `e2b`, guest `linux`, `network: requested disabled, verified false`, `pause: refused`, `macos_scoped_native: false`. |
| pause | `exec_e2b/pause` | none | Exists only to refuse (see below). |

The per-execution token `envdAccessToken` is held in extension memory only, sent only to that sandbox's data-plane origin, and never logged or returned by a leaf.

**Error mapping.** Every adapter error is a typed `E2bError` subclass with a `kind` and a scrubbed message (no key, no token, no request body). A leaf raises, as `extensions/buildbuddy` does, so the host sees `ExecutionError::Transport` until the bridge grows typed kinds (Q-D below).

| Signal | Adapter error | Behavior |
| --- | --- | --- |
| 401 or 403, control plane or envd | `auth` | No retry. |
| host cannot place the credential (`PlacementUnavailable`) | `credential` | Fail closed; never retried without the credential. |
| 404 on create | `template` | No retry. |
| 404 on a sandbox or on `/files` for the exit file | poll: running while the exit file is absent; `gone` once the sandbox is missing | `gone` raises; ADR 0052 safeguard 3 maps it to `EffectsUnknown` once the bridge can say so. |
| 409 on create (idempotent replay in progress) | retried | Bounded, jittered, then `conflict`. |
| 429 | `rate_limited` | Bounded retry honoring `Retry-After`, then raise. |
| 500, 502, 503 (`sandbox_capacity_unavailable`), 504, connection failure | `unavailable` | Bounded retry for idempotent calls only (create with key, reads, kill); then raise. |
| command deadline reached | none | Kill the process group; `poll` returns `state: failed`, `exitCode: 124`, extra field `reason: "timeout"`. |
| Connect framing or end-stream error | `protocol` | No retry. |

**No pause (Q9).** The adapter never calls `/sandboxes/{id}/pause` or `/resume`, sets `autoPause: false` explicitly, never sends `autoResume`, and refuses a 201 from connect. The `exec_e2b/pause` leaf raises `PauseRefused` for every call in v1, citing that a worker resumed after its lease expired has its result refused (`docs/adr/0039-remote-control-and-factory-modes.md:385-390`); an optional `leased` argument only selects the message. `describe` reports `pause: refused`. The lease is OMP's to fence; the sandbox `timeout` is set from the request, not from any pause.

**No macOS claim (Q7).** A Linux guest is not macOS. `describe` reports `guest.os: linux` and `macos_scoped_native: false`, never a darwin platform, and, under the owner answer to Q7 (2026-12-10), a Linux MicroVM does not satisfy the P4 macOS admission item in `docs/adr/TASKS.md:238`. `REMOTE_POSTURE` says network disabled, so the adapter requests `allow_internet_access: false` at create. It cannot verify the endpoint honored that (the only readback is `GET /sandboxes/{id}`, which the SDK cannot credential), so `describe` says `verified: false` and ADR 0052 D9 applies: advertised is not verified.

**Credentials (ADR 0075).** v1 is keyless: the transport names no credential, the parent declares `FetchEffects(credentials=False)`, and a configuration that sets `OMP_E2B_CREDENTIAL` is refused. A keyed endpoint needs Q-A (a catalog provider) and a declaration change; then the host places `X-API-Key` at egress under an operator grant in `<data>/ext/grants.toml` (`crates/ext/src/credential_grant.rs:3`). The extension never sees, stores or logs the key. The provider id is operator data (default `e2b`; empty means a keyless endpoint, chosen by the operator and never a fallback after a placement failure). Two OBSERVED limits: the header name comes from the embedded catalog (`crates/ai/src/auth/broker.rs:1700-1725` for `buildbuddy`), which has no `e2b` provider, so a stock build raises `PlacementUnavailable` for a keyed endpoint; and grants name `(https, host, port)` origins (`credential_grant.rs:3-5`), so a plain-HTTP Vibemon cannot receive a placed key. Configuration is read from the environment (`OMP_E2B_API_URL`, `OMP_E2B_SANDBOX_URL`, `OMP_E2B_TEMPLATE`, `OMP_E2B_BASE_DIR`, `OMP_E2B_TIMEOUT_S`), as the BuildBuddy extension reads its endpoint. Whether a device body can read extension convars is UNVERIFIED (forge has no such read), so the environment route is used.

**Test plan.** Python tests run as the repo runs extension tests (`python3 -m unittest discover -s extensions/e2b/tests`, `python3 scripts/check-extension-conformance.py`). A fake E2B server written in the test code listens on loopback and serves the control-plane, Connect-framed `Start` and `/files` routes with the same status codes; the adapter's HTTP layer is injectable, so tests exercise real HTTP bytes. Cases: create (idempotency key and metadata sent, network disabled requested, no pause fields), exec with output streamed across several polls and a byte cursor, `Range` honored and ignored, nonzero exit, command timeout, kill, file put and get, each error row above, the key and token absent from every log line and leaf reply, `exec_e2b/pause` refusal for leased and unleased, `describe` carrying no macOS claim, and a keyless configuration. Rust side: no Rust is touched by the adapter; `omp-ext` (`crates/ext/tests/first_party_manifests.rs`) and the conformance script read the new manifest, so they run through `just remote`.

**Not proven by this design or its tests.** No live Vibemon or E2B run (that is the V0 spike, ADR 0070). Against a real endpoint: `Range` support on `/files`, `timeout: 0` ending a sandbox, `allow_internet_access` being honored, Connect framing, `bash` and `setsid` in the template, Vibemon's supported routes (its compat page was read by the research note, not by this design), `http://` egress for a keyless endpoint, and convar access from a device body.

**Owner questions (none blocks this slice).**
- **Q-A.** Add an `e2b` provider to `fixtures/llm-oracle/catalog/providers.toml` and regenerate `crates/catalog/data/catalog.postcard` (`just catalog-snapshot`, which needs a build host other than this Mac) so a keyed endpoint can use ADR 0075 placement? Recommendation: yes, after the V0 spike shows a key is needed. Until then the adapter fails closed on a keyed endpoint and runs keyless otherwise.
- **Q-B.** Placement is https-only. Should a loopback or LAN `http` endpoint get placement? Recommendation: no; terminate TLS in front of it or run it keyless on loopback.
- **Q-C.** Add `http_delete` and a `credential` argument on `http_get` and `http_put` to the SDK (a frozen-API change under `just check-extensions`)? Recommendation: later; v1 uses the POST-only path above.
- **Q-D.** One additive Rust slice in `DelegatedBackend`: send `cwd`, the timeout and the execution id on `exec_<family>/start`, drive `exec_<family>/put_file` for `ExecutionRequest.inputs`, and read an optional `reason` so a timeout becomes `ExecutionError::TimedOut`? Recommendation: yes, after the V0 spike.
- **Q-E.** Allow two `exec` delegates in one Environment? Recommendation: no, until a test mounts both.

## Consequences

- One workflow can run a phase on native OMP2, Codex or an ACP agent by changing assignment policy, not the workflow.
- Capability mismatches fail loudly at assignment time instead of degrading policy.
- Adds a router and an assignment layer; the executor contract itself is unchanged.
- A harness-as-host adapter (Vibemon, Terminal-Bench style) is possible without touching core.

## Open questions for the owner

- **O1.** Router inputs beyond capabilities and policy: cost and availability are named in the roadmap; are they hard filters or only tie-breakers? Recommendation: policy and capabilities are hard filters, cost and availability only order the survivors.
- **O2.** Where does the router live: `omp-driver`, or a new capability crate beside `omp-adw`? Recommendation: a small module in `omp-driver` first; extract only when a second consumer exists.

## Not yet specified (readiness review, 2026-11-12)

The reviewer found these undefined: the field lists of `WorkAssignment`, `WorkOutcome`, `EvidenceBundle`, `VerificationFailure`, `RecoveryReference`, `Budget` and `ApprovalRequest` (and how `ApprovalRequest` relates to `crates/contract/src/approvals.rs`); the router algorithm (what "satisfies" means, the reject-or-route rule, tie-breaking); how native OMP2 reports `Capabilities` and an `ExecutionMode` (`run_child` returns a string and no events today); the `PhaseSpec` and TOML fields for capabilities and policy; the exact insertion points of the P0 path in `task` dispatch and in an ADW phase; the field that records which sandbox the router relied on (D9); and a CI rule for the live-Codex test (needs credentials). The harness-as-host item (D8) has a concrete reference shape (`vmon.ts`) but no OMP2 interface: the sandbox backend trait, the gateway contract and the RPC transport are not specified.

## Acceptance tests

1. P0: one real Codex task through the production path: stream, cancel, journal preserved, a denied permission stays denied.
2. P2: the same acceptance workload on native OMP2 and on one delegated ACP agent with no workflow edit.
3. A required policy that no executor can enforce yields a rejected assignment, never a weaker run.
4. A fake "advertises sandbox but does not enforce" executor is not trusted for a phase that requires confinement.

## Amendment (2026-12-10): owner answers on the MicroVM questions

Owner decisions from `docs/research/e2b-microvm-vibemon-eval.md` section 6 (question text kept there). Q1 is recorded by another agent and is not changed here.

- **Vendor path (Q5, Q6).** The MicroVM backend's vendor adapter is a Python adapter over the E2B API, built by another agent. Vibemon is acceptable only behind that adapter, and only after X0 is measured (ADR 0070 Amendment, 2026-12-10). Vibemon-specific calls stay behind the adapter and are declared, as ADR 0070 O10 records.
- **No third-party sandbox for repo source (Q3, Q4).** Repo source may not leave the machine for a third-party sandbox, and there is no spend. A hosted E2B backend is therefore not an option for P3 or P4 work. A temporary, per-trial owner exception for ComputeSDK content only is in ADR 0070 (second amendment, 2026-12-10).
- **Pause (Q9).** Pause is not used for leased workers in v1 (ADR 0039 Amendment, 2026-12-10). Pause to disk stays an optional capability declared in `BackendCapabilities` under D2; no assignment that needs a lease requires it.
- **Not native enforcement (Q7).** A MicroVM is not scoped native execution enforcement for P4 macOS admission. A Linux guest is not macOS.
- **Host requirement.** A Linux/KVM host is still missing, so the MicroVM guide's host requirement stays open (ADR 0070 Amendment, 2026-12-10). *Replaced 2026-12-11: see the Amendment below; the host is declared per adapter.*

This record stays proposed. Its other open items are unchanged.

## Amendment (2026-12-11): owner answers on MicroVM vendor placement and host requirement

Owner decisions of 2026-12-11 (ADR 0070 Amendment, 2026-12-11). They answer the guide's open item "host requirements (KVM or HVF)" and ADR 0070 O11.

- **One capability, vendors as extensions (ADR 0070 O11).** The core holds one generic MicroVM capability behind the existing `ExecutionBackend` contract, plus the mock backend of the order of work. Every vendor or VM tool (Apple `container`, Vibemon/E2B, Firecracker, libkrun, and future ones) is an adapter shipped as an extension (ADR 0049 T2). It is not a `Backend` variant in `omp-sandbox` and not a core crate (D2).
- **First adapter for the V0 spike.** Apple `container` is the first adapter of the V0 spike on this Mac (ADR 0070 Amendment, 2026-12-11). It drives the `container` CLI as a subprocess first, and the user installs it. The guide's Shape diagram and Order of work still name the E2B/Vibemon adapter first and are not edited; which adapter comes first in production is not decided here.
- **Host requirement (answered per adapter).** The core capability is host-neutral. Each adapter declares its host: Apple `container` on macOS with Apple silicon through Virtualization.framework; KVM adapters (Vibemon/E2B, Firecracker, libkrun, Cloud Hypervisor) on Linux with `/dev/kvm`. This replaces the "Host requirement" bullet of the 2026-12-10 amendment, which left it open. CI coverage and VM cost accounting (B8) stay open.
- **Windows hypervisor (WHP, Hyper-V).** Deferred and out of scope. If an ADR 0070 D7 trigger fires, a Windows adapter uses the same adapter slot. No Windows work now.
- **Unchanged.** A Linux guest is not macOS confinement (Q7). D2 still forbids shipping a production MicroVM backend until V0 passes, and this amendment authorizes no code. The ComputeSDK exception of ADR 0070 (second amendment, 2026-12-10) and the "No third-party sandbox" bullet above stand.

This record stays proposed. Its other open items are unchanged.

## Status in omp

**Status: Partially implemented.** P0 is partly done: an ADW prompt phase can name an `executor` and is routed through `run_delegated_prompt` (`crates/driver/src/delegated_host.rs`), the first production caller of `run_delegated_turn`; delegated phases run read-only with no approver (`DelegatedPolicy::STRICTEST`, `DenyAll`) until the requirement-to-policy mapping is specified, and no real Codex run has been proven. The delegated contract, `Capabilities`, the ACP client and the Codex adapter exist (see ADR 0043 status). The router, the assignment layer, the native-as-executor path and the production wiring do not. Unverified: the OMP1 metaharness beyond `vmon.ts`; whether the `task` tool can name an executor today. **E2B-API adapter (2026-12-10):** design recorded in the section above; the adapter is in `extensions/e2b/` and is proven only against a loopback fake (48 tests). No live Vibemon or E2B run. ADR stays proposed.

MicroVM backend: no code exists, and this record holds no spike result. Amendments 2026-12-10 and 2026-12-11 record the owner's answers; the V0 gate results are in `docs/research/microvm-v0.md`.

## References

ADR 0043; ADR 0049 D5, D6; ADR 0051; ADR 0053; `docs/design/acp-extension-profiles.md` §1, §3; `crates/contract/src/delegated/`; `crates/driver/src/delegated_host.rs`; `crates/driver/src/adw/production.rs`.
