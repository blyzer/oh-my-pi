# 0082. A review session is a recorded object, kept apart from verification

Status: proposed (draft; three options compared, a recommendation is made, nothing is decided; not owner-reviewed)
Date: 2026-12-03
Area: runtime

Read against `origin/omp2` at `666dce2412`. Number 0082 is the next free number: on 2026-12-03 the highest `docs/adr/NNNN-*.md` across `origin/omp2` and every remote branch (399 refs under `refs/remotes/origin`) is 0081. It may be renumbered.

**Review status.** Draft by one agent, written after the owner accepted option C of [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md) (ADR 0079, O1): `ReviewIR` becomes a real type, in its own record. No machine review, no owner review, nothing measured, no code written. It proposes no slices: none is grounded in code yet (see Implementation gate).

## Context

**What the owner asked for.** The parked notes ([`docs/parked/2026-10-06-p14-p16-architecture-notes.md`](../parked/2026-10-06-p14-p16-architecture-notes.md); their own header says parked, not authoritative; recorded from the owner's design commentary on 2026-10-06) say review and verification are different things: "a test can pass and a human still say this API is badly designed, and a reviewer can approve an idea that then fails a property test" (lines 1188-1194, translated from Spanish). The chain becomes `ChangeIR` branching to `ReviewIR` and `VerificationIR`, both feeding `ApprovalDecision`; `revise` goes back to `ChangeIR`, `accept` goes on to publish or merge (lines 1196-1230, 1694-1713). `ReviewIR` holds human findings, agent findings, coverage and disposition (lines 1205-1211). The notes then ask for:
- a review session that is a real object, persisted, listable, reopenable, able to take new comments, remembering which files were reviewed, surviving the UI (lines 1234-1247), sketched as `ReviewSession { id, target, baseline, candidate, reviewers, findings, coverage, disposition }` (lines 1263-1272);
- findings with a lifecycle (`Open`, `Acknowledged`, `Fixed`, `RejectedWithReason`, `Waived`, `Obsolete`, `VerifiedResolved`; lines 1325-1333), so an agent does not treat every finding as an order;
- coverage as a first-class value, because "no findings" can mean "inspected everything and found nothing" or "inspected nothing"; the rule is never to infer approval from an empty findings list (lines 1470-1516);
- disposition kept apart from publication: a finding is not licence to post on a pull request (lines 1574-1601).

The requested ranges (1176-1236, 1694-1716) are the chain diagram, the review-versus-verification argument and the closing summary; the session sketch, lifecycle, coverage and disposition lines above are just after them in the same notes and were read too. The notes' later items R4 (semantic anchors), R10 (forge adapters), R11 (event notifications) and R12 (external review surface) (lines 1684, 1690-1692) are not part of this record.

**What ompv1 has.** `ReviewFinding { title, body, priority, confidence, file_path, line_start, line_end }` (`packages/coding-agent/src/task/task-details.ts:141-149` in `/Users/enverfrancisco/repositories/omp-v19.2.1`; a local checkout, not in this repository); `ReviewSummary { overall_correctness: "correct" | "incorrect", explanation, confidence }` (`:152-156`); `ReviewData { findings, summary? }` (`:159-162`). Priority is P0 to P3 (0 blocks release, 1 fix next cycle, 2 fix eventually, 3 nice to have) in the reviewer's output schema (`packages/coding-agent/src/prompts/agents/reviewer.md:35-38`). Nothing there records a disposition, coverage or whether a finding came from a human.

**What omp2 has.** Two separate things.
- The `pr-review` extension: `Finding { area, severity, path, line, rationale }` (`extensions/pr-review/src/omp_pr_review/findings.py:23-30`), severity `low | medium | high | critical` (`:10`), one line and no range, no confidence. `AreaResult { area, model, status, accepted, rejected }` (`device.py:57-65`) counts findings its schema check accepted or rejected (`device.py:259-281`); that is validation of the model's output, not a human disposition. `ReviewReport { base, head, findings, rejected_findings, areas, diff_bytes, diff_blob }` (`device.py:68-78`) is the tool's return payload; publishing goes through `review/publish` behind an approval ticket (`extensions/pr-review/README.md:3-6`). No code was found that stores the report as a session object or journal entry.
- A Rust port of the ompv1 shapes that the OQ-17 comparison and ADR 0053's context do not name: `crates/tools/src/review.rs` has `FindingPriority` P0 to P3 (`:25-34`), `FindingDetails` with the same seven fields as ompv1's `ReviewFinding` (`:59-74`), `ReviewVerdict` and `OverallCorrectness` (`:78-98`), `parse_finding_details`, `parse_review_verdict` and `verdict_summary` (`:116-164`); `pub mod review;` at `crates/tools/src/lib.rs:93`. The reviewer role prompt emits that shape (`crates/agent/prompts/roles/reviewer.md:9,112-123`). A search of the whole tree on `origin/omp2` (docs excluded) for these identifiers and for `omp_tools::review` finds no use outside `review.rs`. The shape exists and nothing consumes it.

**Where the journal stands.** The session journal's event names are a closed revision-1 set of 12 kinds with no review kind (`crates/journal/src/kind.rs:49`); `Vocabulary::with` widens only a dedicated journal, never the session journal (`:136-168`); the ADW run journal registers `adw.phase.settle` that way (`crates/journal/src/runlog.rs:25`). The `green-loop` extension's README records that typed entry kinds and `omp.state` were removed from the frozen extension API and that its state is now a rebuildable cache not restored by session rewind (`extensions/green-loop/README.md:17-20`). Whether the same holds for `pr-review` was not checked.

**The gap.** Disposition, coverage and finding source are recorded by neither side:

| Property | ompv1 | omp2 `review.rs` | omp2 `pr-review` |
| --- | --- | --- | --- |
| Priority | P0 to P3 | P0 to P3 | `low` to `critical` (a different scale) |
| Confidence | yes | yes | no |
| Line range | yes | yes | one line |
| Overall verdict | yes | yes | no |
| Source of the finding | no | no | the area name only |
| Lifecycle or disposition | no | no | no (`accepted`/`rejected` count schema checks) |
| Coverage (what was reviewed) | no | no | `diff_bytes` only |
| Persisted session object | no | no | no (return payload) |

Two caveats from the comparison stand: `device.py` was read only at the lines cited, and ompv1 was read for review types, not for everything else it may record.

## Options

### A. Extend the extension's types
Add source, lifecycle, coverage and disposition to `Finding` and `ReviewReport` in `extensions/pr-review`. Smallest change and stays in Python (ADR 0036). But it reaches one extension; the Rust side (`review.rs`, the judge in ADR 0053) cannot read it without a wire contract; and if `pr-review` is under the same frozen-API limit as `green-loop`, a session kept there is a cache that rewind loses.

### B. A Rust type in a crate
One owned type with `Serialize` and `Deserialize`, shared by the extension's payload, a tool, a child and the judge. This is the lesson of ADR 0079: `omp-kb`'s `Query<'a>` derives only `Serialize` and borrows from the index, so a child or a tool cannot deserialise it. Two places: grow `omp_tools::review` in place, or a leaf contract crate in the style of `omp-forge` and `omp-ci` (ADR 0049). `omp-driver` depends on `omp-tools` (`crates/driver/Cargo.toml:73`) and `omp-tools` does not depend on `omp-driver`, so either place is reachable from the judge; whether `crates/tools` is the right home for a session object was not decided by reading. B alone gives a shape, not persistence.

### C. A journal kind
Record the session as events (finding added, finding disposed, coverage marked) in a registered kind of a dedicated journal, as `adw.phase.settle` is, and fold them into the session object. Gives persistence, replay and an audit trail, and matches the notes' `EventLog` wording (lines 1274-1276). It cannot go into the session journal without changing its closed set (`kind.rs:139-141`), and a review of a pull request with no ADW run has no run journal to write to. C alone gives persistence, not a shared shape.

These are not exclusive: B names the shape, C stores it, and A becomes the producer that fills it.

## Decision (recommendation, not decided)

Recommend **B for the shape, C for storage when a run journal exists, A only as a producer**.
1. **A review session is a recorded object**, not text pasted into a prompt: id, target (the change under review), reviewers, findings, coverage and disposition. Fields beyond those named in the notes' sketch (lines 1263-1272) are not proposed.
2. **A finding keeps what ompv1 and `review.rs` already carry** (title, body, priority P0 to P3, confidence, path, line range) and adds a **source** (human or agent, and which reviewer) and a **lifecycle state**. The lifecycle values are the notes' list (lines 1325-1333), listed for the owner, not fixed here.
3. **Coverage is recorded apart from findings.** An empty findings list never means approved (notes, lines 1507-1516).
4. **Disposition is the session's outcome and is not verification.** A review never replaces a gate or the judge (ADR 0053 D1); it is evidence the approval step reads next to `VerificationIR`. Publishing a finding externally is a further step, behind approval, as `review/publish` is today (notes, lines 1574-1601).
5. **One owned, serde-both-ways type.** Merge the three existing shapes (`ReviewFinding`, `FindingDetails`, `Finding`) into it; the two severity scales are reconciled in it (owner question 3).

## Consequences

One review shape instead of three, readable by the extension, a tool, a child and the judge. Cost: a contract change to `crates/tools/src/review.rs` (no user today) and a payload change to `pr-review` (a Python extension). The session journal is not touched. A review outside an ADW run has no store until a place is chosen (owner question 2). Nothing in omp2 produces human findings today, so the source field would have one value in practice until an input surface exists (owner question 4).

## Alternatives considered

| Alternative | Why not |
| --- | --- |
| No type: keep the parked notes as vocabulary and the existing shapes as they are | The owner chose option C of the comparison: `ReviewIR` is a real type. Three shapes would stay with no disposition, coverage or source. |
| Fold review into `VerificationIR` (ADR 0053) | The notes' point: a review and a check disagree independently, and both feed approval. One type would hide that. |
| Fold review into `CodeQueryResult` (ADR 0079) | It describes code relations, not people's or agents' judgments of a change. |
| A new IR layer with its own name and crate beside the existing ones | The shapes exist already (`review.rs`); a fourth would repeat what ADR 0079 rules out. |

## Implementation gate

Nothing is authorized. This record needs the owner's answers below first, then an EGM implementation-readiness review before code, as ADR 0053's "Not yet specified" section records for 0053. No slices are proposed: the only grounded work that can be named is merging three shapes and choosing a home, and both depend on owner questions 1 to 3. Hand off to `omp-slice-plan` after acceptance.

## Status in omp

Status: Not started.
- No `ReviewSession`, disposition, coverage or finding-source type exists in `crates/` or `extensions/` on `origin/omp2` at `666dce2412` (searched for `ReviewSession`, `ReviewIR`, `ReviewCoverage`, `ReviewDisposition`; none found outside docs).
- Existing and unconsumed: `crates/tools/src/review.rs` (finding, priority and verdict types). Existing and producing findings: `extensions/pr-review`.
- Unverified: whether `pr-review` can persist typed state, and the rest of `device.py`.

## Owner questions

1. **Where does the type live?** Recommendation: a small leaf contract crate (as `omp-forge` and `omp-ci`), with the types in `crates/tools/src/review.rs` moved into it. Alternative: grow `omp_tools::review` in place.
2. **Where is a session stored?** Recommendation: journal kinds in the ADW run journal (option C) when there is a run, and the type alone (option B) elsewhere until a store is chosen; not the extension's cache.
3. **Which severity scale?** `pr-review` uses `low` to `critical`; ompv1 and `review.rs` use P0 to P3. Recommendation: P0 to P3, which the reviewer role prompt already emits, with `pr-review` mapping to it.
4. **Is a human finding source in scope now?** Nothing in omp2 produces one. Recommendation: the type carries a source from the start (human or agent plus reviewer), because adding it later changes recorded data; no human input surface is built here.
5. **Are lifecycle and disposition values those of the notes?** Recommendation: take the notes' lifecycle (lines 1325-1333) and the notes' separate publication states (`Local`, `Reviewed`, `ApprovedForPublication`, `Published`; lines 1592-1595) as the starting list, and have the owner strike any value.
6. **What is a coverage unit?** The notes use `total_units`, `reviewed_units`, `skipped_units` (lines 1501-1505). Recommendation: record the three counts and name the unit per session (file or hunk); fix one unit when the first producer reports coverage. `pr-review` records only `diff_bytes` today.
7. **Is R4, R10, R11 and R12 out of this record?** Recommendation: yes; they are separate records if wanted.

## References

ADR 0053 (independent verdicts; `VerificationIR` section, 2026-12-03); ADR 0079 (`CodeQueryResult` and OQ-17 O1); ADR 0049 (tiered integration); ADR 0036 (Python for extensions); ADR 0051 (ADW run journal); [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md); [`docs/parked/2026-10-06-p14-p16-architecture-notes.md`](../parked/2026-10-06-p14-p16-architecture-notes.md); `crates/tools/src/review.rs`; `extensions/pr-review/`; `crates/journal/src/kind.rs`.
