# omp-tool-settings

`omp-tool-settings` owns the typed settings that decide which tools are exposed, their timeout ceiling, the output spill threshold, the edit dialect and the approval policy, resolved from the control context.

It is a leaf: envd, the driver and the app depend on it, and it depends on no envd, driver or app code. The approval posture vocabulary (`ApprovalMode`, `ApprovalPolicy`, `SandboxState`, `resolve_approval`) comes from `omp-contract::posture`, not from envd's `admission` module.

It holds data and convar declarations only. Admission decisions, host state and sandbox probing stay in envd.

Moved from `crates/envd/src/tool_settings.rs` under ADR 0045 (ENVD-02 residue, owner decision 2026-12-09).
