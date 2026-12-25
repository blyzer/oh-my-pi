> Advisor ruling on the ADR 0082 S4 council draft, 2026-12-25 (provisional, under the owner's delegation; not an owner decision). Kept verbatim so the S4 redraft can use its replacement text for R2 and R4 to R10. Recorded in ADR 0082, section "Provisional answers: S4 council draft and advisor ruling (EGM council, judge, reviewer and advisor, 2026-12-25; not owner-reviewed)".

# Advisor ruling: ADR 0082 S4 dependency-aware invalidation (2026-12-25)

Inputs: council `/tmp/egm/Egm82S4.md`; judge `agent://Judge82` (saved `/tmp/egm/rv/Judge82.out.txt`); reviewer `agent://Review82` (saved `/tmp/egm/rv/Review82.out.txt`); ADR 0082 hunks at lines 252-427 of `/tmp/egm/council-edits.patch`. Tree at `e8d2580881`; `crates/review` is unchanged since `a5be0ffff5`. Nothing in the repository was edited.

## Verdict

Both `incorrect` verdicts stand. Do not apply the ADR 0082 hunks, or the ADR 0082 lines of the STATUS.md and TASKS.md hunks, as written. The skeleton is sound and should be kept: history is immutable (R1), applicability is derived and never stored (R5), the touch test runs from the finding's own revision to the new head (R3), and revalidation is a new record in a successor session (R6). The guards, the path handling and the exits are wrong or missing.

## What I checked

| Claim | Result | Evidence |
| --- | --- | --- |
| No fold exists | Confirmed | `git ls-files crates/review` has no `fold.rs`, `transition.rs` or `scope.rs`; `crates/driver/src/adw/review.rs` is not tracked; no `fn fold`, `can_become`, `TargetMismatch` or `BindingMismatch` anywhere under `crates/review`. The refusal rules are ADR 0082 lines 279-280 only. Every event does carry a `binding` (`event.rs:75`, `:86`, `:101`, `:112`, `:123`). |
| `StateSetter` is in no recorded data | Confirmed | Only `finding.rs` (18 uses) and the `lib.rs` re-export; no `head_change` or `HeadChange` elsewhere under `crates/`. |
| The rename is not free | Confirmed | `g6_names_who_sets_each_state` (`finding.rs:381`), `obsolete_is_set_by_a_head_change_and_never_by_a_re_review` (`:396`), `setter_names_are_stable` (`:403-408`, pins `head_change`), the doc at `:189`, and `crates/review/README.md:30-33`. |
| Fingerprint is exact | Confirmed | `finding.rs:209-215`: "compared exactly, so any normalization is a decision for the slice that matches". |
| Coverage has no entry for a file outside the diff | Confirmed | `coverage.rs:71-80`: one entry per file in scope; ADR 0082 line 186 (B3) and line 437. |
| Move plus rewrite reads as delete plus add | Confirmed by experiment (git 2.56.0) | `git diff --find-renames -U0 --name-status`: `D src/a.rs`, `A src/b.rs` for a moved file with 70% of its lines rewritten; `-M10%` reports `R026`. |
| Git skips rename detection silently | Confirmed by experiment | With `diff.renameLimit=2` and six edited renames: exit 0, six `D` plus six `A`, and only a stderr warning ("exhaustive rename detection was skipped due to too many files"). |
| G6, council A7 and A12 text is left stale | Confirmed | ADR 0082 lines 121 and 146 (G6), line 443 (council), lines 374-381 (S8 intro and rows). |
| Session baseline can be unknown | Confirmed | `session.rs:76`: `baseline: Recorded<Revision>`. |

## Rulings on the 14 findings

Judge:

1. **False code claim (P2): upheld.** Split "What the code gives the rule" into "what the code has" and "what the S4 draft specifies (not built)". The conclusion survives: under ADR lines 279-280 the old `HeadChange` row could not be recorded.
2. **Deleted `VerifiedResolved` is untouched (P1): upheld, and it does not need the owner.** The owner's words decide it: deleting the file is the largest change a verification scope can have. A deleted path touches every state.
3. **Root manifest touches everything (P1): upheld as an inconsistency.** The draft argues against whole-package scope in Q1 and then adopts something close to it in R4 rule 10. The owner's two clauses pull apart here, so this is an owner question (O1 below).
4. **Anchor left out of the touch test (P3): wording only.** "Its file, anchor and any dependencies it names" is the relaying agent's gloss at ADR line 458, not the owner's quoted words at line 456. Keeping the anchor for matching only is defensible. R2 must say it departs from line 458.

Reviewer:

1. **No predecessor guard (P1): upheld.** Guards C and V never require that an earlier record exists. Add guard P.
2. **Exact-anchor matching verifies a re-raised finding as gone (P1): upheld.** This is the most serious defect, because `VerifiedResolved` is what S7 trusts. Widen guard V.
3. **Deleted `VerifiedResolved` plus rename limits (P1): upheld**, same as judge 2. The council's word "cautious" for this call is wrong; it is the least cautious choice.
4. **A file reverted to base content can never be revalidated (P2): upheld; different remedy.** The reviewer proposes "reviewed-gone". Nothing was reviewed, so `VerifiedResolved` would overclaim. The finding no longer applies to the change: that is `Obsolete`.
5. **Rule order, unknown targets, `Added` (P2): upheld.**
6. **A carried copy keeps the old target, so a human decision on it re-reads as stale (P2): upheld.** Also upheld: journal order is not ancestry; a base change unlinks every finding; two records with one fingerprint have no defined governor.
7. **Stale S8, G6 and council text (P2): upheld.**
8. **Rename edits under-listed (P2): upheld.**
9. **Test gaps (P3): upheld.** The missing test that matters most is "a change in another file leaves the scope untouched".
10. **Smaller points (P3): upheld.** `Obsolete` must not read as `Current`; guard C must refuse when the session baseline is unknown.

## Three things neither caught

- **N1. A renamed file is a dead end.** R4 rule 6 touches the scope, but R6 looks up coverage and the fingerprint by the old path. The successor's coverage and any re-raised finding use the new path. The finding can never be matched, verified or made obsolete.
- **N2. A re-raise on an untouched `Fixed` or `VerifiedResolved` finding is swallowed.** R6's last bullet records nothing for any untouched finding the reviewer raises again. That is right for `RejectedWithReason` and `Waived` (a human decided). For `Fixed` and `VerifiedResolved` it discards the reviewer's statement that the problem is present at this head.
- **N3. The predecessor guard needs the predecessor in the same fold input.** The S9 council proposal (`reviews/<session-id>.journal`, ADR line 444) gives each standalone session its own journal, so no carried record could ever be accepted there. S9 must say how a successor reads its predecessors.

## Replacement rule text (where the fix is determinate)

- **R2 revision and lines.** The scope revision of any record is the candidate of the session that holds it. The line range applies only to a fresh record (its `target.head` equals that candidate) with `1 <= line_start <= line_end`; a carried record has whole-file scope. `target` stays the link and the reference for the line numbers (O8), nothing more. This removes the special case for `VerifiedResolved` and fixes reviewer 6.
- **R4 order.** (0) `Obsolete` is exempt. (1) An unknown revision is `Touched(Unknown)`, always: no change set can be asked for. (2) `from != scope.revision` is `RevisionMismatch`. (3) `Incomplete` is `Touched(Incomplete)`. (4) The path does not exist at the new head is `Touched(PathGone)`, for every state. (5) `TypeChanged`, `Binary` and `ModeOnly` are `Touched(Content)`. (6) and (7) whole-file and line-range rules as drafted. (8) Manifests per O1. (9) Named dependencies. `Added` for the scope's own path cannot happen and is `Incomplete`.
- **Recommended: drop rename detection.** Treat "the path is gone at the new head" as one condition, whether git calls it deleted or renamed, and produce the change set with `--no-renames`. The rule then no longer depends on git's 50% threshold or `diff.renameLimit`. Cost: a disposition does not follow a rename. If the problem persists, the reviewer raises it under the new path and a human decides again. This closes judge 2, reviewer 3 and N1 together.
- **R5.** `Obsolete` reads `Exempt`, not `Current`. The governing record for head H is the one in the session whose candidate is H, when one exists; otherwise the latest in journal order. An anchorless finding governs only itself.
- **R6.** For a touched governing record F: (a) re-raised with F's fingerprint: a new `Open`; a regression when F was `VerifiedResolved` or `Fixed`. (b) Not raised, coverage of F's file is `Reviewed`, and no live finding in the successor has the same file and category: carry, then `Open` to `VerifiedResolved`. (c) F's path is gone at the new head, or the file is no longer in the base to new-head diff: carry, then `Open` to `Obsolete`, for every state. (d) Otherwise nothing is recorded, and the exit is a human decision on a carried copy (B8: "explicit revalidation before being carried forward"). For an untouched F raised again: nothing new for `Open`, `RejectedWithReason` and `Waived`; a new `Open` for `Fixed` and `VerifiedResolved` (N2).
- **R7 guards.** P: an earlier session in the fold input with the same base holds a record equal in details, category, source, anchor and target. C: P, and the session's baseline is known. V: C, `Reviewed` coverage of `details.file_path` earlier in the same session, and no other finding in the session with the same file and category that is `Open`, `Fixed`, `RejectedWithReason` or `Waived` (any anchor). The 7 by 6 table keeps its 6 legal cells. Give the function signature: `can_become(&self, &to)` cannot express the new-record row or a guard.
- **State the limit.** The fold has no change set, so it cannot check that a carried finding was touched or that its path is gone. The S8 operation is the only enforcer, with a named S8 test. Closing this would need a recorded change set, which is a new payload and contradicts R10's "no payload change".
- **Stale text to mark in the same change.** G6 (lines 121, 146) and B8 (line 191): refined by the 2026-12-25 owner decision. Council section (line 443): A7 "except for head-change obsolescence" and A12 "demotes an unpublished approval" are superseded; under R1 nothing is written on a head change, and B6 already requires that a stale approval authorizes nothing at another revision. S8 intro, rows, gate and acceptance (lines 374-393). S4 header and gate (lines 268, 306). The reused test name with "36 pairs" (line 297).
- **R9 and R10.** Add the rename edits (three tests, the doc at `finding.rs:189`, README lines 30-33). Add the missing tests from reviewer 9. R10 must not say "ready": after the redraft the section goes back to the judge and the reviewer, then to the readiness review.
- **Limits to write down.** A base change (rebase, or the target branch merged in) starts a new lineage and carries nothing. N3.

## For the owner

- **O1. Which manifest changes touch a finding?** (a) None until findings name their dependencies. (b) Only the nearest manifest above the finding's file, and never a lockfile. (c) Every manifest above the file, including a root lockfile (the draft). Recommendation: (b). Under (c), most dependency bumps void every waiver, rejection and verification, which is close to the unconditional rule the owner replaced. Under (b), a version bump made only in the workspace root or the lockfile goes unnoticed until Q1 lands.
- **Q1 (unchanged).** Findings name their dependencies in a later payload revision.
- **The table.** Still the S4 gate. Ask only after the redraft passes the judge and the reviewer.

The council can settle the rest: dropping rename detection, N2, the human exit in R6 (d), the fold limit, and Q2 (carried records keep their `target`; O8 already answers it).

## Not checked

- The ADR 0053 hunks in the same patch file. The patch cannot be applied whole; the 0082, STATUS and TASKS hunks must be split out.
- Whether the S3 payloads are frozen at revision 1 (taken from the ADR text).
- No Rust was built or run. The only thing executed was the git experiment in a temporary repository, since removed.
