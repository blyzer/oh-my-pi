# 0039-Q10b — journal states and intended-SHA record for push and PR; D4 compensation policy

Owner decision 2026-12-15 (relayed by the agent from an owner form, not quoted): every recommendation below was taken as written. This note keeps the evidence; its "recommend" and "requested" wording is the pre-decision text. Nothing here is built.

Status: EGM answer, recommendation only. Nothing here is built or decided. Branch `docs/adr-ledger-1215`; I read the sources and ran no tests.

Sources read: ADR 0051 (D3, D4, D5, D6, R1, R4, S4, acceptance tests 1–2, status paragraph); ADR 0039 B3, B10, B12, Part C rule 4, open question 10, the 2026-11-12 amendment (D4, D5, D6, "Not decided here"); `crates/journal/src/runlog.rs`; `crates/driver/src/adw/{mod,reconcile,resume}.rs`; `crates/app/src/adw_cmd.rs`; `crates/forge/src/{change,host,op}.rs`; `crates/vcs/src/types.rs` (`PushOptions`).

## 1. Question

Q10 (ADR 0039 line ~919) has two halves. Q10a, coordinator-only merge, is answered by B12. Q10b: *are git push and PR creation a gated phase kind, and who holds the forge credentials?* D5 already says the gate, not the executor, holds the credential. What is open is the mechanism: which journal states record a push or PR, how the intended SHA is recorded, and what D4's "recorded compensation plan" contains.

## 2. Recommendation in short

1. **Credential: the coordinator-side gate holds it.** Executors and workers never do (Part C rule 4, B12 "workers never push"). Push and PR creation are performed by a host effect handler, not by a model turn. That makes D5 true in code; today it is only an annotation (see section 3).
2. **Kind: no new `PhaseKind` in `omp-adw`.** An effect phase is an ordinary phase that declares `effects = [...]`. The driver routes a declared effect to a handler registered by effect name, in the same registry as its reconciler. R4's exhaustive-match and `Step` size constraints stay untouched.
3. **One external effect per phase** for `git.push`, `pr.create` and `pr.merge` (phases `push`, `open-pr`, `merge`). This avoids amending R1 (section 4.4).
4. **Journal: two additive per-effect records, `adw.effect.intent@1` and `adw.effect.result@1`.** They record the intended SHA before the effect and the observed SHA after it.
5. **Reconcilers compare observed state to the intended SHA.** A mismatch is `Unknown` with the SHAs in the `Uncertain` reason, so it becomes `NeedsHuman`. Nothing is force-pushed or auto-corrected.
6. **D4 compensation: data, not a language, and manual in v1.** The coordinator records a plan of compensating effects, each a normal effect with its own key, intent and reconciler. A human applies it. Merge is the only step that cannot be undone cheaply, so schedule it last.

## 3. What exists now (verified)

| Piece | State |
|---|---|
| `effects` in workflow TOML, `EffectKey::derive` (full 64-hex SHA-256 over run, phase, attempt, effect), `PhaseDispatch.effects` | Built (`runlog.rs:120-155`, `mod.rs:353-367`) |
| `Reconciler`, `ReconcilerRegistry`, `Reconciliation::{Happened,NotHappened,Unknown}`, `settle_effects`, `check_declared` | Built but unused outside `reconcile.rs`; the only external reference is `adw_cmd.rs:83`, which builds an empty registry |
| Production reconcilers | None. `adw_cmd.rs:80-84` says so; any definition declaring an effect refuses to start |
| Resume of a dispatched, unsettled attempt with effects | Writes `Uncertain` then `Halt`, dispatches nothing (`mod.rs:234-276`, test at `mod.rs:1005-1020`). Safe (no second PR) but never calls a reconciler, so ADR 0051 acceptance test 2 reaches "safe halt", not "recovered" |
| Phase kinds | `Agent`, `Code`, `Review` only. No push or PR kind, no effect handler |
| Forge contract | `ForgeHost` has `create_change_request`, `push_change_request(number)`, `view_change_request`, `search`. `ChangeRequest` carries `head_ref` and `head_commit`; `PushReceipt` carries `head_commit`. There is no typed "find change request by head ref" read |
| Branch push | `omp-vcs` `PushOptions { refspec, force_with_lease: "refname[:expected]" }`. Forge's `push_change_request` needs an existing PR number, so the initial branch push is a core `omp-vcs` call |
| Compensation | Nothing in code. The compensation policy language is listed "Not decided here" (0039 D-amendment, last paragraph) |
| `PhaseSettle` | Has no evidence digest or observed-SHA field, although D3 says settle carries an evidence digest |

## 4. Journal states

### 4.1 Per-effect state machine

Existing run records stay. Two additive kinds are written around each declared effect. Both follow D4 "log first" and mirror B12's `prepared → applying → integrated` pattern: intent is committed before the effect, so an intent with no result is exactly B12's "applying found at restart".

```
dispatch(phase, attempt, effects[key])          existing
  └─ adw.effect.intent@1   (before the effect)  NEW  state: Intended
       ├─ effect runs; gate re-reads the owning system
       └─ adw.effect.result@1                   NEW  state: Performed | Refused
settle(phase, attempt)                          existing; decided from gates + evidence (D9)
```

Recovery reads the tail of the journal and classifies:

| Journal tail for (phase, attempt, effect) | Meaning | Action |
|---|---|---|
| `dispatch`, no intent | Gate never started the effect | Safe re-dispatch, same attempt, `recovered` marker. This case is not distinguishable today |
| `intent`, no `result` | **Uncertain** | Call the reconciler (4.3). `Happened` → write `result`, settle from gates. `NotHappened` → redo the effect with the same key. `Unknown` → `Uncertain` + `NeedsHuman` |
| `result = Performed`, no `settle` | Effect done, phase not judged | Settle from gates. Never repeat the effect |
| `result = Refused` | Definite negative (lease rejected, auth denied, forge 4xx) | Phase rejected with the refusal as correction feedback (B10 "integration conflict" pattern). Not retried blindly |
| `settle` present | Final | Nothing |

Everything else in D5 and R1 is unchanged: no reconciler means the run refuses to start; `Happened` is evidence only and never acceptance.

### 4.2 The intended-SHA record

Written in the `intent` record *before* the effect and checked by the gate before it acts. It is the single value the reconciler compares to, and it is bound to the evidence that justified it.

`adw.effect.intent@1` common fields: `phase`, `attempt`, `effect`, `key` (the existing `EffectKey`), `repo` (`host/owner/repo`; no URL with embedded credentials), `workspace_generation` digest, `evidence_digest` of the accepted verdict bundle (ADR 0053).

| Effect | Effect-specific fields |
|---|---|
| `git.push` | `ref` (full refname `refs/heads/<head_ref>`); `intended_sha` (full hex commit id); `expected_old` (`Option<sha>`; `None` means the ref must not exist); lease always on |
| `pr.create` | `base_ref`; `base_sha_observed`; `head_ref`; `intended_head_sha`; `draft`; `title_digest`, `body_digest` |
| `pr.merge` | `number`; `intended_head_sha` (the head the verdict approved); `base_sha_observed`; merge method |

`adw.effect.result@1`: `observed_sha` (re-read from the remote ref, or `PushReceipt.head_commit` / `ChangeRequest.head_commit`, never inferred from an exit status), an `EvidenceRef` (PR number or URL, merge commit), and `outcome` (`performed` or `refused` with an error class).

Rules:

- **Where the SHA comes from.** It is the commit in the coordinator's canonical tree after B12 `integrated`. The gate refuses to write an intent whose SHA is not the one the verdict approved. This gives D6 invariant 4 (provenance) and D2's "which source revision produced this PR".
- **Push by SHA, not by branch name.** The push uses refspec `<intended_sha>:refs/heads/<head_ref>` with lease `refs/heads/<head_ref>:<expected_old>`. Repeating it is a no-op, and a local branch that moved cannot change what is published. Plain force is never allowed.
- **Deterministic head ref.** Derive `head_ref` from the run and phase and attempt (for example `omp-adw/<run>/<phase>-a<attempt>`) so a reconciler can look the PR up without a stored PR number. Attempt 2 after a rejection gets its own branch.
- **Never widen `PhaseSettle` for this.** Intent and result carry the SHAs; settle keeps its current shape. Adding the evidence digest D3 promises is a separate change.

### 4.3 Reconciler rules (fail closed)

| Effect | Observed | Result |
|---|---|---|
| `git.push` | Remote ref == `intended_sha` | `Happened(ref@sha)` |
| | Ref absent and `expected_old` is `None`, or ref == `expected_old` | `NotHappened` |
| | Anything else | `Unknown`, reason: "diverged: remote at S2, intended S1, expected S0" |
| `pr.create` | No change request for (repo, head_ref) | `NotHappened` |
| | Exactly one, `head_commit == intended_head_sha`, `base_ref` as recorded | `Happened(url)`, state (open, closed, merged) in the evidence |
| | One with another head, or more than one | `Unknown`, reason names the SHAs or count |
| `pr.merge` | Merged and merge parents include `intended_head_sha` | `Happened(merge sha)` |
| | Open | `NotHappened` |
| | Closed unmerged, or merged on another head | `Unknown` |

No change to the shipped three-valued `Reconciliation` enum is needed; the divergence detail goes in `PhaseUncertain.reason`. Gap: `ForgeHost` has no typed lookup by head ref, so the `pr.create` and `pr.merge` reconcilers need either a new read op (`ForgeOp` is a closed vocabulary, so this is an ADR 0049 item) or a documented `search` query per adapter.

### 4.4 Why one effect per phase (an R1 conflict)

R1 settles a multi-effect phase only when all effects are `Happened` or all `NotHappened`; a mix is `NeedsHuman`. For an ordered pair such as `["git.push", "pr.create"]`, a crash between the two produces exactly that mix (push happened, PR not), so the ordinary crash would always need a human. Two ways out:

- **Recommended:** one effect per phase. No ADR change; ordering is the phase dependency; the PR phase consumes the push phase's accepted `intended_sha` as an input version.
- Alternative: amend R1 so that, for declared-ordered effects, a `Happened*` prefix followed by `NotHappened*` resumes at the first `NotHappened`, and any other mix stays `NeedsHuman`.

## 5. D4 compensation policy

D4 requires: no cross-repository atomic merge; all gates and independent verdicts pass before the first merge; merges follow the declared order through coordinator-only integration; a failure after the first merge yields a *recorded compensation plan* for a human or a policy, never silent partial state. The policy language is "not decided here". My recommendation is a data model plus a conservative default.

### 5.1 Ordering that keeps compensation small

Before the first merge, perform `git.push` and `pr.create` for *every* repository in the group and wait for required checks and the independent verdict on each PR. Then merge in declared order. Only `pr.merge` is hard to undo; push and PR are removed by deleting a branch and closing a PR.

### 5.2 Compensating effects

Each compensation is itself a declared effect, so it gets a key (run, group, repo, effect), an intent record, and a reconciler. It is never an unjournaled side action.

| Performed effect | Compensation | Eligible for automatic apply |
|---|---|---|
| `git.push` of a new branch (`expected_old = None`) | Delete the branch, leased on `intended_sha` | Only with no open PR on it, and only if a policy says so |
| `pr.create` | Close the PR with a comment naming the run | Yes, non-destructive, if a policy says so |
| `pr.merge` | Open a revert PR for the merge commit (new push + `pr.create`) | **Never.** Always human-approved; intervening commits on the base can make a revert conflict |
| Any | Force-push or reset of a shared branch | **Never** |

### 5.3 Records

`adw.compensation.planned@1`: group id, the ordered list of `{repo, performed effect, target (PR number or merge SHA), compensating effect, its key}`, and a status of `proposed`, `approved`, `applied` or `abandoned`. The plan is computed from journal facts (effects whose result is `Performed`), never from model output (D3: the model proposes, the coordinator enforces). Written together with the `Halt` when a post-first-merge failure occurs. An applied compensation writes its own intent/result pair.

### 5.4 Policy v1

- Pre-merge failure: close PRs and delete branches only when the owner has enabled that class of auto-compensation; otherwise record the plan only.
- Post-merge failure: record the plan, halt, require a human. Default is no auto-apply of anything.
- A compensation whose reconciler returns `Unknown` is `NeedsHuman`, same as any effect.

### 5.5 Scope and blockers

- **Where the plan lives.** D4 says "in the ledger", but no fleet crate or ledger exists, and a group spans several runs. Until it does, v1 is **single repository, single run**, with the plan in that run's journal. Multi-repository compensation is blocked on the fleet ledger and its workstream record schema (both "not decided").
- **Concurrent writers.** Nothing here assumes more than one coordinator; B3 lease generations apply once a fleet exists.

## 6. Impact on existing code and ADRs (when built)

- `runlog.rs`: two new kinds plus `adw.compensation.planned@1`; register them in the vocabulary. `RunRecord` is size-asserted at 288 bytes (`runlog.rs:235`, ADR 0082 S3) and `RunStart` is already 232, so a payload with several `Str` fields may need boxing. Check at compile time. `records_to_replay_events` (`mod.rs:~284`) matches `RunRecord` exhaustively and must skip the new variants.
- `resume_from_log`: replace the unconditional `Uncertain` + `Halt` with the classification in 4.1. That is the change that makes ADR 0051 acceptance test 2 pass for real.
- `adw_cmd.rs`: register handlers and reconcilers for `git.push` and `pr.create` (the forge/CI extensions own the vocabulary, S4). Until then the run-start refusal stays, which is the safe default.
- Registry shape: `EffectHandler { perform, reconcile }` keyed by effect name. Signatures are not specified in ADR 0051 and need the same sync/async and boxed-future decision R1 made for the reconciler.
- ADR text: a short amendment to ADR 0051 (the two records; the one-effect-per-phase rule) and to ADR 0039 (close Q10b for the Issue-to-PR recipe; point D4's plan at these records).

## 7. Decisions the owner must make

1. Confirm the gate holds forge credentials and the executor never does, including for a delegated harness (ADR 0052). I recommend yes, which is D5 as written.
2. One effect per phase (recommended), or amend R1 for ordered prefixes.
3. Intended-SHA and compensation records as above, or only a free-text `Uncertain` reason.
4. Compensation v1: manual only, single repository, no auto-apply (recommended). Which classes, if any, may auto-apply later.
5. Whether the typed find-change-request-by-head read goes into the `ForgeOp` vocabulary (an ADR 0049 budget question) or stays an adapter query.

## 8. Not verified

- I did not run the test suite or build. Claims about "built" or "unused" come from reading and grep (`settle_effects`, `ReconcilerRegistry` and `.reconcile(` have no caller outside `reconcile.rs` and `adw_cmd.rs:83`; no `compensat` code exists in `crates/adw` or `crates/driver`).
- I did not read ADR 0052 or 0053 beyond the citations in 0051 and 0039, so how a delegated executor is kept away from the credential is not checked here.
- The branch name `omp-adw/...`, the `pr.merge` effect name, and the record names are proposals, not existing vocabulary.
