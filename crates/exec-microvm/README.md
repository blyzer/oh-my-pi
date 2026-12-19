# omp-exec-microvm

MicroVM execution backend prototype for `omp-exec`.

## Structural philosophy

This crate keeps the ADR 0086 backend work separate from the backend-neutral
execution contract and its production composition. The backend is not part of
the production execution stack until the ADR's implementation and verification
gates are satisfied.