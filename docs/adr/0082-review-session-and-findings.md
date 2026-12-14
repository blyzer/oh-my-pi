# 0082. A review session is a recorded object, kept apart from verification

Status: proposed (three options compared; the owner answered the questions on 2026-12-12 and the answers are recorded below; S0 recorded, S1 and later not started)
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
- A Rust port of the ompv1 shapes that the OQ-17 comparison and ADR 0053's context do not name: `crates/tools/src/review.rs` has `FindingPriority` P0 to P3 (`:25-34`), `FindingDetails` with the same seven fields as ompv1's `ReviewFinding` (`:59-74`), `ReviewVerdict` and `OverallCorrectness` (`:78-98`), `parse_finding_details`, `parse_review_verdict` and `verdict_summary` (`:116-164`); `pub mod review;` at `crates/tools/src/lib.rs:93`. The reviewer role prompt emits that shape (`crates/agent/prompts/roles/reviewer.md:9,112-123`). A search of the whole tree on `origin/omp2` (docs excluded) for these identifiers and for `omp_tools::review` finds no use outside `review.rs`. The shape exists and nothing consumes it.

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

## Status in omp

Status: S0 recorded (the owner's answers of 2026-12-12 are in this record). S1 landed in `136895ba87`. S2 landed on 2026-12-14 in `7f354911df` (on `omp2` at `6b91b09186`); its open defaults O1 (disposition values `Undecided | Decided(accept|revise|publish)`) and O3 (`baseline` and `candidate` kept as fields checked against `target`) were accepted by the owner on 2026-12-14. S3 to S9 stay not started; B1 to B9 are answered (2026-12-12) and the follow-ups they name remain. The implementation gate is satisfied for S0 only. An implementation-readiness review (`egm-implementation-readiness`) must run on this amended ADR before any implementation; it has not run.
- No `ReviewSession`, disposition, coverage or finding-source type exists in `crates/` or `extensions/` on `origin/omp2` at `98b29b390b` (searched for `ReviewSession`, `ReviewIR`, `ReviewCoverage`, `ReviewDisposition`; none found outside docs).
- Existing and unconsumed: `crates/tools/src/review.rs` (finding, priority and verdict types). Existing and producing findings: `extensions/pr-review`.
- Unverified: whether `pr-review` can persist typed state, and the rest of `device.py`.

S3 landed in code on 2026-12-14 in `ec76198fa8` (branch `feat/adr0082-s3-journal-kinds`, not merged). It adds the six `review.*@1` kinds to the run journal vocabulary and one `RunRecord::Review(ReviewEvent)` variant. `ReviewEvent` and its payloads live in `omp-review`; the kind names and encoding live in `omp-journal`. No producer or fold yet (S4 to S6). The owner answer G8 above names three kinds; tech-lead call 2 in the readiness review (six kinds at revision 1, approved with the S3 go-ahead on 2026-12-14) widens that to six, and S3 implements six. G8 is kept as answered. `RunRecord` no longer derives `Eq`, because the S2 `Finding` holds an `f64`. Open: `ReviewEvent` trips clippy `large_enum_variant` (at least 440 bytes; the S2 `Finding` is the fat field), and the fix needs an owner or tech-lead decision.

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
   **Answered 2026-12-12 (owner) (G6):** the reviewer sets `Open`. A human or the approval step sets `Fixed`, `RejectedWithReason` (a reason is required) or `Waived`. `Obsolete` is set automatically when the head revision changes. `VerifiedResolved` needs a re-review that finds the finding gone. Disposition is per session and publication stays per finding (G5); neither is a permission decision.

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
- **G6. Lifecycle.** The reviewer sets `Open`. A human or the approval step sets `Fixed`, `RejectedWithReason` (a reason is required) or `Waived`. `Obsolete` is set automatically when the head revision changes. `VerifiedResolved` needs a re-review that finds the finding gone.
- **G7. Coverage.** The unit is the file. Reviewed means a verdict was returned for the file. Skipped means the file was cut off by the 24,000-byte diff preview. (Refined by B3 below, which governs.)
- **G8. Journal.** ADW journal kinds `review.session.opened`, `review.finding.recorded` and `review.session.closed`, revision 1, registered in `runlog::vocabulary()` (`crates/journal/src/runlog.rs` lines 40-46, where the current run kinds are registered).
- **G9. Provenance.** The source is an enum: `Human { handle }` or `Agent { reviewer, model }`. Only the necessary fields (refined by B9 below, which governs). The reviewer identity is carried only here, by `Agent { reviewer, model }`; the finding has no separate `reviewer` field (resolved by the owner 2026-12-12; see G2).
- **G10. Review approval and authorization.** A new review-approval type (accept, revise, publish) is separate from the permission `ApprovalDecision`. Publication authorization is also separate: `accept` does NOT authorize publishing, merging, or bypassing verification. Only `publish` authorizes publication. A review never replaces a gate or the judge (ADR 0053 D1).
- **G11. Device schema.** The `pr-review` device moves to `review@2` with the new schema. `review@1` stays readable and replayable for old journals. Historical data that a `review@1` record does not hold (source, target, category, coverage, disposition) stays explicitly unknown on read. It is never defaulted to a value such as `Open`, an empty coverage, or an agent source.

### Planned tests (S1 and later; none written)

- **Compatibility.** A recorded `review@1` journal replays under the new code and yields the same findings, with the fields it lacks reported as unknown.
- **Persistence.** A session, its findings and its coverage written as the three journal kinds read back equal after a restart and under replay.
- **Separation of authorizations.** An `accept` does not authorize `publish`, merging, or skipping verification; only a `publish` approval does. The review-approval type does not convert to or from the permission `ApprovalDecision`.


### Slice S1: move the shared review types into `omp-review` (landed in `136895ba87`)

Move the Rust review types into a new pure leaf crate `crates/review` (`omp-review`), per owner answer G1. No I/O and no vendor names in the crate. Behaviour does not change.

- **Moved (one owned serde definition each, no second copy):** `FindingPriority`, `FindingDetails`, `ReviewVerdict`, `OverallCorrectness`, and their functions `normalize_finding_priority`, `parse_finding_details`, `parse_review_verdict` and `verdict_summary`, with the private helpers they use. This is the whole of `crates/tools/src/review.rs` (181 lines at `98b29b390b`).
- **Files:**
  - `crates/review/Cargo.toml` (new): workspace package fields and lints as in `crates/forge/Cargo.toml`; dependencies `omp-core`, `serde`, `serde_json`, `strum` only.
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
- **B8. Lifecycle transitions.** Answered 2026-12-12 (owner): the legal transitions are defined and tested before implementation. A head change invalidates current applicability; historical findings are preserved and need explicit revalidation before being carried forward. `Obsolete` never means resolved or verified. This refines G6.
- **B9. Agent source.** Answered 2026-12-12 (owner): the `Agent` source holds the review area name (the `pr-review` `config.area`) as a separate field, plus a stable reviewer or agent identity, the subagent invocation identity and model metadata where available. An area name alone does not identify who produced a finding. This refines G9; the finding still has no `reviewer` field.

Added planned tests (none written): the B1 replay, invalid-transition and duplicate-event tests; the three B6 authorization tests; and a B8 table test of every legal and illegal lifecycle transition.

S2 (types) landed in `7f354911df`. Slices S3 to S9 (journal kinds; fold and persistence; compatibility; coverage producer; review-approval type; lifecycle operations; non-ADW store) stay not started. Their open items are now the follow-ups the answers name: the S3 kind names and payload fields (B1), the B6 entry points and wire contract, the B8 transition table, and standalone storage (B2, S9). S1 landed in `136895ba87` (`omp-review` added; `omp_tools::review` re-exports the moved items).

## References

ADR 0053 (independent verdicts; `VerificationIR` section, 2026-12-03); ADR 0079 (`CodeQueryResult` and OQ-17 O1); ADR 0049 (tiered integration); ADR 0036 (Python for extensions); ADR 0051 (ADW run journal); [`docs/research/oq-17-ir-comparison.md`](../research/oq-17-ir-comparison.md); [`docs/parked/2026-10-06-p14-p16-architecture-notes.md`](../parked/2026-10-06-p14-p16-architecture-notes.md); `crates/tools/src/review.rs`; `extensions/pr-review/`; `crates/journal/src/kind.rs`.
