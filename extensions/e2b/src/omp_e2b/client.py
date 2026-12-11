"""E2B-compatible HTTP client for the execution adapter.

Written from the public E2B API reference (the OpenAPI document at
https://docs.e2b.dev/openapi-public.yaml: NewSandboxV2, Sandbox, the timeout
route, and the envd process.Process/Start and /files paths) and the Connect
protocol envelope (https://connectrpc.com/docs/protocol). No E2B SDK code is
used.

The client sends plain HTTP through an injected transport. Production routes
each request through omp.env egress; tests route it through loopback. The
client never holds an API key. Access tokens from the control plane stay in
memory, and no server text is echoed into an error.
"""

from __future__ import annotations

import asyncio
import json
import random
import re
import struct
from collections.abc import Awaitable, Callable, Mapping
from dataclasses import dataclass
from urllib.parse import urlencode

from .errors import E2BError

ENVD_PORT = 49983
FILE_USER = "user"
CONNECT_CONTENT = "application/connect+json"

_KEY = re.compile(r"[a-z0-9-]{1,255}")
_ID = re.compile(r"[A-Za-z0-9_-]{1,128}")
_CODE = re.compile(r"[a-z_]{1,64}")
_RETRYABLE = frozenset({429, 500, 502, 503, 504})
_CONNECT_KINDS = {
    "unauthenticated": "auth",
    "permission_denied": "auth",
    "not_found": "not_found",
    "already_exists": "conflict",
    "invalid_argument": "invalid",
    "out_of_range": "invalid",
    "resource_exhausted": "rate_limited",
    "deadline_exceeded": "timeout",
    "canceled": "cancelled",
    "unavailable": "unavailable",
    "internal": "unavailable",
    "unknown": "unavailable",
    "unimplemented": "protocol",
}

# transport(method, url, headers, body, control) returns (status, headers, body).
# control marks a control-plane call. The production transport may name a
# credential provider for it; this client never sends a key itself.
Transport = Callable[
    [str, str, Mapping[str, str], bytes, bool], Awaitable[tuple[int, Mapping[str, str], bytes]]
]


@dataclass(frozen=True, slots=True)
class Sandbox:
    """A created sandbox: its id and its envd access token (memory only)."""

    sandbox_id: str
    access_token: str
    domain: str | None = None

    def __repr__(self) -> str:  # never print the token
        return f"Sandbox(sandbox_id={self.sandbox_id!r})"


def frame(flags: int, payload: bytes) -> bytes:
    """Encode one Connect envelope: a flags byte, a 4-byte big-endian length, the payload."""
    return bytes([flags]) + struct.pack(">I", len(payload)) + payload


def decode_frames(data: bytes) -> list[tuple[int, bytes]]:
    """Split a Connect response body into (flags, payload) envelopes."""
    out: list[tuple[int, bytes]] = []
    i = 0
    while i < len(data):
        if len(data) - i < 5:
            raise E2BError("protocol", "truncated envelope header")
        flags = data[i]
        (size,) = struct.unpack(">I", data[i + 1 : i + 5])
        i += 5
        if len(data) - i < size:
            raise E2BError("protocol", "truncated envelope payload")
        out.append((flags, data[i : i + size]))
        i += size
    return out


def _json(payload: bytes) -> dict:
    try:
        doc = json.loads(payload or b"{}")
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise E2BError("protocol", "response is not JSON") from None
    if not isinstance(doc, dict):
        raise E2BError("protocol", "response is not an object")
    return doc


def _server_code(data: bytes) -> str | None:
    try:
        code = _json(data).get("error_code")
    except E2BError:
        return None
    return code if isinstance(code, str) and _CODE.fullmatch(code) else None


def http_error(status: int, data: bytes, *, create: bool = False) -> E2BError:
    """Classify an HTTP failure. The message holds the status and a server code, never the body."""
    if status in (401, 403):
        kind = "auth"
    elif status == 404:
        kind = "template" if create else "not_found"
    elif status == 409:
        kind = "conflict"
    elif status in (400, 422):
        kind = "invalid"
    elif status == 429:
        kind = "rate_limited"
    elif status >= 500:
        kind = "unavailable"
    else:
        kind = "protocol"
    code = _server_code(data)
    return E2BError(kind, f"HTTP {status}" + (f" {code}" if code else ""))


def connect_error(error: Mapping) -> E2BError:
    """Classify a Connect error object by its code, never by its message."""
    code = error.get("code")
    if not isinstance(code, str) or not _CODE.fullmatch(code):
        return E2BError("protocol", "connect error without a code")
    return E2BError(_CONNECT_KINDS.get(code, "protocol"), f"connect {code}")


def exit_from_stream(data: bytes) -> int:
    """Return the exit code from a process stream's end event. Output events are ignored."""
    exit_code: int | None = None
    for flags, payload in decode_frames(data):
        if flags & 1:
            raise E2BError("protocol", "compressed envelopes are not supported")
        doc = _json(payload)
        if flags & 2:
            error = doc.get("error")
            if isinstance(error, Mapping):
                raise connect_error(error)
            continue
        end = (doc.get("event") or {}).get("end")
        if isinstance(end, Mapping):
            if end.get("error"):
                raise E2BError("process", "the process could not be started")
            if "exitCode" not in end:
                raise E2BError("protocol", "end event has no exit code")
            code = end["exitCode"]
            if not isinstance(code, int) or isinstance(code, bool):
                raise E2BError("protocol", "exit code is not an integer")
            exit_code = code
    if exit_code is None:
        raise E2BError("protocol", "the process stream has no end event")
    return exit_code


class E2BClient:
    """Control-plane and envd calls through one injected transport."""

    def __init__(
        self,
        *,
        api_url: str,
        sandbox_url: str,
        transport: Transport,
        retries: int = 3,
        backoff_s: float = 0.5,
        sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
        jitter: Callable[[], float] = random.random,
    ) -> None:
        self._api = api_url.rstrip("/")
        self._envd = sandbox_url.rstrip("/")
        self._transport = transport
        self._retries = retries
        self._backoff = backoff_s
        self._sleep = sleep
        self._jitter = jitter

    async def _call(
        self,
        method: str,
        url: str,
        *,
        headers: Mapping[str, str] | None = None,
        body: bytes = b"",
        control: bool = False,
        retry: bool = False,
    ) -> tuple[int, bytes]:
        attempt = 0
        while True:
            try:
                status, _, data = await self._transport(
                    method, url, dict(headers or {}), body, control
                )
            except E2BError:
                raise
            except Exception:  # noqa: BLE001 - transport text is dropped on purpose
                if retry and attempt < self._retries:
                    attempt += 1
                    await self._back_off(attempt)
                    continue
                raise E2BError("unavailable", "transport failed") from None
            if retry and status in _RETRYABLE and attempt < self._retries:
                attempt += 1
                await self._back_off(attempt)
                continue
            return status, data

    async def _back_off(self, attempt: int) -> None:
        await self._sleep(self._backoff * (2 ** (attempt - 1)) * (1 + self._jitter()))

    @staticmethod
    def _envd_headers(sandbox: Sandbox) -> dict[str, str]:
        return {
            "E2b-Sandbox-Id": sandbox.sandbox_id,
            "E2b-Sandbox-Port": str(ENVD_PORT),
            "X-Access-Token": sandbox.access_token,
        }

    async def create_sandbox(self, *, template: str, timeout_s: int, key: str) -> Sandbox:
        """Create a sandbox with no internet access and no auto-pause. Idempotent on the key."""
        if not _KEY.fullmatch(key):
            raise E2BError("invalid", "idempotency key is malformed")
        if not isinstance(timeout_s, int) or isinstance(timeout_s, bool) or timeout_s < 1:
            raise E2BError("invalid", "sandbox timeout must be a positive integer")
        body = json.dumps(
            {
                "templateID": template,
                "timeout": timeout_s,
                "autoPause": False,
                "allow_internet_access": False,
                "metadata": {"omp-exec": key},
            }
        ).encode()
        status, data = await self._call(
            "POST",
            f"{self._api}/v2/sandboxes",
            headers={"Content-Type": "application/json", "Idempotency-Key": key},
            body=body,
            control=True,
            retry=True,
        )
        if status != 201:
            raise http_error(status, data, create=True)
        doc = _json(data)
        sandbox_id = doc.get("sandboxID")
        token = doc.get("envdAccessToken")
        if not isinstance(sandbox_id, str) or not _ID.fullmatch(sandbox_id):
            raise E2BError("protocol", "create reply has no sandbox id")
        if not isinstance(token, str) or not token:
            raise E2BError("protocol", "create reply has no access token")
        domain = doc.get("domain") if isinstance(doc.get("domain"), str) else None
        return Sandbox(sandbox_id, token, domain)

    async def set_timeout(self, sandbox: Sandbox, seconds: int) -> None:
        """Set a sandbox's remaining lifetime from now. Zero asks the endpoint to end it."""
        if not _ID.fullmatch(sandbox.sandbox_id):
            raise E2BError("invalid", "sandbox id is malformed")
        status, data = await self._call(
            "POST",
            f"{self._api}/sandboxes/{sandbox.sandbox_id}/timeout",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"timeout": seconds}).encode(),
            control=True,
            retry=True,
        )
        if status != 204:
            raise http_error(status, data)

    async def run_process(
        self,
        sandbox: Sandbox,
        *,
        cmd: str,
        args: list[str],
        envs: Mapping[str, str] | None = None,
    ) -> int:
        """Run one envd process to its end event and return its exit code. Never retried: it starts work."""
        config = {"cmd": cmd, "args": list(args), "envs": dict(envs or {})}
        body = frame(0, json.dumps({"process": config, "stdin": False}).encode())
        headers = {
            **self._envd_headers(sandbox),
            "Content-Type": CONNECT_CONTENT,
            "Connect-Protocol-Version": "1",
        }
        status, data = await self._call(
            "POST", f"{self._envd}/process.Process/Start", headers=headers, body=body
        )
        if status != 200:
            raise http_error(status, data)
        return exit_from_stream(data)

    def _files_url(self, path: str) -> str:
        return f"{self._envd}/files?" + urlencode({"path": path, "username": FILE_USER})

    async def read_file(self, sandbox: Sandbox, path: str, *, offset: int = 0) -> bytes | None:
        """Return the file's bytes from offset, or None when it does not exist. 416 means nothing new."""
        headers = self._envd_headers(sandbox)
        if offset:
            headers["Range"] = f"bytes={offset}-"
        status, data = await self._call("GET", self._files_url(path), headers=headers, retry=True)
        if status == 404:
            return None
        if status == 416:
            return b""
        if status not in (200, 206):
            raise http_error(status, data)
        if status == 200 and offset:
            return data[offset:]
        return data

    async def write_file(self, sandbox: Sandbox, path: str, data: bytes) -> None:
        """Write raw bytes to a guest path, creating parent directories. It overwrites, so it is retried."""
        headers = {**self._envd_headers(sandbox), "Content-Type": "application/octet-stream"}
        status, reply = await self._call(
            "POST", self._files_url(path), headers=headers, body=data, retry=True
        )
        if status != 200:
            raise http_error(status, reply)
