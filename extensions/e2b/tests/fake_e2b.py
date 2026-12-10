"""A loopback fake of the E2B control plane and envd, for the adapter's tests.

It implements only the routes and status codes the adapter uses, written from
the public API reference. Processes are real local commands, so exit codes,
process groups, timeouts and kills are real. Guest paths are host paths under
the fake's root; anything outside it is refused. It is not E2B.
"""

from __future__ import annotations

import json
import os
import struct
import subprocess
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit


def _frame(flags: int, payload: bytes) -> bytes:
    return bytes([flags]) + struct.pack(">I", len(payload)) + payload


def _route(method: str, path: str) -> str:
    if method == "POST" and path == "/v2/sandboxes":
        return "create"
    if method == "POST" and path.startswith("/sandboxes/") and path.endswith("/timeout"):
        return "timeout"
    if method == "POST" and path == "/process.Process/Start":
        return "start"
    if method == "GET" and path == "/files":
        return "files_get"
    if method == "POST" and path == "/files":
        return "files_post"
    return "unknown"


class FakeE2B:
    """One loopback server. Faults are queued per route and consumed in order."""

    def __init__(
        self,
        root: str,
        *,
        template: str = "tpl-ok",
        api_key: str | None = None,
        ignore_range: bool = False,
    ) -> None:
        self.root = os.path.realpath(root)
        self.template = template
        self.api_key = api_key
        self.ignore_range = ignore_range
        self.faults: dict[str, list[int]] = {}
        self.calls: list[tuple[str, dict[str, str]]] = []
        self.created: list[dict] = []
        self.timeouts: list[tuple[str, int]] = []
        self.sandboxes: dict[str, str] = {}
        self._lock = threading.Lock()
        self._server = ThreadingHTTPServer(("127.0.0.1", 0), _make_handler(self))
        self._server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self._server.server_address[1]}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def start(self) -> "FakeE2B":
        self._thread.start()
        return self

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()

    def fault(self, route: str, *statuses: int) -> None:
        with self._lock:
            self.faults.setdefault(route, []).extend(statuses)

    def count(self, route: str) -> int:
        return sum(1 for name, _ in self.calls if name == route)

    def _next_fault(self, route: str) -> int | None:
        with self._lock:
            queue = self.faults.get(route)
            return queue.pop(0) if queue else None

    def _host_path(self, path: str) -> str | None:
        if not path.startswith("/"):
            return None
        real = os.path.realpath(path)
        if real == self.root or real.startswith(self.root + os.sep):
            return real
        return None


def _make_handler(fake: FakeE2B):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format, *args):  # keep test output quiet
            return

        def _body(self) -> bytes:
            length = int(self.headers.get("Content-Length") or 0)
            return self.rfile.read(length) if length else b""

        def _reply(self, status: int, body: bytes = b"", headers: dict | None = None) -> None:
            self.send_response(status)
            for name, value in (headers or {}).items():
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if body:
                self.wfile.write(body)

        def _json(self, status: int, doc) -> None:
            self._reply(status, json.dumps(doc).encode(), {"Content-Type": "application/json"})

        def _error(self, status: int, code: str, message: str) -> None:
            self._json(status, {"code": status, "error_code": code, "message": message})

        def _envd_ok(self, headers: dict) -> bool:
            sandbox = headers.get("e2b-sandbox-id")
            if sandbox not in fake.sandboxes:
                self._error(404, "sandbox_not_found", "sandbox not found")
                return False
            if headers.get("x-access-token") != fake.sandboxes[sandbox]:
                self._error(401, "unauthorized", "invalid access token")
                return False
            return True

        def _dispatch(self, method: str) -> None:
            parts = urlsplit(self.path)
            body = self._body()
            headers = {k.lower(): v for k, v in self.headers.items()}
            route = _route(method, parts.path)
            with fake._lock:
                fake.calls.append((route, headers))
            injected = fake._next_fault(route)
            if injected is not None:
                self._error(injected, "injected", "injected fault")
                return
            if route in ("create", "timeout") and fake.api_key is not None:
                if headers.get("x-api-key") != fake.api_key:
                    self._error(401, "invalid_api_key", "invalid API key")
                    return
            if route == "create":
                self._create(headers, body)
            elif route == "timeout":
                self._timeout(parts.path, body)
            elif route == "start":
                if self._envd_ok(headers):
                    self._start(body)
            elif route == "files_get":
                if self._envd_ok(headers):
                    self._read(parts.query, headers)
            elif route == "files_post":
                if self._envd_ok(headers):
                    self._write(parts.query, body)
            else:
                self._error(404, "not_found", "no such route")

        def _create(self, headers: dict, body: bytes) -> None:
            if not headers.get("idempotency-key"):
                self._error(400, "invalid_argument", "missing idempotency key")
                return
            try:
                doc = json.loads(body or b"{}")
            except json.JSONDecodeError:
                self._error(400, "invalid_argument", "body is not JSON")
                return
            if doc.get("templateID") != fake.template:
                self._error(404, "template_not_found", "template not found")
                return
            sandbox = "sb-" + uuid.uuid4().hex[:12]
            token = "tok-" + uuid.uuid4().hex
            with fake._lock:
                fake.sandboxes[sandbox] = token
                fake.created.append(doc)
            self._json(
                201,
                {
                    "templateID": fake.template,
                    "sandboxID": sandbox,
                    "clientID": "client-1",
                    "envdVersion": "0.2.0",
                    "envdAccessToken": token,
                    "trafficAccessToken": None,
                    "domain": "fake.local",
                    "cpuCount": 1,
                    "memoryMB": 512,
                },
            )

        def _timeout(self, path: str, body: bytes) -> None:
            sandbox = path.split("/")[2]
            if sandbox not in fake.sandboxes:
                self._error(404, "sandbox_not_found", "sandbox not found")
                return
            try:
                seconds = json.loads(body or b"{}").get("timeout")
            except json.JSONDecodeError:
                seconds = None
            if not isinstance(seconds, int):
                self._error(400, "invalid_argument", "timeout must be an integer")
                return
            with fake._lock:
                fake.timeouts.append((sandbox, seconds))
            self._reply(204)

        def _start(self, body: bytes) -> None:
            if len(body) < 5:
                self._error(400, "invalid_argument", "missing envelope")
                return
            (size,) = struct.unpack(">I", body[1:5])
            process = json.loads(body[5 : 5 + size])["process"]
            env = {**os.environ, **(process.get("envs") or {})}
            try:
                done = subprocess.run(
                    [process["cmd"], *(process.get("args") or [])],
                    env=env,
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    timeout=60,
                )
                code = done.returncode
            except subprocess.TimeoutExpired:
                code = 124
            events = (
                _frame(0, json.dumps({"event": {"start": {"pid": 1}}}).encode())
                + _frame(
                    0,
                    json.dumps(
                        {"event": {"end": {"exitCode": code, "exited": True, "status": "exited", "error": None}}}
                    ).encode(),
                )
                + _frame(2, b"{}")
            )
            self._reply(200, events, {"Content-Type": "application/connect+json"})

        def _read(self, query: str, headers: dict) -> None:
            path = parse_qs(query).get("path", [""])[0]
            guest = fake._host_path(path)
            if guest is None or not os.path.isfile(guest):
                self._error(404, "not_found", "file not found")
                return
            with open(guest, "rb") as handle:
                data = handle.read()
            ranged = headers.get("range")
            if ranged and not fake.ignore_range:
                if not ranged.startswith("bytes=") or not ranged.endswith("-"):
                    self._error(400, "invalid_range", "unsupported range")
                    return
                start = int(ranged[len("bytes=") : -1])
                if start >= len(data):
                    self._reply(416)
                    return
                self._reply(206, data[start:], {"Content-Type": "application/octet-stream"})
                return
            self._reply(200, data, {"Content-Type": "application/octet-stream"})

        def _write(self, query: str, body: bytes) -> None:
            path = parse_qs(query).get("path", [""])[0]
            guest = fake._host_path(path)
            if guest is None:
                self._error(400, "invalid_path", "path is outside the fake root")
                return
            os.makedirs(os.path.dirname(guest), exist_ok=True)
            with open(guest, "wb") as handle:
                handle.write(body)
            self._json(200, [{"path": path, "name": os.path.basename(path), "type": "file"}])

        def do_GET(self) -> None:  # noqa: N802 - http.server naming
            self._dispatch("GET")

        def do_POST(self) -> None:  # noqa: N802 - http.server naming
            self._dispatch("POST")

    return Handler
