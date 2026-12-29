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
6. Lifting a mandatory hook needs a `y` at a terminal. The grant file is in
   `<data>/ext`, which sandboxed commands and the file tools cannot write.
7. An approval from before this change still admits its hook, which then
   blocks whatever the plugin declares. Chat names these hooks once and binds
   each approval to the terms it showed.
8. A cancelled turn or a session end is not a hook failure.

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
- Until chat has shown the migration notice, an earlier approval does not cover
  the timeout or `async`. A shorter timeout then still blocks, but `async: true`
  or removing the hook is not noticed.

## Source

Claude Code hooks reference, `code.claude.com/docs/en/hooks`, "Block the action
when a hook fails", read on 2026-12-29: the field, its two values and its
minimum version (2.1.295) are documented there.
