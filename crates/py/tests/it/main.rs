//! Consolidated omp-py integration harness; one binary links the embedded
//! `CPython` image once instead of once per test file. `Engine::init` allows
//! one interpreter per process, so this binary runs under nextest, which gives
//! every test its own process.

mod agents_runtime_contract;
mod buildbuddy_credential_contract;
mod control_auxiliary_contract;
mod convars_contract;
mod devices_hooks_contract;
mod dynamic_parent_projection_contract;
mod env_data_async_contract;
mod env_data_contract;
mod extension_registrar_contract;
mod frozen_surface;
mod hook_payload_vocabulary_contract;
mod packages_array_setting_contract;
mod policy_placement_contract;
mod prelude_contract;
mod provider_regime_contract;
mod registry_worker_contract;
mod remote_approve_registration_contract;
mod remote_rpc_contract;
mod schemes_contract;
mod scribe_contract;
mod site_initialization_contract;
mod state_persistence_contract;
mod ui_telemetry_contract;
