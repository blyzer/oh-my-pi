# ADR 0056 D7: an over-long probe `stage` or `watch`, truncate or drop

- Status: provisional verdict, not owner-reviewed. This note changes no code and no ADR text. ADR 0056 stays Accepted (`docs/adr/STATUS.md:83`).
- Date: 2026-12-10
- Base: `origin/omp2` at `2f12974cdc`. Line numbers are for that commit unless marked otherwise.
- Method: Elephant-Goldfish Model (EGM). Personas: `.claude/agents/`. Procedure: `.claude/skills/egm-review/SKILL.md`. Three fresh-context reviewers, run with the `task` tool on `anthropic/claude-sonnet-5-5`. The synthesizer was not run (see Spend).
- Spend: 2.3259 USD for the three reviewers. Cap 2.50 USD: not exceeded. Stop line 2.25 USD: exceeded by 0.08 USD (see Spend).
- Job ids (transcripts are local, not committed): `Adr0056D7Egm.EgmDesign`, `Adr0056D7Egm.EgmZoomOut`, `Adr0056D7Egm.EgmCodebase`.
- Nothing was built or tested. This change is docs only.

## Question

ADR 0056 D7 (`docs/adr/0056-subagent-consult-tools.md:51`) says a probe reply is parsed by a pure function and "an unparseable reply is dropped, never shown". `parse_reply` (`crates/driver/src/completion_probe.rs:123-153`) and `check_text` (`:155-164`) drop the whole reply with `EstimateError::TooLong` when `stage` is over 80 characters (`MAX_STAGE_CHARS`, `:27`) or `watch` is over 200 (`MAX_WATCH_CHARS`, `:30`).

Live evidence: a run on `claude-sonnet-5-5` returned a `stage` of 111, 160 and 184 characters. Every reply was dropped, so no estimate showed (`docs/adr/TASKS.md:266`). PR #952 (`1b7815d914`, on `origin/omp2`) then added the limits to the probe question (`PROBE_TASK`, `crates/driver/src/subagent/probe.rs:33-37`; test at `:190`). The ledger does not say whether the 111/160/184 run used the wording from before #952. Nothing measures the drop rate since #952.

Option A, TRUNCATE: cut `stage` to 80 and `watch` to 200 characters, keep every other rule. Option B, DROP: keep D7 as written.

The owner's first lean was A. It was not given to the reviewers, so it could not anchor them.

## Verdict

**B, DROP, provisional: keep D7 and `parse_reply` as written until a measured drop rate says otherwise.** The panel split 2 to 1 for B. The synthesizer was not run, so this is the Elephant's reading of three reports, not an `egm-synthesizer` verdict. The owner decides; see "Owner question".

Why B for now: the only drop evidence is three drops. Each was recorded before the wording fix, or the ledger does not say it came after. Whether the probe question stated the limits during those runs is not recorded. Switching an Accepted ADR and the parser on that is premature. Measuring costs no code change (see "Flip trigger"), and Option A is small enough to apply later (see "Option A").

What would make A the right answer now: the owner accepts a 1 to 3 percent drop rate as a cost of probing and prefers a visible estimate over a dropped one; or a measured drop rate on the post-#952 wording that is high enough to make the probe useless.

## Panel

| Reviewer | Persona | Verdict | Model requests | Output tokens | Cache read | Cache write | USD |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `EgmDesign` | `egm-design` (hostile design critic) | B | 14 | 12,057 | 1,228,104 | 120,615 | 0.7259 |
| `EgmZoomOut` | `egm-zoom-out` (skeptical architect) | B | 22 | 13,132 | 2,068,164 | 121,239 | 0.8232 |
| `EgmCodebase` | `egm-codebase-details` (code auditor) | A | 13 | 16,285 | 1,131,415 | 125,188 | 0.7768 |
| **Total** | | 2 B, 1 A | 49 | 41,474 | 4,427,683 | 367,042 | **2.3259** |

Source: the `usage` and `cost` fields in the three reviewer transcripts, summed by script after the last reviewer finished. Model requests are assistant turns with usage; they are not the same as tool calls. Uncached input: 104 tokens in total. Transcripts also show an `lfm2-1.2b` entry in each run; it is a local model with no reported cost, and I did not count its tokens.

The harness labelled each reviewer run `:high`. The brief asked for medium effort. The label is what the harness reported; I did not check how it was set.

Not used: `egm-implementation-readiness` (nothing to implement), `egm-inventive-catalyst`, `egm-structural`, `egm-style`, `egm-comprehension` (no new document), and `egm-synthesizer` (spend, see below).

## What each reviewer said

Marked (verified) = I re-checked the citation on `origin/omp2`.

**EgmDesign, B.**
- "Dropped, never shown" protects the all-or-nothing shape, not the length. It guards the `/hub` row and the parent journal against model text steered by a hostile child journal. Truncation keeps that only if the control-character check runs on the whole field before the cut, and the 2,048-byte reply cap still runs first (`completion_probe.rs:24`, `:160`) (verified).
- An Accepted ADR should not change for an unmeasured problem. The parser test table asserts `TooLong` (`completion_probe.rs:354-365`) (verified). An in-place `## Amendment (YYYY-MM-DD)` is the right form; precedents `docs/adr/0003-one-authoritative-session-tree.md:121` and `docs/adr/0007-subagent-filesystem-isolation.md:60` (verified).
- A drop is only a debug log, so the hub looks the same as "not probed yet" (`probe.rs:112`) (verified).
- Its first reason for B was that `PROBE_TASK` never mentions 80 or 200. That was true of the stale checkout it read. It is false of `origin/omp2` (see Corrections). The reason now is that the fix is untested.
- Strongest counter-argument: B fails closed, so the probe spend is wasted and nothing says so.
- Would change its mind: a measured over-length drop rate above a few percent after `PROBE_TASK` states the limits, or a decision that the hub row must always show something.
- Side finding (reviewer's reading, untested): `char::is_control` (`completion_probe.rs:160`) does not cover Unicode format characters such as bidirectional overrides. The gap exists under A and B.

**EgmZoomOut, B.**
- The parser is the wrong place to fix a missing instruction, and #952 supplies the instruction.
- `parse_reply`'s doc comment says everything else "is refused rather than repaired" and lists "an over-long or control-character field" (`completion_probe.rs:115-118`) (verified). The over-long drop is a written policy.
- The display already clips: `<text truncate>` in `crates/chat/src/overlays/hub.rs:874-883` (verified). A parser cut is harmless, but not needed for layout.
- No shared truncation helper fits. `clamp_text` (`crates/agent/src/dispatch.rs:3728`) is private, byte and line based, and adds an ellipsis. Several private `floor_char_boundary` and `truncate_chars` copies exist (`crates/ai/src/debug_wire.rs:108`, `crates/tools/src/read/profile.rs:118`, others) (verified by grep). Option A needs about three lines of `chars().take(n)`, plus the work listed under "Option A".
- Strongest counter-argument: a drop is expensive. `probe_delay` backs off from 30 s up to 300 s (`completion_probe.rs:35-39`, `:166-182`), so one 81-character `stage` costs a full model turn and up to five minutes of stale estimate. `pct` is the useful part.
- Would change its mind: more than about 5% of real probes dropping with `TooLong` after #952, or two consecutive drops on one child. Also: overruns of only 81 to 100 characters, or drops concentrated in `stage`.
- Suggested next step: count `TooLong` drops and leave `parse_reply` and D7 alone. This matches the flip trigger below.

**EgmCodebase, A.**
- `TooLong` fires only after the `Oversized`, `Empty`, `NotOneLine`, `Malformed`, `PctOutOfRange` and `EmptyStage` checks, and before the control-character check (`completion_probe.rs:123-162`).
- Nothing relies on the 80 and 200 bound. The scheduler passes the strings on (`crates/driver/src/subagent/workpool_scheduler.rs:117-138`); `set_estimate` takes them as given (`crates/session/src/components/jobs.rs:284-290`) (verified); the row clips at render.
- Safest A: trim; check control characters on the whole field; cut with `chars().take(max)`; `trim_end()`. Keep `Oversized` and `ControlChar` strict.
- Tests: move the three "over the limit" rows from `dropped_replies` to `accepted_replies`; add a cut that leaves trailing whitespace, and a control character past the cut (still dropped); remove `TooLong`.
- The comment at `completion_probe.rs:19-23` gives 1,680 bytes as the worst case when each character is a six-byte escape. A character outside the Basic Multilingual Plane is a 12-byte surrogate pair, so that bound is too low for such characters. The 2,048-byte reply cap still applies first, so nothing breaks; the comment is incomplete.
- Strongest counter-argument: truncation is repair, and this module's stated policy is refuse, not repair. A cut phrase can mislead.
- Would change its mind: a near-zero measured `TooLong` rate once `PROBE_TASK` states the limits, or a consumer where a mid-sentence cut misleads.

## Corrections to the reviewers' inputs

1. Two reviewers read `crates/driver/src/subagent/probe.rs` in the main checkout. It is detached at `9d0de5374a`, before #952, so it does not have the new wording. `EgmDesign` and `EgmCodebase` then wrote that `PROBE_TASK` never states the limits and that no test covers it. On `origin/omp2` both are false (`probe.rs:33-37`, `:190`). `EgmDesign`'s first reason for B rested on that. `EgmCodebase`'s case for A does not depend on it. Their `probe.rs` line numbers (`:77-108`, `:103-105`) are for the old file. `EgmZoomOut` cited #952 directly and did not have this problem.
2. The brief said the 111/160/184 evidence is in no repo file. It is in `docs/adr/TASKS.md:266`.
3. Reviewers were told to use at most 10 tool calls. Transcripts show 13, 14 and 22 model requests. Requests and tool calls are different counts, so I cannot say from this whether the limit was broken.

## Second pass: viewpoints

AGENTS.md asks for two passes: several viewpoints, and fresh-context reviewers. The fresh-context pass is the panel above. The viewpoints pass is mine, not fresh-context:

- Facts: three drops, 111, 160, 184 characters, against 80 (`TASKS.md:266`). Wording added in #952. No measurement since. The hub row clips.
- Gut: a paid answer that is dropped feels wasteful, and the owner leans to truncate.
- Risk: a cut `stage` can end mid-word; a cut `watch` can lose a "not". An Accepted ADR changes on no data.
- Benefit: truncation makes a dead feature work at once, and `pct` is the useful part.
- New options: log the drop reason with a count; cut at a word boundary with a visible ellipsis inside the cap; re-ask once.
- Process: measure first. The trigger is cheap, and Option A is specified below, so deciding later costs one small PR.

## Flip trigger

Measure on a build that contains #952 (`origin/omp2` at or after `1b7815d914`), with `sv_task_completion_probe` on, `claude-sonnet-5-5` as the child model, and driver debug logging on. A dropped reply already logs at `probe.rs:112` as `completion probe reply dropped`, and a `TooLong` error names the field and length (`completion_probe.rs` `EstimateError::TooLong`, about lines 88-93). No code change is needed to count.

Switch to Option A if either holds over at least 40 real probes on at least 3 different children:

- `TooLong` drops are 5% or more of probes (2 of 40 or more); or
- two `TooLong` drops in a row on one child.

If there are 0 `TooLong` drops in 40 probes, the true rate is below about 7.5% at 95% confidence (rule of three). That is also a reason to keep B.

## Option A, ready to apply

Not applied here. Apply it if the trigger fires or the owner chooses A.

1. `parse_reply`: after the existing byte, shape, `pct` and non-empty-`stage` checks, for `stage` (cap 80) and `watch` (cap 200): trim; refuse control characters on the whole trimmed field; if the field has more characters than the cap, keep `chars().take(cap)` and `trim_end()` the result. `stage` cannot end up empty this way, because its first character is not whitespace. Keep `Oversized`, `NotOneLine`, `Malformed`, `PctOutOfRange`, `EmptyStage` and `ControlChar` as they are.
2. Remove `EstimateError::TooLong` (it becomes unreachable) and rewrite the doc comment at `completion_probe.rs:112-118`.
3. Tests: move `stage over the limit`, `watch over the limit` and `multibyte stage over the limit` into `accepted_replies`, with the expected cut. Add: a cut that leaves trailing whitespace; a multibyte cut (81 `\u{1f600}` becomes 80); a control character past the cut (still `ControlChar`); a stage that is empty after trim (still `EmptyStage`).
4. `PROBE_TASK`: change "A longer stage or watch makes the whole reply unusable, so keep both short." to say a longer one is cut at the limit. The test at `probe.rs:190` checks the limit sentences; confirm it before editing.
5. ADR 0056: a dated `## Amendment (YYYY-MM-DD)` that rewrites D7 to "`stage` cut to 80 and `watch` to 200 characters; any other deviation drops the reply, never shown", and notes that acceptance test 7 still covers malformed replies. Update the `STATUS.md` 0056 row. Run `just check-adr-bookkeeping`. Do not change the ADR `Status:` line.
6. Verify with `just remote remote-plain-test omp-driver` (a pass needs a `Summary [..] N tests run: N passed` line) and the workspace clippy gate.

Open choice inside A: a plain cut, or a cut that ends in a visible ellipsis within the cap (the design reviewer's preference). The owner's description is a plain cut.

## Owner question

1. Hold DROP until the trigger fires (the panel's split and my recommendation), or choose TRUNCATE now?
2. Did the 111/160/184 run use the probe wording from before #952? The ledger implies it may not have. This note could not confirm either way.
3. If TRUNCATE: plain cut, or a cut with a visible ellipsis?

Smaller follow-up, outside this docs-only change: a counter for `TooLong` drops at `probe.rs:112`, so the trigger can be read from a number, not from debug logs.

## Spend

- No estimate was written before the reviewers were started. The brief asked for one; that step was skipped. This note's earlier draft had an estimate written after the fact. It is removed.
- Actual: 2.3259 USD for three reviewers, all on `anthropic/claude-sonnet-5-5`. Totals are in the panel table.
- Stop line: the brief said stop at 2.25 USD. I read running totals when I checked the jobs. At about three minutes the finished reviewer was at 0.73 USD and the other two were at 0.74 and 0.62 USD, about 2.09 USD with one still running. I did not cancel the running reviewer, which ended at 0.78 USD. The stop line was exceeded by 0.08 USD. The 2.50 USD cap was not exceeded.
- The synthesizer was not run. Any further spend would have broken the stop line, and the 2.50 USD cap left 0.17 USD.
- For the next EGM run: write the estimate first, cap requests per reviewer, have reviewers read line ranges rather than whole files, and check the running total before starting each reviewer.

## Limits of this review

- Three personas; no synthesizer; one stage; no second round.
- Reviewers were told to be read-only. That is a prompt constraint, not a sandbox. Instruction-file isolation was not verified. No reviewer reported a write.
- Two reviewers worked from a stale `probe.rs` (see Corrections).
- No live model run was made here. The drop rate with the post-#952 wording is still unmeasured.
