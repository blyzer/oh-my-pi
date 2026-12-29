//! Resource-owning built-in tools for the OMP environment.
//!
//! Executors consume the same streaming invocation contract as extensions:
//! speculative preparation may begin while arguments arrive, while filesystem
//! and process effects remain behind the explicit commitment gate. Durable
//! payloads are revisioned truth and prompt parts are deterministic
//! projections.
// The `view!` macro expands absolute `::omp_tools::…` paths; alias the crate
// to itself so expansions inside this crate resolve identically.
extern crate self as omp_tools;

/// Closed built-in construction table and the installers that walk it.
pub mod roster;
pub use roster::{BuiltinToolIdentity, builtin_tool_identities};

/// Shared foreground-wait and managed-job transfer helpers.
pub mod auto_background;

/// Interactive user question picker.
pub mod ask;
/// Structural multi-target rewrites.
pub mod ast_edit;
/// Structural multi-target search.
pub mod ast_grep;
/// Supervised embedded browser automation.
pub mod browser;
/// Named durable workspace/session checkpoint and boundary-rewind tools.
pub mod checkpoint;
/// Native desktop capture, input, and accessibility.
pub mod computer;
/// Workspace-confinement and selector path utilities.
pub mod path;
mod render;
/// Typed policy projection owned by file tools.
pub mod settings;
/// Shared staged-proposal lifecycle for preview-producing tools.
pub mod staging;

/// Builds one typed renderer view tree from markup with child-level `for`,
/// `if`, and `match` control flow (see [`render::view`]).
pub use omp_macros::view;
pub use render::{BuiltinRendererIdentities, live_renderers, register_builtin_renderers};

/// CI pipeline tool. Compiled with `cap-ci`.
#[cfg(feature = "cap-ci")]
pub mod ci;
/// Read-only `config` device over the convar registry (ADR 0058 C1).
pub mod config_device;
/// Revisioned project debugger tool.
pub mod debug;
/// Bounded debugger snapshot renderers.
pub mod debug_render;
/// Stable dynamic device transport and catalog rendering.
pub mod device;
/// Schema-derived command-line mappings for dynamic devices.
pub mod device_ctl;
/// Limits on files that a tool changes itself.
pub mod direct_writes;
/// Hashline document transactions with speculative previews.
pub mod edit;
/// Editor write-backs that follow a durable commit (ADR 0037).
pub mod editor_sync;
/// Persistent Python evaluation.
pub mod eval;
/// Forge change-request and issue tool. Compiled with `cap-forge`.
#[cfg(feature = "cap-forge")]
pub mod forge;
/// Native renderer lifecycle fixtures for visual QA.
pub mod gallery;
/// Deterministic workspace path matching.
pub mod glob;
/// Hidden durable goal lifecycle tool.
pub mod goal;
/// Workspace byte and pattern search.
pub mod grep;
/// Peer, detached-job, and named-process coordination.
pub mod hub;
/// Durable lesson capture with optional managed-skill publication.
pub mod learn;
/// Revisioned project language-server tool.
pub mod lsp;
/// Isolated generated-skill create, update, and delete tool.
pub mod manage_skill;
#[cfg(all(test, target_os = "linux"))]
mod marked_process;
/// Typed Mnemopi recall, reflect, and retain tools.
pub mod memory;
/// Typed Mnemopi mutation tool.
pub mod memory_edit;
/// Structured child-output validation against caller-provided JSON Schemas.
pub mod output_schema;
/// Reads across local and special sources.
pub mod read;
/// Remote build contract for one approved remote `just` recipe run.
pub mod remote_build;
/// Review finding parsing and priority normalization.
pub mod review;
/// Long-tail repository security scan device.
pub mod security_scan;
/// Persistent-session shell execution.
pub mod shell;
/// Pre-authorization guidance for shell intents served by dedicated tools.
pub mod shell_intercept;
/// Internal-resource URI scanner used before environment execution.
pub mod shell_uri;
/// Child-agent runs over an injected host-side spawner.
pub mod task;
/// Private no-op reasoning scratch notes.
pub mod think;
/// Phased session task tracking.
pub mod todo;
/// Canonical provider-routed web search.
pub mod web_search;
/// Whole-file writes.
pub mod write;
/// Structured subagent result submission.
pub mod yield_tool;
