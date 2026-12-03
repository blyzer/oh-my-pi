# Semantic find spike (ADR 0060 S0): result and verdict

Date: 2026-12-03. Branch `docs/adr0060-s0-spike` from `origin/omp2` at `666dce2412`.
Decision record: [ADR 0060](../adr/0060-semantic-find.md) (D1 thresholds, owner-accepted on 2026-12-03 with its recommended answers).
Artifacts: [`semantic-find-spike/`](semantic-find-spike/) (`queries.json` frozen at `2066591ded`, `queries.sha256`, `spike.py` runner, `report.py`, `results/`).

## Verdict: NO-GO

The ADR's S0 gate is GO only if all three hold. Two fail on measured numbers:

| Gate (ADR 0060 D1) | Threshold | Measured | Result |
|---|---|---|---|
| Top-5 recall gain over `grep` | at least +20 pts | not established: 1 of 21 positive queries run (q21: cascade hit, grep G1 hit) | **not met** (cannot pass on n = 1) |
| Median cost per query | at most US$0.10 | US$0.60 (lower bound) to US$1.70 (upper bound), n = 1 | **fails** (6x to 17x over) |
| p95 wall time per query | at most 20 s | 387 s (n = 1); a single slow-tier request took 56-153 s | **fails** (19x over) |

The cost and latency failures are not sensitive to the recall result. Each slow-tier request costs roughly US$0.1 to US$0.6 at the assumed price and takes tens of seconds, so no reading of the recall data can bring the cascade within the thresholds on the `slow` tier.

Consequence under D1: no-go closes the gap as "not needed" (class b). Nothing in D2-D10 is built. S1 is not started.

## Recall at 5

Positives: 21. Negatives: 4 (questions whose answer is not in the repository). Noise floor for recall over 21 queries and 1 rep: 1/sqrt(21) = 21.8 pts.

| Method | Recall@5 (positives) | Negatives correctly abstained | Notes |
|---|---|---|---|
| `grep` G1 (frozen primary: keyword coverage, then occurrences, then path; abstain under ceil(k/2) keyword coverage) | **8/21 = 38.1%** | 0/4 (returned files for every negative) | free, all 25 queries |
| `grep` G2 (the v1 lexical prior alone; diagnostic) | 4/21 = 19.0% | not scored | free, all 25 queries |
| Cascade (v1 port, `slow` tier, threshold 0.5) | **1/1 measured** (q21 hit); 20 of 21 not run | not run | pilot only |

The cascade's recall is not established. The pilot is one query, and the recall gate cannot pass on fewer than all positives.

## Cost and wall time

| Measure | Value | Basis |
|---|---|---|
| Median cost per query | US$0.60 lower / US$1.70 upper | n = 1 (pilot q21): 15 requests, 282 KB input, 3.3 KB output |
| p95 wall time per query | 387 s | n = 1; wave ends 83 s, 237 s, 387 s |
| p95 single request | 154 s | 15 requests, all succeeded, no retries, no errors |
| Requests failed or retried | 0 / 0 | `errors.jsonl` absent |

Price assumption: `slow` resolves to `anthropic/claude-fable-5-2` (read from the user's `modelRoles` config). Input US$8/MTok and output US$40/MTok, as quoted by the LiteLLM price page for Anthropic's list price on 2026-12-01. The kernel reports no usage, so the lower bound uses bytes/4 and the upper bound uses bytes/3 plus a 1,500-token hidden-reasoning allowance per request. Real spend lies between the two.

**Spend.** Spike ledger, upper bound: US$1.70 of the US$5.00 cap. Lower bound: US$0.60. Three small probe calls before the pilot (2-10 KB each) are not in the ledger and cost under US$0.01. Remaining cap on the upper bound: US$3.30.

**Why the run stopped after the pilot.** Each further query costs an estimated US$0.6 to US$1.7 and about 6.5 minutes. Finishing all 21 positives would cost an estimated US$13 to US$36, far above the cap. The verdict is already decided by the cost and wall gates, so I did not spend the remaining budget. This was my decision, not the cap's, and the owner can override it.

## Frozen protocol and deviations

- **Queries.** 25 queries over this repository, written before any run. Each has expected files, a provenance line recording where the expected answer came from, and a one-line reason it is hard. Of the 21 positives, 20 expect source files and one (q21) expects a research note. Negatives are 4 (Kubernetes, Stripe, Kafka, RabbitMQ). The keyword lists were fixed before any run and not tuned against the corpus. The fixture SHA-256 is `3ff67fff0758504810f32bbd51ed4ef3eaf684f847daf6b9f8457c8687ae2706`; the runner refuses to run if it changes.
- **Corpus.** `git archive` of `666dce2412`, 5,068 files, extracted outside the worktree. Both arms searched the same eligible files (v1 tree.ts rules: deny directories, lockfiles, secret files, binary extensions, NUL in the first 8 KiB).
- **Grading.** Programmatic: an expected file, or any path under an expected directory, must be among the first five files returned. No model grades anything. Because nothing grades with a model, the "judge differs from the model under test" rule has no pair here: the cascade's own `slow` tier is the judge, and the programmatic grader is separate.
- **v1 source.** The ADR cites `cascade.ts` at 509 lines. The v1 checkout at `omp-v19.2.1` (b55cd1bb66) has 586 lines. The port follows the 19.2.1 code; the constants match the ADR.
- **Python port.** Simplified. The Spotlight ranking path is omitted (the ADR does not use it). Keyword derivation, windowing, sketching, heat merging, IDF and the file score are ported from the v1 source.
- **Oracle ceiling.** An oracle judge that answers correctly for every expected file reaches 17/21 = 81% recall@5. The top-128 lexical prefilter never reads four expected files. This is a property of the v1 design under these keywords, not a runner bug, and it caps the cascade at 81% under this protocol.
- **20 s deadline (ADR D10).** The pilot ran 387 s. At 20 s no wave had finished, so under D10 the device would have returned a tool error with no hits.
- **Noise.** One rep per query. At n = 1 the cascade's figures are anecdotes, not measurements.

## Preflight (free, before the real run)

- Store and parser: the parser returns null for empty, prose, out-of-range (140, -3), non-numeric, and boolean answers; numeric strings are accepted.
- Oracle judge: 17/21 recall@5, 4/4 negatives abstained.
- Null judge at 0: 0/21. Null judge at 100: 1/21 (an arbitrary top-5 from the sort order).
- Constant 50: 1/21.
- Induced API error, every third call: the runner retried and all 11 requests succeeded (5 retries, 0 failed after retries), so `errors.jsonl` stayed empty and the run was scored. Deviation: the ADR contract's strict scoring treats pass-on-retry as a fail; this runner scores it and counts it in `retries`. The pilot had 0 retries, so no reported number is affected. Recorded here rather than changed after the fact.
- Every call failing: 28 of 28 requests failed, the query is marked `status: error`, and no file is scored as zero.
- Determinism: the same oracle judge on the same query, run twice, gives identical top-5 (`docs/research/minimizer-savings.md` first).
- Not run: a judge that answers a confident answer to the wrong question. That needs a live judge, which the zero-spend preflight does not have.

## Judgement

Under the ADR's own thresholds, the answer is NO-GO, and it rests on cost and latency rather than recall. `grep` (G1) is a stronger baseline than the ADR may have assumed: it reaches 38% recall@5 for free, and its one weakness is abstention (0/4 on negatives). If the owner wants the recall question answered, the run would need a cheaper tier, a smaller sketch budget, or fewer waves. Those would be new protocols and new flows, not a rerun of this one.

## Untried levers

- A cheaper judge tier (the `smol` or `judge` role) would change cost and latency by an order of magnitude. It would also be a different spike, and it was not run.
- Smaller sketch budgets or fewer windows per file. Again a new protocol.
- Raising the 0.5 threshold or using the v1 0.2 value. Both are sensitivities on the same data, not a fix for cost.
