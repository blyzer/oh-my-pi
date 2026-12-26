# 0033. The engine holds credentials; secrets are masked at boundaries

Status: accepted
Date: 2026-08-08
Area: inference
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record beyond the "broker != gateway"
quote (2026-08-12) in `PHILOSOPHY.md`; `9c85c97b6a` (first auth broker), `0fda1b4f8b` (unified into
inference), `e877b3db62` (`omp-oauth`, `omp-secrets`)

## Context

Provider tokens are needed by chat, search, media and usage calls (0026), and by MCP servers. If
each caller reads and refreshes its own token, refreshes race and every caller can leak the value.
Separately, secrets reach text that leaves the machine: tool results, shared transcripts, logs.

## Decision

- Credential selection, leasing, refresh and application MUST happen inside the engine. Extensions
  get scoped, declared access, never a path to the store.
- Persisted credential material MUST be encrypted with authenticated encryption bound to account,
  principal, kind and generation. Credentials read from the environment stay ephemeral.
- An unavailable or malformed key source MUST fail closed.
- Provider-independent OAuth wire work (discovery, PKCE, loopback callback, registration, token and
  refresh grants) lives in `omp-oauth`; it owns no selection or persistence.
- Secret rules and masking live in `omp-secrets`, which is deterministic and side-effect free. Key
  persistence belongs to `omp-cache`, policy to the composing layer.
- Broker (holds and refreshes credentials) and gateway (forwards requests and injects them) are
  distinct concepts and MUST NOT be conflated (0034).

## Consequences

- One refresh coordination serves every consumer; `CredentialStore` implements the refresh lease.
- Unattended processes get no file key unless configured to.
- Cost accepted: in the default `auto` mode the protection for an interactive user is an owner-only
  key file next to the database, so filesystem permissions are the security boundary.

## Status in omp

**Partial.** `crates/ai/src/auth/` holds the broker, leases, AES-256-GCM store (`crypto.rs`,
`store.rs`) and key sources (`key.rs`, `0o600` file or OS keychain). `CredentialKeyMode`
(`crates/driver/src/registry.rs`) selects them. `crates/oauth` is used by `omp-ai` and MCP OAuth in
`omp-envd`. Masking is wired into `/share` (`crates/driver/src/share.rs`,
`secrets/session.rs`), extension `omp.secrets.*` control operations (`auth_backend.rs`), debug
capture (`crates/ai/src/transport/capture.rs`) and telemetry (`crates/observability/src/redact.rs`).

Gaps:

- **Provider-bound obfuscation is not wired.** `obfuscate_provider_messages`,
  `restore_model_arguments` and `SecretStreamRestorer` (`crates/ai/src/layer/secrets.rs`) have no
  callers, so configured secrets are not masked on inference requests by this layer. The session
  transform (`SecretSessionSnapshot::transform_handle`, `crates/driver/src/secrets/session.rs`) has
  no caller either, so no other masking of model requests was found.
- `docs/py/13-inference.md` says the store's master key comes from the OS keychain; the default is
  the local key file, and the doc's `crates/inference/...` paths are now `crates/ai/...`.

## References

- `docs/py/13-inference.md` ("Credentials: scoped, and secret-free by default")
- 0026 (provider as shared infrastructure; this record details its auth half), 0034 (gateway and
  broker surfaces), 0069 (account logout), 0055 (extension trust), 0058 (observability redaction)
- `crates/ai/src/auth/`, `crates/oauth/README.md`, `crates/secrets/README.md`
