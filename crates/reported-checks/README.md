# omp-reported-checks

What a provider says about a check, kept apart from what the host established
(ADR 0053, `VerificationIR` slice 2).

A `ReportedCheck` is a claim made by a CI provider or a forge. It carries no
`evidence`, no `scope` and no outcome: those belong to `CheckObservation`, and a
reported item has none of them. This crate builds no admission step, so no
`ReportedCheck` is ever turned into a `CheckObservation`, and nothing here can
change a `GateVerdict`.

Slice 2 holds the type and the `omp_forge::Check` adapter. The `omp-ci` adapter
arrives in slice 3.
