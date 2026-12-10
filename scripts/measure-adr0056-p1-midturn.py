#!/usr/bin/env python3
"""ADR 0056 P1: record mid-turn copy-point cache measurements.

This is an operator aid. It checks that `omp` is built and credentials look
configured, prints the mid-turn procedure, and merges manually entered run
rows into a JSON report.

Live mid-turn timing still requires an interactive session; see
docs/audits/adr0056-p1-midturn-measurement.md.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
DEFAULT_OUT = Path("/tmp/adr0056-p1-midturn")


def find_omp(explicit: str | None) -> Path:
	if explicit:
		path = Path(explicit)
		if not path.is_file():
			raise SystemExit(f"--omp not found: {path}")
		return path
	for candidate in (
		REPO / "target/debug/omp",
		REPO / "target/release/omp",
	):
		if candidate.is_file():
			return candidate
	which = subprocess.run(
		["bash", "-lc", "command -v omp"],
		capture_output=True,
		text=True,
		check=False,
	)
	if which.returncode == 0 and which.stdout.strip():
		return Path(which.stdout.strip())
	raise SystemExit(
		"omp binary not found; build with `just build` or pass --omp PATH"
	)


def omp_run(omp: Path, *args: str, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
	return subprocess.run(
		[omp.as_posix(), *args],
		cwd=cwd or REPO,
		text=True,
		capture_output=True,
		check=False,
	)


def git_head() -> str:
	result = subprocess.run(
		["git", "rev-parse", "HEAD"],
		cwd=REPO,
		text=True,
		capture_output=True,
		check=False,
	)
	return result.stdout.strip() if result.returncode == 0 else "unknown"


@dataclass
class RunRow:
	label: str
	prefix_match: bool
	copy_cache_hit: float | None
	child_next_cache_hit: float | None
	copy_input_tokens: int | None
	copy_cached_tokens: int | None
	notes: str


FLOAT_RE = re.compile(r"^([0-9]+(?:\.[0-9]+)?)\s*$")


def parse_ratio(value: str) -> float:
	value = value.strip()
	if value.lower() in {"prefix_mismatch", "mismatch", "na", "n/a"}:
		raise ValueError("prefix_mismatch")
	m = FLOAT_RE.match(value)
	if not m:
		raise ValueError(f"not a ratio: {value!r}")
	ratio = float(m.group(1))
	if ratio > 1.0 and ratio <= 100.0:
		ratio /= 100.0
	if not 0.0 <= ratio <= 1.0:
		raise ValueError(f"ratio out of range: {ratio}")
	return ratio


def prompt_run(index: int) -> RunRow | None:
	print(f"\n--- Replicate {index} (empty label to finish) ---")
	label = input("Run label: ").strip()
	if not label:
		return None
	prefix = input("Prefix hashes equal? [y/N]: ").strip().lower()
	prefix_match = prefix in {"y", "yes", "1", "true"}
	if not prefix_match:
		notes = input("Notes (required for mismatch): ").strip()
		return RunRow(
			label=label,
			prefix_match=False,
			copy_cache_hit=None,
			child_next_cache_hit=None,
			copy_input_tokens=None,
			copy_cached_tokens=None,
			notes=notes or "prefix_mismatch",
		)
	copy_hit_s = input("Copy-point cache hit ratio (0-1 or %, or 'skip'): ").strip()
	child_hit_s = input("Child next-turn cache hit (optional, Enter to skip): ").strip()
	try:
		copy_hit = None if copy_hit_s.lower() == "skip" else parse_ratio(copy_hit_s)
	except ValueError as error:
		print(f"Invalid copy hit: {error}", file=sys.stderr)
		return prompt_run(index)
	child_hit = None
	if child_hit_s:
		try:
			child_hit = parse_ratio(child_hit_s)
		except ValueError as error:
			print(f"Invalid child hit: {error}", file=sys.stderr)
			return prompt_run(index)
	in_tok = input("Copy input tokens (optional): ").strip()
	ca_tok = input("Copy cached read tokens (optional): ").strip()
	notes = input("Notes: ").strip()
	return RunRow(
		label=label,
		prefix_match=True,
		copy_cache_hit=copy_hit,
		child_next_cache_hit=child_hit,
		copy_input_tokens=int(in_tok) if in_tok.isdigit() else None,
		copy_cached_tokens=int(ca_tok) if ca_tok.isdigit() else None,
		notes=notes,
	)


def median(values: list[float]) -> float:
	ordered = sorted(values)
	mid = len(ordered) // 2
	if len(ordered) % 2:
		return ordered[mid]
	return (ordered[mid - 1] + ordered[mid]) / 2.0


def main() -> None:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--omp", help="Path to omp binary")
	parser.add_argument(
		"--out",
		type=Path,
		default=DEFAULT_OUT,
		help="Directory for report JSON",
	)
	parser.add_argument(
		"--check-only",
		action="store_true",
		help="Only verify omp and auth, then exit",
	)
	args = parser.parse_args()

	omp = find_omp(args.omp)
	version = omp_run(omp, "-v").stdout.strip()
	auth_list = omp_run(omp, "auth", "list")
	auth_body = (auth_list.stdout or "").strip()
	ok_auth = auth_list.returncode == 0 and bool(auth_body)

	print("ADR 0056 P1 mid-turn measurement")
	print(f"  omp:     {omp} ({version})")
	print(f"  commit:  {git_head()}")
	print(
		f"  auth:    {'accounts configured' if ok_auth else 'none — run omp auth login on a machine with provider keys'}"
	)
	if not ok_auth:
		if auth_list.stderr:
			print(auth_list.stderr, file=sys.stderr)
		raise SystemExit(1)

	print("\nProcedure: docs/audits/adr0056-p1-midturn-measurement.md")
	print(
		"  1. Mid-turn child → copy journal with prepare_root semantics\n"
		"  2. First request on copy must match child prefix (system + tools)\n"
		"  3. Record provider cached-token ratio at copy point"
	)

	if args.check_only:
		return

	args.out.mkdir(parents=True, exist_ok=True)
	runs: list[RunRow] = []
	while True:
		row = prompt_run(len(runs) + 1)
		if row is None:
			break
		runs.append(row)

	hits = [r.copy_cache_hit for r in runs if r.prefix_match and r.copy_cache_hit is not None]
	summary = {
		"recorded_at": datetime.now(timezone.utc).isoformat(),
		"commit": git_head(),
		"omp_version": version,
		"replicates": len(runs),
		"prefix_match_runs": sum(1 for r in runs if r.prefix_match),
		"median_copy_cache_hit": median(hits) if hits else None,
		"runs": [asdict(r) for r in runs],
	}
	out_path = args.out / f"midturn-{datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%SZ')}.json"
	out_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
	print(f"\nWrote {out_path}")
	if hits:
		print(f"Median copy-point cache hit (matched prefixes): {summary['median_copy_cache_hit']:.4f}")
	else:
		print("No valid cache ratios recorded.")


if __name__ == "__main__":
	main()