# 0085. G3 credential containment: what a remote execution backend may see, and how its credential is scoped, placed and revoked

Status: accepted by the owner 2026-12-15 (relayed by the agent from an owner form, not quoted), with all five recommended answers to Q1 to Q5 (see Owner answers). Written to satisfy ADR 0047 condition C1, which the owner accepted on 2026-12-07 and which asks for exactly this record. Acceptance decides G3; it does not satisfy C1, which stays OPEN until G3-S1 to S3 are observed passing and G3-S4 is recorded (Implementation gate). It authorises the slices named there and no other code change. Read at `7282c4f638` (branch `docs/adr-ledger-1215`); nothing was built or run for this draft.
Date: 2026-12-15
Area: runtime

## Context

ADR 0047 gate G3 is "credential containment". Condition C1 says it "is decided in its own record before any remote backend is composed". The owner accepted C1 on 2026-12-07 (relayed by the agent, not quoted; 0047 Owner answer 2026-12-07) and ruled that the delegated backend and the extensions routes are to be built. The 0047 Acceptance table still reads `G3 OPEN: No G3 record exists` and `C1 OPEN: The G3 record`. ADR 0075's credential record does not count toward C1 (0047 References; 0075 Context, last bullet), because it covers extension HTTP egress only.

### What the code does today (read at `7282c4f638`, not run)

Two composition paths exist. Both are built inside `crates/driver/src/exec_composer.rs`.

- **Path A, generic REAPI.** `ExecutionSettings::credential` (`exec_composer.rs:711`) resolves an operator source: `env:NAME` read from the driver process (`:733-739`), or a `!command` run through `CommandCredentials` in the project Environment (`:725`). The value is wrapped in `Credential` (`crates/exec-reapi/src/profile.rs:15-38`): wiped on drop, redacted in `Debug`, no `Display` or serde. It is written only to the profile's metadata header, marked sensitive (`crates/exec-reapi/src/execute.rs:297-305`). Server error text has the value replaced by `[REDACTED]` (`execute.rs:1159-1164`). The endpoint must be `grpcs://`; plaintext is accepted only to a loopback address (`crates/exec-reapi/src/endpoint.rs:74-75,136`).
- **Path B, delegated extension.** For a profile that names an admitted `exec_<family>` delegate, `needs_operator_credential` is false (`exec_composer.rs:663`) and `connect` composes `DelegatedBackend` with no credential (`:843-852`). `start` sends `steps` and `env` only (`crates/driver/src/delegated_backend.rs:267-300`). The extension asks for placement by provider id (`extensions/buildbuddy/src/omp_buildbuddy/client.py:84-90`). The host places the header at egress under a grant, one enabled stored account per provider, with an audit row written before the send (`crates/envd/src/placement.rs:33-105`, `crates/envd/src/http_egress.rs:151`, `crates/driver/src/placement_credentials.rs`). ADR 0075 D1 to D13 govern that hop.
- **The barrier.** `sv_exec_accepted` (`exec_composer.rs:99`, default false, user scope) is checked by `require_accepted` (`:632`) at `credential` (`:717`), `connect` (`:843`), `connect_config` (`:866`), `ResumeConnection::open` (`:953`), `adw/remote.rs:131` and `crates/driver/src/remote_build.rs:213`. It is operator self-attestation. Code cannot check A0 or this record (0047, Gate enforcement and Slice B).
- **The action.** The `CargoJust` plan has an empty env (`crates/exec/src/cargo_just.rs:168`). Capture applies `DEFAULT_UPLOAD_DENY` (`crates/exec/src/deny.rs:16`) and refuses a tracked file that matches (ADR 0040 Part D.2). `.git` is never uploaded, so a `bb login` key in `.git/config` stays local.
- **Resume.** `DelegatedBackend` declares `ResumeSupport::Unsupported` and `CancelSupport::None` (`delegated_backend.rs:166-178`). `ResumeConnection::open` refuses a `remote-delegated` handle (`exec_composer.rs:954-956`). Only the REAPI path resumes, and `omp jobs attach` re-resolves the operator credential (`crates/app/src/jobs_cmd.rs:84-105`).

### Gaps this record must decide, not assume

1. **The envd daemon inherits the driver's environment.** The Slice C fix scrubbed extension workers only (0047, Fixed 2026-12-07). The daemon spawn is a plain `Command::new` that sets or removes `OMP_PROFILE` and clears nothing (`crates/envd/src/lib.rs:2496-2527`). A `!command` credential source runs through that daemon's Environment.
2. **Returned logs are not redacted by the producer.** `run_remote` pushes remote stdout and stderr into the phase feedback verbatim (`crates/driver/src/adw/remote.rs`, the `Settled(Ok(..))` arm). No redaction call appears in `adw/remote.rs`, `remote_build.rs`, `delegated_backend.rs` or `crates/agent/src/jobs.rs` (grep). ADR 0040 Part H.3 says redaction happens at presentation. Whether anything redacts text that goes back to the model is UNVERIFIED.
3. **The BuildBuddy Run API runner holds a key.** ADR 0040 (`:363-370`, source-read, not run) records that the hosted runner receives `BUILDBUDDY_API_KEY=<key>` and a GitHub App token as environment overrides, passed to every step, with `external` networking. Whether that key is the caller's own key or one BuildBuddy derives is UNVERIFIED. If it is the caller's, no host-side rule can contain it on this path.
4. **Grants are read at admission.** `credential_grants` reach a host through native discovery (`crates/driver/src/discovery/native.rs:732-843`). `omp ext grant <id> --credential <provider> --revoke` rewrites `grants.toml` (`crates/app/src/ext_cli/credential.rs:117-121`). Whether a live session stops placing before the host restarts is UNVERIFIED.
5. **The marker is read once.** `accepted` is a field of the settings snapshot (`exec_composer.rs:395,621`). Setting it false does not stop a backend that is already composed.
6. **Trust classes are a table, not code.** ADR 0047 D7 names T1 to T5. No code reads a class.
7. **No remote Environment has a credential authority** (ADR 0075 D8; `PlacementRefusal::NoAuthority`, `placement.rs:33-75`). The stored-account path has not been run live: the 2026-12-09 and 2026-12-10 runs bound `BUILDBUDDY_API_KEY` into a host-side stand-in (ADR 0081, S3 live run result).
8. **The SSH backend is not composed.** No code outside `crates/exec-ssh` names `SshBackend` (grep).

### What the provider's key is

BuildBuddy org keys carry permission checkboxes ("Read-only key", "Executor key"). A personal key is capped by its owner's role. Snapshot reuse needs action-cache write (ADR 0040 `:281-286`; its line 341 cites `docs/remote-bazel.md:461-468` of the external BuildBuddy repository (not this repo) for snapshot reuse). omp does not mint these keys; the operator creates one in the provider's console. Whether a read-only key can complete a remote execution that uploads input blobs is UNVERIFIED and is decided by the live probe below, not by this text.

## Decision

The words "remote backend" mean the remote service, anything that runs on it for omp, and any extension that fronts it.

- **D1. Scope.** This record covers path A and path B above, as composed by `exec_composer.rs`. It does not cover the SSH backend, hosted agent environments (ADR 0084 placement 4), or a network Environment (D9). Anything outside D1 is refused until an amendment names it.
- **D2. A closed allow list.** A remote backend MAY receive exactly three things:
  1. its one service credential, on the connection to its validated endpoint only;
  2. the action: argv, an allowlisted env, and captured inputs after the deny rules and content scan (ADR 0040 Part D.2);
  3. the non-secret destination identity (backend id, endpoint host, instance).

  Anything not listed is refused.
- **D3. What never leaves the host.** The following MUST NEVER be in an argument, env var, input file, return value, log, span, journal entry, handle, approval record or audit row of a remote backend or its extension:
  - the plaintext of any credential other than the one in D2.1, and that credential's plaintext anywhere other than the one hop D4 names;
  - inference-provider credentials, forge credentials (ADR 0039 D5: the gate holds them), and registry credentials (a private image needs its own record; ADR 0040 open question 3);
  - the operator's shell environment, `credentials.db`, `<data>/ext/grants.toml`, the output of `omp token`, SSH keys and agent sockets, and mTLS key material (ADR 0040 Part F: "later");
  - files the deny rules match, and any tracked file that matches (refused, not skipped).

  A `!command` credential source resolves in an Environment on the operator's own machine. Against a network or SSH Environment it is refused (D9).
- **D4. One hop per path.**
  - Path A: the host resolves the credential, holds it as `Credential`, and writes it only to gRPC metadata over TLS. Plaintext transport is loopback-only and exists for fake-server tests.
  - Path B: the host NEVER resolves the operator credential for a delegated profile. The extension names the provider. The host's egress attaches the header under a grant, per ADR 0075 D1 to D6 and D10. A refusal is typed and sends nothing.
  - A third path is refused. Every composition site MUST live in `exec_composer.rs` and MUST call `require_accepted` first.
- **D5. The action env is an allowlist.** The env of a remote action, and the `env` map a delegate receives, is built by the adapter and the toolchain profile. It is NEVER built by inheriting the driver's environment (ADR 0040 Part H.2; audit F11). Today it is `PATH` and `CARGO_TARGET_DIR` at most.
- **D6. Scope, minting, storage.**
  1. The key is dedicated to omp: its own organization or key, never the key CI uses and never a personal Admin key.
  2. It carries the least privilege that completes the recipe. Default: no action-cache write, with `sv_exec_remote_cache = off`. An action-cache-write key needs a warm-state backend and its own owner decision. An executor key is NEVER held by the omp client.
  3. omp does not mint the key. The operator creates it at the provider and enters it through the credential store's existing write path. It is NEVER written to cfg, argv, a project file or an extension manifest.
  4. Path B reads a stored account only. With zero or several enabled accounts nothing is chosen on the extension's behalf (`placement_credentials.rs`; owner ratified 2026-12-02).
  5. Path A accepts `!command` and a stored account. `env:NAME` stays accepted as the operator's explicit form and is the weaker source: it is read from the driver's own process environment (`exec_composer.rs:735`), which the envd daemon also inherits (Context gap 1).
  6. The lease is taken per request. No extension caches it.
- **D7. A runner-exposed path is recorded, not hidden.** A path is runner-exposed when remote code can read the key it used. The BuildBuddy Run API is treated as runner-exposed until probe LP1 shows otherwise (Context gap 3). On a runner-exposed path:
  1. the key MUST satisfy D6.1 and D6.2, and MUST be revoked and re-created after any trial run;
  2. the exact key value MUST be redacted by the host from every log frame returned to the model (test N4), as defense in depth, not as containment;
  3. the approval text for an agent-started run MUST say that the key is readable by the code that runs;
  4. it serves only code the operator would hand the key to. ADR 0047 trust classes T2, T3 and T5 are not served. No code enforces classes today, so this is an operator attestation made by setting `sv_exec_accepted`. A class source is a later record.
- **D8. Revocation, in order of reach.**
  1. At the provider: delete or disable the key. This is authoritative and the only layer that stops a holder outside the host. Its latency is UNVERIFIED (LP4 measures it).
  2. In the host store: disable or remove the stored account. The next placed request is refused with zero requests sent (lease is per request).
  3. In the grant record: `omp ext grant <id> --credential <provider> --revoke`. The grant is read at extension admission (`discovery/native.rs:732`), so it takes effect at the next admission. **Amended 2026-12-15 (D8.3, owner decision B):** a grant revoke does NOT stop a session that is already open. Each connection copies its grants when it is created and every request reads that copy (`crates/envd/src/server/dispatch.rs:1160`), so a revoke reaches the next admission only. An immediate cut-off of a live session needs layer 1 (delete or disable the key at the provider) or layer 2 (disable or remove the stored account, which refuses the next placed request, N7).
  4. The marker: `sv_exec_accepted = false` stops new composition and every `omp jobs attach`. It does not stop a composed backend (Context gap 5).
  5. The policy: `sv_exec_policy = local-only` and no `--exec-policy`.

  Work already accepted by the provider keeps running until it settles or `sv_exec_remote_timeout_ms` (default 30 minutes) passes. Handles and the journal hold no credential, so no journal rewrite is needed.
- **D9. Remote Environments and other backends.** A network, SSH or otherwise remote Environment gets no credential authority and no credential. A placed request there fails closed (ADR 0075 D8). The key MUST NEVER cross an Environment wire. A relay design (ADR 0075 S0 note) needs its own amendment before a delegated backend is composed against such an Environment.
- **D10. What acceptance does.** Accepting this record, with the evidence below observed, marks 0047 G3 and C1 DONE. Nothing else changes:
  - `sv_exec_accepted` stays operator self-attestation, default false. This record sets it nowhere.
  - Remote placement stays opt-in (C3, owner ruling 2026-12-06).
  - C2 (ADR 0040 Gaps 1 to 4), A0 and G8 are not touched.
  - **Condition for path A with `!command`:** the envd daemon spawn MUST NOT inherit the driver's environment, using the extension-worker allowlist (test N5); the owner answered Q3 by closing it now, so no residual is accepted. `!command` runs through that daemon's Environment (`exec_composer.rs:725`).

## Alternatives considered

| Alternative | Why not |
| --- | --- |
| Pass the key to the extension as an argument (PR #720). | Rejected by ADR 0075. The extension is untrusted code; plaintext in Python leaks through args, logs and tracebacks. |
| Extend ADR 0075 to cover G3. | 0047 C1 asks for its own record, and 0075 covers HTTP egress placement only. |
| Mint a short-lived scoped token per run. | Preferred if the provider offers one. None is used by omp today (`omp.creds` `mint_scoped` is inference-side). Recorded as the better future path; it would replace D6.3 and D8.1. |
| Make `sv_exec_accepted` a code-checked record, for example a hash of this ADR. | Code cannot verify an owner act. A file the operator writes is the same attestation with more machinery. |
| Refuse the Run API entirely until the runner holds a scoped token. | Safest, and a real option; the owner chose D7 instead (Q1). It leaves path B with nothing to run against today. |
| Certificate or mTLS auth instead of an API key (ADR 0040 Part F, BuildBuddy `rbe-setup.md:178`). | A key file on the host is a different containment problem. Later, by amendment. |
| Forward the operator's environment or use `bb remote` (ADR 0040 Slice 0). | `bb remote` puts the key in the environment of every process the runner starts. It is the case D7 records, not a model to copy. |

## Consequences

- **Easier:** one list says what a remote backend may see, so a reviewer checks a diff against D2 and D3 rather than reading the whole flow. Every new composition site has a named place to live and a named check. Revocation has an order that an operator can run.
- **Prohibited:**
  - a credential reaching a remote backend by any hop D4 does not name;
  - composing a remote backend outside `exec_composer.rs`, or without `require_accepted`;
  - an inherited environment as an action env;
  - the SSH backend and any network Environment, until amended;
  - serving T2, T3 or T5 code through a runner-exposed path.
- **Costs accepted:**
  - On the Run API path the key may be readable by the code it runs (D7). The mitigations narrow the blast radius; they do not close it.
  - A grant revoke reaches the next admission, not a live session (D8.3, amended 2026-12-15). Immediate cut-off uses layer 1 or 2.
  - The marker stays self-attestation, so this record is evidence for the owner's acceptance and not a machine check.

## Evidence for C1

C1 counts as satisfied only when every row below is observed passing, on one recorded head, in a run (BuildBuddy Linux, `just remote-test-pkg` for `omp-driver`, `omp-envd`, `omp-exec-reapi`, `omp-ext`, plus `just check-extensions`; invocation ids recorded), and the owner has accepted this record. Reading a test is not a result. No row below was run for this draft.

| Id | What it proves | Test or probe | State at `7282c4f638` |
| --- | --- | --- | --- |
| E1 | No remote composition, resume or tool call without the marker | `c1_defaults_to_unaccepted_and_the_snapshot_fixes_the_answer`, `the_refusal_names_the_unmet_gate`, `resume_refuses_every_handle_until_c1_is_accepted` (`crates/driver/src/exec_composer.rs:1327,1344,1353`) | Observed passing on BuildBuddy: `remote-heavy` invocation `cdebdd68-4e1f-46ce-841e-0765a0312664` at `5fb3701649`. |
| E2 | A delegated handle and a foreign handle never resume through REAPI | `resume_refuses_a_delegated_handle_with_a_typed_error`, `resume_refuses_a_handle_for_another_backend_before_opening_anything` (`crates/driver/src/exec_composer.rs:1193,1217`); `delegated_backend_declares_no_resume` (`delegated_backend.rs:549`) | Observed passing on BuildBuddy: `remote-heavy` invocation `cdebdd68-4e1f-46ce-841e-0765a0312664` at `5fb3701649`. |
| E3 | Path A keeps the value out of `Debug`, errors and plaintext transport | `a_credential_never_appears_in_debug_output`, `a_profile_holds_no_credential_so_debug_cannot_leak_one` (`crates/exec-reapi/src/profile.rs:201,209`); `credential_redaction_survives_server_error_conversion` (`execute.rs:1905`); `plaintext_is_allowed_only_to_loopback`, `paths_credentials_and_bad_ports_are_refused` (`crates/exec-reapi/src/endpoint.rs:159,190`) | Observed passing on BuildBuddy: `remote-heavy` invocation `cdebdd68-4e1f-46ce-841e-0765a0312664` at `5fb3701649`. |
| E4 | Path B places only on a granted origin and operation, and fails closed | `crates/envd/src/placement_tests.rs`: `no_grant_means_no_send`, `placed_header_reaches_only_the_granted_host`, `same_host_other_port_receives_zero_requests`, `ungranted_redirect_hop_receives_zero_requests`, `caller_host_header_refused`, `placed_header_set_by_request_refused`, `non_https_refused`, `ungranted_operation_refused`, `remote_environment_refuses_placement`, `audit_failure_blocks_send`, `no_stored_credential_means_no_send`, `response_containing_placed_value_is_not_returned`, `plaintext_absent_from_logs_errors_and_traces`; `placement_credentials.rs`: `one_enabled_account_is_leased`, `no_enabled_account_means_no_stored_credential`, `several_enabled_accounts_are_not_guessed`; e2e `granted_extension_request_carries_the_host_placed_key`, `an_endpoint_the_extension_picks_outside_the_grant_receives_nothing` (`crates/e2e/tests/p9_credential_placement.rs:283,365`) | Observed passing on BuildBuddy: `remote-heavy` invocation `cdebdd68-4e1f-46ce-841e-0765a0312664` at `5fb3701649`. |
| E5 | The extension holds no key and ignores one in its arguments | `extensions/buildbuddy/tests/test_devices.py`: `test_the_credential_is_placed_by_the_host_not_set_here`, `test_no_api_key_plumbing_remains`, `test_the_key_is_never_sent_to_a_refused_endpoint`, `test_the_request_names_the_provider_and_carries_no_key`, `test_start_run_succeeds_and_ignores_a_key_in_its_arguments` | Observed passing on BuildBuddy: `check-extensions` invocation `5fadd6f1-4feb-44fe-9e34-b21bd8fc8736` at the C1-run head (local `unittest` run also 31 OK at `e67a2b6817`). |
| E6 | Extension workers do not inherit the driver's environment | `trusted_host_does_not_inherit_the_drivers_environment`, `live_bubblewrap_host_does_not_inherit_the_drivers_environment` (`crates/envd/src/exthost/spawn.rs:1357,1374`) | Observed passing on BuildBuddy: `remote-heavy` invocation `cdebdd68-4e1f-46ce-841e-0765a0312664` at `5fb3701649`. |
| N1 | Neither path puts a canary credential in the action or in delegate `start` args | `remote_action_and_start_args_carry_no_canary_credential` (driver; `env:` source with a canary; fake REAPI server and fake delegate) | Passes on BuildBuddy on the omp2 landing base (fix `c641debf03`): N1-N3 filter run `108d8b0c-6d03-4a94-ac6e-b2bc7f7376e7`; full g3 file `0acee886-2275-45f2-824a-7a4a98374898`. Earlier runs on the pre-rebase fix `6b6f77bf75`: `e44ce039-0680-41e7-a8cd-48e0004a112f`, `07416926-b859-4734-9352-3f61a32416e0` Attach path (`omp jobs attach` through `ResumeConnection::open`): `remote_attach_requests_carry_no_canary_credential` (N1) and `canary_credential_is_absent_from_every_sink_over_a_reattach` (N3) pass on BuildBuddy `cargo nextest run -p omp-e2e --test g3_credential_containment` (run through a temporary, uncommitted recipe) invocation `9a7597d0-de2d-478e-8f06-f56d164283ec` at `39a4a98d45` (5 of 5). The same test fails when a leak is added: invocation `042df483-e01d-40d9-8fde-9c55da200dd9` (credential logged in `ResumeConnection::open`; the N3 attach test reports it in the tracing capture). |
| N2 | The action env is an allowlist | `action_env_is_an_allowlist_not_the_drivers_environment` (driver, `prepare`, with `*_TOKEN=canary` in the process env) | Passes on BuildBuddy on the omp2 landing base (fix `c641debf03`): N1-N3 filter run `108d8b0c-6d03-4a94-ac6e-b2bc7f7376e7`; full g3 file `0acee886-2275-45f2-824a-7a4a98374898`. Earlier runs on the pre-rebase fix `6b6f77bf75`: `e44ce039-0680-41e7-a8cd-48e0004a112f`, `07416926-b859-4734-9352-3f61a32416e0` |
| N3 | The canary is in no sink over a full run (D3) | `canary_credential_is_absent_from_every_sink_over_a_full_run` (journal bytes, handle JSON, tracing capture, `placement-audit.jsonl`, returned feedback) | Passes on BuildBuddy on the omp2 landing base (fix `c641debf03`): N1-N3 filter run `108d8b0c-6d03-4a94-ac6e-b2bc7f7376e7`; full g3 file `0acee886-2275-45f2-824a-7a4a98374898`. Earlier runs on the pre-rebase fix `6b6f77bf75`: `e44ce039-0680-41e7-a8cd-48e0004a112f`, `07416926-b859-4734-9352-3f61a32416e0` Attach path (`omp jobs attach` through `ResumeConnection::open`): `remote_attach_requests_carry_no_canary_credential` (N1) and `canary_credential_is_absent_from_every_sink_over_a_reattach` (N3) pass on BuildBuddy `cargo nextest run -p omp-e2e --test g3_credential_containment` (run through a temporary, uncommitted recipe) invocation `9a7597d0-de2d-478e-8f06-f56d164283ec` at `39a4a98d45` (5 of 5). The same test fails when a leak is added: invocation `042df483-e01d-40d9-8fde-9c55da200dd9` (credential logged in `ResumeConnection::open`; the N3 attach test reports it in the tracing capture). |
| N4 | Returned logs are redacted of the exact value (D7.2) | `remote_logs_containing_the_credential_are_redacted_before_feedback` (`run_remote` and delegated `get_log`). If it fails, a production change is needed. | Observed passing on BuildBuddy on `omp2` `c2ebfb06ed` (2026-12-20): `omp-driver` run `3d95290a-e2a1-4fd3-b85b-735b82a6d81c`, 1119 of 1119. This proves the delegated echoed-reply path; the host-held-key variant in `crates/e2e/tests/g3_missing_containment.rs` is an empty `#[ignore]` stub and proves nothing. |
| N5 | The envd daemon does not inherit the driver's environment (D10) | `envd_daemon_does_not_inherit_the_drivers_environment`, same pattern as `spawn.rs:1357` (Observed under a different name: `project_daemon_env_drops_a_parent_api_key_and_keeps_the_profile`, `crates/envd/src/child_env.rs`, cited by function name because its line moves.) | Observed passing on BuildBuddy on `omp2` `c2ebfb06ed` (2026-12-20) as `project_daemon_env_drops_a_parent_api_key_and_keeps_the_profile`: `omp-envd` run `c306a6c2-e2a9-42c1-9343-138d563beed7`. The test named in this row does not exist in `omp-envd`; only an empty e2e stub carries that name. |
| N6 | No composition site outside `exec_composer.rs`, each behind `require_accepted` (D4) | `composition_sites_stay_in_exec_composer_behind_require_accepted`, a source drift guard; precedent `crates/ai/tests/adr0023_wiring_drift.rs`. Scans for `ReapiBackend::connect(`, `DelegatedBackend::new(`, `SshBackend`, `ExecuteConfig {`. | Observed passing on BuildBuddy: `remote-test-pkg omp-driver` invocation `dde0d7d2-d67b-4f08-9fd2-403330cc5f62` at the C1-run head (test at `crates/driver/tests/it/adr0085_composition_drift.rs:218`, 1 of 1 pass). |
| N7 | Disabling the stored account refuses the next request (D8.2) | `disabled_stored_account_refuses_the_next_placed_request` (one host, two requests, zero sent for the second) | Observed passing on BuildBuddy on `omp2` `c2ebfb06ed` (2026-12-20): `omp-e2e` run `02dd33d1-f4cc-4668-932e-8495fc0025ff` (`remote-plain-test`, which installs bubblewrap), `p9_credential_placement`, 5.4 s. The same test fails with `os error 2` on `test-pkg`, which lacks bubblewrap. |
| N8 | What revoking a grant does in a live session (D8.3) | N8a `revoked_grant_takes_effect_at_next_admission` pins next-admission behaviour; N8b `revoked_grant_stops_placement_in_a_live_session` is ignored as documented behaviour, not a defect (D8.3 amended 2026-12-15). Production change to read grants per request is a later slice, not part of G3. | N8a observed passing on BuildBuddy on `omp2` `c2ebfb06ed` (2026-12-20): `omp-e2e` run `02dd33d1-f4cc-4668-932e-8495fc0025ff`, `p9_credential_placement`, 5.3 s. N8b is skipped by design (documented behaviour). |
| LP1 | Whether the runner holds the caller's key (Context gap 3) | One Run API job prints a SHA-256 of `$BUILDBUDDY_API_KEY`; the host compares it to the SHA-256 of its own key. The value is never printed. | **Run as defined 2026-12-22, `omp2` `09b349d5b4`: the runner HOLDS the caller's key.** `scripts/remote-run-api-probe.sh` posted one Run API job (invocation `f6d4363c-e680-4298-a184-fbf45f8c22a3`) that ran `just remote-key-probe` on the pinned Linux x86_64 runner. The runner printed `runner key present, length 20, sha256 prefix e0749ad1`; the host's own prefix was `e0749ad1`. They match, so a Run API job sees the caller's `BUILDBUDDY_API_KEY`; the key value was never printed. This is the opposite of the `bb remote` probe of 2026-12-21 (`ABSENT`), which used a different path. The Run API path is therefore runner-exposed and D7's mitigations apply. Authorised by the owner's D7 item 4 answer (USD 5 cap, one runner, LP1 and LP3 only); the job ran at most 5 minutes (request `timeout`). The probe recipe printed a literal backslash-n until `8d54f399af`. |
| LP2 | The stored-account path works end to end | One passing job with the key from a stored `buildbuddy` account, no host stand-in; placement audit rows; the key absent from the log | **Passed 2026-12-22** on `crates/e2e/tests/p9_stored_account_live.rs` (a new test: the earlier live test binds the key through a `HostKey` stand-in, so it could not answer LP2). The key was written as a real `buildbuddy` account (`buildbuddy:lp2`, kind `api-key`) into a scratch `credentials.db` through the production writer `AuthControlHandle::store`. Placement then leased it through `StoredPlacementCredentials` over `production_placement_handles`, the call `omp jobs attach` makes. No stand-in. One job ran on BuildBuddy: invocation `6ab814e3-cafc-4538-ba00-cc0ca4bd4aaa`, `echo omp-adr0081-s3-live-ok` exited 0 in 11.0 s over 3 polls; `exec_buildbuddy/start` asked for approval; 5 placement audit rows; the key (prefix `e0749ad1`) is absent from the job log, the audit and the captured test output. The test ran on the owner's Mac (Seatbelt), not on a runner, so the key reached BuildBuddy only as the placed header. Spend: one `echo` step, within the USD 5 cap. |
| LP3 | The data directory holds the key only in the encrypted store | Before deleting the key: scan `<data>/` and the session journal for the key's bytes; only `credentials.db` may differ, and it holds no plaintext | **Rerun 2026-12-22 after a purge: fails, accepted as a documented exception by the owner (2026-12-22).** A scan of all of `~/.omp/agent` (70,583 files) found the key in 66 files and 1,047 occurrences before the purge: 58 in live `sessions/` and 8 in `sessions-prescrub-backup/` (the 2026-12-21 run counted 55 nested journals; the rescan found more). The 58 live files were backed up, then the key was replaced in place by a same-length placeholder: 451 occurrences redacted, 0 remaining, every `.jsonl` line still parses. That scan covered `~/.omp/agent` only. The data directory proper is `~/.local/share/omp` (29,813 files, 17 unreadable), where the key was in 29 files (78 occurrences): two `.oms` session files and two logs, which were backed up and redacted the same way (53 occurrences; every `data:` line still parses), and 15 unique content-addressed blobs stored as 25 files in three roots under `projects/21d74db3.../` (`blobs/blobs` 5, `blobs/verdicts` 10, `sessions/blobs` 10; copies byte-identical). The blobs were not touched, because a blob's filename is the SHA-256 of its contents, so editing one breaks its address and its references. 5 of the 15 digests are named by no journal; 10 are named by `.oms` session journals, so deleting them would break those sessions. A final scan finds the key in 87 files at the time of the scan: 62 in `sessions-lp3-backup-20261222/` (made so the purge could be undone), 8 in `sessions-prescrub-backup/` (made by an earlier scrub) and the 25 blob files. `credentials.db` did not match, but a match inside encrypted pages would not be visible to a byte search, so that is weak evidence. Owner decisions, 2026-12-22: `sessions-prescrub-backup/` deleted (4.0 GB, 8 files, 596 occurrences; done); `sessions-lp3-backup-20261222/` kept as the undo for the redaction; the 5 unreferenced blobs left in place; the 10 referenced blobs left in place and LP3 recorded as an exception; the key not rotated (Q4). So LP3 does NOT pass: the key remains in the LP3 backup (62 journals) and in 15 blobs (25 files). It is not a clean result, it is a risk the owner accepted. |
| LP4 | The revoke drill works | Delete the key at the provider; the next job fails with a typed auth error and no value; then remove the account and the grant; record each step and its latency | Not run, and the owner dropped it on 2026-12-22: the drill deletes the BuildBuddy key at the provider, the owner will not revoke that key, and revoking it was the drill's only purpose. Q5 authorised it (spend cap USD 5); it stays unrun and is not a pass. The revoke path is covered only by ADR 0085 D5's unit and e2e proofs. |

## Owner answers (2026-12-15)

Relayed by the agent from an owner form, not quoted. The owner accepted this ADR and took all five recommendations exactly as written.

1. **Q1. The Run API.** Accepted under D7 (dedicated key, redaction, approval text, operator attestation). LP1 still decides whether D7 is needed at all.
2. **Q2. `env:NAME`.** Kept as a source for path A, as the weaker source (D6.5).
3. **Q3. The envd daemon spawn** (`crates/envd/src/lib.rs:2496`). Closed now as a G3 condition, with the extension-worker allowlist (N5). It is not an accepted residual. 0047's "Fixed 2026-12-07" bullet still records the spawn as open until N5 lands.
4. **Q4. Rotation.** An operator rule: a key lives at most 90 days, and is rotated after any trial or exposure. Code enforces none of it.
5. **Q5. Live probes.** LP1 to LP3 are authorised as one run (LP4 was later dropped by the owner, not run), with the other pending live proofs, under the 2026-12-07 authorisation, with a spend cap of USD 5 and a key created for the run and deleted after.
   - **Amended 2026-12-22 (owner, relayed in chat, not quoted):** LP1 and LP3 may use the existing BuildBuddy key. It is a free OSS key and the owner states it holds no private data on the BuildBuddy servers. No new key is created for LP1 or LP3. LP4 deletes the key at the provider, so it still needs its own decision and stays deferred (owner, 2026-12-16). Q4 still applies: the 2026-12-21 LP3 run found this key in 55 nested subagent journals, which Q4 counts as an exposure, so rotating it is the owner's call and is not done here.
   - **Amended 2026-12-22 (owner, relayed in chat, not quoted):** LP1 and LP3 may use the existing BuildBuddy key. It is a free OSS key and the owner states it holds no private data on the BuildBuddy servers. No new key is created for LP1 or LP3. LP4 deleted the key at the provider; the owner dropped it on 2026-12-22 and it was not run (see the LP4 row). Q4 still applies: the 2026-12-21 LP3 run found this key in 55 nested subagent journals, which Q4 counts as an exposure, so rotating it is the owner's call and is not done here.
   - **D7 item 4 satisfied 2026-12-22 (owner, relayed in chat, not quoted):** a spend cap of USD 5 and one runner are authorised for LP1 and LP3. The runner is the one `scripts/remote-verify.sh` fixes: a BuildBuddy remote runner, Linux x86_64 (`--arch=amd64`), container image `ghcr.io/blyzer/omp-reapi@sha256:375faaa9dc58b46bf367c593fb2c4be3c5ff7b36d5230cc5b00b8c991ac588bf`. The key is the existing free OSS key, not one created for the run in a dedicated organization as item 4 words it; the owner stated that key holds no private data on BuildBuddy's servers. The cap covers LP1 and LP3 only; LP2 and LP4 are not authorised by this answer.

## Implementation gate

This record is accepted (2026-12-15). The slices run in this order:

- **G3-S1, tests only.** N1, N2, N6. No production change. Independent.
- **G3-S2, tests only.** N3, N7, N8. N8 amended D8.3 (2026-12-15, option B).
- **G3-S3, production changes the tests may demand.** N4 (log redaction) and N5 (daemon spawn). Q3 closes the daemon spawn now, so N5 needs no further scheduling decision.
- **G3-S4, live.** LP1 to LP3 as one run under Q5 (spend cap USD 5). LP4 was dropped by the owner on 2026-12-22 and was not run.

On S1 to S3 observed passing and S4 recorded, the owner marks 0047 G3 and C1 DONE in the Acceptance table. Until then `sv_exec_accepted` stays a local developer override and nothing in code or docs may call it evidence of C1 (0047, Local developer override).

## Status in omp

Status: Partially implemented. Accepted 2026-12-15. As of `78527d6410` (2026-12-16): E1 to E6 observed passing; N1, N2, N3 and N6 observed passing (see O8). In code: the marker gate (PR #737) and those tests. Update 2026-12-20 at `c2ebfb06ed`: N4, N5, N7 and N8a observed passing on BuildBuddy (`docs/audits/remote-verification-trial.md`). Refinement 2026-12-21 (`9c9fddb617`, PR #1012): the daemon still inherits nothing from the driver (N5 holds), but the spawner now also sets `OMP_CONFIG_DIR`, `OMP_DATA_DIR`, `OMP_STATE_DIR` and `OMP_CACHE_DIR` from its own resolved roots (`ProjectDaemonDirectories`, `crates/envd/src/child_env.rs`), because a daemon that resolved other roots than its session produced a different sandbox policy digest and the chat silently ran an embedded environment. No `XDG_*` name and no other `OMP_*` name reaches the daemon. Observed locally on macOS: `p6_killed_real_streaming_omp_resumes_durable_prefix_through_cli` fails at 33 s without it and passes in 5.6 s with it; `p7_tui` and `p7_tsp` 27 of 27, the p12, p9 and g3 group 42 of 42, `omp-envd` `child_env` 11 of 11. Not re-observed on BuildBuddy at this head. Not tested: XDG-only roots, a named profile, and a caller that hands the attach an explicit data directory. Live proofs (G3-S4), as of 2026-12-22: LP1 passed (invocation `f6d4363c-e680-4298-a184-fbf45f8c22a3`); LP2 passed on the stored-account path (invocation `6ab814e3-cafc-4538-ba00-cc0ca4bd4aaa`, commit `2bec82a1ab`, on omp2 as `f9361e935b`); LP3 failed and the owner accepted it as a documented exception; LP4 was dropped by the owner (not run, not a pass). Open facts: the daemon environment, returned-log redaction, the Run API runner's key, live grant revocation, the live stored-account path, a remote Environment's authority. Gaps are marked UNVERIFIED where this draft read code and did not run it.

## References

- ADR 0047 (G3, C1, Gate enforcement, `sv_exec_accepted`, Slice B local developer override, Slice C environment finding and its 2026-12-07 fix).
- ADR 0040 Part D.2, F, H and I; amendments 2026-11-05, 2026-11-11 (Gaps 1 to 4, D6) and 2026-11-25.
- ADR 0075 D1 to D13 and S0 to S6; `docs/research/adr-0075-s0-remote-env-placement-transports.md`.
- ADR 0078 (the per-process refresh owner; a stored account's lease comes from this stack).
- ADR 0081 (the delegated route, S3 live runs 2026-12-09 and 2026-12-10, `ResumeSupport::Unsupported` decision).
- ADR 0039 open question 10 (line 919: who holds the forge credentials), ADR 0084 placement 4 (hosted environments).
- Code: `crates/driver/src/{exec_composer,delegated_backend,placement_credentials}.rs`, `crates/driver/src/adw/remote.rs`, `crates/driver/src/remote_build.rs`, `crates/exec-reapi/src/{profile,execute,endpoint}.rs`, `crates/exec/src/{cargo_just,deny}.rs`, `crates/envd/src/{placement,http_egress,lib}.rs`, `crates/envd/src/exthost/spawn.rs`, `crates/app/src/{jobs_cmd,ext_cli/credential}.rs`, `extensions/buildbuddy/`.
- `docs/audits/remote-verification-trial.md`.

## Follow-on work

O8 and L16 were blocked on 0047's G3 record, which this ADR decides. Acceptance is necessary for each and sufficient for neither. Neither changes the default (owner ruling 2026-12-06).

### O8: live kill-and-resume

**Status as of commit `78527d6410` (2026-12-16).** E1 to E6 observed passing. N1, N2, N3 and N6 observed passing (N1 and N3 on the `omp jobs attach` path; N6 is the composition drift guard in `crates/driver/tests/it/adr0085_composition_drift.rs`; attestation `8972ce47ddf6`, 9 of 9, recorded in `8460d432b4`). N4, N5, N7 and N8 have no test on `origin/omp2` and are not recorded as run. LP1 and LP2 passed on 2026-12-22; LP3 failed and was accepted as a documented exception; LP4 (the revoke drill) was dropped by the owner on 2026-12-22 (not run, not a pass). O8 not run. `sv_exec_accepted` is false in user cfg (`~/.o2/config.cfg`); this status does not set it.

Note (2026-12-16): until the commit `fix(app): route the jobs subcommand through the command registry` on branch `fix/jobs-command-routing`, the `omp` binary rejected `omp jobs attach <id>` (`jobs` was missing from `COMMAND_REGISTRY` in `crates/app/src/cli.rs`), so a pass above that names the `omp jobs attach` path was not a run of the binary command unless it was repeated after that commit.

Needed once its S1 to S3 tests pass (0085 is accepted):

1. The owner sets `sv_exec_accepted = true` in user cfg, after E1 to E6 and N1 to N3 and N6 are observed passing, and records it in 0047's Decision record. This ADR sets nothing.
2. Use the REAPI path. Delegated resume is `Unsupported` (0081, 2026-12-07), so kill-and-resume runs only through `ResumeConnection::open` via `omp jobs attach` (`crates/app/src/jobs_cmd.rs:84-105`), which re-resolves the credential. N1 and N3 must cover that attach path.
   Met at `39a4a98d45` (ADR 0085 O8 step 2): N1 and N3 cover the attach path. BuildBuddy invocation `9a7597d0-de2d-478e-8f06-f56d164283ec` (5 of 5 pass). Leak check: invocation `042df483-e01d-40d9-8fde-9c55da200dd9`.
   Step 1 is met once the C1 run passes: E1 to E4 and E6 on `remote-heavy` (`cdebdd68-4e1f-46ce-841e-0765a0312664`), E5 by `check-extensions` on the C1 head, N6 on `remote-test-pkg omp-driver` (`dde0d7d2-d67b-4f08-9fd2-403330cc5f62`). `sv_exec_accepted` and `sv_exec_agent_runs` are `false` in user cfg; the O8 script sets them for the run only and resets them in a finally block.
3. The owner settles ADR 0040 open questions 2 (uploading omp2 source to BuildBuddy Cloud) and 3 (image hosting). G3 does not settle them.
4. A fresh owner authorisation names a spend cap, one runner, and a key created for the run in a dedicated organization. The 2026-12-07 authorisation covered the ADR 0081 S3 runs (2026-12-09, 2026-12-10); 0081 says a re-run needs a new one.
5. The revoke drill (LP4) was dropped by the owner and is not run. The invocation id goes to `docs/audits/remote-verification-trial.md`.

G3 does not give C2 (ADR 0040 Gaps 1 to 4 still need owner acceptance), a remote default, or `sv_exec_agent_runs` on by default.

### L16: 0047 Phase 4 DelegatedBackend remainder

The 0047 Phase 4 line in `docs/adr/TASKS.md` was stale and was rewritten to the list below on 2026-12-15. `DelegatedBackend` exists and is composed (`crates/driver/src/exec_composer.rs:847`), and two live runs passed through it (ADR 0081, 2026-12-09 and 2026-12-10). The remaining work follows 0085's rules:

- **Delegated cancel fallback (steps 4 and 5).** It must not make the host resolve the operator credential (D4). A REAPI-side cancel needs an amendment naming a second credential hop. BuildBuddy's REST API has no cancel endpoint, so `exec_buildbuddy/cancel` returns unsupported (0081, 2026-12-10).
- **`repo_pins` rewrite (step 6).** Pins carry image digests and ids only (D3). No G3 dependency.
- **Stored-account live proof.** LP2. No `buildbuddy` account existed on 2026-12-07; the 2026-12-09 and 2026-12-10 runs used a host stand-in.
- **Delegated resume.** Stays `Unsupported`. Changing it needs its own decision.
- **Delegated backend against a remote Environment** (wanted now, owner 2026-12-07). D9 requires a relay amendment first. Until then `PlacementRefusal::NoAuthority` is the correct result.
- **Agent-started delegate runs.** D7.3: the approval text names runner exposure.

## Process note (2026-12-22)

The LP2 change (commit `2bec82a1ab`, attested and pushed as `f9361e935b` on `omp2`) was partly produced with Python heredocs and `sed -i`, which AGENTS.md prohibits for tracked files. The affected files are `justfile`, `scripts/ci-macos-objective.sh`, `docs/adr/TASKS.md`, this ADR, and the new test `crates/e2e/tests/p9_stored_account_live.rs`. The content was verified by the attestation (`docs/attestations/omp2.jsonl`, invocation 9e8638de-153d-4076-b3ce-03812ce13bbe), but the change was not made through the editing tools. History was not rewritten. Later edits use the editing tools only.

Ledger edits made with the acceptance (2026-12-15): the `TASKS.md` 0047 Phase 4 BLOCKED line is rewritten to the list above, and "a remote credential model" is dropped from 0047's "Still blocked" line. 0047's G3 and C1 stay OPEN in its Acceptance table and move to DONE only once S1 to S3 are observed and S4 is recorded.
