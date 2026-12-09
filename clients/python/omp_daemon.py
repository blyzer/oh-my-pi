"""Start a real `omp serve` daemon for a Python test (ADR 0083 S3).

The binary is named by the OMP_BIN environment variable: an omp executable built
from the commit under test. This module never builds Rust. Rust builds run on
BuildBuddy (.claude skill remote-build-verification), so a local run without
OMP_BIN skips the real-daemon tests instead of building.

`omp serve --endpoint <socket> --data-dir <dir>` serves the gateway, forward,
inference, blob and auth services on the endpoint (crates/app/src/daemon.rs).
It does not serve SessionControl: the owner session socket
(<data_dir>/run/session.sock) is hosted by the chat run (crates/app/src/chat_cmd.rs,
`SessionWire::serve`). So a session test starts a chat host with
clients/python/omp_chat_host.py instead.

AF_UNIX paths are limited to about 104 bytes on macOS, so the sockets live in a
short directory under /tmp.
"""

from __future__ import annotations

import asyncio
import os
import shutil
import subprocess
import tempfile
import time
from contextlib import contextmanager
from dataclasses import dataclass
from typing import Iterator

from grpclib.exceptions import GRPCError

import omp_hello

OMP_BIN_ENV = "OMP_BIN"


def binary() -> str | None:
    """The omp executable from OMP_BIN, or None when it is not set."""
    value = os.environ.get(OMP_BIN_ENV, "").strip()
    return value or None


class DaemonStartError(RuntimeError):
    """The daemon exited, or did not answer on its socket, before the deadline."""


@dataclass(frozen=True)
class Daemon:
    socket: str
    data_dir: str
    log: str


def _tail(path: str, lines: int = 20) -> str:
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return "".join(handle.readlines()[-lines:])
    except OSError:
        return "(no log)"


def _wait_ready(process: subprocess.Popen, socket: str, log: str, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while True:
        if process.poll() is not None:
            raise DaemonStartError(
                f"omp serve exited with {process.returncode} before it answered; log tail:\n{_tail(log)}"
            )
        if os.path.exists(socket):
            try:
                asyncio.run(omp_hello.hello(socket))
                return
            except omp_hello.HandshakeError:
                # The daemon answered. A test decides whether its revision is the one it wants.
                return
            except (OSError, GRPCError):
                pass
        if time.monotonic() > deadline:
            raise DaemonStartError(
                f"no answer on {socket} within {timeout:g} s; log tail:\n{_tail(log)}"
            )
        time.sleep(0.1)


@contextmanager
def serve(binary_path: str, *, timeout: float = 20.0) -> Iterator[Daemon]:
    """Run `binary_path serve` on a fresh socket and stop it when the block ends."""
    root = tempfile.mkdtemp(prefix="omp-d-", dir="/tmp")
    socket = os.path.join(root, "daemon.sock")
    data_dir = os.path.join(root, "data")
    log = os.path.join(root, "daemon.log")
    process: subprocess.Popen | None = None
    try:
        with open(log, "wb") as out:
            process = subprocess.Popen(
                [binary_path, "serve", "--endpoint", socket, "--data-dir", data_dir],
                stdout=out,
                stderr=subprocess.STDOUT,
            )
        _wait_ready(process, socket, log, timeout)
        yield Daemon(socket=socket, data_dir=data_dir, log=log)
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        shutil.rmtree(root, ignore_errors=True)
