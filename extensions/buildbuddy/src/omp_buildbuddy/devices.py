"""Dyn ``exec_buildbuddy/*`` device mounts for BuildBuddy remote execution.

Declares one dynamic parent with ``omp.devices.parent`` and mounts six
delegate operations (describe, start, poll, get_log, cancel, lookup) at
``extension_activate``.

These operations follow the delegate contract from
``docs/research/exec-out-of-core.md`` (Shape C1):

| Operation | Returns | Safe to repeat |
|---|---|---|
| describe | BackendCapabilities | Yes |
| start(request, inputs) | Opaque operation identity | No |
| poll(operation, cursor) | State, output page, next cursor | Yes |
| get_log(operation, cursor) | Log output, next cursor | Yes |
| cancel(operation) | CancelOutcome | Yes |
| lookup(invocation_id, action_digest_hash, ...) | Every matching execution | Yes |

Each device calls the corresponding function in ``client.py``, which uses
``omp.env.http_post`` to call BuildBuddy's Run API REST endpoints (``lookup``
calls the BuildBuddyService route ``/rpc/BuildBuddyService/GetExecution``). All
endpoints are POST-based JSON calls routed through the sandbox's HTTP egress
broker, so the extension respects ``sv_sandbox_allow_domains``. The API key
never reaches the extension: each request names ``credential="buildbuddy"`` and
the host places the header at egress under a grant (ADR 0075).
"""

from __future__ import annotations

from typing import Any

import omp
from omp.devices import Effects, FetchEffects, MountSpec

from . import client, errors

_ARGS_SCHEMA: dict[str, Any] = {
    "type": "object",
    "additionalProperties": True,
}

# Manifest-backed dynamic parent (sealed soft tool). Leaves attach post-FREEZE.
# Every leaf calls the BuildBuddy Run API with `omp.env.http_post` and the
# `buildbuddy` placement credential. The DATA gate needs `env.net` in the
# invocation's effect envelope as well as in the manifest, and a fetch effect
# with credentials is what derives it. It is a remote call and changes nothing
# locally, so it is a fetch and not an exec effect.
EXEC_PARENT = omp.devices.parent(
    "exec_buildbuddy",
    family="buildbuddy",
    rev=1,
    place="host",
    effects=Effects(fetch=FetchEffects(credentials=True)),
)


async def describe(args: dict[str, Any]) -> dict[str, Any]:
    """Report BuildBuddy backend capabilities."""
    try:
        return client.describe_capabilities()
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("describe", str(exc)) from exc


async def start(args: dict[str, Any]) -> dict[str, Any]:
    """Start a remote execution run on BuildBuddy.
    
    Accepts args in two formats:
    - DelegatedBackend format: {"steps": [...], "env": {...}}
    - Legacy format: {"request": {"steps": [...], "env": {...}}}
    The BuildBuddy credential is never an argument: the host places it on the
    HTTP request (ADR 0075), so an `api_key` in `args` is not read.
    """
    # DelegatedBackend passes args directly; legacy format wraps under "request"
    request = args.get("request")
    if request is None:
        # No "request" key — use args directly (DelegatedBackend format)
        request = args
    elif not isinstance(request, dict):
        raise errors.BuildBuddyUnavailable("start", "args.request must be an object")
    
    try:
        return await client.start_run(request)
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("start", str(exc)) from exc


async def poll(args: dict[str, Any]) -> dict[str, Any]:
    """Poll a BuildBuddy execution's status."""
    operation = args.get("operation", "")
    if not operation:
        raise errors.BuildBuddyUnavailable("poll", "args.operation is required")
    cursor = args.get("cursor")
    try:
        return await client.poll_run(
            str(operation), cursor=str(cursor) if cursor else None
        )
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("poll", str(exc)) from exc


async def get_log(args: dict[str, Any]) -> dict[str, Any]:
    """Fetch logs for a BuildBuddy execution."""
    operation = args.get("operation", "")
    if not operation:
        raise errors.BuildBuddyUnavailable("get_log", "args.operation is required")
    cursor = args.get("cursor")
    try:
        return await client.get_log(
            str(operation), cursor=str(cursor) if cursor else None
        )
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("get_log", str(exc)) from exc


async def cancel(args: dict[str, Any]) -> dict[str, Any]:
    """Cancel a BuildBuddy execution (returns Unsupported via REST API)."""
    operation = args.get("operation", "")
    if not operation:
        raise errors.BuildBuddyUnavailable("cancel", "args.operation is required")
    try:
        return await client.cancel_run(str(operation))
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("cancel", str(exc)) from exc


async def lookup(args: dict[str, Any]) -> dict[str, Any]:
    """Find the executions BuildBuddy linked to an invocation and action digest.

    Returns every match as ``{"executions": [...]}``; selecting among them is
    core's job. Zero matches is ``{"executions": []}``; a malformed or oversized
    vendor reply is an error, never an empty success.
    """
    try:
        return await client.lookup_executions(args)
    except errors.BuildBuddyUnavailable:
        raise
    except Exception as exc:
        raise errors.BuildBuddyUnavailable("lookup", str(exc)) from exc


def _as_keywords(operation):
    """Adapt an ``operation(args)`` function to the host's calling convention.

    A mounted leaf's body is called with the call's arguments as keywords,
    like any other device body (``omp.devices._dispatch_device``). These
    operations, and their unit tests, take one ``args`` mapping, so this wraps
    them instead of rewriting each signature.
    """

    async def body(**args: Any) -> dict[str, Any]:
        return await operation(args)

    body.__name__ = getattr(operation, "__name__", "body")
    body.__doc__ = operation.__doc__
    return body


_LEAVES: tuple[MountSpec, ...] = (
    MountSpec(
        subpath="describe",
        body=_as_keywords(describe),
        schema=_ARGS_SCHEMA,
        summary="BuildBuddy backend capabilities (REAPI + Run API)",
    ),
    MountSpec(
        subpath="start",
        body=_as_keywords(start),
        schema=_ARGS_SCHEMA,
        summary="Start a remote execution run on BuildBuddy",
    ),
    MountSpec(
        subpath="poll",
        body=_as_keywords(poll),
        schema=_ARGS_SCHEMA,
        summary="Poll a BuildBuddy execution's status",
    ),
    MountSpec(
        subpath="get_log",
        body=_as_keywords(get_log),
        schema=_ARGS_SCHEMA,
        summary="Fetch logs for a BuildBuddy execution",
    ),
    MountSpec(
        subpath="cancel",
        body=_as_keywords(cancel),
        schema=_ARGS_SCHEMA,
        summary="Cancel a BuildBuddy execution (REST returns Unsupported)",
    ),
    MountSpec(
        subpath="lookup",
        body=_as_keywords(lookup),
        schema=_ARGS_SCHEMA,
        summary="Find BuildBuddy executions by invocation id and action digest",
    ),
)


@omp.hook("extension_activate")
async def mount_exec_leaves(_event: omp.ExtensionActivateEvent, _ctx: omp.Context) -> None:
    """Mount the six delegate operations into the host dynamic device catalog."""
    await EXEC_PARENT.mount_many(*_LEAVES)
