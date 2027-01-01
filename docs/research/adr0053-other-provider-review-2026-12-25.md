# Override readiness review

**Reviewer model/provider:** OpenAI ChatGPT. The precise model family and model ID are not available to me; I cannot verify them.

## Verdict: NOT-READY

The per-case override cannot be implemented from OV-1–OV-9 without choosing additional rules. This is a specification review, not authorization to build: RF-10 option A remains in force and OV-9's preconditions are unmet, so approval honoring, the override halt and override settles are not built under the current decision. Even after those gates are lifted, the contradictions and security-model gaps below need resolution. Severity describes the specification and proposed future path, not a claim of an exploitable deployed override.

All citations below refer to `docs/adr/0053-independent-verdicts.md` as reviewed. Proposed fixes are recommendations, not owner decisions.

## P0

### P0-1 — Journal authorship can forge an apparently authorized settle

- **Evidence:** line 1297: “anyone who can append to the journal can read the entry id and the stored line and compute the same digest, and the same writer can append an override settle that copies a real approval row's `approval_digest`”; line 1295: “A fourth check, that the settle's copied fields equal the `Rejected` settle's, is not added”; line 1297: “Only the write isolation of OV-9 … keeps a forged acceptance out”.
- **Problem:** Neither SHA-256 digest authenticates the writer. The rejection digest binds entry ID and data, not kind or journal identity; the approval digest binds the row, not the actual appended settle. A writer with journal access and read access to a real row can copy its digest, append a fraudulent override, and alter copied judge/evidence fields; replay checks 1–3 do not compare them. A writable journal can also contain a fabricated rejection/halt before approval. OV-9 recognizes isolation is needed but leaves its design and executor coverage unresolved; a path check or advisory lock is not authentication. This is conditional on adversarial write access, not a SHA-256 break.
- **Concrete text fix:** Make a separately reviewed trust boundary a release prerequisite: identify the only principals/processes allowed to create, append, truncate and replace run journals and approval files, including delegated executors, their parent directories, symlinks, and atomic operations; enforce it at every launch and recovery path. Bind and verify all settled fields against the original rejection and the approved row, including `approver`, scope, justification and the record's `approval_digest`; reject fabricated/mismatched pairs. Specify how replay recognizes an authorized append, including after `RunDone`, and add adversarial append, replacement, truncation, cross-run and copied-row tests. Do not claim a hash or a signature alone supplies write isolation. Resolve the open fourth-check decision at lines 1745–1747 explicitly.

## P1

### P1-1 — `require_independent` can be bypassed by the claim-only path

- **Evidence:** line 701: “`require_independent` is satisfied only by a recorded value of independent. `false`, `unknown`, and an absent record all reject.” Line 718: “A producing phase is accepted on its completion claim alone … only when it declares no criteria and no required gates, the workflow sets `accept_on_claim`, and OD-2 honors it”. Line 655: “`judge` is … absent when no judge turn ran”.
- **Problem:** The claim-only conditions do not exclude `require_independent`, or require a judge. A phase with no criteria or required gates, both flags, and an honored OD-2 row can be `Accepted` on a claim without an independent verdict, contrary to D5-G7. OV-7 excludes overrides, not claim-only acceptance; verified-input filtering does not prevent the phase itself being accepted. This is a cross-cutting ADR defect, not a necessary consequence of the owner-confirmed override answer.
- **Concrete text fix:** State that `require_independent` applies before every acceptance basis: absent/unknown/false independence cannot accept, including claim-only and gate-only paths. Define whether such definitions fail to load or settle rejected with `independence-required`, and test both `accept_on_claim` plus `require_independent` and the gate-only case. Obtain a decision if the intended policy differs.

### P1-2 — Contents-retention tests contradict the confirmed rule

- **Evidence:** line 1372: “after `RunDone` … The claim blob that the bundle names is gone after the grace (its contents are not promised).” Line 1378: “for as long as the run journal holds the settle that names the bundle.” Line 1285: “for an attempt whose rejection ends in the `awaiting-override` halt … as long as the run journal holds the settle”.
- **Problem:** A formerly waiting run may reach `RunDone` while the journal still holds its rejection. For that case the two tests demand both deletion and retention. The line 1378 non-paused case also says blobs “are gone”, whereas the rule only declines to promise their retention; shared/referenced content may legitimately remain.
- **Concrete text fix:** In line 1372 expressly use a judged attempt that never paused and an otherwise unreferenced claim blob, or assert only the bundle survives. In line 1378 require waiting-attempt content to remain after `RunDone` as long as the journal holds its settle; for non-paused content assert no retention guarantee, with a separate isolated garbage-collection fixture if deletion is tested. D6 must specify the actual rooting mechanism before implementation.

### P1-3 — Named states and approval artifacts lack a buildable release design

- **Evidence:** line 1244: “While that set is undefined, no approver passes”; “Recording the executor identity on `PhaseDispatch` is part of the RF-10 answer, and its kind revision is decided with it”. Line 1285: “The mechanism is NOT specified”; line 1759: “The security-gate source (D5-G10): OPEN (no council answer).”
- **Problem:** The identity/principal set and its persistence, mandatory security-gate source, and contents-rooting protocol are prerequisites, not implementation details to infer. A reviewer cannot determine whether the security boundary or eligibility is met. The new approval TOML has an example, but its complete top-level schema and handling of unknown/duplicate fields and canonical serialization across readers/writers are not specified by that example; `Row` JSON depends on the referenced canonical JSON definition and interoperability of string encoding.
- **Concrete text fix:** Keep OV-9 closed until RF-10 defines authenticated principal acquisition, dispatch identity schema/version, principal equivalence, storage and protected journal authority; D5 defines the security-gate source and fail-closed no-policy case; D6 specifies durable rooting and GC/append crash concurrency. Specify complete TOML schema, unknown/duplicate-key policy and canonical JSON byte encoding, plus independent golden vectors and cross-version compatibility tests. Mark these as owner/design decisions rather than selecting them silently.

### P1-4 — Check order is self-overlapping, so failure names are not deterministic

- **Evidence:** line 1217: “Checks run, and are named, in this order: `rows` … `digest`, `items` (with the failed item number), `not-terminal`, `bundle-missing`, `bundle-digest`, `gate`, `workspace-moved`”. Line 1198: “item 4 from the bundle's `gate` (after the load and digest check …)” and “item 7 by the scratch replay”; line 1368: “a failing gate summary names gate.”
- **Problem:** `items` includes item 4, which needs bundle load and verification, and item 7, whose terminality is also checked as `not-terminal`. The purported later `bundle-missing`, `bundle-digest`, `gate`, and `not-terminal` checks overlap prerequisites or failures of the earlier `items`. A missing blob, failed gate or nonterminal route can therefore receive different first-failure names depending on implementation, contradicting the tests.
- **Concrete text fix:** Specify a single ordered algorithm with disjoint predicates and prerequisite handling: e.g. scope/row/digest, record-only item checks, scratch terminal check, load, size/hash, gate/item 4, workspace, candidate replay, size. Explicitly assign each failure to exactly one name and state item-number ordering. Amend tests for every overlapping pair, including missing bundle plus item 4, failing gate plus items, and nonterminal item 7.

### P1-5 — Approve, revoke and resume have an unspecified race

- **Evidence:** line 1223: “the same `RunLog` held from `open` until the append”; line 1225: approval store has “its own lock”; line 1248: “A revoke command removes the rows of an attempt that has no override settle … under the lock of the override-approvals file.”
- **Problem:** No shared lock order, atomic read/validate/append protocol, or post-read revalidation is stated. Revoke can observe no settle and remove a row while resume has already read it and is about to append, leaving an incomplete run that fails replay. Approve and revoke also need a stable journal check. Per-file locks do not alone resolve a cross-file race.
- **Concrete text fix:** Define a universal lock order and transaction boundary covering journal tail, approval lookup, candidate validation and append, plus revoke's no-settle check and row rewrite; define crash and durable-write semantics. Add deterministic interleavings for resume versus revoke, two resumes and approve versus decline, including restart after each durable write.

### P1-6 — Approval digest cannot be recomputed from the specified settle

- **Evidence:** line 1285: “`Row` is a struct with the ten fields of the TOML block in OV-2, in that order.” Line 1402: “`approval_digest` can be recomputed from the settle.” Lines 1270–1282 define `OverrideRecord`, whose scope contains workspace, workflow, definition digest, run, phase and attempt, alongside approver, granted_at, rejected-settle digest and justification.
- **Problem:** Although the listed values may be recoverable by reconstructing a row from nested fields, the ADR never specifies that reconstruction, mapping/order, or whether replay must compare those values against the row. A test comparing a stored digest against a digest taken from the same fixture can pass while the actual mapping is wrong. Check 3 merely finds a row with the stored digest; it does not bind all copied fields to that row.
- **Concrete text fix:** Define the exact mapping from each of the ten `Row` fields to settle fields, canonical bytes and comparison semantics; require reconstructed row digest to equal `approval_digest`, and require the live row, when required, to match that reconstructed row field-for-field. Golden tests must use independently calculated constants, mutate every field individually, and exercise an actual replay, not hash a value against itself.

### P1-7 — First post-append replay and completed-run replay have a trust discontinuity

- **Evidence:** line 1291: “At every replay of a journal that has no `RunDone`, the host also checks these three things.” Line 1407: “After `RunDone` the journal is reported without a replay.” Line 1223: unlocked read serves “the `RunDone` shortcut”.
- **Problem:** A forged or tampered completed journal can bypass the row-based replay checks entirely on the reporting path. The ADR says row deletion after completion is allowed, but does not specify an independently authenticated finalization record or what completed-journal validation is required. Isolation could make this acceptable only under a defined threat model; currently the design is absent.
- **Concrete text fix:** Specify whether completed journals are trusted immutable host-owned records and enforce that property, or define a durable verifiable finalization binding all override records and required provenance without a live row. Validate the completed journal before displaying acceptance, specify corruption behavior, and test a forged `RunDone`, modified override, deleted row and rollback. Do not assert that the row digest by itself authenticates historical approval.

## P2

### P2-1 — GC test can pass without exercising the promised re-put

- **Evidence:** line 1374: “a collection pass before the settle append, does not remove the bundle, because the put or re-put comes immediately before the append”.
- **Problem:** A collection pass can happen before the re-put and delete the old blob; the test may still pass if it observes only the later re-put or a blob inside its grace period. Conversely it can demand survival before the specified refresh. It does not pin refresh ordering or the concurrent collection window.
- **Concrete text fix:** Use a fake clock and synchronization barriers: age the initial blob past grace, allow its collection, observe the re-put immediately before append, run collection at controlled points and assert bytes exist and hash correctly after successful append and after restart. Define locking/rooting guarantees if collection may run between re-put and append.

### P2-2 — Alternatives table makes an incorrect flag argument

- **Evidence:** line 1467: “the flag and the override never meet on one phase”; compare line 722: “When criteria exist, `accept_on_claim` never skips this turn” and line 1317: override flag “not required”.
- **Problem:** A phase can set the flag and also declare criteria; the flag then has no claim-only effect, but the phase can still be overridden. “Never meet” asserts configuration impossibility instead of describing mutually exclusive acceptance paths. The same reasoning appears at line 1756.
- **Concrete text fix:** Replace both occurrences with: “Claim-only acceptance and an override cannot be the disposition of the same attempt; a phase may still set `accept_on_claim` and declare criteria, in which case the flag does not bypass the judge.” Preserve the owner's confirmed no-flag requirement.

### P2-3 — A test promises a `not-terminal` result for an item-7 failure without resolving precedence

- **Evidence:** line 1370: “resume appends nothing, and `RunExit.reason` names `not-terminal`”; line 1191: “A rejection that `on_reject` retried or corrected is not eligible”; line 1217 puts `items` before `not-terminal`.
- **Problem:** The fixture fails item 7 as well as terminality. A literal implementation naming the first failed item returns `items` rather than `not-terminal`; the test cannot unambiguously guide implementation. This is an instance of P1-4, but deserves its own regression fixture.
- **Concrete text fix:** Assign nonterminal routing exclusively to `not-terminal`, or change the asserted error to the chosen item-7 error; explicitly cover both a real retry and a forged halt after that retry. Make the chosen rule agree with the full precedence table.

### P2-4 — Historical provisional and hypothetical wording can read as owner decisions

- **Evidence:** line 1696: “The council majority is in the text: the completion claim is kept … and `accept_on_claim` is dropped”; line 1759 attributes to Fable “the owner confirms that this reading matches the phrase”. Line 1177: “Nothing marked either way is an owner decision.”
- **Problem:** The first sentence describes an earlier vote without immediately distinguishing the later confirmed no-nonempty-claim rule; the second can be mistaken for an actual gate-source confirmation, although that paragraph says OPEN. The last sentence can be read as saying neither label marks an owner decision; presumably it means text marked with neither label. The ADR also contains other independently owner-decided rules. These are wording hazards, not evidence of an actual gate-source decision.
- **Concrete text fix:** Mark the earlier O3 account “historical; superseded on the non-empty-claim point by round 4 and the owner's confirmation.” Quote Fable as a proposed reading requiring future owner confirmation, not “the owner confirms”. Change line 1177 to “Unlabelled override-mechanism choices are not thereby owner decisions; other expressly recorded owner decisions remain in force.”

### P2-5 — Completion status in the OV-5 table omits a relevant distinction

- **Evidence:** line 1308: override judge decision “`reject` or `needs_human`”; line 1311: claim-only `verdict` “`accept` with `criteria` absent”. Line 1326: “A phase that sets `require_independent` asks for an independent accept”.
- **Problem:** The table correctly says claim acceptance is not verified (line 1320) but does not say whether `require_independent` rules it out. Read alone it presents claim-only acceptance as available without an independent judge even for such a phase. This reinforces P1-1.
- **Concrete text fix:** Add a `require_independent` row showing that claim-only and override cannot satisfy it, subject to the owner resolving P1-1, and link to the authoritative D5 rule and negative test.

## OWNER-CONFIRMED audit

I searched every occurrence of the literal `OWNER-CONFIRMED` in the file, including unparenthesized occurrences. Substantive uses map to the three requested points:

- **`accept_on_claim`, no OD-2 row and no extra non-empty-claim item:** lines 697, 1194, 1316–1317, 1354–1355, 1505, 1696 and 1756. The answer agrees with the recorded council answer; a bundle still contains a claim field, which can have zero size. The phrase “Completion claim … no item of its own” at 1316 should not be read as “no claim field exists”.
- **RF-10 option B:** lines 1330, 1332, 1429, 1506, 1699 and 1757. These carry the answer that option A remains and B does not release this path; a future explicit owner decision could change that, not an automatic release.
- **Contents behind evidence:** lines 1285, 1336, 1378, 1435, 1507, 1711 and 1758. These confirm retention for an attempt that waits, not a retention mechanism or a rule for every judged settle. The contradictory test at 1372 is a text/label disagreement (P1-2).
- **Summaries and label definitions:** lines 60, 1177, 1596, 1623, 1694 and 1752 describe the three labels and the open fourth point, not a fourth confirmed decision. The label-definition wording at 1177 nevertheless needs the correction in P2-4.

The security-gate source is explicitly OPEN at lines 1188, 1435, 1508, 1694 and 1759; the attributed hypothetical at 1759 can misleadingly sound decided (P2-4), but I found no `OWNER-CONFIRMED` label applied to it. The answer table at 1505–1508 agrees on the three substantive answers and leaves that source open. The alternatives' claim that flag and override “never meet” (1467, 1756) overstates the reasoning behind the confirmed answer, not the answer itself. The test at 1372 conflicts with confirmed retention after a waiting run completes. I do not find a fourth mislabeled point.

## Limits of verification

I reviewed the requested headings and surrounding ADR text, searched all literal owner-confirmed labels and relevant claim/independence passages, and checked the document's own tests, alternatives and review notes. I did not execute an implementation, test the filesystem/security model, trace every executor launch, verify all referenced Rust code or prove every possible ADR cross-reference consistent. I did not independently verify the owner's statement outside this file; the user supplied its intended interpretation and the ADR records it. I cannot establish the exact model ID from the runtime information available to me. The proposed fixes, particularly the security architecture and gate source, require design and owner decisions.
