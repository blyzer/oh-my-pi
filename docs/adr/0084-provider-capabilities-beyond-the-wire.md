# ADR 0084: Provider capabilities beyond the wire protocol

- Status: the owner accepted placements 1 to 3 as core and placement 4 as extension on 2026-12-09 (`4c643fa167`, #942). The owner confirmed Q3 on 2026-12-24: verify V1 to V6 before acceptance, and V7 with its extension. Documentation and beta-version checks are recorded below. Q2 and placement 5 remain open. The EGM family review ran on 2026-12-24. No implementation under this ADR is recorded. Parts of placement 1 predate it: a catalog `CachePolicy` (`crates/catalog/src/policy.rs:752-772`), default Anthropic cache retention (`crates/ai/src/settings.rs:560-571`) and four-marker placement (`crates/ai/src/codec/anthropic.rs:1837-1928`). See "Placement 1 cache policy (draft, 2026-12-24)".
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

1. **Placement 2 and the locked vendor-tool rule.** Anthropic `code_execution` and OpenAI Responses `programmatic_tool_calling` run on vendor servers. `AGENTS.md:570` locks "No vendor server-side tools (lock-in)". Routing later function calls back to the harness does not remove the hosted dependency. Accepting placement 2 does not waive the lock, and placing the work in an extension (placement 4) does not either. The owner must reject or defer these two mechanisms, or amend the lock through its process. A local embedded CPython tool loop would be a different capability, not either vendor's feature. The OpenAI Chat finding does not show Responses support.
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
- **Non-blocking.** Dropping the earliest explicit markers removes the most reusable prefix. Caller-supplied `prompt_cache_key` values cannot be checked against the "must not contain" list. Prompt caching is consistent with the vendor-tool lock (`AGENTS.md:570`), because it runs no tool on vendor servers.
- **Owner decisions.** P1-Q1 (caching on by default, and the default for unknown models), the `1h` gate, degrade or reject on too many markers, Responses `Long` retention on unsupported models and the `12h` TTL, P1-Q3, P1-Q4 (a driver default `prompt_cache_key`), and P1-Q8 (whether `none` strips explicit points).
- **Council can settle.** "Off" adds no routing requirement, the omission-record owner, the complete delta table, the cache-key rule split, and the P1-Q12 evidence read.
- **Next.** The test-only slice above can start now. Production changes wait on the owner decisions.

## Owner decisions of 2026-12-25 on placement 2 and P1-Q1

Owner answers given in a form on 2026-12-25, relayed by the agent; the quoted notes are the owner's own words.

- **Placement 2: keep the local execution boundary (owner, 2026-12-25; this replaces the owner's earlier answer of the same day).** Owner text: "Maintain the local execution boundary. Reject vendor-hosted programmatic tool calling and code execution. Introduce a provider-independent local programmatic tool orchestration capability using isolated runtimes, typed contracts, scoped capability authorization, resource budgets, and auditable tool dispatch. Preserve ordinary external model inference and authorized client-side tool calling. Do not permit silent fallback to vendor-hosted execution."
  - Rejected: Anthropic `code_execution` and OpenAI `programmatic_tool_calling`, and any other vendor-hosted code execution (consistent with `AGENTS.md:570`).
  - To build: a provider-independent local programmatic tool orchestration capability. It runs model-written orchestration in isolated runtimes, calls tools through typed contracts, authorizes each capability within a scope, enforces resource budgets, and records every tool dispatch for audit.
  - Preserved: ordinary external model inference, and client-side tool calling that is authorized.
  - Forbidden: any silent fallback to vendor-hosted execution. When the local capability cannot run, the request fails or degrades visibly; it never routes to a hosted tool.
  - Superseded: the earlier answer (a local loop in the embedded CPython runtime behind an on/off setting). The runtime choice and any setting are now part of the design, constrained by the locked runtime rules.
- **P1-Q1: prompt caching stays on by default.** Owner note: "Keep prompt caching enabled by default, with provider-, model-, and session-scoped configuration. Support disabling caching, configurable TTL, automatic cache optimization, cache hit/miss telemetry, and enforcement of applicable privacy and data-retention policies. Preserve OMP1's ability to deactivate caching." These become requirements on the placement 1 policy: settings scoped per provider, per model and per session; an off switch; a configurable TTL; automatic breakpoint optimization; hit and miss telemetry from provider usage fields; and a privacy and retention check before caching (for example no long TTL where a retention policy forbids it).
- **Still open:** P1-Q3, P1-Q4, P1-Q8, the `1h` gate and Responses `Long` retention.
