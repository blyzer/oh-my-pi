"""Execution operations: one sandbox per execution, driven through the E2B client.

start uploads the host's command as a script, then starts a constant bash
wrapper. The wrapper runs the script in the background and records the pid of
that process, the combined output and the exit code in the operation
directory. poll, get_log and cancel read those files. Cancel and the deadline
kill the process tree under the recorded pid, found with pgrep -P, so the
wrapper's subshell survives to write the exit record. No setsid and no job
control are needed, so the same script runs on macOS and Linux. No host text is
put into a shell command: the directory name is generated, and the command is a
file.

The sandbox outlives the execution on purpose. Its lifetime is set at creation,
past the operation deadline, so the host can still read the final log after it
has seen the settled poll. The adapter never pauses a sandbox.
"""

from __future__ import annotations

import re
import secrets
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from .client import E2BClient, Sandbox
from .errors import E2BError, PauseRefused

WRAPPER = (
    'd="$1"; mkdir -p "$d/files" || exit 1; cd "$d/files" || exit 1; '
    '( bash "$d/run.sh" >"$d/log" 2>&1 </dev/null & echo $! >"$d/pid"; wait $!; '
    'echo $? >"$d/exit.tmp"; mv "$d/exit.tmp" "$d/exit" ) </dev/null >/dev/null 2>&1 &'
)
KILL = (
    'killtree() { for c in $(pgrep -P "$1" 2>/dev/null); do killtree "$c"; done; '
    'kill -KILL "$1" 2>/dev/null; }; killtree "$1"'
)

GRACE_S = 120
TIMEOUT_EXIT = 124
MAX_LOG_BYTES = 8 * 1024 * 1024
MAX_FILE_BYTES = 4 * 1024 * 1024
MAX_TIMEOUT_S = 86400

_BASE = re.compile(r"/[A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)*")
_ENV_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,127}")
_REL = re.compile(r"[A-Za-z0-9._-]{1,128}(?:/[A-Za-z0-9._-]{1,128}){0,15}")
_PID = re.compile(r"[0-9]{1,10}")
_EXIT = re.compile(r"-?[0-9]{1,4}")

DESCRIBE: dict[str, Any] = {
    "backend": "e2b",
    "guest": {"os": "linux"},
    "network": {"requested": "disabled", "verified": False},
    "resume": "unsupported",
    "cancel": "process-tree-kill",
    "pause": "refused",
    "macos_scoped_native": False,
}


@dataclass
class _Operation:
    sandbox: Sandbox
    directory: str
    deadline: float
    result: dict[str, Any] | None = None


def _cursor(value: object) -> int:
    if value is None or value == "":
        return 0
    text = str(value) if isinstance(value, int) and not isinstance(value, bool) else value
    if not isinstance(text, str) or not text.isdigit() or len(text) > 12:
        raise E2BError("invalid", "cursor is not a byte offset")
    return int(text)


class Operations:
    """Executions keyed by an opaque operation id. In memory: a restart loses them (no resume in v1)."""

    def __init__(
        self,
        client: E2BClient,
        *,
        template: str,
        base_dir: str,
        timeout_s: int,
        clock: Callable[[], float] = time.monotonic,
        max_log_bytes: int = MAX_LOG_BYTES,
    ) -> None:
        if not _BASE.fullmatch(base_dir) or ".." in base_dir:
            raise E2BError("invalid", "base directory must be an absolute plain path")
        if not template:
            raise E2BError("template", "no template is configured")
        if not isinstance(timeout_s, int) or isinstance(timeout_s, bool):
            raise E2BError("invalid", "timeout must be an integer number of seconds")
        if not 1 <= timeout_s <= MAX_TIMEOUT_S:
            raise E2BError("invalid", "timeout must be 1 to 86400 seconds")
        self._client = client
        self._template = template
        self._base = base_dir.rstrip("/")
        self._timeout_s = timeout_s
        self._clock = clock
        self._max_log = max_log_bytes
        self._ops: dict[str, _Operation] = {}

    async def start(self, run: str, env: Mapping[str, str] | None = None) -> str:
        """Create a sandbox, upload the command and start it. Returns the operation id."""
        if not isinstance(run, str) or not run.strip() or chr(0) in run or len(run.encode()) > 65536:
            raise E2BError("invalid", "run must be a nonempty command of at most 64 KiB")
        envs = dict(env or {})
        if len(envs) > 64 or any(
            not _ENV_NAME.fullmatch(name) or not isinstance(value, str) or chr(0) in value
            for name, value in envs.items()
        ):
            raise E2BError("invalid", "env must map at most 64 valid names to strings")
        key = "omp-" + secrets.token_hex(8)
        directory = f"{self._base}/{key}"
        sandbox = await self._client.create_sandbox(
            template=self._template, timeout_s=self._timeout_s + GRACE_S, key=key
        )
        try:
            await self._client.write_file(sandbox, f"{directory}/run.sh", run.encode() + b"\n")
            await self._client.run_process(
                sandbox, cmd="/bin/bash", args=["-c", WRAPPER, "omp-e2b", directory], envs=envs
            )
        except E2BError:
            await self._retire(sandbox)
            raise
        operation = f"{sandbox.sandbox_id}.{key}"
        self._ops[operation] = _Operation(
            sandbox=sandbox, directory=directory, deadline=self._clock() + self._timeout_s
        )
        return operation

    async def _retire(self, sandbox: Sandbox) -> None:
        """Best effort, after a failed start only: ask the endpoint to end the sandbox."""
        try:
            await self._client.set_timeout(sandbox, 0)
        except E2BError:
            pass

    def _get(self, operation: object) -> _Operation:
        op = self._ops.get(operation) if isinstance(operation, str) else None
        if op is None:
            raise E2BError("not_found", "unknown execution")
        return op

    async def poll(self, operation: str) -> dict[str, Any]:
        """Report running, or the settled state with its exit code. Settles on the deadline."""
        op = self._get(operation)
        if op.result is not None:
            return dict(op.result)
        code = await self._exit_code(op)
        if code is not None:
            return self._settle(op, code)
        if self._clock() < op.deadline:
            return {"state": "running"}
        await self._kill(op)
        return self._settle(op, TIMEOUT_EXIT, reason="timeout")

    def _settle(self, op: _Operation, code: int, *, reason: str | None = None) -> dict[str, Any]:
        state = "succeeded" if code == 0 and reason is None else "failed"
        result: dict[str, Any] = {"state": state, "exitCode": code}
        if reason is not None:
            result["reason"] = reason
        op.result = result
        return dict(result)

    async def _exit_code(self, op: _Operation) -> int | None:
        data = await self._client.read_file(op.sandbox, f"{op.directory}/exit")
        if data is None:
            return None
        text = data.decode("ascii", "replace").strip()
        if not _EXIT.fullmatch(text):
            raise E2BError("protocol", "exit record is malformed")
        return int(text)

    async def _pid(self, op: _Operation) -> str | None:
        data = await self._client.read_file(op.sandbox, f"{op.directory}/pid")
        if data is None:
            return None
        text = data.decode("ascii", "replace").strip()
        if not _PID.fullmatch(text):
            raise E2BError("protocol", "process id is malformed")
        return text

    async def _kill(self, op: _Operation) -> bool:
        pid = await self._pid(op)
        if pid is None:
            return False
        code = await self._client.run_process(
            op.sandbox, cmd="/bin/bash", args=["-c", KILL, "omp-e2b", pid]
        )
        return code == 0

    async def get_log(self, operation: str, cursor: object = None) -> dict[str, Any]:
        """Return output from a byte cursor, and the next cursor. The log is capped at MAX_LOG_BYTES."""
        op = self._get(operation)
        offset = _cursor(cursor)
        if offset >= self._max_log:
            return {"output": "", "nextCursor": str(offset), "truncated": True}
        data = await self._client.read_file(op.sandbox, f"{op.directory}/log", offset=offset) or b""
        chunk = data[: self._max_log - offset]
        reply: dict[str, Any] = {
            "output": chunk.decode("utf-8", "replace"),
            "nextCursor": str(offset + len(chunk)),
        }
        if offset + len(data) > self._max_log:
            reply["truncated"] = True
        return reply

    async def cancel(self, operation: str) -> dict[str, str]:
        """Kill the command's process tree. The exit record then reads 137."""
        op = self._get(operation)
        if op.result is not None:
            return {"outcome": "already-settled"}
        pid = await self._pid(op)
        if pid is None:
            return {"outcome": "failed", "reason": "not-started"}
        code = await self._client.run_process(
            op.sandbox, cmd="/bin/bash", args=["-c", KILL, "omp-e2b", pid]
        )
        return {"outcome": "requested" if code == 0 else "failed"}

    def pause(self, operation: str) -> None:
        """Refused for every execution in v1 (ADR 0039 B3; research note Q9)."""
        self._get(operation)
        raise PauseRefused()

    def _file_target(self, operation: str, path: object) -> tuple[_Operation, str]:
        op = self._get(operation)
        if not isinstance(path, str) or not _REL.fullmatch(path):
            raise E2BError("invalid", "path must be a relative name under the execution")
        if any(part in (".", "..") for part in path.split("/")):
            raise E2BError("invalid", "path must be a relative name under the execution")
        return op, f"{op.directory}/files/{path}"

    async def put_file(self, operation: str, path: object, data: bytes) -> None:
        op, target = self._file_target(operation, path)
        if len(data) > MAX_FILE_BYTES:
            raise E2BError("invalid", "file exceeds 4 MiB")
        await self._client.write_file(op.sandbox, target, data)

    async def get_file(self, operation: str, path: object) -> bytes:
        op, target = self._file_target(operation, path)
        data = await self._client.read_file(op.sandbox, target)
        if data is None:
            raise E2BError("not_found", "no such file in the execution")
        if len(data) > MAX_FILE_BYTES:
            raise E2BError("invalid", "file exceeds 4 MiB")
        return data


def describe() -> dict[str, Any]:
    """Static capabilities. Nothing here claims macOS-scoped native enforcement."""
    return dict(DESCRIBE)
