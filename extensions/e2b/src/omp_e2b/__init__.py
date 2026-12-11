"""E2B-API execution adapter (ADR 0052 D8, ADR 0081 route).

The host imports this package and mounts the exec leaves through devices. The
protocol and state modules (client, runs, errors) do not import omp, so they
test without the native host.
"""

from __future__ import annotations

from . import client, errors, runs
from . import devices  # noqa: F401  mounts the leaves when the host activates the extension

__all__ = ["client", "devices", "errors", "runs"]
