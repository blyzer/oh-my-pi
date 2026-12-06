# ADR 0038 C2/C3: tool-argument stream matching (report)

Branch: feat/adr0038-c2-c3. Code HEAD for every result below: 3471a3d57a. Later commits in this file touch docs only.

## Commits (in order)
- 409a9a4 test(agent): pin tool-argument stream matching (RED tests, Step 1 report)
- e4be616 test(agent): collect decoder chunks per string (test collection shape only, as authorised)
- 6c5e49d feat(agent): match tool-argument strings before call_ready (C2 decoder and C3 wiring together; not split into separate commits)
- 837f232 fix(agent): accept unicode escape completing a surrogate pair (first fix: begin_escape rejected a pending high surrogate)
- 9c158f4 fix(agent): allow unicode escape after pending high surrogate (second fix: Escape::Start rejected the u of \uDE00)
- 91e295a refactor(agent): tidy tool-argument decoder for clippy
- b6913cb refactor(agent): simplify tool-argument decoder helpers
- 3471a3d style(agent): drop needless raw-string hashes in test (br#"den "# to br"den ", same bytes)

## RED evidence
- Step 1 on 409a9a4: just remote-plain-test omp-agent, exit 101. error[E0433]: cannot find type StreamingJsonStrings at stream_rules.rs:1116. The crate did not compile, so no behavioural RED was observed at that point.
- After 6c5e49d: exit 100, 381 passed, 1 failed. json_string_decoder_is_invariant_under_fragment_splits failed: left [AΩ], right [AΩ, 😀, prefix𝄞suffix]. Cause: begin_escape rejected any escape while a high surrogate was pending. Fixed in 837f232. A second failure (same assertion) came from Escape::Start rejecting the u of \uDE00. Fixed in 9c158f4.

## GREEN evidence (HEAD 3471a3d57a)
- just remote-plain-test omp-agent: TEST_EXIT=0. Summary: 382 tests run: 382 passed, 0 skipped.
  - json_string_decoder_is_invariant_under_fragment_splits: PASS
  - tool_argument_pattern_interrupts_before_call_ready: PASS
  - tool_scope_and_path_gate_use_decoded_json_string_values: PASS (unchanged test body, path-gate semantics unchanged)
- just remote clippy (workspace, --all-targets): CLIPPY_EXIT=0. The workspace has many pre-existing warnings; the exit is what the gate checks. For crates/agent/src/directors/stream_rules.rs, 3 warnings remain, all on pre-existing lines: 184 (pool lock temporary in match), 1212 (pending is_empty), 1308 (map().unwrap_or). No warnings on new code. No #[allow] added.
- cargo fmt --all -- --check (local; formatting only, no compile): FMT_EXIT=0.

## What the change does
- StreamingJsonStrings (crate-private): incremental JSON string decoder. State is bounded: container nesting as a 64-bit stack (depth limit 64), key/value position, the open escape, one pending high surrogate, and at most 3 bytes of a split UTF-8 scalar. Object keys are tracked but not emitted; values are emitted as chunks, with ends_string on the closing chunk.
- Malformed input (bad escape, lone surrogate, raw control character, unbalanced containers, nesting over 64) poisons the decoder: nothing further is emitted, and the existing call_ready check still runs for the call. call_ready is never skipped by the streaming path.
- Watch::fragment: ToolArgs fragments feed the decoder; each decoded chunk goes through the same DFA scan as text, keyed (3, call index, value index), with finish at each string end. Path-gated rules are not matched mid-stream because the paths are unknown until call_ready. call_ready and call_ready_with_match_text drop the per-call decoder state, and their key space (2, ...) is unchanged.

## Lint and fmt notes
- rustfmt config applied with rustfmt --edition 2024 --config-path rustfmt.toml on the file before each commit.

## Not run / gaps (be explicit)
- Not run: the full workspace test suite; only omp-agent (the crate that contains this code). Not run: per-commit intermediate test runs for C2 alone (C2 and C3 landed in one commit).
- Ledger facts 0038-G1 and 0038-G2: I could not locate their definitions in docs/adr/0038-stream-rules-as-a-director.md, docs/STATUS.md or docs/TASKS.md (grep returned nothing). I did not invent them. Coordinator must supply the wording.
- Residual gap, verdict divergence: mid-stream matching scans the raw decoded JSON string values. For tools that provide stream_match_text (edit, patch, apply-patch, write), call_ready scans only authored text. Text the projection excludes (removed rows, context rows, old text) can now interrupt during streaming where call_ready alone would pass. This is stricter, not weaker, but it is not identical to today's verdict. Closing it needs projection-aware streaming, which is not implemented.
- Residual gap: path-gated rules are only checked at call_ready, not mid-stream.
- Residual gap: the key/value distinction is structural tracking only; malformed JSON that still parses under serde_json at call_ready is handled by call_ready.
- Cost: call_ready still rescans every argument value, so each argument is scanned twice when no interrupt fires.
