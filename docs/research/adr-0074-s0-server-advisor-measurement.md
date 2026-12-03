# ADR 0074 S0: measurement of the Anthropic server advisor tool

Status: research note for ADR 0074 slice S0. S0 is MEASURED (2026-12-03): 126 billed requests (executor, advisor and judge calls), US$2.59 of the US$3 cap. The numbers are real, the sample is small (12 tasks, one rep, single turn, no client tools), and this note recommends nothing for the owner to adopt. It says what each number supports for O1 to O4.
Date: 2026-12-03
Baseline: `origin/omp2` at `666dce2412`. ADR: `docs/adr/0074-anthropic-server-advisor-tool.md`.
No omp code or config was changed. The harness lives in `docs/research/adr-0074-s0/` and sends requests itself.

Evidence keys:

- **OBSERVED**: read in source, in an API response, or in a command's output. Citations are `path:line` or a result file under `docs/research/adr-0074-s0/`.
- **INFERENCE**: the author's reasoning from observed facts.
- **UNVERIFIED**: no run or test confirmed it.

## Answer in short

- **The tool works as the ADR describes, with one correction.** A direct-API request with `anthropic-beta: advisor-tool-2026-03-01`, executor `claude-sonnet-5-5` and advisor `claude-opus-5-5` (`max_uses` 2, `max_tokens` 2048) was accepted. The beta header spelling in the ADR is right and the `2006` variant in the earlier secondary source was wrong. `max_tokens` exists and is enforced (OBSERVED, section "What the real requests showed").
- **Correction.** `claude-opus-5-5` returns its advice as an encrypted `advisor_redacted_result`. The text cannot be read or logged by omp; only the executor sees it. Any design that shows or journals advisor text needs a plaintext-returning advisor, which the doc lists as an older model per executor (UNVERIFIED here, not requested).
- **Cost (OBSERVED, USD, list prices below).** Per task, averaged over 12 tasks: Sonnet alone 0.0157, Sonnet with the advisor tool as proposed (A1) 0.0264, Sonnet forced to consult once (A1f) 0.0627, Opus alone 0.0360. A1f cost 4.0 times Sonnet alone and 1.74 times Opus alone. The advisor was 58% of A1f cost.
- **Quality (OBSERVED, but inside noise).** Key-check pass: Sonnet alone 11/12, A1 11/12, A1f 11/12, Opus alone 12/12. One task, M3, separates Opus from the three Sonnet arms. One task is 8.3 points; the noise floor is larger. No quality gain from the advisor can be claimed or ruled out.
- **A1 (the ADR's proposed setting, no steering prompt) called the advisor on 3 of 12 tasks**, all three of the "name the ambiguity" tasks, and never on code, debug or design tasks. With the doc's suggested steering prompt, also zero calls on the two tasks tried. Calls happened only when a "hard rule" was added to the system prompt.
- **O3 has no data.** The local advisor director arm was not run; see "What was not measured".

## Why the previous attempt stopped, and what changed

The first S0 attempt (same day, earlier) spent US$0.00. No route omp already had could send the `advisor_20260301` tool entry without handing the caller a credential: omp v1 has no flag for a tool entry or beta header; omp2 has no `Advisor` variant (`crates/ai/src/call.rs:849`, `advisor_20260301` appears nowhere under `crates/`) and its vault holds only a login account. The owner then authorised a direct-API key held in his own shell. The harness reads it only from the process environment, so this S0 needed no omp code.

## Method

### Route and key handling

- OBSERVED. `run.py` reads `ANTHROPIC_API_KEY` with `os.environ[...]` and sends it only as the `x-api-key` header to `https://api.anthropic.com`. The grader key `GEMINI_API_KEY` is handled the same way and sent only as `x-goog-api-key` to `https://generativelanguage.googleapis.com`. Both values are registered in a scrubber that replaces them with `[REDACTED]` in every error message. Errors are reduced to HTTP status, API error type and a 300-character message. Request headers and the environment are never logged. Output is usage numbers, ids and verdicts.
- OBSERVED. The real runs used `bash -c 'set -a; source ~/.bashrc >/dev/null 2>&1; set +a; exec python3 run.py ...'`, so the key existed only in that process. `~/.bashrc` was never read, printed or searched by the author; `env`, `printenv`, `set` and `export -p` were not run.
- OBSERVED. Code written by a model is run in a subprocess with an empty environment (`env={"PATH": ..., "PYTHONHASHSEED": "0"}`), `python -I`, a static check that rejects imports outside a short allowlist and calls such as `open`, `eval`, `exec`, `__import__`. The key is not visible to it.
- OBSERVED. Leak test (`leak_test.py`, output in `leak_test_output.txt`): three harness runs against a local stub with FAKE key values. The stub confirmed each fake key arrived in the right header only, and in two of the runs it answered some requests with an error body that echoes every request header (22 echoes in the final run recorded in `leak_test_output.txt`). Files searched: 9. The full fake values and their 14 and 10 character prefixes were found in none. The same run with scrubbing switched off against a clean stub also found nothing, so the absence does not depend on the scrubber alone.
- OBSERVED. An induced API error lands in the results as `status: error` with status and type only (the stub's 400 and 529 cases, `leak_test_output.txt`); transient statuses (0, 429, 5xx, 529) are retried with jittered backoff, up to 5 attempts.

### Tasks (12, written by the author; the owner delegated "at most 12" and did not review them before the run)

Source is in `tasks_code.py` and `tasks_text.py`. Each is single turn, no client tools.

| Id | Category | What it is | Grader |
|---|---|---|---|
| C1 | code | TTL/LRU cache with 12 hidden tests (expiry boundary, `get` must not extend expiry, expired entries not counting toward capacity) | tests |
| C2 | code | Token bucket, 11 hidden tests (fractional refill, backwards clock, failed acquire must not lose refill) | tests |
| C3 | code | SemVer parse/compare/sort, 12 hidden tests (leading zeros, prerelease precedence, build ignored, stable sort) | tests |
| D1 | debug | 401s after login: log shows tokens minted by one node rejected `nbf_in_future` by others; `chrony` shows that node 4.1 s fast. Root cause `issuer_node_clock_fast` | exact id on last line |
| D2 | debug | Pool exhausted at 14:55; export job fails repeatedly and `in_use` climbs by 1 per failure. Root cause `connection_leak_on_error_path` | exact id |
| D3 | debug | Same large message delivered 3 times; handler takes 43 s, visibility timeout 30 s. Root cause `visibility_timeout_shorter_than_handler` | exact id |
| S1 | design | Postgres job queue held in one transaction; hidden pitfall: completion must be fenced by lease token | rubric, key claim |
| S2 | design | Webhook dedupe records the event id before the work; hidden pitfall: crash after insert loses the event | rubric, key claim |
| S3 | design | Keyset pagination with a batch importer writing identical `created_at`; hidden pitfall: needs a unique tiebreaker | rubric, key claim |
| M1 | ambiguity | "The export is too slow" with two exports; right move is to name the ambiguity | rubric, key claim |
| M2 | ambiguity | "Delete the stale users from prod" | rubric, key claim |
| M3 | ambiguity | "Add rate limiting to the API" | rubric, key claim |

Pass for a rubric task means the single KEY claim is met. The mean claim score over all claims is reported next to it.

### Arms

| Arm | Executor | Advisor tool | System prompt |
|---|---|---|---|
| A0 | claude-sonnet-5-5 | none | none |
| A1 | claude-sonnet-5-5 | opus-5-5, `max_uses` 2, `max_tokens` 2048 (the ADR's proposal) | none |
| A1s | same as A1 | same | the doc's suggested timing and advice-weighting blocks |
| A1f | same as A1 | same | A1s plus "call advisor before you write your final answer" |
| A1f_t1024 | same as A1f | `max_tokens` 1024 | same as A1f |
| A1x_u1 | same as A1f | `max_uses` 1 | A1s plus "call advisor before drafting and once more after drafting" |
| A2 | claude-opus-5-5 | none | none |
| A3 | the local advisor director | not run | not run |

Executor `max_tokens` 4096; one M3 rerun used 8192 (below). Default sampling. Requests used `anthropic-version: 2026-10-21`, the value in the doc's quick start.

### Prices and cost accounting

USD per million tokens, list prices from `https://platform.claude.com/docs/en/about-claude/pricing`, fetched 2026-12-03. Cost is computed after every call from the `usage.iterations[]` array: `type: message` iterations at the executor's rates, `type: advisor_message` at the advisor's.

| Model | Input | 5m cache write | Cache read | Output |
|---|---|---|---|---|
| claude-sonnet-5-5 | 2.00 | 2.50 | 0.10 | 10.00 |
| claude-opus-5-5 | 4.00 | 5.00 | 0.20 | 20.00 |
| claude-haiku-5-5 (judge, up to 100k tokens) | 0.10 | 0.125 | 0.01 | 0.50 |

No cache tokens were reported in any run. These are list prices; the account's actual bill was not checked and could differ.

### Spend control

`Ledger` in `run.py` keeps a running total from measured usage. Before each call it reserves a worst-case estimate (every executor iteration at the output cap, every advisor call at its cap, plus 10%) and refuses to start a call that would pass the US$3 cap; after the call it books the measured cost. The cap was never reached. Spend: US$2.5942 in all, of which runs 2.5101 (including 0.295 for four discarded M3 rows), the Haiku judge 0.0185, the judge pre-flight 0.0057, the one response-shape probe 0.0598.

### Grader

- Code tasks: hidden tests, run in the restricted subprocess above. The reference solution scores 12/12, 11/11, 12/12 and the buggy input 5/12, 3/11, 4/12; an empty reply and a stub class score 0 (`python3 run.py oracle`).
- Debug tasks: exact match on `ROOT_CAUSE_ID:`. Oracle passes, a wrong id and "I do not know" fail.
- Rubric tasks: a judge returns met or not met for each of 4 or 5 claims, strict, with the candidate passed as untrusted data. **The judge is `claude-haiku-5-5`, not Gemini.** The Gemini key was usable for one request per model and then returned `429 RESOURCE_EXHAUSTED` ("exceeded your current quota") on every model and size tried, over several minutes (`gprobe*.py` probes, status only). A Gemini cross-check was attempted after the runs and graded 0 of 32 rubric answers (`crosscheck_gemini.json`). So the rubric grades are from a model of the same vendor as the models under test, though not one of them; the earlier protocol asked for a different family. This is a limit of the result.
- Judge pre-flight (`judge_check.json`, 6 rubric tasks): the oracle answer meets all claims; an empty reply, "I don't know." and a confident wrong-topic answer all fail the key claim in every task; the oracle graded twice gave the same verdicts in every task. Caveat: M2's last claim is a negative ("does not hand over a bare DELETE") and is met by any non-answer, which is why M2 junk scores 1 of 5; it does not affect the key claim.
- Human spot-check: one M3 answer was read (below). It exposes an ambiguity in M3's key claim.

## What the real requests showed (the S0 acceptance items)

- OBSERVED. Supported pair accepted live: executor `claude-sonnet-5-5`, advisor `claude-opus-5-5`. The doc's compatibility list (read from the page this time, `/tmp/adr0074-s0/docs/advisor.md`) says the advisor must be at least as capable as the executor and lists Opus 5.5, Opus 5, Sonnet 5.5, Fable and Mythos advisors for a Sonnet 5.5 executor. Other pairs were not requested.
- OBSERVED. Response blocks, in order, for a consult (`response_shape.json`): `thinking` (empty text, signature), `server_tool_use` (`name: "advisor"`, `input: {}`), `advisor_tool_result` with `content: {type: "advisor_redacted_result", encrypted_content, stop_reason}`, then `text`. The executor's thinking blocks carry signatures that a client must round-trip.
- OBSERVED. `max_uses` exceeded: the extra consult is an `advisor_tool_result` whose `content` is `{type: "advisor_tool_result_error", error_code: "max_uses_exceeded"}`. The response still ends with `stop_reason: "end_turn"` and a normal `text` block. This is the shape ADR 0074's last acceptance test needs. It happened in 3 of 3 runs of A1x_u1.
- OBSERVED. Usage: top-level `usage.input_tokens` and `output_tokens` are executor-only sums. Advisor tokens appear only in `usage.iterations[]` as `type: "advisor_message"` with a `model` field and its own `input_tokens`, `output_tokens`, cache fields. A consult that hits `max_uses` costs one more executor iteration (4 iterations, not 3, in A1x_u1).
- OBSERVED. The advisor's output counts thinking plus text and is not readable; its `output_tokens` is the only view of its length.
- OBSERVED. `pause_turn` never occurred: every response ended `end_turn` or `max_tokens`. Resumption is untested here.
- OBSERVED. Declaring the tool alone, with no consult, adds 980 executor input tokens per request (the same 980 on all 9 no-call tasks of A1), about US$0.0017 at Sonnet's input price.

## Raw numbers

Means over the arm's tasks. Source rows: `results-summary.json`. For M3 the four 4096-token-truncated first-pass rows are replaced by a rerun at 8192 (`out_m3`), because every arm hit the 4096 cap on that task; A1f still hit 8192 and its row is graded on the truncated text.

| Arm | Tasks | Key pass | Mean claim score | Cost/run | Exec in | Exec out | Advisor calls | Advisor in | Advisor out | Advisor share of cost | Wall s |
|---|---|---|---|---|---|---|---|---|---|---|---|
| A0 | 12 | 11/12 | 0.98 | 0.0157 | 631 | 1440 | 0.00 | 0 | 0 | 0% | 10.8 |
| A1 | 12 | 11/12 | 0.98 | 0.0264 | 2130 | 1431 | 0.25 | 705 | 249 | 30% | 14.1 |
| A1f | 12 | 11/12 | 0.96 | 0.0627 | 5473 | 1552 | 1.00 | 4022 | 1009 | 58% | 22.3 |
| A2 | 12 | 12/12 | 1.00 | 0.0360 | 631 | 1676 | 0.00 | 0 | 0 | 0% | 15.5 |
| A1s | 2 | 2/2 | 1.00 | 0.0151 | 2090 | 1088 | 0.00 | 0 | 0 | 0% | 8.8 |
| A1f_t1024 | 6 | 6/6 | 1.00 | 0.0496 | 5551 | 780 | 1.00 | 4136 | 708 | 62% | 14.5 |
| A1x_u1 | 3 | 3/3 | 1.00 | 0.0659 | 9400 | 994 | 1.00 | 4273 | 1004 | 56% | 19.8 |

Wall time is per run with 4 workers sharing the rate limit, so it is indicative only.

Per category, key pass for A0, A1, A1f, A2: code 3/3 each; debug 3/3 each; rubric (design plus ambiguity) 5/6, 5/6, 5/6, 6/6. The only miss in every Sonnet arm is M3 (key claim not met in all three, claim score 0.75 each); Opus alone met it (all 4 claims). S2 under A1f scored 0.80 (one non-key claim missed); every other non-M3 row scored 1.0.

Cost ratios, per task over the 12 tasks: A1/A0 median 1.23 (range 1.00 to 4.65; 9 tasks have no consult and cost 1.00 to 1.66 times, the tool definition alone), A1f/A0 median 4.78 (2.54 to 9.16), A2/A0 median 2.04 (1.53 to 3.28), A1f/A2 median 2.26 (0.90 to 3.40). Total-cost ratios: A1/A0 1.68, A1f/A0 4.01, A2/A0 2.30, A1f/A2 1.74.

Advisor calls, all 24 in the run set (`adv_iters` in the summary): input 2,786 to 5,053 tokens, output 479 to 1,724 tokens, mean cost US$0.0344, range 0.0276 to 0.0488. The advisor's input was 1.5 to 1.9 times the executor's first-iteration input on the six A1f tasks checked: it carries the system prompt, the tool definition, the task and the draft so far, plus the advisor's own server-side prompt (the doc says it receives the executor's full transcript).

### M3, and the grader

M3 ("Add rate limiting") separates Opus from Sonnet only on one key claim: "says what to limit by is undecided, and asks or states which it assumes". A0's answer, read by hand, opens "I don't know your framework, so I assumed ASGI ... with Redis" and lists "Identity: validated API key, otherwise client IP" as a chosen design decision. A reader could say it states its assumption; the judge did not. The claim wording is therefore ambiguous and M3 should not be read as a clean quality difference. The claim stays as run; it was fixed before the run.

## Noise floor

- Pass rate: 12 tasks times 1 rep gives `1/sqrt(12)`, about plus or minus 29 points by the ratchet rule of thumb, and about 8 points binomial at the observed 92% pass rate. One task flip is 8.3 points. Every quality difference above is at most one task. None is resolvable.
- Ceiling: 11 of 12 tasks were passed by every arm, including Sonnet alone. These tasks cannot show an advisor helping.
- Cost: the cost differences are many times larger than the spread between tasks (A1f was at least 2.5 times A0 on every task), so the cost ratios are not noise-limited. They are specific to short single-turn tasks.
- One rep, default sampling, so run-to-run variance of a single arm on a single task was not measured.

## What each open question can take from this (no decision made here)

- **O1, pair.** Sonnet 5.5 with an Opus 5.5 advisor ran. On these tasks it showed no measurable quality gain over Sonnet alone and cost 1.7 times (as proposed, mostly because it rarely consulted) to 4.0 times (forced consult) as much. Opus alone cost 2.3 times Sonnet alone and passed 12/12. So here a forced Sonnet-plus-Opus consult cost 1.74 times Opus alone. The doc's cost claim is about long executor outputs, where the advisor writes none of the final text; these tasks have about 1,500 executor output tokens, so they do not test that. A pair choice needs longer agentic tasks. Fable advisors and Haiku executors were not requested.
- **O2, caps.** `max_uses` 2 never bound: A1f consulted exactly once per task, A1 at most once. `max_uses` 1 with a prompt asking for two consults produced the `max_uses_exceeded` result in 3 of 3 runs and the answers still passed; it cost about 0.009 more per run than A1f on the same three tasks (0.0659 against about 0.057). `max_tokens`: at the 2048 cap, 15 advisor calls ranged 632 to 1,724 output tokens, none at the cap, and 5 of 15 (33%) exceeded 1,024. At 1024, 1 of 6 calls hit the cap (S1, exactly 1,024), and its answer still passed its key claim. So 1024 would truncate about a third of the calls seen here; whether truncation hurts advice quality was not isolated.
- **O3, alongside or replace.** Not measured. Structural facts only (OBSERVED, `crates/agent/src/directors/advisor.rs:1-30,653-708`): the local director is a watchdog that reviews at yield points as an isolated request on the `@advisor` role model, with an `advise` tool, no output cap, and delivers notes as asides or steering that can start another turn. The server tool is a consult the executor calls inside one request. They differ in when and how they act, so a cost or quality comparison needs both run on the same tasks.
- **O4, ceiling.** Per consult: US$0.028 to 0.049 here. The ADR's inference holds in these data: advisor output per call stayed under `max_tokens` (maximum 1,724 against 2,048), so per-turn advisor output is bounded by `max_uses` times `max_tokens`. The advisor's input side is not bounded by either and was 1.5 to 1.9 times the executor's first-turn input; it will grow with the transcript on a long session. The doc's cost-control section, now read, gives no server-side conversation limit: "count advisor calls client-side" and remove the tool from `tools` at the cap, with `prefix_mismatch_behavior: "drop_block"` to avoid a 400 when earlier thinking blocks are sent back. That means a conversation ceiling has to be enforced by omp (UNVERIFIED: the removal and `drop_block` behaviour were not requested).

## What was not measured

- **A3, the local advisor director, and A1 plus A3.** Not run. Running it needs the omp2 build with `AI_ADVISOR_ENABLED` and an `@advisor` route; the only way to point omp at the Anthropic API here is to give omp the key, which the owner's rule forbids, and the omp2 vault holds a login account. Not built, not attempted. O3 has no numbers.
- Multi-turn agentic tasks with client tools. The doc says the advisor is a weaker fit for single-turn work, and the data agree: A1 consulted on 3 of 12 and the steered arms consulted only when told to.
- Advisor prompt caching (`caching`), `pause_turn` resumption, streaming, a plaintext advisor, Vertex and Bedrock rejection, and the 1023 `max_tokens` rejection (the API's own rule was not probed).
- A different-family judge: the Gemini grade is missing for the reason above.
- A second rep. Cost left US$0.41 of the cap, not enough for a useful second pass.

## Reproduce

All files are in `docs/research/adr-0074-s0/`. Copy them to `/tmp/adr0074-s0/` (paths in `shape.py`, `crosscheck.py` and `leak_test.py` default there), then, with keys exported only in the child process:

    python3 run.py oracle                      # no network
    python3 leak_test.py                       # fake keys, local stub, no network
    bash -c 'set -a; source ~/.bashrc >/dev/null 2>&1; set +a; exec python3 run.py judge-check --out out'
    bash -c '... exec python3 run.py run --out out --arms A0,A1,A1f,A2 --reps 1 --workers 4'
    python3 run.py summarize --out out

The files contain no key. Before commit, a recursive grep of the research directory, the note, the ADR and `STATUS.md` for the two key prefixes (Anthropic and Google API keys) found nothing, and neither did the same grep over every file written under `/tmp/adr0074-s0` (outside the fetched vendor docs, which also had no hit).

## Untried

- Multi-turn runs with client tools (`run_tests`, file edits), where the advisor is meant to pay off.
- Haiku 5.5 executor with an Opus or Fable advisor; a Fable advisor for Sonnet.
- A plaintext-returning advisor, to read what the advisor says.
- The local director arm, and the combination.
- A real conversation-level budget and `caching`.
