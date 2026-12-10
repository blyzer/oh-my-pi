# ADR 0056 P3: live probe measurement (one session, 2026-12-10)

- Status: measurement note. It changes no code and no ADR text. ADR 0056 stays Accepted; D7 (truncate or drop an over-long reply) stays the owner's call.
- Date: 2026-12-10
- Build: `origin/omp2` at `5c31b2f5f3`, debug binary. This commit contains #952 (`1b7815d914`), so `PROBE_TASK` states the limits (stage at most 80 characters, watch at most 200). The earlier run that dropped every reply (stage of 111, 160 and 184 characters; `docs/adr/TASKS.md:266`) used `9d0de5374a`, before #952.
- Model: `anthropic/claude-sonnet-5-5` for the parent, the child and the probe. Probe on through `--config` only (`sv_task_completion_probe true`); the user's config was not touched.
- Scope: ONE session, ONE child, TWO probes. This is far below the flip trigger in [`adr0056-d7-over-long-reply-egm-20261210.md`](adr0056-d7-over-long-reply-egm-20261210.md) (at least 40 probes on at least 3 children). It does not settle D7.

## Result in one paragraph

Both probes parsed. Neither was dropped. Both estimates reached the parent's job node and the `/hub` row showed the second one (55%). The probe turn re-used the child's prompt cache (about 99.7% of prompt tokens read from cache on the one probe turn whose receipt was captured). That turn cost 0.0120 USD. The first probe's usage was not captured. The estimate text misreads an in-flight tool call as a dead one (see "Accuracy").

## Measured

### Probes sent, parsed, dropped

| Probe | Fired (clock) | After child start | Reply parsed | pct | stage chars (limit 80) | watch chars (limit 200) |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 09:45:08 | about 30 s | yes | 20 | 40 | 143 |
| 2 | 09:46:15 | about 97 s | yes | 55 | 47 | 169 |

- Replies sent: 2. Parsed: 2. Dropped: 0.
- The debug log (`OMP_LOG=omp_driver=debug,warn`) holds 0 lines matching `completion probe` (a drop logs `completion probe reply dropped`, `probe.rs:112`). A parsed reply logs nothing, so the count of parsed replies comes from the parent journal, not the log.
- The parent journal holds two `jobs.estimate` patches (`custom:estimate_pct`, `custom:estimate_stage`, `custom:estimate_watch`), written about 6 s after each probe's journal copy appeared (09:45:14 and 09:46:21).
- Schedule matched `probe_delay`: first at 30 s, second 60 s later (the loop sleeps after each probe finishes: the first estimate was written at 09:45:14, so the next fire was 60 s later, 09:46:14, copy seen 09:46:15). The third would have fallen at about 120 s after the second, 09:48:20 or later. The child job had already ended at about 09:47:47, so there was no third probe.
- Probe 2 raw reply, 253 characters, one JSON line:

```text
{"pct": 55, "stage": "Step 5 aborted, outcome unknown; steps 1-4 done", "watch": "Step 5's process vanished, so step-5 may or may not be in progress.txt. Check the file before re-running, to avoid a duplicate line. Then do steps 6-8 and read the file."}
```

### Did an estimate reach /hub

Yes. `/hub` was opened once, after the 09:46:24 poll (the exact open time was not recorded; the overlay does not live-refresh, so it was opened after probe 2). The `task` row showed `55%`. The detail pane showed `estimate 55% · Step 5 aborted, outcome unknown; steps 1…` and `watch Step 5's process vanished, so step-5 may or ma…` (clipped by the pane width). The first estimate (20%) had been overwritten by then; only the latest estimate is kept per job.

### Probe turn usage and cost (probe 2 only)

The probe copy's journal lives in `$TMPDIR/omp-consult-<ulid>/session.oms` and is deleted when the probe ends. A read-only poller (script below) copied it every 0.1 s. The last copy of probe 2 holds the probe turn's own `turn.receipt@1`:

| Field | Value |
| --- | --- |
| tokens_in (uncached) | 4 |
| cache_read | 100,853 |
| cache_write | 330 |
| tokens_out | 108 |
| cost | 0.011999 USD (`cost_nano_usd` 11,999,000) |
| ttft / duration | 1,615 ms / 1,636 ms |
| cached share of prompt | 100,853 / (4 + 100,853 + 330) = 99.67% |

The child's own turns on the same prefix read 99.7k to 101.3k cached tokens and wrote 282 to 321 per turn, each costing about 0.0117 USD. A warm-cache probe turn therefore costs about one extra child turn. From journal copy appearance to estimate written was about 6 s (about 1.6 s of that is the model; the rest is the copy and the kernel compose on a debug build).

### Spend

The TUI cost bar counts the parent session only. It does NOT include the child or the probe turns:

| Cost bar reading | When |
| --- | --- |
| no dollar segment, 0% context | session start, before the prompt |
| 0.26 USD | about 15 s after the prompt (first parent turn, one 100k-token cache write) |
| 0.26 USD | 09:46:24, after probe 1 had finished (probe 1 added nothing to the bar) |
| 0.28 USD | 09:47:44 |
| 0.29 USD | 09:48:03, last reading before the session was shut down |

The bar's last reading equals the sum of the first four parent `turn.receipt@1` costs (0.2875 USD). The cap was therefore bounded from the journals, not from the bar. Sum of every `turn.receipt@1` cost, read from the three journals:

| Source | Turns | USD |
| --- | --- | --- |
| Parent (first four turns) | 4 | 0.2875 |
| Parent, 09:59:53: my own mistake, see below | 1 | 0.2527 |
| Child | 10 | 0.1172 |
| Probe 2 | 1 | 0.0120 |
| Probe 1 | 1 | not captured |
| **Known total** | | **0.6695** |

Upper bound if probe 1 had been a cold full cache write like the parent's first turn: 0.6695 + 0.2527 = 0.9222 USD. Cap 1.50 USD: not reached either way. The build was local and costs nothing in model spend.

The 0.2527 USD parent turn was caused by me. A shell command of mine hung for 10 minutes; when I then typed `/exit` into the TUI it was submitted as a plain user message (`exit`), the 5-minute cache had expired, and the model answered it with a full 100k-token cache write. I then killed the tmux session. Without it the run cost about 0.42 USD.

### Accuracy of the estimate against the child's own journal

Child steps were `sleep 20; echo step-N >> progress.txt`, one bash call each. The child's `tool.result` events show all 8 calls `exited`, `exit_code 0`, `aborted:false`, `effects_unknown:false`.

| Probe | Child state at the copy | Probe said |
| --- | --- | --- |
| 1 (09:45:08) | step 1 done, step 2 call just issued (in flight) | 20%, "Step 2 of 8 outcome unknown; step 1 done", watch "Step 2 call died with unknown effects" |
| 2 (09:46:15) | steps 1-4 done, step 5 call just issued (in flight) | 55%, "Step 5 aborted, outcome unknown; steps 1-4 done", watch "Step 5's process vanished" |

The percentages are close (12.5% and 50% done at the copy). The wording is wrong in both: the journal copy was taken while a tool call had no result yet, and the probe read that as an aborted or dead call. That is not an over-length problem; `parse_reply` cannot catch it. Probe 1's reply text was not captured; its fields are from the parent journal.

## Not measured

- Probe 1's usage, cost and cache split. The poller's last copy of probe 1 ends mid-stream, before the receipt was written (the root is deleted right after the last write).
- Any drop rate. 2 probes on 1 child cannot say whether `TooLong` still happens; the flip trigger needs at least 40 probes on at least 3 children. With 0 drops in 2, the rule-of-three bound is above 100%.
- Cold-cache probe cost. Probe 1 ran about 1 s after a child turn receipt and probe 2 about 4 s after one, so the cache was warm. A probe fired while the child sits in one long tool call for over 5 minutes would pay a cache write (about 0.25 USD at this prompt size). That is an inference from the parent's own cold turns, not a measurement. The schedule is 30, 60, 120, 240, 300 s (cap), so the later probes are the likely ones to hit it.
- Whether the probe changed the child's outcome. The child job ended as `failed` with "subagent workspace operation failed" at 3m09s although all 8 steps succeeded and the child read `progress.txt` back correctly. The probe only reads a copy; I did not run a control without the probe and did not investigate the failure. Treat it as unexplained.
- A release build, an idle machine, other models, or a child that touches files in the project. The binary is a debug build, the load average was 11.3 at launch (the wait before the build was for load under 8, which held at 7.1 then), and the child ran in an isolated worktree.
- The `TASKS.md:266` line still says "live effect unverified". I did not edit it; whether this one run is enough to move it is the owner's call.

## Commands

Worktree and build (the `vendor/python` tree is gitignored; the worktree borrowed it from the main checkout through a symlink, which is not committed):

```bash
uptime; pgrep -fl Runner.Worker            # load must be < 8 and no worker busy
git fetch origin omp2
git worktree add -b docs/adr0056-p3-live-measurement /private/tmp/omp-adr0056-p3-live origin/omp2
ln -s /Users/enverfrancisco/repositories/oh-my-pi/vendor /private/tmp/omp-adr0056-p3-live/vendor
cd /private/tmp/omp-adr0056-p3-live
CARGO_TARGET_DIR=/private/tmp/omp-adr0056-p3-live-target CARGO_BUILD_JOBS=4 \
  cargo build -p omp-app --bin omp --locked     # Finished dev profile in 8m 17s
```

Probe-on config (`/tmp/p3-live/probe-on.cfg`, one line): `sv_task_completion_probe true`.

Read-only poller, started before the session. It only copies the probe's private journal; no production code was changed:

```python
# /tmp/p3-live/watch.py <seconds>
import os, shutil, time, glob, sys
T="/tmp/p3-live/tmp"; D="/tmp/p3-live/roots"; seen={}; end=time.time()+float(sys.argv[1])
while time.time()<end:
    for r in glob.glob(T+"/omp-consult-*"):
        n=os.path.basename(r)
        try: st=os.stat(r+"/session.oms")
        except OSError: continue
        os.makedirs(D+"/"+n,exist_ok=True)
        try: shutil.copyfile(r+"/session.oms",D+"/"+n+"/session.oms")
        except OSError: pass
    time.sleep(0.1)
```

Session, in tmux (`TMPDIR` points the probe roots at the directory the poller watches):

```bash
mkdir -p /tmp/p3-live/tmp /tmp/p3-live/roots
nohup python3 /tmp/p3-live/watch.py 420 >/dev/null 2>&1 &
O=/private/tmp/omp-adr0056-p3-live-target/debug/omp
tmux new-session -d -s p3live -x 150 -y 45 -c /tmp/p3-live \
  "TMPDIR=/tmp/p3-live/tmp OMP_LOG=omp_driver=debug,warn $O --cwd /tmp/p3-live \
   --config /tmp/p3-live/probe-on.cfg --model anthropic/claude-sonnet-5-5 2>/tmp/p3-live/stderr.log"
tmux send-keys -t p3live -l "$(cat /tmp/p3-live/prompt8.txt)"; tmux send-keys -t p3live Enter
# later: tmux send-keys -t p3live -l "/hub"; tmux send-keys -t p3live Enter
```

`prompt8.txt` is one line: "Use the task tool to start exactly one subagent. Give it this job, verbatim: \"In the current directory, do these 8 steps one after another with the bash tool, one bash call per step: for n in 1..8, run \`sleep 20; echo step-$n >> progress.txt\`. After step 8, read progress.txt and reply with the single line DONE and nothing else.\" Do nothing else yourself while it runs. When it finishes, reply with one sentence."

Numbers were read from the session journals under `~/.local/share/omp/projects/<hash>/sessions/<id>.oms` (`turn.receipt@1`, `patch@1` with `jobs.estimate`, `tool.result@1`) and from the poller's copies. Journal event ids are ULIDs; clock times above come from the poller's first-seen log and from ULID offsets against it, so they are good to about a second.
