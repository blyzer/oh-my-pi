#!/usr/bin/env python3
"""Check that a change to a decision record carries its status ledger.

docs/adr/STATUS.md is the one-table view of how far each ADR is built. A pull
request that edits a record without touching that table leaves the ledger stale
and nothing else notices; the table had drifted by hundreds of counted sites
before this check existed.

Two rules, run only when a docs/adr/NNNN-*.md file changed:

1. docs/adr/STATUS.md must change in the same pull request. A typo-level edit
   opts out with a line `ADR-status: unchanged <reason>` at the start of a line
   in any commit message of the pull request or in the pull request body. The
   reason is required.
2. Every docs/adr/NNNN-*.md at the head has a `| [NNNN]` row in STATUS.md.

The judgement that a row is *correct* stays with review and the omp-adr skill;
this only refuses to let the ledger go unread.

    scripts/check-adr-bookkeeping.py --base origin/omp2 --merge-base
    scripts/check-adr-bookkeeping.py --base "$BASE" --messages-head "$HEAD_SHA"   # CI

Only committed state is compared; an uncommitted edit is not seen.
"""
import argparse
import os
import re
import subprocess
import sys

ADR = re.compile(r"docs/adr/(\d{4})-[^/]+\.md\Z")
STATUS = "docs/adr/STATUS.md"
OPT_OUT = re.compile(r"^ADR-status:[ \t]+unchanged[ \t]+\S.*$", re.M)


def assess(changed, adr_files, status_text, notes):
    """Return the blockers for one change.

    `changed` is the set of paths the pull request touches, `adr_files` every
    decision record at the head, `status_text` the head's STATUS.md and
    `notes` the commit messages and pull request body joined.
    """
    touched = sorted(path for path in changed if ADR.fullmatch(path))
    if not touched:
        return []
    blockers = []
    if STATUS not in changed and not OPT_OUT.search(notes):
        names = ", ".join(path.rsplit("/", 1)[-1] for path in touched)
        blockers.append(
            f"{names} changed but {STATUS} did not. Update the ADR's row (and its `## Status in omp`), "
            "or add a line `ADR-status: unchanged <reason>` to a commit message or the pull request body."
        )
    for path in sorted(adr_files):
        number = ADR.fullmatch(path).group(1)
        if not re.search(rf"^\| \[{number}\]", status_text, re.M):
            blockers.append(f"{path} has no `| [{number}]` row in {STATUS}.")
    return blockers


def git(*args):
    done = subprocess.run(["git", *args], capture_output=True, text=True, check=False)
    if done.returncode != 0:
        sys.exit(f"git {' '.join(args[:2])} failed: {done.stderr.strip() or done.stdout.strip()}")
    return done.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--base", required=True, help="ref the change is measured from")
    parser.add_argument("--head", default="HEAD", help="ref whose tree is checked (CI: the merge commit)")
    parser.add_argument("--messages-head", help="tip whose commit messages are searched for the opt-out (default: --head)")
    parser.add_argument("--merge-base", action="store_true", help="measure from the merge base of --base and --head")
    parser.add_argument("--body-env", default="PR_BODY", help="environment variable holding the pull request body")
    args = parser.parse_args()
    base = git("merge-base", args.base, args.head).strip() if args.merge_base else args.base
    changed = {path for path in git("diff", "--name-only", "--no-renames", "-z", base, args.head).split("\0") if path}
    adr_files = [path for path in git("ls-tree", "-r", "--name-only", args.head, "docs/adr").split("\n") if ADR.fullmatch(path)]
    status_text = git("show", f"{args.head}:{STATUS}")
    messages = git("log", "--format=%B", f"{args.base}..{args.messages_head or args.head}")
    blockers = assess(changed, adr_files, status_text, messages + "\n" + os.environ.get(args.body_env, ""))
    for blocker in blockers:
        print(f"error: {blocker}", file=sys.stderr)
    return 1 if blockers else 0


if __name__ == "__main__":
    sys.exit(main())
