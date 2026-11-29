# Dyn `forge_host/*` device schema (ADR 0049 D2.3)

> **Root renamed.** The mounted devices were first specified under `forge/*`. They live under `forge_host/*`: the extension's dynamic parent is a worker tool, production registry assembly rejects a worker tool named like the native `forge` tool (`duplicate production tool name`), and that failed the whole Environment's open. Only the root changed; the operations and schemas below are as specified. The extension's parent family is `forge`, because the host rejects a mount under an empty family.

Source of truth for the T2 forge device bridge. Rustdoc on
`omp_envd::forge_adapter` (`dyn_forge`) and `omp-forge` point here.

T2 forge backends (`extensions/github/`, `extensions/gitlab/`) implement the
`ForgeHost` leaf set. **One** extension — `extensions/forge/` (`omp.forge`) —
mounts dyn devices under `forge_host/<op>` and host-dispatches by `repo.host` to
`omp_github` vs `omp_gitlab`. A second mount owner would collide:
`DynForgeAdapter` calls fixed paths. Core holds a `DynForgeAdapter` that
dispatches each `ForgeHost` method to those paths. The production router keeps
an enum `ForgeBackend { Github(...), Dyn(...) }` so heterogeneous hosts stay
unboxed (AGENTS: enums before `dyn`).

The parallel `ci_host/*` dyn bridge is documented in
[`0049-ci-dyn-device-schema.md`](0049-ci-dyn-device-schema.md) (DONE).

## Device paths

Primary paths are `forge/` + [`ForgeOp`](../../crates/forge/src/op.rs) snake_case
(`strum` / serde). Two `ForgeHost` methods share an op for approval but use
distinct paths so an extension can implement them separately.

| Device path | `ForgeOp` (approval) | `ForgeHost` method | Args (JSON) | Result (JSON) |
|---|---|---|---|---|
| `forge_host/repo_view` | `repo_view` | `view_repo` | `{ "repo": RepoRef }` | `Repository` |
| `forge_host/file_read` | `file_read` | `read_file` | `{ "query": FileQuery }` | `FileBody` (`content` as serde bytes) |
| `forge_host/change_request_view` | `change_request_view` | `view_change_request` | `{ "repo": RepoRef, "number": u64 }` | `ChangeRequest` |
| `forge_host/change_request_diff` | `change_request_view` | `change_request_diff` | `{ "repo": RepoRef, "number": u64 }` | string (`Str`) |
| `forge_host/issue_view` | `issue_view` | `view_issue` | `{ "repo": RepoRef, "number": u64 }` | `Issue` |
| `forge_host/list_comments` | `change_request_view` or `issue_view` from `kind` | `list_comments` | `{ "repo": RepoRef, "number": u64, "kind": ResourceKind }` | `Comment[]` |
| `forge_host/list_checks` | `list_checks` | `list_checks` | `{ "repo": RepoRef, "target": CheckTarget }` | `ForgeChecks` |
| `forge_host/search_change_requests` | `search_change_requests` | `search` | `{ "query": SearchQuery }` | `SearchPage` |
| `forge_host/search_issues` | `search_issues` | `search` | `{ "query": SearchQuery }` | `SearchPage` |
| `forge_host/search_code` | `search_code` | `search` | `{ "query": SearchQuery }` | `SearchPage` |
| `forge_host/search_commits` | `search_commits` | `search` | `{ "query": SearchQuery }` | `SearchPage` |
| `forge_host/search_repos` | `search_repos` | `search` | `{ "query": SearchQuery }` | `SearchPage` |
| `forge_host/change_request_create` | `change_request_create` | `create_change_request` | `{ "draft": ChangeRequestDraft }` | `ChangeRequest` |
| `forge_host/change_request_checkout` | `change_request_checkout` | `checkout_change_request` | `{ "request": CheckoutRequest }` | `CheckoutPlan` (vendor data only: `repo`, `number`, `clone_url`, `base_ref`, `head_ref`, `head_sha` — **no** `worktree`) |
| `forge_host/change_request_push` | `change_request_push` | `push_change_request` | `{ "request": PushRequest }` | `PushPrep` (vendor data only: `repo`, `number`, `clone_url`, `head_ref` — **no** worktree) |
| `forge_host/issue_create` | `issue_create` | `create_issue` | `{ "draft": IssueDraft }` | `Issue` |

Types are the serde shapes of `omp_forge`. Prefer those structs; do not invent
a parallel DTO vocabulary unless a field cannot serialize (none today except
documenting `FileBody.content` as bytes).

### Checkout / push handoff (ADR 0049 D2.4)

Dyn devices return **plan / push-prep** JSON only. `DynForgeAdapter` (and the
in-core `GithubForgeAdapter` arm) then call forge-neutral
`crates/envd/src/forge_worktree.rs`, which performs fetch, worktree creation
under the repository mutation lock, and push via `omp-vcs`.
[`ForgeHost::checkout_change_request`](../../crates/forge/src/host.rs) /
[`push_change_request`](../../crates/forge/src/host.rs) still return
`CheckoutReceipt` / `PushReceipt` after core runs — those receipts carry the
`worktree` path core created. Vendor adapters never invent a worktree path.

## Registration seam

`register_dyn_forge_host(builder, host, client, project_root, worktree_root)`
registers `ForgeBackend::Dyn(DynForgeAdapter::new(…))` for an ASCII host name
(e.g. `gitlab.com`, `github.com`). The roots are required so checkout/push can
run core `forge_worktree` after the device returns a plan.

`ForgeDeviceClient` is the injectable invoke surface. Production uses
`LiveForgeDeviceClient` (late-bound `ForgeDeviceInvoker`);
`DeviceControlFactory::forge_invoker` looks up mounted leaves and dispatches
`omp.devices.call` (same destination as `DeviceControlFactory::invoke`, via
`NestedCallbackDispatcher::dispatch_host`). Tests may inject a fake client or
a recording invoker. `forge_router` always registers `gitlab.com` and
`github.com` on the Dyn arm. Additional hosts are discovered via adapter
host claims: operator convar `sv_forge_dyn_hosts`, adapter env
`GITLAB_HOST` / `GITHUB_HOST`, and optional catalog claims merged through
`ForgeDynHosts::with_catalog_claims` (D2.7: env-var names and canonical
hosts are adapter data). Catalog leaf late-registration is out of scope
(Delegated stays immutable; checkout host + these claims cover the Dyn arm).

## Evidence

Unit tests in `crates/envd/src/forge_adapter/dyn_forge.rs` prove Delegated
routes dyn hosts through a fake / live client and returns `ChangeRequest` /
`Issue` for `view_change_request` / `view_issue`. `forge_router` registers
`ForgeDynHosts` (always `gitlab.com` + `github.com`, plus `sv_forge_dyn_hosts`
/ `GITLAB_HOST` / `GITHUB_HOST`) even when the live client is unbound
(`Unavailable`, not `Unregistered`). Unlisted checkout hosts still register
on Dyn (honest Unavailable without mounts).

## GitLab + GitHub T2 (D2.8) status

- **Done (catalog mounts):** `extensions/forge/` owns `forge_host/*` leaves and
  host-dispatches to `omp_github` / `omp_gitlab`. Backends do not declare a
  competing `forge` parent.
- **Done (GitLab read + create):** `extensions/gitlab/` maps GitLab REST onto
  `omp_forge` shapes; credentials `GITLAB_TOKEN` / `GITLAB_HOST` /
  `GITLAB_API_URL`.
- **Done (GitHub read + create):** `extensions/github/` maps GitHub REST onto
  the same leaf set; credentials `GH_TOKEN` / `GITHUB_TOKEN` / `GITHUB_HOST` /
  `GITHUB_API_URL`. `github.com` is on the Dyn arm.
- **DONE (adapter host-claim discovery):** envd `ForgeDynHosts` registers Dyn
  hosts from always-`gitlab.com` + always-`github.com`, operator convar
  `sv_forge_dyn_hosts`, and adapter env `GITLAB_HOST` / `GITHUB_HOST`
  (plus optional `with_catalog_claims`). Checkout / inferred hosts in that
  set route to Dyn; forge and CI routers share the same claim set.
- **DONE (search leaves + list-URL parity):** `extensions/forge/` mounts
  `forge_host/search_change_requests` and `forge_host/search_issues` (host-dispatch to
  `omp_github` / `omp_gitlab`). `search_code` / commits / repos stay
  unmounted → Unavailable. List URLs (`issue://owner/repo?state=open`,
  `pr://…`) resolve through `ForgeHost::search` (neutral `state:` /
  `author:` / `label:` tokens in `SearchQuery.text`); rendered markdown is
  cached **without** etag (search has no HTTP validator). T2 CI +
  `github.com` CI on Dyn is DONE (see
  [`0049-ci-dyn-device-schema.md`](0049-ci-dyn-device-schema.md)). SessionHost
  bound-client threading for `forge@1` is DONE.
- **DONE (D2.4 checkout/push):** Dyn devices return `CheckoutPlan` /
  `PushPrep`; core `forge_worktree` fills receipts. `github.com` /
  `gitlab.com` mounts are live.
- **DONE (delete `github.rs`):** `ForgeBackend` is Dyn-only; in-core
  `GithubForgeAdapter` / `GithubService` removed. Intentional residue:
  Class C, autocomplete `GithubRefs`.
- **DONE (neutralize `github_url.rs`):** renamed+moved to `forge_url.rs`
  (`ForgeResolver` / `ForgeCredentialBridge` / `DEFAULT_FORGE_HOST`); no
  shims.
- **DONE (rename `github_adapter`):** crate module moved to `forge_adapter`;
  `dyn_forge.rs` / `dyn_ci.rs` filenames kept.
