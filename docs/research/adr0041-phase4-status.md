# ADR 0041 phase 4: implementation status

Branch: feat/adr0041-phase4 (base origin/omp2 at a8a081e99c)
Commits: 1139bc43b9 docs(research): plan ADR 0041 phase 4 slices; 7e06e01e4b feat(adr0041): print flow, blob delivery, TERN_BLOB_DIR
Plan: docs/research/adr0041-phase4-plan.md

## Implemented (code only, not yet compiled)
- S1 print flow: omp_chat::present_print_flow / print_flow_wanted (crates/chat/src/tsp.rs), used by crates/app/src/print_mode.rs (present_flow_response). Text-mode stdout is unchanged unless stdout is a Tern terminal with the flow feature and no multiplexer.
- S2 blob delivery: image nodes carry blob (sha256) instead of src (crates/chat/src/cards/read.rs). Surface ships verb b and q blobs with a 3 s inline fallback, epoch reset, and content-address check (crates/chat/src/tsp.rs). Bytes come from omp_tui::resolve_image_source (new, crates/tui/src/imagereg.rs).
- S3 TERN_BLOB_DIR: write-aside into the cache directory, never creating it (crates/chat/src/tsp.rs, host.rs).
- Encoder::blob unit test (crates/tui/src/tsp/frame.rs).
- Tests added in crates/chat/src/tsp.rs (blob ledger, cache, print flow) and read.rs (describe).

## Not done
- S4 stylesheet: recommended as declined in the plan; no code, no ADR text change yet.
- ADR 0041 Status in omp, STATUS.md row, TASKS.md line: not updated (Docs Ledgers).
- Remote compile and tests: NOT run. remote-probe passed (exit 0). A check-pkg omp-tui attempt was rejected locally because timeoutMs exceeded the tool limit; it was not retried.
- No pull request opened. No merge. Owner merge conditions unmet.
- Real Tern behaviour (image draw, flow in print output, TERN_BLOB_DIR) unverified.

## Next
1. Remote: just remote check-pkg omp-tui, omp-chat, omp-app; then remote-plain-test for each.
2. Update ADR 0041 Status in omp, STATUS.md row, TASKS.md:326, and the TERN_BLOB_DIR sentence in Decision item 6.
3. Open PR feat/adr0041-phase4 -> omp2 only after green checks; merge only per owner conditions.
