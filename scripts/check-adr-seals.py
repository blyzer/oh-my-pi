#!/usr/bin/env python3
"""Report whether each `Verified:` seal in docs/adr/STATUS.md is still current.

A seal ends one cell of a STATUS.md row and says what was checked, so a reader can
answer "is it built?" without opening code (AGENTS.md "Docs Ledgers"):

    Verified: <check>, <verdict>, `<commit>`, <YYYY-MM-DD>; paths: <paths>; re-check: <commands>

`<paths>` is comma-separated git globs the verdict depends on, or `ci:<job name>`
for a verdict that a CI job re-proves on every push. Each seal gets one status:

    CURRENT    no file under its paths changed between its commit and HEAD
    STALE      files under its paths changed: the verdict is unproven, read the code
    LIVE       its paths name a CI job: read that job's latest log line
    UNKNOWN    its commit is not in this clone (CI fetches a shallow history) or is
               not an ancestor of HEAD
    MALFORMED  the seal does not follow the grammar above

Only committed state is compared. Exit 1 on MALFORMED and 0 otherwise: a STALE seal is
information for the reader, not a reason to block an unrelated pull request.

    scripts/check-adr-seals.py                  # every sealed row, against HEAD
    scripts/check-adr-seals.py --head origin/omp2
"""
import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

STATUS = "docs/adr/STATUS.md"
ROW = re.compile(r"^\| \[(\d{4})\]")
SEAL = re.compile(
    r"Verified:\s*(?P<head>.+?);\s*paths:\s*(?P<paths>.+?);\s*re-check:\s*(?P<recheck>\S.*)\Z", re.S
)
HEAD_END = re.compile(r"`(?P<commit>[0-9a-f]{7,40})`,\s*(?P<date>\d{4}-\d{2}-\d{2})\Z")
GRAMMAR = (
    "Verified: <check>, <verdict>, `<commit>`, <YYYY-MM-DD>; paths: <paths>; re-check: <commands>"
)


@dataclass(frozen=True)
class Seal:
    commit: str
    date: str
    paths: tuple
    ci_job: str
    recheck: str


def parse(text):
    """Return (adr, Seal | None, error | None) for every table row carrying `Verified:`."""
    found = []
    for line in text.splitlines():
        row = ROW.match(line)
        if not row or "Verified:" not in line:
            continue
        adr = row.group(1)
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        holders = [cell for cell in cells if "Verified:" in cell]
        if len(holders) != 1:
            found.append((adr, None, "more than one cell carries `Verified:`"))
            continue
        cell = holders[0]
        seal = SEAL.search(cell[cell.index("Verified:") :])
        if not seal:
            found.append((adr, None, f"does not follow `{GRAMMAR}`"))
            continue
        end = HEAD_END.search(seal["head"].strip())
        if not end:
            found.append((adr, None, "the first part must end with `<commit>`, YYYY-MM-DD"))
            continue
        spec = seal["paths"].replace("`", "").strip()
        recheck = seal["recheck"].strip()
        if spec.startswith("ci:"):
            job = spec[3:].strip()
            if not job:
                found.append((adr, None, "`ci:` needs a job name"))
                continue
            found.append((adr, Seal(end["commit"], end["date"], (), job, recheck), None))
            continue
        globs = tuple(glob.strip() for glob in spec.split(","))
        if not all(globs):
            found.append((adr, None, "`paths:` has an empty entry"))
            continue
        found.append((adr, Seal(end["commit"], end["date"], globs, "", recheck), None))
    return found


def git(root, *args):
    return subprocess.run(["git", *args], cwd=root, capture_output=True, text=True)


def assess(root, head, seal):
    """Return (status, detail) for one well-formed seal."""
    if seal.ci_job:
        return "LIVE", f"re-proved by the CI job `{seal.ci_job}`; read its latest log line"
    short = seal.commit[:10]
    if git(root, "cat-file", "-e", f"{seal.commit}^{{commit}}").returncode != 0:
        return "UNKNOWN", f"commit {short} is not in this clone"
    ancestry = git(root, "merge-base", "--is-ancestor", seal.commit, head)
    if ancestry.returncode != 0:
        return "UNKNOWN", f"commit {short} is not an ancestor of {head}"
    diff = git(
        root, "diff", "--name-only", seal.commit, head, "--", *[f":(glob){glob}" for glob in seal.paths]
    )
    if diff.returncode != 0:
        return "UNKNOWN", f"git diff failed: {diff.stderr.strip()}"
    changed = diff.stdout.split()
    if changed:
        shown = ", ".join(changed[:3]) + (", ..." if len(changed) > 3 else "")
        return "STALE", f"{len(changed)} file(s) under its paths changed since {short}: {shown}"
    return "CURRENT", f"nothing under {', '.join(seal.paths)} changed since {short}"


def run(root, head):
    """Return (report lines, number of malformed seals) for the STATUS.md committed at `head`."""
    shown = git(root, "show", f"{head}:{STATUS}")
    if shown.returncode != 0:
        return [f"cannot read {STATUS} at {head}: {shown.stderr.strip()}"], 1
    lines, malformed, counts = [], 0, {}
    for adr, seal, error in parse(shown.stdout):
        if error:
            status, detail = "MALFORMED", error
            malformed += 1
        else:
            status, detail = assess(root, head, seal)
        counts[status] = counts.get(status, 0) + 1
        lines.append(f"{adr} {status:<9} {detail}")
    if not lines:
        return ["no sealed rows"], 0
    summary = ", ".join(f"{n} {status}" for status, n in sorted(counts.items()))
    return [*lines, f"{len(lines)} sealed row(s): {summary}"], malformed


def main(argv=None):
    parser = argparse.ArgumentParser(description="Report whether each STATUS.md seal is still current.")
    parser.add_argument("--head", default="HEAD", help="ref whose committed STATUS.md is checked")
    args = parser.parse_args(argv)
    root = Path(__file__).resolve().parent.parent
    lines, malformed = run(root, args.head)
    print("\n".join(lines))
    return 1 if malformed else 0


if __name__ == "__main__":
    sys.exit(main())
