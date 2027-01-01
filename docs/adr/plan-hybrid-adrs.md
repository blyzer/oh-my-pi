# Plan: Hybrid ADRs for omp2 Edit Engine

**Goal:** Minimal, low-token ADRs that make the most important edit-engine decisions enforceable and discoverable for agents, without over-documenting evolving code.

**Recommended ADRs (5 total, all new):**

| ID | applies_to | One-line decision | Verify sketch (proposed tests) | Effort |
|----|------------|-------------------|--------------------------------|--------|
| 0100 | crates/edit/**, crates/ast/** | Edits MUST be anchored by content hash (hashline or equivalent) and staged in a revisioned Session before any host write. | `cargo test --test edit_anchoring` (new) + `rg -A5 "anchor|hashline|Session::stage" crates/edit` | Low |
| 0101 | crates/edit/** | Conflict resolution MUST use typed rebase (Fail/RebaseNonOverlapping/ForceReplace) with three-way diff over base/head/proposal; never silent best-effort writes. | `cargo test --test edit_conflict` (new) + `rg "RebasePolicy|conflict|three_way" crates/edit` | Low |
| 0102 | crates/edit/**, crates/driver/** | Model-facing edit errors MUST match the exact v1 error strings where possible; richer omp2 errors must be wrapped with the legacy string as prefix. | `cargo test --test edit_errors` (new) + `rg -o 'Error::.*"(.*)"' crates/edit | sort | uniq` | Medium |
| 0103 | crates/edit/** | There MUST be exactly one production composition point that assembles the dialect, authority, and staging; no second stack in tests or sub-crates. | `rg "compose|EditHost::new" crates/edit` + `cargo test --test edit_composition` (new) | Low |
| 0104 | crates/ast/**, crates/edit/** | Tree-sitter resolution (omp-ast + tree-sitter-rust) MUST be the only block-resolution mechanism; no fallback to regex or line-offset edits in production paths. | `rg "tree_sitter|omp_ast|resolve_block" crates/ast crates/edit` + test rejecting regex-based edit in production mode (new) | Low |

**Open risks/gaps**
- Verify tests do not exist yet; they must be written before the ADRs can be considered enforceable.
- Some 1.x error strings and exact 1.x behavior could not be verified because 1.x TypeScript sources were not found in this repository.
- The current omp2 `EditMode` trait is more flexible than the 1.x single-engine approach; this is good for extensibility but risks agents inventing new dialects that break the "one production composition" rule.

**Suggested next concrete steps on the omp2 branch**
1. Write the 5 new test modules referenced in the Verify sketches (`crates/edit/tests/edit_anchoring.rs`, etc.).
2. Create the 5 ADR files in `docs/adr/` using the table above.
3. Add a lightweight ADR Guard workflow to `.github/workflows/adr-guard.yml` that runs the Verify commands for touched ADRs.
4. Update AGENTS.md to point to these 5 ADRs instead of repeating the rules.
5. Run the Verify sections locally and fix any failures before merging the ADR files.

This plan keeps token usage low for agents while making the most important edit-engine decisions enforceable and discoverable.
