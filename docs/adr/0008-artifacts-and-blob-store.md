# 0008. Large payloads live in a content-addressed blob store, named `artifact://`

Status: accepted
Date: 2026-09-03
Area: state
Formerly: none (new record, written 2026-12-26)
Provenance: owner rule in `AGENTS.md` (hashing and "Durable state"); commits `ab096f291f` (SHA-256
digests), `16ded945da` (journal blob store and pruning)

## Context

The journal is the only durable authority (0005) and is one flat text file. Images, provider media,
compaction summaries, and complete tool output (0014) are too large or too repetitive to inline,
and several journals can refer to the same bytes. A reference must survive crashes, mean the same
thing on every machine, and tell collection what is still reachable.

## Decision

- Payloads are addressed by SHA-256. `BlobRef` is digest plus length and serializes as `{h, n}`.
  The model- and user-facing address is `artifact://sha256/<64-hex>`.
- Files live at `<root>/blobs/<hh>/<hh>/<64-hex>`. A put writes to `<root>/tmp`, fsyncs, and renames
  atomically. `get` checks length; `verify` checks the digest.
- **Put before journal.** A blob MUST be durable before the entry that references it. A crash may
  leave an unreferenced blob, never a reference to a missing one.
- Collection derives roots from journals, not from reference counts. `crates/journal/src/gc.rs`
  scans every journal of a namespace for typed references and `artifact://sha256/` or
  `blob:sha256:` strings, under an exclusive namespace lease.
- Collection MUST fail closed: it refuses live writers, stops on malformed data, cancellation, or
  traversal bounds, keeps young files for a grace period (`DEFAULT_GC_GRACE`, five minutes), and
  keeps abandoned branches rooted unless the same run prunes them.
- Dry run and apply share one candidate selection.

## Consequences

- Identical payloads are stored once, writes are idempotent, and journals stay small.
- Prohibited: references by path or mutable id, deleting blobs outside collection, journaling a
  reference before the put completes.
- Cost accepted: a session is not one self-contained file. Moving or exporting it means copying its
  blobs, and reclaiming space needs a scan.

## Status in omp

**Partial.** The store (`crates/journal/src/blob.rs`), journal-rooted collection (`gc.rs`), `omp gc`
(`crates/app/src/gc_cmd.rs`), and the debug cache clear are implemented. `Session` opens its store
next to the journal, and the dispatcher spills into it (`session.blobs()` in
`crates/driver/src/headless/kernel.rs`).

There is more than one physical store:

- session store: `<project state>/sessions/`, collected by `omp gc`;
- environment store: `<project state>/blobs/`, opened by `BlobHost::open_managed`, which holds
  delivery leases in `verdict-retention.sqlite3` and reads session journals for roots;
- the served gateway opens another under the data directory (`crates/app/src/daemon.rs`, 0034).

The driver copies environment-bounded outcomes into the session store and re-verifies the digest.
The reverse direction is the gap: the environment's `artifact://` resolver
(`crates/envd/src/tools.rs`, `production_url_resolvers`) is built over the environment store only.
I found no path by which `Read` resolves a blob that exists only in the session store, such as
output the kernel spilled itself. This was read from code, not reproduced. 0014 states that `Read`
of the artifact address recovers full output; verify that before relying on it.

## References

- `crates/journal/README.md`; `crates/envd/src/tool_url/artifact.rs`; `crates/envd/src/blobs.rs`
- 0005 (the journal is the authority), 0006 (branches and resume keep blobs reachable), 0014 (spill
  policy that produces artifacts), 0009 (imports keep the source bytes as a blob), 0017 (the
  environment store is a host resource), 0038 (`Read` materializes `artifact://`)
