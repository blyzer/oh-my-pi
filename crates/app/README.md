# omp-app

`omp-app` is OMP's production command-line and presentation boundary. It ships
the `omp` binary and adapts the headless `omp-driver` composition to
interactive TUI chat, print, RPC, ACP, gateway, authentication, setup, and
other user-facing commands.

It does not own the project-environment daemon, Python extension host, or
Python eval runtime. Those implementations live in `omp-envd`; environment
client APIs live in `omp-env`.

## Structure

- `main` owns process bootstrap, panic and exit handling, telemetry lifetime,
  and delegation to `omp_app::run`.
- Before ordinary CLI startup, `main` recognizes the hidden `__omp-eval-child`
  and `__omp-ext-host` arguments and delegates them to `omp-envd` entry
  points. The former is a disposable eval process; the latter is the sole
  Python extension-host role and communicates over CONTROL. This is a
  same-binary process adapter, not host ownership. The parent never boots
  CPython as a preflight.
- `cli` defines and dispatches the public command tree and lowers parsed
  options into driver or command-adapter inputs.
- `chat_cmd` owns the controller task and feeds detached session snapshots and
  patches to `omp-chat` for terminal or native-GUI presentation. `print_mode`,
  `rpc_mode`, and `acp_mode` expose pure text and protocol actors over the same
  journal-first composition. RPC `logout` takes flattened `accountId` and shares
  `chat_services::accounts::delete_stored_account` with terminal logout. Without
  the production auth stack, it returns `unsupported`.
- `session_runner` shares the application service composition with chat. The
  owner-local session listener can open another project session without a terminal.
  The host retains its controller and command sender, and removes the live
  registration when the controller stops.
- `auth_*`, `models_cmd`, `setup_cmd`, and the other `*_cmd` modules implement
  user-facing command policy and diagnostics.
- `daemon` and `gateway_rpc` adapt the production inference gateway. They are
  separate from the project-environment host in `omp-envd`.

## Philosophy

App parses, presents, and reports; driver composes. Reusable agent sessions,
execution modes, discovery, convar projections, registries, and environment bridges
belong in `omp-driver`. Filesystem/process/document/tool authorities,
extension-host internals, eval children, and named-worker placement belong in
`omp-envd`. App may retain the lifetimes returned by those layers and dispatch
their process entry points, but it must not build competing implementations.

Provider traffic uses the shared inference and egress stack, authentication
delegates to the broker, local generation uses the local inference facade,
and serving delegates to the gateway assembly. Commands reject incomplete
configurations rather than simulating success.

`omp token` lists only active accounts backed by stored credentials, in stable
account-ID order. With multiple accounts, reveal requires an explicit
one-based `--account` selection; use `--list` to find its index. `dry-balance`
uses stable, private `account-N` labels shared by counts and receipts, so
different accounts cannot overwrite one another's JSON count keys.

`omp adw run WORKFLOW` prints for every attempt what confined it, for example
`[omp-confined]`. An agent or review phase gets that only when it sets
`requires.write` or `requires.network`. It then runs without MCP servers,
language servers, debug adapters, direnv, the browser, subagents and Python
cells, because those run outside omp's sandbox. Its file tools can change only
what the sandbox lets `bash` change. With `requires.network` it also has no web
search, web page, forge or SSH access and no image generation, because omp sends
those requests outside the sandbox. Without the requirement it keeps them and is
reported as `[partly-confined; not confined: …]` with the names of the programs.
In both cases its `bash` commands are sandboxed.

A phase with `requires.write` alone keeps web search and reads of addresses, and every phase keeps the extension
hosts of the user. omp sends or runs those outside the sandbox of the phase, so such a phase is reported as
`[partly-confined; not confined: ...]` too. It still starts.

The journal of a run holds no text of a judge, of a command or of an error. It holds the values that omp knows, such
as the gate that failed or the exit code, and a reference to the text. The text itself lies encrypted beside the
journal. Its key is only in the credential store of the system: the macOS Keychain, the Linux Secret Service or the
Windows Credential Manager. omp keeps the text only when every phase so far is `[omp-confined]`, a key can be read and
the run has a limit. Otherwise the text is gone when the run ends, and the output says why and what the workflow can
declare. Before a phase that is not `[omp-confined]`, omp deletes the texts that the run stored; when it cannot, the
phase does not start and the run stops. `sv_adw_evidence_days` (1 to 30, default 30) sets the limit of new runs. It counts from the first text that
is stored, and nothing extends it.

The encryption does not protect a stored text against a program that runs as you outside omp's sandbox. Such a program
can read the encrypted files of every run and ask the credential store for the key. An unlocked Secret Service gives it
to any program of yours. Language servers, MCP servers and extension hosts of an ordinary phase are such programs, also
when they belong to another run than the one that stored the text. omp deletes only the texts of their own run first.
To rule this out, use `omp adw evidence purge` before you start such a run, or `shorten`.

`omp adw run`, `omp adw resume` and `adw://` print the same diagnostic with and without a terminal, and never the text.
`omp adw evidence export <run> --phase <phase> --attempt <n>` shows it, or writes it to a file with `--output`, after
a warning and the typed run id.

Where there is no terminal, omp exports nothing unless you allowed it before with `omp trust --evidence-export
<workflow> --kind <kind> --to <destination>` at a terminal. The answer holds for the text of the workflow, the model,
the execution policy, omp's verification rules, the programs of external agents, the kinds of text and the destination.
A run then exports with `--export-evidence <destination>` on `omp adw run` or `omp adw resume`. Any difference exports
nothing and is named, and the run ends as it would without the flag. `omp trust --revoke --evidence-export <workflow>`
takes the answer back. omp records each export beside the journal without its text, and cannot limit or delete what has
left.

When a resume cannot read the feedback of the last rejection, the
next attempt gets a notice in its place, and the verification phases run again after it.

`omp adw evidence rewrite <run>` takes the text that an older omp wrote out of one journal. It moves text within the
limit to the encrypted store and deletes older text. It needs a terminal and the typed run id, and it changes nothing
when a text within the limit cannot be stored. The journal of an older omp does not show how its phases were
confined, so its text is not stored: the command refuses until the limit and deletes the text after it. No other
command and no resume rewrites a journal.

The limit covers the evidence store of the run alone. Copies in session data are not covered yet: the raw output of
verification gates lies unencrypted and without a limit in the state directory of the project, which only you can enter.

Every start of `omp` deletes the stored evidence of ADW runs whose limit has
passed, and a process that keeps running does it at least once a day. It prints
what it deleted, how late, and what it could not delete; the daily pass writes
that to the log. A pass never stops the command or changes its exit status. The command waits a quarter of a second for
it at most; a longer pass goes on beside the command and writes to the log. `omp adw resume` and the `evidence`
commands try for two seconds when a pass holds the journal that they need.
`omp adw evidence repair <run>` ends the quarantine of a run whose journal can be
read again, `purge <run>` deletes its evidence now, and `shorten <run> --days <n>`
keeps it for fewer days. The last two need a terminal and the typed run id;
`--dry-run` shows the effect and changes nothing.

`omp adw resume` does not count a phase with such a requirement as passed unless
its journal shows that omp confined it fully. A partly confined phase does not
count, and neither does an agent or review phase of a run that an older omp
recorded: that omp wrote `omp-confined` without checking what such a phase could
start or send beside the sandbox. Its command and verification phases were
checked and still count. The journal is not changed. The run stops, says which
phase and why, and has to be started again as a new run. omp cannot replay such a
phase, and there is no way yet to allow partial confinement for a workflow.

A write that the sandbox denies to an ordinary program, such as `git commit` or
a write to the home directory, fails like any other command. With
`on_reject = "correct"` the run then pays for an agent that cannot repair it.
Leave such steps out of the workflow, or let the phase halt the run
(`on_reject = "halt"`).

A phase whose `executor` names an external agent (Codex or an
ACP agent) is refused before anything runs, because omp neither confines that
program nor verifies the sandbox it claims.
`omp trust --external WORKFLOW [PATH]` lets one workflow start its external
agents anyway. It shows each program and asks at a terminal. The answer holds
until the workflow file, the program's path or the program file changes; such a
phase is reported as `[unverified-external]` and never satisfies `requires`.
`omp trust --show` lists these answers, and
`omp trust --revoke --external WORKFLOW` removes them.

A CI job has no terminal, so nobody can give that answer there, and a workflow
with an external agent stops before its first phase. There is no flag or
environment variable for it. In CI, use a workflow whose phases have no
`executor`, so that omp runs the agent itself. Run workflows with an external
agent on a machine where a person has answered. A grant holds for the project
path, workflow and program of that machine, so do not copy the file into CI.

`omp trust [PATH]` records persistent workspace trust bound to the current
project-input digest (the path defaults to the current directory).
`--subtree` grants a parent directory but still requires one digest-bound
confirmation per workspace; filesystem roots, home, and home ancestors are
refused. `--revoke` removes that workspace's grants, its authorized external
agents and its rooted subtree grant; beneath another granted subtree it records a deny rather than falling
back to inherited trust. `--deny` explicitly blocks a workspace until another
exact trust decision replaces it. `--show` reports the current decision and
digest match without modifying grants.

Chat and print accept `--trust-workspace` as an explicit session-only override.
It never persists a grant: subsequent invocations reevaluate trust normally.
Without a grant or this override, print mode withholds project-sourced inputs
and reports the withheld inputs on stderr.

## Development

Run `just setup-python` once before commands that link embedded Python. Use
`just check-pkg omp-app` and `just test-pkg omp-app`. Exercise the command
surface with `just run -- <args>`; use `just e2e` or an exact narrower E2E
recipe from `just --list` for joined behavior.

The default `omp` build keeps optional native engines off the critical path.
Use `--features local-all` for the local model backends in that set (currently embedding
only), `--features local-stt`/`local-tts` for speech (candle-based; they build on Linux and
macOS but are not in `local-all` yet), `--features local-applefm` for Apple Foundation Models (macOS only), and
`--features gui` for the native GPU presentation host.
