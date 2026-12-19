# ADR 0053 Slice B implementation-readiness report

Date: 2026-12-19. Checked against `1d6fa157e2` (docs read as written; code read at HEAD, not built or run).

## Verdict: READY-TO-ACCEPT-AFTER-FIXES

Slice B is *not* buildable in one PR with no open decision today. C-1 and C-2 settle the identity *rule*, but not the record's shape, where it is computed, or how a route becomes an identity. All of the gaps below are mechanical or council-level. I found none that needs an owner decision, so a doc-only amendment to the ADR (section 5) clears them. With that amendment the slice is one PR touching about a dozen files (section 6), and a sibling docs change (section 5, item 9).

Slice B text (Implementation gate): "Compute and record independence per C-1 and C-2, emitting only `false` or `unknown` (never `true`) until the context digest is defined and acceptance test 2 passes. Pin with acceptance test 3."

## 1. What the code does today

- `independent: Option<bool>` exists in two places: `PhaseResult` (`crates/driver/src/adw/mod.rs:52-54`) and the journal payload `PhaseSettle` for `adw.phase.settle@1` (`crates/journal/src/runlog.rs:201-204`, `skip_serializing_if = none`).
- Every constructor sets `None`. These are the `PhaseResult` literals in `production.rs` (449, 475, 491, 503, 715, 726, 826, 839, 846, 860, 923, 936, 953, 969, 990, 1002, 1496) and the literals in `mod.rs`, `recover.rs`, `remote.rs` and `envd/src/tool_url/adw.rs`. The only consumers copy it: `mod.rs:512` and `recover.rs:269`. No log can contain a value yet.
- `judge(kind, answer)` (`production.rs:820`) and `judge_with_verification(kind, answer, accept_on_claim, observations, policy)` (`:904`, single caller `:751`) receive **no route or model information**. The host exposes only selectors: `model_phase_selector_for` (`:349-354`) returns `("@judge", true)` for an implicit Review, `(flag, true)` for `--model`, otherwise the inherited `ai_model` or `@smol`.
- `omp_catalog::taxonomy()` (a global `&'static Taxonomy`, `taxonomy.rs:887`) and `Taxonomy::classify_id` (`:818`) exist, and `omp-catalog` is already a driver dependency. There is **no taxonomy digest** and no served-model feed from a phase attempt.
- `omp-context`'s `IndependenceRecord { independent: bool, reasons }` has a bool-only shape. It is not referenced by the ADR and cannot carry `unknown`. Do not reuse it.

## 2. What the implementer must still choose

**G1. Value set and field representation (blocking).** The spec needs three outcomes (`false`, `unknown`, and a reserved `true`) plus a reason (`same-model`, `unresolved-identity`, `context-unverified`) and, for C-2, a cause (`explicit-model`). C-1 also wants both routes, both triples, `family_differs`, `provider_differs`, rule id `0053-C1/1` and a taxonomy digest. `Option<bool>` cannot hold this, and `None` must stay "not computed" (C-1: "a legacy `None` means not computed"). Undecided:
- a new enum or struct (suggest `IndependenceRecord`, in `omp-journal`) versus sibling fields on `PhaseSettle`;
- whether `true` is unrepresentable (type-level) or merely never produced (runtime);
- whether the full C-1 evidence (routes, triples, two booleans, rule id, digest) is in Slice B or the minimum (`value`, `reason`, optional `cause`, `rule`) is.

**G2. Where it is computed and written (blocking).** `judge*` have no route inputs, and the journal write is at `mod.rs:502-513`. The ADR says neither where computation lives nor how routes reach it. Choices: add producer/judge route parameters to `judge_with_verification`, or compute in the host's settle layer and merge into `PhaseResult`. Also unspecified: which phases record at all. Suggested default: `Review` phases that reach the judge's first-word verdict record a value; gate-only rejections (policy Fail, Inconclusive, unevaluable) and producing phases keep `None` (not applicable). Test 3 says only "the verdict records".

**G3. Which route is the producer (blocking).** A `Review` judges another phase's output. The producer is the dependency phase that produced it (D8), but nothing maps a Review attempt to its producer's route. For delegated executors the route is a delegated executor id, not a model; C-2 says an unreported delegated producer records `unknown`. The ADR does not say how "unreported" is detected.

**G4. From selector to identity (blocking).** Identity needs `(provider, model id)`, after `Taxonomy::identity_override` (`:601`) and `Taxonomy::collapse` (`:675`). The host holds only selectors, including roles like `@judge` and `@smol`. Which resolver turns a selector into a concrete route (`selection.rs` resolves `@judge`) is not named. The served-model mismatch rule ("provider-reported served model disagrees") has no input today. The ADR's own readiness record says served identities are not observed. Slice B can only be sound if it says: use the dispatched resolved route, and defer the served-model check. That deferral can only lower confidence, so it stays within false/unknown.

**G5. The identity comparison for "different" (blocking; conflicts with code).**
- C-1 says: "no other prefix is stripped" and "an id carries an undeclared gateway prefix → unknown". But `classify_id` itself strips any prefix: it lowercases the input and takes `rsplit('/')`'s last segment. So the implementer must detect undeclared prefixes *before* calling it, and the ADR does not say how. Which taxonomy API answers "is this prefix a declared gateway alias" is unnamed.
- `classify_id` returns `Ok((ClassId "unknown", None, None))` when no class matches. It returns `Err(AmbiguousClass)` on ties. C-1's "classification fails or is ambiguous" must be mapped: class `unknown` and `Err` both give `unknown` (`unresolved-identity`).
- Revision is `Option<SemVer>`. C-1 says triples "equal" ⇒ same model. Undecided: family present and both revisions `None` ⇒ same? An equal-`None` revision is weak evidence. Suggested: equal class+family with both revisions `None` ⇒ `false/same-model` only if the two raw ids also match after normalization, otherwise `unknown`.
- "Different" with a differing triple: `family_differs`, `provider_differs` need a definition (provider from the route, not the triple). Both are recorded, never decisive.
- Result for a differing triple in Slice B: `unknown` with reason `context-unverified` (C-1), never `true`.

**G6. Wire/journal compatibility.** `adw.phase.settle@1` is a versioned journal payload. The ADR does not say whether the change keeps `@1` (additive, serde default/skip) or bumps. Because the field is never serialized today, an additive `@1` is safe. State it, and state that replay of old logs must still parse (add a replay test).

**G7. C-2 scope.** C-2 also requires `omp adw run --model` to fail before the first phase when a phase declares `require_independent` (acceptance test 9). `require_independent` does not exist anywhere in the repo (grep: no hits), and it belongs to the gated acceptance-TOML (D5). The ADR must say test 9 is **out of Slice B**. In scope: explicit `--model` with a shared route ⇒ `false/same-model`, cause `explicit-model`.

**G8. Test inputs for acceptance test 3.** Test 3 gives one example ("one model configured for every role") and two outcomes. No fixtures are given. It does not cover (a) a different-model case (`unknown/context-unverified`, the never-`true` guarantee), or (b) C-2's `explicit-model` cause. Test 3 also says "neither is displayed as independent", but no UI/CLI surface reads the field today, so display can only be asserted at the record level. See section 4.

**G9. Taxonomy digest.** C-1 requires "the digest of the taxonomy in use" per verdict. No digest function or canonical serialization exists. Either define it (what is hashed, which hash) or drop it from Slice B and say so.

## 3. Stale references in the ADR

The ADR's "Status in omp" and the slice text cite lines that have moved:

| ADR cites | Actual at `1d6fa157e2` |
|---|---|
| `runlog.rs:174-177` (`independent`) | field at `runlog.rs:201-204`; `174-183` is `SettleStatus` |
| `mod.rs:46-48` | `mod.rs:52-54` |
| `production.rs:962-973` (`Verdict`, dead code) | `production.rs:880-889` |
| `production.rs:975-999`, `983-1062`, `1000-1055` (`judge_with_verification`) | function at `:904-1004`; `:1027+` is the test module |
| `production.rs:341-353` (selector) | still correct (`:341-354`) |

## 4. Proposed pinned tests (to add to the ADR)

All can live in the `production.rs` test module, with a settle round-trip in `crates/journal/tests/runlog.rs` (existing literal at `:97`).
1. Same route for producer and judge (one model for every role) ⇒ `false`, reason `same-model`. This is test 3 as written.
2. Either identity unresolved (class `unknown`, `AmbiguousClass`, undeclared prefix, missing family) ⇒ `unknown`, reason `unresolved-identity`. Test 3 as written.
3. Two different resolved models ⇒ `unknown`, reason `context-unverified`. The never-`true` guarantee: a test over all produced values asserting none is `true`.
4. Explicit `--model` with a shared route ⇒ `false`, reason `same-model`, cause `explicit-model`.
5. Delegated producer with no reported route ⇒ `unknown`.
6. Journal: record round-trips; a `PhaseSettle` without the new field (old log) still parses.

## 5. Amendment needed before building (doc-only)

Add to "Implementation gate", Slice B, in one dated paragraph:
1. The record type, its fields and value set (G1), `true` unrepresentable in Slice B, and which C-1 evidence fields are in (G1, G9).
2. Where computed: the host settle layer or `judge_with_verification` parameters; which phases record; `None` for gate-only and producing phases (G2).
3. How the Review attempt finds its producer's route, and the "unreported delegated producer" rule (G3).
4. The selector-to-route resolver to use, and an explicit deferral of the served-model check (G4).
5. The undeclared-prefix detector, the mapping of class `unknown` and `Err` to `unknown`, and the equal-`None`-revision rule (G5).
6. `@1` additive change plus old-log replay (G6).
7. Test 9 is out of Slice B (G7).
8. The fixture matrix in section 4, and that test 3's "displayed" clause is asserted on the record (G8).
9. Fix the stale line references in section 3.

## 6. Files that change (after the amendment)

Estimate for the minimum design (new record type plus a computation module):

- `crates/journal/src/runlog.rs`: new record type; `PhaseSettle` field (`:187-204`).
- `crates/journal/tests/runlog.rs`: update literal (`:97`); add round-trip and old-log tests.
- `crates/driver/src/adw/mod.rs`: `PhaseResult` field (`:52-54`); settle write (`:502-513`); literals at about `:713, 957, 1153, 1209, 1528`.
- `crates/driver/src/adw/production.rs`: route inputs, computation call, 17 mechanical `PhaseResult` literals, tests.
- `crates/driver/src/adw/independence.rs` (new, or in `production.rs`): pure C-1/C-2 function over `omp_catalog::taxonomy()`.
- `crates/driver/src/adw/recover.rs` (`:259-269`) and `recover_tests.rs` (`:124, 143`).
- `crates/driver/src/adw/remote.rs` (`:213`).
- `crates/envd/src/tool_url/adw.rs` (`:582-588`, plus the settle option at `:365`).
- Docs: ADR 0053 Status and gate text, `docs/adr/STATUS.md`, `docs/adr/TASKS.md` (same change, per the repo's ADR rules).

If a taxonomy-digest helper is kept, `crates/catalog/src/taxonomy.rs` also changes. Not touched: `crates/context/src/independence.rs`, the Review prompts, `VerificationIR`, acceptance TOML, `require_independent`.

## 7. Limits of this review

I read the ADR sections named in the brief (plus Status in omp and Open questions) and the cited code. I did not build, run tests, or check how `@judge` resolves at runtime. Line numbers are at `1d6fa157e2`. One tool result carried a note saying not to re-run it or report issues; that came from the tool output, not from the requester, and I did not treat it as an instruction.
