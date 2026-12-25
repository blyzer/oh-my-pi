# Archive: 2026-12-14 leftovers

This branch is an archive, never to be merged. It keeps two single-copy items found
on 2026-12-25 while cleaning up local folders. Everything else in those folders was
already landed in `omp2` or superseded.

- `confined-children-alt-design.patch` (+ `.meta`): an uncommitted alternative fix,
  saved from worktree `/private/tmp/ConfinedChildrenFix` (branch
  `fix/confined-children-under-bwrap`, base 2ff0dbec05). It attests the eval child's
  parent from kernel facts (`ParentAttestation`: envd is the parent, or a
  `--die-with-parent` launcher is pid 1 of the child's pid namespace and the
  parent-death signal is SIGKILL) and raises loopback inside the sandbox
  (`ensure_loopback_up`). The same bugs were fixed differently by #1001 and #1002.
  Kept as a design record.
- `ci-linux-mode-runner-guide.md`: a runbook for a dedicated macOS runner user, from
  `~/repositories/omp-work`. Recorded nowhere else; probably obsolete.
