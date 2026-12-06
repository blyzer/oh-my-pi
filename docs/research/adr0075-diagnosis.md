# ADR 0075 diagnosis: Linux isolation and the describe route

Status: diagnosis only. No code change and no sandbox widening; widening is an owner decision.
Pin: origin/omp2 a8a081e99c, 2026-12-06. Method: source reads and grep at the pin. Nothing was built or run. Every cited line was re-read in this slice.

## 1. Linux D12 negative proof (0075-G2)

Verified:
- The proof is macOS-only by its own gate. crates/e2e/tests/p9_extension_isolation.rs:159-165 (runs_user_extension_hosts) returns false off macOS and prints a skip. The header at :27 says the same.
- The message at :162-164 says a user extension host needs Seatbelt. Seatbelt is the only backend it names.
- Linux sandbox backends do exist: crates/sandbox/src/capability.rs:22-30 lists Seatbelt, Bubblewrap and gVisor.
- Bubblewrap refuses Unix-domain socket path grants: crates/sandbox/src/backends/bubblewrap.rs:32-36 returns EnforcementUnavailable with authority "Unix-domain socket path grants".
- Landlock refuses the same grant: crates/sandbox/src/backends/landlock.rs:65-69.
- Seatbelt accepts it: crates/sandbox/src/backends/seatbelt.rs:309.
- Docker and gVisor accept it: crates/sandbox/src/backends/docker.rs:145 and gvisor_oci.rs:78. Whether either is a default user-extension host path was not checked.

Conclusion: as the tree stands, a user extension host on Linux cannot receive the Unix-socket grant the credential route needs. A Linux D12 proof therefore needs one of two boundary changes, both owner decisions:
(a) pass the socket to the host another way (for example by inherited descriptor), which changes the grant mechanism; or
(b) run the host under Docker or gVisor, which changes the trusted runtime.

Not implemented. What a Linux proof needs after the owner decides: the chosen mechanism, the gate at :159-165 changed to that backend, and a BuildBuddy runner image that provides it. Whether the remote image has bwrap or docker is UNVERIFIED.

## 2. exec/describe NotFound (0075-G4, with 0040-G5)

Verified:
- The dyn path answers "unknown MCP device `{name}`": crates/envd/src/mcp/manager.rs:3035 and :3054 (DynFault).
- The pin is crates/e2e/tests/p9_delegated_route.rs:255-266. It retries while the output contains "unknown MCP device", then asserts that the leaf answers with "backend": "buildbuddy". Macos-only at :46-47.
- The device constant is crates/driver/src/delegated_backend.rs:42, DESCRIBE = "exec/describe".
- Ask-gating tests for exec/describe exist: crates/envd/src/server/tests/client_device.rs:255-359.

Not verified: why the BuildBuddy device leaf is not mounted. I did not trace the registration of dynamic device leaves in crates/envd/src/mcp/manager.rs. The STATUS wording "exec not mounted" fits the NotFound answer, but its cause is UNVERIFIED.

Boundary judgement (mine, not a test result): a describe leaf returns backend metadata, not the credential, and the grant path is separate. Mounting a new leaf still adds a route the extension answers. ADR 0075 governs what the extension can reach, so this is a design question for owner review before code. It is not a free implementation slice.

## 3. Checks not run (0075-G6, G7)

- ADR 0075:177-184 lists two checks not run: the full omp-e2e suite, and the full-kernel credential-store test with a real store.
- justfile:483 defines `e2e`: e2e-build, e2e-core, e2e-p7 through e2e-p16, e2e-tool-sources, and e2e-p8. The P9 recipe is at justfile:406.
- The full-kernel credential-store test was NOT identified. Candidates that mention a credential store: crates/app/tests/it/process_smoke.rs, crates/app/tests/it/stock_sdk_clients.rs, crates/e2e/tests/p9_session_shell_isolation.rs. Which one is the ADR's test is UNVERIFIED.
- Which e2e tests run on Linux, and which are macOS-gated, was not checked per test.

## 4. Recommendation for the owner

1. Choose a Linux placement for the D12 proof: (a) an inherited descriptor, (b) Docker or gVisor, or (c) keep the proof macOS-only and record that. Recommend (c) until (a) or (b) is designed and accepted, because both change the boundary.
2. Decide whether a mounted describe leaf is inside ADR 0075's extension boundary. Only then trace the mount in crates/envd/src/mcp/manager.rs.
3. Run the two not-run checks on a macOS host. They are outside this slice.

Ledger: no row changed by this report. The coordinator should update the 0075 row from this evidence.


## 5. Owner decision and implementation status (2026-12-06)

Owner decision: option 1, inherited file descriptor. No Docker, no gVisor. See docs/research/adr-partials-closeout-decisions.md.

Status: NOT implemented. Nothing in the tree changes. What is known, and what is not:

What exists today (verified by reads at the pin):
- The host already receives its CONTROL socket as an inherited fd. A UnixStream pair is created, and pre_exec dup2s one end onto fd 3 (crates/envd/src/exthost/spawn.rs:549-550 and :614-630; env OMP_EXT_CONTROL_FD at :589).
- The env socket still reaches the host by path. spawn.rs:547-551 canonicalizes it, :563-569 grants it as a write path and a Unix-socket path (allow_write, allow_unix_socket), and :591 exports OMP_EXT_ENV_SOCKET.
- The child reads that path in crates/py/python/omp/env.py:690 and passes it to the native opener at :709.
- The native opener takes a path and connects by path: crates/py/src/bindings.rs:4102-4125 (the cfg(unix) variant); the non-unix stub is at :4182.
- Bubblewrap refuses the path grant (crates/sandbox/src/backends/bubblewrap.rs:32-36) and Landlock refuses it too (landlock.rs:65-69). Bubblewrap is documented to pass inherited descriptors through to the final exec (bubblewrap.rs:95).

Required changes, in order (none verified by a run):
1. Test first (failing): a Linux test that starts a sandboxed host under Bubblewrap with OMP_EXT_ENV_FD set and asserts the host completes an Environment DATA scope hello over that fd. Keep the existing deny tests for grants.toml and credentials.db writes, and check they still deny. The bwrap test file exists (crates/sandbox/tests/bubblewrap.rs); the P9 tests are macOS-only and cannot prove this.
2. Parent (crates/envd/src/exthost/spawn.rs): connect to the env socket in the parent, and dup2 that connected fd to a stable descriptor in pre_exec, next to the control fd. Export OMP_EXT_ENV_FD.
3. Native (crates/py/src/bindings.rs and the omp_env client): add an fd-taking variant of _open_environment_scope that wraps the inherited descriptor as a stream. The client constructor that takes a stream was NOT located; it has to be found in the env client crate before this is designed.
4. Python (crates/py/python/omp/env.py:690-709): prefer OMP_EXT_ENV_FD, falling back to the path only in the trusted tier.
5. Sandbox grants (spawn.rs:564-569): remove allow_write, allow_read and allow_unix_socket for the env socket in the sandboxed tier only after steps 2 to 4 pass. Leaving the path grant in place would let the child connect by path, so it must go in the same change.

Boundary note for the owner: step 5 removes a path grant the sandboxed host had. That tightens the host's reach, and it is the rule the fd route replaces. It is the one place where the owner's instruction to keep every other sandbox rule could be read as covering it; I have not assumed it does.

Not done, and why: steps 1 to 5 touch three crates and need several BuildBuddy iterations. The run that received the decision did not have the budget to finish them with verification. No PR was opened, because a PR with no implementation would not be a real slice.
