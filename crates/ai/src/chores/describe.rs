//! One-line presentation label for a subagent assignment (ADR 0023 D5-1).
//!
//! The task card reads the label and falls back to the assignment's first line
//! when there is none, so every failure here is cosmetic by construction.

use std::time::Duration;

use omp_core::Str;
use tokio::time;

use super::{ChoreBackend, ChoreError};

/// Stable instruction passed to the `@tiny` role.
pub const DESCRIBE_PROMPT: &str = "Write a label for the task assignment you are given: one line, \
                                   at most 60 characters, imperative mood. Return only the label, \
                                   with no quotes and no Markdown.";

/// Longest label, in characters, that this module returns.
pub const MAX_LABEL_CHARS: usize = 60;

/// A validated one-line label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DescribeOutput {
	/// One line, at most [`MAX_LABEL_CHARS`] characters, never empty.
	pub label: Str,
}

/// Labels one assignment through `backend`, bounded by `timeout`.
///
/// # Errors
///
/// [`ChoreError::Empty`] for a blank assignment or a reply with no usable
/// first line, [`ChoreError::Timeout`] when `timeout` elapses, and
/// [`ChoreError::Backend`] carrying the backend's typed failure.
pub async fn describe_assignment<B: ChoreBackend>(
	backend: &mut B,
	assignment: &str,
	timeout: Duration,
) -> Result<DescribeOutput, ChoreError<B::Error>> {
	let assignment = assignment.trim();
	if assignment.is_empty() {
		return Err(ChoreError::Empty);
	}
	let reply = time::timeout(timeout, backend.complete(DESCRIBE_PROMPT, Str::from(assignment)))
		.await
		.map_err(|_| ChoreError::Timeout)?
		.map_err(|source| ChoreError::Backend { source })?;
	parse_label(reply.as_str())
		.map(|label| DescribeOutput { label })
		.ok_or(ChoreError::Empty)
}

/// Parses the earliest usable label out of a model reply.
///
/// Only the first non-blank line is considered; later lines are never
/// consulted, so a chatty reply cannot smuggle a better-looking label past the
/// bound. List markers, headings, emphasis, code ticks and wrapping quotes are
/// stripped, whitespace is collapsed, and the result is capped at
/// [`MAX_LABEL_CHARS`] characters. A first line that is empty after stripping
/// yields `None` rather than falling through to the next line.
#[must_use]
pub fn parse_label(reply: &str) -> Option<Str> {
	let line = reply.lines().map(str::trim).find(|line| !line.is_empty())?;
	let unscaffolded = strip_list_marker(line.trim_start_matches('#').trim_start());
	let plain: String = unscaffolded
		.chars()
		.filter(|c| !matches!(c, '*' | '`'))
		.collect();
	let unwrapped = unwrap_quotes(&plain);
	let label = unwrapped.split_whitespace().collect::<Vec<_>>().join(" ");
	if label.is_empty() {
		None
	} else {
		Some(Str::from(cap(&label)))
	}
}

fn strip_list_marker(text: &str) -> &str {
	if let Some(rest) = ["- ", "* ", "+ "]
		.iter()
		.find_map(|marker| text.strip_prefix(marker))
	{
		return rest.trim_start();
	}
	let digits = text.bytes().take_while(u8::is_ascii_digit).count();
	if (1..=3).contains(&digits)
		&& let Some(rest) = text[digits..]
			.strip_prefix(". ")
			.or_else(|| text[digits..].strip_prefix(") "))
	{
		return rest.trim_start();
	}
	text
}

fn unwrap_quotes(text: &str) -> &str {
	let mut current = text.trim();
	loop {
		let mut chars = current.chars();
		let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
			return current;
		};
		if !matches!(
			(first, last),
			('"', '"')
				| ('\'', '\'')
				| ('\u{201c}', '\u{201d}')
				| ('\u{2018}', '\u{2019}')
				| ('_', '_')
		) {
			return current;
		}
		current = current[first.len_utf8()..current.len() - last.len_utf8()].trim();
	}
}

fn cap(label: &str) -> String {
	if label.chars().count() <= MAX_LABEL_CHARS {
		return label.to_owned();
	}
	let mut capped: String = label.chars().take(MAX_LABEL_CHARS - 1).collect();
	let kept = capped.trim_end().len();
	capped.truncate(kept);
	capped.push('\u{2026}');
	capped
}

#[cfg(test)]
mod tests {
	use std::{future::Future, time::Duration};

	use omp_core::Str;
	use thiserror::Error;

	use super::{DescribeOutput, MAX_LABEL_CHARS, describe_assignment, parse_label};
	use crate::chores::{ChoreBackend, ChoreError};

	const DEADLINE: Duration = Duration::from_secs(2);

	#[derive(Debug, Error)]
	#[error("fake backend failed")]
	struct FakeFailure;

	/// Replies after `delay`, or fails when `reply` is `None`.
	struct Fake {
		delay: Duration,
		reply: Option<&'static str>,
	}

	impl ChoreBackend for Fake {
		type Error = FakeFailure;

		fn complete(
			&mut self,
			_instruction: &'static str,
			_text: Str,
		) -> impl Future<Output = Result<Str, FakeFailure>> + Send {
			let (delay, reply) = (self.delay, self.reply);
			async move {
				tokio::time::sleep(delay).await;
				reply.map(Str::new_static).ok_or(FakeFailure)
			}
		}
	}

	fn parsed(reply: &str) -> Option<String> {
		parse_label(reply).map(|label| label.as_str().to_owned())
	}

	fn label(text: &str) -> Option<String> {
		Some(text.to_owned())
	}

	#[test]
	fn parser_ladder_takes_the_earliest_usable_line() {
		// A quoted label loses its quotes.
		assert_eq!(parsed("\"Fix the lexer\""), label("Fix the lexer"));
		assert_eq!(parsed("\u{201c}Fix the lexer\u{201d}"), label("Fix the lexer"));
		// Markdown scaffolding is stripped.
		assert_eq!(parsed("**Fix** the `lexer`"), label("Fix the lexer"));
		assert_eq!(parsed("## Fix the lexer"), label("Fix the lexer"));
		assert_eq!(parsed("- Fix the lexer"), label("Fix the lexer"));
		assert_eq!(parsed("2. Fix the lexer"), label("Fix the lexer"));
		// Multi-line text: only the first non-blank line counts.
		assert_eq!(
			parsed("\n\n  Fix the lexer  \nBecause it is broken.\nFix everything"),
			label("Fix the lexer")
		);
		// Empty text, and a first line that is only scaffolding, are refused
		// rather than skipped over.
		assert_eq!(parsed(""), None);
		assert_eq!(parsed("  \n\t\n"), None);
		assert_eq!(parsed("```\nFix the lexer\n```"), None);
		assert_eq!(parsed("\"\"\nFix the lexer"), None);
		// An over-long label is capped on a character boundary.
		let exact = "a".repeat(MAX_LABEL_CHARS);
		assert_eq!(parsed(&exact), Some(exact));
		let long = parsed(&"word ".repeat(30)).expect("label");
		assert!(long.chars().count() <= MAX_LABEL_CHARS, "{long}");
		assert!(long.ends_with('\u{2026}'), "{long}");
		let wide = parsed(&"\u{e9}".repeat(100)).expect("label");
		assert_eq!(wide.chars().count(), MAX_LABEL_CHARS);
	}

	#[tokio::test(start_paused = true)]
	async fn describe_returns_the_parsed_label() {
		let mut backend =
			Fake { delay: Duration::from_millis(50), reply: Some("\"Fix the lexer\"\nextra") };
		let output =
			describe_assignment(&mut backend, "  Fix the lexer crash on empty input  ", DEADLINE)
				.await
				.expect("label");
		assert_eq!(output, DescribeOutput { label: Str::new_static("Fix the lexer") });
	}

	#[tokio::test(start_paused = true)]
	async fn describe_times_out_so_the_caller_falls_back() {
		let mut backend = Fake { delay: Duration::from_secs(30), reply: Some("late") };
		let started = tokio::time::Instant::now();
		let result = describe_assignment(&mut backend, "Fix the lexer", DEADLINE).await;
		assert!(matches!(result, Err(ChoreError::Timeout)), "{result:?}");
		assert!(started.elapsed() <= DEADLINE, "{:?}", started.elapsed());
	}

	#[tokio::test(start_paused = true)]
	async fn describe_refuses_failures_and_blank_text() {
		let mut failing = Fake { delay: Duration::ZERO, reply: None };
		let result = describe_assignment(&mut failing, "Fix the lexer", DEADLINE).await;
		assert!(matches!(result, Err(ChoreError::Backend { .. })), "{result:?}");
		let mut blank = Fake { delay: Duration::ZERO, reply: Some("   ") };
		let result = describe_assignment(&mut blank, "Fix the lexer", DEADLINE).await;
		assert!(matches!(result, Err(ChoreError::Empty)), "{result:?}");
		// A blank assignment never reaches the backend.
		let mut unused = Fake { delay: Duration::ZERO, reply: Some("never asked") };
		let result = describe_assignment(&mut unused, " \n ", DEADLINE).await;
		assert!(matches!(result, Err(ChoreError::Empty)), "{result:?}");
	}
}
