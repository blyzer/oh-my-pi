# 0087. Local programmatic tool orchestration

Status: Proposed 2026-12-25 (no implementation authorization beyond the test-only slice S0; O1 and O2 answered by the owner; O3 to O5 had provisional answers of 2026-12-25 from the process the owner delegated (O5 split 2-1) and were answered by the owner on a form on 2026-12-26, every answer equal to the form's default, so a confirmation cannot be told from a timeout; condition 8's narrower evidence was accepted the same way; ADR 0087 itself is not accepted; gate conditions 3, 8 and 9 carried out under the owner's go-ahead of 2026-12-25: 3 and 9 recorded as provisional text, 8 run and met only for the existing paths; the gate item 3 contradiction resolved to the council majority, owner-confirmed)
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

The quoted bullet cites `AGENTS.md:570`. The vendor-tools lock is at `AGENTS.md:592` ("No vendor server-side tools (lock-in)."). It was at `:580` at `a5be0ffff5`, where the council and the advisor read it. The advisor ruling asks for that line in ADR 0084 to be corrected; this record cites `:592`.

### Why vendor-hosted mechanisms are rejected

- `AGENTS.md:592` is a locked deviation: no vendor server-side tools, because they lock the harness to one vendor.
- The owner rejected Anthropic `code_execution` and OpenAI `programmatic_tool_calling` by name on 2026-12-25, with every other vendor-hosted code execution.
- ADR 0006 gives the host ownership of tool routing, approval, limits and journaling. A vendor-hosted loop runs the program and dispatches tools outside that boundary, so the host can neither authorize nor journal the calls before they run.

### Constraints that decide the shape

Council citations below are against `a5be0ffff5`. The advisor checked the load-bearing ones at `e8d2580881`, which adds only an attestation record over that commit. The `AGENTS.md` citations are the exception: they are against `205b1e74a3`, because `fd5eb10fbf` moved every line after line 135 of `AGENTS.md` down by 12 (round 7).

- **Runtime.** `AGENTS.md:569-570` and ADR 0036 (decisions 1, 2 and 5) allow only the embedded free-threaded CPython, in a child process the host can kill. WASM, QuickJS, Deno and any JavaScript sandbox are excluded.
- **Roster.** ADR 0024 (rules 3 and 4) keeps a rarely used capability out of the permanent roster. ADR 0025 puts an open-ended operation set behind a code surface, and `eval` is that surface.
- **Trust boundary.** ADR 0006 closes the set of bridged operations (`__completion__`, `__agent__`, `__workpool__`, `__concurrency__`, `__budget__`, `__dyn__`, `__evalgate__`). A new operation needs an amendment to ADR 0006.
- **`eval` already calls tools, but not in a way that meets the owner text.** `tool.<name>()` inside `eval` works today (ADR 0006, 2026-10-04 amendment). It is:
  - not grant-scoped and not envelope-scoped: `SessionBridgeHost::capabilities` grants every native tool except `eval` (`crates/envd/src/eval/bridge.rs:1106-1164`); explicit deny and the invoking request's roster restrictions do apply to nested calls without prompting (ADR 0006, 2026-10-04 amendment; `crates/envd/src/eval/bridge.rs:1004-1026`);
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
2. **Envelope.** The union of the granted tools' declared `Effects` (`crates/tool/src/lib.rs:518`). The `eval` call is admitted once against it through `AdmissionGate::argument_scoped` (`crates/envd/src/admission.rs:476`). A policy that prompts gives one prompt for the whole run; `deny` refuses the run; a non-interactive session where a granted tool needs a prompt is refused visibly.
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
| Anthropic `code_execution`, OpenAI `programmatic_tool_calling`, other vendor-hosted execution | `AGENTS.md:592`; rejected by the owner on 2026-12-25 |
| A new permanent roster tool | ADR 0024 rule 3; it would need the ADR 0024 benchmark |
| A `dyn` device | A Python program through CLI arguments is awkward, and a call from inside `eval` nests two code surfaces |
| Keep the envd-local `Registry::invoke` route | It cannot journal before the tool runs, and it bypasses the host dispatcher |
| WASM, QuickJS, Deno or a JavaScript sandbox | `AGENTS.md:569-570`, ADR 0036 |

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
   3. Refuse any non-embedded interpreter and any absent sandbox with typed faults (`crates/envd/src/eval/process.rs:611`, `crates/envd/src/exec.rs:587`), and add the two tests the judge names: `orchestration_refuses_non_embedded_interpreter_before_spawn` (`crates/envd`, `eval::process::tests`, asserts `OrchestrateFault::InterpreterNotEmbedded`) and `orchestration_refuses_absent_sandbox_before_spawn` (`crates/envd`, `exec::tests`, asserts `OrchestrateFault::IsolationUnavailable`). Both faults are new; neither exists at `04b5db0d5a`. The names are provisional until the owner accepts this record (G3).
   4. Grant Native-route tools only in slice 1, unless the path to External-route tools is shown. State that no hooks fire for nested calls and that the journal record is the audit contract.
   5. Say where the prepare step runs: `args` must be canonical committed arguments with resolved identity and route.
   6. State memory enforcement per backend (see "What the review changed").
   7. Justify `eval` as a code surface under `AGENTS.md:577-579`, and say that the schema bump lands between sessions only.
   8. Before acceptance, test that a nested `InvokeTool` works while the parent call is in flight, and that `Up` is serviced during a pending external stream. Run on 2026-12-25 (GMT-4) and passed. It is met only for the existing paths the route will use, because `__dispatch__` does not exist yet (G8).
   9. Split the first slice as the reviewer proposes, and add its missing tests. The reviewer's split and missing tests are recorded in G9, "First slice, split under condition 9" and "Tests added under condition 9" (provisional; the owner has not accepted the content).
3. **ADR 0006 amendment.** ADR 0006 was not edited when this was written; its text was applied there on 2026-12-27 on the owner's instruction, without accepting this record. The amendment is a gate condition of this record and has two parts. Its text is kept in this record, in "The ADR 0006 amendment (gate item 3)" at the end:
   - add `__dispatch__` to the closed set of bridged operations;
   - reopen the per-call admission deferral (`docs/adr/0006-host-policy-sandbox-stub.md:216-220`, council ruling O-11 of 2026-12-16), naming the owner decision of 2026-12-25 as the consumer, only for `__dispatch__` under an orchestration grant, and only as a host-side check of each nested call against the admitted envelope that never prompts. "Eval-level approval is the unit of prompts" stays true, and for ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands (council majority, owner-confirmed on 2026-12-25; see the note below).

Conditions 3 and 9 point at the judge's and the reviewer's verdicts. For condition 3, G3 and "Tests the council named" record the judge's two tests. For condition 9, G9 quotes the reviewer's split and missing tests, and "First slice, split under condition 9" and "Tests added under condition 9" expand them. The owner gave the go-ahead for conditions 3, 8 and 9 ("Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9", below). He did not review the test names or the split themselves, so both stay provisional until gate item 1.

**Contradiction in this record: resolved to the council majority (owner-confirmed on 2026-12-25).** The Fable council seat found it, and round 7 recorded it. The second part of item 3 made the O-11 reopening a condition of acceptance, naming the owner decision of 2026-12-25 as the consumer. The provisional O4 answer (phase 3, below) said the advisor had moved that reopening to phase 3 (`bash`), "because phase 2 has no per-call admission" (`docs/research/adr0084-0087-delegated-decisions-2026-12-25.md:76`). Both could not hold. The council seats split 2-1, and `AGENTS.md:912-915` sends a split to the owner. On 2026-12-25 the owner confirmed the council answers ("confirm it too … ADR 0087 gate item 3 against the O4 answer, and the ADR 0006 amendment"; his full words are under "Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). The text now follows the majority:

- **Majority (Opus and Sonnet), adopted.** O-11 is reopened at acceptance, only for `__dispatch__` under an orchestration grant, and only as a host-side check of each nested call against the admitted envelope that never prompts. Item 3 above says so, and the O4 phase 3 text below is corrected to match.
- **Minority (Fable), recorded.** Do not reopen at acceptance. The D6 item 3 check is a host-side refusal rule like explicit deny and roster restrictions, not a per-call admission. Phase 3 (`bash`) is the named consumer, and item 3 should be corrected instead. Fable's own stated risk: if the owner regards the envelope check as per-call admission, item 3 is right as written.
- All three seats agree that a nested call never prompts in phases 1 and 2, that "Eval-level approval is the unit of prompts" stays true, and that hooks on nested calls stay deferred.

**Where the nine conditions stand (2026-12-25).** Round 7 counts a condition as resolved only when the owner accepts its text. Gate item 1 is still open, so no condition is resolved yet.

- Carried out under the owner's go-ahead, waiting for acceptance: 3 (the judge's two tests are recorded; the names are provisional), 8 (both tests ran and passed; met only for the existing paths the route will use, G8), 9 (the reviewer's split and missing tests are recorded; the split is provisional).
- Provisional text with no open point named: 7 (G7).
- Open points remain: 1 (R7-Q4, the method names; R7-Q2 before S1), 2 (R7-Q1, the carrier; where the union envelope is computed), 4 (R7-Q3, the `route` value), 5 (R7-Q2, raw or canonical arguments), 6 (the open cells of G6; O5).

### First slice, split under condition 9 (only S0 authorized)

The council proposed one first slice across six crates: the typed parameters and the convars, the orchestration sandbox spec, `BridgeCapabilities` limited to the grant, `__dispatch__` and `OrchestrationHost` with write-ahead journaling, the call, wall-time and byte budgets, and read-only tools only (`read`, `grep`, `find`; tools whose `Effects` include no document writes and no exec, fetch, inference, subagent or desktop authority, so no spend budget is needed). Condition 9 splits it as the reviewer proposed (quoted in G9). The split is provisional: the owner gave the go-ahead to record it, not acceptance of its content. Only S0 is authorized, by the owner's go-ahead for condition 8 (G8); no other slice is. A slice merges only when every condition in its last column holds.

| Slice | Crates | Content | Excluded | Merges only after |
|---|---|---|---|---|
| S0 | `crates/app/tests`, `crates/agent/tests` | the two tests of condition 8 (G8); no production change. Written and passed on branch `cond8` (`cff29c954f`); committed on the main line as `c733fea2b7` | every type and operation in this record | the owner authorizes a test-only slice and the Rust test run (given on 2026-12-25) |
| S1 | `crates/session` | the four typed `Session` methods (G1); `fold.rs` arms for the four `kernel` values, so they never reach `project_update` or provider replay, and a dispatch with no settle reads uncertain; anonymize coverage | any caller; the driver seam; convars | owner acceptance; S0 green; R7-Q4 and R7-Q2 ruled |
| S2 | `crates/tools`, `crates/tool`, `crates/contract`, `crates/envd` | `OrchestrateParams` and the `eval@2` schema; the five convars; typed `DispatchRequest` and `DispatchReply`; a typed dispatch method on `ParentSessionHost`, absent by default; `__dispatch__`; the D6 item 1 grant (Native route only); `BridgeCapabilities` with only the grant and `dispatch`; `tools` stubs and typed Python exceptions; the one-time `eval` admission against the union envelope; the pre-spawn refusals (G3) | `OrchestrationHost`; any real `orchestrate` child; the sandbox spec; the wall-time budget | owner acceptance; S1 merged; ADR 0006 amendment part 1 accepted and written into ADR 0006; where the union envelope is computed specified (conditions 2, 3, 7) |
| S3 | `crates/driver`, `crates/agent` | `OrchestrationHost`: prepare (G5), write-ahead through a driver type that can send only the four records over `Up::SessionMutation`, refusal when the append fails, admission answered from the envelope with no route to a prompt (G2), Native route only (G4), `read`, `grep` and `find` only, call and byte budgets, 4 at a time, cancellation, no hooks, no `tool.call@1` for nested calls | the sandbox spec; the wall-time kill; enabling orchestration | S2 merged; R7-Q1 and R7-Q3 ruled (conditions 1, 2, 4, 5) |
| S4 | `crates/sandbox`, `crates/envd`, `crates/e2e`, `crates/ai` tests | the orchestration `SandboxSpec` (D3); a wall-time budget that counts nested calls; per-backend memory and process-count refusal; `IsolationUnavailable` lifted only on a backend that enforces both; the e2e and D1 codec tests | mutating tools and `bash`, per-argument scopes, inference budgets, remote targets | S3 merged; the owner's answer to O5; the open cells of G6 closed (condition 6) |

- `sv_orchestrate_enabled` stays default off. Off: `OrchestrationDisabled` (D9). On before S4: every `orchestrate` request is refused before spawn with `IsolationUnavailable`. No `orchestrate` child runs before S4.
- Every slice merges with the convar off and reverts alone. Ordinary `eval` `tool.<name>()` calls do not change (provisional O3).
- S2 is the dispatch slice of G9 and gate item 3.
- S4 may land as S4a (wall-time accounting, no enablement) and S4b (spec, refusals, lift).

Left for later: mutating tools and `bash`, per-argument scopes, inference budgets, remote targets (ADR 0039).

### Tests the council named

| Crate | Tests |
|---|---|
| `crates/tools` | `orchestrate_params_reject_unknown_fields`, `orchestrate_budget_cannot_exceed_convar_ceiling`, `eval_schema_identical_with_orchestration_on_or_off` |
| `crates/envd/src/eval/tests.rs` | `orchestration_cell_uses_per_call_kernel_and_disposes`, `orchestration_child_has_no_network_and_no_write`, `orchestration_refuses_when_sandbox_backend_unavailable`, `orchestration_grant_limits_bridge_capabilities`, `orchestration_memory_ceiling_kills_child`, `orchestration_wall_budget_includes_nested_calls`, `dispatch_op_absent_without_orchestration_grant`, `dispatch_rejects_malformed_typed_request` |
| `crates/envd/src/eval/process.rs` `mod tests` (judge-named, 2026-12-25) | `orchestration_refuses_non_embedded_interpreter_before_spawn` |
| `crates/envd/src/exec.rs` `mod tests` (judge-named, 2026-12-25) | `orchestration_refuses_absent_sandbox_before_spawn` |
| `crates/envd` admission | `orchestrate_envelope_is_union_of_granted_effects`, `orchestrate_denied_when_any_granted_tool_denied`, `orchestrate_prompts_once_for_whole_run` |
| `crates/driver` | `orchestration_host_journals_dispatch_before_invoke`, `orchestration_host_refuses_ungranted_tool_without_prompt`, `orchestration_host_refuses_effects_outside_envelope`, `orchestration_host_applies_tool_restrictions_plan_mode`, `orchestration_host_call_budget_exhausts_typed`, `orchestration_host_cancel_propagates_to_nested_calls`, `orchestration_host_never_grants_eval` |
| `crates/session` | `nested_records_are_kernel_reserved`, `fold_excludes_nested_records_from_provider_replay`, `crash_between_dispatch_and_settle_reads_uncertain` |
| `crates/ai` | `codecs_never_serialize_hosted_execution_tools` (Anthropic, Responses, Chat, Gemini fixtures), `hosted_tool_blocks_decode_to_typed_fault` |
| `crates/e2e` | `orchestrate_disabled_fails_visibly_not_hosted`, `orchestration_read_grep_end_to_end` |

The council abbreviated the `crates/driver` names after the first; the `orchestration_host_` prefix on the others is expanded here.

Slice of each council test: the `crates/session` row lands in S1. The `crates/tools` row, the admission row, `orchestration_grant_limits_bridge_capabilities`, `dispatch_op_absent_without_orchestration_grant` and `dispatch_rejects_malformed_typed_request` land in S2. The `crates/driver` row lands in S3. The other `crates/envd/src/eval/tests.rs` tests and the `crates/ai` and `crates/e2e` rows land in S4. `orchestrate_prompts_once_for_whole_run` has two halves: S2 asserts one admission query for the `eval` call, and S3 asserts zero approval-route calls for nested calls (G2). The two judge-named rows land in S2 (pre-spawn refusals, G3).

### Tests added under condition 9

The reviewer's missing tests (G9), with names given in the 2026-12-25 expansion; tests marked (+) are added by that expansion. The S0 rows give the names as built and run (G8). Every other name is a proposal: none exists in `crates/`, and the owner has not accepted them.

| Slice | Crate | Test | Asserts |
|---|---|---|---|
| S0 | `crates/app/tests/it/envd_contract.rs` | `nested_invoke_tool_on_the_same_client_completes_while_the_parent_eval_call_is_in_flight` (as built; the expansion proposed `nested_invoke_tool_completes_while_parent_eval_in_flight`) | a nested `InvokeTool` for `read`, sent from the parent host on the same `EnvClient`, settles while the parent `eval` call is open, within a timeout; PASS at `cff29c954f` (G8) |
| S0 | `crates/agent/tests/dispatch.rs` | `kernel_applies_a_session_mutation_while_an_external_stream_is_pending` (as built; the expansion proposed `up_session_mutation_serviced_during_pending_external_stream` (+) in `crates/driver/tests/it`) | an `Up::SessionMutation` is applied while an external stream is still pending; PASS at `cff29c954f` (G8) |
| S1 | `crates/session` | `anonymize_scrubs_nested_record_arguments` | no raw-argument string from a nested record survives anonymization |
| S1 | `crates/session` | `nested_dispatched_returns_typed_error_when_append_refused` (+) | a refused append is a typed error with no entry written |
| S1 | `crates/session` | `golden_journal_orchestration_records` (+) | the four records fold and replay byte-stably |
| S2 | `crates/tools` | `eval_schema_unchanged_after_convar_flip_mid_session` (+) | flipping the convar mid-session changes no schema bytes |
| S2 | `crates/envd` | `orchestration_grant_refuses_eval_list_only_session_and_non_native` (+), `orchestration_empty_grant_refuses_before_spawn` (+) | refused before spawn, with a typed fault |
| S2 | `crates/envd` | `dispatch_request_reply_round_trip_typed` | every `DispatchRequest` and `DispatchReply` form round-trips; `args` stays raw |
| S2 | `crates/envd` | `dispatch_rev_mismatch_refuses_typed` | a stub at an old revision gets `ToolRefused` |
| S2 | `crates/envd` | `orchestration_stubs_generated_from_live_schema_fill_i` | stub parameters match the live schema and `i` is filled |
| S2 | `crates/envd` | `orchestration_python_exceptions_are_typed` | `ToolRefused`, `ToolFailed`, `BudgetExhausted`, `Cancelled` raised with their fields |
| S2 | `crates/envd` | `orchestrate_disabled_names_convar` (+), `orchestrate_enabled_refuses_until_sandbox_spec` (+) | `OrchestrationDisabled` when off; `IsolationUnavailable` when on before S4 |
| S3 | `crates/driver` | `orchestration_host_append_failure_refuses_without_invoke` (+) | the tool is not invoked when the write-ahead record fails |
| S3 | `crates/driver` | `orchestration_host_prepares_canonical_args_and_call_id` (+) | canonical arguments and call id `<parent>/n<seq>` |
| S3 | `crates/driver` | `orchestration_host_never_prompts_for_argument_scoped_tool` | zero approval-route calls for nested `read`, `grep`, `find` |
| S3 | `crates/driver` | `orchestration_host_refuses_tool_revised_mid_run` | a revision change after the grant refuses the call |
| S3 | `crates/driver` | `orchestration_host_refuses_non_native_route` (+) | no `ExternalDispatchRequest` for a non-Native route |
| S3 | `crates/driver` | `orchestration_host_output_byte_budget_exhausts_typed`, `orchestration_host_caps_concurrency_at_four` | byte budget raises `BudgetExhausted`; at most 4 nested calls in flight |
| S3 | `crates/driver` | `orchestration_host_fires_no_tool_hooks_for_nested_calls` (+), `orchestration_host_writes_no_tool_call_entries_for_nested_calls` (+) | no tool hooks and no `tool.call@1` for nested calls |
| S4 | `crates/sandbox`, `crates/envd` | `orchestration_spec_refused_per_backend_without_memory_enforcement`, `orchestration_spec_refused_without_pids_enforcement` (+) | refusal under `Reject` matches the G6 table |
| S4 | `crates/envd` | `orchestration_crashed_child_settles_typed` (+) | a crashed child settles with a typed outcome and `orchestration.end` |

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

Status: Slice S0 (the two condition-8 tests, no production change) is committed on the main line as `c733fea2b7`; nothing else is started

- Nothing in this record is implemented. The only authorized work is the test-only slice S0 (owner go-ahead of 2026-12-25). `crates/driver/src/orchestration.rs` does not exist.
- The two condition-8 tests were written and passed on branch `cond8` (`cff29c954f`) and are committed on the main line as `c733fea2b7`. They test existing paths only; `__dispatch__` does not exist (G8).
- `eval` has no `orchestrate` parameter, and no `__dispatch__` bridged operation exists.
- The existing `tool.<name>()` path in `eval` is not grant-scoped, not envelope-scoped, envd-local and unjournaled; deny and roster restrictions apply (ADR 0006, 2026-10-04) (`crates/envd/src/eval/bridge.rs:1004-1044`, `:1106-1164`). Under the provisional O3 answer it stays unrecorded; journal-only recording is a direction, not a slice.
- ADR 0006 is not amended.
- ADR 0084 placement 2 still carries its 2026-12-25 text. The advisor asks for "vendor mechanisms rejected; local capability specified in 0087", question 2 (Gemini) marked moot, and the `AGENTS.md:570` citation corrected to `:580` (the advisor's number at `e8d2580881`; the line is `:592` at `205b1e74a3`). None of this is done.
- `STATUS.md` and `TASKS.md` rows exist.

## References

- ADR 0084, [Provider capabilities beyond the wire protocol](0084-provider-capabilities-beyond-the-wire.md), placement 2 and the owner decisions of 2026-12-25.
- ADR 0006, [Host policy sandbox stub](0006-host-policy-sandbox-stub.md): closed bridged operations, the 2026-10-04 amendment, the per-call admission deferral (lines 216-220).
- ADR 0036, [Python for extensions](0036-python-for-extensions.md): embedded CPython only.
- ADR 0024, [Small permanent roster](0024-small-permanent-roster.md); ADR 0025, [Long tail behind stable surfaces](0025-long-tail-behind-stable-surfaces.md).
- ADR 0009, [Bound output once](0009-bound-output-once.md); ADR 0011, [Cancellation needs a kill boundary](0011-cancellation-needs-a-kill-boundary.md); ADR 0039, [Remote control and factory modes](0039-remote-control-and-factory-modes.md).
- `AGENTS.md:569-570` (embedded CPython only), `:577-579` (fixed wire roster, `dyn` devices), `:592` (no vendor server-side tools).
- Code: `crates/tools/src/eval.rs:373-379`, `:385`, `:605`; `crates/envd/src/eval/bridge.rs:52-58`, `:100-245`, `:282`, `:1016-1044`, `:1106-1164`; `crates/envd/src/eval/process.rs:584-630`, `:611`, `:743`, `:1028`; `crates/envd/src/exec.rs:587`; `crates/envd/src/admission.rs:476`; `crates/sandbox/src/spec.rs`; `crates/sandbox/src/backends/seatbelt.rs:412`, `bubblewrap.rs:359`, `gvisor.rs:159`; `crates/contract/src/eval_bridge.rs:100`; `crates/agent/src/dispatch.rs:214-240`, `:297`, `:514`; `crates/driver/src/headless/kernel.rs:676-686`, `:1363`; `crates/driver/src/subagent/workpool_scheduler.rs:68`; `crates/tool/src/lib.rs:518`, `:674`; `crates/tool/src/restrictions.rs:473`; `crates/session/src/session.rs:935-998`; `crates/session/src/fold.rs:294`; `crates/session/src/anonymize.rs:469`; `crates/journal/src/kind.rs:49`; `crates/ai/src/event.rs:30-37`; `crates/ext/src/trust.rs:87`; `crates/ext/src/scope.rs:478`.
- EGM council design "ADR 0084 placement 2: design for local programmatic tool orchestration" (2026-12-25, at `a5be0ffff5`) and the advisor ruling of 2026-12-25 (at `e8d2580881`).

## Owner answers of 2026-12-25

Owner answers given in a form on 2026-12-25, relayed by the agent. Each item had been through the EGM council, a judge, a reviewer and the advisor, which left it to the owner.

- **O1.** The capability starts from an `orchestrate` block on the existing `eval` tool (the council's recommendation).
- **O2.** Default off (the council's recommendation).
- **Still open for the owner:** O3 (move ordinary `eval` tool calls to the audited host path), O4 (whether mutating tools and `bash` are ever in scope) and O5 (refuse or use a host-side limit on a sandbox without a memory limit). Each has a provisional answer in "Provisional answers of 2026-12-25 on O3, O4 and O5" below, which the owner has not reviewed.

## Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9

The owner wrote on 2026-12-25 at 20:36 (GMT-4), in the main session (turn 3315; quoted from the session archive), verbatim:

> "go ahead with  ADR 0087 gate conditions 3, 8 and 9. Condition 8 is the test run that decides whether the `__dispatch__` route works at all, and it needs your go-ahead, as Conditions 3 and 9 need a judge test list and a reviewer verdict go ahead."

In the same message:

> "confirm it too ADR 0082's R2 Lines, the five S4 splits and the four R10 costs. ADR 0087 gate item 3 against the O4 answer, and the ADR 0006 amendment."

What this covers in this record:

- **Condition 8.** The go-ahead authorized the test-only slice S0 and the remote Rust run (`AGENTS.md:912-913`). G8 records the run. The owner's sentence repeats this record's earlier framing that the run "decides whether the `__dispatch__` route works at all". The run could not decide that: `__dispatch__` does not exist yet, so the tests covered only the existing paths the route will use.
- **Conditions 3 and 9.** The go-ahead let the judge's test list and the reviewer's verdict be written into this record (G3, G9, "First slice, split under condition 9", "Tests added under condition 9"). The owner did not review the test names or the split themselves. They stay provisional until gate item 1.
- **Gate item 3 and the ADR 0006 amendment.** The owner confirmed the council answers. The note under the implementation gate and "The ADR 0006 amendment (gate item 3)" record the result: the majority text for O-11, the Fable minority, and the amendment text kept in this record. ADR 0006 itself was not edited then (applied 2026-12-27 on the owner's instruction).
- None of this is owner acceptance of this record. Gate item 1 (owner acceptance, with O1 to O5) is unchanged, and O3 to O5 stay provisional.

## Provisional answers of 2026-12-25 on O3, O4 and O5

Who decided: the owner was away for six hours on 2026-12-25 and delegated O3, O4 and O5 to a fixed process. For O3 and O4: an EGM council, then a reviewer and the advisor, then an AI council of three independent seats. For O5: an EGM council with a macOS experiment, then the advisor, then the same AI council; O5 had no reviewer. Under `AGENTS.md` (owner delegation) the results are provisional answers, not owner decisions. The owner has not reviewed them and may overturn any of them. They authorize no code, and the implementation gate above is unchanged. Why is given under each answer; the substance of each note and the council tally are in `docs/research/adr0084-0087-delegated-decisions-2026-12-25.md`.

### O3: ordinary `eval` nested calls stay unrecorded (council 3-0)

- No enforcement (grants, budgets, envelope) moves onto ordinary `eval`. Why: moving it would break working `tool.bash` and `tool.write` scripts and reverse the ADR 0006 owner decision of 2026-10-04 with no consumer.
- Journal-only recording of ordinary `eval` nested calls (the same `nested.dispatch` and `nested.settle` records, no new refusals) is a direction, not a slice. No slice is committed now. It can be proposed as a slice only after all three of these: slice 1 live, with fold exclusion and the crash-uncertain tests green; a named journal seam; a consumer named by the owner. Why: no route for the record exists today (no envd-to-Session write path, and the `kernel` key is reserved). The owner phrase "records every tool dispatch for audit" describes the new capability, not ordinary `eval`; it is a consumer only if the owner says so.
- Until then ordinary `eval` stays unrecorded. A nested `tool.<name>()` call reaches every native tool except `eval`, including `write`, `edit` and `bash`, and leaves no journal record of its own. It is not grant-scoped and not envelope-scoped. Explicit deny and roster restrictions do apply (ADR 0006, 2026-10-04 amendment; `crates/envd/src/eval/bridge.rs:1004-1026`).
- Corrections made in this record: the Context bullet and the "Status in omp" line use the reviewer's wording in place of "not scoped" and "unscoped", and D6.2 cites `crates/envd/src/admission.rs:476` in place of `:467`.
- Still open for the owner: name a consumer, or leave ordinary `eval` unrecorded.
- Still open for the council: what happens when a write-ahead record cannot be written, without adding a refusal; a volume bound, because ordinary `eval` has no call budget and each nested call adds about two records.

### O4: phased; this authorizes nothing now (council 3-0)

- **Phase 1:** `read`, `grep` and `find` only, as in "First slice, split under condition 9".
- **Phase 2:** `write` and `edit`, conditionally. They are allowed only under one path-scoped prompt per run at `ApprovalScope::Call` (`crates/contract/src/approvals.rs:70-84`), never `Turn`, `Session` or `Persist`. Each nested call must fit the approved path globs (`Effects::is_subset_of`, `crates/tool/src/lib.rs:674`). `deny` and plan-mode restrictions are never overridable. Phase 2 needs all of these first: slice 1 live; crash semantics for a `nested.dispatch` with no `nested.settle`; argument-level path scopes; and proof that `write` and `edit` report their effects per path. The path-scoped prompt does not exist yet, and it must show the globs and the granted tools. Phase 2 needs its own proposal.
- **Phase 3:** `bash` is undecided and defaults to not permitted. It needs its own proposal. The advisor had moved the ADR 0006 O-11 reopening (per-call admission for nested calls, `docs/adr/0006-host-policy-sandbox-stub.md:216-220`) from phase 2 to phase 3, because phase 2 has no per-call admission. Corrected on 2026-12-25 to the council majority, which the owner confirmed (note under the implementation gate): O-11 is reopened at acceptance, but only for `__dispatch__` under an orchestration grant and only as a host-side envelope check that never prompts. Anything more that phase 3 would need, such as a per-call prompt or ADR 0054 builtins admission for nested calls, is not covered by that reopening; the phase 3 proposal must ask for it. Why `bash` stays out: its declared effects are `*`, so no envelope can confine it, and ADR 0054 builtins admission does not travel to nested calls (`0006:216`).
- **Why (basis):** ADR 0006 and this record's D6. Ordinary `eval` already reaches `write`, `edit` and `bash` under one approval for the whole `eval` (ADR 0006, 2026-10-04; `eval_effects()` at `crates/tools/src/eval.rs:1464-1480`), so a path-scoped run prompt narrows what exists. D6.2 and D6.3 already define one prompt per run and a per-call subset check. This answer does not rest on ADR 0053.

### O5: refuse before spawn (council split 2-1; flagged for the owner's early attention)

**Flag.** `AGENTS.md` says to stop and ask the owner on a choice the reviewers split on. The owner delegated, so the process went on, but this answer needs the owner's early attention. The council split 2-1, and the advisor's ruling leaned toward the minority. The advisor ruled: "Refuse before spawn when the backend cannot enforce the memory bound. Best effort is an explicit opt-in that records the gap and never claims the memory capability." The advisor then handed the choice between accepting unavailability and approving the opt-in to the owner.

- **Provisional answer (opus and sonnet seats):** when the sandbox backend cannot enforce the memory bound, the call is refused before spawn under `DegradationPolicy::Reject` (D3, D10). No opt-in best-effort mode is approved now. No host-side rlimit floor replaces the bound, and no numeric floor is approved. Why: the owner text says the capability "enforces resource budgets", D10 says the call MUST NOT run without the sandbox, and an opt-in would approve a mechanism nobody has verified.
- Accepted cost: because the default budget sets 512 MiB (D7), orchestration is unavailable on Bubblewrap and Seatbelt meanwhile. Docker passes `--memory` (`crates/sandbox/src/backends/docker.rs:163-166`), and gVisor applies a cgroup ceiling (`crates/sandbox/src/backends/gvisor.rs:156-159`).
- Seatbelt under `Reject`, verified at `e4e8703d86`: Seatbelt's capability set has no `ResMemory` or `ResPids` (`crates/sandbox/src/capability.rs:320-332`). Under `Reject` the runner refuses any requested capability the plan does not enforce unless `spec.tolerated` lists it (`crates/sandbox/src/runner.rs:248-256`). The sampled RSS watchdog caveat is added only under `AllowCaveats` (`crates/sandbox/src/backends/seatbelt.rs:412-425`). So a memory bound is refused on Seatbelt under `Reject`.
- Advisor condition: any rlimit path waits for a Linux test with the real orchestration worker, including deliberate over-limit failures.
- opus seat conditions for bringing the opt-in back: fix the memory metric and the descendants question, and complete the per-backend table (gate condition 6). Then propose the opt-in as its own owner question, with a defined metric and a recorded gap. opus also proposed checking whether the Bubblewrap child can run in a delegated cgroup v2 scope, which would enforce the budget without any best-effort mode.
- sonnet seat: an opt-in that records the gap and never claims the capability may be proposed once a real mechanism is named and tested. It named Seatbelt's sampled RSS watchdog under `AllowCaveats` on macOS (`seatbelt.rs:412-425`), or a Linux rlimit shown with the real worker, as possible mechanisms.
- Evidence: the macOS experiment proved only that `setrlimit` was rejected with EINVAL. The calls came from Python 3.15 wrappers and directly through libc; the embedded CPython 3.14 interpreter ran only the unlimited baseline.
- **Minority view (Fable seat):** approve an explicit opt-in, default off and set by the user only, that relaxes resource limits only, records each unenforced limit in `orchestration.grant` and never claims the capability. Its two findings:
  - Process-count limits have the same gap as memory. Bubblewrap disclaims them (`crates/sandbox/src/backends/bubblewrap.rs:360`), and the default budget sets 16 processes (D7).
  - The opt-in mechanism would be an entry in `spec.tolerated`: under `Reject`, Bubblewrap fails only on `unavailable.difference(spec.tolerated)` (`bubblewrap.rs:96-104`).
- Still open for the owner: accept the unavailability or approve the opt-in (flagged above); the memory metric; whether descendants count.
- Still open for the council: the rest of the per-backend table for gate condition 6 (Seatbelt under `Reject` is settled above; AppContainer's commit cap with a caveat under `Reject`, Landlock, and a process-count column remain); the cgroup v2 check under Bubblewrap.

## Provisional resolutions of the gate conditions (round 7, 2026-12-25)

Who decided: three AI council seats (Opus, Fable and Sonnet), each working alone, under the owner delegation in `AGENTS.md` (lines 901-911). They read source at `205b1e74a3` and ran no tests. This is provisional council text, not an owner decision. It authorizes no code, and gate item 1 (owner acceptance) is unchanged. A condition counts as resolved only when the owner accepts the text below. Conditions 8 and 9 and the test names of condition 3 were not resolved in round 7. They were carried out later under the owner's go-ahead of 2026-12-25: G3 records the judge's test names, G8 the test run and G9 the reviewer's split. The names in G3 and the split in G9 stay provisional, because the owner has not accepted their content. Citations in this section are against `205b1e74a3`.

### G1. Journal seam and typed `Session` methods (shape 3-0; the method names are the drafter's)

- Four new typed `Session` methods write the four records of D8, one method per record. They write under the reserved `kernel` key, as `call_ready`, `call_started` and `call_receipt` do (`crates/session/src/session.rs:931-978`). `call_update` is not loosened: it keeps refusing a `kernel` key (`session.rs:995-996`).
- Provisional names (DRAFTER CHOICE; no seat named them; council question R7-Q4): `orchestration_granted`, `nested_dispatched`, `nested_settled`, `orchestration_ended`.
- The driver's `OrchestrationHost` reaches them through `Up::SessionMutation` (`crates/agent/src/dispatch.rs:514-517`) with one typed request per record. `SessionMutator::mutate` stays `pub(super)` (`crates/driver/src/subagent/workpool_scheduler.rs:68`). Its visibility MUST NOT be widened: a general mutation seam would let the orchestration host write any session change (Opus seat). The new seam can send only these four requests.
- The call returns only after the append. When the append fails, the nested call is refused with a typed fault and the tool is not invoked (Fable seat; no seat disagreed). Without this rule `nested.dispatch` is not write-ahead.
- The `crates/session/src/fold.rs` change (nested records are left out of provider replay) and the `crates/session/src/anonymize.rs` change land in the same slice as the four methods.
- Depends on condition 8. G8's second test shows that the kernel applies an `Up::SessionMutation` while a scripted external stream is pending. That test does not use `EnvToolExecutor` or a real envd `eval` stream, so the seam is not yet shown end to end; a failure there would fail this seam with it.

### G2. The envelope and the nested call (rule 3-0; the carrier is open)

- `OrchestrationHost` holds the admitted envelope on the host, under the parent call id. The child never sends it and never sees it. The bridge request stays `DispatchRequest { seq, tool, rev, args }` (D5).
- A nested call MUST NOT reach an `ApprovalRoute`. `EnvToolExecutor` turns every admission query into a prompt today (`crates/driver/src/headless/kernel.rs:672-686`). On the orchestration path an admission query is answered from the envelope: inside it the call runs, outside it the call is refused with a typed fault. A check that is missed MUST end in a refusal, never in an allow.
- The one-time admission of the `eval` call against the union envelope (D6 item 2) is new work. `eval` does not scope its invocation effects today (`Registry::scopes_invocation_effects`, `crates/tool/src/registry.rs:2607`).
- Test: `orchestrate_prompts_once_for_whole_run` MUST assert that the approval route is called zero times for nested calls.
- Open, council question R7-Q1: what carries the reference from `OrchestrationHost` to the executor. Opus: a new field on `ExternalDispatchRequest` (`dispatch.rs:214-240`) with the grant id and the envelope digest. Fable: no flag on the request; an executor whose approval route cannot prompt. Sonnet: a field or a task-local, and the record must say which. PROVISIONAL DRAFTER CHOICE, not voted: the request carries a typed reference (grant id and envelope digest), never a boolean, and the executor that serves it has no route to a prompt.

### G3. Typed refusals before spawn (refusals 3-0; the judge's test names recorded on 2026-12-25, provisional)

- On the orchestration path the host refuses before spawn, with a typed `OrchestrateFault`, in two cases:
  - the interpreter is not `EMBEDDED_INTERPRETER`. `EvalChild::spawn` takes the external-runner branch otherwise (`crates/envd/src/eval/process.rs:611`);
  - there is no sandbox. `command_for` builds a plain `Command` when `sandbox` is `None` (`process.rs:605-610`), and `child_sandbox` can return `Ok(None)` (`crates/envd/src/exec.rs:587`).
- The orchestration path takes a sandbox, not an `Option`, and does not call `child_sandbox()` (D3).
- D10 has `IsolationUnavailable` for the second case. The first case gets `OrchestrateFault::InterpreterNotEmbedded { interpreter }` (fixed by the judge's verdict of 2026-12-25, which closes R7-Q4 for this fault; provisional until gate item 1). Neither variant exists in the tree at `04b5db0d5a`: a search of `crates/` for `OrchestrateFault`, `IsolationUnavailable` and `OrchestrationDisabled` finds nothing.
- **Judge's two tests (named 2026-12-25).** `orchestration_refuses_non_embedded_interpreter_before_spawn` in `crates/envd/src/eval/process.rs` `mod tests`; `orchestration_refuses_absent_sandbox_before_spawn` in `crates/envd/src/exec.rs` `mod tests`. They stay provisional until the owner accepts this record (gate item 1). They are recorded in "Tests the council named" as judge-named rows; the seat-suggested names there are not these. The owner gave the go-ahead to record the judge's list; he did not review the names.

### G4. Native-route tools only in slice 1; no hooks (2 seats explicit, Sonnet with one open point)

- Slice 1 grants a name only when the environment registry holds it with `ToolRoute::Native`, the test the existing nested path already makes (`crates/envd/src/eval/bridge.rs:850`, `:1117`). Phase 1 grants `read`, `grep` and `find` only (provisional O4).
- `ToolRoute` has three variants, `Native`, `Remote` and `Worker` (`crates/tool/src/registry.rs:98-110`). It has no `External` variant. "External" in D6 item 1 and in condition 4 is read here (DRAFTER'S READING) as: tools the agent loop dispatches itself (RPC host tools and session tools, ADR 0006 line 174) and worker-routed tools. None of them is granted in slice 1, and no path to them is shown.
- No `tool_call`, `call_open`, `tool_execution_start`, `tool_execution_end` or `tool_result` hook fires for a nested call (ADR 0006 "Status in omp", item 2, line 171). The four records of D8 are the audit contract. Hooks on nested calls stay deferred (ADR 0006, O-11).
- Open, council question R7-Q3 (Sonnet seat): D4 step 3 sends the nested call as an `ExternalDispatchRequest` on `ExternalToolExecutor`, which is documented as the seam for worker- and remote-routed execution (`dispatch.rs:296-297`), and the request has a `route` field (`:227-228`). This record does not yet say which `route` value `OrchestrationHost` sets for an environment tool. Read at `205b1e74a3`: the agent dispatcher runs an agent-side `Native` route in process (`dispatch.rs:1613-1632`) and builds an `ExternalDispatchRequest` for an external unit (`:2308-2321`); `EnvToolExecutor` is the environment-routed executor (`kernel.rs:672-680`).

### G5. Where the prepare step runs (3-0)

- `OrchestrationHost` prepares each nested call on the host before it writes `nested.dispatch`. It resolves the tool identity, the revision and the route, and it commits the canonical argument object. `ExternalDispatchRequest.args` is that object (`dispatch.rs:225-226`, "Canonical committed argument object").
- Order: prepare, write `nested.dispatch`, invoke (`orchestration_host_journals_dispatch_before_invoke`).
- The prepare step for a call the model makes is `Dispatcher::prepare` in `omp_agent` (`dispatch.rs:1573`); the route is resolved at `:1611`. How `OrchestrationHost` reuses it (export it, or add an entry point for nested calls) is not fixed here.
- Open and NOT applied, council question R7-Q2: all three seats would change D5 and the `nested.dispatch` row of D8 from "raw arguments" to the canonical committed arguments, so that the record holds the bytes that were checked and run. `AGENTS.md:583` locks "Charitable arg decoding + faithful raw journaling", and no seat read that line. D5 and D8 keep "raw arguments" until the council rules. One way to satisfy both is to journal the raw arguments as sent and the digest of the canonical object.

### G6. Memory and process-count enforcement per backend (table 3-0 where the seats checked; some cells open)

A cell that nobody verified counts as not enforced.

| Backend | Memory | Process count | Under `Reject` with the default budget (512 MiB, 16 processes) |
|---|---|---|---|
| Bubblewrap | not enforced (`crates/sandbox/src/backends/bubblewrap.rs:359`) | not enforced (`bubblewrap.rs:360`) | refused, unless `spec.tolerated` lists the capability (`bubblewrap.rs:96-104`) |
| Seatbelt | not in the capability set (`crates/sandbox/src/capability.rs:320-332`); a sampled RSS watchdog, named in a caveat only under `AllowCaveats` (`crates/sandbox/src/backends/seatbelt.rs:412-425`) | not in the set; no primitive exists (`seatbelt.rs:426-431`) | refused, unless tolerated (`crates/sandbox/src/runner.rs:248-256`) |
| Landlock | not in the capability set (`crates/sandbox/src/backends/landlock.rs:58-65`) | not in the set | refused, unless tolerated (`landlock.rs:92-98`) |
| Docker | `--memory` and `--memory-swap` (`crates/sandbox/src/backends/docker.rs:163-167`) | `--pids-limit` (`docker.rs:168-170`) | not refused by the capability check (`capability.rs:374-376`); never run |
| gVisor | host cgroup ceilings for memory and swap (`crates/sandbox/src/backends/gvisor.rs:156-160`) | host pids cgroup (`gvisor.rs:162-166`) | not refused by the capability check (`capability.rs:360-362`); never run |
| AppContainer | a whole-job commit cap; file-backed mappings and working-set growth can exceed it (`crates/sandbox/src/backends/appcontainer.rs:186-191`) | in the capability set (`capability.rs:392`); the enforcing call was not found in this pass | not refused by the capability check (`capability.rs:390-392`); whether a commit cap meets "enforces the memory budget" is open |

- What this means under the provisional O5 answer: with the default budget, orchestration cannot start on Bubblewrap, Seatbelt or Landlock. That is every macOS host and a Linux host with no container runtime. Process count has the same gap as memory.
- Still open: no backend was run; the AppContainer cells; whether a Bubblewrap child can run in a delegated cgroup v2 scope (Opus seat).

### G7. `eval` as a code surface; the schema bump (3-0 on the schema rule)

- The rule is `AGENTS.md:577-579`: "Tools: minimal fixed wire roster; optional capabilities/MCP ride `dyn` builtin devices  -  NEVER pi's discoverable `loadMode`/dynamic schema mutation (prompt-cache invalidation). Versioned identities (`name@rev`)".
- Why `eval` and not a `dyn` device: ADR 0024 rule 4 keeps a rarely used harness capability out of the permanent roster and sends it to "the stable surfaces of 0025 (`dyn`, code surfaces) whose schemas are already in the roster". `eval` is such a surface: ADR 0025 names `Bash` and `Eval` as permanent composition surfaces. `orchestrate` adds no roster slot and no second runtime. The child is the embedded CPython that `AGENTS.md:569-570` locks, and `py` is the only `language` accepted with `orchestrate`. The reason a `dyn` device was not chosen is in "Alternatives considered".
- The schema: `orchestrate` is part of the `eval` schema of one new revision. That schema is identical with the convar on or off (`eval_schema_identical_with_orchestration_on_or_off`). A schema that followed the convar would give one `name@rev` two schemas, which the versioned-identity rule forbids.
- The revision changes only between sessions. ADR 0024 rule 2 prohibits reshaping a schema after the first request, and the roster is latched per session.
- Cost, accepted and stated: with the default off, every session advertises a parameter that fails with `OrchestrationDisabled`, and it costs prompt tokens while off. The fault message names the convar (D9).

### G8. Tests before acceptance (run and passed on 2026-12-25, GMT-4; met only for the existing paths the route will use)

- The owner gave the go-ahead on 2026-12-25 ("Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). It authorized the test-only slice S0 and the remote Rust run.
- The two tests are on branch `cond8`, commit `cff29c954f` (parent `04b5db0d5a`), pushed to origin as a scratch branch, and committed on the main line as `c733fea2b7`:
  - `nested_invoke_tool_on_the_same_client_completes_while_the_parent_eval_call_is_in_flight`, `crates/app/tests/it/envd_contract.rs:3659`. A parent `eval` call (the production Python eval process) runs a cell that calls `completion('nested read')`. The test `ParentSessionHost`, `NestedInvokeParent` (`:603`, bound by `Harness::start_with_eval_parent`, `:676`), sends a nested `InvokeTool` for `read` on the same in-process `EnvClient` and returns the nested verdict to the cell. Pass: the parent verdict is Ok and holds the fixture text from the nested `read`. The cell is blocked until the nested verdict comes back, so a stall fails on a timeout (10 s nested, 60 s parent).
  - `kernel_applies_a_session_mutation_while_an_external_stream_is_pending`, `crates/agent/tests/dispatch.rs:1421`. A real `omp_agent::Kernel` with a scripted model calls one worker-routed tool. The external executor, `MutationGatedExternal` (`:1395`), keeps its stream pending until released. A host task sends `Up::SessionMutation` through `kernel.mailbox()`; the mutation records whether the call already has a tool result and then releases the stream. Pass: the turn completes within 20 s, the mutation saw no tool result yet (`Some(false)`), and the journaled result is the text the stream yields after the release.
- Where and result: BuildBuddy invocation `3af634ff-d6dd-478d-a535-a999be598015` (2026-12-26, 00:44 to 00:53 UTC, exit 0). The runner fetched `cff29c954f`; the only applied patch was a temporary `justfile` recipe, never committed. `cargo nextest run -p omp-agent -p omp-app --locked --no-fail-fast`, filtered to the two tests: both PASS (0.654 s and 1.977 s); 2 run, 1008 skipped. `cargo clippy -p omp-agent -p omp-app --all-targets --locked` exited 0. Each test ran once, on one Linux runner.
- **`__dispatch__` does not exist.** It is not in the closed set of bridged operations, and `ParentSessionHost::dispatch` does not exist. Test 1 uses `__completion__` as a stand-in for the same child, `BridgeDispatcher`, `ParentSessionHost` leg. The tests do not show that the `__dispatch__` route works. They show that the existing paths it will use do not stall in these two cases.
- **Not tested:**
  - the `__dispatch__` operation;
  - the driver `OrchestrationHost`: admission, write-ahead and settle journaling, the bounded typed result, call ids `<parent_call_id>/n<seq>`, the child cancellation token;
  - an `ExternalDispatchRequest` issued on the session's own `EnvToolExecutor` from inside an in-flight `eval` call (test 1 sends the nested `InvokeTool` directly on the `EnvClient`, not through `EnvToolExecutor` or the kernel);
  - the two halves together: a nested call journaled through `Up::SessionMutation` while the parent `eval` stream is pending;
  - an attached session on the UDS connection to a project daemon (test 1 uses the in-process transport);
  - a real envd `eval` stream in test 2 (it uses a scripted external executor).
- Condition 8 is met only for the existing paths the route will use. Neither test failed, so D4 and G1 are not reopened. The untested items above must be covered by tests in S2 and S3 before this record may say the route works.

### G9. The slice split (the reviewer's text is recorded under the owner's go-ahead; its content is provisional)

- The advisor adopted the reviewer's split, so the reviewer's text governs.
- The owner gave the go-ahead on 2026-12-25 to record the reviewer's verdict ("Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). He has not accepted the split or its expansion; both stay provisional until gate item 1.
- The reviewer's split, quoted from the reviewer's verdict of 2026-12-25 (session archive, `Review84Tools.jsonl`, entry `7cfcfa12`): "First buildable slice: doc's slice 1 spans six crates; split into slice 0 spike (two tests: nested InvokeTool concurrency in envd_contract with fake ParentSessionHost; Up::SessionMutation serviced during pending external stream), slice 1 crates/session-only records + fold + anonymize with tests nested_records_are_kernel_reserved, fold_excludes_nested_records_from_provider_replay, crash_between_dispatch_and_settle_reads_uncertain, slice 2 contract+envd (OrchestrateParams, __dispatch__ typed wire, grant-limited BridgeCapabilities, eval scopes_invocation_effects hook), slice 3 driver OrchestrationHost on SessionMutator+EnvToolExecutor with calls/bytes budgets and no-prompt path (read-only tools, e2e scripted provider), slice 4 sandbox spec, wall clock kill and macOS memory decision; keep SV_ORCHESTRATE_ENABLED default off returning IsolationUnavailable until slice 4."
- The reviewer's missing tests, quoted from the same verdict: "Untested behaviours: nested InvokeTool concurrent with parent in flight, output-bytes exhaustion and 4-concurrent cap, Python exceptions ToolRefused/ToolFailed/Cancelled, DispatchRequest/Reply wire round trip and rev mismatch, stub generation and i fill, granted tool revised mid-run, nested call never prompting for argument-scoped tools, anonymizer coverage, per-backend memory ceiling."
- The reviewer's slice 0 is the two tests of condition 8 (G8). Both have run and passed. They carry other names than the expansion proposed, and the second was written in `crates/agent/tests/dispatch.rs`, not in `crates/driver/tests` ("Tests added under condition 9").
- "First slice, split under condition 9" expands the quote, and "Tests added under condition 9" names the missing tests (expansion of 2026-12-25, read at `04b5db0d5a`). The expansion departs from the quote in three places. S2 also touches `crates/tools` and `crates/tool`, where `OrchestrateParams` (D2) and `scopes_invocation_effects` live. The end-to-end test moves from S3 to S4, because no `orchestrate` child runs before S4. With the convar off the fault is `OrchestrationDisabled` (D9); with it on before S4 the fault is `IsolationUnavailable`.
- The Fable and Opus seats each proposed a four-part split of their own. They differ from each other, and neither is the reviewer's. Neither is recorded here as the split.
- Whatever the split, the journal seam (G1) lands before the dispatch slice (S2), every part merges with the convar off, and S2 does not land before the ADR 0006 amendment is accepted.

### Independent review of the gate conditions (2026-12-26, OpenAI route, one reviewer)

Provenance. A read-only cold review of this record and of ADR 0006 ran on 2026-12-26 on an OpenAI route (the harness reported `openai-codex/gpt-6.1-terra:high`). It is one reviewer, not a council and not an owner ruling. The report is `docs/research/adr-0087-gate-review-openai.md`. Its verdicts are about readiness of the provisional text for owner acceptance, not about the code.

Findings (High 4, Medium 3):

| Finding | Severity | Subject |
|---|---|---|
| F1 | High | The direct route to the session executor can skip the dispatcher's roster checks; `prepare` is not the check |
| F2 | High | The host admission mechanism (carrier, union envelope) is not specified |
| F3 | High | Faithful raw arguments (D5, D8) conflict with committed canonical arguments (G5) |
| F4 | High | Backend enforcement and availability (G6, O5) are unresolved |
| F5 | Medium | Acceptance evidence for the actual route is incomplete |
| F6 | Medium | Named tests and slice claims overstate what is tested or specified |
| F7 | Medium | The 0006 amendment text does not by itself preserve every 0006 check |

Condition verdicts: **READY-FOR-OWNER 1, NEEDS-FIXES 3, BLOCKED 5.**

| Condition | Verdict |
|---|---|
| 1 Journal seam | BLOCKED |
| 2 Envelope and no prompt | BLOCKED |
| 3 Pre-spawn interpreter and sandbox refusals | NEEDS-FIXES |
| 4 Native route and no hooks | BLOCKED |
| 5 Prepare and canonical arguments | BLOCKED |
| 6 Backend memory and process enforcement | BLOCKED |
| 7 Code surface and schema | READY-FOR-OWNER |
| 8 Concurrency pre-acceptance tests | NEEDS-FIXES |
| 9 Slice split and missing tests | NEEDS-FIXES |

On the ADR 0006 amendment the reviewer finds the intended design compatible with host ownership, the bounded bridge and eval-level prompting. It finds the text as written does not show that every 0006 invariant is kept, and that the proposed `__dispatch__` route can skip the existing roster checks unless the design says how they run (F1, F7). Its conclusion: nothing in this text authorizes building beyond the test-only S0, and the owner's confirmation of the 0006 amendment text is not acceptance of ADR 0087.

Controller's check. F1 and F2 were checked against the code: `Dispatcher::check_roster` and `check_roster_arguments` are separate methods (`crates/agent/src/dispatch.rs:1503,1523`) that the agent loop calls at its own sites (`crates/agent/src/loop.rs:2531,2547,3036,3090`), so a route that does not pass through the loop does not run them; the executor forwards an admission query to the approval route (`crates/driver/src/headless/kernel.rs:1501-1510`). The tally (7 findings, 9 verdicts) adds up. The other findings' line citations and the reviewer's reading of the ADR text were not re-checked.

What this record does and does not do: it is recorded, not adopted. No text above changes, no condition is closed by it, and the five BLOCKED and three NEEDS-FIXES conditions stay open for the next redraft and the owner's answers.

### Owner form answers of 2026-12-26 (O3, O4, O5, condition 8)

On 2026-12-26 the owner answered a form with four points. All four answers equal the option the form preselected (the council's provisional answer), and the form returns the preselected value when nobody answers in time, so this record cannot tell a confirmation from a default. The owner may overturn any of them.

- **O3:** ordinary `eval` nested calls stay unrecorded and not grant-scoped. Journal-only recording is a direction, not a slice.
- **O4:** phased. Phase 1 is `read`, `grep` and `find`; phase 2 is `write` and `edit` under one path-scoped prompt per call; phase 3, `bash`, is undecided and not permitted.
- **O5:** refuse before spawn when the backend cannot enforce the memory bound. Orchestration stays unavailable on Bubblewrap and Seatbelt meanwhile. Fable's opt-in view is not adopted.
- **Condition 8:** the two existing-path concurrency tests are accepted as the pre-acceptance evidence. Tests for the future route are still owed in S2 and S3 before this record may say the route works.

This does not accept ADR 0087. Gate item 1 is unchanged, the five BLOCKED and three NEEDS-FIXES conditions stay open, and nothing beyond the test-only S0 is authorized.

### The ADR 0006 amendment (gate item 3)

ADR 0006 is not edited. It records owner decisions, and the text below goes into it only after the owner accepts this record and before S2 lands. On 2026-12-25 the owner confirmed this text ("confirm it too … the ADR 0006 amendment"; see "Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). That confirmation does not edit ADR 0006 and does not accept this record.

**Update 2026-12-27.** The owner directed that the text be applied ("correct those texts on ADR 0006 based on what it come from ADR 0087"). It is now ADR 0006's "Amendment (2026-12-27): `__dispatch__`", with F1 and F7 listed there as open. That instruction replaces the "only after the owner accepts this record" condition above for the edit alone: this record is still Proposed, and no slice is released by it. The text below is kept as the drafted original.

- **Part 1, add `__dispatch__` to the closed set:** council 3-0, owner-confirmed. Round 7 drafted it and checked it at `205b1e74a3`: the closed set is seven constants (`crates/envd/src/eval/bridge.rs:44-50`), and no `__dispatch__`, `OrchestrateParams` or `sv_orchestrate` string exists under `crates/`. The `__evalgate__` sealing precedent is ADR 0006 line 166. Text:

~~~~
## Amendment (date of the owner's acceptance of ADR 0087): `__dispatch__`

Decision rule 4's closed set of bridged operations gains `__dispatch__` (ADR 0087 D4). The four bounds of the bridge exception hold for it.

1. **Granted, not open.** `__dispatch__` is advertised only to a cell started by an `eval` call that carries `orchestrate`, and only while `sv_orchestrate_enabled` is on, as `__evalgate__` is advertised only under its convar. That cell's `BridgeCapabilities` hold the tool grant and `dispatch`, and nothing else. The envd-local `Registry::invoke` route is absent in that cell. Test: `dispatch_op_absent_without_orchestration_grant`.
2. **Host policy alone authorizes.** The stub sends a typed request that names a tool, a revision and arguments. It holds no grant, envelope or budget. The host decides: the driver's `OrchestrationHost`, reached through the `ParentSessionHost` trait (`crates/contract/src/eval_bridge.rs:100`). Tests: `orchestration_host_refuses_ungranted_tool_without_prompt`, `orchestration_host_applies_tool_restrictions_plan_mode`.
3. **Revocable lease.** The grant is retired when the `eval` call settles.
4. **No recursion.** `eval` is never granted. Test: `orchestration_host_never_grants_eval`.

Two nested paths now exist, and this record names both. The ordinary `tool.<name>()` path of the 2026-10-04 amendment is unchanged: it runs through the envd-local registry, leaves no journal record of its own, and obeys explicit deny and roster restrictions (ADR 0087, provisional O3). `__dispatch__` goes through the host's tool executor and is journaled before the tool runs (ADR 0087 D4 and D8).

Until ADR 0087's dispatch slice lands, the name is sealed and nothing is built, as `__evalgate__` was sealed on 2026-12-11 ahead of ADR 0061 slice R2.
~~~~

- **Part 2, reopen the O-11 deferral:** council 2-1, resolved to the majority (Opus and Sonnet), owner-confirmed; see the note under the implementation gate. Text:

~~~~
**Per-call admission (O-11), reopened for `__dispatch__` only.** The named consumer is the owner decision of 2026-12-25 on ADR 0084 placement 2. Under an orchestration grant the host decides each nested call against the envelope admitted once for the enclosing `eval`. The decision is made on the host and never opens a prompt, so "Eval-level approval is the unit of prompts" is unchanged. For ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands. `invocation_builtins` still does not travel (R6).
~~~~

- **Not adopted:** the Fable variant, which kept O-11 closed, named phase 3 (`bash`) as the consumer and corrected gate item 3 instead. It is recorded as the minority under the implementation gate.
