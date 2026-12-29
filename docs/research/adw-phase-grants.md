# Declared capabilities for workflow phases

Status: proposal, 2026-12-29. Nothing here is built. It follows the owner's decision of the same day:

> Sandbox all command and agent phases immediately. Introduce declarative, typed, phase-scoped capability
> requirements and workflow-level preflight approvals. Do not automatically escalate permissions or silently execute
> outside the sandbox. Apply the same authorization contract to omp cleanse and other execution entry points. Provide
> structured refusal results when required capabilities are missing.

The first and the last sentence are code (`omp_exec::Refusal`). This note is about the rest.

## What a phase needs and does not get

Measured with a real `omp` and default settings: `cargo check`, `cargo test`, `make`, writes to `/tmp` and
`venv --without-pip` pass. Refused: `git commit` (`.git/index.lock`), `git push` to a repository outside the project,
`cargo fetch` (network) and `npm install` (`~/.npm`, macOS only). Docker and Podman were not measured.

## Declaration

`requires` cannot carry this. It is a ceiling: the phase refuses a host that permits more (`adw/src/profile.rs:98`,
`adw/src/run.rs:323`). A second key widens the sandbox for one phase:

```toml
[[phase]]
name = "release"
kind = "code"
command = ["scripts/release.sh"]
needs.write = ["../dist"]              # extra write roots
needs.network = ["registry.npmjs.org"] # exact hosts, port 443 unless given
needs.git = true                       # commits; see below
needs.cache = ["cargo", "npm"]         # named tool caches
```

- An unknown key or tool name is an error, as for every phase key today (`FilePhase`, `driver/src/adw/definition.rs:392`).
- `needs` wider than the phase's own `requires` is an error when the file loads.
- **write:** a path in the project's protected directories, the home directory itself, `/`, and omp's own configuration,
  state and credentials are never accepted.
- **git:** opens the repository's git directory, which every writable root protects today (`envd/src/exec_sandbox.rs:43`),
  except whatever makes a later git command run a program: `hooks`, `config`, `config.worktree`, `info/attributes`, and
  the same files of submodules and linked worktrees. It gives no network and no credentials, so a push also needs its
  host, and a push with a key stays refused.
- **cache:** a directory for each project in omp's state, passed through `CARGO_HOME` or `npm_config_cache`. The shared
  `~/.cargo` and `~/.npm` stay closed for writing: a phase that could write there could change what the user's own
  builds run later.
- **No capability** for a container socket (it amounts to control of the host), for reading a denied path, or for
  running without a sandbox.

## Preflight

1. Before the first phase, omp shows all phases with their command, `needs` and `requires`. One answer covers the
   workflow; there is no partial approval.
2. The grant is bound to the project and a digest of the whole workflow file. Any edit, by the project or anyone else,
   needs a new answer. A script that the command calls is not in the digest: the grant says what the phase may reach,
   not what it does. The prompt says so.
3. A run without a terminal never asks. Without a matching grant it stops before the first phase with a refusal for
   each phase that lacks one.
4. During a run nothing widens. A phase that meets something it did not declare is refused, and the refusal names the
   key to add. A resumed run uses the recorded grant, and stops if the file changed.
5. The journal's start record gets the digest and the granted capabilities of each phase.

## What exists and what is new

| Part | Exists | New |
|---|---|---|
| Digest of the workflow | `RunStart.workflow_digest`; resume refuses another (`journal/src/runlog.rs:520`) | nothing |
| Workspace trust covers workflow files | `ext/src/workspace_trust/inventory.rs:748` | trust stays necessary, and is not a grant |
| Approval bound to what was shown | `app/src/chat_trust.rs:74` | the same for the preflight; a form without a terminal |
| Stored grants | `GrantsFile` (`ext/src/trust.rs`) | a kind for workflow capabilities |
| Sandbox for one command | `ExecSandbox::compile` (`envd/src/exec_sandbox.rs:594`), one policy for the host | a policy for one session, built from settings plus grant |
| Refusal as data | `omp_exec::Refusal`, `CapabilityRefusal` in the journal | the name of the key to add |

Large parts: the policy for one session, and git on Linux. Bubblewrap can only cover a path that exists, so a missing
`config.worktree` or `hooks` directory must be created or covered in another way first. Three slices, each useful
alone: write roots and hosts with the preflight; git; caches.

## Other places where omp starts programs

| Entry point | Today | Proposal |
|---|---|---|
| `omp cleanse`, built-in checkers | sandboxed; refusal as data | `needs` in omp's own checker table (`driver/src/cleanse/checkers.rs`), shown before the first checker |
| `omp cleanse REQUEST` | sandboxed; a model chooses the commands | the same preflight with the exact commands; never a stored grant |
| Repository commit hooks | no sandbox (`vcs/src/git/mutate.rs:559`) | run in the sandbox; a refusal stops the commit |
| direnv | no sandbox on purpose; direnv's own allow list decides (`envd/src/direnv.rs:45`) | keep, and require workspace trust as well |
| ACP agents | no sandbox; the protocol has no parameter for one (`envd/src/acp_client/executor.rs:202`) | sandbox the process; `needs` in the agent's registration |
| MCP servers, debug adapters | no sandbox | the same, for each server; the grant covers command and `needs` |
| Vendor command-line tools | no sandbox; they hold their own login | keep outside, named in the user's configuration only, and shown as such |
| `omp shell` | no sandbox; the user types the commands | keep: the user is the authority |

Not traced yet: language servers, the Codex app server, trusted extension hosts and extension commands. They need the
same question before this list is complete.

## Open choices

- Whether commit hooks move into the sandbox in the first slice. It closes a real gap and will break hooks that write
  outside the project.
- Whether the cache for each project is acceptable, since the first build of a project downloads everything again.
