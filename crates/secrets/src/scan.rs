//! Boundary-checked credential scanning for publish-time checks (ADR 0061 S1).
//!
//! A scan answers "where does a credential-shaped value start", never "what is
//! it": findings carry the pattern name and a line number and nothing of the
//! matched text, so a report is safe to print into a log.
//!
//! The boundary here is not the masking one. The obfuscator's guard treats `*`
//! as part of a credential (`[0-9A-Za-z_*-]`); the scan uses upstream's
//! `[A-Za-z0-9_-]`, so a key wrapped in markdown emphasis (`**KEY**`) is still
//! found in a published README.

use std::ops::Range;

use regex::Regex;

use crate::rule::{SecretRuleError, compile_secret_regex};

/// One named credential shape.
#[derive(Clone, Debug)]
pub struct PublishScanPattern {
	name:     &'static str,
	regex:    Regex,
	anchored: bool,
}

impl PublishScanPattern {
	/// Compiles a credential shape with the guaranteed linear-time engine.
	///
	/// `anchored` rejects a match flanked by `[A-Za-z0-9_-]`. The engine has no
	/// lookaround, so the check runs after the match. A rejected match consumes
	/// its span, as in the obfuscator, which keeps the scan linear on a long run
	/// of credential alphabet.
	pub fn new(
		name: &'static str,
		source: &str,
		flags: Option<&str>,
		anchored: bool,
	) -> Result<Self, SecretRuleError> {
		Ok(Self { name, regex: compile_secret_regex(source, flags)?, anchored })
	}

	/// Returns the label a finding reports.
	pub const fn name(&self) -> &'static str {
		self.name
	}

	/// Returns the regular expression source.
	pub fn source(&self) -> &str {
		self.regex.as_str()
	}

	/// Iterates the byte ranges in `text` that match and sit on a boundary.
	pub fn find_iter<'t>(&'t self, text: &'t str) -> impl Iterator<Item = Range<usize>> + 't {
		self
			.regex
			.find_iter(text)
			.map(|found| found.range())
			.filter(move |range| !self.anchored || on_boundary(text, range))
	}
}

/// One credential-shaped match. It carries no part of the matched text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanFinding {
	/// The pattern that matched.
	pub pattern: &'static str,
	/// The 1-based line the match starts on.
	pub line:    usize,
}

/// Scans `text` with every pattern.
///
/// Findings come in order of position. Where two matches overlap, only the one
/// that starts first is reported (the earlier pattern on a tie), so a JWT after
/// `Bearer` is one finding, not two.
pub fn scan_text(patterns: &[PublishScanPattern], text: &str) -> Vec<ScanFinding> {
	let mut hits: Vec<(Range<usize>, usize)> = patterns
		.iter()
		.enumerate()
		.flat_map(|(index, pattern)| pattern.find_iter(text).map(move |range| (range, index)))
		.collect();
	hits.sort_by_key(|(range, index)| (range.start, *index));

	let bytes = text.as_bytes();
	let mut findings = Vec::with_capacity(hits.len());
	let mut reported_to = 0;
	let mut counted_to = 0;
	let mut line = 1;
	for (range, index) in hits {
		if range.start < reported_to {
			continue;
		}
		line += bytes[counted_to..range.start]
			.iter()
			.filter(|byte| **byte == b'\n')
			.count();
		counted_to = range.start;
		reported_to = range.end;
		findings.push(ScanFinding { pattern: patterns[index].name(), line });
	}
	findings
}

/// Returns whether `range` is not flanked by a credential-alphabet byte.
fn on_boundary(text: &str, range: &Range<usize>) -> bool {
	let alphabet = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
	let bytes = text.as_bytes();
	range
		.start
		.checked_sub(1)
		.is_none_or(|index| !alphabet(bytes[index]))
		&& bytes.get(range.end).is_none_or(|byte| !alphabet(*byte))
}
