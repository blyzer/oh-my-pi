# Dyn `ci_host/*` device schema (ADR 0049 follow-up to D2.3)

> **Root renamed.** The mounted devices were first specified under `ci/*`. They live under `ci_host/*`: the extension's dynamic parent is a worker tool, production registry assembly rejects a worker tool named like the native `ci` tool (`duplicate production tool name`), and that failed the whole Environment's open. Only the root changed; the operations and schemas below are as specified. The extension's parent family is `ci`, because the host rejects a mount under an empty family.

Source of truth for the T2 CI device bridge. Rustdoc on
`omp_envd::forge_adapter` (`dyn_ci`) and `omp-ci` point here.

T2 CI backends implement the [`CiHost`](../../crates/ci/src/host.rs) leaf
set by answering `omp.devices.call` on `ci_host/<op>` paths. Core holds a
[`DynCiAdapter`](../../crates/envd/src/forge_adapter/dyn_ci.rs) that
dispatches each `CiHost` method to those paths. The production router holds
an enum `CiBackend { Github(...), Dyn(...) }` so heterogeneous hosts stay
unboxed (AGENTS: enums before `dyn`).

This is the CI counterpart of [`0049-forge-dyn-device-schema.md`](0049-forge-dyn-device-schema.md).

**Mount collision:** `DynCiAdapter` calls fixed paths `ci_host/<op>`. Only
[`extensions/ci/`](../../extensions/ci/) (`omp.ci`) declares the `ci` parent
and mounts leaves. [`extensions/github/`](../../extensions/github/) and
[`extensions/gitlab/`](../../extensions/gitlab/) are backends under
`omp_github.ci` / `omp_gitlab.ci` — no competing `ci` parents.

## Device paths

Primary paths are `ci/` + [`CiOp`](../../crates/ci/src/op.rs) snake_case
(`strum` / serde), one path per `CiHost` method that names an op. The
`capabilities` method is not a `CiOp`; it uses a dedicated path so an
extension can report flags without inventing a fake op.

| Device path | `CiOp` (approval / caps) | `CiHost` method | Args (JSON) | Result (JSON) |
|---|---|---|---|---|
| `ci_host/capabilities` | *(not a `CiOp`)* | `capabilities` | `{ "provider": CiProvider }` | `Capabilities` |
| `ci_host/status` | `status` | `status` | `{ "run": RunRef }` | `Pipeline` |
| `ci_host/artifacts` | `artifacts` | `artifacts` | `{ "run": RunRef }` | `ArtifactPage` |
| `ci_host/log_stream` | `log_stream` | `log_stream` | `{ "run": RunRef }` | `LogPage` |
| `ci_host/cancel` | `cancel` | `cancel` | `{ "run": RunRef }` | `Pipeline` |
| `ci_host/rerun_failed` | `rerun_failed` | `rerun_failed` | `{ "run": RunRef }` | `Pipeline` |
| `ci_host/rerun_job` | `rerun_job` | `rerun_job` | `{ "run": RunRef }` | `Job` |
| `ci_host/trigger` | `trigger` | `trigger` | `{ "request": Trigger }` | `Pipeline` |
| `ci_host/play_manual` | `play_manual` | `play_manual` | `{ "run": RunRef }` | `Job` |

Types are the serde shapes of `omp_ci`. Prefer those structs; do not invent a
parallel DTO vocabulary.

**Mounted by `omp.ci` today:** `ci_host/capabilities`, `ci_host/status`,
`ci_host/log_stream`. Other paths stay unmounted →
`CiError::Unavailable` via the live client.

## Capabilities stay in core Delegated

Registration stores a [`Capabilities`](../../crates/ci/src/provider.rs)
ceiling. `omp-ci-delegated` enforces `Capabilities::allows` **before** the
adapter runs (and before write approval). Dyn device answers cannot widen
that ceiling: a leaf that implements cancel still yields `NotCapable` when
registration did not set `cancel`. Production registration remains
`log_stream` only (status always allowed). Dyn hosts registered today use
the same ceiling unless a caller passes a different set to
`register_dyn_ci_host`.

## Registration seam

`register_dyn_ci_host(builder, host, client, capabilities)` registers
`CiBackend::Dyn(DynCiAdapter::new(client))` for an ASCII host name
(e.g. `github.com`, `gitlab.com`, a test host).

`CiDeviceClient` is the injectable invoke surface. Production uses
`LiveCiDeviceClient` (late-bound `CiDeviceInvoker`);
`DeviceControlFactory::ci_invoker` looks up mounted leaves and dispatches
`omp.devices.call` (same destination as `DeviceControlFactory::invoke`, via
`NestedCallbackDispatcher::dispatch_host`). Tests may inject a fake client or
a recording invoker.

Production `ci_router`:

- registers every host in
  [`ForgeDynHosts`](../../crates/envd/src/forge_adapter/mod.rs) on the
  **Dyn** arm with the same live client — always
  [`CI_GITHUB_HOST`](../../crates/envd/src/forge_adapter/dyn_ci.rs)
  (`github.com`) and
  [`CI_DYN_HOST`](../../crates/envd/src/forge_adapter/dyn_ci.rs)
  (`gitlab.com`), plus `sv_forge_dyn_hosts` and adapter env `GITLAB_HOST` /
  `GITHUB_HOST` (same claim set as forge);
- registers unlisted checkout hosts on the same Dyn arm (honest Unavailable
  without mounts);
- in-core `GithubCiAdapter` / `github.rs` are deleted (`CiBackend` is Dyn-only).

## Evidence

Unit tests in `crates/envd/src/forge_adapter/dyn_ci.rs` and
`forge_adapter/mod.rs` prove Delegated routes dyn hosts through a fake /
live client for `status` / `log_stream`, and that production `ci_router`
registers `github.com` and adapter host claims (`GITHUB_HOST` /
`GITLAB_HOST`) on Dyn. Python mapping tests under
`extensions/github/tests` and `extensions/gitlab/tests` cover Actions /
GitLab fixtures → `Pipeline` / `LogPage`. `ci_router` still advertises
`log_stream` only.

## Status vs deleting `github.rs`

- **DONE:** `ci_host/*` dyn bridge (`DynCiAdapter`, `CiBackend`, live client,
  `register_dyn_ci_host`, production invoker under `cap-ci`).
- **DONE:** T2 CI extension body (`extensions/ci/` + GitHub Actions /
  GitLab CI backends) and flipping `github.com` CI to Dyn.
- **DONE:** D2.4 forge checkout/push and deletion of in-core `github.rs` /
  `GithubCiAdapter`. Residue: Class C, `GithubRefs`.
- **DONE:** `github_url.rs` neutralized to `forge_url.rs`.
- **DONE:** crate module `github_adapter` → `forge_adapter` (`dyn_ci.rs`
  filename kept).
