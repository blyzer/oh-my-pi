> Run 2026-12-10 locally on this Mac with `anthropic/claude-sonnet-5-5`, added to the omp2 user config `~/.o2/models.toml` with the prices from the omp1 config (2 / 10 / 0.10 / 2.50 USD per MTok), because the bundled catalog does not list it. Debug build. Harness-reported spend: 1.079 USD of a 2.50 USD cap. One earlier mid-turn run before the prices were set was not counted by the harness (estimated under 0.50 USD). Raw logs stay local.

# ADR 0056 P1: mid-turn copy cache measurement

- Status: completed
- Date (UTC): 2026-12-10 02:41
- Branch: `HEAD` at `080c2f912d`
- Binary: `/Users/enverfrancisco/repositories/omp-work/adr0056-local/target/debug/omp` (omp/2.0.0)
- Model: `anthropic/claude-sonnet-5-5`
- Reported spend: 1.0788 USD of a 2.50 USD hard cap
- Run log directory: `docs/audits/adr0056-p1-runs/20261210T023727Z` (raw stdout events, stderr logs, `requests.jsonl`, `result.json` per run)

## Every request

| Run | Invocation | # | Model | Input | Output | Cache read | Cache write | Cost (USD) | Stop |
|---|---|---|---|---|---|---|---|---|---|
| midturn-1 | child | 1 | claude-sonnet-5-5 | 4 | 116 | 10,584 | 88,129 | 0.2225 | toolUse |
| midturn-1 | child | 2 | claude-sonnet-5-5 | 4 | 186 | 98,609 | 256 | 0.0124 | toolUse |
| midturn-1 | child | 3 | claude-sonnet-5-5 | 4 | 168 | 98,609 | 733 | 0.0134 | toolUse |
| midturn-1 | child | 4 | claude-sonnet-5-5 | 4 | 150 | 99,238 | 275 | 0.0121 | toolUse |
| midturn-1 | child | 5 | claude-sonnet-5-5 | 4 | 207 | 99,238 | 750 | 0.0139 | toolUse |
| midturn-1 | copy | 1 | claude-sonnet-5-5 | 4 | 5 | 98,609 | 288 | 0.0106 | stop |
| clean-1 | child | 1 | claude-sonnet-5-5 | 4 | 81 | 10,584 | 88,112 | 0.2222 | toolUse |
| clean-1 | child | 2 | claude-sonnet-5-5 | 4 | 5 | 98,593 | 686 | 0.0116 | stop |
| clean-1 | copy | 1 | claude-sonnet-5-5 | 4 | 5 | 99,175 | 132 | 0.0103 | stop |
| clean-1 | next | 1 | claude-sonnet-5-5 | 4 | 6 | 99,175 | 133 | 0.0103 | stop |
| midturn-2 | child | 1 | claude-sonnet-5-5 | 4 | 114 | 10,584 | 88,124 | 0.2225 | toolUse |
| midturn-2 | child | 2 | claude-sonnet-5-5 | 4 | 192 | 98,604 | 254 | 0.0124 | toolUse |
| midturn-2 | child | 3 | claude-sonnet-5-5 | 4 | 172 | 98,604 | 731 | 0.0134 | toolUse |
| midturn-2 | child | 4 | claude-sonnet-5-5 | 4 | 152 | 99,231 | 276 | 0.0121 | toolUse |
| midturn-2 | child | 5 | claude-sonnet-5-5 | 4 | 197 | 99,231 | 755 | 0.0138 | toolUse |
| midturn-2 | copy | 1 | claude-sonnet-5-5 | 4 | 5 | 98,604 | 286 | 0.0106 | stop |
| clean-2 | child | 1 | claude-sonnet-5-5 | 4 | 85 | 10,584 | 88,119 | 0.2222 | toolUse |
| clean-2 | child | 2 | claude-sonnet-5-5 | 4 | 5 | 98,600 | 694 | 0.0117 | stop |
| clean-2 | copy | 1 | claude-sonnet-5-5 | 4 | 5 | 99,190 | 132 | 0.0103 | stop |
| clean-2 | next | 1 | claude-sonnet-5-5 | 4 | 6 | 99,190 | 133 | 0.0103 | stop |

## Verdicts

| Run | Verdict | Cache hit at the copy point | Cache hit on the child's next turn | Copy read / wrote |
|---|---|---|---|---|
| clean #1 | measured | 0.999 | 0.999 | 99,175 / 132 |
| clean #2 | measured | 0.999 | 0.999 | 99,190 / 132 |
| midturn #3 | measured | 0.997 | 0.997 | 98,609 / 288 |
| midturn #4 | measured | 0.997 | 0.997 | 98,604 / 286 |

- clean: 2/2 measured, 0 prefix mismatch, 0 other; median copy 0.999, median child next 0.999
- midturn: 2/2 measured, 0 prefix mismatch, 0 other; median copy 0.997, median child next 0.997


Share = cache read / (input + cache read + cache write). A cache figure is quoted only
when the system and tools digests of the child's last request and the copy's first request
are equal (ADR 0056 P1 control 1); otherwise the verdict is `prefix mismatch`.
