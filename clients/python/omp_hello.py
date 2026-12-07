"""Gateway Hello handshake for the generated omp client (ADR 0083 S3).

Mirrors `crates/rpc/src/hello.rs`: the client aborts when the gateway's
schema_rev is older than the client's, and refuses when the client's revision
is below the gateway's min_schema_rev. Capabilities are returned, not assumed:
a caller uses an optional surface only when both sides advertise it (contract
text in gateway.proto).

The generated modules live in `omp_client`, built by
`scripts/gen-python-client.py`. Interpreter: CPython 3.14t.
"""

from __future__ import annotations

import re
from pathlib import Path

from grpclib.client import Channel

from omp_client.gateway.v1 import gateway_pb2
from omp_client.gateway.v1.gateway_grpc import GatewayStub

# Must equal omp_proto::SCHEMA_REV; tests/test_omp_hello.py checks it against
# crates/proto/src/lib.rs so the two cannot drift silently.
CLIENT_SCHEMA_REV = 31
CLIENT_NAME = "omp-py"


class HandshakeError(Exception):
    """The gateway's answer is not one this client may use."""


class SchemaTooOld(HandshakeError):
    def __init__(self, server: int, client: int) -> None:
        super().__init__(f"gateway schema_rev {server} is older than client schema_rev {client}")
        self.server = server
        self.client = client


class SchemaUnsupported(HandshakeError):
    def __init__(self, server_min: int, client: int) -> None:
        super().__init__(f"gateway requires schema_rev >= {server_min}; client is {client}")
        self.server_min = server_min
        self.client = client


def check(response: gateway_pb2.HelloResponse, client_rev: int = CLIENT_SCHEMA_REV) -> None:
    """Raise HandshakeError when the response refuses this client."""
    if response.schema_rev < client_rev:
        raise SchemaTooOld(response.schema_rev, client_rev)
    if client_rev < response.min_schema_rev:
        raise SchemaUnsupported(response.min_schema_rev, client_rev)


async def hello(
    socket_path: str | Path,
    *,
    capabilities: tuple[str, ...] = (),
    client_rev: int = CLIENT_SCHEMA_REV,
) -> gateway_pb2.HelloResponse:
    """Dial the gateway's Unix socket, run Hello, and return its answer if acceptable."""
    channel = Channel(path=str(socket_path))
    try:
        stub = GatewayStub(channel)
        response = await stub.Hello(
            gateway_pb2.HelloRequest(
                client=CLIENT_NAME,
                schema_rev=client_rev,
                capabilities=list(capabilities),
            )
        )
    finally:
        channel.close()
    check(response, client_rev)
    return response


def rust_schema_rev(repo: Path) -> int:
    """SCHEMA_REV as declared in crates/proto/src/lib.rs."""
    text = (repo / "crates/proto/src/lib.rs").read_text(encoding="utf-8")
    match = re.search(r"pub const SCHEMA_REV: u32 = (\d+);", text)
    if match is None:
        raise RuntimeError("SCHEMA_REV is not declared in crates/proto/src/lib.rs")
    return int(match.group(1))
