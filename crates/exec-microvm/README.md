# omp-exec-microvm

MicroVM execution backend prototype for `omp-exec`.

## Structural philosophy

This crate keeps the ADR 0086 backend work separate from the backend-neutral
execution contract and its production composition. The backend is not part of
the production execution stack until the ADR's implementation and verification
gates are satisfied.

## IsoBox opt-in

IsoBox is not a dependency and not the default. Install [can1357/isobox](https://github.com/can1357/isobox), then set `OMP_MICROVM_ADAPTER=isobox` or construct `MicroVMBackend::with_isobox`. A missing `isobox` binary is a refusal. IsoBox is a host sandbox (Seatbelt, gVisor, or AppContainer), not a Firecracker MicroVM.
