# BuildBuddy Remote Execution Extension

Vendor integration for BuildBuddy remote execution (ADR 0040 Dimension 1).

## What this is

A Python extension that provides:

1. **REAPI profile data** — credential header, arch spelling, fixed properties,
   profile name. The native REAPI gRPC client (`crates/exec-reapi/`) reads these
   from operator convars in `~/.o2/config.cfg`.

2. **Delegate operations** — six short operations (describe, start, poll,
   get_log, cancel, lookup) that the `DelegatedBackend` adapter calls through
   the extension host.

## Architecture

This extension follows **Shape C1** from `docs/research/exec-out-of-core.md`:
a Python extension carrying six short operations behind one adapter.

```
omp chat → remote_build tool (native)
              ↓
      crates/exec/ (generic ExecutionBackend trait)
              ↓
      crates/exec-reapi/ (REAPI v2 gRPC client — vendor-neutral)
              ↓
      BuildBuddy via gRPC (grpcs://app.buildbuddy.io)
```

The extension provides the profile data and delegate operations. The native
REAPI client handles the gRPC communication.

## Profile Data

| Convar | Value | Purpose |
|--------|-------|---------|
| `sv_exec_remote_credential_header` | `x-buildbuddy-api-key` | gRPC metadata header |
| `sv_exec_remote_arch_spelling` | `short` | BuildBuddy arch spelling |
| `sv_exec_remote_fixed_properties` | `workload-isolation-type=oci` | Platform property |
| `sv_exec_remote_profile` | `operator` | Profile name |

## Delegate Declaration

The manifest declares the delegate as the tool key `exec_buildbuddy@buildbuddy.1`
(`omp.toml`, `[[declarations]]` with `id = "exec_buildbuddy"`). The leaves mount under
the family's own root, `exec_buildbuddy/<leaf>` (ADR 0081, owner decision 2026-12-10).
Core reads the family `buildbuddy` and the revision `1` from that key (`DelegateParent`,
`crates/driver/src/delegated_backend.rs`). The profile table above names `operator`
(REAPI path). Set `sv_exec_remote_profile` to `buildbuddy` to select this delegate: a
profile selects the admitted parent whose family equals its name. Core names no vendor,
so another extension declares its own `exec_<family>@<family>.<rev>` key, mounts under
`exec_<family>`, and is selected the same way. Two admitted delegates with different
families never share a root, so they load together without a name clash.

## Delegate Operations

| Operation | Returns | Safe to repeat |
|---|---|---|
| `describe` | BackendCapabilities | Yes |
| `start(request, inputs)` | Opaque operation identity | No |
| `poll(operation, cursor)` | State, output page, next cursor | Yes |
| `get_log(operation, cursor)` | Log output, next cursor | Yes |
| `cancel(operation)` | CancelOutcome | Yes |
| `lookup(invocation_id, action_digest_hash, action_digest_size, instance)` | `{"executions": [{execution_id, invocation_id, action_digest_hash}]}` (every match; zero matches is `[]`) | Yes |

`lookup` calls `BuildBuddyService.GetExecution` over HTTP/JSON (`POST /rpc/BuildBuddyService/GetExecution`,
body `{"executionLookup": {"invocationId", "actionDigestHash"}}`) through the same credential
placement as the Run API calls. The lookup message has no size or instance field, so those two
args are not sent. The extension returns every execution and never selects among them. A malformed
or oversized vendor reply is a typed transient error (`BuildBuddyUnavailable`), never an empty success.
Wire facts and what is still unconfirmed: `/tmp/round3/w4-bb-wire-facts.md` (BuildBuddy `e9231ee84c2d`).

## Status

- **Profile data:** Complete — available via `omp_buildbuddy.profile`
- **Delegate operations:** Implemented — Run API HTTP client (`client.py`) calls
  BuildBuddy's REST endpoints (`describe`, `start`, `poll`, `get_log`, `cancel`).
- **`lookup`:** Implemented and unit-tested against a stand-in host; not exercised against
  a live BuildBuddy. Whether the API-key header placement reaches the `/rpc/` route is
  UNVERIFIED (see the wire facts file).

## Changing the endpoint

The client reads its endpoint from `SV_EXEC_REMOTE_ENDPOINT` and refuses any endpoint
that is not https. The default is the `env.net` entry in this manifest,
`app.buildbuddy.io:443` (ADR 0076 S1). The environment's net scope refuses every host and
port that entry does not name, so setting the variable alone is refused with a scope error.

To use another endpoint, change the manifest that a copy carries, not the repository copy:

1. Copy `extensions/buildbuddy/` to a directory of your own.
2. In the copy's `omp.toml`, set the `env.net` entry to that endpoint's `host:port`.
3. Install the copy with `omp ext install <copy>` and answer its consent prompt, which shows
   the new scope. `--yes` is refused for a scoped manifest.
4. Set `SV_EXEC_REMOTE_ENDPOINT` to the same endpoint.

The repository's `omp.toml` is the reviewed scope for every checkout, so widen it only through
review.

## Testing

See `docs/audits/test-reapi-native-prompt.md` for the interactive test prompt
to verify the native REAPI crate against BuildBuddy.
