Route and model for this review: not exposed by the current harness; the earlier review’s reported route is not evidence of this review’s route.

# ADR 0053 per-case override: cold specification review

## Phase A

Scope: OV-1 through OV-9 and their named tests in `docs/adr/0053-independent-verdicts.md`, as committed at `18eb55ff9c`. This is a cold review; the earlier review's report and findings table were not consulted. Line references below are to that committed file. P0 denotes an authorization/integrity failure; P1 a material safety or implementation blocker; P2 a narrower specification or test defect. The current owner-confirmed option A does **not** release overrides; findings about enabled overrides concern the proposed future path, not a claim that it is currently enabled.

### A-01 - P0: A real approval row can be transplanted onto a forged override settle

**Evidence.** Line 1295: “A fourth check, that the settle's copied fields equal the `Rejected` settle's, is not added”; line 1297: “the same writer can append an override settle that copies a real approval row's `approval_digest` (the row file is readable by the same OS user, and checks 1 to 3 do not compare the settle's copied fields with the `Rejected` settle's” and “Only the write isolation of OV-9 (the run journal directory, the per-run bundle store and the override-approvals file, all under `<data>/adw`) keeps a forged acceptance out”. Line 1402 tests equality of copied fields for the normal writer, not replay rejection of altered fields.

**Problem.** Replay binds only the rejection digest and scope and checks that *some* row has the recorded approval digest; it does not bind the override's approver, justification, timestamp, overridden decision, evidence, judge, feedback or criteria to that row and rejection. If journal isolation is ever breached or a journal is imported/restored from an untrusted source, a real row can authorize a materially different acceptance and false audit trail. Even with isolation as a release gate, the specification supplies no replay defense against an internally malformed settle. Line 1337 requires isolation but line 1340 says no enforcement design exists; the risk must not be represented as already solved.

**Fix.** Specify that replay recomputes the row digest and compares every row-derived field to the exact row and every copied field to the exact rejected settle, with the override decision and eligibility checked too; reject any mismatch before folding, including in completed-journal verification. Add tamper tests for each field and for an unrelated genuine approval. Retain and independently verify the isolation gate; do not treat stronger replay alone as a replacement for it.

### A-02 - P1: Revoke and resume have no shared atomicity or lock order

**Evidence.** Line 1223: “The decision and the append sit in `resume_with` ... with the same `RunLog` held from `open` until the append.” Line 1248: “A revoke command removes the rows of an attempt that has no override settle ... under the lock of the override-approvals file. It is refused once the override settle exists for the attempt”. Line 1295: “A row that was deleted or rotated fails replay”.

**Problem.** The specified locks protect different files; no rule holds both while checking and mutating. Resume can read the row, revoke can observe no settle and delete it, and resume can then append the override. Revocation reports success despite an honored approval, and the unfinished run becomes unreplayable. Concurrent writer/revoke and partial or atomic file replacement also have no specified read synchronization or linearization point. Merely locking the journal for resume does not serialize the file mutation.

**Fix.** Define one global lock order covering the journal and approvals store, including approve, revoke, resume, decline and replay, and hold the necessary locks through check and append or replacement. Specify crash durability and recovery at the cross-file boundary. Add barrier-controlled races in both orderings and crash tests proving either revoke wins with no override or settle wins with revoke refused and the row retained.

### A-03 - P1: Principal authentication and binding to a particular approval are unspecified

**Evidence.** Line 1244: “`approver` is the authenticated operator principal, and a caller-supplied string does not count”; “The principals an executor can act as are the set that the RF-10 answer defines. While that set is undefined, no approver passes (fail closed).” Line 1385 requires that “An approver that is not an authenticated operator principal is refused at write; at read the host gives no override on such a row”. Line 1243: “The entry id is assigned at append, so no one can know the value before the settle exists”.

**Problem.** The ten row fields contain only an approver string, not an authentication event or proof; the text does not say how a later host distinguishes a row actually authorized by that principal from a hand-written row naming them, or how authentication is bound to the exact scope, rejection and justification. A post-append entry ID and hash are observable public data, not proof of a human approval or of when a row was created. File isolation can make the file a trusted channel, but its authors, trusted write entry points, identity source and protection against direct edits are not specified. This is distinct from the expressly acknowledged producer-self-approval risk in OV-9.

**Fix.** In the eventual RF-10 design specify the trusted authenticator, authority and provenance of the persisted authorization, binding to all canonical row fields, permitted file writers, and read-time verification including identity lifecycle. State explicitly whether direct human edits can ever grant authority; if not, reject them. Add tests for a forged principal, a copied authorization with changed fields, an executor impersonation attempt, and a precomputed or later-inserted row. Keep option A until the design and isolation are verified.

### A-04 - P1: The required check order cannot be executed as written

**Evidence.** Line 1217 specifies the order “`rows` ... `row-invalid` ... `digest`, `items` (with the failed item number), `not-terminal`, `bundle-missing`, `bundle-digest`, `gate`, `workspace-moved`, `replay`, `settle-too-large`”. Line 1198 says item 4 is decided “from the bundle's `gate` (after the load and digest check of the fourth bullet)”; line 1203 says “A missing or different bundle gives no override”. Line 1188 makes that gate result item 4. Line 1368 requires each failure to name the check and tests precedence for digest versus workspace movement.

**Problem.** `items` precedes `bundle-missing` and `bundle-digest`, but item 4 requires the loaded, digest-validated bundle. The listed `gate` check also duplicates item 4, with no rule choosing `items` versus `gate` for a failed gate. When several faults coexist, independent implementations can return different first failures, or access invalid/missing data. The current tests do not resolve these combinations.

**Fix.** Split eligibility into explicitly ordered checks with their data dependencies, load and validate the bundle before any bundle-dependent item, and assign one unambiguous error label to each condition. Specify precedence for simultaneously invalid row, item, bundle and gate; add table-driven combined-failure tests, including missing bundle plus item 4 and invalid bundle plus failed gate.

### A-05 - P1: Evidence retention has no buildable mechanism and conflicts with an unconditional test

**Evidence.** Line 1285: “the claim, diff and gate-receipt blobs that its bundle names are kept as long as the run journal holds the settle” for an attempt that waits, but “The mechanism is NOT specified ... and the rule is not buildable until it does”. Line 1336: “The contents behind the bundle's hashes (claim, diff, gate receipts) are not roots, and collection never reads inside a blob, so they are removed 5 minutes after they are written.” Line 1372's `bundle_a_settle_names_survives_collection_while_the_journal_holds_the_settle` says after `RunDone`, “The claim blob that the bundle names is gone after the grace (its contents are not promised).” Line 1378 instead requires the waiting attempt's blobs to survive “for as long as the run journal holds the settle that names the bundle”.

**Problem.** The owner confirmed contents retention, not a mechanism; a developer cannot implement it from the text. The line 1372 test has no exclusion for a run that previously waited and then reached `RunDone`, where line 1378 requires the opposite. Additionally, a halt appended after collection cannot resurrect already deleted contents; the protection and its race with GC need a defined start and atomicity.

**Fix.** Gate implementation on a specific D6 retention design, covering protection from blob creation through halt and for the full stated lifetime, concurrent collection, crash recovery and release. Scope line 1372 to an attempt that never waited, and add a waiting-then-completed test plus races around the grace boundary. Preserve the OWNER-CONFIRMED label for the requirement and mark the implementation choice open.

### A-06 - P1: Security-gate predicate is expressly open but the concrete test asserts an answer

**Evidence.** Line 1188: “OPEN, the security-gate source: D5-G10 says that source is open, and the council gave no answer ... OV-9 holds the path until the owner or the D5 reading names the source.” Line 1350's `item_4_reads_the_bundle_gate_summary` states “`gate` `None` passes only when the phase declares no `required_gates`.” Line 1338 requires D5-G10 to name the source; line 1435 defers the test “for a gate of that source”.

**Problem.** A missing `gate` and no `required_gates` does not establish absence of a mandatory security gate from an as-yet-unnamed source. The test's unconditional pass can encode the provisional Fable reading as settled owner policy; deferring only an additional source-specific test does not fix that expectation.

**Fix.** Mark the `None` pass expectation conditional on the eventual source decision, or defer it with the source-specific cases. Specify the authoritative policy snapshot, mandatory-gate enumeration, absent/unknown policy handling, and how that snapshot is bound to the rejected attempt; test no policy, unlisted security gate and changed policy. Until resolved, retain the OV-9 block and fail closed.

### A-07 - P1: Waiting-run and finished-run replay apply different authentication guarantees

**Evidence.** Line 1291: “At every replay of a journal that has no `RunDone`, the host also checks these three things”; line 1295 says the matching row is needed until `RunDone`. Line 1407: “After `RunDone` the journal is reported without a replay.” Line 1297 says checks 1 and 2 “do not authenticate” the settle, and the approvals file is readable by the same OS user.

**Problem.** Once a `RunDone` is present, the specified fast path reports an override without even the three unfinished-run checks. A malformed completed journal or a forged `RunDone` can therefore bypass the checks and produce an accepted/overridden report, even if the earlier rejected settle or claimed approval never matched. The spec does not distinguish a trusted host-produced completed journal from one read after corruption, import, or isolation failure. Deleting the row after completion also makes its prior presence impossible to verify from the currently specified store lookup.

**Fix.** Define the completed-journal trust boundary and a verification path that validates structure, bindings, and durable approval provenance before reporting an override. If rows may be removed, persist a verifiable authorization receipt or protected durable checkpoint before `RunDone`. Test forged `RunDone`, mismatched scope, changed copied fields and deleted approval in both completed and unfinished journals. Keep journal isolation as a separate requirement.

### A-08 - P2: A field required in output is not derivable on the size-refusal path

**Evidence.** Line 1285 says the writer itself sets `granted_at` from `Timestamp::now()`. Line 1247 requires the writer to refuse “a row whose override settle would be longer than the journal's data limit”. Line 1287: “The writer runs the same check on the settle that its row would produce, and refuses the row”. Line 1274 specifies `granted_at` copied from the row; line 1276 specifies `approval_digest` from that row.

**Problem.** Exact serialization size depends on the actual row, including the as-yet-assigned timestamp and its canonical encoding. The specification does not order timestamp creation, final row construction, digest computation, exact-size calculation and durable write, nor say whether a second timestamp can be sampled at write. Implementations that estimate or resample can disagree at the cap; this is particularly relevant to the exact-boundary test at line 1377.

**Fix.** Require one timestamp sample, construct and validate the exact immutable row, compute its digest and construct/serialize the exact settle from it, then commit that same row only if size is within the cap. Specify any journal-dependent values used in this calculation and lock their snapshot; test variable-length timestamp encodings and the cap boundary.

### A-09 - P2: Owner-confirmed principles and provisional mechanisms are easy to conflate

**Evidence.** Line 1328: “The second half of this rule is provisional ... the principle is confirmed ... The mechanism is open and belongs to the record that defines the state”. Yet the same line states “the operator's per-case approval is the only way the pause ends in `Accepted`”. Line 1342: “The owner's answers ... settle OV-7, OV-8, the per-case flow and the run mark” but “The mechanism is the council's provisional answer”. Line 1330 explicitly says “the owner's confirmations of 2026-12-25 release no code”.

**Problem.** The unconditional future-state statement reads as a finalized design decision, although the location of the pause and the possibility of a new judge decision are explicitly open in the same paragraph. Likewise “settle ... the per-case flow” can be read to confirm implementation details that the next sentence says remain provisional. An implementer cannot determine the exact future `NeedsHuman` transition or infer release authorization from the owner label.

**Fix.** Separate confirmed invariant, provisional candidate behavior, and open future-state questions into individually labeled sentences; explicitly allow a separately specified new judge decision where appropriate without presenting it as an override. State that the owner confirmed the principle, not the proposed transition machinery, and preserve OV-9's no-release gate.

## Phase B

Comparison against both the ADR's “Other-provider review (2026-12-25, OpenAI route)” and the earlier review report at commit `18eb55ff9c`. All ADR line references below are to that commit. **OPEN** means explicitly recorded, unresolved and not decided; it does not imply the defect has been fixed. The ADR says the prior review's proposed fixes were not applied (line 1756), its table records every finding open (lines 1760–1772), and no rule text changed (lines 1783–1785). The table below also identifies the operative text, rather than using the status table alone as proof.

| Earlier finding | Status and committed evidence |
|---|---|
| **P0-1 - forged apparently authorized settle** | **OPEN.** ADR 1760 records it; 1295 declines a copied-field replay check and 1297 describes the copied-approval-digest forgery and reliance on isolation. Related: A-01 and A-07. |
| **P1-1 - claim-only acceptance versus `require_independent`** | **OPEN.** ADR 1761 records the issue; 1777 calls it a text gap and says the claim-only path is neither stated nor tested against the requirement. Lines 701 and 718 give the competing rule texts. No owner decision is asserted. |
| **P1-2 - contents retention test contradiction** | **OPEN.** ADR 1762 records it and 1778 recognizes the apparent contradiction; compare 1372 with 1378 and the confirmed requirement at 1285. Related: A-05. |
| **P1-3 - missing principal, gate, retention and schema designs** | **OPEN.** ADR 1763 records all four elements. Lines 1244, 1188 and 1285 respectively leave principal identity, gate source and retention mechanism open; 1225 and 1228–1244 set out the file example and partial rules, not a resolution of the earlier schema finding. Related: A-03, A-05 and A-06. |
| **P1-4 - overlapping check order** | **OPEN.** ADR 1764 records it; compare the order at 1217 with the item dependencies at 1198 and gate test at 1368. Related: A-04. |
| **P1-5 - approve/revoke/resume race** | **OPEN.** ADR 1765 records it; 1223 holds the journal lock and 1248 specifies the separate approval-file lock for revoke without a shared transaction protocol. Related: A-02. |
| **P1-6 - approval digest reconstruction** | **OPEN.** ADR 1766 records the missing explicit ten-field mapping; 1285 defines the `Row` encoding, while 1270–1282 define the nested settle fields and 1402 asserts recomputability. The values appear available, but an exact mapping and required comparison are not stated. A-01 overlaps the comparison issue; Phase A did not separately identify the missing mapping. |
| **P1-7 - completed-journal replay discontinuity** | **OPEN.** ADR 1767 records it; 1291 limits the three checks to journals without `RunDone`, and 1407 says completed journals are reported without replay. Related: A-07. |
| **P2-1 - GC test does not force the re-put case** | **OPEN.** ADR 1768 records it. Line 1336 requires a put or re-put immediately before append, while 1374 only says collection before append does not remove the bundle; the test does not establish an old put followed by the specified re-put. |
| **P2-2 - alternatives table's incorrect flag argument** | **OPEN.** ADR 1769 records it and 1781 notes the overstatement; 1467 contains the “never meet” argument. This does not undo the confirmed owner answer on `accept_on_claim`. |
| **P2-3 - item-7 versus `not-terminal` precedence** | **OPEN.** ADR 1770 records it; 1217 orders `items` before `not-terminal` while 1370 requires `not-terminal` for a nonterminal rejection. Related to A-04, although Phase A emphasized the bundle/gate overlap rather than this particular case. |
| **P2-4 - provisional and hypothetical wording can sound decided** | **OPEN.** ADR 1771 records it; 1781 identifies the alternatives wording and the gate-source hypothetical at 1799. A-09 identifies an additional wording location in OV-8 (1328), but the general label/wording issue is not new. |
| **P2-5 - OV-5 omits claim-only independence distinction** | **OPEN.** ADR 1772 records it; 1308–1320 compares dispositions without stating whether `require_independent` excludes claim-only acceptance. It is related to P1-1, which the controller expressly says remains untested at 1777. |

### What Phase A adds

- **Clearly new candidate: A-08**, on the exact-size check's unspecified ordering of timestamp sampling, constructing the final row, computing the digest and committing that same row. This is a specification-precision concern, not proof that a reasonable implementation cannot choose the obvious single-snapshot sequence; it should not be inflated into a demonstrated authorization failure.
- **New specific observations within already recorded issues:** A-06 points to the unconditional `gate = None` test at 1350 potentially choosing an unresolved security-source interpretation (P1-3 already records the source as open). A-09 points to the future `NeedsHuman` wording at 1328 (P2-4 already records the broader label/wording problem). A-03 highlights how a stored principal string is bound to the actual approval (already within P1-3 and the trust-boundary concerns of P0-1). These are refinements, not independent new root causes for counting.
- **Previously reported in substance:** A-01 = P0-1; A-02 = P1-5; A-04 = P1-4; A-05 = P1-2 plus P1-3's retention mechanism; A-07 = P1-7. Phase A did not independently identify all 13 earlier findings.

### Verdict

**NOT-READY.** Phase A identified **1 P0, 6 P1 and 2 P2** findings as written; these include overlapping themes and are not an additive count of distinct defects. The earlier review recorded **1 P0, 7 P1 and 5 P2**, all still open and not decided; do not add the two sets together as if independent. The A-08 concern is a new candidate, not a confirmed new failure. These are specification findings about the proposed path, not claims of an exploitable deployed feature.

**Build authorization:** Nothing in this text authorizes building the override path: OV-9 remains the gate and owner-confirmed RF-10 option A does not honor approvals (ADR 1330–1339 and 1512).
