# omp² plan (reconstruction)

**This is not the original `PLAN.md`.** The original was never committed: `.gitignore` excludes
`/*PLAN.md` and `/.plan/` as local-only scratch. This file collects what the repository still says
about it, written 2026-12-26 from `omp2` at `2f92f3b5aa`. Where nothing survives, it says so.

## How this file works with `AGENTS.md` and the ADRs

| File | Holds | If they disagree |
|---|---|---|
| `AGENTS.md` | The rules contributors and agents must follow | Wins on what is required |
| `docs/adr/` | Why each decision was made, and its current status | Explains; does not override |
| `docs/PLAN.md` | What survives of the plan, and where code misses the rules | Wins on nothing |

Do not copy rules into this file. Change a rule in `AGENTS.md`, record the reason in an ADR, and
update the gap table below when the code changes.

## What the original was

- `AGENTS.md`: the "authoritative plan — locked decisions D1-D8, defect ledger, 8 parts +
  checklists".
- `README.md`: the "P0–P7 verification gate ledger".

## Locked decisions

| Id | State |
|---|---|
| D1–D4 | **Lost.** No quoted text found. |
| D5 | Recovered in part: cancellation and extension worker isolation |
| D6 | Recovered in part: "One mailbox, no gate chain" |
| D7, D8 | **Lost.** No quoted text found. |

### D5 (as amended 2026-08-19)

Quoted in `docs/py/00-overview.md` and `docs/py/01-devices.md`:

> Py/extension tools: supervised worker processes, one per active extension, keyed
> `(layer, tier, extension)`; pooling is explicit opt-in fate-sharing. Cancel = **SIGKILL** of that
> extension's process group + respawn; blast radius is one extension. Interpreter interrupts are
> **courtesy, never the mechanism**.

The original wording locked a "warm pool of one". The amendment note records that per-extension
processes resolve a deadlock between cancellation and concurrency. Related:
[ADR 0016](adr/0016-cancellation-needs-a-kill-boundary.md),
[ADR 0054](adr/0054-python-for-extensions.md).

### D6 (as amended 2026-08-19)

Quoted in `docs/py/00-overview.md` and `docs/py/01-devices.md`:

> [A tool batch] runs concurrently exactly as the model issued it: no batch-level admission
> scheduler, no parallelism detection, no reordering

As amended, each invocation gates independently: "the environment asks a per-invocation admission
query, and Core answers it by running the hook phase procedure". The ban on approval prompts "binds
the batch dispatch path, not the per-invocation decision procedure". Related:
[ADR 0013](adr/0013-tool-execution-is-a-state-stream.md),
[ADR 0023](adr/0023-directors.md).

### Other citation

`docs/py/01-devices.md` cites `PLAN.md:252` for registry-owned arbitration of competing tool claims
(`Claim` / `PrecedenceTie` in `crates/tool`). The cited text itself is not quoted.

## Owner rules that survived in full

`AGENTS.md`, "Locked Deviations from pi (owner decisions — NEVER port back)". Its relation to the
numbered D decisions is not recorded.

## Where code misses the locked rules

Found by reading code on 2026-12-26; nothing was built or run.

| Rule in `AGENTS.md` | What the code does | Record |
|---|---|---|
| File edits go through the envd document authority | `ast_edit` renames and writes files directly (`crates/tools/src/ast_edit.rs`) | [0018](adr/0018-document-authority.md) |
| Fuzzy 3-way rebase | Wording mismatch more than a defect: the rebase is exact (unchanged, unique bytes only, `crates/envd/src/docserver/rebase.rs`); fuzzy matching happens earlier, when `old_text` is located (`edit_adapter.rs`) | [0018](adr/0018-document-authority.md) |
| Local ML through candle, never C/C++ binding graphs | The opt-in `local-embedding` feature uses `fastembed`, which pulls ONNX Runtime | [0019](adr/0019-runtime-and-local-ml-dependencies.md) |
| Prompt slots are banded (Frozen/Stable/Dynamic/Volatile) | Bands are assembled by hand; `SlotAssembler`, which the P5 proof exercises, has no production caller | [0032](adr/0032-banded-prompts.md) |

Not a locked rule, but the most serious gap found: configured secrets are not masked on model
requests ([0033](adr/0033-credentials-and-secrets.md)).

## Acceptance proofs

From `crates/e2e/README.md`. These are the proofs the tree has today. Whether they match the plan's
P0–P7 gates one for one is not established.

| Proof | Contract |
|---|---|
| P1 | Concurrent document leases keep pinned reads and rebase non-overlapping stale writes |
| P2 | Cancellation scopes preserve journal consistency |
| P3 | Timeouts and job lifecycle use one detached-job primitive |
| P4 | Only the live tool schema is advertised; `tool.call@1` records its `rev` |
| P5 | Prompt-band hashes preserve the provider cache prefix |
| P6 | A killed writer loses only a torn tail; reopening reproduces the last committed tree |
| P7 | The production chat host handles input, streaming, resize, replay, and terminal restore |
| P8 | Throughput recorder; timings do not gate |
| P9 | Isolated worktrees and extension Director/Component registration |
| P10 | Lifting historical tool calls is idempotent |

See [ADR 0057](adr/0057-acceptance-proofs.md) for which of these CI runs.

## Open work

The defect ledger and the checklists are lost. The closest live substitute is the
"Status in omp" section of each [ADR](adr/README.md), and, for omp v1 parity,
[ADR 0060](adr/0060-rpc-parity-with-omp-v1.md).

## Other local-only material the tree refers to

`.plan/feature-map/`, `.plan/parity-regression-audit.md`, `.plan/quirks/`, `.plan/qa/`,
`.plan/ext-gaps/`, and `.plan/user-requests/` are cited but were not found in history. Ask the
repository owner for them before treating this reconstruction as complete.

## Where else was searched

The root-path commit history of `can1357`'s 60 public non-fork repositories showed no `PLAN.md`, and
code search (default branches) found no file of that name. The only one in this repository's history
is `packages/browser-extension/PLAN.md` from October 2025, which belongs to pi and is unrelated.
