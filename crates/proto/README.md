# omp-proto

`omp-proto` owns the workspace's wire-level Protobuf definitions and the Rust bindings generated from them. Message bindings are always available; the optional `tonic` feature also generates gRPC clients and servers.

## Structure

- `proto/omp/thread/v1` defines the canonical conversation AST.
- `proto/omp/inference/v1` defines inference turns, models, media, search, and shared inference messages.
- `proto/omp/auth/v1`, `gateway/v1`, `blob/v1`, and `document/v1` define authentication, connection negotiation, blob transfer, and document synchronization protocols.
- `proto/omp/env/v1` defines the environment boundary as three multiplexed planes: streaming tool invocations, exec sessions plus named processes, and content-addressed blobs. The same varint-framed messages are used in process, over owner-only UDS, and remotely.
  Revision-fenced contracts cover current-worktree discovery and exact-generation
  process inspection/restart. Workspace capture, newest-first listing, and restore
  expose authoritative content identity, root, generation, lineage, size, scope,
  conflict, partial-effect, and dry-run projections; every operation is schema
  revision-fenced and restores may additionally reject a stale workspace
  generation. Process endpoints are optional readiness-derived data.
- `proto/omp/toolhost/v1` defines the message contract for the Python extension host's CONTROL channel and the `__omp-py-worker` child. Only the child speaks it as varint-framed protobuf over stdio (`crates/envd/src/worker_child.rs`); the extension host's CONTROL frame is a 4-byte big-endian length plus one JSON object on an inherited descriptor (ADR 0083).
- `omp_descriptor_set.bin` is the committed `FileDescriptorSet` for every schema, compiled with the pure-Rust `protox` compiler by `just proto-regen`. `build.rs` decodes that file and runs `tonic-prost-build`, writing one generated Rust file per Protobuf package to `OUT_DIR`. The `descriptor_set_is_deterministic` test in `tests/descriptor_set.rs` fails until the committed set matches the sources, so run `just proto-regen` after any `.proto` edit.
- `src/lib.rs` includes those generated package files, re-exports their modules, and exposes the wire-visible `SCHEMA_REV`.
- `buf.yaml` configures `buf format`/`buf lint` over `.proto` sources; run them via `just proto-fmt` / `just proto-lint` from the workspace root, or `buf format -w` / `buf lint` from this directory. This is formatting and linting only — Rust bindings still come from `build.rs` over the committed descriptor set, never `buf generate`.

## Philosophy

This crate is the process-boundary representation; owning crates retain their native in-process types. Code generation avoids a system `protoc` dependency, uses `Bytes` for inexpensive byte-field clones and slices, and uses `BTreeMap` for deterministic map serialization. Generated messages derive Serde using Rust-native enum and field representations rather than the proto3 JSON mapping. Service bindings remain feature-gated so consumers that only need messages do not pull in the gRPC runtime.
