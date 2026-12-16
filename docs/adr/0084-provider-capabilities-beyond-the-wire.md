# ADR 0084: Provider capabilities beyond the wire protocol

- Status: accepted by the owner on 2026-12-09, placements 1 to 3 as core and placement 4 as extension (commit `4c643fa167`, #942). Not decided: placement 5 (capability declaration), question 2 (Gemini programmatic tool calling) and question 3 (which *unverified* items to confirm). No verification or EGM review is recorded, so the *unverified* claims below stay unconfirmed. Research only; no code changes.
- Earlier status (2026-12-09 draft, superseded): Proposed. The owner had not accepted any placement below.
- Scope: which provider-hosted capabilities the harness core must model, and which stay in extensions. Wire codecs are covered by ADR 0049 and ADR 0059; this ADR covers the behaviour that sits on top of them.

## Context

A wire codec translates requests and responses. Several provider features change how the harness must behave even when the wire is identical: they change request shape, cost, who executes a tool, and how long remote state lives. ADR 0059 added providers as catalog data and codec hooks, and it left these capabilities unmodelled.

Research was run on 2026-12-09 against the vendors' public docs as fetched that day. Nothing was tested against live APIs. Claims marked *unverified* below must be checked against the live pages before acceptance.

## Capability groups

### A. Prompt caching (Anthropic, OpenAI, Gemini)

| Provider | Breakpoints | TTL | Notes |
|---|---|---|---|
| Anthropic Messages | up to 4 explicit `cache_control` blocks, or one automatic block; 20-block lookback | 5 min (refreshed on use) or 1 h at 2x write cost | writes 1.25x, reads about 0.1x. Minimum cacheable prefix: *unverified* (512 to 4096 tokens from a snippet) |
| OpenAI Responses | implicit, or explicit `prompt_cache_breakpoint` on newer models; 1,024-token minimum prefix | `prompt_cache_options.ttl`: `30m` (default) or `12h`; older models `in_memory` or `24h` | writes 1.25x and 2.5x, reads 0.1x. Column mapping of model generations: *unverified* |
| OpenAI Chat | implicit (`prompt_cache_key`) | `in_memory` or `24h` | no explicit breakpoints found |
| Gemini | none explicit; implicit on 2.5+; explicit `cachedContents` on Gemini 3 and 2.5 | implicit best-effort (about 24 h); explicit defaults to 1 h, billed for storage | |

### B. Programmatic tool calling

| Provider | Support | Requirements |
|---|---|---|
| Anthropic | yes | code execution tool `code_execution_20260120` or later; `allowed_callers` on each tool; not on Haiku 4.5 |
| OpenAI Responses | yes | `programmatic_tool_calling` tool; `allowed_callers` per tool; model-written JavaScript runs in a sandbox |
| OpenAI Chat | not documented in the pages read | |
| Gemini | no equivalent found | code execution is Python only, 30 s limit. Tool combination with `google_search` is preview and is not code calling tools. Partly read: *unverified* |

### C. Hosted agents, environments and cloud machines

- **Anthropic Managed Agents** (beta, header `managed-agents-2026-04-01`): versioned agent, environment, and session resources. Sessions get a fresh container; `idle` does not mean done; `vault_ids` carry MCP OAuth credentials.
- **OpenAI**: containers for Code Interpreter and hosted shell (expire; `expires_after` anchored on last activity, 20 min in examples); beta Agents API with `openai_hosted` sandboxes (provisioning, then connected; files in `/workspace/outputs` become artifacts; sandbox deleted after 1 h idle).
- **Cursor cloud agents** (v1 API): durable agent with runs; `env.type` `cloud`, `pool` or `machine`; `bc-` client IDs make creates idempotent; self-hosted workers make outbound connections only.
- **Devin** (v3 sessions API and ACP WebSocket): statuses `new`, `claimed`, `running`, `exit`, `error`, `suspended`, `resuming`; `max_acu_limit`; parent and child sessions.
- **Gaps**: Devin machine and snapshot controls, Cursor's full run-status set, and Windsurf or Devin Desktop local capabilities were not confirmed.

### D. Batch, background and hosted tools

- **Batch**: OpenAI `/v1/batches` (24 h window, 50% discount, `expired` status); Anthropic `/v1/messages/batches` (100k requests or 256 MB, results 29 days); Gemini `batchGenerateContent` (`JOB_STATE_EXPIRED` after 48 h).
- **Background**: OpenAI `background: true` with completion windows `soonest`, `2h`, `8h` (the last two recent; status unverified). Gemini Interactions API `background=true`, GA per the research (*unverified*); the Deep Research agent is preview.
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

## Proposed placement (for review, not accepted)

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
