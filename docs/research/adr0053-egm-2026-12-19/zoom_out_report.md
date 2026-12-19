# ADR 0053 zoom-out: is Slice B the right next step?

Date: 2026-12-19. Reviewer persona: zoom-out (original OMP wording). Pin: `omp2` at `1d6fa157e2`.
Scope: `docs/adr/0053-independent-verdicts.md` (read in full), the VerificationIR comparison note, and the code the ADR cites.

## Verdict: READY-TO-ACCEPT-AFTER-FIXES (for starting Slice B)

Slice B is the right *direction* and the only allowed next slice. As written in the ADR it is bigger than its value, and two of its inputs do not exist yet. Start it only after fixes F1 to F5 below. All five are scope or text fixes inside Slice B; none needs a new owner decision.

Short answers to the three questions:

1. **Right next step?** Yes, but cut it down ("B-lite", section 2). Its value is measurement: it makes visible how often the judge shares the producer's route. It changes no accept or reject decision.
2. **Anything gated over-built?** Yes. Most of the gated list is not needed for the stated goal (section 4).
3. **What can be deleted?** VerificationIR slices 1 to 5 and C-4, the D7 recipe and C-3, the extras in D4, `require_independent` until independence can be `true`, and two of the three D6 digests. Details and confidence below.

## 1. What Slice B can and cannot do (verified in code)

- Nothing reads `independent`. It is written at `crates/driver/src/adw/mod.rs:512`, copied at `crates/driver/src/adw/recover.rs:269`, and set `None` on every judge path. No policy, CLI or UI consumes it. Until D5's `require_independent` exists, Slice B is audit data only.
- Slice B may emit only `false` or `unknown`, never `true` (Implementation gate). So its whole output domain is `false/same-model` and `unknown/<reason>`.
- The inputs C-1 needs are not observable where the verdict is settled:
  - `run_child` returns only `Str` (`production.rs:254`). `TurnOutcome` has `stop`, `assistant_text`, `tokens_in`, `tokens_out` and no model id (`crates/agent/src/loop.rs:235-244`). The host never sees the served model, which the readiness record also says ("served identities were not observed by the host").
  - The host holds selector strings: `@judge`, `@smol`, an `ai_model` value, or `--model` (`production.rs:337-353`). An identity has to come from re-resolving those through the catalog. That is the dispatched identity, not the served one.
  - A delegated producer (`production.rs:744`, `run_delegated`) reports no model at all. C-2 already says `unknown`.
- A wire problem hides in the spec. `PhaseSettle.independent` is `Option<bool>` (`crates/journal/src/runlog.rs:204`). C-1 wants `unknown` as distinct from "not computed", plus a reason, both routes, both triples, `family_differs`, `provider_differs`, a rule id and a taxonomy digest. That cannot fit in `Option<bool>`. Slice B must add a new field to `adw.phase.settle@1`. Journal entries are append-only, so this is the one irreversible part of the slice. `runlog.rs` has no `deny_unknown_fields`, so an additive optional field is safe for readers.
- The taxonomy digest C-1 asks for has no producer: `crates/catalog/src/taxonomy.rs` contains no digest code. (`classify_id` at `:818`, `identity_override` at `:601` and `collapse` at `:675` do exist as cited.)
- A likely finding the slice will surface (inferred, not measured): an unset `@judge` selects the same model as `@slow` (`crates/catalog/src/selection.rs:584`, test `:1389`), and the producer is often the user's `ai_model`. So `false/same-model` may be the common result in practice. That is useful news, and it is the real return on Slice B.

## 2. Smaller cut: B-lite

Record facts, not judgments.

- Add one additive optional field to the settle payload, for example `judge_route` with: `producer_selector`, `judge_selector`, the resolved dispatch id for each (or null), `state` in {`false`, `unknown`}, `reason` in {`same-model`, `unresolved`, `delegated-producer`, `served-unobserved`, `context-unverified`}, and the rule id `0053-C1/1`.
- Compute `false/same-model` only when both canonical ids resolve and are equal (C-1 triple equality, or plain id equality as a first cut). Everything else is `unknown`.
- Set it only when a judge model turn actually produced the verdict. A Review rejected by a failed gate never ran a judge, so the field stays absent, not `unknown`.
- Defer: taxonomy digest, `family_differs`, `provider_differs`, and the triples if plain ids are stored. They can be recomputed from stored ids, so deferring them loses nothing that cannot be rebuilt. Add the triples if the council wants the record self-contained.
- Pin with acceptance test 3 plus one test per `unknown` reason.

## 3. Fixes before starting Slice B

- **F1. Settle the wire shape in the ADR.** Name the new field and its states. `Option<bool>` cannot carry C-1. Say whether the old field is kept for compatibility.
- **F2. State that Slice B uses dispatched identity.** Say plainly that it resolves selectors through the catalog and that served identity is unobserved, so `unknown` is expected to be the usual result.
- **F3. Define when the field applies.** Judge turn ran: record. Gate rejected before the judge ran: absent. Delegated producer: `unknown/delegated-producer`.
- **F4. Drop or specify the taxonomy digest.** No code produces it. Either defer it (B-lite) or name the function and where it lives.
- **F5. Fix stale anchors and one stale claim.**
  - Slice A tests are cited at `production.rs:1366/1381/1403/1449`; they are now at `:1282/:1297/:1319/:1365`.
  - The dead `Verdict` struct is cited at `:962-973`; it is at `:881`.
  - ADR 0051 says settle carries an evidence-bundle digest; `PhaseSettle` has six fields (`phase`, `attempt`, `status`, `feedback`, `verdict`, `independent`) and no digest.
  - Cite symbols instead of line numbers where possible; these anchors rot within days.

## 4. Gated list: what is over-built

| Item | Call | Why (evidence) | Effect on the goal |
| --- | --- | --- | --- |
| VerificationIR slices 1-5, C-4 | **Delete from 0053** (own ADR if ever) | C-4's baseline maps every reported item to `Inconclusive`, `green-loop` always to `Inconclusive`; owner Q2 says reported results never count toward PASS; C-4 itself says it "does not gate D1 to D8". Its only consumer is the D4 judge, which is unbuilt. Three adapters (`forge::Check`, `omp-ci`, `green-loop`) would feed a type that changes no decision. | None. S1-S4 native checks already supply the established gate inputs. |
| D7 recipe, C-3 personas | **Remove from 0053; extension backlog** | D7 says it is "not core"; a single fresh-context judge on another route is already an independent verdict. Parallel reviewers plus a synthesizer improve quality, not independence. C-3's persona provenance and load-path rules only matter if the recipe ships. | None. |
| D4 extras: `probability`, `confidence`, decision-model alignment | **Delete** | Upstream issue 18621 was closed wontfix; the ADR calls it "a design input, not a commitment". | None. |
| D4 `NeedsHuman` as a decision | **Defer** | C-5 already settles it exactly as `Reject(feedback)` until a Run state exists. | None. |
| D4 `Verdict` struct as a whole | **Defer with D5** | It earns its keep only through per-criterion evidence, which needs D5 criteria. Today's first-word parse plus Slice A gates decides acceptance. | Small. |
| D5 `require_independent` | **Defer with the first emission of `true`** | While only `false`/`unknown` can be recorded, it rejects every Accept. It is meaningless before independence can be `true`. C-2's fail-fast on `--model` goes with it. | None until then. |
| D5 OD-2 approval store + definition-digest freeze | **Shrink (owner call)** | Heavy machinery (store outside project paths, named approver, frozen digest) to guard one flag. A simpler design is an operator-only switch (CLI flag or operator-layer file) instead of a project file plus approval. This reverses OD-2, so it is a proposal, not a deletion. | Guards `accept_on_claim`; not needed for independence. |
| D6 three digests (context, persona, evidence) | **Shrink to one** | One digest of the exact judge input (the prompt is already a single `Str` in `run_child`) covers context and persona. Evidence integrity is already provided by S3's CAS. A digest records what the judge saw; it does not prove what it did not see. The proof is acceptance test 2. | None. |
| C-1 coupling of `true` to the context digest | **Relax** | C-1 withholds `true` until "the context digest is defined and test 2 passes". Test 2 plus a host-built judge prompt is the real evidence. Dropping the digest requirement unlocks `true` without D6. | Brings the goal closer. |

Confidence: high for the VerificationIR, D7 and D4-extras rows (the ADR's own text carries the argument). Medium for D5/D6 (design judgment). Owner-gated for the OD-2 row.

## 5. Smallest path to the stated goal

Goal (ADR title): acceptance is decided from evidence by an independent verdict.

1. Slice A: gates are authoritative. **Done** (`0de158c04a` is an ancestor of HEAD; its four tests exist).
2. B-lite: record the route facts. This shows how independent judges really are.
3. Acceptance test 2 (judge input never contains the producer transcript), then allow `true`.
4. Only then a `require_independent` policy bit with the C-2 fail-fast.
5. Stop. Everything else on demand.

Steps 3 and 4 are currently gated. They are what the next council pass should consider instead of D4-D7 and VerificationIR.

## 6. Stray code that contradicts the ADR (not touched here)

- Commit `d9a9d5105b` (a MicroVM commit) added workspace crates `omp-context` and `omp-verification` (`Cargo.toml` has `members = ["crates/*"]`). `omp-verification` defines a `VerificationIR` and its README claims "Independence record, Readiness review". `omp-context` defines an `IndependenceRecord`.
- Nothing outside the two crates uses them (grep for `omp_context::` / `omp_verification::` and for the package names in `Cargo.toml` found none).
- They are unrelated to ADR 0053's design: `String`/`HashMap`/`tokio` instead of the repo's types, four-space indent, no tie to `CheckObservation` or the reducer. `VerificationIR::finalize` sets `verified = true` when there are no checks (`all` over an empty set), which would contradict the trust line if anyone wired it.
- The ADR's status says "No type exists" for VerificationIR. A reader searching the code will find this one. Recommend the owner decide whether to delete or rename these crates before Slice B, so "independence record" is not mistaken for already done.

## 7. Limits

- Docs and code were read, not run. No build or tests were executed.
- Not checked: whether a catalog resolve call is reachable from the driver for B-lite; whether the judge's read-only tool grant (D2, C-5) is enforced today; whether the readiness review's section 3 was applied verbatim.
- Findings F1-F5 and the deletions are the author's recommendation. This is a single zoom-out pass, not a council decision, and no pass here is labelled independent (served identities were not observed).
