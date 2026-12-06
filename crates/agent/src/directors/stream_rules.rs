//! Incremental stream-condition matching for discovered rule documents.
//!
//! [`StreamRuleSet`] is the one matcher stream rules run on. The
//! [`StreamRules`] Director watches live responses through it, and
//! [`StreamRuleSet::probe`] runs the same compiled automaton over a finished
//! text for inspection surfaces (`omp rules test|scan`), so an offline answer
//! never comes from a second matcher.

use std::{ops::ControlFlow, str::FromStr};

use omp_ai::{ChatRequest, ToolCall, ToolCallId};
use omp_core::{Str, sf};
use omp_proto::toolhost::v1::HookEventId;
use regex_automata::{Input, MatchKind, hybrid::dfa::DFA};

use crate::{
	director::{
		BindValue, Director, DirectorCx, PartialOutput, StateUpdate, StreamEffect, StreamFragment,
		StreamInterrupt, StreamObservation, StreamSource, StreamVerdict, StreamWatch,
	},
	vars::{
		AI_STREAM_RULES_CONTEXT, AI_STREAM_RULES_DISABLED, AI_STREAM_RULES_ENABLED,
		AI_STREAM_RULES_INTERRUPT, AI_STREAM_RULES_REPEAT, AI_STREAM_RULES_REPEAT_GAP,
		StreamRuleContext, StreamRuleInterrupt, StreamRuleRepeat,
	},
};

/// Registry family for the stream-rules Director.
pub const FAMILY: &str = "stream-rules";

/// `name` of the host-visible `<notice>` a stream-rule redirect journals.
pub const NOTICE_NAME: &str = "stream-rule";

/// The `stream_rule_triggered` lifecycle observation for one hit; the loop
/// stamps the session, turn, sequence, and `interrupted` facts after commit.
fn observation(
	rule: &RulePattern,
	source: StreamSource<'_>,
	call_id: Option<&ToolCallId>,
) -> StreamObservation {
	let mut payload = serde_json::Map::new();
	payload.insert("rule".to_owned(), serde_json::Value::from(rule.name.as_str()));
	payload.insert("matched".to_owned(), serde_json::Value::from(rule.pattern.as_str()));
	payload.insert("source".to_owned(), serde_json::Value::from(<&'static str>::from(source)));
	payload.insert(
		"call_id".to_owned(),
		call_id.map_or(serde_json::Value::Null, |id| serde_json::Value::from(id.as_str())),
	);
	StreamObservation { event: HookEventId::HookEventStreamRuleTriggered, payload }
}

/// One compiled condition and its rule body.
#[derive(Clone, Debug)]
pub struct RulePattern {
	/// Rule identifier shown in notices.
	pub name:           Str,
	/// Model-visible rule body.
	pub body:           Str,
	/// Regex source.
	pub pattern:        Str,
	/// Frontmatter stream-source selectors.
	pub scope:          Vec<Str>,
	/// Frontmatter path gates.
	pub globs:          Vec<Str>,
	/// Optional per-rule interrupt-policy override.
	pub interrupt_mode: Option<Str>,
}

/// Why compiling a rule set left a rule, a condition, or a selector out.
///
/// Every warning names the rule it came from; the rest of the set still
/// compiles.
#[derive(Debug, thiserror::Error)]
pub enum StreamRuleWarning {
	/// The streaming matcher rejects one condition (look-around beyond
	/// `^ $ \A \z \b`, backreferences, Unicode word boundaries, or invalid
	/// syntax); the rule's other conditions still load.
	#[error(
		"stream rule `{rule}` condition {index} `{pattern}` does not compile for the streaming \
		 matcher"
	)]
	Condition {
		/// Rule name.
		rule:    Str,
		/// Zero-based condition index within the rule.
		index:   usize,
		/// Rejected condition source.
		pattern: Str,
		/// Matcher build failure.
		#[source]
		source:  regex_automata::hybrid::BuildError,
	},
	/// A frontmatter `globs` entry is invalid, so no path can satisfy the
	/// rule's path gate.
	#[error(
		"stream rule `{rule}` path glob `{glob}` is invalid; the rule can never match a tool call"
	)]
	PathGlob {
		/// Rule name.
		rule:   Str,
		/// Rejected glob.
		glob:   Str,
		/// Glob parse failure.
		#[source]
		source: globset::Error,
	},
	/// A `tool:<name>(<glob>)` scope carries an invalid glob and was dropped.
	#[error("stream rule `{rule}` scope `{token}` has an invalid path glob and was ignored")]
	ScopeGlob {
		/// Rule name.
		rule:   Str,
		/// Rejected scope token.
		token:  Str,
		/// Glob parse failure.
		#[source]
		source: globset::Error,
	},
	/// A scope token names no stream source and was dropped.
	#[error(
		"stream rule `{rule}` scope `{token}` is not text, thinking, tool, or tool:<name>; it was \
		 ignored"
	)]
	UnknownScope {
		/// Rule name.
		rule:  Str,
		/// Rejected scope token.
		token: Str,
	},
	/// Every scope token was dropped, so the rule watches no stream.
	#[error("stream rule `{rule}` has no usable scope and can never match")]
	Unreachable {
		/// Rule name.
		rule: Str,
	},
	/// The `interruptMode` override is not a known policy; the session
	/// policy applies instead.
	#[error("stream rule `{rule}` interruptMode `{mode}` is invalid and was ignored")]
	InterruptMode {
		/// Rule name.
		rule:   Str,
		/// Rejected value.
		mode:   Str,
		/// Policy parse failure.
		#[source]
		source: strum::ParseError,
	},
	/// The combined automaton over every valid condition failed to build, so
	/// no stream rule is active.
	#[error("the stream rule matcher failed to compile; no stream rule is active")]
	Matcher {
		/// Matcher build failure.
		#[source]
		source: regex_automata::hybrid::BuildError,
	},
}

#[derive(Clone)]
enum Scope {
	Text,
	Thinking,
	Tool(Option<Str>, Option<globset::GlobMatcher>),
}

struct CompiledRule {
	pattern:    RulePattern,
	scopes:     Vec<Scope>,
	globs:      Vec<globset::GlobMatcher>,
	path_valid: bool,
	interrupt:  Option<StreamRuleInterrupt>,
}

/// Compiled multi-pattern matcher shared by request-scoped watchers.
pub struct StreamRuleSet {
	dfa:   DFA,
	rules: Vec<CompiledRule>,
	/// Recycled per-stream-key DFA caches (ADR 0038 §5). A cache is never
	/// shared between concurrent keys; watchers return theirs on drop, so
	/// steady state allocates nothing across requests.
	pool:  parking_lot::Mutex<Vec<regex_automata::hybrid::dfa::Cache>>,
}

impl StreamRuleSet {
	fn acquire_cache(&self) -> regex_automata::hybrid::dfa::Cache {
		match self.pool.lock().pop() {
			Some(mut cache) => {
				cache.reset(&self.dfa);
				cache
			},
			None => self.dfa.create_cache(),
		}
	}

	fn release_cache(&self, cache: regex_automata::hybrid::dfa::Cache) {
		self.pool.lock().push(cache);
	}
}

/// The outcome of [`StreamRuleSet::compile`]: the set, when any condition
/// compiled, and every diagnostic compilation produced.
pub struct CompiledStreamRules {
	/// The compiled set; `None` when no condition compiled.
	pub set:      Option<StreamRuleSet>,
	/// Conditions, globs, and selectors left out, in input order.
	pub warnings: Vec<StreamRuleWarning>,
}

/// One rule a [`StreamRuleSet::probe`] would have triggered.
#[derive(Clone, Copy, Debug)]
pub struct ProbeHit<'s> {
	/// The first condition of the rule that matched.
	pub rule:       &'s RulePattern,
	/// Byte offset in the probed text where that match ended.
	pub end:        usize,
	/// Whether the effective interrupt policy redirects the response for
	/// this hit (`false`: the Director records a note instead).
	pub interrupts: bool,
}

/// Whether `pattern` compiles for the streaming matcher, which is what makes
/// a rule condition a stream condition.
#[must_use]
pub fn condition_compiles(pattern: &str) -> bool {
	DFA::builder().build(pattern).is_ok()
}

impl StreamRuleSet {
	/// Compiles every condition the streaming matcher accepts. Rejected
	/// conditions, globs, selectors, and overrides become typed warnings and
	/// the rest of the set still loads.
	#[must_use]
	pub fn compile(rules: Vec<RulePattern>) -> CompiledStreamRules {
		let mut warnings = Vec::new();
		let mut valid = Vec::with_capacity(rules.len());
		let mut condition_index = 0_usize;
		let mut previous: Option<Str> = None;
		for rule in rules {
			if previous.as_ref() == Some(&rule.name) {
				condition_index += 1;
			} else {
				condition_index = 0;
				previous = Some(rule.name.clone());
			}
			let report = condition_index == 0;
			let mut rule_warnings = Vec::new();
			let scopes = parse_scopes(&rule.name, &rule.scope, &mut rule_warnings);
			if scopes.is_empty() {
				rule_warnings.push(StreamRuleWarning::Unreachable { rule: rule.name.clone() });
			}
			let mut path_valid = true;
			let mut globs = Vec::with_capacity(rule.globs.len());
			for glob in &rule.globs {
				match globset::Glob::new(glob) {
					Ok(glob) => globs.push(glob.compile_matcher()),
					Err(source) => {
						path_valid = false;
						rule_warnings.push(StreamRuleWarning::PathGlob {
							rule: rule.name.clone(),
							glob: glob.clone(),
							source,
						});
					},
				}
			}
			let interrupt = rule.interrupt_mode.as_deref().and_then(|mode| {
				StreamRuleInterrupt::from_str(mode)
					.map_err(|source| {
						rule_warnings.push(StreamRuleWarning::InterruptMode {
							rule: rule.name.clone(),
							mode: Str::new(mode),
							source,
						});
					})
					.ok()
			});
			// Rule-level diagnostics repeat for every condition of the rule;
			// report them once, with its first condition.
			if report {
				warnings.append(&mut rule_warnings);
			}
			match DFA::builder().build(&rule.pattern) {
				Ok(_) => {
					valid.push(CompiledRule { pattern: rule, scopes, globs, path_valid, interrupt });
				},
				Err(source) => warnings.push(StreamRuleWarning::Condition {
					rule: rule.name.clone(),
					index: condition_index,
					pattern: rule.pattern.clone(),
					source,
				}),
			}
		}
		let patterns = valid
			.iter()
			.map(|rule| rule.pattern.pattern.as_str())
			.collect::<Vec<_>>();
		if patterns.is_empty() {
			return CompiledStreamRules { set: None, warnings };
		}
		let set = match DFA::builder()
			.configure(DFA::config().match_kind(MatchKind::All))
			.build_many(&patterns)
		{
			Ok(dfa) => Some(Self { dfa, rules: valid, pool: parking_lot::Mutex::new(Vec::new()) }),
			Err(source) => {
				warnings.push(StreamRuleWarning::Matcher { source });
				None
			},
		};
		CompiledStreamRules { set, warnings }
	}

	/// The compiled conditions, one per accepted condition, in input order.
	pub fn patterns(
		&self,
	) -> impl ExactSizeIterator<Item = &RulePattern>
	+ DoubleEndedIterator
	+ std::iter::FusedIterator
	+ Clone
	+ '_ {
		self.rules.iter().map(|rule| &rule.pattern)
	}

	/// Runs `text` through the same automaton, scope, and path checks the
	/// Director's watcher uses, as one complete block from `source` (for a
	/// tool source: one authored-text segment written to `paths`).
	///
	/// Returns at most one hit per rule name, in match order, skipping rules
	/// named in `disabled`. `policy` is the session interrupt policy; each
	/// rule's `interruptMode` override wins over it, as it does live.
	#[must_use]
	pub fn probe(
		&self,
		source: StreamSource<'_>,
		paths: &[Str],
		text: &[u8],
		policy: StreamRuleInterrupt,
		disabled: &[Str],
	) -> Vec<ProbeHit<'_>> {
		let mut hits = Vec::<ProbeHit<'_>>::new();
		let mut record = |rule_index: usize, end: usize| {
			let rule = &self.rules[rule_index];
			if admits(rule, source, paths)
				&& !disabled.contains(&rule.pattern.name)
				&& !hits.iter().any(|hit| hit.rule.name == rule.pattern.name)
			{
				hits.push(ProbeHit {
					rule: &rule.pattern,
					end,
					interrupts: interrupts(rule.interrupt.unwrap_or(policy), source),
				});
			}
			ControlFlow::<()>::Continue(())
		};
		let mut cursor = Cursor::start(self);
		let _ = feed(&self.dfa, &mut cursor, text, &mut record);
		for rule_index in finish_state(&self.dfa, &mut cursor) {
			let _ = record(rule_index, text.len());
		}
		drop(record);
		self.release_cache(cursor.cache);
		hits
	}
}

/// Whether `policy` redirects the response for a hit from `source`.
const fn interrupts(policy: StreamRuleInterrupt, source: StreamSource<'_>) -> bool {
	let tool_source = matches!(source, StreamSource::ToolArgs { .. });
	match policy {
		StreamRuleInterrupt::Always => true,
		StreamRuleInterrupt::ProseOnly => !tool_source,
		StreamRuleInterrupt::ToolOnly => tool_source,
		StreamRuleInterrupt::Never => false,
	}
}

fn parse_scopes(rule: &Str, scopes: &[Str], warnings: &mut Vec<StreamRuleWarning>) -> Vec<Scope> {
	if scopes.is_empty() {
		return vec![Scope::Text, Scope::Tool(None, None)];
	}
	let mut parsed = Vec::new();
	let tokens = scopes
		.iter()
		.flat_map(|scope| scope.split(","))
		.map(|scope| scope.trim())
		.filter(|scope| !scope.is_empty());
	for token in tokens {
		let lower = token.to_ascii_lowercase();
		match lower.as_str() {
			"text" => parsed.push(Scope::Text),
			"thinking" => parsed.push(Scope::Thinking),
			"tool" | "toolcall" => parsed.push(Scope::Tool(None, None)),
			_ if lower.starts_with("tool:") => {
				let selector = &token.as_str()[5..];
				if let Some((name, glob)) = selector.strip_suffix(')').and_then(|s| s.rsplit_once('('))
				{
					match globset::Glob::new(glob) {
						Ok(glob) => {
							parsed.push(Scope::Tool(Some(Str::new(name)), Some(glob.compile_matcher())));
						},
						Err(source) => warnings.push(StreamRuleWarning::ScopeGlob {
							rule: rule.clone(),
							token,
							source,
						}),
					}
				} else if !selector.is_empty() {
					parsed.push(Scope::Tool(Some(Str::new(selector)), None));
				} else {
					warnings.push(StreamRuleWarning::UnknownScope { rule: rule.clone(), token });
				}
			},
			_ => warnings.push(StreamRuleWarning::UnknownScope { rule: rule.clone(), token }),
		}
	}
	parsed
}

/// Scope and path gates for one hit; the shared eligibility test of the
/// live watcher and [`StreamRuleSet::probe`].
fn admits(rule: &CompiledRule, source: StreamSource<'_>, paths: &[Str]) -> bool {
	scope_allows(rule, source)
		&& match source {
			StreamSource::ToolArgs { tool, .. } => has_path(rule, paths, tool),
			_ => true,
		}
}

fn scope_allows(rule: &CompiledRule, source: StreamSource<'_>) -> bool {
	if rule.scopes.is_empty() {
		return false;
	}
	match source {
		StreamSource::Text => rule.scopes.iter().any(|scope| matches!(scope, Scope::Text)),
		StreamSource::Thinking => rule
			.scopes
			.iter()
			.any(|scope| matches!(scope, Scope::Thinking)),
		StreamSource::ToolArgs { tool, .. } => rule.scopes.iter().any(|scope| match scope {
			Scope::Tool(name, _) => name
				.as_ref()
				.is_none_or(|name| name.eq_ignore_ascii_case(tool)),
			_ => false,
		}),
	}
}

fn has_path(rule: &CompiledRule, paths: &[Str], tool: &str) -> bool {
	if !rule.path_valid {
		return false;
	}
	let scope_globs = rule.scopes.iter().filter_map(|scope| match scope {
		Scope::Tool(name, glob)
			if name
				.as_ref()
				.is_none_or(|name| name.eq_ignore_ascii_case(tool)) =>
		{
			glob.as_ref()
		},
		_ => None,
	});
	let scope_globs = scope_globs.collect::<Vec<_>>();
	if rule.globs.is_empty() && scope_globs.is_empty() {
		return true;
	}
	paths.iter().any(|path| {
		(rule.globs.is_empty() || rule.globs.iter().any(|glob| glob.is_match(path.as_str())))
			&& (scope_globs.is_empty() || scope_globs.iter().any(|glob| glob.is_match(path.as_str())))
	})
}

/// One decoded piece of a JSON string value. ends_string marks the chunk that
/// closes it.
pub(crate) struct JsonStringChunk<'a> {
	pub text:        &'a str,
	pub ends_string: bool,
}

/// Container nesting the streaming decoder tracks; deeper input fails open.
const JSON_MAX_DEPTH: u32 = 64;

/// Incremental decoder for JSON string values streamed as tool arguments.
///
/// Its state is bounded: container nesting as a bit stack, the key/value
/// position, the open escape, a pending high surrogate, and at most three bytes
/// of a split UTF-8 scalar. Object keys are tracked but never emitted, so only
/// the values that collect_json_strings visits are reported. Malformed input or
/// nesting deeper than JSON_MAX_DEPTH poisons the decoder: it emits nothing
/// further, and the call-ready check decides the call.
#[derive(Default)]
pub(crate) struct StreamingJsonStrings {
	depth:      u32,
	objects:    u64,
	expect_key: bool,
	in_string:  bool,
	string_key: bool,
	escape:     Escape,
	high:       Option<u16>,
	carry:      [u8; 3],
	carry_len:  usize,
	poisoned:   bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Escape {
	#[default]
	None,
	Start,
	Unicode {
		value:  u16,
		digits: u8,
	},
}

impl StreamingJsonStrings {
	pub(crate) fn push(&mut self, bytes: &[u8], sink: &mut impl FnMut(JsonStringChunk<'_>)) {
		let mut index = 0;
		while index < bytes.len() && !self.poisoned {
			if self.in_string {
				index = self.push_string(bytes, index, sink);
			} else {
				if self.push_structure(bytes[index]).is_err() {
					self.poisoned = true;
				}
				index += 1;
			}
		}
	}

	fn push_structure(&mut self, byte: u8) -> Result<(), ()> {
		match byte {
			b'"' => {
				self.in_string = true;
				self.string_key = self.expect_key && self.in_object();
				self.expect_key = false;
			},
			b'{' => self.enter(true)?,
			b'[' => self.enter(false)?,
			b'}' => {
				if !self.in_object() {
					return Err(());
				}
				self.leave();
			},
			b']' => {
				if self.in_object() {
					return Err(());
				}
				self.leave();
			},
			b',' => self.expect_key = self.in_object(),
			b':' => self.expect_key = false,
			_ => {},
		}
		Ok(())
	}

	/// Consumes bytes of one string; returns the index after the consumed bytes.
	fn push_string(
		&mut self,
		bytes: &[u8],
		index: usize,
		sink: &mut impl FnMut(JsonStringChunk<'_>),
	) -> usize {
		if self.escape != Escape::None {
			if self.step_escape(bytes[index], sink).is_err() {
				self.poisoned = true;
			}
			return index + 1;
		}
		let end = bytes[index..]
			.iter()
			.position(|&byte| byte == b'"' || byte == b'\\' || byte < 0x20)
			.map_or(bytes.len(), |offset| index + offset);
		if end > index && self.emit_plain(&bytes[index..end], sink).is_err() {
			self.poisoned = true;
			return bytes.len();
		}
		if end == bytes.len() {
			return end;
		}
		let result = match bytes[end] {
			b'"' => self.close_string(sink),
			b'\\' => self.begin_escape(),
			_ => Err(()),
		};
		if result.is_err() {
			self.poisoned = true;
		}
		end + 1
	}

	fn in_object(&self) -> bool {
		self.depth > 0 && (self.objects >> (self.depth - 1)) & 1 == 1
	}

	fn enter(&mut self, object: bool) -> Result<(), ()> {
		if self.depth == JSON_MAX_DEPTH {
			return Err(());
		}
		self.objects = (self.objects & !(1 << self.depth)) | (u64::from(object) << self.depth);
		self.depth += 1;
		self.expect_key = object;
		Ok(())
	}

	fn leave(&mut self) {
		self.depth = self.depth.saturating_sub(1);
		self.expect_key = false;
	}

	fn emit_plain(
		&mut self,
		run: &[u8],
		sink: &mut impl FnMut(JsonStringChunk<'_>),
	) -> Result<(), ()> {
		if self.high.is_some() {
			return Err(());
		}
		let mut joined = Vec::new();
		let data: &[u8] = if self.carry_len == 0 {
			run
		} else {
			joined.extend_from_slice(&self.carry[..self.carry_len]);
			joined.extend_from_slice(run);
			self.carry_len = 0;
			&joined
		};
		match std::str::from_utf8(data) {
			Ok(text) => {
				if !self.string_key && !text.is_empty() {
					sink(JsonStringChunk { text, ends_string: false });
				}
				Ok(())
			},
			Err(error) => {
				if error.error_len().is_some() {
					return Err(());
				}
				let valid = error.valid_up_to();
				let tail = &data[valid..];
				self.carry[..tail.len()].copy_from_slice(tail);
				self.carry_len = tail.len();
				if let Ok(text) = std::str::from_utf8(&data[..valid])
					&& !self.string_key
					&& !text.is_empty()
				{
					sink(JsonStringChunk { text, ends_string: false });
				}
				Ok(())
			},
		}
	}

	fn begin_escape(&mut self) -> Result<(), ()> {
		if self.carry_len != 0 || self.high.is_some() {
			return Err(());
		}
		self.escape = Escape::Start;
		Ok(())
	}

	fn close_string(&mut self, sink: &mut impl FnMut(JsonStringChunk<'_>)) -> Result<(), ()> {
		if self.carry_len != 0 || self.high.is_some() {
			return Err(());
		}
		self.in_string = false;
		if !self.string_key {
			sink(JsonStringChunk { text: "", ends_string: true });
		}
		self.string_key = false;
		Ok(())
	}

	fn emit_char(&self, ch: char, sink: &mut impl FnMut(JsonStringChunk<'_>)) {
		if self.string_key {
			return;
		}
		let mut buffer = [0; 4];
		let text: &str = ch.encode_utf8(&mut buffer);
		sink(JsonStringChunk { text, ends_string: false });
	}

	fn step_escape(
		&mut self,
		byte: u8,
		sink: &mut impl FnMut(JsonStringChunk<'_>),
	) -> Result<(), ()> {
		match self.escape {
			Escape::None => Err(()),
			Escape::Start => {
				if self.high.is_some() {
					return Err(());
				}
				let ch = match byte {
					b'"' => '"',
					b'\\' => '\\',
					b'/' => '/',
					b'b' => '\u{8}',
					b'f' => '\u{c}',
					b'n' => '\n',
					b'r' => '\r',
					b't' => '\t',
					b'u' => {
						self.escape = Escape::Unicode { value: 0, digits: 0 };
						return Ok(());
					},
					_ => return Err(()),
				};
				self.escape = Escape::None;
				self.emit_char(ch, sink);
				Ok(())
			},
			Escape::Unicode { value, digits } => {
				let nibble = match byte {
					b'0'..=b'9' => byte - b'0',
					b'a'..=b'f' => byte - b'a' + 10,
					b'A'..=b'F' => byte - b'A' + 10,
					_ => return Err(()),
				};
				let value = (value << 4) | u16::from(nibble);
				if digits < 3 {
					self.escape = Escape::Unicode { value, digits: digits + 1 };
					return Ok(());
				}
				self.escape = Escape::None;
				self.finish_unicode(value, sink)
			},
		}
	}

	fn finish_unicode(
		&mut self,
		value: u16,
		sink: &mut impl FnMut(JsonStringChunk<'_>),
	) -> Result<(), ()> {
		match value {
			0xd800..=0xdbff => {
				if self.high.is_some() {
					return Err(());
				}
				self.high = Some(value);
				Ok(())
			},
			0xdc00..=0xdfff => {
				let high = self.high.take().ok_or(())?;
				let code = 0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(value) - 0xdc00);
				let ch = char::from_u32(code).ok_or(())?;
				self.emit_char(ch, sink);
				Ok(())
			},
			_ => {
				if self.high.is_some() {
					return Err(());
				}
				let ch = char::from_u32(u32::from(value)).ok_or(())?;
				self.emit_char(ch, sink);
				Ok(())
			},
		}
	}
}

fn collect_json_strings<'a>(value: &'a serde_json::Value, visit: &mut impl FnMut(&'a str)) {
	match value {
		serde_json::Value::String(text) => visit(text),
		serde_json::Value::Array(values) => values
			.iter()
			.for_each(|value| collect_json_strings(value, visit)),
		serde_json::Value::Object(values) => values
			.values()
			.for_each(|value| collect_json_strings(value, visit)),
		_ => {},
	}
}

fn collect_paths(value: &serde_json::Value, out: &mut Vec<Str>) {
	let Some(object) = value.as_object() else {
		return;
	};
	if let Some(path) = object.get("path").and_then(serde_json::Value::as_str) {
		out.push(Str::new(path));
	}
	if let Some(paths) = object.get("paths") {
		match paths {
			serde_json::Value::String(path) => out.push(Str::new(path)),
			serde_json::Value::Array(paths) => out.extend(
				paths
					.iter()
					.filter_map(serde_json::Value::as_str)
					.map(Str::new),
			),
			_ => {},
		}
	}
}

/// Director backed by the active session's compiled rule set.
pub struct StreamRules {
	set: Option<std::sync::Arc<StreamRuleSet>>,
}

impl StreamRules {
	/// Creates a Director over one immutable compiled set.
	#[must_use]
	pub const fn new(set: std::sync::Arc<StreamRuleSet>) -> Self {
		Self { set: Some(set) }
	}
}

impl Director for StreamRules {
	fn id(&self) -> &'static str {
		FAMILY
	}

	fn state(&self) -> Vec<(Str, BindValue)> {
		vec![(Str::new_static("compiled"), BindValue::Bool(self.set.is_some()))]
	}

	fn observe_turn(
		&self,
		dom: &omp_dom::Dom,
		cx: &DirectorCx<'_>,
		turn: &crate::TurnView,
	) -> Vec<StateUpdate> {
		let previous = match cx.state("responses") {
			Some(omp_dom::Value::Int(count)) => *count,
			_ => 0,
		};
		let current = dom
			.children(turn.turn)
			.iter()
			.filter(|handle| {
				dom.get(**handle)
					.is_some_and(|node| node.tag == omp_dom::KnownTag::Assistant.into())
			})
			.count() as i64;
		vec![StateUpdate::new("responses", BindValue::Int(previous.saturating_add(current)))]
	}

	fn evaluate(
		&self,
		_dom: &omp_dom::Dom,
		cx: &DirectorCx<'_>,
		_turn: &crate::TurnView,
	) -> crate::director::DirectorEffect {
		// ADR 0038 §3: deferred prose reminders are delivered at the yield as
		// a `Continue`, clearing the durable pending state in the same tick.
		match cx.state("pending") {
			Some(omp_dom::Value::Str(text)) if !text.is_empty() => {
				let mut effect = crate::director::DirectorEffect::new(crate::Verdict::Continue {
					reminder: Some(text.clone()),
				});
				effect
					.updates
					.push(StateUpdate::new("pending", BindValue::Str(Str::new_static(""))));
				effect
			},
			_ => crate::director::DirectorEffect::new(crate::Verdict::Pass),
		}
	}

	fn before_inference<'a>(
		&'a self,
		cx: &'a mut crate::director::MutDirectorCx<'_>,
		_req: &ChatRequest,
	) -> crate::director::BoxFut<'a, Result<crate::director::Prepared, crate::DirectorError>> {
		// ADR 0038 §3: when an inner Director consumed the yield, the pending
		// reminders are delivered as a developer aside on the next request.
		Box::pin(std::future::ready((|| {
			let Some(director) = cx.director else {
				return Ok(crate::director::Prepared::Unchanged);
			};
			let pending = cx
				.session
				.dom()
				.get(director)
				.and_then(|node| node.prop(&crate::director::state_key("pending")))
				.and_then(omp_dom::Value::as_str)
				.filter(|text| !text.is_empty())
				.map(Str::new);
			let Some(text) = pending else {
				return Ok(crate::director::Prepared::Unchanged);
			};
			let mut ops = crate::director::update_ops(director, vec![StateUpdate::new(
				"pending",
				BindValue::Str(Str::new_static("")),
			)]);
			ops.push(crate::director::developer_op(cx.session.dom(), cx.turn, text));
			crate::director::patch(cx.session, "director.continue", ops)?;
			Ok(crate::director::Prepared::Rebuild)
		})()))
	}

	fn watch_stream(&self, cx: &DirectorCx<'_>, _req: &ChatRequest) -> Option<Box<dyn StreamWatch>> {
		let set = self.set.as_ref()?.clone();
		let con = cx.con?;
		if !AI_STREAM_RULES_ENABLED.get(con) {
			return None;
		}
		let disabled = AI_STREAM_RULES_DISABLED.get(con);
		let interrupt = AI_STREAM_RULES_INTERRUPT.get(con);
		let context = AI_STREAM_RULES_CONTEXT.get(con);
		let repeat = AI_STREAM_RULES_REPEAT.get(con);
		let repeat_gap = AI_STREAM_RULES_REPEAT_GAP.get(con);
		let completed = match cx.state("responses") {
			Some(omp_dom::Value::Int(count)) => u32::try_from(*count).unwrap_or(u32::MAX),
			_ => 0,
		};
		let exhausted = set
			.rules
			.iter()
			.enumerate()
			.filter_map(|(index, rule)| {
				let name = rule.pattern.name.as_str();
				let disabled = disabled.iter().any(|item| item.as_str() == name);
				let fired_at = match cx.state(&format!("fired.{name}")) {
					Some(omp_dom::Value::Int(count)) => u32::try_from(*count).ok(),
					Some(omp_dom::Value::Bool(true)) => Some(0),
					_ => None,
				};
				let exhausted = fired_at.is_some_and(|fired_at| match repeat {
					StreamRuleRepeat::Once => true,
					StreamRuleRepeat::AfterGap => {
						completed
							.saturating_add(cx.response_ordinal)
							.saturating_sub(fired_at)
							< repeat_gap
					},
				});
				(disabled || exhausted).then_some(index)
			})
			.collect::<omp_core::FastHashSet<_>>();
		let pending = match cx.state("pending") {
			Some(omp_dom::Value::Str(text)) => text.clone(),
			_ => Str::new_static(""),
		};
		Some(Box::new(Watch::new(
			set,
			exhausted,
			interrupt,
			context,
			completed.saturating_add(cx.response_ordinal),
			pending,
		)))
	}
}

type LazyState = impl Copy;

#[define_opaque(LazyState)]
fn start_state(dfa: &DFA, cache: &mut regex_automata::hybrid::dfa::Cache) -> LazyState {
	dfa.start_state_forward(cache, &Input::new(&[]))
		.expect("empty start state")
}

#[define_opaque(LazyState)]
fn advance(
	dfa: &DFA,
	cache: &mut regex_automata::hybrid::dfa::Cache,
	state: LazyState,
	byte: u8,
) -> (LazyState, smallvec::SmallVec<usize, 4>) {
	let state = dfa
		.next_state(cache, state, byte)
		.expect("DFA cache can grow for each byte");
	let mut matched = smallvec::SmallVec::new();
	if state.is_match() {
		for index in 0..dfa.match_len(cache, state) {
			matched.push(dfa.match_pattern(cache, state, index).as_usize());
		}
	}
	(state, matched)
}

/// Feeds the end-of-input transition (end of block counts as end of input
/// for `$`/`\z`) and returns the patterns matching there.
#[define_opaque(LazyState)]
fn finish_state(dfa: &DFA, cursor: &mut Cursor) -> smallvec::SmallVec<usize, 4> {
	let Ok(state) = dfa.next_eoi_state(&mut cursor.cache, cursor.state) else {
		return smallvec::SmallVec::new();
	};
	cursor.state = state;
	if !state.is_match() {
		return smallvec::SmallVec::new();
	}
	(0..dfa.match_len(&cursor.cache, state))
		.map(|index| dfa.match_pattern(&cursor.cache, state, index).as_usize())
		.collect()
}

/// Advances `cursor` over `bytes`, handing every matching pattern and the
/// byte offset its match ended at (the lazy DFA reports one byte late) to
/// `on_match` until it breaks.
fn feed(
	dfa: &DFA,
	cursor: &mut Cursor,
	bytes: &[u8],
	on_match: &mut impl FnMut(usize, usize) -> ControlFlow<()>,
) -> ControlFlow<()> {
	for (offset, byte) in bytes.iter().enumerate() {
		let (state, matches) = advance(dfa, &mut cursor.cache, cursor.state, *byte);
		cursor.state = state;
		for rule_index in matches {
			on_match(rule_index, offset)?;
		}
	}
	ControlFlow::Continue(())
}

struct Cursor {
	cache:    regex_automata::hybrid::dfa::Cache,
	state:    LazyState,
	/// Bytes consumed on this stream key; match offsets are absolute in it.
	consumed: u64,
}

impl Cursor {
	fn start(set: &StreamRuleSet) -> Self {
		let mut cache = set.acquire_cache();
		let state = start_state(&set.dfa, &mut cache);
		Self { cache, state, consumed: 0 }
	}
}

struct Watch {
	set:              std::sync::Arc<StreamRuleSet>,
	cursors:          omp_core::FastHashMap<(u8, u32, u32), Cursor>,
	fired:            omp_core::FastHashSet<usize>,
	interrupt:        StreamRuleInterrupt,
	context:          StreamRuleContext,
	response_ordinal: u32,
	/// Deferred prose reminders (ADR 0038 §3): bodies of non-interrupting
	/// text/thinking matches, durably staged under the `pending` state key
	/// and delivered at the next yield or request instead of this turn.
	pending:          Str,
	/// Per-call incremental decoders for streamed tool arguments, keyed by call
	/// index.
	tool_json:        omp_core::FastHashMap<u32, ToolJson>,
}

/// Streamed-argument state of one tool call.
#[derive(Default)]
struct ToolJson {
	decoder: StreamingJsonStrings,
	values:  u32,
}

impl Drop for Watch {
	fn drop(&mut self) {
		// ADR 0038 §5: recycle every stream key's cache into the set's pool.
		for (_, cursor) in self.cursors.drain() {
			self.set.release_cache(cursor.cache);
		}
	}
}

impl Watch {
	fn new(
		set: std::sync::Arc<StreamRuleSet>,
		fired: omp_core::FastHashSet<usize>,
		interrupt: StreamRuleInterrupt,
		context: StreamRuleContext,
		response_ordinal: u32,
		pending: Str,
	) -> Self {
		Self {
			cursors: omp_core::FastHashMap::default(),
			fired,
			set,
			interrupt,
			context,
			response_ordinal,
			pending,
			tool_json: omp_core::FastHashMap::default(),
		}
	}

	/// Feeds one streamed tool-argument fragment through the decoder. Each
	/// decoded value string is matched with the same key scheme as text, so a
	/// pattern inside an argument value interrupts before call_ready. Paths are
	/// unknown mid-stream, so path-gated rules wait for call_ready. A poisoned
	/// decoder emits nothing and leaves the call to call_ready.
	fn tool_fragment(
		&mut self,
		index: u32,
		source: StreamSource<'_>,
		bytes: &[u8],
	) -> StreamVerdict {
		let mut state = self.tool_json.remove(&index).unwrap_or_default();
		let mut verdict = StreamVerdict::Pass;
		state
			.decoder
			.push(bytes, &mut |chunk: JsonStringChunk<'_>| {
				if !matches!(verdict, StreamVerdict::Pass) {
					return;
				}
				let key = (3, index, state.values);
				if !chunk.text.is_empty() {
					verdict = self.scan(key, chunk.text.as_bytes(), source, &[]);
				}
				if chunk.ends_string {
					if matches!(verdict, StreamVerdict::Pass) {
						verdict = self.finish(key, source, &[]);
					}
					state.values += 1;
				}
			});
		self.tool_json.insert(index, state);
		verdict
	}

	fn scan(
		&mut self,
		key: (u8, u32, u32),
		bytes: &[u8],
		source: StreamSource<'_>,
		paths: &[Str],
	) -> StreamVerdict {
		let set = &self.set;
		let fired = &self.fired;
		let cursor = self
			.cursors
			.entry(key)
			.or_insert_with(|| Cursor::start(set));
		let consumed_before = cursor.consumed;
		cursor.consumed = consumed_before.saturating_add(bytes.len() as u64);
		let mut found = None;
		let _ = feed(&set.dfa, cursor, bytes, &mut |rule_index, offset| {
			if !fired.contains(&rule_index) && admits(&set.rules[rule_index], source, paths) {
				found = Some((rule_index, consumed_before.saturating_add(offset as u64)));
				ControlFlow::Break(())
			} else {
				ControlFlow::Continue(())
			}
		});
		if let Some((rule_index, match_end)) = found
			&& let Some(verdict) = self.trigger(rule_index, source, paths, key.1, match_end)
		{
			return verdict;
		}
		StreamVerdict::Pass
	}

	fn finish(
		&mut self,
		key: (u8, u32, u32),
		source: StreamSource<'_>,
		paths: &[Str],
	) -> StreamVerdict {
		let Some(cursor) = self.cursors.get_mut(&key) else {
			return StreamVerdict::Pass;
		};
		let match_end = cursor.consumed;
		for rule_index in finish_state(&self.set.dfa, cursor) {
			if let Some(verdict) = self.trigger(rule_index, source, paths, key.1, match_end) {
				return verdict;
			}
		}
		StreamVerdict::Pass
	}

	fn trigger(
		&mut self,
		rule_index: usize,
		source: StreamSource<'_>,
		paths: &[Str],
		block: u32,
		match_end: u64,
	) -> Option<StreamVerdict> {
		if self.fired.contains(&rule_index) || !admits(&self.set.rules[rule_index], source, paths) {
			return None;
		}
		self.fired.insert(rule_index);
		let name = &self.set.rules[rule_index].pattern.name;
		for (index, rule) in self.set.rules.iter().enumerate() {
			if &rule.pattern.name == name {
				self.fired.insert(index);
			}
		}
		Some(self.hit(rule_index, source, block, match_end))
	}

	fn hit(
		&mut self,
		index: usize,
		source: StreamSource<'_>,
		block: u32,
		match_end: u64,
	) -> StreamVerdict {
		let compiled = &self.set.rules[index];
		let rule = &compiled.pattern;
		let should_interrupt = interrupts(compiled.interrupt.unwrap_or(self.interrupt), source);
		let update = StateUpdate::new(
			sf!("fired.{}", rule.name),
			BindValue::Int(i64::from(self.response_ordinal)),
		);
		let call_id = match source {
			StreamSource::ToolArgs { call_id, .. } => Some(ToolCallId::from(call_id)),
			StreamSource::Text | StreamSource::Thinking => None,
		};
		let mut observation = observation(rule, source, call_id.as_ref());
		observation
			.payload
			.insert("match_end".to_owned(), serde_json::Value::from(match_end));
		if !should_interrupt {
			let mut effect = StreamEffect {
				updates: vec![update],
				observation: Some(observation),
				..StreamEffect::default()
			};
			if let Some(call_id) = call_id {
				effect.call_diags.push((call_id, rule.body.clone()));
			} else {
				// ADR 0038 §3: a non-interrupting prose match defers its body
				// as a durable pending reminder instead of a same-turn aside;
				// the Director delivers it at the next yield (`Continue`) or
				// request (`before_inference`).
				if !self.pending.is_empty() {
					let mut joined = omp_core::StrMut::from(self.pending.as_str());
					joined.push_str("\n\n");
					joined.push_str(&rule.body);
					self.pending = joined.freeze();
				} else {
					self.pending = rule.body.clone();
				}
				effect
					.updates
					.push(StateUpdate::new("pending", BindValue::Str(self.pending.clone())));
			}
			return StreamVerdict::Note(effect);
		}
		let source_name = <&'static str>::from(source);
		let notice = match (&call_id, source) {
			(Some(call_id), StreamSource::ToolArgs { tool, .. }) => sf!(
				"Stream rule {} matched the {tool} call {call_id} at byte {match_end}; the response \
				 was redirected.",
				rule.name
			),
			_ => sf!(
				"Stream rule {} matched the {source_name} output at byte {match_end}; the response \
				 was redirected.",
				rule.name
			),
		};
		let excerpt = match source {
			StreamSource::Text => {
				Some(crate::director::StreamExcerptRef { thinking: false, block, end: match_end })
			},
			StreamSource::Thinking => {
				Some(crate::director::StreamExcerptRef { thinking: true, block, end: match_end })
			},
			StreamSource::ToolArgs { .. } => None,
		};
		let effect = StreamEffect {
			updates:     vec![update],
			developer:   Some(rule.body.clone()),
			notice:      Some(notice),
			notice_name: Some(Str::new_static(NOTICE_NAME)),
			call_diags:  Vec::new(),
			observation: Some(observation),
		};
		StreamVerdict::Interrupt(StreamInterrupt {
			culprit: call_id,
			excerpt,
			partial: if self.context == StreamRuleContext::Keep {
				PartialOutput::Keep
			} else {
				PartialOutput::Discard
			},
			label: sf!("stream rule {}", rule.name),
			sibling_label: Str::new_static("interrupted by a stream rule on another tool call"),
			effect,
		})
	}

	fn call_ready_values(&mut self, index: u32, call: &ToolCall, values: &[&str]) -> StreamVerdict {
		let arguments = call.arguments.as_value();
		let mut paths = Vec::new();
		collect_paths(arguments, &mut paths);
		for (value_index, value) in values.iter().enumerate() {
			let Ok(value_index) = u32::try_from(value_index) else {
				break;
			};
			let source =
				StreamSource::ToolArgs { call_id: call.id.as_str(), tool: call.name.as_str() };
			let key = (2, index, value_index);
			let scanned = self.scan(key, value.as_bytes(), source, &paths);
			let verdict = match scanned {
				StreamVerdict::Pass => self.finish(key, source, &paths),
				verdict => verdict,
			};
			match verdict {
				StreamVerdict::Pass => {},
				verdict => return verdict,
			}
		}
		StreamVerdict::Pass
	}

	fn call_ready_segments(
		&mut self,
		index: u32,
		call: &ToolCall,
		segments: &[omp_tool::StreamMatchText],
	) -> StreamVerdict {
		let mut argument_paths = Vec::new();
		collect_paths(call.arguments.as_value(), &mut argument_paths);
		let source =
			StreamSource::ToolArgs { call_id: call.id.as_str(), tool: call.name.as_str() };
		for (segment_index, segment) in segments.iter().enumerate() {
			let Ok(segment_index) = u32::try_from(segment_index) else {
				break;
			};
			let segment_paths = segment
				.path
				.as_ref()
				.map(std::slice::from_ref)
				.unwrap_or(&argument_paths);
			let key = (2, index, segment_index);
			let scanned = self.scan(key, segment.text.as_bytes(), source, segment_paths);
			let verdict = match scanned {
				StreamVerdict::Pass => self.finish(key, source, segment_paths),
				verdict => verdict,
			};
			match verdict {
				StreamVerdict::Pass => {},
				verdict => return verdict,
			}
		}
		StreamVerdict::Pass
	}
}

impl StreamWatch for Watch {
	fn fragment(&mut self, fragment: StreamFragment<'_>) -> StreamVerdict {
		if let StreamSource::ToolArgs { .. } = fragment.source {
			return self.tool_fragment(fragment.index, fragment.source, fragment.bytes);
		}
		let key = match fragment.source {
			StreamSource::Text => (0, fragment.index, 0),
			StreamSource::Thinking => (1, fragment.index, 0),
			StreamSource::ToolArgs { .. } => unreachable!(),
		};
		self.scan(key, fragment.bytes, fragment.source, &[])
	}

	fn block_end(&mut self, index: u32) -> StreamVerdict {
		match self.finish((0, index, 0), StreamSource::Text, &[]) {
			StreamVerdict::Pass => {},
			verdict => return verdict,
		}
		self.finish((1, index, 0), StreamSource::Thinking, &[])
	}

	fn call_ready(&mut self, index: u32, call: &ToolCall) -> StreamVerdict {
		self.tool_json.remove(&index);
		let mut values = Vec::new();
		collect_json_strings(call.arguments.as_value(), &mut |value| values.push(value));
		self.call_ready_values(index, call, &values)
	}

	fn call_ready_with_match_text(
		&mut self,
		index: u32,
		call: &ToolCall,
		match_text: Option<&[omp_tool::StreamMatchText]>,
	) -> StreamVerdict {
		self.tool_json.remove(&index);
		let Some(match_text) = match_text else {
			return self.call_ready(index, call);
		};
		self.call_ready_segments(index, call, match_text)
	}
}

#[cfg(test)]
mod tests {
	use proptest::prelude::*;

	use super::*;

	fn make_watch(
		pattern: &str,
		scope: &[&str],
		globs: &[&str],
		interrupt_mode: Option<&str>,
		context: StreamRuleContext,
	) -> Watch {
		let rule = RulePattern {
			name:           Str::new_static("guard"),
			body:           Str::new_static("Follow the repository rule."),
			pattern:        Str::new(pattern),
			scope:          scope.iter().map(|item| Str::new(*item)).collect(),
			globs:          globs.iter().map(|item| Str::new(*item)).collect(),
			interrupt_mode: interrupt_mode.map(Str::new),
		};
		let set = std::sync::Arc::new(
			StreamRuleSet::compile(vec![rule])
				.set
				.expect("valid rule compiles"),
		);
		Watch::new(
			set,
			omp_core::FastHashSet::default(),
			StreamRuleInterrupt::Always,
			context,
			1,
			Str::new_static(""),
		)
	}

	/// A watch over `patterns`, each its own text-scoped rule.
	fn text_watch(patterns: &[String]) -> Watch {
		let rules = patterns
			.iter()
			.enumerate()
			.map(|(index, pattern)| RulePattern {
				name:           sf!("rule-{index}"),
				body:           Str::new_static("Follow the repository rule."),
				pattern:        Str::new(pattern),
				scope:          vec![Str::new_static("text")],
				globs:          Vec::new(),
				interrupt_mode: None,
			})
			.collect();
		let set = std::sync::Arc::new(
			StreamRuleSet::compile(rules)
				.set
				.expect("generated conditions compile"),
		);
		Watch::new(
			set,
			omp_core::FastHashSet::default(),
			StreamRuleInterrupt::Always,
			StreamRuleContext::Discard,
			1,
			Str::new_static(""),
		)
	}

	fn fragment<'a>(index: u32, source: StreamSource<'a>, text: &'a [u8]) -> StreamFragment<'a> {
		StreamFragment { index, source, bytes: text }
	}

	#[test]
	fn json_string_decoder_is_invariant_under_fragment_splits() {
		let documents = [
			r#"["line\nnext","quote\"here","slash\\end"]"#,
			r#"["\u0041\u03a9","\uD83D\uDE00","prefix\uD834\uDD1Esuffix"]"#,
		];
		let mut seed = 0x1234_5678_u32;
		for document in documents {
			let expected: Vec<String> = serde_json::from_str(document).unwrap();
			for _ in 0..256 {
				let mut decoder = StreamingJsonStrings::default();
				let mut actual = Vec::new();
				let mut current = String::new();
				let bytes = document.as_bytes();
				let mut offset = 0;
				while offset < bytes.len() {
					seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
					let end = (offset + 1 + (seed as usize % 7)).min(bytes.len());
					decoder.push(&bytes[offset..end], &mut |chunk| {
						current.push_str(chunk.text);
						if chunk.ends_string {
							actual.push(std::mem::take(&mut current));
						}
					});
					offset = end;
				}
				assert_eq!(actual, expected, "document: {document}");
			}
		}
	}

	#[test]
	fn tool_argument_pattern_interrupts_before_call_ready() {
		let mut watch =
			make_watch("forbidden", &["tool:edit"], &[], None, StreamRuleContext::Discard);
		let source = StreamSource::ToolArgs { call_id: "call-1", tool: "edit" };
		assert!(matches!(
			watch.fragment(fragment(0, source, br#"{"content":"forbid"#)),
			StreamVerdict::Pass
		));
		let verdict = watch.fragment(fragment(0, source, br#"den "#));
		assert!(matches!(verdict, StreamVerdict::Interrupt(_)), "must interrupt before call_ready");
	}

	#[test]
	fn matches_across_text_fragments_and_interrupts_with_context_policy() {
		let mut watch = make_watch("danger", &["text"], &[], None, StreamRuleContext::Keep);
		assert!(matches!(
			watch.fragment(fragment(0, StreamSource::Text, b"first dan")),
			StreamVerdict::Pass
		));
		let verdict = watch.fragment(fragment(0, StreamSource::Text, b"gerous line"));
		let StreamVerdict::Interrupt(interrupt) = verdict else {
			panic!("expected stream redirect")
		};
		assert_eq!(interrupt.partial, PartialOutput::Keep);
		assert_eq!(interrupt.effect.developer.as_deref(), Some("Follow the repository rule."));
	}

	#[test]
	fn default_scope_skips_thinking_while_explicit_scope_matches_it() {
		let mut default_watch = make_watch("secret", &[], &[], None, StreamRuleContext::Discard);
		let thinking = StreamSource::Thinking;
		assert!(matches!(
			default_watch.fragment(fragment(0, thinking, b"secret")),
			StreamVerdict::Pass
		));
		assert!(matches!(default_watch.block_end(0), StreamVerdict::Pass));
		assert!(matches!(
			default_watch.fragment(fragment(0, StreamSource::Text, b"secret")),
			StreamVerdict::Pass
		));
		assert!(matches!(default_watch.block_end(0), StreamVerdict::Interrupt(_)));

		let mut thinking_watch =
			make_watch("secret", &["thinking"], &[], None, StreamRuleContext::Discard);
		assert!(matches!(
			thinking_watch.fragment(fragment(0, thinking, b"secret")),
			StreamVerdict::Pass
		));
		assert!(matches!(thinking_watch.block_end(0), StreamVerdict::Interrupt(_)));
		assert!(matches!(
			thinking_watch.fragment(fragment(0, StreamSource::Text, b"secret")),
			StreamVerdict::Pass
		));
	}

	#[test]
	fn tool_scope_and_path_gate_use_decoded_json_string_values() {
		let mut watch = make_watch(
			"remove this file",
			&["tool:edit(src/**)"],
			&["src/**"],
			None,
			StreamRuleContext::Discard,
		);
		let args = serde_json::from_str(r#"{"path":"src/main.rs","content":"remove this file"}"#)
			.expect("valid tool JSON");
		let call = ToolCall {
			id:        ToolCallId::from("call-1"),
			name:      Str::new_static("edit"),
			arguments: omp_ai::OpaqueJson::new(args),
		};
		let verdict = watch.call_ready(0, &call);
		let StreamVerdict::Interrupt(interrupt) = verdict else {
			panic!("expected matching tool rule")
		};
		assert_eq!(interrupt.culprit, Some(ToolCallId::from("call-1")));

		let mut gated = make_watch(
			"remove this file",
			&["tool:edit(src/**)"],
			&["src/**"],
			None,
			StreamRuleContext::Discard,
		);
		let args = serde_json::from_str(r#"{"path":"docs/guide.md","content":"remove this file"}"#)
			.expect("valid tool JSON");
		let call = ToolCall {
			id:        ToolCallId::from("call-2"),
			name:      Str::new_static("edit"),
			arguments: omp_ai::OpaqueJson::new(args),
		};
		assert!(matches!(gated.call_ready(0, &call), StreamVerdict::Pass));
	}

	#[test]
	fn tool_projection_matches_only_newly_authored_text() {
		let mut watch = make_watch(
			"removed text",
			&["tool:edit(src/**)"],
			&["src/**"],
			None,
			StreamRuleContext::Discard,
		);
		let args = serde_json::from_str(r#"{"path":"src/main.rs","content":"removed text"}"#)
			.expect("valid tool JSON");
		let call = ToolCall {
			id:        ToolCallId::from("call-projected"),
			name:      Str::new_static("edit"),
			arguments: omp_ai::OpaqueJson::new(args),
		};
		assert!(matches!(
			watch.call_ready_with_match_text(
				0,
				&call,
				Some(&[omp_tool::StreamMatchText {
					path: Some(Str::new_static("src/main.rs")),
					text: Str::new_static("new code"),
				}]),
			),
			StreamVerdict::Pass
		));
		let mut matching_watch = make_watch(
			"removed text",
			&["tool:edit(src/**)"],
			&["src/**"],
			None,
			StreamRuleContext::Discard,
		);
		let StreamVerdict::Interrupt(interrupt) = matching_watch.call_ready_with_match_text(
			0,
			&call,
			Some(&[omp_tool::StreamMatchText {
				path: Some(Str::new_static("src/main.rs")),
				text: Str::new_static("removed text"),
			}]),
		) else {
			panic!("newly authored text should match")
		};
		assert_eq!(interrupt.culprit, Some(ToolCallId::from("call-projected")));
	}

	#[test]
	fn interrupt_mode_override_delivers_note_and_tool_diagnostics() {
		let mut prose =
			make_watch("forbidden", &["text"], &[], Some("never"), StreamRuleContext::Discard);
		assert!(matches!(
			prose.fragment(fragment(0, StreamSource::Text, b"forbidden")),
			StreamVerdict::Pass
		));
		let StreamVerdict::Note(note) = prose.block_end(0) else {
			panic!("never policy should record a note")
		};
		// ADR 0038 §3: the prose body defers as a pending reminder instead of
		// a same-turn developer aside.
		assert_eq!(note.developer, None, "prose bodies defer rather than land this turn");
		assert!(
			note
				.updates
				.iter()
				.any(|update| update.key.as_str() == "pending"
					&& update.value == BindValue::Str(Str::new_static("Follow the repository rule."))),
			"the pending reminder is staged durably: {:?}",
			note.updates
		);

		let mut tool =
			make_watch("forbidden", &["tool:edit"], &[], Some("never"), StreamRuleContext::Discard);
		let args = serde_json::from_str(r#"{"content":"forbidden"}"#).expect("valid tool JSON");
		let call = ToolCall {
			id:        ToolCallId::from("call-3"),
			name:      Str::new_static("edit"),
			arguments: omp_ai::OpaqueJson::new(args),
		};
		let StreamVerdict::Note(note) = tool.call_ready(0, &call) else {
			panic!("expected non-interrupting note")
		};
		assert_eq!(note.call_diags.len(), 1);
		assert_eq!(note.call_diags[0].0, call.id);
	}

	#[test]
	fn invalid_path_glob_makes_rule_unreachable() {
		let mut watch =
			make_watch("forbidden", &["tool:edit"], &["["], None, StreamRuleContext::Discard);
		let args = serde_json::from_str(r#"{"path":"src/main.rs","content":"forbidden"}"#)
			.expect("valid tool JSON");
		let call = ToolCall {
			id:        ToolCallId::from("call-4"),
			name:      Str::new_static("edit"),
			arguments: omp_ai::OpaqueJson::new(args),
		};
		assert!(matches!(watch.call_ready(0, &call), StreamVerdict::Pass));
	}

	fn pattern(name: &'static str, pattern: &str, scope: &[&str]) -> RulePattern {
		RulePattern {
			name:           Str::new_static(name),
			body:           Str::new_static("Follow the repository rule."),
			pattern:        Str::new(pattern),
			scope:          scope.iter().map(|item| Str::new(*item)).collect(),
			globs:          Vec::new(),
			interrupt_mode: None,
		}
	}

	#[test]
	fn compile_reports_typed_warnings_and_keeps_valid_conditions() {
		let mut bad_mode = pattern("mode", "ok", &["text"]);
		bad_mode.interrupt_mode = Some(Str::new_static("sometimes"));
		let mut bad_glob = pattern("glob", "ok", &["tool"]);
		bad_glob.globs = vec![Str::new_static("[")];
		let compiled = StreamRuleSet::compile(vec![
			pattern("multi", "first", &["text"]),
			pattern("multi", "a(?=b)", &["text"]),
			pattern("scopes", "x", &["bogus", "tool:edit([)"]),
			bad_mode,
			bad_glob,
		]);
		let set = compiled.set.expect("valid conditions compile");
		assert_eq!(
			set.patterns()
				.map(|rule| rule.name.as_str())
				.collect::<Vec<_>>(),
			["multi", "scopes", "mode", "glob"]
		);
		let kinds = compiled
			.warnings
			.iter()
			.map(|warning| match warning {
				StreamRuleWarning::Condition { rule, index, .. } => format!("condition {rule} {index}"),
				StreamRuleWarning::UnknownScope { token, .. } => format!("scope {token}"),
				StreamRuleWarning::ScopeGlob { token, .. } => format!("scope-glob {token}"),
				StreamRuleWarning::Unreachable { rule } => format!("unreachable {rule}"),
				StreamRuleWarning::InterruptMode { mode, .. } => format!("mode {mode}"),
				StreamRuleWarning::PathGlob { glob, .. } => format!("glob {glob}"),
				StreamRuleWarning::Matcher { .. } => "matcher".to_owned(),
			})
			.collect::<Vec<_>>();
		assert_eq!(kinds, [
			"condition multi 1",
			"scope bogus",
			"scope-glob tool:edit([)",
			"unreachable scopes",
			"mode sometimes",
			"glob [",
		]);
		assert!(condition_compiles("plain"));
		assert!(!condition_compiles("a(?=b)"));
	}

	#[test]
	fn probe_agrees_with_the_live_watch_and_reports_match_ends() {
		let set = StreamRuleSet::compile(vec![
			pattern("danger", "danger", &["text"]),
			pattern("tail", "end$", &["text"]),
			pattern("thought", "secret", &["thinking"]),
		])
		.set
		.expect("compiles");
		let text = b"a danger then the end";
		let hits = set.probe(StreamSource::Text, &[], text, StreamRuleInterrupt::Always, &[]);
		assert_eq!(
			hits
				.iter()
				.map(|hit| (hit.rule.name.as_str(), hit.end, hit.interrupts))
				.collect::<Vec<_>>(),
			[("danger", 8, true), ("tail", text.len(), true)]
		);
		let disabled = [Str::new_static("danger")];
		let hits = set.probe(StreamSource::Text, &[], text, StreamRuleInterrupt::ToolOnly, &disabled);
		assert_eq!(
			hits
				.iter()
				.map(|hit| (hit.rule.name.as_str(), hit.interrupts))
				.collect::<Vec<_>>(),
			[("tail", false)]
		);
		assert!(
			set.probe(StreamSource::Text, &[], b"secret", StreamRuleInterrupt::Always, &[])
				.is_empty()
		);

		let set = std::sync::Arc::new(set);
		let mut watch = Watch::new(
			std::sync::Arc::clone(&set),
			omp_core::FastHashSet::default(),
			StreamRuleInterrupt::Always,
			StreamRuleContext::Discard,
			1,
			Str::new_static(""),
		);
		assert!(matches!(
			watch.fragment(fragment(0, StreamSource::Text, b"a dan")),
			StreamVerdict::Pass
		));
		let StreamVerdict::Interrupt(live) = watch.fragment(fragment(0, StreamSource::Text, b"ger!"))
		else {
			panic!("the live watch interrupts where the probe hits")
		};
		assert_eq!(live.label.as_str(), "stream rule danger");
	}

	proptest! {
		#[test]
		fn incremental_text_matching_agrees_with_regex_set_across_arbitrary_byte_splits(
			patterns in proptest::collection::vec("[a-z]{1,4}", 1..5),
			text in proptest::collection::vec(any::<u8>(), 0..96),
			splits in proptest::collection::vec(any::<bool>(), 0..96),
		) {
			let expected = regex::bytes::RegexSet::new(&patterns)
				.expect("generated patterns compile")
				.is_match(&text);
			let rules = patterns
				.iter()
				.enumerate()
				.map(|(index, pattern)| RulePattern {
					name:           sf!("rule-{index}"),
					body:           Str::new_static("Follow the repository rule."),
					pattern:        Str::new(pattern),
					scope:          vec![Str::new_static("text")],
					globs:          Vec::new(),
					interrupt_mode: None,
				})
				.collect();
			let set = std::sync::Arc::new(
				StreamRuleSet::compile(rules)
					.set
					.expect("generated conditions compile"),
			);
			let mut watch = Watch::new(
				set,
				omp_core::FastHashSet::default(),
				StreamRuleInterrupt::Always,
				StreamRuleContext::Discard,
				1,
				Str::new_static(""),
			);
			let mut start = 0;
			let mut matched = false;
			for (offset, split) in splits.iter().copied().enumerate().take(text.len()) {
				if !split {
					continue;
				}
				let verdict = watch.fragment(fragment(0, StreamSource::Text, &text[start..=offset]));
				matched = !matches!(verdict, StreamVerdict::Pass);
				start = offset + 1;
				if matched {
					break;
				}
			}
			if !matched && start < text.len() {
				matched = !matches!(
					watch.fragment(fragment(0, StreamSource::Text, &text[start..])),
					StreamVerdict::Pass
				);
			}
			if !matched {
				matched = !matches!(watch.block_end(0), StreamVerdict::Pass);
			}
			prop_assert_eq!(matched, expected);
		}
	}

	proptest! {
		/// The lazy DFA reports a match one byte after it ends. Fed one byte at a
		/// time, the watch must therefore interrupt after the earliest matching
		/// prefix of length `L` has been consumed plus at most one more byte:
		/// never before the text can match, never later than `L + 1`. A match
		/// ending on the last byte is reported at `block_end` (ADR 0038, proptests).
		#[test]
		fn first_hit_is_reported_within_one_byte_of_the_earliest_matching_prefix(
			patterns in proptest::collection::vec("[a-z]{1,4}", 1..5),
			text in proptest::collection::vec(any::<u8>(), 0..96),
		) {
			let regex_set = regex::bytes::RegexSet::new(&patterns).expect("generated patterns compile");
			let earliest = (0..=text.len()).find(|&len| regex_set.is_match(&text[..len]));
			let mut watch = text_watch(&patterns);
			let mut reported = None;
			for (offset, byte) in text.iter().enumerate() {
				let verdict =
					watch.fragment(fragment(0, StreamSource::Text, std::slice::from_ref(byte)));
				if !matches!(verdict, StreamVerdict::Pass) {
					reported = Some(offset + 1);
					break;
				}
			}
			if reported.is_none() && !matches!(watch.block_end(0), StreamVerdict::Pass) {
				reported = Some(text.len());
			}
			prop_assert_eq!(reported.is_some(), earliest.is_some());
			if let (Some(reported), Some(earliest)) = (reported, earliest) {
				prop_assert!(
					reported >= earliest,
					"hit after {reported} bytes, before the earliest matching prefix of {earliest}"
				);
				prop_assert!(
					reported <= earliest + 1,
					"hit after {reported} bytes, more than one byte past the earliest matching prefix of {earliest}"
				);
			}
		}
	}

	/// ADR 0038 (proptests): a Pass-path fragment allocates nothing.
	///
	/// The counter is installed as the unit-test binary's global allocator but
	/// counts only on a thread that has armed it, so no other test sees it.
	mod allocation {
		use std::{
			alloc::{GlobalAlloc, Layout, System},
			cell::Cell,
		};

		use super::*;

		thread_local! {
			// Const-initialized and without a destructor, so reading them from inside
			// the allocator neither allocates nor re-enters it.
			static ARMED: Cell<bool> = const { Cell::new(false) };
			static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
		}

		fn note() {
			ARMED.with(|armed| {
				if armed.get() {
					ALLOCATIONS.with(|count| count.set(count.get() + 1));
				}
			});
		}

		struct CountingAllocator;

		// SAFETY: every call is forwarded unchanged to `System`, which upholds the
		// `GlobalAlloc` contract; the counting only reads and writes thread-local
		// `Cell`s.
		unsafe impl GlobalAlloc for CountingAllocator {
			unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
				note();
				// SAFETY: forwarded under the caller's contract.
				unsafe { System.alloc(layout) }
			}

			unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
				note();
				// SAFETY: forwarded under the caller's contract.
				unsafe { System.alloc_zeroed(layout) }
			}

			unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
				note();
				// SAFETY: forwarded under the caller's contract.
				unsafe { System.realloc(ptr, layout, new_size) }
			}

			unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
				// SAFETY: forwarded under the caller's contract.
				unsafe { System.dealloc(ptr, layout) }
			}
		}

		#[global_allocator]
		static COUNTING: CountingAllocator = CountingAllocator;

		/// Allocations made by this thread while `work` runs.
		fn allocations_during(work: impl FnOnce()) -> usize {
			ALLOCATIONS.with(|count| count.set(0));
			ARMED.with(|armed| armed.set(true));
			work();
			ARMED.with(|armed| armed.set(false));
			ALLOCATIONS.with(Cell::get)
		}

		#[test]
		fn the_counter_counts_this_threads_allocations() {
			assert!(allocations_during(|| drop(std::hint::black_box(vec![0_u8; 64]))) >= 1);
			assert_eq!(allocations_during(|| {}), 0);
		}

		/// The first fragment of a block builds its cursor and the lazy DFA's
		/// states, so it allocates; once the matcher has seen the states a stream
		/// of prose visits, each further non-matching fragment advances in
		/// place.
		#[test]
		fn non_matching_text_fragments_allocate_nothing_once_the_matcher_is_warm() {
			let mut watch = make_watch("danger", &["text"], &[], None, StreamRuleContext::Discard);
			let prose: &[u8] = b"plain prose that mentions a stranger and a manager but no hazard. ";
			let cold = allocations_during(|| {
				assert!(matches!(
					watch.fragment(fragment(0, StreamSource::Text, prose)),
					StreamVerdict::Pass
				));
			});
			assert!(cold > 0, "the first fragment builds the cursor, so the counter must see it");
			for _ in 0..3 {
				let _ = watch.fragment(fragment(0, StreamSource::Text, prose));
			}
			let warm = allocations_during(|| {
				for _ in 0..1_000 {
					assert!(matches!(
						watch.fragment(fragment(0, StreamSource::Text, prose)),
						StreamVerdict::Pass
					));
				}
			});
			assert_eq!(warm, 0, "Pass-path fragments must not allocate once warm");
		}
	}
}
