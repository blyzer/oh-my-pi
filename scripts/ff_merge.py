#!/usr/bin/env python3
"""Land a pull request on omp2 by fast-forward, after checking its exact commit.

A merge commit, a squash and a rebase each make a commit that CI never ran. A
fast-forward pushes the pull request's own head, so its SHA and its tree are the
ones CI proved, and `push_verified` in ci.yml can skip the macOS jobs. GitHub has no
fast-forward button, so this is a direct push to omp2. The ruleset lets an
administrator do that, and it also skips the required checks on a push. This
script puts them back: it refuses unless every required check passed on that
commit and omp2 has not moved.

    scripts/ff_merge.py 779            # dry run: prints what blocks and what it noted
    scripts/ff_merge.py 779 --yes      # pushes the head to omp2 when nothing blocks
"""
import argparse
import json
import subprocess
import sys

BASE = "omp2"
PROOF_CHECK = "Rust workspace and acceptance proofs"
PASSING = {"success", "skipped", "neutral"}


def assess(*, state, draft, base, required, checks, omp2_is_ancestor, signatures, tree, proved_tree):
    """Return (blockers, notes) for one pull request head.

    `checks` maps a check name to its conclusion, or to its status while it has no
    conclusion yet. `signatures` maps each commit the push would add to the one-letter
    `git log %G?` status.
    """
    blockers, notes = [], []
    if state != "OPEN":
        blockers.append(f"the pull request is {state.lower()}, not open")
    if draft:
        blockers.append("the pull request is a draft")
    if base != BASE:
        blockers.append(f"its base is {base}, not {BASE}; land the layer below it first")
    for name in required:
        outcome = checks.get(name)
        if outcome is None:
            blockers.append(f"required check '{name}' has not run on this commit")
        elif outcome not in PASSING:
            blockers.append(f"required check '{name}' is {outcome}")
    if not omp2_is_ancestor:
        blockers.append(f"{BASE} moved since this branch was cut; rebase it and let CI run again")
    unsigned = [sha[:10] for sha, status in signatures.items() if status != "G"]
    if unsigned:
        notes.append(f"{len(unsigned)} of {len(signatures)} commits are not signed and would land unsigned: "
                     + ", ".join(unsigned))
    if proved_tree is None:
        notes.append(f"CI recorded no proved tree for '{PROOF_CHECK}'; the macOS jobs will run on omp2")
    elif proved_tree != tree:
        notes.append(f"CI proved tree {proved_tree[:10]}, this head is {tree[:10]}; the macOS jobs will run on omp2")
    return blockers, notes


def run(*args, check=True):
    done = subprocess.run(args, capture_output=True, text=True, check=False)
    if check and done.returncode != 0:
        sys.exit(f"{' '.join(args[:3])} failed: {done.stderr.strip() or done.stdout.strip()}")
    return done.stdout


def gh_json(*args):
    return json.loads(run("gh", *args))


def latest_checks(runs):
    """Reduce check runs to {name: outcome}, keeping the newest run of each name."""
    newest = {}
    for item in runs:
        if item["name"] not in newest or item["id"] > newest[item["name"]]["id"]:
            newest[item["name"]] = item
    return {name: item["conclusion"] or item["status"] for name, item in newest.items()}, newest


def collect(repo, number):
    view = gh_json("pr", "view", str(number), "-R", repo, "--json", "state,isDraft,baseRefName,headRefOid")
    head = view["headRefOid"]
    rules = gh_json("api", f"repos/{repo}/rules/branches/{BASE}")
    required = [check["context"] for rule in rules if rule["type"] == "required_status_checks"
                for check in rule["parameters"]["required_status_checks"]]
    raw = run("gh", "api", "--paginate", f"repos/{repo}/commits/{head}/check-runs", "--jq",
              ".check_runs[] | {id, name, status, conclusion}")
    outcomes, newest = latest_checks([json.loads(line) for line in raw.splitlines() if line.strip()])
    proved = None
    if PROOF_CHECK in newest:
        notes = gh_json("api", f"repos/{repo}/check-runs/{newest[PROOF_CHECK]['id']}/annotations")
        proved = next((n["message"] for n in notes if n.get("title") == "proved-tree"), None)
    run("git", "fetch", "-q", "origin", BASE, f"pull/{number}/head")
    ancestor = subprocess.run(["git", "merge-base", "--is-ancestor", f"origin/{BASE}", head]).returncode == 0
    log = run("git", "log", "--format=%H %G?", f"origin/{BASE}..{head}").split("\n")
    signatures = dict(line.split() for line in log if line.strip())
    tree = run("git", "rev-parse", f"{head}^{{tree}}").strip()
    return head, dict(state=view["state"], draft=view["isDraft"], base=view["baseRefName"], required=required,
                      checks=outcomes, omp2_is_ancestor=ancestor, signatures=signatures, tree=tree,
                      proved_tree=proved)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("number", type=int)
    parser.add_argument("--repo", default="blyzer/oh-my-pi")
    parser.add_argument("--yes", action="store_true", help="push when nothing blocks; otherwise a dry run")
    args = parser.parse_args(argv)
    head, facts = collect(args.repo, args.number)
    blockers, notes = assess(**facts)
    print(f"#{args.number} head {head[:10]} tree {facts['tree'][:10]}")
    for line in blockers:
        print(f"BLOCKED: {line}")
    for line in notes:
        print(f"note: {line}")
    if blockers:
        return 1
    if not args.yes:
        print(f"dry run: would push {head[:10]} to {BASE}; add --yes to do it")
        return 0
    run("git", "push", "origin", f"{head}:refs/heads/{BASE}")
    print(f"pushed {head[:10]} to {BASE}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
