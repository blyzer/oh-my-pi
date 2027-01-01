# 0006. Policy on the trusted host; an obedient bounded stub in the sandbox

Status: accepted
Date: 2026-09-02
Area: runtime

## Context

The Factorio row of the envelope (0001) forces the placement question: when the repository and
tool input are hostile and no human is present, which process runs the tools? Three placements were
tried on paper; two fail.

**Executor in the VM.** The harness on the host asks a VM-resident executor to run tools. This
breaks on two facts:

- Programmatic tool use (Code mode, `Eval`) needs every tool in one namespace. Tools that touch
  harness state (session tree, settings, subagent spawn) and tools that touch environment state
  (files, processes) cannot be split by side, so the VM would need to reach back to the host.
- That reach-back is a duplex gateway from untrusted code into the trusted process. Either the
  gateway is open — and the VM can DoS the host — or it is rate-limited, and the harness is now
  rate-limiting its own VM on certain actions. Both outcomes add a second protocol for no gain.

**Driver in the VM.** Move the whole harness inside. Now the app's prompts and internal source are
inside the untrusted boundary. Fixing that means moving the app out and connecting over network RPC,
and moving session storage out — which requires granting the VM write access to session storage.
That is the duplex gateway again, with the same DoS and rate-limit problems, plus the leak.

**Stub in the VM.** A single obedient stub executes environment requests and streams results back.
The remaining hazard is bandwidth: a misused `Read` can return 2 GB, and the host must not let an
untrusted stream exhaust its memory or the model's context.

## Decision

The trust boundary is fixed as follows.

- The **host** MUST own session state, inference, policy, tool routing, approval, limits, and
  journaling. None of these move into the sandbox under any deployment.
- The **sandbox** MUST own only environment execution, reached through a small, obedient protocol.
  The stub NEVER initiates calls into host authority; it answers requests. The one bounded
  exception is the eval parent bridge, defined below.
- Every stream that crosses back from the sandbox MUST be bounded on the host side before the
  untrusted side can exhaust host memory or context (0009). Bounding is a property of the transport
  and the call-outcome path, not of the tool that happened to be invoked.
- The same host MUST be able to point the stub at a local process, a container, a VM, or a remote
  machine. Local use is the stub running in-process; it is not a different architecture. Today the
  environment side of every target is the full `omp-envd` binary. A separately minimized stub for
  remote, container, and VM targets is deferred to 0039 (remote control and factory workers, which
  currently place a full envd on each worker) and is not part of the decision in force.
- Extensions and custom tools are environment execution: they run on the stub side of the boundary
  or in a host-supervised unit the host can kill (0011), never inside the host's authority.
- **Exception: the eval parent bridge.** Code running in an `Eval` cell on the stub side MAY call
  back into the live parent session through `omp_envd::eval::ParentSessionHost`
  (`crates/envd/src/eval/bridge.rs`), which the host binds per session owner. The exception is
  bounded as follows.
  1. It is a host-granted capability, not an open gateway. The host binds the parent; each eval
     run holds an authenticated grant; a call is dispatched only if its name is in the grant's
     capability set, and the host withholds the name for any operation its parent does not
     implement.
  2. The callee is host code. Every bridged operation MUST be authorized by host-side policy
     (convars, limits, approval), never by anything the stub supplies. The stub receives only the
     typed result.
  3. The binding is a revocable lease. Retiring the parent binding revokes later
     calls.
  4. The set of bridged operations is closed: `__completion__`, `__agent__`, `__workpool__`,
     `__concurrency__`, `__budget__`, plus extension prelude helpers. Adding one is an amendment
     to this record, not a driver detail. Amended 2026-12-11: `__dyn__` (ADR 0025)
     joins the set as read-only discovery: `list`, `search` and `help` over the session registry,
     with no call variant in its request type. Its capability is advertised only when the session
     binds a registry, and it authorizes nothing, because it reads device metadata and never runs a
     device. Invoking a device from Eval stays on the ordinary registry call, which refuses
     list-only devices. Amended 2026-12-11: `__evalgate__` (ADR 0061, accepted by the owner
     2026-12-03) joins the set. It is dispatched only when the grant's capability set names it,
     and is withheld when `sv_evalgate_enabled` is false. The callee is host code: it reads and
     writes the flow store under host-owned storage, and approval for a stage is asked by the
     host, never by the stub. The stub supplies only the flow name, variant name, bounded result
     rows and a requested stage, and receives only typed results. Amended 2026-12-27: `__dispatch__`
     (ADR 0087, proposed) joins the set under the amendment of that date below; nothing is built.
  5. It is not a general duplex channel. Its behavior on remote targets is unspecified until 0039
     designs the remote worker protocol.

## Consequences

- Factorio is satisfied without making local use worse: the local path is the remote path with a
  cheaper transport.
- Duplex gateways from sandbox to host are prohibited, except the bounded eval parent bridge above.
  A tool that needs harness state is routed by the host; the sandbox never sees session storage.
- Code mode and `Eval` keep one tool namespace because routing is a host concern (0025, 0036).
- Cost accepted: extension authors see two filesystems — the host's and the sandbox's. Making that
  pleasant is the job of `@remote` (0036), not a reason to blur the boundary.
- Cost accepted: every effect crosses a framed protocol even locally. The frame is bounded and
  typed, which is the point.

## Amendment (2026-10-04)

The owner decided to keep the trust-boundary decision and to record the one place where the code
deliberately lets stub-side code call back into the host. `Eval` needs parent-session operations
(child workpools and, in the interface, completions, agents, concurrency and budget controls) from
inside a cell, and the code provides them through the authenticated `ParentSessionHost` bridge.
Rather than leave a standing contradiction with 'the stub NEVER initiates calls into host
authority', the decision now carves out that bridge as a bounded exception with explicit
conditions, the main one being that host-side policy, not the stub, authorizes each operation.
The owner also deferred the 'minimized stub for remote targets' part: today every target runs the
full `omp-envd` binary, and a smaller obedient stub is left to the remote-control and factory-worker
work in 0039, so it is no longer asserted here as current behavior. Whether the bridge as built meets
condition 2 was audited in the status section, which found one open gap (nested native-tool calls
through the bridge). The 2026-10-04 amendment below closed it; the status section lists what remains.

### Amendment: nested native-tool calls (2026-10-04)

The owner closed the open gap with a middle path:

- **Eval-level approval is the unit of prompts.** The enclosing `eval` invocation is admitted once,
  under its own effect envelope and approval policy. A nested `tool.<name>()` call never opens an
  approval prompt of its own.
- **Nested native-tool calls obey explicit deny and roster restrictions, without prompting.** A
  nested call to a tool whose resolved per-tool policy is `deny` (`sv_tools_approval`) is refused,
  and so is a call the invoking request's roster forbids: the `sv_tools` allowlist, a mode
  Director's bind (Plan, Vibe), a `turn_start` hook's `enabled_tools`, and Plan's confinement of
  `write` to the plan file. The refusal is a typed error in the cell that names the tool and the
  reason; it is never silent.
- **Per-call admission is a future option only**, once route- or session-scoped approvals exist,
  so a nested prompt could be answered without interrupting the cell for every call.

The roster restrictions are the agent's, not the environment's, so they travel with the call: the
agent snapshots one `omp_tool::ToolRestrictions` per model request (the live `sv_tools`
allowlist and Director binds, the hook filter, the hidden mounts the session never mounted; the
advertised roster itself is latched per session, ADR 0024), checks every call against it before any preview or execution,
and forwards it on `InvokeTool.restrictions` (`omp.env.v1.ToolRestrictions`). The environment hands
it to the eval cell through `IncomingParams::restrictions` and `RuntimeSnapshot::restrictions`
(host-only, never serialized to the child), and the parent side of the bridge applies it to each
nested call. Explicit `deny` overrides are bound into the bridge at composition, as for the `dyn`
builtin's nested admission.

### Amendment: plan-mode write confinement (2026-10-05)

The owner decided four follow-ups to the nested-call amendment:

- **Plan writes its plan file.** `write` creates `local://PLAN.md` (and the `local:/` shorthand)
  inside the invoking session's scratch root, the directory beside its journal. Before, the tool
  refused every `local://` target, so Plan could not write its own default plan file.
- **Subagents of a plan-mode parent are read-only.** A child spawned while the parent runs under
  plan mode, or by a read-only parent, carries a read-only ceiling (`sv_tools_read_only`) that its
  own cfg cannot lift: inheritance is a ceiling, like the `task` recursion limit. The ceiling is
  part of the same per-request `ToolRestrictions` snapshot the dispatch check uses. The ceiling is
  fixed for the child's life, so the child's latched wire roster (ADR 0024) is also capped at the
  read-only tools from its first request; the parent's wire roster is never narrowed by Plan.
- **The environment confines writes as well.** An invocation whose restrictions carry a plan file
  or a read-only ceiling runs inside a write scope, and the environment's writers refuse every
  change the scope does not admit, with a typed error. The dispatch check stays: it gives the
  model-visible message, and the environment is the safety net.
- **Hooks on nested calls.** Every fail-closed hook judges them: blocking `PreToolUse` hooks and
  extension `tool_call` hooks outside `OBSERVE` (amendment of 2026-12-29 below, rule 2). Every other
  hook fires only for the outer `eval` call.
  SUPERSEDED 2026-12-29, kept as history: "Hooks on nested calls are not implemented. Pre- and
  post-tool hooks fire only for the outer `eval` call, not for nested `tool.<name>()` calls inside a
  cell, because `omp-envd` dispatches no tool hooks. They will be addressed together with per-call
  admission (the proposed `sv_eval_nested_approval`) once route- or session-scoped approvals exist."

### Amendment (2026-12-29): blocking hooks judge nested tool calls

Owner decision of 2026-12-29, given on a form in which nothing was preselected. In full:

> Amend ADR 0006 to require approved mandatory and blocking PreToolUse hooks for every applicable
> nested eval tool invocation. Preserve the exclusion of nonessential lifecycle and advisory hooks.
> Route direct and nested calls through the same deterministic authorization pipeline. Enforce
> fail-closed behavior, prevent recursive hook loops, and verify that invocation origin cannot
> weaken security policy.

The rules below are the drafter's wording of that decision. They are built: `c7769dfda4` for
`PreToolUse` hooks, `cd2ba57228` for the `tool_call` hooks of extensions, and `237638fad6` for running
exactly the call that was judged. What is not built yet is in the table after the rules.

1. **One decision.** `LifecycleHooks::authorize_call` (`crates/contract/src/hooks.rs`) decides for
   the model's calls and for a cell's calls: the caller's rules (roster, and for a nested call the
   explicit `deny`), then the hooks, then the rules again if a hook changed the call. The payload
   records the origin (`model` or `eval`).
2. **Which hooks.** For a nested call, every hook that is fail-closed: the approved `PreToolUse`
   hooks that block when they fail, and the extension `tool_call` subscriptions whose failure
   policy is `DENY`. `tool_call` is fail-closed and a subscription cannot lower that, so this is
   every extension `tool_call` hook outside the `OBSERVE` phase. Hooks that fail open
   (`onFailure: "continue"`, `DEFER`), `async` hooks, observers and every other event do not run.
   A mandatory `PreToolUse` hook that is missing or changed refuses the calls it guards, as for a
   direct call.
3. **Which calls.** `tool.<name>()`, `read()` of an internal URL, and `output()`. `agent()` and
   `workpool()` (create and push) are judged as calls to `task`. Not judged, because they call no
   tool: `completion()`, `budget`, `concurrency`, `evalgate`, the read-only `dyn` catalog and
   extension prelude helpers. File or process access by the Python code itself is no tool call
   either: a hook on `eval` judges that code.
4. **Fail closed.** No session, a revoked binding (also when it ends while the hooks run), a failed
   or timed-out hook, or a requested approval refuses the call. The cell gets an exception that
   names the plugin and `PreToolUse`, or the extension and its hook.
5. **No loops.** A hook command is not a tool call, so no hook judges it. A hook that starts `omp`
   passes on `OMP_PLUGIN_HOOK_DEPTH`; at depth 3 hooks fail without running, under their own
   failure policy.
6. **Prompts are unchanged.** Eval-level approval stays the unit of prompts; a nested call never
   opens one. The deferral of `sv_eval_nested_approval` stands.

Where this record says elsewhere that no hook fires for a nested call, or that hooks on nested calls
are deferred, that is true from now on only for the hooks that rule 2 excludes.

#### Owner answers of 2026-12-29 on which hooks judge what

Three notes from two later forms of the same day, with nothing preselected. Each is OWNER-CONFIRMED and
verbatim. The readings are the drafter's.

On direct and nested calls:

> Mandatory blocking security hooks apply equally to direct and nested eval tool calls. Non-blocking
> observational hooks remain excluded from nested calls. Security hooks must fail closed and cannot be
> bypassed through recursion or alternative dispatch paths. Preserve historical decisions only as
> explicitly superseded history.

On an extension with a guard that fails to start (he chose to build the refusal that
`docs/py/05-hooks.md`, section 3.13, promises):

> Fail closed for every operation covered by an unavailable mandatory guard. Preserve unrelated tool
> execution. If guard coverage cannot be determined reliably, deny all potentially affected operations.
> Only trusted user authorization may disable optional guards; mandatory policies cannot be silently
> disabled.

On the flat form of `task` (he chose that guards always see the `tasks[]` shape):

> Normalize all accepted task argument forms into a single canonical typed representation before guard
> evaluation. Preserve model-facing compatibility. Reject ambiguous or conflicting representations.
> Revalidate effective arguments after guard modifications and ensure execution corresponds to the
> authorized representation. Add property-based tests proving equivalent inputs produce equivalent
> authorization decisions.

They add these rules:

7. **An unavailable guard refuses.** A guard is unavailable when its extension did not start, its
   registry was refused, its activation failed, its host was lost, or it is in quarantine. Every
   operation that it covers is then refused, for the model's calls, a cell's calls and agent starts.
   Operations that no unavailable guard covers go on. When the coverage cannot be known, every operation
   that it could cover is refused. Only the user can disable the extension; a project file, a model, a
   shell command in the sandbox and the extension itself cannot.
8. **One shape for `task`.** The model may still send either form, `{agent, task}` or
   `{context, tasks[]}`. The host turns both into the `tasks[]` form before any hook sees the call, and
   refuses arguments that mix the two. A changed call is checked again, and what runs is what was
   judged. Equal inputs in the two forms get the same decision.
9. **No other way around.** Every path by which a model, a cell, a `bash` command or an extension
   reaches a tool is judged by the blocking hooks of that tool. That includes `dyn <tool>`,
   `omp.devices.invoke` and, when it exists, `__dispatch__` (ADR 0087). SUPERSEDED: until 2026-12-29
   this record left the first two open and `__dispatch__` to the owner.

**Implementation note (2026-12-31).** Audited merged code at `d369a95751`: the guard-gap work is on `omp2`, not only `fix/guard-gaps`. This snapshot supersedes the 2026-12-29 build status; it does not release `__dispatch__` or its open F1 roster-check design.

| Part | State on 2026-12-31 |
|---|---|
| Rules 1 to 6 | built (`c7769dfda4`, `cd2ba57228`, `237638fad6`) |
| Rule 2, "a subscription cannot lower that" | built: host `seal_hook` rejects lowered guard failure policies (`SealedRegistryEvidenceError::LoweredGuard`, `crates/envd/src/exthost/extensions.rs`; `ecb4cfacfd`). |
| Rule 7 for a `PreToolUse` hook that is missing or changed | built (rule 2) |
| Rule 7 for an extension | built: `UnadmittedExtension::close` and guard lifecycle tracking close covered operations, conservatively including unknown coverage (`crates/envd/src/exthost/guards.rs`, `HookGate::closed_guard`; `5d3b10fdbe`, `884ea2b622`). |
| Rule 8 for an agent start from a cell | built (`237638fad6`, `crates/envd/src/eval/agent_start.rs`) |
| Rule 8 for the model's own `task` call | built: `canonicalize_tool_call` normalizes task arguments before hooks and after rewrites (`crates/contract/src/hooks.rs`). |
| Rule 9, `dyn <tool>` in a `bash` command and `omp.devices.invoke` | built: command and extension device calls use nested authorization (`crates/envd/src/devices_host.rs`, `exthost/control.rs`; `ecb4cfacfd`). Reentrant callbacks can answer while their callers wait (`18d6fd40c7`). |
| Rule 9, `__dispatch__` | the operation is not built. It must not be built without this rule; F1 below remains open. |

Regression sources include `crates/e2e/tests/p9_unavailable_guard.rs`, `crates/e2e/tests/p9_guard_calls.rs` and `devices_host.rs::a_guard_judges_the_devices_that_a_command_calls`. The live-guard fixture and CI wiring landed in `518077c601` and `7639bfee04`. The guard-gap branch merged in `0706484341`; its fixes also cover retried calls, workpool agent starts, MCP identity and `!`/`$` input. This audit read source and merged history; it did not rerun Rust tests.

**Workflow phase grants (2026-12-31).** Landed in `6b82c6f4de`, separately from the guard fixes: typed phase capabilities, one workflow preflight approval, checks before each phase and on resume (`crates/driver/src/adw/capabilities.rs`, `production.rs`), and private-repository commits imported after the phase (`git_hold.rs`). This does not grant unrestricted access to the project’s Git control files or claim that pushes, fetches and home-directory writes always succeed. The same capability contract for `omp cleanse` and the other execution entry points remains a proposal, not completed phase-grant work (`docs/research/adw-phase-grants.md`, “Other places where omp starts programs”). Ordinary sessions still have unsandboxed entry points; independently confined external execution is not verified. The sandbox gaps in `TASKS.md` remain open, as do `__dispatch__` and F1; F7 was closed by the owner-confirmed supplement below.

## Status in omp

**Status: Partially implemented.** Host-owned policy, approval and bounded transport are in place, and the eval parent bridge exists as the bounded exception. Nested native tool calls through the bridge obey explicit `deny` and the invoking request's roster restrictions without prompting, and so do the nested calls of an eval-defined tool a workpool worker calls, under the roster of the worker's request; plan mode confines writes to the plan file both at dispatch and in the environment, and subagents of a plan-mode parent are read-only (amendments above); the remaining gaps are listed below. The minimized remote stub is deferred to 0039. (Verified 2026-10-04 against `omp2` at `9eb26730`; plan-mode items re-verified 2026-10-05 on `claude/plan-mode-hardening` from `omp2` at `6bfa10e3`, by reading and by the tests named below; the sandbox-amendment route of item 1 under Verified re-verified 2026-10-07 on `feat/envd-approval-relay-daemon` from `omp2` at `1b648d0f74`, by reading; forwarded eval-defined tools and the nested-call write scope of item 3a verified 2026-11-04 on `fix/eval-tool-admission` from `omp2` at `fbaac5ecba`, by reading and by the test named in item 4.)

- Current ledger audit (2026-12-31): the guard fixes and workflow phase grants above are landed, not open build work. The other execution entry points, sandbox gaps, R6 real-denial fallback proof and `__dispatch__`/F1 remain separate; see `TASKS.md`. The older detailed observations below retain their stated verification dates and are not new runtime proofs.
- Host policy and bounded environment transport: `crates/envd/src/server/` (`mod.rs`, `dispatch.rs`), `crates/envd/src/tools/` (`hooks.rs`) (hook approval descriptions merged into one durable ticket by `crates/agent/src/dispatch.rs`; hook fencing in `crates/envd/src/tools/hooks.rs`), `crates/envd/src/{exec,process_store}.rs` (process leases, generation fencing, tree cleanup).
- Extensions and eval run in supervised child processes the host can kill (`crates/envd/src/{worker,exthost}`), consistent with the last rule.
- Minimized stub: not implemented. Remote, container and VM targets would run the full `omp-envd` binary. Deferred to 0039.
- Eval parent bridge, mechanism: `ParentSessionHost` (`crates/envd/src/eval/bridge.rs`, trait at line 831) is bound per session owner by `ProjectEnvironment::bind_eval_sdk_parent` (`crates/envd/src/lib.rs`), called from `crates/driver/src/headless/kernel.rs` (around line 2405). Each run holds a `BridgeGrant` (token and generation checked in `BridgeDispatcher::dispatch`); a name outside the grant's `BridgeCapabilities` is refused (`CapabilityDenied`); `SessionBridgeHost::capabilities` advertises `__completion__`, `__agent__`, `__concurrency__`, `__budget__` and `__workpool__` only when every bound parent reports the operation available; the binding is a `ParentBindingLease` and a revoked generation fails later calls (`eval bridge parent lease was revoked`). Behavior on remote targets is not verified.
- Eval parent bridge, production composition: the only `ParentSessionHost` implementations in the tree outside tests are `WorkpoolSessionHost` and `WorkpoolParentHost` (`crates/driver/src/subagent/workpool_scheduler.rs`). `WorkpoolSessionHost` reports completion, agent, concurrency and budget unavailable, so the production grant carries `__workpool__` and no other parent operation. The other four names are defined in the trait and exercised only by test hosts (`crates/app/tests/it/envd_contract.rs`, `crates/envd/src/eval/process.rs`). Found 2026-11-04, by reading at `fbaac5ecba` (observed on a built binary in `docs/research/adw-on-eval-vs-omp-adw.md`, section 4): in a composed kernel this binding is never found, so no eval cell runs. `compose_kernel` binds the parent under the journal file stem (`bind_eval_sdk_parent(id, parent)`, `crates/driver/src/headless/kernel.rs`), the dispatcher's environment principal is the SHA-256 of the journal path (`ExternalDispatchRequest::session_id`, `crates/agent/src/dispatch.rs`), and `SessionBridgeHost::freeze_runtime` refuses the cell with `eval bridge parent session is not bound for this owner`. The workpool scheduler's owner is the same stem, so `LocalEvalDefinedToolHost::owner_session` would also miss the kernel's `[digest, "kernel"]` session for a forwarded call. Neither is changed here.
- Is each bridged call authorized by host policy? `__workpool__`: yes, in the host's own terms. `SchedulerRegistry::bridge_call` refuses eval-defined tools unless `sv_eval_tools_enabled` (`ConWorkpoolPolicy::eval_tools_enabled`), and `KernelWorkpoolLauncher::spawn` (`crates/driver/src/subagent/workpool_runtime.rs`) refuses a worker past the `sv_task_recursion_depth` ceiling, for an agent in `sv_task_disabled_agents`, or at `sv_task_max_concurrency` active subagents. Workers are child kernels built through `compose_kernel` in isolated workspaces, so their tool calls use the child's normal loop. No interactive approval or `AdmissionGate` runs for the bridge call itself: the enclosing `eval` invocation is admitted once with the effect envelope from `eval_effects()` (`crates/tools/src/eval.rs`, line 1304: any command with network, writes to `**`, `subagents: u32::MAX`, unbounded inference), so pool creation and push are bounded by the convar limits above, not by a per-call approval. `__completion__`, `__agent__`, `__concurrency__`, `__budget__`: no production implementation, so not reachable; a future host MUST enforce rule 2 of the exception when it adds one.
- `__dyn__` (amended 2026-12-11): authorized as discovery only. The host serves `list`, `search` and `help` from the bound registry (`crates/envd/src/eval/bridge.rs`, `dyn_catalog`); no policy gate applies because nothing runs. The device registry decides what is visible: the config device is in it only when the composing session's `DeviceGate` mounted it (ADR 0025 `Status in omp`). Tests: the `dyn_*` tests in `bridge.rs` and `dyn_lists_the_config_device_only_where_the_session_gate_mounts_it` in `eval/bridge.rs`.
- `__evalgate__` (amended 2026-12-11): not implemented. The amendment seals the name and its bounds ahead of ADR 0061 slice R2, which adds the op, its capability bit and the reserved prelude name `evalgate` in `crates/envd/src/eval/bridge.rs`. Until R2 lands, the set of built operations is unchanged.
- `__dispatch__` (amended 2026-12-27): not implemented. The amendment seals the name and its bounds ahead of ADR 0087's dispatch slice (S2); the only `__dispatch__` text under `crates/` is a test comment saying the operation does not exist (`crates/app/tests/it/envd_contract.rs:600`). Until that slice lands, the set of built operations is unchanged.
- Nested native-tool calls (`tool.<name>()` in the Python prelude), formerly the open gap. `SessionBridgeHost::capabilities` still grants every native registry tool except `eval`, and `RegistryBridgeHost::call` still calls `Registry::invoke` directly, but every nested registry call now passes `SessionBridgeHost::admit_nested` first (`crates/envd/src/eval/bridge.rs`): an explicit `deny` override refuses with `BridgeHostError::ApprovalDenied`, then the cell's `ToolRestrictions` refuse with `BridgeHostError::RosterRestricted` (the same `RosterDenial` text the agent journals). Both surface in the cell as a `RuntimeError` naming the tool and the reason, exactly as other bridge errors surface. `allow` and `prompt` policies, and the approval mode's tier, are not consulted for nested calls: the `eval` admission is the prompt. The privileged parent operations (`__workpool__` and the others) and prelude helpers are not roster tool names and are not roster-checked. A cell takes the restrictions it applies at one point, `EvalExec::runtime_snapshot(owner, session, restrictions)` (`crates/tools/src/eval.rs`): `eval@1` and `py_eval@1` pass their invocation's `IncomingParams::restrictions`, and a forwarded eval-defined tool those of the request that named it (item 4 under Verified).
- Agent-side dispatch check (the guard `crates/agent/src/directors/plan.rs` refers to): `Dispatcher::check_roster*` against the request's snapshot, at `ToolCallStarted` (before an execution unit opens, so a refused `edit` never previews), at the non-streamed `ToolCallReady`, after a `tool_call` hook rewrites the target, on `retry_tool_tail`, for provider workflow actions, and before inline sloppy-edit recovery. It covers native, session and host tools. A refused call is journaled faithfully and settles as `CallOutcome::policy_denied` with code `tool.roster.restricted` (`Dispatcher::deny_prepared`). Plan's `write` opens no unit until its committed `path` passes the plan-file check (`omp_tool::plan_target_matches`: lexical, fail-closed; `..`, backslashes, percent escapes, absolute-vs-relative mismatches and any other spelling are refused).
- Verified (by reading, unless a test is named):
  1. `bash` through the bridge: the exec sandbox applies, because `ExecHost` compiles it from host settings for every shell session it opens (`crates/envd/src/exec.rs`, `active_sandbox`), whoever calls the tool. The per-invocation command approval does not apply: it is the server's `AdmissionGate` for an `InvokeTool`, and a bridged call has none; the `eval` admission stands in for it. A nested call runs with the approval relay of the invocation that started the cell. The cell captures `tools::invocation_approvals()` beside `write_scope::current_invocation()`, and each bridge task re-enters it (`with_invocation_approvals`), so a sandbox-amendment prompt from a bridged `bash` reaches the connection that issued the `eval`. If that connection relays no approvals, the existing order applies: the host route if one is bound, otherwise fail closed. A session-scoped network grant stays with the deciding relay or route (see 0028). This prompt is an environment sandbox amendment, not a per-call admission; "eval-level approval is the unit of prompts" is unchanged.
  2. Pre- and post-tool hooks (updated 2026-12-29): for a nested call the fail-closed hooks run, which are blocking `PreToolUse` hooks and extension `tool_call` hooks outside `OBSERVE` (`LifecycleHooks::authorize_call`; `c7769dfda4`, `cd2ba57228`). `call_open`, `tool_execution_start`/`_end`, `tool_result`, observers and hooks that fail open run for the enclosing `eval` call only. The table in the amendment of 2026-12-29 says what is not built yet. SUPERSEDED, kept as history: "none fire for nested calls [...] and `omp-envd` dispatches no tool hooks at all. Not implemented, by decision: they come with per-call admission".
  3. Plan and `write`. Dispatch confines `write` to the plan file while Plan is active (agent test `plan_mode_refuses_hidden_tools_and_off_plan_writes_at_dispatch`, envd tests `nested_calls_obey_the_invocation_roster_and_plan_file_scope` and `cell_nested_calls_obey_the_invocation_roster`); `edit`, `ast_edit`, `bash` and `eval` are not in `PLAN_TOOLS` and are refused by name. `hub`, which is in `PLAN_TOOLS`, could start, restart and feed input to processes; while plan mode or the read-only ceiling applies it keeps its peer and observation operations only (rule `director:plan/processes`, agent test `plan_mode_keeps_hub_off_processes`). `write` to `local://` was refused by the tool itself before this change (`reject_uri_like_target`: "local:// targets are not supported yet", reproduced by running `local_targets_reach_the_documents_as_plain_writes` against the old tool), so Plan could not write its default plan file; it now resolves inside the invoking session's scratch root (`crates/envd/src/tool_url/local.rs`, envd tests `write_creates_the_local_plan_file_in_the_session_scratch_root`, `local_writes_refuse_symlinks_that_leave_the_scratch_root`). That root is now the directory beside the session's journal (`<sessions>/<stem>/local`), which the app's plan review, session deletion and `omp gc` use; before, `local://` was keyed by the dispatcher's principal (the SHA-256 of the journal path), so the plan review could not see a plan the agent wrote and `omp gc` treated the directory as orphaned (envd test `a_journaled_session_writes_its_plan_beside_its_journal`).
  3a. Environment write scope (`crates/envd/src/write_scope.rs`). The two guards found dead are resolved. The `InvocationExecutionPolicy` plan denial (`crates/envd/src/server/mod.rs`, `server/dispatch.rs`) no longer reads the untyped `omp/execution-mode` and `omp/plan-yolo` props, which no client set: it derives a `WriteScope` from the typed `InvokeTool.restrictions` the agent already sends (`plan_file`, and the new `read_only_ceiling`), runs the native executor inside it, and at `ArgsCommitted` refuses a tool that could write around the scoped writers (a tool whose processes the exec sandbox confines, `Confinement::ExecSandbox`, since its declaration leaves those effects out; or an envelope that runs commands, spawns subagents, or writes documents through anything but `write`, `edit` and `lsp`). Its old exemption of every `local://`, `vault://` and `sandbox://` target and the yolo prop are removed: the scope admits the plan file only, and the yolo hand-off exits Plan, so the next request carries no plan file. `omp_edit::PathPolicy::plan_active` and `enforce_write` are removed: they belonged to the `omp_edit::Session` pipeline, which no production writer uses, and their rule (any `local://` file writable) was looser than the plan-file rule. Inside the scope, every write the environment owns is admitted only for the plan file: the document authority client (`crates/envd/src/docs.rs`: text, create, delete and move transactions, including lease-addressed ones, which fail closed; directory, removal, rename, copy, link and permission requests) and the tool document host's direct writers (`crates/envd/src/tool_document.rs`: plain writes outside the workspace, `local://` included, before any parent directory is created; archive members; SQLite rows; SSH, vault and RPC-host resources). The refusal is the typed `omp_tool::WriteScopeDenied`: `DocumentError::WriteScope` at the authority client, and the write tool journals it as its durable `Fault::WriteScope` (special writes through `backends::Fault::WriteScope`), not as `Fault::Document` text (omp-tools test `write_scope_denials_are_durable_typed_faults`). The scope is per invocation, so it clears when Plan ends. `run_cell` hands the bridge task of each nested `tool.<name>()` call the scope it finds on its own task (envd test `cell_nested_calls_run_in_the_invocations_write_scope`, which calls `run_cell` inside a scope), but `ProcessEvalExec::start_run` runs every cell on a task it spawns, which inherits no task-local, so in production a cell's nested calls see no scope (found 2026-11-04, by reading; not changed). No production path reaches that gap: `eval` is refused at the boundary while a scope applies, and a forwarded eval-defined tool at dispatch (item 4). Joined proofs over the environment wire: `plan_mode_invocations_change_only_the_plan_file` (off-plan writes refused, the plan file written, `ast_edit` refused at the boundary, an unscoped write after Plan succeeds; `bash` is covered by the server unit test `write_scopes_refuse_tools_that_write_around_the_scoped_writers`, which feeds it the production `bash@2` spec) and `read_only_subagent_invocations_change_nothing`. Writers that bypass the scope: processes (`bash`, `eval`, `hub start`, `dyn` devices; refused by name at dispatch and, for envd invocations, at the boundary: `bash` and `hub` by their `ExecSandbox` confinement marker, since `bash@2` declares no effects and was not refused there before the typed confinement marker amendment of 0028, and `eval` by its declared commands); `ast_edit`, which stages and applies with `std::fs` (refused by name and at the boundary); the eval prelude's own `write()` helper, which writes from the Python worker (eval is refused); the privileged mutation intent (`PrivilegedMutationIntent`, a human-approved, ticketed connection request outside any invocation); language-server-initiated edits (`workspace/applyEdit`) and DAP sessions inside the document server; extension-host (worker-route) tools, which the boundary refuses only when their declared envelope writes; and user or editor writes, which are deliberately outside any invocation.
  4. Other paths that reach a tool without the request's roster: RPC host tools (`set_host_tools`) and session tools are dispatched by the agent loop and are covered. Provider workflow actions, `retry_tool_tail` and inline sloppy-edit recovery were in the same class and are fixed. Subagent compositions (`task`, `hub`, workpool workers) run child kernels with their own composed roster. Verified: `Ctx::seed_child` seeded the parent's effective `sv_tools` (Plan's bind included, `write` with it) as a plain inherited allowlist, and the child's class cfg replaces it (driver test `children_of_a_plan_mode_parent_inherit_a_read_only_ceiling`); Plan's plan-file rule never reached the child. Now every child of a plan-mode parent, and every descendant of a read-only child, carries `sv_tools_read_only` (`configure_child`, `crates/driver/src/subagent/spawn.rs`), set after its cfgs and script read-only, and its kernel caps the advertised roster and dispatch at `PLAN_READ_ONLY_TOOLS` (rule `parent:plan/read_only`, agent test `a_read_only_subagent_cannot_write_whatever_its_allowlist_says`); its `InvokeTool.restrictions` carry the ceiling, so the environment refuses its writes too. A child revived after the parent left Plan is not read-only. Eval-defined tools forwarded to workpool workers, formerly open (their handler's cell ran with no roster, so only explicit `deny` applied to its nested calls), now obey the calling request's roster. The call itself is an ordinary call of the worker's model: the worker's dispatch checks it against the worker's roster and admits it at the `exec` tier its undeclared envelope registers. `Registry::invoke_host` hands every host tool executor the request's restrictions (`HostToolInvocation::restrictions`, `crates/tool/src/registry.rs`), as the environment receives them on `InvokeTool.restrictions`; the executor `EvalSessionControl::host_tools` installs in a worker's registry (`crates/tools/src/eval.rs`, called by `KernelWorkpoolLauncher`) passes them to `EvalSessionControl::invoke_tool`, and the handler's cell takes them at `EvalExec::runtime_snapshot`, so its nested calls meet the same `SessionBridgeHost::admit_nested` as a direct cell's (envd test `forwarded_eval_tool_calls_obey_the_calling_requests_roster`: the nested `read` the roster allows runs, the nested `write` it forbids is refused and never runs). The roster is the worker's request's, not the parent's, because the worker's model named the call. No forwarded cell runs under a write scope: Plan binds `sv_tools` to `PLAN_TOOLS` and the read-only ceiling caps calls at `PLAN_READ_ONLY_TOOLS`, neither of which names an eval-defined tool, so the worker's dispatch refuses such a call by name before any cell starts, as it refuses `eval` (by reading). Not implemented, by decision: per-call admission of a forwarded handler's nested calls, as of every nested call (amendment above). The privileged bridge operations (`__workpool__` and the others) and prelude helpers are not roster tool names and are not roster-checked. `dyn` builtin devices keep their own `DynamicAdmission` (explicit deny plus prompt) and are reachable whenever `bash` is. Extension-host connections call tools through `InvokeTool` with an `AdmissionGate` but carry no agent roster, because they are not model calls. The standalone CLI tool command (`crates/app/src/standalone_tool_cmd.rs`) is user-invoked, not a model call. Also found: the `ResourceMaterializer` and MCP manager key their `local://` root by the composition's runtime id, a third root unrelated to the session's.

### Implementation notes (carried over)

Primary implementation: `crates/envd/src/server/` (`mod.rs`, `dispatch.rs`). Host policy and bounded environment
transport are implemented. The live `web_search@2` path is session-local policy: `omp-driver`
binds the one production inference facade into `omp-envd`'s search bridge, while provider HTTP
execution remains in the bounded host transport. Lifecycle-hook approval descriptions are generation-fenced in
`crates/envd/src/tools/hooks.rs`, then merged with native admission into one Core-owned durable ticket by
`crates/agent/src/dispatch.rs`; extension hosts never own or await the human
decision. Project daemon lifecycle stays behind the same typed boundary:
`crates/envd/src/{server,exec,process_store}.rs` owns readiness, durable generation fencing,
persistent-process idle leases, no-replace owner listeners, crash recovery, and bounded process-tree
cleanup, while `crates/app/src/{cli,ps_cmd}.rs` only dispatches and presents public operations. Gap:
remote/container/VM targets still use the full envd binary rather than a separately minimized stub.

## References

- The Harness Playbook, "The runtime" — "The sandbox should execute, not decide"
- 0001 (Factorio row), 0007 (filesystem form of this boundary), 0009 (bounding), 0011 (kill
  boundary), 0036 (`@remote` makes the boundary pleasant)
- `docs/architecture/processes.md`, `docs/architecture/crates.md`
- `crates/envd/src/{server/,admission.rs,exec_sandbox.rs,sandbox_proxy.rs,worker.rs}`,
  `crates/env/src/client.rs`

## Amendment (2026-12-16)

Corrections to `Status in omp`, read against `omp2` at `9698bb4e85`:

- `__evalgate__` is implemented. The bullet above that calls it not implemented predates ADR 0061 slice R2 (landed 2026-12-14 per the 0061 row of `STATUS.md`). `EvalgateParentHost` (`crates/driver/src/evalgate_host.rs:203`) decorates an inner `ParentSessionHost`, forwards every other operation, and answers `__evalgate__`. `evalgate_available` (`crates/driver/src/evalgate_host.rs:282`) reads `SV_EVALGATE_ENABLED`, default off (`crates/envd/src/eval/bridge.rs:55`). The bridge advertises the capability only when every bound parent reports it (`crates/envd/src/eval/bridge.rs:1149`).
- Production composition is no longer only `WorkpoolSessionHost` and `WorkpoolParentHost`. `compose_kernel` binds `EvalgateParentHost` wrapping `WorkpoolParentHost` (`crates/driver/src/headless/kernel.rs:3370`) through `bind_eval_sdk_parent` (`crates/driver/src/headless/kernel.rs:3388`). The production grant carries `__workpool__`, and `__evalgate__` while the convar is on. `__completion__`, `__agent__`, `__concurrency__` and `__budget__` still have only test hosts.
- Citations moved. The `ParentSessionHost` trait is `crates/contract/src/eval_bridge.rs:100`, not `crates/envd/src/eval/bridge.rs` line 831. `ProjectEnvironment::bind_eval_sdk_parent` is `crates/envd/src/lib.rs:1539`. `eval_effects()` is `crates/tools/src/eval.rs:1464`.
- Not re-verified: the 2026-11-04 finding that a composed kernel binds the parent under the journal stem while the dispatcher's principal is the path digest. The code still derives the two ids that way (`crates/driver/src/headless/kernel.rs:3265-3268`, `crates/agent/src/dispatch.rs:2312-2317`). No eval cell was run to see whether the bridge is now found.

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation): sandbox amendments from bridged calls

A nested call runs with the approval relay of the invocation that started the cell, exactly as it runs in that invocation's write scope. The cell captures `tools::invocation_approvals()` beside `write_scope::current_invocation()`, and each bridge task re-enters it (`with_invocation_approvals`). A sandbox-amendment prompt from a bridged `bash` therefore reaches the connection that issued the `eval`. If that connection relays no approvals, the existing order applies: the host route if one is bound, otherwise fail closed. This prompt is an environment sandbox amendment, not a per-call admission. "Eval-level approval is the unit of prompts" is unchanged, and the "pre-existing exception" sentence in Status item 1 is replaced by this rule.

### R6 implementation: sibling task-locals

`invocation_reflection` travels with approvals: a nested `dyn reflect` must synthesize on the invoking connection's session, not the host's. The executor captures both relays before spawning the cell task, re-enters them there, then `run_cell` captures them for each bridge task. It also preserves the write scope across the first spawn. `with_invocation_approvals` is already public in `tools/bridges.rs`; no visibility change is needed.

`invocation_builtins` does not travel. It is the opt-in builtin set admission analysed for a particular native invocation (ADR 0054), not a connection identity. Nested calls have no per-call admission: the enclosing eval's analysis is not an analysis of a nested command. The existing `ExecHost::admitted_or_host_builtins(None)` path uses the host's current set. Carrying the enclosing snapshot would claim an analysis the nested command never had and can pair it with a shell session opened under a later set, yielding `StaleSessionBuiltins`. Changing that contract belongs to the named-consumer gate below.

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation): O-11

The 2026-10-04 deferral of per-call admission (`sv_eval_nested_approval`) and of hooks on nested calls stands. Session-scoped approvals now exist (`ApprovalScope::Session`), so that precondition is met. It is necessary but not sufficient. The deferral is reopened only by a named consumer: an extension or hook that must observe nested calls, or a reported case where a nested call needed its own prompt. No slice follows. [SUPERSEDED 2026-12-29 by the owner as to hooks: fail-closed hooks judge nested calls. The deferral of per-call admission stands.]

## Amendment (2026-12-27): `__dispatch__`

**Provenance and status.** The text of this amendment is the one drafted in ADR 0087, "The ADR 0006 amendment (gate item 3)": Part 1 from a 3-0 council, Part 2 from a 2-1 council resolved to the majority. The owner confirmed that text on 2026-12-25 and directed on 2026-12-27 that it be applied here ("correct those texts on ADR 0006 based on what it come from ADR 0087"). ADR 0087 had set its own acceptance as the condition for this edit; the owner's instruction replaces that condition for the edit only. **ADR 0087 is still Proposed, and nothing here accepts it or releases a build slice.** The two open findings below must be closed before `__dispatch__` is built.

Decision rule 4's closed set of bridged operations gains `__dispatch__` (ADR 0087 D4). The four bounds of the bridge exception hold for it.

1. **Granted, not open.** `__dispatch__` is advertised only to a cell started by an `eval` call that carries `orchestrate`, and only while `sv_orchestrate_enabled` is on, as `__evalgate__` is advertised only under its convar. That cell's `BridgeCapabilities` hold the tool grant and `dispatch`, and nothing else. The envd-local `Registry::invoke` route is absent in that cell. Test: `dispatch_op_absent_without_orchestration_grant`.
2. **Host policy alone authorizes.** The stub sends a typed request that names a tool, a revision and arguments. It holds no grant, envelope or budget. The host decides: the driver's `OrchestrationHost`, reached through the `ParentSessionHost` trait (`crates/contract/src/eval_bridge.rs:100`). Tests: `orchestration_host_refuses_ungranted_tool_without_prompt`, `orchestration_host_applies_tool_restrictions_plan_mode`.
3. **Revocable lease.** The grant is retired when the `eval` call settles.
4. **No recursion.** `eval` is never granted. Test: `orchestration_host_never_grants_eval`.

Two nested paths now exist, and this record names both. The ordinary `tool.<name>()` path of the 2026-10-04 amendment is unchanged: it runs through the envd-local registry, leaves no journal record of its own, and obeys explicit deny and roster restrictions (ADR 0087, provisional O3). `__dispatch__` goes through the host's tool executor and is journaled before the tool runs (ADR 0087 D4 and D8).

Until ADR 0087's dispatch slice lands, the name is sealed and nothing is built, as `__evalgate__` was sealed on 2026-12-11 ahead of ADR 0061 slice R2.

### Per-call admission (O-11), reopened for `__dispatch__` only

**Per-call admission (O-11), reopened for `__dispatch__` only.** The named consumer is the owner decision of 2026-12-25 on ADR 0084 placement 2. Under an orchestration grant the host decides each nested call against the envelope admitted once for the enclosing `eval`. The decision is made on the host and never opens a prompt, so "Eval-level approval is the unit of prompts" is unchanged. For ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands. [SUPERSEDED 2026-12-29 by the owner as to fail-closed hooks, for ordinary nested calls and for `__dispatch__`: amendment of 2026-12-29, rules 2 and 9.] `invocation_builtins` still does not travel (R6).

This supersedes the council ruling of 2026-12-16 on O-11 for `__dispatch__` only. The minority variant (keep O-11 closed and name phase 3 `bash` as the consumer) was not adopted; ADR 0087 records it.

### Checks that hold for `__dispatch__` (owner-confirmed 2026-12-27)

**Provenance.** This is the supplement drafted in ADR 0087 ("Supplement for F7") to answer finding F7 below. On 2026-12-27 the owner answered it on a form (the fourth form of that day, question 3, "ADR 0087 F7, the supplement to ADR 0006"). His answer, verbatim: "Yes, with two additions council members asked for: tie the size limits to D7, and say that the roster, write-scope and stream limits apply to \_\_dispatch\_\_ too". The answer differs from the option the form preselected, so it is the owner's choice. The option text was drafted by the agent. The two additions are the bounds in check 3 and the whole of check 6; their wording is the drafter's reading of the owner's words, and ADR 0087 records that reading. This closes F7. It does not close F1, it does not accept ADR 0087, which is still Proposed, and it releases no build slice.

**Checks that hold for `__dispatch__` (ADR 0087 G2, G4, G5).**

1. **Deny and roster before anything runs.** For each nested call the host checks explicit `deny` and the roster restrictions of the request that named the enclosing `eval`, on the committed arguments. It does so before any preview or execution and before the journal records an admission. A check that fails, or that cannot run, refuses the call. The restrictions travel with the dispatched call, so the environment still confines writes.
2. **Two revocations.** Bound 3 of decision rule 4 is unchanged: retiring the parent binding revokes later calls. The orchestration grant is also retired when the `eval` call settles. Either event refuses every later `__dispatch__`.
3. **Bounded on the host, by ADR 0087 D7.** Before it decodes the request the stub sends, the host bounds it by `sv_orchestrate_max_output_bytes`, the ceiling of D7's byte budget. It bounds the result it returns to the stub by D7's counter of bytes returned into the child (ADR 0087 D4 step 5).
4. **Ordinary calls keep the R6 rule.** "Nested calls have no per-call admission" (R6) is true of ordinary nested `tool.<name>()` calls. For `__dispatch__` the host decides each call against the admitted envelope and never prompts. `invocation_builtins` does not travel on either path.
5. **An exception, not the criterion met.** The council ruling of 2026-12-16 reopens O-11 only for a named consumer: an extension or hook that must observe nested calls, or a reported case where a nested call needed its own prompt. The reopening for `__dispatch__` rests on the owner decision of 2026-12-25 as a deliberate, owner-confirmed exception. It is not a finding that the 2026-12-16 criterion was met.
6. **The earlier checks of this record hold too.** The roster snapshot of the request that named the enclosing `eval`, explicit `deny`, the check before any preview or execution, the write scope the environment enforces, and the host-side bounds on every stream that crosses back hold for `__dispatch__`, as they hold for ordinary nested calls. The two tests that bound 2 above names are examples of these checks, not the whole list.

### Open before this takes effect

The review of ADR 0087 on 2026-12-26 found the intended design compatible with host ownership, the bounded bridge and eval-level prompting, but found that the text above does not show that every invariant of this record is kept:

- **F1 (High).** "The direct route to the session executor can skip the dispatcher's roster checks; `prepare` is not the check." `Dispatcher::check_roster` and `check_roster_arguments` are separate methods that the agent loop calls at its own sites, so a route that does not pass through the loop does not run them. The design must say how they run for `__dispatch__`.
- **F7 (Medium). Closed 2026-12-27.** "The 0006 amendment text does not by itself preserve every 0006 check." The owner confirmed the supplement with two additions; its text is "Checks that hold for `__dispatch__`", above. His answer does not cover F1, which stays open.
