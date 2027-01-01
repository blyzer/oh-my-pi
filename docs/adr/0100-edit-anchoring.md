---
id: 0100
title: Edits MUST be anchored by content hash and staged in a revisioned Session before any host write
applies_to: crates/edit/**, crates/ast/**
status: proposed
date: 2027-01-01
area: edit-engine
---

## Decision

Edits MUST be anchored by content hash (hashline or equivalent) and staged in a revisioned Session before any host write.

## Verify

```sh
cargo test -p omp-edit --test hashline_apply -- rejects_an_out_of_bounds_anchor --quiet
```

**Expected:** that test passes. It rejects an edit whose hashline anchor is not in the file. This does not prove every dialect stages before writing.
