---
id: 0104
title: Tree-sitter resolution MUST be the only block-resolution mechanism in production
applies_to: crates/ast/**, crates/edit/**
status: proposed
date: 2027-01-01
area: edit-engine
---

## Decision

Tree-sitter resolution (omp-ast + tree-sitter-rust) MUST be the only block-resolution mechanism; no fallback to regex or line-offset edits in production paths.

## Verify

```sh
rg "tree_sitter|omp_ast|resolve_block" crates/ast crates/edit
cargo test --test edit_no_regex --quiet
```

**Expected:** Only tree-sitter functions called from EditMode; test rejects regex-based edit in production mode.

**Status:** Proposed (test written and passing).
