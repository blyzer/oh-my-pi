# 0087. Local programmatic tool orchestration

Status: Proposed 2026-12-25 (no implementation authorization beyond the test-only slice S0; O1 and O2 answered by the owner; O3 to O5 had provisional answers of 2026-12-25 from the process the owner delegated (O5 split 2-1) and were answered by the owner on a form on 2026-12-26, every answer equal to the form's default, so a confirmation cannot be told from a timeout; condition 8's narrower evidence was accepted the same way; ADR 0087 itself is not accepted; gate conditions 3, 8 and 9 carried out under the owner's go-ahead of 2026-12-25: 3 and 9 recorded as provisional text, 8 run and met only for the existing paths; the gate item 3 contradiction resolved to the council majority, owner-confirmed; the gate-condition text redrafted on 2026-12-27 against the review of 2026-12-26, as provisional drafter text that closes no condition and authorizes nothing; on his fourth form of 2026-12-27 the owner accepted the four F6 departures from the reviewer's split and confirmed the F7 supplement to ADR 0006 with two additions, and neither answer accepts this record or releases a slice; on 2026-12-29 provisional drafter text answered a second read, with questions under "For the owner (2026-12-29)", and it closes no condition and authorizes nothing)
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
3. **Each nested call** MUST satisfy all of: its name is in the grant; its effects for these arguments fit inside the admitted envelope (`Effects::is_subset_of`, `crates/tool/src/lib.rs:674`); `ToolRestrictions::check_call` allows these arguments. A nested call NEVER prompts. A call that fails a check raises a typed refusal and is journaled. (2026-12-29: the full list of checks and their order is in G5; "its name is in the grant" means the identity rule there.)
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

- Before the child starts, each of these gives a typed `OrchestrateFault`: the setting is disabled; the sandbox is unavailable (`IsolationUnavailable`); the CPython bundle is missing; the bridge is not bound; the grant is empty or a name cannot be granted; admission is denied; a granted tool needs a prompt in a session that cannot ask one. (2026-12-29: a handoff that fails, G2, and a session with a `tool_call` hook, question 1 of "For the owner (2026-12-29)", are refused here too.)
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
   4. Grant Native-route tools only in slice 1, unless the path to External-route tools is shown. State that no hooks fire for nested calls and that the journal record is the audit contract. (2026-12-29: the part about hooks no longer holds for ordinary nested `tool.<name>()` calls. The owner decided that day that approved, blocking `PreToolUse` hooks judge them, and it is built, `c7769dfda4`. Whether that covers `__dispatch__` is question 1 of "For the owner (2026-12-29)". For all other hooks the sentence stands.)
   5. Say where the prepare step runs: `args` must be canonical committed arguments with resolved identity and route.
   6. State memory enforcement per backend (see "What the review changed").
   7. Justify `eval` as a code surface under `AGENTS.md:577-579`, and say that the schema bump lands between sessions only.
   8. Before acceptance, test that a nested `InvokeTool` works while the parent call is in flight, and that `Up` is serviced during a pending external stream. Run on 2026-12-25 (GMT-4) and passed. It is met only for the existing paths the route will use, because `__dispatch__` does not exist yet (G8). It is not an end-to-end proof of the route: the integrated test is a merge gate of S3, and the transport test and the end-to-end test are gates of the lift in S4 (F5; G8).
   9. Split the first slice as the reviewer proposes, and add its missing tests. The reviewer's split and missing tests are recorded in G9, "First slice, split under condition 9" and "Tests added under condition 9" (provisional; the owner has not accepted the content).
3. **ADR 0006 amendment.** ADR 0006 was not edited when this was written; its text was applied there on 2026-12-27 on the owner's instruction, without accepting this record. The amendment is a gate condition of this record and has two parts. Its text is kept in this record, in "The ADR 0006 amendment (gate item 3)" at the end:
   - add `__dispatch__` to the closed set of bridged operations;
   - reopen the per-call admission deferral (`docs/adr/0006-host-policy-sandbox-stub.md:216-220`, council ruling O-11 of 2026-12-16), naming the owner decision of 2026-12-25 as the consumer, only for `__dispatch__` under an orchestration grant, and only as a host-side check of each nested call against the admitted envelope that never prompts. "Eval-level approval is the unit of prompts" stays true, and for ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands (council majority, owner-confirmed on 2026-12-25; see the note below). (SUPERSEDED 2026-12-29 by the owner for blocking `PreToolUse` hooks on ordinary nested calls: ADR 0006, "Amendment (2026-12-29): blocking hooks judge nested tool calls". The deferral of `sv_eval_nested_approval` stands.)
   - Added by the redraft of 2026-12-27 (F7): a supplement that states the checks `__dispatch__` keeps and both revocation events. The owner confirmed it with two additions on his fourth form of 2026-12-27 ("Owner answers of 2026-12-27", at the end of this record). Its final text is under "Supplement for F7", and ADR 0006 carries it since that day. S2 was not to merge before both; that part of the S2 gate is met, and the other parts stand.

Conditions 3 and 9 point at the judge's and the reviewer's verdicts. For condition 3, G3 and "Tests the council named" record the judge's two tests. For condition 9, G9 quotes the reviewer's split and missing tests, and "First slice, split under condition 9" and "Tests added under condition 9" expand them. The owner gave the go-ahead for conditions 3, 8 and 9 ("Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9", below). He did not review the test names or the split themselves, so both stay provisional until gate item 1.

**Contradiction in this record: resolved to the council majority (owner-confirmed on 2026-12-25).** The Fable council seat found it, and round 7 recorded it. The second part of item 3 made the O-11 reopening a condition of acceptance, naming the owner decision of 2026-12-25 as the consumer. The provisional O4 answer (phase 3, below) said the advisor had moved that reopening to phase 3 (`bash`), "because phase 2 has no per-call admission" (`docs/research/adr0084-0087-delegated-decisions-2026-12-25.md:76`). Both could not hold. The council seats split 2-1, and `AGENTS.md:912-915` sends a split to the owner. On 2026-12-25 the owner confirmed the council answers ("confirm it too … ADR 0087 gate item 3 against the O4 answer, and the ADR 0006 amendment"; his full words are under "Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). The text now follows the majority:

- **Majority (Opus and Sonnet), adopted.** O-11 is reopened at acceptance, only for `__dispatch__` under an orchestration grant, and only as a host-side check of each nested call against the admitted envelope that never prompts. Item 3 above says so, and the O4 phase 3 text below is corrected to match.
- **Minority (Fable), recorded.** Do not reopen at acceptance. The D6 item 3 check is a host-side refusal rule like explicit deny and roster restrictions, not a per-call admission. Phase 3 (`bash`) is the named consumer, and item 3 should be corrected instead. Fable's own stated risk: if the owner regards the envelope check as per-call admission, item 3 is right as written.
- All three seats agree that a nested call never prompts in phases 1 and 2, that "Eval-level approval is the unit of prompts" stays true, and that hooks on nested calls stay deferred. (2026-12-29: the last point is SUPERSEDED for ordinary nested calls by the owner's decision of that day; the seats' votes are unchanged.)

**Where the nine conditions stand (2026-12-25).** Round 7 counts a condition as resolved only when the owner accepts its text. Gate item 1 is still open, so no condition is resolved yet.

- Carried out under the owner's go-ahead, waiting for acceptance: 3 (the judge's two tests are recorded; the names are provisional), 8 (both tests ran and passed; met only for the existing paths the route will use, G8), 9 (the reviewer's split and missing tests are recorded; the split is provisional).
- Provisional text with no open point named: 7 (G7).
- Open points remain: 1 (R7-Q4, the method names; R7-Q2 before S1), 2 (R7-Q1, the carrier; where the union envelope is computed), 4 (R7-Q3, the `route` value), 5 (R7-Q2, raw or canonical arguments), 6 (the open cells of G6; O5).

**After the redraft of 2026-12-27.** The redraft is drafter text written against the review of 2026-12-26 ("Redraft of 2026-12-27", below). It closes no condition. The reviewer's nine verdicts stand until the text is reviewed again and the owner accepts it. It changes the list above in three ways:

- R7-Q3 is answered from source (G4).
- R7-Q2 as posed is rejected on `AGENTS.md:583`. The question that replaces it is how the record binds the arguments as sent to the canonical object (F3, G5).
- R7-Q1 and R7-Q4 stay open, each now with options and a recommendation (G2, G1).
- After the EGM council of 2026-12-27: F3, F4, R7-Q1 and R7-Q4 carry provisional agent decisions under the owner's delegation of that day. F6 and F7 carried council recommendations and waited for the owner. No condition is closed by either.
- After the owner's fourth form of 2026-12-27: the owner accepted all four F6 departures and confirmed the F7 supplement with two additions ("Owner answers of 2026-12-27"). F7 is closed in ADR 0006. This record is not accepted by that, so gate item 1 and the conditions stand as before.

### First slice, split under condition 9 (only S0 authorized)

The council proposed one first slice across six crates: the typed parameters and the convars, the orchestration sandbox spec, `BridgeCapabilities` limited to the grant, `__dispatch__` and `OrchestrationHost` with write-ahead journaling, the call, wall-time and byte budgets, and read-only tools only (`read`, `grep`, `find`; tools whose `Effects` include no document writes and no exec, fetch, inference, subagent or desktop authority, so no spend budget is needed; note of 2026-12-29: in production the three do declare a fetch, see G2, "How an admission query is answered"). Condition 9 splits it as the reviewer proposed (quoted in G9). The split is provisional: the owner gave the go-ahead to record it, not acceptance of its content. Only S0 is authorized, by the owner's go-ahead for condition 8 (G8); no other slice is. A slice merges only when every condition in its last column holds.

| Slice | Crates | Content | Excluded | Merges only after |
|---|---|---|---|---|
| S0 | `crates/app/tests`, `crates/agent/tests` | the two tests of condition 8 (G8); no production change. Written and passed on branch `cond8` (`cff29c954f`); committed on the main line as `c733fea2b7` | every type and operation in this record | the owner authorizes a test-only slice and the Rust test run (given on 2026-12-25) |
| S1 | `crates/session` | the four typed `Session` methods (G1); `fold.rs` arms for the four `kernel` values, so they never reach `project_update` or provider replay, and a dispatch with no settle reads uncertain; anonymize coverage | any caller; the driver seam; convars | owner acceptance; S0 green; R7-Q4 ruled; the binding of the arguments as sent to the canonical object ruled (F3, G5) |
| S2 | `crates/tools`, `crates/tool`, `crates/contract`, `crates/envd` | `OrchestrateParams` and the `eval@2` schema; the five convars; typed `DispatchRequest` and `DispatchReply`; a typed dispatch method on `ParentSessionHost`, absent by default; `__dispatch__`; the D6 item 1 grant (Native route only); `BridgeCapabilities` with only the grant and `dispatch`; `tools` stubs and typed Python exceptions; the one-time `eval` admission against the union envelope; the pre-spawn refusals (G3) | `OrchestrationHost`; any real `orchestrate` child; the sandbox spec; the wall-time budget | owner acceptance; S1 merged; ADR 0006 amendment part 1 accepted and written into ADR 0006; the F7 supplement confirmed by the owner and written into ADR 0006 (met on 2026-12-27, the owner's fourth form); F1 closed and recorded in ADR 0006 (it must be closed before `__dispatch__` is built, `docs/adr/0006-host-policy-sandbox-stub.md:226,262`; not met); where the union envelope is computed and admitted ruled (R7-Q1, G2) (conditions 2, 3, 7) |
| S3 | `crates/driver`, `crates/agent` | `OrchestrationHost`: prepare (G5), write-ahead through a driver type that can send only the four records over `Up::SessionMutation`, refusal when the append fails, admission answered from the envelope with no route to a prompt (G2), Native route only (G4), `read`, `grep` and `find` only, call and byte budgets, 4 at a time, cancellation, no hooks (2026-12-29: only for the hooks that ADR 0006 excludes; for blocking `PreToolUse` hooks S3 refuses the run until the owner answers question 1, and calls `authorize_call` if he answers (b)), no `tool.call@1` for nested calls | the sandbox spec; the wall-time kill; enabling orchestration | S2 merged; the carrier ruled (R7-Q1, G2); the G4 route reading and the G5 check order accepted (R7-Q3, F1); the integrated route test green (F5, G8) (conditions 1, 2, 4, 5) |
| S4 | `crates/sandbox`, `crates/envd`, `crates/e2e`, `crates/ai` tests | the orchestration `SandboxSpec` (D3); a wall-time budget that counts nested calls; per-backend memory and process-count refusal; `IsolationUnavailable` lifted only on a backend that enforces both; the e2e and D1 codec tests | mutating tools and `bash`, per-argument scopes, inference budgets, remote targets | S3 merged; the owner's answer to O5; the open cells of G6 closed; before the refusal is lifted on a backend: a measured over-limit test for memory and for process count on that backend, the attached-session transport test and the end-to-end test, all green (F4, F5, F6) (condition 6) |

- `sv_orchestrate_enabled` stays default off. Off: `OrchestrationDisabled` (D9). On before S4: every `orchestrate` request is refused before spawn with `IsolationUnavailable`. No `orchestrate` child runs before S4.
- Every slice merges with the convar off and reverts alone. Ordinary `eval` `tool.<name>()` calls do not change (provisional O3).
- S2 is the dispatch slice of G9 and gate item 3.
- S4 may land as S4a (wall-time accounting, no enablement) and S4b (spec, refusals, lift).

Added on 2026-12-29 (second read, F1 and F2; PROVISIONAL drafter text). The table above is unchanged; these are further conditions:

- S2 holds the environment half of the handoff (G2): the `ParentSessionHost` method, its types and the refusal before the spawn. S3 holds the host half: the checks, the entry and the acknowledgement.
- S3 merges only when the identity tests and `orchestration_handoff_end_to_end_without_preseeded_host` are green, when the fetch rule of G2 has a mechanism, and when every omp process takes its build id in `omp_app::entry::main`, directly after `protect_process` (G5, "Same build, same decoder", Limits).
- S4 lifts nothing for an attached session before the handoff has a message on that connection.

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

Slice of each council test: the `crates/session` row lands in S1. The `crates/tools` row, the admission row, `orchestration_grant_limits_bridge_capabilities`, `dispatch_op_absent_without_orchestration_grant` and `dispatch_rejects_malformed_typed_request` land in S2. The `crates/driver` row lands in S3. The other `crates/envd/src/eval/tests.rs` tests and the `crates/ai` and `crates/e2e` rows land in S4. `orchestrate_prompts_once_for_whole_run` has two halves: S2 asserts one admission query for the `eval` call, and S3 asserts zero approval-route calls for nested calls (G2). One admission query is not one user prompt (F6): `orchestrate_one_user_prompt_for_whole_run` (S3, added on 2026-12-27) asserts the prompt count. The two judge-named rows land in S2 (pre-spawn refusals, G3).

### Tests added under condition 9

The reviewer's missing tests (G9), with names given in the 2026-12-25 expansion; tests marked (+) are added by that expansion. The S0 rows give the names as built and run (G8). Every other name is a proposal: none exists in `crates/`, and the owner has not accepted them. The redraft of 2026-12-27 marks the tests it adds with (r) and the assertions it sharpens with "respecified", each with its finding; they are proposals too. On 2026-12-27 the owner accepted the departure they make from the reviewer's split (G9, the fourth departure). None of these tests exists.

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
| S3 | `crates/driver` | `orchestration_host_prepares_canonical_args_and_call_id` (+) | canonical arguments and call id `<parent>/n<seq>`; respecified (F3): `nested.dispatch` holds the arguments as sent, byte for byte; the request holds the canonical object; the identity and the revision are the granted ones; the record is appended before the request is issued |
| S3 | `crates/driver` | `orchestration_host_never_prompts_for_argument_scoped_tool` | zero approval-route calls for nested `read`, `grep`, `find`; respecified (F6): the fixture forces an admission query for a nested call, so the test cannot pass with no query; the query is answered from the envelope; a call inside it runs; a call outside it raises `ToolRefused`; zero approval-route calls in both cases |
| S3 | `crates/driver` | `orchestration_host_refuses_tool_revised_mid_run` | a revision change after the grant refuses the call |
| S3 | `crates/driver` | `orchestration_host_refuses_non_native_route` (+) | no `ExternalDispatchRequest` for a non-Native route; respecified (R7-Q3, G4): no request unless the session registry resolves the tool to `ToolRoute::Remote`, and the request's `route` is that value; a session tool, an agent-side `Native` tool and a `Worker` tool are refused |
| S3 | `crates/driver` | `orchestration_host_output_byte_budget_exhausts_typed`, `orchestration_host_caps_concurrency_at_four` | byte budget raises `BudgetExhausted`; at most 4 nested calls in flight |
| S3 | `crates/driver` | `orchestration_host_fires_no_tool_hooks_for_nested_calls` (+), `orchestration_host_writes_no_tool_call_entries_for_nested_calls` (+) | no tool hooks and no `tool.call@1` for nested calls |
| S4 | `crates/sandbox`, `crates/envd` | `orchestration_spec_refused_per_backend_without_memory_enforcement`, `orchestration_spec_refused_without_pids_enforcement` (+) | refusal under `Reject` matches the G6 table |
| S4 | `crates/envd` | `orchestration_crashed_child_settles_typed` (+) | a crashed child settles with a typed outcome and `orchestration.end` |
| S2 | `crates/envd` | `eval_admission_unchanged_without_orchestrate` (r) | R7-Q1, placement A only: an `eval` call with no `orchestrate` raises the same admission query as before the slice |
| S3 | `crates/driver` | `orchestration_host_refuses_nested_fetch` (r) | a nested `read`, `grep` or `find` query with any `fetch` entry, or with `fetch_unnamed` set, is refused and never prompts; a local read by the same tool runs |
| S3 | `crates/driver` | `orchestration_host_refuses_explicit_deny_without_prompt` (r), `orchestration_host_checks_roster_on_invoking_snapshot` (r) | F1: a tool set to `deny`, and a name outside the invoking request's roster, are each refused before `nested.dispatch` records an admission and before any request is issued. The plan-file case moves to phase 2: `PLAN_SCOPED_TOOLS` is `["write"]` (`crates/tool/src/restrictions.rs:35`), and S3 grants only `read`, `grep` and `find`, so no legal grant can reach it |
| S3 | `crates/driver` | `orchestration_host_opens_no_execution_unit_before_append` (r), `orchestration_host_forwards_restrictions_to_environment` (r) | F1: nothing is prepared, previewed or invoked before the append returns; the request carries the invoking request's restrictions |
| S3 | `crates/driver` | `orchestration_host_refuses_unanswered_admission_query` (r), `orchestration_host_refuses_after_grant_retired` (r) | F2: a query with no envelope entry, a query whose call id is not `<parent_call_id>/n<seq>` under a live grant, and a query whose tool or revision is not the granted one are each refused and never prompt; a call after the parent call settles, or after the parent binding retires, is refused. A protected-path query and a query of an unknown kind are dropped for slice 1: `AdmitInvocation` has no kind and no protected marker (`crates/proto/proto/omp/env/v1/env.proto:797-812`), and a protected touch needs a write tier or a shell write (`crates/envd/src/admission.rs:915-936`), which `read`, `grep` and `find` never raise |
| S3 | `crates/driver` | `orchestrate_one_user_prompt_for_whole_run` (r) | F6: under an asking policy the approval authority receives exactly one request for the run; under an allowing policy, none; under `deny`, or in a session that cannot ask, the run is refused |
| S3 | `crates/app/tests` | `orchestration_dispatch_journals_and_settles_while_parent_eval_in_flight` (r) | F5: with a real envd `eval` stream open, one nested call goes through `ParentSessionHost::dispatch`, `OrchestrationHost`, the write-ahead `Up::SessionMutation`, the grant-bound executor chosen under R7-Q1 and the settle record; zero approval-route calls for the nested call; in-process transport; a test harness sends the dispatch, so no sandboxed child runs |
| S4 | `crates/app/tests` | `orchestration_dispatch_over_attached_session_uds` (r) | F5: the same route on the UDS connection to a project daemon |
| S4 | `crates/sandbox`, `crates/envd` | `orchestration_spec_tolerates_no_resource_capability` (r) | F4: the orchestration spec lists neither `ResMemory` nor `ResPids` in `tolerated` |
| S4 | `crates/envd` | `orchestration_memory_ceiling_kills_child` (council-named; respecified), `orchestration_pids_ceiling_holds` (r) | F4, F6: on each backend where the refusal is lifted, the real orchestration worker is driven over the limit and is stopped; a backend with no such run stays refused |

### Tests added or sharpened by the second read (2026-12-29)

PROVISIONAL drafter text of 2026-12-29. Origin: the second read of 2026-12-29, with the finding named in each row; one row is the drafter's own. None of these tests exists. The owner's "Accept all four" of 2026-12-27 covers the tests marked (r) and not these, which are marked (s) (question 5 of "For the owner (2026-12-29)"). The rows above are unchanged. Each test has a control, which must fail when the rule is removed or show that the fixture can detect the opposite.

| Slice | Crate | Test | Asserts | Control |
|---|---|---|---|---|
| S1 | `crates/session` | `nested_dispatched_digest_covers_the_request_bytes` (s) | F3, if question 2 is answered with (a): the method gets argument bytes whose spelling a second serialization would change (extra spaces, `1.0`, an escaped letter), and the digest in the record is the SHA-256 of exactly those bytes, computed by the test | the test shows that parsing and serializing those bytes again gives other bytes, so a method that serializes again fails |
| S2 | `crates/envd` | `orchestration_spawns_only_after_a_matching_acknowledgement` (s) | F2: a parent without the method, no acknowledgement, and an acknowledgement with another grant id or digest each give the typed fault, and the spawn step is not reached. The spawn step is a recorded stand-in, because no child runs before S4 | a matching acknowledgement reaches the spawn step once |
| S3 | `crates/driver` | `orchestration_host_refuses_identity_not_granted` (s) | F1: the grant holds `read@A`, and the host's registry resolves `read` to `Remote` revision B. The stub sends A, then B: each is a typed refusal that names the identity rule, with zero requests. The same for a name that was removed. With A in the registry, a stub that sends B is refused too | with A in the registry, a stub that sends A issues one request. The old step 1 lets "registry B, stub sends A" through; a host that ignores the revision of the stub lets "registry A, stub sends B" through |
| S3 | `crates/driver` | `orchestration_host_runs_the_checked_identity_across_a_replacement` (s) | F1: a barrier stops the call after each of the steps 1 to 8 in turn, and there the registry that the test's kernel stand-in would hand out is replaced by one with B. Exactly one request is issued, and its identity is A | without the replacement the same request is issued. The test shows that a new lookup in the stand-in does give B, so a host that looks the name up again at any later step fails |
| S3 | `crates/driver` | `orchestration_host_refuses_aliases_and_qualified_names` (s) | F1: `glob` is granted, and `glob@omp/core` is sent, with the claimant that really holds the name; it is refused by the identity rule, with zero requests. `find` is refused as unknown | `glob` itself runs, and the fixture shows that the registry resolves `glob@omp/core` to the same identity, so a host without the byte comparison runs it. The `find` case proves no rule while the registry has no tool aliases; it only fixes the error text |
| S3 | `crates/driver` | `orchestration_host_decodes_arguments_once` (s) | F1. Part 1, a counting decoder supplied by the test: for one nested call it is entered exactly once. It writes the number of the entry into the object it returns, so two decodes of the same input give different objects. The deny, roster and envelope checks each record the object they were given, and the request is captured at the executor: all carry number 1. A counting serializer is entered once, and the digest in the record is the digest of the captured request bytes. Part 2, the real decoder: malformed JSON, a document that is not an object and a key given twice are refused with zero entries into the executor, and an argument alias reaches the checks as the canonical key | a host that decodes twice gives a count of 2, and number 2 in a check or in the request, even though a real decoder would return equal objects. A well-formed call runs, and its record holds the arguments as sent. A decoder that puts an empty object in place of bad input fails part 2 |
| S3 | `crates/driver` | `orchestration_host_refuses_nested_fetch_without_query` (s) | the drafter's fetch rule (G2): under an allowing policy the environment sends no query, and a nested `read` of a URL is refused with zero requests | the same call, sent straight to the environment by the test under the same policy and against a local web server, runs and raises zero admission queries: that is the hole the rule closes. Once the host can judge arguments, a local `read` runs under the same policy |
| S3 | `crates/driver` | `orchestration_host_refuses_bad_handoff` (s) | F2: each case changes one field of a good handoff and expects its own reason: a stale binding generation; a parent call of another session; a parent call that is not in flight, or that has no `orchestrate`; a granted name that was not requested; `eval`; a revision the session registry does not resolve; effects outside the union; effects that differ from the admission query; a missing restrictions snapshot; a failed grant append. After each case the test sends a nested call anyway: no entry, zero requests, zero prompts. A second handoff is refused and leaves the first entry as it was | the unchanged handoff installs one entry after the append, and the same nested call then issues one request |
| S3 | `crates/driver` | `orchestration_refuses_session_with_tool_call_hook` (s) | question 1, while it is open: a session with a `tool_call` hook gets a typed refusal that names the hook, and a hook attached during a run refuses the next nested call | the nested call before the hook was attached ran. The same hook refuses an ordinary `read`, so it is a real hook. The same session without it starts a run |
| S3 | `crates/app/tests` | `orchestration_handoff_end_to_end_without_preseeded_host` (s) | F2: a real `eval` call with `orchestrate` goes through the real admission and the real handoff, and no test code writes an entry on the host. A call inside the envelope runs. With the handoff missing, stale, or from the wrong parent, and after retirement, the harness sends the same nested call anyway: the executor is invoked zero times and there is no nested prompt | the same nested call runs in the good case, and runs once before the retirement. With the handoff call removed it fails. Before S4 every `orchestrate` request is refused for lack of a sandbox (G3), so the test build puts a stand-in in place of the sandbox and the child; production stays refused |
| S3 | `crates/driver` | `orchestration_host_bounds_request_before_decode` (s) | F7, child to host: a request over `sv_orchestrate_max_output_bytes` is refused, and both decoders, of the wire request and of its arguments, are entered zero times by count | a request at the limit enters each once |
| S3 | `crates/driver` | `orchestration_host_bounds_progress_before_aggregation` (s) | F7, host to child: a tool that sends many progress events that together exceed the limit, and a tool with one final result over it, are each cut off, and the bytes the host holds stay under the bound at every step | a test that measures only the final result passes with a host that buffers everything; this one must fail on that host |

More tests of the same day. The first is for the correction in G5 ("What holding the `Arc<Registry>` fixes"); `orchestration_host_asks_blocking_hooks` is for question 1 as reworded after the owner's decision on hooks; the others are for the stepped read ("Same build, same decoder" in G5, and the order of retirement in G2):

| Slice | Crate | Test | Asserts | Control |
|---|---|---|---|---|
| S3 | `crates/driver` | `orchestration_host_ignores_host_roster_changes` (s) | F1: during a run, `replace_host_tools` is called on the very `Arc<Registry>` that the grant entry holds. A host roster that names `read` is rejected with `HostToolConflict`, and a nested `read` still issues one request with identity A. A roster that adds a new tool is accepted, and a nested call of it is refused. A handoff that grants a name found only in a host roster is refused | after the call, `resolved_identity` on the held `Arc` returns the new tool, so the fixture does change the held registry. A host that resolves with `resolved_identity` and skips the route check runs the new tool |
| S3 | `crates/driver` | `orchestration_host_refuses_other_build` (s) | F1, rule `build`: an environment whose registry has the same `read@A` with other code, and whose `ServerHello` names another build, is refused at the handoff with `HandoffRefused { reason: build }`: no entry, no child, zero requests. The same when the environment's build is empty, when the host's is empty, when both are empty, and when there is no `ServerHello` | with equal, known builds the same handoff installs an entry. The name and revision comparison accepts the other environment, so without the rule its code runs. A host that uses `is_stale` lets the two cases with an empty host build through |
| S3 | `crates/app` | `build_id_is_taken_before_the_first_command_step` (s) | F1, rule `build`: a copy of the omp executable starts and stops at a test point right after `entry::main` has taken the id. The test replaces the file and lets the process go on. The build it reports, as a session and as `omp envd`, is the one of the file it was started from | the test shows that `of_executable` gives another id for the new file. With the first use left where it is today, the process reports the id of the new file, and the test fails |
| S3 | `crates/driver` | `orchestration_host_refuses_arguments_that_decode_differently` (s) | F1, rule `decoder`: a test tool whose decoder reads its own canonical output differently, once through an alias and once through a repaired value, is refused with the rule `decoder` and zero requests. For `read`, `grep` and `glob`, over generated arguments, the parameters the environment's decoder gives for the request bytes equal the ones the host checked, defaults included | the test tool without the alias runs. The fixture shows that its two readings differ, so a host without the rule issues the request |
| S3 | `crates/driver` | `orchestration_host_asks_blocking_hooks` (s) | question 1, only if the answer is (b): the host calls `authorize_call` once for each nested call, with the origin `eval`, before the record. A blocking hook that refuses, one that fails, one that times out and one that asks for an approval each give a refusal that names the hook, with zero requests. If a hook changes the arguments, the request and the digest carry the changed object; if it changes the target to a tool that is not granted, the call is refused by the identity rule. An advisory hook and an extension `tool_call` hook see nothing | with the same hooks a granted tool that they do not guard runs, and the advisory and the extension hook do see the model's own `read`. A host that asks no hook issues the request; a host that sends the object from before the hook fails the changed case |
| S3 | `crates/driver` | `orchestration_host_orders_retirement_and_dispatch` (s) | F1 and F2: a barrier holds the call after the admitted record and before the request. The turn is cancelled, the parent settles, or the binding is retired; then the barrier opens. Zero requests, a refusal with the rule `retired`, and a `nested.settle` that says aborted. With the barrier after the request, the request's token is cancelled and the call settles once | without the retirement the same held call issues one request. A host that checks only when the call arrives issues it in every case |

Precision for tests that are already named (their rows are unchanged):

- **F1.** In phase 2, `orchestration_host_checks_roster_on_invoking_snapshot` needs a legal grant of `write` under a plan file, with one allowed and one forbidden target.
- **F3.** `anonymize_scrubs_nested_record_arguments` first shows that its search finds the raw argument string and the digest in the record before anonymization, and then that neither survives.
- **F4.** `orchestration_memory_ceiling_kills_child` and `orchestration_pids_ceiling_holds` name the backend that ran and fail when it is another one or when the run is skipped. The second counts the total of descendants, shows that the one over the limit is not created, and checks the typed outcome and the cleanup (G6).
- **F5.** `orchestration_dispatch_journals_and_settles_while_parent_eval_in_flight` uses a harness in place of the child, so it is no evidence about a sandboxed child. `orchestration_dispatch_over_attached_session_uds` is evidence about the transport. Only `orchestration_read_grep_end_to_end`, with a real sandboxed child on a backend that is not refused, is evidence about the whole route. It may not be skipped or mocked where it counts as a gate.
- **F6.** `orchestration_host_never_prompts_for_argument_scoped_tool` fails when the fixture emitted no admission query. The refusal of a session that cannot ask (`orchestrate_one_user_prompt_for_whole_run`) is tested under a policy that really asks: the same policy in a session that can ask gives exactly one prompt.
- **Hooks.** `orchestration_host_fires_no_tool_hooks_for_nested_calls` covers the hooks that ADR 0006 excludes (amendment of 2026-12-29, rule 2): the other tool events, advisory and `async` `PreToolUse` hooks, and extension `tool_call` hooks in the `OBSERVE` phase. It shows that the model's own call fires them. While question 1 is open, it subscribes only to the other tool events, because a `tool_call` hook of any kind refuses the run. The blocking hook that refuses is in `orchestration_refuses_session_with_tool_call_hook` until then, and in `orchestration_host_asks_blocking_hooks` if the answer is (b).

Could a version without the rule still pass? (2026-12-29, after the partial reread; PROVISIONAL drafter text.) The drafter asked this of every (r) and (s) test.

- **(s) tests.** Changed above because the answer was yes, or because a case could not be built: the digest, identity, replacement, alias, decode-once, nested-fetch, bad-handoff, end-to-end and request-bound rows; the hook row got a stronger control. Unchanged: the acknowledgement row, where each case changes one field and the spawn step is counted, and the progress row, where the bytes held are measured at every step.
- **(r) tests.** Their rows stay as the owner accepted them. Each needs what follows, or it can pass without its rule:
  - `eval_admission_unchanged_without_orchestrate`: compare with a query recorded on the commit before the slice, not with a second run of the same build. Also assert that the query still arrives before the arguments are committed; an argument-scoped gate sends an equal query later (`crates/envd/src/admission.rs:533-552`).
  - `orchestration_host_refuses_nested_fetch`: the envelope declares fetch with the same credentials flag, so that the subset check alone would allow the query. `fetch` and `fetch_unnamed` are separate cases, and the refusal names the fetch rule. While the host refuses every tool that declares fetch (G2), the test gives the query to the handler directly.
  - `orchestration_host_refuses_explicit_deny_without_prompt`: the entry on the host grants the denied tool, and the refusal names `deny`. Otherwise the grant check refuses first, and the test passes without step 4.
  - `orchestration_host_checks_roster_on_invoking_snapshot`: the entry grants the name that the snapshot forbids, and the refusal names the roster. The kernel's current roster differs from the snapshot in both directions: widened later still refuses, narrowed later still runs. With equal rosters a host that reads the current one passes.
  - `orchestration_host_opens_no_execution_unit_before_append`: the test holds the append, sees zero requests while it is held, then one after it is released. An append that fails gives zero.
  - `orchestration_host_forwards_restrictions_to_environment`: the snapshot differs from the kernel's current restrictions, and the request carries the snapshot.
  - `orchestration_host_refuses_unanswered_admission_query`: each case changes one field of a good query and names its rule, and the good query is allowed. Without that control an executor that refuses every query passes.
  - `orchestration_host_refuses_after_grant_retired`: the same call runs before the retirement. Three separate cases: the parent call settles, the turn is cancelled, the binding is retired.
  - `orchestrate_one_user_prompt_for_whole_run`: the run makes at least two nested calls and they return results, under the asking policy and under the allowing one. A run with no nested call has one prompt with or without the rule.
  - `orchestration_dispatch_journals_and_settles_while_parent_eval_in_flight`: the test releases the parent only after it has seen `nested.settle`, and it sees `nested.dispatch` while the nested tool is still held.
  - `orchestration_dispatch_over_attached_session_uds`: the test shows that the daemon is another process and that the nested call crossed the socket. Otherwise a fall back to the in-process transport passes.
  - `orchestration_spec_tolerates_no_resource_capability`: it reads the spec that reaches the backend, not the one the builder returned, and a spec with `tolerate_missing` is detected.
  - `orchestration_pids_ceiling_holds`, and `orchestration_memory_ceiling_kills_child` beside it: the typed outcome names the limit that ended the run, and the same load completes under a higher limit. Otherwise the wall-time kill passes for the ceiling.

Countermodels of the stepped read (2026-12-29; step 3 of `/private/tmp/adr0087-read3.md`; PROVISIONAL drafter text). For each of the 26 marked tests the reviewer gives a wrong implementation that would still pass. The drafter checked each one. Twenty-one are right, and the tests take these cases over:

- `eval_admission_unchanged_without_orchestrate`: recorded queries for an asking, an allowing and a denying policy, and for two different argument objects.
- `orchestration_host_refuses_explicit_deny_without_prompt`: each granted tool in turn is the denied one.
- `orchestration_host_opens_no_execution_unit_before_append`: while the append is held, the test also counts prepared units, spawned tasks and calls of `Registry::invoke`, not only requests.
- `orchestration_host_forwards_restrictions_to_environment`: at least two nested calls, and each request carries the snapshot.
- `orchestration_host_refuses_unanswered_admission_query`: one more case, effects outside the envelope.
- `orchestration_host_refuses_after_grant_retired`: the race is its own test, `orchestration_host_orders_retirement_and_dispatch`.
- `orchestrate_one_user_prompt_for_whole_run`: more nested calls than the concurrency limit of 4, over all granted tools.
- `orchestration_dispatch_over_attached_session_uds`: no test code writes an entry on the host. A second session on the same daemon that sends the handoff, the acknowledgement or the dispatch of the first is refused.
- `orchestration_pids_ceiling_holds`: the process over the limit is a grandchild.
- `nested_dispatched_digest_covers_the_request_bytes`: the integrated test `orchestration_dispatch_journals_and_settles_while_parent_eval_in_flight` also compares the recorded digest with the bytes the environment received.
- `orchestration_spawns_only_after_a_matching_acknowledgement`: in process the acknowledgement is the return value of the call, so another session cannot send it. The case belongs to the UDS test above.
- `orchestration_host_refuses_identity_not_granted` and `orchestration_host_runs_the_checked_identity_across_a_replacement`: another implementation under the same identity is the subject of `orchestration_host_refuses_other_build`. The second test also checks that the request went out on the client the entry holds.
- `orchestration_host_refuses_aliases_and_qualified_names`: also a claimant that is shadowed, another letter case, and a name with a space added. All are refused by the identity rule.
- `orchestration_host_decodes_arguments_once`: the environment's reading is the subject of `orchestration_host_refuses_arguments_that_decode_differently`.
- `orchestration_host_refuses_nested_fetch_without_query`: also `grep` of a URL, and `read`, `grep` and `glob` of a resource that a credentialed resolver serves (`ssh://`, with a test resolver). `glob` has no URL case, because it never fetches one (`crates/tools/src/glob.rs:209-219`).
- `orchestration_host_refuses_bad_handoff`: the parent call is cancelled after the checks and before the entry is installed; no entry is left.
- `orchestration_refuses_session_with_tool_call_hook`: every later nested call is refused while the hook is attached, not only the next one.
- `orchestration_host_bounds_request_before_decode`: the test measures the most bytes held for one request while it is read. Today the reader of the eval child accepts a frame of 64 MiB (`crates/envd/src/eval/process.rs:67`, `:2077`), so the bound must apply in that reader for an orchestration cell.
- `orchestration_host_bounds_progress_before_aggregation`: two nested calls that are each under the budget and together over it; the second is cut off.
- `orchestration_host_ignores_host_roster_changes`: two host claimants and generated tool names, and every name found only in a host roster is refused.

Five are true of the one test but are already covered elsewhere, so they change nothing: `orchestration_host_refuses_nested_fetch` (the case with no query has its own test); `orchestration_host_checks_roster_on_invoking_snapshot` (no phase 1 tool has arguments in the roster's scope, `crates/tool/src/restrictions.rs:35-45`; the phase 2 case is under F1 above); `orchestration_dispatch_journals_and_settles_while_parent_eval_in_flight` and `orchestration_handoff_end_to_end_without_preseeded_host` (a real child is the subject of `orchestration_read_grep_end_to_end`); `orchestration_spec_tolerates_no_resource_capability` (a backend that ignores the limits fails the two ceiling tests).

## Owner questions

- **O1.** Trigger the capability through an `orchestrate` block on `eval` (council recommendation), through a `dyn` device, or through a new roster tool (which needs the ADR 0024 benchmark)?
- **O2.** Default off (council recommendation) or on?
- **O3.** Should ordinary eval `tool.<name>()` calls move to the same audited host path, which would close their current audit gap?
- **O4.** Are mutating tools and `bash` ever in scope?
- **O5.** On a sandbox backend that cannot enforce a memory limit, should the call be rejected, or use a host-side rlimit floor? `RLIMIT_AS` may conflict with how free-threaded CPython reserves address space. The council named macOS Seatbelt as a possible case without verifying it; see the corrections below.

## For the owner (2026-12-29)

PROVISIONAL drafter text of 2026-12-29, written against the second read of that day. Nothing here is decided. Until the owner answers, the rule named "until then" holds, and it refuses.

1. **Do blocking hooks also judge `__dispatch__` calls?** (F1, `PreToolUse`; reworded 2026-12-29 after the owner's decision of that day.) The owner decided that approved, blocking `PreToolUse` hooks judge every applicable nested `eval` tool call. ADR 0006 records it ("Amendment (2026-12-29): blocking hooks judge nested tool calls"), and it is built for ordinary nested calls (`c7769dfda4`). ADR 0006 (amendment of 2026-12-29) reads his sentence that blocking hooks "cannot be bypassed through recursion or alternative dispatch paths" as covering `__dispatch__`; he has not corrected that reading.
   - (a) Refuse to start a run in a session that has a `tool_call` hook. Effect: no hook is bypassed, and users with any such hook, even one for `Bash` only, cannot use orchestration.
   - (b) The same rule as for ordinary nested calls, through `LifecycleHooks::authorize_call` (`crates/contract/src/hooks.rs:929-1006`, at `c7769dfda4`) with the origin `eval`. Effect: a blocking hook judges a `__dispatch__` call as it judges any other nested call, and it can refuse or change it; a hook that fails, times out or asks for an approval refuses the call; advisory hooks and observers do not run, and extension `tool_call` hooks outside `OBSERVE` do; each guarded call costs a hook run; and ADR 0006 needs one sentence that names `__dispatch__`. (Until 2026-12-29 this option let a hook refuse but not rewrite.)
   - (c) Run no hook and document it. Effect: a hook that blocks `read` blocks the model's `read` and an ordinary nested `read`, and not a `__dispatch__` one, so the origin of a call weakens the policy.
   - Recommendation: (b), so that one decision judges every call and its origin cannot weaken it. (Until 2026-12-29 the recommendation was (a) for phase 1.) Until then: (a), the refusal stays. `LifecycleHooks::subscribed` (`crates/contract/src/hooks.rs:1083`, at `c7769dfda4`) can tell the host. The host checks it at the handoff and again before each nested call.
2. **The digest that binds the arguments as sent to what ran** (F3). The council chose G5 option (a), provisionally; one seat pinned the bytes.
   - (a) SHA-256 of the exact bytes of `ExternalDispatchRequest.args`, with the algorithm named in the record. Effect: the digest covers what was sent to the environment, and an auditor who starts from the arguments as sent needs omp's decoder and serializer at the recorded revision.
   - (b) A digest of a separately defined canonical form of the object. Effect: an auditor can compute it without omp's serializer, but it is a second serialization and not the bytes that ran.
   - (c) No digest: the record holds both objects (G5 option (b)). Effect: no second decode, and about twice the argument bytes in each record.
   - Recommendation: (a). In (a) and (b) the anonymizer removes the digest with the arguments. Until then: S1 does not start.
3. **Which names the model may write in `orchestrate.tools`** (F1, aliases). The answer on O4 names `read`, `grep` and `find`; the registry's name for the third is `glob`, and `find` is only a spelling the command line accepts (`crates/app/src/cli.rs:286`).
   - (a) Canonical names only. Effect: the model writes `glob`, and `find` is refused as unknown.
   - (b) A fixed alias, `find` for `glob`, resolved once when the grant is made. Effect: both spellings work, and every later check still uses `glob`.
   - Recommendation: (a), with an error that names `glob`. Until then: (a).
4. **The text for ADR 0006 on F1** ("Proposed text for F1", below).
   - (a) Accept it. Effect: F1 can be closed in ADR 0006, and S2 loses that one block.
   - (b) Change it or leave it out. Effect: F1 stays open there, and S2 stays blocked.
   - Recommendation: (a), after a reviewer has read this text again. Until then: ADR 0006 is unchanged and F1 is open.
5. **The tests marked (s), and the split as a whole** (F6). "Accept all four" covered the four departures of 2026-12-27.
   - (a) Take the (s) tests into the split when gate item 1 is decided. Effect: the split has more gates than the text accepted on 2026-12-27.
   - (b) Keep the split as accepted. Effect: the identity and handoff rules have no agreed tests.
   - Recommendation: (a). Until then: no slice after S0 is released, as before.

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
- ADR 0006 carries the `__dispatch__` amendment ("Amendment (2026-12-27): `__dispatch__`"). Its text was applied on 2026-12-27 on the owner's instruction. The F7 supplement was added to it the same day, after the owner confirmed it on his fourth form. Neither accepts this record. The name is sealed and nothing is built. ADR 0006 still lists F1 as open.
- ADR 0084 placement 2 still carries its 2026-12-25 text. The advisor asks for "vendor mechanisms rejected; local capability specified in 0087", question 2 (Gemini) marked moot, and the `AGENTS.md:570` citation corrected to `:580` (the advisor's number at `e8d2580881`; the line is `:592` at `205b1e74a3`). None of this is done.
- 2026-12-29: the identity rule (G5), the handoff (G2) and the tests marked (s) are provisional text. None of it is built, and `ParentSessionHost` has no orchestration method.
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
- R7-Q4, left open with a recommendation (redraft of 2026-12-27). These are Rust method names only. The record names of D8 are the durable ones and do not depend on the choice.
  - Option (a): the four names above.
  - Option (b): the same names with the `call_` prefix. The methods that write a call's entry before it settles have it today: `call_streaming`, `call_ready`, `call_started`, `call_receipt`, `call_update` (`crates/session/src/session.rs:915`, `:931`, `:952`, `:971`, `:988`, at `3680510bad`). The methods that write the result do not: `settle`, `settle_projected`, `settle_projected_from_blob`, `fail` and `fail_projected` (`:1002`, `:1017`, `:1034`, `:1054`, `:1064`). The names become `call_orchestration_granted`, `call_nested_dispatched`, `call_nested_settled`, `call_orchestration_ended`.
  - Recommendation: (b), so the four methods follow the pre-settlement group. Either works. The owner can settle it at acceptance; it needs no council. The test names in "Tests added under condition 9" follow the choice.
  - EGM council of 2026-12-27: (b), 3 to 0. Provisional agent decision under the owner's delegation of 2026-12-27; the owner may overturn it.
- The payload of `nested.dispatch` waits for F3 (G5). The arguments as sent stay in it. Whether it also binds the canonical object is open.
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

Redraft of 2026-12-27 for F2 and F6 (drafter text, read at `3680510bad`, not run, not voted). The first five rules hold whatever carrier is chosen.

- **What the host holds.** One envelope entry for each orchestration grant: the grant id, the parent call id, the granted names and revisions, and the admitted effects. It is created only after `orchestration.grant` is appended. The stub supplies none of it (ADR 0006, rule 4, bound 2; `docs/adr/0006-host-policy-sandbox-stub.md:59-61`).
- **When it ends.** The entry is retired when the parent `eval` call settles, when the turn is cancelled, and when the parent binding is retired (ADR 0006, rule 4, bound 3; `:62-63`). After that, every `__dispatch__` under the grant is refused.
- **How an admission query is answered.** The session's `EnvToolExecutor` forwards an environment admission query to the approval route (`crates/driver/src/headless/kernel.rs:1501-1510`). The orchestration path MUST NOT have that branch. A query for a nested call is allowed only when all of these hold: its call id is `<parent_call_id>/n<seq>` under a live grant; the tool and the revision are the granted ones; the effects the query states are inside the envelope (`Effects::is_subset_of`). Every other query is refused with `ToolRefused(tool, rule)`: no envelope entry, a retired grant, a call id that is not `<parent_call_id>/n<seq>` under a live grant, a tool or revision that is not the granted one, or effects outside the envelope. In slice 1 a query that carries any `fetch` entry, or `fetch_unnamed`, is refused, whatever the hosts. No grant can name a host: `orchestrate` carries only `tools` and `budget` (D2), and `orchestration.grant` records names, revisions, the envelope digest and budgets (D8). The three tools can fetch while the fetch policy is on: `read` declares fetch (`crates/tools/src/read.rs:634`), `grep` declares it (`crates/tools/src/grep.rs:528`), and so does `glob` (`crates/tools/src/glob.rs:240`), the roster name of the tool this record calls `find` (`crates/app/src/cli.rs:286`). (SUPERSEDED 2026-12-29 for what the three tools declare; citation check of the stepped read. The declaration follows two switches, not one. `read` and `grep` declare fetch when URL fetch is enabled or when the resolvers fetch with stored credentials (`read.rs:634`, `:656-662`; `grep.rs:528`, `:128-134`). `glob` declares it only for those credentialed resolvers and never fetches a URL (`glob.rs:240`, `:209-219`). In production the second switch is always on, for all three (`crates/envd/src/tools/registry.rs:1389-1404`, `:1415-1423`). So there all three declare a credentialed fetch even when `tools.fetch.enabled` is off, and other compositions may not. The rule in this bullet does not depend on the declaration: it reads the query.) `Effects::is_subset_of` compares only the credentials flag for fetch (`crates/tool/src/lib.rs:674`), and the session path asks per host from `query.fetch` and `fetch_unnamed` (`crates/driver/src/headless/kernel.rs:1021-1033`), so the envelope check alone would allow any host. Phase 1 is therefore local reads only. A grant that names hosts needs a new field on `orchestrate` and its own proposal. Not decided here: whether the union envelope drops the declared fetch effect, so that the one prompt for the run does not name a fetch that no nested call can make. A protected-path clause and an unknown-kind clause are dropped for slice 1: `AdmitInvocation` has no kind and no protected marker (`crates/proto/proto/omp/env/v1/env.proto:797-812`), and a protected touch needs a write tier or a shell write (`crates/envd/src/admission.rs:915-936`), which `read`, `grep` and `find` never raise.
- **No query is not a pass.** The host runs the checks of G5 for every nested call, whether or not the environment asks.
- **Prompt count.** One admission query is not one user prompt (F6). S2 asserts one admission query for the `eval` call. S3 asserts how many requests reach the approval authority.
- **Open, R7-Q1, first part: the carrier.** Three options:
  - (1) A typed field on `ExternalDispatchRequest` with the grant id and the envelope digest (Opus). The agent loop builds the same struct for every external call (`crates/agent/src/dispatch.rs:2310-2321`), and `EnvToolExecutor` keeps its approval route (`kernel.rs:689`). If the field is absent or ignored, the executor prompts. The field alone does not make the path fail closed.
  - (2) No field. `OrchestrationHost` sends nested calls through an executor value built for one grant, which holds the envelope reference in place of an approval route (Fable). It has no prompt to fall back to, and the request type does not change.
  - (3) A task-local (the second form the Sonnet seat named). The task-locals of ADR 0006 R6 had to be captured and entered again at each spawn (`0006:214-218`). A spawn that misses one loses the value without an error.
  - Recommendation: (2), with the grant id and the envelope digest held by that executor value. It keeps both properties of the earlier drafter choice (a typed reference, no route to a prompt) and drops the request field. Not voted when written. EGM council of 2026-12-27: (2), 2 to 0; the third seat did not vote. Provisional agent decision under the owner's delegation of 2026-12-27; the owner may overturn it.
- **Open, R7-Q1, second part: where the union envelope is computed and admitted.** Two options:
  - (A) In the environment's admission gate. When the committed `eval` arguments carry `orchestrate`, the environment computes the union of the granted tools' declared `Effects` and raises one admission query for it. D6 item 2 and S2 already say this (`AdmissionGate::argument_scoped`, `crates/envd/src/admission.rs:476`). Cost: whether a tool is judged on its arguments is one switch for the tool, not for the call (`Registry::scopes_invocation_effects`, `crates/tool/src/registry.rs:2607`; the gate then waits for the committed arguments, `crates/envd/src/server/dispatch.rs:3819-3821`). Every `eval` call would take that path, so it must be shown that an `eval` call with no `orchestrate` is admitted as it is today (provisional O3).
  - (B) In the driver. The host computes the union from the session registry's declarations and asks the approval authority once, before it forwards the `eval` call. Cost: the environment's own gate still raises its query for `eval` (`kernel.rs:1501-1510`), so the run can prompt twice unless that query is answered from the same decision; and the grant rules of D6 item 1 that depend on the environment registry must be repeated on the host.
  - Recommendation: (A), on two conditions. `eval_admission_unchanged_without_orchestrate` passes. And the record says how `OrchestrationHost` learns the grant and the admitted envelope when the policy allows without asking; a typed call on `ParentSessionHost` before the child is spawned is the candidate, and it is not specified yet (SUPERSEDED 2026-12-29 in that last part: "The handoff", below, specifies it). Not voted when written. EGM council of 2026-12-27: (A) on these two conditions, 2 to 0; the third seat did not vote. Provisional agent decision under the owner's delegation of 2026-12-27; the owner may overturn it. The handoff is still not specified. (SUPERSEDED 2026-12-29: "The handoff", below.)
- **The handoff (second read of 2026-12-29, finding F2; PROVISIONAL drafter text of 2026-12-29, source read at `1dc611e423`, not run, not voted, not an owner decision).** It is the mechanism that one council seat named on 2026-12-27: a `ParentSessionHost` method, unavailable by default, called after the union is admitted and before the spawn. Carrier (2) and placement (A) do not change. The handoff is the only way an envelope entry reaches the host.
  1. **The method.** `ParentSessionHost` gains a typed method and its availability check, which returns `false` by default, as `evalgate_available` does (`crates/contract/src/eval_bridge.rs:172`). Provisional names: `open_orchestration` and `orchestration_available`. Its arguments are a typed struct, never `Value` (D5). It is not a bridged operation: only environment host code calls it, and the child has no name for it.
  2. **What it carries.** The parent binding (owner and generation), the parent call id, a grant id made for this call, the granted names and revisions as the environment registry resolved them, the admitted effects, and the budgets after the ceilings of D7. The stub supplies none of it.
  3. **Order.** The run is admitted; the refusals of G3 pass; the environment calls the method; the host runs the checks of item 4; the host appends `orchestration.grant`; the host installs the entry; the host acknowledges; the environment spawns the child. The acknowledgement repeats the grant id and the envelope digest, and the environment spawns only when both equal what it sent.
  4. **What the host checks.** All of these MUST hold, and a check that cannot run counts as failed:
     - the binding is live at that generation (`ParentRegistry::generation_matches`, `eval_bridge.rs:272`);
     - the parent call id is an `eval` call of this session that is in flight, and its committed arguments carry `orchestrate`;
     - the environment runs the same build as the host (rule `build`; G5, "Same build, same decoder");
     - every granted name was requested there, none is `eval`, and each name and revision is what the session registry resolves (G5, "Identity and decoding");
     - the admitted effects are inside the union of the effects that the session registry declares for those tools;
     - if the environment asked the host to admit this parent call, the host allowed it, and the effects are the ones in that query;
     - the restrictions snapshot of the parent request is found. A request that had no restrictions is recorded as unrestricted. A snapshot that is not found is a refusal, not "unrestricted";
     - the session has no `tool_call` hook (question 1 of "For the owner (2026-12-29)");
     - this is the first handoff for this parent call. A second one is refused, whatever it holds.
  5. **Refusal.** A handoff that is missing, stale, forged, mismatched, repeated or not acknowledged refuses the run before the spawn with a typed `OrchestrateFault` (provisional name `HandoffRefused { reason }`). So does a parent that does not have the method. It is never a prompt and never a default allow. "Not acknowledged" means that no matching acknowledgement arrived before the parent call was cancelled or its wall budget ended.
  6. **No entry, no dispatch.** Until the entry is installed, and after it is retired ("When it ends", above), every `__dispatch__` under the grant is refused.
     - Order of retirement and dispatch (stepped read of 2026-12-29, step 2, last escape; PROVISIONAL). Retiring the entry, installing it, and releasing a nested request each take the same lock on the entry, so one of them is first. The host reads the state of the entry under that lock as the last act before step 9 of G5. If retirement was first, no request is issued, the call is refused with the rule `retired`, and an admitted record that was already written gets a `nested.settle` that says aborted. If the request was first, its cancellation token, a child of the parent's (D4), is cancelled, and the settle says what happened. A handoff that finds the parent call cancelled installs nothing.
  - Limit: when the policy allows without asking, the host sees no admission query and relies on the environment's statement that the run was admitted. The checks of item 4 and the explicit deny of G5 step 4 bound what that statement can grant.
  - Exists today: the trait, the default-off precedent, and the generation of a binding. Must be built: the method, its types, the entry, the fault. The binding is an in-process object (`ParentBinding`, `crates/contract/src/eval_bridge.rs:197-200`), and this pass found no message for it in `crates/proto/proto/omp/env/v1/env.proto`. A session attached to a project daemon therefore has no handoff yet, and `orchestrate` is refused there until S4 adds one.
- **A fetch with no query (found by the drafter on 2026-12-29 while checking F1; not a finding of the review; PROVISIONAL).** The rule above refuses a nested query that names a fetch. When the policy allows, the environment answers its own gate and sends no query (`crates/envd/src/admission.rs:653-662`). The host cannot see the fetch either: the session registry holds only a declaration of an environment tool, which does not judge arguments (`crates/tool/src/registry.rs:1333-1341`, `:1511`), so step 6 of G5 compares the declared maximum with an envelope made from the same maximum. A nested `read` of a URL would then run, and so would a `grep` of a URL, or a `read`, `grep` or `glob` of a resource such as `ssh://`.
  - Rule: the host judges the effects of the canonical arguments itself, or it refuses the call. Until it can, it refuses every nested call of a tool whose declared effects include fetch. In production that is all three tools, whatever `tools.fetch.enabled` says (corrected 2026-12-29; "How an admission query is answered", above). So no nested call can run until one of the two ways below is built, and a declaration alone can never show that a call is local.
  - Two ways to build it, not chosen here: a typed judgment of the arguments on the host, or a "no fetch" limit that travels with the request and that the environment enforces. S3 does not merge before one is chosen.

### G3. Typed refusals before spawn (refusals 3-0; the judge's test names recorded on 2026-12-25, provisional)

- On the orchestration path the host refuses before spawn, with a typed `OrchestrateFault`, in two cases:
  - the interpreter is not `EMBEDDED_INTERPRETER`. `EvalChild::spawn` takes the external-runner branch otherwise (`crates/envd/src/eval/process.rs:611`);
  - there is no sandbox. `command_for` builds a plain `Command` when `sandbox` is `None` (`process.rs:605-610`), and `child_sandbox` can return `Ok(None)` (`crates/envd/src/exec.rs:587`).
- The orchestration path takes a sandbox, not an `Option`, and does not call `child_sandbox()` (D3).
- D10 has `IsolationUnavailable` for the second case. The first case gets `OrchestrateFault::InterpreterNotEmbedded { interpreter }` (fixed by the judge's verdict of 2026-12-25, which closes R7-Q4 for this fault; provisional until gate item 1). Neither variant exists in the tree at `04b5db0d5a`: a search of `crates/` for `OrchestrateFault`, `IsolationUnavailable` and `OrchestrationDisabled` finds nothing.
- **Judge's two tests (named 2026-12-25).** `orchestration_refuses_non_embedded_interpreter_before_spawn` in `crates/envd/src/eval/process.rs` `mod tests`; `orchestration_refuses_absent_sandbox_before_spawn` in `crates/envd/src/exec.rs` `mod tests`. They stay provisional until the owner accepts this record (gate item 1). They are recorded in "Tests the council named" as judge-named rows; the seat-suggested names there are not these. The owner gave the go-ahead to record the judge's list; he did not review the names.

### G4. Native-route tools only in slice 1; no hooks (2 seats explicit, Sonnet with one open point; hooks: note of 2026-12-29 below)

- Slice 1 grants a name only when the environment registry holds it with `ToolRoute::Native`, the test the existing nested path already makes (`crates/envd/src/eval/bridge.rs:850`, `:1117`). Phase 1 grants `read`, `grep` and `find` only (provisional O4).
- `ToolRoute` has three variants, `Native`, `Remote` and `Worker` (`crates/tool/src/registry.rs:98-110`). It has no `External` variant. "External" in D6 item 1 and in condition 4 is read here (DRAFTER'S READING) as: tools the agent loop dispatches itself (RPC host tools and session tools, ADR 0006 line 174) and worker-routed tools. None of them is granted in slice 1, and no path to them is shown.
- No `tool_call`, `call_open`, `tool_execution_start`, `tool_execution_end` or `tool_result` hook fires for a nested call (ADR 0006 "Status in omp", item 2, line 171). The four records of D8 are the audit contract. Hooks on nested calls stay deferred (ADR 0006, O-11). (SUPERSEDED 2026-12-29 for blocking `PreToolUse` hooks on ordinary nested `tool.<name>()` calls: they run, by the owner's decision of that day, ADR 0006, "Amendment (2026-12-29): blocking hooks judge nested tool calls". For a `__dispatch__` call the first sentence of this bullet holds until the owner answers question 1 of "For the owner (2026-12-29)", and until then a session with a `tool_call` hook cannot start a run. The other hooks do not fire on either path.) What this means for a user's hook is in "How a nested call differs from an ordinary call (2026-12-29)".
- Open, council question R7-Q3 (Sonnet seat): D4 step 3 sends the nested call as an `ExternalDispatchRequest` on `ExternalToolExecutor`, which is documented as the seam for worker- and remote-routed execution (`dispatch.rs:296-297`), and the request has a `route` field (`:227-228`). This record does not yet say which `route` value `OrchestrationHost` sets for an environment tool. Read at `205b1e74a3`: the agent dispatcher runs an agent-side `Native` route in process (`dispatch.rs:1613-1632`) and builds an `ExternalDispatchRequest` for an external unit (`:2308-2321`); `EnvToolExecutor` is the environment-routed executor (`kernel.rs:672-680`).
- R7-Q3, answered from source (redraft of 2026-12-27; drafter text, read at `3680510bad`, not run, not voted). Two registries hold the same tool under two routes.
  - The environment registry holds `read`, `grep` and `find` as `ToolRoute::Native` (`crates/envd/src/eval/bridge.rs:850`, `:1117`).
  - The session registry, which the agent dispatcher resolves against, declares every environment tool as `ToolRoute::Remote` (`Registry::declare_remote`, `crates/tool/src/registry.rs:2454-2469`; `declare_remote_environment`, `crates/envd/src/tools/registry.rs:1474-1492`, called from `session_registry`, `:1525`, `:1581`).
- So the record now says:
  - `OrchestrationHost` does not choose a `route` value. It sets `ExternalDispatchRequest.route` to what the session registry resolves for the name, as the dispatcher does (`crates/agent/src/dispatch.rs:1611`, `:2316`). For a granted tool that value is `ToolRoute::Remote`. The field is documented as the "Resolved worker or remote execution route" (`dispatch.rs:227-228`).
  - `OrchestrationHost` refuses a nested call whose name is a session tool (`dispatch.rs:1584`), or resolves to the agent-side `Native` route or to `Worker`. It opens no execution unit for it.
  - "Native route only" in condition 4, in D6 item 1 and in the slice table means the route in the environment registry. The grant tests that route in the environment (S2). The host tests `Remote` (S3).
  - No `ToolRoute` variant is added. `ExternalToolExecutor` is the seam for worker- and remote-routed execution (`dispatch.rs:296`), and an environment tool on it is that documented use. `EnvToolExecutor::invoke` builds the `InvokeTool` frame from the identity, the call id, the blocking limit, the output request and the restrictions; it does not read `route` (`crates/driver/src/headless/kernel.rs:1402-1435`).
  - Test: `orchestration_host_refuses_non_native_route` is respecified to this rule ("Tests added under condition 9").
- Not shown: no test was run for this reading, and the seat that asked R7-Q3 has not seen it. "External" in D6 item 1 stays the drafter's reading above; this answer does not widen it.

### How a nested call differs from an ordinary call (2026-12-29)

PROVISIONAL drafter text of 2026-12-29 (second read of 2026-12-29, finding F1, "Other attempted escapes and limits"). This is the one place that lists the differences; other sections refer to it. "Ordinary" means a call that the model makes and the agent loop runs. "Nested" means a `__dispatch__` call under an orchestration grant. A nested call does not have parity with an ordinary call, and no text may claim it.

| Subject | Ordinary call | Nested call |
|---|---|---|
| `PreToolUse` hook (`tool_call`) | runs before the tool, and can refuse the call or rewrite its target and arguments (`LifecycleHooks::authorize_call`, `crates/contract/src/hooks.rs:929-1006`, at `c7769dfda4`; `crates/ext/src/claude_hooks.rs:224`) | not decided for `__dispatch__`. An ordinary nested `tool.<name>()` call is judged by the approved, blocking hooks through the same function since 2026-12-29 (owner decision; ADR 0006, amendment of that day). He has not said that this covers `__dispatch__`. Until the owner answers question 1 of "For the owner (2026-12-29)", a session with such a hook cannot start a run |
| Other tool hooks | fire | do not fire (G4) |
| Prompt | the policy can ask for each call | never asks. The run is admitted once, and each nested call is allowed or refused against that envelope (G2) |
| Roster | checked against the snapshot of the request that made the call (`loop.rs:1687-1692`) | checked against the snapshot of the request that made the parent `eval` call. A roster narrowed after that request does not stop a nested call of the run. The owner confirmed this snapshot in the F7 supplement (checks 1 and 6), so it is not asked again |
| Record | a `tool.call@1` entry | `nested.dispatch` and `nested.settle` in the parent call (D8) |

The same for both: explicit `deny`; the roster check by name and by arguments, which includes the tools a hook removed from the roster when the request was made; the environment's write scope; and the host-side bounds on streams.

Cancelling the turn, settling the parent call, or retiring the parent binding ends the grant (G2). A change of the roster does not.

### G5. Where the prepare step runs (3-0)

- `OrchestrationHost` prepares each nested call on the host before it writes `nested.dispatch`. It resolves the tool identity, the revision and the route, and it commits the canonical argument object. `ExternalDispatchRequest.args` is that object (`dispatch.rs:225-226`, "Canonical committed argument object").
- Order: prepare, write `nested.dispatch`, invoke (`orchestration_host_journals_dispatch_before_invoke`).
- The prepare step for a call the model makes is `Dispatcher::prepare` in `omp_agent` (`dispatch.rs:1573`); the route is resolved at `:1611`. How `OrchestrationHost` reuses it (export it, or add an entry point for nested calls) is not fixed here.
- F1, redraft of 2026-12-27 (drafter text, read at `3680510bad`, not run, not voted): `OrchestrationHost` MUST NOT call `Dispatcher::prepare` for a nested call. Of the two ways the bullet above names, exporting `prepare` is rejected, and the entry point for nested calls is specified below. Two reasons in the source:
  - `prepare` is not a check. The roster checks are `check_roster`, `check_roster_arguments` and `check_roster_raw` (`crates/agent/src/dispatch.rs:1503`, `:1523`, `:1536`). Only the agent loop calls them (`crates/agent/src/loop.rs:2531`, `:2547`, `:3036`, `:3090`, `:3673`). A route that does not pass through the loop runs none of them.
  - `prepare` opens the execution unit. For an agent-side `Native` route it spawns a task that calls `Registry::invoke` (`dispatch.rs:1613-1631`).
- The nested prepare is a host step of its own. For each nested call `OrchestrationHost` runs the steps below in order. A step that fails, or that cannot run, ends in a typed refusal and never in an allow.
  1. Grant: the name is in the grant, and the revision the stub sent is the granted one. (SUPERSEDED 2026-12-29 by step 1 of "Identity and decoding", below.)
  2. Route: the session registry resolves the identity and the route, and the route is `Remote` (G4). (SUPERSEDED 2026-12-29 by step 2 of "Identity and decoding", below.)
  3. Arguments: the arguments are committed to the canonical object. The arguments as sent are kept for the record. (SUPERSEDED 2026-12-29 by step 3 of "Identity and decoding", below.)
  4. Explicit deny: `sv_tools_approval` does not set the tool to `deny`. The ordinary nested path makes this check first (`crates/envd/src/eval/bridge.rs:1010-1018`).
  5. Roster: `ToolRestrictions::check_call` (`crates/tool/src/restrictions.rs:473`) allows the name and the canonical arguments. The restrictions are those of the request that named the parent `eval` call, which that call's `ExternalDispatchRequest.restrictions` carries (`dispatch.rs:237-239`). The host takes that snapshot when it makes the grant and does not read it again.
  6. Envelope: the call fits the admitted envelope (G2).
  7. Budget: the call budget has room (D7).
  8. Record: `nested.dispatch` is appended, as admitted or as refused with the rule (G1).
  9. Dispatch: only after an admitted record is appended does the host issue the `ExternalDispatchRequest`. The request carries the same restrictions snapshot. `EnvToolExecutor` forwards it in the `InvokeTool` frame (`crates/driver/src/headless/kernel.rs:1431-1433`), so the environment's write scope stays the safety net (ADR 0006, `docs/adr/0006-host-policy-sandbox-stub.md:147-149`).
- Steps 1 to 7 run before any preview or execution. That is the order ADR 0006 requires of the agent (`0006:127`). No execution unit, stream or task is opened before step 9.
- Not fixed here: which function commits the canonical object without `prepare`. It is an implementation question for S3, bound by the sentence above. The tests are in "Tests added under condition 9".
- **Identity and decoding (second read of 2026-12-29, finding F1; PROVISIONAL drafter text of 2026-12-29, source read at `1dc611e423`, not run, not voted, not an owner decision).** The finding is right about the text: the old steps 1 to 3 compare only the revision that the stub sent, so they pass when the registry resolves another one. The three steps below replace them. Steps 4 to 9 stand. Each of them uses the identity of step 1 and the object of step 3, and nothing else.
  1. **Grant and identity.** The granted identity is the canonical name and the revision in `orchestration.grant`. The host resolves the requested name with `Registry::live_identity` in the registry that it took at the handoff (G2). It does not use `resolved_identity`, which goes on to the host tool rosters when the name is not found. The call goes on only when the requested name is, byte for byte, the canonical name of a granted tool, the resolved name and revision are the granted ones, and the revision the stub sent is the granted one. A name that is unknown, removed, ambiguous, retargeted or revised is refused with `ToolRefused(tool, rule)`. An alias is refused, and so is the claimant-qualified form `name@claimant` (question 3 of "For the owner (2026-12-29)").
  2. **Route and pin.** The grant entry holds that one `Arc<Registry>` until the grant ends. Route and declared effects are looked up in it by the identity of step 1; explicit deny and roster are looked up by the name in that identity. What the `Arc` fixes, and what it does not, is stated below under "What holding the `Arc<Registry>` fixes". The route is `Remote` (G4). `Remote` does not prove that the tool is `Native` in the environment: the environment's own grant check proves that, and the handoff carries its result. The request carries the identity of step 1. If the identity it would send is not the one of step 1, or the entry no longer holds its registry, the host refuses and issues no request. (Corrected 2026-12-29: this sentence asked the host to exclude every other implementation under the granted identity, which it cannot do; see "What holding the `Arc<Registry>` fixes".)
  3. **Arguments.** The host bounds the request before it decodes it (ADR 0006, check 3 of "Checks that hold for `__dispatch__`"). It decodes once. The result is one JSON object, the canonical object. The arguments as sent are kept byte for byte for the record. The charitable repairs that `AGENTS.md:592` locks may apply, argument aliases included, and the canonical object is what comes out of them. Input that does not give one object, or that gives a key twice, is refused. No null or empty object stands in for it. Every later check reads the canonical object, and `ExternalDispatchRequest.args` is that object's serialization. No later step reads the arguments as sent again, except to record them. Decoding runs, previews and opens nothing.
  - Step 4 reads the explicit overrides that composition froze, as the ordinary nested path does (`crates/envd/src/eval/bridge.rs:962-964`). If the host does not have them, it refuses.
  - While question 1 of "For the owner (2026-12-29)" is open, the host also refuses, before step 1, when the session has a `tool_call` hook. If he answers (b), that refusal goes away, and the host calls `authorize_call` between steps 6 and 7, before the record. The `rules` that function takes are steps 1, 2, 4, 5 and 6, so a call that a hook changed passes them again; a target that is not granted is refused. The changed arguments also pass rule `decoder`. The request and the digest use the object that comes out, and the record keeps the arguments as sent and says that a hook changed them. The state of the grant is read after the hooks have run (G2, "Order of retirement and dispatch").
  - The environment decodes the request again in its own process. It sees only the canonical object. That alone does not make the two readings equal; "Same build, same decoder", below, does.
- What exists today for this rule, and what must be built:

  | Part | Exists | Must be built |
  |---|---|---|
  | Resolve a name to a name and a revision | `Registry::resolved_identity` (`crates/tool/src/registry.rs:2550-2558`). `name@claimant` resolves a shadowed claim and returns the plain name (`:2542-2546`, `:3436-3446`) | the comparison with the grant. `Dispatcher::prepare` has none: it takes an identity and looks up the route again by name (`crates/agent/src/dispatch.rs:1573`, `:1611`) |
  | Pin on the host | holding one `Arc<Registry>` fixes the identity, route and declaration of an environment tool, and not the whole registry (see "What holding the `Arc<Registry>` fixes", below) | the grant entry keeps the `Arc` and resolves with `live_identity`. No new registry function is needed |
  | Compare and run in the environment | the environment refuses a revision that is not live, and runs the tool from the registry value it compared (`crates/envd/src/server/dispatch.rs:3730-3750`, `:3937`; `crates/envd/src/server/forward.rs:79`) | nothing for the check. It is the safety net and not the refusal this rule asks for: the executor reports it as an abort (`crates/driver/src/headless/kernel.rs:1436-1444`), not as `ToolRefused` |
  | Decode once on the host | nothing: the session registry's entry for an environment tool is a declaration with no decoder (`registry.rs:1503-1526`) | the decoder for the granted revision. Which function it is stays open, as the bullet above says |

- **What holding the `Arc<Registry>` fixes** (2026-12-29, after the partial reread; PROVISIONAL drafter text, read at `1dc611e423`). The first text of that day called the `Arc` a pin without saying of what. It is not an immutable snapshot: `Registry` has two locks inside (`crates/tool/src/registry.rs:1880-1892`).
  - Fixed while the entry holds it: `versions` and `live`, which are plain maps. Every function that adds a tool to them takes `&mut self` and ends in `insert` (`:2503-2536`), and a shared `Arc` gives no `&mut`. `live_identity` (`:2542-2546`) and `live_entry` (`:3358-3371`) read only these two maps. So for a tool declared at composition, name, revision, route and declared effects do not change.
  - Not fixed: `host_tools` (`:1887`). `replace_host_tools(&self, …)` replaces a host's whole roster in the held registry at any time (`:1995-2112`), and RPC mode calls it (`crates/app/src/rpc_mode.rs:2026`). It cannot take a name that `live` holds (`:2028-2029`), so it cannot retarget a granted environment tool. It can add, remove or revise every other name, and `resolved_identity`, `route` and `effects_owned` fall through to it (`:2550-2558`, `:2674-2689`, `:2586-2601`). Two rules keep it out: step 1 uses `live_identity`, and step 2 requires `Remote`, while a host tool's route is `Native` (`:1408-1423`).
  - Not fixed: `unmounted` (`:1891`), which `apply_availability(&self, …)` changes (`:2800-2822`). It concerns device entries only, and no device is granted.
  - Not fixed: which registry the kernel uses. `replace_tool_registry` can install another one. Only a debug assertion forbids that during a turn (`crates/agent/src/loop.rs:736-740`), and `Dispatcher::replace_registry` has only a comment (`crates/agent/src/dispatch.rs:1550-1556`). The entry is not affected, because it holds its own `Arc`.
  - Not fixed: the environment's registry, which is another value. It compares name and revision again and runs from the value it compared (the third row of the table). Two builds can give one `name@rev` to different code, and comparing name and revision does not tell them apart. (Corrected 2026-12-29: this sentence said that a rule of `AGENTS.md` forbids that. It does not: a revision numbers the argument dialect, not the code. The rule that closes it is the next bullet.)
- **Same build, same decoder (stepped read of 2026-12-29, finding on F1; PROVISIONAL drafter text, source read at `1dc611e423`, not run, not voted, not an owner decision).** The finding holds.
  - What a revision is: a family and a number that a person writes in the source of the tool (`crates/tool/src/lib.rs:277-284`; for example `crates/tools/src/grep.rs:514`). It is not a hash. `ToolSpec::projection_code` is a hash, but of one source file for the projection, and the environment does not compare it when it runs a call (`lib.rs:889-912`; `crates/envd/src/server/dispatch.rs:3730-3750`). So two builds can carry one `name@rev` with different code and a different decoder.
  - What binds the build today: the environment reports its build in `ServerHello.server_build` (`crates/proto/proto/omp/env/v1/env.proto:76-78`), and a client that attaches to a daemon replaces one of another build (`crates/envd/src/lib.rs:2276`). But `is_stale` answers "not stale" when the client does not know its own build (`crates/env/src/build_id.rs:34-36`), so that client accepts any daemon; the socket name has only eight digits of the build, and the word `unknown` when there is none (`crates/env/src/project_state.rs:166-172`). The check runs on the first connection to the daemon. The connection that carries the tool calls is a second one, and there only the policy digest is checked again (`crates/envd/src/lib.rs:1319-1326`). The handoff said nothing about the build.
  - **Rule `build`.** At the handoff the host compares its own `omp_env::build_id::current()` with the `server_build` of the `ServerHello` on the client that will carry the nested requests (`EnvClient::info`, `crates/env/src/client.rs:1336`; for an attached session that is the daemon's `ServerHello`, `crates/env/src/partition.rs:206-215`). Both must be known, that is not empty, and equal. Otherwise the run is refused with `HandoffRefused { reason: build }`. The host does not use `is_stale` for this. The grant entry holds that client, and nested requests go out on no other. A client that reconnects accepts only the same `ServerHello` (`client.rs:1257-1262`), so the comparison holds for the life of the grant.
  - **Rule `decoder`.** The host decodes with the decoder of the granted revision, the one the environment also uses; under rule `build` it is the same code. The canonical object uses the keys and values that this decoder reads. Decoding it again must give the same parameters and no repair, and the host checks that before step 4. If it does not hold, the call is refused with the rule `decoder`. This second pass reads the canonical object, not the arguments as sent, and nothing but this comparison uses its result, so "decodes once" in step 3 stays true of the arguments as sent.
  - Limits. The build id hashes the path and the file metadata of the executable, not its contents (`build_id.rs:1-10`, `:60-102`), and it is computed at first use (`:24-27`). A file replaced between the start of a process and that first use gives the id of the new file. So both processes must take the id when they start. **They do not (checked 2026-12-29):** nothing in `crates/app` asks for it, and the first use comes later. In a session it is when the session registers with or attaches to a project (`crates/envd/src/lib.rs:437-439`, `:539`, `:969`). In the daemon it is when it names its socket, or, when it is given one, after that (`crates/envd/src/server/runtime.rs:68-74`, `:142`). **Must change before S3:** `omp_app::entry::main` (`crates/app/src/entry.rs:96`), which starts both the session and `omp envd`, calls `build_id::current()` directly after `protect_process`, which must stay the first statement (`entry.rs:91-104`), and before anything else. The value is kept for the life of the process, so every later reader gets the early one. What stays open after that is a replacement between the start of the process and that call; closing it needs an identity inside the binary, which is not proposed here. The rule needs no new identity for each tool, which the reviewer proposes: host and environment are the same program, and the build covers every native tool in it. An environment of another build, such as a remote one, cannot be used for orchestration.
- On the counterexample in the finding. A replacement inside one held registry cannot happen for an environment tool today (the "Pin" row). The form that can happen is two registries that disagree: the environment grants from its own registry at revision A, and the session registry resolves B. Step 1 refuses both forms.
- Open and NOT applied, council question R7-Q2: all three seats would change D5 and the `nested.dispatch` row of D8 from "raw arguments" to the canonical committed arguments, so that the record holds the bytes that were checked and run. `AGENTS.md:583` locks "Charitable arg decoding + faithful raw journaling", and no seat read that line. D5 and D8 keep "raw arguments" until the council rules. One way to satisfy both is to journal the raw arguments as sent and the digest of the canonical object.
- R7-Q2 as posed, rejected (redraft of 2026-12-27). The question asked to replace the arguments as sent with the canonical committed arguments in D5 and in the `nested.dispatch` row of D8. `AGENTS.md:583` locks "Charitable arg decoding + faithful raw journaling". This record does not reopen a locked rule, and only the owner can lift one. D5 and D8 keep the arguments as sent.
- F3, left open: how the record binds the arguments as sent to the object that was checked and run. The request carries the canonical object (`dispatch.rs:225-226`). So the text as it stands journals one object and runs another, and nothing ties the two. Three options:
  - (a) `nested.dispatch` holds the arguments as sent and a digest of the canonical object. The record stays small. An auditor decodes the arguments as sent at the recorded revision and compares the digest.
  - (b) `nested.dispatch` holds both objects. It needs no second decode. It about doubles the argument bytes of each record, and the anonymizer has twice the text to scrub.
  - (c) `nested.dispatch` holds the arguments as sent only, and the decode at a fixed revision is declared deterministic. No field is added, and nothing in the record shows what ran.
- Recommendation: (a). The digest of a short argument object can be guessed, so the anonymize rule must cover the digest as well as the arguments; `anonymize_scrubs_nested_record_arguments` asserts both.
- Who decides F3: the choice adds a field to a journal record, a schema change that `AGENTS.md:901-907` sends to a structured review, and it sits beside a locked line, so the owner confirms the result. S1 waits for it.
- EGM council of 2026-12-27: (a), 3 to 0. Provisional agent decision under the owner's delegation of 2026-12-27; the owner has not confirmed it and may overturn it. One seat pins the digest to the exact bytes of `ExternalDispatchRequest.args`, with no second serialization; no other seat voted on that.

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
- Still open: no backend was run; the AppContainer cells; whether a Bubblewrap child can run in a delegated cgroup v2 scope (Opus seat). While its cells are open, AppContainer stays refused (the measured-ceiling rule below; "EGM council of 2026-12-27").
- F4, redraft of 2026-12-27 (drafter text, read at `3680510bad`, not voted). The table above is unchanged. Two rules follow from D3 and from the O5 answer on the owner's form:
  - **No tolerance.** The orchestration `SandboxSpec` MUST NOT call `tolerate_missing` (`crates/sandbox/src/spec.rs:450-453`) for `ResMemory` or `ResPids`. The "unless tolerated" exits in the last column therefore never apply to orchestration, and `Reject` fails on a backend that enforces neither (`crates/sandbox/src/runner.rs:248-256`, `crates/sandbox/src/backends/bubblewrap.rs:96-104`). An opt-in that tolerates a limit is the Fable minority. The form answer did not adopt it, and it needs a new owner question.
  - **A capability bit is not a ceiling.** "Not refused by the capability check" in the table is a statement about `capability.rs`, not a measurement. The refusal is lifted on a backend (S4) only after a test drives the real orchestration worker over the memory limit and over the process-count limit on that backend, and the worker is stopped. A backend with no such run stays refused. (SUPERSEDED 2026-12-29 for the process count only, second read, F4: a process-count limit can refuse the next process and leave the worker running. The proof for that limit is that the processes up to the limit start, descendants counted; that creating one more fails; and that the run settles with a typed outcome and leaves no process behind. For memory the sentence stands. A skipped run, or a run on another backend, proves nothing for either.)
- Still open after the redraft:
  - The memory metric, the descendants and the cost: provisional agent decision under the owner's delegation of 2026-12-27 (EGM council, 3 to 0; "EGM council of 2026-12-27"). Descendants count. The metric is the backend's own enforced ceiling, not RSS. Orchestration stays unavailable on every macOS host, and on Linux when the backend is Bubblewrap or Landlock. It is not an owner word, and the owner may overturn it. The O5 answer on the form equals the form's default.
  - Still open for a council: the AppContainer cells. AppContainer stays refused. The EGM council of 2026-12-27 split on them, and the fail-closed reading was taken. What the commit cap bounds is open. The process count is set by `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` (`crates/sandbox/src/runtime/windows.rs:803-806`, read at `b17ed578fc`, not run); the table cell above was written before that reading and is unchanged. No over-limit run exists on AppContainer, so the measured-ceiling rule keeps the refusal.
  - Also open for a council: the delegated cgroup v2 scope under Bubblewrap; a run on Docker and on gVisor.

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
- F5, redraft of 2026-12-27. The sentence above is now two gates in the slice table, and the two S0 tests count toward neither:
  - S3 merges only with a test of the integrated route on the in-process transport: a real envd `eval` stream open, `ParentSessionHost::dispatch`, `OrchestrationHost`, the write-ahead `Up::SessionMutation`, the grant-bound executor chosen under R7-Q1, the settle record, and zero approval-route calls for the nested call.
  - The refusal is lifted in S4 only with the same route tested on the UDS connection to a project daemon, and with the end-to-end test green.
  - Both tests are named in "Tests added under condition 9". Neither exists.
  - On the form of 2026-12-26 the two S0 tests were accepted as the pre-acceptance evidence; that answer equals the form's default.

### G9. The slice split (the reviewer's text is recorded under the owner's go-ahead; its content is provisional)

- The advisor adopted the reviewer's split. This bullet used to add "so the reviewer's text governs". The expansion below departs from the reviewer's quote, so both cannot govern (F6). Redraft of 2026-12-27: the quote is the source. The expansion, with every departure listed below, is the text put to the owner at gate item 1. The owner accepts each departure or returns the split to the quote. Until then neither is accepted. (Answered on 2026-12-27: the owner accepted all four departures; see the last bullet of this section.)
- The owner gave the go-ahead on 2026-12-25 to record the reviewer's verdict ("Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). He has not accepted the split or its expansion; both stay provisional until gate item 1. (On 2026-12-27 he accepted the four departures of the expansion; see the last bullet of this section.)
- The reviewer's split, quoted from the reviewer's verdict of 2026-12-25 (session archive, `Review84Tools.jsonl`, entry `7cfcfa12`): "First buildable slice: doc's slice 1 spans six crates; split into slice 0 spike (two tests: nested InvokeTool concurrency in envd_contract with fake ParentSessionHost; Up::SessionMutation serviced during pending external stream), slice 1 crates/session-only records + fold + anonymize with tests nested_records_are_kernel_reserved, fold_excludes_nested_records_from_provider_replay, crash_between_dispatch_and_settle_reads_uncertain, slice 2 contract+envd (OrchestrateParams, __dispatch__ typed wire, grant-limited BridgeCapabilities, eval scopes_invocation_effects hook), slice 3 driver OrchestrationHost on SessionMutator+EnvToolExecutor with calls/bytes budgets and no-prompt path (read-only tools, e2e scripted provider), slice 4 sandbox spec, wall clock kill and macOS memory decision; keep SV_ORCHESTRATE_ENABLED default off returning IsolationUnavailable until slice 4."
- The reviewer's missing tests, quoted from the same verdict: "Untested behaviours: nested InvokeTool concurrent with parent in flight, output-bytes exhaustion and 4-concurrent cap, Python exceptions ToolRefused/ToolFailed/Cancelled, DispatchRequest/Reply wire round trip and rev mismatch, stub generation and i fill, granted tool revised mid-run, nested call never prompting for argument-scoped tools, anonymizer coverage, per-backend memory ceiling."
- The reviewer's slice 0 is the two tests of condition 8 (G8). Both have run and passed. They carry other names than the expansion proposed, and the second was written in `crates/agent/tests/dispatch.rs`, not in `crates/driver/tests` ("Tests added under condition 9").
- "First slice, split under condition 9" expands the quote, and "Tests added under condition 9" names the missing tests (expansion of 2026-12-25, read at `04b5db0d5a`). The expansion departs from the quote in three places. S2 also touches `crates/tools` and `crates/tool`, where `OrchestrateParams` (D2) and `scopes_invocation_effects` live. The end-to-end test moves from S3 to S4, because no `orchestrate` child runs before S4. With the convar off the fault is `OrchestrationDisabled` (D9); with it on before S4 the fault is `IsolationUnavailable`.
- The redraft of 2026-12-27 adds a fourth departure: the tests marked (r), the sharpened assertions, and the gates added to the last column of the slice table (F1 to F6). The end-to-end test still runs before orchestration is enabled: it is in S4, and the lift of the refusal in S4 waits for it.
- EGM council of 2026-12-27: the four departures are recommended for acceptance, 3 to 0. It is an agent recommendation under the owner's delegation of 2026-12-27, not an owner word. The first bullet reserves the acceptance for the owner at gate item 1, so that vote accepted nothing.
- Owner, fourth form of 2026-12-27, question 2 ("ADR 0087 F6, the four departures from the reviewer's test split"), verbatim: "Accept all four". The four departures listed above are accepted by the owner. Reading (the drafter's, not the owner's words): the answer names the departures. It does not say that the reviewer's split as a whole, the test names or condition 9 are accepted, and it releases no slice. In those respects the split stays provisional until gate item 1.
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

**Update 2026-12-27.** "Redraft of 2026-12-27", below, answers the findings. It changes text in the implementation gate, the slice table, the test tables and G1, G2, G4, G5, G6, G8 and G9. The reviewer has not read it, so the nine verdicts above stand.

### Owner form answers of 2026-12-26 (O3, O4, O5, condition 8)

On 2026-12-26 the owner answered a form with four points. All four answers equal the option the form preselected (the council's provisional answer), and the form returns the preselected value when nobody answers in time, so this record cannot tell a confirmation from a default. The owner may overturn any of them.

- **O3:** ordinary `eval` nested calls stay unrecorded and not grant-scoped. Journal-only recording is a direction, not a slice.
- **O4:** phased. Phase 1 is `read`, `grep` and `find`; phase 2 is `write` and `edit` under one path-scoped prompt per call; phase 3, `bash`, is undecided and not permitted.
- **O5:** refuse before spawn when the backend cannot enforce the memory bound. Orchestration stays unavailable on Bubblewrap and Seatbelt meanwhile. Fable's opt-in view is not adopted.
- **Condition 8:** the two existing-path concurrency tests are accepted as the pre-acceptance evidence. Tests for the future route are still owed in S2 and S3 before this record may say the route works.

This does not accept ADR 0087. Gate item 1 is unchanged, the five BLOCKED and three NEEDS-FIXES conditions stay open, and nothing beyond the test-only S0 is authorized.

### Redraft of 2026-12-27 (F1 to F7, R7-Q1 to R7-Q4)

Who wrote it: the drafter, one agent, on the owner's instruction to redraft the gate-condition text against the review of 2026-12-26. It is not a council, not a review and not an owner decision. Source was read at `3680510bad` (the same tree is commit `d80c599287` since the author-address rewrite of 2026-12-27; other citations of the old hash in this redraft mean that tree). No test was run. It changes no owner answer and no council table. It closes no condition and authorizes nothing: this record is still Proposed, and only the test-only S0 is authorized. The reviewer has not read it.

"Fixed in text" means the text now says what the finding asked for. It does not mean that the owner accepted the text or that anything is built.

The table and the two lists below were updated after the EGM council of 2026-12-27. "Provisional" marks an agent decision under the owner's delegation of 2026-12-27. It is not an owner word, the owner may overturn it, and it authorizes nothing. The votes are those recorded in "EGM council of 2026-12-27", at the end of this record.

| Id | Disposition | Where | What remains |
|---|---|---|---|
| F1 | Fixed in text | G5 (check order), G4 (route) | The S3 function that commits the canonical object without `prepare`. The tests are proposals. ADR 0006 still lists F1 as open (`docs/adr/0006-host-policy-sandbox-stub.md:262`), and S2 now waits for that closure. The owner's fourth form does not cover F1. SUPERSEDED 2026-12-29: see "Second read of 2026-12-29". |
| F2 | Open | G2 | The fail-closed rules are written. The carrier and the placement are R7-Q1, now provisional. The handoff of the grant and the envelope to `OrchestrationHost` is not specified. SUPERSEDED 2026-12-29: see "Second read of 2026-12-29". |
| F3 | Provisional: (a). Agent decision under the owner's delegation of 2026-12-27 (EGM council, 3 to 0) | G5 | The owner may overturn it. One seat pins the digest bytes; no other seat voted on that. S3 fixes the function that commits the canonical object. |
| F4 | Provisional: refuse before spawn, no tolerance, no opt-in; descendants count; the metric is the backend's own ceiling. Agent decision under the owner's delegation of 2026-12-27 (EGM council, 3 to 0) | G6 | The owner may overturn it. AppContainer stays refused and its cells stay open (council split, fail-closed reading). The cgroup v2 check and the backend runs remain. |
| F5 | Fixed in text | condition 8, G8, the slice table | The integrated test and the transport test are gates. Neither test exists. |
| F6 | Fixed in text; the four departures accepted by the owner on 2026-12-27 (fourth form: "Accept all four") | "Tests added under condition 9", G2, G9 | The EGM council of 2026-12-27 had recommended acceptance, 3 to 0. Reading: the split as a whole, the test names and condition 9 still wait for gate item 1. |
| F7 | Closed: confirmed by the owner with two additions on 2026-12-27 (fourth form) | "Supplement for F7"; ADR 0006, "Checks that hold for `__dispatch__`" | The final text is in ADR 0006, and F7 is closed there. The wording of the two additions is the drafter's reading of the owner's words. F1 is not covered. |
| R7-Q1 | Provisional: carrier (2), placement (A) on the two conditions. Agent decision under the owner's delegation of 2026-12-27 (EGM council, 2 to 0; the third seat did not vote) | G2 | The owner may overturn it. The handoff to `OrchestrationHost` is not specified; one seat holds S2 until it is named. SUPERSEDED 2026-12-29 for the handoff: G2, "The handoff". |
| R7-Q2 | Rejected as posed | G5 | `AGENTS.md:583`. F3 replaces it. |
| R7-Q3 | Fixed in text, from source | G4 | `route` is `ToolRoute::Remote`, as the session registry resolves it. Not run. The seat that asked has not seen it. |
| R7-Q4 | Provisional: (b), the `call_` prefix. Agent decision under the owner's delegation of 2026-12-27 (EGM council, 3 to 0) | G1 | The owner may overturn it at acceptance. |

Still for the owner:

- F7: answered on the fourth form of 2026-12-27. The owner confirmed the supplement with two additions, and the final text is in ADR 0006. Nothing more is asked of the owner here.
- F4 and O5: provisional (see the table). The owner overturns it or lets it stand: descendants count, the backend's own ceiling is the metric, and orchestration stays unavailable on every macOS host and on Linux when the backend is Bubblewrap or Landlock.
- F3: provisional, (a). The owner overturns it or lets it stand. It keeps the arguments as sent, so it does not touch the `AGENTS.md:583` lock.
- R7-Q4: provisional, (b). The owner overturns it or lets it stand.
- R7-Q1: provisional, carrier (2) and placement (A). The owner overturns it or lets it stand.
- F6: answered on the fourth form of 2026-12-27. The owner accepted all four departures from the reviewer's split. The split as a whole and condition 9 wait for gate item 1 (reading; see G9).
- The G4 and G5 text for F1 and R7-Q3, as part of gate item 1.

Still for a council or a structured review:

- R7-Q1: decided provisionally. What remains is the handoff: how `OrchestrationHost` learns the grant and the admitted envelope. (2026-12-29: answered in text, not re-read; G2, "The handoff".)
- F3: decided provisionally. What remains is the exact bytes the digest covers, which one seat pinned and no other seat voted on.
- F4: the AppContainer cells, which stay open while AppContainer stays refused (council split, fail-closed reading); the delegated cgroup v2 scope; a run on each backend.
- A second read of this redraft by a reviewer that did not write it. (Done in part on 2026-12-29. The reviewer says that its partial source audit does not close this; see "Second read of 2026-12-29".)

Left as found:

- Two notes of the review outside F1 to F7. Condition 3: state the absent-sandbox fault at the entry boundary, and assert that neither a child nor an external runner was spawned. Condition 7: assert that the revision latches between sessions.
- "Status in omp" said that ADR 0006 was not amended. Corrected on 2026-12-27, with the owner's fourth form.
- This record cites the O-11 deferral as `0006:216-220`. At `3680510bad` the R6 sentence is at `:218` and the O-11 ruling at `:220-222`.
- `STATUS.md` and `TASKS.md` were not edited. The redraft did not edit ADR 0006; the F7 supplement went into it later on 2026-12-27, after the owner confirmed it.

### Second read of 2026-12-29 (OpenAI route, one reviewer)

Provenance. A read-only review of the redraft of 2026-12-27, on 2026-12-29, by an OpenAI route that could not name its exact model. It is one reviewer, not a council and not an owner ruling. It ran no test, did not check every citation, and says that the second-reader condition is not closed by it. The report was read at `/private/tmp/adr0087-second-read.md`; it is not in the repository. The drafter checked each finding against this text and the source at `1dc611e423`, by reading only.

This table is the current status of F1 to F7. It replaces the F1 and F2 rows of "Redraft of 2026-12-27". "Answered in text, not re-read" means that provisional drafter text of 2026-12-29 answers the finding and that no reviewer has read that text.

| Finding | Reviewer's verdict | Status after this text | Where | What remains |
|---|---|---|---|---|
| F1 | needs a fix | answered in text, not re-read | G5, "Identity and decoding"; "How a nested call differs from an ordinary call (2026-12-29)" | the host decoder, the comparison and the build check are not built; questions 1, 3 and 4 for the owner; F1 is still open in ADR 0006 |
| F2 | needs a fix | answered in text, not re-read | G2, "The handoff" | the method is not built; no message exists for an attached session; the fetch rule needs a mechanism |
| F3 | needs the owner | needs the owner | question 2; G5 | the owner's answer. S1 waits |
| F4 | resolved in text | test precision answered in text, not re-read | G6; the (s) section, F4 | no backend was run; the AppContainer cells |
| F5 | resolved in text | test precision answered in text, not re-read | the (s) section, F5 | none of the tests exists |
| F6 | needs the owner | needs the owner; test precision answered in text, not re-read | question 5; the (s) section, F6 | gate item 1. The four departures stay accepted by the owner |
| F7 | resolved in text | the owner's closure of 2026-12-27 stands; test precision answered in text, not re-read | the (s) section, F7 | the tests for both directions |

What the drafter did not take over from the review, with the evidence:

- The counterexample as told (replace `read` inside the session registry after the grant) cannot happen inside one registry value today. The hole in the text is real, and the form that can happen is two registries that disagree (G5, last bullet of the identity rule).
- "Pinning may require new infrastructure": on the host it does not, for the identity, route and declaration of a tool declared at composition. The `Arc<Registry>` is not an immutable snapshot of anything else (corrected 2026-12-29; G5, "What holding the `Arc<Registry>` fixes").
- An alias that the grant names explicitly: the review allows it. The text refuses every alias and asks the owner (question 3).
- Live revocation when the roster is narrowed: the review leaves it to the owner. The owner confirmed the snapshot rule on 2026-12-27 (F7 supplement, checks 1 and 6), so it is not asked again.

Partial reread of 2026-12-29 (OpenAI route; `/private/tmp/adr0087-reread.md`, not in the repository). The reviewer read only part of the text, gives no verdict on F2 to F7, and says that the second-read condition is not met. So the table keeps "not re-read". Its one finding is right: the decode-once test compared values, and two decodes of one input are equal. That test is replaced by one that counts, the other (r) and (s) tests were checked for the same weakness ("Could a version without the rule still pass?"), and the claim about the `Arc<Registry>` is corrected in G5.

Stepped read of 2026-12-29 (OpenAI route; `/private/tmp/adr0087-read3.md`, not in the repository). It is a fuller read in four steps, and it still says that the second-read condition is not met: 43 of its 71 citation rows are marked not checked. It read the text before the changes listed here, so these changes are not re-read. (Update of the same day: the reviewer has since checked the 43 rows. Of the 71, 66 hold, 4 were made more exact and 1 was wrong, the one on `glob`; all five are corrected in G2.) Its verdicts are F1 "needs a fix"; F2, F4, F5 and F7 "resolved in text"; F3 and F6 "needs the owner". What the drafter did with it:

- **One `name@rev`, two implementations: holds.** Answered in text by the rule `build` (G5, "Same build, same decoder"). The narrower rule replaces the reviewer's identity for each tool.
- **Two decoders: holds as a gap in the text.** The reviewer shows no input that they read differently, and the drafter found none: `read`, `grep` and `glob` reject unknown fields and declare no aliases today (`crates/tools/src/read.rs:100`, `grep.rs:54`, `glob.rs:46`), and nothing registers an argument alias. Answered in text by the rules `build` and `decoder`.
- **Cancellation race: holds.** Answered in text (G2, "Order of retirement and dispatch").
- **A granted tool that the environment has removed or revised gives an abort, not `ToolRefused`: not followed.** The environment's registry has no code that replaces it while the server runs, and a reconnect needs the same `ServerHello`. The handoff takes the revisions from that registry. So the case cannot occur under a live grant, and the environment's own check stays as the safety net.

The drafter found one gap that the review does not name: a nested fetch under an allowing policy raises no query (G2, "A fetch with no query").

### The ADR 0006 amendment (gate item 3)

ADR 0006 is not edited. It records owner decisions, and the text below goes into it only after the owner accepts this record and before S2 lands. On 2026-12-25 the owner confirmed this text ("confirm it too … the ADR 0006 amendment"; see "Owner go-ahead of 2026-12-25 for conditions 3, 8 and 9"). That confirmation does not edit ADR 0006 and does not accept this record.

**Update 2026-12-27.** The owner directed that the text be applied ("correct those texts on ADR 0006 based on what it come from ADR 0087"). It is now ADR 0006's "Amendment (2026-12-27): `__dispatch__`", with F1 and F7 listed there as open. That instruction replaces the "only after the owner accepts this record" condition above for the edit alone: this record is still Proposed, and no slice is released by it. The text below is kept as the drafted original.

**Update 2026-12-27, after the owner's fourth form.** The owner confirmed the F7 supplement with two additions ("Owner answers of 2026-12-27"). Its final text is under "Supplement for F7", below. The same text is now in ADR 0006's amendment, under "Checks that hold for `__dispatch__` (owner-confirmed 2026-12-27)", and F7 is closed there. ADR 0006 still lists F1 as open; the owner's answer does not cover it. Parts 1 and 2 below are unchanged.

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

- **Part 2, reopen the O-11 deferral:** council 2-1, resolved to the majority (Opus and Sonnet), owner-confirmed; see the note under the implementation gate. (2026-12-29: the text below is kept as drafted. Its sentence that the deferral "of hooks stands" for ordinary nested calls is SUPERSEDED for blocking `PreToolUse` hooks by the owner's decision of that day, recorded in ADR 0006.) Text:

~~~~
**Per-call admission (O-11), reopened for `__dispatch__` only.** The named consumer is the owner decision of 2026-12-25 on ADR 0084 placement 2. Under an orchestration grant the host decides each nested call against the envelope admitted once for the enclosing `eval`. The decision is made on the host and never opens a prompt, so "Eval-level approval is the unit of prompts" is unchanged. For ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands. `invocation_builtins` still does not travel (R6).
~~~~

- **Not adopted:** the Fable variant, which kept O-11 closed, named phase 3 (`bash`) as the consumer and corrected gate item 3 instead. It is recorded as the minority under the implementation gate.

#### Supplement for F7 (drafted 2026-12-27; confirmed by the owner with two additions the same day; in ADR 0006)

The two parts above are the owner-confirmed original and are unchanged. The review found that they do not restate every ADR 0006 check (F7). ADR 0006 listed F1 and F7 as open before its amendment takes effect. The supplement was drafted for that amendment, to go in only when the owner confirmed it.

On his fourth form of 2026-12-27 the owner confirmed it, verbatim: "Yes, with two additions council members asked for: tie the size limits to D7, and say that the roster, write-scope and stream limits apply to \_\_dispatch\_\_ too". The text below is the final one. It is in ADR 0006 under "Checks that hold for `__dispatch__` (owner-confirmed 2026-12-27)" (`docs/adr/0006-host-policy-sandbox-stub.md:245-256`), and F7 is closed there (`:263`). F1 stays open there (`:262`).

Against the draft, two things changed, and only these. Check 3 named no limit; it now names the D7 byte budget. Check 6 is new. The wording of both is the drafter's reading of the owner's words; "Owner answers of 2026-12-27" records the reading. Final text:

~~~~
**Checks that hold for `__dispatch__` (ADR 0087 G2, G4, G5).**

1. **Deny and roster before anything runs.** For each nested call the host checks explicit `deny` and the roster restrictions of the request that named the enclosing `eval`, on the committed arguments. It does so before any preview or execution and before the journal records an admission. A check that fails, or that cannot run, refuses the call. The restrictions travel with the dispatched call, so the environment still confines writes.
2. **Two revocations.** Bound 3 of decision rule 4 is unchanged: retiring the parent binding revokes later calls. The orchestration grant is also retired when the `eval` call settles. Either event refuses every later `__dispatch__`.
3. **Bounded on the host, by ADR 0087 D7.** Before it decodes the request the stub sends, the host bounds it by `sv_orchestrate_max_output_bytes`, the ceiling of D7's byte budget. It bounds the result it returns to the stub by D7's counter of bytes returned into the child (ADR 0087 D4 step 5).
4. **Ordinary calls keep the R6 rule.** "Nested calls have no per-call admission" (R6) is true of ordinary nested `tool.<name>()` calls. For `__dispatch__` the host decides each call against the admitted envelope and never prompts. `invocation_builtins` does not travel on either path.
5. **An exception, not the criterion met.** The council ruling of 2026-12-16 reopens O-11 only for a named consumer: an extension or hook that must observe nested calls, or a reported case where a nested call needed its own prompt. The reopening for `__dispatch__` rests on the owner decision of 2026-12-25 as a deliberate, owner-confirmed exception. It is not a finding that the 2026-12-16 criterion was met.
6. **The earlier checks of this record hold too.** The roster snapshot of the request that named the enclosing `eval`, explicit `deny`, the check before any preview or execution, the write scope the environment enforces, and the host-side bounds on every stream that crosses back hold for `__dispatch__`, as they hold for ordinary nested calls. The two tests that bound 2 above names are examples of these checks, not the whole list.
~~~~

#### Proposed text for F1 (2026-12-29; PROVISIONAL drafter text; needs the owner)

Origin: the second read of 2026-12-29, finding F1. This is a proposal. ADR 0006 is not edited, and F1 stays open there until the owner accepts a text (question 4 of "For the owner (2026-12-29)"). It would become check 7 of "Checks that hold for `__dispatch__`". The owner-confirmed checks 1 to 6 would not change.

~~~~
7. **The host runs the checks itself, on the identity that runs (F1).** A `__dispatch__` call does not pass through the agent loop, so the loop's roster checks do not run for it. The host runs them for each nested call, in the order of ADR 0087 G5: identity, route, arguments, explicit `deny`, roster, envelope, budget, record, dispatch. The identity is the canonical name and the revision in the grant. The host resolves the requested name in the registry it holds for that grant, and refuses unless the requested name, the resolved identity and the revision the stub sent are all the granted ones. It decodes the arguments once, and every check and the dispatched request use that one object. The host makes a grant only when the environment reports the same known build as its own, because a name and a revision do not identify code. A call whose checked identity cannot be shown to be the one that runs is refused.
~~~~

## EGM council of 2026-12-27 (under the owner's delegation of the same day)

The owner said "any questions use EGM for answers and take the decision." Three seats voted on the six open design questions. One seat first voted on the wrong document and was replaced; the replacement did not vote on R7-Q1. These are PROVISIONAL agent decisions under that delegation, not owner words, and the owner may overturn them. Where this record reserves a point for the owner (F6 at gate item 1, F7), the vote is a recommendation and the point stays open. Nothing is authorized: this record stays Proposed and only the test-only S0 is authorized. No owner answer and no council table changed.

- **F3, binding the arguments as sent.** (a): `nested.dispatch` keeps the arguments as sent and adds a digest of the canonical object. 3 to 0. One seat pins the digest as the SHA-256 of the exact `Box<RawValue>` in `ExternalDispatchRequest.args`, without re-serializing; no other seat voted on that. Two seats require that the anonymizer covers the digest too. The function that commits the canonical object without `prepare` is fixed in S3, not here.
- **F4 with O5, the memory bound.** The refuse-before-spawn rule stands, with no tolerance and no opt-in. Descendants count; the metric is the backend's own enforced ceiling, not RSS. Orchestration stays unavailable on every macOS host and on Linux when the backend is Bubblewrap or Landlock. 3 to 0. AppContainer is a split: egm-design accepts its job commit cap as the metric, egm-implementation-readiness refuses AppContainer until an over-limit run stops the worker, and egm-zoom-out defers the cells. The fail-closed reading is taken: AppContainer stays refused and its cells stay open.
- **F6, departures from the reviewer's test split.** Recommended for acceptance, 3 to 0. G9 reserves the acceptance for the owner at gate item 1, so they are not accepted yet. Update: the owner accepted all four on his fourth form of 2026-12-27 ("Owner answers of 2026-12-27").
- **F7, the supplement to ADR 0006.** Recommended for confirmation, 3 to 0, with two additions that one seat each asked for and no majority adopted: a sentence that the roster snapshot, explicit `deny`, the check before preview, the write scope and the bounded streams hold for `__dispatch__` too (egm-design); and bounds pinned to D7 (egm-implementation-readiness). It still needs the owner before it can amend ADR 0006, because that record is locked and a delegation does not reopen it. Update: the owner confirmed it with both additions on his fourth form of 2026-12-27, and the final text is in ADR 0006 ("Owner answers of 2026-12-27").
- **R7-Q1, the carrier and the placement.** Carrier (2), an executor with no approval route; placement (A), the environment gate, on the two conditions the text names. 2 to 0; the third seat did not vote. One seat adds that S2 does not start until the handoff is named: a `ParentSessionHost` method, unavailable by default, called after the union is admitted and before the spawn.
- **R7-Q4, the method names.** (b), the same names with the `call_` prefix. 3 to 0.

A second read of this redraft by a reviewer that did not write it is still required before any condition is called closed.

## Owner answers of 2026-12-27 (fourth form: F6 and F7)

On 2026-12-27 the owner answered a fourth form. Two of its questions are about this record. Every question of the form was preselected on "Leave it open", "Not now" or unticked, except question 9. Both answers below differ from their preselection, so they are the owner's choices and not defaults. The option texts were drafted by the agent. The notes field was empty. The answers are quoted verbatim. The questions are named as the record of the form names them.

- **Question 2, "ADR 0087 F6, the four departures from the reviewer's test split":** "Accept all four".
- **Question 3, "ADR 0087 F7, the supplement to ADR 0006":** "Yes, with two additions council members asked for: tie the size limits to D7, and say that the roster, write-scope and stream limits apply to \_\_dispatch\_\_ too".

What the answers change:

- **F6: the four departures are accepted by the owner.** They are the ones G9 lists. S2 also touches `crates/tools` and `crates/tool`. The end-to-end test is in S4, not in S3. The fault is `OrchestrationDisabled` with the convar off and `IsolationUnavailable` with it on before S4. The tests marked (r), the sharpened assertions and the gates added to the last column of the slice table stand.
- **F7: the supplement is confirmed, and F7 is closed.** The final text is under "Supplement for F7". It is in ADR 0006's `__dispatch__` amendment since 2026-12-27, under "Checks that hold for `__dispatch__` (owner-confirmed 2026-12-27)", and F7 is closed there. That part of the S2 merge gate is met.

Readings. These are the drafter's, not the owner's words, and the owner may correct them:

- F6: the answer names the departures. It does not say that the reviewer's split as a whole, the test names or condition 9 are accepted. Those wait for gate item 1, as before.
- F7, "tie the size limits to D7": D7 has one byte budget, the bytes returned into the child, with the ceiling `sv_orchestrate_max_output_bytes`. It has no row for the size of a request. Check 3 uses that ceiling for the request and that counter for the result, as the council seat that asked for the addition wrote it (egm-implementation-readiness). A separate limit for the request would need a new row in D7 and a change to check 3.
- F7, "the roster, write-scope and stream limits apply to \_\_dispatch\_\_ too": check 6 is the sentence the council seat asked for (egm-design). It also names explicit `deny` and the check before preview. Both were already in check 1 of the supplement the owner confirmed.
- F1 is not covered by either answer. ADR 0006 still lists it as open (`docs/adr/0006-host-policy-sandbox-stub.md:262`), and S2 still waits for it.

What the answers do not do:

- They do not accept this record. It stays Proposed, gate item 1 is unchanged, and only the test-only S0 is authorized.
- They release no slice. The form said: "No answer here turns overrides on or releases code." The other gates of S2 stand: owner acceptance, S1 merged, F1 closed and recorded in ADR 0006, and the R7-Q1 ruling.
- Question 9 of the same form is about ADR 0053. Its answer equals its preselection, so nothing is approved by it.
- They do not touch F3, F4, R7-Q1 or R7-Q4. The form did not ask about them, and they keep their provisional agent decisions.

## Changed since the read of 2026-12-29

Drafter's list, for the reviewer of the stepped read. The base is the text that his step 1 read. Every change after it is here; the line numbers are those of this file as it stands with this list at its end. All of it is PROVISIONAL drafter text and not re-read. "Hooks" marks the changes that follow from the owner's decision of 2026-12-29 on blocking hooks (ADR 0006, amendment of that day); the decision is his, the wording here is the drafter's.

| Lines | Section | Change |
|---|---|---|
| 173, 181, 190 | Implementation gate | hooks: which sentences on nested calls no longer hold |
| 208 | First slice | note: the three tools do declare a fetch in production |
| 215 | First slice, S3 | hooks: S3 refuses the run until question 1 is answered |
| 226 | First slice, conditions of 2026-12-29 | S3 also waits for the early build id |
| 306 | Tests of the second read | the sentence before the table |
| 311-315 | Tests of the second read | five new (s) tests: other build, early build id, decoders, blocking hooks (hooks, 314), order of retirement |
| 324 | Tests of the second read, precision | hooks: what the test without hooks covers now |
| 344-367 | Tests of the second read | the 26 countermodels: 21 taken over, 5 covered elsewhere |
| 381, 383-385 | For the owner, question 1 | hooks: reworded, still open; option (b) is now `authorize_call` and is the recommendation |
| 548 | G2 | what `read`, `grep` and `glob` declare: the wrong citation, and the two made more exact |
| 558 | G2, option (B) | citation `kernel.rs:1501-1510` |
| 567 | G2, the handoff, item 4 | the check of rule `build` |
| 576 | G2, the handoff, item 6 | order of retirement and dispatch |
| 578 | G2, the handoff | citation of `ParentBinding` |
| 579-580 | G2, a fetch with no query | which calls would run; what the interim rule refuses in production |
| 592, 596 | G4 | hooks: the heading and the bullet on hooks |
| 615 | How a nested call differs | hooks: the row on `PreToolUse` |
| 650 | G5, identity and decoding | hooks: where `authorize_call` runs if the answer is (b) |
| 651 | G5, identity and decoding | the second decoding in the environment |
| 666 | G5, what holding the `Arc<Registry>` fixes | corrected: no rule of `AGENTS.md` ties a revision to code |
| 667-672 | G5 | "Same build, same decoder": the rules `build` and `decoder`, their limits, and what must change before S3 |
| 854 | Second read, status table | F1, what remains |
| 871-876 | Second read | the stepped read and what was done with it |
| 905 | The ADR 0006 amendment, part 2 | hooks: note before the drafted text, which is unchanged |
| 937 | Proposed text for F1 (ADR 0006) | the sentence on the build |
| from 979 | this section | new |
