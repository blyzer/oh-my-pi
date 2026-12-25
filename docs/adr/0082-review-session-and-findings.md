# 0082. A review session is a recorded object, kept apart from verification

Status: accepted by the owner on 2026-12-16, with conditions. The owner's answers of 2026-12-12 (questions 1 to 6, B1 to B9) and 2026-12-14 (O1 to O10) are recorded below. Question 7 had no recorded answer and is provisionally answered here per the recommendation (see Amendment (2026-12-16)). S0 to S3 landed on `omp2` (S1 `2d8a6d3d14`, S2 `7f354911df`, S3 `ec76198fa8`). S4 to S9 are not authorized: each needs the owner's go-ahead, and S6 and S9 are blocked on O6 and O10. Earlier status: proposed, three options compared.
Date: 2026-12-03
Area: runtime

Read against `origin/omp2` at `98b29b390b`. Number 0082 was the next free number on 2026-12-03, when the highest `docs/adr/NNNN-*.md` across `origin/omp2` and every remote branch (399 refs under `refs/remotes/origin`) was 0081. At `98b29b390b` the highest is 0084 (`0083-python-sdk-generated-client.md`, `0084-provider-capabilities-beyond-the-wire.md`), so the next free number is 0085. It may be renumbered.

**Review status.** Draft by one agent, written after the owner accepted option C of [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md) (ADR 0079, O1): `ReviewIR` becomes a real type, in its own record. The owner answered the open questions on 2026-12-12 (see "Owner decisions 2026-12-12"). Nothing measured, no code written. It scopes slice S1 only; S2 to S9 are not started; the owner answered B1 to B9 on 2026-12-12 (see "Owner decisions B1 to B9").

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
- A Rust port of the ompv1 shapes that the OQ-17 comparison and ADR 0053's context do not name: `crates/review/src/lib.rs` has `FindingPriority` P0 to P3 (`:55`), `FindingDetails` with the same seven fields as ompv1's `ReviewFinding` (`:59-74`), `ReviewVerdict` and `OverallCorrectness` (`:78-98`), `parse_finding_details`, `parse_review_verdict` and `verdict_summary` (`:116-164`); `pub mod review;` at `crates/tools/src/lib.rs:93`. The reviewer role prompt emits that shape (`crates/agent/prompts/roles/reviewer.md:9,112-123`). A search of the whole tree on `origin/omp2` (docs excluded) for these identifiers and for `omp_tools::review` finds no use outside `review.rs`. The shape exists and nothing consumes it.

**Where the journal stands.** The session journal's event names are a closed revision-1 set of 12 kinds with no review kind (`crates/journal/src/kind.rs:49`); `Vocabulary::with` widens only a dedicated journal, never the session journal (`:136-168`); the ADW run journal registers `adw.phase.settle` that way (`crates/journal/src/runlog.rs:40-46`). The `green-loop` extension's README records that typed entry kinds and `omp.state` were removed from the frozen extension API and that its state is now a rebuildable cache not restored by session rewind (`extensions/green-loop/README.md:17-20`). Whether the same holds for `pr-review` was not checked.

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
One owned type with `Serialize` and `Deserialize`, shared by the extension's payload, a tool, a child and the judge. This is the lesson of ADR 0079: `omp-kb`'s `Query<'a>` derives only `Serialize` and borrows from the index, so a child or a tool cannot deserialise it. Two places: grow `omp_tools::review` in place, or a leaf contract crate in the style of `omp-forge` and `omp-ci` (ADR 0049). `omp-driver` depends on `omp-tools` (`crates/driver/Cargo.toml:72`) and `omp-tools` does not depend on `omp-driver`, so either place is reachable from the judge; whether `crates/tools` is the right home for a session object was not decided by reading. B alone gives a shape, not persistence.

### C. A journal kind
Record the session as events (finding added, finding disposed, coverage marked) in a registered kind of a dedicated journal, as `adw.phase.settle` is, and fold them into the session object. Gives persistence, replay and an audit trail, and matches the notes' `EventLog` wording (lines 1274-1276). It cannot go into the session journal without changing its closed set (`kind.rs:139-141`), and a review of a pull request with no ADW run has no run journal to write to. C alone gives persistence, not a shared shape.

These are not exclusive: B names the shape, C stores it, and A becomes the producer that fills it.

## Decision (recommendation; the owner answers of 2026-12-12 govern)

Recommend **B for the shape, C for storage when a run journal exists, A only as a producer**.
1. **A review session is a recorded object**, not text pasted into a prompt: id, target (the change under review), reviewers, findings, coverage and disposition. Fields beyond those named in the notes' sketch (lines 1263-1272) are not proposed.
2. **A finding keeps what ompv1 and `review.rs` already carry** (title, body, priority P0 to P3, confidence, path, line range) and adds a **source** (human or agent, and which reviewer) and a **lifecycle state**. The lifecycle values are the notes' list (lines 1325-1333); who sets each value is fixed by owner answer G6.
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

Nothing is authorized. This record needs the owner's answers below first, then an EGM implementation-readiness review before code, as ADR 0053's "Not yet specified" section records for 0053. Only slice S1 is scoped (see "Slice S1" below); it has no open owner decision. S2 to S9 are not started. The owner answered B1 to B9 on 2026-12-12; the follow-ups those answers name (S3 kind names and payloads, B6 entry points, B8 transition table) must be settled before each slice. Hand off to `omp-slice-plan` after acceptance.

Update 2026-12-12: the owner answered the questions (see "Owner decisions 2026-12-12"). The gate is satisfied for S0, which is this record, only. Before any implementation, an `egm-implementation-readiness` review must run on the amended ADR. S1 and later are not started and no slice is authorized.

Update 2026-12-14: an implementation-readiness review of this record for S3 to S9 ran with the `egm-implementation-readiness` agent against `origin/omp2` at `ca74191936`. An earlier review of S2 to S9 ran the same day against `b4e35a3004` and produced owner questions O1 to O10. The second review found the record not ready: no slice after S1 had a scope block, and the owner answers of 2026-12-14 were not in this record. This change drafts the scope blocks (see "Slices S3 to S9") and records the answers (see "Owner decisions 2026-12-14"). It authorizes nothing. Each slice still needs the owner's go-ahead, and S5 to S9 are blocked on the decisions each block lists.

## Provisional answers: Council ruling 2026-12-16 (EGM, under the 2026-12-14 owner delegation; not owner-reviewed)

Source: the council's conditional-decisions review of 2026-12-16, read against the docs only; the code was not re-checked. Nothing here is built.

- **Provisional answer (not owner-reviewed):** Q7, as the ADR recommends: R4, R10, R11 and R12 are out of this record. O6 is not ruled here.
- Next slice: S4 (fold, transition table, persistence). It needs a go-ahead and confirmation of the transition table (call 6).

## Status in omp

Status: S0 recorded (the owner's answers of 2026-12-12 are in this record). S1 landed as `2d8a6d3d14` (#992) on `origin/omp2` (branch commit `136895ba87`). S2 landed on 2026-12-14 in `7f354911df` (on `omp2` at `6b91b09186`); its open defaults O1 (disposition values `Undecided | Decided(accept|revise|publish)`) and O3 (`baseline` and `candidate` kept as fields checked against `target`) were accepted by the owner on 2026-12-14. S3 landed (below); S4 to S9 stay not started; B1 to B9 are answered (2026-12-12) and the follow-ups they name remain. The implementation gate is satisfied for S0 only. An implementation-readiness review (`egm-implementation-readiness`) must run on this amended ADR before any implementation; it has not run.
- No `ReviewSession`, disposition, coverage or finding-source type exists in `crates/` or `extensions/` on `origin/omp2` at `98b29b390b` (searched for `ReviewSession`, `ReviewIR`, `ReviewCoverage`, `ReviewDisposition`; none found outside docs).
- Existing and unconsumed: `crates/review/src/lib.rs` (`FindingPriority` :55, `FindingDetails` :89, `ReviewVerdict` :108; `crates/tools/src/review.rs` is a 9-line re-export). Existing and producing findings: `extensions/pr-review`.
- Unverified: whether `pr-review` can persist typed state, and the rest of `device.py`.
- 2026-12-14: S3 to S9 are drafted, not started and not authorized (see "Slices S3 to S9"). The readiness review for them has run: S3 and S4 can go to the owner for a go-ahead; S5 to S9 are blocked on the decisions their blocks list. The statement above that the review "has not run" is superseded by this line.

S3 landed on `omp2` on 2026-12-14 as `ec76198fa8` (from branch `feat/adr0082-s3-journal-kinds`). It adds the six `review.*@1` kinds to the run journal vocabulary and one `RunRecord::Review(ReviewEvent)` variant. `ReviewEvent` and its payloads live in `omp-review`; the kind names and encoding live in `omp-journal`. No producer or fold yet (S4 to S6). The owner answer G8 above names three kinds; tech-lead call 2 in the readiness review (six kinds at revision 1, approved with the S3 go-ahead on 2026-12-14) widens that to six, and S3 implements six. G8 is kept as answered. `RunRecord` no longer derives `Eq`, because the S2 `Finding` holds an `f64`. Clippy `large_enum_variant` is resolved by S3 decision 3(a): `Finding` holds `SourceRef` and `TargetRef` Arc handles (`crates/review/src/provenance.rs`, `git.rs`), serde transparent, so the wire form is unchanged. Measured on BuildBuddy at `6271a9f259`: `SourceRef` and `TargetRef` 8 B each (the `Recorded` forms too); `Finding` 216 B; `ReviewEvent` and `RunRecord` 288 B, with second-largest variants at 160 B and 232 B (gaps 128 and 56, under clippy's 200 B threshold). Before the change `ReviewEvent` was at least 440 B. `const` `size_of` guards pin these sizes. `just remote clippy` (`892b452b-1898-43d4-aaf4-f082e5d9f94a`) reports no `large_enum_variant` on the changed lines. No `Box` and no `allow` were used. Eq deviation (decision 3(c)): `Finding`, `ReviewEvent` and `RunRecord` keep `PartialEq` only and do not derive `Eq`, because `FindingDetails.confidence` is an `f64`.

## Owner questions

Each answer is marked "Answered 2026-12-12 (owner)". Recommendations are kept for reference; the answer governs.

1. **Where does the type live?** Recommendation: a small leaf contract crate (as `omp-forge` and `omp-ci`), with the types in `crates/tools/src/review.rs` moved into it. Alternative: grow `omp_tools::review` in place.
   **Answered 2026-12-12 (owner) (G1):** a new pure leaf crate `omp-review` (no I/O, no vendor names) holds the finding, session and coverage types and is the shared contract. The existing types move into it, with no duplicate representation. Reviewer logic stays where it is.

2. **Where is a session stored?** Recommendation: journal kinds in the ADW run journal (option C) when there is a run, and the type alone (option B) elsewhere until a store is chosen; not the extension's cache.
   **Answered 2026-12-12 (owner) (G8):** ADW journal kinds `review.session.opened`, `review.finding.recorded` and `review.session.closed`, revision 1, registered in `runlog::vocabulary()`.

3. **Which severity scale?** `pr-review` uses `low` to `critical`; ompv1 and `review.rs` use P0 to P3. Recommendation: P0 to P3, with `pr-review` mapping to it.
   **Answered 2026-12-12 (owner) (G4):** P0 = critical, P1 = high, P2 = medium, P3 = low. The mapping is held in the `pr-review` adapter, not in the type.

4. **Is a human finding source in scope now?** Recommendation: the type carries a source from the start, because adding it later changes recorded data; no human input surface is built here.
   **Answered 2026-12-12 (owner) (G9):** the source is an enum, `Human { handle }` or `Agent { reviewer, model }`. Only the necessary fields; no human input surface is built here.

5. **Are lifecycle and disposition values those of the notes?** Recommendation: take the notes' lifecycle (lines 1325-1333) and publication states (lines 1592-1595) as the starting list.
   **Answered 2026-12-12 (owner) (G6):** the reviewer sets `Open`. A human or the approval step sets `Fixed`, `RejectedWithReason` (a reason is required) or `Waived`. `Obsolete` is set by the revalidation of a carried finding whose path is gone or whose file left the review diff (S4 R6, R7); a head change writes nothing (R1). `VerifiedResolved` needs a re-review that finds the finding gone. Disposition is per session and publication stays per finding (G5); neither is a permission decision.

6. **What is a coverage unit?** Recommendation: record the counts and name the unit per session; fix one unit when the first producer reports coverage.
   **Answered 2026-12-12 (owner) (G7):** the unit is the file. Reviewed means a verdict was returned for it. Skipped means it was cut off by the 24,000-byte diff preview.

7. **Is R4, R10, R11 and R12 out of this record?** Recommendation: yes; they are separate records if wanted.
   **Open:** not answered on 2026-12-12; the recommendation stands as a recommendation.

Further answers (not numbered questions above):

- **Answered 2026-12-12 (owner) (G2 finding fields):** the ADR's fields stay, plus `id`, `target` and `category` from the notes. The finding has no separate `reviewer` field: the reviewer identity lives only in the source (G9). The notes' `content` merges into `body`.
- **Answered 2026-12-12 (owner) (G3 target):** `baseline` and `candidate` revisions are added. `target` is an enum of git ref ranges; the notes' `ChangeRef` does not exist in omp2.
- **Answered 2026-12-12 (owner) (G10 review approval):** a new review-approval type (accept, revise, publish) separate from the permission `ApprovalDecision`.
- **Answered 2026-12-12 (owner) (G11 device schema):** the `pr-review` device moves to `review@2`; `review@1` stays readable for old journals.


## Owner decisions 2026-12-12

Answered by the owner on 2026-12-12. Where an answer above and this section disagree, this section governs.

- **G1. Shared contract crate.** A new pure leaf crate `omp-review` (no I/O, no vendor names) is the shared contract. It holds the finding, session and coverage types. The existing types in `crates/tools/src/review.rs` move into it; no duplicate representation of finding, session or coverage exists. Reviewer logic stays where it is.
- **G2. Finding fields.** The ADR's fields stay (title, body, priority, confidence, path, line range), plus `id`, `target` and `category` from the notes. The finding has no separate `reviewer` field: the reviewer identity lives only in the source (G9). The notes' `content` merges into `body`.
- **G3. Target.** `baseline` and `candidate` revisions are added. `target` is an enum of git ref ranges. The notes' `ChangeRef` does not exist in omp2.
- **G4. Priority.** P0 = critical, P1 = high, P2 = medium, P3 = low. The mapping is held in the `pr-review` adapter, not in the type.
- **Answered 2026-12-12 (owner) (G5 disposition and publication):** Disposition is per session. Publication stays per finding.
- **G6. Lifecycle.** The reviewer sets `Open`. A human or the approval step sets `Fixed`, `RejectedWithReason` (a reason is required) or `Waived`. `Obsolete` is set by the revalidation of a carried finding whose path is gone or whose file left the review diff (S4 R6, R7); a head change writes nothing (R1). `VerifiedResolved` needs a re-review that finds the finding gone.
- **G7. Coverage.** The unit is the file. Reviewed means a verdict was returned for the file. Skipped means the file was cut off by the 24,000-byte diff preview. (Refined by B3 below, which governs.)
- **G8. Journal.** ADW journal kinds `review.session.opened`, `review.finding.recorded` and `review.session.closed`, revision 1, registered in `runlog::vocabulary()` (`crates/journal/src/runlog.rs` lines 40-46, where the current run kinds are registered).
- **G9. Provenance.** The source is an enum: `Human { handle }` or `Agent { reviewer, model }`. Only the necessary fields (refined by B9 below, which governs). The reviewer identity is carried only here, by `Agent { reviewer, model }`; the finding has no separate `reviewer` field (resolved by the owner 2026-12-12; see G2).
- **G10. Review approval and authorization.** A new review-approval type (accept, revise, publish) is separate from the permission `ApprovalDecision`. Publication authorization is also separate: `accept` does NOT authorize publishing, merging, or bypassing verification. Only `publish` authorizes publication. A review never replaces a gate or the judge (ADR 0053 D1).
- **G11. Device schema.** The `pr-review` device moves to `review@2` with the new schema. `review@1` stays readable and replayable for old journals. Historical data that a `review@1` record does not hold (source, target, category, coverage, disposition) stays explicitly unknown on read. It is never defaulted to a value such as `Open`, an empty coverage, or an agent source.

### Planned tests (S3 and later; none written; S1 and S2 tests exist, 48 `#[test]` functions in `crates/review/src`)

- **Compatibility.** A recorded `review@1` journal replays under the new code and yields the same findings, with the fields it lacks reported as unknown.
- **Persistence.** A session, its findings and its coverage written as the three journal kinds read back equal after a restart and under replay.
- **Separation of authorizations.** An `accept` does not authorize `publish`, merging, or skipping verification; only a `publish` approval does. The review-approval type does not convert to or from the permission `ApprovalDecision`.


### Slice S1: move the shared review types into `omp-review` (landed as `2d8a6d3d14`, #992; branch commit `136895ba87`)

Move the Rust review types into a new pure leaf crate `crates/review` (`omp-review`), per owner answer G1. No I/O and no vendor names in the crate. Behaviour does not change.

- **Moved (one owned serde definition each, no second copy):** `FindingPriority`, `FindingDetails`, `ReviewVerdict`, `OverallCorrectness`, and their functions `normalize_finding_priority`, `parse_finding_details`, `parse_review_verdict` and `verdict_summary`, with the private helpers they use. This is the whole of `crates/tools/src/review.rs` (181 lines at `98b29b390b`).
- **Files:**
  - `crates/review/Cargo.toml` (new): workspace package fields and lints as in `crates/forge/Cargo.toml`; dependencies `omp-core`, `serde`, `serde_json`, `strum` only, as first written. As landed, the crate also depends on `thiserror`, added by S2 (`7f354911df`) for its error types; the rest of the S1 scope is unchanged.
  - `crates/review/src/lib.rs` (new): the moved code.
  - `crates/tools/src/review.rs`: the definitions are removed and replaced by a re-export from `omp-review`, so the public path `omp_tools::review` keeps compiling.
  - `crates/tools/Cargo.toml`: add the `omp-review` dependency. The root `Cargo.toml` already includes `crates/*` as members; add the `omp-review` entry to `[workspace.dependencies]` next to `omp-forge`.
- **Acceptance:**
  - a serde round-trip test for each moved type that serializes (`FindingPriority`, `FindingDetails`, `ReviewVerdict`, `OverallCorrectness`);
  - no behaviour change: the moved code is byte-for-byte the same apart from the module path, and no logic is edited;
  - every call site of the old types still compiles. At `98b29b390b` a grep for the old type and function names under `crates` and `extensions` finds no use outside `crates/tools/src/review.rs`; the check is repeated after the move, and any hit must resolve through the re-export;
  - `grep -rn "enum FindingPriority" crates` returns one hit, in `crates/review`.
- **Scope notes.**
  - The three shapes this record names are not three Rust types. In Rust there is one finding type, `FindingDetails`, whose seven fields match ompv1's `ReviewFinding`. `ReviewFinding` is TypeScript in a local ompv1 checkout, not in this repository. `Finding` is Python in `extensions/pr-review` and stays there until the review@2 slice (S5). S1 therefore leaves one Rust definition and does not touch the Python type.
  - The G2 fields (`id`, `target`, `category`) and the source, session and coverage types are not added in S1. They are S2.
- **Gate:** an `egm-implementation-readiness` review of this record, then the owner's go-ahead. S1 has no open owner decision.

### Owner decisions B1 to B9 (2026-12-12)

The implementation-readiness review found nine gaps. Answered 2026-12-12 (owner) on each; none is open. Where an answer here refines G3, G6, G7, G8 or G9, the answer here governs; no other decision changes.

- **B1. Journal events.** Answered 2026-12-12 (owner): explicit events for disposition, finding lifecycle changes and coverage, on the existing dedicated run journal infrastructure (the same place as the G8 kinds, `runlog::vocabulary()`). The closed session-journal vocabulary is not widened. Events carry stable session and finding identifiers and revision bindings. Exact kind names and payload fields are fixed in S3. Tests: deterministic replay, rejection of invalid transitions, handling of duplicate events.
- **B2. Store.** Answered 2026-12-12 (owner): ADW runs only for now. Outside an ADW run the review reports explicitly that durable review-session storage is unavailable; it never substitutes an extension cache and never claims persistence. Standalone durable storage is tracked as a follow-up requirement on the existing journal infrastructure. S9 is that follow-up and is not started.
- **B3. Coverage.** Answered 2026-12-12 (owner): per file. Inclusion in the 24,000-byte preview does NOT prove review. A file is `Reviewed` only after its complete diff was supplied and its review completed successfully. Truncated, omitted, failed or cancelled work stays explicitly incomplete, with a reason. Coverage is recorded against the exact baseline and candidate SHAs. This refines G7.
- **B4. Target.** Answered 2026-12-12 (owner): `RefRange { base, head }` with resolved immutable SHAs. Other variants are deferred.
- **B5. Compatibility fixture.** Answered 2026-12-12 (owner): use an existing recorded `review@1` fixture and preserve its provenance. Fields the historical record lacks become an explicit `Unknown`. Synthetic edge-case fixtures are allowed only if clearly labelled synthetic and never presented as recordings.
- **B6. Authorization.** Answered 2026-12-12 (owner): identify the actual authorization entry points and the wire contract before implementation. Tests: review acceptance alone cannot publish; publication approval cannot bypass verification; a stale approval cannot authorize a different revision.
- **B7. Session operations.** Answered 2026-12-12 (owner): listing, reopening and commenting are deferred to a follow-up slice. Durable session identity, replay and extensibility are preserved now. These operations are pending requirements of the intended architecture, not removed.
- **B8. Lifecycle transitions.** Answered 2026-12-12 (owner): the legal transitions are defined and tested before implementation. Applicability is derived per finding at each head (S4 R4, R5), and a head change alone invalidates nothing; historical findings are preserved and need explicit revalidation before being carried forward. `Obsolete` never means resolved or verified. This refines G6.
- **B9. Agent source.** Answered 2026-12-12 (owner): the `Agent` source holds the review area name (the `pr-review` `config.area`) as a separate field, plus a stable reviewer or agent identity, the subagent invocation identity and model metadata where available. An area name alone does not identify who produced a finding. This refines G9; the finding still has no `reviewer` field.

Added planned tests (none written): the B1 replay, invalid-transition and duplicate-event tests; the three B6 authorization tests; and a B8 table test of every legal and illegal lifecycle transition (now the 7 by 6 matrix of S4 R7; see the S4 acceptance).

S2 (types) landed in `7f354911df`. Slices S3 to S9 (journal kinds; fold and persistence; compatibility; coverage producer; review-approval type; lifecycle operations; non-ADW store) stay not started. Their open items are now the follow-ups the answers name: the S3 kind names and payload fields (B1), the B6 entry points and wire contract, the B8 transition table, and standalone storage (B2, S9). S1 landed as `2d8a6d3d14` (#992) on `origin/omp2` (branch commit `136895ba87`; `omp-review` added; `omp_tools::review` re-exports the moved items).

## Owner decisions 2026-12-14 (O1 to O10)

The 2026-12-14 readiness review of S2 to S9 asked ten questions, O1 to O10. The owner's answers are recorded in `docs/adr/STATUS.md` (row 0082) and were not in this record. The question text is not in the repository, so the second column restates each question in one line from that review. Where the last column is my reading of a short answer, it says so, and the owner confirms it before the slice that uses it is authorized.

| # | Question (restated) | Recorded answer | Reading used by the slices below |
| --- | --- | --- | --- |
| O1 | Values of the per-session disposition | S2 default accepted | `ReviewDisposition::{Undecided, Decided(ReviewDecision)}` as built in S2 |
| O2 | Is `Acknowledged` a lifecycle state? | "no" | Not a state; the six states of `FindingState` stand (reading) |
| O3 | `baseline` and `candidate` against `target` | S2 default accepted | Kept as fields and checked against `target` (`ReviewSession::bindings_agree`) |
| O4 | Who writes review records into the run journal | "ADW driver writes" | The ADW code in `omp-driver` is the only writer; a device or tool never appends. What turns a reviewer result into events is open (S6) |
| O5 | The `review@1` fixture | "commit a recorded review@1 fixture" | A real recording is committed with its provenance. None exists in the repository (S5) |
| O6 | Coverage when several areas review one file | no answer recorded | Open; S6 is blocked on it |
| O7 | `publish` against the existing Core ticket, and who decides | "publish via Core ticket with owner" | `publish` is the recorded answer to the existing human Core ticket (`require_human`), decided by the owner (reading) |
| O8 | What links one session to the next after a head change | "target range plus finding fingerprint" | Sessions link by `RefRange` (same base, different head) and findings by fingerprint; no stored link (reading) |
| O9 | How a re-review matches a finding | "file/category/anchor" | `FindingFingerprint { file_path, category, anchor }` as built in S2 |
| O10 | The store outside an ADW run (S9) | "journal only" | A journal, not an extension cache. Which journal, owner and lifetime are open (S9) |

Owner question 7 above (are R4 and R10 to R12 out of this record) is still marked open. No slice below needs R4, R10 or R11. R12, an external review surface, matters to S8, which has no input surface for human transitions without it; S8 says so.

## Slices S3 to S9: baseline and calls taken in this draft

Drafted 2026-12-14 from the readiness review at `ca74191936`. **Nothing here is authorized.** Each slice is one PR, needs the owner's go-ahead and carries the conditions it lists. A blocked slice cannot start until the decisions it names are answered. Line references in S5 to S9 were read by the readiness review at `ca74191936`; re-read them in the slice's own PR.

**What S2 built (the baseline for S3 and later).** `crates/review` holds `Finding` (wraps `FindingDetails`; `id`, `target`, `category`, `source`, `state`, `publication` and `anchor`, with `target`, `category`, `source`, `state` and `publication` each a `Recorded<T>`), `FindingState` with `set_by`, `FindingPublication` (`Local`, `Reviewed`, `ApprovedForPublication`, `Published`), `ReviewSession` (`open`, `bindings_agree`), `ReviewDecision` (`Accept`, `Revise`, `Publish`), `ReviewDisposition`, `ReviewCoverage` with `FileCoverage` and `IncompleteReason`, `ReviewSource`, `ReviewTarget::RefRange`, `Revision` and `Recorded<T>` (`Known` or `Unknown`, no default). It has no journal kind, fold, device change or I/O. There is one finding type and one session type; S3 and later reuse them.

**Calls taken in this draft** (tech-lead calls; the owner may overrule any):

1. **Placement.** The event type, the fold and the legal-transition table are pure and live in `omp-review`, which keeps G1 (no I/O). The kind names, the `RunRecord` arm, the payload encoding and the vocabulary registration live in `crates/journal/src/runlog.rs`. `omp-journal` gains a dependency on `omp-review`; there is no cycle, because `omp-review` depends on `omp-core`, serde and strum only. The glue between `RunRecord` and the events lives in `omp-driver` (`adw`), the way the pure engine in `crates/adw/src/replay.rs` pairs with the glue in `crates/driver/src/adw/mod.rs`.
2. **Kinds.** Six, all revision 1: `review.session.opened`, `review.finding.recorded`, `review.finding.transitioned`, `review.coverage.recorded`, `review.disposition.decided`, `review.session.closed`. G8 names three; B1 adds disposition, lifecycle and coverage events.
3. **One variant.** `RunRecord` gains one variant, `Review(ReviewEvent)`, so each exhaustive match grows by one arm, not six.
4. **Older builds refuse.** A build without the review kinds refuses a run journal that holds them (`NewerRevision`, fail-closed, `crates/journal/src/lib.rs:315-325`). That cost is accepted: records are not skipped.
5. **Default-deny lifecycle.** Only the transitions the table lists are legal. Widening it is a table edit plus a test.
6. **The table moves ahead of S8.** B1 requires replay to reject invalid transitions, which is S4, and B8 requires the table before implementation. S4 therefore owns the table and its exhaustive test. S8 owns the operations that cause transitions. This deviates from the wording of B8 (the table belongs to the lifecycle slice) only in where the table lands; the owner confirms.

### Slice S3: review kinds in the ADW run journal (drafted; not authorized)

Register the review kinds in the ADW run journal and let `RunRecord` carry them. There is no producer and no fold: nothing writes these records until S6, so S3 is inert in a running system. Depends on S2. Complexity: medium.

- **Crates:** `omp-review`, `omp-journal`, `omp-driver`, `omp-envd`.
- **Files:**
  - `crates/review/src/event.rs` (new): `ReviewEvent`, one variant per kind, each with its payload struct (below), and `SessionOutcome` (`Completed` or `Abandoned { reason }`). Serde both ways; pure.
  - `crates/journal/src/runlog.rs`: six kind constants; `vocabulary()` registers them at revision 1; `RunRecord::Review(ReviewEvent)`; `encode` and `decode` map it to and from the kind name. `RunRecord::is_terminal` is unchanged.
  - `crates/journal/Cargo.toml`: add `omp-review.workspace = true`. The root `[workspace.dependencies]` entry exists.
  - `crates/driver/src/adw/mod.rs`: the replay-event match at `:289-312` is exhaustive, so it gains a `Review(_)` arm that takes no part in phase replay. The two test-only label maps at `:960-965` and `:1509-1514` are exhaustive too and each gains a `review` arm; the first draft omitted them, and the second readiness pass found them. `crates/driver/src/adw/resume.rs` (`:155-237`) matches with wildcard arms, so it compiles unchanged; a test pins that a review record appended by a resume is not a settle.
  - `crates/envd/src/tool_url/adw.rs` (`:397-408`): the exhaustive phase fold gains a `Review(_)` arm that takes no part, as in `mod.rs`. The run status text (`outcome` and `result_line`, `:336-361`) ends in a wildcard arm that reads `in progress`. That is right for a review record as the last record, since a run with no halt or done record is in progress; a test pins it.
- **Payloads (revision 1).** Every payload carries `session: ReviewSessionId`. Every payload after `opened` also carries `binding { baseline: Revision, candidate: Revision }`, which S4 checks against the opened target.
  - `opened`: `run`, `phase`, `attempt` (the ADW attempt that produced the session), `target: ReviewTarget`, `reviewers: Vec<ReviewSource>`.
  - `finding.recorded`: `finding: Finding`, the S2 type whole, in state `Open`.
  - `finding.transitioned`: `finding: FindingId`, `from: FindingState`, `to: FindingState`.
  - `coverage.recorded`: `file: FileCoverage`.
  - `disposition.decided`: `decision: ReviewDecision`.
  - `closed`: `outcome: SessionOutcome`.
  A re-dispatched attempt opens a new session. A session whose attempt never settled is left unclosed and folds as orphaned (S4).
- **Acceptance** (named tests; run with `just test-pkg omp-review`, `omp-journal`, `omp-driver` and `omp-envd`):
  - `review_event_round_trips_through_json_for_every_kind` (`crates/review`).
  - `finding_recorded_carries_the_s2_finding_unchanged` (`crates/review`); `grep -rn "struct Finding " crates/review crates/tools crates/journal crates/driver/src/adw` still returns one hit, in `crates/review` (decision 3(b): the scope excludes `crates/envd/src/security_scan/model.rs`, which has an unrelated `struct Finding`).
  - `review_records_round_trip_in_order_and_chain_through_by` (`crates/journal/tests/runlog.rs`).
  - `a_finished_run_refuses_review_records`: an append after `adw.run.done` fails with `RunLogError::Finished`.
  - `a_run_log_with_review_records_still_resumes`: `RunLog::open` returns the review records and the next append chains from the last.
  - `a_vocabulary_without_the_review_kinds_refuses_a_journal_that_holds_them` (`crates/journal/tests/vocabulary.rs`): call 4.
  - `a_review_kind_at_an_unknown_revision_is_refused`.
  - `the_session_journal_vocabulary_is_unchanged`: the closed set stays 12 kinds (`crates/journal/src/kind.rs`), and a session reader still refuses a run journal.
  - `review_records_do_not_disturb_phase_replay` (`crates/driver`): review records between a dispatch and its settle leave the replay events identical.
  - `the_adw_resolver_lists_review_records` (`crates/envd`).
  - The existing `records_round_trip_in_order_and_chain_through_by`, `a_finished_run_accepts_no_more_records`, `a_halted_run_can_be_resumed` and `a_version_1_run_log_still_reads_and_resumes` pass unchanged.
- **Invariants that do not change:** the 12 session-journal kinds; the six `adw.*` kinds and their payloads; the `RunStart` digest refusal; the linear `by` chain; a finished run accepts nothing.
- **Non-goals:** no producer, no fold or validation of events (S4), no device or Python change (S5), no approval (S7), no change to the session journal.
- **Risks:** an exhaustive match elsewhere breaks the build (grep `RunRecord::` across `crates` before the PR); a crate-layering lint may need the new journal-to-review edge (`just lint`); payload fields are frozen at revision 1, and changing one means revision 2.
- **Gate:** the owner's go-ahead, with calls 1 to 4 confirmed.

### Slice S4: fold, transition table and persistence (rule: provisional answer of 2026-12-25, not owner-reviewed, see "Provisional answers"; readiness review pending; go-ahead 2026-12-24)

Turn the events into sessions and back. The fold is pure and lives in `omp-review`; the write and read sides live in `omp-driver`. Depends on S3. Complexity: medium to large.

- **Crates:** `omp-review`, `omp-driver`.
- **Files:**
  - `crates/review/src/fold.rs` (new): `fold(events) -> Result<ReviewFold, FoldError>`; `ReviewFold { sessions: Vec<FoldedSession> }`; `FoldedSession { session: ReviewSession, outcome: Option<SessionOutcome>, duplicates: u32 }`.
  - `crates/review/src/transition.rs` (new): `can_become(from: Option<&FindingState>, to: &FindingState, record: &FindingRecord, ctx: &GuardContext) -> Result<StateSetter, TransitionError>` (S4 R7) and the table below.
  - `crates/review/src/scope.rs` (new): `FindingScope`, `ChangeSet`, `FileChange`, `touch`, `applicability` (S4 R2 to R5).
  - `crates/driver/src/adw/review.rs` (new): `record(&mut RunLog, ReviewEvent)`, which folds the log's review records plus the new event and appends only if the fold accepts, and `sessions(&[RunRecord])`, the read side.
- **Fold rules:**
  - Deterministic: the same events give byte-equal sessions after serde. No clock and no randomness.
  - Order: `opened` comes first for a session and `closed` last. An event for an unknown session, or after `closed`, is an error.
  - Binding: an event whose `binding` differs from the opened target's endpoints is refused (`BindingMismatch`).
  - Duplicate: an event identical to one already folded for the same key is ignored and counted. The key is the session for `opened` and `closed`, the finding id for `finding.recorded`, (finding id, `from`, `to`) for `finding.transitioned`, (session, file path) for `coverage.recorded`, and the whole payload for `disposition.decided`. The same key with a different payload is a `Conflict`, never a silent overwrite.
  - Compare-and-set: a `finding.transitioned` whose `from` is not the folded state is refused (`StaleFrom`). A pair the table forbids is `IllegalTransition`.
  - Fresh versus carried (S4 R6): a carried record copies its predecessor F with a new id, state `Open` and the original `target`. S4 specifies the fold rule: `finding.recorded` is accepted when its target equals the session's target (fresh), or is known, has the session's base and a different head and P holds (carried); anything else is `TargetMismatch`. An unknown target is accepted only as fresh. A base change (rebase, or the target branch merged in) starts a new lineage and carries nothing.
  - Disposition: the latest `disposition.decided` in journal order is the session's disposition, and none means `Undecided`. A decision is not a permission and never changes a finding's state.
  - Empty means nothing: a session with no `coverage.recorded` has incomplete coverage (`ReviewCoverage::is_complete` is false), and no findings never reads as approved.
- **Legal-transition table (S4 R7).** Default-deny. S4 specifies a fold that refuses duplicates (ignored and counted), conflicting duplicates and events after close before the table is consulted. `can_become(from: Option<&FindingState>, to: &FindingState, record: &FindingRecord, ctx: &GuardContext) -> Result<StateSetter, TransitionError>`: `record` is the record under test, including a record not yet in `ctx.findings`; `None` is the new-record row. `GuardContext` holds the session's base, baseline and candidate, the earlier sessions of the fold input, and this session's coverage and findings. `base` is `RefRange.base`; `baseline` is `binding.baseline`; for C they are equal for a session of the same lineage. C needs a known baseline because a path-gone `Obsolete` is a claim about the lineage, and the session's base cannot otherwise be tied to it.

  Guards:

  - **P (predecessor).** An earlier session in the same fold input, with the same base, holds a record equal in details, category, source, anchor and target. S9 must say how a successor reads its predecessors (S9 acceptance item).
  - **C (carried).** The record is carried under the R6 fold rule (a recorded target that is not `Unknown`, the session's base, a head that is not the candidate), P holds, and the session's baseline is recorded and not `Unknown`.
  - **V (verified).** C; a `Reviewed` `coverage.recorded` for `details.file_path` earlier in the same session; and no other finding in the session with the same file and category is `Open`, `Fixed`, `RejectedWithReason` or `Waived`. The anchor does not matter.
  - **R (reason).** `reason` is present and not blank.

| From \ To | Open | Fixed | Rejected | Waived | Obsolete | Verified |
| --- | --- | --- | --- | --- | --- | --- |
| (new) | Reviewer (fresh); Revalidation (carried, P) | - | - | - | - | - |
| Open | - | HumanOrApproval | HumanOrApproval, R | HumanOrApproval | Revalidation, C | ReReview, V |
| each other state | - | - | - | - | - | - |

  `-` is illegal: 6 legal cells of 42; every state but `Open` is terminal; a head change has no row. S4 renames `StateSetter::HeadChange` to `Revalidation` (not recorded data). `FindingState::set_by` is no longer a total function of the target state: the transition into `Open` has two setters.

  **Limits.** S4 specifies a fold whose only input is the journal. It takes no change set, recorded or not, because replay must be deterministic (`fold_is_deterministic_under_replay`). So it cannot check that a carried finding was touched or that its path is gone; S8 enforces that, with a named S8 test. A recorded change set would be a new payload, contradicting "no payload change" in R10. The order of R6 cases 2 and 3 is likewise S8's, since the table permits both exits on one carried record. The N3 point sits in P (a predecessor must be in the same fold input). Not blocking: an F whose revision is recorded but no longer resolves is revalidated by case 1 only; case 4 would give it a human exit.
- **Acceptance** (named tests):
  - `transition_table_is_exhaustive_over_every_state_pair`: one declared 7 by 6 matrix (the new-record row and the six states, by the six target states: 42 cells, guards included; S4 R7), checked against `can_become` (`RejectedWithReason` compared by kind). Adding a state fails it until the matrix is updated. Also `a_finding_is_recorded_only_in_state_open`; `a_rejection_reason_never_changes`; `a_whitespace_only_rejection_reason_is_refused`.
  - `fold_is_deterministic_under_replay`; `a_duplicate_event_is_ignored_and_counted`; `a_conflicting_duplicate_is_refused`.
  - `a_transition_with_a_stale_from_is_refused`; `an_illegal_transition_is_refused`.
  - `an_event_bound_to_another_revision_is_refused`; `an_event_after_close_is_refused`.
  - `a_session_with_no_coverage_is_not_complete_and_not_approved`.
  - `a_session_whose_run_halted_before_close_folds_as_orphaned` (`crates/driver`).
  - Persistence (`crates/driver`): `a_session_written_as_review_records_reads_back_equal_after_reopen`; `fold_after_resume_equals_fold_before_restart`; `an_invalid_event_never_reaches_the_journal` (the log's last entry id is unchanged after a refused `record`).
  - Fold and guards: `a_carried_record_without_a_predecessor_session_is_refused`; `obsolete_is_refused_when_the_session_baseline_is_unknown`; `obsolete_is_refused_for_a_finding_raised_at_this_head`; `verified_resolved_is_refused_for_a_finding_raised_at_this_head`; `verified_resolved_needs_reviewed_coverage_of_the_file_in_the_same_session`; `verified_resolved_is_refused_while_a_live_finding_shares_file_and_category_whatever_the_anchor`; `a_rejection_without_a_reason_is_refused`; `a_carried_finding_with_another_base_is_refused`; `a_finding_with_an_unknown_target_cannot_be_carried`; `a_decision_on_a_carried_copy_while_the_session_is_open_is_accepted`. A decision after close is covered by the S4 fold test `an_event_after_close_is_refused`.
  - Scope: `a_record_has_one_scope_revision_the_candidate_of_its_session`; `scope_of_a_fresh_record_is_its_lines_at_its_session_candidate`; `a_finding_without_a_valid_line_range_has_whole_file_scope`; `a_carried_record_has_whole_file_scope`; `an_ecosystem_not_on_the_manifest_list_has_no_dependency_scope`.
  - Touch: `a_change_in_another_file_leaves_the_scope_untouched`; `a_hunk_inside_the_line_range_touches_the_scope`; `a_hunk_outside_the_line_range_leaves_the_scope_untouched`; `an_insertion_after_the_last_line_touches_the_scope`; `a_deletion_starting_on_the_next_line_leaves_the_scope_untouched`; `a_change_elsewhere_in_the_file_touches_a_whole_file_scope`; `a_modified_entry_with_no_hunk_is_incomplete`; `a_deleted_path_touches_every_state_including_verified`; `a_path_absent_at_from_and_absent_at_to_is_path_gone`; `a_path_absent_at_from_with_an_added_entry_touches_content`; `an_added_entry_for_a_path_present_at_from_is_incomplete`; `a_file_to_symlink_change_is_a_type_change_not_path_gone`; `a_type_binary_or_mode_only_change_touches_content`; `a_mode_change_with_hunks_touches_content`; `the_nearest_manifest_touches`; `a_directory_with_several_manifests_touches_on_any_of_them`; `a_nearer_added_manifest_touches`; `a_farther_added_manifest_does_not_touch`; `an_added_manifest_above_a_file_with_no_manifest_touches`; `a_farther_manifest_does_not_touch`; `a_lockfile_never_touches`; `an_incomplete_change_set_touches_every_scope`; `a_missing_change_set_for_a_known_scope_is_incomplete`; `a_presence_map_without_the_scope_file_is_incomplete`; `a_change_set_from_another_revision_is_refused`; `a_change_set_to_another_head_is_refused`; `a_change_set_wrong_at_both_ends_is_a_revision_mismatch`; `a_failed_manifest_listing_is_an_incomplete_change_set`; `a_scope_error_never_reads_as_untouched`; `an_empty_change_set_leaves_every_scope_untouched`; `an_obsolete_record_is_exempt`; `every_touch_reason_that_fires_is_kept_in_rule_order`; `an_unknown_target_is_touched_whatever_change_set_is_supplied`; `an_unknown_revision_is_touched_whatever_change_set_is_supplied`.
  - Reads: `an_untouched_finding_keeps_its_state_reason_and_publication`; `a_touched_disposition_reads_as_needs_revalidation`; `a_touched_verified_finding_reads_as_needs_reverification`; `obsolete_reads_exempt_never_current`; `an_undecided_carried_copy_reads_needs_revalidation_at_its_own_candidate`; `an_undecided_carried_copy_of_a_verified_finding_reads_needs_reverification`; `a_second_carry_keeps_the_needs_reverification_read`; `a_regression_read_outranks_current_and_needs_revalidation`; `a_finding_raised_again_after_a_carry_keeps_the_regression_read`; `a_carried_copy_never_reads_as_regression`; `the_governing_record_is_chosen_by_candidate_then_journal_order_within_the_base`; `fingerprint_matching_uses_file_category_and_anchor_only`; `a_finding_without_an_anchor_governs_only_itself`; `case_1_needs_the_full_fingerprint`; `a_head_change_changes_no_publication_value_of_a_touched_finding`.
  - Edits (not tests): `finding.rs:189` and `README.md` 30 to 33 change for `Revalidation`. `g6_names_who_sets_each_state` and `obsolete_is_set_by_a_head_change_and_never_by_a_re_review` are rewritten around `Revalidation`. `setter_names_are_stable` is deleted with `StateSetter::HeadChange`: after the rename nothing recorded or consumer-visible carries a setter name, so the test would pin an internal.
- **Non-goals:** no producer (what turns a reviewer result into events is S6; S4's tests build events by hand); no lifecycle operations (S8); no device change; no list, reopen or comment operations (B7).
- **Risks:** R2 Lines (whole-file scope for carried records) errs toward re-asking a human; S8 counts the revalidations it causes, so line-level preservation (B) is prioritised on data.
- **Gate:** the owner's go-ahead (2026-12-24), S3 landed, the readiness review run, and the table confirmed by the owner.

### Slice S5: `review@2` device payload and `review@1` compatibility (drafted; blocked)

Move the `pr-review` device to `review@2` (G11) with a payload that is the `omp-review` serde shape, and read `review@1` records with unknown fields left unknown. Depends on S2. Complexity: large.

- **Crates and files:** `extensions/pr-review` (`findings.py`, `device.py` at `rev=1`, `:326`), `crates/review` (a `review@1` reader and the shared JSON fixtures), `crates/ext` (the manifest test).
- **Blocked on:**
  1. **No recording.** O5 says to commit a recorded `review@1` fixture. None exists: `review@1` appears only in `extensions/pr-review/README.md:12`, and `pr-review` is in `NOT_YET_LOADABLE` (`crates/ext/tests/first_party_manifests.rs:25`; `settings.areas` defaults to a list of tables), so the extension cannot be loaded to record one. The owner supplies a recording from outside the repository, or the settings type is fixed first (separate work) and a recording is made. B5 allows synthetic fixtures only for edge cases, labelled synthetic.
  2. **Unknown fields (decision).** `FindingDetails` requires `title`, `confidence` and `line_end`, which a `review@1` finding lacks (`findings.py` holds `area`, `severity`, `path`, `line`, `rationale`), and G11 forbids defaulting them. Options: make those three fields `Recorded<T>` in `FindingDetails` (one definition, but it changes the S1 type and the reviewer parser), or read `review@1` into a separate read-only legacy shape (no live second representation, but G1 says no duplicate). Recommendation: the first, scoped so `parse_finding_details` still returns known values for model output. The owner decides.
- **Scope when unblocked:**
  - The `review@2` result carries findings, the session id, target SHAs resolved by `git rev-parse` (`_capture_diff` validates names only, `device.py:150-151`), and a `storage` field, `Durable { run, session }` or `Unavailable { reason }` (B2). In S5 it is always `Unavailable { reason: "not_in_adw_run" }`.
  - The G4 mapping (critical to P0, high to P1, medium to P2, low to P3) lives in `findings.py`, not in the type.
  - `review@1` stays readable. The Rust reader yields findings with `Unknown` source, target, category, state and publication; never `Open`, never an agent source.
- **Acceptance** (named tests):
  - `review1_recording_replays_with_unknown_fields` (`crates/review/tests`): the committed recording reads, every field it lacks is `Unknown`, and none is `Open`, an empty coverage or an agent source.
  - `review1_findings_equal_the_recorded_findings`: same findings, same order.
  - `review2_payload_matches_the_shared_fixture` (`extensions/pr-review/tests`) and `review2_python_payload_deserializes_in_rust` (`crates/review/tests`): both read one committed JSON golden, so the serde shape is the Python-to-Rust wire contract.
  - `severity_maps_to_priority_per_g4` (`extensions/pr-review/tests/test_findings.py`).
  - `review2_result_reports_storage_unavailable_outside_an_adw_run`.
  - `just check-extensions` passes.
- **Non-goals:** no journal write (S6), no coverage (S6), no approval (S7).
- **Gate:** the owner's go-ahead, the recording, and the unknown-field decision.

### Slice S6: producer wiring and coverage (drafted; blocked)

Make the ADW driver write review records from a review phase (O4), with per-file coverage (B3). Depends on S3, S4 and S5. Complexity: large.

- **Crates and files:** `crates/driver/src/adw` (injects session, run and phase into the review call, then writes the records), `extensions/pr-review` (a per-file diff and a per-file verdict), `crates/review` (a pure aggregation function).
- **The gap this slice closes.** Nothing carries findings from a reviewer to a journal append today. The ADW `review` phase is an agent turn judged by its first word (`crates/driver/src/adw/production.rs:890-932`). `pr-review` is a Python device whose output schema allows only `{findings}` (`device.py:265`, `findings.py:105-135`) and which has no handle to a run journal. The reviewer role prompt's shape (`crates/agent/prompts/roles/reviewer.md:112-123`) is parsed by nothing, and `omp-review` has no consumer beyond the `omp_tools::review` re-export. No run identity reaches a device.
- **Blocked on:**
  1. **O6 has no recorded answer.** Up to eight areas review the same diff (`device.py:287`, `findings.py:12`), and `ReviewCoverage` holds one status per file. Recommended default: `Reviewed` only if the file's whole diff was inside the preview and every area completed; otherwise `Incomplete` with a reason.
  2. **No per-file channel.** The device slices one whole-diff string at 24,000 bytes (`device.py:27`, `:163-167`), and the children return no per-file verdict. B3 needs the diff split by file, each file's complete diff supplied, and a completed-successfully signal mapped to `IncompleteReason`. That changes the device's cost and behaviour, so the owner approves it.
  3. **Baseline.** The diff is three-dot (`device.py:153-155`), so its baseline is the merge-base, while `ReviewSession::open` sets `baseline` to `target.base` and `bindings_agree` requires equality. Decide: record the merge-base SHA as `RefRange.base`, or switch the diff to two-dot.
  4. **Observation point.** The driver injects session, run and phase into the call and reads the `review@2` result (S5) after the phase settles. Confirm that over making the phase itself structured.
- **Scope when unblocked:** after a review phase settles and before the next dispatch, the driver writes `opened`, one `finding.recorded` per finding (source `Agent { area, reviewer, invocation, model }`, B9), one `coverage.recorded` per file, and `closed`, in that order.
- **Acceptance** (named tests):
  - `coverage_aggregation_truth_table` (`crates/review`): every combination of the file's diff (complete, truncated, omitted) and each area's outcome (ok, failed, cancelled) gives the file's status and reason per the owner's O6 answer.
  - `a_file_cut_by_the_preview_is_incomplete_not_reviewed` (Python and Rust).
  - `a_review_phase_writes_opened_findings_coverage_and_closed_in_order` (`crates/driver`).
  - `empty_findings_with_incomplete_coverage_is_not_an_approval` (`crates/review`).
  - `the_recorded_baseline_and_candidate_are_resolved_shas`.
  - `a_cancelled_review_phase_never_closes_a_session_as_completed`.
  - `s6_refuses_a_finding_whose_file_is_absent_at_the_candidate_or_outside_the_review_diff` (S4 R4 rule 4: a finding's file is in the review diff and exists at the candidate).
- **Non-goals:** no approval (S7), no lifecycle operations (S8), no standalone store (S9).
- **Gate:** O6 answered, the per-file design and the baseline choice approved, and S3 to S5 landed.

### Slice S7: review-approval binding and publish (drafted; conditional)

Hold the rule that only `publish` authorizes publication, and bind an approval to the revision it was given for. Depends on S2, and on S6 for real sessions. Complexity: medium.

- **Reuse, do not rename.** S2 already has `ReviewDecision` (`Accept`, `Revise`, `Publish`) and `ReviewDisposition`. S7 reuses them, which closes the S2 follow-up about the overlap with the S7 review-approval type. `ReviewDecision` never converts to or from the permission `ApprovalDecision` (`crates/contract/src/approvals.rs:193`).
- **Crates and files:** `crates/review` (a pure `PublicationBinding`: session, candidate, decision and finding ids, with a digest), `extensions/pr-review` (`approve_publish` at `device.py:361-380` builds the binding into the ticket), and `crates/contract` and `crates/driver` only if the check cannot live in the extension.
- **Authorization surface (B6).** Entry points as listed by the readiness review at `ca74191936`: `ApprovalSpec` (`crates/contract/src/approvals.rs:25`), `ApprovalScope` (`:70`), `ApprovalDecision` (`:193`), `ApprovalTicket` (`:249`), `ApprovalBook::decide` (`:397`), `ApprovalDesk` in `crates/contract/src/approvals.rs` (`:763`; `file_spec` `:814`, `decide` `:843`), `GateDecision::RequireApproval` (`crates/contract/src/hooks.rs:428`), the Python gate (`device.py:352-380`), external answers (`crates/driver/src/session_wire.rs:779` and `:2059`) and `crates/driver/src/headless/kernel.rs:4673`. I re-read `approvals.rs:25` and `:193` by hand. The rest of this list is unverified; re-read it in the PR.
- **Decisions needed:**
  1. **No revision binding exists.** `ApprovalSpec` has no revision field, the hook subject is the PR name only with scope once (`device.py:369-374`), and a ticket binds to an invocation id (`approvals.rs:249-261`). The "stale approval cannot authorize a different revision" test has no mechanism yet. Candidate: put the binding digest in `ApprovalSpec.subject` or `evidence`, and have `publish_review` recompute it and refuse a mismatch.
  2. **O7 reading.** `publish` is the recorded answer to the existing human ticket (`require_human`, `device.py:377`), decided by the owner. `accept` and `revise` have no ticket. Confirm "with owner".
  3. **Verification.** "Publication approval cannot bypass verification" needs a verification result to check against, and none exists because ADR 0053's `VerificationIR` is not built. Until it is, the test takes the verification outcome as a caller-supplied input. The owner confirms that or waits for 0053.
- **Acceptance (B6)** (named tests):
  - `accept_alone_cannot_publish`.
  - `publish_approval_cannot_bypass_verification` (against the input in decision 3).
  - `a_stale_approval_cannot_authorize_a_different_revision`.
  - `review_decision_does_not_convert_to_or_from_approval_decision`: `omp-review` has no dependency on `omp-contract` and no `From` between the two types.
  - `publishing_still_needs_the_human_ticket`: pins the existing `require_human` behaviour.
- **Non-goals:** no change to the permission approval flow beyond the binding; no forge adapters (R10).
- **Gate:** decisions 1 to 3 settled and the owner's go-ahead.

### Slice S8: lifecycle operations (drafted; blocked)

The operations that carry findings forward (R6) and the human transitions on carried copies. A head change itself writes nothing. Depends on S4 and S6. Complexity: large.

- **Crates and files:** `crates/review` (pure operations over folds) and `crates/driver` (the callers that exist: head change and re-review).
- **Rows settled by S4 R8; S8 adds no rows.**
  - **A1.** A head change obsoletes nothing and writes nothing. `Obsolete` is reached only by a carried record whose path is gone or whose file left the review diff.
  - **A2, A3, A5.** Only a touched governing record, an undecided carried copy from an earlier session, or one whose file left the review diff (R6 case 2), is carried. The result lives on the carried record in the successor session, and the old record is unchanged. `Fixed` never moves directly to `VerifiedResolved`.
  - **A4.** Struck (owner, 2026-12-25); it never had text. The S8 gate is A1 to A3, A5 to A7 and A12.
  - **A6.** Nothing is reopened; a finding returns only as a new `Open` record.
  - **A7.** `RejectedWithReason` and `Waived` are terminal and keep their reason. Untouched they hold; touched they read `NeedsRevalidation`.
  - **A12.** No publication value changes on a head change (B6: a stale approval authorizes nothing at another revision).
- **Linkage (O8, O9).** A successor session has the same `RefRange.base` and a different head. Findings match by `FindingFingerprint`. Nothing is stored. A re-review may call a finding gone only for a file whose coverage in the successor session is `Reviewed`, because B3 says absence in an unreviewed file proves nothing. This is R6 case 3. R6 case 2 (path gone, or the file left the review diff) needs no coverage.
- **No caller for human transitions.** G9 builds no input surface, B7 defers list, reopen and comment, and R12 is out. Until the owner picks an entry point, S8 is fold-level only: pure functions with tests and no user surface. The B7 operations have no slice; proposed id `S10`, not drafted.
- **Acceptance when unblocked** (named tests, from S4 R9, which also names the tests dropped from the earlier list):
  - `s8_refuses_to_carry_a_finding_the_change_set_did_not_touch_unless_its_file_left_the_review_diff_or_it_is_an_undecided_carried_copy_from_an_earlier_session` (the enforcer: the only untouched records S8 carries are a record whose file left the review diff (R6 case 2) and an undecided carried copy whose session's candidate is not the head (R5)); `s8_carries_and_transitions_one_finding_at_a_time`; `a_head_change_writes_nothing_to_a_predecessor_session`; `an_obsolete_record_is_never_carried_again`; `an_obsolete_finding_raised_again_records_a_new_open`; `s8_counts_revalidations_of_carried_decisions_caused_by_whole_file_scope`; `a_finding_raised_again_on_an_untouched_predecessor_records_nothing_new` (`Open`, `RejectedWithReason`, `Waived`); `an_untouched_fixed_finding_raised_again_records_a_new_open`.
  - `a_touched_finding_absent_from_a_reviewed_file_is_carried_and_verified` (run for `Open` and `Fixed`, and for `VerifiedResolved` as the passed regression check); `a_touched_finding_in_an_unreviewed_file_stays_needs_revalidation` (a carried `Open` copy, nothing else recorded); `an_undecided_carried_copy_is_carried_again_when_its_file_is_untouched`; `a_touched_finding_whose_path_is_gone_is_carried_as_obsolete` (every state); `a_deleted_file_with_reviewed_coverage_is_carried_as_obsolete_not_verified`; `a_reverted_file_is_obsolete_even_when_the_line_scope_was_untouched`; `s8_falls_to_case_4_when_guard_c_fails_for_a_path_gone_finding`; `an_incomplete_base_to_head_never_obsoletes`; `an_unknown_revision_is_revalidated_only_by_case_1`.
  - `a_touched_finding_raised_again_is_a_new_open_and_the_old_record_is_unchanged`; `a_verified_finding_raised_again_after_its_scope_changed_is_a_regression`.
  - `the_change_set_is_computed_from_the_scope_revision` (asserts the old-side line numbers of a hunk, not the flag); `a_rename_reads_as_deleted_and_added_whatever_diff_renames_and_rename_limit_say` (sets `diff.renames=copies`, `diff.renameLimit=2`); `a_failed_or_unparseable_diff_is_an_incomplete_change_set`; `a_change_reverted_before_the_new_head_leaves_the_scope_untouched`.
  - Kept: `a_finding_gone_in_an_unreviewed_file_is_not_verified`.
- **Gate:** S4 and S6 landed, R8 accepted by the readiness review, and the entry point for human transitions chosen or scoped out.

### Slice S9: review storage outside an ADW run (drafted; blocked)

Persist a review that runs outside an ADW run. O10 says a journal, not an extension cache. Depends on S3, S4 and S5. Complexity: large.

- **Not specifiable yet.** O10 does not say which journal, who creates it or how long it lives, and nothing tells a review call it is inside an ADW run, because no run identity reaches a device.
- **Decisions needed:**
  1. **Which journal.** Candidate: a review journal beside `RunLog`, with its own genesis, a linear `by` chain, the same six kinds and `review.session.opened` as its first record. Not the session journal (closed set, G8) and not an extension cache (B2).
  2. **Location, owner and lifetime.** Who opens the file, where it lives and how long it is kept. The journal GC (`crates/journal/tests/gc.rs`) is the existing precedent.
  3. **Detecting "outside".** The driver injects session, run and phase into the call (S6); their absence means outside.
- **Behaviour already fixed (B2):** until S9 lands, the `review@2` `storage` field says `Unavailable` outside an ADW run, nothing substitutes a cache, and nothing claims persistence (an S5 test).
- **Acceptance when unblocked** (named tests): `a_standalone_review_persists_and_replays_after_restart`; `storage_reports_durable_with_the_journal_id`; `a_standalone_log_refuses_adw_records` (the vocabularies do not mix); `the_review_journal_is_collected_per_policy`.
- **Acceptance item:** S9 must say how a successor session reads its predecessors' journals, because guard P needs the predecessor in the same fold input (S4 R7).
- **Gate:** the three decisions answered.


## Amendment (2026-12-16): accepted with conditions

- **Question 7 (are R4 and R10 to R12 out of this record?) provisionally answered here, not by the owner.** The 2026-12-12 answers left it open with the recommendation standing. Recorded as the recommendation: R4, R10, R11 and R12 are separate records if wanted, and none is in this record. No slice S1 to S3 needs them; R12 matters to S8, which is blocked anyway. The owner may overturn this.
- **Stale baseline superseded.** The "Status in omp" statement that no `ReviewSession`, disposition, coverage or finding-source type exists under `crates/` is out of date. Now: `crates/review/src/session.rs:55` (`ReviewDisposition`) and `:70` (`ReviewSession`); `crates/review/src/finding.rs:80` (`FindingPublication`), `:149` (`FindingState`), `:215` (`FindingFingerprint`), `:231` (`Finding`).
- **S1 to S3 are in the tree.** S1 is `2d8a6d3d14` (the `omp-review` crate; #992). S2 is `7f354911df`. S3 is `ec76198fa8`: the `review.*` run-journal kinds at `crates/journal/src/runlog.rs:34` and `RunRecord::Review(ReviewEvent)` at `runlog.rs:255`.
- **Open follow-up (TASKS.md, ADR 0082 S3 entry).** An envd `struct Finding` (`crates/envd/src/security_scan/model.rs:79`) shares its name with the review `Finding` (`crates/review/src/finding.rs:231`). The ADR does not address this; it stays open until decided.
- **Authorization.** This amendment authorizes none of S4 to S9. Each slice needs the owner's go-ahead and its own readiness review before code. S6 is blocked on O6 (coverage when several areas review one file). S9 is blocked on O10 (the store outside an ADW run is open).

## Owner go-ahead for S4 to S9 (2026-12-24)

- **Decision (owner, 2026-12-24, relayed by the agent from the owner's instruction in session, not quoted):** go-ahead for slices S4 to S9.
- **What it settles:** the "owner's go-ahead" condition in the gate of each of S4 to S9.
- **What it does not settle:**
  - Each slice still needs its own `egm-implementation-readiness` review before code (Implementation gate, update of 2026-12-12).
  - S4: its gate also names "the table confirmed". The go-ahead did not name the cell marked "the owner confirms" (which states a head change reaches) or call 6 (the table lands in S4, not S8). The table is not confirmed. (History: the table was replaced by the owner decision of 2026-12-25 and S4 R7.)
  - S5: still blocked on the `review@1` recording and on the unknown-field decision.
  - S6: still blocked on O6, which has no recorded answer, and on approval of the per-file design and the baseline choice.
  - S7: decisions 1 to 3 of its gate are still to settle.
  - S8: the table rows it may add (A1 to A7 and A12) each still need an owner answer, and no entry point is chosen. (History: superseded by S4 R8; A4 struck by the owner on 2026-12-25.)
  - S9: still not specifiable. O10 leaves the journal, its owner and its lifetime open.
- **Earlier text:** the sentences above that say nothing is authorized (the gate updates of 2026-12-12 and 2026-12-14, the `not authorized` heading labels, and the Authorization line of the 2026-12-16 amendment) describe the state before this decision.
- **Next:** the readiness review of S4. No code was written under this decision.

## Provisional answers: S4 to S9 (EGM council, 2026-12-24; not owner-reviewed)

The owner told the agent on 2026-12-24 to use EGM for what is still open in this record. These are provisional council rulings, not owner answers, and the owner can overturn them. Two fresh-context reviewers on `openai-codex/gpt-6.1-sol`, a design critic and an implementation-readiness reviewer, read this record's S4 to S9 text and parts of the code. Their source reads were partial and some output was truncated. Nothing was built or tested. The two agree except where noted. These rulings do not replace the per-slice readiness review that the 2026-12-24 go-ahead above still requires.

- **S4: table and ownership.** A head change makes `Open`, `Fixed`, `RejectedWithReason` and `Waived` become `Obsolete`. `Obsolete` is unchanged, and `VerifiedResolved` is preserved. This matches the default in A1. The table is exhaustive and default-deny, it lands in S4 (call 6), and S8 extends the same table, never a second one. Startable after the owner confirms the table. S3 has landed. First files: `crates/review/src/transition.rs`, then `fold.rs`. Superseded by the owner decision of 2026-12-25 (the section "Owner decision of 2026-12-25 on S4") and by R6 and R7 of the S4 rule at the end of this record: a head change makes nothing `Obsolete`.
- **S5: unknown fields.** Use the existing `Recorded<T>` for `title`, `confidence` and `line_end`. Keep supplied legacy values and their order, and never infer a missing value. A live reviewer parse must produce known values. Still blocked: no real `review@1` recording exists. The slice needs an authentic recording with provenance, or a separate loader repair followed by a real recorded invocation. A synthetic recording does not satisfy O5. One reviewer notes that the loader blocker named in S5's "No recording" item (line 314 as read on 2026-12-24; now line 328) was not independently re-established.
- **S6: coverage and baseline.** A file is `Reviewed` only when its diff is complete and every required area succeeded. Otherwise the reason order is omitted, truncated, cancelled, failed, and every contributing reason is kept. An empty required-area set is rejected. Split the diff by file before budgeting, and account for every changed file, including omitted ones. Keep three-dot semantics and record the resolved merge-base as `RefRange.base`. A missing outcome is incomplete. Still blocked: O6 has no owner answer, and S3 to S5 come first. First file: `crates/review/src/coverage.rs`.
- **S7: the three decisions.**
  1. Add a typed `PublicationBinding`, canonically digested, carried through the existing ticket and recomputed at publication. It binds the session, the candidate, the decision and the findings. Reuse `ReviewDecision` and `ReviewDisposition`.
  2. Only the owner-decided human ticket plus `Publish` authorizes publication. `Accept` and `Revise` do not.
  3. Production needs trusted, revision-bound VerificationIR evidence. A caller-supplied outcome is a test input only. This rejects the temporary production bypass.
  Still blocked: VerificationIR does not exist, and the ticket-consumption path was not fully verified.
- **S8: lifecycle.** Fold-only, with no new human entry point. A1 uses the S4 table. A2, A3 and A5: an `Open` or `Fixed` finding can become `VerifiedResolved` only as a carried-forward finding in a successor session, and only for a touched record, an undecided carried copy or a file that left the review diff (R6, R8), and only after reviewed-file coverage proves it gone. The old finding is preserved. A6: no same-session reopening of rejected, waived or verified findings. A7: rejected and waived are terminal, and reasons never change. A12: no publication value changes on a head change (B6), and `Published` is never undone. A4 is struck (owner, 2026-12-25). Not startable until S4 and S6 land. (Amended 2026-12-25 as superseded by S4 R1, R6 and R8.)
- **S9: standalone journal.** The driver opens a review-only journal with its own genesis and a linear `by` chain, using the existing journal types and locking. `review.session.opened` is the first domain record. The review kinds are reused, and ADW records are not mixed in (the test `a_standalone_log_refuses_adw_records`). Trusted ADW context goes to the existing `RunLog`. Absence of that context means standalone. Report `Durable` only after persistence succeeds. The first reviewer proposes `reviews/<session-id>.journal`. Open: the storage resolver, and retention. One reviewer says keep until explicit deletion. This record's own test says the journal is "collected per policy" (`the_review_journal_is_collected_per_policy`), and the evidence for the policy is `crates/journal/tests/gc.rs`. Not startable until the resolver and retention are confirmed.

Open for the owner (as of 2026-12-24): the S4 table (now to be asked after the readiness review), O6, the S5 recording, and the S9 retention policy. A4 is struck, and O6, the S5 recording and S9 retention are answered (owner, 2026-12-25).

## References

ADR 0053 (independent verdicts; `VerificationIR` section, 2026-12-03); ADR 0079 (`CodeQueryResult` and OQ-17 O1); ADR 0049 (tiered integration); ADR 0036 (Python for extensions); ADR 0051 (ADW run journal); [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md); [`docs/parked/2026-10-06-p14-p16-architecture-notes.md`](../parked/2026-10-06-p14-p16-architecture-notes.md); `crates/tools/src/review.rs`; `extensions/pr-review/`; `crates/journal/src/kind.rs`.

## Owner decision of 2026-12-25 on S4

Owner answers given in a form on 2026-12-25, relayed by the agent; the quoted notes are the owner's own words.

- **The S4 transition table is not confirmed. It is replaced.** Owner answer: "Replace unconditional obsolescence with dependency-aware finding invalidation. Preserve historical findings and their evidence. Relevant code or dependency changes trigger revalidation or reverification, while unrelated changes preserve the existing disposition. VerifiedResolved findings remain historically resolved but must support regression detection when their verification scope changes."
- **What this supersedes:** the council's S4 table of 2026-12-24 (a head change makes `Open`, `Fixed`, `RejectedWithReason` and `Waived` `Obsolete`) and the A1 default. A head change no longer obsoletes by itself.
- **What S4 now needs before its readiness review:** a definition of a finding's dependency scope (its file, anchor and any dependencies it names), the rule that decides when a change touches that scope, the disposition a touched finding moves to (revalidation for review findings, reverification for verified ones), and how a `VerifiedResolved` finding records the regression check. Untouched findings keep their disposition. Nothing historical is deleted. S8 (A1 to A7, A12) must be re-read against this rule.

## Provisional answers: S4 council draft and advisor ruling (EGM council, judge, reviewer and advisor, 2026-12-25; not owner-reviewed)

**Pipeline.** After the owner decision above, four steps ran in this order. The EGM council drafted the S4 rule as R1 to R10. A separate judge checked the draft and raised 4 findings. A reviewer checked it and raised 10. Both gave the verdict `incorrect`. The advisor ruled last, on the draft and on both checks. The advisor read the tree at `e8d2580881` and ran one git experiment (git 2.56.0) in a temporary repository. No Rust was built or run.

**Result (provisional answer, not owner-reviewed): the council draft R1 to R10 is rejected.** The advisor upheld both `incorrect` verdicts. The draft text is not in this record, and it must not be applied as written, here or in the ADR 0082 lines of `STATUS.md` and `TASKS.md`. The owner decision above still governs. S4's rule is the provisional answer at the end of this record (R1 to R10), not owner-reviewed; the advisor cleared it for the readiness review on 2026-12-25, and the readiness review still has to run.

**Kept from the draft.** The advisor calls the skeleton sound:

- History is immutable (R1). A head change writes nothing to an older session.
- Applicability is derived and never stored (R5).
- The touch test runs from the finding's own revision to the new head (R3).
- Revalidation is a new record in a successor session (R6).

The guards, the path handling and the exits are wrong or missing.

**Defects confirmed: judge.**

- **Judge 1 (P2): false code claim.** The draft says the S4 fold refuses an event after a session closes and an event bound to another head. No fold exists: `crates/review` has no `fold.rs`, `transition.rs` or `scope.rs`, and the refusal rules are text in this record only. The conclusion survives: under those rules the old `HeadChange` row could not be recorded.
- **Judge 2 (P1): a deleted file leaves `VerifiedResolved` untouched.** The owner's words decide this, so it is not an owner question. Deleting the file is the largest change a verification scope can have. A deleted path touches every state.
- **Judge 3 (P1): a root manifest touches everything.** Upheld as an inconsistency. The draft argues against whole-package scope in Q1, then adopts something close to it in its manifest rule. The owner's two clauses pull apart here, so this goes to the owner (O1 below).
- **Judge 4 (P3): the anchor is left out of the touch test.** Wording only. "Its file, anchor and any dependencies it names" in the section above is the relaying agent's gloss, not the owner's quoted words. Keeping the anchor for matching only is defensible. R2 must say that it departs from that gloss.

**Defects confirmed: reviewer.**

- **Reviewer 1 (P1): no predecessor guard.** The guards on a carried record (C) and on its move to `VerifiedResolved` (V) never require that an earlier record exists.
- **Reviewer 2 (P1): exact-anchor matching verifies a re-raised finding as gone.** The fingerprint is file, category and anchor text, compared exactly (`crates/review/src/finding.rs:209-215`). A finding raised again with a different anchor does not match, so the carried copy moves to `VerifiedResolved`. The advisor ranks this the most serious defect, because `VerifiedResolved` is what S7 trusts.
- **Reviewer 3 (P1): deleted `VerifiedResolved` plus rename limits.** Same as judge 2. The advisor's experiment: with `--find-renames`, a moved file with 70% of its lines rewritten reads as a delete plus an add. With `diff.renameLimit=2` and six edited renames, git exits 0, reports six deletes plus six adds, and warns on stderr only. The council's word "cautious" for this call is wrong; it is the least cautious choice.
- **Reviewer 4 (P2): a file reverted to base content can never be revalidated.** Coverage has one entry per file in scope (`crates/review/src/coverage.rs:71-80`), so a file outside the diff has none. Upheld with a different remedy. The reviewer proposed "reviewed-gone". Nothing was reviewed, so `VerifiedResolved` would overclaim. The finding no longer applies to the change: that is `Obsolete`.
- **Reviewer 5 (P2): rule order, unknown targets, `Added`.** An unknown revision must read as touched before the revision-mismatch check, because no change set can be asked for. `Added` for the scope's own path cannot happen and must read as incomplete.
- **Reviewer 6 (P2): a carried copy keeps the old target, so a human decision on it reads as stale again.** Also upheld: journal order is not ancestry; a base change unlinks every finding; two records with one fingerprint have no defined governor.
- **Reviewer 7 (P2): stale S8, G6 and council text.** The draft leaves stale the G6 text, the 2026-12-24 council text for A7 and A12, and the S8 intro and rows.
- **Reviewer 8 (P2): rename edits under-listed.** The draft calls the rename of the `HeadChange` setter to `Revalidation` free. `StateSetter` is in no recorded data, but the rename also changes three tests in `crates/review/src/finding.rs` (`g6_names_who_sets_each_state`, `obsolete_is_set_by_a_head_change_and_never_by_a_re_review`, `setter_names_are_stable`, which pins `head_change`), the doc comment at line 189 of that file, and `crates/review/README.md` lines 30-33.
- **Reviewer 9 (P3): test gaps.** The missing test that matters most is "a change in another file leaves the scope untouched".
- **Reviewer 10 (P3): smaller points.** `Obsolete` must not read as `Current`. Guard C must refuse when the session baseline is unknown (`crates/review/src/session.rs:76`, `baseline: Recorded<Revision>`).

**Defects confirmed: three that neither checker caught.**

- **N1. A renamed file is a dead end.** The draft's rename rule touches the scope, but R6 looks up coverage and the fingerprint by the old path. The successor's coverage and any re-raised finding use the new path. The finding can never be matched, verified or made obsolete.
- **N2. A re-raise on an untouched `Fixed` or `VerifiedResolved` finding is swallowed.** R6 records nothing for any untouched finding that the reviewer raises again. That is right for `RejectedWithReason` and `Waived`, where a human decided. For `Fixed` and `VerifiedResolved` it discards the reviewer's statement that the problem is present at this head.
- **N3. The predecessor guard needs the predecessor in the same fold input.** The S9 council proposal (`reviews/<session-id>.journal`) gives each standalone session its own journal, so no carried record could ever be accepted there. S9 must say how a successor reads its predecessors.

**Required changes.**

1. **Drop rename detection.** Produce the change set with `--no-renames`. "The path is gone at the new head" is one condition, whether git calls it deleted or renamed, and it touches every state, `VerifiedResolved` included. The rule then does not depend on git's 50% threshold or on `diff.renameLimit`. Cost: a disposition does not follow a rename. If the problem persists, the reviewer raises it under the new path and a human decides again. This closes judge 2, reviewer 3 and N1.
2. **One scope revision per record.** The scope revision of any record is the candidate of the session that holds it. The line range applies only to a fresh record (its `target.head` equals that candidate) with `1 <= line_start <= line_end`. A carried record has whole-file scope. `target` stays the link and the reference for the line numbers (O8), nothing more. This removes the special case for `VerifiedResolved` and fixes reviewer 6.
3. **Add a predecessor guard (P).** An earlier session in the fold input, with the same base, holds a record equal in details, category, source, anchor and target. Guard C becomes P plus a known session baseline.
4. **Widen guard V.** V is C, plus `Reviewed` coverage of `details.file_path` earlier in the same session, plus no other finding in the session with the same file and category that is `Open`, `Fixed`, `RejectedWithReason` or `Waived`. The anchor does not matter: V refuses while any live finding shares the file and category.
5. **State the fold limit.** The fold has no change set, so it cannot check that a carried finding was touched or that its path is gone. The S8 operation is the only enforcer, with a named S8 test. Closing this would need a recorded change set, which is a new payload and contradicts "no payload change" in R10.
6. **Write "S4 specifies", not "the code does".** Split the draft's "What the code gives the rule" into what the code has and what the S4 draft specifies (not built).
7. **A reverted file becomes `Obsolete`, not `VerifiedResolved`.** When the finding's path is gone at the new head, or its file is no longer in the base to new-head diff, the carried copy moves `Open` to `Obsolete`, for every state.

**Owner questions, as the advisor lists them.** O1 here is the advisor's label, not O1 of 2026-12-14.

- **O1. Which manifest changes touch a finding?** (a) None until findings name their dependencies. (b) Only the nearest manifest above the finding's file, and never a lockfile. (c) Every manifest above the file, including a root lockfile (the draft). Advisor recommendation: (b). Under (c), most dependency bumps void every waiver, rejection and verification, which is close to the unconditional rule the owner replaced. Under (b), a version bump made only in the workspace root or the lockfile goes unnoticed until Q1 lands.
- **Q1 (unchanged).** Findings name their dependencies in a later payload revision.
- **The table.** Still the S4 gate. Ask only after the redraft passes the judge and the reviewer.

The advisor leaves the rest to the council: dropping rename detection, N2, the human exit in R6, the fold limit, and Q2 (carried records keep their `target`; O8 already answers it).

Done: the redraft passed the judge, the reviewer and the advisor; see the last section.

## Owner answers of 2026-12-25 on S4, S5, S6, S8 and S9

Owner answers given in a form on 2026-12-25, relayed by the agent. The S4 items had been through the EGM council, a judge, a reviewer and the advisor; the others carry the 2026-12-24 council and readiness-review proposals.

- **Manifest scope (S4).** Only the nearest dependency manifest above a finding's file can touch it. A lockfile never does. This was the advisor's recommendation.
- **Named dependencies (S4, Q1).** Yes: findings name the dependencies they rely on in a later payload revision, filled in by the S6 producer. Until then the scope is the finding's file and its nearest manifest.
- **A4 (S8).** Struck from the S8 gate. It never had text.
- **O6 (S6).** A file is `Reviewed` only when its whole diff was reviewed and every required area succeeded. Otherwise it records the reason (omitted, truncated, cancelled, failed). S6's O6 condition is answered.
- **S5.** S5 stays blocked until an authentic `review@1` recording exists, made after repairing the extension loader if that is needed. A synthetic recording never satisfies O5.
- **S9 retention.** A standalone review journal is collected under the existing journal garbage-collection policy (`crates/journal/tests/gc.rs`), which the named test `the_review_journal_is_collected_per_policy` expects.
- **Still open:** the S4 table, to be asked after the S4 redraft passes the judge and the reviewer; the redraft is the section below; the readiness review still has to run.

## Provisional answers: S4 invalidation rule (EGM council, judge, reviewer and advisor, 2026-12-25; not owner-reviewed; readiness review pending)

**Provenance.** This section is a provisional answer, given on 2026-12-25 while the owner was away, by the process the owner delegated on 2026-12-24 (AGENTS.md, owner delegation): the EGM council drafted the rule; a separate judge and a reviewer checked five successive redrafts (v1 to v5); the advisor found v5 faithful and cleared it after five text-only edits; and a three-seat council chose the R2 Lines scope. Why: whole-file scope errs toward asking a human again, never toward keeping a stale decision (R2 Lines). Except the items marked as owner answers (the lockfile rule, Q1 and the A4 strike), none of it is an owner answer, and the owner may overturn any of it. R1 is kept as the advisor's ruling kept it. Everything below is what S4 specifies; none of it is built.

**Not ready; not owner-reviewed.** The advisor cleared this text for the readiness review only, and that review still has to run (R10). S4 is not ready until it does; only then is the owner asked for the table (the S4 gate).

**Open owner form question: whole-file scope for carried human decisions (R2 Lines).** The owner's only words on this are ADR line 456 (numbered as on 2026-12-25; now line 472): "Relevant code or dependency changes trigger revalidation or reverification, while unrelated changes preserve the existing disposition." The council chose whole-file scope now (A) and line-level preservation (B) as a later slice; B first needs a specified and reviewed line map between heads. The owner may overturn the choice. If the owner picks B, S4 is not ready until that line map is specified and reviewed.

**Line numbers.** ADR line numbers in R1 to R10 refer to this record as read on 2026-12-25, before this section and its hunks landed: line 456 is now line 472, line 458 is now line 474, and line 504 is now line 520. The stale text that R8 lists was amended in the same change.

**Council seats on the owner pack (round 7, 2026-12-25; provisional, not owner-reviewed).** Three council seats (Fable, Opus, Sonnet) voted on R2 and on R4 to R10 for the owner pack. R2: A now, 3 to 0 (R2 Lines, decision record). R4 to R10: all three confirm the rules as written. The text marked "round 7" in R2, R4, R6, R7, R8, R9 and R10 does not change what any rule decides. It adds one parse rule that git's output needs (R4 rule 7), four named tests and two more states for a fifth (R9), one S8 output list (R7 Limits), and the costs that the owner sees with the table (R10). None of it is an owner answer, and it does not replace the readiness review (R10).

### R1. History is immutable

A head change writes nothing to a predecessor session. A finding record keeps its state, publication, details, anchor and evidence for all time. Revalidation and reverification are recorded only in a successor session (same `RefRange.base`, different head), as new records. Nothing historical is changed or deleted.

### R2. Dependency scope

Derived, never stored: `FindingScope { revision, revision_known, target_known, file, lines }`. The caller resolves "known" before it calls `touch`.

- **Known.** A revision is known when it resolves to a commit in the object store. A recorded candidate can later stop resolving (force-push, gc). This is the only definition of "known" for `touch` and S8. The fold uses recorded data only. A `target` is known when its two revisions are known.
- **Revision, one per record.** The candidate of the session that holds the record. No special case for `VerifiedResolved`.
- **File.** `details.file_path`.
- **Lines.** A record is fresh when its `target` equals the holding session's target, or is unknown (unknown-target records are fresh by S4's choice; the ruling is silent). A fresh record with `1 <= line_start <= line_end` has `line_start..=line_end`; otherwise the whole file. **A carried record has whole-file scope (council decision, 2026-12-25).** Its `target` stays its link and line-number reference (O8). Cost: a later edit anywhere in the file voids a human decision made on a carried copy, even for lines far from the finding. This errs toward asking a human again, never toward keeping a stale decision.
  - **Decision record.** All three council seats chose A now, with line-level preservation (B) as a later slice. The council decided in the owner's absence; the owner may overturn it. **Round 7 (2026-12-25, the seats on the owner pack).** A now, 3 to 0 again, as an interim. Two seats (Fable, Opus) read "relevant" as the finding's lines and what they depend on, not its file. They say that A does not keep the second half of the owner's sentence for a carried copy: an unrelated edit in the same file voids a human decision made on it. The third seat (Sonnet) says that the owner's words do not settle it. On B, 2 to 1: Opus and Sonnet say that B follows if S8's count shows the cost; Fable says that B is owed and that the count sets only its priority. A side effect for the owner to see (Opus): a decision made on a fresh record keeps its line scope at later heads, and the same decision made on a carried copy has whole-file scope, so a later decision is protected less than an earlier one.
  - **B, a later slice.** B keeps a carried `Open` copy's line range, measured at `target.head`. S4 does not specify it. B starts only after a line map between heads is specified and reviewed: a derived, never-stored mapping that rewrites no `details` (a rewrite would break guard P) and keeps "one scope revision per record". S8 counts revalidations of carried decisions caused by whole-file scope, so B's priority rests on data.
  - **Owner form.** The owner's only words on this are ADR line 456: "Relevant code or dependency changes trigger revalidation or reverification, while unrelated changes preserve the existing disposition." The owner did not say whether "relevant" means the finding's lines or its file. "A carried record has whole-file scope" is the advisor's (ADR line 504), not an owner answer; "its file, anchor and any dependencies it names" (ADR line 458) is the relaying agent's gloss. The form may ask, with line 456 quoted exactly as above and stating that the council decided in the owner's absence and the owner may overturn it: "For a decision carried to a new head, which scope should it have? A: the whole file (a later edit anywhere in the file voids the decision; no line map is needed). B: its line range (the decision survives edits elsewhere in the file; needs a line map between heads that S4 does not yet specify). This applies only to a decision on a carried copy; a finding recorded at the current head already uses its line range when it has a valid one. The council chose A now, with B as a later slice, or never." Round 7: the added sentence is Opus's ("when it has a valid one" is added to match R2 Lines). One seat (Fable) would remove "or never", because B is owed; two seats keep the choices as drafted.
- **Anchor.** Only for matching across sessions (O9). S4 departs from the gloss at ADR line 458.
- **Dependencies.** The nearest dependency manifest above the file at the scope revision: the file's directory, else the nearest ancestor directory holding one. Manifest names are a closed list in the S4 slice (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`); an ecosystem not on it has none. A directory with several has all of them as nearest. A lockfile is never a manifest (owner, 2026-12-25). Findings will name their dependencies in a later payload revision, filled in by S6 (Q1, owner: yes). Until then other files that a finding's code relies on go unnoticed.

### R3. The change set (kept; amended)

Unchanged from the council draft: it is computed from `scope.revision` to the new head, never as a chain, so a reverted change does not touch. Amended:

- `ChangeSet { from, to, files: Complete { changes: Vec<FileChange>, manifests_at_from: Vec<Path>, presence_at_from: Map<Path, bool> } | Incomplete }`. `manifests_at_from` lists the manifest paths present at `from`. `presence_at_from` has one entry for every finding file S8 asks about: `true` when the file exists at `from`. A file with no entry makes the change set `Incomplete` for that scope. `omp-review` does no I/O; both fields are valid only when `Complete`. A failed diff, an unparseable diff or a failed listing is `Incomplete`.
- S8 produces it with `git -c core.quotePath=false diff --no-renames --no-ext-diff --no-textconv --raw -z -U0 <from> <to>` (`--raw -z` gives each change's kind, `-U0` the hunks). A path both `Deleted` and `Added` is `TypeChanged`. A mode change with hunks is `Modified { hunks, mode_changed: true }`; alone it is `ModeOnly`.
- `FileChange.change` has no `Renamed`: it is `Modified { hunks, mode_changed }`, `Deleted`, `Added`, `TypeChanged`, `Binary` or `ModeOnly`.
- S8 also computes `base_to_head`, a second `ChangeSet` from `RefRange.base` to the new head, for R6 case 2. `touch` never reads it.
- **A `ScopeError` never reads as `Untouched`.** If `touch` returns `RevisionMismatch` or `HeadMismatch`, S8 refuses that carry or that read and reports the error.

### R4. The touch test

`touch(&FindingScope, state: &FindingState, Option<&ChangeSet>, head: &Revision) -> Result<Touch, ScopeError>`; `Touch` is `Untouched` or `Touched(Vec<TouchReason>)`. Rules 0 to 3 return at once; rule 4 returns the first outcome that applies; rules 5 to 9 keep every reason that fires, in rule order.

0. An `Obsolete` governing record (by `state`) is `Untouched` (exempt).
1. An unknown `target` (`!target_known`) or an unknown `scope.revision` (`!revision_known`) is `Touched(Unknown)`, whatever change set is supplied, `None` included: the record cannot be placed in a lineage. Rule 1 precedes every check except rule 0.
2. `from != scope.revision` is `ScopeError::RevisionMismatch`; otherwise `to != head` is `ScopeError::HeadMismatch`.
3. `None`, `Incomplete`, or a `presence_at_from` with no entry for `scope.file` is `Touched(Incomplete)`.
4. The path is `Deleted`, or is absent at `from` and has no `Added` entry: `Touched(PathGone)`, for every state, `VerifiedResolved` included. A path absent at `from` with an `Added` entry is `Touched(Content)`. An `Added` entry for a path present at `from` is `Touched(Incomplete)`. Under `--no-renames` a deleted and a moved-away file both read `Deleted`, with no similarity threshold or `diff.renameLimit`. Cost: a disposition does not follow a rename, and neither does an `Open` finding (round 7, Fable). R6 case 2 carries every finding on the old path to `Obsolete`, for every state (case 4 if guard C fails). So an `Open` finding on a renamed file reads `Exempt` at the new head and returns only if the reviewer raises it again on the new path. The new path is `Added`, so the whole file is in the review diff; if its coverage is not `Reviewed`, nothing at the new head shows the finding. S8 counts the `Open` findings obsoleted this way (R9). **Why a path absent at `from` is `PathGone`.** S4 keeps this rule total. The other choice, `PathGone` only for a path present at `from` and absent at the new head, would leave a finding on a path absent at both ends `Untouched` and `Current` for ever. A pure fold cannot refuse such a finding at record time, because it has no repository. S4 therefore specifies that a finding on a file absent at its own candidate reads `PathGone` from its first read and is obsoleted by R6 case 2 at the next head change. S6 acceptance item: a finding's file is in the review diff and exists at the candidate. S6 test: `s6_refuses_a_finding_whose_file_is_absent_at_the_candidate_or_outside_the_review_diff`.
5. `TypeChanged`, `Binary`, `ModeOnly` and `Modified` with `mode_changed` are `Touched(Content)`. `ModeOnly` touches because executability changes behaviour; cost: a `chmod` voids that file's dispositions.
6. `Modified` with whole-file scope and at least one hunk is `Touched(Content)`. `Modified` with no hunk and no mode change is `Touched(Incomplete)`.
7. `Modified` with line scope: `(start, count)` are the old-side coordinates of the `-` side of the hunk header. A `-` side with no `,count` means `count == 1`, because git omits a count of 1: `@@ -5 +6 @@` changes line 5, and `@@ -2,0 +3 @@` inserts one line after line 2 (round 7, Sonnet; both headers seen on git 2.56.0). Without this rule a parser either refuses every one-line hunk, which makes the change set `Incomplete` (R3), or counts wrongly. A hunk with `count > 0` covers `start..=start+count-1`. A hunk with `count == 0` is an insertion after `start` and covers `start..=start+1`. Any overlap is `Touched(Content)`. An insertion after a range's last line touches; a deletion or edit starting on the next line does not (chosen asymmetry).
8. A change to a nearest manifest, or an `Added` manifest nearer than it, is `Touched(Dependency)`. If no manifest exists above the file at `from`, the nearest `Added` manifest above the file is `Touched(Dependency)`; a farther one touches nothing. Other manifests and every lockfile touch nothing.
9. Named dependencies: none until Q1 lands.

If nothing fired, `Untouched`.

### R5. What a finding reads as

`applicability(&Finding, &FoldView, &Touch) -> Applicability`, derived for one head and never written. `FoldView` lets it find whether the record is a carried copy, whether a human has decided it, and the same-fingerprint predecessor and its state. No journal kind, no new `FindingState`.

- `Open`: untouched `Current`; touched `NeedsRevalidation`.
- `Fixed`, `RejectedWithReason`, `Waived`: untouched `Current`; touched `NeedsRevalidation` (kept in history, not counted here).
- `Obsolete`: `Exempt`, never `Current`, never resolved or verified (B8).
- `VerifiedResolved`: untouched `Current`; touched `NeedsReverification` (resolved in history, not verified here).
- **Undecided carried copy.** A carried `Open` copy that no human has decided reads `NeedsRevalidation`, or `NeedsReverification` when the first record on its chain of carried copies that is not an undecided carried copy was `VerifiedResolved`, whatever `touch` returns. Its scope revision is its own session's candidate, so against that candidate the change set is empty and `touch` would say `Untouched`. A copy a human has decided keeps the candidate of its session as scope revision and reads by the list above.
- **Undecided carried copy at a later head.** For S8, an undecided carried copy whose session's candidate is not the head counts as touched. It is carried again by the first case of R6 that applies.
- `Applicability::Regression` is that of a new `Open` record raised by the reviewer (setter `Reviewer`, fresh or R6 case 1) whose same-fingerprint predecessor was `Fixed` or `VerifiedResolved`. The predecessor is resolved through the chain of carried copies, as in the undecided-copy rule: the first record on the chain that is not an undecided carried copy. A carried copy never reads as a regression.
- **Order of reads.** `Exempt`; then an undecided carried copy; then `Regression`; then the state-by-touch reads above. `Regression` stays while the record is `Open`, touched or not.

**Governing record.** For head H, one fingerprint and one base: the record in the session with candidate H and that base (the last in journal order if several share H); otherwise the latest record of a session with that base. Other bases never govern. A finding with no fingerprint (no anchor) governs only itself. **Equality.** P uses full equality; R6 case 1 uses the full fingerprint (file, category and anchor); V and case 3 use file and category only.

An untouched finding keeps state, reason and publication. A head change changes no publication value, and `Published` is never undone.

### R6. How revalidation is recorded

R6 never applies to an `Obsolete` F. For a governing record F that is touched (cases 1, 3, 4), is an undecided carried copy from an earlier session (cases 1, 3, 4), or whose file left the review diff (case 2), the successor session (same base, different head) takes the first case that applies. The order is deliberate: a deleted file keeps a `Reviewed` coverage entry and would satisfy case 3, and guard V cannot see that the path is gone, so only the order and the S8 test protect it.

1. **Raised again.** The reviewer raises a finding with F's fingerprint: a new `Open` record, F unchanged. If F (resolved through the chain of carried copies, R5) was `Fixed` or `VerifiedResolved`, it reads as `Regression`.
2. **Gone or reverted.** F's path is `PathGone` under R4 rule 4, or `base_to_head` has no entry for F's file (the file left the review diff), whether or not F's own scope was touched: carry F, then `Open` to `Obsolete`, for every state. An `Incomplete` `base_to_head` makes only the second clause unavailable; the next case applies. If guard C fails, S8 falls to case 4.
3. **Reviewed and absent.** The successor's coverage of F's file is `Reviewed` and no other finding there has F's file and category and is `Open`, `Fixed`, `RejectedWithReason` or `Waived`: carry F, then `Open` to `VerifiedResolved`. For a verified F this pair is the passed regression check. Case 3 has no limit on F's state (round 7, Fable): a touched `RejectedWithReason` or `Waived` F that a complete re-review does not raise again is also carried and becomes `VerifiedResolved`, and no human is asked. The old record keeps its state and its reason (R1). The other choice, that case 3 excludes these two states and they fall to case 4, is not taken here; the owner sees it with the table (R10). If guard V fails, S8 falls to case 4.
4. **Otherwise.** S8 carries F as an `Open` copy in the open successor session and records nothing else. F reads `NeedsRevalidation` or `NeedsReverification` (R5) until a human decides on that copy while the session is open (B3, B8). S4 specifies that a decision after the session closes is refused (the closed-session refusal).

S8 carries and transitions one finding at a time, in journal order. A touched F with an unknown target or an unknown scope revision is revalidated only by case 1.

An untouched F that is not an undecided carried copy, raised again: for `Open`, `RejectedWithReason` and `Waived` nothing is recorded and the disposition stands; for `Fixed` and `VerifiedResolved` a new `Open` is recorded, since the reviewer says the problem is present here; for `Obsolete`, a new `Open`, never a `Regression`.

A carried record copies F with a new id, state `Open` and the original `target`. S4 specifies the fold rule: `finding.recorded` is accepted when its target equals the session's target (fresh), or is known, has the session's base and a different head and P holds (carried); anything else is `TargetMismatch`. An unknown target is accepted only as fresh. A base change (rebase, or the target branch merged in) starts a new lineage and carries nothing.

### R7. The transition table

Default-deny. S4 specifies a fold that refuses duplicates (ignored and counted), conflicting duplicates and events after close before the table is consulted. `can_become(from: Option<&FindingState>, to: &FindingState, record: &FindingRecord, ctx: &GuardContext) -> Result<StateSetter, TransitionError>`: `record` is the record under test, including a record not yet in `ctx.findings`; `None` is the new-record row. `GuardContext` holds the session's base, baseline and candidate, the earlier sessions of the fold input, and this session's coverage and findings. `base` is `RefRange.base`; `baseline` is `binding.baseline`; for C they are equal for a session of the same lineage. C needs a known baseline because a path-gone `Obsolete` is a claim about the lineage, and the session's base cannot otherwise be tied to it.

Guards:

- **P (predecessor).** An earlier session in the same fold input, with the same base, holds a record equal in details, category, source, anchor and target. S9 must say how a successor reads its predecessors (S9 acceptance item).
- **C (carried).** The record is carried under the R6 fold rule (a recorded target that is not `Unknown`, the session's base, a head that is not the candidate), P holds, and the session's baseline is recorded and not `Unknown`.
- **V (verified).** C; a `Reviewed` `coverage.recorded` for `details.file_path` earlier in the same session; and no other finding in the session with the same file and category is `Open`, `Fixed`, `RejectedWithReason` or `Waived`. The anchor does not matter.
- **R (reason).** `reason` is present and not blank.

| From \ To | Open | Fixed | Rejected | Waived | Obsolete | Verified |
| --- | --- | --- | --- | --- | --- | --- |
| (new) | Reviewer (fresh); Revalidation (carried, P) | - | - | - | - | - |
| Open | - | HumanOrApproval | HumanOrApproval, R | HumanOrApproval | Revalidation, C | ReReview, V |
| each other state | - | - | - | - | - | - |

`-` is illegal: 6 legal cells of 42; every state but `Open` is terminal; a head change has no row. S4 renames `StateSetter::HeadChange` to `Revalidation` (not recorded data). `FindingState::set_by` is no longer a total function of the target state: the transition into `Open` has two setters.

**Limits.** S4 specifies a fold whose only input is the journal. It takes no change set, recorded or not, because replay must be deterministic (`fold_is_deterministic_under_replay`). So it cannot check that a carried finding was touched or that its path is gone; S8 enforces that, with a named S8 test. A recorded change set would be a new payload, contradicting "no payload change" in R10. The order of R6 cases 2 and 3 is likewise S8's, since the table permits both exits on one carried record. The N3 point sits in P (a predecessor must be in the same fold input). Not blocking: an F whose revision is recorded but no longer resolves is revalidated by case 1 only; case 4 would give it a human exit. S8 lists such a finding in its output as one that cannot be placed in a lineage, so that it does not count silently against readiness (round 7, Opus).

### R8. S8 rows

- **A1.** A head change obsoletes nothing and writes nothing. `Obsolete` is reached only by a carried record whose path is gone or whose file left the review diff.
- **A2, A3, A5.** Only a touched governing record, an undecided carried copy from an earlier session, or one whose file left the review diff (R6 case 2), is carried. The result lives on the carried record in the successor session, and the old record is unchanged. `Fixed` never moves directly to `VerifiedResolved`.
- **A4.** Struck (owner, 2026-12-25); it never had text. The S8 gate is A1 to A3, A5 to A7 and A12.
- **A6.** Nothing is reopened; a finding returns only as a new `Open` record.
- **A7.** `RejectedWithReason` and `Waived` are terminal and keep their reason. Untouched they hold; touched they read `NeedsRevalidation`, and R6 applies as for any touched record. Under R6 case 3 the carried copy becomes `VerifiedResolved` without a human decision, and the old record keeps its reason (round 7, Fable; R10 cost 3).
- **A12.** No publication value changes on a head change (B6: a stale approval authorizes nothing at another revision).
- **Stale text to supersede:** G6 (121, 146), B8 (191), council A7 and A12 (443), S8 (374-393), S4 header and gate (268, 306), "36 pairs" (297, now 42 cells).

### R9. Named tests

`crates/review`:

- Table: `transition_table_is_exhaustive_over_every_state_pair` (the 7 by 6 matrix, guards included); `a_finding_is_recorded_only_in_state_open`; `a_rejection_reason_never_changes`; `a_whitespace_only_rejection_reason_is_refused`.
- Fold and guards: `a_carried_record_without_a_predecessor_session_is_refused`; `obsolete_is_refused_when_the_session_baseline_is_unknown`; `obsolete_is_refused_for_a_finding_raised_at_this_head`; `verified_resolved_is_refused_for_a_finding_raised_at_this_head`; `verified_resolved_needs_reviewed_coverage_of_the_file_in_the_same_session`; `verified_resolved_is_refused_while_a_live_finding_shares_file_and_category_whatever_the_anchor`; `a_rejection_without_a_reason_is_refused`; `a_carried_finding_with_another_base_is_refused`; `a_finding_with_an_unknown_target_cannot_be_carried`; `a_decision_on_a_carried_copy_while_the_session_is_open_is_accepted`. A decision after close is covered by the S4 fold test `an_event_after_close_is_refused`.
- Scope: `a_record_has_one_scope_revision_the_candidate_of_its_session`; `scope_of_a_fresh_record_is_its_lines_at_its_session_candidate`; `a_finding_without_a_valid_line_range_has_whole_file_scope`; `a_carried_record_has_whole_file_scope`; `an_ecosystem_not_on_the_manifest_list_has_no_dependency_scope`.
- Touch: `a_change_in_another_file_leaves_the_scope_untouched`; `a_hunk_inside_the_line_range_touches_the_scope`; `a_hunk_outside_the_line_range_leaves_the_scope_untouched`; `an_insertion_after_the_last_line_touches_the_scope`; `a_deletion_starting_on_the_next_line_leaves_the_scope_untouched`; `a_hunk_header_without_a_count_means_one_line` (round 7); `a_change_elsewhere_in_the_file_touches_a_whole_file_scope`; `a_modified_entry_with_no_hunk_is_incomplete`; `a_deleted_path_touches_every_state_including_verified`; `a_path_absent_at_from_and_absent_at_to_is_path_gone`; `a_path_absent_at_from_with_an_added_entry_touches_content`; `an_added_entry_for_a_path_present_at_from_is_incomplete`; `a_file_to_symlink_change_is_a_type_change_not_path_gone`; `a_type_binary_or_mode_only_change_touches_content`; `a_mode_change_with_hunks_touches_content`; `the_nearest_manifest_touches`; `a_directory_with_several_manifests_touches_on_any_of_them`; `a_nearer_added_manifest_touches`; `a_farther_added_manifest_does_not_touch`; `an_added_manifest_above_a_file_with_no_manifest_touches`; `a_farther_manifest_does_not_touch`; `a_root_workspace_manifest_change_does_not_touch_a_crate_finding` (round 7; it pins R10 cost 4, so that a later change to it is a visible decision); `a_lockfile_never_touches`; `an_incomplete_change_set_touches_every_scope`; `a_missing_change_set_for_a_known_scope_is_incomplete`; `a_presence_map_without_the_scope_file_is_incomplete`; `a_change_set_from_another_revision_is_refused`; `a_change_set_to_another_head_is_refused`; `a_change_set_wrong_at_both_ends_is_a_revision_mismatch`; `a_failed_manifest_listing_is_an_incomplete_change_set`; `a_scope_error_never_reads_as_untouched`; `an_empty_change_set_leaves_every_scope_untouched`; `an_obsolete_record_is_exempt`; `every_touch_reason_that_fires_is_kept_in_rule_order`; `an_unknown_target_is_touched_whatever_change_set_is_supplied`; `an_unknown_revision_is_touched_whatever_change_set_is_supplied`.
- Reads: `an_untouched_finding_keeps_its_state_reason_and_publication`; `a_touched_disposition_reads_as_needs_revalidation`; `a_touched_verified_finding_reads_as_needs_reverification`; `obsolete_reads_exempt_never_current`; `an_undecided_carried_copy_reads_needs_revalidation_at_its_own_candidate`; `an_undecided_carried_copy_of_a_verified_finding_reads_needs_reverification`; `a_second_carry_keeps_the_needs_reverification_read`; `a_regression_read_outranks_current_and_needs_revalidation`; `a_finding_raised_again_after_a_carry_keeps_the_regression_read`; `a_carried_copy_never_reads_as_regression`; `the_governing_record_is_chosen_by_candidate_then_journal_order_within_the_base`; `fingerprint_matching_uses_file_category_and_anchor_only`; `a_finding_without_an_anchor_governs_only_itself`; `case_1_needs_the_full_fingerprint`; `a_head_change_changes_no_publication_value_of_a_touched_finding`.
- Edits (not tests): `finding.rs:189` and `README.md` 30 to 33 change for `Revalidation`. `g6_names_who_sets_each_state` and `obsolete_is_set_by_a_head_change_and_never_by_a_re_review` are rewritten around `Revalidation`. `setter_names_are_stable` is deleted with `StateSetter::HeadChange`: after the rename nothing recorded or consumer-visible carries a setter name, so the test would pin an internal.
- The S4 fold and persistence tests listed in the S4 slice stay as written.

S8 (replaces the S8 acceptance list):

- `s8_refuses_to_carry_a_finding_the_change_set_did_not_touch_unless_its_file_left_the_review_diff_or_it_is_an_undecided_carried_copy_from_an_earlier_session` (the enforcer: the only untouched records S8 carries are a record whose file left the review diff (R6 case 2) and an undecided carried copy whose session's candidate is not the head (R5)); `s8_carries_and_transitions_one_finding_at_a_time`; `a_head_change_writes_nothing_to_a_predecessor_session`; `an_obsolete_record_is_never_carried_again`; `an_obsolete_finding_raised_again_records_a_new_open`; `s8_counts_revalidations_of_carried_decisions_caused_by_whole_file_scope`; `s8_counts_open_findings_obsoleted_because_their_path_is_gone` (round 7; the count includes true deletions, because under `--no-renames` S8 cannot tell a rename from a deletion); `a_finding_raised_again_on_an_untouched_predecessor_records_nothing_new` (`Open`, `RejectedWithReason`, `Waived`); `an_untouched_fixed_finding_raised_again_records_a_new_open`.
- `a_touched_finding_absent_from_a_reviewed_file_is_carried_and_verified` (run for `Open`, `Fixed`, `RejectedWithReason` and `Waived`, and for `VerifiedResolved` as the passed regression check; round 7 added the two human dispositions, which R6 case 3 covers and no test did); `a_touched_finding_in_an_unreviewed_file_stays_needs_revalidation` (a carried `Open` copy, nothing else recorded); `an_undecided_carried_copy_is_carried_again_when_its_file_is_untouched`; `a_touched_finding_whose_path_is_gone_is_carried_as_obsolete` (every state); `a_deleted_file_with_reviewed_coverage_is_carried_as_obsolete_not_verified`; `a_reverted_file_is_obsolete_even_when_the_line_scope_was_untouched`; `s8_falls_to_case_4_when_guard_c_fails_for_a_path_gone_finding`; `an_incomplete_base_to_head_never_obsoletes`; `an_unknown_revision_is_revalidated_only_by_case_1`; `s8_lists_findings_that_cannot_be_placed_in_a_lineage` (round 7).
- `a_touched_finding_raised_again_is_a_new_open_and_the_old_record_is_unchanged`; `a_verified_finding_raised_again_after_its_scope_changed_is_a_regression`.
- `the_change_set_is_computed_from_the_scope_revision` (asserts the old-side line numbers of a hunk, not the flag); `a_rename_reads_as_deleted_and_added_whatever_diff_renames_and_rename_limit_say` (sets `diff.renames=copies`, `diff.renameLimit=2`); `a_failed_or_unparseable_diff_is_an_incomplete_change_set`; `a_change_reverted_before_the_new_head_leaves_the_scope_untouched`.
- Kept: `a_finding_gone_in_an_unreviewed_file_is_not_verified`.

Dropped: `a_named_dependency_change_touches_the_scope` (rule 9 is inert until Q1); `a_renamed_file_touches_the_scope_at_any_similarity` and `a_deleted_file_does_not_touch_a_verified_finding` (superseded by R4 rule 4 and `--no-renames`); `an_untouched_finding_is_not_carried_and_keeps_its_disposition` and `a_passed_regression_check_is_a_carried_verified_record_at_the_new_head` (duplicates of the enforcer and of the carried-and-verified test); `obsolete_never_reads_as_resolved_or_verified` (duplicate of `obsolete_reads_exempt_never_current`); `a_decision_on_a_carried_copy_after_close_is_refused` (covered by `an_event_after_close_is_refused`); `a_finding_on_a_file_absent_at_its_candidate_is_path_gone_at_the_next_head_change` (duplicate of `a_path_absent_at_from_and_absent_at_to_is_path_gone`); `a_base_change_starts_a_new_lineage` (duplicate of `a_carried_finding_with_another_base_is_refused`).

### R10. Readiness

S4 cleared by the advisor 2026-12-25 for the readiness review, which still has to run. Only after it does the owner get the table (the S4 gate). The rule needs no new `FindingState`, event kind or payload change. Q2 is answered by O8. The one owner-values question is R2 Lines, decided by the council in the owner's absence (A now, B as a later slice); the owner may overturn it. Round 7: the owner also sees four costs with the table (below). If the owner picks B, S4 is not ready until the line map is specified and reviewed.

**Costs the owner sees with the table (round 7, 2026-12-25; council seats, provisional).** Each is a consequence of R2 to R6 as written. None is a new rule, and the owner may answer any of them differently.

1. **A rename obsoletes `Open` findings too, and ends regression detection (R4 rule 4, R5 and R6 case 2; Fable).** Under `--no-renames` a renamed file reads `Deleted` plus `Added`. Every finding on the old path is carried to `Obsolete`, for every state. So an unresolved `Open` finding leaves the count: it reads `Exempt` at the new head and returns only if the reviewer raises it again on the new path. If the new path's coverage is not `Reviewed`, nothing at the new head shows it. A `Fixed` or `VerifiedResolved` finding loses regression detection the same way. Its carried copy is `Obsolete`. A finding raised again on the new path has another fingerprint (O9 includes the file). A finding raised again against an `Obsolete` record is never a `Regression` (R5, R6). So the finding reads as a fresh `Open`, although the owner's sentence asks for regression detection when the verification scope changes. No seat asks for rename detection back (the advisor's experiment, Reviewer 3 in the advisor ruling above). S8 counts these findings, so the size of the cost is known.
2. **A rebase or a merge of the target branch carries no disposition (R6; Fable).** A base change starts a new lineage and carries nothing. After it no earlier disposition applies, human waivers and rejections included, although the change can be unrelated to every finding. The owner's sentence says that unrelated changes preserve the disposition. The reviewer raised this and it was upheld ("a base change unlinks every finding", Reviewer 6 in the advisor ruling above). S4 does not solve it: a carry across bases needs a map of the same kind as B.
3. **A re-review can verify a finding that a human rejected or waived (R6 case 3; Fable).** Case 3 has no limit on the state. A touched `RejectedWithReason` or `Waived` finding that a complete re-review does not raise again is carried and becomes `VerifiedResolved`, and no human is asked. The old record keeps the rejection or waiver and its reason. Before round 7 the named test ran for `Open`, `Fixed` and `VerifiedResolved` only; it now runs for all five states (R9). The other choice: case 3 excludes the two human dispositions and they fall to case 4, where a human decides again. One seat voted on this (Fable, for the rule as written). The other two confirmed R6 and did not name these two states.
4. **A workspace dependency change touches no crate finding (R4 rule 8; Opus).** Only the nearest manifest touches (owner, 2026-12-25). In a Cargo workspace the nearest manifest above a crate file is `crates/<x>/Cargo.toml`. A version change in the root `Cargo.toml` under `[workspace.dependencies]` is in a farther manifest, and a lockfile never touches. So in this repository a dependency upgrade normally leaves every finding `Untouched` until Q1 lands. An ecosystem outside the closed manifest list (for example `requirements.txt`, `pom.xml` or `Gemfile`) has no dependency scope at all.
