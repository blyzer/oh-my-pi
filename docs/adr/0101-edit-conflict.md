---
id: 0101
title: Conflict resolution MUST use typed rebase with three-way diff; never silent best-effort writes
applies_to: crates/edit/**
status: proposed
date: 2027-01-01
area: edit-engine
---

## Decision

Conflict resolution MUST use typed rebase (Fail/RebaseNonOverlapping/ForceReplace) with three-way diff over base/head/proposal; never silent best-effort writes.

## Verify

```sh
cargo test -p omp-edit --test hashline_apply -- recovery_rejects_a_changed_anchor recovery_rejects_ambiguous_duplicate_anchor_context --quiet
```

**Expected:** both tests pass. They reject a remapped edit when the anchor changed or the context is ambiguous. They do not prove Fail, RebaseNonOverlapping, and ForceReplace exist as named policies.
