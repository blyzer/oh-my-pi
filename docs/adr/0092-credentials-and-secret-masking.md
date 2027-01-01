# 0092. Stored credentials are encrypted; secrets are masked where text leaves the machine

Status: accepted
Date: 2026-12-26
Area: inference
Provenance: reconstructed from code and history; no owner record for the storage or masking rules.
The "broker != gateway" quote is in `PHILOSOPHY.md`. `e877b3db62` (`omp-oauth`, secret masking),
`0fda1b4f8b` (inference crates unified)

## Context

Provider tokens are needed by inference and by other host services. 0018 decides that the provider
layer owns authentication and refresh, 0078 who refreshes, 0075 how an extension's HTTP
credential is placed, and 0085 containment for remote execution. None of them states how
credentials rest on disk.

Separately, secrets reach text that leaves the machine: model requests, shared transcripts, logs.

## Decision

- Persisted credential material MUST be encrypted with authenticated encryption bound to account,
  principal, kind and generation. Credentials read from the environment are never persisted.
- An unavailable or malformed key source MUST fail closed.
- Provider-independent OAuth wire work lives in `omp-oauth`; it owns no selection or persistence.
- Secret rules and masking live in `omp-secrets`, deterministic and side-effect free. Policy
  belongs to the composing layer.
- Configured secrets MUST be masked in every outbound projection, including model requests, and
  restored only on the host, for the model's tool arguments.
- A broker (holds and refreshes credentials) and a gateway (forwards requests and injects them)
  are distinct and MUST NOT be conflated.

## Consequences

- Unattended processes get no file key unless configured to.
- Cost accepted: in the default `auto` mode an interactive user's protection is an owner-only key
  file beside the database, so filesystem permissions are the security boundary.
- Masking model requests needs stable placeholders, so that the prefix cache survives, and a
  restore step for streamed output.

## Status in omp

Status: Partially implemented.

In place:

- AES-256-GCM store with bound metadata (`crates/ai/src/auth/crypto.rs`, `store.rs`); environment
  credentials are refused as ephemeral.
- Key modes `Unavailable`, `LocalFile` (`0o600`) and `OsKeychain` (`crates/ai/src/auth/key.rs`,
  `crates/driver/src/registry.rs`); `sv_credential_key_source` defaults to `auto`.
- `/share` applies the configured rules, on by default (`sv_share_redact_secrets`,
  `crates/driver/src/share.rs`, `crates/app/src/chat_services/misc.rs`).
- Debug capture, the request log and telemetry redact with the built-in credential rules
  (`crates/ai/src/transport/capture.rs`, `request_log.rs`, `crates/observability/src/redact.rs`).

Gaps:

- **Secrets are not masked on model requests.** A name search of `crates/` finds no caller of
  `obfuscate_provider_messages`, `restore_model_arguments` or `SecretStreamRestorer`
  (`crates/ai/src/layer/secrets.rs`), nor of `SecretSessionSnapshot::transform_handle`
  (`crates/driver/src/secrets/session.rs`). The prompt projection sets `secrets_enabled` to
  `false`. A configured secret in a file or tool result can reach the provider as written.
- Extension `omp.secrets.*` has a control implementation (`crates/driver/src/auth_backend.rs`),
  but no production caller of its factories was found (`credential_secret_control_factory`,
  `gateway_credential_secret_control_factory`), and no `mask_secret` or `declare_secret` backend
  in `crates/py`, so `omp.secrets.mask` would raise `NotWiredError`.
- `/share` passes no extension-declared rules.
- `crates/secrets/README.md` says masking policy stays in `omp-app`; it is built in `omp-driver`.

Unverified:

- Nothing was run; no request body was captured. The findings rest on name searches and reading.
- Whether any other store (for example MCP caches) holds credential material in plain text.
- `docs/py/13-inference.md` says the store's master key comes from the OS keychain; the default
  read here is the local key file.

## Verify

```sh
rg -n "fn obfuscate_provider_messages" crates/ai/src/layer/secrets.rs
rg -n "fn obfuscate_messages" crates/ai/src/layer/secrets.rs
rg -n "obfuscate_messages" crates/agent/src/loop.rs
```

**Expected:** the function is defined, and `finish_request` calls `obfuscate_messages`. This proves the mask function and the kernel call exist. It does not prove a snapshot was built, it does not capture a live model request, and it does not prove a secret cannot reach a provider by another path.

## Settlement (2027-01-01)

EGM pass on `22a595d0b6`, recorded in `docs/research/egm-0091-0092-0094-2027-01-01.md`. The Decision already requires masking model requests. `compose_kernel` now installs `ProviderMask` when a secret snapshot can be built. `Kernel::finish_request` masks the disposable projection, and `ToolCallReady` restores tool arguments. `SecretStreamRestorer` still has no caller. A malformed or refused secrets file fails composition instead of continuing unmasked.

## References

- 0006 (policy on the host), 0018 (provider infrastructure), 0075 (credential placement),
  0078 (refresh owner), 0085 (containment for remote execution)
- `crates/ai/src/auth/`, `crates/oauth/README.md`, `crates/secrets/README.md`
