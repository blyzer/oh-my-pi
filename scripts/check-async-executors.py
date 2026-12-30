#!/usr/bin/env python3
"""Fail when the Linux dependency graph gains a way to start a second async executor.

The runtime rule is tokio and rayon only. One exception cannot be configured away: the
atspi crates (Linux accessibility) declare `zbus` with its `async-io` feature, and Cargo
features only add. zbus still picks tokio whenever a tokio runtime is active, so the
executor is compiled and not started; crates/desktop/tests/zbus_runtime.rs proves that at
run time. This check keeps the exception from growing:

- only the crates in ALLOWED may ask for `zbus/async-io` (zbus's default features included);
- an entry of ALLOWED that stops asking must be removed;
- no other executor crate may enter the graph, and the ones zbus brings may only come from it.
"""

import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
ALLOWED = frozenset({"atspi", "atspi-common", "atspi-connection", "atspi-proxies"})
ASKS = ("async-io", "default")
# zruntime is the runtime of zbus 6, which the next atspi moves to: an upgrade has to decide about it.
BANNED = ("async-std", "smol", "async-global-executor", "zruntime")
# executor crate -> the only crates that may depend on it
ONLY_THROUGH = {
    "async-io": {"zbus", "async-process", "async-signal"},
    "async-executor": {"zbus"},
    "async-process": {"zbus"},
}


def asks_for_async_io(package: dict, enabled: list[str]) -> bool:
    """True when `package`, with the features `enabled`, turns on zbus's async-io."""
    for dep in package["dependencies"]:
        if dep["name"] != "zbus" or dep.get("kind") == "dev":
            continue
        if dep["uses_default_features"] or "async-io" in dep["features"]:
            return True
    forwarded = (f"{prefix}/{name}" for prefix in ("zbus", "zbus?") for name in ASKS)
    table = package["features"]
    return any(item in table.get(feature, ()) for item in forwarded for feature in enabled)


def problems(metadata: dict) -> list[str]:
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    found = []
    asking, present = set(), set()
    for ident, node in nodes.items():
        package = packages[ident]
        name = package["name"]
        present.add(name)
        deps = {packages[d["pkg"]]["name"] for d in node["deps"]}
        if "zbus" in deps and asks_for_async_io(package, node["features"]):
            asking.add(name)
        for executor, users in ONLY_THROUGH.items():
            if executor in deps and name not in users:
                found.append(f"{name} depends on {executor}; only {', '.join(sorted(users))} may")
    for name in sorted(asking - ALLOWED):
        found.append(f"{name} turns on zbus/async-io; declare zbus with default-features = false and \"tokio\"")
    for name in sorted((ALLOWED & present) - asking):
        found.append(f"{name} no longer turns on zbus/async-io; remove it from ALLOWED")
    for name in sorted(present & set(BANNED)):
        found.append(f"{name} is a second async runtime; tokio and rayon only")
    return found


def cargo_metadata(target: str) -> dict:
    done = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    if done.returncode != 0:
        raise SystemExit(f"check-async-executors: cargo metadata failed:\n{done.stderr}")
    return json.loads(done.stdout)


def main() -> int:
    found = sorted({p for target in TARGETS for p in problems(cargo_metadata(target))})
    for line in found:
        print(f"check-async-executors: {line}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    raise SystemExit(main())
