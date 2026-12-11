"""Typed errors for the E2B adapter.

Messages carry a kind and an HTTP status or a Connect code. They never carry a
request or response body, an API key or an access token.
"""

from __future__ import annotations

KINDS = frozenset(
    {
        "auth",
        "credential",
        "template",
        "not_found",
        "conflict",
        "invalid",
        "rate_limited",
        "unavailable",
        "timeout",
        "cancelled",
        "protocol",
        "process",
        "pause_refused",
    }
)


class E2BError(Exception):
    """A failed E2B call, classified by its kind."""

    def __init__(self, kind: str, message: str = "") -> None:
        if kind not in KINDS:
            kind = "protocol"
        self.kind = kind
        super().__init__(f"e2b {kind}: {message}" if message else f"e2b {kind}")


class PauseRefused(E2BError):
    """Pause is never used for leased work (ADR 0039 B3; research note Q9)."""

    def __init__(
        self,
        message: str = "pause is refused: a worker resumed after its lease expired has its result refused",
    ) -> None:
        super().__init__("pause_refused", message)
