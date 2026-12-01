"""Where a generated knowledge-base artifact came from, so a reader can tell it is stale."""

from __future__ import annotations

import subprocess
from datetime import datetime, timezone
from pathlib import Path


def _git(root: Path, *args: str) -> str | None:
	try:
		done = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True, check=True)
	except (OSError, subprocess.CalledProcessError):
		return None
	return done.stdout.strip()


def provenance(root: Path) -> dict[str, object]:
	"""Commit, dirtiness and time of this run. `None` means git could not say, never a guess."""
	status = _git(root, "status", "--porcelain", "--untracked-files=no")
	return {
		"revision": _git(root, "rev-parse", "HEAD"),
		"dirty": None if status is None else bool(status),
		"generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
	}
