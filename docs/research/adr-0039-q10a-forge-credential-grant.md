# 0039-Q10a: single-use forge credential grant for the push/PR gate

Owner decision 2026-12-15 (relayed by the agent from an owner form, not quoted): every recommendation below was taken as written. This note keeps the evidence; its "recommend" and "requested" wording is the pre-decision text. Nothing here is built.

EGM answer, round 3. Date: 2026-12-15. Read-only investigation; no code was changed.

**Assumption.** The text of Q10a is not in the repo (grep for "Q10a" finds nothing). I read it as the second half of ADR 0039 open question 10 (`0039:918-919`: "are git push and PR creation a gated phase kind, and who holds the forge credentials?") as narrowed by the 2026-11-12 amendment D5 (`0039:622`): "the gate, not the executor, holds the credential". Q10a then asks: **what is the shape of the credential the gate releases, and should it be a single-use grant?** If the owner meant something else, the facts section still stands.

## Recommendation

Yes, use a single-use grant, but define it as a **capability to redeem a host-held credential, bound to one exact effect**. It is not a credential handed to anyone.

1. **The coordinator-side gate issues the grant.** Deterministic Rust issues it (D3: the Foreman proposes, the coordinator enforces). It issues only after required gates pass (`omp_forge::required_satisfied`), the verdict is recorded (ADR 0053 D5/D6), and the approval route answers allow. The executor, the worker, the Foreman and any T2 adapter never see the grant or the secret.
2. **One grant per effect, not per run or phase.** `git.push` and `pr.create` are separate effects (ADR 0051 S4 names them that way) with separate grants and separate idempotency keys. One approval may issue both. Merge, comment and close, which D5 also gates, get their own grants (see Gaps).
3. **The grant binds, at minimum:** run id, phase, attempt, effect name (the ADR 0051 D5 idempotency key), `ForgeOp`, canonical `host/owner/name`, target ref, **the exact head commit SHA**, `force_with_lease` (default false), the payload digest (for PR create: a digest of `ChangeRequestDraft`), the verdict id plus `independent` flag plus evidence digest (ADR 0053 D6), `lease_gen` (0039 B3), and a short expiry (proposed 5 minutes). Granularity is exact. Globs and defaults are never allowed (same rule as ADR 0075 D3).
4. **Redemption happens only inside core, under the repository write lock, and is consumed before the credential is used.** The consumed marker is journaled before the secret is applied (log-first, ADR 0051 D4; same pattern as ADR 0078 S4 "consumed marker written before the grant is sent"). A second redemption of the same grant id is refused.
5. **Single-use means per grant. At-most-once means per effect.** After a crash with a consumed marker and no `settle`, the phase is `uncertain` (ADR 0051 D5). The effect's reconciler decides: `Happened` records settle; `NotHappened` lets the gate issue a **new** grant for the same idempotency key; `Unknown` becomes `NeedsHuman`. Do not claim exactly-once (0039 D6.2).
6. **Ambient credentials must be closed for gated phases, or the grant is cosmetic.** See finding F3.

Rejected alternatives:
- **Keep the bool gate** (status quo). It is payload-blind and does not control the credential (F1, F2).
- **Hand the executor or the adapter a scoped token.** This breaks D5 and ADR 0049 D4 / Part C.4 (workers hold no provider credentials).
- **Rely on forge-side single-use tokens.** GitHub and GitLab tokens are not single-use. Single-use is host-enforced policy, not cryptography, unless the credential is also short-lived and minted at redemption (for example an app installation token scoped to one repository). State this honestly in the ADR text.

## Findings (what the code does today)

**F1. The gate is a stateless bool over (op, repo).** `ApprovalGate::permit(&self, op: ForgeOp, repo: &RepoRef) -> bool` (`crates/forge-delegated/src/gate.rs`). `Delegated::adapter_for` (`router.rs`) calls it only when `op.mutates()`. The gate sees neither the `PushRequest` nor the `ChangeRequestDraft`, cannot return a grant, and has no way to bind a head SHA. Constants `PermitAll`/`DenyAll`/`GateFn` are the only implementations. The crate README says it "performs no I/O, mints no credentials". Issue and redeem therefore must not live in `forge-delegated`; keep it pure.

**F2. Push uses the worktree HEAD at push time, not the approved commit.** `forge_worktree::push_git` (`crates/envd/src/forge_worktree.rs:309-346`) reads `head_sha`, then pushes `HEAD:refs/heads/<head>`. `PushRequest` (`crates/forge/src/change.rs`) carries repo, number, head_ref and `force_with_lease`, with no commit id. An approval between verdict and push can be outrun by a new commit. The remote URL comes from adapter data (`PushPrep.clone_url`) and is not compared with anything the gate approved. Fix: redemption checks `HEAD == grant.head_sha` under the lock, pushes `<sha>:refs/heads/<ref>`, and refuses a `clone_url` whose canonical host and path differ from the grant.

**F3. Credentials are ambient on every path, so "the gate holds the credential" is not true today.**
- Push: `omp-vcs` spawns the git CLI with the user's credential helpers (`crates/vcs/src/git/cli.rs:328-354`; only `GIT_ASKPASS=true` and `GIT_TERMINAL_PROMPT=0` are set, line 123).
- REST reads: `ForgeCredentialBridge::lease_for_host` (`crates/envd/src/forge_url.rs:206-239`) falls back from the stored credential to `GH_TOKEN`/`GITHUB_TOKEN` to the git credential helper, and caches the result per host. That is a reusable lease, not one bound to an operation.
- PR create: the GitHub and GitLab T2 adapters read `GH_TOKEN`/`GITHUB_TOKEN`/`GITLAB_TOKEN` from their own process environment (`extensions/github/src/omp_github/client.py:55-63`, `extensions/gitlab/src/omp_gitlab/client.py`). The docstring says "prefer minted scoped creds"; the code has no mint path. So the extension, not the gate, holds a long-lived token. This contradicts ADR 0049 D4 ("extensions get only `mint_scoped`").
- The authority behind the bridge is unbound in production (ADR 0075, correction at `0075:31`).

**F4. The reconciler prerequisite is not built.** ADR 0051 S4 requires every declared effect to have a registered reconciler or the run refuses to start (`0051:79-83`). A grep of `crates/adw/src` for `ReconcilerRegistry`, `Reconciliation` and `IdempotencyKey` finds no implementation (one comment hit in `run.rs:170`). The `git.push` / `pr.create` reconcilers (ref equals SHA; list change requests by head) do not exist. Without them, step 5 above degrades to `NeedsHuman` on every crash.

**F5. `ForgeOp` has no merge, comment or close variant** (`crates/forge/src/op.rs`: Create, Checkout, Push, IssueCreate are the writes). D5 (`0039:622`) says every external mutation including merge, comment and close carries a key and a gate. Those effects need contract variants before they can be granted.

**F6. Useful precedents already in the repo.** Single-use narrowing: `crates/driver/src/delegated_resolver.rs` and `crates/contract/src/delegated/permission.rs` clamp answers to `AllowOnce` and only ever narrow. Host placement: ADR 0075 D1-D6 (grant is host-held, exact origin and operation, refusal happens in the host, no fallback to env or Keychain). At-most-once consume marker: ADR 0078 S4. Fencing: 0039 B3, B9.

## Decisions requested from the owner

1. **Confirm the grant shape** in Recommendation 3, in particular head-SHA binding and separate grants per effect.
2. **Ambient fallback for gated phases.** Recommend default **deny**: a gated push or PR-create uses only the host credential store through the grant. Env tokens and git helpers become an explicit, logged opt-in setting for local single-user work. This is a behaviour change for anyone relying on `GH_TOKEN` today.
3. **Auto-issue policy.** Recommend: the gate may auto-issue only for push to the run's own work branch and for PR create, only when gates passed and the verdict is recorded (a phase with `require_independent` needs `independent: true`, 0053 D8). Pushing to a default or protected branch, force push, and merge always need a human or an operator-approved policy digest (the OD-2 pattern in ADR 0053).
4. **TTL** (proposed 5 minutes) and whether a stale grant is re-issued automatically or re-gated.

## Implementation slices (each inert until the next)

- **S1.** Reconcilers for `git.push` and `pr.create`, plus the ADR 0051 S4 registry and fail-closed run start. Hard prerequisite (F4).
- **S2.** Make the gate payload-aware: replace `permit(op, repo) -> bool` with a request-carrying form (`Push(&PushRequest)`, `Create(&ChangeRequestDraft)`, ...). The README states the router is not a stable contract until a second extension host exists (ADR 0049 D2.8), so this is cheap now. The twin `ci-delegated` gate (rerun, cancel, dispatch) needs the same shape later.
- **S3.** Grant type, issue, redeem and journal entries (`grant.issued`, `grant.consumed`) in a capability crate, not in `omp-adw` or `forge-delegated`. Secret-free audit rows; redaction test as in ADR 0075 D4.
- **S4.** Core-side redemption in `forge_worktree` / the forge adapter: lock, SHA check, canonical-remote check, explicit-SHA refspec, credential delivered to git by an ephemeral helper over an inherited fd with all other helpers reset (reuse the ADR 0075 S6 inherited-fd route; the exact git wiring is unvalidated). T2 adapters for PR create stop reading tokens: either the host places the credential at egress under ADR 0075, or core performs the REST call.
- **S5.** Close the ambient paths for gated phases (decision 2) and bind the credential authority in production (ADR 0075 prerequisite).
- **S6.** ForgeOp variants for merge, comment and close (F5).

## Acceptance tests (names proposed)

- `second_redeem_of_a_consumed_grant_is_refused_and_sends_nothing`
- `push_refuses_when_head_moved_after_the_grant` (F2)
- `push_refuses_clone_url_that_differs_from_the_granted_remote`
- `expired_or_stale_lease_gen_grant_is_refused`
- `crash_after_consume_before_settle_is_uncertain_and_reconciles` (Happened / NotHappened / Unknown)
- `gated_phase_with_ambient_credentials_denied_cannot_push_via_env_or_helper`
- `grant_and_secret_never_appear_in_journal_trace_or_error_text`
- `executor_session_cannot_mint_or_read_a_grant`
- `run_start_refuses_a_declared_effect_with_no_reconciler` (ADR 0051 S4)

## What a hostile reviewer will say, and my answer

- *"Single-use is not enforced by the forge."* True. It is host policy. It becomes a real bound only with a short-lived token minted at redemption and with ambient paths closed (F3). Without both, call it an authorization record, not a security boundary.
- *"A sandboxed executor running as the same user can still reach git helpers or the Keychain."* This was not verified. envd scrubs provider tokens from child environments (ADR 0049 D4, `child_env.rs`) but helper config and Keychain reach were not tested. ADR 0075 D12 makes the same admission prerequisite for extensions; it applies here to executors.
- *"The crash window can lose a push."* No: it yields `uncertain`, never a silent retry; a human or a reconciler decides.
- *"Why not one grant for push plus PR?"* A failure between them would leave a half-consumed grant with no defined retry; separate grants keep each effect reconcilable.

## Not verified

No code was built or run. Line references are from a read of the working tree on 2026-12-15. I did not check ADR 0052, the `omp-ci` gate beyond the filename, or whether production binds `ForgeCredentialBridge::bind` anywhere beyond what ADR 0075's correction states.
