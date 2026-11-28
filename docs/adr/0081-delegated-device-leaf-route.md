# 0081. How the delegated execution backend reaches a mounted device leaf

Status: proposed (draft; three options compared, a recommendation is made, nothing is decided; not owner-reviewed)
Date: 2026-11-28
Area: extensions, env protocol, remote execution

Read against `omp2` at `31cc30fa9f`. Number 0081 is the next free number on that commit and may be renumbered.

**Review status.** Draft. One agent read the code paths named below and wrote this. What was run is `crates/e2e/tests/p9_delegated_route.rs` on macOS, including the activation test added with S1; everything else is read. No machine review, no owner review. It changes no existing ADR. Statements marked *read* come from reading the code, not from running it.

## Context

`DelegatedBackend::call_device` (`crates/driver/src/delegated_backend.rs:116-139`) opens `InvokeTool { name: "exec/<op>", rev: "buildbuddy.1" }` for each of `exec/describe`, `exec/start`, `exec/poll` and `exec/get_log`. The server resolves an `InvokeTool` name against `Registry::live_identity`. The BuildBuddy extension's leaves are device leaves: `mount_many` puts them in the dynamic device catalog when the extension activates, and they are not tool identities. `crates/e2e/tests/p9_delegated_route.rs` installs the real `extensions/buildbuddy` package, admits it through the production driver and pins that all four calls answer `NotFound ... not registered`. This is the first P1 of the review of PR #720 (see [`STATUS.md`](STATUS.md) and [`TASKS.md`](TASKS.md)). The reviewer's remedy was: "Dispatch through an admitted, claimant-bound device route; prove it reaches the mounted handler before testing the network."

The client protocol has no frame that invokes a mounted leaf. `ClientFrame.body` (`crates/proto/proto/omp/env/v1/env.proto:2178-2224`) runs from `InvokeTool` (3) to `ReflectionAnswer` (44) and has no device call. `EnvClient::invoke` (`crates/env/src/client.rs:2202`) sends `InvokeTool` with a grant on the wire.

Three server-side paths already dispatch a mounted leaf (*read*):

1. **CONTROL, from an extension.** `DeviceControlFactory::invoke` (`crates/envd/src/tools/registry.rs:603`) needs an active invocation, finds the one mounted leaf by path, runs `admission.admit(context, entry, args)` (`:631`) and dispatches the `omp.devices.call` callback to the owning extension.
2. **Host-issued, from inside envd.** `call_mounted` (`:661`) and `call_mounted_ci` (`:719`) find the leaf the same way and dispatch the same callback with `dispatch_host`. They have **no admission step** and no nested CONTROL parent. Composition binds the CI one at `crates/envd/src/server/control_factories.rs:941-942` (`client.bind(device_factory.ci_invoker())`). Their callers are envd-resident `forge` and `ci` roster tools, not a client.
3. **The shell `dyn` builtin.** `crates/envd/src/devices_host.rs:480-560` judges the leaf's effects, calls `DynamicAdmission::admit(.., DynamicInvocationSource::ShellDyn, approvals, ..)`, then runs a native leaf with `registry.invoke_device` or a worker leaf with `invoker.invoke(DeviceInvokeRequest { path, name, rev, owner: claimant, site, worker, .. })` (`:545-560`, five-minute deadline).

`exec/start` starts remote execution that the operator pays for with a key the host places at egress (ADR 0075). Reaching it is an authorization point, not a lookup. The profile is embedded Environment only today.

**Activation.** `exec@buildbuddy.1` is `trigger = "lazy"` and `mount_exec_leaves` is a hook on `extension_activate`. The first slice answered, by test, what activates the extension when a client asks for a leaf: nothing does (see "What S1 found"). That is a requirement (R7) and a slice of its own (S1b), not a detail.

## Requirements any option must meet

- **R1.** The call reaches the mounted handler, proved by a test that runs it, not by reading.
- **R2.** It is claimant-bound: the path resolves to exactly one mounted leaf, and the owner is an extension the operator admitted. The client supplies no extension id that the server trusts.
- **R3.** It passes the same effects judgment and approval as the shell `dyn` path (`DynamicAdmission`), not the unadmitted host-issued path (2 above).
- **R4.** It does not widen what every `InvokeTool` caller can reach, and it does not put leaves in the model's tool roster.
- **R5.** No secret travels in the arguments. ADR 0075 S4 already meets this.
- **R6.** It works for the embedded Environment now and does not rule out a remote envd.
- **R7.** A call to a leaf whose extension is not yet running first-reaches that extension, by a path the client does not control (S1 found that nothing does today).

## Options

### A. `InvokeTool` also resolves mounted leaves

The server tries `live_identity`, then the device catalog.

- R1 yes once built. R2 needs a new check. R3 is open: `InvokeTool` runs the tool gate, which is not `DynamicAdmission` (*read* from the two call sites, not traced end to end).
- R4 is weak. Tool names and device paths share one namespace, every `InvokeTool` caller can reach every mounted leaf, and `ToolRestrictions` (`sv_tools` allowlist, `env.proto:165-183`) is written for tool names.
- Cost: smallest diff, blurriest meaning of an existing frame.

### B. A new frame `InvokeDevice`

`ClientFrame` gains `InvokeDevice { invocation_id, path, rev, deadline_ms, args }` (a new field number after 44). The server resolves the path to one mounted leaf, requires its claimant to be an admitted extension, runs `DynamicAdmission` with a new `DynamicInvocationSource` value for a client caller, then dispatches through the same `DeviceInvokeRequest` path as `dyn`. `EnvClient` gains `invoke_device`, and the driver calls it.

- R1 to R4 hold by construction. R5 unchanged. R6 yes: it is a wire frame, so a remote envd gets it too. It also lets the `forge` and `ci` bridges move off the unadmitted host-issued path later (not proposed here).
- Cost: a proto field (additive, not breaking), a server handler, one client method, a decision on which grant allows it, and a driver change. The handler can share its dispatch with the `dyn` path.

### C. Through a session shell, no protocol change

The driver opens a session and runs `dyn exec/start '<json>'` with `ExecRequest`.

- R1 to R4 hold: the shell already resolves, judges and admits. R6 yes.
- Cost: a structured, paid, polled operation becomes shell round trips. It needs a session cwd, JSON passed through shell quoting, stdout parsed back, and one exec per poll. Approval prompts from `ShellDyn` surface in a run the operator does not watch. The `dyn` worker deadline is fixed at five minutes in `devices_host.rs`.

### Not carried: a native bridge tool

An envd-resident tool for exec that calls `call_mounted` would be a live identity, so `InvokeTool` would find it with no protocol change. It reuses path 2, so R3 would have to be rebuilt inside the tool, and it sits in the roster machinery unless hidden. It is B's cost without B's clarity.

## What S1 found

`crates/e2e/tests/p9_delegated_route.rs` gains `no_client_route_activates_the_lazy_exec_surface_today`, run on macOS against the real `extensions/buildbuddy` package admitted through the production driver. It passes, which pins these facts (they were observed, not read):

- `InvokeTool { name: "exec" }` is `NotFound ... not registered` under the revisions `buildbuddy.1` and `omp.buildbuddy.1`, so the declared parent is not a tool identity a client can reach. An earlier probe also tried `1` and an empty revision, with the same result.
- Over 20 seconds after the Environment started, `registry.devices()` stayed at 17 devices and never held an `exec` device, so this is not a timing race.
- `dyn exec/describe` answers `dyn: unknown MCP device ...`, and the bare `dyn` listing shows no `exec`.

So the leaves are never mounted: nothing fires `extension_activate` for this extension. `trigger = "lazy"` parses to `FirstReach` ("start the child when the declared surface is first used", `crates/envd/src/exthost/lifecycle.rs`), and the declared surface is the parent `exec`, which no client can reach. `activate_control_hosts` runs at session setup (`crates/envd/src/server/session.rs:427`, `:779`, `:1064`); the S1 run shows the leaves are not mounted after it. I did not trace whether the host starts and the mount hook does not fire, or the host never starts. The other trigger spellings, `before_first_prompt` and `before_ui_input`, wait for a model prompt or a UI, which a headless delegated run does not have.

This is the black hat of the provisional answers coming true: a route that dispatches to a leaf is useless while no leaf is mounted. All three options (A, B and C) need an activation step. A shell cannot find the leaf either, so C does not avoid it.

## Activation: candidates for S1b

- **Resolve the root from the declarations.** The route resolves the path's root (`exec`) to the admitted extension that declares it, from the manifest rows (static data, no Python), and first-reaches that extension before the catalog lookup. R2 still holds because the mapping comes from admission, not from the client. This is the natural fit for B. Open: where that mapping lives today. I did not find a table keyed by device root.
- **An explicit activation call.** A client frame or CONTROL operation that first-reaches a named admitted extension. Smaller, but it adds a second client-visible operation next to the route.
- **A different trigger for the mount hook.** Not recommended: the delegated backend has no prompt and no UI, so `before_first_prompt` and `before_ui_input` would not fire for it, and starting a Python host on every session just to mount leaves most sessions never call would be a cost on all of them.

S1b chooses between the first two with a red test and the reading above. It does not need the owner unless it changes the manifest format.

## Decision (recommendation, not decided)

Recommend **B for the route, after an activation step exists**. Every option shares the activation gap found in S1, so it comes first. Cut so each step is provable:

- **S0, hygiene, independent of the choice** (PR #770). Delete the manifest-stripping code and its stale comment in `p9_delegated_route.rs`, and correct the two documents that still name `[requires]` as a blocker (see "The `[requires]` table" below).
- **S1, the activation question, answered** (done; see "What S1 found"). A second test in `p9_delegated_route.rs` pins that no client route activates the lazy `exec` surface today, and that the shell finds no `exec` device either.
- **S1b, an activation step.** Decide and build how a client-initiated call first-reaches an extension whose surface is declared but not yet live. The candidates are in "Activation" below. A red test first: it calls `dyn exec/describe` and expects the real handler's answer.
- **S2, the route.** The shared dispatch function extracted from `devices_host.rs:480-560`, the frame, the handler with `DynamicAdmission`, `EnvClient::invoke_device`, and the driver switch. The S1 pin turns around.
- **S3, a live run** with a stored `buildbuddy` account, which is the owner's call (a key and money).

If the owner declines protocol growth, **C** needs no protocol change and can ship sooner, at the cost above, but it needs S1b too. **A** is not recommended: it spends R4 to save a proto field.

## The `[requires]` table

The `[requires] python = ">=3.14"` table that native admission rejected (`invalid type: map, expected a sequence`) is **already removed** from all 17 first-party manifests by `a9578811a7` (PR #754 per `STATUS.md`); 14 of them now parse and the other three are listed below. `extensions/buildbuddy/omp.toml` has no `[requires]` table, and `crates/ext/tests/first_party_manifests.rs` covers the shipped manifests. What is left in this work:

- `p9_delegated_route.rs:75-93` still strips a table that is no longer there, so its assertion `!adjusted.contains("[requires]")` is vacuous. S0 removes it.
- `STATUS.md` (the ADR 0075 row) and `TASKS.md` still name `[requires]` as a blocker. S0 corrects them.
- `green-loop`, `pr-review` and `welcome-chrome` still do not parse: their settings default to a table or list and `SettingType` has no object or array kind. BuildBuddy does not need them, so they stay out of this work. The owner may want a separate card.

## Consequences

- If B is accepted, the env protocol gains one additive frame and a handler that must be kept in step with the `dyn` path. Sharing the dispatch function in S1 is what keeps them in step.
- Until S2 lands, `p9_delegated_route` keeps pinning `NotFound`, and a live BuildBuddy run stays impossible. This is stated in `STATUS.md` and does not change.
- Whichever option is chosen, the exec leaves still need DATA effects declared to pass the gate. That is the subject of ADR 0076 and is not decided here.

## Provisional answers (agent, under delegated autonomy; the owner may overturn)

The owner asked for the open questions to be answered by a structured review instead of being asked again. This is the Six Thinking Hats pass, kept short. It is a recommendation made so work can start; it is not an owner decision, and S1 is built so it stays useful if the answer changes.

- **White (facts).** No client frame invokes a leaf. `InvocationGrant` (`crates/env/src/client.rs:351`) holds one flag, `pty_denied`, and its documentation says restrictions only narrow authority, so no client capability grant exists to hand out. The host-issued bridge has no admission step; the `dyn` path has judgment and admission. Adding a proto field is additive.
- **Red (feel).** A leaks: every `InvokeTool` caller would reach every leaf. C is brittle for a polled, paid operation that can run for 30 minutes.
- **Black (risks).** B grows the protocol and can drift from the `dyn` path; the shared dispatch function in S1 is the mitigation. B is useless if no client route can activate a lazy extension, which is unproven. C surfaces approval prompts in an unattended run and keeps the fixed five-minute `dyn` deadline.
- **Yellow (benefits).** B puts one admission point on the wire, serves any delegated backend and a remote envd, and is what the review asked for. C ships fastest with no protocol change.
- **Green (options).** Do not invent a new grant kind. Follow the existing pattern: add a narrowing flag, and add a server-side fail-closed list of client-invocable device roots that starts as `exec` only and grows by amending this ADR.
- **Blue (process).** Cut so each slice is provable and reversible. S1 is the red test, the shared dispatch function and the answer to the activation question; if activation turns out to be unreachable, stop and report before S2.

Answers: (1) **B**. (2) No new grant kind. A narrowing `InvocationGrant::deny_devices()` for restricted sessions, plus the server-side root list (`exec` only), fail-closed. (3) The frame is wire-level, so a remote envd is not ruled out; S2 proves the embedded Environment only, as the profile is today. (4) Yes, a separate card.

## Owner questions (confirm or overturn the provisional answers above)

1. Which option: B (recommended), C, or A?
2. If B: which grant allows `InvokeDevice`, and should it be limited to named paths such as `exec/*`?
3. Does a remote envd need this route now, or only the embedded Environment?
4. Are `green-loop`, `pr-review` and `welcome-chrome` a separate card?

## References

ADR 0040 (remote build and test execution, Part F); ADR 0075 (credential host placement, S4); ADR 0076 (permission middle level); review of PR #720; `crates/e2e/tests/p9_delegated_route.rs`.
