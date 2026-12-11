"""Test support: a stand-in for the native omp module, loopback transports, and paths.

Nothing here reaches a network other than 127.0.0.1. The omp stand-in is needed
only by devices.py; the protocol modules never import omp.
"""

from __future__ import annotations

import asyncio
import http.client
import sys
import types
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(Path(__file__).resolve().parent))


def _install_omp_stub() -> None:
    omp = types.ModuleType("omp")
    devices = types.ModuleType("omp.devices")
    env = types.ModuleType("omp.env")

    class Effects:
        def __init__(self, **kwargs):
            self.kwargs = kwargs

    class FetchEffects:
        def __init__(self, credentials: bool = False):
            self.credentials = credentials

    class MountSpec:
        def __init__(self, **kwargs):
            self.__dict__.update(kwargs)

    class Parent:
        def __init__(self, name, **kwargs):
            self.name = name
            self.kwargs = kwargs
            self.mounted = ()

        async def mount_many(self, *specs):
            self.mounted = specs

    class PlacementUnavailable(Exception):
        pass

    async def _no_egress(*args, **kwargs):
        raise RuntimeError("tests must install an egress double before use")

    devices.Effects = Effects
    devices.FetchEffects = FetchEffects
    devices.MountSpec = MountSpec
    devices.parent = lambda name, **kwargs: Parent(name, **kwargs)
    env.PlacementUnavailable = PlacementUnavailable
    env.http_get = _no_egress
    env.http_post = _no_egress
    env.http_put = _no_egress
    omp.devices = devices
    omp.env = env
    omp.hook = lambda event: (lambda fn: fn)
    omp.ExtensionActivateEvent = object
    omp.Context = object
    sys.modules.update({"omp": omp, "omp.devices": devices, "omp.env": env})


_install_omp_stub()


async def no_sleep(_seconds: float) -> None:
    return None


def loopback_transport(api_key: str | None = None, record: list | None = None):
    """A transport that sends real HTTP to loopback. api_key simulates the host placing a credential."""

    def _send(method, url, headers, body, control):
        parts = urlsplit(url)
        if parts.hostname != "127.0.0.1":
            raise RuntimeError("tests must stay on loopback")
        if record is not None:
            record.append((method, url, dict(headers), control))
        sent = dict(headers)
        if control and api_key is not None:
            sent["X-API-Key"] = api_key
        conn = http.client.HTTPConnection(parts.hostname, parts.port, timeout=60)
        try:
            target = parts.path + (f"?{parts.query}" if parts.query else "")
            conn.request(method, target, body=body if method != "GET" else None, headers=sent)
            reply = conn.getresponse()
            return reply.status, dict(reply.getheaders()), reply.read()
        finally:
            conn.close()

    async def transport(method, url, headers, body, control):
        return await asyncio.to_thread(_send, method, url, headers, body, control)

    return transport


def install_egress(api_key: str | None = None) -> None:
    """Route omp.env HTTP to loopback, as the host's egress does in production."""
    send = loopback_transport(api_key)

    def make(method: str):
        async def call(url, *, headers=None, body=b"", redirects=0, timeout=None, credential=None):
            status, reply_headers, data = await send(
                method, url, dict(headers or {}), body, credential is not None
            )
            return SimpleNamespace(status=status, headers=reply_headers, body=data, final_url=url)

        return call

    env = sys.modules["omp.env"]
    env.http_get = make("GET")
    env.http_post = make("POST")
    env.http_put = make("PUT")
