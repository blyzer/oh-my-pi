#!/usr/bin/env python3
"""Fail if generated Python client code is tracked by git (ADR 0083 D2, ADR 0048).

The Python gRPC client is a build product of `scripts/gen-python-client.py`.
Its modules must never be committed.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GENERATED = re.compile(r"(^|/)(omp_client/.*|[^/]+_pb2(_grpc)?\.pyi?|[^/]+_grpc\.py)$")


def tracked_generated(root: Path) -> list[str]:
    """Tracked paths that are generated Python client code."""
    listing = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, check=True
    ).stdout.decode()
    return sorted(path for path in listing.split("\0") if path and GENERATED.search(path))


def main() -> int:
    found = tracked_generated(ROOT)
    for path in found:
        print(f"check-generated-python: {path} is generated Python and must not be committed")
    if found:
        return 1
    print("check-generated-python: ok (no generated Python is tracked)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
