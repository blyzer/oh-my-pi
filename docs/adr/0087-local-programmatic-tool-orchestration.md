# 0087. Local programmatic tool orchestration

Status: Proposed 2026-12-25 (no implementation authorization; owner questions O1 to O5 open)
Date: 2026-12-25
Area: tools

## Context

### The owner decision

ADR 0084, section "Owner decisions of 2026-12-25 on placement 2 and P1-Q1", records this bullet (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:353-358`), quoted verbatim:

> - **Placement 2: keep the local execution boundary (owner, 2026-12-25; this replaces the owner's earlier answer of the same day).** Owner text: "Maintain the local execution boundary. Reject vendor-hosted programmatic tool calling and code execution. Introduce a provider-independent local programmatic tool orchestration capability using isolated runtimes, typed contracts, scoped capability authorization, resource budgets, and auditable tool dispatch. Preserve ordinary external model inference and authorized client-side tool calling. Do not permit silent fallback to vendor-hosted execution."
>   - Rejected: Anthropic `code_execution` and OpenAI `programmatic_tool_calling`, and any other vendor-hosted code execution (consistent with `AGENTS.md:570`).
>   - To build: a provider-independent local programmatic tool orchestration capability. It runs model-written orchestration in isolated runtimes, calls tools through typed contracts, authorizes each capability within a scope, enforces resource budgets, and records every tool dispatch for audit.
>   - Preserved: ordinary external model inference, and client-side tool calling that is authorized.
>   - Forbidden: any silent fallback to vendor-hosted execution. When the local capability cannot run, the request fails or degrades visibly; it never routes to a hosted tool.
>   - Superseded: the earlier answer (a local loop in the embedded CPython runtime behind an on/off setting). The runtime choice and any setting are now part of the design, constrained by the locked runtime rules.

The quoted bullet cites `AGENTS.md:570`. The vendor-tools lock is at `AGENTS.md:580` ("No vendor server-side tools (lock-in)."). The advisor ruling asks for that line in ADR 0084 to be corrected; this record cites `:580`.

### Why vendor-hosted mechanisms are rejected

- `AGENTS.md:580` is a locked deviation: no vendor server-side tools, because they lock the harness to one vendor.
- The owner rejected Anthropic `code_execution` and OpenAI `programmatic_tool_calling` by name on 2026-12-25, with every other vendor-hosted code execution.
- ADR 0006 gives the host ownership of tool routing, approval, limits and journaling. A vendor-hosted loop runs the program and dispatches tools outside that boundary, so the host can neither authorize nor journal the calls before they run.

### Constraints that decide the shape

Council citations below are against `a5be0ffff5`. The advisor checked the load-bearing ones at `e8d2580881`, which adds only an attestation record over that commit.

- **Runtime.** `AGENTS.md:557-558` and ADR 0036 (decisions 1, 2 and 5) allow only the embedded free-threaded CPython, in a child process the host can kill. WASM, QuickJS, Deno and any JavaScript sandbox are excluded.
- **Roster.** ADR 0024 (rules 3 and 4) keeps a rarely used capability out of the permanent roster. ADR 0025 puts an open-ended operation set behind a code surface, and `eval` is that surface.
- **Trust boundary.** ADR 0006 closes the set of bridged operations (`__completion__`, `__agent__`, `__workpool__`, `__concurrency__`, `__budget__`, `__dyn__`, `__evalgate__`). A new operation needs an amendment to ADR 0006.
- **`eval` already calls tools, but not in a way that meets the owner text.** `tool.<name>()` inside `eval` works today (ADR 0006, 2026-10-04 amendment). It is:
  - not scoped: `SessionBridgeHost::capabilities` grants every native tool except `eval` (`crates/envd/src/eval/bridge.rs:1106-1164`);
  - not routed through the host: `RegistryBridgeHost::call` calls `Registry::invoke` inside envd (`crates/envd/src/eval/bridge.rs:1029-1044`);
  - not journaled: the only trace is a `tracing::info!` on a refusal (`crates/envd/src/eval/bridge.rs:1016-1023`).

### Review record

- The EGM council wrote the design this record adopts. It read code and ADRs and ran no tests.
- A reviewer returned NOT READY. A judge returned "pass with conditions".
- The advisor ruled on 2026-12-25: the reviewer's verdict stands. The council's direction is adopted, but the design is not ready to be accepted. The judge's findings 1, 2, 3 and 5 are adopted as conditions.
- The advisor found two mechanisms that do not exist as the council described them:
  - **Nested calls would prompt.** `ExternalDispatchRequest` has no pre-admitted or envelope field (`crates/agent/src/dispatch.rs:214-240`). `EnvToolExecutor` holds an `ApprovalRoute` and turns every admission query into a prompt (`crates/driver/src/headless/kernel.rs:676-686`). `eval` has no `scopes_invocation_effects` hook, so the one-time envelope admission is new work, not reuse.
  - **The write-ahead journal path is unnamed.** `call_update` rejects the `kernel` key (`crates/session/src/session.rs:995-996`), and the council names no route by which the driver host reaches the session. The existing seam is `Up::SessionMutation` (`crates/agent/src/dispatch.rs:514`) through `SessionMutator`, whose `mutate` is `pub(super)` to the subagent module (`crates/driver/src/subagent/workpool_scheduler.rs:68`).

## Decision

This section states the shape the advisor adopted. It is a proposal. Rules D6 and D8 depend on mechanisms that the implementation gate still requires this record to specify.

**D1. Vendor-hosted execution is never used.** The harness MUST NOT serialize a hosted-execution tool type (`code_execution`, `programmatic_tool_calling`, `code_interpreter`, `allowed_callers`) on any codec. No setting exists, and none MUST be added, that enables vendor-hosted execution.

**D2. Trigger: an `orchestrate` object on `eval`.** The capability is a scoped mode of the existing `eval` tool, not a new roster tool.

```text
eval { i, language: "py", code, orchestrate: { tools: ["read","grep"], budget?: { wall_s, calls, output_bytes, memory_mb } } }
```

- The argument type is `OrchestrateParams` in `crates/tools/src/eval.rs`, beside `Params` (line 385), with `deny_unknown_fields`.
- This is one contract revision bump of `eval`. The schema MUST be identical whether the setting is on or off, so the cached prompt prefix does not change with the setting.

**D3. Isolated runtime: a per-call embedded CPython child.**

- When `orchestrate` is present, the run MUST use `KernelMode::PerCall` (`crates/tools/src/eval.rs:373-379`). State never enters from the persistent kernel.
- The child is a one-shot eval child launched through `EvalChild::spawn` (`crates/envd/src/eval/process.rs:584-630`). It is disposed when the call settles, and the host can kill it (ADR 0011).
- The child runs under a dedicated orchestration `SandboxSpec` (`crates/sandbox/src/spec.rs`), not the session's `child_sandbox()` (`crates/envd/src/exec.rs:587`): no network, no writes, readable paths limited to what the frozen runtime needs, `ResourceLimits` for memory and process count, and `DegradationPolicy::Reject`.
- The child MUST have no direct effects. Every effect goes through a granted tool, and each tool runs under its own normal sandbox.

**D4. A host-routed `__dispatch__` operation.** Nested tool calls MUST go back through the host's ordinary tool executor. They MUST NOT use the envd-local `Registry::invoke` route.

```text
model -> agent loop -> EnvToolExecutor (crates/driver/src/headless/kernel.rs:676,1363) -> envd eval
  -> per-call CPython child under the orchestration sandbox
     -> tools.read(...) -> envd BridgeDispatcher (grant check) -> NEW closed op __dispatch__
        -> ParentSessionHost::dispatch (crates/contract/src/eval_bridge.rs:100)
        -> NEW driver OrchestrationHost (crates/driver/src/orchestration.rs)
           1. admit the call   2. journal it (write-ahead)
           3. ExternalDispatchRequest (crates/agent/src/dispatch.rs:214) on the session's own ExternalToolExecutor (:297)
           4. journal the settle   5. return a bounded typed result to the child
```

- The child call id has the form `<parent_call_id>/n<seq>`.
- `restrictions` and `cancellation` come from the parent call; the cancellation is a child token of the parent's. `blocking_limit` is the wall time that remains in the budget.

**D5. Typed contracts.**

- The model sends `OrchestrateParams`: Python code and the tools it declares.
- The program calls a `tools` namespace with one stub per granted tool, generated from the tool's live JSON schema in the way `PreludeHelper` and `PreludeParamStub` work (`crates/envd/src/eval/bridge.rs:100-245`). The stubs fill in the required `i` parameter.
- The authoritative check stays on the host: the tool's own typed decode, with the raw arguments journaled as sent.
- Failures raise typed Python exceptions: `ToolRefused(tool, rule)`, `ToolFailed(tool, fault)`, `BudgetExhausted(kind)`, `Cancelled`.
- The bridge wire is typed serde: `DispatchRequest { seq, tool, rev, args: Box<RawValue> }` and a `DispatchReply` enum. It MUST NOT traverse untyped `Value`.
- The eval `Payload` (`crates/tools/src/eval.rs:605`) gains `orchestration: Option<OrchestrationSummary>` (calls, refusals, bytes, elapsed time, exhausted budget). Per-call detail lives in the journal.
- `omp_ai::ToolCall` (`crates/ai/src/event.rs:30-37`) does not change: no caller field, no `allowed_callers`. The provider sees one `eval` call and its result. The nested caller is a harness concept, `ToolCaller::Orchestration { parent_call, seq }`, recorded in the journal.

**D6. Scoped capability authorization.**

1. **Grant.** Start from `orchestrate.tools`. Keep a name only if its route is Native or External (see gate condition 4 for slice 1), it is not list-only (`Registry::list_only`), it is not a session tool such as `task` or `hub`, `ToolRestrictions::check_call` (`crates/tool/src/restrictions.rs:473`) allows it, and `sv_tools_approval` does not set it to `deny`. `eval` is NEVER granted, so there is no recursion. An empty grant, or a requested name that cannot be granted, refuses the whole call before the child starts.
2. **Envelope.** The union of the granted tools' declared `Effects` (`crates/tool/src/lib.rs:518`). The `eval` call is admitted once against it through `AdmissionGate::argument_scoped` (`crates/envd/src/admission.rs:467`). A policy that prompts gives one prompt for the whole run; `deny` refuses the run; a non-interactive session where a granted tool needs a prompt is refused visibly.
3. **Each nested call** MUST satisfy all of: its name is in the grant; its effects for these arguments fit inside the admitted envelope (`Effects::is_subset_of`, `crates/tool/src/lib.rs:674`); `ToolRestrictions::check_call` allows these arguments. A nested call NEVER prompts. A call that fails a check raises a typed refusal and is journaled.
4. **Bridge capabilities.** The orchestration cell's `BridgeCapabilities` (`crates/envd/src/eval/bridge.rs:282`) contain only the grant and the new `dispatch` capability. Completion, agent, workpool, concurrency, evalgate and `dyn` are left out. The grant is a revocable lease (ADR 0006 condition 3), retired when the call settles.
5. **Not reused.** The extension trust `Grant` and `ScopeGrants` (`crates/ext/src/trust.rs:87`, `crates/ext/src/scope.rs:478`) record publisher consent, which is a different subject.

The advisor found that item 2 and the "never prompts" rule in item 3 are new work (see Context). Gate condition 2 covers them.

**D7. Resource budgets.** The host enforces every budget. Nothing depends on the child reporting its own use.

| Budget | How it is enforced | Default | Hard ceiling (convar) |
|---|---|---|---|
| CPU/runtime | the existing `TimeoutHandle` (`crates/envd/src/eval/process.rs:743`) | 60 s | 600 s |
| Wall time, including nested calls | new; today host waits are not counted as runtime (`process.rs:1028`) | 120 s | `sv_orchestrate_max_wall_s` |
| Memory and process count | `ResourceLimits` in the sandbox spec | 512 MiB, 16 processes | `sv_orchestrate_memory_mb` |
| Tool calls | counter in `OrchestrationHost` | 64; 4 at a time | `sv_orchestrate_max_calls` (256) |
| Bytes returned into the child | counter in `OrchestrationHost` | 8 MiB | `sv_orchestrate_max_output_bytes` |
| Bytes in front of the model | the central spill gate (ADR 0009); no truncation inside the tool | - | - |

- The model's `budget` can only lower these limits.
- When the call or byte budget runs out, the next stub call raises `BudgetExhausted`.
- When the wall-time or memory budget runs out, the host kills the child and the run settles with a typed outcome.
- Memory enforcement differs per sandbox backend. Gate condition 6 and question O5 cover it.

**D8. Auditable dispatch.** The journal owns durable truth. The closed kind vocabulary does not change (`crates/journal/src/kind.rs:49`). The harness writes four records into the parent call's `tool.update@1` under the reserved `kernel` key, as `call_started` and `call_receipt` do (`crates/session/src/session.rs:935-998`). A tool cannot forge them, because `call_update` rejects a tool-supplied `kernel` key (`ReservedToolUpdate`).

| Record | Contents | When |
|---|---|---|
| `orchestration.grant` | granted names and revisions, envelope digest, budgets | before the child is spawned |
| `nested.dispatch` | seq, tool, rev, call id, raw arguments, admitted or refused with the rule | before the tool is invoked |
| `nested.settle` | seq, ok / fault / aborted, source bytes, inline bytes, elapsed ms | after the tool returns |
| `orchestration.end` | totals, and the exhausted budget if any | when the call settles |

- `nested.dispatch` MUST be written before the tool runs.
- Nested calls MUST NOT become `tool.call@1` entries. They would replay to the provider as calls the model made.
- After a crash, a `nested.dispatch` with no matching `nested.settle` reads as an uncertain effect.
- The records need matching changes in `crates/session/src/fold.rs:294` and in the anonymize rule (`crates/session/src/anonymize.rs:469`).

The advisor found that the route from the driver host to the session is not named (see Context). Gate condition 1 covers it.

**D9. Default off.** `sv_orchestrate_enabled: bool { default: false, flags: archive }`, declared in `crates/envd/src/eval/bridge.rs` in the way `SV_EVALGATE_ENABLED` is (`bridge.rs:52-58`). When it is off, an `orchestrate` request fails with `OrchestrationDisabled`, and the message names the convar. The four ceiling convars in D7 cap the budgets.

**D10. Fail visibly; never fall back to hosted execution.**

- Before the child starts, each of these gives a typed `OrchestrateFault`: the setting is disabled; the sandbox is unavailable (`IsolationUnavailable`); the CPython bundle is missing; the bridge is not bound; the grant is empty or a name cannot be granted; admission is denied; a granted tool needs a prompt in a session that cannot ask one.
- The call MUST NOT run without the sandbox and MUST NOT fall back to another route.
- While it runs, refusals and budget exhaustion raise Python exceptions. Wall-time or memory exhaustion, or a crashed child, settles the call with a typed outcome. Cancelling the turn kills the child and cancels nested calls in flight.
- In every failure, the ordinary roster and authorized client-side tool calling still work.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Anthropic `code_execution`, OpenAI `programmatic_tool_calling`, other vendor-hosted execution | `AGENTS.md:580`; rejected by the owner on 2026-12-25 |
| A new permanent roster tool | ADR 0024 rule 3; it would need the ADR 0024 benchmark |
| A `dyn` device | A Python program through CLI arguments is awkward, and a call from inside `eval` nests two code surfaces |
| Keep the envd-local `Registry::invoke` route | It cannot journal before the tool runs, and it bypasses the host dispatcher |
| WASM, QuickJS, Deno or a JavaScript sandbox | `AGENTS.md:557-558`, ADR 0036 |

## Consequences

- **Easier:** multi-tool programs in one model turn, with host authorization and a durable record of every nested call, on every provider.
- **Prohibited:** hosted-execution tool types on the wire; a fallback to hosted execution; nested calls that prompt; a grant of `eval`; nested calls as `tool.call@1` entries.
- **Costs accepted:** one `eval` contract revision bump; an ADR 0006 amendment; about two journal records per nested call; new host work for envelope admission and the journal seam.

## Implementation gate

This record authorizes no production change. Acceptance needs all of the following.

1. **Owner acceptance**, with answers to O1 to O5.
2. **The nine advisor conditions**, resolved in this record before acceptance:
   1. Name the journal seam and the new typed `Session` methods for the four records. Put the `fold.rs` and `anonymize.rs` changes in the slice list.
   2. Specify how the admitted envelope travels with a nested call so that the call never prompts.
   3. Refuse any non-embedded interpreter and any absent sandbox with typed faults (`crates/envd/src/eval/process.rs:611`, `crates/envd/src/exec.rs:587`), and add the two tests the judge names.
   4. Grant Native-route tools only in slice 1, unless the path to External-route tools is shown. State that no hooks fire for nested calls and that the journal record is the audit contract.
   5. Say where the prepare step runs: `args` must be canonical committed arguments with resolved identity and route.
   6. State memory enforcement per backend (see "What the review changed").
   7. Justify `eval` as a code surface under `AGENTS.md:565-567`, and say that the schema bump lands between sessions only.
   8. Before acceptance, test that a nested `InvokeTool` works while the parent call is in flight, and that `Up` is serviced during a pending external stream.
   9. Split the first slice as the reviewer proposes, and add its missing tests.
3. **ADR 0006 amendment.** ADR 0006 is not edited now. The amendment is a gate condition of this record and has two parts:
   - add `__dispatch__` to the closed set of bridged operations;
   - reopen the per-call admission deferral (`docs/adr/0006-host-policy-sandbox-stub.md:216-220`, council ruling O-11 of 2026-12-16), naming the owner decision of 2026-12-25 as the consumer.

Conditions 3 and 9 point at the judge's and the reviewer's verdicts. Those texts are not reproduced here. The revision that resolves the conditions must name the two tests and the slice split in this record.

### Intended first slice (not authorized)

The council proposed one first slice; condition 9 requires it to be split. Its content:

- the typed parameters and the convars;
- the per-call orchestration sandbox spec;
- `BridgeCapabilities` limited to the grant;
- the `__dispatch__` operation and `OrchestrationHost`, with write-ahead journaling;
- the call-count, wall-time and byte budgets;
- read-only tools only: tools whose `Effects` include no document writes and no exec, fetch, inference, subagent or desktop authority (`read`, `grep`, `find`). No spend budget is needed while no such tool is granted.

Left for later: mutating tools and `bash`, per-argument scopes, inference budgets, remote targets (ADR 0039).

### Tests the council named

| Crate | Tests |
|---|---|
| `crates/tools` | `orchestrate_params_reject_unknown_fields`, `orchestrate_budget_cannot_exceed_convar_ceiling`, `eval_schema_identical_with_orchestration_on_or_off` |
| `crates/envd/src/eval/tests.rs` | `orchestration_cell_uses_per_call_kernel_and_disposes`, `orchestration_child_has_no_network_and_no_write`, `orchestration_refuses_when_sandbox_backend_unavailable`, `orchestration_grant_limits_bridge_capabilities`, `orchestration_memory_ceiling_kills_child`, `orchestration_wall_budget_includes_nested_calls`, `dispatch_op_absent_without_orchestration_grant`, `dispatch_rejects_malformed_typed_request` |
| `crates/envd` admission | `orchestrate_envelope_is_union_of_granted_effects`, `orchestrate_denied_when_any_granted_tool_denied`, `orchestrate_prompts_once_for_whole_run` |
| `crates/driver` | `orchestration_host_journals_dispatch_before_invoke`, `orchestration_host_refuses_ungranted_tool_without_prompt`, `orchestration_host_refuses_effects_outside_envelope`, `orchestration_host_applies_tool_restrictions_plan_mode`, `orchestration_host_call_budget_exhausts_typed`, `orchestration_host_cancel_propagates_to_nested_calls`, `orchestration_host_never_grants_eval` |
| `crates/session` | `nested_records_are_kernel_reserved`, `fold_excludes_nested_records_from_provider_replay`, `crash_between_dispatch_and_settle_reads_uncertain` |
| `crates/ai` | `codecs_never_serialize_hosted_execution_tools` (Anthropic, Responses, Chat, Gemini fixtures), `hosted_tool_blocks_decode_to_typed_fault` |
| `crates/e2e` | `orchestrate_disabled_fails_visibly_not_hosted`, `orchestration_read_grep_end_to_end` |

The council abbreviated the `crates/driver` names after the first; the `orchestration_host_` prefix on the others is expanded here.

## Owner questions

- **O1.** Trigger the capability through an `orchestrate` block on `eval` (council recommendation), through a `dyn` device, or through a new roster tool (which needs the ADR 0024 benchmark)?
- **O2.** Default off (council recommendation) or on?
- **O3.** Should ordinary eval `tool.<name>()` calls move to the same audited host path, which would close their current audit gap?
- **O4.** Are mutating tools and `bash` ever in scope?
- **O5.** On a sandbox backend that cannot enforce a memory limit, should the call be rejected, or use a host-side rlimit floor? `RLIMIT_AS` may conflict with how free-threaded CPython reserves address space. The council named macOS Seatbelt as a possible case without verifying it; see the corrections below.

## What the review changed

Advisor corrections to the two verdicts:

- **Seatbelt.** The Seatbelt memory caveat is added only under `AllowCaveats` (`crates/sandbox/src/backends/seatbelt.rs:412`). What happens under `Reject` is not established by the cited lines.
- **gVisor.** gVisor does apply cgroup ceilings; the caveat there is informational. The council cites `crates/sandbox/src/backends/gvisor.rs:159`.
- **Bubblewrap.** Bubblewrap does not enforce memory limits (`crates/sandbox/src/backends/bubblewrap.rs:359`). Neither verdict noted this.
- **Fold and anonymize.** The `fold.rs` and `anonymize.rs` changes are in the council's audit section; they are missing only from its record list and its first slice. Condition 1 adds them to the slice list.

### Not verified

By the advisor:

- That `EnvClient` supports concurrent nested invocation.
- That the `Up::SessionMutation` handler runs while an external stream is pending (the handler exists).
- ADR 0025, ADR 0036, `fold.rs` and `anonymize.rs` were not read.
- How the codecs decode incoming hosted-tool blocks.

By the council:

- Whether `EnvClient` can run a nested `InvokeTool` concurrently with the parent call.
- Which sandbox backends enforce `memory_bytes`, other than gVisor.
- Journal volume: about two records per nested call.
- How the codecs decode incoming hosted-tool blocks. The council grepped `crates/ai/src` and `crates/catalog/src` and found no `code_execution`, `programmatic_tool_calling`, `allowed_callers` or `code_interpreter` on the serialize side.

No tests were run by the council or the advisor.

## Status in omp

Status: Not started

- Nothing in this record is implemented or authorized. `crates/driver/src/orchestration.rs` does not exist.
- `eval` has no `orchestrate` parameter, and no `__dispatch__` bridged operation exists.
- The existing `tool.<name>()` path in `eval` is unscoped, envd-local and unjournaled (`crates/envd/src/eval/bridge.rs:1016-1044`, `:1106-1164`).
- ADR 0006 is not amended.
- ADR 0084 placement 2 still carries its 2026-12-25 text. The advisor asks for "vendor mechanisms rejected; local capability specified in 0087", question 2 (Gemini) marked moot, and the `AGENTS.md:570` citation corrected to `:580`. None of this is done.
- No `STATUS.md` or `TASKS.md` row exists for this record.

## References

- ADR 0084, [Provider capabilities beyond the wire protocol](0084-provider-capabilities-beyond-the-wire.md), placement 2 and the owner decisions of 2026-12-25.
- ADR 0006, [Host policy sandbox stub](0006-host-policy-sandbox-stub.md): closed bridged operations, the 2026-10-04 amendment, the per-call admission deferral (lines 216-220).
- ADR 0036, [Python for extensions](0036-python-for-extensions.md): embedded CPython only.
- ADR 0024, [Small permanent roster](0024-small-permanent-roster.md); ADR 0025, [Long tail behind stable surfaces](0025-long-tail-behind-stable-surfaces.md).
- ADR 0009, [Bound output once](0009-bound-output-once.md); ADR 0011, [Cancellation needs a kill boundary](0011-cancellation-needs-a-kill-boundary.md); ADR 0039, [Remote control and factory modes](0039-remote-control-and-factory-modes.md).
- `AGENTS.md:557-558` (embedded CPython only), `:565-567` (fixed wire roster, `dyn` devices), `:580` (no vendor server-side tools).
- Code: `crates/tools/src/eval.rs:373-379`, `:385`, `:605`; `crates/envd/src/eval/bridge.rs:52-58`, `:100-245`, `:282`, `:1016-1044`, `:1106-1164`; `crates/envd/src/eval/process.rs:584-630`, `:611`, `:743`, `:1028`; `crates/envd/src/exec.rs:587`; `crates/envd/src/admission.rs:467`; `crates/sandbox/src/spec.rs`; `crates/sandbox/src/backends/seatbelt.rs:412`, `bubblewrap.rs:359`, `gvisor.rs:159`; `crates/contract/src/eval_bridge.rs:100`; `crates/agent/src/dispatch.rs:214-240`, `:297`, `:514`; `crates/driver/src/headless/kernel.rs:676-686`, `:1363`; `crates/driver/src/subagent/workpool_scheduler.rs:68`; `crates/tool/src/lib.rs:518`, `:674`; `crates/tool/src/restrictions.rs:473`; `crates/session/src/session.rs:935-998`; `crates/session/src/fold.rs:294`; `crates/session/src/anonymize.rs:469`; `crates/journal/src/kind.rs:49`; `crates/ai/src/event.rs:30-37`; `crates/ext/src/trust.rs:87`; `crates/ext/src/scope.rs:478`.
- EGM council design "ADR 0084 placement 2: design for local programmatic tool orchestration" (2026-12-25, at `a5be0ffff5`) and the advisor ruling of 2026-12-25 (at `e8d2580881`).

## Owner answers of 2026-12-25

Owner answers given in a form on 2026-12-25, relayed by the agent. Each item had been through the EGM council, a judge, a reviewer and the advisor, which left it to the owner.

- **O1.** The capability starts from an `orchestrate` block on the existing `eval` tool (the council's recommendation).
- **O2.** Default off (the council's recommendation).
- **Still open:** O3 (move ordinary `eval` tool calls to the audited host path), O4 (whether mutating tools and `bash` are ever in scope) and O5 (refuse or use a host-side limit on a sandbox without a memory limit).
