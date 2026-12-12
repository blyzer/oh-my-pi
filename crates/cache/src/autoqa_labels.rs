//! Advisory labels for stored `AutoQA` reports (ADR 0029 misattribution
//! filter).
//!
//! Labels classify a report; they never delete, hide, reorder or reject one.
//! ADR 0029 prohibits silently dropping agent complaints, so a label is
//! metadata a reviewer reads beside the report. The classifier is a pure
//! function over [`ReportText`].
//!
//! Only rules R1 and R2 of the 2026-12-11 filter draft are implemented. R3 to
//! R5 are deferred until structured `report_issue@1` rows exist to measure them
//! against.

/// Advisory classification of one stored report.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AutoQaLabel {
	/// R1: the report quotes a harness error, so it is kept as signal and no
	/// later rule may flag it.
	KeptHarness,
	/// R2: the quoted failure comes from a child process or remote service, not
	/// the harness. Route it to the skill documentation or the tool owner; do
	/// not drop it.
	SuspectExternal,
}

impl AutoQaLabel {
	/// Stable wire and display name for the label.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::KeptHarness => "kept:harness",
			Self::SuspectExternal => "suspect:external",
		}
	}
}

/// The text of one stored report that the classifier reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReportText<'a> {
	/// Tool identity the report names, such as `bash` or a device path.
	pub tool:   &'a str,
	/// Projected (redacted) report body rendered as text.
	pub report: &'a str,
}

/// R1 tokens: errors raised by the harness itself.
const HARNESS_TOKENS: [&str; 8] = [
	"E_BAD_PAYLOAD",
	"E_NOT_FOUND",
	"E_OPERATION_MODE",
	"TypeError",
	"paths[1]",
	"unsupported field",
	"/file: is required",
	"Invalid arguments for omp",
];

/// R1 token `isError=false`: a result flagged successful while carrying a
/// failure.
const FALSE_ERROR_FLAG: &str = "isError=false";

/// R2 tokens: failure text produced by a child process or remote service.
const EXTERNAL_TOKENS: [&str; 3] = ["Unknown flag", "fatal: not a git repository", "exit 128"];

/// Classifies one report; `None` means no rule matched.
///
/// R1 is checked first and, when it matches, the report is only ever
/// [`AutoQaLabel::KeptHarness`]. R2 applies only to a report with no R1 token.
#[must_use]
pub fn classify(row: &ReportText<'_>) -> Option<AutoQaLabel> {
	let fields = [row.tool, row.report];
	if fields.iter().any(|field| mentions_harness_error(field)) {
		return Some(AutoQaLabel::KeptHarness);
	}
	if fields.iter().any(|field| mentions_external_failure(field)) {
		return Some(AutoQaLabel::SuspectExternal);
	}
	None
}

fn mentions_harness_error(text: &str) -> bool {
	HARNESS_TOKENS.iter().any(|token| text.contains(token))
		|| text.contains(FALSE_ERROR_FLAG)
		|| mentions_extension_failure(text)
}

/// `Extension ... failed`: the word `failed` occurs after `Extension`.
fn mentions_extension_failure(text: &str) -> bool {
	text
		.split_once("Extension")
		.is_some_and(|(_, rest)| rest.contains("failed"))
}

fn mentions_external_failure(text: &str) -> bool {
	EXTERNAL_TOKENS.iter().any(|token| text.contains(token))
}

#[cfg(test)]
mod tests {
	use super::*;

	const fn row<'a>(tool: &'a str, report: &'a str) -> ReportText<'a> {
		ReportText { tool, report }
	}

	#[test]
	fn r1_keeps_each_harness_error_token() {
		for token in HARNESS_TOKENS.iter().copied().chain([FALSE_ERROR_FLAG]) {
			let report = format!("tool failed: {token} on a valid call");
			assert_eq!(
				classify(&row("edit", &report)),
				Some(AutoQaLabel::KeptHarness),
				"token {token}"
			);
		}
	}

	#[test]
	fn r1_matches_extension_failure_in_order_only() {
		assert_eq!(
			classify(&row("edit", "Extension safety-guard failed on apply")),
			Some(AutoQaLabel::KeptHarness)
		);
		assert_eq!(classify(&row("edit", "it failed before the Extension loaded")), None);
	}

	#[test]
	fn r1_reads_the_tool_field_too() {
		assert_eq!(classify(&row("E_NOT_FOUND", "pr creation")), Some(AutoQaLabel::KeptHarness));
	}

	#[test]
	fn r1_ignores_reports_without_harness_tokens() {
		assert_eq!(classify(&row("read", "the projection hid the line numbers I needed")), None);
	}

	#[test]
	fn r2_flags_each_child_process_failure() {
		for token in EXTERNAL_TOKENS {
			let report = format!("glab said: {token}");
			assert_eq!(
				classify(&row("bash", &report)),
				Some(AutoQaLabel::SuspectExternal),
				"token {token}"
			);
		}
	}

	#[test]
	fn r2_ignores_reports_without_external_tokens() {
		assert_eq!(classify(&row("bash", "the flag is documented but did nothing")), None);
	}

	#[test]
	fn r1_takes_precedence_over_r2() {
		assert_eq!(
			classify(&row("bash", "Unknown flag: --state, then TypeError at paths[1]")),
			Some(AutoQaLabel::KeptHarness)
		);
	}

	#[test]
	fn label_names_are_stable() {
		assert_eq!(AutoQaLabel::KeptHarness.as_str(), "kept:harness");
		assert_eq!(AutoQaLabel::SuspectExternal.as_str(), "suspect:external");
	}
}
