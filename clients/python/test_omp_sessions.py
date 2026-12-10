#!/usr/bin/env python3
"""Tests for clients/python/omp_sessions.py (ADR 0083 O1, S3).

Two kinds of test live here, and the names say which:

* fake-host tests run the client against in-process fake services on Unix
  sockets. They check the client's own logic: frame order, the Welcome cursor,
  refusals, the timeout, size checks. They do NOT prove the real daemon behaves
  this way.
* real-daemon tests start `$OMP_BIN serve` (clients/python/omp_daemon.py) and run
  only when OMP_BIN names an omp built from the commit under test. Without it they
  are skipped and the output says so. Nothing here builds Rust.
* the session-socket tests (ListSessions, Attach) start a real `$OMP_BIN chat`
  (clients/python/omp_chat_host.py). SessionControl is hosted by the chat run, not by
  `omp serve`. They run only when OMP_BIN is set, like the daemon tests.

Set `OMP_DESCRIPTOR_SET` to the descriptor set written by
`cargo run -p omp-proto --example descriptor_set -- <path>` (or any descriptor
set that `scripts/gen-python-client.py` accepts).
"""

from __future__ import annotations

import asyncio
import importlib.util
import io
import json
import math
import os
import re
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE))
GENERATOR = REPO / "scripts/gen-python-client.py"

NOT_RUN_REASON = (
    "NOT RUN: set OMP_BIN to an omp binary built from this commit. None exists in this "
    "environment, and Rust builds run on BuildBuddy only (remote-build-verification)."
)


def build_client(out: Path) -> None:
    spec = importlib.util.spec_from_file_location("gen_python_client", GENERATOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.generate(Path(os.environ["OMP_DESCRIPTOR_SET"]), out)


WORK = tempfile.mkdtemp(prefix="omp-sessions-")
build_client(Path(WORK))
sys.path.insert(0, WORK)

from grpclib.client import Channel  # noqa: E402
from grpclib.const import Status  # noqa: E402
from grpclib.exceptions import GRPCError  # noqa: E402
from grpclib.server import Server  # noqa: E402
from omp_client.gateway.v1 import gateway_pb2  # noqa: E402
from omp_client.gateway.v1.gateway_grpc import GatewayBase, GatewayStub  # noqa: E402
from omp_client.session.v1 import session_pb2  # noqa: E402
from omp_client.session.v1.session_grpc import SessionControlBase, SessionControlStub  # noqa: E402

import omp_chat_host  # noqa: E402
import omp_daemon  # noqa: E402
import omp_hello  # noqa: E402
import omp_sessions  # noqa: E402

LIVE = "01HLIVE0000000000000000000"
DETACHED = "01HDETACHED0000000000000"


def event(seq: int, body: dict | bytes) -> session_pb2.AttachFrame:
    raw = body if isinstance(body, bytes) else json.dumps(body).encode()
    return session_pb2.AttachFrame(event=session_pb2.EventFrame(epoch=1, seq=seq, bytes=raw))


def append(seq: int, text: str) -> session_pb2.AttachFrame:
    return event(seq, {"kind": "stream@1", "cause": "01HCAUSE", "sid": "s1", "op": "append", "text": text})


def welcome(head_seq: int) -> session_pb2.AttachFrame:
    return session_pb2.AttachFrame(
        welcome=session_pb2.WelcomeFrame(epoch=1, head_seq=head_seq, label="demo", granted_scopes=["control"])
    )


class FakeSessionHost(SessionControlBase):
    """A session owner socket that replays scripted frames. Not the real host."""

    def __init__(
        self,
        sessions: list[session_pb2.SessionRef] | None = None,
        frames: list[session_pb2.AttachFrame] | None = None,
        accepted: bool = True,
        hold: bool = False,
    ) -> None:
        self.sessions = sessions or []
        self.frames = frames or []
        self.accepted = accepted
        self.hold = hold
        self.submitted: list[session_pb2.ControlCommand] = []

    async def ListSessions(self, stream) -> None:  # noqa: N802 (generated name)
        await stream.recv_message()
        await stream.send_message(session_pb2.SessionList(sessions=self.sessions))

    async def Attach(self, stream) -> None:  # noqa: N802
        await stream.recv_message()
        for frame in self.frames:
            await stream.send_message(frame)
        if self.hold:
            await asyncio.Event().wait()

    async def Submit(self, stream) -> None:  # noqa: N802
        self.submitted.append(await stream.recv_message())
        await stream.send_message(
            session_pb2.CommandReceipt(idempotency_key="k", accepted=self.accepted, seq=7, entry_id="01HENTRY")
        )

    async def Approve(self, stream) -> None:  # noqa: N802
        raise GRPCError(Status.UNIMPLEMENTED, "fake host")

    async def AnswerUi(self, stream) -> None:  # noqa: N802
        raise GRPCError(Status.UNIMPLEMENTED, "fake host")

    async def Open(self, stream) -> None:  # noqa: N802
        raise GRPCError(Status.UNIMPLEMENTED, "fake host")


class FakeGateway(GatewayBase):
    """A daemon socket that answers Hello. Not the real daemon."""

    async def Hello(self, stream) -> None:  # noqa: N802
        await stream.recv_message()
        await stream.send_message(
            gateway_pb2.HelloResponse(
                schema_rev=omp_hello.CLIENT_SCHEMA_REV,
                min_schema_rev=1,
                capabilities=[],
                server_version="fake",
            )
        )


def ref(session_id: str, is_live: bool, label: str = "demo") -> session_pb2.SessionRef:
    return session_pb2.SessionRef(session_id=session_id, label=label, is_live=is_live, epoch=1)


def with_stub(socket: str, scenario):
    """Run scenario(stub) against the session socket of a running host and close the channel."""

    async def driver():
        channel = Channel(path=socket)
        try:
            return await scenario(SessionControlStub(channel))
        finally:
            channel.close()

    return asyncio.run(driver())


def with_session_socket(host, scenario):
    """Serve host on a fresh Unix socket, run scenario(stub), and tear the server down."""

    async def driver():
        with tempfile.TemporaryDirectory() as directory:
            path = str(Path(directory) / "session.sock")
            server = Server([host])
            await server.start(path=path)
            channel = Channel(path=path)
            try:
                return await scenario(SessionControlStub(channel))
            finally:
                channel.close()
                server.close()
                await server.wait_closed()

    return asyncio.run(driver())


class SessionListing(unittest.TestCase):
    def test_lists_most_recent_first_and_picks_the_live_one(self) -> None:
        sessions = [ref(DETACHED, False, "old"), ref(LIVE, True, "new")]
        listed = with_session_socket(FakeSessionHost(sessions=sessions), omp_sessions.list_sessions)
        self.assertEqual([s.session_id for s in listed], [DETACHED, LIVE])
        self.assertEqual(omp_sessions.pick_session(listed).session_id, LIVE)

    def test_a_named_session_must_exist_and_be_live(self) -> None:
        sessions = [ref(DETACHED, False)]
        with self.assertRaises(omp_sessions.NoLiveSession):
            omp_sessions.pick_session(sessions, DETACHED)
        with self.assertRaises(omp_sessions.NoSuchSession):
            omp_sessions.pick_session(sessions, "01HNOPE")
        with self.assertRaises(omp_sessions.NoLiveSession):
            omp_sessions.pick_session(sessions)


class PromptStreaming(unittest.TestCase):
    def send(self, host: FakeSessionHost, **kwargs) -> omp_sessions.Reply:
        async def scenario(stub):
            return await omp_sessions.send_prompt(stub, LIVE, "hi", **kwargs)

        return with_session_socket(host, scenario)

    def test_collects_deltas_after_the_welcome_cursor_in_order(self) -> None:
        frames = [
            welcome(5),
            session_pb2.AttachFrame(snapshot_chunk=session_pb2.SnapshotChunk(epoch=1, seq=5, index=0, bytes=b"{}", final=True)),
            append(4, "before the cursor"),
            append(6, "Hel"),
            append(7, "lo"),
        ]
        seen: list[str] = []
        host = FakeSessionHost(frames=frames)
        reply = self.send(host, on_text=seen.append)
        self.assertEqual(reply.text, "Hello")
        self.assertEqual(seen, ["Hel", "lo"])
        self.assertEqual(reply.ended, "stream_closed")
        self.assertEqual(reply.receipt.entry_id, "01HENTRY")
        self.assertEqual(len(host.submitted), 1)
        self.assertEqual(host.submitted[0].prompt.text, "hi")
        self.assertTrue(host.submitted[0].idempotency_key)

    def test_only_append_text_counts(self) -> None:
        frames = [
            welcome(0),
            event(1, {"kind": "stream@1", "sid": "s1", "op": "open"}),
            event(2, {"kind": "patch@1", "data": {}}),
            append(3, "kept"),
            event(4, {"kind": "stream@1", "sid": "s1", "op": "close"}),
        ]
        self.assertEqual(self.send(FakeSessionHost(frames=frames)).text, "kept")

    def test_a_refused_prompt_is_reported(self) -> None:
        with self.assertRaises(omp_sessions.PromptRefused):
            self.send(FakeSessionHost(frames=[welcome(0)], accepted=False))

    def test_a_resync_is_reported_not_hidden(self) -> None:
        frames = [welcome(0), session_pb2.AttachFrame(resync=session_pb2.ResyncFrame(reason="lagged"))]
        with self.assertRaises(omp_sessions.ReplyIncomplete):
            self.send(FakeSessionHost(frames=frames))

    def test_a_stream_that_ends_before_welcome_is_reported(self) -> None:
        with self.assertRaises(omp_sessions.ReplyIncomplete):
            self.send(FakeSessionHost(frames=[]))

    def test_non_json_event_bytes_are_refused(self) -> None:
        frames = [welcome(0), event(1, b"not json")]
        with self.assertRaises(omp_sessions.MalformedEvent):
            self.send(FakeSessionHost(frames=frames))

    def test_timeout_returns_the_partial_reply_and_says_so(self) -> None:
        host = FakeSessionHost(frames=[welcome(0), append(1, "Hi")], hold=True)
        reply = self.send(host, timeout=0.3)
        self.assertEqual(reply.text, "Hi")
        self.assertEqual(reply.ended, "timeout")


def hello_of_size(total: int) -> gateway_pb2.HelloRequest:
    """A HelloRequest whose encoded size is exactly total bytes."""
    size = total - gateway_pb2.HelloRequest(client="").ByteSize()
    for _ in range(3):
        request = gateway_pb2.HelloRequest(client="x" * size)
        size += total - request.ByteSize()
    exact = gateway_pb2.HelloRequest(client="x" * size)
    assert exact.ByteSize() == total, (exact.ByteSize(), total)
    return exact


class Limits(unittest.TestCase):
    def test_limits_match_the_rust_sources(self) -> None:
        def rust_const(path: str, name: str) -> int:
            text = (REPO / path).read_text(encoding="utf-8")
            match = re.search(rf"const {name}: usize = ([^;]+);", text)
            if match is None:
                self.fail(f"{name} is not declared in {path}")
            return math.prod(int(part) for part in match.group(1).split("*"))

        self.assertEqual(
            omp_sessions.DAEMON_MESSAGE_MAX_BYTES,
            rust_const("crates/proto/src/bounds.rs", "FRAME_MAX_BYTES"),
        )
        self.assertEqual(
            omp_sessions.SESSION_MESSAGE_MAX_BYTES,
            rust_const("crates/driver/src/session_wire.rs", "CONTROL_MESSAGE_MAX_BYTES"),
        )
        daemon = (REPO / "crates/app/src/daemon.rs").read_text(encoding="utf-8")
        self.assertRegex(daemon, r"const RPC_MESSAGE_MAX_BYTES: usize = omp_proto::bounds::FRAME_MAX_BYTES;")

    def test_py_client_respects_64_mib_limit(self) -> None:
        """Client side only: a 64 MiB message is refused before it is sent, and one at the limit passes."""
        limit = omp_sessions.DAEMON_MESSAGE_MAX_BYTES
        omp_sessions.check_size(hello_of_size(limit), limit)
        with self.assertRaises(omp_sessions.MessageTooLarge):
            omp_sessions.check_size(hello_of_size(limit + 1), limit)

    def test_an_oversized_prompt_is_refused_before_anything_is_sent(self) -> None:
        host = FakeSessionHost(frames=[welcome(0)])
        prompt = "x" * (omp_sessions.SESSION_MESSAGE_MAX_BYTES + 1)

        async def scenario(stub):
            return await omp_sessions.send_prompt(stub, LIVE, prompt)

        with self.assertRaises(omp_sessions.MessageTooLarge):
            with_session_socket(host, scenario)
        self.assertEqual(host.submitted, [])


class CommandLine(unittest.TestCase):
    def test_lists_then_streams_over_both_sockets(self) -> None:
        sessions = [ref(LIVE, True, "demo")]
        host = FakeSessionHost(sessions=sessions, frames=[welcome(0), append(1, "ok")])

        async def scenario():
            with tempfile.TemporaryDirectory() as directory:
                daemon = str(Path(directory) / "daemon.sock")
                session = str(Path(directory) / "session.sock")
                gateway_server = Server([FakeGateway()])
                session_server = Server([host])
                await gateway_server.start(path=daemon)
                await session_server.start(path=session)
                out = io.StringIO()
                err = io.StringIO()
                try:
                    await omp_sessions.run(daemon, session, "hi", out=out, err=err)
                finally:
                    session_server.close()
                    gateway_server.close()
                    await session_server.wait_closed()
                    await gateway_server.wait_closed()
                return out.getvalue(), err.getvalue()

        out, err = asyncio.run(scenario())
        self.assertIn("schema_rev", out.splitlines()[0])
        self.assertIn(f"{LIVE}\tlive\tdemo", out)
        self.assertTrue(out.endswith("ok\n"), out)
        self.assertEqual(err, "")


RUN_DAEMON = omp_daemon.binary()
needs_binary = unittest.skipUnless(RUN_DAEMON, NOT_RUN_REASON)
# The prompt test needs a scripted provider inside the chat host (ADR 0069 Deferred 7). The
# owner's S3b gate names ListSessions and Attach only, so this one stays skipped.
PROMPT_REASON = (
    "BLOCKED: a prompt needs a scripted provider inside the chat host (ADR 0069 Deferred 7). "
    "Not in the S3b gate (ListSessions and Attach only)."
)
needs_scripted_provider = unittest.skip(PROMPT_REASON)


class RealDaemon(unittest.TestCase):
    """Tests against a real `omp serve` process named by OMP_BIN."""

    @needs_binary
    def test_py_client_hello_equal_rev_on_real_daemon(self) -> None:
        with omp_daemon.serve(RUN_DAEMON) as daemon:
            response = asyncio.run(omp_hello.hello(daemon.socket))
        self.assertEqual(response.schema_rev, omp_hello.CLIENT_SCHEMA_REV)

    @needs_binary
    def test_real_daemon_refuses_over_64_mib(self) -> None:
        """The daemon refuses one message over FRAME_MAX_BYTES (tonic: OUT_OF_RANGE).

        The request goes straight to the stub: the client-side check would refuse it
        before the daemon saw it, and this test is about the daemon.
        """
        request = hello_of_size(omp_sessions.DAEMON_MESSAGE_MAX_BYTES + 1)

        async def call(socket: str) -> None:
            channel = Channel(path=socket)
            try:
                await GatewayStub(channel).Hello(request)
            finally:
                channel.close()

        with omp_daemon.serve(RUN_DAEMON) as daemon:
            with self.assertRaises(GRPCError) as caught:
                asyncio.run(call(daemon.socket))
        self.assertIn(caught.exception.status, {Status.OUT_OF_RANGE, Status.RESOURCE_EXHAUSTED})

    @needs_binary
    def test_real_session_list_over_owner_socket(self) -> None:
        """Unary ListSessions on <data_dir>/run/session.sock of a running chat host."""
        with omp_chat_host.start(RUN_DAEMON) as host:
            sessions = with_stub(host.session_socket, omp_sessions.list_sessions)
        live = [session for session in sessions if session.is_live]
        self.assertEqual(len(live), 1, f"expected one live session, got {sessions}")
        self.assertEqual(live[0].project_root, host.project)

    @needs_binary
    def test_real_session_attach_sends_welcome(self) -> None:
        """Attach on the live session returns a Welcome frame; its cursor is the head sequence."""
        with omp_chat_host.start(RUN_DAEMON) as host:

            async def attach(stub: SessionControlStub) -> tuple[str, int]:
                live = omp_sessions.pick_session(await omp_sessions.list_sessions(stub))
                async with stub.Attach.open() as stream:
                    await stream.send_message(
                        session_pb2.AttachRequest(session_id=live.session_id), end=True
                    )
                    cursor = await omp_sessions._await_welcome(stream)
                    # The host keeps the stream open. Reset it (RST_STREAM) instead of
                    # waiting for trailers, which only come when the stream ends.
                    await stream.cancel()
                return live.session_id, cursor

            session_id, cursor = with_stub(host.session_socket, attach)
        self.assertTrue(session_id)
        self.assertGreaterEqual(cursor, 0)

    @needs_scripted_provider
    def test_real_session_prompt_streams_on_real_host(self) -> None:
        """A prompt on a live session streams append deltas and ends on a closed stream."""


if __name__ == "__main__":
    unittest.main()
