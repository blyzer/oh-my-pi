# ADR 0084: Provider capabilities beyond the wire protocol

- Status: the owner accepted placements 1 to 3 as core and placement 4 as extension on 2026-12-09 (`4c643fa167`, #942). The owner confirmed Q3 on 2026-12-24: verify V1 to V6 before acceptance, and V7 with its extension. Documentation and beta-version checks are recorded below. Q2, placement 5 and the required EGM review remain open. No implementation is recorded.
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

- **Placement 1, request builder: READY-AFTER-FIXES.** The wire seams exist: `cache_control` at `crates/ai/src/codec/anthropic.rs:249-257`, `prompt_cache_breakpoint` at `crates/ai/src/codec/openai_responses.rs:161-164`, and the cache key and retention options at `crates/ai/src/codec/openai_chat.rs:426-431`. Missing: a typed policy for breakpoint choice, TTL defaults, cache-key stability, model eligibility, and what happens on an unsupported combination. Needed proof: exact serialized payloads, and an unchanged payload when caching is off.
- **Placement 2, tool loop: NOT-READY.** The executor seam exists (`ExternalToolExecutor`, `crates/agent/src/dispatch.rs:297`). The normalized `ToolCall` has only an id, a name and arguments (`crates/ai/src/event.rs:30-37`), so nothing carries the caller or enforces `allowed_callers`. Finding 1 above must be decided first.
- **Placement 3, job ledger: NOT-READY.** See finding 2.

### Smallest first slice

Anthropic cache request shaping for one explicitly supported model and TTL, in `crates/ai/src/codec/anthropic.rs`, after the placement 1 policy is written. Proof: fixture assertions for the agreed payload, and an unchanged request when caching is off. No live cache-hit claim. It does not depend on placement 5.
