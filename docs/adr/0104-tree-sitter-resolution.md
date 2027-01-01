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
cargo test -p omp-edit --test hashline_apply -- syntax_helpers_use_omp_ast native_block_resolver_uses_real_syntax --quiet
```

**Expected:** both tests pass. They exercise `omp_ast` for syntax helpers and the native block resolver. They do not prove regex is absent from every production path.
