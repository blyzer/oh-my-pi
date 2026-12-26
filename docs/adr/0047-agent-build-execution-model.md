# 0047. Agents build through a thin capability-shaped `omp-exec` over existing primitives; `BuildExecutionPort` is deferred

Status: accepted by the owner 2026-11-11, with conditions C1–C4 (see [Decision record 2026-11-11](#decision-record-2026-11-11)).
Authorised: ratification of the `omp-exec` types and `place()`; the `CargoJust` adapter; the local, REAPI and SSH backends; `omp.exec.*` telemetry; the `ExecHost` trait move into `omp-exec`; gate G4 (local parity) and closure of audit finding F11 for `just test-pkg omp-envd`.
Still blocked: warm-state work; closing ADR 0040 Gaps 1 and 4 (the producer and its gate tests exist in code but are off by default and unaccepted; see the as-built note under C2). Not proposed: remote-by-default placement; the default stays local (owner ruling 2026-12-06, see C3).
Date: 2026-10-11
Area: runtime

## Context

This section is the context as written on 2026-10-11. It is not updated. "Status in omp" and the Decision record 2026-11-11 hold the current state, including the REAPI and SSH backends and the driver's opt-in remote wiring.

OMP² agents must build and test arbitrary projects (Rust, Go, JVM, JS, Python, .NET, Bazel), locally and eventually remotely. Today:

- **Builds work only as raw text.** Every build runs through `bash@2` → `EnvToolExecutor` → envd `ShellExecHost` → `ExecHost`, sandboxed, cancellable, bounded and auto-detached into `JobBoard` (`crates/tools/src/shell.rs`, `crates/envd/src/exec.rs`, `crates/agent/src/jobs.rs`). Results are raw text, and placement is always local.
- **ADW and cleanse bypassed envd (audit F11); the ADW half was fixed in `9dd09d888f`.** `crates/driver/src/adw/production.rs` now dispatches code phases through the project Environment's exec authority, and `omp adw run` applies the operator cfg (`process_ctx_with`) and fires its cancel token on Ctrl-C (`crates/app/src/adw_cmd.rs:62-73,122`). That commit also changed `crates/driver/src/cleanse/production.rs`; whether `run_checker` is fully routed through envd now was not re-checked here (UNVERIFIED).
- **No remote execution product code exists.** ADR 0040 (proposed) defines the contract `BuildSystemAdapter → ExecutionRequest → place() → ExecutionBackend`. Its 2026-10-10 amendment selected Option D: a neutral core, capability-selected backends, and vendor features behind the backend.
- **One remote path is measured, one is refuted.**
  - Measured: BuildBuddy Run API warm snapshots (3 min 12 s against 4 min 10 s locally, with about 1 s Mac CPU; `docs/audits/remote-verification-trial.md`).
  - Refuted: raw REAPI runner recycling (Slices 0b/0c).
- **Remote invocation from CI is unproven.** `buildbuddy-remote.yml` exited silently because `actions/checkout` does not create `refs/remotes/origin/HEAD`. `scripts/remote-verify.sh` resolves it with `git symbolic-ref … | sed` under `set -euo pipefail` and stderr discarded. PR #250 (merged `506b7c143e`) fixes this. No run since has recorded a BuildBuddy invocation.
- **A single port was proposed.** It is `BuildExecutionPort → {LocalCargo, RemoteCargo, Bazel, BuildBuddy, GitHubActions}Adapter`. It conflates build system, execution environment, provider, cache, CI orchestrator and artifact store, against ADR 0040 R3, ADR 0003 (one durable authority) and ADR 0010 (one job primitive).

Full analysis: [docs/research/provider-neutral-build-execution.md](../research/provider-neutral-build-execution.md). Provider facts: [docs/research/build-execution-ecosystem-survey.md](../research/build-execution-ecosystem-survey.md). envd boundary: [docs/research/envd-responsibility-audit.md](../research/envd-responsibility-audit.md).

## Decision

1. **Model E, shaped as D.** Extend the existing architecture. Do not add a parallel execution system.
   - The existing pure crate `omp-exec` (`crates/exec`) is extended; no new crate is created. It already holds the domain types, `place()`, the `CargoJust` adapter and `BuildReport` (`crates/exec/src/{request,backend,result,adapter,place,cargo_just,report}.rs`). Its backends `omp-exec-local` (`crates/exec-local/src/lib.rs:65`), `omp-exec-reapi` (`crates/exec-reapi/src/execute.rs:311`) and `omp-exec-ssh` (`crates/exec-ssh/src/lib.rs:60`) already implement `ExecutionBackend`. The crate holds:
     - `ExecutionRequest`, `BackendCapabilities` (`input`, `stream`, `cancel`, `warm_caches`, `snapshot`, platforms, enforced posture, `max_timeout`);
     - `ExecutionBackend`/`ExecutionRun` (generic traits with static dispatch, following the generic `ShellExec`/`ShellRun` shape);
     - typed `Outcome` that separates command failure from infrastructure failure;
     - `BuildSystemAdapter`, a pure `place()`, and a normalized `BuildReport`.
   - Hosting reuses `JobBoard`/`JobSettlement`, `BlobStore`/`artifact://`, `CancelTree` and envd `ExecHost`.
   - **Companion to [ADR 0040](0040-remote-build-and-test-execution.md):** this ADR covers
     agent-facing builds and job-board hosting, including a remote execution job owner in stage 2.
     ADR 0040 requires a product execution-job producer and real reattach before acceptance. This
     record does not specify the producer caller. The owner's condition C2 names ADR 0040 Gap 1 (the `JobKind::Execution` producer) as a prerequisite of the stage-2 `JobOwner::RemoteExecution` work. The owner type that work was waiting on is decided (ADR 0040 D4, 2026-12-23): an agent-side enum, so that variant is not added. The producer already exists in code but is off by default and unaccepted (see the as-built note under C2).
2. **`BuildExecutionPort` is deferred.** It is rejected in its proposed form. Bazel is a Local-placed adapter that never wraps its actions. GitHub Actions is a CI capability, not a working-tree executor. Superseded in part by the 2026-11-05 amendment: BuildBuddy is not two in-core backends. Generic REAPI stays in core, with vendor differences supplied as operator profile data. The Run API backend and invocation cancel move outside core as an extension behind one in-core adapter (`DelegatedBackend` exists at `crates/driver/src/delegated_backend.rs`, and `extensions/buildbuddy` exists; the move is still open as dimension 2 of ADR 0040, and the delegated `exec` route is not mounted, per STATUS.md rows 0040 and 0075). The in-core `omp-exec-buildbuddy` crate is no longer in the workspace (see Status in omp).
3. **envd does not become a build orchestrator.** It keeps its process, filesystem, blob and sandbox authorities, and later gains only a git-semantics `CaptureInputs`. Placement and adapters live outside envd. Vendor clients live outside envd and, since the 2026-11-05 amendment, outside omp's crates altogether.
4. **First slice: Local backend plus `CargoJust`** for one ADW code phase (`just test-pkg omp-envd`), returning a `BuildReport` from cargo JSON and nextest JUnit. This closes F11 for ADW. Remote backends were gated on G2 (remote invocation) and G3 (credential containment). G2 is proven (2026-10-19, PR #339), and the REAPI and SSH backends exist and are opt-in. G3 is therefore the remaining gate before any remote backend is composed (condition C1). The default stays local: a job runs remotely only when the user explicitly allows it, entirely or partly, and G8 measures the relief from such runs (owner ruling 2026-12-06; see C3). This ordering applies to agent builds generally. It does not amend ADR 0040's ordering for OMP²'s own builds; the owner must reconcile the two.
5. **Lifecycle** is `CREATED → QUEUED → PREPARING → RUNNING → {SUCCEEDED, FAILED, CANCELLED, TIMED_OUT}`. Cancel settles locally. Retries happen only before backend acceptance. Remote truth is reported as `Requested | Unsupported`.
6. **Gates.** Implementation proceeds only through these gates:
   - **A0:** owner acceptance. Granted 2026-11-11 with conditions C1–C4. This gate was called G1 until 2026-11-11. It is renamed A0 because ADR 0040's G1 is the relief measurement (`docs/audits/remote-verification-trial.md` §G1), a different thing. Apart from this note and the 2026-11-09 amendment, "G1" in this record means ADR 0040's.
   - **G2:** remote invocation proven after PR #250. Proven 2026-10-19 (PR #339).
   - **G3:** credential containment.
   - **G4:** Local parity and F11 closed.
   - **G5:** capture correctness.
   - **G6:** structured results.
   - **G7:** observability correlation chain.
   - **G8:** measured relief from jobs the user explicitly sends to run remotely, entirely or partly. It is evidence for explicit remote use and gates no default.
7. **Trust classes** T1 (owner workspace), T2 (third-party repo), T3 (untrusted or fork code), T4 (agent-generated changes) and T5 (release) govern placement, upload, cache writes, secrets and snapshot reuse, as tabulated in the research report. All `sv_exec_*` settings are user scope, never project.


### Current dispatch and extension constraints

`crates/exec/src/backend.rs:ExecutionBackend` defines the trait as follows:

```rust
pub trait ExecutionBackend: Clone + Send + Sync + 'static {
	type Run: ExecutionRun;
	fn id(&self) -> &BackendId<str>;
	fn capabilities(&self) -> &BackendCapabilities;
	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;
	fn reattach(
		&self,
		handle: ReattachHandle,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;
}
```

This quote omits documentation comments. `Clone` and the opaque future returns make the trait non-dyn-compatible. The workspace has concrete implementations, not an enum dispatching execution backends (`crates/exec-local/src/lib.rs:LocalBackend`, `crates/exec-reapi/src/execute.rs:ReapiBackend`, `crates/exec-ssh/src/lib.rs:SshBackend`; a fourth, `BuildBuddyBackend` in `crates/exec-buildbuddy`, was removed by `bc6f29d210`). The precedent `crates/tools/src/shell.rs:ShellExec` is also a generic trait, not an enum.

An external crate can implement the trait. `crates/agent/src/jobs.rs:JobBoard::attach_execution_run` accepts any `R: ExecutionRun`. A runtime-loaded backend cannot be plugged in as `dyn ExecutionBackend`; [INFERENCE] a concrete in-core adapter could delegate to an out-of-core implementation. Phase 0 found that no existing host carries such a backend as it stands: connection close cancelled a Python invocation, and reinvoking the same ID started it again. The envd named-process supervisor survived client close and reattached by name, but extensions were denied `env.process`. `RegistryBridges::{dynamic_tools,dynamic_tool_factories}` is a Rust composition seam, not the Python registration path. See [ADR 0040's Phase 0 verdict](0040-remote-build-and-test-execution.md#phase-0-out-of-core-host-feasibility) for the ranked observations, corrections, and core changes. ADR 0040's [2026-11-05 amendment](0040-remote-build-and-test-execution.md#amendment-2026-11-05-vendor-integration-leaves-core) decides ownership and scopes shipping. Its steps 1–3 (REAPI profiles as data, `buildbuddy-cancel` removal, `omp-exec-buildbuddy` removal) are recorded there as landed; `DelegatedBackend` (`crates/driver/src/delegated_backend.rs`) and the extension (`extensions/buildbuddy`) exist in the tree. Accepting this record does not verify those changes (C4).

## Consequences

- **Easy:**
  - Every agent-facing build gains structured results and journaled provenance, with no new job, spill or cancel path.
  - New build systems are adapters only.
  - New providers are backends only, selected by capabilities.
- **Hard:**
  - Adapters must report eligibility honestly.
  - Ref-based CI cannot satisfy dirty-tree builds without an approved scratch-ref push.
  - REAPI gives post-hoc logs and best-effort cancel only.
- **Prohibited:**
  - A single build/provider port.
  - Vendor names, headers or properties in `omp-exec`.
  - Automatic rerun after acceptance.
  - Treating an AC hit or a snapshot as a verdict.
  - Envd-owned placement.
  - Remote-by-default placement. The default stays local; a job runs remotely only when the user explicitly allows it (owner ruling 2026-12-06).
- **Cost accepted:** no new crate (`omp-exec` already exists), plus, in stage 2, a typed agent-side owner for execution jobs (ADR 0040 D4, decided 2026-12-23: no `JobOwner::RemoteExecution` variant). That stage-2 work requires ADR 0040 Gap 1 to be accepted first (C2). The producer is already in code, off by default.
- **Not decided here:**
  - The first remote backend's credential model (G3): decided in [ADR 0085](0085-g3-credential-containment-for-remote-execution.md) on 2026-12-15.
  - The scratch-ref policy.
  - `Outcome::Concluded` for CI.
  - Whether remote verification becomes a CI gate.

## Status in omp

**Update 2026-12-23:** ADR 0040 D4 is decided: the execution-job owner is a typed agent-side enum, not a `JobOwner::RemoteExecution` variant. The status below is unchanged; D7 (the C2 reading) is still open.

**Partially implemented.** This status was re-verified against `omp2` at `9e0c073d04`; backend presence was re-checked on 2026-11-11 at `5b0cd838c9`. The
`omp-exec` crate (`crates/exec/`), `CargoJust` adapter, `place()` router, `BuildReport`,
`BuildStatus`, and three backends (`omp-exec-reapi`, `omp-exec-local`, `omp-exec-ssh`) exist.
`ls crates | grep exec` lists `exec`, `exec-local`, `exec-reapi` and `exec-ssh`; `crates/exec-buildbuddy` is gone. `omp.exec.*` telemetry spans and `omp.exec.worker.*` tracing events from
`ExecutedActionMetadata` are wired (PRs #350, #351, #352, #353). Gate 2 proven 2026-10-19: remote
CI invocation dispatched and 54/54 tests passed, invocation `03d524aa-71d2-40ed-b92f-f1da843c63af`
(PR #339). Two `omp-envd` repetitions through the omp REAPI backend were recorded on 2026-10-24;
both compiled and ran the suite but failed the same three tests ([audit §G1](../audits/remote-verification-trial.md#g1-through-the-omp-reapi-backend-omp-envd-2026-10-24)).
The proposed `BuildExecutionPort` is rejected, not pending work. Decision item 2 rejects its
proposed form; Context explains that it conflates build system, execution environment, provider,
cache, CI orchestrator, and artifact store, contrary to ADR 0040 R3, ADR 0003, and ADR 0010.
Instead, `omp-exec` holds `ExecutionRequest`, `ExecutionBackend`, `place()`, and `BuildReport`,
with the separate backends named above. ADR 0040 now measures memory relief, not the
superseded client-memory ratio; its numeric thresholds, repetition rule, and role-inclusive
measurement remain open. Warm wall-time acceptance requires a warm-state product backend.

**Gate enforcement (added 2026-11-26, branch `feat/0047-refuse-remote-without-c1`).** The driver refuses to compose a remote backend while the operator marker `sv_exec_accepted` is false, the default (`crates/driver/src/exec_composer.rs:99` declares the marker and `:621` is `require_accepted`; call sites `credential` `:706`, `connect` `:832`, `connect_config` `:852` and `ResumeConnection::open` `:939`, `crates/driver/src/adw/remote.rs:131`, `crates/driver/src/remote_build.rs:213`; the `omp jobs attach` caller is `crates/app/src/jobs_cmd.rs:84-91`. These line pins were refreshed against `bf0213f17f`, the tip of origin/omp2 on 2026-12-06). This covers the ADW policy and `--exec-policy`, the `remote_build` tool and `omp jobs attach`. An ADW-only form of this check existed earlier (`1d13504b56`). The marker is operator self-attestation: code cannot check A0, and cannot verify that a C1 record exists. What counts as accepted remains an owner decision. LocalOnly behaviour is unchanged.

**Local developer override (Slice B).** `sv_exec_accepted` is a LOCAL DEVELOPER OVERRIDE: an operator self-attestation that remote composition is wanted. It is NOT evidence that C1 (credential containment) is satisfied; G3 is decided in [ADR 0085](0085-g3-credential-containment-for-remote-execution.md) (2026-12-15), and G3 and C1 were marked DONE on 2026-12-23 (see the Acceptance table); the marker is still not evidence. A repository's `.omp` overlay cannot set it (`crates/driver/src/exec_composer.rs:96-98`). The marker does not change the `SV_EXEC_POLICY` default (`crates/driver/src/adw/remote.rs:71`), and it does not record A0.

**Owner ruling 2026-12-06:** the default stays local. A job runs remotely only when the user explicitly allows it, entirely or partly. G8 measures the relief from those explicit remote runs; it is evidence for explicit remote use and gates no default. Making remote the default is not proposed.

**Re-verified 2026-12-06 (PR #884, branch `docs/adr0047-slice-a`, read at `bf0213f17f`; no builds or tests).** The gate above is merged (PR #737, merge `05ada30f8d`). `DelegatedBackend` (`crates/driver/src/delegated_backend.rs`) and `extensions/buildbuddy` exist. Dimension 2 of ADR 0040 remains open.

Audit 2026-12-26 (by reading code, not run): two sentences of the 2026-12-06 note are outdated. The Slice C finding (extension workers inherit the driver's environment) is fixed: a trusted host starts from `ChildEnv::ambient()`, which clears the environment first (`crates/envd/src/exthost/spawn.rs`, `crates/envd/src/child_env.rs:211`; `28e70d8c4e`, #920), and a sandboxed host is covered by its sandbox policy. The delegated route is composed from the `exec_<family>` parents extensions declare (`crates/driver/src/headless/kernel.rs:2869`, `crates/driver/src/exec_composer.rs:856`; `extensions/buildbuddy` declares `exec_buildbuddy`), so the "not mounted" sentence no longer describes it; whether it mounts in a given run was not checked here. The "tests and live runs are not yet observed" wording about G3 above was corrected the same day.

**Owner ruling 2026-12-06: the default stays local.** A job runs remotely only when the user explicitly allows it, either the whole job or part of it; otherwise it runs locally. G8 measures the relief from those explicit whole or partial remote runs. It is evidence for explicit remote use and does not gate a remote default; making remote the default is not proposed. This note corrects the passages that still said G8 gates a remote default (Status, Decision item 4, G8, Consequences, Still blocked, the Risk finding). Gate ids, history and evidence citations are unchanged.

## Amendment (2026-11-05): vendor clients leave core

ADR 0040's [2026-11-05 amendment](0040-remote-build-and-test-execution.md#amendment-2026-11-05-vendor-integration-leaves-core)
records the owner's ruling. BuildBuddy does not stay in `omp2`. Core keeps only the generic,
extensible ground, and vendor integration moves outside as an extension. What ships in the binary
is scoped in [docs/research/exec-out-of-core.md](../research/exec-out-of-core.md) and not built.

The ruling changes three parts of this record. Decision items 2 and 3 above now carry the ruling. The code changes are tracked by ADR 0040's dimension-1 steps, where steps 1–3 are recorded as landed; `DelegatedBackend` (`crates/driver/src/delegated_backend.rs`) and the extension (`extensions/buildbuddy`) exist in the tree. That they exist is read from the tree, not verified as working; the C4 caveat about the `ExecHost` move stays unverified.

- Decision item 2 says that BuildBuddy remains two backends, Run API and generic REAPI. Generic
  REAPI now stays in core, with BuildBuddy's differences supplied as profile data. The Run API
  backend and invocation cancel move to the extension, behind one in-core adapter.
- Decision item 3 says that vendor clients live outside envd. They now live outside omp's crates.
- Consequences prohibit vendor names, headers, and properties in `omp-exec`. The prohibition now
  covers every core crate, including `omp-exec-reapi` and `omp-driver`.

Update 2026-11-11: `omp-exec-buildbuddy` is no longer in the workspace at `5b0cd838c9` (removed by `bc6f29d210`, PR #583), so "Status in omp" names three backends. That removal is a separate change, which this record's acceptance does not verify (C4).

## Amendment (2026-11-09): `omp-exec` holds the `ExecHost` contract

[ADR 0049](0049-tiered-integration-architecture.md) (D3.1, ADR 0045 ENVD-16) moves `ExecError`, `ExecEvent`, `ExecHost` and `ExecRun` from `omp-envd` into `omp-exec`. envd keeps implementing `ExecHost`; `omp-exec-local` stops depending on `omp-envd`. This is a type move. It does not change Decision item 3 (envd keeps its process, filesystem, blob and sandbox authorities) and did not satisfy this record's acceptance gate, which was then called G1 and is now A0. The owner granted A0 on 2026-11-11 (see Decision record 2026-11-11).

Landed: `omp_exec::{ExecError, ExecEvent, ExecHost, ExecRun}` are the contract. `ExecHost` and `ExecRun` in `omp-exec` are traits. The concrete session host and run stay in `crates/envd/src/exec.rs` and implement those traits. `IdentityError`, `StoreError` and `LeaseError` moved with `ExecError` because its `#[from]` sources have to live in the same crate. envd does not re-export the moved types. `omp-exec-local` is generic over `H: ExecHost` and has no dependency on `omp-envd`. The in-process proof is `crates/envd/tests/it/exec_local_backend.rs`.

Deviation, recorded, not a decision change: moving the concrete `ExecHost` struct would carry sandbox, shell, and envd-private modules into `omp-exec`, recreate an envd edge, and miss the closure exit (≤ 300 crates). The trait split is the shape that keeps "envd implements ExecHost" and "no re-export" at the same time. `close_session` is on the trait because `LocalRun`'s drop closes the session the backend opened. `ExecEvent::Exit` boxes the prost `ExitEvent` so the enum stays at most 128 bytes; callers unbox where they need the message itself.

Closure, measured 2026-11-09 on this Linux host with `resolver.feature-unification = "selected"` (the workspace default unifies every member, so a bare `cargo tree -p omp-exec-local` still names `omp-envd` through other workspace crates). Unique packages, default edges: 287 host, 290 `x86_64-unknown-linux-gnu`, 285 `aarch64-apple-darwin`. `cargo tree -p omp-exec-local -i omp-envd` under selected unification reports that `omp-envd` is not in the graph. The macOS number is resolution only; that target is not installed here.

## Decision record 2026-11-11

The owner decided to amend this record and then accept it with conditions. The amendments are in the body above:

- `omp-exec` already exists, so the record extends it instead of creating it.
- Acceptance is named A0, because ADR 0040's G1 means the relief measurement.
- Decisions 2 and 3 follow the 2026-11-05 amendment, and Decision 4 follows the fact that G2 is proven.
- The header lists what is authorised and what is blocked.

**Accepted by the owner on 2026-11-11, with these conditions:**

- **C1.** Credential containment (G3) is decided in its own record before any remote backend is composed.
- **C2.** ADR 0040 Gap 1 (the `JobKind::Execution` producer) is a named prerequisite of the `JobOwner::RemoteExecution` stage-2 work.
  - *As-built note (2026-12-23, not part of C2 text):* ADR 0040 D4 is decided as an agent-side owner enum, so the `JobOwner::RemoteExecution` variant that C2 names is not needed. C2 itself stays as written, and D7 (the reading of C2) stays open.
  - As built, checked against `omp2` at `5b0cd838c9` on 2026-11-11: the producer exists in code. `JobBoard::start_execution` (`crates/agent/src/jobs.rs:1024`) is called by the `remote_build` agent tool (`crates/driver/src/remote_build.rs:254`), which the kernel composes only when the tool is enabled (`crates/driver/src/headless/kernel.rs:3168-3169`). `sv_exec_agent_runs` (`remote_build.rs:44-47,58-60`) defaults to false. `reattach_execution` (`jobs.rs:1669`, reached from `crates/app/src/jobs_cmd.rs:105`) and `orphaned_execution` (`jobs.rs:2194`, settles to EffectsUnknown) are implemented. The producer, reattach and gate tests are therefore off by default and unaccepted, not unwritten: `crates/agent/tests/jobs.rs` has execution tests over mock backends whose results were not observed here, and no live kill-and-resume run exists.
- **C3.** Acceptance creates no remote default. The default stays `LocalOnly`; a job runs remotely only when it is explicitly allowed to. G8 is the measured relief from jobs the user explicitly sends to run remotely, entirely or partially, and it stays open. G8 is evidence for explicit remote use. It gates no default, and making remote the default is not proposed (owner ruling 2026-12-06).
- **C4.** The 2026-11-05 vendor removal and the 2026-11-09 `ExecHost` move are separate changes that must be verified on their own. Acceptance does not verify them.

**Authorised:** ratification of the `omp-exec` types and `place()`; the `CargoJust` adapter; the local, REAPI and SSH backends; `omp.exec.*` telemetry; the `ExecHost` trait move; G4 local parity and F11 closure for `just test-pkg omp-envd`.

**Not proposed:** remote-by-default placement. The default stays local (owner ruling 2026-12-06, see C3).

**Still blocked:** a remote credential model; warm-state work; closing ADR 0040 Gaps 1 (producer) and 4 (gate tests). Both are built but unaccepted, per the as-built note under C2; this acceptance does not close them.

**Owner answers 2026-12-07.** (1) Condition C1 is accepted. (2) The environment leak in the Slice C finding below is fixed as independent work in this slice. (3) The delegated backend and the extensions routes are to be built. The G3 credential record that C1 requires does not exist yet, so the "Still blocked" line above is unchanged.

**Owner answer 2026-12-15 (G3 decided in [ADR 0085](0085-g3-credential-containment-for-remote-execution.md); relayed by the agent from an owner form, not quoted).** The owner accepted the G3 record with all five recommended answers. The record decides; it does not satisfy C1. G3 and C1 stay OPEN in the Acceptance table until G3-S1 to S3 are observed passing and S4 is recorded. "A remote credential model" is dropped from the "Still blocked" line above because the model is decided there, not because it is built. The envd daemon spawn left open by the Slice C finding is closed by its Q3 (N5, G3-S3); that is not yet in code.

**Owner answer 2026-12-07 (relayed by the agent from conversation, not quoted verbatim).** Keeping the remote backend warm is the standard. It is not a decision that needs to be justified by measurement, so the warm wall-time measurement is no longer a decision input. One check remains, and it applies only after a warm-state backend exists: that the backend meets the existing bar in ADR 0040, at most 1.5x warm local. That backend does not exist yet, so the check stays blocked.

**Risk finding.** Remote REAPI wiring already exists in the driver, ahead of G3 (undecided); G8 (unmeasured) is evidence for explicit remote use, not a gate. It is opt-in: `SV_EXEC_POLICY` (`crates/driver/src/adw/remote.rs:70`) defaults to `AdwExecPolicy::LocalOnly`. When an operator sets `RemotePreferred` or `RemoteOnly`, `crates/driver/src/adw/production.rs:370-373` sends eligible phases to `run_remote`, which resolves a credential (`crates/driver/src/adw/remote.rs:134`) and connects a `ReapiBackend` (`crates/driver/src/exec_composer.rs:854`, `:979`). The cleanse path maps the same policy (`crates/driver/src/cleanse/production.rs:229-232`). Since PR #737 (`636e78312c`, merge commit `05ada30f8d`) the driver refuses that composition unless the operator-set marker `sv_exec_accepted` is true (default false). `ExecutionSettings::require_accepted` in `crates/driver/src/exec_composer.rs` is the check; its pins are under Gate enforcement above. It covers the ADW policy, `--exec-policy`, the `remote_build` tool and `omp jobs attach`. The marker is one operator-set boolean: nothing in code checks A0 or a G3 record. The `SV_EXEC_POLICY` default is not the only route to remote placement: `omp adw run --exec-policy` (`crates/app/src/cli.rs:1081-1083` to `crates/app/src/adw_cmd.rs:71` to `crates/driver/src/adw/production.rs:151,192,200`) selects remote placement for one process without changing the setting. The default and the marker are the barriers, and the marker is not evidence that C1 holds.

**Finding (Slice C, 2026-12-06): envd extension workers inherit the driver's environment.** Verified by reading `bf0213f17f`; not run. The daemon is spawned with `process::Command::new` and only `OMP_PROFILE` is set or removed; nothing is cleared (`crates/envd/src/lib.rs:2496-2525`). An extension worker is spawned with `Command::new` (`crates/envd/src/exthost/spawn.rs:584`); its sandboxed tier sets no environment policy (`spawn.rs:553-577`). `SandboxSpec` defaults to `EnvironmentPolicy::inherit()` (`crates/sandbox/src/spec.rs:214`), which does not scrub (`crates/sandbox/src/environment.rs:102-107`). So `resolve()` returns `None` (`environment.rs:147-149`), `PreparedSandbox.environment` is `None` (`crates/sandbox/src/runner.rs:401`), and `apply_environment` returns before `env_clear` (`runner.rs:1086-1090`, applied at `runner.rs:697`). The trusted tier uses a plain `Command` (`spawn.rs:584`). An exported `BUILDBUDDY_API_KEY`, or the `env:NAME` credential that `environment_credential` reads (`crates/driver/src/exec_composer.rs:722-728`), therefore reaches an extension worker in both tiers. **It leaks.** No deny covers the worker path. The `*KEY*`/`*SECRET*`/`*TOKEN*` default (`crates/envd/src/exec_settings/sandbox.rs:856-860`) is consumed only by the command sandbox (`crates/envd/src/exec_sandbox.rs:1283-1284`). `ChildEnv` (`crates/envd/src/child_env.rs:147-153`: `env_clear`, then an allowlist; secret markers at `:21-22`) serves the ACP, codex and delegated-ACP children (`crates/envd/src/acp_client/executor.rs:77`, `crates/envd/src/codex_app_server/executor.rs:67`, `crates/driver/src/delegated_acp.rs:171`). `exthost` does not use it. The in-tree BuildBuddy client no longer reads `BUILDBUDDY_API_KEY` (`extensions/buildbuddy/src/omp_buildbuddy/client.py:53-55`: the host places the credential), so `docs/adr/0075-extension-credential-host-placement.md:17` describes an older state. ADR 0075 D13 already records that omp does not control what an extension reads from its inherited environment. **UNVERIFIED:** a running worker printing its `os.environ`, and the default tier of user-layer extension workers. The conclusion holds in both tiers. This PR changes no spawn behaviour. A fix, an allowlist through `ChildEnv` on the worker spawn, is a separate change for the owner to schedule.

**Fixed 2026-12-07; landed on `omp2` as `#920` (`28e70d8c4e`).** Developed on branch `fix/adr0047-extension-env-scrub` (stale, not merged; its four commits are superseded by `#920`). A red test first: `77533d6996` (extension hosts must not inherit the driver environment). Then `a3a15af8cd`: trusted hosts start from `ChildEnv::ambient().apply_tokio`, and the sandboxed policy is `EnvironmentSource::Exact(ambient_entries())`. The allowlist is `child_env.rs`'s `AMBIENT_NAMES` plus `LC_*`, with secret-looking names dropped; `OMP_EXT_*` names are set explicitly after it. No sandbox, seccomp or Landlock rule is loosened. This fixes extension workers only. The envd daemon spawn at `crates/envd/src/lib.rs:2496` is not an extension worker; this slice does not change it, and it stays open.

**Follow-up (IMPLEMENTED 2026-11-26, not an owner condition): enforce the gates in code.** Implemented in marker form by `636e78312c` (PR #737, merge commit `05ada30f8d`); `docs/adr/TASKS.md:88` marks it IMPLEMENTED. Remote composition refuses unless the operator marker `sv_exec_accepted` is set, with tests in `crates/driver/src/exec_composer.rs` (`c1_defaults_to_unaccepted_and_the_snapshot_fixes_the_answer`, `the_refusal_names_the_unmet_gate`, `resume_refuses_every_handle_until_c1_is_accepted`). The marker is not a C1 record. A0 and G3 themselves remain owner decisions that code cannot check; G8 is a measurement, not a gate.

## Acceptance criteria status

Reassessed 2026-12-15 at `db57922759` from the records cited in each row, plus a code read. No builds or tests were run. This table closes the "remaining acceptance criteria were not reassessed" note in the STATUS.md 0047 row; that row is not edited here.

- **DONE:** an observed outcome is recorded (a live run, an owner ruling, or a code default read at the commit above).
- **OPEN:** known unmet. The blocker is named.
- **UNVERIFIED:** merged or present in code, but not observed working at the commit above, or a sub-claim has conflicting records.

| Criterion | Status | Evidence | Blocker or gap |
| --- | --- | --- | --- |
| A0 owner acceptance | DONE | Granted 2026-11-11 with C1-C4 (Decision record 2026-11-11). | None. |
| G2 remote invocation | DONE | 2026-10-19, PR #339: invocation `03d524aa-71d2-40ed-b92f-f1da843c63af`, 54/54 tests (Status in omp). | None. |
| G3 credential containment | DONE | Decided in [ADR 0085](0085-g3-credential-containment-for-remote-execution.md), accepted 2026-12-15; built and observed: E1 to E6, N1 to N8 (N8b ignored by design, D8.3), LP1 and LP2 done, LP3 failed and accepted as an exception, LP4 not run and not required by the S4 gate (ADR 0085 amendment 2026-12-23). ADR 0075's credential record does not count (References). | DONE 2026-12-23 on the owner's instruction: S1 to S3 observed, S4 recorded (ADR 0085 amendment 2026-12-23). |
| G4 local parity, F11 closed | UNVERIFIED | Audit 2026-10-21 (`pr-deferred-adr-audit-2026-10-21.md` §9) found F11e open for `cleanse`. `trust-mcp-cache-backlog.md:69` (resynced 2026-12-03) records it fixed by #267. Read here: `crates/driver/src/cleanse/production.rs:117` sets `include_workspace: false`, test at `:569`. | F11a-d and F11f rest on an earlier code read that was not repeated. `just test-pkg omp-envd` through the local backend is not recorded as run. |
| G5 capture correctness | UNVERIFIED | `capture_inputs` merged in #293; present at `crates/envd/src/workspace/operations.rs:1034`, test at `crates/env/tests/client.rs:1287`. | Presence only. The test result was not observed. |
| G6 structured results | UNVERIFIED | `BuildReport` and `BuildStatus` present in `crates/exec/src/report.rs`; merge commit `6dc2ef9318` (ADR 0047 S2-S3). | Presence only. No run recorded for a report built from cargo JSON and nextest JUnit. |
| G7 observability correlation chain | UNVERIFIED | `omp.exec.*` span names in `crates/observability/src/semconv.rs:408-412`; call sites in `crates/driver/src/exec_composer.rs` and `crates/exec-reapi/src/execute.rs`; PRs #318, #329, #351 per the audit. | Span names exist; the correlation chain across them was not observed. |
| G8 measured relief | OPEN | Unmeasured. Client CPU and memory numbers in #353 are not the explicit-remote relief measurement (ADR 0040 owns the threshold). | A relief measurement from jobs the user explicitly sent to run remotely. It gates no default (C3). |
| C1 credential containment before any remote backend | DONE | Owner accepted the condition 2026-12-07. The `sv_exec_accepted` marker is operator self-attestation, not a C1 record (Gate enforcement). The G3 record is [ADR 0085](0085-g3-credential-containment-for-remote-execution.md) (accepted 2026-12-15); C1 counts as satisfied only after its S1 to S3 are observed and S4 is recorded. | DONE with G3 (2026-12-23). |
| C2 ADR 0040 Gap 1 before stage-2 `RemoteExecution` | OPEN | Producer, reattach and orphan settlement exist in code but are off by default and unaccepted (C2 as-built note). | Acceptance of Gap 1. The `JobOwner::RemoteExecution` variant this row names is not needed (ADR 0040 D4, 2026-12-23). A live kill-and-resume run was done on 2026-12-23 (ADR 0085 O8, job `01MAGGQ1KEE147PSWHKFFS7BG6`); the mock-backend tests in `crates/agent/tests/jobs.rs` were not observed here, and the mock-backend tests in `crates/agent/tests/jobs.rs` were not observed here. |
| C3 acceptance creates no remote default | DONE | `SV_EXEC_POLICY` defaults to `AdwExecPolicy::LocalOnly` (`crates/driver/src/adw/remote.rs:71`); `SV_EXEC_ACCEPTED` defaults false (`exec_composer.rs:99`). Owner ruling 2026-12-06. | None. |
| C4 vendor removal and `ExecHost` move verified on their own | UNVERIFIED | Closure measured 2026-11-09: `omp-envd` is not in the `omp-exec-local` graph; `crates/envd/tests/it/exec_local_backend.rs` is the in-process proof. `crates/exec-buildbuddy` is absent from the workspace. | No recorded `just test-pkg` run for `omp-exec` or `omp-envd` on either change; macOS not run. |

## Amendment (2026-12-16): G3 and C1 evidence in the acceptance table

- The G3 row (reassessed 2026-12-15 at `db57922759`) says "E1 to E6 exist; N1 to N8 and LP1 to LP4 do not". That is stale. ADR 0085 O8 records E1 to E6 and N1, N2, N3 and N6 as observed passing at `78527d6410` (`d3eb60a6e3`; attestation `8972ce47ddf6`, 9 of 9, in `8460d432b4`). N4, N5, N7 and N8 have no test on `origin/omp2`. LP1 to LP4 are not done.
- G3 and C1 were marked DONE on 2026-12-23 on the owner's instruction (see the Acceptance table and the ADR 0085 amendment of that date). LP4 was deferred by the owner on 2026-12-16.
- `sv_exec_accepted` is false in user cfg. It is an operator override, not C1 evidence (ADR 0085 Implementation gate).

## References

- ADRs 0003, 0006, 0009, 0010, 0011, 0028, 0039, 0040 (and its 2026-10-10 amendment).
- [ADR 0075](0075-extension-credential-host-placement.md). Its credential record does not count toward C1; the G3 record is [ADR 0085](0085-g3-credential-containment-for-remote-execution.md).
- [ADR 0085](0085-g3-credential-containment-for-remote-execution.md). The G3 credential record (accepted 2026-12-15); C1 stays OPEN until its slices are observed.
- `docs/audits/remote-verification-trial.md`; `scripts/remote-verify.sh`; `.github/workflows/buildbuddy-remote.yml`; PR #250 (`506b7c143e`).
- Code: `crates/tools/src/shell.rs`, `crates/envd/src/exec.rs`, `crates/envd/src/workspace/operations.rs`, `crates/agent/src/jobs.rs`, `crates/tool/src/lib.rs`, `crates/journal/src/blob.rs`, `crates/driver/src/adw/production.rs`, `crates/driver/src/cleanse/production.rs`, `crates/app/src/adw_cmd.rs`.
