# ADR 0084: Provider capabilities beyond the wire protocol

- Status: the owner accepted placements 1 to 3 as core and placement 4 as extension on 2026-12-09 (`4c643fa167`, #942). The owner confirmed Q3 on 2026-12-24: verify V1 to V6 before acceptance, and V7 with its extension. Documentation and beta-version checks are recorded below. Placement 5 remains open. Q2 is moot since the owner decided placement 2 on 2026-12-25 (local capability specified in ADR 0087, Proposed). The EGM family review ran on 2026-12-24. On 2026-12-25 the owner accepted placement 1 revision 2, authorizing S2 to S5 and the marker-cap half of S6 only, subject to R12's remaining gates. Built on 2026-12-25 and 2026-12-26: S2 (the off switch, `807377af76`), S3 (scopes, `9009a26b55`), S4 (the ceiling and the omission records, `33d573130f`), S5 (telemetry in the receipts, `5b2b317cd3`) and the marker-cap half of S6 (`c71777ae5c`). Each ran on the remote runners (omp-ai, omp-driver and the dependents pass; clippy clean on the changed lines); omp-e2e has seven known failures that fail the same way on the commit before S2 (the runner sandbox cannot raise loopback; checked on BuildBuddy on 2026-12-26). An OpenAI-route review of 2026-12-26, partial and not owner-reviewed, found two defects in the built slices; both are fixed in `8978d750d7`, and Devin and Codex, which the review did not name, followed in `407eba8fef` (see "Review of S2 to S6"). S7, the `auto` re-keying half of S6 and every production `CachePoint` producer are not built. Parts of placement 1 predate it: a catalog `CachePolicy` (`crates/catalog/src/policy.rs:752-772`), default Anthropic cache retention (`crates/ai/src/settings.rs:560-571`) and four-marker placement (`crates/ai/src/codec/anthropic.rs:1837-1928`). See "Placement 1 cache policy (draft, 2026-12-24)". On 2026-12-26 the owner authorized the M3 slice (strip explicit `CachePoint` parts under Off, the privacy ceiling and `disable_prompt_caching`, recorded as `PolicyDisabled`, not counted toward the cap). That authorization does not cover a production `CachePoint` producer, the `auto` re-keying half of S6, or S7. Built in `c1ed923de5`, local only and not attested.
- Status: the owner accepted placements 1 to 3 as core and placement 4 as extension on 2026-12-09 (`4c643fa167`, #942). The owner confirmed Q3 on 2026-12-24: verify V1 to V6 before acceptance, and V7 with its extension. Documentation and beta-version checks are recorded below. Placement 5 remains open. Q2 is moot since the owner decided placement 2 on 2026-12-25 (local capability specified in ADR 0087, Proposed). The EGM family review ran on 2026-12-24. On 2026-12-25 the owner accepted placement 1 revision 2, authorizing S2 to S5 and the marker-cap half of S6 only, subject to R12's remaining gates. Built on 2026-12-25 and 2026-12-26: S2 (the off switch, `807377af76`), S3 (scopes, `9009a26b55`), S4 (the ceiling and the omission records, `33d573130f`), S5 (telemetry in the receipts, `5b2b317cd3`) and the marker-cap half of S6 (`c71777ae5c`). Each ran on the remote runners (omp-ai, omp-driver and the dependents pass; clippy clean on the changed lines); omp-e2e has seven known failures that fail the same way on the commit before S2 (the runner sandbox cannot raise loopback; checked on BuildBuddy on 2026-12-26). An OpenAI-route review of 2026-12-26, partial and not owner-reviewed, found two defects in the built slices; both are fixed in `8978d750d7`, and Devin and Codex, which the review did not name, followed in `407eba8fef` (see "Review of S2 to S6"). S7, the `auto` re-keying half of S6 and every production `CachePoint` producer are not built. Parts of placement 1 predate it: a catalog `CachePolicy` (`crates/catalog/src/policy.rs:752-772`), default Anthropic cache retention (`crates/ai/src/settings.rs:560-571`) and four-marker placement (`crates/ai/src/codec/anthropic.rs:1837-1928`). See "Placement 1 cache policy (draft, 2026-12-24)". On 2026-12-26 the owner authorized the M3 slice (strip explicit `CachePoint` parts under Off, the privacy ceiling and `disable_prompt_caching`, recorded as `PolicyDisabled`, not counted toward the cap). That authorization does not cover a production `CachePoint` producer, the `auto` re-keying half of S6, or S7. Built in `c1ed923de5` (Anthropic) and `fdbcb430d5` (Bedrock and Responses), local only and not attested.
- Earlier status (2026-12-09 draft, superseded): Proposed. The owner had not accepted any placement below.
- Scope: which provider-hosted capabilities the harness core must model, and which stay in extensions. Wire codecs are covered by ADR 0049 and ADR 0059; this ADR covers the behaviour that sits on top of them.

## Context

A wire codec translates requests and responses. Several provider features change how the harness must behave even when the wire is identical: they change request shape, cost, who executes a tool, and how long remote state lives. ADR 0059 added providers as catalog data and codec hooks, and it left these capabilities unmodelled.

Research was run on 2026-12-09 against the vendors' public docs as fetched that day. Nothing was tested against live APIs. Claims marked *unverified* below must be checked against the live pages before acceptance.

## Capability groups

### A. Prompt caching (Anthropic, OpenAI, Gemini)

| Provider | Breakpoints | TTL | Notes |
|---|---|---|---|
| Anthropic Messages | up to 4 explicit `cache_control` blocks, or one automatic block; 20-block lookback | 5 min (refreshed on use) or 1 h at 2x write cost | writes 1.25x, reads about 0.1x. Minimum cacheable prefix: corrected 2026-12-24, per model, 512 to 4,096 (`docs/research/adr0084-verification-2026-12-24.md`) |
| OpenAI Responses | implicit, or explicit `prompt_cache_breakpoint` on newer models; 1,024-token minimum prefix for GPT-5.6 and later (the minimum for earlier models varies with request settings) | `prompt_cache_options.ttl`: `30m` (default) or `12h`; older models `in_memory` or `24h` | writes 1.25x and 2.5x, reads 0.1x. Column mapping: corrected 2026-12-24 as GPT-5.6 and later versus earlier models; no per-SKU map (`docs/research/adr0084-verification-2026-12-24.md`) |
| OpenAI Chat | implicit caching and documented `prompt_cache_breakpoint` on text parts | retention depends on the model and request settings | Corrected 2026-12-24 from the full create schema. This is documentation evidence, not a codec claim. |
| Gemini | none explicit; implicit on 2.5+; explicit `cachedContents` on Gemini 3 and 2.5 | implicit best-effort (about 24 h); explicit defaults to 1 h, billed for storage | |

### B. Programmatic tool calling

| Provider | Support | Requirements |
|---|---|---|
| Anthropic | yes | code execution tool `code_execution_20260120` or later; `allowed_callers` on each tool; not on Haiku 4.5 |
| OpenAI Responses | yes | `programmatic_tool_calling` tool; `allowed_callers` per tool; model-written JavaScript runs in a sandbox |
| OpenAI Chat | no programmatic-tool type in the documented create schema | The full schema lists function and custom tools, without `allowed_callers` (checked 2026-12-24). |
| Gemini | no sandbox-to-client-function calling documented in the guides read | Python only, 30 s limit. Code execution combines with Google Search and custom functions. The guide does not mark this combination preview (corrected 2026-12-24). |

### C. Hosted agents, environments and cloud machines

- **Anthropic Managed Agents** (beta, header `managed-agents-2026-04-01`): versioned agent, environment, and session resources. Sessions get a fresh container; `idle` does not mean done; `vault_ids` carry MCP OAuth credentials.
- **OpenAI**: containers for Code Interpreter and hosted shell (expire; `expires_after` anchored on last activity, 20 min in examples); beta Agents API with `openai_hosted` sandboxes (provisioning, then connected; files in `/workspace/outputs` become artifacts; sandbox deleted after 1 h idle).
- **Cursor cloud agents** (v1 API): durable agent with runs; `env.type` `cloud`, `pool` or `machine`; `bc-` client IDs make creates idempotent; self-hosted workers make outbound connections only.
- **Devin** (v3 sessions API and ACP WebSocket): statuses `new`, `claimed`, `running`, `exit`, `error`, `suspended`, `resuming`; `max_acu_limit`; parent and child sessions.
- **Gaps**: Devin machine and snapshot controls, Cursor's full run-status set, and Windsurf or Devin Desktop local capabilities were not confirmed.

### D. Batch, background and hosted tools

- **Batch**: OpenAI `/v1/batches` (24 h window, 50% discount, `expired` status); Anthropic `/v1/messages/batches` (100k requests or 256 MB, results 29 days); Gemini `batchGenerateContent` (`JOB_STATE_EXPIRED` after 48 h).
- **Background**: OpenAI `background: true` with completion windows `soonest`, `2h`, `8h` (confirmed 2026-12-24, with discounts on `2h` and `8h`). Gemini Interactions API `background=true` is a current capability of the GA API (confirmed 2026-12-24); the Deep Research agent is preview.
- **Hosted tools**: OpenAI `web_search` (GA) and `code_interpreter`; Anthropic `web_search_20260209` (not ZDR-eligible by default) and `code_execution_20260521` (30-day retention; 1,550 free hours per month, then $0.05 per container-hour).
- **Files and stores**: Anthropic Files out of beta (persist until deleted); Gemini Files auto-deleted after 48 h; Gemini File Search stores persist indefinitely; OpenAI vector stores and `file_search`.

## Required state (all groups)

- Provider-side identifiers: agent, environment, session or run, container, batch, response, interaction, cache, store, and file IDs.
- A lifecycle state machine per remote object. `idle`, `exit`, `provisioning` and `expired` each mean something different and must not collapse into "done".
- Deadlines: expiry times for files, containers, batch results, background responses and stores. The harness must copy results out before the deadline.
- Stream cursors (`Last-Event-ID`, stored-event cursors) so resumes neither drop nor replay events.
- Replay rules: Anthropic `pause_turn` requires the paused assistant message replayed unchanged.
- Idempotency keys per remote create.
- Cost counters for budgets (ACUs, container hours, cache writes).

## Proposed placement (placements 1 to 4 accepted; placement 5 not decided)

Accepted on 2026-12-09 for placements 1 to 4 (see Status); placement 5 was not named in the acceptance.

1. **Core, request builder:** cache breakpoints, TTLs and the cache-key policy. These change request shape and cost on every turn.
2. **Core, tool loop:** programmatic tool calling, including `allowed_callers` enforcement and routing each call back to the harness's own executor. The model-side code runs remotely, but the harness still owns every tool invocation.
3. **Core, job ledger:** a durable record of remote job IDs, deadlines and copy-out of results. Batch, background and file-expiry handling belong here because a crash must not lose work.
4. **Extension, hosted environments:** Managed Agents, OpenAI hosted sandboxes, Cursor cloud and Devin sessions. Each is a separate remote task system with its own API and lifecycle, the same reason service integrations sit in extensions (ADR 0049).
5. **Core, capability declaration:** a typed capability table per provider and model, so the loop can refuse an unsupported feature before the request is sent instead of failing mid-turn.

## Open questions for the owner

1. Accept placements 1 to 3 as core, and 4 as extension?
2. Is Gemini's absence of programmatic tool calling acceptable, or should the capability table mark it unsupported?
3. Which of the *unverified* items must be confirmed before acceptance?

## Verification plan

Before acceptance: confirm each *unverified* item against the live pages; run an Elephant-Goldfish review on at least two providers' families; and check beta flags and dates on the day of acceptance.

## Consequences

Accepting placements 1 to 3 adds state to the core loop. Accepting 4 keeps hosted environments out of core and makes them extension-owned, with the core providing only the job ledger contract.

## Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation)

Source: the council's conditional-decisions review of 2026-12-16, read against the docs only; the code was not re-checked. Nothing here is built.

- **Deferred:** Q2 (Gemini programmatic tool calling), Q3 (which unverified items to confirm) and placement 5. The verification plan comes first.
- Next slice: Run the verification plan. Q3 blocks it.

## Verification plan, detailed (2026-12-24)

Written at the owner's request of 2026-12-24. The owner subsequently confirmed the Q3 list. The record below distinguishes completed document checks from the pending EGM review.

### Answer to question 3 (owner, 2026-12-24)

Confirm before acceptance every *unverified* item that feeds a placement the owner accepted as core (placements 1 to 3). An item that feeds only placement 4 (extension) is confirmed when that extension is written. The owner confirmed this list on 2026-12-24. V1 to V6 are the items to confirm before acceptance. V7 waits for the extension.

| Id | Claim to confirm | ADR line | Feeds | Confirm before acceptance |
|---|---|---|---|---|
| V1 | Anthropic minimum cacheable prefix, per model. The record has 512 to 4096 tokens from a snippet. | 19 | Placement 1 | yes |
| V2 | OpenAI Responses: which model generations take the explicit `prompt_cache_breakpoint` and the `30m` and `12h` TTLs, and which take `in_memory` and `24h`. | 20 | Placement 1 | yes |
| V3 | Gemini has no programmatic tool calling: code execution is Python only with a 30 s limit, and the `google_search` tool combination is not code calling tools. The page was partly read. | 31 | Placement 2, question 2 | yes |
| V4 | OpenAI Chat has no programmatic tool calling and no explicit cache breakpoints. Both are absence claims from the pages read. The text does not mark them *unverified*; they are listed because an absence claim from a partial read carries the same risk. | 21, 30 | Placements 1 and 2 | yes |
| V5 | OpenAI background completion windows `2h` and `8h` exist, and their release status. | 44 | Placement 3 | yes |
| V6 | Gemini Interactions API `background=true` is GA. | 44 | Placement 3 | yes |
| V7 | Devin machine and snapshot controls; Cursor's full run-status set; Windsurf and Devin Desktop local capabilities. | 39 | Placement 4 | no; confirm when the extension is written |

### Method

1. For each item, fetch the vendor's current documentation page on the day of the check. Record the URL, the fetch date and the sentence that decides the claim.
2. Give each item one result. CONFIRMED: the page says what this record says. CORRECTED: the page says something else; record the new value. UNCONFIRMED: the page does not decide the claim.
3. An UNCONFIRMED item that feeds placements 1 to 3 gets one live request against the provider, if a key is available. Record the request and the response status, never the key. If no key is available, the item stays UNCONFIRMED and blocks acceptance of the part it feeds.
4. An absence claim (V3, V4) is CONFIRMED only when the page that lists the provider's tools or parameters was read in full. The result names that page.
5. Write the results to `docs/research/adr0084-verification-<date>.md`, one row per item. Change the capability tables in this ADR only after that file exists, and only for CORRECTED items.

### Beta flags and dates

On the day of acceptance, check these identifiers against the vendor pages and record each as current, renamed or retired:

- `managed-agents-2026-04-01` (line 35).
- `code_execution_20260120` (line 28).
- `web_search_20260209` and `code_execution_20260521` (line 45).
- The OpenAI beta Agents API and the `openai_hosted` sandboxes (line 36).
- The Gemini Deep Research agent preview (line 44).

### Elephant-Goldfish review

Run the review on two provider families: Anthropic and OpenAI. They carry all three core placements (caching, programmatic tool calling, and batch and background). Use the comprehension, design critic and implementation readiness personas, each in a fresh context, with the results file as input. Gemini is covered by V3, V6 and question 2.

### Order and exit

1. Q3 answered: the owner confirmed the list on 2026-12-24.
2. Run V1 to V6 and the beta-flag check, and write the results file.
3. Run the Elephant-Goldfish review.
4. Decide question 2 from the V3 result, and placement 5 from the confirmed table.

The plan is done when every item marked "yes" is CONFIRMED or CORRECTED, the review has run, and the results file is committed.

## Verification run 2026-12-24

The owner confirmed V1 to V6 on 2026-12-24. Results and primary sources are in `docs/research/adr0084-verification-2026-12-24.md`.

V1 to V4 are CORRECTED. V5 and V6 are CONFIRMED. The beta-version checks are also recorded. No live inference request was sent.

These results describe current documentation. They do not establish undocumented provider behaviour or existing OMP codec support.

The EGM family review ran later on 2026-12-24 (section "EGM review of 2026-12-24"). Placements 1 to 3 remain accepted as core. Q2 and placement 5 remain open. No implementation started.

## EGM review of 2026-12-24

The plan above asks for a review on two provider families, Anthropic and OpenAI, by three personas. It ran on 2026-12-24 on `openai-codex/gpt-6.1-sol`. These are provisional council findings, not owner decisions.

### Method and limits

- First attempt: three fresh reviewers read the ADR and the results note through truncated tool output. The comprehension and design reviewers reported that they could not complete a source-grounded review. The implementation-readiness reviewer finished a review from partial reads.
- Second attempt: a fresh comprehension reviewer and a fresh design critic each read eleven short exact snapshots of this ADR and the results note, all in full. The readiness review was not repeated on the snapshots, so its ruling rests on its first-pass reads. It did not audit executor internals or journal schemas.
- The reviewers did not re-fetch the vendor pages and sent no live request. Gemini is covered by V3, V6 and question 2, not by a persona.

### Verdict

READY-AFTER-FIXES for the evidence note only. This is not implementation approval. Two text fixes are applied above: the OpenAI minimum prefix at the Responses row now names GPT-5.6 and later, and the placement heading now says which placements are accepted.

### Findings that need an owner decision

1. **Placement 2 and the locked vendor-tool rule.** Anthropic `code_execution` and OpenAI Responses `programmatic_tool_calling` run on vendor servers. `AGENTS.md:580` locks "No vendor server-side tools (lock-in)". Routing later function calls back to the harness does not remove the hosted dependency. Accepting placement 2 does not waive the lock, and placing the work in an extension (placement 4) does not either. The owner must reject or defer these two mechanisms, or amend the lock through its process. A local embedded CPython tool loop would be a different capability, not either vendor's feature. The OpenAI Chat finding does not show Responses support.
2. **Placement 3 has no ownership contract.** The journal must own the durable job record and the driver must compose the work. The text does not yet name journal events, separate Anthropic and OpenAI batch transition tables, crash reconciliation, idempotent creation, polling ownership, cancellation, deadlines, or what completes a result copy-out.

### Readiness per core placement

- **Placement 1, request builder: READY-AFTER-FIXES.** The wire seams exist: `cache_control` at `crates/ai/src/codec/anthropic.rs:249-257`, `prompt_cache_breakpoint` at `crates/ai/src/codec/openai_responses.rs:161-164`, and the cache key and retention options at `crates/ai/src/codec/openai_chat.rs:426-431`. Missing: a typed policy for breakpoint choice, TTL defaults, cache-key stability, model eligibility, and what happens on an unsupported combination. Needed proof: exact serialized payloads, and an unchanged payload when caching is off. Correction (2026-12-24, after a code read): a typed `CachePolicy` already exists inside the catalog wire policy. What is missing is codec reads of its fields and a written decision. See the placement 1 draft below.
- **Placement 2, tool loop: NOT-READY.** The executor seam exists (`ExternalToolExecutor`, `crates/agent/src/dispatch.rs:297`). The normalized `ToolCall` has only an id, a name and arguments (`crates/ai/src/event.rs:30-37`), so nothing carries the caller or enforces `allowed_callers`. Finding 1 above must be decided first.
- **Placement 3, job ledger: NOT-READY.** See finding 2.

### Smallest first slice

Anthropic cache request shaping for one explicitly supported model and TTL, in `crates/ai/src/codec/anthropic.rs`, after the placement 1 policy is written. Proof: fixture assertions for the agreed payload, and an unchanged request when caching is off. No live cache-hit claim. It does not depend on placement 5.

## Placement 1 cache policy (draft, 2026-12-24)

Provisional. This section is a draft for an EGM readiness review. It is not an owner decision, and it authorizes no production change. Nothing in it is implemented by this change. It answers the "Missing" list at line 169 for Anthropic first and OpenAI Responses second. For OpenAI Chat it covers only the retention and key options. Gemini is out of scope.

Sources: the capability table (lines 19 to 21), `docs/research/adr0084-verification-2026-12-24.md` rows V1, V2 and V4, and the code ranges named below, read on 2026-12-24. A statement with no row or line is marked as an open question (P1-Q). No vendor page was re-fetched and no request was sent.

### What the code already has (read 2026-12-24)

Line 3 says no implementation is recorded, and line 169 lists the policy as missing. The code read shows that part of placement 1 exists. The lines above are not edited here; the review must reconcile them.

| Layer | Exists | Where |
|---|---|---|
| Catalog policy | `CachePolicy`: `control_format`, `supports_long_retention`, `prompt_cache_mode` (documented as Bedrock), `minimum_tokens`, `maximum_checkpoints`, `breakpoint_ttl`, `supports_breakpoints`, `supports_key`. `PromptCacheBreakpointTtl` has one value, `30m`. | `crates/catalog/src/policy.rs:752-772`, `:82-89`, `:145-166` |
| Catalog capability | `PromptCacheCapabilities` (retention bits, minimum prefix, maximum breakpoints), derived from the policy and the cache prices. | `crates/catalog/src/capability.rs:433-453`, `crates/catalog/src/compile.rs:5397-5438` |
| User setting | `ai_cache_retention`: `auto` (default), `none`, `short`, `long`. | `crates/catalog/src/settings.rs:237-247`, `:1313-1316` |
| Request intent | `ChatRequest.cache_retention: Setting<CacheRetention>` (`Request`, `Session`, `Short`, `Long`), the `ContentPart::CachePoint` part, and `CallAffinity.prompt_cache`. | `crates/ai/src/call.rs:979-990`, `:1068-1069`, `:604-605`, `:227-236` |
| Setting to intent | `auto` becomes `Prefer(Short)` when the codec name is `anthropic` or `bedrock-converse`, and stays unset otherwise. `none` becomes `Require(Request)`. | `crates/ai/src/settings.rs:560-571` |
| Router | A set `cache_retention` adds the requirement `chat.prompt_cache`, Required or Preferred, checked against `chat.prompt_caching`. | `crates/ai/src/router.rs:1081`, `:1157-1168`, `:1188` |
| Anthropic codec | `CacheControl` with `ttl` `5m` or `1h`. Automatic placement of at most four markers. Explicit `CachePoint` marks the previous block. The codec reads no `policy.cache` field. | `crates/ai/src/codec/anthropic.rs:180-223`, `:1390`, `:1532`, `:1664-1671`, `:1761-1928` |
| Responses codec | A `CachePoint` sets `prompt_cache_breakpoint {mode: "explicit"}` only when `supports_breakpoints` is true. `prompt_cache_options {mode, ttl}` takes its TTL from the catalog. `prompt_cache_retention` is `24h` for `Long` when `supports_long_retention` is true. `prompt_cache_key` comes from the call affinity. | `crates/ai/src/codec/openai_responses.rs:162-164`, `:226-249`, `:694-705`, `:2743-2770`, `:3172-3205` |
| Chat codec | `OpenAiOptions.prompt_cache_key` and `prompt_cache_retention`, sent as `prompt_cache_key` and `prompt_cache_options {retention}`. A `CachePoint` is a capability error. A set `cache_retention` with neither option is a capability error. | `crates/ai/src/codec/openai_chat.rs:425-434`, `:586-589`, `:670-675`, `:814-817`, `:1043-1046`, `:1251`, `:1888-1893` |
| Driver | `--prompt-cache-key` becomes `HeadlessOptions.prompt_cache_key` and then `CallAffinity.prompt_cache`. The driver chooses no breakpoint and no TTL. | `crates/app/src/cli.rs:1998-2000`, `crates/driver/src/headless/kernel.rs:213-214`, `:3080-3081` |

Not found: a production producer of `ContentPart::CachePoint` (`git grep CachePoint -- crates` shows codecs, code that matches on the part, tests and the stored-conversation variant at `crates/ai/src/session/conversation.rs:199` only); a read of `supports_key`, `minimum_tokens` or `maximum_checkpoints` outside the Bedrock codec and the catalog compiler; a `12h` TTL value; among the tests read, one that compares a whole cache payload with a literal.

### 1. Typed policy shape and owners

The draft adds no second policy type. The policy is the existing three-part shape, with each part owned by one layer (`AGENTS.md:218`: providers are catalog data; `AGENTS.md:16`: the driver composes).

- **Catalog (provider and model facts):** `CachePolicy` (`crates/catalog/src/policy.rs:752-772`). It says what a route accepts. It holds no caller intent.
- **Request intent (caller):** `Setting<CacheRetention>`, explicit `CachePoint` parts, and `CallAffinity.prompt_cache` (`crates/ai/src/call.rs`).
- **Driver:** composes the affinity key and the resolved setting into the call. It never picks a block or a TTL string.
- **Codec:** turns intent plus catalog policy into wire fields. It holds no per-model table.

Draft additions, none built:

| Addition | Type | Source |
|---|---|---|
| `PromptCacheBreakpointTtl::TwelveHours` (`12h`) | catalog enum variant | V2 |
| The Anthropic codec reads `supports_long_retention` before it writes `1h`, and treats `maximum_checkpoints` as a cap at or below four | codec reads of existing fields | line 19; `anthropic.rs:1768-1770` |
| The `auto` default keys on a catalog fact, not on a codec name | replaces the match at `crates/ai/src/settings.rs:562-566` | `AGENTS.md:218`; P1-Q1 |
| `CacheOmission` reason: `ModelNotEligible`, `LongRetentionUnsupported`, `BreakpointsUnsupported`, `BudgetExceeded`, `BlockNotCacheable` | recorded outcome, item 6 | P1-Q6 |

### 2. Breakpoint selection

**Anthropic.** The documented limits are four explicit `cache_control` blocks and a 20-block lookback (line 19). The draft adopts the rule already in `budget_cache_breakpoints` (`anthropic.rs:1837-1928`) as the policy:

1. Explicit markers come first and use the budget. They are kept in wire order (tools, then system, then messages).
2. Free slots are filled in this fixed order: the last cacheable block of the final user-role message; the last cacheable system block; the last tool; the last cacheable block of the previous user-role message.
3. The total never exceeds four. Cacheable blocks are text (not empty), image, document, tool use and tool result. Thinking blocks and hosted-tool replay blocks are not (`anthropic.rs:1789-1803`).
4. Placement is a function of the lowered body only, so the same request gives the same markers (`anthropic.rs:1855-1856`, test at `:4091`).

One part of the current rule is not adopted as written: explicit markers beyond four are dropped, earliest first, with no record (`anthropic.rs:1876-1884`). Item 6 applies to it.

**OpenAI Responses.** No automatic breakpoint. Caching without a breakpoint is implicit and provider-side (line 20). An explicit `CachePoint` marks the preceding content part, only when the catalog sets `supports_breakpoints` (`openai_responses.rs:2744-2756`). The verification note records no maximum breakpoint count for OpenAI (P1-Q2).

**OpenAI Chat.** No breakpoint in this policy. V4 records that the schema documents `prompt_cache_breakpoint` on text parts; the codec rejects `CachePoint` (`openai_chat.rs:1251`), and this draft keeps that.

### 3. TTL defaults and allowed values

| Provider | Allowed | Default in this draft | Source | Code today |
|---|---|---|---|---|
| Anthropic | `5m`, `1h` | `5m`. `1h` only for `Long` and only when the catalog sets `supports_long_retention`. | line 19 | `Long` maps to `1h`; `Request`, `Session` and `Short` map to `5m` (`anthropic.rs:212-223`). No catalog gate. |
| OpenAI Responses, GPT-5.6 and later | breakpoint `ttl` `30m`, `12h` | `30m`. `12h` only for `Long`. | V2 | The TTL comes from the catalog, not from the retention; only `30m` exists (`openai_responses.rs:3185-3192`, `policy.rs:82-89`). |
| OpenAI Responses, earlier models | `prompt_cache_retention` `in_memory`, `24h` | field omitted (provider default). `24h` only for `Long` and `supports_long_retention`. | V2 | Same (`openai_responses.rs:3172-3184`). `in_memory` is never sent. |
| OpenAI Chat | retention as the route's adapter option gives it | field omitted | line 21 says retention depends on model and settings | `openai_chat.rs:1888-1893` |

`Session` has no documented provider value. The draft maps it to the short value, as the code does. An explicit `CachePoint(Request)` also becomes a `5m` marker today (`anthropic.rs:1664-1665`); see P1-Q3.

### 4. Cache-key stability (OpenAI `prompt_cache_key`)

- The key is the opaque value in `CallAffinity.prompt_cache`. The codec sends it unchanged, on Responses (`openai_responses.rs:3197-3205`) and on Chat (`openai_chat.rs:670-675`), and omits it when the route sets `disable_prompt_caching`.
- The key is constant for one invocation or session. It does not change per turn.
- The key must not contain or be derived from a credential, token, account or user identifier, prompt text, file path, host name or time. `call.rs:227-231` already states that no affinity value is a secret; this rule adds the volatile-data ban.
- No key is derived by default. When the caller gives none, the field is absent. This is today's behaviour; P1-Q4 asks if the driver should supply one.
- `supports_key` exists in the catalog and no codec read of it was found. The draft adds no gate on it until P1-Q5 is answered.

### 5. Model eligibility

The source is the catalog, per route and model: `CachePolicy`, compiled into `chat.prompt_caching`. Codecs hold no model table.

- **Anthropic:** the V1 per-model minimum goes into `prompt-cache-minimum-tokens`. Today that key is set only in the `amazon-bedrock` block (`crates/catalog/compat/classes/anthropic.kdl:199-296`); the direct provider file sets only `supports-long-cache-retention`, on one residue block (`crates/catalog/compat/providers/anthropic.kdl:21-33`). The minimum is data for the capability table, not a request gate: V1 records that a prompt below the minimum is processed without caching and without an error.
- **OpenAI:** the vendor publishes no per-SKU map (V2). Eligibility for explicit breakpoints and the `30m` or `12h` TTL is the documented generation boundary, GPT-5.6 and later, written as a catalog revision rule. Earlier generations take `prompt_cache_retention` only. Today the compat data sets `supports-prompt-cache-breakpoints` and the `30m` TTL only for two Daybreak aliases (`crates/catalog/compat/providers/openai.kdl:78-84`); see P1-Q7.
- **Unknown model:** a model with no catalog cache fact is not eligible. No breakpoint, TTL or retention field is sent for it. A `Prefer` intent is omitted and recorded; a `Require` intent is rejected (item 6). For Anthropic this differs from today, where every model on the `anthropic` codec gets markers under `auto` (P1-Q1).

### 6. Unsupported combinations

The intent strength decides, and it already exists as `Setting::Prefer` and `Setting::Require` (`router.rs:1157-1168`).

| Case | `Require` | `Prefer` |
|---|---|---|
| Model not eligible | reject before send, capability error | omit all cache fields, record `ModelNotEligible` |
| `Long` without long-retention support | reject | send the short value, record `LongRetentionUnsupported` |
| `CachePoint` where breakpoints are unsupported | reject | omit the breakpoint, record `BreakpointsUnsupported` |
| More than four Anthropic markers | reject | drop the earliest, record `BudgetExceeded` |
| `CachePoint` after a block that cannot be cached, or with no block before it | reject (today: `anthropic.cache_point.block_unsupported`, `anthropic.cache_point.orphan`, `anthropic.rs:1668`, `:1763`) | same |

Rule: a request never goes out with a cheaper or dearer cache shape than the intent asked for without a record. Three current paths break this rule and are in scope for later slices: the `1h` marker with no catalog gate (`anthropic.rs:212-223`), the silent drop beyond four markers (`anthropic.rs:1876-1884`), and the Responses `Long` retention that becomes nothing when unsupported (`openai_responses.rs:3183`). The Responses codec already records dropped fields as `ResponsesAdjustment::Dropped` (`openai_responses.rs:3210-3212`). No equivalent was read in the Anthropic codec (P1-Q6).

### 7. Default, and the payload when caching is off

- **Default:** unchanged from today. `ai_cache_retention` is `auto`. On Anthropic this places `5m` markers; on OpenAI it sends no cache field unless a key, a retention option or a `CachePoint` is given. The draft does not make Anthropic caching opt-in, because that would change cost for routes that cache today. It also does not claim the owner chose "on"; see P1-Q1.
- **Off:** `ai_cache_retention none` gives `Require(Request)`, and the Anthropic codec then places no automatic marker (`anthropic.rs:1776-1787`).
- **Byte identity:** every cache field is an `Option` that is skipped when empty (`anthropic.rs:255-257`; `openai_responses.rs:162-164`, `:694-705`; `openai_chat.rs:814-817`). The rule: for the same request, the serialized body with caching off equals, byte for byte, the body with `cache_retention` unset, and contains none of `cache_control`, `prompt_cache_breakpoint`, `prompt_cache_options`, `prompt_cache_retention`, `prompt_cache_key`. The existing test counts markers and does not compare bytes (`anthropic.rs:4113-4120`).
- Explicit `CachePoint` parts are honoured even when the setting is `none` (`anthropic.rs:1782`). "Off" in this draft means no automatic marker; P1-Q8 asks if it must also strip explicit ones.
- The `prompt-caching-scope-2026-01-05` entry in the static OAuth beta lists (`anthropic.rs:56-74`) does not vary with the cache setting and is outside this policy.

### 8. Acceptance

Fixture tests in each codec's test module. Each builds a fixed request, serializes the body, and compares it with a literal JSON document. None sends a request, and none claims a cache hit.

| Test | Asserts |
|---|---|
| `anthropic_cache_off_body_equals_unset_body` | `Require(Request)` and unset give identical bytes; no `cache_control` |
| `anthropic_cache_short_exact_payload` | the four positions of item 2, each `{"type":"ephemeral","ttl":"5m"}` |
| `anthropic_cache_long_exact_payload` | the same positions with `"ttl":"1h"`, with `supports_long_retention` true |
| `anthropic_cache_long_unsupported_is_recorded_or_rejected` | item 6, row 2, for `Prefer` and `Require` |
| `anthropic_explicit_cache_point_exact_payload` | explicit marker kept; automatic markers fill the rest |
| `responses_cache_off_exact_payload` | no cache field, with and without `disable_prompt_caching` |
| `responses_breakpoint_30m_exact_payload` | `prompt_cache_breakpoint` on the part; `prompt_cache_options {"mode":"explicit","ttl":"30m"}` |
| `responses_breakpoint_12h_exact_payload` | the same with `12h`; needs the new enum value |
| `responses_retention_24h_exact_payload` | `prompt_cache_retention: "24h"` on an earlier-generation policy |
| `responses_prompt_cache_key_exact_payload` | the affinity key, unchanged |
| `responses_breakpoint_on_ineligible_model` | item 6, rows 1 and 3 |
| `chat_cache_off_exact_payload` | no `prompt_cache_key`, no `prompt_cache_options` |
| `chat_key_and_retention_exact_payload` | both options as configured |
| `chat_cache_point_is_rejected` | capability error |

Existing tests that these extend, not replace: `anthropic.rs:4030-4159` (count, order, determinism, TTL substring), `openai_responses.rs:4530`, `:4848`, `:4892`, `:4914`, `:5028`, and `openai_chat.rs:4927`.

### 9. First slice (P1-S1)

- **Scope:** Anthropic only. One model: Claude Sonnet 5.5, which V1 lists with a 512-token minimum. One TTL: `5m`.
- **First file:** `crates/ai/src/codec/anthropic.rs`, test module only (it starts at line 3490).
- **Change:** add `anthropic_cache_off_body_equals_unset_body` and `anthropic_cache_short_exact_payload`. No production line changes, because the `5m` placement exists.
- **Proof:** both tests pass; the literal payload matches item 2; the off payload has no `cache_control`. No live cache-hit claim. No dependence on placement 5.
- **Not in the slice:** `1h`, the catalog gate, the omission record, OpenAI. Each is a later slice and each waits for the open question that governs it.

This slice is smaller than the one at line 175, because the request shaping that line asks for is already in the codec.

### Open questions (placement 1)

- **P1-Q1.** Anthropic caching is on by default through a codec-name match (`crates/ai/src/settings.rs:562-566`), for every model on that codec. Does the owner keep "on by default"? Should the default move to a catalog fact, and should an unknown model then lose its markers? Either answer changes billing for some routes.
- **P1-Q2.** OpenAI's maximum number of explicit breakpoints per request is not in the verification note. The Responses codec sets no limit.
- **P1-Q3.** Should `CachePoint(Request)` produce no marker instead of a `5m` marker? Should `Session` stay mapped to the short value?
- **P1-Q4.** Should the driver supply a default `prompt_cache_key` when the caller gives none? If yes, the value must come from a non-secret, per-session identifier; which one is not decided. Length and character limits for the key are not in the verification note.
- **P1-Q5.** `supports_key` is compiled but no codec read was found. Is it meant to gate the key on OpenAI-compatible third-party routes?
- **P1-Q6.** Where is an omission recorded for the Anthropic codec, and which layer shows it to the user or the journal? Only the Responses adjustment list was read.
- **P1-Q7.** Which catalog rule gives GPT-5.6 and later models `supports-prompt-cache-breakpoints`? The compat files show it only for the Daybreak aliases. The compiled `crates/catalog/data/catalog.postcard` was not inspected.
- **P1-Q8.** Must `ai_cache_retention none` also strip explicit `CachePoint` parts? No production producer of that part was found, so the case may be unreachable today.
- **P1-Q9.** `none` resolves to `Require(Request)`, which adds a Required `chat.prompt_cache` requirement (`router.rs:1162-1167`) and, on the Chat codec, meets the check at `openai_chat.rs:586-589`. Whether an earlier step clears the setting for such routes was not read (`crates/ai/src/provider/builtin.rs:2093-2159` looks related). If it does not, turning caching off can fail a request.
- **P1-Q10.** The Responses codec sets an item-level `cache_control` for every `CachePoint`, without reading `control_format` (`openai_responses.rs:2757-2769`). Whether a later step removes it for first-party OpenAI routes was not read.
- **P1-Q11.** The Chat codec sends retention as `prompt_cache_options {retention}`. V2 names `prompt_cache_retention` and V4 names `prompt_cache_breakpoint` with `mode` and `ttl`. Neither row confirms the field the codec sends.
- **P1-Q12.** Does `1h` on Anthropic need a per-model catalog fact, or is it valid for every model that accepts `5m`? Line 19 gives the price and no model list.
- **P1-Q13.** The catalog id for the first-slice model was not read. The fixture must use the id the catalog compiles for Claude Sonnet 5.5.

### Readiness review of the draft (2026-12-24)

Two fresh-context reviewers on `anthropic/claude-sonnet-5-5`, an implementation-readiness reviewer and a design critic, read this draft as exact snapshots and checked its code citations. This is provisional council review, not an owner decision.

- **Verdicts.** Readiness reviewer: not ready to build as written. Its description of the existing code is accurate, but its first slice repeats existing tests. Design critic: READY-AFTER-FIXES as a policy draft, not ready as a basis for production change.
- **P1-S1 overlaps existing tests.** The off-equals-unset case is covered at `anthropic.rs:4113`, the `5m` TTL at `:4123`, and the explicit point at `:4159`. The only new assertion is the exact marker literal `{"type":"ephemeral","ttl":"5m"}` with no `scope` key. A non-duplicative test-only slice: extend `:4113` to assert byte-equal bodies for `Unset` and `Require(Request)`, and extend `:4123` to assert the exact marker literal.
- **Item 6 against item 7.** `none` resolves to `Require(Request)` (`settings.rs:568`), so the "not eligible + Require → reject" row would fail an off request on an unknown model. "Off" must never add a routing requirement (P1-Q9).
- **Billing-change list incomplete.** Two more changes come from the draft itself: catalog-unknown models lose the `5m` markers they get today, and the `1h` gate turns a request that works today into a rejection.
- **No owner for the omission record (P1-Q6).** Only Responses has a mechanism (`ResponsesAdjustment::Dropped`).
- **"Off" is defined two ways.** It is claimed byte-identical, yet explicit `CachePoint` parts are still sent under `none` (P1-Q8).
- **Layer ownership.** The `auto` default branches on codec names in `settings.rs:563`, against the rule that provider facts are catalog data.
- **Non-blocking.** Dropping the earliest explicit markers removes the most reusable prefix. Caller-supplied `prompt_cache_key` values cannot be checked against the "must not contain" list. Prompt caching is consistent with the vendor-tool lock (`AGENTS.md:580`), because it runs no tool on vendor servers.
- **Owner decisions.** P1-Q1 (caching on by default, and the default for unknown models), the `1h` gate, degrade or reject on too many markers, Responses `Long` retention on unsupported models and the `12h` TTL, P1-Q3, P1-Q4 (a driver default `prompt_cache_key`), and P1-Q8 (whether `none` strips explicit points).
- **Council can settle.** "Off" adds no routing requirement, the omission-record owner, the complete delta table, the cache-key rule split, and the P1-Q12 evidence read.
- **Next.** The test-only slice above can start now. Production changes wait on the owner decisions.

## Owner decisions of 2026-12-25 on placement 2 and P1-Q1

Owner answers given in a form on 2026-12-25, relayed by the agent; the quoted notes are the owner's own words.

- **Placement 2: keep the local execution boundary (owner, 2026-12-25; this replaces the owner's earlier answer of the same day).** Owner text: "Maintain the local execution boundary. Reject vendor-hosted programmatic tool calling and code execution. Introduce a provider-independent local programmatic tool orchestration capability using isolated runtimes, typed contracts, scoped capability authorization, resource budgets, and auditable tool dispatch. Preserve ordinary external model inference and authorized client-side tool calling. Do not permit silent fallback to vendor-hosted execution."
  - Rejected: Anthropic `code_execution` and OpenAI `programmatic_tool_calling`, and any other vendor-hosted code execution (consistent with `AGENTS.md:580`).
  - To build: a provider-independent local programmatic tool orchestration capability. It runs model-written orchestration in isolated runtimes, calls tools through typed contracts, authorizes each capability within a scope, enforces resource budgets, and records every tool dispatch for audit.
  - Preserved: ordinary external model inference, and client-side tool calling that is authorized.
  - Forbidden: any silent fallback to vendor-hosted execution. When the local capability cannot run, the request fails or degrades visibly; it never routes to a hosted tool.
  - Superseded: the earlier answer (a local loop in the embedded CPython runtime behind an on/off setting). The runtime choice and any setting are now part of the design, constrained by the locked runtime rules.
  - Status of placement 2 (advisor ruling, 2026-12-25): vendor mechanisms rejected; the local capability is specified in ADR 0087 (Proposed); question 2 (Gemini programmatic calling) is moot.
- **P1-Q1: prompt caching stays on by default.** Owner note: "Keep prompt caching enabled by default, with provider-, model-, and session-scoped configuration. Support disabling caching, configurable TTL, automatic cache optimization, cache hit/miss telemetry, and enforcement of applicable privacy and data-retention policies. Preserve OMP1's ability to deactivate caching." These become requirements on the placement 1 policy: settings scoped per provider, per model and per session; an off switch; a configurable TTL; automatic breakpoint optimization; hit and miss telemetry from provider usage fields; and a privacy and retention check before caching (for example no long TTL where a retention policy forbids it).
- **Still open:** P1-Q3, P1-Q4, P1-Q8, the `1h` gate and Responses `Long` retention.

## Placement 1 cache policy, revision 2 (2026-12-25)

Accepted by the owner on 2026-12-25. This section holds the council's revised policy for placement 1, with the twelve amendments of the advisor ruling of 2026-12-25 applied in the text. Acceptance authorizes S2 to S5 and the marker-cap half of S6 only, subject to R12's remaining gates. Where it differs from "Placement 1 cache policy (draft, 2026-12-24)", this section supersedes the draft. Draft items 2 and 5 stand except where R4 and R0 change them.

**Sources and limits.**
- Council: code read on 2026-12-25. No vendor page was fetched and no request was sent.
- Advisor: checked the disputed claims against current source. It ran no tests and fetched no vendor page.
- Bare file names: `anthropic.rs`, `bedrock.rs`, `openai_responses.rs` and `openai_chat.rs` are under `crates/ai/src/codec/`. `settings.rs`, `router.rs`, `receipt.rs` and `call.rs` are under `crates/ai/src/`, unless a line gives another path. `policy.rs` and `compile.rs` are under `crates/catalog/src/`.

**Review record.**
- A reviewer and a judge each returned "incorrect" on the council draft. The advisor upheld both verdicts in substance and did not accept the draft as written. The amendments are in the text below.
- **Not upheld: the judge's file-extension finding.** It does not reproduce. The council draft cites `docs/py/08-context.md:170`, that file contains no `xml`, and the citation is correct. Nothing changed for it.
- Not verified by the advisor: the reviewer's findings on id-prefixed wildcards and on reason-id registration. The lookup the advisor read handles only exact keys and `provider/*`. `ReasonId` is a string newtype (`receipt.rs:46`), and no registry was looked for.
- Council citations the advisor did not open: `receipt.rs:558-562`, the journal readers and the decoder ranges in R7, and the Anthropic test lines in R11.
- Written when the amendments were applied, and not by the council or the advisor: the session-value path in R1 and the test names marked "(added)" in R11. The advisor required the path to be stated and named the cases to test. The path was checked against `crates/driver/src/headless/kernel.rs:372-376` and `crates/driver/src/registry.rs:1330` only.

### R0. What the owner text answers

- **P1-Q1, on by default: answered.** `auto` stays the default (`crates/catalog/src/settings.rs:1314-1316`).
- **Default for unknown models: not answered.** The owner text says "on by default". It does not say whether the default may move to a catalog fact. So `auto` keeps today's codec match (`settings.rs:562-566`): every model on the `anthropic` and `bedrock-converse` codecs gets `5m` markers. Draft item 5's "unknown model: not eligible" stays withdrawn. Moving `auto` to a catalog fact is the open second half of P1-Q1 (see the owner questions below). It is not in any ready slice.
- **Configurable TTL: answered.** Every scope can set the `short` or `long` class, and provider and model keys can name a literal (R3). `12h` is never a default and the `long` class never maps to it. `12h` has no production path today (R3), so S7 waits on the owner.
- **Off switch and OMP1 parity: answered.** The `none` value stays, and so does its import path `legacy.path providers.cacheRetention` (`crates/catalog/src/settings.rs:1327-1329`). No crate reads `PI_CACHE_RETENTION` (`docs/py/08-context.md:170`), and this revision does not add it.
- **Not answered:** the second half of P1-Q1, P1-Q3, P1-Q4, P1-Q8, the `1h` gate, Responses `Long` retention, and the review's "degrade or reject on too many markers".

### R1. Settings shape and scope precedence

| Variable | Type | Flags | Scope | Values |
|---|---|---|---|---|
| `ai_cache_retention` (exists) | scalar | `archive` | global | `auto`, `none`, `short`, `long` |
| `ai_cache_retention_scoped` (new) | `Kv` | `archive` | `provider/*` (provider), `provider/model-id` (model) | `auto`, `none`, `short`, `long`, or a TTL literal (R3) |
| `ai_cache_retention_session` (new) | scalar | `session` | session | `inherit` (default), `auto`, `none`, `short`, `long` |
| `ai_cache_retention_ceiling` (new) | `Kv`, empty by default | `archive` | `*`, `provider/*`, `provider/model-id` | `none`, `short`, `long` (R5) |

**Key grammar.**
- Keys are an exact `provider/model-id` or a `provider/*` wildcard, as in `ai_retry_fallback_chains` (`settings.rs:878`).
- Role keys are not accepted.
- `*` is valid only in `ai_cache_retention_ceiling`.
- An exact model key beats `provider/*`, as in the fallback lookup (`settings.rs:166-185`).
- Each new `Kv` variable has a validate function that rejects any other key or value.

**Flags.**
- The session variable copies `ai_account_pins` (`flags: session`, `crates/ai/src/account/pin.rs:19-27`). It is journaled and restored on resume. It is never archived, and project cfg cannot reach it.
- No new variable has the `project` flag. `ai_cache_retention` is `archive` only today too. A repository cannot change the user's cache cost or retention.

**Scope order.** Session, then model, then provider, then global. The full resolution order, highest first:
1. intent the caller set explicitly on the request
2. the session variable, unless it is `inherit`
3. the model key
4. the provider key
5. `ai_cache_retention`
6. `auto`

The ceiling (R5) then clamps the result. The ceiling is not a precedence level: no scope can raise a value above it.

**Two passes.** The council draft resolved once, only when `cache_retention` was `Unset`. That cannot be built: the pass before routing already sets a value from the global setting, so the pass after routing (`apply_call`, `settings.rs:584-594`), which fills only when `Unset` (`:560`), would never apply a provider or model key.
- **Before routing** (`crates/driver/src/headless/kernel.rs:372-376`, codec `None`). This pass stays as today for routing, apart from the `none` change in R2. It uses only the session and global values. It marks the value it sets as derived from settings, and records whether the value came from the session variable or from the global one.
- **After routing** (`apply_call`). This pass resolves the full order again whenever the value is not explicit caller intent. It receives the resolved provider id and model id for the key lookup.
- **Scoped values never re-route.** After the route is chosen, provider and model keys can only change the TTL class or set Off on that route.
- **`cache_limit` and the ceiling are computed outside the `Unset` guard.** Explicit caller intent cannot bypass them.
- **Session value path.** The settings used after routing are a snapshot built with the stack (`crates/driver/src/registry.rs:1330`, `:1778`). A session value set later is not in that snapshot. The pass before routing reads the live `con` on every request, so it carries the session value on the request through the mark above. The pass after routing takes the session value from the mark, the model, provider and ceiling values from the snapshot, and the global value from the live pass (amended 2026-12-26 to match S3 as built, on the owner's form answer for S3-1). S3 ships a test for a session value set after the stack is built.

### R2. Off switch (settles P1-Q9)

- New request field `ChatRequest.cache_limit: CacheLimit` with `Off`, `Short` and `Unlimited` (the default). It is not a `Setting`. The router's requirement builder (`router.rs:1076-1081`, `push_setting` at `:1157-1168`) never reads it, so Off adds no routing requirement.
- `none` at any scope sets `cache_limit = Off` and leaves `cache_retention` `Unset`. The arm `CacheRetentionSetting::None => Setting::Require(CacheRetention::Request)` (`settings.rs:568`) is removed. Settings never produce `Require(Request)`. A caller may still set it explicitly.
- A ceiling of `none` also gives Off. So does the route flag `capability_limits.disable_prompt_caching` (`crates/catalog/src/provider.rs:743-744`), in every codec.
  - Today two places read that flag, both for the key only: Responses (`openai_responses.rs:3197`) and Chat (`openai_chat.rs:670`).
  - Honouring it on Anthropic and Bedrock is new work in S2 and needs tests (R11).
  - No bundled compat file sets the flag.
- Under Off every codec sends **no automatic cache field**:
  - no automatic marker (Anthropic, Bedrock)
  - no `prompt_cache_key`, whether it comes from the affinity or from adapter options
  - no `prompt_cache_retention` and no `prompt_cache_options`
  - no Responses request-level `cache_control`
- **Exception: explicit `CachePoint` parts.** M3, built in `c1ed923de5`, strips them under Off, the privacy ceiling and the route flag. No slice may add a production `CachePoint` producer. The advisor found none outside codec lowering and the stored-conversation round trip.
- `Require(Short)` or `Require(Session)` from the caller under Off is rejected before sending (R5).
- Defects this fixes (read 2026-12-25):
  - Router: `none` adds a Required `chat.prompt_cache`, so an off request fails on a model without `chat.prompt_caching`.
  - Chat: `none` with no adapter key or retention is a capability error (`openai_chat.rs:586-589`).
  - Responses: `none` sends `cache_control {"type":"ephemeral"}` when `control_format = Anthropic`, because the check is only `!Unset` (`openai_responses.rs:3193-3196`).
  - Responses and Chat: `none` still sends the affinity `prompt_cache_key` (`openai_responses.rs:3197-3205`, `openai_chat.rs:670-675`).
- Off writes no omission record, because it was asked for. Telemetry records `cache_state = off` when the codec sent no cache field (R7).

### R3. TTL configuration and allowed values

Every scope sets a class, `short` or `long`. Provider and model keys can also name a literal.

| Route | `short` | `long` | Literals a key accepts | Code today |
|---|---|---|---|---|
| Anthropic Messages | `5m` | `1h` | `5m`, `1h` | `CacheTtl::from_retention`, `anthropic.rs:215-223`, no catalog gate |
| Bedrock Converse | default cache point | `1h` when `supports_long_retention`; otherwise the default cache point, recorded | `5m`, `1h` | `bedrock.rs:559-579`, already gated on the catalog at `:565-566` |
| Responses, every model | field omitted (provider default `in_memory`) | `24h` when `supports_long_retention`; otherwise omitted and recorded | `in_memory`, `24h` | `openai_responses.rs:3172-3184` |
| Responses, explicit breakpoint | `ttl` from the catalog, `30m` only | not available | none until S7 | sent only when the request carries an explicit breakpoint (`openai_responses.rs:2744-2756`, `:3185-3192`); only `30m` exists (`policy.rs:82-89`) |
| OpenAI Chat | adapter option only | adapter option only | none | `openai_chat.rs:1888-1893` |
| Gemini | out of scope | | | |

- `Session` maps to the short value, as it does today.
- **The `long` class keeps today's mapping on Responses**, on GPT-5.6 and later too: `24h` when `supports_long_retention`, otherwise omitted and recorded. Whether `Long` should mean something else there is an open owner question.
- **`12h` is reachable only as a literal, and only after S7.** It needs a new `PromptCacheBreakpointTtl::TwelveHours` value. The breakpoint `ttl` is sent only with an explicit breakpoint, and nothing produces such a breakpoint in production. So `12h` has no path today, and S7 is not authorized. Writes at `12h` cost 2.5 times the base input rate (V2).
- A literal the route does not accept: the codec sends the value for the literal's class (`5m`, `30m` and `in_memory` are short; `1h`, `12h` and `24h` are long) and records `Substituted {from, to}`. Until S7, `30m` and `12h` are outside every route's set, so this rule covers them.
- Whether `1h` needs a catalog fact is the open `1h` gate (R9).

### R4. "Automatic cache optimization", concretely

It means three things. Two already exist.

1. **Breakpoint placement: exists.**
   - Anthropic: `budget_cache_breakpoints` (`anthropic.rs:1857-1928`) places at most four markers in a fixed order (draft item 2), and the same body always gets the same markers.
   - Bedrock: up to `min(maximum_checkpoints, 2)` cache points, on the last user message and on the system blocks (`bedrock.rs:559-579`).
   - Responses: nothing placed. Caching is implicit, on the provider side.
2. **Stable prefix ordering: exists.** Scribe slot bands, with volatile facts never in a stable prefix (`AGENTS.md:581-583`, `crates/contract/src/slots.rs:9`).
3. **Catalog caps: new.** The Anthropic codec caps markers at `min(maximum_checkpoints, 4)`.
   - Today the cap is the constant `MAX_CACHE_BREAKPOINTS` (`anthropic.rs:1770`).
   - An absent `maximum_checkpoints` means 4 on the Anthropic codec. No class sets the value outside `on "amazon-bedrock"`, so no direct Anthropic route changes today.
   - Plumbing: `budget_cache_breakpoints(body, ttl)` takes no policy and returns nothing (`anthropic.rs:1857`). S4 makes it return the markers it dropped, for the `BudgetExceeded` record (R8). The marker-cap half of S6 passes the catalog cap in.

Not included:
- Keying `auto` on a catalog fact. This is the open second half of P1-Q1.
- Skipping prompts below the minimum. V1 says such a prompt is processed without caching and without an error, so the marker costs nothing. A skip would need a token count before sending.
- Keep-alive refresh requests.
- Raising the TTL automatically.
- Deriving a key automatically (P1-Q4).

Optimization never changes the TTL class or the cost class on its own.

### R5. Privacy and retention check

**Inputs.**
- `ai_cache_retention_ceiling`. It is empty by default. The most restrictive matching entry wins.
- The route's `disable_prompt_caching` flag.

With no ceiling entry and no route flag, nothing is enforced.

No managed or admin config layer exists. The `con` origins are Default, Archive, Project, Inherited, Class, Session, Script, Engagement and Host (`crates/con/src/layers.rs:26-56`). So the ceiling is a user archive value. A source managed by an organisation is out of scope.

**Who does what.** Settings compute `cache_limit` as the lower of the ceiling and the off switch, outside the `Unset` guard (R1). The codec enforces it.

| Intent | `cache_limit = Short` | `cache_limit = Off` |
|---|---|---|
| `Prefer(Long)`, or a long literal | send the short value; record `Substituted`, reason `RetentionCeiling` | no cache field |
| `Require(Long)` | reject before sending, typed error `prompt_cache.retention_ceiling` | reject |
| `Prefer(Short)` or `Prefer(Session)` | send | no cache field |
| `Require(Short)` or `Require(Session)` | send | reject |
| `prompt_cache_key` | send | strip |

**What it blocks.** Long TTLs (`1h`, `12h`, `24h`) under `short`, and every automatic cache field under `none`. It does not read prompt content. Rules on key content are producer rules (R6).

**What it does not block.**
- `short` still retains: the provider keeps the cached prefix for the short TTL. Only `none` stops retention.
- Explicit `CachePoint` parts are stripped under Off, the privacy ceiling and the route flag (M3, `c1ed923de5`) (R2).

### R6. Cache-key rule split (settled)

- **(a) Codec-enforced.** Send `CallAffinity.prompt_cache` unchanged. Omit it under Off and on a route with `disable_prompt_caching`. The codec never derives a key.
- **(b) Producer contract, which no codec can check.**
  - A key holds no credential, token, account or user identifier, prompt text, file path, host name or time.
  - A key stays the same for one session.
  - The producer owns the check. Today the driver passes `--prompt-cache-key` through unchanged (`crates/driver/src/headless/kernel.rs:213-214`, `:3080-3081`).
  - If the owner adopts a driver default (P1-Q4), it must ship with a test that the key comes from an identifier that is not secret and lasts one session.
  - Values from the caller cannot be checked. The doc comment on `CallAffinity` (`call.rs:227-236`) states this contract.
- Telemetry records whether a key was sent, never its value (`cache_key_sent`, R7).

### R7. Telemetry from provider usage fields

**Canonical fields.** `Usage.cache_read_tokens`, `cache_write_tokens` and `cache_write_1h_tokens` (`receipt.rs:138-154`). They are plain `u64`, so a count the provider did not report reads as 0.

**Decoders.**
- Anthropic: `cache_read_input_tokens`, `cache_creation_input_tokens` and `cache_creation.ephemeral_1h_input_tokens` (`anthropic.rs:3270-3330`).
- Responses: `input_tokens_details.cached_tokens`, taken out of the input count (`openai_responses.rs:963-982`). Responses reports no write field.
- Chat: `cached_tokens` and `cache_write_tokens` (`openai_chat.rs:2433-2468`).

**Already recorded.** `turn.receipt@1` stores `cache_read` and `cache_write` (`crates/journal/src/data.rs:711-717`). It is read by:
- the invalidation notice (`crates/chat/src/notices/cache.rs:41`)
- the status line (`crates/chat/src/status_line.rs:103-162`)
- the stats database (`crates/cache/src/stats_cache.rs:256`)
- the cost collector (`crates/observability/src/collector.rs:669`)

**Added to `turn.receipt@1`.** Additive fields with serde defaults:
- `cache_write_1h`
- `cache_state` (`on` or `off`). The codec is the source: it reports whether it sent any cache field. `on` means it sent at least one.
- `cache_key_sent` (true or false). Never the key value.
- `cache_omissions` (the reason ids from R8). The driver copies them from the receipt adjustments.

**Hit and miss are computed when read, never stored**, so no second counter can disagree with the first:
- hit: `cache_read > 0`
- miss: `cache_state = on` and `cache_read = 0`, only on a route whose decoder reads a cache-read field (the three decoders above). On any other route the result is unknown, not a miss.
- ratio: `cache_read / (input + cache_read + cache_write)`. A write count the provider does not report is left out of the ratio. It is not counted as 0. Responses reports no write field, so its ratio has no write term.

Writes are never estimated.

### R8. Omission-record owner (settled)

The layer that omits a field records it, with the shared `receipt::Adjustment` (`receipt.rs:82`) on `ExecutionReceipt.adjustments` (`:558-562`).

- **Whole-capability drops:** the plan. This exists (`crates/ai/src/plan.rs:617-625`).
- **Field-level drops and substitutions:** the codec.
  - Anthropic has an `adjustments` vector that is always empty today (`anthropic.rs:2250`, `:2354`). The `BudgetExceeded` record needs `budget_cache_breakpoints` to return what it dropped (R4, S4).
  - Bedrock records `Prefer(Long)` on a model without long-retention support.
  - Responses already converts `ResponsesAdjustment::Dropped` (`openai_responses.rs:4092`).
  - Chat already pushes records (`openai_chat.rs:1450`, `:1664`).
- **Record shape.** Feature `chat.prompt_cache`. Reasons: `ModelNotEligible`, `LongRetentionUnsupported`, `BreakpointsUnsupported`, `BudgetExceeded`, `BlockNotCacheable`, `RetentionCeiling`, `TtlUnsupported`, `PolicyDisabled` (added by the provisional answer of 2026-12-25 below, for an explicit marker stripped by off, the privacy ceiling or the route flag). A changed value uses `Substituted {from, to}`.
- **Journal.** The driver copies the reasons into `cache_omissions` (R7). A test covers the copy (R11).
- **Settings.** The settings layer records nothing: it picks a value and omits nothing.

### R9. P1-Q12 evidence read (council, corrected by the advisor)

**Read:**
- ADR line 19: `1h` costs 2x to write; no model list.
- V1 row: per-model minimums only; no restriction on `1h`.
- Catalog, direct Anthropic route: `supports-long-cache-retention #true` is set only on the residue block `"*20240229" "claude-3-7-sonnet-20250219"` (`crates/catalog/compat/providers/anthropic.kdl:21-33`).
- Catalog, classes: `supports-long-prompt-cache-retention #true` is set at `crates/catalog/compat/classes/anthropic.kdl:213`, `233`, `239`, `264`, `275`, `288` and `296`, all under `on "amazon-bedrock"`. The council draft said no class sets the fact. That was wrong. Both key names compile to one field (`compile.rs:4431-4434`).
- Code: Bedrock already gates `1h` on this fact (`bedrock.rs:565-566`). The Anthropic codec does not (`anthropic.rs:215-223`).

**Finding.** The recorded evidence names no model restriction for `1h`. No page was fetched again, so this does not prove there is none. For the direct Anthropic route the conclusion stands: if the owner adopts the gate, the catalog must first set the fact for current models on that route. A gate shipped on today's data would remove `1h` from every current model on the direct route. This informs the `1h` gate. It does not decide it.

### R10. Complete delta table (today, then this revision)

In rows 1 to 6, "not sent" and "stripped" cover automatic cache fields. Explicit `CachePoint` parts are stripped under Off (M3, `c1ed923de5`).

| # | Case | Today | Revision | Billing or behaviour | Slice |
|---|---|---|---|---|---|
| 1 | `none`, routing | Required `chat.prompt_cache` | no requirement | off requests stop failing on models without caching | S2 |
| 2 | `none`, Chat with no adapter options | capability error | sent | fewer failures | S2 |
| 3 | `none`, Responses with Anthropic format | `cache_control` ephemeral sent | not sent | removes cache writes the user did not want | S2 |
| 4 | `none`, Responses and Chat key | affinity key sent | stripped | provider affinity lost for users who chose off | S2 |
| 5 | `none`, adapter key or retention | sent | stripped | same as row 4 | S2 |
| 6 | `disable_prompt_caching` route | Responses and Chat strip the key only | no automatic cache field in any codec; new on Anthropic and Bedrock | no bundled route sets it | S2 |
| 7 | Provider, model and session scopes | none | new | no change unless set | S3 |
| 8 | Ceiling | none | new, empty by default | no change unless set | S4 |
| 9 | Responses `Prefer(Long)`, model without support | omitted silently | omitted and recorded | none | S4 |
| 10 | Chat `Prefer` short or long, no adapter option | capability error | omitted and recorded; `Require` still errors | fewer failures | S4 |
| 11 | Anthropic, more than four explicit markers | earliest dropped silently | dropped and recorded (degrade or reject is open) | none | S4 |
| 12 | Telemetry fields | read and write only | adds the `1h` subset, state, key-sent and omissions | additive | S5 |
| 13 | `auto` default | match on codec name (`settings.rs:562-566`) | unchanged | none. If the owner later moves `auto` to a catalog fact, a model discovered at run time outside every class loses its `5m` markers | waits on the owner (P1-Q1, second half) |
| 14 | Anthropic marker cap | constant 4 | `min(catalog, 4)`; absent means 4 | changes only where the catalog sets a lower cap; no direct Anthropic class sets one today | S6, marker-cap half |
| 15 | `12h` | cannot be sent | unchanged; a literal only, once S7 is authorized | writes cost 2.5x | S7, waits on the owner |
| 16 | `1h` gate (open) | `1h` for every model on the direct Anthropic route | if adopted: `5m` and a record for models without the fact | needs the catalog data first (R9) | not sliced |
| 17 | Bedrock `Prefer(Long)`, model without support | default cache point, no record | same payload, recorded | none | S4 |
| 18 | `Require(Short)` or `Require(Session)` under Off | no Off limit exists; sent | rejected before sending | a caller that requires caching fails where the user or the route turned caching off | S2 (off switch, route flag), S4 (ceiling `none`) |
| 19 | TTL literal outside the route's set | no literals exist | class value sent, `Substituted` recorded | cost follows the class the user named | S3 |
| 20 | Global `short`, model key `long` | no model key; `short` everywhere | `long` on that model's routes, after routing | long writes cost more on that model (`1h` is 2x on Anthropic) | S3 |
| 21 | Session variable across resume | no session variable | journaled and restored | none unless set | S3 |
| 22 | Legacy `none` import (`legacy.path providers.cacheRetention`) | imports as `none`, then `Require(Request)` | imports as `none`, then `cache_limit = Off` | same as rows 1 to 5 for imported configs | S2 |

### R11. Named tests

All compare exact payloads or exact values. "(added)" marks a name written when the advisor amendments were applied.

- **`settings.rs`:**
  - `cache_scope_precedence_is_session_then_model_then_provider_then_global`. This replaces the council name `cache_scope_precedence_is_provider_then_model_then_session`, which stated the order wrongly.
  - `cache_session_scope_inherit_falls_through`
  - `cache_caller_intent_beats_every_scope`
  - `cache_none_sets_limit_off_and_leaves_retention_unset`. This replaces the assertion at `anthropic.rs:4042` in `auto_retention_places_short_breakpoints_only_on_supported_codecs`.
  - `cache_ceiling_clamps_session_and_model_scopes`
  - `cache_ceiling_most_restrictive_entry_wins`
  - `cache_scoped_settings_are_not_project_settable`
  - `cache_exact_model_key_beats_provider_wildcard` (added)
  - `cache_scoped_key_rejects_role_key_and_bare_wildcard` (added)
  - `cache_ceiling_key_accepts_bare_wildcard` (added)
  - `cache_model_key_long_beats_global_short_after_routing` (added)
  - `cache_limit_and_ceiling_apply_over_caller_intent` (added)
  - `cache_legacy_none_import_sets_limit_off` (added)
- **`router.rs`:** `cache_off_adds_no_routing_requirement`, `cache_off_request_routes_to_model_without_prompt_caching`
- **Driver (`crates/driver/src/headless/`):**
  - `cache_session_value_set_after_stack_build_reaches_post_route_pass` (added)
  - `cache_session_variable_round_trips_through_resume` (added)
  - `driver_copies_cache_adjustments_into_cache_omissions` (added)
- **`anthropic.rs`:**
  - `anthropic_cache_off_body_equals_unset_body`. This extends `cache_breakpoints_are_absent_without_cross_request_retention` (`:4113`) to `CacheLimit::Off`.
  - `anthropic_disabled_route_places_no_markers`
  - `anthropic_long_under_short_ceiling_substitutes_5m_and_records`
  - `anthropic_require_long_under_ceiling_rejects_before_send`
  - `anthropic_require_short_under_off_rejects_before_send` (added)
  - `anthropic_ttl_literal_outside_route_set_is_substituted` (added)
  - `anthropic_markers_over_budget_are_recorded`
  - `anthropic_marker_cap_follows_catalog_maximum`
  - `anthropic_marker_cap_is_four_without_catalog_value` (added)
- **`bedrock.rs`:**
  - `bedrock_cache_off_places_no_cache_point`
  - `bedrock_disabled_route_places_no_cache_point` (added)
  - `bedrock_prefer_long_unsupported_is_recorded` (added)
- **`openai_responses.rs`:**
  - `responses_cache_off_sends_no_cache_field`, covering the key, retention, options and `cache_control`, with Anthropic `control_format`
  - `responses_require_session_under_off_rejects_before_send` (added)
  - `responses_long_unsupported_is_recorded`
  - `responses_ttl_literal_outside_route_set_is_substituted`
- **`openai_chat.rs`:**
  - `chat_cache_off_without_adapter_options_sends`
  - `chat_cache_off_strips_adapter_key_and_retention`
  - `chat_prefer_retention_without_adapter_option_is_recorded`
- **`crates/journal/src/data.rs`:**
  - `turn_receipt_cache_fields_round_trip_and_default`
  - `cache_hit_and_miss_derive_from_receipt`
  - `cache_key_sent_records_presence_not_value` (added)
  - `cache_miss_is_unknown_without_cache_read_field` (added)
  - `cache_ratio_leaves_out_unreported_writes` (added)
- **Waiting on the owner:**
  - `responses_breakpoint_12h_exact_payload` (S7)
  - `bundled_anthropic_models_keep_auto_markers` (the `auto` re-keying). It compares marker output before and after for every bundled model on the Anthropic codec.

The draft's item 8 tests stay, with three changes. `anthropic_cache_off_body_equals_unset_body` now targets `CacheLimit::Off`. `anthropic_cache_long_unsupported_is_recorded_or_rejected` waits for the `1h` gate. `responses_breakpoint_12h_exact_payload` waits for S7.

### R12. Slices

**Accepted.** On 2026-12-25 the owner accepted placement 1 revision 2, authorizing these slices, each with the amendments in the text above. This does not authorize production `CachePoint` producers, the `auto` re-keying half of S6, S7, or anything else gated below. On 2026-12-26 the owner authorized one further slice, M3, stated below. That authorization does not cover a production `CachePoint` producer.
- **S2: off switch (R2).** Includes the route flag on Anthropic and Bedrock, the rejection of `Require(Short)` and `Require(Session)` under Off, and the legacy `none` import test.
- **S3: scopes (R1, R3).** Includes the two passes, the key grammar with both validate functions, TTL literals with substitution, the session-value path and the resume test.
- **S4: ceiling and omission records (R5, R8).** It builds on `cache_limit` from S2. Includes the ceiling computed outside the `Unset` guard, the Bedrock `Prefer(Long)` record, and the return value of `budget_cache_breakpoints` for `BudgetExceeded`.
- **S5: telemetry (R7).** Includes `cache_key_sent`, the codec as the source of `cache_state`, the unknown result, the ratio rule and the driver copy test.
- **S6, marker-cap half (R4, item 3).** The cap is `min(maximum_checkpoints, 4)`, and an absent value means 4.
- **M3: strip policy-disabled explicit markers (P1-Q8, authorized 2026-12-26).** Under `none`, the privacy ceiling and the route flag `disable_prompt_caching`, explicit `CachePoint` parts are removed before the cap is applied. They do not count toward the cap. Each removed part records `PolicyDisabled`, never `BudgetExceeded`. A test must fail while the parts are still sent, then pass. This slice does not add a production `CachePoint` producer.

**Waiting on the owner.**
- **S6, `auto` re-keying half.** It waits on the second half of P1-Q1.
- **S7: `12h` (R3).** It is not authorized. `12h` has no production path, and the meaning of `Long` on GPT-5.6 and later is open.

No ready slice may add a production `CachePoint` producer. Explicit `CachePoint` parts are stripped under Off (M3, `c1ed923de5`).

### Council settled, as amended

1. Off adds no routing requirement (R2).
2. The omission-record owner (R8).
3. The complete delta table, with rows 17 to 22 added (R10).
4. The cache-key rule split (R6).
5. The P1-Q12 evidence read, with the class correction (R9).

## Owner questions for placement 1 after revision 2 (2026-12-25)

This list replaces the "Still open" line in "Owner decisions of 2026-12-25 on placement 2 and P1-Q1". A recommendation is given only where the advisor gave one.

- **P1-Q1, second half.** May the default for unknown models move to a catalog fact? `auto` would then key on a cache fact compiled on the route, in place of the codec match (`settings.rs:562-566`). A model discovered at run time outside every class would lose its `5m` markers (R10, row 13).
  - Advisor: the owner text answers only "on by default", so this half is open. No recommendation on the answer.
  - Until it is answered: today's codec match stays, and draft item 5's "not eligible" stays withdrawn.
- **P1-Q8, extended.** Does `none` strip explicit `CachePoint` parts? And do the ceiling and the route flag `disable_prompt_caching` bind explicit parts?
  - Advisor recommendation: yes. The advisor wrote it after the extension. The ruling states no separate recommendation for the `none` half.
  - Until it is answered: explicit parts keep today's behaviour, the privacy requirement is recorded as met for automatic fields only, and no slice adds a production `CachePoint` producer.
- **P1-Q3.** Should `CachePoint(Request)` produce no marker instead of a `5m` marker? No advisor recommendation.
- **P1-Q4.** Should the driver supply a default `prompt_cache_key`? No advisor recommendation. If the owner says yes, the R6 producer contract and its test apply.
- **The `1h` gate.** Does `1h` on the direct Anthropic route need a per-model catalog fact? No advisor recommendation. R9 gives the evidence: no recorded model restriction, and a gate on today's data would remove `1h` from every current model on that route.
- **Responses `Long` retention.** Should `Require(Long)` on a model without support be rejected or degraded? On GPT-5.6 and later, does `Long` mean the `12h` breakpoint TTL or `24h` retention?
  - Advisor: no recommendation on the answer.
  - Until it is answered: `long` keeps today's mapping (`24h` when `supports_long_retention`, otherwise omitted and recorded), `12h` is a literal only, and S7 is not authorized.

Also carried from the council draft. The advisor did not rule on these:
- **Too many explicit markers: degrade or reject.** Until the owner answers: today's drop of the earliest markers, plus a `BudgetExceeded` record.
- **For confirmation:** the ceiling is a user archive setting with no managed source, and `PI_CACHE_RETENTION` is not honoured.

## Owner answers of 2026-12-25 on the placement 1 questions

Owner answers given in a form on 2026-12-25, relayed by the agent. Each item had been through the EGM council, a judge, a reviewer and the advisor, which left it to the owner.

- **P1-Q1, second half.** Keep today's codec match for unknown models. A model outside every catalog class keeps its automatic `5m` markers on the Anthropic codecs.
- **P1-Q8.** Yes. `none`, the privacy ceiling and the route flag `disable_prompt_caching` also strip explicit `CachePoint` parts. Off means off. The privacy requirement then covers explicit parts too.
- **P1-Q3.** Keep the `5m` marker for `CachePoint(Request)`.
- **P1-Q4.** No default `prompt_cache_key`. The driver sends a key only when the caller supplies one.
- **The `1h` gate.** No per-model gate. `1h` stays allowed on the direct Anthropic route.
- **Responses `Long` retention.** Degrade with a recorded omission when the model lacks support, and `long` keeps meaning `24h` retention (today's mapping). `12h` stays a literal only. S7 is not needed for this answer.
- **Still open:** too many explicit markers (degrade or reject). Until answered, today's drop of the earliest markers plus a `BudgetExceeded` record. (History: provisionally answered in "Provisional answers of 2026-12-25 on explicit-marker overflow" below; today's code records nothing yet.)

## Review of S2 to S6 (2026-12-26, OpenAI route, partial)
Provenance. On 2026-12-26 a read-only review of the five built slices ran on an OpenAI route (the harness reported `openai-codex/gpt-6.1-terra:high`; the reviewer could not see its own route). It is one reviewer, not a council, and not an owner ruling. It is partial by its own account: it did not finish the rule-by-rule and test-quality audit or the comparison of default bodies with the code before S2, and it left the S5 verdict open. Its report is `docs/research/adr0084-s2s6-openai-review-2026-12-26.md` (em dashes replaced by hyphens; its line numbers are those of the code at `5a0803ea1a`).

| Finding | Subject | Controller's check | Status |
|---|---|---|---|
| S2-1 (P0) | The Responses codec sends the prompt-cache session header with caching Off (the `xai` and `xai-oauth` routes set `x-grok-conv-id`) | confirmed in the code and the shipped catalog | fixed in `8978d750d7` |
| S4-1 (P0) | An adapter retention of `1h`, `12h` or `24h` bypasses a Short ceiling | confirmed; no bundled config sets the adapter option, so a user must set both | fixed for Responses and Chat in `8978d750d7` and for Codex in `407eba8fef` |
| S3-1 (P1) | After routing, the global setting comes from the live pass, not the snapshot | confirmed; the S3 commit records it as a departure from R1 | owner decision |
| S3-2 (P1) | A TTL literal outside the route's set is substituted without a record | Bedrock confirmed and fixed; for Chat R3 gives no `to` value | Bedrock fixed; Chat is an ADR gap |
| S4-2 (P1) | Identical `BudgetExceeded` records are merged before the receipt | confirmed; M4 kept | fixed in `6fad666bd2`; a later encode replaces the records. `merge_receipt` can still collapse a child receipt |
| S5-1 (P1) | The named key-presence test does not exercise key detection | confirmed as a test gap | codec-to-journal test in `37f564baae`: a real Responses report, key absent from the journal |
| S2-2 (P1) | The routing test only negotiates | confirmed | `plan_call` test in `5935643732`; Off adds no prompt-cache decision |
| S6-1 (P1) | The catalog cap binds explicit markers | the code facts are confirmed; the ADR text conflicts with itself because P1-Q8 is answered and R2, R5 and R12 still say it is not | owner decision, no code change |

Also found while checking, not in the review, and fixed in `407eba8fef`: R2 applies to every codec and exempts none, so these were the same breach as S2-1 and S4-1, not owner decisions. Devin sent its ephemeral cache option under Off; it is now sent only when the effective limit is not Off. The Codex codec called `encode_chat` without `limit_prompt_cache`, so `Require` rejections and the Short ceiling were not enforced; it now applies the shared limit and the adapter-retention ceiling, and keeps its guard that refuses every other Responses adjustment. Still open on Codex: a TTL literal outside `in_memory` and `24h` is refused by that guard, and nothing is recorded for unsupported long retention. The Gemini `cached_content` option is sent whatever the limit (R3 puts Gemini out of scope).

The attestation of `5a0803ea1a` also failed one recipe, `ci-lintx-ratchet` (crate `ai`, 48 `enum-str-table` findings against a baseline of 46). The two new findings were the TTL `as_str` tables of S3. `8978d750d7` derives them with `strum` and `407eba8fef` restores their `const`; the baseline is not raised.

What this record does and does not do:
- The reviewer's slice verdicts (S2, S3, S4 and S6 UNSOUND, S5 not determined) rest on a partial review. They are recorded and not adopted. Both P0 findings are fixed; the rest are owner decisions, ADR gaps or unfinished work.
- The new tests were written before the fixes but were never run red. The unfinished audit is still owed.
- No rule text changes. S7, the `auto` re-keying half of S6 and every `CachePoint` producer stay unbuilt.

### Follow-up audit (2026-12-26, same reviewer, still partial)

The reviewer was sent back to finish. Its report is `docs/research/adr-0084-s2-s6-audit-openai.md` (the first pass is `docs/research/adr-0084-s2-s6-review-openai.md`). It still calls itself incomplete. It adds:

- **No new defect.** Reading the source, it found both P0 fixes in place on the paths it inspected, not on every route.
- **Default bodies, by source comparison only (no code was run).** For a request with no cache setting, no route flag and no ceiling, it found no body change in the Anthropic, Bedrock, Responses, Chat, Codex, Devin or Gemini encoders. A route that sets `disable_prompt_caching` now also drops adapter-supplied retention, keys and session headers (Responses, Chat, Codex) and the Devin option field; the reviewer counts that as a wire change from before S2. Controller's check: the flag is a plain route field (`crates/catalog/src/provider.rs`) and no data file in the tree sets it to true; generated and user catalogs were not checked. Explicit markers on a route whose catalog maximum is below four can still lose markers (S6-1).
- **Tests.** The R11 tests it listed exist and, by reasoning, none is vacuous. It ran none and did no mutation testing. Several assert an intermediate (settings, lowerer, negotiation, a hand-built receipt) and not the wire or the journal.
- **Slice verdicts.** S2 SOUND-WITH-FIXES, S3 UNSOUND, S4 UNSOUND, S5 SOUND-WITH-FIXES, S6 marker-cap half UNSOUND. Each UNSOUND rests on an item already in the table above (S3-1, S4-2, S6-1), not on a new finding. It counts P0 0 and P1 5 still open (S2-2, S3-1, S4-2, S5-1, S6-1).
- **Not checked:** R1 to R8 and R12 line by line, shared code paths, executing the named tests, mutation tests, and codec-to-journal telemetry.

Recorded, not adopted. No rule text changes and no further audit round is planned. The two code gaps (the S2-2 routing test and the S5-1 codec-to-journal test) wait on the owner.

### Owner form answers of 2026-12-26 (S3-1, S6-1, S4-2, tests)

On 2026-12-26 the owner answered a form with four points from the review above. All four answers equal the option the form preselected, which was the controller's recommendation because the ADR had no drafted answer. The form returns the preselected value when nobody answers in time, so this record cannot tell a confirmation from a default. The owner may overturn any of them.

- **S3-1: keep as built, amend R1.** The global value after routing comes from the live pass. R1 now says so. No code change.
- **S6-1: text fix only.** The four places that said explicit `CachePoint` parts keep today's behaviour "until P1-Q8 is answered" (R2, R5, the note under the R5 table and R12) now say that P1-Q8 was answered yes on 2026-12-25 and that the built code is behind that answer. No code change.
- **S4-2: keep M4, fix the code.** Landed locally in `6fad666bd2`. The red run saw 1 record where 2 were required; the focused test then passed. Not attested yet.
- **Tests: build both.** Landed locally. S2-2 is `5935643732`. S5-1 is `37f564baae`. Not attested yet.

**What the owner should know.** The S6-1 text fix removed a contradiction in the text. The code gap it named is closed in `c1ed923de5`: Off, including the route flag, removes explicit `CachePoint` parts before the cap and records `prompt_cache.policy_disabled`. A short ceiling still keeps an explicit marker. Local only and not attested. This does not authorize a production `CachePoint` producer.
**What the owner should know.** The S6-1 text fix removed a contradiction in the text. The code gap it named is closed for the codecs that send an explicit marker: Anthropic in `c1ed923de5`, Bedrock and Responses in `fdbcb430d5`. Off, including the route flag, removes those parts and records `prompt_cache.policy_disabled`. Devin, GitLab and Ollama already reject the part. Gemini does not send one. A short ceiling still keeps an explicit marker. Local only and not attested. This does not authorize a production `CachePoint` producer.

## Provisional answers of 2026-12-25 on explicit-marker overflow

Who decided: the owner was away for six hours on 2026-12-25 and delegated this question to a fixed process: an EGM council, then a judge and the advisor, then an AI council of three independent seats. Under `AGENTS.md` (owner delegation) the result is a provisional answer, not an owner decision. The owner has not reviewed it and may overturn it. It gives a provisional answer to the "Still open" item above; the selection it keeps is that item's interim position. The provisional answer itself authorizes no code. The owner accepted revision 2 on 2026-12-25, authorizing S4 subject to R12's remaining gates. Why, in short, is below; the substance of each note and the council tally are in `docs/research/adr0084-0087-delegated-decisions-2026-12-25.md`.

### Provisional answer

- **M1. Degrade, never reject.** A request with more explicit markers than the cap is sent. Overflow costs cache coverage, never the request. Why: cache points are optimization hints, and degrading matches the owner's answer for Responses `Long` retention.
- **M2. Keep the latest markers.** Among the permitted explicit markers in wire order (tool, system, then message blocks), keep the last N, where N is the effective cap, and clear the earlier ones. This is today's selection, unchanged. Why: the EGM council proposed keeping the earliest markers; the judge and the advisor rejected that, because everything after the fourth marker would stay uncached and that suffix grows every turn.
- **M3. Strip policy-disabled markers before budgeting.** Under `none` (off), the privacy ceiling and the route flag `disable_prompt_caching`, explicit markers are removed first (owner answer P1-Q8 above). They do not count toward the cap. Each one records reason `PolicyDisabled`, never `BudgetExceeded`. Why (advisor): a policy strip is a different event from running out of slots, and one shared reason would make the privacy record unreadable.
- **M4. One record per removed marker.** Each removed marker adds one `receipt::Adjustment::Dropped` to `ExecutionReceipt.adjustments`, with feature `chat.prompt_cache` and reason `BudgetExceeded` for overflow (`PolicyDisabled` for M3). The driver copies the reasons into `cache_omissions` and keeps their multiplicity (R7, R8). No record carries prompt content.
- **M5. No reserved slot for the automatic tip.** Explicit markers take the whole cap first. When they fill it, no automatic tip marker is placed. A caller who wants the tip cached marks it, and M2 keeps that marker. Council vote: 3-0. Why: a reserved slot would drop a marker the caller chose and break "explicit markers consume budget first".
- **M6. `PolicyDisabled` joins the R8 reason list.** R8 above carries it.

Recommendation, not part of the provisional answer: record the skipped automatic tip once, with feature `chat.prompt_cache` and reason `BudgetExceeded`, so the uncached suffix after the last explicit marker is visible in `cache_omissions`. The opus seat recommended this record and this reason. The sonnet seat proposed recording the skipped tip in the same `Dropped` or adjustment record without naming a reason. The Fable seat noted that today no record says so because nothing overflowed. The council did not vote on it.

### What today's code does

Today's code does not yet record, strip, or return dropped anchors. The advisor verified these lines, and they were rechecked at `e4e8703d86`:

- `crates/ai/src/codec/anthropic.rs:1876-1889`: `budget_cache_breakpoints` clears the earliest markers and records nothing. With four explicit markers it returns at `free == 0` before the automatic tip is considered. The function returns nothing (`:1857`). The selection already matches M2 and M5.
- `anthropic.rs:1782`: explicit `CachePoint` parts are "honoured regardless" of `none`. M3 is not implemented.
- `anthropic.rs:2250` and `:2354`: the Anthropic `adjustments` vector is always empty. M4 is not implemented.
- `crates/ai/src/receipt.rs:96`: `Adjustment::Dropped { feature, reason }` exists. `ReasonId` is a string newtype (`receipt.rs:46`), so `PolicyDisabled` needs no type change.

### Proposed tests (not run)

The advisor listed these. None exists or has run. They go with S4 and extend the R11 names `anthropic_markers_over_budget_are_recorded` and `driver_copies_cache_adjustments_into_cache_omissions`.

- `explicit_overflow_keeps_latest_four_and_records_each_drop`
- `explicit_overflow_keeps_marker_on_tip`: five markers, the last on the tip block. The tip marker survives and the earliest is cleared.
- `four_explicit_markers_place_no_automatic_tip`: pins the M5 gap.
- `explicit_markers_preempt_automatic_candidates`
- `mixed_tool_system_message_markers_share_one_cap`
- `appended_explicit_marker_shifts_window_and_keeps_previous_three`
- `cache_off_strips_explicit_points_before_budgeting`, with privacy-ceiling and route-flag variants. Stripped markers do not count toward overflow, and they record `PolicyDisabled`, never `BudgetExceeded`.
- `no_overflow_emits_no_adjustment`
- `budget_exceeded_adjustments_reach_cache_omissions`
- A mixed `1h` and `5m` test, only after the provider's ordering rule is confirmed.

### Still open

- Owner review: the owner may confirm or overturn M1 to M6.
- The skipped-tip record (the recommendation above).
- Anthropic's rule that `1h` breakpoints must precede `5m` ones is not confirmed against provider docs. It does not affect M2, because clearing the earliest markers keeps the relative order.
