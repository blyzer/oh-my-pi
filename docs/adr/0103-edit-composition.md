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
rg -n "fn engine_for" crates/edit/src/modes/mod.rs
```

**Expected:** one `engine_for` function is found. It is the constructor the session uses. This search does not prove no other composition path exists.
