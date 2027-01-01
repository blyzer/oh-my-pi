# Full confinement for agent phases

Status: 2026-12-30. Design only; nothing here is built or released for building. The owner answered four questions on
2026-12-29, then one on resuming runs, and four follow-ups on 2026-12-30; his words are in section 9 and are carried
through every section. Signing is not designed here: it is the mechanism of
`docs/research/adr0053-option-d-design-2026-12-27.md` ("the option D file", read at revision 15, `fd047692e2`). An
independent review failed its revision 14, which brought the approval ledger; revision 15 answers that review and nobody
has reviewed it. The code was
read on `omp2` at `c02070e713`, the branch `feat/adw-phase-grants` at `ed52095106`, `fix/guard-gaps` at `af123eb63d` and
`feat/adr0053-retention` at `0eb91ff7da`. Line numbers are those of `omp2` unless a branch is named. No test was run for
this note. A line marked **(read)** is a conclusion from the source that no test has shown yet. The owner's decision of
the day, verbatim:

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
- Such a phase loses only what cannot meet its policy. Mandatory guards stay, and so does everything that is shown to be
  confined or that an approved broker does. The run names each thing that it withheld.
- Capabilities come back one at a time: as a program inside the phase's sandbox (a worker), or as a small piece of host
  code with a fixed scope (a broker). Three brokers are approved: `skills`, `memory` and `web-read`.
- What a confined phase writes as a skill or a memory is a proposal. No other session sees it before the user accepts it
  with a signature from a hardware authenticator.
- `partial` is a transition: the workflow lists its exceptions, the user permits exactly those with such a signature, for
  24 hours unless he chooses otherwise and for 30 days at most. The list of possible exceptions shrinks with each slice.
- omp cannot check such signatures yet. Until the keys and the registry of the option D file are built, `partial` does not
  exist; accepting skills and memory needs its approval ledger too. Full confinement itself, working memory, web reads and
  the workers do not wait for them.
- At first a `partial` permission ends with the program that asked for it, so each run and each resume needs a signature.
- Whether a run may go on is one question and what its record proves is another. A phase that requires full confinement is
  never resumed past without proof, and an old `omp-confined` of an agent phase is no proof.
- `omp2` records `omp-confined` too often **(read)**. The branch `feat/adr0053-retention` corrects most of it. See "What
  `omp-confined` claims too much".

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

On `omp2` the record of a phase with `requires.write` alone says `omp-confined`, although:

1. the user's extension hosts run, with the ways out above;
2. web tools and reads of addresses send requests that the sandbox's allow-list never sees;
3. the file tools read what the sandbox denies to `bash`.

With `requires.network` point 2 is closed; 1 and 3 stay.

**What `feat/adr0053-retention` does (commit `0eb91ff7da`, not on `omp2`).**

- *Points 1 and 2 are recorded.* A phase with a requirement or a grant is `partly-confined` when the user has an extension
  host, or when its network is not bounded, and the record names both (`beside_confined`, `production.rs:402` there;
  `confinement`, `:1289`). So a phase with only `requires.write` is always `partly-confined`. It loses no capability and
  still starts, because `holds_requirement` (`:1251`) accepts that state for a phase that is composed confined. Its run
  keeps no judge feedback.
- *Such a passed phase can no longer be resumed past.* `unproven_pass` (`recover.rs:259` there) asks for `omp-confined`
  from every passed phase with an isolating `requires`. A resume of the run stops with "Start a new run", and a resume of
  a run that finished as accepted reports it as blocked with exit code 1 (`recover.rs:113-125`). A phase with only `needs`
    is not asked. Old journals are not changed by any slice here: such a run has to start again.
- *An `omp-confined` that `omp2` wrote still passes there.* `unproven_pass` reads the word and not how it was derived, so
  an older record with the errors above counts as proof. "Resume and earlier runs" in section 2 closes that.
- *Point 3 is closed for the run directory.* The file tools refuse `<data>/adw/runs` (`crates/envd/src/read_guard.rs`
  there), so they cannot read the evidence store.
- *Point 3 is open for the rest* **(read)**. The guard covers that one directory. The file tools still read the credential
  store and the paths of `sv_sandbox_read_deny`, and `beside_confined` does not name that. A phase with a bounded network
  and no extension is recorded `omp-confined` all the same. Slice 1 closes it for a full phase, slice 2 for every other
  one.

## 2. The key

```toml
[[phase]]
name = "review-plan"
kind = "agent"
prompt = "..."
confinement = "full"     # asks for a boundary; grants nothing
uses = ["web-read"]      # from slice 3: capabilities that must be there, in their confined form
```

A phase in the transition (slice 9b) says instead:

```toml
confinement = "partial"
exceptions = ["mcp:files", "web-search"]   # these and nothing else may act beside the sandbox
```

**Five keys, five questions.** None implies another.

| Key | Question | Effect |
|---|---|---|
| `requires` | how strict must the host's sandbox settings be? | refuses a host that permits more |
| `needs` (branch) | what may the sandbox open for this phase? | widens it, after one approval |
| `confinement` | may anything act beside the sandbox? | withholds what does |
| `uses` | which confined capability must be present? | declares it, or refuses the run |
| `exceptions` | what may still act beside the sandbox for now? | only with `partial`, and only with the user's signed permission |

**Why not in `requires`.** `Requirement` does not reject unknown fields (`crates/adw/src/profile.rs:104-112`), so an older
omp would ignore `requires.confinement` in silence. `FilePhase` does reject them
(`crates/driver/src/adw/definition.rs:418`), so an older omp refuses the file. Also, `requires.write = "read-only"`
refuses the default host, which permits workspace writes. A read-only phase therefore has to write
`requires.write = "workspace-write"` today, which reads like a request for write access.

**One rule for what a phase loses** (answer 1). A phase loses a capability only when the capability cannot meet the
phase's policy. The rule looks at the policy and the capability, and never at `requires.write`:

| Phase | Policy | Loses |
|---|---|---|
| `confinement = "full"` | full | what has no confined form |
| `requires.write`, `requires.network` or `needs`, without the key | full, because it asks for a boundary | the same |
| `confinement = "partial"` | full, except the permitted entries | what has no confined form and is no exception |
| none of these, until the default changes | the old behaviour | nothing; recorded `partly-confined` |

The last row is the drafter's reading of two sentences together: "Apply this rule regardless of whether requires.write is
declared" and "Preserve existing workflows temporarily". Declaring `requires.write` neither protects a capability nor
costs one that a full phase would keep. Nothing is granted to reach confinement: no allowed host, no path, no approval.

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
| `broker(id)` | one of the brokers that ADR 0053 names, meeting the conditions in section 3 | yes |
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
- From slice 2 a phase with an isolating `requires` has nothing `outside`, so it is `omp-confined` again and its run can be
  resumed. The acceptance of `partly-confined` in `holds_requirement` on the retention branch then goes away: a
  requirement is met by `omp-confined` alone.

### Refusals and diagnostics

A full phase that cannot be confined is refused in the preflight, before the first phase runs. It never runs with less.
The journal gets a `CapabilityRefusal` with `enforced_by = "host"`, so a resume can try again once the cause is gone.

| Cause | `capability` / `target` | Text |
|---|---|---|
| Sandbox off or not built | `sandbox` / cause | phase `plan` asks for full confinement, and omp has no sandbox here (*cause*); then the existing advice for that cause |
| Remote policy | `isolation` / `unverified-external` | the existing text (`crates/driver/src/refusal.rs:40`) |
| Guard cannot run confined | `confinement` / `extension:ID` | extension `ID` checks tool calls and needs `env.net`, which a fully confined phase does not have. omp does not run the phase without the check. Disable the extension yourself if you do not want it. |
| `uses` names what has no confined form here | `confinement` / `lsp` | phase `plan` uses `lsp`, and omp has no confined form of it on this system |
| Composition differs from the plan | `confinement` / `drift:NAME` | omp found `NAME` beside the sandbox and stopped the phase before any model request. This is a defect in omp. |
| Exception without a valid signed permission | `partial-confinement` / the entry | see "Partial confinement" |

No refusal and no error path changes `full` into `partial`. Only an edit of the workflow does.
**What was withheld is said twice.** Before the first phase the run prints one line for each full phase, with only those
entries that this user has configured or installed:

```
plan: full confinement; not available: language server rust-analyzer, MCP server files, extension notes
```

The dispatch record keeps the same list. A call of a withheld tool, also through `dyn`, answers with the reason and not
with "unknown tool":

```
`lsp` is not available: this phase is fully confined, and omp cannot run language servers in its sandbox yet.
`read https://…` is not available: declare uses = ["web-read"] in the workflow.
```

The prompt of the phase gets the same list once, so that the model does not spend turns on it.

**Record.** `PhaseDispatch` gains four optional fields that are skipped when empty: `rules` (the version of the plan that
derived the state), `withheld` (name and reason), `brokers` (id, version of the contract, digest of the scope) and
`authorization` (the digest of the signed request that allowed `partial`). `confinement` keeps its five values. An old record
without the fields says nothing about them.

### Resume and earlier runs

The owner: "Separate resumption eligibility from confinement certification." So there are two functions, and neither calls
the other's result its own:

- **Certified** is a fact about one recorded attempt. A `code` or `verification` attempt is certified by `omp-confined`. An
  `agent` or `review` attempt needs `omp-confined` and a `rules` version that this omp accepts. Without `rules` it was
  derived by the old rule, which missed extension hosts, web requests or file reads (section 1), so it is unverifiable.
  When a rule turns out to be wrong, its version is taken off the accepted list.
- **May resume** is a decision about the run, for each phase that passed:

| What the workflow asks of the passed phase | Its record | Resume |
|---|---|---|
| full confinement: `full`, an isolating `requires`, or `needs` | certified | goes on |
| the same | anything else, also an old `omp-confined` without `rules` | stops: safe replay where it exists, else "start a new run" |
| `partial`, with a permission that is valid now | `partly-confined`, and names nothing but the permitted exceptions | goes on; the record stays as it is |
| `partial` | no valid permission, another name, `unconfined` or unverified | stops |
| nothing, before the default changes | `partly-confined`, no confinement recorded, or `unverified-external` | goes on when every authorization that the phase needs is valid now; the record stays as it is |
| nothing, before the default changes | `unconfined` | question 3 in section 10 |
| nothing, after the default changed | anything but certified | stops, unless the user permits that one run (below) |

- **Ordinary runs in the transition** (answer 9). An ordinary phase asks for no confinement, so its policy permits partial
  and unverified confinement. The "required authorization" is read as what such a phase needs to run at all: a trusted
  workspace, the user's row for an external agent, an approval of `needs`. Each is read again at the resume. One that has
  expired or was revoked stops it, also when it was valid at the start. No signature is asked for, because the phase gets
  nothing that it does not have today. The run gains no feedback, no override and no better record.
- **The same for every run.** There is no exception for a run from before a slice. Its records stay byte for byte;
  omp only stops believing what it cannot verify. A finished run is not opened again. When it was accepted and a phase that
  requires full confinement is not certified, `omp adw resume` reports that and exits with 1, as on the retention branch.
- **An old workflow text.** The digest must match, so an old file cannot gain `partial` for its old run. After the default
  changed, the user can permit one run instead: `omp adw resume RUN --partial` shows the names in its records and asks for a
  signature over the run, the text, the phases and those names, with the same limits. This is refused for a phase that
  requires full confinement.
- **What a resume never does.** It does not raise a state. It does not make a run eligible for judge feedback or an
  override. It moves no retention limit. It revives no authorization that expired or was revoked, and no approval of an
  earlier attempt. Each of these is read again as it stands now.
- Every other place that reads the word uses "certified" as well: whether an interrupted attempt had no effect
  (`had_no_effect`), and whether the evidence store is open to a run (`wholly_confined` on the retention branch).

**Safe checkpoint replay** starts again at the earliest affected phase. It does not exist, and the data for it is not
recorded: `RunStart.input_digest` is the digest of nothing in version 1 (`crates/journal/src/runlog.rs`), a dispatch names
versions of its inputs and no digest of artifacts, and no state of the workspace is kept. Until slice 12 is built, every
"stops" above means a new run. The design:

- *Affected* are the first phase in order that is not certified, and every phase dispatched after it, because all of them
  share one workspace.
- *All of this must hold,* checked before the first new dispatch:

  | What | Check |
  |---|---|
  | Inputs | run inputs and the outputs of the earlier phases have the recorded digests |
  | Artifacts | the workspace state from before the first affected phase was kept, and its digest matches |
  | Dependencies | every earlier phase passed and is certified; workflow digest, model route and approvals of `needs` are unchanged and valid |
  | Side effects | no affected attempt declared an external effect, unless its reconciler says that it did not happen; each name in `unconfined_programs` is known to have had no effect |

- The last check fails for an MCP server or an extension host that ran, because nothing shows what it did. So replay helps
  mostly after a phase that was confined and not provably so. The others need a new run.
- Replay does not touch the user's workspace before all checks passed, and says what it will reset. Work that the user did
  there since then makes the check of the artifacts fail.
- The affected phases get new attempts. The old records stay, a typed `replay` record names the reason and the first
  affected phase, and no old verdict, approval or evidence counts for a new attempt. The retention limit of the run stays.

## 3. Each capability

A **worker** is a program that omp starts through the exec sandbox of the phase, never with wider rules. A **broker** is
host code that does one kind of operation for the phase. The owner approved three (answer 2): `skills`, `memory` and
`web-read`. An operation of a broker counts as confined only when all of this holds:

1. *Typed contract.* The requests are a closed, versioned set of types. An unknown type or field is refused. No request
   names a command, or a path or address outside the scope.
2. *Declared.* The phase lists the broker in `uses`. The plan fixes its scope before the first model request, and the
   dispatch record names broker, version and scope.
3. *Deterministic authorization.* The decision depends on the request, the fixed scope and facts that the host checked
   itself. No model and no earlier answer takes part.
4. *Checked where it is used.* Every request is judged, each redirect, resolved path and resolved address included. What
   was judged is what is opened: the address that was checked is the address that is connected.
5. *Bounded.* Each phase has a limit on size, time and number of operations (ADR 0006).
6. *Fail closed.* An error, a timeout, a lost broker or a policy that cannot be read refuses the request. Nothing tries
   another way.
7. *No secret crosses.* Credentials stay in the host, and no answer, error or log carries one. The three brokers use none.
8. *No program* starts outside the sandbox.
9. *Nothing lasts or leaks.* It cannot reach omp's configuration, grants, evidence store or keys, and it writes nothing
   that another session reads.
10. *Tested.* A test tries to leave the scope in each way that points 1 to 9 name, and a control succeeds inside it.

A broker that misses one point is `outside`. A new broker counts only after the owner approved it by name.

| Capability | Form under full confinement | Scope and how omp verifies it | Until then |
|---|---|---|---|
| `bash`, `hub` commands | sandbox (exists) | the sandbox's own refusals | available |
| File changes | held (exists) | `WriteBoundary` asks the sandbox's path rules | available |
| File reads and searches | held (slice 1) | the same rules, asked for reads, on the opened file | slice 1 needs it |
| Hooks of plugins | sandbox (exists) | run by the exec host | available |
| `ask`, `todo`, `think`, `goal`, `yield`, `checkpoint` | internal | no program and no address; the checkpoint restore is held already | available |
| `hub` messages | internal | only sessions of the same run; the target is checked by run id | only its own sessions |
| Guards of extensions | worker (slice 2) | see below | phase refused |
| Other extensions | worker (slice 8) | kept when every right that they declare has a confined form; their DATA requests go through the phase's sandbox and held writers; no direct project write; no schedules | "extension `ID` is not loaded in a fully confined phase" |
| Python cells | sandbox, with a reduced bridge (slice 3) | the bridge withholds `__agent__`, `__workpool__` and the helpers of extensions by name; ADR 0006 provides for that | "Python cells can start agents outside the sandbox" |
| `task` | child session with the parent's plan (slice 3) | child plan is the parent's or less; the child's composition is checked against it | "agents that a phase starts are not confined yet" |
| Language servers, also after an edit | worker (slice 4) | reads the project; writes only a scratch directory; no network; a clean environment; edits come back as data and go through the held writer; `workspace/executeCommand` is refused | "omp cannot run language servers in its sandbox yet" |
| Skill writers | broker `skills` (slice 5b) | a proposal, see below | "declare uses = ["skills"]"; before slice 5b "omp cannot check a signed acceptance yet, so it keeps no skill from a phase" |
| Memory writers | broker `memory` (slice 5a, proposals 5b) | working memory of the phase and proposals, see below | the same for memory |
| Memory reads | internal | the project's accepted memory and the phase's own working memory | available |
| `read` of a web address | broker `web-read` (slice 6) | the network policy of the phase's sandbox, see below | "use `bash`; its requests pass the sandbox's allow-list" |
| HTTP for extensions | with extensions (slice 8) | the same path as `web-read` | extension not loaded |
| MCP, stdio | worker, one for each server (slice 7) | the server's program, arguments and files in the approval; only its declared variables; network only through `needs.network` | "MCP server `NAME` runs outside the sandbox" |
| MCP, HTTP | broker `mcp`, prepared and not approved | see "Prepared for LSP and MCP" | the same |
| Web search, image generation | broker, not approved | would have to name the user's provider; the text leaves the machine | "sends requests that the sandbox does not see" |
| `forge`, `ci`, `issue://`, `pr://` | broker, not approved | would have to hold to the project's own repository, reads first | the same |
| Debug adapters | worker (after the default), not measured | whether a debugger works in the sandbox on Linux and macOS is unknown | "omp cannot run debuggers in its sandbox yet" |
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
- An extension without a guard is withheld and named, unless every right that it declares has a confined form (slice 8).

### Skills and memory

A skill is text that later sessions follow, also sessions without confinement, and a memory entry comes back through
recall. A phase that writes one directly could so act outside the sandbox later. So there are two places (answer 3):

**Working memory** belongs to one attempt of one phase. The phase can store and recall there without asking. It lives in
the omp process, has a size limit, and is gone when the attempt ends. A retry, the next phase and every other session
start without it.

**A proposal** is what the phase wants to keep. It goes through these states, and no step is skipped:

| State | What happens |
|---|---|
| proposed | One typed request: create, replace or remove one skill by name, or add one memory entry. There is no path. |
| validated | The host checks name, size, encoding and header, and that no skill written by the user has that name. The header has `name` and `description` and nothing else: `allowed-tools`, hooks, commands and extra files are refused. A proposal that fails is refused at once, with the reason. |
| accepted | The user sees source, scope, the version that it replaces and the whole new text on a trusted confirmation path, and signs one proposal at a time ("Signed authorization" below). An answer at a terminal is not enough. No model, workflow, project file, setting or approval of the workflow accepts one. |
| promoted | omp checks that the version to replace is still the current one. The approval ledger checks the signature, records it as used and says "granted". Only then omp writes the new version. Only sessions that start later see it. After a crash between the two the signature is spent and nothing was promoted; the user signs again. |
| dropped, expired or rolled back | No session loads it. |

Without the signing mechanism there is no accepted state. Then omp keeps no proposal at all: a text that nobody can accept
would only lie there. `uses = ["skills"]` is refused in the preflight: "omp cannot check a signed acceptance yet, so it
keeps no skill from a phase". `uses = ["memory"]` gives the working memory, and a request to keep an entry gets the same
answer.

- **Loading.** The signature and what it covers stay beside each version. A session loads a version only when the signature
  is valid for this text, name, scope and host, and its key was not revoked. Otherwise the session names the skill and
  goes on without it. No ledger is asked for this. It shows that a person signed this text, and not that it is the newest
  one or still wanted: a program of the user outside a sandbox can put back an older version, a removed one, or one whose
  acceptance he broke off after signing. Such a program can also write a skill as the user's own file, which carries no
  signature. After a restore or a new installation of the ledger the host gets a new id (L-13 there), and every accepted
  skill has to be accepted again.
- **Provenance.** Each proposal and each version keeps run, workflow digest, phase, attempt, model, time, digest, the
  version that it replaces, and which key accepted it when. A session that loads the skill can show this.
- **Versioning.** A replacement names the digest that it is based on. If the current version is another one, the user is
  asked again. Today an update replaces the file, and its `revision` counts from zero in each process
  (`crates/envd/src/managed_skills.rs:79`, `:150-159`), so the versions need a store of their own.
- **Scope.** The default is this project. All projects is a separate choice in the signed request. Today the managed skills
  are one root for the user's profile (`managed_skills.rs:60`).
- **Old versions** (answer 8). A replaced version stays for 30 days after it was replaced, and is gone at that instant; a
  setting can shorten this and not lengthen it, and the user can delete one earlier. Then its text goes, and its
  provenance, digest, place in the row of versions and the record of each rollback stay. Loading or restoring a version
  starts no new period for the others.
- **Rollback.** To bring back an older text is to accept it again, so it needs a signature of its own over both versions.
  It writes a new version that names the old one. It brings back the text and nothing else: no permission, approval or
  exception that was valid at that time. A version whose key was revoked cannot come back. To remove a skill or an entry
  takes authority away, so one explicit command of the user is enough, also when a phase proposed it. Memory that omp derived from a removed or rolled-back entry
  goes with it, so derived entries must name their sources. Whether they do was not traced; if not, an entry from a
  proposal stays out of consolidation.
- **The user's own files.** omp deletes only versions in its own store. A skill that the user wrote, copied or edited is his:
  omp neither replaces nor deletes it, and when a promoted skill was edited by hand, it says so and leaves it alone.
- **Retention.** A proposal can repeat judge feedback that the phase got for a retry. So its text lies sealed with the
  run's evidence, under the same limit, purge and conditions (ADR 0053, D6-G13 item 11). A run that may keep no feedback
  keeps no proposal either: the request is refused with that reason, and working memory still works. The store of versions
  is not a second evidence store: it gets the accepted text and no sealed object, bundle or feedback, a version that names
  a run keeps none of its evidence, and no date of the run moves. A proposal that repeats a passage of the run's stored
  feedback word for word is refused. A paraphrase is not found; the confirmation says so, and that no check for secrets
  was made.
- **No execution right.** Acceptance makes a text readable and nothing else. It is a row of its own kind and never counts
  as workspace trust, a hook approval, `needs`, `uses` or an exception. A command that the skill suggests is judged in each
  session like any other. Nothing uses `allowed-tools` today beyond checking it (`crates/driver/src/discovery/skills.rs:877`,
  `:937`); when something does, it must not apply to a promoted skill.
- **Automatic writes.** Autolearn uses the same broker in a full phase, or is off. So does the automatic retention of
  memory, for which no caller was found outside its crate's tests.

### Reads of the web

`web-read` fetches one address for the phase. It has no list of its own:

- *Policy.* Each request goes through the proxy of the phase's sandbox, so `bash` and the broker have one allow-list: the
  user's settings and an approved `needs.network`. Declaring `web-read` opens no host. With a disabled network the run is
  refused in the preflight.
- *Destination.* The proxy already refuses a host outside the list and a name when any of its addresses is private or
  local, and it connects to the addresses that it checked (`crates/envd/src/sandbox_proxy.rs:687`, `:756`, `:776`).
- *Redirects.* The client follows none by itself. Each target is a new request with the same checks, at most ten, and never
  from `https` to `http`.
- *Contract.* `GET` of an `http` or `https` address without user name or password. No cookie, no credential, no header from
  the model. Size and time are limited.
- *Cache.* The answer goes into a cache of the phase. The cache for documents that `read` uses today is shared by all of
  the user's sessions (`crates/envd/src/document_cache.rs:22-41`), so this phase must not write there.

An address can carry text to an allowed host, as a command in the sandbox can. The allow-list decides who gets it.

### Prepared for LSP and MCP

Both use the same frame, and neither gets trust as a whole:

- The unit is one server and one operation. The plan pins the program or origin, the list of tools and the digest of their
  schemas. A tool or method that appears later is `outside` and is refused.
- What a server sends is data. A request that it makes (`workspace/applyEdit`, `workspace/executeCommand`, sampling, a
  file root) is a typed request to the host with its own place in the plan. Edits go through the held writer. The others
  are refused until somebody designs them.
- A server that runs in the phase's sandbox is a worker and counts as `sandbox`. A server on another machine needs the
  broker `mcp`, which is not approved. Until the owner approves it, it is withheld or an exception.
- Conditions 1 to 10 apply to each operation, so an approval of one server says nothing about another.

### `uses`

The names are `"lsp"`, `"eval"`, `"task"`, `"skills"`, `"memory"`, `"web-read"`, `"mcp:NAME"` and `"extension:ID"`. An unknown
name is an error when the file loads. A name that has no confined form on this host refuses the run in the preflight, so a
phase never loses in silence what it depends on.

| Kind | Without a declaration | With one |
|---|---|---|
| Workers that open nothing new: `lsp`, `eval`, `task`, extensions whose rights are all confined | present as soon as the confined form exists | required |
| Brokers | withheld; the diagnostic names the key | present in their scope |
| `mcp:NAME` | withheld; the diagnostic names the key | present after the approval |
| Guards | always present | the same |

- `uses` without `confinement` is an error when the file loads, so that nobody reads it as protection.
- `mcp:NAME` runs a program of the user. It joins the approval of the phase-grants branch: one answer for the workflow,
  bound to its digest and to the digest of the server.
- The brokers need no approval of the workflow, because they open nothing. What they keep needs a signed acceptance.

### Partial confinement

`partial` is full confinement with named exceptions (answer 4). Everything that is not named follows the rules above.

- **Explicit.** The workflow lists each exception. An empty list, a wildcard, an unknown name, or `partial` together with an
  isolating `requires` or with `needs` is an error when the file loads. A new MCP server on the machine changes nothing.
- **Authorized by a person**, with a signature (answer 7). `omp adw run` and `omp adw resume` make one signed request for
  the workflow in the preflight and wait. The confirmation shows each phase with its capabilities, its exceptions, what each
  exception can reach, and the end. An answer at a terminal, a row in a file and a run without anybody present give no
  permission.
- **Bound.** The signature covers, for each phase:

  | Field | Value |
  |---|---|
  | host, project and workflow | the host id of the key registry, canonical path, name |
  | effective workflow digest | the file and, for each phase, the values in force: `confinement`, `requires`, `needs`, `uses`, `exceptions`, `executor` |
  | phase | its name |
  | capabilities | the entries of `uses` |
  | exceptions | each name with what stands behind it: program path and digest, origin, or extension and digest |
  | start and end | see the next point |

  Every field must be equal. Today's digest covers the file alone (`WorkflowDefinition::digest`), and the row for external
  agents has no end (`crates/ext/src/external_agent.rs:53-64`), so both parts are new.
- **Time-bounded** (answer 6). 24 hours, unless the user names another time with `--for`; more than 30 days is refused. The
  time starts at the earlier of the request and the grant, and the permission is over at the instant of its end. A clock
  that stands before the start makes it invalid. A start, a restart or a resume moves no end. To go on longer takes a new
  request, a new signature and a new end.
- **Revocable.** The permission ends with the process that asked for it, so to cancel it is to end the run. A material change
  ends it too: when any bound field differs, changing the file back does not bring it back. (A change that is undone before
  omp looks again is not seen.) omp checks the permission, its key and the registry in the preflight, before each
  dispatch and before each use of an exception. When it is over during a phase, omp ends the programs of the exceptions
  and stops the phase. The attempt is then uncertain, and a resume does not repeat it. A permission that outlives its
  process is slice 9c; see "Signed authorization".
- **Refused, and never adapted.** Without a valid permission the run stops in the preflight. The text names the exception,
  the reason (no signing on this omp, no enrolled key, nobody signed, expired, revoked, workflow changed, program changed)
  and the command. There is no weaker way to say yes.
- **Counts for nothing.** The record says `partly-confined` with the exceptions, also when no exception was used. It
  satisfies no policy that asks for full confinement. The run keeps no judge feedback and no proposal, and is eligible for
  no override. What earlier phases stored is removed before the dispatch, as ADR 0053 says already.
- **Resumable.** A resume asks for a signature of its own, with an end of its own; it extends no earlier permission. With it
  the run may go on past such a phase, and the phase stays `partly-confined`.
- **It shrinks.** The names that can be exceptions are a table in omp. When a capability has a confined form on this
  system, one release warns, and the next refuses the exception and names the `uses` entry instead. An old row does not
  bring it back. When the table is empty, `partial` is removed. A mandatory guard, the credential store and the evidence
  store can never be exceptions.

**Limit.** A program that runs as an exception has the user's rights. It cannot sign, so a row that it writes is worth
nothing. It can start a second omp that asks for a signature; the device then shows what that one asks for. It can also
start a changed omp that asks nobody, and it could do harm without that, since it has the user's rights already. Where a
ledger is installed, it can reach its socket and there only ask, cancel or block.

### Signed authorization

This design has no signing and no store of permissions of its own. It uses the option D file: the contract (C-1 to C-9),
the authenticators and the confirmation classes of its section 6, the key registry with its anchor of section 7, and the
approval ledger of section 7a. Its slices S4 (contract, verifier, FIDO2 with a separate device), S5 (registry) and S13
(ledger) build them once for both. None is released, and nothing of them exists.

**None of it has passed a review with the ledger.** A third review passed revision 12, before the ledger. A fourth failed
revision 14, also because it promised more for lasting permissions than an account of its own gives. Revision 15 answers it
and is unreviewed. So what this section and slices 5b, 9b and 9c take from that file can still change, and none of them
should be released before it passed.

**What follows from that file for the user**

- *A common interface* for platform authenticators and security keys is its closed list of authenticator kinds: FIDO2 with
  user verification, and the Apple Secure Enclave with Touch ID behind a signed helper. On Linux no built-in authenticator
  is admitted (it rejects the TPM for this), and Windows is not analysed there.
- *The trusted confirmation path* is its rule C-4: the signature is made on a separate device, or through a signed helper
  that shows what it signs. By the owner's earlier words a security key plugged into the agent's own machine is not enough.
- *A key has to prove that it is a hardware key.* That file admits a kind of key only with an enrolment verifier that is
  specified and tested (T-9). For FIDO2 that is a proof signed by the manufacturer. For the Secure Enclave none is known
  there. None exists today, so no key can be enrolled yet.
- *The ledger* is a small service with an account of its own. An administrator installs it once on each machine and acts
  again at each of its updates. It needs no network. On macOS it perhaps needs a signed build, which omp does not have.
- *No device, no key, or a registry that cannot be read:* no permission and no promotion. *No ledger:* no promotion. Work
  under `full` goes on.

**The kinds of act.** Each kind has its own request with a closed schema and its own name inside the signed bytes, so a
signature for one act never counts for another. The common part is that file's: `host_id`, `freshness`, `key_id`,
`registry_generation`, `issued_at`, `expires_at`. The signing component computes the digest from what it showed.

| Kind | The person sees, and the signature binds | Ends | Used |
|---|---|---|---|
| override (option D file, 10.3) | unchanged | 24 hours at most | once |
| `partial` | the table in "Partial confinement", all phases of one workflow in one request | 24 hours by default, 30 days at most, and with the process that asked (9b) | by each dispatch and exception of that process; in 9c by each run and resume until it ends |
| `promote` | skill or memory entry, name, scope, whole text, digest of the version that it replaces, run, phase, attempt | with the session, minutes at most | once |
| `rollback` | name, scope, whole text that comes back, digests of both versions | the same | once |

**How a used or cancelled signature stays dead.** A program of the user can put back any file that he can write. The owner
answered this for overrides with "a protected, rollback-resistant approval ledger combined with single-use, session-bound
cryptographic challenges" (section 2e there). For the kinds of this file:

- *`promote` and `rollback`* are one session each: the ledger draws the challenge, the person signs, and the ledger checks
  and records the use in one step. The challenge is only in its memory, so an old file or an old state of the ledger
  revives none.
- *`partial`, first form (9b):* the process that runs the workflow draws the challenge, keeps it in memory and checks the
  signature itself. The permission is in that process and in no file, so nothing can be put back. It needs no ledger, and an
  administrator only for the enrolment of the key. The cost is a signature for each run and each resume. A time beyond the end of the process
  has no effect, so the 30 days matter only for a run that takes that long.
- *`partial`, lasting form (9c):* an entry on the ledger's disk, and the entry is the permission. One signature then serves
  many runs until its end. `omp trust --revoke --partial WORKFLOW` cancels it, and says "revoked" only when the ledger has
  written that. The weak point is a machine that is put back to an older state: the older ledger brings a cancelled
  permission back until its end, and nothing notices it.
- *When 9c may come.* For each platform on its own, and only when a restored ledger is noticed there, or when a recovery
  procedure that nobody can skip is specified and tested. On Linux a real TPM counter is a candidate and not tried. On
  macOS nothing was found, so 9b stays the only form there.
- *Whose choice.* The owner chose the ledger for overrides. For `partial` it is question 15 of the option D file, which
  replaces question 2 of this file. That file recommends its option C now and A under the condition above; C is also in
  force until he answers. This design follows it: 9b is C, 9c is A.

**What can ship before the signing mechanism, and what cannot**

| | Slices |
|---|---|
| Does not need a signature | 1 to 4; 5a, working memory; 6, web reads; 7, MCP over stdio with the approval of the phase-grants branch; 8, extension tools; 9a, the user's own opt-in to `full`; 12, safe replay; resuming ordinary runs before the default changes |
| Waits for S4 and S5, a passed review of that file, an enrolment verifier (T-9) and its questions 9 (the first key), 13 (enrolment) and 15 | 9b, `partial` for one process, also for one old run; from 11 only the removal of exceptions |
| Waits for the same without question 15, and for S13 and the questions 2 (may a text go to a separate device) and 14 (a replaced `omp`) | 5b, accepting, versions and rollback. A proposal is a sealed text of the run, so its copy on the device is an export under ADR 0053. A request for `partial` holds names, paths and digests and no such text. |
| Waits for 9b, S13, question 14 and the condition for restored ledgers on that platform | 9c, a `partial` permission that lasts. Nothing else waits for 9c. |
| Waits for 5b and 9b | 10, the change of the default (section 6) |

- Neither waits for what only overrides need: the proven isolation of S2 and S3, the approve command and gate of S6 and S7,
  a scanner, or the answer to RF-10. In the other direction, an enrolled key and a valid permission honor no override; its
  switch and RF-10 stay as they are.
- No interim form ships. A terminal answer, a password, a software key or a test key gives no permission, also behind a flag.

**What this file asked of that one** is in it since revision 14: a closed list of kinds, time limit and single use as
properties of the kind, and a signature that stays valid under a later state of the registry while its key stands.
**What 9b still asks of it**, for its author: S4 has to let the process that runs the workflow draw the challenge and check
the signature for `partial`, because its section 7a now describes only the ledger for this.

## 4. With the branch `feat/adw-phase-grants`

| There | Here |
|---|---|
| `needs.*` widens the sandbox after an approval | unchanged, also in a full phase |
| A granted phase already runs with the confined roster (`production.rs:433` there) | the plan replaces that condition; a grant alone keeps its effect |
| A granted phase is recorded `omp-confined` (`production.rs:1074` there) | the retention branch, which contains this one, records it `partly-confined` with the names; true `omp-confined` from slice 2 |
| `offline` follows `requires.network` only (`:434`) | a full phase is offline in the omp process from slice 1. `needs.network` still opens the host for `bash` |
| One policy for one session, `SandboxGrant` | workers use the same grant and never a wider one |
| Preflight, digest, grants in the start record | `mcp:NAME` joins the same prompt and needs no signature; `partial` has a command and a signed request of its own |
| Refusal with the key to add | the same field names `uses`; it never suggests `partial` |

Order: slice 1 can go before or after that branch. Slices 6, 7 and 9b need it. The text of the branch that a granted phase
"started nothing beside it" is wrong until slice 2, because its extension hosts do start.

## 5. Slices

None is released for building. Each is one pull request, has its tests in section 8, and keeps every earlier test.

1. **The key with the restricted tool set.** `confinement = "full"`; `needs_isolation` takes the phase; the confined
   roster, always offline; held reads; the list of what is withheld, in the run output, the record and the prompt; the
   refusals. The record has `rules` from the start, and a resume asks for it from a phase with the key, so slice 2 can
   withdraw this version if it finds a way out. It loads no extension without a guard. If any extension of the user has a
   guard, or one that omp cannot read, the phase is refused, because the guard host does not exist yet. Nothing changes
   for a phase without the key.
2. **The plan, and one rule for every bounded phase.** The table of places, the check of the composition, the probe, and
   the guard host. Phases with `requires` or `needs` follow the same plan: they lose web tools and the extensions that
   cannot be confined, keep their guards, and get held reads. Closes the debug adapter of an extension and the project
   write of a telemetry extension. Answers the open `git` question. Drops the acceptance of `partly-confined` in
   `holds_requirement`. Extends `rules` and the resume table of section 2 to every agent and review phase, failing
   closed: no replay yet. It needs `fix/guard-gaps` and `feat/adr0053-retention` on `omp2` first.
3. **`uses`, with Python cells and `task`**: the reduced bridge and the child's plan.
4. **Language servers** as workers, first the one server that most phases use. Measured for each server: does it start,
   answer and find dependencies without network?
5. **The broker contract with `memory` and `skills`**, in two pull requests. **5a:** the contract and working memory; what
   would need an acceptance is refused by name. **5b:** proposals, signed acceptance, versions and rollback. 5b waits for
   S4, S5 and S13 of the option D file and for its question 2.
6. **The broker `web-read`.**
7. **MCP over stdio** as workers.
8. **Extension tools** in the phase's sandbox.
9. **The user's choice.** **9a:** his own setting `sv_adw_confinement full`. **9b:** `partial` with exceptions and a signed
   permission that ends with the process that asked. 9b waits for S4 and S5 and not for the ledger. **9c:** a permission
   that lasts, kept by the ledger, for each platform on its own. It waits for S13 and for a restored ledger to be noticed
   there, or for a tested recovery procedure that nobody can skip. It may never come on a platform, and nothing waits for
   it.
10. **The default** (section 6). It waits for 5b and 9b.
11. **Fewer exceptions**: each further worker or broker (MCP over HTTP, web search, forge, debug adapters) on its own, each
    broker after the owner's approval, and each takes its name out of the table of exceptions.
12. **Safe checkpoint replay**: first the digests of inputs and artifacts and the kept workspace state, then the restart.
    It does not depend on slices 3 to 11 and can come any time after slice 2.

A waiting part holds up no later one that does not name it: 6, 7, 8, 9a and 12 go on without 5b, 9b and 9c.

Slice 1 can come first because it withholds what slice 2 learns to place. Two things stay open until slice 2: the probe
("shown" is what `posture()` checks today, `production.rs:852-857`) and the `git` that omp itself runs.

## 6. Migration to full confinement as the default

| Step | An agent phase without any of the keys | Record | Judge feedback kept? |
|---|---|---|---|
| Today and slices 1 to 9 | runs as before | `partly-confined`, with the names | no |
| Notice, from slice 2 | the same, and the run prints which entries it would lose and which key would keep them | the same | no |
| User opts in, from slice 9a: `sv_adw_confinement full` in his own config | runs as `full` | `omp-confined`, or refused | under ADR 0053 |
| Default changes | runs as `full` | the same | under ADR 0053 |
| `confinement = "partial"`, from slice 9b until the table of exceptions is empty | runs with the listed exceptions, while a signed permission is valid | `partly-confined` | no |

**When the default may change.** All of these hold: slices 1 to 8, 9a and 9b are on `omp2`; what 5b and 9b take from the
option D file passed a review; a person enrolled a key and permitted `partial` on real hardware, on Linux and on macOS; the
notice was in at least one release; the workflows of this repository and one of each kind the owner names run under `full`,
on Linux and on macOS; no `outside` entry is untraced. The owner decides it. A date alone does not. The ledger is needed
for this only through 5b: without it no agent phase could save a skill or a lasting memory after the change.

A user without a suitable device can never use `partial`. After the change his workflow runs under `full` or is refused. A
workflow with `partial` that starts without a person present, for example at night, cannot run until 9c exists on that
platform. The notice says both from its first release.

**What stays compatible**

- An old file keeps its meaning until the default changes. Its state stays truthful the whole time.
- After the change nothing falls back. An old file runs as `full` or is refused with the entry that it needs. The user can
  then edit it: a `uses` entry, or `partial` with an exception and a signed permission.
- The project cannot weaken the user: a project file can ask for `partial` and never authorize it, and the project's own
  configuration cannot set `sv_adw_confinement`.
- The start record of a run stores the effective value for each phase. A resume uses that value and not today's default. A
  journal without the value is an old run: its phases without the key keep the old behaviour. Every resume then follows
  the table "Resume and earlier runs" in section 2, old runs included.
- No old record is rewritten or promoted. An old `partly-confined` stays that.
- An omp from before slice 1 refuses a file with the key, and does not ignore it.

**What changes for users**

| When | What |
|---|---|
| Retention branch | A phase with only `requires.write`, or beside a user's extension, is recorded `partly-confined`. A run in which it passed cannot be resumed past it; it has to start again. |
| Slice 2 | Every bounded phase loses web tools and the extensions that cannot be confined, and is refused when a guard needs more than a guard host has. Its new runs are certified and can be resumed. A run from before slice 2 cannot go on past an agent or review phase that requires full confinement, also when its record says `omp-confined`. |
| Before the default changes | An interrupted ordinary run can be resumed as today, when its authorizations are still valid. |
| Default | Every other agent phase loses the same, and the MCP servers that it does not list. The notice has named each of them before. An older ordinary run can be resumed only with a signed permission for that run. |
| Slice 11 | An exception that got a confined form is refused after one release with a warning. |

In this repository `.omp/workflows/g1*.toml` have only commands and do not change. `verify.toml` has one review phase and
`docs/research/adw-on-eval/greet-files.toml` has agent phases that only write files. All three should run under `full`
without an edit; slice 1 checks that.

## 7. Texts for the ADRs

Proposed text for the owner. Nothing is applied. His words are the quotations at the top and in section 9; everything else
is the drafter's.

### ADR 0053, D6-G13 item 11, "How confinement is decided and recorded"

> *Full confinement is requested on its own* (added 2026-12-29). A phase asks for it with `confinement = "full"`. The key
> grants no right and implies no `requires`. A phase that cannot be fully confined is refused before the first phase, and
> never runs with less. A phase without any such request keeps its behaviour for now, is recorded `partly-confined`, and
> keeps no feedback.
>
> *What a phase loses.* OWNER-CONFIRMED (2026-12-29, answer 1): "Disable only capabilities that cannot satisfy the phase's
> confinement policy. Preserve mandatory security guards and capabilities that are demonstrably confined or mediated by an
> approved broker. Apply this rule regardless of whether requires.write is declared. Do not grant additional permissions
> to activate confinement."
>
> *What is inside.* The host gives every way in which a phase can act one place: in the sandbox, held to the sandbox's
> rules by host code, internal to the session, broker, withheld, or outside. One entry that is outside, or that has no
> place, makes the phase `partly-confined`. The composed session is compared with this plan before the first model
> request, and a difference stops the phase.
>
> *Brokers.* OWNER-CONFIRMED (2026-12-29, answer 2): "Allow these three narrowly scoped brokers initially", for skills,
> memory and allow-listed web reads. An operation that a broker does for the phase counts as fully confined when all of
> this holds, and as outside when one point is missing:
>
> 1. the broker is `skills`, `memory` or `web-read`, or one that the owner added to this list by name;
> 2. the phase declared it, and the dispatch record names the broker, the version of its contract and its scope;
> 3. the request is one of a closed set of types, and names no command and nothing outside the scope;
> 4. the host decides from the request, the scope and facts that it checked itself, the same way each time;
> 5. a web request keeps to the network policy of the phase's sandbox, and each redirect and each resolved address is
>    checked before the connection;
> 6. size, time and number of operations are limited;
> 7. every error refuses, and nothing tries another way;
> 8. it starts no program outside the sandbox, passes on no credential, and reaches neither the evidence store nor its key;
> 9. nothing that it writes is visible to another session before a person accepted it with a signature.
>
> LSP and MCP get no exemption from this list. A server in the phase's sandbox counts as the sandbox does.
>
> *Proposals.* A skill or a memory entry that a phase proposes is kept as a text of the run: sealed, with the limit and
> the purge of this item, and not at all when the run may keep no feedback. It leaves the store only when a person accepts
> it with a signature. Versions of accepted texts are no evidence and keep none: "Never extend ADR 0053 evidence retention
> through versioning, restore revoked permissions, or automatically delete independently user-managed skill files."
>
> *Human authorization.* OWNER-CONFIRMED (2026-12-30): "Require cryptographically verified human authorization for partial
> confinement and promotion of agent-generated skills or memory into persistent trusted state. Support platform-native
> hardware-backed authenticators and external security keys through a common interface. Bind authorization to the exact
> operation through a trusted confirmation path. Temporary untrusted phase-local memory does not require individual
> signatures. Fail closed when secure authorization is unavailable." The mechanism is the one for overrides, its approval
> ledger included, with a separate kind of act for each. A signature for one kind counts for no other, and no such
> signature honors an override. A permission for partial confinement ends with the process that asked for it. (Whether the
> ledger later keeps permissions that last is open: question 15 of the option D file.)
>
> *Partial confinement.* OWNER-CONFIRMED (2026-12-29, answer 4): "Permit partial confinement only as an explicit,
> transitional, user-authorized compatibility mode. Bind authorization to the effective workflow digest, phase,
> capabilities and confinement exceptions. Make it revocable and time-bounded. Never downgrade automatically, never
> satisfy full-confinement policies with partial confinement, and never retain judge feedback from ineligible phases.
> Remove exceptions progressively as confined implementations become available." Such a phase is recorded
> `partly-confined`, also when it used no exception. OWNER-CONFIRMED (2026-12-30): "Set a maximum of 30 days and a default of
> 24 hours. Allow a shorter user-selected duration. Bind permission to the effective workflow digest, phase, capabilities
> and approved confinement exceptions. Revoke upon material changes or explicit cancellation. No automatic renewal or
> extension through restart or resume."
>
> *Records that claimed too much.* The owner: "Preserve original journal records, but do not grandfather incorrect
> confinement guarantees." The record of an agent or review phase names the version of the rules that derived it.
> `omp-confined` without a version that the reader accepts proves nothing: it opens no store, keeps no feedback and
> satisfies no policy. The record itself is not changed. A resume resets no retention deadline and makes no run eligible
> for feedback or an override.
>
> *Reads.* A fully confined phase cannot read with any tool what the sandbox denies to its commands. Until that is built
> for a phase, the protection "access-controlled" counts as missing for it, whatever its recorded value.
>
> *Unchanged.* `OmpConfined` alone counts. `partly-confined` never satisfies a policy that requires full confinement. Old
> records are never promoted. Every other rule of retention holds. Overrides stay disabled.

The quoted sentences are the owner's. The nine points answer his "Define the conditions" and are a proposal until he
confirms them.

### ADR 0051, D5 and D6

> *Resume and confinement* (added 2026-12-29). OWNER-CONFIRMED: "Separate resumption eligibility from confinement
> certification. If full confinement is required, never resume past a partly-confined or unverifiable phase. Where safe
> checkpoint replay is supported, allow restarting from the earliest affected phase after validating inputs, artifacts,
> dependencies and side effects. Otherwise, require a new run. If partial confinement is explicitly authorized by the
> user for that workflow, permit resumption without upgrading its confinement classification or granting eligibility for
> judge feedback retention or overrides. Apply the same policy to historical runs. Preserve original journal records, but
> do not grandfather incorrect confinement guarantees. Do not reset retention deadlines or reactivate previous
> approvals. Until safe replay is implemented, fail closed."
>
> The drafter's readings: a phase that passed is asked again at each resume, by the policy of the unchanged workflow and
> the authorization that is valid then. Safe replay is a restart with new attempts from the first affected phase. It needs
> recorded digests of inputs and artifacts and a kept workspace state, none of which exists, so today every such stop asks
> for a new run. An attempt whose effects outside the sandbox cannot be shown is never replayed.
>
> *Ordinary runs in the transition.* OWNER-CONFIRMED (2026-12-30): "Allow transitional resumption of ordinary workflows when
> their effective policy permits partial or unverified confinement and the required authorization exists. Preserve truthful
> historical classifications. Never treat such phases as fully confined, never inherit expired approvals, and never grant
> judge feedback retention or override eligibility through resumption. Restart from the earliest affected phase when safe
> replay is available; otherwise require a new run." It ends when the default changes.

### ADR 0006

> ### Amendment (2026-12-29): capability brokers for confined phases
>
> A broker is host authority that a confined phase uses through one typed request. It is host code, bounded like every
> stream that crosses back, and it never lets the stub choose a command, a path or an address outside a scope that the
> host fixed before the phase. The set of brokers is closed: `skills`, `memory` and `web-read`. Adding one amends this
> record and needs the owner's approval by name. The conditions are those of ADR 0053, D6-G13 item 11. The eval parent
> bridge keeps its own rules; in a fully confined phase the host withholds `__agent__` and `__workpool__` until a child
> session inherits the plan of its parent.
>
> A skill or a memory entry from a confined phase is a proposal. The host validates it, and only a person promotes it, one
> at a time, with a verified signature over the exact text, name and scope. Accepting a skill grants no right to run
> anything. To bring back an older version needs a signature of its own. OWNER-CONFIRMED (2026-12-30): "Retain superseded
> managed skill and memory versions for up to 30 days after replacement. Preserve provenance, content digests, version
> relationships and explicit rollback authorization. Allow earlier deletion."
>
> A guard is never left out to reach confinement. An extension with a mandatory guard runs in a sandbox with no right but
> to answer its hooks. If it needs more, the phase is refused (rule 7 stays as it is).

### ADR 0052

> D9, added 2026-12-29: a phase with `confinement = "full"` is never given to a delegated executor or a remote runner
> whose boundary omp has not verified. `NativeOmp` is the only executor for it today.

### ADR 0028

> Added 2026-12-29: in a fully confined phase the omp process sends no request for a tool, except `web-read`, which goes
> through the proxy of the phase's sandbox and has no other allow-list. The commands of `bash` keep the scoped network of
> this record.

`docs/adr/STATUS.md` and `TASKS.md` get a row for each accepted text and for slices 1 to 12, with 5 in two parts and 9 in three.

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
| 1 | in `omp-driver`: unknown value of `confinement` | load error that names the phase | `full` loads |
| 1 | `a_full_phase_is_resumed_past_only_with_its_rules` | a passed phase with the key and a record without `rules`, or with a withdrawn version, stops the resume | with the accepted version it goes on |
| 1 | `an_ordinary_phase_is_unchanged` | every existing test of the file still passes, with its assertions | none |
| 2 | in `omp-envd`: `every_way_out_has_a_place` | each family, DATA and CONTROL capability, scheme and helper has one, and an unknown name is `outside` | a test entry that is `outside` changes the value |
| 2 | `one_rule_for_every_bounded_phase` | phases with `full`, `requires.write`, `requires.network` and `needs` get the same plan apart from the sandbox rules, and each keeps its guard | the ordinary phase keeps web tools and extensions |
| 2 | `requires_write_claims_no_more_than_it_holds` | with `requires.write` an extension cannot start a debug adapter, write `.git` or send HTTP, and `read` refuses the credential store | the ordinary phase can |
| 2 | `resume_never_passes_an_unproven_phase` | for `full`, each isolating `requires` and `needs`: a passed agent phase stops the resume when its record says `partly-confined`, `unconfined`, unverified, nothing, or `omp-confined` without `rules` or with a withdrawn version; no model request is sent | the same workflow, run anew, resumes; a `code` phase with an old `omp-confined` passes |
| 2 | `a_resume_changes_no_earlier_record` | the bytes of the old journal are a prefix of the new one, the retention limit is the same, and an expired authorization stays expired | the resume appends its own records |
| 2 | `an_ordinary_run_resumes_as_what_it_was` | a run with a passed phase that is `partly-confined`, without a recorded confinement or `unverified-external` goes on; its records stay, and it keeps no feedback and no override | the same run stops when the workspace trust, the row for the external agent or the approval of `needs` is gone or over, or when the phase requires full confinement |
| 2 | `a_composition_that_differs_from_its_plan_sends_no_model_request` | an injected extra server stops the phase with `drift` | the plan without it runs |
| 2 | `a_guard_host_has_no_other_right` | file, network, process and schedule requests of the guard are refused, and its verdict still holds | the ordinary host has them |
| 2 | `a_lost_guard_refuses_and_does_not_unconfine` | after the host is killed, covered calls are refused; the record keeps its value | uncovered calls run |
| 2 | property test: same inputs in any order give the same plan; removing a capability never makes the value worse | determinism | a mutated table fails it |
| 3 | in `omp-driver`: `uses` without `full`, or with an unknown name | load errors that name the phase | the valid forms load |
| 3 | `an_agent_of_a_full_phase_has_its_limits`, `a_cell_cannot_start_an_agent_past_the_plan` | the child and the cell have no way out that the parent lacks | allowed work succeeds |
| 4 | `a_confined_language_server_answers_and_reaches_nothing` | diagnostics arrive; its write, connection and command attempts fail | the ordinary server's attempts succeed |
| 5a | `working_memory_ends_with_the_attempt` | the phase recalls its own entry without a signature; a retry, the next phase and another session do not | an accepted entry is recalled (from 5b) |
| 5a | `without_signing_nothing_is_kept` | `uses = ["skills"]` is refused in the preflight, a request to keep a memory entry is refused by name, and no text of it stays in any file | working memory works |
| 5a | `automatic_learning_leaves_no_trace_of_a_full_phase` | autolearn and periodic retention write nothing persistent | the ordinary phase does |
| 5b | `only_a_signature_over_this_text_promotes_it` | a terminal answer, a row without a signature, one for another text, name, scope, base version, host or kind of act, a revoked key, and a second use promote nothing, and no session loads the proposal | a valid one loads in the next session |
| 5b | `a_promotion_writes_only_after_the_ledger_granted_it` | without a ledger, with one that refuses, and after a crash between "used" and the write, no version exists; the same signature does not serve again | a granted one is written |
| 5b | `an_accepted_skill_grants_nothing` | `allowed-tools`, hooks and extra files are refused; a command from the skill is judged as before | the text itself loads |
| 5b | `a_session_loads_no_altered_version` | after a change of text, signature or key state the skill is named and not loaded | the unchanged one loads |
| 5b | `a_rollback_is_a_signed_act_and_restores_only_text` | without its own signature nothing comes back; with it the text, source and scope are right, derived memory is gone, and a permission revoked since stays revoked | removing the skill needs one command and no signature |
| 5b | `a_replaced_version_ends_after_30_days` | gone at the instant of 30 days after the replacement; a setting only shortens this; earlier deletion works; provenance, digest and links stay | one moment before it can be restored |
| 5b | `versions_keep_no_evidence_and_touch_no_user_file` | the run's limit and purge work as without the version, no feedback text lies in the store of versions, a proposal that repeats feedback word for word is refused, and a skill that the user wrote or edited is never replaced or deleted | omp's own old version is deleted |
| 5b | `a_run_that_keeps_no_feedback_keeps_no_proposal` | the request is refused, and the feedback text is in no skill, memory, journal or log | a confined run keeps the proposal until its limit |
| 5, 6 | in `omp-envd`: `a_broker_fails_closed` | unknown type, field or version, timeout, lost broker, unreadable policy and each limit refuse, and nothing else is tried | a valid request succeeds |
| 5, 6 | in `omp-envd`, property test: a broker decides equal requests equally in any order, and never outside its scope | determinism | a mutated check fails it |
| 6 | `web_read_keeps_to_the_network_policy` | a host outside the list, a private address, a name with one private address, a name that changes its address between check and connection, a redirect to each of these, and `https` to `http` send nothing | an allowed address and an allowed redirect arrive |
| 6 | `declaring_web_read_opens_no_host` | the allow-list is the same with and without it, and an undeclared read names the key | `needs.network` adds a host for both |
| 6 | `web_read_shares_no_cache` | another session does not get the phase's answer | the phase itself does |
| 7 | `an_mcp_worker_has_only_its_approved_scope` | undeclared variable, file and host, and a tool or schema that appears later, are refused | declared ones work |
| 9b | in `omp-driver`: `partial` without exceptions, with a wildcard, an unknown or retired name, an isolating `requires` or `needs` | load errors that name the phase | the valid form loads |
| 9b | `only_a_signature_permits_partial` | a terminal answer, a row in a file, a signature for another act, host, workflow or process, a missing registry, no enrolled key and no person present each refuse the run in the preflight | a valid signature starts it, also where no ledger is installed |
| 9b | `a_permission_is_bound_to_everything_it_names` | a change of workflow, phase, `uses`, exception, program or its digest refuses the run, and changing it back does not help | the unchanged one runs |
| 9b | `a_permission_ends_and_is_never_extended` | 24 hours without `--for`; more than 30 days is refused; at the end and with a clock set back it refuses the next dispatch and the next use in a running phase | a shorter time that the user chose holds; a new signature gives a new end |
| 9b | `a_permission_ends_with_its_process` | after the process ended or was killed, a second run and a resume are refused without a new signature, also when the old signature is sent again and every file of the user is put back | the first process uses one signature for several phases |
| 9c | `a_cancelled_permission_does_not_come_back` | after "revoked" every file of the user is put back and the ledger is restarted, and the run is still refused; when the ledger cannot be reached the command fails and does not say "revoked" | before the cancellation two runs in a row use one permission until the same end |
| 9c | `a_restored_ledger_gives_no_lasting_permission` | on each platform that gets 9c: the state of the ledger from before the cancellation is put back, and the permission does not count, because omp notices the restore or because the recovery procedure cannot be skipped | without a restore a permission that was not cancelled counts |
| 9c | `a_lost_ledger_ends_a_lasting_permission` | no ledger, one of an unknown version, and a connection that is lost during a phase: refused in the preflight, or the programs of the exceptions are ended and the phase stops; a file of the user that claims a permission changes nothing | a permission of 9b and a phase under `full` need no ledger |
| 9b | `only_the_listed_exceptions_act_outside` | another configured server and a new one are withheld and named | the listed one starts |
| 9b | `partial_counts_for_nothing` | the record is `partly-confined` also with no exception used; no feedback stays, earlier texts are removed, and no override is possible | a full run keeps its feedback |
| 9b | `a_permitted_partial_run_resumes_as_partial` | with a new signature it goes on, and record and eligibility stay as they were, also for one old run | without a signature, with another name in the record, or with a phase that requires full confinement it stops |
| 9b | `nothing_turns_full_into_partial` | each refusal of section 2 and a stored permission leave a full phase refused | the edited and permitted workflow runs |
| 5b, 9b | with S4, for 5b also S13: `a_signature_counts_for_one_kind_of_act` | a signature of each kind is refused for each other kind, and an enrolled key with valid permissions honors no override | each is accepted for its own kind; this uses that file's test authenticator, which a shipped omp refuses |
| 10 | `a_resumed_run_keeps_the_default_it_started_with`, `a_project_cannot_choose_partial_for_the_user` | no change on resume; a refusal without authorization | a new run uses the new default |
| 11 | `a_retired_exception_is_refused` | an old row does not bring it back, and the text names the `uses` entry | the entry in `uses` works |
| 12 | `replay_starts_only_when_every_check_holds` | a changed input, artifact, workspace file, dependency or approval, a declared effect without an answer, and an extension host or MCP server in the record each ask for a new run, and the workspace is untouched | with all checks met the first affected phase and all later ones run again as new attempts, and no old verdict counts |
| all | in `omp-journal`: `old_dispatch_records_read_unchanged` | records without the new fields keep value and digest, and none is promoted | a new record holds them |
| all | in the retention suite: `a_partly_confined_dispatch_keeps_no_feedback` | also with an empty list | a full phase under slice 2 keeps it |
| all | overrides | the existing tests that no override is honoured stay as they are | none |

The option D file tests the ledger itself, for example `cancelled_partial_permission_does_not_come_back`. The rows here test
what omp does with its answers.

`an_agent_phase_is_confined_only_when_nothing_runs_beside_its_sandbox` skips where extension hosts cannot run, and does
not look for an extension host. Slice 2 adds that check and keeps its other assertions. The retention branch has
`confinement_follows_the_effective_capabilities` (`production.rs:2976` there), which expects the web entry for
`requires.write`. Slice 2 changes the expected value of that test on purpose, and the reason goes into the commit.

## 9. The owner's answers

Form of 2026-12-29, with nothing preselected. The form said that nothing is built from it. The notes are verbatim.

1. **A phase with `requires.write` loses web tools and extensions without a guard:** "lose".
   > Disable only capabilities that cannot satisfy the phase's confinement policy. Preserve mandatory security guards and
   > capabilities that are demonstrably confined or mediated by an approved broker. Apply this rule regardless of whether
   > requires.write is declared. Do not grant additional permissions to activate confinement.

   Carried into: the one rule in section 2, `uses`, guards, slice 2.
2. **Brokers for skills, memory and allow-listed web reads count as confined:** "yes".
   > Allow these three narrowly scoped brokers initially. Require typed contracts, deterministic authorization, explicit
   > capability declarations, bounded operations and fail-closed enforcement. Web access must respect network policy and
   > validated destinations, including redirects. Define the conditions under which brokered operations count as fully
   > confined in ADR 0053. Design for future LSP and MCP integration without granting blanket trust.

   Carried into: the ten conditions and "Prepared for LSP and MCP" in section 3, the ADR 0053 text, slices 5 and 6.
3. **Skills and memory from a confined phase wait for acceptance:** "wait".
   > Allow isolated, temporary working memory during a phase. Require validation and explicit approval before promoting
   > generated skills or memory into persistent trusted state or exposing them to other sessions. Preserve provenance,
   > versioning, scope, rollback and retention restrictions. Approval of a skill must not implicitly grant execution
   > privileges.

   Carried into: "Skills and memory" in section 3, the ADR 0006 text, slice 5.
4. **Partial confinement after the default changes:** "approved".
   > Permit partial confinement only as an explicit, transitional, user-authorized compatibility mode. Bind authorization
   > to the effective workflow digest, phase, capabilities and confinement exceptions. Make it revocable and time-bounded.
   > Never downgrade automatically, never satisfy full-confinement policies with partial confinement, and never retain
   > judge feedback from ineligible phases. Remove exceptions progressively as confined implementations become available.

   Carried into: "Partial confinement" in section 3, section 6, slices 9 to 11.

5. **Resume and earlier runs**, in a later answer.
   > Separate resumption eligibility from confinement certification.  If full confinement is required, never resume past a
   > partly-confined or unverifiable phase. Where safe checkpoint replay is supported, allow restarting from the earliest
   > affected phase after validating inputs, artifacts, dependencies and side effects. Otherwise, require a new run.  If
   > partial confinement is explicitly authorized by the user for that workflow, permit resumption without upgrading its
   > confinement classification or granting eligibility for judge feedback retention or overrides.  Apply the same policy
   > to historical runs. Preserve original journal records, but do not grandfather incorrect confinement guarantees.  Do
   > not reset retention deadlines or reactivate previous approvals. Until safe replay is implemented, fail closed.

   Carried into: "Resume and earlier runs" in section 2, the ADR 0051 and 0053 texts, slices 2, 9 and 12.

Form of 2026-12-30, with nothing preselected; it releases nothing. The notes are verbatim.

6. **How long a permission for `partial` lasts:** "30d".
   > Set a maximum of 30 days and a default of 24 hours. Allow a shorter user-selected duration. Bind permission to the
   > effective workflow digest, phase, capabilities and approved confinement exceptions. Revoke upon material changes or
   > explicit cancellation. No automatic renewal or extension through restart or resume.

   Carried into: "Partial confinement" in section 3, the ADR 0053 text, slice 9b.
7. **Is an answer at the terminal enough:** "device". This was not the drafter's recommendation.
   > Require cryptographically verified human authorization for partial confinement and promotion of agent-generated skills
   > or memory into persistent trusted state. Support platform-native hardware-backed authenticators and external security
   > keys through a common interface. Bind authorization to the exact operation through a trusted confirmation path.
   > Temporary untrusted phase-local memory does not require individual signatures. Fail closed when secure authorization is
   > unavailable.

   Carried into: "Signed authorization", "Skills and memory" and "Partial confinement" in section 3, sections 5 and 6, the
   ADR 0053 and 0006 texts, slices 5b and 9b.
8. **How long replaced versions stay:** "30d".
   > Retain superseded managed skill and memory versions for up to 30 days after replacement. Preserve provenance, content
   > digests, version relationships and explicit rollback authorization. Allow earlier deletion. Never extend ADR 0053
   > evidence retention through versioning, restore revoked permissions, or automatically delete independently user-managed
   > skill files.

   Carried into: "Skills and memory" in section 3, the ADR 0053 and 0006 texts, slice 5b. "Explicit rollback authorization"
   is read as a signature for each rollback, because a rollback puts a text from an agent into the trusted state again.
9. **Resuming past a phase that asked for no confinement, before the default changes:** "yes".
   > Allow transitional resumption of ordinary workflows when their effective policy permits partial or unverified
   > confinement and the required authorization exists. Preserve truthful historical classifications. Never treat such phases
   > as fully confined, never inherit expired approvals, and never grant judge feedback retention or override eligibility
   > through resumption. Restart from the earliest affected phase when safe replay is available; otherwise require a new
   > run.

   Carried into: "Resume and earlier runs" in section 2, section 6, the ADR 0051 text, slice 2.

The question of the first version whether feedback retention must wait for slice 2 is closed: the retention branch records
the state truthfully, apart from the reads named in section 1.

## 10. Questions that his words do not settle

Releasing a slice for building, and confirming the drafter's ADR text, stay acts of their own and are not listed.

The open questions of the option D file about the device, the first key, the registry and the ledger are asked there and
not again here.

1. **Does the signature also cover skills and memory from agents that are not under full confinement?** His words name
   "agent-generated skills or memory"; the form asked about confined phases. Today an ordinary phase and an ordinary chat
   write both directly, also by automatic learning.
   - A: phases under `full` or `partial`. When the default changes, that is every agent phase. Until then ordinary phases
     write as today, and chats stay as they are.
   - B: every agent phase at once. Until S4, S5 and S13 are built no workflow can save a skill or a lasting memory.
   - C: as B, and chats too. Then no agent at all can save one until they are built, and the existing ones without a
     signature need a rule of their own.
   - Recommendation: A. It follows "Preserve existing workflows temporarily", and it leaves the chat, where the user is
     present, for a decision of its own.
   - In force until he answers: nothing changes for ordinary phases and chats.
2. **Merged:** how a cancelled permission for `partial` stays cancelled is question 15 of the option D file and is asked only
   there. Its recommendation holds here too: option C now, the permission ends with the process that asked (9b); option A,
   the ledger, later for each platform once a restored ledger is noticed there or a recovery procedure that nobody can
   skip is tested (9c). C is in force until he answers.
3. **May an ordinary run go on past a phase that is recorded `unconfined`?** The user had turned the sandbox off for it. His
   answer names partial and unverified confinement and not this state.
   - A: yes, while the user's own setting still turns the sandbox off. That setting is then the required authorization. A
     project cannot set it for him.
   - B: no. Such a run has to start again.
   - Recommendation: A. Today such a run can be resumed, and nothing is claimed for the phase.
   - In force until he answers: nothing is built, so it stays as today. A slice 2 that is built before his answer uses B.
