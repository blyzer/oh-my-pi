//! Consolidated omp-app integration harness; one binary links the embedded
//! `CPython` image once instead of once per test file.
//!
//! Each former crates/app/tests/<name>.rs is the module <name> below. Test
//! names change only by that module prefix; no test is dropped.

mod acp_spine;
mod adw_cfg;
mod anonymize_cli;
#[cfg(unix)]
mod attach_client;
#[cfg(all(feature = "cap-browser", any(target_os = "linux", target_os = "macos")))]
mod browser_relay_token;
mod config;
#[cfg(unix)]
mod config_device_allowlist;
#[cfg(unix)]
mod env_process_protocol;
mod envd_contract;
#[cfg(unix)]
mod envd_documents;
mod envd_policy;
#[cfg(windows)]
mod envd_windows;
#[cfg(unix)]
mod envd_workspace;
mod export_cwd;
mod ext_publish_scan;
mod keybindings;
mod process_smoke;
mod rpc_spine;
#[cfg(target_os = "linux")]
mod sandbox_child;
mod session_import;
mod stock_sdk_clients;
#[cfg(unix)]
mod tool_worker;
#[cfg(windows)]
mod windows_named_pipe;
mod worker_child;
mod worktree_query;
mod zz_sizes;
