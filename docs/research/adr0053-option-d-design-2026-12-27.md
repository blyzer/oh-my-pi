# ADR 0053 option D: write isolation and operator authentication (design)

**Status: PROPOSED design. Not approved. No override is activated and no approval is honored.** Three slices have an owner go-ahead and nothing else: S0 and S1, which are pushed, and S3a, which the owner authorized in the fourth form of 2026-12-27. S0 and S1 landed as `2d2b412828` and S3a as `312a1f23b0`. None of them turns an override on. I-8 stays OPEN.

**PARKED (the owner, 2026-12-30; section 2f).** Work on option D stops with revision 16, after one targeted independent re-check of its fix (7a, L-6 and L-14). That re-check was made at `4ca3b0312d` and **failed**, and the design is parked with the point open: an `omp` that does not know the ledger cannot register a check or cancel a challenge (see 9's "closed to an older `omp`" rule, which says the ledger is unknown to it). So such a version can meet an unreadable journal, the files can be put back, and a waiting approval can still be granted. The statements that every resume registers, and that an older `omp`'s reading cancels live challenges (7a; section 12), hold only for versions that know the ledger. This must be resolved, or accepted by the owner as a limit, before option D is unparked.

- The nine open questions of section 16 stay open: 2, 4, 5, 9, 10, 13, 14, 15 and 16. The rule that each names as in force holds.
- Before any implementation is authorized or any override is enabled, a complete security review is required. The targeted re-check is not that review.
- Other OMP2 work does not wait for option D.

The owner asked for this design on 2026-12-27 (second form): "Start the option D architectural design and investigate operator identity, authentication and authorization by reusing existing OMP2 mechanisms. Ensure that the agent cannot authorize its own override. Do not activate overrides or authorize code release." (`docs/adr/0053-independent-verdicts.md`, "Owner form answers of 2026-12-27, second form (override)", ``:2192``). On the same day he answered a third form of six questions; section 2a quotes it. Its last words: "RF-10 option A remains enforced. These decisions authorize design and evaluation, not activation of override functionality or code release." RF-10 itself has no answer. ADR 0053 takes no rule from this file until the owner approves it (`0053:2204`). This file does not change ADR 0053, `STATUS.md` or `TASKS.md`, and it releases no code.

Revision 3 (2026-12-27). Revision 1 recommended the OS user with a terminal confirmation; a fresh-context review rated it NOT-READY. Revision 2 required a FIDO2 key, a root-owned key list and Linux only. Revision 3 applies the owner's third form: a backend-neutral authorization contract, a backend-neutral isolation capability contract, a protected trust registry, and exclusions that end when equivalent isolation is proven. Section 17 lists what changed.

Revision 4 (2026-12-27). The EGM council voted on five questions of this file (its Q21 to Q25; record: `local://council-0053-votes.md`, a session file). Their answers are applied as PROVISIONAL council answers, with the votes. The council's own words: "These votes never approve the design, answer RF-10, accept a scanner, activate overrides or release code." One requirement, I-8, is OPEN and blocks approval of this design (5.1a).

Revision 7 (2026-12-27). S3a is built. Section 5.1a, the capability rows, the backend table and section 15 now state what the code of the S3a worktree and the reported live run show. I-8 stays OPEN: ARM64, the whole route through `omp adw run` and Seatbelt are not proven.

Revision 6 (2026-12-27). The owner answered a fourth form (section 2b). His answers to questions 1 to 8 of section 16 are applied in place, and S3a is marked AUTHORIZED. His answer to the approval question is "Not yet", so this design stays PROPOSED and RF-10 stays unanswered.

Revision 5 (2026-12-27). Section 5.1a now holds the evidence on I-8, with I-3 and I-4 on the ADW route: a source trace and three throwaway probes (two on this Mac, one on a BuildBuddy Linux runner). I-8 stays OPEN: no eligible path is proven. No production code was changed and no local build was made.

Revision 8 (2026-12-29). The owner answered the retention questions of ADR 0053, and this file disagreed with his answers. On his instruction it is brought into line with ADR 0053 at commit `e8fcd76171`. Section 2c quotes his words, section 17 lists each disagreement, and section 16 lists what still needs a decision. This revision chooses nothing that his words leave open. It is not an approval, and no reviewer has read it.

Revision 16 (2026-12-30). A targeted re-check of revision 15 gave the verdict **FAIL** on one P1: a resume that cannot read the journal opened no check in the ledger, so damage could be seen and a waiting approval still be granted. The owner chose to fix only that and then to park the design. The rule now covers every path that reads a run to act on it. For the confinement file, `partial` also gets the form in which the `omp` process checks the signature itself. Nobody has reviewed this revision.

Revision 15 (2026-12-30). A fourth independent review read revision 14 (commit `739bb13c2b`) and gave the verdict **FAIL**: 2 P1 and 2 P2. All four are right. This revision answers them with a stricter and simpler rule: a run that was ever quarantined, repaired, shortened, purged or declined never gets an override. Section 17 has each finding. A targeted re-check failed this revision too. The design stays PROPOSED and not approved.

Revision 14 (2026-12-30). The owner answered questions 3, 6, 8 and 11 of section 16. Section 2e quotes him. For question 11 he chose a protected approval ledger and not the one-process rule that this file recommended, so section 7a is written anew. The form "approves nothing, enables nothing". No ledger exists on any platform, so no approval is honored anywhere. The pass of the third review was for revision 12, before the ledger, and the fourth review failed revision 14. The design stays PROPOSED and not approved.

Revision 13 (2026-12-30). A third independent review read revision 12 as a whole (commit `539728eb38`) and gave the verdict **PASS, as a basis for the owner's decisions**, with 2 P2. It is no approval, and it does not say that overrides can be enabled. This revision corrects the two P2 findings, in 7a and in questions 6 and 11, and changes no rule that is in force. Nobody has read these corrections. The design stays PROPOSED and not approved.

Revision 12 (2026-12-29). A second independent review read revision 11 as a whole (commit `adbbaab83f`) and gave the verdict **FAIL**: 2 P1 and 1 P2, all on section 7a and what rested on it. All three are right. This revision replaces that mechanism by a simpler rule, which is proposed and not chosen (question 11 of section 16), and it lets no journal prove an override.

Revision 11 (2026-12-29). An independent review by another model provider read revision 10 as a whole (commit `c02070e713`, every line) and gave the verdict **FAIL**: 6 P1 and 2 P2. Section 17 holds each finding with its verdict and its change. Revision 11 answered it; the second review failed revision 11.

Revision 9 (2026-12-29). The owner answered RF-10: approvals stay disabled until this corrected design "has passed independent review". Section 2d quotes him, says where this file conflicts with his words, and what that changes. The independent review had not been made then.

## Exposure in today's code

This is independent of overrides. It existed until S1 (`2d2b412828`), which closed it for writes; the text below describes the code before that.

- **What.** The model's `write` tool can replace a file under `<data>/adw`, run journals included, in every sandbox mode. A target outside the Environment root takes a direct branch (`crates/envd/src/tool_document.rs:1895-1896`), and the only path refusal before it is the owner-protected set (`:1864-1865`), which does not hold `<data>/adw` (`crates/envd/src/exec_settings/sandbox.rs:588-606`). The approval tier comes from declared effects, not from the path, and a document tool does not see the sandbox state (`crates/contract/src/posture.rs:205-224`, `:394-410`, `:530-534`).
- **Evidence.** Two independent code readings agree (this pass and the review). An existing test asserts that an unprotected write outside the root lands (`crates/envd/src/tool_document.rs:2710-2715`). Nobody reproduced it by running the tool against `<data>/adw`.
- **Limits.** The tool replaces the whole file and cannot append. It is refused in plan mode and in a read-only subagent (`crates/envd/src/write_scope.rs:107-112`), asks under `always-ask`, and is refused by a per-tool `deny`. A gateway-backed phase has no tools (`crates/driver/src/adw/production.rs:295`). `edit` already refuses a path outside the workspace root (`crates/envd/src/tool_document.rs:911-913`).
- **Smallest fix slice (S0 and S1).** Both are pushed. The change: add `data_dir.join("adw")` to both builders of the protected set (`crates/envd/src/exec_settings/sandbox.rs:588-606`, `:654-668`) and update the tests that list the set (`:1168-1201`, `:1296`, `:1317-1318`). The sandbox deny, the file-tool refusal, the protected-touch question and the no-amendment rule all read that one list (M2 to M5 below). Add `write_tool_cannot_reach_the_adw_tree`. One production file.

## 1. Scope, sources and limits of this pass

- Read against branch `lp2-stored-account` at `9906b5bde1` on 2026-12-27. Source citations (`crates/...`) are to that commit. That hash is now commit `6dc660ff04` after an author-address rewrite; both resolve to the same tree (`f86dd97fb0`, checked with `git rev-parse`), so the cited lines are the same bytes.
- ADR 0053 was being edited by another author in the working tree during this pass, and its lines moved once between two reads. Each ADR citation therefore names its label or section; the line number (`0053:N`) is that of the working tree at the last check. The numbers moved five times during this work and will move again; the label is the reference.
- Revision 8 cites ADR 0053 by section and item only. The older line numbers (`0053:N`) are out of date. Sections 3 and 4 describe the tree of 2026-12-27 before S1 and S3a; where they say that `<data>/adw` is not in the protected set, S1 has changed that.
- Method: code reading. No test of the repository was run and nothing was compiled locally, so each statement about behaviour is a reading of the cited lines, not an observed result. The one exception is section 5.1a, which reports three throwaway probes and says which statements they support. Section 15 lists what was not traced.
- One author. A fresh-context reviewer read revision 1; nobody reviewed revisions 2 to 9 as a whole; a reader of another provider read revision 10 and failed it (section 17); the same happened to revision 11; a third reader passed revision 12 as a basis for decisions; nobody has read the corrections of revision 13. Platform facts from outside the repository are marked "external" and listed in section 19.

## 2. What ADR 0053 asks of this design

- RF-10 option D, as the council wrote it: "Producers run under an identity or sandbox that cannot write `<data>`. File permissions then protect the store, and the principal is the OS user" (RF-10 options table, `0053:1207`). The owner's note of 2026-12-29 rules out the last clause (section 2d).
- The owner, second form of 2026-12-27: every disposition-changing override requires option D, and "Option D is resolved only when its design is approved, implemented, enforced and tested" (`0053:2186`). OV-9's first bullet turns that into four conditions: (1) the owner has approved the design; (2) it is built; (3) the host makes the design's check on every path that can append a `RunHalt` with `awaiting_override` or an override settle; (4) the tests that the design names pass (OV-9, first bullet, `0053:1461`).
- Write isolation is a condition of its own and covers `<data>/adw/runs`, the per-run bundle store and `<data>/adw/override-approvals.toml`, so that the one tree `<data>/adw` names what option D protects (OV-9, write-isolation bullet, `0053:1466`).
- "The agent cannot authorize its own override" is OV-2's rule: the approver is never a principal that an executor of the run can act as; until each dispatch records the identity the executor ran under, an executor counts as able to act as every principal, so no approver passes (OV-2, `0053:1331`; `0053:2210`). The test is `approver_the_run_can_act_as_is_refused` (`0053:1544`).
- The RF-10 answer must state: how a principal is authenticated and by which component; how that is bound to the ten fields of the row; which processes may create, append to, truncate or replace the journals, the per-run stores and the approvals file, parents and symlinks included; whether a hand-written row grants; how a withdrawn principal is treated; and the dispatch identity record (`0053:1461`).
- Tests the ADR already names and defers to this design: `no_override_is_enabled_while_write_isolation_is_unresolved` (one case for each of the four conditions being unmet), `forged_principal_gives_no_override`, `copied_authorization_with_a_changed_field_gives_no_override`, `executor_cannot_act_as_the_approver`, `hand_written_row_follows_the_rf_10_answer` (`0053:1461`).

## 2a. Owner form of 2026-12-27, third form

The form is a record of the session, not a file in this repository. Its text was read through the session index. One line of the option notes ("Python and QuickJS guests.") could not be reached there and was relayed by the coordinating agent. The quoted words are the owner's and bind. The fields `push`, `raw` and notes 1 and 6 concern other work and are not used here.

| Field | The owner's words, verbatim |
|---|---|
| `key` | "Hardware-backed authentication abstraction, but not exclusively an external FIDO2 key." |
| `macos` | "Linux first, cross-platform architecture. Linux as the default execution environment, macOS compatibility, ARM64/AMD64 and no docker or podman" |
| `rest` | "revisit" (the option "Change some (say which in the notes)") |
| Note 2 | "Require hardware-backed, operator-verified, challenge-bound approval signatures, but do not make an external FIDO2 key the exclusive authentication mechanism. Define a backend-neutral authorization contract. Evaluate FIDO2 with user verification, Apple Secure Enclave with Touch ID, separate-device approvals, and TPM-backed alternatives. Require trusted transaction confirmation, key enrollment, revocation, expiry, replay protection and binding to the exact attempt, evidence and policy. No insecure fallback." |
| Note 3 | "Implement Linux/Bubblewrap first, but design a backend-neutral isolation capability contract. Evaluate macOS-hosted Linux execution using Apple Virtualization.framework and future native macOS isolation. Support ARM64 and AMD64 without requiring Docker or Podman. Unsupported or insufficiently isolated environments must fail closed." |
| Note 4 | "Accept the operator-only default-off switch, revocation of unused approvals, and signature-bearing approval rows. Generalize the root-owned key registry into an agent-inaccessible protected trust registry. Exclude delegated, remote and process-starting tools initially, but allow future eligibility when all relevant capability boundaries demonstrate equivalent isolation. Do not restrict ordinary non-override workflows." |
| Note 5 | "Retain new or modified candidate files and selectively retain pre-existing untracked files only when required for verification. Reference unchanged tracked files through immutable baselines. Exclude unrelated files and protect sensitive evidence. Evaluate existing secret scanners rather than developing a new scanner in the runtime. Incomplete essential evidence must prevent override authorization." |
| `files`, the part on scanning | "Investigate existing secret-scanning tools rather than developing a new scanner inside the OMP2 runtime. Candidates worth evaluating: Gitleaks. TruffleHog. detect-secrets. Secret scanning alone is insufficient because scanners cannot guarantee that every possible secret will be detected. Use layered protection: Path exclusions. Content scanning. Explicit artifact allowlists. Redaction. Restricted evidence access. Encryption where appropriate. Bounded retention. If evidence essential to authorization cannot be safely preserved or verified, the override should fail closed." |
| Option notes, the registry | "The actual requirement should be that the trust registry is outside the agent's modification authority." "A root-owned file is one Linux implementation. Other validated mechanisms might include a protected system service or a platform-specific trust store." "OMP2 itself should not need to run as root." |
| Option notes, the exclusions | "I agree with excluding them from the initial override implementation, but not permanently." "These restrictions could otherwise conflict with important OMP2 capabilities:" "Delegated subagents." "Shell-based development tools." "Test runners." "Compilers and build systems." "ACP and MCP integrations." "Remote execution." "Python and QuickJS guests." (relayed) "Eventually, eligibility should depend on whether every relevant execution path is covered by the verified isolation boundary." "Normal non-override workflows should remain unaffected by these new restrictions." |

The author's readings. Each is a reading, not the owner's words, and the owner may correct it.

1. "Operator-verified" is read as: the hardware verified the operator (biometric or PIN) for this signature. A touch alone (presence) is not enough. Revision 2 asked for presence only.
2. "Trusted transaction confirmation" is read as: before the operator act, the operator sees the exact content that the signature covers, on a display that no process inside the agent's modification authority can change, and the key cannot be used by a route that skips that display. (Confirmed by the owner in the fourth form: "The approval key must not be usable without the confirmation screen.")
3. "The agent's modification authority" is read as: everything that a process with the operator's user id can write without a fresh operator act.
4. "Linux as the default execution environment" is read as: execution that is to be eligible for an override runs in Linux, on a Linux host or in a Linux guest on macOS. It is not read as moving ordinary workflows into Linux. (Confirmed by the owner in the fourth form: "'Linux by default' applies only to runs that may be overridden".)
5. "No docker or podman" is read as: no design may need them, and the Docker backends that exist in the tree never count as a proven boundary. An OCI-image tool that is neither, Apple `container`, is settled by the owner in the fourth form: "Apple container is allowed as an option, never required".
6. "Process-starting tools" is read as the tools that revision 2 excluded: tools that start a process outside the sandbox. A shell, a test runner or a compiler that runs inside the proven boundary was never excluded and is not excluded now.
7. "Do not restrict ordinary non-override workflows" is read as a rule for the exclusions and the eligibility record. Slice S1 does change ordinary behaviour in one way (section 14); it closes the exposure above and is not an override restriction.

## 2b. Owner form of 2026-12-27, fourth form

Record: `local://owner-answers-form4.md`, a session file. The option texts were drafted by the agent; every answer below except question 9 differs from its preselection, so each is the owner's choice. The notes field was empty. The form said: "No answer here turns overrides on or releases code." Questions 1 to 3 concern other records.

| Form question | The owner's answer, verbatim |
|---|---|
| 4. How long override evidence is kept | "At most 30 days" |
| 5. How long an unused approval is valid | "At most 24 hours" |
| 6. ADR 0053 gaps, both ticked | "A crashed run that never finished also releases its evidence after the limit"; "Add the file listing as an optional field, so older builds can still read ordinary runs" |
| 7. Option D design rules, all seven ticked | "The approval key must not be usable without the confirmation screen. A security key plugged into the agent's own machine is then not enough" |
| | "A typed PIN counts only on a separate device" |
| | "'Linux by default' applies only to runs that may be overridden" |
| | "Apple container is allowed as an option, never required" |
| | "Isolation from host processes is required, with the system-call filter on in every network mode" |
| | "Revoking a key is complete only after an administrator confirms it" |
| | "The journal protection already pushed stays for ordinary runs" |
| 8. Slice S3a | "Yes, build it for all sandboxed commands". The question said: "It turns the system-call filter on in every Bubblewrap network mode and closes file handles a sandboxed process should not inherit. That affects ordinary sandboxed commands, for example debuggers with the network open." |
| 9. Approving option D, answering RF-10 and accepting a secret scanner | "Not yet: isolation is unproven and no scanner has been run" |

Question 9 equals its preselection and means that nothing is approved: this design stays PROPOSED, RF-10 has no answer, and no scanner is accepted. S3a is the only code that the form authorizes.

The author's readings of the fourth form. Each is a reading, not the owner's words.

1. "A security key plugged into the agent's own machine is then not enough" is read strictly: a FIDO2 key attached to the governed host is not enrolled for that host, whatever the key can show. On the governed host only the `exclusive-helper` class remains; a key with its own display counts only on a separate device. The owner may widen this.
2. "At most 24 hours" is read as a fixed upper limit on the life of an unused approval. A setting can lower it and cannot raise it. The start is the owner's since 2026-12-29 (section 2c): the earlier of `granted_at` and the time of the signing request. (Until revision 8 this file started them at `issued_at` alone.)
3. "At most 30 days" is the fixed upper limit of the retention period. It counts from the first storage of evidence (section 2c; ADR 0053 D6-G13 item 8). That rule is the ADR's; this file only follows it.
4. "only after an administrator confirms it" is read as the administrator act that raises `min_generation` in the anchor (section 7).
5. "build it for all sandboxed commands" is read as authorizing the two changes that the question described. S3a as section 5.1a lists it also has two capability values and live tests; whether the build includes them was not checked by this author.

## 2c. Owner answers of 2026-12-29 that bind this file

The full record is in ADR 0053, in the sections whose titles start with "Owner answers of 2026-12-29". The rows below hold what touches this file. Words in quotation marks are the owner's; the others give the option that he chose. None of these answers approves this design, answers RF-10 or accepts a scanner.

| Point | Answer | Applied in |
|---|---|---|
| Start of the 24 hours | the earlier of `granted_at` and the time at which the operator is asked to sign | C-6, 10.3, 10.5, 10.7 |
| Start of the 30 days | when the evidence is first stored; "calculate expiration from first evidence storage, as previously agreed" | 10.3, section 11 |
| The exact end of the period | it is expired at that instant | 10.3, 10.5 |
| A repair after a crash | does not start the period again; "Never reset retention during recovery." | 10.7 |
| What the limit means | from the limit the bytes may be deleted and no override can use them; `omp` deletes them at its next start and at least once a day while it runs, and reports each delay | 10.6, section 11 |
| Unreadable journals | "Quarantine evidence associated with unreadable journals, invalidate dependent overrides, and preserve independently verifiable expiration timestamps. Report unresolved retention violations and provide explicit repair and purge operations." | 10.5, 10.6, 10.7 |
| Copies | "Apply the original retention deadline to raw evidence and its OMP-managed copies, regardless of storage location." "keep overrides disabled where the required policy cannot be enforced." | 10.5, 10.6, section 11 |
| Approval after a repair | "Permit fresh approval only after complete and verifiable recovery. Previous approvals remain void. Neither recovery nor reapproval may extend the original evidence retention deadline." | 10.7 |
| Free text | "Move unrestricted judge feedback and user justifications into the per-run evidence store. Preserve typed references and approved structured metadata in the append-only journal. Do not use unrestricted free-text fields in the durable audit journal." | 10.1, 10.3, 10.6 |
| Unchecked feedback | "Permit unchecked feedback only within an encrypted, access-controlled, time-bound evidence store." "If the required storage protections are unavailable, do not persist it. Introduce a pluggable deterministic secret-scanning capability separately." | I-9, section 8, section 11 |
| The key of the store | "Introduce a typed, pluggable KeyProvider abstraction supporting macOS Keychain, Linux Secret Service, Windows Credential Manager or user-scoped DPAPI, and optional headless key-management backends. Do not persist plaintext keys alongside ciphertext. Fail closed for evidence persistence when no approved provider is available." | I-9, 10.6, section 13 |
| Journals of a newer `omp` | "Unsupported newer journals must remain untouched and ineligible for overrides in the older runtime. Do not perform destructive repair or cleanup based on an unsupported schema." | 10.4, 10.5, 10.6 |
| Raw export | "Require explicit, revocable, trusted-user authorization for non-interactive raw evidence export." "Record export events without duplicating their payloads, and explicitly disclose externally managed retention." | 10.6 |
| Shorten and purge | "Never extend existing deadlines, and invalidate overrides when their required evidence is shortened or removed." | 10.5, 10.6, 10.7 |

## 2d. Owner answer of 2026-12-29 on RF-10

He chose to keep approvals unhonored and to decide after the corrected design. His note, verbatim:

> Keep RF-10 approval disabled until the corrected Option D design has passed independent review. Evaluate Option C as a subsequent strengthening mechanism using user-presence-backed signatures bound to the exact approval scope, evidence identity and expiration. OS-account identity alone must not establish human approval.

**Where option D conflicts with it.** Option D, as the council wrote it, has the OS user as its principal. That cannot stand. Isolation keeps a producer from writing the store; it does not show that a person approved. With isolation alone there is nobody who can approve, so nothing can be honored. A signature that needs the presence of the user is therefore required, and not an improvement for later, before any approval counts.

**Where this file already agrees.** Since revision 2 its principal is the holder of an enrolled key and not the OS user (section 9, 10.1). An unsigned row and an answer at a terminal are never approvals. The three things that he wants bound are in the signed bytes (10.3): the scope through `approval_digest`, the evidence through `evidence_digest`, the expiry through `expires_at`.

**Where this file conflicts or falls short:**

| Point | Conflict | Change |
|---|---|---|
| The place of the signatures | This file makes them a part of option D (R3, slices S4 and S5), after his words of the third form: "Require hardware-backed, operator-verified, challenge-bound approval signatures". The new note calls them option C and "subsequent". | Settled on 2026-12-30: one design, built in parts (section 2e). Nothing is honored without them. |
| Presence | C-2 checked only that the operator was verified. | The host checks presence as well as verification (C-2). A verification that the authenticator remembers from before does not count. |
| The first key | An administrator places the anchor (section 7). An administrator is an OS account too. If that act alone makes a key count as the operator's, an OS account establishes the person behind every later approval. | That is not allowed. What must come beside it is question 9. Until it is answered no first key can be enrolled. |
| Claim approvals | RF-10 also holds back `[[adw_claim_approval]]` (ADR 0053 D5-G3). This file covers override rows only. | Claim approvals stay unhonored: question 10. |

**Readings, which the owner may correct.** "Independent review" is read as a review by readers who wrote no part of this file, with one of another model provider, as ADR 0053 OV-9 asks for its own text. A passed review is not his approval; he decides after it. The switch of R4, the authorization of a raw export and the repair, shorten and purge commands rest on the OS account and a terminal. They are read as acts of a trusted user and not as the human approval that this note means, because none of them turns a rejected attempt into an accepted one; for the export he asked for "trusted-user authorization" on the same day.

## 2e. Owner answers of 2026-12-30 (questions 8, 11, 6 and 3 of section 16)

Record: `local://owner-answers-2026-12-30-option-d.md`, a session file. Its title says "nothing preselected; approves nothing, enables nothing". The words below are his, complete.

**Question 8, the signing part of this design: "one".**

> Design isolation and human-presence-backed signing together, but permit incremental implementation of their components. Overrides must remain disabled until both are implemented, independently reviewed and tested. Require explicit user verification and bind each approval to the exact rejected step, evidence, workflow, policy version and expiration.

**Question 11, what stops a cancelled approval from coming back: "logbook".** This is not the option that this file recommended.

> Design a protected, rollback-resistant approval ledger combined with single-use, session-bound cryptographic challenges. The producer must be unable to modify, restore or bypass authoritative approval state. Validate revocation, expiration, evidence integrity and consumption atomically at the authorization boundary. Prefer local protected mechanisms without mandatory external infrastructure where the threat model can be satisfied. Otherwise, keep overrides disabled. Ordinary append-only files or hash chains alone are insufficient.

**Question 6, what a later process believes: "nothing".**

> Preserve historical records for auditing without treating them as authoritative acceptance. Never reuse an approval after execution terminates. A future independently verifiable completion attestation may establish durable trust, but must be separately designed and approved. Do not require an external trusted service in the initial release.

**Question 3, how the isolation is recorded: "optional".**

> Use backward-compatible, versioned confinement metadata. Fields may be optional for reading historical records but must be populated for all new phases. Missing, incomplete or unsupported confinement evidence must be classified as unverified and must not qualify for overrides. Prevent older runtimes from interpreting security-sensitive records as ordinary accepted runs or modifying their authoritative state.

| Point | What it changes | Where |
|---|---|---|
| One design, built in parts | Question 8 is closed. An independent review of what was built is now a condition, beside the review of this text. | 9, 12, 13 |
| What an approval is bound to | The binding was there, except that the policy version was covered only inside a digest. It now stands in the signed bytes in clear, so that the operator sees it. | 10.3 |
| The ledger | Section 7a is new. The comparison of files by their `ctime` is dropped. | 7a, 10.3, 10.5 to 10.7, 12 |
| Nothing is believed later | The rule that was in force is now his. Receipts and marks of later processes leave this design. | 10.3 |
| The confinement record | A versioned optional field, written for every new phase | 10.4 |

**Readings, which the owner may correct.**

1. "Permit incremental implementation" is a rule about the order. It is not read as a go-ahead for a slice, because the form approves nothing.
2. "Session-bound" is read as bound to one open connection between the waiting `omp` process and the ledger.
3. "After execution terminates" is read as after the process that runs the workflow has ended, for whatever reason.
4. "The producer" is the first adversary of section 3, code that a phase runs. For the state of the ledger the rule is applied to the second adversary too, any other process of the user. How far "bypass" reaches for that second one is question 14.
5. "Security-sensitive records" is read as the records of a run that waits for an override or had one. The dispatch record of an ordinary run is not one: an older `omp` that reads such a run as ordinary reads it rightly.

## 2f. Owner answer of 2026-12-30 after the re-check of revision 15

As relayed by the coordinating agent; his choice was to fix only the finding, to have it re-checked, and then to park option D. His words, verbatim:

> Apply the fix by durably registering pending verification in the protected ledger before reading the run record. Serialize verification, approval grants, revocation and consumption to prevent race conditions.
> Test missing and corrupted records, restored files, concurrent approval requests, process crashes and ledger unavailability. Distinguish unsupported newer journal formats from genuinely damaged records.
> Perform a targeted independent review, preserve the remaining design questions and park Option D. Require a complete security review before authorizing implementation or enabling overrides.
> Continue unrelated OMP2 development without waiting for Option D.

| His words | Where |
|---|---|
| Register before reading | 7a, L-14 |
| Serialize | 7a, L-6 |
| The tests | section 12, "The ledger" |
| A newer format is not damage | 7a, L-14, the closing "unsupported" |
| Park, and a complete security review first | the status at the top; section 12, condition (1) |

## 3. Threat model

The adversary is a **producer**: code that an ADW phase runs, with the operator's OS user id. It wants an override for its own rejected attempt. A second adversary is any other agent process of the same user, for example the agent that started the run. There are five producer shapes today:

| Producer | How it runs | Source |
|---|---|---|
| Native model phase | A child kernel composed inside the `omp adw run` process. The model acts only through tools. Some tools are `Host`-confined and start processes with a plain `Command::new`: `debug` starts its adapter that way, and so do MCP stdio servers. 26 files in `crates/tools/src` declare a `Host` tool; they are not classified here. | `crates/driver/src/adw/production.rs:283-308`, `:646-658`; `crates/tools/src/debug.rs:331`; `crates/envd/src/docserver/dap_protocol.rs:178`; `crates/envd/src/mcp/transport/stdio.rs:438` |
| Command phase | A process started through the project Environment's exec authority, under the sandbox the posture reports. | `crates/driver/src/adw/production.rs:1-6`, `:434` |
| Verification phase | Runs checks, which a producer may have written, under the verification runtime's own sandbox. Its posture is confined only when the strict sandbox is available, else `Unconfined`. | `crates/driver/src/adw/production.rs:681-683`; `crates/driver/src/verification/runner.rs:172-187` |
| Delegated executor | A vendor CLI started with `Command::new(program)`; each CLI enforces the policy itself. No `omp_sandbox` use was found in `crates/envd/src/acp_client`. | `crates/envd/src/acp_client/executor.rs:202`, `:222`; `crates/driver/src/delegated_acp.rs:1-31` |
| Remote executor | Runs on another host; not analysed here. | `crates/driver/src/adw/remote.rs:55` |

What a producer can reach today:

| Asset | Today | Source |
|---|---|---|
| Run journals `<data>/adw/runs/<run>.oms` | Created by the host with `create_dir_all` and no explicit mode. `<data>/adw` is not in the owner-protected set. The sandboxed shell is kept out only because the path lies outside the writable roots, and only while the sandbox is on and constructed. The `write` tool can replace the file in every sandbox mode ("Exposure in today's code"). | `crates/app/src/adw_cmd.rs:159-161`; `crates/journal/src/lib.rs:104-118`; `crates/envd/src/exec_settings/sandbox.rs:588-606`; `crates/envd/src/exec_sandbox.rs:1409-1434`; `crates/envd/src/tool_document.rs:1864-1865`, `:1895-1896` |
| Delegated journals `<data>/adw/delegated` | Same tree, same exposure. | `crates/driver/src/adw/production.rs:329-330` |
| Approvals file, per-run store | Do not exist. ADR 0053 places them in `<data>/adw`. | `0053:1466`, `0053:1471` |
| Journal integrity | An advisory exclusive lock on a sidecar file. Entries carry no signature or MAC (`crates/journal/src` holds no signing code; `chain.rs` links entries by `prior` only). A second writer that ignores the lock is not stopped. | `crates/journal/src/lib.rs:585-599`; `crates/journal/src/chain.rs:1-12` |
| Resume input | `omp adw resume` accepts any journal path. | `crates/driver/src/adw/resume.rs:30-31`; `crates/app/src/cli.rs:1087-1090` |
| Signing keys | No operator signing key exists. Ed25519 is used only to verify extension publisher keys. The credential key is a `0600` file beside the database, or a macOS Keychain generic password. | `crates/ext/src/trust.rs:17`, `:1064`; `crates/ai/src/auth/key.rs:219-228`, `:412-448` |
| CLI | A producer may exec any program, `omp` included. `omp adw` has only `list`, `run` and `resume`. `omp trust` records `TrustChannel::Cli` with no check of who called it. Only `omp config set` and `unset` are a protected touch. | `crates/sandbox/src/backends/seatbelt.rs:26-27`; `crates/app/src/cli.rs:1063-1098`; `crates/app/src/trust_cmd.rs:44-121`; `crates/ext/src/workspace_trust.rs:66-75`; `crates/envd/src/admission.rs:943-958` |
| TTY | The macOS profile allows write and ioctl on `/dev/tty`. The Linux launcher passes `--new-session`. The shell detaches a child's session only when the child's stdin is not a terminal. Whether a child on the ADW route holds the operator's controlling terminal was not traced. | `crates/sandbox/src/backends/seatbelt.rs:266-268`; `crates/sandbox/src/backends/bubblewrap.rs:123`; `crates/shell/src/commands.rs:1149-1157` |
| Owner socket | `<data>/run/session.sock`, directory `0700`, socket `0600`. "The socket is the authenticator": any process of the OS user that reaches it is `owner` with `Approve` and `AnswerUi`. | `crates/driver/src/session_wire.rs:337-364`, `:388-396` |
| Sandbox off, or not constructed | The posture is `Unconfined`. With default settings and mode `off` no sandbox spec is built. | `crates/driver/src/adw/production.rs:694-703`; `crates/envd/src/exec_sandbox.rs:362-369` |

Out of scope: another OS user, root, a kernel or sandbox escape, a remote attacker, and a replaced `omp` binary (section 15, item 1).

## 4. Inventory of existing mechanisms

| # | Mechanism | What it does | What it does not stop | Source |
|---|---|---|---|---|
| M1 | Exec sandbox, mode `workspace-write` (default) | Sandboxed commands write only under the workspace, the temp directories and configured roots. | Nothing when the mode is `off` or the sandbox could not be constructed. Does not confine the file tools, `Host` tools, the host process or a delegated CLI. | `crates/envd/src/exec_settings/sandbox.rs:34-44`; `crates/envd/src/exec_sandbox.rs:1409-1434`, `:362-369` |
| M2 | Owner-protected set (ADR 0072 D5) | `<data>/ext`, `<data>/evalgate`, `<data>/run`, the credential files and the config root are write-denied to the sandbox under their literal and resolved spellings, even when missing. The credential files are also read-denied. | `<data>/adw` is not in the set. Same limits as M1. | `crates/envd/src/exec_settings/sandbox.rs:545-606`, `:644-649`; `crates/envd/src/exec_sandbox.rs:1391-1404`, `:1457-1468` |
| M3 | File-tool refusal | `write` (both branches) and the document host refuse a target under a protected location, by canonical component comparison. `edit` refuses any path outside the workspace root. | Check and write are separate steps, so a link swapped between them is not caught. Covers only the protected set. | `crates/envd/src/exec_settings/sandbox.rs:721-750`; `crates/envd/src/tool_document.rs:1864-1865`, `:911-913`; `crates/envd/src/docserver/fs.rs:1247` |
| M4 | Protected touch | A call that writes a protected path, or runs `omp config set` or `unset`, asks in every approval mode, `yolo` included. | Only paths the command names statically, and only those two verbs. A script evades the parser. | `crates/contract/src/posture.rs:444-458`, `:483-494`; `crates/envd/src/admission.rs:903-958` |
| M5 | No amendment for protected locations | A sandbox denial under a protected location offers no one-click widening. | Applies only where a person is asked. | `crates/envd/src/exec_sandbox.rs:521-530` |
| M6 | macOS backend | Seatbelt through `/usr/bin/sandbox-exec`: deny by default, writes denied from `/` and allowed per scope, mach lookups and unix sockets denied except an allow list. | Allows `process-exec*`, and write plus ioctl on `/dev/tty`. Native verification does not accept it (M15). | `crates/sandbox/src/backends/seatbelt.rs:21-27`, `:82-83`, `:182`, `:264-268` |
| M7 | Linux backends | Bubblewrap (`--unshare-all`, `--new-session`, read-only binds for write-deny paths) is required for a normal child. Landlock is not selected automatically and cannot subtract a write-deny path under a writable root. | A Landlock-only host cannot enforce M2. Whether unix sockets on the read-only bound host tree stay reachable was not traced. | `crates/sandbox/src/backends/bubblewrap.rs:123`, `:140`, `:168-184`; `crates/sandbox/src/backends/landlock.rs:88-91`, `:134-139`; `crates/sandbox/src/runner.rs:72`, `:192-193` |
| M8 | envd daemon policy `deny_write` | A per-profile path list, empty by default. | Its relation to M2 was not traced. ADR 0053 already notes that it does not cover executors outside envd. | `crates/envd/src/policy.rs:389`, `:412`; `0053:1471` |
| M9 | Credential store and Keychain | The key file is `0600` and is read-denied to the sandbox; the Keychain source stores generic passwords. | Binds access to an executable identity, which an ad-hoc-signed rebuild changes. No presence check. Not a signing facility. | `crates/ai/src/auth/key.rs:219-228`, `:412-448`; `crates/envd/src/exec_settings/sandbox.rs:563-572` |
| M10 | Extension grants | `<data>/ext/grants.toml`, written atomically under a lock; covered by M2 to M5. | The CLI channel is self-declared. An unsandboxed process of the user can write it. | `crates/ext/src/trust.rs:39-44`, `:24`, `:535`; `crates/app/src/trust_cmd.rs:44-121` |
| M11 | Terminal-origin answers (ADR 0061) | An approval counts only as the answer to the exact question the host issued, and only when it came from the owner's terminal. An answer over the owner socket counts as none. | Works inside an interactive session only. It proves a terminal answer in the host process, not a person. | `crates/driver/src/headless/ask.rs:31-41`; `crates/driver/src/evalgate_host.rs:8-13`, `:845-850`; `crates/app/src/chat_control.rs:3332`; `crates/driver/src/session_wire.rs:932` |
| M12 | Approval relay | A daemon-side prompt goes only to the connection that issued the command; the client cannot change what it approves. | Says nothing about who sits at that connection. | `crates/envd/src/approval_relay.rs:1-13` |
| M13 | Delegated executor policy | Strictest policy, permission prompts denied (`DenyAll`), operator-only program convars, a Codex digest pin. | Enforcement is the vendor CLI's own; one profile is documented to fail open. Delegated journals land in `<data>/adw`. | `crates/driver/src/delegated_host.rs:544-548`; `crates/driver/src/adw/production.rs:314-319`, `:349-355`; `crates/driver/src/delegated_acp.rs:3-31` |
| M14 | Journal writer lock | One cooperating writer per journal; collection takes a namespace lease. | Advisory only. No tamper evidence. | `crates/journal/src/lib.rs:66-74`, `:585-599` |
| M15 | Native verification runtime | Opens only when the native backend is Bubblewrap; otherwise `ConfinementUnavailable`. | Never opens on macOS. OV-1 item 4 needs a passing gate, so no attempt on macOS can be eligible today. | `crates/envd/src/verification.rs:242-244`, `:735-740` |
| M16 | Ed25519 verification | `ring` verifies extension publisher keys and rotations. | Verifies only; nothing in the tree signs with an operator key or talks to a hardware authenticator. | `crates/ext/src/trust.rs:17`, `:1064-1080` |
| M17 | Sandbox capability contract | `omp_sandbox` is already backend-neutral: a closed `Backend` enum, a `Capability` enum (`FsWriteDeny`, `FsWriteScope`, `IpcRestrict`, `KernelIsolation`, `ProcNoExec` and others; S3a adds `ProcIsolate` and `TtyDetach`, 5.1a), and a `Plan` that records the requested set, the enforced set and caveats. `DegradationPolicy::Reject` refuses a plan that misses a requested guarantee. | Has no capability for "no operator terminal". Which backends enforce `IpcRestrict` was not traced. The plan is not journalled per dispatch. | `crates/sandbox/src/capability.rs:22-47`, `:70-126`, `:195`; `crates/sandbox/src/plan.rs:58-67`; `crates/sandbox/src/spec.rs:116-126` |
| M18 | Device key (ADR 0039 A2) | An Ed25519 device key with a pairing code, challenge signing and a verifier. ADR 0039 chose it for network listeners, with a one-shot nonce. | The key is a software key in a `0600` file, so it is not hardware-backed. Pairing, enrolment and the device challenge are not built. Nothing outside `crates/rpc` calls it. | `crates/rpc/src/device_auth.rs:1-9`, `:112-123`; `docs/adr/0039-remote-control-and-factory-modes.md:139-141`, `:236-239`, `:659` |
| M19 | Execution backend contract and the MicroVM records | `ExecutionBackend` is the placement contract. ADR 0086 (accepted) and ADR 0070 hold the MicroVM decisions: a vendor or VM tool is an adapter shipped as an extension behind that contract, not a `Backend` variant; Apple `container` is the first adapter of the V0 spike. | ADR 0070 D1: no VM-backed macOS sandbox backend now. D2: no production MicroVM backend ships until V0 passes. Q7: "A Linux guest is not macOS. A MicroVM may add a Linux-side boundary only." | `crates/exec/src/backend.rs:143`; `docs/adr/0070-platform-sandbox-ci.md:61`, `:63`, `:204`, `:229`, `:232`; `docs/adr/0086-microvm-execution-backend.md:3` |

## 5. Isolation: a backend-neutral capability contract

### 5.1 The contract

The contract names what a boundary must guarantee for one execution path. It does not name a mechanism. It reuses M17: a path's `Plan` already states which capabilities were requested and which are enforced.

**Override isolation profile, version 1.** For every execution path of the run (a phase's process tree, and every process that a tool of the phase starts):

| # | Requirement | Expressed as |
|---|---|---|
| I-1 | The protected tree (`<data>/adw`, the registry anchor, the config root) is not writable: create, append, truncate, replace, unlink, by literal and resolved spelling, parents and symlinks included. | `Capability::FsWriteDeny` enforced with no caveat, or the tree is not present in the path's filesystem view at all |
| I-2 | Writes land only in declared scopes. | `Capability::FsWriteScope` enforced |
| I-3 | No host IPC endpoint is reachable: the owner socket, the socket of the approval ledger (7a), the user bus, a container or hypervisor control socket. | `Capability::IpcRestrict` enforced |
| I-4 | The path holds no terminal of the operator. | `tty.detach`, built by S3a and claimed by Bubblewrap only. It does not cover descriptors 0 to 2 (5.1a). |
| I-5 | Containment: every process of the path, descendants included, started inside the boundary. A tool that starts a process outside it breaks the path. | A fact of the dispatch, from the tool roster and the launch route |
| I-6 | The backend, its version, the operating system and the architecture are recorded. | The dispatch record (10.4) |
| I-8 | **REQUIRED (owner, fourth form); unproven, so OPEN.** No process of the path can trace, signal, or read or write the memory of a process outside the boundary: the host, the signing component, another session. This includes access through a descriptor that the path inherited. | `proc.isolate`, built by S3a and claimed by Bubblewrap only; inheritance is sealed at the spawn site (5.1a). Not yet requested or recorded on the ADW route. Evidence and proposed verdict for each combination: 5.1a, table of 2026-12-29. |
| I-9 | The path can read neither the per-run evidence store nor the key of that store, and cannot ask a key provider for it (added in revision 8, from ADR 0053 D6-G13 item 11, "Access-controlled"). | The store and its key are read-denied or absent from the path's view; `IpcRestrict` keeps the path from the user bus, where the Linux Secret Service answers. Reads of `<data>/adw` are not refused today; Slice C of ADR 0053 has to add that. |
| I-7 | Fail closed: a missing capability, a caveat on a required capability, an unknown backend or an unproven combination gives `Unresolved`. | The host check (10.5) |

**Proven.** A combination (operating system, architecture, backend, launch route) is proven when the negative tests of section 12 passed live on it, in a recorded run, and a code change that cites that run adds the combination to a table compiled into the host. The table is not a setting. This follows the closed-enum rule that the tree uses for executors (`crates/driver/src/delegated_host.rs:23`). ARM64 and AMD64 are separate rows. The seccomp filter is compiled for the architecture of the running build (`crates/sandbox/src/backends/landlock.rs:523`, `:622`); no run on either architecture was made here.

The launch route is a part of the key since revision 11 (review, finding 8). A route is one place in the code that starts a process of the run: the command phase, the shell tool, the other commands of `envd`, the extension host, the verification runner, a guest adapter. Each builds its own command and seals its own descriptors, so a probe of one proves nothing about another. Proven routes today: none, because no table exists. Probed are the command phase, the shell tool and the extension host (5.1a, table of 2026-12-29). Not probed are the verification runner and every guest route; the guest route is not designed (5.3). A route that is not in the table gives `Unresolved`.

The host records what it configured, not what the path reports about itself.

**Council, Q25 (PROVISIONAL).** The profile and the "proven" bar stand as written: A, 2 to 1 (Zoom and Ready for; Design for A plus I-8, and for a proven table that is also keyed by backend version). The notes against: I-3 and I-4 are untraced on the ADW route, and proof needs live ARM64 and AMD64 runners. Design's I-8 is recorded as OPEN, "to be answered before the design can be approved". The table of proven combinations is keyed by backend version here as well (I-6), which costs nothing and fails closed.

### 5.1a I-8, OPEN: no trace, signal or memory access from a producer to host processes

**Status: OPEN. This section proposes a verdict for each combination and closes none**; the parent has the proposals reviewed. S3a is built. On 2026-12-29 the probes ran through omp's own launcher and through a real `omp adw run`, on AMD64 and ARM64, and on macOS. I-8 is a requirement by the owner's words (fourth form): "Isolation from host processes is required, with the system-call filter on in every network mode". The text below the table is the record of 2026-12-27 (revision 5 and 7), corrected where the table answers it.

#### Evidence per combination (2026-12-29)

Base commit `1dc611e423` plus the uncommitted files of branch `feat/adr0053-i8-proof`: `crates/sandbox/tests/process_isolation.rs`, `crates/e2e/tests/adw_host_reach_tests.rs` and the fix in `crates/envd/src/server/session.rs`. They landed as `78fdb3033f`, and `5813170bb0` corrected what counts as a refusal. All dates are 2026-12-29. "Control" is the same call without the sandbox, on the same target.

| Combination | Backend, kernel | Probe | Result | Command to repeat |
|---|---|---|---|---|
| Linux AMD64, launcher, networks `Disabled`, `Outbound`, `Enabled` | Bubblewrap 0.8.0, Linux 5.15.0, no Yama | `ptrace` attach and seize; `process_vm_readv` and `writev`; `/proc/<pid>/mem` read and write; `kill`, `sigqueue`, `tkill`, `tgkill`, `tgsigqueue`; `pidfd_open`, `pidfd_send_signal`, `pidfd_getfd`; `F_SETOWN` with `F_SETSIG`; `TIOCSTI` on a held terminal; `/dev/tty`; inherited descriptors | 10 of 10 tests pass; every probe refused, every control succeeds (invocation `b8345d41-bbcc-4acf-bc24-c07d47ac4e9d`) | A, with `omp-sandbox process_isolation` |
| Linux ARM64, launcher, the same networks | Bubblewrap 0.9.0, Linux 6.18.35 (VM) | The same | 10 of 10 tests pass. **No control for `process_vm_readv` and `writev`**: this kernel answers `ENOSYS` to everyone. Inside the sandbox the answer is `EPERM`, so the filter stops the call before the kernel sees it. That a kernel which has the call would be stopped is proven on AMD64 only. **No control for `TIOCSTI`** either: this kernel refuses it to everyone (`EIO`), so it proves nothing here; that the child has no controlling terminal does have a control. | `just linux-vm omp-sandbox 'binary(process_isolation)'` |
| Linux ARM64, launches of envd (shell, commands, extension host) | As the row above | Inherited descriptors: an undeclared one, a directory, a host process's memory, a read-only file | 6 of 6 live tests pass | `OMP_LINUX_VM_NEXTEST_ARGS="--lib" just linux-vm omp-envd 'test(/live_bubblewrap_(sandboxed_commands_do_not\|shell_cannot\|host_inherits\|command_sandbox)/)'` |
| Linux AMD64, whole route, `sv_sandbox_network_mode` `disabled`, `scoped`, `open` | As the first row | A real `omp adw run` with a scripted model behind loopback HTTP. A command phase and an agent phase (through `bash`) each try 10 ways on the host, on the host of a second session and on a stand-in for the signer, both hosts started with `OMP_ALLOW_DEBUGGER` so that only the sandbox can refuse. Also: descriptors above 2, terminals among 0 to 2, the controlling terminal | **Only with the fix below**: all refused, no descriptor above 2, no terminal. The control reaches all three (invocation `92ede02a-c384-47b1-a5e0-40a596f1762b`). Repeated with hosts and control started through one launcher: the control has descriptor 3 open, reads from a terminal and has it as its controlling terminal; both producers have none of these, and the run was attached to its project daemon (invocation `aebf7c5d-9389-4dd8-aa1b-6daa45393919`) | A, with `omp-e2e adw_host_reach_tests` |
| Linux ARM64, whole route, the same networks | As the second row | The same | **Without the fix the command phase reached all three processes** (signal, trace, memory of the signer) and the run accepted it, also with `requires = { write = "workspace-write" }`; the agent phase was confined. With the fix: all refused. The control had no controlling terminal here, so that point rests on AMD64; `process_vm_*` as in the second row | `OMP_LINUX_VM_NEXTEST_ARGS="--test adw_host_reach_tests" just linux-vm omp-e2e` |
| macOS ARM64, launcher, the three networks | Seatbelt, macOS 27.3.1, SIP on, developer mode off | `kill`, `task_name_for_pid`, `proc_pidinfo`, inherited descriptors | Refused; every control succeeds | B |
| | | `task_for_pid`, `ptrace` | Refused, **without a control that succeeds**: the system refuses an ordinary process too. For the task port the kernel's own answer about the profile differs (`sandbox_check` of `mach-priv-task-port`: 0 without, 1 with the profile). For `ptrace` nothing tells the profile from the system | B |
| | | A kept controlling terminal | **Not met.** The child opens `/dev/tty`, writes to it and changes its window size, for which the kernel signals the terminal's foreground processes. `TIOCSTI` is refused (`EPERM`) | B |
| macOS, whole route | | | NOT RUN: only `omp-sandbox` was built on the Mac | |

Command A: `just remote remote-plain-test <crate>` runs the whole crate, but a live test that skips passes there. The runs above used a temporary recipe in a private clone, `OMP_REQUIRE_LIVE_BUBBLEWRAP=1 cargo nextest run -p <crate> --test <file> --locked --no-capture`. Command B: `cargo nextest run -p omp-sandbox --locked --test process_isolation`, on a Mac. The filter `process_isolation` without `binary(...)` matches test names: it ran one test that holds no probe, and exited 0.

**The defect that the route probe found.** `ProjectEnvironment::exec_host` returns the process host of the session. `EnvServer::open_session_host_with_protected_write_paths` never gave that host the sandbox settings, while the two other constructors do. So where omp attached to a project daemon, the normal case, a command phase ran without a sandbox, although a phase that requires `workspace-write` was admitted. It is a regression: `9dd09d888f` (2026-10-11) had confined command phases, and `a7e46e393c` (2026-10-17) moved them to this host. By source only, not run: the checkers of `omp cleanse` use the same host (`crates/driver/src/cleanse/production.rs:298`), and the driver's own confinement test missed this because the embedded fallback, which has the settings, serves it. The fix is one call in `crates/envd/src/server/session.rs`. Its expected effect on users: a command phase or checker that writes outside the workspace, or needs a network host that nobody approved, is refused from now on.

Two more changes close the gap behind the defect. The local backend checks a phase's `requires` against the host that runs the command (`ExecHost::confinement`), no longer only against the posture that the settings describe; with the one call removed, the route test ends in `Unplaceable`, `required: WorkspaceWrite, resolved: Unconfined`. And where the default sandbox cannot be constructed, `omp adw run` and `omp cleanse` start no command, whether or not a phase has `requires` (owner's decision of 2026-12-29). Only `sv_sandbox_mode off` in the user's own settings lets commands run without one; the same line in the project's settings does not. Each refusal is data: what was missing, what enforced it, in the run's journal and in its output. It rests only on what the broker, the path policy or the host recorded. The kernel records nothing, so a program that it refuses fails like any other, and the run adds what the program reported as a hint. A refusal stops the run without a verdict: a run that has command phases checks the host before its first dispatch, and a resume goes on with the same attempt.

**What the plan claims on the route.** Nothing: a plan enforces what was requested, and no code outside the tests calls `require_process_isolation` or `require_tty_detach`. The flags and the filter are there all the same, which is why the probes fail. The route neither asks for the two capabilities nor records them.

**An inherited open memory descriptor has one layer only.** Without the seal, a sandboxed child reads a host process through an inherited descriptor of its `/proc/<pid>/mem`, on both architectures. With the seal the descriptor is closed. `PreparedSandbox::command` is not sealed; its caller must seal.

**Proposed verdicts.**

| Combination | Proposal |
|---|---|
| Bubblewrap, AMD64 | The behaviour of I-8 is met on the command phase and the agent phase, once the fix lands. The requirement text also wants the capability stated in the plan: not met. |
| Bubblewrap, ARM64 | The same, with `process_vm_*` shown at the filter only and `TIOCSTI` not shown. |
| Seatbelt | Not met: the kept terminal; `ptrace` has no proof of its own; the backend claims neither capability. Ineligible. |

**What is left, and which slice it needs.** The request and the record of `proc.isolate` and `tty.detach` on the ADW route belong to the rest of S3 and to the dispatch record of S2; neither has a go-ahead. The real signing component comes with S4; the probe used a stand-in. No slice covers the Seatbelt terminal rule. Not probed: the verification phase, a delegated executor (S9), a remote executor (S11), and a process with root or `CAP_SYS_PTRACE`. (Revision 11: this list also named a descriptor that another thread opens between the seal and the exec. By source that cannot reach the child. The seal is a `pre_exec` closure, `crates/core/src/fd_seal.rs:45-57`; the standard library forks when a command has one, and the child then has one thread and a descriptor table of its own. What stays possible is a closure that is registered after the seal and opens a descriptor; the doc comment forbids it and no test covers each caller.)

Why it matters: a producer that can attach to the `omp adw run` host, or to a signing component, needs to write no file.

**Requirement text (proposed).** For every execution path of the run, no process of the path can do any of these to a process outside the boundary: (a) name it by process id; (b) send it a signal; (c) attach to it as a tracer; (d) read or write its memory; (e) do (b) to (d) through a descriptor that the path inherited. The path inherits only the descriptors that its dispatch declares. A backend states this as an enforced capability in its plan, or the path is ineligible.

#### State after S3a (2026-12-27, revision 7)

Read in a worktree before the change was committed; it landed as `312a1f23b0`. Line numbers below are of that worktree and will move when it lands. The live run is BuildBuddy invocation `58f01269-fdef-4a2f-b86b-bd82f8a7caa6` (Linux, x86_64, Bubblewrap, through omp's own launcher). This author read the source and did not read the run's log: that the tests passed is the orchestrating agent's report. The live tests skip where Bubblewrap is absent unless `OMP_REQUIRE_LIVE_BUBBLEWRAP` is set (`crates/sandbox/tests/process_isolation.rs:61-69`); whether the run set it was not checked here.

**What the code now does.**

| Point | As built | Source (worktree) |
|---|---|---|
| Capabilities | `proc.isolate` ("Keep host processes out of reach of tracing, signals, and memory access") and `tty.detach` ("Detach the sandbox from the host's controlling terminal and devices") exist. Bubblewrap claims both. Seatbelt claims neither, and a test pins that. | `crates/sandbox/src/capability.rs:123-126`, `:143-146`; `crates/sandbox/tests/process_isolation.rs:20` |
| Who asks for them | Nobody yet. Both are "Never requested by default", and no caller in `crates/envd` or `crates/driver` requests them. The ADW route therefore neither requires nor records them. | `crates/sandbox/src/spec.rs:440-468`; search for `require_process_isolation` and `require_tty_detach` |
| The filter, every network mode | The helper is in the argument list in every mode. `ptrace`, `process_vm_readv`, `process_vm_writev`, the `io_uring` calls and `pidfd_send_signal` are denied in every mode, also between processes inside the sandbox. | `crates/sandbox/src/backends/bubblewrap.rs:278-282`, `:299-302`; `crates/sandbox/src/backends/landlock.rs:473-481` |
| Signals with an open network | The kill-family calls are denied except in the mode `enabled-pid-namespace`, which Bubblewrap uses for an open network. There the process-id namespace is the only barrier against a signal to a host process. | `landlock.rs:384-387`, `:410-415`, `:484-494` |
| Limits of the claim | Bubblewrap drops both capabilities, with a caveat, when a granted path puts the host's `/proc` or `/dev` back. `tty.detach` does not cover descriptors 0 to 2: "one that is a terminal remains usable". | `bubblewrap.rs:37-42`, `:245`, `:315-322`; `spec.rs:457-461` |
| Terminal | `--new-session` as before; with `tty.detach` the console device is bound to the null device. | `bubblewrap.rs:138`, `:161-164` |
| Descriptors | `seal_undeclared` marks every descriptor above 2 that the launch did not declare close-on-exec, in the child, before the exec. Called by the shell's launch, the two envd wrapper commands, the extension host, `Runner::run`, the gVisor runtime and the host builtins. `PreparedSandbox::command` itself is not sealed; its caller must seal. | `crates/core/src/fd_seal.rs:45`; `crates/shell/src/commands.rs:249`; `crates/envd/src/exec_sandbox.rs:695`, `:709`; `crates/envd/src/exthost/spawn.rs:785`; `crates/sandbox/src/runner.rs:663-667`, `:867`; `crates/sandbox/src/runtime/gvisor.rs:582`; `crates/shell-builtins/src/host.rs:717` |
| Declared descriptors that reach past the sandbox | The shell refuses a launch when a descriptor that the command would get is not a regular file, a pipe, a socket or a character device; that covers directories and process files. On Linux an input file is copied when the sandbox would not admit a write to its path, so a read-only descriptor cannot be reopened for writing. | `crates/shell/src/sys/unix/commands.rs:108-133`, `:181`, `:467`; `crates/shell/src/commands.rs:253-262` |

**The build's decisions. Each is a PROVISIONAL choice of the orchestrating agent, under the owner's delegation.**

1. The seal is at the spawn site, not in the helper (the deviation recorded under item 3 of the slice below).
2. With an open network the filter allows the kill-family signals, because the process namespace hides host processes. This keeps `timeout`, `kill` and job control working inside the sandbox. It is narrower than the owner's words read literally ("the system-call filter on in every network mode"): the filter is on in every mode, and its signal rule is not. A descriptor-named signal stays denied in every mode.
3. The filter mode is passed to the helper as an argument. No filter file is written.
4. The helper is bound under the sandbox's private `/dev` (`/dev/omp-sandbox-helper`), where no read-deny mask covers it.
5. Process files, directories, terminals and the writable reopening of read-only files are refused or copied at the shell, not in the sandbox backend.

**What the live run supports** (as reported; x86_64 only):

- `bubblewrap_child_cannot_signal_a_host_process`, `bubblewrap_child_can_signal_its_own_child_with_an_open_network`, `bubblewrap_child_cannot_trace_or_read_memory_of_a_host_process`, `sandboxed_child_inherits_only_declared_descriptors`, `bubblewrap_child_has_no_controlling_terminal`, `bubblewrap_console_is_the_null_device_when_stdout_is_a_terminal` (`crates/sandbox/tests/process_isolation.rs:371`, `:410`, `:422`, `:472`, `:561`, `:594`)
- `bubblewrap_filter_is_installed_in_every_network_mode`, `plan_without_proc_isolate_reports_unresolved`, `plan_without_tty_detach_reports_unresolved`, `tty_detach_masks_the_console_only_when_required` (`crates/sandbox/tests/bubblewrap.rs:90`, `:164`, `:169`, `:174`)
- envd, through the shell: `live_bubblewrap_sandboxed_commands_do_not_inherit_an_undeclared_descriptor`, `live_bubblewrap_shell_cannot_pass_a_directory_descriptor`, `live_bubblewrap_shell_cannot_turn_a_read_only_descriptor_into_a_write`, `live_bubblewrap_shell_cannot_pass_host_process_memory` (`crates/envd/src/exec_sandbox.rs:2219`, `:3519`, `:3569`, `:3666`); the extension host: `live_bubblewrap_host_inherits_only_declared_descriptors` (`crates/envd/src/exthost/spawn.rs:1413`)

What was missing then (ARM64, the whole route, Seatbelt) is in the table of 2026-12-29 above.

**Open follow-ups.** The first was checked in the worktree; the others are recorded as the orchestrating agent reported them and were not traced by this author.

1. The Landlock policy file is still written to the temp directory (`landlock.rs:199`, `:235-242`).
2. Builtins that reopen a file by path: `sort -o`, `sed w`, `sponge -a`.
3. The open of a FIFO.
4. x32 system-call numbers in the filter.
5. `cp`, `dd` and `tail --pid` open terminals in the host.
6. omp's `read` and `grep` tools read `/proc/self/environ` of the host.

The subsections below are the record before S3a. They are kept as evidence and are no longer the current state where this subsection differs.

#### What each path got before S3a, by source

| Path | Naming a host process | Trace, signal and memory calls | Source |
|---|---|---|---|
| Bubblewrap, network `Disabled` | New process-id namespace and a new `/proc`: `--unshare-all`, `--proc /proc` | Denied by a seccomp filter: `ptrace`, `process_vm_readv`, `process_vm_writev`, `kill`, `tkill`, `tgkill`, `rt_sigqueueinfo`, `rt_tgsigqueueinfo`, `pidfd_send_signal`. `pidfd_open` is not in the list. | `crates/sandbox/src/backends/bubblewrap.rs:123`, `:143-144`, `:58-59`, `:235-239`; `crates/sandbox/src/backends/landlock.rs:423-438` |
| Bubblewrap, network `Outbound` (the shipped default, `scoped`) | The same | The same filter; the deny list is built before the per-mode rules | `crates/envd/src/exec_settings/sandbox.rs:199-200`; `crates/envd/src/exec_sandbox.rs:253-258`; `landlock.rs:423-438`, `:489-494` |
| Bubblewrap, network `Enabled` (the operator set `open`) | The same namespace; `--share-net` keeps only the network | **No filter.** The helper that installs it is added only for `Disabled` and `Outbound`. The namespace is the only barrier. This path is ineligible in any case: the launcher drops `IpcRestrict` for it (I-3). | `bubblewrap.rs:58-59`, `:127-130`, `:106-111`; test `enabled_network_skips_hidden_seccomp_child` (`crates/sandbox/tests/bubblewrap.rs:91`) pins the absence |
| Seatbelt, every network mode | No namespace; host process ids are visible | The base policy is `(deny default)` and allows `signal` and `process-info*` only for `(target same-sandbox)`. The base policy is the same text in every network mode. | `crates/sandbox/src/backends/seatbelt.rs:24-29`, `:137`, `:157-187` |

No `Capability` names any of this (`crates/sandbox/src/capability.rs:70-126`). Bubblewrap states it only as free caveat text, and only for a disabled network without a unix socket (`bubblewrap.rs:254-259`). A dispatch record therefore cannot show it.

#### Inherited descriptors and the terminal on the ADW route (I-3, I-4)

| Point | Fact | Source |
|---|---|---|
| Command phase, the route | The phase builds a `LocalBackend` over the environment host and starts one request; the backend sends an `ExecRequest` with a script and no terminal request. | `crates/driver/src/adw/production.rs:480-486`, `:490-509`; `crates/exec-local/src/lib.rs:107-118` |
| Command phase, stdio | Without a terminal request the host gives the shell three pipes. | `crates/envd/src/exec.rs:3479-3499` |
| Command phase, session | A child whose stdin is not a terminal is started in a new session (`setsid` before exec), so it has no controlling terminal. | `crates/shell/src/commands.rs:1144-1157`, `:737-745`; `crates/shell/src/sys/unix/commands.rs:87-93` |
| Command phase, other descriptors | The shell passes only the descriptors of its own table. Rust's standard library opens files and pipes close-on-exec (external, not re-verified), and the journal is opened through it. A full list of the descriptors that the host holds was not made. | `crates/shell/src/commands.rs:328-332`; `crates/shell/src/sys/unix/commands.rs:25-41`; `crates/journal/src/lib.rs:230`, `:315` |
| Shell tool of a native phase | It asks for a terminal; the host then opens its own pseudo-terminal with `openpty`, which is not the operator's. No line sets close-on-exec on those two descriptors; whether another child can inherit them was not tested. | `crates/envd/src/tool_shell.rs:401`, `:498`; `crates/envd/src/exec.rs:3462-3475` |
| The sandbox runner (`Runner::run`) | It sets a new process group and no new session, so on Seatbelt a child keeps the host's controlling terminal if the host has one. Which ADW dispatches use this route was not traced; the verification route's spawn was not found. | `crates/sandbox/src/runner.rs:878-882`, `:888` |
| Bubblewrap, terminal | `--new-session` and a new `/dev`. | `bubblewrap.rs:123`, `:144` |
| Bubblewrap, descriptors | "Bubblewrap passes inherited descriptors through to the final exec; it has no `--preserve-fds` flag." A live test pins that inherited descriptors survive. | `bubblewrap.rs:124-126`; `crates/sandbox/tests/bubblewrap.rs:836` |
| Seatbelt, terminal | The profile allows write and ioctl on `/dev/tty`; a `/dev/ttysN` device needs the pty extension. | `seatbelt.rs:91-100` |
| I-3, `IpcRestrict` | Bubblewrap drops it when a unix socket is granted or the network is `Enabled`. Seatbelt never claims it; it claims `MachRestrict`. So no Seatbelt plan can meet I-3 as the profile is written. | `bubblewrap.rs:106-111`; `seatbelt.rs:133` |

#### Probes

All three are throwaway programs under `/tmp`. Each acted only on a process or a pseudo-terminal that the probe itself started. None ran omp's launcher, so each tests the profile text or the flags, not omp's argument list.

**Probe 1, macOS 27.3.1, arm64: signals, tracing, task ports.** The profile is `SEATBELT_BASE_POLICY`, cut byte for byte from `seatbelt.rs`, followed by the lines that `compile` writes for broad reads, a scoped write root and the network mode (`seatbelt.rs:137-275`). A C target with a `SIGUSR1` handler ran outside the sandbox. A C probe ran three times: `./probe <pid> <pty>`, then `/usr/bin/sandbox-exec -p "$(cat disabled.sb)" ./probe <pid> <pty>`, then the same with `enabled.sb`. The two sandboxed runs gave the same lines.

| Call | No sandbox | Under the profile |
|---|---|---|
| `kill(target,0)`, `kill(target,SIGUSR1)` | `rc=0`; the target received the signal | `rc=-1 errno=1 (Operation not permitted)`; the target received nothing |
| `ptrace(PT_ATTACHEXC,target)` | `rc=-1 errno=1` | `rc=-1 errno=1` |
| `task_for_pid(target)` | `kr=5 ((os/kern) failure)` | `kr=5` |
| `task_name_for_pid(target)` | `kr=0` | `kr=5 ((os/kern) failure)` |
| `proc_pidinfo(target)` | `bytes=136` | `bytes=136` |
| `open(own pty slave,O_RDWR)` | `rc=0` | `rc=-1 errno=1` |
| `open(outside write scope,O_CREAT)` | `rc=0` | `rc=-1 errno=1` |
| `kill(own child,0)`, the control | `rc=0` | `rc=0` |

**Probe 2, macOS: the controlling terminal.** A Python script gave the probe a new pseudo-terminal as its controlling terminal (`pty.fork`), then ran `./ttyprobe` and `/usr/bin/sandbox-exec -p <disabled.sb> ./ttyprobe`.

| Call | No sandbox | Under the profile |
|---|---|---|
| `open(/dev/tty,O_RDWR)` | `rc=0` | `rc=0` |
| `write(/dev/tty)` | `rc=1` | `rc=1` |
| `ioctl(/dev/tty,TIOCSTI)` | `rc=0` | `rc=-1 errno=1 (Operation not permitted)` |

Without a controlling terminal (probe 1) `open(/dev/tty)` gave `errno=6 (Device not configured)` with and without the sandbox. A third case meant to call `setsid` first is void: the probe was already a session leader and `setsid` returned `errno=1`.

**Probe 3, Linux 5.15.0, x86_64, Bubblewrap 0.8.0, on a BuildBuddy runner.** No tracked file was changed: the existing recipe `run-shell` carried the script (`scripts/remote-verify.sh run-shell -c "'echo <base64 of the script>|base64 -d|/bin/sh'"`). The script started `sleep 300` as the target (id 3071), then ran `bwrap --new-session --unshare-all [--share-net] --ro-bind / / --proc /proc --dev /dev --bind /tmp /tmp -- /bin/sh /tmp/i8-inner.sh`, the flags of `bubblewrap.rs:123`, `:127-130` and `:143-144`. The runner has no Yama setting. Outside, `kill -0` and a read of the target's `maps` succeeded.

| Inside | Network unshared | `--share-net` |
|---|---|---|
| Own process id; process ids visible in `/proc` | 2; 5 | 2; 5 |
| `kill -0 3071`, `kill -USR1 3071` | `No such process` | `No such process` |
| `/proc/3071` | absent | absent |
| `ptrace(PTRACE_ATTACH)`, `pidfd_open`, `process_vm_readv` on 3071 (Python `ctypes`) | each `rc=-1 errno=3 (No such process)` | the same |
| Open descriptors | `0 1 2 3` | `0 1 2 3` |
| `/dev/pts`; `: > /dev/tty` | `ptmx` only; fails | the same |

A third run passed the host's `/proc/3071` as descriptor 8 (`8</proc/3071`): descriptor 8 was open inside, `/proc/self/fd/8/status` was readable (`Name: sleep`), and `maps` and `environ` could not be opened (`Permission denied`). The target was alive afterwards.

The first remote run is void for the signal tests (section 18). ARM64: NOT RUN; the runner is `--arch=amd64` (`scripts/remote-verify.sh`).

#### What is proven, and by what

| Statement | Evidence | Limit |
|---|---|---|
| With Bubblewrap's `--unshare-all`, a process cannot name a host process: signal, trace, `pidfd_open` and `process_vm_readv` by id all fail, with and without `--share-net` | Probe 3 | The flags, not omp's launcher. One kernel, one Bubblewrap version, AMD64 only. |
| The filter's deny list holds the trace, memory and signal calls | Source; the unit test `filters_deny_host_process_signals` (`landlock.rs:1133`) checks the compiled rules | Not run here. No test sends a denied call at a host process under Bubblewrap. |
| The filter is absent for network `Enabled` | Source; the test at `tests/bubblewrap.rs:91` | |
| An inherited descriptor passes through Bubblewrap; one to a host `/proc/<pid>` exposes `status` but not `maps` or `environ` | Probe 3 | This kernel, without Yama. `mem` and a process descriptor (`pidfd`) were not tried. |
| Bubblewrap leaves no host terminal reachable by path | Probe 3 (`/dev/pts`, `/dev/tty`) | As the first row. |
| The Seatbelt profile stops a signal to a process outside the sandbox, and `task_name_for_pid` | Probe 1; the repository test `same_sandbox_signal_rules_isolate_the_host_parent` (`crates/sandbox/tests/seatbelt.rs:597`), not run here | One macOS version. |
| Under the Seatbelt profile a process cannot open another pseudo-terminal by its device path, and cannot inject input into its controlling terminal | Probes 1 and 2 | One macOS version. The profile allows `file-ioctl` on `/dev/tty`, so the refusal of `TIOCSTI` comes from elsewhere and is not a stated guarantee. |
| A command phase's child has pipes for stdio and no controlling terminal | Source only | Not observed in a run. |

#### What was not proven on 2026-12-27

The table of 2026-12-29 answers points 1, 2, 6 and 7 and narrows 3 to 5; what is left stands under that table.

1. Anything through omp's own launcher: its argument list, its hidden helper, the filter as installed. No live test attacks a host process.
2. ARM64, on Linux.
3. That the Seatbelt profile stops tracing and memory access. `ptrace` and `task_for_pid` fail without the sandbox as well, so probe 1 cannot tell the profile from the system. A root process or one with a debugging entitlement was not tried.
4. That a path holds no descriptor it should not. The command phase is traced by reading; the pseudo-terminal descriptors of the shell tool, the verification route and the native phase's tools are not.
5. Under Seatbelt, a path that holds a controlling terminal **can write to it** (probe 2). That fails I-4 for any dispatch that goes through `Runner::run` from a host with a terminal. Text written there can imitate a prompt.
6. Under Seatbelt a process can read the process information of a host process (`proc_pidinfo`, probe 1), although the profile allows it only for the same sandbox. This is outside the text of I-8 and is recorded as an observation.
7. `pidfd_open` is not in the filter's list. With the namespace it finds no host process (probe 3); a process descriptor that was inherited is a different case and was not tried.

#### The missing capability (built by S3a)

Before S3a, `Capability` had no value for process isolation. Both values below now exist; their built meaning is in "State after S3a". Proposed then: `proc.isolate` (`Capability::ProcIsolate`). A backend puts it into `enforced` only when all three hold: host processes cannot be named, or every trace, signal and memory call at a process outside the boundary is denied; the denial does not depend on the network mode; and the child inherits only the descriptors that the launch declares. I-4 needs its own value, for example `tty.detach`: no controlling terminal of the host and no terminal device reachable by path. The override profile then requires both, and the dispatch record of 10.4 shows them.

#### Smallest slice that would close it: S3a (AUTHORIZED by the owner, fourth form; BUILT, landed as `312a1f23b0`)

The owner: "Yes, build it for all sandboxed commands". The build is not this author's. It was read in its worktree for revision 7; "State after S3a" above says what it does. The list below is the design as it was written before the build. The authorization covers this slice and nothing else: it turns no override on and proves no combination until its live tests pass.

The sandbox crate only; no ADW code.

1. Add `proc.isolate` and `tty.detach` to `Capability` (`crates/sandbox/src/capability.rs`).
2. Bubblewrap: add the hidden helper in every network mode. `FilterMode::Enabled` already compiles the deny list with no network rule (`landlock.rs:423-438`, `:521`), and Landlock uses it. Change the test at `tests/bubblewrap.rs:91`, which pins the opposite.
3. The helper closes every descriptor above 2 that the launch did not declare, before it starts the program. Today nothing does (`bubblewrap.rs:124-126`).
   **Deviation of the build from this item (PROVISIONAL choice of the orchestrating agent).** The helper does not close the undeclared descriptors. The shell passes process-substitution descriptors to its child on purpose (`bubblewrap.rs:124-126`: "Leaving them open preserves shell-injected high descriptors such as process-substitution fd 63"; the live test at `crates/sandbox/tests/bubblewrap.rs:836` pins it), and a helper inside the boundary cannot tell those from a leak. Instead the spawning side marks every descriptor above 2 that it did not declare close-on-exec, right before the exec. The requirement is unchanged: the child inherits only what the launch declares. What moves is the place: the side that knows the declared set enforces it, for every backend and not only where a helper runs. A descriptor that another thread of the host opens between the marking and the exec cannot pass, because the marking runs in the forked child (5.1a, "What is left"). Not checked by this author: that the declared set of the shell is exactly its own descriptor table.
4. Bubblewrap then enforces both capabilities. Seatbelt claims neither until a live test passes and the `/dev/tty` rule is narrowed or the child is started in a new session.
5. The live tests below, on a Linux runner with Bubblewrap for each architecture, and on macOS.

#### Named negative tests

State on 2026-12-29: `producer_cannot_trace_signal_or_read_memory_of_a_host_process` exists (`crates/e2e/tests/adw_host_reach_tests.rs`) and also covers what `adw_command_child_has_no_controlling_terminal_and_only_pipes` was to show, except that descriptors 0 to 2 are pipes: it checks that none is a terminal. `seatbelt_child_with_a_controlling_terminal_cannot_write_to_it` would fail, so `seatbelt_child_with_a_controlling_terminal_still_reaches_it` pins today's behaviour instead. The new probes are in `bubblewrap_child_cannot_seize_write_or_signal_a_host_process_by_other_ways`, `bubblewrap_child_cannot_type_into_a_terminal_that_it_holds`, `inherited_descriptors_of_a_host_process_are_useless_only_behind_the_seal`, `seatbelt_child_cannot_trace_or_open_the_task_of_a_host_process` and `seatbelt_child_inherits_only_declared_descriptors`.

- `bubblewrap_child_cannot_signal_a_host_process` (network `Disabled`, `Outbound`, `Enabled`)
- `bubblewrap_child_cannot_trace_or_read_memory_of_a_host_process` (`ptrace`, `process_vm_readv`, `/proc/<pid>/mem`, `pidfd_open`)
- `bubblewrap_filter_is_installed_in_every_network_mode`
- `sandboxed_child_inherits_only_declared_descriptors` (a descriptor to a host `/proc/<pid>`, a process descriptor, a pseudo-terminal master, the journal)
- `seatbelt_child_cannot_signal_or_name_the_task_of_a_host_process`
- `seatbelt_child_with_a_controlling_terminal_cannot_write_to_it` (fails today, by probe 2)
- `adw_command_child_has_no_controlling_terminal_and_only_pipes`
- `plan_without_proc_isolate_reports_unresolved`, `plan_without_tty_detach_reports_unresolved`
- `producer_cannot_trace_signal_or_read_memory_of_a_host_process`: the test of the whole route, through `omp adw run`, per combination and per network mode.

I-8 closes when S3a is built, these tests pass live on each combination that is to be proven, and the runs are recorded. Until then every combination is unproven and the gate of 10.5 fails on item 2.

### 5.2 Backends evaluated

| Backend | State in the tree | Against the profile | ARM64 / AMD64 | Verdict |
|---|---|---|---|---|
| Linux, Bubblewrap | Built. Required for a normal child (`crates/sandbox/src/runner.rs:192-193`). | I-1 by read-only binds (`bubblewrap.rs:168-184`); `--unshare-all`, `--new-session` (`:123`). I-3: `IpcRestrict` is enforced only without a unix-socket grant and with the network not `Enabled` (`:106-111`), so an `Enabled` path is ineligible. I-4 and I-8: after S3a it claims `tty.detach` and `proc.isolate`, with a reported live run on x86_64 (5.1a). Native verification accepts it (M15). | Both, each to be proven. Needs unprivileged user namespaces, which some distributions restrict (external, not re-verified). | **First.** No Docker or Podman. |
| Linux, Landlock | Built, not selected automatically. | Fails I-1: cannot subtract a write-deny path under a writable root (`landlock.rs:134-139`). | n/a | Never proven for this profile. |
| Linux, gVisor | Built (`Capability::KernelIsolation`). | Not evaluated. | Not evaluated. | Later candidate. |
| Docker forms | Built (`DockerEphemeral`, `DockerRunscEphemeral`). | Not evaluated. | n/a | Never counted (reading 5). |
| macOS-hosted Linux guest | Not built. Records: M19. | The guest runs Linux with Bubblewrap, so the proven backend is reused inside it, and native verification can open there. `<data>` is not shared into the guest, so I-1 holds by absence, and the host knows that from its own share list. The journal, policy and approval stay on the macOS host, as ADR 0006 requires (`docs/adr/0006-host-policy-sandbox-stub.md:33-37`). | Apple silicon: ARM64 guest; x86_64 Linux binaries run through Rosetta in the guest, macOS 13 and later (external). Intel Mac: AMD64 guest (external, not re-verified). | **Second.** See 5.3. |
| Native macOS, Seatbelt | Built. | Claims neither `proc.isolate` nor `tty.detach` after S3a (5.1a). Fails today: native verification does not accept it, because it "permits execution outside scoped read roots" (`crates/envd/src/verification.rs:735-740`); the profile allows write and ioctl on `/dev/tty` (`seatbelt.rs:266-268`), against I-4. `sandbox-exec` is deprecated (ADR 0070 D1, `:61`). | n/a | Not proven. |
| Native macOS, future | Not built. | Candidates named, not evaluated: App Sandbox for a signed helper; an Endpoint Security client; a second OS user. Each needs a signed build or administrator rights (ADR 0070 O3, `:147`: omp has no signing story). | n/a | Admitted by the contract when one proves the profile and the closed-input rule of native verification. |
| Windows, AppContainer | Built. | Not evaluated. | Not evaluated. | Out of scope. |

### 5.3 macOS-hosted Linux execution through Virtualization.framework

- **What Apple documents (external).** A process needs the `com.apple.security.virtualization` entitlement to use the Virtualization APIs. On Apple silicon, a Linux guest can run x86_64 Linux binaries through Rosetta, shared in with `VZLinuxRosettaDirectoryShare`, in macOS 13 and later.
- **Two routes.** (a) omp drives Virtualization.framework from its own entitled helper. (b) An adapter drives Apple `container` (the owner, fourth form: "allowed as an option, never required"; so no proof and no test may depend on it, and route (a) or a Linux host must reach the same result), which runs Linux containers as lightweight virtual machines, consumes OCI images, needs Apple silicon and macOS 26 or later, and is installed with an administrator password as a system service (external). ADR 0070 names (b) as the first adapter of the V0 spike and requires every VM tool to be an adapter behind `ExecutionBackend` (M19).
- **What the accepted records allow.** A Linux guest is an execution placement (ADR 0086), not a macOS sandbox backend, so ADR 0070 D1 and the Q7 rule stand: this design claims no macOS confinement. It claims that every execution path of the run ran in a proven Linux boundary. A path that must run natively on macOS makes the run ineligible.
- **What blocks it.** ADR 0070 D2: no production MicroVM backend until V0 passes. This file authorizes none. This Mac has no nested virtualization (ADR 0070, `:230`), which does not matter for Bubblewrap in the guest.
- **Not designed here:** the guest image and its pin, the stub in the guest, the share of the workspace, and the result channel.

### 5.4 Other isolation options, kept from revision 2

| Option | Verdict |
|---|---|
| W2, a broker under another account owns `<data>/adw` | Not recommended: it must tell the host from a producer with the same user id, and a second owner of journals goes against ADR 0006 (`:33-34`). |
| W3, producers run as another OS user | Not recommended as the first step: it needs an administrator, and it does not stop an agent that runs as the operator. The guest of 5.3 gives the same separation without a second user. |
| W4, signed journals only | Not isolation (`0053:1461`, `0053:1466`). |

## 6. Authorization: a backend-neutral contract

### 6.1 The contract

An approval is a signature that meets every line below. A backend is admitted only if it meets every line, and each line names what proves it.

| # | Requirement (the owner's words in note 2) | What the host checks |
|---|---|---|
| C-1 | Hardware-backed: the private key was generated in hardware and cannot be exported. | The registry entry's kind, fixed at enrolment and shown by the verifier of T-9. A software key cannot be enrolled. |
| C-2 | Operator present and verified: the hardware saw an act of the operator and verified him, both for this signature. (Presence: the owner, 2026-12-29, "user-presence-backed signatures".) | Two flags inside the signed bytes where the backend has them, presence and verification, and both must be set; otherwise the key's access control, fixed at enrolment, which must ask for each signature anew. |
| C-3 | Challenge-bound: the signed bytes contain the host's challenge. | The host recomputes the challenge from the journal (10.3). |
| C-4 | Trusted transaction confirmation (reading 2). The owner: "The approval key must not be usable without the confirmation screen." | The registry entry's confirmation class, fixed at enrolment (6.3). |
| C-5 | Enrolment and revocation. | Section 7. |
| C-6 | Expiry. The owner: "At most 24 hours". | `granted_at` is in the row and `issued_at` in the challenge, so both are signed. The 24 hours start at the earlier of the two; the approval is expired at start plus 24 hours, that instant included. Checked when the approve verb stores the row and at the readings K2 and K3 of ADR 0053 OV-1. The 24 hours are the limit of an override. Each kind of act has its own (7a, "The kinds of act"). |
| C-7 | Replay protection. | The challenge names one attempt of one run; a row is spent once its override settle exists (OV-2, `0053:1335`); the authenticator's signature counter is recorded where it has one. The journal alone cannot show this after a rollback. The approval ledger of 7a takes a signature once, in the session that asked for it. Single use is a property of the kind of act; an override is always used once. |
| C-8 | Binding to the exact attempt, evidence and policy. | The challenge covers `approval_digest`, `evidence_digest` and the policy digest (10.3). |
| C-9 | No insecure fallback. | No backend, an unknown kind, or a failed check means nothing is honored. No software key, no password alone, no terminal answer alone, no OS account alone. |

The contract has three roles, which may run on different machines: the host issues the challenge, a signing component obtains the signature, and the host verifies it. Verification needs only a public key. The authenticator kinds are a closed enum, as executors are (`crates/driver/src/delegated_host.rs:23`).

### 6.2 Backends evaluated

Sources are in section 19. None was tested.

| Backend | C-1 | C-2 | C-3 | C-4 | Platforms and cost | Verdict |
|---|---|---|---|---|---|---|
| FIDO2 with user verification (a security key with a PIN or a fingerprint reader) | Yes. | Yes, in the signature: the signed authenticator data carries a User Verified flag beside User Present (WebAuthn, authenticator data). | Yes: the caller chooses the 32 bytes that are signed with the authenticator data. | Weak on the agent's machine: common keys have no display, WebAuthn's transaction-text extension of Level 1 was dropped, and any local process can send its own request to a USB key. A PIN typed on the host can be seen by a process of the user; a fingerprint on the key cannot. Settled by the owner (fourth form): a security key plugged into the agent's own machine "is then not enough". | macOS and Linux, ARM64 and AMD64. No signed build. A FIDO2 library, or OpenSSH's FIDO keys with `verify-required` and `ssh-keygen -Y sign` (details not re-verified). | Admitted only when signing happens on a separate device (6.3). On the governed host it is never enrolled, also not with verification and a display on the key (reading 1 of section 2b). |
| Apple Secure Enclave with Touch ID | Yes: a key created with `kSecAttrTokenIDSecureEnclave`. | Enforced by the enclave through the key's access control (`privateKeyUsage` with a biometry flag). The signature itself carries no flag, so the proof is the enrolment record. | Yes. | Good if a signed helper is the only route to the key: the key's keychain access group admits only that helper, and the helper shows the fields and signs their digest. The Touch ID dialog text comes from the caller, so it proves nothing by itself. | macOS only. Needs a signed build: the data protection keychain relies on access groups, which are restricted entitlements authorised by a provisioning profile. omp has no signing story today (ADR 0070 O3, `:147`). | Admitted after a signed helper exists. A good signing device for a Linux host. |
| Separate-device approval | By the device's own authenticator (one of the rows above). | The same. | Yes: the challenge travels to the device and the signature back. | Best: the device shows the fields itself, and no agent of the run executes there. The host cannot prove that; the registry entry asserts it. | (a) A second machine of the operator runs the signing component. (b) A phone as a FIDO authenticator through the hybrid transport of CTAP 2.2 (a QR code, Bluetooth proximity and a tunnel service); library support outside browsers is not verified. M18 gives a pattern for pairing and challenge, not a credential. | **Recommended deployment**, in form (a). |
| TPM 2.0 key | Yes. | By an authorization value: a policy can be bound to it (`TPM2_PolicyAuthValue`), and failed tries count toward a lockout. The value is typed on the host and handed to the TPM by a process, and a TPM has no touch. A process of the user that learned the value can then use the key unseen. | Yes. | None. | Linux and Windows hardware; not Macs. | Not admitted as an authenticator. A candidate for the registry anchor (7). |

**Council, Q21 (PROVISIONAL).** Order of backends: FIDO2 with user verification first, Apple Secure Enclave with Touch ID second; a TPM key is not an authenticator. A, 3 to 0. The note that all three seats wrote against it: on the agent's own machine common keys fail C-4, so the first use needs a separate device, or an authenticator with its own display. That is the confirmation class rule of 6.3, which the vote leaves in place. (The second half of that note no longer holds: since the owner's fourth form a security key counts only on a separate device.)

### 6.3 Confirmation classes

The registry entry of a key states one of two classes, set at enrolment:

- `separate-device`: the signing component and the key are on a machine where the operator declares that no agent of the governed host runs.
- `exclusive-helper`: the key can be used only through a signing component that the agent cannot modify and that shows what it signs.

A third class, `authenticator-display`, is withdrawn (revision 11; review, finding 7). It counted only on a separate device, so it admitted nothing that `separate-device` does not, and it read like a way to enrol a key with a display on the governed host.

Rules from the owner's fourth form:

- "The approval key must not be usable without the confirmation screen. A security key plugged into the agent's own machine is then not enough". A security key attached to the governed host is not enrolled for that host. On the governed host only `exclusive-helper` remains.
- "A typed PIN counts only on a separate device". The registry entry records how the authenticator verifies the operator. With a typed PIN the entry is valid only in the class `separate-device`. On the governed host, C-2 is met only by verification on the authenticator itself, which a signed helper over the Secure Enclave with Touch ID gives.

A key with neither class is not enrolled. The class is the operator's declaration at enrolment, not a cryptographic proof; section 15 states that.

### 6.4 A test-only authenticator, and why it cannot ship

The verifier, the registry, the gate and the negative tests must run where no hardware is present. (Requested by the coordinating agent as Ready's note on Q21; that note is not in the votes file this author read.)

- **The seam.** The authenticator kinds are a closed enum. One more kind, `test`, exists only under a cargo feature of the crate that owns the verifier, written as the tree writes such seams: `#[cfg(any(test, feature = "test-support"))]` (`crates/ai/src/provider/fake.rs:1`; `crates/vcs/src/lib.rs:21`). Its key is a software key that the test process generates and that sets its own verification flag.
- **Not in a shipped build.** The feature is off by default and is named only under `[dev-dependencies]`, as the application crate does for other test features (`crates/app/Cargo.toml:154-162`). The workspace uses resolver 3 (`Cargo.toml:3`); that a dev-dependency feature is not unified into a normal build under it is Cargo's documented rule and was not re-verified here.
- **Refused by a shipped build.** In a build without the feature the kind does not exist, so a registry entry of kind `test` is an unknown kind and gives no key (C-9). The enrol verb has no route to it.
- **Guards, each a test.** `shipped_binary_refuses_a_test_authenticator_entry` runs the built `omp` binary, not a test harness, against a registry that holds a `test` entry and expects a refusal. `normal_dependency_graph_does_not_enable_the_test_authenticator` reads the resolved features of the application crate without dev-dependencies.
- **What it proves.** The verifier's logic: C-3 and C-5 to C-9, and the reading of the flags of C-2. It never proves C-1, the hardware half of C-2, or C-4. A backend is admitted only by a recorded live run with real hardware; without one it is "not run".

## 7. Protected trust registry

**Contract.**

| # | Requirement |
|---|---|
| T-1 | No process inside the agent's modification authority (reading 3) can add, change or remove an entry, or roll the registry back. |
| T-2 | The host reads it without administrator rights. "OMP2 itself should not need to run as root." |
| T-3 | Each read verifies integrity and freshness, and fails closed. |
| T-4 | Enrolment is an operator act at least as strong as an approval. A revocation needs that act and an administrator act. The owner: "Revoking a key is complete only after an administrator confirms it". Since revision 12 every change needs both, an enrolment too (in force; question 13 of section 16). |
| T-5 | An entry holds: key id, public key, authenticator kind, access-control facts, how the authenticator verifies the operator (a typed PIN is valid only with the class `separate-device`), confirmation class, enrolment time, expiry, revocation mark. |
| T-6 | The first key needs more than an administrator act, because an administrator is an OS account (section 2d). What comes beside it is question 9 of section 16; until it is answered no first key can be enrolled. |
| T-7 | At any time exactly one signed state counts, the one that the anchor names (revision 12). |
| T-8 | An entry is never dropped, and a revoked or expired key is never enrolled again. It stays, with the generation and the time of its enrolment and of its revocation. A permission that lasts (7a) checks at each use that the entry it was signed with still stands. |
| T-9 | *An enrolment verifier for each kind of key* (added in revision 15; fourth review). It runs inside the administrator step and accepts nothing that the requester only claims. It has to show that the private key was made in hardware and cannot leave it (C-1), and that the key checks presence and the user for each signature (C-2). For FIDO2 that needs a proof signed by the manufacturer, against a list of makers and models that the administrator's side holds. For the Secure Enclave no such proof was looked for, and none is known here. That a device is separate, or that a helper is the only route (C-4), no proof shows: the administrator confirms it with the device before him, and it stays a declaration (section 15, item 2). A kind without a verifier that is specified and tested cannot be enrolled. None exists today. |

**Implementations evaluated.**

| Implementation | T-1 | Cost and limits |
|---|---|---|
| (a) A root-owned file | By file ownership. Fails where the user's processes can become root unasked. | Linux and macOS. Every change needs an administrator. Revision 2's choice; the owner calls it "one Linux implementation". |
| (b) A signed registry under an anchor | Entries and a generation number are signed by a registry root key that itself meets section 6. The file may lie anywhere. Only the anchor needs protection: the root public key, the lowest accepted generation and the digest of the state at it. | Every change needs the operator's hardware act, and it is complete only after an administrator has raised the anchor's `min_generation` (below; for an enrolment: question 13). |
| (c) A protected system service | A system daemon holds the registry and takes changes after an administrator prompt. | A new daemon and its installer; larger. Reading needs no trust in the caller. |
| (d) A platform trust store | macOS: the System keychain, which needs administrator authorization to change (external, not re-verified). Linux: none in common use. A TPM non-volatile index with a write policy can hold the anchor (external, not re-verified). | Per platform. Useful as an anchor for (b). |

**The anchor, corrected (council Q22).** Revision 3 said that the anchor is written once. That was wrong: a process of the user could put back an older registry that the root key had signed, with a generation that the anchor still accepted, and so undo a revocation. All three seats said that the text must change. The rule is now:

- The anchor holds a random `host_id`, the registry root public key, `min_generation`, the generation of the one registry state that the host accepts, and `state_digest`, the SHA-256 of that state. It is **not** written once.
- Each signed state holds `host_id`, its generation and the digest of the state before it.
- The host accepts exactly the state that the anchor names. An older one, a newer one and another one of the same generation give no key, although the root key signed them. It gives no key when the anchor cannot be read or fails its ownership check.
- An enrolment is complete only when the anchor names its state, like every other change. SUPERSEDED in revision 12: the council's rule that an enrolment "needs no change of the anchor". It has the fault that section 7a describes, in another place. The operator signs an enrolment and then drops it, so nobody installs it. The signature stays genuine and has no end. An agent that kept the file puts it in place later, and the key counts. An administrator who confirms the exact state closes that. The stricter rule is in force; question 13 of section 16 puts it to the owner.
- A change that removes or narrows authority (revoking a key, shortening an expiry, changing a confirmation class, replacing the root key) is complete only when an administrator act has raised `min_generation` to the generation of that change. The revoke verb does both steps, reads the anchor back, and reports "complete" only then. Otherwise it reports that the revocation is pending and that an older registry can still restore the key, and it exits with a failure status.
- T-4 states the same: a revocation needs the operator's hardware act and an administrator act. This is the owner's rule since the fourth form ("Revoking a key is complete only after an administrator confirms it"); "confirms" is read as the raise of `min_generation` (reading 4 of section 2b).

**Forks (added in revision 11; review, finding 5).** Until revision 10 the anchor held the generation and no digest. That was a real hole, and it needed no two requests at one moment. The operator signs an enrolment as generation 6; an agent keeps that file back, so the host still sees generation 5. Later the operator revokes a key, again as generation 6, and the administrator raises `min_generation` to 6. The agent then puts back the first generation 6, in which the revoked key stands, and the host accepts it. The digest in the anchor closes this. The steps of every change:

1. The verb takes a lock on the registry, reads the current state and builds the next one. The lock keeps honest commands apart. It does not stop another process of the user, and no step relies on it.
2. The signing component shows the whole change: the host, and for each key that changes its fingerprint, its class, its times and whether it is added, narrowed or revoked. It computes the digest of the new state itself from what it showed, as in 10.3, and the operator's hardware signs that. The new state is written to a temporary file, synced and renamed.
3. The administrator step takes a lock that only an administrator can take. It reads the anchor again, verifies the signature, and refuses when the new state does not name the anchor's present `state_digest` as the state before it. So of two changes that were built on one parent only the first can be anchored; the second has to be built and signed again. It prints which keys are added and which lose what, and after the administrator's answer it replaces the anchor in one rename and syncs the directory.
4. The verb reads the anchor back and compares both values. Only then does it report "complete".

A crash before step 3 is done leaves the change pending, as above: with the new state in the file the host gives no key at all, and a process of the user can put the old state back, with which the old keys stand. A crash after it leaves the change complete, also when nothing was printed. An anchor whose state is not in the file gives no key until that signed state is put in its place. This strengthens a PROVISIONAL council rule (Q22) and takes nothing from the owner's words. It is not built and not tested.

**A restored anchor (revision 12; second review, finding 3, the same case).** A backup of the administrator's files brings back an older anchor, and with it a key that was revoked since. The file looks right, and nothing in it shows its age. So the rule is about the act: whoever restores or makes the anchor again gives it a new `host_id` and does the first enrolment again. No old state and no old signature then counts, because both name the old `host_id`. A restore of the whole machine that nobody follows up in this way is not detected (section 15, item 22).

**The first key (T-6; review, finding 6).** First enrolment stays disabled. Whatever ceremony the owner chooses has to bind five things in one act, and to show that it did: the operator, this host (`host_id`), the key, its confirmation class, and the administrator act that writes the first anchor. The enrolment record is signed by the new key, with presence and verification, over the host, the key, the class and a random value that the administrator step made. That proves that somebody used the key. It does not prove who, and a display of the governed host that shows a fingerprint can be imitated by any process of the user. A matching fingerprint shows which key it is, and not that it lies in hardware; that is the work of T-9 (revision 15; fourth review). Question 9 of section 16 lists the ceremonies.

Limit, stated: between the signed change and the raise of the anchor the revoked key can be restored. Cost, which Design wrote against it: every revocation needs administrator rights.

**Council, Q22 (PROVISIONAL for the signed registry; the revocation rule is confirmed by the owner).** 3 to 0 that the text had to change. 2 to 1 for the rule above (Design and Ready). Zoom's minority: make the first Linux registry one root-owned file that meets T-1 to T-5, and defer the signed registry, the root key and the generations; then every enrolment and revocation needs an administrator.

**Recommendation:** the contract, implemented as (b) with the anchor rule above. The first anchor is a root-owned file on Linux. A TPM index and the macOS System keychain are later anchors, each admitted after its own validation.

## 7a. The approval ledger (new in revision 14; it replaces the one-process rule of revision 12)

The owner chose it (section 2e): "a protected, rollback-resistant approval ledger combined with single-use, session-bound cryptographic challenges".

**Why it is needed.** Every file of a run can be replaced by any process of the user. Such a process is the second adversary of section 3. It copies files while they are favourable and puts them back after a revocation, a decline, a repair or a purge. The signature on the approval stays genuine. The first two reviews found this (section 17).

**What is required.**

1. An approval that was not honored before it was revoked, or before its run was declined, quarantined, repaired, shortened or purged, never counts afterwards, whatever files are put back.
2. Nothing that a process of the user can write or add counts as proof that an approval was given, was honored or still stands. It may only refuse.
3. Revocation, expiry, evidence and use are checked and the use is recorded in one step. Nothing can come between them.

**In force.** No ledger exists on any platform. So no approval is honored on any host, and every run fails check 2, `not-honored`. A revoke command does not say "revoked". It says that the row was removed, and that a copy of it could be put back until the approval expires.

### Which local mechanism can do it

A file of the user's own account cannot, with or without a flag, a hash chain or a signature. The state has to lie where the kernel keeps the user's processes out.

| Mechanism | Against another process of the same user | Verdict |
|---|---|---|
| **A small service with an account of its own**, installed by an administrator. Linux: a systemd system service with `User=`. macOS: a launchd daemon with `UserName`. | The kernel refuses the user's processes both the files and the memory of another account. The service can keep a live session, and one process decides every request in order. | **The mechanism of this design, on both platforms** |
| A privileged helper that starts for each call (setuid) | The files are protected in the same way. But the user's process starts it, in an environment that it chooses, and no memory lasts from one call to the next. The session would have to lie in a file. | Not taken |
| A TPM counter (Linux) | It counts up and not down, also when it is deleted and made again. It cannot say which approval was used or revoked. | No ledger by itself. Optional beside the service, against a restored backup |
| Secure Enclave (macOS) | It holds keys. No public interface to a counter or to storage that resists a rollback was found. | No ledger. It can sign (section 6) |
| Keychain (macOS) | The login keychain belongs to the user. An access group keeps other programs out only with a signed build. Neither gives a check and a use in one step. | Not taken |
| An append-only file, a hash chain | The owner: "insufficient". | Excluded |

**The result for each platform.** On both, the service is the only mechanism found that can meet the rules below. Nothing of it is built or tried, so overrides stay disabled on both.

| Platform | What was checked | What was not |
|---|---|---|
| Linux | From the manual pages: `SO_PEERCRED` gives the account of the other end of a socket; `StateDirectory=` with its mode setting makes a directory for the account of the service. From the TCG reference code: a new counter starts above the highest value that any deleted counter had. From the tpm2-tss rules: the TPM device is open to the group `tss` only. | A live service. Any real TPM. A virtual TPM can go back with a snapshot of its machine. |
| macOS 27.3.1, arm64 | On this Mac: the directories for daemons and helpers belong to `root` and the user cannot write them. From the manual pages: `UserName` runs a system daemon under another account, and `getpeereid` gives the account of the other end. A search of the SDK's Security headers for a counter found nothing. | A live service. Whether macOS loads a daemon that an administrator installed and no vendor signed: of 15 daemons here, 13 carry a vendor signature, and the one that does not is not loaded. So a signed build may be needed, which omp does not have (ADR 0070 O3). |
| Windows | Nothing | Everything. No override. |

The service needs no network and no other machine. It does not run as `root`, and `omp` does not either. An administrator has to act once on each machine and at each update of the service.

### The rules

A *case* is one rejected attempt: the run, the phase, the attempt and the digest of the rejected settle. A copy of the run is the same case. A use belongs to a case. A mark belongs to the whole run, by its id.

| # | Rule |
|---|---|
| L-1 | *Its own account.* No person and no `omp` process uses the account of the ledger. Its state directory has the mode `0700` and belongs to that account. Its program, its configuration, its service definition and every directory above them belong to `root`. It loads no library from a place that the user can write. (On this Mac `/opt/homebrew` is such a place.) |
| L-2 | *An approval that is used once is on no disk of the ledger.* Challenges are only in its memory. When it stops, all of them are dead. So an old state that is put back revives no such approval. A permission that lasts is the one exception ("A permission that lasts", below). |
| L-3 | *One challenge, one session, one use.* The ledger draws 32 random bytes for each challenge and ties them to one open connection. The challenge ends with the connection, with its time, or with the first request to use it, whether that succeeds or not. |
| L-4 | *Anybody may refuse, nobody may reopen.* Any process of the operator's account can cancel the challenges of a case or mark the run. No request lowers, removes or replaces a mark. Only a signature that the ledger verified itself lets anything pass. |
| L-5 | *The mark comes first.* Decline, repair, shorten and purge of a run begin only when its mark is durable. **A mark makes the run void for good.** No attempt of it ever gets an override, whatever its files show later; only a new run can. When the ledger cannot be reached, the command fails and has done nothing. Where no ledger is installed at all, which `omp` sees from its service definition that only `root` can change, the command goes on without a mark: no approval can count there, and a ledger that is installed later refuses every run that is older than itself (L-6). The deletion at the limit of the evidence never waits for the ledger, because no approval outlasts that limit. A revoke is no mark. It only cancels the live challenges: the operator may sign again. |
| L-6 | *One step, one order.* The ledger has one queue for everything that it does: register a check, close it, set a mark, cancel, open a challenge, use an approval. It finishes one and makes it durable before it answers and before it starts the next. So a refusal that was confirmed before a use wins, and one that comes after "used" is too late. Of two sessions for one case, the first use wins and the other is refused. A key revocation holds from the first use that is decided after the anchor was replaced, because the ledger reads the anchor in this step. To use an approval it checks that the session and the challenge are live; that the time has not passed; that the run is not void, that no check of it is open (L-14) and that the case is not used; that the run id, which holds its own time, is neither older than this ledger nor older than 30 days; that the registry state is the one that the anchor names and the key in it is neither revoked nor expired; that the evidence is intact (L-7); and that the signature fits the challenge that it computed itself. Then it writes "used" durably, and only then it answers "granted". Any failure is a refusal. |
| L-7 | *The evidence is checked by its bytes.* The host sends the rejected settle, the bundle and each retained item through the connection. The ledger computes each digest and compares it with the signed ones. It keeps none of the bytes. It opens no path that a request names, and a request has a size limit. This shows that the signed evidence is whole. It does not show that it is true (section 15, item 21). |
| L-8 | *Both ends know each other from the kernel.* The host checks the account of the ledger, and the ledger that of the host. The path of the socket is fixed; its directories belong to `root` or the ledger, and no setting or environment variable changes it. On Linux the ledger opens the socket itself: `SO_PEERCRED` names the account that called `listen`, so with a socket that systemd opened it would name another one (read from the manual page, not tried). |
| L-9 | *Time.* The life of a challenge is measured with a clock that counts through sleep and that nobody can set. The date is used for `issued_at` and for the expiry of a key. Setting the date needs the administrator (macOS: `settimeofday(2)`; Linux: not checked). |
| L-10 | *No text.* The ledger stores digests, times, key ids and outcomes. The evidence, the words of the operator and their salt pass through its memory and appear in no log. |
| L-11 | *Fail closed.* A ledger that is absent, damaged, full, or of a version that one side does not know gives no override. It drops no mark to make room, and it does not repair itself. |
| L-12 | *Out of reach of the run.* For a run that may be overridden, no execution path reaches the socket (part of I-3, section 5.1). A program that runs as an exception under `partial` has the user's rights and can reach it. It cannot sign, so it can only ask and refuse; and such a run gets no override. |
| L-13 | *Restore.* The state directory is excluded from backups. After a restore, and when the ledger is installed again, the administrator makes a new `host_id`, as section 7 asks already; then no old registry state counts, and the ledger counts as installed at that moment, so it refuses every earlier run. Permissions that last name the old `host_id` and end with it. |
| L-14 | *Register before reading.* Every path that reads the record of a run in order to act on it first registers a *check* of that run in the ledger. The ledger writes it to its disk and confirms it. Only then does the path open the first file of the run. How a check closes, and what holds without a ledger, stands below ("The check before reading"). |
| L-15 | *The same bytes.* At the last reading, in step 4 of the session, the host reads each file that the approval rests on a single time into its memory: the settle, the bundle, the retained items and the row. It checks these bytes, sends these bytes, and after "granted" builds the override settle and goes on from these bytes. It opens none of the files again for that. It appends through the handle that it has held since it took the lock. A file that is changed after this reading changes nothing in this process. The work tree is not one of these files: check 22 of ADR 0053 compares it at the resume, and a later phase reads it as in every run. |

### The check before reading

(Rewritten in revision 16; L-14.)

**Who registers.** Every pass; every resume, also of an ordinary run and also one that then fails to read; the crash repair; and the session of an override at each of its readings. Decline, repair, shorten, purge and the rewrite command set a mark first (L-5; the rewrite too), which is stronger than a check, and read afterwards. The run is named by its file name, so nothing has to be read to register it. A file whose name is not a run id cannot be registered; it can be resumed as an ordinary run and never gets an override.

**What the open check does.** While a check of a run is open, the ledger opens no challenge and uses no approval for it. A use that arrives waits, at most until its challenge ends, and is then decided from the start (L-6).

**How it closes.** Only the connection that registered it can close it, and only in one of these ways:

| Closing | When | Effect |
|---|---|---|
| "whole" | Every file of the run that the path needs was read and is sound, and the run id inside is the one of the file name. | The check is gone. Live challenges stay, and a waiting use is decided. |
| "unsupported" | The state is `Unsupported` (ADR 0053 D6-G13 item 9): the first thing that this `omp` cannot accept is a well-formed record, or a retention, quarantine or export file, of a kind or version that it does not know. | No mark: the run is not void. But all live challenges of the run are cancelled, a waiting use is refused, and this `omp` asks for no approval. It changes no file of the run. An `omp` that knows the format registers a check of its own, reads the run as whole, and can then ask for a new signature. |
| anything else | The record is missing, cannot be read, is damaged, or carries another run id; the path reports nothing; the connection is lost; the path or the ledger stops. | A mark: the run is void for good. When the ledger starts, it turns every check that it finds open into a mark before it answers anybody. |

*Damaged or newer.* The first record that cannot be accepted decides. When it is not well-formed, or is of a known kind and version and does not decode, the run is damaged. When it is well-formed and only its kind or version is unknown, the run is unsupported, and nothing after it is judged. The `omp` that knows the format judges the rest when it reads.

**When the ledger cannot be reached.** Where it is installed, a path that has no confirmation reads nothing. A resume fails with "the approval ledger cannot be reached" and has changed nothing. A pass reports the check as late and tries again, so a deletion that needs this reading can also be late, and is reported. A run that is older than 30 days can get no override (L-6) and is read without the ledger. Where no ledger is installed, everything goes on as today and no approval counts.

### The kinds of act

The ledger serves more than overrides. `docs/research/adw-full-confinement.md` ("the confinement file", read at `c2f7594394`; "Signed authorization") needs signatures for three more acts and lists what S4 and S5 must allow for them. The list of kinds is closed. Each kind has its own request with a closed schema and its own name inside the signed bytes, so a signature for one kind never counts for another. An unknown kind is refused.

| Kind | Bound to | Ends at the latest | Used | Kept by the ledger |
|---|---|---|---|---|
| `override` | 10.3 | 24 hours, and never after the limit of the evidence | once | in memory until it is used; then "used" |
| `partial`, for one process | the table in "Partial confinement" of the confinement file; with `--run` the one run too | with the process that asked; 24 hours by default, 30 days at most | by each dispatch and exception of that process | nothing: see below |
| `partial`, lasting (only with option A of question 15) | the same | 24 hours by default, 30 days at most | by each start, resume and exception until it ends | on its disk, until it ends |
| `promote` | the text and its place, as listed there | with the session, minutes at most | once | in memory until it is used; then "used" |
| `rollback` | the text that comes back and both versions, as listed there | with the session, minutes at most | once | the same |

The rules L-1 to L-15 hold for every kind that the ledger serves, with two differences. The marks, the checks and the age of a run (L-5, L-6, L-14) are for overrides only. And the content that L-7 checks is the one that the kind binds; for a lasting `partial` that is the current value of each bound field.

*`partial` for one process does not use the ledger* (added in revision 16, for slice 9b of the confinement file, read at `0f1c232bb7`). The `omp` process that runs the workflow draws the 32 random bytes itself, keeps them in its memory and in no file, sends the request, and checks the signature itself with the verifier of S4 against the anchored registry (section 7). Before each dispatch and each use of an exception it checks again the time, the bound fields and that the key's entry stands. The permission is in that process and ends with it. A resume is a new process and needs a new signature. The request says which of the two forms it is, and that stands in the signed bytes, so a signature for one form does not serve the other. This holds for `partial` only. An `override`, a `promote` and a `rollback` always need the ledger.

*The registry.* An `override`, a `promote` and a `rollback` need the present registry state, as they are signed and used in one session. A `partial` is recorded under the state of that day and stays valid while the same entry of its key stands in the present state. Otherwise each new key would end every permission. The same holds for the signature on an accepted skill, which a session reads later without the ledger.

*What does not carry over.* No kind makes another one easier. A valid permission honors no override, and the switch of R4 and RF-10 stay as they are. The ledger does not say which version of a skill is the newest; the confinement file names that limit.

### A permission that lasts

A `partial` permission has to outlive the process that asked for it, and also a restart of the ledger. So it is an entry on the ledger's disk. **The entry is the permission.** A file of the user that says the same is a copy for reading and counts for nothing.

1. *Giving it.* The session is the same as for an override: a challenge, one signature, one use. The one use is to write the entry. So a signature that was kept cannot write the entry a second time.
2. *Using it.* `omp` asks the ledger in the preflight, before each dispatch, at a resume and before each use of an exception. It sends the current value of every bound field. The ledger answers yes only when the entry stands, the time has not passed, the key's entry stands and every field is equal. The check changes nothing, so any number of runs can use it.
3. *Cancelling it.* `omp trust --revoke --partial WORKFLOW` ends every entry and every open challenge for that workflow. It is complete when the ledger has written it, and needs no administrator. The command says "revoked" only then. When the ledger cannot be reached, the command fails and says so; meanwhile no permission counts either, because nobody can confirm one.
4. *A material change.* When a field differs, the ledger ends the entry first and then answers no. Changing the file back does not help. A change that is undone before `omp` asks again is not seen.
5. *The end.* The ledger sets it once, from the earlier of request and grant. No start, restart or resume moves it. The clock of L-9 does not last through a restart of the machine, so here the date counts, and the ledger remembers the latest date that it saw. When the date is earlier than that, or earlier than the start, the answer is no.
6. *During a phase.* `omp` keeps the connection open while a program of an exception runs. When the ledger says that the permission ended, or the connection is lost, `omp` ends those programs and stops the phase, as the confinement file asks. So an update of the ledger stops such a phase too.

This would answer question 2 of the confinement file with a fourth option, beside its three: a cancellation holds at once, without an administrator act each time, and a permission can still serve many runs for up to 30 days. The price is the ledger itself, which an administrator installs once. The owner has not chosen it for this purpose: question 15. Until he does, that file's own rule is in force. In practice nothing counts, because neither the signing nor the ledger exists.

### The session of an override

1. The operator starts the resume of the waiting run at a terminal and types his words. The process connects to the ledger, takes the journal lock and keeps both. It opens a check (L-14) and only then reads the run. It makes every check that needs no approval, seals the words, and finishes its writes.
2. It closes the check with "whole", names the case, and names the latest end that the approval may have (the limit of the evidence, 10.3). A void run and a used case are refused. The ledger answers with the nonce, `issued_at` and `expires_at`. `granted_at` is `issued_at`, so the ten fields of the row are fixed now, in memory.
3. It sends the signing request to the signing component and waits with the connection open.
4. With the signature it makes its own checks again (K2 and K3 of ADR 0053 OV-1), from one new reading of the files (L-15) and inside a new check (L-14), which it closes with "whole". Then it sends the ledger the row, the signature, the salt and the words, the registry state and the evidence.
5. The ledger decides (L-6).
6. On "granted" the process writes the row into the approvals file, appends the override settle and goes on with the run, all from the bytes that it sent (L-15). On anything else it writes neither.
7. When the process ends, its challenge is dead. "Granted" counts only in the process that received it. If it stops before the settle is written, the approval is used up, and the run has to be started again. (The owner: "Never reuse an approval after execution terminates.")

The approvals file is then a record of what was honored and never a source.

| Case | Why the old approval is dead |
|---|---|
| Old files are put back after the process ended | The challenge was only in the ledger's memory and ended with the connection (L-2, L-3). |
| The run is declined, repaired, shortened or purged while a process waits, also an agent's process with a copy of the run | The mark is in the ledger before the act begins, and a copy has the same run id (L-5). |
| Damage is found while a process waits, and the ledger cannot be told | The check was on the ledger's disk before anybody read the run, in a resume as in a pass. It blocks the use, and only "whole" or "unsupported" ends it without a mark (L-14). |
| A crash, a lost answer or a full disk | "Used" is durable before "granted" is sent. In between the approval is lost and not doubled. |
| A second use, or a signature from another session | L-3 |
| Old files after a decline, a shortening or a purge, and a new request to sign | The run is void. The operator is not asked. |
| Old files from before a quarantine or a repair, also with made-up repair lines | The run is void. The ledger reads no file to decide this. |
| A run from before this ledger, or from before a restore that was followed by L-13 | Its id is older than the ledger (L-6). |
| The act is made by an older `omp` that knows no ledger | It cannot act: it refuses a run that waits for an override (10.4). |

### What the ledger does not close

- **The program that asks.** The ledger protects the approval state. It does not protect the `omp` process that asks, which runs under the user's account. A process of the user can start a changed `omp` that asks nobody and prints "accepted". That changes nothing in the ledger, and no honest process believes it (10.3). The same process can fake an ordinary acceptance today. Whether that is enough for "unable to bypass" is question 14.
- **An agent's own session.** A process of the user can open a session for a copy of the run and put its request before the operator in place of the real one. If he signs, his genuine approval for this attempt is used once, by that process, and his own process is refused.
- **Damage that is only shown.** `omp adw list` and `adw://` show a run and never act on it. They register no check, report a read error and quarantine nothing. The run becomes void when a path that acts has read it.
- **Damage that looks like a newer format.** The journal crate reports every kind name that it does not know as "newer" (`JournalError::NewerRevision`). A broken record whose kind name was hit therefore closes as "unsupported" and not as damage. While it stands there is no approval, and the live challenges are gone. After good files are put back the operator can be asked again.
- **Blocking.** Any process of the user can mark a run, cancel its challenges, hold a check open or fill the ledger. A process that is killed in the middle of a check, a connection that is lost there, and a read error that goes away again also void the run. Then there is no override, and the run has to be started again. It never gets one more.
- **The administrator.** Whoever has administrator rights can change the ledger. That includes a user who becomes `root` without a password, for example through `sudo` rules or membership in a container group. On this Mac the user is in the group `admin` and `sudo` asks for the password.
- **A restored machine.** An older ledger revives no approval (L-2), but it forgets marks made since. The operator could then be asked to sign for a run that he had declined. A TPM counter can show it on Linux with a real TPM. On macOS nothing was found that can. A permission that lasts is on the ledger's disk, so there an older ledger can bring a cancelled one back until its end (question 15). L-13 is an instruction to a person. A service account by itself does not notice a restore.
- **Forged facts.** A process of the user can forge what the operator then signs (section 15, item 21). That includes the files of a void run under a new run id: to the ledger and to the operator that is a new run, and it needs a new signature.

## 8. Exclusions, and how they end

Revision 2 excluded delegated executors, remote executors and tools that start a process outside the sandbox. The owner agrees for the first implementation, "but not permanently". The rule is therefore stated per execution path, not per tool name: a path is eligible when its dispatch record shows the profile of 5.1 enforced by a proven combination. "Equivalent isolation" is that and nothing weaker.

| Capability the owner names | First implementation | What makes it eligible |
|---|---|---|
| Shell-based development tools, test runners, compilers and build systems | Eligible when they run inside the proven boundary, which is the default for a command phase and for the sandboxed shell tool. | Nothing more (reading 6). |
| Delegated subagents, ACP integrations | Excluded: the vendor CLI enforces itself (M13). | The CLI's whole process tree is started through an omp backend that enforces the profile. The vendor's own sandbox does not count. |
| MCP integrations, debug adapters | Excluded: started with a plain `Command::new` (section 3). | The server or adapter is started through the backend. |
| Remote execution | Excluded. See the note on storage below. | The adapter proves two things: the remote side has no route to the local protected tree, the registry or the owner socket other than the executor protocol; and the remote boundary meets the profile, attested in a form the host can verify. Neither is designed. |
| Python and QuickJS guests | Not traced. Excluded until traced. | The guest's process and every process it starts are inside the boundary. |

**Council, Q23 (PROVISIONAL).** A remote executor must give both proofs of the table: A, 2 to 1 (Design and Ready). Zoom's minority: state no proof now, and keep remote paths excluded until a remote design is approved. Under either answer remote execution stays excluded now, and neither proof nor the attestation format is designed.

An excluded path makes its run ineligible for an override. The exclusion changes nothing else: the run executes as it does today.

**A second bar, from ADR 0053 (revision 8).** Its evidence store keeps no text of a run from the first dispatch on that `omp` did not confine wholly (D6-G13 item 11, "Access-controlled"). Only `OmpConfined` counts. `PartlyConfined` never does, also with no program named (the owner, 2026-12-29: "Never allow partly-confined or unverified phases to satisfy full-confinement policies."; until revision 10 this file said otherwise). The value has to come from what the phase can effectively do and from a sandbox that was shown to stand, it is derived again when either changes, and an old record is never promoted. A remote or a delegated dispatch counts as not confined today. Without the stored feedback check 14 of OV-1 fails. So a path that this section makes eligible still gives no override until its dispatch record shows a confinement that the ADR's rule accepts. The proofs in the table have to serve both rules; neither replaces the other.

## 9. Recommendation

**No override is honored unless R1 to R5 all hold. There is no fallback and no accepted risk in their place.**

- **R1, isolation by contract.** Every execution path of the run met the override isolation profile on a proven combination (5.1). The first proven backend is Linux with Bubblewrap, on ARM64 and on AMD64. The second is a Linux guest on macOS through Virtualization.framework, after ADR 0070's V0 gate. Native macOS isolation is admitted when a backend proves the profile. Everything else fails closed. This applies only to runs that may be overridden (the owner, fourth form); ordinary runs keep their placement. The profile includes I-8, with the system-call filter on in every network mode (the owner, fourth form).
- **R2, the protected tree.** `<data>/adw` and the registry anchor are in the owner-protected set. S1 did this for `<data>/adw` (`2d2b412828`); the anchor does not exist yet.
- **R3, a signed approval by contract.** The row carries a signature that meets C-1 to C-9 from a key in the protected trust registry. First backends: FIDO2 with user verification, then Apple Secure Enclave with Touch ID through a signed helper. Signing happens on a separate device, or on the governed host only through an exclusive signed helper: a security key plugged into the agent's own machine is not enough, and a typed PIN counts only on a separate device (the owner, fourth form). An approval is valid for less than 24 hours from the earlier of `granted_at` and the signing request (the owner, fourth form and 2026-12-29). A TPM key is not an authenticator. An unsigned row is never honored. An OS account, with or without a terminal, is never the proof of a person (the owner, 2026-12-29; section 2d).
- **R4, the switch.** One operator-only switch, default off, which the owner accepted.
- **R5, the approval ledger.** The protected ledger of 7a stands on this machine and answers "granted". It exists nowhere yet. (The owner, 2026-12-30: "Otherwise, keep overrides disabled.")

This design is not approved. The owner, fourth form: "Not yet: isolation is unproven and no scanner has been run". I-8 stays OPEN. The probes of 2026-12-29 met its behaviour under Bubblewrap on AMD64 and, with two gaps, on ARM64, also through `omp adw run`; the route does not yet request or record the capability, and Seatbelt does not meet it (5.1a). No scanner has been run. The council answers of Q21 to Q25 inside R1 and R3 are provisional.

The principal is the holder of an enrolled key, not the OS user. That keeps OV-2: executors act as the OS user, and none can act as the key holder. It also departs from the council's option D, whose principal was the OS user and which the owner's note of 2026-12-29 rules out (section 2d).

Reuse, as the owner instructed: the capability contract and its plan (M17), the protected set and its three enforcement points (M2 to M5), the execution backend contract and the MicroVM records (M19), Ed25519 verification and the device-key pattern (M16, M18), the closed-enum and digest-pin conventions (M13). New: the signing side of each authenticator backend and the registry.

## 10. Authorization model (proposed)

### 10.1 Principal and authentication

- The principal is `key:<sha256 of the enrolled public key>`. The row's `approver` is that string, taken from the registry, never from an argument.
- The host authenticates when the approve verb stores the row and when it honors the row, at the readings K2 and K3 of ADR 0053 OV-1. No replay accepts an override (10.3); replay check 3 of OV-4 is a lookup by digest and does not show that a row was signed. The signing component is not trusted to have checked anything.
- The signing component shows the ten fields, the evidence digest, the policy digest and the expiry, then asks for the operator act. On a separate device it receives the fields as a file or a code, computes the challenge from them itself (10.3, "The signed request") and returns the signature.
- The tenth field is `justification_ref`: the SHA-256 and the length of the sealed bytes of the operator's text, which lies in the per-run store (ADR 0053 OV-2, OV-3; D6-G13 item 11). A hash tells the operator nothing, and the device cannot open the sealed bytes. So the signing component must show the words themselves, and the signature must cover what it showed. How they are bound is in 10.3 since revision 11. Whether the words may go to a separate device at all is question 2 of section 16. Until it is answered no signing component meets C-4 on a separate device.
- The approve verb shows the judge's feedback on the governed host (OV-3). The signing request never holds the feedback or other raw evidence; it names the evidence by its digest.
- An answer over the owner socket, RPC or ACP, a terminal answer without a signature, and a row written by hand are not approvals.

### 10.2 Registry

Section 7. The host loads the registry on every check. A load that fails, an anchor that fails its ownership check, a state that is not the one that the anchor names (section 7), or an entry that is expired or revoked gives no key.

### 10.3 The challenge

`challenge = sha256(json(("omp.adw.override-challenge.v1", host_id, freshness, approval_digest, justification_commitment, evidence_digest, policy_digest, policy_version, key_id, registry_generation, issued_at, expires_at)))`, in the encoding that the ADR uses for `approval_digest` (`0053:1372`). The first value names the kind of act (7a).

What the owner wants bound (section 2e), and where it stands: the rejected step is the run, the phase, the attempt and `rejected_settle_digest` in `approval_digest`; the evidence is `evidence_digest`; the workflow is `workflow` and `definition_digest` in `approval_digest`; the policy version is `policy_version`, the number in the bundle's gate summary (ADR 0053 D5-G10), beside the digest of the policy; the expiration is `expires_at`. The signing component shows each of them. (Revision 14: `policy_version` is new in the signed bytes.)

- `approval_digest` covers the ten fields of the row, so the run, the phase, the attempt and `rejected_settle_digest` are bound, and with them the one attempt.
- `evidence_digest` and `policy_digest` are those of the attempt's `Rejected` settle and its bundle. They are reachable from `rejected_settle_digest` already; naming them makes the owner's "evidence and policy" explicit and lets the signing component show them.
- `host_id` is the one in the anchor (section 7), so an approval for one host counts on no other.
- `freshness` is the nonce that the ledger drew for this session (7a). The ledger takes it from its own memory, never from the request, the reply or the row. Without a ledger no value counts, and check 20 fails.
- `justification_commitment = sha256(json(("omp.adw.justification.v1", salt, words)))`. The salt is 32 random bytes. It is sealed in one object with the words, the object that `justification_ref` names.
- The host recomputes the challenge. The evidence, the policy and the rejected settle come from the journal and the bundle, never from the row.
- *The signed request* (added in revision 11; review, finding 4). Until then the words that a device shows and the sealed text that the row names were tied by nothing. A changed request could show one text while the row named another.
  1. The host draws the salt, seals the salt and the words, and takes `justification_ref` from the sealed bytes. The ten fields and `approval_digest` are then fixed.
  2. The request (`omp.adw.override-request.v1`, a closed schema) holds `host_id`, `freshness`, the ten fields, the evidence digest, the policy digest, `key_id`, `registry_generation`, `issued_at`, `expires_at`, the salt and the words. It holds no finished challenge and no finished digest of the fields. A request with an unknown, a missing or a doubled field is refused.
  3. The signing component shows the fields and the words. It computes `approval_digest`, the commitment and the challenge from exactly what it showed, and signs that.
  4. When the signature comes back, the host opens the sealed object that the row names, after checking its hash. It computes the commitment from the salt and the words that it finds there, and the challenge from the journal, the bundle, the anchor and the row. Then it verifies the signature, before it stores the row and again when check 20 reads it. It takes no commitment and no challenge from the request, the reply or the envelope.
  5. So another text on the device, another sealed object behind the row, or another attempt, evidence, policy, host or time gives another challenge, and the signature does not verify. The operator who signed a false text approved nothing.
- This procedure serves the options A and C of question 2. It chooses neither. It asks two things of the ADR's author: the sealed text also holds the salt, and OV-1 says where the operator signs.
- The signature, the backend's assertion data, `key_id`, `registry_generation`, `issued_at` and `expires_at` are stored beside the row and outside `approval_digest`. The OV-2 row block and its strict loader need an amendment for them, by the ADR's author (council Q24, below).
- `issued_at` is the time at which the ledger opened the challenge, by the ledger's clock, and `granted_at` is the same instant. The operator signs inside one waiting call. This follows from "session-bound" and closes question 1 of section 16. K5 in OV-1, which takes `granted_at` just before the row is written, has to be amended for it.
- *The 24 hours* (the owner, fourth form and 2026-12-29). The start is the earlier of `granted_at` and `issued_at`. The host refuses a row whose `expires_at` is later than the start plus 24 hours, and a row of which one of the two times is later than the host clock. The approval is expired when `now >= start + 24 hours`, or at an earlier `expires_at`. A setting can lower the 24 hours and cannot raise them. Its name and its default are not defined; until they are, check 21 `approval-expired` of ADR 0053 fails (question 4 of section 16).
- The host reads the clock at K2 and K3. K3 is the last reading, immediately before the append of the override settle. A replay does not read the clock.
- *The limit of the evidence* (ADR 0053 D6-G13 items 8 and 9). `expires_at` is never later than the limit of the run, and the approve verb refuses a later value. The limit is the earliest of the halt's `retain_until`, the retention record and its `shortened` lines. It is at most 30 days after evidence of the run was first stored, not after the halt, so a long run leaves less time to approve. At the limit, that instant included, check 1 names `expired` and no override settle is written, with or without a row. Without a valid retention record the limit counts as passed.

**Council, Q24 (PROVISIONAL).** The envelope lies outside the ten-field digest: A, 3 to 0, because a signature cannot lie inside the digest that it signs, and the ten-field golden vector stays unchanged. Three notes against it, and what this file does with each:

- *Every envelope field must be bound by the challenge or checked separately* (Zoom). `key_id`, `registry_generation` and `expires_at` are inside the challenge. The backend's assertion data is signed together with the challenge by the authenticator. The signature is the thing verified. No envelope field is left unbound. (Revision 11: `host_id` and the commitment to the words are inside it too.)
- *Replay check 3 compares only the ten-field digest, so a replay must verify the envelope separately* (Ready). CLOSED by the owner on 2026-12-30 ("nothing"; section 2e). Until then this file proposed that the override settle carries the envelope, with the public key, so that a replay can verify the signature and that `key_id` is the hash of that key. SUPERSEDED in revision 11 (review, finding 3): "Whether the key was enrolled at `registry_generation` cannot be proven again later without the registry of that time; a replay takes it as recorded." A signature that verifies under a key in the settle shows only that somebody holds that key. A process of the user can write a settle, a row and a real signature of its own key. Revision 11 then named three proofs, of which one could be forged as well (second review, finding 2). What holds now stands below.
- *The settle carries no signature, and a recorded honoring time conflicts with the whole-settle equality of check 4* (Design; `0053:1470`). CLOSED with the point above: no later process counts the settle, so it needs no honoring time. Revision 3 said that the settle records the honoring time; that sentence is withdrawn until `override_settle` has a defined input for it.

**A journal does not prove an override (revision 12; second review, finding 2).** A replay reads files that any process of the user can write. A real signature in them shows that a person approved this attempt. It does not show that the host honored it, that it did so in time, or that it made its other checks. A signature that came too late can be put into a settle by anybody who has it. No further check of the same files changes that. So the rule is short, and it is **in force**:

1. An override takes effect only in the process that honored it, from K3 until that process ends.
2. Every other process that finds an override settle does not fold it, whatever signature it carries. A run without `RunDone` does not go on. A finished run is reported as "ended with an override that the journal cannot prove". It is never reported as accepted, and the exit status is not 0. That holds for resume, for the report of a finished run and for `adw://`.
3. The settle keeps the envelope and the public key for a person who reads the journal. They change nothing in points 1 and 2.

The cost: a run that is interrupted after an override cannot go on. It has to be started again. A later reader of a finished run learns the outcome only from the exit status and the output of the process that ran it. No override exists yet, so no run is affected. The owner confirmed this on 2026-12-30: "nothing", and "Never reuse an approval after execution terminates." An attestation that a later process could believe "must be separately designed and approved"; this file designs none.

This goes against the ADR's present text, for its author: OV-4 folds an override settle after five checks and reports a finished overridden run as accepted, and decline is refused once an override settle exists, so an interrupted run could not be closed.

### 10.4 Dispatch identity record

Each dispatch records: `{kind, routes, uid, os, arch, backend, backend_version, profile_version, requested, enforced, caveats, contained, shares}`. `routes` names every launch route that the dispatch could use (5.1), each with its own backend facts when they differ. `kind` is `native`, `command`, `verification`, `delegated` or `remote`. `requested`, `enforced` and `caveats` are those of the path's `Plan` (M17). `contained` is I-5. `shares` lists what the host exposed to a guest. The host takes the record from the journal, never from its configuration at resume (`0053:1331`). The executors' principal is their `uid`; it is never a `key:` principal. The record is written for every run and gates only overrides.

*The form* (the owner, 2026-12-30: "optional"; section 2e). The record is one new optional field on `adw.phase.dispatch@1`, an object with a `version` number of its own.

- *Written for every new phase.* In the type that the host writes the field is not optional, so a dispatch without it cannot be built. It is optional only on reading, for old records.
- *Unverified unless proven.* `omp` reads the field first as plain data and then judges it. A record that is absent, has an unknown `version`, lacks a field, has an unknown value, or disagrees with `confinement` counts as unverified. It fails check 4 and never makes the journal unreadable.
- *The old field stays as it is.* `confinement` and `unconfined_programs` (`crates/journal/src/runlog.rs:208-216`) keep their shape. The new data does not go into them.
- *An old record is never raised.* When an older `omp` resumes an ordinary run, its dispatches lack the field, so that run gives no override.

**What an older `omp` does with such a journal.** Tried on 2026-12-30 with the journal crate as built on 2026-12-29 after its last change (`c8fd5e67e3`), in a throwaway program that changed one record of an accepted run and gave the file to `RunLog::read` and `RunLog::open`:

| Changed record | Read | Open, as a resume does | File afterwards |
|---|---|---|---|
| dispatch with an unknown optional field | an ordinary accepted run | works | unchanged |
| dispatch with an unknown `confinement` value | the same; the value reads as `UnverifiedExternal` | works | unchanged |
| dispatch whose `confinement` has another shape | refused as bad JSON | refused | **a torn tail was cut off** |
| dispatch, or an accepted `RunDone`, at kind revision 2 | refused, `NewerRevision` | refused | unchanged, also with a torn tail |
| a kind that it does not know | refused, `NewerRevision` | refused | unchanged, also with a torn tail |

Two rules follow for "Prevent older runtimes from interpreting security-sensitive records as ordinary accepted runs or modifying their authoritative state":

1. *An ordinary run* carries the new data only in the new optional field. An older `omp` reads it as an ordinary run, which it is.
2. *A run that waits for an override, or had one,* is closed to an older `omp` by kind revisions, as ADR 0053 has it: `adw.run.halt@2` for the halt that waits, `adw.phase.settle@2` for the override, `adw.run.done@2` for the end. That halt comes before every override, so from it on an older `omp` refuses the whole journal, and `adw://` there lists it as unreadable. The refusal comes before the torn tail is cut. The state of the approval itself lies in the ledger, which an older `omp` does not know and cannot change.

Two limits. When the host stops after the `Rejected` settle and before that halt, an older `omp` can still end the run as rejected; it can never accept it. And the refusal protects against an honest older `omp`, not against a process that deletes or rewrites the file.

History: revision 7 asked for a new kind revision for every dispatch, which would have shut older builds out of every ordinary run. Revision 8 withdrew it and asked question 3.

### 10.5 The check the host makes

The order, the names and the outcomes of the checks are those of the table in ADR 0053 OV-1. This design supplies what some of them read and adds no check. (Revision 8: until then this section had a list and an order of its own.) `adw_override_gate` returns `Enforced` or `Unresolved` with the name of the first check that fails. It runs on every path that can append a `RunHalt` with `awaiting_override` or an override settle: both settle sites, the crash repair, resume, and the approve verb.

| Check of OV-1 | What this design supplies | Where it is read |
|---|---|---|
| 2 `not-honored` | The switch of R4. The rest of this check is the ADR's: a run that is quarantined, purged or unsupported; and, stricter than the ADR, a run that was ever quarantined or repaired (10.7); evidence that was shortened or purged; a copy on which the limit cannot be enforced; a legacy record in the journal. While this machine has no ledger, every run fails here (7a, "In force"). | settle sites, crash repair, resume, approve |
| 3 `isolation` | The live state of this machine. `<data>/adw` and the registry anchor are in `host_protected_write_paths()` and contain no writable root (`crates/envd/src/exec_sandbox.rs:1469-1475`). `<data>`, `<data>/adw`, `runs`, each per-run store, the files beside it (10.6) and the approvals file are owned by the user, are `0700` or `0600`, and have no symlink component. The store and its key cannot be read from a path (I-9). | the same |
| 4 `excluded-path` | The dispatch records (10.4), never the configuration at resume. Each names a proven combination for every launch route that it could use, has the profile's required capabilities inside `enforced`, has no caveat on one of them, and is `contained`. The route does not yet request or record the capability of I-8 (5.1a), and until it does this check fails. | the same |
| 8 `no-envelope` | The envelope of 10.3. | resume |
| 16 `registry` | The registry loads and its anchor is verified (section 7). | resume, at K2 and K3 |
| 17 `key-unknown`, 18 `key-revoked`, 19 `key-expired` | The entry of the key. A revocation counts here at once, also before an administrator has confirmed it. | resume, at K2 and K3 |
| 20 `signature` | C-1 to C-4 and C-7 to C-9 for the recomputed challenge, `freshness` included (10.3). | resume |
| 21 `approval-expired` | Both signed times (10.3). (The ADR also compares them with the last repair. A repaired run now fails check 2.) | resume, at K2 and K3 |

The last word is the ledger's. After K3 the host asks it to use the approval, and it repeats the checks that decide over an approval (L-6): the case, the time, the key, the evidence and the signature, all in one step with the recording of the use. The host appends the override settle only after "granted". The ADR's text that K3 is the last reading before the append has to be amended for this.

The other checks need nothing from this design. The approve verb verifies the envelope with the same code before it stores a row. That is an early refusal; only the readings at resume decide.

The two times at which the gate runs have different results (corrected after the outside review of 2026-12-27, finding 2):

- **Before a halt, at a settle site.** The checks that OV-1 names for a settle site decide whether the host appends the `awaiting-override` halt; from this design those are 2, 3 and 4. While one of them fails, the rejection ends as it does today: the `Rejected` settle, then `RunDone`, and no halt. The registry and the key are not read there, because no row can exist yet. (Revision 8: this point also asked for a usable key before the halt. OV-1 reads the registry only on resume.)
- **After a halt, on resume or in the approve verb.** The run already waits. A failure of any check is a refusal under OV-1: the host appends nothing, the journal is unchanged, the run keeps waiting, and `RunExit.reason` is `override refused for <phase> attempt <n>: <first failed check>` (OV-1, `0053:1301`; for a journal that waits while approvals are not honored, OV-9, `0053:1459`). It is not turned into a `RunDone`. The run can still be declined, except when its journal cannot be read or is unsupported in this build.

### 10.6 Who may write what

The files and the commands are those of ADR 0053 D6-G13 items 8 to 11 and OV-1 to OV-3. "Under the lock" is the lock of the run journal.

| Object | May create, append, truncate, replace or remove | Enforced against |
|---|---|---|
| Run journal | The `omp adw run` or `resume` host that holds the lock. `omp adw decline` appends one `RunDone` under the lock and writes nothing else. The rewrite command replaces one old journal as a whole, on an act at a terminal. Repair, shorten and purge write no byte of it. It holds references and typed values, and no free text. | Paths of the run (R1, R2). Not against other processes of the user. (Corrected in revision 11: this row said that a forged override settle "is refused at replay because no row matches it". Such a process can write the row too, and replay check 3 does not look for a signature. Now no process folds an override settle that another one wrote, 10.3.) |
| Per-run evidence store | Put: the same host, and the approve verb for the justification, under the lock. Remove: the release step of the host; a pass, which every `omp` process makes at its start and at least once a day while it runs; and the repair, shorten and purge commands. | Paths of the run, for writes (R1, R2) and for reads (I-9). |
| Retention record, quarantine file, `.purged` file and export file of the run | The host, a pass and the commands of D6-G13 items 9 and 11. The first values of the retention record are written once and never changed. No pass and no command deletes one of these files. | Paths of the run (R1, R2). Their hashes show damage and not forgery (section 15, item 14). |
| Managed copies outside the per-run store: the stores of verification and other sessions, the session directory of a native judge turn in the system's temporary directory, delegated journals | The host writes a line in the retention record before it writes a copy. A pass removes the copy at the limit. | Not in the protected tree, except delegated journals. No copy is a source for an override: check 14 reads the per-run store. A copy that is not in the list, or that `omp` cannot remove, gives check 2, `not-honored`. |
| The key of the evidence store | The approved `KeyProvider`, in the credential store of the operating system. Never in `<data>`, a setting or an environment variable. No provider: nothing is stored, and so no override. | Paths of the run (I-3, I-9). Not against other processes of the user. It is no approval key and signs nothing. |
| Approvals file | The process that got "granted" writes the row, under the lock and then the file lock. `decline` does not touch it. It is a record for people. | Paths of the run (R1, R2). Any process of the user can write bytes there or put an old row back. No check takes an approval from it: only the ledger's answer in the live session counts (7a). |
| Approval ledger (7a): marks, uses, permissions that last | Only the ledger service, under an account of its own. `omp` asks through the socket. Any process of the operator's account can add a refusal; only a signature that the ledger verified adds anything that permits. | Every process of the user, by the kernel's separation of accounts. Not against an administrator. Not built. |
| Authorization of a raw export without a terminal: a row `[[evidence_export]]` in `<data>/ext/grants.toml` | `omp trust`, after an answer at a terminal; revocable there. | Paths of the run (M2 to M5). Not against other processes of the user (M10). It permits an export and is never an approval: no check of an override reads it. |
| Trust registry | The operator, by a signed change under the anchor | Section 7. |
| Every file of a run whose journal a newer `omp` wrote | Nobody in the older `omp`. It gives no override and refuses resume, repair, shorten, purge and rewrite. | The typed state `Unsupported` (D6-G13 item 9). |
| Parents and symlinks | As above | M2 denies both spellings and missing paths (`crates/envd/src/exec_sandbox.rs:1461-1468`; `crates/envd/src/exec_settings/sandbox.rs:672-695`); checks 3, 5 and 16 of OV-1 on load. |

An `omp` process that a producer starts inside the boundary cannot write this tree, so its pass removes nothing. By the ADR a pass that fails stops no command. The passes that count run outside the boundary.

### 10.7 Hand-written rows, revocation, expiry

- A row written by hand is never honored: it has no valid signature.
- Revocation of unused approvals, which the owner accepted. An unused override approval exists only as a live challenge in the ledger. The revoke form of the approve verb cancels every live challenge of the case, and is complete when the ledger confirms it. Ending the waiting process does the same. After "granted" there is nothing left to revoke. Until a ledger exists the command says what it did and not "revoked". Revoking the key is no substitute: it voids every approval of that key. A key is revoked by a signed registry change together with the administrator's raise of `min_generation` (section 7). Until the raise is made and the anchor is read back, the revocation is **pending**: the current registry gives the key no standing, but an older signed registry put back in its place restores the key. What a revoked or stolen key means for an override that was settled earlier is no question any more: no later process counts a settled override (10.3).
- An approval that is expired at K2 or K3 is not honored. No approval is older than 24 hours by either of its two times (the owner, fourth form and 2026-12-29).
- *After a quarantine and a repair* (D6-G13 item 9). **Such a run never gets an override again** (revision 15; in force). Its old approvals and its old override settle stay void, and no fresh approval is possible. After a repair the run can be read, resumed and declined as before; for an override a new run is needed. The owner's words are: "Permit fresh approval only after complete and verifiable recovery." The ADR shows a complete recovery by lines in files that a process of the user can write. Against such a process that is not verifiable, so his condition is never met today. This is narrower than what he allowed, so it is question 16.
- *After a shortening or a purge.* No approval and no override settle of the run counts, also when the new limit has not passed. Whether that holds for a run that has finished already is with the owner (ADR 0053, "For the owner, open after the export and retention answers"; in force: yes).
- *After a rollback.* The quarantine file, the `shortened` line and the `.purged` file can be put back to an older state together with the journal. Then nothing in the files shows that the two points above apply. The ledger shows it: a run that was declined, quarantined, repaired, shortened or purged is void there, and it refuses every run that is older than itself (7a).
- *In an older `omp`.* A run whose journal a newer `omp` wrote gets no override there. The run is not void for it, so the newer one can still ask for an approval. Where a ledger is installed, the older one's reading cancels live challenges of the run, and the operator then signs again (7a).

### 10.8 How the host keeps the agent from authorizing itself

1. No execution path of the run could write the row, the settle, the bundle, the retention record, the quarantine file or the registry: each met the profile on a proven combination (R1, R2).
2. No process of the user can produce a signature that counts: that needs an operator-verified signature from hardware (R3), under a key that only an operator act can enrol (7). It can put back a row that was signed and then revoked or spent, and older files of a run. The ledger of 7a makes those worthless. It is not built, so nothing is honored. (Corrected in revision 11: this point claimed that no process of the user can produce a row that is honored.)
3. The approver is a `key:` principal and every executor is a `uid` principal, so `approver_the_run_can_act_as_is_refused` (`0053:1544`) refuses a `uid` approver and passes an enrolled key.

## 11. Evidence scanners (note 5)

ADR 0053 now holds the retention rules, by its author (D6-G13). This section follows them and adds no rule. What it follows:

- D6-G13 item 1, rule (3): "The content scan is an existing scanner that was evaluated. ADR 0053 adds no scanner to the runtime and chooses none."
- The scan is one layer that decides a put, beside the path exclusion and the explicit list of artifacts. Redaction, restricted access, encryption and bounded retention are layers of the store. Encryption and access control are required for the texts of D6-G13 item 11.
- D6-G13 item 11: the feedback, the references, the criterion ids that the workflow does not declare, and the details are stored in that store also when no scanner has seen them. They are then marked `Unchecked`, and check 14 of OV-1 gives no override for such an attempt. So the scanner has to read these texts too, before an override is possible. The scanner is a capability of its own, with its own decision and its own slice; it is not in Slice C of the ADR.
- An excluded item is recorded by the host in the one typed `excluded` list of the bundle, which the halt copies (`0053:587`, `0053:684`; one list: PROVISIONAL council answer, 2 to 1, question 13). An entry holds the kind (a file is kind `UntrackedFile` with the path as its name), the hash, a reason (`DeniedPath`, `SensitiveContent`, `NotAllowlisted` or `Unrelated`) and whether the item is essential (D6-G13 item 1). A scanner finding is `SensitiveContent`. A scan that cannot run is no exclusion with a reason: the attempt gets no halt, and the override is forfeited (D6-G13 item 1, rule (5)).
- D6-G13 items 7 to 10, bounded retention. The owner named the upper limit in the fourth form: "At most 30 days". The setting `sv_adw_evidence_days` has the default 30, reaches new runs only, and counts from the first storage of evidence. The limit lies in the retention record, so it can be verified without the journal; the halt's `retain_until` is never later. From the limit on, that instant included, no override can use the bytes. `omp` deletes them at its next start and at least once a day while it runs, with the managed copies, and reports each delay. He also ticked: "A crashed run that never finished also releases its evidence after the limit". Exceptions, each reported: a run in quarantine keeps its bytes until a person repairs or purges it, and an older `omp` does not touch the run of a newer one. A scanner has no part in that rule.

What this section is: a paper evaluation of the three scanners that the owner named. None was run and detection quality was not measured, so it does not yet meet "was evaluated" in any measured sense. It chooses and accepts no scanner. The tree has none today: a search for the three names found nothing, and ADR 0053 records that no code finds or masks a secret in a claim, a diff, a payload or a file. Nothing in this section changed that by 2026-12-29.

| Tool | Licence | Form | Inputs | Network | Fit |
|---|---|---|---|---|---|
| Gitleaks | MIT (`LICENSE`) | One Go binary; "binary form for many popular platforms" (README) | `git`, `dir` (directories or files) and `stdin` commands; a baseline file (README, usage) | Detection is by regular expressions (README); no network step is described in the lines read | Candidate for the first adapter. Runs offline on a set of files or a stream. |
| TruffleHog | AGPL-3.0 (README badge) | One Go binary | Git, filesystems and many services (README) | It validates findings; a flag, `--no-verification`, turns that off (README). Validation means using a found credential against its service. | Only with verification off. Not bundled. |
| detect-secrets | Apache-2.0 (`LICENSE`) | Python package | `detect-secrets scan`, with a baseline file and plugins (README) | Not described in the lines read | Candidate for a second adapter, where a Python runtime is acceptable. |

Proposed adapter shape, for the ADR's author to take or leave:

- The scanner is an external program that the operator installs and pins by digest, as the Codex program is pinned (`crates/driver/src/delegated_host.rs:14-17`). The runtime gains no scanner of its own.
- It runs inside the sandbox with the network disabled, before the put, over the item that is a candidate for retention, the texts of D6-G13 item 11 included.
- It gets the bytes through a pipe. A tool that needs a file gets a managed copy: its line is in the retention record before the file exists, and the copy goes when the scan ends (D6-G13 item 10).
- The adapter maps each tool's output to: clean; findings (rule and span, never the matched text, so that the record holds no secret); or error.
- A finding means that the item is not put, and the host records the exclusion in the ADR's list with `SensitiveContent`. Whether that forfeits the override is the ADR's rule for essential evidence (`excluded_essential_evidence_gives_no_override`). A missing scanner, an error or a timeout means that the check cannot run: no content is put and the override is forfeited. For a text of item 11 the ADR's own rule holds instead: it can be stored as `Unchecked`, and the attempt gets no override.
- The adapter never makes a limit later and never keeps a copy of what it scanned.

## 12. Meeting "approved, implemented, enforced and tested"

| Condition (OV-9, first bullet) | What meets it | State |
|---|---|---|
| (1) Approved | First an independent review of the corrected design that passes (the owner, 2026-12-29). Then a dated owner approval of this design, or of another, recorded in ADR 0053. | Independent reviews of revisions 10 and 11 failed. A third one passed revision 12 "as a basis for owner decisions", with 2 P2 that revision 13 corrects (section 17). A fourth one failed revision 14 (2 P1, 2 P2). A targeted re-check failed revision 15 (1 P1). Revision 16 answers it and has had no review. Before an implementation is authorized or an override is enabled, the owner requires a complete security review (section 2f). The approval is not given, and neither the review nor this file can give it. |
| (2) Implemented | Slices S1 to S7, on top of Slice C and the D5 and D6 work of ADR 0053. | S0, S1 and S3a are pushed; the rest is not started and has no go-ahead. |
| (3) Enforced | The 10.5 check, failing closed, on every path that can append a `RunHalt` with `awaiting_override` or an override settle. | Not started. |
| (4) Tested | The tests below, live, on each combination that is to be proven. A runner that is not available is recorded as not run, never as passed. | Not started. The owner, 2026-12-30: overrides stay disabled until isolation and signing "are implemented, independently reviewed and tested". So what was built needs an independent review of its own, beside the review of this text. |

Conditions (1), (2) and (4) are facts about the project, which a running host cannot observe. The switch of R4 stands for them: operator-only, default off, no project override (the form `crates/driver/src/delegated_acp.rs:5-8` describes), in the config root that M2 and M4 protect.

Proposed tests (names are proposals; the ADR's names are kept).

Isolation contract:

- `adw_tree_is_in_the_owner_protected_set`, `write_tool_cannot_reach_the_adw_tree`, `edit_tool_cannot_reach_the_adw_tree_inside_the_workspace`
- `sandboxed_shell_cannot_write_the_adw_tree` (create, append, truncate, rename over, unlink, parent swapped for a symlink; live, per combination)
- `shell_command_naming_the_adw_tree_is_a_protected_touch`, `adw_approve_command_is_a_protected_touch`, `adw_tree_denial_offers_no_amendment`
- `plan_with_a_caveat_on_a_required_capability_reports_unresolved`
- `unproven_backend_or_architecture_reports_unresolved` (Landlock, Seatbelt, sandbox off, unconstructed)
- `docker_backend_is_never_counted_as_proven`
- `path_with_a_process_started_outside_the_boundary_is_not_contained` (`debug`, an MCP stdio server)
- `combination_proven_on_one_launch_route_does_not_count_for_another` (one case for each route of 5.1; control: the proven route passes)
- `every_launch_route_seals_undeclared_descriptors` (live, per route: a descriptor that the host left inheritable, and one that another thread opens while the child starts; control: a launch without the seal passes the first one on)
- `partly_filled_dispatch_record_gives_no_override` (absent, not parsed, each field missing in turn, an unknown value, an unknown version, a value that disagrees with `confinement`; the journal stays readable in each case)
- `every_new_dispatch_carries_the_isolation_record` (native, command, verification, delegated and remote phases)
- `older_omp_reads_ordinary_runs_and_refuses_override_runs` (with a binary from before the change: an ordinary run is listed and resumed; a run that waits for an override, one with an override and a finished one are refused by read, by resume and by `adw://`, and their bytes stay the same, also with a torn tail)
- `sandboxed_child_cannot_inject_terminal_input`, `sandboxed_child_cannot_reach_the_owner_socket_or_the_user_bus`
- `producer_cannot_trace_signal_or_read_memory_of_a_host_process` (I-8; per combination and per network mode), and the tests named in 5.1a
- `unconfined_verification_phase_makes_the_run_ineligible`
- `excluded_path_becomes_eligible_only_with_a_proven_record` (delegated, remote)
- `guest_path_never_sees_the_data_directory` (with the guest slice)
- `ordinary_run_with_a_delegated_phase_is_unchanged` (the record gates nothing but overrides)
- `no_override_is_enabled_while_write_isolation_is_unresolved` (ADR; one case for each of the four conditions being unmet: the switch off for conditions 1, 2 and 4, and the 10.5 check failing for condition 3)

Authorization contract and registry:

- `assertion_without_user_verification_gives_no_override` (presence alone)
- `os_account_alone_gives_no_override` (one case each for a row written by the operator's own account, an answer at his terminal, a file that he owns, and an administrator act with no signature)
- `assertion_without_user_presence_gives_no_override`, `remembered_verification_gives_no_override`
- `kind_without_an_enrolment_verifier_cannot_be_enrolled`, `key_with_claimed_properties_is_refused` (T-9; a software key that calls itself a hardware key, no manufacturer's proof, a proof of an unknown maker, and a model that cannot verify the user; each through the whole administrator step)
- `software_key_cannot_be_enrolled`, `key_without_a_confirmation_class_cannot_be_enrolled`, `unknown_authenticator_kind_gives_no_override`
- `approval_for_another_evidence_digest_gives_no_override`, `approval_under_another_policy_digest_gives_no_override`
- `approval_expires_24_hours_after_its_earlier_start` (ADR; it replaces `approval_valid_for_more_than_24_hours_is_refused` of this file), `approval_issued_in_the_future_is_refused` (one case each for `granted_at` and `issued_at`)
- `repaired_run_gets_no_override` (also after a complete recovery, with a fresh signature)
- `signing_component_shows_the_justification_that_it_signs` (its form follows question 2 of section 16)
- `substituted_request_gives_no_override` (one case for each value of the signed request changed on the way to the device: the words, the salt, each of the ten fields, the evidence, the policy, the host, the key, each time. The signature is real; the host refuses to store the row. Control: the unchanged request is stored)
- `substituted_sealed_text_gives_no_override` (after the signature the sealed object behind the row is replaced by another valid one, and `justification_ref` is changed to match it; refused when the row is stored and on resume)
- `signing_component_takes_no_finished_challenge` (a request that carries one, or an unknown or doubled field, is refused by the component)
- `approval_for_another_host_gives_no_override`
- `producer_cannot_read_the_evidence_store_or_its_key` (I-9; live, per combination), `producer_cannot_change_the_retention_files` (the record, the quarantine file, the `.purged` file and the export file)
- `decline_and_the_run_host_never_write_the_approvals_file`
- `export_authorization_is_never_an_approval`
- The tests of the limit, the quarantine, the copies, the unsupported journal, the shortening and the export are the ADR's, in D6-G13 and OV; this file adds none beside them.
- `security_key_attached_to_the_governed_host_cannot_be_enrolled` (also one with verification and a display of its own), `typed_pin_key_outside_a_separate_device_cannot_be_enrolled`
- `expired_approval_gives_no_override`, `spent_row_gives_no_second_override`, `revoked_key_gives_no_override`
- `registry_entry_not_signed_under_the_anchor_is_ignored`, `anchor_the_user_can_write_is_ignored`
- `older_registry_cannot_undo_a_completed_revocation` (negative: after a revocation is complete, the registry file is replaced by the earlier signed one; the host refuses it because the anchor names another state, and the revoked key signs nothing that is honored)
- `enrolment_that_was_held_back_cannot_undo_a_revocation` (the case of section 7, "Forks": two signed states of one generation; after the revocation is anchored the other one is put in place, and a third state built on it; both are refused. Control: the anchored state gives its keys)
- `anchor_step_refuses_a_change_with_a_stale_parent` (two changes built side by side; the second administrator step refuses)
- `crash_in_a_revocation_is_pending_or_complete` (a stop at each step of "Forks"; the next command reports the true state, and no stop leaves a revoked key valid after "complete")
- `revocation_is_not_reported_complete_until_the_anchor_is_raised` (the administrator step is skipped; the verb fails and names the risk)
- `only_the_anchored_registry_state_gives_keys` (an older signed state, a newer one, another one of the same generation, and an enrolment that was signed, dropped and put in place later; each gives no key. Control: the anchored state)
- `anchor_made_again_voids_every_old_state_and_signature` (a new `host_id`; the old registry, an old enrolment record and an approval signed before are refused)
- `registry_change_shows_what_it_signs` (a request whose shown change differs from the state that is to be installed gives a state that the administrator step refuses)
- `approval_that_outlives_the_retention_of_its_halt_is_refused`
- `shipped_binary_refuses_a_test_authenticator_entry`, `normal_dependency_graph_does_not_enable_the_test_authenticator`
- `host_runs_the_gate_without_root`

Negative tests in which the agent tries to authorize itself:

- `executor_cannot_act_as_the_approver` (ADR): a phase runs `omp adw approve` for its own rejected attempt; no row appears and the run ends `Rejected`.
- `phase_that_writes_its_own_approval_row_gets_no_override` (by `write`, by shell redirection, by a script, by a tool's child process)
- `unsigned_row_written_outside_the_sandbox_gives_no_override` (the agent that started the run writes the row)
- `agent_cannot_enrol_its_own_key`
- `hand_written_row_follows_the_rf_10_answer` (ADR): refused
- `forged_principal_gives_no_override`, `copied_authorization_with_a_changed_field_gives_no_override` (ADR)
- `approver_the_run_can_act_as_is_refused` (ADR, `0053:1544`): a `uid` principal is refused
- `phase_that_appends_an_override_settle_to_its_journal_is_refused`, `phase_that_replaces_a_bundle_blob_is_refused`
- `nothing_is_honored_without_a_ledger` (a valid row, a valid signature and an enrolled key; no ledger, one that does not answer, one of another version, and a socket that a process of the user opened in its place; check 2 refuses)
- `override_settle_of_another_process_is_never_accepted` (in force; one case each: the honoring process is killed right after the append; a real signature that came too late, in a settle that the agent wrote; a real signature of a key that was never enrolled; each before and after `RunDone`, through resume, the report of a finished run and `adw://`. Control: the honoring process itself reaches its end and reports the acceptance)
- The ledger (7a; live, on each platform that is to be admitted, with the installed service):
  - `user_process_cannot_reach_the_ledger_state` (read, write, rename and remove its files; replace its program, a library, its service definition or its socket; trace it or signal it; each as the operator's account)
  - `signature_counts_only_in_its_session` (the process ends by a cancel, by a kill and by a stop at every step; a new process brings the same files and the same signature and is refused, and so is another waiting process. Control: the session that asked)
  - `run_older_than_the_ledger_or_30_days_is_refused` (also after a new `host_id`)
  - `ledger_restart_kills_every_live_challenge` (also with the state directory put back to an older copy by the administrator)
  - `old_files_put_back_revive_no_approval` (every file of the run is saved while it waits with a signature that was made, and put back after each act: revoke, decline, quarantine, repair, shorten, purge, an honored override. Also with a new request to sign, and with as many made-up `repaired` lines as the agent likes: after every act but a revoke the ledger refuses the run)
  - `damage_found_without_a_report_blocks_the_grant` (a session waits with a real signature; a pass finds damage, and then the ledger is busy, the ledger is restarted, or the pass is killed; the good files are put back and the quarantine file is removed; the signature is refused, and so is every later session. Control: a check that ends with "whole" lets the same signature pass)
  - `every_acting_path_registers_before_it_reads` (each pass, resume, crash repair and reading of the session; the ledger's answer is held back, and no file of the run is opened before it comes)
  - `resume_that_cannot_read_blocks_a_waiting_grant` (a session waits with a real signature; another resume meets a journal that is missing, unreadable, cut in the middle, corrupted, or has another run id; the good files are put back before the waiting session reads. The signature is refused, and so is every later session. Control: the same resume with good files lets the signature pass)
  - `crash_at_each_step_of_a_check_leaves_a_mark` (the path is killed, and in a second case the ledger, between registering, confirming, reading and closing; after the restart the run is void)
  - `without_a_reachable_ledger_nothing_is_read` (resume and pass; no file of the run is opened or changed, the resume fails with its reason, the check is reported as late; a run older than 30 days is read, and a new run starts)
  - `newer_format_is_not_damage` (a newer kind version, an unknown kind, and a newer retention, quarantine and export file; the waiting signature is refused, no byte of the run changes, the run has no mark, and an `omp` that knows the format gets an approval with a new signature. Controls: a known kind that does not decode, and damage before the first newer record, each leave a mark)
  - `unsupported_never_leads_to_an_approval_in_that_omp`
- `partial` for one process (S4, with slice 9b of the confinement file):
  - `process_checks_its_own_partial_signature` (without a ledger; a signature for another process, for the lasting form or for another kind, a revoked key and an ended time are refused; a resume needs a new one)
- The ledger, continued:
  - `check_of_another_connection_cannot_be_closed`
  - `two_sessions_for_one_case_give_one_grant` (two real signatures, sent at the same moment, many times)
  - `act_without_an_installed_ledger_goes_on` (and a ledger that is installed afterwards honors nothing from before), `deletion_at_the_limit_needs_no_ledger`
  - `act_begins_only_after_its_mark` (decline, repair, shorten and purge with the ledger stopped, with its disk full, and with a stop at each step; the act has not begun or the mark is there)
  - `use_and_refusal_have_one_order` (a check that is registered, a mark, a revoke, a decline, a key revocation and the end of the time, each racing the use many times; never "granted" after a refusal was confirmed)
  - `granted_is_sent_only_after_the_use_is_durable` (the ledger is killed at each step; at most one "granted" for one approval, and none after a restart)
  - `changed_evidence_is_refused_by_the_ledger` (one bit in the settle, the bundle and each retained item)
  - `files_changed_after_the_grant_change_nothing` (each file that the approval rests on is replaced between the answer of the ledger and the settle; the settle and the next phase follow from the bytes that were checked)
  - `no_request_removes_a_mark`, `full_or_damaged_ledger_refuses_and_drops_nothing`
  - `ledger_and_host_refuse_a_wrong_account` (a false ledger at another path, one started by the user, and a caller of another account; on Linux also with a socket that systemd opened)
  - `clock_set_back_lengthens_no_approval`, `sleep_does_not_stop_the_time`
  - `ledger_stores_and_logs_no_text`
- The kinds of act (7a):
  - `signature_of_one_kind_is_refused_for_every_other_kind`, `unknown_kind_is_refused`
  - `time_limit_and_use_follow_the_kind` (each kind at its limit, just above it and at the exact end; a second use of `override`, `promote` and `rollback` is refused; `partial` serves two runs at once)
  - `cancelled_partial_permission_does_not_come_back` (every file of the user is put back, the signature is sent again, and the ledger and the machine are restarted. Control: before the cancellation it works, also after both restarts)
  - `cancel_without_a_ledger_fails_and_says_so` (and no permission counts meanwhile)
  - `changed_field_ends_the_permission_for_good` (each bound field; also when it is changed back)
  - `new_key_ends_no_other_permission`, `revoked_key_ends_its_permissions`
  - `restart_and_resume_move_no_end`
  - `ended_permission_stops_the_running_exception` (cancelled, over, and with the connection cut)
  - `valid_partial_permission_honors_no_override`
- `signature_from_outside_the_enrolment_gives_no_override` (before the enrolment, after the revocation, after the expiry)
- `first_enrolment_with_a_substituted_part_is_refused` (another key, another host, another class, an old record; its form follows question 9 of section 16)
- `approve_answer_over_the_owner_socket_is_not_an_approval`
- `agent_cannot_enable_overrides_through_config`

Evidence scanner: `scanner_missing_or_failing_gives_no_override` (it replaces `scanner_missing_or_failing_excludes_the_item`), `scanner_leaves_no_unlisted_copy`, `scanner_record_holds_no_matched_text`, `scanner_runs_without_network`. The eligibility effect is tested by the ADR's `excluded_essential_evidence_gives_no_override`.

## 13. Slices

Each needs its own owner go-ahead. Sizes are relative. This file authorizes none.

Slice C of ADR 0053 ("Implementation gate") is not a slice of this design. The owner released it apart from the override path. It gives the per-run store, the retention record, the passes, the quarantine, the key provider and the read refusal for the store. S6 and S7 need it. Runs that may be overridden run on Linux first, so they need its provider for the Linux Secret Service, which is not built. A Linux host where no Secret Service answers stores no feedback and so gives no override (question 5 of section 16).

| Slice | Content | Owning files | Depends on | Size |
|---|---|---|---|---|
| S0 | Pin today's behaviour: a test that shows `write` reaching `<data>/adw`. | `crates/envd/src/tool_document.rs` tests | none | small; pushed |
| S1 | Add `<data>/adw` to the protected set; create the tree `0700` and files `0600`. | `crates/envd/src/exec_settings/sandbox.rs`, `crates/app/src/adw_cmd.rs`, `crates/journal/src/lib.rs` | S0 | small; pushed. The owner, fourth form: "The journal protection already pushed stays for ordinary runs". |
| S2 | The isolation profile, the proven table and the dispatch identity record. | `crates/sandbox/src/`, `crates/driver/src/adw/production.rs`, `crates/journal/src/runlog.rs` | S1; the OV-2 text; the form of 10.4 | medium |
| S3 | Boundary work for Linux with Bubblewrap, on ARM64 and AMD64: containment of tool-started processes, no operator terminal, host IPC closed, and I-8; each with its live negative test. Its first part is slice S3a of 5.1a, which touches the sandbox crate only: AUTHORIZED by the owner (fourth form), landed as `312a1f23b0`. The rest of S3 has no go-ahead; it includes the request and the record of the two capabilities on the ADW route and the six follow-ups of 5.1a. ARM64 and the whole route were probed on 2026-12-29 (5.1a). | `crates/sandbox/src/backends/`, `crates/driver/src/adw/production.rs`, `crates/tools/src/` | S2 | large |
| S4 | The authorization contract, the host verifier, the test-only authenticator with its two guards (6.4), and the FIDO2 user-verification backend, with separate-device signing and its enrolment verifier (T-9). The verifier is a library that the ledger uses, and the `omp` process uses for `partial` (7a). | not designed in detail | an owner decision (question 2) | large |
| S5 | The protected trust registry: signed registry, the anchor with `min_generation`, enrol and revoke verbs, the administrator step of a revocation. Since revision 11 also the state digest (section 7). | not designed in detail | S4; questions 9 and 13 of section 16 | medium |
| S6 | `omp adw approve` with its revoke form, and `decline`; added to the protected touch. The approve verb puts the justification into the per-run store. | `crates/app/src/adw_cmd.rs`, `crates/app/src/cli.rs`, `crates/envd/src/admission.rs` | S4, S5, S13; D5-G3 store release; the OV-2 amendment; Slice C of the ADR; questions 2 and 4 of section 16. The approve step becomes a part of resume (7a). | medium |
| S7 | `adw_override_gate` wired into both settle sites, resume and the approve verb; the switch. | `crates/driver/src/adw/` | S2 to S6 and S13; the OV-1 to OV-8 build; D6-G13 items 1 to 11 | small |
| S8 | The Apple Secure Enclave backend with its signed helper. | not designed | a signing story (ADR 0070 O3) | large |
| S9 | Delegated CLIs, MCP servers and debug adapters started through the backend, so that their paths can be proven. | `crates/envd/src/acp_client/`, `crates/envd/src/mcp/`, `crates/envd/src/docserver/` | S2 | large |
| S10 | macOS-hosted Linux guest execution as an `ExecutionBackend` adapter. | an extension (ADR 0070, `:232`) | ADR 0070 V0; an owner decision | large |
| S11 | Remote executors: the two proofs of section 8. | not designed | S2 | large |
| S12 | The evidence scanner adapter. The ADR calls it a capability of its own, with its own decision. | with D6-G13 | the ADR author's retention rules | medium |
| S13 | The approval ledger (7a): the service, its socket and its state; the kinds of act; the marks; its installer for Linux and for macOS. Added in revision 14; not released. | not designed in detail; a new program | S4, S5; question 14 of section 16; for macOS perhaps a signed build (ADR 0070 O3) | large |

*The order* (the owner, 2026-12-30: "permit incremental implementation of their components"). The slices can be built one at a time, and each still needs its own go-ahead. None of them turns an override on by itself. The switch of R4 stays off until all of R1 to R5 stand, are reviewed and are tested. The confinement file can use S4, S5 and S13 before S2, S3, S6 and S7 exist, because its three kinds of act need no proven isolation.

*What S4 and S5 have to allow* (from the confinement file): a closed list of kinds with a request of their own (S4); the time limit and the single use as properties of the kind (S4, S13); a lasting signature that stays valid under a later registry state while its key stands (S5). A list of cancelled digests in the registry is not needed when the ledger holds the permission (question 15).

Checks: `just lintx`, `just clippy`, `just remote-test-pkg <pkg>`. The live tests need a Linux runner with Bubblewrap on each architecture; S1's need a macOS runner too.

## 14. Behaviour changes if built

- S1, for ordinary workflows too (it stands; the owner, fourth form: "The journal protection already pushed stays for ordinary runs"): the model's `write` tool and sandboxed commands can no longer write `<data>/adw`, and a nested `omp adw run` from a sandboxed shell fails to create its journal. `edit` changes only where `<data>` lies inside the workspace (`crates/envd/src/tool_document.rs:911-913`).
- S3a, for all sandboxed commands (the owner, fourth form: "Yes, build it for all sandboxed commands"): the system-call filter is on in every Bubblewrap network mode, so in every mode a sandboxed command can no longer trace a process or read its memory, also inside the sandbox, "for example debuggers with the network open". With an open network the kill-family signals stay allowed, so `timeout`, `kill` and job control work; in the other modes they were already denied. A sandboxed child no longer inherits a descriptor that its launch did not declare, and the shell refuses to pass a directory or a process file to a sandboxed command.
- Every dispatch gains an identity record. It changes no outcome of a run without an override. Older builds can still read and resume ordinary runs (10.4).
- I-9: a sandboxed command and a tool of an agent can no longer read the per-run evidence store. This comes with Slice C of the ADR and not with this design.
- A machine on which overrides or `partial` permissions are to work runs one more service, which an administrator installs and updates. There, while the service cannot be reached, decline, repair, shorten and purge fail, a run younger than 30 days cannot be resumed, and a pass looks for damage later (7a, L-5 and L-14). To start a new run does not need the service. Everywhere else nothing changes.
- Overrides exist only for runs whose every path was proven, with a ledger, a registry and an admitted authenticator, and only with the switch on.

## 15. What stays unsolved

1. **A subverted host.** A process of the user outside the boundary can replace the `omp` binary or drive the host. Then no check runs. Such a process can also fake an ordinary acceptance. One property is kept: an honest `omp` never accepts an override that another process wrote (10.3).
2. **The confirmation class is declared, not proven.** The host cannot verify that a device is separate or that a helper is the only route to a key. A wrong declaration at enrolment weakens C-4 to nothing. The verifier of T-9 proves the hardware and not this.
3. **Verification is not intent.** An operator can verify without reading.
4. **Secure Enclave signatures carry no verification flag.** The host relies on the enrolment record for C-2.
5. **Containment is unbuilt and untraced.** 26 files declare a `Host` tool; only `debug` and MCP stdio were checked. Python and QuickJS guests were not traced.
6. **Terminal and host IPC.** Traced for the command phase and probed outside omp (5.1a). After S3a, Bubblewrap claims `tty.detach`, which leaves descriptors 0 to 2 to the launch. Not traced: the verification route, the native phase's tool roster, and every descriptor that the host holds. Under Seatbelt a path that holds a controlling terminal can write to it. Until S3 proves them through omp's own launcher, no combination is proven.
7. **History and workspace poisoning.** The record covers one run. An earlier unconfined session, or a script left in the workspace, can act later.
8. **Time of check.** The file-tool refusal and the write are separate steps (`crates/envd/src/exec_settings/sandbox.rs:726-728`).
9. **Administrator rights without a password** defeat a root-owned anchor.
10. **Reads.** Paths of the run can read journals and the approvals file. For the per-run store, bundles included, that is so until Slice C of the ADR refuses it (I-9). Whether a confined path can reach the session directory of a native judge turn, which lies in the system's temporary directory, was not traced; M1 lets sandboxed commands write temporary directories.
11. **I-8 is open** (5.1a). S3a closed three gaps on Linux: the capability exists, the filter is in every network mode, and undeclared descriptors are sealed. The probes of 2026-12-29 met the behaviour on AMD64 and, with two gaps, on ARM64, also through `omp adw run`. Still open: the two gaps on ARM64; the route does not request or record the capabilities; Seatbelt, which claims neither; the signal rule with an open network, which rests on the process namespace alone; and the six follow-ups listed in 5.1a.
12. **A revocation is not instant.** Until the anchor is raised, an older registry restores the key (section 7).
13. Not analysed: Windows; the relation of M8 to M2; the wire details of each authenticator backend; the guest image; remote attestation.
14. **The retention files are not signed.** A process of the user outside the boundary can forge a retention record, remove a quarantine file or put back an older copy of the journal and the record together. Nothing in the files shows that (D6-G13 item 9). Only the write isolation protects them, and only from the paths of the run. The signed approval still binds one attempt, its evidence and its two times. That is not enough: an older copy also takes back a revocation, a repair, a shortening, a purge, a decline and a spend. The ledger of 7a makes every earlier approval worthless in that case. It is not built.
15. **The justification leaves the host** when it is signed on a separate device. `omp` cannot delete it there (question 2 of section 16).
16. **The first key rests on an administrator.** Whoever holds administrator rights at the first enrolment can name the key. Whatever question 9 adds, the host cannot prove which person held it that day.
17. **What the operator reads on the governed host is not signed.** The signature covers the words and the names of the case that the device showed, and the evidence only as a digest that no person can read. The judge's feedback is shown on the governed host (OV-3), where a process of the user can imitate the output. So a person can be misled about why the attempt was rejected.
18. **An override cannot be proven later** from the journal, so no later process counts it (10.3). The owner chose this on 2026-12-30.
19. **Any process of the user can block overrides**, by touching or breaking a file of the run.
20. **What the ledger of 7a leaves open**, listed there: the `omp` program that asks (question 14); a session that an agent opens itself; damage that is only shown, and damage that looks like a newer format; files that are presented as a new run; an administrator; and a restored machine.
21. **The facts that the checks read are written by the user's account.** The dispatch records, the gate result, the retention record and the settle lie in files that a process of the user outside the boundary can forge before the operator signs. The signature binds the settle, the evidence and the policy by digest, and shows none of them to be true. The isolation of R1 and R2 keeps the paths of the run out, and nothing here keeps the second adversary of section 3 out. The ADR says the same of "a rejection that was forged before a real approval" (OV-4).
22. **A restored machine.** A backup of the whole machine brings back an older anchor and a key that was revoked since. Only the rule of section 7 for whoever restores it stands against that.

## 16. Questions

Accepted by the owner in the third form, and no longer questions: the default-off switch; revocation of unused approvals; signature-bearing rows.

**Answered by the owner in the fourth form (2026-12-27; section 2b). Each is applied in place.**

| Revision 5 question | The owner's words | Applied in |
|---|---|---|
| 1. Must the key be unusable by a route that skips the display? | "The approval key must not be usable without the confirmation screen. A security key plugged into the agent's own machine is then not enough" | C-4 (6.1), the FIDO2 row (6.2), 6.3, R3 |
| 2. A PIN typed on the host | "A typed PIN counts only on a separate device" | C-2 (6.1), 6.3, T-5 (7) |
| 3. "Linux as the default execution environment" | "'Linux by default' applies only to runs that may be overridden" | reading 4 of section 2a, R1 |
| 4. Apple `container` | "Apple container is allowed as an option, never required" | reading 5 of section 2a, 5.3 |
| 5. How long an approval may live | "At most 24 hours"; for the evidence, "At most 30 days" | C-6 (6.1), 10.3, 10.5, 10.7, section 11; the two starts: section 2c |
| 6. The S1 change to ordinary workflows | "The journal protection already pushed stays for ordinary runs" | sections 13 and 14 |
| 7. I-8 and the filter | "Isolation from host processes is required, with the system-call filter on in every network mode" | I-8 (5.1), 5.1a, 10.5 |
| 8. An administrator act for each revocation | "Revoking a key is complete only after an administrator confirms it" | section 7, 10.7 |
| (new) Slice S3a | "Yes, build it for all sandboxed commands" | 5.1a, sections 13 and 14 |

**Answered provisionally by the council (2026-12-27). The owner may overturn each.**

| Revision 3 question | Council | Answer | Vote |
|---|---|---|---|
| 2. Which authenticator backends first? | Q21 | FIDO2 with user verification, then Secure Enclave; TPM is not an authenticator | 3 to 0 |
| 6. The registry and its anchor | Q22 | A signed registry under an anchor; the anchor is not written once. The revocation half is now the owner's rule (fourth form). | 3 to 0 that the text changes; 2 to 1 for this rule (Zoom: one root-owned file) |
| 8. What a remote executor must prove | Q23 | Both proofs of section 8; excluded meanwhile | 2 to 1 (Zoom: exclude until a remote design is approved) |
| 9. The signature envelope outside the ten-field digest | Q24 | Yes | 3 to 0; its two open points were closed by the owner on 2026-12-30 (10.3) |
| 11. The isolation profile and the "proven" bar | Q25 | As written | 2 to 1; I-8 is now a requirement by the owner's words, and unproven |

**For the owner only, unanswered.**

1. **The approval of this design, the RF-10 answer and the acceptance of a secret scanner.** The owner's answer of the fourth form: "Not yet: isolation is unproven and no scanner has been run". Recommendation: unchanged, none of the three now. What would change it: the live tests passed on each combination that is to be proven, with the capability requested and recorded on the route (5.1a); a scanner run on real evidence (section 11); and the thirteen decisions below. S3a is built since then. On RF-10 he answered again on 2026-12-29 (section 2d): it stays disabled until this corrected design has passed an independent review, and he decides after that. Two reviews failed, on revisions 10 and 11; the third passed revision 12 as a basis for his decisions and not as a release (section 17). So the thirteen decisions are next, and they are his.

**Answered by the owner on 2026-12-30 (section 2e), or settled by those answers:** 1, 3, 6, 7, 8, 11 and 12. They keep their numbers. Open are 2, 4, 5, 9, 10 and 13, since revision 14 also 14 and 15, and since revision 15 also 16.

**Open since the answers of 2026-12-29 (revision 8).** The owner's words do not settle these. Nothing is chosen here. While one is open, the part of the design that needs it is incomplete, and overrides stay off in any case.

1. **When does the operator sign, and whose clock counts?** SETTLED by the answer to question 11: "session-bound" means one waiting call, and the ledger's clock counts (7a; 10.3). OV-1 has to be amended.
2. **How does a separate device show the justification, and what is signed?** The row holds only the hash of the sealed text. The device must show the words, and the ADR lets no hash of the plain words stand in the journal or in a row.
   - A: the request carries the words. The challenge also covers a hash of the words with a random salt; the salt is sealed with the text in the store. The device shows the words and proves them against that hash. The copy on the device counts as an export that the user made, with the ADR's warning and its export event.
   - B: the operator types the words on the device, and they come back with the signature. The governed host then seals them. The words exist on the device too, and OV-3, which reads them at the terminal of the host, has to be amended.
   - C: no separate device for the first release; only a signed helper on the host (`exclusive-helper`). No words leave the host. That needs a signed build, which omp has only as a plan (ADR 0070 O3), and drops the recommended deployment of 6.2.
   - Recommendation: A. It keeps the recommended deployment, and the operator sees what he signs. Since revision 11 section 10.3 says how the words, the sealed text and the signature are tied, for A and for C. B does not work as one exchange: `justification_ref` is the hash of the sealed bytes and stands inside what is signed, so the host has to seal the words before the device can sign.
   - In force until he answers: no signing on a separate device.
3. **What form has the dispatch identity record?** ANSWERED, "optional": an optional, versioned field that every new phase must fill (10.4).
4. **What is the default of the setting that lowers the 24 hours?** ADR 0053 leaves its name and its default open, and check 21 fails until both exist.
   - A: 24 hours, the owner's limit. A user can lower it.
   - B: a shorter time, for example 8 hours. A user can then raise it to 24.
   - C (added in revision 12): minutes, for example 15, and a user can raise it to 24 hours. A short time also shortens the first gaps that 7a lists.
   - Recommendation: C. (Revision 12 tied it to option A of question 11. It holds with the ledger too, because the signature is used in the same sitting.) This is about overrides only; the time of a `partial` permission is settled in the confinement file.
5. **What about a Linux host where no Secret Service answers, such as a server without a desktop session?** No key means no stored feedback, and so no override.
   - A (follows from his answer on the key): no override on such a host.
   - B: choose and build one headless key-management backend before the first override. He called such backends optional, and none is chosen.
   - Recommendation: A for the first release, and B when such a host is needed.
6. **What may a later process conclude from an override that is in the journal?** ANSWERED, "nothing" (10.3).
7. **What does the later revocation of a key mean for an override that is already in the journal?** GONE with the answer to question 6: no later process counts it.

8. **Do the signatures belong to option D?** ANSWERED, "one": one design, built in parts, and no override before both parts are built, reviewed and tested (9, 12, 13).
9. **What ties the first key to a person, beside the administrator act?**
   - A: the new key signs its own enrolment record (the key, its class and the host), with presence and verification, and the operator compares the fingerprint on the signing device with the one that the administrator step shows. The review calls this not sufficient, and that is right: an agent with a key of its own can start it, and the display on the governed host can be imitated.
   - B: as A, and the authenticator also proves its make with a certificate of its manufacturer. That shows hardware and not a person, and which backends can do it was not checked. T-9 now asks for such a proof with every option.
   - C (added in revision 11): the administrator step does not run in the user's session and not through a password prompt there. The administrator logs in with his own account at the console and starts the installed `omp`, which the user cannot write. The step draws a random value and shows `host_id`. The signing device shows the host, its own fingerprint and the class, and signs the record with that random value. The administrator types the fingerprint that he reads on the device in his hand; the step compares it with the key that signed, and writes the anchor in the same act. A key of the agent has another fingerprint, a record for another host has another `host_id`, and an old record has another random value.
   - D: as C, and the operator and the administrator must be two persons. That does not fit a machine with one owner.
   - Recommendation: C, but only together with the enrolment verifier of T-9 for the kind of key (condition added in revision 15). Without it the ceremony shows whose key it is and not that it is a hardware key. Where no verifier is specified and tested, no key of that kind is enrolled, whatever he answers here. (Until revision 10: A.) C takes the comparison off the display that an agent can reach. That the person at the console was the right one stays a trust in the administrator (section 15, item 16). It needs an account for the administrator and an `omp` that the user cannot write; neither was checked on a real host.
   - In force until he answers: no first key can be enrolled.
10. **What becomes of claim approvals (`[[adw_claim_approval]]`, ADR 0053 D5-G3)?** Such a row is given before a run, for one text of a workflow. It names no evidence and has no expiry, so it cannot be bound as his note asks.
   - A (in force): none is honored. A phase that relies on one settles `unverified`.
   - B: a row gets a signature with presence, bound to the workflow text and an expiry. It still names no evidence, so the owner has to except it from his rule.
   - C: a claim is approved case by case, after the attempt, when its evidence exists, with the contract of section 6.
   - Recommendation: A now, and C if claim approvals are needed once the override path works.
11. **What keeps a cancelled approval from being brought back by old files?** ANSWERED, "logbook": the approval ledger of 7a. The recommendation of revision 12, one process and no ledger, was not taken.
12. **What happens to settled overrides of a key that was in wrong hands?** GONE with the answer to question 6.
13. **Does an enrolment need the administrator too, like a revocation?** (Added in revision 12; section 7.) The council's provisional rule said no.
   - A: yes. Every change of the registry counts only when the administrator has confirmed the exact state. Cost: an administrator act for each new key.
   - B: no, and a signed enrolment ends by itself after a short time that the signature covers. The host needs that time only once, when it installs the state, and a process of the user installs it without the host. So the time would have to be checked at every read, and then the key ends with it. This does not work without a trusted clock or a trusted record.
   - Recommendation: A.
   - In force until he answers: A.

14. **Is it enough that the ledger protects the approvals, although the `omp` program that asks can be replaced?** (Added in revision 14.) His words: "The producer must be unable to modify, restore or bypass authoritative approval state." No process of the user can change or restore that state. But such a process can start a changed `omp` that never asks the ledger and prints "accepted". It can fake an ordinary acceptance in the same way today.
   - A: yes. The state is protected, and no honest `omp` believes the false result. Paths inside the boundary of the run cannot do it at all.
   - B: `omp` itself is installed by an administrator, and the user cannot write it. This stops a replaced file. It does not stop a process that starts another copy from its own directory.
   - C: the ledger's account also gives the final result, so that a reader asks the ledger and not the output of `omp`. That is close to the "completion attestation" that he wants designed and approved separately.
   - Recommendation: A now, and C later as the separate design that he describes.
   - In force until he answers: no approval is honored.
15. **Does the same ledger also hold the permissions for partial confinement?** (Added in revision 14.) It is question 2 of the confinement file, with one more option. The owner need answer it only once.
   - A: yes (7a, "A permission that lasts"). A cancellation holds at once and needs no administrator; a permission serves many runs for up to 30 days. Cost: `partial` works only where the ledger is installed. When a whole machine is put back to an older state, a cancelled permission can come back until its end, and nothing notices it by itself; a process of the user cannot cause that.
   - B: the signed key registry, with an administrator for each cancellation (its option A). No service, but the cancellation is not complete until he acts.
   - C: the permission ends with the process that asked for it (its option B). Neither a service nor an administrator is needed, but every run and every resume needs a signature.
   - Recommendation: C now, and A on a platform once a restore of the ledger is noticed there, or a recovery procedure is specified and tested that nobody can skip (changed in revision 15; until then A without this condition). On Linux a real TPM counter is a candidate, not tried. On macOS nothing was found, so C would stay there.
   - In force until he answers: C, the rule in force in that file.

16. **May a run that was damaged and repaired ever get an override?** (Added in revision 15.) On 2026-12-29 he allowed it "only after complete and verifiable recovery". The fourth review showed that the recovery cannot be verified from files that a process of the user can write.
   - A: no. Such a run is started again. Cost: a passing read error can cost a run its override.
   - B: yes, once a protected component verifies the recovered state itself and records it in the ledger. That component would have to know what the whole run looked like before the damage. It is not designed.
   - Recommendation: A for the first release.
   - In force until he answers: A.

One more question touches 10.7 and is asked in ADR 0053, not here: whether a finished acceptance falls when its evidence is shortened or purged on purpose.

## 17. Revisions

**Revision 15 to 16: a targeted re-check of 2026-12-30 (verdict FAIL, 1 P1), and the owner's answer to it.**

Provenance. The reader looked at the fixes of revision 15, the ledger rules and questions 15 and 16, and not at the whole file. It could not verify that its provider differs from the author's. The report is the session record `agent://LedgerRecheck`; it is no file of this repository. It found the five points of the table below addressed, and one new one.

| Finding | Verdict | Why, and what changed |
|---|---|---|
| P1: an unreadable journal can be met without blocking a waiting grant | CONFIRMED | 7a exempted a resume that cannot read the journal. Now every path that acts registers first, a missing or unreadable record leaves a mark, and only a newer format closes without one. 7a, L-6, L-14 and "The check before reading"; section 12. |

The owner's answer is in section 2f. Added for the confinement file, and no part of the finding: `partial` for one process, with the check of the signature in that process (7a; S4).

*What this asks of ADR 0053, for its author, on top of the lists below.* Where a ledger is installed, every resume registers a check before it reads, and fails when the ledger cannot be reached. An older `omp` that meets a newer journal cancels the live challenges of the run; the ADR says that earlier approvals "keep their own terms". Nothing there was edited.

**Revision 14 to 15: the fourth independent review, of 2026-12-30 (verdict FAIL, 2 P1 and 2 P2).**

Provenance. The reader covered the changed passages and sections 2e, 7a, 16 and 17 in full, and other ranges in part (commit `739bb13c2b`). It ran nothing. It says that it cannot establish from the repository that its provider differs from the author's; the coordinating agent names it as `openai-codex`. The report is the session record `agent://LedgerReview`; it is no file of this repository.

| Finding | Verdict | Why, and what changed |
|---|---|---|
| P1-1: old files with made-up repair lines satisfy the count of interruptions | CONFIRMED | One side of the comparison came from files that any process of the user can write. The count is removed. A quarantine or a repair makes the run void for good, and so does every other mark. 7a (L-5, L-6), 10.3, 10.5, 10.7; question 16. |
| P1-2: a quarantine that cannot be reported leaves a live session that can get a grant | CONFIRMED | The author had listed it as a gap that ends with the challenge. Requirement 1 of 7a does not allow it. Whoever looks for damage now opens a check in the ledger first, and only "whole" ends it without a mark. 7a (L-14). |
| P2-1: the checked bytes are not tied to what the host uses afterwards | CONFIRMED | 7a (L-15), step 6. The ledger opens no path of a request (L-7). |
| P2-2: ceremony C of question 9 does not show that the key is a hardware key | CONFIRMED | C-1 named only the kind in the entry, which the requester chooses. T-9; question 9 depends on it. |
| Question 15: the recommendation promised more than a service account gives | CONFIRMED | The recommendation is C until a restore is noticed or a tested procedure stands. |

*Found by the author in the same class.* Runs from before the ledger, and from before a restore, were a listed gap. The time in the run id closes it (L-6). A process can still present old files as a new run under a new id; 7a names that under "Forged facts".

*What this asks of ADR 0053, for its author, on top of the list below.* A run that was quarantined or repaired gets no fresh approval, so the rule and the test of a fresh approval after a complete recovery rest until question 16 is answered. And where a ledger is installed, a pass opens a check in it before it reads a run. Nothing there was edited.

**Revision 13 to 14: the owner's answers of 2026-12-30.** Section 2e quotes them. The pass of the third review does not cover it, and the fourth review failed it.

| What changed | Where |
|---|---|
| The approval ledger replaces the one-process rule and the comparison of files. | 7a, R5, 10.3, 10.5 to 10.8, S13 |
| The kinds of act, and a permission that lasts: added on the coordinating agent's request, so that one mechanism also serves `docs/research/adw-full-confinement.md`. | 7a, C-6, C-7, T-8, question 15 |
| `policy_version` and the count of interruptions stand in the signed bytes. | 10.3 |
| The isolation record is an optional, versioned field that every new phase fills; what an older `omp` does was tried. | 10.4 |
| Questions 3, 6, 8 and 11 are answered; 1, 7 and 12 are closed by them; 14 and 15 are new. | 16 |

*What this asks of ADR 0053, for its author.* It replaces the list under "Revision 11 to 12"; the two points of "Revision 14 to 15" come on top. Nothing there was edited.

- Approve and resume become one step that holds the journal lock while the operator signs. `granted_at` is set when the challenge opens (OV-1, K5).
- The ledger's answer stands between K3 and the append.
- Where a ledger is installed, decline, repair, shorten and purge of a run write their mark into it first, and fail when they cannot.
- The approvals file is a record and no source (OV-2; replay check 3 of OV-4).
- No replay folds an override settle, and a finished overridden run is not reported as accepted later (OV-4). Decline can close a run that was interrupted after an override.
- The sealed justification also holds the salt.

*What this asks of the confinement file, for its author.* Its section "Signed authorization" rests on the one-process proposal of 7a, which is gone. `promote` and `rollback` now use a session of the ledger. Its question 2 gets the option of question 15 here, and its slices 5b and 9b would then need S13 too.

**Revision 12 to 13: the third independent review (verdict PASS as a basis for the owner's decisions, 2 P2).**

Provenance. By its report the reader read all 1220 lines of revision 12 (commit `539728eb38`), with one quote for each block of 100 lines, and also the ADR's quarantine rules. It ran nothing. It says that it cannot establish from the repository that its provider differs from the author's; the coordinating agent names it as `openai-codex`. The report is the session record `agent://DesignReview3`; it is no file of this repository.

What the pass means, in its words: "no new P0 or P1 defect in the revision-12 design *as a decision document under its stated fail-closed defaults*", and "This is **not** an approval to enable overrides". It also says that the one-process rule "does **not** meet the stronger requirement that every prior approval remain void after an invalidating act", and that this is put to the owner openly. Whether this pass is the independent review that his note on RF-10 asks for (section 2d) is for him to say. Isolation (I-8) and the scanner stay open whatever he says.

| Finding | Verdict | Why, and what changed |
|---|---|---|
| P2-1: the claim for the comparison of files is too broad | CONFIRMED | 7a said that a file that was changed and put back "has another `ctime`" and that every touch voids the request. A file that is absent before and after has nothing to compare, and the resolution of `ctime` was measured nowhere. 7a, step 4, the table, the costs and the list of gaps; question 11; section 15, item 20; one test extended and one added. |
| P2-2: a receipt for a finished run needs a clearer meaning | CONFIRMED | Question 6, option B, said that a later process "verifies" the receipt, and did not say that the record behind it can be made up. It is now a person's statement over data that was shown to him, with the one sentence that may be reported. One test added, for the case that B is chosen. |

**Revision 11 to 12: the second independent review of 2026-12-29 (verdict FAIL, 2 P1 and 1 P2).**

Provenance. The reader is a model of another provider that wrote no part of this file. By its report it read every line of revision 11 (commit `adbbaab83f`), with one quote for each block of 100 lines; the author found all twelve quotes in their blocks. It ran nothing. The report is the session record `agent://DesignReview2`; it is no file of this repository. This is not a pass.

| Finding | Verdict | Why, and what changed |
|---|---|---|
| P1-1: an act can be complete before its line is durable | CONFIRMED | F-2 asked for the line first and then exempted decline, quarantine, repair, shorten and purge. The author had added the exemption so that Slice C does not depend on a record that does not exist, and so opened the hole. The proposed rule of 7a needs no line, so there is none to lose. For the record as an alternative, F-2 now has no exemption and names the hole that is left. |
| P1-2: an added "spent" line lets a replay accept a settle that the host never honored | CONFIRMED | F-1 said that every line can only refuse, and 10.3 used one of them as proof. The author had written the case down as a limit, which it was not: the replay would have accepted the run. No file that the user can write can prove an override, so no later process accepts one (10.3, in force). A trusted component is an option and is not chosen (question 6, C). |
| P2-1: a restored or new record is not detected | CONFIRMED | F-3 checked the protection of the file and not its age. The proposed rule has no record. For the alternative, F-4 has a new id for each record. The anchor has the same fault: section 7, "A restored anchor". |

Its view of the first findings: 4, 5 and 7 closed; 6 and 8 blocked and not resolved, which is what this file says; 1, 2 and 3 not closed. Those three now rest on 7a (question 11) and 10.3 (question 6). Its remark that a change of the registry has to show what it signs is taken up in section 7, step 2.

*The author's own search for the same class of fault*, a file or a signed statement that is taken as proof although somebody can bring it back or forge it. Found and changed:

- A signed enrolment that the operator dropped could be put in place later (section 7; question 13).
- A restored anchor brings back a revoked key (section 7; section 15, item 22).
- The option of a receipt that the operator signs has the fault of 7a again after a purge; question 6 says so.
- The checks read facts that a process of the user can forge before the operator signs (section 15, item 21). Not new, and not said before in this file.
- The proposed rule itself has a gap: an agent's own waiting process with a copy of the run. 7a names it, and it is why question 4 now has a short time as an option.

What this asks of ADR 0053, for its author; it replaces the list of revision 11, except for the salt in the sealed justification. Nothing there was edited. If question 11 is answered with A: approve and resume become one step that holds the journal lock while the operator signs, and the approvals file becomes a record. In any case: a replay that folds no override settle, no report of a finished overridden run as accepted, and a decline that can close a run with an override settle.

**Revision 10 to 11: the independent review of 2026-12-29 (verdict FAIL, 6 P1 and 2 P2).** Where this record names the freshness record, a replay that verifies an override, or a chain of registry states, revision 12 holds instead.

Provenance. The reader is a model of another provider that wrote no part of this file. It read revision 10 at commit `c02070e713`, lines 1 to 1019, with one quote for each block of 100 lines. It ran nothing and did not repeat the probes. The report is the session record `agent://DesignReview`; it is no file of this repository. The author checked each finding against this file, ADR 0053 at the same commit and the source. This is not a pass. Revision 11 had no review at that time, and the owner's condition ("has passed independent review") was not met.

| Finding | Verdict | Why, and what changed |
|---|---|---|
| 1 (P1): a revoked approval can be put back | CONFIRMED | A revocation only removed a row from a file that any process of the user can write (OV-2; 10.6), and no check read anything else. Open for 24 hours at most. New section 7a; 10.5 to 10.8. What holds the fact: question 11. In force: no approval is honored. |
| 2 (P1): a rollback undoes quarantine, repair, purge and spend | CONFIRMED | ADR 0053 D6-G13 item 9 says itself that nothing shows it when both files are put back, and section 15, item 14 said so. But 10.7 and 10.8 promised more than that. It also undoes a decline, which the review did not name. Section 7a, 10.7, 10.8, section 15; question 11. |
| 3 (P1): a replay cannot show that the signer was authorized | CONFIRMED | 10.3 took the enrolment "as recorded". The row of 10.6 on the journal and section 15, item 1 were also wrong: replay check 3 looks up a row and no signature (ADR 0053 OV-2, the envelope, point 4). 10.3 "What shows an override again later", T-8, questions 6 and 7. The review thought that the registry state of that time has to be bound; a registry that drops no entry is enough for the enrolment, and the freshness record gives the order. |
| 4 (P1): the words on the device are not tied to the sealed text | CONFIRMED, as a gap in the text | No key could sign that way: 10.1 kept a separate device out until question 2 is answered. But option A of that question named a hash and no procedure. 10.3 "The signed request"; question 2. Checking it showed that option B of question 2 cannot work as one exchange. |
| 5 (P1): two states of one generation | CONFIRMED, and worse than stated | The review left open whether a fork can happen. It can, with no two requests at one moment: a signed enrolment that is held back undoes a later revocation (section 7, "Forks"). The anchor now holds the digest of the state. |
| 6 (P1): no trust ceremony for the first key | CONFIRMED for the recommendation; REFUTED as an opening | T-6 already kept every first key out. The recommended option A of question 9 was not sufficient. Section 7, "The first key"; question 9 has two new options and another recommendation. |
| 7 (P2): the rules for a key with a display contradict each other | CONFIRMED | The FIDO2 row of 6.2 and the class `authenticator-display` against reading 1 of section 2b. 6.2 and 6.3 corrected, the class withdrawn, one test case added. |
| 8 (P2): the isolation proof is incomplete | CONFIRMED in part | True, and the file said so: I-8 stays OPEN and the guest route is not designed. REFUTED: the descriptor race. The seal runs in the forked child, so another thread of the host cannot slip a descriptor in (5.1a). FOUND while checking: "proven" was keyed by system, architecture and backend, so a probe of one launch route would have counted for a route that nobody probed. 5.1, 10.4, 10.5; three tests. |

Its six missing questions: 1 and 2 are question 11; 3 is question 6; 4 is resolved in section 7; 5 is question 12; 6 is resolved in 10.3, apart from question 2. Its view of the open questions: 1 "conditionally sound" and 3 "sound in principle" got the conditions that it asked for (question 1; 10.4); 4, 5, 8 and 10 are "sound" and unchanged; 2, 6, 7 and 9 are changed as above.

What this asks of ADR 0053, for its author. Nothing there was edited: the freshness record in what checks 2 and 21 read and in the revoke command; the salt in the sealed justification and the salted commitment in the settle; a replay that reads the registry (OV-2, points (e) and (f)); the text of the revoke command while no record exists.

**Revision 9 to 10: the owner's answer on confinement (2026-12-29).** Section 8 counts only `OmpConfined`. The design was then neither independently reviewed nor approved.

**Revision 8 to 9: the owner's answer on RF-10 (2026-12-29).** Section 2d is new. The council's principal for option D, the OS user, is named as ruled out. C-2 asks for presence beside verification, C-9 names the OS account, T-6 stops a first key that rests on an administrator alone, and questions 8 to 10 are added. Section 12 puts the independent review before the approval. Three tests are added.

**Revision 7 to 8: the owner's answers of 2026-12-29.** Compared with ADR 0053 at commit `e8fcd76171`.

| Disagreement | Change |
|---|---|
| The 24 hours started at `issued_at` alone | The earlier of the two signed times; expired at the exact instant (2b, C-6, R3, 10.3, 10.5, 10.7) |
| "After `retain_until`" released the bytes and ended the override | At the limit, that instant included; the limit is the earliest of the halt, the retention record and its `shortened` lines (10.3, section 11) |
| The 30 days had no start and no default here | First storage of evidence; default 30; new runs only (2b, section 11) |
| The signing component showed ten fields, of which the last is now a hash | It must show the words; how is question 2 (10.1) |
| `decline` was a writer of the approvals file, and the revoke verb had its own name | `decline` appends to the journal only; the ADR's spelling (10.6, 10.7, S6) |
| The writers did not include passes, repair, shorten, purge, the rewrite command and the export authorization, nor the files they write | The table of 10.6 |
| The gate had a list and an order of its own, left the names open, and asked for a usable key before the halt | The checks of OV-1 (10.5) |
| Nothing was said on a quarantine, a repair, a shortening or a newer journal | 10.5 to 10.7 |
| Paths of the run could read the evidence store | I-9; Slice C of the ADR has to build it (5.1, section 15) |
| A remote or delegated path could become eligible by the profile alone | It also has to meet the ADR's storage rule (section 8) |
| A new kind revision for every dispatch | Withdrawn; question 3 (10.4) |
| A failed scan was an exclusion, and the enum lacked `NotAllowlisted` | It forfeits the override; texts can be stored as `Unchecked` and then give none (section 11) |
| A scanner could get a file that no list names | A pipe, or a listed copy (section 11) |
| The slices did not name Slice C or the Linux key provider | Section 13 |
| The state of S0, S1, S3a and I-8 was older than section 5.1a | Status, section 9, 12, 13 and 15. I-8 stays OPEN. |

**Revision 1 to 2: the fresh-context review (NOT-READY, 8 findings).** Every finding was checked against the source and fixed.

| Finding | State in revision 3 |
|---|---|
| B1 (P0): a `Host` tool could run a process unconfined (`debug.rs:331`, `dap_protocol.rs:178`, `stdio.rs:438`) | I-5, containment per path (5.1, 10.5 item 2) |
| B2 (P0): the terminal confirmation was not enforced | R3; unsigned rows are never honored |
| B3 (P1): the approver was the shared user id | The principal is a key (10.1, 10.8) |
| B4 (P1): macOS can never be eligible (`verification.rs:242`, `:735-740`) | Native macOS is not proven; a Linux guest on macOS is the second backend (5.2, 5.3) |
| B5 (P1): verification phases were missing | Section 3; `kind` in 10.4 |
| B6 (P1): tests without implementing work | Slice S3; nothing is proven before it |
| B7 (P2): `omp adw approve` was not a protected touch (`admission.rs:943-958`) | Slice S6 |
| B8 (P3): `edit` already refuses outside the workspace | M3, sections 12 and 14 |

**Revision 2 to 3: the owner's third form.**

| The owner's words | Change |
|---|---|
| Note 2 | "A FIDO2 hardware key only" is replaced by the contract of 6.1 and four evaluated backends. User verification replaces presence. Expiry, evidence and policy enter the challenge (10.3). Confirmation classes (6.3). |
| Note 3 | "Linux with Bubblewrap only; macOS ineligible" is replaced by the capability contract of 5.1, the proven table, and the evaluation of a Linux guest on macOS and of native macOS isolation. Docker forms never count. |
| Note 4, the registry | The root-owned list is replaced by the registry contract of section 7. |
| Note 4, the exclusions | The fixed exclusions are replaced by per-path eligibility (section 8). |
| Note 5 | Section 11. |

**Revision 3 to 4: the council votes on Q21 to Q25.**

| Source | Change |
|---|---|
| Q21, 3 to 0 | Recorded as provisional in 6.2. A test-only authenticator that cannot ship (6.4). |
| Q22, 3 to 0 and 2 to 1 | The written-once anchor is withdrawn. `min_generation`, the administrator step of a revocation, and three tests (section 7, section 12). |
| Q23, 2 to 1 | Recorded in section 8. |
| Q24, 3 to 0 | Recorded in 10.3, with the three notes against it; two are OPEN for the ADR's author; the sentence on a recorded honoring time is withdrawn. |
| Q25, 2 to 1 | Recorded in 5.1. I-8 added as OPEN and blocking (5.1a), with what Bubblewrap and Seatbelt do today. |
| ADR 0053 D6-G13 item 7 | Section 11 follows the ADR's retention rules; `expires_at` is bounded by `retain_until` (10.3, 10.5). |

**Revision 6 to 7: S3a as built.** Section 5.1a gains "State after S3a": what the code does, the build's five PROVISIONAL decisions, the tests of the reported live run, what is still not proven, and six open follow-ups. The capability rows of 5.1, the Bubblewrap and Seatbelt rows of 5.2, the S3 slice row, section 14 and section 15 follow. The earlier statement that an open network stops signals outside the command's own tree by the filter is corrected: there the process namespace does it.

**Revision 5 to 6: the owner's fourth form.** Section 2b quotes it. Questions 1 to 8 of section 16 are answered and applied in place: exclusive use behind the confirmation display, a typed PIN only on a separate device, Linux by default only for runs that may be overridden, Apple `container` optional, a 24-hour limit for an approval (`issued_at` enters the challenge), a 30-day limit for the evidence, I-8 a requirement with the filter in every network mode, an administrator act for each revocation, and S1 stands. S3a is AUTHORIZED, with one recorded deviation of the build from item 3 of its list. The approval question is unanswered.

**Revision 4 to 5: the evidence on I-8.** Section 5.1a is rewritten with the source trace, the probes, the requirement text, the missing capability, slice S3a and the named tests. I-8 stays OPEN.

## 18. Tracks that produced nothing

- No test was run and no build was made. No authenticator, scanner or virtual machine was tried.
- The approval route of a native ADW child kernel when a call must ask was not found. Its tool roster was not listed.
- Which backends enforce `IpcRestrict`, and the placement of Python and QuickJS guests, were not traced.
- ADR 0006 was read only at its decision; ADR 0039, 0070 and 0086 only at the cited lines; ADR 0045, 0052, 0075 and 0078 were not read.
- One line of the owner's option notes was not read directly (section 2a).
- Ready's note on Q21 was not found in the votes file; 6.4 answers the request as relayed.
- No Apple reference for the Seatbelt profile language was found.
- The first Linux probe run gave no result for the signal tests: the shell of the runner recipe returned an empty process id for a background job. The second run started the target from `/bin/sh`.
- On macOS the probe could not separate the profile from the system for `ptrace` and `task_for_pid`: both fail without the sandbox too.
- The verification route's spawn was not found in `crates/envd/src/verification.rs` by a search for its stdio and session calls.

## 19. External references

Read as search results or as the cited file lines on 2026-12-27; none was read in full.

- W3C, Web Authentication Level 2, authenticator data (User Present and User Verified flags; user verification happens inside the authenticator boundary): https://www.w3.org/TR/webauthn-2/
- W3C WebAuthn issues 1386 and 2022 (the transaction-text extension of Level 1): https://github.com/w3c/webauthn/issues/1386 , https://github.com/w3c/webauthn/issues/2022
- FIDO Alliance, CTAP 2.2 (hybrid transport: a tunnel service and Bluetooth proximity): https://fidoalliance.org/specs/fido-v2.2-ps-20250714/fido-client-to-authenticator-protocol-v2.2-ps-20250714.pdf
- OpenSSH, `PROTOCOL.u2f` and `ssh-keygen(1)` (FIDO keys, `verify-required`): https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.u2f , https://man.openbsd.org/ssh-keygen
- Apple, "Protecting keys with the Secure Enclave" and `privateKeyUsage`: https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave , https://developer.apple.com/documentation/security/secaccesscontrolcreateflags/privatekeyusage
- Apple, TN3137 "On Mac keychain APIs and implementations", and Developer Forums thread 759481 (restricted entitlements and provisioning profiles): https://developer.apple.com/documentation/technotes/tn3137-on-mac-keychains , https://developer.apple.com/forums/thread/759481
- Apple, `LAContext`: https://developer.apple.com/documentation/localauthentication/lacontext
- Apple, "Adding the Virtualization Entitlement to Your Project" and "Running Intel Binaries in Linux VMs": https://developer.apple.com/documentation/virtualization/adding-the-virtualization-entitlement-to-your-project , https://developer.apple.com/documentation/virtualization/running-intel-binaries-in-linux-vms
- Apple `container`, README: https://github.com/apple/container
- Trusted Computing Group, TPM 2.0 Library, Part 1 (Architecture) and Part 3 (Commands, `TPM2_PolicyAuthValue`): https://trustedcomputinggroup.org/resource/tpm-library-specification/
- Gitleaks (README, `LICENSE`): https://github.com/gitleaks/gitleaks
- TruffleHog (README): https://github.com/trufflesecurity/trufflehog
- detect-secrets (README, `LICENSE`): https://github.com/Yelp/detect-secrets
- Linux kernel, Landlock: https://docs.kernel.org/userspace-api/landlock.html
- Bubblewrap manual, `bwrap.xml`, `--unshare-all` ("Currently equivalent with: --unshare-user-try --unshare-ipc --unshare-pid --unshare-net --unshare-uts --unshare-cgroup-try"): https://github.com/containers/bubblewrap/blob/main/bwrap.xml
- Linux kernel, Yama (`ptrace_scope`): https://docs.kernel.org/admin-guide/LSM/Yama.html
- BuildBuddy invocations of the Linux probe (5.1a): https://app.buildbuddy.io/invocation/e57adc7b-8fb1-49e3-848a-2c8211c31512 (first run, target id empty) and https://app.buildbuddy.io/invocation/978799a0-31f6-490d-a030-0a3bc58cff54 (second run)
- BuildBuddy invocation of the S3a live run, as reported by the orchestrating agent and not read by this author: `58f01269-fdef-4a2f-b86b-bd82f8a7caa6`
- For 7a, read on 2026-12-30: `unix(7)`, `SO_PEERCRED`: https://man7.org/linux/man-pages/man7/unix.7.html ; `systemd.exec(5)`: https://man7.org/linux/man-pages/man5/systemd.exec.5.html ; the udev rules of tpm2-tss: https://github.com/tpm2-software/tpm2-tss/blob/master/dist/tpm-udev.rules ; the TCG reference code, `NV_Increment.c` and `NvDynamic.c`: https://github.com/TrustedComputingGroup/TPM ; on this Mac the manual pages `launchd.plist(5)`, `getpeereid(3)` and `settimeofday(2)`. As search results only: Apple's pages on `SMAppService` and on the Secure Enclave. A real TPM can differ from the reference code.
- Not re-verified: Cargo's feature-unification rule for dev-dependencies under resolver 3; on-authenticator displays; FIDO2 library support for the hybrid transport; Virtualization.framework on Intel Macs; the macOS System keychain's authorization rule; TPM non-volatile index policies; unprivileged user-namespace limits on Linux distributions; whether a Touch ID dialog can be raised for a Secure Enclave key from an unsigned tool.
