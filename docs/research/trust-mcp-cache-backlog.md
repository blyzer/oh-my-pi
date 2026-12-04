# Project-input trust, MCP, cache, hosts and API-key backlog: status on `omp2`

Status: research; the trust, cache and account slices listed below are merged on `omp2` (#262-#284); open residuals are named per row
Date: 2026-10-11 (baseline); statuses resynced 2026-12-03

Baseline: `origin/omp2` at `76ce331505` (merge of #251). Statuses were resynced against `origin/omp2` at `666dce2412` (2026-12-03): every row that names `path:line` was re-read at that commit and its line numbers are at that commit. The "Fixed blockers" table and rows marked UNVERIFIED or "not re-read" were not re-read. Sources:

- `docs/parked/2026-10-06-project-input-trust-audit.md` (findings F1-F14, PR0-PR8, owner questions);
- `docs/parked/2026-10-06-handoff-pending-work.md` (§1-§5);
- `docs/parked/2026-10-09-handoff-pending-work.md` ("Open on 2026-10-11" and "Carried over").

Evidence labels:

- **OBSERVED**: read in the repo or run in this session. The citation is `path:line` under `crates/`, or the command.
- **[INFERENCE]**: reasoned from the code but not exercised.
- **UNVERIFIED**: not determined.

No Rust was built or tested. The only commands run were reads, `rg`, `git`, `gh`, and three throwaway shell or Python probes of filesystem semantics (each under 3 s). Host: `hw.ncpu` 10. `vm.loadavg` was `28.93 19.99 18.87` at the start and `8.21 11.57 13.49` near the end. Another agent was compiling on the same machine.

## Bottom line

- **The auth and envd blockers are fixed on `omp2`.** See "Fixed blockers" (not re-read in the 2026-12-03 resync).
- **Workspace trust is implemented and gates project inputs.** The driver decides trust once per composition (`driver/src/headless/kernel.rs:2479-2481`) from the inventory digest and the grant file (`driver/src/workspace_trust.rs:62-112`). The decision gates native extensions, project `SYSTEM.md`, the plugin registry, `secrets.yml` and adw code phases in the driver, and project MCP, LSP/DAP config, local binaries, `hosts.toml` and `vaults.toml` in envd. It enters the daemon policy digest and `ServerHello`, and clamps an explicit `yolo` to `write` while untrusted. Operators set it with `omp trust`, `--trust-workspace` or the first-run overlay.
- **Remaining exposure from cloning a repo:**
  1. **F11b, cleanse (UNVERIFIED).** Cleanse checkers run through the Environment exec host with a `$PATH`-only resolver, but cleanse has no trust gate and its containment was not exercised.
  2. **F1 residual.** A trusted or user-opted-in project MCP stdio server spawns with user authority. The opt-in is global.
  3. **F12 (decision).** Four PROJECT convars (`ai_model`, `ai_model_roles`, `ai_thinking`, `sv_tools`) remain project-settable.
  4. **§1.4d.** Windows path handling of the contained reader is untested.
- **Fixed since the audit:** F1-UX, F2-F10, F11a/c/d/e/f, the vaults finding, builtin `read_deny`, cache `auto` markers, the Volatile band move, `--api-key` attribution and `cl_disabled_extensions`.
- **Still open or undecided:** F11b cleanse, F12, §1.4d, the `account-pin` TUI message, project-level account pins, and the UNVERIFIED rows.

## Fixed blockers (auth/envd), confirmed

| Item | PR / merge | Code evidence (OBSERVED) |
|---|---|---|
| Logout purges durable account state | #235 / `0f52afc3ba` | `ai/src/auth/manager.rs:3145` calls `purge_account` on the logout path; `ai/src/account/pool.rs:482` |
| Chat login finishes when the loopback callback wins | #238 / `12d76caf69` | `app/src/chat_services/accounts.rs:248-333` selects on session events |
| CLI login callback, Ctrl-C, `/launch` URL | #251 / `76ce331505` (merged 2026-10-11, this session) | `app/src/auth_cli.rs:583-596` takes a pasted `://` value; diff `d133d2e429..76ce331505` touches `ai/src/auth/oauth.rs`, `oauth/callback.rs`, `app/src/auth_cli.rs` |
| `InstrumentedTool` forwards `projection`, `authorize_visibility`, `stream_match_text` | #239 / `fa0492915e` | `envd/src/tools.rs:346-362` |
| `DoneProjected` visibility, `Detached` verdicts | #248 / `de41dc5fac` | `driver/src/headless/kernel.rs:1492`, `:1547-1560` |
| Large extension result spill | #248 | `envd/src/worker.rs:3335-3350` (`CONTROL_RESULT_INLINE_BYTES`, blob storage) |
| External eval requires Python >= 3.10 | #234 / `f0a1cf5944` | `envd/src/eval/process.rs:591` |
| Attached posture notice | #229 / `dec59c1287` | `driver/src/headless/kernel.rs:624` (`install_tool_authority`), `:531-537` (`rewound`/`switched` revoke) |
| BuildBuddy job after #250 | — | `gh run list --workflow buildbuddy-remote.yml --branch omp2`: `506b7c143e` success, `da8bf743bd` success, `76ce331505` in progress |

## Every backlog item: status and evidence

Status words: **open**, **fixed**, **partly fixed** (a residual is named), **obsolete**, **decision** (waiting only on the owner).

### Trust audit findings (F1-F14)

| # | Item | Status | Evidence (OBSERVED unless marked) | Severity now | Owner |
|---|---|---|---|---|---|
| F1 | Project MCP files spawn stdio servers with user authority; `!cmd` and env-name values | **partly fixed** (#178, #273) | Project sources load only for a trusted workspace or under the user-level opt-in `sv_mcp_enable_project_config` (default false; a project overlay is `ProjectVarDenied`): `envd/src/mcp/config/settings.rs:11-20`, `:30-52`, `:72-74`, `:117-128`. Withheld project sources are dropped before name ownership (`envd/src/mcp/config/mod.rs:130-132`, `:469-480`). Project values are always literal (`envd/src/mcp/config/config_values.rs:32-38`). **Residual:** a trusted or opted-in project server still spawns with user authority: `envd/src/mcp/transport/stdio.rs:438-461` adds `config.env` and has no `env_clear` or `sandbox` reference. Whether `resolve_host_spawn_plan` confines it was not read (UNVERIFIED). The `UserOptIn` switch is global, not per workspace. | Medium (needs trust or an opt-in) | envd |
| F1-UX | Project-scope `mcp add` tells the operator it stays inactive until trust or the explicit opt-in; literal project MCP values reach the session as typed notices | **fixed** | `app/src/config_cmd.rs:348`, `:391-395` and `app/src/chat_services/mcp.rs:714` print the shared hint. `envd/src/mcp/manager.rs:977-982` buffers a `LiteralValueNotice` until a session binds; `:3324-3337` posts it as the typed `mcp-literal-value` notice; the sink is bound at `envd/src/lib.rs:1685`. How the TUI renders the notice was not read (UNVERIFIED). | — | app, envd |
| F2 | Native `.omp/extensions` load automatically, with self-declared DATA grants | **fixed** (#272) | `driver/src/headless/kernel.rs:2479-2481` decides trust; `:2515-2518` sets `include_workspace` only when `Trusted`. `driver/src/workspace_trust.rs:62-112` evaluates the inventory-bound grant (fails closed to `Untrusted`). `driver/tests/workspace_trust_gates.rs:477-515` proves an untrusted workspace extension is withheld; `:518-561` proves a digest change withholds it again. A trusted workspace's extensions still load automatically (owner decision 5). | Low | driver |
| F3 | Project LSP/DAP config, and repo-local binaries resolved before `$PATH` | **fixed** (#265, #273) | `envd/src/docserver/types.rs:736-738` admits project-local bins only for a trusted workspace whose user opted in (`sv_lsp_project_binaries`, default false, user-level only: `envd/src/lsp_settings.rs:35-40`, test `:152-158`); `docserver/environment.rs:301-303` derives the root from it. Project LSP and DAP config load only when `Trusted`: `docserver/lsp_config.rs:410`, `docserver/dap_config.rs:336`. `docserver/lsp_supervisor.rs:620-692` proves the roster drops a server only a project bin provides, an untrusted roster has no project source, and an untrusted authority has no local root. DAP resolution takes the same root (`docserver/dap_session.rs:1393`). Spawn confinement of an opted-in local binary was not re-read (UNVERIFIED). | Low | envd |
| F4 | Yolo plus sandbox-off defaults | **fixed** (#181, #197) | `envd/src/exec_settings/sandbox.rs:189-193` (`WorkspaceWrite` default), `:198-202` (`Scoped`). `contract/src/posture.rs:190-203`: a defaulted `yolo` without a confining sandbox is `Write`; `:205-212`: `Host` tools never see the sandbox. | Low (posture) | envd, contract |
| F5 | Context files and SYSTEM/rules follow symlinks out of the repository | **fixed** (#180) | `driver/src/discovery/rules.rs:779`, `:959`; `driver/src/prompt_input.rs:63-91`; `core/src/project_file.rs:145-206` | — | driver |
| F6 | `.omp/SYSTEM.md` replaces the role block; the project wins over the user | **fixed** (#272) | `driver/src/prompt_input.rs:63-80` reads the project candidate only when `Trusted`; `:134-158` applies it to `SYSTEM`, `APPEND_SYSTEM` and `TITLE_SYSTEM`; unit test `:216-`. `driver/tests/workspace_trust_gates.rs:477-515` asserts `custom_prompt` is absent while untrusted and `AGENTS.md` still loads. | Low | driver |
| F7 | `.omp/hosts.toml` shadows user SSH aliases | **fixed** (#273) | The project file is read in `crates/ssh/src/lib.rs` (`envd/src/ssh.rs` no longer exists): `HostStore::load_layered` `:160-170` and `load_effective_hosts` `:253-290` skip an untrusted project file and never shadow a user alias; test `:1493-1537`. The production consumer is `envd/src/tools/roster_host.rs:558-564`. | Low | envd, ssh |
| F8 | Project plugin registry and `enabledPlugins` shadow user installs | **fixed** (#272) | `ext/src/claude_plugin.rs:755-777` reads the project registry only when `Trusted`; `:931-945` does the same for project Claude settings; test `:1697-` covers an untrusted workspace. | Low | ext, driver |
| F9 | Project cfg reads and writes follow symlinks; FIFO and `/dev/zero` | **fixed** (#263) | `driver/src/cfg.rs:261-265` reads project cfg through `read_text(.., Within, ..)`; `:295-322` runs `check_write_target` on the cfg and its lock and opens the lock with `O_NOFOLLOW`; `:221-226` bounds the user read. `core/src/project_file.rs:121-133` opens `O_NOFOLLOW | O_NONBLOCK`. Dangling-lock tests at `cfg.rs:928-965`. | Low | driver |
| F10 | `.omp/secrets.yml` overrides user rules | **fixed** (#272) | `driver/src/secrets/config.rs:105-121` reads the project file only when `Trusted`; test `:205-228`. A refused trusted file is still a hard error (`:110-112`). | Low | driver |
| F11a | adw code phases run unconfined with the full environment | **partly fixed** (#267, #272) | Code phases run through the project Environment's exec host: `driver/src/adw/production.rs:217-248`, `:355-445` (`enforced: self.posture()?`). `admit` refuses command and verification phases in an untrusted workspace (`:624-637`; `:652-657` for verification dispatch). **Residual:** which variables the exec host's child inherits was not traced (UNVERIFIED). | Low | driver (+envd `ExecHost`) |
| F11b | Resolver shadows `$PATH` | **partly fixed** (#267) | `driver/src/cleanse/checkers.rs:23-48`: `FilesystemResolver` takes absolute `$PATH` entries only (no `<root>/<name>`, `node_modules/.bin`, `.venv/bin`). ADW uses it (`adw/production.rs:181`, `:394-399`). Cleanse uses the same resolver (`cleanse/production.rs:145`, `:244-246`) and routes checkers through `environment.exec_host()` (`:276-300`). **Cleanse containment stays UNVERIFIED:** nothing was run; cleanse has no workspace-trust gate (no trust reference under `driver/src/cleanse` except `trusted_extensions: Vec::new()` at `production.rs:187`); it attaches with `RegistryBridges::default()` and `spawn_policy: None` (`:176-190`); and whether the sandbox confines repo-controlled `cargo` build scripts or linter configs is not shown. `run_child` (`:153`) is the model-phase child kernel (`include_workspace: false`, `:105-120`), not the checker spawn. | Low (adw); cleanse UNVERIFIED | driver |
| F11c | Reported posture is not applied to code phases | **fixed** (#267) | `driver/src/adw/production.rs:585-620` derives posture from the control context and sandbox probe; `:400-407` hands it to the backend as `enforced`. | Low | driver |
| F11d | `omp adw run` ignores operator cfg | **fixed** (#267) | `app/src/adw_cmd.rs:195`, `:337` use `process_ctx_with`; `app/src/cleanse_cmd.rs:50` does too. | Low | app |
| F11e | Agent phases admit workspace extensions | **fixed** (#267) | `driver/src/adw/production.rs:538-548` (test `:1711`) and `driver/src/cleanse/production.rs:105-120` (test `:561`) set `include_workspace: false`; the adw child inherits the run's trust decision via `WorkspaceTrustSource::Fixed` (`:546`). | Low | driver |
| F11f | Ctrl-C is not wired | **fixed** (#267) | `app/src/adw_cmd.rs:90-104` selects `tokio::signal::ctrl_c()` and cancels the token. A real-PTY Ctrl-C probe was not run (UNVERIFIED). | Low | app |
| F12 | Five PROJECT convars (`ai_model`, `ai_model_roles`, `ai_thinking`, `sv_tools`, `cl_disabled_extensions`) | **partly fixed** (#281); four remain a **decision** | `cl_disabled_extensions` is user-only: `driver/src/discovery/mod.rs:34-50`, test `:60-75`. The other four still carry `project`: `contract/src/vars.rs:20-23` (`ai_model`), `agent/src/vars.rs:145-149` (`ai_thinking`), `:256-259` (`sv_tools`), `catalog/src/settings.rs:1131-1137` (`ai_model_roles`). Whether an `ai_model` selector can name an arbitrary endpoint: UNVERIFIED. | Low-Medium | owner (con/driver) |
| F13/14 | `.omp/config.toml [extensions]`, `omp.lock`; ancestor scanning of context files | **info** | `ext/README.md:113-116` (inert records excluded from the digest); not re-read in the 2026-12-03 resync (UNVERIFIED) | Info | — |
| New | `.omp/vaults.toml`: uncontained read; project vaults shadow user vaults and may name any absolute root | **fixed** (#263, #273) | `envd/src/vault.rs:174-205` (`load_layered`: untrusted project file unread, user names win, a refused file is skipped), `:1150-1156` (`parse_vaults` via `read_text`); consumer `envd/src/tools/roster_host.rs:565-570`; test `vault.rs:1560`. | Low | envd |

### Handoff §1 (security) and the 2026-10-09 carried-over items

| Item | Status | Evidence | Severity | Owner |
|---|---|---|---|---|
| §1.1 Trust model PR3-PR8 | **fixed** (#272-#277) | Driver: `driver/src/headless/kernel.rs:2479-2481`, `:2962-2964` (decision journaled once), `:3115-3123` (withheld notice). Daemon: `envd/src/daemon_policy.rs:66-69`, `:108-125` fold the trust into the policy digest; `proto/proto/omp/env/v1/env.proto:91-92` carries it in `ServerHello`. Approval floor: `contract/src/posture.rs:190-203`. CLI `app/src/trust_cmd.rs`, RPC `rpc/src/protocol.rs:101-111`, overlay `chat/src/overlays/workspace_trust.rs`. Print and ACP notice rendering UNVERIFIED. | High (closed) | driver, envd, app, ext |
| §1.2 Explicit per-workspace MCP approval | **fixed** (#273, #274) | `envd/src/mcp/config/settings.rs:30-75` gates project MCP by trust; `app/src/trust_cmd.rs:21-60` records and revokes trust (`app/src/cli.rs:788-806`). | Low | envd, app |
| §1.3 F11, F2, F3 | **partly fixed** (#265, #267, #272, #273) | F2, F3 and F11a/c-f above; cleanse containment UNVERIFIED (see F11b). | — | — |
| §1.4a `HostStore::upsert`/`persist_hosts` "follow symlinks" | **fixed** (#263, #273) | `crates/ssh/src/lib.rs:184-194` (`load` takes a `Containment`), `:230-236` (`upsert`), `:315-323` (`persist_hosts` runs `check_write_target` for a confined store); `app/src/ssh_cmd.rs:200-204` passes `Within` for the project scope. | Low | ssh, app |
| §1.4b `.cfg.lock` opened with `create(true)` | **fixed** (#263) | `driver/src/cfg.rs:295-322` validates the lock target and opens it `O_NOFOLLOW` for a project lock. | Low | driver |
| §1.4c User-level `SYSTEM.md` and user cfg not hardened | **fixed** (#263) | `driver/src/cfg.rs:221-226` and `driver/src/prompt_input.rs:93-101` use bounded regular-file reads under `Unconfined`. | Low | driver |
| §1.4d Windows path untested (`O_NOFOLLOW` unix-only) | **open** | `core/src/project_file.rs:121-133` applies `O_NOFOLLOW`/`O_NONBLOCK` only under `#[cfg(unix)]`; its tests are `#[cfg(all(test, unix))]` (`:221`). No Windows run was made. | Low | core |
| §1.4e Refused project `secrets.yml` is a hard error | **by design** | `driver/src/secrets/config.rs:105-112` | — | owner |
| §1.5 `cl_disabled_extensions` PROJECT flag | **fixed** (#281) | `driver/src/discovery/mod.rs:34-50` (user-only; `ProjectVarDenied`), test `:60-75`; slice 15. | Low-Medium | owner |
| §2 In-process builtins ignore `read_deny` | **fixed** (#268) | `shell-builtins/src/host.rs:289-291` (`open_read`) and `:815-` (`open_read_in`) are the builtin read open; `shell-builtins/src/read_policy_tests.rs:1-6`, `:119` cover every reading builtin under a hidden root. | Low | shell-builtins |
| §2 Seatbelt items verified live 2026-10-08 | **fixed** (as recorded; not re-read) | 2026-10-09 handoff, "Carried over" §2 | — | — |
| §2 Memory `reflect`: `MnemopiSettings.llm_mode` not consulted | **UNVERIFIED** | `memory/src/session.rs:151`, `:227` read `llm_mode`; whether the daemon relay path (`envd/src/reflection_relay.rs`) honours it was not traced | Low | envd/memory |
| 10-09 #4 Harnesses without `install_tool_authority` | **fixed** (#264) | `driver/tests/support/mod.rs:41-45`, `app/tests/rpc_spine.rs:850`, `app/tests/acp_spine.rs:1888` install tool authority and assert the typed posture notice. | Low (test fidelity) | driver/app tests |
| 10-09 #5 Disabled-network diag gaps | **accepted, documented** | ADR 0028 (not re-read this session) | Low | — |
| 10-09 #3 Model sees `approval-posture` / unknown-scheme reads possible network access | **partly implemented** (#278); second half superseded | `session/src/projection.rs:592-620` projects the typed posture. The unknown-scheme rule changed: `envd/src/tool_url.rs:452-459` now judges a foreign scheme from the declared-scheme generation and says it is "not a blanket anonymous fetch" (ADR 0050 D5/S3; ADR not read, UNVERIFIED). | — | — |

### Accounts (handoff §3) and the 2026-10-11 login item

| Item | Status | Evidence | Severity | Owner |
|---|---|---|---|---|
| Slice 2: `--api-key` precedence over stored accounts | **fixed** (#280) | `ai/src/auth/broker.rs:343-362`: an invocation lease carries the synthetic `invocation` account and principal. `ai/src/provider/builtin.rs:2363-2392`, `:2483-2500`, `:2633` attribute request, usage and quota to it. Tests: `broker.rs:1013`, `builtin.rs:5020` and `:5201` (429 at `:5101`). | Medium | ai |
| Slice 3: model-pool preference | **obsolete** | No model-pool concept; the account pool is per provider (`docs/py/13-inference.md:453-454`, not re-read) | — | — |
| Slice 4: project-level pins | **open** (unblocked: §1.1 is fixed) | Proposal only; no code was searched (UNVERIFIED). | — | — |
| Chat prompt cancels on a pasted callback URL | **fixed** (#262) | `app/src/chat_services/accounts.rs:394-427` (`Confirmation` arm `:416-424`), test `:466-505`; shared helper `app/src/auth_cli.rs:604-614`. | Low (UX) | app |

### Inference cost and caches (handoff §4) and `omp-cache`

| Item | Status | Evidence | Severity | Owner |
|---|---|---|---|---|
| `ai_cache_retention auto` places cache markers | **fixed** (#279) | `catalog/src/settings.rs:1296-1298` (default `Auto`); `ai/src/settings.rs:560-572` (`Auto` → `Prefer(Short)` for `anthropic` and `bedrock-converse`, else `Unset`); `ai/src/codec/anthropic.rs:3928-3952` (`auto_retention_places_short_breakpoints_only_on_supported_codecs`), `:3954-3961` (four-marker ceiling) | Cost, not security | ai |
| Volatile band (turn, cwd, date, mounts, todos) in the system prefix | **fixed** (#284) | `agent/src/prompt/mod.rs:44-58` (`volatile_items` trails the thread; `system_items` holds the prefix); `agent/src/loop.rs:2541-2580` (`project_request`: system items, mode prompt, thread, then volatile items); `e2e/tests/p5_prefix_stability.rs:823-858` | Cost | agent |
| Measure cache hits under the default config | **not done** | Needs an Anthropic key | — | — |
| Dedicated TUI message for `account-pin` | **open** | `agent/src/loop.rs:354-355`, `:1400-1411` raise the typed notice; print (`app/src/print_mode.rs:2577-2631`) and RPC (`app/src/rpc_mode.rs:645`) carry it. `rg account-pin` finds nothing under `crates/chat`. Whether the generic typed-notice renderer shows it was not read (UNVERIFIED). | Low | chat |
| MCP definition cache (`omp-cache`) | **no action** | `cache/src/mcp_cache.rs:13` (30-day TTL), `:15-30` (keyed by server name and config SHA-256), `:178` (`remove_server`); per-project `state_dir/mcp-cache.sqlite3` (`envd/src/server/session.rs:249`). `envd/src/mcp/manager.rs:1984-1991` publishes cached definitions only for an installed mount, after `install_mount` (`:1126-1135`). [INFERENCE] Gating at mount time therefore covers the cache: an untrusted project server has no mount, so its cached rows are never published. A revoke leaves rows on disk until TTL or `remove_server`. | Info | cache, envd |

## Implementation slices (ordered)

Each slice is one PR of about 500 lines or fewer. "Seam" is the crate whose public boundary the acceptance test exercises, per `AGENTS.md`. Host changes go to `omp-envd`, client protocol to `omp-env`, composition to `omp-driver`, and presentation to `omp-app`.

| # | Slice | Scope and files | Acceptance test (seam) | Depends on | Size | Owner decision? |
|---|---|---|---|---|---|---|
| 1 | **Repo-local LSP/DAP binaries off by default** **(done #265; `envd/src/docserver/types.rs:736-738`, `lsp_supervisor.rs:620-692`)** | `envd/src/docserver/{lsp_binary,lsp_process,lsp_supervisor}.rs`: pass no local roots unless a user-level convar (proposal: `sv_lsp_project_binaries`, default false, not PROJECT) enables them; same for DAP `program` resolution. Slice 4 later replaces the convar with the trust decision | envd unit: a root with `package.json` and `node_modules/.bin/<cmd>`, plus a `PATH` dir holding `<cmd>`, resolves the `PATH` one; the roster drops a server only the local root provides; with the convar on, the local one wins (the existing `lsp_binary.rs:144` test moves under it) | — | S | **Yes** (Q1): breaks users who rely on a project-pinned `typescript-language-server` |
| 2 | **adw and cleanse containment** **(done #267; `driver/src/cleanse/checkers.rs:23-48`, `driver/src/adw/production.rs:624-637`, `app/src/adw_cmd.rs:90-104`; cleanse containment UNVERIFIED, see F11b)** | `driver/src/cleanse/checkers.rs`: resolve code-phase binaries from `$PATH` only, or behind slice 1's rule. `driver/src/adw/production.rs`: run command phases through envd's exec authority (sandbox and posture), and give child kernels `include_workspace: false`. `app/src/adw_cmd.rs`: `process_ctx_with` instead of `Ctx::new()`, and cancel the token on Ctrl-C | driver: a repo-root executable `cargo` is not chosen for `command = ["cargo", …]`; a phase that declares `write = "workspace-write"` fails to write outside the workspace; the child `KernelOptions` excludes workspace extensions. app: a user `config.cfg` with `sv_sandbox_mode off` changes the reported posture. Ctrl-C needs a PTY probe (`.omp/tools/tui.ts`) | — | L | **Yes** (Q2) |
| 3 | **Trust plumbing in the driver** **(done #272; `driver/src/headless/kernel.rs:2479-2518`, `driver/tests/workspace_trust_gates.rs:477-561`)** | New `KernelOptions.workspace_trust` (host-supplied, never a convar). At `compose_kernel`: compute `inventory` and `evaluate` against `grants.toml` (and session rows), journal the decision once, and post a one-line "withheld" notice. Gate native `.omp/extensions` (`native.rs:289`), `SYSTEM`/`APPEND`/`TITLE_SYSTEM.md` (`prompt_input.rs:63`), the project plugin registry and `enabledPlugins`, the `secrets.yml` override, adw code phases. Subagents inherit the decision | driver: `compose_kernel` with `Untrusted` admits no workspace extension, ignores `.omp/SYSTEM.md`, journals `TrustDecision::Untrusted`; a `Trusted` row whose digest matches admits them; editing `.omp/mcp.json` gives `DigestChanged`. Update `e2e/…` | — | L | **Yes** (Q2-Q6) |
| 4 | **Trust gating in envd** **(done #273; `envd/src/mcp/config/settings.rs:30-75`, `crates/ssh/src/lib.rs:253-290`, `envd/src/vault.rs:174-205`)** | `envd`: replace the `McpSettings.enable_project_config` bool with a typed policy (trusted, or the user opt-in); gate project LSP/DAP sources and local roots (subsumes slice 1); gate the project `hosts.toml` and `vaults.toml` layers. `env`: fold the trust decision into `DaemonPolicy` (`env/src/project_state.rs:22-34`), so trusted and untrusted clients never share a daemon (the #213/#215 pattern) | envd: an untrusted environment open mounts no project MCP server, its LSP roster has no project source or local root, and a project alias in `hosts.toml` does not resolve; env: two clients with different trust get different sockets and `ServerHello.policy_digest` | 3 | L | **Yes** (Q6, Q9, Q13) |
| 5 | **Builtins honour the read policy** **(done #268; `shell-builtins/src/host.rs:289-291`, `:815-`; `read_policy_tests.rs:1-6`)** | `shell-builtins/src/host.rs`: add `Host::open_read(path)` → `PathPolicy::open(path, OpenRequest { access: Read, .. })` (`shell/src/interp.rs:98-107`). Migrate every builtin read site (99 counted: `cat`, `head`, `tail`, `grep`, `rg`, `sed`, `sort`, `jq`, `diff`, `comm`, `cksum`, `wc`, `uniq`, `tac`, `sponge`, `tee`, `find`, ...); no dual path | envd: `cat <read_deny root>/file` in an exec session under `workspace-write` ends `Denied`; shell-builtins: the `HiddenRoot` policy (`shell/src/commands.rs:1350-1380`) refuses `cat`/`head`/`grep` reads | — | L | — |
| 6 | **Contained-reader residue** **(done #263, #273; `driver/src/cfg.rs:295-322`, `crates/ssh/src/lib.rs:315-323`, `envd/src/vault.rs:174-205`)** | envd: `vault.rs` `parse_vaults` through `project_file::read_text` (project `Within`, user `Unconfined`); `crates/ssh` `HostStore::load` takes a `Containment`, `ssh_cmd.rs` passes `Within` for the project scope; `persist_hosts` refuses a symlinked parent or target (`check_write_target`). driver: `cfg.rs` opens the lock with `O_NOFOLLOW` (or `check_write_target` on the lock path); user cfg and user `SYSTEM.md` through `read_text(.., Unconfined, ..)` | envd: a FIFO or outside symlink at `.omp/vaults.toml` is skipped with a warning and the environment opens (mirror `crates/ssh/src/lib.rs:1570-1610`); `omp ssh add` into a repo whose `.omp` links outside is refused. driver: a dangling `.omp/config.cfg.lock` symlink is refused | — | M | — |
| 7 | **`omp trust` CLI, `--trust-workspace`, RPC/ACP trust request** **(done #274, #275; `rpc/src/protocol.rs:101-111`, `app/src/rpc_mode.rs:84-88`, `app/src/trust_cmd.rs:21-60`; print/ACP notice rendering UNVERIFIED)** | `app/src/cli.rs` and a new `trust_cmd.rs` over `GrantsFile::persist_workspace_trust`/`revoke_workspace_trust`; `--trust-workspace` (session only); one structured notice in print, RPC and ACP; `proto`/`rpc`: a typed trust request | app: `omp trust` then `omp chat` in the same tree loads the project MCP; `omp trust --revoke` withholds it again; `omp print` in an untrusted tree prints the notice and denies | 3, 4 | M-L | **Yes** (Q9) |
| 8 | **First-run TUI trust overlay** **(done #276; `crates/chat/src/overlays/workspace_trust.rs:10-70`, `app/src/chat_trust.rs:47-100`; real-PTY proof UNVERIFIED)** | `crates/chat` and app; default "Do not trust" | Real-PTY proof through `.omp/tools/tui.ts`; the journal shows the decision | 7 | M | — |
| 9 | **Approval floor for untrusted workspaces** **(done #277; `contract/src/posture.rs:190-203`, test `envd/src/admission.rs:1046-1100`)** | `envd/src/admission.rs`: an `Untrusted` decision clamps an explicit `yolo` to `write` | envd: `resolve_approval` with explicit `yolo` plus `Untrusted` prompts for an exec-tier call | 3, 4 | S | **Yes** (Q7) |
| 10 | **MCP UX** | **done (#282; `envd/src/mcp/manager.rs:977-982`, `:3324-3337`; `app/src/config_cmd.rs:391-395`)** — app `mcp add --scope project` and `/mcp add` print the inactive-until-trusted hint; envd projects `LiteralValueNotice` as a typed session notice that the TUI renders | app: the add output contains the hint; envd: a notice reaches the session for a literal project value | 3 (wording), else none | S | — |
| 11 | **Chat callback paste (done #262 / `2213dd1519`; `app/src/chat_services/accounts.rs:394-427`, `auth_cli.rs:604-614`)** | A `://` answer at the confirmation prompt becomes `AuthInput::CallbackUrl`, as in `auth_cli.rs:604-614`. | app unit test at `accounts.rs:466-505` | — | S | — |
| 12 | **Cache: `auto` places markers (done #279; `ai/src/codec/anthropic.rs:3928-3952`)** | `ai/src/settings.rs:560-572` maps `Auto` to `Prefer(Short)` for codecs with automatic breakpoint support; unsupported codecs remain marker-free. Anthropic placement is capped at four markers | ai: Anthropic behavior test proves `auto` emits 1–4 `cache_control` markers on a long multi-turn request, explicit `none` emits 0, and unsupported codec `auto` emits 0 | owner | S | **Yes** (Q10) |
| 13 | **Cache: Volatile band out of the system prefix (done #284; `e2e/tests/p5_prefix_stability.rs:823-858`, `agent/src/loop.rs:2541-2580`)** | `agent/src/prompt/mod.rs`, `status.md`, `loop.rs`: deliver turn, cwd, date, mounts, todos, directors, and recall as trailing message-stream notices; `date` stays journaled once in `prompt-facts` | agent/e2e: `p5_prefix_stability` holds system-prefix bytes constant across a todo update and a new turn while the latest message carries the volatile facts; prompt goldens updated | — | M | **Yes** (Q10) |
| 14 | **`--api-key` attribution (done #280; `ai/src/auth/broker.rs:343-362`, `ai/src/provider/builtin.rs:2483-2500`)** | `ai/src/auth/broker.rs:343-362`: invocation-key leases use the synthetic `invocation` account and do not refresh or reject a stored source; `ai/src/provider/builtin.rs` propagates that identity into request, usage, quota, and error attribution | ai: usage and quota observations for an invocation-key call do not land on the stored account (done; broker/provider tests cover a 429 rejection) | owner | S | **Yes** (Q11) |
| 15 | **`cl_disabled_extensions` loses PROJECT (done #281; `driver/src/discovery/mod.rs:34-50`, test `:60-75`)** (F12) | `driver/src/discovery/mod.rs:42`; user-only extension configuration UI | driver: `.omp/config.cfg` setting it is `ProjectVarDenied`, changes nothing; user config remains effective | owner | S | **Yes** (Q8) |
| 16 | **Posture-notice harness fidelity (done #264 / `186928bfaa`; `driver/tests/support/mod.rs:41-45`, `app/tests/rpc_spine.rs:850`, `app/tests/acp_spine.rs:1888`)** | Route test kernels in `app/tests/{rpc,acp}_spine.rs` and `driver/tests/*` through `install_tool_authority` or a shared test builder | Those tests observe one `approval-posture` notice under a defaulted `yolo` with no sandbox | — | S | — |

Slice 8's terminal startup selector runs before launch discovery and kernel
composition. Untrusted workspaces, changed input digests, and unpinned workspaces
under a subtree ask only when the inventory contains gated inputs. Enter defaults
to **Do not trust**; Esc and Ctrl-C also continue without trust. Session approval
does not write grants; workspace approval persists an exact inventory-bound row;
the subtree choice pins only this workspace under the existing subtree. Changed
inputs or grants while the prompt is open refuse approval. The selected decision
flows through `KernelOptions.workspace_trust` into the existing session journal.
Already trusted workspaces and explicit revocations do not prompt.

Order rationale:

- 1 and 2 are the cheapest cuts of exposure from an untrusted repo, and need no trust machinery.
- 3 and 4 are the structural fix and unlock 7-10.
- 5 closes a bypass of a configured confidentiality control, but only matters when `read_deny` is set.
- 6 is hygiene.
- 11-16 are UX, cost or decisions.

## Resolved owner questions

Answers below are implemented on `omp2` (see "Owner decisions" for evidence). Question 12's second half was later changed by ADR 0050 (see the 10-09 #3 row).

1. **Slice 1:** may repo-local LSP binaries stop being preferred before trust lands? If not, should they at least resolve only after `$PATH`?
2. **F11:** fix inside `omp adw run` now (slice 2), or fold it into ADR 0040 Slice 1 PR 1d and Slice 2? The research table in `docs/research/provider-neutral-build-execution.md:375` (G4) already requires the same end state.
3. **Untrusted workspaces** (audit Q2): load `AGENTS.md`, rules and skills contained, or withhold them?
4. **Re-ask on a digest change** after `git pull` (audit Q3)? PR2's `DigestChanged` assumes yes. Should `Subtree` trust exist (audit Q4)? `ext` already implements it with the `/` and `$HOME` refusals.
5. **Native `.omp/extensions`** (audit Q5): keep automatic scan behind trust, or require an explicit link or lock record?
6. **Project MCP values** (audit Q6): keep `!cmd` and env-name substitution forbidden even for trusted workspaces? Today they are always literal (`envd/src/mcp/config/config_values.rs:32-38`).
7. **Approval floor:** should an untrusted workspace override an explicit user `yolo`?
8. **`cl_disabled_extensions`** (audit Q7): keep the PROJECT flag?
9. **Wire contract** (audit Q9): is a typed trust request on `proto`/`rpc` acceptable, and should the trust decision enter `DaemonPolicy` and `ServerHello`?
10. **Cache:** should `ai_cache_retention auto` place markers, and may the Volatile band move into messages (goldens and the ADR 0024 prefix contract change)?
11. **`--api-key`:** which account should an invocation key's usage be recorded under?
12. **Carried over (10-09, item 3):** should the model see `approval-posture`? Are unknown-scheme reads non-fetch?
13. **Vaults:** should a project `.omp/vaults.toml` be able to shadow a user vault name, or only add new names? The same question applies to `hosts.toml` (F7).

## Owner decisions (2026-10-11)

Answers to the questions above, with their status at `666dce2412`.

| # | Decision | Applies to slice | Status and evidence |
|---|---|---|---|
| 1 | Repo-local LSP/DAP binaries off by default; user-only `sv_lsp_project_binaries` opts in. | 1 | done #265; `envd/src/docserver/types.rs:736-738`, `lsp_supervisor.rs:620-692` |
| 2 | Fix F11 inside `omp adw run` now. | 2 | done #267 for adw; cleanse containment UNVERIFIED (F11b); `driver/src/adw/production.rs:355-445`, `app/src/adw_cmd.rs:195` |
| 3 | Untrusted workspaces still load `AGENTS.md`, rules and skills, contained to the repo. | 3 | done #272; `driver/tests/workspace_trust_gates.rs:477-515` (`AGENTS.md` loads while untrusted) |
| 4 | Re-ask on a digest change: trust is bound to the inventory digest, and a change after `git pull` gives `DigestChanged`. `Subtree` trust exists: the domain already models it, and slice 7 exposes it (`omp trust --subtree`). | 3, 7 | done #272, #274; `workspace_trust_gates.rs:518-561`; `app/src/cli.rs:792-806` |
| 5 | Native `.omp/extensions` load automatically once the workspace is trusted. No per-extension link is required. | 3 | done #272; `driver/src/headless/kernel.rs:2515-2518` |
| 6 | Project MCP values stay literal: `!cmd` and env-name substitution are forbidden even when trusted. | 4 | done #273; `envd/src/mcp/config/config_values.rs:32-38` |
| 7 | An untrusted workspace clamps an explicit user `yolo` to `write`. | 9 | done #277; `contract/src/posture.rs:190-203`, test `envd/src/admission.rs:1046-1100` |
| 8 | `cl_disabled_extensions` loses the PROJECT flag; only the user config (`~/.o2/config.cfg`) may set it. | 15 | done #281; `driver/src/discovery/mod.rs:34-50` |
| 9 | A typed trust request on `proto`/`rpc` is accepted, and the decision enters `DaemonPolicy` and `ServerHello`. | 4, 7 | done #273-#275; `rpc/src/protocol.rs:101-111`, `proto/proto/omp/env/v1/env.proto:60-66`, `:91-92`, `envd/src/daemon_policy.rs:108-125` |
| 10 | `ai_cache_retention auto` places markers, and the Volatile band moves into messages. | 12, 13 | done #279, #284; `ai/src/codec/anthropic.rs:3928-3952`, `e2e/tests/p5_prefix_stability.rs:823-858` (golden and ADR 0024 contract updates not re-read) |
| 11 | Invocation-key usage is recorded under a synthetic `invocation` account. | 14 | done #280; `ai/src/auth/broker.rs:343-362` |
| 12 | The model sees the `approval-posture` notice. Reads of an unknown scheme count as possible network access, unless the code shows the scheme stays local. | posture notice | notice done #278 (`session/src/projection.rs:592-620`); unknown-scheme rule changed by ADR 0050 D5/S3 (`envd/src/tool_url.rs:452-459`) |
| 13 | A project `vaults.toml`/`hosts.toml` may only add new names, never shadow a user name. | 4 | done #273; `envd/src/vault.rs:174-205`, `crates/ssh/src/lib.rs:253-290` |

## Commands that took more than one minute

None. The longest command was a 5.5 s `git fetch`; the FIFO probe ran for 2.3 s by design. The 2026-12-03 resync ran only reads, `rg` and `git`; no Rust was built or tested.
