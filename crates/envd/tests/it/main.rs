//! Consolidated omp-envd integration harness: one test binary per crate, so a
//! rebuild links once instead of once per file.

mod browser_relay_contract;
mod control_authority;
mod credential_secret_authority;
mod declared_scheme_fold;
mod declared_scheme_s3;
mod declared_scheme_s4;
mod declared_scheme_s5;
mod declared_scheme_write_approval;
mod device_hook_authority;
mod docserver_authority_client;
mod docserver_lsp_supervisor;
mod docserver_terminal_stream;
mod document_config_root;
mod domain_control_router;
mod durable_schedules;
mod exec_local_backend;
mod host_owner_backends;
mod manifest_control_declarations;
mod mcp_control_resolver;
mod policy_placement_params_authority;
mod production_control_factory;
mod provider_regime_service_authority;
mod ui_telemetry_jobs_authority;
mod workspace_capture;
mod workspace_snapshot_protocol;
