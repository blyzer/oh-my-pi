#!/usr/bin/env python3
"""Tests for the Python client generator and its commit guard (ADR 0083 S2).

`OMP_DESCRIPTOR_SET` must name the descriptor set written by
`cargo run -p omp-proto --example descriptor_set -- <path>`. Run with an
interpreter that has the packages in `clients/python/requirements.txt`.
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent


def load(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard = load("check-generated-python")
generator = load("gen-python-client")


def descriptor_set() -> Path:
    value = os.environ.get("OMP_DESCRIPTOR_SET")
    if not value:
        raise AssertionError("OMP_DESCRIPTOR_SET is not set; see this file's docstring")
    return Path(value)


def tree(root: Path) -> dict[str, bytes]:
    return {
        str(path.relative_to(root)): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


class GeneratedPythonGuard(unittest.TestCase):
    def test_generated_python_is_never_tracked(self) -> None:
        self.assertEqual(guard.tracked_generated(ROOT), [])
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            for name in (
                "omp_client/auth/v1/auth_pb2.py",
                "pkg/thing_pb2.py",
                "pkg/thing_pb2.pyi",
                "pkg/thing_pb2_grpc.py",
                "pkg/thing_grpc.py",
                "pkg/kept.py",
            ):
                path = repo / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("")
            subprocess.run(["git", "add", "-A"], cwd=repo, check=True)
            self.assertEqual(
                guard.tracked_generated(repo),
                [
                    "omp_client/auth/v1/auth_pb2.py",
                    "pkg/thing_grpc.py",
                    "pkg/thing_pb2.py",
                    "pkg/thing_pb2.pyi",
                    "pkg/thing_pb2_grpc.py",
                ],
            )


class Generation(unittest.TestCase):
    def test_generation_is_byte_identical_on_rerun(self) -> None:
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            paths = generator.generate(descriptor_set(), Path(first))
            self.assertEqual(generator.generate(descriptor_set(), Path(second)), paths)
            self.assertEqual(tree(Path(first)), tree(Path(second)))
            # A rerun into a used directory leaves no stale file behind.
            stale = Path(first) / "omp_client" / "stale_pb2.py"
            stale.write_text("")
            generator.generate(descriptor_set(), Path(first))
            self.assertEqual(tree(Path(first)), tree(Path(second)))

    def test_generated_modules_cover_the_five_services_and_import(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            paths = generator.generate(descriptor_set(), Path(directory))
            stubs = sorted(path for path in paths if path.endswith("_grpc.py"))
            self.assertEqual(
                stubs,
                [
                    "omp_client/auth/v1/auth_grpc.py",
                    "omp_client/blob/v1/blob_grpc.py",
                    "omp_client/gateway/v1/gateway_grpc.py",
                    "omp_client/inference/v1/inference_grpc.py",
                    "omp_client/session/v1/session_grpc.py",
                ],
            )
            self.assertFalse([path for path in paths if not path.startswith("omp_client/")])
            modules = sorted(
                path[: -len(".py")].replace("/", ".")
                for path in paths
                if not path.endswith("__init__.py")
            )
            program = (
                "import importlib, sys\n"
                "for name in sys.argv[1:]:\n"
                "    importlib.import_module(name)\n"
                "from omp_client.gateway.v1 import gateway_pb2, gateway_grpc\n"
                "request = gateway_pb2.HelloRequest()\n"
                "assert gateway_pb2.HelloRequest.FromString(request.SerializeToString()) == request\n"
                "assert hasattr(gateway_grpc, 'GatewayStub')\n"
            )
            result = subprocess.run(
                [sys.executable, "-c", program, *modules],
                cwd=directory,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
