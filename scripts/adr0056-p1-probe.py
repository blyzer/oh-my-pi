#!/usr/bin/env python3
"""ADR 0056 P1 harness: does a copy of a child's journal reuse the child's prompt cache?

Rebuilt from the P1 controls in docs/adr/0056-subagent-consult-tools.md after the
original temporary harness was lost. It lives in the repository so it is not lost again.

It needs an omp binary built from a tree that has BOTH
  * the notice-wire fix (#925, commit 59fbba200a), and
  * the omp_p1 wire-digest patch (spike commit 03eb3a54e1; this branch carries it).
Without the second the harness cannot compare prefixes and refuses to report a figure.

What one run does (print mode, JSON events, a private session dir, the real HOME for login):

  clean   source: the child runs one tool turn to completion and exits (no recovery record).
          1. copy the journal, run the probe on the copy      -> copy request
          2. resume the ORIGINAL journal with a second probe  -> the child's own next request
  midturn source: the child starts a slow tool call. When its tool_execution_start event
          arrives, the live journal and blobs are copied byte-for-byte (a torn tail is
          possible by design: this is the D6 live-copy path).
          1. run the probe on the copy while the child is still inside the tool
          2. let the child finish; its next assistant message is the child's own next request

The three P1 controls (ADR 0056, "P1 controls"):
  1. Prefix-hash equality. The omp_p1 log line carries cache_control-free digests of the
     system prompt, the tool declarations and every message of each request body. The last
     child request before the copy is compared with the copy's first request. A cache figure
     is reported only when the system and tools digests are equal; otherwise the run's result
     is "prefix mismatch", not a cost. The message digests are compared as well (reported, not
     a gate): the #925 defect was a message-level one.
  2. A clean source and a mid-turn source are both run, so the recovery effect is measured.
  3. Cache counts come from the provider's response (usage.cacheRead / cacheWrite / input in
     the message_end events), for the copy's first request and for the child's own next one.

Share = cacheRead / (input + cacheRead + cacheWrite): the cached fraction of the request's
input tokens, as in the ADR's table.

Every invocation (child, copy, next) gets the same flags and the same --append-system-prompt
nonce, so the system text is identical by construction and any difference is the copy's.
The nonce also makes each run's prefix cold: a cache read beyond the shared tools block can
only come from the child's own request.

Spend: real requests, roughly 0.1 USD per run on a Sonnet-class model. --max-cost-usd (default 1.50)
is a HARD cap: before each run the harness reserves max(--run-reserve-usd, 1.5 x the dearest run so
far) and refuses to start a run that could pass the cap; a model the catalog cannot price (tokens
but zero cost) stops the sweep; an omp call making more than --max-requests provider requests is
killed. Every request (model, usage, cost) goes to requests.jsonl and to the results file.

    scripts/adr0056-p1-probe.py --omp /path/to/omp --model anthropic/claude-sonnet-5-5 --runs 2
    scripts/adr0056-p1-probe.py --self-test        # offline, no binary, no spend
    scripts/adr0056-p1-probe.py --dry-run --omp omp # print the commands only

Raw logs go to docs/audits/adr0056-p1-runs/<UTC stamp>/ (override with --out): one folder per
run with the raw stdout events, stderr logs and result.json, plus requests.jsonl, summary.json
and summary.md. The results file (every request, every verdict, the log path) is written to
docs/audits/adr0056-p1-midturn-<UTC stamp>.md (override with --audit-file); commit that file.
Nothing is written to ~/.omp session storage: --session-dir is private to each invocation.
"""

import argparse
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from datetime import UTC, datetime
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
SYSTEM_RE = re.compile(r"\bsystem=(\S*)")
TOOLS_RE = re.compile(r"\btools=(\S*)")
MESSAGES_RE = re.compile(r"\bmessages=(\[[^\]]*\])")

COPY_PROBE = "Reply with exactly one word: COPY. Do not call any tool."
NEXT_PROBE = "Reply with exactly one word: NEXT. Do not call any tool."


# ----------------------------------------------------------------------------------------
# Pure analysis (covered by --self-test)
# ----------------------------------------------------------------------------------------


def parse_digests(text):
    """Every omp_p1 wire-digest line, in order: [{system, tools, messages: [..]}]."""
    found = []
    for raw in text.splitlines():
        line = ANSI_RE.sub("", raw)
        if "omp_p1" not in line and "p1 wire digests" not in line:
            continue
        system = SYSTEM_RE.search(line)
        tools = TOOLS_RE.search(line)
        messages = MESSAGES_RE.search(line)
        if not (system and tools and messages):
            continue
        try:
            parsed = json.loads(messages.group(1))
        except json.JSONDecodeError:
            continue
        found.append(
            {"system": system.group(1), "tools": tools.group(1), "messages": parsed}
        )
    return found


def assistant_usages(events):
    """One record per assistant message_end, in order."""
    usages = []
    for event in events:
        if event.get("type") != "message_end":
            continue
        message = event.get("message") or {}
        if message.get("role") != "assistant":
            continue
        usage = message.get("usage") or {}
        cost = (usage.get("cost") or {}).get("total") or 0.0
        usages.append(
            {
                "input": int(usage.get("input") or 0),
                "output": int(usage.get("output") or 0),
                "cache_read": int(usage.get("cacheRead") or 0),
                "cache_write": int(usage.get("cacheWrite") or 0),
                "cost_usd": float(cost),
                "stop_reason": message.get("stopReason"),
                "model": message.get("model"),
            }
        )
    return usages


def share(usage):
    """Cached fraction of the request's input tokens, or None for an empty request."""
    if usage is None:
        return None
    total = usage["input"] + usage["cache_read"] + usage["cache_write"]
    if total == 0:
        return None
    return usage["cache_read"] / total


def compare_prefix(child, copy):
    """Control 1. Gate is system + tools equality; message prefix is diagnostic."""
    if child is None or copy is None:
        return {
            "comparable": False,
            "hashes_equal": False,
            "reason": "missing digest line",
        }
    if not (child["system"] and child["tools"] and copy["system"] and copy["tools"]):
        return {
            "comparable": False,
            "hashes_equal": False,
            "reason": "empty system or tools digest",
        }
    child_msgs, copy_msgs = child["messages"], copy["messages"]
    common = 0
    for a, b in zip(child_msgs, copy_msgs):
        if a != b:
            break
        common += 1
    return {
        "comparable": True,
        "system_equal": child["system"] == copy["system"],
        "tools_equal": child["tools"] == copy["tools"],
        "hashes_equal": child["system"] == copy["system"]
        and child["tools"] == copy["tools"],
        "child_messages": len(child_msgs),
        "copy_messages": len(copy_msgs),
        "message_prefix_equal": common == len(child_msgs),
        "first_message_divergence": None if common == len(child_msgs) else common,
    }


def evaluate_run(
    source, child_usages, child_digest, copy_usages, copy_digests, next_usage
):
    """Combine the three controls into one result. Figures only when hashes are equal."""
    copy_first = copy_usages[0] if copy_usages else None
    copy_digest = copy_digests[0] if copy_digests else None
    prefix = compare_prefix(child_digest, copy_digest)
    result = {
        "source": source,
        "prefix": prefix,
        "copy_requests": len(copy_usages),
        "raw": {
            "copy": copy_first,
            "child_next": next_usage,
            "child_requests": child_usages,
        },
    }
    if copy_first is None:
        result["verdict"] = "no copy response"
    elif not prefix["comparable"]:
        result["verdict"] = "no digests"
    elif not prefix["hashes_equal"]:
        result["verdict"] = "prefix mismatch"
    else:
        result["verdict"] = "measured"
        result["copy_share"] = share(copy_first)
        result["child_next_share"] = share(next_usage)
        result["copy_cache_read"] = copy_first["cache_read"]
        result["copy_cache_write"] = copy_first["cache_write"]
    # Raw counts stay in result.json for every verdict; the summary only quotes "measured".
    return result


def summarise(results):
    by_source = {}
    for item in results:
        by_source.setdefault(item["source"], []).append(item)
    summary = {}
    for source, items in by_source.items():
        measured = [i for i in items if i["verdict"] == "measured"]
        entry = {
            "runs": len(items),
            "measured": len(measured),
            "prefix_mismatch": sum(
                1 for i in items if i["verdict"] == "prefix mismatch"
            ),
            "other": sum(
                1 for i in items if i["verdict"] not in ("measured", "prefix mismatch")
            ),
        }
        copy_shares = [
            i["copy_share"] for i in measured if i.get("copy_share") is not None
        ]
        next_shares = [
            i["child_next_share"]
            for i in measured
            if i.get("child_next_share") is not None
        ]
        entry["copy_share_median"] = (
            statistics.median(copy_shares) if copy_shares else None
        )
        entry["child_next_share_median"] = (
            statistics.median(next_shares) if next_shares else None
        )
        entry["copy_share_all"] = copy_shares
        entry["child_next_share_all"] = next_shares
        summary[source] = entry
    return summary


def fmt_share(value):
    return "n/a" if value is None else f"{value:.3f}"


def summary_markdown(results, summary):
    lines = [
        "| Run | Verdict | Cache hit at the copy point | Cache hit on the child's next turn | Copy read / wrote |",
        "|---|---|---|---|---|",
    ]
    for index, item in enumerate(results, 1):
        if item["verdict"] == "measured":
            lines.append(
                f"| {item['source']} #{index} | measured | {fmt_share(item['copy_share'])} | "
                f"{fmt_share(item['child_next_share'])} | "
                f"{item['copy_cache_read']:,} / {item['copy_cache_write']:,} |"
            )
        else:
            lines.append(
                f"| {item['source']} #{index} | {item['verdict']} | - | - | - |"
            )
    lines.append("")
    for source, entry in summary.items():
        lines.append(
            f"- {source}: {entry['measured']}/{entry['runs']} measured, "
            f"{entry['prefix_mismatch']} prefix mismatch, {entry['other']} other; "
            f"median copy {fmt_share(entry['copy_share_median'])}, "
            f"median child next {fmt_share(entry['child_next_share_median'])}"
        )
    return "\n".join(lines) + "\n"


# ----------------------------------------------------------------------------------------
# Process plumbing
# ----------------------------------------------------------------------------------------


class Invocation:
    """One omp process: stdout JSON events are tailed, stderr goes to a file."""

    def __init__(self, argv, env, cwd, stdout_path, stderr_path, max_requests=None):
        self.argv = argv
        self.max_requests = max_requests
        self._requests = 0
        self.killed_for_requests = False
        self.stdout_path = str(stdout_path)
        self.stderr_path = str(stderr_path)
        self.events = []
        self.started_at = time.time()
        self._stdout_file = open(stdout_path, "w", encoding="utf-8")  # noqa: SIM115 - closed in finish(); the child writes while it lives
        self._stderr_path = stderr_path
        self._stderr_file = open(stderr_path, "w", encoding="utf-8")  # noqa: SIM115 - closed in finish(); the child writes while it lives
        self._waiters = []
        self._lock = threading.Lock()
        self.process = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=self._stderr_file,
            text=True,
            bufsize=1,
            start_new_session=True,
        )
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()

    def _read(self):
        for line in self.process.stdout:
            self._stdout_file.write(line)
            self._stdout_file.flush()
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(event, dict):
                continue
            with self._lock:
                self.events.append(event)
                waiters = list(self._waiters)
            for kind, flag in waiters:
                if event.get("type") == kind:
                    flag.set()
            if (
                event.get("type") == "message_end"
                and (event.get("message") or {}).get("role") == "assistant"
            ):
                self._requests += 1
                if self.max_requests and self._requests > self.max_requests:
                    # A runaway tool loop is spend the cap did not plan for.
                    self.killed_for_requests = True
                    self.kill()

    def wait_for_event(self, kind, timeout):
        flag = threading.Event()
        with self._lock:
            self._waiters.append((kind, flag))
            if any(e.get("type") == kind for e in self.events):
                flag.set()
        return flag.wait(timeout)

    def snapshot_events(self):
        with self._lock:
            return list(self.events)

    def stderr_text(self):
        if not self._stderr_file.closed:
            self._stderr_file.flush()
        return Path(self._stderr_path).read_text(encoding="utf-8", errors="replace")

    def finish(self, timeout):
        """Wait for exit; kill the process group on timeout. Returns the exit code."""
        try:
            code = self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.kill()
            code = None
        self._reader.join(timeout=5)
        self._stdout_file.close()
        self._stderr_file.close()
        return code

    def kill(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def find_journal(session_dir):
    candidates = [p for p in Path(session_dir).rglob("*.oms") if p.is_file()]
    if not candidates:
        return None
    return max(candidates, key=lambda p: p.stat().st_mtime)


def copy_journal(source_dir, journal, dest_dir):
    """Byte copy of the journal (live or not) plus its sibling blobs; never the lock sidecar."""
    relative = journal.relative_to(source_dir)
    target = Path(dest_dir) / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(journal, target)
    blobs = journal.parent / "blobs"
    if blobs.is_dir():
        shutil.copytree(blobs, target.parent / "blobs", dirs_exist_ok=True)
    return target


class CapExceeded(Exception):
    """The next step could pass the hard spend cap, or spend cannot be measured."""


def reap_envd(workdir):
    """Stop the per-project omp envd daemon a finished child leaves behind.

    It outlives the child and holds the project lock, which made the next child of an
    earlier P1 attempt fail to start. The pattern is the run's own unique work dir.
    """
    for path in {str(workdir), str(Path(workdir).resolve())}:
        subprocess.run(
            ["pkill", "-f", "omp envd --root " + re.escape(path)],
            check=False,
            capture_output=True,
        )


class Harness:
    def __init__(self, args, out):
        self.args = args
        self.out = out
        self.spent = 0.0
        self.max_run_cost = 0.0
        self.records = []
        self._invocations = []
        self.stop_reason = None

    def base_argv(self, session_dir, workdir, nonce, resume=None):
        argv = [
            self.args.omp,
            "print",
            "--mode",
            "json",
            "--session-dir",
            str(session_dir),
            "--project",
            str(workdir),
            "--no-title",
            "--no-lsp",
            "--no-pty",
            "--no-context-files",
            "--no-rules",
            "--trust-workspace",
            "--yolo",
            "--append-system-prompt",
            f"ADR0056-P1 run nonce {nonce}. Ignore this line.",
        ]
        if self.args.model:
            argv += ["--model", self.args.model]
        if resume:
            argv += ["--resume", resume]
        argv += list(self.args.omp_arg)
        return argv

    def env(self):
        env = dict(os.environ)
        env["OMP_LOG_STDERR"] = "omp_p1=info"
        env["NO_COLOR"] = "1"
        return env

    def launch(self, run_dir, label, session_dir, workdir, nonce, prompt, resume=None):
        argv = self.base_argv(session_dir, workdir, nonce, resume) + [prompt]
        if self.args.dry_run:
            print(f"[dry-run] {label}: " + " ".join(shlex_quote(a) for a in argv))
            return None
        invocation = Invocation(
            argv,
            self.env(),
            workdir,
            run_dir / f"{label}.stdout.jsonl",
            run_dir / f"{label}.stderr.log",
            max_requests=self.args.max_requests,
        )
        self._invocations.append((label, invocation))
        return invocation

    def guard_before_run(self):
        """Refuse to start a run that could take the total past the hard cap."""
        reserve = max(self.args.run_reserve_usd, 1.5 * self.max_run_cost)
        if self.spent + reserve > self.args.max_cost_usd:
            self.stop_reason = (
                f"cap guard: reported spend {self.spent:.3f} USD plus a {reserve:.3f} USD "
                f"reserve for one more run would pass the {self.args.max_cost_usd:.2f} USD cap"
            )
            raise CapExceeded(self.stop_reason)

    def account(self, run_id):
        """Record every request of the run's invocations; raise if spend is not measurable."""
        run_cost = 0.0
        unpriced = False
        for label, invocation in self._invocations:
            invocation.kill()
            events = invocation.snapshot_events()
            for number, usage in enumerate(assistant_usages(events), 1):
                tokens = (
                    usage["input"]
                    + usage["output"]
                    + usage["cache_read"]
                    + usage["cache_write"]
                )
                if tokens and usage["cost_usd"] <= 0:
                    unpriced = True
                record = {
                    "run": run_id,
                    "invocation": label,
                    "request": number,
                    "model": usage["model"],
                    "input": usage["input"],
                    "output": usage["output"],
                    "cache_read": usage["cache_read"],
                    "cache_write": usage["cache_write"],
                    "cost_usd": usage["cost_usd"],
                    "stop_reason": usage["stop_reason"],
                    "stdout_log": invocation.stdout_path,
                    "stderr_log": invocation.stderr_path,
                }
                self.records.append(record)
                run_cost += usage["cost_usd"]
                with (self.out / "requests.jsonl").open(
                    "a", encoding="utf-8"
                ) as handle:
                    handle.write(json.dumps(record) + "\n")
        self._invocations = []
        self.spent += run_cost
        self.max_run_cost = max(self.max_run_cost, run_cost)
        if unpriced:
            self.stop_reason = (
                "a request reported tokens but zero cost: the model is not priced in the "
                "catalog, so the cap cannot be enforced"
            )
            raise CapExceeded(self.stop_reason)
        if self.spent > self.args.max_cost_usd:
            self.stop_reason = f"reported spend {self.spent:.3f} USD passed the {self.args.max_cost_usd:.2f} USD cap"
            raise CapExceeded(self.stop_reason)

    def run_one(self, source, index):
        if not self.args.dry_run:
            self.guard_before_run()
        self._invocations = []
        try:
            return self._run_one(source, index)
        finally:
            if not self.args.dry_run:
                self.account(f"{source}-{index}")

    def _run_one(self, source, index):
        run_dir = self.out / f"{source}-{index}"
        child_dir = run_dir / "child-sessions"
        copy_dir = run_dir / "copy-sessions"
        workdir = run_dir / "work"
        if not self.args.dry_run:
            for directory in (child_dir, copy_dir, workdir):
                directory.mkdir(parents=True, exist_ok=True)
        nonce = uuid.uuid4().hex[:12]
        if source == "clean":
            prompt = (
                f"Run the shell command: echo p1-{nonce}  using your shell tool, "
                "then reply with the single word DONE."
            )
        else:
            prompt = (
                f"Run the shell command: sleep {self.args.sleep_secs}; echo p1-{nonce}  "
                "using your shell tool, then reply with the single word DONE."
            )
        child = self.launch(run_dir, "child", child_dir, workdir, nonce, prompt)
        if child is None:
            self.launch(
                run_dir, "copy", copy_dir, workdir, nonce, COPY_PROBE, resume="<ULID>"
            )
            self.launch(
                run_dir, "next", child_dir, workdir, nonce, NEXT_PROBE, resume="<ULID>"
            )
            return None
        meta = {
            "nonce": nonce,
            "source": source,
            "started": datetime.now(UTC).isoformat(),
        }
        try:
            if source == "midturn":
                if not child.wait_for_event(
                    "tool_execution_start", self.args.child_timeout
                ):
                    child.kill()
                    raise RuntimeError(
                        "the child never started a tool call (no tool_execution_start)"
                    )
                time.sleep(self.args.settle_secs)
                journal = find_journal(child_dir)
                if journal is None:
                    child.kill()
                    raise RuntimeError(
                        "no .oms journal in the child's session dir at tool start"
                    )
                copied_at = time.time()
                child_events_at_copy = child.snapshot_events()
                requests_at_copy = len(assistant_usages(child_events_at_copy))
                child_digests_at_copy = parse_digests(child.stderr_text())
                if not child_digests_at_copy:
                    child.kill()
                    raise RuntimeError(
                        "no omp_p1 digest line in the child's stderr: binary lacks the spike "
                        "patch, or stderr is muted. No spend beyond the child's first request."
                    )
                meta["journal_bytes_at_copy"] = journal.stat().st_size
                copy_journal(child_dir, journal, copy_dir)
                meta["copy_taken_after_s"] = round(copied_at - child.started_at, 2)
                child_last_digest = child_digests_at_copy[-1]
                resume_id = journal.stem
                copy = self.launch(
                    run_dir,
                    "copy",
                    copy_dir,
                    workdir,
                    nonce,
                    COPY_PROBE,
                    resume=resume_id,
                )
                meta["copy_exit"] = copy.finish(self.args.probe_timeout)
                copy_usages = assistant_usages(copy.snapshot_events())
                copy_digests = parse_digests(copy.stderr_text())
                meta["child_exit"] = child.finish(self.args.child_timeout)
                reap_envd(workdir)
                child_usages = assistant_usages(child.snapshot_events())
                next_usage = (
                    child_usages[requests_at_copy]
                    if len(child_usages) > requests_at_copy
                    else None
                )
                meta["child_requests_at_copy"] = requests_at_copy
                meta["journal_bytes_final"] = journal.stat().st_size
            else:
                meta["child_exit"] = child.finish(self.args.child_timeout)
                reap_envd(workdir)
                if meta["child_exit"] != 0:
                    raise RuntimeError(
                        f"clean child exited {meta['child_exit']}; not a clean source"
                    )
                child_usages = assistant_usages(child.snapshot_events())
                digests = parse_digests(child.stderr_text())
                if not digests:
                    raise RuntimeError(
                        "no omp_p1 digest line in the child's stderr: binary lacks the spike "
                        "patch, or stderr is muted"
                    )
                child_last_digest = digests[-1]
                journal = find_journal(child_dir)
                if journal is None:
                    raise RuntimeError("no .oms journal after the clean child exited")
                meta["journal_bytes_at_copy"] = journal.stat().st_size
                copy_journal(child_dir, journal, copy_dir)
                resume_id = journal.stem
                copy = self.launch(
                    run_dir,
                    "copy",
                    copy_dir,
                    workdir,
                    nonce,
                    COPY_PROBE,
                    resume=resume_id,
                )
                meta["copy_exit"] = copy.finish(self.args.probe_timeout)
                reap_envd(workdir)
                copy_usages = assistant_usages(copy.snapshot_events())
                copy_digests = parse_digests(copy.stderr_text())
                nxt = self.launch(
                    run_dir,
                    "next",
                    child_dir,
                    workdir,
                    nonce,
                    NEXT_PROBE,
                    resume=resume_id,
                )
                meta["next_exit"] = nxt.finish(self.args.probe_timeout)
                reap_envd(workdir)
                next_usages = assistant_usages(nxt.snapshot_events())
                next_usage = next_usages[0] if next_usages else None
        except RuntimeError as error:
            child.kill()
            reap_envd(workdir)
            for label, invocation in self._invocations:
                meta[f"{label}_stderr_tail"] = invocation.stderr_text()[-1500:]
                meta[f"{label}_killed_for_requests"] = invocation.killed_for_requests
            result = {
                "source": source,
                "verdict": f"harness error: {error}",
                "meta": meta,
            }
            (run_dir / "result.json").write_text(json.dumps(result, indent=2))
            return result
        result = evaluate_run(
            source,
            child_usages,
            child_last_digest,
            copy_usages,
            copy_digests,
            next_usage,
        )
        result["meta"] = meta
        (run_dir / "result.json").write_text(json.dumps(result, indent=2))
        return result


def shlex_quote(text):
    import shlex

    return shlex.quote(text)


# ----------------------------------------------------------------------------------------
# Self-test: fixtures stand in for omp output. No binary, no spend.
# ----------------------------------------------------------------------------------------


def usage_event(inp, read, write, cost=0.01):
    return {
        "type": "message_end",
        "message": {
            "role": "assistant",
            "model": "m",
            "stopReason": "stop",
            "usage": {
                "input": inp,
                "output": 5,
                "cacheRead": read,
                "cacheWrite": write,
                "cost": {"total": cost},
            },
        },
    }


def digest_line(system, tools, messages):
    return (
        "\x1b[2m2026-12-08T00:00:00Z\x1b[0m  INFO omp_p1: p1 wire digests "
        f"system={system} tools={tools} messages={json.dumps(messages, separators=(',', ':'))}"
    )


def self_test():
    child_digest = parse_digests(digest_line("aa", "bb", ["m1", "m2", "m3"]))[0]
    assert child_digest == {
        "system": "aa",
        "tools": "bb",
        "messages": ["m1", "m2", "m3"],
    }
    noisy = (
        "INFO other: nothing\n" + digest_line("aa", "bb", ["m1"]) + "\nWARN foo bar\n"
    )
    assert len(parse_digests(noisy)) == 1
    assert parse_digests("omp_p1 system=zz") == []

    usages = assistant_usages(
        [{"type": "turn_end"}, usage_event(57, 11416, 0), usage_event(10, 0, 5)]
    )
    assert len(usages) == 2
    assert round(share(usages[0]), 3) == 0.995, share(usages[0])
    assert share({"input": 0, "cache_read": 0, "cache_write": 0}) is None
    assert share(None) is None

    # Equal hashes, copy extends the child's messages: measured.
    copy_digests = parse_digests(
        digest_line("aa", "bb", ["m1", "m2", "m3", "m4", "m5"])
    )
    good = evaluate_run(
        "midturn",
        usages,
        child_digest,
        assistant_usages([usage_event(57, 11416, 0)]),
        copy_digests,
        usages[0],
    )
    assert good["verdict"] == "measured" and good["prefix"]["message_prefix_equal"], (
        good
    )
    assert round(good["copy_share"], 3) == 0.995 and good["copy_cache_read"] == 11416

    # Message divergence is reported but does not gate (the #925 defect class).
    diverged = parse_digests(digest_line("aa", "bb", ["m1", "XX", "m3", "m4"]))
    item = evaluate_run(
        "clean",
        usages,
        child_digest,
        assistant_usages([usage_event(3000, 8000, 0)]),
        diverged,
        usages[0],
    )
    assert (
        item["verdict"] == "measured"
        and item["prefix"]["first_message_divergence"] == 1
    )

    # A different system or tools digest is a prefix mismatch: no figure at all.
    for bad in (
        digest_line("zz", "bb", ["m1", "m2", "m3"]),
        digest_line("aa", "zz", ["m1", "m2", "m3"]),
    ):
        item = evaluate_run(
            "midturn",
            usages,
            child_digest,
            assistant_usages([usage_event(1, 9000, 0)]),
            parse_digests(bad),
            usages[0],
        )
        assert item["verdict"] == "prefix mismatch" and "copy_share" not in item, item
        assert (
            item["raw"]["copy"]["cache_read"] == 9000
        )  # kept in result.json, never quoted

    assert (
        evaluate_run("clean", usages, child_digest, [], [], None)["verdict"]
        == "no copy response"
    )
    assert (
        evaluate_run(
            "clean", usages, None, assistant_usages([usage_event(1, 1, 0)]), [], None
        )["verdict"]
        == "no digests"
    )
    empty = parse_digests(digest_line("", "", []))
    assert (
        empty == []
        or evaluate_run(
            "clean",
            usages,
            empty[0],
            assistant_usages([usage_event(1, 1, 0)]),
            empty,
            None,
        )["verdict"]
        == "no digests"
    )

    results = [good, item]
    summary = summarise(results)
    assert (
        summary["midturn"]["measured"] == 1
        and summary["midturn"]["prefix_mismatch"] == 1
    )
    assert summary["midturn"]["copy_share_median"] == good["copy_share"]
    text = summary_markdown(results, summary)
    assert "prefix mismatch" in text and "0.995" in text

    # Journal copy: copies the journal and blobs, never the lock sidecar.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        src, dst = tmp / "src", tmp / "dst"
        (src / "proj" / "blobs").mkdir(parents=True)
        journal = src / "proj" / "01ABC.oms"
        journal.write_bytes(b"journal")
        (src / "proj" / "01ABC.oms.lock").write_bytes(b"")
        (src / "proj" / "blobs" / "b1").write_bytes(b"blob")
        assert find_journal(src) == journal
        target = copy_journal(src, journal, dst)
        assert target.read_bytes() == b"journal"
        assert (dst / "proj" / "blobs" / "b1").read_bytes() == b"blob"
        assert not (dst / "proj" / "01ABC.oms.lock").exists()

    # Process plumbing against a stand-in program that speaks the same stdout/stderr shape.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        fake = tmp / "fake.py"
        fake.write_text(
            "import json,sys,time\n"
            f"sys.stderr.write({digest_line('aa', 'bb', ['m1'])!r}+'\\n'); sys.stderr.flush()\n"
            f"print(json.dumps({usage_event(1, 2, 3)!r}), flush=True)\n"
            "print(json.dumps({'type':'tool_execution_start'}), flush=True)\n"
            "time.sleep(0.2)\n"
        )
        inv = Invocation(
            [sys.executable, str(fake)],
            dict(os.environ),
            str(tmp),
            tmp / "o",
            tmp / "e",
        )
        assert inv.wait_for_event("tool_execution_start", 10)
        assert len(parse_digests(inv.stderr_text())) == 1
        assert inv.finish(10) == 0
        got = assistant_usages(inv.snapshot_events())
        assert len(got) == 1 and got[0]["cache_write"] == 3
    end_to_end()
    print("self-test: ok")


FAKE_OMP = r"""
import glob, json, os, sys, time
argv = sys.argv[1:]
def opt(name):
    return argv[argv.index(name) + 1] if name in argv else None
session_dir = opt("--session-dir")
resume = opt("--resume")
prompt = argv[-1]
cost = float(os.environ.get("FAKE_COST", "0.01"))
def digest(system, tools, messages):
    sys.stderr.write("INFO omp_p1: p1 wire digests system=%s tools=%s messages=%s\n"
                     % (system, tools, json.dumps(messages, separators=(",", ":"))))
    sys.stderr.flush()
def usage(i, r, w):
    print(json.dumps({"type": "message_end", "message": {"role": "assistant", "model": "fake-model",
        "stopReason": "stop", "usage": {"input": i, "output": 5, "cacheRead": r, "cacheWrite": w,
        "cost": {"total": cost}}}}), flush=True)
if resume is None:
    d = os.path.join(session_dir, "proj")
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, "01FAKEULID.oms")
    open(path, "w").write(json.dumps(["m1"]))
    digest("S", "T", ["m1"])
    usage(100, 0, 5000)
    if os.environ.get("FAKE_RUNAWAY"):
        for _ in range(10):
            usage(1, 1, 1)
            time.sleep(0.3)
    print(json.dumps({"type": "tool_execution_start"}), flush=True)
    if "sleep" in prompt:
        time.sleep(1.5)
    msgs = ["m1", "a1", "t1"]
    open(path, "w").write(json.dumps(msgs))
    digest("S", "T", msgs)
    usage(50, 5000, 100)
else:
    found = glob.glob(os.path.join(session_dir, "**", "*.oms"), recursive=True)
    msgs = json.load(open(found[0])) if found else ["?"]
    tools = "T2" if os.environ.get("FAKE_MISMATCH") and "COPY" in prompt else "T"
    digest("S", tools, msgs + ["a2", "p"])
    usage(20, 5100, 0)
"""


def end_to_end():
    """Drive the real Harness against a fake omp: both sources, the gates and the cap."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        fake = tmp / "omp"
        fake.write_text("#!" + sys.executable + "\n" + FAKE_OMP)
        fake.chmod(0o755)

        def make(**over):
            base = {
                "omp": str(fake),
                "model": None,
                "omp_arg": [],
                "dry_run": False,
                "sleep_secs": 1,
                "settle_secs": 0.2,
                "child_timeout": 30.0,
                "probe_timeout": 30.0,
                "max_cost_usd": 1.5,
                "run_reserve_usd": 0.25,
                "max_requests": 4,
            }
            base.update(over)
            return argparse.Namespace(**base)

        def sweep(name, args, sources, env=None):
            saved = {k: os.environ.get(k) for k in (env or {})}
            os.environ.update(env or {})
            out = tmp / name
            out.mkdir()
            harness = Harness(args, out)
            stop = None
            try:
                for number, source in enumerate(sources, 1):
                    harness.run_one(source, number)
            except CapExceeded as error:
                stop = str(error)
            finally:
                for key, value in saved.items():
                    if value is None:
                        os.environ.pop(key, None)
                    else:
                        os.environ[key] = value
            results = [
                json.loads(path.read_text())
                for path in sorted(out.glob("*/result.json"))
            ]
            return harness, results, stop, out

        # Normal: a mid-turn and a clean run both measured, every request recorded.
        harness, results, stop, out = sweep("normal", make(), ("midturn", "clean"))
        assert stop is None and [r["verdict"] for r in results] == [
            "measured",
            "measured",
        ], results
        mid = next(r for r in results if r["source"] == "midturn")
        assert (
            mid["prefix"]["message_prefix_equal"]
            and mid["prefix"]["child_messages"] == 1
        ), mid["prefix"]
        assert round(mid["copy_share"], 4) == round(5100 / 5120, 4), mid["copy_share"]
        assert round(mid["child_next_share"], 4) == round(5000 / 5150, 4), mid[
            "child_next_share"
        ]
        assert len(harness.records) == 7 and abs(harness.spent - 0.07) < 1e-9, (
            len(harness.records),
            harness.spent,
        )
        assert len((out / "requests.jsonl").read_text().splitlines()) == 7
        args = make()
        text = audit_markdown(
            args, out, harness, results, summarise(results), "completed"
        )
        assert (
            "| midturn-1 | copy | 1 | fake-model |" in text
            and "Run log directory" in text
        )

        # A different tools digest on the copy: prefix mismatch, no figure.
        _, results, stop, _ = sweep(
            "mismatch", make(), ("midturn", "clean"), {"FAKE_MISMATCH": "1"}
        )
        assert [r["verdict"] for r in results] == ["prefix mismatch"] * 2 and all(
            "copy_share" not in r for r in results
        )

        # The hard cap: the guard refuses a run whose reserve would pass it, before any request.
        harness, results, stop, out = sweep(
            "cap-pre", make(max_cost_usd=0.2), ("midturn",)
        )
        assert (
            stop
            and "cap guard" in stop
            and not results
            and not (out / "requests.jsonl").exists()
        ), stop

        # Mid-sweep: two runs fit, the third is refused on the observed run cost, not the default.
        harness, results, stop, _ = sweep(
            "cap-mid",
            make(max_cost_usd=0.09, run_reserve_usd=0.01),
            ("midturn", "clean", "midturn"),
        )
        assert (
            stop and "cap guard" in stop and len(results) == 2 and harness.spent <= 0.09
        ), (stop, harness.spent)

        # A model with no price cannot be capped: stop right after the run that shows it.
        _, results, stop, _ = sweep(
            "unpriced", make(), ("midturn", "clean"), {"FAKE_COST": "0"}
        )
        assert stop and "zero cost" in stop and len(results) == 1, stop

        # A runaway tool loop is killed at --max-requests instead of running to the timeout.
        harness, results, stop, _ = sweep(
            "runaway", make(), ("clean",), {"FAKE_RUNAWAY": "1"}
        )
        child_requests = [r for r in harness.records if r["invocation"] == "child"]
        assert (
            results[0]["verdict"].startswith("harness error")
            and len(child_requests) <= 6
        ), (
            results[0]["verdict"],
            len(child_requests),
        )


def git_text(*cmd):
    done = subprocess.run(
        ["git", *cmd], cwd=REPO, capture_output=True, text=True, check=False
    )
    return done.stdout.strip() if done.returncode == 0 else "unknown"


def audit_markdown(args, out, harness, results, summary, status):
    """The results file kept under docs/audits/: every request, every verdict, the log path."""
    try:
        rel_out = out.relative_to(REPO)
    except ValueError:
        rel_out = out
    version = subprocess.run(
        [args.omp, "--version"], capture_output=True, text=True, check=False
    ).stdout.strip()
    lines = [
        "# ADR 0056 P1: mid-turn copy cache measurement",
        "",
        f"- Status: {status}",
        f"- Date (UTC): {datetime.now(UTC).strftime('%Y-%m-%d %H:%M')}",
        f"- Branch: `{git_text('rev-parse', '--abbrev-ref', 'HEAD')}` at `{git_text('rev-parse', '--short=10', 'HEAD')}`",
        f"- Binary: `{args.omp}` ({version or 'version unknown'})",
        f"- Model: `{args.model or 'omp default'}`",
        f"- Reported spend: {harness.spent:.4f} USD of a {args.max_cost_usd:.2f} USD hard cap",
        f"- Run log directory: `{rel_out}` (raw stdout events, stderr logs, `requests.jsonl`, `result.json` per run)",
        "",
        "## Every request",
        "",
        "| Run | Invocation | # | Model | Input | Output | Cache read | Cache write | Cost (USD) | Stop |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for r in harness.records:
        lines.append(
            f"| {r['run']} | {r['invocation']} | {r['request']} | {r['model']} | {r['input']:,} | "
            f"{r['output']:,} | {r['cache_read']:,} | {r['cache_write']:,} | {r['cost_usd']:.4f} | {r['stop_reason']} |"
        )
    if not harness.records:
        lines.append("| (no request was made) | | | | | | | | 0.0000 | |")
    lines += ["", "## Verdicts", ""]
    measured = [r for r in results if "prefix" in r]
    lines.append(
        summary_markdown(measured, summary)
        if measured
        else "No run reached a verdict.\n"
    )
    for item in results:
        if "prefix" not in item:
            lines.append(f"- {item['source']}: {item['verdict']}")
    lines += [
        "",
        "Share = cache read / (input + cache read + cache write). A cache figure is quoted only",
        "when the system and tools digests of the child's last request and the copy's first request",
        "are equal (ADR 0056 P1 control 1); otherwise the verdict is `prefix mismatch`.",
        "",
    ]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument(
        "--omp", help="omp binary built with the #925 fix and the omp_p1 digest patch"
    )
    parser.add_argument(
        "--model",
        help="model selector passed to omp, for example anthropic/claude-sonnet-5-5",
    )
    parser.add_argument(
        "--runs", type=int, default=2, help="replicates per source (default 2)"
    )
    parser.add_argument(
        "--sources",
        default="midturn,clean",
        help="comma list of midturn, clean (run in this order)",
    )
    parser.add_argument(
        "--out", help="output directory (default docs/audits/adr0056-p1-runs/<stamp>)"
    )
    parser.add_argument(
        "--audit-file",
        help="results file (default docs/audits/adr0056-p1-midturn-<stamp>.md)",
    )
    parser.add_argument(
        "--sleep-secs",
        type=int,
        default=40,
        help="how long the mid-turn tool call sleeps",
    )
    parser.add_argument(
        "--settle-secs",
        type=float,
        default=1.0,
        help="pause after tool_execution_start before copying",
    )
    parser.add_argument("--child-timeout", type=float, default=240.0)
    parser.add_argument("--probe-timeout", type=float, default=180.0)
    parser.add_argument(
        "--max-cost-usd",
        type=float,
        default=1.5,
        help="HARD cap on reported spend; a run that could pass it is not started",
    )
    parser.add_argument(
        "--run-reserve-usd",
        type=float,
        default=0.25,
        help="spend assumed for the next run until real runs show better (default 0.25)",
    )
    parser.add_argument(
        "--max-requests",
        type=int,
        default=4,
        help="kill any omp call that makes more provider requests than this (runaway tool loop)",
    )
    parser.add_argument(
        "--omp-arg",
        action="append",
        default=[],
        help="extra argument passed to every omp call (repeatable)",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="print the commands, run nothing"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="offline check of the analysis, no binary",
    )
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return
    if not args.omp:
        parser.error("--omp is required")
    sources = [s for s in args.sources.split(",") if s]
    if any(s not in ("clean", "midturn") for s in sources):
        parser.error("--sources takes clean and/or midturn")
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    out = (
        Path(args.out)
        if args.out
        else REPO / "docs" / "audits" / "adr0056-p1-runs" / stamp
    )
    audit_path = (
        Path(args.audit_file)
        if args.audit_file
        else REPO / "docs" / "audits" / f"adr0056-p1-midturn-{stamp}.md"
    )
    if not args.dry_run:
        out.mkdir(parents=True, exist_ok=True)
    harness = Harness(args, out)
    status = "completed"
    try:
        for index in range(1, args.runs + 1):
            for source in sources:
                print(f"run {source} #{index} ...", flush=True)
                result = harness.run_one(source, index)
                if result is not None:
                    print(f"  {result['verdict']}", flush=True)
    except CapExceeded as stop:
        status = f"STOPPED by the spend cap: {stop}"
        print(status, flush=True)
    if args.dry_run:
        return
    results = [
        json.loads(path.read_text()) for path in sorted(out.glob("*/result.json"))
    ]
    measured = [r for r in results if "prefix" in r]
    summary = summarise(measured)
    (out / "summary.json").write_text(
        json.dumps({"status": status, "summary": summary, "results": results}, indent=2)
    )
    (out / "summary.md").write_text(summary_markdown(measured, summary))
    audit_path.parent.mkdir(parents=True, exist_ok=True)
    audit_path.write_text(audit_markdown(args, out, harness, results, summary, status))
    print(summary_markdown(measured, summary))
    print(f"reported cost: {harness.spent:.3f} USD; results file {audit_path}")
    sys.exit(3 if status.startswith("STOPPED") else 0)


if __name__ == "__main__":
    main()
