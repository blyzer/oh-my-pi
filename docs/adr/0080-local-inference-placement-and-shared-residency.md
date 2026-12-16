# 0080. Local inference placement and shared residency: out-of-process C and C++ runtimes, one memory budget per process

Status: accepted in part 2026-12-16 (council, EGM, under the 2026-12-14 owner delegation): Decision 1 accepted (O2 option A); Decision 2 direction only, gated on B1, B2 and a production embedding user; Decision 3 discarded (delete `TinyDevice`); owner answers to O1 to O3 recorded 2026-12-03; not started
Date: 2026-11-28
Area: inference

Read against `omp2` at `85d219ae7f`. Number 0080 is final: STATUS.md lists it (council, 2026-12-16).

**Review status.** Draft. One agent read the code and wrote this from the capability cards named below in [`docs/research/gateway-capabilities/`](../research/gateway-capabilities/README.md). No machine review, no owner review, nothing measured. It changes no existing ADR; where it would amend one, that is a proposal for the owner to apply.

## Context

The locked rule says local ML goes through candle and never through C or C++ binding graphs (`AGENTS.md`, "Locked Deviations from pi"). The local-inference audit ([`evidence/omp2-local-inference.md`](../research/gateway-capabilities/evidence/omp2-local-inference.md)) found: `LocalRuntime` shares one lazily loaded engine across clones and unloads on idle (`crates/ai/src/local/runtime.rs:246`, `:336`); memory pools are made per consumer (`crates/app/src/chat_voice.rs:834`, `crates/app/src/say_cmd.rs:60`, `crates/envd/src/media_tts.rs:482`) and Apple FM has its own admission (`crates/ai/src/local/applefm.rs:100`), so nothing bounds the sum on a 16 GB machine; the Mnemopi embedding worker exists (`crates/memory/src/embedding/supervisor.rs:50`) but nothing builds it in production; `TinyDevice` has no references outside its own file; the opt-in `local-embedding` feature already pulls `fastembed`, which downloads ONNX Runtime (`Cargo.toml:65`). llama.cpp as a local server already works through loopback discovery without a new binding graph.

## Decision

1. **The process boundary is the dividing line**: C and C++ runtimes are allowed only out of process (a local server or a managed subprocess, classes `Suitable as an external integration` or `Suitable as an optional extension`: INF-03, INF-05, INF-07) and in process only through a native OS framework seam. In-process llama.cpp stays rejected unless the owner reopens the locked rule (INF-04).
2. **One `MemoryPool` per process** and a per-machine lock or socket for the embedding worker, reported through existing status surfaces. Weights are shared; KV and generation state stay per request or per slot (INF-02).
3. **A typed hardware placement policy** (one enum, one resolver) replaces the dead `TinyDevice` (INF-10).

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation)

Verdict: accepted narrowed. Decision 1 is accepted; Decision 2 is direction only; Decision 3 is discarded. Nothing here is built: the deletion of `crates/ai/src/local/embedding.rs` and the `AGENTS.md` pointer named below are not made yet.

Why narrowed: Decision 1 mostly makes current practice explicit (the `AGENTS.md` rule already covers the in-process half; llama.cpp already runs out of process through loopback discovery). Decision 2 would build sharing for an embedding worker that nothing starts, and benchmarks B1 and B2 must run first (the owner said they cannot run now). A per-machine socket edges toward the separate inference daemon this ADR's Alternatives reject, so it stays a lock or a worker-owned socket. `TinyDevice` is used only in `device.rs`, so deleting it is simpler than a placement enum with no user. The in-process `fastembed` adapter (`crates/ai/src/local/embedding.rs`, behind `local-embedding`, no user) is the path the owner's O2 answer rules out.

Decision text:

> Accepted in part 2026-12-16. Decision 1 is accepted, as the owner answered O2 (option A) on 2026-12-03. C and C++ runtimes run only out of process, or in process only through a native OS framework seam. `fastembed` and ONNX Runtime are allowed only in the out-of-process embedding worker. The unused in-process adapter `crates/ai/src/local/embedding.rs` is removed, which is a deletion, not a build. `AGENTS.md`'s locked rule gets a pointer to this record. Decision 2 is accepted as direction only (O3). Nothing is built until benchmarks B1 and B2 run and the embedding worker has its first production user (semantic recall, O1). The per-machine coordination stays a lock or a worker-owned socket, never a daemon with its own scheduler. Decision 3 is discarded: `TinyDevice` has no references and is deleted; a placement type is added with the first user that must choose a device.

## Consequences

Two OMP processes load one embedding model between them; subagents in one process add no resident copy; a failed reservation returns `LocalErrorKind::Overloaded`. The `fastembed` ONNX path is either confined to the out-of-process worker or removed (INF-07).

## Alternatives considered

Per-consumer pools; a separate inference daemon with its own scheduler (redundant, owner rule 8); relying on OS paging; in-process llama.cpp (contradicts the locked rule).

## Acceptance (from the cards)

Two concurrent OMP processes with the feature on load one embedding model; a failed reservation returns `LocalErrorKind::Overloaded`; subagents in one process add no extra resident copy; tests cover a crash of the owner. Benchmarks B1 and B2 in [deliverable 10](../research/gateway-capabilities/10-local-inference-assessment.md) come first.

## Owner questions

O1. Is semantic recall over local embeddings a product intent (OQ-08)? O2. Accept the process boundary rule and decide on `fastembed` (OQ-07). O3. Approve one memory budget (OQ-09).

**Owner answers, 2026-12-03.** This ADR is still a draft written by the gateway-capabilities research and is not accepted as a whole. The answers fix three questions only, and no code has changed:

- **O1: yes.** Semantic recall over local embeddings is a product intent. ompv1 is already open to it.
- **O2: option A.** The process boundary rule is accepted: C and C++ runtimes run only out of process. `fastembed`, which pulls ONNX Runtime, stays only inside the out-of-process embedding worker and not in the main program. The owner noted that benchmarks B1 and B2 (deliverable 10) cannot be run at present. This fixes the direction, and the implementation stays gated on B1 and B2. Nothing may be built before they run.
- **O3: yes.** One `MemoryPool` per process, and a per-machine lock or socket for the embedding worker. The budget size is not decided here. It is set when this is implemented.

## References

Cards INF-01, INF-02, INF-03, INF-04, INF-05, INF-07, INF-10 in [deliverable 10](../research/gateway-capabilities/10-local-inference-assessment.md); ADR 0023; ADR 0042; ADR 0049.
