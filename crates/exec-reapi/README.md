# omp-exec-reapi

A Remote Execution API v2 client that implements the `omp-exec` backend
contract (ADR 0040, Slice 1 PR 1b).

## Vendored protocols

The `.proto` sources under `proto/` are the upstream Remote Execution API v2
(`bazelbuild/remote-apis`, Apache-2.0) and the googleapis packages it imports
(`google.api`, `google.rpc`, `google.longrunning`, `google.bytestream`,
Apache-2.0). They are compiled by `build.rs` with `protox` and
`tonic-prost-build`, so no system `protoc` is required.

## Structural philosophy

Generic REAPI is the portable, cold-capable backend. Nothing that names one
service lives in the client: the key header, platform property names and
isolation properties are profile data given by the composing crate. Cancel uses
the standard `Operations.CancelOperation` RPC.

## Recovery

`ReapiBackend::with_lookup` installs a vendor-neutral `OperationLookup` once.
`recovery_key` returns a key (backend, invocation id, action digest, instance,
cache policy) computed without any RPC or upload, whether or not a lookup is
installed, so a process that only starts work can journal it for a later one.
`recover` lists candidates through the lookup and selects the one operation
whose invocation id and lowercase action hash both match, then opens
`WaitExecution` on it. Zero matches is `NotFound` and more than one distinct
match is `Ambiguous`; neither guesses. `recover` never calls `Execute`, never
reads the action cache and never uploads. A `start` whose inputs no longer
produce the issued key's action digest is refused before any upload or
`Execute`. Without a lookup, `recover` is unavailable.
