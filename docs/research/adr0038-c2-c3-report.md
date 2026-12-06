# ADR 0038 C2/C3 — Step 1 (RED tests)

## Code read (stream_rules.rs)
- `Watch::fragment` (~998-1001) returns `StreamVerdict::Pass` for `StreamSource::ToolArgs`; tool-argument text is never scanned on fragment arrival.
- Call-ready path (~939-993): `call_ready_segments` / `call_ready_values` scan the decoded values only at call-ready time, then `finish`.
- `collect_json_strings` (~471-479) walks a parsed `serde_json::Value`, so it only sees complete, already-decoded strings.

## Added failing tests (crates/agent/src/directors/stream_rules.rs, test module)
- `json_string_decoder_is_invariant_under_fragment_splits`: fixed-seed LCG splits (256 per document) over documents with \n, \", \\, \uXXXX and surrogate pairs; compares against serde_json. Uses `StreamingJsonStrings`, which does not exist yet.
- `tool_argument_pattern_interrupts_before_call_ready`: pattern `forbidden` split across two ToolArgs fragments must interrupt before call_ready.

## RED result
`just remote-plain-test omp-agent` -> exit 101.
- `error[E0433]: cannot find type \`StreamingJsonStrings\` in this scope` at stream_rules.rs:1116, so omp-agent (lib test) fails to compile.
- Because of the compile error, the behavioural RED of `tool_argument_pattern_interrupts_before_call_ready` has not yet been observed separately. It is expected to fail, since `fragment` returns Pass for ToolArgs.

## Not done
No implementation (Step 2 not started).
