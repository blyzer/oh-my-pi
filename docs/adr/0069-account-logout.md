# 0069. A host removes one stored account at a time

Status: proposed
Date: 2026-12-26
Area: inference
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. v1: `91f2b8d416`

## Context

One provider can hold several accounts. v1 offers `get_logout_accounts {providerId}`, listing
stored credentials with the active ones first, and `logout {providerId, credentialId}`, which
removes one, revokes it at the provider where supported, and reports `remainingSource` (auth that
still applies) and `signOutError`.

omp2 already stores accounts and removes them: `/logout` opens a selector and
`chat_services::accounts::logout` calls `AuthControlHandle::delete`; `omp auth logout` removes an
account from the shell through an `AuthRequest::Logout`. RPC has no access to either:
`get_login_providers` returns an empty list and `login` answers `unsupported`.

## Decision

1. `get_logout_accounts` and `logout` are served from the same account service as `/logout`
   (0056), never by opening the credential store from the adapter.
2. Accounts are identified by omp2's account id, a string. The response carries labels and
   metadata only; no secret, token or key ever crosses RPC (0033).
3. `logout` removes exactly one account and fails when it is no longer stored.
4. It reports `remainingSource` when the provider is still authenticated some other way, and
   `signOutError` when a provider-side revocation was attempted and failed; local removal proceeds.
5. Real `get_login_providers` data lands with or before these commands, so a host can see what it
   is logging out of.

## Consequences

- v1 hosts must treat the credential id as opaque: v1's is an integer.
- A host connected over RPC can destroy stored credentials; that is the authority `/logout`
  already gives the local user.

## Status in omp

**Partial.** Listing and deletion exist for the terminal UI and CLI. Neither command is served.
Provider-side revocation on delete was not verified.

## References

- `crates/app/src/chat_services/accounts.rs`, `crates/app/src/auth_cli.rs`,
  `crates/chat/src/overlays/login.rs`, `crates/app/src/rpc_mode.rs`
- 0033 (credentials and secrets), 0034 (served gateway), 0026 (provider infrastructure), 0060
  (parity policy)
