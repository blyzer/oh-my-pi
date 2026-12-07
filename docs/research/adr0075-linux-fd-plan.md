# ADR 0075: a descriptor plan for the extension DATA socket on Linux

Scope: make a user or project extension host start on Linux by giving it its Environment DATA connections as inherited descriptors, with no Unix-socket path grant. Research only; no production code changes. Reads `omp-envd` (spawn and the DATA listener), `omp-sandbox` (Bubblewrap, seccomp) and `omp-env` (the extension client). `omp-py`, `omp-driver` and the e2e gates are touch points.
omp2 pin: `omp2@a8a081e99c` (`origin/omp2`, read in a worktree on `docs/adr0075-linux-fd-plan`). ADR 0075 cites older pins (`4f625fabe4`, `31ceada225`); lines that moved are named below.
Upstream pin: none.
Nothing was compiled or run, and no Linux host was used. Every claim about Linux runtime behaviour is marked **UNVERIFIED**.

## 1. Study

ADR 0075 "Status in omp" records the Linux limit: no user-layer extension host starts there, because the exact Unix-socket grant cannot be enforced. This is the chain, read from code:

1. `spawn` builds the `sandboxed` tier spec with `allow_write(&env_socket)` and `allow_unix_socket(&env_socket)`, `NetworkMode::Disabled` and `DegradationPolicy::Reject`, then compiles it with `Runner::native_command()` (`crates/envd/src/exthost/spawn.rs:553-577`). On Linux that runner is Bubblewrap, with no Landlock fallback (`crates/sandbox/src/runner.rs:190-202`, `:1136-1142`).
2. Bubblewrap `compile` returns `EnforcementUnavailable { authority: "Unix-domain socket path grants" }` for any `unix_sockets` entry (`crates/sandbox/src/backends/bubblewrap.rs:32-37`). Landlock does the same (`landlock.rs:65-70`). So `spawn` fails at `runner.compile` before any process exists. That is the whole Linux limit. It is not a D12 denial.
3. Inherited descriptors already work in this design. CONTROL is a socketpair end `dup2`ed to fd 3 in `pre_exec` (`spawn.rs:545-546`, `:625-655`); Bubblewrap passes inherited descriptors through and has no `--preserve-fds` flag (`bubblewrap.rs:95-97`); the Python side reads and writes it with `os.read`/`os.write` (`crates/py/python/omp/_host.py:168-173`).
4. DATA is not one connection. It is dialed by path, once per invocation. `_install_invocation_backend` calls `_open_environment_scope(socket, ...)` through `asyncio.to_thread` (`crates/py/python/omp/env.py:679-716`, socket read at `:690`). That reaches `ExtensionEnvClient::connect_uds` (`crates/py/src/bindings.rs:4100-4146`, `crates/env/src/client.rs:2876-2893`) and `dial_extension_uds`, which is `UnixStream::connect(path)` (`client.rs:5097-5111`). After a transport loss the client redials under `ReconnectPolicy::DEFAULT`: five attempts, 250 ms base, 5 s cap, the owner decision of 2026-12-02 (`crates/env/src/reconnect.rs:57-107`).
5. The server side is one private listener per extension binding, bound with mode 0600 before the host spawns (`crates/envd/src/server/identity.rs:211-233`, called at `crates/envd/src/lib.rs:1780-1799`). Its accept loop applies the binding policy (key, grants, credential grants; `identity.rs:242-245`) to every accepted stream (`crates/envd/src/server/session.rs:1799-1809`) and gives the first frame a 10 s deadline (`server/mod.rs:263`, used at `session.rs:1865`).
6. With no unix grants and `NetworkMode::Disabled`, the seccomp mode is `DisabledStrict` (`landlock.rs:361-369`, `:403-433`), compiled by `landlock::prepare` (`:146-162`), which Bubblewrap's own `prepare` calls whenever its seccomp placeholder is present (`runner.rs:410-416`). `socket` and `socketpair` are allowed for `AF_UNIX` only. `connect`, `accept`, `accept4`, `bind`, `listen`, `getpeername`, `getsockname`, `shutdown`, `sendto`, `sendmmsg`, `recvmmsg`, `getsockopt` and `setsockopt` return `EPERM` (`:491-497`). `read`, `write`, `sendmsg`, `recvmsg` and `recvfrom` are not listed.

Two consequences decide the design.

- **One pre-connected descriptor is not enough.** The client needs a new connection per invocation and after every loss, and the server starts its 10 s handshake clock at accept. A connection made at spawn would expire before the first invocation, and a lost one could never be redialed. The child needs a way to ask for a fresh connection.
- **The child can only ask with syscalls `DisabledStrict` leaves open.** It cannot `connect`, `bind` or `sendto`. It can `write`/`read` and `sendmsg`/`recvmsg` on a descriptor it already holds, which is enough to receive a descriptor by `SCM_RIGHTS`.

## 2. Inventory

| Area | Location | Role in the plan |
| --- | --- | --- |
| Spawn and sandbox spec | `crates/envd/src/exthost/spawn.rs:84-111` (`SpawnSpec`, `env_socket` at `:93`), `:114-136` (`SpawnedHost`, `RunningHost`), `:543-688` (`spawn`) | Builds the spec (`:553-577`), env (`:588-611`), `pre_exec` with the fd 3 `dup2` (`:625-655`). Restart re-enters `spawn` from `restart_spec` (`:260`). |
| Spawn call site | `crates/envd/src/worker.rs:1877-1925` | Requires `data_socket`, passes it as `env_socket`. The worker has no `EnvServer` handle. |
| Host entry | `spawn.rs:746-775` | Checks fd 3 then enters Python (`omp._host.bootstrap`). |
| Spawn tests | `spawn.rs:797-834` | Holds `unknown_trust_tier_never_falls_back_to_raw_spawn`, the no-raw-fallback rule. |
| DATA listener | `identity.rs:103-245` (`ExtensionDataBinding`, `prepare_endpoint`, `policy`), `session.rs:1640-1857` (`serve_extension_uds`, `serve_uds_with_policy`), `lib.rs:1762-1800`, `:1847-1863` | Unchanged. Stays the only server entry for DATA. The `prepare_endpoint` doc comment (`identity.rs:211-215`) mentions "the inode granted to Linux sandboxes" and goes stale. |
| Sandbox backends | `crates/sandbox/src/backends/bubblewrap.rs:26-37`, `:63-65`, `:95-97`, `:134-141`, `:199-216`, `:250-256`; `landlock.rs:59-70`, `:146-162`, `:349-503` | Fail-closed on unix grants; fd pass-through note; seccomp modes and deny list. None of this changes. |
| Backend choice | `crates/sandbox/src/runner.rs:190-202`, `:1136-1142` | `native_command` is Seatbelt on macOS, Bubblewrap on Linux, never Landlock. |
| Sandbox tests | `crates/sandbox/tests/bubblewrap.rs:457-474` (fail-closed), `:586-701` (live, fd 63) | The live test compiles a spec with `allow_unix_socket`, which `bubblewrap.rs:32` rejects, and only returns early when bwrap is unavailable (`:602`). **UNVERIFIED**: it may be red or silently skipped on Linux. |
| Extension client | `crates/env/src/client.rs:2866-2893`, `:5094-5166`; `reconnect.rs:57-107` | `connect_uds` and `dial_extension_uds`; the dial closure is the seam. `bridge_extension_frames` uses `write_all`, `flush` and reads only; no `shutdown` call. |
| Python binding | `crates/py/src/bindings.rs:4100-4178`; `crates/py/python/omp/env.py:679-740` | Per-invocation scope open; picks the transport. |
| Driver tier | `crates/driver/src/discovery/native.rs:800`, `:817-826` | Marks user and project extensions `sandboxed`. No change; ADR 0075 cites `:806`, now `:800`. |
| e2e gates | `crates/e2e/tests/p9_credential_placement.rs:105-123`, `p9_delegated_route.rs:45`, `p9_continuation_grants.rs:74`, `p9_extension_isolation.rs:159` | Four copies of `runs_user_extension_hosts`; non-macOS skips. An unavailable Seatbelt on macOS is an error. |
| CLI and config | `crates/ext/src/config.rs:1000`, `:1056`; `crates/app/src/ext_cli/mod.rs:202-205` | `OMP_EXT_ENV_SOCKET` and `--env-socket` for `omp ext`. Unchanged. |

## 3. Class

**d.** Not a (nothing covers the Linux host start), not b (user and project extensions need DATA on Linux to place credentials, ADR 0075 D12), not c (no upstream behaviour to port). The shape is native to omp2: CONTROL already rides an inherited descriptor, and the parent already owns the only path-capable view of the DATA listener.

## 4. Research

| Option | Pros | Cons |
| --- | --- | --- |
| **A. Dial broker on inherited fd 4.** The parent makes a socketpair; the child gets one end as fd 4. On each request byte the parent connects to the extension own DATA path (fixed at spawn) and returns the connected fd by `SCM_RIGHTS`. | Server, handshake, policy, quotas and the 10 s clock are untouched. Redial keeps working, so `ReconnectPolicy::DEFAULT` is untouched. The child gains no path and no new syscall. Less authority than a path grant: it can reach only its own listener. | New parent task and a new child dial path. One `from_raw_fd` in the child (**UNVERIFIED** at runtime on Linux). |
| B. One pre-connected fd at spawn | Smallest change. | One connection for a connection-per-invocation protocol; handshake expires; no redial, so it would force a change to the owner reconnect decision. Rejected. |
| C. Socketpair served by `serve_io_with_policy` (`session.rs:1568`) | Removes the path listener for Linux. | `worker.rs` has no server handle, so it needs a worker-to-server channel and a new server entry; still one connection per invocation, so a dial step is needed anyway. Rejected as larger for no gain. |
| D. Teach Bubblewrap or Landlock exact socket-path grants | Keeps the macOS shape. | Loosens a rule. Bubblewrap already documents that explicit socket grants relax Unix-socket filtering (`bubblewrap.rs:250-256`), `DisabledUnix` permits `connect`, and Landlock cannot scope it (`landlock.rs:115-120`). Rejected. |
| E. Run the Linux host in the `trusted` tier or fall back to raw spawn | Starts today. | Breaks the sandbox and the no-fallback rule (`spawn.rs:553-579`, test `:816`). Rejected. |
| F. Multiplex invocations on one connection | One descriptor. | Connection-owned leases and quotas (`client.rs:2933`, `dispatch.rs` `reserve_stream`) tie cleanup to the connection; a protocol change needing its own ADR. Rejected for this slice. |

**Chosen: A.** Protocol: the child writes one request byte on fd 4. The parent replies with one status byte plus the connected descriptor via `sendmsg`/`SCM_RIGHTS`, or a non-zero status and no descriptor. Requests are handled one at a time, so at most one dial is in flight per host. The child never supplies a path.

Selection is by backend, not by `cfg!(target_os)`: Seatbelt keeps the path transport (D12 is verified there); Bubblewrap uses the dial transport. A `const fn` on `Backend` states whether it enforces exact unix-socket grants, and a unit test pins it to the compile results (`compile` returns `EnforcementUnavailable` exactly when it says false).

### Exact code locations to change

1. `spawn.rs:553-577`: extract the sandbox spec into a pure `sandboxed_host_spec(&SpawnSpec, Backend) -> Result<SandboxSpec, SandboxError>`. First commit keeps behaviour. Then drop `allow_write(&env_socket)` (`:564`) and `allow_unix_socket(&env_socket)` (`:569`) when the backend does not grant exact socket paths. Keep `NetworkMode::Disabled` (`:570`) and `DegradationPolicy::Reject` (`:571`).
2. `spawn.rs:588-611`, `:625-655`: for the dial transport create a second socketpair, extend the existing `pre_exec` closure with a second `dup2` to fd 4 (clear `FD_CLOEXEC`, blocking mode, same as fd 3), set `OMP_EXT_ENV_DIAL_FD=4`, and leave `OMP_EXT_ENV_SOCKET` unset for that tier. Reuse the one existing `unsafe` block; add no new one on the parent.
3. New `crates/envd/src/exthost/dial.rs`, wired from `spawn.rs:656-688`: the broker task (read request byte, `UnixStream::connect` to the canonical `env_socket` from `spawn.rs:547-552`, `sendmsg` with `SCM_RIGHTS`). Own its `JoinHandle` in `SpawnedHost` (`:114-125`) and carry it through `RunningHost` (`:127-136`, `:180-215`) so a kill or restart (`:260`) aborts it and a new `spawn` makes a new pair.
4. `crates/sandbox/src/runner.rs` or `spec.rs`: the `const fn` on `Backend` described above, plus its pinning test next to `tests/bubblewrap.rs:457`.
5. `crates/env/src/client.rs:2876-2893`, `:5097-5111`: add `ExtensionEnvClient::connect_dialer` (the dial closure is already the seam for `EnvClient::connect`) and `dial_extension_descriptor(fd)` that writes the request byte and `recvmsg`s the descriptor. `connect_uds` and its tests stay as they are.
6. `crates/py/src/bindings.rs:4100-4146` and `env.py:690`: `_open_environment_scope` gets an optional dial-fd argument; `env.py` uses it when `OMP_EXT_ENV_DIAL_FD` is set, else `OMP_EXT_ENV_SOCKET` as today. Additive. Exactly one `OwnedFd::from_raw_fd`, with a `// SAFETY:` comment (`undocumented_unsafe_blocks` is `warn` in the workspace lints).
7. `crates/e2e/tests/p9_credential_placement.rs:108`, `p9_delegated_route.rs:45`, `p9_continuation_grants.rs:74`, `p9_extension_isolation.rs:159`: widen `runs_user_extension_hosts` to Linux when `backend_status(Backend::Bubblewrap)` is available; an unavailable Bubblewrap on Linux stays an error, like Seatbelt on macOS. Fold the four copies into one helper while there.
8. `crates/sandbox/tests/bubblewrap.rs:586-701`: rewrite the live test to the descriptor form (fd 63 preserved, fd 4 round trip, `connect` still `EPERM`). Do not touch `:457`.
9. Docs after the code lands: ADR 0075 "Status in omp", the Linux platform limit paragraph; the ADR 0075 row in `docs/adr/STATUS.md` and `TASKS.md`; the `identity.rs:211-215` comment.

### Failing test to write first

In `crates/envd/src/exthost/spawn.rs` `mod tests`, next to `unknown_trust_tier_never_falls_back_to_raw_spawn`: `sandboxed_host_spec_compiles_on_bubblewrap`. It builds the spec with `sandboxed_host_spec(&spawn_spec, Backend::Bubblewrap)` (temp dirs for `python_site`, `std::env::current_exe()` for the executable) and asserts `Runner::for_backend(Backend::Bubblewrap).compile(&spec)` is `Ok`.

- Why it fails today: the spec carries `allow_unix_socket`, so compile returns `EnforcementUnavailable { backend: Bubblewrap, authority: "Unix-domain socket path grants" }` (`bubblewrap.rs:32-37`).
- Why it is the right first test: `compile` is pure and needs no bwrap on the host (the same test style at `tests/bubblewrap.rs:457` has no availability guard), so it runs on macOS and on every Linux runner with no skip.
- Order: commit 1 is the behaviour-preserving extraction plus this test, red. Commit 2 is the backend-aware spec, green. Add a green companion `seatbelt_spec_keeps_the_exact_socket_grant` in commit 1 so the macOS shape is pinned.
- Run it remotely, per `remote-build-verification`: `just remote remote-plain-test omp-envd`. Not run here.

Later tests, in order: the `Backend` invariant test; a live Linux guard in `tests/bubblewrap.rs` (sandboxed child reads and writes fd 4, receives a descriptor by `recvmsg`, and `connect` to a path socket still fails with `EPERM`, which proves the deny list is intact); a broker unit test in `dial.rs`; then the widened e2e gates.

### Does any step loosen a rule?

No, as long as the lines below hold. Each is a place a shortcut would loosen, and the plan does not take it.

| Rule | Where | Verdict |
| --- | --- | --- |
| Fail closed on unix-socket path grants | `bubblewrap.rs:32`, `landlock.rs:65`, test `tests/bubblewrap.rs:457` | Kept. Option D is rejected. The Linux spec stops asking for a grant; the backends never accept one. |
| Seccomp deny list for `NetworkMode::Disabled` | `landlock.rs:403-433` | Kept. If the child needs a denied call, change the child (`read`/`write`/`sendmsg`/`recvmsg`), never the list. |
| `DegradationPolicy::Reject`, `NetworkMode::Disabled` | `spawn.rs:570-571` | Kept. |
| No fallback to raw spawn, `trusted` or Landlock | `spawn.rs:553-579`, `:816`; `runner.rs:190-193` | Kept. No Bubblewrap means no host. |
| Unavailable backend is an error in the e2e gate | `p9_credential_placement.rs:108-123` | Kept for Linux. A skip when Bubblewrap is missing would loosen it. |
| Owner reconnect decision of 2026-12-02 | `reconnect.rs:57-65` | Kept, because the broker lets the client redial. Option B would have forced a change. |
| Handshake deadline | `server/mod.rs:263` | Kept. |
| Additive only: `OMP_EXT_ENV_SOCKET`, `--env-socket`, `connect_uds` | `config.rs:1056`, `ext_cli/mod.rs:202-205`, `client.rs:2876` | Kept; the new env var, argument and connect function are additions. |
| ADR 0035 error ratchet | `tools/lintx/baselines/error-formatting.toml` | New error variants must be typed. Do not raise the baseline by hand. |
| `undocumented_unsafe_blocks` | workspace `Cargo.toml:385` | New `from_raw_fd` carries a `SAFETY` comment; the parent adds no new `unsafe` block. |
| Isolation (D12) | ADR 0075 | The child holds no path to the listener and cannot name one; it can reach only its own binding. **D12 stays unverified on Linux until the e2e gate runs there.** |

**Needs an owner answer, not a loosening:** whether the BuildBuddy Linux runners can run Bubblewrap at all (unprivileged user namespaces). If not, the widened gate errors and the live proof cannot run in CI. Skipping would loosen the gate, so the options are a runner change or a Linux host in the proof matrix.

**Probe result, 2026-12-06 (answers the question above; one temporary remote recipe, not committed).** Run on a BuildBuddy remote Linux runner against commit `54ee93e8b8`, invocation `https://app.buildbuddy.io/invocation/88c35eb3-58eb-4866-9bfe-925a99a2fcf9`, exit 0:

- Unprivileged user namespaces work. The runner user is uid 1001 (`buildbuddy`), kernel 5.15.0, `max_user_namespaces` is 66897, there is no `unprivileged_userns_clone` or AppArmor restriction knob, and `unshare --user --map-root-user id` printed `uid=0(root)` with rc 0.
- The `bwrap` binary is not installed on the runner (`command -v bwrap` rc 1, `bwrap --version` rc 127). So the kernel allows what Bubblewrap needs, but the live Bubblewrap proof has nothing to run until the binary is present. Probe 2 below shows it can be installed.
- **Probe 2, same day** (a second temporary recipe, not committed), invocation `https://app.buildbuddy.io/invocation/8b67d7b0-4675-46c5-828a-a93fc8ef417c`, exit 0: the runner is Ubuntu 24.04.1 with passwordless `sudo` (rc 0); `apt-get install -y bubblewrap` installed `bubblewrap 0.9.0-1ubuntu0.3`; `bwrap --unshare-all --die-with-parent --ro-bind / / --dev /dev --proc /proc true` exited 0; and a descriptor opened as fd 4 by the caller was present inside that sandbox (`fd4_present`). That answers the plain-`bwrap` part of U1. It does not cover the seccomp helper path that `runner.rs:410-416` adds, so U1 stays open for the live test.
- Consequence for the plan: the compile-only tests (`sandboxed_host_spec_compiles_on_bubblewrap`, the `Backend` invariant) need no `bwrap` and run on the runner as they are. The live fd-4 test and the widened e2e gates do need `bwrap`. The gates must still error when it is missing; the fix is to provide the binary on the runner, not to skip.


### UNVERIFIED

- U1: Bubblewrap keeps fd 4 across `--unshare-all` and the seccomp helper exec (`bubblewrap.rs:94-97`, `:210-216`). The only live test for this (`tests/bubblewrap.rs:588`) looks stale; see section 2.
- U2: `DisabledStrict` blocks none of the calls the child client makes (tokio `UnixStream::from_std`, `write_all`, `flush`, read, `epoll_ctl`, `fcntl`). Read from `client.rs:5114-5166`, not run.
- U3: the Python host starts under Bubblewrap at all. `allow_loaded_runtime_images` is a no-op off macOS (`spawn.rs:523-529`), so the runtime read closure is untested on Linux.
- U4: `sendmsg` and `recvmsg` with `SCM_RIGHTS` pass the filter. They are absent from the deny list; not run.
- U5: the broker task lifetime across kill and restart is design only.

Tracks that produced nothing: none dispatched. No subagent was used; the direct reads answered the question.

## 5. Next

- ADR: no new ADR proposed. ADR 0075 says a Linux run "would need an exact Unix-socket enforcement path in a Linux backend"; this plan avoids that need and takes no locked decision. Record it as a dated amendment under ADR 0075 "Status in omp". If the owner reads that sentence as a decision, the next free number is 0083 (0082 is the highest in `docs/adr` at this pin; re-check).
- Slices, detail deferred to `omp-slice-plan`: S6a extraction, red test and backend-aware spec (items 1 and 4); S6b broker, client and binding (items 2, 3, 5, 6, 8); S6c e2e gate and docs (items 7 and 9).
