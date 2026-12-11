"""Client tests against the loopback fake: create, envd process, files, framing and errors."""

from __future__ import annotations

import shutil
import socket
import tempfile
import unittest
from pathlib import Path

import support  # noqa: F401  installs the omp stand-in and the import paths
from fake_e2b import FakeE2B
from omp_e2b import client as c
from omp_e2b.errors import E2BError
from support import loopback_transport, no_sleep


class ClientCase(unittest.IsolatedAsyncioTestCase):
    api_key: str | None = "k-test"

    async def asyncSetUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="e2b-client-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fake = FakeE2B(self.tmp, api_key=self.api_key).start()
        self.addCleanup(self.fake.close)
        self.seen: list = []
        self.client = self.make_client()

    def make_client(self, *, transport=None, **overrides) -> c.E2BClient:
        options = {
            "api_url": self.fake.url,
            "sandbox_url": self.fake.url,
            "transport": transport or loopback_transport(api_key="k-test", record=self.seen),
            "retries": 3,
            "backoff_s": 0,
            "sleep": no_sleep,
        }
        options.update(overrides)
        return c.E2BClient(**options)

    async def sandbox(self) -> c.Sandbox:
        return await self.client.create_sandbox(template="tpl-ok", timeout_s=90, key="omp-0123456789abcdef")


class CreateTests(ClientCase):
    async def test_create_asks_for_no_internet_and_no_pause(self) -> None:
        sandbox = await self.sandbox()
        body = self.fake.created[-1]
        self.assertTrue(sandbox.sandbox_id.startswith("sb-"))
        self.assertIs(body["allow_internet_access"], False)
        self.assertIs(body["autoPause"], False)
        self.assertNotIn("secure", body)
        self.assertNotIn("pauseMode", body)
        self.assertEqual(body["timeout"], 90)
        self.assertNotIn(sandbox.access_token, repr(sandbox))

    async def test_client_never_sends_an_api_key_itself(self) -> None:
        client = self.make_client(transport=loopback_transport(api_key=None, record=self.seen))
        with self.assertRaises(E2BError) as caught:
            await client.create_sandbox(template="tpl-ok", timeout_s=90, key="omp-0123456789abcdef")
        self.assertEqual(caught.exception.kind, "auth")
        for _method, _url, headers, _control in self.seen:
            self.assertNotIn("x-api-key", {name.lower() for name in headers})

    async def test_wrong_key_is_auth(self) -> None:
        client = self.make_client(transport=loopback_transport(api_key="wrong", record=self.seen))
        with self.assertRaises(E2BError) as caught:
            await client.create_sandbox(template="tpl-ok", timeout_s=90, key="omp-0123456789abcdef")
        self.assertEqual(caught.exception.kind, "auth")

    async def test_unknown_template_is_template_error(self) -> None:
        with self.assertRaises(E2BError) as caught:
            await self.client.create_sandbox(template="nope", timeout_s=90, key="omp-0123456789abcdef")
        self.assertEqual(caught.exception.kind, "template")

    async def test_malformed_key_is_refused_before_any_request(self) -> None:
        with self.assertRaises(E2BError) as caught:
            await self.client.create_sandbox(template="tpl-ok", timeout_s=90, key="Bad_Key")
        self.assertEqual(caught.exception.kind, "invalid")
        self.assertEqual(self.fake.count("create"), 0)

    async def test_rate_limit_is_retried_then_succeeds(self) -> None:
        self.fake.fault("create", 429, 429)
        sandbox = await self.sandbox()
        self.assertTrue(sandbox.sandbox_id)
        self.assertEqual(self.fake.count("create"), 3)

    async def test_persistent_unavailable_raises_after_retries(self) -> None:
        self.fake.fault("create", 503, 503, 503, 503)
        with self.assertRaises(E2BError) as caught:
            await self.sandbox()
        self.assertEqual(caught.exception.kind, "unavailable")
        self.assertEqual(self.fake.count("create"), 4)


class EnvdTests(ClientCase):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.sb = await self.sandbox()

    async def test_process_exit_code_is_returned(self) -> None:
        code = await self.client.run_process(self.sb, cmd="/bin/bash", args=["-c", "exit 7"])
        self.assertEqual(code, 7)

    async def test_process_start_is_never_retried(self) -> None:
        self.fake.fault("start", 500)
        with self.assertRaises(E2BError) as caught:
            await self.client.run_process(self.sb, cmd="/bin/bash", args=["-c", "true"])
        self.assertEqual(caught.exception.kind, "unavailable")
        self.assertEqual(self.fake.count("start"), 1)

    async def test_bad_access_token_is_auth_and_hides_the_token(self) -> None:
        forged = c.Sandbox(self.sb.sandbox_id, "forged-token", None)
        with self.assertRaises(E2BError) as caught:
            await self.client.run_process(forged, cmd="/bin/bash", args=["-c", "true"])
        self.assertEqual(caught.exception.kind, "auth")
        self.assertNotIn("forged-token", str(caught.exception))

    async def test_file_round_trip_and_missing_file(self) -> None:
        path = str(Path(self.tmp, "x", "y.txt"))
        await self.client.write_file(self.sb, path, b"hello")
        self.assertEqual(await self.client.read_file(self.sb, path), b"hello")
        self.assertIsNone(await self.client.read_file(self.sb, path + ".missing"))

    async def test_range_read_returns_the_suffix_and_416_is_empty(self) -> None:
        path = str(Path(self.tmp, "range.bin"))
        await self.client.write_file(self.sb, path, b"abcdef")
        self.assertEqual(await self.client.read_file(self.sb, path, offset=2), b"cdef")
        self.assertEqual(await self.client.read_file(self.sb, path, offset=6), b"")

    async def test_a_server_that_ignores_range_is_sliced_client_side(self) -> None:
        path = str(Path(self.tmp, "ignored.bin"))
        await self.client.write_file(self.sb, path, b"abcdef")
        self.fake.ignore_range = True
        self.assertEqual(await self.client.read_file(self.sb, path, offset=2), b"cdef")

    async def test_files_outside_the_root_are_not_found(self) -> None:
        self.assertIsNone(await self.client.read_file(self.sb, "/etc/hosts"))

    async def test_refused_connection_is_unavailable(self) -> None:
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        client = self.make_client(
            sandbox_url=f"http://127.0.0.1:{port}",
            transport=loopback_transport(api_key=None),
            retries=0,
        )
        with self.assertRaises(E2BError) as caught:
            await client.read_file(self.sb, "/tmp/none")
        self.assertEqual(caught.exception.kind, "unavailable")


class FramingTests(unittest.TestCase):
    def test_frames_round_trip(self) -> None:
        data = c.frame(0, b"ab") + c.frame(2, b"{}")
        self.assertEqual(c.decode_frames(data), [(0, b"ab"), (2, b"{}")])

    def test_truncated_envelope_is_protocol(self) -> None:
        with self.assertRaises(E2BError) as caught:
            c.decode_frames(b"\x00\x00\x00\x00\x09ab")
        self.assertEqual(caught.exception.kind, "protocol")

    def test_end_stream_error_maps_by_code_not_message(self) -> None:
        end = b'{"event":{"end":{"exitCode":0,"exited":true,"error":null}}}'
        data = c.frame(0, end) + c.frame(2, b'{"error":{"code":"resource_exhausted","message":"secret text"}}')
        with self.assertRaises(E2BError) as caught:
            c.exit_from_stream(data)
        self.assertEqual(caught.exception.kind, "rate_limited")
        self.assertNotIn("secret text", str(caught.exception))

    def test_stream_without_an_end_event_is_protocol(self) -> None:
        with self.assertRaises(E2BError) as caught:
            c.exit_from_stream(c.frame(0, b'{"event":{"start":{"pid":1}}}') + c.frame(2, b"{}"))
        self.assertEqual(caught.exception.kind, "protocol")

    def test_end_event_error_is_a_process_failure_and_hides_its_text(self) -> None:
        data = c.frame(0, b'{"event":{"end":{"exitCode":0,"exited":true,"error":"boom detail"}}}')
        with self.assertRaises(E2BError) as caught:
            c.exit_from_stream(data)
        self.assertEqual(caught.exception.kind, "process")
        self.assertNotIn("boom", str(caught.exception))

    def test_exit_code_must_be_an_integer(self) -> None:
        data = c.frame(0, b'{"event":{"end":{"exitCode":"3","exited":true}}}')
        with self.assertRaises(E2BError) as caught:
            c.exit_from_stream(data)
        self.assertEqual(caught.exception.kind, "protocol")

    def test_http_error_never_carries_the_body(self) -> None:
        error = c.http_error(500, b'{"error_code":"x y","message":"secret-token"}')
        self.assertEqual(error.kind, "unavailable")
        self.assertNotIn("secret-token", str(error))


if __name__ == "__main__":
    unittest.main()
