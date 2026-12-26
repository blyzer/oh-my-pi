# 0004. One production composition: the driver composes, the app presents

Status: accepted
Date: 2026-09-03
Area: foundations
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` ("Architecture", "Composition/errors/state"); commits
`d4e47cfa59` (same-binary eval child), `bbdbf6b889` (journal-first driver and kernel),
`3374e2856f` (crate split)

## Context

The same agent is reached through several front ends: terminal chat, native GUI, print, RPC, ACP,
standalone tool commands, and subagents (0001, 0049, 0050). If each front end assembles its own
registry, inference route, environment, and session, they drift, and a behavior fixed in one stays
broken in another. The `omp-driver` README states the reason directly: one composition keeps those
modes from growing separate agent stacks and keeps presentation code away from host internals.

Some work also needs its own process (evaluation, shell, extension host, sandbox). Shipping those as
separate binaries would add artifacts to version and locate. omp v1's `AGENTS.md` records the same
rule for its workers after separate entry modules failed silently in compiled binaries; that omp2
chose it for the same reason is inferred.

## Decision

- `crates/driver` + `crates/app` is the only production stack. Driver composes; app presents.
- `omp_driver::headless::kernel::compose_kernel` is the production construction boundary: it builds
  the kernel, the `.oms` session, the inference route, the environment authority, and the
  session-owned tools. Every mode, including child kernels, MUST go through it.
- `omp-app` owns process startup, CLI parsing, display policy, and protocol adapters. It NEVER owns
  environment-host, extension-host, or Python-worker internals.
- Other libraries NEVER build a second production stack. Capabilities that the environment host
  needs from above enter through `RegistryBridges` (0017).
- Child roles re-enter the same executable under hidden arguments. `crates/app/src/main.rs` checks
  them before normal CLI parsing and only dispatches; the implementation stays in the owning crate:

  | argument | entry point |
  | --- | --- |
  | `--omp-sandbox-child` | `omp_sandbox::run_child_entry` |
  | `__omp-eval-child` | `omp_envd::run_eval_child_entry` |
  | `__omp-shell-child` | `omp_envd::shell_child::run_shell_child_entry` |
  | `__omp-ext-host` | `omp_envd::exthost::run_ext_host_entry` |

- Public daemons are subcommands of `omp` (`envd`, `serve`), never standalone binaries.

## Consequences

- A new mode is an adapter over an existing composition. A new authority is wired once, in the
  driver.
- Prohibited: a presentation crate constructing its own kernel for production use; host logic
  placed in `omp-app`; a separate worker executable.
- Cost accepted: `compose_kernel` is a large central function that all modes depend on, and the one
  binary links every child role.

## Status in omp

**Implemented**, for the shipped binary. `compose_kernel`
(`crates/driver/src/headless/kernel.rs`) is called by chat (`crates/app/src/chat_cmd.rs`, whose
`compose` also serves print and RPC), session operations, standalone tool commands, subagent spawn,
revive and work pool, and the cleanse and compress commands. The other `Kernel::new` call sites
found in `omp-app` and `omp-sdk` are in test modules.

Gaps and drift:

- `omp-sdk` (`crates/sdk/src/lib.rs`) wraps a caller-composed `Kernel` and does not depend on
  `omp-driver`. `docs/architecture/crates.md` calls it a facade "over the production composition";
  an embedder today has to compose the kernel itself.
- `docs/architecture/processes.md` lists a `__omp-py-worker` selector that does not exist in
  `crates/`, and omits the shell and sandbox children. `crates/envd/README.md` names two of the four.
- Nothing mechanical prevents a new library from calling `Kernel::new`.

## References

- `AGENTS.md` "Architecture"; `crates/driver/README.md`; `crates/app/README.md`
- 0001 (modes as architecture tests), 0002 (one owner), 0007 (views are projections), 0017 (what
  the host owns below this line), 0049 and 0050 (front ends over the same composition)
