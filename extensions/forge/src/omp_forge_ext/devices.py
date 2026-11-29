"""Dyn ``forge/*`` device mounts — single catalog owner.

Declares one dynamic parent with ``omp.devices.parent`` and mounts the read and
create surfaces at ``extension_activate``. Each leaf dispatches by ``repo.host``
to ``omp_github`` or ``omp_gitlab`` so GitHub and GitLab never compete for the
same ``forge/<op>`` mount (ADR 0049 mount-collision constraint).
"""

from __future__ import annotations

from typing import Any

import omp
from omp.devices import MountSpec

from . import dispatch
from .errors import ForgeUnavailable

_ARGS_SCHEMA: dict[str, Any] = {
    "type": "object",
    "additionalProperties": True,
}

# Manifest-backed dynamic parent (sealed soft tool). Leaves attach post-FREEZE.
# The family is not empty: the host rejects a mount under a parent whose family
# is empty ("family must be a non-empty string").
FORGE_PARENT = omp.devices.parent("forge_host", family="forge", rev=1, place="host")


def _repo(args: dict[str, Any]) -> dict[str, Any]:
    repo = args.get("repo")
    if not isinstance(repo, dict):
        raise ForgeUnavailable("repo_view", "args.repo must be an object")
    return repo


def _number(args: dict[str, Any], *, op: str) -> int:
    raw = args.get("number")
    if isinstance(raw, bool) or not isinstance(raw, int):
        raise ForgeUnavailable(op, "args.number must be an integer")
    return raw


def _draft(args: dict[str, Any], *, op: str) -> dict[str, Any]:
    draft = args.get("draft")
    if not isinstance(draft, dict):
        raise ForgeUnavailable(op, "args.draft must be an object")
    return draft


def _client(args: dict[str, Any], *, op: str):
    return dispatch.client_for(dispatch.host_from_args(args, op=op))


async def repo_view(args: dict[str, Any]) -> dict[str, Any]:
    repo = _repo(args)
    return _client(args, op="repo_view").view_repo(repo)


async def change_request_view(args: dict[str, Any]) -> dict[str, Any]:
    return _client(args, op="change_request_view").view_change_request(
        _repo(args),
        _number(args, op="change_request_view"),
    )


async def issue_view(args: dict[str, Any]) -> dict[str, Any]:
    return _client(args, op="issue_view").view_issue(
        _repo(args),
        _number(args, op="issue_view"),
    )


async def change_request_diff(args: dict[str, Any]) -> str:
    return _client(args, op="change_request_view").change_request_diff(
        _repo(args),
        _number(args, op="change_request_view"),
    )


async def list_comments(args: dict[str, Any]) -> list[dict[str, str]]:
    kind = str(args.get("kind") or "pr")
    op = "change_request_view" if kind in {"pr", "change_request"} else "issue_view"
    return _client(args, op=op).list_comments(_repo(args), _number(args, op=op), kind)


async def change_request_create(args: dict[str, Any]) -> dict[str, Any]:
    draft = _draft(args, op="change_request_create")
    return _client(args, op="change_request_create").create_change_request(draft)


async def issue_create(args: dict[str, Any]) -> dict[str, Any]:
    draft = _draft(args, op="issue_create")
    return _client(args, op="issue_create").create_issue(draft)


async def search_change_requests(args: dict[str, Any]) -> dict[str, Any]:
    query = args.get("query")
    if not isinstance(query, dict):
        raise ForgeUnavailable("search_change_requests", "args.query must be an object")
    # Ensure kind matches the leaf when callers omit it.
    payload = dict(query)
    payload.setdefault("kind", "change_requests")
    host = dispatch.host_from_search_args(args, op="search_change_requests")
    return dispatch.client_for(host).search(payload)


async def search_issues(args: dict[str, Any]) -> dict[str, Any]:
    query = args.get("query")
    if not isinstance(query, dict):
        raise ForgeUnavailable("search_issues", "args.query must be an object")
    payload = dict(query)
    payload.setdefault("kind", "issues")
    host = dispatch.host_from_search_args(args, op="search_issues")
    return dispatch.client_for(host).search(payload)


def _request(args: dict[str, Any], *, op: str) -> dict[str, Any]:
    request = args.get("request")
    if not isinstance(request, dict):
        raise ForgeUnavailable(op, "args.request must be an object")
    return request


async def change_request_checkout(args: dict[str, Any]) -> dict[str, Any]:
    """Return ``CheckoutPlan`` JSON — core owns the worktree (ADR 0049 D2.4)."""
    request = _request(args, op="change_request_checkout")
    repo = request.get("repo")
    if not isinstance(repo, dict):
        raise ForgeUnavailable("change_request_checkout", "request.repo must be an object")
    number = request.get("number")
    if isinstance(number, bool) or not isinstance(number, int):
        raise ForgeUnavailable("change_request_checkout", "request.number must be an integer")
    return _client(args, op="change_request_checkout").checkout_change_request_plan(repo, number)


async def change_request_push(args: dict[str, Any]) -> dict[str, Any]:
    """Return ``PushPrep`` JSON — core owns the push (ADR 0049 D2.4)."""
    request = _request(args, op="change_request_push")
    repo = request.get("repo")
    if not isinstance(repo, dict):
        raise ForgeUnavailable("change_request_push", "request.repo must be an object")
    number = request.get("number")
    if isinstance(number, bool) or not isinstance(number, int):
        raise ForgeUnavailable("change_request_push", "request.number must be an integer")
    return _client(args, op="change_request_push").push_change_request_prep(repo, number)


def _as_keywords(operation):
    """Adapt an ``operation(args)`` function to the host's calling convention.

    A mounted leaf's body is called with the call's arguments as keywords,
    like any other device body (``omp.devices._dispatch_device``). These
    operations, and their unit tests, take one ``args`` mapping, so this wraps
    them instead of rewriting each signature.
    """

    async def body(**args: Any) -> Any:
        return await operation(args)

    body.__name__ = getattr(operation, "__name__", "body")
    body.__doc__ = operation.__doc__
    return body


_LEAVES: tuple[MountSpec, ...] = (
    MountSpec(
        subpath="repo_view",
        body=_as_keywords(repo_view),
        schema=_ARGS_SCHEMA,
        summary="View a forge repository (GitHub or GitLab by host)",
    ),
    MountSpec(
        subpath="change_request_view",
        body=_as_keywords(change_request_view),
        schema=_ARGS_SCHEMA,
        summary="View a change request / merge request / pull request",
    ),
    MountSpec(
        subpath="issue_view",
        body=_as_keywords(issue_view),
        schema=_ARGS_SCHEMA,
        summary="View a forge issue",
    ),
    MountSpec(
        subpath="change_request_diff",
        body=_as_keywords(change_request_diff),
        schema=_ARGS_SCHEMA,
        summary="Unified diff for a change request",
    ),
    MountSpec(
        subpath="list_comments",
        body=_as_keywords(list_comments),
        schema=_ARGS_SCHEMA,
        summary="List comments on a change request or issue",
    ),
    MountSpec(
        subpath="change_request_create",
        body=_as_keywords(change_request_create),
        schema=_ARGS_SCHEMA,
        summary="Create a change request from ChangeRequestDraft",
    ),
    MountSpec(
        subpath="issue_create",
        body=_as_keywords(issue_create),
        schema=_ARGS_SCHEMA,
        summary="Create an issue from IssueDraft",
    ),
    MountSpec(
        subpath="search_change_requests",
        body=_as_keywords(search_change_requests),
        schema=_ARGS_SCHEMA,
        summary="Search or list change requests (SearchQuery → SearchPage)",
    ),
    MountSpec(
        subpath="search_issues",
        body=_as_keywords(search_issues),
        schema=_ARGS_SCHEMA,
        summary="Search or list issues (SearchQuery → SearchPage)",
    ),
    MountSpec(
        subpath="change_request_checkout",
        body=_as_keywords(change_request_checkout),
        schema=_ARGS_SCHEMA,
        summary="Vendor CheckoutPlan for a change request (core creates the worktree)",
    ),
    MountSpec(
        subpath="change_request_push",
        body=_as_keywords(change_request_push),
        schema=_ARGS_SCHEMA,
        summary="Vendor PushPrep for a change request (core performs the push)",
    ),
)


@omp.hook("extension_activate")
async def mount_forge_leaves(_event: omp.ExtensionActivateEvent, _ctx: omp.Context) -> None:
    """Mount the read + create + search + plan surface into the host catalog."""
    await FORGE_PARENT.mount_many(*_LEAVES)


# search_code / search_commits / search_repos stay unmounted (Unavailable).
