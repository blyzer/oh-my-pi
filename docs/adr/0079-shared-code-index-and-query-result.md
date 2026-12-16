# 0079. A shared code index is keyed by workspace identity and revision, and queries return one typed result

Status: accepted in part 2026-12-16 (council, EGM, under the 2026-12-14 owner delegation): Decisions 2 and 3 accepted (D3 limited to the origins `scip` and `syntactic`); Decisions 1 and 4 stay proposed, gated on O2; the owner answered O1 on 2026-12-03 (combination accepted) and Decision 2 was rewritten to match that answer the same day; O2 is open; not started
Date: 2026-11-28
Area: tools

Read against `omp2` at `85d219ae7f`. Number 0079 is final: STATUS.md lists it (council, 2026-12-16).

**Review status.** Draft. One agent read the code and wrote this from the capability cards named below in [`docs/research/gateway-capabilities/`](../research/gateway-capabilities/README.md). No machine review, no owner review, nothing measured. It changes no existing ADR; where it would amend one, that is a proposal for the owner to apply.

**Rewrite (2026-12-03).** Decision 2, Consequences, Alternatives and Acceptance were rewritten to match the owner's answer to O1 (kept verbatim below). The lines they cite were re-read on `origin/omp2` the same day (`crates/kb/src/graph.rs:114-123`, `crates/contract/src/approvals.rs:193`, `crates/envd/src/workspace/operations.rs:812` and the `vcs`, `ci` and `forge` lines listed in Decision 2). The record is still a proposal: the rewrite has no machine review, no owner review and nothing was measured, and O2 (a read-only agent query surface) is open.

## Context

`omp-kb` builds a revision-aware index from external SCIP producers and tree-sitter (`crates/kb/Cargo.toml` description; producers in `crates/kb/src/producer.rs`; `Index::read_scip` at `crates/kb/src/graph.rs:408`); it refuses to build when HEAD or a file moves while producers run (`crates/kb/src/error.rs:31`). The code-intelligence audit ([`evidence/omp2-code-intelligence.md`](../research/gateway-capabilities/evidence/omp2-code-intelligence.md)) found: the cache lives at `git rev-parse --git-path omp-kb` (`crates/kb/src/store.rs:105`), so each linked Git worktree builds its own index; child views exclude `.git` (ADR 0007) and `git rev-parse --show-toplevel` fails there, so a child cannot open the index; only `omp kb` and the `omp-kb` binary call it, no tool or Director does; the query shape (`crates/kb/src/graph.rs:115` `Query`) is untyped to callers; provenance is marked per symbol (`Resolution::Syntactic`) but not per relation. The owner's `CodeQueryIR`, `CodeIR`, `ChangeIR` and `VerificationIR` are not in code; they appear only in `docs/parked/2026-10-06-p14-p16-architecture-notes.md` as parked.

## Decision

1. **The index is named independently of Git**: (canonical primary root, base snapshot id and manifest hash from envd, producer name and version). Children open the parent's index read-only through the Environment; files a child changed form an overlay labelled `syntactic` until the parent reindexes after merge (CIX-03).
2. **One typed `CodeQueryResult`** (workspace identity, revision, fingerprint, per-relation origin and staleness), an evolution of `omp-kb`'s `Query`. Today `Query<'a>` derives only `Serialize` and borrows `revision`, `fingerprint` and `query` from the `Index` (`crates/kb/src/graph.rs:114-123`), so a child or a tool cannot deserialise it. `CodeQueryResult` owns its data and derives `Serialize` and `Deserialize`; the CLI, a future read-only agent tool and children use that one type. It has no field for model-derived relations (CIX-11). It replaces the `QueryIR` job (the owner's `QueryIR`, called `CodeQueryIR` in the cards) and nothing else. The other names of the owner's chain are not replaced by it; each keeps the type named here:
   - `CodeIR`: not a new type. `omp-kb::Index` (`crates/kb/src/graph.rs:83`) and `omp-ast` (`SummaryResult`, `crates/ast/src/summary.rs:73`); SCIP producers at `crates/kb/src/producer.rs:57-76`, tree-sitter symbols at `crates/kb/src/graph/syntax.rs:75`.
   - `DecisionIR`: not a new type. `ApprovalDecision` (`crates/contract/src/approvals.rs:193`) and the ADR 0053 judge verdict (`Accept`, `Reject`, `NeedsHuman`; ADR 0053 D1 and D4).
   - `ChangeIR`: not a new type. `Repo` (`crates/vcs/src/lib.rs:57`), `DiffOptions` (`crates/vcs/src/types.rs:151`), `HunkSelection` (`crates/vcs/src/types.rs:221`), `merge_worktree` (`crates/envd/src/workspace/operations.rs:812`) and `ChangeRequest` (`crates/forge/src/change.rs:63`). It becomes a type only when two crates must exchange a structure no existing artifact carries (card note, [deliverable 11](../research/gateway-capabilities/11-code-intelligence-and-scip-assessment.md) `:233`).
   - `VerificationIR`: a real type, but not this one: `CodeQueryResult` describes code relations, not test or CI results. It is defined inside ADR 0053 (section "VerificationIR (owner answer 2026-12-03, OQ-17)").
   - `ReviewIR`: a real type in its own record, `docs/adr/0082-review-session-and-findings.md` (proposed).
3. **Provenance is a contract on every relation**: authoritative (from a SCIP producer), syntactic (tree-sitter) or associative (advisory), and semantic or associative results never carry authority (CIX-05, CIX-10).
4. A read-only query surface for agents is added only on top of (1) and (2) (CIX-02).

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation)

Verdict: accepted narrowed. Decisions 2 and 3 are taken now (D3 limited to two origins); Decisions 1 and 4 stay proposed. Nothing here is built.

Why narrowed: only `omp kb` (`crates/app/src/kb_cmd.rs`, `crates/kb/src/main.rs`) uses `omp-kb` today, and ADR 0060 D9 keeps it out of retrieval, so D1 would add an `omp-kb` to envd dependency for a user that does not exist. The third origin, 'associative', has no producer (ADR 0060's S0 spike was NO-GO), so defining it now adds a contract nobody uses. D2 and D3 are small and fix real gaps: `Query<'a>` derives only `Serialize` and borrows from the index (`crates/kb/src/graph.rs:114-123`), and call and implementation edges found by the tree-sitter walk can be reported as indexed.

Decision text:

> Accepted in part 2026-12-16. Decisions 2 and 3 are accepted. `omp-kb`'s `Query<'a>` becomes an owned `CodeQueryResult` that derives `Serialize` and `Deserialize`. It carries the revision, the fingerprint, the `stale` flag, and an origin on every relation: `scip` or `syntactic`. Call and implementation edges found by the tree-sitter walk are marked `syntactic` even in files resolved by SCIP. No other origin is defined until something produces it. Decisions 1 and 4 stay proposed. Nothing outside `omp kb` uses `omp-kb` today, and ADR 0060 D9 keeps it out of retrieval, so sharing the index across views waits for O2 or for a Director that needs it. O1 stands as answered: CodeIR, DecisionIR and ChangeIR are existing types; VerificationIR is defined in ADR 0053 and ReviewIR in ADR 0082. Acceptance: no borrowed lifetime; a golden test reads the CLI's JSON back into `CodeQueryResult`; a test shows a tree-sitter-derived call edge marked `syntactic` in a SCIP-resolved file.

## Consequences

Children share one index without needing `.git`; stale bases are refused or flagged as `RevisionChangedDuringProducers` is today; authoritative symbol relationships never come from embeddings, text matching or an LLM. No SCIP exporter, Glean or Tantivy is introduced (CIX-04, CIX-08, CIX-09). The type replaces one name, not four. `omp-kb` has one importer outside its own crate today, `crates/app/src/kb_cmd.rs:8` (the `omp kb` command; the standalone binary is the other caller), so making `Query` owned and deserialisable changes a surface only the CLI reads. Three of the owner's names (`CodeIR`, `DecisionIR`, `ChangeIR`) get no new type, so no contract is added without a consumer; adding one later needs a new owner decision. The cost is two more decisions outside this record, `VerificationIR` in ADR 0053 and `ReviewIR` in ADR 0082, neither accepted; until they are, those two names have no type.

## Alternatives considered

Each child runs `omp kb update` (needs `.git`, repeats minutes of producer work). Copying `.git` into every view (excluded by ADR 0007). One global index server (a second control plane, ADR 0006). Building the four IRs as new layers (CIX-12). Options compared in [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md) section 3. (A) Existing types and ad hoc JSON for every name: not chosen, because JSON read by a tool and by children breaks when the shape changes. (B) One result type for all the names, which is what this record's first Decision 2 said: not chosen, because it mixes test evidence with code queries and leaves `DecisionIR` and `ReviewIR` uncovered. (C) One `CodeQueryResult`, existing types for three names and a real type each for `VerificationIR` and `ReviewIR`: accepted by the owner on 2026-12-03.

## Acceptance (from the cards)

Two children created at snapshot S receive the same index digest; a child edit never changes the parent's index; a query in a child names its base snapshot, overlay file count and whether any overlay file is `syntactic`; one crate-owned type is serialised by the CLI and a tool with golden tests. Added with the 2026-12-03 rewrite (not from a card): `CodeQueryResult` has no borrowed lifetime and derives `Serialize` and `Deserialize`, and a test deserialises the CLI's output as a child or a tool would.

## Owner questions

O1. Do the four IR names mean types you intend to build (OQ-17)? **Answered 2026-12-03: the owner accepts the combination in `docs/research/oq-17-ir-comparison.md`.** The owner's chain has six names: CodeIR, QueryIR (called CodeQueryIR here), DecisionIR, ChangeIR, ReviewIR, VerificationIR. CodeIR, DecisionIR and ChangeIR are NOT new types (existing `omp-kb` and `omp-ast`; `ApprovalDecision` and the ADR 0053 judge; `vcs`, `merge_worktree` and `ChangeRequest`). QueryIR becomes `CodeQueryResult`, an evolution of `omp-kb`'s `Query`. VerificationIR becomes a real type inside ADR 0053. ReviewIR becomes a real type in its own ADR. This narrows Decision 2, which says the result replaces all four: the decision text must be rewritten to match. O2. Approve a read-only agent query surface. **Open.**

## References

Cards CIX-02, CIX-03, CIX-05, CIX-10, CIX-11, CIX-12 in [deliverable 11](../research/gateway-capabilities/11-code-intelligence-and-scip-assessment.md); ADR 0007; ADR 0049; ADR 0060.
