# 0089. One production composition: the driver composes, the app presents

Status: accepted
Date: 2026-12-26
Area: foundations
Provenance: `AGENTS.md` owner rule ("Architecture", "Composition/errors/state"), with history from
`d4e47cfa59` (same-binary eval child), `bbdbf6b889` (journal-first driver and kernel) and
`3374e2856f` (crate split)

## Context

The same agent is reached through terminal chat, the native GUI, print, RPC, ACP, standalone tool
commands and subagents. If each front end assembles its own registry, inference route, environment
and session, they drift, and a fix in one leaves another broken. `crates/driver/README.md` states
the aim: keep these modes from growing separate agent stacks, and keep presentation code away from
environment-host internals.

Some work also needs its own process (evaluation, shell, Python workers, extension host, sandbox).
Separate worker binaries would be more artifacts to version and locate; that this is why omp2
re-enters one executable is inferred.

0005 decides that views are projections and 0045 decides what `omp-envd` owns. Neither says where
the stack is assembled.

## Decision

- `crates/driver` + `crates/app` is the only production stack. Driver composes; app presents.
- `omp_driver::headless::kernel::compose_kernel` is the production construction boundary: kernel,
  session, inference route, environment authority and session tools. Every mode, including child
  kernels, MUST go through it.
- `omp-app` owns process startup, CLI parsing, display policy and protocol adapters. It NEVER owns
  environment-host, extension-host or Python-worker internals.
- Other libraries NEVER build a second production stack. What the environment host needs from
  higher layers enters as an injected bridge (`omp_envd::RegistryBridges`).
- Child roles re-enter the same executable under hidden arguments. `crates/app/src/main.rs` checks
  them before normal CLI parsing and only dispatches:

  | argument | entry point |
  | --- | --- |
  | `--omp-sandbox-child` | `omp_sandbox::run_child_entry` |
  | `__omp-eval-child` | `omp_envd::run_eval_child_entry` |
  | `__omp-shell-child` | `omp_envd::shell_child::run_shell_child_entry` |
  | `__omp-py-worker` | `omp_envd::worker_child::run_worker_child_entry` |
  | `__omp-ext-host` | `omp_envd::exthost::run_ext_host_entry` |

- Public daemons are subcommands of `omp`, never separate binaries.

## Consequences

- A new mode is an adapter over the existing composition. A new authority is wired once.
- Prohibited: a presentation crate constructing its own production kernel, host logic in
  `omp-app`, a separate worker executable.
- Cost accepted: `compose_kernel` is a large central function that every mode depends on, and one
  binary links every child role.

## Status in omp

Status: Implemented, for the shipped binary.

- `compose_kernel` (`crates/driver/src/headless/kernel.rs`) is called from
  `crates/app/src/chat_cmd.rs` (whose `compose` also serves print, RPC and ACP), from
  `chat_control.rs`, `chat_services/session_ops.rs` and `standalone_tool_cmd.rs`, and from the
  driver's subagent, cleanse, compress and ADW paths.
- A name search for `Kernel::new` in production sources finds `compose_kernel` itself; the calls in
  `crates/app/src/chat_control.rs` and `crates/sdk/src/lib.rs` are in test code.

Gaps:

- `omp-sdk` wraps a caller-composed `Kernel` and does not depend on `omp-driver`, while
  `docs/architecture/crates.md` calls it a facade over the production composition. An embedder has
  to compose the kernel itself.
- `docs/architecture/processes.md` does not list the shell or sandbox children.
  `crates/envd/README.md` names the eval and extension-host arguments only in its re-entry note.
- Nothing mechanical was found that stops a new library from calling `Kernel::new`.

Unverified: nothing was built or run for this record, and whether every caller reaches
`compose_kernel` with equivalent options was not compared.

## Verify

```sh
rg -n "pub async fn compose_kernel" crates/driver/src/headless/kernel.rs
rg -n "compose_kernel\(" crates/app/src crates/driver/src -g '*.rs'
```

**Expected:** the function is defined, and callers exist in chat, session ops, standalone tools, subagent, cleanse, compress and ADW. This does not prove every caller passes equivalent options, and it does not prove `Kernel::new` is unreachable.

## Re-audit (2027-01-01)

The single-composition rule is already this record. `compose_kernel` is still the production constructor (`crates/driver/src/headless/kernel.rs:2657`) and is still called from the shipped paths named above. The sdk gap is an exception the owner has to accept or close. It is not a new decision, so no new ADR number is added.

## References

- 0001 (modes as architecture tests), 0002 (one owner), 0005 (views are projections),
  0037 (ACP), 0045 (envd boundaries), 0049 (integration tiers)
- `AGENTS.md` "Architecture"; `crates/driver/README.md`; `crates/app/src/main.rs`
