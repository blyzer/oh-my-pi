# Proposed ADR: what a failed plugin hook does

Status: proposed text, 2026-12-29. The ADR number and the ledger rows are not
assigned here.

## Decision of the owner (2026-12-29)

> Implement typed per-hook failure policies. Mandatory authorization, security
> and compliance hooks must fail closed; advisory and observability hooks may
> explicitly fail open with a structured warning. Default unclassified
> PreToolUse hooks to block, with documented migration behavior. Prevent agents
> and untrusted extensions from weakening mandatory policies.

## Context

A `PreToolUse` hook that crashed or timed out let the tool call run with a
notice. A guard with a wrong path therefore guarded nothing.

## Decision

1. The policy is Claude Code's handler field `onFailure`: `"block"` or
   `"continue"`. Another value is an error at load.
2. `PreToolUse` without the field blocks. Claude Code lets the call go ahead;
   omp differs on purpose. Other events without the field only report.
3. The approval digest of a hook that can block covers its policy, timeout and
   `async` flag. The operator's own choice (`--on-failure`) is stored in the
   grant file and wins over the plugin's.
4. An approved `PreToolUse` hook that blocks is mandatory. The grant file
   records that it must exist. When no enabled plugin declares it as approved,
   the calls its matcher covers are refused. A hook the operator never approved
   does not run and refuses nothing.
5. An unreadable grant file refuses every tool call, because the mandatory
   hooks are then unknown.
6. Lifting a mandatory hook needs a `y` at a terminal. That includes an
   approval that replaces it, or that records it as fail open or `async`. The
   grant file is in `<data>/ext`, which sandboxed commands and the file tools
   cannot write.
7. An approval from before this change still admits its hook, which then
   blocks whatever the plugin declares, but it never covers an `async` hook.
   The first launch in any mode names these hooks once (chat as a notice, other
   modes on stderr) and binds each approval to the terms it showed.
8. A cancelled turn or a session end is not a hook failure.
9. Plugin hooks still answer before extensions, but a call that is rewritten
   afterwards is put to them once more, in its final form. In that second round
   a hook can refuse the call and cannot change it.

## Consequences

- A broken guard stops work until the operator acts. The refusal names the
  commands, and none of them needs a tool.
- Updating a plugin with a mandatory hook refuses the guarded calls until the
  new hook is approved. Disabling or uninstalling the plugin does the same.
- omp has no administrator settings layer. "Mandatory" comes from the user's
  approval only.

## Limits

- An agent whose commands run without a sandbox has the user's own rights. It
  can write the grant file or drive a terminal, so point 6 does not hold there.
- Until the first launch has recorded an earlier approval, removing its hook,
  changing its command or making it `async` is not noticed as a lifted guard: the
  hook is asked for again and the calls run, as before this change.

## Amendment for ADR 0006

Text for `docs/adr/0006-host-policy-sandbox-stub.md`. Line numbers are those of
commit 297221d19f.

### Amendment: mandatory hooks judge nested tool calls (2026-12-29)

Owner decision of 2026-12-29 (form, nothing preselected), option "approved,
blocking hooks for nested calls too", in full:

> Amend ADR 0006 to require approved mandatory and blocking PreToolUse hooks for
> every applicable nested eval tool invocation. Preserve the exclusion of
> nonessential lifecycle and advisory hooks. Route direct and nested calls
> through the same deterministic authorization pipeline. Enforce fail-closed
> behavior, prevent recursive hook loops, and verify that invocation origin
> cannot weaken security policy.

1. **One decision.** `LifecycleHooks::authorize_call`
   (`crates/contract/src/hooks.rs`) decides for the model's calls and for a
   cell's calls: the caller's rules (roster, and for a nested call the explicit
   `deny`), then the hooks, then the rules again if a hook changed the call. The
   payload records the origin (`model` or `eval`).
2. **Which hooks.** For a nested call, every hook that is fail-closed: the
   approved `PreToolUse` hooks that block when they fail, and the extension
   `tool_call` subscriptions whose failure policy is `DENY`. `tool_call` is
   fail-closed and a subscription cannot lower that, so this is every extension
   `tool_call` hook outside the `OBSERVE` phase. Hooks that fail open
   (`onFailure: "continue"`, `DEFER`), `async` hooks, observers and every other
   event do not run. A mandatory `PreToolUse` hook that is missing or changed
   refuses the calls it guards, as for a direct call.
3. **Which calls.** `tool.<name>()`, `read()` of an internal URL, and `output()`.
   `agent()` and `workpool()` (create and push) are judged as calls to `task`,
   with the batch arguments of that tool (`AgentStart`,
   `crates/envd/src/eval/agent_start.rs`).
   Not judged, because they call no tool: `completion()`, `budget`,
   `concurrency`, `evalgate`, the read-only `dyn` catalog, and extension prelude
   helpers. File or process access by the Python code itself is no tool call
   either: a hook on `eval` judges that code.
4. **Fail closed.** The session's own binding answers in the process that runs the
   cell. No session, a revoked binding (also when it ends while the hooks run),
   a failed or timed-out hook, or a requested approval (`RequireApproval`, or
   `permissionDecision: "ask"` of a plugin) refuses the call with
   `BridgeHostError::HookRefused` or the revoked-lease error. The cell gets an
   exception with that text, which names the plugin and `PreToolUse`, or the
   extension and its hook.
5. **No loops.** A hook command is not a tool call, so no hook judges it. A hook
   that starts `omp` passes on `OMP_PLUGIN_HOOK_DEPTH`; at depth 3 hooks fail
   without running, under their own failure policy. The depth counts hook
   commands between the user's session and this one, not calls.
6. **Prompts are unchanged.** Eval-level approval stays the unit of prompts; a
   nested call never opens one.

It supersedes these sentences:

| Line | Sentence | Now |
| --- | --- | --- |
| 151-153 | "**Hooks on nested calls are not implemented.** Pre- and post-tool hooks fire only for the outer `eval` call, not for nested `tool.<name>()` calls inside a cell, because `omp-envd` dispatches no tool hooks." | False for the hooks of rule 2; true for all others. |
| 153-154 | "They will be addressed together with per-call admission (the proposed `sv_eval_nested_approval`) once route- or session-scoped approvals exist." | Only for the hooks still excluded. |
| 173 | "Pre- and post-tool hooks: none fire for nested calls." and "Not implemented, by decision: they come with per-call admission (amendment above)." | As above. |
| 222 | "The 2026-10-04 deferral of per-call admission (`sv_eval_nested_approval`) and of hooks on nested calls stands." | Stands for per-call prompts and for the excluded hooks. |
| 241 | "For ordinary nested `tool.<name>()` calls the deferral of `sv_eval_nested_approval` and of hooks stands." | Stands for `sv_eval_nested_approval` and for the excluded hooks. |

Lines 112-120 (unit of prompts, explicit deny, roster) stay true.

### Cost

Measured on 2026-12-29 on a Linux runner, debug build, 1000 `tool.read()` calls
in one cell:

| Hook | Before | After |
| --- | --- | --- |
| none | 2.8-2.9 s | 3.3-3.5 s |
| on `Bash`, does not match | 2.9 s | 3.9 s |
| on `Read`, `exit 0` | 2.7 s, never ran | 8.9 s |

The runs were on different machines. The decision itself takes 1.4 µs without
and 37 µs with an in-process host, so most of the first two differences is not
its cost.

An extension `tool_call` hook in Python that only defers, measured the same way:
2.8 s without it, 16.9 s with it, so about 14 ms for each call.

### Callers of `authorize_call` and their rules

The rules are a named type (`CallRules`), not a closure, so rules that allow
everything need a type that says so. Production has two:

| Caller | Rules | They check |
| --- | --- | --- |
| the model loop and provider workflows (`CallGate::judge`, `crates/agent/src/loop.rs`) | `RequestRoster` | the roster of the request; explicit `deny` follows in tool admission |
| a cell's tool calls (`call_native`, `crates/envd/src/eval/bridge.rs`) | `CellRules` | explicit `deny`, then the roster of the invocation |
| agents that a cell starts (`judge_spawn`, same file) | `CellRules`, for `task` | the same |

`NestedCallAuthority` and the `evalgate` and `workpool` hosts in `crates/driver`
only pass the rules on.

### Limits of this amendment

- A session attached to a project daemon runs no cell. The daemon has no binding
  to the session and refuses `eval` before it starts ("not bound for this
  owner"), as before this change. Whoever makes `eval` work there must relay
  `authorize_call` to the session first.
- Hooks of the session process, such as those of a Claude plugin, do not see a
  `dyn` call in a session attached to a project daemon: the daemon runs the
  command and asks only the extensions that it hosts.
- A device reaches a hook as `DeviceCall`, an MCP mount included, under the name
  of its root: a hook on `forge/x` sees `forge` and the arguments, not the leaf.
- The `bash` call that holds a `dyn` command is judged too, so one action can ask
  two times. `docs/py/05-hooks.md` (§3.3) promises only the device.

### Other ways to a tool

Owner decision of 2026-12-29: "Security hooks must fail closed and cannot be
bypassed through recursion or alternative dispatch paths." The same hooks as for
a cell's call (rule 2) now judge:

1. `dyn` in a shell command: devices, MCP tools, and the end of a staged proposal.
2. `omp.devices.invoke` in an extension, for its own devices too. A `tool_call`
   hook cannot invoke a device while a guard judges tool calls, because the guard
   would have to judge itself.
3. The workers of a pool, as agent starts (`subagent_spawn`), with the item that
   they start for.
4. A retry of an interrupted tool batch, which also holds the calls that a hook
   refused.

All of them end in `LifecycleHooks::authorize_call` or the `subagent_spawn` gate, so
without a guard they cost nothing. The host refuses a registry in which a hook of
a fail-closed event lets its own failure pass.

### One form of the `task` arguments

The model may send one child flat or a batch. `authorize_call` turns both into the
batch form before the rules and the hooks see them, and again after each change
of a hook. That form runs. Arguments that mix the forms are refused.

### An extension that cannot answer

Owner decision of 2026-12-29: "Fail closed for every operation covered by an
unavailable mandatory guard. Preserve unrelated tool execution. If guard coverage
cannot be determined reliably, deny all potentially affected operations. Only
trusted user authorization may disable optional guards; mandatory policies cannot
be silently disabled."

`crates/envd/src/exthost/guards.rs` builds the refusals that
`docs/py/05-hooks.md` (§3.13) promises:

1. The manifest names the guards. A gate event whose catalog class is `DENY` is a
   guard whatever the manifest says; another event is one when its row says
   `fail-closed`. Observers and domain hooks are not guards.
2. The guards are closed before a host starts. Only a host that is activated, with
   its hooks installed, opens them. A failed start, a refused registry, a failed
   activation, a lost host, a failed reload and a quarantine close them.
3. The hooks that the code registers are added before the registry is accepted or
   refused, and also when the code then fails to load, so a manifest cannot hide a
   guard. A child that dies first can report nothing: then the manifest decides.
4. Coverage is unknown when the manifest cannot be read, when it names an event
   that omp does not know, and for a module that may declare hooks at run time and
   did not. Then every event of class `DENY` is refused. Only an extension of omp2
   can guard: a folder without `omp.toml` or `[tool.omp]`, such as a TypeScript
   extension of omp 1 or a Claude plugin, refuses nothing.
5. The refusal is made in the gate (`HookGate::close_guards`), so a call of the
   model, a call of a cell and an agent start get the same one. It names the
   extension, the hook, the cause and what the user can do. No message of an
   extension opens a guard.
6. The user disables an extension with `cl_disabled_extensions`. A project's
   `config.cfg` cannot set it, a model cannot write it, and the exec sandbox
   protects the file. With the sandbox off, a model's shell can edit that file as
   it can edit every file of the user; the change counts from the next session.

## Sentences of ADR 0087 that change

In `docs/adr/0087-local-programmatic-tool-orchestration.md`, lines of commit
297221d19f:

| Line | What it says | Change |
| --- | --- | --- |
| 173 | "State that no hooks fire for nested calls" | The hooks of rule 2 fire. |
| 181, 190, 907 | the deferral of hooks on ordinary nested calls stands | Superseded for mandatory hooks. |
| 215 | S3 scope: "no hooks" | Must call `authorize_call`. |
| 273, 323 | `orchestration_host_fires_no_tool_hooks_for_nested_calls` | Keep for the excluded hooks; add a mandatory hook that refuses. |
| 143, 301, 361, 571, 649 | a session with a `tool_call` hook cannot start a run while question 1 is open | See question 1. |
| 380 | question 1: "ADR 0006 defers hooks for ordinary nested `tool.<name>()` calls." | No longer true for mandatory hooks. |
| 382-384 | option (b), run the hook for each nested call; recommendation "(a) for phase 1" | The decision above is option (b), limited to mandatory hooks. The owner has not said that it also answers question 1 for `__dispatch__`; ask. |
| 591, 595 | G4: "no hooks"; "Hooks on nested calls stay deferred (ADR 0006, O-11)." | As line 173. |
| 614 | comparison row, `PreToolUse` hook: does not run for a nested call | A mandatory hook runs for an ordinary `eval` nested call, and can refuse it. |
| 615 | "Other tool hooks": do not fire | Fail-closed extension `tool_call` hooks do; the rest is unchanged. |
| 773 | "Native route and no hooks" | Reword with G4. |

## Source

Claude Code hooks reference, `code.claude.com/docs/en/hooks`, "Block the action
when a hook fails", read on 2026-12-29: the field, its two values and its
minimum version (2.1.295) are documented there.
