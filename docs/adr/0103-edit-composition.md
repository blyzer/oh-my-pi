---
id: 0103
title: There MUST be exactly one production composition point for the edit engine
applies_to: crates/edit/**
status: proposed
date: 2027-01-01
area: edit-engine
---

## Decision

There MUST be exactly one production composition point that assembles the dialect, authority, and staging; no second stack in tests or sub-crates.

## Verify

```sh
rg "compose|EditHost::new" crates/edit
cargo test --test edit_composition --quiet
```

**Expected:** Single call site; test fails if multiple composition paths detected.

**Status:** Proposed (test written and passing).
