"""Device leaves for the E2B adapter: the exec delegate contract (ADR 0052 D8, ADR 0081).

The host mounts these leaves when the extension activates. Each leaf takes
keyword arguments and calls the operations in runs, which own the state. HTTP
goes through omp.env egress. v1 is keyless: it places no credential, and it
refuses a configuration that names one (no e2b provider exists in the catalog;
see the README).
"""

from __future__ import annotations

import base64
import binascii
import os
from typing import Any

import omp
from omp.devices import Effects, FetchEffects, MountSpec

from . import client as e2b_client
from . import runs
from .errors import E2BError, PauseRefused

_ARGS_SCHEMA: dict[str, Any] = {"type": "object", "additionalProperties": True}

EXEC_PARENT = omp.devices.parent(
    "exec_e2b",
    family="e2b",
    rev=1,
    place="host",
    effects=Effects(fetch=FetchEffects(credentials=False)),
)

_DEFAULT_API = "https://api.e2b.app"
_DEFAULT_SANDBOX = "https://sandbox.e2b.app"
_DEFAULT_BASE = "/tmp/omp-exec"
_DEFAULT_TIMEOUT_S = 1800


def configuration() -> dict[str, Any]:
    """Read the operator's settings from the environment, as the BuildBuddy extension reads its endpoint."""
    if os.environ.get("OMP_E2B_CREDENTIAL"):
        raise E2BError("credential", "keyed endpoints are not supported in v1")
    template = os.environ.get("OMP_E2B_TEMPLATE", "")
    if not template:
        raise E2BError("template", "OMP_E2B_TEMPLATE is not set")
    raw_timeout = os.environ.get("OMP_E2B_TIMEOUT_S", str(_DEFAULT_TIMEOUT_S))
    if not raw_timeout.isdigit():
        raise E2BError("invalid", "OMP_E2B_TIMEOUT_S must be a whole number of seconds")
    return {
        "api": os.environ.get("OMP_E2B_API_URL", _DEFAULT_API),
        "sandbox": os.environ.get("OMP_E2B_SANDBOX_URL", _DEFAULT_SANDBOX),
        "template": template,
        "base": os.environ.get("OMP_E2B_BASE_DIR", _DEFAULT_BASE),
        "timeout": int(raw_timeout),
    }


async def _transport(
    method: str, url: str, headers: dict[str, str], body: bytes, control: bool
) -> tuple[int, dict[str, str], bytes]:
    """One request through host egress. The control flag is unused: v1 names no credential."""
    del control
    if method == "GET":
        reply = await omp.env.http_get(url, headers=headers, redirects=0)
    elif method == "PUT":
        reply = await omp.env.http_put(url, body=body, headers=headers, redirects=0)
    else:
        reply = await omp.env.http_post(url, body=body, headers=headers, redirects=0)
    return reply.status, dict(reply.headers), reply.body


_STATE: runs.Operations | None = None


def _operations() -> runs.Operations:
    global _STATE
    if _STATE is None:
        cfg = configuration()
        client = e2b_client.E2BClient(
            api_url=cfg["api"], sandbox_url=cfg["sandbox"], transport=_transport
        )
        _STATE = runs.Operations(
            client, template=cfg["template"], base_dir=cfg["base"], timeout_s=cfg["timeout"]
        )
    return _STATE


def _operation(args: dict[str, Any]) -> str:
    value = args.get("operation")
    if not isinstance(value, str) or not value:
        raise E2BError("invalid", "operation id is required")
    return value


async def describe(args: dict[str, Any]) -> dict[str, Any]:
    """Report the adapter's static capabilities."""
    del args
    return runs.describe()


async def start(args: dict[str, Any]) -> dict[str, Any]:
    """Start one command in a new sandbox. Accepts {steps: [{run}], env: {}}, the DelegatedBackend shape."""
    steps = args.get("steps")
    if not isinstance(steps, list) or len(steps) != 1 or not isinstance(steps[0], dict):
        raise E2BError("invalid", "start takes exactly one step")
    env = args.get("env") or {}
    if not isinstance(env, dict):
        raise E2BError("invalid", "env must be a mapping")
    return {"operation": await _operations().start(steps[0].get("run"), env)}


async def poll(args: dict[str, Any]) -> dict[str, Any]:
    return await _operations().poll(_operation(args))


async def get_log(args: dict[str, Any]) -> dict[str, Any]:
    return await _operations().get_log(_operation(args), args.get("cursor"))


async def cancel(args: dict[str, Any]) -> dict[str, Any]:
    return await _operations().cancel(_operation(args))


async def pause(args: dict[str, Any]) -> dict[str, Any]:
    """Always refused: a leased worker resumed after its lease expired has its result refused."""
    _operations().pause(_operation(args))
    raise PauseRefused()


async def put_file(args: dict[str, Any]) -> dict[str, Any]:
    data = args.get("data")
    if not isinstance(data, str):
        raise E2BError("invalid", "data must be base64 text")
    try:
        raw = base64.b64decode(data, validate=True)
    except (binascii.Error, ValueError):
        raise E2BError("invalid", "data is not valid base64") from None
    await _operations().put_file(_operation(args), args.get("path"), raw)
    return {"ok": True}


async def get_file(args: dict[str, Any]) -> dict[str, Any]:
    raw = await _operations().get_file(_operation(args), args.get("path"))
    return {"data": base64.b64encode(raw).decode("ascii")}


def _as_keywords(operation):
    """Adapt an operation(args) function to the host's keyword calling convention, as BuildBuddy does."""

    async def body(**args: Any) -> dict[str, Any]:
        return await operation(args)

    body.__name__ = getattr(operation, "__name__", "body")
    body.__doc__ = operation.__doc__
    return body


_LEAVES: tuple[MountSpec, ...] = (
    MountSpec(subpath="describe", body=_as_keywords(describe), schema=_ARGS_SCHEMA, summary="E2B backend capabilities"),
    MountSpec(subpath="start", body=_as_keywords(start), schema=_ARGS_SCHEMA, summary="Start a command in a new E2B sandbox"),
    MountSpec(subpath="poll", body=_as_keywords(poll), schema=_ARGS_SCHEMA, summary="Poll an E2B execution"),
    MountSpec(subpath="get_log", body=_as_keywords(get_log), schema=_ARGS_SCHEMA, summary="Read an E2B execution's output from a cursor"),
    MountSpec(subpath="cancel", body=_as_keywords(cancel), schema=_ARGS_SCHEMA, summary="Kill an E2B execution's process group"),
    MountSpec(subpath="pause", body=_as_keywords(pause), schema=_ARGS_SCHEMA, summary="Refused: pause is never used for leased work"),
    MountSpec(subpath="put_file", body=_as_keywords(put_file), schema=_ARGS_SCHEMA, summary="Write a file into an execution (base64, 4 MiB)"),
    MountSpec(subpath="get_file", body=_as_keywords(get_file), schema=_ARGS_SCHEMA, summary="Read a file from an execution (base64, 4 MiB)"),
)


@omp.hook("extension_activate")
async def mount_exec_leaves(_event: omp.ExtensionActivateEvent, _ctx: omp.Context) -> None:
    """Mount the exec leaves into the host dynamic device catalog."""
    await EXEC_PARENT.mount_many(*_LEAVES)
