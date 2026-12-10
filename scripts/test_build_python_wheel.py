#!/usr/bin/env python3
"""Tests for scripts/build-python-wheel.py (ADR 0083 S4).

`OMP_DESCRIPTOR_SET` must name the descriptor set written by
`cargo run -p omp-proto --example descriptor_set -- <path>`. Run with an interpreter that
has the packages in `clients/python/requirements.txt`.

The two tests the ADR names read the built wheel itself. When `OMP_BIN` names an omp built
from the commit under test, they also ask a real `omp serve` for its Hello answer, so the
wheel is compared with the binary and not only with the sources. Without it that part is
skipped and the output says so.
"""

from __future__ import annotations

import ast
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent

NOT_RUN_REASON = (
    "NOT RUN: set OMP_BIN to an omp binary built from this commit. Rust builds run on "
    "BuildBuddy only (remote-build-verification)."
)


def load(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


builder = load("build-python-wheel")
OUT = tempfile.mkdtemp(prefix="omp-wheel-test-")
WHEEL = builder.build(Path(os.environ["OMP_DESCRIPTOR_SET"]), Path(OUT) / "a")
# The helpers under test are the wheel's own copies, not clients/python/.
sys.path.insert(0, str(WHEEL))


def constants(archive: zipfile.ZipFile, path: str) -> dict[str, object]:
    """Top-level NAME = literal assignments of a module inside the wheel."""
    tree = ast.parse(archive.read(path).decode())
    found: dict[str, object] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            try:
                found[node.targets[0].id] = ast.literal_eval(node.value)
            except ValueError:
                pass
    return found


def metadata_field(archive: zipfile.ZipFile, version: str, field: str) -> str:
    text = archive.read(f"omp_client-{version}.dist-info/METADATA").decode()
    for line in text.splitlines():
        if line.startswith(field + ": "):
            return line[len(field) + 2 :]
    raise AssertionError(f"METADATA has no {field}")


class Wheel(unittest.TestCase):
    def test_wheel_version_equals_omp_version(self) -> None:
        """The wheel is named, tagged and stamped with the workspace version omp reports."""
        import omp_daemon
        import omp_hello

        version = builder.workspace_version()
        self.assertEqual(WHEEL.name, f"omp_client-{version}-py3-none-any.whl")
        with zipfile.ZipFile(WHEEL) as archive:
            self.assertEqual(metadata_field(archive, version, "Version"), version)
            self.assertEqual(constants(archive, "omp_client/_build_info.py")["OMP_VERSION"], version)
        binary = omp_daemon.binary()
        if binary is None:
            print(NOT_RUN_REASON, "(daemon half of wheel_version_equals_omp_version)", file=sys.stderr)
            return
        import asyncio

        with omp_daemon.serve(binary) as daemon:
            response = asyncio.run(omp_hello.hello(daemon.socket))
        self.assertEqual(response.server_version, version)

    def test_wheel_schema_rev_equals_omp_proto(self) -> None:
        """The embedded SCHEMA_REV is omp_proto::SCHEMA_REV, and the bundled helper agrees."""
        import omp_daemon
        import omp_hello

        rev = builder.proto_schema_rev()
        with zipfile.ZipFile(WHEEL) as archive:
            self.assertEqual(constants(archive, "omp_client/_build_info.py")["SCHEMA_REV"], rev)
            self.assertEqual(constants(archive, "omp_hello.py")["CLIENT_SCHEMA_REV"], rev)
        self.assertEqual(omp_hello.rust_schema_rev(ROOT), rev)
        binary = omp_daemon.binary()
        if binary is None:
            print(NOT_RUN_REASON, "(daemon half of wheel_schema_rev_equals_omp_proto)", file=sys.stderr)
            return
        import asyncio

        with omp_daemon.serve(binary) as daemon:
            response = asyncio.run(omp_hello.hello(daemon.socket))
        self.assertEqual(response.schema_rev, rev)

    def test_wheel_holds_the_client_and_the_three_helpers(self) -> None:
        with zipfile.ZipFile(WHEEL) as archive:
            names = set(archive.namelist())
        for expected in (
            "omp_client/__init__.py",
            "omp_client/_build_info.py",
            "omp_client/gateway/v1/gateway_pb2.py",
            "omp_client/session/v1/session_grpc.py",
            "omp_hello.py",
            "omp_sessions.py",
            "omp_daemon.py",
        ):
            self.assertIn(expected, names)
        self.assertFalse([name for name in names if name.endswith(".pyc") or "__pycache__" in name])

    def test_wheel_build_is_byte_identical_on_rerun(self) -> None:
        again = builder.build(Path(os.environ["OMP_DESCRIPTOR_SET"]), Path(OUT) / "b")
        self.assertEqual(WHEEL.read_bytes(), again.read_bytes())

    def test_wheel_record_lists_every_file_with_its_hash(self) -> None:
        version = builder.workspace_version()
        with zipfile.ZipFile(WHEEL) as archive:
            record = archive.read(f"omp_client-{version}.dist-info/RECORD").decode().splitlines()
            listed = {line.split(",")[0]: line for line in record}
            self.assertEqual(set(listed), set(archive.namelist()))
            for name in archive.namelist():
                if name.endswith("/RECORD"):
                    continue
                self.assertEqual(listed[name], builder._record_line(name, archive.read(name)))

    def test_wheel_imports_without_the_repository(self) -> None:
        """Every bundled module imports from the wheel alone, in a fresh interpreter."""
        code = (
            "import omp_client._build_info, omp_hello, omp_sessions, omp_daemon, "
            "omp_client.gateway.v1.gateway_grpc, omp_client.session.v1.session_grpc; "
            "print(omp_client._build_info.OMP_VERSION)"
        )
        env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
        env["PYTHONPATH"] = str(WHEEL)
        done = subprocess.run(
            [sys.executable, "-c", code], cwd=tempfile.gettempdir(), env=env, capture_output=True, text=True
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), builder.workspace_version())

    def test_build_refuses_a_client_with_another_schema_rev(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory)
            (fake / "crates/proto/src").mkdir(parents=True)
            (fake / "clients/python").mkdir(parents=True)
            (fake / "Cargo.toml").write_text('[workspace.package]\nversion = "2.0.0"\n')
            (fake / "crates/proto/src/lib.rs").write_text("pub const SCHEMA_REV: u32 = 99;\n")
            (fake / "clients/python/omp_hello.py").write_text("CLIENT_SCHEMA_REV = 31\n")
            with self.assertRaisesRegex(ValueError, "CLIENT_SCHEMA_REV 31 differs"):
                builder.build(Path(os.environ["OMP_DESCRIPTOR_SET"]), Path(directory) / "out", fake)


class AttachWorkflow(unittest.TestCase):
    """The release step is owner-only, replaces nothing, and attaches the built wheel."""

    text = (ROOT / ".github/workflows/python-wheel.yml").read_text()

    def test_attach_is_manual_owner_only_and_never_replaces_an_asset(self) -> None:
        self.assertIn("workflow_dispatch:", self.text)
        self.assertNotIn("pull_request", self.text)
        attach = self.text.split("\n  attach:\n", 1)[1]
        for guard in (
            "inputs.attach_to_release",
            "github.repository == 'blyzer/oh-my-pi'",
            "github.ref == 'refs/heads/omp2'",
            "github.actor == 'blyzer'",
        ):
            self.assertIn(guard, attach)
        self.assertIn("gh release upload", attach)
        self.assertNotIn("--clobber", attach)
        self.assertNotIn("gh release create", attach)
        self.assertEqual(self.text.count("contents: write"), 1)

    def test_attach_downloads_the_wheel_this_run_built(self) -> None:
        self.assertIn("needs: wheel", self.text)
        self.assertIn("name: ${{ needs.wheel.outputs.artifact_name }}", self.text)
        self.assertIn("scripts/build-python-wheel.py", self.text)


if __name__ == "__main__":
    unittest.main()
