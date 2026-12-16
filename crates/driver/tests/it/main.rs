//! Consolidated omp-driver integration harness: one test binary instead of one
//! per file.
//!
//! Each former tests/<name>.rs is the module <name> below. Test names change
//! only by that module prefix. The shared helpers in support/ are declared once
//! here, not once per file.

mod adr0085_composition_drift;
mod approval_authority;
mod configured_models;
mod delegated_prompt;
mod delegated_resolver;
mod detached_terminal;
mod discovered_models;
mod discovery_refresh;
mod first_run_discovery;
mod gateway_credential_authority;
mod hub_sessions;
mod memory_reflect;
mod plugin_commands;
mod plugin_hooks;
mod project_cfg_authority;
mod provider_rejection_surfaces;
mod remote_build;
mod session_attach_uds;
mod session_submit;
mod shared_auth_stack;
mod subagent_cfg;
mod subagent_depth_gate;
mod support;
mod v1_import_system_prompts;
mod vendor_env_credentials;
mod verification_evidence;
mod verification_native;
mod verification_policy;
mod verification_snapshot;
mod workpool_producer;
mod workpool_scheduler;
mod workspace_trust_gates;
