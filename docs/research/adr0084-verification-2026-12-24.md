# ADR 0084 verification, 2026-12-24

The owner confirmed the V1 to V6 list on 2026-12-24. This file records the check against the vendors' pages fetched that day. It changes no code. The follow-up reads full tool references and checks the beta identifiers below.

## Results

| Id | Result | Page | What the page says |
|---|---|---|---|
| V1 | CORRECTED | https://platform.claude.com/docs/en/build-with-claude/prompt-caching | The minimum is per model, not one range. 512 tokens: Claude Fable 5.2, 5.1 and 5; Mythos 5.2, 5.1 and 5; Opus 5.6, 5.5 and 5; Sonnet 5.6 and 5.5; Haiku 5.5. 1,024: Opus 4.8 and 4.1; Sonnet 5 and 4.6. 2,048: Mythos Preview; Opus 4.7. 4,096: Opus 4.6 and 4.5; Haiku 4.5. Prompts below the minimum are processed without caching and no error is returned. |
| V2 | CORRECTED | https://developers.openai.com/api/docs/guides/prompt-caching | GPT-5.6 and later: minimum prefix 1,024 tokens; breakpoint TTL `30m` or `12h` (12h writes at 2.5 times the uncached input rate). Earlier models use `prompt_cache_retention`: `in_memory` (about 5 to 10 minutes, up to one hour) or `24h` (up to 24 hours). The page does not give a per-SKU column map. It says the minimum for earlier models varies by request settings. |
| V3 | CORRECTED | https://ai.google.dev/gemini-api/docs/tools, https://ai.google.dev/gemini-api/docs/function-calling, https://ai.google.dev/gemini-api/docs/code-execution | The full guides describe application-executed custom functions, not sandbox-executed client functions. Code execution is Python only, with a 30-second limit. It can combine with Google Search and custom functions. The guide does not mark this combination preview. This is a documentation-scoped finding, not proof of universal provider limitations. |
| V4 | CORRECTED | https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create | The full create schema lists function and custom tools. It lists no `programmatic_tool_calling` type or `allowed_callers` parameter. Text content parts expose `prompt_cache_breakpoint` with `mode` and `ttl`. Thus the earlier claim that Chat lacks explicit breakpoints is false. This describes the documented schema, not existing OMP codec behaviour. |
| V5 | CONFIRMED | https://developers.openai.com/api/docs/guides/background | `background_options.completion_window` includes `soonest` (default, no discount), `2h` (30 percent below Standard) and `8h` (40 percent below Standard). The window section does not mark `2h` or `8h` as preview. |
| V6 | CONFIRMED | https://ai.google.dev/gemini-api/docs/interactions | "As of June 2026, it is Generally Available." The same page lists background execution for long-running tasks using `background=true` as a current capability, not as a preview. |

## Beta flags and dates

These pages were fetched on 2026-12-24. Accepted versions are not necessarily the newest versions.

| Item | Result | Primary source |
|---|---|---|
| `managed-agents-2026-04-01` | CURRENT. Create Agent explicitly requires this header and remains beta. | https://platform.claude.com/docs/en/api/beta/agents/create |
| `code_execution_20260120`, `code_execution_20260521` | CURRENT accepted versions. The tool reference lists no required beta header. | https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-reference, https://platform.claude.com/docs/en/agents-and-tools/tool-use/code-execution-tool |
| `web_search_20260209` | CURRENT accepted version alongside newer versions. The tool reference lists no required beta header. | https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-reference |
| OpenAI Agents and `openai_hosted` | Still under Beta Agents. Requests require `OpenAI-Beta: agents=v1`. The session-create schema includes `openai_hosted`. | https://developers.openai.com/api/docs/guides/agents-api/quickstart, https://developers.openai.com/api/reference/resources/beta/subresources/agents/subresources/sessions/methods/create |
| Gemini Deep Research | Still PREVIEW. The documented agent id is `deep-research-preview-04-2026`. | https://ai.google.dev/gemini-api/docs/models/deep-research-preview-04-2026 |

## Remaining gates

- V7 (Devin, Cursor, Windsurf) waits for its extension, per the owner-approved list.
- No live provider request was sent. No key was used for this verification.
- The required EGM family review did not run. Task preflight rejected the requested Devin or OpenAI pins.
- Credential absence was not the cause. The host stores enabled Devin OAuth and API-key accounts and an OpenAI Codex account.

The earlier claim that no Devin account existed came from the omp2 development binary, not the host. This corrects that claim.

V1 to V6 now have documented results. The plan remains incomplete because its EGM review has not run. This is not implementation approval.
