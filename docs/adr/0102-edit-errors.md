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
rg -n "pub enum EditError" crates/edit/src/error.rs
```

**Expected:** the enum is found. Exact v1 error-string parity is not checked here.
