# 0040. Build and test commands are placed by an omp-owned execution router; BuildBuddy is one replaceable REAPI backend

Status: accepted by the owner on 2026-12-07, without the measured remote-build relief tests. The relief threshold, the quiet-host run and the relief verdict no longer gate acceptance. The 2026-11-04 production gate (a producer and a real reattach) is not changed by that answer; see "Status in omp"
Date: 2026-10-08
Area: runtime

## Context

The owner's development machine is a 16 GB Apple-silicon Mac, and it swaps under serialized cargo
builds of this workspace. On 2026-10-08 the owner asked for part of the compilation and
test/verification work to move to BuildBuddy Remote Execution or Remote Cache **soon**, with three
conditions:

- **No Bazel migration.**
- **BuildBuddy is never a hard dependency.** OMP² and the future `omp adw` products (Rust/Cargo,
  Maven/Gradle, Kotlin, Go, .NET, npm/pnpm, Python, Bazel) own the abstraction: a build-system
  adapter produces an execution plan, a router places it, and a backend runs it. Backends are
  local, BuildBuddy, and later SSH, Kubernetes or any other REAPI server.
- **Practical first.** The owner's clarification overrides a framework-first reading. Every option
  is ranked by how much local CPU, RAM, disk and wall time it removes in the near term, and at what
  adoption friction.

Citation rules for this record:

- Repository claims cite `path:line` at `omp2` `929f902235`.
- External claims cite the pinned sources in the next table.
- **[I]** marks an inference.
- **UNVERIFIED** marks what could not be checked without a BuildBuddy account or a live run.


### Owner question: remote execution in core or an extension?

Should remote build execution remain in omp core, or move outside as an extension? The [2026-11-05 amendment](#amendment-2026-11-05-vendor-integration-leaves-core) records the owner's ruling. Dimension 1 is decided. Dimension 2 has code (`crates/driver/src/delegated_backend.rs`, `extensions/buildbuddy/`; checked 2026-12-07), but it is unproven live: the ADR 0081 S3 live run, remote envd and cancel through the extension are open. The ruling does not reverse the existing acceptance gate. The following observations describe the tree at `3271627d1e`, not the historical source pin above.

- `crates/exec/src/backend.rs:ExecutionBackend` is a generic, statically dispatched trait, not an enum or a dyn-compatible trait. An external crate can implement it, and `crates/agent/src/jobs.rs:JobBoard::attach_execution_run` accepts a generic `ExecutionRun`. A runtime-loaded backend cannot be dropped in as `dyn ExecutionBackend`. [INFERENCE] A concrete in-core adapter could delegate to an external implementation. See ADR 0047 for the trait definition.
- Among omp crates, `crates/exec-reapi/Cargo.toml` depends on `omp-exec`, `omp-adw`, `omp-core`, and `omp-observability`; `crates/exec-buildbuddy/Cargo.toml` depends on `omp-exec`, `omp-adw`, `omp-core`, and optionally `omp-exec-reapi`. Neither backend depends on envd, driver, session, journal, or agent. They can be separated from envd without first replacing envd internals, though their other dependencies and composition still need handling. `crates/exec-local/src/lib.rs:LocalBackend` uses `omp_envd::exec::ExecHost`, and `crates/exec-ssh/src/lib.rs:SshBackend` uses `omp_envd::ssh::SshService`; moving those backends independently requires replacing or exposing those dependencies.
- `crates/driver/src/adw/remote.rs:ProductionAdwHost::run_remote` calls `repo_pins`, which reads `rust-toolchain.toml`, `.github/workflows/ci.yml`, and `crates/py/scripts/fetch-python.sh` and requires their expected pin formats. Its `eligible` function admits a defined set of `just` recipes. This path is specific to this repository's layout and recipes, not a general arbitrary-project build path. A different repository that reproduces those inputs could satisfy the same checks.
- No workspace crate declares a dependency on `omp-exec-buildbuddy` (`Cargo.toml` and `crates/*/Cargo.toml`). `crates/exec/src/report.rs:BuildReport` and `BuildStatus` have no consumers outside `crates/exec`, apart from their re-export in `crates/exec/src/lib.rs`.
- Correction of record: the installed `omp-claude-bridge` version 2026.10.17 is a TypeScript extension. Its `package.json` names `src/index.ts`; that file uses `pi.registerProvider`, `pi.registerTool`, and `@anthropic-ai/claude-agent-sdk` with `pathToClaudeCodeExecutable`. It delegates to a subprocess in the TypeScript host. The Rust omp has no JS/TS plugin runtime (`AGENTS.md`, Locked Deviations from pi). It is not evidence that `crates/py` and envd can host a backend.

The decision has three separate dimensions. Code location controls maintenance ownership. Moving a crate to another repository alone does not stop it shipping: if omp links that dependency, its vendor client is still part of the product binary. The shipping choice is whether the vendor client is linked or supplied outside the binary. The integration choice is how an out-of-core backend is reached. Phase 0 answers that third question below. The 2026-11-05 amendment decides ownership and scopes shipping.

Keeping remote execution in core retains direct integration and a single delivery, but core maintains and ships the linked remote code and its dependencies. Moving vendor execution outside the binary can avoid shipping that client in core, but requires an adapter and a separately delivered implementation, with compatibility, lifecycle, security, and operational responsibilities to define and verify. Moving only the repository changes maintenance, not binary contents. These are costs to evaluate, not a recommendation.


### Phase 0: out-of-core host feasibility

**STOP. No existing host carries an out-of-core execution backend as it stands.** The embedded-Python host handles short request/response calls, but cannot carry a long-running capability. The macOS arm64 probe used `EnvServer::open_local`, real env/v1 clients and extension-written markers. Its [instrument at `d63dc9b1c8`](https://github.com/blyzer/oh-my-pi/blob/d63dc9b1c8/crates/e2e/tests/phase0_pyext_host.rs) ran 12 tests in 98.374 s with none skipped. These tests recorded outcomes; a pass does not mean every capability worked. The full report and logs were recorded locally in `/private/tmp/p0-logs/phase0-pyext-host-feasibility.md` and `/private/tmp/p0-logs/`. They are not durable repository artifacts. The probe did not run on Linux or through production `open_project`; [INFERENCE] `open_local` and `open_project` share the invocation, cancellation, and deadline paths in `server.rs` and `worker.rs`.

The results are ranked by their importance to a minutes-long backend:

1. **Reattach: FAIL.** Closing the connection cancelled the body after 21 ms. Reinvoking the same ID on a new connection started the body again (`body_starts_total=2`), rather than recovering its result. Even relinquishing the invocation kept it alive only while the connection lived. The env/v1 `ClientFrame` has no attach frame, and `Drop for ExtHostInvocation` sends Cancel (`crates/envd/src/worker.rs`). `JobBoard` has a durable reattach handle only for `JobKind::Execution`, attached through a Rust `ExecutionBackend` (`crates/agent/src/jobs.rs`).
2. **Cancel: PARTIAL.** Async Cancel, Interrupt, and handle drop reached the body at about 0.22 s. A sync call observed no exception; the host was killed and respawned (pid 88090 to 88205). In a separate concurrent-call probe, a sibling async call was aborted when its host disconnected. With a 1500 ms deadline, the caller received an abort at 1538 ms, but the body completed at 4.006 s and `ctx.deadline_in()` returned `None`. `DispatchRouter::expire` answers the waiter without sending cancellation to the host (`crates/envd/src/exthost/dispatch.rs`).
3. **Register: PARTIAL.** The hidden `--trusted-extension` route registered seven tools. The documented `omp.toml` route failed for all three tested row shapes, including a repeat with forced trusted tier. `native.rs:lower_manifest` expects a name and `family` property; `crates/py/python/omp/_registry.py:2527` rejects `family` and requires `name@family.rev`.
4. **Return structured JSON: WORKS.** The trusted route returned `CallOutcome::Ok` in 41 ms, with nested objects, arrays, null, integers, and UTF-8 preserved.
5. **Receive payload: WORKS.** The probe asserted that the received object equalled the submitted stdout, stderr, exit code, and format payload, including UTF-8.

The envd named-process supervisor is the candidate carrier, not the Python invocation host. The probe closed the starting client, then attached by name from a new connection and replayed 20 ticks and `Exited(0)`. A separate `stop_process` call delivered TERM to the subprocess, whose trap wrote `term-observed`. Python calls to `omp.env.proc.start`, `adopt`, and `stop` were denied both with and without a harness-only host grant. `Grants::from_effect_envelope` never emits `env.process` (`crates/envd/src/policy.rs`), so an extension cannot reach the supervisor. [INFERENCE] A process launched by core can use this lifecycle, but survival across an omp restart was not tested. [INFERENCE] This carrier still needs a typed result channel and an execution JobBoard reattach handle.

Phase 0 made none of the core changes required by these pivot routes:

1. Make `native.rs:lower_manifest` and the Python validator agree on the `omp.toml` tool row.
2. Add invocation reattach with a server-owned registry that outlives the connection, an env/v1 attach frame, retained verdicts, and a JobBoard handle.
3. Send `CancelDispatch` on deadline expiry and expose the deadline to `ctx`.
4. Add an effect class that maps to `env.process` for extension process delegation.

These are distinct route requirements, not a claim that every possible pivot needs every item. A standalone executable launched through core process tools avoids extension grants, but still needs a typed result channel and execution-job reattach.

Correction of record: `RegistryBridges::{dynamic_tools,dynamic_tool_factories}` is a Rust composition seam, not the Python registration path. `DynamicTool::new<T: Tool>` takes a Rust tool and `crates/driver/src/headless/kernel.rs` supplies the `task` and `hub` tools. Python registers `@omp.tool` or `@omp.device` through an admitted `ExtHostSpec` and the CONTROL child. The earlier attribution of that Rust seam to Python registration was wrong.

### Source pins

| Key | Source |
|---|---|
| BB | `https://github.com/buildbuddy-io/buildbuddy/blob/7f12d987923b291095dcee0f2674b2dc06d1bd4d/` (HEAD on 2026-10-08). The public docs at `https://www.buildbuddy.io/docs/<id>/` are built from `docs/<id>.md` in this tree. |
| REAPI | `https://github.com/bazelbuild/remote-apis/blob/6def1c5d27a527c400875c24ae8b1a160145d7e1/build/bazel/remote/execution/v2/remote_execution.proto` (`README.md` in the same tree is "REAPI README") |
| LRO | `https://github.com/googleapis/googleapis/blob/6553725b30f5bdad83dbc42c8c7ee3cada14b82e/google/longrunning/operations.proto` |
| SCC | `https://github.com/mozilla/sccache/blob/214cde1c19b4c5962283d22b67801ce53ed17d51/` |
| BR | `https://github.com/buchgr/bazel-remote/blob/47e1d1a8d60899354524fa0c9e8115dfed43fcb9/README.md` |
| Cargo | `https://doc.rust-lang.org/cargo/reference/config.html#env` and `https://doc.rust-lang.org/cargo/reference/unstable.html#checksum-freshness` |

### Problem

Three facts make this harder than pointing cargo at a remote cache.

1. **Cargo is not a REAPI client, and nothing in omp speaks REAPI.** No crate references REAPI,
   BuildBuddy or Bazel's remote APIs. The only `bazel` hits are a Starlark language alias
   (`crates/ast/src/language/mod.rs:487`) and memory-import test text. The repo tracks no
   `.bazelrc`, `MODULE.bazel` or `BUILD` file.
2. **The heavy local work is the test and lint half, and much of it is link-bound.** Test builds
   compile every member a second time under LLVM (`.cargo/config.toml:96-106`). Clippy keeps its
   own target dir (`justfile:61-67`). Every test binary of a crate downstream of `omp-py`
   statically links the ~650 MB CPython (`.github/workflows/ci.yml:244-249`). The direct dependents
   are `omp-app`, `omp-envd`, `omp-tools` and `omp-e2e`; `omp-driver` and `omp-chat` link it
   through them (their `Cargo.toml`). Crates such as `omp-core` do not. sccache cannot cache crates
   that invoke the system linker: `bin`, `dylib`, `cdylib` and `proc-macro` (SCC `docs/Rust.md:11`).
3. **This laptop cannot produce Linux results, and Linux executors cannot produce its macOS
   binary.**
   - On the Personal (free) tier and in the docs, BuildBuddy Cloud's managed executors are Linux;
     `darwin` and `windows` are self-hosted only (BB `docs/rbe-platforms.md:239`;
     `docs/remote-bazel.md:199`).
   - BuildBuddy's own sources also advertise **managed Mac executors on paid tiers**: the pricing
     table lists "Mac cores" at $45/core for Team and "Unlimited" for Enterprise, with none for
     Personal (BB `website/src/pages/pricing.tsx:166-169`). The v2.7.0 release notes name
     "BuildBuddy managed Mac executors" (BB `website/blog/buildbuddy-v2-7-0-release-notes.md:20`).
     The docs route them through sales: "Mac executors are not included in BuildBuddy Cloud's
     free-tier offering… contact our sales team" (BB `docs/troubleshooting-rbe.md:31-33`), and
     "contact us… about BuildBuddy-managed Macs" (BB `docs/remote-runner-introduction.md:414-417`).
     Whether a Team account can buy them self-serve, and on what terms, is UNVERIFIED.
   - The macOS link uses Homebrew `ld64.lld` at an absolute path (`.cargo/config.toml:28-35`).
   - 354 `target_os = "macos"` sites (envd 65, shell-builtins 60, webview 59, sandbox 39, ai 29)
     are exercised only by a macOS run.

### Where the Mac's build load comes from (evidence)

**Repository evidence.** All measured on this host model (M1 Pro, 8P+2E cores, 16 GB) unless a
row says otherwise.

| Work | Measurement | Source |
|---|---|---|
| Cold `cargo build -p omp-app --bin omp` | 309-731 s (Cranelift mean 535 s), 944 units | `docs/audits/cranelift-panic-cleanup-mac-followup.md:45-66` |
| One inner-loop turn: edit `omp-core`, rebuild `omp`, rebuild the e2e tests | 352.9 s, of which the test build is **165.4 s (47%)** | same file, `:45-54` |
| Why the test half is heavy | It is dominated by linking the `omp-e2e` test binaries, each with the embedded CPython; memory pressure is a candidate cause of the noise [I] | same file, `:72`, `:76-80` |
| First test build after a dev build | 238.2 s. Test builds recompile the members (51 units against 17). | same file, `:50`, `:70` |
| Warm sccache with a fresh target dir | 131-143 s against 261-577 s cold | `docs/audits/sccache-mac-measurement.md:60-90` |
| Second worktree with a shared sccache | Only 70% hits, likely because `CARGO_MANIFEST_DIR`/`OUT_DIR` absolute paths enter the key [I]; new content is about 35% slower | same file, `:90-95` |
| Edit loop on the `omp-envd` tests, Linux runner, repository default (no incremental) | 167 s and 178 s per one-line edit | `docs/audits/remote-cache-trial.md`, second round, arm 4 |
| The same with `CARGO_INCREMENTAL=1` | 72 s and 70 s; 379 s once to enter the regime; target dir 27 GB to 39 GB | same |
| Remote caches and remote execution | Bazel with BuildBuddy's cache recovers a build in 4 to 16 s. BuildBuddy remote execution gave no gain on `omp-shell` (158 s against 167 s locally), and `omp-envd` cannot run remotely without the CPython tree as action inputs. sccache on the GitHub Actions backend: 25 to 44 s on a fresh runner against 108 s uncached | same, arms 1 to 3 |
| Linux reference host (4 vCPU, 15 GiB) | Cold `omp` 405.8 s (target dir 5.1 GB on disk). Cold e2e test build 427.6 s (target dir 7.3 GB). Cold workspace test build 656 s (target dir 18 GB). The GB figures are disk, not RAM. | `docs/audits/cranelift-panic-cleanup.md:8`, `:486-508` |

**Observed on the owner's machine (2026-10-08).** This is not repository evidence.

- **The machine.** `sysctl` reports `MacBookPro18,3`, 16 GB, 10 CPUs. That is the self-hosted CI
  runner model named in both audits.
- **CI runs on it.**
  - A GitHub Actions runner service for `blyzer/oh-my-pi` is installed and listening.
  - Counting method: one `~/actions-runner-omp/_diag/Worker_2026100[345]*` log per job (the file
    name carries the job's start date, UTC), named by its `jobDisplayName`, with duration taken
    from the log's first to last timestamp, so setup and cleanup are included.
  - That gives 57 `Rust workspace and acceptance proofs` jobs: median 14.2 min, p90 about 21 min,
    879 min in total, longest 120 min. The Rust jobs alone used 495 min of the machine on
    2026-10-05, and all omp jobs together used 555 min that day (979 min over the three days).
  - The same logs show 29 `Record P8 baseline` jobs (median 2.4 min) and one packaging job
    (30 min).
  - The latest omp job ended 2026-10-05 17:49 UTC. Whether `vars.MACOS_RUNNER` still points here
    is UNVERIFIED (`gh` did not answer).
  - Two more runner services, for unrelated repositories, ran jobs on 2026-10-08.
- **Disk.**
  - `~/Library/Caches/omp-ci` holds 96 GB.
  - The main checkout's `target/` holds `debug` 28 GB, `release` 8.2 GB and `clippy` 2.6 GB.
  - Four `omp2-wt-*` worktrees hold 17-22 GB of `target/` each.
  - 36 GiB of disk was free.
- **Memory.** 13.7 of 15.4 GB of swap was in use while this record was written (2026-10-08). It says nothing about the later G1 runs, whose host load was not recorded (M1 to M3).
- **No RAM measurement.** The repository has no peak-RSS measurement of any recipe.

**Reading [I].** Two sources load the laptop:

1. **CI jobs** (the macOS `rust` job: clippy, workspace nextest, doctests and e2e; `ci.yml:230-375`).
2. **Repeated test-profile and clippy builds in several worktrees.**

The second source can move to a Linux executor for its Linux-valid part. The first cannot move to
BuildBuddy Cloud as a whole, because it is a macOS job. Moving it to a hosted macOS runner or
another Mac is an owner decision outside this ADR, listed as R0 below. Note that the Linux
workspace test suite is gated nowhere:
- `ci.yml` runs workspace nextest only in the macOS job (`:338`).
- Its Linux jobs run clippy and e2e subsets (`:440`, `:515-522`, `:588`).
- `AGENTS.md:86` claims otherwise.

### What exists in the tree to build on

| Need | Existing piece | Reuse |
|---|---|---|
| Working-tree capture | `WorkspaceOperations::snapshot` (`crates/envd/src/workspace/operations.rs:384`) and the private `snapshot_at` it calls (`:762`). The walk uses `.hidden(true).gitignore(true).skip_git(true)` (`:776-779`). Each file's content goes into envd's SHA-256 blob store through `hash_file` (`:924-952`, with an mtime/size fingerprint cache), and a sorted `{path, mode, sha256}` manifest blob is written (`:263-272`, `:762-842`). Walker semantics: `hidden(true)` *includes* dot files (`crates/walker/src/lib.rs:616-632`). `use_gitignore` honours `.ignore`, `.gitignore`, the repo excludes and the global excludes (`crates/walker/src/lib.rs:514`, `:3122-3175`). Two consequences: tracked files that match an ignore rule are dropped, and `.ignore` files, which git does not read, also drop files. Symlinks are skipped silently (`FollowLinks::Never`, `crates/walker/src/lib.rs:550`; the `FileType::File` filter at `operations.rs:794`). The public `snapshot()` takes the workspace `transition.try_lock()` and durably publishes a generation and a snapshot record on every call (`:384-396`, `:866-905`). | Reuse the hashing, the blob store and the manifest format, **not** the walk or the publish. The input set is defined by git semantics (Part D). Capture is a new capture-only entry point next to `snapshot_at` that takes no transition lock and publishes nothing. |
| Git path sets | `omp-vcs` `ls_files(others, exclude_standard)` lists tracked paths, or untracked paths with standard excludes, in process (`crates/vcs/src/lib.rs:224`). `omp-envd` already depends on it (`crates/envd/Cargo.toml:64`). | Source of the tracked and untracked path lists for capture. |
| Digests and CAS | `omp_core::Hash32` is SHA-256 (`crates/core/src/hash32.rs:22`, `:47`, `:52`). `BlobRef {hash, size}` (`crates/journal/src/blob.rs:47`). `BlobStore` `put`/`begin_put`/`open_range`/`has`/`verify` (`:368`, `:546-679`). Wire Stat/Get/Put/Delete (`crates/proto/proto/omp/blob/v1/blob.proto:15-25`). | One to one with REAPI `Digest{hash, size_bytes}` (REAPI `:1177-1183`). No new digest type. |
| Local execution | `ExecHost` (`crates/envd/src/exec.rs:288`). RAII `ExecRun` (`:236`) whose drop cancels. TERM, 250 ms grace, then KILL to recorded pgids (`:84`, `:2416-2426`). Sandbox `SpawnWrapper` (`crates/shell/src/interp.rs:147`). | The Local backend. |
| Run-handle shape | `ShellExec`/`ShellRun` (`crates/tools/src/shell.rs:332`, `:345`): zero-box, `next_event`, `cancel`, `detach`. | The backend run handle copies this shape. |
| Capability vocabulary | `ExecBackendCapabilities` (`crates/proto/proto/omp/env/v1/env.proto:1176-1185`), answered by envd (`crates/envd/src/exec.rs:996`, `:1044`). | Pattern for backend capabilities. |
| Build-system knowledge | Cleanse checker families: cargo check/clippy/test, go vet/test, pytest, dotnet-build, gradle-check, maven-verify, zig-build and more (`crates/driver/src/cleanse/checkers.rs:164-598`, `Checker` at `types.rs:61-83`). | The seed of the BuildSystem adapters. |
| Deterministic commands | ADW code phases: `PhaseKind::Code` "exit status decides the outcome" (`crates/adw/src/workflow.rs:29-36`), `PhaseSpec::Command{binary,args,cwd}` (`crates/driver/src/adw/definition.rs:27-43`). Posture admission: `Requirement`/`Posture`/`check` (`crates/adw/src/profile.rs:105-128`, `:231`). | The first caller, plus its admission vocabulary. |
| Config and credentials | Convars via `omp_con::var!` with flags; `PROJECT` must never be granted to "a redirected endpoint" (`crates/con/src/spec.rs:29-36`). `CredentialStore` (`crates/ai/src/auth/store.rs:414`). `CommandCredentials` (`crates/driver/src/bridges.rs:185`) "runs `!command` credential sources inside the project Environment" and needs an `EnvClient` (`:181-198`). `SecretString` (`crates/core/src/secret.rs:49`). Secret content rules: `omp_secrets::credential_rules()` (`crates/secrets/src/builtins.rs:18`). | Backend endpoint and credential settings; a content scan before upload. `ProductionAdwHost` holds no envd environment today (`crates/driver/src/adw/production.rs:50-77`), so `omp adw run` must open one. |
| Telemetry | `vocab!` enums (`crates/observability/src/semconv.rs:59+`), `omp.tool.place` (`crates/observability/src/attrs.rs:209`). | New `omp.exec.*` attributes. |
| Native SSH | `omp ssh exec <alias> <command>` (`crates/app/src/ssh_cmd.rs:77`, `:137`) on `russh` (`Cargo.toml:207`, `crates/envd/Cargo.toml:91`). | A future SSH backend that needs no new client. |
| Toolchain at a fixed path | `fetch-python.sh <dest>` installs the CPython bundle anywhere (`crates/py/scripts/fetch-python.sh:33-41`). omp-py finds the bundle only through `PYO3_CONFIG_FILE` (`crates/py/build.rs:47-70`). The repo `[env]` entry does not override an existing environment variable (Cargo `#env`). | A remote image can carry the bundle at `/opt/omp-python`. |

**Missing:**
- an execution backend abstraction or router;
- a build-system adapter layer (cleanse checkers pick a command, but nothing turns a command into
  a placeable request);
- an input capture that follows git's tracked/untracked rules;
- a Merkle input tree;
- declared outputs;
- build/exec telemetry;
- a REAPI client.

**Known defects that bear on this ADR:**
- **ADW code phases were unconfined; they no longer are** (fixed in `9dd09d888f`, 2026-10-11). They
  originally spawned a bare `tokio::process::Command` with `kill_on_drop`, no process group and the
  full environment (audit F11, `docs/parked/2026-10-06-project-input-trust-audit.md:41`, `:48+`).
  They now run through the project Environment's exec authority, so the sandbox that the reported
  posture describes is the one that confines them (`crates/driver/src/adw/production.rs`, `posture`).
  `cleanse` was changed with them (`crates/driver/src/cleanse/production.rs`).
- **`omp adw run` used to ignore user and project cfg; it now applies them** through
  `process_ctx_with` (`crates/app/src/adw_cmd.rs:122`), fixed in the same commit.
- **Its cancel token used to be never triggered; Ctrl-C now cancels it** (`adw_cmd.rs:62-73`), fixed in
  the same commit. PR 1d therefore does not need to wire either.

### Requirements

- **R1. Relief first.** The first slice must measurably remove local CPU, RAM, disk or wall time
  within days, with the least new code.
- **R2. Replaceable backend.** No BuildBuddy URL, key, header, property name or proto in the domain
  layer. Swapping BuildBuddy for another REAPI server, SSH or local is configuration, not a code
  change in callers.
- **R3. BuildSystem ≠ ExecutionBackend.** An adapter knows cargo, just, maven or gradle. A backend
  knows argv, env, inputs, outputs, platform, resources and timeout.
- **R4. Working tree, not HEAD.** Uncommitted, staged, unstaged and new files are included
  deterministically, and so is every tracked file, even one that matches an ignore rule. Deleted
  files are absent. Secrets and untracked ignored files are never uploaded by default.
- **R5. Typed failures.** A command that fails is never confused with infrastructure that fails.
  Fallback never reruns a failed command elsewhere, and never reruns a command whose remote run
  the server already accepted.
- **R6. Bounded and cancellable.** Output goes through the ADR 0009 spill path. Cancellation maps
  onto the omp cancellation tree. Every remote action has a timeout.
- **R7. Measurable.** Every run reports queue, upload, execute and download time, plus input/CAS
  counts, through omp's telemetry conventions.
- **R8. Polyglot.** A Maven, Gradle, Go, .NET, npm/pnpm, Python or Bazel adapter must be addable
  without touching any backend.

### Constraints

- **AGENTS.md conventions.**
  - Crates are `omp-*`, each with a README, a real description and workspace lints. A new crate
    gets one `area/*` label (`AGENTS.md:103`, `.github/labeler.yml:7-8`).
  - All dependencies are workspace dependencies. Protobufs go through `protox`, never a system
    `protoc` (`AGENTS.md:612`).
  - Errors use `thiserror` with typed sources, never string payloads (`AGENTS.md:191`).
  - Async traits are unboxed. Mailboxes are `flume`.
  - SHA-256 is `Hash32`. BLAKE3 is barred for new discretionary hashing (`AGENTS.md:127-139`).
  - Providers are data, with code only for "genuinely distinct wire behavior" (`AGENTS.md:161-162`).
  - `omp-envd` owns the filesystem, process, document and tool authorities (`AGENTS.md:41-44`).
    `omp-driver` composes "concrete Tower services, `Inference` implementations, environment
    sessions, and higher-layer host bridges" (`AGENTS.md:186-188`).
    The inference rule "No vendor server-side tools (lock-in)" (`AGENTS.md:513`) is about
    inference providers; applying the same lock-in caution to build backends is an analogy [I].
  - Feature graphs earn their weight, and cold `cargo run --bin omp` time is a gate
    (`AGENTS.md:536`).
- **ADR 0003.** The journal plus CAS is the only durable authority. A remote action cache is a
  cache, never a second truth.
- **ADR 0006.** Policy lives on the trusted host. The same host "MUST be able to point the stub at
  a local process, a container, a VM, or a remote machine".
- **ADR 0009, 0010, 0011.**
  - Output is bounded once, host side.
  - A remote run is a job, not a new primitive.
  - Cancellation is a runtime guarantee locally.
- **ADR 0028.**
  - The sandbox posture is enforced, not self-described.
  - 0028 governs network egress of sandboxed commands through its broker and approvals. It says
    nothing about uploads to a build service. Treating such an upload as an egress effect that
    needs the same operator consent is this record's inference [I].
- **ADR 0039 (proposed).**
  - Placement admits only on the *enforced* posture (B4/B5).
  - Hosts exchange SHA-256 blobs (B7).
  - Its unit is a whole session, not a command.
- **PHILOSOPHY.md.** "local, VM, remote, and headless-fleet deployments one topology" (`:59`).
  "Independence as strategy" (`:295-298`).

### BuildBuddy findings, kept separate

**1. Remote Cache (CAS + Action Cache over gRPC).**
- Endpoint `grpcs://remote.buildbuddy.io` (BB `docs/rbe-setup.md:16`).
- Auth header `x-buildbuddy-api-key` "along with all gRPCs requests" (BB `docs/guide-auth.md:11-18`).
- Digest functions SHA256, SHA384, SHA512, SHA1 and BLAKE3 (BB
  `server/remote_cache/digest/digest.go:49-55`, returned by
  `server/remote_cache/capabilities_server/capabilities_server.go:71`). The legacy single
  execution digest is SHA256 (`capabilities_server.go:94`).
- `max_batch_total_size_bytes = 0` ("protocol limit", `:83`).
- ZSTD only when transcoding is enabled (`:65-68`).
- Split/splice support (`:87-88`).
- **User roles and API-key permissions are different things.**
  - User roles (BB `docs/guide-auth.md:117-136`): Admin and Writer read and write CAS and AC;
    Developer reads and writes CAS but only reads AC; Reader only reads.
  - Org API keys carry permission checkboxes instead: "Read-only key (disable remote cache
    uploads)" and "Executor key (for self-hosted executors)" (`:60-66`).
  - A personal (user-owned) key is capped by its owner's role (`:77-83`).
- **No HTTP or WebDAV cache endpoint is documented** in BB `docs/`, so sccache cannot target it
  directly. The absence is UNVERIFIED beyond the docs search. BuildBuddy does implement the Remote
  Asset API (BB `server/remote_asset/fetch_server/fetch_server.go`, `FetchBlob` at `:233`) and
  documents certificate-based auth as an alternative to API keys (BB `docs/rbe-setup.md:178`).

**2. Remote Execution over raw REAPI.**
- REAPI 2.0-2.11 (`capabilities_server.go:62-63`; REAPI README `:62`).
- `Execute` checks the action cache unless `skip_cache_lookup`, merges identical in-flight
  actions, then checks a CPU quota (BB
  `enterprise/server/remote_execution/execution_server/execution_server.go:1179-1208`). None of
  that requires Bazel.
- BuildBuddy's own CLI submits arbitrary actions: `bb execute [opts] -- <executable> [args]` with
  `--input_root`, `--output_path`, `--exec_properties`, `--action_env`, `--cache_read/--cache_write`
  and `--remote_timeout` (default 1 h) (BB `cli/execute/execute.go:36-80`). `bb execute` is
  absent from the public CLI docs (BB `docs/cli-commands.md`).
- **Cancellation.** Dropping the `Execute`/`WaitExecution` stream does **not** cancel. The server
  logs "client disconnected before action completed" (`execution_server.go:1370`). No
  `CancelOperation` handler was found. Cancellation is per invocation:
  `ExecutionServer.Cancel(invocationID)` (`:2097`) and `BuildBuddyService.CancelExecutions`, which
  the `bb remote` CLI calls with the user's API key on SIGINT/SIGTERM (BB
  `cli/remotebazel/remotebazel.go:1069`, `:1366-1380`). `Cancel` **skips** any execution that
  another request has been merged onto (`execution_server.go:2113-2121`), so a merged action keeps
  running.
- **`bb execute` defaults to no action cache.** `--cache_read` and `--cache_write` default to
  false, which sends `skip_cache_lookup=true` and `Action.do_not_cache=true` (BB
  `cli/execute/execute.go:52-53`, `:159`, `:200`). It mints a UUID `tool_invocation_id` when none
  is given (`:125-128`). Its API key travels as `--remote_header=x-buildbuddy-api-key=…`, that is
  on argv (`:42`, `:119-123`).
- **Live output.** No reference to REAPI `stdout_stream_name` (REAPI `:1744`) was found in the BB
  sources sampled. Live output for raw REAPI is UNVERIFIED, so assume logs arrive at completion.

**3. Bazel-specific.**
- `--remote_*` flags and `.bazelrc`.
- BES, Bazel's Build Event Protocol. BuildBuddy's ingestion of it and its invocation UI are
  BuildBuddy's own (executions are listed per invocation, BB
  `docs/remote-runner-introduction.md:331`, `:453`).
- `bb remote <bazel command>` output fetching.
- Whether a raw-REAPI execution with no BES stream is browsable in the UI is UNVERIFIED.

**4. Remote runners (`bb remote --script`, Run API, Workflows).**
- BuildBuddy-proprietary, not REAPI. It "runs any bash commands, not just Bazel commands" (BB
  `docs/remote-bazel.md:7-13`, `:250-276`).
- The CLI mirrors local git state: `git diff --binary <base>` plus every untracked non-ignored file
  (`git ls-files --others --exclude-standard`) (BB `cli/remotebazel/remotebazel.go:539-563`).
- Warm Firecracker snapshots are keyed by instance name, platform properties, VM size and git
  branch (BB `docs/remote-bazel.md:506-520`).
- It returns the remote exit code (`remotebazel.go:1264`) and reads the key from
  `BUILDBUDDY_API_KEY`, else from `.git/config` `buildbuddy.api-key` (BB `cli/login/login.go:405-428`).
- **Friction verified in source.**
  - Even with `--script`, the CLI calls `bazel.FindWorkspaceFile(".")` and fails without a
    `WORKSPACE`, `WORKSPACE.bazel`, `MODULE` or `MODULE.bazel` file at or above the working
    directory inside the repo (`remotebazel.go:1500-1503`; BB `server/util/bazel/bazel.go:82-101`;
    `remotebazel.go:1041-1061`).
  - Private repos must be linked in BuildBuddy first (BB `docs/remote-bazel.md:352-355`).
  - Snapshot reuse needs an API key with AC write (`:461-468`).
  - Default workflow VMs have 3 CPU, 8 GB RAM and 20 GB disk (BB `docs/workflows-config.md:466-470`).
    Larger sizes are set with `EstimatedCPU`, `EstimatedMemory` and `EstimatedFreeDiskBytes` (BB
    `docs/rbe-platforms.md:283`, `:287`, `:294`; usage example at `docs/remote-bazel.md:88-92`).
  - The runner's default user is the non-root `buildbuddy` (BB `docs/remote-bazel.md:363-366`).
    The documented way to add packages is `sudo apt-get install` in a step (BB
    `docs/workflows-config.md:450-456`).
- **Snapshots cost cache transfer.** Snapshots "include the entirety of the disk and memory of
  the machine": 16 GB RAM and a 50 GB disk give a 66 GB snapshot. They are stored in the remote
  cache, and "cache uploads and downloads are billed" (BB
  `docs/remote-runner-introduction.md:236-243`; also `:446`). They are evicted like any other
  cache entry (BB `docs/remote-bazel.md:496-500`).
  - The save policy is the `remote-snapshot-save-policy` property, settable with
    `--runner_exec_properties` (BB `docs/remote-runner-introduction.md:224-227`, `:244-276`).
  - The default, `first-non-default-ref`, saves a snapshot on **every** run on the default ref,
    and only on the first run of any other ref. Later runs on that ref resume from that first
    snapshot (`:251-262`). Warm state on a feature branch therefore freezes at its first run.
  - A detached or unpushed HEAD falls back to the default branch (BB
    `cli/remotebazel/remotebazel.go:427-441`), so every such run saves a snapshot.
  - Whether a resume on the same executor host downloads anything, and how a resume is metered,
    are UNVERIFIED.
- **Credentials inside the runner (read from source, not run).** The hosted runner receives
  `BUILDBUDDY_API_KEY=<key>`, `REPO_USER` and `REPO_TOKEN=<GitHub App token>` as environment
  overrides (BB `enterprise/server/hostedrunner/hostedrunner.go:400-406`). The CI runner starts
  every step through `runBashCommand` (BB `enterprise/server/cmd/ci_runner/main.go:1238`), and
  `runCommand` passes `os.Environ()` on (`:2831-2836`). The only variables it unsets are
  `CI_RUNNER_ROOT` and `BAZEL_BIN` (`:3039-3042`). It also writes the key into
  `{rootDir}/buildbuddy.bazelrc`, the parent of `repo-root/` (`:76`, `:255-266`, `:2731-2733`).
  So every build script, proc-macro and test the script runs can read the key and the GitHub
  token, and Firecracker networking is `external`. The GitHub App token's scope is UNVERIFIED.

**5. Self-hosted executors ("Bring your own runners").**
- Available on every tier (BB `website/src/pages/pricing.tsx:196`). They need an executor key (BB
  `docs/guide-auth.md:64-66`).
- Per the docs they are the only way to get `darwin` or `windows` (`docs/rbe-platforms.md:239`),
  and `host`/`docker`/`podman`/`sandbox`/`none` isolation (`:255-257`, `:361-372`). Managed Mac
  executors on a paid tier are the exception named in Problem 3 (UNVERIFIED terms).
- For relief, such an executor must be a machine *other than this laptop*.

**6. Platforms and network.**
- `OSFamily` is linux by default. `Arch` is amd64 by default or arm64 (`docs/rbe-platforms.md:238-241`).
  Managed arm64 is UNVERIFIED: `docs/remote-bazel.md:200-201` says "arm64 is supported with
  self-hosted executors".
- `network=off` is the default for OCI and "does have access to the localhost network".
  `external` is the default for Firecracker. `host` is "not available in BuildBuddy cloud"
  (`docs/rbe-platforms.md:358-372`).
- The default image is Ubuntu 16.04 (`:7-9`, `:351`). Pinned Ubuntu 24.04 is
  `gcr.io/flame-public/rbe-ubuntu24-04@sha256:f7db0d47…` (BB `server/util/platform/platform.go:38`).
- `recycle-runner`, `preserve-workspace` and `runner-recycling-key` keep a warm microVM, entire
  memory included, "an optimization, and should not be relied upon for correctness"
  (`docs/rbe-microvms.md:77-125`; `docs/rbe-platforms.md:258-269`).
- PTY availability is not documented: UNVERIFIED.

**7. Plan.**
- No BuildBuddy account, key, `bb` CLI or BuildBuddy line in `~/.bazelrc` exists on this machine
  (presence checked; no values read).
- Per `pricing.tsx`:
  - Personal is free: up to 80 Linux cores, 100 GB cache transfer, Workflows, BYO runners, no
    Mac cores (`:27-40`, `:161-201`).
  - Team: managed Mac cores at $45/core; Enterprise: unlimited (`:166-169`). The Team overage rate
    is a literal placeholder `$X` (`:59`). The live page `https://www.buildbuddy.io/pricing`,
    fetched 2026-10-08, also shows a "Mac cores" row with "$45 / core" and "$X / GB"; its text
    rendering does not show which column is empty, so the tier assignment rests on the source.

### Options considered

Architecture:

- **A. Bazel-native (`rules_rust` + `crate_universe`).** **Rejected** (owner constraint and cost).
  - It gives per-action caching and remote execution with Bazel as the REAPI client.
  - It needs a second hand-maintained graph for 48 crates and 1315 registry packages.
    `crate_universe` generates only the external crates
    (`https://bazelbuild.github.io/rules_rust/crate_universe_bzlmod.html`).
  - It must model the vendored CPython through `PYO3_CONFIG_FILE`, protox codegen in `build.rs`,
    the Cranelift dev backend (`rust-toolchain.toml:3`) and the nightly `-Z` flags.
  - rust-analyzer, `just` and CI stay on Cargo, so developers maintain two build systems.
  - It does not move the macOS binary off the Mac either.
  - Bazel stays welcome for products *already* on Bazel (C).
- **B. REAPI-native omp executor.** **Chosen as the backend protocol.**
  - omp submits its own Actions: `GetCapabilities` → `FindMissingBlobs` →
    `BatchUpdateBlobs`/ByteStream → `Execute` (stream of LRO `Operation`) → `WaitExecution` on
    reconnect → `ActionResult` (exit code, stdout/stderr digests, `output_paths`).
  - BuildBuddy exposes every piece except `CancelOperation`; see "BuildBuddy coverage of REAPI"
    below.
- **C. Hybrid.** **Chosen as the overall shape.**
  - Bazel projects run Bazel, and Bazel's own REAPI client talks to BuildBuddy. omp never
    decomposes Bazel's actions.
  - Non-Bazel projects go through a build adapter, then the IR, then a REAPI backend.
  - Anything unsupported runs local or on an alternate backend.

Cargo route:

- **a. sccache pointed at BuildBuddy's cache.** **Rejected.**
  - sccache has no REAPI/gRPC backend. Its WebDAV backend speaks the Bazel *HTTP* cache protocol
    (SCC `README.md:35-47`, `docs/Webdav.md:1-12`).
  - BuildBuddy documents no HTTP cache.
  - The only indirect chain is sccache → a local bazel-remote → its *experimental* gRPC proxy,
    which needs the backend's Remote Asset API for HTTP clients and authenticates by mTLS
    (BR `:251-266`). BuildBuddy has both pieces: a Remote Asset fetch server and certificate auth
    (Findings 1). So the chain may be assemblable, but nobody supports it end to end, and the proxy
    is experimental.
  - Even working, macOS-target outputs can only be shared between Macs, and crates that invoke
    the linker (`bin`, `dylib`, `cdylib`, `proc-macro`) are never cached (SCC `docs/Rust.md:11`).
    Links are the RAM-heavy part. That, not a missing hop, is why this route is rejected.
- **b. One coarse REAPI Action per verification command** (`just test-pkg <crate>`, clippy, a Linux
  e2e proof) over the captured working tree, in a pinned Linux image. **Chosen.**
- **c. One REAPI Action per rustc call via `RUSTC_WRAPPER`.** **Research only.**
  - Cargo still runs build scripts and links locally.
  - Proc-macros must be built for the remote host, so a macOS host with Linux workers breaks.
    Fuchsia forces local execution for exactly this case:
    `https://fuchsia.googlesource.com/fuchsia/+/main/build/rbe/rustc_remote_wrapper.py`, lines
    296-319 as fetched on 2026-10-08. The link is the unpinned `main` branch, so the line numbers
    may drift.
  - Absolute paths defeat cross-worktree keys (`docs/audits/sccache-mac-measurement.md:95`).
  - The only Cargo client, `cargo-reapi`, is experimental and has not been validated against a
    production REAPI service (`https://github.com/TamedTornado/cargo-reapi`).

Near-term relief, ranked:

| # | Route | What leaves the Mac | New omp code | Friction | Lock-in | Verdict |
|---|---|---|---|---|---|---|
| R0 | Stop this laptop serving omp CI (`vars.MACOS_RUNNER`, runner service) | Up to all CI load (879 min of Rust jobs, 979 min of all omp jobs over 3 days, above) | 0 | The hosted macOS job "take[s] over an hour" (`docs/parked/2026-10-06-handoff-pending-work.md:160-161`). Alternatively, split Linux-valid tests to hosted Linux. | none | Owner decision outside this ADR, probably the single largest item |
| R1 | `bb remote --script` operator trial | Linux test, clippy and Linux e2e: compile, link and run | 0 | Account in a dedicated org; a key with cache writes; link the private repo; untracked `MODULE.bazel` marker; a pushed non-default branch; VM sizing against snapshot transfer; first-run toolchain install; key and GitHub token readable by every process in the runner; the Linux suite was never gated | High (Run API), but nothing in the repo depends on it | **Slice 0** |
| R2 | omp coarse REAPI Action (`omp-exec` + `omp-exec-reapi`) | Same as R1 | 2 crates, an envd capture entry point, driver/app wiring | Image build and publish; credential; warm-state tuning | Functional: low (any REAPI server runs the action). Performance: high, because warm state depends on BuildBuddy's runner recycling; without it every action is a cold build (405-656 s on the 4-vCPU Linux reference) | **Slice 1** |
| R3 | `bb execute` per command | Same, cold unless the runner is recycled | 0 (script) | Undocumented; needs a staged clean input dir; the key goes on argv (`--remote_header`) | High | **Slice 0b** as a probe of the raw-REAPI path only, not as the way to work |
| R4 | SSH to a Linux box or a second Mac (`omp ssh exec`) | Same; a Mac box can also take macOS proofs | 0 now, a backend later | Needs a machine | none | **Slice 3** backend; usable today if a box exists |
| R4b | Managed Mac executors on a BuildBuddy paid tier | macOS proofs, macOS `cfg` coverage, possibly the dev binary's verification | Same as R2 with a `darwin` profile | Team tier at $45/core per the pricing source; terms through sales; UNVERIFIED | High | Ask BuildBuddy before deciding; not in any slice |
| R5 | sccache plus a remote cache | Hits only | 0 | No BuildBuddy route (a) | n/a | Rejected for BuildBuddy. Local sccache is a separate, measured-mixed decision. |
| R6 | Per-rustc `RUSTC_WRAPPER` | rlib codegen only | Large | (c) | medium | Research |
| R7 | Bazel `rules_rust` | Everything, per action | Very large | Migration | low | Rejected (A) |

## Decision

### Part A — Shape

1. **Layers.** A request flows through these layers in order. A backend MUST NOT inspect argv to
   infer a build system. An adapter MUST NOT name a backend.

   ```
   caller: ADW code phase | cleanse checker | (later) agent job
      │  BuildCommand { argv, cwd, intent, requirement: omp_adw::Requirement }
      ▼
   BuildSystemAdapter: CargoJust | Maven | Gradle | Go | Dotnet | Npm | Pnpm | Python | Bazel
      │  argv, env allowlist, output paths, toolchain, named caches, needs, eligibility
      ▼
   ExecutionPlan (IR): ExecutionRequest[] with dependencies (one request in slice 1)
      ▼
   ExecutionRouter: pure placement over backend capabilities × policy × eligibility × Requirement
      ▼
   ExecutionBackend: Local (envd ExecHost) | Reapi (profile: generic | buildbuddy) | Ssh | …
      ▼
   ExecutionResult → journal entry + CAS refs inside a session; a CLI report for ADW today
   ```

   The adapter trait and the plan live in `omp-exec` (Part B). Slice 1 ships one adapter,
   `CargoJust`; the others are added later without touching a backend.

2. **Unit of remote work.** It is a coarse Action: one whole verification command over a captured
   working tree. Per-rustc remote execution is not on the roadmap until slice 1 measurements and a
   proven Cargo REAPI client exist.
3. **Backends implement one trait.** Remote backends speak REAPI v2.
   - **BuildBuddy is mostly a profile, as data:** the auth header name, the platform property
     names (`OSFamily`/`Arch` against REAPI's standard `OSFamily`/`ISA`, REAPI `platform.md:11-30`),
     and the isolation and recycling properties.
   - **One piece is code:** invocation cancel calls the proprietary
     `BuildBuddyService.CancelExecutions` RPC, which needs vendored BuildBuddy protos and client
     code. It is a capability-gated module in `omp-exec-reapi` (feature `buildbuddy-cancel`),
     which `AGENTS.md:161-162` permits as "genuinely distinct wire behavior". Its proto licence is
     part of the licence review.
   - No other code branches on a vendor name. This is the same rule as providers-as-data
     (`AGENTS.md:507`).
   - **Where the code lives.** File and blob reads (capture, `BlobSource`) stay in `omp-envd`,
     which owns those authorities, and are reached through the env protocol. The REAPI client is a
     network service composed by `omp-driver`, the same way driver composes the inference Tower
     services that already send project content to third parties (`AGENTS.md:186-188`). An SSH
     backend lives in `omp-envd`, which owns `russh` and remote process control (ADR 0006: "point
     the stub at … a remote machine"). Agent-initiated remote runs (a later slice) must pass the
     same operator approval as other egress, keyed by the endpoint host.
4. **Bazel products** are planned by a Bazel adapter as one Local-placed request (`bazel test …`).
   Their remote offload is Bazel's own configuration. omp records the result and never wraps
   Bazel's actions.

### Part B — Domain model (crate `omp-exec`: pure, no I/O, no vendor names)

```rust
omp_core::string_id!(ExecutionId);        // a UUID minted per run; also the REAPI tool_invocation_id
omp_core::string_id!(BackendId);          // "local", "remote", "ssh:<alias>" — operator-named
omp_core::string_id!(ToolchainId);        // adapter-derived from repo pins, e.g. "rust:nightly-2026-08-08+nextest-0.9.146+cpython-20260807"
omp_core::string_id!(CacheName);          // e.g. "cargo-target"

/// What a caller asks for, before any build-system knowledge is applied.
pub struct BuildCommand {
   pub argv: Arc<[Str]>, pub cwd: Option<Str>, pub intent: Intent,
   pub requirement: omp_adw::Requirement, // the phase's ceiling (crates/adw/src/profile.rs:105-112)
}
/// Pure, no I/O: repo pins (rust-toolchain.toml, nextest pin, fetch-python TAG/VER) arrive as data.
pub trait BuildSystemAdapter {
   fn plan(&self, command: &BuildCommand, pins: &RepoPins) -> Result<ExecutionPlan, PlanError>;
}
pub struct ExecutionPlan { pub requests: Arc<[ExecutionRequest]>, pub edges: Arc<[(u16, u16)]> }

pub struct ExecutionRequest {             // cold, moved by value, cloned into telemetry → Arc-backed fields
   pub id:          ExecutionId,
   pub intent:      Intent,               // strum: Check | Lint | Test | Build | Proof | Format | Other
   pub argv:        Arc<[Str]>,           // argv[0] a bare name resolved on the action PATH; never a shell string
   pub cwd:         Str,                  // relative to the input root; the root itself is "" (never ".")
   pub env:         Arc<[EnvEntry]>,      // adapter allowlist; the profile adds the image env (Part G)
   pub inputs:      InputSet,
   pub outputs:     OutputSpec,
   pub toolchain:   ToolchainId,          // the backend profile maps it to an image + image env
   pub caches:      Arc<[CacheDecl]>,     // CacheDecl { name: CacheName, env: Str } e.g. cargo-target → CARGO_TARGET_DIR
   pub platform:    PlatformRequirement,
   pub requirement: omp_adw::Requirement, // checked against each candidate backend's enforced posture
   pub resources:   ResourceRequirements,
   pub eligibility: Eligibility,          // adapter-derived, see Part C
   pub timeout:     Duration,             // always set; becomes Action.timeout
}
pub struct InputSet { pub manifest: BlobRef, pub files: u64, pub bytes: u64, pub excluded: ExclusionCounts }
pub enum OutputSpec { Metadata, Logs, Paths(Arc<[Str]>), All }
pub struct PlatformRequirement {
   pub os: Os, pub arch: Arch,            // strum enums: Linux|Macos|Windows, X86_64|Aarch64
   pub needs_network: bool,               // what the command needs (cargo fetching crates), not what it tolerates
   pub needs: NeedSet,                    // SparseSet<Need>: Pty, Seatbelt, Docker, MacosSdk, Gpu, WorkspaceWrite, HostTiming
}
pub struct ResourceRequirements { pub cpu_millis: u32, pub memory_bytes: u64, pub disk_bytes: u64 }
pub struct BackendCapabilities {
   pub platforms: Arc<[(Os, Arch)]>, pub needs: NeedSet, pub max_timeout: Option<Duration>,
   pub action_cache: CacheSupport, pub cancel: CancelSupport, pub max_blob_bytes: Option<u64>,
   pub warm_caches: bool,                 // can it keep named caches between runs?
   pub enforced: omp_adw::Posture,        // what the backend enforces, never what it intends (0039 B5)
}
pub struct ExecutionPolicy { pub fallback: FallbackPolicy, pub cache: CachePolicy }
pub struct ExecutionResult {
   pub id: ExecutionId, pub backend: BackendId, pub outcome: Outcome,
   pub stdout: Option<BlobRef>, pub stderr: Option<BlobRef>, pub artifacts: Arc<[Artifact]>,
   pub timing: Timing, pub transfer: TransferCounts, pub cache_hit: bool, pub fallback: Option<FallbackCause>,
}
pub enum Outcome { Exited { code: i32 }, Signalled { signal: i32 } }   // signals: local only
pub struct Artifact { pub path: Str, pub blob: BlobRef, pub executable: bool, pub fetched: bool }

/// Mirrors omp_tools::shell::ShellExec (crates/tools/src/shell.rs:345-372): Clone + 'static, owned Run.
pub trait ExecutionBackend: Clone + Send + Sync + 'static {
   type Run: ExecutionRun;                               // impl-inferred, unboxed (AGENTS async rules)
   fn id(&self) -> &Id<str>;
   fn capabilities(&self) -> &BackendCapabilities;
   fn start(&self, request: ExecutionRequest)
      -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;
   fn reattach(&self, handle: Reattach)                 // after a disconnect or a restart (WaitExecution)
      -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_;
}
/// Mirrors ShellRun (crates/tools/src/shell.rs:332-342). One cancel path: `cancel`.
/// Dropping a run that was not detached cancels it (RAII, like envd's ExecRun).
pub trait ExecutionRun: Send + 'static {
   fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_;
   fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_;
   fn detach(self) -> Reattach;                        // Reattach { backend: BackendId, operation: Str, id: ExecutionId }
}
pub fn place(request: &ExecutionRequest, backends: &[&BackendCapabilities], policy: &ExecutionPolicy)
   -> Result<Placement, Unplaceable>;                  // pure; proptested from slice 2
```

- **Dispatch.** The driver holds `enum Backend { Local(LocalBackend), Reapi(ReapiBackend),
  Ssh(SshBackend) }` and matches on it, per AGENTS "enums before `dyn`". The trait is never used
  as `dyn`.
- **Cancellation.** A caller's `CancellationToken` is bridged to `ExecutionRun::cancel` by the
  caller; the backend sees one cancel path.
- **Digests.** `BlobRef` is the digest. If `omp-exec` cannot take an `omp-journal` dependency,
  `BlobRef` *moves* into `omp-core` in the same change (rename+move, never a copy).
- **Events.** `ExecutionEvent` carries `Queued`, `Uploading{done, total}`, `Accepted{operation}`,
  `Executing`, `Output(OutputFrame)` (local only), and
  `Settled(Result<ExecutionResult, ExecutionError>)`. `Accepted` marks the point after which
  fallback is forbidden (Part C).
- **REAPI mapping.** `cwd` "" maps to an empty `Command.working_directory`; BuildBuddy rejects an
  absolute path, a non-local path and `"."` (BB `execution_server.go:834-837`).

### Part C — Placement, eligibility, fallback, failures

1. **Eligibility is derived by the adapter from the command and the repo, and matched against the
   backend's capabilities. The caller never declares it.**
   - The `CargoJust` adapter carries a checked-in needs table for this repo's recipes and proofs,
     as data in `omp-exec` (for example `test-pkg`, `check-pkg`, `clippy`, `e2e-core`: none;
     `e2e-p7`: `Pty`; `e2e-p12`: `Seatbelt`; `e2e-p8` and `e2e-baseline`: `HostTiming`; `fmt`:
     `WorkspaceWrite`; recipes at `justfile:26-241`).
     A command it does not know is `LocalPreferred`.
   - A project file can only *narrow* placement. The workflow schema gains one optional per-phase
     field, `placement = "local"`, next to the existing `requires` (`FilePhase` is
     `deny_unknown_fields`, `crates/driver/src/adw/definition.rs:223-247`). No project field can
     send a phase remote; only the operator's policy can.
   - The same crate yields *different* requests per target OS.

   | Class | When |
   |---|---|
   | `LocalRequired` | Needs `Seatbelt`, `MacosSdk`, or `Pty` when no backend offers one. Builds this host's developer binary. `HostTiming`: P8-style timing recordings (`.github/workflows/p8-baseline.yml:50-52`). Release packaging. TUI real-PTY QA (ADR 0033). `WorkspaceWrite`: commands that change files (`just fmt`, `cargo fix`, codegen), because a remote action cannot write the local workspace and would exit 0 having changed nothing; this holds until declared outputs can be applied back through the document authority (not before slice 2). |
   | `RemoteRequired` | The requested platform does not exist locally: Linux verification on this Mac, including landlock/bubblewrap paths and the Linux `cfg` code that no local run exercises. Under **every** policy it is never placed locally: with no admitting remote backend it is `Unplaceable`. |
   | `RemotePreferred` | A Linux-valid build, test or lint with no PTY whose inputs are the working tree plus the image: `just test-pkg <crate>`, clippy on Linux, P1-P5, P9-P11, `tool_sources`. |
   | `LocalPreferred` | Short commands where upload and queueing dominate. Commands the adapter does not know. Requests whose input closure is not fully captured. |

2. **Admission is per placement.** `place()` admits a backend only when its `enforced` posture
   satisfies the request's `requirement` (`Requirement::check`, `crates/adw/src/profile.rs:231`),
   and checks again for any fallback placement. A request with `needs_network` is never placed
   on a backend whose enforced network is `Disabled`. Today ADW checks one host posture once per
   run, before the first dispatch (`crates/driver/src/adw/mod.rs:84-91`, `:132-135`), and that
   posture describes the shell-session sandbox (`crates/driver/src/adw/production.rs:152-173`)
   while code phases run unconfined (`:102-145`, F11). So `AdwHost` changes to report posture per
   dispatch and per placement.

3. **Fallback policy** (`sv_exec_policy`). Slice 1 has no fallback and no router: under
   `--exec-policy remote-only` (or the convar), phases the adapter classes `RemotePreferred` or
   `RemoteRequired` go to the REAPI backend, every other phase keeps today's local path, and a
   remote failure is reported. The table applies from slice 2, when a Local backend exists.
   "Accepted" means the server returned an operation name (`ExecutionEvent::Accepted`).

   | Policy | Placement | Remote failure before acceptance | Remote failure after acceptance | Exited ≠ 0 | Cancelled |
   |---|---|---|---|---|---|
   | `local-only` (default) | local; `RemoteRequired` → `Unplaceable` | n/a | n/a | report | stop |
   | `local-preferred` | local; `RemoteRequired` → remote | fail, typed | reattach, else cancel and fail | report | stop |
   | `remote-preferred` | remote for `RemotePreferred` and `RemoteRequired`; local for the rest | run local only if `sv_exec_fallback_local` is on and the request is not `RemoteRequired`; record `fallback`. Otherwise fail, typed | reattach with `WaitExecution`; if that fails, cancel and fail, typed. **Never rerun** | **report; never rerun** | stop |
   | `remote-only` | remote; `LocalRequired` → `Unplaceable` | fail, typed | reattach, else cancel and fail | report | stop |

   Local fallback of a heavy command is opt-in (`sv_exec_fallback_local`, default off), because an
   automatic local rerun of `just test-pkg` on a swapping Mac brings back the load this record
   removes.

4. **Failures are typed** (`thiserror`). Facts are named fields and causes are `#[source]`.
   - **Not an error:** `Outcome::Exited{code}`. A non-zero code is "command failed".
   - `ExecutionError` variants:
     - `Unplaceable{need}`
     - `Auth{backend}`, from `UNAUTHENTICATED`/`PERMISSION_DENIED`
     - `Cas{op, digest}`, including `FAILED_PRECONDITION` with `MISSING` violations
       (REAPI `:102-111`)
     - `Capacity{backend}`, from `RESOURCE_EXHAUSTED`, BuildBuddy's CPU quota, or persistent
       `UNAVAILABLE` (REAPI `:91-97`)
     - `TimedOut{limit}`, from `DEADLINE_EXCEEDED`
     - `Cancelled{remote: RemoteCancel}`
     - `Transport{source}`
     - `Infrastructure{source}`, from `INTERNAL` or a lost worker
     - `InputCapture{source}` and `InputRefused{path, rule}`
     - `OutputRetrieval{source}`
     - `Config{source}`
   - **Fallback-eligible, and only before acceptance:** `Transport`, `Capacity`, `Infrastructure`,
     upload-side `Cas`, and `Auth` (with a loud notice).
   - **Never fallback-eligible:** every failure after acceptance; `TimedOut`, `Cancelled`,
     `InputRefused`, `InputCapture`, `Config` (a misconfiguration is reported, never masked),
     `OutputRetrieval` and download-side `Cas` (the command already ran), `Unplaceable` for a
     `RemoteRequired` request, and `Exited`.
   - The classification is one exhaustive `match` on `(ExecutionError, Stage)` with no wildcard
     arm, so a new variant does not compile until it is classified. A table test pins it from
     slice 1 and the placement proptest from slice 2.
   - **How ADW sees results.** An `ExecutionError` becomes a `ProductionError`, which aborts the
     run as `Error::Host` (`crates/driver/src/adw/mod.rs:116`, `:160-163`). Only
     `Outcome::Exited` with a non-zero code becomes a rejection, and its feedback is the bounded
     log projection. Today a cancel is reported as a rejection with feedback "cancelled"
     (`production.rs:123-124`), and rejection feedback is the next attempt's correction
     (`mod.rs:27-31`, `:163-167`); a cancel must stop the run instead.

### Part D — Working-tree input capture

1. **The input set follows git, not the walker.** It is:
   - every path in the index (`omp-vcs` `ls_files(false, _)`, `crates/vcs/src/lib.rs:224`),
     **including force-added files that match an ignore rule**, at its *working-tree* content, so
     staged and unstaged edits are both what the developer sees;
   - plus untracked paths that git does not ignore (`ls_files(true, true)`, the same as
     `git ls-files --others --exclude-standard`);
   - minus index paths that are missing from the working tree (deleted files are absent);
   - never `.git`, and never paths git ignores unless they are tracked (`target/`, `vendor/` per
     `.gitignore:2`, `:7`). `.ignore` files have no effect, because git does not read them.

   Why not envd's snapshot walk as is: it drops tracked files that match an ignore rule.
   `git ls-files -ci --exclude-standard` lists five such files today. Two are force-added test
   fixtures (`crates/tools/tests/fixtures/special-sources/tree/ignored.txt` and
   `tree/nested/ignored-generated.txt`, ignored by that tree's `.gitignore:6-7`), and
   `special_source_fixture_workspace_is_complete_and_self_contained`
   (`crates/tools/tests/it/read.rs:648-675`) asserts that they exist. A remote
   `just test-pkg omp-tools` over the walker's set would fail where the local run passes. ADR 0007
   records the same gap for isolated worktrees (`docs/adr/0007-subagent-filesystem-isolation.md:81`).

   **Where capture runs.** In `omp-envd`, as a capture-only entry point next to `snapshot_at`
   (`operations.rs:762`). It takes the path list above, applies the deny rules (D.2) *before*
   hashing, hashes each kept file with `hash_file` into the blob store and writes the manifest. It
   takes no `transition` lock and publishes no generation or snapshot record, unlike the public
   `snapshot()` (`:384-396`, `:866-905`), so a remote run neither adds a restore point nor
   conflicts with agent workspace transitions. Index-only ("staged") capture is a later option,
   not the default.
2. **Secret exclusions.** One behaviour per case, so the counts and the errors agree:
   - **An untracked file that matches** a deny rule is **excluded** (never uploaded) and counted
     per rule in `ExclusionCounts`.
   - **A tracked file that matches** **refuses** the run with `InputRefused{path, rule}`, because
     excluding it would make the remote tree silently differ from the repository. No tracked file
     matches today (checked with `git ls-files`).
   - The operator can allow a path with `sv_exec_upload_allow` (user scope only, like every
     `sv_exec_*` setting).
   - These defaults are needed because omp2's `.gitignore` has no `.env` entry. Name patterns:
     - `.env`, `.env.*` and `.envrc`
     - `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa*`, `id_ed25519*`
     - `.ssh/**`, `.aws/**`, `.gnupg/**`, `.kube/**`
     - `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`, `.docker/config.json`, `*.kdbx`
     - `*.tfvars`, `*.tfstate`
   - **Content scan.** Untracked files and tracked files that differ from `HEAD` are also scanned
     with `omp_secrets::credential_rules()` (`crates/secrets/src/builtins.rs:18`) before upload. A
     hit is treated like a name match: excluded if untracked, refused if tracked.
   - Untracked files follow `sv_exec_upload_untracked` (`non-ignored` by default, or `none`).
3. **Determinism.**
   - Paths are sorted.
   - Mode is normalized to REAPI `is_executable`.
   - No mtimes or `node_properties`.
   - **Symlinks.** A tracked symlink refuses the run in slice 1 (the tree tracks none today). An
     untracked symlink is skipped and counted. Every `omp2-wt-*` worktree but one has an untracked,
     unignored `vendor` symlink to the main checkout's `vendor/`, because `.gitignore:7`
     (`/vendor/`) matches only directories. Changing that line to `/vendor` would ignore it; that
     is a separate one-line change.
   - The manifest becomes REAPI `Directory` messages built bottom-up in canonical form, which give
     `input_root_digest`. `Command` and `Action` are blobs too.
4. **Dedupe.**
   - `FindMissingBlobs` runs over every digest.
   - Missing blobs go up through `BatchUpdateBlobs` when they fit the advertised batch limit
     (`0` is treated as 4 MiB), else through ByteStream `Write`. Upload uses zstd only when
     `GetCapabilities` advertises it.
   - The tracked tree today is 3657 files, 62.4 MB, so the first upload is at most that, and later
     uploads only changed files.
5. **Metrics per run:** files considered, files excluded per rule, bytes scanned, bytes hashed
   (fingerprint-cache misses), blobs total, CAS hits, CAS misses, blobs uploaded, bytes uploaded
   (raw and compressed), and capture/upload milliseconds.

### Part E — Outputs and artifacts

- **`OutputSpec` modes.**
  - `Metadata`: exit code, timing and digests.
  - `Logs` (default): adds stdout/stderr, fetched from their digests into the local `BlobStore`
    and bounded once through the ADR 0009 spill path.
  - `Paths`: declared `output_paths` (REAPI `:871`), fetched lazily on first access.
  - `All`: needs an explicit operator setting, because a test binary of a crate downstream of
    `omp-py` is ~650 MB.
- **Where results land.**
  - Results carry remote digests until fetched.
  - Fetched bytes live in the local CAS and are addressed as `artifact://sha256/<hex>`.
  - They are materialized under `target/omp-exec/<execution-id>/` only on request.
  - An ADW rejection's `feedback` is the bounded stdout/stderr projection, not the unbounded
    concatenation used today (`production.rs:131-141`).

### Part F — Configuration and credentials

All settings below are `flags: archive` and **never** `project`: a hostile repository must not
redirect uploads (`crates/con/src/spec.rs:29-36`). They live in user cfg (`~/.o2`).

| Convar | Default | Meaning |
|---|---|---|
| `sv_exec_policy` | `local-only` | Placement and fallback policy (Part C) |
| `sv_exec_fallback_local` | `0` | Whether a remote-placed request may fall back to local before acceptance (slice 2) |
| `sv_exec_backend` | `local` | Name of the preferred backend |
| `sv_exec_remote_profile` | `reapi` | Data profile: `reapi` or `buildbuddy` |
| `sv_exec_remote_endpoint` | empty | `grpcs://host[:port]`; empty disables remote. A validate hook refuses `grpc://` and any plaintext scheme except to a loopback address (the fake-server tests), so the key header is never sent in the clear. |
| `sv_exec_remote_instance` | empty | REAPI `instance_name`, opaque (REAPI `:225`) |
| `sv_exec_remote_credential` | empty | A credential *source*: a stored entry or a `!command` (for example `!security find-generic-password -s buildbuddy -w`), resolved through `CommandCredentials` (10 s, 1 MiB cap), which needs an envd environment (Context). Never the value. |
| `sv_exec_remote_tls_ca` | empty | Optional CA bundle; mTLS cert/key are later |
| `sv_exec_remote_images` | empty | A `Kv` from `ToolchainId` to a digest-pinned image reference; the profile also supplies that image's env (Part G) |
| `sv_exec_remote_platform` | empty | Extra properties as a `Kv`, mapped by the profile |
| `sv_exec_remote_timeout_ms` | `1800000` | `Action.timeout`. 30 min, above the 21 min p90 of the whole macOS CI job, and the bound on leaked remote work when cancel fails. |
| `sv_exec_remote_concurrency` | `1` | In-flight remote actions |
| `sv_exec_remote_cache` | `off` | Action-cache use. `off` sends `skip_cache_lookup=true` and `Action.do_not_cache=true` (REAPI `remote_execution.proto:663-668`, `:717-719`, `:1596-1605`), which also stops in-flight merging. `read` and `read-write` are refused while the profile uses runner recycling or named warm caches, and an AC hit is advisory only (Part G). |
| `sv_exec_upload_exclude` | empty | Extra exclusion globs, added to the defaults |
| `sv_exec_upload_allow` | empty | Paths the operator allows despite a deny rule |
| `sv_exec_upload_untracked` | `non-ignored` | `non-ignored` or `none` |
| `sv_exec_agent_runs` | `0` | Whether agents may run remote-eligible `just` recipes through the `remote_build` tool (Part A.3). Read once when a session is composed. While it is off, the session has no such tool. A per-tool deny stops the call before any prompt or egress. Every other run requires a once-only human approval of the endpoint host, and nothing falls back to local. It stays off by default until gates T1 to T12 pass. |

Credential rules:
- The credential reaches only gRPC metadata at the backend boundary, wrapped in `SecretString`.
  *Amended 2026-11-25: the host may also place it as a request header on an extension's HTTP request; see the [Amendment (2026-11-25)](#amendment-2026-11-25-the-credential-may-also-be-placed-by-the-host-as-a-request-header).*
- It is never put in argv, action env, logs, telemetry or committed config.
- Tracing redacts the header.
- Using `bb login` is discouraged for omp checkouts, because it writes the key into `.git/config`,
  where agent tools can read it (BB `cli/login/login.go:33`, `:222`).

### Part G — Platforms and toolchain

- **Platform scope.** Linux x86_64 is first. `Os`/`Arch` leave room for arm64, macOS and Windows;
  only the profile maps them. A macOS request is `Unplaceable` unless a backend advertises
  `darwin` (a self-hosted executor, a managed Mac on a paid BuildBuddy tier, or a second Mac over
  SSH).
- **Who owns what.**
  - The **adapter** derives a `ToolchainId` from the repo pins (`rust-toolchain.toml`, the nextest
    pin, the fetch script's `TAG`/`VER`) and declares named persistent caches with the environment
    variable that selects them (`cargo-target` → `CARGO_TARGET_DIR`). It never names an image.
  - The **backend profile** maps a `ToolchainId` to an image plus that image's environment
    (`sv_exec_remote_images`), and maps each named cache to a stable path where the backend can
    keep warm state. A Maven, Go or npm adapter therefore needs a new image entry, not a backend
    change. Local and SSH backends map a toolchain to "already installed here" and caches to a
    local directory.
  - The **action env** is the adapter's allowlist plus the profile's image env, which pins `PATH`,
    `HOME`, `CARGO_HOME`, `RUSTUP_HOME` and `PYO3_CONFIG_FILE` to image paths. With no `PATH` in the
    action env, REAPI leaves argv[0] resolution "implementation-defined" (REAPI
    `remote_execution.proto:765-771`).
- **The image is versioned with the repo** (slice 1 adds the recipe). It contains:
  - Ubuntu 24.04;
  - rustup with `nightly-2026-08-08` and the four components from `rust-toolchain.toml:2-3`;
  - cargo-nextest 0.9.146 (the CI pin, `ci.yml:304`; minimum 0.9.143 at `.config/nextest.toml:17`);
  - `just`, cmake, ninja (forced by `.cargo/config.toml:16`), a C compiler, git, python3, uv,
    zstd, curl and rsync;
  - the CPython bundle from `crates/py/scripts/fetch-python.sh /opt/omp-python`, with
    `PYO3_CONFIG_FILE=/opt/omp-python/python/pyo3-config.txt` set in the action env.
  The repo's relative `[env]` value yields to that (Cargo `#env`), and omp-py derives every path
  from it (`crates/py/build.rs:47-70`). No lld or protoc is needed on Linux.
- **The image digest is part of the platform, and so of the action key.** It changes whenever
  `rust-toolchain.toml`, the fetch script's `TAG`/`VER` (`fetch-python.sh:27-28`) or the nextest
  pin change.
- **Warm state is an optimization, never a correctness input.**
  - Properties: `workload-isolation-type=firecracker`, `recycle-runner=true`, and
    `runner-recycling-key=<image digest>`.
  - The command copies the input root into a fixed in-VM path with
    `rsync -rlp --checksum --delete --exclude=/target/ --exclude=/vendor/` and builds there, with
    the `cargo-target` cache outside the workspace.
    - `--delete` removes files deleted locally, so R4 holds: cargo auto-discovers `tests/*.rs` and
      `examples/`, and a stale copy would still compile and run. Excluded paths are protected from
      deletion.
    - No `-t` (which `-a` implies): rsync would copy the executor's input mtimes onto unchanged
      files, and build scripts still use mtimes even under `-Zchecksum-freshness`, which is on
      (`.cargo/config.toml:53`; Cargo `#checksum-freshness`: "files ingested by build script will
      continue to use mtimes"). Unchanged files keep their old mtimes; changed files get the
      current time.
    - Fixed paths keep cargo fingerprints stable across runs [I].
  - Network is `external` under Firecracker. `Cargo.lock` checksums pin every registry crate.
  - **Warm state and the action cache never mix.** A recycled, networked runner with state outside
    the inputs is not hermetic (BuildBuddy: recycling "reduces action hermeticity", BB
    `docs/rbe-platforms.md:258-263`). So a profile that uses recycling or named warm caches always
    sends `skip_cache_lookup=true` and `do_not_cache=true`. An AC hit is never an ADW or cleanse
    acceptance until a signed or salted verdict scheme exists, because anyone holding a key with AC
    write can write entries.
  - **This warm path is BuildBuddy-specific.** `recycle-runner`, `runner-recycling-key`,
    Firecracker and the `Estimated*` sizes are BuildBuddy properties (BB
    `docs/rbe-platforms.md:255-292`). On a generic REAPI server without recycling, every coarse
    action is a cold build: 405-656 s on the 4-vCPU Linux reference
    (`docs/audits/cranelift-panic-cleanup.md:486-508`). Generic alternatives that keep warm state:
    the SSH backend's persistent cache directory, or sccache inside the image pointed at S3 or GCS
    (SCC `README.md:35-47`).
- **A hermeticity gap to close.** `fetch-python.sh` does not verify the upstream `SHA256SUMS` of the
  CPython archive (`fetch-python.sh:53`, `:70`).

### Part H — Security model

1. **The remote CAS and the executor are a trust boundary.** Everything uploaded is disclosed to
   the provider. Enabling a remote backend is an operator act through user cfg. Every result
   records the backend id and endpoint host.
2. **Defaults block the usual leaks.**
   - Secret-pattern exclusions and the content scan (Part D).
   - An action env built from an allowlist, never by inheriting the host environment. ADW code
     phases inherit everything today (F11).
   - No credentials in actions. omp's own REAPI path sends the key only as gRPC metadata, over TLS
     (Part F).
   - **Slice 0 breaks this rule, and the operator must accept it knowingly.** `bb remote` puts the
     API key and a GitHub App token into the environment of every process the script starts, and
     the key into a bazelrc beside the checkout (Findings 4). Every build script, proc-macro and
     test from the repo and its 1315 registry packages can read them, with `external` network.
     A key with AC write could then forge cached results. Mitigations for Slice 0:
     - use a dedicated BuildBuddy organization with its own key, and delete the key after the trial;
     - never let that organization's action cache gate an omp verdict;
     - start the script with `unset BUILDBUDDY_API_KEY REPO_TOKEN REPO_USER` (this cannot hide the
       bazelrc copy);
     - treat the GitHub App token's scope as UNVERIFIED until BuildBuddy's GitHub App permissions
       are read.
3. **Logs and outputs that come back are untrusted data**, like any tool output. They pass the ADR
   0009 bound and the `omp-secrets` redaction at presentation. Downloaded outputs are never
   executed locally unless a caller asks.
4. **Admission is by enforced posture, per placement** (`Requirement::check`,
   `crates/adw/src/profile.rs:231`; Part C.2).
   - A remote Linux action cannot write the local workspace at all, so the local
     `WriteScope` is `ReadOnly`. That is also why `WorkspaceWrite` phases are `LocalRequired`.
   - Its network scope is the one its platform enforces (`off` → `Disabled`, `external` →
     `Unrestricted`).
   - Each placement, including a fallback, is checked against the phase's `Requirement`.
   - Agent-initiated remote runs (a later slice) ask the operator through the approval path used
     for network egress, keyed by the endpoint host [I] (see Constraints, ADR 0028).
5. **Repo-planted binaries never resolve remotely.** argv[0] resolves on the executor PATH inside
   the image. Locally, `FilesystemResolver`'s project-first lookup
   (`crates/driver/src/cleanse/checkers.rs:30-60`) keeps applying only to local runs.

### Part I — Cancellation

| omp event | Local backend (slice 2) | REAPI (generic profile) | BuildBuddy profile (slice 1) |
|---|---|---|---|
| Token fires: turn interrupt, job cancel, or `omp adw run` Ctrl-C (wired in slice 1) | TERM to pgids, 250 ms grace, KILL (`exec.rs:84`, `:2416-2426`) | Stop waiting. Call LRO `CancelOperation` (best-effort, LRO `operations.proto:88-101`). REAPI capabilities have no cancel field (`ServerCapabilities` at REAPI `:2206`), so an `UNIMPLEMENTED` answer is how the client learns it is unsupported. Settle `Cancelled{remote: Requested\|Unsupported}`. | `CancelExecutions(invocation_id)` as `bb remote` does, through the feature-gated module (Part A.3). It skips executions other requests merged onto (`execution_server.go:2113-2121`): settle `Cancelled{remote: Requested}` and report that a merged action may still run until `Action.timeout`. Dropping the stream alone leaks the action until `Action.timeout`. |
| Timeout | Local timeout | `Action.timeout`, always set (REAPI `:715`) | Same, plus `termination-grace-period` |
| Disconnect, sleep or crash | n/a | Reattach with `WaitExecution(name)` (REAPI `:136`) | Same |

- **Each `ExecutionId` is a UUID and is the REAPI `tool_invocation_id`** in `RequestMetadata`
  (REAPI `:2622`), so a cancel touches only this run. `bb execute` also mints a UUID; whether
  BuildBuddy requires one is UNVERIFIED.
- **Slice 1 local path.** Until the Local backend lands in slice 2, a local code phase stays a
  `kill_on_drop` child with no process group (`crates/driver/src/adw/production.rs:113-124`), so
  `cargo` and `rustc` grandchildren survive a cancel. That is F11, not something this record
  fixes in slice 1.
- **Guarantees.**
  - Cancellation is guaranteed *locally*: results are never applied after cancel.
  - Remotely it is best-effort and bounded by `Action.timeout` (30 min by default).
  - It is reported as `EffectsUnknown`-style truth, never as "stopped".
- **Duplicate executions.** REAPI lets a server run an action more than once (`:113-116`), so
  actions MUST be idempotent with respect to the outputs they declare.

### Part J — Telemetry

The span is `omp.exec.execute`, with children `capture`, `upload`, `queue`, `run` and `download`.
Remote phases come from `ExecutedActionMetadata` (queued, worker start, input fetch, execution and
output upload timestamps; REAPI `:1187-1235`).

Attributes (new `vocab!` enums):
- `omp.exec.id`
- `omp.exec.backend`
- `omp.exec.placement`
- `omp.exec.intent`
- `omp.exec.outcome`
- `omp.exec.exit_code`
- `omp.exec.failure`
- `omp.exec.fallback`
- `omp.exec.cache_hit`
- `omp.exec.input.files`, `omp.exec.input.bytes`
- `omp.exec.cas.hits`, `omp.exec.cas.misses`
- `omp.exec.upload.blobs`, `omp.exec.upload.bytes`
- `omp.exec.download.bytes`
- `omp.exec.endpoint.host`

Metrics:
- `omp.exec.duration`, a histogram by backend and outcome;
- upload and CAS counters;
- fallback counts.

Headers, credential values and env values are never recorded.

### Part K — CLI and UX

**No `omp build` verb.** Two existing verbs already mean "run the project's deterministic
verification":

- **`omp adw run <workflow>` code phases** (`crates/app/src/cli.rs:1037-1058`). Code phases are
  deterministic commands whose exit status decides (`workflow.rs:29-36`). A checked-in
  `.omp/workflows/verify.toml` with `command = ["just", "test-pkg", "omp-envd"]` is the slice 1
  entry point. `omp-envd` links CPython, so it exercises the link-bound path; `omp-core` would not.
- **`omp cleanse`** (`cli.rs:1166-1167`; families at `checkers.rs:164-200`) in slice 2.

Placement comes from the convars, and `omp adw run --exec-policy <p>` overrides them for one
process. Output adds one line per phase, for example
`remote (reapi remote.example:443) 4m12s: queue 3s, upload 1.2 MB / 41 blobs, exit 0`.
`omp adw run` already honours cfg through `process_ctx_with` (`9dd09d888f`); `--exec-policy` is added on
top of it in PR 1d.

### Part L — Recommended slices

- **Slice 0: operator trial with `bb remote`, no product code, this week. The recommended first
  slice.** It measures relief through BuildBuddy's Run API: a warm Firecracker VM per branch, with
  a BES-backed UI. It does **not** exercise omp's raw-REAPI path (Slice 0b does).
  1. Create a BuildBuddy account with a **dedicated organization for the trial**. Create an org
     API key with "read-only" unchecked, or a personal key of a Writer or Admin user (BB
     `docs/guide-auth.md:60-66`, `:77-83`, `:117-136`); snapshot reuse needs AC write (BB
     `docs/remote-bazel.md:461-468`). Store it in the macOS Keychain and delete it after the trial.
  2. Install `bb`.
  3. Link `blyzer/oh-my-pi` (private) to BuildBuddy. This installs BuildBuddy's GitHub App, whose
     token reaches the runner (Part H.2).
  4. Work from a fresh worktree with no `vendor` symlink (for example
     `git worktree add ../omp2-wt-bb`; no local build happens there), or first change
     `.gitignore:7` to `/vendor`. `bb remote` mirrors untracked, unignored files with
     `git diff --no-index` (BB `cli/remotebazel/remotebazel.go:349-360`, `:547-563`), so the
     existing worktrees' `vendor` symlink would arrive as a dangling link, and
     `fetch-python.sh`'s `mkdir -p` (`fetch-python.sh:37-38`) would fail on it [I, not run].
  5. Create an empty `MODULE.bazel` at that worktree's root, listed in `.git/info/exclude`. It is
     never committed, and git mirroring skips excluded files.
  6. Push a dedicated non-default branch (for example `rbe-trial`) and run from it, so that only
     its first run saves a snapshot. A detached or unpushed HEAD falls back to the default
     branch, where every run saves one (Findings 4). Also set `GIT_REPO_DEFAULT_BRANCH=omp2`. The
     default branch already resolves to `omp2` (`git symbolic-ref refs/remotes/origin/HEAD` gives
     `origin/omp2`; `git ls-remote --symref origin HEAD` gives `refs/heads/omp2`). The variable
     only stops `determineDefaultBranch` from writing `remote-bazel-default-branch` into
     `.git/config` (BB `cli/remotebazel/remotebazel.go:269-293`).
  7. Check that `git ls-files --others --exclude-standard` lists no secrets.
  8. Keep the script outside the repo, for example `~/rbe-trial.sh` [sketch, not run]:
     ```bash
     set -euo pipefail
     unset BUILDBUDDY_API_KEY REPO_TOKEN REPO_USER       # Part H.2; the bazelrc copy remains
     if ! command -v cmake >/dev/null || ! command -v ninja >/dev/null; then
       sudo apt-get update
       sudo apt-get install -y build-essential cmake ninja-build zstd curl git python3 rsync
     fi
     if [ ! -x "$HOME/.cargo/bin/rustup" ]; then          # the runner user is non-root `buildbuddy`
       curl --proto '=https' -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
     fi
     . "$HOME/.cargo/env"                                 # rust-toolchain.toml installs the pinned nightly
     command -v just >/dev/null || cargo install --locked just
     cargo nextest --version 2>/dev/null | grep -q '0\.9\.146' || cargo install --locked cargo-nextest@0.9.146
     [ -f vendor/python/pyo3-config.txt ] || crates/py/scripts/fetch-python.sh
     just test-pkg omp-envd                               # links CPython: the heavy path
     ```
  9. Run it, sized against snapshot transfer. By the docs' arithmetic, 16 GB RAM plus a 40 GB disk
     is a snapshot of about 56 GB:
     ```bash
     BUILDBUDDY_API_KEY="$(security find-generic-password -s buildbuddy -w)" \
     GIT_REPO_DEFAULT_BRANCH=omp2 \
     bb remote --os=linux --arch=amd64 \
       --runner_exec_properties=EstimatedCPU=8 \
       --runner_exec_properties=EstimatedMemory=16GB \
       --runner_exec_properties=EstimatedFreeDiskBytes=40GB \
       --runner_exec_properties=remote-snapshot-save-policy=first-non-default-ref \
       --runner_exec_properties=snapshot-read-policy=local-first \
       --timeout=60m --script="$(<~/rbe-trial.sh)"
     ```
     `--script="$(<file)"` is the documented form (BB `docs/remote-bazel.md:264-269`), and the
     snapshot properties are those of BB `docs/remote-runner-introduction.md:197-227`. Changing any
     size changes the snapshot key, so the next run is cold.
  10. Record the cache transfer of every run from BuildBuddy's usage view. **Stop** when the month's
      total reaches 60 GB of Personal's 100 GB, or when one run moves more than 30 GB.
  11. Measure as in "Measurement plan".

  This gives relief from the first warm run. It answers: VM sizing, snapshot cost, PTY, nested
  sandboxes and pre-existing Linux failures. It cannot answer questions about raw REAPI. It is
  disposable: nothing in the repo depends on `bb`.
- **Slice 0b: raw-REAPI probe, no product code, alongside Slice 0.** It checks the assumptions
  Slice 1 rests on, with the same trial organization and a throwaway key [sketch, not run]:
  1. From the same worktree as Slice 0 (no `vendor` symlink), stage an input root the way Part D.1
     defines it, for example
     `git ls-files -z -co --exclude-standard | xargs -0 ls -d 2>/dev/null | tar -cf - -T - | tar -xf - -C "$STAGE"`
     (deleted paths drop out at `ls -d`).
  2. Submit it with `bb execute` (BB `cli/execute/execute.go:36-80`):
     `bb execute --remote_header=x-buildbuddy-api-key="$KEY" --exec_properties=workload-isolation-type=firecracker --exec_properties=container-image=docker://gcr.io/flame-public/rbe-ubuntu24-04@sha256:<pinned digest> --exec_properties=recycle-runner=true --exec_properties=runner-recycling-key=omp-probe-1 --exec_properties=EstimatedCPU=8 --exec_properties=EstimatedMemory=16GB --exec_properties=EstimatedFreeDiskBytes=40GB --input_root="$STAGE" --remote_timeout=30m --output=json -- bash -c '<install steps>; pwd; stat -c %Y Cargo.toml; just test-pkg omp-envd'`.
     The image is BuildBuddy's pinned Ubuntu 24.04 (BB `server/util/platform/platform.go:38`),
     because the default is 16.04. Whether the action runs as root, which the `apt-get` install
     steps need, is UNVERIFIED. The key sits on argv, visible to local `ps` while it runs, which is
     acceptable only for a throwaway key. Cache reads and writes stay off by default.
  3. Call `GetCapabilities` once, for example with `grpcurl` and the pinned REAPI proto (tooling
     UNVERIFIED). It shows API versions, compressors (so whether zstd is on), digest functions and
     the batch limit. It does **not** show the message-size limit, the maximum timeout, quotas,
     managed arm64 or snapshot accounting.
  4. It answers: whether a raw-REAPI run appears in the UI; whether a runner is recycled after a
     non-zero exit (undocumented, BB `docs/rbe-platforms.md:258-263`); whether input mtimes are
     preserved (`stat`); whether the workspace path is stable across recycled runs (`pwd`); and,
     by submitting a long `--remote_timeout`, the cloud's maximum timeout. Whether
     `CancelExecutions` works outside the CLI needs one more `grpcurl` call with BuildBuddy's
     protos, or waits for Slice 1.
- **Slice 1: the first product code, kept thin.** A REAPI backend for ADW code phases, placed by
  the operator. It contains: the REAPI client; capture with git semantics; the BuildBuddy
  invocation cancel (in slice 1, because Slice 1's real target is BuildBuddy, which has no
  `CancelOperation`); the `CargoJust` adapter; and remote-only placement of eligible code phases
  under `--exec-policy remote-only`. There is no fallback and no Local backend yet. Files are
  listed under "Implementation plan".
- **Slice 2:**
  - the Local backend through envd `ExecHost`, which closes F11 for routed phases;
  - the router with the four-way policy, fallback and the placement proptest (now that a second
    backend exists);
  - `cleanse` checkers through the router;
  - output modes.
- **Slice 3:** an SSH backend over `russh` (`omp ssh` hosts). It is the cheapest proof that
  BuildBuddy is replaceable, and it can reach a second Mac for macOS proofs.
- **Later:**
  - agent-initiated remote runs as jobs (ADR 0010), journaled (ADR 0003);
  - action-cache verdict reuse;
  - in-flight dedup (parked P15 note);
  - more build-system adapters.

## Consequences

- **Easy:**
  - Linux verification leaves the Mac without a second build graph.
  - Moving to any REAPI server, an SSH host or the local machine is a configuration change for
    correctness. It is not neutral for speed: the warm path relies on BuildBuddy's runner
    recycling, so another REAPI server gives cold runs unless it offers its own warm state
    (Part G).
  - New language adapters never touch backends.
  - Isolated subagent worktrees, which are cold today because gitignored `target/` is not copied
    (ADR 0007 status), can share one warm remote runner.
  - The Linux workspace suite, gated nowhere today, gets a place to run.
- **Prohibited:**
  - a Bazel migration as a prerequisite;
  - vendor names, URLs, headers, properties or protos in `omp-exec` or callers;
  - omp product code shelling out to `bb`;
  - project-scoped backend or endpoint convars;
  - credentials in argv, action env or committed files;
  - rerunning a failed command on another backend;
  - treating a remote action cache as truth;
  - per-call boxing in the backend path;
  - BLAKE3 digests.
- **Costs accepted:**
  - an image to build, publish and keep in step with the toolchain pins;
  - remote runs that are cold unless a runner is recycled;
  - logs that arrive at completion, not live (UNVERIFIED either way);
  - source disclosure to the chosen provider;
  - macOS-only work that stays on a Mac;
  - two new crates and vendored REAPI/googleapis protos, plus vendored BuildBuddy protos for
    invocation cancel behind a feature;
  - a measurable addition to cold `omp` build time, to be measured against the `AGENTS.md:536`
    gate.

## Status in omp

**Update 2026-12-23:** D4 is decided: the execution-job owner is a typed agent-side enum, with no `JobOwner::RemoteExecution` variant. The enum is implemented (`ExecutionOwner`, 2026-12-23). Gap 3 is accepted by the owner (D1; amendment 2026-12-23). The status below is unchanged.

Audit 2026-12-26 (by reading code, not run): corrected the `omp-exec-ssh` sentence under "Present, but used by no product path": `crates/driver/Cargo.toml` no longer declares that dependency (removed by `f796e0b78f`, #486).

**Status: Partially implemented.** Re-verified 2026-11-04 against `omp2` at `1578b1204c` by reading
code, tests and `docs/audits/remote-verification-trial.md`. No build, test, remote run or
measurement was repeated for this re-verification. The record stays `proposed`. The production
gate of the 2026-10-31 amendment is unmet. Memory relief lacks a threshold and role-inclusive
measurements. Warm wall time is unjudgeable for the product until a warm-state backend exists.

Re-read 2026-12-02 against `omp2` at `31ceada225` (read-only audit; no build, test, remote run or
measurement). The producer is implemented and off by default (`sv_exec_agent_runs`). Real reattach
and `EffectsUnknown` on restart are implemented; the live reattach test is `#[ignore]` and was not
run. The owner-acceptance gate is merged: the marker is `sv_exec_accepted`, default false
(commit `636e78312c`). The per-recipe memory-relief threshold does not exist in `scripts/` or
`crates/`. A proposal for owner review, with no numbers because no existing measurement is
usable, is in the Measurement plan under "Proposed relief threshold (2026-12-02, for owner
review)". The 2026-11-05 ruling holds in code. Its two leftovers in core,
`crates/driver/src/exec_composer.rs` (`DELEGATED_PROFILE = "buildbuddy"`) and
`crates/driver/src/delegated_backend.rs` (`REVISION = "buildbuddy.1"`), were removed by #821 (merged 2026-12-02): the delegate is the
`exec@<family>.<rev>` parent an admitted extension declares. The
client-CPU verdict, a warm-state backend, the relief threshold, owner acceptance (D1) and a live
check are still open. The record stays `proposed`. The 2026-11-04 section below is superseded by the
2026-11-11 amendment.

Owner ruling on the relief measurement (pointer only): it will not be run. See `docs/research/adr-partials-closeout-decisions.md:9`, dated 2026-12-06, relayed there from the Step 2 brief rather than quoted from the owner.

**Owner answers (2026-12-07).** Relayed by the agent, in conversation, not quoted. (1) The record is accepted without the measured remote-build relief tests: the relief threshold, the quiet-host run and the relief verdict are dropped from acceptance (D1). The sentences above that say the record "stays `proposed`" describe the earlier state. The 2026-11-04 production gate, a producer and a real reattach, was not mentioned: the producer and `reattach_execution` exist, are off by default, and have no live kill-and-resume run (Step 3 of the 2026-11-11 amendment). Whether the acceptance also waives that run is not settled. (2) ADW's own placement rule (below) is recorded as a known exception to `place()` for now. (3) The live proof of the delegated backend (`DelegatedBackend`, dimension 2) is packed into the one shared live run, the same run as ADR 0081 S3, which runs once for all pending live proofs.
Composed into a product path (Part L Slice 1 and the Slice 2 local path):

- The ADW remote code phase. `crates/driver/src/adw/remote.rs:ProductionAdwHost::run_remote`
  captures inputs through envd, plans the command through `crates/exec/src/cargo_just.rs:CargoJust`,
  and runs one `ReapiBackend` Action (`crates/exec-reapi/`) under an operator-data
  `Profile` (name plus credential header, arch spelling, fixed properties, and
  refuse-action-cache). Cancel uses standard `Operations.CancelOperation` / the action
  timeout; proprietary cancel left core with the 2026-11-05 amendment's steps 1–3.
- ADW placement and fallback. `crates/driver/src/adw/production.rs:ProductionAdwHost::run_command`
  sends a phase remote under `remote-only` and `remote-preferred` when
  `crates/driver/src/adw/remote.rs:eligible` accepts its `just` recipe. It falls back to local only
  under `remote-preferred` with `sv_exec_fallback_local` on, and only after
  `RemoteError::PreAcceptanceFailed`. `crates/exec/src/error.rs:fallback_eligible` is false for
  every error after acceptance, so the ADW path never starts a second action for an accepted one.
  ADW placement does not call `crates/exec/src/place.rs:place`. Its policy type is
  `AdwExecPolicy`, not `omp_exec::ExecutionPolicy`. Known exception (owner, 2026-12-07): this stays as it is for now. Two routers can drift, so a rule added to `place()` does not reach ADW. Routing ADW through `place()` (closeout item D3, `0040-G4`) waits until remote runs are in use.
- The local backend (`crates/exec-local/`). `run_command` and
  `crates/driver/src/cleanse/production.rs:run_checker` compose `LocalBackend`. `run_checker` is
  the one product caller of `place`. It offers no backend, so the call can only refuse an
  unplaceable request, and every admitted checker runs locally.
- The agent capability, off by default. `crates/driver/src/remote_build.rs:RemoteBuildTool` is the
  `remote_build` session tool, composed only when `sv_exec_agent_runs` is set. It runs one recipe
  that `crates/driver/src/adw/remote.rs:eligible` accepts. `test-pkg` and `check-pkg` require a
  workspace package; the other remote-eligible recipes take no package. Invalid arity is refused
  before capture or the network prompt. The session tool honors its per-tool deny policy before any
  prompt or egress, and fails closed if no tool admission authority is installed. Otherwise the endpoint host
  from operator cfg is the subject of a once-only human `network` prompt. The destination is fixed
  before that prompt and remains the destination used for the connection and journal even if cfg
  changes while the user decides. Only after approval does the tool connect and start the run through
  `JobBoard::start_execution`.
- Operator convars in `crates/driver/src/exec_composer.rs`: `sv_exec_remote_endpoint`,
  `sv_exec_remote_cache`, `sv_exec_remote_profile`, `sv_exec_remote_credential_header`,
  `sv_exec_remote_arch_spelling`, `sv_exec_remote_fixed_properties`,
  `sv_exec_remote_refuse_action_cache`, `sv_exec_remote_credential`, `sv_exec_remote_image`,
  `sv_exec_upload_exclude`, `sv_exec_upload_allow`. ADW placement convars in
  `crates/driver/src/adw/remote.rs`: `sv_exec_policy`, `sv_exec_fallback_local`. The agent
  capability convar in `crates/driver/src/remote_build.rs`: `sv_exec_agent_runs`.
- Telemetry. The `omp.exec.execute`, `omp.exec.capture`, `omp.exec.upload`, `omp.exec.queue`,
  `omp.exec.run` and `omp.exec.download` spans are emitted. `ExecutedActionMetadata` fields are
  captured in `omp.exec.worker.*` tracing events (PR #351).
- Measurement. `scripts/measure-recipe.py` records client wall time, CPU and process-tree RSS
  (PRs #352, #353). Gate 2 was proven 2026-10-19: `bb remote` dispatched
  `just remote-test-pkg omp-exec-reapi` to a Linux runner, and 54 of 54 tests passed, invocation
  `03d524aa-71d2-40ed-b92f-f1da843c63af` (PR #339; `docs/audits/remote-verification-trial.md`).

Present, but used by no product path:

- `BuildReport` and `BuildStatus` (`crates/exec/src/report.rs`, PR #350). Nothing outside
  `crates/exec/` uses them.
- The SSH backend (`crates/exec-ssh/`). No other crate depends on `omp-exec-ssh` (`crates/driver`
  dropped the unused dependency in #486). The orphan `omp-exec-buildbuddy` crate left the workspace
  (dimension-1 steps 1–3); a future extensions repository may restore a Run API client.

The assessment below records the tree as of 2026-11-04. The agent capability described above
subsequently added an execution-job producer, so the claims below that no producer exists are
historical. The producer does not by itself establish real reattachment or acceptance of the gate.

The 2026-10-31 production gate is unmet:

- Nothing produces a `JobKind::Execution` job (`crates/agent/src/jobs.rs:JobKind::Execution`).
  `crates/session/src/components/jobs.rs:insert_execution` is the only writer of an execution job
  node, and it has no caller. `crates/session/src/components/jobs.rs:accept_execution` has no
  caller. No `jobs::insert` call passes the kind `execution`. `JobBoard::attach_execution_run` and
  `JobBoard::attach_execution_task` (`crates/agent/src/jobs.rs`) have no caller. `run_remote`
  drops the handle carried by `ExecutionEvent::Accepted` and journals nothing. The ADW code
  (`crates/driver/src/adw/`, `crates/adw/src/`) owns no session journal and no job board.
- The execution branch of the persistence code is unreachable from any product path.
  `crates/agent/src/jobs.rs:commit_settlement` writes `execution_state`, `backend`,
  `reattach_schema`, `reattach_handle`, a bounded `execution_result`, and `execution_failure` only
  for a settlement that carries an `ExecutionSettlement`. Only `supervise_execution` and the
  accepted-handle step of `JobBoard::poll` build one, and both need a run attached through
  `JobBoard::attach_execution_run`. `crates/agent/src/jobs.rs:supervise_execution` maps a run that
  ends, or is cancelled, after acceptance to `ExecutionState::EffectsUnknown`. Its unit test
  `accepted_run_without_terminal_event_is_effects_unknown` is the only behavior test of the
  lifecycle.
- Reattach is a stub. `crates/agent/src/jobs.rs:reattach_execution` returns the stored handle text
  and carries `// TODO: call backend.reattach(&handle) to reconnect the live run.` Its one caller,
  `crates/app/src/jobs_cmd.rs:attach` (`omp jobs attach`), prints that text.
  `ExecutionBackend::reattach` (`crates/exec/src/backend.rs`) has four implementations and no call
  site. `ReapiBackend` reports `ResumeSupport::Reattach` and implements `reattach` with
  `WaitExecution`, but no test calls it. The test
  `a_dropped_execute_stream_reattaches_with_wait_execution` covers the reconnect inside one
  `ReapiRun`, not a resume from a stored handle.
- A restart after acceptance does not record EffectsUnknown. `JobBoard::rebuild` marks the live
  execution job orphaned (`restart_orphan`). `JobBoard::poll` then settles it `failed` with
  `ORPHANED_EXECUTION_JOB` and no execution settlement, so `execution_state` stays `accepted`.
- No test covers execution-job journal replay, accepted-action crash handling, or typed result
  persistence. The 2026-10-31 change (`01f8151003`) edited `crates/agent/tests/jobs.rs` and
  `crates/agent/tests/turn.rs` only to add `execution: None`.

The historical §G1 rows below were judged against the superseded client-memory ratio, not the
new relief measure. Their client figures may undercount as described below. The local arm is warm
`just test-pkg omp-envd` on 2026-10-20: 168.4 s wall, 100.3 s CPU, and a 2616.6 MiB process-tree
peak.

| Remote arm | Wall (historical ≤ 1.5× local) | Client CPU (< 5%) | Client peak memory (historical < 5%) |
|---|---|---|---|
| `bb remote`, 2026-10-20, 3 reps | 1.83× mean; rep 3 alone 1.25× | 1.5% | 7.7% (201.9 MiB) |
| omp REAPI backend, 2026-10-24, reps 1 and 2, cold, cache off | 3.1×, 2.6× | 5.2%, 3.6% | 11.1%, 8.2% (290.0, 215.4 MiB) |

Both rows come from `docs/audits/remote-verification-trial.md` §G1. Neither remote arm is
interleaved with the local arm. The `bb remote` reps do not record runner cache state. Both
2026-10-24 reps failed the same three envd process-lifecycle tests remotely, including
`crates/envd/src/lib.rs:spawn_kills_a_daemon_that_never_becomes_ready`. The audit labels executor
process semantics as an inference, not a diagnosis.

**The client CPU and peak-memory figures above may undercount, because client work can run
outside the measured process tree (2026-11-04).** `scripts/measure-recipe.py` sums the command
PID and its descendants, and `/usr/bin/time -l` reports a descendant too, but input capture does
not necessarily run there. `crates/driver/src/adw/remote.rs:438` calls
`EnvClient::capture_inputs`; `crates/env/src/client.rs:1546` sends a Workspace request;
`crates/env/src/partition.rs:462` routes it to the remote environment;
`crates/envd/src/server.rs:6964` runs `WorkspaceOperations::capture_inputs` on that owner; and
`crates/envd/src/workspace/operations.rs:905` does the enumeration, scanning and hashing.
`ProjectEnvironment::attach` (`crates/envd/src/lib.rs:813`, `attach_owner:2010`) reconnects an
existing live owner before it spawns, and `spawn_project_daemon_with:2240` uses
`kill_on_drop(false)`, so a spawned envd survives as an orphan and a later repetition attaches it.
On an attached repetition the capture work definitely runs in that pre-existing outside-tree
process, unless the documented embedded fallback occurs.

Two consequences. First, the §G1 runs did not record per-repetition attachment mode, so it is not
known which repetitions attached and which spawned; repetitions measured across different process
boundaries cannot be averaged as though they were the same measurement. Second, the omission runs
in the flattering direction: excluded client work makes the client look cheaper and moves both
ratios toward passing. Until the accounting boundary is settled, these rows are not a measurement
of client cost, and no client-ratio verdict should be drawn from them. A rerun must attribute
envd explicitly, discovering it whether or not it is a descendant, and report client cost both
in-tree and including envd rather than folding the two together.

### Gap to acceptance (2026-11-04)

The owner decided on 2026-11-04 that acceptance requires the producer and real reattach, without
narrowing the gate to ADW. The remaining lifecycle and test requirements also apply. Items 1 and 2
are substantial; items 3 and 4 depend on the producer.

1. **A `JobKind::Execution` producer.** A product caller mints an `ExecutionSpec`, appends
   `insert_execution` to its session, and hands the run to `JobBoard::attach_execution_run`. Part L
   files agent-initiated remote runs as jobs (ADR 0010) under "Later", and no caller is specified.
   Companion [ADR 0047](0047-agent-build-execution-model.md) covers agent builds over `omp-exec`,
   reuses the job board and anticipates a remote execution job owner in stage 2. The owner accepted
   it with conditions on 2026-11-11, but it is not an implemented producer design and does not
   specify this caller; its condition C2 makes this producer a prerequisite of that stage-2 work.
   The ADW path cannot be that caller as it stands, because it owns no session journal and no job
   board. Part A.1 already routes ADW results to "a CLI report for ADW today". The producer also
   needs the backend composition in `run_remote` moved where a kernel can build a `ReapiBackend`
   from the same `sv_exec_*` cfg, and the operator approval that Part A.3 requires for
   agent-initiated remote runs. It buys a durable accepted-action record, which every other gate
   item depends on.
2. **A real reattach.** `reattach_execution` parses the stored `ReattachHandle`, composes the
   backend that `ReattachHandle::backend` names from operator cfg, calls
   `ExecutionBackend::reattach`, and attaches the resumed run with `attach_execution_run` so that
   its settlement is journaled. `crates/app/src/jobs_cmd.rs:run` opens the journal and never writes
   to it, so `omp jobs attach` would have to own the session it writes. Only `ReapiBackend` can
   resume. Every other backend reports `ResumeSupport::Unsupported` and needs a typed refusal. It
   buys recovery of an accepted remote run without a rerun (R5). For `omp-envd` that saves one cold
   remote run, 442.7 s to 518.9 s of client wall on 2026-10-24. It depends on item 1, because
   without a producer no handle is ever stored.
3. **EffectsUnknown on restart.** When a live `JobKind::Execution` job has a stored handle, the
   orphan step of `JobBoard::poll` settles it with `ExecutionState::EffectsUnknown`, the stored
   handle, and `ExecutionError::EffectsUnknown`, not with a plain `failed`. It buys the
   amendment's accepted-action rule across a restart.
4. **The gate tests.** An execution job survives journal replay. A restart after acceptance
   leaves EffectsUnknown and starts no second action. A typed result round-trips through
   `execution_result`, including the CAS spill of an oversized result. These belong in
   `crates/agent/tests/jobs.rs` and should drive the producer from item 1. Written against the
   current tree, they would test functions that no product path calls.

Whether the success criteria can be met:

- **Client CPU (< 5%).** The recorded tree-only `bb` client ratio was 1.5%; the omp client ratios
  were 5.2% and 3.6%. These figures may omit envd, so they do not establish a client-cost verdict.
- **Warm wall time (≤ 1.5× warm local, so 252.6 s for `omp-envd`).** Not shown to be
  unreachable, but no omp product path can reach it. One `bb remote` rep met it (210.9 s, 1.25×)
  and the three-rep mean (308.7 s) did not, and the reps do not record whether a runner was cold.
  `bb remote` is an operator tool, not omp product code. Both `omp-envd` runs through the omp REAPI
  backend paid a cold remote build. [INFERENCE] On BuildBuddy no omp REAPI run can be warm. The
  2026-10-10 recycling probe found a fresh boot on each of four sequential raw REAPI actions with
  `recycle-runner=true`, and `crates/driver/src/adw/remote.rs:validate_cache_policy` refuses the
  action cache under the `buildbuddy` profile. A warm omp run needs a warm-state backend. The
  candidate is the BuildBuddy Run API backend, which no product path composes and whose snapshot
  contract the 2026-10-31 amendment lists as UNVERIFIED.
- **Client peak memory: relief, decided 2026-11-04.** The former requirement that client peak be
  under 5% of local peak is superseded. The §G1 ratios above are historical comparisons only.
  That ratio let a heavier recipe make the same unchanged client pass. Relief instead answers what
  offloading gives back. Its owner-set threshold and measurement boundary remain unresolved; see
  the Measurement plan. The existing §G1 figures cannot establish a relief verdict.

### BuildBuddy coverage of REAPI

| REAPI surface | Standard (REAPI line) | BuildBuddy | Notes |
|---|---|---|---|
| Capabilities | `:646`, `ServerCapabilities` `:2206` | yes | API 2.0-2.11, digest list, `update_enabled` by role |
| CAS `FindMissingBlobs`, `BatchUpdate/ReadBlobs`, `GetTree` | `:360-439` | yes | Batch limit "protocol limit" |
| ByteStream incl. `compressed-blobs/zstd` | `:213-292` | yes | ZSTD only if enabled; read capabilities |
| Split/Splice | `:448`, `:532` | advertised | Not needed |
| Action cache `Get/UpdateActionResult` | `:170`, `:193` | yes | A key that is not read-only, or a personal key of a Writer/Admin user, to write |
| `Execute` / `WaitExecution` (LRO stream) | `:118`, `:136` | yes | Merges identical in-flight actions |
| `CancelOperation` | `:99-101`, LRO `:88-101` | not found | No capability field announces it: call it and map `UNIMPLEMENTED` to `Unsupported`. On BuildBuddy, use invocation cancel (feature-gated code) |
| `Action`/`Command`/`Directory`/`Digest`/`Platform` | `:674`, `:749`, `:1048`, `:1177`, `:934` | yes | Properties in BuildBuddy vocabulary |
| `output_paths` | `:871` | yes | — |
| stdout/stderr digests, exit code, `server_logs` | `ActionResult` `:1250+` | yes | Live streams UNVERIFIED |
| `Action.timeout`, `do_not_cache`, `salt` | `:715`, `:719`, `:729` | yes | Cloud max timeout UNVERIFIED |
| `RequestMetadata.tool_invocation_id` | `:2622` | yes | Keys cancellation and the UI |

### Answers to the owner's ten questions (2026-10-08)

1. **Can current Cargo compilation run remotely without a Bazel migration?**
   - **Yes, for Linux targets, as whole commands.** One Action runs `just test-pkg <crate>` or
     clippy over the captured tree.
   - **No for the macOS developer binary on Linux executors.** The link needs the macOS SDK and
     Homebrew lld, and Apple SDK licensing on non-Apple hardware was not researched. On the free
     tier there are no managed darwin executors. BuildBuddy advertises managed Mac cores on paid
     tiers (Problem 3; terms UNVERIFIED), which could run macOS verification remotely; the binary
     the developer runs is still built and linked on this Mac.
2. **How?**
   - **Now:** `bb remote --script` (Slice 0).
   - **Owned:** a coarse REAPI Action from `omp-exec-reapi` in a digest-pinned Linux image, with
     `PYO3_CONFIG_FILE` pointing at a baked CPython and a recycled Firecracker runner for warm
     `target/` (Slice 1).
3. **Smallest valuable integration now:** Slice 0, with the Slice 0b probe beside it. Both are
   zero code: Slice 0 measures relief, and 0b checks the raw-REAPI assumptions before Slice 1 is
   written.
4. **Is BuildBuddy's direct REAPI suitable for arbitrary build/test commands?** Probably;
   UNVERIFIED until the Slice 0b probe runs. The source shows the protocol path: Execute needs no
   Bazel, and `bb execute` submits arbitrary argv. It does not show that BuildBuddy Cloud handles
   a 15-20 min action with gigabytes of disk. Caveats:
   - no stream-drop cancellation, and `Cancel` skips merged executions;
   - OCI runs with `network=off`;
   - whole-action cache granularity;
   - live logs, PTY, UI visibility and the cloud maximum timeout are UNVERIFIED.
5. **Bazel-specific vs standard REAPI:** see "BuildBuddy findings" 1-4.
   - **Standard REAPI:** CAS, AC, Execute/WaitExecution, ByteStream, capabilities, RequestMetadata.
   - **BuildBuddy-only:** the API-key header, `x-buildbuddy-platform.*` overrides, the property
     vocabulary, invocation cancel, the Run API, `bb remote`, Workflows, and BuildBuddy's BES
     ingestion and UI.
   - **Bazel-only:** BES itself (Bazel's Build Event Protocol), `.bazelrc` flags and
     `bb remote <bazel cmd>` output fetching.
6. **Auth model.**
   - An org or personal API key in `x-buildbuddy-api-key` on every gRPC call.
   - Org keys carry permission checkboxes (read-only, executor). A personal key is capped by its
     owner's user role (Admin, Writer, Developer, Reader), and those roles gate AC writes.
   - Certificate-based auth exists (BB `docs/rbe-setup.md:178`); how Cloud issues client
     certificates is UNVERIFIED.
   - omp keeps the key in the Keychain or the credential store and injects it as gRPC metadata
     only. `bb remote` (Slice 0) does not: the key is readable inside the runner (Part H.2).
7. **Capabilities on the current plan.** There is no account yet. Personal (free) per
   `pricing.tsx`: 80 Linux cores, 100 GB cache transfer, Workflows and BYO runners, no Mac cores.
   - **Answered by the docs:** snapshots hold the VM's whole disk and memory and their cache
     uploads and downloads are billed (Findings 4), so snapshot transfer counts against the 100 GB.
   - **`GetCapabilities` answers** (Slice 0b): whether zstd is on, digest functions, the batch
     limit, API versions.
   - **Still unknown without an account:** the cloud message-size limit, the maximum action
     timeout (a long `--remote_timeout` in Slice 0b shows it), managed arm64, quota numbers, how a
     same-host snapshot resume is metered, and whether `CancelExecutions` accepts a key outside the
     CLI flow (the CLI uses one).
8. **Linux limitations.**
   - amd64 by default; managed arm64 is UNVERIFIED.
   - The default image is 16.04, so a custom image is mandatory.
   - OCI has `network=off`; Firecracker has `external`; `host` is unavailable.
   - PTY is UNVERIFIED, so P6/P7 may not run.
   - Nested bubblewrap, landlock and docker tests are UNVERIFIED. Firecracker can run `dockerd`.
   - macOS `cfg` code is not exercised.
   - The Linux workspace suite has never been gated, so expect pre-existing failures.
   - Default workflow VMs (3 CPU / 8 GB / 20 GB) are too small for an 18 GB test target.
9. **What needs self-hosted executors** (or, for `darwin`, managed Mac cores on a paid tier,
   UNVERIFIED terms):
   - `darwin`: P12, P7's macOS case, the Seatbelt tests, macOS `cfg` coverage, release
     packaging;
   - `windows`;
   - possibly arm64 Linux;
   - `host`/`docker`/`podman`/`sandbox`/`none` isolation;
   - custom hardware.
   For relief, these must run on a machine other than this laptop.
10. **What stays portable to another REAPI provider:**
    - `omp-exec` (domain, adapters, placement, failures);
    - input capture and the Merkle builder;
    - the REAPI client and the `reapi` profile;
    - the output, telemetry and cancellation models.
    Not portable: the `buildbuddy` profile data (header, property names, recycling and isolation
    properties), the feature-gated invocation-cancel code, and Slice 0's `bb remote` usage.
    **Portable for correctness, not for speed:** without BuildBuddy's runner recycling every action
    is cold (Part G), so the near-term relief depends on BuildBuddy.

### Implementation plan (PR-sized, value first)

- **Slice 0 and 0b: no repository change** except, afterwards,
  `docs/audits/remote-verification-trial.md` recording the measurements, the snapshot transfer
  per run and the Slice 0b answers.
- **Slice 1, PR 1a: `crates/exec` (`omp-exec`, new).**
  - Contents: domain types (Part B), the `BuildSystemAdapter` trait and `ExecutionPlan`, the
    `CargoJust` adapter with its checked-in needs table, `ExecutionError` and its exhaustive
    `(ExecutionError, Stage)` classification, a minimal pure `place()` (operator-forced remote
    for eligible requests; `LocalRequired` refused remotely; no fallback), default deny globs,
    and strum enums with `vocab!` names for telemetry.
  - Also: a README, `[lints] workspace = true`, and an `area/env` entry in
    `.github/labeler.yml`.
  - Dependencies: `omp-core`, `omp-adw` (for `Requirement`/`NetworkScope`/`Posture`),
    `thiserror`, `strum`.
  - Tests: unit tests and the classification table test.
- **Slice 1, PR 1b: `crates/exec-reapi` (`omp-exec-reapi`, new).**
  - Protos are vendored under `crates/exec-reapi/proto/`:
    - REAPI v2 `remote_execution.proto`;
    - `semver.proto`;
    - googleapis `bytestream`, `longrunning/operations`, `rpc/status`, `rpc/error_details`, and the
      `api` annotations they import;
    - behind feature `buildbuddy-cancel`, the BuildBuddy protos needed for
      `BuildBuddyService.CancelExecutions`.
  - `build.rs` compiles them with protox plus tonic-prost-build, like `crates/proto/build.rs`.
  - Modules:
    - `profile`: `reapi` and `buildbuddy` as data, including toolchain → image + image env;
    - `tree`: manifest to canonical `Directory`;
    - `cas`: FindMissing, batch, ByteStream, zstd;
    - `execute`: Execute, the WaitExecution reattach, `CancelOperation`, and result fetch;
    - `capabilities`;
    - `buildbuddy_cancel` (feature-gated): invocation cancel.
  - The backend reads blob bytes through a `BlobSource` trait implemented over envd's blob service,
    so it holds no second copy.
  - Its own `area/env` entry in `.github/labeler.yml` (`AGENTS.md`: a new crate gets exactly one
    `area/*` entry).
  - Licence review of every vendored proto, BuildBuddy's included, is part of the PR. Their
    licences were not checked in this pass (UNVERIFIED).
- **Slice 1, PR 1c: capture in envd.**
  - `crates/envd/src/workspace/operations.rs`: a capture-only entry point next to `snapshot_at`,
    with git path sets from `omp-vcs`, the deny filter applied before `hash_file`, the
    `omp_secrets::credential_rules()` content scan, no transition lock and no published
    generation (Part D).
  - `crates/proto/proto/omp/env/v1/env.proto`: a `CaptureInputs` request and reply beside
    `SnapshotWorkspace` (`:954`), and the matching method in `crates/env/src/client.rs` beside
    `snapshot_workspace` (`:1500`).
- **Slice 1, PR 1d: wiring.**
  - `crates/driver/src/exec/{mod.rs,settings.rs}` (new): `sv_exec_*` convars (Part F) with the TLS
    validate hook, backend composition (the `Backend` enum), and credential resolution through
    `CommandCredentials`.
  - `crates/driver/src/adw/production.rs`:
    - `ProductionAdwHost::open` composes an envd environment, which capture, the `BlobSource` and
      `CommandCredentials` all need; today it holds only the root, the context and the resolver
      (`:50-77`);
    - `run_command` builds a `BuildCommand`, plans it through `CargoJust`, and sends eligible
      requests to the REAPI backend; everything else keeps today's local path until slice 2;
    - `AdwHost` reports posture per dispatch and per placement (Part C.2).
  - `crates/driver/src/adw/definition.rs`: the optional per-phase `placement = "local"` field.
  - `crates/app/src/adw_cmd.rs`:
    - add `--exec-policy`;
    - print the placement line.
    (Applying cfg through `process_ctx_with` and wiring Ctrl-C to the cancel token were done in
    `9dd09d888f`; see "Known defects" above.)
  - `crates/observability/src/{semconv.rs,attrs.rs}`: `omp.exec.*`.
  - `scripts/exec-image/` (new): the image recipe and a build script that derives pins from
    `rust-toolchain.toml`, `fetch-python.sh` and `ci.yml`.
  - `.omp/workflows/verify.toml` (new): `just test-pkg omp-envd` and `just clippy` phases.
- **Slice 2:**
  - the Local backend over envd `ExecHost`;
  - the router's four-way policy, fallback and the placement proptest;
  - `crates/driver/src/cleanse/production.rs` routed;
  - output modes.
- **Slice 3:** an SSH backend in `crates/envd` (it owns `russh`) behind the same trait.

### Test plan (owning seams)

- **`omp-exec`** (slice 1).
  - A failure-classification table test: every gRPC code in REAPI `:87-101` × stage (before or
    after acceptance), against the exhaustive `match`.
  - `CargoJust` needs-table tests: `e2e-p12` is never remote-eligible, `fmt` is `LocalRequired`,
    an unknown recipe is `LocalPreferred`, and a project `placement = "local"` only narrows.
- **`omp-exec`** (slice 2). A placement proptest:
  - `LocalRequired` never goes remote;
  - `RemoteRequired` never goes local, under every policy;
  - no placement violates the request's `Requirement`, including a fallback placement;
  - an exit ≠ 0 never falls back;
  - nothing falls back after acceptance;
  - `Cancelled` never falls back.
- **`omp-exec-reapi`.**
  - Golden `Directory`/`Action` digests against REAPI canonical-encoding vectors.
  - Golden `Command` encoding: a root `cwd` becomes an empty `working_directory`, never `"."`.
  - `sv_exec_remote_cache = off` sends `skip_cache_lookup=true` and `do_not_cache=true`.
  - The endpoint validate hook refuses `grpc://` to a non-loopback host.
  - A **fake in-process REAPI server** (tonic) with CAS, AC, Execute and WaitExecution, plus
    injectable faults:
    - a `MISSING` precondition;
    - `UNAVAILABLE`;
    - `RESOURCE_EXHAUSTED`;
    - a stream drop with reattach;
    - `DEADLINE_EXCEEDED`;
    - `CancelOperation` answering `UNIMPLEMENTED`;
    - a fake `CancelExecutions` (feature `buildbuddy-cancel`).
  - Bounded waits; RAII-owned servers.
- **`omp-driver`.** An ADW code phase routed to the fake backend:
  - exit 0 accepts;
  - exit 1 rejects with bounded feedback;
  - an infra fault gives a typed failure that aborts the run, never a local rerun (slice 1);
  - Ctrl-C produces `Cancelled` and a cancel request, and stops the run instead of feeding
    "cancelled" back as a correction;
  - from slice 2: an infra fault before acceptance plus `remote-preferred` and
    `sv_exec_fallback_local` gives a local fallback; after acceptance it gives reattach, then a
    typed failure.
- **`omp-envd`.** Capture:
  - the captured path set equals `git ls-files` (tracked, including a force-added ignored file)
    plus `git ls-files --others --exclude-standard`, minus a deleted file, on a fixture repo;
  - a `.ignore` file has no effect;
  - an untracked `.env` is excluded and counted; a tracked `.env` refuses the run; a content-scan
    hit behaves the same;
  - capture publishes no generation and succeeds while a workspace transition is in progress.
- **Live tests** are gated behind `OMP_EXEC_LIVE_ENDPOINT` plus `OMP_EXEC_LIVE_CREDENTIAL` (a
  credential source, never a value) and skipped otherwise. They never run in CI by default.

### E2E proofs to add

- **P13: remote verification over a fake REAPI server.**
  - `omp adw run` with a remote-placed code phase.
  - It proves: capture, dedupe on the second run, result, cancel, no secret uploaded, and that a
    file deleted between two runs is absent from the second run's input root.
- P13 is the next free id; ADR 0039's planned P11/P12 numbers were reused (`crates/e2e/tests/`).

### Measurement plan

The method follows the audits:
- interleaved arms;
- at least 3 repetitions;
- crates fetched once, untimed;
- no cache priming or purging to flatter an arm: cache state is recorded, not manipulated.

What is measured:

- **Local baseline per recipe** (`just test-pkg omp-core`, `just test-pkg omp-envd`, `just clippy`,
  `just e2e-build`):
  - `/usr/bin/time -l`: wall and user+sys CPU of the whole tree. Its maximum resident set size is
    the largest *single* descendant, not the combined peak of many concurrent `rustc` and link
    processes, so it does not measure RAM relief on its own;
  - system-wide memory sampled once a second during the run: `vm_stat` pageouts and swapouts,
    `sysctl vm.swapusage`, and the summed RSS of the recipe's process tree;
  - the `target/` size delta;
  - with the CI runner service idle and recorded.
- **Remote arms:**
  - cold: a new snapshot key or fresh runner;
  - warm: a recycled runner.
  - No action-cache arm: the action cache stays off while warm runners are in use (Part G).
- **Per remote run:** local capture, FindMissing, upload bytes and time, queue, input fetch,
  execution, output upload, download (from `ExecutedActionMetadata`), local CPU and memory of the
  client sampled as above, and the BuildBuddy cache transfer of the run (snapshots included).
- **Success criteria for Slice 0/1:**
  - Client CPU time remains under 5% of the local recipe CPU time, with the serving envd included
    by role rather than ancestry. The existing tree-only CPU figures may undercount.
  - Memory uses **relief**, decided 2026-11-04: for each recipe, subtract the client peak from the
    warm local baseline peak, in MiB. Each peak is the maximum over once-per-second samples of
    simultaneous summed RSS, not a sum of independently observed peaks. The client sample includes
    the command tree plus its serving envd by role even when already running outside that tree;
    count any process only once. For a shared envd, report bounds: the lower client-cost bound
    excludes its unallocatable RSS and the upper includes all of it. Subtract these bounds in
    reverse order from the local peak to report a relief interval, not a point estimate.
    Report each repetition and its cache and attachment state; do not average incompatible arms.
    The decision rule uses an absolute minimum in MiB, not a fraction of the local peak. A fractional
    threshold would again let a heavier recipe make the same unchanged client pass. Set a separate
    threshold for each recipe: `omp-envd`, `omp-core`, and `clippy` have substantially different
    local peaks. Apply the threshold to the lower relief bound, the end least favourable to passing,
    so a shared envd cannot flatter the result. After the first valid quiet-host run, the owner must
    set the numeric threshold for each recipe. The repetition rule is DECIDED 2026-12-02: every
    repetition must meet the threshold. The existing §G1 figures cannot support a relief verdict. Until then there is no
    pass/fail memory criterion. The current `measure-recipe.py` reports
    tree RSS only and cannot calculate the role-inclusive bound; the harness must capture it
    before this measure is computable. Prior §G1 client figures may omit envd.

  - Warm remote wall time remains within 1.5× warm local wall time. It is unjudgeable for the
    omp product path until a warm-state backend exists. This work is coupled to question 8: the
    required producer and reattach must be built before acceptance, not replaced by an ADW-only gate.
  - Cumulative cache transfer stays inside the Slice 0 stop condition.
  Local wall time alone is not a criterion, because the client waits for the remote run.
- **Result record:** `docs/audits/remote-verification-trial.md`.

#### Proposed relief threshold (2026-12-02, for owner review)

This is a proposal, not a decision. The record stays `proposed`, owner acceptance remains D1, and
no threshold exists until the owner accepts one. It was written on 2026-12-02 from records already
in the tree at `omp2` `42f5ea9bc4`. No build, test, remote run or measurement was made for it.

**What the rule requires, as read here.**

- Quantity: for each recipe and each repetition, relief in MiB is the warm local baseline peak minus
  the client peak. Each peak is the maximum over 1 Hz samples of simultaneous summed RSS. The client
  side is the command tree plus its serving envd by role, each process counted once.
- Interval: the client bounds give relief from (local peak − upper client bound) to (local peak −
  lower client bound). The first end is the lower relief bound.
- Comparison: the lower relief bound must meet an absolute threshold in MiB, set per recipe, on
  every repetition.
- Recipes: `omp-envd`, `omp-core` and `clippy`.
- Timing: the owner sets each number after the first valid quiet-host run.

Four points are ambiguous. Each quote is followed by the reading this proposal uses.

1. The local baseline names four recipes ("`just test-pkg omp-core`, `just test-pkg omp-envd`,
   `just clippy`, `just e2e-build`"), the rule three ("a separate threshold for each recipe:
   `omp-envd`, `omp-core`, and `clippy`"). `RECIPES` in `scripts/measure-adr0040.py` (lines 22-34)
   holds the same three. Reading: three thresholds. `just e2e-build` has no threshold and no harness
   entry.
2. "subtract the client peak from the warm local baseline peak" names one local peak, but the plan
   takes at least 3 local repetitions, and `summary` (`scripts/measure-adr0040.py:341`) prints their
   mean (line 403). Reading: the smallest warm local peak of the session. It is the end least
   favourable to passing, the same principle the rule applies to the client. The alternative is to
   pair each remote repetition with the local repetition interleaved with it.
3. "every repetition must meet the threshold". Reading: lower relief bound ≥ threshold.
4. "After the first valid quiet-host run, the owner must set the numeric threshold for each recipe"
   does not say how the number follows from that run, or whether that run is judged by it. A
   threshold read off a run always passes that run. Reading: that run calibrates, and a later run
   gives the verdict (P2 below).

**Existing measurements.** Line numbers are at `42f5ea9bc4`. "Trial" is
`docs/audits/remote-verification-trial.md`. No record names the measured commit unless stated. The
§G1 table in Status in omp repeats M1, M2 and M5.

| # | Source | Date, record commit | Recipe and arm | Host | Runs | Quantity, unit | Usable for a threshold? |
|---|---|---|---|---|---|---|---|
| M1 | Trial `:131-142` | 2026-10-20, `e9c09dcdbd` | `just test-pkg omp-envd`, local warm | Not recorded; no guard existed (Trial `:355-356`) | Reps 2-3 of 3 (rep 1 cold, excluded); one value, statistic not stated | Summed process-tree RSS peak, 1 Hz (`scripts/measure-recipe.py`): 2616.6 MiB | No. Host not recorded; no per-repetition values; not interleaved with a remote arm. |
| M2 | Trial `:131-142` | 2026-10-20, `e9c09dcdbd` | `just remote-test-pkg omp-envd`, `bb remote` client | Not recorded | 3; one value | Process-tree RSS peak: 201.9 MiB | No. `bb remote` is an operator tool, not the omp client this criterion judges (Gap to acceptance, above). No per-repetition values; host not recorded. The envd caveat does not apply: Trial `:128` limits it to the omp REAPI runs. |
| M3 | Trial `:157-168` | 2026-10-20, `c6abf1f46c` | `just test-pkg omp-core`, local warm, interleaved with M4 | Not recorded | Reps 2-3 of 3; one value | Process-tree RSS peak: 438 MiB | No. Host not recorded; one aggregate value. |
| M4 | Trial `:157-168` | 2026-10-20, `c6abf1f46c` | omp REAPI client over `just test-pkg omp-core` | Not recorded | 3; one value | Process-tree RSS peak: 227 MiB | No. Tree only; envd attachment not recorded (Trial `:120-128`), so the upper client bound is unknown. Host not recorded. |
| M5 | Trial `:182-212` | 2026-10-24, `7b27860d73` | omp REAPI client over `just test-pkg omp-envd` | Not recorded | 2 | Process-tree RSS peak: 290.0 MiB, 215.4 MiB | No. Tree only, as M4. Two runs, fewer than 3. Both failed three tests (Trial `:193-198`); the harness excludes failed runs (`scripts/measure-adr0040.py:267`). Its local comparison is M1, from another day. |
| M6 | Trial `:403-412` | 2026-11-05, `77ce1e7e11`; driver at `10cd9845e4` | omp REAPI client over `just test-pkg omp-core`, pre-flight | Loaded: load 112.8, 3.5 million swapouts, local warm-up compiling at the same time | 1 | Role-inclusive: "envd held 131.3 MiB of 240.6 MiB" at the sample with the highest tree RSS | No. Loaded host; one run; no local arm. The record says these numbers "support no relief or CPU figure" (Trial `:405-406`). |
| M7 | Trial `:350-356`, `:434-442` | 2026-11-05, `77ce1e7e11` | All three recipes, quiet-host session | 43 of 43 guards refused; 16.5-22.8 GiB swap in use | 0 | None | No data. |
| M8 | Trial at `f84ee9ea9c`, `:50-53`, `:60-64`. Removed from the file by `9961d38d9e`; still quoted in `docs/research/provider-neutral-build-execution.md:115`, `:364`, `:385` and `docs/research/omp2-build-acceleration.md:304` | 2026-10-09; measured `omp2` `6dab718d43` | `just test-pkg omp-envd`, local warm (no change; one-line change), and `bb remote` client (seed, branch 1, branch 2) | Local held the cargo lock; memory pressure not recorded | 1 per case | `/usr/bin/time -l` maximum RSS of the largest single process: local 0.8 GB and 3.6 GB; client about 100 MB, about 97 MB, 95 MB | No. Wrong quantity: one process, not the summed tree, which this plan says "does not measure RAM relief on its own". GB and MB, not MiB. One run. |
| M9 | Trial `:73-95`, `:224-251` | 2026-10-18, 2026-10-19 | `omp-exec-reapi` remote runs | Not recorded | 1 each | Wall time only | No memory quantity. |
| M10 | `docs/audits/remote-cache-trial.md:9-15` | 2026-12-02 | Bazel, Cargo and sccache arms | Linux runners only | 1 per stage | Wall time only | No memory quantity; no Mac local arm. |
| M11 | `docs/audits/sccache-mac-measurement.md`; `docs/audits/ci-acceleration-phase-1-2-acceptance.md:1-14` | Last changed 2026-09-24 (`d744164fa8`); 2026-10-13 | Local sccache on the self-hosted Mac runner; CI runs | Not applicable | Not applicable | Wall time only | No remote client; no memory quantity. |

`docs/audits/ci-acceleration-phase-4-measurement.md` was named as evidence for this proposal. It
does not exist: not on `omp2`, not in the history of any local ref, and no `origin` branch carries
it. Phase 4 of `docs/research/ci-test-acceleration.md` (lines 156 and 830) is a `--timings` split
of build time, not a memory measurement.

**Usable numbers: none.** No recipe has a number that meets the rule, for two reasons that apply to
all of them:

1. No valid quiet-host repetition exists (M7), and the rule sets thresholds only after one.
2. No omp client figure is role-inclusive and taken on a quiet host. M6 shows the size of what is
   missing: on a loaded host, envd alone held 131.3 MiB at one sample, so the tree-only figures in M1 to M5 cannot
   stand in for a lower relief bound.

The data cannot support:

- a threshold for any recipe, or one shared number for all three;
- a margin. The only repeat-to-repeat spread recorded is M5, 290.0 − 215.4 = 74.6 MiB: tree only,
  on an unrecorded host, from two failed runs;
- the assumption that summed RSS on this host shows the full peak. M6 and M7 ran with 16.5-22.8 GiB
  of swap in use (Trial `:442`). [INFERENCE] RSS leaves out swapped and compressed pages, so a
  paging host understates both peaks.

**Proposed rule, without numbers.** One rule, applied to each recipe separately.

- **P1, statistic.** Take one valid quiet-host session of `scripts/measure-adr0040.py`, run as in
  Trial `:288-349` under the preconditions at Trial `:451-463`. For each recipe it needs at least
  3 passed remote repetitions with a resolved upper bound (`rss_bounds.status` is
  `sampled_conditional`).
  - `L` = the smallest `tree_peak_rss_mib` over the passed warm local repetitions.
  - `R_i` = `L` − `upper_mib` of passed remote repetition `i`: its lower relief bound.
  - Margin `m` = largest `R_i` − smallest `R_i`, the spread within the session.
  - Threshold = (smallest `R_i` − `m`), rounded down to a multiple of 10 MiB.

  If smallest `R_i` − `m` is 0 or less, propose no threshold for that recipe and record that the
  session showed no reliable relief. Write the arithmetic, with every `R_i`, in the result record.
  The minimum is used because every repetition must pass. The spread is subtracted so that ordinary
  variation in the next session does not fail an unchanged client. Rounding down never raises the
  bar. The 10 MiB step is a convention; samples have 0.1 MiB resolution
  (`scripts/quiet-host.py:669-674`). The data can show what relief is reliably achieved. It cannot
  show what relief is worth having; the owner may set a higher number for that reason.
- **P2, calibration.** The session that sets a threshold is not judged against it. The verdict
  comes from the next valid quiet-host session, in which every repetition's lower relief bound must
  meet the threshold. Alternative for the owner: judge the first session by a lower relief bound
  above 0 on every repetition, and apply P1 from the second session on.

| Recipe | Usable data | Proposed number | Measurement needed |
|---|---|---|---|
| `just test-pkg omp-envd` | None (M1, M2, M5 and M8 are unusable) | None | One valid quiet-host session as in P1: 3 warm local and 3 remote repetitions, interleaved, every guard passed; then a second session for P2. On 2026-10-24 both remote runs failed three process-lifecycle tests (Trial `:193-198`), and the harness excludes failed runs (`scripts/measure-adr0040.py:267`). Either those tests pass remotely first, or the owner rules that a failed run's memory samples count. |
| `just test-pkg omp-core` | None (M3, M4 and M6 are unusable) | None | The same two sessions. |
| `just clippy` | None; never measured on either arm | None | The same two sessions (workflow `g1-clippy`). |
| `just e2e-build` | None | None; the rule names no threshold for it | The owner decides whether it needs one. If so: a `RECIPES` entry and a G1 workflow (`.omp/workflows/` holds only `g1`, `g1-core` and `g1-clippy` for G1), then the same two sessions. |

The trial estimates one session of 18 repetitions at about 2-3 hours, as an inference (Trial
`:464-466`).

**What the scripts already compute.**

- Local warm peak per repetition: `run_recipe` in `scripts/quiet-host.py` writes `tree_peak_rss_mib`
  (line 669), the maximum of the 1 Hz samples taken by `sample_loop` (line 492; peak at line 566).
  The local arm gets no envd attribution, because `run_one` passes `project_root` only for remote
  runs (`scripts/measure-adr0040.py:260`).
- Client bounds per repetition: `run_recipe` (lines 658-674) sets `tree_plus_envd_peak_rss_mib`,
  never below the tree peak, and `tree_without_envd_peak_rss_mib`, using `serving_envd` (line 163)
  and `attribute_processes` (line 241). `run_one` stores them as `content.rss_bounds`
  (`scripts/measure-adr0040.py:322-324`), next to the sharing state.
- Host guard: `guard` (`scripts/quiet-host.py:404`) and `refusals` (line 376).
- `tree_rss_kib` in `scripts/measure-recipe.py` (line 20) sums the command tree only and cannot give
  the bounds. M1, M2 and M5 name it (`e9c09dcdbd`; Trial `:190`); M3 and M4 do not say which script ran.

No script computes relief, `L`, the spread or a threshold check. `summary`
(`scripts/measure-adr0040.py:341`) prints the local arm as a mean (line 403), each remote value per
repetition, and the ratio as "withheld". P1 can be computed by hand from the JSONL fields above, so
reproducing it needs no script change. A later change, not made here, could: print each local
repetition and `L` instead of the mean; add, per remote repetition, the interval from `L` −
`upper_mib` to `L` − `lower_mib`, marked `unresolved` when a bound is missing; print the smallest
`R_i`, `m` and the P1 value per recipe; and, once the owner sets numbers, take a threshold per
recipe and mark each repetition pass or fail on its lower bound. A `just e2e-build` threshold also
needs the `RECIPES` entry and workflow named above.

Two sentences in this record predate the harness. The rule above says the harness "must capture"
the role-inclusive bound "before this measure is computable", and open question 7 says that
accounting "is also missing from the harness". `scripts/measure-adr0040.py` with
`scripts/quiet-host.py` captures both bounds (Trial `:358-387`); only `scripts/measure-recipe.py` is
tree-only. This proposal leaves both sentences for the owner.

### Relationship to P14, P15, P16 and other ADRs

- **P14, P15 and P16 are not repo artefacts.** They are tracks defined only in the parked,
  non-authoritative note `docs/parked/2026-10-06-p14-p16-architecture-notes.md:1-5`. `PLAN.md`
  and `.plan/` are absent from this checkout.
- **P16 (Build/Execution).** This ADR is the omp-owned form of "P16.8 BuildBuddy/Bazel remote path"
  (`:542-554`). It **replaces** the parked sketch "Bazel → BuildBuddy remote cache + remote
  execution" (`:500-509`) with "no Bazel; REAPI behind an adapter". It keeps that note's principles:
  - planner ≠ executor ≠ cache (`:59-86`);
  - bypass rather than guess;
  - an explicit adapter, never "mbx → BuildBuddy" (`:511-515`).
  Its metrics list (`:556-570`) seeds the measurement plan.
- **P15 (orchestration).** In-flight dedup and checking the cache before taking a permit
  (`:90-140`, `:338-362`) are a later router feature.
- **P14 (review semantics).** No relationship.
- **ADR 0039.**
  - A fleet worker (K2) may use this router for its own commands.
  - Both share enforced-posture admission (B5) and SHA-256 blob exchange (B7).
  - This ADR places commands; 0039 places sessions.
- **ADR 0007.** Remote warm runners mitigate the cold builds of isolated children.

### Future polyglot products

Each adapter is data plus argv shaping in the BuildSystem layer, seeded by the cleanse families.
None touches a backend.

| Product | Adapter emits | Remote prerequisites (image) | Notes |
|---|---|---|---|
| Maven / Gradle | `mvn -B verify`, `gradle check` | JDK plus a prefetched or `network=external` repository | Gradle has its own remote build cache. That is the build tool's choice, like Bazel. |
| Go | `go vet ./...`, `go test ./...` | Go toolchain and module cache | — |
| .NET | `dotnet build`/`test` | SDK | Windows targets need self-hosted executors |
| npm/pnpm | `pnpm -r test` | Node and the store | `node_modules/` is excluded from inputs, so the action installs from the lockfile |
| Python | `uv run pytest` | `uv`, interpreter | — |
| Bazel | `bazel test //...`, Local-placed | n/a | Bazel offloads itself (Part A.4) |

### Risks

- **Disclosure.** Source and any mis-excluded secret reach a third party. Mitigations: the default
  deny list, the content scan, untracked-file policy, operator-only enablement, and pre-run
  listing in Slice 0.
- **Credential exposure in Slice 0.** `bb remote` hands the API key and a GitHub App token to
  every process in the runner, including third-party build scripts and tests, with external
  network (Part H.2). A stolen key with AC write could forge cached results. Mitigations: a
  dedicated organization and key, deleted after the trial; the trial organization's action cache
  never gates a verdict; `unset` at the top of the script.
- **Action-cache poisoning.** Any holder of a key with AC write can write entries, and warm
  runners are not hermetic. Mitigation: the action cache is off whenever warm state is used, and
  an AC hit is never an acceptance (Part G).
- **Linux failures that are not offload failures.** The Linux suite was never gated (`ci.yml:338`
  is macOS only).
- **Warm state does not hold.** Runner recycling is best-effort, so remote cold runs at default
  sizes can be slower than local.
- **Relief is tied to BuildBuddy for now.** The warm path uses BuildBuddy-only properties; another
  REAPI server gives correct but cold runs (Part G).
- **Leaked remote work after cancel** if invocation cancel fails, or for an execution another
  request merged onto. It is bounded by `Action.timeout` (30 min by default).
- **Cost and quota surprises.** Snapshots count as billed cache transfer and can be tens of GB
  each (Findings 4); Team pricing has placeholders. Mitigation: the Slice 0 sizing, save policy
  and stop condition.
- **Image drift from the pins.** Mitigation: the image is derived from the repo files and its
  digest is in the action key.
- **The largest load source may be CI on this laptop (R0),** which no BuildBuddy slice fixes.

### Not verified

- Whether `vars.MACOS_RUNNER` still targets this laptop.
- Swap of any recipe. Peak process-tree RSS is measured for `omp-envd` and `omp-core`
  (`docs/audits/remote-verification-trial.md` §G1).
- BuildBuddy Cloud specifics:
  - message-size limit;
  - maximum action timeout;
  - whether ZSTD is enabled;
  - managed arm64;
  - PTY;
  - nested sandboxes;
  - UI visibility of raw REAPI;
  - live stdout streams;
  - `CancelOperation`;
  - `CancelExecutions` outside the CLI;
  - whether input mtimes are preserved;
  - whether the workspace path is stable across recycled runs;
  - whether a runner is recycled after a non-zero exit;
  - how a same-host snapshot resume is metered (that snapshots are billed transfer is documented);
  - Team prices, and the terms of managed Mac executors.
- The scope of the GitHub App token BuildBuddy passes to the runner.
- The Slice 0 and 0b sketches as written. Slice 0 later ran as `just remote-test-pkg` and
  `just remote-seed`, and the 2026-10-10 recycling probe ran `bb execute`
  (`docs/audits/remote-verification-trial.md`).
- Whether `bb remote --container_image` accepts the `ubuntu-24.04` alias.
- Pants or Reclient on BuildBuddy.
- The licenses of the vendored protos.
- Apple SDK licensing for cross-builds.

### Open questions for the owner

1. **R0.** Should this laptop keep serving omp CI, and the two other runner services? It is likely
   the largest load.
2. **Disclosure.** Is uploading the omp2 source to BuildBuddy Cloud acceptable, and is linking the
   private repo to BuildBuddy acceptable for Slice 0, given that the key and a GitHub App token
   are readable inside the runner?
3. **Image hosting.** Where is the image hosted (public registry or private with registry
   credentials), and who rebuilds it?
4. **Scope of Linux remote verification.** Should it become a CI gate (closing the `AGENTS.md:86`
   discrepancy), or stay a developer tool?

**Owner answers, 2026-12-22 (relayed in chat, not quoted; recorded here by the agent):**

- Q2 (disclosure): acceptable for the ADR 0085 O8 run. The repository is public (`blyzer/oh-my-pi`, `isPrivate: false`), so the source uploaded is already public; the owner asked that the record say so rather than claim private source. The tracked-file scan found no real credential values. One tracked file, `.remember/remember.md`, names a local home-directory path; it discloses nothing beyond that path.
- Q3 (image hosting): keep the pinned image `ghcr.io/blyzer/omp-reapi` (digest in `sv_exec_remote_image`); the owner rebuilds it.
- Q1 and Q4 are unanswered.
5. **Budget.** Is Personal-tier capacity (80 cores, 100 GB transfer, snapshots included) enough,
   or Team? Should BuildBuddy be asked about managed Mac cores (R4b) for the macOS proofs?
6. **`.gitignore`.** Change `/vendor/` to `/vendor`, so the worktrees' `vendor` symlink stops
   showing as untracked? It is a separate one-line change.
7. **Success criteria for `omp-envd`: DECIDED 2026-11-04.** Adopt relief, local peak minus
   client peak. The threshold is absolute, not a fraction of local peak, and is set per recipe.
   Apply it to the lower relief bound when envd is shared. A fractional threshold would let a
   heavier recipe make the same unchanged client pass. After the first valid quiet-host run, the
   owner must set the numeric threshold for each recipe. The repetition rule is DECIDED 2026-12-02:
   every repetition must meet the threshold. The §G1 figures cannot support a relief verdict. Role-inclusive envd
   accounting is also missing from the harness. Warm wall time remains unjudgeable until a
   warm-state backend exists. See Measurement plan and Gap to acceptance.
8. **Scope of the production gate: DECIDED 2026-11-04.** Build the execution-job producer and a
   real reattach before acceptance; do not narrow the gate to ADW. Journal replay, crash handling
   and result persistence need a product-created journaled job, not library-only tests of unused
   paths. [ADR 0047](0047-agent-build-execution-model.md) is the companion for agent builds; its
   job-board integration (accepted with conditions 2026-11-11) does not yet specify the producer caller.
9. **Code location and shipping: dimension 1 DECIDED 2026-11-05.** BuildBuddy does not stay in
   `omp2`. Core keeps only the generic, extensible ground, and vendor integration moves outside as
   an extension. Dimension 2, what ships in the binary, was scoped on 2026-11-05 and now has code, unproven live (see "Status in omp"). See
   [Amendment (2026-11-05)](#amendment-2026-11-05-vendor-integration-leaves-core).

### Review record (2026-10-08)

Two technical reviews of the first draft (`b47e6dea02`) were checked against the cited code and
sources, and every finding that held was applied above. Two points were not applied as stated:

- **Move the plan, test, risk and Q&A sections out of `## Status in omp`.** Not applied. ADR 0039
  uses the same layout (`docs/adr/0039-remote-control-and-factory-modes.md:542-747`), and the
  section still opens with the status label and names real paths, as `docs/adr/README.md:30-38`
  asks.
- **"The REAPI client in `crates/driver` contradicts ADR 0006 and AGENTS.md."** Not applied as
  stated. Driver is where network service clients are composed (`AGENTS.md:186-188`), as the
  inference services are, and those already send project content to third parties. The parts
  that held were applied: capture and blob reads stay in envd behind the env protocol, `omp adw
  run` must compose an envd environment, and agent-initiated runs need operator approval
  (Part A.3, PR 1c and 1d).

The remaining finding (`docs/adr/README.md` listed 0039 but not 0040) was applied in the same
change: 0040 is indexed under Runtime.

## Amendment (2026-10-10): backend-neutral option D and recycling evidence

The owner selected option D: `omp-exec` remains backend-neutral; BuildBuddy Run
API is the first optimized backend; generic REAPI is the portable backend; both
are optional and selected by capabilities/configuration. BuildBuddy-specific
features must not enter the core contract. The probe evidence this paragraph
originally waited for is recorded below, so Slice 1 is not blocked on it;
future BuildGrid, Buildfarm, Google RBE and GitHub-hosted backends must remain
addable without changing the core.

The follow-up recycling probe ran four sequential `bb execute` actions with
`recycle-runner=true`, `preserve-workspace=true`, default isolation and the
pinned Ubuntu 24.04 runner. Every action reported a different `boot_id`, a
fresh uptime below 0.1 seconds and no persisted marker. Raw REAPI recycling
therefore did not produce a warm workspace under these properties. The warm
behavior remains specific to BuildBuddy Run API snapshots (`bb remote`).

Evidence: `docs/audits/remote-verification-trial.md`, Slice 0c.
Decision: keep REAPI portable/cold-capable; use BuildBuddy Run API snapshots
for the optimized backend; do not make runner recycling a Slice 1 prerequisite.

## Amendment (2026-10-31): accepted-action lifecycle and adversarial design gate

The ADR0040-K adversarial review selected Design A over backend-owned durable run records, but
returned **REVISE DESIGN A** before production approval. Journal and CAS remain the only durable
authority. The runtime job board remains a disposable index.

The accepted-action rule is now explicit. A backend-neutral execution lifecycle MUST record the
requested, accepted, settled, and effects-unknown states. An accepted execution carries a
versioned opaque reattach handle. If the watcher loses the terminal effect after acceptance,
the journal MUST record EffectsUnknown and the system MUST NOT start a second action. Provider
idempotency or lookup is REQUIRED before any retry can be considered safe.

The first implementation slice (`01f8151003`) added the code that persists backend identity, the
opaque handle, the typed failure class, and a compact bounded execution result projection through
the existing session journal and CAS path (`crates/session/src/components/jobs.rs:insert_execution`,
`crates/agent/src/jobs.rs:commit_settlement`). No product path calls that code, because nothing
creates a `JobKind::Execution` job. No execution is persisted (see "Status in omp"). The local,
SSH and BuildBuddy Run API backends report `ResumeSupport::Unsupported` until their contracts are
verified. Generic REAPI is the only backend that reports `ResumeSupport::Reattach`. Nothing
resumes a run, because `crates/agent/src/jobs.rs:reattach_execution` is a stub.

The following BuildBuddy Run API facts remain **UNVERIFIED** and are not part of the supported
contract: client-supplied idempotency or invocation lookup, snapshot request and response fields,
snapshot retention, and REST cancellation authorization. No implementation may infer those fields
from the Run API's returned invocation ID.

Production gate: journal replay, accepted-action crash handling, typed result persistence, and
owning-crate tests MUST pass before this ADR can move from proposed to accepted. The full BuildBuddy
warm-snapshot path remains a follow-up provider verification, not a hidden fallback.

## Amendment (2026-11-05): vendor integration leaves core

The owner ruled on the first two dimensions of the owner question in Context.

- **Dimension 1, code location, is decided.** BuildBuddy does not stay in `omp2`. Core keeps only
  the generic, extensible ground. Vendor integration moves outside as an extension.
- **Dimension 2, what ships in the binary, is scoped but not built.** The owner ruled to build
  what is needed and left the shape to engineering judgement.
  [docs/research/exec-out-of-core.md](../research/exec-out-of-core.md) proposes that shape.
- **Dimension 3, integration, stands as Phase 0 recorded it.** No existing host carries an
  out-of-core backend as it stands.

Nothing in this amendment is implemented. At `230efc0df8` every vendor item named below is still
in core. This record stays proposed. The production gate of the 2026-10-31 amendment, the gap to
acceptance, and the success criteria are unchanged.

Note 2026-12-07: "scoped but not built" and "Nothing in this amendment is implemented" describe `230efc0df8`. Dimension 2 now has code: `crates/driver/src/delegated_backend.rs` (`DelegatedBackend`, which reaches `exec_<family>/describe`, `exec_<family>/start`, `exec_<family>/poll`, `exec_<family>/get_log` and `exec_<family>/cancel` through `InvokeDevice`, ADR 0081 S2; for the BuildBuddy delegate the root is `exec_buildbuddy`) and `extensions/buildbuddy/`. It is unproven live (ADR 0081 S3), and the backend declares `CancelSupport::None`.

Note 2026-12-10 (owner decision, option 1, per-family device roots): the delegate is the parent `exec_<family>@<family>.<rev>`, and its leaves mount under the root `exec_<family>`, not under the shared root `exec`. Two first-party delegates both declared the tool name `exec`, and production assembly refuses a second tool of one name, so the Environment did not open with both loaded. `DelegateParent::declared_by` keeps only a parent named `exec_<its family>`. The statement of 2026-12-02 above that the delegate is the `exec@<family>.<rev>` parent is superseded by this note. ADR 0081, section "Owner decision (2026-12-10): per-family device roots", holds the decision and its scope.

### Grounds for the ruling

These grounds come from this record and the tree at `230efc0df8`. They are not quotations of the
owner.

1. Context makes BuildBuddy never a hard dependency, and the 2026-10-10 amendment keeps
   BuildBuddy-specific features out of the core contract. Vendor code still reached core crates.
   `omp-exec-reapi` holds `Profile::buildbuddy` and the `buildbuddy-cancel` module, and
   `crates/driver/Cargo.toml:51` enables that feature for every `omp-driver` build.
   `crates/driver/src/adw/remote.rs` branches on the name `"buildbuddy"` three times, although
   Part A.3 says "No other code branches on a vendor name".
2. The vendor code separates without first replacing envd internals. `omp-exec-buildbuddy` and
   `omp-exec-reapi` depend on no envd, driver, session, journal, or agent crate, and no workspace
   crate depends on `omp-exec-buildbuddy`.
3. Providers already follow this rule. `AGENTS.md` makes providers catalog data and keeps code for
   genuinely distinct wire behavior. BuildBuddy's distinct wire behavior now leaves core with the
   vendor.
4. Context notes that moving a crate to another repository does not stop it shipping. Placing the
   vendor integration in an extension settles its location and also keeps the vendor client out of
   the binary.

### What this supersedes

- In Part A.1, the `ExecutionBackend` layer becomes `Local (envd ExecHost) | Reapi | Ssh |
  Delegated | …`. `Delegated` is one in-core adapter for a backend outside the binary. REAPI has
  no named vendor profile in core, and its profile values are operator or extension data.
- In Part A.3, "BuildBuddy is mostly a profile, as data" still holds for the data, which moves out
  of core constants. "One piece is code", the `buildbuddy-cancel` module in `omp-exec-reapi`, is
  superseded. Invocation cancel moves to the extension.
- In the 2026-10-10 amendment, BuildBuddy Run API snapshots remain the measured warm path. The Run
  API backend is reached through the extension, not through a core crate.

The title still says "BuildBuddy is one replaceable REAPI backend". Read it as a backend reached
through operator data or an extension.

### The line at `230efc0df8`

| Crate | Verdict |
|---|---|
| `omp-exec` | Generic ground. `CargoJust` and `RepoPins` encode this repository's recipes and pins, and they must become generic. |
| `omp-exec-local` | Generic ground. |
| `omp-exec-ssh` | Generic ground with no composer. PR #486 (`f796e0b78f`) removed it from `crates/driver/Cargo.toml`, so "Status in omp" is out of date on that point. |
| `omp-exec-reapi` | Generic ground, except for three vendor items: `Profile::buildbuddy`, the `buildbuddy-cancel` feature with its vendored protos, and the canceller that `omp-exec-buildbuddy` uses. |
| `omp-exec-buildbuddy` | Vendor integration. The whole crate moves to the extension. |

### Dimension 2 is scoped but not built

`ExecutionBackend` is statically dispatched and not dyn-compatible, so the binary must carry one
concrete adapter that delegates outward. The research note recommends four short operations
(`describe`, `start`, `poll`, and `cancel`) carried by a Python extension. Core owns the run loop,
the journal record, and the reattach handle, so no delegated call outlives its reply. The note
costs four alternatives: an erased in-process bridge, a long-lived program under the envd
named-process supervisor, a one-shot program, and a local REAPI shim. It also names the generic
ground that must replace `repo_pins`, which today makes `ProductionAdwHost::run_remote` work only
in this repository.

The recommendation needs Phase 0 changes 1 and 3, a route that core can call and the model
cannot, an envd entry point for extension calls, and the composition enum that the gap's item 2
already needs. It does not need Phase 0 changes 2 or 4. None of this is built.


## Amendment (2026-11-11): the producer and reattach exist in code; what remains

This amendment is proposed. Section 0 is verified fact and needs no decision. Sections 1 to 4 and 6 are recommendations for the owner and bind nothing until the owner accepts them. The record stays `proposed`, and nothing here accepts the 2026-10-31 production gate.

Method. Every fact was read at `origin/omp2` `5b0cd838c9`, the PR base; line numbers refer to that commit. Short names: `jobs.rs` is `crates/agent/src/jobs.rs`, `tests/jobs.rs` is `crates/agent/tests/jobs.rs`, and `remote.rs` is `crates/driver/src/adw/remote.rs`. No Rust was built, run or changed. Test names were confirmed to exist by search; test bodies were read only where a row says so; test results come only from the observed run in section 5, Step 1. Anything else is UNVERIFIED. The exception is ADR 0047's status and condition C2, read from `origin/omp2` `03e79c0f69` (section 7), where PR #589 is merged (`78ffacd034`).

### 0. Verified baseline

The 2026-11-04 assessment in the Status section, its Gap list (lines 1259–1315) and its production-gate paragraph describe a tree that no longer exists. Git history shows that the producer, the agent tool, real reattach and restart settlement landed on 2026-11-08, after that assessment. The owner's decision of 2026-11-04 (open question 8) still stands: acceptance needs a producer and a real reattach. Both now exist in code. Acceptance and a live check do not.

| Item | Where (base `5b0cd838c9`) | Evidence |
|---|---|---|
| Execution job kind | `jobs.rs:50` `JobKind::Execution` | Added in `8f90b08ae8` (2026-10-18). |
| Producer | `jobs.rs:1024` `start_execution` | Journals the request (`insert_execution`, :1055), then the submission marker (`mark_execution_submitting`, :1073), then spawns `start_execution_run` (:1083; defined :1822). Production code: the `#[cfg(test)]` module begins at :2615. Added in `da1f9a0a25` (2026-11-08). |
| Product caller | `remote_build.rs:181` `run`; :254 `jobs.start_execution` | The `remote_build` session tool. Composed only at `crates/driver/src/headless/kernel.rs:3169`, and only when `sv_exec_agent_runs` is set (`remote_build.rs:44–47`, default `false`). Added in `9d29d827bc` (2026-11-08). |
| Approval proof | `jobs.rs:170` `AuthorizedExecution`; `remote_build.rs:354` `ask`, :401 `authorize` | Minted only by `from_session` (jobs.rs:176–218) from a decided, approved, journaled prompt that covers the network kind and the host. A timeout, an unreachable route or a non-user source approves nothing. One approval spends at most one start (`ApprovalSpent`, jobs.rs:262). |
| Real reattach | `jobs.rs:1669` `reattach_execution`; `crates/app/src/jobs_cmd.rs:105` | Refuses before any backend contact (section 4), calls `backend.reattach` (jobs.rs:1704), then journals `jobs.resume` (`resume_txn`, :2104). Added in `8084b0964b` (2026-11-08). No `call backend.reattach` TODO remains in `crates`. The agent-level tests use test doubles; the live REAPI reattach test (`crates/exec-reapi/tests/live_buildbuddy.rs:324`) was not run for this amendment. |
| Restart settlement | `jobs.rs:1212` (orphan step of `poll`, :1140); `orphaned_execution`, :2194 | Settles from the journal only: a stored handle gives `EffectsUnknown`; a marker without a handle gives `SubmissionUnknown`; neither gives `NotSubmitted`. Nothing on this path contacts a backend (doc of `orphaned_execution`). |
| Accepted handle | `jobs.rs:1140` `poll`; production emission `crates/exec-reapi/src/execute.rs:937` | `poll` journals `Accepted` with the handle. The journal learns of acceptance on the next `poll`, not at acceptance (section 3, window 4). |
| Settlement and spill | `jobs.rs:2375` `commit_settlement`; :2319 `bounded_output` | Output above the bound goes to `session.blobs().put`, and the journal keeps an `artifact://sha256/…` reference (:2319–2338). The typed `execution_result` is written at :2433 and read back by `resolve_execution_result` (:2365). |
| Backend contract | `crates/exec/src/backend.rs:139` `ExecutionBackend`; :168 `ExecutionRun`; :124 `ReattachContext`; :47 `BackendCapabilities` | Generic and never `dyn`. A zero `remaining_deadline` is valid (doc of `ReattachContext`). |
| Resume support | `crates/exec/src/handle.rs:24` `ResumeSupport`; `backend.rs:59` | `Unsupported` in `LocalBackend` (`crates/exec-local/src/lib.rs:56`) and `SshBackend` (`crates/exec-ssh/src/lib.rs:51`). `Reattach` in `ReapiBackend` (`crates/exec-reapi/src/execute.rs:186`, :228). No core backend reports `Snapshot`. |
| Reattach handle | `crates/exec/src/handle.rs:59` `ReattachHandle` | `{schema, backend, operation, id}`, schema `V1`. `operation` is opaque to `omp-exec` (doc of the struct). |
| Resume in REAPI | `crates/exec-reapi/src/execute.rs:333` `reattach`; :453 `reattach_request` | Calls `WaitExecution` with the stored operation name (:460) and bounds the wait by the remaining deadline (:468). |
| BuildBuddy | no `crates/exec-buildbuddy` directory | Consistent with the 2026-11-05 amendment. |
| Tests | `tests/jobs.rs` | 24 `Session::open` call sites. The execution tests reopen a file-backed journal (for example `tests/jobs.rs:1356`, :1607, :1942). |

### 0.1 Statements this amendment supersedes

The quoted text stays as written. The right-hand column says what replaces it.

| Where | Stale text (quoted) | Replacement |
|---|---|---|
| ADR 0040:1191 | "`crates/session/src/components/jobs.rs:accept_execution` has no" | The function no longer exists (no match in `crates`). The producer is `start_execution` (jobs.rs:1024). |
| ADR 0040:1196 | "The execution branch of the persistence code is unreachable from any product path." | Section 0, rows Producer and Settlement. |
| ADR 0040:1205 | "Reattach is a stub." | Section 0, row Real reattach. |
| ADR 0040:1208 | "has four implementations and no call" | `reattach_execution` (jobs.rs:1704) is the call site. |
| ADR 0040:1210 | "but no test calls it." | Calls exist at `crates/exec-reapi/src/execute.rs:1706`, :1729, :1759 and :1784 (test bodies not read). |
| ADR 0040:1213 | "A restart after acceptance does not record EffectsUnknown." | Section 0, row Restart settlement; `tests/jobs.rs:1341`. |
| ADR 0040:1217 | "No test covers execution-job journal replay, accepted-action crash handling, or typed result persistence." | Section 3 and section 4 test names, all confirmed to exist. |
| ADR 0040:1267 | "and no caller is specified." (Gap 1) | Section 1. |
| ADR 0040:1777–1781 | "No product path calls that code" and "`reattach_execution` … is a stub." (2026-10-31) | Describes the tree on 2026-10-31. Section 0 replaces it. |
| ADR 0040:1187 | "The 2026-10-31 production gate is unmet:" | Its code conditions now have tests (sections 3 and 4). Acceptance and the live check remain open (D1, D6). |
| STATUS.md:52 | "No product path produces a `JobKind::Execution` job and `reattach_execution` is a stub." | Corrected in this PR. |
| STATUS.md:71 | "settles an execution job `failed` without EffectsUnknown, though no product path creates such a job." | Corrected in this PR. |
| TASKS.md:242–243 | "It now waits on a `JobKind::Execution` producer, because without one no handle is stored" | Corrected in this PR, together with line 178 of the same file. The ADR 0039 item keeps its other blocker. |

Still true and kept: ADR 0040:1194 "drops the handle carried by" (the `Accepted` arm at `remote.rs:163` keeps only a flag), and ADR 0040:1195 "owns no session journal and no job board" (the ADW driver names no `Session` or `JobBoard`; its only match is an error variant, `crates/driver/src/adw/production.rs:68`).

### 1. Who calls the producer

Decision: the agent tool is the producer. It already is: `RemoteBuildTool::run` (`remote_build.rs:181`). The operator command `omp jobs attach` is a resumer, not a producer. The ADW remote code phase is not a producer for Gaps 1–4.

Reasons, all verified:

1. Only `start_execution` journals a request, spends an approval and calls `backend.start`, and it does so only after the marker is journaled (jobs.rs:1024–1083). Another caller would have to reproduce the approval check and the journal order, and nothing would enforce either.
2. `omp jobs attach` can resume only a handle that a producer has already journaled. `resumable` (jobs.rs:2068) refuses any job without an accepted handle. It cannot build an `ExecutionSubmission` (jobs.rs:251), so it is not a producer.
3. The ADW remote phase has no session and no job board (section 0.1). Its policy, `AdwExecPolicy` (`remote.rs:55`), is operator configuration, not a per-run decided prompt, so it cannot mint `AuthorizedExecution`.
4. The agent tool meets 2026-11-04 Gap 1 as written: a product caller mints the submission, journals it, and hands the run to the board.

What the ADW remote code phase must change if its runs are to be durable (not required for Gaps 1–4; see D2):

- Run inside a `Session` it owns, opened from the journal that `omp adw run` already has, and fail closed when there is none.
- Replace the operator `remote-only` setting as the only approval with a prompt journaled in that session, and mint `AuthorizedExecution` from it with `from_session`.
- Start through `JobBoard::start_execution`, and stop discarding the `Accepted` handle at `remote.rs:163`. The handle must reach the journal through `poll`.
- Compose the backend through the `ExecutionSettings::connect` path that `EnvironmentHost::connect` uses (`remote_build.rs:126`, `type Backend = ReapiBackend<EnvironmentInputs>`), not a second composition.

### 2. Types and where they live

| Type | Home | Notes |
|---|---|---|
| `ExecutionRequest`, `BackendCapabilities`, `ExecutionBackend`, `ExecutionRun`, `ReattachContext` | `crates/exec` (`backend.rs:47, :124, :139, :168`) | Pure. Generic traits, never `dyn` (module doc of `backend.rs`). |
| `ResumeSupport`, `ReattachHandle` | `crates/exec/src/handle.rs:24, :59` | Versioned handle (`schema: ReattachSchema::V1`) with an opaque `operation`. |
| `ExecutionState`, `ExecutionResult`, `ExecutionEvent` | `crates/exec/src/result.rs:140, :109, :179` | `ExecutionState` has six variants: `Requested`, `Accepted`, `Settled`, `EffectsUnknown`, `SubmissionUnknown`, `NotSubmitted`. The 2026-10-31 list names four; the code is the reference. |
| `ExecutionError` | `crates/exec/src/error.rs:137`; variants `ResumeUnsupported` :226, `EffectsUnknown` :232, `SubmissionUnknown` :238, `NotSubmitted` :241, `InvalidHandle` :245 | Typed failures, classified in the same file. |
| `JobKind::Execution` payload | `jobs.rs:452–467`, optional journal properties on the job node | Not a separate typed payload. Keys are in `crates/session/src/components/jobs.rs:59–81`: `backend`, `reattach_schema`, `reattach_handle`, `submission_started`, `request`, `output_mode`, `destination`, `deadline`, `approval`, `execution_result`, `execution_failure`, and `execution_state`. |
| `ExecutionSubmission` | `jobs.rs:251` | `owner: Str`, `identity: Str`, `request`. The owner is a free string today (D4). |
| `AuthorizedExecution`, `ExecutionApprovalError` | `jobs.rs:170, :223` | Only `from_session` mints the proof. |
| `ExecutionStartError`, `ExecutionReattachError`, `ExecutionResume` | `jobs.rs:262, :289, :398` | Typed refusals (section 4). |
| `ExecutionSettlement`, `JobSettlement`, `JobRecord` | `jobs.rs:137, :150, :421` | Board and journal records. |
| Journal writers | `crates/session/src/components/jobs.rs:165` `insert_execution`; :204 `mark_execution_submitting` | `omp-session` depends on `omp-exec` (`crates/session/Cargo.toml`). |
| `JobOwner` | `crates/tool/src/lib.rs:2090` (`NamedProcess`, `AgentLoop`) | `JobMetadata` (:2164) has no construction outside a contract test (`crates/tool/tests/contracts.rs:2372`). Execution jobs are not in that roster. |

Dependency check, from the manifests: `omp-agent` depends on `omp-exec` (`crates/agent/Cargo.toml`). `omp-exec` depends on `omp-adw`, `omp-core`, `omp-journal`, `omp-proto` and `omp-sandbox`, and not on `omp-agent` or `omp-session` (`crates/exec/Cargo.toml`). `omp-tool` depends on neither (`crates/tool/Cargo.toml`). The homes above therefore create no cycle, and `omp_tool::JobOwner` cannot name an exec type (D4).

### 3. Lifecycle, as built

1. Approve. `RemoteBuildTool::run` asks the network route once per host (`ask`, `remote_build.rs:354`), then mints the proof for this call id (`authorize`, :401). Only a user or external approval counts (`approves`).
2. Submit. `start_execution` refuses a duplicate id and a spent ticket, journals `requested`, then journals the marker. No backend is contacted before the marker commits (jobs.rs:1024–1073). If only the marker fails to commit, `requested` stays indexed and the next `poll` settles it `NotSubmitted`; `start` never ran.
3. Start. `start_execution_run` calls `backend.start` exactly once (jobs.rs:1822). A failure or a cancel before a handle settles `SubmissionUnknown`. Nothing is retried and no handle is invented.
4. Accept. `supervise_execution` (jobs.rs:1923) forwards `ExecutionEvent::Accepted` to the board over a bounded channel. `poll` journals `Accepted` with the handle (jobs.rs:1140).
5. Settle. `Settled(Ok)` gives `Settled`. `Settled(Err(EffectsUnknown { handle }))` gives `EffectsUnknown`. A typed error with an accepted handle gives `Settled`; without a handle it gives `SubmissionUnknown`. An event stream that ends after acceptance gives `EffectsUnknown` (`supervise_execution`, jobs.rs:1923–2064). Cancellation calls `ExecutionRun::cancel` (jobs.rs:2016); the surrounding branch is UNVERIFIED.
6. Journal. Every transition is a session patch: `commit_settlement` (jobs.rs:2375) and `resume_txn` (:2104). The board index is disposable; `rebuild` (jobs.rs:1095) rebuilds it from the DOM.
7. Reattach. `reattach_execution` (jobs.rs:1669) checks the journal and the backend (section 4), calls `backend.reattach` with the remaining deadline, journals `jobs.resume`, then supervises with the stored handle. If the resume patch fails, the run is detached, not cancelled (doc of `reattach_execution`).
8. Restart. `rebuild` marks a live execution job orphaned (`restart_orphan`, jobs.rs:2174). The orphan step of `poll` (jobs.rs:1212) settles it from the journal (`orphaned_execution`, :2194). The job's status becomes `failed`; its execution state becomes `EffectsUnknown` when a handle was stored. `resumable` still accepts such a job, because only `completed` and `cancelled` are refused (jobs.rs:2068–2092).

Crash windows:

| # | Crash point | Journal after restart | Backend contacted again | Test |
|---|---|---|---|---|
| 1 | Before `requested` commits | No node | No | `execution_no_node_no_start_on_restart` (`tests/jobs.rs:2793`; reopen, poll, and `test_calls` (0, 0) asserted). |
| 2 | After `requested`, before the marker | `NotSubmitted` | No | `execution_t5_restart_distinguishes_submitting_from_never_submitted` (`tests/jobs.rs:1396`; name only). |
| 3 | After the marker, before `start` returns | `SubmissionUnknown`, no handle | No | `execution_t5_crash_after_the_marker_is_submission_unknown_without_retry` (`tests/jobs.rs:1929`; body read). It reopens, asserts `reattach_handle` is `None`, and asserts `test_calls` (`tests/jobs.rs:1761`), which fails on any start before its marker. |
| 4 | After the backend accepts, before `poll` journals `Accepted` | `SubmissionUnknown`, no handle | No | `execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start` (`tests/jobs.rs:2825`; `test_calls` (1, 0) asserted). This is the residual (D3). |
| 5 | After `Accepted` commits, before settlement | `EffectsUnknown` with the handle; resumable | No | `execution_t4_restart_after_acceptance_settles_effects_unknown_once` (`tests/jobs.rs:1341`; reopen read, assertions by name); `execution_produced_restart_after_acceptance_never_starts_again` (`tests/jobs.rs:2262`; body read: two reopen cycles, `test_calls` asserted). |
| 6 | After settlement commits | Terminal | No | `execution_t7_produced_results_and_failures_survive_reopen` (`tests/jobs.rs:2201`; name only). |

Window 4 in detail. Acceptance reaches the board over a `flume` channel of capacity one (jobs.rs:1024–1088). The journal learns of it only on the next `poll`. A kill in between loses the operation name. `ExecuteRequest` has no client-chosen operation name and no idempotency key (`crates/exec-reapi/proto/build/bazel/remote/execution/v2/remote_execution.proto:1584–1663`: fields 1, 3 and 6–12). The Execution service has `Execute` (:118) and `WaitExecution` (:136), and both need an operation name; no other RPC sits between them and the ActionCache service that starts at `GetActionResult` (:170). The ActionCache can return a finished result by action digest, but only when the action cache is in use, and that is a result read, not a run handle. So the job settles `SubmissionUnknown`. No second start happens. The accepted work may still run, and this record cannot reattach it. [INFERENCE] No request-identity lookup exists in the vendored service.

The 2026-10-31 rule says the journal MUST record `EffectsUnknown` when the watcher loses the terminal effect after acceptance. Window 4 is before the journal knows of acceptance, so that rule does not reach it. D3 records this, and this amendment does not reword the rule.

### 4. Typed refusals

Every refusal below happens before backend contact and before any journal write.

- Approval, in `RemoteBuildTool::run`: `Fault::NotApproved` when no decided approval exists for the call (`authorize`, `remote_build.rs:401`). `ExecutionApprovalError` (`jobs.rs:223`) has `UnknownTicket`, `NotApproved` and `NotCovered`.
- Submit, in `start_execution` (`jobs.rs:1024`): `ExecutionStartError::Duplicate`, `ApprovalSpent` (`jobs.rs:262`; test `execution_t1_only_an_approved_ticket_starts_one_run`, `tests/jobs.rs:1781`), `NoJobs` and `Session`.
- Reattach, in `reattach_execution` (`jobs.rs:1669`) and `resumable` (`jobs.rs:2068`), typed by `ExecutionReattachError` (`jobs.rs:289`):
  - `NotExecution`, `Watched` (the job is still live), `Finished` (settled, or accepted and `completed` or `cancelled`), `NotAccepted`, and `InvalidHandle` (from `resumable`).
  - `Changed` (the node id changed, or a task is live) and `BackendMismatch { expected }` (the handle names a different backend).
  - `Unsupported { backend }` for `ResumeSupport::Unsupported`, which `LocalBackend` and `SshBackend` report; `SnapshotOnly { backend }` for `ResumeSupport::Snapshot`, which no core backend reports.
  - `Backend(ExecutionError)`: the backend's own `reattach` failed.

Tests. `execution_t11_refusals_make_no_backend_call_and_no_write` (`tests/jobs.rs:2500`) has a table covering `Unsupported`, `SnapshotOnly` and a renamed backend (`BackendMismatch`), each checked against its typed variant (:2517–2532). Its body after :2531 was not read, so the no-call and no-write assertions are UNVERIFIED. `execution_attach_without_submission_marker_is_refused` (:2293) covers the marker rule. `Watched` is asserted at :2469.

Submit-time refusal for backends that do not resume by reattach is implemented (2026-12-23, local, attested `7d7ba21c8731`): `RemoteBuildTool::run` returns `Fault::NotResumable` for `Unsupported` and `Snapshot` after connect and before any key or job (`crates/driver/src/remote_build.rs`). The delegated backend, which declares `Unsupported`, is the accepted residual and still starts (G1-C4). The earlier premise that the producer composes only `ReapiBackend` is superseded; `ComposedBackend` is in `crates/driver/src/exec_composer.rs`. See D5.

### 5. Implementation sequence for Gaps 1–4

Most of Gaps 1–4 is in the tree. What remains is verification, two missing tests, one owner decision, and the live check that the 2026-10-31 gate requires.

- Step 0 (this PR, docs only). This amendment, plus in-place corrections to `STATUS.md:52` and :71 and `TASKS.md:178` and `TASKS.md:242–243`. No code. Check: the citation and name checker, and a diff that touches only `docs/`.
- Step 1 (verification, no code change; observed). The `omp-agent` suite ran on a BuildBuddy runner (`just remote remote-plain-test omp-agent`) on clean `origin/omp2` `03e79c0f69`: 375 tests run, 375 passed, 0 skipped, exit 0. Its log has 70 PASS lines matching `execution_` and 0 FAIL lines. The lead agent reported this from its run; the log was not re-read in this PR. It ran on mock backends only: no live kill-and-resume and no REAPI run. The driver test `only_remote_eligible_cargo_just_recipes_run` (`crates/driver/tests/remote_build.rs:970`) is in another crate and was not part of this run, and the before-and-after name list was not produced. The rule that tests run remotely is UNVERIFIED in this pass. This run does not settle D1 by itself.
- Step 2 (Gap 3, two tests, no production change). Add `execution_no_node_no_start_on_restart`: crash before `requested` commits, reopen, and assert no job and no start (window 1). Add `execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start`: accept, drop the board before `poll`, reopen, and assert `SubmissionUnknown`, `reattach_handle` `None`, and one start (window 4). Pass: both pass, and neither name exists today (checked: no matches).
- Step 3 (Gap 2, live check, owner-gated). With `sv_exec_agent_runs` on and one REAPI endpoint, run a `remote_build` call. Kill the process after the `Accepted` commit (window 5), run `omp jobs attach` for that job, and check one settlement, one backend start, and a recorded invocation id. No test does this today: the CLI path (`crates/app/src/jobs_cmd.rs:89–105`) is tested only for an unknown id (:259). This step needs D6.
- Step 4 (Gap 1, only if D2 is yes). ADW durable runs, with the changes in section 1. Not required for Gaps 1–4.
- Step 5 (Gap 4, typed results). Covered by `execution_t9_spilled_typed_result_resolves_after_reopen` (`tests/jobs.rs:1584`, output bound 128 bytes, body read) and `execution_t7_produced_results_and_failures_survive_reopen` (`tests/jobs.rs:2201`). The spill is `bounded_output` (jobs.rs:2319). No new test is needed unless D3 changes.
- Step 6 (documentation). Update the ADR 0040 Status section and STATUS.md in the same change as a Step 1 or Step 3 pass, as `docs/adr/README.md` requires. Do not change the record's status label until the owner accepts the gate.

### 6. Open questions, with recommended answers

- D1. Acceptance. Does the owner accept Gaps 1, 3 and 4? The observed `omp-agent` run (Step 1) passed on mock backends, including 70 `execution_` PASS lines, but the two Step 2 tests are not written yet. Recommended: accept Gaps 1, 3 and 4 once those two tests exist and pass. Accept Gap 2 only after Step 3, because no test resumes a live `ReapiBackend` through `omp jobs attach`.
- D2. ADW durability. Should ADW remote phases become durable runs? Recommended: not for this gate. Record them as non-durable in the Status section, keep the discard at `remote.rs:163`, and reopen the question when the owner asks. The change list is in section 1.
- D3. Window 4. Accept `SubmissionUnknown` as a known residual, or tighten it? Recommended: accept it. The protocol gives no client key for finding the operation again (section 3). Tightening can only shrink the window, by committing acceptance before forwarding any later event; it cannot close the window. The 2026-10-31 rule describes a journal that already knows of acceptance and does not cover window 4.
- D4. Owner type for execution jobs. Should the owner be a typed enum on the agent side, or a new `omp_tool::JobOwner::RemoteExecution` variant (ADR 0047, stage 2)? Recommended: a typed agent-side enum on the execution job. `ExecutionSubmission.owner` is a free string today (jobs.rs:251). Execution jobs never enter the `omp_tool` roster (`JobMetadata`, `crates/tool/src/lib.rs:2164`), and `omp_tool` cannot name exec types (section 2). Do not add the variant in Gaps 1–4. If it is added later, the exhaustive match at `crates/driver/src/headless/kernel.rs:1640–1643` must change with it.
- D5. Submit-time refusal. Is a refusal needed for backends that cannot resume? Recommended: not now. The agent producer composes only `ReapiBackend` (`remote_build.rs:126`). When a second backend is composed for agent runs, refuse in `start_execution` with a new `ExecutionStartError::NotResumable` when `capabilities().resume` is `Unsupported`.
- D6. Live-check prerequisites. Which answers unblock Step 3? Recommended: ADR 0040 open questions 2 (is uploading the omp2 source to BuildBuddy Cloud acceptable) and 3 (where the image is hosted, and who rebuilds it). Both are still open in the question list. Run Step 3 once, on one runner, and record the invocation id in `docs/audits/remote-verification-trial.md`.
- D7. ADR 0047 condition C2, quoted in section 7. At base `5b0cd838c9`, ADR 0047 reads `Status: proposed; requires owner review` (line 3) and has no C2. PR #589 is merged into `omp2` (`78ffacd034`). On `origin/omp2` `03e79c0f69`, ADR 0047 reads `Status: accepted by the owner 2026-11-11, with conditions C1–C4` (line 3) and has C2 at line 161. Recommended: the owner confirms that the accepted C2 wording is the one the stage-2 work depends on. The stricter reading in section 7 is a recommendation, not C2's text.
- D8. ADR 0047 caller sentence. On `origin/omp2` `03e79c0f69`, ADR 0047 Decision 1 (line 38) still says the record "does not specify the producer caller", then names ADR 0040 Gap 1 as the C2 prerequisite and says the producer exists in code but is off by default and unaccepted. Recommended: the owner amends that sentence in 0047's own change to point to section 1. This PR does not edit 0047.
- D9. Two `JobKind` enums. `omp_tool::JobKind` (`crates/tool/src/lib.rs:2121`: `Shell`, `Task`, `Eval`) and `omp_agent::jobs::JobKind` (jobs.rs:50: `Tool`, `Subagent`, `Process`, `Execution`) both exist, and ADR 0010 requires one job primitive. Recommended: no change in this gate. The job board is the primitive, and the tool enum describes tool-layer metadata. UNVERIFIED: the call graph of `omp_tool::JobKind` was not traced. Trace it before ADR 0010's status is revised.

### 7. ADR 0047 and condition C2

Quoted from `docs/adr/0047-agent-build-execution-model.md` on `origin/omp2` `03e79c0f69`, line 161. PR #589 is merged there (`78ffacd034`):

> - **C2.** ADR 0040 Gap 1 (the `JobKind::Execution` producer) is a named prerequisite of the `JobOwner::RemoteExecution` stage-2 work.

Line 38 of the same file states the same condition in prose.

Read literally, C2 makes Gap 1 a prerequisite of the stage-2 `RemoteExecution` work. It names no other gap and no acceptance. Gap 1's producer exists in code (section 0). Whether Gap 1 counts as closed for C2 is the owner's reading (D7).

My recommendation, stricter than C2 and not part of its text: start `RemoteExecution` work only after the owner accepts Gaps 1–4 (D1) and decides the owner type (D4). This PR starts none of that work.


## Amendment (2026-11-25): the credential may also be placed by the host as a request header

Status: proposed for acceptance by the owner's merge of this change. It is slice S-amend of [ADR 0075](0075-extension-credential-host-placement.md), which the owner accepted on 2026-11-25; the owner decided there (O3) that this amendment lands before any other slice.

**Why.** Part F's first credential rule names one place the credential may go, gRPC metadata at the backend boundary. The BuildBuddy REST API is reached by an extension over HTTP, and the only way today is the key in the extension's arguments or environment (PR #720, rejected on review). ADR 0075 lets the host attach the key to that request without the extension ever holding it. That is a second place the credential reaches, and this ADR's rule must name it or forbid it. Until it is named, REST enablement is refused.

**Change.** The first bullet of "Credential rules" in Part F (`:803`) is replaced by:

> The credential reaches only two places. (a) gRPC metadata at the backend boundary, wrapped in `SecretString`. (b) A request header attached by the host's HTTP egress on behalf of an extension that holds a host-held grant for that provider and host ([ADR 0075](0075-extension-credential-host-placement.md)). No other component receives the plaintext, and an extension never receives it, whether in arguments, environment or return values. The remaining bullets (never in argv, action env, logs, telemetry or committed config; tracing redacts the header) apply to both paths. Any other hop is refused until this section names it.

The other three bullets of the rule are unchanged. The first bullet keeps its original wording above, with a pointer here.

**Scope.** This amendment names path (b) as permitted in principle. It enables nothing by itself: no extension may receive a placed credential until ADR 0075 slices S2 (grant record and enforcement) and S4 (placement in `HttpEgressHost`) land, and the BuildBuddy REST enablement (S5) waits for this amendment's acceptance. The `credential` keyword on `omp.env.http_post` is documented in `docs/py/11-env.md` with slice S3, when the keyword exists, not here.

**Not changed.** Using `bb login` stays discouraged. The credential never crosses a remote Environment's wire (ADR 0075 D8). Project-scoped extensions never hold a grant (ADR 0075 D13).

## Amendment (2026-12-16): status sentences superseded by the 2026-12-07 acceptance

- The header records the owner's acceptance of 2026-12-07, without the measured remote-build relief tests. The two sentences in "Status in omp" that say the record "stays `proposed`" (the 2026-11-04 and 2026-12-02 re-reads) describe the state before that date. The header and "Owner answers (2026-12-07)" in the same section supersede them.
- The status label stays **Partially implemented**, checked against `origin/omp2` `8460d432b4`. The producer and `reattach_execution` exist and are off by default. No live kill-and-resume run is recorded (ADR 0047 acceptance table, C2 row).
- Not decided here: whether the 2026-12-07 acceptance covers Gaps 1 to 4 (open owner question D1), and whether it waives the live check of the 2026-11-04 production gate. Both stay with the owner.

## Amendment (2026-12-16): owner acceptance of Gaps 1, 3 and 4 (D1)

The owner answers D1 on 2026-12-16. Gap 1 is accepted with the conditions G1-C1 to G1-C4 below, and D5 is re-decided as recommended. Gap 4 is accepted. Gap 3 is not marked accepted: the owner chose condition 2, and the window 4 residual awaits owner confirmation (below). The heading follows the D1 question; this entry does not accept Gap 3. Gap 2 (live reattach, Step 3) stays open until the ADR 0085 O8 live run (live kill-and-resume) passes. The status label stays **Partially implemented**. Facts were checked at `origin/omp2` `a9aaacbcba`; line numbers refer to that commit.

Evidence. `just remote remote-plain-test omp-agent` on a clean checkout of `a9aaacbcba` (BuildBuddy invocation `05e87e89-14dc-4a36-acb5-96cb8407656b`, no patch applied): 404 tests run, 404 passed, 0 skipped, exit 0. The run includes `execution_no_node_no_start_on_restart`, `execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start`, `execution_t4_restart_after_acceptance_settles_effects_unknown_once`, `execution_produced_restart_after_acceptance_never_starts_again`, `execution_t7_produced_results_and_failures_survive_reopen` and `execution_t9_spilled_typed_result_resolves_after_reopen`. Mock backends only; no REAPI run.

**Gap 1, accepted with conditions.**
- G1-C1. The producer is `RemoteBuildTool::run`. It is the only product caller of `JobBoard::start_execution` (`crates/driver/src/remote_build.rs:273`). `start_execution` journals the request (`crates/agent/src/jobs.rs:1067`), then the marker (:1073), then spawns the run (:1083). Any new producer needs a new owner decision.
- G1-C2. Remote runs stay off by default. The tool is composed only when `sv_exec_agent_runs` is set (`remote_build.rs:47–48`; `crates/driver/src/headless/kernel.rs:2850–2852`, :3392–3393). Each run is refused before capture or approval while `sv_exec_accepted` (ADR 0047 C1, `crates/driver/src/exec_composer.rs:99`) is false (`remote_build.rs:213`).
- G1-C3. ADW remote runs stay non-durable (D2 answered: no). `run_remote` (`crates/driver/src/adw/remote.rs:122`) drops the accepted handle (:165) and uses no job board. ADW opens sessions only for delegated prompts and verification journals (`crates/driver/src/adw/production.rs:315`, :686). This supersedes the claim in section 0.1 that ADW names no `Session`.
- G1-C4. The premise of D5 is superseded. The agent tool composes `ComposedBackend` (`remote_build.rs:131`), whose `Delegated` variant reports `ResumeSupport::Unsupported` (`crates/driver/src/delegated_backend.rs:173`) and never emits `Accepted`. D5 is re-decided as recommended (owner, 2026-12-16): a delegated run interrupted after start settles `SubmissionUnknown` with no handle, and `omp jobs attach` refuses it (`NotAccepted`, `jobs.rs:2074`). This is a recorded residual. No second start happens; the remote work is not recoverable. A typed refusal at submit time is required when a second backend without resume support is composed for agent runs. It is a follow-up slice in `TASKS.md`. **Implemented 2026-12-23 (local):** `RemoteBuildTool::run` refuses a backend that does not resume by reattach (`Unsupported` or `Snapshot`, as `omp jobs attach` refuses both) with `Fault::NotResumable`, exempting the accepted delegated residual; see the TASKS row. D5's text named only `Unsupported`; `Snapshot` is covered because no snapshot reader exists, so such a run could never be recovered. The code references in this paragraph are stale: `ComposedBackend` now lives in `crates/driver/src/exec_composer.rs`.

**Gap 3, not accepted.**
- G3-C1. The Step 2 tests exist (`crates/agent/tests/jobs.rs:2793`, :2825; added `1d13504b56`, window 1 strengthened in `72dae41ea5`) and pass (evidence above). Section 5 Step 2's "neither name exists today" describes base `5b0cd838c9` only.
- Window 4 residual (D3): awaiting owner confirmation. Window 4 settles `SubmissionUnknown` with no handle and no second start. This amendment does not accept it as a residual.
- Owner chose condition 2 (2026-12-16): the window 1 test limit is recorded. The window 1 test proves only that an empty journal yields no job, no journal write and no start. The order within the process (marker before start) rests on `start_execution` (G1-C1) and on the `unmarked_starts` check in `test_calls`, asserted by every producer test.
- G3-C4. `EffectsUnknown` on restart applies only to backends that emit `Accepted` with a handle (REAPI). For the delegated backend, every crash after start falls in windows 3–4.

**Gap 4, accepted.** `execution_t7_produced_results_and_failures_survive_reopen` (`tests/jobs.rs:2201`) round-trips a typed result through the producer. `execution_t9_spilled_typed_result_resolves_after_reopen` (:1584, bound 128 bytes, :1613) covers the spill through the board's attach seam, not the producer. Both settle through `commit_settlement` (`jobs.rs:2381`) and `bounded_output` (:2325) [INFERENCE from source; not shown by a producer-driven spill test].

Still open: Gap 2 and Step 3 (D6; until the ADR 0085 O8 live run passes), Gap 3 (window 4 residual awaiting owner confirmation), D4 (owner type), D7 (ADR 0047 C2 reading). Per D1's recommendation, the `JobOwner::RemoteExecution` stage-2 work waits for D4.

## Amendment (2026-12-16): window-4 recovery — owner ruling, design as built, council decision and evidence

The owner rejected accepting the window 4 residual, and window 4 now recovers. A job whose submission outcome is unknown, after a crash between the submission marker and the accepted handle, can be looked up again and re-attached without a second `Execute`. This supersedes D3's recommendation, the D5 residual for the REAPI path, and the earlier statement that the window 4 residual awaits owner confirmation. The delegated backend still reports `ResumeSupport::Unsupported` (G1-C4) and is not covered. The status label stays **Partially implemented**: no live kill-and-resume has run (Gap 2, below).

**Owner ruling (2026-12-16).** `SubmissionUnknown` with no handle is not accepted as the window 4 outcome. Recovery must not submit a second execution.

### Design as built

1. **Recovery key.** `RecoveryKey` (`crates/exec/src/recovery.rs`, schema `V1`) binds the backend, the execution id sent as the invocation id on `Execute`, the full action digest (hash and size), the instance and the cache policy in force at submission. It holds no credential and is a separate journal property from `ReattachHandle`: a key is never a handle. `start_execution` journals it on the `requested` node, before the submission marker and before `Execute` (`crates/agent/src/jobs.rs:1107`); if key persistence fails, nothing is started. The REAPI backend checks the digest it issued the key for against the action it submits (`check_issued`, `crates/exec-reapi/src/execute.rs:571`). A journal without a key means no lookup and never permission to resubmit. An unknown schema, an unknown field or a missing field fails closed.
2. **Recovery never calls `Execute`.** `ExecutionBackend::recover` defaults to unavailable. The REAPI implementation (`recover_request`, `execute.rs:536`) checks backend and instance, asks an injected `OperationLookup` for candidates, selects exactly one operation (`lookup::select_operation`), and opens `WaitExecution` on it. It never reads the action cache and uploads nothing. Zero candidates, several candidates, an unsupported lookup, a lookup error or a failed watch leave the job `SubmissionUnknown` and attachable for a later retry. Only a validated operation is journaled as accepted (`recover_txn`, `jobs.rs:2418`), and a failed attach detaches without cancelling.
3. **Vendor-neutral lookup.** Core names no vendor. `DeviceOperationLookup` (`crates/driver/src/exec_composer/recovery.rs`) calls only `exec_<family>/lookup` through `InvokeDevice`, with no approval route bound, so a leaf the host pins to a prompt (`start`) is refused rather than asked. The BuildBuddy leaf is in the extension (`extensions/buildbuddy`): `POST /rpc/BuildBuddyService/GetExecution` by invocation id and digest hash, returning every matching execution. No `omp-exec-buildbuddy` crate was created. The earlier provisional answer that placed the adapter in a core crate is withdrawn, as the 2026-11-05 amendment requires.
4. **Narrowed resume composition (A′).** `ResumeConnection::open_recovery` composes the admitted delegate extension for the lookup only, and only when the operator has set the recovery operation (below), the workspace is trusted and a placement is given. The extension comes from the operator's user layer only. It is selected by grant coverage: exactly one user-layer extension that declares one `exec_<family>` delegate and holds a credential grant covering the operation. Zero or several leave recovery unavailable. Its credential grants are intersected to that one operation (`CredentialGrants::narrowed_to`, `crates/ext/src/credential_grant.rs`), so the credential can be placed on that request and on no other, and the narrowing leaves another session's full grants untouched.
5. **Nothing on this path can start work.** `recover` never calls `Execute`. The lookup leaf cannot reach the Run API, `exec_<family>/start` is refused for lack of an approval route, and egress refuses the Run API for lack of a grant.

### Operator setting

`sv_exec_recovery_operation` (`crates/driver/src/exec_composer/recovery.rs:63`) is a string written `METHOD /path`, for example `POST /rpc/BuildBuddyService/GetExecution`. It is operator-only: a repository's `.omp` overlay cannot set it. Empty composes no extension, and `recover` reports `Unavailable` (the job stays `SubmissionUnknown` and attachable). A malformed value is refused, not ignored.

### Council decision

EGM, 2026-12-16, under the owner's delegation (notes: `/tmp/round3/w4-step3-egm.md`; not a repository file). Four options were weighed: A, a new leaf allow-list in envd set at attach time; B, waiting for the ADR 0076 scoped grant; C, a read-only `GetExecution` client in core; D, leaving production lookup `Unavailable`. The decision is none of them as written: use A′, a narrowed resume composition in the driver with no envd or wire change, and keep D as the behavior when the setting is empty. A duplicates the method and path rules ADR 0075 already enforces on credentialed requests and would create an authority parallel to ADR 0076. B is blocked on unbuilt ADR 0076 work. C contradicts the 2026-11-05 amendment and duplicates `9e2db88e55`. D cannot stand, because the owner refused the residual. A′ composes the extension, not `DelegatedBackend`, so ADR 0081's decision stands.

### Review record

Pass 1 (coordinator self-review) and pass 2 (written independent-check fallback; two fresh-context reviewer attempts failed without a diagnostic, so no independent verdict is claimed) preceded the implementation. Their outcomes:

- The digest is computed once, before journaling, and checked at submission. A changed input fails instead of submitting an action the key does not name.
- A cache result is keyed by action, not invocation, and proves nothing about this attempt. **The cache-read branch of the draft was not built.** Recovery uses the vendor lookup under either cache policy. A job whose only evidence is a cached result stays `SubmissionUnknown`.
- BuildBuddy wire, at pinned commit `e9231ee84c2d`: `ExecutionLookup` carries invocation id (tag 1) and digest hash (tag 2), `GetExecutionRequest.execution_lookup` is tag 2, the response is a repeated execution list, and `Execution.execution_id` is tag 14. Zero or several distinct operations stay unknown; the lookup is never resolved by picking one.
- The key is recorded before the marker. A crash between those two records is `NotSubmitted` and not attachable.

### Evidence

All runs are BuildBuddy remote runs (`just remote-test-pkg <pkg>`, `just remote …`). No cargo ran locally.

| Gate | Result | Invocation |
|---|---|---|
| `remote-p9-linux-gates`, before the fixture fix | `p9_recovery_lookup` 1 of 9 (30 run, 17 passed, 13 failed, 1 skipped) | [94e11d40](https://app.buildbuddy.io/invocation/94e11d40-aacc-45d3-b03a-95b783be350f) |
| `remote-p9-linux-gates`, `8debd898df` | `p9_recovery_lookup` 9 of 9; 5 other tests fail | [0ea3e99f](https://app.buildbuddy.io/invocation/0ea3e99f-69ab-46cb-994a-fd988f498963) |
| the same 5 other tests at the merge base | the same 5 fail | [ad2ebd9c](https://app.buildbuddy.io/invocation/ad2ebd9c-4b41-43f5-bb56-e0642b3a8428) |
| `omp-exec` at the final head | 44 of 44 | [d472fef7](https://app.buildbuddy.io/invocation/d472fef7-85e9-4fd0-80df-db11df246ef1) |
| `omp-session` | 119 of 119, 1 skipped | [22197357](https://app.buildbuddy.io/invocation/22197357-6ec1-4f49-8b51-3cc9e94c3375) |
| `omp-agent` | 423 of 423 | [30b848f2](https://app.buildbuddy.io/invocation/30b848f2-6e81-47b9-aafe-39ad38d7e754) |
| `omp-exec-reapi` | 82 of 82, 5 skipped | [36c9f468](https://app.buildbuddy.io/invocation/36c9f468-30ad-441c-a7ff-bd13942d5c2b) |
| `omp-ext` | 197 of 197 | [fbf4ad6d](https://app.buildbuddy.io/invocation/fbf4ad6d-3f69-40d1-a53a-3099b204102c) |
| `omp-envd` | 1658 of 1658, 2 skipped | [6c5fc5b2](https://app.buildbuddy.io/invocation/6c5fc5b2-bb78-4636-88b9-8b44c7f507c7) |
| `omp-driver` | 1068 of 1068, 1 skipped | [09a03685](https://app.buildbuddy.io/invocation/09a03685-84a0-4893-b377-7974cac21dc5) |
| `omp-app` | 572 of 572 | [57803679](https://app.buildbuddy.io/invocation/57803679-37e8-4767-b60d-d2c9e8348934) |
| `fmt-check-rust` | exit 0 | [f4f680a5](https://app.buildbuddy.io/invocation/f4f680a5-279f-45c8-b323-4ad9a8d8a908) |
| `clippy` | exit 0 (the recipe does not deny warnings; the log holds many pre-existing warnings, not compared with the base) | [a381b766](https://app.buildbuddy.io/invocation/a381b766-37be-45cb-b9bc-e8189cc142cb) |

The final-head runs used the code tree of `8debd898df`, rebased onto `origin/omp2` `cb1454a1e4` (already an ancestor, so the rebase changed nothing). The commit that records this amendment changes only `docs/adr/`. `pytest extensions/buildbuddy/tests`: 66 passed (local, no cargo). Earlier runs on earlier heads: `omp-driver` 1066 of 1066 ([d5820c30](https://app.buildbuddy.io/invocation/d5820c30-cf15-4a39-b903-5af2a80f1d6b)), `omp-envd` 1658 of 1658 ([48c4f702](https://app.buildbuddy.io/invocation/48c4f702-7400-43fb-ac3a-6d834828bda8)), `omp-ext` 197 of 197 ([ccf67af8](https://app.buildbuddy.io/invocation/ccf67af8-dc7e-4d05-9a88-e82a460e1218)), `omp-exec-reapi` 82 of 82 ([b151375b](https://app.buildbuddy.io/invocation/b151375b-451c-4f33-a1e9-ce11ce8c3d11)), `omp-agent` 423 of 423 ([8461ab5b](https://app.buildbuddy.io/invocation/8461ab5b-85b9-4892-851d-3c995e14c136)). The five other `remote-p9-linux-gates` failures are not caused by this work (they fail at the merge base), and no fix for them is in scope here.

### Proven by tests, and what is not proven live

Proven by tests, against fake servers and mock backends only:

- `crates/agent/tests/jobs.rs`: a crash with a journaled key and no handle restarts as `SubmissionUnknown`; recovery starts nothing; an unavailable or failing lookup leaves the job attachable; the key is journaled before the marker and before `Execute`.
- `crates/exec-reapi` and `crates/exec`: one match is selected; none or several are refused; `recover` makes no `Execute` call; an unknown or malformed key fails closed.
- `crates/e2e/tests/p9_recovery_lookup.rs`, 9 tests, with the real Python lookup leaf over TLS against a fake BuildBuddy and a fake REAPI server: one matching execution is found without executing; no match, two matches and a server error leave the job attachable; an empty setting composes nothing; an untrusted workspace composes nothing; a recovery composition refuses `start` and admits only the lookup; an operator-allowed `start` runs but egress refuses the Run API; narrowing leaves a full-grant session untouched.

Not proven live: that a real BuildBuddy accepts the `GetExecution` request with the key placed as the host places it, that it accepts the execution id (a ULID) as the invocation id, that the lookup retains an execution long enough, and that a real killed `omp` resumes through `omp jobs attach`. The live kill-and-resume run (live test 7) is owner-gated and needs a spend cap; it has not run.

### Residual risks

- **Server-side duplicate execution** is outside the client's no-resubmission guarantee. A recovered job re-attaches to an operation the server already holds; nothing prevents the server from having run the action twice for other reasons.
- **Attribution** rests on server-side filtering by invocation id and digest. A candidate list is weighed for ambiguity, and several distinct operations leave the job unknown, but the client cannot prove which execution belongs to this attempt beyond what the API returns.
- **Unverified wire facts:** the placement of the credential on the `/rpc/` route, ULID acceptance as an invocation id and the lookup's retention window. A failure here leaves the job `SubmissionUnknown`, never started a second time.
- **Run API authentication is assumed.** The Run API is refused at egress for lack of a grant, and the key is the operator's; It is not verified that BuildBuddy's Run API refuses a request without the key.
- **Cache-served results** are not recovered (see the review record).
- **Live test 7** is owner-gated with a spend cap and has not run.
- **Five other `remote-p9-linux-gates` tests fail**, and also fail at the merge base.

### Gap 3 status

Gap 3 is accepted on this amendment's evidence, with the limits above. The window 4 outcome is no longer a residual on the REAPI path: the job recovers when the operator has set the operation and the lookup finds exactly one execution, and otherwise stays `SubmissionUnknown` and attachable, with no second start. What the tests prove and what is not proven live are stated above. Acceptance of Gap 3 does not accept Gap 2: live reattach and the live kill-and-resume check stay open until the ADR 0085 O8 live run passes.

## Amendment (2026-12-23): Gap 2 and Step 3 marked done after the ADR 0085 O8 live run

The ADR 0085 O8 live kill-and-resume run passed on 2026-12-23: job `01MAGGQ1KEE147PSWHKFFS7BG6`, test `crates/e2e/tests/p9_kill_resume_live.rs` at `c3eb880eac`, attestation `e69de1cdb0a2`. Gap 2 and Step 3 were marked DONE on 2026-12-23 on the owner's instruction. This answers D6, the owner gate on Step 3.

What the run shows. With `sv_exec_agent_runs` and `sv_exec_accepted` set in a scratch config and one REAPI endpoint (BuildBuddy, `grpcs://app.buildbuddy.io`), a real `omp chat` ran one `remote_build` call. The journal recorded `execution_state` `accepted` with a `reattach_handle`. The process group was SIGKILLed after that commit (window 5). `omp jobs attach <id>` then exited 0 and named the same job id. An earlier run (job `01MAGGF30MHE6AZVDHYMM742SD`) did the same.

What the run does not show, against the wording of Step 3:
- One backend start. The test does not count backend starts. It relies on the journal holding the handle, so attach resumes and does not submit again.
- A recorded invocation id. The recorded handle is the REAPI operation name. The test calls REAPI directly, so no BuildBuddy invocation id or URL exists for these runs.
- Window 4. The kill came after acceptance. A kill before acceptance, which takes `recover_unaccepted`, was not run live.
- A kill while a single inference call is in flight. The job board is polled only between calls, so an acceptance that arrives during one is journaled at the next poll. `omp jobs attach` on a journal with no accepted handle was not run. See ADR 0085 O8.

The owner's instruction stands on this evidence. D4 (owner type) and D7 (ADR 0047 C2 reading) stay open, and the `JobOwner::RemoteExecution` stage-2 work still waits for D4. The status of this ADR stays Partially implemented.

## Amendment (2026-12-23): D4 decided, agent-side owner type

The owner decided D4 on 2026-12-23, in chat, by choosing the recommendation: the owner of an execution job is a typed enum on the agent side. `omp_tool::JobOwner::RemoteExecution` is not added. This supersedes the 2026-12-23 sentence above that D4 stays open, and the 2026-12-16 sentence that the `JobOwner::RemoteExecution` stage-2 work waits for D4: that work is not started, and the owner type it waited on is now settled.

What this fixes. `ExecutionSubmission.owner` is a free string today (`crates/agent/src/jobs.rs:251`). The decision is to replace it with a typed agent-side enum on the execution job. Execution jobs stay out of the `omp_tool` roster (`JobMetadata`, `crates/tool/src/lib.rs:2164`), and `omp_tool` still does not name exec types. If a `JobOwner` variant is added later, the exhaustive match at `crates/driver/src/headless/kernel.rs:1640–1643` must change with it.

Implemented 2026-12-23. `ExecutionOwner` (`crates/agent/src/jobs.rs`) has one variant, `Session(Str)`, for the session principal name. `ExecutionSubmission.owner` and `RemoteBuildTool` take it, and the kernel passes `ExecutionOwner::Session(name)`. The journal still stores the same name string, so no journal format changes. New variants are added to the enum, not as `JobOwner` variants.

Mismatch with ADR 0047. ADR 0047 (accepted 2026-11-11) lists a `JobOwner::RemoteExecution` variant in stage 2 (line 96) and states C2 (line 171) as a prerequisite of that work. This decision does not add the variant, so that text no longer matches the plan. ADR 0047 is not amended here; the owner has not asked for it.

D7 (ADR 0047 C2 reading) stays open.

## Amendment (2026-12-23): Gap 3 accepted (D1)
The owner said on 2026-12-23, in chat, to accept the recommendations for Gap 3 (relayed by the agent, not quoted). D1 recommended accepting Gap 3 once the two Step 2 tests exist and pass. They do: `execution_no_node_no_start_on_restart` and `execution_t13_crash_between_acceptance_and_commit_is_submission_unknown_without_start` (`crates/agent/tests/jobs.rs`) pass under `cargo nextest run -p omp-agent --test jobs --locked` on 2026-12-23 (57 of 57).

What is recorded.
- Gap 3 is accepted. The window 1 test limit stays recorded (owner condition 2, 2026-12-16): the window 1 test proves only that an empty journal yields no job, no journal write and no start.
- D3's recommendation, to accept window 4 as a residual, is not re-adopted. The owner's 2026-12-16 ruling rejected that residual, and window 4 recovers on the REAPI path (amendment 2026-12-16, "window-4 recovery"). That recovery has an in-process proof (`crates/e2e/tests/p9_recovery_lookup.rs`, 9 of 9 under nextest on 2026-12-23) and no live proof.
- The delegated backend still settles `SubmissionUnknown` after a crash and cannot be re-attached (`ResumeSupport::Unsupported`, G1-C4). That stays a recorded residual under D5.

This supersedes the 2026-12-16 sentences that say Gap 3 is not accepted and that the window 4 residual awaits owner confirmation.

Correction. The "D4 decided" amendment of 2026-12-23 says ADR 0047 is not amended here and the owner has not asked for it. The owner then asked, and ADR 0047 was amended in `8324ab167b`.

Still open: D7 (ADR 0047 C2 reading). The status label stays **Partially implemented**.

## References

- ADRs 0001, 0003, 0006, 0007, 0009, 0010, 0011, 0028, 0033, 0035, 0039.
- Code:
  - `crates/envd/src/workspace/operations.rs`
  - `crates/envd/src/exec.rs`
  - `crates/driver/src/adw/production.rs`
  - `crates/driver/src/cleanse/checkers.rs`
  - `crates/adw/src/profile.rs`
  - `crates/driver/src/adw/{mod.rs,definition.rs}`
  - `crates/vcs/src/lib.rs`
  - `crates/walker/src/lib.rs`
  - `crates/secrets/src/builtins.rs`
  - `crates/con/src/spec.rs`
  - `crates/journal/src/blob.rs`
  - `crates/core/src/hash32.rs`
  - `crates/py/scripts/fetch-python.sh`
  - `crates/py/build.rs`
  - `.cargo/config.toml`
  - `justfile`
  - `.github/workflows/ci.yml`
- Audits and notes:
  - `docs/audits/cranelift-panic-cleanup.md`
  - `docs/audits/cranelift-panic-cleanup-mac-followup.md`
  - `docs/audits/sccache-mac-measurement.md`
  - `docs/parked/2026-10-06-p14-p16-architecture-notes.md`
  - `docs/parked/2026-10-06-project-input-trust-audit.md`
  - `docs/parked/2026-10-06-handoff-pending-work.md`
- External:
  - the pinned sources in Context;
  - `https://www.buildbuddy.io/docs/remote-bazel/`
  - `https://www.buildbuddy.io/docs/rbe-platforms/`
  - `https://www.buildbuddy.io/docs/guide-auth/`
  - `https://www.buildbuddy.io/docs/remote-runner-introduction/` (snapshot cost and save policy)
  - `https://www.buildbuddy.io/pricing` (fetched 2026-10-08)
  - BB `enterprise/server/hostedrunner/hostedrunner.go` and
    `enterprise/server/cmd/ci_runner/main.go` (runner credentials)
  - `https://buck2.build/docs/users/remote_execution` (Buck2 against BuildBuddy)
  - `https://github.com/bazelbuild/remote-apis` (client and server lists)
