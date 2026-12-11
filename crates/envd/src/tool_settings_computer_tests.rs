//! Approval proof for a `read_only` `computer` call. It needs envd's computer
//! host (`ComputerSessionHost`, `BlobHost`), so it lives here rather than in
//! `omp-tool-settings`, which must not depend on envd.

use omp_con::Ctx;
use omp_contract::posture::{
	ApprovalMode, ApprovalPolicy, ApprovalTier, SandboxState, SandboxUnavailable,
};
use omp_core::sf;
use omp_tool::Confinement;
use omp_tool_settings::ToolSettings;

use crate::{blobs::BlobHost, computer::ComputerSessionHost};

/// A `read_only` `computer` call is judged by its narrowed envelope, which
/// keeps capture, accessibility and clipboard reads and loses input, and
/// still asks exactly as every `computer` call did: desktop reads rank as
/// `exec` until the owner decides how they are approved. Only an explicit
/// `yolo` runs it unprompted.
///
/// The host is `omp-desktop`, so this proof exists only with `cap-computer`.
#[cfg(feature = "cap-computer")]
#[test]
fn a_read_only_computer_call_keeps_the_exec_tier() {
	let scratch = tempfile::tempdir().expect("scratch");
	let host = ComputerSessionHost::new(BlobHost::open(scratch.path()).expect("blobs"), &Ctx::new());
	let mut registry = omp_tool::Registry::new();
	registry
		.register(omp_tools::computer::tool(host), omp_tool::Presentation::Slot, omp_tool::Claims {
			precedence: omp_tool::Precedence::DEFAULT,
			claimant:   sf!("test/computer"),
			replaces:   None,
		})
		.expect("computer registers");
	let effects = registry
		.invocation_effects(
			"computer",
			r#"{"action":"run","code":"await desktop.clipboardRead()","read_only":true}"#,
		)
		.expect("a read-only envelope");
	let desktop = effects.desktop.expect("desktop reads");
	assert!(desktop.capture && desktop.accessibility && desktop.clipboard && !desktop.input);
	let decide = |settings: &ToolSettings, sandbox| {
		let decision = settings.approval_for("c", "computer", &effects, Confinement::Host, sandbox);
		(decision.tier, decision.mode, decision.policy)
	};
	let unavailable = SandboxState::Unavailable { cause: SandboxUnavailable::BackendUnavailable };
	for sandbox in [SandboxState::Active, SandboxState::Off, unavailable] {
		assert_eq!(
			decide(&ToolSettings::default(), sandbox),
			(ApprovalTier::Exec, ApprovalMode::Write, ApprovalPolicy::Prompt),
			"default posture with sandbox {sandbox:?}"
		);
	}
	for mode in [ApprovalMode::AlwaysAsk, ApprovalMode::Write] {
		let settings = ToolSettings::default().with_approval_mode_override(Some(mode));
		assert_eq!(
			decide(&settings, SandboxState::Active),
			(ApprovalTier::Exec, mode, ApprovalPolicy::Prompt)
		);
	}
	let explicit = ToolSettings::default()
		.with_workspace_trust(omp_ext::workspace_trust::WorkspaceTrust::Trusted)
		.with_approval_mode_override(Some(ApprovalMode::Yolo));
	assert_eq!(
		decide(&explicit, SandboxState::Active),
		(ApprovalTier::Exec, ApprovalMode::Yolo, ApprovalPolicy::Allow)
	);
}
