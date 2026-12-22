#!/usr/bin/env python3
"""Verify one commit on BuildBuddy and record the result.

Usage: scripts/attest-local.py [--local] [--remote-recipes NAME[,NAME]] [COMMIT]   (default HEAD)
--local runs each recipe with plain `just` on this machine instead of `just remote`.
Its records carry "runner": "local" and "invocation": null; a pass needs only exit 0.
--remote-recipes (with --local) sends the named recipes to BuildBuddy through
`just remote` and keeps the rest local. Each record names its own runner; a pass needs
exit 0 on every recipe and an invocation URL on the ones that ran remotely.
On Darwin the required set also includes `macos-lint` and `macos-rust`, the same
scripts the macOS CI jobs run. Those two recipes always stay on this machine:
BuildBuddy is Linux-only, and P12/Seatbelt cannot be attested remotely. They run
one after another after the other recipes, so a timing-sensitive proof is not
sharing the machine with the workspace test run.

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
    "ci-format-steps",  # the python steps of the `Rust format` job
]
MACOS_RECIPES = ("macos-lint", "macos-rust")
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
REMOTE_RECIPES: set[str] = set()


def macos_host() -> bool:
    """True on the Darwin host that can run Seatbelt and the macOS CI objectives."""
    return sys.platform == "darwin"


def is_local(recipe: list[str]) -> bool:
    """True when this recipe runs on this machine in the current mode."""
    if recipe[0] in MACOS_RECIPES:
        return True
    return LOCAL and recipe[0] not in REMOTE_RECIPES


def required_recipes() -> list[list[str]]:
    crates = os.environ.get("ATTEST_PLAIN_CRATES", "").split()
    recipes = [["remote-heavy"], *(["remote-plain-test", c] for c in crates), *([r] for r in LINT_SET)]
    if macos_host():
        recipes.extend([[name] for name in MACOS_RECIPES])
    return recipes


def run_once(recipe: list[str], logdir: Path) -> dict:
    name = " ".join(recipe)
    log = logdir / (re.sub(r"[^\w.-]+", "_", name) + f"-{uuid.uuid4().hex[:6]}.log")
    env = {**os.environ, "OMP_REMOTE_KEYCHAIN_SERVICE": KEYCHAIN_SERVICE}
    if is_local(recipe) and recipe == ["remote-heavy"]:
        cmd = ["just", "remote-heavy-local"]
    else:
        cmd = ["just", *recipe] if is_local(recipe) else ["just", "remote", *recipe]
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
    if not is_local(recipe) and first["exit"] != 0 and first["invocation"] is None:
        return [first, run_once(recipe, logdir)]
    return [first]


def main() -> int:
    global LOCAL, REMOTE_RECIPES
    argv = sys.argv[1:]
    LOCAL = "--local" in argv
    args: list[str] = []
    skip = False
    for i, a in enumerate(argv):
        if skip:
            skip = False
        elif a == "--local":
            continue
        elif a == "--remote-recipes":
            if i + 1 >= len(argv):
                print("attest-local: --remote-recipes needs a value", file=sys.stderr)
                return 2
            REMOTE_RECIPES = {n for n in argv[i + 1].split(",") if n}
            skip = True
        else:
            args.append(a)
    os.chdir(git("rev-parse", "--show-toplevel"))
    known = {rc[0] for rc in required_recipes()}
    unknown = REMOTE_RECIPES - known
    if unknown:
        print(f"attest-local: --remote-recipes names no required recipe: {', '.join(sorted(unknown))}", file=sys.stderr)
        return 2
    remote_macos = REMOTE_RECIPES & set(MACOS_RECIPES)
    if remote_macos:
        print(
            "attest-local: macOS recipes stay on this machine: " + ", ".join(sorted(remote_macos)),
            file=sys.stderr,
        )
        return 2
    if REMOTE_RECIPES and not LOCAL:
        print("attest-local: --remote-recipes only applies with --local", file=sys.stderr)
        return 2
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
    parallel = [rc for rc in recipes if rc[0] not in MACOS_RECIPES]
    serial = [rc for rc in recipes if rc[0] in MACOS_RECIPES]
    jobs = max(1, int(os.environ.get("ATTEST_JOBS", "4")))
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        results = [r for rs in pool.map(lambda rc: run(rc, logdir), parallel) for r in rs]
    for rc in serial:
        results.extend(run(rc, logdir))

    LEDGER.parent.mkdir(parents=True, exist_ok=True)
    with LEDGER.open("a") as ledger:
        for r in results:
            record = {"commit": commit, "recipe": r["recipe"], "invocation": r["invocation"],
                      "runner": "local" if is_local(r["recipe"].split()) else "buildbuddy",
                      "summary": r["summary"], "exit": r["exit"], "utc": r["utc"],
                      "attestation": attestation}
            ledger.write(json.dumps(record, ensure_ascii=False) + "\n")

    passed = {r["recipe"] for r in results if r["exit"] == 0 and (is_local(r["recipe"].split()) or r["invocation"])}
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
