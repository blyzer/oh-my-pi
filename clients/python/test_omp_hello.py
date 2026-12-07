#!/usr/bin/env python3
"""Handshake tests against an in-process gateway on a Unix socket (ADR 0083 S3).

Set `OMP_DESCRIPTOR_SET` to the descriptor set written by
`cargo run -p omp-proto --example descriptor_set -- <path>`. The generated
`omp_client` package is built into a temporary directory first.
"""

from __future__ import annotations

import asyncio
import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))
GENERATOR = REPO / "scripts/gen-python-client.py"


def build_client(out: Path) -> None:
    spec = importlib.util.spec_from_file_location("gen_python_client", GENERATOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.generate(Path(os.environ["OMP_DESCRIPTOR_SET"]), out)


WORK = tempfile.mkdtemp(prefix="omp-hello-")
build_client(Path(WORK))
sys.path.insert(0, WORK)

from grpclib.server import Server  # noqa: E402
from omp_client.gateway.v1 import gateway_pb2  # noqa: E402
from omp_client.gateway.v1.gateway_grpc import GatewayBase  # noqa: E402

import omp_hello  # noqa: E402


class FakeGateway(GatewayBase):
    def __init__(self, schema_rev: int, min_schema_rev: int, capabilities: list[str]) -> None:
        self.answer = gateway_pb2.HelloResponse(
            schema_rev=schema_rev,
            min_schema_rev=min_schema_rev,
            capabilities=capabilities,
            server_version="test",
        )

    async def Hello(self, stream) -> None:  # noqa: N802 (generated name)
        await stream.recv_message()
        await stream.send_message(self.answer)


async def serve(gateway: FakeGateway, path: str) -> Server:
    server = Server([gateway])
    await server.start(path=path)
    return server


class Handshake(unittest.TestCase):
    def run_with(self, gateway: FakeGateway, **kwargs):
        async def scenario():
            with tempfile.TemporaryDirectory() as directory:
                path = str(Path(directory) / "gateway.sock")
                server = await serve(gateway, path)
                try:
                    return await omp_hello.hello(path, **kwargs)
                finally:
                    server.close()
                    await server.wait_closed()

        return asyncio.run(scenario())

    def test_client_revision_matches_the_rust_schema(self) -> None:
        self.assertEqual(omp_hello.CLIENT_SCHEMA_REV, omp_hello.rust_schema_rev(REPO))

    def test_equal_revision_is_accepted_and_capabilities_are_returned(self) -> None:
        rev = omp_hello.CLIENT_SCHEMA_REV
        response = self.run_with(FakeGateway(rev, 1, ["auth", "inference.native"]), capabilities=("auth",))
        self.assertEqual(response.schema_rev, rev)
        self.assertEqual(list(response.capabilities), ["auth", "inference.native"])

    def test_aborts_when_server_is_older_than_client(self) -> None:
        rev = omp_hello.CLIENT_SCHEMA_REV
        with self.assertRaises(omp_hello.SchemaTooOld) as caught:
            self.run_with(FakeGateway(rev - 1, 1, []))
        self.assertEqual((caught.exception.server, caught.exception.client), (rev - 1, rev))

    def test_refused_when_client_is_below_the_gateway_minimum(self) -> None:
        rev = omp_hello.CLIENT_SCHEMA_REV
        with self.assertRaises(omp_hello.SchemaUnsupported) as caught:
            self.run_with(FakeGateway(rev + 1, rev + 1, []))
        self.assertEqual(caught.exception.server_min, rev + 1)


if __name__ == "__main__":
    unittest.main()
