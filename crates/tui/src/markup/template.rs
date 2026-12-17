//! Runtime templates for TML: a closed expansion grammar in front of the parser
//! (ADR 0031, slice D8a-1). The grammar and its rules are documented on
//! [`Template`].

use std::{
	borrow::Cow,
	collections::{BTreeMap, BTreeSet},
};

use omp_core::Str;
use serde_json::Value;
use strum::EnumString;

use super::{MarkupOrigin, ParseError, parse_component_with_origin, tag_close, tag_name};
use crate::{component::Component, context::UiContext};

/// Deepest `{#if}` / `{#each}` nesting a template may declare.
pub const TEMPLATE_MAX_DEPTH: usize = 32;

/// Most `{#each}` iterations one instantiation runs, counted across all loops.
pub const TEMPLATE_MAX_ITERATIONS: usize = 10_000;

/// Largest TML source one instantiation produces, in bytes.
///
/// Mirrors `omp_proto::TML_MAX_BYTES`; `omp-tui` does not depend on
/// `omp-proto`.
pub const TEMPLATE_MAX_BYTES: usize = 262_144;

/// What a limit leaves behind where output stopped.
const ELLIPSIS: &str = "<text>…</text>";

/// The `<md>` body ends at its literal closer.
const MARKDOWN_CLOSER: &str = "</md>";

/// Raw-text bodies and the literal closer that ends each, as the parser reads
/// them in `Parser::parse_element`: entity-decoded, no markup inside.
const RAW_BODY_TAGS: [(&str, &str); 12] = [
	("pre", "</pre>"),
	("latex", "</latex>"),
	("callout", "</callout>"),
	("diff", "</diff>"),
	("json", "</json>"),
	("files", "</files>"),
	("quote", "</quote>"),
	("choice", "</choice>"),
	("qr", "</qr>"),
	("text", "</text>"),
	("button", "</button>"),
	("icon", "</icon>"),
];

/// A host UI flag a template tests with `{#if @flag}`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, EnumString)]
#[strum(serialize_all = "snake_case")]
#[non_exhaustive]
pub enum HostFlag {
	/// The card is expanded (`@expanded`).
	Expanded,
	/// The card holds input focus (`@focused`).
	Focused,
}

/// The host UI flags that are set for one instantiation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostFlags {
	set: BTreeSet<HostFlag>,
}

impl HostFlags {
	/// No flag set.
	pub const fn new() -> Self {
		Self { set: BTreeSet::new() }
	}

	/// Returns the flags with `flag` set.
	pub fn with(mut self, flag: HostFlag) -> Self {
		self.set.insert(flag);
		self
	}

	/// Sets or clears `flag`.
	pub fn set(&mut self, flag: HostFlag, on: bool) {
		if on {
			self.set.insert(flag);
		} else {
			self.set.remove(&flag);
		}
	}

	/// Whether `flag` is set.
	pub fn contains(&self, flag: HostFlag) -> bool {
		self.set.contains(&flag)
	}
}

/// Host-provided TML fragments that `{@render name}` splices in.
///
/// Fragments are host-authored markup, so they are inserted verbatim and not
/// escaped. They count toward the instantiation's byte limit.
#[derive(Clone, Debug, Default)]
pub struct SlotRegistry {
	slots: BTreeMap<String, Str>,
}

impl SlotRegistry {
	/// An empty registry: every `{@render}` renders nothing.
	pub const fn new() -> Self {
		Self { slots: BTreeMap::new() }
	}

	/// Returns the registry with `name` bound to `tml`.
	pub fn with(mut self, name: impl Into<String>, tml: Str) -> Self {
		self.slots.insert(name.into(), tml);
		self
	}

	/// Binds `name` to `tml`, returning the fragment it replaced.
	pub fn insert(&mut self, name: impl Into<String>, tml: Str) -> Option<Str> {
		self.slots.insert(name.into(), tml)
	}

	/// The fragment bound to `name`.
	pub fn get(&self, name: &str) -> Option<&Str> {
		self.slots.get(name)
	}
}

/// Why a template failed to compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum TemplateErrorKind {
	/// An `{#if}` or `{#each}` block is never closed.
	#[error("a block is opened but never closed")]
	UnclosedBlock,
	/// A `{/if}`, `{/each}` or `{:else}` has no matching open block.
	#[error("a closing or else tag has no matching open block")]
	UnexpectedClose,
	/// A `{` construct matches no template production, or sits where only a
	/// whole `attr={path}` value or `{{` may.
	#[error("a brace construct matches no template production")]
	MalformedTag,
	/// A `{#if @flag}` names no [`HostFlag`].
	#[error("an @flag names no host flag")]
	UnknownHostFlag,
	/// An interpolation inside `<md>`, whose body Markdown would reinterpret.
	#[error("interpolation is not allowed inside a markdown body")]
	InterpInMarkdown,
	/// A block begins or ends inside a raw-text or Markdown body that it does
	/// not also close, so the escaping context would depend on the branch.
	#[error("a block opens or closes a raw or markdown body it does not contain")]
	SplitsRawBody,
	/// Blocks nest deeper than [`TEMPLATE_MAX_DEPTH`].
	#[error("blocks nest deeper than the limit")]
	TooDeep,
}

/// A template that does not compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid template at byte {at}")]
pub struct TemplateError {
	/// Byte offset of the offending construct in the template source.
	pub at:   usize,
	/// What is wrong with it.
	#[source]
	pub kind: TemplateErrorKind,
}

/// A template compiled once, instantiated per render.
///
/// A [`Template`] is compiled once from a template string and instantiated per
/// render from a JSON value, the host's UI flags and its slot registry. The
/// result is ordinary TML, so [`parse_template_with_origin`] is the existing
/// parser behind a pre-expansion step: `parse*` itself never interprets a
/// brace, the layout engine is untouched, and HTML-style degradation holds.
///
/// ```text
/// template := node*
/// node     := text | tag_text | interp | if | each | render
/// interp   := "{" path "}"       // in text, raw bodies, and `attr={path}`
/// if       := "{#if " cond "}" node* ("{:else}" node*)? "{/if}"
/// each     := "{#each " path " as " ident ("," ident)? "}" node*
///             ("{:else}" node*)? "{/each}"      // the second ident is the index
/// render   := "{@render " ident "}"
/// cond     := term | term "=" literal | "!" term
/// term     := path | "@" flag                   // `@flag` is a [`HostFlag`]
/// path     := ident ("." ident | "." digits)*   // each bindings, then the root
/// literal  := bare-word | "'...'" | "\"...\""
/// "{{"     := a literal "{"
/// ```
///
/// Every other `{` is an error, so literal braces in a template are written
/// `{{`. Data is never re-scanned: braces inside interpolated values stay
/// literal.
///
/// # Semantics
///
/// - Falsy: a missing path, `null`, `false`, `""`, `0` and `[]`. Everything
///   else, `{}` included, is truthy. Reading a missing path is falsy or empty,
///   never an error.
/// - `a=b` compares a scalar's JSON text (strings as is; numbers and booleans
///   as `1`, `true`) with the literal. A missing, `null` or container value
///   equals nothing. `@flag=true` compares the flag.
/// - `{#each}` iterates arrays; any other value takes the `{:else}` branch.
///   Bindings shadow outer bindings, which shadow the root.
/// - `{@render name}` splices the host's TML fragment verbatim. An unknown slot
///   renders nothing.
/// - An interpolated value is its JSON text: strings as is, `null` as nothing,
///   containers compact.
///
/// # Escaping by context
///
/// The compiler tracks the same body kinds the parser does, so each
/// interpolation is escaped for where it lands:
///
/// - Text (between tags): `&` and `<` become entities and the result is wrapped
///   in `<text>`, so Markdown never reinterprets data. An empty value emits
///   nothing.
/// - Raw bodies (`pre`, `latex`, `callout`, `diff`, `json`, `files`, `quote`,
///   `choice`, `qr`, `text`, `button`, `icon`): `&` and `<` become entities.
/// - Attributes: only a whole unquoted value, `attr={path}`, may interpolate.
///   It is emitted double-quoted with `&`, `"` and `<` escaped.
/// - `<md>` bodies take no interpolation, for the reason text is wrapped.
///
/// The parser decodes character references in `<text>` and raw bodies but not
/// in attribute values, so the escapes above reach a property as literal text
/// (`&amp;`). They keep an attribute from breaking out of its quotes or tag;
/// they do not round-trip `&`, `"` or `<`. That escape lives in one place, so
/// it can change once the parser decodes character references in attribute
/// values.
///
/// # Limits
///
/// Blocks nest at most [`TEMPLATE_MAX_DEPTH`] deep; nesting is lexical, so a
/// deeper template is rejected at compile time. An instantiation runs at most
/// [`TEMPLATE_MAX_ITERATIONS`] loop iterations in total and produces at most
/// [`TEMPLATE_MAX_BYTES`] bytes. Past either, output stops at a node boundary
/// with an ellipsis text node.
#[derive(Clone, Debug)]
pub struct Template {
	nodes: Vec<Node>,
}

impl Template {
	/// Compiles `source` into a template.
	///
	/// # Errors
	/// Returns [`TemplateError`] for an unbalanced block or a malformed
	/// construct, with the byte offset of the first one.
	pub fn compile(source: &Str) -> Result<Self, TemplateError> {
		Compiler::new(source.as_str())
			.run()
			.map(|nodes| Self { nodes })
	}

	/// Expands the template into TML for `data`, `flags` and `slots`.
	///
	/// Never fails: a missing path is falsy or empty, an unknown slot renders
	/// nothing, and a limit ends the output with an ellipsis text node.
	pub fn instantiate(&self, data: &Value, flags: &HostFlags, slots: &SlotRegistry) -> Str {
		let mut run = Run {
			root: data,
			flags,
			slots,
			scope: Vec::new(),
			out: String::new(),
			iterations: 0,
			stopped: false,
		};
		run.nodes(&self.nodes);
		Str::from(run.out)
	}
}

/// Instantiates `template` and parses the resulting runtime markup.
///
/// This is [`parse_component_with_origin`] behind the template layer; the
/// parser sees plain TML and its behavior is unchanged.
///
/// # Errors
/// Returns [`ParseError`] when the instantiated markup is malformed.
pub fn parse_template_with_origin(
	template: &Template,
	data: &Value,
	flags: &HostFlags,
	slots: &SlotRegistry,
	ctx: &UiContext,
	origin: MarkupOrigin,
) -> Result<Box<dyn Component>, ParseError> {
	parse_component_with_origin(&template.instantiate(data, flags, slots), ctx, origin)
}

#[derive(Clone, Debug)]
enum Node {
	/// Literal TML, with `{{` already collapsed.
	Text(String),
	Interp {
		path:   Path,
		escape: Escape,
	},
	If {
		cond:      Cond,
		then:      Vec<Self>,
		otherwise: Vec<Self>,
	},
	Each {
		source:    Path,
		item:      String,
		index:     Option<String>,
		body:      Vec<Self>,
		otherwise: Vec<Self>,
	},
	Render(String),
}

/// Where an interpolation lands, and so how it is escaped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Escape {
	/// Between tags: escaped and wrapped in `<text>`.
	Text,
	/// Inside a raw-text body: escaped in place.
	Raw,
	/// A whole attribute value: escaped and double-quoted.
	Attr,
}

#[derive(Clone, Debug)]
struct Path {
	segments: Vec<Segment>,
}

#[derive(Clone, Debug)]
enum Segment {
	Key(String),
	Index(usize),
}

#[derive(Clone, Debug)]
enum Cond {
	Truthy(Term),
	Not(Term),
	Eq(Term, String),
}

#[derive(Clone, Debug)]
enum Term {
	Path(Path),
	Flag(HostFlag),
}

/// What the compiler is scanning: it decides how `<` and interpolations read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Body {
	Markup,
	/// Inside a raw-text element, until its literal closer.
	Raw(&'static str),
	Markdown,
}

enum Opener {
	If(Cond),
	Each { source: Path, item: String, index: Option<String> },
}

struct Frame {
	opener:     Opener,
	/// Byte offset of the opening tag.
	at:         usize,
	/// The body kind at the opening tag, which every branch must end in.
	entry:      Body,
	then:       Vec<Node>,
	otherwise:  Vec<Node>,
	in_else:    bool,
	/// Columns of indentation the block's tag line had, when the tag stood
	/// alone on its line; `None` for an inline block, which is not dedented.
	tag_indent: Option<usize>,
	/// Extra indentation of the body over the tag, taken from the first body
	/// line; removed from every body line so nesting does not deepen the TML.
	extra:      Option<usize>,
}

struct Compiler<'s> {
	src:        &'s str,
	pos:        usize,
	body:       Body,
	/// Literal text not yet pushed as a node.
	text:       String,
	/// Indentation of the block tag just trimmed as a standalone line.
	standalone: Option<usize>,
	frames:     Vec<Frame>,
	root:       Vec<Node>,
}

impl<'s> Compiler<'s> {
	const fn new(src: &'s str) -> Self {
		Self {
			src,
			pos: 0,
			body: Body::Markup,
			text: String::new(),
			standalone: None,
			frames: Vec::new(),
			root: Vec::new(),
		}
	}

	fn run(mut self) -> Result<Vec<Node>, TemplateError> {
		let src = self.src;
		while self.pos < src.len() {
			let rest = &src[self.pos..];
			let Some(offset) = rest.find(['{', '<']) else {
				self.push_literal(rest);
				break;
			};
			self.push_literal(&rest[..offset]);
			self.pos += offset;
			if src[self.pos..].starts_with('{') {
				self.brace()?;
			} else {
				self.angle()?;
			}
		}
		self.flush();
		if let Some(frame) = self.frames.last() {
			return Err(TemplateError { at: frame.at, kind: TemplateErrorKind::UnclosedBlock });
		}
		Ok(self.root)
	}

	/// The node list the current branch appends to.
	fn sink(&mut self) -> &mut Vec<Node> {
		match self.frames.last_mut() {
			Some(frame) if frame.in_else => &mut frame.otherwise,
			Some(frame) => &mut frame.then,
			None => &mut self.root,
		}
	}

	fn flush(&mut self) {
		if !self.text.is_empty() {
			let text = std::mem::take(&mut self.text);
			self.sink().push(Node::Text(text));
		}
	}

	/// Appends literal source text. In markup, a line inside standalone block
	/// tags loses the indentation those blocks add, so a body line sits at the
	/// column its tag line had: markup nested four columns deeper would
	/// otherwise read as an indented code block. Raw and Markdown text, and
	/// text outside a standalone block, are appended unchanged.
	fn push_literal(&mut self, chunk: &str) {
		if self.body != Body::Markup || !self.frames.iter().any(|frame| frame.tag_indent.is_some()) {
			self.text.push_str(chunk);
			return;
		}
		let at_line_start =
			|text: &str, src_before: bool| text.is_empty() && src_before || text.ends_with('\n');
		let before = self.src[..self.pos].ends_with('\n') || self.pos == 0;
		let last = chunk.matches('\n').count();
		for (index, line) in chunk.split('\n').enumerate() {
			if index > 0 {
				self.text.push('\n');
			}
			let line_start = if index == 0 {
				at_line_start(&self.text, before)
			} else {
				true
			};
			// A whole blank line keeps its text; the last piece is the
			// indentation before a tag and is dedented like any line.
			if !line_start || (line.trim().is_empty() && index < last) {
				self.text.push_str(line);
				continue;
			}
			let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
			let mut remove = 0;
			for frame in &mut self.frames {
				let Some(tag) = frame.tag_indent else {
					continue;
				};
				let extra = *frame
					.extra
					.get_or_insert_with(|| indent.saturating_sub(tag));
				remove += extra;
			}
			self.text.push_str(&line[indent.min(remove)..]);
		}
	}

	/// A `{` outside a tag: an escape, a block tag, a render, or an
	/// interpolation.
	fn brace(&mut self) -> Result<(), TemplateError> {
		let src = self.src;
		let at = self.pos;
		let rest = &src[at..];
		if rest.starts_with("{{") {
			self.text.push('{');
			self.pos += 2;
			return Ok(());
		}
		let malformed = TemplateError { at, kind: TemplateErrorKind::MalformedTag };
		let end = brace_end(rest).ok_or(malformed)?;
		let inner = &rest[1..end];
		self.pos = at + end + 1;
		self.standalone = None;
		if is_block_tag(inner) {
			self.trim_standalone_line(at);
		}
		match inner {
			":else" => self.otherwise(at),
			"/if" => self.close(at, false),
			"/each" => self.close(at, true),
			_ => {
				if let Some(cond) = keyword(inner, "#if") {
					let cond = parse_cond(cond).map_err(|kind| TemplateError { at, kind })?;
					self.open(at, Opener::If(cond))
				} else if let Some(header) = keyword(inner, "#each") {
					let opener = parse_each(header).map_err(|kind| TemplateError { at, kind })?;
					self.open(at, opener)
				} else if let Some(name) = keyword(inner, "@render") {
					if !is_ident(name) {
						return Err(malformed);
					}
					self.flush();
					self.sink().push(Node::Render(name.to_owned()));
					Ok(())
				} else {
					let path = parse_path(inner).ok_or(malformed)?;
					self.interp(at, path)
				}
			},
		}
	}

	/// A block tag alone on its source line takes the whole line with it: the
	/// indentation before it and the line break after it. Without this, every
	/// `{#if}` / `{/if}` line leaves a blank line in the TML, and a blank line
	/// followed by markup indented four columns reads as an indented code
	/// block. Only markup bodies are trimmed; raw and Markdown text is kept.
	fn trim_standalone_line(&mut self, at: usize) {
		if self.body != Body::Markup {
			return;
		}
		let line_start = self.src[..at].rfind('\n').map_or(0, |index| index + 1);
		if !self.src[line_start..at]
			.chars()
			.all(|ch| ch == ' ' || ch == '\t')
		{
			return;
		}
		let after = &self.src[self.pos..];
		let trailing = after.len() - after.trim_start_matches([' ', '\t']).len();
		let rest = &after[trailing..];
		let newline = if rest.starts_with("\r\n") {
			2
		} else if rest.starts_with('\n') {
			1
		} else if rest.is_empty() {
			0
		} else {
			return;
		};
		let keep = self.text.trim_end_matches([' ', '\t']).len();
		self.text.truncate(keep);
		self.pos += trailing + newline;
		self.standalone = Some(at - line_start);
	}

	fn interp(&mut self, at: usize, path: Path) -> Result<(), TemplateError> {
		let escape = match self.body {
			Body::Markup => Escape::Text,
			Body::Raw(_) => Escape::Raw,
			Body::Markdown => {
				return Err(TemplateError { at, kind: TemplateErrorKind::InterpInMarkdown });
			},
		};
		self.flush();
		self.sink().push(Node::Interp { path, escape });
		Ok(())
	}

	fn open(&mut self, at: usize, opener: Opener) -> Result<(), TemplateError> {
		if self.frames.len() >= TEMPLATE_MAX_DEPTH {
			return Err(TemplateError { at, kind: TemplateErrorKind::TooDeep });
		}
		self.flush();
		self.frames.push(Frame {
			opener,
			at,
			entry: self.body,
			then: Vec::new(),
			otherwise: Vec::new(),
			in_else: false,
			tag_indent: self.standalone,
			extra: None,
		});
		Ok(())
	}

	fn otherwise(&mut self, at: usize) -> Result<(), TemplateError> {
		self.flush();
		let body = self.body;
		let Some(frame) = self.frames.last_mut() else {
			return Err(TemplateError { at, kind: TemplateErrorKind::UnexpectedClose });
		};
		if frame.in_else {
			return Err(TemplateError { at, kind: TemplateErrorKind::UnexpectedClose });
		}
		if body != frame.entry {
			return Err(TemplateError { at, kind: TemplateErrorKind::SplitsRawBody });
		}
		frame.in_else = true;
		Ok(())
	}

	/// Closes the innermost block; `each` says which closing tag was written.
	fn close(&mut self, at: usize, each: bool) -> Result<(), TemplateError> {
		self.flush();
		let body = self.body;
		let Some(frame) = self.frames.pop() else {
			return Err(TemplateError { at, kind: TemplateErrorKind::UnexpectedClose });
		};
		let node = match frame.opener {
			Opener::If(cond) if !each => {
				Node::If { cond, then: frame.then, otherwise: frame.otherwise }
			},
			Opener::Each { source, item, index } if each => {
				Node::Each { source, item, index, body: frame.then, otherwise: frame.otherwise }
			},
			_ => return Err(TemplateError { at, kind: TemplateErrorKind::UnexpectedClose }),
		};
		if body != frame.entry {
			return Err(TemplateError { at, kind: TemplateErrorKind::SplitsRawBody });
		}
		self.sink().push(node);
		Ok(())
	}

	/// A `<`: a tag, a comment, or a literal angle bracket.
	fn angle(&mut self) -> Result<(), TemplateError> {
		let src = self.src;
		let at = self.pos;
		let rest = &src[at..];
		let closer = match self.body {
			Body::Markup => None,
			Body::Raw(closer) => Some(closer),
			Body::Markdown => Some(MARKDOWN_CLOSER),
		};
		if let Some(closer) = closer {
			// Inside a raw or Markdown body only the literal closer is markup.
			if rest.starts_with(closer) {
				self.text.push_str(closer);
				self.pos += closer.len();
				self.body = Body::Markup;
			} else {
				self.text.push('<');
				self.pos += 1;
			}
			return Ok(());
		}
		if rest.starts_with("<!--")
			&& let Some(end) = rest[4..].find("-->")
		{
			let len = 4 + end + "-->".len();
			self.text.push_str(&rest[..len]);
			self.pos += len;
			return Ok(());
		}
		let after = &rest[1..];
		let Some((name, close)) = tag_name(after).zip(tag_close(after)) else {
			self.text.push('<');
			self.pos += 1;
			return Ok(());
		};
		let payload = &after[..close];
		self.text.push('<');
		self.payload(at + 1, payload)?;
		self.text.push('>');
		self.pos = at + 1 + close + 1;
		if !payload.starts_with('/') && !payload.ends_with('/') {
			if name == "md" {
				self.body = Body::Markdown;
			} else if let Some(entry) = RAW_BODY_TAGS.iter().find(|entry| entry.0 == name) {
				self.body = Body::Raw(entry.1);
			}
		}
		Ok(())
	}

	/// The text between a tag's `<` and `>`, `base` bytes into the source.
	///
	/// Only `{{` and a whole unquoted `attr={path}` value may use a brace here.
	fn payload(&mut self, base: usize, payload: &str) -> Result<(), TemplateError> {
		let mut quote: Option<char> = None;
		let mut last = '\0';
		let mut index = 0;
		while let Some(ch) = payload[index..].chars().next() {
			if ch == '{' {
				let rest = &payload[index..];
				if rest.starts_with("{{") {
					self.text.push('{');
					index += 2;
					last = '{';
					continue;
				}
				let interp = if quote.is_none() && last == '=' {
					attribute_interp(rest)
				} else {
					None
				};
				let Some((path, used)) = interp else {
					return Err(TemplateError {
						at:   base + index,
						kind: TemplateErrorKind::MalformedTag,
					});
				};
				self.flush();
				self
					.sink()
					.push(Node::Interp { path, escape: Escape::Attr });
				index += used;
				last = '}';
				continue;
			}
			match quote {
				Some(open) if ch == open => quote = None,
				None if ch == '"' || ch == '\'' => quote = Some(ch),
				_ => {},
			}
			self.text.push(ch);
			last = ch;
			index += ch.len_utf8();
		}
		Ok(())
	}
}

/// Byte offset of the `}` that ends the `{` construct `rest` starts with,
/// skipping `'…'` / `"…"` so a quoted literal may contain a brace.
fn brace_end(rest: &str) -> Option<usize> {
	let mut quote: Option<char> = None;
	for (index, ch) in rest.char_indices().skip(1) {
		match quote {
			Some(open) if ch == open => quote = None,
			Some(_) => {},
			None if ch == '"' || ch == '\'' => quote = Some(ch),
			None if ch == '}' => return Some(index),
			None => {},
		}
	}
	None
}

/// `{path}` as a whole attribute value: the path and the bytes it spans.
///
/// The value must end at whitespace, `/` or the tag's end.
fn attribute_interp(rest: &str) -> Option<(Path, usize)> {
	let end = rest.find('}')?;
	let path = parse_path(&rest[1..end])?;
	let ends_value = rest[end + 1..]
		.chars()
		.next()
		.is_none_or(|next| next.is_whitespace() || next == '/');
	ends_value.then_some((path, end + 1))
}

/// The argument of a `{#keyword …}` construct, when `inner` is one.
fn keyword<'a>(inner: &'a str, word: &str) -> Option<&'a str> {
	let rest = inner.strip_prefix(word)?;
	rest.starts_with(char::is_whitespace).then(|| rest.trim())
}

fn is_ident(text: &str) -> bool {
	let mut chars = text.chars();
	chars
		.next()
		.is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
		&& chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

fn parse_path(text: &str) -> Option<Path> {
	let mut segments = Vec::new();
	for (position, part) in text.split('.').enumerate() {
		if is_ident(part) {
			segments.push(Segment::Key(part.to_owned()));
		} else if position > 0 && !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()) {
			segments.push(Segment::Index(part.parse().ok()?));
		} else {
			return None;
		}
	}
	Some(Path { segments })
}

fn parse_term(text: &str) -> Result<Term, TemplateErrorKind> {
	if let Some(name) = text.strip_prefix('@') {
		if !is_ident(name) {
			return Err(TemplateErrorKind::MalformedTag);
		}
		return name
			.parse::<HostFlag>()
			.map(Term::Flag)
			.map_err(|_| TemplateErrorKind::UnknownHostFlag);
	}
	parse_path(text)
		.map(Term::Path)
		.ok_or(TemplateErrorKind::MalformedTag)
}

fn parse_literal(text: &str) -> Result<String, TemplateErrorKind> {
	for quote in ['\'', '"'] {
		if let Some(inner) = text.strip_prefix(quote) {
			return inner
				.strip_suffix(quote)
				.filter(|body| !body.contains(quote))
				.map(str::to_owned)
				.ok_or(TemplateErrorKind::MalformedTag);
		}
	}
	let bare = !text.is_empty()
		&& !text
			.chars()
			.any(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | '{' | '}' | '='));
	if bare {
		Ok(text.to_owned())
	} else {
		Err(TemplateErrorKind::MalformedTag)
	}
}

fn parse_cond(text: &str) -> Result<Cond, TemplateErrorKind> {
	if let Some(term) = text.strip_prefix('!') {
		return parse_term(term.trim()).map(Cond::Not);
	}
	match text.split_once('=') {
		Some((term, literal)) => {
			Ok(Cond::Eq(parse_term(term.trim())?, parse_literal(literal.trim())?))
		},
		None => parse_term(text).map(Cond::Truthy),
	}
}

fn parse_each(header: &str) -> Result<Opener, TemplateErrorKind> {
	let malformed = TemplateErrorKind::MalformedTag;
	let (source, bindings) = header.split_once(" as ").ok_or(malformed)?;
	let source = parse_path(source.trim()).ok_or(malformed)?;
	let (item, index) = match bindings.split_once(',') {
		Some((item, index)) => (item.trim(), Some(index.trim())),
		None => (bindings.trim(), None),
	};
	if !is_ident(item) || index.is_some_and(|name| !is_ident(name) || name == item) {
		return Err(malformed);
	}
	Ok(Opener::Each { source, item: item.to_owned(), index: index.map(str::to_owned) })
}

/// A name in scope while a template runs.
#[derive(Clone, Copy)]
enum Bound<'a> {
	Data(&'a Value),
	/// A loop's position, which has no children to walk into.
	Index(usize),
}

struct Run<'a> {
	root:       &'a Value,
	flags:      &'a HostFlags,
	slots:      &'a SlotRegistry,
	/// Each bindings, innermost last.
	scope:      Vec<(&'a str, Bound<'a>)>,
	out:        String,
	iterations: usize,
	stopped:    bool,
}

impl<'a> Run<'a> {
	fn nodes(&mut self, nodes: &'a [Node]) {
		for node in nodes {
			if self.stopped {
				return;
			}
			match node {
				Node::Text(text) => self.push(text),
				Node::Interp { path, escape } => self.interp(path, *escape),
				Node::If { cond, then, otherwise } => {
					let branch = if self.holds(cond) { then } else { otherwise };
					self.nodes(branch);
				},
				Node::Each { source, item, index, body, otherwise } => {
					self.each(source, item, index.as_deref(), body, otherwise);
				},
				Node::Render(name) => {
					let slots = self.slots;
					if let Some(tml) = slots.get(name) {
						self.push(tml.as_str());
					}
				},
			}
		}
	}

	fn each(
		&mut self,
		source: &Path,
		item: &'a str,
		index: Option<&'a str>,
		body: &'a [Node],
		otherwise: &'a [Node],
	) {
		let items: &'a [Value] = match self.resolve(source) {
			Some(Bound::Data(Value::Array(items))) => items,
			_ => &[],
		};
		if items.is_empty() {
			self.nodes(otherwise);
			return;
		}
		for (position, value) in items.iter().enumerate() {
			if self.iterations >= TEMPLATE_MAX_ITERATIONS {
				self.stop();
				return;
			}
			self.iterations += 1;
			let depth = self.scope.len();
			self.scope.push((item, Bound::Data(value)));
			if let Some(name) = index {
				self.scope.push((name, Bound::Index(position)));
			}
			self.nodes(body);
			self.scope.truncate(depth);
			if self.stopped {
				return;
			}
		}
	}

	/// Reads `path`: the innermost binding named by its first segment, else the
	/// root.
	fn resolve(&self, path: &Path) -> Option<Bound<'a>> {
		let (first, rest) = path.segments.split_first()?;
		let Segment::Key(name) = first else {
			return None;
		};
		let root: &'a Value = self.root;
		let mut current = match self
			.scope
			.iter()
			.rev()
			.find(|(bound, _)| *bound == name.as_str())
		{
			Some((_, value)) => *value,
			None => Bound::Data(root.get(name.as_str())?),
		};
		for segment in rest {
			let Bound::Data(value) = current else {
				return None;
			};
			current = Bound::Data(step(value, segment)?);
		}
		Some(current)
	}

	fn holds(&self, cond: &Cond) -> bool {
		match cond {
			Cond::Truthy(term) => self.truthy(term),
			Cond::Not(term) => !self.truthy(term),
			Cond::Eq(term, literal) => self.equals(term, literal),
		}
	}

	fn truthy(&self, term: &Term) -> bool {
		match term {
			Term::Flag(flag) => self.flags.contains(*flag),
			Term::Path(path) => truthy(self.resolve(path)),
		}
	}

	fn equals(&self, term: &Term, literal: &str) -> bool {
		match term {
			Term::Flag(flag) => self.flags.contains(*flag).to_string() == literal,
			Term::Path(path) => scalar(self.resolve(path)).is_some_and(|text| text == literal),
		}
	}

	fn interp(&mut self, path: &Path, escape: Escape) {
		let value = display(self.resolve(path));
		let mut chunk = String::new();
		match escape {
			Escape::Text => {
				if !value.is_empty() {
					chunk.push_str("<text>");
					escape_into(&mut chunk, &value, false);
					chunk.push_str("</text>");
				}
			},
			Escape::Raw => escape_into(&mut chunk, &value, false),
			Escape::Attr => {
				chunk.push('"');
				escape_into(&mut chunk, &value, true);
				chunk.push('"');
			},
		}
		self.push(&chunk);
	}

	/// Appends `chunk` whole, or stops the output when it would not fit.
	///
	/// Room for the ellipsis is always kept, so stopping never overruns the cap.
	fn push(&mut self, chunk: &str) {
		if self.stopped {
			return;
		}
		if self.out.len() + chunk.len() + ELLIPSIS.len() > TEMPLATE_MAX_BYTES {
			self.stop();
		} else {
			self.out.push_str(chunk);
		}
	}

	fn stop(&mut self) {
		if !self.stopped {
			self.stopped = true;
			self.out.push_str(ELLIPSIS);
		}
	}
}

/// One step into `value`: an object key, or an array index (also an object
/// key spelled as digits).
fn step<'v>(value: &'v Value, segment: &Segment) -> Option<&'v Value> {
	match (value, segment) {
		(Value::Object(map), Segment::Key(key)) => map.get(key.as_str()),
		(Value::Object(map), Segment::Index(index)) => map.get(index.to_string().as_str()),
		(Value::Array(items), Segment::Index(index)) => items.get(*index),
		_ => None,
	}
}

fn truthy(bound: Option<Bound<'_>>) -> bool {
	match bound {
		None => false,
		Some(Bound::Index(index)) => index != 0,
		Some(Bound::Data(value)) => match value {
			Value::Null => false,
			Value::Bool(flag) => *flag,
			Value::Number(number) => number.as_f64().is_none_or(|number| number != 0.0),
			Value::String(text) => !text.is_empty(),
			Value::Array(items) => !items.is_empty(),
			Value::Object(_) => true,
		},
	}
}

/// Whether a brace tag is a block delimiter (`{#if}`, `{:else}`, `{/if}`,
/// `{#each}`, `{/each}`).
fn is_block_tag(inner: &str) -> bool {
	matches!(inner, ":else" | "/if" | "/each")
		|| keyword(inner, "#if").is_some()
		|| keyword(inner, "#each").is_some()
}

/// A scalar's JSON text, for comparing with a literal.
fn scalar(bound: Option<Bound<'_>>) -> Option<Cow<'_, str>> {
	match bound? {
		Bound::Data(Value::String(text)) => Some(Cow::Borrowed(text.as_str())),
		Bound::Data(Value::Bool(flag)) => Some(Cow::Owned(flag.to_string())),
		Bound::Data(Value::Number(number)) => Some(Cow::Owned(number.to_string())),
		Bound::Index(index) => Some(Cow::Owned(index.to_string())),
		Bound::Data(_) => None,
	}
}

/// A value's text for interpolation: strings as is, `null` and missing as
/// nothing, anything else as compact JSON.
fn display(bound: Option<Bound<'_>>) -> String {
	match bound {
		None | Some(Bound::Data(Value::Null)) => String::new(),
		Some(Bound::Data(Value::String(text))) => text.clone(),
		Some(Bound::Data(other)) => other.to_string(),
		Some(Bound::Index(index)) => index.to_string(),
	}
}

/// Appends `text` with `&` and `<` as entities, and `"` too when `quoted`.
fn escape_into(out: &mut String, text: &str, quoted: bool) {
	for ch in text.chars() {
		match ch {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'"' if quoted => out.push_str("&quot;"),
			_ => out.push(ch),
		}
	}
}
