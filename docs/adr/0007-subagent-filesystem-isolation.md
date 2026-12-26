# 0007. Subagents get a copy-on-write view and return a diff

Status: accepted
Date: 2026-09-02
Area: runtime

## Context

The host/sandbox boundary (0006) is usually discussed as host versus VM. The multiplexed-workspace
row of the envelope (0001) raises the same question one layer down: many agents share one
workspace, and a child that writes into the parent's working tree is mutating the parent's authority
directly.

The common answer, `git worktree`, isolates tracked files only. Untracked build output, generated
files, dependency directories, local config, and anything gitignored are either missing from the
child (so its builds fail) or shared with the parent (so its writes collide). The child therefore
starts in a workspace that is neither the parent's nor a faithful copy.

`pi-iso` established the working alternative: give each child a copy-on-write view of the whole
workspace. The backend is whatever the filesystem offers — APFS clonefile, btrfs, ZFS, overlayfs,
ProjFS on Windows — with a plain copy as the fallback. The child diverges freely; when it finishes,
the parent receives a diff.

## Decision

- A subagent that may write MUST receive its own view of the workspace, not of the tracked subset
  only. The implemented view is every tracked file plus every untracked file that is not
  gitignored (hidden files included, `.git` excluded), captured as a content-addressed manifest
  of the live workspace generation. Gitignored paths (build output, dependency directories) are
  not copied. The gitignore allowlist stays empty by decision (2026-11-01), so this is the rule, not an open gap; a child that needs them must restore them itself.
- The view is created per file. Each file is cloned copy-on-write where the filesystem supports
  it (APFS `clonefile` on macOS, `FICLONE` reflink on Linux) and copied otherwise. The copy
  fallback never shares a writable inode with the parent. This is the only implemented isolation
  mechanism. Other mechanisms (btrfs or ZFS snapshots, overlayfs, ProjFS, block clone, a git
  worktree or recursive-copy backend) are future targets, not current behavior, and no setting
  selects among backends. The child cannot observe which path was taken.
  *(Superseded in part by [ADR 0071 amendment 2026-12-14](0071-subagent-isolation.md#amendment-2026-12-14-owner-ovnfs-adopted-as-opt-in): the OVNFS isolation backend is adopted as opt-in through an extension adapter. The other mechanisms listed here remain future targets.)*
- The child MUST NOT share the parent's mutable authority. It never writes into the parent's tree;
  it writes into its view.
- The child's result MUST be returned as changes — a content-addressed patch or a retained branch —
  which the parent applies or merges under its own policy. Whether to apply is the parent's
  decision, made after the child has settled.
- The isolation is the filesystem form of 0006: the parent is the host, the child's view is the
  sandbox, the diff is the bounded stream crossing back.

## Consequences

- Parallel children can edit overlapping files without corrupting each other; conflicts surface as
  a merge decision at the parent, not as interleaved writes.
- Children see tracked and untracked non-ignored files, so work on new files in progress is
  visible. Gitignored build output and dependency directories are not in the view (see Decision).
- A child that fails or is cancelled leaves nothing in the parent's tree; its view is discarded or
  retained for inspection.
- Prohibited: children spawned with direct write access to the parent workspace when isolation is
  available. Prohibited: worktree-only isolation presented as full isolation.
- Cost accepted: a copy fallback on filesystems without CoW is slow and space-hungry for large
  workspaces. That cost is paid by the fallback, not by weakening the rule; creation refuses an
  untracked tree over the snapshot budget rather than copy it unbounded.
- Cost accepted: the parent must own merge and conflict policy. That is where it belongs.

## Amendment (2026-10-04)

The owner decided to bring this record in line with the code. The decision originally said the
backend is whatever the filesystem offers (APFS, btrfs, ZFS, overlayfs, ProjFS) and that backend
choice is a setting. Only per-file reflink with a copy fallback is implemented. The other
mechanisms stay as possible future targets and are no longer described as selectable. The
`sv_task_isolation_mode` convar and its `TaskIsolationMode` enum
(`crates/driver/src/subagent/settings.rs`) advertised backends that have no implementation, and
nothing selected a backend from them. The follow-up code change deleted the convar, the enum and
`TaskIsolationSettings::mode` outright rather than trimming the enum: once the unimplemented
backends were gone only `none` and `auto` remained, and neither selected anything, so the convar
changed nothing observable (`none` never disabled isolation). The rest of the decision stands:
every writing child works in its own view and returns a patch or branch that the parent applies
under its own policy.

## Amendment (2026-11-12): parallel isolation, integration conflicts and the term OVNFS

Owner direction, 2026-11-12 (roadmap P3): independent ADW phases run concurrently, each in its own isolated workspace, their produced artifacts are tracked, and integration conflicts are detected so changes are reviewed and integrated without silently overwriting one another.

- The decision above already gives each writer a copy-on-write view and returns a content-addressed patch or branch. The addition: the parent integrates patches one at a time through the coordinator (ADR 0039 B12); two patches that touch the same path or the same hunk are an integration conflict that is reported, never resolved by last-writer-wins. A conflict creates a work item for a human or an executor under ADR 0052; it does not retry silently.
- Each view records its base manifest digest, so a patch is applied only to a workspace generation it can be checked against.
- Parallelism needs a concurrent ADW driver (`Step::Wait` currently ends the run, ADR 0051 Context); that is roadmap P3 and is not implemented.
- *(Superseded 2026-12-14 by [ADR 0071 amendment](0071-subagent-isolation.md#amendment-2026-12-14-owner-ovnfs-adopted-as-opt-in): OVNFS is adopted as opt-in behind an extension isolation adapter; the proposal text below is historical.)* **OVNFS** is §stencil-hq/ovnfs§ (Go, public; owner-supplied 2026-11-12; README read, source not read). Per its README it gives agents isolated, copy-on-write views of any folder, a git repository or not, opened without copying it. The agent works in the checkout, the owner reviews with §ovnfs diff§ and merges back with a three-way §ovnfs apply§. Checkouts can be snapshotted, forked and attached to another machine, where content arrives on first read (§ovnfs attach§, §send§, §push§). One daemon serves every checkout as folders of a single mount: NFSv3 on macOS, FUSE on Linux (needs §fusermount3§), SMB or WinFsp on Windows; no root. It is the same shape as this record's decision (a view per writer, a diff back, the parent applies), delivered as an external daemon.
  - **How it fits OMP2 (proposal, unverified):** an isolation backend behind the existing view interface, selected by a setting, as this record's "future targets" already allow for overlayfs and snapshots; not a replacement for the built-in clone-based view. The coordinator drives §new§, §diff§, §apply§, §rm§ and §prune§ per phase (ADR 0051 workspace reference; the conflict rule above is the §apply§ three-way merge). It would be an extension, because it is a vendor tool in Go with a mount daemon (ADR 0049).
  - **Open before design:** the Go and daemon dependency and its license (§LICENSE§ not read); NFS loopback and FUSE behavior under §omp-sandbox§; whether §ovnfs apply§ conflicts surface as data OMP can route; behavior of the §.git§ directory and gitignored paths (ADR 0007's open gap); Windows. None of these was tested.
- Sandbox providers that fork copy-on-write from a snapshot and can pause to disk (the owner's reference: Vibemon, `stencil-hq/vibemon`, an E2B-API microVM platform, [ext] README) fit the view/sandbox role here as an execution-backend extension (ADR 0052 D8); fit is unverified.

## Status in omp

**Status: Partially implemented.** Every subagent gets a copy-on-write workspace and returns a patch or branch, with per-file reflink and a copy fallback as the only backend. Decided 2026-11-01: the gitignore allowlist is empty, so gitignored files are not copied. That is the rule, not an open gap. (Verified 2026-10-05 against `omp2` at `6bfa10e313`, after the convar cleanup.)

Audit 2026-12-26 (by reading code, not run): the ADR 0007 OV1/OV2 provider seam has since landed. `IsolationProvider`/`IsolationProviders` (`crates/envd/src/workspace/isolation.rs`), `CreateWorktree.provider` and `sv_task_isolation_provider` (`crates/driver/src/subagent/isolation_provider.rs`, default empty) exist. Production composes only the built-in view (`crates/envd/src/server/session.rs:452`, `:807`) and nothing outside tests calls `register`, so reflink with copy fallback is still the only backend and any other provider id is refused.

- Integration conflicts (D18): the typed merge refuses a patch that touches a path the parent already changed since the child's base, for example through an earlier-integrated sibling patch. The result is a `CONFLICT_REASON_PATH_OVERLAP` conflict (`merge_by_kind`, `crates/envd/src/workspace/operations/merge.rs`) and nothing applies (ADR 0073 D8). The unit is the path: two children editing different hunks of one file still conflict. Proof: `second_child_touching_an_integrated_path_is_refused_not_overwritten` and `second_child_editing_another_hunk_of_an_integrated_file_is_refused` in `merge_tests.rs`. A concurrent ADW driver (P3) is not started.
- Isolation and return path: `create_isolation`/`finish_isolation`/`discard_isolation` in `crates/driver/src/subagent/spawn.rs` call `CreateWorktree`/`MergeWorktree`. `run_child` creates an isolated root for every composed child unconditionally (comment in `run_child`). The result is an `artifact://sha256/...` patch or a retained branch, applied only when `isolation.apply` allows.
- Environment side: `crates/envd/src/workspace/operations.rs::create_worktree` snapshots the live workspace, then clones each manifest entry with `clone_file_cow`: `clonefile` (macOS) or `FICLONE` (Linux), falling back on `ENOTSUP`/`EXDEV` (macOS) or `EOPNOTSUPP`/`EXDEV`/`ENOTTY`/`EINVAL` (Linux) to `hardlink_copy_fallback`, which probes a hard link and immediately replaces it with a copy, or plain `fs::copy`; other platforms always take the copy path. It refuses an oversize untracked tree (`IsolationBaselineTooLargeError`). Proof: `crates/e2e/tests/p9_isolation.rs`.
- Gitignored files: the snapshot walk in `snapshot_at` runs with `.gitignore(true)` and `.skip_git(true)` (`operations.rs`, `snapshot_at`), so gitignored files are not in the manifest and are not copied. Untracked non-ignored files and hidden files are included. The owner decided on 2026-11-01 that the allowlist stays empty: no gitignored path is safe to copy. Do not add one without a new decision.
- Removed, inert convar: `sv_task_isolation_mode` and `TaskIsolationMode` declared `none`, `auto`, `apfs`, `btrfs`, `zfs`, `reflink`, `overlayfs`, `projfs`, `block-clone` and `rcopy`, yet `CreateWorktree` carries no backend field (`crates/proto/proto/omp/env/v1/env.proto`) and the only reader set the hook payload's `worktree` flag. They are deleted, with the v1 import mapping for `task.isolation.enabled` and `isolation.backend` (those v1 keys now import as unmapped comments). The `SubagentSpec` hook payload now reports `worktree: true` and the configured merge strategy for every child, matching `run_child`. `sv_task_isolation_apply`, `sv_task_isolation_merge` and the opt-in `sv_task_isolation_provider` are the live isolation settings. The `IsolationBaselineTooLargeError` message no longer advises `task.isolation.mode: none`, which never disabled isolation. The task tool's `isolated` parameter stays on the wire as a hint that does not change whether a view is created.

## References

- The Harness Playbook, "The runtime" — "Subagents cross the same boundary"
- `pi-iso` (prior art: CoW workspace views for pi subagents)
- 0006 (host/sandbox rule), 0010 (subagents as jobs), 0001 (multiplexed-workspace row)
- `crates/driver/src/subagent/settings.rs`, `crates/envd/src/workspace/operations.rs`,
  `crates/envd/src/lib.rs` (`isolated`), `crates/driver/src/subagent/spawn.rs`
  (child-kernel spawn; the retained-run-state file `crates/agent/src/subagent.rs`
  was removed by `d98ed242f5`), `crates/e2e/tests/p9_isolation.rs`

## Amendment (2026-12-16)

Two citations in `Status in omp` point at the wrong lines. The rules they support are unchanged.

- The comment that `run_child` isolates every composed child unconditionally is at `crates/driver/src/subagent/spawn.rs:542` (`run_child` itself is at `:983`), not `:874`.
- The snapshot walk's `.gitignore(true)` and `.skip_git(true)` are at `crates/envd/src/workspace/operations.rs:1179-1180`, inside `snapshot_at` (`:1150`), not around line 779.

## Amendment (2026-12-17): D18 path-overlap refusal; P3, OV3 and OV4 held

Council ruling 2026-12-16 (EGM):

- D18 proceeds alone. Integration conflicts between isolated children are refused by the merge in `crates/envd/src/workspace/operations/merge.rs`: a child path the parent has changed since the child's base, to a result that differs from the child's, is a conflict with the new `ConflictReason` `CONFLICT_REASON_PATH_OVERLAP` (`env.proto`, value 8). It was reported as `PATH_CHANGED` before. The merge never picks a winner and one conflict blocks the whole apply. The conflict is data for the coordinator to route as a work item (ADR 0052); it does not retry silently. Two children that touch different paths both integrate.
- P3, the concurrent ADW driver, does not start in this round. Starting it is an ADR 0070 reopen trigger (owner 2026-12-10), a reopen needs a new record with slices (ADR 0070 D4), and no consumer needs concurrent phases now: the 0070 X9 density row is unmeasured.
- OV3 and OV4 are human-only. The owner supplies access to the ovnfs repository and accepts its Go daemon `LICENSE`; accepting third-party licence terms is not delegable. OV4 gates release of the adapter, not the seam, so OV1 and OV2 proceed.
