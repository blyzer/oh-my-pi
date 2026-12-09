#!/usr/bin/env python3
"""Build the omp Python client wheel (ADR 0083 S4).

The wheel is a build product of CI and is never committed (ADR 0083 D2, O4). It holds:

* `omp_client`, the gRPC stubs `scripts/gen-python-client.py` writes from the descriptor
  set the build embeds, plus `omp_client/_build_info.py` with OMP_VERSION and SCHEMA_REV;
* the hand-written helpers `omp_hello`, `omp_sessions` and `omp_daemon`
  (clients/python/, ADR 0083 S3).

Its version is the workspace version in Cargo.toml (`[workspace.package]`, the version
omp reports in Hello), not SCHEMA_REV: the wheel is named by the omp release it ships
with. SCHEMA_REV is embedded and checked against `crates/proto/src/lib.rs` and against
`omp_hello.CLIENT_SCHEMA_REV`, so a wheel cannot be built from a client that disagrees
with the protos in the same checkout.

The wheel is pure Python: tag `py3-none-any`, `Requires-Python: >=3.14`, and the
runtime pins of clients/python/requirements.txt (the interpreter is free-threaded
CPython 3.14t, ADR 0083 O2). The build is reproducible: fixed timestamps, sorted entries.

Run with an interpreter that has the packages in clients/python/requirements.txt.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import importlib.util
import re
import tempfile
import tomllib
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
CLIENTS = ROOT / "clients" / "python"
DISTRIBUTION = "omp_client"
HELPERS = ("omp_hello.py", "omp_sessions.py", "omp_daemon.py")
REQUIRES_PYTHON = ">=3.14"
# 1980-01-01, the earliest time a zip entry can carry: same bytes on every build.
ZIP_TIME = (1980, 1, 1, 0, 0, 0)


def workspace_version(root: Path = ROOT) -> str:
    """`[workspace.package] version` of Cargo.toml: the version omp reports in Hello."""
    data = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    version = data["workspace"]["package"]["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(f"workspace version {version!r} is not MAJOR.MINOR.PATCH")
    return version


def proto_schema_rev(root: Path = ROOT) -> int:
    """SCHEMA_REV as declared in crates/proto/src/lib.rs."""
    text = (root / "crates/proto/src/lib.rs").read_text(encoding="utf-8")
    match = re.search(r"pub const SCHEMA_REV: u32 = (\d+);", text)
    if match is None:
        raise ValueError("SCHEMA_REV is not declared in crates/proto/src/lib.rs")
    return int(match.group(1))


def client_schema_rev(root: Path = ROOT) -> int:
    """CLIENT_SCHEMA_REV as declared in clients/python/omp_hello.py."""
    text = (root / "clients/python/omp_hello.py").read_text(encoding="utf-8")
    match = re.search(r"^CLIENT_SCHEMA_REV = (\d+)$", text, re.M)
    if match is None:
        raise ValueError("CLIENT_SCHEMA_REV is not declared in clients/python/omp_hello.py")
    return int(match.group(1))


def requirements(root: Path = ROOT) -> list[str]:
    lines = (root / "clients/python/requirements.txt").read_text(encoding="utf-8").splitlines()
    return [line.strip() for line in lines if line.strip() and not line.lstrip().startswith("#")]


def wheel_name(version: str) -> str:
    return f"{DISTRIBUTION}-{version}-py3-none-any.whl"


def build_info(version: str, schema_rev: int) -> str:
    return (
        '"""Written by scripts/build-python-wheel.py. Do not edit."""\n\n'
        f'OMP_VERSION = "{version}"\n'
        f"SCHEMA_REV = {schema_rev}\n"
    )


def metadata(version: str, pins: list[str]) -> str:
    lines = [
        "Metadata-Version: 2.1",
        f"Name: {DISTRIBUTION.replace('_', '-')}",
        f"Version: {version}",
        "Summary: Generated gRPC client and helpers for the omp daemon and session host",
        f"Requires-Python: {REQUIRES_PYTHON}",
        *(f"Requires-Dist: {pin}" for pin in pins),
    ]
    return "\n".join(lines) + "\n"


WHEEL_FILE = "Wheel-Version: 1.0\nGenerator: omp scripts/build-python-wheel.py\nRoot-Is-Purelib: true\nTag: py3-none-any\n"


def _record_line(path: str, data: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return f"{path},sha256={digest},{len(data)}"


def _load_generator():
    spec = importlib.util.spec_from_file_location("gen_python_client", SCRIPTS / "gen-python-client.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build(descriptor_set: Path, out_dir: Path, root: Path = ROOT) -> Path:
    """Write the wheel into `out_dir` and return its path."""
    version = workspace_version(root)
    schema_rev = proto_schema_rev(root)
    if client_schema_rev(root) != schema_rev:
        raise ValueError(
            f"clients/python/omp_hello.py CLIENT_SCHEMA_REV {client_schema_rev(root)} "
            f"differs from omp_proto::SCHEMA_REV {schema_rev}"
        )
    files: dict[str, bytes] = {}
    with tempfile.TemporaryDirectory(prefix="omp-wheel-") as work:
        generated = Path(work)
        generator = _load_generator()  # keep the module alive while its function runs
        generator.generate(descriptor_set, generated)
        for path in sorted((generated / DISTRIBUTION).rglob("*")):
            if path.is_file() and path.suffix != ".pyc":
                files[path.relative_to(generated).as_posix()] = path.read_bytes()
    files[f"{DISTRIBUTION}/_build_info.py"] = build_info(version, schema_rev).encode()
    for name in HELPERS:
        files[name] = (root / "clients/python" / name).read_bytes()
    dist_info = f"{DISTRIBUTION}-{version}.dist-info"
    files[f"{dist_info}/METADATA"] = metadata(version, requirements(root)).encode()
    files[f"{dist_info}/WHEEL"] = WHEEL_FILE.encode()
    files[f"{dist_info}/top_level.txt"] = ("\n".join(sorted({"omp_client", "omp_hello", "omp_sessions", "omp_daemon"})) + "\n").encode()
    record = [_record_line(path, data) for path, data in sorted(files.items())]
    record.append(f"{dist_info}/RECORD,,")
    files[f"{dist_info}/RECORD"] = ("\n".join(record) + "\n").encode()

    out_dir.mkdir(parents=True, exist_ok=True)
    target = out_dir / wheel_name(version)
    with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(files):
            entry = zipfile.ZipInfo(path, ZIP_TIME)
            entry.compress_type = zipfile.ZIP_DEFLATED
            entry.external_attr = 0o644 << 16
            archive.writestr(entry, files[path])
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--descriptor-set", type=Path, required=True)
    parser.add_argument("--out-dir", type=Path, required=True)
    args = parser.parse_args()
    print(build(args.descriptor_set, args.out_dir))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
