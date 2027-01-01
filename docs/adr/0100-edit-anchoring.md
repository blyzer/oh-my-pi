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
cargo test --test edit_anchoring --quiet
rg -A5 "anchor|hashline|Session::stage" crates/edit
```

**Expected:** Non-zero matches with no direct `std::fs::write` outside authority.

**Status:** Proposed (test written and passing).
