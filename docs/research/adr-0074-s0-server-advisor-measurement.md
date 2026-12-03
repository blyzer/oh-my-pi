# ADR 0074 S0: measurement of the Anthropic server advisor tool, and why it was not run

Status: research note for ADR 0074 slice S0. S0 is NOT measured. No request was sent, no number below comes from a model call, and no code or config was changed.
Date: 2026-12-03
Baseline: `origin/omp2` at `666dce2412`. ADR: `docs/adr/0074-anthropic-server-advisor-tool.md`.

Evidence keys:

- **OBSERVED**: read in source or in a command's output at the baseline. Citations are `path:line`.
- **INFERENCE**: the author's reasoning from observed facts.
- **UNVERIFIED**: no run or test confirmed it.

Raw run record: `/tmp/adr0074-s0/README.md` (probes) and `/tmp/adr0074-s0/spend.txt`. Spend: 0 requests, US$0.00 of the US$3 cap.

## Question

ADR 0074 S0 asks for one recorded real request against the direct API with a sonnet executor and an opus advisor, recording the supported pairs, the response block shapes, and what `usage` reports for advisor tokens. The owner widened it to numbers for O1 to O4: tokens, cost, latency and answer quality on at most 12 fixed tasks, with and without the server advisor tool, and against the local advisor director where the code allows. The constraint was to use only authenticated routes omp already has and never to handle a key.

## Answer in short

- **No such route exists today, so nothing was run.** The only routes that can reach Anthropic cannot carry the `advisor_20260301` tool entry, or would make the caller handle the credential.
- **Money spent: US$0.00.** The cap was not approached.
- **O1 to O4 have no numbers.** This note gives no recommendation for them. It gives the protocol that would produce them and the exact missing prerequisite.
- The ADR's own unverified items (supported pairs, cost-control section) are still unverified. A web-search summary of the doc was obtained but it is secondary and disagrees with the ADR in two places (below).

## What was checked

### Routes

- OBSERVED. Installed `omp` is `omp/19.4.1`, the v1 CLI. Its help lists `--model`, `--print`, `--mode json` and `--api-key`. It has no flag that adds a provider tool entry or a beta header. A custom provider or proxy could add them, but that code would receive the credential. Not done.
- OBSERVED. The omp2 binary at `/private/tmp/omp-fix-apfs-target/debug/omp` is `omp/2.0.0`. `omp auth list` shows provider `anthropic` with one Active account whose principal is an email address and one Disabled account. It shows no `anthropic:api-key` selector.
- INFERENCE. An email principal is a login (OAuth) account, not a direct-API key. The ADR says "direct API", so this account may not be accepted for the beta, or may bill a subscription instead of the API. UNVERIFIED either way.
- OBSERVED. `HostedTool` (`crates/ai/src/call.rs:849`) has `WebSearch`, `CodeExecution`, `Retrieval`. No `Advisor`. The string `advisor_20260301` appears nowhere under `crates/`. `Retrieval` fails closed in the Anthropic codec (`crates/ai/src/codec/anthropic.rs:1447`).
- OBSERVED. The catalog `extra_body` override is typed `ReasoningBodyOverride` (`crates/catalog/src/compile.rs:4423-4424`). It cannot add a tool.
- OBSERVED. No function in `crates/ai`, `crates/ext` or `crates/http` sends a raw request body with broker-placed auth. ADR 0075 host placement is a design, not code.
- INFERENCE. A real request from omp2 needs S1 (variant, lowering, beta), a decoder for `server_tool_use` and `advisor_tool_result` (S2) and a way to turn it on (S3). That is the work S0 exists to gate. It is also a Rust build, which `AGENTS.md` routes to BuildBuddy runners.

### Doc facts that disagree with the ADR (UNVERIFIED, secondary source)

A web-search summary of the doc page, not the page itself, said:

- the beta header is spelled `advisor-tool-2026-03-01`, with one garbled variant `advisor-tool-2006-03-01` in the same answer;
- the tool has an optional `caching` field and the summary names no `max_tokens`;
- advisor output is typically 400 to 700 tokens, or 1,400 to 1,800 with thinking on;
- an example advisor id was `claude-opus-4-6`, not `claude-opus-5-5`.

The ADR lists `max_tokens` with a 1024 minimum and uses `claude-opus-5-5`. Neither side is confirmed. The recorded request settles it.

## What is missing, and what it costs the owner

The measurement needs both of these. Neither is available.

1. **A credential accepted by the direct API with the beta, that I never see.** Cheapest: the owner exports a direct-API key in their own shell and runs a harness I write; the key stays in their environment. Cost to the owner: a key with API access to a sonnet and an opus model, a budget of up to US$3, and the time to run it and send back the `/tmp/adr0074-s0/` output (not estimated; it depends on the pilot). Alternative: add an `anthropic:api-key` account to the omp2 vault (`omp auth login`), which then needs the code in item 2.
2. **A way to send the tool.** Cheapest: the owner-run harness posts the request body directly to the Messages endpoint, so no omp code is needed for the server-advisor arms. The local-director arm needs a working omp2 build with the advisor director on. It exists (`crates/agent/src/directors/advisor.rs`, enabled by `AI_ADVISOR_ENABLED`) but the commit of the prebuilt binary was not checked, so that arm needs either that binary confirmed or a build the owner approves.

## Protocol to run once both exist

Fixed before any run so the result cannot steer it.

**Tasks.** 8, two per category, written and approved by the owner before the run:

1. multi-step code fix with a unit-test oracle;
2. debugging from a log with one known root cause;
3. design choice with a hidden pitfall, graded by a rubric of checkable claims;
4. an ambiguous request where the right move is to name the ambiguity.

**Arms.** A0 sonnet alone. A1 sonnet with server advisor opus, `max_uses` 2, `max_tokens` 2048. A2 opus alone, as the ceiling. A3 sonnet with the local advisor director. For O2, run `max_uses` 1 and 4, and `max_tokens` 1024, on A1 only if budget remains.

**Grader.** Programmatic for categories 1 and 2. For 3 and 4, a blind pairwise judge from a different model family than executor or advisor, randomized order, ties allowed, candidates passed as untrusted data. The judge never grades a model of its own family.

**Per run, recorded raw:** executor input, output and cache tokens; every advisor-reported token field exactly as `usage` names it; number of advisor calls; any `advisor_tool_result_error`; wall latency; grade.

**Cost.** USD from measured tokens times catalog prices at run time. No price is assumed in this note.

**Spend control.** Pilot 2 tasks on all arms first. Compute dollars per run from that pilot. Scale tasks and arms to fit the cap. A run that cannot fit in the remaining cap at its worst case is not started. The running total is kept in `/tmp/adr0074-s0/spend.txt`.

**Noise.** 8 tasks and one rep is a small sample. A quality gap smaller than one task flip is within noise and must be reported so.

## What O1 to O4 will need from it

- **O1 pair.** Quality and cost of A1 against A0 and A2 on the same tasks.
- **O2 caps.** Advisor calls actually made per turn against `max_uses`, and how often an advisor output hits `max_tokens`.
- **O3 alongside or replace.** A1, A3 and A1 plus A3 on the same tasks. The ADR's current position is that they can run together; no data supports either choice yet.
- **O4 ceiling.** INFERENCE: if `max_tokens` caps advisor output as the ADR says, advisor output per turn is bounded by `max_uses` times `max_tokens` (4,096 tokens at the proposed 2 and 2048). The advisor's input side is not bounded by that, since it reads the transcript. That input is the number to measure.

## Untried

- Reading the doc page itself. The `read` tool was not available in this session.
- Any live request.
- The omp2 build with a patched codec.
