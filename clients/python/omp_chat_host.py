"""Start a real interactive `omp chat` run for the session-socket tests (ADR 0083 S3b).

SessionControl (ListSessions, Attach, Submit) is served only by the chat run:
crates/app/src/chat_cmd.rs calls `SessionWire::serve` on `<data_dir>/run/session.sock`
after the chat is composed (ADR 0069 Deferred 7). `omp serve` does not host it, so the
session tests start `$OMP_BIN chat` here and drive the socket it binds.

Isolation, as crates/e2e/tests/p7_tui.rs does: every omp root is pinned under a fresh
temporary home, the startup update check is off, and `OMP_LOG` is cleared. Chat
renders on a pseudo-terminal (`OMP_TTY`), so the child gets a PTY slave for stdio and
this module drains the master into a log file. The project is an empty directory and
the workspace is trusted for the session only (`--trust-workspace`), so no first-run
trust prompt appears.

No credentials and no gateway are configured: the session tests check the host's
session registry and attach stream, not a model turn.

AF_UNIX paths are limited to about 104 bytes on macOS, so the roots live in a short
directory under /tmp.
"""

from __future__ import annotations

import os
import pty
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass

OMP_BIN_ENV = "OMP_BIN"


def binary() -> str | None:
    """The omp executable from OMP_BIN, or None when it is not set."""
    value = os.environ.get(OMP_BIN_ENV, "").strip()
    return value or None


class ChatStartError(RuntimeError):
    """The chat run exited, or did not bind its session socket, before the deadline."""


@dataclass(frozen=True)
class ChatHost:
    session_socket: str
    project: str
    data_dir: str
    log: str


def _tail(path: str, lines: int = 40) -> str:
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return "".join(handle.readlines()[-lines:])
    except OSError:
        return "(no log)"


def _drain(master: int, log: str) -> None:
    """Copy the PTY master to the log until the child closes its end."""
    with open(log, "wb") as out:
        while True:
            try:
                chunk = os.read(master, 16 * 1024)
            except OSError:
                return
            if not chunk:
                return
            out.write(chunk)
            out.flush()


def _environment(home: str, device: str) -> dict[str, str]:
    """The child environment: isolated roots, a PTY device, no inherited overrides."""
    config = os.path.join(home, ".config", "omp")
    os.makedirs(config, exist_ok=True)
    # The startup update check makes a network request. config.cfg turns it off.
    with open(os.path.join(config, "config.cfg"), "w", encoding="utf-8") as handle:
        handle.write("cl_startup_check_update 0\n")
    env = dict(os.environ)
    for key in ("OMP_LOG", "OMP_PROFILE", "OMP_CONFIG_FILES", "OMP_CONFIG_DIR", "OMP_NO_PTY"):
        env.pop(key, None)
    env.update(
        {
            "HOME": home,
            "OMP_CONFIG_DIR": config,
            "OMP_DATA_DIR": os.path.join(home, "data"),
            "OMP_STATE_DIR": os.path.join(home, "state"),
            "OMP_CACHE_DIR": os.path.join(home, "cache"),
            "OMP_TTY": device,
            "TERM": "xterm-256color",
            "NO_COLOR": "1",
        }
    )
    return env


@contextmanager
def start(binary_path: str, *, timeout: float = 60.0) -> Iterator[ChatHost]:
    """Run `binary_path chat` on an empty project; yield once its session socket is bound."""
    root = tempfile.mkdtemp(prefix="omp-chat-", dir="/tmp")
    home = os.path.join(root, "home")
    project = os.path.join(root, "project")
    data_dir = os.path.join(home, "data")
    os.makedirs(project)
    os.makedirs(home, exist_ok=True)
    log = os.path.join(root, "chat.log")
    socket = os.path.join(data_dir, "run", "session.sock")
    master, slave = pty.openpty()
    process: subprocess.Popen | None = None
    drain: threading.Thread | None = None
    try:
        device = os.ttyname(slave)
        process = subprocess.Popen(
            [binary_path, "chat", "--project", project, "--trust-workspace"],
            cwd=project,
            env=_environment(home, device),
            stdin=slave,
            stdout=slave,
            stderr=slave,
            start_new_session=True,
            close_fds=True,
        )
        os.close(slave)
        slave = -1
        drain = threading.Thread(target=_drain, args=(master, log), daemon=True)
        drain.start()
        _wait_for_socket(process, socket, log, timeout)
        host = ChatHost(
            session_socket=socket,
            project=os.path.realpath(project),
            data_dir=data_dir,
            log=log,
        )
        try:
            yield host
        except BaseException:
            # The chat log says why a session call failed; the temporary root is removed below.
            sys.stderr.write(f"omp chat log tail ({log}):\n{_tail(log)}\n")
            raise
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        if slave != -1:
            os.close(slave)
        os.close(master)
        if drain is not None:
            drain.join(timeout=5)
        shutil.rmtree(root, ignore_errors=True)


def _wait_for_socket(process: subprocess.Popen, socket: str, log: str, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while not os.path.exists(socket):
        if process.poll() is not None:
            raise ChatStartError(
                f"omp chat exited with {process.returncode} before it bound {socket}; "
                f"log tail:\n{_tail(log)}"
            )
        if time.monotonic() > deadline:
            raise ChatStartError(
                f"no session socket at {socket} within {timeout:g} s; log tail:\n{_tail(log)}"
            )
        time.sleep(0.1)
