# Mainstream provider SDK churn (OpenAI, Anthropic, Google, xAI), 2026-12-22
Status: **SURVEYED from each vendor's own pages; nothing here was installed or run.** The one repo-local fact (the pinned test fixture) was read from the tree.
Marks: **READ** = seen on the cited vendor page or in this repo today. **UNKNOWN** = not established.
## 1. Why this matters to this repo
`crates/ai` has no provider SDK dependency. It speaks each provider's HTTP API through its own `codec`, `provider`, `client` and `discovery` modules (**READ**: `rg` over `Cargo.toml` and `crates/ai/Cargo.toml` found none). SDK churn therefore reaches the repo two ways:
1. **Wire-format churn the SDKs mirror.** An SDK release that removes a request parameter, renames a beta header or retires a model is a signal that the API changed, and our codecs must follow. The SDK changelogs are an early, structured source for that.
2. **The one pinned SDK fixture.** `crates/app/tests/stock_sdk/pyproject.toml` pins `anthropic==0.105.2` and `openai==2.49.0` (**READ**). ADR 0069 M19 records that this fixture "is in no recipe or workflow" (**READ**, `docs/adr/0069-rpc-clients.md:212`), so nothing exercises it.
## 2. The pins are at least one major version behind
| SDK | Pinned here | Latest seen | Source |
|---|---|---|---|
| `openai` (Python) | 2.49.0 | v3.74.1 (2026-12-18) | github.com/openai/openai-python/releases |
| `anthropic` (Python) | 0.105.2 | v2.23.0 (the search result said "4d ago"; the exact date was not read) | github.com/anthropics/anthropic-sdk-python/releases |
`openai` is one major behind (2.x against 3.x). `anthropic` is two (0.x, then 1.0.0 on 2026-08-20, then 2.x) (**READ**). Whether the fixture still passes against the current APIs is **UNKNOWN**: it has not been run in this survey, and per ADR 0069 M19 no job runs it.
## 3. What each vendor has changed (all **READ** from the vendor's page)
**OpenAI.** The Python SDK reached 3.0.0 on 2026-08-12 and the changelog carries a "BREAKING CHANGES" heading at 3.64.0 (2026-12-05). The SDK moved its HTTP client to HTTPX2; the vendor ships a migration guide (`httpx2.md`) and states the old `httpx` package is no longer installed with `openai`. Releases are frequent (3.73.0 and 3.74.1 both landed 2026-12-18).
**Anthropic.** The Python SDK went 1.0.0 (2026-08-20) to 2.0.0 and is now on 2.23.0. `MIGRATION.md` lists deprecated request parameters that are "no longer accepted" (passing them is a `TypeError`). v2.9.0 deprecated old beta header values ("a later release removes them from the SDKs"). v2.13.0 marks Claude Opus 4.5 deprecated, end-of-life 2027-01-22. v2.23.0 replaces earlier MCP beta headers with `mcp-client-2026-11-21` and changes `mcp_tool_result` items to text or image blocks.
**Google.** Google's libraries page states the legacy Gemini libraries are "deprecated as of November 30th, 2025" and "Not actively maintained": Python `google-generativeai`, JS/TS `@google/generativeai`, and Go `google.golang.org/generative-ai`. The recommended replacements are `google-genai`, `@google/genai` and `google.golang.org/genai`. The page says the legacy libraries do not give access to recent features such as the Live API and Veo.
**xAI.** The docs site lists dated retirements (a May 15, 2026 model retirement; `grok-imagine-image-quality` retired November 2, 2026 with a 60-day notice). The Chat Completions guide says it "is deprecated" in favour of the Responses API. The TypeScript SDK `@xai-official/sdk` "no longer receives new releases" (last 0.2.14) and is renamed `@grok/sdk`. A merged PR on 2026-12-18 changes the SDK's default base URL to `api.grok.com`.
## 4. Patterns across the four
- **Majors arrive quickly.** OpenAI is on its 3.x line, whose 3.0.0 is dated 2026-08-12, and Anthropic is on 2.x after a 1.0.0 dated 2026-08-20. Both lines are about four months old and each has shipped dozens of releases since (OpenAI 3.74.1, Anthropic 2.23.0).
- **Beta headers and model slugs are the unstable surface**, not core request shapes: Anthropic beta headers, OpenAI's breaking-change flag at a minor, xAI model slugs, and Google's whole legacy library.
- **Retirement comes with dated notice** (Anthropic's 2027-01-22, xAI's 60 days), so it can be tracked rather than discovered.
- **Rename and re-host churn:** xAI renamed its npm package and moved its default base URL; Google replaced entire library families. A hard-coded host or package name is a liability.
## 5. What this suggests for this repo (judgment, not fact)
1. Decide the fixture's fate: either run it in a recipe so a stale pin is visible, or delete it. Today it can rot silently (ADR 0069 M19).
2. `crates/ai/src/discovery` could treat vendor model-deprecation data as an input rather than a hand-kept list. **UNKNOWN** whether it already does; not checked.
3. Keep provider host names and beta header values in data, not in code paths. **UNKNOWN** how `crates/ai/src/provider` stores them today.
## 6. Not covered
Pricing and rate-limit changes; non-Python SDKs for OpenAI and Anthropic; Google's Vertex-specific SDK path; any SDK's behavior under test.
