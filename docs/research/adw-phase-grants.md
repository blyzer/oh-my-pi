# Declared capabilities for workflow phases

Status: 2026-12-29. "External agents", "Agent phases" and "A write that the kernel denies" are built; everything
else is a proposal. It follows the owner's decision of the
same day:

> Sandbox all command and agent phases immediately. Introduce declarative, typed, phase-scoped capability
> requirements and workflow-level preflight approvals. Do not automatically escalate permissions or silently execute
> outside the sandbox. Apply the same authorization contract to omp cleanse and other execution entry points. Provide
> structured refusal results when required capabilities are missing.

The first and the last sentence are code (`omp_exec::Refusal`), except that an external agent brings its own sandbox.
For those the owner decided separately; see the next section. The rest of this note is about declared capabilities.

## External agents (built)

> Refuse unconfined external agent phases by default. Permit exceptions only through explicit, trusted user
> authorization, scoped to the external agent and workflow. Projects, models and extensions must not enable this
> exception. Distinguish OMP-confined, independently confined and unverified external execution in structured results
> and attestations. Never treat an unverified external sandbox as satisfying OMP2's isolation guarantees.

**Which phases.** An agent or review phase with `executor` set to anything but `native`: the Codex app server
(`codex`) and the ACP agents in `driver/src/delegated_acp.rs`. A workflow has no other way to start a vendor
command-line tool as an agent. A command phase on the remote runner is also outside omp's sandbox. It is reported the
same way, but not refused by default: only the user's own `sv_exec_policy` or `--exec-policy` sends it there.

**State of an attempt** (`omp_journal::runlog::Confinement`), in its dispatch record, the run output and `adw://`:

| State | Meaning | Satisfies isolation |
|---|---|---|
| `omp-confined` | omp ran it in its own sandbox, and started nothing beside it | yes |
| `partly-confined` | an agent's commands ran in the sandbox; the programs named in the record could run outside | no |
| `independently-confined` | another boundary that omp itself verified | no |
| `unconfined` | omp ran it here; the user turned the sandbox off | no |
| `unverified-external` | an external agent or the remote runner | no |

- `unconfined` and `partly-confined` are additions to the three states of the decision: such a phase is neither
  confined nor external.
- No phase gets `independently-confined` today. A setting that an agent accepts, such as Codex's sandbox mode, is a
  claim. A probe that omp runs inside the agent's sandbox, or a runner's signed statement that omp checks against a
  known key, could count. Neither exists.
- An attempt without the state, from an older journal, counts as unverified. So does a state this omp does not know.
- `requires.write` below `unconfined` or `requires.network` below `unrestricted` needs isolation. Such a phase is
  refused in the preflight unless it would run `omp-confined`. With `remote-preferred` its command runs locally.
- Nothing signs or attests a run yet. Whatever does must use `Confinement::isolates`.

**Authorization.** `omp trust --external WORKFLOW` shows each agent with its program and asks at a terminal. The answer
is an `[[external_agent]]` row in the user's grant file (`ext/src/external_agent.rs`). It holds for the project, the
workflow's name and digest, the executor's name, and the program's resolved path and digest. The preflight checks it
before the first phase, and the start of the agent checks it again. A grant file inside the project does not count.

**What it does not stop.** The row is an ordinary file of the user. A program that already runs outside omp's sandbox
as that user can write it, and so can an external agent once it was authorized. The digest covers the program file, not
the libraries or scripts it loads.

## Agent phases (built)

The sandbox holds what an agent's `bash` runs. An ordinary agent session also starts programs of the user beside it,
and none of them has a sandbox:

| Program | Started by | In a phase that requires isolation |
|---|---|---|
| MCP servers of the user, a plugin or a trusted project | the child session, when it opens | not connected |
| Language servers | the project's daemon, when `edit` or `lsp` first opens a matching file | not started |
| Debug adapters | the `debug` tool | tool absent |
| direnv | the shell, when an `.envrc` exists | off |
| Browser, Obsidian, git credential helpers, `git` of `security_scan` | a tool or `read` of a URL | tool absent, or refused |
| Whatever a child session starts | `task`, and `agent()` in a Python cell | tools absent |

Not in the list, because they stay in the sandbox or do not exist on this path: extension hosts and plugin hooks
(sandboxed), commit hooks (an agent commits through `bash`; omp's own commit is for `/git` and the user only), and
vendor command-line tools (an external agent, see above). A credential command that the user configured for a model
provider, such as an AWS `credential_process`, runs for omp's own login and not for the phase. It is not recorded.

**With a requirement** (`requires.write` below `unconfined`, or `requires.network` below `unrestricted`) the phase gets
a private environment inside the omp process: only the tools of `SelectedRoster::confined`, and no connection to the
project's daemon or its language servers. Its state is `omp-confined`. If the user has another omp session open in the
project, the servers of that session still see the changed files; that is not part of the phase.

**Without one** nothing changes for the phase. Its state is `partly-confined`, and the record lists every configured
MCP server and each other helper that is installed (`envd/src/unconfined.rs`). The list says what could start, not what
did. An interrupted attempt of such a phase no longer counts as free of effects, even with a read-only sandbox.

## A write that the kernel denies (built)

Only a record of the enforcer is a refusal. For an external program (`git commit`, a write to the home directory) the
kernel denies the write and tells the program alone, on Linux and on macOS. omp has no record, so the phase fails like
any other: `on_reject = "correct"` runs the upstream agent again, which costs a model turn and cannot repair it. The
path policy does keep a record, but only of what omp's own shell opens, such as a redirection, and that is a refusal
already. So the run prints a hint: what the program reported, that it can be wrong, and that another attempt does not
help if it is right. Until the declaration below exists, leave such steps out of a workflow or halt on their rejection.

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
| ACP agents and Codex in a workflow | refused without the user's authorization (above) | sandbox the process; `needs` in the agent's registration |
| MCP servers, language servers, debug adapters | no sandbox; none in a phase that requires isolation | the same, for each server; the grant covers command and `needs` |
| Vendor command-line tools | no sandbox; they hold their own login | keep outside, named in the user's configuration only, and shown as such |
| `omp shell` | no sandbox; the user types the commands | keep: the user is the authority |

Not traced yet: extension commands. Extension hosts that a workflow loads are always sandboxed.

## Open choices

- Whether commit hooks move into the sandbox in the first slice. It closes a real gap and will break hooks that write
  outside the project.
- Whether the cache for each project is acceptable, since the first build of a project downloads everything again.
