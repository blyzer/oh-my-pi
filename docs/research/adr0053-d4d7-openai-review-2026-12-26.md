Route: not exposed to this assistant; served model: not exposed to this assistant (OpenAI identity could not be independently verified).

## Step 1

Cold review of ADR 0053 as it stands after the gap closure. I did not read the two review sections excluded by the assignment. Line numbers below refer to `0053-independent-verdicts.md`. P0 means unsafe or unbuildable; P1 means a rule must be chosen before building; P2 is wording. Verdicts cover the complete decision, not just a separately released slice.

### D4 - NOT-READY

**D4-N1 - P1: a released driver switch depends on gated evidence machinery.**

> Line 774: “The host counts an `accept` only when every declared criterion id appears once, with `met: true` and non-empty evidence, and every evidence reference resolves.”
>
> Line 1158: “The rest of D6 (the evidence bundle, digests, RF-11 file digests) stays gated.”

D4-G8 and RF-11 resolve references against that bundle and its files, yet the owner releases the D4 driver switch without releasing those inputs. A developer cannot implement the specified accepting path for declared criteria from the released work alone. **Fix:** explicitly release the minimum bundle/collection and reference-resolution dependencies, or specify a safe, temporary driver-switch behavior and tests that do not pretend the full D4 acceptance path is available.

**D4-N2 - P1: reference diagnostic causes and bounds are not deterministic.**

> Line 776: “It lists each declared criterion id that failed, with one cause: `missing`, `unmet`, `no-evidence` or `unresolved`.”
>
> Line 776: “Its size bound is the CR-R3 bound.”

A criterion can be both unmet and have no evidence, or unmet and have an unresolved reference; no precedence is given. In addition, reporting every failed ID can conflict with a fixed size bound, and neither truncation nor ordering is specified here. **Fix:** choose cause precedence, ordering and a deterministic bounded representation, including truncation/counts; test overlapping failures and overflow.

**D4-N3 - P2: the score rule overstates decision authority.**

> Line 825: “Neither changes acceptance. `decision` alone governs.”

The host also requires satisfied criteria and resolved references (line 774), passing gates, independence when required, and the recipe floor. **Fix:** say that scores do not change acceptance, but the decision is subject to those host checks.

### D5 - NOT-READY

**D5-N1 - P0: mandatory security gates have no defined source.**

> Line 735: “This reading does not name a security-gate source. That source is open”
>
> Line 49: “It must not waive mandatory verification or security gates.”

The required security-gate set cannot be obtained from the decision as written. Treating verification-policy checks as the complete set would silently answer an owner-held question and could accept a phase despite a mandatory security gate. **Fix:** obtain the owner’s choice of source, admission and failure behavior; gate any path that could bypass an unresolved mandatory gate until then.

**D5-N2 - P1: approval identity and writable-path inputs are not defined.**

> Line 691: “No text defines how the principal is authenticated. That is open, and the approval writer waits on it”
>
> Line 902: “which paths other than the workspace root count as project-writable”

The store writer and containment check cannot be fully implemented as specified. The owner’s current hold on honoring approvals is an explicit safe interim rule, not a definition of the missing inputs. **Fix:** leave approval honoring disabled; obtain an authenticated-principal contract and define the complete project-writable path set and containment checks before implementing the approval path.

**D5-N3 - P1: the meaning of the later owner confirmation is scope-ambiguous.**

> Line 698: “One approval covers every such phase in that file, and no other revision of it.”
>
> Line 1506: “No flag is needed, 3 to 0. No OD-2 claim-approval row, 3 to 0. No non-empty completion claim item, 2 to 1 (Opus would have added it).”
>
> Line 1502: “That reading is the drafter's, and the owner may correct it.”

The later summary labels the quoted no-row answer OWNER-CONFIRMED without stating in the summary that O3 concerns per-case overrides, not ordinary claim acceptance. Read globally, it conflicts with D5-G3/G5 and acceptance test 7. Line 698 explains the override distinction, but the confirmation does not make its scope equally explicit. **Fix:** ask the owner to confirm the intended scope and amend the confirmation and test 7 to distinguish ordinary OD-2 claim approvals from per-case override approvals; do not present the drafter’s interpretation as an independently explicit owner ruling.

**D5-N4 - P1: judge dispatch wording conflicts on a failed gate.**

> Line 723: “The judge is the built-in structured judge, or the recipe that `[phase.acceptance].recipe` names (CR-D4, D7-G1), so a phase with criteria is always judged.”
>
> Line 735: “With a policy, a failed, inconclusive, or unevaluable gate rejects before any judge turn.”

“Always judged” includes phases stopped by mandatory gates, whereas the preceding dispatch condition and D5-G10 exclude them. **Fix:** say a phase with criteria that passes all prerequisites is judged; add a test that a gate failure causes no judge dispatch.

### D6 - NOT-READY

**D6-N1 - P0: explicit multi-input Review has no evidence input.**

> Line 606: “Open: `JudgeContext` holds one `evidence_digest`, and no code or decision says how the bundles of several consumed producers combine.”

A legitimate explicit Review of multiple consumed producers cannot be composed according to the specified context type. A developer would have to invent a combination rule or silently drop evidence. **Fix:** decide a canonical, version-bound ordered collection and its hash/prompt representation, or explicitly reject multi-input Reviews before dispatch with a specified reason and test.

**D6-N2 - P1: a later Review needs producer bundles but ordinary settles only name digests.**

> Line 606: “the judged bundle is the bundle of the producer attempt that settled that version”
>
> Line 614: “the reference names the stored bundle, so that blob collection roots it (OV-9; provisional, C1, round 4, rows 7 and 15)”

The first rule needs the actual prior bundle and its gate/files, not merely its hash. The storage/rooting mechanism in line 614 is provisional override work, while the owner holds the remaining D6 work (line 1158); the text does not establish a generally available, durable lookup contract for all producer settles needed by later Reviews. **Fix:** decide and release an authoritative normal-path persistence, retention and lookup contract, including old/missing bundles and garbage collection, or explicitly limit/reject such Reviews.

**D6-N3 - P1: tagged digest bytes versus stored bundle bytes are underspecified.**

> Line 550: “evidence_digest = hex(sha256(json(("omp.adw.evidence-bundle.v1", EvidenceBundle))))”
>
> Line 614: “the hash equals evidence_digest, and the reference names the stored bundle”

A blob containing only serialized `EvidenceBundle` does not hash to the tagged-tuple digest. The ADR does not explicitly say the stored blob is the tagged tuple and how readers decode and validate it. **Fix:** specify the exact stored byte sequence, BlobRef hash algorithm and size, decoding/version checks and a matching golden test; keep provisional status visible until authorized.

**D6-N4 - P1: the cited freshness test proves less than the rule.**

> Line 575: “Freshness is established by construction and pinned by acceptance test 2.”
>
> Line 142: “A judge never receives the producer transcript (assert on the judge's input).”

Not receiving the transcript does not prove a new session, that the composed turn has only the declared inputs, or that its context digest was recorded. **Fix:** add tests separately asserting session creation, the complete input boundary and the recorded digest, including the delegated-judge unknown case.

**D6-N5 - P1: delegated-judge route conflicts with the named settle test.**

> Line 648: “A delegated judge has no route, so `route` is absent.”
>
> Line 145: “Once the digests are defined (Implementation gate), the `settle` entry names the judge route, the context digest and the evidence digest.”

Test 5 as written requires a route for every applicable settle; the delegated case explicitly lacks one. **Fix:** qualify test 5 for an absent delegated route, specify how its identity is recorded, and add both native and delegated cases.

### D7 - NOT-READY

**D7-N1 - P0: shipped recipe root cannot be obtained from the specified inputs.**

> Line 877: “Not traced: how an install record names its extension's root directory. Until that is read and cited, the extension root is not built, the shipped recipe cannot load, and D7 stays NOT-READY.”

The first-party shipped recipe is part of D7, and its source root has no defined resolution. The operator-config loader alone is an explicitly limited subset. **Fix:** trace and specify the installed-record-to-root resolution, validation and precedence; implement and test that path before releasing D7, or obtain a decision to ship a different supported source.

**D7-N2 - P1: participant provenance is missing.**

> Line 853: “Where each reviewer's executor and route are recorded is open.”
>
> Line 873: “The verdict's independence is the worst finding over all of them against each producer the turn judges.”

Only the synthesizer is the judge of record and reviewer verdict hashes do not identify the reviewer executor or route. The final worst finding alone does not retain the provenance needed to audit which participant produced it. **Fix:** decide and specify a per-participant record, including identity, dispatched/unknown route, independence finding and association with the verdict, and its persistence/replay behavior.

**D7-N3 - P1: project-writable root test is undefined.**

> Line 863: “A path a producer can write cannot supply them.”
>
> Line 875: “the canonical root and its existing ancestors must be outside the workspace and every project-writable path”

Line 902 admits that paths other than the workspace that count as project-writable are unknown. A containment check cannot establish the broader producer-writability requirement from canonical paths alone. **Fix:** define a trusted root/permissions and producer-isolation model, including symlinks and configured roots, and fail closed where it cannot establish the required property.

**D7-N4 - P1: provisional override floor is embedded in the main rule.**

> Line 855: “It also cannot be overridden when any reviewer returned `needs_human` or `unparseable`, and no phase that names a recipe can be overridden at all (OV-1 item 2; provisional, round 4, row 5, split 2 to 1, and round 9, choice 1, 3 to 0).”

The two clauses differ in scope: the second bans all recipe overrides, making the first redundant, while both remain provisional council answers, not an owner decision. The active RF-10 hold prevents overrides now but does not resolve their future scope. **Fix:** keep the no-override interim hold explicit; before enabling overrides, resolve and authorize the recipe-specific rule and distinguish a provisional council choice from an owner decision.


## Step 2

### Basis of comparison

The requested 2026-12-24 Claude re-review is at lines 931–1016; its table (lines 939–946) is the reference for the agreement column. I also compared the earlier C-5 reviews (lines 396–502) and the subsequent Claude readiness review of the text fixes (lines 1057–1098) for novelty and unresolved findings. The latter has its own D5 verdict, qualified READY-AFTER-FIXES except the approval store; it is not silently substituted for the requested re-review table. These reviews are historical snapshots, not tests of the current text or evidence that code was built. The four points at lines 954–957 were provisionally decided after that re-review; the owner later changed the claim/criteria rule. They should not be reported as four still-undecided questions.

“NEW” below means the issue or specific mismatch was not identified in those review findings; an issue that elaborates an earlier finding is not counted as wholly new. This is a text comparison, not proof that no other earlier document ever mentioned the issue.

### D4

- **Verdict: disagrees.** Step 1 found NOT-READY; the requested re-review said READY-AFTER-FIXES (lines 943–946). The parser/type slice is distinct from the complete host-side decision; the latter still depends on D6 inputs that remain gated (D4-N1). This difference also reflects later owner-release and hold text, not simply a different reading of the same historical snapshot.
- **NEW:** D4-N3. D4-N1 adds the specific later owner-release versus gated-evidence dependency to the earlier D4/D5 ordering concern (line 974); it is not wholly new in the broad sense. D4-N2 adds cause precedence and bounded/truncated reporting details to the previously identified undefined host-refusal feedback (line 1075), so it is an extension, not wholly new.
- **Earlier findings not reproduced as still open:** The earlier missing Rust field list, accept-feedback requirement and nullable probability (line 978) now have Fix 8 (lines 754–767); the duplicate settle decision (line 979) has D4-G9 (line 810); and the old first-word prompt (line 980) has a specified JSON replacement (line 827). The later review's missing `met` source and host-refusal outcome (lines 1074–1075) are addressed at the broad-rule level by RF-1 and RF-2 (lines 776, 789); D4-N2 identifies remaining diagnostic details, not a recurrence of the whole earlier omission.
- **Owner decisions/gates:** The owner released D4 and only the RF-1/RF-5 D6 settle fields, while the bundle, digests and RF-11 remain gated (lines 1158–1160). Full evidence-backed acceptance therefore needs an authorized release of the necessary D6 dependencies or an authorized interim scope. D4-N2 and D4-N3 are text/rule fixes and do not by themselves establish a separate owner-reserved question. Any producer-isolation trust question implicated by file evidence remains tied to RF-10; the current hold must not be mistaken for an isolation design.

### D5

- **Verdict: agrees** with the requested re-review: NOT-READY (line 944). The subsequent readiness review's more qualified verdict (line 1066) is noted above.
- **NEW:** D5-N1, D5-N3 and D5-N4, as comparisons against these reviews. The open security-gate source is already explicitly recorded in the ADR itself (lines 735, 900), so D5-N1 is not a new issue for the ADR as a whole. D5-N3 concerns the later confirmation summary's *scope*, not a claim that the contemporaneous O3 rule lacked context. D5-N2 is **not new**: approver authentication and project-writable scope were in the re-review (line 955), and forgeability/isolation in the subsequent review (line 1083).
- **Earlier findings not reproduced as still open:** The bare-versus-prefixed digest (line 972) and no-policy/unknown required-gate rules (line 973) are addressed at lines 690, 696 and 735. The implicit-judge and acceptance-test-6 conflict is explicitly reconciled at lines 719–723; whether one agrees with the later rule, the old omission is no longer present. The `native` question is provisionally answered by CR-D1/RF-13 (lines 725–727), rather than still unanswered. The claim-versus-criteria question has an owner decision (lines 1164–1173), with override implementation separately held. Basis precedence and the unverified-input outcome from line 1079 are specified at lines 706–717.
- **Owner decisions/gates:** The source and admission of mandatory security gates remains owner-held and open (lines 735, 1509). RF-10 option A is already the owner’s decision: do not honor approvals until an authenticated principal and producer write isolation exist, or until the owner explicitly accepts the alternative (line 1157); what remains is an authorized principal/isolation design and any needed owner authorization, not a claim that RF-10 was never answered. Clarify with the owner whether the later confirmation’s no-claim-row wording is restricted to overrides (D5-N3). The native-judge and recipe-key points already have provisional delegated-council rulings, so they are not new owner decisions that must be invented again.

### D6

- **Verdict: disagrees.** Step 1 found NOT-READY; the requested re-review said READY-AFTER-FIXES (line 943). In particular, the current text explicitly leaves multi-producer Review evidence undefined (D6-N1), and the owner has not released the rest of D6 (line 1158). The historical review itself noted the multi-input gap as an open application detail (line 961).
- **NEW:** D6-N2 through D6-N5 in their specific forms: durable lookup of prior bundles for a later Review; tagged digest bytes versus stored blob bytes; the freshness-test coverage mismatch; and the delegated-route/test-5 mismatch. The earlier review already asked whose bundle an explicit Review uses (line 968), so D6-N2 extends that area rather than introducing the general topic. The earlier review also questioned observability of judge identity (line 434), but did not identify D6-N5's particular test conflict. D6-N1 is **not new**: the multi-producer combination is expressly left open at line 961.
- **Earlier findings not reproduced as still open:** Serialization of `GateVerdict` and optional receipt handling (lines 965–966) have explicit fixes at lines 592–594. Diff representation, untracked files and jj-failure behavior (lines 967, 1077) have specified rules at lines 600–604, though per-phase base and a jj base diff remain separately open. The single-producer Review bundle is specified at line 606; the multi-producer case remains open. The stale assertion that a Code phase never has a judge (line 1076) is corrected by RF-3 (lines 654–658). Reason codes, version and list ordering (line 1078) are specified by RF-5 (lines 622–646).
- **Owner decisions/gates:** The owner has released only the specified D6 settle fields; release or an authorized re-scoping of the bundle, digests and RF-11 is still needed (line 1158). Multi-producer evidence combination, normal bundle retention/lookup and exact blob encoding need decisions before the full behavior is built, but the record does not establish that each must personally be decided by the owner rather than through the delegated process. Evidence contents for overrides have an owner-confirmed rule but the mechanism remains open (line 1508), and override work remains held by RF-10 (line 1513). No owner choice of that mechanism should be inferred from provisional council text.

### D7

- **Verdict: agrees** with the requested re-review: NOT-READY (line 946), and with the later readiness review (line 1068).
- **NEW:** D7-N4 concerns the later provisional override wording; the earlier D7 reviews did not have that subsequent rule. D7-N1 is **not new**: the later review identified the shipped recipe's missing load path (line 1080). D7-N2 is **not new**: participant-route provenance remained open after fix 11 (line 961). D7-N3 is not wholly new: the re-review already identified the project-writable approval-store boundary and recipe-root containment (lines 955, 984); the application of that undefined boundary to producer-writable recipe roots is the specific extension.
- **Earlier findings not reproduced as still open:** The absence of a recipe key and default behavior (line 957) is addressed by D7-G1 and RF-8 (lines 831, 846). The broad missing file-format/synthesizer-persona rules (line 1081) have rules at lines 840–847, including an optional synthesizer persona. The floor's missing `needs_human` case (line 1082) is addressed by RF-9 (line 855); D7-N4 concerns the separate later override scope. The `native` dependency-exclusion question (line 1086) has the provisional RF-13 rule (line 727). Root containment is now stated, although its project-writable input remains undefined and the shipped extension-root resolution remains untraced.
- **Owner decisions/gates:** D7 remains unreleased while its shipped root is untraced (lines 877, 1161). Tracing the install-record path and specifying participant provenance are outstanding engineering/delegated-rule work; the record does not say each needs a fresh personal owner decision. Producer-writability/isolation relies on the still-unresolved trust model and RF-10 hold. Recipe override scope must not be treated as a confirmed owner choice: RF-10 currently prevents exercise of overrides, and the recipe-specific prohibition remains provisional (line 855); it needs appropriate authorization before overrides are enabled. The owner may also authorize an alternative shipping scope rather than the specified extension path.

### Overall

Agreement with the requested re-review is D4 **no**, D5 **yes**, D6 **no**, D7 **yes**. The P0/P1 findings and release holds above are not evidence that all four original re-review questions remain unanswered. Step 1 was completed cold before these reviews were read; Step 2 compares rather than retroactively changing those verdicts.
