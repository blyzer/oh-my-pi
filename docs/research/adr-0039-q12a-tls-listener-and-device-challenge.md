# 0039-Q12a: TLS listener for non-loopback binds, loopback-check hardening, device challenge behind a TLS proxy

Owner decision 2026-12-15 (relayed by the agent from an owner form, not quoted): every recommendation below was taken as written. This note keeps the evidence; its "recommend" and "requested" wording is the pre-decision text. Nothing here is built.

Answer to the open item recorded by commit `73fb1ef78d` (ADR 0039 "Owner answers (2026-12-15)", item 12; TASKS.md "OPEN 0039-Q12a").
Evidence base: working tree at `7282c4f638`. `git diff fdcd9e8c18 HEAD` is empty for `crates/rpc`, `crates/app/src/daemon.rs`, `crates/app/src/auth_gateway_cmd.rs`, `crates/serve` and `Cargo.toml`, so these are the same bytes as the pinned `origin/omp2` evidence commit.
Tags: [verified] = read in code or checked by a scratch program; [recommend] = design judgment for the owner; [unverified] = not checked.
Nothing was built, and no repo test was run. The only program run was a 30-line scratch `rustc` check of `SocketAddr` loopback semantics.

## 1. Short answer

1. **TLS listener.** [recommend] Build it in `omp-rpc` as an own `tokio-rustls` acceptor that feeds `serve_with_incoming`. Do **not** use tonic's `Server::tls_config`, which is what `tls.rs::server_tls` targets today. Tonic hides the rustls connection, so the TLS exporter that ADR 0039 A3 signs into the device challenge cannot be read through it [verified, §2.3]. No new third-party crate is needed: `rustls`, `tokio-rustls` and `rcgen` (dev-only) are already workspace dependencies [verified, §2.4].
2. **Loopback check.** [verified] It is correct and fails closed today. There are no over-permit cases among the 12 addresses I probed. What is weak is structure and tests: three independent checks, the daemon-level refusal has no test, the refusal runs after side effects, and the IPv4-mapped IPv6 behaviour is unpinned. Fix those in a no-behaviour-change slice **before** adding the TLS path, because TLS turns this predicate from "refuse" into "decide which listeners need a certificate".
3. **Device challenge behind a TLS proxy.** [verified] No challenge protocol exists in code, only sign/verify primitives. So the proxy question is still a design decision, not a bug. [recommend] The ADR transcript `nonce ‖ TLS exporter ‖ host fingerprint` fails closed behind a terminating proxy. Support three named topologies (direct TLS, L4 passthrough, co-located terminating proxy on a loopback listener). Replace "TLS certificate fingerprint" with a pinned **host-key fingerprint** in the transcript, and put the binding mode inside the signed bytes. §4 has the details. This amends ADR A3 step 1 and needs owner confirmation.

## 2. Evidence: what exists today

### 2.1 TLS builders have no caller

- `crates/rpc/src/tls.rs` (51 lines): `TlsConfig{cert,key,client_ca}`, `server_tls()` returning tonic `ServerTlsConfig` (mTLS when `client_ca` is set, with `client_auth_optional(false)`), and `client_tls(ca, domain, identity)`. It has **0 tests**. [verified]
- Re-exported at `crates/rpc/src/lib.rs`: `pub use tls::{TlsConfig, client_tls, server_tls}`. A repo-wide grep finds no caller outside `rpc`. [verified]
- `Error::Tls(Str)` is never constructed in production. Its only use is the canary test in `lib.rs`. [verified]
- The `lib.rs` module doc still says `omp gateway serve` "exposes the same services over TCP with mutual TLS". No such command or behaviour exists. The only TCP gRPC command is `omp auth-gateway serve`. [verified]
- Clients cannot do TLS either. `LocalEndpoint::connect` builds `http://{address}` (`crates/app/src/endpoint.rs:69`) and never calls `client_tls`. `auth-gateway status|check` call `ensure_loopback_bind` first (`auth_gateway_cmd.rs:86,90`), so they refuse non-loopback for the same reason as `serve`. [verified]

### 2.2 The only TCP gRPC listener

- `DaemonConfig::tcp(addr, bearer_file)` is called in one place, `auth_gateway_cmd.rs:57`. [verified]
- `auth_broker_cmd.rs:64` calls `DaemonConfig::local(endpoint)`. A TCP endpoint there has no bearer file, so it ends in `DaemonError::UnauthenticatedTcp` (`daemon.rs:430`). [verified]
- Session control is **UDS only** today. `crates/driver/src/session_wire.rs:~338` `owner_identity` inserts a `ControlContext` for the owner socket. No TCP interceptor builds a `ControlContext`. Every other `ControlContext::new` is test code. [verified]
- So ADR item 12's "session control, gateway, worker" lists three listener classes, but exactly **one** exists. `browser_relay` is a second TCP listener, but it is HTTP/CDP and loopback-only by its own check (§2.5).
- `daemon.rs:416` (UDS branch) and `daemon.rs:468` (TCP branch) are separate `Server::builder()` assemblies. Neither calls `.tls_config(..)`. The TCP branch binds with `TcpListener::bind(address)` at `:434` and wraps all five services in `InterceptedService` with `bearer_interceptor` (`:446-465`). The bearer compare is constant-time (`omp_core::ct_eq`). [verified]

### 2.3 Why tonic's TLS config cannot carry the exporter binding

- Tonic 0.14.6 `ServerTlsConfig` exposes only `identity`, `client_ca_root`, `client_auth_optional`, `ignore_client_order`, `use_key_log` and `timeout` (`transport/server/tls.rs`). It pushes `ALPN_H2` itself. [verified]
- The only per-connection TLS data it puts in request extensions is `TlsConnectInfo{peer_certs}` (`transport/server/conn.rs:133-153`). There is no `export_keying_material`. [verified]
- Consequence: the ADR 0039 A3 challenge (`nonce ‖ TLS exporter ‖ …`) is **not implementable** over `server_tls()`. It needs the rustls `ServerConnection`, which means an acceptor we own plus a `tonic::transport::server::Connected` wrapper that carries the exporter value into request extensions. [recommend]
- ADR "Not verified" already says "nothing calls" the builders. It does not mention the exporter limitation. [verified]

### 2.4 Dependencies

- Workspace `Cargo.toml`: `rcgen = 0.13 (pem, ring)` at :232, `rustls 0.23 (ring, std, tls12)` at :233, `tokio-rustls 0.26 (ring, tls12)` at :263, `tonic 0.14.6 (tls-ring)` at :268. [verified]
- `rcgen` is used only as a **dev-dependency**: `crates/envd/Cargo.toml:139` and `crates/e2e/Cargo.toml:66`. Its three uses are `rcgen::generate_simple_self_signed(vec!["127.0.0.1"])` feeding a `rustls::ServerConfig` in `envd/src/placement_tests.rs:56`, `e2e/tests/p9_credential_placement.rs:114` and `e2e/tests/p9_hot_reload_devices.rs:156`. A working loopback-TLS test seam therefore already exists. [verified]
- `omp-rpc` currently depends on neither `rustls` nor `tokio-rustls` (`crates/rpc/Cargo.toml`), only on `tonic` and `ring`. The slice adds two existing workspace deps and one dev-dep. [verified]
- ADR "Risks" says `rcgen` "would be a new dependency that must defend its seat". It is already in the lockfile as a dev-dependency, so the test-only seat is defended. [recommend] Keep it dev-only: operators supply PEMs, which matches `TlsConfig`. A runtime self-signed generator would need client-side pinning UX and is out of scope for Q12a.
- `rustls` has `tls12` enabled workspace-wide, so a TLS-1.3-only listener must be requested explicitly with `ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])`. [recommend] Also pass the ring provider explicitly instead of relying on a process-global default. [unverified: API shape against rustls 0.23.x. Confirm at slice start.]

### 2.4a Device key code and its mismatches with the ADR

- `device_auth.rs` offers `DeviceKey::{sign_challenge, verify, pairing_code}`, `load_or_generate`, and 4 tests (round trip, reload, code length, bad signature). Nothing else. There is no nonce, exporter, token, revocation or grant store. `DeviceAuthError::SignatureMismatch` is never constructed. [verified]
- `daemon.rs:375-387` generates `<data_dir>/device.key` for **every** daemon start (UDS included) and logs `pairing_code` at info level. Nothing consumes either. [verified]
- Mismatch with ADR A3: the ADR specifies a one-time 128-bit pairing code with a 5-minute TTL plus an HMAC. The code is instead the Crockford encoding of the first **10 bytes of the public key**. That is 80 bits of non-secret, permanent data, so it cannot authorize enrolment. [verified] Do not build enrolment on it.
- Hygiene defects, independent of Q12a but they sit under this surface:
  - `generate_at` (`device_auth.rs:50-71`) creates the private key file with `OpenOptions::new().write().create().truncate()`. There is no `mode(0o600)`. It is created at umask default (typically 0644), then renamed, with no `sync_all`. The repo already has an owner-only atomic writer, `auth_broker_cmd::write_owner_only` (`auth_broker_cmd.rs:522`, `mode(0o600)`, `create_new`, `sync_all`, rename). [verified]
  - Stale docs at `device_auth.rs:4-6`: "persisted to `~/.o2/device.key` (raw 64-byte … seed followed by public key)". The code persists PKCS#8 DER under the caller-supplied path. [verified]
  - `load_or_generate` uses `path.exists()` then generates. A concurrent second daemon race would overwrite. [verified, low]

### 2.5 The loopback checks and their tests

Predicate: `daemon.rs:108-110`:

```rust
pub const fn is_loopback_gateway_address(address: SocketAddr) -> bool { address.ip().is_loopback() }
```

Call sites:

| Site | What it guards |
|---|---|
| `auth_gateway_cmd.rs:41` `ensure_loopback_bind`, called at :55 (serve), :86 (status), :90 (check) | CLI entry, before any token or listener |
| `daemon.rs:431` in `start_rpc` → `DaemonError::NonLoopbackTcp` | library entry |
| `envd/src/browser_relay.rs:170` `options.bind.is_loopback()` → `RelayError::NonLoopbackBind` | separate HTTP/CDP relay; its own check and its own test (`:3079`) |

Tests:

- `daemon.rs:600-616`: accepts `127.0.0.1`, `127.0.0.2`, `[::1]`. Refuses `0.0.0.0`, `192.168.1.10`, `[::]`.
- `auth_gateway_cmd.rs:230-290`: the same two lists; `serve_refuses_non_loopback_before_any_listener_or_token` (no token file written, port left unbound); `gateway_clients_refuse_non_loopback_before_reading_the_token`.
- **No test reaches `DaemonError::NonLoopbackTcp`.** The CLI tests all stop at `ensure_loopback_bind`, so `daemon.rs:431` is dead to the test suite. A repo-wide grep for `NonLoopbackTcp` finds only its definition and use. [verified]

Scratch verification of semantics, `rustc` on this machine:

| Address | `ip().is_loopback()` |
|---|---|
| `127.0.0.1`, `127.255.255.255`, `[::1]`, `[::1%3]` | true |
| `[::ffff:127.0.0.1]` | **false** (`to_ipv4_mapped()` is loopback) |
| `[::ffff:0.0.0.0]`, `[::ffff:192.168.1.10]`, `[::127.0.0.1]` | false |
| `0.0.0.0`, `[::]`, `169.254.1.1`, `[fe80::1]` | false |

So the predicate only errs towards refusing: IPv4-mapped loopback is refused, which is safe but surprising. [verified] No probed address is wrongly accepted.

Ordering defect: in `start_rpc`, `BlobStore::open` (:373) and device-key generation (:375, writes a file and logs a pairing code) happen **before** the loopback refusal at :431. A refused non-loopback start can therefore still create `blobs/` state and `device.key`. `auth-gateway serve` is protected only because `ensure_loopback_bind` runs first in the CLI. [verified]

## 3. Recommendation: TLS listener and hardened predicate

### 3.1 Policy (the owner's sign-off, made operational)

- Loopback TCP: plaintext allowed (bearer today, device auth later). TLS optional.
- Non-loopback TCP: TLS **required**. No flag, env var or config key turns that off. Startup fails with a typed `TlsRequired(addr)`, replacing `NonLoopbackTcp`'s "no TLS listener exists yet" message and its `AuthGatewayError::NonLoopbackBind` text.
- A single decision function, e.g. `ListenerPolicy::for_bind(addr, tls: Option<&TlsConfig>) -> Result<ListenerSecurity, PolicyError>`, is shared by every TCP gRPC listener. `ListenerSecurity` is `Plain` (loopback, no TLS) or `Tls(TlsConfig)`. The check happens before any side effect (blob store, key file, bind).

### 3.2 The listener

- **Where:** `crates/rpc/src/tls.rs` (replace `server_tls`, which has no caller). Add `rustls` and `tokio-rustls` (workspace) to `omp-rpc`.
- **Shape:** load PEMs once at startup into a `rustls::ServerConfig` and an `Arc<TlsAcceptor>`. A `TcpListenerStream` mapped through the acceptor with a handshake timeout produces an incoming stream of `TlsConn`. `TlsConn` implements `Connected` and carries `TlsInfo{peer_certs, exporter: [u8;32]}`. `serve_with_incoming_shutdown` consumes it where the TCP branch (`daemon.rs:468`) now passes a bare `TcpListenerStream`.
- **Settings:** TLS 1.3 only (§2.4); ALPN `h2`; ring provider explicit; with `client_ca`, a `WebPkiClientVerifier` with mandatory client auth (same semantics as today's `client_auth_optional(false)`); a bounded handshake timeout so a stalled handshake cannot hold the accept loop; no key logging.
- **Failure model:**
  - missing, unreadable or mismatched cert and key → startup error before bind (the current `server_tls` would not even fail until tonic builds the server);
  - construct `Error::Tls` for these. It is currently dead and its `Display` already discards diagnostics, matching the `lib.rs` canary test;
  - an individual failed handshake is logged at warn and dropped, never a listener error.
- **Hot reload:** not in v1. The bearer token already hot-reloads (`watch_gateway_token`), but cert reload is a separate, testable concern. [recommend] Document it; the ADR already notes cert renewal as key UX.
- **Wiring:**
  - `DaemonConfig::tcp` gains `with_tls(TlsConfig)`.
  - `omp auth-gateway serve` gains `--tls-cert`, `--tls-key` and optional `--tls-client-ca` (`cli.rs:~2527`). Fix the `bind` help text at `cli.rs:2528` ("refused until a TLS listener exists").
  - The banner at `auth_gateway_cmd.rs:61` must print `https://` when TLS is on.
  - `status` and `check` need `--tls-ca` (and optional client identity) so `LocalEndpoint::connect` can use the existing `client_tls`. Otherwise a TLS gateway cannot be health-checked by its own CLI.
  - Remove the stale mTLS sentence in the `lib.rs` module doc, or make it true.
- **Scope check:** the ADR's `omp serve --listen <addr> --tls-cert/--tls-key` (R3b) and the future worker listener should reuse the same `ListenerPolicy` and `TlsConn`. They are not built here.

### 3.3 Hardening the loopback predicate (no behaviour change)

1. **One predicate.** [recommend] Move `is_loopback_gateway_address` out of `app::daemon` into a crate that both `app` and `envd` can use, `omp-core` or `omp-rpc`. Make `browser_relay` and the auth gateway call it. [unverified: crate dependency direction. Check that `omp-envd` may depend on the chosen crate.]
2. **Document and pin the IPv4-mapped decision.** Keep refusing `::ffff:127.0.0.1` (fail closed, one-line comment), and add the test so a later `to_canonical()` change is a deliberate act, not a drive-by.
3. **Check the bound socket, not only the request.** After `TcpListener::bind`, assert `listener.local_addr()` is loopback when the policy said `Plain`. Today it is equal by construction (`SocketAddr` literal), but `omp serve --listen <host:port>` will take hostnames, and a hostname can resolve to several addresses. Require **every** resolved address to pass the policy.
4. **Check before side effects.** Run the policy at the top of `DaemonHandle::start` / `start_rpc`, before `BlobStore::open` and the device key (§2.5 ordering defect).
5. **Tests to add** (deterministic, no network):
   - table test over the predicate: accept `127.0.0.1`, `127.0.0.2`, `127.255.255.255`, `[::1]`, `[::1%1]`; refuse `0.0.0.0`, `[::]`, `192.168.1.10`, `169.254.1.1`, `100.64.0.1`, `[fe80::1]`, `[::ffff:127.0.0.1]` (pinned), `[::ffff:0.0.0.0]`, `[::127.0.0.1]`;
   - **daemon-level**: `DaemonHandle::start(DaemonConfig::tcp(non_loopback, tokens))` returns `TlsRequired`/`NonLoopbackTcp`, leaves the port unbound and writes no `device.key` or blob store. This mirrors `serve_refuses_non_loopback_before_any_listener_or_token` one layer down, and no test covers that layer today;
   - policy matrix: {loopback, non-loopback} × {no TLS, TLS} → {ok-plain, TlsRequired / ok-plain-or-tls, ok-tls}; there is no plaintext path for non-loopback;
   - `browser_relay` keeps its existing `relay_server_rejects_non_loopback_binds` test, and now exercises the shared predicate.

### 3.4 Tests for the TLS listener (`crates/rpc`, using `rcgen` dev-dep)

Reuse the `generate_simple_self_signed(["127.0.0.1"])` seam from `envd/src/placement_tests.rs:56`. Write the PEMs to a tempdir, then:

- missing key file, missing cert file, and mismatched cert/key each fail at startup with `Error::Tls`, before bind;
- a TLS 1.3 client completes an RPC and a plaintext client is refused;
- a TLS 1.2-only client is refused;
- with `client_ca`, a client without a certificate is refused and one signed by the CA is accepted;
- **exporter**: client and server read the same 32-byte value on one connection and different values across two connections. This is the prerequisite for any exporter-bound challenge, and it is the test ADR "Test plan / `crates/rpc`" implies ("wrong TLS exporter") but cannot run over tonic's TLS.
- e2e (`crates/e2e`): `auth-gateway serve --bind 127.0.0.1:0 --tls-cert … --tls-key …` with bearer, and the CLI `status` over `https`. Non-loopback e2e needs a second interface and is not portable in CI. Cover it with the policy matrix instead. [recommend]

## 4. Recommendation: device challenge behind a TLS proxy

### 4.1 What breaks

ADR 0039 A3 signs `nonce ‖ TLS exporter ‖ host fingerprint`, and enrolment pins "the listener's TLS certificate fingerprint". [verified: ADR lines ~224-233] If a proxy terminates TLS, then:

- the server sees the **proxy→omp** session, so its exporter differs from the **client→proxy** session the client signed;
- the server's own certificate (if it has one) is not the certificate the client sees, so the fingerprint differs too.

The signature then fails verification. That is **fail closed, not a downgrade**, which is the right default. But an operator with a legitimate proxy has no working configuration, and pinning a TLS *certificate* fingerprint also breaks at every certificate renewal even without a proxy. [recommend]

### 4.2 Proposed model

1. **Host identity is a host key, not the TLS certificate.** The listener owns an Ed25519 host key (same `DeviceKey` machinery, stored owner-only). `omp control pair` prints its fingerprint. The device pins it at enrolment. The challenge transcript uses `host_key_id`. Certificates may then rotate freely, and server authenticity at the TLS layer is ordinary WebPKI/CA (or the operator's `client_ca` for mTLS). *This amends ADR A3 step 1* ("the listener's TLS certificate fingerprint"). [owner decision needed]
2. **Transcript:** `"omp-device-auth-v1" ‖ binding_mode ‖ nonce ‖ host_key_id ‖ binding`, where `binding` is the 32-byte exporter (RFC 9266 `tls-exporter` form: label `EXPORTER-Channel-Binding`, empty context, TLS 1.3) for `binding_mode = tls-exporter`, or empty for `none`. The mode is **inside the signed bytes**. The server picks the mode from its own config, never from the client. The device records the mode at enrolment and refuses a server that advertises a weaker one, so a downgrade cannot be forced by an on-path party. [recommend, [unverified]: RFC 9266 constants, confirm against the RFC text when implementing]
3. **Three named topologies:**

| Topology | Who terminates TLS | Binding | Status |
|---|---|---|---|
| T1 direct | omp (§3.2 acceptor) | `tls-exporter` | supported, default |
| T2 L4 / SNI passthrough (TCP forward, no termination) | omp | `tls-exporter`, since the client-visible session *is* the omp session | supported, same code path as T1 |
| T3 terminating proxy (nginx, a cloud LB, a tailnet `serve`) | the proxy | `none` | supported **only** with an explicit `--behind-proxy` flag **and** a loopback omp listener (proxy co-located) |

4. **T3 and the owner's "no plaintext opt-out" ruling.** The ruling is about *non-loopback* listeners. In T3 the omp listener is loopback (plaintext is already allowed there), and the proxy provides the network-facing TLS. So T3 is **not** an opt-out. It does not exist for non-loopback binds. If the proxy and omp are on different hosts, the omp listener is non-loopback and must run TLS itself (T1 or T2). The proxy may re-encrypt to it, but then the exporter binds the proxy hop and carries no client-visible meaning, so use `binding = none` with that proxy→omp TLS leg kept mandatory. [recommend]
5. **Residual risk in T3 to state in the ADR:** the proxy can relay a live challenge within the nonce TTL (the proxy is a trusted component the operator chose). Replay is limited by the one-shot nonce and the 15-minute token TTL the ADR already specifies. The device auth protects against a network attacker *behind* the proxy, not a malicious proxy.
6. **Not needed:** a TLS-terminating-proxy story for the **owner UDS** path and for SSH-forwarded UDS. Neither uses a TCP TLS session.

### 4.3 Sequencing

The challenge code (enrolment, grants, tokens, revocation, `ControlContext` interceptor on TCP) is ADR phase R3b and is **not** a Q12a prerequisite. Q12a needs only: the acceptor and its `exporter` capture (§3.2, tested in §3.4), and the ADR amendment above so that R3b implements the right transcript. Do not build enrolment on `DeviceKey::pairing_code` (§2.4a).

## 5. Slices (PR-sized, in order)

| # | Slice | Crates | Behaviour change | Acceptance |
|---|---|---|---|---|
| S1 | Shared loopback predicate, check-before-side-effects, daemon-level `NonLoopbackTcp` test, extended table test, pinned IPv4-mapped refusal | `rpc` or `core`, `app`, `envd` | none (ordering only) | new tests in §3.3 pass; `just lintx`; `browser_relay` test still green |
| S2 | `omp-rpc` TLS acceptor, `TlsConn`/exporter, `Error::Tls` construction, replace `server_tls`, add `rustls`+`tokio-rustls` deps and `rcgen` dev-dep | `rpc` | none (no caller yet) | §3.4 unit tests pass, including the exporter test and the TLS-1.2 refusal |
| S3 | Wire the gateway: `--tls-cert/--tls-key/--tls-client-ca`, `ListenerPolicy`, `TlsRequired`, `https://` banner, client `--tls-ca`, fix `cli.rs:2528` help and `lib.rs` doc | `app`, `rpc` | non-loopback gateway now *works* with TLS; refusal text changes | policy matrix test; loopback-TLS e2e with bearer; ADR "Context item 3" and TASKS entry updated |
| S4 | `device.key` hygiene: owner-only mode via the existing writer, fix stale docs, stop daemon from generating a key nothing uses (or gate it on R3b) | `rpc`, `app` | key file mode 0600 | a Unix test asserting mode 0600 |
| S5 (ADR only) | Amend ADR 0039 A3 for host-key pinning, binding modes and T1/T2/T3 | docs | none | owner confirms §4.2 |

S4 is independent of Q12a's three named items but touches the same files, and its private-key mode is a genuine defect, so it is listed rather than buried.

## 6. Risks and open points

- [owner] §4.2 changes A3 step 1 (host-key fingerprint instead of certificate fingerprint). Without this, certificate renewal silently invalidates enrolled devices.
- [owner] Whether to keep IPv4-mapped loopback refused. Recommended: yes (safe default), pinned by test.
- [unverified] The rustls API shape for TLS-1.3-only plus explicit provider, and `ServerName` handling for an IP `domain` in tonic's `ClientTlsConfig::domain_name("127.0.0.1")` (the `client_tls` path). Confirm in the first test of S2 and S3.
- [unverified] Whether `omp-envd` can depend on the crate that will host the shared predicate (S1).
- [unverified] Whether the `tls-connect-info` tonic feature is enabled workspace-wide (the `tls-ring` feature is). It matters only if the own-acceptor path is later swapped for `tls_config`; the recommended `Connected` wrapper does not need it.
- Not checked: production `my.omp.sh` relay behaviour, performance of the handshake path, any macOS-only runtime behaviour.
- No code, test or ADR file was edited. This file is the only artifact.
