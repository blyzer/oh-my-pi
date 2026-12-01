#!/usr/bin/env python3
"""Report whether each `Verified:` seal in docs/adr/STATUS.md is still current.

A seal ends one cell of a STATUS.md row and says what was checked, so a reader can
answer "is it built?" without opening code (AGENTS.md "Docs Ledgers"):

    Verified: <check>, <verdict>, `<commit>`, <YYYY-MM-DD>; paths: <paths>; [tests: <tests>;] re-check: <commands>

`<paths>` is comma-separated git globs the verdict depends on, or `ci:<job name>`
for a verdict that a CI job re-proves on every push. The optional `<tests>` is a
comma-separated list of `<path>::<function>` naming the tests that prove the behavior
the row claims: a `.rs` file with a test attribute, or a `.py` file with a `test*`
function. Each seal gets one status from its paths:

    CURRENT    no file under its paths changed between its commit and HEAD
    STALE      files under its paths changed: the verdict is unproven, read the code
    LIVE       its paths name a CI job: read that job's latest log line
    UNKNOWN    its commit is not in this clone (CI fetches a shallow history) or is
               not an ancestor of HEAD
    MALFORMED  the seal does not follow the grammar above

Named tests are read from the file committed at HEAD and can change that status:

    BROKEN     a named test is missing or is not a test: its evidence was deleted or renamed
    IGNORED    a named test is `#[ignore]`d or skipped, so it may not run by default; this
               is noted next to the status and is not a failure

Only committed state is compared. Exit 1 on MALFORMED or BROKEN and 0 otherwise: a STALE seal is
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
    r"Verified:\s*(?P<head>.+?);\s*paths:\s*(?P<paths>.+?);\s*(?:tests:\s*(?P<tests>.+?);\s*)?re-check:\s*(?P<recheck>\S.*)\Z",
    re.S,
)
HEAD_END = re.compile(r"`(?P<commit>[0-9a-f]{7,40})`,\s*(?P<date>\d{4}-\d{2}-\d{2})\Z")
GRAMMAR = (
    "Verified: <check>, <verdict>, `<commit>`, <YYYY-MM-DD>; paths: <paths>; [tests: <tests>;] re-check: <commands>"
)


@dataclass(frozen=True)
class Seal:
    commit: str
    date: str
    paths: tuple
    ci_job: str
    recheck: str
    tests: tuple = ()


NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")
RUST_TEST = re.compile(r"#\[\s*(?:[A-Za-z_]\w*::)*test\b")
RUST_IGNORE = re.compile(r"#\[\s*ignore\b")
# `skip` as a whole word: `skipIf`, `skipUnless`, `skipif` and a mark such as `skipper` may not skip.
PYTHON_SKIP = re.compile(r"@(?:unittest\.)?skip\b|@pytest\.mark\.skip\b")
PYTHON_DEF = re.compile(r"\s*(?:async\s+)?(?:def|class)\s")


def parse_tests(spec):
    """Return (entries, error) for a `tests:` list of `<path>::<function>`."""
    entries = []
    for raw in spec.replace("`", "").split(","):
        item = raw.strip()
        path, sep, name = item.partition("::")
        if not sep or not path or not NAME.match(name):
            return (), f"`tests:` entry `{item}` must be `<path>::<function>`"
        if path.startswith("/") or ".." in path.split("/"):
            return (), f"`tests:` path `{path}` must be relative to the repository root"
        if not path.endswith((".rs", ".py")):
            return (), f"`tests:` path `{path}` must be a .rs or .py file"
        entries.append((path, name))
    return tuple(entries), None


RUST_RAW_STRING = re.compile(r'r(#*)"')
RUST_CHAR = re.compile(r"'(?:\\.[^']*|[^\\'])'")
def strip_rust_comments(text):
    """Drop `//` and nested `/* */` comments outside string and char literals.

    A line left empty by a comment is removed, so it neither ends an attribute
    run nor counts as code; a line that was blank stays blank.
    """
    out, line, state, i = [], [], {"commented": False}, 0
    def end_line():
        code = "".join(line)
        if code.strip() or not state["commented"]:
            out.append(code)
        line.clear()
        state["commented"] = False
    def emit(segment):
        for number, part in enumerate(segment.split("\n")):
            if number:
                end_line()
            line.append(part)
    depth = 0
    while i < len(text):
        if depth:
            state["commented"] = True
            if text.startswith("/*", i):
                depth, i = depth + 1, i + 2
            elif text.startswith("*/", i):
                depth, i = depth - 1, i + 2
            else:
                if text[i] == "\n":
                    end_line()
                i += 1
        elif text.startswith("/*", i):
            depth, i, state["commented"] = 1, i + 2, True
        elif text.startswith("//", i):
            state["commented"] = True
            while i < len(text) and text[i] != "\n":
                i += 1
        elif text[i] == '"' or RUST_RAW_STRING.match(text, i):
            raw = RUST_RAW_STRING.match(text, i)
            if raw:
                closing = '"' + raw.group(1)
                end = text.find(closing, raw.end())
                end = len(text) if end < 0 else end + len(closing)
            else:
                end = i + 1
                while end < len(text) and text[end] != '"':
                    end += 2 if text[end] == "\\" else 1
                end = min(end + 1, len(text))
            emit(text[i:end])
            i = end
        elif RUST_CHAR.match(text, i):
            end = RUST_CHAR.match(text, i).end()
            emit(text[i:end])
            i = end
        elif text[i] == "\n":
            end_line()
            i += 1
        else:
            line.append(text[i])
            i += 1
    end_line()
    return "\n".join(out)
def attrs_above(lines, index, path, comment):
    """Return the attribute or decorator text directly above the definition on line `index`."""
    above, cursor = [], index - 1
    while cursor >= 0:
        stripped = lines[cursor].strip()
        if stripped.startswith(comment):
            cursor -= 1
            continue
        stripped = re.sub(r"\s+//.*$", "", stripped)
        # Rust items end in `}`, `;` or `{`; a Python definition above is the previous item.
        ends_item = (PYTHON_DEF.match(stripped) if path.endswith(".py")
                     else stripped.endswith(("}", ";", "{")) and not stripped.startswith(("#", "@")))
        if not stripped or ends_item:
            break
        above.append(stripped)
        cursor -= 1
    return "\n".join(reversed(above))
def enclosing_class_attrs(lines, index, comment):
    """Return the decorator text of every class that encloses the definition on line `index`."""
    indent = len(lines[index]) - len(lines[index].lstrip())
    found, cursor = [], index - 1
    while cursor >= 0 and indent:
        stripped = lines[cursor].strip()
        if not stripped or stripped.startswith(comment):
            cursor -= 1
            continue
        here = len(lines[cursor]) - len(lines[cursor].lstrip())
        if here < indent:
            if stripped[0] in ")]}":
                # A wrapped header closes here: move to the line that opens it.
                depth = 0
                while cursor >= 0:
                    text = lines[cursor]
                    depth += sum(text.count(c) for c in ")]}") - sum(text.count(c) for c in "([{")
                    if depth <= 0:
                        break
                    cursor -= 1
                if cursor < 0:
                    break
                stripped = lines[cursor].strip()
                here = len(lines[cursor]) - len(lines[cursor].lstrip())
            if re.match(r"class\s", stripped):
                found.append(attrs_above(lines, cursor, ".py", comment))
            indent = here
        cursor -= 1
    return found
def definitions(text, path, name):
    """Return the attribute or decorator text above each definition of `name` in `text`."""
    if path.endswith(".rs"):
        pattern = re.compile(rf"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+{name}\b")
    else:
        pattern = re.compile(rf"^\s*(?:async\s+)?def\s+{name}\b")
    if path.endswith(".rs"):
        text = strip_rust_comments(text)
    lines = text.splitlines()
    comment = ("//", "/*", "*") if path.endswith(".rs") else ("#",)
    found = []
    for index, line in enumerate(lines):
        if not pattern.match(line):
            continue
        attrs = [attrs_above(lines, index, path, comment)]
        if path.endswith(".py"):
            attrs += enclosing_class_attrs(lines, index, comment)
        found.append("\n".join(attrs))
    return found
def check_test(root, head, path, name):
    """Return (state, detail): FOUND, IGNORED, MISSING or NOT_A_TEST."""
    shown = git(root, "show", f"{head}:{path}")
    if shown.returncode != 0:
        return "MISSING", f"{path} is not at {head}"
    defs = definitions(shown.stdout, path, name)
    if not defs:
        return "MISSING", f"no function `{name}` in {path}"
    if path.endswith(".rs"):
        tests, skipped = [attrs for attrs in defs if RUST_TEST.search(attrs)], RUST_IGNORE
    else:
        tests, skipped = (defs if name.startswith("test") else []), PYTHON_SKIP
    if not tests:
        return "NOT_A_TEST", f"`{name}` in {path} is not a test (no test attribute, or no `test` prefix)"
    if all(skipped.search(attrs) for attrs in tests):
        return "IGNORED", f"`{name}` in {path} is ignored or skipped"
    return "FOUND", ""


def with_tests(root, head, seal, status, detail):
    """Fold a seal's named tests into its status: BROKEN replaces it, the count annotates it."""
    checks = [(f"{path}::{name}", *check_test(root, head, path, name)) for path, name in seal.tests]
    broken = [f"{label}: {why}" for label, state, why in checks if state in ("MISSING", "NOT_A_TEST")]
    if broken:
        return "BROKEN", "; ".join(broken)
    ignored = [label for label, state, _ in checks if state == "IGNORED"]
    note = f"tests: {len(checks) - len(ignored)}/{len(checks)} found"
    if ignored:
        note += f"; ignored or skipped: {', '.join(ignored)}"
    return status, f"{detail}; {note}"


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
        tests, bad = parse_tests(seal["tests"]) if seal["tests"] else ((), None)
        if bad:
            found.append((adr, None, bad))
            continue
        spec = seal["paths"].replace("`", "").strip()
        recheck = seal["recheck"].strip()
        if spec.startswith("ci:"):
            job = spec[3:].strip()
            if not job:
                found.append((adr, None, "`ci:` needs a job name"))
                continue
            found.append((adr, Seal(end["commit"], end["date"], (), job, recheck, tests), None))
            continue
        globs = tuple(glob.strip() for glob in spec.split(","))
        if not all(globs):
            found.append((adr, None, "`paths:` has an empty entry"))
            continue
        found.append((adr, Seal(end["commit"], end["date"], globs, "", recheck, tests), None))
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
    """Return (report lines, number of failing seals: MALFORMED or BROKEN) for the STATUS.md at `head`."""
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
            if seal.tests:
                status, detail = with_tests(root, head, seal, status, detail)
                malformed += status == "BROKEN"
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
