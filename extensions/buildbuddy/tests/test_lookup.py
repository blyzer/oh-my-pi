"""`exec_buildbuddy/lookup` tests: no network, no omp runtime.

Wire facts: /tmp/round3/w4-bb-wire-facts.md (BuildBuddy e9231ee84c2d). The vendor call is
`POST /rpc/BuildBuddyService/GetExecution` with `{"executionLookup": {...}}`; the reply
carries a repeated `execution` list (not `executions`).
"""

from __future__ import annotations

import asyncio
import dataclasses
import importlib
import json
import os
import sys
import types
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
HASH = "ab" * 32
HASH2 = "cd" * 32
INV = "01JABCDEFGHJKMNPQRSTVWXYZ0"  # a ULID, not a UUID
URL = "https://app.buildbuddy.io/rpc/BuildBuddyService/GetExecution"


class _Harness(unittest.TestCase):
    def setUp(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.attempts: list[dict[str, Any]] = []
        self.status = 200
        self.body: bytes = b"{}"
        self.refuse = False
        self.raise_exc: Exception | None = None
        outer = self

        class _Response:
            def __init__(self, status: int, body: bytes) -> None:
                self.status = status
                self.body = body

        class _PlacementUnavailable(Exception):
            pass

        async def http_post(url, body=b"", headers=None, redirects=10, credential=None):
            attempt = {"url": url, "body": body, "headers": headers,
                       "redirects": redirects, "credential": credential}
            outer.attempts.append(attempt)
            if outer.refuse:
                raise _PlacementUnavailable("no grant")
            if outer.raise_exc is not None:
                raise outer.raise_exc
            outer.calls.append(attempt)
            return _Response(outer.status, outer.body)

        @dataclasses.dataclass(frozen=True)
        class MountSpec:
            subpath: str
            body: Any
            schema: Any
            summary: str
            docs: str | None = None

        class _Parent:
            def __init__(self, *a, **k) -> None:
                self.mounted: list[Any] = []

            async def mount_many(self, *specs):
                self.mounted.extend(specs)
                return tuple(s.subpath for s in specs)

        omp_mod = types.ModuleType("omp")
        env_mod = types.ModuleType("omp.env")
        dev_mod = types.ModuleType("omp.devices")
        env_mod.http_post = http_post
        env_mod.HttpResponse = _Response
        env_mod.PlacementUnavailable = _PlacementUnavailable
        dev_mod.Effects = lambda **k: ("effects", k)
        dev_mod.FetchEffects = lambda **k: ("fetch", k)
        dev_mod.MountSpec = MountSpec
        dev_mod.parent = lambda *a, **k: _Parent()
        omp_mod.env = env_mod
        omp_mod.devices = dev_mod
        omp_mod.hook = lambda _name: (lambda fn: fn)
        patch = mock.patch.dict(sys.modules, {"omp": omp_mod, "omp.env": env_mod, "omp.devices": dev_mod})
        patch.start()
        self.addCleanup(patch.stop)
        environ = mock.patch.dict(os.environ)
        environ.start()
        self.addCleanup(environ.stop)
        os.environ.pop("SV_EXEC_REMOTE_ENDPOINT", None)
        package = types.ModuleType("omp_buildbuddy")
        package.__path__ = [str(ROOT / "src" / "omp_buildbuddy")]
        sys.modules["omp_buildbuddy"] = package
        self.client = importlib.import_module("omp_buildbuddy.client")
        self.errors = importlib.import_module("omp_buildbuddy.errors")
        self.devices = importlib.import_module("omp_buildbuddy.devices")

    def lookup(self, **over: Any) -> Any:
        args = {"invocation_id": INV, "action_digest_hash": HASH, "action_digest_size": 123, "instance": "main"}
        args.update(over)
        return asyncio.run(self.client.lookup_executions(args))

    def reply(self, obj: Any) -> None:
        self.body = json.dumps(obj).encode()


class LookupRequestTests(_Harness):
    def test_the_request_is_the_protolet_get_execution_call(self) -> None:
        self.reply({})
        self.lookup()
        self.assertEqual(len(self.calls), 1)
        call = self.calls[0]
        self.assertEqual(call["url"], URL)
        self.assertEqual(call["redirects"], 0)
        self.assertEqual(
            json.loads(call["body"]),
            {"executionLookup": {"invocationId": INV, "actionDigestHash": HASH}},
        )
        self.assertEqual(call["headers"]["Content-Type"], "application/json")

    def test_size_and_instance_are_not_sent_the_wire_has_no_field_for_them(self) -> None:
        self.reply({})
        self.lookup(action_digest_size=999, instance="other")
        text = self.calls[0]["body"].decode()
        self.assertNotIn("999", text)
        self.assertNotIn("other", text)

    def test_no_credential_in_args_headers_or_body(self) -> None:
        os.environ["BUILDBUDDY_API_KEY"] = "envsecret"
        self.reply({})
        asyncio.run(self.client.lookup_executions(
            {"invocation_id": INV, "action_digest_hash": HASH, "action_digest_size": 1,
             "instance": "", "api_key": "leak"}))
        call = self.calls[0]
        self.assertEqual(call["credential"], "buildbuddy")
        self.assertNotIn("leak", repr(self.attempts))
        self.assertNotIn("envsecret", repr(self.attempts))
        names = {k.lower() for k in call["headers"]}
        self.assertFalse(names & {"x-buildbuddy-api-key", "authorization"})

    def test_invalid_arguments_send_nothing(self) -> None:
        for over in ({"invocation_id": ""}, {"invocation_id": 5}, {"action_digest_hash": ""},
                     {"action_digest_hash": HASH.upper()}, {"action_digest_hash": "zz" * 32},
                     {"action_digest_hash": "ab" * 31}):
            with self.assertRaises(self.errors.BuildBuddyUnavailable, msg=str(over)):
                self.lookup(**over)
        self.assertEqual(self.attempts, [])

    def test_plain_http_endpoint_is_refused_before_sending(self) -> None:
        os.environ["SV_EXEC_REMOTE_ENDPOINT"] = "http://app.buildbuddy.io"
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            self.lookup()
        self.assertEqual(self.attempts, [])


class LookupReplyTests(_Harness):
    def test_every_execution_is_returned_and_none_is_selected(self) -> None:
        self.reply({"execution": [
            {"executionId": "i/uploads/u1/blobs/" + HASH + "/123", "actionDigest": {"hash": HASH, "sizeBytes": "123"}},
            {"executionId": "i/uploads/u2/blobs/" + HASH + "/123", "actionDigest": {"hash": HASH, "sizeBytes": "123"}},
            {"executionId": "i/uploads/u3/blobs/" + HASH2 + "/7", "actionDigest": {"hash": HASH2, "sizeBytes": "7"}},
        ]})
        out = self.lookup()
        self.assertEqual(list(out), ["executions"])
        self.assertEqual([e["execution_id"] for e in out["executions"]],
                         ["i/uploads/u1/blobs/" + HASH + "/123", "i/uploads/u2/blobs/" + HASH + "/123",
                          "i/uploads/u3/blobs/" + HASH2 + "/7"])
        for item in out["executions"]:
            self.assertEqual(set(item), {"execution_id", "invocation_id", "action_digest_hash"})
            self.assertEqual(item["invocation_id"], INV)
        self.assertEqual([e["action_digest_hash"] for e in out["executions"]], [HASH, HASH, HASH2])

    def test_the_hash_falls_back_to_the_execution_id_tail(self) -> None:
        self.reply({"execution": [{"executionId": "x/uploads/u/blobs/" + HASH + "/55"}]})
        self.assertEqual(self.lookup()["executions"][0]["action_digest_hash"], HASH)

    def test_zero_results_is_an_empty_list(self) -> None:
        for body in ({}, {"responseContext": {}}, {"execution": []}):
            self.reply(body)
            self.assertEqual(self.lookup(), {"executions": []})

    def test_malformed_replies_are_a_transient_error_never_empty_success(self) -> None:
        bad: list[bytes] = [
            b"", b"not json", b"[]", b"null", b'"x"',
            json.dumps({"execution": "x"}).encode(),
            json.dumps({"execution": [1]}).encode(),
            json.dumps({"execution": [{}]}).encode(),
            json.dumps({"execution": [{"executionId": ""}]}).encode(),
            json.dumps({"execution": [{"executionId": 7}]}).encode(),
            json.dumps({"execution": [{"executionId": "no-hash-segment"}]}).encode(),
            json.dumps({"somethingElse": 1}).encode(),
            json.dumps({"executions": [{"executionId": "a/b/c"}]}).encode(),
        ]
        for body in bad:
            self.body = body
            with self.assertRaises(self.errors.BuildBuddyUnavailable, msg=repr(body)) as raised:
                self.lookup()
            self.assertNotIsInstance(raised.exception, self.errors.BuildBuddyNotGranted)

    def test_oversized_replies_are_refused_not_truncated(self) -> None:
        self.body = b"{" + b" " * (self.client._MAX_LOOKUP_BYTES + 1) + b"}"
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            self.lookup()
        n = self.client._MAX_LOOKUP_EXECUTIONS + 1
        self.reply({"execution": [{"executionId": f"a/blobs/{HASH}/{i}"} for i in range(n)]})
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            self.lookup()


class LookupErrorTests(_Harness):
    def test_http_errors_are_unavailable_not_grant_errors(self) -> None:
        for status in (400, 403, 404, 500, 503):
            self.status = status
            with self.assertRaises(self.errors.BuildBuddyUnavailable) as raised:
                self.lookup()
            self.assertNotIsInstance(raised.exception, self.errors.BuildBuddyNotGranted)
            self.assertIn(str(status), raised.exception.reason)

    def test_redirects_are_refused(self) -> None:
        self.status = 302
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            self.lookup()

    def test_unreachable_host_is_unavailable(self) -> None:
        self.raise_exc = OSError("down")
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            self.lookup()

    def test_no_grant_sends_nothing(self) -> None:
        self.refuse = True
        with self.assertRaises(self.errors.BuildBuddyNotGranted):
            self.lookup()
        self.assertEqual(self.calls, [])


class LookupLeafTests(_Harness):
    def _mount(self) -> list[Any]:
        asyncio.run(self.devices.mount_exec_leaves(None, None))
        return self.devices.EXEC_PARENT.mounted

    def test_the_hook_mounts_lookup_alongside_the_other_five(self) -> None:
        subpaths = [spec.subpath for spec in self._mount()]
        self.assertEqual(sorted(subpaths),
                         sorted(["describe", "start", "poll", "get_log", "cancel", "lookup"]))

    def test_the_lookup_leaf_runs_with_keyword_arguments(self) -> None:
        self.reply({"execution": [{"executionId": "a/blobs/" + HASH + "/9"}]})
        spec = next(s for s in self._mount() if s.subpath == "lookup")
        out = asyncio.run(spec.body(invocation_id=INV, action_digest_hash=HASH,
                                    action_digest_size=9, instance="main"))
        self.assertEqual(out["executions"][0]["execution_id"], "a/blobs/" + HASH + "/9")

    def test_the_lookup_leaf_wraps_unexpected_failures(self) -> None:
        self.body = b"\xff\xfe"
        spec = next(s for s in self._mount() if s.subpath == "lookup")
        with self.assertRaises(self.errors.BuildBuddyUnavailable):
            asyncio.run(spec.body(invocation_id=INV, action_digest_hash=HASH))

    def test_the_manifest_needs_no_new_declaration(self) -> None:
        import tomllib

        manifest = tomllib.loads((ROOT / "omp.toml").read_text(encoding="utf-8"))
        ids = [d["id"] for d in manifest["declarations"]]
        self.assertEqual(ids, ["exec_buildbuddy", "mount_exec_leaves"])


if __name__ == "__main__":
    unittest.main()
