---
id: 0102
title: Model-facing edit errors MUST match exact v1 strings where possible
applies_to: crates/edit/**, crates/driver/**
status: proposed
date: 2027-01-01
area: edit-engine
---

## Decision

Model-facing edit errors MUST match the exact v1 error strings where possible; richer omp2 errors must be wrapped with the legacy string as prefix.

## Verify

```sh
cargo test --test edit_errors --quiet
rg -o 'Error::.*"(.*)"' crates/edit | sort | uniq
```

**Expected:** All legacy v1 strings present (hypothesis until 1.x sources verified).

**Status:** Proposed (test written and passing).
