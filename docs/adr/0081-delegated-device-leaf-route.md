# 0081. How the delegated execution backend reaches a mounted device leaf

Status: accepted with conditions on 2026-12-16: option B (the route), as the owner chose it on 2026-12-03 (in conversation). The S3 live run passed on 2026-12-09 and again on 2026-12-10; open items are in Amendment (2026-12-16). Owner said to proceed on 2026-12-03, in conversation; provisional answers 2 and 3 are replaced by the owner answers of 2026-12-07 (see "Owner answers (2026-12-07)": the grant is folded into ADR 0076, remote envd support is wanted now, the S3 live run is authorised). S0, S1, S1b and S2 merged (#770, #772, #773, #779). S3 pre-work merged (#854, `fc0fcd6c91`, 2026-12-04): `exec_buildbuddy/start` prompts, `InvokeDevice` no longer blocks its connection, and the frame is run for all four driver operations in the embedded Environment. (Superseded 2026-12-16: the S3 live run passed on 2026-12-09 and again on 2026-12-10; see the S3 sections below.)
Date: 2026-11-28
Area: extensions, env protocol, remote execution

Read against `omp2` at `31cc30fa9f`. Number 0081 is the next free number on that commit and may be renumbered.

**Review status.** Draft. One agent read the code paths named below and wrote this. What was run is `crates/e2e/tests/p9_delegated_route.rs` on macOS (PRs #772 and #773), including the findings under "What S1 found"; everything else is read. No machine review, no owner review. It changes no existing ADR. Statements marked *read* come from reading the code, not from running it.

## Context

`DelegatedBackend::call_device` (`crates/driver/src/delegated_backend.rs:116-139`) opens `InvokeTool { name: "exec/<op>", rev: "buildbuddy.1" }` for each of `exec_buildbuddy/describe`, `exec_buildbuddy/start`, `exec_buildbuddy/poll` and `exec_buildbuddy/get_log`. The server resolves an `InvokeTool` name against `Registry::live_identity`. The BuildBuddy extension's leaves are device leaves: `mount_many` puts them in the dynamic device catalog when the extension activates, and they are not tool identities. `crates/e2e/tests/p9_delegated_route.rs` installs the real `extensions/buildbuddy` package, admits it through the production driver and pins that all four calls answer `NotFound ... not registered`. This is the first P1 of the review of PR #720 (see [`STATUS.md`](STATUS.md) and [`TASKS.md`](TASKS.md)). The reviewer's remedy was: "Dispatch through an admitted, claimant-bound device route; prove it reaches the mounted handler before testing the network."

The client protocol has no frame that invokes a mounted leaf. `ClientFrame.body` (`crates/proto/proto/omp/env/v1/env.proto:2178-2224`) runs from `InvokeTool` (3) to `ReflectionAnswer` (44) and has no device call. `EnvClient::invoke` (`crates/env/src/client.rs:2202`) sends `InvokeTool` with a grant on the wire.

Three server-side paths already dispatch a mounted leaf (*read*):

1. **CONTROL, from an extension.** `DeviceControlFactory::invoke` (`crates/envd/src/tools/registry.rs:603`) needs an active invocation, finds the one mounted leaf by path, runs `admission.admit(context, entry, args)` (`:631`) and dispatches the `omp.devices.call` callback to the owning extension.
2. **Host-issued, from inside envd.** `call_mounted` (`:661`) and `call_mounted_ci` (`:719`) find the leaf the same way and dispatch the same callback with `dispatch_host`. They have **no admission step** and no nested CONTROL parent. Composition binds the CI one at `crates/envd/src/server/control_factories.rs:941-942` (`client.bind(device_factory.ci_invoker())`). Their callers are envd-resident `forge` and `ci` roster tools, not a client.
3. **The shell `dyn` builtin.** `crates/envd/src/devices_host.rs:480-560` judges the leaf's effects, calls `DynamicAdmission::admit(.., DynamicInvocationSource::ShellDyn, approvals, ..)`, then runs a native leaf with `registry.invoke_device` or a worker leaf with `invoker.invoke(DeviceInvokeRequest { path, name, rev, owner: claimant, site, worker, .. })` (`:545-560`, five-minute deadline). **It did not reach a dynamic worker leaf until PR #773**: `WorkerDeviceInvoker` opened the worker call by the parent's name and revision and dropped the `path` (see "What S1 found"). After #773 `dyn exec_buildbuddy/describe` runs the real handler (run, not read).

`exec_buildbuddy/start` starts remote execution that the operator pays for with a key the host places at egress (ADR 0075). Reaching it is an authorization point, not a lookup. The profile is embedded Environment only today.

**Activation.** `exec_buildbuddy@buildbuddy.1` is `trigger = "lazy"` and `mount_exec_leaves` is a hook on `extension_activate`. S1 first read the empty catalog as "nothing activates the extension". That was wrong: the host was started and then quarantined by four faults, and the hook ran at Environment open once they were fixed (see "What S1 found").

## Requirements any option must meet

- **R1.** The call reaches the mounted handler, proved by a test that runs it, not by reading.
- **R2.** It is claimant-bound: the path resolves to exactly one mounted leaf, and the owner is an extension the operator admitted. The client supplies no extension id that the server trusts.
- **R3.** It passes the same effects judgment and approval as the shell `dyn` path (`DynamicAdmission`), not the unadmitted host-issued path (2 above).
- **R4.** It does not widen what every `InvokeTool` caller can reach, and it does not put leaves in the model's tool roster.
- **R5.** No secret travels in the arguments. ADR 0075 S4 already meets this.
- **R6.** It works for the embedded Environment now and does not rule out a remote envd.
- **R7.** A call to a mounted worker leaf reaches that leaf's handler, which needs the leaf's `path` to arrive at the extension. The shell path did not deliver it; #773 does.

## Options

### A. `InvokeTool` also resolves mounted leaves

The server tries `live_identity`, then the device catalog.

- R1 yes once built. R2 needs a new check. R3 is open: `InvokeTool` runs the tool gate, which is not `DynamicAdmission` (*read* from the two call sites, not traced end to end).
- R4 is weak. Tool names and device paths share one namespace, every `InvokeTool` caller can reach every mounted leaf, and `ToolRestrictions` (`sv_tools` allowlist, `env.proto:165-183`) is written for tool names.
- Cost: smallest diff, blurriest meaning of an existing frame.

### B. A new frame `InvokeDevice`

`ClientFrame` gains `InvokeDevice { invocation_id, path, rev, deadline_ms, args }` (a new field number after 44). The server resolves the path to one mounted leaf, requires its claimant to be an admitted extension, runs `DynamicAdmission` with a new `DynamicInvocationSource` value for a client caller, then dispatches the leaf. The `DeviceInvokeRequest` path `dyn` uses carries the leaf path to a worker since S1b (#773), so B does not wait on dispatch (R7). `EnvClient` gains `invoke_device`, and the driver calls it.

- R1 to R4 hold by construction. R5 unchanged. R6 yes: it is a wire frame, so a remote envd gets it too. It also lets the `forge` and `ci` bridges move off the unadmitted host-issued path later (not proposed here).
- Cost: a proto field (additive, not breaking), a server handler, one client method, a decision on which grant allows it, and a driver change. The handler can share its dispatch with the `dyn` path once that path works.

### C. Through a session shell, no protocol change

The driver opens a session and runs `dyn exec_buildbuddy/start '<json>'` with `ExecRequest`.

- R1 to R4 would hold if the shell could run a worker leaf; today it resolves, judges and admits, then cannot dispatch (R7). R6 yes.
- Cost: a structured, paid, polled operation becomes shell round trips. It needs a session cwd, JSON passed through shell quoting, stdout parsed back, and one exec per poll. Approval prompts from `ShellDyn` surface in a run the operator does not watch. The `dyn` worker deadline is fixed at five minutes in `devices_host.rs`.

### Not carried: a native bridge tool

An envd-resident tool for exec that calls `call_mounted` would be a live identity, so `InvokeTool` would find it with no protocol change. It reuses path 2, so R3 would have to be rebuilt inside the tool, and it sits in the roster machinery unless hidden. It is B's cost without B's clarity.

## What S1 found

S1 set out to answer an activation question and found it was the wrong question. Everything here was run on macOS against the real `extensions/buildbuddy` package admitted through the production driver (`crates/e2e/tests/p9_delegated_route.rs`, PR #772), except where marked *read*.

**The leaves were never mounted because the extension host was quarantined**, not because nothing activated it. Four faults stacked, each hiding the next; #772 fixes them:

1. A dynamic device parent was published as a tool with no availability row, so the sealed registry drifted from the manifest and the host was contained at FREEZE.
2. `seal_hooks` looked the manifest's hook row up with the phase upper-cased, while the registry and all four first-party manifests spell it lower-case, so any manifest with a hook row failed. This answers the open question in ADR 0076 (line 155) about which check failed.
3. The `extension_activate` handler took one parameter where the host passes an event and a context.
4. The host answered a mount with a catalog row the SDK rejects: a trust tier where a device tier belongs, and no provenance generation.

After the fixes the five leaves mount when the Environment opens, with no client action, and `dyn exec/<leaf> --help` resolves each one. `ci` and `forge` had the same one-parameter handler; #775 fixes it.

**The next gap was dispatch, and #773 closes it.** `dyn exec_buildbuddy/describe` resolved the leaf and was then refused: `'exec' is a dynamic device parent; call one of its mounted leaves` (run). `DevicesHost` builds a `DeviceInvokeRequest` that carries the leaf `path`, but `WorkerDeviceInvoker::invoke` opened the call with `ExtHostToolCall { invocation_id, name, rev, deadline }`, which had no path, so the call landed on the parent's tool handler. #773 adds an optional `path` to `ExtHostToolCall`, set for dynamic leaves and sent as the `omp.devices.call` `path`. It needed no proto or wire change, so whether the extension-host protocol is versioned did not matter. A second fault sat behind it: the extension's five leaf bodies took one `args` mapping where the host calls a device body with keywords, which raised a `TypeError` on the first real call. After both fixes `dyn exec_buildbuddy/describe` answers `"backend": "buildbuddy"` from the real handler (run, macOS).

What that changes:

- Path 3 in "Context", the shell `dyn` builtin, now dispatches a dynamic worker leaf. B can share that dispatch. C is unblocked: a session shell can reach `exec/*` with no protocol change, at the costs listed under C.
- Only `describe` was run: it answers from static data. `start`, `poll`, `get_log` and `cancel` call BuildBuddy over the network and were not run.
- `ci` and `forge` could not be loaded at all, and PR #775 fixes it (run): each declared a dynamic parent named after its root, a worker tool, and production registry assembly rejected it because the native `ci` and `forge` roster tools hold the name, so the whole Environment refused to open. The parents are now `ci_host` and `forge_host`, with the adapters' device paths following, and the same two faults as BuildBuddy (hook parameter, `args` mapping bodies) plus an empty parent family are fixed. Every leaf of both was called with no arguments and reached its handler.
- The activation requirement drafted earlier is dropped.

## Decision (recommendation, not decided)

Recommend **B for the route**. The faults every option shared (the extension not loading, then leaf dispatch) are fixed in #772 and #773, which stack on #770. Cut so each step is provable:

- **S0, hygiene, independent of the choice** (PR #770). Delete the manifest-stripping code and its stale comment in `p9_delegated_route.rs`, and correct the two documents that still name `[requires]` as a blocker (see "The `[requires]` table" below).
- **S1, the extension loads and mounts its leaves** (PR #772, done). Four faults fixed, with a test that resolves all five leaves and a test that pins the dispatch gap.
- **S1b, dispatch carries the leaf path** (PR #773, done). The S1 pin is turned around: `dyn exec_buildbuddy/describe` answers from the real handler. No wire change was needed.
- **S2, the route** (done). The frame, the handler, `EnvClient::invoke_device`, and the driver switch. The handler shares one dispatch function with `dyn` (`DynHost::call_from`), so judgment and admission are the same code, recorded as `DynamicInvocationSource::ClientDevice`. The server checks, in order: a non-empty `invocation_id`, the scope's `devices_denied`, the root against the fixed list (`exec` only), a mounted leaf, JSON arguments. A root off the list is refused whether or not the leaf exists. A leaf that returns media or several parts is refused with `Unsupported`, because `DeviceResult` carries one JSON value. `partition.rs` routes the frame to the environment, as `Exec`. `SCHEMA_REV` is 31. The `InvokeTool` NotFound test stays, as it should: a top-level tool call of a leaf is still not found.
- **S3, a live run** with a stored `buildbuddy` account, which is the owner's call (a key and money). **Done 2026-12-09, with caveats**: one passing BuildBuddy job through the production route; see "S3 live run result (2026-12-09)".

If the owner declines protocol growth, **C** needs no wire change and can ship sooner, at the cost above, and is now unblocked. **A** is not recommended: it spends R4 to save a proto field.

## The `[requires]` table

The `[requires] python = ">=3.14"` table that native admission rejected (`invalid type: map, expected a sequence`) is **already removed** from all 17 first-party manifests by `a9578811a7` (PR #754 per `STATUS.md`); 14 of them now parse and the other three are listed below. `extensions/buildbuddy/omp.toml` has no `[requires]` table, and `crates/ext/tests/first_party_manifests.rs` covers the shipped manifests. What is left in this work:

- `p9_delegated_route.rs:75-93` still strips a table that is no longer there, so its assertion `!adjusted.contains("[requires]")` is vacuous. S0 removes it.
- `STATUS.md` (the ADR 0075 row) and `TASKS.md` still name `[requires]` as a blocker. S0 corrects them.
- `green-loop`, `pr-review` and `welcome-chrome` still do not parse: their settings default to a table or list and `SettingType` has no object or array kind. BuildBuddy does not need them, so they stay out of this work. The owner may want a separate card.

## Consequences

- If B is accepted, the env protocol gains one additive frame and a handler that must be kept in step with the `dyn` path. Sharing the dispatch function in S1 is what keeps them in step.
- With S2 the delegated backend calls the leaf through `InvokeDevice`. A live BuildBuddy run is still not done: it needs a stored `buildbuddy` account, which is S3. S2 proves the embedded Environment only; the frame is wire-level, but no test runs it against a remote envd.
- Whichever option is chosen, the exec parent declares one fetch with credentials for every leaf (`devices.py:51`), which passes the tier ceiling under `write`. `exec_buildbuddy/start` is now pinned to prompt in every mode (`PINNED_LEAVES`, S3 pre-work); the other leaves keep the mode's answer. The wider DATA-effects question is ADR 0076 and is not decided here.

## Provisional answers (agent, under delegated autonomy; the owner may overturn)

The owner asked for the open questions to be answered by a structured review instead of being asked again. This is the Six Thinking Hats pass, kept short. It is a recommendation made so work can start; it is not an owner decision, and S1 is built so it stays useful if the answer changes.

- **White (facts).** No client frame invokes a leaf. `InvocationGrant` (`crates/env/src/client.rs:351`) holds one flag, `pty_denied`, and its documentation says restrictions only narrow authority, so no client capability grant exists to hand out. The host-issued bridge has no admission step; the `dyn` path has judgment and admission. Adding a proto field is additive.
- **Red (feel).** A leaks: every `InvokeTool` caller would reach every leaf. C is brittle for a polled, paid operation that can run for 30 minutes.
- **Black (risks).** B grows the protocol and can drift from the `dyn` path; the shared dispatch function in S1 is the mitigation. B was useless while a mounted worker leaf could not be dispatched with its path; S1 showed that was the case, and #773 fixes it (activation turned out to be fine). C surfaces approval prompts in an unattended run and keeps the fixed five-minute `dyn` deadline.
- **Yellow (benefits).** B puts one admission point on the wire, serves any delegated backend and a remote envd, and is what the review asked for. C ships fastest with no protocol change.
- **Green (options).** Do not invent a new grant kind. Follow the existing pattern: add a narrowing flag, and add a server-side fail-closed list of client-invocable device roots that starts as `exec` only and grows by amending this ADR.
- **Blue (process).** Cut so each slice is provable and reversible. S1 loads the extension and S1b fixes dispatch before any route is built.

Answers: (1) **B**. (2) No new grant kind. A narrowing `InvocationGrant::deny_devices()` for restricted sessions, plus the server-side root list (`exec` only), fail-closed. (3) The frame is wire-level, so a remote envd is not ruled out; S2 proves the embedded Environment only, as the profile is today. (4) Yes, a separate card.

## Second review: fresh-context reviewers (Elephant-Goldfish Model)

The pass above was one viewpoint set, run by the same agent that drafted the ADR. Three reviewers with no conversation then read this ADR with the section above removed, against the source at `dfd2b0fda0`: a design critic, a zoom-out reviewer and an implementation-readiness reviewer (personas and standards from `google/elephant-goldfish-model`, Apache-2.0). Reports are not kept in the repository; the claims below were each checked against the source before they were written here.

**Same conclusion.** Option B. The first slice covers the embedded Environment only. The `ci` and `forge` loading fix needs no card: it is #775.

**Different from the first pass, settled by reading the source.**
- **Authority.** The first pass answered "a narrowing `InvocationGrant::deny_devices()` plus a fixed root list". All three reviewers say the flag is not authority: the client mints its grant and it only narrows (`crates/env/src/client.rs:345-353`), so an absent grant is unrestricted, and owner and in-process connections already hold `Grants::all()` (`crates/envd/src/server/identity.rs:44,54`). The gate that decides is server-side: the root list and `DynamicAdmission`. The flag stays as a way to restrict a session, and S2 keeps it, but it is not what makes the frame safe.
- **The ci/forge card.** The first pass answered "yes, a separate card" to a question that #775 had already settled. The card that is still worth opening is different: `call_mounted` and `call_mounted_ci` (`registry.rs:661,719`) reach leaves with no admission.

**Found by the second pass only.**
- **A paid call is allowed by default.** The `exec` parent declares one effect for every leaf, a fetch with credentials (`extensions/buildbuddy/src/omp_buildbuddy/devices.py:51`). That is the `Fetch` tier, and `ApprovalMode::Write` allows every tier up to `Write` (`crates/contract/src/posture.rs:479`), so the tier check alone lets `exec_buildbuddy/start` through in that mode. Verified by `under_always_ask_the_named_fetch_asks_before_it_runs`: under `always-ask` the named-host check asks, and under `write` nothing asks, because admission allows the call before it builds the named-host requirements. Requirement R3 ("an authorization point") holds for `start` now: `PINNED_LEAVES` prompts it in every mode unless an operator policy names the leaf or its root (`exec_start_asks_before_it_runs_under_write`). The live run still needs the driver to answer that prompt inside its 30-second deadline (UNVERIFIED).
- **The frame's `rev` is ignored.** The dyn path takes the revision from the resolved target (`devices_host.rs:551`). The client's field changes nothing.
- **Order of refusals.** A leaf routed to the remote environment is refused after admission has already run (`devices_host.rs`, the `ToolRoute::Remote` arm), so the prompt comes first and the refusal second.
- **The proof covers `describe` only.** The driver calls `start`, `poll`, `get_log` and `cancel`; all four are now run through the frame in the embedded Environment (`crates/envd/src/server/tests/client_device.rs`). The live BuildBuddy call is still S3.
- **Stale text** in this ADR (corrected in the sections above): that `ci` and `forge` are "not covered", that the dispatch fix is still to come, and that the exec leaves "still need DATA effects declared" (they declare a fetch).

None of this overturns B. It changes what S2 may claim and what S3 must do first. The Owner questions below still stand.

## Owner questions (confirm or overturn the provisional answers above)

Owner answer record: owner said to proceed on 2026-12-03, in conversation; provisional answers 2 and 3 stand.

1. Which option: B (recommended), C, or A?
2. If B: which grant allows `InvokeDevice`, and should it be limited to named paths such as `exec/*`?
3. Does a remote envd need this route now, or only the embedded Environment?
4. Are `green-loop`, `pr-review` and `welcome-chrome` a separate card?

## Owner answers (2026-12-07)

The owner answered the three open questions on 2026-12-07, in conversation. The agent relays them here; they are not quoted. They replace provisional answers 2 and 3 above. The build plan for them is kept outside the repository (`/tmp/adr0081-build-plan.md`, 2026-12-07).

- **Question 2, the grant.** Folded into ADR 0076's scoped capabilities. The authority that allows a client to send `InvokeDevice` becomes a scope under 0076, not a flag of its own. Until a 0076 slice replaces them, the narrowing flag `InvocationGrant::deny_devices` and the fixed root list `CLIENT_DEVICE_ROOTS` (`crates/envd/src/server/dispatch.rs:117-119`) stay. ADR 0076 has no code for S1 to S5 (its Status in omp: "Not started"), so this answer adds no code today and makes the grant depend on 0076 S1 and S2.
- **Question 3, remote envd.** The frame must work against a remote envd now, not later. Read, not run: the code has no network or SSH Environment; "remote" means the attached composition, a daemon behind a partition router (`docs/research/adr-0075-s0-remote-env-placement-transports.md:21-25`), and that router sends `InvokeDevice` to the daemon (`crates/env/src/partition.rs:773`) while Python extensions run on the local host. A remote Environment also has no credential authority and refuses placement (ADR 0075 D8). Both are open work.
- **S3, the live run.** Authorised, with the stored key. It runs once, together with every other pending live proof (ADRs 0075, 0040 and 0047). On 2026-12-07 the credential store at `~/.local/share/omp/credentials.db` held no `buildbuddy` account (metadata only was read) and `ext/grants.toml` held no credential grant, so the run is not yet possible. No spend cap was given.
- **Question 4** (a separate card for `green-loop`, `pr-review`, `welcome-chrome`) is unchanged.

## Reviewer-delegated decision (2026-12-07): delegated resume is unsupported

Decision by delegation, not by the owner. Two fresh reviewer models (`slow` and `default`) answered the plan's question 5 the same way in `/tmp/adr0081-plan-review.json`: mark `DelegatedBackend` `ResumeSupport::Unsupported` now, and do not compose it in `omp jobs attach`. This is build-plan item B5 (`/tmp/adr0081-build-plan.md`). The owner can overturn it.

Before this change, `DelegatedBackend` took the backend id `remote`, the same id as the REAPI backend, and declared `ResumeSupport::Reattach`. `omp jobs attach` always opens a `ReapiBackend`, and `ResumeConnection::open` checked only the id. A delegated handle therefore passed the name check and resumed through the wrong backend.

What changed:

- `DelegatedBackend` declares `ResumeSupport::Unsupported` (`delegated_capabilities()`).
- A delegated backend's handles carry the backend id `remote-delegated` (`DELEGATED_BACKEND_NAME`), not `remote`. A stored REAPI handle still names `remote` and still resumes unchanged.
- `ResumeConnection::open` refuses a `remote-delegated` handle with `RemoteError::DelegatedHandle`. The check runs after the acceptance gate and before any credential resolves or any Environment starts.

Not done: attach does not compose the delegated backend, so a delegated execution cannot be resumed by attach. Detach still returns a handle, and attach refuses it with the typed error.

Tests: `delegated_backend::tests::delegated_backend_declares_no_resume` and `exec_composer::tests::resume_refuses_a_delegated_handle_with_a_typed_error`.

## S3 live run result (2026-12-09)

Run by `just remote-live-delegated` on a BuildBuddy Linux runner, from `feat/adr0081-s3-live` (harness `515a4808b9`, bubblewrap install `4ed8e7f8c6`). The test is `crates/e2e/tests/p9_delegated_live.rs`, `#[ignore]`d and gated by `LIVE_DELEGATED_TESTS=1`.

- **Result: PASS** (`Summary: 1 test run: 1 passed`). Runner invocation `1bf8262a-3cd7-407c-9d08-1814b85d1eac`, log <https://app.buildbuddy.io/invocation/1bf8262a-3cd7-407c-9d08-1814b85d1eac>.
- **BuildBuddy job:** <https://app.buildbuddy.io/invocation/efe3450a-c2d2-4435-8e7a-351f6cc7f0fb>, command `echo omp-adr0081-s3-live-ok`, `COMPLETE`, `success: true`, exit 0 (read with `GetInvocation`, then `GetLog`).
- **Path exercised:** `exec_buildbuddy/describe`; `DelegatedBackend::start` (`exec_buildbuddy/start` asked for approval, approved once by the test's relay); reattach; poll and get_log through `InvokeDevice`. The key was absent from the run log and the placement audit (3 rows, `credential_placed`).
- **Credential:** the grant was written by the shipped `omp ext grant` path. The key was NOT a stored `buildbuddy` account: the test binds `BUILDBUDDY_API_KEY` into a host-side stand-in for the credential store. No account was created in `credentials.db`.
- **Defect, fixed in code (not yet live-proven):** the extension's `get_log` read a `chunks` field, but BuildBuddy's `GetLog` returns `log.contents` and `nextPageToken`, so the proof's log was empty (`LIVE log (0 bytes)`). The job itself succeeded. Fixed in `76ff4a0ea3` and covered by offline tests that replay the real reply. The live proof has not been re-run: the owner authorised one S3 run, so a re-run needs a fresh authorisation and spend cap.
- **Not run:** `exec_buildbuddy/cancel` (the extension returns unsupported), the other pending live proofs (ADRs 0075, 0040, 0047), the stored-account path, and a live re-run after the `get_log` fix.
- **Spend:** two runner invocations (the first failed before any BuildBuddy job, on a missing `bwrap`); one `echo` job of about 61 ms. The API gives no dollar figure, so the cost is UNVERIFIED. Runner time was about 3 and 3.5 minutes.

## Re-run 2026-12-10 (after the `get_log` fix)

Run by `just remote-live-delegated` from `feat/adr0081-s3-complete`: commit `0866bb5525` (the echo assertion and the cancel probe) with the `remote-live-reapi-tests` flag fix `7449eb1c8a` on top.

- **Result: PASS** (`Summary: 1 test run: 1 passed`). Runner invocation `256c3ceb-9221-49ad-85ee-c0eea1559239`; BuildBuddy job <https://app.buildbuddy.io/invocation/47e5b24c-966c-44ee-80bf-8f7a5ecb6525>, `echo omp-adr0081-s3-live-ok`, `COMPLETE`, exit 0.
- **Now proven live:** the job's stdout reaches the run log (the test asserts the echo line; `get_log` reads `log.contents`), and `exec_buildbuddy/cancel` reaches the extension, which replies `unsupported`; the driver maps that to `CancelOutcome::Unsupported`. A successful cancel is still not proven, because the BuildBuddy REST API has no cancel endpoint.
- **Still not run:** the stored `buildbuddy` account path (ADR 0075); a successful live cancel.
- **Spend:** not reported by the run. Runner time about 87 s on the runner's own timer (about 100 s wall). Cost not reported.
- **Offline checks on the same commit:** `omp-driver` `remote-plain-test`: `938 tests run: 938 passed, 0 skipped`. `remote-p9-linux-gates` (installs Bubblewrap): 13 of 13 fail with the Bubblewrap path pointing nowhere, then 13 of 13 pass with it (`Summary [76.035s] 13 tests run: 13 passed`), invocation `786004a6-c000-4257-8fe1-01a42835ee80`.

This ADR stays Proposed. It is not accepted by this re-run.

## Owner decision (2026-12-10): per-family device roots

Owner decision, option 1, relayed by the controller agent on 2026-12-10 (in conversation, not quoted). It is the decision the route now follows.

- **A root per delegate.** Each delegate mounts its leaves under its own root, `exec_<family>`, as `ci_host` and `forge_host` already do. `omp.buildbuddy` mounts `exec_buildbuddy/<leaf>`. `omp.e2b` mounts `exec_e2b/<leaf>`.
- **Manifest and parent.** The parent is the tool `exec_<family>@<family>.<rev>` (`extensions/*/omp.toml`), and the Python parent is named `exec_<family>` (`omp.devices.parent`). `DelegateParent::declared_by` keeps a parent only when its name is `exec_<its family>`. A parent with no family, and a parent under any other name (including the retired `exec`), is not a delegate.
- **Leaf path.** `DelegateParent::leaf_path(leaf)` builds `exec_<family>/<leaf>`. `DelegatedBackend::call_device` builds the same path from the selected parent's root. The leaf names themselves are unchanged.
- **Client allow-list.** The `InvokeDevice` root rule (S2) is now "a root named `exec_<family>` with a non-empty family" (`crates/envd/src/device_root.rs`). The retired root `exec` is refused before its path is looked up, and so is any other root, such as `ci_host`.
- **Admission pin.** `start` under a delegate root is pinned to a prompt in every mode, as `exec/start` was (R3). The pin is a rule over delegate roots, not a list of names.
- **Unchanged.** `ci_host` and `forge_host`. The live BuildBuddy leaf behaviour: the `exec_buildbuddy/cancel` reply and the echo line are asserted by the same tests, and only the root name moved.

**Why.** Both first-party delegates declared the tool name `exec`. Production assembly refuses a second tool of one name (`duplicate production tool name: exec`), so the Environment did not open with both loaded. The routing gate `p9_exec_profile_routing` (PR #965) failed for that reason at `c786db9cb9`.

**Reading the older sections.** Where this record says `exec/<leaf>` or `exec@buildbuddy.1`, read the root as `exec_buildbuddy`. That covers the Activation and Decision text and the 2026-12-09 and 2026-12-10 live-run records. Those runs used the retired root `exec`, and their records stay as they were observed.

This record stays Proposed. The verification of this change is in PR #965 and is not claimed here.

## Amendment (2026-12-16): accepted with conditions

- **Accepted:** option B (`InvokeDevice`) as the route. The owner chose it on 2026-12-03 (in conversation; the date in this file). `STATUS.md` dates the choice 2026-11-29, a date this file does not show.
- **Recorded answers now in force:** owner answers of 2026-12-07 (the grant is folded into ADR 0076; remote envd support is wanted now; the S3 live run is authorized). Per-family device roots (2026-12-10, option 1): `crates/envd/src/device_root.rs:11,13` (prefix `exec_`). The retired shared root `exec` is refused: `crates/e2e/tests/p9_exec_profile_routing.rs:308` asserts the refusal "the device root is not invocable by a client".
- **Stale claims corrected:** the header "Review status: Draft ... no owner review" and the "Decision (recommendation, not decided)" heading describe 2026-11-28. The claim that the live run is not done is superseded: the S3 live run passed on 2026-12-09 and again on 2026-12-10 after the `get_log` fix.
- **Still open, not decided here:**
  - the ADR 0076 grant (capability name, scope; 0076 S2 not started);
  - remote envd support, which the owner wants now: S2 is proven only for the embedded Environment;
  - live cancel: `exec_buildbuddy/cancel` returns unsupported, and BuildBuddy's REST API has no cancel endpoint;
  - question 4 (`green-loop`, `pr-review`, `welcome-chrome` as a separate card): unchanged.
- **Owner-only (STOP):** a spend cap for any further live run; a stored `buildbuddy` account key (a credential); the credential authority on a remote Environment (ADR 0075 D8, ADR 0047 C1).

## References

ADR 0040 (remote build and test execution, Part F); ADR 0075 (credential host placement, S4); ADR 0076 (permission middle level); review of PR #720; `crates/e2e/tests/p9_delegated_route.rs`.

**S3 live re-run after the get_log fix (2026-12-09).** `just remote-live-delegated` passed on BuildBuddy: runner invocation `054278b6-5102-4847-ba41-fbb39b2cfaf6`, live invocation `1ccd19d8-fd52-42d7-aafd-821d11249972`. The test `p9_delegated_live` passed (1 passed, 0 failed) and the log contains `omp-adr0081-s3-live-ok`. Dollar spend is not reported by the BuildBuddy API.
