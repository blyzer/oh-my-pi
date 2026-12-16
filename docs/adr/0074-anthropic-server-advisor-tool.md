# 0074. Anthropic server-side advisor tool as an opt-in hosted tool

Status: proposed
Date: 2026-11-20
Area: ai

Research: Anthropic advisor tool, beta (`https://platform.claude.com/docs/en/agents-and-tools/tool-use/advisor-tool`). Read against `omp2` at `b6fc45474c`.

**Review status.** Proposed. Not owner-approved. EGM round 1 ran on 2026-12-16 (design and zoom-out reviewers; the codebase reviewer returned no report); see "What the review changed". Not accepted: O1 to O4 are open.

## Answer in brief

- **Add one opt-in hosted tool, `HostedTool::Advisor`, lowered only by the Anthropic codec.** An executor model (for example `claude-sonnet-5-5`) consults a stronger advisor model (for example `claude-opus-5-5`) inside one request. Anthropic runs the advisor server-side. omp2 sends one tool entry and one beta header.
- **Behaviour change if accepted: none by default.** The tool is off unless a provider sets it.
- **Not the local advisor.** `crates/agent/src/directors/advisor.rs` reviews each turn in a separate request and injects notes. This record does not change it. The two can run together; the owner decides which to enable (O3).

## Context

### What the provider requires (from the doc)

- Request header `anthropic-beta: advisor-tool-2026-03-01`. The tool is in beta.
- Tool entry in `tools`: `{"type":"advisor_20260301","name":"advisor","model":"<advisor>","max_uses":N,"max_tokens":M}`.
- `max_uses`: advisor calls allowed per turn; unlimited by default. Past the cap the executor receives an `advisor_tool_result_error` with `error_code: "max_uses_exceeded"` and continues without advice.
- `max_tokens`: caps the advisor's output (thinking plus text) per call; minimum 1024.
- Response blocks: `server_tool_use` from the executor, then `advisor_tool_result`.
- Not read in full: the doc's cost-control and supported-pair sections. Both are UNVERIFIED here and are checked in S0.

### Where it attaches (verified in the tree)

- `HostedTool` is declared at `crates/ai/src/call.rs:849` with `WebSearch`, `CodeExecution` and `Retrieval`.
- The Anthropic codec lowers it at `crates/ai/src/codec/anthropic.rs:1423-1449`. `Retrieval` already fails closed there with `anthropic.hosted_retrieval.unsupported` (`:1446`). That is the precedent for a hosted tool a codec cannot carry.
- `HostedToolDefinition` (`anthropic.rs:414`) already has `kind`, `name` and `max_uses`. It has no `model` or `max_tokens`.
- `BetaSet` (`anthropic.rs:150`) is an ordered unique set with `header_value()`. The Messages path inserts betas before `project(...)` (`:2225-2240`), so one more beta needs no new header code.
- Three other codecs match `HostedTool` exhaustively (`gemini.rs:1178`, `openai_chat.rs:1582`, `openai_responses.rs:2937`), and the Anthropic codec is the fourth (`anthropic.rs:1437`). A new variant forces each to decide.
- Reuse search (2026-12-16): no generic provider-tool or provider-body passthrough exists in `crates/ai` or `crates/catalog`. `AnthropicCodec::with_betas` (`anthropic.rs:131`) is route-level. The request path inserts betas per request (`anthropic.rs:2147-2153`, `:2266-2269`), which is where the advisor beta would go. Gemini's `Retrieval` arm is a static adjustment, not an error (`gemini.rs:1182`). `openai_chat.rs:1567` is the only `capability_error` precedent among the other codecs (reviewer's reading; the OpenAI Responses codec has no error arm).

## Decision

1. Add `HostedTool::Advisor { model, max_uses, max_tokens }`.
2. Anthropic codec: emit the tool entry and insert `advisor-tool-2026-03-01` into the `BetaSet`. Reject `max_tokens` below 1024 with a typed capability error before sending.
3. Every other codec returns its existing unsupported-hosted-tool error for `Advisor`. No silent drop.
4. Configuration: an optional `server_advisor` table on the anthropic provider in the catalog, fields `enabled` (default false), `model`, `max_uses`, `max_tokens`. TOML, not YAML or JS. omp2's only extension surface is Python (ADR 0036).
5. Direct adapter only. Vertex and Bedrock reject it until the provider documents support.

## Options considered

- **A. Hosted tool on the Anthropic codec (chosen).** One request, one bill line, the provider owns the advisor loop.
- **B. Extend the local advisor director.** Already exists, but it costs a second request per turn and cannot see the executor mid-generation.
- **C. Do nothing.** Keeps the local advisor only.

## Slices

- **S0, measurement.** One recorded real request against the direct API with a sonnet executor and an opus advisor. Records the supported pairs, the response block shapes, and what the usage object reports for advisor tokens. No code merges before this exists.
- **S1.** `HostedTool::Advisor`, codec lowering, beta insertion, fail-closed arms in the other codecs, unit tests on the encoded body and header.
- **S2.** Decode `server_tool_use` and `advisor_tool_result` blocks, including `max_uses_exceeded`, and surface advisor token usage in cost accounting.
- **S3.** Catalog `server_advisor` table and validation.

## Open questions for the owner

- **O1.** Which executor and advisor pair is the default when `enabled` is true.
- **O2.** Default `max_uses` and `max_tokens`. Proposal: 2 and 2048, as in the request example.
- **O3.** Run alongside the local advisor director, or replace it.
- **O4.** Cost ceiling. The doc describes conversation-level limits that this record has not read.

Owner (2026-12-03): the missing S0 measurement is to be done to complete this ADR. O1 to O4 stay open.

## Acceptance tests

- Encoded body contains the `advisor_20260301` entry with the configured fields, and the header contains `advisor-tool-2026-03-01` exactly once when a beta is already present.
- `max_tokens` of 1023 is rejected before any network call.
- Each non-Anthropic codec returns its unsupported error for `Advisor`.
- A recorded `max_uses_exceeded` result decodes without ending the turn.

## What the review changed

EGM round 1, 2026-12-16, fresh-context reviewers with read-only personas. Two reports were recovered from the reviewers' transcripts because their final messages omitted them. The codebase reviewer returned no report. "Applied" means a factual correction made in Context above. "Open" means a design choice this record leaves to the owner (O1 to O4 and the S0 gate); the Decision text is unchanged.

| # | Reviewer, severity | Finding | Check against source | Disposition |
|---|---|---|---|---|
| 1 | design, Blocker | No Risks & Limits section, Goals or Non-goals; the cost analysis is unverified. | Reviewer's reading of `.claude/resources/document_standards/feature-spec-standard.md`; not re-checked. | Open |
| 2 | design, Major | "No behaviour change" is asserted, not tested: test 1 checks the header only when a beta is present, and no test checks a disabled config byte for byte. The Python `omp.HostedTool` enum (`crates/py/python/omp/provider.py:216`, pinned in `crates/py/tests/it/frozen_surface.rs:2301`) and the catalog `HostedToolBits` (`crates/catalog/src/capability.rs:423`, a `u8`) need decisions. | Confirmed: both surfaces exist as described. | Open |
| 3 | design, Major | Decision 3 assumes an existing unsupported-hosted-tool error in each other codec. | Confirmed for Gemini: its `Retrieval` arm is a static adjustment (`gemini.rs:1182`). Other codecs: reviewer's reading. | Applied in Context; Decision 3 open |
| 4 | design, Major | "One bill line" is unsupported. `ServerToolUsage` counts only web search and fetch. The local director writes `Usage` nodes with `Kind=advisor` (`crates/agent/src/directors/advisor.rs`). S2 contradicts the claim. | Not verified by the coordinator. | Open: S0 must record usage for both models |
| 5 | design, Major | Decisions 2 and 5 lack evidence. The 1024 floor comes from a provider page the record did not read, and S0 does not measure it. Vertex and Bedrock are Anthropic Messages wire variants that share the lowering (`crates/ai/src/codec/anthropic.rs:98-103`, `:119`), so "direct only" needs a discriminator the record does not name. | Confirmed for the wire variants; the floor is unmeasured as written. | Open |
| 6 | design, Major | S0 has no output schema, pass or fail criteria, spend cap or failure-mode probe, and D1, D2 and D4 are fixed before it runs. | Reviewer's reading. | Open |
| 7 | design, Major | The hosted advisor and the local advisor can both run on one turn. `omp_ai::settings::AI_ADVISOR_ENABLED` exists, and `server_advisor.enabled` would have no precedence rule. | Confirmed: `AI_ADVISOR_ENABLED` exists. | Open (O3) |
| 8 | design, Major | Streamed `server_tool_use` and `advisor_tool_result` blocks would decode as `Fallback` and replay as opaque proofs, so a `max_uses_exceeded` result would not reach the loop as an error. | Reviewer's reading of `anthropic.rs`; not re-checked. | Open |
| 9 | design, Major | A stored advisor block replayed after the tool is removed (config off, model change, failover) is not addressed. | Reviewer's reading. | Open |
| 10 | design, Major | A withdrawn beta or an unsupported model pair returns a 400 with no typed error and no allowlist, and the catalog accepts any model string while O1 is open. | Reviewer's reading. | Open |
| 11 | design, Major | `max_uses_exceeded` needs a transcript notice and a per-turn count. | Reviewer's reading. | Open |
| 12 | design, Major | Commit `baf9deee1b` says "the owner accepted the ADR whole", but that line concerns 0061. Its 0074 change adds two lines and no acceptance. | Confirmed from the commit. | Applied: this record is not owner-accepted |
| 13 | design, Minor | The `pause_turn` path (`crates/agent/src/loop.rs:59`) has no test. | Reviewer's reading. | Open |
| 14 | zoom-out, High | Reuse: no generic provider-tool passthrough exists, and `with_betas` is route-level. | Confirmed (`anthropic.rs:131`). | Applied in Context |
| 15 | zoom-out, High | Decision 2's "no new header code" should say the advisor beta goes through the per-request insert. | The per-request inserts exist (`anthropic.rs:2147-2153`, `:2266-2269`). | Open (wording) |
| 16 | zoom-out, High | Decisions 2 to 5 detail an unmeasured beta; S2 and S3 come too early; O4 (cost ceiling) should gate S1, not sit open beside it. | Reviewer's reading. | Open |
| 17 | zoom-out, Medium | Rejection of Option B (extend the local director) is not quantified. | Reviewer's reading. | Open |
| 18 | zoom-out, Low | The cited `omp2` commit differs from this tree, and the status line, body and owner note disagree. | Reviewer's reading (the research commit exists). | Open |

The codebase reviewer's report is missing. Findings 1 to 18 are the evidence for keeping this record Proposed. Its S0 measurement and its O1 to O4 answers are not in this record.

## Status in omp

Not started. S0 is the first slice.
