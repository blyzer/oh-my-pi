# ADR 0056 P1: mid-turn copy-point cache measurement

Status: runbook (2026-12-09). Figures from the 2026-12-08 spike are in
[`docs/adr/0056-subagent-consult-tools.md`](../adr/0056-subagent-consult-tools.md).
After #925, clean-source replicates hit about **0.995** cached-input share at the
copy point. **Mid-turn was not re-measured** after that fix (still **0.700** in the
pre-fix median of five runs).

This document records how to repeat the **mid-turn** half of P1 with the same
controls as the ADR.

## Stop condition

If cached tokens are about zero when prefix hashes match, mark D6 rejected and
stop. Otherwise record the copy-point cache hit ratio and file it in the ADR P1
result table.

## Prerequisites

- Built `omp` from this tree (`just build` or `cargo build -p omp-app`).
- A configured Anthropic (or chosen) chat route with prompt caching enabled:
  `omp auth list` must show at least one account for the model you will use.
- Budget: the 2026-12-08 spike spent about **1.08 USD** for clean-source
  replicates only; mid-turn adds at least one more run (recommend two replicates).

## P1 controls (must hold)

1. **Prefix hash:** Serialize the system prompt and tool declarations of the
   child's **last** provider request and of the copy's **first** request. Report
   a cache ratio only when these digests are **equal**; otherwise record
   `prefix_mismatch` and do not treat provider cache numbers as valid.
2. **Mid-turn source:** Copy the child's journal while a turn is still open
   (tool batch in flight or assistant stream not settled), not at a clean turn
   boundary.
3. **Cached tokens:** Take `cache_read` (or provider-equivalent) from the usage
   object on **both** requests; report
   `copy_cache_hit = copy_cached / copy_input` where `copy_input` is total prompt
   tokens attributed to the copy's first request (input + cached read, per your
   provider).

Optional control: compare against the child's **next** request on the live
child after the copy probe (ADR table column 2).

## Procedure (operator)

### 1. Start a child that will stay mid-turn

In an interactive project session (`omp chat`):

1. Set `sv_task_recursion_depth` to `0` (probe is depth-0 only).
2. Launch a `task` child with a prompt that triggers at least one tool call and
   does not finish quickly (for example: read several files, then answer).
3. As soon as the child has **started** inference for the current turn and you
   see tool activity (or an assistant stream) **before** the turn settles, note
   the child's session path:
   - From `/hub`, or
   - `ChildResult.session_path` in the tool result when it eventually completes
     (for a live copy you need the path **before** completion — use hub or
     `sessions_dir` listing).

The child's journal path is `<sessions_dir>/<child-id>.oms`.

### 2. Snapshot copy (same mechanism as `/seance`)

From a second shell in the same project (or a small helper using
`omp_driver::consult::prepare_root`):

1. Copy bytes with `prepare_root` into `<temp>/omp-consult-<ulid>/session.oms`
   plus blobs and session-local tree (see `crates/driver/src/consult.rs`).
2. Do **not** open the live child journal for write.

### 3. Probe turn on the copy

Compose a kernel on the private copy with the **same** model and equivalent tool
roster as the child (not the read-only seance roster). Send one short user
message matching the completion-probe shape (one JSON line request), for example:

```text
Reply with exactly one JSON line: {"pct":50,"stage":"…","watch":"…"}
```

### 4. Record usage

Capture provider usage for:

- Child's last request before copy (from child's next inference or logged usage).
- Copy's first request after composition.

Record system/tools digests (see script below).

### 5. Replicate

Repeat steps 1–4 at least **twice** on mid-turn copies after #925.

## Helper script

`scripts/measure-adr0056-p1-midturn.py` checks auth, reminds you of the steps,
and accepts **manual** result lines to produce a JSON summary under
`/tmp/adr0056-p1-midturn/` (or `--out`).

It does **not** drive the TUI; mid-turn timing still needs an operator.

## Filing results

Update:

- `docs/adr/0056-subagent-consult-tools.md` — P1 result table (mid-turn row).
- `docs/adr/STATUS.md` and `docs/adr/TASKS.md` — close the mid-turn re-measure
  item when numbers are recorded.

## Related code

- Notice wire fix (#925):
  `crates/ai/src/codec/anthropic.rs` (`is_system_notice`,
  `notice_keeps_its_own_wire_message_and_later_prompt_does_not_merge_into_it`).
- Copy primitive: `crates/driver/src/consult.rs` (`prepare_root`).
- Probe parser (P2, unwired): `crates/driver/src/completion_probe.rs`.