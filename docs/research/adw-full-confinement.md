# Full confinement for agent phases

Status: 2026-12-29. Design only; nothing here is built. The code was read on `omp2` at `c02070e713`, the branch
`feat/adw-phase-grants` at `ed52095106`, `fix/guard-gaps` at `af123eb63d` and the working tree of
`feat/adr0053-retention`. No test was run for this note. A line marked **(read)** is a conclusion from the source that
no test has shown yet. The owner's decision of the day, verbatim:

> Separate confinement from declared write and network permissions. An ordinary read-only agent phase must be able to
> request full confinement without requesting additional privileges. Preserve existing workflows temporarily with
> truthful partly-confined classification and no judge feedback retention. Design a deterministic, capability-scoped
> confinement mechanism that progressively supports LSP, skill management, MCP and other tools through sandboxed workers
> or verified, narrowly scoped capability brokers. Make full confinement the target default. Do not silently fall back to
> weaker confinement, grant unnecessary permissions, or disable capabilities without clear diagnostics. Prepare the
> corresponding ADR amendments, compatibility migration plan and regression tests. Keep overrides disabled and do not
> weaken ADR 0053.

## Summary

- A phase says `confinement = "full"`. It gets no right by that, and it needs no `requires`.
- The first slice gives such a phase only what stays in the sandbox today. Everything else is withheld, and the run
  names each thing that it withheld.
- Later slices bring capabilities back one at a time: as a program inside the phase's sandbox (a worker), or as a small
  piece of host code with a fixed scope (a broker). A phase gets one only when it lists it in `uses`.
- `omp-confined` is recorded too often today **(read)**. A phase with `requires.write` still starts the user's
  extension hosts and still sends web requests from the omp process. See "What `omp-confined` claims too much".

## 1. How a phase can act outside the sandbox today

The sandbox holds what `bash` starts. The other tools run in the omp process, and the helpers are programs that omp
starts beside the sandbox.

"Isolated" means a phase whose `requires.write` or `requires.network` needs isolation (`needs_isolation`,
`crates/driver/src/adw/mod.rs:735`). It gets `SelectedRoster::confined` (`crates/driver/src/adw/production.rs:302`).
Every other agent or review phase is "ordinary" and is recorded `partly-confined` (`production.rs:801-804`).

### Programs that omp starts beside the sandbox

| Way out | Where it starts | Ordinary | Isolated |
|---|---|---|---|
| MCP server, stdio | `crates/envd/src/mcp/transport/stdio.rs:438` | yes | no: `ConfinedConnector`, `mcp/manager.rs:609` |
| MCP server, HTTP | `mcp/manager.rs:622` (`ProductionConnector`) | yes | no, the same connector |
| Language server, from `lsp` or an edit | `crates/envd/src/docserver/lsp_process.rs:409` | yes | no: `server/session.rs:303` |
| Debug adapter, from `debug` | `docserver/dap_protocol.rs:178`, `:476` | yes | tool absent |
| Program that an adapter asks for | `docserver/dap_session.rs:1395` | yes | tool absent |
| Debug adapter, asked for by an extension | `server/dispatch.rs:2369`, `docs.rs:1606` | yes | **yes (read)** |
| direnv | `crates/envd/src/direnv.rs:45` | yes | off: `session.rs:410` |
| Browser | `crates/envd/src/browser_daemon.rs:549` | yes | tool absent |
| Obsidian, for `vault://` | `crates/envd/src/vault.rs:732` | yes | off: `tools/roster_host.rs:590` |
| git credential helpers (`forge`, `ci`, `issue://`, `pr://`) | `forge_url.rs:233`, `crates/vcs/src/git/cli.rs:401` | yes | not asked: `forge_url.rs:232` |
| git, for `security_scan` | `crates/envd/src/security_scan.rs:1389`, `security_scan/cloud.rs:737` | yes | tool absent |
| Extension hosts of the user | `crates/envd/src/exthost/spawn.rs:693-709` | yes | **yes**, in a sandbox of their own |
| Agent started by `task` | `crates/driver/src/headless/kernel.rs:3554` | yes | tool absent |
| Agent started from a Python cell | `crates/tools/src/roster.rs:1003` (reason), `envd/src/eval/bridge.rs` | yes | `eval`, `py_eval` absent |
| Remote build | `kernel.rs:2945` | if the user set it | off |
| External agent (Codex, ACP) | `codex_app_server/executor.rs:153`, `acp_client/executor.rs:214` | with authorization | refused |
| Remote runner, for a command phase | `production.rs:499` | if the user set it | stays local, or refused |

A Python cell itself runs in the exec sandbox (`crates/envd/src/eval/process.rs:316-320`). It is withheld only because
its bridge to the parent session can start an agent with every tool.

### Things that the omp process does itself

| Way out | Where | Ordinary | Isolated |
|---|---|---|---|
| Web search, image generation | `roster.rs:983-984`; `crates/driver/src/bridges.rs:87` | yes | **yes**, unless `requires.network` |
| `read` of a web address | `roster_host.rs:599-606` (`offline`) | yes | **yes**, unless `requires.network` |
| `ssh://`, `issue://`, `pr://` | `crates/envd/src/tool_url.rs:606`, `:645` | yes | **yes**, unless `requires.network` |
| `forge`, `ci`, `report_issue`, `tts`, `browser` requests | `roster.rs:1033-1042` | yes | tools absent |
| HTTP for an extension (`env.net`) | `crates/envd/src/http_egress.rs:131` | yes | **yes**, unless `requires.network` |
| File changes by `edit`, `write`, `ast_edit`, image output | `crates/envd/src/write_boundary.rs` | anywhere | held to the sandbox's write rules |
| File reads by `read`, `grep`, `glob`, `ast_grep` | no check found; `sv_sandbox_read_deny` binds `bash` only | anywhere | **anywhere (read)** |
| Memory writers: `retain`, `memory_edit` | `roster.rs:1007-1008` | yes | tools absent |
| Skill writers: `manage_skill`, `learn` | `roster.rs:1009-1010` | yes | tools absent |
| Mouse, keyboard and screen: `computer` | `crates/envd/src/computer.rs:115` | yes | tool absent |
| Message to another agent: `hub` | `crates/driver/src/subagent/hub.rs:237` | live sessions of this process | the same |

`hub` also runs commands, and those stay in the sandbox. The list of live sessions belongs to one process. Only the CLI
opens an ADW host (`crates/app/src/adw_cmd.rs:259`, `:359`), so today a phase finds no session there but its own and its
children. That holds only as long as nobody runs a workflow inside a chat process.

### Extension hosts

The report is right: an isolated phase starts them. `session.rs:283-292` refuses only an extension of another tier than
`sandboxed`, and native discovery gives every extension that tier (`crates/driver/src/discovery/native.rs:856`).
`child_kernel_options` leaves out the extensions of the project and keeps those of the user (`production.rs:718`).

The host's own sandbox is narrow: it reads its own files, has no network and writes nothing (`spawn.rs:582-621`). It can
still act outside the phase in these ways:

| Way | Where | Under an isolated phase |
|---|---|---|
| Direct writes in the whole project, for a telemetry extension | `crates/envd/src/worker.rs:1908-1915`, `spawn.rs:611-614` | **yes (read)**: also `.git` and `.omp`, which `bash` cannot write |
| `env.exec`, `env.process` | `crates/envd/src/policy.rs:38-54` | in the exec sandbox |
| `env.fs.write`, `env.doc.write` | the same | held to the write rules |
| `env.net` | the same | from the omp process; only `requires.network` stops it |
| `env.dap.execute` | the same | **starts an adapter without a sandbox (read)** |
| `env.worktree` | `server/dispatch.rs:3012` | not traced |
| Schedules (`omp.agents.schedule`) | `crates/envd/src/schedules.rs:538` | stored in the project's state and outlive the phase; no production caller binds a delivery |
| Starting agents (`omp.agents.*`) | `server/control_factories.rs:738-804` | refused; the owner is bound in tests only |

The three CONTROL rights `agents.continuation`, `approvals.decide` and `policy.write` (`policy.rs:58`) come only from the
user's grant.

### Not the phase

These run outside the sandbox and do not act for the model: inference, the login of a model provider (for example an AWS
`credential_process`), omp's journals, and the probe for a graphics card (`crates/envd/src/host_info.rs:138`). A language
server of another omp session in the same project sees the changed files. Commit hooks that omp starts
(`crates/vcs/src/git/mutate.rs:559`) belong to `/git`; an agent commits through `bash`. Hooks of a plugin run through the
exec sandbox (`crates/driver/src/plugin_hooks.rs`).

**Not traced:** every place where omp itself runs `git` for an isolated phase (checkpoints, the memory runtime,
`session.rs:59-84`), and whether the project's git configuration can make that `git` start a program. Slice 2 has to
answer it.

### What `omp-confined` claims too much

For a phase with `requires.write` alone the record says `omp-confined`, although:

1. the user's extension hosts run, with the ways out above;
2. web tools and reads of addresses send requests that the sandbox's allow-list never sees;
3. the file tools read what the sandbox denies to `bash`.

With `requires.network` point 2 is closed; 1 and 3 stay. This matters for ADR 0053: item 11 keeps judge feedback for
`omp-confined` runs, and point 3 lets such a run read the store. Retention must not ship on this value before slice 2.
The retention branch still derives the value in the old way (`production.rs:1246-1287` there).

## 2. The key

```toml
[[phase]]
name = "review-plan"
kind = "agent"
prompt = "..."
confinement = "full"     # asks for a boundary; grants nothing
uses = ["lsp"]           # from slice 3: capabilities that must be there, in their confined form
```

**Four keys, four questions.** None implies another.

| Key | Question | Effect |
|---|---|---|
| `requires` | how strict must the host's sandbox settings be? | refuses a host that permits more |
| `needs` (branch) | what may the sandbox open for this phase? | widens it, after one approval |
| `confinement` | may anything act beside the sandbox? | withholds what does |
| `uses` | which confined capability must be present? | adds a worker or broker, or refuses |

**Why not in `requires`.** `Requirement` does not reject unknown fields (`crates/adw/src/profile.rs:104-112`), so an older
omp would ignore `requires.confinement` in silence. `FilePhase` does reject them
(`crates/driver/src/adw/definition.rs:418`), so an older omp refuses the file. Also, `requires.write = "read-only"`
refuses the default host, which permits workspace writes. A read-only phase therefore has to write
`requires.write = "workspace-write"` today, which reads like a request for write access.

**Meaning.** The phase counts as one that needs isolation everywhere that asks: the preflight (`mod.rs:510`), the dispatch
(`mod.rs:578`), the choice between local and remote (`production.rs:328`), the composition of the session (`:302`), the
classification (`:801`), and resume (`recover.rs:206`). `needs_isolation` therefore takes the phase and no longer only its
`requires`.

- It holds for `agent` and `review`. On `code` and `verification` it is accepted, keeps the command on this machine, and
  is refused where no sandbox is constructed.
- With `executor` set to an external agent the file does not load: no vendor sandbox is verified.
- It says who enforces the boundary and not how strict it is. The user's `sv_sandbox_*` settings decide the strictness,
  as for `omp-confined` today. A phase that also wants a strict host adds `requires`.
- `needs` stays valid beside it. The rights widen the one sandbox, and nothing runs beside that sandbox.

### How the state is derived

The host first makes a **plan** for the phase: a pure function of the phase, the user's settings, the installed
extensions and the platform. The plan gives every way out from section 1 one of these places:

| Place | Meaning | `omp-confined`? |
|---|---|---|
| `sandbox` | runs in the phase's exec sandbox | yes |
| `held` | runs in the omp process and asks the sandbox's own read, write and network rules | yes |
| `internal` | changes only this phase's session: `todo`, `think`, `yield` | yes |
| `broker(id)` | host code that meets the conditions in section 3 | yes, once ADR 0053 is amended; until then no |
| `withheld(reason)` | not offered | yes |
| `outside(name)` | acts beside the sandbox | no |

- The table is code: a `match` without a default arm over each tool family, each DATA and CONTROL capability, each URL
  scheme and each helper. A new one does not compile before it has a place, as `stays_in_sandbox` already works. A name
  known only at run time, such as an extension's tool, is `outside` until something places it.
- The value is `omp-confined` when nothing is `outside` **and** the sandbox is shown. "Shown" is: a sandbox plan was
  compiled on this host, its `enforced()` set holds every capability that the plan needs, and a probe in that sandbox was
  refused a write outside and a connection outside. A setting shows nothing. The probe runs once for each run and each
  policy.
- The dispatch record is written before the session is composed. So the composition gets the plan and compares what it
  really built with it. Any difference stops the phase before the first model request, with the refusal `drift` below.
- The plan is made again before each dispatch, retries and resumes included. While a full phase runs, nothing can add a
  capability: a server or an extension that appears later is refused. A lost guard refuses its calls.
- The same function classifies the ordinary phases. They stay `partly-confined` and name each `outside` entry. If a plan
  has none, the value is still `partly-confined` until slice 2 makes the inventory complete.

### Refusals and diagnostics

A full phase that cannot be confined is refused in the preflight, before the first phase runs. It never runs with less.
The journal gets a `CapabilityRefusal` with `enforced_by = "host"`, so a resume can try again once the cause is gone.

| Cause | `capability` / `target` | Text |
|---|---|---|
| Sandbox off or not built | `sandbox` / cause | phase `plan` asks for full confinement, and omp has no sandbox here (*cause*); then the existing advice for that cause |
| Remote policy | `isolation` / `unverified-external` | the existing text (`crates/driver/src/refusal.rs:40`) |
| Guard cannot run confined | `confinement` / `extension:ID` | extension `ID` checks tool calls and needs `env.net`, which a fully confined phase does not have. Disable the extension, or remove `confinement = "full"`. |
| `uses` names what has no confined form here | `confinement` / `lsp` | phase `plan` uses `lsp`, and omp has no confined form of it on this system |
| Composition differs from the plan | `confinement` / `drift:NAME` | omp found `NAME` beside the sandbox and stopped the phase before any model request. This is a defect in omp. |

**What was withheld is said twice.** Before the first phase the run prints one line for each full phase, with only those
entries that this user has configured or installed:

```
plan: full confinement; not available: language server rust-analyzer, MCP server files, extension notes
```

The dispatch record keeps the same list. A call of a withheld tool, also through `dyn`, answers with the reason and not
with "unknown tool":

```
`lsp` is not available: this phase is fully confined, and omp cannot run language servers in its sandbox yet.
```

The prompt of the phase gets the same list once, so that the model does not spend turns on it.

**Record.** `PhaseDispatch` gains two optional fields that are skipped when empty: `withheld` (name and reason) and
`brokers` (id and scope). `confinement` keeps its five values. An old record without the fields says nothing about them.

## 3. Each capability

A **worker** is a program that omp starts through the exec sandbox of the phase, never with wider rules. A **broker** is
host code that does one kind of operation for the phase. It counts only when all of this holds:

1. Its operations are a closed set of typed requests. There is no command, path or address beyond the declared scope.
2. The scope is fixed in the plan before the first model request, and the record names it.
3. The host checks every request, each redirect and each resolved path against the scope, and refuses by default.
4. Credentials stay in the host. No answer, error or log carries one.
5. It starts no program outside the sandbox.
6. It cannot reach omp's configuration, state, grants, evidence store or keys.
7. Every answer has a size limit (ADR 0006).
8. A test tries to leave the scope in each way that points 1 to 7 name, and a control succeeds inside it.

| Capability | Form under full confinement | Scope and how omp verifies it | Until then |
|---|---|---|---|
| `bash`, `hub` commands | sandbox (exists) | the sandbox's own refusals | available |
| File changes | held (exists) | `WriteBoundary` asks the sandbox's path rules | available |
| File reads and searches | held (slice 1) | the same rules, asked for reads, on the opened file | slice 1 needs it |
| Hooks of plugins | sandbox (exists) | run by the exec host | available |
| `ask`, `todo`, `think`, `goal`, `yield`, `checkpoint` | internal | no program and no address; the checkpoint restore is held already | available |
| `hub` messages | internal | only sessions of the same run; the target is checked by run id | only its own sessions |
| Guards of extensions | worker (slice 2) | see below | phase refused |
| Other extensions | worker (slice 7) | their DATA requests go through the phase's sandbox and held writers; no direct project write; no schedules | "extension `ID` is not loaded in a fully confined phase" |
| Python cells | sandbox, with a reduced bridge (slice 3) | the bridge withholds `__agent__`, `__workpool__` and the helpers of extensions by name; ADR 0006 provides for that | "Python cells can start agents outside the sandbox" |
| `task` | child session with the parent's plan (slice 3) | child plan is the parent's or less; the child's composition is checked against it | "agents that a phase starts are not confined yet" |
| Language servers, also after an edit | worker (slice 4) | reads the project; writes only a scratch directory; no network; a clean environment; edits come back as data and go through the held writer; `workspace/executeCommand` is refused | "omp cannot run language servers in its sandbox yet" |
| Skill writers | broker `skills` (slice 5) | below | "skills are the user's files, which this phase cannot change" |
| Memory writers | the same broker, own store (slice 5) | one memory entry for each request, marked with the run | the same |
| Memory reads | internal | the project's own memory only | available |
| MCP, stdio | worker, one for each server (slice 6) | the server's program, arguments and files in the approval; only its declared variables; network only through `needs.network` | "MCP server `NAME` runs outside the sandbox" |
| MCP, HTTP | broker `mcp` (slice 6) | one configured origin, no redirect to another; tools and their schemas fixed at the start; headers stay in the host; the host in `needs.network` | the same |
| `read` of a web address, HTTP for extensions | held (slice 6) | the sandbox's allow-list, asked for each hop and for the resolved address | "use `bash`; its requests pass the sandbox's allow-list" |
| Web search, image generation | broker `web` (slice 8) | the user's configured provider only; needs an approval, because the text leaves the machine | "sends requests that the sandbox does not see" |
| `forge`, `ci`, `issue://`, `pr://` | broker `forge` (slice 8) | the project's own repository; reads only at first; the login is taken before the first model request | the same |
| Debug adapters | worker (slice 8), not measured | whether a debugger works in the sandbox on Linux and macOS is unknown | "omp cannot run debuggers in its sandbox yet" |
| Browser | worker, not planned | needs a fresh profile and the network through the sandbox | "the browser runs outside the sandbox" |
| direnv | unavailable | its file runs any code of the project | "direnv is off; set variables in the command" |
| `ssh://`, Obsidian, `tts`, `report_issue`, `security_scan` | unavailable | no confined form is designed | "`NAME` works outside the sandbox" |
| `computer` | never | it operates the user's own desktop | "controls the user's desktop, which no sandbox holds" |
| External agent, remote runner | never without a verified boundary | ADR 0052 D9 | phase refused |

### Guards of extensions

"Load no extension" is wrong. On `fix/guard-gaps` an extension that does not start refuses every call that its guards
cover (`crates/envd/src/exthost/guards.rs` there), so the phase could do nothing. Without that branch it is worse: the
calls would run without the user's check. So:

- An extension with a guard is **never withheld**. A guard is a hook outside the `observe` phase, or an extension whose
  hooks omp cannot know before it runs (`GuardCoverage::unknown` on that branch).
- Its host starts as a **guard host**: the sandbox it has today, without the project write of
  `worker.rs:1908-1915`, and with the DATA capability `invocation` alone. It has no CONTROL right but registering and
  answering its hooks. It sees the call and says allow, change or refuse. Its tools are not offered.
- A guard that declares more, for example `env.net`, cannot run that way. The phase is refused in the preflight, with the
  text above. omp does not try the guard and hope.
- A guard host that fails during the phase refuses the calls that it covers (ADR 0006 amendment, rule 7). That is a
  refusal and does not change the confinement.
- A guard may change a call. The changed call runs in the same plan, so it cannot leave it.
- Extensions without a guard are withheld and named.

### Skills

A skill is text that later sessions follow, also sessions without confinement. A phase that writes one directly could so
act outside the sandbox later. The broker therefore stores a **proposal** and never the skill:

- One request names a skill by the existing name rule and carries one text with a size limit. There is no path.
- The host writes it to a place that belongs to the run, through opened directories and without following links.
- The user sees the difference and accepts or drops it in a terminal. Nothing reads a proposal as a skill before that.
- The record keeps the name and the digest. A proposal that changed since then cannot be accepted.

Memory entries are proposals in the same way, because the recall of a later session reads them.

### `uses`

A worker or a broker is present only when the phase lists it: `"lsp"`, `"eval"`, `"task"`, `"skills"`, `"memory"`,
`"mcp:NAME"`, `"extension:ID"`, `"web"`, `"forge"`. An unknown name is an error when the file loads. One that has no confined form on this
host refuses the run in the preflight. So a phase never gets a capability that nobody asked for, and never loses in
silence one that it depends on.

- `uses` without `confinement = "full"` is an error when the file loads, so that nobody reads it as protection.
- `lsp`, `eval` and `task` open nothing new and need no approval beyond workspace trust.
- `skills`, `memory`, `mcp:NAME`, `extension:ID`, `web` and `forge` reach something of the user. They join the approval of
  the phase-grants branch: one answer for the workflow, bound to its digest and to the server's or extension's digest.

## 4. With the branch `feat/adw-phase-grants`

| There | Here |
|---|---|
| `needs.*` widens the sandbox after an approval | unchanged, also in a full phase |
| A granted phase already runs with the confined roster (`production.rs:433` there) | the plan replaces that condition; a grant alone keeps its effect |
| A granted phase is recorded `omp-confined` (`production.rs:1074` there) | true only once extension hosts and host requests follow the plan (slice 2) |
| `offline` follows `requires.network` only (`:434`) | a full phase is offline in the omp process from slice 1. `needs.network` still opens the host for `bash` |
| One policy for one session, `SandboxGrant` | workers use the same grant and never a wider one |
| Preflight, digest, grants in the start record | `uses` entries join the same prompt and the same record |
| Refusal with the key to add | the same field names `uses` or `confinement` |

Order: slice 1 can go before or after that branch. Slices 5 and 6 need it. The branch should not merge a text that says a
granted phase "started nothing beside it" before slice 2, because its extension hosts do start.

## 5. Slices

Each is one pull request, has its tests in section 8, and keeps every earlier test.

1. **The key with the restricted tool set.** `confinement = "full"` and `"partial"`; `needs_isolation` takes the phase; the
   confined roster, always offline; held reads; the list of what is withheld, in the run output, the record and the prompt; the
   refusals. It loads no extension without a guard. If any extension of the user has a guard, or one that omp cannot
   read, the phase is refused. Nothing changes for a phase without the key.
2. **The plan, and the truth of the old value.** The table of places, the check of the composition, the probe, and the
   guard host. Phases with `requires` or `needs` use the same plan. Closes the debug adapter of an extension and the
   project write of a telemetry extension. Answers the open `git` question. It needs `fix/guard-gaps` on `omp2` first.
3. **`uses`, with Python cells and `task`**: the reduced bridge and the child's plan.
4. **Language servers** as workers, first the one server that most phases use. Measured for each server: does it start,
   answer and find dependencies without network?
5. **Skill and memory proposals.**
6. **MCP**: stdio as workers, then HTTP and web reads through the allow-list.
7. **Extension tools** in the phase's sandbox.
8. **Web, forge, debug adapters**, each on its own and each only if somebody needs it.
9. **The default** (section 6).

Slice 1 can come first because it withholds what slice 2 learns to place. Two things stay open until slice 2: the probe
("shown" is what `posture()` checks today, `production.rs:852-857`) and the `git` that omp itself runs. So slice 1 records
`omp-confined` by today's rule, and judge feedback waits for slice 2 (question 5).

## 6. Migration to full confinement as the default

| Step | A phase without the key | Record | Judge feedback kept? |
|---|---|---|---|
| Today and slices 1 to 8 | runs as before | `partly-confined`, with the names | no |
| Notice, from slice 2 | the same, and the run prints which entries it would lose | the same | no |
| User opts in: `sv_adw_confinement full` in his own config | runs as `full` | `omp-confined`, or refused | under ADR 0053 |
| Default changes | runs as `full` | the same | under ADR 0053 |
| After it, `confinement = "partial"` | runs as before, if the user authorized it | `partly-confined` | no |

**When the default may change.** All of these hold: slices 1 to 4 and MCP over stdio are on `omp2`; the notice was in at
least one release; the workflows of this repository and one of each kind the owner names run under `full`, on Linux and on
macOS; no `outside` entry is untraced. The owner decides it. A date alone does not.

**What stays compatible**

- An old file keeps its meaning until the default changes. Its state stays truthful the whole time.
- `partial` exists from slice 1, so that a file can state the old behaviour before the change. It grants nothing and never
  satisfies isolation. Together with a `requires` that needs isolation, or with `needs`, it is an error when the file
  loads.
- The project cannot weaken the user: with `sv_adw_confinement full`, `partial` needs the user's authorization for this
  text of the workflow, like an external agent. The project's own configuration cannot set the convar.
- The start record of a run stores the effective value for each phase. A resume uses that value and not today's default.
  A journal without it is an old run: its phases without the key stay partial.
- No old record is rewritten or promoted. An old `partly-confined` stays that.
- An omp from before slice 1 refuses a file with the key, and does not ignore it.

**What changes for users.** At the default change an agent phase loses the user's MCP servers and extensions unless it
lists them. That is the intended break, and the notice has named each of them before. In slice 2 a phase with
`requires.write` or `needs` loses web tools and extensions without a guard, and is refused when a guard needs more than
a guard host has. It would otherwise have to be recorded
`partly-confined`, and then its own requirement refuses it. This break is earlier and smaller; question 1 below asks for
it.

In this repository `.omp/workflows/g1*.toml` have only commands and do not change. `verify.toml` has one review phase and
`docs/research/adw-on-eval/greet-files.toml` has agent phases that only write files. All three should run under `full`
without an edit; slice 1 checks that.

## 7. Texts for the ADRs

Proposed text for the owner. Nothing is applied. His words are the quotation at the top; everything else is the
drafter's.

### ADR 0053, D6-G13 item 11, "How confinement is decided and recorded"

> *Full confinement is requested on its own* (added 2026-12-29). A phase asks for it with `confinement = "full"`. The key
> grants no right and implies no `requires`. A phase that cannot be fully confined is refused before the first phase, and
> never runs with less. A phase without the key keeps its behaviour for now, is recorded `partly-confined`, and keeps no
> feedback.
>
> *What is inside.* The host gives every way in which a phase can act one place: in the sandbox, held to the sandbox's
> rules by host code, internal to the session, broker, withheld, or outside. One entry that is outside, or that has no
> place, makes the phase `partly-confined`. The composed session is compared with this plan before the first model
> request, and a difference stops the phase.
>
> *A broker* counts as inside only when its operations are a closed set of typed requests, its scope is fixed before the
> phase and named in the record, the host checks every request against it, it starts no program outside the sandbox, and
> it can reach neither the evidence store nor its key. A broker that lacks one of these is outside.
>
> *Reads.* A fully confined phase cannot read with any tool what the sandbox denies to its commands. Until that is built
> for a phase, the protection "access-controlled" counts as missing for it, whatever its recorded value.
>
> *Unchanged.* `OmpConfined` alone counts. `partly-confined` never satisfies a policy that requires full confinement. Old
> records are never promoted. Every other rule of retention holds. Overrides stay disabled.

The paragraph on brokers needs its own confirmation, because the text in force says "no capability reaches outside".
Without it a phase with a broker is recorded `partly-confined`, and everything else here still works.

### ADR 0006

> ### Amendment (2026-12-29): capability brokers for confined phases
>
> A broker is host authority that a confined phase uses through one typed request. It is host code, bounded like every
> stream that crosses back, and it never lets the stub choose a command, a path or an address outside a scope that the
> host fixed before the phase. The set of brokers is closed: adding one amends this record. The first are `skills`,
> `memory` and `mcp`. The eval parent bridge keeps its own rules; in a fully confined phase the host withholds
> `__agent__` and `__workpool__` until a child session inherits the plan of its parent.
>
> A guard is never left out to reach confinement. An extension with a mandatory guard runs in a sandbox with no right but
> to answer its hooks. If it needs more, the phase is refused (rule 7 stays as it is).

### ADR 0052

> D9, added 2026-12-29: a phase with `confinement = "full"` is never given to a delegated executor or a remote runner
> whose boundary omp has not verified. `NativeOmp` is the only executor for it today.

### ADR 0028

> Added 2026-12-29: in a fully confined phase the omp process sends no request for a tool, except through the allow-list
> of the sandbox or a broker. The commands of `bash` keep the scoped network of this record.

`docs/adr/STATUS.md` and `TASKS.md` get a row for each accepted text and for slices 1 to 9.

## 8. Regression tests

The tests run a real `omp` in `crates/e2e/tests/adw_host_reach_tests.rs`, where the helpers and the scripted model exist,
unless a crate is named. Each test of an absence has a control that finds the thing. At least one gate turns a missing
sandbox into a failure (`OMP_REQUIRE_LIVE_BUBBLEWRAP=1`). Each runs on Linux and macOS.

| Slice | Test | Shows | Control |
|---|---|---|---|
| 1 | `full_confinement_needs_no_requires` | a phase with the key alone is `omp-confined`, and no MCP server, language server or direnv started | the same phase without the key starts all three and is `partly-confined` |
| 1 | `full_confinement_grants_nothing` | the sandbox policy and the posture are equal with and without the key | a `needs.write` changes them |
| 1 | `a_full_phase_sends_no_request_from_the_host` | web tools, a read of an address, `ssh://` and `issue://` send nothing with a scoped network | the ordinary phase sends |
| 1 | `a_full_phase_reads_nothing_the_sandbox_denies` | `read`, `grep`, `glob` and `ast_grep` refuse a denied file, also through a link and after a swap | an allowed file beside it; the ordinary phase reads both |
| 1 | `a_withheld_capability_is_named_where_it_matters` | run output, record and the tool's answer name the same entry and reason | an entry that is not installed is not listed |
| 1 | `a_full_phase_without_a_sandbox_stops_before_any_model_request` | sandbox off, `bwrap` missing: refusal, no request, no weaker run | with the sandbox it runs |
| 1 | `a_guard_is_never_dropped_for_confinement` | an extension with a guard refuses the phase (slice 1), or judges its calls (slice 2) | an extension that only observes is withheld and named |
| 1 | `an_external_agent_cannot_be_fully_confined`, `remote_preferred_keeps_a_full_phase_here` | load error; local run | without the key: today's behaviour |
| 1 | in `omp-driver`: unknown value, `partial` with `requires` | load errors that name the phase | the valid forms load |
| 1 | `an_ordinary_phase_is_unchanged` | every existing test of the file still passes, with its assertions | none |
| 2 | in `omp-envd`: `every_way_out_has_a_place` | each family, DATA and CONTROL capability, scheme and helper has one, and an unknown name is `outside` | a test entry that is `outside` changes the value |
| 2 | `requires_write_claims_no_more_than_it_holds` | with `requires.write` an extension cannot start a debug adapter, write `.git` or send HTTP | the ordinary phase can |
| 2 | `a_composition_that_differs_from_its_plan_sends_no_model_request` | an injected extra server stops the phase with `drift` | the plan without it runs |
| 2 | `a_guard_host_has_no_other_right` | file, network, process and schedule requests of the guard are refused, and its verdict still holds | the ordinary host has them |
| 2 | `a_lost_guard_refuses_and_does_not_unconfine` | after the host is killed, covered calls are refused; the record keeps its value | uncovered calls run |
| 2 | property test: same inputs in any order give the same plan; removing a capability never makes the value worse | determinism | a mutated table fails it |
| 3 | in `omp-driver`: `uses` without `full`, or with an unknown name | load errors that name the phase | the valid forms load |
| 3 | `an_agent_of_a_full_phase_has_its_limits`, `a_cell_cannot_start_an_agent_past_the_plan` | the child and the cell have no way out that the parent lacks | allowed work succeeds |
| 4 | `a_confined_language_server_answers_and_reaches_nothing` | diagnostics arrive; its write, connection and command attempts fail | the ordinary server's attempts succeed |
| 5 | `a_skill_proposal_is_no_skill_until_the_user_accepts_it` | no session loads it; a changed one is not accepted; no path or link leaves the place | an accepted one loads |
| 6 | `an_mcp_worker_has_only_its_approved_scope`, `an_mcp_broker_follows_no_redirect` | undeclared variable, file, host and new tool are refused | declared ones work |
| 9 | `a_resumed_run_keeps_the_default_it_started_with`, `a_project_cannot_choose_partial_for_the_user` | no change on resume; a refusal without authorization | a new run uses the new default |
| all | in `omp-journal`: `old_dispatch_records_read_unchanged` | records without the new fields keep value and digest, and none is promoted | a new record holds them |
| all | in the retention suite: `a_partly_confined_dispatch_keeps_no_feedback` | also with an empty list | a full phase under slice 2 keeps it |
| all | overrides | the existing tests that no override is honoured stay as they are | none |

`an_agent_phase_is_confined_only_when_nothing_runs_beside_its_sandbox` skips where extension hosts cannot run, and does
not look for an extension host. Slice 2 adds that check and keeps its other assertions.

## 9. Questions for the owner

1. **A phase with `requires.write` runs extensions and web tools beside the sandbox today. What happens to it in
   slice 2?**
   - A: it gets the same limits as a full phase, and the run names what it lost. Its record becomes true.
   - B: it keeps them and is recorded `partly-confined`. Its own requirement then refuses it, so such workflows stop.
   - Recommendation: A.
2. **Can a phase that uses a broker count as `omp-confined`?**
   - A: yes, when the broker meets the eight conditions, and ADR 0053 gets the text above.
   - B: no. It stays `partly-confined` and keeps no feedback; workers are not affected.
   - Recommendation: A for `skills`, `memory` and web reads through the allow-list. For MCP over HTTP decide when slice 6 is
     designed, because the other end acts on its own.
3. **Does a skill or memory entry from a confined phase wait for your acceptance?**
   - A: yes, as a proposal.
   - B: it is written at once after the approval of the workflow.
   - Recommendation: A. The approval covers the workflow and not a text that a model writes later.
4. **After the default changes, may a workflow still say `confinement = "partial"`?**
   - A: yes, with your authorization for that workflow text.
   - B: no, `partial` is removed.
   - Recommendation: A at first, and B once the notice shows no workflow that needs it.
5. **Must feedback retention wait for slice 2?**
   - A: yes.
   - B: it ships before, on the value that is recorded today.
   - Recommendation: A. A judged run always has a review phase, and until then such a phase can read the store with `read`
     and can run extension hosts while its record says `omp-confined`.
