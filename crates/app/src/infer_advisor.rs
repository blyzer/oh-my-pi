//! Advisor evidence read from captured provider frames (ADR 0074 S0).
//!
//! `omp infer --advisor-model` measures whether Anthropic ran the advisor. The
//! provider capture ring already keeps every SSE frame the transport read, so
//! the answer survives a stream the decoder rejects. Captured payloads are
//! redacted: JSON keys that mention a token or secret lose their values, so
//! token counts are not recoverable here and are not reported.

use omp_ai::transport::{CapturedFrame, global_provider_capture};
use omp_core::Str;
use serde::Serialize;
use serde_json::Value;

/// Event label the transport gives captured SSE frames.
const SSE_EVENT: &str = "sse";
/// Usage iteration type of one advisor sub-inference.
const ADVISOR_ITERATION: &str = "advisor_message";

/// Whether the captured stream shows the advisor running.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum AdvisorVerdict {
	/// An advisor tool call, result, or usage iteration appeared.
	Ran,
	/// Every captured payload parsed and none mentioned the advisor.
	NotSeen,
	/// Nothing was captured or some payloads were unreadable: absence proves
	/// nothing.
	Inconclusive,
}

/// Advisor facts read from captured SSE frames.
#[derive(Debug, Eq, PartialEq, Serialize)]
struct AdvisorEvidence {
	/// Whether the advisor ran.
	verdict:            AdvisorVerdict,
	/// SSE frames examined.
	frames:             usize,
	/// `data:` payloads that were not JSON.
	unreadable:         usize,
	/// `server_tool_use` blocks named `advisor`.
	tool_uses:          u32,
	/// Content type of each `advisor_tool_result`, in stream order.
	result_types:       Vec<Str>,
	/// `error_code` of each failed advisor result, in stream order.
	error_codes:        Vec<Str>,
	/// Usage iterations typed `advisor_message`, the most any one usage object
	/// reported.
	advisor_iterations: u32,
	/// Distinct models named by `advisor_message` usage iterations.
	iteration_models:   Vec<Str>,
}

impl AdvisorEvidence {
	fn from_frames(frames: &[CapturedFrame]) -> Self {
		let mut evidence = Self {
			verdict:            AdvisorVerdict::Inconclusive,
			frames:             0,
			unreadable:         0,
			tool_uses:          0,
			result_types:       Vec::new(),
			error_codes:        Vec::new(),
			advisor_iterations: 0,
			iteration_models:   Vec::new(),
		};
		for frame in frames
			.iter()
			.filter(|frame| frame.event.as_str() == SSE_EVENT)
		{
			evidence.frames += 1;
			for line in frame.payload.as_str().lines() {
				let Some(data) = line.strip_prefix("data:") else {
					continue;
				};
				let data = data.trim();
				if data.is_empty() {
					continue;
				}
				if let Ok(event) = serde_json::from_str::<Value>(data) {
					evidence.observe(&event);
				} else {
					evidence.unreadable += 1;
				}
			}
		}
		evidence.verdict = evidence.conclude();
		evidence
	}

	const fn conclude(&self) -> AdvisorVerdict {
		if self.tool_uses > 0 || !self.result_types.is_empty() || self.advisor_iterations > 0 {
			AdvisorVerdict::Ran
		} else if self.frames == 0 || self.unreadable > 0 {
			AdvisorVerdict::Inconclusive
		} else {
			AdvisorVerdict::NotSeen
		}
	}

	fn observe(&mut self, event: &Value) {
		match event.get("type").and_then(Value::as_str) {
			Some("content_block_start") => {
				if let Some(block) = event.get("content_block") {
					self.observe_block(block);
				}
			},
			Some("message_start") => self.observe_iterations(event.pointer("/message/usage")),
			Some("message_delta") => self.observe_iterations(event.get("usage")),
			_ => {},
		}
	}

	fn observe_block(&mut self, block: &Value) {
		match block.get("type").and_then(Value::as_str) {
			Some("server_tool_use")
				if block.get("name").and_then(Value::as_str) == Some("advisor") =>
			{
				self.tool_uses = self.tool_uses.saturating_add(1);
			},
			Some("advisor_tool_result") => {
				let content = block.get("content");
				let kind = content
					.and_then(|content| content.get("type"))
					.and_then(Value::as_str);
				self.result_types.push(Str::new(kind.unwrap_or("unknown")));
				if let Some(code) = content
					.and_then(|content| content.get("error_code"))
					.and_then(Value::as_str)
				{
					self.error_codes.push(Str::new(code));
				}
			},
			_ => {},
		}
	}

	fn observe_iterations(&mut self, usage: Option<&Value>) {
		let Some(iterations) = usage
			.and_then(|usage| usage.get("iterations"))
			.and_then(Value::as_array)
		else {
			return;
		};
		let mut advisor_iterations = 0_u32;
		for iteration in iterations {
			if iteration.get("type").and_then(Value::as_str) != Some(ADVISOR_ITERATION) {
				continue;
			}
			advisor_iterations = advisor_iterations.saturating_add(1);
			let model = iteration
				.get("model")
				.and_then(Value::as_str)
				.unwrap_or("unknown");
			if !self
				.iteration_models
				.iter()
				.any(|seen| seen.as_str() == model)
			{
				self.iteration_models.push(Str::new(model));
			}
		}
		self.advisor_iterations = self.advisor_iterations.max(advisor_iterations);
	}
}

/// Reads this process's provider capture ring and renders one
/// `advisor-evidence` line: a label, a space, then a JSON object.
pub(crate) fn evidence_line() -> String {
	let snapshot = global_provider_capture().snapshot(None);
	render(&AdvisorEvidence::from_frames(&snapshot.frames))
}

fn render(evidence: &AdvisorEvidence) -> String {
	serde_json::to_string(evidence).map_or_else(
		|_| String::from(r#"advisor-evidence {"verdict":"inconclusive"}"#),
		|json| format!("advisor-evidence {json}"),
	)
}

#[cfg(test)]
mod tests {
	use omp_ai::transport::RawProviderCapture;

	use super::*;

	fn frame(event: &str, payload: &str) -> CapturedFrame {
		CapturedFrame {
			sequence: 0,
			session:  None,
			event:    Str::new(event),
			payload:  Str::new(payload),
		}
	}

	fn sse(json: &str) -> CapturedFrame {
		frame(SSE_EVENT, &format!("event: stream\ndata: {json}\n"))
	}

	const TOOL_USE: &str = r#"{"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_a","name":"advisor","input":{}}}"#;
	const TOOL_RESULT: &str = r#"{"type":"content_block_start","index":1,"content_block":{"type":"advisor_tool_result","tool_use_id":"srvtoolu_a","content":{"type":"advisor_redacted_result","encrypted_content":"opaque","stop_reason":"end_turn"}}}"#;
	const FINAL_USAGE: &str = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":2480,"output_tokens":117,"iterations":[{"input_tokens":1031,"output_tokens":26,"type":"message"},{"input_tokens":2636,"output_tokens":406,"type":"advisor_message","model":"claude-opus-5-5"},{"input_tokens":1449,"output_tokens":91,"type":"message"}]}}"#;

	#[test]
	fn a_streamed_advisor_call_is_reported_as_ran() {
		let evidence =
			AdvisorEvidence::from_frames(&[sse(TOOL_USE), sse(TOOL_RESULT), sse(FINAL_USAGE)]);
		assert_eq!(evidence.verdict, AdvisorVerdict::Ran);
		assert_eq!(evidence.frames, 3);
		assert_eq!(evidence.unreadable, 0);
		assert_eq!(evidence.tool_uses, 1);
		assert_eq!(evidence.result_types, [Str::new("advisor_redacted_result")]);
		assert!(evidence.error_codes.is_empty());
		assert_eq!(evidence.advisor_iterations, 1);
		assert_eq!(evidence.iteration_models, [Str::new("claude-opus-5-5")]);
	}

	#[test]
	fn a_failed_advisor_result_reports_its_error_code() {
		let failed = r#"{"type":"content_block_start","index":1,"content_block":{"type":"advisor_tool_result","tool_use_id":"srvtoolu_a","content":{"type":"advisor_tool_result_error","error_code":"max_uses_exceeded"}}}"#;
		let evidence = AdvisorEvidence::from_frames(&[sse(failed)]);
		assert_eq!(evidence.verdict, AdvisorVerdict::Ran);
		assert_eq!(evidence.result_types, [Str::new("advisor_tool_result_error")]);
		assert_eq!(evidence.error_codes, [Str::new("max_uses_exceeded")]);
	}

	#[test]
	fn a_stream_that_never_mentions_the_advisor_is_not_seen() {
		let text =
			r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
		let other_tool = r#"{"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srvtoolu_w","name":"web_search","input":{}}}"#;
		let evidence = AdvisorEvidence::from_frames(&[sse(text), sse(other_tool)]);
		assert_eq!(evidence.verdict, AdvisorVerdict::NotSeen);
		assert_eq!(evidence.tool_uses, 0);
	}

	#[test]
	fn nothing_captured_or_unreadable_frames_are_inconclusive() {
		assert_eq!(AdvisorEvidence::from_frames(&[]).verdict, AdvisorVerdict::Inconclusive);
		let truncated =
			sse(r#"{"type":"content_block_start","index":0,"content_block":{"type":"serv"#);
		let evidence = AdvisorEvidence::from_frames(&[truncated]);
		assert_eq!(evidence.unreadable, 1);
		assert_eq!(evidence.verdict, AdvisorVerdict::Inconclusive);
	}

	#[test]
	fn frames_from_other_capture_events_are_ignored() {
		let other = frame("debug", &format!("data: {TOOL_RESULT}\n"));
		let evidence = AdvisorEvidence::from_frames(&[other]);
		assert_eq!(evidence.frames, 0);
		assert_eq!(evidence.verdict, AdvisorVerdict::Inconclusive);
	}

	#[test]
	fn evidence_survives_the_capture_ring_redaction() {
		// The ring redacts every payload it keeps; the fields this module reads
		// must come through it unchanged.
		let capture = RawProviderCapture::new(8, 64 * 1024, 2);
		for json in [TOOL_USE, TOOL_RESULT, FINAL_USAGE] {
			capture.capture(None, SSE_EVENT, &format!("event: stream\ndata: {json}\n"));
		}
		let evidence = AdvisorEvidence::from_frames(&capture.snapshot(None).frames);
		assert_eq!(evidence.verdict, AdvisorVerdict::Ran);
		assert_eq!(evidence.tool_uses, 1);
		assert_eq!(evidence.result_types, [Str::new("advisor_redacted_result")]);
		assert_eq!(evidence.iteration_models, [Str::new("claude-opus-5-5")]);
	}

	#[test]
	fn the_rendered_line_is_a_label_and_one_json_object() {
		let line = render(&AdvisorEvidence::from_frames(&[sse(TOOL_USE)]));
		let json = line
			.strip_prefix("advisor-evidence ")
			.expect("label then a space");
		let value: Value = serde_json::from_str(json).expect("the rest is JSON");
		assert_eq!(value["verdict"], "ran");
		assert_eq!(value["tool_uses"], 1);
		assert!(!line.contains('\n'));
	}
}
