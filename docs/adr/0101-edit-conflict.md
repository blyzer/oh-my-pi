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
cargo test --test edit_conflict --quiet
rg "RebasePolicy|conflict|three_way" crates/edit
```

**Expected:** All three policies covered and overlapping edits produce typed error.

**Status:** Proposed (test written and passing).
