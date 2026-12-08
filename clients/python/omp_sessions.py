"""First consumer of the generated omp client (ADR 0083 O1, S3).

ADR 0083 O1 names this program as the first consumer: a small, in-repo,
out-of-process Python program. It uses the generated stubs for the D3
services only: `gateway` for the handshake, `session` for the rest. The
extension SDK is not involved (D1).

Two listeners, because the services are served on two sockets:

* the daemon socket (`omp serve --endpoint`) serves gateway, forward, inference,
  blob and auth (crates/app/src/daemon.rs, the add_service list). Hello runs
  here. SessionControl is not on it.
* the session owner socket (`<data_dir>/run/session.sock`) serves SessionControl
  only. It is hosted by the chat run (crates/app/src/chat_cmd.rs, which calls
  SessionWire::serve), not by `omp serve`, so a daemon alone has no session
  socket. It has no Gateway, so Hello cannot run on it.

grpclib enforces no message limit, so this client checks encoded sizes itself
before a call is sent: 64 MiB on the daemon (omp_proto::bounds::FRAME_MAX_BYTES)
and 16 MiB on the session socket (CONTROL_MESSAGE_MAX_BYTES). The constants are
pinned against the Rust sources by test_omp_sessions.py.

What the reply stream is, and is not: after Welcome, the attach stream carries
DOM events in canonical omp_dom JSON (crates/dom/src/wire.rs). This client
prints the text of every stream@1 append event with a sequence number above the
Welcome cursor (WelcomeFrame.head_seq, the attach-time sequence). That text is
NOT only the assistant's reply: tool arguments and thinking are append streams
too, and the client holds no DOM replica to tell them apart. The end of a turn
is not detected either (the host's turn boundary is a Turn node, which needs
that replica). The stream stops when the host closes it or when the timeout
expires, and the result says which.

Interpreter: CPython 3.14t. The generated modules live in `omp_client`, built by
scripts/gen-python-client.py.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import json
import sys
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import TextIO

from google.protobuf.message import Message
from grpclib.client import Channel
from grpclib.exceptions import GRPCError

import omp_hello
from omp_client.session.v1 import session_pb2
from omp_client.session.v1.session_grpc import SessionControlStub

# omp_proto::bounds::FRAME_MAX_BYTES (64 MiB). crates/app/src/daemon.rs
# RPC_MESSAGE_MAX_BYTES is defined as that constant.
DAEMON_MESSAGE_MAX_BYTES = 64 * 1024 * 1024
# crates/driver/src/session_wire.rs CONTROL_MESSAGE_MAX_BYTES (16 MiB).
SESSION_MESSAGE_MAX_BYTES = 16 * 1024 * 1024
DEFAULT_TIMEOUT_S = 120.0


class ClientError(Exception):
    """A condition this client reports instead of a gRPC status."""


class MessageTooLarge(ClientError):
    def __init__(self, size: int, limit: int) -> None:
        super().__init__(f"message is {size} bytes; the limit is {limit} bytes")
        self.size = size
        self.limit = limit


class NoSuchSession(ClientError):
    """The named session is not in the list the host returned."""


class NoLiveSession(ClientError):
    """The named session is not live, or the host lists no live session."""


class PromptRefused(ClientError):
    """The host answered Submit with accepted = false."""


class MalformedEvent(ClientError):
    """An attach event was not a canonical omp_dom JSON envelope."""


class ReplyIncomplete(ClientError):
    """The attach stream ended before Welcome, or the host asked for a resync."""


def check_size(message: Message, limit: int) -> None:
    """Raise MessageTooLarge when the encoded message is over limit (equal is allowed)."""
    size = message.ByteSize()
    if size > limit:
        raise MessageTooLarge(size, limit)


def stream_text(raw: bytes) -> str | None:
    """Text of one stream@1 append event; None for every other event."""
    try:
        envelope = json.loads(raw)
    except ValueError as error:
        raise MalformedEvent("event bytes are not JSON") from error
    if not isinstance(envelope, dict):
        raise MalformedEvent("event is not a JSON object")
    if envelope.get("kind") != "stream@1" or envelope.get("op") != "append":
        return None
    text = envelope.get("text")
    return text if isinstance(text, str) else None


@dataclass(frozen=True)
class Reply:
    """What the attach stream carried after the prompt was accepted.

    text is every appended stream delta after the Welcome cursor, in order. It is
    raw: see the module docstring. ended is "stream_closed" or "timeout".
    """

    text: str
    receipt: session_pb2.CommandReceipt
    ended: str


async def list_sessions(
    stub: SessionControlStub, project_root: str = ""
) -> list[session_pb2.SessionRef]:
    """Sessions visible on the owner socket, most recent first."""
    request = session_pb2.ListSessionsRequest(project_root=project_root)
    check_size(request, SESSION_MESSAGE_MAX_BYTES)
    response = await stub.ListSessions(request)
    return list(response.sessions)


def pick_session(sessions: list[session_pb2.SessionRef], wanted: str = "") -> session_pb2.SessionRef:
    """The named session when it is live, else the most recent live one."""
    if wanted:
        for session in sessions:
            if session.session_id == wanted:
                if session.is_live:
                    return session
                raise NoLiveSession(f"session {wanted} is not live")
        raise NoSuchSession(f"no session {wanted} on this host")
    for session in sessions:
        if session.is_live:
            return session
    raise NoLiveSession("the host lists no live session")


async def _await_welcome(stream) -> int:
    """Read frames until Welcome; return its head_seq, the cursor for later events."""
    async for frame in stream:
        if frame.WhichOneof("frame") == "welcome":
            return frame.welcome.head_seq
    raise ReplyIncomplete("the attach stream ended before Welcome")


async def send_prompt(
    stub: SessionControlStub,
    session_id: str,
    prompt: str,
    *,
    on_text: Callable[[str], None] | None = None,
    timeout: float = DEFAULT_TIMEOUT_S,
    idempotency_key: str | None = None,
) -> Reply:
    """Attach, submit one prompt, and collect stream text until the stream closes or the timeout.

    Attach is opened first and Submit is sent after Welcome, so every event
    after the Welcome cursor is seen. An oversized prompt is refused before
    anything is sent.
    """
    command = session_pb2.ControlCommand(
        session_id=session_id,
        idempotency_key=idempotency_key or uuid.uuid4().hex,
        prompt=session_pb2.PromptCommand(text=prompt),
    )
    check_size(command, SESSION_MESSAGE_MAX_BYTES)
    chunks: list[str] = []
    ended = "stream_closed"
    async with stub.Attach.open() as stream:
        try:
            await stream.send_message(session_pb2.AttachRequest(session_id=session_id), end=True)
            cursor = await _await_welcome(stream)
            receipt = await stub.Submit(command)
            if not receipt.accepted:
                raise PromptRefused(f"session {session_id} refused the prompt")
            try:
                async with asyncio.timeout(timeout):
                    async for frame in stream:
                        kind = frame.WhichOneof("frame")
                        if kind == "resync":
                            raise ReplyIncomplete(f"host asked for a resync: {frame.resync.reason}")
                        if kind != "event" or frame.event.seq <= cursor:
                            continue
                        delta = stream_text(frame.event.bytes)
                        if delta:
                            chunks.append(delta)
                            if on_text is not None:
                                on_text(delta)
            except TimeoutError:
                ended = "timeout"
        finally:
            # Attach runs until cancelled, so cancel on every exit path. The host may
            # already have closed the stream; resetting a closed h2 stream raises, and
            # that must not replace the error that ended the reply.
            with contextlib.suppress(Exception):
                await stream.cancel()
    return Reply("".join(chunks), receipt, ended)


async def run(
    daemon_socket: str | Path,
    session_socket: str | Path,
    prompt: str | None,
    *,
    session_id: str = "",
    project_root: str = "",
    timeout: float = DEFAULT_TIMEOUT_S,
    out: TextIO = sys.stdout,
    err: TextIO = sys.stderr,
) -> None:
    """Handshake on the daemon socket, list sessions, and send the prompt when one is given."""
    hello = await omp_hello.hello(daemon_socket)
    print(f"daemon {hello.server_version} schema_rev {hello.schema_rev}", file=out)
    channel = Channel(path=str(session_socket))
    try:
        stub = SessionControlStub(channel)
        sessions = await list_sessions(stub, project_root)
        for session in sessions:
            state = "live" if session.is_live else "detached"
            print(f"{session.session_id}\t{state}\t{session.label}", file=out)
        if prompt is None:
            return
        target = pick_session(sessions, session_id)

        def echo(text: str) -> None:
            out.write(text)
            out.flush()

        reply = await send_prompt(stub, target.session_id, prompt, on_text=echo, timeout=timeout)
        out.write("\n")
        if reply.ended != "stream_closed":
            print(f"omp_sessions: stopped at the timeout ({timeout:g} s); output may be partial", file=err)
    finally:
        channel.close()


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="List omp sessions and send one prompt.")
    parser.add_argument("--daemon-socket", required=True, help="the omp serve endpoint (Hello)")
    parser.add_argument("--session-socket", required=True, help="<data_dir>/run/session.sock")
    parser.add_argument("--session", default="", help="session id; default the most recent live one")
    parser.add_argument("--project-root", default="", help="restrict the listing to one project")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT_S)
    parser.add_argument("prompt", nargs="?", help="omit to list sessions only")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        asyncio.run(
            run(
                args.daemon_socket,
                args.session_socket,
                args.prompt,
                session_id=args.session,
                project_root=args.project_root,
                timeout=args.timeout,
            )
        )
    except (ClientError, omp_hello.HandshakeError, GRPCError, OSError) as error:
        print(f"omp_sessions: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
