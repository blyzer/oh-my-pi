> Provisional answers of 2026-12-25 on ADR 0084 explicit-marker overflow and ADR 0087 O3, O4 and O5. Given by the process the owner delegated while away; not owner-reviewed. The owner may overturn any of them. Recorded in ADR 0084, section "Provisional answers of 2026-12-25 on explicit-marker overflow", and ADR 0087, section "Provisional answers of 2026-12-25 on O3, O4 and O5".

# Provisional answers: ADR 0084 marker overflow, ADR 0087 O3 to O5 (2026-12-25)

## Provenance

The owner was away for six hours on 2026-12-25 and delegated these questions to a fixed process:

1. An EGM council (one worker with design, readiness and zoom-out viewpoints, not independent votes).
2. For ADR 0084, a judge; for ADR 0087 O3 and O4, an EGM reviewer; O5 had no reviewer. Then the advisor (round 1) on all of them.
3. An AI council of three independent seats (opus, Fable, sonnet). Each seat said it did not read the other seats' files.

The sources were scratch notes outside the repository and are not kept. Their substance is below: the council notes `84markers.md`, `87o3o4.md`, `87o5.md` (the O5 experiment) and `87o5-council.md`; the judge `JudgeMarkers2.md`; the reviewer `Review87O3O4.md`; the advisor `advisor-round1.md`; the seats `council-opus.md`, `council-fable.md` and `council-sonnet.md`.

All reviews were source reads. No tests were run. Three things were executed: the O5 `setrlimit` experiment on macOS; the advisor's re-run of the `setrlimit` check on the same machine; and one grep by the opus seat, which found no crate outside the codecs and the stored-conversation passthrough that constructs an explicit `CachePoint`. Nothing here authorizes code.

## Council tally

| Question | opus | Fable | sonnet | Result |
|---|---|---|---|---|
| ADR 0084: reserve one slot for the automatic tip when explicit markers fill the cap | Do not reserve | Do not reserve | Do not reserve | 3-0, do not reserve |
| ADR 0087 O3: record ordinary `eval` nested calls | Leave unrecorded until the owner names a consumer | Same | Same | 3-0, leave unrecorded |
| ADR 0087 O4: phased mutating tools | Adopt, with the advisor's amendments | Adopt | Adopt | 3-0, adopt |
| ADR 0087 O5: no memory enforcement on Bubblewrap and Seatbelt | Accept unavailability; no opt-in yet | Approve an explicit opt-in; refusal stays the default | Accept unavailability; no opt-in now | 2-1, accept unavailability; flagged for the owner |

The seats also voted on ADR 0082 S4. That vote is not recorded here.

## ADR 0084: explicit-marker overflow

**EGM council.** Degrade with a record; do not reject. It proposed keeping the earliest markers.

**Judge (ACCEPT-WITH-FIXES).**
- A breakpoint caches the whole prefix up to it. With keep-earliest, everything after the fourth marker stays uncached, and that suffix grows every turn. Keep the latest markers, as today's code does.
- The council's rule silently reversed today's rule and the ADR interim text.
- Explicit points are not stripped under off today. Policy strips need their own reason, not `BudgetExceeded`.
- It did not confirm Anthropic's rule that `1h` breakpoints must precede `5m` ones.

**Advisor ruling.** Degrade, never reject. Keep the latest markers (today's selection, unchanged). Strip policy-disabled markers (off, privacy ceiling, route-disable) before budgeting. Record one `Dropped` per removed marker under feature `chat.prompt_cache`: reason `BudgetExceeded` for overflow, `PolicyDisabled` for a policy strip. No prompt content in records. Add `PolicyDisabled` to the R8 reason list. The `1h` before `5m` rule does not affect this, because dropping the earliest markers keeps relative order.

The advisor corrected the judge on one point: keep-latest does not itself cover the tip. With four or more explicit markers, the tip is cached only if the caller marked it, under either rule.

**Code facts the advisor verified** (rechecked at `e4e8703d86` for this note):
- `crates/ai/src/codec/anthropic.rs:1876-1884`: `budget_cache_breakpoints` clears `marked[..overflow]`, the earliest markers, and records nothing. The function returns nothing (`:1857`).
- `anthropic.rs:1886-1889`: with four explicit markers, `free == 0` returns before the automatic tip candidate is built.
- `anthropic.rs:1782`: explicit `CachePoint` parts are "honoured regardless". The owner's P1-Q8 strip is not in code.
- `anthropic.rs:2250` and `:2354`: the Anthropic `adjustments` vector is always empty.
- `crates/ai/src/receipt.rs:46`: `ReasonId` is a string newtype, so a new reason needs no type change. `Adjustment::Dropped` is at `receipt.rs:96`.

**Council (3-0).** Do not reserve a slot for the automatic tip. A reserved slot would drop a marker the caller chose and break "explicit markers consume budget first". A caller who wants the tip cached marks it, and keep-latest keeps that marker. Cost accepted: a caller with four markers in the prefix and an unmarked tip pays full input price for the suffix every turn.

**Not part of the provisional answer: a record for the skipped automatic tip.** The opus seat recommends recording the skipped tip once, with feature `chat.prompt_cache` and reason `BudgetExceeded`. The sonnet seat proposed recording it in the same `Dropped` or adjustment record, without naming a reason. The Fable seat noted that no record says so today because nothing overflowed. The council did not vote on it.

**Still open:** the `1h` before `5m` ordering rule against provider docs.

## ADR 0087 O3: ordinary `eval` nested calls

**Facts (council, confirmed by the reviewer).**
- A nested `tool.<name>()` call gets no journal entry of its own. `admit_nested` (`crates/envd/src/eval/bridge.rs:1004-1026`) refuses explicit `deny`, applies roster restrictions, never prompts, and logs only refusals.
- There is no envd-to-Session write path, and `call_update` rejects the reserved `kernel` key.
- Explicit deny and roster restrictions do apply to nested calls (ADR 0006, 2026-10-04 amendment). So the ADR words "not scoped" and "unscoped" are wrong. The reviewer's wording: not grant-scoped and not envelope-scoped.
- `argument_scoped` is at `crates/envd/src/admission.rs:476`, not `:467`.

**Advisor ruling.** No enforcement (grants, budgets, envelope) moves onto ordinary eval. Journal-only recording is a direction, not a slice. It waits for slice 1 (fold exclusion and crash-uncertain tests green), a named journal seam and an owner-named consumer. The owner phrase "records every tool dispatch for audit" describes the new capability, not ordinary eval.

**Council (3-0).** Leave ordinary eval unrecorded until the owner names a consumer, and say so in the ADR. The sonnet seat said not to commit a journal-only slice now.

**Still open:** for the owner, name a consumer or leave ordinary eval unrecorded. For the council, what happens when a write-ahead record cannot be written, without adding a refusal, and a volume bound, since ordinary eval has no call budget.

## ADR 0087 O4: mutating tools and `bash`

**Reviewer.** The ADR 0053 text the council cited (`0053:1161-1170`, OV-1 to OV-9) is about overriding a judge's verdict, and OV-1 to OV-9 are a draft that authorizes no code. It is not authority for O4.

**Advisor ruling.** The phased answer stands on ADR 0006 and ADR 0087 D6 alone.
- Phase 1: `read`, `grep`, `find` only.
- Phase 2: `write` and `edit`, conditional and not authorized. It needs slice 1 live, crash semantics for a dispatch with no settle, argument-level path scopes, and a path-scoped per-run prompt at scope `Call` only (never `Turn`, `Session` or `Persist`). `deny` and plan-mode restrictions are never overridable. The ADR 0053 approval store and authenticated principal come off the prerequisite list, because phase 2 has no persisted approvals.
- Phase 3: `bash` undecided; default no; needs its own proposal. The ADR 0006 O-11 reopening (per-call admission for nested calls) moves from phase 2 to phase 3, because phase 2 has no per-call admission. `bash` declares effects `*`, and ADR 0054 builtins admission does not travel to nested calls.

**Council (3-0).** Adopt. Before phase 2 is proposed, show that `write` and `edit` report effects per path argument. The prompt must show the globs and the granted tools.

## ADR 0087 O5: memory bound on backends that cannot enforce it

**Experiment.** macOS arm64. `setrlimit` for `RLIMIT_AS` and `RLIMIT_DATA`, 256 MiB to 8 GiB, was called from fresh Python 3.15 wrappers before launching the interpreter, and directly through libc at 256 MiB. Every call was rejected: `ValueError` in Python, and -1 with errno 22 (EINVAL) through libc. The embedded free-threaded CPython 3.14 interpreter ran only the unlimited baseline (four threads, 200 MiB, exit 0). No limited workload ran. The advisor re-ran the check with the system `python3` at 256 MiB and got the same rejection. The experiment proved only that `setrlimit` was rejected with EINVAL. Nothing about Linux, the real worker or a safe floor follows from it.

**Advisor ruling.** "Refuse before spawn when the backend cannot enforce the memory bound. Best effort is an explicit opt-in that records the gap and never claims the memory capability." Any rlimit path waits for a Linux test with the real orchestration worker, including deliberate over-limit failures. No numeric floor is approved. On macOS the best-effort candidate is Seatbelt's sampled RSS watchdog, declared only under `AllowCaveats`, not an rlimit. The advisor handed two items to the owner: accept that orchestration is unavailable on Bubblewrap (and on Seatbelt unless `Reject` accepts it), or approve the opt-in; and fix the memory metric and whether descendants count.

**Council (2-1).** opus and sonnet: refuse before spawn under `DegradationPolicy::Reject`, accept unavailability on Bubblewrap and Seatbelt meanwhile, and approve no opt-in now.
- opus conditions: fix the memory metric and the descendants question, complete the per-backend table (gate condition 6, including Seatbelt under `Reject`), then bring the opt-in back as its own owner question. opus also proposed checking a delegated cgroup v2 scope for the Bubblewrap child.
- sonnet: an opt-in may be proposed once a real mechanism is named and tested, for example Seatbelt's sampled RSS watchdog under `AllowCaveats` on macOS, or a Linux rlimit shown with the real worker.

**Minority (Fable).** Approve an explicit opt-in, default off, set by the user only, relaxing resource limits only, recorded in `orchestration.grant`, never claiming the capability. Two findings:
- Process count has the same gap as memory: Bubblewrap disclaims `ResPids` (`crates/sandbox/src/backends/bubblewrap.rs:360`), and the default budget sets 16 processes (ADR 0087 D7).
- The opt-in mechanism would be an entry in `spec.tolerated`: Bubblewrap's `Reject` path fails only on `unavailable.difference(spec.tolerated)` (`bubblewrap.rs:96-104`).

**Flag.** The council split, and the advisor's ruling leaned toward the minority opt-in. `AGENTS.md` asks to stop and ask the owner on a split choice. The owner delegated, so the process proceeded, but O5 is flagged for the owner's early attention.

**Seatbelt under `Reject`** (verified at `e4e8703d86`): Seatbelt's capability set has no `ResMemory` or `ResPids` (`crates/sandbox/src/capability.rs:320-332`); under `Reject` the runner refuses an unenforced requested capability unless `spec.tolerated` lists it (`crates/sandbox/src/runner.rs:248-256`); the RSS watchdog caveat is added only under `AllowCaveats` (`crates/sandbox/src/backends/seatbelt.rs:412-425`).

**Still open:** for the owner, unavailability or the opt-in, the memory metric, and whether descendants count. For the council, the rest of the per-backend table (AppContainer under `Reject`, Landlock, a process-count column) and the cgroup v2 check.
