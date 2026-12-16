# 0039-Q6a: auth-broker scope - what it serves, to whom, over which authenticated listener, and whether credentials are leased or proxied

Owner decision 2026-12-15 (relayed by the agent from an owner form, not quoted): every recommendation below was taken as written. This note keeps the evidence; its "recommend" and "requested" wording is the pre-decision text. Nothing here is built.

Read at worktree `docs/adr-ledger-1215` HEAD `7282c4f638`; the v1 page from `origin/main` `7b42994c95` (`git show origin/main:docs/auth-broker-gateway.md`, 396 lines). Read-only: nothing was built or run, so every behavioural claim below is from reading code, not from observing it.

**Assumption.** The text of Q6a is not in the repo (grep for `Q6a` finds nothing; the sibling notes `q10a.md` and `q10b.md` say the same about their questions). I read it as ADR 0039 open question 6 (`0039:910-912`): "Kernel placement K2 ... confirm. Or should workers use a completed auth-broker (v1-style remote credential store)? Should the broker be finished before F3 at all?", turned into a scope. I read "0039-Q12a TLS" as open question 12 (`0039:921-922`: TLS mandatory for every non-loopback listener, including today's plaintext `auth-gateway`) and its implementing slice, R3b's `server_tls` wiring (`0039:766-771`). `/tmp/round3/q12a.md` exists (23 KB, written against the same `7282c4f638` tree). My first draft said it did not; that was wrong. Section "What the broker needs from Q12a" reconciles with it. Q12a's owner sign-off, commit `73fb1ef78d` ("0039 owner signs off questions 10 and 12"), is on the remote-only branch `omp2` and is not an ancestor of HEAD, so I took the TLS-mandatory ruling from Q12a's account and did not check its text.

## Recommendation

1. **Q6: confirm K2; do not port v1's snapshot/lease vault.** "Finishing the broker" means making the daemon that already exists multi-principal and revocable. It is not a second credential protocol. The broker *is* `DaemonHandle`, which already serves `omp.auth.v1.Auth`, `omp.gateway.v1.{Gateway,ForwardProxy}`, `omp.inference.v1.Inference` and `omp.blob.v1.Blob` (`daemon.rs:393-399, 401-481`).
2. **Handout model: proxy-first.** Provider access and refresh tokens stay on the broker host inside in-process sealed leases (`CredentialLease`, `crates/ai/src/auth/lease.rs:155`). Secret bytes leave in exactly two audited operations that `auth.proto` already declares (`auth.proto:7-19`): `MintScopedToken` (at most 5 minutes, one facet, one session, client-direct realtime only) and `RevealCredential` (local CONTROL only). Neither is on the worker path.
3. **Three planes, three listeners.** Gateway plane (inference clients): TLS TCP after Q12a, loopback TCP and UDS before it. Operator plane (credential administration): owner UDS or SSH-forwarded owner UDS only, never a network listener. Extension plane (`omp.creds.*`): in-process or UDS only (`0039:182-183`).
4. **What F3 needs is small:** per-lease, revocable, metered gateway tokens (`0039:462-463, 507, 789`). It does not need the operator plane, usage history, a snapshot API or a refresh keeper. Critical path: S2, S3, S5, S6, S7, S8 (S8 waits on Q12a). S1, S4, S9, S10 are off it.
5. **Two defects exist today and must be fixed before Q12a lifts the loopback bound:** any bearer holder can administer credentials (F3), and `MintScopedToken` trusts a client-claimed session id (F4). They are contained today only because TCP is loopback-only (`daemon.rs:431-433`). Lifting that bound without S2-S4 would make the posture worse than v1's, which at least left transport to the operator (`v1:9`).

## Findings (what the code does today)

**F1. `auth-broker` is an operator CLI plus a placeholder `serve`.**
- `serve` starts `DaemonHandle` on a local endpoint with `DaemonConfig::local` and no bearer (`auth_broker_cmd.rs:63-68`).
- `token` writes `auth-broker.token` (`:93-108`) but nothing reads it. The daemon reads only the path passed to `DaemonConfig::tcp` (`daemon.rs:92-96`), and the caller I found passes `auth-gateway.token` (`auth_gateway_cmd.rs:57`).
- `status` opens the store and prints "healthy: N credential(s), bearer token ready" (`:501-510`) without contacting any listener.
- `login`, `logout`, `import`, `list` act on the local `credentials.db` directly (`:74-84, 227-316`). Only `login --via` crosses machines, over native SSH with a callback-port forward (`:110-188`).
- `migrate` rotates store keys (`:490-499`). v1's `migrate --from-local` uploaded credentials to a remote broker (`v1:68`). v2 has the ingress RPCs `PutApiKey` and `ImportOAuth` (`auth.proto:55-62`) and a driver client for them (`driver/src/auth_backend.rs:966, 985`) but no CLI caller.

**F2. One tonic assembly, two arms, same five services.**
- UDS arm: no authentication; the 0600 socket is the authenticator (`daemon.rs:401-428`).
- TCP arm: loopback only (`:431-433`), checked only after the blob store opens and the device key is generated (`:373-388`), so a refused bind still leaves those side effects (Q12a §2.5); every service sits behind one `BearerAuth` (constant-time compare, one token, file re-read every 250 ms; `:234-256, 274-300, 429-481`).
- `auth-gateway serve` refuses a non-loopback bind before binding or writing a token (`auth_gateway_cmd.rs:28-47, 54-57`; tests `:251-272`).

**F3. One shared bearer is full credential administration.**
- The interceptor identifies nobody: it returns the request or `UNAUTHENTICATED` and inserts nothing (`daemon.rs:239-255`).
- Every `Auth` RPC sits behind it: `put_api_key` `serve/src/auth.rs:564`, `refresh_credential` `:605`, `delete_credential` `:636`, `put_aws_credential` `:754`, `import_o_auth` `:790`, `disable_credential` `:827`, `enable_credential` `:847`.
- So a worker or container given the gateway token to run inference could also delete or replace the owner's credentials. Today that is bounded by loopback plus a 0600 token file (same-user trust).

**F4. `MintScopedToken` trusts the caller's session id.**
- The server picks the first enabled account for the provider (`serve/src/auth.rs:1028-1037`), sets `caller_principal` from `request.session_id` (`:1059`), `extension` to the constant `"auth-rpc"` (`:1058`), `host_generation` to 0 and `session_generation` and `request_id` to digests of client-supplied strings (`:1062-1064`).
- Any token holder can mint for any provider, facet and session id. Expiry is capped at 300 s and at the credential's own expiry (`:1044-1050`).

**F5. `RevealCredential` is dead on the daemon listeners, which is correct, but accidentally so.** The handler needs an `AuthenticatedRevealContext` that only a server-side interceptor can insert (`serve/src/auth.rs:95-173`). The daemon's interceptor never does. This must become structural on TCP (S3), not an accident of an unwired interceptor.

**F6. TLS and device authentication exist as parts and are unwired.**
- `server_tls` and `client_tls` (`crates/rpc/src/tls.rs`) have no caller (grep over `crates`; `0039:24, 890` agree).
- `device_auth.rs` has Ed25519 sign/verify and a pairing code, but nothing verifies a signature on the server. Its only caller is daemon start-up, which generates `<data>/device.key` and logs a pairing code (`daemon.rs:374-388`).
- `DeviceKey::generate_at` creates the key file with no owner-only mode (`device_auth.rs:50-74`; no `mode(` or `set_permissions` anywhere in the file), unlike `write_owner_only` (`auth_broker_cmd.rs:522-536`: 0600, `create_new`, rename). Under a normal umask the private seed is group/world-readable. I did not observe the resulting mode, only the absence of code that sets it.
- The module doc says "raw 64-byte" at `~/.o2/device.key` (`:4-5`), but the code writes PKCS#8 under the data dir (`:52-68`).
- In ADR 0039 the device is the *client* (host keeps `devices.toml` of enrolled public keys, `0039:225-231`), so a daemon generating its own "device key for remote enrollment" is at best premature. Semantics belong to R3b/Q12a; the file mode is a defect now.

**F7. The client side cannot present credentials to a bearer-protected TCP daemon.**
- `LocalEndpoint::connect` dials `http://{addr}` with no interceptor (`endpoint.rs:64-75`); `connect_inference_gateway` adds a Hello and nothing else (`:81-111`).
- Production code that attaches `authorization`: `auth_gateway_cmd::authenticated` (status/check only, `:183-190`) and, unbound, `GatewayCredentialSecretControlFactory` (`driver/src/auth_backend.rs:870-889`). `gateway_credential_secret_control_factory` (`:664-677`, passes `None`) has no caller; the only caller of `gateway_credential_control_factory` is the test `crates/driver/tests/it/gateway_credential_authority.rs:52`, which passes `Some(token)` (`crates/driver/tests/it/gateway_credential_authority.rs`).
- `KernelOptions.gateway` is a bare `Channel` (`kernel.rs:185-186`) used at about four client-construction sites (`driver/src/bridges.rs:62`, `headless/gateway.rs:48`, `auth_backend.rs:699`, `omp_rpc::handshake` via `endpoint.rs:93`) plus `envd/src/search_backend.rs:52`.
- I did not read how the TCP tests at `chat_cmd.rs:1668-1771` authenticate. Net: `omp chat --gateway` works over a UDS; over TCP I found nothing in the production path that sends the token.

**F8. Gateway mode drops local authority, and in-process children do not inherit the gateway.**
- Behind a gateway, `production_stack()` and `live_catalog()` are `None` (`kernel.rs:2349-2369`), and `bind_placement` (ADR 0075 S4) runs only in the `Ok(stack)` arm (`:2985-2996`). A K2 worker's credential placement therefore refuses with `PLACEMENT_UNAVAILABLE` (0075 D8 `:51`, S4 `:169`).
- Children are built by `kernel_options()` with `shared_auth` and otherwise `KernelOptions::default()` (`subagent/spawn.rs:781-796`), that is `gateway: None`. The parent's `shared_auth` is `None` behind a gateway (`kernel.rs:2935-2941`). So a child of a gateway-mode session takes the local arm at `:2906-2930` and composes provider inference from local credentials or env keys, outside the lease token, metering and revocation. `workpool_runtime.rs:342-353` and `revive.rs:291-300` build options the same way.
- Inferred from reading, not observed.

**F9. Usage and metering are not keyed by principal.** `GetUsageHistory` and `GetClientUsage` return `FAILED_PRECONDITION` (`serve/src/auth.rs:960-984`). Attribution headers (`x-omp-install-id`, app, hostname) are client-claimed and built client-side (`crates/ai/src/auth/attribution.rs`), with no server-side consumer outside tests. `auth.proto:33-35` says the gateway meters every turn server-side; I did not find where that lands (see Not verified).

**F10. Refresh safety is already merged.** ADR 0078 S1 (owner token), S3 (one disable rule) and S4 (at-most-once send) are merged (`0078:40-43`). A "single broker daemon" appears there only as a rejected way to get cross-process refresh safety (`:28`). A broker process sharing `credentials.db` with local `omp chat` processes needs no new refresh code. The keeper (AUTH-05) is gated on measurement and stays optional (`docs/research/gateway-capabilities/05b-authentication-and-credential-lifecycle.md:80-91`).

**F11. v1's model, for contrast.**
- Broker = canonical vault and sole refresher. "Direct broker clients are trusted: snapshots expose OAuth access tokens and stored API keys, but never the real OAuth refresh token" (`v1:3`; the refresh token is replaced by a sentinel, `v1:43`).
- Gateway = forward proxy with per-client SHA-256-digest tokens limited to models and account pools, the file re-read every 10 s (`v1:166-190`).
- Transport security delegated to the operator (`v1:9`).
- v2 already dropped client-reported usage (`auth.proto:33-35`) and declared that routine inference auth stays inside the gateway process (`auth.proto:7-19`).

## What the broker must serve, and to whom

| Class | Who | Surface | Identity | Listener |
|---|---|---|---|---|
| inference | fleet worker lease, `omp chat --gateway`, containers | `Gateway.Hello`, `Inference.*`, `ForwardProxy.Forward`, `Blob.*`; `Auth.MintScopedToken` only with a facet grant; `Auth.ListCredentials`/`GetUsage` (metadata only) only with an explicit `credentials.read` grant | per-client or per-lease token (S2, S7) | TLS TCP (S8), loopback TCP, UDS |
| operator | the owner | whole `Auth` service except `RevealCredential` on TCP | owner via UDS or SSH-forwarded UDS | UDS, SSH-forwarded UDS. Never a network listener (`0039:255`: `admin` is local only, never grantable) |
| extension host | `omp.creds.*` CONTROL | `Reveal`, `MintScoped`, `Store`, ... | server-inserted `AuthenticatedRevealContext` | in-process or UDS only (`0039:182-183`) |
| fleet worker (device) | the worker process itself | fleet `Join` stream (F3). Not a broker concern | device key, `worker` scope (`0039:254`) | TLS TCP |

Blob note: the inference class needs `Blob` because requests carry media by digest (`daemon.rs:49-63`). Blobs are content-addressed, so a digest is a capability; per-client blob isolation is not proposed here (see Not verified).

## Credential handout: lease or proxy

| Option | What leaves the broker host | Verdict |
|---|---|---|
| **P. Proxy (recommended)** | Nothing. Inference runs on the broker host; the worker gets response chunks (the `NativeChunk` schema has no header map, `gateway_rpc.rs:45-50`). | Matches K2 (`0039:149-151`), B6 "no provider credentials or refresh tokens reach workers" (`:422`), Part C rule 4 (`:507`), the `auth.proto` header, and the code that exists. |
| L1. Snapshot lease (v1) | Access tokens and stored API keys to "trusted" clients. | Reject for workers. A worker runs hostile repository input in a sandbox (`0039:423`). A leaked access token cannot be recalled before it expires; a gateway token can be revoked on the next call (`:462`). Budget and metering need the broker in the path. v1's premise (trusted clients) is the opposite of fleet workers. Reopen only for owner-owned laptops if proxy latency is measured to matter. |
| L2. Scoped token per use | A provider-scoped token, at most 5 min, one facet, one session. | Keep exactly as declared: client-direct realtime only. Not a default path. |
| L3. Placement proxy for worker egress | HTTP requests executed on the broker host under the 0075 grant. | Defer (D4). On a worker, extension credential placement refuses with `PLACEMENT_UNAVAILABLE` (F8). |

Cost of the recommendation: the broker becomes the inference hot path (latency, availability, the 64 MiB per-message bound, `daemon.rs:49-63`). None of that is measured.

## Listener and authentication (depends on Q12a)

| Listener | Authenticator | Classes | State |
|---|---|---|---|
| owner UDS | filesystem 0600 | operator, inference, extension | exists |
| SSH-forwarded owner UDS (0039 A5, R3a) | SSH key, principal = owner | operator (and inference for a loopback worker) | R3a, not this scope |
| loopback TCP | token table (S2) | inference; operator only for the legacy token | exists as one token |
| TLS TCP, non-loopback | token over TLS; optional mTLS peer certificate mapped to a client | inference only | Q12a + S8 |

**Identity model (S2).** Replace the single `BearerAuth` token with a table keyed by token digest. The interceptor resolves a digest to a `ClientContext{client_id, class, grants, expires_at, lease_id?}` and inserts it into request extensions; handlers read identity only from there, never from request fields. This is the `AuthenticatedRevealContext` pattern (`serve/src/auth.rs:95-173`) and the 0039 A3 rule ("identity lives only in server-inserted request extensions", `0039:235-237, 503-504`). The record is `{client_id, token_sha256, class, expires_at, lease_id?, providers[], models[], facets[], budget?}` in an owner-only, atomically written file under the data dir, hot-reloaded on the existing 250 ms poll. An unknown field rejects the file (v1 parity, `v1:190`). The legacy `auth-gateway.token` becomes one entry, `owner-legacy`. It keeps today's full surface on loopback and never gets operator class off loopback.

**Per-lease tokens (S7)** are issued and revoked in-process by the coordinator (in K2 the gateway is the coordinator's own daemon, `0039:149-151`), so there is no remote "mint lease" RPC to defend. A worker obtains its token over the already authenticated fleet `Join` stream (F3, not this scope).

**What the broker needs from Q12a.**
- C1. A TLS acceptor owned by `omp-rpc` (`tokio-rustls`, feeding `serve_with_incoming`), wired into the `start_rpc` TCP arm from `--tls-cert/--tls-key[/--client-ca]` (`0039:770`). Not tonic's `server_tls`: tonic's config exposes no TLS exporter, so the ADR 0039 A3 device challenge cannot be built on it (Q12a §2.3, §3.2). Tonic `tls-ring` end to end is still unverified (`0039:890-891`).
- C2. Non-loopback plaintext becomes a startup error for the gateway too (`0039:195-196, 770-771`). This replaces `AuthGatewayError::NonLoopbackBind` and `DaemonError::NonLoopbackTcp` (`daemon.rs:184-190`). Their tests (`auth_gateway_cmd.rs:230-289`, `daemon.rs:599-617`) change meaning rather than disappear.
- C3. `client_tls` (CA, domain, optional identity) reachable from the `--gateway` endpoint, which S5 consumes.
- C4. One loopback TLS test fixture. ADR 0075 S4's tests already use a loopback TLS server (`crates/envd/src/placement_tests.rs`; the `rcgen`/`tokio-rustls` dev-dependencies are provisional, `0075:168`). The broker's e2e should reuse it, not add another.
- C5. Peer-certificate access in request extensions, only if mTLS is offered (verify `Request::peer_certs()`).
- Not needed from Q12a for this class: device pairing and challenge. ADR 0039 A3 keeps the bearer file for inference-gateway clients (`0039:239-240`), and Q12a §4.3 confirms the challenge is R3b, not a Q12a prerequisite. The gateway token rides on the TLS channel. Q12a §4.2 (host-key pinning in place of the certificate fingerprint) changes R3b enrolment only. A co-located terminating proxy (Q12a T3: loopback omp listener, explicit `--behind-proxy`) would also carry a bearer unchanged, because a bearer does not use the exporter.

S2 to S7 land and test on loopback and UDS with no Q12a. Only S8 and the TLS half of S5 wait.

## Decisions requested from the owner

- **D1. Handout model = proxy-first; v1 snapshot lease not ported.** Alternative: port v1's snapshot for owner-owned laptops. Recommend no; reopen on a measured latency problem.
- **D2. Operator plane = SSH-only, no remote admin listener** (consistent with `0039:255`). Remote operation is `omp auth-broker <cmd> --via <alias>`, generalising `login --via` (S9).
- **D3. Fate of `auth-broker.token` and `auth-broker serve`.** Nothing reads the token and `serve` is `auth-gateway serve` on a UDS. Recommend a clean cutover: delete `token`, make `serve` a deprecated alias of `omp serve` when R3b lands. The alternative is to keep both until then; that keeps a CLI that implies a bearer-protected broker which does not exist.
- **D4. Worker egress placement.** Accept `PLACEMENT_UNAVAILABLE` on K2 workers for now (`0075:51`); a placement proxy is a later slice with its own ADR amendment.
- **D5. Token table semantics.** Digest-only storage, hot reload, default lease TTL, allow-lists by provider and model; account pins stay broker-side. This is v1's `clients` file (`v1:166-190`) narrowed.
- **D6. The legacy token keeps full surface on loopback** (today's behaviour) and is refused operator class off loopback. Recommend yes.

## Implementation slices (one PR each; S2-S4 inert for today's single-token users)

Per the repo ledger rule, each slice's PR updates `docs/adr/0039-*.md` "Status in omp", its `docs/adr/STATUS.md` row and its `docs/adr/TASKS.md` line.

**S0. Prerequisite, owned by Q12a: S1 loopback predicate, S2 TLS acceptor, S3 gateway wiring.** Not my slices; S8 depends on them. Q12a S1 matters here because the daemon refuses a non-loopback bind only after opening the blob store and generating the device key (`daemon.rs:373-388`, before the check at `:431-433`).

**S1. Device key hygiene, [REQUIRED]; this is Q12a S4, one change, not a second slice.** `crates/rpc`, `crates/app`. Create `device.key` owner-only (0600, `create_new`, rename, as `write_owner_only`); correct the module doc; make `auth-broker status` stop claiming "healthy" for a store-open (it probes nothing). No behaviour change otherwise.
- `device_key_file_is_owner_only` (unix; mode & 0o077 == 0 after generate and after reload)
- `device_key_reload_keeps_the_same_public_key`
- `broker_status_reports_store_state_without_claiming_a_listener`

**S2. Principal table and principal-inserting interceptor.** `crates/serve` (new `identity` module), `crates/app` (`daemon.rs`). Depends: none. Inert: only the legacy entry exists. The Hello gains capability `gateway.client-identity.v1` so a client can refuse an older server off loopback.
- `table_stores_only_token_digests` (file bytes never contain the raw token)
- `unknown_expired_or_revoked_token_is_unauthenticated`
- `client_context_comes_only_from_the_interceptor` (an `x-omp-client` metadata header is ignored; no extension means the handler sees none)
- `reload_applies_within_one_poll_and_a_malformed_file_keeps_the_previous_table`
- `unknown_field_in_the_clients_file_rejects_the_file`
- `legacy_token_maps_to_one_owner_client_and_status_codes_are_unchanged` (golden over all five services; extends `bearer_auth_rejects_bad_tokens_and_observes_rotation`, `daemon.rs:636`)

**S3. Per-class RPC policy; `RevealCredential` unreachable on TCP.** `crates/serve`, `crates/app`. Depends: S2. Inert: legacy client is allowed everything on loopback except Reveal, which was already dead (F5). Implementation note, to verify in the PR: a tonic `Interceptor` runs outside the generated server and may not see the method, so per-method policy likely needs a tower layer on the request path.
- `every_auth_rpc_has_an_explicit_class_policy` (exhaustive over the generated service descriptor; a new RPC fails until classified)
- `inference_client_cannot_reach_credential_administration` (every administration RPC returns `PERMISSION_DENIED`; `credentials.db` and account state unchanged)
- `reveal_is_not_registered_on_any_tcp_listener` (including for the legacy and operator clients)
- `denial_log_names_client_and_method_but_never_the_token`
- `legacy_owner_client_on_loopback_keeps_its_current_surface`

**S4. Server-derived principal for `MintScopedToken`.** `crates/serve`. Depends: S2, S3. Fixes F4: `caller_principal` and `extension` come from `ClientContext`, the facet must be in the client's grant, `request.session_id` becomes an opaque binding scoped under the client. No production caller exists today (F7), so no migration.
- `minted_token_is_bound_to_the_authenticated_client_not_the_claimed_session`
- `two_clients_claiming_one_session_id_get_distinct_grants`
- `facet_outside_the_clients_grant_is_refused`
- `expiry_is_the_minimum_of_300s_credential_expiry_and_client_expiry`
- `replay_is_idempotent_per_client_provider_facet_session`

**S5. Client credentials on `--gateway`.** `crates/app` (`endpoint.rs`), `crates/driver` (the four to five construction sites in F7), `crates/rpc`. Depends: S2 (server accepts); the TLS half depends on Q12a (C3). Carry the bearer to every client built on the channel, not only Hello, by one wrapper type instead of per-site patches. The client mirrors the server refusal: non-loopback plaintext is refused before connecting, and a gateway lacking `gateway.client-identity.v1` is refused off loopback.
- `gateway_endpoint_attaches_the_bearer_on_every_service_client` (a spy server records `authorization` for Hello, Inference, Auth, Blob and search; a missed site fails)
- `token_is_sensitive_in_debug_and_trace_output` (extends `bearer_metadata_is_sensitive_and_does_not_debug_the_token`, `auth_gateway_cmd.rs:222`)
- `non_loopback_plaintext_gateway_endpoint_is_refused_before_connect`
- `older_gateway_without_the_identity_capability_is_refused_off_loopback`
- e2e `chat_gateway_over_loopback_tcp_completes_a_turn_with_a_token`
- (gated on Q12a) `tls_gateway_endpoint_uses_client_tls_with_ca_and_domain`

**S6. Gateway-mode children inherit the gateway (K2 correctness).** `crates/driver` (`subagent/spawn.rs`, `revive.rs`, `workpool_runtime.rs`, `headless/gateway.rs`). Depends: S5, so the inherited channel carries the token. A child of a gateway-mode session gets the parent's credentialed channel and may never compose a local production stack. Needs an accessor to hand out the channel (whether `GatewayInference` exposes one was not checked).
- `child_of_a_gateway_session_uses_the_parent_gateway_channel`
- `gateway_session_child_never_opens_a_local_credential_store` (zero store opens; no `credentials.db` appears in the worker data dir)
- `gateway_session_child_ignores_environment_provider_keys`

**S7. Per-lease gateway tokens.** `crates/serve`, `crates/app`. Depends: S2, S3 (S5 for the e2e). An in-process `GatewayTokens::{issue, revoke, revoke_lease}` with TTL, provider and model allow-lists, a budget ceiling and a meter keyed by `client_id`. A revoked or expired token cancels its open streams. This is what F3 calls (`0039:789`); it has no RPC or CLI until then.
- `issue_returns_the_secret_once_and_stores_only_its_digest`
- `revoke_by_lease_id_refuses_the_next_call`
- `revocation_cancels_an_open_inference_stream_within_one_heartbeat` (partition rule, `0039:461-463`)
- `ttl_expiry_refuses_without_an_explicit_revoke`
- `model_outside_the_allow_list_is_refused_before_any_credential_lease` (zero lease acquisitions; v1 parity, `v1:184`)
- `budget_exhaustion_refuses_new_turns_and_names_the_client`
- `meter_is_keyed_by_client_id` (see Not verified for where the existing per-turn metering lives)
- e2e P17-a, P17-b, P17-d below

**S8. Non-loopback enablement behind TLS.** `crates/app`, `crates/rpc`, `crates/serve`. Depends: S0 (= Q12a S1-S3, below), S2, S3, S7. `auth-gateway serve --tls-cert/--tls-key[/--client-ca]` replaces the loopback-only guard; non-loopback without TLS is a startup error; operator class is never granted to a non-loopback connection, including to the legacy token.
- `non_loopback_gateway_without_tls_is_a_startup_error`
- `tls_gateway_refuses_a_plaintext_client`
- `token_is_accepted_only_over_tls_off_loopback`
- `operator_class_is_never_granted_to_a_non_loopback_connection_even_for_the_legacy_token`
- (if mTLS is offered) `mtls_gateway_refuses_a_client_without_a_certificate_from_the_client_ca`
- e2e P17-c

**S9. Operator plane over SSH (optional, parallel).** `crates/app`. Depends: none. `omp auth-broker list|status|logout|import --via <alias>` runs the remote CLI over an SSH exec channel, as `login --via` does (`auth_broker_cmd.rs:110-188`), with its `--dry-run` precedent (`:114-121`).
- `via_list_runs_the_remote_cli_and_prints_remote_accounts`
- `via_status_probes_the_remote_store_not_the_local_one`
- `via_never_puts_secrets_in_argv`
- `via_dry_run_prints_the_ssh_command`

**S10. Usage and health parity (optional).** `crates/serve`. Depends: S7. Implements `GetClientUsage` keyed by `client_id` and decides whether `GetUsageHistory` gets a store (the stub says the account-state store cannot back it, `serve/src/auth.rs:971-974`). Needs an owner decision on the store before it is a slice.
- `client_usage_is_keyed_by_the_authenticated_client_id`
- `usage_history_survives_a_daemon_restart`

**Not proposed:** a refresh keeper (AUTH-05, measurement-gated); a remote admin listener; v1's snapshot/SSE API; a worker placement proxy; WebAuthn or browser clients; broker high availability.

## Proof P17 (new `crates/e2e/tests/p17_auth_broker_gateway.rs`, recipe `e2e-p17`, added to `just e2e` and CI like P11-P16, `0039:794-795`)

A stub provider returns a unique secret marker as its "access token", counts requests, and records the client principal.
- **P17-a** (loopback TCP): two clients. A completes a turn; A calling any administration RPC is denied and the store is unchanged; B's token is revoked mid-stream, the stream ends within one heartbeat, and the stub sees no further request from B.
- **P17-b** `no_provider_secret_bytes_cross_to_the_worker`: record every byte the worker-side client receives across a full turn and a child turn; neither the access-token nor the refresh-token marker appears. This is the proxy-first claim made executable.
- **P17-c** (gated on Q12a): the same under loopback TLS; a plaintext client is refused, a token over TLS is accepted.
- **P17-d** (K2): a worker kernel with `--gateway` and one subagent child; the child's inference reaches the stub only through the gateway with the lease principal, no local credential store is opened, and revocation stops the child too.

## What a hostile reviewer will say, and my answer

- *"v1 clients ran inference locally; a proxy adds a hop and makes the coordinator the bottleneck."* True, and not measured. K2 already chose central credentials (`0039:149-151`). `MintScopedToken` covers the realtime case that needs a direct path. D1 names the reopen trigger.
- *"A bearer over TLS is replayable."* Yes. Mitigations: short lease TTL, revocation on the next call, digest-only storage, class limited to inference, optional mTLS binding. Device-key challenge stays with the fleet protocol (`0039:232-234`); stacking it on every inference call would not buy more than lease-bound revocation.
- *"Just hand workers short-lived access tokens."* That is L1: the token works until it expires whatever we do, and metering and budgets would be client-side. The ADR says workers hold no provider credentials (`0039:422, 507`).
- *"The legacy token still gives full admin to any local process holding it."* Same as today (0600 file, same-user trust), and refused operator class off loopback (D6). S3 makes that a policy, not an accident.
- *"Per-client allow-lists duplicate catalog policy."* They are v1's `clients` semantics (`v1:166-190`) and narrower: providers and models only; account pins stay broker-side.
- *"Why SSH for the operator?"* It is the existing authenticator (A5, `login --via`), adds no listener and no scope, and keeps credential administration off the network entirely (`0039:255`).
- *"S6 and S1 are not about the broker."* S6 is K2 correctness: without it the broker's revocation and metering can be bypassed by a subagent. S1 is a private-key mode defect in code the daemon runs at every start.

## Not verified

- Whether per-method policy needs a tower layer rather than a tonic `Interceptor` (S3), and whether `Request::peer_certs()` is available with `tls-ring` (C5).
- Where per-turn metering lands. `auth.proto:33-35` says the gateway meters every turn; I did not read `crates/serve/src/inference.rs` or find a store keyed by anything. S7's meter may reuse it or add one.
- `crates/driver/src/headless/gateway.rs` (367 lines) was not read in full, so whether `GatewayInference` can hand out its channel for S6 is open.
- How `chat_cmd.rs:1668-1771` authenticates its TCP gateway tests (F7), and whether `omp_rpc::handshake` attaches metadata (I grepped `crates/app`, `crates/rpc` and `crates/driver/src/headless` for an `authorization` insert and found only `auth_gateway_cmd.rs:188`; `auth_backend.rs` is the one other site, found separately).
- Per-client Blob isolation: with digests as capabilities, a client that learns a digest can read it. Not analysed.
- The resulting file mode of `device.key` (F6) and the F8 child behaviour: both are read from code, not run. No macOS or Linux runtime behaviour was observed.
- Whether this branch carries a copy of the v1 page `docs/auth-broker-gateway.md`; it describes HTTP `/v1` endpoints that v2 replaced with gRPC, so S5/S8 should carry a v2 operator page.
