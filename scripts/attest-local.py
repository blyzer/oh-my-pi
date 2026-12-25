#!/usr/bin/env python3
"""Verify one commit on BuildBuddy and record the result.

Usage: scripts/attest-local.py [--local] [--remote-recipes NAME[,NAME]] [--no-reuse] [COMMIT]   (default HEAD)
       scripts/attest-local.py --check-push COMMIT
Any other argument that starts with `-`, and a second COMMIT, exit 2 before anything runs.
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

  {"commit", "recipe", "invocation", "runner", "summary", "exit", "utc", "attestation"}

`summary` holds the nextest `Summary [` lines verbatim (a list; empty for
recipes that run no tests). A run that never reached BuildBuddy (no
invocation URL) is retried once; both attempts are recorded. A record of a
recipe that ran on this machine also carries `host`: machine name, OS version
and `rustc -V`.

Every `just` run is started with `--no-dotenv` and JUST_NO_DOTENV=true, so the
local `.just.local.env` opt-in (top of the justfile) never changes what a recipe
of an attestation sees, in a nested `just` call either. When this script is itself
started by `just` (`just attest-local`), that file is already in its environment,
so every key the file names is removed from the environment of each recipe and one
line lists the removed keys. The variables this script sets are then applied as usual.

Reuse. A recipe that would run on this machine is not run again when an earlier
record S of it in the ledger still proves COMMIT. All of these must hold:
  - the recipe is in REUSE_RECIPES (the others always run);
  - S has runner "local", exit 0 and no `reused_from` (a reused record is never a source);
  - every record of S's attestation has exit 0, and that attestation has a record
    for every recipe this run requires;
  - no record of S's attestation has a `scope` key other than "full" (a subset run never
    proves a commit);
  - S.commit is a full 40-character commit id and an ancestor of COMMIT (or COMMIT itself);
  - every path that differs between S.commit and COMMIT is under docs/, is not a
    `*.md` file at any depth and is not under docs/py/. Markdown blocks reuse because
    crates/tools/build.rs embeds every docs `*.md` into omp-tools; docs/py/ blocks it
    because macos-rust's python-examples step checks that directory;
  - S.host equals this host (a record without `host` is never reused).
The newest such S wins; there is no age limit. The run then appends

  {"commit", "recipe", "invocation": null, "runner": "reused", "exit": 0,
   "reused_from": {"attestation", "commit", "utc"}, "summary", "utc", "attestation", "host"}

and prints `REUSED <recipe> from <attestation> at <commit>` instead of PASS.
--no-reuse runs every recipe.

Local speed-ups (--local only, never for a recipe sent to BuildBuddy): each
local recipe runs with CARGO_PROFILE_DEV_INCREMENTAL=true and
CARGO_PROFILE_TEST_INCREMENTAL=true. `macos-lint` always uses the clippy target
directory of the `clippy` recipe. When `remote-heavy` ran on this machine in this
attestation and passed, `macos-rust` gets OMP_ATTEST_WORKSPACE_DONE=1 and skips
the workspace tests and doctests that run already covered. Its record then carries
"workspace_skipped_for": {"recipe": "remote-heavy", "attestation": <this run>} and its
console line says so. Every other run gets OMP_ATTEST_WORKSPACE_DONE=0.

Exit status is 0 only when every required recipe has a record for COMMIT
in this attestation with exit 0 and an invocation URL (a local or reused
record needs no URL).

Selection. Every recipe runs with AFFECTED_SCOPE=full, AFFECTED_ARGS= and AFFECTED_DOC_ARGS=
(the variables scripts/ci-macos-objective.sh reads), whatever the caller exported: an
attestation always proves the whole workspace.

--check-push COMMIT answers one question and writes nothing: does the ledger in COMMIT's own
tree (`git show COMMIT:docs/attestations/omp2.jsonl`) prove COMMIT? It needs no clean tree and
no particular HEAD. It exits 0 only when one attestation id in that ledger meets all of this:
  - every record of the id names the same full 40-character commit C;
  - C is COMMIT or an ancestor of it, and the only path that differs between C and COMMIT
    is docs/attestations/omp2.jsonl;
  - no record of the id has a `scope` key other than "full";
  - `remote-heavy`, every LINT_SET recipe, `macos-lint` and `macos-rust` each have a record
    that passes by the rule above (exit 0, plus an invocation URL unless the runner is
    `local` or `reused`), and so does every other recipe the id has a record for. The last
    record of a recipe in the ledger decides: a failed attempt followed by a passing one
    passes, a pass followed by a failed retry fails (main() applies the same rule). The macOS
    recipes are required on every host, so an attestation made off Darwin never passes;
  - every `local` record of the id, and every non-reused record with a `host` key, names the
    same `host`;
  - every `reused` record of the id names a source that is in that ledger: a passing `local`
    record of the same recipe with that attestation, commit and UTC time, which is not itself
    reused, carries the host of the id's fresh records (or, when it has none, the reused
    record's own host), and whose attestation has no record with a `scope` key other than "full".
Anything else exits 1 and prints why. The omp2 check of .githooks/pre-push runs it.
Every git command of this script runs with --no-replace-objects, GIT_NO_REPLACE_OBJECTS=1 and
GIT_GRAFT_FILE=/dev/null, so replacement objects (`git replace`) and grafts (info/grafts) cannot
change the objects or history it reads; nothing else about the repository is guarded. The ledger is
self-reported: --check-push proves that a matching record exists, not that it was produced
honestly.

Environment:
  ATTEST_PLAIN_CRATES  space-separated crates for `remote-plain-test`
                       (default empty: no CI job runs per-crate remote tests)
  ATTEST_JOBS          concurrent BuildBuddy runs (default 4)
"""

from __future__ import annotations

import datetime as dt
import json
import os
import platform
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
LEDGER_PATH = "docs/attestations/omp2.jsonl"  # as git names it, from the top of the repository
LEDGER = Path(LEDGER_PATH)
INVOCATION = re.compile(r"https://app\.buildbuddy\.io/invocation/[0-9a-f-]{36}")
SUMMARY = re.compile(r"^\s*Summary \[.*$")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
COMMIT_ID = re.compile(r"[0-9a-f]{40}")
# A local env file must not change what an attested recipe sees; JUST_NO_DOTENV in
# recipe_env carries the same switch into a `just` that a recipe starts itself.
JUST = ("just", "--no-dotenv")
ENV_FILE = ".just.local.env"  # the justfile's `set dotenv-filename`
ENV_FILE_KEY = re.compile(r"(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=")

# Recipes whose earlier local pass may stand in for a new run when only paths that
# `no_effect` accepts changed. A recipe that is not listed always runs.
REUSE_RECIPES = frozenset(
    ("remote-heavy", "macos-rust", "macos-lint", "clippy", "fmt-check-rust", "ci-runtime-spec")
)
REUSE_SUMMARY_PATHS = 5
REUSE_SUMMARY_CHARS = 400
INCREMENTAL_ENV = ("CARGO_PROFILE_DEV_INCREMENTAL", "CARGO_PROFILE_TEST_INCREMENTAL")
WORKSPACE_DONE_ENV = "OMP_ATTEST_WORKSPACE_DONE"
# The selection variables scripts/ci-macos-objective.sh reads. An attestation proves the whole
# workspace, so every recipe gets these values whatever the caller exported.
FULL_SCOPE_ENV = {"AFFECTED_SCOPE": "full", "AFFECTED_ARGS": "", "AFFECTED_DOC_ARGS": ""}
# Set by recipe_env for every recipe, so an inherited value never reaches one.
ALWAYS_SET_ENV = frozenset(
    (WORKSPACE_DONE_ENV, "JUST_NO_DOTENV", "OMP_REMOTE_KEYCHAIN_SERVICE", *FULL_SCOPE_ENV)
)
# What a push to omp2 needs a passing record for, on every host (--check-push).
PUSH_REQUIRED = ("remote-heavy", *LINT_SET, *MACOS_RECIPES)
PUSH_REASONS = 3  # attestations --check-push explains when none proves the commit


def git_run(*args: str, check: bool = False, text: bool = True) -> subprocess.CompletedProcess:
    """Run git so that it reads objects as stored: replacement objects (`git replace`) and grafts are ignored.

    The flag and the variables are both set, so a git that a git command starts ignores them too.
    """
    return subprocess.run(
        ["git", "--no-replace-objects", *args], check=check, capture_output=True, text=text,
        env={**os.environ, "GIT_NO_REPLACE_OBJECTS": "1", "GIT_GRAFT_FILE": os.devnull},
    )


def git(*args: str) -> str:
    return git_run(*args, check=True).stdout.strip()


LOCAL = False
REMOTE_RECIPES: set[str] = set()
NO_REUSE = False
DROPPED_ENV: frozenset[str] = frozenset()  # keys of the local env file, kept out of every recipe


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


def clippy_target_dir() -> str:
    """The directory the justfile's `clippy` and `remote-heavy-local` recipes pass to clippy."""
    return os.path.join(os.environ.get("HOME") or str(Path.home()), ".cache", "omp-target-clippy")


def local_env_file() -> Path | None:
    """The env file `just` loads for this checkout: the first in the working directory or a parent."""
    for folder in (Path.cwd(), *Path.cwd().parents):
        candidate = folder / ENV_FILE
        if candidate.is_file():
            return candidate
    return None


def env_file_keys(path: Path) -> set[str]:
    """Names assigned by the KEY=VALUE lines of an env file."""
    found = (ENV_FILE_KEY.match(line.strip()) for line in path.read_text(errors="replace").splitlines())
    return {m.group(1) for m in found if m}


def recipe_env(recipe: list[str], workspace_done: bool = False) -> dict[str, str]:
    """Environment of one recipe run. `workspace_done` is honoured for macos-rust only."""
    env = {k: v for k, v in os.environ.items() if k not in DROPPED_ENV}
    env.update({"OMP_REMOTE_KEYCHAIN_SERVICE": KEYCHAIN_SERVICE, "JUST_NO_DOTENV": "true"})
    env.update(FULL_SCOPE_ENV)  # always set, never inherited: an attestation is never a subset run
    # Always set, never inherited: only this script may claim the workspace suite already ran.
    env[WORKSPACE_DONE_ENV] = "1" if recipe[0] == "macos-rust" and workspace_done else "0"
    if LOCAL and is_local(recipe):
        for key in INCREMENTAL_ENV:
            env[key] = "true"
    if recipe[0] == "macos-lint":
        env["CARGO_TARGET_DIR"] = clippy_target_dir()
    return env


def host_info() -> dict:
    """Where a local recipe ran: machine name, OS version and compiler."""

    def out(cmd: list[str]) -> str | None:
        try:
            return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout.strip() or None
        except (OSError, subprocess.CalledProcessError):
            return None

    if sys.platform == "darwin":
        version = out(["sw_vers", "-productVersion"])
        system = f"macOS {version}" if version else None
    else:
        system = platform.platform() or None
    return {"machine": platform.node() or None, "os": system, "rustc": out(["rustc", "-V"])}


def is_ancestor(older: str, newer: str) -> bool:
    """True when commit `older` is `newer` or one of its ancestors. An unknown commit is not."""
    return git_run("merge-base", "--is-ancestor", "--end-of-options", older, newer).returncode == 0


def changed_paths(older: str, newer: str) -> list[str] | None:
    """Paths that differ between two commits; a rename lists both names. None when git fails."""
    done = git_run("diff", "--name-only", "--no-renames", "-z", "--end-of-options", older, newer, "--")
    if done.returncode != 0:
        return None
    return [p for p in done.stdout.split("\0") if p]


def no_effect(path: str) -> bool:
    """True when a change to `path` cannot change the result of a recipe in REUSE_RECIPES.

    Only a file under docs/ qualifies, and then neither markdown at any depth
    (crates/tools/build.rs embeds every docs `*.md` into omp-tools, so the workspace
    builds and tests see it) nor anything under docs/py/ (macos-rust's
    scripts/check-python-examples.py step checks it).
    """
    if not path.startswith("docs/"):
        return False
    lowered = path.lower()
    return not lowered.endswith(".md") and not lowered.startswith("docs/py/")


def parse_ledger(text: str) -> list[dict]:
    """The JSON objects on the lines of a ledger; any other line is skipped."""
    records = []
    for line in text.splitlines():
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if isinstance(record, dict):
            records.append(record)
    return records


def load_ledger() -> list[dict]:
    return parse_ledger(LEDGER.read_text(errors="replace")) if LEDGER.exists() else []


def subset_scope(record: dict) -> bool:
    """True when a record says it ran less than everything: a `scope` key that is not "full"."""
    return "scope" in record and record["scope"] != "full"


def record_passed(record: dict) -> bool:
    """The pass rule of one record, for main() and --check-push alike.

    Exit 0, and an invocation URL unless the recipe ran on a machine (runner `local`) or
    stands on an earlier local pass (runner `reused`). A record without `runner` is from
    before the field existed, when every run went to BuildBuddy, so it needs the URL.
    """
    code = record.get("exit")
    if type(code) is not int or code != 0:
        return False
    if record.get("runner") in ("local", "reused"):
        return True
    url = record.get("invocation")
    return isinstance(url, str) and INVOCATION.fullmatch(url) is not None


def find_reuse(name: str, commit: str, ledger: list[dict], host: dict, required: set[str]) -> tuple[dict, list[str]] | None:
    """The newest earlier record that still proves recipe `name` for `commit`, with the paths changed since."""
    if name not in REUSE_RECIPES or not all(host.get(k) for k in ("machine", "os", "rustc")):
        return None
    by_attestation: dict[str, list[dict]] = {}
    for record in ledger:
        by_attestation.setdefault(str(record.get("attestation")), []).append(record)
    candidates = [
        (str(s.get("utc")), i, s)
        for i, s in enumerate(ledger)
        if s.get("recipe") == name
        and s.get("runner") == "local"
        and s.get("exit") == 0
        and "reused_from" not in s
        and s.get("host") == host
        and isinstance(s.get("commit"), str)
        and COMMIT_ID.fullmatch(s["commit"])  # the value goes to git; anything else is not a commit id
        and isinstance(s.get("attestation"), str)
        and isinstance(s.get("utc"), str)
    ]
    for _, _, source in sorted(candidates, key=lambda c: c[:2], reverse=True):
        peers = by_attestation[source["attestation"]]
        if any(p.get("exit") != 0 or p.get("commit") != source["commit"] or subset_scope(p) for p in peers):
            continue
        if not required <= {p.get("recipe") for p in peers}:
            continue
        if not is_ancestor(source["commit"], commit):
            continue
        paths = changed_paths(source["commit"], commit)
        if paths is None or not all(no_effect(p) for p in paths):
            continue
        return source, paths
    return None


def last_attempts(records: list[dict]) -> dict[str, dict]:
    """The last record of each recipe, in ledger (run) order: a later attempt decides over an earlier one."""
    last: dict[str, dict] = {}
    for record in records:
        last[record["recipe"]] = record
    return last


def reuse_source_gap(record: dict, records: list[dict], ledger: list[dict]) -> str | None:
    """Why a `reused` record of the attestation `records` does not stand on a fresh, full-scope local
    pass in `ledger` from the same host; None when it does.

    The source must carry the host of the attestation's fresh records, or the reused record's own host
    when the attestation has no fresh record that names one. A source without a `host` never qualifies.
    """
    keys = ("attestation", "commit", "utc")
    hosts = fresh_hosts(records) or {json.dumps(record.get("host"), sort_keys=True)}
    source = record.get("reused_from")
    missing = f"the reused record of {record['recipe']} names a source record that is not in the ledger"
    if not isinstance(source, dict) or not all(isinstance(source.get(k), str) for k in keys):
        return missing
    if not any(
        s.get("recipe") == record["recipe"]
        and s.get("runner") == "local"
        and "reused_from" not in s
        and record_passed(s)
        and all(s.get(k) == source[k] for k in keys)
        for s in ledger
    ):
        return missing
    if not any(
        s.get("recipe") == record["recipe"]
        and s.get("runner") == "local"
        and "reused_from" not in s
        and record_passed(s)
        and all(s.get(k) == source[k] for k in keys)
        and isinstance(s.get("host"), dict)
        and json.dumps(s["host"], sort_keys=True) in hosts
        for s in ledger
    ):
        return f"the reused record of {record['recipe']} names a source record from another host"
    if any(subset_scope(s) for s in ledger if s.get("attestation") == source["attestation"]):
        return (f"the reused record of {record['recipe']} names a source record whose attestation has a "
                '`scope` other than "full"')
    return None


def fresh_hosts(records: list[dict]) -> set[str]:
    """The distinct hosts of the records that ran on a machine in this attestation (not reused).

    A `local` record without `host` counts as the host null; a BuildBuddy record without one ran nowhere here.
    """
    return {
        json.dumps(r.get("host"), sort_keys=True)
        for r in records
        if r.get("runner") != "reused" and "reused_from" not in r and (r.get("runner") == "local" or "host" in r)
    }


def records_gap(records: list[dict], ledger: list[dict]) -> str | None:
    """Why the records of one attestation id are not a full passing attestation of one commit.

    None when they are. Nothing here asks git: the commit they name is checked by commit_gap.
    """
    for record in records:
        named = record.get("commit")
        if not isinstance(named, str) or not COMMIT_ID.fullmatch(named):
            return f"a record names the commit {repr(named)[:60]}, which is not a full 40-character commit id"
        if not isinstance(record.get("recipe"), str):
            return "a record has no recipe name"
    if len({r["commit"] for r in records}) > 1:
        return "its records name more than one commit"
    if any(subset_scope(r) for r in records):
        return 'a record has a `scope` other than "full"; a subset run never proves a commit'
    if len(fresh_hosts(records)) > 1:
        return "its fresh records name more than one host"
    recipes = {r["recipe"] for r in records}
    missing = [name for name in PUSH_REQUIRED if name not in recipes]
    if missing:
        return "it has no record of " + ", ".join(missing)
    failed = []
    for name, last in sorted(last_attempts(records).items()):
        if record_passed(last):
            continue
        code = last.get("exit")
        failed.append(f"{name} (exit 0 but no invocation URL)" if code == 0 else f"{name} (exit {code!r})")
    if failed:
        return "it has no passing record of " + ", ".join(failed)
    for record in records:
        if record.get("runner") == "reused" or "reused_from" in record:
            why = reuse_source_gap(record, records, ledger)
            if why:
                return why
    return None


def commit_gap(proved: str, commit: str) -> str | None:
    """Why an attestation of `proved` does not cover `commit`; None when they differ in the ledger alone."""
    kind = git_run("cat-file", "-t", proved)
    if kind.returncode != 0 or kind.stdout.strip() != "commit":
        return f"{proved} is not a commit in this repository"
    if not is_ancestor(proved, commit):
        return f"{proved[:10]} is neither {commit[:10]} nor an ancestor of it"
    paths = changed_paths(proved, commit)
    if paths is None:
        return f"git could not compare {proved[:10]} with {commit[:10]}"
    other = [p for p in paths if p != LEDGER_PATH]
    if other:
        shown = ", ".join(other[:REUSE_SUMMARY_PATHS])
        if len(other) > REUSE_SUMMARY_PATHS:
            shown += f" (+{len(other) - REUSE_SUMMARY_PATHS} more)"
        return f"{commit[:10]} differs from the attested {proved[:10]} outside {LEDGER_PATH}: {shown}"
    return None


def check_push(commit: str) -> tuple[bool, list[str]]:
    """Whether the ledger in `commit`'s own tree proves `commit` for a push to omp2, and why.

    `commit` is a full commit id. Reads through git only; writes nothing. The newest
    attestation id that qualifies wins; when none does, the lines say why for the newest few.
    """
    shown = git_run("show", f"{commit}:{LEDGER_PATH}", text=False)
    if shown.returncode != 0:
        return False, [f"{LEDGER_PATH} is not in the tree of {commit[:10]}"]
    ledger = parse_ledger(shown.stdout.decode(errors="replace"))
    by_attestation: dict[str, list[dict]] = {}
    newest: dict[str, int] = {}
    for index, record in enumerate(ledger):
        if isinstance(record.get("attestation"), str):
            by_attestation.setdefault(record["attestation"], []).append(record)
            newest[record["attestation"]] = index
    if not by_attestation:
        return False, [f"{LEDGER_PATH} in {commit[:10]} holds no attestation"]
    commit_gaps: dict[str, str | None] = {}
    reasons = []
    for attestation in sorted(by_attestation, key=newest.__getitem__, reverse=True):
        records = by_attestation[attestation]
        why = records_gap(records, ledger)
        if why is None:
            proved = records[0]["commit"]
            if proved not in commit_gaps:
                commit_gaps[proved] = commit_gap(proved, commit)
            why = commit_gaps[proved]
            if why is None:
                return True, [f"attestation {attestation} of {proved}"]
        reasons.append(f"attestation {attestation}: {why}")
    older = len(reasons) - PUSH_REASONS
    if older > 0:
        reasons[PUSH_REASONS:] = [f"and no older attestation proves it either ({older} checked)"]
    return False, reasons


def check_push_cli(rev: str) -> int:
    """`--check-push REV`: 0 when a push of REV to omp2 is attested, 1 with the reason when it is not."""
    done = git_run("rev-parse", "--verify", "--quiet", "--end-of-options", rev + "^{commit}")
    commit = done.stdout.strip()
    if done.returncode != 0 or not COMMIT_ID.fullmatch(commit):
        print(f"attest-local: --check-push: {rev!r} is not a commit in this repository", file=sys.stderr)
        return 1
    ok, why = check_push(commit)
    if ok:
        print(f"attest-local: --check-push: {commit} is attested: {why[0]}")
        return 0
    print(f"attest-local: --check-push: {commit} is not attested for a push to omp2:", file=sys.stderr)
    for line in why:
        print(f"  {line}", file=sys.stderr)
    return 1


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def reused_result(name: str, source: dict, paths: list[str]) -> dict:
    shown = ", ".join(paths[:REUSE_SUMMARY_PATHS]) or "none"
    if len(paths) > REUSE_SUMMARY_PATHS:
        shown += f" (+{len(paths) - REUSE_SUMMARY_PATHS} more)"
    line = f"reused from attestation {source['attestation']} at {source['commit']}; changed paths: {shown}"
    return {
        "recipe": name,
        "invocation": None,
        "summary": [line[:REUSE_SUMMARY_CHARS]],
        "exit": 0,
        "utc": utc_now(),
        "log": None,
        "reused_from": {"attestation": source["attestation"], "commit": source["commit"], "utc": source["utc"]},
    }


def run_once(recipe: list[str], logdir: Path, workspace_done: bool = False) -> dict:
    name = " ".join(recipe)
    log = logdir / (re.sub(r"[^\w.-]+", "_", name) + f"-{uuid.uuid4().hex[:6]}.log")
    env = recipe_env(recipe, workspace_done)
    if is_local(recipe) and recipe == ["remote-heavy"]:
        cmd = [*JUST, "remote-heavy-local"]
    else:
        cmd = [*JUST, *recipe] if is_local(recipe) else [*JUST, "remote", *recipe]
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
        "utc": utc_now(),
        "log": str(log),
        "workspace_skipped": env[WORKSPACE_DONE_ENV] == "1",
    }


def run(recipe: list[str], logdir: Path, workspace_done: bool = False) -> list[dict]:
    first = run_once(recipe, logdir, workspace_done)
    if not is_local(recipe) and first["exit"] != 0 and first["invocation"] is None:
        return [first, run_once(recipe, logdir, workspace_done)]
    return [first]


def workspace_ran_here(results: list[dict]) -> bool:
    """True when remote-heavy-local ran fresh on this machine in this attestation and passed."""
    heavy = [r for r in results if r["recipe"] == "remote-heavy"]
    return bool(
        LOCAL and is_local(["remote-heavy"]) and heavy
        and "reused_from" not in heavy[-1] and heavy[-1]["exit"] == 0
    )


def main() -> int:
    global LOCAL, REMOTE_RECIPES, NO_REUSE, DROPPED_ENV
    argv = sys.argv[1:]
    LOCAL = False
    NO_REUSE = False
    DROPPED_ENV = frozenset()
    args: list[str] = []
    check: str | None = None
    skip = False
    for i, a in enumerate(argv):
        if skip:
            skip = False
        elif a == "--local":
            LOCAL = True
        elif a == "--no-reuse":
            NO_REUSE = True
        elif a == "--remote-recipes":
            if i + 1 >= len(argv):
                print("attest-local: --remote-recipes needs a value", file=sys.stderr)
                return 2
            REMOTE_RECIPES = {n for n in argv[i + 1].split(",") if n}
            skip = True
        elif a == "--check-push":
            if i + 1 >= len(argv):
                print("attest-local: --check-push needs a commit", file=sys.stderr)
                return 2
            check = argv[i + 1]
            skip = True
        elif a.startswith("-"):
            print(f"attest-local: unknown argument {a}; the usage is at the top of scripts/attest-local.py",
                  file=sys.stderr)
            return 2
        else:
            args.append(a)
    if len(args) > 1:
        print("attest-local: one commit at most, got: " + " ".join(args), file=sys.stderr)
        return 2
    if check is not None:
        if len(argv) != 2:
            print("attest-local: --check-push takes one commit and no other argument", file=sys.stderr)
            return 2
        return check_push_cli(check)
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
    commit = git("rev-parse", "--verify", "--end-of-options", (args[0] if args else "HEAD") + "^{commit}")
    head = git("rev-parse", "HEAD")
    if head != commit:
        print(f"attest-local: HEAD is {head[:10]}, not {commit[:10]}; check out the commit first", file=sys.stderr)
        return 2
    dirty = git("status", "--porcelain", "--untracked-files=no")
    if dirty:
        print("attest-local: tracked changes would be shipped to the runner as a patch:\n" + dirty, file=sys.stderr)
        return 2

    env_file = local_env_file()
    if env_file:
        DROPPED_ENV = frozenset(k for k in env_file_keys(env_file) - ALWAYS_SET_ENV if k in os.environ)
    if DROPPED_ENV:
        print(f"attest-local: {env_file} is ignored; removed from every recipe's environment: "
              + ", ".join(sorted(DROPPED_ENV)))
    recipes = required_recipes()
    attestation = uuid.uuid4().hex[:12]
    logdir = Path(tempfile.mkdtemp(prefix=f"attest-{commit[:10]}-"))
    print(f"attest-local: {commit} attestation {attestation}, {len(recipes)} recipes, logs in {logdir}")
    host = host_info()
    # Only a recipe that would run on this machine can be reused: a source record is a local run.
    reuse: dict[str, dict] = {}
    if not NO_REUSE:
        ledger = load_ledger()
        required = {" ".join(rc) for rc in recipes}
        for rc in recipes:
            name = " ".join(rc)
            found = find_reuse(name, commit, ledger, host, required) if is_local(rc) else None
            if found:
                reuse[name] = reused_result(name, *found)

    def attempt(rc: list[str], workspace_done: bool = False) -> list[dict]:
        name = " ".join(rc)
        return [reuse[name]] if name in reuse else run(rc, logdir, workspace_done)

    parallel = [rc for rc in recipes if rc[0] not in MACOS_RECIPES]
    serial = [rc for rc in recipes if rc[0] in MACOS_RECIPES]
    jobs = max(1, int(os.environ.get("ATTEST_JOBS", "4")))
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        results = [r for rs in pool.map(attempt, parallel) for r in rs]
    workspace_done = workspace_ran_here(results)
    for rc in serial:
        results.extend(attempt(rc, workspace_done))

    records = []
    for r in results:
        reused = "reused_from" in r
        local = is_local(r["recipe"].split())
        record = {"commit": commit, "recipe": r["recipe"], "invocation": r["invocation"],
                  "runner": "reused" if reused else "local" if local else "buildbuddy",
                  "summary": r["summary"], "exit": r["exit"], "utc": r["utc"],
                  "attestation": attestation}
        if reused:
            record["reused_from"] = r["reused_from"]
        if reused or local:
            record["host"] = host
        if r.get("workspace_skipped"):
            record["workspace_skipped_for"] = {"recipe": "remote-heavy", "attestation": attestation}
        records.append(record)
    LEDGER.parent.mkdir(parents=True, exist_ok=True)
    with LEDGER.open("a") as ledger_file:
        for record in records:
            ledger_file.write(json.dumps(record, ensure_ascii=False) + "\n")

    passed = {name for name, last in last_attempts(records).items() if record_passed(last)}
    failed = False
    for rc in recipes:
        name = " ".join(rc)
        attempts = [r for r in results if r["recipe"] == name]
        last = attempts[-1] if attempts else None
        ok = name in passed
        failed |= not ok
        if ok and last and "reused_from" in last:
            source = last["reused_from"]
            print(f"REUSED {name} from {source['attestation']} at {source['commit'][:10]}")
            continue
        notes = list(last["summary"]) if last else []
        if last and last.get("workspace_skipped"):
            notes.append(f"workspace tests and doctests skipped: remote-heavy ran them in attestation {attestation}")
        tail = "; ".join(notes)
        print(f"{'PASS' if ok else 'FAIL'} {name}: exit={last['exit'] if last else 'missing'} "
              f"{last['invocation'] if last else ''} {tail}".rstrip())
        if last and not ok:
            print(f"     log: {last['log']}")
    print(f"attest-local: {'FAILED' if failed else 'passed'}; records appended to {LEDGER}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
