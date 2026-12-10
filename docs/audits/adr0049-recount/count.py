#!/usr/bin/env python3
"""Closure counter for ADR 0049 Phase 1.

Reads the output of
  cargo tree -p omp-exec-ssh -e normal,build --target <triple> --locked --prefix depth --format '{p}'
Under [resolver] feature-unification = "workspace" cargo prints every workspace member as a root and
expands each package only at its first occurrence (later ones end in "(*)"). So the omp-exec-ssh node
can be a stub. This script merges every first expansion into a child map and takes the closure from the
omp-exec-ssh node. Identity = "name vX.Y.Z" (source path stripped).
Usage: count.py <cargo-tree-output> <root-crate> [--list out.txt]
"""
import re, sys
from collections import defaultdict

def ident(s):
    s = s.strip()
    s = re.sub(r"\s*\((\*|proc-macro)\)", "", s)      # repeat / proc-macro markers
    s = re.sub(r"\s*\((/|[a-z]+\+|registry|https?:).*?\)\s*$", "", s)  # path / source suffix
    return s.strip()

def main():
    path, root = sys.argv[1], sys.argv[2]
    out = sys.argv[sys.argv.index("--list")+1] if "--list" in sys.argv else None
    children = defaultdict(set)
    stack = []  # (depth, id)
    n_lines = 0
    for line in open(path, encoding="utf-8", errors="replace"):
        line = line.rstrip("\n")
        m = re.match(r"^(\d+)(.*)$", line)
        if not m:
            continue
        n_lines += 1
        d, text = int(m.group(1)), m.group(2)
        node = ident(text)
        while stack and stack[-1][0] >= d:
            stack.pop()
        if stack:
            children[stack[-1][1]].add(node)
        stack.append((d, node))
    roots = [k for k in set(children) | {c for v in children.values() for c in v} if k.startswith(root + " ")]
    if len(roots) != 1:
        sys.exit(f"root {root}: matched {roots}")
    seen, todo = set(), [roots[0]]
    while todo:
        x = todo.pop()
        if x in seen:
            continue
        seen.add(x)
        todo.extend(children.get(x, ()))
    names = {x.split(" ")[0] for x in seen}
    print(f"lines_parsed={n_lines} root={roots[0]}")
    print(f"distinct_packages_incl_root={len(seen)}  below_root={len(seen)-1}  distinct_names_incl_root={len(names)}")
    if out:
        open(out, "w").write("\n".join(sorted(seen)) + "\n")

main()
