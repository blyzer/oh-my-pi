# omp-envd

`omp-envd` is OMP's live project-environment host. It assembles and serves the
environment daemon and owns project-scoped filesystem and document access,
process execution, workspace search, blob storage, tool dispatch, policy, and
extension runtime resources exposed through the environment protocol.

This is the crate to change for host behavior. `omp-env` is only the typed
client and framing boundary; it does not contain an alternate host.

## Structure

- `server` owns environment-service dispatch, project state, client
  connections, and the `EnvServer`/`EnvdError` server boundary.
- `workspace`, `docs`, `document_cache`, `search_backend`, and `tool_search`
  provide workspace, search, and document operations.
- `exec`, `process_store`, `process_log`, and `direnv` manage
  commands, named processes, logs, and shell environment setup.
- `tools` and the `tool_*` modules implement daemon-backed tool operations.
- `tool_url` resolves `local://` session files. `open_local_root_file` and `list_local_root_files` are its root-confined API for the chat `/local` picker, re-exported from `tool_url`.
- `exthost` owns extension manifests, lifecycle, CONTROL routing, quotas,
  service routing, cancellation, and the sole Python extension child role,
  `__omp-ext-host`.
  CONTROL tool completions spill oversized structured details as canonical
  `CallOutcome` JSON into the environment verdict CAS, preserving success or
  fault classification and artifact references. Result parts survive that
  spill unchanged; the environment verdict delivery seam applies the existing
  bounded/complete output projection, independently of details storage.
- `eval` owns the lazy, killable `__omp-eval-child` machinery. The built-in
  `py_eval` is an Environment-routed tool backed by a fresh disposable eval
  namespace for each call.
- `worker_pool` owns named-worker placement and generation-fenced DATA
  transport. Named workers are distinct from extension hosts and eval
  children; they are not a legacy Python tool-child route.
- `policy`, `admission`, `http_egress`, `vault`, and `recovery` enforce access
  decisions and manage durable runtime state.
- `read_guard` keeps the read, search, edit and `ast_grep` tools out of
  `<data>/adw/runs`, which the command sandbox denies to commands. A named path
  is refused, and a walk from above goes on without it. `adw://` reads a run
  through the host.
- `exec_sandbox` compiles the command sandbox (`sv_sandbox_mode`, on by
  default as `workspace-write`). `admission::effective_approval_mode` is the
  one rule that joins it to approval: the default `yolo` holds only while a
  sandbox was actually constructed (`SandboxState::Active`); otherwise `write`
  is in force. An explicit `yolo` (flag or user config) is respected only in a
  trusted workspace; in an untrusted workspace it becomes `write` even with an
  active sandbox. Per-tool allow, deny and prompt overrides retain precedence.
  The typed approval posture includes workspace trust and the reason for the
  clamp, so clients do not need to infer policy from notice prose.
  `admission::resolve_approval` applies it per call with the tool's typed
  `omp_tool::Confinement` (`admission::call_approval_mode`, which `/security`
  also reports per confinement): the sandbox counts only for an `ExecSandbox`
  tool (`bash@2`, `hub@2`), so the default `yolo` covers just those, and a
  `Host` tool is admitted as if no sandbox existed (`write` for that call, so
  its exec tier prompts). With no active sandbox an `ExecSandbox` tool resolves
  to the `exec` tier, and one typed `approval-posture` notice reports the
  downgrade or the unconfined `yolo`: the driver posts it at the session's
  first admission of any tool, whether the kernel or the environment (an
  attached project daemon included) admits the call, carrying the sandbox
  state the environment reports in `ServerHello.sandbox_state` (its own probe,
  which a long-lived daemon made when it started). The host that registers
  a tool asserts its confinement; worker, extension and MCP declarations are
  always `Host`.
  A denied or protected file is told by device and inode in the shell's own
  opens. External programs are held by path rules only, so hard links are
  **not fully covered** for them. The other names of denied files are searched
  for in the workspace and the writable places, each gets a rule, and before
  each external command the denied files are looked at and searched for again
  when one got or lost a name. What stays open: a program can still use a name
  outside these places, one made while it runs, and one that a search missed.
  A search is waited for at most 2 seconds and goes on in the background, and
  at most 256 names get a rule. Whenever names are missing (not found, beyond
  the limit, in a directory that cannot be read, or not searched yet), the log
  and a note in the session say so, with the file and the number. Such a
  search warns; it does not refuse external programs. When the denied name of
  a file is replaced or removed, its other known names stay denied for as long
  as the process runs, and a note names them.
  The directories between a writable root and a denied path cannot be moved.
  On Linux with Bubblewrap 0.8 or later those above a path you denied are held
  by mounts outside the command's view, so files move freely in and out of
  them; in return programs get no user namespaces while such a nested path is
  denied (a browser's own sandbox needs them), and a program that fails because
  of it is explained in a note. omp's own rules leave user namespaces alone, but
  not mounts: container tools do not work in the sandbox at all where the kernel
  has Landlock ABI 2 or later, see named pipes below. Directories above a writable root or above a location omp protects itself are
  mounts in view, as all of them are with an older Bubblewrap, and a rename or
  a hard link across such a directory fails with `EXDEV`. The sandbox note names the directories. A Bubblewrap that can do
  neither starts nothing. A denied path that is a link, and each link on the
  way to it, keeps its name too.
  Named pipes: a read-only mount does not stop a write to a named pipe in it.
  On Linux 5.19 or later with Landlock on, the helper that starts a command in
  Bubblewrap also puts it in a Landlock domain (`omp_sandbox::PipeGuard`) that
  refuses every write outside the writable places, so a command cannot send
  anything to a host process through a named pipe it can merely see: by path,
  through a link or `/proc`, opened for both directions, or made after the
  start. Pipes and terminals that are open already, redirections, and named
  pipes in writable places work as before. In return no program in the sandbox
  can mount a file system, not even in a user namespace of its own, so bwrap,
  podman and `unshare --mount` fail there. The owner decided this on 2026-12-28:
  the guard is "always on where the kernel supports it. Container tools don't
  work inside the sandbox." There is no setting. The sandbox note says so, and a
  command that failed because of a refused mount is explained in a note. A
  browser's own sandbox (user, PID and network namespaces, `chroot`, no mounts)
  is not affected; Chromium itself starts only with the network enabled, because
  the seccomp filter refuses its Unix sockets otherwise, with the guard or not. What stays open: a named pipe in a protected place *below* a writable
  directory (such as `.git/hooks` in the workspace), or in a folder below
  `/dev/shm` whose reading was approved, and then the plan does not claim
  `ipc.restrict`; reading from any named pipe in view; and, with the
  network enabled, Unix sockets. Landlock rules only add up, so a protected
  place cannot be taken out of its parent's rule, and rules for its neighbors
  instead would refuse every file made beside them later: git could not create
  `.git/index.lock`.
  Without Landlock (an older kernel, or off since boot) commands run in
  Bubblewrap as before, the plan does not claim `ipc.restrict`, and the sandbox
  note says that named pipes in visible folders are not blocked. What has no
  such note says it elsewhere, once: a detached process at the top of its log,
  eval on standard error of a session's first cell, a sandboxed extension in the
  extension list; all of them also in omp's log. Where Landlock
  is there and the domain cannot be made, the command does not start.
  The sandbox's in-shell path check walks each path as the kernel does
  (links followed in place, `..` applied after them) and a redirection opens
  exactly the path it judged. Under the default `host` read mode reads follow
  symlinks and are refused only by `read_deny` (a walk that enters or ends in
  a denied root, or a `..`-collapsed spelling inside one), so toolchains
  reached through links (Homebrew, rustup, nix profiles) run without an
  amendment. Restricted read modes refuse a walk through a symlink outside
  the runtime roots, and redirections that write refuse any; builtin writes
  gated by `check_write` resolve links and judge the target.
  The network defaults to `scoped` (`sv_sandbox_network_mode`): each shell
  session owns an egress broker (`sandbox_proxy`) that proxy-aware clients
  reach. `NetworkConfinement` is the one answer for what applies: a defaulted
  network mode never sandboxes an explicit `sv_sandbox_mode off`, eval cells
  and detached processes (which hold no broker token) get `disabled`, and a
  broker that cannot start under the shipped default disables the network
  instead of failing every command. Every refusal from the broker's
  CONNECT/SOCKS authorization and upstream connect carries a typed cause
  (the TLS ClientHello gate and a request on an inactive attempt token
  record none). Only a policy refusal is an amendable network fact, so a
  loopback name or a non-routable IP literal offers no approval the rerun
  would refuse again, and a name that does not resolve stays an ordinary
  failure (answered `502` with `X-Omp-Broker-Refused`, also when the client
  prints the headers). An `sv_sandbox_deny_domains` entry beats every
  approval: the broker records it as its own `deny-listed` refusal, which is
  never amendable and never prompts. Both are answered with the
  `X-Omp-Policy-Blocked` marker. A network amendment offers `once` or
  `session`; a path amendment only `once`. A `session` answer admits the
  endpoint for the rest of the session through the broker's attempt tokens:
  each attempt carries the session grants (`EgressGrants`) of the approval
  binding that issued its command, the in-process route or one daemon
  connection's relay, and the broker consults them live, with no restart and
  no recompiled profile. The grants are a cache of journaled decisions: a
  rebound route, a closed connection, a rewind and a switch to another
  session (`SessionGrants::revoke`, over the wire `RevokeApprovalGrants`)
  clear them, and the session's approval desk refills them from the journal
  it serves one refused attempt at a time.
  A command whose session-approved endpoint was refused may rerun again only
  for a new endpoint, at most `sv_sandbox_network_session_reruns` times
  (default 4); a `once` approval still ends the chain after one rerun.
  Network trouble reaches the model as one `sandbox` diag
  (`exec_network_diag`): a refusal is explained in full (endpoint, mode,
  remedy) the first time the session meets its `host:port` and cause, with
  the host left out when it cannot be quoted; a later failure on it gets one
  short line and a later success none. Without a refusal, a failed command
  whose stderr shows a resolver or connection failure gets the mode's
  generic text once per session. A disabled network has no broker to record
  anything, so there a failed command that launched a program with a network
  URL among its arguments (seen through `SpawnWrapper::observe_launch`; the
  program must be one the session's file policy lets the shell read, and
  executable) gets the mode's locator text instead, from the same
  once-per-session slot. The shell reads every program it launches through
  that policy first, `exec` included, so one a `read_deny` root hides ends
  in a read denial and is never launched; Seatbelt's `read_deny` refuses
  only reads, so a hidden native binary that a utility builtin (`xargs`) or
  another program (`env`) launches still runs there. That text
  reports that a program was given a network URL, rather than an output
  marker; it does not quote the URL or its host. It covers a quiet client
  such as `curl -s`, but not a command whose final status is 0 after a quiet
  client failed (`curl -s URL | head`, `curl -s URL || true`,
  `body=$(curl -s URL); echo "$body"`), a scheme-less host argument
  (`curl -s example.com`), nor a quiet client that bypasses the proxy under
  `scoped`.
- Declared-scheme caller gate (ADR 0050, second amendment): tool_url::host::write runs
  admit_write_caller on the same broker snapshot it writes to, before resolve_write.
  DocumentHost::write_resource calls it with the invocation's caller depth. The depth
  is the connection's announced recursion_depth (ToolRestrictions field 8): a
  connection without the recursion-depth capability, and every extension connection,
  is depth-unknown; an absent field on an announcing connection is 0. A refused write
  is SubagentWriteRefused, a write fault.
- Declared-scheme write approval (ADR 0050, write-contract amendment, 2026-12-13): a
  `write` to a declared scheme is judged by `HostResources::write_effects`, which
  yields `Some(Effects::empty())` only for a live writable declaration with neither
  fetch nor credentials. The first judgment of a call pins the declaration it read;
  `resolve_write` refuses with `WRITE_DECLARATION_CHANGED` when the declaration the
  write runs under differs. Undeclared and fetching targets keep the write tool's
  declared maximum.
- `approval_relay` carries a daemon command's sandbox amendment prompt to the
  session that issued the command, and answers it there. The
  daemon's host binds no approval route; an attached session advertises
  `approval-relay` in its hello, and only such an application connection to
  an environment host gets a relay. Extension connections never do, so
  extension code cannot approve its own commands. Each Exec, and each native
  invocation (through a task-local that `ShellExecHost::run` reads), captures
  the relay for its request, so the query travels only on that request and
  only that connection's answer decides it. The daemon builds the ticket from
  its own requirements. A command's relay outranks the host route an
  in-process composition binds; named processes carry none. Every unanswered
  path fails closed: the backstop is the prompt's timeout plus a 10 s grace, a
  cancelled command withdraws its query, and a closed connection denies its
  pending and later prompts, including those of commands that outlive it.
  Each relay is also an approval binding: the network endpoints its
  connection approves for the session stay with it, for that connection's
  commands only, and are cleared when it closes or sends
  `RevokeApprovalGrants`. On
  the session side, `pump_approval_queries` files each query on the route
  `ProjectEnvironment::bind_approval_authority` binds (the driver's kernel
  route, so the prompt is journaled and answered like an in-process one) with
  `request_cancellable`, and answers with the decision. A withdrawal, a closed
  transport or shutdown cancels the filed prompt without answering, and a
  query that arrives while no route is bound is decided by its unreachable
  rules, which deny a sandbox amendment.
  Embedded and isolated compositions advertise nothing and keep prompting
  through their in-process host. Only sandbox amendments are relayed: a
  daemon command's `dyn` admissions and privileged mutations still fail
  closed.
- `run` starts the platform transport. `ProjectEnvironment::attach` joins the
  detached daemon keyed by its build and by the session's sandbox and approval
  policy (`daemon_policy`), checks the policy that daemon reports in its hello,
  and composes session-only tools locally. It spawns no daemon whose
  configured policy (`AttachOptions::spawn_policy`) differs from the session's,
  and a spawn forwards the session's profile.

## Document authority (docserver module)

The `docserver` module is the project-scoped authority over document state,
portable filesystem values, revision-aware edits, transactions, file watching,
and language-server sessions. Connection-specific behavior remains isolated in
sessions, while bounded protocol framing and adapters keep LSP and edit formats
from becoming independent sources of state.

Project language- and debug-server configuration (`.omp/lsp.json`, `.lsp.json`,
`.omp/dap.json` and the other gated project files) loads only for a trusted
workspace. Language-server and debug-adapter executables (and a bare
`runInTerminal` program a debug adapter asks for) resolve from `$PATH` only by
default. A repository's own bins (`node_modules/.bin`, `.venv/bin`, `venv/bin`,
`.env/bin`, `vendor/bundle/bin`, `bin`, each behind its marker file) are
searched first only in a trusted workspace when the user-level archive convar
`sv_lsp_project_binaries` is on. Like `sv_mcp_enable_project_config` it is not
a project convar, so a repository's cfg overlay can never enable it. A server
that only a project bin provides is left out of the roster (logged at debug),
and a debug adapter in the same position reports its executable as unavailable.
Users who depend on a project-pinned server such as `typescript-language-server`
either put it on `$PATH` or set `sv_lsp_project_binaries 1` in their user cfg.

The document authority reports the workspace trust it loads under in its
`ServerHello` (`workspace_trust`). A session joins a running authority only
when its own trust matches; otherwise it is refused with
`DocumentAuthorityTrustMismatch` (an authority that reports no trust is never
joined), so a trusted and an untrusted session never share one roster. Close
the other session or wait for its authority to idle out.

Project SSH hosts (`.omp/hosts.toml`) and vaults (`.omp/vaults.toml`) are read
only for a trusted workspace, and then only add names: a host or vault the user
already declares keeps the user's definition.

The `omp` executable recognizes the hidden `__omp-eval-child` and
`__omp-ext-host` arguments because those children re-enter the same binary.
Their entry functions and runtime implementations remain owned by `omp-envd`;
`omp-app` only performs process-level dispatch. Parent processes do not
preflight-boot CPython: each Python child initializes its own interpreter.

## Project MCP configuration (mcp module)

MCP server definitions that a repository supplies (`.omp/mcp.json`, `.mcp.json`,
and the foreign editor files such as `.cursor/mcp.json`, `.vscode/mcp.json`,
`.codex/config.toml`, `opencode.json`) can start processes with the user's
authority, so they load only for a trusted workspace
(`ProjectMcpPolicy::Trusted`). The user-level archive convar
`sv_mcp_enable_project_config` opts every project in, trusted or not
(`ProjectMcpPolicy::UserOptIn`); it is deliberately not a project convar, so a
repository's own cfg overlay can never enable it. User-level files and
explicitly named or user-installed plugins always load.

Even after opting in, a project-scoped declaration
(`ConfigSourceKind::project_scoped`) resolves its `env` and `headers` values as
literal data: a `!command` value never runs and a value naming a process
environment variable is never substituted. Each such value is reported once as
a typed `LiteralValueNotice` (section and key, never the value) through the
`tracing` warning channel the other discovery diagnostics use. Move a
declaration that needs dynamic values into the user-level `~/.o2/mcp.json`.

## Codex app-server adapter (codex_app_server module)

`codex_app_server` implements the delegated-executor contract of
`omp_contract::delegated` (ADR 0043) for the official Codex CLI. It lives here,
not in `omp-agent`, because it owns a resident child process and reuses
`child_tree` for process-group isolation and TERM → grace → KILL teardown, the
same code the MCP stdio transport uses. `omp-contract` sits below `omp-envd`
and cannot hold the process implementation.

- Transport: a private `codex app-server --listen stdio://` per session,
  newline-delimited JSON-RPC, explicit arguments and working directory. OMP
  never attaches to the user's shared daemon or a socket. The executor never
  reads, copies or names a Codex home or credential file and no contract type
  can carry one; login stays with the CLI and is reported `Unknown` because
  Codex offers no probe that does not read credential state.
- Wire: `wire.rs` holds typed serde structs for only the messages the first
  slice needs (`initialize`, `thread/start|resume`, `thread/inject_items`,
  `turn/start|interrupt`, the lifecycle, text-delta, item, token-usage and
  error notifications, and the three approval requests). Inbound lines are
  classified from borrowed fields and decoded per method; there is no `json!`
  and no untyped traversal. A method outside the pinned version's vocabulary
  is reported as `UndeclaredEvent`, never dropped. The supported CLI range is
  `CODEX_VERSIONS` (`0.160.x`); the schema comes from
  `codex app-server generate-json-schema` for that version.
- Framing: `frame.rs` is a cancel-safe, size-capped line reader
  (`MAX_FRAME_BYTES`, 8 MiB). A longer line fails the session. Output goes
  through a writer task and an unbounded queue, so a slow child never blocks
  the reader.
- Policy: `policy.rs` is the only place a `DelegatedPolicy` becomes Codex
  settings, and the advertised policy list is derived from it. Exactly six
  policies map: `read-only` / `workspace-write` sandbox, network `disabled`
  (or `open` under workspace-write), approval `always-ask` (`untrusted`) or
  `yolo` (`never`). `unrestricted`, `scoped` network and approval `write` are
  refused up front; the adapter never sends `danger-full-access`,
  `externalSandbox`, a granular approval policy or `auto_review`. The policy
  Codex reports in the `thread/start|resume` response is compared with the
  request by the host, so a downgrade is `PolicyDrift`.
- Prompt: system sections go through `thread/inject_items` as developer
  messages and user sections through `turn/start`, byte for byte. The digest
  returned in `TurnAccepted` is computed from the encoded lines read back, so
  it describes what was written. Because system text is delivered first, a
  prompt whose sections are not system-then-user cannot be delivered in order
  and ends the session as `PromptRewritten`.
- Approvals: command, file-change and permission-profile requests become
  `PermissionRequest`s. Allows are narrowed to a single `accept` (or a
  turn-scoped grant of exactly the requested profile); `acceptForSession`,
  execpolicy and network-policy amendments, and `cancel` are not representable.
  Terminal input, mixed or structured profiles are `Unclassified`. Dynamic
  tool calls, elicitations, user-input requests, legacy approvals and
  credential refresh/attestation requests are refused with the most
  restrictive response and never with a token.
- Teardown: `terminate` interrupts the turn, waits a bounded grace, then
  kills the whole process tree; it is idempotent and `Drop` kills the group.
  A dead child is `Crashed` with its exit fact.

Tests (`codex_app_server/tests.rs`) run the adapter against a deterministic
in-process JSON-RPC peer over in-memory pipes, plus throwaway `sh` children
for process-tree behavior. No `codex` binary is started, nothing is logged in,
no model is called and no Codex home is read.

## Philosophy

Each project, executable generation and daemon policy has one detached
environment daemon. A daemon compiles its command sandbox, egress broker and
approval posture from the control context it starts under and keeps them, so
the policy digest (`daemon_policy`: every `sv_sandbox_*` setting,
`sv_tools_approval_mode` with its provenance, `sv_tools_approval`,
`sv_shell_command_prefix`, `sv_fetch_enabled` and the workspace trust decision
the daemon was started under, `omp envd --workspace-trust`) keys its socket,
under a key private to the project so the name never reveals the policy, and
rides every `ServerHello`; a client never joins a daemon that reports another
policy and runs an embedded host under its own instead. Equal policies are equal
settings,
not equal probes, so every `ServerHello` also reports the sandbox state the
daemon's own probe found (`sandbox_state`), which its admissions resolve
against.
Environment-locus tools — including opt-in `py_eval` — and filesystem,
process, document, browser, debugger, and memory effects execute there.
Session-locus tools, client-layer extension hosts, MCP, presenters, and agent
controls stay in the attaching process behind the same partitioned
`EnvClient`. Named-worker placement remains a separate execution facility. An
embedded full host is used only as a loud spawn fallback or by explicitly
isolated compositions.

The document socket is build- and policy-stable while environment sockets are
build- and policy-keyed.
`DocumentHost` reconnects after a server restart, and a surviving current-build
environment may rehost the document authority without invalidating its clones.
A stale-build daemon drains without rehosting and releases authority as soon as
its last client disconnects.

The crate is deliberately below the headless driver and application layers.
Capabilities that require Director/goal state, inference composition,
application-authored content, host RPC resources, or telemetry delivery enter
through `RegistryBridges`. `omp-driver` and `omp-app` (the `omp envd` daemon) construct those bridges and the
session composition; `omp-envd` does not import app presentation policy.

## Development

Run `just setup-python` once before commands that link embedded Python. Then
use the workspace recipes:

- `just check-pkg omp-envd`
- `just test-pkg omp-envd`

Run joined behavior separately with `just e2e` or the exact narrower E2E
recipe shown by `just --list`.
