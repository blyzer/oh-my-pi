#!/usr/bin/env python3
"""Verify one commit on BuildBuddy and record the result.

Usage: scripts/attest-local.py [--local] [COMMIT]   (default HEAD)
--local runs each recipe with plain `just` on this machine instead of `just remote`.
Its records carry "runner": "local" and "invocation": null; a pass needs only exit 0.

The checkout must be at COMMIT with no tracked changes, because
`just remote` ships the checkout's uncommitted diff to the runner.
Each recipe runs as its own `just remote <recipe>` invocation with
OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial. After every run ends,
one JSON record per run is appended to docs/attestations/omp2.jsonl:

  {"commit", "recipe", "invocation", "summary", "exit", "utc", "attestation"}

`summary` holds the nextest `Summary [` lines verbatim (a list; empty for
recipes that run no tests). A run that never reached BuildBuddy (no
invocation URL) is retried once; both attempts are recorded.

Exit status is 0 only when every required recipe has a record for COMMIT
in this attestation with exit 0 and an invocation URL.

Environment:
  ATTEST_PLAIN_CRATES  space-separated crates for `remote-plain-test`
                       (default empty: no CI job runs per-crate remote tests)
  ATTEST_JOBS          concurrent BuildBuddy runs (default 4)
"""

from __future__ import annotations

import datetime as dt
import json
import os
import re
import subprocess
import sys
import tempfile
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

LINT_SET = [
    "ci-runtime-spec",  # required check "Runtime symbol and dependency contracts"
    "fmt-check-rust",
    "clippy",
    "lint-locked-maps",
    "ci-lintx-ratchet",  # CI runs lintx-test then lintx-ratchet
    "lint-editing-discipline",
    "check-e2e-wiring",
    "adr-seals",
]
KEYCHAIN_SERVICE = "buildbuddy-omp2-trial"
LEDGER = Path("docs/attestations/omp2.jsonl")
INVOCATION = re.compile(r"https://app\.buildbuddy\.io/invocation/[0-9a-f-]{36}")
SUMMARY = re.compile(r"^\s*Summary \[.*$")
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def git(*args: str) -> str:
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True
    ).stdout.strip()


LOCAL = False


def required_recipes() -> list[list[str]]:
    crates = os.environ.get("ATTEST_PLAIN_CRATES", "").split()
    return [["remote-heavy"], *(["remote-plain-test", c] for c in crates), *([r] for r in LINT_SET)]


def run_once(recipe: list[str], logdir: Path) -> dict:
    name = " ".join(recipe)
    log = logdir / (re.sub(r"[^\w.-]+", "_", name) + f"-{uuid.uuid4().hex[:6]}.log")
    env = {**os.environ, "OMP_REMOTE_KEYCHAIN_SERVICE": KEYCHAIN_SERVICE}
    if LOCAL and recipe == ["remote-heavy"]:
        cmd = ["just", "remote-heavy-local"]
    else:
        cmd = ["just", *recipe] if LOCAL else ["just", "remote", *recipe]
    with log.open("w") as out:
        code = subprocess.run(cmd, stdout=out, stderr=subprocess.STDOUT, env=env).returncode
    lines = [ANSI.sub("", line) for line in log.read_text(errors="replace").splitlines()]
    urls = [m.group(0) for line in lines for m in INVOCATION.finditer(line)]
    summary = [line.strip() for line in lines if SUMMARY.match(line)]
    return {
        "recipe": name,
        "invocation": urls[-1] if urls else None,
        "summary": summary,
        "exit": code,
        "utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "log": str(log),
    }


def run(recipe: list[str], logdir: Path) -> list[dict]:
    first = run_once(recipe, logdir)
    if not LOCAL and first["exit"] != 0 and first["invocation"] is None:
        return [first, run_once(recipe, logdir)]
    return [first]


def main() -> int:
    global LOCAL
    LOCAL = "--local" in sys.argv[1:]
    os.chdir(git("rev-parse", "--show-toplevel"))
    args = [a for a in sys.argv[1:] if a != "--local"]
    commit = git("rev-parse", "--verify", (args[0] if args else "HEAD") + "^{commit}")
    head = git("rev-parse", "HEAD")
    if head != commit:
        print(f"attest-local: HEAD is {head[:10]}, not {commit[:10]}; check out the commit first", file=sys.stderr)
        return 2
    dirty = git("status", "--porcelain", "--untracked-files=no")
    if dirty:
        print("attest-local: tracked changes would be shipped to the runner as a patch:\n" + dirty, file=sys.stderr)
        return 2

    recipes = required_recipes()
    attestation = uuid.uuid4().hex[:12]
    logdir = Path(tempfile.mkdtemp(prefix=f"attest-{commit[:10]}-"))
    print(f"attest-local: {commit} attestation {attestation}, {len(recipes)} recipes, logs in {logdir}")
    jobs = max(1, int(os.environ.get("ATTEST_JOBS", "4")))
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        results = [r for rs in pool.map(lambda rc: run(rc, logdir), recipes) for r in rs]

    LEDGER.parent.mkdir(parents=True, exist_ok=True)
    with LEDGER.open("a") as ledger:
        for r in results:
            record = {"commit": commit, "recipe": r["recipe"], "invocation": r["invocation"],
                      "runner": "local" if LOCAL else "buildbuddy",
                      "summary": r["summary"], "exit": r["exit"], "utc": r["utc"],
                      "attestation": attestation}
            ledger.write(json.dumps(record, ensure_ascii=False) + "\n")

    passed = {r["recipe"] for r in results if r["exit"] == 0 and (LOCAL or r["invocation"])}
    failed = False
    for rc in recipes:
        name = " ".join(rc)
        attempts = [r for r in results if r["recipe"] == name]
        last = attempts[-1] if attempts else None
        ok = name in passed
        failed |= not ok
        tail = "; ".join(last["summary"]) if last and last["summary"] else ""
        print(f"{'PASS' if ok else 'FAIL'} {name}: exit={last['exit'] if last else 'missing'} "
              f"{last['invocation'] if last else ''} {tail}".rstrip())
        if last and not ok:
            print(f"     log: {last['log']}")
    print(f"attest-local: {'FAILED' if failed else 'passed'}; records appended to {LEDGER}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
