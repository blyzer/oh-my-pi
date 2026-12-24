# ADR 0084 verification, 2026-12-24

The owner confirmed the V1 to V6 list on 2026-12-24. This file records the check against the vendors' pages fetched that day. It changes no code. Beta-flag identifiers from the plan were not checked.

## Results

| Id | Result | Page | What the page says |
|---|---|---|---|
| V1 | CORRECTED | https://platform.claude.com/docs/en/build-with-claude/prompt-caching | The minimum is per model, not one range. 512 tokens: Claude Fable 5.2, 5.1 and 5; Mythos 5.2, 5.1 and 5; Opus 5.6, 5.5 and 5; Sonnet 5.6 and 5.5; Haiku 5.5. 1,024: Opus 4.8 and 4.1; Sonnet 5 and 4.6. 2,048: Mythos Preview; Opus 4.7. 4,096: Opus 4.6 and 4.5; Haiku 4.5. Prompts below the minimum are processed without caching and no error is returned. |
| V2 | CORRECTED | https://developers.openai.com/api/docs/guides/prompt-caching | GPT-5.6 and later: minimum prefix 1,024 tokens; breakpoint TTL `30m` or `12h` (12h writes at 2.5 times the uncached input rate). Earlier models use `prompt_cache_retention`: `in_memory` (about 5 to 10 minutes, up to one hour) or `24h` (up to 24 hours). The page does not give a per-SKU column map. It says the minimum for earlier models varies by request settings. |
| V3 | CORRECTED in part | https://ai.google.dev/gemini-api/docs/code-execution | Code execution runs Python only. The maximum runtime is 30 seconds. The page does not mention `google_search`. That half of the claim stays UNCONFIRMED. |
| V4 | UNCONFIRMED | https://developers.openai.com/api/docs/guides/tools-programmatic-tool-calling | Programmatic tool calling is documented for the Responses API and the Agents API. This check did not read the Chat Completions tools page in full, so the absence claim is not confirmed. The caching page separates Chat-era `prompt_cache_retention` from Responses breakpoints, which supports "no explicit breakpoints" for older Chat, but that page was not a full tool list. |
| V5 | CONFIRMED | https://developers.openai.com/api/docs/guides/background | `background_options.completion_window` includes `soonest` (default, no discount), `2h` (30 percent below Standard) and `8h` (40 percent below Standard). The window section does not mark `2h` or `8h` as preview. |
| V6 | CONFIRMED | https://ai.google.dev/gemini-api/docs/interactions | "As of June 2026, it is Generally Available." The same page lists background execution for long-running tasks using `background=true` as a current capability, not as a preview. |

## Not checked

- V7 (Devin, Cursor, Windsurf). The owner left it until the extension is written.
- Beta flags: `managed-agents-2026-04-01`, `code_execution_20260120`, `web_search_20260209`, `code_execution_20260521`, the OpenAI Agents API beta mark, and the Gemini Deep Research preview.
- No live provider request was sent. No key was used.
- The Elephant-Goldfish review on Anthropic and OpenAI families did not run. The advisor route could not be pinned: `devin/swe-2-flash` is not in the catalog and no Devin account is stored; `openai-codex/gpt-6-sol` is in the catalog and has an active account, but this session does not approve it for the council agents.
