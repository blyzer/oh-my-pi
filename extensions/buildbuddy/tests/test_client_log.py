"""GetLog page parsing against a real BuildBuddy response (no network).

The fixture is the `GetLog` reply for invocation efe3450a-c2d2-4435-8e7a-351f6cc7f0fb
(the ADR 0081 S3 `echo` job), read on 2026-12-09 with the production endpoint.
"""

from __future__ import annotations

import asyncio
import importlib
import importlib.machinery
import sys
import types
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))

client = None  # set by setUpModule


def _stub_host_modules() -> dict[str, types.ModuleType]:
    """The `omp` host module exists only inside the native host. The package
    imports it, `omp.env` and `omp.devices` at load time; these tests stub the
    network path, so the stubs only need the names that load reads."""

    def module(name: str) -> types.ModuleType:
        mod = types.ModuleType(name)
        mod.__spec__ = importlib.machinery.ModuleSpec(name, None, is_package=name == "omp")
        return mod

    omp = module("omp")
    env = module("omp.env")
    devices = module("omp.devices")
    env.HttpResponse = type("HttpResponse", (), {})
    env.PlacementUnavailable = type("PlacementUnavailable", (Exception,), {})
    devices.parent = mock.MagicMock(name="omp.devices.parent")
    devices.Effects = devices.FetchEffects = devices.MountSpec = mock.MagicMock(name="omp.devices")
    omp.env = env
    omp.devices = devices
    omp.hook = mock.MagicMock(name="omp.hook")
    return {"omp": omp, "omp.env": env, "omp.devices": devices}


_host = mock.patch.dict(sys.modules, _stub_host_modules())


def setUpModule() -> None:
    # patch.dict restores sys.modules on tearDownModule, so this module's
    # imports (and the client bound to these stubs) do not leak into other
    # test modules that load the same package with their own stubs.
    global client
    _host.start()
    client = importlib.import_module("omp_buildbuddy.client")


def tearDownModule() -> None:
    _host.stop()


INVOCATION = "efe3450a-c2d2-4435-8e7a-351f6cc7f0fb"
REAL_GETLOG = {
    "log": {"contents": "Streaming remote runner logs to: https://app.buildbuddy.io/invocation/efe3450a-c2d2-4435-8e7a-351f6cc7f0fb\n\x1b[90m2026-12-09 02:21:03.517 UTC \x1b[32m$ \x1b[m'echo' 'omp-adr0081-s3-live-ok'\nomp-adr0081-s3-live-ok\n\x1b[90m2026-12-09 02:21:03.533 UTC (command exited with code 0)\n\n2026-12-09 02:21:03.533 UTC \x1b[mUploading artifacts from /home/buildbuddy/workspace/artifacts/command-0\n\x1b[90m2026-12-09 02:21:03.534 UTC \x1b[mUploaded 0 artifacts\n\n\x1b[90mRemote run completed at 2026-12-09 02:21:03.534 UTC"},
    "nextPageToken": '0001',
}


class LogPageTests(unittest.TestCase):
    def test_reads_the_real_contents_and_token(self) -> None:
        output, token = client._log_page(REAL_GETLOG)
        self.assertIn("omp-adr0081-s3-live-ok", output)
        self.assertIn("(command exited with code 0)", output)
        self.assertEqual(output, REAL_GETLOG["log"]["contents"])
        self.assertEqual(token, '0001')

    def test_missing_or_malformed_log_is_empty(self) -> None:
        self.assertEqual(client._log_page({}), ("", ""))
        self.assertEqual(client._log_page({"log": "text"}), ("", ""))
        self.assertEqual(client._log_page({"log": {"contents": None}}), ("", ""))


class GetLogTests(unittest.TestCase):
    def test_get_log_returns_the_log_text_from_the_real_shape(self) -> None:
        with mock.patch.object(client, "_request", mock.AsyncMock(return_value=REAL_GETLOG)):
            result = asyncio.run(client.get_log(INVOCATION))
        self.assertIn("omp-adr0081-s3-live-ok", result["output"])
        self.assertEqual(result["nextCursor"], REAL_GETLOG["nextPageToken"])

    def test_get_log_sends_the_selector_and_cursor(self) -> None:
        request = mock.AsyncMock(return_value={})
        with mock.patch.object(client, "_request", request):
            asyncio.run(client.get_log(INVOCATION, cursor="0002"))
        request.assert_awaited_once_with(
            "GetLog",
            payload={"selector": {"invocation_id": INVOCATION}, "page_token": "0002"},
        )

    def test_get_log_without_cursor_omits_page_token(self) -> None:
        request = mock.AsyncMock(return_value={})
        with mock.patch.object(client, "_request", request):
            asyncio.run(client.get_log(INVOCATION))
        request.assert_awaited_once_with(
            "GetLog", payload={"selector": {"invocation_id": INVOCATION}}
        )


if __name__ == "__main__":
    unittest.main()
